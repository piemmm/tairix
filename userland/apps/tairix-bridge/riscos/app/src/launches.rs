//! A session's launches as the front end follows them
//! (`plans/RISCOS-EMULATOR.md` §15.3): the lines waiting for the boot and for
//! each `!Boot` before them, those asked and not yet answered, and each
//! task's, a launch's last line holding a copy of what it runs until its task
//! ends, to run again in machine mode, at once where it had done nothing yet;
//! the discs whose `!Boot` has run, each once per session and only once its
//! line has; the launches that have shown the user nothing yet, one of which
//! ending so is said; and when an isolated session ends, with nothing left to
//! run, and whether its window must still tell why.
//!
//! Every copy let go is held for the caller to close off the window loop.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_collections::{OrderedMap, OrderedSet};
use tairix_riscos_kernel::Choices;
use tairix_riscos_session::protocol::Context;

use crate::launch::Line;
use crate::tasks::shown;

/// What the boot's task is called in the session's window.
pub const BOOT_LINE: &str = "Boot sequence";

/// A task's command line as its window shows it: the boot's by its name.
#[must_use]
pub fn task_line(line: &[u8]) -> String {
    if line.is_empty() {
        String::from(BOOT_LINE)
    } else {
        shown(line)
    }
}

/// What following a session's launches asks of the front end.
pub trait Asks {
    /// `line` launched: the serial its answer names, none where it could not
    /// be asked now.
    fn launch(&mut self, line: &Line) -> Option<u32>;
    /// `note` said in the session's window.
    fn note(&mut self, note: String);
    /// The boot ended.
    fn boot_ended(&mut self);
}

/// A copy of what a launch runs, to run again in machine mode.
pub trait Rerun {
    /// Whether the user keeps it out of machine mode, so it goes there only
    /// where they say so.
    fn kept_out(&self) -> bool;
}

/// How what a task ran, stopped where machine mode could run it, goes there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Again<K> {
    /// At once: it had done nothing that would now be done twice.
    Moved(K),
    /// Where the user says so.
    Offered(K),
}

/// A line, and the copy of what its launch runs where it is the last.
struct Queued<K> {
    line: Line,
    kept: Option<K>,
}

impl<K> Queued<K> {
    /// The boot's, or one whose line was lost.
    const fn bare() -> Self {
        Self {
            line: Line {
                text: Vec::new(),
                boots: None,
                chosen: Choices::NONE,
            },
            kept: None,
        }
    }
}

/// A launch followed: its serial, and the context it made once told.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Followed {
    serial: u32,
    context: Option<Context>,
}

/// A launch that has shown the user nothing yet.
struct Unseen {
    /// Its line, as the window shows it.
    line: String,
    /// The tasks it may yet show something by: its own, and those the guest
    /// started while it was the last launched.
    tasks: Vec<Context>,
    /// None of them has changed a file or joined the desktop, so running it
    /// again does nothing twice, and machine mode, which has no desktop, may
    /// run it.
    untouched: bool,
}

/// How a task's end leaves its session.
#[derive(Debug)]
pub struct Ended<K> {
    /// The copy of what it ran, where machine mode could run it again.
    pub again: Option<Again<K>>,
    /// The launch of its line again, reset, which takes its window over.
    pub relaunched: Option<u32>,
    /// The session ends with it, isolated with nothing left to run: whether
    /// its window must still tell why.
    pub ends: Option<bool>,
}

/// A session's launches.
pub struct Launches<K> {
    /// It ends with nothing left to run.
    isolated: bool,
    /// The lines not yet asked, in order.
    waiting: VecDeque<Queued<K>>,
    /// The boot, which every line waits for.
    boot: Option<Followed>,
    /// The `!Boot` the waiting lines wait for.
    gate: Option<Followed>,
    asking: OrderedMap<u32, Queued<K>>,
    /// Each task's line, the boot's empty.
    running: OrderedMap<Context, Queued<K>>,
    /// The tasks quit to be launched again in their windows.
    resetting: OrderedSet<Context>,
    /// The discs whose `!Boot` has run.
    booted: Vec<Vec<u8>>,
    /// The launches that have shown nothing yet, in order.
    unseen: Vec<Unseen>,
    /// A launch failed or a task ended for a reason, and the user has yet to
    /// close the window that says so.
    said: bool,
    /// The copies let go, for the caller to close.
    released: Vec<K>,
}

impl<K: Rerun> Launches<K> {
    /// The launches of a session, `isolated` where it ends with nothing left
    /// to run.
    #[must_use]
    pub const fn new(isolated: bool) -> Self {
        Self {
            isolated,
            waiting: VecDeque::new(),
            boot: None,
            gate: None,
            asking: OrderedMap::new(),
            running: OrderedMap::new(),
            resetting: OrderedSet::new(),
            booted: Vec::new(),
            unseen: Vec::new(),
            said: false,
            released: Vec::new(),
        }
    }

    /// The boot asked as `serial`: every line waits for it to end.
    pub fn booting(&mut self, serial: u32) {
        self.boot = Some(Followed {
            serial,
            context: None,
        });
    }

    /// `lines` queued in order, the last of them holding `kept`, the copy of
    /// what they run, then launched through `asks` as far as nothing holds
    /// them: whether the session ends, where it does.
    pub fn queue(
        &mut self,
        lines: Vec<Line>,
        mut kept: Option<K>,
        asks: &mut impl Asks,
    ) -> Option<bool> {
        if self.waiting.try_reserve(lines.len()).is_err() {
            self.release(kept);
            self.say(
                asks,
                String::from("A program could not be launched: there was no memory to queue it."),
            );
            return self.ends();
        }
        let last = lines.len();
        for (at, line) in lines.into_iter().enumerate() {
            let kept = if at + 1 == last { kept.take() } else { None };
            self.waiting.push_back(Queued { line, kept });
        }
        self.release(kept);
        self.launch_waiting(asks);
        self.ends()
    }

    /// Launch `serial` made `context`, a `!Boot` it runs counted as run: the
    /// line its task runs, as its window shows it.
    pub fn launched(&mut self, serial: u32, context: Context, asks: &mut impl Asks) -> String {
        let made = Followed {
            serial,
            context: Some(context),
        };
        if self
            .gate
            .is_some_and(|gate| gate.serial == serial && gate.context.is_none())
        {
            self.gate = Some(made);
        }
        let queued = if self
            .boot
            .is_some_and(|boot| boot.serial == serial && boot.context.is_none())
        {
            self.boot = Some(made);
            Queued::bare()
        } else {
            self.asking.remove(&serial).unwrap_or_else(Queued::bare)
        };
        let line = task_line(&queued.line.text);
        if let Some(disc) = &queued.line.boots {
            self.boot_ran(disc);
        } else if !queued.line.text.is_empty() {
            self.await_sight(&line, context);
        }
        if self.running.try_reserve(1).is_err() {
            self.release(queued.kept);
            self.say(
                asks,
                String::from("A task's command line was lost: no memory to keep it."),
            );
        } else if let Ok(Some(replaced)) = self.running.try_insert(context, queued) {
            self.release(replaced.kept);
        }
        line
    }

    /// Task `context`, which the guest started, runs `line`: its line kept,
    /// as a launched task's is, until it ends.
    pub fn started(&mut self, context: Context, line: &[u8], asks: &mut impl Asks) -> String {
        let shown_line = task_line(line);
        if let Some(launch) = self.unseen.last_mut() {
            if launch.tasks.try_reserve(1).is_ok() {
                launch.tasks.push(context);
            }
        }
        let kept = tairix_util::fallible::copied(line).map(|text| Queued {
            line: Line {
                text,
                boots: None,
                chosen: Choices::NONE,
            },
            kept: None,
        });
        match kept {
            Some(queued) if self.running.try_reserve(1).is_ok() => {
                if let Ok(Some(replaced)) = self.running.try_insert(context, queued) {
                    self.release(replaced.kept);
                }
            }
            _ => self.say(
                asks,
                String::from("A task's command line was lost: no memory to keep it."),
            ),
        }
        shown_line
    }

    /// Launch `serial` refused for `why`, which is said, and the lines it
    /// held launched: whether the session ends, where it does.
    pub fn refused(&mut self, serial: u32, why: &str, asks: &mut impl Asks) -> Option<bool> {
        let line = if self.boot.is_some_and(|boot| boot.serial == serial) {
            self.boot = None;
            asks.boot_ended();
            String::from(BOOT_LINE)
        } else {
            if self.gate.is_some_and(|gate| gate.serial == serial) {
                self.gate = None;
            }
            let queued = self.asking.remove(&serial);
            let line = queued
                .as_ref()
                .map_or_else(String::new, |queued| task_line(&queued.line.text));
            self.release(queued.and_then(|queued| queued.kept));
            line
        };
        self.say(asks, format!("{line} could not run: {why}."));
        self.launch_waiting(asks);
        self.ends()
    }

    /// The user read what was said: a clean end has nothing left to tell.
    pub const fn read(&mut self) {
        self.said = false;
    }

    /// Task `context` showed the user something, or the user ended it: its
    /// launch's end needs no telling.
    pub fn seen(&mut self, context: Context) {
        self.unseen
            .retain(|launch| !launch.tasks.contains(&context));
    }

    /// Task `context` changed a file or joined the desktop: its launch,
    /// stopped where machine mode could run it, goes there only where the user
    /// says so.
    pub fn touched(&mut self, context: Context) {
        for launch in &mut self.unseen {
            if launch.tasks.contains(&context) {
                launch.untouched = false;
            }
        }
    }

    /// Launch of `line`, its task `context`, followed until it shows
    /// something; unfollowed where there is no room to.
    fn await_sight(&mut self, line: &str, context: Context) {
        let mut tasks = Vec::new();
        let room = self.unseen.try_reserve(1).is_ok() && tasks.try_reserve_exact(1).is_ok();
        if let Some(line) = room
            .then(|| tairix_util::fallible::concatenated(&[line]))
            .flatten()
        {
            tasks.push(context);
            self.unseen.push(Unseen {
                line,
                tasks,
                untouched: true,
            });
        }
    }

    /// Task `context` ended, its launch's last where none it may show
    /// something by is left, which is said unless its end already was.
    fn unseen_ended(&mut self, context: Context, told: bool, asks: &mut impl Asks) {
        let Some(at) = self
            .unseen
            .iter()
            .position(|launch| launch.tasks.contains(&context))
        else {
            return;
        };
        let launch = &mut self.unseen[at];
        launch.tasks.retain(|&task| task != context);
        if !told && !launch.tasks.is_empty() {
            return;
        }
        let launch = self.unseen.remove(at);
        if !told {
            self.say(
                asks,
                format!("{} finished without showing anything.", launch.line),
            );
        }
    }

    /// Whether nothing runs or waits to: no boot, no task, no launch.
    #[must_use]
    pub fn idle(&self) -> bool {
        self.boot.is_none()
            && self.running.is_empty()
            && self.asking.is_empty()
            && self.waiting.is_empty()
    }

    /// Task `context` to be launched again in its window once it ends: false
    /// where there is no room to follow it.
    pub fn reset(&mut self, context: Context) -> bool {
        self.resetting.try_insert(context).is_ok()
    }

    /// Task `context` ended, its ending saying `ending` where it says
    /// anything, stopped where machine mode could run it where `movable`: its
    /// line launched again where it was reset — a `!Boot` holding the lines
    /// behind it again — else what it ran moved to machine mode, its ending
    /// then unsaid, or offered a run there, and the lines its boot or `!Boot`
    /// held launched.
    pub fn ended(
        &mut self,
        context: Context,
        ending: Option<&str>,
        movable: bool,
        asks: &mut impl Asks,
    ) -> Ended<K> {
        let undone = self
            .unseen
            .iter()
            .any(|launch| launch.untouched && launch.tasks == [context]);
        let Queued { line, mut kept } = self.running.remove(&context).unwrap_or_else(Queued::bare);
        let reset = self.resetting.remove(&context) && !line.text.is_empty();
        let gates = reset && line.boots.is_some();
        let mut again = None;
        let relaunched = if reset {
            self.ask(Queued { line, kept }, asks)
        } else {
            if movable {
                again = kept.take().map(|kept| {
                    if undone && !kept.kept_out() {
                        Again::Moved(kept)
                    } else {
                        Again::Offered(kept)
                    }
                });
            }
            self.release(kept);
            if let Some(ending) = ending.filter(|_| !matches!(again, Some(Again::Moved(_)))) {
                self.say(asks, format!("{} ended: {ending}.", task_line(&line.text)));
            }
            None
        };
        self.unseen_ended(context, reset || ending.is_some(), asks);
        if self.boot.is_some_and(|boot| boot.context == Some(context)) {
            self.boot = None;
            asks.boot_ended();
        }
        if self.gate.is_some_and(|gate| gate.context == Some(context)) {
            self.gate = None;
        }
        if let Some(serial) = relaunched.filter(|_| gates) {
            self.gate = Some(Followed {
                serial,
                context: None,
            });
        }
        self.launch_waiting(asks);
        let ends = self
            .ends()
            .map(|said| said || matches!(again, Some(Again::Offered(_))));
        Ended {
            again,
            relaunched,
            ends,
        }
    }

    /// Task `context`'s line, the boot's empty.
    #[must_use]
    pub fn line(&self, context: Context) -> Option<&Line> {
        self.running.get(&context).map(|queued| &queued.line)
    }

    /// Everything let go as the session ends, each copy kept released.
    pub fn end(&mut self) {
        self.boot = None;
        self.gate = None;
        for queued in core::mem::take(&mut self.waiting) {
            self.release(queued.kept);
        }
        while let Some((_, queued)) = self.asking.pop_first() {
            self.release(queued.kept);
        }
        while let Some((_, queued)) = self.running.pop_first() {
            self.release(queued.kept);
        }
        self.resetting.clear();
        self.booted.clear();
        self.unseen.clear();
    }

    /// `kept` let go, held for the caller to close.
    pub fn let_go(&mut self, kept: K) {
        self.release(Some(kept));
    }

    /// The copies let go since last asked, for the caller to close off the
    /// window loop.
    #[must_use]
    pub fn take_released(&mut self) -> Vec<K> {
        core::mem::take(&mut self.released)
    }

    /// The waiting lines launched in order while neither the boot nor a
    /// `!Boot` holds them, stopping after one that runs a `!Boot` until its
    /// task ends; one running a `!Boot` that has run passed over.
    fn launch_waiting(&mut self, asks: &mut impl Asks) {
        while self.boot.is_none() && self.gate.is_none() {
            let Some(queued) = self.waiting.pop_front() else {
                return;
            };
            let boots = queued.line.boots.as_ref();
            if boots.is_some_and(|disc| self.booted.contains(disc)) {
                self.release(queued.kept);
                continue;
            }
            let gates = boots.is_some();
            let serial = self.ask(queued, asks);
            if gates {
                self.gate = serial.map(|serial| Followed {
                    serial,
                    context: None,
                });
            }
        }
    }

    /// `queued` launched now: the serial its answer names, none where it
    /// could not be, which is said.
    fn ask(&mut self, queued: Queued<K>, asks: &mut impl Asks) -> Option<u32> {
        // Room to follow the launch, and the task it makes, is held first:
        // once asked, it runs.
        let room = self.asking.try_reserve(1).is_ok()
            && self.running.try_reserve(self.asking.len() + 1).is_ok();
        let asked = if room {
            asks.launch(&queued.line)
        } else {
            None
        };
        let Some(serial) = asked else {
            let unasked = if room {
                "could not be launched now"
            } else {
                "could not be launched: there was no memory to follow it"
            };
            self.say(asks, format!("{} {unasked}.", shown(&queued.line.text)));
            self.release(queued.kept);
            return None;
        };
        if let Ok(Some(replaced)) = self.asking.try_insert(serial, queued) {
            self.release(replaced.kept);
        }
        Some(serial)
    }

    /// `disc`'s `!Boot` counted as run, where there is room to count it; one
    /// not counted runs again at its next launch.
    fn boot_ran(&mut self, disc: &[u8]) {
        if self.booted.iter().any(|booted| booted == disc) || self.booted.try_reserve(1).is_err() {
            return;
        }
        if let Some(disc) = tairix_util::fallible::copied(disc) {
            self.booted.push(disc);
        }
    }

    /// `kept` held for the caller to close, or closed here where there is
    /// no room to hold it.
    fn release(&mut self, kept: Option<K>) {
        if let Some(kept) = kept {
            if self.released.try_reserve(1).is_ok() {
                self.released.push(kept);
            }
        }
    }

    /// `note` said through `asks`, a reason the window keeps.
    fn say(&mut self, asks: &mut impl Asks, note: String) {
        self.said = true;
        asks.note(note);
    }

    /// Whether the session ends, isolated with nothing left to run: whether
    /// its window must still tell why, where it does.
    fn ends(&self) -> Option<bool> {
        (self.isolated && self.idle()).then_some(self.said)
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    /// A front end that asks each launch as the next serial, none while it
    /// refuses, and keeps what it asked and was told.
    #[derive(Default)]
    struct Desk {
        next: u32,
        refusing: bool,
        asked: Vec<Vec<u8>>,
        notes: Vec<String>,
        boots_ended: u32,
    }

    impl Asks for Desk {
        fn launch(&mut self, line: &Line) -> Option<u32> {
            if self.refusing {
                return None;
            }
            self.asked.push(line.text.clone());
            self.next += 1;
            Some(self.next - 1)
        }

        fn note(&mut self, note: String) {
            self.notes.push(note);
        }

        fn boot_ended(&mut self) {
            self.boots_ended += 1;
        }
    }

    /// What the user has not kept out of machine mode.
    impl Rerun for &'static str {
        fn kept_out(&self) -> bool {
            false
        }
    }

    /// What the user has.
    #[derive(Debug, PartialEq, Eq)]
    struct KeptOut;

    impl Rerun for KeptOut {
        fn kept_out(&self) -> bool {
            true
        }
    }

    /// The boot's serial, which no launch of a test's desk is given.
    const BOOT_SERIAL: u32 = 900;

    fn run(text: &str) -> Line {
        Line {
            text: text.as_bytes().to_vec(),
            boots: None,
            chosen: Choices::NONE,
        }
    }

    fn boot(disc: &str) -> Line {
        Line {
            text: format!("Run HostFS::{disc}.$.{disc}.!Boot").into_bytes(),
            boots: Some(disc.as_bytes().to_vec()),
            chosen: Choices::NONE,
        }
    }

    /// An isolated session whose boot, context 1, runs, with `lines` queued
    /// behind it, the last holding `kept`.
    fn booting(lines: Vec<Line>, kept: &'static str, desk: &mut Desk) -> Launches<&'static str> {
        let mut launches = Launches::new(true);
        launches.booting(BOOT_SERIAL);
        assert_eq!(
            launches.queue(lines, Some(kept), desk),
            None,
            "held for the boot"
        );
        assert!(desk.asked.is_empty(), "nothing asked before the boot ends");
        launches.launched(BOOT_SERIAL, 1, desk);
        launches
    }

    /// An isolated session whose last task ends for a reason ends with its
    /// window kept, for the reason and the offer it shows; one whose last
    /// task ends cleanly closes.
    #[test]
    fn an_isolated_session_ending_for_a_reason_keeps_its_window_and_a_clean_end_does_not() {
        let zarch = "Run HostFS::!Zarch.$.!Zarch.!Run";
        let stopped =
            "it wrote palette register 0 of VIDC1 at &3400000, which only machine mode models";
        let mut desk = Desk::default();
        let mut launches = booting(vec![run(zarch)], "!Zarch", &mut desk);
        assert!(
            launches.ended(1, None, false, &mut desk).ends.is_none(),
            "the boot ended"
        );
        assert_eq!((desk.asked.len(), desk.boots_ended), (1, 1));
        assert_eq!(launches.launched(0, 2, &mut desk), zarch);
        launches.touched(2);
        let ended = launches.ended(2, Some(stopped), true, &mut desk);
        assert_eq!(
            ended.again,
            Some(Again::Offered("!Zarch")),
            "what it ran offered again"
        );
        assert_eq!(
            ended.ends,
            Some(true),
            "the window kept for what it tells and asks"
        );
        assert_eq!(desk.notes, [format!("{zarch} ended: {stopped}.")]);

        let mut desk = Desk::default();
        let mut launches = booting(vec![run(zarch)], "!Zarch", &mut desk);
        launches.ended(1, None, false, &mut desk);
        launches.launched(0, 2, &mut desk);
        launches.seen(2);
        let ended = launches.ended(2, None, false, &mut desk);
        assert_eq!(
            (ended.again, ended.ends),
            (None, Some(false)),
            "nothing to tell"
        );
        assert_eq!(launches.take_released(), ["!Zarch"], "its copy let go");
    }

    /// A session with `line` launched as task 2, its boot over.
    fn launched(line: &str, desk: &mut Desk) -> Launches<&'static str> {
        let mut launches = booting(vec![run(line)], "it", desk);
        launches.ended(1, None, false, desk);
        launches.launched(0, 2, desk);
        launches
    }

    /// A program that ends having shown nothing leaves the user who ran it with
    /// nothing to see, so that is said, once, as its last task ends; one that
    /// showed something, that said why it ended, or that is to run again is not.
    #[test]
    fn a_launch_that_ends_having_shown_nothing_is_said_and_no_other_is() {
        let said = ["Run X finished without showing anything."];
        let mut desk = Desk::default();
        let mut launches = launched("Run X", &mut desk);
        assert!(!launches.idle());
        assert_eq!(
            launches.ended(2, None, false, &mut desk).ends,
            Some(true),
            "its window is kept to say so"
        );
        assert_eq!(desk.notes, said);
        assert!(launches.idle());

        let mut desk = Desk::default();
        let mut launches = launched("Run X", &mut desk);
        launches.started(3, b"Run Y", &mut desk);
        launches.ended(2, None, false, &mut desk);
        assert!(desk.notes.is_empty(), "what it started may yet show it");
        launches.ended(3, None, false, &mut desk);
        assert_eq!(desk.notes, said);

        for by in [2, 3] {
            let mut desk = Desk::default();
            let mut launches = launched("Run X", &mut desk);
            launches.started(3, b"Run Y", &mut desk);
            launches.seen(by);
            launches.ended(2, None, false, &mut desk);
            let ends = launches.ended(3, None, false, &mut desk).ends;
            assert_eq!(
                (ends, desk.notes.len()),
                (Some(false), 0),
                "task {by} shown"
            );
        }

        let mut desk = Desk::default();
        let mut launches = launched("Run X", &mut desk);
        launches.ended(2, Some("it faulted"), false, &mut desk);
        assert_eq!(desk.notes, ["Run X ended: it faulted."], "said once");

        let mut desk = Desk::default();
        let mut launches = launched("Run X", &mut desk);
        assert!(launches.reset(2));
        launches.ended(2, None, false, &mut desk);
        assert!(desk.notes.is_empty(), "it runs again");
        launches.launched(1, 4, &mut desk);
        launches.ended(4, None, false, &mut desk);
        assert_eq!(desk.notes, said, "and is followed again");
    }

    /// A program stopped where machine mode could run it goes there at once
    /// only where nothing it did would then be done twice and machine mode
    /// may suit it: it, and it alone of its launch, has shown nothing, changed
    /// no file and joined no desktop. Moved, its stop is not said and its
    /// isolated session closes; offered, both wait for the answer.
    #[test]
    fn a_program_is_moved_to_machine_mode_only_while_it_has_done_nothing() {
        type Did = fn(&mut Launches<&'static str>, &mut Desk);
        let did: [(&str, bool, Did); 6] = [
            ("nothing", true, |_, _| {}),
            ("showed something", false, |launches, _| launches.seen(2)),
            ("changed a file", false, |launches, _| launches.touched(2)),
            ("started a task", false, |launches, desk| {
                launches.started(3, b"Run Y", desk);
            }),
            ("started one that has ended", true, |launches, desk| {
                launches.started(3, b"Run Y", desk);
                launches.ended(3, None, false, desk);
            }),
            (
                "started one that changed a file",
                false,
                |launches, desk| {
                    launches.started(3, b"Run Y", desk);
                    launches.touched(3);
                    launches.ended(3, None, false, desk);
                },
            ),
        ];
        for (what, moves, act) in did {
            let mut desk = Desk::default();
            let mut launches = launched("Run X", &mut desk);
            act(&mut launches, &mut desk);
            let started = launches.line(3).is_some();
            let ended = launches.ended(2, Some("it wrote Econet"), true, &mut desk);
            let again = if moves {
                Again::Moved("it")
            } else {
                Again::Offered("it")
            };
            assert_eq!(ended.again, Some(again), "{what}");
            assert_eq!(ended.ends, (!started).then_some(!moves), "{what}");
            let said: &[&str] = if moves {
                &[]
            } else {
                &["Run X ended: it wrote Econet."]
            };
            assert_eq!(desk.notes, said, "{what}");
            assert!(launches.take_released().is_empty(), "{what}: kept");
        }
    }

    /// One the user keeps out of machine mode is offered it and never moved,
    /// and one that stopped for any other reason is neither.
    #[test]
    fn a_program_kept_out_of_machine_mode_is_only_offered_it() {
        for (movable, again) in [(true, Some(Again::Offered(KeptOut))), (false, None)] {
            let mut desk = Desk::default();
            let mut launches = Launches::new(true);
            launches.queue(vec![run("Run X")], Some(KeptOut), &mut desk);
            launches.launched(0, 2, &mut desk);
            let ended = launches.ended(2, Some("it stopped"), movable, &mut desk);
            assert_eq!(ended.again, again);
            assert_eq!(desk.notes, ["Run X ended: it stopped."]);
        }
    }

    /// Only the launch that did something is held back by it.
    #[test]
    fn what_one_launch_did_never_holds_back_another() {
        let mut desk = Desk::default();
        let mut launches = Launches::new(false);
        launches.queue(vec![run("Run A")], Some("A"), &mut desk);
        launches.queue(vec![run("Run B")], Some("B"), &mut desk);
        launches.launched(0, 1, &mut desk);
        launches.launched(1, 2, &mut desk);
        launches.touched(2);
        let ended = |launches: &mut Launches<_>, context, desk: &mut Desk| {
            launches
                .ended(context, Some("it stopped"), true, desk)
                .again
        };
        assert_eq!(ended(&mut launches, 1, &mut desk), Some(Again::Moved("A")));
        assert_eq!(
            ended(&mut launches, 2, &mut desk),
            Some(Again::Offered("B"))
        );
    }

    /// A session keeps its end for the user only while something it said is
    /// unread: one read and closed, a program's quitting ends it outright.
    #[test]
    fn a_session_ends_outright_once_what_it_said_was_read() {
        for read in [false, true] {
            let mut desk = Desk::default();
            let mut launches = launched("Run X", &mut desk);
            launches.seen(2);
            launches.queue(vec![run("Run Y")], None, &mut desk);
            launches.refused(1, "there is no such file", &mut desk);
            assert_eq!(desk.notes.len(), 1);
            if read {
                launches.read();
            }
            let ends = launches.ended(2, None, false, &mut desk).ends;
            assert_eq!(ends, Some(!read), "read: {read}");
        }
    }

    /// A `!Boot` shows nothing by its nature, and neither does the session's
    /// own boot.
    #[test]
    fn a_boot_showing_nothing_is_nothing_to_say() {
        let mut desk = Desk::default();
        let mut launches = booting(vec![boot("!A"), run("Run X")], "it", &mut desk);
        launches.ended(1, None, false, &mut desk);
        launches.launched(0, 2, &mut desk);
        launches.ended(2, None, false, &mut desk);
        assert!(desk.notes.is_empty(), "{:?}", desk.notes);
    }

    /// An isolated session none of whose lines can be launched ends with
    /// nothing left to run, its window kept to say why: at once where it
    /// boots nothing, as machine mode does, else as its boot ends.
    #[test]
    fn an_isolated_session_whose_only_launch_cannot_be_asked_ends_saying_why() {
        let mut desk = Desk {
            refusing: true,
            ..Desk::default()
        };
        let mut launches = Launches::new(true);
        assert_eq!(
            launches.queue(vec![run("Run X")], Some("X"), &mut desk),
            Some(true)
        );
        assert_eq!(desk.notes, ["Run X could not be launched now."]);
        assert_eq!(launches.take_released(), ["X"], "its copy let go");

        let mut desk = Desk::default();
        let mut launches = booting(vec![run("Run X")], "X", &mut desk);
        desk.refusing = true;
        assert_eq!(launches.ended(1, None, false, &mut desk).ends, Some(true));
    }

    /// The copy kept of what a launch runs is let go once its line can run
    /// no more: refused by the worker, or never asked.
    #[test]
    fn a_copy_kept_for_a_launch_that_never_runs_is_let_go() {
        let mut desk = Desk::default();
        let mut launches = Launches::new(false);
        assert_eq!(
            launches.queue(vec![run("Run A")], Some("A"), &mut desk),
            None
        );
        assert_eq!(
            launches.refused(0, "the session had no room", &mut desk),
            None,
            "the shared session goes on"
        );
        assert_eq!(launches.take_released(), ["A"]);
        assert_eq!(
            desk.notes,
            ["Run A could not run: the session had no room."]
        );
        desk.refusing = true;
        launches.queue(vec![run("Run B")], Some("B"), &mut desk);
        assert_eq!(launches.take_released(), ["B"]);
    }

    /// The session's end lets every copy go: one running, and those waiting
    /// behind a `!Boot`.
    #[test]
    fn the_session_s_end_lets_every_copy_go() {
        let mut desk = Desk::default();
        let mut launches = Launches::new(false);
        launches.queue(vec![run("Run A")], Some("A"), &mut desk);
        launches.launched(0, 1, &mut desk);
        launches.queue(vec![boot("!B"), run("Run B")], Some("B"), &mut desk);
        launches.queue(vec![run("Run C")], Some("C"), &mut desk);
        assert_eq!(desk.asked.len(), 2, "B and C wait for B's !Boot");
        assert!(launches.take_released().is_empty());
        launches.end();
        let mut released = launches.take_released();
        released.sort_unstable();
        assert_eq!(released, ["A", "B", "C"]);
    }

    /// A `!Boot` runs once per session: passed over once its line has run,
    /// and asked again where its launch was refused, so it never ran.
    #[test]
    fn a_boot_runs_once_its_line_has_run_and_again_where_it_never_did() {
        let edit = "Run HostFS::!Edit.$.!Edit.!Run";
        let mut desk = Desk::default();
        let mut launches: Launches<&str> = Launches::new(false);
        launches.queue(vec![boot("!Edit"), run(edit)], None, &mut desk);
        assert_eq!(desk.asked.len(), 1, "its !Run waits for its !Boot");
        launches.refused(0, "the session had no room", &mut desk);
        assert_eq!(desk.asked.len(), 2, "and goes on once that is refused");
        launches.queue(vec![boot("!Edit"), run(edit)], None, &mut desk);
        assert_eq!(desk.asked[2], boot("!Edit").text, "a !Boot that never ran");
        launches.launched(2, 4, &mut desk);
        assert_eq!(desk.asked.len(), 3, "its !Run waits for its end");
        launches.ended(4, None, false, &mut desk);
        assert_eq!(desk.asked.len(), 4);
        launches.queue(vec![boot("!Edit"), run(edit)], None, &mut desk);
        assert_eq!(
            desk.asked[4],
            edit.as_bytes(),
            "a !Boot that ran passed over"
        );
    }

    /// A task reset is launched again in its window holding the copy its
    /// launch kept, so it can still be offered.
    #[test]
    fn a_reset_task_is_launched_again_with_its_copy() {
        let mut desk = Desk::default();
        let mut launches = Launches::new(true);
        launches.queue(vec![run("Run A")], Some("A"), &mut desk);
        launches.launched(0, 1, &mut desk);
        assert!(launches.reset(1));
        let ended = launches.ended(1, None, false, &mut desk);
        assert_eq!((ended.relaunched, ended.ends), (Some(1), None));
        assert!(launches.take_released().is_empty(), "its copy goes with it");
        launches.launched(1, 2, &mut desk);
        let ended = launches.ended(2, Some("it faulted"), true, &mut desk);
        assert_eq!(ended.again, Some(Again::Moved("A")));
    }

    /// A `!Boot` reset holds the lines behind it until it ends again, as it
    /// did when it first ran.
    #[test]
    fn a_reset_boot_holds_the_lines_behind_it_until_it_ends_again() {
        let edit = "Run HostFS::!Edit.$.!Edit.!Run";
        let mut desk = Desk::default();
        let mut launches: Launches<&str> = Launches::new(false);
        launches.queue(vec![boot("!Edit"), run(edit)], None, &mut desk);
        launches.launched(0, 1, &mut desk);
        assert!(launches.reset(1));
        let ended = launches.ended(1, None, false, &mut desk);
        assert_eq!(ended.relaunched, Some(1));
        assert_eq!(desk.asked.len(), 2, "its !Run waits for the !Boot again");
        assert_eq!(desk.asked[1], boot("!Edit").text);
        launches.launched(1, 2, &mut desk);
        assert_eq!(desk.asked.len(), 2, "while it runs");
        launches.ended(2, None, false, &mut desk);
        assert_eq!(desk.asked.last().map(Vec::as_slice), Some(edit.as_bytes()));
    }

    /// A boot the worker refuses lets the lines behind it go on, and says so.
    #[test]
    fn a_refused_boot_lets_the_lines_behind_it_go_on() {
        let mut desk = Desk::default();
        let mut launches = Launches::new(false);
        launches.booting(BOOT_SERIAL);
        launches.queue(vec![run("Run A")], Some("A"), &mut desk);
        assert!(desk.asked.is_empty(), "held for the boot");
        assert_eq!(
            launches.refused(BOOT_SERIAL, "the session had no room", &mut desk),
            None
        );
        assert_eq!(desk.boots_ended, 1);
        assert_eq!(desk.asked, [b"Run A".to_vec()]);
        assert_eq!(
            desk.notes,
            [format!(
                "{BOOT_LINE} could not run: the session had no room."
            )]
        );
    }

    /// Lines queued behind the boot or a `!Boot` say nothing until they run,
    /// which is what leaves the session's window owed no repaint for them.
    #[test]
    fn lines_queued_behind_the_boot_or_a_boot_say_nothing() {
        let mut desk = Desk::default();
        let mut launches = booting(vec![run("Run A")], "A", &mut desk);
        launches.queue(vec![boot("!B"), run("Run B")], Some("B"), &mut desk);
        assert!(desk.notes.is_empty());
        launches.ended(1, None, false, &mut desk);
        assert_eq!(desk.asked.len(), 2, "A, then B's !Boot, which B waits for");
        launches.queue(vec![run("Run C")], Some("C"), &mut desk);
        assert_eq!(desk.asked.len(), 2);
        assert!(desk.notes.is_empty(), "{:?}", desk.notes);
    }
}
