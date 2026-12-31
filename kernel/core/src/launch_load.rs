//! One load of a program for everybody who wants it at once.
//!
//! A program's first start reads and verifies the whole of its bundle. Whoever
//! wants it while that goes on — another user's start, or a start of a program
//! being read ahead of it — waits for what is loaded, rather than read and hold
//! all of it again.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use core::cell::Cell;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tairix_abi::Errno;
use tairix_appload::LoadedApp;
use tairix_collections::{try_arc, OrderedMap};
use tairix_sync::{OnceCell, SpinLock};

use crate::procsignal::kill_pending;
use crate::sleep::park_on_until;
use crate::waitq::{app_load_wake, WakeKey, APP_LOAD_WAITQ, NO_DEADLINE};

/// The steps a load reads before those waiting behind it do: the whole of most
/// programs, but not of the largest.
const STEPS_AT_ONCE: u32 = 4;

/// One bundle's load.
struct Load {
    /// What those waiting for it park on, and its loader while it stands aside.
    key: WakeKey,
    /// Somebody who wants the program now waits for it.
    wanted: AtomicBool,
    /// What it loaded, once it is over: nothing, where it failed.
    outcome: OnceCell<Option<Arc<LoadedApp>>>,
}

/// Whose a bundle's load is.
enum Whose {
    /// Another task's, under way.
    Theirs(Arc<Load>),
    /// The caller's, now listed: nothing, where there is no memory to list it.
    Ours(Option<Arc<Load>>),
}

/// The bundles being loaded, each by one task.
pub(crate) struct Loads {
    under_way: SpinLock<OrderedMap<String, Arc<Load>>>,
    next_key: AtomicU64,
    /// The load that is reading, by what it parks on, and behind it those waiting to
    /// in the order they came; whoever reads before them ([`FirstRead`]) stands in front
    /// of it, or right behind it. Were a step of each read in turn, the first would be
    /// ready no sooner than the last.
    line: SpinLock<VecDeque<WakeKey>>,
}

/// A place in front of the loads behind it, none of which reads another step until this
/// is dropped.
pub struct FirstRead<'a> {
    loads: &'a Loads,
    /// Nothing, where there was no memory for a place: it reads among the loads then.
    place: Option<WakeKey>,
}

impl Drop for FirstRead<'_> {
    fn drop(&mut self) {
        if let Some(place) = self.place {
            self.loads.leave_line(place);
        }
    }
}

/// What a task that wants a bundle is to do.
pub(crate) enum Turn<'a> {
    /// Load it.
    Load(Loading<'a>),
    /// Nothing: this is what another task has just loaded.
    Loaded(Arc<LoadedApp>),
}

impl Loads {
    /// Nothing being loaded.
    pub(crate) const fn new() -> Self {
        Self {
            under_way: SpinLock::new(OrderedMap::new()),
            next_key: AtomicU64::new(1),
            line: SpinLock::new(VecDeque::new()),
        }
    }

    /// What `task` is to do for `bundle`, which it found nowhere loaded: load it,
    /// or take what the task already loading it has loaded, once it has. With
    /// `now`, that task is told somebody waits. `kept` looks once more where a
    /// load leaves what it loaded, for one that ended since `task` looked.
    ///
    /// A load may fail for a reason of its loader's own, so each that waited for
    /// one that did loads the bundle for itself.
    ///
    /// # Errors
    ///
    /// [`Errno::Interrupted`] once `task` is to end.
    pub(crate) fn turn<'a>(
        &'a self,
        bundle: &'a str,
        task: u64,
        now: bool,
        kept: impl FnOnce() -> Option<Arc<LoadedApp>>,
    ) -> Result<Turn<'a>, Errno> {
        let own = |load: Option<Arc<Load>>| Loading {
            loads: self,
            bundle,
            key: load
                .as_ref()
                .map_or_else(|| self.fresh_key(), |load| load.key),
            load,
            in_line: Cell::new(false),
            steps: Cell::new(0),
        };
        let load = match self.whose(bundle) {
            Whose::Theirs(load) => load,
            Whose::Ours(load) => {
                let loading = own(load);
                return Ok(match kept() {
                    Some(app) => {
                        loading.finish(&app);
                        Turn::Loaded(app)
                    }
                    None => Turn::Load(loading),
                });
            }
        };
        if now && !load.wanted.swap(true, Ordering::AcqRel) {
            app_load_wake(load.key);
        }
        let over = || load.outcome.is_initialised() || kill_pending(task);
        // Where nothing can park the caller, it loads the bundle for itself.
        let _ = park_on_until(&APP_LOAD_WAITQ, load.key, NO_DEADLINE, over);
        match load.outcome.get() {
            Ok(Some(Some(app))) => Ok(Turn::Loaded(Arc::clone(app))),
            _ if kill_pending(task) => Err(Errno::Interrupted),
            _ => Ok(Turn::Load(own(None))),
        }
    }

    /// The load of `bundle` under way, or else one of the caller's own.
    fn whose(&self, bundle: &str) -> Whose {
        let fresh = self.fresh(bundle);
        let mut under_way = self.under_way.lock();
        if let Some(theirs) = under_way.get(bundle) {
            return Whose::Theirs(Arc::clone(theirs));
        }
        Whose::Ours(fresh.and_then(|(name, load)| {
            let listed = under_way.try_insert(name, Arc::clone(&load)).is_ok();
            listed.then_some(load)
        }))
    }

    /// A load of `bundle` to list, where there is memory for one.
    fn fresh(&self, bundle: &str) -> Option<(String, Arc<Load>)> {
        let mut name = String::new();
        name.try_reserve_exact(bundle.len()).ok()?;
        name.push_str(bundle);
        let load = try_arc(Load {
            key: self.fresh_key(),
            wanted: AtomicBool::new(false),
            outcome: OnceCell::new(),
        });
        Some((name, load.ok()?))
    }

    /// Have whoever is to read something wanted before any program do so.
    pub(crate) fn read_first(&self) -> FirstRead<'_> {
        self.read_behind(0)
    }

    /// Have `task` read what is wanted before every program but the one in front: it
    /// parks until that has read, or it is to end.
    pub(crate) fn read_next(&self, task: u64) -> FirstRead<'_> {
        let next = self.read_behind(1);
        if let Some(place) = next.place {
            self.wait_in_front(place, task);
        }
        next
    }

    /// A place in the line behind the first `ahead` of it.
    fn read_behind(&self, ahead: usize) -> FirstRead<'_> {
        let place = self.fresh_key();
        let mut line = self.line.lock();
        let placed = line.try_reserve(1).is_ok();
        if placed {
            let at = ahead.min(line.len());
            line.insert(at, place);
        }
        drop(line);
        FirstRead {
            loads: self,
            place: placed.then_some(place),
        }
    }

    /// Park `task` until `place` is the front of the line, or it is to end.
    fn wait_in_front(&self, place: WakeKey, task: u64) {
        let over = || self.line.lock().front() == Some(&place) || kill_pending(task);
        let _ = park_on_until(&APP_LOAD_WAITQ, place, NO_DEADLINE, over);
    }

    /// A key no other load parks on.
    fn fresh_key(&self) -> WakeKey {
        WakeKey::new(self.next_key.fetch_add(1, Ordering::Relaxed))
    }

    /// Take `key` out of the line, waking the load that reads now if that is another
    /// than did.
    fn leave_line(&self, key: WakeKey) {
        let mut line = self.line.lock();
        let read = line.front().copied();
        line.retain(|&place| place != key);
        let next = line.front().copied().filter(|_| read == Some(key));
        drop(line);
        if let Some(next) = next {
            app_load_wake(next);
        }
    }
}

/// The caller's load of a bundle, for itself and for whoever wants it
/// meanwhile. One dropped with nothing to give them failed.
pub(crate) struct Loading<'a> {
    loads: &'a Loads,
    bundle: &'a str,
    /// Nothing, where nobody can wait for it: it follows one that failed, or
    /// there was no memory to list it.
    load: Option<Arc<Load>>,
    /// What its loader parks on.
    key: WakeKey,
    /// It has a place in the line of those that read.
    in_line: Cell<bool>,
    /// The steps it has read since it took that place.
    steps: Cell<u32>,
}

impl Loading<'_> {
    /// Whether somebody who wants the program now waits for this load.
    pub(crate) fn wanted(&self) -> bool {
        self.load
            .as_ref()
            .is_some_and(|load| load.wanted.load(Ordering::Acquire))
    }

    /// Park `task`, which loads for nobody who waits, until `until_ns`: whether
    /// that is still so then, and it is not to end.
    pub(crate) fn stand_aside(&self, task: u64, until_ns: u64) -> bool {
        let over = || self.wanted() || kill_pending(task);
        park_on_until(&APP_LOAD_WAITQ, self.key, until_ns, over) == Ok(false)
    }

    /// Take a place in the line, behind each load already in it. Where there is no
    /// memory for one, it has none.
    pub(crate) fn take_place(&self) {
        if self.in_line.get() {
            return;
        }
        let mut line = self.loads.line.lock();
        if line.try_reserve(1).is_ok() {
            line.push_back(self.key);
            self.in_line.set(true);
            self.steps.set(0);
        }
    }

    /// Park `task` until it may read, in its place in the line, or it is to end. One
    /// that could have no place, or that nothing can park, reads at once.
    pub(crate) fn stand_in_line(&self, task: u64) {
        self.take_place();
        if !self.in_line.get() {
            return;
        }
        self.loads.wait_in_front(self.key, task);
    }

    /// Park `task` until it may read another step, those waiting to going first once
    /// this load has read [`STEPS_AT_ONCE`].
    pub(crate) fn read_on(&self, task: u64) {
        if self.steps.get() >= STEPS_AT_ONCE {
            self.leave_line();
        }
        self.stand_in_line(task);
        self.steps.set(self.steps.get().saturating_add(1));
    }

    /// Let the next load read: this one has no more to.
    pub(crate) fn leave_line(&self) {
        if self.in_line.replace(false) {
            self.loads.leave_line(self.key);
        }
    }

    /// Give `app` to whoever waits for it.
    pub(crate) fn finish(self, app: &Arc<LoadedApp>) {
        if let Some(load) = &self.load {
            let _ = load.outcome.set(Some(Arc::clone(app)));
        }
    }
}

impl Drop for Loading<'_> {
    fn drop(&mut self) {
        self.leave_line();
        let Some(load) = &self.load else {
            return;
        };
        self.loads.under_way.lock().remove(self.bundle);
        // Refused where the load gave them the program.
        let _ = load.outcome.set(None);
        app_load_wake(load.key);
    }
}

#[cfg(test)]
mod tests {
    use alloc::boxed::Box;
    use alloc::vec::Vec;

    use tairix_kernel_sec::ProcessId;

    use super::*;
    use crate::procsignal::{
        claimed_kills, clear_kill_gate, install_gate, running_kill_test_lock, DeferredTeardown,
    };
    use crate::test_boot::{HostBoot, HostTask};
    use crate::test_bundle::verified_app;
    use crate::waitq::wait_arch;

    const BUNDLE: &str = "/System/Commands/ps.app";

    fn loads() -> &'static Loads {
        crate::forever(Box::new(Loads::new()))
    }

    fn to_load(turn: Result<Turn<'static>, Errno>) -> Loading<'static> {
        match turn {
            Ok(Turn::Load(loading)) => loading,
            Ok(Turn::Loaded(_)) => panic!("nobody has loaded it"),
            Err(errno) => panic!("{errno:?}"),
        }
    }

    fn loaded(turn: Result<Turn<'static>, Errno>) -> Arc<LoadedApp> {
        match turn {
            Ok(Turn::Loaded(app)) => app,
            Ok(Turn::Load(_)) => panic!("another was loading it"),
            Err(errno) => panic!("{errno:?}"),
        }
    }

    /// Everybody who wants a program while it is loaded gets what is loaded, and
    /// is woken for it alone; the next to want it after that loads it.
    #[test]
    fn a_program_is_loaded_once_for_all_who_want_it_meanwhile() {
        let boot = HostBoot::claim();
        let loads = loads();
        let own = to_load(loads.turn(BUNDLE, boot.task(), true, || None));
        assert!(!own.wanted());
        let waiting: Vec<_> = (0..3)
            .map(|_| {
                let waiter =
                    boot.spawn(move || loaded(loads.turn(BUNDLE, boot.task(), true, || None)));
                boot.until_blocked(waiter.id());
                waiter
            })
            .collect();
        assert!(own.wanted());
        let other = to_load(loads.turn("/System/Commands/ls.app", boot.task(), true, || None));
        assert!(!other.wanted());
        other.finish(&verified_app());
        // One woken for the other's would be on its way back to waiting.
        for waiter in &waiting {
            boot.until_blocked(waiter.id());
        }

        let app = verified_app();
        own.finish(&app);
        for waiter in waiting {
            let id = waiter.id();
            assert!(Arc::ptr_eq(&waiter.join(), &app));
            assert_eq!(boot.waits(id), 1, "for its own load, and once");
        }
        assert!(!to_load(loads.turn(BUNDLE, boot.task(), true, || None)).wanted());
    }

    /// A load that ends between a task's look for what it left and the task's
    /// turn has left it by then: the task takes it, as does whoever comes to wait
    /// for the load it had begun.
    #[test]
    fn a_load_that_ended_in_between_is_not_done_again() {
        let boot = HostBoot::claim();
        let loads = loads();
        let mut waiting = None;
        let app = loaded(loads.turn(BUNDLE, boot.task(), true, || {
            let waiter = waiting
                .insert(boot.spawn(move || loaded(loads.turn(BUNDLE, boot.task(), true, || None))));
            boot.until_blocked(waiter.id());
            Some(verified_app())
        }));
        assert!(waiting.is_some_and(|waiter| Arc::ptr_eq(&waiter.join(), &app)));
    }

    /// A load that failed may have failed for its loader alone, so each that
    /// waited loads the program for itself, and none waits for another again.
    #[test]
    fn those_who_waited_for_a_load_that_failed_load_it_for_themselves() {
        let boot = HostBoot::claim();
        let loads = loads();
        let own = to_load(loads.turn(BUNDLE, boot.task(), true, || None));
        let waiting: Vec<_> = (0..2)
            .map(|_| boot.spawn(move || to_load(loads.turn(BUNDLE, boot.task(), true, || None))))
            .collect();
        for waiter in &waiting {
            boot.until_blocked(waiter.id());
        }
        drop(own);
        let theirs: Vec<_> = waiting.into_iter().map(HostTask::join).collect();
        assert!(theirs.iter().all(|loading| loading.load.is_none()));
        assert!(to_load(loads.turn(BUNDLE, boot.task(), true, || None))
            .load
            .is_some());
    }

    /// A load nobody waits for stands aside for as long as it is told to, until
    /// somebody wants the program; another that only wants it ready hurries
    /// nothing.
    #[test]
    fn a_load_stands_aside_until_somebody_wants_the_program() {
        let boot = HostBoot::claim();
        let loads = loads();
        let ahead = boot.spawn(move || {
            let own = to_load(loads.turn(BUNDLE, boot.task(), false, || None));
            assert!(own.stand_aside(boot.task(), 1_000), "its time was up");
            assert!(!own.stand_aside(boot.task(), NO_DEADLINE), "it is wanted");
            assert!(!own.stand_aside(boot.task(), NO_DEADLINE), "and still is");
            own.finish(&verified_app());
        });
        boot.until_blocked(ahead.id());
        boot.advance_clock(1_000);
        boot.until_blocked(ahead.id());

        let too = boot.spawn(move || loaded(loads.turn(BUNDLE, boot.task(), false, || None)));
        boot.until_blocked(too.id());
        assert_eq!(boot.waits(ahead.id()), 2, "it stood aside all the while");

        let app = loaded(loads.turn(BUNDLE, boot.task(), true, || None));
        assert!(Arc::ptr_eq(&too.join(), &app));
        ahead.join();
    }

    /// Whether `load` is the one of `loads` that reads.
    fn reads(loads: &Loads, load: &Loading<'_>) -> bool {
        let line = loads.line.lock();
        line.front() == Some(&load.key)
    }

    /// Loads read one at a time and in the order they came, each all it may at once,
    /// and one with more to read than that goes to the end of the line.
    #[test]
    fn loads_read_in_the_order_they_came_a_few_steps_at_once() {
        const NAMES: [&str; 3] = ["/System/a.app", "/System/b.app", "/System/c.app"];
        let boot = HostBoot::claim();
        let loads = loads();
        let read: &'static SpinLock<Vec<usize>> =
            crate::forever(Box::new(SpinLock::new(Vec::new())));
        let own = to_load(loads.turn(BUNDLE, boot.task(), true, || None));
        own.stand_in_line(boot.task());
        let steps = [STEPS_AT_ONCE as usize + 1, 1, 2];
        let reading: Vec<_> = NAMES
            .into_iter()
            .zip(steps)
            .enumerate()
            .map(|(which, (name, steps))| {
                let task = boot.spawn(move || {
                    let load = to_load(loads.turn(name, boot.task(), true, || None));
                    load.stand_in_line(boot.task());
                    for _ in 0..steps {
                        load.read_on(boot.task());
                        assert!(reads(loads, &load));
                        read.lock().push(which);
                    }
                });
                boot.until_blocked(task.id());
                task
            })
            .collect();
        for _ in 0..STEPS_AT_ONCE {
            own.read_on(boot.task());
        }
        assert!(read.lock().is_empty(), "it reads on while it may");
        own.leave_line();
        for task in reading {
            task.join();
        }
        assert_eq!(*read.lock(), [0, 0, 0, 0, 1, 2, 2, 0]);
        assert!(loads.line.lock().is_empty());
    }

    /// What is read first goes before the load that reads, from that one's next step on,
    /// and before those that wait, who keep their order.
    #[test]
    fn every_load_waits_behind_what_is_read_first() {
        let boot = HostBoot::claim();
        let loads = loads();
        let own = to_load(loads.turn(BUNDLE, boot.task(), true, || None));
        own.read_on(boot.task());
        let next = boot.spawn(move || {
            let load = to_load(loads.turn("/System/a.app", boot.task(), true, || None));
            load.stand_in_line(boot.task());
            reads(loads, &load)
        });
        boot.until_blocked(next.id());

        let first = loads.read_first();
        let reading = boot.spawn(move || {
            own.read_on(boot.task());
            reads(loads, &own)
        });
        boot.until_blocked(reading.id());
        let before_that = loads.read_first();
        drop(first);
        boot.until_blocked(reading.id());
        drop(before_that);
        assert!(reading.join());
        assert!(next.join());
        assert!(loads.line.lock().is_empty());
    }

    /// What is to be read next waits for the load in front alone, and every other waits
    /// for it, those that came sooner among them.
    #[test]
    fn what_is_read_next_goes_behind_the_load_in_front_alone() {
        let boot = HostBoot::claim();
        let loads = loads();
        let own = to_load(loads.turn(BUNDLE, boot.task(), true, || None));
        own.stand_in_line(boot.task());
        let other = boot.spawn(move || {
            let load = to_load(loads.turn("/System/a.app", boot.task(), true, || None));
            load.stand_in_line(boot.task());
            reads(loads, &load)
        });
        boot.until_blocked(other.id());

        let next = boot.spawn(move || loads.read_next(boot.task()));
        boot.until_blocked(next.id());
        drop(own);
        let next = next.join();
        assert!(next.place.is_some());
        assert_eq!(loads.line.lock().front(), next.place.as_ref());
        boot.until_blocked(other.id());
        drop(next);
        assert!(other.join());
        assert!(loads.line.lock().is_empty());
        let alone = loads.read_next(boot.task());
        assert_eq!(loads.line.lock().front(), alone.place.as_ref());
    }

    /// A load that ends, however it does, lets the next read; and one told to end while
    /// it waits leaves the line at once, the rest keeping their order.
    #[test]
    fn a_load_that_ends_leaves_the_line_to_the_next() {
        let _serial = running_kill_test_lock();
        let boot = HostBoot::claim();
        let loads = loads();
        let own = to_load(loads.turn(BUNDLE, boot.task(), true, || None));
        own.stand_in_line(boot.task());
        let ending = boot.spawn(move || {
            let task = boot.task();
            install_gate(task, ProcessId(task)).expect("a gate installs");
            let load = to_load(loads.turn("/System/a.app", task, true, || None));
            load.stand_in_line(task);
            clear_kill_gate(task);
            reads(loads, &load)
        });
        let id = ending.id();
        boot.until_blocked(id);
        let next = boot.spawn(move || {
            let load = to_load(loads.turn("/System/b.app", boot.task(), true, || None));
            load.stand_in_line(boot.task());
            reads(loads, &load)
        });
        boot.until_blocked(next.id());

        let death = DeferredTeardown::Exit {
            process: ProcessId(id),
            status: 137,
        };
        assert_eq!(claimed_kills(None, death, None).len(), 1);
        assert!(wait_arch().is_some_and(|hook| hook.unpark(id)));
        assert!(!ending.join(), "it never came to read");
        boot.until_blocked(next.id());
        assert_eq!(loads.line.lock().len(), 2);
        drop(own);
        assert!(next.join());
        assert!(loads.line.lock().is_empty());
    }

    /// One that waits is told of its end there, and the load goes on.
    #[test]
    fn a_waiter_that_is_to_end_waits_no_longer() {
        let _serial = running_kill_test_lock();
        let boot = HostBoot::claim();
        let loads = loads();
        let own = to_load(loads.turn(BUNDLE, boot.task(), true, || None));
        let waiter = boot.spawn(move || {
            let task = boot.task();
            install_gate(task, ProcessId(task)).expect("a gate installs");
            let turn = loads.turn(BUNDLE, task, true, || None).map(drop);
            clear_kill_gate(task);
            turn
        });
        let id = waiter.id();
        boot.until_blocked(id);
        let death = DeferredTeardown::Exit {
            process: ProcessId(id),
            status: 137,
        };
        assert_eq!(claimed_kills(None, death, None).len(), 1);
        assert!(wait_arch().is_some_and(|hook| hook.unpark(id)));
        assert_eq!(waiter.join(), Err(Errno::Interrupted));
        assert!(own.wanted());
    }
}
