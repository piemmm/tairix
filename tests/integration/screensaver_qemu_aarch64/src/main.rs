//! `plans/SCREENSAVERS.md` SV10 QEMU integration test: a user's own
//! screensaver chosen and shown, and a user's saver asking for a privileged
//! feed refused.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, Ordering};

    use tairix_appload::events::APP_LOADED;
    use tairix_itest_boot_chassis::{Level, Stream, Verdict, Witness};
    use tairix_itest_witness::field_str;
    use tairix_log::{Event, FieldValue};
    use tairix_test_screensaver_qemu_aarch64::{
        is_users_saver, FEED_REFUSAL, GOOD_SAVER, GOOD_SAVER_NAME, ROGUE_SAVER, ROGUE_SAVER_NAME,
        SAVER_DISMISSED, SAVER_ENDED, SAVER_REFUSED, SAVER_SHOWN,
    };

    tairix_itest_finisher::failure_table! {
        /// Where the screensaver run failed.
        pub enum Step {
            /// The saver asking for a feed was loaded.
            RogueLoaded = 1 => "the saver asking for the machine feed was loaded",
            /// The user's saver was ended for misbehaving; the desktop's record says why.
            GoodEnded = 2 => "the user's saver was ended for misbehaving",
        }
    }

    /// Whether the desktop recorded the saver as shown on request.
    fn previewed(event: &Event<'_>) -> bool {
        event
            .fields
            .iter()
            .any(|field| field.key == "preview" && field.value == FieldValue::Bool(true))
    }

    /// The privileged saver refused, the user's saver loaded and previewed, then dismissed.
    struct SaverGate {
        /// The privileged saver was refused.
        refused: AtomicBool,
        /// The user's saver was loaded.
        loaded: AtomicBool,
        /// Its previewed frame reached the screen after the load.
        shown: AtomicBool,
    }

    impl SaverGate {
        /// No witness latched.
        const fn new() -> Self {
            Self {
                refused: AtomicBool::new(false),
                loaded: AtomicBool::new(false),
                shown: AtomicBool::new(false),
            }
        }

        /// Latch or fail on an `APP_LOADED` record, by the bundle it names.
        fn note_bundle_loaded(&self, event: &Event<'_>) -> Verdict<Step> {
            let Some(bundle) = field_str(event, "bundle") else {
                return Verdict::Pending;
            };
            if is_users_saver(bundle, ROGUE_SAVER_NAME) {
                return Verdict::Fail(Step::RogueLoaded);
            }
            if is_users_saver(bundle, GOOD_SAVER_NAME) {
                self.loaded.store(true, Ordering::Release);
            }
            Verdict::Pending
        }

        /// Act on one of the desktop's screensaver records about `saver`.
        fn note_saver(&self, saver: &str, event: &Event<'_>) -> Verdict<Step> {
            match event.id.0 {
                SAVER_REFUSED
                    if saver == ROGUE_SAVER && field_str(event, "reason") == Some(FEED_REFUSAL) =>
                {
                    self.refused.store(true, Ordering::Release);
                    Verdict::Pending
                }
                SAVER_ENDED if saver == GOOD_SAVER => Verdict::Fail(Step::GoodEnded),
                SAVER_SHOWN
                    if saver == GOOD_SAVER
                        && previewed(event)
                        && self.loaded.load(Ordering::Acquire) =>
                {
                    self.shown.store(true, Ordering::Release);
                    Verdict::Pending
                }
                SAVER_DISMISSED
                    if saver == GOOD_SAVER
                        && self.shown.load(Ordering::Acquire)
                        && self.refused.load(Ordering::Acquire) =>
                {
                    Verdict::Pass("the user's saver was shown and dismissed, the rogue refused")
                }
                _ => Verdict::Pending,
            }
        }
    }

    impl Witness for SaverGate {
        type Step = Step;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
            match stream {
                Stream::Audit if event.id == APP_LOADED => self.note_bundle_loaded(event),
                Stream::Log => match field_str(event, "saver") {
                    Some(saver) => self.note_saver(saver, event),
                    None => Verdict::Pending,
                },
                Stream::Audit => Verdict::Pending,
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(SaverGate, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
