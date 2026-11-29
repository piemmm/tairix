//! `plans/FIX-DESKTOP-SPEEDUP.md` A.4 QEMU integration test: hold a hovering
//! desktop to per-frame work bounds.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

    use tairix_itest_boot_chassis::{Level, Stream, Verdict, Witness};
    use tairix_log::Event;
    use tairix_test_desktop_hover_qemu_aarch64::{assess, SETTLING_SAMPLES};
    use tairix_test_framestats::{Sample, SAMPLE_FAILED_EVENT};

    tairix_itest_finisher::failure_table! {
        /// Where the hover run failed.
        pub enum Step {
            /// `framestats` could not sample.
            NoSample = 1 => "framestats could not sample the desktop frame accounting",
            /// The bracketed window broke the bound its reason names.
            BoundBroken = 2 => "the bracketed hover window broke a work bound",
        }
    }

    /// The sample opening the bracketed window: field-wise atomics, published before their flag.
    struct SampleCell {
        /// [`Sample::screen_px`].
        screen_px: AtomicU64,
        /// [`Sample::frames`].
        frames: AtomicU64,
        /// [`Sample::damaged_px`].
        damaged_px: AtomicU64,
        /// [`Sample::blended_px`].
        blended_px: AtomicU64,
        /// [`Sample::blur_px`].
        blur_px: AtomicU64,
        /// [`Sample::dirty_rects`].
        dirty_rects: AtomicU64,
        /// [`Sample::present_calls`].
        present_calls: AtomicU64,
        /// [`Sample::chrome_misses`].
        chrome_misses: AtomicU64,
        /// Stored last and loaded first, so a reader sees every counter or none.
        held: AtomicBool,
    }

    impl SampleCell {
        /// An empty cell.
        const fn new() -> Self {
            Self {
                screen_px: AtomicU64::new(0),
                frames: AtomicU64::new(0),
                damaged_px: AtomicU64::new(0),
                blended_px: AtomicU64::new(0),
                blur_px: AtomicU64::new(0),
                dirty_rects: AtomicU64::new(0),
                present_calls: AtomicU64::new(0),
                chrome_misses: AtomicU64::new(0),
                held: AtomicBool::new(false),
            }
        }

        /// The sample already held, or `None` after taking `sample` as the first.
        fn held_or_take(&self, sample: &Sample) -> Option<Sample> {
            if self.held.load(Ordering::Acquire) {
                return Some(Sample {
                    screen_px: self.screen_px.load(Ordering::Relaxed),
                    frames: self.frames.load(Ordering::Relaxed),
                    damaged_px: self.damaged_px.load(Ordering::Relaxed),
                    blended_px: self.blended_px.load(Ordering::Relaxed),
                    blur_px: self.blur_px.load(Ordering::Relaxed),
                    dirty_rects: self.dirty_rects.load(Ordering::Relaxed),
                    present_calls: self.present_calls.load(Ordering::Relaxed),
                    chrome_misses: self.chrome_misses.load(Ordering::Relaxed),
                });
            }
            self.screen_px.store(sample.screen_px, Ordering::Relaxed);
            self.frames.store(sample.frames, Ordering::Relaxed);
            self.damaged_px.store(sample.damaged_px, Ordering::Relaxed);
            self.blended_px.store(sample.blended_px, Ordering::Relaxed);
            self.blur_px.store(sample.blur_px, Ordering::Relaxed);
            self.dirty_rects
                .store(sample.dirty_rects, Ordering::Relaxed);
            self.present_calls
                .store(sample.present_calls, Ordering::Relaxed);
            self.chrome_misses
                .store(sample.chrome_misses, Ordering::Relaxed);
            self.held.store(true, Ordering::Release);
            None
        }
    }

    /// Judges the work done between the two `framestats` samples after the settling ones.
    struct Hover {
        /// Samples seen, so the settling ones are passed over.
        seen: AtomicU32,
        /// The sample opening the bracketed window.
        before: SampleCell,
    }

    impl Hover {
        /// No sample seen.
        const fn new() -> Self {
            Self {
                seen: AtomicU32::new(0),
                before: SampleCell::new(),
            }
        }
    }

    impl Witness for Hover {
        type Step = Step;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
            if stream != Stream::Log {
                return Verdict::Pending;
            }
            if event.id == SAMPLE_FAILED_EVENT {
                // No later record can supply the missing reading.
                return Verdict::Fail(Step::NoSample);
            }
            let Some(sample) = Sample::from_event(event) else {
                return Verdict::Pending;
            };
            if self.seen.fetch_add(1, Ordering::Relaxed) < SETTLING_SAMPLES {
                return Verdict::Pending;
            }
            // The next sample opens the window the sweep runs in; the one after closes it.
            let Some(before) = self.before.held_or_take(&sample) else {
                return Verdict::Pending;
            };
            let bounds = assess(&before, &sample);
            if bounds.held() {
                Verdict::Pass("the bracketed hover window met every work bound")
            } else {
                Verdict::FailWith(Step::BoundBroken, bounds.as_str())
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(Hover, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
