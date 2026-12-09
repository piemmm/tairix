//! Scripts of command lines (`plans/RISCOS-EMULATOR.md` §5): an Obey file,
//! `*Repeat`'s walk and the boot sequence, each run a line at a time through
//! `OS_CLI`.
//!
//! While a script runs, FileSwitch's resume routine is the exit handler, so
//! a program one of its lines starts hands the script back its turn when it
//! exits, as RISC OS 5's Obey and Repeat take theirs back. A script's state
//! is held by its context, not the Rust stack the program's start unwound,
//! and scripts nest, each its depth's. A program that ends in an error ends
//! every script it was started from, as on RISC OS 5. A script that fails
//! once it has gone on fails as it would have had no program left the
//! call: the line of the script that ran it fails, or, where a program ran
//! it, the program does.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::any::Any;

use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::{self as swi, environment};
use tairix_riscos_kernel::swi::X;

/// The routine FileSwitch holds for resuming a script.
pub(crate) const RESUME: usize = 0;

/// Where a script's lines come from.
pub(crate) enum Source {
    /// An Obey file, read as the Obey module reads one.
    Obey(crate::obey::File),
    /// The boot sequence's lines.
    Boot(crate::boot::Sequence),
    /// Lines made beforehand.
    Made(VecDeque<Vec<u8>>),
}

impl Source {
    /// The next line, none after the last.
    fn next(&mut self, os: &mut Os<'_>) -> Result<Option<Vec<u8>>, Fail> {
        match self {
            Self::Obey(file) => file.next(os),
            Self::Boot(sequence) => sequence.next(os),
            Self::Made(lines) => Ok(lines.pop_front()),
        }
    }

    /// What it holds let go: an Obey file's open file closed.
    fn close(self, os: &mut Os<'_>) -> Result<(), Fail> {
        match self {
            Self::Obey(file) => file.close(os),
            Self::Boot(_) | Self::Made(_) => Ok(()),
        }
    }
}

/// What a script does with a line's error.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum OnError {
    /// It ends, with the error.
    Stop,
    /// It keeps the error as a failure and goes on.
    Report,
}

/// A line a reporting script could not run, and the error it gave.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Failure {
    /// The line.
    pub line: Vec<u8>,
    /// The error's number.
    pub number: u32,
    /// The error's text.
    pub text: Vec<u8>,
}

/// The most failures a report keeps: a containment bound on what a boot of
/// a hostile disc may hold, the rest counted.
pub const FAILURES_MOST: usize = 64;

/// What reporting scripts met: each line that failed, in the order met, as
/// many as a report keeps, and how many more there were.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Report {
    /// The failures kept.
    pub failures: Vec<Failure>,
    /// How many more there were.
    pub omitted: u32,
}

impl Report {
    /// `failure` kept, or counted past the bound: whether there was room to
    /// keep it.
    fn keep(&mut self, failure: Failure) -> bool {
        if self.failures.len() >= FAILURES_MOST {
            self.omitted = self.omitted.saturating_add(1);
            return true;
        }
        if self.failures.try_reserve(1).is_err() {
            return false;
        }
        self.failures.push(failure);
        true
    }

    /// `later`'s failures after these, within the bound.
    fn absorb(&mut self, later: Self) {
        for failure in later.failures {
            if !self.keep(failure) {
                self.omitted = self.omitted.saturating_add(1);
            }
        }
        self.omitted = self.omitted.saturating_add(later.omitted);
    }
}

/// A script under way.
struct Script {
    source: Source,
    on_error: OnError,
    report: Report,
    /// The exit handler it stands in front of: its code, workspace and
    /// buffer.
    replaced: [u32; 3],
    /// Whether a line of the script below ran it, rather than a program
    /// that line started: its failure is then that line's.
    nested: bool,
    /// The line control left it during, which a failure handed up from a
    /// script that line ran is the failure of.
    pending: Option<Vec<u8>>,
}

/// The scripts under way, the innermost last: a script's depth is the
/// workspace its exit handler is given.
#[derive(Default)]
pub(crate) struct Scripts {
    stack: Vec<Script>,
    /// What reporting scripts that ended after a program they started met,
    /// for their owner to take.
    reported: Report,
}

/// `source` run as a script, its errors handled as `on_error` says: what a
/// reporting script met.
///
/// # Errors
///
/// A stopping script's error, or the unwind a program one of its lines
/// starts leaves by, after which the script goes on when the program exits.
pub(crate) fn run(os: &mut Os<'_>, source: Source, on_error: OnError) -> Result<Report, Fail> {
    let routine = routine(os)?;
    let replaced = exit_handler(os, [0; 3])?;
    let depth = push(os, routine, replaced, source, on_error)?;
    exit_handler(os, [routine, depth, 0])?;
    let ran = run_lines(os, depth);
    if let Err(Fail::Unwind(unwind)) = ran {
        return Err(Fail::Unwind(unwind));
    }
    let report = finish(os, depth);
    ran.and(report)
}

/// FileSwitch's resume routine, the exit handler while a script runs: the
/// script R12 names goes on from its next line, then ends as the program it
/// now is ends — through the exit handler it stood in front of, or failing.
/// A failure goes to the line that ran the script where a script's line
/// did, which goes on in turn; otherwise it is raised as the program's.
pub(crate) fn resumed(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let mut depth = regs.r[12];
    let at = usize::try_from(depth).unwrap_or(usize::MAX);
    let (owned, ended) = with(os, |scripts| {
        let owned = (1..=scripts.stack.len()).contains(&at);
        let kept = if owned { at } else { 0 };
        (owned, scripts.stack.split_off(kept))
    })?;
    close_all(os, ended);
    if !owned {
        return end_unowned(os);
    }
    take_pending(os, depth);
    let mut ran = run_lines(os, depth);
    loop {
        if let Err(Fail::Unwind(unwind)) = ran {
            return Err(Fail::Unwind(unwind));
        }
        let below = script_at(os, depth)
            .filter(|script| script.nested)
            .and(depth.checked_sub(1));
        let finished = finish(os, depth);
        match (ran.and(finished), below) {
            (Ok(report), _) => {
                with(os, |scripts| scripts.reported.absorb(report))?;
                return exit(os);
            }
            (Err(Fail::Error(block)), Some(running)) => {
                depth = running;
                let line = take_pending(os, depth).unwrap_or_default();
                ran = line_failed(os, depth, line, block).and_then(|()| run_lines(os, depth));
            }
            (Err(Fail::Error(block)), None) => return Err(Fail::Unwind(os.raise_or_exit(block))),
            (Err(unwind), _) => return Err(unwind),
        }
    }
}

/// What reporting scripts that ended after a program they started met,
/// taken.
pub(crate) fn take_reported(os: &mut Os<'_>) -> Report {
    os.extension::<Scripts>()
        .map(|scripts| core::mem::take(&mut scripts.reported))
        .unwrap_or_default()
}

/// The routine scripts are resumed through.
fn routine(os: &mut Os<'_>) -> Result<u32, Fail> {
    match os.routine_of(&crate::fileswitch::FILE_SWITCH, RESUME) {
        Some(at) => Ok(at),
        None => Err(os.error(tairix_riscos_kernel::filing::NOT_PRESENT)),
    }
}

/// The exit handler set to `handler` — its code, workspace and buffer — or
/// read where its code is zero: the one it replaced.
fn exit_handler(os: &mut Os<'_>, handler: [u32; 3]) -> Result<[u32; 3], Fail> {
    let mut regs = Regs::default();
    regs.r[0] = environment::EXIT;
    regs.r[1..4].copy_from_slice(&handler);
    os.perform(X | swi::CHANGE_ENVIRONMENT, &mut regs)?;
    Ok([regs.r[1], regs.r[2], regs.r[3]])
}

/// `work` on the current context's scripts, held from its first one on:
/// they go on through its own exit handler.
fn with<T>(os: &mut Os<'_>, work: impl FnOnce(&mut Scripts) -> T) -> Result<T, Fail> {
    if os.extension::<Scripts>().is_none() {
        os.hold_context_extension(Scripts::default(), ended)?;
    }
    match os.extension::<Scripts>() {
        Some(scripts) => Ok(work(scripts)),
        None => Err(os.no_memory()),
    }
}

/// The script pushed, standing in front of `replaced`: its depth. Scripts
/// no exit handler leads back to are let go first: those above the one
/// whose resume routine `replaced` is, or every one where it is the
/// kernel's default, as a program that failed leaves it. A program's own
/// handler leaves the scripts below it waiting on that program. The new
/// script is nested where the script below is running a line rather than
/// waiting on the program one started.
fn push(
    os: &mut Os<'_>,
    routine: u32,
    replaced: [u32; 3],
    source: Source,
    on_error: OnError,
) -> Result<u32, Fail> {
    let live = if replaced[0] == routine {
        usize::try_from(replaced[1]).unwrap_or(usize::MAX)
    } else if replaced[0] == default_exit_handler(os)?[0] {
        0
    } else {
        usize::MAX
    };
    let stale = with(os, |scripts| {
        let kept = live.min(scripts.stack.len());
        scripts.stack.split_off(kept)
    })?;
    close_all(os, stale);
    let pushed = with(os, |scripts| {
        if scripts.stack.try_reserve(1).is_err() {
            return Err(source);
        }
        let nested = scripts
            .stack
            .last()
            .is_some_and(|below| below.pending.is_none());
        scripts.stack.push(Script {
            source,
            on_error,
            report: Report::default(),
            replaced,
            nested,
            pending: None,
        });
        Ok(scripts.stack.len())
    })?;
    match pushed {
        Ok(depth) => u32::try_from(depth).map_err(|_| os.no_memory()),
        Err(source) => {
            // The refusal to hold it is the one to report.
            let _ = source.close(os);
            Err(os.no_memory())
        }
    }
}

/// Each line of the script at `depth` run in turn, its errors as the script
/// says.
fn run_lines(os: &mut Os<'_>, depth: u32) -> Result<(), Fail> {
    loop {
        let Some(line) = next_line(os, depth)? else {
            return Ok(());
        };
        match os.perform_line(&line) {
            Ok(()) => {}
            Err(Fail::Error(block)) => line_failed(os, depth, line, block)?,
            Err(unwind) => {
                if let Some(script) = script_at(os, depth) {
                    script.pending = Some(line);
                }
                return Err(unwind);
            }
        }
    }
}

/// `line` of the script at `depth` failed with the error at `block`: kept
/// where the script reports its failures, otherwise the script's error.
fn line_failed(os: &mut Os<'_>, depth: u32, line: Vec<u8>, block: u32) -> Result<(), Fail> {
    let reporting = script_at(os, depth).is_some_and(|script| script.on_error == OnError::Report);
    if !reporting {
        return Err(Fail::Error(block));
    }
    let (number, text) = os.read_error(block)?;
    let failure = Failure { line, number, text };
    let kept = script_at(os, depth).is_some_and(|script| script.report.keep(failure));
    if kept {
        Ok(())
    } else {
        Err(Fail::Error(block))
    }
}

/// The line control left the script at `depth` during, taken.
fn take_pending(os: &mut Os<'_>, depth: u32) -> Option<Vec<u8>> {
    script_at(os, depth).and_then(|script| script.pending.take())
}

/// The script at `depth`, where there is one.
fn script_at<'a>(os: &'a mut Os<'_>, depth: u32) -> Option<&'a mut Script> {
    let at = usize::try_from(depth).ok()?.checked_sub(1)?;
    os.extension::<Scripts>()?.stack.get_mut(at)
}

/// The script at `depth`'s next line, read with the script held aside so
/// its source can use the session while the script stays where it is.
fn next_line(os: &mut Os<'_>, depth: u32) -> Result<Option<Vec<u8>>, Fail> {
    let at = usize::try_from(depth).unwrap_or(usize::MAX);
    let taken = with(os, |scripts| {
        (scripts.stack.len() == at)
            .then(|| scripts.stack.pop())
            .flatten()
    })?;
    let Some(mut script) = taken else {
        return Ok(None);
    };
    let line = script.source.next(os);
    with(os, |scripts| scripts.stack.push(script))?;
    line
}

/// The script at `depth` ended: let go, the exit handler it stood in front
/// of back, what it met.
fn finish(os: &mut Os<'_>, depth: u32) -> Result<Report, Fail> {
    let at = usize::try_from(depth).unwrap_or(usize::MAX);
    let ended = with(os, |scripts| {
        (scripts.stack.len() == at)
            .then(|| scripts.stack.pop())
            .flatten()
    })?;
    let Some(script) = ended else {
        return Ok(Report::default());
    };
    let restored = exit_handler(os, script.replaced);
    let closed = script.source.close(os);
    restored.and(closed).map(|()| script.report)
}

/// Scripts that will not go on, let go.
fn close_all(os: &mut Os<'_>, scripts: Vec<Script>) {
    for script in scripts.into_iter().rev() {
        // A script that will not go on has no one to tell of its file's close.
        let _ = script.source.close(os);
    }
}

/// A context's scripts at its end: each one's file closed.
fn ended(os: &mut Os<'_>, value: Box<dyn Any>) {
    if let Ok(scripts) = value.downcast::<Scripts>() {
        close_all(os, scripts.stack);
    }
}

/// The program over, as it ends through the exit handler.
pub(crate) fn exit(os: &mut Os<'_>) -> Result<(), Fail> {
    let mut regs = Regs::default();
    os.perform(swi::EXIT, &mut regs)
}

/// A resume no script owns: the exit handler's default back, and the
/// program over through it.
fn end_unowned(os: &mut Os<'_>) -> Result<(), Fail> {
    let default = default_exit_handler(os)?;
    exit_handler(os, default)?;
    exit(os)
}

/// The kernel's default exit handler: its code, workspace and buffer.
fn default_exit_handler(os: &mut Os<'_>) -> Result<[u32; 3], Fail> {
    let mut regs = Regs::default();
    regs.r[0] = environment::EXIT;
    os.perform(X | swi::READ_DEFAULT_HANDLER, &mut regs)?;
    Ok([regs.r[1], regs.r[2], regs.r[3]])
}
