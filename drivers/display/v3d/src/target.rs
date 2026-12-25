//! How the tile buffer holds each format it renders (`plans/GPU.md` GP9.8
//! decision 11): what a tile's loads and stores move its texels as, and what
//! each of its pixels takes. The forms are Mesa's `v3dv`'s (MIT), whose own
//! tables the tests hold them to.

use tairix_gpu::{Blend, BlendFactor, BlendOp, Format};

use crate::cl::{Bpp, Clamp, DepthType, ImageFormat, InternalType, TargetFormat};

/// How a tile holds a colour attachment.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ColourForm {
    /// Its texels in memory.
    pub image: ImageFormat,
    /// Whether they lie blue first.
    pub blue_first: bool,
    /// Its pixels in the tile.
    pub target: TargetFormat,
}

/// Eight-bit unsigned normalised channels.
const UNORM8: TargetFormat = held(Bpp::Bits32, InternalType::Unorm8, Clamp::None);

/// Half floats of four channels, whichever its texel holds: a fragment's alpha
/// is blended by where its texel keeps none.
const HALVES: TargetFormat = held(Bpp::Bits64, InternalType::F16, Clamp::None);

/// Half floats of a normalised format wider than the tile holds as one.
const NORMALISED_HALVES: TargetFormat = held(Bpp::Bits64, InternalType::F16, Clamp::Norm);

/// Half floats of a format of unsigned ones.
const UNSIGNED_HALVES: TargetFormat = held(Bpp::Bits64, InternalType::F16, Clamp::Positive);

const fn held(bpp: Bpp, kind: InternalType, clamp: Clamp) -> TargetFormat {
    TargetFormat { bpp, kind, clamp }
}

/// Integers of `kind`, held to their format's range.
const fn integers(bpp: Bpp, kind: InternalType) -> TargetFormat {
    held(bpp, kind, Clamp::Int)
}

/// 32-bit floats.
const fn singles(bpp: Bpp) -> TargetFormat {
    held(bpp, InternalType::F32, Clamp::None)
}

impl TargetFormat {
    /// The colour format whose texel is its pixel, word for word; `None` for
    /// channels no pixel of its bits holds.
    #[must_use]
    pub const fn texel(self) -> Option<Format> {
        use Bpp::{Bits128, Bits32, Bits64};
        use InternalType as T;
        Some(match (self.kind, self.bpp) {
            (T::Unorm8, Bits32) => Format::Rgba8Unorm,
            (T::U8, Bits32) => Format::Rgba8Uint,
            (T::I8, Bits32) => Format::Rgba8Sint,
            (T::F16, Bits32) => Format::Rg16Float,
            (T::F16, Bits64) => Format::Rgba16Float,
            (T::U16, Bits32) => Format::Rg16Uint,
            (T::U16, Bits64) => Format::Rgba16Uint,
            (T::I16, Bits32) => Format::Rg16Sint,
            (T::I16, Bits64) => Format::Rgba16Sint,
            (T::F32, Bits32) => Format::R32Float,
            (T::F32, Bits64) => Format::Rg32Float,
            (T::F32, Bits128) => Format::Rgba32Float,
            (T::U32, Bits32) => Format::R32Uint,
            (T::U32, Bits64) => Format::Rg32Uint,
            (T::U32, Bits128) => Format::Rgba32Uint,
            (T::I32, Bits32) => Format::R32Sint,
            (T::I32, Bits64) => Format::Rg32Sint,
            (T::I32, Bits128) => Format::Rgba32Sint,
            _ => return None,
        })
    }
}

impl ColourForm {
    /// How a tile holds a colour attachment of `format`; `None` for one it
    /// renders none of.
    #[must_use]
    pub const fn of(format: Format) -> Option<Self> {
        use Bpp::{Bits128, Bits32, Bits64};
        use ImageFormat as I;
        use InternalType as T;
        let (image, target) = match format {
            Format::R8Unorm => (I::R8, UNORM8),
            Format::Rg8Unorm => (I::Rg8, UNORM8),
            Format::Rgba8Unorm | Format::Bgra8Unorm => (I::Rgba8, UNORM8),
            Format::Rgba8UnormSrgb | Format::Bgra8UnormSrgb => (I::Srgb8Alpha8, NORMALISED_HALVES),
            Format::Rgb10A2Unorm => (I::Rgb10A2, NORMALISED_HALVES),
            Format::Rg11B10Float => (I::R11fG11fB10f, UNSIGNED_HALVES),
            Format::R16Float => (I::R16F, HALVES),
            Format::Rg16Float => (I::Rg16F, HALVES),
            Format::Rgba16Float => (I::Rgba16F, HALVES),
            Format::R8Uint => (I::R8Ui, integers(Bits32, T::U8)),
            Format::Rg8Uint => (I::Rg8Ui, integers(Bits32, T::U8)),
            Format::Rgba8Uint => (I::Rgba8Ui, integers(Bits32, T::U8)),
            Format::R8Sint => (I::R8I, integers(Bits32, T::I8)),
            Format::Rg8Sint => (I::Rg8I, integers(Bits32, T::I8)),
            Format::Rgba8Sint => (I::Rgba8I, integers(Bits32, T::I8)),
            Format::R16Uint => (I::R16Ui, integers(Bits32, T::U16)),
            Format::Rg16Uint => (I::Rg16Ui, integers(Bits32, T::U16)),
            Format::Rgba16Uint => (I::Rgba16Ui, integers(Bits64, T::U16)),
            Format::Rgb10A2Uint => (I::Rgb10A2Ui, integers(Bits64, T::U16)),
            Format::R16Sint => (I::R16I, integers(Bits32, T::I16)),
            Format::Rg16Sint => (I::Rg16I, integers(Bits32, T::I16)),
            Format::Rgba16Sint => (I::Rgba16I, integers(Bits64, T::I16)),
            Format::R32Uint => (I::R32Ui, integers(Bits32, T::U32)),
            Format::Rg32Uint => (I::Rg32Ui, integers(Bits64, T::U32)),
            Format::Rgba32Uint => (I::Rgba32Ui, integers(Bits128, T::U32)),
            Format::R32Sint => (I::R32I, integers(Bits32, T::I32)),
            Format::Rg32Sint => (I::Rg32I, integers(Bits64, T::I32)),
            Format::Rgba32Sint => (I::Rgba32I, integers(Bits128, T::I32)),
            Format::R32Float => (I::R32F, singles(Bits32)),
            Format::Rg32Float => (I::Rg32F, singles(Bits64)),
            Format::Rgba32Float => (I::Rgba32F, singles(Bits128)),
            // The tile holds no signed or 16-bit normalised channel, nor a
            // shared exponent.
            Format::R8Snorm
            | Format::Rg8Snorm
            | Format::Rgba8Snorm
            | Format::R16Unorm
            | Format::R16Snorm
            | Format::Rg16Unorm
            | Format::Rg16Snorm
            | Format::Rgba16Unorm
            | Format::Rgba16Snorm
            | Format::Rgb9E5Float
            | Format::Depth16Unorm
            | Format::Depth32Float
            | Format::Stencil8
            | Format::Depth32FloatStencil8
            | Format::Depth24PlusStencil8 => return None,
        };
        Some(Self {
            image,
            blue_first: matches!(format, Format::Bgra8Unorm | Format::Bgra8UnormSrgb),
            target,
        })
    }

    /// Whether it is blended into, and its samples averaged by the tile
    /// buffer: the kinds a fragment writes as half floats.
    #[must_use]
    pub const fn blends(&self) -> bool {
        self.target.floats()
    }

    /// Whether its channels are normalised: a blend into it is of values from
    /// nought to one.
    #[must_use]
    pub const fn normalised(&self) -> bool {
        matches!(self.target.kind, InternalType::Unorm8) || matches!(self.target.clamp, Clamp::Norm)
    }

    /// Whether the tile buffer's own blend by `blend`, which reads no alpha its
    /// texels lack, leaves what a texel would hold. A pixel held as its texel is
    /// always does. One held wider takes a fragment's colour held to the texel's
    /// range, and a blend leaving that range may be left past it.
    #[must_use]
    pub fn blends_by_tile(&self, blend: &Blend) -> bool {
        let (source, destination) = (blend.source_color, blend.destination_color);
        match self.target.clamp {
            Clamp::None => true,
            Clamp::Norm => {
                stays_normalised(blend.color, source, destination)
                    && stays_normalised(
                        blend.alpha,
                        of_alpha(blend.source_alpha),
                        of_alpha(blend.destination_alpha),
                    )
            }
            // No format of unsigned floats keeps an alpha.
            Clamp::Positive => stays_from_nought(blend.color, source, destination),
            Clamp::Int => false,
        }
    }
}

/// `factor` of alpha's own equation as a colour channel's would name it, the
/// channel then its own alpha.
const fn of_alpha(factor: BlendFactor) -> BlendFactor {
    match factor {
        BlendFactor::SourceAlpha => BlendFactor::SourceColor,
        BlendFactor::OneMinusSourceAlpha => BlendFactor::OneMinusSourceColor,
        BlendFactor::DestinationAlpha => BlendFactor::DestinationColor,
        BlendFactor::OneMinusDestinationAlpha => BlendFactor::OneMinusDestinationColor,
        BlendFactor::ConstantAlpha => BlendFactor::ConstantColor,
        BlendFactor::OneMinusConstantAlpha => BlendFactor::OneMinusConstantColor,
        BlendFactor::SourceAlphaSaturate => BlendFactor::One,
        factor => factor,
    }
}

/// Whether what `op` leaves of a channel's two values, each from nought to one
/// and scaled by `source` and `destination`, always lies there too.
fn stays_normalised(op: BlendOp, source: BlendFactor, destination: BlendFactor) -> bool {
    use BlendFactor as F;
    match op {
        BlendOp::Min | BlendOp::Max => true,
        // One term is at most what the other's factor leaves of one, a term
        // being no more than its value, nor than its factor; or each is a value
        // by one less it, a quarter at most.
        BlendOp::Add => {
            let shares = |first, second| match first {
                F::Zero => true,
                F::SourceAlphaSaturate => {
                    matches!(second, F::DestinationAlpha | F::OneMinusSourceAlpha)
                }
                first => rest_of(first) == Some(second),
            };
            shares(source, destination)
                || shares(destination, source)
                || destination == F::OneMinusSourceColor
                || source == F::OneMinusDestinationColor
                || (source, destination) == (F::OneMinusSourceColor, F::OneMinusDestinationColor)
        }
        // What is taken away is a share of what it is taken from.
        BlendOp::Subtract => {
            destination == F::Zero
                || destination == F::SourceColor && matches!(source, F::One | F::DestinationColor)
        }
        BlendOp::ReverseSubtract => {
            source == F::Zero
                || source == F::DestinationColor && matches!(destination, F::One | F::SourceColor)
        }
    }
}

/// Whether what `op` leaves of a channel's two values, each from nought up and
/// scaled by `source` and `destination`, always lies there too: nothing is
/// taken away, by an operation or by a factor that may be below nought, as the
/// blend's constant may.
fn stays_from_nought(op: BlendOp, source: BlendFactor, destination: BlendFactor) -> bool {
    use BlendFactor as F;
    let scales = |factor| {
        matches!(
            factor,
            F::Zero | F::One | F::SourceColor | F::SourceAlpha | F::DestinationColor
        )
    };
    match op {
        BlendOp::Min | BlendOp::Max => true,
        BlendOp::Add => scales(source) && scales(destination),
        BlendOp::Subtract => scales(source) && destination == F::Zero,
        BlendOp::ReverseSubtract => source == F::Zero && scales(destination),
    }
}

/// The factor that is one less what `factor`, one of a value, is.
const fn rest_of(factor: BlendFactor) -> Option<BlendFactor> {
    Some(match factor {
        BlendFactor::SourceColor => BlendFactor::OneMinusSourceColor,
        BlendFactor::DestinationColor => BlendFactor::OneMinusDestinationColor,
        BlendFactor::SourceAlpha => BlendFactor::OneMinusSourceAlpha,
        BlendFactor::DestinationAlpha => BlendFactor::OneMinusDestinationAlpha,
        BlendFactor::ConstantColor => BlendFactor::OneMinusConstantColor,
        BlendFactor::ConstantAlpha => BlendFactor::OneMinusConstantAlpha,
        _ => return None,
    })
}

/// How a tile holds a depth-stencil attachment.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DepthForm {
    /// Its texels in memory, every aspect included.
    pub image: ImageFormat,
    /// Its depths in the tile.
    pub depth: DepthType,
}

impl DepthForm {
    /// How a tile holds a depth-stencil attachment of `format`; `None` for
    /// one it renders none of.
    #[must_use]
    pub const fn of(format: Format) -> Option<Self> {
        let (image, depth) = match format {
            Format::Depth16Unorm => (ImageFormat::D16, DepthType::D16),
            Format::Depth32Float => (ImageFormat::D32F, DepthType::F32),
            Format::Depth24PlusStencil8 => (ImageFormat::D24S8, DepthType::D24),
            _ => return None,
        };
        Some(Self { image, depth })
    }
}

#[cfg(test)]
#[path = "target_tests.rs"]
mod tests;
