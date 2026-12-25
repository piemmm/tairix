//! The packets a frame's draws give the binner: the state their primitives and
//! fragments go through, the programs they run, and the vertices they make.

use tairix_gpu::{
    Blend, BlendFactor, BlendOp, ColourMask, CompareOp, IndexFormat, StencilFaceState, StencilOp,
    Topology,
};
use tairix_util::mathf::to_half;

#[cfg(any(test, feature = "test-support"))]
use super::{address_of, flag};
use super::{aligned, fit, Address, Field, Payload, Unencodable, MAX_TARGETS};
use crate::field::{coded, Coded as _};
use crate::program::MAX_VARYINGS;

coded!(Topology {
    Points = 0,
    Lines = 1,
    LineStrip = 3,
    Triangles = 4,
    TriangleStrip = 5,
    TriangleFan = 6,
});

coded!(IndexFormat { U16 = 1, U32 = 2 });

/// `count` of a draw's vertices or instances: a draw of none is none.
fn counted<const WIDTH: u32>(field: Field<WIDTH>, count: u32) -> Result<u128, Unencodable> {
    if count == 0 {
        return Err(Unencodable::Range);
    }
    fit(field, count)
}

/// A draw of vertices numbered from nought.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct VertexDraw {
    /// What they make.
    pub topology: Topology,
    /// How many: one or more.
    pub count: u32,
}

const VERTICES_TOPOLOGY: Field<8> = Field::new(0);
const VERTICES_COUNT: Field<32> = Field::new(8);
/// The instances of a draw of either kind that makes several.
const INSTANCES: Field<32> = Field::new(40);

impl Payload for VertexDraw {
    const BYTES: usize = 9;

    fn bits(&self) -> Result<u128, Unencodable> {
        Ok(VERTICES_TOPOLOGY.put(self.topology.code()) | counted(VERTICES_COUNT, self.count)?)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        Some(Self {
            topology: Topology::from_code(VERTICES_TOPOLOGY.get(bits))?,
            count: VERTICES_COUNT.get(bits),
        })
    }
}

/// A draw of vertices once for each of several instances numbered from nought.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct InstancedVertexDraw {
    /// Each instance's.
    pub draw: VertexDraw,
    /// How many instances: one or more.
    pub instances: u32,
}

impl Payload for InstancedVertexDraw {
    const BYTES: usize = 13;

    fn bits(&self) -> Result<u128, Unencodable> {
        Ok(self.draw.bits()? | counted(INSTANCES, self.instances)?)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        Some(Self {
            draw: VertexDraw::of(bits)?,
            instances: INSTANCES.get(bits),
        })
    }
}

/// A draw of the index buffer's indices.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct IndexedDraw {
    /// What their vertices make.
    pub topology: Topology,
    /// How many: one or more, below 2<sup>31</sup>.
    pub count: u32,
    /// How wide each is.
    pub format: IndexFormat,
    /// Whether an index of all ones starts a strip or fan afresh.
    pub restart: bool,
    /// The byte of the index buffer the first lies at.
    pub offset: u32,
}

const INDICES_TOPOLOGY: Field<6> = Field::new(0);
const INDICES_FORMAT: Field<2> = Field::new(6);
const INDICES_COUNT: Field<31> = Field::new(8);
const INDICES_RESTART: Field<1> = Field::new(39);
const INDICES_OFFSET: Field<32> = Field::new(40);
/// Where they lie in a draw of several instances, whose count comes first.
const INSTANCED_INDICES_OFFSET: Field<32> = Field::new(72);

impl IndexedDraw {
    /// Its fields, its offset in `offset`.
    fn bits_at(&self, offset: Field<32>) -> Result<u128, Unencodable> {
        Ok(INDICES_TOPOLOGY.put(self.topology.code())
            | INDICES_FORMAT.put(self.format.code())
            | counted(INDICES_COUNT, self.count)?
            | INDICES_RESTART.put(self.restart.into())
            | offset.put(self.offset))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn at(bits: u128, offset: Field<32>) -> Option<Self> {
        Some(Self {
            topology: Topology::from_code(INDICES_TOPOLOGY.get(bits))?,
            count: INDICES_COUNT.get(bits),
            format: IndexFormat::from_code(INDICES_FORMAT.get(bits))?,
            restart: flag(INDICES_RESTART, bits),
            offset: offset.get(bits),
        })
    }
}

impl Payload for IndexedDraw {
    const BYTES: usize = 9;

    fn bits(&self) -> Result<u128, Unencodable> {
        self.bits_at(INDICES_OFFSET)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        Self::at(bits, INDICES_OFFSET)
    }
}

/// A draw of the index buffer's indices once for each of several instances
/// numbered from nought.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct InstancedIndexedDraw {
    /// Each instance's.
    pub draw: IndexedDraw,
    /// How many instances: one or more.
    pub instances: u32,
}

impl Payload for InstancedIndexedDraw {
    const BYTES: usize = 13;

    fn bits(&self) -> Result<u128, Unencodable> {
        Ok(self.draw.bits_at(INSTANCED_INDICES_OFFSET)? | counted(INSTANCES, self.instances)?)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        Some(Self {
            draw: IndexedDraw::at(bits, INSTANCED_INDICES_OFFSET)?,
            instances: INSTANCES.get(bits),
        })
    }
}

/// Where an indexed draw's indices lie, which none of them is read past: a Pi 4
/// reads no nought there.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct IndexBuffer {
    /// Its first byte.
    pub address: Address,
    /// Its bytes.
    pub size: u32,
}

const INDEX_ADDRESS: Field<32> = Field::new(0);
const INDEX_SIZE: Field<32> = Field::new(32);

impl Payload for IndexBuffer {
    const BYTES: usize = 8;

    fn bits(&self) -> Result<u128, Unencodable> {
        Ok(INDEX_ADDRESS.put(self.address) | INDEX_SIZE.put(self.size))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        Some(Self {
            address: INDEX_ADDRESS.get(bits),
            size: INDEX_SIZE.get(bits),
        })
    }
}

/// The programs a draw runs: the address of their
/// [`ShaderRecord`](super::shader::ShaderRecord), 32-byte aligned, the one
/// attribute's record after it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ShaderState(pub Address);

const SHADER_ATTRIBUTES: Field<5> = Field::new(0);
const SHADER_ADDRESS: Field<27> = Field::new(5);

impl Payload for ShaderState {
    const BYTES: usize = 4;

    fn bits(&self) -> Result<u128, Unencodable> {
        Ok(SHADER_ATTRIBUTES.put(1) | aligned(SHADER_ADDRESS, self.0)?)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        Some(Self(address_of(SHADER_ADDRESS, bits)))
    }
}

/// How many batches of sixteen shaded vertices are kept to be used again,
/// each below sixteen.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct VertexCache {
    /// While the frame is binned.
    pub binning: u8,
    /// While it is rendered.
    pub rendering: u8,
}

const CACHE_BINNING: Field<4> = Field::new(0);
const CACHE_RENDERING: Field<4> = Field::new(4);

impl Payload for VertexCache {
    const BYTES: usize = 1;

    fn bits(&self) -> Result<u128, Unencodable> {
        Ok(fit(CACHE_BINNING, self.binning.into())? | fit(CACHE_RENDERING, self.rendering.into())?)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        Some(Self {
            binning: CACHE_BINNING.byte(bits),
            rendering: CACHE_RENDERING.byte(bits),
        })
    }
}

/// The faces a state applies to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Faces {
    /// Front faces.
    Front,
    /// Back faces.
    Back,
    /// Both.
    Both,
}

coded!(Faces {
    Front = 1,
    Back = 2,
    Both = 3,
});

coded!(StencilOp {
    Zero = 0,
    Keep = 1,
    Replace = 2,
    IncrementAndClamp = 3,
    DecrementAndClamp = 4,
    Invert = 5,
    IncrementAndWrap = 6,
    DecrementAndWrap = 7,
});

/// The stencil test of a face or both.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct StencilConfig {
    /// The faces.
    pub faces: Faces,
    /// The test, and what each outcome does.
    pub face: StencilFaceState,
    /// The value compared and replaced with.
    pub reference: u8,
}

const STENCIL_REFERENCE: Field<8> = Field::new(0);
const STENCIL_COMPARE_MASK: Field<8> = Field::new(8);
const STENCIL_COMPARE: Field<3> = Field::new(16);
const STENCIL_FAIL: Field<3> = Field::new(19);
const STENCIL_DEPTH_FAIL: Field<3> = Field::new(22);
const STENCIL_PASS: Field<3> = Field::new(25);
const STENCIL_FACES: Field<2> = Field::new(28);
const STENCIL_WRITE_MASK: Field<8> = Field::new(32);

impl Payload for StencilConfig {
    const BYTES: usize = 5;

    fn bits(&self) -> Result<u128, Unencodable> {
        let face = &self.face;
        Ok(STENCIL_REFERENCE.put(self.reference.into())
            | STENCIL_COMPARE_MASK.put(face.compare_mask.into())
            | STENCIL_COMPARE.put(face.compare.code())
            | STENCIL_FAIL.put(face.fail.code())
            | STENCIL_DEPTH_FAIL.put(face.depth_fail.code())
            | STENCIL_PASS.put(face.pass.code())
            | STENCIL_FACES.put(self.faces.code())
            | STENCIL_WRITE_MASK.put(face.write_mask.into()))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        let op = |field: Field<3>| StencilOp::from_code(field.get(bits));
        Some(Self {
            faces: Faces::from_code(STENCIL_FACES.get(bits))?,
            face: StencilFaceState {
                fail: op(STENCIL_FAIL)?,
                pass: op(STENCIL_PASS)?,
                depth_fail: op(STENCIL_DEPTH_FAIL)?,
                compare: CompareOp::from_code(STENCIL_COMPARE.get(bits))?,
                compare_mask: STENCIL_COMPARE_MASK.byte(bits),
                write_mask: STENCIL_WRITE_MASK.byte(bits),
            },
            reference: STENCIL_REFERENCE.byte(bits),
        })
    }
}

/// A set of render targets, target `n` as bit `n`.
fn target_set<const WIDTH: u32>(field: Field<WIDTH>, targets: u8) -> Result<u128, Unencodable> {
    if u32::from(targets) >> MAX_TARGETS == 0 {
        Ok(field.put(targets.into()))
    } else {
        Err(Unencodable::Range)
    }
}

/// The render targets blended into, target `n` as bit `n`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BlendEnables(pub u8);

const BLENDED_TARGETS: Field<8> = Field::new(0);

impl Payload for BlendEnables {
    const BYTES: usize = 1;

    fn bits(&self) -> Result<u128, Unencodable> {
        target_set(BLENDED_TARGETS, self.0)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        Some(Self(BLENDED_TARGETS.byte(bits)))
    }
}

/// How each of a set of render targets is blended into.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BlendConfig {
    /// The set, target `n` as bit `n`.
    pub targets: u8,
    /// Its blend, which reads one source.
    pub blend: Blend,
}

coded!(BlendOp {
    Add = 0,
    Subtract = 1,
    ReverseSubtract = 2,
    Min = 3,
    Max = 4,
});

/// Each blend factor of one source, by its code.
pub const BLEND_FACTORS: [BlendFactor; 15] = [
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

const BLEND_ALPHA_OP: Field<4> = Field::new(0);
const BLEND_ALPHA_SOURCE: Field<4> = Field::new(4);
const BLEND_ALPHA_DESTINATION: Field<4> = Field::new(8);
const BLEND_COLOUR_OP: Field<4> = Field::new(12);
const BLEND_COLOUR_SOURCE: Field<4> = Field::new(16);
const BLEND_COLOUR_DESTINATION: Field<4> = Field::new(20);
const BLEND_TARGETS: Field<4> = Field::new(24);

/// `factor`'s code in `field`, refused for one reading a second source.
fn factor(field: Field<4>, factor: BlendFactor) -> Result<u128, Unencodable> {
    (0u32..)
        .zip(BLEND_FACTORS)
        .find_map(|(code, held)| (held == factor).then(|| field.put(code)))
        .ok_or(Unencodable::Range)
}

impl Payload for BlendConfig {
    const BYTES: usize = 4;

    fn bits(&self) -> Result<u128, Unencodable> {
        let blend = &self.blend;
        Ok(BLEND_ALPHA_OP.put(blend.alpha.code())
            | factor(BLEND_ALPHA_SOURCE, blend.source_alpha)?
            | factor(BLEND_ALPHA_DESTINATION, blend.destination_alpha)?
            | BLEND_COLOUR_OP.put(blend.color.code())
            | factor(BLEND_COLOUR_SOURCE, blend.source_color)?
            | factor(BLEND_COLOUR_DESTINATION, blend.destination_color)?
            | target_set(BLEND_TARGETS, self.targets)?)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        let op = |field: Field<4>| BlendOp::from_code(field.get(bits));
        let factor = |field: Field<4>| BLEND_FACTORS.get(usize::from(field.byte(bits))).copied();
        Some(Self {
            targets: BLEND_TARGETS.byte(bits),
            blend: Blend {
                source_color: factor(BLEND_COLOUR_SOURCE)?,
                destination_color: factor(BLEND_COLOUR_DESTINATION)?,
                color: op(BLEND_COLOUR_OP)?,
                source_alpha: factor(BLEND_ALPHA_SOURCE)?,
                destination_alpha: factor(BLEND_ALPHA_DESTINATION)?,
                alpha: op(BLEND_ALPHA_OP)?,
            },
        })
    }
}

/// The colour a blend's constant factors read, red first, each channel held as
/// the nearest half float.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct BlendConstant(pub [f32; 4]);

const CONSTANT_CHANNELS: [Field<16>; 4] = [
    Field::new(0),
    Field::new(16),
    Field::new(32),
    Field::new(48),
];

impl Payload for BlendConstant {
    const BYTES: usize = 8;

    fn bits(&self) -> Result<u128, Unencodable> {
        Ok(CONSTANT_CHANNELS
            .iter()
            .zip(self.0)
            .fold(0, |bits, (field, value)| {
                bits | field.put(to_half(value).into())
            }))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        let mut channels = [0.0; 4];
        for (channel, field) in channels.iter_mut().zip(CONSTANT_CHANNELS) {
            *channel = tairix_util::mathf::from_half(u16::try_from(field.get(bits)).ok()?);
        }
        Some(Self(channels))
    }
}

/// The channels of each render target written, by its number.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ColourMasks(pub [ColourMask; MAX_TARGETS]);

/// The channels of each target *not* written, a target's four bits on from the
/// one before.
const UNWRITTEN: [Field<4>; MAX_TARGETS] =
    [Field::new(0), Field::new(4), Field::new(8), Field::new(12)];

impl Payload for ColourMasks {
    const BYTES: usize = 4;

    fn bits(&self) -> Result<u128, Unencodable> {
        Ok(UNWRITTEN.iter().zip(self.0).fold(0, |bits, (field, mask)| {
            bits | field.put(ColourMask::ALL.without(mask).bits().into())
        }))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        Some(Self(UNWRITTEN.map(|field| {
            ColourMask::ALL.without(ColourMask::from_bits(field.byte(bits)))
        })))
    }
}

/// The varyings one of [`VaryingFlags`] flags.
pub const FLAGGED_VARYINGS: u32 = 24;

/// The runs a draw's varyings are flagged in.
pub const VARYING_RUNS: usize = MAX_VARYINGS.div_ceil(FLAGGED_VARYINGS) as usize;

/// Which of a run of [`FLAGGED_VARYINGS`] varyings are interpolated some way.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct VaryingFlags {
    /// The run, of those the varyings are counted out in: below sixteen.
    pub run: u8,
    /// The run's varyings flagged, its first lowest.
    pub flags: u32,
    /// Whether every varying of another run is then not: the first of a
    /// draw's.
    pub alone: bool,
}

const VARYING_RUN: Field<4> = Field::new(0);
const VARYING_LOWER: Field<2> = Field::new(4);
const VARYING_HIGHER: Field<2> = Field::new(6);
const VARYING_FLAGS: Field<FLAGGED_VARYINGS> = Field::new(8);

/// What becomes of the varyings of a lower or higher run: they are cleared.
const VARYINGS_ZEROED: u32 = 1;

impl VaryingFlags {
    fn bits(self) -> Result<u128, Unencodable> {
        let zeroed = |others: bool| u32::from(self.alone && others) * VARYINGS_ZEROED;
        Ok(fit(VARYING_RUN, self.run.into())?
            | VARYING_LOWER.put(zeroed(self.run != 0))
            | VARYING_HIGHER.put(zeroed(true))
            | fit(VARYING_FLAGS, self.flags)?)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Self {
        Self {
            run: VARYING_RUN.byte(bits),
            flags: VARYING_FLAGS.get(bits),
            alone: VARYING_HIGHER.get(bits) == VARYINGS_ZEROED,
        }
    }
}

macro_rules! varying_flags {
    ($( $(#[$doc:meta])* $name:ident, )+) => {$(
        $(#[$doc])*
        #[derive(Copy, Clone, Debug, Eq, PartialEq)]
        pub struct $name(pub VaryingFlags);

        impl Payload for $name {
            const BYTES: usize = 4;

            fn bits(&self) -> Result<u128, Unencodable> {
                self.0.bits()
            }

            #[cfg(any(test, feature = "test-support"))]
            fn of(bits: u128) -> Option<Self> {
                Some(Self(VaryingFlags::of(bits)))
            }
        }
    )+};
}

varying_flags! {
    /// The varyings interpolated at a pixel's covered centroid.
    CentroidFlags,
    /// The varyings each primitive takes from its first vertex.
    FlatFlags,
    /// The varyings interpolated straight across the screen.
    NoPerspectiveFlags,
}

/// The samples a fragment may cover, sample `n` as bit `n`: a pixel of one
/// sample's is covered where all four are.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SampleMask(pub u8);

impl SampleMask {
    /// Every sample of the four the hardware counts: what a pixel of one
    /// covers, or none.
    pub const EVERY: u8 = 0xf;
}

const SAMPLES_COVERED: Field<4> = Field::new(0);
/// The part of a pixel's samples coverage keeps, past the mask: every one.
const SAMPLES_COVERAGE: Field<16> = Field::new(16);

impl Payload for SampleMask {
    const BYTES: usize = 4;

    fn bits(&self) -> Result<u128, Unencodable> {
        Ok(fit(SAMPLES_COVERED, self.0.into())? | SAMPLES_COVERAGE.put(top_half(1.0)?))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        Some(Self(SAMPLES_COVERED.byte(bits)))
    }
}

tairix_util::flags! {
    /// What a draw's primitives and fragments go through, each flag the
    /// configuration's own bit.
    pub struct Stages(u32) {
        /// Front faces are drawn, points and lines among them.
        const FRONT_FACES = 1;
        /// Back faces are drawn.
        const BACK_FACES = 1 << 1;
        /// A triangle faces the front where its corners turn counter-clockwise
        /// on a screen whose y axis points down.
        const COUNTER_CLOCKWISE_FRONT = 1 << 2;
        /// A triangle's depth is offset.
        const DEPTH_OFFSET = 1 << 3;
        /// A pixel is covered by four samples.
        const FOUR_SAMPLES = 1 << 6;
        /// A fragment passing its tests writes its depth.
        const DEPTH_WRITE = 1 << 15;
        /// A quad the early depth buffer finds hidden is dropped unshaded.
        const EARLY_DEPTH = 1 << 16;
        /// The early depth buffer takes the draw's depths.
        const EARLY_DEPTH_WRITE = 1 << 17;
        /// A fragment is tested against the stencil held.
        const STENCIL = 1 << 18;
        /// A fragment is blended into the targets blending is on for.
        const BLEND = 1 << 19;
    }
}

impl Stages {
    /// Every one.
    const ALL: Self = Self::FRONT_FACES
        .with(Self::BACK_FACES)
        .with(Self::COUNTER_CLOCKWISE_FRONT)
        .with(Self::DEPTH_OFFSET)
        .with(Self::FOUR_SAMPLES)
        .with(Self::DEPTH_WRITE)
        .with(Self::EARLY_DEPTH)
        .with(Self::EARLY_DEPTH_WRITE)
        .with(Self::STENCIL)
        .with(Self::BLEND);
}

/// How a draw's primitives are rasterised and its fragments tested.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Configuration {
    /// What they go through.
    pub stages: Stages,
    /// How a fragment's depth compares with the depth held.
    pub depth_compare: CompareOp,
}

const CONFIG_BITS: Field<24> = Field::new(0);
const CONFIG_LINES: Field<2> = Field::new(4);
const CONFIG_DEPTH_COMPARE: Field<3> = Field::new(12);
const CONFIG_FIRST_PROVOKES: Field<1> = Field::new(21);

/// A line is the rectangle about it, its ends square to it.
const LINES_SQUARE: u32 = 1;

impl Configuration {
    /// What every draw is configured with: a line's rectangle, and flat
    /// varyings taken from a primitive's first vertex.
    const ALWAYS: u128 = CONFIG_LINES.put(LINES_SQUARE) | CONFIG_FIRST_PROVOKES.put(1);
}

impl Payload for Configuration {
    const BYTES: usize = 3;

    fn bits(&self) -> Result<u128, Unencodable> {
        if !Stages::ALL.contains(self.stages) {
            return Err(Unencodable::Range);
        }
        Ok(Self::ALWAYS
            | CONFIG_BITS.put(self.stages.bits())
            | CONFIG_DEPTH_COMPARE.put(self.depth_compare.code()))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        let rest = bits & !(Self::ALWAYS | CONFIG_DEPTH_COMPARE.mask());
        Some(Self {
            stages: Stages::from_bits(CONFIG_BITS.get(rest)),
            depth_compare: CompareOp::from_code(CONFIG_DEPTH_COMPARE.get(bits))?,
        })
    }
}

/// `value` as the top half of a float, a sign, eight exponent bits and seven
/// of mantissa: the nearest, to even at a tie, and the greatest it holds for
/// one past it; refused for an infinity or a NaN.
fn top_half(value: f32) -> Result<u32, Unencodable> {
    const LOW: u32 = 16;
    const GREATEST: u32 = 0x7f7f;
    const SIGN: u32 = 0x8000;
    if !value.is_finite() {
        return Err(Unencodable::Range);
    }
    let bits = value.to_bits();
    let odd = bits >> LOW & 1;
    let nearest = (bits + (1 << (LOW - 1)) - 1 + odd) >> LOW;
    Ok(nearest & SIGN | (nearest & !SIGN).min(GREATEST))
}

/// Payloads of floats, each in place.
macro_rules! floats {
    ($( $(#[$doc:meta])* $name:ident { $( $(#[$field_doc:meta])* $field:ident = $at:expr, )+ } )+) => {$(
        $(#[$doc])*
        #[derive(Copy, Clone, Debug, PartialEq)]
        pub struct $name {
            $( $(#[$field_doc])* pub $field: f32, )+
        }

        impl Payload for $name {
            const BYTES: usize = 4 * [$( $at, )+].len();

            fn bits(&self) -> Result<u128, Unencodable> {
                Ok($( const { Field::<32>::new($at) }.put(self.$field.to_bits()) )|+)
            }

            #[cfg(any(test, feature = "test-support"))]
            fn of(bits: u128) -> Option<Self> {
                Some(Self {
                    $( $field: f32::from_bits(const { Field::<32>::new($at) }.get(bits)), )+
                })
            }
        }
    )+};
}

floats! {
    /// How large a point is.
    PointSize {
        /// Its side, in pixels.
        pixels = 0,
    }
    /// How wide a line is.
    LineWidth {
        /// Its width, in pixels.
        pixels = 0,
    }
    /// The depths the viewport's two ends lie at.
    DepthRange {
        /// The lesser.
        min = 0,
        /// The greater.
        max = 32,
    }
    /// How far the viewport reaches from its centre, in 256ths of a pixel.
    ClipperXy {
        /// Across.
        half_width = 0,
        /// Down: negative where it is flipped.
        half_height = 32,
    }
    /// How a depth clipped to nought and its vertex's W becomes the
    /// viewport's.
    ClipperZ {
        /// What it is multiplied by.
        scale = 0,
        /// What is then added.
        offset = 32,
    }
}

/// What a triangle's depth is offset by.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct DepthOffset {
    /// Multiples of its steepest change of depth a pixel, held to seven bits
    /// of mantissa.
    pub factor: f32,
    /// Multiples of the depth's resolution, held to seven bits of mantissa.
    pub units: f32,
    /// The furthest the offset may reach, or nought for no bound.
    pub limit: f32,
}

const OFFSET_FACTOR: Field<16> = Field::new(0);
const OFFSET_UNITS: Field<16> = Field::new(16);
const OFFSET_LIMIT: Field<32> = Field::new(32);

impl Payload for DepthOffset {
    const BYTES: usize = 8;

    fn bits(&self) -> Result<u128, Unencodable> {
        Ok(OFFSET_FACTOR.put(top_half(self.factor)?)
            | OFFSET_UNITS.put(top_half(self.units)?)
            | OFFSET_LIMIT.put(self.limit.to_bits()))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        let top = |field: Field<16>| f32::from_bits(field.get(bits) << 16);
        Some(Self {
            factor: top(OFFSET_FACTOR),
            units: top(OFFSET_UNITS),
            limit: f32::from_bits(OFFSET_LIMIT.get(bits)),
        })
    }
}

/// The pixels a draw touches.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ClipWindow {
    /// The first column.
    pub x: u16,
    /// The first row.
    pub y: u16,
    /// How many columns.
    pub width: u16,
    /// How many rows.
    pub height: u16,
}

const WINDOW_X: Field<16> = Field::new(0);
const WINDOW_Y: Field<16> = Field::new(16);
const WINDOW_WIDTH: Field<16> = Field::new(32);
const WINDOW_HEIGHT: Field<16> = Field::new(48);

impl Payload for ClipWindow {
    const BYTES: usize = 8;

    fn bits(&self) -> Result<u128, Unencodable> {
        Ok(WINDOW_X.put(self.x.into())
            | WINDOW_Y.put(self.y.into())
            | WINDOW_WIDTH.put(self.width.into())
            | WINDOW_HEIGHT.put(self.height.into()))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        let pixels = |field: Field<16>| u16::try_from(field.get(bits)).ok();
        Some(Self {
            x: pixels(WINDOW_X)?,
            y: pixels(WINDOW_Y)?,
            width: pixels(WINDOW_WIDTH)?,
            height: pixels(WINDOW_HEIGHT)?,
        })
    }
}

/// Where the viewport's centre lies, in 256ths of a pixel from the frame's
/// corner.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ViewportCentre {
    /// Across.
    pub x: i32,
    /// Down.
    pub y: i32,
}

const CENTRE_FINE_X: Field<22> = Field::new(0);
const CENTRE_COARSE_X: Field<10> = Field::new(22);
const CENTRE_FINE_Y: Field<22> = Field::new(32);
const CENTRE_COARSE_Y: Field<10> = Field::new(54);

/// What a coarse step moves the centre: 64 pixels, in 256ths.
const COARSE_STEP: i32 = 64 << 8;

/// `centre` along an axis: its distance past the coarse step at or below it,
/// which only a centre before the frame takes, the fine part having no sign.
fn centred((fine, coarse): (Field<22>, Field<10>), centre: i32) -> Result<u128, Unencodable> {
    let steps = if centre < 0 {
        centre.div_euclid(COARSE_STEP)
    } else {
        0
    };
    if steps < -(1 << 9) {
        return Err(Unencodable::Range);
    }
    let past = u32::try_from(centre - steps * COARSE_STEP).map_err(|_| Unencodable::Range)?;
    Ok(fit(fine, past)? | coarse.put(steps.cast_unsigned()))
}

impl Payload for ViewportCentre {
    const BYTES: usize = 8;

    fn bits(&self) -> Result<u128, Unencodable> {
        Ok(centred((CENTRE_FINE_X, CENTRE_COARSE_X), self.x)?
            | centred((CENTRE_FINE_Y, CENTRE_COARSE_Y), self.y)?)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        let centre = |fine: Field<22>, coarse: Field<10>| {
            let steps = (coarse.get(bits) << 22).cast_signed() >> 22;
            fine.get(bits)
                .cast_signed()
                .checked_add(steps * COARSE_STEP)
        };
        Some(Self {
            x: centre(CENTRE_FINE_X, CENTRE_COARSE_X)?,
            y: centre(CENTRE_FINE_Y, CENTRE_COARSE_Y)?,
        })
    }
}
