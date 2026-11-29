//! `FIX-SYSCALL` QEMU integration test: the syscall-continuation vertical
//! (`tests/integration/syscall_resume_vertical`) on the riscv64 `virt` board.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
tairix_itest_user_chassis::registry_kernel!(tairix_test_syscall_resume_vertical::SyscallResume);

#[cfg(not(itest_riscv64))]
fn main() {}
