//! Translate the firmware-discovered `/memory` window into the canonical
//! [`BootMemoryMap`] the live allocator hand-off consumes
//! (`plans/PI.md` P6c-1).
//!
//! The aarch64 boot path (`aarch64::boot`) discovers the board's RAM
//! window from the device tree — never a fabricated static list. This module turns that `(base, size)` pair and
//! the linker-provided end of the kernel image into the two-region
//! physical map the frame allocator needs (`plans/PI.md` P6c-2): the span
//! from the RAM base through the kernel image + boot heap is
//! [`RegionKind::Reserved`], and the remainder is [`RegionKind::Usable`].
//! This is the aarch64 analogue of the riscv64 boot pipeline's
//! `build_memory_map`, kept as its own pure routine rather than copied
//! (carve-out: each port owns its discovery, but the
//! arithmetic here is self-contained and host-tested).
//!
//! The arithmetic is deliberately free of the architecture crates so it is
//! exercised by host unit tests under `cargo test`: the
//! `aarch64::boot` / `x86_64::boot` modules that call it link the bare-metal-only
//! ports and cannot be host-compiled, so the correctness-critical bounds
//! checks would otherwise never run on the CI host. The module compiles on
//! the bare-metal production builds (where `aarch64::boot` / `x86_64::boot` /
//! `riscv64::boot` consume it) and on any host `cargo test` build (where the
//! tests below consume it), and on no other configuration, so it is never
//! dead code. The single-window `build_memory_map` (aarch64), the direct
//! physical map's sizing and boot record `direct_map_gib` /
//! `log_direct_map` (x86_64 and riscv64), and the page-table carve
//! `carve_frames_from_map` (x86_64, whose four-level map needs tables
//! where an Sv39 root leaf needs none) are each gated to the port(s) that
//! use them.

use tairix_kernel_mem::{BootMemoryMap, PhysAddr};
// Every consumer but the bare `PhysAddr`/`BootMemoryMap` plumbing classifies
// regions: the aarch64 map builder, and the direct-map sizing and carve.
#[cfg(any(
    all(
        freestanding,
        any(kernel_isa = "aarch64", kernel_isa = "x86_64", kernel_isa = "riscv64")
    ),
    test
))]
use tairix_kernel_mem::RegionKind;
// `MemoryRegion` and `PAGE_SIZE` are named only by the aarch64 single-window
// `build_memory_map` and the host tests; the x86_64 carve reads regions
// through `BootMemoryMap` without naming the element type, so the import is
// gated to those configurations to stay free of an unused-import warning.
#[cfg(any(all(freestanding, kernel_isa = "aarch64"), test))]
use tairix_kernel_mem::{MemoryRegion, PAGE_SIZE};

/// Why the discovered RAM window could not be turned into a usable map.
///
/// Each variant is a fail-closed refusal: the boot
/// path records the cause in its audit line and parks rather than
/// handing the allocator a map it cannot trust.
///
/// Produced only by the aarch64 single-window [`build_memory_map`].
#[cfg(any(all(freestanding, kernel_isa = "aarch64"), test))]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum MemoryMapError {
    /// `ram_base + ram_size`, or the page-aligned kernel-image end,
    /// overflowed the 64-bit physical address space.
    AddressOverflow,
    /// The page-aligned end of the kernel image does not fall strictly
    /// inside the discovered RAM window, so no whole usable frame
    /// remains to hand the allocator.
    UsableRegionEmpty,
}

#[cfg(any(all(freestanding, kernel_isa = "aarch64"), test))]
impl MemoryMapError {
    /// Stable cause string for the boot audit line.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::AddressOverflow => "address_overflow",
            Self::UsableRegionEmpty => "usable_region_empty",
        }
    }
}

/// Round `value` up to the next multiple of `align` (a power of two),
/// returning `None` if the rounding would overflow `u64`.
fn align_up(value: u64, align: u64) -> Option<u64> {
    let mask = align - 1;
    value.checked_add(mask).map(|sum| sum & !mask)
}

/// Reserve out of `map` every whole physical frame the firmware blob at
/// `[base, base + len)` occupies (rounded outward to a page boundary).
///
/// A firmware structure the kernel keeps reading *after* the allocator
/// hand-off — the flattened device tree above all — is placed by firmware
/// wherever it likes, and on both the aarch64 `virt`/Pi and riscv64 `virt`
/// boards that landing spot is inside the RAM window the map otherwise marks
/// usable. Left usable, the blob is fair game for the frame allocator *and*
/// is overwritten by the early-boot RAM self-test that writes a word of every
/// usable page (`tairix_kernel_mem::ramtest`) — destroying the tree every later
/// consumer (device discovery, root-storage bind, the QEMU scenarios) still
/// reads. Reserving its frames keeps the blob live for the life of the
/// kernel, exactly as the kernel image is reserved.
///
/// The blob is the one shared definition both DTB-bearing ports call, so the
/// reservation cannot drift between them. A zero-length blob, or a `base +
/// len` / rounding that overflows `u64`, is a no-op (fail closed: a malformed
/// span reserves nothing rather than wrapping into an unrelated region).
#[cfg(any(
    all(freestanding, any(kernel_isa = "aarch64", kernel_isa = "riscv64")),
    test
))]
pub(crate) fn reserve_blob_frames(map: &mut BootMemoryMap, base: u64, len: u64) {
    if len == 0 {
        return;
    }
    let page = tairix_kernel_mem::PAGE_SIZE as u64;
    let frame_start = base & !(page - 1);
    let Some(frame_end) = base.checked_add(len).and_then(|end| align_up(end, page)) else {
        return;
    };
    map.reserve_range(PhysAddr::new(frame_start), PhysAddr::new(frame_end));
}

/// What no device window may name on the machine `fdt` describes: every
/// `/memory` range, which holds the kernel image, with `dedicated` the parts
/// the kernel gave a device. Undescribed where the tree's memory cannot be
/// read or held.
#[cfg(any(
    all(freestanding, any(kernel_isa = "aarch64", kernel_isa = "riscv64")),
    test
))]
#[must_use]
pub fn fdt_system_memory(
    fdt: &tairix_fdt::Fdt<'_>,
    dedicated: alloc::vec::Vec<core::ops::Range<u64>>,
) -> tairix_kernel_core::sysmem::SystemMemory {
    use tairix_kernel_core::sysmem::SystemMemory;
    let mut memory = alloc::vec::Vec::new();
    let mut held = true;
    let read = fdt.each_memory_region(|base, len| {
        held &= memory.try_reserve(1).is_ok();
        if held {
            memory.push(base..base.saturating_add(len));
        }
    });
    if read.is_err() || !held {
        return SystemMemory::undescribed();
    }
    SystemMemory::new(memory, dedicated)
}

#[cfg(any(all(freestanding, kernel_isa = "aarch64"), test))]
use tairix_arch_aarch64::paging::Holding;

/// One bit per gigabyte, as `tairix_arch_api::gigapages` spells it.
#[cfg(any(all(freestanding, kernel_isa = "aarch64"), test))]
type Gigabytes = tairix_arch_api::gigapages::GigapageMask;

/// The board typed into the direct map.
#[cfg(any(all(freestanding, kernel_isa = "aarch64"), test))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TypedBoard {
    /// The gigabytes that hold registers.
    pub(crate) registers: Gigabytes,
    /// The RAM windows the allocator may use: what of the discovered ones
    /// the map covers as RAM.
    pub(crate) ram_windows: alloc::vec::Vec<(u64, u64)>,
}

/// Type the direct map through `reveal`, which types a mask as asked and
/// answers which of it now holds that type: the `registers` and `config`
/// gigabytes first, then the RAM `windows` below `reach` left outside them.
///
/// RAM is clipped out of the gigabytes that came to *hold* registers, not
/// those asked for: a gigabyte the map typed RAM already — the image's own —
/// refuses the request and stays the allocator's.
#[cfg(any(all(freestanding, kernel_isa = "aarch64"), test))]
pub(crate) fn type_board(
    registers: &Gigabytes,
    config: &Gigabytes,
    windows: &[(u64, u64)],
    reach: u64,
    mut reveal: impl FnMut(&Gigabytes, Holding) -> Gigabytes,
) -> TypedBoard {
    let registers = reveal(registers, Holding::Registers);
    let config = reveal(config, Holding::Config);
    let mut devices = registers;
    for (word, config) in devices.iter_mut().zip(config) {
        *word |= config;
    }
    let candidates = clip_windows_to_normal_ram(&clip_windows_below(windows, reach), &devices);
    let ram = reveal(
        &tairix_arch_api::gigapages::from_extents(&candidates),
        Holding::Ram,
    );
    TypedBoard {
        registers,
        ram_windows: clip_windows_to_normal_ram(&candidates, &ram.map(|word| !word)),
    }
}

/// `windows` with every byte at or above `limit` dropped: memory no mapping
/// of the kernel's can reach is no memory it may hand out.
#[cfg(any(all(freestanding, kernel_isa = "aarch64"), test))]
pub(crate) fn clip_windows_below(
    windows: &[(u64, u64)],
    limit: u64,
) -> alloc::vec::Vec<(u64, u64)> {
    windows
        .iter()
        .filter_map(|&(base, size)| {
            let end = base.checked_add(size)?.min(limit);
            (base < end).then(|| (base, end - base))
        })
        .collect()
}

/// Split the discovered RAM `windows` into the subranges that lie outside
/// every gigapage `device_mask` claims (bit `g` of `device_mask[g / 64]` set
/// means gigapage `g` is not RAM's).
///
/// The aarch64 direct map types memory at 1 GiB granularity and registers
/// win over RAM for a shared gigapage (MMIO must never be cached or
/// speculated), so RAM that shares a gigapage with a discovered MMIO block
/// — a window below 4 GiB ending inside the gigapage holding the
/// UART/GIC/PCIe — would be mapped Device: atomics on it are unpredictable
/// and the allocator must never hand it out. Such bytes are clipped here,
/// fail closed; reclaiming them needs 2 MiB-granular typing (the staged
/// follow-up in `plans/APPS.md` I4). A gigapage past the mask is not
/// clipped: [`clip_windows_below`] bounds the windows first.
#[cfg(any(all(freestanding, kernel_isa = "aarch64"), test))]
pub(crate) fn clip_windows_to_normal_ram(
    windows: &[(u64, u64)],
    device_mask: &[u64],
) -> alloc::vec::Vec<(u64, u64)> {
    const GIB: u64 = 1 << 30;
    let gigapage_is_device = |gigapage: u64| -> bool {
        usize::try_from(gigapage / 64)
            .ok()
            .and_then(|word| device_mask.get(word))
            .is_some_and(|w| w & (1 << (gigapage % 64)) != 0)
    };
    let mut out = alloc::vec::Vec::new();
    for &(base, size) in windows {
        let Some(end) = base.checked_add(size) else {
            continue;
        };
        // Walk the window gigapage by gigapage, accumulating maximal
        // Normal-typed runs.
        let mut run_start: Option<u64> = None;
        let mut cursor = base;
        while cursor < end {
            let gigapage = cursor / GIB;
            let gigapage_end = (gigapage + 1).saturating_mul(GIB).min(end);
            if gigapage_is_device(gigapage) {
                if let Some(start) = run_start.take() {
                    out.push((start, cursor - start));
                }
            } else if run_start.is_none() {
                run_start = Some(cursor);
            }
            cursor = gigapage_end;
        }
        if let Some(start) = run_start {
            out.push((start, end - start));
        }
    }
    out
}

/// Build the physical-memory map for the discovered RAM `windows`,
/// reserving everything up to the page-aligned `kernel_end` inside the
/// window that holds the kernel image, carving a 2 MiB-aligned
/// kthread-stack guard arena out of that window's usable remainder, and
/// marking everything else — including every further window — usable.
///
/// `kernel_end` is the linker-provided one-past-the-end address of the
/// kernel image including the boot heap (`__kernel_end`). It is rounded
/// up to a whole [`PAGE_SIZE`] frame so the usable region the allocator
/// receives starts on a frame boundary.
///
/// The kernel window's regions, in physical order, are the
/// [`RegionKind::Reserved`] kernel image and the [`RegionKind::Usable`]
/// remainder; every other window contributes one whole
/// [`RegionKind::Usable`] region (a machine may describe RAM
/// above its MMIO hole and above 4 GiB as further windows). Zero-length
/// windows and usable spans are omitted so no degenerate region reaches
/// the allocator.
///
/// # Errors
///
/// Returns [`MemoryMapError::AddressOverflow`] if a window or the
/// page-aligned kernel end overflows `u64`, or
/// [`MemoryMapError::UsableRegionEmpty`] if the page-aligned kernel end
/// is not strictly inside any window (no usable span could bound the
/// image — including an empty window list).
#[cfg(any(all(freestanding, kernel_isa = "aarch64"), test))]
pub(crate) fn build_memory_map(
    windows: &[(u64, u64)],
    kernel_end: u64,
) -> Result<BootMemoryMap, MemoryMapError> {
    let usable_start =
        align_up(kernel_end, PAGE_SIZE as u64).ok_or(MemoryMapError::AddressOverflow)?;

    // A window whose extent overflows is a malformed discovery and fails
    // closed.
    for &(base, size) in windows {
        base.checked_add(size)
            .ok_or(MemoryMapError::AddressOverflow)?;
    }

    // The kernel image must sit strictly inside exactly one window; that
    // window carries the reserve.
    let kernel_window = windows
        .iter()
        .copied()
        .find(|&(base, size)| usable_start >= base && usable_start < base + size)
        .ok_or(MemoryMapError::UsableRegionEmpty)?;
    let (ram_base, ram_size) = kernel_window;
    let ram_end = ram_base + ram_size;

    let mut map = BootMemoryMap::new();
    // The kernel image + boot heap: always reserved, from the RAM base
    // through the first usable frame.
    map.push(MemoryRegion {
        kind: RegionKind::Reserved,
        start: PhysAddr::new(ram_base),
        length: usable_start - ram_base,
    });

    if usable_start < ram_end {
        map.push(MemoryRegion {
            kind: RegionKind::Usable,
            start: PhysAddr::new(usable_start),
            length: ram_end - usable_start,
        });
    }

    // Every other discovered window is wholly usable RAM.
    for &(base, size) in windows {
        if (base, size) == kernel_window || size == 0 {
            continue;
        }
        map.push(MemoryRegion {
            kind: RegionKind::Usable,
            start: PhysAddr::new(base),
            length: size,
        });
    }

    Ok(map)
}

/// Total bytes the map covers of each [`RegionKind`], in `(usable,
/// reserved)` order. Used by the aarch64 boot path to record the discovered
/// split in its audit line (and by the host tests), so this is gated to the
/// configurations that name it to stay free of dead code.
#[cfg(any(all(freestanding, kernel_isa = "aarch64"), test))]
pub(crate) fn region_byte_totals(map: &BootMemoryMap) -> (u64, u64) {
    let mut usable = 0u64;
    let mut reserved = 0u64;
    for region in map.regions() {
        match region.kind {
            RegionKind::Usable => usable = usable.saturating_add(region.length),
            RegionKind::Reserved => reserved = reserved.saturating_add(region.length),
        }
    }
    (usable, reserved)
}

/// Total bytes the *raw* discovered `/memory` windows describe — the
/// installed-RAM figure, before any Device-gigapage clip drops the bytes the
/// kernel cannot type Normal.
///
/// Deliberately separate from [`region_byte_totals`], which reports what the
/// allocator actually receives: this is what the machine has, and it is what
/// the ungated `boot_facts_get` syscall answers.
#[cfg(any(all(freestanding, kernel_isa = "aarch64"), test))]
pub(crate) fn window_byte_total(windows: &[(u64, u64)]) -> u64 {
    windows
        .iter()
        .fold(0u64, |sum, &(_, size)| sum.saturating_add(size))
}

/// One gigabyte, the granularity a port's direct physical map is sized in.
#[cfg(any(
    all(freestanding, any(kernel_isa = "x86_64", kernel_isa = "riscv64")),
    test
))]
const GIB: u64 = 1 << 30;

/// Size the direct physical map, in whole gigabytes, from the RAM `map`
/// actually reports.
///
/// The map has to cover every frame the allocator can hand out, because
/// the kernel reaches a frame's bytes through it — a process image write, a
/// shared-region scrub, a page table, a slab page. It is therefore the top
/// of the highest **usable** region rounded up to a gigabyte, never the
/// map's highest address: a PC firmware map spans the reserved MMIO hole
/// well past the installed RAM, and sizing from that would map gigabytes of
/// holes.
///
/// `floor_gib` keeps a floor the port's boot path has already laid down
/// inside the map on a machine with less RAM than that — x86_64's boot
/// trampoline lays one, covering the architectural MMIO frames and firmware
/// tables, where riscv64 builds its whole map from Rust and passes zero.
/// `cap_gib` is the widest map the port's virtual layout can express; RAM
/// above it is unreachable by pointer and every consumer of it fails closed.
#[cfg(any(
    all(freestanding, any(kernel_isa = "x86_64", kernel_isa = "riscv64")),
    test
))]
pub(crate) fn direct_map_gib(map: &BootMemoryMap, floor_gib: usize, cap_gib: usize) -> usize {
    let top = map
        .regions()
        .iter()
        .filter(|region| region.kind == RegionKind::Usable)
        .filter_map(tairix_kernel_mem::MemoryRegion::end)
        .fold(0u64, |acc, end| acc.max(end.as_u64()));
    let gib = usize::try_from(top.div_ceil(GIB)).unwrap_or(cap_gib);
    gib.clamp(floor_gib, cap_gib)
}

/// Reserve `pages` physically contiguous, page-aligned frames below
/// `max_addr` out of `map`, returning their physical base.
///
/// The x86_64 direct physical map needs its page tables before the frame
/// allocator exists, and they must stay out of its hands afterwards, so
/// they are carved from the firmware map exactly as the guard arena is
/// — the same reserve-then-hand-back
/// shape, so neither can drift from the other. `max_addr` is the window
/// the caller can still write through while it installs the map.
///
/// The run is taken from the **highest** usable placement that fits, not
/// the lowest: a PC's first usable region is the legacy sub-640-KiB window
/// that holds the firmware's own structures and the physical address the
/// AP start-up trampoline is copied to, and a small run would otherwise
/// always land there. Nothing the boot path is still reading lives at the
/// top of usable RAM (firmware tables are `Reserved` in the map, so they
/// are never candidates).
///
/// Returns `None`, having changed nothing, when no usable region can host
/// the whole run below `max_addr` (the caller then fails the boot rather
/// than running on a window it did not install).
#[cfg(any(all(freestanding, kernel_isa = "x86_64"), test))]
pub(crate) fn carve_frames_from_map(
    map: &mut BootMemoryMap,
    pages: usize,
    max_addr: u64,
) -> Option<u64> {
    let page = tairix_kernel_mem::PAGE_SIZE as u64;
    let bytes = (pages as u64).checked_mul(page)?;
    if bytes == 0 {
        return None;
    }
    let mut chosen: Option<u64> = None;
    for region in map.regions() {
        if region.kind != RegionKind::Usable {
            continue;
        }
        let region_start = region.start.as_u64();
        let Some(region_end) = region_start.checked_add(region.length) else {
            continue;
        };
        let Some(start) = align_up(region_start, page) else {
            continue;
        };
        // Highest page-aligned base inside this region whose whole run stays
        // below both the region end and the writable window.
        let ceiling = region_end.min(max_addr);
        let Some(base) = ceiling.checked_sub(bytes).map(|top| top & !(page - 1)) else {
            continue;
        };
        if base >= start && base.saturating_add(bytes) <= ceiling {
            chosen = Some(chosen.map_or(base, |best: u64| best.max(base)));
        }
    }
    let base = chosen?;
    map.reserve_range(PhysAddr::new(base), PhysAddr::new(base + bytes));
    Some(base)
}

/// Record how wide the direct physical map ended up, so a machine whose RAM
/// outruns it is visible in the boot record rather than found later as a
/// fail-closed allocation.
///
/// `gigapages` says whether the part backs the map with 1 GiB leaves, which
/// is what decides whether it cost intermediate page tables: on x86_64 it is
/// a CPUID answer, on riscv64 a root-level Sv39 leaf always is one, and on
/// aarch64 an L1 block always is one.
#[cfg(all(
    freestanding,
    any(kernel_isa = "x86_64", kernel_isa = "riscv64", kernel_isa = "aarch64")
))]
pub(crate) fn log_direct_map(sink: &(dyn tairix_log::Sink + Sync), gib: usize, gigapages: bool) {
    use tairix_log::{Event, Field, FieldValue, Level};

    tairix_log::log(
        sink,
        &Event {
            level: Level::Info,
            id: crate::KERNEL_BOOT_DIRECT_MAP,
            message: "direct physical map sized from the discovered map",
            fields: &[
                Field {
                    key: "gigabytes",
                    value: FieldValue::UnsignedInt(gib as u64),
                },
                Field {
                    key: "gigapages",
                    value: FieldValue::Str(if gigapages { "true" } else { "false" }),
                },
            ],
        },
    );
}

#[cfg(test)]
mod tests {
    use super::{
        build_memory_map, carve_frames_from_map, direct_map_gib, region_byte_totals,
        window_byte_total, MemoryMapError,
    };
    use tairix_kernel_mem::{RegionKind, PAGE_SIZE};

    /// Every bank a tree's `/memory` names is memory no window may name,
    /// but for what the kernel gave a device.
    #[test]
    fn a_tree_s_every_memory_bank_is_system_memory() {
        let mut b = tairix_fdt::write::FdtWriter::new();
        b.begin_node("");
        b.prop_u32("#address-cells", 2);
        b.prop_u32("#size-cells", 2);
        b.begin_node("memory@40000000");
        b.prop_str("device_type", "memory");
        b.prop_cells(
            "reg",
            &[0, 0x4000_0000, 0, 0x4000_0000, 1, 0, 0, 0x1000_0000],
        );
        b.end_node();
        b.end_node();
        let blob = b.build();
        let fdt = tairix_fdt::Fdt::new(&blob).expect("tree");
        let surface = 0x4200_0000..0x4230_0000;
        let memory = super::fdt_system_memory(&fdt, alloc::vec![surface.clone()]);
        assert_eq!(
            memory.ranges(),
            Some(&[0x4000_0000..0x8000_0000, 0x1_0000_0000..0x1_1000_0000][..])
        );
        assert!(!memory.admits(0x1_0800_0000, 0x1000), "the second bank");
        assert!(memory.admits(surface.start, surface.end - surface.start));
        assert!(memory.admits(0x0900_0000, 0x1000));
    }

    /// The QEMU `virt` board's RAM base (GiB 1).
    const VIRT_RAM_BASE: u64 = 0x4000_0000;
    /// 2 MiB block alignment, mirrored from the module.
    const TWO_MIB: u64 = 0x20_0000;

    #[test]
    fn window_byte_total_sums_every_window_and_saturates() {
        // An 8 GiB board declaring three windows: the installed figure is all
        // of them, not the first.
        assert_eq!(
            window_byte_total(&[
                (0, 0x3C00_0000),
                (0x4000_0000, 0xC000_0000),
                (1 << 32, 1 << 32)
            ]),
            0x3C00_0000 + 0xC000_0000 + (1u64 << 32)
        );
        assert_eq!(window_byte_total(&[]), 0);
        // A malformed tree claiming absurd extents saturates rather than
        // wrapping to a small total the boot record would then report.
        assert_eq!(window_byte_total(&[(0, u64::MAX), (0, u64::MAX)]), u64::MAX);
    }

    #[test]
    fn unaligned_kernel_end_rounds_up_to_a_whole_frame() {
        let ram_size = 0x4000_0000;
        let kernel_end = VIRT_RAM_BASE + 0x10_0123; // mid-page
        let map = build_memory_map(&[(VIRT_RAM_BASE, ram_size)], kernel_end).expect("well-formed");

        let usable_start = map.regions()[1].start.as_u64();
        assert_eq!(usable_start % PAGE_SIZE as u64, 0);
        assert_eq!(usable_start, VIRT_RAM_BASE + 0x10_1000);
        // No byte of memory is lost: reserved end meets the first usable
        // frame, and every region tiles the window.
        let reserved = map.regions()[0];
        assert_eq!(reserved.start.as_u64() + reserved.length, usable_start);
        assert_regions_tile_window(&map, VIRT_RAM_BASE, ram_size);
    }

    /// Assert the map's regions tile `[ram_base, ram_base + ram_size)`
    /// exactly: contiguous, non-overlapping, and lossless.
    fn assert_regions_tile_window(map: &BootMemoryMap, ram_base: u64, ram_size: u64) {
        let regions = map.regions();
        let mut cursor = ram_base;
        for region in regions {
            assert_eq!(region.start.as_u64(), cursor, "regions are contiguous");
            cursor += region.length;
        }
        assert_eq!(
            cursor,
            ram_base + ram_size,
            "regions cover the whole window"
        );
    }

    #[test]
    fn further_windows_are_wholly_usable() {
        // An 8 GiB shape: the kernel window below the MMIO hole plus
        // two further windows (1 GiB..~4 GiB and above 4 GiB). Every
        // non-kernel window arrives as one whole usable region.
        let windows = [
            (0x0u64, 0x3B40_0000u64),
            (0x4000_0000, 0x8000_0000),
            (0x1_0000_0000, 0x1_0000_0000),
        ];
        let kernel_end = 0x40_0000; // 4 MiB image in window 0
        let map = build_memory_map(&windows, kernel_end).expect("well-formed");

        let total: u64 = windows.iter().map(|&(_, size)| size).sum();

        // The further windows are present, whole, and usable.
        let regions = map.regions();
        assert!(regions.iter().any(|r| r.kind == RegionKind::Usable
            && r.start.as_u64() == 0x4000_0000
            && r.length == 0x8000_0000));
        assert!(regions.iter().any(|r| r.kind == RegionKind::Usable
            && r.start.as_u64() == 0x1_0000_0000
            && r.length == 0x1_0000_0000));

        let (usable, reserved) = region_byte_totals(&map);
        assert_eq!(usable + reserved, total, "no byte of any window is lost");
    }

    #[test]
    fn a_zero_length_window_contributes_no_region() {
        let windows = [(VIRT_RAM_BASE, 0x4000_0000u64), (0x2_0000_0000, 0)];
        let kernel_end = VIRT_RAM_BASE + TWO_MIB;
        let map = build_memory_map(&windows, kernel_end).expect("well-formed");
        assert!(map
            .regions()
            .iter()
            .all(|r| r.start.as_u64() != 0x2_0000_0000));
    }

    #[test]
    fn window_list_without_the_kernel_is_rejected() {
        // The kernel image lies in none of the windows: no window can
        // bound the reserve, so the build fails closed.
        assert_eq!(
            build_memory_map(&[(0x1_0000_0000, 0x4000_0000)], VIRT_RAM_BASE + TWO_MIB).unwrap_err(),
            MemoryMapError::UsableRegionEmpty,
        );
        // As does an empty discovery.
        assert_eq!(
            build_memory_map(&[], VIRT_RAM_BASE + TWO_MIB).unwrap_err(),
            MemoryMapError::UsableRegionEmpty,
        );
    }

    #[test]
    fn reserve_blob_frames_carves_the_dtb_out_of_usable_ram() {
        // A DTB landed high in the usable window (the QEMU `virt` / Pi
        // shape): its whole frames must leave the usable span and become a
        // reserved gap, so neither the allocator nor the RAM self-test can
        // touch the live tree. Unaligned base and length exercise the
        // outward rounding.
        let ram_size = 0x4000_0000u64; // 1 GiB
        let kernel_end = VIRT_RAM_BASE + TWO_MIB;
        let mut map =
            build_memory_map(&[(VIRT_RAM_BASE, ram_size)], kernel_end).expect("well-formed");
        let (usable_before, _) = region_byte_totals(&map);

        let dtb_base = VIRT_RAM_BASE + 0x2000_0123; // mid-page
        let dtb_len = 0x1_500u64; // spills across a page once rounded outward
        super::reserve_blob_frames(&mut map, dtb_base, dtb_len);

        let page = PAGE_SIZE as u64;
        let frame_start = dtb_base & !(page - 1);
        let frame_end = (dtb_base + dtb_len + page - 1) & !(page - 1);
        let reserved = frame_end - frame_start;

        let (usable_after, _) = region_byte_totals(&map);
        assert_eq!(
            usable_before - usable_after,
            reserved,
            "exactly the DTB's whole frames leave the usable total"
        );
        // No usable region overlaps the reserved DTB frames.
        for r in map.regions() {
            if r.kind != RegionKind::Usable {
                continue;
            }
            let (rs, re) = (r.start.as_u64(), r.start.as_u64() + r.length);
            assert!(
                re <= frame_start || rs >= frame_end,
                "a usable region still overlaps the DTB frames"
            );
        }
    }

    #[test]
    fn reserve_blob_frames_is_a_noop_for_zero_len_or_overflow() {
        let mut map = build_memory_map(&[(VIRT_RAM_BASE, 0x4000_0000)], VIRT_RAM_BASE + TWO_MIB)
            .expect("well-formed");
        let before = map.regions().len();
        // A zero-length blob reserves nothing.
        super::reserve_blob_frames(&mut map, VIRT_RAM_BASE + 0x1000_0000, 0);
        // A `base + len` that overflows `u64` reserves nothing (fail closed),
        // never wrapping into an unrelated region.
        super::reserve_blob_frames(&mut map, u64::MAX - 8, 64);
        assert_eq!(map.regions().len(), before);
    }

    /// A direct map whose gigabyte 0 is RAM already, as the image's is.
    fn typed_map() -> impl FnMut(&[u64; 8], super::Holding) -> [u64; 8] {
        let mut held = [None; 64];
        held[0] = Some(super::Holding::Ram);
        move |mask: &[u64; 8], kind| {
            let mut out = [0u64; 8];
            for (index, slot) in held.iter_mut().enumerate() {
                if mask[0] & (1 << index) != 0 && *slot.get_or_insert(kind) == kind {
                    out[0] |= 1 << index;
                }
            }
            out
        }
    }

    #[test]
    fn ram_stays_where_a_register_request_was_refused() {
        const GIB: u64 = 1 << 30;
        let mut asked = [0u64; 8];
        asked[0] = 0b1001;
        let board = super::type_board(&asked, &[0; 8], &[(0, 3 * GIB)], 8 * GIB, typed_map());
        assert_eq!(board.registers[0], 0b1000, "gigabyte 0 kept its RAM type");
        assert_eq!(
            board.ram_windows,
            alloc::vec![(0, 3 * GIB)],
            "and its RAM the allocator's"
        );
    }

    #[test]
    fn ram_sharing_a_gigabyte_with_registers_or_beyond_reach_is_dropped() {
        const GIB: u64 = 1 << 30;
        let mut asked = [0u64; 8];
        asked[0] = 0b0100;
        let mut config = [0u64; 8];
        config[0] = 0b1_0000;
        let windows = [(0, 6 * GIB)];
        let board = super::type_board(&asked, &config, &windows, 5 * GIB, typed_map());
        assert_eq!(board.ram_windows, alloc::vec![(0, 2 * GIB), (3 * GIB, GIB)]);
    }

    #[test]
    fn a_window_is_clamped_below_the_limit_and_one_wholly_above_it_dropped() {
        const GIB: u64 = 1 << 30;
        let windows = [
            (0, GIB),
            (3 * GIB, 2 * GIB),
            (8 * GIB, GIB),
            (u64::MAX - 4, 8),
        ];
        assert_eq!(
            super::clip_windows_below(&windows, 4 * GIB),
            alloc::vec![(0, GIB), (3 * GIB, GIB)]
        );
        assert!(super::clip_windows_below(&windows, 0).is_empty());
    }

    #[test]
    fn clip_drops_ram_inside_device_typed_gigapages() {
        // Gigapage 3 holds the UART/GIC/PCIe, so the below-hole
        // window's bytes inside it are clipped; the windows outside stay
        // whole. Device mask bit 3 set.
        let device_mask = [1u64 << 3];
        let windows = [
            (0x0u64, 0x3B40_0000u64),       // gigapage 0 only
            (0x4000_0000, 0xBC00_0000),     // gigapages 1..=3
            (0x1_0000_0000, 0x1_0000_0000), // gigapages 4..=7
        ];
        let clipped = super::clip_windows_to_normal_ram(&windows, &device_mask);
        assert_eq!(
            clipped,
            alloc::vec![
                (0x0, 0x3B40_0000),
                // The middle window loses exactly its gigapage-3 tail.
                (0x4000_0000, 0x8000_0000),
                (0x1_0000_0000, 0x1_0000_0000),
            ]
        );
    }

    #[test]
    fn clip_splits_a_window_around_an_interior_device_gigapage() {
        // A window spanning gigapages 0..=2 with gigapage 1 Device-typed
        // splits into its two Normal-typed halves.
        let device_mask = [1u64 << 1];
        let windows = [(0x0u64, 3u64 << 30)];
        let clipped = super::clip_windows_to_normal_ram(&windows, &device_mask);
        assert_eq!(clipped, alloc::vec![(0x0, 1 << 30), (2 << 30, 1 << 30)]);
    }

    #[test]
    fn kernel_end_below_ram_base_is_rejected() {
        // A kernel end that precedes the RAM window cannot bound a
        // usable region: fail closed rather than emit a wrapped length.
        assert_eq!(
            build_memory_map(&[(VIRT_RAM_BASE, 0x4000_0000)], VIRT_RAM_BASE - 0x1000).unwrap_err(),
            MemoryMapError::UsableRegionEmpty,
        );
    }

    #[test]
    fn kernel_end_at_or_past_ram_end_is_rejected() {
        let ram_size = 0x10_0000; // 1 MiB
                                  // Kernel image fills the whole window: no usable frames remain.
        assert_eq!(
            build_memory_map(&[(VIRT_RAM_BASE, ram_size)], VIRT_RAM_BASE + ram_size).unwrap_err(),
            MemoryMapError::UsableRegionEmpty,
        );
        // And strictly past the end is equally refused.
        assert_eq!(
            build_memory_map(
                &[(VIRT_RAM_BASE, ram_size)],
                VIRT_RAM_BASE + ram_size + 0x4000
            )
            .unwrap_err(),
            MemoryMapError::UsableRegionEmpty,
        );
    }

    #[test]
    fn ram_window_overflow_is_rejected() {
        assert_eq!(
            build_memory_map(&[(u64::MAX - 0x10, 0x100)], u64::MAX - 0x10).unwrap_err(),
            MemoryMapError::AddressOverflow,
        );
    }

    #[test]
    fn kernel_end_alignment_overflow_is_rejected() {
        // A kernel end within a page of u64::MAX cannot be rounded up to
        // a frame boundary without overflowing.
        assert_eq!(
            build_memory_map(&[(VIRT_RAM_BASE, 0x4000_0000)], u64::MAX - 1).unwrap_err(),
            MemoryMapError::AddressOverflow,
        );
    }

    #[test]
    fn cause_strings_are_stable() {
        assert_eq!(MemoryMapError::AddressOverflow.as_str(), "address_overflow");
        assert_eq!(
            MemoryMapError::UsableRegionEmpty.as_str(),
            "usable_region_empty",
        );
    }

    use tairix_kernel_mem::{BootMemoryMap, MemoryRegion, PhysAddr};

    /// Total bytes of [`RegionKind::Usable`] the map covers.
    fn usable_bytes(map: &BootMemoryMap) -> u64 {
        map.regions()
            .iter()
            .filter(|r| r.kind == RegionKind::Usable)
            .map(|r| r.length)
            .sum()
    }

    /// A single usable region spanning `[start, start + len)`.
    fn usable(start: u64, len: u64) -> MemoryRegion {
        MemoryRegion {
            kind: RegionKind::Usable,
            start: PhysAddr::new(start),
            length: len,
        }
    }

    /// The shape a PC firmware map has once the guest has more RAM than the
    /// boot trampoline's floor of the direct map: the legacy low window, the
    /// main block below the PCI hole, the reserved hole itself, and the
    /// remainder re-based above 4 GiB.
    fn pc_map_with_high_ram() -> BootMemoryMap {
        let mut map = BootMemoryMap::new();
        map.push(usable(0, 0x9_FC00));
        map.push(usable(0x10_0000, 0xBFF0_0000 - 0x10_0000));
        map.push(MemoryRegion {
            start: PhysAddr::new(0xBFF0_0000),
            length: 0x1_0000_0000 - 0xBFF0_0000,
            kind: RegionKind::Reserved,
        });
        map.push(usable(0x1_0000_0000, 0x4010_0000));
        map
    }

    #[test]
    fn the_direct_map_covers_the_top_of_usable_ram() {
        // RAM ends at 5 GiB + 1 MiB, so the map must reach the whole 6th
        // gigabyte or the frames at the top of the pool are unreachable.
        assert_eq!(direct_map_gib(&pc_map_with_high_ram(), 4, 64), 6);
    }

    #[test]
    fn the_direct_map_ignores_reserved_regions_above_ram() {
        // A firmware map spans its reserved MMIO hole past the installed
        // RAM; sizing from the highest *address* would map gigabytes of it.
        let mut map = BootMemoryMap::new();
        map.push(usable(0, 0x2000_0000));
        map.push(MemoryRegion {
            start: PhysAddr::new(0xF000_0000),
            length: 0x1000_0000,
            kind: RegionKind::Reserved,
        });
        assert_eq!(direct_map_gib(&map, 4, 64), 4, "floor, not the hole");
    }

    #[test]
    fn the_direct_map_stops_at_the_widest_the_port_can_express() {
        // RAM above the cap has no address in the map, so those frames fail
        // closed.
        let mut map = BootMemoryMap::new();
        map.push(usable(0, 128u64 << 30));
        assert_eq!(direct_map_gib(&map, 4, 64), 64);
    }

    #[test]
    fn frame_carve_takes_the_top_of_usable_ram_below_the_bound() {
        // Bottom-up would land in the legacy sub-640-KiB window, over the
        // firmware structures and the AP start-up trampoline at 0x8000.
        let mut map = pc_map_with_high_ram();
        let before = usable_bytes(&map);
        let base = carve_frames_from_map(&mut map, 6, 4 << 30).expect("6 frames fit");
        assert_eq!(base, 0xBFF0_0000 - 6 * PAGE_SIZE as u64);
        assert_eq!(base % PAGE_SIZE as u64, 0);
        assert_eq!(usable_bytes(&map), before - 6 * PAGE_SIZE as u64);
    }

    #[test]
    fn frame_carve_stays_below_the_writable_window() {
        // Only RAM above the caller's window is free: the carve refuses
        // rather than handing back frames it could not write through.
        let mut map = BootMemoryMap::new();
        map.push(usable(0x1_0000_0000, 0x4000_0000));
        let before = map.regions().len();
        assert!(carve_frames_from_map(&mut map, 4, 4 << 30).is_none());
        assert_eq!(map.regions().len(), before, "map untouched on no carve");
    }

    #[test]
    fn frame_carve_reserves_against_a_second_carve() {
        // The reservation is what keeps the frame allocator — and any later
        // carve — off the live page directories.
        let mut map = BootMemoryMap::new();
        map.push(usable(0, 0x10_0000));
        let first = carve_frames_from_map(&mut map, 2, 4 << 30).expect("2 frames fit");
        let second = carve_frames_from_map(&mut map, 2, 4 << 30).expect("2 more frames fit");
        assert_eq!(first, 0x10_0000 - 2 * PAGE_SIZE as u64);
        assert_eq!(second, first - 2 * PAGE_SIZE as u64);
    }
}
