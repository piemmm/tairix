//! `SP1` QEMU integration test: the kernel-thread switch vertical
//! (`tests/integration/sched_vertical`) on the riscv64 `virt` board.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
tairix_itest_user_chassis::registry_kernel!(tairix_test_sched_vertical::KthreadSwitch);

#[cfg(not(itest_riscv64))]
fn main() {}
