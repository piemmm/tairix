//! `plans/CINDER.md` CD12 QEMU integration vertical: let Cinder out and see
//! him on the desktop, the regression test `OPEN-DEFECTS` D1807 owes.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, Ordering};

    use tairix_appload::events::APP_LOADED;
    use tairix_itest_boot_chassis::{Level, NoFailure, Stream, Verdict, Witness};
    use tairix_itest_witness::{field_str, names_bundle};
    use tairix_log::Event;
    use tairix_test_cinder_qemu_aarch64::{COMPANION_APP_NAME, THEN_APP_NAME};

    /// Passes on the terminal's load after Cinder's: the host opens it once he is photographed.
    struct Companion {
        /// Cinder's bundle was loaded.
        launched: AtomicBool,
    }

    impl Companion {
        /// Cinder not yet loaded.
        const fn new() -> Self {
            Self {
                launched: AtomicBool::new(false),
            }
        }
    }

    impl Witness for Companion {
        type Step = NoFailure;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
            if stream != Stream::Audit {
                return Verdict::Pending;
            }
            if event.id != APP_LOADED {
                return Verdict::Pending;
            }
            let Some(bundle) = field_str(event, "bundle") else {
                return Verdict::Pending;
            };
            let store = tairix_abi::SYSTEM_APPLICATION_STORE;
            if names_bundle(bundle, store, COMPANION_APP_NAME) {
                self.launched.store(true, Ordering::Release);
            } else if self.launched.load(Ordering::Acquire)
                && names_bundle(bundle, store, THEN_APP_NAME)
            {
                return Verdict::Pass("the terminal loaded after Cinder was photographed");
            }
            Verdict::Pending
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(Companion, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
