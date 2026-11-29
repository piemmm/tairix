//! `plans/APPWIN.md` AW5 QEMU integration test: two trusted pickers of one
//! application up at once, each concluding on its own.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_boot_chassis::{Level, NoFailure, Stream, Verdict, Witness};
    use tairix_itest_port_kernel::SERIAL_SINK;
    use tairix_itest_witness::{marker, ChainNote, SyscallChain, SYSCALL_INVOKED};
    use tairix_log::{Event, Sink};
    use tairix_test_filepicks_qemu_aarch64::{
        FOREIGN_VIEWER_MARKER, PICKS, PICK_CHAIN, PICK_STEP_MARKERS, VIEWER_REDEEM_STEP,
    };

    /// Passes once [`PICKS`] picks concluded, every redeem from one kernel-attested task.
    struct Picks {
        /// The picks concluded so far.
        concluded: SyscallChain,
    }

    impl Picks {
        /// No pick concluded yet.
        const fn new() -> Self {
            Self {
                concluded: SyscallChain::new(&PICK_CHAIN, VIEWER_REDEEM_STEP),
            }
        }
    }

    impl Witness for Picks {
        type Step = NoFailure;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
            if stream != Stream::Audit {
                return Verdict::Pending;
            }
            if event.id != SYSCALL_INVOKED {
                return Verdict::Pending;
            }
            // Each hop is said, so a run that does not pass names the one missing.
            let said = match self.concluded.note(event) {
                ChainNote::Latched { step, .. } => PICK_STEP_MARKERS.get(step).copied(),
                ChainNote::Foreign => Some(FOREIGN_VIEWER_MARKER),
                ChainNote::Unrelated => None,
            };
            if let Some(said) = said {
                SERIAL_SINK.write_event(&marker(said));
            }
            if self.concluded.rounds() >= PICKS {
                Verdict::Pass("every pick concluded into the one viewer")
            } else {
                Verdict::Pending
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(Picks, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
