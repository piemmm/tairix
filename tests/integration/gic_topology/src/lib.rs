//! The board an aarch64 test kernel reads and the GIC it brings up: the tree
//! and the counter frequency it gives, the GIC found through it, and the
//! topology `gic::init` is handed — its CPUs' slots, and a GICv3's
//! redistributor regions read from the tree, or the boot CPU's alone.
//!
//! The production boot collects the regions into the heap; a test kernel may
//! have none, so they are kept here for as long as the kernel runs.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_arch_aarch64::exceptions;
    use tairix_arch_aarch64::gic::{self, GicCpu, GicTopology};
    use tairix_arch_aarch64::gicv3::RedistributorRegion;
    use tairix_arch_aarch64::kernel_arch::timer_frequency_hz;
    use tairix_fdt::Fdt;
    use tairix_sync::once::OnceCell;

    /// The most redistributor regions a QEMU `virt` tree describes: a second
    /// past the first region's 123 redistributors.
    const MOST_REGIONS: usize = 2;

    /// A distributor base no board uses, installed before discovery: a GIC
    /// that answers afterwards was reached through the tree.
    const POISON_GIC_BASE: usize = 0xdead_0000;

    /// The boot CPU's slot, for a test kernel that runs on it alone.
    static BOOT_CPU: [GicCpu; 1] = [GicCpu::new()];

    /// Why a test kernel's board or GIC did not come up.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Refusal {
        /// The tree could not be read.
        Tree,
        /// Neither the tree nor `CNTFRQ_EL0` gave a counter frequency.
        Clock,
        /// The tree named no GIC at the board's distributor, or it would not
        /// come up.
        Gic,
    }

    /// `tree`, and the counter frequency it gives: its `/timer` override, else
    /// `CNTFRQ_EL0`.
    ///
    /// # Errors
    ///
    /// [`Refusal::Tree`] for a tree that cannot be read, [`Refusal::Clock`]
    /// for a zero frequency.
    pub fn board(tree: &'static [u8]) -> Result<(Fdt<'static>, u64), Refusal> {
        let fdt = Fdt::new(tree).map_err(|_| Refusal::Tree)?;
        match timer_frequency_hz(&fdt) {
            0 => Err(Refusal::Clock),
            counter_hz => Ok((fdt, counter_hz)),
        }
    }

    /// The GIC `fdt` names, brought up for `cpus` with the calling CPU's EL1
    /// vectors installed.
    ///
    /// # Errors
    ///
    /// [`Refusal::Gic`] when the tree names no GIC at the board's distributor,
    /// more redistributor regions than a `virt` board has, or `gic::init`
    /// refuses.
    ///
    /// # Safety
    ///
    /// As [`gic::init`]: once, on the boot CPU, its stack and MMU up, before
    /// any interrupt source is armed.
    pub unsafe fn bring_up(fdt: &Fdt<'_>, cpus: &'static [GicCpu]) -> Result<(), Refusal> {
        gic::configure(POISON_GIC_BASE, POISON_GIC_BASE);
        if gic::configure_from_fdt(fdt).is_none() || gic::current().0 != gic::DEFAULT_GICD_BASE {
            return Err(Refusal::Gic);
        }
        let topology = topology(fdt, cpus).ok_or(Refusal::Gic)?;
        // SAFETY: the caller keeps `gic::init`'s contract, which is the vector
        // table's too: the boot CPU, its stack up, no source armed.
        unsafe {
            exceptions::init_vectors();
            gic::init(topology).map_err(|_| Refusal::Gic)
        }
    }

    /// [`bring_up`] for a test kernel that runs on its boot CPU alone.
    ///
    /// # Errors
    ///
    /// As [`bring_up`].
    ///
    /// # Safety
    ///
    /// As [`bring_up`].
    pub unsafe fn bring_up_boot_cpu(fdt: &Fdt<'_>) -> Result<(), Refusal> {
        // SAFETY: the caller keeps `bring_up`'s contract.
        unsafe { bring_up(fdt, &BOOT_CPU) }
    }

    /// Bring the GIC up for a test kernel that runs on its boot CPU alone.
    ///
    /// # Safety
    ///
    /// As [`gic::init`]: once, on the boot CPU, its stack and MMU up.
    ///
    /// # Errors
    ///
    /// As [`gic::init`].
    pub unsafe fn init_boot_cpu() -> Result<(), gic::GicError> {
        // SAFETY: the caller keeps `gic::init`'s contract.
        unsafe { gic::init(GicTopology::new(&BOOT_CPU)) }
    }

    struct Regions {
        regions: [RedistributorRegion; MOST_REGIONS],
        count: usize,
    }

    static REGIONS: OnceCell<Regions> = OnceCell::new();

    /// `cpus`, and the redistributor regions a GICv3 in `fdt` describes;
    /// [`None`] for a tree naming more than a `virt` board does, or a second
    /// call.
    #[must_use]
    pub fn topology(fdt: &Fdt<'_>, cpus: &'static [GicCpu]) -> Option<GicTopology> {
        let mut found = Regions {
            regions: [RedistributorRegion { base: 0, len: 0 }; MOST_REGIONS],
            count: 0,
        };
        let mut overflow = false;
        let stride =
            gic::redistributor_regions(fdt, |region| match found.regions.get_mut(found.count) {
                Some(slot) => {
                    *slot = region;
                    found.count += 1;
                }
                None => overflow = true,
            });
        if overflow {
            return None;
        }
        REGIONS.set(found).ok()?;
        let kept = REGIONS.get().ok().flatten()?;
        Some(
            GicTopology::new(cpus)
                .with_redistributors(&kept.regions[..kept.count], stride.flatten()),
        )
    }

    /// [`topology`] for a test kernel that runs on its boot CPU alone.
    #[must_use]
    pub fn boot_cpu_topology(fdt: &Fdt<'_>) -> Option<GicTopology> {
        topology(fdt, &BOOT_CPU)
    }
}

#[cfg(itest_aarch64)]
pub use kernel::{
    board, boot_cpu_topology, bring_up, bring_up_boot_cpu, init_boot_cpu, topology, Refusal,
};
