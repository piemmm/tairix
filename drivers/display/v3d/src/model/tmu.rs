//! The model's TMU (`plans/GPU.md` GP9.7 decision 13): a lookup's
//! configuration words and coordinates, the write that issues it, the texture
//! and sampler states it reads, its texels where [`Chain`] lays them, decoded
//! as each type holds them and sampled at the level its quad's coordinates or
//! its own word give, compared and gathered by `tairix_gpu`'s [`addressing`]
//! rules, or written, and the words it returns.
//!
//! What each word holds is Mesa's reading of the 4.2 (MIT). Where that reading
//! is silent the model faults rather than guess, and it filters exactly where
//! the hardware works in fixed point: a Pi says how far apart the two lie.

use core::mem::variant_count;

use tairix_colour::srgb_to_linear;
use tairix_gpu::addressing::{
    cube_face, cube_texel, face_derivatives, layer, level_of_detail, levels, texel_index, wrap,
    Footprint, Levels,
};
use tairix_gpu::{AddressMode, CompareOp, Extent3d, ImageDimension};
use tairix_inline::ArrayVec;
use tairix_util::mathf::{self, from_half, from_shared_exponent, from_small_float, single};

use super::{quads, Fault, Lanes, Reach, N};
use crate::cl::MemoryFormat;
use crate::layout::{Chain, TexelBytes};
use crate::texture::{
    Border, SamplerState, Swizzle, TextureState, TextureType, Wrap, DEPTH24_SHIFT, LOOKUP_OP,
    OFFSET_BITS, P0_RETURNED, P1_FLAGS, P1_PER_PIXEL, P1_UNNORMALIZED, P1_WORDS32, P2_AUTOLOD_OFF,
    P2_COMPONENT, P2_GATHER, P2_LEVEL_QUERY, P2_OFFSETS, P2_OP,
};

/// A register a lookup's coordinates and parameters are written to before
/// the write that issues it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum Coordinate {
    /// `t`.
    T,
    /// `r`.
    R,
    /// The array index.
    I,
    /// The level a sample or fetch reads, or what moves the one a sample's
    /// quad gives it.
    B,
    /// The depth reference.
    Dref,
    /// Each lane's own offsets.
    Offsets,
}

/// The write that issues a lookup, its `s` coordinate.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum Issue {
    /// `tmus`: a sample at the level its quad's coordinates give, that
    /// level's query, or a gather.
    Regular,
    /// `tmuslod`: a sample at the level `tmub` holds.
    Level,
    /// `tmuscm`: a cube's sample, at either, its level's query or its gather.
    Cube,
    /// `tmusf`: a fetch, or a texel written.
    Fetch,
}

/// A word some of a batch's lanes wrote to the TMU.
#[derive(Copy, Clone, Debug)]
pub(super) struct Written {
    /// Each lane's word.
    pub(super) values: Lanes,
    /// The lanes that wrote it.
    pub(super) lanes: [bool; N],
}

impl Written {
    /// Lane `lane`'s word, where it wrote one.
    pub(super) fn lane(&self, lane: usize) -> Option<u32> {
        self.lanes[lane].then_some(self.values[lane])
    }
}

/// The most data words one access writes: a sixteen-byte texel, or a general
/// access's four.
pub(super) const MAX_DATA: usize = 4;

/// What a thread has written toward the TMU access it has yet to issue.
#[derive(Debug, Default)]
pub(super) struct Pending {
    config: ArrayVec<u32, 3>,
    coordinates: [Option<Written>; variant_count::<Coordinate>()],
    data: ArrayVec<Written, MAX_DATA>,
}

impl Pending {
    /// A configuration word, `None` past the three a lookup takes.
    pub(super) fn configure(&mut self, word: u32) -> Option<()> {
        self.config.try_push(word).ok()
    }

    /// A coordinate register written, `None` where it already was.
    pub(super) fn write(&mut self, register: Coordinate, written: Written) -> Option<()> {
        let slot = &mut self.coordinates[register as usize];
        if slot.is_some() {
            return None;
        }
        *slot = Some(written);
        Some(())
    }

    /// A data word, `None` past the most an access takes.
    pub(super) fn datum(&mut self, written: Written) -> Option<()> {
        self.data.try_push(written).ok()
    }

    /// The writes waiting in the TMU's input queue.
    pub(super) fn queued(&self) -> usize {
        self.coordinates.iter().flatten().count() + self.data.len()
    }

    /// Whether nothing is written.
    pub(super) fn is_empty(&self) -> bool {
        self.config.is_empty() && self.queued() == 0
    }

    /// The data a general access stores, `None` where a lookup's
    /// configuration or coordinates are written beside it.
    pub(super) fn general(self) -> Option<ArrayVec<Written, MAX_DATA>> {
        (self.config.is_empty() && self.coordinates.iter().all(Option::is_none))
            .then_some(self.data)
    }

    fn coordinate(&self, register: Coordinate) -> Option<&Written> {
        self.coordinates[register as usize].as_ref()
    }
}

/// The bits of P2 no lookup the model runs sets: eight-bit offsets, a
/// sample's number, derivatives and the pad above a level's query.
const P2_UNMODELLED: u32 = 0xfe00_001d;

/// What P1 and P2 hold where a lookup writes neither: the per-pixel mask,
/// no sampler, 16-bit returns, and a lookup of no offsets.
const P1_DEFAULT: u32 = P1_PER_PIXEL.mask();
const P2_DEFAULT: u32 = P2_OP.put(LOOKUP_OP);

/// The configuration of one lookup, as its three words hold it.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a bit of a configuration word the TMU reads apart"
)]
struct Config {
    state: u32,
    returned: u32,
    sampler: u32,
    per_pixel: bool,
    unnormalized: bool,
    words32: bool,
    autolod_off: bool,
    gather: Option<usize>,
    offsets: [i64; 3],
    /// Whether it answers the level a sample would read, not a sample.
    query: bool,
}

impl Config {
    /// The configuration `words` hold, `None` for a bit no lookup the model
    /// runs sets.
    fn of(words: &[u32]) -> Option<Self> {
        let (p0, p1, p2) = match *words {
            [p0] => (p0, P1_DEFAULT, P2_DEFAULT),
            [p0, p1] => (p0, p1, P2_DEFAULT),
            [p0, p1, p2] => (p0, p1, p2),
            _ => return None,
        };
        if p2 & P2_UNMODELLED != 0 || P2_OP.get(p2) != LOOKUP_OP {
            return None;
        }
        let gather = P2_GATHER.get(p2) != 0;
        if !gather && P2_COMPONENT.get(p2) != 0 {
            return None;
        }
        Some(Self {
            state: p0 & !P0_RETURNED.mask(),
            returned: P0_RETURNED.get(p0),
            sampler: p1 & !P1_FLAGS,
            per_pixel: P1_PER_PIXEL.get(p1) != 0,
            unnormalized: P1_UNNORMALIZED.get(p1) != 0,
            words32: P1_WORDS32.get(p1) != 0,
            autolod_off: P2_AUTOLOD_OFF.get(p2) != 0,
            gather: gather.then(|| P2_COMPONENT.get(p2) as usize),
            offsets: P2_OFFSETS.map(|field| signed4(field.get(p2))),
            query: P2_LEVEL_QUERY.get(p2) != 0,
        })
    }
}

/// A four-bit two's complement field's value.
fn signed4(bits: u32) -> i64 {
    i64::from(((bits << 28).cast_signed()) >> 28)
}

/// The words at `address` and after.
fn words<const W: usize, M: Reach>(memory: &mut M, address: u32) -> Option<[u32; W]> {
    let mut out = [0; W];
    for (k, slot) in (0u32..).zip(&mut out) {
        *slot = memory.load(address.checked_add(4 * k)?)?;
    }
    Some(out)
}

/// How a texture type's channels decode.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Form {
    /// Unsigned normalised, of a width.
    Unorm(u32),
    /// Signed normalised.
    Snorm(u32),
    /// Unsigned integer.
    Uint(u32),
    /// Signed integer.
    Sint(u32),
    /// Halves.
    Half,
    /// Singles.
    Single,
    /// Three 10-bit and one 2-bit unsigned normalised channel.
    Rgb10A2,
    /// Their integers.
    Rgb10A2Uint,
    /// Two 11-bit and one 10-bit unsigned float.
    SmallFloats,
    /// Nine-bit mantissas sharing an exponent.
    SharedExponent,
    /// A depth as the depth types read it, of a width above low bits
    /// ignored.
    Depth { width: u32, low: u32 },
}

impl Form {
    const fn is_integer(self) -> bool {
        matches!(self, Self::Uint(_) | Self::Sint(_) | Self::Rgb10A2Uint)
    }
}

/// A texture type's channels and how they decode.
const fn form(ty: TextureType) -> (usize, Form) {
    use Form::{Half, Single, Sint, Snorm, Uint, Unorm};
    use TextureType as T;
    match ty {
        T::R8 => (1, Unorm(8)),
        T::R8Snorm => (1, Snorm(8)),
        T::Rg8 => (2, Unorm(8)),
        T::Rg8Snorm => (2, Snorm(8)),
        T::Rgba8 => (4, Unorm(8)),
        T::Rgba8Snorm => (4, Snorm(8)),
        T::Rgb10A2 => (4, Form::Rgb10A2),
        T::R16 => (1, Unorm(16)),
        T::DepthComp16 => (1, Form::Depth { width: 16, low: 0 }),
        T::R16Snorm => (1, Snorm(16)),
        T::Rg16 => (2, Unorm(16)),
        T::Rg16Snorm => (2, Snorm(16)),
        T::Rgba16 => (4, Unorm(16)),
        T::Rgba16Snorm => (4, Snorm(16)),
        T::R16F => (1, Half),
        T::Rg16F => (2, Half),
        T::Rgba16F => (4, Half),
        T::R11fG11fB10f => (3, Form::SmallFloats),
        T::Rgb9E5 => (3, Form::SharedExponent),
        T::DepthComp32F | T::R32F => (1, Single),
        T::Depth24X8 => (
            1,
            Form::Depth {
                width: 24,
                low: DEPTH24_SHIFT,
            },
        ),
        T::Rg32F => (2, Single),
        T::Rgba32F => (4, Single),
        T::R8I => (1, Sint(8)),
        T::R8Ui => (1, Uint(8)),
        T::Rg8I => (2, Sint(8)),
        T::Rg8Ui => (2, Uint(8)),
        T::Rgba8I => (4, Sint(8)),
        T::Rgba8Ui => (4, Uint(8)),
        T::R16I => (1, Sint(16)),
        T::R16Ui => (1, Uint(16)),
        T::Rg16I => (2, Sint(16)),
        T::Rg16Ui => (2, Uint(16)),
        T::Rgba16I => (4, Sint(16)),
        T::Rgba16Ui => (4, Uint(16)),
        T::R32I => (1, Sint(32)),
        T::R32Ui => (1, Uint(32)),
        T::Rg32I => (2, Sint(32)),
        T::Rg32Ui => (2, Uint(32)),
        T::Rgba32I => (4, Sint(32)),
        T::Rgba32Ui => (4, Uint(32)),
        T::Rgb10A2Ui => (4, Form::Rgb10A2Uint),
    }
}

/// Whether a type is a fixed-point depth, whose comparison of a reference
/// outside `0..=1` no 4.2 has been measured making.
const fn normalized_depth(ty: TextureType) -> bool {
    matches!(ty, TextureType::DepthComp16 | TextureType::Depth24X8)
}

/// A texel's channels before its swizzle: singles, or integers.
#[derive(Copy, Clone, Debug, PartialEq)]
enum Value {
    Float([f32; 4]),
    Int([u32; 4]),
}

/// `stored` of `max` as a single, rounded once.
fn unorm(stored: u32, max: u32) -> f32 {
    single(f64::from(stored) / f64::from(max))
}

/// A depth of `width` bits as the depth types read it: its bits at the top of
/// 24, over 2^24 — a V3D 4.2 reads a 16-bit 59102 as 59102 / 65536.
fn depth(stored: u32, width: u32) -> f32 {
    single(f64::from(stored) / f64::from(1u32 << width))
}

/// The two's complement `stored` of a `width`-bit channel, as a single of
/// `-1..=1`.
fn snorm(stored: u32, width: u32) -> f32 {
    let shift = 32 - width;
    let value = ((stored << shift).cast_signed()) >> shift;
    let quotient = single(f64::from(value) / f64::from((1u32 << (width - 1)) - 1));
    if quotient < -1.0 {
        -1.0
    } else {
        quotient
    }
}

/// The texel `raw` of a type of `form`'s `channels`, its colour sRGB-encoded
/// where `srgb`.
fn decode(form: Form, channels: usize, raw: [u32; 4], srgb: bool) -> Value {
    let field = |channel: usize, width: u32| {
        let at = u32::try_from(channel).unwrap_or(0) * width;
        let word = raw[(at / 32) as usize] >> (at % 32);
        if width == 32 {
            word
        } else {
            word & ((1 << width) - 1)
        }
    };
    let each = |read: &dyn Fn(usize) -> f32| -> [f32; 4] {
        core::array::from_fn(|c| if c < channels { read(c) } else { 0.0 })
    };
    match form {
        Form::Unorm(width) => Value::Float(each(&|c| {
            if srgb && c < 3 {
                single(srgb_to_linear(f64::from(field(c, width)) / 255.0))
            } else {
                unorm(field(c, width), (1 << width) - 1)
            }
        })),
        Form::Snorm(width) => Value::Float(each(&|c| snorm(field(c, width), width))),
        Form::Half => Value::Float(each(&|c| {
            from_half(u16::try_from(field(c, 16)).unwrap_or(0))
        })),
        Form::Single => Value::Float(each(&|c| f32::from_bits(field(c, 32)))),
        Form::Rgb10A2 => Value::Float(each(&|c| {
            if c < 3 {
                unorm(field(c, 10), 1023)
            } else {
                unorm(raw[0] >> 30, 3)
            }
        })),
        Form::SmallFloats => Value::Float([
            from_small_float(raw[0] & 0x7ff, 6),
            from_small_float((raw[0] >> 11) & 0x7ff, 6),
            from_small_float(raw[0] >> 22, 5),
            0.0,
        ]),
        Form::SharedExponent => {
            let [r, g, b] = from_shared_exponent(raw[0]);
            Value::Float([r, g, b, 0.0])
        }
        Form::Depth { width, low } => Value::Float([
            depth((raw[0] >> low) & ((1 << width) - 1), width),
            0.0,
            0.0,
            0.0,
        ]),
        Form::Uint(width) => Value::Int(core::array::from_fn(|c| {
            if c < channels {
                field(c, width)
            } else {
                0
            }
        })),
        Form::Sint(width) => Value::Int(core::array::from_fn(|c| {
            if c < channels {
                let shift = 32 - width;
                (((field(c, width) << shift).cast_signed()) >> shift).cast_unsigned()
            } else {
                0
            }
        })),
        Form::Rgb10A2Uint => Value::Int([
            raw[0] & 0x3ff,
            (raw[0] >> 10) & 0x3ff,
            (raw[0] >> 20) & 0x3ff,
            raw[0] >> 30,
        ]),
    }
}

/// The colour a border wrap reads, in the type's channels before the
/// swizzle.
fn border(border: Border, integer: bool) -> Value {
    let lit = match border {
        Border::Zero => [false; 4],
        Border::OpaqueBlack => [false, false, false, true],
        Border::One => [true; 4],
    };
    if integer {
        Value::Int(lit.map(u32::from))
    } else {
        Value::Float(lit.map(|on| if on { 1.0 } else { 0.0 }))
    }
}

/// The words a texel returns, through `swizzle`.
fn swizzled(value: Value, swizzle: [Swizzle; 4]) -> [u32; 4] {
    swizzle.map(|from| {
        let channel = match from {
            Swizzle::Zero | Swizzle::One => None,
            Swizzle::Red => Some(0),
            Swizzle::Green => Some(1),
            Swizzle::Blue => Some(2),
            Swizzle::Alpha => Some(3),
        };
        match (value, channel) {
            (Value::Float(v), Some(c)) => v[c].to_bits(),
            (Value::Int(v), Some(c)) => v[c],
            (Value::Float(_), None) => u32::from(from == Swizzle::One) * 1.0f32.to_bits(),
            (Value::Int(_), None) => u32::from(from == Swizzle::One),
        }
    })
}

/// A lookup's shape, by the coordinates it is given.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Shape {
    Row,
    Plane,
    Volume,
    Cube,
}

impl Shape {
    /// The axes within a layer.
    const fn axes(self) -> usize {
        match self {
            Self::Row => 1,
            Self::Plane | Self::Cube => 2,
            Self::Volume => 3,
        }
    }
}

/// An address mode as a wrap code names it.
const fn mode(wrap: Wrap) -> AddressMode {
    match wrap {
        Wrap::Repeat => AddressMode::Repeat,
        Wrap::Clamp => AddressMode::ClampToEdge,
        Wrap::Mirror => AddressMode::MirroredRepeat,
        Wrap::Border => AddressMode::ClampToBorder,
        Wrap::MirrorOnce => AddressMode::MirrorClampToEdge,
    }
}

/// A texture as a lookup reads it: its state, the chain its levels lie in,
/// and how its type decodes.
struct Bound {
    state: TextureState,
    chain: Chain,
    channels: usize,
    form: Form,
    texel: TexelBytes,
}

impl Bound {
    /// The texture `state` describes, read as a lookup of `shape` reads it,
    /// a row's width its fetch's where `fetch`; `None` where its levels lie
    /// other than where the driver lays them, or its swizzle or sRGB names
    /// what the type does not hold.
    fn new(state: TextureState, shape: Shape, fetch: bool) -> Option<Self> {
        let ty = state.texture.ty;
        let (channels, form) = form(ty);
        let texel = ty.texel_bytes();
        let held = |swizzle: Swizzle| match swizzle {
            Swizzle::Zero | Swizzle::One | Swizzle::Red => true,
            Swizzle::Green => channels > 1,
            Swizzle::Blue => channels > 2,
            Swizzle::Alpha => channels > 3,
        };
        if !state.texture.swizzle.iter().all(|&s| held(s))
            || (state.srgb && ty != TextureType::Rgba8)
            || state.base_level > state.max_level
            || state.depth == 0
        {
            return None;
        }
        let (dimension, extent) = match shape {
            Shape::Row => {
                let width = if fetch {
                    state.row_texels()
                } else if state.height == 0 {
                    state.width
                } else {
                    return None;
                };
                (ImageDimension::D1, extent(width, 1, 1))
            }
            Shape::Plane | Shape::Cube => {
                (ImageDimension::D2, extent(state.width, state.height, 1))
            }
            Shape::Volume => (
                ImageDimension::D3,
                extent(state.width, state.height, state.depth),
            ),
        };
        let chain = Chain::new(
            texel,
            dimension,
            extent,
            state.max_level + 1,
            state.uif.is_some(),
        )?;
        let first = chain.levels().first()?;
        let uif = matches!(first.tiling, MemoryFormat::Uif | MemoryFormat::UifXor);
        let agrees = match state.uif {
            Some(held) => {
                uif && held.xor == (first.tiling == MemoryFormat::UifXor)
                    && held.pad == first.column_pad
            }
            None => !uif,
        };
        let stepped = shape != Shape::Volume || u64::from(state.array_stride) == first.slice_bytes;
        let square = shape != Shape::Cube || state.width == state.height;
        (agrees && stepped && square).then_some(Self {
            state,
            chain,
            channels,
            form,
            texel,
        })
    }

    /// Level `level` past the first's texels along each axis.
    fn size(&self, level: u32) -> Option<[u32; 3]> {
        let laid = self.chain.levels().get(level as usize)?;
        Some([laid.width, laid.height, laid.depth])
    }

    /// The address of texel `at` of level `level` of layer `layer`; `None`
    /// past the level.
    fn address(&self, level: u32, layer: u32, at: [u32; 3]) -> Option<u32> {
        let levels = self.chain.levels();
        let first = levels.first()?;
        let laid = levels.get(level as usize)?;
        let within = laid.texel_offset(self.texel, at)?;
        let start = u64::from(self.state.base)
            + u64::from(layer) * u64::from(self.state.array_stride)
            + laid.offset
            + within;
        u32::try_from(start.checked_sub(first.offset)?).ok()
    }

    /// The words of the texel at `address`.
    fn raw<M: Reach>(&self, memory: &mut M, address: u32) -> Option<[u32; 4]> {
        let bytes = self.texel.get();
        let mut raw = [0; 4];
        if bytes < 4 {
            let mut texel = [0; 4];
            memory.load_bytes(address, &mut texel[..bytes as usize])?;
            raw[0] = u32::from_le_bytes(texel);
        } else {
            for (k, slot) in (0u32..).zip(&mut raw).take((bytes / 4) as usize) {
                *slot = memory.load(address.checked_add(4 * k)?)?;
            }
        }
        Some(raw)
    }

    /// The texel at `at` of level `level` of layer `layer`, decoded.
    fn texel<M: Reach>(
        &self,
        memory: &mut M,
        level: u32,
        layer: u32,
        at: [u32; 3],
    ) -> Option<Value> {
        let address = self.address(level, layer, at)?;
        let raw = self.raw(memory, address)?;
        Some(decode(self.form, self.channels, raw, self.state.srgb))
    }
}

const fn extent(width: u32, height: u32, depth: u32) -> Extent3d {
    Extent3d {
        width,
        height,
        depth,
    }
}

/// A lane's words in the registers a lookup was given.
#[derive(Copy, Clone)]
struct Given {
    s: u32,
    t: u32,
    r: u32,
    i: u32,
    b: Option<u32>,
    dref: Option<u32>,
    offsets: Option<u32>,
}

/// Why a lane's lookup cannot run: what it reaches is not memory, or it is
/// something the model holds undefined.
enum Stop {
    Memory,
    Undefined,
}

impl Given {
    /// Its `s`, `t` and `r`.
    fn point(&self) -> [f64; 3] {
        [self.s, self.t, self.r].map(|word| f64::from(f32::from_bits(word)))
    }
}

/// What a lane's sample covers, what moves its level, and what its
/// coordinates change by along a row and down a column of its quad.
struct Covers {
    footprint: Footprint,
    bias: f64,
    rates: [[f64; 3]; 2],
}

impl Stop {
    const fn at(self, ip: usize) -> Fault {
        match self {
            Self::Memory => Fault::Memory(ip),
            Self::Undefined => Fault::Lookup(ip),
        }
    }
}

/// One lookup: its configuration, texture, sampler and shape.
struct Lookup {
    config: Config,
    bound: Bound,
    sampler: Option<SamplerState>,
    shape: Shape,
    arrayed: bool,
}

impl Lookup {
    /// The offsets `given` names, each within the lookup's axes.
    fn offsets(&self, given: &Given) -> Result<[i64; 3], Stop> {
        let offsets = match given.offsets {
            Some(word) if word >> (3 * OFFSET_BITS) == 0 => [0, 1, 2]
                .map(|axis| signed4((word >> (axis * OFFSET_BITS)) & ((1 << OFFSET_BITS) - 1))),
            Some(_) => return Err(Stop::Undefined),
            None => self.config.offsets,
        };
        if offsets[self.shape.axes()..].iter().any(|&o| o != 0) {
            return Err(Stop::Undefined);
        }
        Ok(offsets)
    }

    /// A fetch: the texel an integer coordinate names, at the level `tmub`
    /// names past the first seen.
    fn fetch<M: Reach>(&self, memory: &mut M, given: &Given) -> Result<[u32; 4], Stop> {
        let level = self.fetch_level(given)?;
        let (layer, at) = self.texel_at(given, level, self.offsets(given)?)?;
        let value = self
            .bound
            .texel(memory, level, layer, at)
            .ok_or(Stop::Memory)?;
        Ok(swizzled(value, self.bound.state.texture.swizzle))
    }

    /// The absolute level a fetch or write reads: the view's first, past it
    /// by `tmub` where given.
    fn fetch_level(&self, given: &Given) -> Result<u32, Stop> {
        let state = &self.bound.state;
        let past = given.b.map_or(0, u32::cast_signed);
        let level = i64::from(state.base_level) + i64::from(past);
        u32::try_from(level)
            .ok()
            .filter(|&level| level <= state.max_level)
            .ok_or(Stop::Undefined)
    }

    /// The layer and texel an integer coordinate shifted by `offsets` names at
    /// absolute level `level`, each within the texture.
    fn texel_at(
        &self,
        given: &Given,
        level: u32,
        offsets: [i64; 3],
    ) -> Result<(u32, [u32; 3]), Stop> {
        let size = self.bound.size(level).ok_or(Stop::Undefined)?;
        let words = [given.s, given.t, given.r];
        let mut at = [0u32; 3];
        for (axis, slot) in at.iter_mut().enumerate().take(self.shape.axes()) {
            let index = i64::from(words[axis].cast_signed()) + offsets[axis];
            *slot = u32::try_from(index)
                .ok()
                .filter(|&index| index < size[axis])
                .ok_or(Stop::Undefined)?;
        }
        let layer = if self.arrayed { given.i } else { 0 };
        if layer >= self.bound.state.depth || (self.shape == Shape::Volume && layer != 0) {
            return Err(Stop::Undefined);
        }
        Ok((layer, at))
    }

    /// A texel of `data` written at the coordinate `given` names.
    fn write<M: Reach>(&self, memory: &mut M, given: &Given, data: &[u32]) -> Result<(), Stop> {
        let level = self.fetch_level(given)?;
        let (layer, at) = self.texel_at(given, level, [0; 3])?;
        let address = self
            .bound
            .address(level, layer, at)
            .ok_or(Stop::Undefined)?;
        let bytes = self.bound.texel.get();
        if bytes < 4 {
            let texel = data.first().ok_or(Stop::Memory)?.to_le_bytes();
            return memory
                .store_bytes(address, &texel[..bytes as usize])
                .ok_or(Stop::Memory);
        }
        for (k, &value) in (0u32..).zip(data) {
            let at = address.checked_add(4 * k).ok_or(Stop::Memory)?;
            memory.store(at, value).ok_or(Stop::Memory)?;
        }
        Ok(())
    }

    /// The comparison a sample makes, and its reference, where it is given
    /// one: the sampler's, of a depth; `Undefined` for a reference without a
    /// depth to compare, a comparison without a reference, or a fixed-point
    /// depth's reference outside `0..=1`, which a program holds there
    /// itself.
    fn compare(
        &self,
        sampler: &SamplerState,
        given: &Given,
    ) -> Result<Option<(CompareOp, f64)>, Stop> {
        let ty = self.bound.state.texture.ty;
        let depth = matches!(
            ty,
            TextureType::DepthComp16 | TextureType::DepthComp32F | TextureType::Depth24X8
        );
        match given.dref {
            Some(bits) if depth => {
                let reference = f64::from(f32::from_bits(bits));
                if normalized_depth(ty) && !(0.0..=1.0).contains(&reference) {
                    return Err(Stop::Undefined);
                }
                Ok(Some((sampler.compare, reference)))
            }
            None if sampler.compare == CompareOp::Never => Ok(None),
            _ => Err(Stop::Undefined),
        }
    }

    /// A tap: the texel at `at`, or the border where a wrap left none,
    /// compared where a reference is given.
    fn tap<M: Reach>(
        &self,
        memory: &mut M,
        (sampler, compare): (&SamplerState, Option<(CompareOp, f64)>),
        (level, layer): (u32, u32),
        at: [Option<u32>; 3],
    ) -> Result<Value, Stop> {
        let value = match at {
            [Some(x), Some(y), Some(z)] => self
                .bound
                .texel(memory, level, layer, [x, y, z])
                .ok_or(Stop::Memory)?,
            _ => border(sampler.border, self.bound.form.is_integer()),
        };
        Ok(match (compare, value) {
            // A depth is compared as its type reads it, as a 4.2 compares a
            // 16-bit 59102 as 59102 / 65536.
            (Some((op, reference)), Value::Float(v)) => {
                let pass = op.passes(reference, f64::from(v[0]));
                Value::Float([if pass { 1.0 } else { 0.0 }, 0.0, 0.0, 1.0])
            }
            (Some(_), Value::Int(_)) => return Err(Stop::Undefined),
            (None, value) => value,
        })
    }

    /// Whether each lane's level is the one its quad's coordinates give it.
    fn implicit(&self, issue: Issue) -> bool {
        matches!(issue, Issue::Regular | Issue::Cube) && !self.config.autolod_off
    }

    /// What lane `lane`'s sample covers, by the level `tmub` gives it or, where
    /// `implicit`, by what its quad's `lanes` were given.
    fn covers(
        &self,
        lanes: &[Option<Given>; N],
        lane: usize,
        implicit: bool,
    ) -> Result<Covers, Stop> {
        let held = |lane: usize| lanes[lane].as_ref().ok_or(Stop::Undefined);
        let given = held(lane)?;
        let b = given.b.map(|word| f64::from(f32::from_bits(word)));
        if !implicit {
            return Ok(Covers {
                footprint: Footprint::at(b.ok_or(Stop::Undefined)?),
                bias: 0.0,
                rates: [[0.0; 3]; 2],
            });
        }
        let across = |step: usize| -> Result<[f64; 3], Stop> {
            let (from, to) = (held(lane & !step)?.point(), held(lane | step)?.point());
            Ok(core::array::from_fn(|axis| to[axis] - from[axis]))
        };
        let rates = [across(1)?, across(2)?];
        let within = rates.map(|rates| {
            if self.shape == Shape::Cube {
                let [s, t] = face_derivatives(given.point(), rates);
                [s, t, 0.0]
            } else {
                rates
            }
        });
        let sampler = self.sampler.as_ref().ok_or(Stop::Undefined)?;
        let first = self
            .bound
            .size(self.bound.state.base_level)
            .ok_or(Stop::Undefined)?;
        Ok(Covers {
            footprint: Footprint::of(within, first, sampler.probes()),
            bias: b.unwrap_or(0.0),
            rates,
        })
    }

    /// The level of detail of what a lane `covers`, before and after it is
    /// held to the sampler's range: none for unnormalised coordinates.
    fn lambda(&self, covers: &Covers) -> Result<(f64, f64), Stop> {
        // Coordinates counting texels read one level, as `lib/gpu` binds
        // them, whose level of detail picks nothing: its two filters agree.
        if self.config.unnormalized {
            let state = &self.bound.state;
            return if state.base_level == state.max_level {
                Ok((0.0, 0.0))
            } else {
                Err(Stop::Undefined)
            };
        }
        let sampler = self.sampler.as_ref().ok_or(Stop::Undefined)?;
        if sampler.min_lod > sampler.max_lod {
            return Err(Stop::Undefined);
        }
        Ok(level_of_detail(
            covers.footprint.level,
            f64::from(sampler.bias) + covers.bias,
            [sampler.min_lod, sampler.max_lod],
        ))
    }

    /// The levels past the first seen a sample of level of detail `lambda`
    /// reads.
    fn levels(&self, lambda: f64) -> Result<Levels, Stop> {
        let sampler = self.sampler.as_ref().ok_or(Stop::Undefined)?;
        let state = &self.bound.state;
        let linear = !sampler.mip_nearest && !self.config.unnormalized;
        let seen = state.max_level - state.base_level + 1;
        Ok(levels(lambda, seen, linear))
    }

    /// The level a sample of what a lane `covers` would read, then the level
    /// of detail that chose it.
    fn query(&self, covers: &Covers) -> Result<[u32; 4], Stop> {
        let (raw, lambda) = self.lambda(covers)?;
        let read = self.levels(lambda)?.read();
        Ok([single(read).to_bits(), single(raw).to_bits(), 0, 0])
    }

    /// A sample of what a lane `covers` of a row, plane or volume, or a cube:
    /// of each place along its longer side its sampler averages.
    fn sample<M: Reach>(
        &self,
        memory: &mut M,
        given: &Given,
        covers: &Covers,
    ) -> Result<[u32; 4], Stop> {
        let sampler = self.sampler.as_ref().ok_or(Stop::Undefined)?;
        let compare = self.compare(sampler, given)?;
        let taps = (sampler, compare);
        let (_, lambda) = self.lambda(covers)?;
        let nearest = if lambda <= 0.0 {
            sampler.mag_nearest
        } else {
            sampler.min_nearest
        };
        let levels = self.levels(lambda)?;
        let offsets = self.offsets(given)?;
        let layer = self.layer(given);
        let mut read = |point: [f64; 3]| {
            let mut at_level = |level: u32| {
                let level = self.bound.state.base_level + level;
                if self.shape == Shape::Cube {
                    self.cube_level(memory, taps, (point, layer), level, nearest)
                } else {
                    self.level(memory, taps, (point, layer), (level, offsets), nearest)
                }
            };
            match levels {
                Levels::One(level) => at_level(level),
                Levels::Two { low, high, toward } => {
                    let lower = at_level(low)?;
                    let upper = if high == low { lower } else { at_level(high)? };
                    mix(lower, upper, toward)
                }
            }
        };
        let Covers {
            footprint,
            rates: [row, column],
            ..
        } = covers;
        let value = if footprint.probes == 1 {
            read(given.point())?
        } else {
            let along = if footprint.along_row { row } else { column };
            let mut sum = [0f64; 4];
            for probe in 0..footprint.probes {
                let shift = footprint.shift(probe);
                let mut place = given.point();
                for (coordinate, rate) in place.iter_mut().zip(along) {
                    *coordinate += rate * shift;
                }
                accumulate(&mut sum, read(place)?, 1.0)?;
            }
            Value::Float(sum.map(|total| single(total / f64::from(footprint.probes))))
        };
        Ok(swizzled(value, self.bound.state.texture.swizzle))
    }

    /// The layer, or cube of an array, `given` names.
    fn layer(&self, given: &Given) -> u32 {
        if self.arrayed {
            layer(f64::from(f32::from_bits(given.i)), self.bound.state.depth)
        } else {
            0
        }
    }

    /// The sample of a row, plane or volume at `point` of a layer, at
    /// absolute level `level`.
    fn level<M: Reach>(
        &self,
        memory: &mut M,
        taps: (&SamplerState, Option<(CompareOp, f64)>),
        (point, layer): ([f64; 3], u32),
        (level, offsets): (u32, [i64; 3]),
        nearest: bool,
    ) -> Result<Value, Stop> {
        let sampler = taps.0;
        let size = self.bound.size(level).ok_or(Stop::Undefined)?;
        let axes = self.shape.axes();
        let scaled = |axis: usize| {
            if self.config.unnormalized {
                point[axis]
            } else {
                point[axis] * f64::from(size[axis])
            }
        };
        let wrapped = |axis: usize, i: i64| {
            if axis < axes {
                wrap(i, size[axis], mode(sampler.wrap[axis]))
            } else {
                Some(0)
            }
        };
        if nearest {
            let at: [Option<u32>; 3] = core::array::from_fn(|axis| {
                wrapped(axis, texel_index(scaled(axis)) + offsets[axis])
            });
            return self.tap(memory, taps, (level, layer), at);
        }
        let mut low = [0i64; 3];
        let mut part = [0f64; 3];
        for axis in 0..axes {
            let centred = scaled(axis) - 0.5;
            low[axis] = texel_index(centred) + offsets[axis];
            part[axis] = centred - mathf::floor(centred);
        }
        let mut sum = [0f64; 4];
        for corner in 0..1usize << axes {
            let mut weight = 1.0;
            let mut at = [Some(0u32); 3];
            for axis in 0..axes {
                let high = corner >> axis & 1 == 1;
                weight *= if high { part[axis] } else { 1.0 - part[axis] };
                at[axis] = wrapped(axis, low[axis] + i64::from(high));
            }
            accumulate(
                &mut sum,
                self.tap(memory, taps, (level, layer), at)?,
                weight,
            )?;
        }
        Ok(Value::Float(sum.map(single)))
    }

    /// Where the direction `point` meets cube `cube` at absolute level
    /// `level`: the layer of its cube's first face, its face and side, and
    /// its place on the face in texels.
    fn on_cube(
        &self,
        ([x, y, z], cube): ([f64; 3], u32),
        level: u32,
    ) -> Result<(u32, u32, u32, f64, f64), Stop> {
        let side = self.bound.size(level).ok_or(Stop::Undefined)?[0];
        let (face, across, down) = cube_face(x, y, z);
        let first = cube.checked_mul(6).ok_or(Stop::Undefined)?;
        Ok((
            first,
            face,
            side,
            across * f64::from(side),
            down * f64::from(side),
        ))
    }

    /// The sample of a cube at `on`, a direction and its cube, at absolute
    /// level `level`: a nearest texel held to its face, linear taps carried
    /// onto the faces beside it.
    fn cube_level<M: Reach>(
        &self,
        memory: &mut M,
        taps: (&SamplerState, Option<(CompareOp, f64)>),
        on: ([f64; 3], u32),
        level: u32,
        nearest: bool,
    ) -> Result<Value, Stop> {
        let (first, face, side, across, down) = self.on_cube(on, level)?;
        let mut tap = |i: i64, j: i64| {
            let (on, x, y) = cube_texel(face, i, j, side);
            self.tap(
                memory,
                taps,
                (level, first + on),
                [Some(x), Some(y), Some(0)],
            )
        };
        let last = i64::from(side) - 1;
        if nearest {
            return tap(
                texel_index(across).clamp(0, last),
                texel_index(down).clamp(0, last),
            );
        }
        let (across, down) = (across - 0.5, down - 0.5);
        let (right, bottom) = (across - mathf::floor(across), down - mathf::floor(down));
        let (i, j) = (texel_index(across), texel_index(down));
        let mut sum = [0f64; 4];
        accumulate(&mut sum, tap(i, j)?, (1.0 - right) * (1.0 - bottom))?;
        accumulate(&mut sum, tap(i + 1, j)?, right * (1.0 - bottom))?;
        accumulate(&mut sum, tap(i, j + 1)?, (1.0 - right) * bottom)?;
        accumulate(&mut sum, tap(i + 1, j + 1)?, right * bottom)?;
        Ok(Value::Float(sum.map(single)))
    }

    /// A gather of the first level seen: one channel of each texel of the
    /// footprint, in raster order, or each texel's comparison.
    fn gather<M: Reach>(&self, memory: &mut M, given: &Given) -> Result<[u32; 4], Stop> {
        let sampler = self.sampler.as_ref().ok_or(Stop::Undefined)?;
        let component = self.config.gather.ok_or(Stop::Undefined)?;
        let compare = self.compare(sampler, given)?;
        let taps = (sampler, compare);
        let level = self.bound.state.base_level;
        let swizzle = self.bound.state.texture.swizzle;
        let channel = |value: Value| {
            if compare.is_some() {
                swizzled(value, [Swizzle::Red; 4])[0]
            } else {
                swizzled(value, swizzle)[component]
            }
        };
        let mut footprint = [0u32; 4];
        if self.shape == Shape::Cube {
            let on = (given.point(), self.layer(given));
            let (first, face, side, across, down) = self.on_cube(on, level)?;
            let (i, j) = (texel_index(across - 0.5), texel_index(down - 0.5));
            for (slot, (di, dj)) in footprint.iter_mut().zip([(0, 0), (1, 0), (0, 1), (1, 1)]) {
                let (on, x, y) = cube_texel(face, i + di, j + dj, side);
                let value = self.tap(
                    memory,
                    taps,
                    (level, first + on),
                    [Some(x), Some(y), Some(0)],
                )?;
                *slot = channel(value);
            }
            return Ok(footprint);
        }
        let size = self.bound.size(level).ok_or(Stop::Undefined)?;
        let offsets = self.offsets(given)?;
        let point = given.point();
        let layer = self.layer(given);
        let low: [i64; 2] = core::array::from_fn(|axis| {
            texel_index(point[axis] * f64::from(size[axis]) - 0.5) + offsets[axis]
        });
        for (slot, (di, dj)) in footprint.iter_mut().zip([(0, 0), (1, 0), (0, 1), (1, 1)]) {
            let at = [
                wrap(low[0] + di, size[0], mode(sampler.wrap[0])),
                wrap(low[1] + dj, size[1], mode(sampler.wrap[1])),
                Some(0),
            ];
            *slot = channel(self.tap(memory, taps, (level, layer), at)?);
        }
        Ok(footprint)
    }
}

/// `value`'s channels, weighted into `sum`; `Undefined` for integers, which
/// no filter blends.
fn accumulate(sum: &mut [f64; 4], value: Value, weight: f64) -> Result<(), Stop> {
    let Value::Float(channels) = value else {
        return Err(Stop::Undefined);
    };
    for (total, channel) in sum.iter_mut().zip(channels) {
        *total += weight * f64::from(channel);
    }
    Ok(())
}

/// `low` moved `toward` the way to `high`, channel by channel.
fn mix(low: Value, high: Value, toward: f64) -> Result<Value, Stop> {
    let (Value::Float(low), Value::Float(high)) = (low, high) else {
        return Err(Stop::Undefined);
    };
    Ok(Value::Float(core::array::from_fn(|c| {
        let from = f64::from(low[c]);
        single(from + (f64::from(high[c]) - from) * toward)
    })))
}

/// The lookup `pending` and the write `issue` of `s` describe, run against
/// `memory` for each lane `s` enables — and of those `covered`, or of the
/// quads holding one, as its configuration says — and the words it returns,
/// `leftover` to every other lane.
pub(super) fn issue<M: Reach>(
    memory: &mut M,
    pending: &Pending,
    (issue, s): (Issue, Written),
    (covered, leftover): (&[bool; N], u32),
    ip: usize,
) -> Result<ArrayVec<Lanes, 4>, Fault> {
    let lookup = prepare(memory, pending, issue, ip)?;
    let config = &lookup.config;
    let made_for = if config.per_pixel {
        *covered
    } else {
        quads(*covered)
    };
    let writes = !pending.data.is_empty();
    let implicit = lookup.implicit(issue);
    let lanes: [Option<Given>; N] = core::array::from_fn(|lane| given(pending, s, lane));
    let mut results = [[leftover; 4]; N];
    for (lane, result) in results.iter_mut().enumerate() {
        if !s.lanes[lane] || !made_for[lane] {
            continue;
        }
        let given = lanes[lane].as_ref().ok_or(Fault::Lookup(ip))?;
        let ran = if writes {
            let mut data = ArrayVec::<u32, MAX_DATA>::new();
            for word in &pending.data {
                let value = word.lane(lane).ok_or(Fault::Lookup(ip))?;
                data.try_push(value).map_err(|_| Fault::Lookup(ip))?;
            }
            lookup.write(memory, given, &data).map(|()| [leftover; 4])
        } else if issue == Issue::Fetch {
            lookup.fetch(memory, given)
        } else if config.gather.is_some() {
            lookup.gather(memory, given)
        } else {
            let covers = lookup.covers(&lanes, lane, implicit);
            covers.and_then(|covers| {
                if config.query {
                    lookup.query(&covers)
                } else {
                    lookup.sample(memory, given, &covers)
                }
            })
        };
        *result = ran.map_err(|stop| stop.at(ip))?;
    }
    let mut out = ArrayVec::new();
    for channel in (0..4).filter(|&c| config.returned >> c & 1 == 1) {
        let words: Lanes = core::array::from_fn(|lane| results[lane][channel]);
        out.try_push(words).map_err(|_| Fault::Lookup(ip))?;
    }
    Ok(out)
}

/// Lane `lane`'s words in `pending`'s registers and `s`; `None` where a
/// register was written without it.
fn given(pending: &Pending, s: Written, lane: usize) -> Option<Given> {
    let word = |register: Coordinate| match pending.coordinate(register) {
        Some(written) => written.lane(lane).map(Some),
        None => Some(None),
    };
    Some(Given {
        s: s.lane(lane)?,
        t: word(Coordinate::T)?.unwrap_or(0),
        r: word(Coordinate::R)?.unwrap_or(0),
        i: word(Coordinate::I)?.unwrap_or(0),
        b: word(Coordinate::B)?,
        dref: word(Coordinate::Dref)?,
        offsets: word(Coordinate::Offsets)?,
    })
}

/// The lookup `pending` and `issue` describe, its states read from `memory`:
/// `Fault::Lookup` for one Mesa's reading of the 4.2 does not describe.
fn prepare<M: Reach>(
    memory: &mut M,
    pending: &Pending,
    issue: Issue,
    ip: usize,
) -> Result<Lookup, Fault> {
    let undefined = Fault::Lookup(ip);
    let config = Config::of(&pending.config).ok_or(undefined)?;
    let has = |register: Coordinate| pending.coordinate(register).is_some();
    let (t, r, i) = (has(Coordinate::T), has(Coordinate::R), has(Coordinate::I));
    let shape = match (issue, t, r) {
        (Issue::Cube, true, true) => Shape::Cube,
        (Issue::Cube, ..) | (_, false, true) => return Err(undefined),
        (_, false, false) => Shape::Row,
        (_, true, false) => Shape::Plane,
        (_, true, true) => Shape::Volume,
    };
    let writes = !pending.data.is_empty();
    let reads = !writes;
    let b = has(Coordinate::B);
    let dref = has(Coordinate::Dref);
    let offsets = has(Coordinate::Offsets);
    let gather = config.gather.is_some();
    let with_sampler = issue != Issue::Fetch;
    // A level found from a quad is found for every lane of it.
    let quads = !config.per_pixel;
    let allowed = match issue {
        Issue::Fetch => {
            !gather && !dref && !config.autolod_off && !config.query && !(writes && (b || offsets))
        }
        Issue::Level => reads && !gather && !config.query && b,
        Issue::Regular | Issue::Cube if config.query => {
            let sampled = !(gather || config.autolod_off || i || b || dref || offsets);
            reads && quads && sampled && config.offsets == [0; 3] && config.returned & !0b11 == 0
        }
        Issue::Regular | Issue::Cube if !config.autolod_off => {
            reads && quads && !gather && !(shape == Shape::Cube && offsets)
        }
        Issue::Regular => reads && gather && !b && shape == Shape::Plane,
        Issue::Cube => reads && (gather != b) && !offsets,
    };
    let unnormalized = !config.unnormalized
        || (issue == Issue::Level
            && matches!(shape, Shape::Row | Shape::Plane)
            && !i
            && !dref
            && !offsets
            && config.offsets == [0; 3]);
    let returns = if writes {
        config.returned == 0
    } else {
        config.returned != 0 && config.words32
    };
    let offset_once = !(offsets && config.offsets != [0; 3]);
    let cube_offsets = shape == Shape::Cube && config.offsets != [0; 3];
    if !allowed
        || !unnormalized
        || !returns
        || !offset_once
        || cube_offsets
        || (shape == Shape::Volume && i)
        || (!with_sampler && config.sampler != 0)
    {
        return Err(undefined);
    }
    let state = words(memory, config.state).ok_or(Fault::Memory(ip))?;
    let state = TextureState::unpack(state).ok_or(undefined)?;
    if writes && state.srgb {
        return Err(undefined);
    }
    let bound = Bound::new(state, shape, issue == Issue::Fetch).ok_or(undefined)?;
    if writes && pending.data.len() != bound.texel.get().div_ceil(4) as usize {
        return Err(undefined);
    }
    let sampler = if with_sampler {
        let words = words(memory, config.sampler).ok_or(Fault::Memory(ip))?;
        let sampler = SamplerState::unpack(words).ok_or(undefined)?;
        let clamped = |wrap: Wrap| matches!(wrap, Wrap::Clamp | Wrap::Border);
        if config.unnormalized && !sampler.wrap[..shape.axes()].iter().all(|&w| clamped(w)) {
            return Err(undefined);
        }
        Some(sampler)
    } else {
        None
    };
    Ok(Lookup {
        config,
        bound,
        sampler,
        shape,
        arrayed: i,
    })
}

#[cfg(test)]
#[path = "tmu_tests.rs"]
mod tests;
