//! `plans/PI.md` X3b + X4-follow-on QEMU integration test (x86_64 port): boot
//! the production `tairix-kernel` pipeline, spawn PID 1 (`init`) into **ring
//! 3**, and prove `init` launches the embedded login session
//! (`/System/Services/login.app/Run`, `plans/PI.md` P11) through the runtime `spawn`
//! producer (a **hardware-isolated, concurrently-runnable** process under
//! the live scheduler — X3b) **and** then runs the full
//! `wait`→reap→relaunch **supervision cycle** (X4 follow-on) — the cross-port
//! sibling of the aarch64 `spawn_session_qemu_aarch64` (`plans/SPAWN.md` `SP3b`
//! / `plans/PI.md` `P6e-3b-ii`).

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
tairix_itest_boot_chassis::observed_kernel!(
    tairix_test_spawn_supervision::SupervisionWitness,
    tairix_itest_boot_chassis::Level::Debug
);

#[cfg(not(itest_x86_64))]
fn main() {}
