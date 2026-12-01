//! x86_64 direct-physical-map QEMU integration test: the kernel reaches
//! **every** usable byte of a guest that has more RAM than the floor of the
//! map the boot trampoline lays, and it reaches it in the kernel half rather
//! than in the half user programs address.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel {
    use tairix_arch_api::frames::PageTableFrames as _;
    use tairix_arch_api::mmu::{AddressSpace as _, PageFlags};
    use tairix_arch_x86_64::paging::{
        self, AddressSpace, PageTablePool, BOOT_PHYSMAP_GIB, PHYSMAP_PML4_FIRST_SLOT,
    };
    use tairix_test_physmap_vertical::{DirectMap, Probe};

    /// Page-table pages the structural probe's two roots draw from. A
    /// `.bss` pool, so the probe needs nothing of the live allocator and
    /// cannot perturb the boot it is observing.
    static PROBE_POOL: PageTablePool = PageTablePool::new();

    /// Frame the probe reaches two ways: through the kernel image's own
    /// window (it is this binary's static) and through the direct map.
    /// Its marker is distinctive, so reading it back at
    /// `PHYSMAP_VMA_BASE + phys` identifies *that* frame rather than
    /// merely proving some page is mapped there.
    static PROBE_FRAME: ProbeFrame = ProbeFrame {
        marker: PROBE_MARKER,
        rest: [0; 4096 - PROBE_MARKER.len()],
    };

    /// A page-aligned frame the probe reads through the direct map. Never
    /// written: a read proves the translation, and the RAM self-test
    /// above already writes and reads back a word of every usable page.
    #[repr(C, align(4096))]
    struct ProbeFrame {
        marker: [u8; 8],
        rest: [u8; 4096 - 8],
    }

    /// The marker [`PROBE_FRAME`] opens with.
    const PROBE_MARKER: [u8; 8] = [0x5D, 0x56, 0xD1, 0xA6, 0x00, 0xFF, 0x7E, 0x81];

    /// The PML4 slot a virtual address resolves through: bits 47:39, with
    /// the sign-extension above them masked off.
    fn pml4_slot(va: u64) -> usize {
        ((va >> 39) & 0x1FF) as usize
    }

    /// Prove the structure the defect was about: the direct map reaches a
    /// frame in the kernel half, the user address that would alias it under
    /// an identity map holds an *unrelated* mapping in a disjoint root slot,
    /// and a process root maps that frame's bare physical address to
    /// nothing at all.
    ///
    /// The map's own shared tables are deliberately not walked. They are
    /// carved from the firmware memory map before any frame allocator
    /// exists, so no `PageTableFrames` source ever handed them out and
    /// `table_at` refuses them — which is the fail-closed behaviour the
    /// walk owes a table it cannot vouch for. The hardware translation is
    /// witnessed by reading through it instead, which is the stronger
    /// statement anyway.
    ///
    /// Run before the boot path builds PID 1, so the root it draws is never
    /// made live.
    fn structural_probe() -> Result<(), &'static str> {
        let probe_phys = core::ptr::addr_of!(PROBE_FRAME) as u64 - paging::KERNEL_VMA_BASE;
        let map_va = paging::physmap_virt(probe_phys);

        // The hardware reaches the frame through the map, and reaches *that*
        // frame: the marker read back is the one the kernel-window alias
        // holds.
        for (offset, expected) in PROBE_MARKER.iter().enumerate() {
            // SAFETY: the map is live (the boot path widened it before this
            // record is written, and the trampoline laid its floor before
            // any Rust ran) and covers `probe_phys`, which names this
            // binary's own page-aligned static; the read is in-bounds of
            // that frame and mutates nothing.
            let seen = unsafe { core::ptr::read_volatile((map_va + offset as u64) as *const u8) };
            if seen != *expected {
                return Err("the map does not read back the frame's marker");
            }
        }

        let Some(mut process) = AddressSpace::new_process_root(&PROBE_POOL) else {
            return Err("no process root");
        };

        // The root carries the map, and carries nothing at all in the slot
        // a bare physical address would resolve through.
        let Some(root) = PROBE_POOL.table_at(process.pml4_phys()) else {
            return Err("the pool cannot reach the root it drew");
        };
        // SAFETY: the pool drew this root and nothing else holds a
        // reference into it; the reads observe two entries.
        let (physmap_slot, identity_slot) = unsafe {
            (
                (*root)[PHYSMAP_PML4_FIRST_SLOT],
                (*root)[pml4_slot(probe_phys)],
            )
        };
        if physmap_slot == 0 {
            return Err("the process root carries no direct-map slot");
        }
        if identity_slot != 0 {
            return Err("the process root carries an identity mapping");
        }

        // The user address an identity map would have collided with maps an
        // *unrelated* frame, and it lies in a different root slot from the
        // map's own address.
        let alias_va = (tairix_kernel::x86_64::USER_VA_TOP / 2)
            .next_multiple_of(paging::PAGE_SIZE as u64)
            + probe_phys;
        let other_phys = probe_phys + 4096;
        if process
            .map_page(alias_va, other_phys, PageFlags::READ | PageFlags::USER)
            .is_err()
        {
            return Err("the aliasing user address would not map");
        }
        if process.translate(alias_va).map(|(phys, _)| phys) != Some(other_phys) {
            return Err("the aliasing user address resolves to the wrong frame");
        }
        if pml4_slot(alias_va) >= PHYSMAP_PML4_FIRST_SLOT {
            return Err("the user region reaches the direct map's slots");
        }
        if pml4_slot(map_va) != PHYSMAP_PML4_FIRST_SLOT {
            return Err("the map's address is not in its own slot");
        }

        // And the frame's bare physical address reaches nothing: the
        // full-RAM identity map every process root used to carry is gone.
        if process.translate(probe_phys).is_some() {
            return Err("a bare physical address still resolves");
        }
        Ok(())
    }

    /// This port's direct map.
    struct X86_64;

    impl Probe for X86_64 {
        const FLOOR_GIB: u64 = BOOT_PHYSMAP_GIB as u64;

        fn structure() -> Result<(), &'static str> {
            structural_probe()
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(DirectMap<X86_64>);
}

#[cfg(not(itest_x86_64))]
fn main() {}
