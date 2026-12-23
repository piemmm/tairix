//! `plans/NETMAP.md` `NM2c` QEMU integration test: boot the graphical desktop
//! with a router-advertising network peer, launch `netmap` from the program
//! library, and hold the run to the map drawing its interface, subnet and
//! gateway tiers on screen, to its prober reaching a host, and to the posture
//! chosen just before *Quit* being the one the next launch probes at.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, Ordering};

    use tairix_appload::events::APP_LOADED;
    use tairix_itest_boot_chassis::{Level, Stream, Verdict, Witness};
    use tairix_itest_desktop_witness::{window_shown, ShownWindows};
    use tairix_itest_witness::{field_str, field_u64, names_bundle, SYSCALL_INVOKED};
    use tairix_log::Event;
    use tairix_test_netmap_qemu_aarch64::{
        CHOSEN_POSTURE, EXIT_SYSCALL, NETMAP_APP_NAME, NETMAP_COMM,
    };

    tairix_itest_finisher::failure_table! {
        /// Where the map run failed.
        pub enum Step {
            /// The map exited before a probe of its reached a host.
            ExitedUnreached = 1 => "the map exited with no probe of its having reached a host",
            /// The stack would not send a probe.
            ProbeRefused = 2 => "the stack refused the map a probe",
            /// The second launch probed at another posture than the one chosen.
            PostureLost = 3 => "the map forgot the posture chosen just before it was quit",
        }
    }

    /// The map launched, its window opened, its probe reached a host and it
    /// exited, in order; then it launched again and probed as it had been told.
    struct MapWitness {
        /// Armed by the map bundle's load, then the map's window.
        windows: ShownWindows<1>,
        /// A probe of its reached a host after its window opened.
        probe_reached: AtomicBool,
        /// It exited after that, so every later record of the map's is the
        /// second launch's. Its load is recorded once: the kernel keeps the
        /// verified bundle.
        exited: AtomicBool,
    }

    impl MapWitness {
        /// No witness latched.
        const fn new() -> Self {
            Self {
                windows: ShownWindows::new(),
                probe_reached: AtomicBool::new(false),
                exited: AtomicBool::new(false),
            }
        }

        /// Arm the window tally on the `APP_LOADED` naming the map bundle.
        fn note_bundle_loaded(&self, event: &Event<'_>) {
            if field_str(event, "bundle").is_some_and(|bundle| {
                names_bundle(
                    bundle,
                    tairix_abi::SYSTEM_APPLICATION_STORE,
                    NETMAP_APP_NAME,
                )
            }) {
                self.windows.arm();
            }
        }

        /// Whether the map's window has been shown since it loaded.
        fn window_opened(&self) -> bool {
            self.windows.count() >= 1
        }

        /// Judge one of the map's own records, each known by a field no other
        /// of its records carries.
        fn note_probe(&self, event: &Event<'_>) -> Verdict<Step> {
            if event.fields.iter().any(|field| field.key == "error") {
                return Verdict::Fail(Step::ProbeRefused);
            }
            if let Some(live) = field_u64(event, "live") {
                if live >= 1 && self.window_opened() {
                    self.probe_reached.store(true, Ordering::Release);
                }
            }
            match field_str(event, "posture") {
                Some(posture) if self.exited.load(Ordering::Acquire) => {
                    if posture == CHOSEN_POSTURE {
                        Verdict::Pass("netmap reached a host, and kept the posture it was given")
                    } else {
                        Verdict::Fail(Step::PostureLost)
                    }
                }
                _ => Verdict::Pending,
            }
        }

        /// Latch the map's own `exit` once its window opened, by which a probe
        /// of its must have reached a host: the host quits it on the finished
        /// pass's line, whatever that counted.
        fn note_syscall(&self, event: &Event<'_>) -> Verdict<Step> {
            if self.window_opened()
                && field_str(event, "sc") == Some(EXIT_SYSCALL)
                && field_str(event, "comm") == Some(NETMAP_COMM)
            {
                if !self.probe_reached.load(Ordering::Acquire) {
                    return Verdict::Fail(Step::ExitedUnreached);
                }
                self.exited.store(true, Ordering::Release);
            }
            Verdict::Pending
        }
    }

    impl Witness for MapWitness {
        type Step = Step;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
            match stream {
                Stream::Audit if event.id == APP_LOADED => self.note_bundle_loaded(event),
                Stream::Audit if event.id == SYSCALL_INVOKED => return self.note_syscall(event),
                Stream::Log => {
                    if let Some(window) = window_shown(event) {
                        self.windows.note(window);
                    } else if tairix_log::registry::NETMAP.contains(event.id) {
                        return self.note_probe(event);
                    }
                }
                Stream::Audit => {}
            }
            Verdict::Pending
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(MapWitness, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
