//! `plans/RISCOS-EMULATOR.md` RO55: boot the aarch64 desktop, write an Obey
//! file at a terminal, and run it through `TAIRiXBridge.app` as the desktop
//! hands a document over; its screen comes up, its debugger opens from the
//! screen's own menu, and its machine's window does not until it is chosen
//! from the icon-bar menu, whose being on the desktop passes. A refused
//! screen, the session ending first, or the machine's window opening unasked
//! fails it.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod bridge;

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, Ordering};

    use tairix_appload::events::APP_LOADED;
    use tairix_itest_boot_chassis::{Level, Stream, Verdict, Witness};
    use tairix_itest_desktop_witness::{window_shown, ShownWindows};
    use tairix_log::{Event, EventId};
    use tairix_test_riscos_qemu_aarch64::{
        SCREEN_REFUSED, SESSION_ENDED, STATUS_ASKED, STATUS_OPENED,
    };

    use crate::bridge::is_load;

    tairix_itest_finisher::failure_table! {
        /// Where the run failed.
        pub enum Step {
            /// The desktop refused the program's screen its window.
            ScreenRefused = 1 => "the desktop refused the program's screen its window",
            /// The program's session ended with its screen or its machine's
            /// window still to be shown.
            EndedUnshown = 2 => "the program's session ended before its windows were shown",
            /// The machine's status window opened before the user asked for it.
            StatusUnasked = 3 => "the machine's window opened with nobody asking for it",
        }
    }

    /// The bridge's windows once the program's screen, its debugger's and its
    /// machine's status window are shown.
    const WINDOWS: usize = 3;

    /// The bridge launched, its windows shown, and its status window asked
    /// for.
    struct ScreenWitness {
        /// Armed by the launch: the bridge's windows.
        windows: ShownWindows<WINDOWS>,
        /// The status window opened for the user, the other two already shown.
        asked: AtomicBool,
    }

    impl ScreenWitness {
        /// Nothing seen yet.
        const fn new() -> Self {
            Self {
                windows: ShownWindows::new(),
                asked: AtomicBool::new(false),
            }
        }

        /// Judge the bridge's records and the desktop's shown windows.
        fn note_log(&self, event: &Event<'_>) -> Verdict<Step> {
            if event.id == EventId(SCREEN_REFUSED) {
                return Verdict::Fail(Step::ScreenRefused);
            }
            if event.id == EventId(SESSION_ENDED) {
                return Verdict::Fail(Step::EndedUnshown);
            }
            if event.id == EventId(STATUS_OPENED) {
                if event.message != STATUS_ASKED || self.windows.count() + 1 < WINDOWS {
                    return Verdict::Fail(Step::StatusUnasked);
                }
                self.asked.store(true, Ordering::Release);
            }
            if let Some(window) = window_shown(event) {
                let shown = self.windows.note(window);
                if shown >= WINDOWS && self.asked.load(Ordering::Acquire) {
                    return Verdict::Pass(
                        "the program's debugger and machine are on the desktop, asked for",
                    );
                }
            }
            Verdict::Pending
        }
    }

    impl Witness for ScreenWitness {
        type Step = Step;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
            match stream {
                Stream::Audit if event.id == APP_LOADED && is_load(event) => self.windows.arm(),
                Stream::Log if self.windows.armed() => return self.note_log(event),
                Stream::Audit | Stream::Log => {}
            }
            Verdict::Pending
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(ScreenWitness, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
