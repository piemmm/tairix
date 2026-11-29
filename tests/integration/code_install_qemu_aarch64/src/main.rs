//! `PC17 / BR26` QEMU integration test: the code-installation vertical
//! (`tests/integration/code_install_vertical`) on the aarch64 `virt` board.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_itest_user_chassis::registry_kernel!(tairix_test_code_install_vertical::CodeInstall);

#[cfg(not(itest_aarch64))]
fn main() {}
