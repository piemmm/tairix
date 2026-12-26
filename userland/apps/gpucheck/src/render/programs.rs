//! The programs' render work: what a draw's programs are given and what they
//! keep. A vertex reads an attribute of every format, each element off a
//! word's edge; a fragment reads as many values as every device passes between
//! stages, interpolated each way in turn, and where it lies; programs hold more
//! words at once than a few registers, and reach an array by places each
//! computed from the last; and fragments store, those left out, hidden or
//! beside what is drawn as they ought.
//!
//! A value a stage converts is read back as its code, none given is a float no
//! device need keep, and none interpolated is read near a whole number. So any
//! conforming device leaves the same.

use alloc::vec;
use alloc::vec::Vec;

use tairix_gpu::{
    Aspects, BufferUsage, ClearValue, ColourMask, DepthStencilAttachment, DescriptorType, Draw,
    Error, Features, Format, FormatFeatures, ImageUsage, LayoutBinding, Load, Pass, PushConstants,
    RenderPipeline, Resource, ShaderModule, Topology, VertexBuffer, VertexStep,
};
use tairix_spirv::enumerant::{
    BuiltIn, Capability, Decoration, ExecutionMode, ExecutionModel, StorageClass,
};
use tairix_spirv::{
    Access, Admitted, BuildError, Builder, Component, Function, GlslStd450, Id, Op, Stages, Version,
};

use super::picture::{Picture, Subject};
use super::small::{
    asked, attach, everywhere, real, whole, Layer, Work, MEASURED, PLAINLY, SIDE, UNMEASURED,
    VIEWED,
};
use super::{
    attribute, built_in, flat, in_clip_space, located, module, nearer, part, square, target, Fixed,
    Inputs, Instance, Shades, DEPTH_STENCIL, FARTHEST, SQUARE, VERTEX_BUFFERS,
};
use crate::images::words_buffer;
use crate::shader::read_words;
use crate::{bytes_of, in_binding_order};

/// What each picture is called, but those of a format's.
pub(super) const PASSED: &str = "the picture of values between stages";
pub(super) const CROWDED: &str = "the picture of crowded programs";
pub(super) const STORING: &str = "the picture of fragments that store";
pub(super) const STORED: &str = "the words fragments store";
pub(super) const PICTURES: [&str; 4] = [PASSED, CROWDED, STORING, STORED];

/// The seed every attribute's bytes are keyed from.
const SEED: u64 = 0x9e06_4a35;

/// The elements a format's picture reads: a pixel to each of a row.
pub(super) const FED: u32 = SIDE as u32;

/// How many of its codes a channel of `format` read as one is: nought where it
/// is read bit for bit.
const fn codes(format: Format) -> [f32; 4] {
    use Format as F;
    let each = match format {
        F::R8Unorm | F::Rg8Unorm | F::Rgba8Unorm => 255.0,
        F::R8Snorm | F::Rg8Snorm | F::Rgba8Snorm => 127.0,
        F::R16Unorm | F::Rg16Unorm | F::Rgba16Unorm => 65535.0,
        F::R16Snorm | F::Rg16Snorm | F::Rgba16Snorm => 32767.0,
        F::Rgb10A2Unorm => return [1023.0, 1023.0, 1023.0, 3.0],
        _ => 0.0,
    };
    [each; 4]
}

/// The bits of `word`, one of an element's of `format`: where they are floats',
/// each of them neither the largest exponent nor the least, so no infinity, no
/// NaN and nothing a device may read as nought.
const fn finite(format: Format, word: u32) -> u32 {
    use Format as F;
    let (most, least) = match format {
        F::R16Float | F::Rg16Float | F::Rgba16Float => (0x4000_4000, 0x0400_0400),
        F::R32Float | F::Rg32Float | F::Rgba32Float => (0x4000_0000, 0x0080_0000),
        F::Rg11B10Float => (1 << 10 | 1 << 21 | 1 << 31, 1 << 6 | 1 << 17 | 1 << 27),
        _ => (0, 0),
    };
    word & !most | least
}

/// How far apart a format's elements lie, and how far into its own each
/// starts: an odd number of its channels, so some lie across two words.
const fn strided(format: Format, bytes: u32) -> (u32, u32) {
    let step = format.attribute_alignment();
    (bytes + step, step)
}

/// The bytes a format's elements lie in.
pub(super) fn fed(format: Format, bytes: u32) -> Vec<u8> {
    let (stride, start) = strided(format, bytes);
    let mut held = vec![0; (stride * FED + start) as usize];
    for at in 0..FED {
        let first = (at * stride + start) as usize;
        for (word, into) in (0u32..).zip(held[first..first + bytes as usize].chunks_mut(4)) {
            let key = tairix_mix::numbered(SEED + format.index() as u64, u64::from(4 * at + word));
            let [_, _, _, _, key @ ..] = key.to_le_bytes();
            let word = finite(format, u32::from_le_bytes(key)).to_le_bytes();
            into.copy_from_slice(&word[..into.len()]);
        }
    }
    held
}

/// The vertex stage of a format of `component`: a pixel's square to each
/// instance, and its attribute's channels passed on, each as the code its
/// instance's colour says it is so many of, or as its bits.
fn feeding(component: Component) -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (float, uint, int) = (b.float(32)?, b.int(32, false)?, b.int(32, true)?);
    let (v4, v4uint, boolean) = (b.vector(float, 4)?, b.vector(uint, 4)?, b.boolean()?);
    let channel = match component {
        Component::Float => float,
        Component::Uint => uint,
        Component::Sint => int,
    };
    let typed = b.vector(channel, 4)?;
    let inputs = Inputs::new(&mut b)?;
    let read = located(&mut b, (StorageClass::INPUT, typed), READ)?;
    let output = StorageClass::OUTPUT;
    let position = built_in(&mut b, (output, v4), BuiltIn::POSITION)?;
    let passed = flat(&mut b, (output, v4uint), 0)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let given = inputs.read(f)?;
        let place = in_clip_space(f, (VIEWED, given.pixel), (given.depth, None))?;
        f.emit(Op::STORE, &[position, place])?;
        let element = f.op(Op::LOAD, typed, &[read])?;
        let mut words = [element; 4];
        for (at, word) in (0..).zip(&mut words) {
            let value = part(f, channel, element, at)?;
            *word = if component == Component::Uint {
                value
            } else {
                f.op(Op::BITCAST, uint, &[value])?
            };
            if component == Component::Float {
                let (nought, half) = (f.module().real(0.0)?, f.module().real(0.5)?);
                let codes = part(f, float, given.colour, at)?;
                let scaled = f.op(Op::F_MUL, float, &[value, codes])?;
                let nearest = f.op(Op::F_ADD, float, &[scaled, half])?;
                let whole = f.glsl(GlslStd450::FLOOR, float, &[nearest])?;
                let whole = f.op(Op::CONVERT_F_TO_S, int, &[whole])?;
                let code = f.op(Op::BITCAST, uint, &[whole])?;
                let counted = f.op(Op::F_ORD_GREATER_THAN, boolean, &[codes, nought])?;
                *word = f.op(Op::SELECT, uint, &[counted, code, *word])?;
            }
        }
        let words = f.op(Op::COMPOSITE_CONSTRUCT, v4uint, &words)?;
        f.emit(Op::STORE, &[passed, words])?;
        f.emit(Op::RETURN, &[])
    })?;
    let mut interface = Vec::from(inputs.0);
    interface.extend([read, position, passed]);
    b.entry_point(ExecutionModel::VERTEX, main, "main", &interface)?;
    b.finish()
}

/// The fragment stage of a format's picture: what its vertices passed on.
fn relaying() -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let uint = b.int(32, false)?;
    let v4uint = b.vector(uint, 4)?;
    let passed = flat(&mut b, (StorageClass::INPUT, v4uint), 0)?;
    let written = located(&mut b, (StorageClass::OUTPUT, v4uint), 0)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let words = f.op(Op::LOAD, v4uint, &[passed])?;
        f.emit(Op::STORE, &[written, words])?;
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(ExecutionModel::FRAGMENT, main, "main", &[passed, written])?;
    b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
    b.finish()
}

/// The location of the attribute a format's picture reads, and the locations
/// between stages, sixteen vectors: as many as every device passes.
const READ: u32 = 4;
pub(super) const LOCATIONS: u32 = 16;
const COMPONENTS: u32 = 4 * LOCATIONS;

/// How the vector at a location is interpolated: in turn with perspective, not
/// at all, without perspective, and with it at the centroid.
const fn interpolated(location: u32) -> Option<Decoration> {
    match location % 4 {
        1 => Some(Decoration::FLAT),
        2 => Some(Decoration::NO_PERSPECTIVE),
        3 => Some(Decoration::CENTROID),
        _ => None,
    }
}

/// The vectors passed between stages, of `v4` in `class`.
fn passed(b: &mut Builder, (class, v4): (StorageClass, Id)) -> Result<Vec<Id>, BuildError> {
    (0..LOCATIONS)
        .map(|location| {
            let variable = located(b, (class, v4), location)?;
            if let Some(how) = interpolated(location) {
                b.decorate(variable, how, &[])?;
            }
            Ok(variable)
        })
        .collect()
}

/// What each component passed is at its rectangle's near edge, past its
/// instance's red, and how much more it is at the far.
pub(super) fn started(location: u32, component: u32) -> f32 {
    real((3 * location + component) % 8) + 0.25
}
pub(super) const RISEN: f32 = 8.0;

/// How many times as far from the eye a rectangle's far edge lies as its near.
pub(super) const FARTHER: f32 = 2.0;

/// How many depths, and distances from the eye, a fragment tells apart.
pub(super) const DEPTHS: f32 = 32.0;
pub(super) const NEARNESSES: f32 = 16.0;

/// The vertex stage passing every component on, each rising along its
/// rectangle, whose far edge lies [`FARTHER`] times as far away.
fn passing() -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let float = b.float(32)?;
    let v4 = b.vector(float, 4)?;
    let inputs = Inputs::new(&mut b)?;
    let output = StorageClass::OUTPUT;
    let position = built_in(&mut b, (output, v4), BuiltIn::POSITION)?;
    let vectors = passed(&mut b, (output, v4))?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let given = inputs.read(f)?;
        let (one, more) = (f.module().real(1.0)?, f.module().real(FARTHER - 1.0)?);
        let more = f.op(Op::F_MUL, float, &[given.along, more])?;
        let away = f.op(Op::F_ADD, float, &[one, more])?;
        let place = in_clip_space(f, (VIEWED, given.pixel), (given.depth, Some(away)))?;
        f.emit(Op::STORE, &[position, place])?;
        let red = part(f, float, given.colour, 0)?;
        let risen = f.module().real(RISEN)?;
        let risen = f.op(Op::F_MUL, float, &[given.along, risen])?;
        let from = f.op(Op::F_ADD, float, &[red, risen])?;
        for (location, &vector) in (0..).zip(&vectors) {
            let mut components = [from; 4];
            for (at, component) in (0..).zip(&mut components) {
                let own = f.module().real(started(location, at))?;
                *component = f.op(Op::F_ADD, float, &[from, own])?;
            }
            let value = f.op(Op::COMPOSITE_CONSTRUCT, v4, &components)?;
            f.emit(Op::STORE, &[vector, value])?;
        }
        f.emit(Op::RETURN, &[])
    })?;
    let mut interface = Vec::from(inputs.0);
    interface.push(position);
    interface.extend(vectors);
    b.entry_point(ExecutionModel::VERTEX, main, "main", &interface)?;
    b.finish()
}

/// How a word mixes in another: so many times itself, and that.
pub(super) const MIXED: u32 = 33;

/// The fragment stage reading every component passed: each third of the
/// locations mixed whole into a word of its own, and where the fragment lies, its
/// depth and its distance from the eye in the last.
fn mixing() -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (float, uint) = (b.float(32)?, b.int(32, false)?);
    let (v4, v4uint) = (b.vector(float, 4)?, b.vector(uint, 4)?);
    let vectors = passed(&mut b, (StorageClass::INPUT, v4))?;
    let place = built_in(&mut b, (StorageClass::INPUT, v4), BuiltIn::FRAG_COORD)?;
    let written = located(&mut b, (StorageClass::OUTPUT, v4uint), 0)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let nought = f.module().uint(0)?;
        let times = f.module().uint(MIXED)?;
        let mix = |f: &mut Function<'_>, word: Id, value: Id| {
            let many = f.op(Op::I_MUL, uint, &[word, times])?;
            f.op(Op::I_ADD, uint, &[many, value])
        };
        let mut words = [nought; 4];
        for (location, &vector) in vectors.iter().enumerate() {
            let value = f.op(Op::LOAD, v4, &[vector])?;
            for at in 0..4 {
                let component = part(f, float, value, at)?;
                let whole = f.op(Op::CONVERT_F_TO_U, uint, &[component])?;
                words[location % 3] = mix(f, words[location % 3], whole)?;
            }
        }
        let lies = f.op(Op::LOAD, v4, &[place])?;
        for (at, (scale, past)) in
            (0..).zip([(1.0, 0.0), (1.0, 0.0), (DEPTHS, 0.0), (NEARNESSES, 0.5)])
        {
            let axis = part(f, float, lies, at)?;
            let (scale, past) = (f.module().real(scale)?, f.module().real(past)?);
            let scaled = f.op(Op::F_MUL, float, &[axis, scale])?;
            let scaled = f.op(Op::F_ADD, float, &[scaled, past])?;
            let whole = f.op(Op::CONVERT_F_TO_U, uint, &[scaled])?;
            words[3] = mix(f, words[3], whole)?;
        }
        let words = f.op(Op::COMPOSITE_CONSTRUCT, v4uint, &words)?;
        f.emit(Op::STORE, &[written, words])?;
        f.emit(Op::RETURN, &[])
    })?;
    let mut interface = vectors;
    interface.extend([place, written]);
    b.entry_point(ExecutionModel::FRAGMENT, main, "main", &interface)?;
    b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
    b.finish()
}

/// The words of the array a crowded program reaches, as many as places in it
/// can be told by their last bits, and how many times it does.
pub(super) const REACHED: u32 = 16;
pub(super) const REACHES: u32 = 8;

/// The words each stage holds at once: a vertex stage's, and those of the two
/// fragment stages, one more than any device's registers hold.
pub(super) const HELD_BY_VERTICES: u32 = 40;
pub(super) const HELD_BY_FRAGMENTS: [u32; 2] = [24, 80];

/// What word `at` a crowded program holds is made of what it is given by.
pub(super) const fn salts(at: u32) -> [u32; 3] {
    [17 * at + 1, 3 * at + 5, at * at]
}

/// The multipliers it mixes them by, first to last and last to first.
pub(super) const MIXES: [u32; 2] = [31, 0x0100_0193];

/// `count` words made of `given`, every one held from the first pass over them,
/// last to first, until the second is done; and the array at `array`, whose
/// words `word` points to, filled with the first of them, read and written at
/// places each computed from the last. What it all comes to.
fn crowd(
    f: &mut Function<'_>,
    (array, word): (Id, Id),
    (given, count): ([Id; 3], u32),
) -> Result<Id, BuildError> {
    let uint = f.module().int(32, false)?;
    let op = |f: &mut Function<'_>, op, a, b| f.op(op, uint, &[a, b]);
    let mut held = Vec::new();
    for at in 0..count {
        let [a, b, c] = salts(at);
        let (a, b, c) = (
            f.module().uint(a)?,
            f.module().uint(b)?,
            f.module().uint(c)?,
        );
        let left = op(f, Op::I_ADD, given[0], a)?;
        let right = op(f, Op::I_ADD, given[1], b)?;
        let product = op(f, Op::I_MUL, left, right)?;
        let last = op(f, Op::I_ADD, given[2], c)?;
        held.push(op(f, Op::BITWISE_XOR, product, last)?);
    }
    let [first, second] = [f.module().uint(MIXES[0])?, f.module().uint(MIXES[1])?];
    let mut all = given[0];
    for &value in held.iter().rev() {
        let many = op(f, Op::I_MUL, all, first)?;
        all = op(f, Op::I_ADD, many, value)?;
    }
    for &value in &held {
        let mixed = op(f, Op::BITWISE_XOR, all, value)?;
        all = op(f, Op::I_MUL, mixed, second)?;
    }
    for (at, &value) in (0..REACHED).zip(&held) {
        let at = f.module().uint(at)?;
        let into = f.op(Op::ACCESS_CHAIN, word, &[array, at])?;
        f.emit(Op::STORE, &[into, value])?;
    }
    let last = f.module().uint(REACHED - 1)?;
    for _ in 0..REACHES {
        let at = op(f, Op::BITWISE_AND, all, last)?;
        let of = f.op(Op::ACCESS_CHAIN, word, &[array, at])?;
        let value = f.op(Op::LOAD, uint, &[of])?;
        let many = op(f, Op::I_MUL, all, first)?;
        all = op(f, Op::I_ADD, many, value)?;
        f.emit(Op::STORE, &[of, all])?;
    }
    Ok(all)
}

/// The array a crowded program reaches, a word of its own to each invocation,
/// and the type of a pointer to one of its words.
fn reached(b: &mut Builder) -> Result<(Id, Id), BuildError> {
    let uint = b.int(32, false)?;
    let length = b.uint(REACHED)?;
    let words = b.array(uint, length)?;
    let pointer = b.pointer(StorageClass::PRIVATE, words)?;
    let array = b.variable(pointer, StorageClass::PRIVATE)?;
    Ok((array, b.pointer(StorageClass::PRIVATE, uint)?))
}

/// The vertex stage of a crowded program: what a crowd made of its instance's
/// colour comes to, and its red.
fn crowded_vertices() -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (float, uint) = (b.float(32)?, b.int(32, false)?);
    let (v4, v2uint) = (b.vector(float, 4)?, b.vector(uint, 2)?);
    let inputs = Inputs::new(&mut b)?;
    let output = StorageClass::OUTPUT;
    let position = built_in(&mut b, (output, v4), BuiltIn::POSITION)?;
    let passed = flat(&mut b, (output, v2uint), 0)?;
    let array = reached(&mut b)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let given = inputs.read(f)?;
        let place = in_clip_space(f, (VIEWED, given.pixel), (given.depth, None))?;
        f.emit(Op::STORE, &[position, place])?;
        let mut words = [given.colour; 3];
        for (at, word) in (0..).zip(&mut words) {
            let channel = part(f, float, given.colour, at)?;
            *word = f.op(Op::CONVERT_F_TO_U, uint, &[channel])?;
        }
        let all = crowd(f, array, (words, HELD_BY_VERTICES))?;
        let all = f.op(Op::COMPOSITE_CONSTRUCT, v2uint, &[all, words[0]])?;
        f.emit(Op::STORE, &[passed, all])?;
        f.emit(Op::RETURN, &[])
    })?;
    let mut interface = Vec::from(inputs.0);
    interface.extend([position, passed]);
    b.entry_point(ExecutionModel::VERTEX, main, "main", &interface)?;
    b.finish()
}

/// The fragment stage of a crowded program: what a crowd of `count` made of its
/// pixel and what its vertices came to does, and that.
fn crowded_fragments(count: u32) -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (float, uint) = (b.float(32)?, b.int(32, false)?);
    let (v4, v2uint, v4uint) = (b.vector(float, 4)?, b.vector(uint, 2)?, b.vector(uint, 4)?);
    let input = StorageClass::INPUT;
    let passed = flat(&mut b, (input, v2uint), 0)?;
    let place = built_in(&mut b, (input, v4), BuiltIn::FRAG_COORD)?;
    let written = located(&mut b, (StorageClass::OUTPUT, v4uint), 0)?;
    let array = reached(&mut b)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let words = f.op(Op::LOAD, v2uint, &[passed])?;
        let (come_to, red) = (part(f, uint, words, 0)?, part(f, uint, words, 1)?);
        let lies = f.op(Op::LOAD, v4, &[place])?;
        let mut given = [come_to; 3];
        for (at, axis) in (0..).zip(&mut given[..2]) {
            let along = part(f, float, lies, at)?;
            *axis = f.op(Op::CONVERT_F_TO_U, uint, &[along])?;
        }
        let all = crowd(f, array, (given, count))?;
        let one = f.module().uint(1)?;
        let shown = f.op(Op::COMPOSITE_CONSTRUCT, v4uint, &[all, come_to, red, one])?;
        f.emit(Op::STORE, &[written, shown])?;
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(
        ExecutionModel::FRAGMENT,
        main,
        "main",
        &[passed, place, written],
    )?;
    b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
    b.finish()
}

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

/// The fragment stage of a band: the bit its instance's red numbers set in its
/// pixel's word, with how far its quad's next pixel is, and that bit shown.
fn storing(stores: Stores) -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (float, uint, boolean) = (b.float(32)?, b.int(32, false)?, b.boolean()?);
    let (v4, v4uint) = (b.vector(float, 4)?, b.vector(uint, 4)?);
    let input = StorageClass::INPUT;
    let colour = flat(&mut b, (input, v4), 0)?;
    let place = built_in(&mut b, (input, v4), BuiltIn::FRAG_COORD)?;
    let written = located(&mut b, (StorageClass::OUTPUT, v4uint), 0)?;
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
        let shown = f.op(Op::COMPOSITE_CONSTRUCT, v4uint, &[bits, column, row, one])?;
        f.emit(Op::STORE, &[written, shown])?;
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(
        ExecutionModel::FRAGMENT,
        main,
        "main",
        &[colour, place, written],
    )?;
    b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
    if stores == Stores::Early {
        b.execution_mode(main, ExecutionMode::EARLY_FRAGMENT_TESTS, &[])?;
    }
    b.finish()
}

/// What a pixel to the next of its quad adds to a word.
pub(super) const QUADS: u32 = 1 << 8;

/// The depth the stores' bands lie at, and the depth above whose lower half
/// they are hidden behind.
const BEHIND: f32 = 0.75;
const HIDING: f32 = 0.25;

/// The picture of vertices fed attributes of `format`, a pixel to each, by
/// `stages`.
fn fed_by(
    work: &Work<'_>,
    format: Format,
    [vertex, fragment]: [&ShaderModule; 2],
) -> Result<Vec<Picture>, Error> {
    let bytes = format.copy_bytes(Aspects::COLOR).ok_or(Error::Malformed)?;
    let (stride, offset) = strided(format, bytes);
    let attributes = [attribute(READ, format, offset)];
    let [corners, instances] = VERTEX_BUFFERS;
    let third = VertexBuffer {
        stride,
        step: VertexStep::Instance,
        attributes: &attributes,
    };
    let drawn = work.varied(&Fixed {
        shades: Shades::Both(vertex, fragment),
        vertex_buffers: &[corners, instances, third],
        ..Fixed::plain(Topology::TriangleStrip, &[whole(MEASURED)])
    })?;
    let elements = work.holding(&fed(format, bytes), BufferUsage::VERTEX)?;
    let instances = work.hold((0..SIDE).map(|at| Instance {
        rect: [f32::from(at), 0.0, 1.0, 1.0],
        colour: codes(format),
        depth: 0.5,
    }))?;
    let [corners, placed] = work.bound(&instances);
    let bound = [corners, placed, (&elements.1, 0)];
    work.measured_of(Subject::Fed(format), |drawer| {
        drawer.draw(&PLAINLY.draw(&drawn, &bound), 0..SQUARE, 0..FED)
    })
}

/// The picture called `name` of `instances`, each layer of them drawn in turn.
fn drawn(
    work: &Work<'_>,
    name: &'static str,
    instances: impl Iterator<Item = Instance>,
    layers: &[Layer<'_>],
) -> Result<Vec<Picture>, Error> {
    let instances = work.hold(instances)?;
    let bound = work.bound(&instances);
    work.measured(name, |drawer| {
        for (pipeline, places) in layers {
            drawer.draw(&PLAINLY.draw(pipeline, &bound), 0..SQUARE, places.clone())?;
        }
        Ok(())
    })
}

/// The bands that store, each half hidden: what they show and what they store.
fn stored(work: &Work<'_>) -> Result<Vec<Picture>, Error> {
    let context = work.context;
    let count = u32::from(SIDE) * u32::from(SIDE);
    let set_layout = context.create_bind_set_layout(&[LayoutBinding {
        binding: 0,
        kind: DescriptorType::StorageBuffer,
        count: 1,
        access: Access::READ.with(Access::WRITE),
        stages: Stages::FRAGMENT,
    }])?;
    let layout = context.create_pipeline_layout(&[&set_layout], PushConstants::NONE)?;
    let (memory, words) = work.holding(&vec![0; count as usize * 4], BufferUsage::STORAGE)?;
    let resources = [Resource::Buffer {
        buffer: &words,
        offset: 0,
        size: u64::from(count) * 4,
    }];
    let set = context.create_bind_set(&set_layout, &in_binding_order(&resources))?;
    let tests = Some(nearer(DEPTH_STENCIL));
    let pipelines: Vec<RenderPipeline> = STORES
        .iter()
        .map(|&stores| {
            let fragment = module(context, storing(stores))?;
            work.varied(&Fixed {
                shades: Shades::Own(&fragment),
                layout: Some(&layout),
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
            let sets = [&set];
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
    left.push(Picture {
        of: Subject::Named(STORED),
        side: SIDE,
        samples: 1,
        sample_bytes: 4,
        bytes: bytes_of(&read_words(&memory, count)?),
    });
    Ok(left)
}

/// The rectangles the values between stages cross, four pixels by three, no
/// pixel's centre on their diagonals: so many across and down.
pub(super) const CROSSED: [u16; 2] = [10, 13];

/// Rectangle `at` of them: what its values start from, how much farther its far
/// edge is and its depth.
pub(super) fn crossed(at: u16) -> Instance {
    let (column, row) = (at % CROSSED[0], at / CROSSED[0]);
    Instance {
        rect: [f32::from(column) * 4.0, f32::from(row) * 3.0, 4.0, 3.0],
        colour: [f32::from(at % 7), 0.0, 0.0, 1.0],
        depth: (f32::from(at % 32) + 0.5) / DEPTHS,
    }
}

/// The half of a picture a crowded program's fragment stage `at` draws.
pub(super) fn crowded(at: u16) -> Instance {
    let half = f32::from(SIDE / 2);
    Instance {
        rect: [f32::from(at) * half, 0.0, half, f32::from(SIDE)],
        colour: [f32::from(5 + 2 * at), f32::from(11 + at), 3.0, 1.0],
        depth: 0.5,
    }
}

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

/// What each program leaves, as the device states it runs it.
pub(super) fn pictures(work: &Work<'_>) -> Result<Vec<Picture>, Error> {
    if !work.states(MEASURED, asked(1)) {
        return Ok(Vec::new());
    }
    let context = work.context;
    let relay = module(context, relaying())?;
    let mut left = Vec::new();
    for component in [Component::Float, Component::Uint, Component::Sint] {
        let vertex = module(context, feeding(component))?;
        for format in Format::ALL {
            if format.component() == component && work.states(format, FormatFeatures::VERTEX_INPUT)
            {
                left.extend(fed_by(work, format, [&vertex, &relay])?);
            }
        }
    }
    let drawing = |vertex: &ShaderModule, fragment: &ShaderModule| {
        work.varied(&Fixed {
            shades: Shades::Both(vertex, fragment),
            ..Fixed::plain(Topology::TriangleStrip, &[whole(MEASURED)])
        })
    };
    let limits = work.limits();
    let passed = limits
        .max_vertex_output_components
        .min(limits.max_fragment_input_components);
    if passed >= COMPONENTS {
        let mixed = drawing(&module(context, passing())?, &module(context, mixing())?)?;
        let count = CROSSED[0] * CROSSED[1];
        let all = [(&mixed, 0..u32::from(count))];
        left.extend(drawn(work, PASSED, (0..count).map(crossed), &all)?);
    }
    let vertex = module(context, crowded_vertices())?;
    let crowds: Vec<RenderPipeline> = HELD_BY_FRAGMENTS
        .iter()
        .map(|&count| drawing(&vertex, &module(context, crowded_fragments(count))?))
        .collect::<Result<_, _>>()?;
    let halves: Vec<Layer<'_>> = crowds.iter().zip([0..1, 1..2]).collect();
    left.extend(drawn(work, CROWDED, (0..2).map(crowded), &halves)?);
    if work.offers(Features::FRAGMENT_STORES) {
        left.extend(stored(work)?);
    }
    Ok(left)
}

#[cfg(test)]
#[path = "programs_tests.rs"]
mod tests;
