//! `plans/CAPABILITY_USE.md` CU3 acceptance QEMU integration test: boot the
//! production aarch64 `tairix-kernel` pipeline over the planted encrypted-root
//! disk, log in as the seeded `root` account, drive the shell through a
//! session under the account's administrator ceiling, and prove the
//! `user ceiling ∩ manifest request` intersection still binds the shell.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, Ordering};

    use tairix_abi::Errno;
    use tairix_itest_boot_chassis::{Level, NoFailure, Stream, Verdict, Witness};
    use tairix_itest_witness::{field_str, rejected, SYSCALL_INVOKED};
    use tairix_log::Event;

    /// Passes on the first audited `exit` after an `rlimit_set` was denied permission.
    struct RaiseDenied {
        /// The refusal was seen; passing on it would end the run before the shell printed it.
        denied: AtomicBool,
    }

    impl RaiseDenied {
        /// Nothing seen yet.
        const fn new() -> Self {
            Self {
                denied: AtomicBool::new(false),
            }
        }
    }

    impl Witness for RaiseDenied {
        type Step = NoFailure;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
            if stream != Stream::Audit {
                return Verdict::Pending;
            }
            if rejected(event, "rlimit_set", Errno::PermissionDenied) {
                self.denied.store(true, Ordering::Release);
            } else if event.id == SYSCALL_INVOKED
                && field_str(event, "sc") == Some("exit")
                && self.denied.load(Ordering::Acquire)
            {
                return Verdict::Pass("an exit followed the refused hard-limit raise");
            }
            Verdict::Pending
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(RaiseDenied, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
