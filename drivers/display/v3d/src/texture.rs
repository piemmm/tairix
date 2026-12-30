//! What the TMU reads of a texture (`plans/GPU.md` GP9.7 decisions 5 and 12):
//! each format's texture type and swizzle, and the texture and sampler states
//! a configuration word names, packed as the 4.2 holds them. The types,
//! swizzles and fields are Mesa's reading (MIT); the tests hold the packing to
//! Mesa's own packer.

use tairix_gpu::{
    AddressMode, Aspects, BorderColor, CompareOp, Filter, Format, ImageDesc, ImageDimension,
    ImageViewDesc, SamplerDesc, ViewDimension,
};

use crate::cl::MemoryFormat;
use crate::field::{coded, Coded as _, Field};
use crate::layout::{ImageLayout, TexelBytes};
use crate::program::RecordKind;

/// A texture's texels as the TMU decodes them.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TextureType {
    /// One 8-bit unsigned normalised channel.
    R8,
    /// One 8-bit signed normalised channel.
    R8Snorm,
    /// Two 8-bit unsigned normalised channels.
    Rg8,
    /// Two 8-bit signed normalised channels.
    Rg8Snorm,
    /// Four 8-bit unsigned normalised channels.
    Rgba8,
    /// Four 8-bit signed normalised channels.
    Rgba8Snorm,
    /// Three 10-bit and one 2-bit unsigned normalised channel.
    Rgb10A2,
    /// One 16-bit unsigned normalised channel.
    R16,
    /// One 16-bit signed normalised channel.
    R16Snorm,
    /// Two 16-bit unsigned normalised channels.
    Rg16,
    /// Two 16-bit signed normalised channels.
    Rg16Snorm,
    /// Four 16-bit unsigned normalised channels.
    Rgba16,
    /// Four 16-bit signed normalised channels.
    Rgba16Snorm,
    /// One 16-bit float channel.
    R16F,
    /// Two 16-bit float channels.
    Rg16F,
    /// Four 16-bit float channels.
    Rgba16F,
    /// Two 11-bit and one 10-bit unsigned float channel.
    R11fG11fB10f,
    /// Three 9-bit mantissas sharing a 5-bit exponent.
    Rgb9E5,
    /// 16-bit unsigned normalised depth.
    DepthComp16,
    /// 32-bit float depth.
    DepthComp32F,
    /// 24-bit unsigned normalised depth above eight bits it ignores.
    Depth24X8,
    /// One 32-bit float channel.
    R32F,
    /// Two 32-bit float channels.
    Rg32F,
    /// Four 32-bit float channels.
    Rgba32F,
    /// One 8-bit signed integer channel.
    R8I,
    /// One 8-bit unsigned integer channel.
    R8Ui,
    /// Two 8-bit signed integer channels.
    Rg8I,
    /// Two 8-bit unsigned integer channels.
    Rg8Ui,
    /// Four 8-bit signed integer channels.
    Rgba8I,
    /// Four 8-bit unsigned integer channels.
    Rgba8Ui,
    /// One 16-bit signed integer channel.
    R16I,
    /// One 16-bit unsigned integer channel.
    R16Ui,
    /// Two 16-bit signed integer channels.
    Rg16I,
    /// Two 16-bit unsigned integer channels.
    Rg16Ui,
    /// Four 16-bit signed integer channels.
    Rgba16I,
    /// Four 16-bit unsigned integer channels.
    Rgba16Ui,
    /// One 32-bit signed integer channel.
    R32I,
    /// One 32-bit unsigned integer channel.
    R32Ui,
    /// Two 32-bit signed integer channels.
    Rg32I,
    /// Two 32-bit unsigned integer channels.
    Rg32Ui,
    /// Four 32-bit signed integer channels.
    Rgba32I,
    /// Four 32-bit unsigned integer channels.
    Rgba32Ui,
    /// Three 10-bit and one 2-bit unsigned integer channel.
    Rgb10A2Ui,
}

impl TextureType {
    /// The bytes a texel of the type takes.
    #[must_use]
    pub const fn texel_bytes(self) -> TexelBytes {
        match self {
            Self::R8 | Self::R8Snorm | Self::R8I | Self::R8Ui => TexelBytes::One,
            Self::Rg8
            | Self::Rg8Snorm
            | Self::Rg8I
            | Self::Rg8Ui
            | Self::R16
            | Self::R16Snorm
            | Self::R16F
            | Self::R16I
            | Self::R16Ui
            | Self::DepthComp16 => TexelBytes::Two,
            Self::Rgba8
            | Self::Rgba8Snorm
            | Self::Rgba8I
            | Self::Rgba8Ui
            | Self::Rgb10A2
            | Self::Rgb10A2Ui
            | Self::Rg16
            | Self::Rg16Snorm
            | Self::Rg16F
            | Self::Rg16I
            | Self::Rg16Ui
            | Self::R32F
            | Self::R32I
            | Self::R32Ui
            | Self::R11fG11fB10f
            | Self::Rgb9E5
            | Self::DepthComp32F
            | Self::Depth24X8 => TexelBytes::Four,
            Self::Rgba16
            | Self::Rgba16Snorm
            | Self::Rgba16F
            | Self::Rgba16I
            | Self::Rgba16Ui
            | Self::Rg32F
            | Self::Rg32I
            | Self::Rg32Ui => TexelBytes::Eight,
            Self::Rgba32F | Self::Rgba32I | Self::Rgba32Ui => TexelBytes::Sixteen,
        }
    }

    /// The bits of a fixed-point depth type, which reads a code as its bits at
    /// the top of 24, over 2^24: so over 2^bits, where its format reads it
    /// over all ones. `None` for a float depth and every colour.
    #[must_use]
    pub const fn depth_bits(self) -> Option<u32> {
        match self {
            Self::DepthComp16 => Some(16),
            Self::Depth24X8 => Some(24),
            _ => None,
        }
    }

    /// Whether the TMU filters it linearly: a normalised or 16-bit float
    /// colour, or a packed float, never an integer, a 32-bit float or a
    /// depth, as Mesa's `v3dv` format table states.
    #[must_use]
    pub const fn filters(self) -> bool {
        matches!(
            self,
            Self::R8
                | Self::R8Snorm
                | Self::Rg8
                | Self::Rg8Snorm
                | Self::Rgba8
                | Self::Rgba8Snorm
                | Self::Rgb10A2
                | Self::R16
                | Self::R16Snorm
                | Self::Rg16
                | Self::Rg16Snorm
                | Self::Rgba16
                | Self::Rgba16Snorm
                | Self::R16F
                | Self::Rg16F
                | Self::Rgba16F
                | Self::R11fG11fB10f
                | Self::Rgb9E5
        )
    }
}

coded!(TextureType {
    R8 = 0,
    R8Snorm = 1,
    Rg8 = 2,
    Rg8Snorm = 3,
    Rgba8 = 4,
    Rgba8Snorm = 5,
    Rgb10A2 = 9,
    R16 = 10,
    R16Snorm = 11,
    Rg16 = 12,
    Rg16Snorm = 13,
    Rgba16 = 14,
    Rgba16Snorm = 15,
    R16F = 16,
    Rg16F = 17,
    Rgba16F = 18,
    R11fG11fB10f = 19,
    Rgb9E5 = 20,
    DepthComp16 = 21,
    DepthComp32F = 23,
    Depth24X8 = 24,
    R32F = 29,
    Rg32F = 30,
    Rgba32F = 31,
    R8I = 96,
    R8Ui = 97,
    Rg8I = 98,
    Rg8Ui = 99,
    Rgba8I = 100,
    Rgba8Ui = 101,
    R16I = 102,
    R16Ui = 103,
    Rg16I = 104,
    Rg16Ui = 105,
    Rgba16I = 106,
    Rgba16Ui = 107,
    R32I = 108,
    R32Ui = 109,
    Rg32I = 110,
    Rg32Ui = 111,
    Rgba32I = 112,
    Rgba32Ui = 113,
    Rgb10A2Ui = 114,
});

/// Where a channel the TMU returns comes from.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Swizzle {
    /// Zero.
    Zero,
    /// One.
    One,
    /// The texel's red.
    Red,
    /// Its green.
    Green,
    /// Its blue.
    Blue,
    /// Its alpha.
    Alpha,
}

coded!(Swizzle {
    Zero = 0,
    One = 1,
    Red = 2,
    Green = 3,
    Blue = 4,
    Alpha = 5,
});

/// How the TMU reads one aspect of a format.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Texture {
    /// Its texels' type.
    pub ty: TextureType,
    /// Where each channel returned, red first, comes from.
    pub swizzle: [Swizzle; 4],
}

/// How the TMU reads a format's colour, or its depth where it holds one: the
/// type's texel is the format's, every aspect included.
const fn info(format: Format) -> Option<Texture> {
    use Swizzle::{Alpha as A, Blue as B, Green as G, One as I, Red as R, Zero as O};
    use TextureType as T;
    const X001: [Swizzle; 4] = [R, O, O, I];
    const XY01: [Swizzle; 4] = [R, G, O, I];
    const XYZ1: [Swizzle; 4] = [R, G, B, I];
    const XYZW: [Swizzle; 4] = [R, G, B, A];
    const ZYXW: [Swizzle; 4] = [B, G, R, A];
    let (ty, swizzle) = match format {
        Format::R8Unorm => (T::R8, X001),
        Format::R8Snorm => (T::R8Snorm, X001),
        Format::R8Uint => (T::R8Ui, X001),
        Format::R8Sint => (T::R8I, X001),
        // The depth types read a depth as 24 bits over 2^24, so a 16-bit code
        // past half reads nearer the code below; a colour type of the same
        // bits reads it as its format does.
        Format::R16Unorm | Format::Depth16Unorm => (T::R16, X001),
        Format::R16Snorm => (T::R16Snorm, X001),
        Format::R16Uint => (T::R16Ui, X001),
        Format::R16Sint => (T::R16I, X001),
        Format::R16Float => (T::R16F, X001),
        Format::Rg8Unorm => (T::Rg8, XY01),
        Format::Rg8Snorm => (T::Rg8Snorm, XY01),
        Format::Rg8Uint => (T::Rg8Ui, XY01),
        Format::Rg8Sint => (T::Rg8I, XY01),
        Format::R32Uint => (T::R32Ui, X001),
        Format::R32Sint => (T::R32I, X001),
        Format::R32Float | Format::Depth32Float => (T::R32F, X001),
        Format::Rg16Unorm => (T::Rg16, XY01),
        Format::Rg16Snorm => (T::Rg16Snorm, XY01),
        Format::Rg16Uint => (T::Rg16Ui, XY01),
        Format::Rg16Sint => (T::Rg16I, XY01),
        Format::Rg16Float => (T::Rg16F, XY01),
        Format::Rgba8Unorm | Format::Rgba8UnormSrgb => (T::Rgba8, XYZW),
        Format::Rgba8Snorm => (T::Rgba8Snorm, XYZW),
        Format::Rgba8Uint => (T::Rgba8Ui, XYZW),
        Format::Rgba8Sint => (T::Rgba8I, XYZW),
        Format::Bgra8Unorm | Format::Bgra8UnormSrgb => (T::Rgba8, ZYXW),
        Format::Rgb10A2Unorm => (T::Rgb10A2, XYZW),
        Format::Rgb10A2Uint => (T::Rgb10A2Ui, XYZW),
        Format::Rg11B10Float => (T::R11fG11fB10f, XYZ1),
        Format::Rgb9E5Float => (T::Rgb9E5, XYZ1),
        Format::Rg32Uint => (T::Rg32Ui, XY01),
        Format::Rg32Sint => (T::Rg32I, XY01),
        Format::Rg32Float => (T::Rg32F, XY01),
        Format::Rgba16Unorm => (T::Rgba16, XYZW),
        Format::Rgba16Snorm => (T::Rgba16Snorm, XYZW),
        Format::Rgba16Uint => (T::Rgba16Ui, XYZW),
        Format::Rgba16Sint => (T::Rgba16I, XYZW),
        Format::Rgba16Float => (T::Rgba16F, XYZW),
        Format::Rgba32Uint => (T::Rgba32Ui, XYZW),
        Format::Rgba32Sint => (T::Rgba32I, XYZW),
        Format::Rgba32Float => (T::Rgba32F, XYZW),
        // No colour type holds a 24-bit depth.
        Format::Depth24PlusStencil8 => (T::Depth24X8, X001),
        // The TMU holds no stencil apart from a depth, and no 32-bit depth
        // beside one.
        Format::Stencil8 | Format::Depth32FloatStencil8 => return None,
    };
    Some(Texture { ty, swizzle })
}

impl Texture {
    /// How the TMU reads `aspects` of `format`: a depth-stencil format's
    /// depth where both are named, its stencil as the low byte of each texel.
    /// `None` for a format it reads no texture of.
    #[must_use]
    pub const fn of(format: Format, aspects: Aspects) -> Option<Self> {
        let Some(texture) = info(format) else {
            return None;
        };
        if matches!(format, Format::Depth24PlusStencil8)
            && aspects.bits() == Aspects::STENCIL.bits()
        {
            return Some(Self {
                ty: TextureType::Rgba8Ui,
                swizzle: [Swizzle::Red, Swizzle::Zero, Swizzle::Zero, Swizzle::One],
            });
        }
        Some(texture)
    }

    /// How the TMU compares a reference with `aspects` of `format`: its depth
    /// type, the one type a comparison reads. `None` where they name no
    /// depth.
    #[must_use]
    pub const fn compared(format: Format, aspects: Aspects) -> Option<Self> {
        let ty = match format {
            Format::Depth16Unorm => TextureType::DepthComp16,
            Format::Depth32Float => TextureType::DepthComp32F,
            Format::Depth24PlusStencil8 => TextureType::Depth24X8,
            _ => return None,
        };
        if aspects.bits() & Aspects::DEPTH.bits() == 0 {
            return None;
        }
        let Some(read) = info(format) else {
            return None;
        };
        Some(Self {
            ty,
            swizzle: read.swizzle,
        })
    }
}

/// What a comparison's reference becomes before the TMU is given it
/// (`plans/GPU.md` GP9.7 decision 13). The TMU compares it with a code as its
/// depth type reads it, so a reference is held to its format's range and
/// carried into that reading. A reference equal to a code's depth then meets
/// the code exactly.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Reference {
    /// What it is multiplied by: what all ones reads as through the depth
    /// type.
    pub scale: f32,
    /// The least it is then held to.
    pub floor: f32,
    /// The most it is then held to.
    pub ceiling: f32,
}

impl Reference {
    /// How a comparison of `aspects` of `format` is given its reference.
    /// `None` where they name no depth.
    #[must_use]
    pub const fn of(format: Format, aspects: Aspects) -> Option<Self> {
        let Some(compared) = Texture::compared(format, aspects) else {
            return None;
        };
        Some(match compared.ty.depth_bits() {
            Some(bits) => {
                let scale = all_ones_read(bits);
                Self {
                    scale,
                    floor: 0.0,
                    ceiling: scale,
                }
            }
            None => Self {
                scale: 1.0,
                floor: f32::NEG_INFINITY,
                ceiling: f32::INFINITY,
            },
        })
    }
}

/// All ones of `bits` bits read over 2^bits: one less 2^-bits, which halving
/// reaches exactly.
const fn all_ones_read(bits: u32) -> f32 {
    let mut step = 1.0f32;
    let mut halved = 0;
    while halved < bits {
        step *= 0.5;
        halved += 1;
    }
    1.0 - step
}

/// The bytes a texel of `format` takes in an image the TMU reads, every
/// aspect included; `None` for a format it holds no image of.
#[must_use]
pub const fn texel_bytes(format: Format) -> Option<TexelBytes> {
    match info(format) {
        Some(texture) => Some(texture.ty.texel_bytes()),
        None => None,
    }
}

/// A level the TMU reads as UIF: its column padding, and whether its odd
/// columns are swizzled.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Uif {
    /// Whether every other column's rows are swizzled.
    pub xor: bool,
    /// The UIF block rows padding each column.
    pub pad: u32,
}

/// A texture state: what the TMU reads of a view's or texel buffer's texels.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TextureState {
    /// The address of the first level of the first layer seen, a multiple of
    /// 64: the TMU finds every other level from it.
    pub base: u32,
    /// The bytes from one layer to the next, or for a 3D image from one slice
    /// of its first level to the next: a multiple of 64.
    pub array_stride: u32,
    /// The first level's texels across.
    pub width: u32,
    /// Its texels down.
    pub height: u32,
    /// Its slices, or the layers seen.
    pub depth: u32,
    /// How its texels are read.
    pub texture: Texture,
    /// Whether its colour is sRGB-encoded.
    pub srgb: bool,
    /// The first level seen.
    pub base_level: u32,
    /// The last.
    pub max_level: u32,
    /// The first level's UIF tiling, where it is UIF.
    pub uif: Option<Uif>,
}

/// The words of a texture or sampler state.
pub const STATE_WORDS: usize = 6;

/// A texture or sampler state as memory holds it, each word little-endian.
pub type StateWords = [u32; STATE_WORDS];

/// The bits of a state: three 64-bit words, each field in one.
type Bits = [u64; STATE_WORDS / 2];

/// A general access's configuration word's fields — the type of its data, its
/// operation, and whether it is made for covered lanes alone, not for each
/// whole quad holding one — and the bits past them, each set.
pub(crate) const ACCESS_TYPE: Field<3, u32> = Field::new(0);
pub(crate) const ACCESS_OP: Field<4, u32> = Field::new(3);
pub(crate) const ACCESS_PER_LANE: Field<1, u32> = Field::new(7);
pub(crate) const ACCESS_PAST: u32 = 0xffff_ff00;

/// The bytes of the block an access of several words stays in: past its end one
/// comes round to its start (Mesa's `mem_vectorize_callback`).
pub(crate) const ACCESS_BLOCK_BYTES: u32 = 16;

/// The most bytes, a power of two, that every step of `stride` keeps a byte's place
/// in its block over: a block's where each is a whole number of them.
pub(crate) const fn block_step(stride: u32) -> u32 {
    1 << (stride | ACCESS_BLOCK_BYTES).trailing_zeros()
}

/// How far into its block a byte `offset` from a block's start lies.
#[allow(clippy::cast_possible_truncation)] // less than a block
pub(crate) const fn block_phase(offset: u32) -> u8 {
    (offset % ACCESS_BLOCK_BYTES) as u8
}

/// What a general access moves of a lane, each by its code in
/// [`ACCESS_TYPE`] (Mesa's `GENERAL_TMU_LOOKUP_TYPE`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub(crate) enum AccessType {
    /// Two words.
    Pair = 2,
    /// Three.
    Three = 3,
    /// Four.
    Four = 4,
    /// Two bytes, a word's low half, its high half clear once loaded.
    Half = 6,
    /// A word.
    Word = 7,
}

impl AccessType {
    /// Its code.
    pub(crate) const fn code(self) -> u32 {
        self as u32
    }

    /// The type `code` names, of those there are.
    pub(crate) const fn of(code: u32) -> Option<Self> {
        Some(match code {
            2 => Self::Pair,
            3 => Self::Three,
            4 => Self::Four,
            6 => Self::Half,
            7 => Self::Word,
            _ => return None,
        })
    }

    /// The words it takes of a lane, or gives one.
    pub(crate) const fn words(self) -> u8 {
        match self {
            Self::Half | Self::Word => 1,
            Self::Pair => 2,
            Self::Three => 3,
            Self::Four => 4,
        }
    }
}

/// A lookup's first configuration word's mask of the channels it returns,
/// below its texture state's address (Mesa's `V3D_TMU_CONFIG_P0`).
pub(crate) const P0_RETURNED: Field<4, u32> = Field::new(0);
/// A lookup's second configuration word's fields, below its sampler state's
/// address: 32-bit returns, coordinates counting texels, the per-pixel mask.
pub(crate) const P1_WORDS32: Field<1, u32> = Field::new(0);
pub(crate) const P1_UNNORMALIZED: Field<1, u32> = Field::new(1);
pub(crate) const P1_PER_PIXEL: Field<1, u32> = Field::new(2);
/// A lookup's third configuration word's fields: its level of detail off,
/// the component a gather returns, a gather, each axis's offset, the
/// operation, and its level of detail answered in place of the texture.
pub(crate) const P2_AUTOLOD_OFF: Field<1, u32> = Field::new(1);
pub(crate) const P2_COMPONENT: Field<2, u32> = Field::new(5);
pub(crate) const P2_GATHER: Field<1, u32> = Field::new(7);
pub(crate) const P2_OFFSETS: [Field<4, u32>; 3] = [Field::new(8), Field::new(12), Field::new(16)];
pub(crate) const P2_OP: Field<4, u32> = Field::new(20);
pub(crate) const P2_LEVEL_QUERY: Field<1, u32> = Field::new(24);

/// The bits of P1 below its sampler state's address.
pub(crate) const P1_FLAGS: u32 = P1_WORDS32.mask() | P1_UNNORMALIZED.mask() | P1_PER_PIXEL.mask();

/// The operation of a lookup rather than an atomic.
pub(crate) const LOOKUP_OP: u32 = 15;

/// The bits each of the three offsets of a lane's `tmuoff` word takes.
pub(crate) const OFFSET_BITS: u32 = 4;

/// A lookup's first configuration word: the texture state at `address`, and
/// the mask of the four channels it returns.
#[must_use]
pub fn texture_word(address: u32, channels: u8) -> u32 {
    address | P0_RETURNED.put(u32::from(channels))
}

/// A lookup's second configuration word: the sampler state at `address` —
/// none at zero — and 32-bit returns, whether its coordinates count texels,
/// and whether it is made for whole quads, not covered lanes alone.
#[must_use]
pub fn sampler_word(address: u32, unnormalized: bool, quads: bool) -> u32 {
    address
        | P1_WORDS32.put(1)
        | P1_UNNORMALIZED.put(u32::from(unnormalized))
        | P1_PER_PIXEL.put(u32::from(!quads))
}

const TSS_SRGB: Field<1> = Field::new(3);
const TSS_BASE: Field<32> = Field::new(0);
const TSS_ARRAY_STRIDE: Field<26> = Field::new(32);
const TSS_WIDTH_LOW: Field<6> = Field::new(58);
const TSS_WIDTH_HIGH: Field<8> = Field::new(0);
const TSS_HEIGHT: Field<14> = Field::new(8);
const TSS_DEPTH: Field<14> = Field::new(22);
const TSS_TYPE: Field<7> = Field::new(36);
const TSS_EXTENDED: Field<1> = Field::new(43);
const TSS_SWIZZLE: [Field<3>; 4] = [
    Field::new(44),
    Field::new(47),
    Field::new(50),
    Field::new(53),
];
const TSS_MAX_LEVEL: Field<4> = Field::new(56);
const TSS_BASE_LEVEL: Field<4> = Field::new(60);
const TSS_UB_PAD: Field<4> = Field::new(0);
const TSS_XOR: Field<1> = Field::new(4);
const TSS_STRICTLY_UIF: Field<1> = Field::new(6);

/// What the base address shares its first byte with: flags in its low bits.
pub(crate) const BASE_ALIGNMENT: u32 = 64;

/// The most texels a texel buffer's state holds, its width field's bits and
/// its height field's above them.
pub(crate) const MAX_ROW_TEXELS: u32 = (1 << (2 * SIZE_BITS)) - 1;

/// The bits a [`TextureType::Depth24X8`] texel's depth lies above: its
/// stencil's.
pub const DEPTH24_SHIFT: u32 = 8;

/// The code of a [`TextureType::Depth24X8`] texel's depth of one.
pub const DEPTH24_ONE: u32 = 0x00ff_ffff;

/// The bits of a [`TextureType::Depth24X8`] texel holding `depth`, clamped
/// into `0.0..=1.0` and rounded to the nearest code, a half up, as
/// `lib/gpu` rounds every unsigned normalised value, a NaN nought; its
/// stencil nought.
#[must_use]
pub fn depth24(depth: f32) -> u32 {
    let clamped = f64::from(depth.clamp(0.0, 1.0));
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped into 0..=1 first, so the code is within 24 bits; a NaN casts to nought"
    )]
    let code = (clamped * f64::from(DEPTH24_ONE) + 0.5) as u32;
    code << DEPTH24_SHIFT
}

/// What the array stride counts in.
const ARRAY_STRIDE_UNIT: u32 = 64;

/// The bits a size field holds.
const SIZE_BITS: u32 = 14;

/// `value` in `field`, or `None` past its width.
const fn put<const WIDTH: u32>(field: Field<WIDTH>, value: u32) -> Option<u64> {
    if Field::<WIDTH, u64>::holds(value) {
        Some(field.put(value))
    } else {
        None
    }
}

/// The six little-endian words of `bits`.
#[allow(clippy::cast_possible_truncation)] // each half of a 64-bit word
const fn words(bits: Bits) -> StateWords {
    [
        bits[0] as u32,
        (bits[0] >> 32) as u32,
        bits[1] as u32,
        (bits[1] >> 32) as u32,
        bits[2] as u32,
        (bits[2] >> 32) as u32,
    ]
}

/// The bits six little-endian words hold.
#[cfg(any(test, feature = "test-support"))]
const fn bits_of(words: StateWords) -> Bits {
    [
        (words[1] as u64) << 32 | words[0] as u64,
        (words[3] as u64) << 32 | words[2] as u64,
        (words[5] as u64) << 32 | words[4] as u64,
    ]
}

impl TextureState {
    /// Its 24 bytes, as six little-endian words; `None` for an address or
    /// stride off its alignment or a field past its width.
    #[must_use]
    pub fn pack(&self) -> Option<StateWords> {
        if !self.base.is_multiple_of(BASE_ALIGNMENT)
            || !self.array_stride.is_multiple_of(ARRAY_STRIDE_UNIT)
            || self.width >> SIZE_BITS != 0
        {
            return None;
        }
        let (strictly_uif, xor, pad) = match self.uif {
            Some(uif) => (1, u32::from(uif.xor), uif.pad),
            None => (0, 0, 0),
        };
        let mut bits: Bits = [
            TSS_BASE.put(self.base)
                | put(TSS_SRGB, u32::from(self.srgb))?
                | put(TSS_ARRAY_STRIDE, self.array_stride / ARRAY_STRIDE_UNIT)?
                | TSS_WIDTH_LOW.put(self.width),
            TSS_WIDTH_HIGH.put(self.width >> 6)
                | put(TSS_HEIGHT, self.height)?
                | put(TSS_DEPTH, self.depth)?
                | put(TSS_TYPE, self.texture.ty.code())?
                | put(TSS_EXTENDED, strictly_uif)?
                | put(TSS_MAX_LEVEL, self.max_level)?
                | put(TSS_BASE_LEVEL, self.base_level)?,
            put(TSS_UB_PAD, pad)? | put(TSS_XOR, xor)? | put(TSS_STRICTLY_UIF, strictly_uif)?,
        ];
        for (field, swizzle) in TSS_SWIZZLE.iter().zip(self.texture.swizzle) {
            bits[1] |= field.put(swizzle.code());
        }
        Some(words(bits))
    }

    /// The state `words` pack, as the TMU reads it; `None` for a code no
    /// field holds or a bit no state of the driver's sets.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn unpack(words: StateWords) -> Option<Self> {
        let bits = bits_of(words);
        let mut swizzle = [Swizzle::Zero; 4];
        for (slot, field) in swizzle.iter_mut().zip(TSS_SWIZZLE) {
            *slot = Swizzle::from_code(field.get(bits[1]))?;
        }
        let state = Self {
            base: TSS_BASE.get(bits[0]) & !(BASE_ALIGNMENT - 1),
            array_stride: TSS_ARRAY_STRIDE
                .get(bits[0])
                .checked_mul(ARRAY_STRIDE_UNIT)?,
            width: TSS_WIDTH_HIGH.get(bits[1]) << 6 | TSS_WIDTH_LOW.get(bits[0]),
            height: TSS_HEIGHT.get(bits[1]),
            depth: TSS_DEPTH.get(bits[1]),
            texture: Texture {
                ty: TextureType::from_code(TSS_TYPE.get(bits[1]))?,
                swizzle,
            },
            srgb: TSS_SRGB.get(bits[0]) != 0,
            base_level: TSS_BASE_LEVEL.get(bits[1]),
            max_level: TSS_MAX_LEVEL.get(bits[1]),
            uif: (TSS_STRICTLY_UIF.get(bits[2]) != 0).then(|| Uif {
                xor: TSS_XOR.get(bits[2]) != 0,
                pad: TSS_UB_PAD.get(bits[2]),
            }),
        };
        (state.pack()? == words).then_some(state)
    }

    /// A row's texels as a fetch reads them: the width field's, the height
    /// field's above them.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub const fn row_texels(&self) -> u32 {
        self.width | self.height << SIZE_BITS
    }

    /// The state of a view of `desc` of an image of `image` laid out as
    /// `layout` at `address`, as a lookup naming a record of `kind` reads it:
    /// a texel access seeing a cube array's layers rather than its cubes, a
    /// comparison the view's depth type. `None` for a kind no view holds a
    /// state of, a format or aspect the TMU reads no texture of that way, or
    /// an address it cannot reach.
    #[must_use]
    pub fn of_view(
        (layout, address): (&ImageLayout, u32),
        image: &ImageDesc,
        desc: &ImageViewDesc,
        kind: RecordKind,
    ) -> Option<Self> {
        let range = desc.range;
        let texture = match kind {
            RecordKind::Sampled | RecordKind::Texels => Texture::of(desc.format, range.aspects),
            RecordKind::Compared => Texture::compared(desc.format, range.aspects),
            RecordKind::Sampler => None,
        }?;
        let first = layout.levels().first()?;
        let (array_stride, depth) = if image.dimension == ImageDimension::D3 {
            (first.slice_bytes, image.extent.depth)
        } else if desc.dimension == ViewDimension::CubeArray && kind != RecordKind::Texels {
            (layout.layer_stride(), range.layers / 6)
        } else {
            (layout.layer_stride(), range.layers)
        };
        let base =
            u64::from(address) + first.offset + u64::from(range.base_layer) * layout.layer_stride();
        // A 1D image's height is the high bits of a width wider than the
        // field, which a texel fetch alone reads.
        let height = if image.dimension == ImageDimension::D1 {
            first.width >> SIZE_BITS
        } else {
            first.height
        };
        let uif = matches!(first.tiling, MemoryFormat::Uif | MemoryFormat::UifXor).then_some(Uif {
            xor: first.tiling == MemoryFormat::UifXor,
            pad: first.column_pad,
        });
        Some(Self {
            base: u32::try_from(base).ok()?,
            array_stride: u32::try_from(array_stride).ok()?,
            width: first.width & ((1 << SIZE_BITS) - 1),
            height,
            depth,
            texture,
            srgb: desc.format.is_srgb(),
            base_level: range.base_level,
            max_level: range.base_level.checked_add(range.levels.checked_sub(1)?)?,
            uif,
        })
    }

    /// The state of a texel buffer of `elements` texels of `aspects` of
    /// `format` at `address`: a raster row whose width the width and height
    /// fields hold between them. `None` for a format or aspect the TMU reads
    /// no texture of, or more texels than the fields hold.
    #[must_use]
    pub fn of_texels(
        address: u32,
        elements: u32,
        (format, aspects): (Format, Aspects),
    ) -> Option<Self> {
        if elements > MAX_ROW_TEXELS {
            return None;
        }
        Some(Self {
            base: address,
            array_stride: 0,
            width: elements & ((1 << SIZE_BITS) - 1),
            height: elements >> SIZE_BITS,
            depth: 1,
            texture: Texture::of(format, aspects)?,
            srgb: format.is_srgb(),
            base_level: 0,
            max_level: 0,
            uif: None,
        })
    }
}

/// What a coordinate outside a texture addresses.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Wrap {
    /// The texture again.
    Repeat,
    /// The nearest edge.
    Clamp,
    /// The texture mirrored at each edge.
    Mirror,
    /// The border colour.
    Border,
    /// The texture mirrored once, then the nearest edge.
    MirrorOnce,
}

coded!(Wrap {
    Repeat = 0,
    Clamp = 1,
    Mirror = 2,
    Border = 3,
    MirrorOnce = 4,
});

impl Wrap {
    const fn of(mode: AddressMode) -> Self {
        match mode {
            AddressMode::Repeat => Self::Repeat,
            AddressMode::MirroredRepeat => Self::Mirror,
            AddressMode::ClampToEdge => Self::Clamp,
            AddressMode::MirrorClampToEdge => Self::MirrorOnce,
            AddressMode::ClampToBorder => Self::Border,
        }
    }
}

/// The colour a border wrap reads.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Border {
    /// Every channel zero.
    Zero,
    /// Colour zero, alpha one.
    OpaqueBlack,
    /// Every channel one.
    One,
}

coded!(Border {
    Zero = 0,
    OpaqueBlack = 1,
    One = 2,
});

/// A sampler state: how the TMU filters, wraps and picks a level.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct SamplerState {
    /// Whether a magnified texture is sampled nearest.
    pub mag_nearest: bool,
    /// Whether a minified one is.
    pub min_nearest: bool,
    /// Whether the nearest level is sampled rather than two blended.
    pub mip_nearest: bool,
    /// The most places along a footprint's longer side it averages, where it
    /// filters anisotropically: 2, 4, 8 or 16 for codes 0 to 3.
    pub anisotropy: Option<u32>,
    /// The comparison a depth reference makes.
    pub compare: CompareOp,
    /// The least level of detail sampled, from zero to fifteen.
    pub min_lod: f32,
    /// The greatest.
    pub max_lod: f32,
    /// Added to the level of detail.
    pub bias: f32,
    /// How each of `s`, `t` and `r` wraps.
    pub wrap: [Wrap; 3],
    /// What a border wrap reads.
    pub border: Border,
}

const SAMPLER_MAG_NEAREST: Field<1> = Field::new(0);
const SAMPLER_MIN_NEAREST: Field<1> = Field::new(1);
const SAMPLER_MIP_NEAREST: Field<1> = Field::new(2);
const SAMPLER_ANISOTROPY: Field<1> = Field::new(3);
const SAMPLER_COMPARE: Field<3> = Field::new(4);
const SAMPLER_MIN_LOD: Field<12> = Field::new(8);
const SAMPLER_MAX_LOD: Field<12> = Field::new(20);
const SAMPLER_BIAS: Field<16> = Field::new(32);
const SAMPLER_WRAP: [Field<3>; 3] = [Field::new(48), Field::new(51), Field::new(54)];
const SAMPLER_BORDER: Field<3> = Field::new(58);
const SAMPLER_MAX_ANISOTROPY: Field<2> = Field::new(61);

/// A level of detail or bias of one, as its fixed-point code holds it.
const FIXED_ONE: u16 = 1 << 8;

/// The greatest level of detail the TMU clamps to, as Mesa states it.
const MAX_LOD: f32 = 15.0;

/// `value` in `WIDTH` fixed-point bits of eight fraction bits, rounded half
/// away from zero as Mesa's packer rounds; `None` past what they hold, signed
/// where `signed`.
fn fixed<const WIDTH: u32>(field: Field<WIDTH>, value: f32, signed: bool) -> Option<u64> {
    // Exact: a single scaled by a power of two, held in a double.
    let scaled = f64::from(value) * f64::from(FIXED_ONE);
    // Within any field's range, so the cast below is exact; NaN is not.
    if !(-65_536.0..=65_536.0).contains(&scaled) {
        return None;
    }
    #[allow(
        clippy::cast_possible_truncation,
        reason = "a value held within an i32 above, truncated toward zero"
    )]
    let whole = scaled as i32;
    let rest = scaled - f64::from(whole);
    let code = if rest >= 0.5 {
        whole + 1
    } else if rest <= -0.5 {
        whole - 1
    } else {
        whole
    };
    let (least, most) = if signed {
        (-(1 << (WIDTH - 1)), (1 << (WIDTH - 1)) - 1)
    } else {
        (0, (1 << WIDTH) - 1)
    };
    if !(least..=most).contains(&code) {
        return None;
    }
    // Its two's complement, which `put` holds to the field's width.
    Some(field.put(code.cast_unsigned()))
}

impl SamplerState {
    /// The state of a sampler of `desc`: its levels of detail clamped to the
    /// TMU's, a comparison of none never passing.
    #[must_use]
    pub fn of(desc: &SamplerDesc) -> Self {
        let anisotropy = (desc.max_anisotropy > 1).then_some(match desc.max_anisotropy {
            9.. => 3,
            5..=8 => 2,
            3..=4 => 1,
            _ => 0,
        });
        Self {
            mag_nearest: desc.mag_filter == Filter::Nearest,
            min_nearest: desc.min_filter == Filter::Nearest,
            mip_nearest: desc.mipmap_filter == Filter::Nearest,
            anisotropy,
            compare: desc.compare.unwrap_or(CompareOp::Never),
            min_lod: desc.lod_min.clamp(0.0, MAX_LOD),
            max_lod: desc.lod_max.clamp(0.0, MAX_LOD),
            bias: desc.lod_bias,
            wrap: desc.address.map(Wrap::of),
            border: match desc.border {
                BorderColor::TransparentBlack => Border::Zero,
                BorderColor::OpaqueBlack => Border::OpaqueBlack,
                BorderColor::OpaqueWhite => Border::One,
            },
        }
    }

    /// Its 24 bytes, as six little-endian words: no border colour of its own
    /// follows. `None` for a field past its width.
    #[must_use]
    pub fn pack(&self) -> Option<StateWords> {
        let (anisotropic, most) = match self.anisotropy {
            Some(code) => (1, code),
            None => (0, 0),
        };
        let mut word = SAMPLER_MAG_NEAREST.put(u32::from(self.mag_nearest))
            | SAMPLER_MIN_NEAREST.put(u32::from(self.min_nearest))
            | SAMPLER_MIP_NEAREST.put(u32::from(self.mip_nearest))
            | SAMPLER_ANISOTROPY.put(anisotropic)
            | put(SAMPLER_MAX_ANISOTROPY, most)?
            | SAMPLER_COMPARE.put(self.compare.code())
            | fixed(SAMPLER_MIN_LOD, self.min_lod, false)?
            | fixed(SAMPLER_MAX_LOD, self.max_lod, false)?
            | fixed(SAMPLER_BIAS, self.bias, true)?
            | SAMPLER_BORDER.put(self.border.code());
        for (field, wrap) in SAMPLER_WRAP.iter().zip(self.wrap) {
            word |= field.put(wrap.code());
        }
        Some(words([word, 0, 0]))
    }

    /// The most places along a footprint's longer side it averages.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn probes(&self) -> u32 {
        self.anisotropy.map_or(1, |code| 2 << code)
    }

    /// The state `words` pack, as the TMU reads it; `None` for a code no
    /// field holds or a bit no state of the driver's sets.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn unpack(words: StateWords) -> Option<Self> {
        let [word, ..] = bits_of(words);
        let lod = |field: Field<12>| {
            u16::try_from(field.get(word))
                .ok()
                .map(|code| f32::from(code) / f32::from(FIXED_ONE))
        };
        let mut wrap = [Wrap::Repeat; 3];
        for (slot, field) in wrap.iter_mut().zip(SAMPLER_WRAP) {
            *slot = Wrap::from_code(field.get(word))?;
        }
        let state = Self {
            mag_nearest: SAMPLER_MAG_NEAREST.get(word) != 0,
            min_nearest: SAMPLER_MIN_NEAREST.get(word) != 0,
            mip_nearest: SAMPLER_MIP_NEAREST.get(word) != 0,
            anisotropy: (SAMPLER_ANISOTROPY.get(word) != 0)
                .then(|| SAMPLER_MAX_ANISOTROPY.get(word)),
            compare: CompareOp::from_code(SAMPLER_COMPARE.get(word))?,
            min_lod: lod(SAMPLER_MIN_LOD)?,
            max_lod: lod(SAMPLER_MAX_LOD)?,
            bias: f32::from(u16::try_from(SAMPLER_BIAS.get(word)).ok()?.cast_signed())
                / f32::from(FIXED_ONE),
            wrap,
            border: Border::from_code(SAMPLER_BORDER.get(word))?,
        };
        (state.pack()? == words).then_some(state)
    }
}

// The TMU's comparisons, and the tile buffer's.
coded!(CompareOp {
    Never = 0,
    Less = 1,
    Equal = 2,
    LessOrEqual = 3,
    Greater = 4,
    NotEqual = 5,
    GreaterOrEqual = 6,
    Always = 7,
});

#[cfg(test)]
#[path = "texture_tests.rs"]
mod tests;
