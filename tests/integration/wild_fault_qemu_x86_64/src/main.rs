//! `D42 / D86 / D87` QEMU integration test: the ring-3 wild-fault vertical
//! (`tests/integration/wild_fault_vertical`) on the QEMU x86_64 machine.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
tairix_itest_user_chassis::registry_kernel!(tairix_test_wild_fault_vertical::WildFault);

#[cfg(not(itest_x86_64))]
fn main() {}
