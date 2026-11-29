//! `plans/OPEN-DEFECTS.md` D146 on aarch64: a CPU fault in a kernel that links
//! only the port and installs no fault handler is reported, and the run ends
//! on the report.
//!
//! The kernel branches to the `f64` bit pattern of `1.0` — where the defect's
//! corrupted vtable slot sent the CPU. The port's boot entry armed the EL1
//! vectors, so the Instruction Abort reaches the fatal path, and with no
//! handler installed the port writes its own report. The harness passes the
//! run only if it stopped on that report's record naming exactly this
//! syndrome, address and PC, which it ends the run on the moment it lands.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_port_kernel::Boot;
    use tairix_test_fatal_wire::AARCH64_WILD_TARGET;

    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(run);

    fn run(_boot: Boot) -> ! {
        tairix_itest_port_kernel::note("fatal_fault: branching outside both translation regimes");
        // SAFETY: the branch leaves the image for an address nothing maps;
        // the abort it raises is taken by the armed vectors to the fatal
        // path, which parks the CPU, so nothing runs after it.
        unsafe {
            core::arch::asm!("br {target}", target = in(reg) AARCH64_WILD_TARGET, options(noreturn));
        }
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
