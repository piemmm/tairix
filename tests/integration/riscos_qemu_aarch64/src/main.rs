//! `plans/RISCOS-EMULATOR.md` RO55: boot the aarch64 desktop, write an Obey
//! file at a terminal, and run it through `TAIRiXBridge.app` as the desktop
//! hands a document over; pass once the screen it writes to is on the
//! desktop. A refused screen, or a session ending first, fails it.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use tairix_appload::events::APP_LOADED;
    use tairix_itest_boot_chassis::{Level, Stream, Verdict, Witness};
    use tairix_itest_desktop_witness::{window_shown, ShownWindows};
    use tairix_itest_witness::{field_str, names_bundle};
    use tairix_log::{Event, EventId};
    use tairix_test_riscos_qemu_aarch64::{
        BRIDGE_APP_NAME, LAUNCH_PLACED, PLACED_ISOLATED, SCREEN_REFUSED, SESSION_ENDED,
    };

    tairix_itest_finisher::failure_table! {
        /// Where the run failed.
        pub enum Step {
            /// The desktop refused the program's screen its window.
            ScreenRefused = 1 => "the desktop refused the program's screen its window",
            /// The program's session ended before its screen was shown.
            EndedUnshown = 2 => "the program's session ended before its screen was shown",
        }
    }

    /// The shared session's window, shown as the bridge starts and so before
    /// the program's screen; an isolated session's window comes after it.
    const SHARED_SESSION_WINDOWS: usize = 1;

    /// The bridge launched, its launch placed, and its windows shown.
    struct ScreenWitness {
        /// The bridge's bundle was loaded.
        launched: AtomicBool,
        /// The windows to be shown before the screen's; zero until placed.
        before_screen: AtomicUsize,
        /// Armed by the launch: the bridge's windows.
        windows: ShownWindows<3>,
    }

    impl ScreenWitness {
        /// Nothing seen yet.
        const fn new() -> Self {
            Self {
                launched: AtomicBool::new(false),
                before_screen: AtomicUsize::new(0),
                windows: ShownWindows::new(),
            }
        }

        /// Note the launch on an `APP_LOADED` naming the bridge's bundle.
        fn note_bundle_loaded(&self, event: &Event<'_>) {
            if field_str(event, "bundle").is_some_and(|bundle| {
                names_bundle(
                    bundle,
                    tairix_abi::SYSTEM_APPLICATION_STORE,
                    BRIDGE_APP_NAME,
                )
            }) {
                self.launched.store(true, Ordering::Release);
                self.windows.arm();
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
            if event.id == EventId(LAUNCH_PLACED) {
                let isolated = usize::from(event.message == PLACED_ISOLATED);
                self.before_screen
                    .store(SHARED_SESSION_WINDOWS + isolated, Ordering::Release);
            }
            if let Some(window) = window_shown(event) {
                let shown = self.windows.note(window);
                let before = self.before_screen.load(Ordering::Acquire);
                if before != 0 && shown > before {
                    return Verdict::Pass("the program's screen is on the desktop");
                }
            }
            Verdict::Pending
        }
    }

    impl Witness for ScreenWitness {
        type Step = Step;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
            match stream {
                Stream::Audit if event.id == APP_LOADED => self.note_bundle_loaded(event),
                Stream::Log if self.launched.load(Ordering::Acquire) => {
                    return self.note_log(event)
                }
                Stream::Audit | Stream::Log => {}
            }
            Verdict::Pending
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(ScreenWitness, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
