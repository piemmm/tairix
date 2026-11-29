//! `plans/BEEB.md` BB30: boot the aarch64 desktop, launch `OpenMicro.app` from
//! the program library, and pass once a window of it is shown and it ends
//! cleanly at the Quit the host sends after reading its machine's BASIC prompt
//! off the screen and suspending and resuming the machine.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use tairix_appload::events::APP_LOADED;
    use tairix_itest_boot_chassis::{Level, Stream, Verdict, Witness};
    use tairix_itest_desktop_witness::{window_shown, ShownWindows};
    use tairix_itest_witness::{field_str, names_bundle, SYSCALL_INVOKED};
    use tairix_log::Event;
    use tairix_test_openmicro_qemu_aarch64::{EXIT_SYSCALL, OPENMICRO_APP_NAME};

    tairix_itest_finisher::failure_table! {
        /// Where the emulator run failed.
        pub enum Step {
            /// The emulator ended before its window was shown.
            ExitedUnshown = 1 => "the emulator ended before its window was shown",
        }
    }

    /// No task captured: task 0 is the kernel's own context, which no user-space syscall names.
    const NO_TASK: u64 = 0;

    /// The emulator launched, showed a window, and its own task exited.
    struct EmulatorWitness {
        /// The emulator's bundle was loaded.
        launched: AtomicBool,
        /// The emulator's task, its first syscall's after the launch: its workers share its name.
        app: AtomicU64,
        /// Armed by the launch, then the emulator's window.
        windows: ShownWindows<1>,
    }

    impl EmulatorWitness {
        /// Nothing seen yet.
        const fn new() -> Self {
            Self {
                launched: AtomicBool::new(false),
                app: AtomicU64::new(NO_TASK),
                windows: ShownWindows::new(),
            }
        }

        /// Note the launch on an `APP_LOADED` naming the emulator bundle.
        fn note_bundle_loaded(&self, event: &Event<'_>) {
            if field_str(event, "bundle").is_some_and(|bundle| {
                names_bundle(
                    bundle,
                    tairix_abi::SYSTEM_APPLICATION_STORE,
                    OPENMICRO_APP_NAME,
                )
            }) {
                self.launched.store(true, Ordering::Release);
                self.windows.arm();
            }
        }

        /// Judge the emulator task's `exit` by whether its window was shown.
        fn note_syscall(&self, event: &Event<'_>) -> Verdict<Step> {
            if !self.launched.load(Ordering::Acquire)
                || field_str(event, "comm") != Some(OPENMICRO_APP_NAME)
            {
                return Verdict::Pending;
            }
            let Some(task) = field_str(event, "task")
                .and_then(|task| u64::from_str_radix(task, 16).ok())
                .filter(|&task| task != NO_TASK)
            else {
                return Verdict::Pending;
            };
            let app =
                match self
                    .app
                    .compare_exchange(NO_TASK, task, Ordering::AcqRel, Ordering::Acquire)
                {
                    Ok(_) => task,
                    Err(captured) => captured,
                };
            if task != app || field_str(event, "sc") != Some(EXIT_SYSCALL) {
                return Verdict::Pending;
            }
            if self.windows.count() >= 1 {
                Verdict::Pass("OpenMicro showed its window and quit cleanly")
            } else {
                Verdict::Fail(Step::ExitedUnshown)
            }
        }
    }

    impl Witness for EmulatorWitness {
        type Step = Step;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
            match stream {
                Stream::Audit if event.id == APP_LOADED => self.note_bundle_loaded(event),
                Stream::Audit if event.id == SYSCALL_INVOKED => return self.note_syscall(event),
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

    tairix_itest_boot_chassis::observed_kernel!(EmulatorWitness, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
