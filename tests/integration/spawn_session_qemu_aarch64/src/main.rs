//! `plans/PI.md` P6e-3b-ii / P11 QEMU integration test: boot the aarch64
//! `tairix-kernel` pipeline on the `virt` board, spawn
//! PID 1 (`init`) into EL0, and prove `init` **supervises** the embedded
//! login session (`/System/Services/login.app/Run`) — launching it, waiting on and
//! reaping it when it exits, and relaunching it — rather than spawning it
//! and forgetting it.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_itest_boot_chassis::observed_kernel!(
    tairix_test_spawn_supervision::SupervisionWitness,
    tairix_itest_boot_chassis::Level::Debug
);

#[cfg(not(itest_aarch64))]
fn main() {}
