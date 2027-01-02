//! Frames are timed alone and then one after another, over the journey itself.

use alloc::string::ToString;
use alloc::sync::Arc;

use tairix_gpu::testing::{software, Manual};
use tairix_gpu::{ContextDesc, Format};
use tairix_parallel::{Serial, Threaded};

use super::*;
use crate::scene::Fineness;

const MS: u64 = tairix_abi::time::NANOS_PER_MILLI;
/// Frames small enough to be drawn at once by software.
const SMALL: (u32, u32) = (48, 27);

const RUNNER: Threaded = Threaded::new(4);

#[test]
fn a_stretch_is_timed_alone_and_in_a_row() {
    let coarse = Fineness {
        land: 64,
        sea: crate::sea::LEAST_SIDE,
        grain: 16,
    };
    let (scene, stock) = Scene::new(coarse, &RUNNER, &mut |_| ()).expect("a scene");
    let device = software(1 << 31, Arc::new(RUNNER), None).expect("a device");
    let context = device.create_context(&ContextDesc::default());
    let context = Arc::new(context.expect("a context"));
    let engine = Engine::new((&device, &context), Format::Bgra8Unorm, &stock);
    let mut engine = engine.expect("an engine");
    engine.fit(engine.passes().targets(SMALL).expect("images"));
    let canvas = engine.passes().canvas(SMALL).expect("a canvas");
    // Each reading comes a tenth of a second after the last.
    let clock = Manual::stepping(100 * MS);
    let timer = Timer {
        scene: &scene,
        runner: &RUNNER,
        clock: &clock,
    };
    let onto = (canvas.view(), SMALL);
    let timing = timer
        .stretch(&mut engine, onto, STRETCHES[0])
        .expect("timed");
    let one = Spread {
        middle: 100 * MS,
        longest: 100 * MS,
    };
    assert_eq!([timing.worked, timing.handed, timing.device], [one; 3]);
    assert!(timing.drawn.0 >= 5 && timing.drawn.1 > 0, "{timing:?}");
    assert!(timing.triangles > 1000);
    assert_eq!(timer.working(SMALL, STRETCHES[0], &Serial), Ok(one));

    let parts = timer.parts(&mut engine, onto, STRETCHES[0]).expect("timed");
    // By this clock a frame takes as long whatever it is drawn by, so the first part has it
    // all; and after them frames are drawn whole again.
    let told = parts.map(|(part, _)| part);
    assert_eq!(told, Part::ALL);
    assert_eq!(parts[0].1, 100 * MS);
    assert!(parts[1..].iter().all(|&(_, ns)| ns == 0), "{parts:?}");
    let again = timer
        .stretch(&mut engine, onto, STRETCHES[0])
        .expect("timed");
    assert_eq!(again.triangles, timing.triangles);
}

#[test]
fn a_timing_reads_as_one_line() {
    let timing = Timing {
        size: (1280, 720),
        stretch: STRETCHES[0],
        drawn: (60, 1_500_000_000),
        worked: Spread {
            middle: 9_870_000,
            longest: 12_000_000,
        },
        handed: Spread {
            middle: 3_110_000,
            longest: 4_000_000,
        },
        device: Spread {
            middle: 22_010_000,
            longest: 25_990_000,
        },
        triangles: 203_456,
    };
    assert_eq!(
        timing.to_string(),
        "1280x720 the cove by day: 40.0 frames a second, GPU 22.0 (26.0), CPU 9.9 (12.0) and \
         3.1 (4.0) to hand over, 203456 triangles"
    );
}

#[test]
fn a_rate_is_of_frames_by_time_and_of_none_nought() {
    assert_eq!(
        Rate::of((119, 2_000_000_000)).to_string(),
        "59.5 frames a second"
    );
    assert_eq!(Rate::of((0, 0)).to_string(), "0.0 frames a second");
}
