//! `plans/TIMESYNC.md` TS-5b QEMU integration test: log in as the seeded
//! `root` account and drive the on-disk `servicectl` bundle's enrolment verbs
//! from the shell.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicU32, Ordering};

    use tairix_init::events::SERVICE_ENROLMENT_CHANGED;
    use tairix_itest_boot_chassis::{Level, NoFailure, Stream, Verdict, Witness};
    use tairix_log::Event;

    /// The `disable` and the `enable` after it: exiting on the first would cut the script off.
    const EXPECTED_CHANGES: u32 = 2;

    /// Passes once PID 1's engine has recorded [`EXPECTED_CHANGES`] enrolment changes.
    struct Enrolment {
        /// Enrolment changes recorded so far.
        changes: AtomicU32,
    }

    impl Enrolment {
        /// No change recorded.
        const fn new() -> Self {
            Self {
                changes: AtomicU32::new(0),
            }
        }
    }

    impl Witness for Enrolment {
        type Step = NoFailure;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
            if stream != Stream::Log {
                return Verdict::Pending;
            }
            if event.id != SERVICE_ENROLMENT_CHANGED {
                return Verdict::Pending;
            }
            let recorded = self
                .changes
                .fetch_add(1, Ordering::Relaxed)
                .saturating_add(1);
            if recorded >= EXPECTED_CHANGES {
                Verdict::Pass("PID 1 recorded both enrolment changes")
            } else {
                Verdict::Pending
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(Enrolment, Level::Info);
}

#[cfg(not(itest_aarch64))]
fn main() {}
