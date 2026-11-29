//! riscv64 direct-physical-map QEMU integration test: the kernel reaches
//! **every** usable byte of a guest that has more RAM than the window the
//! spawn path used to reach frames through, and it reaches it above the
//! port's user region rather than inside it.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
mod kernel {
    use tairix_arch_api::frames::PageTableFrames as _;
    use tairix_arch_api::mmu::{AddressSpace as _, PageFlags};
    use tairix_arch_riscv64::paging::{self, AddressSpace, PageTablePool};
    use tairix_test_physmap_vertical::{DirectMap, Probe};

    /// The window the spawn path used to reach frames through, in bytes.
    /// The guest's RAM tops it, so a map no wider is the defect.
    const OLD_SPAWN_WINDOW_GIB: u64 = 4;

    /// Page-table pages the structural probe's root draws from. A `.bss`
    /// pool, so the probe needs nothing of the live allocator and cannot
    /// perturb the boot it is observing.
    static PROBE_POOL: PageTablePool = PageTablePool::new();

    /// Frame the probe reaches two ways: at its own identity address (it is
    /// this binary's static, and the kernel is identity-linked) and through
    /// the direct map. Its marker is distinctive, so reading it back at
    /// `PHYSMAP_VMA_BASE + phys` identifies *that* frame rather than merely
    /// proving some page is mapped there.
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
    const PROBE_MARKER: [u8; 8] = [0x5D, 0x56, 0xD1, 0xA6, 0x00, 0xFF, 0x7E, 0x81];

    /// Marker the probe writes to the highest frame the map covers, through
    /// the map, and reads back at that frame's physical address.
    const HIGH_MARKER: u64 = 0xD56_0000_5D56_D1A6;

    /// One page, the granule the probe's high frame is aligned to.
    const PAGE_BYTES: u64 = 4096;

    /// The root-table slot a virtual address resolves through: bits 38:30,
    /// with the sign extension above them masked off.
    fn root_slot(va: u64) -> usize {
        ((va >> 30) & 0x1FF) as usize
    }

    /// Prove the structure the defect was about: the direct map reaches a
    /// frame above the port's user region, the map's slot is disjoint from
    /// every user address and refuses a user leaf, and a process root
    /// resolves a high physical address to nothing while the map reaches
    /// it.
    ///
    /// The map's own gigapage leaves are deliberately not walked through a
    /// frame source: they live in a root slot rather than in a drawn table,
    /// so there is no table to recover. The hardware translation is
    /// witnessed by reading through it instead, which is the stronger
    /// statement anyway.
    ///
    /// Run before the boot path builds PID 1, so the root it draws is never
    /// made live.
    fn structural_probe() -> Result<(), &'static str> {
        // The kernel is identity-linked, so its own static's virtual
        // address *is* its physical one.
        let probe_phys = core::ptr::addr_of!(PROBE_FRAME) as u64;
        let map_va = paging::physmap_virt(probe_phys);

        // The hardware reaches the frame through the map, and reaches
        // *that* frame: the marker read back is the one the identity alias
        // holds.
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

        // The map's address is in its own slot. That the *user region*
        // cannot name that slot is a build-time pin in `riscv64.rs`; what
        // is checked here is the live arithmetic under a real root.
        if root_slot(map_va) < paging::PHYSMAP_FIRST_SLOT {
            return Err("the map's address is not in its own slot");
        }

        let Some(mut process) = AddressSpace::new_identity_gigapages(
            &PROBE_POOL,
            tairix_arch_riscv64::paging::KERNEL_IDENTITY_GIGAPAGES,
        ) else {
            return Err("no process root");
        };

        // The root carries the map.
        let Some(root) = PROBE_POOL.table_at(process.root_phys()) else {
            return Err("the pool cannot reach the root it drew");
        };
        // SAFETY: the pool drew this root and nothing else holds a
        // reference into it; the read observes one entry.
        let physmap_slot = unsafe { (*root)[root_slot(map_va)] };
        if physmap_slot == 0 {
            return Err("the process root carries no direct-map slot");
        }

        // The map reaches a frame *above* the window the spawn path used to
        // carry, and reaches the right one: the marker is written through
        // the map and read back through the boot root's own identity
        // window, so the two addresses are witnessed to alias the same
        // physical frame. Nothing owns the frame — the frame allocator does
        // not exist yet at this point in the boot — and the RAM self-test
        // writes into every usable page afterwards regardless.
        let high_phys = (paging::physmap_bytes() - PAGE_BYTES) & !(PAGE_BYTES - 1);
        if high_phys <= (OLD_SPAWN_WINDOW_GIB << 30) {
            return Err("the guest's RAM does not top the old window");
        }
        let high_map_va = paging::physmap_virt(high_phys);
        if root_slot(high_map_va) < paging::PHYSMAP_FIRST_SLOT {
            return Err("a high frame's direct-map address is outside the map");
        }
        // SAFETY: `high_phys` is the last page the live map covers, so the
        // map's own translation of it is valid; the boot root additionally
        // identity-maps the canonical lower half, so the same frame is
        // reachable at its physical address. The frame is unowned at this
        // point in the boot (no allocator exists) and the write is
        // in-bounds of that one page.
        let witnessed = unsafe {
            core::ptr::write_volatile(high_map_va as *mut u64, HIGH_MARKER);
            core::ptr::read_volatile(high_phys as *const u64)
        };
        if witnessed != HIGH_MARKER {
            return Err("the map and the identity window disagree on a high frame");
        }

        // And that frame's bare physical address reaches nothing under a
        // *process* root: the full-RAM identity mapping a root would
        // otherwise have to carry is what capped this port's reach.
        if process.translate(high_phys).is_some() {
            return Err("a high frame's bare physical address still resolves");
        }

        // A user leaf in the map's slot is refused outright: the slot holds
        // a mapping every root shares, so a user page there would be
        // visible from every address space.
        if process
            .map_page(map_va, probe_phys, PageFlags::READ | PageFlags::USER)
            .is_ok()
        {
            return Err("a user leaf was accepted in the direct map's slot");
        }

        // And a user address below the map still maps normally, in a
        // disjoint slot.
        let alias_va = tairix_kernel::riscv64::USER_VA_TOP - (2 << 30);
        let other_phys = probe_phys + 4096;
        if process
            .map_page(alias_va, other_phys, PageFlags::READ | PageFlags::USER)
            .is_err()
        {
            return Err("a user address below the map would not map");
        }
        if process.translate(alias_va).map(|(phys, _)| phys) != Some(other_phys) {
            return Err("the user address resolves to the wrong frame");
        }
        if root_slot(alias_va) >= paging::PHYSMAP_FIRST_SLOT {
            return Err("a user address landed in the map's slots");
        }
        Ok(())
    }

    /// This port's direct map.
    struct Riscv64;

    impl Probe for Riscv64 {
        const FLOOR_GIB: u64 = OLD_SPAWN_WINDOW_GIB;

        fn structure() -> Result<(), &'static str> {
            structural_probe()
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(DirectMap<Riscv64>);
}

#[cfg(not(itest_riscv64))]
fn main() {}
