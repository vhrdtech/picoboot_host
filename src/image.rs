//! Firmware images to write: UF2 files and raw binaries, as segments of flash addresses and bytes.

use crate::Error;
#[cfg(feature = "elf")]
use crate::proto::SRAM_BASE;
use crate::proto::{FLASH_BASE, FLASH_PAGE_SIZE, FLASH_SECTOR_SIZE};

const UF2_BLOCK_SIZE: usize = 512;
const UF2_MAGIC_START0: u32 = 0x0A32_4655;
const UF2_MAGIC_START1: u32 = 0x9E5D_5157;
const UF2_MAGIC_END: u32 = 0x0AB1_6F30;
const UF2_FLAG_NOT_MAIN_FLASH: u32 = 0x0000_0001;
const UF2_FLAG_FAMILY_ID_PRESENT: u32 = 0x0000_2000;

/// UF2 family ids of Raspberry Pi chips.
pub mod family {
    pub const RP2040: u32 = 0xe48b_ff56;
    /// Not a chip: blocks placed at their absolute address whatever the partition table says.
    pub const ABSOLUTE: u32 = 0xe48b_ff57;
    /// Not a chip: data blocks.
    pub const DATA: u32 = 0xe48b_ff58;
    /// RP2350 Arm Secure images.
    pub const RP2350_ARM_S: u32 = 0xe48b_ff59; // spirit-level: allow(exact-units-quantity) _S is Arm Secure, not seconds
    /// RP2350 RISC-V images.
    pub const RP2350_RISCV: u32 = 0xe48b_ff5a;
    /// RP2350 Arm Non-secure images.
    pub const RP2350_ARM_NS: u32 = 0xe48b_ff5b; // spirit-level: allow(exact-units-quantity) _NS is Arm Non-secure, not nanoseconds
}

/// The ELF section with an RP2350 firmware's partition table: not loaded with the image (an `INFO` section), as the
/// table lives in flash outside the image's partition.
pub const PARTITION_TABLE_SECTION: &str = ".rp_partition_table";

/// Address of the dummy block picotool adds to RP2350 UF2 files against erratum RP2350-E10; it is not part of the
/// image and is skipped.
const RP2350_E10_DUMMY_ADDR: u32 = 0x10ff_ff00;

/// A contiguous run of bytes at a flash address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub addr: u32,
    pub data: Vec<u8>,
}

/// A firmware image: non-overlapping segments in flash, sorted by address.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Image {
    pub segments: Vec<Segment>,
}

impl Image {
    /// A raw binary written at `addr` (usually [FLASH_BASE]).
    pub fn from_bin(addr: u32, data: Vec<u8>) -> Result<Self, Error> {
        let mut image = Image::default();
        image.add(addr, &data)?;
        Ok(image)
    }

    /// The flash blocks of a UF2 file. Blocks not meant for main flash and the RP2350-E10 dummy block are skipped.
    /// `families`: the family ids to take, or all when empty; a file with blocks of none of them is an error.
    pub fn from_uf2(bytes: &[u8], families: &[u32]) -> Result<Self, Error> {
        if bytes.is_empty() || !bytes.len().is_multiple_of(UF2_BLOCK_SIZE) {
            return Err(Error::Image(format!(
                "UF2 file size {} is not a multiple of {UF2_BLOCK_SIZE}",
                bytes.len()
            )));
        }
        let mut image = Image::default();
        let mut seen_families = vec![];
        for (i, block) in bytes.as_chunks::<UF2_BLOCK_SIZE>().0.iter().enumerate() {
            let word = |at: usize| u32::from_le_bytes(block[at..at + 4].try_into().unwrap());
            if word(0) != UF2_MAGIC_START0
                || word(4) != UF2_MAGIC_START1
                || word(UF2_BLOCK_SIZE - 4) != UF2_MAGIC_END
            {
                return Err(Error::Image(format!("UF2 block {i}: bad magic")));
            }
            let flags = word(8);
            let addr = word(12);
            let len = word(16) as usize;
            if flags & UF2_FLAG_NOT_MAIN_FLASH != 0 {
                continue;
            }
            let family = (flags & UF2_FLAG_FAMILY_ID_PRESENT != 0).then(|| word(28));
            if family == Some(family::ABSOLUTE) && addr == RP2350_E10_DUMMY_ADDR {
                continue;
            }
            if let Some(f) = family
                && !seen_families.contains(&f)
            {
                seen_families.push(f);
            }
            if !families.is_empty() && !family.is_some_and(|f| families.contains(&f)) {
                continue;
            }
            if len > 476 {
                return Err(Error::Image(format!(
                    "UF2 block {i}: payload size {len} > 476"
                )));
            }
            image.add(addr, &block[32..32 + len])?;
        }
        if image.segments.is_empty() {
            return Err(Error::Image(format!(
                "UF2 file has no flash blocks for families {families:x?} (found {seen_families:x?})"
            )));
        }
        Ok(image)
    }

    /// The flash `PT_LOAD` segments of an ELF file, by physical address (`p_paddr`, the load address a segment is
    /// placed at — as opposed to `p_vaddr`, the address it runs from, for a segment copied to RAM at startup).
    /// Segments with no file bytes (`NOLOAD`, pure `.bss`) are skipped, and so are segments whose file bytes hold no
    /// section with contents: `rust-lld` gives a `.bss` segment file bytes when an empty `PROGBITS` section follows
    /// it in the linker script (embassy's RP2350 `.end_block`). A load segment with contents outside flash is an
    /// error (a RAM-only image isn't supported yet, IMG-5).
    #[cfg(feature = "elf")]
    pub fn from_elf(bytes: &[u8]) -> Result<Self, Error> {
        use object::elf::{PT_LOAD, SHF_ALLOC, SHT_NOBITS};
        use object::read::elf::{ElfFile32, ProgramHeader, SectionHeader};
        use object::{Endianness, FileKind};

        let kind = FileKind::parse(bytes).map_err(|e| Error::Image(format!("ELF: {e}")))?;
        if kind != FileKind::Elf32 {
            return Err(Error::Image(format!(
                "ELF: {kind:?} isn't supported, RP2040/RP2350 firmware is always 32-bit"
            )));
        }
        let elf =
            ElfFile32::<Endianness>::parse(bytes).map_err(|e| Error::Image(format!("ELF: {e}")))?;
        let endian = elf.endian();
        let sections = elf.elf_section_table();
        let mut image = Image::default();
        for seg in elf.elf_program_headers() {
            if seg.p_type(endian) != PT_LOAD {
                continue;
            }
            let filesz = seg.p_filesz(endian);
            if filesz == 0 {
                continue;
            }
            let offset = seg.p_offset(endian);
            let has_contents = sections.iter().any(|section| {
                let start = section.sh_offset(endian);
                section.sh_type(endian) != SHT_NOBITS
                    && section.sh_flags(endian).0 & SHF_ALLOC.0 != 0
                    && section.sh_size(endian) != 0
                    && start >= offset
                    && start < offset + filesz
            });
            // without section headers the segment's file bytes are all there is to go by
            if !sections.is_empty() && !has_contents {
                continue;
            }
            let paddr = seg.p_paddr(endian);
            if !(FLASH_BASE..SRAM_BASE).contains(&paddr) {
                return Err(Error::Image(format!(
                    "ELF: a load segment at {paddr:#010x} ({filesz} bytes) is not in flash (the XIP window is \
                     {FLASH_BASE:#010x}..{SRAM_BASE:#010x}); a RAM-only image isn't supported"
                )));
            }
            let data = seg.data(endian, bytes).map_err(|()| {
                Error::Image(format!(
                    "ELF: the load segment at {paddr:#010x} reaches past the end of the file"
                ))
            })?;
            image.add(paddr, data)?;
        }
        if image.segments.is_empty() {
            return Err(Error::Image(
                "ELF: no PT_LOAD segment with file bytes in flash".into(),
            ));
        }
        Ok(image)
    }

    /// The partition table an RP2350 firmware brings along: the contents of its ELF section [PARTITION_TABLE_SECTION],
    /// a `PARTITION_TABLE` block for flash offset 0; `None` without that section.
    #[cfg(feature = "elf")]
    pub fn partition_table_from_elf(bytes: &[u8]) -> Result<Option<Vec<u8>>, Error> {
        use object::{Object, ObjectSection};

        let elf = object::File::parse(bytes).map_err(|e| Error::Image(format!("ELF: {e}")))?;
        let Some(section) = elf.section_by_name(PARTITION_TABLE_SECTION) else {
            return Ok(None);
        };
        let data = section
            .data()
            .map_err(|e| Error::Image(format!("ELF: {PARTITION_TABLE_SECTION}: {e}")))?;
        Ok(Some(data.to_vec()))
    }

    /// Add bytes at `addr`, merged with an adjacent segment; overlapping an existing one is an error.
    pub fn add(&mut self, addr: u32, data: &[u8]) -> Result<(), Error> {
        if data.is_empty() {
            return Ok(());
        }
        let end = addr as u64 + data.len() as u64;
        if addr < FLASH_BASE || end > u32::MAX as u64 {
            return Err(Error::Image(format!(
                "{} bytes at {addr:#010x} are outside flash",
                data.len()
            )));
        }
        let pos = self.segments.partition_point(|s| s.addr < addr);
        if let Some(next) = self.segments.get(pos)
            && end > next.addr as u64
        {
            return Err(Error::Image(format!(
                "data at {addr:#010x} overlaps data at {:#010x}",
                next.addr
            )));
        }
        if pos > 0 {
            let prev = &mut self.segments[pos - 1];
            let prev_end = prev.addr as u64 + prev.data.len() as u64;
            if prev_end > addr as u64 {
                return Err(Error::Image(format!(
                    "data at {addr:#010x} overlaps data at {:#010x}",
                    prev.addr
                )));
            }
            if prev_end == addr as u64 {
                prev.data.extend_from_slice(data);
                if self
                    .segments
                    .get(pos)
                    .is_some_and(|next| next.addr as u64 == end)
                {
                    let next = self.segments.remove(pos);
                    self.segments[pos - 1].data.extend(next.data);
                }
                return Ok(());
            }
        }
        if let Some(next) = self.segments.get_mut(pos)
            && next.addr as u64 == end
        {
            let mut joined = data.to_vec();
            joined.append(&mut next.data);
            next.addr = addr;
            next.data = joined;
            return Ok(());
        }
        self.segments.insert(
            pos,
            Segment {
                addr,
                data: data.to_vec(),
            },
        );
        Ok(())
    }

    /// The image moved into a partition at `start` (a flash offset): an RP2350 runs the partition it boots from at
    /// [FLASH_BASE] (address translation, datasheet 5.1.19), so a firmware for a partition is linked at
    /// [FLASH_BASE] and written at `FLASH_BASE + start`. An error when it does not fit in `size` bytes.
    pub fn into_partition(mut self, start: u32, size: u32) -> Result<Self, Error> {
        let end = self
            .segments
            .last()
            .map_or(FLASH_BASE as u64, |s| s.addr as u64 + s.data.len() as u64);
        if end - FLASH_BASE as u64 > size as u64 {
            return Err(Error::Image(format!(
                "the image ends at {end:#010x}, past the {size:#x} bytes of the partition at {start:#x}"
            )));
        }
        for s in &mut self.segments {
            s.addr += start;
        }
        Ok(self)
    }

    /// Image bytes in total.
    pub fn len(&self) -> usize {
        self.segments.iter().map(|s| s.data.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// The flash sectors the image touches, each as a full sector: erased bytes (`0xFF`) where the image has none.
    pub fn sectors(&self) -> Vec<Segment> {
        let sector = FLASH_SECTOR_SIZE as u32;
        let mut sectors: Vec<Segment> = vec![];
        for s in &self.segments {
            let mut addr = s.addr;
            let mut data = &s.data[..];
            while !data.is_empty() {
                let base = addr - addr % sector;
                if sectors.last().is_none_or(|last| last.addr != base) {
                    sectors.push(Segment {
                        addr: base,
                        data: vec![0xFF; FLASH_SECTOR_SIZE],
                    });
                }
                let offset = (addr - base) as usize;
                let n = data.len().min(FLASH_SECTOR_SIZE - offset);
                let last = sectors.last_mut().unwrap();
                last.data[offset..offset + n].copy_from_slice(&data[..n]);
                addr += n as u32;
                data = &data[n..];
            }
        }
        sectors
    }
}

// a sector is a whole number of pages, the writer relies on it
const _: () = assert!(FLASH_SECTOR_SIZE.is_multiple_of(FLASH_PAGE_SIZE));

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// One UF2 block, as picotool writes them.
    pub(crate) fn uf2_block(flags: u32, addr: u32, payload: &[u8], family: u32) -> Vec<u8> {
        let mut b = vec![0u8; UF2_BLOCK_SIZE];
        let mut put = |at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put(0, UF2_MAGIC_START0);
        put(4, UF2_MAGIC_START1);
        put(8, flags);
        put(12, addr);
        put(16, payload.len() as u32);
        put(20, 0);
        put(24, 1);
        put(28, family);
        put(UF2_BLOCK_SIZE - 4, UF2_MAGIC_END);
        b[32..32 + payload.len()].copy_from_slice(payload);
        b
    }

    #[test]
    fn uf2_blocks_merge_and_skip_e10_dummy() {
        let mut file = uf2_block(
            UF2_FLAG_FAMILY_ID_PRESENT,
            RP2350_E10_DUMMY_ADDR,
            &[0xEF; 256],
            family::ABSOLUTE,
        );
        file.extend(uf2_block(
            UF2_FLAG_FAMILY_ID_PRESENT,
            FLASH_BASE + 256,
            &[2; 256],
            family::RP2350_ARM_S,
        ));
        file.extend(uf2_block(
            UF2_FLAG_FAMILY_ID_PRESENT,
            FLASH_BASE,
            &[1; 256],
            family::RP2350_ARM_S,
        ));
        file.extend(uf2_block(
            UF2_FLAG_NOT_MAIN_FLASH,
            0x2000_0000,
            &[3; 256],
            0,
        ));
        let image = Image::from_uf2(&file, &[family::RP2350_ARM_S]).unwrap();
        assert_eq!(image.segments.len(), 1);
        assert_eq!(image.segments[0].addr, FLASH_BASE);
        assert_eq!(&image.segments[0].data[..256], &[1; 256]);
        assert_eq!(&image.segments[0].data[256..], &[2; 256]);

        let err = Image::from_uf2(&file, &[family::RP2040]).unwrap_err();
        assert!(err.to_string().contains("e48bff59"), "{err}");
    }

    /// A `PT_LOAD` program header to build into a test ELF file with [elf32].
    #[cfg(feature = "elf")]
    pub(crate) struct ElfSeg {
        pub paddr: u32,
        pub vaddr: u32,
        pub data: &'static [u8],
        /// Memory size; `> data.len()` for a segment with a zero-filled tail (e.g. `.data` immediately followed by
        /// `.bss` in the same `PT_LOAD`). `0` with empty `data` makes a `NOLOAD`-style segment (pure `.bss`).
        pub memsz: u32,
    }

    /// A section header to build into a test ELF file with [elf32_sections]: it starts at the file bytes of
    /// segment `seg`.
    #[cfg(feature = "elf")]
    pub(crate) struct ElfSection {
        pub name: &'static str,
        pub seg: usize,
        pub sh_type: u32,
        pub flags: u32,
        pub size: u32,
    }

    /// A minimal 32-bit little-endian ELF file (as `arm-none-eabi-gcc`/`rust-lld` produce) with one `PT_LOAD`
    /// segment per `seg`, back to back in the file, and no section headers.
    #[cfg(feature = "elf")]
    pub(crate) fn elf32(segs: &[ElfSeg]) -> Vec<u8> {
        elf32_sections(segs, &[])
    }

    /// [elf32] with a section header table after the segments' bytes: the null section, then `sections`.
    #[cfg(feature = "elf")]
    pub(crate) fn elf32_sections(segs: &[ElfSeg], sections: &[ElfSection]) -> Vec<u8> {
        const EHDR_LEN: u32 = 52;
        const PHDR_LEN: u32 = 32;
        let mut bytes = vec![0u8; (EHDR_LEN + PHDR_LEN * segs.len() as u32) as usize];
        bytes[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        bytes[4] = 1; // ELFCLASS32
        bytes[5] = 1; // ELFDATA2LSB
        bytes[6] = 1; // EV_CURRENT
        bytes[16..18].copy_from_slice(&2u16.to_le_bytes()); // e_type = ET_EXEC
        bytes[18..20].copy_from_slice(&40u16.to_le_bytes()); // e_machine = EM_ARM
        bytes[20..24].copy_from_slice(&1u32.to_le_bytes()); // e_version
        bytes[28..32].copy_from_slice(&EHDR_LEN.to_le_bytes()); // e_phoff
        bytes[40..42].copy_from_slice(&(EHDR_LEN as u16).to_le_bytes()); // e_ehsize
        bytes[42..44].copy_from_slice(&(PHDR_LEN as u16).to_le_bytes()); // e_phentsize
        bytes[44..46].copy_from_slice(&(segs.len() as u16).to_le_bytes()); // e_phnum

        let mut data_off = bytes.len() as u32;
        let mut seg_offsets = Vec::new();
        for (i, seg) in segs.iter().enumerate() {
            seg_offsets.push(data_off);
            let p = (EHDR_LEN + PHDR_LEN * i as u32) as usize;
            bytes[p..p + 4].copy_from_slice(&1u32.to_le_bytes()); // p_type = PT_LOAD
            bytes[p + 4..p + 8].copy_from_slice(&data_off.to_le_bytes()); // p_offset
            bytes[p + 8..p + 12].copy_from_slice(&seg.vaddr.to_le_bytes());
            bytes[p + 12..p + 16].copy_from_slice(&seg.paddr.to_le_bytes());
            bytes[p + 16..p + 20].copy_from_slice(&(seg.data.len() as u32).to_le_bytes()); // p_filesz
            bytes[p + 20..p + 24].copy_from_slice(&seg.memsz.to_le_bytes());
            data_off += seg.data.len() as u32;
        }
        for seg in segs {
            bytes.extend_from_slice(seg.data);
        }
        if !sections.is_empty() {
            const SHDR_LEN: u16 = 40;
            // the section names: the empty name first
            let strtab_off = bytes.len() as u32;
            bytes.push(0);
            let mut name_offsets = vec![];
            for section in sections {
                name_offsets.push(bytes.len() as u32 - strtab_off);
                bytes.extend_from_slice(section.name.as_bytes());
                bytes.push(0);
            }
            let strtab_len = bytes.len() as u32 - strtab_off;
            let shoff = bytes.len() as u32;
            let shnum = sections.len() as u16 + 2;
            bytes[32..36].copy_from_slice(&shoff.to_le_bytes()); // e_shoff
            bytes[46..48].copy_from_slice(&SHDR_LEN.to_le_bytes()); // e_shentsize
            bytes[48..50].copy_from_slice(&shnum.to_le_bytes()); // e_shnum
            bytes[50..52].copy_from_slice(&(shnum - 1).to_le_bytes()); // e_shstrndx: the last one
            bytes.extend_from_slice(&[0; SHDR_LEN as usize]); // the null section
            for (section, name) in sections.iter().zip(name_offsets) {
                let mut shdr = [0u8; SHDR_LEN as usize];
                if !section.name.is_empty() {
                    shdr[0..4].copy_from_slice(&name.to_le_bytes()); // sh_name
                }
                shdr[4..8].copy_from_slice(&section.sh_type.to_le_bytes());
                shdr[8..12].copy_from_slice(&section.flags.to_le_bytes());
                shdr[12..16].copy_from_slice(&segs[section.seg].vaddr.to_le_bytes()); // sh_addr
                shdr[16..20].copy_from_slice(&seg_offsets[section.seg].to_le_bytes()); // sh_offset
                shdr[20..24].copy_from_slice(&section.size.to_le_bytes());
                bytes.extend_from_slice(&shdr);
            }
            let mut strtab = [0u8; SHDR_LEN as usize];
            strtab[4..8].copy_from_slice(&object::elf::SHT_STRTAB.0.to_le_bytes());
            strtab[16..20].copy_from_slice(&strtab_off.to_le_bytes());
            strtab[20..24].copy_from_slice(&strtab_len.to_le_bytes());
            bytes.extend_from_slice(&strtab);
        }
        bytes
    }

    #[cfg(feature = "elf")]
    #[test]
    fn elf_takes_flash_segments_by_physical_address() {
        let file = elf32(&[
            ElfSeg {
                paddr: FLASH_BASE,
                vaddr: FLASH_BASE,
                data: &[1; 16],
                memsz: 16,
            },
            ElfSeg {
                // .data: runs from RAM, loaded from flash right after .text
                paddr: FLASH_BASE + 16,
                vaddr: 0x2000_0000,
                data: &[2; 8],
                memsz: 8,
            },
            ElfSeg {
                // .bss: RAM only, no file bytes, skipped regardless of its (unset) physical address
                paddr: 0,
                vaddr: 0x2000_0008,
                data: &[],
                memsz: 100,
            },
        ]);
        let image = Image::from_elf(&file).unwrap();
        assert_eq!(image.segments.len(), 1);
        assert_eq!(image.segments[0].addr, FLASH_BASE);
        assert_eq!(&image.segments[0].data[..16], &[1; 16]);
        assert_eq!(&image.segments[0].data[16..], &[2; 8]);
    }

    #[cfg(feature = "elf")]
    #[test]
    fn elf_ram_only_load_segment_is_an_error() {
        let file = elf32(&[ElfSeg {
            paddr: 0x2000_0000,
            vaddr: 0x2000_0000,
            data: &[1; 16],
            memsz: 16,
        }]);
        let err = Image::from_elf(&file).unwrap_err();
        assert!(err.to_string().contains("not in flash"), "{err}");
    }

    /// `rust-lld` gives a RAM segment of `.bss` and `.uninit` file bytes when an empty `PROGBITS` section follows
    /// it in the linker script (embassy's RP2350 `.end_block`): no section with contents, nothing to write.
    #[cfg(feature = "elf")]
    #[test]
    fn elf_ram_segment_without_contents_is_skipped() {
        use object::elf::{SHF_ALLOC, SHF_WRITE, SHT_NOBITS, SHT_PROGBITS};
        let alloc = SHF_ALLOC.0 as u32;
        let file = elf32_sections(
            &[
                ElfSeg {
                    paddr: FLASH_BASE,
                    vaddr: FLASH_BASE,
                    data: &[1; 16],
                    memsz: 16,
                },
                ElfSeg {
                    paddr: 0x2007_0000,
                    vaddr: 0x2007_0000,
                    data: &[0; 32],
                    memsz: 32,
                },
            ],
            &[
                ElfSection {
                    name: "",
                    seg: 0,
                    sh_type: SHT_PROGBITS.0,
                    flags: alloc,
                    size: 16,
                },
                ElfSection {
                    name: "",
                    seg: 1,
                    sh_type: SHT_NOBITS.0,
                    flags: alloc | SHF_WRITE.0 as u32,
                    size: 32,
                },
                ElfSection {
                    name: "",
                    // .gnu.sgstubs: empty, at the start of the RAM segment's file bytes
                    seg: 1,
                    sh_type: SHT_PROGBITS.0,
                    flags: alloc,
                    size: 0,
                },
            ],
        );
        let image = Image::from_elf(&file).unwrap();
        assert_eq!(image.segments.len(), 1);
        assert_eq!(image.segments[0].addr, FLASH_BASE);
        assert_eq!(image.segments[0].data, [1; 16]);
    }

    #[cfg(feature = "elf")]
    #[test]
    fn elf_ram_segment_with_contents_is_an_error() {
        use object::elf::{SHF_ALLOC, SHT_PROGBITS};
        let file = elf32_sections(
            &[ElfSeg {
                paddr: 0x2000_0000,
                vaddr: 0x2000_0000,
                data: &[1; 16],
                memsz: 16,
            }],
            &[ElfSection {
                name: "",
                seg: 0,
                sh_type: SHT_PROGBITS.0,
                flags: SHF_ALLOC.0 as u32,
                size: 16,
            }],
        );
        let err = Image::from_elf(&file).unwrap_err();
        assert!(err.to_string().contains("not in flash"), "{err}");
    }

    #[cfg(feature = "elf")]
    #[test]
    fn elf64_is_rejected() {
        let mut magic = vec![0u8; 16];
        magic[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        magic[4] = 2; // ELFCLASS64
        let err = Image::from_elf(&magic).unwrap_err();
        assert!(err.to_string().contains("Elf64"), "{err}");
    }

    #[test]
    fn overlap_is_an_error() {
        let mut image = Image::from_bin(FLASH_BASE, vec![0; 100]).unwrap();
        assert!(image.add(FLASH_BASE + 50, &[1; 10]).is_err());
        image.add(FLASH_BASE + 200, &[1; 10]).unwrap();
        image.add(FLASH_BASE + 100, &[2; 100]).unwrap();
        assert_eq!(image.segments.len(), 1);
        assert_eq!(image.len(), 210);
    }

    #[test]
    fn sectors_cover_the_image() {
        let mut image = Image::from_bin(FLASH_BASE + 4000, vec![7; 200]).unwrap();
        image.add(FLASH_BASE + 3 * 4096, &[9; 4]).unwrap();
        let sectors = image.sectors();
        let addrs: Vec<u32> = sectors.iter().map(|s| s.addr - FLASH_BASE).collect();
        assert_eq!(addrs, [0, 4096, 3 * 4096]);
        assert_eq!(sectors[0].data[3999], 0xFF);
        assert_eq!(sectors[0].data[4000], 7);
        assert_eq!(sectors[1].data[103], 7);
        assert_eq!(sectors[1].data[104], 0xFF);
        assert_eq!(&sectors[2].data[..5], &[9, 9, 9, 9, 0xFF]);
    }

    /// A firmware's partition table rides in a section of its own, outside the image.
    #[cfg(feature = "elf")]
    #[test]
    fn elf_partition_table_section() {
        use object::elf::{SHF_ALLOC, SHT_PROGBITS};
        static TABLE: [u8; 8] = [0xd3, 0xde, 0xff, 0xff, 0x0a, 0x06, 0x00, 0x82];
        let image = ElfSeg {
            paddr: FLASH_BASE,
            vaddr: FLASH_BASE,
            data: &[1; 16],
            memsz: 16,
        };
        let text = ElfSection {
            name: ".text",
            seg: 0,
            sh_type: SHT_PROGBITS.0,
            flags: SHF_ALLOC.0 as u32,
            size: 16,
        };
        let without = elf32_sections(&[image], &[text]);
        assert_eq!(Image::partition_table_from_elf(&without).unwrap(), None);

        let image = ElfSeg {
            paddr: FLASH_BASE,
            vaddr: FLASH_BASE,
            data: &[1; 16],
            memsz: 16,
        };
        let text = ElfSection {
            name: ".text",
            seg: 0,
            sh_type: SHT_PROGBITS.0,
            flags: SHF_ALLOC.0 as u32,
            size: 16,
        };
        let table = ElfSeg {
            paddr: 0,
            vaddr: 0,
            data: &TABLE,
            memsz: 8,
        };
        let pt = ElfSection {
            name: PARTITION_TABLE_SECTION,
            seg: 1,
            sh_type: SHT_PROGBITS.0,
            flags: 0,
            size: 8,
        };
        let with = elf32_sections(&[image, table], &[text, pt]);
        assert_eq!(
            Image::partition_table_from_elf(&with).unwrap().as_deref(),
            Some(&TABLE[..])
        );
    }

    #[test]
    fn into_partition_moves_the_image() {
        let image = Image::from_bin(FLASH_BASE, vec![7; 5000]).unwrap();
        let moved = image.clone().into_partition(0x1f_d000, 0x1f_b000).unwrap();
        assert_eq!(moved.segments[0].addr, FLASH_BASE + 0x1f_d000);
        assert_eq!(moved.len(), 5000);
        let err = image.into_partition(0x2000, 4096).unwrap_err();
        assert!(err.to_string().contains("past the"), "{err}");
    }
}
