//! QEMU vertical: **a riscv64 machine whose only display is a virtio GPU**
//! (`plans/FIX-DISPLAY-ACCELERATION.md` C).

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
tairix_itest_boot_chassis::observed_kernel!(
    tairix_test_display_vertical::GreeterPresented,
    tairix_itest_boot_chassis::Level::Debug
);

#[cfg(not(itest_riscv64))]
fn main() {}
