//! What an emulated run leaves behind and how its outcome is told, one way for
//! the QEMU matrix and for the cards the image step boots.

use std::fmt::Display;
use std::path::{Path, PathBuf};

use tairix_qemu::{CpuState, Outcome};

/// One emulated run: what every message about it calls it, and where its
/// evidence is kept.
pub(super) struct GuestRun {
    name: String,
    serial_log: PathBuf,
    cpu_dump: PathBuf,
}

impl GuestRun {
    /// The run `name`, its transcript to be kept at `serial_log` and the state
    /// of a guest that hung or died at `cpu_dump`.
    ///
    /// # Errors
    /// An earlier run's evidence that could not be removed.
    pub(super) fn begin(
        name: String,
        serial_log: PathBuf,
        cpu_dump: PathBuf,
    ) -> Result<Self, String> {
        remove_stale_sidecar(&name, "serial log", &serial_log)?;
        // Written only when a run hangs or its kernel dies: one left behind
        // reads as this run's, beside a transcript of something else.
        remove_stale_sidecar(&name, "cpu dump", &cpu_dump)?;
        Ok(Self {
            name,
            serial_log,
            cpu_dump,
        })
    }

    /// Where the transcript is kept.
    pub(super) fn serial_log(&self) -> &Path {
        &self.serial_log
    }

    /// Keep the guest's whole transcript, whatever the run's outcome.
    ///
    /// A failure's message carries it too, which a terminal or a CI log may
    /// cut, and a pass prints none: the file is how a reader checks afterwards
    /// that a pass came from what the run was to show.
    ///
    /// # Errors
    /// The transcript that could not be written.
    pub(super) fn keep(&self, serial: &str) -> Result<(), String> {
        std::fs::write(&self.serial_log, serial).map_err(|e| {
            format!(
                "{}: persist serial transcript {}: {e}",
                self.name,
                self.serial_log.display()
            )
        })
    }

    /// The transcript of a guest that passed.
    ///
    /// # Errors
    /// How the run ended otherwise, with its transcript and what the guest's
    /// CPUs were doing; their stacks, the bulk, go to the file it names.
    pub(super) fn passed<'o>(&self, outcome: &'o Outcome) -> Result<&'o str, String> {
        let serial = outcome.serial();
        let Some(failure) = outcome.failure() else {
            return Ok(serial);
        };
        let (kept, shown) = match failure.state {
            None => (String::new(), String::new()),
            Some((when, state)) => (
                format!(
                    "; guest cpu state and stacks: {}",
                    self.keep_cpu_state(state)?
                ),
                format!("--- guest cpu state {when} ---\n{}\n", state.summary),
            ),
        };
        Err(format!(
            "{} {} (no retries per AGENTS.md §7; full serial: {}{kept})\n\
             --- serial ---\n{serial}\n{shown}--- end ---",
            self.name,
            failure.how,
            self.serial_log.display(),
        ))
    }

    /// Keep what a killed guest's CPUs were doing, and answer with where: every
    /// one halted (a wake was lost), or one still running with interrupts
    /// masked (a spin), which exists only for as long as QEMU does.
    fn keep_cpu_state(&self, state: &CpuState) -> Result<String, String> {
        let path = self.cpu_dump.display();
        std::fs::write(&self.cpu_dump, state.to_string())
            .map_err(|e| format!("{}: persist guest cpu state {path}: {e}", self.name))?;
        Ok(path.to_string())
    }
}

/// Remove a file an earlier run left at `path`, so this one can never publish
/// another's bytes; an absent one is the normal case. `kind` names it in the
/// error a genuine failure raises.
///
/// # Errors
/// The file that is there and could not be removed.
pub(super) fn remove_stale_sidecar(
    run: impl Display,
    kind: &str,
    path: &Path,
) -> Result<(), String> {
    std::fs::remove_file(path)
        .or_else(|e| match e.kind() {
            std::io::ErrorKind::NotFound => Ok(()),
            _ => Err(e),
        })
        .map_err(|e| format!("{run}: remove stale {kind} {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::{remove_stale_sidecar, GuestRun};
    use tairix_fuzzseed::scratch::Scratch;
    use tairix_qemu::{CpuState, Outcome};

    const TRANSCRIPT: &str = "boot\0serial\nlast line\n";

    /// A run in a directory of its own that an earlier run left evidence in.
    fn begun() -> (Scratch, GuestRun) {
        let dir = Scratch::under(&std::env::temp_dir(), "xtask-guest-run");
        let at = |name: &str| dir.path().join(name);
        for left in ["serial.log", "cpu.txt"] {
            std::fs::write(at(left), "an earlier run's").expect("written");
        }
        let run = GuestRun::begin("the run".into(), at("serial.log"), at("cpu.txt"));
        (dir, run.expect("begun"))
    }

    #[test]
    fn a_run_starts_with_none_of_an_earlier_ones_evidence() {
        let (_dir, run) = begun();
        assert!(!run.serial_log.exists() && !run.cpu_dump.exists());
        assert_eq!(remove_stale_sidecar("it", "dump", &run.cpu_dump), Ok(()));
    }

    #[test]
    fn the_transcript_is_kept_and_answered_with_as_it_was_printed() {
        let (_dir, run) = begun();
        run.keep(TRANSCRIPT).expect("kept");
        let kept = std::fs::read_to_string(run.serial_log()).expect("read");
        assert_eq!(kept, TRANSCRIPT);
        let outcome = Outcome::Pass {
            serial: TRANSCRIPT.into(),
        };
        assert_eq!(run.passed(&outcome), Ok(TRANSCRIPT));
        assert!(!run.cpu_dump.exists());
    }

    /// A failed run's message carries the CPU summary; the stacks, the bulk,
    /// go whole to the file it names.
    #[test]
    fn a_failed_run_keeps_its_stacks_in_the_file_it_names() {
        let (_dir, run) = begun();
        let outcome = Outcome::Fatal {
            record: "id=4012 kernel stack corrupt cpu=0".into(),
            serial: TRANSCRIPT.into(),
            cpu_state: CpuState {
                summary: "CPU#0\n".into(),
                stacks: "--- CPU#0 stack from 0x1000 ---\n".into(),
            },
        };
        let told = run.passed(&outcome).expect_err("a fatal run fails");
        for part in [
            "the run FATAL: the guest's kernel stopped: id=4012 kernel stack corrupt cpu=0",
            &format!("full serial: {}", run.serial_log.display()),
            &format!("guest cpu state and stacks: {}", run.cpu_dump.display()),
            TRANSCRIPT,
            "at the record ---\nCPU#0\n\n--- end ---",
        ] {
            assert!(told.contains(part), "no {part:?} in {told}");
        }
        assert!(!told.contains("CPU#0 stack"), "{told}");
        assert_eq!(
            std::fs::read_to_string(&run.cpu_dump).expect("read"),
            "CPU#0\n--- CPU#0 stack from 0x1000 ---\n"
        );
    }
}
