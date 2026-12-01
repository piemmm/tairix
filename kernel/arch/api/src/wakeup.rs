//! The tickless one-shot every port arms its timer through.
//!
//! A port programs its *single* physical one-shot timer to the earlier of
//! two pending events: the running task's preemption quantum
//! ([`SchedulerArch::set_preemption`](crate::SchedulerArch::set_preemption))
//! and the nearest pending blocking-wait deadline
//! ([`SchedulerArch::set_wakeup`](crate::SchedulerArch::set_wakeup)). Each
//! CPU keeps the two in its [`OneShot`], published per CPU through
//! [`OneShots`]; only the counter read and the timer programming are the
//! port's own.

use core::sync::atomic::{AtomicU64, Ordering};

use tairix_abi::time::NANOS_PER_SEC;

use crate::{CpuId, CpuSlots, CpuSlotsError};

/// A deadline slot holding no deadline. No counter reaches it in any
/// realistic uptime.
const NO_DEADLINE: u64 = u64::MAX;

const fn deadline(raw: u64) -> Option<u64> {
    if raw == NO_DEADLINE {
        None
    } else {
        Some(raw)
    }
}

/// One CPU's one-shot: the quantum its preemption arms, and the two
/// deadlines its timer is owed the earlier of, in absolute counter ticks.
///
/// Only its own CPU writes it, from its dispatch and timer paths, so every
/// access is relaxed. A CPU rewrites its own on every dispatch, so each is a
/// cache line from its neighbours.
#[derive(Debug)]
#[repr(align(64))]
pub struct OneShot {
    interval: AtomicU64,
    quantum: AtomicU64,
    wakeup: AtomicU64,
}

impl OneShot {
    /// A CPU taking no ticks yet, owed no deadline.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            interval: AtomicU64::new(0),
            quantum: AtomicU64::new(NO_DEADLINE),
            wakeup: AtomicU64::new(NO_DEADLINE),
        }
    }

    /// Start this CPU's ticks, each armed quantum `interval_ticks` long and
    /// at least one tick.
    pub fn start(&self, interval_ticks: u64) {
        self.interval
            .store(interval_ticks.max(1), Ordering::Relaxed);
    }

    /// Whether this CPU takes ticks: one fired before [`Self::start`] is
    /// dispatched to no one.
    #[must_use]
    pub fn is_started(&self) -> bool {
        self.interval_ticks() != 0
    }

    /// The quantum preemption arms, in counter ticks; `0` before
    /// [`Self::start`].
    #[must_use]
    pub fn interval_ticks(&self) -> u64 {
        self.interval.load(Ordering::Relaxed)
    }

    /// Record the running task's quantum deadline, or clear it, answering
    /// the deadline the timer is now owed.
    pub fn set_quantum(&self, at: Option<u64>) -> Option<u64> {
        self.quantum
            .store(at.unwrap_or(NO_DEADLINE), Ordering::Relaxed);
        self.due()
    }

    /// Record the nearest blocking-wait deadline, or clear it, answering the
    /// deadline the timer is now owed.
    pub fn set_wakeup(&self, at: Option<u64>) -> Option<u64> {
        self.wakeup
            .store(at.unwrap_or(NO_DEADLINE), Ordering::Relaxed);
        self.due()
    }

    /// The recorded quantum and wakeup deadlines.
    #[must_use]
    pub fn deadlines(&self) -> (Option<u64>, Option<u64>) {
        (
            deadline(self.quantum.load(Ordering::Relaxed)),
            deadline(self.wakeup.load(Ordering::Relaxed)),
        )
    }

    /// The deadline the timer is owed: the earlier of the two, or `None` for
    /// a disarmed timer.
    #[must_use]
    pub fn due(&self) -> Option<u64> {
        let (quantum, wakeup) = self.deadlines();
        earliest(quantum, wakeup)
    }

    /// Consume what a fire at counter value `now` satisfied, answering the
    /// deadline the timer is still owed.
    ///
    /// The quantum is spent by definition. A wakeup at or before `now` fired
    /// with it and is consumed too: the kernel's deadline sweep releases its
    /// waiter and arms the next, and re-arming an elapsed deadline would
    /// re-fire at once, for ever, without reaching the dispatch loop that
    /// retires it. A later wakeup is still owed, and nothing else would
    /// re-arm it when the tick owes no context switch.
    pub fn fired(&self, now: u64) -> Option<u64> {
        self.quantum.store(NO_DEADLINE, Ordering::Relaxed);
        if self.deadlines().1.is_some_and(|at| at <= now) {
            self.wakeup.store(NO_DEADLINE, Ordering::Relaxed);
        }
        self.due()
    }

    fn reset(&self) {
        self.interval.store(0, Ordering::Relaxed);
        self.quantum.store(NO_DEADLINE, Ordering::Relaxed);
        self.wakeup.store(NO_DEADLINE, Ordering::Relaxed);
    }
}

impl Default for OneShot {
    fn default() -> Self {
        Self::new()
    }
}

/// A port's per-CPU one-shots, one per dense CPU id, published once.
pub struct OneShots {
    slots: CpuSlots<OneShot>,
}

impl OneShots {
    tairix_sync::const_fn! {
        /// None published yet: every CPU's lookup fails closed.
        #[must_use]
        pub fn new() -> Self {
            Self {
                slots: CpuSlots::new(),
            }
        }
    }

    /// Publish `slots`, each then reset, for dense ids `0..slots.len()`,
    /// answering how many CPUs they cover.
    ///
    /// # Errors
    ///
    /// What [`CpuSlots::publish`] refuses, the published slots untouched.
    pub fn register(&self, slots: &'static [OneShot]) -> Result<usize, CpuSlotsError> {
        let count = self.slots.publish(slots)?;
        for slot in slots {
            slot.reset();
        }
        Ok(count)
    }

    /// `cpu`'s one-shot, or `None` before publication and for a CPU past the
    /// published ones: no CPU shares another's deadlines.
    #[must_use]
    pub fn get(&self, cpu: CpuId) -> Option<&'static OneShot> {
        self.slots.get(cpu)
    }
}

impl Default for OneShots {
    fn default() -> Self {
        Self::new()
    }
}

/// A CPU has no published one-shot: ticks started for it would be dispatched
/// to no one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoOneShot(pub CpuId);

/// Every CPU's one-shot, as [`OneShots`], armed through the port's write of
/// the calling CPU's timer: the deadline keeping is every port's, the
/// register write its own.
pub struct PortOneShots {
    shots: OneShots,
    arm: fn(Option<u64>),
}

impl PortOneShots {
    tairix_sync::const_fn! {
        /// None published yet, armed through `arm`: the port's write of an
        /// absolute deadline to the calling CPU's timer, or its disarm for
        /// none.
        #[must_use]
        pub fn new(arm: fn(Option<u64>)) -> Self {
            Self {
                shots: OneShots::new(),
                arm,
            }
        }
    }

    /// Publish `slots`, as [`OneShots::register`].
    ///
    /// # Errors
    ///
    /// What [`OneShots::register`] refuses.
    pub fn register(&self, slots: &'static [OneShot]) -> Result<usize, CpuSlotsError> {
        self.shots.register(slots)
    }

    /// Start `cpu`'s ticks, each quantum `interval_ticks` long.
    ///
    /// # Errors
    ///
    /// [`NoOneShot`] where `cpu` has no one-shot.
    pub fn start(&self, cpu: CpuId, interval_ticks: u64) -> Result<(), NoOneShot> {
        self.shots
            .get(cpu)
            .map(|shot| shot.start(interval_ticks))
            .ok_or(NoOneShot(cpu))
    }

    /// The quantum `cpu`'s ticks are each armed to, `0` before it started.
    #[must_use]
    pub fn interval_ticks(&self, cpu: CpuId) -> u64 {
        self.shots.get(cpu).map_or(0, OneShot::interval_ticks)
    }

    /// Record `cpu`'s quantum deadline, or clear it, and arm its timer to the
    /// deadline then owed; a no-op for a CPU with no one-shot.
    pub fn record_quantum(&self, cpu: CpuId, deadline: Option<u64>) {
        if let Some(shot) = self.shots.get(cpu) {
            (self.arm)(shot.set_quantum(deadline));
        }
    }

    /// Record `cpu`'s nearest blocking-wait deadline, or clear it, and arm
    /// its timer to the deadline then owed; a no-op for a CPU with no
    /// one-shot.
    pub fn record_wakeup(&self, cpu: CpuId, deadline: Option<u64>) {
        if let Some(shot) = self.shots.get(cpu) {
            (self.arm)(shot.set_wakeup(deadline));
        }
    }

    /// `cpu`'s recorded quantum and wakeup deadlines.
    #[must_use]
    pub fn deadlines(&self, cpu: CpuId) -> (Option<u64>, Option<u64>) {
        self.shots.get(cpu).map_or((None, None), OneShot::deadlines)
    }

    /// Consume what `cpu`'s timer firing at `now` satisfied and re-arm it to
    /// the deadline still owed, disarming it for a CPU with no one-shot, so
    /// the fired condition never stays asserted; answering whether the tick
    /// is the CPU's to dispatch, one fired before it started being no one's.
    pub fn fire(&self, cpu: CpuId, now: u64) -> bool {
        let shot = self.shots.get(cpu);
        (self.arm)(shot.and_then(|shot| shot.fired(now)));
        shot.is_some_and(OneShot::is_started)
    }
}

/// The earlier of two optional absolute monotonic-tick deadlines.
///
/// `None` means "no event of that kind pending". The result is the soonest
/// deadline either side carries, or `None` when neither does — exactly the
/// value the physical one-shot is armed to (`None` ⇒ disarm: a CPU with nothing to preempt to and no armed wakeup takes no
/// timer interrupt).
#[must_use]
pub const fn earliest(quantum: Option<u64>, wakeup: Option<u64>) -> Option<u64> {
    match (quantum, wakeup) {
        (Some(a), Some(b)) => Some(if a <= b { a } else { b }),
        (Some(a), None) => Some(a),
        (None, b) => b,
    }
}

/// Absolute counter ticks for an absolute monotonic-nanoseconds deadline
/// against a `hz` counter frequency (`deadline_ns * hz / NANOS_PER_SEC`).
///
/// Computed in 128-bit space and saturated to [`u64::MAX`] so no realistic
/// deadline overflows, and `hz == 0` is treated as `1` so a malformed
/// frequency cannot divide-by-zero. This is the
/// `set_wakeup` half of the conversion the monotonic clock performs in the
/// other direction (`ticks * NANOS_PER_SEC / hz`), kept on the same one frequency.
#[must_use]
pub const fn ns_to_ticks(deadline_ns: u64, hz: u64) -> u64 {
    let hz = if hz == 0 { 1 } else { hz };
    let ticks = (deadline_ns as u128 * hz as u128) / NANOS_PER_SEC as u128;
    if ticks > u64::MAX as u128 {
        u64::MAX
    } else {
        // The `> u64::MAX` guard above proves the value fits, so the
        // narrowing cast is lossless (the cast cannot
        // truncate on this branch).
        #[allow(clippy::cast_possible_truncation)]
        let narrowed = ticks as u64;
        narrowed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    std::thread_local! {
        static ARMED: core::cell::RefCell<std::vec::Vec<Option<u64>>> =
            const { core::cell::RefCell::new(std::vec::Vec::new()) };
    }

    /// The arm a port's timer write stands for: each request recorded on the
    /// test's own thread.
    fn recorded_arm(due: Option<u64>) {
        ARMED.with(|armed| armed.borrow_mut().push(due));
    }

    fn arms() -> std::vec::Vec<Option<u64>> {
        ARMED.with(|armed| core::mem::take(&mut *armed.borrow_mut()))
    }

    /// A port over `slots`, a test's own, published with nothing armed yet.
    fn published_port(slots: &'static [OneShot]) -> PortOneShots {
        let port = PortOneShots::new(recorded_arm);
        assert_eq!(port.register(slots), Ok(3));
        arms();
        port
    }

    #[test]
    fn deadlines_are_each_cpus_own_and_none_past_the_published() {
        static SLOTS: [OneShot; 3] = [const { OneShot::new() }; 3];
        let port = published_port(&SLOTS);
        port.record_quantum(1, Some(5_000));
        port.record_wakeup(1, Some(3_000));
        assert_eq!(port.deadlines(1), (Some(5_000), Some(3_000)));
        assert_eq!(port.deadlines(2), (None, None));
        assert_eq!(
            arms(),
            [Some(5_000), Some(3_000)],
            "armed to the earlier each time"
        );
        assert_eq!(port.start(2, 99), Ok(()));
        assert_eq!(port.interval_ticks(2), 99);
        port.record_quantum(3, Some(1));
        assert_eq!(
            (port.deadlines(3), port.interval_ticks(3)),
            ((None, None), 0)
        );
        assert_eq!(port.start(3, 99), Err(NoOneShot(3)), "past the published");
        assert!(arms().is_empty(), "nothing armed for a CPU past them");
        assert!(!port.fire(3, 1));
        assert_eq!(arms(), [None], "an unpublished CPU's timer disarmed");
    }

    #[test]
    fn a_fired_quantum_re_arms_a_still_pending_wakeup() {
        static SLOTS: [OneShot; 3] = [const { OneShot::new() }; 3];
        let port = published_port(&SLOTS);
        assert_eq!(port.start(0, 10), Ok(()));
        port.record_wakeup(0, Some(5_000));
        port.record_quantum(0, Some(1_000));
        arms();
        assert!(port.fire(0, 1_000), "a started CPU's tick is dispatched");
        assert_eq!(
            (arms(), port.deadlines(0)),
            (std::vec![Some(5_000)], (None, Some(5_000)))
        );
        // Fired past the wakeup: consumed with the quantum, the timer left
        // disarmed rather than re-armed to fire again at once.
        port.record_wakeup(0, Some(5_000));
        port.record_quantum(0, Some(1_000));
        arms();
        assert!(port.fire(0, 6_000));
        assert_eq!((arms(), port.deadlines(0)), (std::vec![None], (None, None)));
    }

    #[test]
    fn a_tick_before_its_cpu_started_is_dispatched_to_no_one() {
        static SLOTS: [OneShot; 3] = [const { OneShot::new() }; 3];
        let port = published_port(&SLOTS);
        port.record_quantum(1, Some(1_000));
        arms();
        assert!(!port.fire(1, 1_000));
        assert_eq!(arms(), [None]);
    }
    use tairix_abi::time::NANOS_PER_SEC_U64;

    #[test]
    fn a_one_shot_is_owed_the_earlier_of_its_deadlines() {
        let shot = OneShot::new();
        assert_eq!(shot.due(), None);
        assert_eq!(shot.set_quantum(Some(90)), Some(90));
        assert_eq!(shot.set_wakeup(Some(40)), Some(40));
        assert_eq!(shot.deadlines(), (Some(90), Some(40)));
        assert_eq!(shot.set_wakeup(None), Some(90));
        assert_eq!(shot.set_quantum(None), None);
    }

    #[test]
    fn a_fire_spends_the_quantum_and_only_an_elapsed_wakeup() {
        let shot = OneShot::new();
        shot.set_quantum(Some(50));
        shot.set_wakeup(Some(80));
        assert_eq!(shot.fired(60), Some(80));
        assert_eq!(shot.deadlines(), (None, Some(80)));
        shot.set_quantum(Some(100));
        assert_eq!(shot.fired(80), None);
        assert_eq!(shot.deadlines(), (None, None));
    }

    #[test]
    fn a_one_shot_takes_ticks_of_at_least_one_once_started() {
        let shot = OneShot::new();
        assert!(!shot.is_started());
        assert_eq!(shot.interval_ticks(), 0);
        shot.start(0);
        assert!(shot.is_started());
        assert_eq!(shot.interval_ticks(), 1);
        shot.start(250);
        assert_eq!(shot.interval_ticks(), 250);
    }

    #[test]
    fn one_shots_are_published_once_each_reset_and_bounded() {
        static SLOTS: [OneShot; 3] = [const { OneShot::new() }; 3];
        static LATE: [OneShot; 1] = [const { OneShot::new() }; 1];
        SLOTS[1].start(7);
        SLOTS[1].set_wakeup(Some(9));
        let shots = OneShots::new();
        assert!(shots.get(0).is_none());
        assert_eq!(shots.register(&SLOTS), Ok(3));
        assert_eq!(shots.register(&LATE), Err(CpuSlotsError::AlreadyPublished));
        let reset = shots.get(1).expect("published");
        assert!(!reset.is_started());
        assert_eq!(reset.deadlines(), (None, None));
        assert!(core::ptr::eq(reset, &raw const SLOTS[1]));
        assert!(shots.get(2).is_some());
        assert!(shots.get(3).is_none());
        assert!(shots.get(CpuId::MAX).is_none());
    }

    #[test]
    fn an_empty_publication_is_refused_and_leaves_one_to_come() {
        static SLOTS: [OneShot; 1] = [const { OneShot::new() }; 1];
        let shots = OneShots::new();
        assert_eq!(shots.register(&[]), Err(CpuSlotsError::Empty));
        assert_eq!(shots.register(&SLOTS), Ok(1));
    }

    #[test]
    fn no_two_cpus_share_a_cache_line() {
        assert_eq!(core::mem::size_of::<OneShot>(), 64);
        assert_eq!(core::mem::align_of::<OneShot>(), 64);
    }

    #[test]
    fn earliest_picks_the_soonest_pending_deadline() {
        assert_eq!(earliest(None, None), None);
        assert_eq!(earliest(Some(50), None), Some(50));
        assert_eq!(earliest(None, Some(70)), Some(70));
        // The quantum is sooner.
        assert_eq!(earliest(Some(40), Some(90)), Some(40));
        // The wakeup is sooner.
        assert_eq!(earliest(Some(90), Some(40)), Some(40));
        // A tie resolves to the same value either way.
        assert_eq!(earliest(Some(40), Some(40)), Some(40));
    }

    #[test]
    fn ns_to_ticks_converts_against_the_counter_frequency() {
        // 1 ms at 1 MHz is 1000 ticks.
        assert_eq!(ns_to_ticks(1_000_000, 1_000_000), 1_000);
        // 1 s at 24 MHz (a typical aarch64 CNTFRQ) is 24M ticks.
        assert_eq!(ns_to_ticks(NANOS_PER_SEC_U64, 24_000_000), 24_000_000);
        // A zero frequency cannot divide by zero: it is treated as 1 Hz,
        // so the result is small but the call never traps. The value is immaterial — a zero-frequency clock is a
        // malformed input the combiner never arms against in practice.
        assert_eq!(ns_to_ticks(NANOS_PER_SEC_U64, 0), 1);
        // A pathologically large deadline saturates rather than wrapping.
        assert_eq!(ns_to_ticks(u64::MAX, 1_000_000_000), u64::MAX);
    }
}
