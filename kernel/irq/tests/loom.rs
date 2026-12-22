//! Loom models of a line a kernel service shares with a driver, run by
//! `cargo xtask loom`.
//!
//! The invariants under test are:
//!
//! > Two sharers coming back for the next fire at once bring the line back:
//! > each stores that it is armed before it reads the other, so at least one
//! > sees both.
//!
//! > A silence racing its driver's take of the fire is told to the driver
//! > exactly once, the driver is counted live again once told, and the line
//! > still comes back.
//!
//! > A fire landing while the service settles the line is judged by its own
//! > instant: the driver is never silenced for a fire it has had no time to
//! > take.
//!
//! > A service going idle as its driver comes back for a fire brings the line
//! > back: neither holds it once both have stored where they stand.

#![cfg(loom)]

use loom::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use loom::sync::Arc;
use loom::thread;

use tairix_abi::ProcId;
use tairix_kernel_irq::{
    BindOutcome, IrqController, IrqTable, MaskError, MonotonicClock, Quiesce, Settled, Sharer,
    SharerAction, WaitStep, SHARE_HOLD_NS,
};
use tairix_kernel_sec::ProcessId;

const LINE: u32 = 3;
const NODE: u32 = 9;
const SERVICE: ProcessId = ProcessId(0x5b6);
const DRIVER: ProcessId = ProcessId(0x1_0000);
const FIRST_FIRE: u64 = 1_000;

// The monotonic clock's reading, which a model steps between fires.
loom::lazy_static! {
    static ref NOW: AtomicU64 = AtomicU64::new(FIRST_FIRE);
}

struct Clock;

impl MonotonicClock for Clock {
    fn now_ns(&self) -> u64 {
        NOW.load(Ordering::SeqCst)
    }
}

static CLOCK: Clock = Clock;

/// Counts the line's re-arms; masking is a no-op.
#[derive(Default)]
struct Rearms(AtomicU32);

impl IrqController for Rearms {
    fn mask(&self, _line: u32) -> Result<(), MaskError> {
        Ok(())
    }

    fn rearm(&self, _line: u32) -> Result<(), MaskError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// Counts the writes that silence the driver's device.
struct Quiet(Arc<AtomicU32>);

impl Quiesce for Quiet {
    fn apply(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// `LINE`, bound by a kernel service with `NODE`'s driver sharing it and
/// fired once: the table, the service's and the driver's bindings, and the
/// count of quiesce writes.
fn fired_share() -> (Arc<IrqTable>, BindOutcome, BindOutcome, Arc<AtomicU32>) {
    NOW.store(FIRST_FIRE, Ordering::SeqCst);
    let table = Arc::new(IrqTable::new(7));
    table.set_clock(&CLOCK).expect("one clock");
    let writes = Arc::new(AtomicU32::new(0));
    let sharer = Sharer {
        node: NODE,
        quiesce: Box::new(Quiet(writes.clone())),
    };
    let service = table
        .bind_kernel(LINE, SERVICE, vec![sharer])
        .expect("the service binds");
    let driver = table
        .bind_wired(LINE, DRIVER, ProcId::from_raw([7; 16]), NODE)
        .expect("the driver shares");
    let _ = table.fire(LINE, &Rearms::default());
    (table, service, driver, writes)
}

/// Ready the service's binding for a park at `now`: what it did, and the
/// silences it reported.
fn settle(table: &IrqTable, service: &BindOutcome, now: u64, ctl: &Rearms) -> (Settled, u32) {
    let mut silences = 0;
    let settled = table
        .settle_shared(service.handle, SERVICE, Some(now), ctl, &mut |action| {
            if matches!(action, SharerAction::Silenced { .. }) {
                silences += 1;
            }
        })
        .expect("the service's binding");
    (settled, silences)
}

/// Take what the driver is owed until nothing is left: how many silences it
/// was told.
fn drain_driver(table: &IrqTable, driver: &BindOutcome) -> u32 {
    let mut told = 0;
    for _ in 0..4 {
        match table.try_wait_step(driver.handle, DRIVER, 0, 0) {
            WaitStep::Silenced => told += 1,
            WaitStep::Ready => {}
            _ => return told,
        }
    }
    panic!("the driver kept being owed news");
}

#[test]
fn two_sharers_coming_back_at_once_bring_the_line_back() {
    loom::model(|| {
        let (table, service, driver, _) = fired_share();
        let ctl = Arc::new(Rearms::default());
        let peer = {
            let (table, ctl) = (table.clone(), ctl.clone());
            thread::spawn(move || {
                assert_eq!(
                    table.try_wait_step(driver.handle, DRIVER, 0, u64::MAX),
                    WaitStep::Ready
                );
                let _ = table.rearm(driver.handle, DRIVER, &*ctl);
            })
        };
        assert_eq!(
            table.try_wait_step(service.handle, SERVICE, 0, u64::MAX),
            WaitStep::Ready
        );
        let _ = table.rearm(service.handle, SERVICE, &*ctl);
        peer.join().expect("joins");
        assert!(
            ctl.0.load(Ordering::SeqCst) >= 1,
            "the line never came back"
        );
    });
}

#[test]
fn a_silence_racing_its_driver_is_told_once_and_the_line_comes_back() {
    loom::model(|| {
        let (table, service, driver, writes) = fired_share();
        assert_eq!(
            table.try_wait_step(service.handle, SERVICE, 0, u64::MAX),
            WaitStep::Ready
        );
        let ctl = Arc::new(Rearms::default());
        let peer = {
            let (table, ctl) = (table.clone(), ctl.clone());
            thread::spawn(move || {
                let step = table.try_wait_step(driver.handle, DRIVER, 0, u64::MAX);
                if step == WaitStep::Ready {
                    let _ = table.rearm(driver.handle, DRIVER, &*ctl);
                }
                step
            })
        };
        let (settled, silenced) = settle(&table, &service, FIRST_FIRE + SHARE_HOLD_NS, &ctl);
        assert_eq!(settled.silenced, silenced > 0);
        let step = peer.join().expect("joins");
        assert!(
            ctl.0.load(Ordering::SeqCst) >= 1,
            "the line never came back"
        );

        let told = u32::from(step == WaitStep::Silenced) + drain_driver(&table, &driver);
        assert_eq!(told, silenced, "each silence is told exactly once");
        assert_eq!(writes.load(Ordering::SeqCst), silenced);
        assert_eq!(
            table.sharer_counts(LINE),
            (1, 0),
            "told, the driver is unsilenced"
        );
    });
}

#[test]
fn a_fire_landing_as_the_service_settles_is_judged_by_its_own_instant() {
    loom::model(|| {
        let (table, service, driver, _) = fired_share();
        let ctl = Arc::new(Rearms::default());
        for (handle, owner) in [(service.handle, SERVICE), (driver.handle, DRIVER)] {
            assert_eq!(
                table.try_wait_step(handle, owner, 0, u64::MAX),
                WaitStep::Ready
            );
            let _ = table.rearm(handle, owner, &*ctl);
        }
        let now = FIRST_FIRE + SHARE_HOLD_NS;
        NOW.store(now, Ordering::SeqCst);
        let device = {
            let (table, ctl) = (table.clone(), ctl.clone());
            thread::spawn(move || {
                let _ = table.fire(LINE, &*ctl);
            })
        };
        let (settled, silences) = settle(&table, &service, now, &ctl);
        device.join().expect("joins");
        assert!(
            !settled.silenced && silences == 0,
            "silenced for a fire it had no time to take"
        );
    });
}

#[test]
fn a_service_going_idle_as_its_driver_comes_back_brings_the_line_back() {
    loom::model(|| {
        let (table, service, driver, _) = fired_share();
        assert_eq!(
            table.try_wait_step(service.handle, SERVICE, 0, u64::MAX),
            WaitStep::Ready
        );
        let ctl = Arc::new(Rearms::default());
        let peer = {
            let (table, ctl) = (table.clone(), ctl.clone());
            thread::spawn(move || {
                assert_eq!(
                    table.try_wait_step(driver.handle, DRIVER, 0, u64::MAX),
                    WaitStep::Ready
                );
                let _ = table.rearm(driver.handle, DRIVER, &*ctl);
            })
        };
        let _ = table.idle(service.handle, SERVICE, &*ctl);
        peer.join().expect("joins");
        assert!(
            ctl.0.load(Ordering::SeqCst) >= 1,
            "the line never came back"
        );
    });
}
