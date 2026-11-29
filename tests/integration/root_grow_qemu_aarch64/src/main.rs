//! QEMU integration test: an image written to a larger medium grows its root
//! to fill it.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_boot_chassis::{Level, Stream, Verdict, Witness};
    use tairix_itest_witness::field_str;
    use tairix_kernel::unlock_orchestrate::{ROOT_GROWN, ROOT_GROWTH_REFUSED};
    use tairix_log::Event;

    tairix_itest_finisher::failure_table! {
        /// Where the root's growth failed.
        pub enum Step {
            /// The kernel refused to grow the root.
            Refused = 1 => "growing the root to its medium was refused",
        }
    }

    /// Passes on the volume's growth, which follows the partition's; fails on a refusal.
    struct RootGrown;

    impl RootGrown {
        /// The one witness of its kind.
        const fn new() -> Self {
            Self
        }
    }

    impl Witness for RootGrown {
        type Step = Step;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
            if stream != Stream::Audit {
                return Verdict::Pending;
            }
            if event.id == ROOT_GROWTH_REFUSED {
                Verdict::Fail(Step::Refused)
            } else if event.id == ROOT_GROWN && field_str(event, "what") == Some("volume") {
                Verdict::Pass("the root grew to fill its medium")
            } else {
                Verdict::Pending
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(RootGrown, Level::Info);
}

#[cfg(not(itest_aarch64))]
fn main() {}
