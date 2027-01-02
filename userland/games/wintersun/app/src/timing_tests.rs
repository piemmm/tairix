//! Each engine is timed over frames of its own, and a scene that cannot be drawn as it is
//! to look is not timed.

use alloc::string::ToString;
use alloc::sync::Arc;

use tairix_gpu::testing::{software, Manual};
use tairix_gpu::{ContextDesc, Format};
use tairix_parallel::Threaded;
use tairix_reclaim::Unpressured;
use tairix_wintersun_figure::motion::Set;

use super::*;
use crate::reference::cache;

const RUNNER: Threaded = Threaded::new(4);
const MS: u64 = tairix_abi::time::NANOS_PER_MILLI;
/// Frames small enough to be drawn at once.
const SMALL: (u32, u32) = (96, 54);

/// `timed` with the reference scene, its tiles kept in `tiles` and its time read from
/// `clock`.
fn with<T>(
    (tiles, clock): (&mut MaterialCache, &dyn MonotonicClock),
    timed: impl FnOnce(&mut Timer<'_>) -> T,
) -> T {
    let mut world = World::generate(&RUNNER).expect("the reference realm generates");
    let set = Set::new().expect("the shipped set");
    let clips = set.clips().expect("the shipped clips");
    timed(&mut Timer {
        world: &mut world,
        clips: &clips,
        tiles,
        runner: &RUNNER,
        clock,
    })
}

/// An engine on a software device with room for any of these frames.
fn engine() -> Engine {
    let device = software(1 << 31, Arc::new(RUNNER), None).expect("a device");
    let context = device.create_context(&ContextDesc::default());
    let context = Arc::new(context.expect("a context"));
    Engine::new((&device, &context), Format::Bgra8Unorm).expect("an engine")
}

/// The CPU's frames are its alone, and a device's are told apart into what each had to do.
#[test]
fn each_engine_is_timed_over_its_own_frames() {
    let clock = Manual::stepping(50 * MS);
    let mut tiles = cache(&Unpressured);
    with((&mut tiles, &clock), |timer| {
        let cpu = timer.software(SMALL, Look::Opening).expect("timed");
        assert_eq!((cpu.size, cpu.look), (SMALL, Look::Opening));
        assert_eq!(cpu.device, None);
        assert!(cpu.cpu.middle > 0 && cpu.cpu.longest >= cpu.cpu.middle);

        let gpu = timer
            .device(&mut engine(), SMALL, Look::Along)
            .expect("timed");
        assert_eq!((gpu.size, gpu.look), (SMALL, Look::Along));
        // One reading as it is handed over, and one as it is done.
        let one = Spread {
            middle: 50 * MS,
            longest: 50 * MS,
        };
        assert_eq!(gpu.device, Some(one));
        assert!(gpu.cpu.middle >= 50 * MS);
    });
}

/// Ground whose tiles the machine will not hold is drawn in flat tones, which is not the
/// scene: no time is given for it, and none is waited for.
#[test]
fn a_scene_whose_tiles_do_not_fit_is_not_timed() {
    let clock = Manual::stepping(50 * MS);
    let mut none = MaterialCache::new("wintersun-test", 0, &Unpressured, &Quiet);
    with((&mut none, &clock), |timer| {
        assert_eq!(
            timer.software(SMALL, Look::Opening),
            Err(ClientError::OutOfMemory)
        );
        let refused = timer.device(&mut engine(), SMALL, Look::Opening);
        assert!(
            matches!(refused, Err(Untimed::Frame(ClientError::OutOfMemory))),
            "{refused:?}"
        );
    });
}

struct Quiet;

impl tairix_log::Sink for Quiet {
    fn write_event(&self, _: &tairix_log::Event<'_>) {}
}

#[test]
fn a_timing_reads_as_one_line() {
    let spread = |middle: u64, longest: u64| Spread {
        middle: middle * MS / 100,
        longest: longest * MS / 100,
    };
    let mut timing = Timing {
        size: (1280, 720),
        look: Look::Opening,
        cpu: spread(192, 345),
        device: Some(spread(912, 1_100)),
    };
    assert_eq!(
        timing.to_string(),
        "1280x720 as the game opens: GPU 9.1 (11.0), CPU 1.9 (3.5)"
    );
    timing.device = None;
    timing.look = Look::Along;
    assert_eq!(timing.to_string(), "1280x720 along the ground: 1.9 (3.5)");
}
