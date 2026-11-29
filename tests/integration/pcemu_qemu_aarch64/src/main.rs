//! `plans/PCEMU.md` PC21 QEMU vertical: boot the production `aarch64` `tairix-kernel`
//! pipeline against the root image the PC emulator's verticals plant the
//! `pcemucheck` fixture on, and have the scripted root shell run it. The
//! fixture checks the emulator's reference digest under this target's
//! compiler, then boots DOS in the machine's sandboxed worker with a compiler
//! sandbox's code installed into it and run natively
//! (`tests/integration/pcemu_program`).

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_boot_chassis::Level;
    use tairix_itest_witness::FixtureExit;
    use tairix_test_pcemu::COMMAND;

    tairix_itest_boot_chassis::observed_kernel!(
        FixtureExit = FixtureExit::new(&[COMMAND]),
        Level::Debug
    );
}

#[cfg(not(itest_aarch64))]
fn main() {}
