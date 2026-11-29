//! `plans/NEW-MENUS.md` D17 QEMU integration test: open an application's
//! window menu, see the desktop's plate on screen, and choose a row.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, Ordering};

    use tairix_appload::events::APP_LOADED;
    use tairix_itest_boot_chassis::{Level, NoFailure, Stream, Verdict, Witness};
    use tairix_itest_desktop_witness::{menu_shown, window_shown, ShownWindows};
    use tairix_itest_witness::{field_str, names_bundle};
    use tairix_log::Event;
    use tairix_test_menu_qemu_aarch64::MENU_APP_NAME;

    /// Passes on a window first shown after a menu came up on the launched application.
    struct MenuGate {
        /// The application's bundle was loaded.
        app_launched: AtomicBool,
        /// Armed by a menu drawn on the launched application, then counting the sheet its row opens.
        sheets: ShownWindows<1>,
    }

    impl MenuGate {
        /// No witness latched.
        const fn new() -> Self {
            Self {
                app_launched: AtomicBool::new(false),
                sheets: ShownWindows::new(),
            }
        }
    }

    impl Witness for MenuGate {
        type Step = NoFailure;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
            match stream {
                Stream::Audit if event.id == APP_LOADED => {
                    if field_str(event, "bundle").is_some_and(|bundle| {
                        names_bundle(bundle, tairix_abi::SYSTEM_APPLICATION_STORE, MENU_APP_NAME)
                    }) {
                        self.app_launched.store(true, Ordering::Release);
                    }
                    Verdict::Pending
                }
                Stream::Log => {
                    if let Some(window) = window_shown(event) {
                        if self.sheets.note(window) >= 1 {
                            return Verdict::Pass(
                                "the chosen row's sheet opened after the menu came up",
                            );
                        }
                    } else if menu_shown(event) && self.app_launched.load(Ordering::Acquire) {
                        self.sheets.arm();
                    }
                    Verdict::Pending
                }
                Stream::Audit => Verdict::Pending,
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(MenuGate, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
