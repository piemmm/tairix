//! `plans/SOUND.md` QEMU audio vertical: boot the production riscv64
//! `tairix-kernel` pipeline against a whole-disk audio-root image — whose
//! read-only `/System` volume carries the kernel-signed drivers for the sound
//! card the run attaches and the test-only `audiotone` fixture — with that
//! card behind QEMU's `wav` audio backend, and prove the whole audio path end
//! to end with an exact numeric assertion. One binary serves both cards: a
//! virtio sound device, and QEMU's USB speaker behind an xHCI controller.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
mod kernel {
    use tairix_itest_boot_chassis::Level;
    use tairix_itest_witness::FixtureExit;
    use tairix_test_audio_wire::{COMMAND, PLAYER};

    tairix_itest_boot_chassis::observed_kernel!(
        FixtureExit = FixtureExit::new(&[COMMAND, PLAYER]),
        Level::Debug
    );
}

#[cfg(not(itest_riscv64))]
fn main() {}
