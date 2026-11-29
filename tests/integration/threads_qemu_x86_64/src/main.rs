//! `T3b-u` QEMU integration test: the threads vertical
//! (`tests/integration/threads_vertical`) on the QEMU x86_64 machine.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
tairix_itest_user_chassis::registry_kernel!(tairix_test_threads_vertical::Threads);

#[cfg(not(itest_x86_64))]
fn main() {}
