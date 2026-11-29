//! `SP11c` QEMU integration test: the demand-grown stack vertical
//! (`tests/integration/stack_grow_vertical`) on the riscv64 `virt` board.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
tairix_itest_user_chassis::registry_kernel!(tairix_test_stack_grow_vertical::StackGrow);

#[cfg(not(itest_riscv64))]
fn main() {}
