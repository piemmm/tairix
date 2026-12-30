//! One load of a program for everybody who wants it at once.
//!
//! A program's first start reads and verifies the whole of its bundle. Whoever
//! wants it while that goes on — another user's start, or a start of a program
//! being read ahead of it — waits for what is loaded, rather than read and hold
//! all of it again.

use alloc::string::String;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tairix_abi::Errno;
use tairix_appload::LoadedApp;
use tairix_collections::{try_arc, OrderedMap};
use tairix_sync::{OnceCell, SpinLock};

use crate::procsignal::kill_pending;
use crate::sleep::park_on_until;
use crate::waitq::{app_load_wake, WakeKey, APP_LOAD_WAITQ, NO_DEADLINE};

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
        let own = |load| Loading {
            loads: self,
            bundle,
            load,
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
            key: WakeKey::new(self.next_key.fetch_add(1, Ordering::Relaxed)),
            wanted: AtomicBool::new(false),
            outcome: OnceCell::new(),
        });
        Some((name, load.ok()?))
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
        let key = self.load.as_ref().map_or(WakeKey::NONE, |load| load.key);
        let over = || self.wanted() || kill_pending(task);
        park_on_until(&APP_LOAD_WAITQ, key, until_ns, over) == Ok(false)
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
