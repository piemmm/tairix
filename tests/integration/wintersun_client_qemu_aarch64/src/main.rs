//! QEMU integration vertical (`plans/WINTERSUN.md` WS23): launch `WinterSun`
//! on its reference scene from a terminal and read its window back in every
//! size state.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_abi::{SYSTEM_APPLICATION_STORE, SYSTEM_COMMAND_STORE};
    use tairix_appload::events::APP_LOADED;
    use tairix_itest_boot_chassis::{Level, NoFailure, Stream, Verdict, Witness};
    use tairix_itest_desktop_witness::{window_shown, ShownWindows};
    use tairix_itest_witness::{field_str, names_bundle};
    use tairix_log::Event;
    use tairix_test_wintersun_client_qemu_aarch64::{GAME_APP_NAME, THEN_COMMAND};

    /// Passes on the witness command's load after the game, loaded, showed its window.
    struct ClientGate {
        /// Armed by the game's load, then counting its window.
        windows: ShownWindows<1>,
    }

    impl ClientGate {
        /// No witness latched.
        const fn new() -> Self {
            Self {
                windows: ShownWindows::new(),
            }
        }

        /// Arm on the game's load; pass on the witness command's after the game's window.
        fn note_bundle_loaded(&self, event: &Event<'_>) -> Verdict<NoFailure> {
            let Some(bundle) = field_str(event, "bundle") else {
                return Verdict::Pending;
            };
            if names_bundle(bundle, SYSTEM_APPLICATION_STORE, GAME_APP_NAME) {
                self.windows.arm();
            } else if self.windows.count() >= 1
                && names_bundle(bundle, SYSTEM_COMMAND_STORE, THEN_COMMAND)
            {
                return Verdict::Pass("the game opened its window and left cleanly");
            }
            Verdict::Pending
        }
    }

    impl Witness for ClientGate {
        type Step = NoFailure;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
            match stream {
                Stream::Audit if event.id == APP_LOADED => self.note_bundle_loaded(event),
                Stream::Log => {
                    if let Some(window) = window_shown(event) {
                        self.windows.note(window);
                    }
                    Verdict::Pending
                }
                Stream::Audit => Verdict::Pending,
            }
        }
    }

    // The host waits on a `Debug` syscall record before typing the passphrase.
    tairix_itest_boot_chassis::observed_kernel!(ClientGate, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
