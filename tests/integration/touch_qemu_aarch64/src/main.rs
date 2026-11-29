//! QEMU integration vertical: touch, end to end (`plans/POINTING.md` PO9).

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, Ordering};

    use tairix_appload::events::APP_LOADED;
    use tairix_itest_boot_chassis::{Level, NoFailure, Stream, Verdict, Witness};
    use tairix_itest_witness::{field_str, names_bundle};
    use tairix_kernel_core::seat::InputKind;
    use tairix_kernel_core::AuditEvent;
    use tairix_log::Event;
    use tairix_test_appbar_qemu_aarch64::BAR_APP_NAME;

    /// Passes once a touch frame reached the seat and the terminal's bundle was loaded.
    struct TouchLaunch {
        /// A touch frame was delivered to the seat.
        touched: AtomicBool,
        /// The terminal's bundle was loaded.
        launched: AtomicBool,
    }

    impl TouchLaunch {
        /// Nothing seen yet.
        const fn new() -> Self {
            Self {
                touched: AtomicBool::new(false),
                launched: AtomicBool::new(false),
            }
        }
    }

    impl Witness for TouchLaunch {
        type Step = NoFailure;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
            if stream != Stream::Audit {
                return Verdict::Pending;
            }
            if event.id == AuditEvent::InputDelivered.id() {
                if field_str(event, "kind") == Some(InputKind::Touch.as_str()) {
                    self.touched.store(true, Ordering::Release);
                }
            } else if event.id == APP_LOADED {
                let terminal = field_str(event, "bundle").is_some_and(|bundle| {
                    names_bundle(bundle, tairix_abi::SYSTEM_APPLICATION_STORE, BAR_APP_NAME)
                });
                if terminal {
                    self.launched.store(true, Ordering::Release);
                }
            } else {
                return Verdict::Pending;
            }
            if self.touched.load(Ordering::Acquire) && self.launched.load(Ordering::Acquire) {
                Verdict::Pass("a touch reached the seat and launched the terminal")
            } else {
                Verdict::Pending
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(TouchLaunch, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
