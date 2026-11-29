//! QEMU integration test: a sandboxed SVG decode draws glyphs a live `fontd`
//! supplied over the parser-sandbox pipe (`plans/SVG.md` S23/S24).

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, Ordering};

    use tairix_itest_boot_chassis::{Level, Stream, Verdict, Witness};
    use tairix_itest_witness::FixtureExit;
    use tairix_log::Event;
    use tairix_test_svgtext::{Report, Verdict as Judgement, COMMAND, REPORT_FAILED_EVENT};

    tairix_itest_finisher::failure_table! {
        /// Why the SVG-text vertical failed.
        pub enum Step {
            /// The fixture could not render at all, so no measurement is coming.
            NotMeasured = 1 => "svgtext could not measure a render",
            /// The measured render has no pixels in it.
            NoDestination = 2 => "the measured render has no pixels",
            /// The drawing decoded with no font seam was drawn instead of refused.
            GlyphsNotFromTheService = 3 => "the fontless decode drew instead of refusing",
            /// A render left no ink.
            NothingDrawn = 4 => "a render left no ink",
            /// A render is entirely ink: a fill, not lettering.
            SolidFill = 5 => "the render is a solid fill",
            /// Both characters inked the same, so the drawing ignores the character.
            GlyphsNotDistinct = 6 => "both characters inked the same",
        }
    }

    /// The step a refused measurement fails at; `None` for an accepted one.
    const fn refusal(judgement: Judgement) -> Option<Step> {
        match judgement {
            Judgement::Accepted => None,
            Judgement::NoDestination => Some(Step::NoDestination),
            Judgement::GlyphsNotFromTheService => Some(Step::GlyphsNotFromTheService),
            Judgement::NothingDrawn => Some(Step::NothingDrawn),
            Judgement::SolidFill => Some(Step::SolidFill),
            Judgement::GlyphsNotDistinct => Some(Step::GlyphsNotDistinct),
        }
    }

    /// Passes on the shell's exit after an accepted measurement; fails on any other report.
    struct SvgText {
        /// An accepted measurement has been seen.
        measured: AtomicBool,
        /// The run's end: the fixture's exit, then the shell's.
        end: FixtureExit,
    }

    impl SvgText {
        /// Nothing seen yet.
        const fn new() -> Self {
            Self {
                measured: AtomicBool::new(false),
                end: FixtureExit::new(&[COMMAND]),
            }
        }
    }

    impl Witness for SvgText {
        type Step = Step;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
            if stream == Stream::Log {
                // No later record can supply the missing measurement.
                if event.id == REPORT_FAILED_EVENT {
                    return Verdict::Fail(Step::NotMeasured);
                }
                if let Some(report) = Report::from_event(event) {
                    if let Some(step) = refusal(report.verdict()) {
                        return Verdict::Fail(step);
                    }
                    self.measured.store(true, Ordering::Release);
                }
                return Verdict::Pending;
            }
            if self.end.passed(event) && self.measured.load(Ordering::Acquire) {
                Verdict::Pass("the sandboxed decode drew the font service's glyphs")
            } else {
                Verdict::Pending
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(SvgText, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
