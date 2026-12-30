//! QEMU integration vertical: **text that comes back after a desktop is on the
//! screen** (`plans/DISPLAY.md` D8), where only the display's driver can put it.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_boot_chassis::{Level, NoFailure, Stream, Verdict, Witness};
    use tairix_itest_witness::FixtureExit;
    use tairix_log::Event;

    /// Passes on the shell's exit after the desktop's. The host types `exit` only
    /// once it has the picture of the prompt.
    struct TextReturn {
        end: FixtureExit,
    }

    impl TextReturn {
        const fn new() -> Self {
            Self {
                end: FixtureExit::new(&["desktop"]),
            }
        }
    }

    impl Witness for TextReturn {
        type Step = NoFailure;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
            if stream == Stream::Audit && self.end.passed(event) {
                return Verdict::Pass("the shell was back on the screen after the desktop");
            }
            Verdict::Pending
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(TextReturn, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
