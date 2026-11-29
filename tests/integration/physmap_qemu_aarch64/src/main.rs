//! aarch64 direct-physical-map QEMU integration test: the kernel reaches
//! **every** usable byte of a guest whose RAM spans gigapages above the one
//! holding its own image, and it reaches them through a translation regime
//! no user address can name.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_arch_aarch64::paging::{self, AddressSpace, Holding, PageTablePool};
    use tairix_arch_api::mmu::{AddressSpace as _, PageFlags};
    use tairix_test_physmap_vertical::{DirectMap, Probe};

    /// The QEMU `virt` board's RAM base. The kernel image is loaded 2 MiB
    /// above it, so gigapage 1 is the kernel's own, which the port entry
    /// types, and every gigapage above it is RAM only the boot reveals.
    const RAM_BASE: u64 = 0x4000_0000;

    /// One page, the granule the probe's frames are aligned to.
    const PAGE_BYTES: u64 = 4096;

    /// Page-table pages the structural probe's root draws from. A `.bss`
    /// pool, so the probe needs nothing of the live allocator and cannot
    /// perturb the boot it is observing.
    static PROBE_POOL: PageTablePool = PageTablePool::new();

    /// Frame the probe reaches two ways: at its image address (it is this
    /// binary's static) and through the direct map. Its marker is
    /// distinctive, so reading it back at `PHYSMAP_VMA_BASE + phys`
    /// identifies *that* frame rather than merely proving some page is
    /// mapped there.
    static PROBE_FRAME: ProbeFrame = ProbeFrame {
        marker: PROBE_MARKER,
        rest: [0; 4096 - PROBE_MARKER.len()],
    };

    /// A page-aligned frame the probe reads through the direct map. Never
    /// written: a read proves the translation, and the RAM self-test above
    /// already writes and reads back a word of every usable page.
    #[repr(C, align(4096))]
    struct ProbeFrame {
        marker: [u8; 8],
        rest: [u8; 4096 - 8],
    }

    /// The marker [`PROBE_FRAME`] opens with.
    const PROBE_MARKER: [u8; 8] = [0x5D, 0x56, 0xA6, 0x41, 0x00, 0xFF, 0x7E, 0x81];

    /// Marker the probe writes to the highest frame the map covers, through
    /// the map, and reads back through the map at a second alias.
    const HIGH_MARKER: u64 = 0xD56_0000_5D56_A641;

    /// Prove the structure the defect was about: the direct map reaches a
    /// frame through a regime no user address can name and types each
    /// gigabyte once, and neither the low regime nor a process root maps RAM.
    ///
    /// The map's own gigapage leaves are deliberately not walked through a
    /// frame source: they live in the kernel root's own slots rather than
    /// in a drawn table, so there is no table to recover. The hardware
    /// translation is witnessed by reading through it instead, which is the
    /// stronger statement anyway.
    ///
    /// Run before the boot path builds PID 1, so the root it draws is never
    /// made live.
    fn structural_probe() -> Result<(), &'static str> {
        let probe_va = core::ptr::addr_of!(PROBE_FRAME) as u64;
        let probe_phys = paging::image_phys(probe_va);
        let map_va = paging::physmap_virt(probe_phys);

        // The image runs in the kernel regime, translated to where it was
        // loaded. The low regime holds the empty root until a process runs,
        // so no physical address is mapped as itself and address 0 faults.
        if paging::kernel_phys(probe_va) != Some(probe_phys) {
            return Err("the image does not translate to where it was loaded");
        }
        if paging::kernel_phys(probe_phys).is_some() || paging::kernel_phys(0).is_some() {
            return Err("the low regime maps physical memory as itself");
        }

        // The hardware reaches the frame through the map, and reaches
        // *that* frame: the marker read back is the one the image holds.
        if !paging::physmap_covers(probe_phys, PAGE_BYTES) {
            return Err("the map does not cover the kernel's own frame");
        }
        for (offset, expected) in PROBE_MARKER.iter().enumerate() {
            // SAFETY: the map is live (the boot path sized it before this
            // record is written) and covers `probe_phys`, which names this
            // binary's own page-aligned static; the read is in-bounds of
            // that frame and mutates nothing.
            let seen = unsafe { core::ptr::read_volatile((map_va + offset as u64) as *const u8) };
            if seen != *expected {
                return Err("the map does not read back the frame's marker");
            }
        }

        // The map is in the kernel translation regime, which begins above
        // every address `TTBR0_EL1` can translate. That the *user* region
        // cannot name it is a build-time pin in `aarch64.rs`; what is
        // checked here is the live arithmetic.
        if map_va < paging::KERNEL_VA_BASE {
            return Err("the map's address is not in the kernel regime");
        }
        if tairix_kernel::aarch64::USER_VA_TOP > paging::KERNEL_VA_BASE {
            return Err("a user address could name the kernel regime");
        }

        // Each gigabyte is typed once: the `virt` board's registers apart
        // from its RAM, which the map covers to its top and no further, and
        // a typed gigabyte asked for another type keeps its own.
        let ram_bytes = u64::from(tairix_test_board_wire::PHYSMAP_RAM_MIB) << 20;
        if paging::holding(0) != Some(Holding::Registers) {
            return Err("the board's registers are not typed as registers");
        }
        if !paging::physmap_covers(RAM_BASE, ram_bytes) {
            return Err("the map does not cover the guest's RAM");
        }
        if paging::physmap_covers(RAM_BASE + ram_bytes, PAGE_BYTES) {
            return Err("the map reaches past the guest's RAM");
        }
        let ram = paging::gigapage_mask_from_extents(&[(RAM_BASE, ram_bytes)]);
        let registers = paging::gigapage_mask_from_extents(&[(0, 1)]);
        let none = [0u64; paging::GIGAPAGE_MASK_WORDS];
        if paging::reveal(&ram, Holding::Registers) != none
            || paging::reveal(&registers, Holding::Ram) != none
        {
            return Err("a typed gigabyte was retyped");
        }

        // A process root built as the production producer builds one:
        // empty, the kernel living in the other regime.
        let Some(mut process) = AddressSpace::new_user(&PROBE_POOL) else {
            return Err("no process root");
        };

        // The map's address resolves to nothing through that root: it is not
        // in the root's regime at all, so the walk refuses it outright
        // rather than indexing an identically-numbered user slot.
        if process.translate(map_va).is_some() {
            return Err("a process root resolves the map's address");
        }
        if process
            .map_page(map_va, probe_phys, PageFlags::READ | PageFlags::USER)
            .is_ok()
        {
            return Err("a user leaf was accepted at the map's address");
        }

        // The heart of it: a RAM frame above the gigapage the port entry
        // types, which only the boot's reading of the tree reveals, is
        // reachable through the map and *only* through it. The frame is the
        // last page of the guest's RAM; nothing owns it at this point in the
        // boot (no allocator exists yet) and the RAM self-test writes into
        // every usable page afterwards regardless.
        let high_phys = (RAM_BASE + ram_bytes - PAGE_BYTES) & !(PAGE_BYTES - 1);
        // A precondition on the *guest*, not on the mapping: without RAM
        // above the gigapage holding the kernel image (which is where this
        // binary's own `PROBE_FRAME` lives) the property below is vacuous.
        if high_phys >> 30 <= probe_phys >> 30 {
            return Err("the guest has no RAM above the kernel's own gigapage");
        }
        let high_map_va = paging::physmap_virt(high_phys);
        // SAFETY: the map covers the guest's RAM, `high_phys` included, and
        // the frame is unowned at this point in the boot; the write and the
        // read-back are in-bounds of that one page.
        let witnessed = unsafe {
            core::ptr::write_volatile(high_map_va as *mut u64, HIGH_MARKER);
            core::ptr::read_volatile(high_map_va as *const u64)
        };
        if witnessed != HIGH_MARKER {
            return Err("the map does not read back a high frame");
        }
        if process.translate(high_phys).is_some() || process.translate(probe_phys).is_some() {
            return Err("a process root maps RAM");
        }

        // And a user address below the child image bias still maps
        // normally, through the root's own regime.
        let alias_va = 8u64 << 30;
        let other_phys = probe_phys + PAGE_BYTES;
        if process
            .map_page(alias_va, other_phys, PageFlags::READ | PageFlags::USER)
            .is_err()
        {
            return Err("a user address would not map");
        }
        if process.translate(alias_va).map(|(phys, _)| phys) != Some(other_phys) {
            return Err("the user address resolves to the wrong frame");
        }
        Ok(())
    }

    /// This port's direct map.
    struct Aarch64;

    impl Probe for Aarch64 {
        /// The one gigapage the port entry types before the boot reads the tree.
        const FLOOR_GIB: u64 = 1;

        fn structure() -> Result<(), &'static str> {
            structural_probe()
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(DirectMap<Aarch64>);
}

#[cfg(not(itest_aarch64))]
fn main() {}
