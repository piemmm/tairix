//! `D43` QEMU integration test: the riscv64 thread-pointer vertical
//! (`tests/integration/tp_vertical`) on the riscv64 `virt` board.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
tairix_itest_user_chassis::registry_kernel!(tairix_test_tp_vertical::TpIsolation);

#[cfg(not(itest_riscv64))]
fn main() {}
