//! `plans/SMARTRAM.md` and `plans/ICONS.md` QEMU integration test: hold the
//! graphical desktop to its icon artwork while the machine is under real
//! memory pressure.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, Ordering};

    use tairix_appload::events::APP_LOADED;
    use tairix_itest_boot_chassis::{Level, NoFailure, Stream, Verdict, Witness};
    use tairix_itest_desktop_witness::{window_shown, ShownWindows};
    use tairix_itest_port_kernel::SERIAL_SINK;
    use tairix_itest_witness::{field_str, names_bundle};
    use tairix_kernel_core::memstats::MEM_STATS;
    use tairix_log::{Event, EventId, Sink};
    use tairix_reclaim::PressureBand;
    use tairix_test_desktop_pressure_qemu_aarch64::{
        BAR_APP_NAME, PRESSURE_DEEPENED_EVENT, PRESSURE_DEEPENED_MARKER,
        PRESSURE_LEFT_NORMAL_EVENT, PRESSURE_LEFT_NORMAL_MARKER, WINDOWS_AFTER_PRESSURE,
    };

    /// Say `message` under `id` straight to the console: logging it would re-enter the sink.
    fn mark(id: u32, message: &'static str) {
        SERIAL_SINK.write_event(&Event {
            level: Level::Info,
            id: EventId(id),
            message,
            fields: &[],
        });
    }

    /// Passes on the terminal's launch, the band leaving normal, and windows opened after it.
    struct DesktopPressure {
        /// The terminal's bundle was loaded.
        launched: AtomicBool,
        /// The windows first shown since the band left normal.
        windows: ShownWindows<WINDOWS_AFTER_PRESSURE>,
        /// The published band has left normal.
        left_normal: AtomicBool,
        /// The band has passed moderate, where the desktop may honestly drop its artwork.
        deepened: AtomicBool,
    }

    impl DesktopPressure {
        /// No witness in.
        const fn new() -> Self {
            Self {
                launched: AtomicBool::new(false),
                windows: ShownWindows::new(),
                left_normal: AtomicBool::new(false),
                deepened: AtomicBool::new(false),
            }
        }

        /// Latch what `event` itself attests, off the stream that may attest it.
        fn note(&self, event: &Event<'_>, stream: Stream) {
            match stream {
                Stream::Audit if event.id == APP_LOADED => {
                    if field_str(event, "bundle").is_some_and(|bundle| {
                        names_bundle(bundle, tairix_abi::SYSTEM_APPLICATION_STORE, BAR_APP_NAME)
                    }) {
                        self.launched.store(true, Ordering::Release);
                    }
                }
                Stream::Log => {
                    if let Some(window) = window_shown(event) {
                        self.windows.note(window);
                    }
                }
                Stream::Audit => {}
            }
        }

        /// Latch the band the pressure gauge last published, marking each first crossing.
        fn note_pressure(&self) {
            // A peek, never a reading: one would take the frame-allocator lock inside a sink.
            let band = MEM_STATS.published_band();
            if band != PressureBand::Normal && !self.left_normal.swap(true, Ordering::AcqRel) {
                self.windows.arm();
                mark(PRESSURE_LEFT_NORMAL_EVENT, PRESSURE_LEFT_NORMAL_MARKER);
            }
            if !matches!(
                band,
                PressureBand::Normal | PressureBand::Mild | PressureBand::Moderate
            ) && !self.deepened.swap(true, Ordering::AcqRel)
            {
                mark(PRESSURE_DEEPENED_EVENT, PRESSURE_DEEPENED_MARKER);
            }
        }
    }

    impl Witness for DesktopPressure {
        type Step = NoFailure;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
            // The record's own window before the band, so a window shown by the record that
            // moved the band falls below the tally's floor.
            self.note(event, stream);
            self.note_pressure();
            if self.launched.load(Ordering::Acquire)
                && self.left_normal.load(Ordering::Acquire)
                && self.windows.count() >= WINDOWS_AFTER_PRESSURE
            {
                Verdict::Pass("windows kept opening after the pressure band left normal")
            } else {
                Verdict::Pending
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(DesktopPressure, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
