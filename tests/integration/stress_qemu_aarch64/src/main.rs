//! `plans/STRESSTEST.md` ST5 QEMU integration test: on the production aarch64
//! boot, run the oversubscribed detached `stress` command under its full
//! 120-second timeout and prove the shell and `sysmon` stay interactive while
//! all four CPUs are saturated.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use tairix_itest_boot_chassis::{Level, NoFailure, Stream, Verdict, Witness};
    use tairix_itest_witness::{field_str, SYSCALL_INVOKED};
    use tairix_log::Event;

    /// The load generator's audited `comm`; its workers end by `Terminate`, never `exit`.
    const CONTROLLER_COMM: &str = "stress";

    /// The command the runner types at the prompt `sysmon` restored.
    const PROBE_COMM: &str = "true";

    /// The `stress` exits owed: the foreground detach launcher's and the detached controller's.
    const REQUIRED_STRESS_EXITS: u64 = 2;

    /// Passes once both `stress` exits and the probe's are in, in any order.
    struct StressRun {
        /// Audited `stress` exits seen.
        stress_exits: AtomicU64,
        /// The probe's audited exit has been seen.
        probe_exited: AtomicBool,
    }

    impl StressRun {
        /// Nothing seen yet.
        const fn new() -> Self {
            Self {
                stress_exits: AtomicU64::new(0),
                probe_exited: AtomicBool::new(false),
            }
        }
    }

    impl Witness for StressRun {
        type Step = NoFailure;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
            if stream != Stream::Audit {
                return Verdict::Pending;
            }
            if event.id != SYSCALL_INVOKED || field_str(event, "sc") != Some("exit") {
                return Verdict::Pending;
            }
            match field_str(event, "comm") {
                Some(CONTROLLER_COMM) => {
                    self.stress_exits.fetch_add(1, Ordering::AcqRel);
                }
                Some(PROBE_COMM) => self.probe_exited.store(true, Ordering::Release),
                _ => return Verdict::Pending,
            }
            // The probe and the controller's timed end race, so the last witness in passes.
            if self.probe_exited.load(Ordering::Acquire)
                && self.stress_exits.load(Ordering::Acquire) >= REQUIRED_STRESS_EXITS
            {
                Verdict::Pass("both stress exits and the probe's exit are in")
            } else {
                Verdict::Pending
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(StressRun, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
