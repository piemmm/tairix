//! QEMU `SiFive` Test (`sifive_test`) finisher helper.
//!
//! The `qemu-system-riscv64 -M virt` board exposes a `SiFive` Test
//! device at MMIO base [`SIFIVE_TEST_BASE`]. Writing it a 32-bit
//! [`status_word`] ends the guest and QEMU's process with the status the
//! word carries: `PASS_STATUS` from `exit_success`, and `fail_status` of the
//! code from `exit_failure`, both of [`tairix_arch_api::qemu_exit`].

/// MMIO base address of the `virt` board's `SiFive` Test device.
pub const SIFIVE_TEST_BASE: u64 = 0x10_0000;

/// Low half of a finisher word that carries an exit status. The device names
/// it a failure; the word it names a pass exits with status `0`, which is no
/// evidence of one.
pub const FINISHER_STATUS: u32 = 0x3333;

/// The finisher word that ends QEMU with `status`, which the device takes from
/// the high sixteen bits.
#[must_use]
pub const fn status_word(status: u8) -> u32 {
    ((status as u32) << 16) | FINISHER_STATUS
}

/// Tell QEMU the test passed and **never return**.
///
/// The `wfi` park after the write is unreachable under QEMU (the write
/// terminates the process) but is the correct conservative behaviour on
/// hardware without the device.
#[cfg(all(target_arch = "riscv64", target_os = "none"))]
pub fn exit_success() -> ! {
    // SAFETY: a finisher word to `SIFIVE_TEST_BASE` is the documented
    // QEMU `virt` contract; the `wfi` park afterwards is unreachable on
    // QEMU but is a defence-in-depth termination path on bare metal.
    unsafe { write_finisher(status_word(tairix_arch_api::qemu_exit::PASS_STATUS)) };
    park_forever();
}

/// Tell QEMU the test failed with `code` and **never return**.
///
/// See [`exit_success`]; this differs only in the status.
#[cfg(all(target_arch = "riscv64", target_os = "none"))]
pub fn exit_failure(code: core::num::NonZeroU16) -> ! {
    // SAFETY: identical to `exit_success`; see that function.
    unsafe { write_finisher(status_word(tairix_arch_api::qemu_exit::fail_status(code))) };
    park_forever();
}

#[cfg(all(target_arch = "riscv64", target_os = "none"))]
#[inline]
unsafe fn write_finisher(word: u32) {
    // SAFETY: the caller guarantees a riscv64 `virt`-board environment
    // running in S-mode where the `SiFive` Test device is mapped at
    // `SIFIVE_TEST_BASE`. The write is a single naturally-aligned 32-bit
    // store to that fixed device register and touches no Rust-managed
    // memory.
    unsafe {
        core::ptr::write_volatile(SIFIVE_TEST_BASE as *mut u32, word);
    }
}

#[cfg(all(target_arch = "riscv64", target_os = "none"))]
fn park_forever() -> ! {
    loop {
        // SAFETY: `wfi` is a well-defined wait-for-interrupt hint on
        // riscv64. Looping defends against a wake-up.
        unsafe {
            core::arch::asm!("wfi", options(nostack, preserves_flags));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The encoding QEMU's `sifive_test` device decodes.
    #[test]
    fn a_status_word_carries_its_status_in_the_high_half() {
        assert_eq!(status_word(1), 0x0001_3333);
        assert_eq!(status_word(42), 0x002A_3333);
        assert_eq!(status_word(u8::MAX), 0x00FF_3333);
    }
}
