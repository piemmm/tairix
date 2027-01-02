//! The demo's frames by the software device: what a device has to have for them, a frame
//! enlarged and written over, the sea far off, and the journey's join.

use alloc::vec::Vec;

use tairix_gpu::testing::software_stating;
use tairix_gpu::{ContextDesc, DeviceInfo, FormatTable};
use tairix_parallel::Threaded;
use tairix_raster::{Color, Surface};

use super::*;
use crate::journey::{Moment, LENGTH};
use crate::scene::{Fineness, Scene, Wanted};

const RUNNER: Threaded = Threaded::new(4);
const FORMAT: Format = Format::Rgba8Unorm;

/// A window small enough to be drawn at once by software.
const WINDOW: (u32, u32) = (96, 54);

/// A display's turn.
const TURN: f64 = 1.0 / 60.0;

fn device(narrowed: impl FnOnce(&mut DeviceInfo)) -> Device {
    software_stating(1 << 31, Arc::new(RUNNER), narrowed).expect("a device")
}

/// The scene at its coarsest, an engine drawing it, and the window.
struct Bench {
    scene: Scene,
    context: Arc<Context>,
    engine: Engine,
    canvas: Picture,
}

type Shown = Vec<[u8; 4]>;

impl Bench {
    fn on(device: &Device) -> Self {
        Self::within(device, None)
    }

    /// The same, all it makes within `limit` bytes where that is given.
    fn within(device: &Device, memory_limit: Option<u64>) -> Self {
        let coarse = Fineness {
            land: 64,
            sea: crate::sea::LEAST_SIDE,
            grain: 16,
        };
        let (scene, stock) = Scene::new(coarse, &RUNNER, &mut |_| ()).expect("a scene");
        let context = device.create_context(&ContextDesc { memory_limit });
        let context = Arc::new(context.expect("a context"));
        let engine = Engine::new((device, &context), FORMAT, &stock).expect("an engine");
        let canvas = engine.passes().canvas(WINDOW).expect("a canvas");
        Self {
            scene,
            context,
            engine,
            canvas,
        }
    }

    fn new() -> (Device, Self) {
        let device = device(|_| ());
        let bench = Self::on(&device);
        (device, bench)
    }

    /// What the window shows of `moment` drawn `extent` large, its colours the hour's where
    /// they are `graded`, and `words` over it.
    fn shown(
        &mut self,
        moment: &Moment,
        (extent, graded): ((u32, u32), bool),
        words: Option<&mut Words>,
    ) -> Shown {
        if self.engine.fitted() != Some(extent) {
            let targets = self.engine.passes().targets(extent).expect("images");
            self.engine.fit(targets);
        }
        let wanted = Wanted {
            extent,
            window: WINDOW,
            graded,
        };
        let frame = self.worked_out(moment, &wanted);
        self.engine
            .draw(&frame, (self.canvas.view(), WINDOW), words)
            .expect("drawn");
        self.seen()
    }

    fn worked_out(&self, moment: &Moment, wanted: &Wanted) -> Frame {
        let mut frame = Frame::default();
        self.scene
            .work_out(moment, wanted, &mut frame, &RUNNER)
            .expect("worked out");
        frame
    }

    /// What the window shows.
    fn seen(&self) -> Shown {
        let kit = &self.engine.passes.kit;
        let held = kit.read(self.canvas.image(), &flat(WINDOW, FORMAT), 4);
        held.expect("read").as_chunks().0.to_vec()
    }

    /// The same of a frame as large as the window, in the hour's colours.
    fn whole(&mut self, moment: &Moment) -> Shown {
        self.shown(moment, (WINDOW, true), None)
    }
}

/// The mean difference of the two pictures' channels, over the rows `rows`.
fn apart(one: &[[u8; 4]], other: &[[u8; 4]], rows: Range<u32>) -> f64 {
    let across = WINDOW.0 as usize;
    let rows = rows.start as usize * across..rows.end as usize * across;
    let pairs = one[rows.clone()].iter().zip(&other[rows.clone()]);
    let sum: u32 = pairs
        .flat_map(|(one, other)| one[..3].iter().zip(&other[..3]))
        .map(|(one, other)| u32::from(one.abs_diff(*other)))
        .sum();
    f64::from(sum) / tairix_util::mathf::real(3 * rows.len())
}

/// The most the means of any block of six pixels by six of the two pictures differ by, at any
/// channel: what of a difference is no grain.
fn blocks_apart(one: &[[u8; 4]], other: &[[u8; 4]]) -> f64 {
    const SIDE: usize = 6;
    let (across, down) = (WINDOW.0 as usize, WINDOW.1 as usize);
    let sum = |shown: &[[u8; 4]], (x, y): (usize, usize), channel: usize| -> u32 {
        let rows = (y..y + SIDE).map(|row| &shown[row * across + x..][..SIDE]);
        rows.flatten().map(|pixel| u32::from(pixel[channel])).sum()
    };
    let corners = (0..down)
        .step_by(SIDE)
        .flat_map(|y| (0..across).step_by(SIDE).map(move |x| (x, y)));
    let most = corners
        .flat_map(|at| (0..3).map(move |channel| (at, channel)))
        .map(|(at, channel)| sum(one, at, channel).abs_diff(sum(other, at, channel)))
        .max();
    f64::from(most.unwrap_or(0)) / tairix_util::mathf::real(SIDE * SIDE)
}

/// The features a device may be asked for of a format.
const FEATURES: [FormatFeatures; 7] = [
    FormatFeatures::SAMPLED,
    FormatFeatures::FILTERED,
    FormatFeatures::COLOR_ATTACHMENT,
    FormatFeatures::DEPTH_STENCIL,
    FormatFeatures::MULTISAMPLED,
    FormatFeatures::BLENDED,
    FormatFeatures::RESOLVED,
];

/// A device that has of each format no more than the scene is said to ask for, corners and
/// the window apart, draws it by day and by night; and one that lacks any of it is told of
/// before it is asked to.
#[test]
fn a_device_suits_the_scene_where_it_has_all_that_is_asked_of_it() {
    let depths = Format::Depth24PlusStencil8;
    let drawn = FormatFeatures::DEPTH_STENCIL.with(FormatFeatures::MULTISAMPLED);
    let least = |info: &mut DeviceInfo, lacks: Option<(Format, FormatFeatures)>| {
        let has = info.formats.clone();
        info.formats = FormatTable::from_fn(|format| {
            let asked = |feature: FormatFeatures| {
                let own = (format == depths && drawn.contains(feature))
                    || format == FORMAT
                    || feature == FormatFeatures::VERTEX_INPUT;
                let held = ASKED
                    .iter()
                    .any(|&(of, all)| of == format && all.contains(feature));
                (own || held) && lacks != Some((format, feature))
            };
            let may = has.get(format);
            FEATURES
                .into_iter()
                .chain([FormatFeatures::VERTEX_INPUT])
                .filter(|&feature| may.contains(feature) && asked(feature))
                .fold(FormatFeatures::NONE, FormatFeatures::with)
        });
    };
    let enough = device(|info| least(info, None));
    assert_eq!(Engine::suits(&enough), Ok(()));
    let mut bench = Bench::on(&enough);
    for at in [30.0, 77.0] {
        let shown = bench.whole(&Moment::at(at));
        let colours: alloc::collections::BTreeSet<_> = shown.into_iter().collect();
        assert!(colours.len() > 200, "{} colours at {at} s", colours.len());
    }
    let asked = ASKED.into_iter().chain([(depths, drawn)]);
    for (format, all) in asked {
        for lacked in FEATURES
            .into_iter()
            .filter(|&feature| all.contains(feature))
        {
            let short = device(|info| least(info, Some((format, lacked))));
            let suits = Engine::suits(&short);
            assert_eq!(suits, Err(Error::Unsupported), "{format:?} {lacked:?}");
        }
    }
}

/// A frame smaller than its window is laid over all of it, what it shows where a whole one
/// shows it; and words over it are the window's own pixels, whatever size it is.
#[test]
fn a_smaller_frame_covers_the_window_and_words_lie_over_it_as_they_are() {
    let (device, mut bench) = Bench::new();
    let moment = Moment::at(2.5);
    let whole = bench.whole(&moment);
    let small = (WINDOW.0 / 2, WINDOW.1 / 2);
    let enlarged = bench.shown(&moment, (small, true), None);
    assert_ne!(enlarged, whole);
    let off = apart(&enlarged, &whole, 0..WINDOW.1);
    assert!(off < 12.0, "{off} codes from the whole frame");

    let mut words = Words::new((&device, &bench.context), FORMAT).expect("words");
    let (corner, size) = ((7, 5), (9, 4));
    let ink = Color::rgb(250, 3, 128);
    let mut plate = Surface::new(size.0, size.1).expect("a plate");
    plate.fill(ink);
    words.say(Some(plate), corner);
    let said = bench.shown(&moment, (small, true), Some(&mut words));
    for (at, (said, plain)) in (0..).zip(said.iter().zip(&enlarged)) {
        let (x, y) = (at % WINDOW.0, at / WINDOW.0);
        let within = (corner.0..corner.0 + size.0).contains(&x)
            && (corner.1..corner.1 + size.1).contains(&y);
        let wanted = if within { [250, 3, 128, 255] } else { *plain };
        assert_eq!(*said, wanted, "({x}, {y})");
    }
}

/// The hour's colours are laid over the scene's own, which are seen where they are not.
#[test]
fn a_frame_is_graded_where_that_is_asked() {
    let (_, mut bench) = Bench::new();
    let moment = Moment::at(54.0);
    let (graded, plain) = (
        bench.whole(&moment),
        bench.shown(&moment, (WINDOW, false), None),
    );
    let off = apart(&graded, &plain, 0..WINDOW.1);
    assert!((1.0..60.0).contains(&off), "{off} codes apart");
}

/// From one frame to the next the sea far off hardly changes: a pixel there covers more of it
/// than its waves are long, and is told of none of them.
#[test]
fn the_sea_far_off_does_not_flicker() {
    let (_, mut bench) = Bench::new();
    for at in [1.0, 4.0] {
        let [one, next] = [at, at + TURN].map(|at| bench.whole(&Moment::at(at).since(TURN)));
        let off = apart(&one, &next, 23..28);
        assert!(off < 0.5, "{off} codes at {at} s");
    }
}

/// The journey's last frame and its first are as near each other as any two that follow one
/// another: nothing leaps as it comes round.
#[test]
fn the_journey_goes_on_from_its_end() {
    let (_, mut bench) = Bench::new();
    let moments = [LENGTH - TURN, 0.0, TURN];
    let [last, first, second] = moments.map(|at| bench.whole(&Moment::at(at).since(TURN)));
    let (join, step) = (blocks_apart(&last, &first), blocks_apart(&first, &second));
    assert!(
        join < 1.5 * step + 0.5,
        "{join} codes, where {step} is a frame's"
    );
}

/// A frame the device refuses carried nothing to it: the one after it is the picture it
/// would have been, with the colours and the plate that were to go with the last.
#[test]
fn a_refused_frame_leaves_the_next_as_it_would_have_been() {
    let device = device(|_| ());
    let moment = Moment::at(54.0);
    let plate = |ink| {
        let mut plate = Surface::new(9, 4).expect("a plate");
        plate.fill(ink);
        Some(plate)
    };
    let (red, blue) = (Color::rgb(250, 3, 12), Color::rgb(4, 30, 240));
    let first = Wanted::whole(WINDOW);
    let second = Wanted {
        graded: false,
        ..first
    };
    let draw = |bench: &mut Bench, words: &mut Words, wanted: &Wanted| {
        let frame = bench.worked_out(&moment, wanted);
        let onto = (bench.canvas.view(), WINDOW);
        bench.engine.draw(&frame, onto, Some(words))?;
        bench.engine.leave(0)
    };
    // The first frame, and its memory, within as much as it takes and as much again.
    let begun = |limit: Option<u64>| {
        let mut bench = Bench::within(&device, limit);
        let targets = bench.engine.passes().targets(WINDOW).expect("images");
        bench.engine.fit(targets);
        let mut words = Words::new((&device, &bench.context), FORMAT).expect("words");
        words.say(plate(red), (7, 5));
        draw(&mut bench, &mut words, &first).expect("drawn");
        (bench, words)
    };
    let (taken, whole) = {
        let (mut bench, mut words) = begun(None);
        let taken = bench.context.memory_used().total();
        words.say(plate(blue), (7, 5));
        draw(&mut bench, &mut words, &second).expect("drawn");
        (taken, bench.seen())
    };

    let (mut bench, mut words) = begun(Some(3 * taken));
    words.say(plate(blue), (7, 5));
    let mut filling = Vec::new();
    let mut size = taken.next_power_of_two();
    while size >= 4096 {
        let desc = tairix_gpu::AllocationDesc {
            size,
            memory_type: 0,
        };
        match bench.context.allocate(&desc) {
            Ok(memory) => filling.push(memory),
            Err(_) => size /= 2,
        }
    }
    let refused = draw(&mut bench, &mut words, &second);
    assert!(refused.is_err_and(Error::wants_memory), "{refused:?}");
    assert!(words.news(), "the plate has yet to be carried");
    drop(filling);
    draw(&mut bench, &mut words, &second).expect("drawn");
    assert!(!words.news());
    assert!(bench.seen() == whole, "the refusal shows");
}
