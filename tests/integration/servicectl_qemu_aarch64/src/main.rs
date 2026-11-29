//! `plans/NEW-SERVICEMANAGER.md` SVC-8 / `plans/TIMESYNC.md` TS-5 QEMU
//! integration test: boot the production aarch64 `tairix-kernel` pipeline
//! against the planted encrypted-root disk, log in as the seeded `root`
//! account, and run the on-disk `servicectl` bundle from the shell to stop a
//! running service.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_init::events::SERVICE_CONTROL_STOPPED;
    use tairix_itest_boot_chassis::{Level, NoFailure, Stream, Verdict, Witness};
    use tairix_log::Event;

    /// Passes on PID 1's own record of the stop applied: the engine acted, not just the tool.
    struct ServiceStopped;

    impl ServiceStopped {
        /// The one witness of its kind.
        const fn new() -> Self {
            Self
        }
    }

    impl Witness for ServiceStopped {
        type Step = NoFailure;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
            if stream != Stream::Log {
                return Verdict::Pending;
            }
            if event.id == SERVICE_CONTROL_STOPPED {
                Verdict::Pass("PID 1 applied the service-control stop")
            } else {
                Verdict::Pending
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(ServiceStopped, Level::Info);
}

#[cfg(not(itest_aarch64))]
fn main() {}
