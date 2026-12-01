//! Boot-protocol record and protocol-neutral boot-info access.
//!
//! The x86_64 trampoline (`boot.s`) is entered by one of two loaders —
//! a multiboot2 loader (`_start`) or QEMU's PVH direct-boot ELF loader
//! (`pvh_start`) — and both hand `entry.rs` a magic plus a
//! boot-info physical address. `entry.rs` validates the magic and
//! records the protocol here, exactly once, before `kernel_main` runs.
//!
//! Consumers (the `tairix-kernel` boot pipeline and the SMP QEMU
//! verticals) then obtain a [`BootData`] via [`BootData::load`] and read
//! the memory map and RSDP through it without caring which loader
//! booted the machine. This is the one place the two protocols are told
//! apart; a third copy of the dispatch is forbidden duplication.

use core::ops::Range;
use core::sync::atomic::{AtomicU8, Ordering};

use crate::{acpi, multiboot2, paging, pvh};

/// Which loader entered the kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootProtocol {
    /// A multiboot2 loader entered `_start`.
    Multiboot2,
    /// QEMU's `-kernel` PVH ELF loader entered `pvh_start`.
    Pvh,
}

const PROTO_UNSET: u8 = 0;
const PROTO_MULTIBOOT2: u8 = 1;
const PROTO_PVH: u8 = 2;

/// The recorded protocol. Written exactly once by [`record`] on the BSP
/// before `kernel_main`; read-only afterwards (APs included).
static PROTOCOL: AtomicU8 = AtomicU8::new(PROTO_UNSET);

/// A second [`record`] call — the boot path runs once, so this is a
/// boot-path defect the caller must fail closed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlreadyRecorded;

/// Record the protocol the trampoline was entered by. Called exactly
/// once, by the `entry.rs` boot stub, before `kernel_main`; a second
/// call is refused so the record can never be rewritten.
pub fn record(protocol: BootProtocol) -> Result<(), AlreadyRecorded> {
    record_in(&PROTOCOL, protocol)
}

/// The protocol the machine booted with, or `None` before [`record`]
/// (e.g. on a host unit-test build, where no trampoline ran).
#[must_use]
pub fn protocol() -> Option<BootProtocol> {
    protocol_in(&PROTOCOL)
}

/// [`record`] against an injected slot (unit-testable without touching
/// the process-global static).
fn record_in(slot: &AtomicU8, protocol: BootProtocol) -> Result<(), AlreadyRecorded> {
    let raw = match protocol {
        BootProtocol::Multiboot2 => PROTO_MULTIBOOT2,
        BootProtocol::Pvh => PROTO_PVH,
    };
    slot.compare_exchange(PROTO_UNSET, raw, Ordering::Release, Ordering::Relaxed)
        .map(|_| ())
        .map_err(|_| AlreadyRecorded)
}

/// [`protocol`] against an injected slot.
fn protocol_in(slot: &AtomicU8) -> Option<BootProtocol> {
    match slot.load(Ordering::Acquire) {
        PROTO_MULTIBOOT2 => Some(BootProtocol::Multiboot2),
        PROTO_PVH => Some(BootProtocol::Pvh),
        _ => None,
    }
}

/// Why [`BootData::load`] refused the boot-info blob.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootDataError {
    /// No protocol was recorded — the trampoline never ran (or the
    /// entry magic was invalid, which `entry.rs` already fails on).
    NoProtocolRecorded,
    /// The multiboot2 record failed structural validation.
    Multiboot2(multiboot2::ParseError),
    /// The PVH start-info record or its memory-map table failed
    /// structural validation.
    Pvh(pvh::ParseError),
    /// The record, or a table it points at, lies outside the direct
    /// physical map.
    Unmapped,
}

/// Protocol-neutral view of the loader-provided boot information.
#[derive(Debug, Clone, Copy)]
pub enum BootData<'a> {
    /// Multiboot2 tag stream.
    Multiboot2 {
        /// The validated tag stream.
        info: multiboot2::BootInfo<'a>,
        /// Where the stream lies, physically.
        at: u64,
        /// The stream's length in bytes, its `total_size`.
        len: u64,
    },
    /// PVH start-info record plus its memory-map table (QEMU `-kernel`
    /// path).
    Pvh {
        /// The validated version-1 start-info fields.
        start_info: pvh::StartInfo,
        /// The validated memory-map table the record points at.
        memmap: pvh::MemoryMap<'a>,
        /// Where the start-info record lies, physically.
        at: u64,
    },
}

impl BootData<'static> {
    /// Build the protocol-neutral view from the verbatim boot-info
    /// pointer the trampoline handed `kernel_main`.
    ///
    /// Dispatches on the protocol [`record`]ed at entry and validates
    /// the whole blob before returning — fail closed on any structural
    /// defect.
    ///
    /// # Safety
    ///
    /// `boot_info` must be the verbatim address the boot trampoline
    /// passed to `kernel_main` (`boot.s` SAFETY-INVARIANT 7). Nothing may
    /// write the blob or a table it points at while the view is in use;
    /// each is read through the direct map, and one outside it refused.
    pub unsafe fn load(boot_info: u64) -> Result<Self, BootDataError> {
        match protocol().ok_or(BootDataError::NoProtocolRecorded)? {
            BootProtocol::Multiboot2 => {
                // The record's first 4 bytes are `total_size`; bound the
                // full slice by it, then let the validator re-check the
                // structure.
                //
                // SAFETY: the caller's contract above.
                let header = unsafe { paging::physmap_slice(boot_info, 8) }
                    .ok_or(BootDataError::Unmapped)?;
                let total_size = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
                // SAFETY: same contract; `total_size` is the loader's
                // stated length of its own record, which the validator
                // re-bounds.
                let bytes = unsafe { paging::physmap_slice(boot_info, total_size as usize) }
                    .ok_or(BootDataError::Unmapped)?;
                multiboot2::BootInfo::parse(bytes)
                    .map(|info| BootData::Multiboot2 {
                        info,
                        at: boot_info,
                        len: u64::from(total_size),
                    })
                    .map_err(BootDataError::Multiboot2)
            }
            BootProtocol::Pvh => {
                // SAFETY: the caller's contract above.
                let bytes = unsafe { paging::physmap_slice(boot_info, pvh::START_INFO_V1_LEN) }
                    .ok_or(BootDataError::Unmapped)?;
                let start_info = pvh::StartInfo::parse(bytes).map_err(BootDataError::Pvh)?;
                // `parse` guaranteed `memmap_paddr != 0` and a non-zero,
                // non-overflowing entry count.
                let len = start_info
                    .memmap_len_bytes()
                    .ok_or(BootDataError::Pvh(pvh::ParseError::Truncated))?;
                // SAFETY: same contract; `len` is the loader's stated table
                // length, which the validator re-bounds.
                let table = unsafe { paging::physmap_slice(start_info.memmap_paddr, len) }
                    .ok_or(BootDataError::Unmapped)?;
                let memmap = pvh::MemoryMap::parse(table, start_info.memmap_entries)
                    .map_err(BootDataError::Pvh)?;
                Ok(BootData::Pvh {
                    start_info,
                    memmap,
                    at: boot_info,
                })
            }
        }
    }
}

impl<'a> BootData<'a> {
    /// The kernel command line the loader passed, if it passed one that is
    /// UTF-8 and, from a PVH loader, ends within [`pvh::COMMAND_LINE_MAX`]
    /// bytes of RAM the loader's own memory map reports, inside the direct
    /// map.
    ///
    /// A PVH loader's text lies in memory the frame allocator later reuses,
    /// so a caller that keeps it keeps a copy.
    ///
    /// # Safety
    ///
    /// Same contract as [`BootData::load`].
    #[must_use]
    pub unsafe fn command_line(&self) -> Option<&'a str> {
        match self {
            BootData::Multiboot2 { info, .. } => info.command_line(),
            BootData::Pvh {
                start_info, memmap, ..
            } => {
                let start = start_info.cmdline_paddr;
                if start == 0 {
                    return None;
                }
                let end = memmap
                    .ram_end(start)?
                    .min(paging::physmap_bytes())
                    .min(start.saturating_add(pvh::COMMAND_LINE_MAX as u64));
                let len = usize::try_from(end.checked_sub(start)?).ok()?;
                // SAFETY: the `len` bytes from `start` are RAM the loader's
                // own map reports, so reading them touches no device, and the
                // function contract keeps them unwritten.
                let bytes = unsafe { paging::physmap_slice(start, len) }?;
                pvh::command_line(bytes)
            }
        }
    }
}

impl BootData<'_> {
    /// The physical ranges of loader memory the view reads: the multiboot2
    /// tag stream, or the PVH start-info record and its memory-map table. A
    /// firmware map reports that memory usable, so the boot reserves it before
    /// it hands any frame out.
    #[must_use]
    pub fn record_ranges(&self) -> [Range<u64>; 2] {
        match *self {
            BootData::Multiboot2 { at, len, .. } => [at..at.saturating_add(len), 0..0],
            BootData::Pvh { start_info, at, .. } => {
                let start_info_len = u64::try_from(pvh::START_INFO_V1_LEN).unwrap_or(u64::MAX);
                let table = start_info
                    .memmap_len_bytes()
                    .and_then(|len| u64::try_from(len).ok())
                    .unwrap_or(0);
                [
                    at..at.saturating_add(start_info_len),
                    start_info.memmap_paddr..start_info.memmap_paddr.saturating_add(table),
                ]
            }
        }
    }

    /// Locate and validate the ACPI RSDP, whichever protocol delivered
    /// it. A PVH loader that publishes no usable `rsdp_paddr` (QEMU's
    /// direct-boot start-info stopped carrying one) falls back to the
    /// ACPI 6.5 §5.2.5.1 scan of the legacy BIOS window the machine
    /// firmware publishes the RSDP in. `None` when neither source
    /// yields a record that passes validation — fail closed.
    ///
    /// # Safety
    ///
    /// Same contract as [`BootData::load`], over [`acpi::RSDP_V2_LEN`]
    /// bytes at the PVH `rsdp_paddr` and the [`acpi::LEGACY_REGION_LEN`]
    /// bytes at [`acpi::LEGACY_REGION_BASE`], both read through the direct
    /// map.
    #[must_use]
    pub unsafe fn validated_rsdp(&self) -> Option<acpi::Rsdp> {
        match self {
            BootData::Multiboot2 { info, .. } => acpi::Rsdp::validate(info.rsdp()?).ok(),
            BootData::Pvh { start_info, .. } => {
                if start_info.rsdp_paddr != 0 {
                    // SAFETY: the function contract; the v2 length is the
                    // widest form and `Rsdp::validate` re-checks both
                    // checksums.
                    let bytes =
                        unsafe { paging::physmap_slice(start_info.rsdp_paddr, acpi::RSDP_V2_LEN) };
                    if let Some(rsdp) = bytes.and_then(|bytes| acpi::Rsdp::validate(bytes).ok()) {
                        return Some(rsdp);
                    }
                }
                // SAFETY: the function contract, over firmware-populated
                // memory; `find_rsdp` checksum-validates every candidate
                // before accepting it.
                let region = unsafe {
                    paging::physmap_slice(acpi::LEGACY_REGION_BASE, acpi::LEGACY_REGION_LEN)
                }?;
                acpi::find_rsdp(region).map(|(_, rsdp)| rsdp)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PVH command line outside the RAM the loader's map reports is never
    /// read: no RAM entry holds this address.
    #[test]
    fn a_pvh_command_line_outside_ram_is_not_read() {
        let memmap = [0u8; pvh::MEMMAP_ENTRY_LEN];
        let boot = BootData::Pvh {
            start_info: pvh::StartInfo {
                version: 1,
                cmdline_paddr: 0x9_F000,
                rsdp_paddr: 0,
                memmap_paddr: 0x9_E000,
                memmap_entries: 1,
            },
            memmap: pvh::MemoryMap::parse(&memmap, 1).unwrap(),
            at: 0x9_D000,
        };
        // SAFETY: the map reports no RAM, so no byte is read.
        assert_eq!(unsafe { boot.command_line() }, None);
    }

    /// The view names the loader memory it reads, so the boot can reserve it.
    #[test]
    fn the_record_ranges_are_the_loader_memory_the_view_reads() {
        // The parser refuses a stream off the 8-byte boundary a loader places it on.
        #[repr(C, align(8))]
        struct Stream([u8; 64]);
        let mut buf = Stream([0; 64]);
        let stream = tairix_multiboot2::InfoBuilder::new(&mut buf.0)
            .unwrap()
            .finish();
        let len = u64::try_from(stream.len()).unwrap();
        let boot = BootData::Multiboot2 {
            info: multiboot2::BootInfo::parse(stream).unwrap(),
            at: 0x1_0000,
            len,
        };
        assert_eq!(boot.record_ranges(), [0x1_0000..0x1_0000 + len, 0..0]);

        let memmap = [0u8; 2 * pvh::MEMMAP_ENTRY_LEN];
        let boot = BootData::Pvh {
            start_info: pvh::StartInfo {
                version: 1,
                cmdline_paddr: 0,
                rsdp_paddr: 0,
                memmap_paddr: 0x9_E000,
                memmap_entries: 2,
            },
            memmap: pvh::MemoryMap::parse(&memmap, 2).unwrap(),
            at: 0x9_D000,
        };
        let table = u64::try_from(2 * pvh::MEMMAP_ENTRY_LEN).unwrap();
        let start_info = u64::try_from(pvh::START_INFO_V1_LEN).unwrap();
        assert_eq!(
            boot.record_ranges(),
            [0x9_D000..0x9_D000 + start_info, 0x9_E000..0x9_E000 + table]
        );
    }

    #[test]
    fn record_is_set_once_and_readable() {
        let slot = AtomicU8::new(PROTO_UNSET);
        assert_eq!(protocol_in(&slot), None);
        assert_eq!(record_in(&slot, BootProtocol::Pvh), Ok(()));
        assert_eq!(protocol_in(&slot), Some(BootProtocol::Pvh));
    }

    #[test]
    fn second_record_fails_closed() {
        let slot = AtomicU8::new(PROTO_UNSET);
        assert_eq!(record_in(&slot, BootProtocol::Multiboot2), Ok(()));
        assert_eq!(record_in(&slot, BootProtocol::Pvh), Err(AlreadyRecorded));
        // The first record survives the rejected second attempt.
        assert_eq!(protocol_in(&slot), Some(BootProtocol::Multiboot2));
    }
}
