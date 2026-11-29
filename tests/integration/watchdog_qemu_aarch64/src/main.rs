//! `plans/NEW-SERVICEMANAGER.md` SVC-8 QEMU integration test: on the
//! production aarch64 boot, prove the live liveness-watchdog path (renew,
//! wedge, detect, force-kill, reap, relaunch).

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use tairix_init::events;
    use tairix_itest_boot_chassis::{Level, Stream, Verdict, Witness};
    use tairix_log::{Event, FieldValue};
    use tairix_test_watchdog_service::{
        RENEWALS_BEFORE_WEDGE, RENEWED, SERVICE_FIELD, SUBSTITUTES, UNWATCHED,
    };

    tairix_itest_finisher::failure_table! {
        /// Why the watchdog vertical failed.
        pub enum Step {
            /// The manager reported no watchdog, so neither half could be proven.
            Unwatched = 11 => "the manager reported no watchdog for the double",
            /// The watchdog fired before renewals carried the double past an interval.
            KilledWhileHealthy = 12 => "the double was killed before renewing past an interval",
            /// The manager's crash-loop budget ran out before a relaunch was seen.
            NotRelaunched = 13 => "the manager gave up relaunching the double",
        }
    }

    /// Whether a manager record names, in its own field, the service the disk doubled.
    fn names_the_double(event: &Event<'_>) -> bool {
        event.fields.iter().any(|field| {
            field.key == SERVICE_FIELD && matches!(field.value, FieldValue::Str(SUBSTITUTES))
        })
    }

    /// Passes when the double, killed for wedging after renewing enough, is relaunched.
    struct WatchdogRecovery {
        /// Renewals the fixture has had accepted.
        renewals: AtomicU32,
        /// The manager has force-terminated the double for wedging.
        timed_out: AtomicBool,
    }

    impl WatchdogRecovery {
        /// Nothing seen yet.
        const fn new() -> Self {
            Self {
                renewals: AtomicU32::new(0),
                timed_out: AtomicBool::new(false),
            }
        }
    }

    impl Witness for WatchdogRecovery {
        type Step = Step;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
            if stream != Stream::Log {
                return Verdict::Pending;
            }
            if event.id == UNWATCHED {
                return Verdict::Fail(Step::Unwatched);
            }
            if event.id == RENEWED {
                self.renewals.fetch_add(1, Ordering::Relaxed);
                return Verdict::Pending;
            }
            if event.id == events::SERVICE_WATCHDOG_TIMEOUT && names_the_double(event) {
                if self.renewals.load(Ordering::Relaxed) < RENEWALS_BEFORE_WEDGE {
                    return Verdict::Fail(Step::KilledWhileHealthy);
                }
                self.timed_out.store(true, Ordering::Relaxed);
                return Verdict::Pending;
            }
            // Only the double's budget bears on the run: anything needing a working stack
            // fails on this disk, and giving up on it is the manager's bound working.
            if event.id == events::SERVICE_RESTART_EXHAUSTED && names_the_double(event) {
                return Verdict::Fail(Step::NotRelaunched);
            }
            // Only after the timeout, so the boot's first start is not taken for the relaunch.
            if event.id == events::SERVICE_STARTED
                && self.timed_out.load(Ordering::Relaxed)
                && names_the_double(event)
            {
                return Verdict::Pass("PID 1 relaunched the double it killed for wedging");
            }
            Verdict::Pending
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(WatchdogRecovery, Level::Info);
}

#[cfg(not(itest_aarch64))]
fn main() {}
