//! The V3D's engine stepped on a thread of its own, as its `Run` steps it,
//! while gpucheck's work runs on the client's.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tairix_abi::time::MonotonicClock;
use tairix_drv_display_v3d::engine::{Engine, Record};
use tairix_drv_display_v3d::gpu_model::Model;
use tairix_drv_display_v3d::platform::Platform;
use tairix_drvrt::Recorder;

/// The machine the V3D is opened on: a Pi 4's smallest.
const RAM: u64 = 1 << 30;

/// The steps a busy engine may take with nothing landing before it is held
/// never to settle: far past what the longest job takes.
const STALL_STEPS: u32 = 1 << 16;

/// A clock that moves only to pass every deadline once the engine's thread
/// ends.
#[derive(Default)]
struct Moved(AtomicU64);

impl MonotonicClock for Moved {
    fn now_ns(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }
}

/// Passes every deadline on the clock when dropped: the engine's thread ended,
/// however it ended, leaves no work waiting on it.
struct Passing<'a>(&'a Moved);

impl Drop for Passing<'_> {
    fn drop(&mut self) {
        let Moved(now) = self.0;
        now.store(u64::MAX / 2, Ordering::Release);
    }
}

/// The engine's decisions, kept where the test reads them.
#[derive(Clone, Default)]
struct Kept(Arc<Mutex<Vec<Record>>>);

impl Recorder<Record> for Kept {
    fn record(&mut self, record: Record) {
        self.0.lock().expect("the records").push(record);
    }
}

/// Step `engine` until `stop`, landing what the GPU raised between steps,
/// parked on the backend's nudge while the GPU has neither work nor an
/// answer, and stopping early once it is busy with nothing landing. However
/// it stops, it passes every deadline on `clock`, so the work waiting on it
/// ends rather than hangs.
fn drive(engine: &mut Engine<Model, Kept>, model: &Model, clock: &Moved, stop: &AtomicBool) {
    let _passing = Passing(clock);
    let (mut nudges, mut stalled) = (0, 0);
    while !stop.load(Ordering::Acquire) {
        engine.step();
        let landed = model.deliver();
        if landed || engine.serves_interrupt() && model.raised() {
            stalled = 0;
        } else if engine.busy() {
            stalled += 1;
            if stalled == STALL_STEPS {
                return;
            }
        } else {
            nudges = model.await_nudge(nudges);
        }
    }
}

#[test]
fn gpucheck_s_work_on_the_v3d_s_model_agrees_with_the_software_device() {
    let reference =
        tairix_gpucheck::reference(Arc::new(Moved::default())).expect("the software device");
    let expected = tairix_gpucheck::work(&reference).expect("the software device's work");
    let (model, kept, clock) = (Model::new(), Kept::default(), Arc::new(Moved::default()));
    let (v3d, mut engine) = tairix_drv_display_v3d::open(
        model.clone(),
        kept.clone(),
        RAM,
        Arc::clone(&clock) as Arc<dyn MonotonicClock + Send + Sync>,
    )
    .expect("the GPU opens");
    let stop = AtomicBool::new(false);
    let answered = std::thread::scope(|scope| {
        scope.spawn(|| drive(&mut engine, &model, &clock, &stop));
        let answered = tairix_gpucheck::work(&v3d);
        stop.store(true, Ordering::Release);
        model.nudge();
        answered
    });
    let answered = answered.unwrap_or_else(|refused| panic!("the V3D refused {refused}"));
    assert_eq!(
        tairix_gpucheck::compare(&answered, &expected).map_err(|differs| differs.to_string()),
        Ok(())
    );
    // What the V3D states nothing of: image formats, a family that draws,
    // 64-bit and 16-bit numbers, and subgroups.
    assert!(answered.images.is_none() && answered.render.is_none());
    let unheld: Vec<&str> = answered
        .corpus
        .iter()
        .filter(|ran| ran.left.is_none())
        .map(|ran| ran.family)
        .collect();
    assert_eq!(
        unheld,
        [
            "the corpus's wide numbers",
            "the corpus's narrow numbers",
            "the corpus's subgroups",
            "the corpus's images",
            "the corpus's fragment stage",
        ]
    );
    assert_eq!(model.breaches(), []);
    assert_eq!(*kept.0.lock().expect("the records"), []);
}
