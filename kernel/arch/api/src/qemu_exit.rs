//! The status a QEMU test guest ends its run with: one definition for the
//! ports that report it and the runner (`tools/qemu`) that reads it.

use core::num::NonZeroU16;

/// The exit status of a guest that passed.
///
/// Never `0`, which is also QEMU's status when the machine is reset or powered
/// off, or QEMU itself is told to quit: a guest that never reached its verdict
/// must not read as one that passed. It is odd because x86_64's
/// `isa-debug-exit` reports no even status.
pub const PASS_STATUS: u8 = 253;

/// The highest failure code reported as itself.
pub const FAIL_CODE_MAX: u16 = PASS_STATUS as u16 - 1;

/// The exit status reporting failure `code`: the code itself up to
/// [`FAIL_CODE_MAX`], and the top of the eight bits the host keeps beyond it,
/// so no failure reads as a pass.
#[must_use]
pub fn fail_status(code: NonZeroU16) -> u8 {
    match u8::try_from(code.get()) {
        Ok(status) if status < PASS_STATUS => status,
        _ => u8::MAX,
    }
}

#[cfg(test)]
mod tests {
    use super::{fail_status, FAIL_CODE_MAX, PASS_STATUS};
    use core::num::NonZeroU16;

    #[test]
    fn no_failure_reads_as_a_pass_or_as_a_machine_that_went_away() {
        for code in (1..=u16::MAX).filter_map(NonZeroU16::new) {
            let status = fail_status(code);
            assert_ne!(status, PASS_STATUS, "code {code}");
            assert_ne!(status, 0, "code {code}");
            if code.get() <= FAIL_CODE_MAX {
                assert_eq!(u16::from(status), code.get());
            } else {
                assert_eq!(status, u8::MAX);
            }
        }
    }

    #[test]
    fn a_pass_is_not_what_qemu_exits_with_by_itself() {
        assert_ne!(PASS_STATUS, 0);
        assert_eq!(PASS_STATUS & 1, 1, "isa-debug-exit reports odd statuses");
    }
}
