//! `plans/NEW-SUPERVISOR.md` §9 Stage E QEMU integration test: boot the
//! production aarch64 `virt` pipeline and drive the pre-boot Supervisor's
//! one-way **`memtest` takeover**, proving the aarch64 `MachineTakeover`
//! mechanism takes the whole machine over and tests all of RAM continuously.
//! The test never stops on its own — the machine only leaves it by a reset —
//! so the harness resets the VM once the guest has completed one full test
//! loop, which registers as a **machine reset**.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_itest_boot_chassis::observed_kernel!(
    tairix_test_supervisor_vertical::MemtestTakeover =
        tairix_test_supervisor_vertical::MemtestTakeover::after(
            tairix_test_kernel_arch_boot_wire::CPUS - 1
        )
);

#[cfg(not(itest_aarch64))]
fn main() {}
