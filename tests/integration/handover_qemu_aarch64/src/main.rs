//! `plans/VIEW.md` and `plans/APPWIN.md` AW5 QEMU integration test: a document
//! activated in the file manager's own window carries its authority across
//! three principals into the viewer already running.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_boot_chassis::{Level, NoFailure, Stream, Verdict, Witness};
    use tairix_itest_port_kernel::SERIAL_SINK;
    use tairix_itest_witness::{marker, ChainNote, SyscallChain, SYSCALL_INVOKED};
    use tairix_log::{Event, Sink};
    use tairix_test_handover_qemu_aarch64::{
        FOREIGN_VIEWER_MARKER, RELAY_CHAIN, RELAY_ROUNDS, RELAY_STEP_MARKERS, VIEWER_REDEEM_STEP,
    };

    /// Passes once [`RELAY_ROUNDS`] relays landed, every viewer redeem from one attested task.
    struct HandOver {
        /// The relays completed so far.
        relays: SyscallChain,
    }

    impl HandOver {
        /// No relay seen yet.
        const fn new() -> Self {
            Self {
                relays: SyscallChain::new(&RELAY_CHAIN, VIEWER_REDEEM_STEP),
            }
        }
    }

    impl Witness for HandOver {
        type Step = NoFailure;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
            if stream != Stream::Audit {
                return Verdict::Pending;
            }
            if event.id != SYSCALL_INVOKED {
                return Verdict::Pending;
            }
            // Each hop is said, so a run that does not pass shows how far the authority travelled.
            let said = match self.relays.note(event) {
                ChainNote::Latched { step, .. } => RELAY_STEP_MARKERS.get(step).copied(),
                ChainNote::Foreign => Some(FOREIGN_VIEWER_MARKER),
                ChainNote::Unrelated => None,
            };
            if let Some(said) = said {
                SERIAL_SINK.write_event(&marker(said));
            }
            if self.relays.rounds() >= RELAY_ROUNDS {
                Verdict::Pass("every relay reached the viewer already running")
            } else {
                Verdict::Pending
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(HandOver, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
