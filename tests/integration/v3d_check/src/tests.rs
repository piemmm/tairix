//! The V3D's engine stepped on a thread of its own, as its `Run` steps it,
//! while gpucheck's work runs on the client's.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tairix_abi::time::{MonotonicClock, NANOS_PER_SEC_U64};
use tairix_abi::{ProcId, PROC_ID_LEN};
use tairix_drv_display_v3d::engine::{Engine, Record};
use tairix_drv_display_v3d::gpu_model::{Lent, Model};
use tairix_drv_display_v3d::platform::Platform;
use tairix_drvrt::Recorder;
use tairix_gpu::testing::Loopback;
use tairix_gpu::{Aspects, ClientRegion, Device, Format, FormatFeatures, FormatTable};
use tairix_gpucheck::{InPlace, Rendered, Size, Subject, Task};

/// The machine the V3D is opened on: a Pi 4's smallest.
const RAM: u64 = 1 << 30;

/// The steps a busy engine may take with nothing landing before it is held
/// never to settle: far past what the longest job takes.
const STALL_STEPS: u32 = 1 << 16;

/// A clock that moves only to pass every deadline once the engine's thread
/// ends.
#[derive(Default)]
pub(crate) struct Moved(AtomicU64);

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

/// A clock a second on at each reading: one of anything lasts long enough to time.
#[derive(Default)]
struct Seconds(AtomicU64);

impl MonotonicClock for Seconds {
    fn now_ns(&self) -> u64 {
        self.0.fetch_add(NANOS_PER_SEC_U64, Ordering::Relaxed)
    }
}

/// The engine's decisions, kept where the test reads them.
#[derive(Clone, Default)]
pub(crate) struct Kept(Arc<Mutex<Vec<Record>>>);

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
        while engine.step() {}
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

/// Ends the engine's thread when dropped, however the work it serves ended.
struct Stopping<'a>(&'a AtomicBool, &'a Model);

impl Drop for Stopping<'_> {
    fn drop(&mut self) {
        let Self(stop, model) = self;
        stop.store(true, Ordering::Release);
        model.nudge();
    }
}

/// What `work` leaves of the V3D over `model`, its engine stepped on a thread of its
/// own meanwhile and no rule of the hardware's broken.
pub(crate) fn on_the_v3d<T>(model: &Model, kept: &Kept, work: impl FnOnce(&Device) -> T) -> T {
    let clock = Arc::new(Moved::default());
    let (v3d, mut engine) = tairix_drv_display_v3d::open(
        model.clone(),
        kept.clone(),
        RAM,
        Arc::clone(&clock) as Arc<dyn MonotonicClock + Send + Sync>,
    )
    .expect("the GPU opens");
    let stop = AtomicBool::new(false);
    let left = std::thread::scope(|scope| {
        scope.spawn(|| drive(&mut engine, model, &clock, &stop));
        let _stopping = Stopping(&stop, model);
        work(&v3d)
    });
    // First: a rule broken says why a picture differs.
    assert_eq!(model.breaches(), []);
    left
}

#[test]
fn gpucheck_s_work_on_the_v3d_s_model_agrees_with_the_software_device() {
    let (model, kept) = (Model::new(), Kept::default());
    let (expected, answered, formats) = on_the_v3d(&model, &kept, |v3d| {
        let width = tairix_gpucheck::reference_width(v3d.info());
        let reference = tairix_gpucheck::reference(width, Arc::new(Moved::default()))
            .expect("the software device");
        let expected = tairix_gpucheck::work(&reference).expect("the software device's work");
        let formats = v3d.info().formats.clone();
        (expected, tairix_gpucheck::work(v3d), formats)
    });
    {
        let records = kept.0.lock().expect("the records");
        assert!(
            matches!(records[..], [Record::Clocked { .. }]),
            "{records:?}"
        );
    }
    let answered = answered.unwrap_or_else(|refused| panic!("the V3D refused {refused}"));
    let differences = tairix_gpucheck::compare(&answered, &expected);
    let differences: Vec<String> = differences.iter().map(ToString::to_string).collect();
    assert_eq!(differences, Vec::<String>::new());
    // What the V3D states nothing of: 64-bit numbers.
    assert_eq!(
        tairix_gpucheck::unheld(&answered),
        ["the corpus's wide numbers"]
    );
    let images = answered.images.as_ref().expect("the image work held");
    let sampled: Vec<Format> = Format::ALL
        .iter()
        .copied()
        .filter(|&format| formats.get(format).contains(FormatFeatures::SAMPLED))
        .collect();
    let fetched: Vec<Format> = images.fetched.iter().map(|&(format, _)| format).collect();
    assert_eq!(fetched, sampled, "every format the V3D samples fetched");
    let compared: Vec<Format> = images.compared.iter().map(|&(format, _)| format).collect();
    let depths: Vec<Format> = sampled
        .into_iter()
        .filter(|format| format.aspects().contains(Aspects::DEPTH))
        .collect();
    assert_eq!(compared, depths, "every depth the V3D samples compared");
    assert_eq!(
        depths,
        [
            Format::Depth16Unorm,
            Format::Depth32Float,
            Format::Depth24PlusStencil8
        ]
    );
    let filtered: Vec<Format> = images.filtered.iter().map(|&(format, _)| format).collect();
    assert_eq!(filtered, [Format::Rgba8Unorm, Format::Rgba16Float]);
    drawn_as_stated(
        answered.render.as_ref().expect("the render work held"),
        &formats,
    );
    // What only pictures of many tiles and thousands of cells ask of it, and
    // what a Pi 4 may do once a program has written depths.
    let counts = model.counts();
    assert!(counts.overflows > 0, "a binner never short of memory");
    assert!(counts.early_draws > 0, "no early depth");
    assert!(counts.spared > 0, "no quad hidden before it is shaded");
    assert!(counts.untested > 0, "no fragments run before their tests");
}

/// What `gpucheck --time` asks the V3D runs whole, over pictures a few supertiles
/// across.
#[test]
fn the_v3d_s_model_is_timed_at_everything() {
    let size = Size {
        picture: (160, 96),
        memory: 64 << 10,
    };
    let mut told = Vec::new();
    let untimed = on_the_v3d(&Model::new(), &Kept::default(), |v3d| {
        let clock = Seconds::default();
        tairix_gpucheck::time(v3d, &clock, size, |timed| told.push(timed.task))
    });
    assert_eq!(untimed, Ok(Vec::new()));
    assert_eq!(told, Task::ALL);
}

/// Every format the V3D states as a target or a depth is drawn into in each
/// way `formats` states, and every effect's picture made; that every one called
/// by a name of its own is, [`tairix_gpucheck::unheld`] says.
fn drawn_as_stated(render: &Rendered, formats: &FormatTable) {
    let made = |of: Subject| render.pictures.iter().any(|picture| picture.of == of);
    for format in Format::ALL {
        let states = |features| formats.get(format).contains(features);
        for samples in [1, 4] {
            for (of, feature) in [
                (
                    Subject::Drawn(format, samples),
                    FormatFeatures::COLOR_ATTACHMENT,
                ),
                (Subject::Blended(format, samples), FormatFeatures::BLENDED),
                (
                    Subject::Tested(format, samples),
                    FormatFeatures::DEPTH_STENCIL,
                ),
            ] {
                assert_eq!(made(of), states(feature), "{of}");
            }
        }
        for (of, feature) in [
            (Subject::Averaged(format), FormatFeatures::RESOLVED),
            (Subject::Offset(format), FormatFeatures::DEPTH_STENCIL),
        ] {
            assert_eq!(made(of), states(feature), "{of}");
        }
    }
    let count = |of: fn(&Subject) -> bool| {
        let subjects = render.pictures.iter().map(|picture| picture.of);
        subjects.filter(of).count()
    };
    let effects = 5 + 7;
    assert_eq!(count(|of| matches!(of, Subject::Beside(..))), effects);
    assert_eq!(count(|of| matches!(of, Subject::Stage(..))), effects);
    // Halves and integers of each sign, in targets of 16 bits and of 32.
    assert_eq!(count(|of| matches!(of, Subject::Narrow(..))), 6);
}

/// What the V3D writes into its client's own memory arrives as the client reads
/// it, through its driver's channel as on the board: past the client's caches,
/// which hold a stripe of what was there before.
#[test]
fn gpucheck_s_copies_into_its_own_memory_arrive_from_the_v3d_s_model() {
    const CLIENT: u8 = 1;
    let model = Model::new();
    let mut engine = None;
    let served = Loopback::over(|clock, _| {
        let opened = tairix_drv_display_v3d::open(model.clone(), Kept::default(), RAM, clock);
        let (v3d, made) = opened.expect("the GPU opens");
        engine = Some(made);
        Ok(v3d)
    })
    .expect("served");
    let mut engine = engine.expect("made with the device");
    let raises = model.clone();
    served.while_waiting(move || {
        let mut moved = false;
        while engine.step() {
            moved = true;
        }
        moved | raises.deliver() | (engine.serves_interrupt() && raises.raised())
    });
    let client = served.connect(CLIENT, 1 << 20).expect("connected");
    let region = |len| {
        let name = ClientRegion {
            client: ProcId::from_raw([CLIENT; PROC_ID_LEN]),
            grant: served.grant(CLIENT, len),
        };
        model.share(name, len);
        Some(Lent::new(&model, name, len))
    };
    let found = tairix_gpucheck::in_place(&client, region);
    assert_eq!(model.breaches(), []);
    assert_eq!(found, Ok(InPlace::Right));
}

#[test]
fn gpucheck_s_shapes_reach_every_tiling_the_v3d_lays_out() {
    use tairix_drv_display_v3d::cl::MemoryFormat::{
        LinearTile, Raster, UbLinearOne, UbLinearTwo, Uif, UifXor,
    };
    use tairix_drv_display_v3d::layout::{ImageLayout, Shape, TexelBytes};
    let mut seen = Vec::new();
    for desc in tairix_gpucheck::SHAPES {
        let bytes = desc
            .format
            .copy_bytes(Aspects::COLOR)
            .expect("a colour texel");
        let texel = TexelBytes::new(bytes).expect("a size the TMU tiles");
        let layout = ImageLayout::new(Shape {
            texel,
            dimension: desc.dimension,
            extent: desc.extent,
            levels: desc.mip_levels,
            layers: desc.array_layers,
            multisampled: false,
        })
        .expect("laid out");
        let (_, utile_height) = texel.utile();
        for level in layout.levels() {
            let one_utile_tall = level.height <= utile_height;
            seen.push((bytes, level.tiling, level.column_pad > 0, one_utile_tall));
        }
    }
    let reached = |wanted: &dyn Fn(&(u32, _, bool, bool)) -> bool| seen.iter().any(wanted);
    for bytes in [1, 2, 4, 8, 16] {
        for tiling in [LinearTile, UbLinearOne, UbLinearTwo, Uif] {
            assert!(
                reached(&|&(each, laid, _, _)| each == bytes && laid == tiling),
                "{tiling:?} of {bytes}-byte texels"
            );
        }
    }
    assert!(
        reached(&|&(_, laid, _, _)| laid == UifXor),
        "UIF with the XOR swizzle"
    );
    assert!(
        reached(&|&(_, laid, padded, _)| laid == Uif && padded),
        "UIF with its columns padded"
    );
    assert!(reached(&|&(_, laid, _, _)| laid == Raster), "rows");
    for tall in [true, false] {
        assert!(
            reached(&|&(_, laid, _, one)| laid == LinearTile && one == tall),
            "linear tiles, one utile tall: {tall}"
        );
    }
}
