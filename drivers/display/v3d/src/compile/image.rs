//! Selection of image operations (`plans/GPU.md` GP9.7): each a lookup of
//! the TMU — its configuration words read from the stream by `wrtmuc`, then
//! its data and coordinates, then the write issuing it, in one run no thread
//! switch breaks — or words of the stream; and a texel pointer, the byte of
//! its image `layout` places the texel at, which an atomic reaches as it
//! reaches a buffer's.
//!
//! A texel's fetch, read or write is held to its view's sizes, which the
//! stream carries: a lane past the view looks up a texel within it and reads
//! what a texel of zeros reads as through the view, and its write is not
//! issued. A descriptor element that varies issues the operation once for
//! each of its binding's descriptors, each lane keeping the answer of its
//! own.

use tairix_inline::ArrayVec;
use tairix_shaderir::ir::{Image, ImageDim, ImageOp, ImageShape, Reg};
use tairix_spirv::enumerant::ImageFormat;
use tairix_spirv::{BindingKind, Component, TEXEL_OFFSETS};

use super::mach::{Loc, MInst, Op, Sig, Src};
use super::math::{INFINITY, MAGNITUDE, ONE, SIGN};
use super::memory::{INVALID, MAX_LADDER};
use super::select::Sel;
use super::{imm, push, Refusal, Unsupported};
use crate::program::{Record, RecordKind, Uniform, UtileStep, ViewField, MAX_RECORDS};
use crate::qpu::{AddOp, Cond, Magic, MulOp, Push, Update};
use crate::texture::{
    sampler_word, LOOKUP_OP, OFFSET_BITS, P2_AUTOLOD_OFF, P2_COMPONENT, P2_GATHER, P2_LEVEL_QUERY,
    P2_OFFSETS, P2_OP,
};
/// Which descriptor of its binding an operation's handle names.
#[derive(Copy, Clone)]
enum Element {
    /// One the compiler knows.
    Known(u32),
    /// One each lane holds.
    Varying(Src),
}

/// One issue of a lookup: its configuration words, data and coordinates,
/// the write issuing it, whether only the lanes a temporary holds set issue
/// it, and the words it returns.
struct Lookup<'a> {
    config: &'a [Uniform],
    data: &'a [Src],
    coordinates: &'a [(Magic, Src)],
    issue: (Magic, Src),
    guard: Option<Src>,
    returns: u32,
}

/// Where a texel access looks a texel up, each within its view.
struct Place {
    x: Src,
    y: Option<Src>,
    z: Option<Src>,
    layer: Option<Src>,
    level: Option<Src>,
}

/// The coordinate words of a texel's place in an image of `shape`: how many
/// address within a layer, and the word naming the layer where one does. A
/// cube's texels are its faces' layers.
const fn texel_axes(shape: ImageShape) -> (u32, Option<u32>) {
    match shape.dim {
        ImageDim::D1 => (1, if shape.arrayed { Some(1) } else { None }),
        ImageDim::D2 => (2, if shape.arrayed { Some(2) } else { None }),
        ImageDim::D3 => (3, None),
        ImageDim::Cube => (2, Some(2)),
        ImageDim::Buffer => (1, None),
    }
}

/// How many words a texel's coordinate in an image of `shape` has.
fn texel_words(shape: ImageShape) -> u8 {
    let (spatial, layer) = texel_axes(shape);
    u8::try_from(spatial).unwrap_or(u8::MAX) + u8::from(layer.is_some())
}

/// How many of a sample's coordinates address within a layer: a cube's
/// direction's three.
const fn sample_axes(dim: ImageDim) -> u32 {
    match dim {
        ImageDim::D1 | ImageDim::Buffer => 1,
        ImageDim::D2 => 2,
        ImageDim::D3 | ImageDim::Cube => 3,
    }
}

/// The record a sample or gather reads its view through: the depth state a
/// comparison of a reference reads, else the sampled state.
const fn sampled_record(dref: bool) -> RecordKind {
    if dref {
        RecordKind::Compared
    } else {
        RecordKind::Sampled
    }
}

/// The size of a view's first level along axis `axis`.
const fn size_field(axis: u32) -> ViewField {
    match axis {
        0 => ViewField::Width,
        1 => ViewField::Height,
        _ => ViewField::Depth,
    }
}

/// The channels `image`'s lookup answers, a bit each: of those its operation
/// does, what anything reads, or where nothing is known to, all.
const fn asked(image: &Image) -> u8 {
    let all = (1 << image.answers()) - 1;
    match image.wanted & all {
        0 => all,
        wanted => wanted,
    }
}

/// Each channel `mask` holds a bit of.
fn each(mask: u8) -> impl Iterator<Item = u32> {
    (0..4).filter(move |k| mask >> k & 1 != 0)
}

/// Where each channel of a lookup's answer goes, in the order the TMU returns
/// them; none for one nothing reads.
type Answers = [Option<u32>; 4];

/// The mask of the words bringing `answers`: each channel's own, or as halves
/// one of each two.
fn returned(answers: &Answers, halves: bool) -> u8 {
    let each = if halves { 2 } else { 1 };
    let answered = (0..).zip(answers).filter(|(_, answer)| answer.is_some());
    answered.fold(0, |words, (k, _)| words | 1 << (k / each))
}

/// Whether `image`'s operation finds its level of detail from its quad's
/// coordinates.
pub(super) const fn implicit(image: &Image) -> bool {
    match image.op {
        ImageOp::Sample { .. } => image.operands.lod.is_none() && image.operands.grad.is_none(),
        ImageOp::QueryLod => true,
        _ => false,
    }
}

/// Refuse what the V3D does not run, a write packed by a format the image
/// does not declare, and a level found from a quad where the lanes are in
/// none.
fn refuse(image: &Image, quads: bool) -> Result<(), Refusal> {
    if implicit(image) && !quads {
        return Err(Refusal::Malformed);
    }
    if matches!(image.op, ImageOp::Write { .. }) && image.shape.format == ImageFormat::UNKNOWN {
        return Err(Refusal::Unsupported(Unsupported::Image));
    }
    Ok(())
}

/// Whether the compiler writes texels of the storage format `format`.
pub(crate) fn writes(format: ImageFormat) -> bool {
    Packing::of(format).is_ok()
}

/// The words a texel written through a binding of `kind` takes: none of one that
/// holds no image, or one the compiler writes none of.
pub(crate) fn stored_words(kind: BindingKind) -> u8 {
    match kind {
        BindingKind::StorageImage(shape) | BindingKind::StorageTexelBuffer(shape) => {
            Packing::of(shape.format).map_or(0, Packing::words)
        }
        _ => 0,
    }
}

/// How a storage format holds a texel, as the software device encodes it.
#[derive(Copy, Clone)]
pub(super) enum Packing {
    /// Each of `n` channels a word of its own.
    Words(u32),
    /// Each of `n` channels a half.
    Halves(u32),
    /// `n` channels of `bits` each, read as `kind`.
    Channels { n: u32, bits: u32, kind: Kind },
    /// Three ten-bit channels and a two-bit one, normalised or not.
    TenTenTenTwo { normalized: bool },
    /// Two eleven-bit floats and a ten-bit one.
    ElevenElevenTen,
}

impl Packing {
    /// The words a texel takes.
    const fn words(self) -> u8 {
        let words = match self {
            Self::Words(n) => n,
            Self::Halves(n) => n.div_ceil(2),
            Self::Channels { n, bits, .. } => (n * bits).div_ceil(32),
            Self::TenTenTenTwo { .. } | Self::ElevenElevenTen => 1,
        };
        words.to_le_bytes()[0]
    }
}

/// What a narrow channel holds.
#[derive(Copy, Clone, Eq, PartialEq)]
pub(super) enum Kind {
    Int,
    Unorm,
    Snorm,
}

impl Packing {
    /// How `format` holds a texel; refused for one the V3D does not write.
    pub(super) fn of(format: ImageFormat) -> Result<Self, Refusal> {
        use ImageFormat as F;
        let channels = |n, bits, kind| Ok(Self::Channels { n, bits, kind });
        match format {
            F::RGBA32F | F::RGBA32I | F::RGBA32UI => Ok(Self::Words(4)),
            F::RG32F | F::RG32I | F::RG32UI => Ok(Self::Words(2)),
            F::R32F | F::R32I | F::R32UI => Ok(Self::Words(1)),
            F::RGBA16F => Ok(Self::Halves(4)),
            F::RG16F => Ok(Self::Halves(2)),
            F::R16F => Ok(Self::Halves(1)),
            F::RGBA16 => channels(4, 16, Kind::Unorm),
            F::RG16 => channels(2, 16, Kind::Unorm),
            F::R16 => channels(1, 16, Kind::Unorm),
            F::RGBA16_SNORM => channels(4, 16, Kind::Snorm),
            F::RG16_SNORM => channels(2, 16, Kind::Snorm),
            F::R16_SNORM => channels(1, 16, Kind::Snorm),
            F::RGBA16I | F::RGBA16UI => channels(4, 16, Kind::Int),
            F::RG16I | F::RG16UI => channels(2, 16, Kind::Int),
            F::R16I | F::R16UI => channels(1, 16, Kind::Int),
            F::RGBA8 => channels(4, 8, Kind::Unorm),
            F::RG8 => channels(2, 8, Kind::Unorm),
            F::R8 => channels(1, 8, Kind::Unorm),
            F::RGBA8_SNORM => channels(4, 8, Kind::Snorm),
            F::RG8_SNORM => channels(2, 8, Kind::Snorm),
            F::R8_SNORM => channels(1, 8, Kind::Snorm),
            F::RGBA8I | F::RGBA8UI => channels(4, 8, Kind::Int),
            F::RG8I | F::RG8UI => channels(2, 8, Kind::Int),
            F::R8I | F::R8UI => channels(1, 8, Kind::Int),
            F::RGB10_A2 => Ok(Self::TenTenTenTwo { normalized: true }),
            F::RGB10A2UI => Ok(Self::TenTenTenTwo { normalized: false }),
            F::R11F_G11F_B10F => Ok(Self::ElevenElevenTen),
            F::R64I | F::R64UI => Err(Refusal::Unsupported(Unsupported::Wide)),
            _ => Err(Refusal::Unsupported(Unsupported::Image)),
        }
    }
}

impl Sel<'_> {
    pub(super) fn image(&mut self, image: &Image) -> Result<(), Refusal> {
        refuse(image, self.quads)?;
        if matches!(
            image.op,
            ImageOp::QuerySize
                | ImageOp::QuerySizeLod { .. }
                | ImageOp::QueryLevels
                | ImageOp::QuerySamples
        ) {
            return self.query(image);
        }
        let count = self.descriptors(image.binding)?;
        let element = self.element(image.handle, 0)?;
        let sampler = match image.sampler {
            Some(binding) => Some((
                binding,
                self.element(image.handle, 1)?,
                self.descriptors(binding)?,
            )),
            None => None,
        };
        let mut into = ArrayVec::<u32, 4>::new();
        for k in each(asked(image)) {
            let Loc::Temp(t) = Self::dst(image.dst, k)? else {
                return Err(Refusal::Malformed);
            };
            into.try_push(t).map_err(|_| Refusal::Malformed)?;
        }
        match (element, sampler.map(|(_, element, n)| (element, n))) {
            (Element::Known(e), None) => {
                if e >= count {
                    return self.missing(image, &into);
                }
                self.lookup(image, (e, None), None, &into)
            }
            (Element::Known(e), Some((Element::Known(s), samplers))) => {
                if e >= count || s >= samplers {
                    return self.missing(image, &into);
                }
                self.lookup(image, (e, Some(s)), None, &into)
            }
            (element, sampler) => {
                let elements = (self.element_src(element, image.handle, 0)?, count);
                let samplers = match sampler {
                    Some((element, n)) => Some((self.element_src(element, image.handle, 1)?, n)),
                    None => None,
                };
                self.ladder(image, elements, samplers, &into)
            }
        }
    }

    /// `element` as each lane holds it, word `word` of `handle`.
    fn element_src(&mut self, element: Element, handle: Reg, word: u32) -> Result<Src, Refusal> {
        match element {
            Element::Varying(src) => Ok(src),
            Element::Known(_) => self.src(handle, word),
        }
    }

    /// The descriptors binding `binding` holds.
    fn descriptors(&self, binding: u32) -> Result<u32, Refusal> {
        self.shader
            .bindings
            .get(binding as usize)
            .map(|b| b.count)
            .ok_or(Refusal::Malformed)
    }

    /// The descriptor word `word` of `handle` names: the one the compiler
    /// knows, or each lane's.
    fn element(&mut self, handle: Reg, word: u32) -> Result<Element, Refusal> {
        Ok(match self.constant(handle, word) {
            Some(e) => Element::Known(e),
            None => Element::Varying(self.src(handle, word)?),
        })
    }

    /// What a lane naming no descriptor reads: a texel of the component its
    /// image is read as, zeros but for a one in the fourth channel.
    fn missing(&mut self, image: &Image, into: &[u32]) -> Result<(), Refusal> {
        let one = if image.component == Component::Float {
            ONE
        } else {
            1
        };
        for (k, &t) in each(asked(image)).zip(into) {
            let value = if k == 3 {
                self.konst(one)?
            } else {
                Src::Imm(imm(0)?)
            };
            self.mov(Loc::Temp(t), value, false)?;
        }
        Ok(())
    }

    /// The operation issued once for each pair of descriptors its handle may
    /// name, each lane keeping the answer of its own; a write issued only by
    /// the lanes naming the pair it is issued for.
    fn ladder(
        &mut self,
        image: &Image,
        (element, count): (Src, u32),
        sampler: Option<(Src, u32)>,
        into: &[u32],
    ) -> Result<(), Refusal> {
        let samplers = sampler.map_or(1, |(_, n)| n);
        if count.checked_mul(samplers).is_none_or(|n| n > MAX_LADDER) {
            return Err(Refusal::Budget);
        }
        // Lanes naming no descriptor read what one past its binding does.
        let answers = self.fresh(into.len())?;
        self.missing(image, &answers)?;
        for e in 0..count {
            for s in 0..samplers {
                let k = self.konst(e)?;
                self.flags(Op::Add(AddOp::Xor), element, Some(k), Push::Z)?;
                if let Some((sampler, _)) = sampler {
                    let k = self.konst(s)?;
                    self.update(Op::Add(AddOp::Xor), sampler, Some(k), Update::AndZ)?;
                }
                let matched = self.pick(Src::Imm(imm(1)?), Src::Imm(imm(0)?))?;
                let these = self.fresh(into.len())?;
                let named = (e, sampler.map(|_| s));
                self.lookup(image, named, Some(matched), &these)?;
                if these.is_empty() {
                    continue;
                }
                let mut reads = ArrayVec::<Src, 4>::new();
                for &t in &these {
                    reads
                        .try_push(Src::Loc(Loc::Temp(t)))
                        .map_err(|_| Refusal::Malformed)?;
                }
                self.collect(&reads)?;
                self.zero_test(matched)?;
                for (&answer, &t) in answers.iter().zip(&these) {
                    let mut kept = MInst::alu(
                        Op::Mul(MulOp::Mov),
                        Some(Loc::Temp(answer)),
                        Some(Src::Loc(Loc::Temp(t))),
                        None,
                    );
                    kept.cond = Cond::IfNa;
                    self.emit(kept)?;
                }
            }
        }
        for (&t, &answer) in into.iter().zip(&answers) {
            self.mov(Loc::Temp(t), Src::Loc(Loc::Temp(answer)), false)?;
        }
        Ok(())
    }

    /// `n` fresh temporaries, at most four.
    fn fresh(&mut self, n: usize) -> Result<ArrayVec<u32, 4>, Refusal> {
        let mut temps = ArrayVec::new();
        for _ in 0..n {
            let t = self.temp()?;
            temps.try_push(t).map_err(|_| Refusal::Malformed)?;
        }
        Ok(temps)
    }

    /// One issue of `image`'s operation reading the descriptors `named`, by
    /// the lanes `lanes` holds set where given, its answer's words into
    /// `into`.
    fn lookup(
        &mut self,
        image: &Image,
        named: (u32, Option<u32>),
        lanes: Option<Src>,
        into: &[u32],
    ) -> Result<(), Refusal> {
        match image.op {
            ImageOp::Read | ImageOp::Fetch | ImageOp::Write { .. } => {
                self.texel(image, named.0, lanes, into)
            }
            ImageOp::Sample { .. } => self.sample(image, named, into),
            ImageOp::Gather { .. } => self.gather(image, named, into),
            ImageOp::QueryLod => self.query_level(image, named, into),
            _ => Err(Refusal::Malformed),
        }
    }

    /// The state record of `kind` of descriptor `element` of binding
    /// `binding`, listed once.
    fn record(&mut self, binding: u32, element: u32, kind: RecordKind) -> Result<u32, Refusal> {
        let record = Record {
            binding,
            element,
            kind,
        };
        if let Some(&at) = self.record_index.get(&record) {
            return Ok(at);
        }
        if self.records.len() >= MAX_RECORDS {
            return Err(Refusal::Budget);
        }
        let at = u32::try_from(self.records.len()).map_err(|_| Refusal::Budget)?;
        push(&mut self.records, record)?;
        self.record_index
            .try_insert(record, at)
            .map_err(|_| Refusal::OutOfMemory)?;
        Ok(at)
    }

    /// A comparison's `reference` as the TMU is given it for descriptor
    /// `element` of `binding`: scaled into its depth type's reading, then held
    /// to its floor and ceiling ([`crate::texture::Reference`]).
    fn given_reference(
        &mut self,
        binding: u32,
        element: u32,
        reference: Src,
    ) -> Result<Src, Refusal> {
        let word = |sel: &mut Self, field| {
            sel.uniform(Uniform::View {
                binding,
                element,
                field,
            })
        };
        let scale = word(self, ViewField::ReferenceScale)?;
        let scaled = self.fmul(reference, scale)?;
        let floor = word(self, ViewField::ReferenceFloor)?;
        let held = self.least(scaled, floor, true)?;
        let ceiling = word(self, ViewField::ReferenceCeiling)?;
        self.least(held, ceiling, false)
    }

    /// `lookup` issued: its run written whole, the queue made room for its
    /// words first.
    fn issue(&mut self, lookup: &Lookup<'_>) -> Result<(), Refusal> {
        let writes = lookup.data.len() + lookup.coordinates.len() + 1;
        let writes = u32::try_from(writes).map_err(|_| Refusal::Budget)?;
        self.access_writes = self.access_writes.max(writes);
        let mut reads = ArrayVec::<Src, 12>::new();
        let operands = lookup
            .data
            .iter()
            .copied()
            .chain(lookup.coordinates.iter().map(|&(_, src)| src))
            .chain([lookup.issue.1])
            .chain(lookup.guard);
        for src in operands {
            reads.try_push(src).map_err(|_| Refusal::Malformed)?;
        }
        self.room(lookup.returns, &reads)?;
        for &config in lookup.config {
            self.emit(MInst::signal(Sig::WrTmuc(config), None))?;
        }
        for &datum in lookup.data {
            self.emit(MInst::alu(
                Op::Mul(MulOp::Mov),
                Some(Loc::Magic(Magic::Tmud)),
                Some(datum),
                None,
            ))?;
        }
        for &(register, value) in lookup.coordinates {
            self.emit(MInst::alu(
                Op::Mul(MulOp::Mov),
                Some(Loc::Magic(register)),
                Some(value),
                None,
            ))?;
        }
        let mut issue = MInst::alu(
            Op::Mul(MulOp::Mov),
            Some(Loc::Magic(lookup.issue.0)),
            Some(lookup.issue.1),
            None,
        );
        if let Some(guard) = lookup.guard {
            self.zero_test(guard)?;
            issue.cond = Cond::IfNa;
        }
        self.emit(issue)?;
        self.pending.issued(lookup.returns == 0);
        Ok(())
    }

    /// Flag A set where each value lies below its bound, unsigned, and the
    /// lane is active and in `lanes` where given; then a temporary holding
    /// one where it is set, with flag A left so.
    fn within_all(&mut self, bounds: &[(Src, Src)], lanes: Option<Src>) -> Result<Src, Refusal> {
        for (k, &(value, bound)) in bounds.iter().enumerate() {
            if k == 0 {
                self.flags(Op::Add(AddOp::Sub), value, Some(bound), Push::C)?;
            } else {
                self.update(Op::Add(AddOp::Sub), value, Some(bound), Update::AndC)?;
            }
        }
        self.and_active()?;
        if let Some(lanes) = lanes {
            self.update(Op::Mul(MulOp::Mov), lanes, None, Update::AndNz)?;
        }
        self.pick(Src::Imm(imm(1)?), Src::Imm(imm(0)?))
    }

    /// `max(1, size >> level)`: a size at a level past the first.
    fn minified(&mut self, size: Src, level: Src) -> Result<Src, Refusal> {
        let shifted = self.add(AddOp::Shr, size, level)?;
        self.add(AddOp::UMax, shifted, Src::Imm(imm(1)?))
    }

    /// Where a texel access looks it up — its coordinate, layer, level and
    /// sample held to the view, a lane past it at the view's first texel, a
    /// sample at its place in its doubled level — and a temporary holding
    /// one where the lane lies within the view, is active and is in `lanes`.
    fn texel_place(
        &mut self,
        image: &Image,
        element: u32,
        lanes: Option<Src>,
    ) -> Result<(Place, Src), Refusal> {
        let shape = image.shape;
        if image.coords != texel_words(shape) {
            return Err(Refusal::Malformed);
        }
        let (spatial, layer_word) = texel_axes(shape);
        let zero = Src::Imm(imm(0)?);
        let mut at = [zero; 3];
        for (axis, slot) in (0u32..).zip(&mut at).take(spatial as usize) {
            *slot = self.src(image.coord, axis)?;
        }
        if let (ImageOp::Fetch, Some(offset)) = (image.op, image.operands.offset) {
            for (axis, slot) in (0u32..).zip(&mut at).take(spatial as usize) {
                let by = self.src(offset, axis)?;
                *slot = self.add(AddOp::Add, *slot, by)?;
            }
        }
        let layer = layer_word.map(|w| self.src(image.coord, w)).transpose()?;
        let level = match (image.op, image.operands.lod) {
            (ImageOp::Fetch, Some(lod)) => Some(self.src(lod, 0)?),
            _ => None,
        };
        let sample = if shape.multisampled {
            let reg = image.operands.sample.ok_or(Refusal::Malformed)?;
            Some(self.src(reg, 0)?)
        } else {
            None
        };
        let view = |field| Uniform::View {
            binding: image.binding,
            element,
            field,
        };
        let mut bounds = ArrayVec::<(Src, Src), 6>::new();
        for axis in 0..spatial {
            let size = self.uniform(view(size_field(axis)))?;
            let size = match level {
                Some(level) => self.minified(size, level)?,
                None => size,
            };
            bounds
                .try_push((at[axis as usize], size))
                .map_err(|_| Refusal::Malformed)?;
        }
        let limits = [
            (layer, ViewField::Layers),
            (level, ViewField::Levels),
            (sample, ViewField::Samples),
        ];
        for (value, field) in limits {
            if let Some(value) = value {
                let bound = self.uniform(view(field))?;
                bounds
                    .try_push((value, bound))
                    .map_err(|_| Refusal::Malformed)?;
            }
        }
        let valid = self.within_all(&bounds, lanes)?;
        let mut held = |value: Option<Src>| -> Result<Option<Src>, Refusal> {
            value.map(|v| self.pick(v, zero)).transpose()
        };
        let x = held(Some(at[0]))?.ok_or(Refusal::Malformed)?;
        let y = held((spatial > 1).then_some(at[1]))?;
        let z = held((spatial > 2).then_some(at[2]))?;
        let layer = held(layer)?;
        let level = held(level)?;
        let sample = held(sample)?;
        // Sample `s` of texel `(x, y)` is texel `(2x + s % 2, 2y + s / 2)`
        // of its doubled level.
        let (x, y) = match sample {
            Some(s) => {
                let one = Src::Imm(imm(1)?);
                let across = self.add(AddOp::And, s, one)?;
                let down = self.add(AddOp::Shr, s, one)?;
                let x = self.add(AddOp::Shl, x, one)?;
                let x = self.add(AddOp::Add, x, across)?;
                let y = self.add(AddOp::Shl, y.unwrap_or(zero), one)?;
                (x, Some(self.add(AddOp::Add, y, down)?))
            }
            None => (x, y),
        };
        Ok((
            Place {
                x,
                y,
                z,
                layer,
                level,
            },
            valid,
        ))
    }

    /// A texel fetched, read or written where `texel_place` holds it: a lane
    /// past the view reading a texel of zeros, its write not issued.
    fn texel(
        &mut self,
        image: &Image,
        element: u32,
        lanes: Option<Src>,
        into: &[u32],
    ) -> Result<(), Refusal> {
        let write = matches!(image.op, ImageOp::Write { .. });
        let (place, valid) = self.texel_place(image, element, lanes)?;
        let alpha = if write {
            None
        } else {
            Some(self.uniform(Uniform::View {
                binding: image.binding,
                element,
                field: ViewField::Alpha,
            })?)
        };
        let data = match image.op {
            ImageOp::Write { texel, components } => {
                self.pack_texel(texel, components, image.shape.format)?
            }
            _ => ArrayVec::new(),
        };
        let mut coordinates = ArrayVec::<(Magic, Src), 4>::new();
        let registers = [
            (Magic::Tmut, place.y),
            (Magic::Tmur, place.z),
            (Magic::Tmui, place.layer),
            (Magic::Tmub, place.level),
        ];
        for (register, value) in registers {
            if let Some(value) = value {
                coordinates
                    .try_push((register, value))
                    .map_err(|_| Refusal::Malformed)?;
            }
        }
        let record = self.record(image.binding, element, RecordKind::Texels)?;
        let words = asked(image);
        let config = [
            Uniform::Texture { record, words },
            // A covered lane alone writes.
            Uniform::Constant(sampler_word(0, false, false, self.quads && !write)),
        ];
        self.issue(&Lookup {
            config: &config,
            data: &data,
            coordinates: &coordinates,
            issue: (Magic::Tmusf, place.x),
            guard: write.then_some(valid),
            returns: words.count_ones(),
        })?;
        if let Some(alpha) = alpha {
            let Src::Loc(Loc::Temp(valid)) = valid else {
                return Err(Refusal::Malformed);
            };
            let zero = Src::Imm(imm(0)?);
            for (k, &t) in each(words).zip(into) {
                let instead = if k == 3 { alpha } else { zero };
                self.pending.queue(t, Some((valid, instead)))?;
            }
        }
        Ok(())
    }

    /// The float coordinate of a sample or gather: its `axes` words, divided
    /// by the word after them where `projective`, and its layer where the
    /// image is arrayed; and the divisor.
    #[expect(
        clippy::type_complexity,
        reason = "a sample's coordinate, layer and divisor"
    )]
    fn point(
        &mut self,
        image: &Image,
        axes: u32,
        projective: bool,
    ) -> Result<(ArrayVec<Src, 3>, Option<Src>, Option<Src>), Refusal> {
        let words = axes + u32::from(image.shape.arrayed) + u32::from(projective);
        if u32::from(image.coords) < words {
            return Err(Refusal::Malformed);
        }
        let q = if projective {
            Some(self.src(image.coord, axes)?)
        } else {
            None
        };
        let mut point = ArrayVec::<Src, 3>::new();
        for axis in 0..axes {
            let value = self.src(image.coord, axis)?;
            let value = match q {
                Some(q) => self.div(value, q)?,
                None => value,
            };
            point.try_push(value).map_err(|_| Refusal::Malformed)?;
        }
        let layer = if image.shape.arrayed {
            Some(self.src(image.coord, axes)?)
        } else {
            None
        };
        Ok((point, layer, q))
    }

    /// The constant offset `reg` holds along `axes` axes as configuration
    /// bits, or `None` where it is computed.
    fn constant_offsets(&self, reg: Reg, first: u32, axes: u32) -> Option<u32> {
        let mut bits = 0;
        for (axis, field) in (0u32..).zip(P2_OFFSETS).take(axes as usize) {
            let value = self.constant(reg, first + axis)?;
            bits |= field.put(value);
        }
        Some(bits)
    }

    /// The configuration word of a lookup's sampler state, which a sample
    /// or gather reads.
    fn sampler_record(&mut self, image: &Image, element: Option<u32>) -> Result<u32, Refusal> {
        let binding = image.sampler.ok_or(Refusal::Malformed)?;
        let element = element.ok_or(Refusal::Malformed)?;
        self.record(binding, element, RecordKind::Sampler)
    }

    /// A sample at a level given, taken from derivatives, or found by the TMU
    /// from its quad's coordinates.
    fn sample(
        &mut self,
        image: &Image,
        (element, sampler): (u32, Option<u32>),
        into: &[u32],
    ) -> Result<(), Refusal> {
        let ImageOp::Sample { projective, dref } = image.op else {
            return Err(Refusal::Malformed);
        };
        let shape = image.shape;
        if shape.dim == ImageDim::Buffer {
            return Err(Refusal::Malformed);
        }
        let axes = sample_axes(shape.dim);
        let (point, layer, q) = self.point(image, axes, projective)?;
        let reference = if dref {
            let reg = image.operands.dref.ok_or(Refusal::Malformed)?;
            let value = self.src(reg, 0)?;
            let value = match q {
                Some(q) => self.div(value, q)?,
                None => value,
            };
            Some(self.given_reference(image.binding, element, value)?)
        } else {
            None
        };
        let level = match (image.operands.lod, image.operands.grad) {
            (Some(lod), _) => Some(self.src(lod, 0)?),
            (None, Some(grad)) => Some(self.gradient_level(image, element, grad, &point)?),
            (None, None) => None,
        };
        let given = level.is_some();
        let bias = match image.operands.bias {
            Some(bias) if !given => Some(self.src(bias, 0)?),
            _ => None,
        };
        let cube = shape.dim == ImageDim::Cube;
        let mut p2 = None;
        if cube && given {
            p2 = Some(P2_OP.put(LOOKUP_OP) | P2_AUTOLOD_OFF.put(1));
        }
        if let Some(offset) = image.operands.offset {
            let shift = self
                .constant_offsets(offset, 0, axes)
                .ok_or(Refusal::Malformed)?;
            p2 = Some(P2_OP.put(LOOKUP_OP) | shift);
        }
        let record = self.record(image.binding, element, sampled_record(dref))?;
        let sampler = self.sampler_record(image, sampler)?;
        let halves = image.halves && !dref;
        let mut answers: Answers = [None; 4];
        for (k, &t) in each(asked(image)).zip(into) {
            *answers.get_mut(k as usize).ok_or(Refusal::Malformed)? = Some(t);
        }
        let returned = returned(&answers, halves);
        let mut config = ArrayVec::<Uniform, 3>::new();
        let words = [
            Some(Uniform::Texture {
                record,
                words: returned,
            }),
            Some(self.sampled_through(sampler, halves)),
            p2.map(Uniform::Constant),
        ];
        for uniform in words.into_iter().flatten() {
            config.try_push(uniform).map_err(|_| Refusal::Malformed)?;
        }
        let mut coordinates = ArrayVec::<(Magic, Src), 5>::new();
        let registers = [
            (Magic::Tmut, point.get(1).copied()),
            (Magic::Tmur, point.get(2).copied()),
            (Magic::Tmui, layer),
            (Magic::Tmub, level.or(bias)),
            (Magic::Tmudref, reference),
        ];
        for (register, value) in registers {
            if let Some(value) = value {
                coordinates
                    .try_push((register, value))
                    .map_err(|_| Refusal::Malformed)?;
            }
        }
        let s = *point.first().ok_or(Refusal::Malformed)?;
        self.issue(&Lookup {
            config: &config,
            data: &[],
            coordinates: &coordinates,
            issue: (
                match (cube, given) {
                    (true, _) => Magic::Tmuscm,
                    (false, true) => Magic::Tmuslod,
                    (false, false) => Magic::Tmus,
                },
                s,
            ),
            guard: None,
            returns: returned.count_ones(),
        })?;
        self.answered(&answers, halves)
    }

    /// The words of a lookup issued queued, each then what `answers` has of it.
    fn answered(&mut self, answers: &Answers, halves: bool) -> Result<(), Refusal> {
        if !halves {
            for &t in answers.iter().flatten() {
                self.pending.queue(t, None)?;
            }
            return Ok(());
        }
        for &two in answers.as_chunks::<2>().0 {
            if two != [None; 2] {
                let word = self.temp()?;
                self.pending.queue_singles(word, two)?;
            }
        }
        Ok(())
    }

    /// The second configuration word of a lookup through sampler record
    /// `record`, its channels returned as `halves` or whole, made for the lanes
    /// that compute.
    const fn sampled_through(&self, record: u32, halves: bool) -> Uniform {
        Uniform::Sampler {
            record,
            halves,
            quads: self.quads,
        }
    }

    /// The level of detail a quad's coordinates give a sample: the one the
    /// sampler would read, then the one its view's levels are held from.
    fn query_level(
        &mut self,
        image: &Image,
        (element, sampler): (u32, Option<u32>),
        into: &[u32],
    ) -> Result<(), Refusal> {
        let axes = sample_axes(image.shape.dim);
        if image.shape.dim == ImageDim::Buffer || u32::from(image.coords) < axes {
            return Err(Refusal::Malformed);
        }
        let s = self.src(image.coord, 0)?;
        let mut coordinates = ArrayVec::<(Magic, Src), 2>::new();
        for (axis, register) in [(1, Magic::Tmut), (2, Magic::Tmur)] {
            if axis < axes {
                let value = self.src(image.coord, axis)?;
                coordinates
                    .try_push((register, value))
                    .map_err(|_| Refusal::Malformed)?;
            }
        }
        let record = self.record(image.binding, element, RecordKind::Sampled)?;
        let sampler = self.sampler_record(image, sampler)?;
        let words = asked(image);
        self.issue(&Lookup {
            config: &[
                Uniform::Texture { record, words },
                self.sampled_through(sampler, false),
                Uniform::Constant(P2_OP.put(LOOKUP_OP) | P2_LEVEL_QUERY.put(1)),
            ],
            data: &[],
            coordinates: &coordinates,
            issue: (
                if image.shape.dim == ImageDim::Cube {
                    Magic::Tmuscm
                } else {
                    Magic::Tmus
                },
                s,
            ),
            guard: None,
            returns: words.count_ones(),
        })?;
        for &t in into {
            self.pending.queue(t, None)?;
        }
        Ok(())
    }

    /// The level of detail derivatives `(dx, dy)` of `point` give a sample
    /// of descriptor `element`, isotropically: the base-two logarithm of the
    /// longer of the footprint's two sides in texels of the view's first
    /// level, a cube's derivatives carried onto the face its direction meets.
    fn gradient_level(
        &mut self,
        image: &Image,
        element: u32,
        (dx, dy): (Reg, Reg),
        point: &[Src],
    ) -> Result<Src, Refusal> {
        let cube = image.shape.dim == ImageDim::Cube;
        let axes = if cube {
            2
        } else {
            sample_axes(image.shape.dim)
        };
        let mut sizes = ArrayVec::<Src, 3>::new();
        for axis in 0..axes {
            // A cube's faces are square: its width is each side.
            let field = if cube {
                ViewField::Width
            } else {
                size_field(axis)
            };
            let size = self.uniform(Uniform::View {
                binding: image.binding,
                element,
                field,
            })?;
            let size = self.add1(AddOp::UToF, size)?;
            sizes.try_push(size).map_err(|_| Refusal::Malformed)?;
        }
        let mut lengths = ArrayVec::<Src, 2>::new();
        for along in [dx, dy] {
            let mut rates = ArrayVec::<Src, 3>::new();
            for axis in 0..sample_axes(image.shape.dim) {
                rates
                    .try_push(self.src(along, axis)?)
                    .map_err(|_| Refusal::Malformed)?;
            }
            let rates = if cube {
                self.face_rates(point, &rates)?
            } else {
                rates
            };
            let mut sum = None;
            for (&rate, &size) in rates.iter().zip(&sizes) {
                let texels = self.fmul(rate, size)?;
                let square = self.fmul(texels, texels)?;
                sum = Some(match sum {
                    None => square,
                    Some(sum) => self.add(AddOp::FAdd, sum, square)?,
                });
            }
            let length = self.sqrt(sum.ok_or(Refusal::Malformed)?)?;
            lengths.try_push(length).map_err(|_| Refusal::Malformed)?;
        }
        let [rx, ry] = [lengths[0], lengths[1]];
        let most = self.fminmax(rx, ry, true)?;
        self.log2(most)
    }

    /// The derivatives `rates` of the cube direction `r` carried onto the
    /// face `r` meets, along its `s` and `t`: half of `(dc ma - c dma) / ma²`
    /// for each, none where `ma` is not positive, as `tairix_gpu::addressing`
    /// carries them.
    #[expect(
        clippy::many_single_char_names,
        reason = "a direction's components named as `on_face` names them"
    )]
    fn face_rates(&mut self, r: &[Src], rates: &[Src]) -> Result<ArrayVec<Src, 3>, Refusal> {
        let ([x, y, z], [dx, dy, dz]) = match (r, rates) {
            (&[x, y, z], &[dx, dy, dz]) => ([x, y, z], [dx, dy, dz]),
            _ => return Err(Refusal::Malformed),
        };
        let zero = self.konst(0)?;
        let sign = self.konst(SIGN)?;
        let magnitude = self.konst(MAGNITUDE)?;
        let mut negated = |value: Src| self.add(AddOp::Xor, value, sign);
        let [nx, ny, nz, ndx, ndy, ndz] = [
            negated(x)?,
            negated(y)?,
            negated(z)?,
            negated(dx)?,
            negated(dy)?,
            negated(dz)?,
        ];
        let ax = self.add(AddOp::And, x, magnitude)?;
        let ay = self.add(AddOp::And, y, magnitude)?;
        let az = self.add(AddOp::And, z, magnitude)?;
        let yes = Src::Imm(imm(1)?);
        let no = Src::Imm(imm(0)?);
        // `fcmp a, b` carries where `a <= b`: x is major where it is at least
        // y and z, y where it is at least z.
        self.flags(Op::Add(AddOp::FCmp), ay, Some(ax), Push::C)?;
        self.update(Op::Add(AddOp::FCmp), az, Some(ax), Update::AndC)?;
        let x_major = self.pick(yes, no)?;
        self.flags(Op::Add(AddOp::FCmp), az, Some(ay), Push::C)?;
        let y_major = self.pick(yes, no)?;
        // A component's positive face where it is at least zero.
        let mut positive = |value: Src| -> Result<Src, Refusal> {
            self.flags(Op::Add(AddOp::FCmp), zero, Some(value), Push::C)?;
            self.pick(yes, no)
        };
        let [x_pos, y_pos, z_pos] = [positive(x)?, positive(y)?, positive(z)?];
        // `when` where `test` holds one, else `otherwise`, word by word.
        let mut choose = |test: Src, when: [Src; 3], otherwise: [Src; 3]| {
            self.flags(Op::Mul(MulOp::Mov), test, None, Push::Z)?;
            Ok::<_, Refusal>([
                self.pick(otherwise[0], when[0])?,
                self.pick(otherwise[1], when[1])?,
                self.pick(otherwise[2], when[2])?,
            ])
        };
        // Each face's s, t and major components, as `on_face` signs them.
        let face_x = choose(x_pos, [nz, ny, x], [z, ny, nx])?;
        let rate_x = choose(x_pos, [ndz, ndy, dx], [dz, ndy, ndx])?;
        let face_y = choose(y_pos, [x, z, y], [x, nz, ny])?;
        let rate_y = choose(y_pos, [dx, dz, dy], [dx, ndz, ndy])?;
        let face_z = choose(z_pos, [x, ny, z], [nx, ny, nz])?;
        let rate_z = choose(z_pos, [dx, ndy, dz], [ndx, ndy, ndz])?;
        let minor_faces = choose(y_major, face_y, face_z)?;
        let minor_rates = choose(y_major, rate_y, rate_z)?;
        let [sc, tc, ma] = choose(x_major, face_x, minor_faces)?;
        let [dsc, dtc, dma] = choose(x_major, rate_x, minor_rates)?;
        let ma2 = self.fmul(ma, ma)?;
        let half = self.konst(0.5f32.to_bits())?;
        let mut out = ArrayVec::<Src, 3>::new();
        for (c, dc) in [(sc, dsc), (tc, dtc)] {
            let a = self.fmul(dc, ma)?;
            let b = self.fmul(c, dma)?;
            let difference = self.add(AddOp::FSub, a, b)?;
            let quotient = self.div(difference, ma2)?;
            let rate = self.fmul(half, quotient)?;
            // `fcmp 0, ma` goes negative where `ma` is positive.
            self.flags(Op::Add(AddOp::FCmp), zero, Some(ma), Push::N)?;
            let rate = self.pick(rate, zero)?;
            out.try_push(rate).map_err(|_| Refusal::Malformed)?;
        }
        Ok(out)
    }

    /// A gather: one channel of each texel of the footprint at the view's
    /// first level, or each texel's comparison, answered in the order the
    /// software device answers it — the TMU's raster order taken apart.
    fn gather(
        &mut self,
        image: &Image,
        (element, sampler): (u32, Option<u32>),
        into: &[u32],
    ) -> Result<(), Refusal> {
        let ImageOp::Gather { component, dref } = image.op else {
            return Err(Refusal::Malformed);
        };
        let shape = image.shape;
        if !matches!(shape.dim, ImageDim::D2 | ImageDim::Cube) {
            return Err(Refusal::Malformed);
        }
        let cube = shape.dim == ImageDim::Cube;
        let channel = match component {
            Some(reg) => self.constant(reg, 0).ok_or(Refusal::Malformed)? & 3,
            None => 0,
        };
        let axes = sample_axes(shape.dim);
        let (point, layer, _) = self.point(image, axes, false)?;
        let reference = if dref {
            let reg = image.operands.dref.ok_or(Refusal::Malformed)?;
            let value = self.src(reg, 0)?;
            Some(self.given_reference(image.binding, element, value)?)
        } else {
            None
        };
        let gathering = P2_OP.put(LOOKUP_OP)
            | P2_GATHER.put(1)
            | P2_COMPONENT.put(channel)
            | P2_AUTOLOD_OFF.put(1);
        let record = self.record(image.binding, element, sampled_record(dref))?;
        let sampler = self.sampler_record(image, sampler)?;
        let issue = if cube { Magic::Tmuscm } else { Magic::Tmus };
        let s = *point.first().ok_or(Refusal::Malformed)?;
        let mut base = ArrayVec::<(Magic, Src), 5>::new();
        let registers = [
            (Magic::Tmut, point.get(1).copied()),
            (Magic::Tmur, point.get(2).copied()),
            (Magic::Tmui, layer),
            (Magic::Tmudref, reference),
        ];
        for (register, value) in registers {
            if let Some(value) = value {
                base.try_push((register, value))
                    .map_err(|_| Refusal::Malformed)?;
            }
        }
        if let Some(four) = image.operands.offsets {
            // Each texel from a gather of its own offset: the first of its
            // footprint.
            for (k, &t) in each(asked(image)).zip(into) {
                let bits = self
                    .constant_offsets(four, 2 * k, 2)
                    .ok_or(Refusal::Malformed)?;
                let config = [
                    Uniform::Texture { record, words: 1 },
                    self.sampled_through(sampler, false),
                    Uniform::Constant(gathering | bits),
                ];
                self.issue(&Lookup {
                    config: &config,
                    data: &[],
                    coordinates: &base,
                    issue: (issue, s),
                    guard: None,
                    returns: 1,
                })?;
                self.pending.queue(t, None)?;
            }
            return Ok(());
        }
        let mut p2 = gathering;
        let mut coordinates = base.clone();
        if let Some(offset) = image.operands.offset {
            if let Some(bits) = self.constant_offsets(offset, 0, 2) {
                p2 |= bits;
            } else {
                let word = self.computed_offsets(offset)?;
                coordinates
                    .try_push((Magic::Tmuoff, word))
                    .map_err(|_| Refusal::Malformed)?;
            }
        }
        // The TMU returns (i0, j0), (i1, j0), (i0, j1), (i1, j1); the
        // software device answers (i0, j1), (i1, j1), (i1, j0), (i0, j0).
        let of = |raster: u32| {
            let mut texels = each(asked(image)).zip(into);
            texels.find_map(|(k, &t)| (k == raster).then_some(t))
        };
        let answers: Answers = [3, 2, 0, 1].map(of);
        let words = returned(&answers, image.halves);
        let config = [
            Uniform::Texture { record, words },
            self.sampled_through(sampler, image.halves),
            Uniform::Constant(p2),
        ];
        self.issue(&Lookup {
            config: &config,
            data: &[],
            coordinates: &coordinates,
            issue: (issue, s),
            guard: None,
            returns: words.count_ones(),
        })?;
        self.answered(&answers, image.halves)
    }

    /// A computed offset's word for `tmuoff`: each of its two components
    /// held to the offsets every device takes, four bits each.
    fn computed_offsets(&mut self, offset: Reg) -> Result<Src, Refusal> {
        let low = self.konst(TEXEL_OFFSETS.start().cast_unsigned())?;
        let high = self.konst(TEXEL_OFFSETS.end().cast_unsigned())?;
        let field = self.konst((1 << OFFSET_BITS) - 1)?;
        let mut packed = None;
        for axis in 0..2 {
            let value = self.src(offset, axis)?;
            let value = self.add(AddOp::Min, value, high)?;
            let value = self.add(AddOp::Max, value, low)?;
            let value = self.add(AddOp::And, value, field)?;
            packed = Some(match packed {
                None => value,
                Some(s) => {
                    let shift = self.konst(axis * OFFSET_BITS)?;
                    let t = self.add(AddOp::Shl, value, shift)?;
                    self.add(AddOp::Or, s, t)?
                }
            });
        }
        packed.ok_or(Refusal::Malformed)
    }

    /// A word of the view or texel buffer `element` names of binding
    /// `binding`, for each lane: zero where it names none.
    fn view_word(
        &mut self,
        binding: u32,
        (element, count): (Element, u32),
        field: ViewField,
    ) -> Result<Src, Refusal> {
        match element {
            Element::Known(e) if e < count => self.uniform(Uniform::View {
                binding,
                element: e,
                field,
            }),
            Element::Known(_) => Ok(Src::Imm(imm(0)?)),
            Element::Varying(element) => {
                if count > MAX_LADDER {
                    return Err(Refusal::Budget);
                }
                let mut word = Src::Imm(imm(0)?);
                for e in 0..count {
                    let value = self.uniform(Uniform::View {
                        binding,
                        element: e,
                        field,
                    })?;
                    let k = self.konst(e)?;
                    self.flags(Op::Add(AddOp::Xor), element, Some(k), Push::Z)?;
                    word = self.pick(value, word)?;
                }
                Ok(word)
            }
        }
    }

    /// The descriptor `handle`'s word 0 names, with its binding's count: each
    /// lane's where it varies.
    fn named(&mut self, binding: u32, handle: Reg) -> Result<(Element, u32), Refusal> {
        Ok((self.element(handle, 0)?, self.descriptors(binding)?))
    }

    /// A query answered from the stream: a view's size at a level, its
    /// levels or its samples.
    fn query(&mut self, image: &Image) -> Result<(), Refusal> {
        let shape = image.shape;
        let named = self.named(image.binding, image.handle)?;
        let mut fields = ArrayVec::<ViewField, 3>::new();
        let lod = match image.op {
            ImageOp::QuerySizeLod { lod } => Some(self.src(lod, 0)?),
            _ => None,
        };
        match image.op {
            ImageOp::QueryLevels => fields
                .try_push(ViewField::Levels)
                .map_err(|_| Refusal::Malformed)?,
            ImageOp::QuerySamples => fields
                .try_push(ViewField::Samples)
                .map_err(|_| Refusal::Malformed)?,
            _ => {
                let sizes = match shape.dim {
                    ImageDim::D1 | ImageDim::Buffer => 1,
                    ImageDim::D2 | ImageDim::Cube => 2,
                    ImageDim::D3 => 3,
                };
                for axis in 0..sizes {
                    fields
                        .try_push(size_field(axis))
                        .map_err(|_| Refusal::Malformed)?;
                }
                if shape.arrayed {
                    fields
                        .try_push(ViewField::Layers)
                        .map_err(|_| Refusal::Malformed)?;
                }
            }
        }
        let words = match image.op {
            ImageOp::QueryLevels | ImageOp::QuerySamples => 1,
            _ => u32::from(image.coords).max(1),
        };
        if u32::try_from(fields.len()).ok() != Some(words) {
            return Err(Refusal::Malformed);
        }
        // Past its levels, every word of a size is zero.
        let levels = match lod {
            Some(_) => Some(self.view_word(image.binding, named, ViewField::Levels)?),
            None => None,
        };
        for (k, &field) in (0u32..).zip(&fields) {
            let value = self.view_word(image.binding, named, field)?;
            let value = match (field, lod) {
                (ViewField::Width | ViewField::Height | ViewField::Depth, Some(lod)) => {
                    self.minified(value, lod)?
                }
                (ViewField::Layers, _) if shape.dim == ImageDim::Cube => {
                    // A view's layers are 16 bits' at most.
                    let faces = self.konst(6)?;
                    self.udivmod_narrow(value, faces)?.0
                }
                _ => value,
            };
            let value = match (lod, levels) {
                (Some(lod), Some(levels)) => {
                    self.flags(Op::Add(AddOp::Sub), lod, Some(levels), Push::C)?;
                    self.pick(value, Src::Imm(imm(0)?))?
                }
                _ => value,
            };
            let d = Self::dst(image.dst, k)?;
            self.mov(d, value, false)?;
        }
        Ok(())
    }

    /// A pointer to a texel of a storage image or texel buffer: its
    /// descriptor and the texel's byte in its image, as `layout` places it,
    /// past its object where the coordinate lies past the view.
    pub(super) fn texel_pointer(
        &mut self,
        dst: Reg,
        (binding, shape): (u32, ImageShape),
        handle: Reg,
        (coord, coords): (Reg, u8),
        sample: Reg,
    ) -> Result<(), Refusal> {
        if coords != texel_words(shape) {
            return Err(Refusal::Malformed);
        }
        // An atomic reaches a 32-bit texel alone; a utile of them is four by
        // four.
        match Packing::of(shape.format)? {
            Packing::Words(1) => {}
            _ => return Err(Refusal::Unsupported(Unsupported::Image)),
        }
        let named = self.named(binding, handle)?;
        let (spatial, layer_word) = texel_axes(shape);
        let zero = Src::Imm(imm(0)?);
        let mut at = [zero; 3];
        for (axis, slot) in (0u32..).zip(&mut at).take(spatial as usize) {
            *slot = self.src(coord, axis)?;
        }
        let layer = layer_word.map(|w| self.src(coord, w)).transpose()?;
        let sample = if shape.multisampled {
            Some(self.src(sample, 0)?)
        } else {
            None
        };
        let mut bounds = ArrayVec::<(Src, Src), 5>::new();
        for axis in 0..spatial {
            let size = self.view_word(binding, named, size_field(axis))?;
            bounds
                .try_push((at[axis as usize], size))
                .map_err(|_| Refusal::Malformed)?;
        }
        for (value, field) in [(layer, ViewField::Layers), (sample, ViewField::Samples)] {
            if let Some(value) = value {
                let bound = self.view_word(binding, named, field)?;
                bounds
                    .try_push((value, bound))
                    .map_err(|_| Refusal::Malformed)?;
            }
        }
        let valid = self.within_all(&bounds, None)?;
        let base = self.view_word(binding, named, ViewField::Base)?;
        let one = Src::Imm(imm(1)?);
        let two = Src::Imm(imm(2)?);
        let (mut x, mut y) = (at[0], at[1]);
        if let Some(s) = sample {
            let across = self.add(AddOp::And, s, one)?;
            let down = self.add(AddOp::Shr, s, one)?;
            let doubled = self.add(AddOp::Shl, x, one)?;
            x = self.add(AddOp::Add, doubled, across)?;
            let doubled = self.add(AddOp::Shl, y, one)?;
            y = self.add(AddOp::Add, doubled, down)?;
        }
        let within = match shape.dim {
            ImageDim::Buffer | ImageDim::D1 => self.add(AddOp::Shl, x, two)?,
            _ => self.utile_place(binding, named, (x, y))?,
        };
        let mut offset = self.add(AddOp::Add, within, base)?;
        if spatial > 2 {
            let slice = self.view_word(binding, named, ViewField::SliceBytes)?;
            let bytes = self.imul(at[2], slice)?;
            offset = self.add(AddOp::Add, offset, bytes)?;
        }
        if let Some(layer) = layer {
            let stride = self.view_word(binding, named, ViewField::LayerBytes)?;
            let bytes = self.imul(layer, stride)?;
            offset = self.add(AddOp::Add, offset, bytes)?;
        }
        self.zero_test(valid)?;
        let invalid = self.konst(INVALID)?;
        let offset = self.pick(invalid, offset)?;
        let element = self.src(handle, 0)?;
        self.mov(Self::dst(dst, 0)?, element, false)?;
        self.mov(Self::dst(dst, 1)?, offset, false)
    }

    /// The byte of 32-bit texel `(x, y)` within its slice of a level laid
    /// out in four-by-four utiles: its utile's index, as the view's utile
    /// steps spell it out, and its place within the utile.
    fn utile_place(
        &mut self,
        binding: u32,
        named: (Element, u32),
        (x, y): (Src, Src),
    ) -> Result<Src, Refusal> {
        let one = Src::Imm(imm(1)?);
        let two = Src::Imm(imm(2)?);
        let three = Src::Imm(imm(3)?);
        let ux = self.add(AddOp::Shr, x, two)?;
        let uy = self.add(AddOp::Shr, y, two)?;
        let step = |sel: &mut Self, step| sel.view_word(binding, named, ViewField::Utile(step));
        let right = step(self, UtileStep::Right)?;
        let down = step(self, UtileStep::Down)?;
        let block = step(self, UtileStep::Block)?;
        let column = step(self, UtileStep::Column)?;
        let row = step(self, UtileStep::Row)?;
        let swizzle = step(self, UtileStep::Swizzle)?;
        let odd_x = self.add(AddOp::And, ux, one)?;
        let odd_y = self.add(AddOp::And, uy, one)?;
        let pair = self.add(AddOp::Shr, ux, one)?;
        let pair = self.add(AddOp::And, pair, three)?;
        let three_k = self.konst(3)?;
        let run = self.add(AddOp::Shr, ux, three_k)?;
        let odd_run = self.add(AddOp::And, run, one)?;
        let rows = self.add(AddOp::Shr, uy, one)?;
        // A umul24 adds rtop, which a thread switch loses: each product sets
        // its own.
        let flip = self.imul(odd_run, swizzle)?;
        let rows = self.add(AddOp::Xor, rows, flip)?;
        let mut index = self.imul(odd_x, right)?;
        for (count, by) in [(odd_y, down), (pair, block), (run, column), (rows, row)] {
            let term = self.imul(count, by)?;
            index = self.add(AddOp::Add, index, term)?;
        }
        let six = self.konst(6)?;
        let utile = self.add(AddOp::Shl, index, six)?;
        // Within the utile: row y % 4 of four texels of four bytes.
        let in_row = self.add(AddOp::And, x, three)?;
        let in_row = self.add(AddOp::Shl, in_row, two)?;
        let row_of = self.add(AddOp::And, y, three)?;
        let four = self.konst(4)?;
        let row_of = self.add(AddOp::Shl, row_of, four)?;
        let inside = self.add(AddOp::Or, in_row, row_of)?;
        self.add(AddOp::Add, utile, inside)
    }

    /// The data words a texel `texel` of `components` words takes in
    /// `format`, as the software device encodes it: the channels it lacks
    /// zero.
    fn pack_texel(
        &mut self,
        texel: Reg,
        components: u8,
        format: ImageFormat,
    ) -> Result<ArrayVec<Src, 4>, Refusal> {
        let zero = Src::Imm(imm(0)?);
        let mut value = [zero; 4];
        for (k, slot) in (0u32..).zip(&mut value).take(usize::from(components)) {
            *slot = self.src(texel, k)?;
        }
        let mut words = ArrayVec::<Src, 4>::new();
        match Packing::of(format)? {
            Packing::Words(n) => {
                for &v in value.iter().take(n as usize) {
                    words.try_push(v).map_err(|_| Refusal::Malformed)?;
                }
            }
            Packing::Halves(n) => {
                for first in (0..n as usize).step_by(2) {
                    let second = value.get(first + 1).filter(|_| first + 1 < n as usize);
                    let low = *value.get(first).ok_or(Refusal::Malformed)?;
                    let word = self.halves(low, second.copied().unwrap_or(zero))?;
                    words.try_push(word).map_err(|_| Refusal::Malformed)?;
                }
            }
            Packing::Channels { n, bits, kind } => {
                let mut fields = ArrayVec::<Src, 4>::new();
                for &v in value.iter().take(n as usize) {
                    let field = self.channel(v, bits, kind)?;
                    fields.try_push(field).map_err(|_| Refusal::Malformed)?;
                }
                let per_word = 32 / bits;
                for chunk in fields.chunks(per_word as usize) {
                    let mut word = None;
                    for (k, &field) in (0u32..).zip(chunk) {
                        let shift = self.konst(k * bits)?;
                        let placed = self.add(AddOp::Shl, field, shift)?;
                        word = Some(match word {
                            None => placed,
                            Some(w) => self.add(AddOp::Or, w, placed)?,
                        });
                    }
                    words
                        .try_push(word.ok_or(Refusal::Malformed)?)
                        .map_err(|_| Refusal::Malformed)?;
                }
            }
            Packing::TenTenTenTwo { normalized } => {
                let mut word = None;
                for (k, &v) in (0u32..).zip(&value) {
                    let bits = if k == 3 { 2 } else { 10 };
                    let kind = if normalized { Kind::Unorm } else { Kind::Int };
                    let field = self.channel(v, bits, kind)?;
                    let shift = self.konst(k * 10)?;
                    let placed = self.add(AddOp::Shl, field, shift)?;
                    word = Some(match word {
                        None => placed,
                        Some(w) => self.add(AddOp::Or, w, placed)?,
                    });
                }
                words
                    .try_push(word.ok_or(Refusal::Malformed)?)
                    .map_err(|_| Refusal::Malformed)?;
            }
            Packing::ElevenElevenTen => {
                let mut word = None;
                for (k, (&v, mantissa)) in (0u32..).zip(value.iter().zip([6, 6, 5])) {
                    let field = self.small_float(v, mantissa)?;
                    let shift = self.konst(k * 11)?;
                    let placed = self.add(AddOp::Shl, field, shift)?;
                    word = Some(match word {
                        None => placed,
                        Some(w) => self.add(AddOp::Or, w, placed)?,
                    });
                }
                words
                    .try_push(word.ok_or(Refusal::Malformed)?)
                    .map_err(|_| Refusal::Malformed)?;
            }
        }
        Ok(words)
    }

    /// A channel of `bits` bits holding `value` as `kind`, its bits past
    /// the channel clear.
    fn channel(&mut self, value: Src, bits: u32, kind: Kind) -> Result<Src, Refusal> {
        let max = (1u32 << bits) - 1;
        let field = match kind {
            Kind::Int => value,
            #[allow(clippy::cast_precision_loss)] // at most 65535, exact
            Kind::Unorm => self.norm_component(value, false, max as f32)?,
            #[allow(clippy::cast_precision_loss)] // at most 32767, exact
            Kind::Snorm => self.norm_component(value, true, (max >> 1) as f32)?,
        };
        let mask = self.konst(max)?;
        self.add(AddOp::And, field, mask)
    }

    /// `value` as an unsigned float of a five-bit exponent and a
    /// `mantissa_bits`-bit mantissa, as `tairix_util::mathf::to_small_float`
    /// rounds it: to nearest even, a negative zero, a finite value past the
    /// largest the largest, infinity and `NaN` kept.
    fn small_float(&mut self, value: Src, mantissa_bits: u32) -> Result<Src, Refusal> {
        let one = Src::Imm(imm(1)?);
        let infinity = 0x1f << mantissa_bits;
        let largest = self.konst(infinity - 1)?;
        let exponent = self.konst(23)?;
        let exponent = self.add(AddOp::Shr, value, exponent)?;
        let normal_floor = self.konst(127 - 14)?;
        let drop = 23 - mantissa_bits;
        // The places a subnormal's significand drops: `drop` past the
        // normals', one more for each exponent below them.
        let below = self.add(AddOp::Sub, normal_floor, exponent)?;
        let below = self.add(AddOp::Max, below, Src::Imm(imm(0)?))?;
        let drop_k = self.konst(drop)?;
        let shift = self.add(AddOp::Add, below, drop_k)?;
        // Past 31 places nothing is kept; the shift reads five bits.
        let most = self.konst(31)?;
        let shift = self.add(AddOp::UMin, shift, most)?;
        let mantissa = self.konst(0x007f_ffff)?;
        let implicit = self.konst(0x0080_0000)?;
        let significand = self.add(AddOp::And, value, mantissa)?;
        let significand = self.add(AddOp::Or, significand, implicit)?;
        let kept = self.add(AddOp::Shr, significand, shift)?;
        let all = self.konst(u32::MAX)?;
        let low = self.add(AddOp::Shl, all, shift)?;
        let low = self.add1(AddOp::Not, low)?;
        let rest = self.add(AddOp::And, significand, low)?;
        let less = self.add(AddOp::Sub, shift, one)?;
        let halfway = self.add(AddOp::Shl, one, less)?;
        let odd = self.add(AddOp::And, kept, one)?;
        let tie_up = self.add(AddOp::Add, rest, odd)?;
        // Rounds up where rest + odd > halfway: halfway - (rest + odd) borrows.
        self.flags(Op::Add(AddOp::Sub), halfway, Some(tie_up), Push::C)?;
        let up = self.pick(one, Src::Imm(imm(0)?))?;
        let rounded = self.add(AddOp::Add, kept, up)?;
        // A normal's encoding: the exponent rebiased above the mantissa, the
        // rounded significand's implicit bit carrying into it.
        let rebias = self.konst(127 - 15)?;
        let biased = self.add(AddOp::Sub, exponent, rebias)?;
        let place = self.konst(mantissa_bits)?;
        let biased = self.add(AddOp::Shl, biased, place)?;
        let normal = self.add(AddOp::Add, biased, rounded)?;
        let implicit_small = self.konst(1 << mantissa_bits)?;
        let normal = self.add(AddOp::Sub, normal, implicit_small)?;
        self.flags(Op::Add(AddOp::Sub), exponent, Some(normal_floor), Push::C)?;
        let encoded = self.pick(rounded, normal)?;
        let encoded = self.add(AddOp::UMin, encoded, largest)?;
        // Below the least subnormal, nothing; at 2^16 or past, the largest.
        let floor = self.konst(127 - 15 - mantissa_bits)?;
        self.flags(Op::Add(AddOp::Sub), exponent, Some(floor), Push::C)?;
        let encoded = self.pick(Src::Imm(imm(0)?), encoded)?;
        let ceiling = self.konst(127 + 16)?;
        self.flags(Op::Add(AddOp::Sub), exponent, Some(ceiling), Push::C)?;
        let encoded = self.pick(encoded, largest)?;
        // A negative, its sign's exponent field past every positive's, is
        // zero; so is zero itself.
        let sign_bit = self.konst(SIGN)?;
        self.flags(Op::Add(AddOp::Sub), value, Some(sign_bit), Push::C)?;
        let encoded = self.pick(encoded, Src::Imm(imm(0)?))?;
        // Infinity, and a NaN quiet below it.
        let inf = self.konst(INFINITY)?;
        self.flags(Op::Add(AddOp::Xor), value, Some(inf), Push::Z)?;
        let inf_small = self.konst(infinity)?;
        let encoded = self.pick(inf_small, encoded)?;
        let magnitude = self.konst(MAGNITUDE)?;
        let abs = self.add(AddOp::And, value, magnitude)?;
        self.flags(Op::Add(AddOp::Sub), inf, Some(abs), Push::C)?;
        let nan = self.konst(infinity | 1)?;
        self.pick(nan, encoded)
    }
}
