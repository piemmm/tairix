//! The boot sequence (`plans/RISCOS-EMULATOR.md` §6, decision 16): the
//! session's home made ready as RISC OS's boot application leaves a machine,
//! and the command-line half of the boot run on the user's own disc.
//!
//! On the user's own disc, `!Boot` is laid out as RISC OS 5 lays it out,
//! made where the disc has none and never written over where it has one.
//! The boot and choices variables are set as the PRM's boot application sets
//! them, then `PreDesktop` is obeyed and each object in `PreDesk` run as its
//! kind asks, the directories last, as a script that keeps each failure and
//! goes on; a `!Boot` that is a file is a boot file, run as RISC OS runs one.
//! Then the desktop half, as RISC OS 5's desktop boot runs it through the
//! Filer: each application in `Resources` booted, in its catalogue's order,
//! and each object in `Tasks` run as a task of its own. A session with no
//! disc of its own keeps `Choices:` on its memory disc and runs no boot
//! sequence.
//!
//! `System:` is set in every session: programs were told to stop where it
//! is not, though what they want of it is in the ROM. The user's own
//! `!System`, booted with the rest of `Resources`, sets it to itself.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use tairix_riscos_kernel::filing::filetype::{ABSOLUTE, BASIC, MODULE, OBEY, SPRITE, UTILITY};
use tairix_riscos_kernel::os::{Fail, Os};
use tairix_riscos_kernel::release::RELEASE;

use crate::bootcommands::objects::{objects, Object, DIRECTORY, FILE, IMAGE};
use crate::hostfs;
use crate::script::{self, OnError, Source};

pub use crate::script::{Failure, Report, FAILURES_MOST};

/// The directory of `!Boot` holding the applications booted with the
/// desktop, which an isolated session is handed in its disc's place.
pub const RESOURCES: &[u8] = b"Resources";

/// `*Run` and the space before what it runs: the command that runs a file as
/// its type says.
pub const RUN: &[u8] = b"Run ";

/// `!Boot`'s skeleton, each directory by its leaves below the disc's root,
/// made in turn where the disc has no `!Boot`.
const SKELETON: [&[&[u8]]; 7] = [
    &[BOOT],
    &[BOOT, b"Choices"],
    &[BOOT, b"Choices", b"Boot"],
    &[BOOT, b"Choices", b"Boot", b"PreDesk"],
    &[BOOT, b"Choices", b"Boot", b"Tasks"],
    &[BOOT, RESOURCES],
    &[BOOT, b"Library"],
];

/// The boot application's directory, below the disc's root.
const BOOT: &[u8] = b"!Boot";
/// The directories the boot runs before and with the desktop, as RISC OS 5's
/// boot application names them.
const TO_BE_LOADED: &[u8] = b"Boot:Choices.Boot.PreDesk";
const TO_BE_TASKS: &[u8] = b"Boot:Choices.Boot.Tasks";
/// The library the boot puts on the run path.
const LIBRARY: &[u8] = b",Boot:Library.";
/// `Boot$State` while the command-line half runs, and while the desktop
/// half does.
const COMMANDS: &[u8] = b"commands";
const DESKTOP: &[u8] = b"desktop";
/// The directory of the applications the desktop half boots.
const TO_BE_BOOTED: &[u8] = b"Boot:Resources";
/// Where `System:` is before any `!System` is booted: among the ROM's
/// resources, which no program can write.
const SYSTEM: &[u8] = b"Resources:$.Resources.System";
/// `Boot$Unique` for a boot application on the machine's own disc.
const LOCAL: &[u8] = b"Local";

/// The session's home made ready and, on the user's own disc, the
/// command-line half of the boot run: what the session's start calls once
/// its modules are up.
///
/// # Errors
///
/// An unwind that leaves the boot, as a program run from `PreDesk` that
/// becomes the application leaves it — the boot goes on once it exits, its
/// failures then for [`reported`] — or HostFS not being active.
pub fn start(os: &mut Os<'_>) -> Result<Report, Fail> {
    let (root, own) = hostfs::home(os)?;
    set_system(os)?;
    if !own {
        set_choices(os, &root)?;
        return Ok(Report::default());
    }
    let boot = joined(os, &[&root, b".", BOOT])?;
    let kind = os.object_kind(&boot)?;
    if kind == FILE {
        let line = joined(os, &[RUN, &boot])?;
        let mut lines = VecDeque::new();
        if lines.try_reserve(1).is_err() {
            return Err(os.no_memory());
        }
        lines.push_back(line);
        return run(os, Source::Made(lines));
    }
    let mut skeleton = VecDeque::new();
    if kind != DIRECTORY && kind != IMAGE {
        for leaves in SKELETON {
            let line = cdir(os, &root, leaves)?;
            if skeleton.try_reserve(1).is_err() {
                return Err(os.no_memory());
            }
            skeleton.push_back(line);
        }
    }
    set_boot(os, &boot)?;
    let choices = joined(os, &[&boot, b".Choices"])?;
    set_choices(os, &choices)?;
    let pre_desktop = joined(os, &[&choices, b".Boot.PreDesktop"])?;
    run(
        os,
        Source::Boot(Sequence {
            skeleton,
            pre_desktop: Some(pre_desktop),
            pre_desk: None,
            desktop: None,
        }),
    )
}

/// `System:` set to its place among the ROM's resources: by the boot before
/// anything of the user's, and by a session that boots nothing before its
/// program runs.
///
/// # Errors
///
/// The refusal where there is no memory for the variables.
pub fn set_system(os: &mut Os<'_>) -> Result<(), Fail> {
    os.set_string_variable(b"System$Dir", SYSTEM)?;
    let path = joined(os, &[SYSTEM, b"."])?;
    os.set_string_variable(b"System$Path", &path)
}

/// What a boot that went on once a program it started exited met.
pub fn reported(os: &mut Os<'_>) -> Report {
    script::take_reported(os)
}

/// `source` run as the boot runs its lines: each failure kept.
fn run(os: &mut Os<'_>, source: Source) -> Result<Report, Fail> {
    script::run(os, source, OnError::Report)
}

/// The boot's lines: the skeleton's, `PreDesktop` obeyed where there is
/// one, then `PreDesk`'s, then the desktop half's, each listed once it is
/// reached so what came before can add to it.
pub(crate) struct Sequence {
    skeleton: VecDeque<Vec<u8>>,
    pre_desktop: Option<Vec<u8>>,
    pre_desk: Option<VecDeque<Vec<u8>>>,
    desktop: Option<VecDeque<Vec<u8>>>,
}

impl Sequence {
    /// The next line, none after the last.
    pub(crate) fn next(&mut self, os: &mut Os<'_>) -> Result<Option<Vec<u8>>, Fail> {
        if let Some(line) = self.skeleton.pop_front() {
            return Ok(Some(line));
        }
        if let Some(pre_desktop) = self.pre_desktop.take() {
            if os.object_kind(&pre_desktop)? == FILE {
                return joined(os, &[b"Obey -c ", &pre_desktop]).map(Some);
            }
        }
        if self.pre_desk.is_none() {
            self.pre_desk = Some(pre_desk(os)?);
        }
        if let Some(line) = self.pre_desk.as_mut().and_then(VecDeque::pop_front) {
            return Ok(Some(line));
        }
        if self.desktop.is_none() {
            os.set_string_variable(b"Boot$State", DESKTOP)?;
            self.desktop = Some(desktop(os)?);
        }
        Ok(self.desktop.as_mut().and_then(VecDeque::pop_front))
    }
}

/// The desktop half's lines: `Filer_Boot` for each application in
/// `Resources`, then `Filer_Run` for each object in `Tasks`, each in its
/// directory's order; none for a directory that cannot be listed.
fn desktop(os: &mut Os<'_>) -> Result<VecDeque<Vec<u8>>, Fail> {
    let mut lines = VecDeque::new();
    for (directory, command, applications) in [
        (TO_BE_BOOTED, &b"Filer_Boot "[..], true),
        (TO_BE_TASKS, b"Filer_Run ", false),
    ] {
        let found = match objects(os, directory) {
            Ok(found) => found,
            Err(Fail::Error(_)) => continue,
            Err(unwind) => return Err(unwind),
        };
        for object in &found {
            let application =
                matches!(object.kind, DIRECTORY | IMAGE) && object.leaf.first() == Some(&b'!');
            if applications && !application {
                continue;
            }
            let line = joined(os, &[command, directory, b".", &object.leaf])?;
            if lines.try_reserve(1).is_err() {
                return Err(os.no_memory());
            }
            lines.push_back(line);
        }
    }
    Ok(lines)
}

/// `parts` end to end.
fn joined(os: &mut Os<'_>, parts: &[&[u8]]) -> Result<Vec<u8>, Fail> {
    tairix_util::fallible::joined(parts).ok_or_else(|| os.no_memory())
}

/// The `CDir` that makes the directory `leaves` names below `root`.
fn cdir(os: &mut Os<'_>, root: &[u8], leaves: &[&[u8]]) -> Result<Vec<u8>, Fail> {
    let mut line = joined(os, &[b"CDir ", root])?;
    for leaf in leaves {
        if line.try_reserve(1 + leaf.len()).is_err() {
            return Err(os.no_memory());
        }
        line.push(b'.');
        line.extend_from_slice(leaf);
    }
    Ok(line)
}

/// The boot variables for the boot application `boot`, as the PRM's boot
/// application sets them.
fn set_boot(os: &mut Os<'_>, boot: &[u8]) -> Result<(), Fail> {
    os.set_string_variable(b"Boot$Dir", boot)?;
    let path = joined(os, &[boot, b"."])?;
    os.set_string_variable(b"Boot$Path", &path)?;
    let mut version = [0; 8];
    let digits = RELEASE.iter().filter(|b| b.is_ascii_digit());
    let length = version
        .iter_mut()
        .zip(digits)
        .map(|(slot, &digit)| *slot = digit)
        .count();
    os.set_string_variable(b"Boot$OSVersion", &version[..length])?;
    os.set_string_variable(b"Boot$State", COMMANDS)?;
    os.set_string_variable(b"Boot$Unique", LOCAL)?;
    os.set_string_variable(b"Boot$ToBeLoaded", TO_BE_LOADED)?;
    os.set_string_variable(b"Boot$ToBeTasks", TO_BE_TASKS)?;
    let run = os.variable_text(b"Run$Path")?.unwrap_or_default();
    let run = joined(os, &[&run, LIBRARY])?;
    os.set_string_variable(b"Run$Path", &run)
}

/// The choices variables for the choices directory `choices`: written there,
/// and read from there first.
fn set_choices(os: &mut Os<'_>, choices: &[u8]) -> Result<(), Fail> {
    os.set_string_variable(b"Choices$Dir", choices)?;
    os.set_string_variable(b"Choices$Write", choices)?;
    let path = joined(os, &[choices, b"."])?;
    os.set_string_variable(b"Choices$Path", &path)
}

/// The line for each object in `PreDesk`, as the PRM's boot application
/// runs them, the directories after the files; none where it cannot be
/// listed.
fn pre_desk(os: &mut Os<'_>) -> Result<VecDeque<Vec<u8>>, Fail> {
    let found = match objects(os, TO_BE_LOADED) {
        Ok(found) => found,
        Err(Fail::Error(_)) => return Ok(VecDeque::new()),
        Err(unwind) => return Err(unwind),
    };
    let (directories, files): (Vec<&Object>, Vec<&Object>) =
        found.iter().partition(|object| object.kind == DIRECTORY);
    let mut lines = VecDeque::new();
    for object in files.into_iter().chain(directories) {
        let name = joined(os, &[TO_BE_LOADED, b".", &object.leaf])?;
        let Some(line) = pre_desk_line(os, object, &name)? else {
            continue;
        };
        if lines.try_reserve(1).is_err() {
            return Err(os.no_memory());
        }
        lines.push_back(line);
    }
    Ok(lines)
}

/// The command that runs `object`, named `name`, from `PreDesk`; none for a
/// directory with no `!Run`.
fn pre_desk_line(os: &mut Os<'_>, object: &Object, name: &[u8]) -> Result<Option<Vec<u8>>, Fail> {
    if object.kind == DIRECTORY {
        let run = joined(os, &[name, b".!Run"])?;
        if os.object_kind(&run)? != FILE {
            return Ok(None);
        }
        return joined(os, &[RUN, &run]).map(Some);
    }
    let command: &[u8] = match object.file_type() {
        Some(OBEY) => b"Obey -c ",
        Some(ABSOLUTE | UTILITY) => RUN,
        Some(SPRITE) => b"IconSprites ",
        Some(MODULE) => b"RMLoad ",
        Some(BASIC) => b"BASIC -quit ",
        _ => b"Load ",
    };
    joined(os, &[command, name]).map(Some)
}
