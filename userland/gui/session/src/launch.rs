//! Bookkeeping for the desktop's launched children and operator-facing
//! diagnosis for a launch that failed to load.
//!
//! Asynchronous process launch (`plans/FIX-DESKTOP.md`) admits a child and
//! returns its PID to the desktop immediately; the load — the VFS read of the
//! bundle, the signature/hash verification, and the address-space build —
//! then runs on the *child's own* task, so the compositor loop never freezes
//! behind it. A refusal therefore no longer comes back as the `spawn` return
//! value; it surfaces as the child's **exit status**, a reserved `LOAD_*`
//! code that `lib/abi` places in a high, loader-only band a normal program's
//! own `exit(code)` never lands in.
//!
//! [`LaunchTable`] remembers every launched child still running: its PID, the
//! display name the desktop reports it by, and the `Run` path it was spawned
//! from. The name feeds the fail-loud load-refusal diagnosis below; the path
//! is the child's *bundle identity*, which the file manager's idempotent open
//! resolves against — a press on its strip slot raises the running file
//! manager's window instead of spawning a second copy. Identity by recorded
//! spawn path is attested by construction: the desktop spawned the child
//! itself, so no window title or other app-controlled data is ever trusted
//! for it.
//!
//! The desktop reaps every exited child on its `CHILD_TOKEN` wait-set member.
//! [`launch_failure_report`] turns a reaped status into the terse line the
//! session prints on `stderr`, so a refused launch is a loud, non-fatal
//! diagnosis (the charter's fail-loud rule) instead of a window that silently
//! never appears. The reason wording is `lib/abi`'s shared mapping, so the
//! desktop and any other launcher describe the same cause identically.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::window_ipc::DocumentName;
use tairix_abi::{load_failure_reason, Errno, ProcId, SpawnAttach, SpawnSession, WaitStatus};
use tairix_window::OpenEntry;

/// How the desktop asks a live instance to open, once a launch has resolved
/// to reuse it rather than start a second process.
///
/// A launch that names something reaches the instance one way only — the
/// target itself — because the other two routes would deliver a window
/// without the thing the user asked to see in it. The icon-bar default and
/// the raise are what a *bare* launch resolves to: the first is what the
/// application itself says a bare launch means, and the second is all a
/// desktop can do for an application that says nothing.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Handover {
    /// Queue the launch's named target for the instance and wake it.
    OpenTarget,
    /// Ask the instance for its icon-bar default action — a new window.
    Default,
    /// Raise the instance's most recent window: it declared no icon-bar
    /// presence, so it has no default action to be asked for.
    Raise,
}

/// What a launch names for the application to open, if anything.
///
/// Three forms, because what is named differs. A **path** is a name the
/// application resolves under its own authority. A **document** is a file
/// already opened by whoever asked for the launch, handed on as a one-shot
/// delegation — the only form an application that requests no filesystem
/// capability can act on. A **pane** is neither: it names a place inside
/// the application, resolved against its own closed set of places, and
/// confers nothing at all — which is what lets the desktop send an
/// application holding no filesystem capability to a particular part of
/// itself.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LaunchTarget<'a> {
    /// A path the application opens itself.
    Path(&'a str),
    /// A disk image or archive the user opened, which the file manager
    /// attaches and shows.
    Image(&'a str),
    /// A document already opened for it: what to call it, and the authority
    /// to read it.
    Document {
        /// Its own file name, for a title. Empty when unknown.
        name: &'a DocumentName,
        /// Where the authority to reach it comes from.
        authority: DocumentAuthority,
        /// Whether its descriptor is open read-write, so it is handed on with
        /// the reach its opener held rather than read-only.
        writable: bool,
    },
    /// A place inside the application. One it does not recognise leaves it
    /// showing what it already showed.
    Pane(&'a str),
}

/// Where a launched document's authority comes from.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DocumentAuthority {
    /// A grant the asking process minted to the session, which the relay
    /// redeems and hands on.
    Delegated {
        /// The grant's handle.
        grant: u64,
        /// The asking process, attested: the relay redeems only a grant it
        /// minted, so no caller can name another process's delegation to the
        /// session and have it handed on.
        from: ProcId,
    },
    /// A descriptor the session opened itself, for a document the user
    /// opened from the desktop. It stays the session's to close.
    Held {
        /// The session's descriptor.
        fd: u32,
    },
}

/// What a launch of a bundle resolved to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Launch {
    /// Start a fresh process from the bundle's `Run` binary.
    Spawn,
    /// The live instance `app` took the request through `by`.
    Reused {
        /// The instance that took it, by its kernel-attested identity — the
        /// one every route actually addresses. A task id is redrawn once its
        /// task is gone, so it could name a later holder by the time a route
        /// is taken.
        app: ProcId,
        /// How it was reached.
        by: Handover,
    },
}

/// The effects a launch needs, so the rule below is one host-testable
/// decision and the syscalls stay in the `Run` binary.
///
/// Each method answers whether the *engine* accepted the hand-over, which is
/// load-bearing rather than advisory: the desktop re-routes a launch only
/// when something actually took it, and falls back to spawning when nothing
/// did. Every one of them is a message to a live process; none waits on it.
pub trait LaunchHost {
    /// Queue `target` for the live instance `app` to open and wake it.
    ///
    /// For a [`LaunchTarget::Document`] this is also where the relay
    /// happens: the grant the asking process minted to the session is
    /// redeemed and handed on to `app`, so a `false` answer must leave
    /// nothing delegated.
    fn queue_open_target(&mut self, app: ProcId, target: LaunchTarget<'_>) -> bool;

    /// Ask the live instance `app` for its icon-bar default action.
    /// `false` when it declared no icon-bar presence to ask.
    fn ask_default(&mut self, app: ProcId) -> bool;

    /// Raise the live instance `app`'s most recent window. `false` when it
    /// owns none.
    fn raise_recent_window(&mut self, app: ProcId) -> bool;
}

/// The session's one-shot document relay: how a launched document's
/// authority reaches the instance that will show it.
///
/// A seam over a few syscalls, made in the order [`relay`](Self::relay)
/// makes them. Nothing here opens a path: a delegated grant
/// is one the *asking* process minted from a descriptor it opened itself, so
/// the session lends none of its own, larger filesystem reach to another
/// application's request.
pub trait DocumentRelay {
    /// Redeem `grant`, minted to this process by `from`, as a descriptor this
    /// process holds until it [closes](Self::close) it.
    ///
    /// # Errors
    ///
    /// Whatever the kernel refused — among it a grant `from` did not mint.
    fn redeem(&mut self, grant: u64, from: ProcId) -> Result<u32, Errno>;

    /// Mint `app` a fresh one-shot delegation of the regular file `fd` holds
    /// — read-only, or when `writable` with the reach its opener held —
    /// answering the handle `app` redeems. The kernel refuses to delegate
    /// anything but a regular file, judging it from the descriptor alone.
    ///
    /// # Errors
    ///
    /// Whatever the kernel refused: [`Errno::OutOfRange`] for anything but a
    /// regular file, and a writable file asked for read-only among it;
    /// nothing is delegated on a refusal.
    fn mint(&mut self, fd: u32, writable: bool, app: ProcId) -> Result<u64, Errno>;

    /// Close `fd`, a document [redeemed](Self::redeem) here.
    fn close(&mut self, fd: u32);

    /// Mint `app` a fresh one-shot delegation of the document `authority`
    /// reaches — read-only, or when `writable` with the reach its opener held
    /// — answering the handle `app` redeems.
    ///
    /// A delegated grant is redeemed and its descriptor closed either way,
    /// and relayed only as a regular file, which the [mint](Self::mint)
    /// insists on: a grant may carry a pipe end, which the application handed
    /// it could write through, or be fed through and never closed. A held
    /// descriptor stays open for its holder.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for a delegated grant holding anything but a
    /// regular file, otherwise whatever the kernel refused — among it a grant
    /// `from` did not mint. Nothing is delegated on a refusal, so a caller
    /// reads it as "the instance did not get it".
    fn relay(
        &mut self,
        authority: DocumentAuthority,
        writable: bool,
        app: ProcId,
    ) -> Result<u64, Errno> {
        match authority {
            DocumentAuthority::Held { fd } => self.mint(fd, writable, app),
            DocumentAuthority::Delegated { grant, from } => {
                let fd = self.redeem(grant, from)?;
                let minted = self.mint(fd, writable, app);
                self.close(fd);
                minted
            }
        }
    }

    /// Redeem `grant`, minted to this process by `from`, and close it
    /// unread: a hand-over nothing took leaves no delegation pending in this
    /// process's table for its asker's life. A grant already consumed, or
    /// one `from` did not mint, is left alone.
    fn decline(&mut self, grant: u64, from: ProcId);

    /// The absolute path the `fd_grant_location` handle `location`, minted to
    /// this process by `from`, tells — consumed whatever it answers, a file
    /// delegation named in its place included.
    ///
    /// # Errors
    ///
    /// Whatever the kernel refused: a handle `from` did not mint, or a file
    /// the document's descriptor reaches as another user.
    fn locate(&mut self, location: u64, from: ProcId) -> Result<String, Errno>;

    /// The absolute path this process's own descriptor `fd` reaches, told by
    /// a location it mints itself.
    ///
    /// # Errors
    ///
    /// As [`locate`](Self::locate), and whatever refused the mint.
    fn path_of(&mut self, fd: u32) -> Result<String, Errno>;
}

/// `target` as the entry the engine queues for the live instance `app`,
/// relaying a document's authority to it.
///
/// # Errors
///
/// The relay's refusal, having delegated nothing.
pub fn open_entry(
    target: LaunchTarget<'_>,
    relay: &mut dyn DocumentRelay,
    app: ProcId,
) -> Result<OpenEntry, Errno> {
    Ok(match target {
        LaunchTarget::Path(path) => OpenEntry::Path(String::from(path)),
        LaunchTarget::Image(path) => OpenEntry::Image(String::from(path)),
        LaunchTarget::Document {
            name,
            authority,
            writable,
        } => OpenEntry::Document {
            name: *name,
            grant: relay.relay(authority, writable, app)?,
            writable,
        },
        LaunchTarget::Pane(pane) => OpenEntry::Pane(String::from(pane)),
    })
}

/// Resolve a launch of the bundle whose entry binary is `run_path`.
///
/// `running` is the live instance's attested identity — the desktop's own
/// funnel resolves it from the [`LaunchTable`], a hand-over from the
/// resident icon-bar slot — and `one_instance` what the bundle's signed
/// manifest attests. `target` is the document or folder the launch named, if
/// any.
///
/// Singleton is the default, so this is what a user means by clicking a
/// program they already have open: the running instance is asked to open,
/// rather than a second process starting. A bundle that declares itself
/// multi-instance, or has no live instance, spawns.
///
/// **A launch that names a target is all-or-nothing.** Either the instance
/// took the target or the launch spawns — a fresh process is given the same
/// target, so it still shows what the user asked for, whereas asking the
/// instance for a bare window instead would raise an empty one and lose the
/// target entirely. The icon-bar default and the raise therefore apply only
/// to a launch that names nothing.
///
/// **Fails closed to spawning.** An instance that cannot be reached at all —
/// no window, no icon-bar presence, a mailbox that has gone — is spawned
/// instead, so a launch never silently does nothing.
pub fn resolve_launch<H: LaunchHost>(
    host: &mut H,
    running: Option<ProcId>,
    one_instance: bool,
    target: Option<LaunchTarget<'_>>,
) -> Launch {
    let Some(app) = running.filter(|_| one_instance) else {
        return Launch::Spawn;
    };
    let reused = |by| Launch::Reused { app, by };
    if let Some(target) = target {
        return if host.queue_open_target(app, target) {
            reused(Handover::OpenTarget)
        } else {
            Launch::Spawn
        };
    }
    if host.ask_default(app) {
        return reused(Handover::Default);
    }
    if host.raise_recent_window(app) {
        return reused(Handover::Raise);
    }
    Launch::Spawn
}

/// The desktop's file manager as a launch finds it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FileManagerFound {
    /// None runs.
    Gone,
    /// One runs and has not yet reached the window channel, so nothing can
    /// be handed to it.
    Starting,
    /// One runs, by its attested identity.
    Live(ProcId),
}

/// What handing the desktop's file manager a target comes to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FileManagerHand {
    /// None runs: start it to show the target.
    Start,
    /// It took the target.
    Handed,
    /// One is starting: hold the target until it can take it.
    Wait,
    /// One runs but did not take it: a second is never started beside it.
    Refused,
}

/// A target opened while the desktop's file manager was starting, held to be
/// handed to it once it can take one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HeldTarget {
    /// A folder to show.
    Folder(String),
    /// A disk image to mount and show.
    Image(String),
}

impl HeldTarget {
    /// `target` held, or `None` for a target the file manager is never handed.
    #[must_use]
    pub fn of(target: LaunchTarget<'_>) -> Option<Self> {
        match target {
            LaunchTarget::Path(path) => Some(Self::Folder(String::from(path))),
            LaunchTarget::Image(path) => Some(Self::Image(String::from(path))),
            LaunchTarget::Document { .. } | LaunchTarget::Pane(_) => None,
        }
    }

    /// The target to hand over.
    #[must_use]
    pub fn target(&self) -> LaunchTarget<'_> {
        match self {
            Self::Folder(path) => LaunchTarget::Path(path),
            Self::Image(path) => LaunchTarget::Image(path),
        }
    }
}

/// The most targets held for a starting file manager: what a user can open in
/// the moment it takes to start, past which one is refused rather than held.
pub const MAX_HELD_FOR_FILE_MANAGER: usize = 4;

/// Hand the desktop's file manager, as `found`, `target` through `host`.
///
/// Unlike [`resolve_launch`] this never answers a spawn beside a running
/// instance: the file manager is the desktop's own and never quits, so a
/// second would be a second one for good.
pub fn hand_file_manager<H: LaunchHost>(
    host: &mut H,
    found: FileManagerFound,
    target: LaunchTarget<'_>,
) -> FileManagerHand {
    match found {
        FileManagerFound::Gone => FileManagerHand::Start,
        FileManagerFound::Starting => FileManagerHand::Wait,
        FileManagerFound::Live(app) => match resolve_launch(host, Some(app), true, Some(target)) {
            Launch::Reused { .. } => FileManagerHand::Handed,
            Launch::Spawn => FileManagerHand::Refused,
        },
    }
}

/// The label used for a reaped child the launcher did not record (it should
/// not happen — every desktop child is recorded at launch — but a diagnosis
/// must never be dropped for want of a name).
const UNKNOWN_LABEL: &str = "an application";

/// One launched child still running: how the desktop names it and the `Run`
/// path it was spawned from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaunchedApp {
    /// The display name launch diagnostics report the child by.
    pub label: String,
    /// The bundle entry-point path the child was spawned from — its
    /// attested bundle identity.
    pub run_path: String,
    /// When its launch was admitted, on the monotonic clock.
    pub started_ns: u64,
}

/// Every child the desktop has launched and not yet reaped, keyed by PID, and
/// the launches the user asked for since they were last counted.
///
/// An entry is recorded when a launch is admitted and removed when the child
/// is reaped, so the table never grows beyond the children currently alive.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LaunchTable {
    children: BTreeMap<u64, LaunchedApp>,
    /// The entry binaries the user started or brought back since
    /// [`take_used`](Self::take_used) last answered.
    used: Vec<String>,
    /// Whether a child was recorded or forgotten since
    /// [`take_moved`](Self::take_moved) last answered.
    moved: bool,
    /// Targets opened while the file manager was starting, oldest first. At
    /// most [`MAX_HELD_FOR_FILE_MANAGER`].
    held: Vec<HeldTarget>,
}

/// The most launches held between two drains of the table's uses: a
/// containment bound, far past what one turn of the loop launches.
pub const MAX_USED: usize = 32;

impl LaunchTable {
    /// An empty table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Note that the user started, or brought back, the program whose entry
    /// binary is `run_path` — what the launcher's record counts. A note past
    /// [`MAX_USED`] undrained ones is dropped: it is a count, not a launch.
    pub fn note_used(&mut self, run_path: &str) {
        if self.used.len() < MAX_USED {
            self.used.push(String::from(run_path));
        }
    }

    /// The entry binaries noted as used since this was last asked, oldest
    /// first.
    pub fn take_used(&mut self) -> Vec<String> {
        core::mem::take(&mut self.used)
    }

    /// Whether a child was recorded or forgotten since this was last asked —
    /// the cue to tell the launcher again what runs.
    pub fn take_moved(&mut self) -> bool {
        core::mem::take(&mut self.moved)
    }

    /// Record the admitted child `pid`, launched from `run_path` and
    /// reported as `label`.
    pub fn record(&mut self, pid: u64, label: &str, run_path: &str, started_ns: u64) {
        self.children.insert(
            pid,
            LaunchedApp {
                label: String::from(label),
                run_path: String::from(run_path),
                started_ns,
            },
        );
        self.moved = true;
    }

    /// Hold `target` for the file manager that is starting, answering `false`
    /// where [`MAX_HELD_FOR_FILE_MANAGER`] are held already.
    pub fn hold_for_file_manager(&mut self, target: HeldTarget) -> bool {
        if self.held.len() >= MAX_HELD_FOR_FILE_MANAGER {
            return false;
        }
        self.held.push(target);
        true
    }

    /// Whether a target is held for the file manager.
    #[must_use]
    pub fn holds_for_file_manager(&self) -> bool {
        !self.held.is_empty()
    }

    /// The targets held for the file manager, oldest first, now it can take
    /// them.
    pub fn take_held_for_file_manager(&mut self) -> Vec<HeldTarget> {
        core::mem::take(&mut self.held)
    }

    /// Forget (and return) the record for a reaped `pid`.
    pub fn remove(&mut self, pid: u64) -> Option<LaunchedApp> {
        let removed = self.children.remove(&pid);
        self.moved |= removed.is_some();
        removed
    }

    /// The lowest-numbered running child spawned from `run_path`, if any —
    /// how the file manager's strip slot finds its already-running instance.
    #[must_use]
    pub fn running_from(&self, run_path: &str) -> Option<u64> {
        self.children
            .iter()
            .find(|(_, app)| app.run_path == run_path)
            .map(|(&pid, _)| pid)
    }

    /// The recorded launch of running child `pid`, if this table launched
    /// it — how the Switchboard panel's restart action resolves an owner's
    /// kernel task id back to the bundle it was launched from.
    #[must_use]
    pub fn get(&self, pid: u64) -> Option<&LaunchedApp> {
        self.children.get(&pid)
    }

    /// The number of children still recorded.
    #[must_use]
    pub fn len(&self) -> usize {
        self.children.len()
    }

    /// `true` when no launched child is recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.children.is_empty()
    }

    /// The bundle directory of every live child launched from one, in pid
    /// order.
    ///
    /// A child spawned from a bare program rather than a bundle contributes
    /// nothing: its `run_path` has no `Run` leaf to strip, so there is no
    /// bundle whose manifest could name an icon.
    pub fn bundles(&self) -> impl Iterator<Item = &str> {
        self.children
            .values()
            .filter_map(|app| tairix_appstore::bundle_of_entry(&app.run_path))
    }
}

/// The `stderr` line for a reaped child `label` that exited with a reserved
/// loader-failure status, or `None` when the exit is not a load refusal.
///
/// A clean exit (`Exited(0)`), any ordinary non-zero exit outside the
/// reserved `LOAD_*` band, and a stop all return `None` — they are the
/// launched app's own business, not a launch failure the desktop reports.
/// The returned line is newline-terminated and ready to hand to `stderr`.
#[must_use]
pub fn launch_failure_report(label: &str, status: WaitStatus) -> Option<String> {
    let WaitStatus::Exited(code) = status else {
        return None;
    };
    let reason = load_failure_reason(code)?;
    Some(alloc::format!(
        "desktop: {label} failed to launch: {reason}\n"
    ))
}

/// The kernel task id a spawn returned, or `None` when the result is not
/// one.
///
/// Task ids start at 1, so a non-positive result is the kernel's refusal
/// rather than a child: recording `0` as a pid would leave the launch
/// table holding an entry no process can ever answer for or reap.
#[must_use]
pub fn admitted_pid(ret: i64) -> Option<u64> {
    u64::try_from(ret).ok().filter(|pid| *pid != 0)
}

/// The argument vector a desktop launch is spawned with: the program's own
/// path first, then `args`.
///
/// A program reads its arguments from index 1, because index 0 is the
/// program name its spawner chose (`tairix_rt::args`). An argument passed
/// first is read as that name and never seen at all, so a launch that omits
/// the program silently loses its leading operand — the file manager's
/// component-role switch, the folder a desktop icon opens, the document an
/// icon's launch names.
#[must_use]
pub fn launch_argv<'a>(program: &'a [u8], args: &[&'a [u8]]) -> Vec<&'a [u8]> {
    core::iter::once(program)
        .chain(args.iter().copied())
        .collect()
}

/// How the desktop starts every application: under its own identity and
/// console, in the session anchored at the desktop
/// (`docs/src/architecture/sessions.md`).
///
/// An application's windows exist only on the desktop that serves them, so
/// it must end when the desktop does — however the desktop ends, and even
/// when a shell started the desktop rather than the login service.
pub const APP_ATTACH: SpawnAttach = SpawnAttach {
    session: SpawnSession::Anchored,
    ..SpawnAttach::INHERIT
};

/// Drain every currently-exited child, reporting each load refusal and
/// handing every reaped PID back to the caller for its own teardown.
///
/// This is the whole of the desktop's `CHILD_TOKEN` handling, factored out of
/// the freestanding `Run` loop so it is exercised on the host by real tests
/// rather than only in a booted image. The three seams are injected so the
/// pure control flow — drain until empty, drop the table entry, report a
/// reserved-status refusal, forward the PID — is identical in production and
/// under test:
///
/// * `reap` performs one non-blocking reap, returning `Some((pid, status))`
///   for a reaped zombie or `None` when none remains. In production it wraps
///   the kernel `wait`; in tests it replays a scripted sequence.
/// * `report` receives each `stderr` diagnosis line (already newline-
///   terminated). In production it writes `stderr`; in tests it records the
///   lines.
/// * `teardown` receives every reaped PID so the caller can tear that child's
///   windows down. It runs for *every* reaped child, load-failure or not — a
///   child that launched successfully and later exited is torn down here too.
///
/// Only an exit reaps. A `Stopped` child is still alive and still holds
/// its windows, so dropping its record or tearing its windows down would
/// destroy a running program's screen and orphan it from the table.
///
/// Reaping drains fully: a non-blocking reap that returns `None` ends the
/// drain, so a burst of exits is handled in one wake and nothing is left for
/// a later poll — never a busy-wait.
pub fn reap_launched<R, P, T>(
    launched: &mut LaunchTable,
    mut reap: R,
    mut report: P,
    mut teardown: T,
) where
    R: FnMut() -> Option<(u64, WaitStatus)>,
    P: FnMut(&str),
    T: FnMut(u64, Option<&LaunchedApp>),
{
    while let Some((pid, status)) = reap() {
        let WaitStatus::Exited(_) = status else {
            continue;
        };
        let app = launched.remove(pid);
        let label = app.as_ref().map_or(UNKNOWN_LABEL, |app| app.label.as_str());
        if let Some(line) = launch_failure_report(label, status) {
            report(&line);
        }
        teardown(pid, app.as_ref());
    }
}

/// How long the desktop's file manager must have run for its end to count
/// as a steady run's rather than a failed start's.
pub const FILE_MANAGER_STEADY_NS: u64 = 30_000_000_000;

/// How many failed starts in a row the desktop answers with another before
/// it waits for the user to open a folder.
pub const FILE_MANAGER_RETRIES: u8 = 3;

/// The desktop's keeping of its file manager, which never quits: one that
/// ends is started again, unless it keeps ending as it starts, which another
/// start would only repeat.
#[derive(Debug, Default)]
pub struct FileManagerKeeper {
    /// How many of its runs in a row ended within
    /// [`FILE_MANAGER_STEADY_NS`] of starting.
    failed_starts: u8,
}

impl FileManagerKeeper {
    /// A run started at `started_ns`, by whichever path started it, ended at
    /// `now_ns`: whether to start it again.
    pub fn ended(&mut self, started_ns: u64, now_ns: u64) -> bool {
        let steady = now_ns.saturating_sub(started_ns) >= FILE_MANAGER_STEADY_NS;
        self.failed_starts = if steady {
            0
        } else {
            self.failed_starts.saturating_add(1)
        };
        self.failed_starts <= FILE_MANAGER_RETRIES
    }
}

#[cfg(test)]
mod tests {
    use super::{
        admitted_pid, hand_file_manager, launch_argv, launch_failure_report, reap_launched,
        resolve_launch, DocumentAuthority, DocumentRelay, FileManagerFound, FileManagerHand,
        FileManagerKeeper, Handover, HeldTarget, Launch, LaunchHost, LaunchTable, LaunchTarget,
        FILE_MANAGER_RETRIES, FILE_MANAGER_STEADY_NS, MAX_HELD_FOR_FILE_MANAGER, UNKNOWN_LABEL,
    };
    use alloc::string::String;
    use alloc::vec::Vec;
    use tairix_abi::window_ipc::DocumentName;
    use tairix_abi::{
        Errno, ProcId, Signal, WaitStatus, LOAD_MALFORMED, LOAD_NOT_FOUND, LOAD_OOM,
        LOAD_UNVERIFIED,
    };
    use tairix_window::OpenEntry;

    /// The live instance the launch tests reach.
    const APP: ProcId = ProcId::from_raw([0x2A; tairix_abi::PROC_ID_LEN]);

    /// A host recording every hand-over attempt, each of which may be
    /// configured to refuse — which is what an unreachable instance is.
    #[derive(Default)]
    struct FakeHost {
        queued: Vec<(ProcId, String)>,
        defaults: Vec<ProcId>,
        raises: Vec<ProcId>,
        takes_target: bool,
        takes_default: bool,
        has_window: bool,
    }

    impl FakeHost {
        /// A host whose instance takes everything asked of it.
        fn reachable() -> Self {
            Self {
                takes_target: true,
                takes_default: true,
                has_window: true,
                ..Self::default()
            }
        }
    }

    impl LaunchHost for FakeHost {
        fn queue_open_target(&mut self, app: ProcId, target: LaunchTarget<'_>) -> bool {
            let named = match target {
                LaunchTarget::Path(path) => String::from(path),
                LaunchTarget::Image(path) => alloc::format!("image:{path}"),
                LaunchTarget::Document { name, .. } => alloc::format!("document:{}", name.as_str()),
                LaunchTarget::Pane(pane) => alloc::format!("pane:{pane}"),
            };
            self.queued.push((app, named));
            self.takes_target
        }

        fn ask_default(&mut self, app: ProcId) -> bool {
            self.defaults.push(app);
            self.takes_default
        }

        fn raise_recent_window(&mut self, app: ProcId) -> bool {
            self.raises.push(app);
            self.has_window
        }
    }

    #[test]
    fn a_singleton_relaunch_reaches_the_running_instance_rather_than_spawning() {
        let mut host = FakeHost::reachable();
        assert_eq!(
            resolve_launch(&mut host, Some(APP), true, None),
            Launch::Reused {
                app: APP,
                by: Handover::Default
            },
            "an argument-less relaunch asks the instance for a new window"
        );
        assert_eq!(host.defaults, [APP]);
        assert!(host.queued.is_empty(), "no document was named");
        assert!(
            host.raises.is_empty(),
            "the default answered, so nothing else"
        );
    }

    #[test]
    fn a_document_relaunch_queues_the_target_rather_than_asking_for_a_window() {
        let mut host = FakeHost::reachable();
        assert_eq!(
            resolve_launch(&mut host, Some(APP), true, Some(path("Users:/ada/report"))),
            Launch::Reused {
                app: APP,
                by: Handover::OpenTarget
            }
        );
        assert_eq!(host.queued, [(APP, String::from("Users:/ada/report"))]);
        assert!(
            host.defaults.is_empty(),
            "the target is the specific thing asked for; a new window is not"
        );
    }

    #[test]
    fn a_document_relaunch_hands_the_delegation_to_the_running_instance() {
        let mut host = FakeHost::reachable();
        assert_eq!(
            resolve_launch(
                &mut host,
                Some(APP),
                true,
                Some(LaunchTarget::Document {
                    name: &DocumentName::new("holiday.png").expect("a name"),
                    authority: DocumentAuthority::Delegated {
                        grant: 9,
                        from: APP
                    },
                    writable: false,
                })
            ),
            Launch::Reused {
                app: APP,
                by: Handover::OpenTarget
            }
        );
        assert_eq!(host.queued, [(APP, String::from("document:holiday.png"))]);
    }

    /// A relay that records what it was asked for and mints handle 70 + n,
    /// or refuses every ask.
    #[derive(Default)]
    struct TallyRelay {
        asked: Vec<(DocumentAuthority, bool, ProcId)>,
        refuses: bool,
    }

    impl DocumentRelay for TallyRelay {
        fn redeem(&mut self, _: u64, _: ProcId) -> Result<u32, Errno> {
            Err(Errno::NotSupported)
        }

        fn mint(&mut self, _: u32, _: bool, _: ProcId) -> Result<u64, Errno> {
            Err(Errno::NotSupported)
        }

        fn close(&mut self, _: u32) {}

        fn relay(
            &mut self,
            authority: DocumentAuthority,
            writable: bool,
            app: ProcId,
        ) -> Result<u64, Errno> {
            self.asked.push((authority, writable, app));
            if self.refuses {
                return Err(Errno::PermissionDenied);
            }
            Ok(70 + self.asked.len() as u64)
        }

        fn decline(&mut self, _: u64, _: ProcId) {}

        fn locate(&mut self, _: u64, _: ProcId) -> Result<String, Errno> {
            Err(Errno::NotSupported)
        }

        fn path_of(&mut self, _: u32) -> Result<String, Errno> {
            Err(Errno::NotSupported)
        }
    }

    /// A relay whose redeemed grants hold a regular file or not, its mint
    /// refusing anything else as the kernel's does, recording what it mints
    /// from and closes.
    struct KindRelay {
        regular: bool,
        minted: Vec<u32>,
        closed: Vec<u32>,
    }

    impl DocumentRelay for KindRelay {
        fn redeem(&mut self, _: u64, _: ProcId) -> Result<u32, Errno> {
            Ok(9)
        }

        fn mint(&mut self, fd: u32, _: bool, _: ProcId) -> Result<u64, Errno> {
            if fd == 9 && !self.regular {
                return Err(Errno::OutOfRange);
            }
            self.minted.push(fd);
            Ok(80)
        }

        fn close(&mut self, fd: u32) {
            self.closed.push(fd);
        }

        fn decline(&mut self, _: u64, _: ProcId) {}

        fn locate(&mut self, _: u64, _: ProcId) -> Result<String, Errno> {
            Err(Errno::NotSupported)
        }

        fn path_of(&mut self, _: u32) -> Result<String, Errno> {
            Err(Errno::NotSupported)
        }
    }

    /// A delegated document is relayed only where the mint takes it as a
    /// regular file — a grant may carry a pipe end — and is closed either
    /// way; a held one is minted from and left open.
    #[test]
    fn only_a_regular_file_is_relayed_as_a_delegated_document() {
        let delegated = DocumentAuthority::Delegated {
            grant: 5,
            from: APP,
        };
        for regular in [true, false] {
            let mut relay = KindRelay {
                regular,
                minted: Vec::new(),
                closed: Vec::new(),
            };
            let relayed = relay.relay(delegated, false, APP);
            if regular {
                assert_eq!(relayed, Ok(80));
                assert_eq!(relay.minted, [9]);
            } else {
                assert_eq!(relayed, Err(Errno::OutOfRange));
                assert!(relay.minted.is_empty(), "nothing is handed on");
            }
            assert_eq!(
                relay.closed,
                [9],
                "the redeemed descriptor is closed either way"
            );
        }
        let mut relay = KindRelay {
            regular: false,
            minted: Vec::new(),
            closed: Vec::new(),
        };
        assert_eq!(
            relay.relay(DocumentAuthority::Held { fd: 4 }, false, APP),
            Ok(80)
        );
        assert_eq!(relay.minted, [4]);
        assert!(
            relay.closed.is_empty(),
            "a held descriptor stays its holder's"
        );
    }

    #[test]
    fn a_document_entry_carries_the_relayed_handle_and_its_reach() {
        let mut relay = TallyRelay::default();
        let held = LaunchTarget::Document {
            name: &DocumentName::new("notes.txt").expect("a name"),
            authority: DocumentAuthority::Held { fd: 4 },
            writable: true,
        };
        assert_eq!(
            super::open_entry(held, &mut relay, APP),
            Ok(OpenEntry::Document {
                name: DocumentName::new("notes.txt").expect("a name"),
                grant: 71,
                writable: true,
            })
        );
        assert_eq!(
            relay.asked,
            [(DocumentAuthority::Held { fd: 4 }, true, APP)]
        );
        assert_eq!(
            super::open_entry(LaunchTarget::Pane("wallpaper"), &mut relay, APP),
            Ok(OpenEntry::Pane(String::from("wallpaper"))),
            "a pane confers nothing, so nothing is relayed"
        );
        assert_eq!(
            super::open_entry(LaunchTarget::Image("/Users/ada/wb.adf"), &mut relay, APP),
            Ok(OpenEntry::Image(String::from("/Users/ada/wb.adf"))),
            "an image is a path to attach, and relays nothing either"
        );
        assert_eq!(relay.asked.len(), 1);
    }

    #[test]
    fn a_refused_relay_queues_no_entry() {
        let mut relay = TallyRelay {
            refuses: true,
            ..TallyRelay::default()
        };
        let delegated = LaunchTarget::Document {
            name: &DocumentName::new("notes.txt").expect("a name"),
            authority: DocumentAuthority::Delegated {
                grant: 9,
                from: APP,
            },
            writable: false,
        };
        assert_eq!(
            super::open_entry(delegated, &mut relay, APP),
            Err(Errno::PermissionDenied)
        );
    }

    #[test]
    fn an_instance_with_no_icon_bar_presence_has_its_window_raised() {
        let mut host = FakeHost {
            has_window: true,
            ..FakeHost::default()
        };
        assert_eq!(
            resolve_launch(&mut host, Some(APP), true, None),
            Launch::Reused {
                app: APP,
                by: Handover::Raise
            }
        );
        assert_eq!(host.defaults, [APP], "the default is tried first");
        assert_eq!(host.raises, [APP]);
    }

    #[test]
    fn a_multi_instance_bundle_spawns_again_however_many_are_running() {
        let mut host = FakeHost::reachable();
        assert_eq!(
            resolve_launch(&mut host, Some(APP), false, None),
            Launch::Spawn
        );
        assert_eq!(
            resolve_launch(&mut host, Some(APP), false, Some(path("Users:/ada/report"))),
            Launch::Spawn
        );
        assert!(
            host.queued.is_empty() && host.defaults.is_empty() && host.raises.is_empty(),
            "a bundle that declares independent instances is never asked"
        );
    }

    #[test]
    fn a_bundle_with_no_live_instance_spawns_without_asking_anything() {
        let mut host = FakeHost::reachable();
        assert_eq!(resolve_launch(&mut host, None, true, None), Launch::Spawn);
        assert_eq!(
            resolve_launch(&mut host, None, true, Some(path("Users:/ada/report"))),
            Launch::Spawn
        );
        assert!(
            host.queued.is_empty() && host.defaults.is_empty(),
            "there is no instance to ask, so the manifest is never even needed"
        );
    }

    #[test]
    fn an_unreachable_instance_spawns_rather_than_silently_doing_nothing() {
        // No window, no icon-bar presence, and nothing takes a target:
        // every route refused, so the launch falls back to starting a
        // process, which is what still puts something on screen.
        let mut host = FakeHost::default();
        assert_eq!(
            resolve_launch(&mut host, Some(APP), true, None),
            Launch::Spawn
        );
        assert_eq!(host.defaults, [APP]);
        assert_eq!(host.raises, [APP], "each route is tried once");
    }

    #[test]
    fn a_target_the_instance_will_not_take_spawns_rather_than_losing_it() {
        // The instance is otherwise live — it would take a bare launch — but
        // a bare window is not what was asked for: raising one would show
        // the user an empty window and drop the document on the floor. A
        // fresh process is given the same target, so it still appears.
        let mut host = FakeHost {
            takes_default: true,
            has_window: true,
            ..FakeHost::default()
        };
        assert_eq!(
            resolve_launch(&mut host, Some(APP), true, Some(path("Users:/ada/report"))),
            Launch::Spawn
        );
        assert_eq!(host.queued.len(), 1, "the one route a target has");
        assert!(
            host.defaults.is_empty() && host.raises.is_empty(),
            "a named target never degrades into a bare window"
        );
    }

    /// A path target, spelled once for the tests that name one.
    fn path(at: &str) -> LaunchTarget<'_> {
        LaunchTarget::Path(at)
    }

    #[test]
    fn every_reserved_status_reports_its_reason_named_by_label() {
        for code in [LOAD_NOT_FOUND, LOAD_UNVERIFIED, LOAD_MALFORMED, LOAD_OOM] {
            let line = launch_failure_report("Files", WaitStatus::Exited(code))
                .expect("a reserved load status must be reported");
            assert!(line.starts_with("desktop: Files failed to launch: "));
            assert!(line.ends_with('\n'));
            // The reason is the shared `lib/abi` wording, never fabricated.
            let reason = tairix_abi::load_failure_reason(code).unwrap();
            assert!(line.contains(reason));
        }
    }

    #[test]
    fn a_clean_exit_is_not_a_launch_failure() {
        assert_eq!(launch_failure_report("Files", WaitStatus::Exited(0)), None);
    }

    #[test]
    fn an_ordinary_nonzero_exit_is_not_a_launch_failure() {
        // A program that ran and chose its own non-zero code is not a load
        // refusal; the desktop must not misreport it as one.
        assert_eq!(
            launch_failure_report("Terminal", WaitStatus::Exited(1)),
            None
        );
        assert_eq!(
            launch_failure_report("Terminal", WaitStatus::Exited(90)),
            None
        );
    }

    #[test]
    fn a_stop_is_not_a_launch_failure() {
        assert_eq!(
            launch_failure_report("Viewer", WaitStatus::Stopped(Signal::Stop)),
            None
        );
    }

    /// The program is named first and every argument follows it, so nothing
    /// a launch passes is read as the program's own name and dropped.
    #[test]
    fn a_launch_names_the_program_before_its_arguments() {
        let files = tairix_abi::FILES_RUN_PATH.as_bytes();
        assert_eq!(
            launch_argv(files, &[&b"--desktop"[..]]),
            alloc::vec![files, &b"--desktop"[..]],
        );
        assert_eq!(
            launch_argv(files, &[&b"/Users/ada/Documents"[..]]),
            alloc::vec![files, &b"/Users/ada/Documents"[..]],
        );
        assert_eq!(launch_argv(files, &[]), alloc::vec![files]);
    }

    /// Every application lives in the session anchored at the desktop, under
    /// the desktop's own identity and console, so it ends when the desktop
    /// does however the desktop was started.
    #[test]
    fn an_application_ends_with_the_desktop_that_started_it() {
        assert_eq!(
            super::APP_ATTACH.session,
            tairix_abi::SpawnSession::Anchored
        );
        assert_eq!(super::APP_ATTACH.target_uid, tairix_abi::SPAWN_UID_INHERIT);
        assert_eq!(super::APP_ATTACH.console, tairix_abi::CONSOLE_INHERIT);
        assert_eq!(
            tairix_abi::SpawnAttach::parse(&super::APP_ATTACH.to_le_bytes()),
            Ok(super::APP_ATTACH)
        );
    }

    #[test]
    fn the_table_resolves_a_running_child_by_its_run_path() {
        let mut launched = LaunchTable::new();
        assert!(launched.is_empty());
        launched.record(10, "Files", tairix_abi::FILES_RUN_PATH, 0);
        launched.record(11, "Chess", "/System/Applications/chess.app/Run", 0);
        assert_eq!(launched.len(), 2);

        assert_eq!(launched.running_from(tairix_abi::FILES_RUN_PATH), Some(10));
        assert_eq!(
            launched.running_from("/System/Applications/editor.app/Run"),
            None
        );

        let reaped = launched.remove(10).expect("recorded");
        assert_eq!(reaped.label, "Files");
        assert_eq!(launched.running_from(tairix_abi::FILES_RUN_PATH), None);
        assert_eq!(launched.remove(10), None, "a reaped pid is forgotten");
    }

    #[test]
    fn a_child_recorded_or_forgotten_moves_the_table_once() {
        let mut launched = LaunchTable::new();
        assert!(!launched.take_moved());
        launched.record(10, "Files", tairix_abi::FILES_RUN_PATH, 0);
        assert!(launched.take_moved());
        assert!(!launched.take_moved(), "the latch drains");
        assert_eq!(launched.remove(11), None);
        assert!(!launched.take_moved(), "forgetting no child moves nothing");
        assert!(launched.remove(10).is_some());
        assert!(launched.take_moved());
    }

    #[test]
    fn uses_are_handed_over_oldest_first_and_bounded() {
        let mut launched = LaunchTable::new();
        launched.note_used("/System/Applications/chess.app/Run");
        launched.note_used(tairix_abi::FILES_RUN_PATH);
        assert_eq!(
            launched.take_used(),
            [
                "/System/Applications/chess.app/Run",
                tairix_abi::FILES_RUN_PATH
            ]
        );
        assert!(
            launched.take_used().is_empty(),
            "each use is handed over once"
        );
        for _ in 0..=super::MAX_USED {
            launched.note_used(tairix_abi::FILES_RUN_PATH);
        }
        assert_eq!(launched.take_used().len(), super::MAX_USED);
        assert!(!launched.take_moved(), "a use records no child");
    }

    /// `get` resolves a running child's own recorded launch by its kernel
    /// task id — the restart action's bundle lookup — and reports `None`
    /// for a pid this table never launched or has already reaped.
    #[test]
    fn get_resolves_a_running_child_by_its_pid() {
        let mut launched = LaunchTable::new();
        launched.record(11, "Chess", "/System/Applications/chess.app/Run", 0);

        let app = launched.get(11).expect("recorded");
        assert_eq!(app.label, "Chess");
        assert_eq!(app.run_path, "/System/Applications/chess.app/Run");
        assert_eq!(
            launched.get(99),
            None,
            "an unrecorded pid resolves to nothing"
        );

        launched.remove(11);
        assert_eq!(launched.get(11), None, "a reaped pid is forgotten");
    }

    /// A scripted drain: two children exit in one wake — a `Files` launch
    /// that was refused (reserved `LOAD_UNVERIFIED`) and a `Terminal` that
    /// ran and exited cleanly. The refusal is reported (named), the clean
    /// exit is not, both table entries are dropped, and *both* PIDs are
    /// handed to teardown. The drain stops when the reap yields `None`.
    #[test]
    fn reap_drains_and_reports_only_the_refused_launch() {
        let mut launched = LaunchTable::new();
        launched.record(10, "Files", tairix_abi::FILES_RUN_PATH, 0);
        launched.record(11, "Terminal", "/System/Applications/terminal.app/Run", 0);

        let mut script = alloc::vec![
            (10u64, WaitStatus::Exited(LOAD_UNVERIFIED)),
            (11u64, WaitStatus::Exited(0)),
        ]
        .into_iter();
        let mut reported: Vec<String> = Vec::new();
        let mut torn_down: Vec<u64> = Vec::new();

        reap_launched(
            &mut launched,
            || script.next(),
            |line| reported.push(String::from(line)),
            |pid, _| torn_down.push(pid),
        );

        assert!(launched.is_empty(), "every reaped child is dropped");
        assert_eq!(
            torn_down,
            alloc::vec![10, 11],
            "every reaped pid is torn down"
        );
        assert_eq!(reported.len(), 1, "only the refused launch is reported");
        assert!(reported[0].starts_with("desktop: Files failed to launch: "));
        assert!(reported[0].contains(tairix_abi::load_failure_reason(LOAD_UNVERIFIED).unwrap()));
    }

    /// A refused child the launcher never recorded (an impossible-in-practice
    /// case the desktop still must not drop silently) is reported under the
    /// fallback label rather than not at all.
    #[test]
    fn an_unrecorded_refused_child_is_still_reported() {
        let mut launched = LaunchTable::new();
        let mut script = alloc::vec![(7u64, WaitStatus::Exited(LOAD_OOM))].into_iter();
        let mut reported: Vec<String> = Vec::new();
        let mut torn_down: Vec<u64> = Vec::new();

        reap_launched(
            &mut launched,
            || script.next(),
            |line| reported.push(String::from(line)),
            |pid, _| torn_down.push(pid),
        );

        assert_eq!(torn_down, alloc::vec![7]);
        assert_eq!(reported.len(), 1);
        assert!(reported[0].contains(UNKNOWN_LABEL));
    }

    /// A stopped child is alive and unreaped: its launch record and its
    /// windows both survive, and the drain moves on.
    #[test]
    fn a_stopped_child_keeps_its_record_and_its_windows() {
        let mut launched = LaunchTable::new();
        launched.record(10, "Viewer", "/System/Applications/viewer.app/Run", 0);

        let mut script = alloc::vec![(10u64, WaitStatus::Stopped(Signal::Stop))].into_iter();
        let mut reported: Vec<String> = Vec::new();
        let mut torn_down: Vec<u64> = Vec::new();

        reap_launched(
            &mut launched,
            || script.next(),
            |line| reported.push(String::from(line)),
            |pid, _| torn_down.push(pid),
        );

        assert_eq!(launched.len(), 1, "a stopped child is still launched");
        assert!(
            torn_down.is_empty(),
            "a stopped child keeps the windows it is still holding"
        );
        assert!(reported.is_empty());
    }

    /// A stop does not stall the drain: the child that exited behind it is
    /// still reaped and torn down.
    #[test]
    fn a_stop_does_not_stop_the_drain() {
        let mut launched = LaunchTable::new();
        launched.record(10, "Viewer", "/System/Applications/viewer.app/Run", 0);
        launched.record(11, "Terminal", "/System/Applications/terminal.app/Run", 0);

        let mut script = alloc::vec![
            (10u64, WaitStatus::Stopped(Signal::Stop)),
            (11u64, WaitStatus::Exited(0)),
        ]
        .into_iter();
        let mut torn_down: Vec<u64> = Vec::new();

        reap_launched(
            &mut launched,
            || script.next(),
            |_| {},
            |pid, _| {
                torn_down.push(pid);
            },
        );

        assert_eq!(
            torn_down,
            alloc::vec![11],
            "only the exited child is torn down"
        );
        assert_eq!(launched.len(), 1);
        assert!(
            launched.get(10).is_some(),
            "the stopped child is still recorded"
        );
    }

    /// The reaped child's own record reaches the teardown, so the desktop can
    /// tell which program ended; a child it never launched comes with none.
    #[test]
    fn the_teardown_is_told_which_program_ended() {
        let mut launched = LaunchTable::new();
        launched.record(10, "Files", tairix_abi::FILES_RUN_PATH, 0);
        let mut script = alloc::vec![
            (10u64, WaitStatus::Exited(0)),
            (12u64, WaitStatus::Exited(0)),
        ]
        .into_iter();
        let mut ended: Vec<(u64, Option<String>)> = Vec::new();
        reap_launched(
            &mut launched,
            || script.next(),
            |_| {},
            |pid, app| ended.push((pid, app.map(|app| app.run_path.clone()))),
        );
        assert_eq!(
            ended,
            [
                (10, Some(String::from(tairix_abi::FILES_RUN_PATH))),
                (12, None)
            ]
        );
    }

    /// The file manager is started only where none runs: one still starting,
    /// or one that turns the target away, is never joined by a second.
    #[test]
    fn a_second_file_manager_is_never_started_beside_one() {
        let mut host = FakeHost::reachable();
        assert_eq!(
            hand_file_manager(&mut host, FileManagerFound::Gone, path("/Users/ann")),
            FileManagerHand::Start
        );
        assert_eq!(
            hand_file_manager(&mut host, FileManagerFound::Starting, path("/Users/ann")),
            FileManagerHand::Wait,
            "held for it, never handed to a second"
        );
        assert_eq!(
            hand_file_manager(&mut host, FileManagerFound::Live(APP), path("/Users/ann")),
            FileManagerHand::Handed
        );
        assert_eq!(host.queued, [(APP, String::from("/Users/ann"))]);
        let mut refusing = FakeHost::default();
        assert_eq!(
            hand_file_manager(
                &mut refusing,
                FileManagerFound::Live(APP),
                path("/Users/ann")
            ),
            FileManagerHand::Refused,
            "where the generic launch would spawn a second"
        );
    }

    /// The file manager is started again whenever a steady run ends, but a
    /// run of failed starts is retried only so far, and a steady run after
    /// them counts afresh.
    #[test]
    fn the_file_manager_is_kept_but_a_failing_start_is_not_repeated_for_ever() {
        let mut keeper = FileManagerKeeper::default();
        assert!(
            keeper.ended(0, FILE_MANAGER_STEADY_NS),
            "a steady run ends: again"
        );
        let mut now = FILE_MANAGER_STEADY_NS;
        for retry in 0..FILE_MANAGER_RETRIES {
            assert!(
                keeper.ended(now, now + 1),
                "failed start {retry} is retried"
            );
            now += 1;
        }
        assert!(
            !keeper.ended(now, now + 1),
            "one failed start too many waits"
        );
        assert!(
            keeper.ended(now + 2, now + 2 + FILE_MANAGER_STEADY_NS),
            "a steady run starts the count again"
        );
    }

    /// A run is judged by when it started, whichever path started it — the
    /// keeper's own restart or an open that found none running — so a start
    /// for an open that fails at once counts as a failed start.
    #[test]
    fn a_run_is_judged_from_its_own_start() {
        let mut launched = LaunchTable::new();
        let later = FILE_MANAGER_STEADY_NS * 10;
        launched.record(4, "Files", tairix_abi::FILES_RUN_PATH, later);
        let ended = launched.remove(4).expect("recorded");
        let mut keeper = FileManagerKeeper::default();
        for _ in 0..FILE_MANAGER_RETRIES {
            assert!(keeper.ended(ended.started_ns, later + 1));
        }
        assert!(
            !keeper.ended(ended.started_ns, later + 1),
            "a run started for an open and failing at once is a failed start"
        );
    }

    /// Targets opened while the file manager starts are held, oldest first,
    /// and no more than the bound, so none is dropped for its starting and
    /// none is handed to a second.
    #[test]
    fn targets_opened_while_the_file_manager_starts_are_held_in_order() {
        let mut launched = LaunchTable::new();
        assert!(!launched.holds_for_file_manager());
        for at in 0..MAX_HELD_FOR_FILE_MANAGER {
            let folder = alloc::format!("/Users/ann/{at}");
            let held = HeldTarget::of(LaunchTarget::Path(&folder)).expect("a folder is held");
            assert!(launched.hold_for_file_manager(held));
        }
        assert!(
            !launched.hold_for_file_manager(HeldTarget::Image(String::from("/x.adf"))),
            "past the bound one is refused"
        );
        let held = launched.take_held_for_file_manager();
        assert_eq!(held.len(), MAX_HELD_FOR_FILE_MANAGER);
        assert_eq!(held[0].target(), LaunchTarget::Path("/Users/ann/0"));
        assert!(!launched.holds_for_file_manager());
        assert_eq!(
            HeldTarget::of(LaunchTarget::Image("/d.iso"))
                .map(|held| held.target() == LaunchTarget::Image("/d.iso")),
            Some(true)
        );
    }

    /// A kernel task id starts at 1, so only a positive spawn result names
    /// a child; `0` and every refusal answer `None`.
    #[test]
    fn only_a_positive_spawn_result_is_a_pid() {
        assert_eq!(admitted_pid(1), Some(1));
        assert_eq!(admitted_pid(4096), Some(4096));
        assert_eq!(
            admitted_pid(i64::MAX),
            Some(u64::try_from(i64::MAX).unwrap())
        );
        assert_eq!(admitted_pid(0), None, "0 is not a task id");
        assert_eq!(admitted_pid(-1), None);
        assert_eq!(admitted_pid(i64::MIN), None);
    }

    /// No exited child: nothing is reaped, reported, or torn down.
    #[test]
    fn reap_with_no_zombies_does_nothing() {
        let mut launched = LaunchTable::new();
        let path = tairix_abi::FILES_RUN_PATH;
        launched.record(3, "Files", path, 0);
        let mut reported: Vec<String> = Vec::new();
        let mut torn_down: Vec<u64> = Vec::new();

        reap_launched(
            &mut launched,
            || None,
            |line| reported.push(String::from(line)),
            |pid, _| torn_down.push(pid),
        );

        assert_eq!(launched.len(), 1, "an unexited child stays in flight");
        assert!(reported.is_empty());
        assert!(torn_down.is_empty());
    }
}
