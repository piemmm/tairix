//! QEMU integration vertical: open the taskbar clock's *Set Date & Time…*
//! row, authenticate through the elevation broker, and witness the Date &
//! Time window on screen.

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
    use tairix_test_datetime_elevate_qemu_aarch64::{DATETIME_APP_NAME, WINDOWS_OPENED};

    /// Passes once the elevated Date & Time component launched, then showed its window.
    struct DateTimeElevate {
        /// Armed by the launch, then counting the windows first shown since.
        windows: ShownWindows<WINDOWS_OPENED>,
    }

    impl DateTimeElevate {
        /// No witness in.
        const fn new() -> Self {
            Self {
                windows: ShownWindows::new(),
            }
        }
    }

    impl Witness for DateTimeElevate {
        type Step = NoFailure;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
            match stream {
                Stream::Audit if event.id == APP_LOADED => {
                    if field_str(event, "bundle").is_some_and(|bundle| {
                        names_bundle(
                            bundle,
                            tairix_abi::SYSTEM_COMPONENT_STORE,
                            DATETIME_APP_NAME,
                        )
                    }) {
                        self.windows.arm();
                    }
                    Verdict::Pending
                }
                Stream::Log => match window_shown(event) {
                    Some(window) if self.windows.note(window) >= WINDOWS_OPENED => {
                        Verdict::Pass("the elevated Date & Time window reached the screen")
                    }
                    _ => Verdict::Pending,
                },
                Stream::Audit => Verdict::Pending,
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(DateTimeElevate, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
