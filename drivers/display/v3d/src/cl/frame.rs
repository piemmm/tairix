//! The packets a frame is binned and rendered by: its size and tiles, what
//! its tile buffer holds and is cleared to, the list every tile runs, and the
//! tile's moves to and from memory.

#[cfg(any(test, feature = "test-support"))]
use super::{address_of, flag};
use super::{aligned, fit, minus_one, Address, Field, Payload, Unencodable, MAX_TARGETS};
use crate::field::{coded, Coded as _};

/// The list every tile of a frame runs: where it starts and ends.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct GenericTileList {
    /// Its first byte.
    pub start: Address,
    /// One past its last byte.
    pub end: Address,
}

const GTL_START: Field<32> = Field::new(0);
const GTL_END: Field<32> = Field::new(32);

impl Payload for GenericTileList {
    const BYTES: usize = 8;

    fn bits(&self) -> Result<u128, Unencodable> {
        Ok(GTL_START.put(self.start) | GTL_END.put(self.end))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        Some(Self {
            start: GTL_START.get(bits),
            end: GTL_END.get(bits),
        })
    }
}

/// A supertile of the frame.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SupertileCoordinates {
    /// Its column, in supertiles.
    pub column: u8,
    /// Its row, in supertiles.
    pub row: u8,
}

const ST_COLUMN: Field<8> = Field::new(0);
const ST_ROW: Field<8> = Field::new(8);

impl Payload for SupertileCoordinates {
    const BYTES: usize = 2;

    fn bits(&self) -> Result<u128, Unencodable> {
        Ok(ST_COLUMN.put(self.column.into()) | ST_ROW.put(self.row.into()))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        Some(Self {
            column: ST_COLUMN.byte(bits),
            row: ST_ROW.byte(bits),
        })
    }
}

/// A tile buffer's move to or from memory.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Transfer {
    /// The tile's buffer.
    pub buffer: TileBuffer,
    /// How the memory is laid out.
    pub memory: MemoryFormat,
    /// The texels' format in memory.
    pub format: ImageFormat,
    /// Whether they lie blue first.
    pub blue_first: bool,
    /// Which samples are moved.
    pub decimate: Decimate,
    /// How far one row of tiles lies from the next: a raster image's row in
    /// bytes, a UIF image's padded height in UIF blocks, and nought for any
    /// other. Below 2<sup>20</sup>.
    pub pitch: u32,
    /// The image's first byte.
    pub address: Address,
}

const MOVE_BUFFER: Field<4> = Field::new(0);
const MOVE_MEMORY: Field<3> = Field::new(4);
const MOVE_DECIMATE: Field<2> = Field::new(10);
const MOVE_FORMAT: Field<6> = Field::new(12);
const MOVE_BLUE_FIRST: Field<1> = Field::new(20);
const MOVE_PITCH: Field<20> = Field::new(28);
const MOVE_ADDRESS: Field<32> = Field::new(64);

/// The longest [`Transfer::pitch`].
pub const MAX_PITCH: u32 = (1 << 20) - 1;

/// The tile buffer a store of nothing names.
const BUFFER_NONE: u32 = 8;

const MOVE_BYTES: usize = 12;

impl Transfer {
    fn bits(&self) -> Result<u128, Unencodable> {
        Ok(MOVE_BUFFER.put(self.buffer.code()?)
            | MOVE_MEMORY.put(self.memory.code())
            | MOVE_DECIMATE.put(self.decimate.code())
            | MOVE_FORMAT.put(self.format.code())
            | MOVE_BLUE_FIRST.put(self.blue_first.into())
            | fit(MOVE_PITCH, self.pitch)?
            | MOVE_ADDRESS.put(self.address))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        Some(Self {
            buffer: TileBuffer::of(MOVE_BUFFER.get(bits))?,
            memory: MemoryFormat::from_code(MOVE_MEMORY.get(bits))?,
            format: ImageFormat::from_code(MOVE_FORMAT.get(bits))?,
            blue_first: flag(MOVE_BLUE_FIRST, bits),
            decimate: Decimate::from_code(MOVE_DECIMATE.get(bits))?,
            pitch: MOVE_PITCH.get(bits),
            address: MOVE_ADDRESS.get(bits),
        })
    }
}

/// One of the tile's buffers stored, or nothing: a tile's place in a list
/// that needs one.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Store(pub Option<Transfer>);

impl Payload for Store {
    const BYTES: usize = MOVE_BYTES;

    fn bits(&self) -> Result<u128, Unencodable> {
        match &self.0 {
            Some(transfer) => transfer.bits(),
            None => Ok(MOVE_BUFFER.put(BUFFER_NONE)),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        if MOVE_BUFFER.get(bits) == BUFFER_NONE {
            return Some(Self(None));
        }
        Transfer::of(bits).map(|transfer| Self(Some(transfer)))
    }
}

/// One of the tile's buffers loaded.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Load(pub Transfer);

impl Payload for Load {
    const BYTES: usize = MOVE_BYTES;

    fn bits(&self) -> Result<u128, Unencodable> {
        self.0.bits()
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        Transfer::of(bits).map(Self)
    }
}

/// A buffer of the tile.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TileBuffer {
    /// A render target, below [`MAX_TARGETS`].
    Colour(u8),
    /// Depth.
    Depth,
    /// Stencil.
    Stencil,
    /// Depth and stencil together.
    DepthStencil,
}

/// A tile buffer's code: a render target's number, or depth and stencil's.
const BUFFER_DEPTH: u32 = 9;
const BUFFER_STENCIL: u32 = 10;
const BUFFER_DEPTH_STENCIL: u32 = 11;

impl TileBuffer {
    fn code(self) -> Result<u32, Unencodable> {
        match self {
            Self::Colour(target) => target_code(target),
            Self::Depth => Ok(BUFFER_DEPTH),
            Self::Stencil => Ok(BUFFER_STENCIL),
            Self::DepthStencil => Ok(BUFFER_DEPTH_STENCIL),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(code: u32) -> Option<Self> {
        Some(match code {
            BUFFER_DEPTH => Self::Depth,
            BUFFER_STENCIL => Self::Stencil,
            BUFFER_DEPTH_STENCIL => Self::DepthStencil,
            target => Self::Colour(u8::try_from(target).ok()?),
        })
    }
}

/// A render target's number, refused where a tile holds no such target.
fn target_code(target: u8) -> Result<u32, Unencodable> {
    if usize::from(target) < MAX_TARGETS {
        Ok(target.into())
    } else {
        Err(Unencodable::Range)
    }
}

/// How an image's texels lie in memory.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MemoryFormat {
    /// Row after row.
    Raster,
    /// Linear tiles.
    LinearTile,
    /// Micro-tiles, one UIF block wide.
    UbLinearOne,
    /// Micro-tiles, two UIF blocks wide.
    UbLinearTwo,
    /// UIF blocks.
    Uif,
    /// UIF blocks with the XOR swizzle.
    UifXor,
}

coded!(MemoryFormat {
    Raster = 0,
    LinearTile = 1,
    UbLinearOne = 2,
    UbLinearTwo = 3,
    Uif = 4,
    UifXor = 5,
});

/// A texel format the tile buffer loads and stores, its channels low first.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ImageFormat {
    /// Three 8-bit sRGB-encoded channels and an 8-bit unsigned normalised one.
    Srgb8Alpha8,
    /// Three 10-bit and one 2-bit unsigned integer channel.
    Rgb10A2Ui,
    /// Three 10-bit and one 2-bit unsigned normalised channel.
    Rgb10A2,
    /// Two 11-bit and one 10-bit unsigned float channel.
    R11fG11fB10f,
    /// Four 32-bit float channels.
    Rgba32F,
    /// Two 32-bit float channels.
    Rg32F,
    /// One 32-bit float channel.
    R32F,
    /// Four 32-bit signed integer channels.
    Rgba32I,
    /// Two 32-bit signed integer channels.
    Rg32I,
    /// One 32-bit signed integer channel.
    R32I,
    /// Four 32-bit unsigned integer channels.
    Rgba32Ui,
    /// Two 32-bit unsigned integer channels.
    Rg32Ui,
    /// One 32-bit unsigned integer channel.
    R32Ui,
    /// Four 16-bit float channels.
    Rgba16F,
    /// Two 16-bit float channels.
    Rg16F,
    /// One 16-bit float channel.
    R16F,
    /// Four 16-bit signed integer channels.
    Rgba16I,
    /// Two 16-bit signed integer channels.
    Rg16I,
    /// One 16-bit signed integer channel.
    R16I,
    /// Four 16-bit unsigned integer channels.
    Rgba16Ui,
    /// Two 16-bit unsigned integer channels.
    Rg16Ui,
    /// One 16-bit unsigned integer channel.
    R16Ui,
    /// Four 8-bit unsigned normalised channels.
    Rgba8,
    /// Two 8-bit unsigned normalised channels.
    Rg8,
    /// One 8-bit unsigned normalised channel.
    R8,
    /// Four 8-bit signed integer channels.
    Rgba8I,
    /// Two 8-bit signed integer channels.
    Rg8I,
    /// One 8-bit signed integer channel.
    R8I,
    /// Four 8-bit unsigned integer channels: one 32-bit word moved whole.
    Rgba8Ui,
    /// Two 8-bit unsigned integer channels.
    Rg8Ui,
    /// One 8-bit unsigned integer channel.
    R8Ui,
    /// 32-bit float depth.
    D32F,
    /// 16-bit unsigned normalised depth.
    D16,
    /// 24-bit unsigned normalised depth above eight bits of stencil.
    D24S8,
}

coded!(ImageFormat {
    Srgb8Alpha8 = 0,
    Rgb10A2Ui = 2,
    Rgb10A2 = 3,
    R11fG11fB10f = 8,
    Rgba32F = 9,
    Rg32F = 10,
    R32F = 11,
    Rgba32I = 12,
    Rg32I = 13,
    R32I = 14,
    Rgba32Ui = 15,
    Rg32Ui = 16,
    R32Ui = 17,
    Rgba16F = 18,
    Rg16F = 19,
    R16F = 20,
    Rgba16I = 21,
    Rg16I = 22,
    R16I = 23,
    Rgba16Ui = 24,
    Rg16Ui = 25,
    R16Ui = 26,
    Rgba8 = 27,
    Rg8 = 29,
    R8 = 30,
    Rgba8I = 31,
    Rg8I = 32,
    R8I = 33,
    Rgba8Ui = 34,
    Rg8Ui = 35,
    R8Ui = 36,
    D32F = 40,
    D16 = 42,
    D24S8 = 43,
});

/// Which samples of a pixel a move takes.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Decimate {
    /// The first.
    SampleZero,
    /// The four, averaged.
    Four,
    /// Every sample, each a texel of its own.
    All,
}

coded!(Decimate {
    SampleZero = 0,
    Four = 1,
    All = 3,
});

/// The most bits a render target's pixel holds in the tile buffer.
#[derive(Copy, Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Bpp {
    /// 32.
    Bits32,
    /// 64.
    Bits64,
    /// 128.
    Bits128,
}

coded!(Bpp {
    Bits32 = 0,
    Bits64 = 1,
    Bits128 = 2,
});

impl Bpp {
    /// The bytes of a pixel of so many.
    #[must_use]
    pub const fn bytes(self) -> u32 {
        match self {
            Self::Bits32 => 4,
            Self::Bits64 => 8,
            Self::Bits128 => 16,
        }
    }
}

/// A size of a block of a tile list.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum BlockSize {
    /// 64 bytes.
    Bytes64,
    /// 128 bytes.
    Bytes128,
    /// 256 bytes.
    Bytes256,
}

coded!(BlockSize {
    Bytes64 = 0,
    Bytes128 = 1,
    Bytes256 = 2,
});

impl BlockSize {
    /// Its bytes.
    #[must_use]
    pub const fn bytes(self) -> u32 {
        match self {
            Self::Bytes64 => 64,
            Self::Bytes128 => 128,
            Self::Bytes256 => 256,
        }
    }
}

/// How a render target's channels are held in the tile buffer.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum InternalType {
    /// Signed 8-bit integers.
    I8,
    /// Unsigned 8-bit integers.
    U8,
    /// Unsigned normalised 8-bit.
    Unorm8,
    /// Signed 16-bit integers.
    I16,
    /// Unsigned 16-bit integers.
    U16,
    /// 16-bit floats.
    F16,
    /// Signed 32-bit integers.
    I32,
    /// Unsigned 32-bit integers.
    U32,
    /// 32-bit floats.
    F32,
}

coded!(InternalType {
    I8 = 0,
    U8 = 1,
    Unorm8 = 2,
    I16 = 4,
    U16 = 5,
    F16 = 6,
    I32 = 8,
    U32 = 9,
    F32 = 10,
});

/// What a fragment's colour is held to as it reaches a render target, before
/// it is blended. Where a blend leaves a value past it, what the target then
/// holds is not known.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Clamp {
    /// Not at all.
    None,
    /// To `0..=1`, for 16-bit floats.
    Norm,
    /// To nought and above, for 16-bit floats.
    Positive,
    /// To the integer target's range.
    Int,
}

coded!(Clamp {
    None = 0,
    Norm = 1,
    Positive = 2,
    Int = 3,
});

/// How the tile buffer holds depth.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DepthType {
    /// 32-bit floats.
    F32,
    /// 24-bit unsigned normalised.
    D24,
    /// 16-bit unsigned normalised.
    D16,
}

coded!(DepthType {
    F32 = 0,
    D24 = 1,
    D16 = 2,
});

/// Which way the early depth buffer's bound of each quad moves as a frame's
/// draws pass.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DepthDirection {
    /// Nearer: draws testing less, or less or equal.
    Less,
    /// Farther: draws testing greater, or greater or equal.
    Greater,
}

coded!(DepthDirection {
    Less = 0,
    Greater = 1,
});

/// What a frame's tiles hold of each pixel's colour.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TileContents {
    /// How many render targets: from one to [`MAX_TARGETS`], one of them for a
    /// frame of none.
    pub targets: u8,
    /// The widest target's pixel.
    pub bpp: Bpp,
    /// Whether four samples of it.
    pub multisample: bool,
}

/// A frame's binning: its size and what each tile holds.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Binning {
    /// Its width in pixels: from one to 65536.
    pub width: u32,
    /// Its height in pixels: from one to 65536.
    pub height: u32,
    /// What its tiles hold.
    pub contents: TileContents,
    /// A tile list's first block.
    pub initial_block: BlockSize,
    /// Each further block of a tile list.
    pub block: BlockSize,
}

const BIN_INITIAL_BLOCK: Field<2> = Field::new(2);
const BIN_BLOCK: Field<2> = Field::new(4);
const BIN_TARGETS_MINUS_ONE: Field<4> = Field::new(8);
const BIN_BPP: Field<2> = Field::new(12);
const BIN_MULTISAMPLE: Field<1> = Field::new(14);
const BIN_WIDTH_MINUS_ONE: Field<16> = Field::new(32);
const BIN_HEIGHT_MINUS_ONE: Field<16> = Field::new(48);

/// The widest and tallest frame the binning configuration states.
const MAX_BINNED: u32 = 1 << 16;

#[allow(clippy::cast_possible_truncation)] // four
const MOST_TARGETS: u32 = MAX_TARGETS as u32;

impl Payload for Binning {
    const BYTES: usize = 8;

    fn bits(&self) -> Result<u128, Unencodable> {
        Ok(BIN_INITIAL_BLOCK.put(self.initial_block.code())
            | BIN_BLOCK.put(self.block.code())
            | BIN_TARGETS_MINUS_ONE.put(minus_one(self.contents.targets.into(), MOST_TARGETS)?)
            | BIN_BPP.put(self.contents.bpp.code())
            | BIN_MULTISAMPLE.put(self.contents.multisample.into())
            | BIN_WIDTH_MINUS_ONE.put(minus_one(self.width, MAX_BINNED)?)
            | BIN_HEIGHT_MINUS_ONE.put(minus_one(self.height, MAX_BINNED)?))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        Some(Self {
            width: BIN_WIDTH_MINUS_ONE.get(bits) + 1,
            height: BIN_HEIGHT_MINUS_ONE.get(bits) + 1,
            contents: TileContents {
                targets: BIN_TARGETS_MINUS_ONE.byte(bits) + 1,
                bpp: Bpp::from_code(BIN_BPP.get(bits))?,
                multisample: flag(BIN_MULTISAMPLE, bits),
            },
            initial_block: BlockSize::from_code(BIN_INITIAL_BLOCK.get(bits))?,
            block: BlockSize::from_code(BIN_BLOCK.get(bits))?,
        })
    }
}

/// A part of how a frame is rendered. The frame's own part comes before every
/// other, and what clears its depth and stencil after them.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum RenderConfig {
    /// Its size and what each tile holds.
    Frame(Rendering),
    /// Each render target's format in the tile buffer, by its number.
    Targets([TargetFormat; MAX_TARGETS]),
    /// What a clear leaves in depth and stencil.
    DepthStencilClear {
        /// The depth.
        depth: f32,
        /// The stencil.
        stencil: u8,
    },
    /// A part of what a clear leaves in a render target.
    ColourClear {
        /// The render target, below [`MAX_TARGETS`].
        target: u8,
        /// The part.
        part: ClearPart,
    },
}

/// A frame's rendering: its size and what each tile holds.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Rendering {
    /// Its width in pixels.
    pub width: u16,
    /// Its height in pixels.
    pub height: u16,
    /// What its tiles hold.
    pub contents: TileContents,
    /// The way its early depth test goes, where it has one.
    pub early_depth: Option<DepthDirection>,
    /// How depth is held.
    pub depth: DepthType,
}

/// A render target's format in the tile buffer.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TargetFormat {
    /// Its pixel's bits.
    pub bpp: Bpp,
    /// Its channels' kind.
    pub kind: InternalType,
    /// Its clamp.
    pub clamp: Clamp,
}

impl TargetFormat {
    /// Whether a fragment writes it as half floats, which the tile buffer
    /// blends and reads back.
    #[must_use]
    pub const fn floats(self) -> bool {
        matches!(self.kind, InternalType::Unorm8 | InternalType::F16)
    }

    /// What a target the frame does not hold is stated as.
    pub const UNUSED: Self = Self {
        bpp: Bpp::Bits32,
        kind: InternalType::I8,
        clamp: Clamp::None,
    };
}

/// How far the padded height of the image a target is stored to must lie past
/// what the frame's height rounds up to, in UIF blocks, for the target's clear
/// to state it.
pub(crate) const PADDING_STATED: u32 = 15;

/// A part of a render target's clear: its pixel as the tile buffer holds it,
/// lowest channel first, 56 bits at a time.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ClearPart {
    /// Its first 56 bits.
    First(u64),
    /// Its next 56.
    Second(u64),
    /// The rest of 128, and the padded height in UIF blocks of the image the
    /// target is stored to where that is far past the frame's own, else
    /// nought.
    Last {
        /// The pixel's last 16 bits.
        pixel: u16,
        /// The blocks.
        padded_blocks: u32,
    },
}

/// Which of the rendering configuration's packets a payload is.
const RENDER_SUB_ID: Field<4> = Field::new(0);
const SUB_FRAME: u32 = 0;
const SUB_TARGETS: u32 = 1;
const SUB_DEPTH_STENCIL: u32 = 2;
const SUB_CLEAR_FIRST: u32 = 3;
const SUB_CLEAR_SECOND: u32 = 4;
const SUB_CLEAR_LAST: u32 = 5;

const FRAME_TARGETS_MINUS_ONE: Field<4> = Field::new(4);
const FRAME_WIDTH: Field<16> = Field::new(8);
const FRAME_HEIGHT: Field<16> = Field::new(24);
const FRAME_BPP: Field<2> = Field::new(40);
const FRAME_MULTISAMPLE: Field<1> = Field::new(42);
const FRAME_EARLY_DIRECTION: Field<1> = Field::new(45);
const FRAME_EARLY_DISABLE: Field<1> = Field::new(46);
const FRAME_DEPTH_TYPE: Field<4> = Field::new(47);

/// Where target 0's format lies, and how far each next target's is on.
const TARGETS_AT: u32 = 4;
const TARGET_STRIDE: u32 = 8;

const TARGET_BPP: Field<2> = Field::new(TARGETS_AT);
const TARGET_TYPE: Field<4> = Field::new(TARGETS_AT + 2);
const TARGET_CLAMP: Field<2> = Field::new(TARGETS_AT + 6);

const DS_STENCIL: Field<8> = Field::new(8);
const DS_DEPTH: Field<32> = Field::new(16);

const CLEAR_TARGET: Field<4> = Field::new(4);
const CLEAR_LOW: Field<32> = Field::new(8);
const CLEAR_HIGH: Field<24> = Field::new(40);
const CLEAR_LAST: Field<16> = Field::new(8);
const CLEAR_PADDED_BLOCKS: Field<13> = Field::new(40);

impl Payload for RenderConfig {
    const BYTES: usize = 8;

    fn bits(&self) -> Result<u128, Unencodable> {
        match self {
            Self::Frame(rendering) => rendering.bits(),
            Self::Targets(formats) => Ok((0u32..)
                .zip(formats)
                .fold(RENDER_SUB_ID.put(SUB_TARGETS), |bits, (target, format)| {
                    bits | format.bits() << (target * TARGET_STRIDE)
                })),
            Self::DepthStencilClear { depth, stencil } => Ok(RENDER_SUB_ID.put(SUB_DEPTH_STENCIL)
                | DS_STENCIL.put(u32::from(*stencil))
                | DS_DEPTH.put(depth.to_bits())),
            Self::ColourClear { target, part } => {
                Ok(CLEAR_TARGET.put(target_code(*target)?) | part.bits()?)
            }
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        Some(match RENDER_SUB_ID.get(bits) {
            SUB_FRAME => Self::Frame(Rendering::of(bits)?),
            SUB_TARGETS => {
                let mut formats = [TargetFormat::UNUSED; MAX_TARGETS];
                for (target, format) in (0u32..).zip(&mut formats) {
                    *format = TargetFormat::of(bits >> (target * TARGET_STRIDE))?;
                }
                Self::Targets(formats)
            }
            SUB_DEPTH_STENCIL => Self::DepthStencilClear {
                depth: f32::from_bits(DS_DEPTH.get(bits)),
                stencil: DS_STENCIL.byte(bits),
            },
            _ => Self::ColourClear {
                target: CLEAR_TARGET.byte(bits),
                part: ClearPart::of(bits)?,
            },
        })
    }
}

impl Rendering {
    fn bits(&self) -> Result<u128, Unencodable> {
        let (off, direction) = match self.early_depth {
            Some(direction) => (0, direction.code()),
            None => (1, 0),
        };
        Ok(RENDER_SUB_ID.put(SUB_FRAME)
            | FRAME_TARGETS_MINUS_ONE.put(minus_one(self.contents.targets.into(), MOST_TARGETS)?)
            | FRAME_WIDTH.put(self.width.into())
            | FRAME_HEIGHT.put(self.height.into())
            | FRAME_BPP.put(self.contents.bpp.code())
            | FRAME_MULTISAMPLE.put(self.contents.multisample.into())
            | FRAME_EARLY_DIRECTION.put(direction)
            | FRAME_EARLY_DISABLE.put(off)
            | FRAME_DEPTH_TYPE.put(self.depth.code()))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        let side = |field: Field<16>| u16::try_from(field.get(bits)).ok();
        let early = !flag(FRAME_EARLY_DISABLE, bits);
        Some(Self {
            width: side(FRAME_WIDTH)?,
            height: side(FRAME_HEIGHT)?,
            contents: TileContents {
                targets: FRAME_TARGETS_MINUS_ONE.byte(bits) + 1,
                bpp: Bpp::from_code(FRAME_BPP.get(bits))?,
                multisample: flag(FRAME_MULTISAMPLE, bits),
            },
            early_depth: early
                .then(|| DepthDirection::from_code(FRAME_EARLY_DIRECTION.get(bits)))
                .flatten(),
            depth: DepthType::from_code(FRAME_DEPTH_TYPE.get(bits))?,
        })
    }
}

impl TargetFormat {
    /// Its fields as target 0's lie.
    fn bits(self) -> u128 {
        TARGET_BPP.put(self.bpp.code())
            | TARGET_TYPE.put(self.kind.code())
            | TARGET_CLAMP.put(self.clamp.code())
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        Some(Self {
            bpp: Bpp::from_code(TARGET_BPP.get(bits))?,
            kind: InternalType::from_code(TARGET_TYPE.get(bits))?,
            clamp: Clamp::from_code(TARGET_CLAMP.get(bits))?,
        })
    }
}

/// The bits of a pixel the first two parts of its clear each hold.
const CLEAR_PART_BITS: u32 = 56;

impl ClearPart {
    /// The parts clearing a target of `bpp` to `pixel`, and stating the
    /// `padded_blocks` of [`Self::Last`].
    pub fn of_pixel(pixel: u128, bpp: Bpp, padded_blocks: u32) -> impl Iterator<Item = Self> {
        #[allow(clippy::cast_possible_truncation)] // masked to a part's bits
        let part = |at: u32| (pixel >> at) as u64 & ((1 << CLEAR_PART_BITS) - 1);
        #[allow(clippy::cast_possible_truncation)] // the bits past two parts of 128
        let last = (pixel >> (2 * CLEAR_PART_BITS)) as u16;
        [
            Some(Self::First(part(0))),
            (bpp >= Bpp::Bits64).then(|| Self::Second(part(CLEAR_PART_BITS))),
            (bpp >= Bpp::Bits128 || padded_blocks != 0).then_some(Self::Last {
                pixel: last,
                padded_blocks,
            }),
        ]
        .into_iter()
        .flatten()
    }

    fn bits(self) -> Result<u128, Unencodable> {
        let (sub, pixel) = match self {
            Self::First(pixel) => (SUB_CLEAR_FIRST, pixel),
            Self::Second(pixel) => (SUB_CLEAR_SECOND, pixel),
            Self::Last {
                pixel,
                padded_blocks,
            } => {
                return Ok(RENDER_SUB_ID.put(SUB_CLEAR_LAST)
                    | CLEAR_LAST.put(pixel.into())
                    | fit(CLEAR_PADDED_BLOCKS, padded_blocks)?);
            }
        };
        #[allow(clippy::cast_possible_truncation)] // the pixel's low half
        let low = pixel as u32;
        let high = u32::try_from(pixel >> u32::BITS).map_err(|_| Unencodable::Range)?;
        Ok(RENDER_SUB_ID.put(sub) | CLEAR_LOW.put(low) | fit(CLEAR_HIGH, high)?)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        let pixel = u64::from(CLEAR_HIGH.get(bits)) << u32::BITS | u64::from(CLEAR_LOW.get(bits));
        Some(match RENDER_SUB_ID.get(bits) {
            SUB_CLEAR_FIRST => Self::First(pixel),
            SUB_CLEAR_SECOND => Self::Second(pixel),
            SUB_CLEAR_LAST => Self::Last {
                pixel: u16::try_from(CLEAR_LAST.get(bits)).ok()?,
                padded_blocks: CLEAR_PADDED_BLOCKS.get(bits),
            },
            _ => return None,
        })
    }
}

/// How a frame's tiles group into supertiles, which the executor renders in
/// the order a list names them.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Supertiles {
    /// A supertile's width in tiles: from one to 256.
    pub width: u16,
    /// A supertile's height in tiles: from one to 256.
    pub height: u16,
    /// The frame's width in supertiles.
    pub frame_width: u8,
    /// The frame's height in supertiles.
    pub frame_height: u8,
    /// The frame's width in tiles: below 4096.
    pub frame_width_tiles: u16,
    /// The frame's height in tiles: below 4096.
    pub frame_height_tiles: u16,
}

const SUPER_WIDTH_MINUS_ONE: Field<8> = Field::new(0);
const SUPER_HEIGHT_MINUS_ONE: Field<8> = Field::new(8);
const SUPER_FRAME_WIDTH: Field<8> = Field::new(16);
const SUPER_FRAME_HEIGHT: Field<8> = Field::new(24);
const SUPER_FRAME_WIDTH_TILES: Field<12> = Field::new(32);
const SUPER_FRAME_HEIGHT_TILES: Field<12> = Field::new(44);

/// The widest and tallest supertile, in tiles.
const MAX_SUPERTILE_SIDE: u32 = 256;

impl Payload for Supertiles {
    const BYTES: usize = 8;

    fn bits(&self) -> Result<u128, Unencodable> {
        Ok(
            SUPER_WIDTH_MINUS_ONE.put(minus_one(self.width.into(), MAX_SUPERTILE_SIDE)?)
                | SUPER_HEIGHT_MINUS_ONE.put(minus_one(self.height.into(), MAX_SUPERTILE_SIDE)?)
                | SUPER_FRAME_WIDTH.put(self.frame_width.into())
                | SUPER_FRAME_HEIGHT.put(self.frame_height.into())
                | fit(SUPER_FRAME_WIDTH_TILES, self.frame_width_tiles.into())?
                | fit(SUPER_FRAME_HEIGHT_TILES, self.frame_height_tiles.into())?,
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        let tiles = |field: Field<12>| u16::try_from(field.get(bits)).ok();
        Some(Self {
            width: u16::from(SUPER_WIDTH_MINUS_ONE.byte(bits)) + 1,
            height: u16::from(SUPER_HEIGHT_MINUS_ONE.byte(bits)) + 1,
            frame_width: SUPER_FRAME_WIDTH.byte(bits),
            frame_height: SUPER_FRAME_HEIGHT.byte(bits),
            frame_width_tiles: tiles(SUPER_FRAME_WIDTH_TILES)?,
            frame_height_tiles: tiles(SUPER_FRAME_HEIGHT_TILES)?,
        })
    }
}

/// Where the binner wrote a frame's tile lists: 64-byte aligned.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TileListBase(pub Address);

const TILE_LISTS_ADDRESS: Field<26> = Field::new(6);

impl Payload for TileListBase {
    const BYTES: usize = 4;

    fn bits(&self) -> Result<u128, Unencodable> {
        aligned(TILE_LISTS_ADDRESS, self.0)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        Some(Self(address_of(TILE_LISTS_ADDRESS, bits)))
    }
}

/// How large each tile list's first block is, its further blocks chained as
/// the binner fills them.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct InitialBlockSize(pub BlockSize);

const INITIAL_SIZE: Field<2> = Field::new(0);
const INITIAL_CHAINED: Field<1> = Field::new(2);

impl Payload for InitialBlockSize {
    const BYTES: usize = 1;

    fn bits(&self) -> Result<u128, Unencodable> {
        Ok(INITIAL_SIZE.put(self.0.code()) | INITIAL_CHAINED.put(1))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn of(bits: u128) -> Option<Self> {
        BlockSize::from_code(INITIAL_SIZE.get(bits)).map(Self)
    }
}
