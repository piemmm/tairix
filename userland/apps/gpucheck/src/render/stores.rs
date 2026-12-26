//! The stores' render work: what fragments store beside the colour they write,
//! in a word of a buffer to each pixel. Bands of them leave out every other
//! pixel's before it stores, or after, or none, half of each hidden, its tests
//! made once it has run or before. And a stage asking for its tests first is
//! run over none of what hides it: a depth its pass loads, another program's
//! drawn after or none; one drawn just before it, by a program a device may
//! test first too, by none, or by one that stores, so writes its own; its own
//! draw's; or a stencil; over whole quads, parts of them or some of a pixel's
//! samples, and beside a colour it masks or none.
//!
//! A fragment sets a bit of its own, so one a device runs twice leaves the same,
//! and so does any that tests as it is asked.

use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use tairix_gpu::{
    BindSet, BufferUsage, ClearValue, ColourMask, ColourTarget, CompareOp, DepthStencilAttachment,
    DepthStencilState, DescriptorType, Draw, Error, Features, FormatFeatures, ImageUsage,
    LayoutBinding, Load, Multisample, Pass, PipelineLayout, PushConstants, RenderPipeline,
    Resource, ShaderModule, StencilOp, Topology,
};
use tairix_spirv::enumerant::{BuiltIn, Capability, ExecutionMode, ExecutionModel, StorageClass};
use tairix_spirv::{
    Access, Admitted, BuildError, Builder, Component, Op, Stages as Reaching, Version,
};

use super::picture::{Picture, Subject};
use super::small::{
    asked, attach, covering, every, everywhere, narrow, picked, place, whole, Work, LAYER,
    MEASURED, PLACES, PLAINLY, SAMPLES, SIDE, UNMEASURED,
};
use super::{
    built_in, face, flat, located, module, nearer, painting, part, square, target, Fixed, Held,
    Instance, Shades, DEPTH_STENCIL, FARTHEST, SQUARE,
};
use crate::images::words_buffer;
use crate::shader::read_words;
use crate::{bytes_of, in_binding_order};

/// What each picture is called: the bands', what they show and what they store,
/// and what each scene's stage tested first does.
pub(super) const STORING: &str = "the picture of fragments that store";
pub(super) const STORED: &str = "the words fragments store";
const LOADED: &str = "the words stored over depths loaded";
const FOLLOWED: &str = "the words stored over depths loaded, another program's after";
const DRAWN: &str = "the words stored over depths just drawn";
const LAID: &str = "the words stored over depths laid alone";
const WRITTEN: &str = "the words stored over depths a program wrote";
const OWN: &str = "the words stored over a draw's own depths";
const MARKED: &str = "the words stored over stencils";
const PARTED: &str = "the words stored in parts of quads";
const SAMPLED: &str = "the words stored by some of four samples";
const COLOURLESS: &str = "the words stored beside no colour";
const MASKED: &str = "the words stored beside a colour masked";
pub(super) const PICTURES: [&str; 13] = [
    STORING, STORED, LOADED, FOLLOWED, DRAWN, LAID, WRITTEN, OWN, MARKED, PARTED, SAMPLED,
    COLOURLESS, MASKED,
];

/// Which of its fragments a stage leaves out, and when it does what: every other
/// pixel's before it stores or after, or none, its tests made after it runs or
/// before.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Stores {
    All,
    LeavingFirst,
    LeavingLast,
    Early,
}

/// Every one, a band to each.
const BANDS: u16 = 4;
pub(super) const STORES: [Stores; BANDS as usize] = [
    Stores::All,
    Stores::LeavingFirst,
    Stores::LeavingLast,
    Stores::Early,
];

/// The pixels from one band to the next, and how far short of the next it stops
/// and of either end: so quads lie across each of its edges.
pub(super) const BAND: u16 = SIDE / BANDS;
pub(super) const SHORT: u16 = 1;

/// What a pixel to the next of its quad adds to a word.
pub(super) const QUADS: u32 = 1 << 8;

/// The words stored in, one to each pixel.
const WORDS: u32 = SIDE as u32 * SIDE as u32;

/// The fragment stage of a store: the bit its instance's red numbers set in its
/// pixel's word, with how far its quad's next pixel is, and, where it `shows`
/// it, that bit as its colour.
fn storing(stores: Stores, shows: bool) -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (float, uint, boolean) = (b.float(32)?, b.int(32, false)?, b.boolean()?);
    let (v4, v4uint) = (b.vector(float, 4)?, b.vector(uint, 4)?);
    let input = StorageClass::INPUT;
    let colour = flat(&mut b, (input, v4), 0)?;
    let place = built_in(&mut b, (input, v4), BuiltIn::FRAG_COORD)?;
    let written = if shows {
        Some(located(&mut b, (StorageClass::OUTPUT, v4uint), 0)?)
    } else {
        None
    };
    let (words, word) = words_buffer(&mut b, uint, 0)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let (nought, one) = (f.module().uint(0)?, f.module().uint(1)?);
        let lies = f.op(Op::LOAD, v4, &[place])?;
        let across = part(f, float, lies, 0)?;
        let next = f.op(Op::D_PDX, float, &[across])?;
        let half = f.module().real(0.5)?;
        let next = f.op(Op::F_ADD, float, &[next, half])?;
        let next = f.op(Op::CONVERT_F_TO_U, uint, &[next])?;
        let column = f.op(Op::CONVERT_F_TO_U, uint, &[across])?;
        let down = part(f, float, lies, 1)?;
        let row = f.op(Op::CONVERT_F_TO_U, uint, &[down])?;
        let sum = f.op(Op::I_ADD, uint, &[column, row])?;
        let odd = f.op(Op::BITWISE_AND, uint, &[sum, one])?;
        let odd = f.op(Op::I_NOT_EQUAL, boolean, &[odd, nought])?;
        if stores == Stores::LeavingFirst {
            f.if_then(odd, |f| f.emit(Op::KILL, &[]))?;
        }
        let shade = f.op(Op::LOAD, v4, &[colour])?;
        let red = part(f, float, shade, 0)?;
        let number = f.op(Op::CONVERT_F_TO_U, uint, &[red])?;
        let bit = f.op(Op::SHIFT_LEFT_LOGICAL, uint, &[one, number])?;
        let many = f.module().uint(QUADS)?;
        let quads = f.op(Op::I_MUL, uint, &[next, many])?;
        let bits = f.op(Op::BITWISE_OR, uint, &[bit, quads])?;
        let side = f.module().uint(SIDE.into())?;
        let before = f.op(Op::I_MUL, uint, &[row, side])?;
        let at = f.op(Op::I_ADD, uint, &[before, column])?;
        let of = f.op(Op::ACCESS_CHAIN, word, &[words, nought, at])?;
        let (device, unordered) = (f.module().uint(1)?, f.module().uint(0)?);
        f.op(Op::ATOMIC_OR, uint, &[of, device, unordered, bits])?;
        if stores == Stores::LeavingLast {
            f.if_then(odd, |f| f.emit(Op::KILL, &[]))?;
        }
        if let Some(written) = written {
            let pixel = f.op(Op::COMPOSITE_CONSTRUCT, v4uint, &[bits, column, row, one])?;
            f.emit(Op::STORE, &[written, pixel])?;
        }
        f.emit(Op::RETURN, &[])
    })?;
    let interface: Vec<_> = [colour, place].into_iter().chain(written).collect();
    b.entry_point(ExecutionModel::FRAGMENT, main, "main", &interface)?;
    b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
    if stores == Stores::Early {
        b.execution_mode(main, ExecutionMode::EARLY_FRAGMENT_TESTS, &[])?;
    }
    b.finish()
}

/// The buffer a word of which each pixel's fragments store in, bound to the one
/// binding of [`storing`]'s stages.
struct Cells {
    held: Held,
    layout: PipelineLayout,
    set: BindSet,
}

impl Cells {
    fn new(work: &Work<'_>) -> Result<Self, Error> {
        let context = work.context;
        let set_layout = context.create_bind_set_layout(&[LayoutBinding {
            binding: 0,
            kind: DescriptorType::StorageBuffer,
            count: 1,
            access: Access::READ.with(Access::WRITE),
            stages: Reaching::FRAGMENT,
        }])?;
        let layout = context.create_pipeline_layout(&[&set_layout], PushConstants::NONE)?;
        let held = work.holding(&vec![0; WORDS as usize * 4], BufferUsage::STORAGE)?;
        let resources = [Resource::Buffer {
            buffer: &held.1,
            offset: 0,
            size: u64::from(WORDS) * 4,
        }];
        let set = context.create_bind_set(&set_layout, &in_binding_order(&resources))?;
        Ok(Self { held, layout, set })
    }

    /// What is stored in it, as the picture called `name`.
    fn picture(&self, name: &'static str) -> Result<Picture, Error> {
        Ok(Picture {
            of: Subject::Named(name),
            side: SIDE,
            samples: 1,
            sample_bytes: 4,
            bytes: bytes_of(&read_words(&self.held.0, WORDS)?),
        })
    }
}

/// The depths what hides something lies at, what it hides at, and what hides
/// nothing at.
const HIDING: f32 = 0.25;
pub(super) const HIDDEN: f32 = 0.5;
const BEHIND: f32 = 0.75;

/// The lower half of a picture, nearer than any band; and band `at`, whose bit
/// is numbered as it is.
pub(super) fn hidden() -> Instance {
    let side = f32::from(SIDE);
    Instance {
        rect: [0.0, side / 2.0, side, side / 2.0],
        colour: [0.0; 4],
        depth: HIDING,
    }
}
pub(super) fn band(at: u16) -> Instance {
    Instance {
        rect: [
            f32::from(at * BAND + SHORT),
            f32::from(SHORT),
            f32::from(BAND - SHORT),
            f32::from(SIDE - 2 * SHORT),
        ],
        colour: [f32::from(at), 0.0, 0.0, 1.0],
        depth: BEHIND,
    }
}

/// The bands that store, each half hidden: what they show and what they store.
fn banded(work: &Work<'_>) -> Result<Vec<Picture>, Error> {
    let context = work.context;
    let cells = Cells::new(work)?;
    let tests = Some(nearer(DEPTH_STENCIL));
    let pipelines: Vec<RenderPipeline> = STORES
        .iter()
        .map(|&stores| {
            let fragment = module(context, storing(stores, true))?;
            work.varied(&Fixed {
                shades: Shades::Own(&fragment),
                layout: Some(&cells.layout),
                depth_stencil: tests,
                ..Fixed::plain(Topology::TriangleStrip, &[whole(MEASURED)])
            })
        })
        .collect::<Result<_, _>>()?;
    let hiding = work.varied(&Fixed {
        shades: Shades::Nothing,
        depth_stencil: tests,
        ..Fixed::plain(
            Topology::TriangleStrip,
            &[target(MEASURED, None, ColourMask::NONE)],
        )
    })?;
    let instances = work.hold(core::iter::once(hidden()).chain((0..BANDS).map(band)))?;
    let bound = work.bound(&instances);
    let shown = work.target(MEASURED, 1)?;
    let depth = square(
        context,
        (DEPTH_STENCIL, SIDE, 1),
        ImageUsage::DEPTH_STENCIL_ATTACHMENT,
    )?;
    let pass = Pass {
        colour: &attach(
            core::iter::once(&shown),
            Load::Clear(ClearValue::Uint(UNMEASURED)),
        ),
        depth_stencil: Some(DepthStencilAttachment {
            view: &depth.view,
            depth_load: FARTHEST,
            stencil_load: FARTHEST,
        }),
        area: everywhere(),
    };
    let mut commands = context.command_buffer();
    commands.render_pass(&pass, |drawer| {
        drawer.draw(&PLAINLY.draw(&hiding, &bound), 0..SQUARE, 0..1)?;
        for (at, pipeline) in (1..).zip(&pipelines) {
            let sets = [&cells.set];
            let band = Draw {
                sets: &sets,
                ..PLAINLY.draw(pipeline, &bound)
            };
            drawer.draw(&band, 0..SQUARE, at..at + 1)?;
        }
        Ok(())
    })?;
    work.run(&commands)?;
    let mut left = work.pictures(core::iter::once(&shown), (1, None), |_| {
        Subject::Named(STORING)
    })?;
    left.push(cells.picture(STORED)?);
    Ok(left)
}

/// What a step of a scene draws by.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum By {
    /// No fragment stage, beside the colour.
    Laid,
    /// A stage writing its colour alone, into these samples of each pixel.
    Colour(u32),
    /// The same, marking each pixel's stencil and nothing of its depth.
    Marking,
    /// A stage storing, its tests made once it has run.
    Storing,
    /// The same, its tests made before.
    First,
}

/// What a scene's steps have beside them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Beside {
    /// A colour, written by every stage there is.
    Colour,
    /// One every pipeline masks whole.
    Masked,
    /// No colour.
    Nothing,
}

/// What hides some of what a stage tested first stores in, and all that draws
/// it.
pub(super) struct Scene {
    pub(super) name: &'static str,
    /// The samples each of its pixels holds.
    pub(super) samples: u32,
    pub(super) beside: Beside,
    pub(super) instances: Vec<Instance>,
    /// What each of its passes draws in turn, the first over nothing and each
    /// after it over what the last left.
    pub(super) passes: Vec<Vec<(By, Range<u32>)>>,
}

/// The seed what hides a place, or does not, is keyed from.
const SEED: u64 = 0xea51_7e57;

/// Whether place `at` of layer `layer` hides what is drawn there.
fn hides(layer: u32, at: u32) -> bool {
    let key = tairix_mix::numbered(SEED + u64::from(layer), u64::from(at));
    picked([0.0, 1.0, 1.0, 0.0], key, 0) > 0.5
}

/// Place `at`, `past` pixels along each side past where it lies, at `depth`, its
/// bit numbered `bit`.
fn placed(at: u32, (past, bit): (f32, u32), depth: f32) -> Instance {
    let [left, top, width, height] = covering(place(at));
    Instance {
        rect: [left + past, top + past, width, height],
        colour: [f32::from(narrow(bit)), 0.0, 0.0, 1.0],
        depth,
    }
}

/// The places of a row of them, of layer `layer`.
const fn row(layer: u32, row: u32) -> Range<u32> {
    let first = layer * LAYER + row * PLACES as u32;
    first..first + PLACES as u32
}

/// Every place of layer `layer`.
const fn all(layer: u32) -> Range<u32> {
    layer * LAYER..(layer + 1) * LAYER
}

/// Every scene.
pub(super) fn scenes() -> [Scene; 11] {
    // What hides some places and lies behind the rest, what each is stored in
    // by, and what stores in all of them whatever hides them.
    let hiding = |layer: u32, past: f32| {
        (0..LAYER).map(move |at| {
            let depth = if hides(layer, at) { HIDING } else { BEHIND };
            placed(at, (past, 0), depth)
        })
    };
    let stored = || (0..LAYER).map(|at| placed(at, (0.0, 1), HIDDEN));
    let after = (0..LAYER).map(|at| placed(at, (0.0, 2), BEHIND));
    // A place it marks nothing of is drawn of no width.
    let marking = (0..LAYER).map(|at| {
        let [left, top, _, height] = covering(place(at));
        let marked = placed(at, (0.0, 0), HIDING);
        if hides(0, at) {
            marked
        } else {
            Instance {
                rect: [left, top, 0.0, height],
                ..marked
            }
        }
    });
    let by_turns = |steps: &[(By, u32)]| {
        let rows = 0..u32::from(PLACES);
        let turn = |at| steps.iter().map(move |&(by, layer)| (by, row(layer, at)));
        vec![rows.flat_map(turn).collect()]
    };
    let every_sample = By::Colour(u32::MAX);
    let scene = |name, instances, passes| Scene {
        name,
        samples: 1,
        beside: Beside::Colour,
        instances,
        passes,
    };
    let two = |past| hiding(0, past).chain(stored()).collect::<Vec<_>>();
    let uncoloured = |name, beside| Scene {
        beside,
        ..scene(name, two(0.0), by_turns(&[(By::First, 0), (By::First, 1)]))
    };
    let loaded = vec![(every_sample, all(0))];
    [
        scene(
            LOADED,
            two(0.0),
            vec![loaded.clone(), vec![(By::First, all(1))]],
        ),
        scene(
            FOLLOWED,
            hiding(0, 0.0).chain(stored()).chain(after).collect(),
            vec![loaded, vec![(By::First, all(1)), (By::Storing, all(2))]],
        ),
        scene(
            DRAWN,
            two(0.0),
            by_turns(&[(every_sample, 0), (By::First, 1)]),
        ),
        scene(LAID, two(0.0), by_turns(&[(By::Laid, 0), (By::First, 1)])),
        scene(
            WRITTEN,
            two(0.0),
            by_turns(&[(By::Storing, 0), (By::First, 1)]),
        ),
        scene(
            OWN,
            hiding(0, 0.0)
                .zip(stored())
                .flat_map(<[_; 2]>::from)
                .collect(),
            vec![vec![(By::First, 0..2 * LAYER)]],
        ),
        scene(
            MARKED,
            marking.chain(stored()).collect(),
            by_turns(&[(By::Marking, 0), (By::First, 1)]),
        ),
        scene(
            PARTED,
            two(1.0),
            by_turns(&[(every_sample, 0), (By::First, 1)]),
        ),
        Scene {
            samples: SAMPLES,
            ..scene(
                SAMPLED,
                hiding(0, 0.0)
                    .chain(hiding(1, 0.0))
                    .chain(stored())
                    .collect(),
                by_turns(&[
                    (By::Colour(0b0011), 0),
                    (By::Colour(0b1100), 1),
                    (By::First, 2),
                ]),
            )
        },
        uncoloured(COLOURLESS, Beside::Nothing),
        uncoloured(MASKED, Beside::Masked),
    ]
}

/// The fragment stages the scenes are drawn by.
struct Shading {
    /// One writing its colour alone.
    painting: ShaderModule,
    /// Those that store, tested once they have run and before, and show it.
    storing: [ShaderModule; 2],
    /// One tested before it runs, that writes no colour.
    colourless: ShaderModule,
}

impl Shading {
    fn new(work: &Work<'_>) -> Result<Self, Error> {
        let store = |stores, shows| module(work.context, storing(stores, shows));
        Ok(Self {
            painting: painting(work.context, (Component::Uint, 1))?,
            storing: [store(Stores::All, true)?, store(Stores::Early, true)?],
            colourless: store(Stores::Early, false)?,
        })
    }
}

impl Scene {
    /// Its steps, whichever pass draws each.
    pub(super) fn steps(&self) -> impl Iterator<Item = &(By, Range<u32>)> {
        self.passes.iter().flatten()
    }

    /// Whether a stencil hides what it hides, not a depth.
    pub(super) fn marks(&self) -> bool {
        self.steps().any(|(by, _)| *by == By::Marking)
    }

    /// Whether `work`'s device holds what it draws into.
    fn stated(&self, work: &Work<'_>) -> bool {
        let of = |features: FormatFeatures| {
            if self.samples > 1 {
                features.with(FormatFeatures::MULTISAMPLED)
            } else {
                features
            }
        };
        work.states(DEPTH_STENCIL, of(FormatFeatures::DEPTH_STENCIL))
            && (self.beside == Beside::Nothing
                || work.states(MEASURED, of(FormatFeatures::COLOR_ATTACHMENT)))
    }

    /// What a step drawing `by` something is tested by.
    fn tests(&self, by: By) -> DepthStencilState {
        let alone = |compare, pass| DepthStencilState {
            depth_compare: CompareOp::Always,
            depth_write: false,
            stencil: Some([face(compare, (StencilOp::Keep, pass, StencilOp::Keep)); 2]),
            ..nearer(DEPTH_STENCIL)
        };
        match by {
            By::Marking => alone(CompareOp::Always, StencilOp::Replace),
            By::First if self.marks() => alone(CompareOp::NotEqual, StencilOp::Keep),
            _ => nearer(DEPTH_STENCIL),
        }
    }

    /// The pipeline drawing `by` something, storing in `cells`.
    fn pipeline(
        &self,
        work: &Work<'_>,
        (shading, cells): (&Shading, &Cells),
        by: By,
    ) -> Result<RenderPipeline, Error> {
        let (shades, stores) = match by {
            By::Laid => (Shades::Nothing, false),
            By::Colour(_) | By::Marking => (Shades::Own(&shading.painting), false),
            By::Storing => (Shades::Own(&shading.storing[0]), true),
            By::First if self.beside == Beside::Colour => (Shades::Own(&shading.storing[1]), true),
            By::First => (Shades::Own(&shading.colourless), true),
        };
        let written = if by == By::Laid || self.beside == Beside::Masked {
            target(MEASURED, None, ColourMask::NONE)
        } else {
            whole(MEASURED)
        };
        let targets: &[ColourTarget] = if self.beside == Beside::Nothing {
            &[]
        } else {
            &[written]
        };
        work.varied(&Fixed {
            shades,
            layout: stores.then_some(&cells.layout),
            depth_stencil: Some(self.tests(by)),
            multisample: match by {
                By::Colour(mask) => Multisample {
                    mask,
                    ..every(self.samples)
                },
                _ => every(self.samples),
            },
            ..Fixed::plain(Topology::TriangleStrip, targets)
        })
    }

    /// What is stored as it is drawn on `work`'s device.
    fn left(&self, work: &Work<'_>, shading: &Shading) -> Result<Picture, Error> {
        let cells = Cells::new(work)?;
        let mut pipelines: Vec<(By, RenderPipeline)> = Vec::new();
        for &(by, _) in self.steps() {
            if !pipelines.iter().any(|(made, _)| *made == by) {
                pipelines.push((by, self.pipeline(work, (shading, &cells), by)?));
            }
        }
        let made = |by: By| {
            let pipeline = pipelines.iter().find(|(made, _)| *made == by);
            pipeline
                .map(|(_, pipeline)| pipeline)
                .ok_or(Error::Malformed)
        };
        let instances = work.hold(self.instances.iter().copied())?;
        let bound = work.bound(&instances);
        let shown = if self.beside == Beside::Nothing {
            None
        } else {
            Some(work.target(MEASURED, self.samples)?)
        };
        let depth = square(
            work.context,
            (DEPTH_STENCIL, SIDE, self.samples),
            ImageUsage::DEPTH_STENCIL_ATTACHMENT,
        )?;
        let mut commands = work.context.command_buffer();
        let mut loads = (Load::Clear(ClearValue::Uint(UNMEASURED)), FARTHEST);
        for steps in &self.passes {
            let (colour, deep) = core::mem::replace(&mut loads, (Load::Keep, Load::Keep));
            let pass = Pass {
                colour: &attach(shown.iter(), colour),
                depth_stencil: Some(DepthStencilAttachment {
                    view: &depth.view,
                    depth_load: deep,
                    stencil_load: deep,
                }),
                area: everywhere(),
            };
            commands.render_pass(&pass, |drawer| {
                for (by, places) in steps {
                    let sets = [&cells.set];
                    let stores = matches!(by, By::Storing | By::First);
                    let step = Draw {
                        sets: if stores { &sets } else { &[] },
                        ..PLAINLY.draw(made(*by)?, &bound)
                    };
                    drawer.draw(&step, 0..SQUARE, places.clone())?;
                }
                Ok(())
            })?;
        }
        work.run(&commands)?;
        cells.picture(self.name)
    }
}

/// What fragments store, where the device states they may.
pub(super) fn pictures(work: &Work<'_>, left: &mut Vec<Picture>) -> Result<(), Error> {
    if !work.offers(Features::FRAGMENT_STORES) || !work.states(MEASURED, asked(1)) {
        return Ok(());
    }
    left.extend(banded(work)?);
    let shading = Shading::new(work)?;
    for scene in scenes() {
        if scene.stated(work) {
            left.push(scene.left(work, &shading)?);
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "stores_tests.rs"]
mod tests;
