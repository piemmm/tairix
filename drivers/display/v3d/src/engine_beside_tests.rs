//! What the GPU has in hand at once, on its model: the frames binned beside
//! others being rendered and those that wait, in every order its queues may run
//! them; how far ahead frames are written; what is answered when; and what is
//! lost where one fails.

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use core::iter;

use tairix_abi::Duration64;
use tairix_fuzzseed::Prng;
use tairix_gpu::testing::compute::{Given, SoftwareGpu};
use tairix_gpu::testing::draw::{
    Copied, Drawn, Pictures, Scene, SceneCount, SceneDraw, ScenePass, Shares,
};
use tairix_gpu::{
    Allocation, AllocationDesc, ColourTarget, Context, Error, Format, ImageDimension, Load, Loss,
    Rect, Topology, ViewDimension,
};

use super::pass_tests::{
    cleared, clearing, draw_of, listed, matches, one_pass, ADDING, COVERING, LARGE, NO_WORDS,
    SMALL, WORDS,
};
use super::tests::{rig, rig_with, Rig, DEADLINE};
use super::{Gpu, Phase, Record, ATTEND_EVERY, MAX_JOBS, REST_AFTER_NS};
use crate::compile::image_tests::{image, sampled};
use crate::compile::tests::wgsl;
use crate::engine::lane::MAX_FRAMES;
use crate::gpu_model::{Knobs, Queue};
use crate::hang;
use crate::program::LANES;
use crate::regs;
use crate::scene_tests::{replacing, ONE_SAMPLE};
use Queue::{Binner, Dispatcher, Renderer};

/// Pixels along each side of these scenes' targets, whose stages spell it.
const SIDE: u32 = 32;
const EXTENT: [u32; 2] = [SIDE; 2];

/// Stores and paints what its pixel's cell of a buffer comes to.
const STORES: &str = "
var<immediate> turn: u32;
@group(0) @binding(0) var<storage, read_write> cells: array<u32>;
@fragment fn paint(@builtin(position) at: vec4f) -> @location(0) vec4u {
    let place = vec2u(at.xy);
    let cell = place.y * 32u + place.x;
    cells[cell] = cell * turn + 7u;
    return vec4u(cell & 255u, turn, 1u, 1u);
}";

/// Paints every other pixel what its cell holds.
const PAINTS: &str = "
var<immediate> turn: u32;
@group(0) @binding(0) var<storage, read> cells: array<u32>;
@fragment fn paint(@builtin(position) at: vec4f) -> @location(0) vec4u {
    let place = vec2u(at.xy);
    if ((place.x ^ place.y ^ turn) & 1u) == 0u { discard; }
    return vec4u(cells[place.y * 32u + place.x] & 255u, turn, 2u, 1u);
}";

/// Places a point at the pixel a cell names, and gives it what the cell holds.
const PLACES: &str = "
var<immediate> turn: u32;
@group(0) @binding(0) var<storage, read> cells: array<u32>;
struct Placed {
    @builtin(position) at: vec4f,
    @location(0) @interpolate(flat) tint: vec4u,
}
@vertex fn place(@builtin(vertex_index) i: u32) -> Placed {
    let cell = cells[(i * 31u + turn) % arrayLength(&cells)];
    let at = vec2f(vec2u(cell & 31u, (cell >> 5u) & 31u)) + 0.5;
    return Placed(vec4f(at / 16.0 - 1.0, 0.25, 1.0), vec4u(cell & 255u, i, turn, 1u));
}";
const TINTS: &str = "
@fragment fn paint(@location(0) @interpolate(flat) tint: vec4u) -> @location(0) vec4u {
    return tint;
}";

/// Paints each pixel a texel of a small texture.
const FETCHES: &str = "
@group(0) @binding(0) var seen: texture_2d<f32>;
@fragment fn paint(@builtin(position) at: vec4f) -> @location(0) vec4u {
    return vec4u(textureLoad(seen, vec2u(at.xy) & vec2u(7u), 0) * 255.0);
}";

/// Paints each pixel a texel of a small volume.
const FETCHES_A_SLICE: &str = "
@group(0) @binding(0) var seen: texture_3d<f32>;
@fragment fn paint(@builtin(position) at: vec4f) -> @location(0) vec4u {
    return vec4u(textureLoad(seen, vec3u(vec2u(at.xy) & vec2u(7u), 1u), 0) * 255.0);
}";

/// Places a point by each texel of a small texture, and gives it what that holds.
const PLACES_BY_TEXELS: &str = "
@group(0) @binding(0) var seen: texture_2d<f32>;
struct Placed {
    @builtin(position) at: vec4f,
    @location(0) @interpolate(flat) tint: vec4u,
}
@vertex fn place(@builtin(vertex_index) i: u32) -> Placed {
    let texel = textureLoad(seen, vec2u(i & 7u, i >> 3u), 0);
    let at = floor(texel.xy * 31.0) + 0.5;
    return Placed(vec4f(at / 16.0 - 1.0, 0.25, 1.0), vec4u(texel * 255.0));
}";

/// The points [`PLACES`] and [`PLACES_BY_TEXELS`] place.
const POINTS: u32 = 60;

const INTO_WORDS: [ColourTarget; 1] = [replacing(Format::Rgba32Uint)];
const KEPT: [Load; 1] = [Load::Keep];

/// Four samples a pixel of bytes, which nothing reads back.
const UNREAD: [(Format, bool); 1] = [(Format::Rgba8Uint, false)];
const INTO_BYTES: [ColourTarget; 1] = [replacing(Format::Rgba8Uint)];

/// What the passes of these scenes store in and read from: the buffer the
/// first draw is given, or a buffer or a small texture of a draw's own.
struct Cells {
    none: [Vec<Given>; 1],
    stored: [Vec<Given>; 1],
    own: [Vec<Given>; 1],
    texture: [Vec<Given>; 1],
}

/// The buffer the first draw is given.
const FIRST: [Shares; 1] = [Shares {
    binding: 0,
    draw: 0,
    given: 0,
}];

/// The target copied out into that buffer.
const INTO_FIRST: [Copied; 1] = [Copied {
    target: 0,
    draw: 0,
    given: 0,
}];

/// How a pass after the first reaches cells.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Reaches {
    /// It stores in the first's.
    Stores,
    /// It paints what the first's hold.
    Paints,
    /// It places its points by the first's.
    PlacesByFirst,
    /// It places them by its own.
    PlacesByOwn,
    /// It paints the texels of a texture copied in for it.
    Samples,
    /// It places its points by them.
    PlacesByTexels,
}

impl Cells {
    fn new() -> Self {
        let cells = SIDE * SIDE;
        // As much as the target copied out, four words a pixel.
        let target = 4 * cells as usize;
        let planes = (ImageDimension::D2, ViewDimension::D2);
        let texture = sampled(image(Format::Rgba8Unorm, planes, [8, 8, 1], (1, 1)));
        Self {
            none: [Vec::new()],
            stored: [vec![Given::Buffer(vec![0; target])]],
            own: [vec![Given::Buffer(
                (0..cells).map(|at| at * 37 % cells).collect(),
            )]],
            texture: [vec![Given::Image(texture)]],
        }
    }

    /// The first pass's draw, `turn` in what it stores and paints.
    fn first<'a>(&'a self, turn: &'a [u32; 1]) -> SceneDraw<'a> {
        SceneDraw {
            push: turn,
            given: &self.stored,
            targets: &INTO_WORDS,
            ..draw_of(wgsl(COVERING), Some(wgsl(STORES)), EXTENT)
        }
    }

    /// A later pass's.
    fn later<'a>(&'a self, reaches: Reaches, turn: &'a [u32; 1]) -> SceneDraw<'a> {
        let covers = |fragment| draw_of(wgsl(COVERING), Some(wgsl(fragment)), EXTENT);
        let sharing = |draw| SceneDraw {
            push: turn,
            given: &self.none,
            shares: &FIRST,
            ..draw
        };
        let seeing = |draw| SceneDraw {
            given: &self.texture,
            ..draw
        };
        let draw = match reaches {
            Reaches::Stores => sharing(covers(STORES)),
            Reaches::Paints => sharing(covers(PAINTS)),
            Reaches::PlacesByFirst => sharing(points(PLACES)),
            Reaches::PlacesByOwn => SceneDraw {
                push: turn,
                given: &self.own,
                ..points(PLACES)
            },
            Reaches::Samples => seeing(covers(FETCHES)),
            Reaches::PlacesByTexels => seeing(points(PLACES_BY_TEXELS)),
        };
        SceneDraw {
            targets: &INTO_WORDS,
            ..draw
        }
    }

    /// The first pass and then one for each of `later`, over one target they
    /// each keep, which those of them `copying` names copy into the first's cells
    /// once they have drawn.
    fn scene<'a>(&'a self, turn: &'a [u32; 1], later: &[Reaches], copying: &[usize]) -> Scene<'a> {
        let first = cleared(EXTENT, &NO_WORDS, vec![self.first(turn)]);
        let later = later
            .iter()
            .map(|&reaches| cleared(EXTENT, &KEPT, vec![self.later(reaches, turn)]));
        let passes = iter::once(first).chain(later).enumerate();
        Scene {
            passes: passes
                .map(|(at, pass)| ScenePass {
                    copied: if copying.contains(&at) {
                        &INTO_FIRST
                    } else {
                        &[]
                    },
                    ..pass
                })
                .collect(),
            ..one_pass(EXTENT, (&WORDS, &NO_WORDS), Vec::new())
        }
    }

    /// The first pass, `beside` drawn in it too, and then one for which it waits,
    /// whose many records take far more memory than the first's.
    fn heavy<'a>(&'a self, turn: &'a [u32; 1], beside: Vec<SceneDraw<'a>>) -> Scene<'a> {
        let first = iter::once(self.first(turn)).chain(beside).collect();
        let points = (0..400).map(|_| SceneDraw {
            count: SceneCount::Direct {
                positions: 0..1,
                base_vertex: 0,
                instances: 0..1,
            },
            ..self.later(Reaches::PlacesByFirst, turn)
        });
        Scene {
            passes: vec![
                cleared(EXTENT, &NO_WORDS, first),
                cleared(EXTENT, &KEPT, points.collect()),
            ],
            ..one_pass(EXTENT, (&WORDS, &NO_WORDS), Vec::new())
        }
    }

    /// One pass storing in cells of its own, nothing read back but those: its
    /// job is that one frame.
    fn one_frame<'a>(&'a self, turn: &'a [u32; 1]) -> Scene<'a> {
        let draw = SceneDraw {
            targets: &INTO_BYTES,
            multisample: tairix_gpu::Multisample {
                samples: 4,
                ..ONE_SAMPLE
            },
            ..self.first(turn)
        };
        Scene {
            samples: 4,
            ..one_pass(EXTENT, (&UNREAD, &NO_WORDS), vec![draw])
        }
    }
}

/// The points `vertex` places, each painted its own tint.
fn points<'a>(vertex: &str) -> SceneDraw<'a> {
    SceneDraw {
        topology: Topology::Points,
        count: SceneCount::Direct {
            positions: 0..POINTS,
            base_vertex: 0,
            instances: 0..1,
        },
        ..draw_of(wgsl(vertex), Some(wgsl(TINTS)), EXTENT)
    }
}

/// A GPU running what it is given only as a test has it.
fn late() -> Knobs {
    Knobs {
        late: true,
        ..Knobs::default()
    }
}

impl Rig {
    /// Have the GPU run what it was given on `queues`, and the engine take the
    /// answers.
    fn turn(&mut self, queues: &[Queue]) {
        assert!(self.model.deliver_from(queues), "{queues:?} given work");
        self.step();
    }
}

fn submitted<'a>(context: &Context, scene: Scene<'a>) -> Drawn<'a> {
    scene.draw(context, DEADLINE).expect("submitted")
}

/// The answer to `drawn` so far.
fn answered(drawn: &Drawn<'_>) -> Result<bool, Error> {
    drawn.fence().is_signalled()
}

/// Whatever each pass reads of those before it, and in whatever order the GPU's
/// queues run what they are given, each scene of several queued at once leaves
/// what the software device does.
#[test]
fn frames_run_in_any_order_leave_what_they_would_one_after_another() {
    const ROUNDS: usize = 24;
    let cells = Cells::new();
    let turns = [[3], [5], [11], [13]];
    let later: [([Reaches; 3], &[usize]); 4] = [
        (
            [
                Reaches::PlacesByFirst,
                Reaches::PlacesByOwn,
                Reaches::Stores,
            ],
            &[0],
        ),
        (
            [
                Reaches::PlacesByOwn,
                Reaches::Paints,
                Reaches::PlacesByFirst,
            ],
            &[1, 2],
        ),
        (
            [Reaches::Stores, Reaches::PlacesByFirst, Reaches::Paints],
            &[],
        ),
        (
            [
                Reaches::Samples,
                Reaches::PlacesByTexels,
                Reaches::PlacesByFirst,
            ],
            &[1],
        ),
    ];
    let scenes = || {
        let each = turns.iter().zip(&later);
        each.map(|(turn, (later, copying))| cells.scene(turn, later, copying))
    };
    let software = SoftwareGpu::new(LANES).expect("a software device");
    let expected: Vec<Pictures> = scenes()
        .map(|scene| software.draw(scene).expect("drawn by software"))
        .collect();
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "frames_run_in_any_order_leave_what_they_would_one_after_another",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut beside = 0;
    for round in 0..ROUNDS {
        let mut rig = rig_with(Knobs {
            order: Some(rng.next_u64()),
            ..Knobs::default()
        });
        let context = rig.context();
        let drawn: Vec<Drawn<'_>> = scenes().map(|scene| submitted(&context, scene)).collect();
        rig.settle();
        for (at, (drawn, expected)) in drawn.iter().zip(&expected).enumerate() {
            drawn.fence().wait(Duration64::ZERO).expect("drawn");
            let left = drawn.pictures().expect("read");
            assert!(left == *expected, "round {round}, scene {at}");
        }
        assert_eq!(rig.model.breaches(), [], "round {round}");
        beside += rig.model.counts().beside;
    }
    assert!(beside > 0, "none binned beside another");
}

/// A frame is binned while the one before it is rendered, but where its
/// vertices are placed by what that one stores: what its fragments read or
/// store comes in turn whichever is binned first.
#[test]
fn a_frame_waits_for_the_one_before_it_only_where_its_vertices_read_what_that_stores() {
    let cells = Cells::new();
    let turn = [3];
    for (reaches, beside) in [
        (Reaches::Stores, true),
        (Reaches::Paints, true),
        (Reaches::PlacesByOwn, true),
        (Reaches::PlacesByFirst, false),
    ] {
        let mut rig = rig_with(late());
        let context = rig.context();
        let scene = || cells.scene(&turn, &[reaches], &[]);
        let drawn = submitted(&context, scene());
        rig.step();
        assert_eq!(rig.model.waiting_queues(), [Binner], "{reaches:?}");
        rig.turn(&[Binner]);
        let both: &[Queue] = if beside {
            &[Binner, Renderer]
        } else {
            &[Renderer]
        };
        assert_eq!(rig.model.waiting_queues(), both, "{reaches:?}");
        rig.settle();
        assert_eq!(answered(&drawn), Ok(true));
        let what = format!("{reaches:?}");
        matches(&what, &drawn.pictures().expect("read"), scene());
        assert_eq!(rig.model.breaches(), [], "{reaches:?}");
    }
}

/// A copy out runs behind what draws its picture, its frame binned beside that
/// being rendered, and a frame whose vertices are placed by what the copy lands
/// waits until it has.
#[test]
fn a_frame_waits_for_a_copy_out_only_where_its_vertices_read_what_it_lands() {
    let cells = Cells::new();
    let turn = [3];
    for (reaches, beside) in [
        (Reaches::PlacesByFirst, false),
        (Reaches::PlacesByOwn, true),
    ] {
        let mut rig = rig_with(late());
        let context = rig.context();
        let scene = || cells.scene(&turn, &[reaches], &[0]);
        let drawn = submitted(&context, scene());
        rig.step();
        rig.turn(&[Binner]);
        assert_eq!(rig.model.waiting_queues(), [Binner, Renderer], "the copy");
        rig.turn(&[Binner]);
        rig.turn(&[Renderer]);
        let left: &[Queue] = if beside {
            &[Binner, Renderer]
        } else {
            &[Renderer]
        };
        assert_eq!(rig.model.waiting_queues(), left, "{reaches:?}");
        rig.settle();
        assert_eq!(answered(&drawn), Ok(true));
        let what = format!("copied out, then {reaches:?}");
        matches(&what, &drawn.pictures().expect("read"), scene());
        assert_eq!(rig.model.breaches(), [], "{reaches:?}");
    }
}

/// A texture is copied in by a frame, and what samples it is binned beside that but
/// where its vertices are placed by its texels.
#[test]
fn a_frame_waits_for_its_texture_only_where_its_vertices_sample_it() {
    let cells = Cells::new();
    let turn = [3];
    for (reaches, beside) in [(Reaches::Samples, true), (Reaches::PlacesByTexels, false)] {
        let scene = || {
            let draw = cells.later(reaches, &turn);
            one_pass(EXTENT, (&WORDS, &NO_WORDS), vec![draw])
        };
        let mut rig = rig_with(late());
        let context = rig.context();
        let drawn = submitted(&context, scene());
        rig.step();
        assert_eq!(rig.model.waiting_queues(), [Binner], "the copy in");
        rig.turn(&[Binner]);
        let left: &[Queue] = if beside {
            &[Binner, Renderer]
        } else {
            &[Renderer]
        };
        assert_eq!(rig.model.waiting_queues(), left, "{reaches:?}");
        rig.settle();
        assert_eq!(answered(&drawn), Ok(true));
        assert_eq!(rig.model.counts().dispatches, 0);
        let what = format!("{reaches:?}");
        matches(&what, &drawn.pictures().expect("read"), scene());
        assert_eq!(rig.model.breaches(), [], "{reaches:?}");
    }
}

/// A compute job, as a volume's texels are copied in by, runs with nothing
/// beside it, and nothing of its context's is given back under it.
#[test]
fn a_compute_job_runs_with_nothing_beside_it() {
    let cells = Cells::new();
    let turn = [3];
    let planes = (ImageDimension::D3, ViewDimension::D3);
    let volume = sampled(image(Format::Rgba8Unorm, planes, [8, 8, 2], (1, 1)));
    let seen = [vec![Given::Image(volume)]];
    let mut rig = rig_with(late());
    let context = rig.context();
    let later = [Reaches::PlacesByOwn, Reaches::Paints];
    let scene = || {
        let mut scene = cells.scene(&turn, &later, &[]);
        let fetches = SceneDraw {
            given: &seen,
            targets: &INTO_WORDS,
            ..draw_of(wgsl(COVERING), Some(wgsl(FETCHES_A_SLICE)), EXTENT)
        };
        scene.passes.push(cleared(EXTENT, &KEPT, vec![fetches]));
        scene
    };
    let mut own = Some(allocated(&context, 4096).expect("memory"));
    let scenes = [(); 2].map(|()| submitted(&context, scene()));
    rig.step();
    let (mut dispatched, mut both) = (0, 0);
    while !rig.model.waiting_queues().is_empty() {
        let waiting = rig.model.waiting_queues();
        if waiting.contains(&Dispatcher) {
            assert_eq!(waiting, [Dispatcher]);
            dispatched += 1;
            if own.take().is_some() {
                let carves = rig.model.carves();
                rig.step();
                assert_eq!(rig.model.carves(), carves, "it may be reached");
            }
        }
        both += u32::from(waiting == [Binner, Renderer]);
        rig.turn(&waiting);
    }
    assert!(dispatched >= 2, "each scene's volume is copied in");
    assert!(both > 0);
    assert_eq!(scenes.each_ref().map(answered), [Ok(true); 2]);
    assert_eq!(rig.model.breaches(), []);
}

/// A job is answered as its own last frame is rendered, whatever of the next is
/// in hand behind it.
#[test]
fn a_job_is_answered_as_its_own_last_frame_ends() {
    let cells = Cells::new();
    let turn = [3];
    let mut rig = rig_with(late());
    let context = rig.context();
    let jobs = [(); 2].map(|()| submitted(&context, cells.one_frame(&turn)));
    let answers = || jobs.each_ref().map(answered);
    rig.step();
    rig.turn(&[Binner]);
    assert_eq!(rig.model.waiting_queues(), [Binner, Renderer]);
    rig.turn(&[Binner]);
    assert_eq!(
        rig.model.waiting_queues(),
        [Renderer],
        "the second is binned"
    );
    assert_eq!(answers(), [Ok(false); 2]);
    rig.turn(&[Renderer]);
    assert_eq!(answers(), [Ok(true), Ok(false)]);
    assert_eq!(rig.model.waiting_queues(), [Renderer], "the second's");
    rig.turn(&[Renderer]);
    assert_eq!(answers(), [Ok(true); 2]);
    // What each stored is in memory by its answer.
    for job in &jobs {
        job.pictures().expect("read");
    }
    assert_eq!(rig.model.breaches(), []);
}

/// As many jobs of a context as the engine holds are in hand at once, the next
/// taken as the oldest is answered, which is once the renderer has its next.
#[test]
fn no_more_jobs_are_in_hand_than_the_engine_holds() {
    let cells = Cells::new();
    let turn = [3];
    let mut rig = rig_with(late());
    let context = rig.context();
    let jobs: Vec<Drawn<'_>> = (0..2 * MAX_JOBS)
        .map(|_| submitted(&context, cells.one_frame(&turn)))
        .collect();
    rig.step();
    for done in 0..jobs.len() {
        while rig.model.waiting_queues().contains(&Binner) {
            rig.turn(&[Binner]);
        }
        let left = jobs.len() - done;
        assert_eq!(rig.model.unrendered(), left.min(MAX_JOBS), "after {done}");
        let before = rig.model.counts();
        rig.turn(&[Renderer]);
        let after = rig.model.counts();
        assert_eq!(
            after.nudges > before.nudges,
            left > MAX_JOBS,
            "one handed over"
        );
        assert_eq!(after.idle_nudges, before.idle_nudges, "after {done}");
        let answers = jobs.iter().filter(|job| answered(job) == Ok(true));
        assert_eq!(answers.count(), done + 1);
    }
    assert_eq!(rig.model.breaches(), []);
}

/// Frames are written ahead as far as their context's limit has room for them,
/// and no more of them than the engine takes.
#[test]
fn frames_are_written_ahead_as_far_as_their_memory_and_the_engine_have_room() {
    let mut rig = rig_with(late());
    let ahead = |rig: &mut Rig, context: &Context, scene: Scene<'_>| {
        let drawn = submitted(context, scene);
        rig.step();
        while rig.model.waiting_queues().contains(&Binner) {
            rig.turn(&[Binner]);
        }
        let ahead = rig.model.unrendered();
        rig.settle();
        assert_eq!(answered(&drawn), Ok(true));
        ahead
    };
    let context = rig.context();
    let large = || clearing(LARGE, 2 * MAX_FRAMES);
    assert_eq!(ahead(&mut rig, &context, large()), MAX_FRAMES);

    let limit = rig.exactly(large);
    let frame = {
        let mut rig = super::tests::rig();
        let context = rig.context();
        let bare = rig.model.carved_bytes();
        (rig.rested(&context, large()).carved - bare) as u64
    };
    for beside in 0..4 {
        // A page for each kind what is made is rounded up to.
        let roomy = rig.limited(limit + beside * frame + 2 * 4096);
        let ahead = ahead(&mut rig, &roomy, large());
        assert_eq!(ahead as u64, 1 + beside, "{beside} more of {frame}");
    }
    assert_eq!(rig.model.breaches(), []);
}

/// Writing frames ahead costs a context none of its work: whatever its limit and
/// what its binners ask for, and in whatever order the GPU's queues run them, what
/// it draws one frame at a time it draws with others beside, but for the few pages
/// more that lists in other blocks waste, one a block.
#[test]
fn a_context_draws_beside_what_it_draws_one_frame_at_a_time_whatever_its_limit() {
    const LIMITS: u64 = 24;
    const WASTED: u64 = 4 * 4096;
    let cells = Cells::new();
    let turn = [3];
    let later = [Reaches::PlacesByOwn, Reaches::Stores, Reaches::Paints];
    let scene = || cells.scene(&turn, &later, &[0, 2]);
    let expected = SoftwareGpu::new(LANES)
        .expect("a software device")
        .draw(scene())
        .expect("drawn by software");
    let least = rig().exactly(scene);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "a_context_draws_beside_what_it_draws_one_frame_at_a_time_whatever_its_limit",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let (mut starved, mut drawn, mut beside) = (0, 0, 0);
    for pages in 0..LIMITS {
        let lists_bytes = 20_000 + rng.next_u32() % 130_000;
        let asking = Knobs {
            lists_bytes,
            ..Knobs::default()
        };
        // From too little for what one frame's lists come to, to more than enough.
        let limit = least + u64::from(lists_bytes & !4095) + 4096 * pages - 4096 * LIMITS / 3;
        let mut alone = rig_with(asking);
        alone.engine = alone.engine.one_frame_at_a_time();
        let context = alone.limited(limit - WASTED);
        let enough = alone.draw_in(&context, scene()).is_ok();
        assert_eq!(alone.model.counts().beside, 0);
        for _ in 0..2 {
            let mut rig = rig_with(Knobs {
                order: Some(rng.next_u64()),
                ..asking
            });
            let context = rig.limited(limit);
            let left = rig.draw_in(&context, scene());
            let what = format!("{lists_bytes} in {limit} of {least}");
            assert!(left.is_ok() || !enough, "{what}: {:?}", left.err());
            assert!(left.is_err() || left == Ok(expected.clone()), "{what}");
            assert_eq!(rig.model.breaches(), [], "{what}");
            beside += rig.model.counts().beside;
        }
        starved += usize::from(!enough);
        drawn += usize::from(enough);
    }
    assert!(starved > 0 && drawn > 0 && beside > 0, "{starved}, {drawn}");
}

/// Nor does it where it is the machine that is short of memory: what it has room
/// for one frame at a time, it has for them beside each other.
#[test]
fn a_context_draws_beside_what_it_draws_one_frame_at_a_time_whatever_the_machine_has() {
    let cells = Cells::new();
    let turn = [3];
    let later = [Reaches::PlacesByOwn, Reaches::Stores, Reaches::Paints];
    let scene = || cells.scene(&turn, &later, &[0, 2]);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "a_context_draws_beside_what_it_draws_one_frame_at_a_time_whatever_the_machine_has",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    // With `pages` more than are carved as the scene is submitted.
    let draws = |pages: usize, order: Option<u64>| {
        let mut rig = rig_with(Knobs {
            order,
            ..Knobs::default()
        });
        if order.is_none() {
            rig.engine = rig.engine.one_frame_at_a_time();
        }
        let context = rig.context();
        let drawn = submitted(&context, scene());
        rig.model.set(Knobs {
            most_carved: Some(rig.model.carved_bytes() + pages * 4096),
            order,
            ..Knobs::default()
        });
        rig.settle();
        let what = format!("{pages} pages, {order:?}");
        assert_eq!(rig.model.breaches(), [], "{what}");
        let done = answered(&drawn) == Ok(true);
        if done {
            matches(&what, &drawn.pictures().expect("read"), scene());
        }
        (done, rig.model.counts().beside)
    };
    let least = (0..1000).find(|&pages| draws(pages, None).0);
    let least = least.expect("enough");
    assert!(least > 2, "{least}");
    let mut beside = 0;
    for pages in least..3 * least {
        for _ in 0..2 {
            let (done, run) = draws(pages, Some(rng.next_u64()));
            assert!(done, "{pages} pages, where {least} do");
            beside += run;
        }
    }
    assert!(beside > 0, "none binned beside another");
}

/// What is refused its place waits for the frame that was the oldest as it was
/// looked at, not for one that is only since that was rendered.
#[test]
fn what_is_refused_its_place_waits_for_the_frame_oldest_as_it_was_looked_at() {
    let cells = Cells::new();
    let turn = [3];
    let mut rig = rig_with(late());
    let context = rig.context();
    let scene = cells.scene(&turn, &[Reaches::Stores, Reaches::Paints], &[]);
    let _drawn = submitted(&context, scene);
    rig.step();
    let Gpu::Up { lane, .. } = &mut rig.engine.gpu else {
        panic!("the GPU is up");
    };
    let first = lane.oldest();
    assert!(lane.hold(first) && lane.holds());
    lane.frames.discard_front(1);
    assert!(!lane.holds());
    assert!(!lane.hold(first), "rendered as it was looked at");
    assert!(lane.hold(lane.oldest()));
    lane.frames.clear();
    assert!(!lane.hold(lane.oldest()), "for none");
}

/// A binner refused memory while frames before its own are in hand takes what the
/// first of them to be rendered had.
#[test]
fn a_binner_waits_for_what_the_first_frame_rendered_before_it_had() {
    let cells = Cells::new();
    let turn = [3];
    let mut rig = rig_with(late());
    let context = rig.context();
    let jobs = [(); 3].map(|()| submitted(&context, cells.one_frame(&turn)));
    rig.step();
    rig.turn(&[Binner]);
    rig.turn(&[Binner]);
    assert_eq!(rig.model.waiting_queues(), [Binner, Renderer], "the third");
    rig.model.set(Knobs {
        out_of_memory: 1,
        refuse_carves: u8::MAX,
        ..late()
    });
    rig.turn(&[Binner]);
    assert_eq!(rig.model.waiting_queues(), [Renderer], "left asking");
    rig.turn(&[Renderer]);
    let both = [Binner, Renderer];
    assert_eq!(
        rig.model.waiting_queues(),
        both,
        "binned on as the second is drawn"
    );
    rig.settle();
    assert_eq!(jobs.each_ref().map(answered), [Ok(true); 3]);
    assert_eq!(rig.model.counts().overflows, 1);
    assert_eq!(rig.model.breaches(), []);
}

/// A binner refused memory with no frame before its own takes what one written
/// behind it had, which is written again once its own is rendered.
#[test]
fn a_binner_takes_what_a_frame_written_behind_it_had() {
    let cells = Cells::new();
    let turn = [3];
    let mut rig = rig_with(late());
    let context = rig.context();
    let jobs = [(); 2].map(|()| submitted(&context, cells.one_frame(&turn)));
    rig.step();
    rig.model.set(Knobs {
        out_of_memory: 1,
        refuse_carves: u8::MAX,
        ..late()
    });
    let made = rig.model.counts().carves;
    rig.turn(&[Binner]);
    assert_eq!(rig.model.waiting_queues(), [Binner], "asked and given");
    assert_eq!(rig.model.counts().overflows, 0);
    rig.turn(&[Binner]);
    assert_eq!(
        rig.model.waiting_queues(),
        [Renderer],
        "none written behind"
    );
    rig.settle();
    assert_eq!(jobs.each_ref().map(answered), [Ok(true); 2]);
    assert_eq!(rig.model.counts().overflows, 2);
    assert_eq!(rig.model.counts().carves, made, "none made");
    assert_eq!(
        rig.logged(|record| matches!(record, Record::Reset { .. })),
        0
    );
    assert_eq!(rig.model.breaches(), []);
}

/// `bytes` of `context`'s own.
fn allocated(context: &Context, bytes: u64) -> Result<Allocation, Error> {
    context.allocate(&AllocationDesc {
        size: bytes,
        memory_type: 0,
    })
}

/// How many things let go the engine has yet to give back.
fn waiting(rig: &Rig) -> usize {
    rig.shared().work.lock().waiting()
}

/// What a machine with no memory for more carves than those alive refuses.
fn full(rig: &Rig) -> Knobs {
    Knobs {
        most_carved: Some(rig.model.carved_bytes()),
        ..rig.model.knobs()
    }
}

/// Memory let go is given back only while the GPU runs nothing, so while any
/// waits no job begins beside another, and the next do once it is given back.
#[test]
fn no_job_begins_beside_another_while_memory_let_go_waits() {
    let cells = Cells::new();
    let turn = [3];
    let held = [false, true].map(|let_go| {
        let mut rig = rig_with(late());
        let context = rig.context();
        let mut own = Some(allocated(&context, 4096).expect("memory"));
        let first = submitted(&context, cells.one_frame(&turn));
        rig.step();
        if let_go {
            own = None;
        }
        let next = [(); 2].map(|()| submitted(&context, cells.one_frame(&turn)));
        rig.turn(&[Binner]);
        let beside = [Binner, Renderer];
        let both: &[Queue] = if let_go { &[Renderer] } else { &beside };
        assert_eq!(rig.model.waiting_queues(), both, "let go: {let_go}");
        if let_go {
            rig.turn(&[Renderer]);
            assert_eq!(rig.model.waiting_queues(), [Binner], "given back");
            rig.turn(&[Binner]);
            assert_eq!(rig.model.waiting_queues(), beside, "the last two");
        }
        rig.rest();
        assert_eq!(answered(&first), Ok(true));
        assert_eq!(next.each_ref().map(answered), [Ok(true); 2]);
        assert_eq!(rig.model.breaches(), []);
        let held = rig.model.carves();
        drop(own);
        held
    });
    assert_eq!(held[1], held[0] - 1, "what was let go is given back");
}

/// What a context lets go goes at once while another's work runs, and holds none
/// of that back: its jobs begin beside each other all the same.
#[test]
fn a_context_s_memory_goes_while_another_s_jobs_run_beside_each_other() {
    let cells = Cells::new();
    let turn = [3];
    let mut rig = rig_with(late());
    let (running, other) = (rig.context(), rig.context());
    let own = [(); 2].map(|()| allocated(&other, 4096).expect("memory"));
    let mut jobs = vec![submitted(&running, cells.one_frame(&turn))];
    rig.step();
    for own in own {
        drop(own);
        assert_eq!(waiting(&rig), 1);
        jobs.push(submitted(&running, cells.one_frame(&turn)));
        rig.turn(&[Binner]);
        assert_eq!(waiting(&rig), 0, "given back");
        assert_eq!(rig.model.waiting_queues(), [Binner, Renderer]);
    }
    let gone = rig.model.domains();
    drop(other);
    rig.step();
    assert_eq!(rig.model.domains(), gone - 1, "its context too");
    rig.settle();
    assert!(jobs.iter().all(|job| answered(job) == Ok(true)));
    assert_eq!(rig.model.breaches(), []);
}

/// However much one program lets go at once, another's work begins and the GPU is
/// looked at as it goes, a thing each step, and what a third lets go after it goes in
/// its turn. The program's own work begins only once all of it has.
#[test]
fn what_one_program_lets_go_holds_up_no_other() {
    const MUCH: usize = 40;
    let cells = Cells::new();
    let turn = [3];
    let mut rig = rig_with(late());
    let [running, other, third] = [(); 3].map(|()| rig.context());
    let much = [(); MUCH].map(|()| allocated(&other, 4096).expect("memory"));
    let little = allocated(&third, 4096).expect("memory");
    drop(much);
    drop(little);
    let jobs = [&running, &other].map(|context| submitted(context, cells.one_frame(&turn)));
    let mut left = MUCH + 1;
    let mut stepped = |rig: &mut Rig| {
        assert!(rig.engine.step(), "{left}: more to do");
        left -= 1;
        assert_eq!(waiting(rig), left);
        left
    };
    stepped(&mut rig);
    assert_eq!(rig.model.waiting_queues(), [Binner], "begun at once");
    stepped(&mut rig);
    assert_eq!(third.memory_used().allocations, 0, "in its turn");
    for queue in [Binner, Renderer] {
        assert_eq!(answered(&jobs[0]), Ok(false));
        rig.model.deliver_from(&[queue]);
        stepped(&mut rig);
    }
    assert_eq!(answered(&jobs[0]), Ok(true));
    while stepped(&mut rig) > 0 {
        assert!(rig.model.waiting_queues().is_empty(), "of its own");
    }
    rig.settle();
    assert_eq!(answered(&jobs[1]), Ok(true));
    assert_eq!(rig.model.breaches(), []);
}

/// A job waits for what its own context had let go as it came to be the next, and not
/// for what that lets go meanwhile, however fast: that waits for the job.
#[test]
fn a_job_waits_only_for_what_was_let_go_before_it_was_the_next() {
    let cells = Cells::new();
    let turn = [3];
    let mut rig = rig_with(late());
    let context = rig.context();
    let own = [(); 8].map(|()| allocated(&context, 4096).expect("memory"));
    let mut own = own.into_iter();
    let before = 3;
    own.by_ref().take(before).for_each(drop);
    let job = submitted(&context, cells.one_frame(&turn));
    for step in 0..before {
        assert!(rig.engine.step());
        assert!(rig.model.waiting_queues().is_empty(), "{step}");
        drop(own.next());
        assert_eq!(waiting(&rig), before, "one goes as one comes");
    }
    assert!(rig.engine.step());
    assert_eq!(rig.model.waiting_queues(), [Binner], "begun");
    drop(own);
    rig.settle();
    assert_eq!(answered(&job), Ok(true));
    assert_eq!(waiting(&rig), 0);
    assert_eq!(rig.model.breaches(), []);
}

/// What a job waits for is its own context's, though the watchdog lost another that
/// was the next before it, waiting for what that had let go.
#[test]
fn a_job_waits_for_its_own_context_s_whichever_was_the_next_before_it() {
    let cells = Cells::new();
    let turn = [3];
    let mut rig = rig_with(late());
    let contexts = [(); 2].map(|()| rig.context());
    let own = contexts
        .each_ref()
        .map(|context| [(); 2].map(|()| allocated(context, 4096).expect("memory")));
    let jobs = contexts
        .each_ref()
        .map(|context| submitted(context, cells.one_frame(&turn)));
    let [first, second] = own;
    drop(first);
    assert!(rig.engine.step());
    assert!(rig.model.waiting_queues().is_empty(), "it waits");
    drop(second);
    rig.overrun();
    while waiting(&rig) > 0 {
        assert!(rig.engine.step());
        assert!(rig.model.waiting_queues().is_empty(), "so does the next");
    }
    rig.settle();
    let lost = Err(Error::Lost(Loss::Overran));
    assert_eq!(jobs.each_ref().map(answered), [lost, Ok(true)]);
    assert_eq!(rig.model.breaches(), []);
}

/// A job is taken in hand only once nothing of those before it is left to begin, so
/// what its context lets go while they are still being written goes before it.
#[test]
fn what_is_let_go_while_a_job_is_still_written_goes_before_the_next() {
    let cells = Cells::new();
    let turn = [3];
    let mut rig = rig_with(late());
    let context = rig.context();
    let own = allocated(&context, 4096).expect("memory");
    // More frames than are in hand at once.
    let long = submitted(&context, clearing(SMALL, MAX_FRAMES + 2));
    let next = submitted(&context, cells.one_frame(&turn));
    rig.step();
    drop(own);
    while answered(&long) == Ok(false) {
        assert_eq!(waiting(&rig), 1);
        let queues = rig.model.waiting_queues();
        rig.turn(&queues);
    }
    assert_eq!((waiting(&rig), answered(&next)), (0, Ok(false)));
    rig.settle();
    assert_eq!(answered(&next), Ok(true));
    assert_eq!(rig.model.breaches(), []);
}

/// Only the jobs of the context whose domain is current are taken in hand beside
/// what is, and no more than there is room for, whatever is handed over.
#[test]
fn no_other_context_s_job_nor_one_too_many_is_taken_in_hand() {
    let cells = Cells::new();
    let turn = [3];
    let mut rig = rig_with(late());
    let (running, other) = (rig.context(), rig.context());
    // Answered before they are begun, so that others are handed over beside them.
    let [(_, strange), (_, spare)] = [&other, &running].map(|context| {
        let drawn = submitted(context, cells.one_frame(&turn));
        let job = rig.queued();
        job.answer(Ok(()));
        (drawn, job)
    });
    let mut jobs = vec![submitted(&running, cells.one_frame(&turn))];
    rig.step();
    rig.shared().work.lock().jobs.push_back(strange);
    rig.turn(&[Binner]);
    assert_eq!(rig.model.waiting_queues(), [Renderer], "nothing beside it");
    drop(rig.queued());
    for _ in 1..MAX_JOBS {
        jobs.push(submitted(&running, cells.one_frame(&turn)));
    }
    rig.step();
    rig.shared().work.lock().jobs.push_back(spare);
    rig.step();
    assert_eq!(rig.shared().work.lock().jobs.len(), 1, "no room for it");
    rig.settle();
    assert!(jobs.iter().all(|job| answered(job) == Ok(true)));
    assert_eq!(rig.model.breaches(), []);
}

/// Contexts gone end one a step, in the order they went.
#[test]
fn contexts_gone_end_one_a_step_in_the_order_they_went() {
    let mut rig = rig();
    let (first, second) = (rig.context(), rig.context());
    rig.rested(&first, clearing(SMALL, 1));
    let (carves, domains) = (rig.model.carves(), rig.model.domains());
    drop(first);
    drop(second);
    // The second drew nothing, so holds its arena and programs alone.
    for (left, ended) in [(2, 1), (0, 2)] {
        assert!(rig.engine.step());
        assert_eq!(rig.model.carves(), left, "of {carves}");
        assert_eq!(domains - rig.model.domains(), ended);
    }
    assert_eq!(rig.model.breaches(), []);
}

/// However many jobs a program has queued, what another lets go goes meanwhile.
#[test]
fn a_program_s_jobs_hold_up_nothing_another_lets_go() {
    let cells = Cells::new();
    let turn = [3];
    let mut rig = rig();
    let (running, other) = (rig.context(), rig.context());
    let own = [(); 3].map(|()| allocated(&other, 4096).expect("memory"));
    let jobs = [(); 12].map(|()| submitted(&running, cells.one_frame(&turn)));
    drop(own);
    let drawn = || jobs.iter().filter(|job| answered(job) == Ok(true)).count();
    for left in (0..3).rev() {
        assert!(rig.engine.step());
        assert_eq!(waiting(&rig), left);
    }
    assert!((1..jobs.len()).contains(&drawn()), "{}", drawn());
    rig.settle();
    assert_eq!(drawn(), jobs.len());
    assert_eq!(rig.model.breaches(), []);
}

/// What contexts can do without goes one's at a time as the clocks come to rest, so
/// a job that comes meanwhile begins first, and what others keep then stays.
#[test]
fn a_job_that_comes_as_the_clocks_rest_begins_before_all_that_goes_has() {
    let mut rig = rig();
    let contexts = [(); 3].map(|()| rig.context());
    let kept = contexts
        .each_ref()
        .map(|context| rig.pass(context, clearing(LARGE, MAX_FRAMES)).carves);
    let [.., all] = kept;
    rig.model.advance(REST_AFTER_NS);
    assert!(rig.engine.step());
    assert_eq!(rig.engine.rests_at(), None, "at rest");
    assert!(rig.engine.step());
    let own = all - rig.model.carves();
    assert!(own > 0, "the first's");
    // Its picture is copied out beside it, in as much again.
    let passed = rig.pass(&contexts[0], clearing(LARGE, 1));
    assert_eq!(passed.carves, all, "none of the others'");
    rig.rest();
    assert_eq!(all - rig.model.carves(), 3 * own);
    assert_eq!(rig.model.breaches(), []);
}

/// What a context can do without stays while the GPU may run its work on, a reset
/// having been refused, however long the clocks have rested, and goes at their next
/// rest once one has stopped it.
#[test]
fn what_a_refused_reset_leaves_running_loses_nothing_it_keeps() {
    let cells = Cells::new();
    let turn = [3];
    let mut rig = rig();
    let context = rig.context();
    let passes = || clearing(LARGE, MAX_FRAMES);
    let resting = rig.rested(&context, passes());
    let kept = rig.pass(&context, passes());
    assert!(kept.carves > resting.carves);
    rig.model.set(Knobs {
        hang: true,
        refuse_holds: 1,
        ..Knobs::default()
    });
    let hung = submitted(&context, cells.one_frame(&turn));
    rig.step();
    rig.overrun();
    rig.settle();
    assert_eq!(answered(&hung), Err(Error::Lost(Loss::Overran)));
    rig.model.set(Knobs::default());
    let held = rig.model.carves();
    rig.rest();
    assert_eq!(rig.model.carves(), held, "it may run on");
    drop(hung);
    let next = rig.context();
    rig.rested(&next, clearing(SMALL, 1));
    // The next's arena and programs, and what one frame of its lies in.
    assert_eq!(rig.model.carves(), resting.carves + 4);
    assert_eq!(rig.model.breaches(), []);
    drop((context, next));
}

/// What a context can do without goes while another's work runs, as soon as its
/// own limit needs the room, the kernel refuses it memory or the machine is short.
#[test]
fn what_a_context_can_do_without_goes_while_another_s_work_runs() {
    #[derive(Copy, Clone, Debug, Eq, PartialEq)]
    enum Needs {
        Limit,
        Kernel,
        Machine,
    }
    let cells = Cells::new();
    let turn = [3];
    let passes = || clearing(LARGE, MAX_FRAMES);
    for needs in [Needs::Limit, Needs::Kernel, Needs::Machine] {
        let mut rig = rig_with(late());
        let limit = rig.exactly(passes) + (16 << 20);
        let (running, other) = (rig.context(), rig.limited(limit));
        let resting = rig.rested(&other, passes());
        let kept = rig.pass(&other, passes());
        let spare = kept.carves - resting.carves;
        assert!(spare > 0, "for frames beside each other");
        let work = submitted(&running, cells.one_frame(&turn));
        rig.step();
        let before = rig.model.carves();
        let mut own = None;
        match needs {
            Needs::Limit => {
                let left = limit - other.memory_used().total();
                own = allocated(&other, left / 4096 * 4096 - 4096).ok();
                assert!(own.is_some());
            }
            Needs::Kernel => {
                rig.model.set(full(&rig));
                assert!(allocated(&other, 4096).is_err());
            }
            Needs::Machine => rig.model.set(Knobs {
                scarce: true,
                ..late()
            }),
        }
        rig.step();
        assert_eq!(rig.model.waiting_queues(), [Binner], "still running");
        let held = rig.model.carves() - usize::from(own.is_some());
        assert_eq!(before - held, spare, "{needs:?}");
        rig.settle();
        assert_eq!(answered(&work), Ok(true), "{needs:?}");
        assert_eq!(rig.model.breaches(), [], "{needs:?}");
    }
}

/// A context's jobs begin beside its own alone, and in their turn with another
/// context's.
#[test]
fn a_context_s_work_waits_for_another_s_and_its_turn() {
    let cells = Cells::new();
    let turn = [3];
    let mut rig = rig_with(late());
    let [one, other] = [(); 2].map(|()| rig.context());
    let jobs = [&one, &other, &one].map(|context| submitted(context, cells.one_frame(&turn)));
    rig.step();
    for done in 0..jobs.len() {
        assert_eq!(rig.model.waiting_queues(), [Binner], "after {done}");
        rig.turn(&[Binner]);
        assert_eq!(rig.model.waiting_queues(), [Renderer], "after {done}");
        rig.turn(&[Renderer]);
        let answers = jobs.each_ref().map(answered);
        assert_eq!(answers, core::array::from_fn(|at| Ok(at <= done)));
    }
    assert_eq!(rig.model.breaches(), []);
}

/// A frame that cannot be written loses its context once those before it in
/// hand are drawn, the GPU not reset and the frame not written again meanwhile,
/// whether the kernel or the context's limit refuses it. What another context can
/// do without makes way only where it is the kernel.
#[test]
fn a_frame_that_cannot_be_written_lets_those_before_it_end() {
    let cells = Cells::new();
    let turn = [3];
    let indices: Vec<u8> = (0..8u16).flat_map(u16::to_le_bytes).collect();
    for by_limit in [false, true] {
        // The last many indices past the buffer's, which a list of its own is made
        // for once much of the frame is written.
        let mut past = [[8, 1, 0, 0, 0]; 40];
        past[39][0] = 60_000;
        let points = (Topology::Points, false);
        let submitted_in = |context: &Context| {
            let format = tairix_gpu::IndexFormat::U16;
            [
                cells.one_frame(&turn),
                listed(points, (format, &indices), &past, &ADDING),
                cells.one_frame(&turn),
            ]
            .map(|scene| submitted(context, scene))
        };
        let mut rig = rig_with(late());
        let other = rig.context();
        let kept = rig.pass(&other, clearing(LARGE, MAX_FRAMES)).carved;
        let context = if by_limit {
            // Room for the frames and not for the list.
            let limit = rig.exactly_for(submitted_in) + (16 << 12);
            rig.limited(limit)
        } else {
            rig.context()
        };
        let [first, refused, after] = submitted_in(&context);
        rig.model.set(Knobs {
            refuse_carves: if by_limit { 0 } else { u8::MAX },
            carves_first: 4,
            ..late()
        });
        let before = rig.model.counts();
        rig.step();
        let written = rig.model.counts();
        let what = "what the first two lie in, and no list for the second";
        assert_eq!(written.carves - before.carves, 4, "{what}: {by_limit}");
        assert_eq!(answered(&refused), Ok(false), "the first is in hand");
        rig.turn(&[Binner]);
        let after_it = rig.model.counts();
        assert_eq!(after_it.writes, written.writes, "written again: {by_limit}");
        rig.settle();
        assert_eq!(answered(&first), Ok(true));
        let lost = Err(Error::Lost(Loss::OutOfMemory));
        assert_eq!([&refused, &after].map(answered), [lost; 2]);
        let reset = |record: &Record| matches!(record, Record::Reset { .. });
        assert_eq!(rig.logged(reset), 0, "{by_limit}");
        assert_eq!(rig.model.breaches(), [], "{by_limit}");
        rig.model.set(late());
        drop((first, refused, after, context));
        rig.settle();
        let left = rig.model.carved_bytes();
        assert_eq!(left == kept, by_limit, "{left} of {kept}");
    }
}

/// A job whose next frame cannot be written is answered only once those of it in
/// hand are rendered.
#[test]
fn a_job_that_fails_is_answered_once_what_is_in_hand_of_it_ends() {
    let cells = Cells::new();
    let turn = [3];
    // More vertices than the GPU draws at once.
    let past = [u32::MAX, 1, 0, 0, 0];
    let mut scene = cells.scene(&turn, &[], &[]);
    let draw = SceneDraw {
        count: SceneCount::Indirect {
            records: &past,
            count: 1,
            stride: 20,
        },
        ..cells.later(Reaches::Stores, &turn)
    };
    scene.passes.push(cleared(EXTENT, &KEPT, vec![draw]));
    let mut rig = rig_with(late());
    let context = rig.context();
    let job = submitted(&context, scene);
    rig.step();
    for queue in [Binner, Renderer] {
        assert_eq!(rig.model.waiting_queues(), [queue]);
        assert_eq!(answered(&job), Ok(false), "{queue:?}");
        rig.turn(&[queue]);
    }
    assert_eq!(answered(&job), Err(Error::Lost(Loss::Fault)));
    let reset = |record: &Record| matches!(record, Record::Reset { .. });
    assert_eq!(rig.logged(reset), 0);
    assert_eq!(rig.model.breaches(), []);
}

/// Another context's work, which is handed over as the watchdog answers what
/// runs, waits for the reset that stops that.
#[test]
fn another_context_s_work_waits_for_the_reset_of_what_the_watchdog_lost() {
    let cells = Cells::new();
    let turn = [3];
    let mut rig = rig_with(late());
    let contexts = [(); 2].map(|()| rig.context());
    let jobs = contexts
        .each_ref()
        .map(|context| submitted(context, cells.one_frame(&turn)));
    rig.step();
    assert_eq!(rig.model.waiting_queues(), [Binner]);
    rig.overrun();
    rig.settle();
    let lost = Err(Error::Lost(Loss::Overran));
    assert_eq!(jobs.each_ref().map(answered), [lost, Ok(true)]);
    let reset = |record: &Record| matches!(record, Record::Reset { .. });
    assert_eq!(rig.logged(reset), 1);
    assert_eq!(rig.model.breaches(), []);
}

/// What a context keeps is free to be taken again after a reset, whoever's work
/// that stopped.
#[test]
fn a_reset_leaves_what_another_context_keeps_to_be_taken_again() {
    let cells = Cells::new();
    let turn = [3];
    let mut rig = rig();
    let context = rig.context();
    let passes = || clearing(LARGE, 2 * MAX_FRAMES);
    let kept = rig.pass(&context, passes());
    let hangs = rig.context();
    rig.model.set(Knobs {
        hang: true,
        ..Knobs::default()
    });
    let hung = submitted(&hangs, cells.one_frame(&turn));
    rig.step();
    rig.overrun();
    rig.settle();
    assert_eq!(answered(&hung), Err(Error::Lost(Loss::Overran)));
    rig.model.set(Knobs::default());
    drop((hung, hangs));
    let again = rig.pass(&context, passes());
    assert_eq!((again.carves, again.carved), (kept.carves, kept.carved));
    assert_eq!(rig.model.breaches(), []);
}

/// What a context keeps for frames to be written ahead in goes once its program
/// needs the room, though another context's work is all that runs.
#[test]
fn what_a_context_can_do_without_goes_as_its_program_needs_the_room() {
    let mut rig = rig();
    let passes = || clearing(LARGE, MAX_FRAMES);
    let limit = rig.exactly(passes) + (16 << 20);
    let context = rig.limited(limit);
    let resting = rig.rested(&context, passes());
    let kept = rig.pass(&context, passes());
    assert!(kept.carves > resting.carves, "for frames beside each other");
    let left = limit - context.memory_used().total();
    let own = allocated(&context, left / 4096 * 4096 - 4096);
    let own = own.expect("what is spare is no bar to it");
    let other = rig.context();
    let before = rig.model.carves();
    rig.step();
    assert_eq!(before - rig.model.carves(), kept.carves - resting.carves);
    drop((own, other));
    assert_eq!(rig.model.breaches(), []);
}

/// Memory the machine refuses a program has what its context can do without go at
/// once, though its limit does not need the room, so what it asks for next is made
/// of that. Another context's stays: one program's asking takes nothing of
/// another's.
#[test]
fn memory_the_machine_refuses_a_program_has_what_its_own_context_can_do_without_go() {
    let mut rig = rig();
    let passes = || clearing(LARGE, MAX_FRAMES);
    let (asking, other) = (rig.context(), rig.context());
    let resting = rig.rested(&asking, passes());
    let kept = rig.pass(&asking, passes());
    let spare = kept.carved - resting.carved;
    assert!(spare > 0);
    let carved = rig.pass(&other, passes()).carved;
    rig.model.set(full(&rig));
    let nudges = rig.model.counts().nudges;
    let refused = allocated(&asking, spare as u64).err();
    assert_eq!(refused, Some(Error::OutOfMemory));
    assert!(
        rig.model.counts().nudges > nudges,
        "the engine is woken for it"
    );
    rig.settle();
    assert_eq!(rig.model.carved_bytes(), carved - spare);
    let made = allocated(&asking, spare as u64);
    assert_eq!(made.err(), None, "of what went");
    assert_eq!(rig.model.breaches(), []);
}

/// What contexts can do without goes as the machine comes to be short of memory,
/// though the GPU has not long rested, and none is made while it is: passes are
/// drawn one after another in what is assured, and beside each other again once
/// it no longer is.
#[test]
fn passes_are_drawn_one_after_another_while_the_machine_is_short_of_memory() {
    let mut rig = rig();
    let context = rig.context();
    let passes = || clearing(LARGE, MAX_FRAMES);
    let resting = rig.rested(&context, passes());
    let kept = rig.pass(&context, passes());
    assert!(kept.carves > resting.carves, "for frames beside each other");
    let short = Knobs {
        scarce: true,
        ..Knobs::default()
    };
    rig.model.set(short);
    rig.step();
    assert_eq!(rig.model.carves(), resting.carves, "as it is told");
    let beside = rig.model.counts().beside;
    let pressed = rig.pass(&context, passes());
    assert_eq!(pressed.carves, resting.carves, "and none is made");
    assert_eq!(rig.model.counts().beside, beside);
    rig.model.set(Knobs::default());
    assert_eq!(rig.pass(&context, passes()).carves, kept.carves);
    assert!(rig.model.counts().beside > beside);
    assert_eq!(rig.model.breaches(), []);
}

/// Before a frame loses its context for memory the machine has not, everything
/// that can go makes way for it, though its job is in hand: what a program has let
/// go, its own among them, a context gone and what another can do without.
#[test]
fn everything_that_can_go_makes_way_for_a_frame_the_machine_has_no_memory_for() {
    #[derive(Copy, Clone, Debug, Eq, PartialEq)]
    enum Goes {
        Nothing,
        Memory,
        Own,
        Context,
        Spare,
    }
    let cells = Cells::new();
    let turn = [3];
    let scene = || cells.heavy(&turn, Vec::new());
    for goes in [
        Goes::Nothing,
        Goes::Memory,
        Goes::Own,
        Goes::Context,
        Goes::Spare,
    ] {
        // Late, as many frames lie beside each other as may.
        let mut rig = rig_with(late());
        let (context, other) = (rig.context(), rig.context());
        let passes = clearing(LARGE, 2 * MAX_FRAMES);
        if goes == Goes::Spare {
            rig.pass(&other, passes);
        } else {
            rig.rested(&other, passes);
        }
        let own = match goes {
            Goes::Memory => Some(&other),
            Goes::Own => Some(&context),
            Goes::Nothing | Goes::Context | Goes::Spare => None,
        };
        let own = own.map(|context| allocated(context, 1 << 20).expect("memory"));
        let mut other = Some((own, other));
        let drawn = submitted(&context, scene());
        rig.step();
        rig.turn(&[Binner]);
        assert_eq!(rig.model.waiting_queues(), [Renderer], "{goes:?}");
        // What goes does as the first ends, so none has gone before the second
        // is to be written.
        rig.model.deliver_from(&[Renderer]);
        other = match goes {
            Goes::Nothing | Goes::Spare => other,
            Goes::Memory | Goes::Own => other.map(|(_, other)| (None, other)),
            Goes::Context => None,
        };
        rig.model.set(full(&rig));
        rig.settle();
        let expected = if goes == Goes::Nothing {
            Err(Error::Lost(Loss::OutOfMemory))
        } else {
            Ok(true)
        };
        assert_eq!(answered(&drawn), expected, "{goes:?}");
        assert_eq!(rig.model.breaches(), [], "{goes:?}");
        drop(other);
    }
}

/// Lines of no length drawn by `indices` nines and one more, which a list of its
/// own is made for.
fn listing<'a>(
    cells: &'a Cells,
    turn: &'a [u32; 1],
    (indices, record): (&'a [u8], &'a [u32; 5]),
) -> SceneDraw<'a> {
    SceneDraw {
        topology: Topology::Lines,
        indices: Some((tairix_gpu::IndexFormat::U16, indices)),
        count: SceneCount::Indirect {
            records: record,
            count: 1,
            stride: 20,
        },
        ..cells.later(Reaches::Stores, turn)
    }
}

/// Memory a job's submission was not charged for, as an index list's, leaves what
/// it was charged for its largest frame: that is drawn though its program fills its
/// context's limit in between.
#[test]
fn a_job_s_largest_frame_has_what_it_was_charged_whatever_those_before_it_take() {
    const HELD: u16 = 20_000;
    let cells = Cells::new();
    let turn = [3];
    let indices = vec![9u16.to_le_bytes(); HELD.into()].concat();
    let past = [u32::from(HELD) + 1, 1, 0, 0, 0];
    let scene = || {
        let list = listing(&cells, &turn, (&indices, &past));
        cells.heavy(&turn, vec![list])
    };
    let mut rig = rig_with(late());
    let limit = rig.exactly(scene) + (1 << 20);
    let context = rig.limited(limit);
    let drawn = submitted(&context, scene());
    let queued = context.memory_used().total();
    rig.step();
    assert_eq!(rig.model.waiting_queues(), [Binner]);
    let used = context.memory_used().total();
    assert!(
        used - queued >= 2 * u64::from(HELD),
        "the list, of the limit"
    );
    let rest = allocated(&context, (limit - used) / 4096 * 4096 - 4096);
    let rest = rest.expect("all there is");
    assert!(limit - context.memory_used().total() <= 4096);
    rig.settle();
    assert_eq!(answered(&drawn), Ok(true));
    matches("listed", &drawn.pictures().expect("read"), scene());
    assert_eq!(rig.model.breaches(), []);
    drop(rest);
}

/// A frame alone is drawn in what its context is assured for larger ones once its
/// limit has room for nothing more.
#[test]
fn a_frame_alone_has_what_its_context_was_assured_for_larger_ones() {
    const HELD: u16 = 20_000;
    let cells = Cells::new();
    let turn = [3];
    let indices = vec![9u16.to_le_bytes(); HELD.into()].concat();
    let past = [u32::from(HELD) + 1, 1, 0, 0, 0];
    let scene = || {
        let list = listing(&cells, &turn, (&indices, &past));
        let draws = vec![cells.first(&turn), list];
        one_pass(EXTENT, (&WORDS, &NO_WORDS), draws)
    };
    let mut rig = rig();
    let limit = rig.exactly(|| clearing(LARGE, 1)) + (4 << 20);
    let context = rig.limited(limit);
    rig.rested(&context, clearing(LARGE, 1));
    let drawn = submitted(&context, scene());
    let used = context.memory_used().total();
    let rest = allocated(&context, (limit - used) / 4096 * 4096 - 4096);
    let rest = rest.expect("all there is");
    let left = limit - context.memory_used().total();
    assert!(left < 2 * u64::from(HELD), "none for the list: {left}");
    rig.settle();
    assert_eq!(answered(&drawn), Ok(true));
    matches("listed", &drawn.pictures().expect("read"), scene());
    assert_eq!(rig.model.breaches(), []);
    drop(rest);
}

/// A frame its context's limit refuses first, and then the kernel, has what others
/// can do without make way as well as what its own context keeps.
#[test]
fn a_frame_refused_by_its_limit_and_then_the_kernel_has_both_make_way() {
    let mut rig = rig_with(late());
    let limit = rig.exactly(|| clearing(LARGE, 1));
    let (context, other) = (rig.limited(limit), rig.context());
    rig.rested(&context, clearing(SMALL, 1));
    rig.pass(&other, clearing(LARGE, 2 * MAX_FRAMES));
    let drawn = submitted(&context, clearing(LARGE, 1));
    // Its small blocks, spare beside a large, are more than its limit has.
    assert!(limit - context.memory_used().total() < 4096);
    rig.model.set(full(&rig));
    rig.settle();
    assert_eq!(answered(&drawn), Ok(true));
    assert_eq!(rig.model.breaches(), []);
}

/// Others make way for as much of a frame as the kernel refuses, and for none of what
/// its context's limit then does.
#[test]
fn others_make_way_no_further_once_a_limit_refuses_the_rest() {
    const HELD: u16 = 20_000;
    let cells = Cells::new();
    let turn = [3];
    let indices = vec![9u16.to_le_bytes(); HELD.into()].concat();
    let past = [u32::from(HELD) + 1, 1, 0, 0, 0];
    let scene = || {
        let list = listing(&cells, &turn, (&indices, &past));
        let draws = vec![cells.first(&turn), list];
        one_pass(EXTENT, (&WORDS, &NO_WORDS), draws)
    };
    let mut rig = rig_with(late());
    // Room for all but the list.
    let limit = rig.exactly(scene);
    let others = [(); 2].map(|()| rig.context());
    for other in &others {
        rig.pass(other, clearing(SMALL, 2 * MAX_FRAMES));
    }
    let kept = rig.model.carves();
    let context = rig.limited(limit);
    let drawn = submitted(&context, scene());
    rig.model.set(full(&rig));
    rig.settle();
    let lost = Err(Error::Lost(Loss::OutOfMemory));
    assert_eq!(answered(&drawn), lost);
    rig.model.set(late());
    drop((drawn, context));
    rig.settle();
    let gone = kept - rig.model.carves();
    rig.rest();
    let spare = kept - rig.model.carves();
    assert!(
        gone > 0 && gone * others.len() == spare,
        "{gone} of {spare}"
    );
    assert_eq!(rig.model.breaches(), []);
}

/// A frame alone is given up once all that can make way for it has, however much of
/// what it takes there is memory for: what it leaves is not taken for another's, to
/// make way for it again for ever.
#[test]
fn a_frame_there_is_too_little_memory_for_is_given_up() {
    let cells = Cells::new();
    let turn = [3];
    // Two lists, the second far past what the first's block has left.
    let held = [5_000, 40_000].map(|held: u16| vec![9u16.to_le_bytes(); held.into()].concat());
    let past = [5_001, 40_001].map(|past| [past, 1, 0, 0, 0]);
    let scene = || {
        let lists = held.iter().zip(&past);
        let lists = lists.map(|(held, past)| listing(&cells, &turn, (held, past)));
        let draws = iter::once(cells.first(&turn)).chain(lists).collect();
        one_pass(EXTENT, (&WORDS, &NO_WORDS), draws)
    };
    let mut ends = [0; 2];
    for pages in (0..64).step_by(4) {
        let mut rig = rig();
        let context = rig.context();
        let drawn = submitted(&context, scene());
        rig.model.set(Knobs {
            most_carved: Some(rig.model.carved_bytes() + (pages << 12)),
            ..Knobs::default()
        });
        rig.settle();
        let end = answered(&drawn);
        if end != Ok(true) {
            assert_eq!(end, Err(Error::Lost(Loss::OutOfMemory)), "{pages}");
        }
        ends[usize::from(end == Ok(true))] += 1;
        let reset = |record: &Record| matches!(record, Record::Reset { .. });
        assert_eq!(rig.logged(reset), 0, "{pages}");
        assert_eq!(rig.model.breaches(), [], "{pages}");
    }
    assert!(ends.iter().all(|&ends| ends > 1), "{ends:?}");
}

/// What others can do without makes way one context's at a time, and no more of them
/// than it takes.
#[test]
fn others_make_way_one_at_a_time_for_as_much_as_it_takes() {
    // One's is enough for the first, and not for the second.
    for (extent, went) in [(LARGE, 1), ([2048, 1024], 2)] {
        let mut rig = rig_with(late());
        let others = [(); 2].map(|()| rig.context());
        for other in &others {
            rig.pass(other, clearing(SMALL, 2 * MAX_FRAMES));
        }
        let kept = rig.model.carves();
        let context = rig.context();
        let drawn = submitted(&context, clearing(extent, 1));
        rig.model.set(full(&rig));
        rig.settle();
        assert_eq!(answered(&drawn), Ok(true), "{extent:?}");
        rig.model.set(late());
        drop((drawn, context));
        rig.settle();
        let gone = kept - rig.model.carves();
        rig.rest();
        let spare = kept - rig.model.carves();
        assert_eq!(gone * others.len(), spare * went, "{extent:?}");
        assert_eq!(rig.model.breaches(), [], "{extent:?}");
    }
}

/// A binner starved with nothing behind its frame has what can go while it waits:
/// what others can do without where the kernel has no more, and what its own context
/// was assured for larger frames where the limit has not.
#[test]
fn a_starved_binner_has_what_can_go_while_it_waits() {
    let cells = Cells::new();
    let turn = [3];
    for by_limit in [false, true] {
        let mut rig = rig_with(late());
        let heavy = || cells.heavy(&turn, Vec::new());
        let limit = rig.exactly(heavy) + (4 << 20);
        let (context, other) = (rig.limited(limit), rig.context());
        rig.rested(&context, heavy());
        rig.pass(&other, clearing(LARGE, 2 * MAX_FRAMES));
        let drawn = submitted(&context, cells.one_frame(&turn));
        rig.step();
        let mut taken = None;
        if by_limit {
            let used = context.memory_used().total();
            taken = allocated(&context, (limit - used) / 4096 * 4096 - 4096).ok();
            assert!(taken.is_some());
        } else {
            rig.model.set(full(&rig));
        }
        // More than what its context has free.
        rig.model.set(Knobs {
            lists_bytes: 40 << 12,
            ..rig.model.knobs()
        });
        rig.settle();
        assert_eq!(answered(&drawn), Ok(true), "by its limit: {by_limit}");
        let reset = |record: &Record| matches!(record, Record::Reset { .. });
        assert_eq!(rig.logged(reset), 0, "by its limit: {by_limit}");
        assert_eq!(rig.model.breaches(), [], "by its limit: {by_limit}");
        drop(taken);
    }
}

/// What others can do without stays theirs where a limit refuses a binner what it
/// asks, though the kernel had refused its context memory before.
#[test]
fn a_binner_its_limit_refuses_takes_nothing_of_another_s() {
    let cells = Cells::new();
    let turn = [3];
    let mut rig = rig_with(late());
    let limit = rig.exactly(|| cells.one_frame(&turn)) + (1 << 20);
    let other = rig.context();
    let kept = rig.pass(&other, clearing(LARGE, 2 * MAX_FRAMES)).carved;
    let context = rig.limited(limit);
    let drawn = submitted(&context, cells.one_frame(&turn));
    rig.step();
    rig.model.set(full(&rig));
    let refused = allocated(&context, 4096).err();
    assert_eq!(refused, Some(Error::OutOfMemory), "by the kernel");
    // More than the frame has, and then its limit.
    rig.model.set(Knobs {
        lists_bytes: 40 << 12,
        ..late()
    });
    let used = context.memory_used().total();
    let rest = allocated(&context, (limit - used) / 4096 * 4096 - 4096);
    assert_eq!(rest.as_ref().err(), None);
    rig.settle();
    let lost = Err(Error::Lost(Loss::OutOfMemory));
    assert_eq!(answered(&drawn), lost);
    rig.model.set(late());
    drop((drawn, rest, context));
    rig.settle();
    assert_eq!(rig.model.carved_bytes(), kept);
    assert_eq!(rig.model.breaches(), []);
}

/// A job taken back that cannot be written again loses its context once what is in
/// hand before it has ended: none behind it begins meanwhile, and the GPU is not
/// reset for them.
#[test]
fn nothing_begins_behind_a_job_that_fails_as_it_is_written_again() {
    let cells = Cells::new();
    let turn = [3];
    let covering = [3, 1, 0, 0, 0];
    // More vertices than the GPU draws at once.
    let vast = [u32::MAX, 1, 0, 0, 0];
    let submitted_in = |context: &Context| {
        let indirect = SceneDraw {
            count: SceneCount::Indirect {
                records: &covering,
                count: 1,
                stride: 20,
            },
            ..cells.first(&turn)
        };
        let later = [Reaches::PlacesByOwn, Reaches::Paints];
        let second = Scene {
            passes: vec![cleared(EXTENT, &NO_WORDS, vec![indirect])],
            ..one_pass(EXTENT, (&WORDS, &NO_WORDS), Vec::new())
        };
        [
            cells.scene(&turn, &later, &[]),
            second,
            cells.one_frame(&turn),
        ]
        .map(|scene| submitted(context, scene))
    };
    // Room for them all beside each other, but not for all the first may ask.
    let limit = rig().exactly_for(submitted_in) + (32 << 12);
    let mut taken_back = 0;
    for pages in 8..72 {
        let mut rig = rig_with(late());
        let context = rig.limited(limit);
        let jobs = submitted_in(&context);
        rig.step();
        jobs[1].rewrite(0, &vast).expect("written over");
        // The first's lists alone take so many.
        rig.model.set(Knobs {
            lists_bytes: pages * 4096,
            ..late()
        });
        while rig.model.unrendered() == 0 && !rig.model.waiting_queues().is_empty() {
            rig.turn(&[Binner]);
        }
        rig.model.set(late());
        rig.settle();
        let [first, second, third] = jobs.each_ref().map(answered);
        if first == Err(Error::Lost(Loss::OutOfMemory)) {
            // More than there is with everything taken back.
            continue;
        }
        assert_eq!((first, second), (Ok(true), third), "{pages}");
        if second != Ok(true) {
            assert_eq!(second, Err(Error::Lost(Loss::Fault)), "{pages}");
            taken_back += 1;
        }
        let reset = |record: &Record| matches!(record, Record::Reset { .. });
        assert_eq!(rig.logged(reset), 0, "{pages}");
        assert_eq!(rig.model.breaches(), [], "{pages}");
    }
    assert!(taken_back > 0);
}

/// A reset loses every job then in hand, whichever it is for, records what the
/// GPU ran, and gives back what they held; the next context's work is drawn. A
/// binner is starved only once its frame is the oldest in hand and nothing
/// written after it is left to make way.
#[test]
fn a_reset_loses_every_job_in_hand() {
    let cells = Cells::new();
    let turn = [3];
    let hung = Knobs {
        hang: true,
        ..late()
    };
    let starved = Knobs {
        out_of_memory: 4,
        refuse_carves: u8::MAX,
        ..late()
    };
    for (knobs, loss, ran, done) in [
        (hung, Loss::Overran, Phase::Drawing, 0),
        (starved, Loss::OutOfMemory, Phase::Binning, 1),
    ] {
        let mut rig = rig_with(late());
        let context = rig.context();
        let jobs = [(); 3].map(|()| submitted(&context, cells.one_frame(&turn)));
        rig.step();
        rig.turn(&[Binner]);
        assert_eq!(rig.model.waiting_queues(), [Binner, Renderer]);
        rig.model.set(knobs);
        rig.model.deliver_from(&[Binner]);
        if knobs.hang {
            rig.overrun();
        }
        rig.step();
        if !knobs.hang {
            assert_eq!(rig.model.waiting_queues(), [Renderer], "left asking");
            rig.settle();
        }
        let lost = Err(Error::Lost(loss));
        let answers = core::array::from_fn(|at| if at < done { Ok(true) } else { lost });
        assert_eq!(jobs.each_ref().map(answered), answers, "{loss:?}");
        let probed =
            |record: &Record| matches!(record, Record::Probed { work, .. } if *work == Some(ran));
        assert_eq!(rig.logged(probed), 1, "{loss:?}");
        let reset = |record: &Record| matches!(record, Record::Reset { .. });
        assert_eq!(rig.logged(reset), 1, "{loss:?}");
        rig.model.set(Knobs::default());
        drop((jobs, context));
        rig.settle();
        assert_eq!((rig.model.carves(), rig.model.domains()), (0, 0));
        let next = rig.context();
        let again = submitted(&next, cells.one_frame(&turn));
        rig.settle();
        assert_eq!(answered(&again), Ok(true), "{loss:?}");
        assert_eq!(rig.model.breaches(), [], "{loss:?}");
    }
}

/// The most the CPU writes in a row past an answer it has not taken, as a pass of
/// `draws` is written while the one before it is drawn.
fn unanswered(cells: &Cells, draws: Vec<SceneDraw<'_>>) -> u32 {
    let turn = [3];
    let mut rig = rig();
    let context = rig.context();
    let first = cleared(EXTENT, &NO_WORDS, vec![cells.first(&turn)]);
    let scene = Scene {
        passes: vec![first, cleared(EXTENT, &KEPT, draws)],
        ..one_pass(EXTENT, (&WORDS, &NO_WORDS), Vec::new())
    };
    rig.pass(&context, scene);
    assert_eq!(rig.model.breaches(), []);
    rig.model.counts().unanswered
}

/// A frame is written looking at the GPU as often for draws none of which draws
/// anything as for as many that do.
#[test]
fn draws_that_draw_nothing_are_written_looking_at_the_gpu_all_the_same() {
    let cells = Cells::new();
    let turn = [3];
    let looks = |draws: u32, hidden: bool| {
        let mut rig = rig_with(late());
        let context = rig.context();
        let first = cleared(EXTENT, &NO_WORDS, vec![cells.first(&turn)]);
        let scissor = |scissor: Rect| Rect {
            width: if hidden { 0 } else { scissor.width },
            ..scissor
        };
        let draws = (0..draws).map(|_| {
            let draw = cells.later(Reaches::Stores, &turn);
            SceneDraw {
                scissor: scissor(draw.scissor),
                ..draw
            }
        });
        let scene = Scene {
            passes: vec![first, cleared(EXTENT, &KEPT, draws.collect())],
            ..one_pass(EXTENT, (&WORDS, &NO_WORDS), Vec::new())
        };
        let _drawn = submitted(&context, scene);
        rig.step();
        rig.model.counts().looks
    };
    for hidden in [false, true] {
        let more = looks(80 * ATTEND_EVERY, hidden) - looks(ATTEND_EVERY, hidden);
        assert_eq!(more, 79, "hidden: {hidden}");
    }
}

/// A frame of however many records is written looking at the GPU every few, so
/// what ends meanwhile waits for a few of them and not for all.
#[test]
fn what_ends_while_a_frame_is_written_waits_for_a_few_of_its_records() {
    let cells = Cells::new();
    let waited = |draws: usize| {
        let draws = (0..draws).map(|_| cells.later(Reaches::PlacesByOwn, &[3]));
        unanswered(&cells, draws.collect())
    };
    let (few, many) = (waited(8 * ATTEND_EVERY as usize), waited(200));
    assert_eq!(few, many, "however many it has");
}

/// A binner waiting for memory a frame being written has waits for a few of its
/// records and not for all: that frame is given up and written again after.
#[test]
fn a_binner_waits_for_a_few_records_of_a_frame_that_has_its_memory() {
    let cells = Cells::new();
    let turn = [3];
    let waited = |draws: usize| {
        let mut rig = rig();
        let context = rig.context();
        let scene = || {
            let first = cleared(EXTENT, &NO_WORDS, vec![cells.first(&turn)]);
            let draws = (0..draws).map(|_| cells.later(Reaches::Stores, &turn));
            Scene {
                passes: vec![first, cleared(EXTENT, &KEPT, draws.collect())],
                ..one_pass(EXTENT, (&WORDS, &NO_WORDS), Vec::new())
            }
        };
        let drawn = submitted(&context, scene());
        // What both frames lie in is made, and nothing after; the first's binner
        // asks as the second is being written.
        rig.model.set(Knobs {
            out_of_memory: 1,
            refuse_carves: u8::MAX,
            carves_first: 4,
            runs_at_look: 5,
            ..late()
        });
        rig.settle();
        matches("given up", &drawn.pictures().expect("drawn"), scene());
        assert_eq!(rig.model.breaches(), []);
        rig.model.counts().unanswered
    };
    let records = |looks: usize| looks * ATTEND_EVERY as usize;
    assert_eq!(waited(records(8)), waited(records(16)));
}

/// However long an index list is made for a frame, what ends meanwhile waits for
/// a piece of it and not for all.
#[test]
fn what_ends_while_an_index_list_is_made_waits_for_a_piece_of_it() {
    let cells = Cells::new();
    let waited = |indices: u32| {
        let held = vec![0; 2 * indices as usize];
        // One past the buffer's, which a list of its own is made for.
        let past = [indices + 1, 1, 0, 0, 0];
        let draw = SceneDraw {
            indices: Some((tairix_gpu::IndexFormat::U16, &held)),
            count: SceneCount::Indirect {
                records: &past,
                count: 1,
                stride: 20,
            },
            ..cells.later(Reaches::Stores, &[3])
        };
        unanswered(&cells, vec![draw])
    };
    assert_eq!(waited(1000), waited(40_000));
}

/// The counters are zeroed as a GPU at rest is given work, and run on over what is
/// put beside it, so a report of a reset counts all it ran.
#[test]
fn the_counters_run_on_over_work_put_beside_other_work() {
    let cells = Cells::new();
    let turn = [3];
    let mut rig = rig_with(late());
    let context = rig.context();
    let counters = &regs::PCTR[..hang::COUNTERS.len()];
    let hold = |rig: &Rig, count| {
        let mut held = counters.iter().map(|&reg| rig.model.register(reg));
        held.all(|held| held == count)
    };
    let jobs = [(); 2].map(|()| submitted(&context, cells.one_frame(&turn)));
    rig.step();
    for &reg in counters {
        rig.model.set_register(reg, 7);
    }
    rig.turn(&[Binner]);
    assert_eq!(rig.model.waiting_queues(), [Binner, Renderer]);
    assert!(hold(&rig, 7), "the second is binned beside the first");
    rig.settle();
    assert_eq!(jobs.each_ref().map(answered), [Ok(true); 2]);
    let next = submitted(&context, cells.one_frame(&turn));
    rig.step();
    assert!(hold(&rig, 0), "from rest");
    drop(next);
}

/// A binner is given as much again as all it has been given each time it asks, so
/// it asks few times however much its lists take.
#[test]
fn a_binner_asks_few_times_however_much_its_lists_take() {
    let cells = Cells::new();
    let asks = |lists_bytes: u32| {
        let mut rig = rig_with(Knobs {
            lists_bytes,
            ..Knobs::default()
        });
        let context = rig.context();
        rig.pass(&context, cells.one_frame(&[3]));
        assert_eq!(rig.model.breaches(), []);
        rig.model.counts().overflows
    };
    let few = asks(100_000);
    assert!((2..5).contains(&few), "{few}");
    assert_eq!(asks(1_600_000), few + 4, "sixteen times as much");
}
