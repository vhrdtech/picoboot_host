# picoboot_host features and roadmap

This file is the single source of truth for what picoboot_host does, what is broken and what is planned, for
humans and AI agents alike. [CHANGELOG.md](CHANGELOG.md) records what changed and when; this file records the
current state.

Last full review: 15 Oct 2026 (extracted from [wire_weaver](https://github.com/vhrdtech/wire_weaver) `ww_picoboot`,
commit `731f83f`, CLT-21).

## How to use this file

- **Status** of each item:
  - ✅ done
  - 🚧 in progress or partially done (the note says what is missing)
  - 🐛 implemented, but with known bugs
  - 📋 planned
  - 💡 idea, not committed to
- **IDs** (`PROTO-1`, `IMG-2`) are stable: never renumber or reuse one. New items take the next free number of
  their area. Use the ID in commit messages, CHANGELOG entries and code `TODO`s (`// TODO(IMG-3): ...`).
- Items are grouped by area. Each area lists what works first, then open items by priority.
- When finishing work, update the item in the same commit: mark it done, add a pointer (module, test), move it up
  to the done items of its area. Don't delete done items.
- A bug found but not fixed gets an entry with the input that triggers it.

## Protocol (`PROTO`)

- ✅ **PROTO-1 Command framing** — `proto::Cmd` encode/decode, the 32-byte command packet, magic, token,
  `CmdStatus` (`IF_CMD_STATUS` reply), `Status` (device refusal reasons).
- ✅ **PROTO-2 Sans-IO core** — `Picoboot<I: PicobootIo>` (`client.rs`) talks only through `io::PicobootIo`
  (`bulk_out`/`bulk_in`/`reset_interface`/`cmd_status`); `usb::NusbIo` and `sim::SimRp2350` are the two
  implementations. A stall is turned into `Error::Command { cmd, status }` with the device's actual reason,
  automatically (the interface is reset first).
- ✅ **PROTO-3 Core commands** — `EXCLUSIVE_ACCESS`, `EXIT_XIP`, `FLASH_ERASE`, `WRITE`, `READ`, `REBOOT2`
  (RP2350: `Normal` / `FlashUpdate { base }` / `Bootsel`), `GET_INFO` SYS (`get_sys_info`, `chip_id`).
- ✅ **PROTO-7 RP2350 partition tables, A/B target, boot info** (`partition.rs`) — `Picoboot::get_info` for any
  `GET_INFO` type; `partition_table()` (`PARTITION`, `PT_INFO | LOCATION_AND_FLAGS`, `None` without a table),
  `uf2_target(family)` (`UF2_TARGET_PARTITION`: the partition of an A/B pair that did not boot), `boot_info()`
  (SYS `BOOT_INFO`: TBYB flags, partition and type of the last boot, the last reboot's parameters, which a firmware
  can use to say why it entered BOOTSEL). `PartitionTable::from_block` reads a `PARTITION_TABLE` block as a
  firmware carries it. Tested on the simulator and on an RP2350 A2 (truekeys, 15 Dec 2026).
- 📋 **PROTO-4 RP2040 `REBOOT`** — only `REBOOT2` (RP2350) is implemented; the RP2040 uses the plain `REBOOT` with
  a program counter / stack pointer instead.
- 📋 **PROTO-5 OTP read/write** — RP2350 `OTP_READ` / `OTP_WRITE` aren't implemented.
- 📋 **PROTO-6 `EXEC` / `VECTORIZE_FLASH`** — RP2040-only commands, not implemented.

## Images (`IMG`)

- ✅ **IMG-1 UF2 parsing** (`image.rs`) — family filter, RP2350-E10 dummy block skipped, adjacent blocks merged
  into non-overlapping segments, overlap is an error.
- ✅ **IMG-2 Raw binary images** — `Image::from_bin(addr, data)`.
- ✅ **IMG-3 Sector computation** — `Image::sectors()`: the touched sectors, erased (`0xFF`) bytes outside the
  image filled in, for `Picoboot::flash`'s erase/write/verify loop.
- ✅ **IMG-4 ELF images** — `Image::from_elf(bytes)` (feature `elf`, `image.rs`): the `PT_LOAD` segments of a
  32-bit ELF, taken by physical address (`p_paddr`, the flash load address) rather than `p_vaddr` (where a RAM-
  resident segment runs from), so `.data` segments copied to RAM at startup land at their flash LMA. Segments with
  no file bytes (`NOLOAD`, pure `.bss`) are skipped, and so are segments whose file bytes hold no allocated section
  with contents (`rust-lld` gives a `.bss` segment file bytes when an empty `PROGBITS` section such as embassy's
  RP2350 `.end_block` follows it). A load segment with file bytes outside the flash XIP window
  (`0x1000_0000..0x2000_0000`, same on RP2040 and RP2350) is an error; a RAM-only image isn't supported (💡 IMG-5).
  Parsed with `object` (`read_core` + `elf`, default features off): no `-sys` crate, pure Rust.
- 🧪 **IMG-6 Images for a partition** — `Image::into_partition(start, size)` moves an image linked at the XIP base
  (as an RP2350 runs the partition it boots, datasheet 5.1.19) to the partition's flash offset, an error when it does
  not fit; `Image::partition_table_from_elf` (feature `elf`) reads the firmware's own table from its
  `.rp_partition_table` section, which is not loaded with the image.
- 💡 **IMG-5 RAM-load images** — an ELF (or other image) meant to run from RAM, loaded and started directly rather
  than written to flash. `Image::from_elf` currently errors on a `PT_LOAD` segment outside flash instead.

## Flashing (`FLASH`)

- ✅ **FLASH-1 Orchestrated flash + verify** — `Picoboot::flash()`: `exclusive_access` + `exit_xip`, erase the
  touched sectors, write page by page (skipping already-erased pages), read back and verify, release exclusive
  access, with a `Progress` callback (`Stage::{Erase,Write,Verify}`, bytes done/total) for a progress bar.

## USB (`USB`)

- ✅ **USB-1 Device discovery** (`usb.rs`, feature `usb`) — `list`, `find` (by serial, exact match ignoring
  case), `open`, `open_by_serial`, claiming the vendor-class interface with two bulk endpoints, `IF_RESET` on
  connect.
- 📋 **USB-2 Linux kernel driver detach** — on Linux, a kernel driver claiming the interface isn't detached
  automatically (unlike some other PICOBOOT implementations); claiming fails instead. Low priority: BOOTSEL mode
  doesn't normally attract a kernel driver.

## Tests (`TEST`)

- ✅ **TEST-1 Simulated boot ROM** (`sim.rs`, feature `sim`) — `SimRp2350`: command/data/status phases, stalls on
  refused commands, NOR-flash write semantics (programming only clears bits), `fail_next` to inject a refusal.
  Covers flash+verify+reboot, chip id, refusal recovery, a write without erase failing verify, flashing an ELF
  image (feature `elf`). It loads a partition table from flash offset 0 on `reset()`, answers `GET_INFO`
  `PARTITION` and `UF2_TARGET_PARTITION` (Arm Secure only; the A/B choice from the last boot's partition) and
  `BOOT_INFO` (`set_boot_info`).
- ✅ **TEST-2 `just test` / `just lint` exercise every feature** — `sim` and `elf` aren't in `default`
  (`Cargo.toml`), so without `--all-features` the test binary doesn't even compile `sim.rs` or the `elf`-gated
  tests in `image.rs`, and `cargo clippy --all-targets` misses them the same way. `justfile`'s `test` and `lint`
  recipes, and the commands in `AGENTS.md`, now pass `--all-features`.

## Dropped and superseded

(none yet)
