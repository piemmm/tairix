//! QEMU integration vertical: **an unconfigured machine that can draw boots
//! to the graphical login screen** (`plans/NEW-DESKTOP-LOGIN.md` G7.1).

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
tairix_itest_boot_chassis::observed_kernel!(
    tairix_test_display_vertical::GreeterPresented,
    tairix_itest_boot_chassis::Level::Debug
);

#[cfg(not(itest_aarch64))]
fn main() {}
