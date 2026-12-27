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
//! > exactly once, the driver is live again once told, and the line still
//! > comes back.
//!
//! > A fire landing while the service settles the line is judged by its own
//! > instant: the driver is never silenced for a fire it has had no time to
//! > take.
//!
//! > A service going idle as its driver comes back for a fire brings the line
//! > back: neither holds it once both have stored where they stand.
//!
//! > A fire another device raised, answered for a driver by the deferred wake
//! > as the service takes it, brings the line back with the driver away.
//!
//! > A driver letting the line go as the deferred wake asks its device brings
//! > the line back, whichever saw the device serviced.
//!
//! > A device raising the line as it is let go of is never lost: its driver
//! > has the fire to take, or the line is unmasked for it to fire again.
//!
//! > A storm answered by two deferred wakes at once, a fire landing meanwhile,
//! > is charged to the devices sharing the line once.

#![cfg(loom)]

use loom::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use loom::sync::Arc;
use loom::thread;

use tairix_kernel_irq::{
    BindOutcome, FireOutcome, Gate, IrqController, IrqTable, MaskError, MemberState,
    MonotonicClock, Sharer, SharerKeeper, Silence, Trigger, WaitStep, SHARE_HOLD_NS,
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

/// The line at its controller: masked by a fire, and how often it was
/// unmasked.
#[derive(Default)]
struct Rearms {
    count: AtomicU32,
    unmasked: AtomicBool,
}

impl Rearms {
    fn count(&self) -> u32 {
        self.count.load(Ordering::SeqCst)
    }
}

impl IrqController for Rearms {
    fn mask(&self, _line: u32) -> Result<(), MaskError> {
        self.unmasked.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn rearm(&self, _line: u32) -> Result<(), MaskError> {
        self.unmasked.store(true, Ordering::SeqCst);
        self.count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// The driver's device: whether it is raising the line, and how often its
/// gate was shut, which stops it.
#[derive(Default)]
struct Device {
    raised: AtomicBool,
    shuts: AtomicU32,
}

struct DeviceGate(Arc<Device>);

impl Gate for DeviceGate {
    fn raised(&self) -> bool {
        self.0.raised.load(Ordering::SeqCst)
    }

    fn shut(&self) {
        self.0.raised.store(false, Ordering::SeqCst);
        self.0.shuts.fetch_add(1, Ordering::SeqCst);
    }
}

/// `LINE`, bound by a kernel service with `NODE`'s driver sharing it and
/// fired once, the driver's device raising it or not: the table, the
/// service's and the driver's bindings, and the device.
fn fired_share(raised: bool) -> (Arc<IrqTable>, BindOutcome, BindOutcome, Arc<Device>) {
    NOW.store(FIRST_FIRE, Ordering::SeqCst);
    let table = Arc::new(IrqTable::new(7));
    table.set_clock(&CLOCK).expect("one clock");
    let device = Arc::new(Device::default());
    device.raised.store(raised, Ordering::SeqCst);
    let sharer = Sharer::new(NODE, Box::new(DeviceGate(device.clone())));
    let service = table
        .bind_kernel(LINE, Some(Trigger::Level), SERVICE, vec![sharer])
        .expect("the service binds");
    let driver = table
        .bind_wired(LINE, Trigger::Level, DRIVER, NODE)
        .expect("the driver shares");
    let _ = table.fire(LINE, &Rearms::default());
    (table, service, driver, device)
}

/// Counts the storms charged to the driver's device, which it is never to be
/// ended for.
#[derive(Default)]
struct Charges(AtomicU32);

impl SharerKeeper for Charges {
    fn silenced(&self, _silence: Silence) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }

    fn driven(&self, _node: u32) -> bool {
        true
    }

    fn admissions(&self) -> u64 {
        1
    }

    fn end_driver(&self, node: u32, _line: u32) {
        panic!("ended the driver of node {node}");
    }
}

/// The deferred wake, waking nobody: how many storms it charged.
fn deliver(table: &IrqTable, ctl: &Rearms) -> u32 {
    let charges = Charges::default();
    table.deliver(ctl, &charges, &mut |_| {});
    charges.0.load(Ordering::SeqCst)
}

/// Ready the service's binding for a park at `now`: how many devices it
/// silenced.
fn settle(table: &IrqTable, service: &BindOutcome, now: u64, ctl: &Rearms) -> usize {
    table
        .settle_shared(service.handle, SERVICE, Some(now), ctl)
        .expect("the service's binding")
        .silences
        .len()
}

/// Take what the driver is owed until nothing is left: how many silences it
/// was told.
fn drain_driver(table: &IrqTable, driver: &BindOutcome) -> usize {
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
        let (table, service, driver, _) = fired_share(true);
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
        assert!(ctl.count() >= 1, "the line never came back");
    });
}

#[test]
fn a_silence_racing_its_driver_is_told_once_and_the_line_comes_back() {
    loom::model(|| {
        let (table, service, driver, device) = fired_share(true);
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
        let silenced = settle(&table, &service, FIRST_FIRE + SHARE_HOLD_NS, &ctl);
        let step = peer.join().expect("joins");
        assert!(ctl.count() >= 1, "the line never came back");

        let told = usize::from(step == WaitStep::Silenced) + drain_driver(&table, &driver);
        assert_eq!(told, silenced, "each silence is told exactly once");
        assert_eq!(device.shuts.load(Ordering::SeqCst) as usize, silenced);
        assert_eq!(
            table.member_state(driver.handle, DRIVER),
            Some(MemberState::Live { line: LINE }),
            "told, the driver is live again"
        );
    });
}

#[test]
fn a_fire_landing_as_the_service_settles_is_judged_by_its_own_instant() {
    loom::model(|| {
        let (table, service, driver, _) = fired_share(true);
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
        let silenced = settle(&table, &service, now, &ctl);
        device.join().expect("joins");
        assert_eq!(silenced, 0, "silenced for a fire it had no time to take");
    });
}

#[test]
fn a_service_going_idle_as_its_driver_comes_back_brings_the_line_back() {
    loom::model(|| {
        let (table, service, driver, _) = fired_share(true);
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
        assert!(ctl.count() >= 1, "the line never came back");
    });
}

#[test]
fn a_fire_another_device_raised_brings_the_line_back_with_the_driver_away() {
    loom::model(|| {
        let (table, service, driver, _) = fired_share(false);
        let ctl = Arc::new(Rearms::default());
        let wake = {
            let (table, ctl) = (table.clone(), ctl.clone());
            thread::spawn(move || deliver(&table, &ctl))
        };
        assert_eq!(
            table.try_wait_step(service.handle, SERVICE, 0, u64::MAX),
            WaitStep::Ready
        );
        let _ = table.rearm(service.handle, SERVICE, &*ctl);
        assert_eq!(wake.join().expect("joins"), 0, "no storm");
        assert!(ctl.count() >= 1, "the line never came back");
        assert!(
            !table.ready_for(driver.handle),
            "the driver was left a fire that is not its own"
        );
    });
}

#[test]
fn a_driver_letting_go_as_its_device_is_asked_brings_the_line_back() {
    loom::model(|| {
        let (table, service, driver, device) = fired_share(true);
        assert_eq!(
            table.try_wait_step(service.handle, SERVICE, 0, u64::MAX),
            WaitStep::Ready
        );
        let ctl = Arc::new(Rearms::default());
        let _ = table.rearm(service.handle, SERVICE, &*ctl);
        let wake = {
            let (table, ctl) = (table.clone(), ctl.clone());
            thread::spawn(move || deliver(&table, &ctl))
        };
        device.raised.store(false, Ordering::SeqCst);
        let _ = table.serviced(driver.handle, DRIVER, &*ctl);
        assert_eq!(wake.join().expect("joins"), 0, "no storm");
        assert!(ctl.count() >= 1, "the line never came back");
        assert!(!table.ready_for(driver.handle));
    });
}

#[test]
fn a_raise_landing_as_the_line_is_let_go_of_is_never_lost() {
    loom::model(|| {
        let (table, service, driver, device) = fired_share(false);
        assert_eq!(
            table.try_wait_step(service.handle, SERVICE, 0, u64::MAX),
            WaitStep::Ready
        );
        let ctl = Arc::new(Rearms::default());
        let _ = table.rearm(service.handle, SERVICE, &*ctl);
        let wake = {
            let (table, ctl) = (table.clone(), ctl.clone());
            thread::spawn(move || deliver(&table, &ctl))
        };
        // A level reaches the controller only where the line is unmasked.
        device.raised.store(true, Ordering::SeqCst);
        if ctl.unmasked.load(Ordering::SeqCst) {
            let _ = table.fire(LINE, &*ctl);
        }
        assert_eq!(wake.join().expect("joins"), 0, "no storm");
        assert!(
            table.ready_for(driver.handle) || ctl.unmasked.load(Ordering::SeqCst),
            "its driver has no fire to take, and the line stays masked"
        );
    });
}

/// Two deferred wakes whole are too many steps to interleave exhaustively, so
/// no run takes the CPU from a thread more than three times.
#[test]
fn a_storm_answered_by_two_deferred_wakes_at_once_is_charged_once() {
    let mut model = loom::model::Builder::new();
    model.preemption_bound = Some(3);
    model.check(|| {
        let (table, _, _, device) = fired_share(true);
        let ctl = Arc::new(Rearms::default());
        let _ = table.fire(LINE, &*ctl);
        assert_eq!(table.fire(LINE, &*ctl), Ok(FireOutcome::Charged));
        let wake = {
            let (table, ctl) = (table.clone(), ctl.clone());
            thread::spawn(move || deliver(&table, &ctl))
        };
        let _ = table.fire(LINE, &*ctl);
        let charged = deliver(&table, &ctl);
        let charged = charged + wake.join().expect("joins") + deliver(&table, &ctl);
        assert_eq!(charged, 1);
        assert_eq!(device.shuts.load(Ordering::SeqCst), 1);
    });
}
