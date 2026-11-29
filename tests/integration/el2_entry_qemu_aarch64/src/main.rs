//! The aarch64 boot entered at EL2, as the Raspberry Pi firmware enters it:
//! the trampoline must hand the boot CPU to EL1 with the EL2 controls it owns
//! written, so the kernel runs at EL1 holding every PMU event counter the core
//! implements, which an `MDCR_EL2.HPMN` of zero would withhold.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_arch_aarch64::coreclock::pmu_available;
    use tairix_arch_aarch64::el2::PMCR_EL0_N_SHIFT;
    use tairix_itest_port_kernel::{finish, Boot};

    /// `ID_AA64PFR0_EL1.EL2` (bits `[11:8]`): non-zero where the core
    /// implements EL2.
    const PFR0_EL2_SHIFT: u32 = 8;

    tairix_itest_finisher::failure_table! {
        /// Why the EL2 hand-off failed.
        enum Step {
            /// The board entered the kernel at EL1.
            NoEl2 = 1 => "the board implements no EL2, so the run entered at EL1",
            /// The kernel runs at another level.
            NotEl1 = 2 => "the kernel does not run at EL1",
            /// The core has no PMU to check.
            NoPmu = 3 => "the core implements no architected PMU to check",
            /// EL2 kept every event counter.
            NoCounters = 4 => "EL1 holds none of the PMU's event counters",
        }
    }

    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    /// Check the hand-off and end the run on what it found.
    fn main(_boot: Boot) -> ! {
        finish(
            "entered at EL2, running at EL1 holding the PMU's event counters",
            handed_off(),
        )
    }

    /// What the hand-off left EL1: the level it runs at, below an
    /// implemented EL2, with the PMU's event counters.
    fn handed_off() -> Result<(), Step> {
        let (el, pfr0): (u64, u64);
        // SAFETY: reads of the current exception level and a feature-ID
        // register, both readable at EL1 with no side effect.
        unsafe {
            core::arch::asm!(
                "mrs {el}, CurrentEL",
                "mrs {pfr0}, id_aa64pfr0_el1",
                el = out(reg) el,
                pfr0 = out(reg) pfr0,
                options(nomem, nostack, preserves_flags),
            );
        }
        let el2 = (pfr0 >> PFR0_EL2_SHIFT) & 0xF;
        if el2 == 0 {
            return Err(Step::NoEl2);
        }
        if (el >> 2) & 0b11 != 1 {
            return Err(Step::NotEl1);
        }
        if !pmu_available() {
            return Err(Step::NoPmu);
        }
        let pmcr: u64;
        // SAFETY: the core implements the architected PMU, whose control
        // register EL1 reads with no side effect unless EL2 traps it, which
        // is what this would show.
        unsafe {
            core::arch::asm!(
                "mrs {pmcr}, pmcr_el0",
                pmcr = out(reg) pmcr,
                options(nomem, nostack, preserves_flags),
            );
        }
        let counters = (pmcr >> PMCR_EL0_N_SHIFT) & 0x1F;
        if counters == 0 {
            return Err(Step::NoCounters);
        }
        Ok(())
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
