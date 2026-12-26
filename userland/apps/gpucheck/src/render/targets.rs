//! The targets' render work: every colour format the device states as a
//! target drawn into, up to four at once, and every depth it states tested,
//! with one sample a pixel and with four. A target is cleared whole, and then
//! over a part, where half its places are drawn; kept, and written two
//! channels at a time; and, where the device states it blends the format, kept
//! again and blended into two small primitives to a place at once, by equations
//! of every kind, their colours and constant past both ends of what a
//! normalised target holds and what they leave past them too before one more
//! brings half of it back. One of four samples has its first places drawn into
//! some of them and then others, and is averaged where the device states that,
//! its samples then alike. A depth hides, shows and is cleared over a part in
//! the same way, and is laid there by draws of no colour, seen by what of a
//! colour it lets through.
//!
//! Every value a target is given is one its format holds exactly or is held to
//! one, a nought's sign aside, and no two depths compared are equal. What is
//! blended into a target of unsigned floats is never below nought, which a
//! device may hold it to first or after. So any conforming device leaves the
//! same.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_gpu::{
    Aspects, Blend, BlendFactor, BlendOp, ClearValue, ColourMask, ColourTarget, CompareOp,
    DepthStencilAttachment, DepthStencilState, Error, Format, FormatFeatures, ImageUsage, Load,
    Multisample, Pass, RenderPipeline, ShaderModule, StencilOp,
};
use tairix_spirv::Component;

use super::picture::{Picture, Subject};
use super::small::{
    apart, asked, attach, covering, every, everywhere, part, picked, place, whole, Layer, Of,
    Reading, Through, Work, FIRSTS, LAYER, PLACES, PLAINLY, SIDE,
};
use super::{
    attached, cleared, face, nearer, painting, square, target, Held, Instance, Shades, ADDING,
    COLOUR, FARTHEST, SQUARE,
};

/// The most targets drawn into at once.
const TARGETS: usize = 4;

/// Every other place of each row.
const HALF: u32 = LAYER / 2;

/// Where each of a target's layers starts among its instances, past those its
/// first draws are, half its places each: every place, half of them written two
/// channels alone and half the other two; two to a place for each blend, a
/// couple of rows apiece; half the places added to once more, so what a blend
/// left is seen in the rest; and its upper half averaged.
const MASKED: u32 = FIRSTS * HALF;
const PILED: u32 = MASKED + LAYER;
const ADDED: u32 = PILED + 2 * LAYER;
const AVERAGED: u32 = ADDED + HALF;
const DRAWN: u32 = AVERAGED + HALF;

/// The instances each blend draws: two to each place of two rows.
const PILE: u32 = 2 * 2 * PLACES as u32;

const _: () = assert!((ADDED - PILED) as usize == PILE as usize * BLENDS.len());

/// A term's factor, an operation and the other's: a blend's equation.
type Equation = (BlendFactor, BlendOp, BlendFactor);

const fn blend(colour: Equation, alpha: Equation) -> Blend {
    Blend {
        source_color: colour.0,
        destination_color: colour.2,
        color: colour.1,
        source_alpha: alpha.0,
        destination_alpha: alpha.2,
        alpha: alpha.1,
    }
}

const fn alike(equation: Equation) -> Blend {
    blend(equation, equation)
}

/// Each blend and the channels it writes, the last layer's first.
pub(super) const BLENDS: [(Blend, ColourMask); 10] = {
    use BlendFactor as F;
    use BlendOp::{Add, Max, Min, ReverseSubtract, Subtract};
    let all = ColourMask::ALL;
    [
        (ADDING, all),
        // A lesser and a greater each beside a difference, with which a device
        // may make them in the shader.
        (
            blend((F::One, ReverseSubtract, F::One), (F::One, Min, F::One)),
            all,
        ),
        (
            blend((F::One, Subtract, F::One), (F::One, Max, F::One)),
            ColourMask::RED.with(ColourMask::ALPHA),
        ),
        (
            blend((F::One, Min, F::One), (F::One, ReverseSubtract, F::One)),
            ColourMask::GREEN.with(ColourMask::ALPHA),
        ),
        (Blend::OVER, all),
        (
            blend(
                (F::SourceAlpha, Add, F::OneMinusSourceAlpha),
                (F::One, Add, F::OneMinusSourceAlpha),
            ),
            all,
        ),
        (
            alike((F::ConstantColor, Add, F::OneMinusConstantColor)),
            all,
        ),
        (
            blend(
                (F::ConstantColor, Add, F::One),
                (F::One, Subtract, F::OneMinusConstantAlpha),
            ),
            all,
        ),
        (
            blend(
                (F::DestinationAlpha, Add, F::OneMinusDestinationColor),
                (F::OneMinusDestinationAlpha, Add, F::One),
            ),
            all,
        ),
        (
            blend(
                (F::SourceAlphaSaturate, Add, F::One),
                (F::One, Add, F::Zero),
            ),
            all,
        ),
    ]
};

/// The kinds of channel a target holds, by what of each every device leaves
/// alike.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Kind {
    Float,
    /// Floats from nought: whether one below is held to nought before it is
    /// blended, or only what the blend leaves is, is the device's own.
    UnsignedFloat,
    Uint,
    Sint,
}

impl Kind {
    const ALL: [Self; 4] = [Self::Float, Self::UnsignedFloat, Self::Uint, Self::Sint];

    pub(super) const fn of(format: Format) -> Self {
        match format.component() {
            Component::Float if matches!(format, Format::Rg11B10Float) => Self::UnsignedFloat,
            Component::Float => Self::Float,
            Component::Uint => Self::Uint,
            Component::Sint => Self::Sint,
        }
    }

    const fn component(self) -> Component {
        match self {
            Self::Float | Self::UnsignedFloat => Component::Float,
            Self::Uint => Component::Uint,
            Self::Sint => Component::Sint,
        }
    }

    /// The constant its blends read.
    pub(super) const fn constant(self) -> [f32; 4] {
        let red = if matches!(self, Self::UnsignedFloat) {
            3.0
        } else {
            -1.0
        };
        [red, 2.0, 1.0, 2.0]
    }
}

/// What a target of `component` is cleared to: whole, and then over
/// [`part`].
pub(super) const fn grounds(component: Component) -> [ClearValue; 2] {
    match component {
        Component::Float => [
            ClearValue::Float([1.0, 0.0, -1.0, 2.0]),
            ClearValue::Float([0.0, 2.0, 1.0, -1.0]),
        ],
        Component::Uint => [
            ClearValue::Uint([255, 1, 0, 3]),
            ClearValue::Uint([1, 128, 255, 0]),
        ],
        Component::Sint => [
            ClearValue::Sint([-128, 1, 0, 127]),
            ClearValue::Sint([1, -128, 127, 0]),
        ],
    }
}

/// What a channel of a target of `kind` is given, blended or not: values every
/// format of it holds, or holds to one it does.
const fn values(kind: Kind, (alpha, blended): (bool, bool)) -> [f32; 4] {
    match kind {
        Kind::UnsignedFloat if blended => [0.0, 1.0, 2.0, 3.0],
        Kind::Float | Kind::UnsignedFloat => [0.0, 1.0, 2.0, -1.0],
        // An alpha may be of two bits.
        Kind::Uint if alpha => [0.0, 1.0, 2.0, 3.0],
        Kind::Uint => [0.0, 1.0, 128.0, 255.0],
        Kind::Sint => [0.0, 1.0, 127.0, -128.0],
    }
}

/// A colour of `kind` by `key`, `blended` or not.
fn shade((kind, blended): (Kind, bool), key: u64) -> [f32; 4] {
    let channel = |pair| picked(values(kind, (pair == 3, blended)), key, pair);
    [channel(0), channel(1), channel(2), channel(3)]
}

/// The seed every instance's colour and depth are keyed from.
const SEED: u64 = 0x7a26_e75d;

/// Instance `at` of a target of `kind`'s.
pub(super) fn drawn(kind: Kind, at: u32) -> Instance {
    let covered = match at {
        // Every other place of a row, and of the next the others.
        0..MASKED | ADDED..AVERAGED => {
            let at = at % HALF;
            2 * at + (at / (u32::from(PLACES) / 2)) % 2
        }
        PILED..ADDED => (at - PILED) / 2,
        MASKED..PILED => at - MASKED,
        _ => at - AVERAGED,
    };
    Instance {
        rect: covering(place(covered)),
        colour: shade(
            (kind, (PILED..AVERAGED).contains(&at)),
            tairix_mix::numbered(SEED, u64::from(at)),
        ),
        depth: 0.5,
    }
}

/// Where each of a depth's layers starts among its instances, past those its
/// first draws are, each of every place: every place laid alone, every place
/// again, and every place shown only behind what it finds.
const LAID: u32 = FIRSTS * LAYER;
const NEARER: u32 = LAID + LAYER;
const BEHIND: u32 = NEARER + LAYER;
const TESTED: u32 = BEHIND + LAYER;

/// Instance `at` of a depth's, one of four depths a quarter apart, each
/// layer's apart from every other's and from what a depth is cleared to.
pub(super) fn tested(at: u32) -> Instance {
    let nearest = [1.0, 2.0, 3.0, 4.0, 5.0, 7.0][(at / LAYER) as usize] / 32.0;
    let key = tairix_mix::numbered(!SEED, u64::from(at));
    Instance {
        rect: covering(place(at % LAYER)),
        colour: shade((Kind::Float, false), key),
        depth: nearest + picked([0.0, 0.25, 0.5, 0.75], key, 4),
    }
}

/// The layers of `each` instances before `end`.
fn layers(end: u32, each: u32) -> impl Iterator<Item = Range<u32>> {
    (0..end)
        .step_by(each as usize)
        .map(move |first| first..first + each)
}

/// What draws into the targets of one kind.
struct Painter<'w> {
    work: &'w Work<'w>,
    kind: Kind,
    instances: Held,
    /// The fragment stage writing each count of targets, from one.
    stages: Vec<ShaderModule>,
    reading: Option<Reading>,
}

impl<'w> Painter<'w> {
    fn new(work: &'w Work<'w>, kind: Kind) -> Result<Self, Error> {
        let component = kind.component();
        let stage = |targets| painting(work.context, (component, targets));
        Ok(Self {
            work,
            kind,
            instances: work.hold((0..DRAWN).map(|at| drawn(kind, at)))?,
            stages: (1..=work.most(TARGETS))
                .map(stage)
                .collect::<Result<_, _>>()?,
            reading: work.reading(component)?,
        })
    }

    /// A pipeline drawing places into `targets`, each blended by `blend` and
    /// written the channels `mask` names, into the samples `multisample` does.
    fn pipeline<'t>(
        &self,
        targets: impl Iterator<Item = &'t Of>,
        (blend, mask): (Option<Blend>, ColourMask),
        multisample: Multisample,
    ) -> Result<RenderPipeline, Error> {
        let targets: Vec<ColourTarget> = targets
            .map(|&(format, _)| target(format, blend, mask))
            .collect();
        let stage = targets
            .len()
            .checked_sub(1)
            .and_then(|at| self.stages.get(at))
            .ok_or(Error::TooMany)?;
        self.work
            .pipeline(Shades::Own(stage), &targets, (None, multisample))
    }

    /// Every picture targets of `formats` leave, each holding `samples` samples
    /// a pixel, drawn into at once.
    fn paint(&self, formats: &[Format], samples: u32) -> Result<Vec<Picture>, Error> {
        let work = self.work;
        let targets: Vec<Of> = formats
            .iter()
            .map(|&format| work.target(format, samples))
            .collect::<Result<_, _>>()?;
        let stating = |features| {
            targets
                .iter()
                .filter(move |(format, _)| work.states(*format, features))
        };
        let read = (samples, self.reading.as_ref());
        self.draw(&targets, samples)?;
        let mut left = work.pictures(targets.iter(), read, |format| {
            Subject::Drawn(format, samples)
        })?;
        let blended = || stating(FormatFeatures::BLENDED);
        if blended().next().is_some() {
            self.blend(blended(), samples)?;
            left.extend(
                work.pictures(blended(), read, |format| Subject::Blended(format, samples))?,
            );
        }
        let resolved = || stating(FormatFeatures::RESOLVED);
        if samples > 1 && resolved().next().is_some() {
            left.extend(self.average(resolved(), samples)?);
        }
        Ok(left)
    }

    /// The first three passes: `targets` cleared, half the places of a part
    /// drawn over a clear of its own, and every place written by halves of its
    /// channels.
    fn draw(&self, targets: &[Of], samples: u32) -> Result<(), Error> {
        let written = |mask, multisample| self.pipeline(targets.iter(), (None, mask), multisample);
        let first: Vec<RenderPipeline> = apart(samples)
            .into_iter()
            .map(|samples| written(ColourMask::ALL, samples))
            .collect::<Result<_, _>>()?;
        let ends = written(ColourMask::RED.with(ColourMask::BLUE), every(samples))?;
        let middles = written(ColourMask::GREEN.with(ColourMask::ALPHA), every(samples))?;
        let first: Vec<Layer<'_>> = first.iter().zip(layers(MASKED, HALF)).collect();
        let halves = [
            (&ends, MASKED..MASKED + HALF),
            (&middles, MASKED + HALF..PILED),
        ];
        let [ground, over] = grounds(self.kind.component()).map(Load::Clear);
        let mut commands = self.work.context.command_buffer();
        for (load, area, layers) in [
            (ground, everywhere(), &[][..]),
            (over, part(samples), &first),
            (Load::Keep, everywhere(), &halves),
        ] {
            let pass = Pass {
                colour: &attach(targets.iter(), load),
                depth_stencil: None,
                area,
            };
            self.work
                .lay_squares(&mut commands, &pass, &self.instances, layers)?;
        }
        self.work.run(&commands)
    }

    /// A pass over `targets` as they stand, a couple of rows of each blended
    /// into by each of [`BLENDS`], and half their places added to after.
    fn blend<'t>(
        &self,
        targets: impl Iterator<Item = &'t Of> + Clone,
        samples: u32,
    ) -> Result<(), Error> {
        let blends: Vec<RenderPipeline> = BLENDS
            .iter()
            .map(|&(blend, mask)| {
                self.pipeline(targets.clone(), (Some(blend), mask), every(samples))
            })
            .collect::<Result<_, _>>()?;
        let piles = (PILED..ADDED)
            .step_by(PILE as usize)
            .map(|first| first..first + PILE);
        let last = blends.first().map(|added| (added, ADDED..AVERAGED));
        let layers: Vec<Layer<'_>> = blends.iter().zip(piles).chain(last).collect();
        let pass = Pass {
            colour: &attach(targets, Load::Keep),
            depth_stencil: None,
            area: everywhere(),
        };
        let mut commands = self.work.context.command_buffer();
        let through = Through {
            constant: self.kind.constant(),
            ..PLAINLY
        };
        let layers = layers.into_iter().map(|layer| (layer, through));
        self.work
            .lay(&mut commands, &pass, (&self.instances, SQUARE), layers)?;
        self.work.run(&commands)
    }

    /// A pass over `targets`, of `samples` samples a pixel, clearing them and
    /// drawing their upper half into every sample alike: what each averages to.
    fn average<'t>(
        &self,
        targets: impl Iterator<Item = &'t Of> + Clone,
        samples: u32,
    ) -> Result<Vec<Picture>, Error> {
        let work = self.work;
        let averaged: Vec<Of> = targets
            .clone()
            .map(|&(format, _)| work.target(format, 1))
            .collect::<Result<_, _>>()?;
        let alike = self.pipeline(targets.clone(), (None, ColourMask::ALL), every(samples))?;
        let [_, ground] = grounds(self.kind.component()).map(Load::Clear);
        let mut colour = attach(targets, ground);
        for (four, (_, one)) in colour.iter_mut().zip(&averaged) {
            four.resolve = Some(&one.view);
        }
        let pass = Pass {
            colour: &colour,
            depth_stencil: None,
            area: everywhere(),
        };
        let mut commands = work.context.command_buffer();
        let layer = [(&alike, AVERAGED..DRAWN)];
        work.lay_squares(&mut commands, &pass, &self.instances, &layer)?;
        work.run(&commands)?;
        work.pictures(averaged.iter(), (1, None), Subject::Averaged)
    }
}

/// What tests a depth of each format, its colours those of a target of
/// [`COLOUR`].
struct Tester<'w> {
    work: &'w Work<'w>,
    instances: Held,
    stage: ShaderModule,
    reading: Option<Reading>,
}

impl<'w> Tester<'w> {
    fn new(work: &'w Work<'w>) -> Result<Self, Error> {
        Ok(Self {
            work,
            instances: work.hold((0..TESTED).map(tested))?,
            stage: painting(work.context, (Component::Float, 1))?,
            reading: work.reading(Component::Float)?,
        })
    }

    /// The picture a target of `samples` samples a pixel leaves, its draws
    /// tested by depths of `format`: every place drawn where it is nearer;
    /// again over a part whose depths are cleared and then laid by draws of no
    /// colour, into some of its samples where it has several, counting a stencil
    /// up where the format has one; and every place shown where it is behind
    /// what it finds and that stencil was counted.
    fn test(&self, format: Format, samples: u32) -> Result<Vec<Picture>, Error> {
        let work = self.work;
        let shown = work.target(COLOUR, samples)?;
        let usage = ImageUsage::DEPTH_STENCIL_ATTACHMENT;
        let depth = square(work.context, (format, SIDE, samples), usage)?;
        let stencilled = format.aspects().contains(Aspects::STENCIL);
        let stencil = |compare, pass| {
            let face = face(compare, (StencilOp::Keep, pass, StencilOp::Keep));
            stencilled.then_some([face; 2])
        };
        let nearer = nearer(format);
        let counted = DepthStencilState {
            stencil: stencil(CompareOp::Always, StencilOp::IncrementAndClamp),
            ..nearer
        };
        let behind = DepthStencilState {
            depth_compare: CompareOp::Greater,
            depth_write: false,
            stencil: stencil(CompareOp::Equal, StencilOp::Keep),
            ..nearer
        };
        let drawn = |tests, multisample| {
            let shades = Shades::Own(&self.stage);
            work.pipeline(shades, &[whole(COLOUR)], (Some(tests), multisample))
        };
        let apart = apart(samples);
        let first: Vec<RenderPipeline> = apart
            .iter()
            .map(|&samples| drawn(nearer, samples))
            .collect::<Result<_, _>>()?;
        let some = *apart.first().ok_or(Error::TooMany)?;
        let masked = [target(COLOUR, None, ColourMask::NONE)];
        let laid = work.pipeline(Shades::Nothing, &masked, (Some(nearer), some))?;
        let second = drawn(counted, every(samples))?;
        let last = drawn(behind, every(samples))?;
        let first: Vec<Layer<'_>> = first.iter().zip(layers(LAID, LAYER)).collect();
        let [ground, _] = grounds(Component::Float).map(Load::Clear);
        let kept = (Load::Keep, Load::Keep);
        let mut commands = work.context.command_buffer();
        for (load, (depth_load, stencil_load), area, layers) in [
            (
                ground,
                (FARTHEST, if stencilled { FARTHEST } else { Load::Keep }),
                everywhere(),
                &first[..],
            ),
            (
                Load::Keep,
                (cleared(0.5, 0), Load::Keep),
                part(samples),
                &[(&laid, LAID..NEARER), (&second, NEARER..BEHIND)],
            ),
            (Load::Keep, kept, everywhere(), &[(&last, BEHIND..TESTED)]),
        ] {
            let pass = Pass {
                colour: &[attached(&shown.1, load)],
                depth_stencil: Some(DepthStencilAttachment {
                    view: &depth.view,
                    depth_load,
                    stencil_load,
                }),
                area,
            };
            work.lay_squares(&mut commands, &pass, &self.instances, layers)?;
        }
        work.run(&commands)?;
        let read = (samples, self.reading.as_ref());
        work.pictures(core::iter::once(&shown), read, |_| {
            Subject::Tested(format, samples)
        })
    }
}

/// What a target and a depth of each format leave, as the device states it
/// uses it.
pub(super) fn pictures(work: &Work<'_>, left: &mut Vec<Picture>) -> Result<(), Error> {
    let stating = |features| {
        Format::ALL
            .into_iter()
            .filter(move |&format| work.states(format, features))
    };
    for kind in Kind::ALL {
        let painter = Painter::new(work, kind)?;
        for samples in work.counts() {
            let formats: Vec<Format> = stating(asked(samples))
                .filter(|&format| Kind::of(format) == kind)
                .collect();
            for formats in formats.chunks(work.most(TARGETS)) {
                left.extend(painter.paint(formats, samples)?);
            }
        }
    }
    let tester = Tester::new(work)?;
    for samples in work.counts() {
        if !work.states(COLOUR, asked(samples)) {
            continue;
        }
        let depth = if samples > 1 {
            FormatFeatures::DEPTH_STENCIL.with(FormatFeatures::MULTISAMPLED)
        } else {
            FormatFeatures::DEPTH_STENCIL
        };
        for format in stating(depth).filter(|format| format.aspects().contains(Aspects::DEPTH)) {
            left.extend(tester.test(format, samples)?);
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "targets_tests.rs"]
mod tests;
