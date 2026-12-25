//! The stages' render work: what a draw does beside writing a colour, a small
//! picture to each thing. A fragment stage leaves out every other pixel, with
//! the depths they would have written, or, its tests made first, without; leaves
//! its colour unwritten there, which is nought; gives a depth of its own; covers
//! those samples it names, or its colour's alpha does; and reads which its
//! primitive covers. A layer drawn before it and one
//! after tell which depths it left, and a second target, blended into, which
//! fragments and samples it left at all. A point's fragments read where on it they
//! lie, a rectangle's their varyings with perspective and without, and each
//! the way it faces; and a layer's depths are offset both ways between those of
//! another.
//!
//! No depths compared are equal; an offset, whose steps a device may make as
//! great as two of its depth's, is at least twice and at most half what would
//! change a comparison; and a varying is read as a whole number no value it
//! takes is near. So any conforming device leaves the same.

use alloc::vec;
use alloc::vec::Vec;

use tairix_gpu::{
    Aspects, ClearValue, ColourMask, ColourTarget, CompareOp, CullMode, DepthBias,
    DepthStencilAttachment, DepthStencilState, Error, Format, FormatFeatures, ImageUsage, Load,
    Multisample, Pass, Rasterization, RenderPipeline, ShaderModule, Topology,
};
use tairix_spirv::enumerant::{
    BuiltIn, Capability, Decoration, ExecutionMode, ExecutionModel, StorageClass,
};
use tairix_spirv::{Admitted, Arg, BuildError, Builder, Component, Function, Id, Op, Version};

use super::picture::{Picture, Subject};
use super::small::{
    asked, attach, covering, every, everywhere, picked, place, whole, Layer, Of, Reading, Work,
    LAYER, SAMPLES, SIDE, VIEWED,
};
use super::{
    attached, built_in, flat, located, painting, square, target, Fixed, Held, Instance, Shades,
    Target, ADDING, COLOUR, CULLED, ONE_SAMPLE, SQUARE,
};

/// What a fragment stage does beside writing its colour.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Effect {
    /// Leaves out every other pixel.
    Leaves,
    /// The same, its tests made before it runs.
    LeavesLate,
    /// Writes no colour to every other pixel.
    Omits,
    /// Gives the depth its instance's alpha is.
    Deepens,
    /// Covers the samples of the bits its instance's alpha is.
    Covers,
    /// Is covered by its colour's alpha.
    Fades,
    /// Colours by the samples its primitive covers.
    Shows,
}

/// How many effects there are.
const AFFECTING: u32 = 7;

/// Each effect, what its picture is called and whether it asks for more than
/// one sample a pixel.
pub(super) const EFFECTS: [(Effect, &str, bool); AFFECTING as usize] = [
    (Effect::Leaves, "the picture of discards", false),
    (
        Effect::LeavesLate,
        "the picture of discards after early tests",
        false,
    ),
    (
        Effect::Omits,
        "the picture of colours left unwritten",
        false,
    ),
    (Effect::Deepens, "the picture of written depths", false),
    (Effect::Covers, "the picture of written coverage", false),
    (Effect::Fades, "the picture of coverage by alpha", true),
    (Effect::Shows, "the picture of coverage read", true),
];

/// What the pictures of a point's fragments and of a rectangle's are called.
pub(super) const POINTS: &str = "the picture of points";
pub(super) const VARYINGS: &str = "the picture of varyings";

/// The depth an effect's picture is tested by, the target it is added into
/// beside, whose format holds nothing below nought, and the target a stage
/// writes what it measures to.
const DEPTH: Format = Format::Depth32Float;
pub(super) const BESIDE: Format = Format::Rg11B10Float;
const MEASURED: Format = Format::Rgba32Uint;

/// What an effect's picture and one a stage measures into are cleared to.
pub(super) const UNPAINTED: [f32; 4] = [0.0; 4];
pub(super) const UNMEASURED: [u32; 4] = [99; 4];

/// Where each layer starts among the instances: that before an effect's, that
/// after it, each effect's, the points, and the two an offset is told by.
const AFTER: u32 = LAYER;
const AFFECTED: u32 = 2 * LAYER;
const DOTTED: u32 = AFFECTED + LAYER * AFFECTING;
const BETWEEN: u32 = DOTTED + LAYER;
const OFFSET: u32 = BETWEEN + LAYER;
const RECTANGLES: u32 = OFFSET + LAYER;
const INSTANCES: u32 = RECTANGLES + 2;

/// The largest point drawn: none wider than two places and a half.
const LARGEST_POINT: f32 = 6.0;

/// How far a varying runs across a rectangle, and how many times as far from
/// the eye its far edge lies than its near: no value it takes at a pixel's
/// centre, with perspective or without, is within a twentieth of a whole
/// number.
pub(super) const ACROSS: f32 = 36.0;
pub(super) const FARTHER: f32 = 4.0;

/// The depth an offset layer is drawn at, and how far it is offset where a
/// step is one of its depth's.
pub(super) const LEVEL: f32 = 0.5;
pub(super) const OFFSET_BY: f32 = 0.0625;

/// The seed every instance's colour and depth are keyed from.
const SEED: u64 = 0x57a6_e515;

/// Instance `at` of the stages'.
pub(super) fn staged(at: u32) -> Instance {
    let key = tairix_mix::numbered(SEED, u64::from(at));
    let binary = |pair| picked([0.0, 1.0, 0.0, 1.0], key, pair);
    let thirty_seconds = |first: f32| (first + picked([0.0, 8.0, 16.0, 24.0], key, 3)) / 32.0;
    let plain = |depth| Instance {
        rect: covering(place(at % LAYER)),
        colour: [binary(0), binary(1), binary(2), 1.0],
        depth,
    };
    match at {
        0..AFTER => plain(thirty_seconds(2.0)),
        AFTER..AFFECTED => plain(thirty_seconds(6.0)),
        AFFECTED..DOTTED => {
            let [red, green, blue, _] = plain(0.0).colour;
            let effect = EFFECTS[((at - AFFECTED) / LAYER) as usize].0;
            let alpha = match effect {
                Effect::Leaves | Effect::LeavesLate | Effect::Omits | Effect::Shows => 1.0,
                Effect::Deepens => (1.0 + picked([0.0, 8.0, 16.0, 24.0], key, 4)) / 32.0,
                Effect::Covers => {
                    picked([0.0, 1.0, 2.0, 3.0], key, 4) + picked([0.0, 4.0, 8.0, 12.0], key, 5)
                }
                Effect::Fades => binary(4),
            };
            let [left, top, width, height] = covering(place(at % LAYER));
            // Its edges cross pixels between the standard sample positions.
            let inset = if effect == Effect::Shows { 0.5 } else { 0.0 };
            Instance {
                rect: [left + inset, top + inset, width, height],
                colour: [red, green, blue, alpha],
                depth: thirty_seconds(4.0),
            }
        }
        DOTTED..BETWEEN => {
            let [left, top, ..] = covering(place(at % LAYER));
            let side = picked([2.0, 4.0, LARGEST_POINT, 2.0], key, 0);
            Instance {
                rect: [left, top, 0.0, 0.0],
                colour: [side, picked([1.0, 2.0, 3.0, 4.0], key, 1), 0.0, 1.0],
                depth: LEVEL,
            }
        }
        BETWEEN..OFFSET => plain(picked([0.25, 0.468_75, 0.531_25, 0.75], key, 3)),
        OFFSET..RECTANGLES => plain(LEVEL),
        // Two beside one another, the second mirrored, so facing away.
        _ => {
            let side = f32::from(SIDE);
            let across = if at == RECTANGLES {
                [0.0, 0.0, side / 2.0, side]
            } else {
                [side, 0.0, -side / 2.0, side]
            };
            Instance {
                rect: across,
                colour: [0.0, 7.0, 0.0, FARTHER],
                depth: LEVEL,
            }
        }
    }
}

/// Whether the pixel placed at `centre` is one of every other: `op` of the last
/// bit of its column and row together, and nought.
fn every_other(f: &mut Function<'_>, centre: Id, op: Op) -> Result<Id, BuildError> {
    let b = f.module();
    let (float, uint, boolean) = (b.float(32)?, b.int(32, false)?, b.boolean()?);
    let v4 = b.vector(float, 4)?;
    let centre = f.op(Op::LOAD, v4, &[centre])?;
    let mut axes = [centre; 2];
    for (axis, along) in (0..).zip(&mut axes) {
        let args = [Arg::Id(centre), Arg::Word(axis)];
        let place = f.op_args(Op::COMPOSITE_EXTRACT, float, &args)?;
        *along = f.op(Op::CONVERT_F_TO_U, uint, &[place])?;
    }
    let sum = f.op(Op::I_ADD, uint, &axes)?;
    let (least, nought) = (f.module().uint(1)?, f.module().uint(0)?);
    let odd = f.op(Op::BITWISE_AND, uint, &[sum, least])?;
    f.op(op, boolean, &[odd, nought])
}

/// The fragment stage of `effect`, writing its colour to each of `targets`
/// targets.
fn affecting(effect: Effect, targets: u32) -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (float, int) = (b.float(32)?, b.int(32, true)?);
    let v4 = b.vector(float, 4)?;
    let masks = {
        let one = b.uint(1)?;
        b.array(int, one)?
    };
    let mask_in = b.pointer(StorageClass::INPUT, int)?;
    let mask_out = b.pointer(StorageClass::OUTPUT, int)?;
    let colour = flat(&mut b, (StorageClass::INPUT, v4), 0)?;
    let written = (0..targets)
        .map(|location| located(&mut b, (StorageClass::OUTPUT, v4), location))
        .collect::<Result<Vec<Id>, _>>()?;
    let mut interface = vec![colour];
    interface.extend(&written);
    let named = match effect {
        Effect::Leaves | Effect::LeavesLate | Effect::Omits => {
            Some((StorageClass::INPUT, v4, BuiltIn::FRAG_COORD))
        }
        Effect::Deepens => Some((StorageClass::OUTPUT, float, BuiltIn::FRAG_DEPTH)),
        Effect::Covers => Some((StorageClass::OUTPUT, masks, BuiltIn::SAMPLE_MASK)),
        Effect::Shows => Some((StorageClass::INPUT, masks, BuiltIn::SAMPLE_MASK)),
        Effect::Fades => None,
    };
    if let Some((class, ty, which)) = named {
        let variable = built_in(&mut b, (class, ty), which)?;
        if effect == Effect::Shows {
            b.decorate(variable, Decoration::FLAT, &[])?;
        }
        interface.push(variable);
    }
    let beside = interface.last().copied().unwrap_or(colour);
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let shade = f.op(Op::LOAD, v4, &[colour])?;
        let part = |f: &mut Function<'_>, of: Id, at: u32| {
            f.op_args(Op::COMPOSITE_EXTRACT, float, &[Arg::Id(of), Arg::Word(at)])
        };
        let alpha = part(f, shade, 3)?;
        let (one, zero) = (f.module().real(1.0)?, f.module().sint(0)?);
        let mut shown = f.op_args(
            Op::COMPOSITE_INSERT,
            v4,
            &[Arg::Id(one), Arg::Id(shade), Arg::Word(3)],
        )?;
        let mut written_where = None;
        match effect {
            Effect::Leaves | Effect::LeavesLate => {
                let left = every_other(f, beside, Op::I_NOT_EQUAL)?;
                f.if_then(left, |f| f.emit(Op::KILL, &[]))?;
            }
            Effect::Omits => written_where = Some(every_other(f, beside, Op::I_EQUAL)?),
            Effect::Deepens => f.emit(Op::STORE, &[beside, alpha])?,
            Effect::Covers => {
                let bits = f.op(Op::CONVERT_F_TO_S, int, &[alpha])?;
                let at = f.op(Op::ACCESS_CHAIN, mask_out, &[beside, zero])?;
                f.emit(Op::STORE, &[at, bits])?;
            }
            Effect::Fades => shown = shade,
            Effect::Shows => {
                let at = f.op(Op::ACCESS_CHAIN, mask_in, &[beside, zero])?;
                let bits = f.op(Op::LOAD, int, &[at])?;
                let least = f.module().sint(1)?;
                let mut channels = [one; 4];
                for (sample, channel) in (0i32..).zip(&mut channels) {
                    let sample = f.module().sint(sample)?;
                    let bit = f.op(Op::SHIFT_RIGHT_LOGICAL, int, &[bits, sample])?;
                    let bit = f.op(Op::BITWISE_AND, int, &[bit, least])?;
                    *channel = f.op(Op::CONVERT_S_TO_F, float, &[bit])?;
                }
                shown = f.op(Op::COMPOSITE_CONSTRUCT, v4, &channels)?;
            }
        }
        let writes = |f: &mut Function<'_>| {
            let mut targets = written.iter();
            targets.try_for_each(|&target| f.emit(Op::STORE, &[target, shown]))
        };
        match written_where {
            Some(kept) => f.if_then(kept, writes)?,
            None => writes(f)?,
        }
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(ExecutionModel::FRAGMENT, main, "main", &interface)?;
    b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
    match effect {
        Effect::Deepens => b.execution_mode(main, ExecutionMode::DEPTH_REPLACING, &[])?,
        Effect::LeavesLate => b.execution_mode(main, ExecutionMode::EARLY_FRAGMENT_TESTS, &[])?,
        _ => {}
    }
    b.finish()
}

/// The varyings a rectangle's vertices give its fragments: how far along it and
/// down, with perspective, without, and at the centroid.
const VARIED: [(u32, Option<Decoration>); 3] = [
    (1, None),
    (2, Some(Decoration::NO_PERSPECTIVE)),
    (3, Some(Decoration::CENTROID)),
];

/// The varyings of [`VARIED`] in `class`, each a `v2`.
fn varied(b: &mut Builder, (class, v2): (StorageClass, Id)) -> Result<[Id; 3], BuildError> {
    let mut varyings = [v2; VARIED.len()];
    for (varying, (location, how)) in varyings.iter_mut().zip(VARIED) {
        *varying = located(b, (class, v2), location)?;
        if let Some(how) = how {
            b.decorate(*varying, how, &[])?;
        }
    }
    Ok(varyings)
}

/// The vertex stage of what a fragment stage measures: each corner where its
/// instance's rectangle puts it, as far from the eye as the rectangle's far
/// edge is where the instance's alpha says, its point as wide as its red, and
/// its varyings.
fn measured() -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let float = b.float(32)?;
    let (v2, v4) = (b.vector(float, 2)?, b.vector(float, 4)?);
    let input = StorageClass::INPUT;
    let corner = located(&mut b, (input, v2), 0)?;
    let rect = located(&mut b, (input, v4), 1)?;
    let colour = located(&mut b, (input, v4), 2)?;
    let depth = located(&mut b, (input, float), 3)?;
    let output = StorageClass::OUTPUT;
    let position = built_in(&mut b, (output, v4), BuiltIn::POSITION)?;
    let size = built_in(&mut b, (output, float), BuiltIn::POINT_SIZE)?;
    let passed = flat(&mut b, (output, v4), 0)?;
    let varyings = varied(&mut b, (output, v2))?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let loaded = |f: &mut Function<'_>, ty: Id, of: Id| f.op(Op::LOAD, ty, &[of]);
        let part = |f: &mut Function<'_>, of: Id, at: u32| {
            f.op_args(Op::COMPOSITE_EXTRACT, float, &[Arg::Id(of), Arg::Word(at)])
        };
        let (at, rectangle) = (loaded(f, v2, corner)?, loaded(f, v4, rect)?);
        let (shade, level) = (loaded(f, v4, colour)?, loaded(f, float, depth)?);
        let one = f.module().real(1.0)?;
        // One at its near edge, and as much as its alpha at its far.
        let (along, far) = (part(f, at, 0)?, part(f, shade, 3)?);
        let more = f.op(Op::F_SUB, float, &[far, one])?;
        let more = f.op(Op::F_MUL, float, &[along, more])?;
        let away = f.op(Op::F_ADD, float, &[one, more])?;
        let scale = f.module().real(2.0 / f32::from(VIEWED))?;
        let mut axes = [one; 2];
        for (axis, to) in (0..).zip(&mut axes) {
            let (from, extent) = (part(f, rectangle, axis)?, part(f, rectangle, axis + 2)?);
            let of = part(f, at, axis)?;
            let along = f.op(Op::F_MUL, float, &[of, extent])?;
            let pixel = f.op(Op::F_ADD, float, &[from, along])?;
            let scaled = f.op(Op::F_MUL, float, &[pixel, scale])?;
            let centred = f.op(Op::F_SUB, float, &[scaled, one])?;
            *to = f.op(Op::F_MUL, float, &[centred, away])?;
        }
        let deep = f.op(Op::F_MUL, float, &[level, away])?;
        let placed = [axes[0], axes[1], deep, away];
        let placed = f.op(Op::COMPOSITE_CONSTRUCT, v4, &placed)?;
        f.emit(Op::STORE, &[position, placed])?;
        let wide = part(f, shade, 0)?;
        f.emit(Op::STORE, &[size, wide])?;
        f.emit(Op::STORE, &[passed, shade])?;
        let (run, fall) = (f.module().real(ACROSS)?, f.module().real(SIDE.into())?);
        let run = f.op(Op::F_MUL, float, &[along, run])?;
        let down = part(f, at, 1)?;
        let fall = f.op(Op::F_MUL, float, &[down, fall])?;
        let given = f.op(Op::COMPOSITE_CONSTRUCT, v2, &[run, fall])?;
        for varying in varyings {
            f.emit(Op::STORE, &[varying, given])?;
        }
        f.emit(Op::RETURN, &[])
    })?;
    let mut interface = vec![corner, rect, colour, depth, position, size, passed];
    interface.extend(varyings);
    b.entry_point(ExecutionModel::VERTEX, main, "main", &interface)?;
    b.finish()
}

/// What a varying at the centroid is counted up by, past the way a rectangle
/// faces and its instance's green.
pub(super) const CENTROIDS: u16 = 16;

/// The fragment stage of what is measured, as whole numbers: of a point, the
/// column and row of its square a pixel is, the way it faces and its instance's
/// green; of a rectangle, how far along with perspective, how far along and
/// down without, and the rest together with how far along at the centroid.
fn measuring(points: bool) -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (float, uint, boolean) = (b.float(32)?, b.int(32, false)?, b.boolean()?);
    let (v2, v4, v4uint) = (b.vector(float, 2)?, b.vector(float, 4)?, b.vector(uint, 4)?);
    let input = StorageClass::INPUT;
    let colour = flat(&mut b, (input, v4), 0)?;
    let faces = built_in(&mut b, (input, boolean), BuiltIn::FRONT_FACING)?;
    let written = located(&mut b, (StorageClass::OUTPUT, v4uint), 0)?;
    let mut interface = vec![colour, faces, written];
    if points {
        interface.push(built_in(&mut b, (input, v2), BuiltIn::POINT_COORD)?);
    } else {
        interface.extend(varied(&mut b, (input, v2))?);
    }
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let shade = f.op(Op::LOAD, v4, &[colour])?;
        let part = |f: &mut Function<'_>, of: Id, at: u32| {
            f.op_args(Op::COMPOSITE_EXTRACT, float, &[Arg::Id(of), Arg::Word(at)])
        };
        let whole = |f: &mut Function<'_>, value: Id| f.op(Op::CONVERT_F_TO_U, uint, &[value]);
        let (one, nought) = (f.module().uint(1)?, f.module().uint(0)?);
        let front = f.op(Op::LOAD, boolean, &[faces])?;
        let front = f.op(Op::SELECT, uint, &[front, one, nought])?;
        let tag = part(f, shade, 1)?;
        let tag = whole(f, tag)?;
        let measured = if points {
            let along = f.op(Op::LOAD, v2, &[interface[3]])?;
            let wide = part(f, shade, 0)?;
            let pixel = f.op(Op::VECTOR_TIMES_SCALAR, v2, &[along, wide])?;
            let (column, row) = (part(f, pixel, 0)?, part(f, pixel, 1)?);
            [whole(f, column)?, whole(f, row)?, front, tag]
        } else {
            let tagged = f.op(Op::I_ADD, uint, &[front, tag])?;
            let given = |f: &mut Function<'_>, varying: usize, axis: u32| {
                let varying = f.op(Op::LOAD, v2, &[interface[3 + varying]])?;
                let value = part(f, varying, axis)?;
                whole(f, value)
            };
            let deep = given(f, 0, 0)?;
            let (across, down) = (given(f, 1, 0)?, given(f, 1, 1)?);
            let centroid = given(f, 2, 0)?;
            let counts = f.module().uint(CENTROIDS.into())?;
            let centroid = f.op(Op::I_MUL, uint, &[centroid, counts])?;
            let rest = f.op(Op::I_ADD, uint, &[centroid, tagged])?;
            [deep, across, down, rest]
        };
        let shown = f.op(Op::COMPOSITE_CONSTRUCT, v4uint, &measured)?;
        f.emit(Op::STORE, &[written, shown])?;
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(ExecutionModel::FRAGMENT, main, "main", &interface)?;
    b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
    b.finish()
}

/// The nearer fragment wins and records its depth of `format`.
const fn nearer(format: Format) -> DepthStencilState {
    DepthStencilState {
        format,
        depth_compare: CompareOp::Less,
        depth_write: true,
        stencil: None,
    }
}

/// What draws the stages' pictures.
struct Stages<'w> {
    work: &'w Work<'w>,
    instances: Held,
    /// The stage writing a colour alone, to one target and to two.
    plain: [ShaderModule; 2],
}

impl Stages<'_> {
    /// `stage`'s module.
    fn module(&self, stage: Result<Admitted, BuildError>) -> Result<ShaderModule, Error> {
        let admitted = stage.map_err(|_| Error::Malformed)?;
        self.work.context.create_shader_module(admitted)
    }

    /// A pass over a target of each of `formats` and a depth of `format`, each of
    /// `samples` samples a pixel and cleared, `layers` drawn into it: the
    /// targets.
    fn tested(
        &self,
        (formats, format, samples): (&[Format], Format, u32),
        layers: &[Layer<'_>],
    ) -> Result<Vec<Of>, Error> {
        let work = self.work;
        let shown: Vec<Of> = formats
            .iter()
            .map(|&format| work.target(format, samples))
            .collect::<Result<_, _>>()?;
        let usage = ImageUsage::DEPTH_STENCIL_ATTACHMENT;
        let depth: Target = square(work.context, (format, SIDE, samples), usage)?;
        let cleared = Load::Clear(ClearValue::DepthStencil {
            depth: 1.0,
            stencil: 0,
        });
        let unpainted = Load::Clear(ClearValue::Float(UNPAINTED));
        let pass = Pass {
            colour: &attach(shown.iter(), unpainted),
            depth_stencil: Some(DepthStencilAttachment {
                view: &depth.view,
                depth_load: cleared,
                stencil_load: Load::Keep,
            }),
            area: everywhere(),
        };
        let mut commands = work.context.command_buffer();
        work.lay_squares(&mut commands, &pass, &self.instances, layers)?;
        work.run(&commands)?;
        Ok(shown)
    }

    /// The pictures effect `at` of [`EFFECTS`] leaves on `samples` samples a
    /// pixel, between a layer drawn before it and one after: what it draws,
    /// and, where the device states it blends [`BESIDE`], what it is added to
    /// beside.
    fn affected(
        &self,
        at: usize,
        (samples, reading): (u32, Option<&Reading>),
    ) -> Result<Vec<Picture>, Error> {
        let work = self.work;
        let (effect, name, _) = EFFECTS[at];
        let blended = asked(samples).with(FormatFeatures::BLENDED);
        let added = target(BESIDE, Some(ADDING), ColourMask::ALL);
        let [one, two] = &self.plain;
        let (plain, targets): (_, &[ColourTarget]) = if work.states(BESIDE, blended) {
            (two, &[whole(COLOUR), added])
        } else {
            (one, &[whole(COLOUR)])
        };
        let count = u32::try_from(targets.len()).map_err(|_| Error::TooMany)?;
        let stage = self.module(affecting(effect, count))?;
        let drawn = |stage, multisample: Multisample| {
            let tests = (Some(nearer(DEPTH)), multisample);
            work.pipeline(Shades::Own(stage), targets, tests)
        };
        let plain = drawn(plain, every(samples))?;
        let affected = drawn(
            &stage,
            Multisample {
                alpha_to_coverage: effect == Effect::Fades,
                ..every(samples)
            },
        )?;
        let first = AFFECTED + LAYER * u32::try_from(at).map_err(|_| Error::TooMany)?;
        let layers = [
            (&plain, 0..AFTER),
            (&affected, first..first + LAYER),
            (&plain, AFTER..AFFECTED),
        ];
        let formats: Vec<Format> = targets.iter().map(|target| target.format).collect();
        let shown = self.tested((&formats, DEPTH, samples), &layers)?;
        work.pictures(shown.iter(), (samples, reading), |format| {
            if format == COLOUR {
                Subject::Stage(name, samples)
            } else {
                Subject::Beside(format, name, samples)
            }
        })
    }

    /// The picture a layer of depths of `format` offset nearer, over its upper
    /// half, and farther leaves over depths between which either offset lies.
    fn offset(&self, format: Format) -> Result<Vec<Picture>, Error> {
        // An offset is counted in the least step of a fixed point depth, and in
        // that of a float as large as the largest depth offset.
        let steps = match format.copy_bytes(Aspects::DEPTH) {
            Some(2) => 1u32 << 16,
            _ => 1 << 24,
        };
        let drawn = |by: Option<f32>| {
            let depth_bias = by.map(|by| DepthBias {
                constant: f64::from(by) * f64::from(steps),
                clamp: 0.0,
                slope: 0.0,
            });
            self.work.varied(&Fixed {
                shades: Shades::Own(&self.plain[0]),
                topology: Topology::TriangleStrip,
                restart: false,
                depth_stencil: Some(nearer(format)),
                targets: &[whole(COLOUR)],
                multisample: ONE_SAMPLE,
                rasterization: Rasterization {
                    depth_bias,
                    ..CULLED
                },
            })
        };
        let (level, up, down) = (
            drawn(None)?,
            drawn(Some(-OFFSET_BY))?,
            drawn(Some(OFFSET_BY))?,
        );
        let half = OFFSET + LAYER / 2;
        let layers = [
            (&level, BETWEEN..OFFSET),
            (&up, OFFSET..half),
            (&down, half..RECTANGLES),
        ];
        let shown = self.tested((&[COLOUR], format, 1), &layers)?;
        self.work
            .pictures(shown.iter(), (1, None), |_| Subject::Offset(format))
    }

    /// What the fragments of the points measure, or of the two rectangles.
    fn measured(&self, points: bool) -> Result<Vec<Picture>, Error> {
        let work = self.work;
        let (vertex, fragment) = (self.module(measured())?, self.module(measuring(points))?);
        let drawn: RenderPipeline = work.varied(&Fixed {
            shades: Shades::Both(&vertex, &fragment),
            topology: if points {
                Topology::Points
            } else {
                Topology::TriangleStrip
            },
            restart: false,
            depth_stencil: None,
            targets: &[whole(MEASURED)],
            multisample: ONE_SAMPLE,
            rasterization: Rasterization {
                cull: CullMode::None,
                ..CULLED
            },
        })?;
        let shown = work.target(MEASURED, 1)?;
        let pass = Pass {
            colour: &[attached(
                &shown.1,
                Load::Clear(ClearValue::Uint(UNMEASURED)),
            )],
            depth_stencil: None,
            area: everywhere(),
        };
        let (name, corners, layer) = if points {
            (POINTS, 1, DOTTED..BETWEEN)
        } else {
            (VARYINGS, SQUARE, RECTANGLES..INSTANCES)
        };
        let mut commands = work.context.command_buffer();
        work.lay(
            &mut commands,
            &pass,
            (&self.instances, corners, [0.0; 4]),
            &[(&drawn, layer)],
        )?;
        work.run(&commands)?;
        work.pictures(core::iter::once(&shown), (1, None), |_| {
            Subject::Stage(name, 1)
        })
    }
}

/// What each stage leaves, as the device states it draws them.
pub(super) fn pictures(work: &Work<'_>) -> Result<Vec<Picture>, Error> {
    let stages = Stages {
        work,
        instances: work.hold((0..INSTANCES).map(staged))?,
        plain: [
            painting(work.context, (Component::Float, 1))?,
            painting(work.context, (Component::Float, 2))?,
        ],
    };
    let reading = work.reading(Component::Float)?;
    let mut left = Vec::new();
    for samples in work.counts() {
        let depth = if samples > 1 {
            FormatFeatures::DEPTH_STENCIL.with(FormatFeatures::MULTISAMPLED)
        } else {
            FormatFeatures::DEPTH_STENCIL
        };
        if !work.states(COLOUR, asked(samples)) || !work.states(DEPTH, depth) {
            continue;
        }
        for (at, &(_, _, several)) in EFFECTS.iter().enumerate() {
            if samples == SAMPLES || !several {
                left.extend(stages.affected(at, (samples, reading.as_ref()))?);
            }
        }
    }
    for format in Format::ALL {
        let deep = format.aspects().contains(Aspects::DEPTH);
        if deep && work.states(format, FormatFeatures::DEPTH_STENCIL) {
            left.extend(stages.offset(format)?);
        }
    }
    if work.states(MEASURED, asked(1)) {
        if f64::from(work.largest_point()) >= f64::from(LARGEST_POINT) {
            left.extend(stages.measured(true)?);
        }
        left.extend(stages.measured(false)?);
    }
    Ok(left)
}

#[cfg(test)]
#[path = "stages_tests.rs"]
mod tests;
