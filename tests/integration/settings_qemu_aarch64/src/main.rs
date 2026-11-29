//! QEMU integration vertical: open Settings from the system quick-actions
//! menu, walk its sidebar, change the desktop's look through its Appearance
//! pane, and draw the desktop smaller than its output through Displays
//! (`plans/NEW-DESKTOP-SETTINGS.md` DS13, `plans/DISPLAY.md` D11).

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicU32, Ordering};

    use tairix_appload::events::APP_LOADED;
    use tairix_itest_boot_chassis::{Level, NoFailure, Stream, Verdict, Witness};
    use tairix_itest_desktop_witness::{window_shown, ShownWindows};
    use tairix_itest_witness::{field_str, names_bundle};
    use tairix_kernel_core::AuditEvent;
    use tairix_log::Event;
    use tairix_test_settings_qemu_aarch64::{
        is_desktop_document, DESKTOP_CHANGES, RENAME_OP, SETTINGS_APP_NAME,
    };

    /// Passes once every desktop change Settings makes after opening its window is committed.
    struct SettingsCommitted {
        /// Armed by the Settings bundle's load, then counting the window it opens.
        windows: ShownWindows<1>,
        /// Commits of the desktop's published settings document since that window.
        committed: AtomicU32,
    }

    impl SettingsCommitted {
        /// Nothing seen yet.
        const fn new() -> Self {
            Self {
                windows: ShownWindows::new(),
                committed: AtomicU32::new(0),
            }
        }

        /// Arm the window tally if `event` loaded the Settings bundle.
        fn note_bundle_loaded(&self, event: &Event<'_>) {
            if field_str(event, "bundle").is_some_and(|bundle| {
                names_bundle(
                    bundle,
                    tairix_abi::SYSTEM_COMPONENT_STORE,
                    SETTINGS_APP_NAME,
                )
            }) {
                self.windows.arm();
            }
        }

        /// Count `event` if, once the window is open, it renamed over the desktop's document.
        fn note_mutation(&self, event: &Event<'_>) {
            if self.windows.count() == 0 {
                return;
            }
            if field_str(event, "op") == Some(RENAME_OP)
                && field_str(event, "to")
                    .is_some_and(|to| is_desktop_document(field_str(event, "to_from"), to))
            {
                self.committed.fetch_add(1, Ordering::AcqRel);
            }
        }
    }

    impl Witness for SettingsCommitted {
        type Step = NoFailure;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
            match stream {
                Stream::Audit if event.id == APP_LOADED => self.note_bundle_loaded(event),
                Stream::Audit if event.id == AuditEvent::FsNodeMutated.id() => {
                    self.note_mutation(event);
                }
                Stream::Log => {
                    if let Some(window) = window_shown(event) {
                        self.windows.note(window);
                    }
                }
                Stream::Audit => {}
            }
            if self.committed.load(Ordering::Acquire) >= DESKTOP_CHANGES {
                Verdict::Pass("every desktop change Settings made was committed")
            } else {
                Verdict::Pending
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(SettingsCommitted, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
