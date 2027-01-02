//! What the engine draws on the software device is what the software engine draws, and
//! what it keeps on the device from one frame to the next is what each reads.

extern crate std;

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;

use tairix_abi::time::MonotonicClock;
use tairix_abi::Duration64;
use tairix_gpu::kit::{flat, Kit, Picture};
use tairix_gpu::testing::software_stating;
use tairix_gpu::{
    Aspects, ContextDesc, DeviceInfo, FormatFeatures, FormatTable, Image, ImageDesc, ImageUsage,
    NoThreads, SoftwareDesc, Submission, Timeline, DEFAULT_SUBGROUP_SIZE,
};
use tairix_parallel::Threaded;
use tairix_raster::color::{Color, Pixel};
use tairix_raster::surface::Surface;
use tairix_reclaim::Unpressured;
use tairix_wintersun_art::cache::{MaterialCache, TileKey};
use tairix_wintersun_art::error::ArtError;
use tairix_wintersun_art::material::{MaterialTile, Quality};
use tairix_wintersun_figure::motion::Set;
use tairix_wintersun_net::value::WorldPoint;
use tairix_wintersun_world::geom::CELL_SUB_UNITS;

use super::desk::{Desk, Extents, Made, Order};
use super::*;
use crate::camera::{Tilt, Zoom};
use crate::figures::Cast;
use crate::frame::{execute, Describer, Scene, Scratch, Stopped};
use crate::light::{Sky as Air, Sun};
use crate::likeness::{Likeness, Tolerance};
use crate::quality::{Detail, Resolution};
use crate::reference::{cache, Shot, World};
use crate::view::{Reduced, Viewport};

/// A clock that never moves: no deadline in these tests is reached.
struct Still;

impl MonotonicClock for Still {
    fn now_ns(&self) -> u64 {
        0
    }
}

/// The encoding every window here is drawn in, how large those held to the software
/// engine's are, and those held to the engine's own.
const FORMAT: Format = Format::Rgba8Unorm;
const SIZE: (u32, u32) = (320, 180);
const SMALL: (u32, u32) = (144, 80);

const RUNNER: Threaded = Threaded::new(4);

/// The software device of a machine with room for any of these frames.
fn device() -> Device {
    Device::software(&SoftwareDesc {
        memory_bytes: 1 << 31,
        clock: Arc::new(Still),
        runner: Arc::new(RUNNER),
        threads: &NoThreads,
        subgroup_size: DEFAULT_SUBGROUP_SIZE,
    })
    .expect("a software device")
}

/// A window's image on a device.
struct Window {
    picture: Picture,
    desc: ImageDesc,
}

impl Window {
    fn new(kit: &Kit, size: (u32, u32)) -> Self {
        let desc = ImageDesc {
            usage: ImageUsage::COLOR_ATTACHMENT.with(ImageUsage::TRANSFER_SRC),
            ..flat(size, FORMAT)
        };
        Self {
            picture: kit.picture(&desc).expect("an image"),
            desc,
        }
    }

    const fn image(&self) -> &Image {
        self.picture.image()
    }

    const fn view(&self) -> &ImageView {
        self.picture.view()
    }
}

/// An engine, and the window it draws.
struct Bench {
    context: Arc<Context>,
    engine: Engine,
    window: Window,
    deadline: Duration64,
}

impl Bench {
    /// One drawing frames `extent` big for a window `size` big, in a context that may
    /// take `limit` bytes.
    fn within(extents: ((u32, u32), (u32, u32)), limit: Option<u64>) -> Self {
        Self::on(&device(), extents, limit)
    }

    /// The same on `device`.
    fn on(device: &Device, (extent, size): ((u32, u32), (u32, u32)), limit: Option<u64>) -> Self {
        let desc = ContextDesc {
            memory_limit: limit,
        };
        let context = Arc::new(device.create_context(&desc).expect("a context"));
        let mut engine = Engine::new((device, &context), FORMAT).expect("an engine");
        engine.fit(engine.passes().targets(extent, size).expect("targets"));
        Self {
            window: Window::new(engine.passes().kit(), size),
            context,
            engine,
            deadline: device.info().limits.max_job_time,
        }
    }

    /// One drawing every pixel of a window `size` big.
    fn new(size: (u32, u32)) -> Self {
        Self::within((size, size), None)
    }

    /// Draw `frame` onto the window once every tile it reads is carried there.
    fn settle(&mut self, frame: &Frame<'_>, tiles: &mut MaterialCache) -> Result<(), Error> {
        while !self.engine.draw(frame, tiles, self.window.view())? {}
        Ok(())
    }

    /// Have the queue do nothing it is given from here on until the timeline answered
    /// reaches one.
    fn hold_up(&self) -> Timeline {
        let held_up = self.context.create_timeline(0).expect("a timeline");
        let nothing = self.context.command_buffer();
        self.engine
            .queue()
            .submit(&Submission {
                command_buffers: &[&nothing],
                waits: &[(&held_up, 1)],
                signals: &[],
                deadline: self.deadline,
            })
            .expect("submitted");
        held_up
    }

    fn pixels(&self) -> Vec<Pixel> {
        self.pixels_of(&self.window)
    }

    /// What `window` shows, read once the frames queued before this are drawn.
    fn pixels_of(&self, window: &Window) -> Vec<Pixel> {
        let kit = self.engine.passes().kit();
        let held = kit.read(window.image(), &window.desc, 4).expect("read");
        held.as_chunks::<4>()
            .0
            .iter()
            .map(|&[r, g, b, a]| Pixel { r, g, b, a })
            .collect()
    }
}

/// How a frame of the reference scene is seen.
#[derive(Copy, Clone)]
struct Seen {
    window: (u32, u32),
    tilt: Tilt,
    zoom: Zoom,
    detail: Detail,
}

/// The scene as its window shows it; along the ground, so the sky fills the top and the
/// land runs to the fog; from as far off as it is seen, and as near.
const DEFAULT: Seen = Seen {
    window: SIZE,
    tilt: Tilt::DEFAULT,
    zoom: Zoom::DEFAULT,
    detail: Detail::FINEST,
};
const LEVEL: Seen = Seen {
    tilt: Tilt::LOWEST,
    ..DEFAULT
};
const FAR: Seen = Seen {
    zoom: Zoom::FURTHEST,
    ..DEFAULT
};
const NEAR: Seen = Seen {
    zoom: Zoom::NEAREST,
    ..DEFAULT
};

impl Seen {
    /// The same through a small window.
    const fn small(self) -> Self {
        Self {
            window: SMALL,
            ..self
        }
    }
}

/// The reference scene, its frames described, and its tiles as they are made.
struct Stage {
    world: World,
    set: Set,
    describer: Describer,
    tiles: MaterialCache,
}

impl Stage {
    fn new() -> Self {
        Self {
            world: World::generate(&RUNNER).expect("the reference realm generates"),
            set: Set::new().expect("the shipped set"),
            describer: Describer::new(),
            tiles: cache(&Unpressured),
        }
    }

    /// The frame of `seen`, of the scene as `change` leaves it, given to `draw`.
    fn frame<T>(
        &mut self,
        seen: Seen,
        change: impl FnOnce(&mut Scene<'_>),
        draw: impl FnOnce(&Frame<'_>, &mut MaterialCache) -> T,
    ) -> T {
        let Seen {
            window: (width, height),
            tilt,
            zoom,
            detail,
        } = seen;
        let view = Viewport::new(width, height, detail.resolution.scale()).expect("a view");
        let clips = self.set.clips().expect("the shipped clips");
        let shot = Shot {
            view: &view,
            zoom,
            tilt,
            detail,
        };
        let (describer, tiles) = (&mut self.describer, &mut self.tiles);
        self.world
            .scene(&clips, shot, &RUNNER, |scene| {
                let mut scene = *scene;
                change(&mut scene);
                let frame = describer.describe_whole(&view, &scene, &RUNNER, &Stopped)?;
                Ok(draw(&frame, tiles))
            })
            .expect("the scene is described")
    }

    /// What an engine that has drawn nothing else draws of `seen`.
    fn alone(&mut self, seen: Seen, change: impl FnOnce(&mut Scene<'_>)) -> Vec<Pixel> {
        self.frame(seen, change, |frame, tiles| {
            let mut bench = Bench::within((frame.size, seen.window), None);
            bench.settle(frame, tiles).expect("drawn");
            bench.pixels()
        })
    }
}

/// The scene as it is.
fn unchanged(_: &mut Scene<'_>) {}

/// What the software engine draws of `frame`, and how deep each pixel lies.
fn software(frame: &Frame<'_>, tiles: &mut MaterialCache) -> (Surface, Scratch) {
    let (width, height) = frame.size;
    let mut target = Surface::new(width, height).expect("a surface");
    let mut scratch = Scratch::new();
    execute(frame, (&mut scratch, tiles), &mut target, &RUNNER, &Stopped).expect("drawn");
    (target, scratch)
}

/// `drawn` is the software engine's `reference`, as far as two ways of resolving an edge
/// and of picking the level a pixel reads its material at leave them the same.
fn agrees(drawn: &[Pixel], reference: &[Pixel], within: Tolerance) {
    assert!(drawn.iter().all(|pixel| pixel.a == u8::MAX), "it is opaque");
    let likeness = Likeness::between(SIZE, |x, y| {
        let at = usize::try_from(y * SIZE.0 + x).expect("small");
        Some((drawn[at], reference[at]))
    })
    .expect("squares to compare");
    assert!(likeness.within(within), "{likeness}");
}

/// Every view of the scene is the software engine's: level and steep ground of one and
/// of many materials, near and to the fog, sky, and every figure and shadow.
#[test]
fn each_view_is_the_one_the_software_engine_draws() {
    let mut stage = Stage::new();
    let mut bench = Bench::new(SIZE);
    for (name, seen) in [
        ("default", DEFAULT),
        ("level", LEVEL),
        ("far", FAR),
        ("near", NEAR),
    ] {
        std::eprintln!("{name}");
        stage.frame(seen, unchanged, |frame, tiles| {
            let (reference, _) = software(frame, tiles);
            bench.settle(frame, tiles).expect("drawn");
            agrees(&bench.pixels(), reference.pixels(), Tolerance::WHOLE);
        });
    }
}

/// Ground nearer the eye hides whoever stands behind it, their shadows too: seen along the
/// ground, the cast fifteen cells on stands over the brow of a hill.
#[test]
fn ground_hides_the_figures_behind_it() {
    let Stage {
        mut world,
        set,
        mut describer,
        mut tiles,
    } = Stage::new();
    let mut bench = Bench::new(SIZE);
    let view = Viewport::new(SIZE.0, SIZE.1, LEVEL.detail.resolution.scale()).expect("a view");
    let clips = set.clips().expect("the shipped clips");
    let shot = Shot {
        view: &view,
        zoom: LEVEL.zoom,
        tilt: LEVEL.tilt,
        detail: LEVEL.detail,
    };
    let mut draw = |north: Option<i32>| {
        world
            .scene(&clips, shot, &RUNNER, |scene| {
                let mut standing = Cast::new();
                if let Some(north) = north {
                    let WorldPoint { x, y } = scene.camera.focus();
                    let y = y - north * CELL_SUB_UNITS;
                    standing = crate::reference::cast(&clips, WorldPoint { x, y })?;
                }
                let scene = Scene {
                    cast: &standing,
                    ..*scene
                };
                let frame = describer.describe_whole(&view, &scene, &RUNNER, &Stopped)?;
                let (reference, _) = software(&frame, &mut tiles);
                bench.settle(&frame, &mut tiles).expect("drawn");
                Ok((reference.pixels().to_vec(), bench.pixels()))
            })
            .expect("the scene is described")
    };
    let empty = draw(None);
    assert!(draw(Some(15)) == empty, "the hill lets them through");
    let (reference, drawn) = draw(Some(0));
    assert!(
        reference != empty.0 && drawn != empty.1,
        "they are seen here"
    );
}

/// A light other than the day's, and none, reach the ground, the air and the sky as they
/// do in software, and each picture is another than the last.
#[test]
fn each_light_is_the_one_the_software_engine_casts() {
    let mut stage = Stage::new();
    let mut bench = Bench::new(SIZE);
    let dusk = |scene: &mut Scene<'_>| {
        scene.sun = Sun::new(
            -3,
            1,
            Color::rgb(255, 176, 96),
            Color::rgb(72, 84, 140),
            250,
        );
        scene.sky = Air {
            mist: Color::rgb(120, 110, 140),
            mist_depth: 190,
            horizon: Color::rgb(222, 150, 110),
            zenith: Color::rgb(40, 48, 96),
        };
    };
    let flat = Detail {
        shadows: crate::quality::Shadows::Flat,
        ..Detail::FINEST
    };
    let mut last = Vec::new();
    for (name, seen, change) in [
        ("day", LEVEL, &unchanged as &dyn Fn(&mut Scene<'_>)),
        ("dusk", LEVEL, &dusk),
        (
            "unlit",
            Seen {
                detail: flat,
                ..LEVEL
            },
            &unchanged,
        ),
    ] {
        std::eprintln!("{name}");
        let drawn = stage.frame(seen, change, |frame, tiles| {
            let (reference, _) = software(frame, tiles);
            bench.settle(frame, tiles).expect("drawn");
            let drawn = bench.pixels();
            agrees(&drawn, reference.pixels(), Tolerance::WHOLE);
            drawn
        });
        let unmoved = drawn.iter().zip(&last).filter(|(now, was)| now == was);
        assert!(unmoved.count() < drawn.len() / 4, "{name} changed little");
        last = drawn;
    }
}

/// What makes no tile in time.
struct Unmade;

impl Tiles for Unmade {
    fn tile(&mut self, _: Quality, _: TileKey) -> Option<&MaterialTile> {
        None
    }
}

/// Ground whose tiles are yet to be made lies in its materials' flat tones, as the
/// software engine draws ground whose tiles its cache would not hold.
#[test]
fn ground_whose_tiles_are_yet_to_come_is_drawn_in_its_flat_tones() {
    let mut stage = Stage::new();
    let mut bench = Bench::new(SIZE);
    let mut none = MaterialCache::new("wintersun-test", 0, &Unpressured, &Quiet);
    stage.frame(DEFAULT, unchanged, |frame, tiles| {
        let (reference, scratch) = software(frame, &mut none);
        assert_eq!(
            scratch.refused_tiles(),
            frame.grounds.drawn().count(),
            "the reference has tiles"
        );
        let whole = bench.engine.draw(frame, &mut Unmade, bench.window.view());
        assert_eq!(whole, Ok(false), "no ground has its tiles");
        let flat = bench.pixels();
        agrees(&flat, reference.pixels(), Tolerance::WHOLE);
        bench.settle(frame, tiles).expect("drawn");
        assert_ne!(bench.pixels(), flat, "its tiles changed nothing");
    });
}

struct Quiet;

impl tairix_log::Sink for Quiet {
    fn write_event(&self, _: &tairix_log::Event<'_>) {}
}

/// A frame of fewer pixels than its window is the software engine's stretched over it.
#[test]
fn a_smaller_frame_is_stretched_over_its_window() {
    let mut stage = Stage::new();
    for resolution in [Resolution::Half, Resolution::TwoThirds] {
        let seen = Seen {
            detail: Detail {
                resolution,
                ..Detail::FINEST
            },
            ..DEFAULT
        };
        stage.frame(seen, unchanged, |frame, tiles| {
            assert_ne!(frame.size, SIZE);
            let (width, height) = SIZE;
            let view = Viewport::new(width, height, resolution.scale()).expect("a view");
            let mut reference = Surface::new(width, height).expect("a surface");
            view.draw_into(&mut reference, &mut Reduced::default(), |target| {
                execute(
                    frame,
                    (&mut Scratch::new(), tiles),
                    target,
                    &RUNNER,
                    &Stopped,
                )
            })
            .expect("drawn");
            let mut bench = Bench::within((frame.size, SIZE), None);
            bench.settle(frame, tiles).expect("drawn");
            agrees(&bench.pixels(), reference.pixels(), Tolerance::STRETCHED);
        });
    }
}

/// An engine that has drawn other views, lights and qualities draws each as one that has
/// drawn nothing else does, and keeps the meshes of the last alone.
#[test]
fn what_an_engine_drew_before_leaves_no_mark_on_what_it_draws_next() {
    let mut stage = Stage::new();
    let mut bench = Bench::new(SMALL);
    let coarse = Seen {
        detail: Detail {
            ground: Quality::new(1),
            ..Detail::FINEST
        },
        ..DEFAULT
    };
    let overhead = |scene: &mut Scene<'_>| {
        scene.sun = Sun::new(
            0,
            0,
            Color::rgb(255, 200, 120),
            Color::rgb(60, 70, 120),
            255,
        );
    };
    for (name, seen, change) in [
        ("near", NEAR, &unchanged as &dyn Fn(&mut Scene<'_>)),
        ("level", LEVEL, &unchanged),
        ("overhead", LEVEL, &overhead),
        ("far", FAR, &unchanged),
        ("coarse", coarse, &unchanged),
        ("near again", NEAR, &unchanged),
    ] {
        let seen = seen.small();
        let alone = stage.alone(seen, change);
        stage.frame(seen, change, |frame, tiles| {
            bench.settle(frame, tiles).expect("drawn");
            assert_eq!(bench.engine.meshes.held(), frame.meshes(), "{name}");
        });
        assert!(bench.pixels() == alone, "{name} is another picture");
    }
}

/// Frames queued behind one another are each drawn from memory of their own, whichever
/// meshes come and go between them.
#[test]
fn a_frame_under_way_is_not_disturbed_by_those_queued_behind_it() {
    let mut stage = Stage::new();
    let mut bench = Bench::new(SMALL);
    let views = [NEAR, FAR, NEAR].map(Seen::small);
    let alone = views.map(|seen| stage.alone(seen, unchanged));
    for seen in [FAR, NEAR].map(Seen::small) {
        stage.frame(seen, unchanged, |frame, tiles| {
            bench.settle(frame, tiles).expect("drawn");
        });
    }
    let held_up = bench.hold_up();
    let windows = views.map(|seen| Window::new(bench.engine.passes().kit(), seen.window));
    for (seen, window) in views.into_iter().zip(&windows) {
        stage.frame(seen, unchanged, |frame, tiles| {
            bench
                .engine
                .draw(frame, tiles, window.view())
                .expect("queued");
        });
    }
    held_up.signal(1).expect("signalled");
    for (at, (window, alone)) in windows.iter().zip(&alone).enumerate() {
        assert!(
            bench.pixels_of(window) == *alone,
            "frame {at} was disturbed"
        );
    }
}

/// A frame the device has no memory for is refused whole: asked for again once there is
/// some it is as it would have been, and so is one that needs less.
#[test]
fn a_refused_frame_leaves_the_next_as_it_would_have_been() {
    let mut stage = Stage::new();
    let (far, near) = (FAR.small(), NEAR.small());
    let alone = [far, near].map(|seen| stage.alone(seen, unchanged));
    // The nearer view's first frame comes while one of the farther's is under way, whose
    // meshes keep their memory until it is drawn: how many of the two are refused.
    let under_way = |stage: &mut Stage, bench: &mut Bench| {
        let held_up = bench.hold_up();
        let drawn = [far, near].map(|seen| {
            let window = bench.window.view();
            stage.frame(seen, unchanged, |frame, tiles| {
                bench.engine.draw(frame, tiles, window)
            })
        });
        let taken = bench.context.memory_used().total();
        held_up.signal(1).expect("signalled");
        bench.engine.finish().expect("drawn");
        let refused = |drawn: &&Result<bool, Error>| **drawn == Err(Error::OverLimit);
        assert!(drawn.iter().all(|drawn| drawn.is_ok() || refused(&drawn)));
        (drawn.iter().filter(refused).count(), taken)
    };
    let (least, ample) = {
        let mut bench = Bench::new(SMALL);
        stage.frame(far, unchanged, |frame, tiles| {
            bench.settle(frame, tiles).expect("drawn");
        });
        let least = bench.context.memory_used().total();
        (least, under_way(&mut stage, &mut bench).1)
    };
    // The test's own readings take some beside.
    let spare = 1 << 20;
    assert!(least + spare < ample, "the nearer view takes little more");
    let (mut refused, mut retried) = (0, 0);
    for step in 0..12 {
        let limit = least + spare + (ample - least - spare) * step / 12;
        let mut bench = Bench::within((SMALL, SMALL), Some(limit));
        stage.frame(far, unchanged, |frame, tiles| {
            bench.settle(frame, tiles).expect("drawn");
        });
        assert!(
            bench.pixels() == alone[0],
            "within {limit} bytes it is another picture"
        );
        let short = under_way(&mut stage, &mut bench).0 != 0;
        refused += usize::from(short);
        let drawn = stage.frame(near, unchanged, |frame, tiles| bench.settle(frame, tiles));
        if drawn.is_ok() {
            retried += usize::from(short);
            assert!(
                bench.pixels() == alone[1],
                "within {limit} bytes the refusal shows in the frame asked for again"
            );
        }
        stage.frame(far, unchanged, |frame, tiles| {
            bench.settle(frame, tiles).expect("drawn again");
        });
        assert!(
            bench.pixels() == alone[0],
            "within {limit} bytes the refusal shows"
        );
    }
    assert!(
        refused >= 4 && retried >= 2,
        "{refused} were refused, and {retried} of them then drawn"
    );
}

/// The memory frames were handed over in is given back once they are drawn, where it is
/// asked for, and made again as the next are.
#[test]
fn what_drawn_frames_were_handed_over_in_is_given_back() {
    let mut stage = Stage::new();
    let seen = DEFAULT.small();
    let mut bench = Bench::new(seen.window);
    let mut draw = |bench: &mut Bench| {
        stage.frame(seen, unchanged, |frame, tiles| {
            bench.settle(frame, tiles).expect("drawn");
        });
        bench.pixels()
    };
    let was = draw(&mut bench);
    let used = |bench: &Bench| bench.context.memory_used().total();
    let held = used(&bench);
    let drawn = bench.engine.frames.next() - 1;
    bench.engine.give_back(drawn - 1);
    let under_way = used(&bench);
    bench.engine.give_back(drawn);
    assert!(used(&bench) < under_way && under_way <= held);
    assert!(draw(&mut bench) == was, "it is another picture");
}

/// A frame drawn while its tiles are made elsewhere is drawn in what has come of them,
/// asks for each once, the coarsest first, and is whole once all have.
#[test]
fn a_frame_fills_in_as_its_tiles_come_and_asks_for_each_once() {
    let mut stage = Stage::new();
    let seen = DEFAULT.small();
    let alone = stage.alone(seen, unchanged);
    let mut bench = Bench::new(seen.window);
    let mut desk = Desk::new();
    stage.frame(seen, unchanged, |frame, _| {
        let mut asked: Vec<Order> = Vec::new();
        let mut making: VecDeque<Order> = VecDeque::new();
        loop {
            let window = bench.window.view();
            let whole = bench.engine.draw(frame, &mut desk, window).expect("drawn");
            if whole {
                break;
            }
            while making.len() < 3 {
                let Some(order) = desk.next_tile() else { break };
                assert!(!asked.contains(&order), "{order:?} was asked for before");
                asked.push(order);
                making.push_back(order);
            }
            // One made for every frame drawn, so some come while others are waited for.
            let made = making.pop_front().expect("a tile lacked is asked for");
            let made = made.make(bench.engine.passes());
            assert!(!desk.has_news(), "the frame read all there was");
            desk.land(made).expect("landed");
            assert!(desk.has_news(), "a tile was made since");
        }
        assert_eq!(desk.next_tile(), None, "nothing is lacked");
        let levels: usize = frame
            .grounds
            .drawn()
            .map(|g| frame.grounds.tiles(g).count())
            .sum();
        assert_eq!(asked.len(), levels);
        let level = |order: &Order| match order {
            Order::Tile(_, key) => key.mip,
            Order::Targets(_) => unreachable!("no other images are wanted"),
        };
        assert!(asked[..3]
            .iter()
            .all(|order| level(order) == level(&asked[0])));
        assert!(
            level(&asked[0]) > level(&asked[levels - 1]),
            "coarsest first"
        );
    });
    assert!(bench.pixels() == alone, "it is another picture");
}

/// A tile there was no memory for is news as much as one made, since a frame has to be
/// drawn for it to be asked for again.
#[test]
fn a_tile_that_could_not_be_made_is_asked_for_again() {
    let mut stage = Stage::new();
    let seen = DEFAULT.small();
    let mut bench = Bench::new(seen.window);
    let mut desk = Desk::new();
    stage.frame(seen, unchanged, |frame, _| {
        let window = bench.window.view();
        assert_eq!(bench.engine.draw(frame, &mut desk, window), Ok(false));
        let order = desk.next_tile().expect("a tile is lacked");
        let Order::Tile(quality, key) = order else {
            unreachable!("no other images are wanted");
        };
        assert!(!desk.has_news());
        let refused = Made::Tile(quality, key, Err(ArtError::OutOfMemory));
        desk.land(refused).expect("the device refused nothing");
        assert!(desk.has_news() && desk.refused());
        assert_eq!(bench.engine.draw(frame, &mut desk, window), Ok(false));
        assert!(!desk.has_news() && !desk.refused());
        assert_eq!(desk.next_tile(), Some(order), "the coarsest is first again");
    });
}

/// The extents of the images `desk` would have let go.
fn let_go(desk: &mut Desk) -> Vec<Extents> {
    let gone = desk.gone();
    gone.iter().map(|gone| (gone.extent, gone.window)).collect()
}

/// The images of another size are asked for once, ahead of the tiles not begun, which are
/// asked for again, and are drawn in once frames are that size and not before; those not to
/// be had leave the engine drawing as it did, and may be asked for again. What none is drawn
/// in any more, or never was, is handed on to be let go.
#[test]
fn another_size_s_images_come_before_the_tiles_a_frame_lacks() {
    let mut stage = Stage::new();
    let small = DEFAULT.small();
    let mut bench = Bench::new(small.window);
    let mut desk = Desk::new();
    let was: Extents = (SMALL, SMALL);
    let next: Extents = (SIZE, SIZE);
    assert_eq!(desk.fit(&mut bench.engine, was), None, "it draws them");
    stage.frame(small, unchanged, |frame, _| {
        let window = bench.window.view();
        let whole = bench.engine.draw(frame, &mut desk, window);
        assert_eq!(whole, Ok(false));
    });
    let tile = desk.next_tile().expect("a tile is lacked");
    assert_eq!(desk.expect(&bench.engine, was), None, "it draws them");
    let asked = desk.expect(&bench.engine, next);
    assert_eq!(asked, Some(Order::Targets(next)));
    assert_eq!(desk.fit(&mut bench.engine, next), None, "being made");
    assert!(desk.withdraws(&tile));
    assert!(!desk.withdraws(&Order::Targets(next)));

    let refused = Made::Targets(next, Err(Error::HeapFull));
    assert_eq!(desk.land(refused), Err(Error::HeapFull));
    let order = desk.fit(&mut bench.engine, next).expect("asked for again");
    desk.land(order.make(bench.engine.passes())).expect("made");
    assert_eq!(desk.fit(&mut bench.engine, was), None);
    let fitted = bench.engine.fitted();
    assert_eq!(fitted, Some(was), "while its frames are the size they were");
    assert_eq!(desk.expect(&bench.engine, next), None, "they are made");
    assert!(let_go(&mut desk).is_empty(), "each is of use yet");
    assert_eq!(desk.fit(&mut bench.engine, next), None);
    assert_eq!(bench.engine.fitted(), Some(next));
    assert_eq!(
        let_go(&mut desk),
        [was],
        "left to a thread that owes no frame"
    );

    // Images made for a size passed over since give way to those of the one after.
    let other: Extents = (SMALL, SIZE);
    let order = desk.expect(&bench.engine, other);
    let order = order.expect("they are not made");
    desk.land(order.make(bench.engine.passes())).expect("made");
    let order = desk.fit(&mut bench.engine, was);
    assert_eq!(order, Some(Order::Targets(was)));
    assert_eq!(bench.engine.fitted(), Some(next));
    assert_eq!(let_go(&mut desk), [other]);
    assert!(let_go(&mut desk).is_empty(), "once");

    // And to those drawn in, where the window is to be that size again after all.
    let order = order.expect("asked for");
    desk.land(order.make(bench.engine.passes())).expect("made");
    assert_eq!(desk.expect(&bench.engine, next), None, "it draws them");
    assert_eq!(let_go(&mut desk), [was], "none are kept beside them");

    // Drawn at the new size, the frame lacks the tile withdrawn again.
    let window = Window::new(bench.engine.passes().kit(), SIZE);
    stage.frame(DEFAULT, unchanged, |frame, _| {
        let window = window.view();
        let whole = bench.engine.draw(frame, &mut desk, window);
        assert_eq!(whole, Ok(false));
    });
    let mut again = core::iter::from_fn(|| desk.next_tile());
    assert!(again.any(|order| order == tile), "{tile:?} is never made");
}

/// A window taken to another size and back before the images for it come has no use for
/// them, made or refused: none are kept beside those it is drawn in. Taken on to a third
/// size, that one's are asked for as soon as the worker has made the second's. With its
/// pixels let go it is drawn in nothing until it is asked to be again.
#[test]
fn images_of_a_size_since_left_are_never_kept() {
    let mut bench = Bench::new(SMALL);
    let mut desk = Desk::new();
    let (was, next): (Extents, Extents) = ((SMALL, SMALL), (SIZE, SIZE));
    let third: Extents = (SMALL, (SMALL.0 + 8, SMALL.1));
    let built = |bench: &Bench, extents| Order::Targets(extents).make(bench.engine.passes());
    assert_eq!(desk.fit(&mut bench.engine, was), None);

    for refused in [false, true] {
        assert_eq!(desk.expect(&bench.engine, next), Some(Order::Targets(next)));
        assert_eq!(desk.fit(&mut bench.engine, was), None, "drawn as it is yet");
        assert_eq!(desk.expect(&bench.engine, was), None, "and is to be again");
        let made = if refused {
            Made::Targets(next, Err(Error::HeapFull))
        } else {
            built(&bench, next)
        };
        assert_eq!(desk.land(made), Ok(()));
        assert_eq!(let_go(&mut desk).len(), usize::from(!refused));
        assert_eq!(desk.expect_still(&bench.engine), None, "it draws them");
    }

    let order = desk.expect(&bench.engine, next).expect("asked for");
    assert_eq!(desk.expect(&bench.engine, third), None, "one at a time");
    desk.land(order.make(bench.engine.passes())).expect("made");
    assert_eq!(let_go(&mut desk), [next]);
    let order = desk.expect_still(&bench.engine);
    assert_eq!(order, Some(Order::Targets(third)));
    desk.land(built(&bench, third)).expect("made");
    assert_eq!(desk.fit(&mut bench.engine, third), None);
    assert_eq!(
        (bench.engine.fitted(), let_go(&mut desk)),
        (Some(third), alloc::vec![was])
    );

    // The window has that size, so frames at another share of it are all that is wanted.
    let share: Extents = ((SMALL.0 / 2, SMALL.1 / 2), third.1);
    let order = desk.fit(&mut bench.engine, share).expect("asked for");
    desk.land(order.make(bench.engine.passes())).expect("made");
    assert_eq!(
        desk.expect_still(&bench.engine),
        None,
        "no more is expected"
    );
    assert_eq!(desk.fit(&mut bench.engine, share), None);
    assert_eq!(
        (bench.engine.fitted(), let_go(&mut desk)),
        (Some(share), alloc::vec![third])
    );

    desk.leave(&mut bench.engine);
    assert_eq!(
        (bench.engine.fitted(), let_go(&mut desk)),
        (None, alloc::vec![share])
    );
    assert_eq!(desk.expect_still(&bench.engine), None);
    assert_eq!(
        desk.fit(&mut bench.engine, share),
        Some(Order::Targets(share))
    );
    desk.leave(&mut bench.engine);
    desk.land(built(&bench, share)).expect("made");
    assert_eq!(let_go(&mut desk), [share], "made for no one");
}

/// A frame of another extent than its targets, and a device that cannot hold every
/// ground, are refused.
#[test]
fn what_cannot_be_drawn_is_refused() {
    let mut stage = Stage::new();
    let mut bench = Bench::within((SMALL, SIZE), None);
    assert_eq!(bench.engine.fitted(), Some((SMALL, SIZE)));
    let drawn = stage.frame(DEFAULT, unchanged, |frame, tiles| {
        bench.settle(frame, tiles)
    });
    assert_eq!(drawn, Err(Error::Shape));

    let refused = |narrowed: &dyn Fn(&mut DeviceInfo)| {
        let device = software_stating(1 << 28, Arc::new(RUNNER), narrowed).expect("a device");
        let context = device.create_context(&ContextDesc::default());
        let context = Arc::new(context.expect("a context"));
        Engine::new((&device, &context), FORMAT).map(|_| ())
    };
    let few_layers = refused(&|info| info.limits.max_image_array_layers = 8);
    assert_eq!(few_layers, Err(Error::TooLarge));
    let no_depth =
        refused(&|info| without(info, |format| format.aspects().contains(Aspects::DEPTH)));
    assert_eq!(no_depth, Err(Error::Unsupported));
}

/// Have a device state no use of the formats `lacked`.
fn without(info: &mut DeviceInfo, lacked: impl Fn(Format) -> bool) {
    let has = info.formats.clone();
    info.formats = FormatTable::from_fn(|format| {
        if lacked(format) {
            FormatFeatures::NONE
        } else {
            has.get(format)
        }
    });
}

/// A device with no depths of singles, as many have none, draws the same picture by those
/// it has.
#[test]
fn a_device_without_single_depths_draws_the_same_picture() {
    let mut stage = Stage::new();
    let lacking = software_stating(1 << 31, Arc::new(RUNNER), |info| {
        without(info, |format| format == Format::Depth32Float);
    });
    let mut bench = Bench::on(&lacking.expect("a device"), (SIZE, SIZE), None);
    for seen in [LEVEL, NEAR] {
        stage.frame(seen, unchanged, |frame, tiles| {
            let (reference, _) = software(frame, tiles);
            bench.settle(frame, tiles).expect("drawn");
            agrees(&bench.pixels(), reference.pixels(), Tolerance::WHOLE);
        });
    }
}
