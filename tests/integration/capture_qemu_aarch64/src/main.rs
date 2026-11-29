//! `plans/CAPTURE.md` CP11 QEMU integration vertical: the desktop's screen capture.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, Ordering};

    use tairix_itest_boot_chassis::{Level, Stream, Verdict, Witness};
    use tairix_itest_witness::field_str;
    use tairix_log::Event;
    use tairix_test_capture_qemu_aarch64::{
        CAPTURE_KEPT, CAPTURE_REFUSED, CAPTURE_TAKEN, KEPT_LEFTOVER, KEPT_RECORDING, KEPT_STILL,
        NOTHING_LOST, RECORDING_ENDED, TARGET_SCREEN,
    };

    tairix_itest_finisher::failure_table! {
        /// Where the capture run failed.
        pub enum Step {
            /// The desktop refused a capture, its reason in its own record.
            Refused = 1 => "the desktop refused a capture",
            /// The still was kept with no leftover kept before it.
            LeftoverUnkept = 2 => "the still was kept before any leftover",
            /// A recording ended having lost something, what in the desktop's record.
            RecordingLost = 3 => "the recording ended having lost something",
        }
    }

    /// Passes once the leftover, a still of the screen and then a recording are each kept.
    struct Capture {
        /// The planted leftover was kept under its name.
        leftover: AtomicBool,
        /// A still of the screen was composed.
        taken: AtomicBool,
        /// The still was kept.
        still: AtomicBool,
        /// A recording ended with nothing lost.
        recorded: AtomicBool,
    }

    impl Capture {
        /// No witness in.
        const fn new() -> Self {
            Self {
                leftover: AtomicBool::new(false),
                taken: AtomicBool::new(false),
                still: AtomicBool::new(false),
                recorded: AtomicBool::new(false),
            }
        }

        /// What one of the desktop's kept records decides.
        fn note_kept(&self, event: &Event<'_>) -> Verdict<Step> {
            match field_str(event, "how") {
                Some(KEPT_LEFTOVER) => self.leftover.store(true, Ordering::Release),
                Some(KEPT_STILL) if self.taken.load(Ordering::Acquire) => {
                    // The sweep is the first job on the queue the still is kept through.
                    if !self.leftover.load(Ordering::Acquire) {
                        return Verdict::Fail(Step::LeftoverUnkept);
                    }
                    self.still.store(true, Ordering::Release);
                }
                Some(KEPT_RECORDING) if self.recorded.load(Ordering::Acquire) => {
                    return Verdict::Pass("the leftover, the still and the recording were kept");
                }
                _ => {}
            }
            Verdict::Pending
        }

        /// What the desktop's record of a recording ended decides.
        fn note_ended(&self, event: &Event<'_>) -> Verdict<Step> {
            if field_str(event, "lost") != Some(NOTHING_LOST) {
                return Verdict::Fail(Step::RecordingLost);
            }
            if self.still.load(Ordering::Acquire) {
                self.recorded.store(true, Ordering::Release);
            }
            Verdict::Pending
        }
    }

    impl Witness for Capture {
        type Step = Step;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
            if stream != Stream::Log {
                return Verdict::Pending;
            }
            match event.id.0 {
                CAPTURE_REFUSED => Verdict::Fail(Step::Refused),
                CAPTURE_TAKEN if field_str(event, "target") == Some(TARGET_SCREEN) => {
                    self.taken.store(true, Ordering::Release);
                    Verdict::Pending
                }
                CAPTURE_KEPT => self.note_kept(event),
                RECORDING_ENDED => self.note_ended(event),
                _ => Verdict::Pending,
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(Capture, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
