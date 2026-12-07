//! The work `Filer_Action` is handed, walked through FileSwitch a unit at a
//! time — an object met, a directory's entries read, a directory left, a
//! chunk of a file copied — so that a poll comes between any two. A unit is
//! kept until it is done: one FileSwitch refuses stops the work on it, to be
//! tried again, skipped or abandoned. An operation whose progress is shown
//! against the whole is measured first, as RISC OS 5.30's counts what it has
//! to go. Files are copied a chunk at a time rather than by `OS_FSControl`
//! 26, which copies a whole file in one call.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use tairix_fsmeta::preset::acorn;
use tairix_riscos_kernel::filing::fs::attribute::LOCKED;
use tairix_riscos_kernel::filing::fs::kind::{DIRECTORY, FILE, IMAGE, NOT_FOUND};
use tairix_riscos_kernel::filing::fs::{stamp, Layout};
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::{self as swi, file, find, fs_control, gbpb};
use tairix_riscos_kernel::swi::X;
use tairix_util::fallible::{copied, joined};

use crate::filer::{canonical, object_error};

/// What `Filer_Action` is asked to do, as `FilerAction_SendStartOperation`
/// numbers it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Operation {
    Copy,
    Move,
    Delete,
    Access,
    SetType,
    Count,
    CopyMove,
    CopyLocal,
    Stamp,
    Find,
}

impl Operation {
    pub(super) const fn of(number: u32) -> Option<Self> {
        Some(match number {
            0 => Self::Copy,
            1 => Self::Move,
            2 => Self::Delete,
            3 => Self::Access,
            4 => Self::SetType,
            5 => Self::Count,
            6 => Self::CopyMove,
            7 => Self::CopyLocal,
            8 => Self::Stamp,
            9 => Self::Find,
            _ => return None,
        })
    }

    pub(super) const fn copies(self) -> bool {
        matches!(self, Self::Copy | Self::CopyMove | Self::CopyLocal)
    }

    /// Whether it goes into the directories it meets: a rename and a change
    /// of type never do, a change of access where it is asked to.
    const fn recurses(self, options: u32) -> bool {
        match self {
            Self::Move | Self::SetType => false,
            Self::Access => options & option::RECURSE != 0,
            _ => true,
        }
    }

    /// Whether what it covers is counted first: a rename's, its objects
    /// alone, as it goes into none.
    const fn measured(self) -> bool {
        !matches!(self, Self::Count | Self::Find)
    }

    const fn confirms(self) -> bool {
        !matches!(self, Self::Count | Self::Find)
    }
}

/// `FilerAction_SendStartOperation`'s options.
pub(super) mod option {
    /// The window from the start, and left at the end.
    pub(in super::super) const VERBOSE: u32 = 1 << 0;
    /// Each object asked about first.
    pub(in super::super) const CONFIRM: u32 = 1 << 1;
    /// Locked objects deleted and written over.
    pub(in super::super) const FORCE: u32 = 1 << 2;
    /// A file copied only over an older one.
    pub(in super::super) const NEWER: u32 = 1 << 3;
    /// A change of access into the directories it meets.
    pub(in super::super) const RECURSE: u32 = 1 << 4;
}

/// The units of work a poll's step does at most.
const UNITS_PER_STEP: usize = 32;
/// The deepest the walk goes into directories, so that one through a
/// filing system whose directories hold themselves still ends.
const DEPTH_MOST: usize = 128;
/// The most bytes of a name the walk reads from FileSwitch.
const NAME_MOST: usize = crate::fileswitch::name::NAME_MOST;

/// An object the work meets: its full name, where a copy of it goes, and
/// what FileSwitch says of it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Object {
    pub(super) path: Vec<u8>,
    dest: Option<Vec<u8>>,
    kind: u32,
    load: u32,
    exec: u32,
    length: u32,
    attributes: u32,
}

impl Object {
    fn try_clone(&self) -> Option<Self> {
        Some(Self {
            path: copied(&self.path)?,
            dest: match &self.dest {
                Some(dest) => Some(copied(dest)?),
                None => None,
            },
            ..*self
        })
    }
}

/// A directory being walked: the entries read but not yet met, where the
/// next read starts, none once it has read them all, and whether anything
/// in it was left, which keeps a delete or a move from taking it.
struct Level {
    dir: Object,
    entries: VecDeque<Object>,
    next: Option<u32>,
    kept: bool,
}

/// A file part-copied: its two handles, while they are open, and the bytes
/// still to come.
struct Copying {
    from: u32,
    to: u32,
    open: bool,
    left: u32,
    object: Object,
}

#[derive(Debug, PartialEq, Eq)]
enum Unit {
    Root(usize),
    Meet(Object),
    Read,
    Leave,
    Copy,
}

impl Unit {
    fn try_clone(&self) -> Option<Self> {
        Some(match self {
            Self::Root(index) => Self::Root(*index),
            Self::Meet(object) => Self::Meet(object.try_clone()?),
            Self::Read => Self::Read,
            Self::Leave => Self::Leave,
            Self::Copy => Self::Copy,
        })
    }
}

/// Where the work stands.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum State {
    Running,
    /// Waiting for the user to say whether the object is to be acted on.
    Asking(Object),
    /// FileSwitch refused: the error's text.
    Stopped(Vec<u8>),
    /// An object found.
    Found(Object),
    /// Done, or abandoned.
    Finished {
        aborted: bool,
    },
}

/// The user's answer to where the work stands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Answer {
    Yes,
    No,
    Quiet,
    Skip,
    Retry,
    Continue,
    Abort,
}

/// Counts of what the work covers, or has done.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) struct Counts {
    pub(super) files: u32,
    pub(super) dirs: u32,
    pub(super) bytes: u64,
}

/// What an operation is given, as its information gives it.
#[derive(Debug, PartialEq, Eq)]
enum Given {
    Nothing,
    Name(Vec<u8>),
    Word(u32),
}

/// A job.
pub(super) struct Job {
    pub(super) op: Operation,
    pub(super) options: u32,
    given: Given,
    base: Vec<u8>,
    roots: Vec<Vec<u8>>,
    measuring: bool,
    next_root: usize,
    stack: Vec<Level>,
    copying: Option<Copying>,
    pending: Option<Unit>,
    /// The pending object's question answered, or its find reported.
    answered: bool,
    confirming: bool,
    pub(super) state: State,
    pub(super) total: Counts,
    pub(super) done: Counts,
    /// The locked objects a delete left.
    pub(super) locked: u32,
    /// The object last met.
    pub(super) at: Vec<u8>,
}

/// The text `info` holds, to its first control character.
fn text(info: &[u8]) -> Option<Vec<u8>> {
    let end = info.iter().position(|&b| b < b' ').unwrap_or(info.len());
    copied(&info[..end])
}

impl Job {
    /// `op` with `options` and its `info`, on the `roots` in `base`: none
    /// where there is no memory for what it is given. A copy within its
    /// directory takes the first object alone.
    pub(super) fn new(
        op: Operation,
        options: u32,
        info: &[u8],
        base: Vec<u8>,
        mut roots: Vec<Vec<u8>>,
    ) -> Option<Self> {
        let given = match op {
            Operation::Copy
            | Operation::Move
            | Operation::CopyMove
            | Operation::CopyLocal
            | Operation::Find => Given::Name(text(info)?),
            Operation::Access | Operation::SetType => Given::Word(
                info.get(..4)
                    .and_then(|word| word.try_into().ok())
                    .map_or(0, u32::from_le_bytes),
            ),
            Operation::Delete | Operation::Count | Operation::Stamp => Given::Nothing,
        };
        if op == Operation::CopyLocal {
            roots.truncate(1);
        }
        Some(Self {
            op,
            options,
            given,
            base,
            roots,
            measuring: op.measured(),
            next_root: 0,
            stack: Vec::new(),
            copying: None,
            pending: None,
            answered: false,
            confirming: options & option::CONFIRM != 0,
            state: State::Running,
            total: Counts::default(),
            done: Counts::default(),
            locked: 0,
            at: Vec::new(),
        })
    }

    /// The selection's directory, and its objects' leaves.
    pub(super) fn selection(&self) -> (&[u8], &[Vec<u8>]) {
        (&self.base, &self.roots)
    }

    /// Whether it is still counting what it covers.
    pub(super) const fn measuring(&self) -> bool {
        self.measuring
    }

    /// As much of the work as a step takes, while it runs.
    ///
    /// # Errors
    ///
    /// What unwinds a call; FileSwitch's refusals stop the work instead.
    pub(super) fn step(&mut self, os: &mut Os<'_>) -> Result<(), Fail> {
        for _ in 0..UNITS_PER_STEP {
            if self.state != State::Running {
                break;
            }
            let Some(unit) = self.pending.take().or_else(|| self.next_unit()) else {
                self.phase_done(os)?;
                continue;
            };
            let Some(kept) = unit.try_clone() else {
                return Err(os.no_memory());
            };
            self.pending = Some(kept);
            match self.perform(os, unit) {
                Ok(true) => self.pending = None,
                Ok(false) => {}
                Err(Fail::Error(block)) => {
                    let (_, why) = os.read_error(block)?;
                    self.state = State::Stopped(why);
                }
                Err(unwind) => return Err(unwind),
            }
        }
        Ok(())
    }

    /// `answer` to where the work stands.
    ///
    /// # Errors
    ///
    /// What unwinds a call made in letting a part-copied file go.
    pub(super) fn answer(&mut self, os: &mut Os<'_>, answer: Answer) -> Result<(), Fail> {
        match (&self.state, answer) {
            (_, Answer::Abort) => {
                self.let_copy_go(os)?;
                self.state = State::Finished { aborted: true };
            }
            (State::Asking(_), Answer::Yes) | (State::Found(_), Answer::Continue) => {
                self.answered = true;
                self.state = State::Running;
            }
            (State::Asking(_), Answer::Quiet) => {
                self.confirming = false;
                self.answered = true;
                self.state = State::Running;
            }
            (State::Asking(_), Answer::No) | (State::Stopped(_), Answer::Skip) => {
                self.skip(os)?;
                self.state = State::Running;
            }
            (State::Stopped(_), Answer::Retry) => self.state = State::Running,
            _ => {}
        }
        Ok(())
    }

    /// The pending unit left undone, what it held let go.
    fn skip(&mut self, os: &mut Os<'_>) -> Result<(), Fail> {
        match self.pending.take() {
            Some(Unit::Copy) => self.let_copy_go(os)?,
            Some(Unit::Read | Unit::Leave) => {
                self.stack.pop();
            }
            _ => {}
        }
        self.answered = false;
        self.keep();
        Ok(())
    }

    /// Something left in the innermost directory, so that it stays.
    fn keep(&mut self) {
        if let Some(level) = self.stack.last_mut() {
            level.kept = true;
        }
    }

    /// The part-copied file's handles closed and the part copied deleted.
    fn let_copy_go(&mut self, os: &mut Os<'_>) -> Result<(), Fail> {
        let Some(copying) = self.copying.take() else {
            return Ok(());
        };
        let (from, to) = if copying.open {
            (close(os, copying.from), close(os, copying.to))
        } else {
            (Ok(()), Ok(()))
        };
        let deleted = copying.object.dest.as_ref().map_or(Ok(()), |dest| {
            on_name(os, dest, |os, at| {
                perform(os, swi::FILE, &[file::DELETE, at])
            })
        });
        from.and(to).and(deleted)
    }

    fn next_unit(&mut self) -> Option<Unit> {
        if self.copying.is_some() {
            return Some(Unit::Copy);
        }
        if let Some(level) = self.stack.last_mut() {
            return Some(match level.entries.pop_front() {
                Some(entry) => Unit::Meet(entry),
                None if level.next.is_some() => Unit::Read,
                None => Unit::Leave,
            });
        }
        (self.next_root < self.roots.len()).then(|| {
            self.next_root += 1;
            Unit::Root(self.next_root - 1)
        })
    }

    /// The pass done: the measured work begun, or the work finished.
    fn phase_done(&mut self, os: &mut Os<'_>) -> Result<(), Fail> {
        if self.measuring {
            self.measuring = false;
            self.next_root = 0;
            return Ok(());
        }
        self.let_copy_go(os)?;
        self.state = State::Finished { aborted: false };
        Ok(())
    }

    /// `unit` done: false where it waits on the user.
    fn perform(&mut self, os: &mut Os<'_>, unit: Unit) -> Result<bool, Fail> {
        match unit {
            Unit::Root(index) => {
                let object = self.root(os, index)?;
                self.meet(os, object)
            }
            Unit::Meet(object) => self.meet(os, object),
            Unit::Read => self.read(os).map(|()| true),
            Unit::Leave => self.leave(os).map(|()| true),
            Unit::Copy => self.copy_chunk(os).map(|()| true),
        }
    }

    /// The selection's object `index`, as FileSwitch reads it, and where a
    /// copy or move of it goes: never onto itself or into itself.
    fn root(&self, os: &mut Os<'_>, index: usize) -> Result<Object, Fail> {
        let leaf = &self.roots[index];
        let path = joined(&[&self.base, b".", leaf]).ok_or_else(|| os.no_memory())?;
        let dest = match (self.op, &self.given) {
            (Operation::Copy | Operation::Move | Operation::CopyMove, Given::Name(to)) => {
                Some(joined(&[to, b".", leaf]).ok_or_else(|| os.no_memory())?)
            }
            (Operation::CopyLocal, Given::Name(to)) => {
                Some(joined(&[&self.base, b".", to]).ok_or_else(|| os.no_memory())?)
            }
            _ => None,
        };
        let mut object = info(os, &path)?;
        if let (Some(dest), true) = (&dest, object.kind != NOT_FOUND) {
            let (from, to) = (canonical(os, &path)?, canonical(os, dest)?);
            // Names compare as the filing systems compare them, Latin-1's
            // letters folded with ASCII's.
            let within = to.len() > from.len()
                && to[from.len()] == b'.'
                && acorn::names_match(&to[..from.len()], &from);
            if within || acorn::names_match(&to, &from) {
                return Err(os.own_error(super::own, super::INTO_ITSELF, &[&path]));
            }
        }
        object.dest = dest;
        Ok(object)
    }

    /// `object` met: counted, acted on, or entered.
    fn meet(&mut self, os: &mut Os<'_>, object: Object) -> Result<bool, Fail> {
        self.at = copied(&object.path).ok_or_else(|| os.no_memory())?;
        let directory = object.kind == DIRECTORY;
        let enters = directory && self.op.recurses(self.options);
        if self.measuring {
            self.count(&object, true);
            if enters {
                self.enter(os, object)?;
            }
            return Ok(true);
        }
        let held = if self.op == Operation::Find {
            let leaf = object
                .path
                .rsplit(|&b| b == b'.')
                .next()
                .unwrap_or_default();
            matches!(&self.given, Given::Name(pattern) if tairix_obey::name::matches(pattern, leaf))
        } else {
            self.confirming && self.op.confirms()
        };
        if object.kind == NOT_FOUND {
            return Err(object_error(os, &object.path, NOT_FOUND));
        }
        if held && !core::mem::take(&mut self.answered) {
            self.state = if self.op == Operation::Find {
                State::Found(object)
            } else {
                State::Asking(object)
            };
            return Ok(false);
        }
        if enters {
            self.entered(os, &object)?;
            self.enter(os, object)?;
        } else {
            self.act(os, object)?;
        }
        Ok(true)
    }

    /// What is done to a directory as the walk goes into it.
    fn entered(&self, os: &mut Os<'_>, dir: &Object) -> Result<(), Fail> {
        match self.op {
            Operation::Copy | Operation::CopyMove | Operation::CopyLocal => {
                let dest = dir.dest.as_deref().unwrap_or_default();
                if info(os, dest)?.kind != DIRECTORY {
                    on_name(os, dest, |os, at| {
                        perform(os, swi::FILE, &[file::CREATE_DIRECTORY, at, 0, 0, 0])
                    })?;
                }
                Ok(())
            }
            Operation::Access => self.set_attributes(os, dir),
            Operation::Stamp => on_name(os, &dir.path, |os, at| {
                perform(os, swi::FILE, &[file::STAMP, at])
            }),
            _ => Ok(()),
        }
    }

    /// `object`, a file or a directory not gone into, acted on.
    fn act(&mut self, os: &mut Os<'_>, object: Object) -> Result<(), Fail> {
        match self.op {
            Operation::Copy | Operation::CopyMove | Operation::CopyLocal => {
                return self.begin_copy(os, object)
            }
            Operation::Move => {
                let dest = object.dest.as_deref().unwrap_or_default();
                on_name(os, &object.path, |os, from| {
                    on_name(os, dest, |os, to| {
                        perform(os, swi::FS_CONTROL, &[fs_control::RENAME, from, to])
                    })
                })?;
            }
            Operation::Delete => {
                if !self.delete(os, &object)? {
                    return Ok(());
                }
            }
            Operation::Access => self.set_attributes(os, &object)?,
            Operation::SetType => {
                if object.kind != DIRECTORY {
                    let kind = self.word();
                    on_name(os, &object.path, |os, at| {
                        perform(os, swi::FILE, &[file::SET_TYPE, at, kind])
                    })?;
                }
            }
            Operation::Stamp => {
                on_name(os, &object.path, |os, at| {
                    perform(os, swi::FILE, &[file::STAMP, at])
                })?;
            }
            Operation::Count | Operation::Find => {}
        }
        self.count(&object, false);
        Ok(())
    }

    fn word(&self) -> u32 {
        match self.given {
            Given::Word(word) => word,
            Given::Nothing | Given::Name(_) => 0,
        }
    }

    /// `object`'s attributes made the operation's word.
    fn set_attributes(&self, os: &mut Os<'_>, object: &Object) -> Result<(), Fail> {
        write_attributes(os, &object.path, self.word())
    }

    /// `object` deleted, a locked one only by force: whether it went.
    fn delete(&mut self, os: &mut Os<'_>, object: &Object) -> Result<bool, Fail> {
        if object.attributes & LOCKED != 0 {
            if self.options & option::FORCE == 0 {
                self.locked += 1;
                self.keep();
                return Ok(false);
            }
            write_attributes(os, &object.path, object.attributes & !LOCKED)?;
        }
        on_name(os, &object.path, |os, at| {
            perform(os, swi::FILE, &[file::DELETE, at])
        })?;
        Ok(true)
    }

    /// `object` counted, in the measure or in what is done.
    fn count(&mut self, object: &Object, measure: bool) {
        let bytes = measure || self.op == Operation::Count;
        let counts = if measure {
            &mut self.total
        } else {
            &mut self.done
        };
        if object.kind == DIRECTORY {
            counts.dirs += 1;
        } else {
            counts.files += 1;
            if bytes {
                counts.bytes += u64::from(object.length);
            }
        }
    }

    /// The walk gone into `dir`.
    fn enter(&mut self, os: &mut Os<'_>, dir: Object) -> Result<(), Fail> {
        if self.stack.len() >= DEPTH_MOST || self.stack.try_reserve(1).is_err() {
            return Err(os.no_memory());
        }
        self.stack.push(Level {
            dir,
            entries: VecDeque::new(),
            next: Some(0),
            kept: false,
        });
        Ok(())
    }

    /// More of the innermost directory's entries read.
    fn read(&mut self, os: &mut Os<'_>) -> Result<(), Fail> {
        let Some(level) = self.stack.last() else {
            return Ok(());
        };
        let (Some(dir), offset) = (level.dir.try_clone(), level.next.unwrap_or(0)) else {
            return Err(os.no_memory());
        };
        let (buffer, room) = super::buffer();
        let (count, next) = on_name(os, &dir.path, |os, at| {
            let mut regs = Regs::default();
            regs.r[..7].copy_from_slice(&[
                gbpb::READ_ENTRIES,
                at,
                buffer,
                u32::MAX,
                offset,
                room,
                0,
            ]);
            os.perform(X | swi::GBPB, &mut regs)?;
            Ok((regs.r[3], regs.r[4]))
        })?;
        // A listing that can never move on holds an entry too long for the
        // buffer.
        if count == 0 && next == offset {
            return Err(os.buffer_overflow());
        }
        let end = buffer.saturating_add(room);
        let mut entries = VecDeque::new();
        let mut record = buffer;
        for _ in 0..count {
            // Every record lies within what was asked for.
            let name_at = record.saturating_add(Layout::Info.name_at());
            let most = (end.saturating_sub(name_at) as usize).min(NAME_MOST);
            if most == 0 {
                return Err(os.own_error(super::own, super::MISREAD, &[]));
            }
            let info = os.read_listed(record)?;
            let (leaf, ended) = os.read_until(name_at, most, |b| b == 0)?;
            if !ended {
                return Err(os.own_error(super::own, super::MISREAD, &[]));
            }
            record = record.saturating_add(Layout::Info.size(&leaf));
            let path = joined(&[&dir.path, b".", &leaf]);
            let dest = dir.dest.as_deref().map(|dest| joined(&[dest, b".", &leaf]));
            let (Some(path), false) = (path, matches!(dest, Some(None))) else {
                return Err(os.no_memory());
            };
            if entries.try_reserve(1).is_err() {
                return Err(os.no_memory());
            }
            entries.push_back(Object {
                path,
                dest: dest.flatten(),
                load: info.load,
                exec: info.exec,
                length: info.length,
                attributes: info.attributes,
                kind: info.kind,
            });
        }
        if let Some(level) = self.stack.last_mut() {
            level.entries = entries;
            level.next = (next != u32::MAX).then_some(next);
        }
        Ok(())
    }

    /// The innermost directory left, its contents done: a copy given its
    /// stamp and access, and a delete or a move's source taken where nothing
    /// in it was left.
    fn leave(&mut self, os: &mut Os<'_>) -> Result<(), Fail> {
        let Some(level) = self.stack.last() else {
            return Ok(());
        };
        let (Some(dir), kept) = (level.dir.try_clone(), level.kept) else {
            return Err(os.no_memory());
        };
        if !self.measuring {
            if self.op.copies() {
                write_info(os, dir.dest.as_deref().unwrap_or_default(), &dir)?;
            }
            let taken = matches!(self.op, Operation::Delete | Operation::CopyMove) && !kept;
            if taken && !self.delete(os, &dir)? {
                self.stack.pop();
                self.keep();
                return Ok(());
            }
            self.count(&dir, false);
        }
        self.stack.pop();
        if kept {
            self.keep();
        }
        Ok(())
    }

    /// `object`'s copy begun: its destination opened, a newer one kept where
    /// only newer files are copied over, a locked one unlocked by force.
    fn begin_copy(&mut self, os: &mut Os<'_>, object: Object) -> Result<(), Fail> {
        let dest = object.dest.as_deref().unwrap_or_default();
        let there = info(os, dest)?;
        if there.kind == FILE || there.kind == IMAGE {
            if self.options & option::NEWER != 0 && !newer(&object, &there) {
                self.keep();
                return Ok(());
            }
            if there.attributes & LOCKED != 0 && self.options & option::FORCE != 0 {
                write_attributes(os, dest, there.attributes & !LOCKED)?;
            }
        }
        let from = open(os, &object.path, find::INPUT | find::MUST_OPEN)?;
        let to = match open(os, dest, find::OUTPUT | find::NO_PATH) {
            Ok(to) => to,
            Err(fail) => {
                close(os, from)?;
                return Err(fail);
            }
        };
        self.copying = Some(Copying {
            from,
            to,
            open: true,
            left: object.length,
            object,
        });
        Ok(())
    }

    /// The next chunk of the part-copied file, and once it is all there its
    /// stamp and access, and a move's source deleted.
    fn copy_chunk(&mut self, os: &mut Os<'_>) -> Result<(), Fail> {
        let Some(copying) = &self.copying else {
            return Ok(());
        };
        if !copying.open {
            return self.finish_copy(os);
        }
        let (buffer, room) = super::buffer();
        let (from, to, wanted) = (copying.from, copying.to, copying.left.min(room));
        let mut read = Regs::default();
        read.r[..4].copy_from_slice(&[gbpb::READ, from, buffer, wanted]);
        os.perform(X | swi::GBPB, &mut read)?;
        let got = wanted
            .checked_sub(read.r[3])
            .ok_or_else(|| os.own_error(super::own, super::MISREAD, &[]))?;
        perform(os, swi::GBPB, &[gbpb::WRITE, to, buffer, got])?;
        self.done.bytes += u64::from(got);
        let Some(copying) = self.copying.as_mut() else {
            return Ok(());
        };
        copying.left = copying.left.saturating_sub(got);
        if copying.left != 0 && got != 0 {
            return Ok(());
        }
        self.finish_copy(os)
    }

    /// The copied file finished: both handles closed, whatever the first
    /// close meets, then its stamp and access written and a move's source
    /// deleted. It is kept until each is done, so a retry goes on from the
    /// step that failed.
    fn finish_copy(&mut self, os: &mut Os<'_>) -> Result<(), Fail> {
        let Some(mut copying) = self.copying.take() else {
            return Ok(());
        };
        match self.finished(os, &mut copying) {
            Ok(()) => {
                self.count(&copying.object, false);
                Ok(())
            }
            Err(fail) => {
                self.copying = Some(copying);
                Err(fail)
            }
        }
    }

    /// [`Self::finish_copy`]'s steps on `copying`, each done once.
    fn finished(&mut self, os: &mut Os<'_>, copying: &mut Copying) -> Result<(), Fail> {
        if copying.open {
            copying.open = false;
            let from = close(os, copying.from);
            let to = close(os, copying.to);
            from?;
            to?;
        }
        let object = &copying.object;
        write_info(os, object.dest.as_deref().unwrap_or_default(), object)?;
        if self.op == Operation::CopyMove {
            self.delete(os, object)?;
        }
        Ok(())
    }
}

/// Whether `source`'s stamp is later than `there`'s, an unstamped file
/// never newer.
fn newer(source: &Object, there: &Object) -> bool {
    match (stamp::type_of(source.load), stamp::type_of(there.load)) {
        (Some(_), Some(_)) => {
            stamp::of(source.load, source.exec) > stamp::of(there.load, there.exec)
        }
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// `work` given `name` in guest memory.
fn on_name<T>(
    os: &mut Os<'_>,
    name: &[u8],
    work: impl FnOnce(&mut Os<'_>, u32) -> Result<T, Fail>,
) -> Result<T, Fail> {
    os.with_text(name, 0, work)
}

/// SWI `number` with `low` in its first registers.
fn perform(os: &mut Os<'_>, number: u32, low: &[u32]) -> Result<(), Fail> {
    let mut regs = Regs::default();
    regs.r[..low.len()].copy_from_slice(low);
    os.perform(X | number, &mut regs)
}

/// What FileSwitch says of `name`, nothing there a kind of its own.
fn info(os: &mut Os<'_>, name: &[u8]) -> Result<Object, Fail> {
    let path = copied(name).ok_or_else(|| os.no_memory())?;
    on_name(os, name, |os, at| {
        let mut regs = Regs::default();
        regs.r[..2].copy_from_slice(&[file::READ_INFO_NO_PATH, at]);
        os.perform(X | swi::FILE, &mut regs)?;
        Ok(Object {
            path,
            dest: None,
            kind: regs.r[0],
            load: regs.r[2],
            exec: regs.r[3],
            length: regs.r[4],
            attributes: regs.r[5],
        })
    })
}

fn write_attributes(os: &mut Os<'_>, name: &[u8], attributes: u32) -> Result<(), Fail> {
    on_name(os, name, |os, at| {
        perform(
            os,
            swi::FILE,
            &[file::WRITE_ATTRIBUTES, at, 0, 0, 0, attributes],
        )
    })
}

/// `object`'s stamp and access given to `dest`.
fn write_info(os: &mut Os<'_>, dest: &[u8], object: &Object) -> Result<(), Fail> {
    on_name(os, dest, |os, at| {
        perform(
            os,
            swi::FILE,
            &[
                file::WRITE_INFO,
                at,
                object.load,
                object.exec,
                0,
                object.attributes,
            ],
        )
    })
}

/// `name` opened as `how` asks: its handle.
fn open(os: &mut Os<'_>, name: &[u8], how: u32) -> Result<u32, Fail> {
    on_name(os, name, |os, at| {
        let mut regs = Regs::default();
        regs.r[..2].copy_from_slice(&[how, at]);
        os.perform(X | swi::FIND, &mut regs)?;
        Ok(regs.r[0])
    })
}

fn close(os: &mut Os<'_>, handle: u32) -> Result<(), Fail> {
    perform(os, swi::FIND, &[find::CLOSE, handle])
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::{Job, Operation};

    #[test]
    fn a_rename_counts_its_objects_first_so_its_window_says_how_many_are_left() {
        let job = Job::new(
            Operation::Move,
            0,
            b"HostFS:$.Dst\0",
            b"HostFS:$.Src".to_vec(),
            vec![b"A".to_vec(), b"B".to_vec()],
        )
        .expect("a job");
        assert!(job.measuring());
    }
}
