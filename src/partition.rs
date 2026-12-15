//! RP2350 partition tables (datasheet 5.9.4), the A/B choice of the boot ROM and its record of the last boot, as the
//! boot ROM reports them over PICOBOOT `GET_INFO` and as a `PARTITION_TABLE` block holds them in flash.

use crate::Error;
use crate::proto::FLASH_SECTOR_SIZE;

/// `GET_INFO` type: the partition table (`get_partition_table_info`), `dParam0` its flags.
pub const GET_INFO_PARTITION: u8 = 2;
/// `GET_INFO` type: the partition a UF2 family would be written to, `dParam0` the family.
pub const GET_INFO_UF2_TARGET_PARTITION: u8 = 3;
/// `GET_INFO` PARTITION flag: the table as a whole, 3 words: count and present, then the unpartitioned space.
pub const PT_INFO: u32 = 0x0001;
/// `GET_INFO` PARTITION flag: each partition's location and flags, 2 words.
pub const PT_LOCATION_AND_FLAGS: u32 = 0x0010;
/// `GET_INFO` SYS flag: the last boot, 4 words ([BootInfo]).
pub const SYS_INFO_BOOT_INFO: u32 = 0x0040;

/// Block marker words (datasheet 5.9.5).
const BLOCK_HEADER: u32 = 0xffff_ded3;
const BLOCK_FOOTER: u32 = 0xab12_3579;
/// Block item type of a partition table, a 1-byte size.
const ITEM_PARTITION_TABLE: u8 = 0x0a;
/// Block item type that ends a block, a 2-byte size.
const ITEM_LAST: u8 = 0xff;
/// Item type bit: the size is two bytes.
const ITEM_SIZE_2_BYTES: u8 = 0x80;

/// Partition flags (datasheet 5.9.4.2, `permissions_and_flags`).
pub mod flag {
    /// This is partition B of an A/B pair, its A the partition in [LINK_VALUE].
    pub const LINK_TYPE_A_PARTITION: u32 = 1 << 1;
    /// Bits of the link type.
    pub const LINK_TYPE: u32 = 0b11 << 1;
    /// Bits of the linked partition number.
    pub const LINK_VALUE: u32 = 0b1111 << 3;
    pub const LINK_VALUE_LSB: u32 = 3;
    /// The unpartitioned space takes UF2 blocks of family `ABSOLUTE`.
    pub const ACCEPTS_ABSOLUTE: u32 = 1 << 15;
    /// The partition takes UF2 blocks of family `RP2350_ARM_S`.
    pub const ACCEPTS_RP2350_ARM_S: u32 = 1 << 17; // spirit-level: allow(exact-units-quantity) _S is Arm Secure, not seconds
    /// The partition has a 64-bit id.
    pub const HAS_ID: u32 = 1 << 0;
    /// The partition has a name.
    pub const HAS_NAME: u32 = 1 << 12;
}

/// Bits of `permissions_and_location` and `permissions_and_flags` that hold the permissions (S, NS, NSBOOT; read,
/// write).
pub const PERMISSIONS: u32 = 0b11_1111 << 26;

/// A partition, or the unpartitioned space, as the boot ROM keeps it: two words that both carry the permissions.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Partition {
    /// First sector in bits 0..=12, last sector in bits 13..=25, permissions on top.
    pub location: u32,
    /// [flag]s and permissions.
    pub flags: u32,
}

impl Partition {
    pub fn first_sector(&self) -> u32 {
        self.location & 0x1fff
    }

    pub fn last_sector(&self) -> u32 {
        (self.location >> 13) & 0x1fff
    }

    /// Offset of the partition in flash, in bytes.
    pub fn start(&self) -> u32 {
        self.first_sector() * FLASH_SECTOR_SIZE as u32
    }

    /// Size in bytes.
    pub fn size(&self) -> u32 {
        (self.last_sector() + 1).saturating_sub(self.first_sector()) * FLASH_SECTOR_SIZE as u32
    }

    /// The partition this one is the B of, if it is B of an A/B pair.
    pub fn a_partition(&self) -> Option<u8> {
        (self.flags & flag::LINK_TYPE == flag::LINK_TYPE_A_PARTITION)
            .then_some(((self.flags & flag::LINK_VALUE) >> flag::LINK_VALUE_LSB) as u8)
    }
}

/// A partition table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PartitionTable {
    /// Flags and permissions of the space outside every partition.
    pub unpartitioned_flags: u32,
    pub partitions: Vec<Partition>,
}

impl PartitionTable {
    /// The table in a `PARTITION_TABLE` block (datasheet 5.9.4), as a firmware's ELF carries it: words in little
    /// endian, the block header, the item, a `LAST` item, the link, the footer. Partitions with an id, extra
    /// families or a name are read too, without those fields.
    pub fn from_block(bytes: &[u8]) -> Result<Self, Error> {
        let bad = |why: &str| Error::Image(format!("partition table block: {why}"));
        let words: Vec<u32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|w| u32::from_le_bytes(*w))
            .collect();
        if words.first() != Some(&BLOCK_HEADER) {
            return Err(bad("no block header"));
        }
        let item = *words.get(1).ok_or_else(|| bad("too short"))?;
        let [item_type, item_size, _, count_singleton] = item.to_le_bytes();
        if item_type != ITEM_PARTITION_TABLE {
            return Err(bad(&format!(
                "the first item is of type {item_type:#04x}, not a partition table"
            )));
        }
        let count = (count_singleton & 0x0f) as usize;
        let end = 1 + item_size as usize;
        let item_words = words.get(2..end).ok_or_else(|| bad("item past the end"))?;
        let mut table = PartitionTable {
            unpartitioned_flags: *item_words
                .first()
                .ok_or_else(|| bad("no unpartitioned space"))?,
            partitions: vec![],
        };
        let mut at = 1;
        for _ in 0..count {
            let [location, flags] = item_words
                .get(at..at + 2)
                .ok_or_else(|| bad("partition past the item"))?
            else {
                unreachable!()
            };
            let partition = Partition {
                location: *location,
                flags: *flags,
            };
            at += 2;
            if partition.flags & flag::HAS_ID != 0 {
                at += 2;
            }
            at += ((partition.flags >> 7) & 0b11) as usize; // extra UF2 families
            if partition.flags & flag::HAS_NAME != 0 {
                let len = item_words
                    .get(at)
                    .ok_or_else(|| bad("name past the item"))?
                    .to_le_bytes()[0]
                    & 0x7f;
                at += (1 + len as usize).div_ceil(4);
            }
            table.partitions.push(partition);
        }
        if at != item_words.len() {
            return Err(bad("the partitions don't fill the item"));
        }
        let last = *words.get(end).ok_or_else(|| bad("no LAST item"))?;
        if last as u8 != ITEM_LAST && last as u8 != ITEM_LAST | ITEM_SIZE_2_BYTES {
            return Err(bad("no LAST item after the partition table"));
        }
        if words.get(end + 2) != Some(&BLOCK_FOOTER) {
            return Err(bad("no block footer"));
        }
        Ok(table)
    }

    /// The table from the words of a `GET_INFO` PARTITION reply for [PT_INFO] | [PT_LOCATION_AND_FLAGS] (count
    /// word removed); `None` when the device has no table.
    pub fn from_get_info(words: &[u32]) -> Result<Option<Self>, Error> {
        let bad = || Error::Other(format!("unexpected GET_INFO PARTITION reply {words:x?}"));
        let want = PT_INFO | PT_LOCATION_AND_FLAGS;
        if words.len() < 4 || words[0] & want != want {
            return Err(bad());
        }
        let count = (words[1] & 0xff) as usize;
        let present = words[1] & (1 << 8) != 0;
        if !present {
            return Ok(None);
        }
        let partitions = words[4..]
            .as_chunks::<2>()
            .0
            .iter()
            .take(count)
            .map(|[location, flags]| Partition {
                location: *location,
                flags: *flags,
            })
            .collect::<Vec<_>>();
        if partitions.len() != count {
            return Err(bad());
        }
        Ok(Some(PartitionTable {
            unpartitioned_flags: words[3],
            partitions,
        }))
    }

    /// Whether two tables place the same partitions with the same flags and permissions (the unpartitioned space,
    /// ids and names aside).
    pub fn same_partitions(&self, other: &PartitionTable) -> bool {
        self.partitions == other.partitions
    }

    /// The partition that `flash_offset` falls in.
    pub fn partition_at(&self, flash_offset: u32) -> Option<u8> {
        self.partitions
            .iter()
            .position(|p| (p.start()..p.start() + p.size()).contains(&flash_offset))
            .map(|i| i as u8)
    }
}

/// Where the boot ROM would write a UF2 family: the reply to `GET_INFO` UF2_TARGET_PARTITION. In an A/B pair it is
/// the partition that did not boot.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Uf2Target {
    /// A partition: its number and the partition.
    Partition(u8, Partition),
    /// At the blocks' own addresses (no partition table).
    Absolute,
    /// Nowhere.
    None,
}

impl Uf2Target {
    /// From the words of the reply (count word removed).
    pub fn from_get_info(words: &[u32]) -> Result<Self, Error> {
        let bad = || {
            Error::Other(format!(
                "unexpected GET_INFO UF2_TARGET_PARTITION reply {words:x?}"
            ))
        };
        match *words.first().ok_or_else(bad)? {
            0xffff_ffff => Ok(Uf2Target::None),
            0xff => Ok(Uf2Target::Absolute),
            n @ 0..=15 => {
                let [location, flags] = words.get(1..3).ok_or_else(bad)? else {
                    unreachable!()
                };
                Ok(Uf2Target::Partition(
                    n as u8,
                    Partition {
                        location: *location,
                        flags: *flags,
                    },
                ))
            }
            _ => Err(bad()),
        }
    }
}

/// How the chip last booted, `get_sys_info` BOOT_INFO (datasheet 5.4.8.17). It survives a watchdog reboot (into
/// BOOTSEL too), not a reset through the RUN pin or a power cycle.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct BootInfo {
    /// TBYB and update flags of the last normal boot ([boot_info_flag]).
    pub tbyb_and_update: u8,
    /// The partition of the last normal boot: 0..=15, -1 none, -2 slot 0, -3 slot 1, -4 an image.
    pub partition: i8,
    /// Type of the last boot ([boot_type]).
    pub boot_type: u8,
    /// Where [diagnostic](Self::diagnostic) comes from, numbered like [partition](Self::partition).
    pub diagnostic_partition: i8,
    pub diagnostic: u32,
    /// `p0` and `p1` of the last reboot.
    pub reboot_params: [u32; 2],
}

/// [BootInfo::tbyb_and_update] flags.
pub mod boot_info_flag {
    /// The image booted on trial and was not bought yet.
    pub const BUY_PENDING: u8 = 0x1;
    pub const OTP_VERSION_APPLIED: u8 = 0x2;
    /// The other partition's first sector was erased when the image was bought.
    pub const OTHER_ERASED: u8 = 0x4;
}

/// [BootInfo::boot_type] values; [CHAINED](boot_type::CHAINED) may be or-ed into any.
pub mod boot_type {
    pub const NORMAL: u8 = 0;
    pub const BOOTSEL: u8 = 2;
    pub const RAM_IMAGE: u8 = 3;
    pub const FLASH_UPDATE: u8 = 4;
    pub const CHAINED: u8 = 0x80;
}

impl BootInfo {
    /// From the words of a `GET_INFO` SYS reply for [SYS_INFO_BOOT_INFO] (count word removed).
    pub fn from_sys_info(words: &[u32]) -> Result<Self, Error> {
        if words.len() < 5 || words[0] & SYS_INFO_BOOT_INFO == 0 {
            return Err(Error::Other(format!(
                "unexpected GET_INFO SYS BOOT_INFO reply {words:x?}"
            )));
        }
        let [diagnostic_partition, boot_type, partition, tbyb_and_update] = words[1].to_le_bytes();
        Ok(BootInfo {
            tbyb_and_update,
            partition: partition as i8,
            boot_type,
            diagnostic_partition: diagnostic_partition as i8,
            diagnostic: words[2],
            reboot_params: [words[3], words[4]],
        })
    }

    /// The four words `get_sys_info` gives, for a simulated device.
    pub fn words(&self) -> [u32; 4] {
        [
            u32::from_le_bytes([
                self.diagnostic_partition as u8,
                self.boot_type,
                self.partition as u8,
                self.tbyb_and_update,
            ]),
            self.diagnostic,
            self.reboot_params[0],
            self.reboot_params[1],
        ]
    }

    /// The partition of the last normal boot, if it was one.
    pub fn booted_partition(&self) -> Option<u8> {
        (0..=15)
            .contains(&self.partition)
            .then_some(self.partition as u8)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The A/B table of a 2 MiB board: A at 0x2000, B right after, 0x1fb000 each, both Arm Secure only.
    pub(crate) fn ab_block() -> Vec<u8> {
        const ALL: u32 = PERMISSIONS;
        let words = [
            BLOCK_HEADER,
            0x8200_060a,
            ALL,
            ALL | 508 << 13 | 2,
            ALL | 0x20400,
            ALL | 1015 << 13 | 509,
            ALL | 0x20402,
            0x6ff,
            0,
            BLOCK_FOOTER,
        ];
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn block_of_an_ab_table() {
        let table = PartitionTable::from_block(&ab_block()).unwrap();
        assert_eq!(table.partitions.len(), 2);
        let [a, b] = [table.partitions[0], table.partitions[1]];
        assert_eq!((a.start(), a.size()), (0x2000, 0x1f_b000));
        assert_eq!((b.start(), b.size()), (0x1f_d000, 0x1f_b000));
        assert_eq!(a.a_partition(), None);
        assert_eq!(b.a_partition(), Some(0));
        assert_eq!(table.partition_at(0x1f_cfff), Some(0));
        assert_eq!(table.partition_at(0x1f_d000), Some(1));
        assert_eq!(table.partition_at(0x1000), None);
    }

    #[test]
    fn broken_blocks() {
        let good = ab_block();
        assert!(
            PartitionTable::from_block(&good[..36]).is_err(),
            "no footer"
        );
        let mut bad = good.clone();
        bad[4] = 0x42; // another item type
        assert!(PartitionTable::from_block(&bad).is_err());
        let mut bad = good.clone();
        bad[7] = 0x83; // three partitions in an item for two
        assert!(PartitionTable::from_block(&bad).is_err());
        assert!(PartitionTable::from_block(&[0; 40]).is_err());
    }

    #[test]
    fn get_info_partition_reply() {
        let block = PartitionTable::from_block(&ab_block()).unwrap();
        let [a, b] = [block.partitions[0], block.partitions[1]];
        let words = [
            0x11,
            0x102,
            0x1fff_e000,
            PERMISSIONS,
            a.location,
            a.flags,
            b.location,
            b.flags,
        ];
        let table = PartitionTable::from_get_info(&words).unwrap().unwrap();
        assert!(table.same_partitions(&block));
        let none = [0x11, 0, 0x1fff_e000, PERMISSIONS];
        assert_eq!(PartitionTable::from_get_info(&none).unwrap(), None);
        assert!(
            PartitionTable::from_get_info(&[0x01, 0x102, 0, 0]).is_err(),
            "no locations"
        );
        assert!(
            PartitionTable::from_get_info(&words[..6]).is_err(),
            "a partition short"
        );
    }

    #[test]
    fn uf2_target_reply() {
        assert_eq!(
            Uf2Target::from_get_info(&[0xffff_ffff]).unwrap(),
            Uf2Target::None
        );
        assert_eq!(
            Uf2Target::from_get_info(&[0xff, 0, 0]).unwrap(),
            Uf2Target::Absolute
        );
        let Uf2Target::Partition(1, b) =
            Uf2Target::from_get_info(&[1, 1015 << 13 | 509, 0x20402]).unwrap()
        else {
            panic!()
        };
        assert_eq!(b.start(), 0x1f_d000);
        assert!(Uf2Target::from_get_info(&[1]).is_err());
        assert!(Uf2Target::from_get_info(&[16, 0, 0]).is_err());
    }

    #[test]
    fn boot_info_round_trip() {
        let info = BootInfo {
            tbyb_and_update: boot_info_flag::BUY_PENDING,
            partition: 1,
            boot_type: boot_type::FLASH_UPDATE,
            diagnostic_partition: -1,
            diagnostic: 0x1234,
            reboot_params: [0, 0xb007_5e02],
        };
        let mut words = vec![SYS_INFO_BOOT_INFO];
        words.extend(info.words());
        assert_eq!(words[1], 0x0101_04ff);
        assert_eq!(BootInfo::from_sys_info(&words).unwrap(), info);
        assert_eq!(info.booted_partition(), Some(1));
        assert!(BootInfo::from_sys_info(&words[..4]).is_err());
    }
}
