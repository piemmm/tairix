//! `plans/RISCOS-EMULATOR.md` RO55: boot the aarch64 desktop, write a program
//! that drives an Archimedes's chips at a terminal, and run it through
//! `TAIRiXBridge.app` as the desktop hands a document over. It stops in the
//! shared session having done nothing, so the bridge moves it to machine mode
//! unasked: its screen there on the desktop, and the desktop's notice of it
//! taken, read and gone from the screen by itself, pass. A machine's window
//! opening, a refused screen, or a session ending fails it.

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
    use tairix_itest_desktop_witness::{notices_left, window_shown, ShownWindows};
    use tairix_log::{Event, EventId};
    use tairix_test_riscos_qemu_aarch64::{
        MACHINE_BOUNDARY, MACHINE_MODE_TOLD, SCREEN_REFUSED, SESSION_ENDED, STATUS_OPENED,
    };

    use crate::bridge::is_load;

    tairix_itest_finisher::failure_table! {
        /// Where the run failed.
        pub enum Step {
            /// The desktop refused the program's screen its window.
            ScreenRefused = 1 => "the desktop refused the program's screen its window",
            /// A session ended, though the shared one goes on and the
            /// program loops in the other.
            Ended = 2 => "a session ended",
            /// A machine's status window opened, though nothing went wrong.
            StatusOpened = 3 => "a machine's window opened though the program was moved",
            /// The program showed something before it stopped at the chips.
            ShownEarly = 4 => "the program showed a window before it stopped at the chips",
        }
    }

    /// The program stopped at the chips, shown in machine mode, and told of.
    struct MovedWitness {
        /// Armed by the launch: the bridge's windows.
        windows: ShownWindows<1>,
        /// The program stopped at the chips.
        stopped: AtomicBool,
        /// The desktop took the notice.
        told: AtomicBool,
        /// It has been read, and has left the screen.
        read: AtomicBool,
    }

    impl MovedWitness {
        /// Nothing seen yet.
        const fn new() -> Self {
            Self {
                windows: ShownWindows::new(),
                stopped: AtomicBool::new(false),
                told: AtomicBool::new(false),
                read: AtomicBool::new(false),
            }
        }

        /// Judge the bridge's records and the desktop's shown windows.
        fn note_log(&self, event: &Event<'_>) -> Verdict<Step> {
            match event.id {
                EventId(SCREEN_REFUSED) => return Verdict::Fail(Step::ScreenRefused),
                EventId(SESSION_ENDED) => return Verdict::Fail(Step::Ended),
                EventId(STATUS_OPENED) => return Verdict::Fail(Step::StatusOpened),
                EventId(MACHINE_BOUNDARY) => self.stopped.store(true, Ordering::Release),
                EventId(MACHINE_MODE_TOLD) => self.told.store(true, Ordering::Release),
                _ => {}
            }
            if notices_left(event) && self.told.load(Ordering::Acquire) {
                self.read.store(true, Ordering::Release);
            }
            if let Some(window) = window_shown(event) {
                if !self.stopped.load(Ordering::Acquire) {
                    return Verdict::Fail(Step::ShownEarly);
                }
                self.windows.note(window);
            }
            if self.windows.count() > 0 && self.read.load(Ordering::Acquire) {
                return Verdict::Pass(
                    "the program is on the desktop in machine mode, its notice read and gone",
                );
            }
            Verdict::Pending
        }
    }

    impl Witness for MovedWitness {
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

    tairix_itest_boot_chassis::observed_kernel!(MovedWitness, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
