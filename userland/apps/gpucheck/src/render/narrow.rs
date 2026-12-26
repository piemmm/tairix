//! The narrow render work: 16-bit values given to a draw's programs, passed
//! between them and left by them. Vertices read a vector of halves and one of
//! integers of each sign, from attributes of 16 bits and of 32, pass each on as
//! it is, and fragments leave it in a target as wide as the attribute it came
//! from; and fragments whose colour is halves are covered by its alpha and
//! added to what a layer before them left.
//!
//! What each vertex is given fits 16 bits whichever width it comes from, and
//! none is a float a device need not keep. So any conforming device leaves the
//! same.

use alloc::vec;
use alloc::vec::Vec;

use tairix_gpu::{
    BufferUsage, ClearValue, ColourAttachment, ColourMask, Error, Format, FormatFeatures, Load,
    Multisample, Pass, ShaderModule, Topology, VertexAttribute, VertexBuffer, VertexStep,
};
use tairix_spirv::enumerant::{BuiltIn, Capability, ExecutionMode, ExecutionModel, StorageClass};
use tairix_spirv::{Admitted, BuildError, Builder, Component, Id, Op, Version};
use tairix_util::mathf::from_half;

use super::picture::{Picture, Subject};
use super::small::{
    asked, attach, binary, covering, every, everywhere, place, whole, Of, Work, LAYER, PLAINLY,
    SAMPLES, SIDE, VIEWED,
};
use super::{
    attached, attribute, built_in, flat, in_clip_space, located, module, target, Fixed, Inputs,
    Instance, Shades, ADDING, COLOUR, SQUARE, VERTEX_BUFFERS,
};

/// What the picture of halves covering samples is called.
pub(super) const COVERING: &str = "the picture of halves covering samples";
pub(super) const PICTURES: [&str; 1] = [COVERING];

/// The first version whose modules hold 16-bit values between stages without an
/// extension.
const VERSION: Version = Version { major: 1, minor: 3 };

/// A module whose stages may be given 16-bit values, and compute with those of
/// `computing`.
pub(super) fn narrow(computing: &[Capability]) -> Result<Builder, BuildError> {
    let mut b = Builder::new(VERSION, 0)?;
    b.capability(Capability::SHADER)?;
    b.capability(Capability::STORAGE_INPUT_OUTPUT16)?;
    for &capability in computing {
        b.capability(capability)?;
    }
    Ok(b)
}

/// The targets fragments leave each vector in, and the attributes it is read
/// from: of 16 bits, then of 32.
pub(super) const CARRIED: [[Format; 3]; 2] = [
    [Format::Rgba16Float, Format::Rgba16Uint, Format::Rgba16Sint],
    [Format::Rgba32Float, Format::Rgba32Uint, Format::Rgba32Sint],
];

/// The location of the first of them.
const READ: u32 = 4;

/// The vertices given them: a pixel to each of a row.
pub(super) const GIVEN: u32 = SIDE as u32;

/// The seed they are keyed from.
const SEED: u64 = 0x0016_b175;

/// Vector `at` of `component`: of halves, each neither the largest exponent nor
/// the least.
pub(super) fn carried(component: Component, at: u32) -> [u16; 4] {
    let first = GIVEN
        * match component {
            Component::Float => 0,
            Component::Uint => 1,
            Component::Sint => 2,
        };
    let key = tairix_mix::numbered(SEED, u64::from(first + at));
    [0u32, 16, 32, 48].map(|shift| {
        let [low, high, ..] = (key >> shift).to_le_bytes();
        let code = u16::from_le_bytes([low, high]);
        if component == Component::Float {
            code & !0x4000 | 0x0400
        } else {
            code
        }
    })
}

/// The bytes of a texel, or an element, of `format`, one of [`CARRIED`], holding
/// `vector`.
pub(super) fn element(format: Format, vector: [u16; 4]) -> Vec<u8> {
    let narrow = CARRIED[0].contains(&format);
    let mut bytes = Vec::new();
    for code in vector {
        if narrow {
            bytes.extend(code.to_le_bytes());
            continue;
        }
        let word = match format.component() {
            Component::Float => from_half(code).to_bits(),
            Component::Uint => u32::from(code),
            Component::Sint => i32::from(code.cast_signed()).cast_unsigned(),
        };
        bytes.extend(word.to_le_bytes());
    }
    bytes
}

/// The bytes the elements of `format` lie in, each a channel past the last, so
/// some of 16 bits lie across two words; and how far apart.
fn elements(format: Format) -> (Vec<u8>, u32) {
    let past = format.attribute_alignment();
    let mut bytes = vec![0; past as usize];
    let mut stride = 0;
    for at in 0..GIVEN {
        let element = element(format, carried(format.component(), at));
        bytes.extend(&element);
        bytes.extend(vec![0; past as usize]);
        stride = u32::try_from(element.len()).unwrap_or(u32::MAX) + past;
    }
    (bytes, stride)
}

/// The vectors of `b`, four numbers each of 16 bits: halves, and integers of
/// each sign.
fn vectors(b: &mut Builder) -> Result<[Id; 3], BuildError> {
    let scalars = [b.float(16)?, b.int(16, false)?, b.int(16, true)?];
    let mut vectors = scalars;
    for (vector, scalar) in vectors.iter_mut().zip(scalars) {
        *vector = b.vector(scalar, 4)?;
    }
    Ok(vectors)
}

/// The vertex stage passing on each vector it reads, and the fragment stage
/// leaving each it is passed.
fn carrying() -> Result<[Admitted; 2], BuildError> {
    let (input, output) = (StorageClass::INPUT, StorageClass::OUTPUT);
    let mut b = narrow(&[])?;
    let typed = vectors(&mut b)?;
    let float = b.float(32)?;
    let v4 = b.vector(float, 4)?;
    let inputs = Inputs::new(&mut b)?;
    let position = built_in(&mut b, (output, v4), BuiltIn::POSITION)?;
    let mut interface = Vec::from(inputs.0);
    interface.push(position);
    let mut moved = Vec::new();
    for (location, ty) in (0..).zip(typed) {
        let read = located(&mut b, (input, ty), READ + location)?;
        let passed = flat(&mut b, (output, ty), location)?;
        interface.extend([read, passed]);
        moved.push((ty, read, passed));
    }
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let given = inputs.read(f)?;
        let place = in_clip_space(f, (VIEWED, given.pixel), (given.depth, None))?;
        f.emit(Op::STORE, &[position, place])?;
        for &(ty, read, passed) in &moved {
            let value = f.op(Op::LOAD, ty, &[read])?;
            f.emit(Op::STORE, &[passed, value])?;
        }
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(ExecutionModel::VERTEX, main, "main", &interface)?;
    let vertex = b.finish()?;
    let mut b = narrow(&[])?;
    let typed = vectors(&mut b)?;
    let (mut interface, mut moved) = (Vec::new(), Vec::new());
    for (location, ty) in (0..).zip(typed) {
        let passed = flat(&mut b, (input, ty), location)?;
        let written = located(&mut b, (output, ty), location)?;
        interface.extend([passed, written]);
        moved.push((ty, passed, written));
    }
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        for &(ty, passed, written) in &moved {
            let value = f.op(Op::LOAD, ty, &[passed])?;
            f.emit(Op::STORE, &[written, value])?;
        }
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(ExecutionModel::FRAGMENT, main, "main", &interface)?;
    b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
    Ok([vertex, b.finish()?])
}

/// What a target of `component` is cleared to.
const fn undrawn(component: Component) -> ClearValue {
    match component {
        Component::Float => ClearValue::Float([0.0; 4]),
        Component::Uint => ClearValue::Uint([0; 4]),
        Component::Sint => ClearValue::Sint([0; 4]),
    }
}

/// The pictures of the vectors `programs` carry from attributes of `formats`
/// into targets of them.
fn carry(
    work: &Work<'_>,
    formats: [Format; 3],
    [vertex, fragment]: &[ShaderModule; 2],
) -> Result<Vec<Picture>, Error> {
    let targets = formats.map(whole);
    let attributes: Vec<[VertexAttribute; 1]> = (READ..)
        .zip(formats)
        .map(|(location, format)| [attribute(location, format, format.attribute_alignment())])
        .collect();
    let mut held = Vec::new();
    let mut vertex_buffers = Vec::from(VERTEX_BUFFERS);
    for (format, attributes) in formats.into_iter().zip(&attributes) {
        let (bytes, stride) = elements(format);
        held.push(work.holding(&bytes, BufferUsage::VERTEX)?);
        vertex_buffers.push(VertexBuffer {
            stride,
            step: VertexStep::Instance,
            attributes,
        });
    }
    let drawn = work.varied(&Fixed {
        shades: Shades::Both(vertex, fragment),
        vertex_buffers: &vertex_buffers,
        ..Fixed::plain(Topology::TriangleStrip, &targets)
    })?;
    let instances = work.hold((0..SIDE).map(|at| Instance {
        rect: [f32::from(at), 0.0, 1.0, 1.0],
        colour: [0.0; 4],
        depth: 0.5,
    }))?;
    let mut bound = Vec::from(work.bound(&instances));
    bound.extend(held.iter().map(|(_, buffer)| (buffer, 0)));
    let shown: Vec<Of> = formats
        .into_iter()
        .map(|format| work.target(format, 1))
        .collect::<Result<_, _>>()?;
    let colour: Vec<ColourAttachment<'_>> = shown
        .iter()
        .map(|(format, target)| attached(target, Load::Clear(undrawn(format.component()))))
        .collect();
    let mut commands = work.context.command_buffer();
    commands.render_pass(
        &Pass {
            colour: &colour,
            depth_stencil: None,
            area: everywhere(),
        },
        |drawer| drawer.draw(&PLAINLY.draw(&drawn, &bound), 0..SQUARE, 0..GIVEN),
    )?;
    work.run(&commands)?;
    work.pictures(shown.iter(), (1, None), Subject::Narrow)
}

/// The fragment stage leaving its instance's colour as halves.
fn halving() -> Result<Admitted, BuildError> {
    let mut b = narrow(&[])?;
    let (float, half) = (b.float(32)?, b.float(16)?);
    let (v4, halves) = (b.vector(float, 4)?, b.vector(half, 4)?);
    let colour = flat(&mut b, (StorageClass::INPUT, v4), 0)?;
    let written = located(&mut b, (StorageClass::OUTPUT, halves), 0)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let shade = f.op(Op::LOAD, v4, &[colour])?;
        let shade = f.op(Op::F_CONVERT, halves, &[shade])?;
        f.emit(Op::STORE, &[written, shade])?;
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(ExecutionModel::FRAGMENT, main, "main", &[colour, written])?;
    b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
    b.finish()
}

/// Instance `at` of the two layers covering samples: the second's alpha is nought
/// or one.
pub(super) fn covered(at: u32) -> Instance {
    let key = tairix_mix::numbered(!SEED, u64::from(at));
    let binary = |pair| binary(key, pair);
    let alpha = if at < LAYER { 1.0 } else { binary(3) };
    Instance {
        rect: covering(place(at % LAYER)),
        colour: [binary(0), binary(1), binary(2), alpha],
        depth: 0.5,
    }
}

/// The picture of two layers of halves added one to the other, the second
/// covered by its alpha; none where nothing reads its samples.
fn cover(work: &Work<'_>) -> Result<Vec<Picture>, Error> {
    let Some(reading) = work.reading(Component::Float)? else {
        return Ok(Vec::new());
    };
    let stage = module(work.context, halving())?;
    let drawn = |alpha_to_coverage| {
        let multisample = Multisample {
            alpha_to_coverage,
            ..every(SAMPLES)
        };
        let added = [target(COLOUR, Some(ADDING), ColourMask::ALL)];
        work.pipeline(Shades::Own(&stage), &added, (None, multisample))
    };
    let (below, above) = (drawn(false)?, drawn(true)?);
    let instances = work.hold((0..2 * LAYER).map(covered))?;
    let shown = work.target(COLOUR, SAMPLES)?;
    let once = core::iter::once(&shown);
    let mut commands = work.context.command_buffer();
    work.lay_squares(
        &mut commands,
        &Pass {
            colour: &attach(once.clone(), Load::Clear(undrawn(Component::Float))),
            depth_stencil: None,
            area: everywhere(),
        },
        &instances,
        &[(&below, 0..LAYER), (&above, LAYER..2 * LAYER)],
    )?;
    work.run(&commands)?;
    work.pictures(once, (SAMPLES, Some(&reading)), |_| {
        Subject::Named(COVERING)
    })
}

/// What 16-bit values leave, as the device states it carries them.
pub(super) fn pictures(work: &Work<'_>, left: &mut Vec<Picture>) -> Result<(), Error> {
    if !work.runs(Capability::STORAGE_INPUT_OUTPUT16) {
        return Ok(());
    }
    let [vertex, fragment] = carrying().map_err(|_| Error::Malformed)?;
    let programs = [
        module(work.context, Ok(vertex))?,
        module(work.context, Ok(fragment))?,
    ];
    let uses = FormatFeatures::VERTEX_INPUT.with(asked(1));
    for formats in CARRIED {
        let stated = formats.iter().all(|&format| work.states(format, uses));
        if stated && work.most(formats.len()) == formats.len() {
            left.extend(carry(work, formats, &programs)?);
        }
    }
    if work.states(COLOUR, asked(SAMPLES).with(FormatFeatures::BLENDED)) {
        left.extend(cover(work)?);
    }
    Ok(())
}

#[cfg(test)]
#[path = "narrow_tests.rs"]
mod tests;
