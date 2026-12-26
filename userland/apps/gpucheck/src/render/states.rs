//! The states' render work: what a draw goes through beside its programs, a
//! small picture to each kind of rule and each rule of it asked. Depths compared
//! every way, recorded or not, those held then shown; stencils tested and
//! written every way, each face by rules of its own; colours blended by every
//! factor of either term; places drawn through viewports moved, stretched,
//! upside down and of other depths than from nought to one, one way they may
//! face dropped; depths no fragment stage draws, beside a colour and alone; and
//! depths offset by how steep they are.
//!
//! Depths compared are the same, of the same place drawn by one vertex stage,
//! or far apart, and what is blended is what its target holds exactly. So any
//! conforming device leaves the same.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_gpu::{
    Blend, BlendFactor, BlendOp, ClearValue, ColourMask, CompareOp, CullMode, DepthBias,
    DepthStencilAttachment, DepthStencilState, Error, Format, FormatFeatures, FrontFace,
    ImageUsage, Load, Pass, Rasterization, RenderPipeline, ShaderModule, StencilFaceState,
    StencilOp, Topology, Viewport,
};
use tairix_spirv::Component;

use super::picture::{Picture, Subject};
use super::small::{
    attach, binary, count, covering, everywhere, picked, place, real, seen, Through, Work, LAYER,
    PLACE, PLAINLY, SIDE, VIEW, VIEWED,
};
use super::{
    cleared, module, nearer, painting, square, target, vertex, Fixed, Instance, Shades, ADDING,
    COLOUR, CULLED, DEPTH_STENCIL, FARTHEST, SQUARE, UNCULLED,
};

/// What a step of a scene leaves of its colour.
#[derive(Clone, Copy, Debug)]
pub(super) enum Painted {
    /// These channels, blended so.
    Into(Option<Blend>, ColourMask),
    /// Nothing: no fragment stage draws it, beside the colour.
    Nothing,
    /// Nothing, no colour beside it either.
    Alone,
}

/// A step of a scene: what its draw goes through, and the instances it draws.
#[derive(Clone, Debug)]
pub(super) struct Step {
    pub(super) painted: Painted,
    pub(super) tests: Option<DepthStencilState>,
    pub(super) rasterization: Rasterization,
    pub(super) through: Through,
    pub(super) instances: Range<u32>,
}

/// A picture of the states', and all that makes it.
#[derive(Clone)]
pub(super) struct Scene {
    pub(super) name: &'static str,
    /// What the stencils it leaves are called, where it is of them too.
    pub(super) stencils: Option<&'static str>,
    /// Its colour's format, and what that is cleared to.
    pub(super) colour: (Format, [f32; 4]),
    /// How the depth and the stencil its steps test begin, where they test any.
    pub(super) deep: Option<Load>,
    /// Whether an instance lies deeper along itself, by as much as its alpha.
    pub(super) sloped: bool,
    pub(super) instances: Vec<Instance>,
    pub(super) steps: Vec<Step>,
}

/// What every step goes through but where it says otherwise.
const PLAIN: Step = Step {
    painted: Painted::Into(None, ColourMask::ALL),
    tests: None,
    rasterization: CULLED,
    through: PLAINLY,
    instances: 0..LAYER,
};

/// How many comparisons there are, and writes of a stencil; and factors of a
/// blend one fragment colour feeds.
const EACH_WAY: u32 = 8;
const FACTORED: u32 = 15;

/// Every one.
pub(super) const COMPARES: [CompareOp; EACH_WAY as usize] = [
    CompareOp::Never,
    CompareOp::Less,
    CompareOp::Equal,
    CompareOp::LessOrEqual,
    CompareOp::Greater,
    CompareOp::NotEqual,
    CompareOp::GreaterOrEqual,
    CompareOp::Always,
];
pub(super) const WRITES: [StencilOp; EACH_WAY as usize] = [
    StencilOp::Keep,
    StencilOp::Zero,
    StencilOp::Replace,
    StencilOp::IncrementAndClamp,
    StencilOp::DecrementAndClamp,
    StencilOp::Invert,
    StencilOp::IncrementAndWrap,
    StencilOp::DecrementAndWrap,
];
pub(super) const FACTORS: [BlendFactor; FACTORED as usize] = [
    BlendFactor::Zero,
    BlendFactor::One,
    BlendFactor::SourceColor,
    BlendFactor::OneMinusSourceColor,
    BlendFactor::DestinationColor,
    BlendFactor::OneMinusDestinationColor,
    BlendFactor::SourceAlpha,
    BlendFactor::OneMinusSourceAlpha,
    BlendFactor::DestinationAlpha,
    BlendFactor::OneMinusDestinationAlpha,
    BlendFactor::ConstantColor,
    BlendFactor::OneMinusConstantColor,
    BlendFactor::ConstantAlpha,
    BlendFactor::OneMinusConstantAlpha,
    BlendFactor::SourceAlphaSaturate,
];

/// Every picture's name.
pub(super) const PICTURES: [&str; 8] = [
    "the picture of depth comparisons",
    "the picture of stencil rules",
    "the picture of stencils kept",
    "the picture of blend factors",
    "the picture of blend factors in halves",
    "the picture of viewports",
    "the picture of depths drawn alone",
    "the picture of sloped offsets",
];

/// The seed every instance's colour and depth are keyed from.
const SEED: u64 = 0x5ce9_ed57;

/// The bits instance `at` of layer `layer` is keyed by.
fn key(layer: u32, at: u32) -> u64 {
    tairix_mix::numbered(SEED + u64::from(layer), u64::from(at))
}

/// A depth test comparing so, recording where `depth_write`, and no stencil's.
const fn compared(depth_compare: CompareOp, depth_write: bool) -> DepthStencilState {
    DepthStencilState {
        depth_compare,
        depth_write,
        ..nearer(DEPTH_STENCIL)
    }
}

/// `count` consecutive instances to a step, from `first`: step `at`'s.
const fn share(first: u32, count: u32, at: u32) -> Range<u32> {
    first + at * count..first + (at + 1) * count
}

/// Every place given a depth; as many of them drawn again by each comparison,
/// half of those recording what they draw, a third nearer than what is held, a
/// third as deep and a third farther; and blue added where the first depth is
/// held still.
fn comparisons() -> Scene {
    const EACH: u32 = LAYER / (2 * EACH_WAY);
    let instance = |layer: u32, at: u32| {
        let held = picked([0.25, 0.375, 0.5, 0.625], key(0, at), 0);
        let own = key(layer, at);
        let (colour, depth) = match layer {
            0 => ([binary(own, 1), binary(own, 2), 0.0, 1.0], held),
            1 => (
                [binary(own, 1), binary(own, 2), 0.0, 1.0],
                held + [-0.125, 0.0, 0.125][(at % 3) as usize],
            ),
            _ => ([0.0, 0.0, 1.0, 0.0], held),
        };
        Instance {
            rect: covering(place(at)),
            colour,
            depth,
        }
    };
    let tested = |at: u32| Step {
        tests: Some(compared(COMPARES[(at / 2) as usize], at.is_multiple_of(2))),
        instances: share(LAYER, EACH, at),
        ..PLAIN
    };
    let first = Step {
        tests: Some(compared(CompareOp::Always, true)),
        ..PLAIN
    };
    let last = Step {
        painted: Painted::Into(Some(ADDING), ColourMask::ALL),
        tests: Some(compared(CompareOp::Equal, false)),
        instances: 2 * LAYER..3 * LAYER,
        ..PLAIN
    };
    Scene {
        name: PICTURES[0],
        stencils: None,
        colour: (COLOUR, [0.0; 4]),
        deep: Some(FARTHEST),
        sloped: false,
        instances: (0..3 * LAYER)
            .map(|at| instance(at / LAYER, at % LAYER))
            .collect(),
        steps: core::iter::once(first)
            .chain((0..LAYER / EACH).map(tested))
            .chain([last])
            .collect(),
    }
}

/// The stencils a step's pixels start at, so many, and what it reads them
/// against: as great as one of them, greater than some and less than others.
const STAMPED: u32 = 8;
const STAMPS: [u8; STAMPED as usize] = [0x00, 0x01, 0x7f, 0x80, 0xfe, 0xff, 0x5a, 0x72];
const REFERENCE: u8 = 0x7f;

/// The pixels each step of rules draws: of each stamp, one facing either way,
/// nearer than what is held and farther.
const RULED: u32 = 4 * STAMPED;

/// How many steps test and write stencils, each its own way: one for each
/// write, where a test fails, where a depth does and where both pass, and one
/// for each comparison.
const RULES: u32 = 4 * EACH_WAY;

/// The rules of a face in step `at`.
fn face(at: u32) -> StencilFaceState {
    let (turn, own) = (at / 8, (at % 8) as usize);
    let write = WRITES[own];
    let alike = super::face(
        CompareOp::Always,
        (StencilOp::Invert, StencilOp::Zero, StencilOp::Replace),
    );
    match turn {
        0 => StencilFaceState {
            compare: CompareOp::Never,
            fail: write,
            ..alike
        },
        1 => StencilFaceState {
            depth_fail: write,
            ..alike
        },
        2 => StencilFaceState {
            pass: write,
            ..alike
        },
        _ => StencilFaceState {
            compare: COMPARES[own],
            compare_mask: [0xff, 0xf0][own % 2],
            write_mask: [0xff, 0xff, 0x3c, 0xa7][own % 4],
            pass: StencilOp::IncrementAndWrap,
            ..alike
        },
    }
}

/// Pixels stamped with stencils and a depth, and then as many of them drawn by
/// each step's rules, those of one face three steps on from the other's.
fn stencils() -> Scene {
    let drawn = |at: u32, turned: bool| {
        let [column, row] = [at % u32::from(SIDE), at / u32::from(SIDE)].map(real);
        if turned {
            [column + 1.0, row, -1.0, 1.0]
        } else {
            [column, row, 1.0, 1.0]
        }
    };
    let count = RULES * RULED;
    // The pixels of one stamp together: four of each step's.
    let stamped = move |at: u32| {
        let (stamp, of) = (at / (count / STAMPED), at % (count / STAMPED));
        Instance {
            rect: drawn(of / 4 * RULED + 4 * stamp + of % 4, false),
            colour: [0.0; 4],
            depth: 0.5,
        }
    };
    let ruled = move |at: u32| Instance {
        rect: drawn(at, at % 2 == 1),
        colour: [1.0, real(at % 2), real(at / 2 % 2), 1.0],
        depth: [0.25, 0.75][(at / 2 % 2) as usize],
    };
    let tests = |depth_compare, faces| DepthStencilState {
        stencil: Some(faces),
        ..compared(depth_compare, true)
    };
    let stamping = (0u32..).zip(STAMPS).map(|(at, reference)| Step {
        tests: Some(tests(
            CompareOp::Always,
            [super::face(
                CompareOp::Always,
                (StencilOp::Keep, StencilOp::Replace, StencilOp::Keep),
            ); 2],
        )),
        through: Through {
            reference,
            ..PLAINLY
        },
        instances: share(0, count / STAMPED, at),
        ..PLAIN
    });
    let ruling = (0..RULES).map(|at| {
        let other = at / 8 * 8 + (at + 3) % 8;
        Step {
            tests: Some(tests(CompareOp::Less, [face(at), face(other)])),
            rasterization: UNCULLED,
            through: Through {
                reference: REFERENCE,
                ..PLAINLY
            },
            instances: share(count, RULED, at),
            ..PLAIN
        }
    });
    Scene {
        name: PICTURES[1],
        stencils: Some(PICTURES[2]),
        colour: (COLOUR, [0.0; 4]),
        deep: Some(FARTHEST),
        sloped: false,
        instances: (0..count)
            .map(stamped)
            .chain((0..count).map(ruled))
            .collect(),
        steps: stamping.chain(ruling).collect(),
    }
}

/// How many steps blend, each its own way: every factor of every term twice,
/// under two operations, and the lesser of the two terms and the greater.
const BLENDS: u32 = 2 * FACTORED + 2;

/// The blend numbered `at`.
fn blend(at: u32) -> Blend {
    use BlendOp::{Add, Max, Min, ReverseSubtract, Subtract};
    let factor = |by: u32, from: u32| FACTORS[((at * by + from) % FACTORED) as usize];
    let op = |from: u32| {
        let turn = at / FACTORED;
        [Add, Subtract, ReverseSubtract][((at + turn + from) % 3) as usize]
    };
    let (color, alpha) = match BLENDS - at {
        2 => (Max, Min),
        1 => (Min, Max),
        _ => (op(0), op(1)),
    };
    // Each multiplier and fifteen share no factor, so each term's runs through
    // them all.
    Blend {
        source_color: factor(1, 0),
        destination_color: factor(2, 1),
        color,
        source_alpha: factor(4, 2),
        destination_alpha: factor(7, 5),
        alpha,
    }
}

/// Every place given a colour, and as many of them blended into by each blend
/// and one of a few constants, into a target of `format`: of noughts and ones,
/// or, in halves, of values whose products and sums a half holds.
fn blends(format: Format) -> Scene {
    const EACH: u32 = LAYER / BLENDS;
    let halves = format != COLOUR;
    let values = if halves {
        [0.0, 0.5, 2.0, 1.0]
    } else {
        [0.0, 1.0, 1.0, 0.0]
    };
    let instance = |at: u32| {
        let own = key(at / LAYER, at % LAYER);
        Instance {
            rect: covering(place(at % LAYER)),
            colour: [0, 2, 4, 6].map(|pair| picked(values, own, pair)),
            depth: 0.5,
        }
    };
    let constants = if halves {
        [
            [0.5, 2.0, 0.0, 0.25],
            [1.0, 0.25, 2.0, 0.5],
            [0.0, 0.5, 1.0, 2.0],
            [2.0, 1.0, 0.5, 0.0],
        ]
    } else {
        [
            [1.0, 0.0, 1.0, 0.0],
            [0.0, 1.0, 0.0, 1.0],
            [1.0, 1.0, 0.0, 1.0],
            [0.0, 0.0, 1.0, 0.0],
        ]
    };
    let blended = |at: u32| Step {
        painted: Painted::Into(Some(blend(at)), ColourMask::ALL),
        through: Through {
            constant: constants[(at % 4) as usize],
            ..PLAINLY
        },
        instances: share(LAYER, EACH, at),
        ..PLAIN
    };
    Scene {
        name: PICTURES[if halves { 4 } else { 3 }],
        stencils: None,
        colour: (format, [0.0; 4]),
        deep: None,
        sloped: false,
        instances: (0..2 * LAYER).map(instance).collect(),
        steps: core::iter::once(PLAIN)
            .chain((0..BLENDS).map(blended))
            .collect(),
    }
}

/// A viewport at `corner`, as wide and tall as `extent`, spanning `depths`.
const fn view(corner: [f32; 2], extent: [f32; 2], depths: [f32; 2]) -> Viewport {
    Viewport {
        x: corner[0],
        y: corner[1],
        width: extent[0],
        height: extent[1],
        min_depth: depths[0],
        max_depth: depths[1],
    }
}

/// The viewports drawn through: upside down; moved past two edges; stretched;
/// of a middle's depths; of depths the other way; both ways about at once and
/// flattened; of one depth; and a small one, cutting what it draws.
pub(super) const VIEWS: [Viewport; 8] = {
    const ACROSS: f32 = VIEW.width;
    [
        view([0.0, ACROSS], [ACROSS, -ACROSS], [0.0, 1.0]),
        view([-12.0, -8.0], [ACROSS, ACROSS], [0.0, 1.0]),
        view([4.0, 4.0], [ACROSS / 2.0, 2.0 * ACROSS], [0.0, 1.0]),
        view([0.0, 0.0], [ACROSS, ACROSS], [0.25, 0.75]),
        view([0.0, 0.0], [ACROSS, ACROSS], [1.0, 0.0]),
        view([-4.0, 36.0], [ACROSS, -ACROSS / 2.0], [0.75, 0.25]),
        view([0.0, 0.0], [ACROSS, ACROSS], [0.5, 0.5]),
        view([13.0, 17.0], [ACROSS / 4.0, ACROSS / 4.0], [0.0, 1.0]),
    ]
};

/// Places scattered through each viewport in turn, each nearer than what it
/// covers or not, as of ground nearer than some; and those dropped that face
/// away, that face the front, and neither or both, the front told by corners
/// running either way round.
fn viewports() -> Scene {
    const EACH: u32 = 40;
    const TURNS: u32 = 3;
    let count = count(&VIEWS);
    let instance = |at: u32| {
        let own = key(2, at);
        let step = at / EACH;
        let view = &VIEWS[(step % count) as usize];
        let [column, row] = [0, 5].map(|pair| {
            picked([0.0, 1.0, 2.0, 3.0], own, pair) + picked([0.0, 4.0, 8.0, 4.0], own, pair + 1)
        });
        let side = 2.0 * f32::from(PLACE);
        let turned = if binary(own, 10) > 0.5 { -1.0 } else { 1.0 };
        let left = if turned < 0.0 { column + 1.0 } else { column };
        // What each viewport leaves is a depth no other does.
        let nearness =
            picked([1.0, 4.0, 8.0, 11.0], own, 11) + picked([0.0, 1.0, 2.0, 3.0], own, 12);
        let depth = (32.0 * nearness + 1.0 + real(step)) / 512.0;
        let span = view.max_depth - view.min_depth;
        Instance {
            rect: seen(view, [left * side, row * side, turned * side, side]),
            colour: [binary(own, 13), binary(own, 14), binary(own, 15), 1.0],
            depth: if span.abs() > 0.0 {
                (depth - view.min_depth) / span
            } else {
                depth
            },
        }
    };
    let step = |at: u32| Step {
        tests: Some(compared(CompareOp::Less, true)),
        rasterization: Rasterization {
            cull: match at / count {
                0 => CullMode::Back,
                1 => CullMode::Front,
                _ => [CullMode::None, CullMode::Both][(at % 2) as usize],
            },
            front_face: [FrontFace::Clockwise, FrontFace::CounterClockwise][(at % 3 % 2) as usize],
            ..CULLED
        },
        through: Through {
            viewport: VIEWS[(at % count) as usize],
            ..PLAINLY
        },
        instances: share(0, EACH, at),
        ..PLAIN
    };
    Scene {
        name: PICTURES[5],
        stencils: None,
        colour: (COLOUR, [0.0; 4]),
        deep: Some(cleared(0.625, 0)),
        sloped: false,
        instances: (0..TURNS * count * EACH).map(instance).collect(),
        steps: (0..TURNS * count).map(step).collect(),
    }
}

/// Half the places drawn alone, and a third of them beside the colour, by no
/// fragment stage, each counting a stencil up; every place shown where neither
/// hides it; and blue added where a stencil was counted once from where it
/// started.
fn depths_alone() -> Scene {
    const STARTED: u8 = 0x5a;
    let every = |first: u32, each: u32, depth: f32| {
        (0..LAYER / each).map(move |at| Instance {
            rect: covering(place(first + at * each)),
            colour: [1.0; 4],
            depth,
        })
    };
    let shown = (0..LAYER).map(|at| Instance {
        rect: covering(place(at)),
        colour: [binary(key(3, at), 0), 1.0, 0.0, 1.0],
        depth: 0.375,
    });
    let added = (0..LAYER).map(|at| Instance {
        rect: covering(place(at)),
        colour: [0.0, 0.0, 1.0, 0.0],
        depth: 0.125,
    });
    let instances: Vec<Instance> = every(0, 2, 0.25)
        .chain(every(1, 3, 0.3125))
        .chain(shown)
        .chain(added)
        .collect();
    let tests = |depth_write, compare, pass| {
        let face = super::face(compare, (StencilOp::Keep, pass, StencilOp::Keep));
        Some(DepthStencilState {
            stencil: Some([face; 2]),
            ..compared(CompareOp::Less, depth_write)
        })
    };
    let counting = tests(true, CompareOp::Always, StencilOp::IncrementAndClamp);
    let (alone, beside) = (LAYER / 2, LAYER / 2 + LAYER / 3);
    Scene {
        name: PICTURES[6],
        stencils: None,
        colour: (COLOUR, [0.0; 4]),
        deep: Some(cleared(1.0, STARTED)),
        sloped: false,
        instances,
        steps: [
            Step {
                painted: Painted::Alone,
                tests: counting,
                instances: 0..alone,
                ..PLAIN
            },
            Step {
                painted: Painted::Nothing,
                tests: counting,
                instances: alone..beside,
                ..PLAIN
            },
            Step {
                tests: tests(false, CompareOp::Always, StencilOp::Keep),
                instances: beside..beside + LAYER,
                ..PLAIN
            },
            Step {
                painted: Painted::Into(Some(ADDING), ColourMask::ALL),
                tests: tests(false, CompareOp::Equal, StencilOp::Keep),
                through: Through {
                    reference: STARTED + 1,
                    ..PLAINLY
                },
                instances: beside + LAYER..beside + 2 * LAYER,
                ..PLAIN
            },
        ]
        .into(),
    }
}

/// What each strip's depth is offset by, and that offset's bound, both counted in
/// how steep it is: the most where above nought, the least where below, and none
/// where nought.
pub(super) const STEEPNESSES: [(f32, f32); 9] = [
    (0.0, 0.0),
    (8.0, 0.0),
    (-4.0, 0.0),
    (-8.0, 0.0),
    (12.0, 5.0),
    (2.0, 0.0),
    (-6.0, -3.0),
    (4.0, -1.0),
    (-2.0, 7.0),
];

/// The pixels a strip is long, over which it lies half the depths deeper, or
/// half nearer.
pub(super) const STRIP: f32 = 32.0;

/// A plane halfway to the farthest depth, and strips through it, half of them
/// falling away and half rising, each offset by a multiple of how steep it is:
/// so each shows as many pixels fewer than half its own, or more.
fn slopes() -> Scene {
    let side = f32::from(SIDE);
    let ground = Instance {
        rect: [0.0, 0.0, side, side],
        colour: [0.0; 4],
        depth: 0.5,
    };
    let count = count(&STEEPNESSES);
    let strip = |at: u32| {
        let rising = at >= count;
        let row = f32::from(PLACE) * real(at + 1);
        Instance {
            rect: [4.0, row, STRIP, f32::from(PLACE)],
            colour: [
                1.0,
                if rising { 1.0 } else { 0.0 },
                1.0,
                if rising { -0.5 } else { 0.5 },
            ],
            depth: if rising { 0.75 } else { 0.25 },
        }
    };
    // Its alpha is how it slopes, so no colour's.
    let painted = Painted::Into(
        None,
        ColourMask::RED
            .with(ColourMask::GREEN)
            .with(ColourMask::BLUE),
    );
    let first = Step {
        painted,
        tests: Some(compared(CompareOp::Always, true)),
        instances: 0..1,
        ..PLAIN
    };
    let offset = |at: u32| {
        let (slope, most) = STEEPNESSES[(at % count) as usize];
        Step {
            painted,
            tests: Some(compared(CompareOp::Less, true)),
            rasterization: Rasterization {
                depth_bias: Some(DepthBias {
                    constant: 0.0,
                    clamp: f64::from(most * 0.5 / STRIP),
                    slope: slope.into(),
                }),
                ..CULLED
            },
            instances: share(1, 1, at),
            ..PLAIN
        }
    };
    Scene {
        name: PICTURES[7],
        stencils: None,
        colour: (COLOUR, [0.0; 4]),
        deep: Some(FARTHEST),
        sloped: true,
        instances: core::iter::once(ground)
            .chain((0..2 * count).map(strip))
            .collect(),
        steps: core::iter::once(first)
            .chain((0..2 * count).map(offset))
            .collect(),
    }
}

/// Every scene.
pub(super) fn scenes() -> [Scene; 7] {
    [
        comparisons(),
        stencils(),
        blends(COLOUR),
        blends(Format::Rgba16Float),
        viewports(),
        depths_alone(),
        slopes(),
    ]
}

impl Scene {
    /// Whether `work`'s device states every use it makes of its colour's format.
    fn stated(&self, work: &Work<'_>) -> bool {
        let blended = |step: &Step| matches!(step.painted, Painted::Into(Some(_), _));
        let mut colour = FormatFeatures::COLOR_ATTACHMENT;
        if self.steps.iter().any(blended) {
            colour = colour.with(FormatFeatures::BLENDED);
        }
        work.states(self.colour.0, colour)
    }

    /// The pipeline `step` draws by, its depths sloped by `sloped` where this
    /// scene's are and its colour written by `stage`.
    fn pipeline(
        &self,
        work: &Work<'_>,
        (sloped, stage): (&ShaderModule, &ShaderModule),
        step: &Step,
    ) -> Result<RenderPipeline, Error> {
        let (format, _) = self.colour;
        let (shades, targets) = match step.painted {
            Painted::Into(blend, mask) => (
                if self.sloped {
                    Shades::Both(sloped, stage)
                } else {
                    Shades::Own(stage)
                },
                Some(target(format, blend, mask)),
            ),
            Painted::Nothing => (
                Shades::Nothing,
                Some(target(format, None, ColourMask::NONE)),
            ),
            Painted::Alone => (Shades::Nothing, None),
        };
        work.varied(&Fixed {
            shades,
            depth_stencil: step.tests,
            rasterization: step.rasterization,
            ..Fixed::plain(Topology::TriangleStrip, targets.as_slice())
        })
    }

    /// What it leaves on `work`'s device: its colour, and its stencils where it
    /// is of them. Steps with a colour beside them share a pass, as do those
    /// without.
    fn left(
        &self,
        work: &Work<'_>,
        stages: (&ShaderModule, &ShaderModule),
    ) -> Result<Vec<Picture>, Error> {
        let (format, ground) = self.colour;
        let shown = work.target(format, 1)?;
        let usage = ImageUsage::DEPTH_STENCIL_ATTACHMENT.with(ImageUsage::TRANSFER_SRC);
        let deep = |_| square(work.context, (DEPTH_STENCIL, SIDE, 1), usage);
        let depth = self.deep.map(deep).transpose()?;
        let instances = work.hold(self.instances.iter().copied())?;
        let pipelines: Vec<RenderPipeline> = self
            .steps
            .iter()
            .map(|step| self.pipeline(work, stages, step))
            .collect::<Result<_, _>>()?;
        let mut colour_load = Load::Clear(ClearValue::Float(ground));
        let mut depth_load = self.deep.unwrap_or(Load::Keep);
        let mut commands = work.context.command_buffer();
        let alone = |step: &Step| matches!(step.painted, Painted::Alone);
        let mut made = pipelines.iter();
        for steps in self.steps.chunk_by(|one, next| alone(one) == alone(next)) {
            let beside = !steps.first().is_some_and(alone);
            let colour = attach(beside.then_some(&shown).into_iter(), colour_load);
            let pass = Pass {
                colour: &colour,
                depth_stencil: depth.as_ref().map(|depth| DepthStencilAttachment {
                    view: &depth.view,
                    depth_load,
                    stencil_load: depth_load,
                }),
                area: everywhere(),
            };
            let layers = steps
                .iter()
                .zip(made.by_ref())
                .map(|(step, pipeline)| ((pipeline, step.instances.clone()), step.through));
            work.lay(&mut commands, &pass, (&instances, SQUARE), layers)?;
            depth_load = Load::Keep;
            if beside {
                colour_load = Load::Keep;
            }
        }
        work.run(&commands)?;
        let mut left = work.pictures(core::iter::once(&shown), (1, None), |_| {
            Subject::Named(self.name)
        })?;
        if let (Some(depth), Some(name)) = (&depth, self.stencils) {
            left.push(work.stencils(depth, Subject::Named(name))?);
        }
        Ok(left)
    }
}

/// What each scene leaves, of those whose colour's format the device states the
/// uses of.
pub(super) fn pictures(work: &Work<'_>) -> Result<Vec<Picture>, Error> {
    let sloped = module(work.context, vertex(VIEWED, true))?;
    let stage = painting(work.context, (Component::Float, 1))?;
    let mut left = Vec::new();
    for scene in scenes() {
        if scene.stated(work) {
            left.extend(scene.left(work, (&sloped, &stage))?);
        }
    }
    Ok(left)
}

#[cfg(test)]
#[path = "states_tests.rs"]
mod tests;
