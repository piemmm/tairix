//! `plans/NETMAP.md` `NM2c` QEMU integration test: boot the graphical desktop
//! with a router-advertising network peer, launch `netmap` from the program
//! library, and hold the run to the map drawing its interface, subnet and
//! gateway tiers on screen.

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
    use tairix_test_netmap_qemu_aarch64::{EXIT_SYSCALL, NETMAP_APP_NAME, NETMAP_COMM};

    tairix_itest_finisher::failure_table! {
        /// Where the map run failed.
        pub enum Step {
            /// The map exited before a probe of its reached a host.
            ExitedUnreached = 1 => "the map exited with no probe of its having reached a host",
        }
    }

    /// The map launched, its window opened, its probe reached a host and it exited, in order.
    struct MapWitness {
        /// Armed by the map bundle's load, then the map's window.
        windows: ShownWindows<1>,
        /// A probe of its reached a host after its window opened.
        probe_reached: AtomicBool,
        /// It exited after its window opened.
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

        /// Arm the window tally on an `APP_LOADED` naming the map bundle.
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

        /// Latch a netmap record counting a reached host, once the window opened.
        fn note_probe(&self, event: &Event<'_>) {
            // Only `PROBE_FINISHED` carries `live`, so no other netmap record matches.
            if self.window_opened() && field_u64(event, "live").is_some_and(|live| live >= 1) {
                self.probe_reached.store(true, Ordering::Release);
            }
        }

        /// Latch the map's own `exit`, once its window opened.
        fn note_syscall(&self, event: &Event<'_>) {
            if self.window_opened()
                && field_str(event, "sc") == Some(EXIT_SYSCALL)
                && field_str(event, "comm") == Some(NETMAP_COMM)
            {
                self.exited.store(true, Ordering::Release);
            }
        }

        /// Once the map has exited, whether its probe reached a host first.
        fn finish(&self) -> Verdict<Step> {
            if !self.exited.load(Ordering::Acquire) {
                return Verdict::Pending;
            }
            if self.probe_reached.load(Ordering::Acquire) {
                Verdict::Pass("netmap's probe reached a host before the map was quit")
            } else {
                // The host quits the map on the finished probe's line whatever it counted.
                Verdict::Fail(Step::ExitedUnreached)
            }
        }
    }

    impl Witness for MapWitness {
        type Step = Step;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
            match stream {
                Stream::Audit if event.id == APP_LOADED => self.note_bundle_loaded(event),
                Stream::Audit if event.id == SYSCALL_INVOKED => {
                    self.note_syscall(event);
                    return self.finish();
                }
                Stream::Log => {
                    if let Some(window) = window_shown(event) {
                        self.windows.note(window);
                    } else if tairix_log::registry::NETMAP.contains(event.id) {
                        self.note_probe(event);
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
