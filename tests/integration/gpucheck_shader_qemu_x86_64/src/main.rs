//! `plans/GPU.md` GP8 / MG3 QEMU vertical: **untrusted kernels on a GPU
//! taking Venus work**.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel {
    use tairix_itest_boot_chassis::Level;
    use tairix_itest_witness::FixtureExit;
    use tairix_test_shadercheck::COMMAND;

    tairix_itest_boot_chassis::observed_kernel!(
        FixtureExit = FixtureExit::new(&[COMMAND]),
        Level::Debug
    );
}

#[cfg(not(itest_x86_64))]
fn main() {}
