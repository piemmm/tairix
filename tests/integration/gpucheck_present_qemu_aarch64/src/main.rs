//! `plans/GPU.md` GP6.5 QEMU integration test: `gpucheck --present` shown full
//! screen on a virtio GPU, promoted, every frame shown.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_appload::events::APP_LOADED;
    use tairix_itest_boot_chassis::{Level, NoFailure, Stream, Verdict, Witness};
    use tairix_itest_desktop_witness::{window_shown, ShownWindows};
    use tairix_itest_witness::{field_str, names_bundle};
    use tairix_log::Event;
    use tairix_test_gpucheck_present_qemu_aarch64::{CHECK_COMMAND, THEN_COMMAND};

    /// Passes once [`THEN_COMMAND`] loads after the check's window was first shown.
    struct PresentGate {
        /// Armed when the check's bundle loads, then the windows first shown: the check's.
        windows: ShownWindows<1>,
    }

    impl PresentGate {
        /// No witness latched.
        const fn new() -> Self {
            Self {
                windows: ShownWindows::new(),
            }
        }
    }

    impl Witness for PresentGate {
        type Step = NoFailure;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
            match stream {
                Stream::Audit if event.id == APP_LOADED => {
                    let Some(bundle) = field_str(event, "bundle") else {
                        return Verdict::Pending;
                    };
                    let store = tairix_abi::SYSTEM_COMMAND_STORE;
                    if names_bundle(bundle, store, CHECK_COMMAND) {
                        self.windows.arm();
                    } else if self.windows.count() >= 1 && names_bundle(bundle, store, THEN_COMMAND)
                    {
                        return Verdict::Pass("the check showed every frame it presented");
                    }
                }
                Stream::Log => {
                    if let Some(window) = window_shown(event) {
                        self.windows.note(window);
                    }
                }
                Stream::Audit => {}
            }
            Verdict::Pending
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(PresentGate, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
