//! `plans/CAPABILITY_USE.md` CU6 and `plans/APPWIN.md` AW5 QEMU integration
//! test: the desktop session delegates one descriptor, for the file the user
//! picked, into an application that holds no filesystem capability.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, Ordering};

    use tairix_itest_boot_chassis::{Level, NoFailure, Stream, Verdict, Witness};
    use tairix_itest_witness::{field_str, SYSCALL_INVOKED};
    use tairix_log::Event;
    use tairix_test_filepick_qemu_aarch64::{
        GRANT_SYSCALL, RECIPIENT_COMM, REDEEM_SYSCALL, SESSION_COMM,
    };

    /// Passes on the viewer's redeem after the session's mint, each attributed by the kernel.
    struct Delegation {
        /// The session minted the one-shot delegation.
        granted: AtomicBool,
    }

    impl Delegation {
        /// No mint seen yet.
        const fn new() -> Self {
            Self {
                granted: AtomicBool::new(false),
            }
        }
    }

    impl Witness for Delegation {
        type Step = NoFailure;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
            if stream != Stream::Audit {
                return Verdict::Pending;
            }
            if event.id != SYSCALL_INVOKED {
                return Verdict::Pending;
            }
            let comm = field_str(event, "comm");
            let call = field_str(event, "sc");
            if comm == Some(SESSION_COMM) && call == Some(GRANT_SYSCALL) {
                self.granted.store(true, Ordering::Release);
                return Verdict::Pending;
            }
            // A redeem before the mint could not have come from this pick.
            if comm == Some(RECIPIENT_COMM)
                && call == Some(REDEEM_SYSCALL)
                && self.granted.load(Ordering::Acquire)
            {
                Verdict::Pass("the viewer redeemed the delegation the session minted")
            } else {
                Verdict::Pending
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(Delegation, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
