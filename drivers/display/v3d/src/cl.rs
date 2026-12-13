//! The control lists the V3D 4.2's control list executor runs: the packets a
//! binning or rendering job is made of, encoded as the executor reads them.
//!
//! A packet is an opcode byte, then a payload of fields packed from its first
//! bit, each placed as Mesa's `v3d_packet.xml` (MIT) places it for the 4.2.
//! Only a load or a store has a payload past 64 bits, and its last 32 bits
//! are an address. One placement table serves both directions, so the
//! encoder and the test model's decoder cannot disagree. A field a packet
//! here does not model is written zero, and a decoded one holding anything
//! else is refused.

use crate::field::Field;

/// A device address: what the V3D's MMU translates.
pub type Address = u32;

/// The longest packet: a load or a store.
pub const MAX_PACKET_BYTES: usize = 13;

/// One packet of a control list.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Packet {
    /// Ends a binning list, once every tile's list is written.
    Flush,
    /// Begins a binning list proper, after its state.
    StartTileBinning,
    /// Ends a rendering list.
    EndOfRendering,
    /// Returns from a sub-list to the list that branched to it.
    Return,
    /// Discards what the vertex cache holds.
    FlushVcdCache,
    /// The list every tile of a frame runs: where it starts and ends.
    GenericTileList {
        /// Its first byte.
        start: Address,
        /// One past its last byte.
        end: Address,
    },
    /// Runs the current tile's binned list, of the frame's one set.
    BranchToImplicitTileList,
    /// Renders the supertile at `column`, `row`.
    SupertileCoordinates {
        /// Its column, in supertiles.
        column: u8,
        /// Its row, in supertiles.
        row: u8,
    },
    /// Clears the tile's colour buffers, its depth and stencil buffer, or both.
    ClearTileBuffers {
        /// Every render target.
        colour: bool,
        /// Depth and stencil.
        depth_stencil: bool,
    },
    /// Ends a tile's loads.
    EndOfLoads,
    /// Ends a tile.
    EndOfTile,
    /// Stores one of the tile's buffers into memory.
    Store(Transfer),
    /// Stores nothing: a tile's place in a list that needs one.
    StoreNone,
    /// Loads one of the tile's buffers from memory.
    Load(Transfer),
    /// How many layers the frame bins: from one to 256.
    Layers(u16),
    /// How a frame is binned.
    Binning(Binning),
    /// How a frame is rendered.
    Rendering(Rendering),
    /// Render target 0's format in the tile buffer.
    RenderTarget(TargetFormat),
    /// What a clear leaves in depth and stencil.
    DepthStencilClear {
        /// The depth, an `f32`'s bits.
        depth: u32,
        /// The stencil value.
        stencil: u8,
    },
    /// A render target's clear colour: its low 56 bits.
    ClearColour {
        /// The render target, below four.
        target: u8,
        /// The colour's low 32 bits.
        low: u32,
        /// Its next 24 bits.
        next: u32,
    },
    /// How a frame's tiles group into supertiles.
    Supertiles(Supertiles),
    /// Where the binner wrote the frame's tile lists: 64-byte aligned.
    TileListBase(Address),
    /// The tile at `column`, `row` begins.
    TileCoordinates {
        /// Its column, in tiles.
        column: u16,
        /// Its row, in tiles.
        row: u16,
    },
    /// The tile the executor is at begins.
    TileCoordinatesImplicit,
    /// How large each tile list's first block is, and whether they chain.
    InitialBlockSize {
        /// The first block's size.
        size: BlockSize,
        /// Whether a list's blocks chain as the binner fills them.
        auto_chained: bool,
    },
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
    /// Which samples are moved.
    pub decimate: Decimate,
    /// A raster image's row stride in bytes: below 2<sup>20</sup>.
    pub stride: u32,
    /// The image's first byte.
    pub address: Address,
}

/// A buffer of the tile.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TileBuffer {
    /// A render target, below four.
    Colour(u8),
    /// Depth.
    Depth,
    /// Stencil.
    Stencil,
    /// Depth and stencil together.
    DepthStencil,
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

/// A texel format in memory.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ImageFormat {
    /// Four unsigned 8-bit channels, low first: one 32-bit word moved whole.
    Rgba8Ui,
}

/// Which samples of a pixel a move takes.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Decimate {
    /// The first.
    SampleZero,
    /// The four, resolved.
    Four,
    /// Every sample, unresolved.
    All,
}

/// The most bits a render target's pixel holds in the tile buffer.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Bpp {
    /// 32.
    Bits32,
    /// 64.
    Bits64,
    /// 128.
    Bits128,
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

/// How a render target's values are clamped.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Clamp {
    /// Not at all.
    None,
    /// To `0..=1`, for 16-bit floats.
    Norm,
    /// To zero and above, for 16-bit floats.
    Positive,
    /// To the integer target's range.
    Int,
}

/// How the tile buffer holds depth.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DepthType {
    /// 32-bit floats.
    F32,
    /// 24-bit.
    D24,
    /// 16-bit.
    D16,
}

/// A frame's binning: its size and what each tile holds.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Binning {
    /// Its width in pixels: from one to 65536.
    pub width: u32,
    /// Its height in pixels: from one to 65536.
    pub height: u32,
    /// Its render targets: from one to four.
    pub targets: u8,
    /// The widest target's pixel.
    pub bpp: Bpp,
    /// Whether it holds four samples a pixel.
    pub multisample: bool,
    /// Whether it double-buffers the tile buffer.
    pub double_buffer: bool,
    /// A tile list's first block.
    pub initial_block: BlockSize,
    /// Each further block of a tile list.
    pub block: BlockSize,
}

/// A frame's rendering: its size and what each tile holds.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Rendering {
    /// Its width in pixels.
    pub width: u16,
    /// Its height in pixels.
    pub height: u16,
    /// Its render targets: from one to four.
    pub targets: u8,
    /// The widest target's pixel.
    pub bpp: Bpp,
    /// Whether it holds four samples a pixel.
    pub multisample: bool,
    /// Whether it double-buffers the tile buffer.
    pub double_buffer: bool,
    /// Whether the early depth test is off.
    pub early_z_disable: bool,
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

/// Why a packet has no encoding.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Unencodable {
    /// A value past its field's width or range.
    Range,
    /// An address off the alignment its field holds.
    Misaligned,
    /// No room left in the list.
    Full,
}

/// A packet's opcode and the bytes of its payload.
#[derive(Copy, Clone)]
struct Shape {
    opcode: u8,
    payload: usize,
}

const FLUSH: Shape = Shape::bare(4);
const START_TILE_BINNING: Shape = Shape::bare(6);
const END_OF_RENDERING: Shape = Shape::bare(13);
const RETURN: Shape = Shape::bare(18);
const FLUSH_VCD_CACHE: Shape = Shape::bare(19);
const GENERIC_TILE_LIST: Shape = Shape::new(20, 8);
const BRANCH_TO_IMPLICIT_TILE_LIST: Shape = Shape::new(21, 1);
const SUPERTILE_COORDINATES: Shape = Shape::new(23, 2);
const CLEAR_TILE_BUFFERS: Shape = Shape::new(25, 1);
const END_OF_LOADS: Shape = Shape::bare(26);
const END_OF_TILE: Shape = Shape::bare(27);
const STORE: Shape = Shape::new(29, 12);
const LOAD: Shape = Shape::new(30, 12);
const LAYERS: Shape = Shape::new(119, 1);
const BINNING: Shape = Shape::new(120, 8);
const RENDERING: Shape = Shape::new(121, 8);
const SUPERTILES: Shape = Shape::new(122, 8);
const TILE_LIST_BASE: Shape = Shape::new(123, 4);
const TILE_COORDINATES: Shape = Shape::new(124, 3);
const TILE_COORDINATES_IMPLICIT: Shape = Shape::bare(125);
const INITIAL_BLOCK_SIZE: Shape = Shape::new(126, 1);

impl Shape {
    const fn bare(opcode: u8) -> Self {
        Self::new(opcode, 0)
    }

    const fn new(opcode: u8, payload: usize) -> Self {
        Self { opcode, payload }
    }

    const fn bytes(self) -> usize {
        1 + self.payload
    }

    /// The payload's bits past its first 64: a load's or store's address.
    #[cfg(any(test, feature = "test-support"))]
    const fn has_address_word(self) -> bool {
        self.payload > 8
    }
}

const GTL_START: Field<32> = Field::new(0);
const GTL_END: Field<32> = Field::new(32);

const ST_COLUMN: Field<8> = Field::new(0);
const ST_ROW: Field<8> = Field::new(8);

const CLEAR_COLOUR: Field<1> = Field::new(0);
const CLEAR_DEPTH_STENCIL: Field<1> = Field::new(1);

const MOVE_BUFFER: Field<4> = Field::new(0);
const MOVE_MEMORY: Field<3> = Field::new(4);
const MOVE_DECIMATE: Field<2> = Field::new(10);
const MOVE_FORMAT: Field<6> = Field::new(12);
const MOVE_STRIDE: Field<20> = Field::new(28);

const LAYERS_MINUS_ONE: Field<8> = Field::new(0);

const BIN_INITIAL_BLOCK: Field<2> = Field::new(2);
const BIN_BLOCK: Field<2> = Field::new(4);
const BIN_TARGETS_MINUS_ONE: Field<4> = Field::new(8);
const BIN_BPP: Field<2> = Field::new(12);
const BIN_MULTISAMPLE: Field<1> = Field::new(14);
const BIN_DOUBLE_BUFFER: Field<1> = Field::new(15);
const BIN_WIDTH_MINUS_ONE: Field<16> = Field::new(32);
const BIN_HEIGHT_MINUS_ONE: Field<16> = Field::new(48);

/// Which of the rendering configuration's packets a payload is.
const RENDER_SUB_ID: Field<4> = Field::new(0);
const SUB_COMMON: u32 = 0;
const SUB_TARGETS: u32 = 1;
const SUB_DEPTH_STENCIL: u32 = 2;
const SUB_CLEAR_COLOUR: u32 = 3;

const COMMON_TARGETS_MINUS_ONE: Field<4> = Field::new(4);
const COMMON_WIDTH: Field<16> = Field::new(8);
const COMMON_HEIGHT: Field<16> = Field::new(24);
const COMMON_BPP: Field<2> = Field::new(40);
const COMMON_MULTISAMPLE: Field<1> = Field::new(42);
const COMMON_DOUBLE_BUFFER: Field<1> = Field::new(43);
const COMMON_EARLY_Z_DISABLE: Field<1> = Field::new(46);
const COMMON_DEPTH_TYPE: Field<4> = Field::new(47);

const TARGET0_BPP: Field<2> = Field::new(4);
const TARGET0_TYPE: Field<4> = Field::new(6);
const TARGET0_CLAMP: Field<2> = Field::new(10);

const DS_STENCIL: Field<8> = Field::new(8);
const DS_DEPTH: Field<32> = Field::new(16);

const CC_TARGET: Field<4> = Field::new(4);
const CC_LOW: Field<32> = Field::new(8);
const CC_NEXT: Field<24> = Field::new(40);

const SUPER_WIDTH_MINUS_ONE: Field<8> = Field::new(0);
const SUPER_HEIGHT_MINUS_ONE: Field<8> = Field::new(8);
const SUPER_FRAME_WIDTH: Field<8> = Field::new(16);
const SUPER_FRAME_HEIGHT: Field<8> = Field::new(24);
const SUPER_FRAME_WIDTH_TILES: Field<12> = Field::new(32);
const SUPER_FRAME_HEIGHT_TILES: Field<12> = Field::new(44);

/// A tile list base's address: its top 26 bits, in place.
const TLB_ADDRESS: Field<26> = Field::new(6);
const TLB_ADDRESS_SHIFT: u32 = 6;

const TC_COLUMN: Field<12> = Field::new(0);
const TC_ROW: Field<12> = Field::new(12);

const IBS_SIZE: Field<2> = Field::new(0);
const IBS_AUTO_CHAINED: Field<1> = Field::new(2);

/// The tile buffer a store of nothing names.
const BUFFER_NONE: u32 = 8;

impl Packet {
    fn shape(&self) -> Shape {
        match self {
            Self::Flush => FLUSH,
            Self::StartTileBinning => START_TILE_BINNING,
            Self::EndOfRendering => END_OF_RENDERING,
            Self::Return => RETURN,
            Self::FlushVcdCache => FLUSH_VCD_CACHE,
            Self::GenericTileList { .. } => GENERIC_TILE_LIST,
            Self::BranchToImplicitTileList => BRANCH_TO_IMPLICIT_TILE_LIST,
            Self::SupertileCoordinates { .. } => SUPERTILE_COORDINATES,
            Self::ClearTileBuffers { .. } => CLEAR_TILE_BUFFERS,
            Self::EndOfLoads => END_OF_LOADS,
            Self::EndOfTile => END_OF_TILE,
            Self::Store(_) | Self::StoreNone => STORE,
            Self::Load(_) => LOAD,
            Self::Layers(_) => LAYERS,
            Self::Binning(_) => BINNING,
            Self::Rendering(_)
            | Self::RenderTarget(_)
            | Self::DepthStencilClear { .. }
            | Self::ClearColour { .. } => RENDERING,
            Self::Supertiles(_) => SUPERTILES,
            Self::TileListBase(_) => TILE_LIST_BASE,
            Self::TileCoordinates { .. } => TILE_COORDINATES,
            Self::TileCoordinatesImplicit => TILE_COORDINATES_IMPLICIT,
            Self::InitialBlockSize { .. } => INITIAL_BLOCK_SIZE,
        }
    }

    /// Its bytes in a list.
    #[must_use]
    pub fn len(&self) -> usize {
        self.shape().bytes()
    }

    /// Whether it carries no payload.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.shape().payload == 0
    }

    /// Its payload: the first 64 bits, and a load's or store's address.
    fn payload(&self) -> Result<(u64, u32), Unencodable> {
        let low = match *self {
            Self::Flush
            | Self::StartTileBinning
            | Self::EndOfRendering
            | Self::Return
            | Self::FlushVcdCache
            | Self::BranchToImplicitTileList
            | Self::EndOfLoads
            | Self::EndOfTile
            | Self::TileCoordinatesImplicit => 0,
            Self::GenericTileList { start, end } => GTL_START.put(start) | GTL_END.put(end),
            Self::SupertileCoordinates { column, row } => {
                ST_COLUMN.put(column.into()) | ST_ROW.put(row.into())
            }
            Self::ClearTileBuffers {
                colour,
                depth_stencil,
            } => CLEAR_COLOUR.put(colour.into()) | CLEAR_DEPTH_STENCIL.put(depth_stencil.into()),
            Self::Store(transfer) | Self::Load(transfer) => {
                return transfer.payload().map(|low| (low, transfer.address));
            }
            Self::StoreNone => MOVE_BUFFER.put(BUFFER_NONE),
            Self::Layers(layers) => LAYERS_MINUS_ONE.put(minus_one(layers.into(), 256)?),
            Self::Binning(binning) => binning.payload()?,
            Self::Rendering(rendering) => rendering.payload()?,
            Self::RenderTarget(target) => {
                RENDER_SUB_ID.put(SUB_TARGETS)
                    | TARGET0_BPP.put(target.bpp.code())
                    | TARGET0_TYPE.put(target.kind.code())
                    | TARGET0_CLAMP.put(target.clamp.code())
            }
            Self::DepthStencilClear { depth, stencil } => {
                RENDER_SUB_ID.put(SUB_DEPTH_STENCIL)
                    | DS_STENCIL.put(stencil.into())
                    | DS_DEPTH.put(depth)
            }
            Self::ClearColour { target, low, next } => {
                RENDER_SUB_ID.put(SUB_CLEAR_COLOUR)
                    | CC_TARGET.put(fits(CC_TARGET, below(target.into(), 4)?)?)
                    | CC_LOW.put(low)
                    | CC_NEXT.put(fits(CC_NEXT, next)?)
            }
            Self::Supertiles(supertiles) => supertiles.payload()?,
            Self::TileListBase(address) => {
                if address & ((1 << TLB_ADDRESS_SHIFT) - 1) != 0 {
                    return Err(Unencodable::Misaligned);
                }
                TLB_ADDRESS.put(address >> TLB_ADDRESS_SHIFT)
            }
            Self::TileCoordinates { column, row } => {
                TC_COLUMN.put(fits(TC_COLUMN, column.into())?)
                    | TC_ROW.put(fits(TC_ROW, row.into())?)
            }
            Self::InitialBlockSize { size, auto_chained } => {
                IBS_SIZE.put(size.code()) | IBS_AUTO_CHAINED.put(auto_chained.into())
            }
        };
        Ok((low, 0))
    }

    /// Write the packet at the start of `out`, answering its bytes.
    ///
    /// # Errors
    ///
    /// Why it has no encoding, or [`Unencodable::Full`] where `out` is
    /// shorter than it.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, Unencodable> {
        let shape = self.shape();
        let (low, address) = self.payload()?;
        let out = out.get_mut(..shape.bytes()).ok_or(Unencodable::Full)?;
        let mut bytes = [0u8; MAX_PACKET_BYTES];
        bytes[0] = shape.opcode;
        bytes[1..9].copy_from_slice(&low.to_le_bytes());
        bytes[9..].copy_from_slice(&address.to_le_bytes());
        out.copy_from_slice(&bytes[..shape.bytes()]);
        Ok(shape.bytes())
    }
}

impl Transfer {
    fn payload(&self) -> Result<u64, Unencodable> {
        Ok(MOVE_BUFFER.put(self.buffer.code()?)
            | MOVE_MEMORY.put(self.memory.code())
            | MOVE_DECIMATE.put(self.decimate.code())
            | MOVE_FORMAT.put(self.format.code())
            | MOVE_STRIDE.put(fits(MOVE_STRIDE, self.stride)?))
    }
}

impl Binning {
    fn payload(&self) -> Result<u64, Unencodable> {
        Ok(BIN_INITIAL_BLOCK.put(self.initial_block.code())
            | BIN_BLOCK.put(self.block.code())
            | BIN_TARGETS_MINUS_ONE.put(minus_one(self.targets.into(), 4)?)
            | BIN_BPP.put(self.bpp.code())
            | BIN_MULTISAMPLE.put(self.multisample.into())
            | BIN_DOUBLE_BUFFER.put(self.double_buffer.into())
            | BIN_WIDTH_MINUS_ONE.put(minus_one(self.width, 1 << 16)?)
            | BIN_HEIGHT_MINUS_ONE.put(minus_one(self.height, 1 << 16)?))
    }
}

impl Rendering {
    fn payload(&self) -> Result<u64, Unencodable> {
        Ok(RENDER_SUB_ID.put(SUB_COMMON)
            | COMMON_TARGETS_MINUS_ONE.put(minus_one(self.targets.into(), 4)?)
            | COMMON_WIDTH.put(self.width.into())
            | COMMON_HEIGHT.put(self.height.into())
            | COMMON_BPP.put(self.bpp.code())
            | COMMON_MULTISAMPLE.put(self.multisample.into())
            | COMMON_DOUBLE_BUFFER.put(self.double_buffer.into())
            | COMMON_EARLY_Z_DISABLE.put(self.early_z_disable.into())
            | COMMON_DEPTH_TYPE.put(self.depth.code()))
    }
}

impl Supertiles {
    fn payload(&self) -> Result<u64, Unencodable> {
        Ok(
            SUPER_WIDTH_MINUS_ONE.put(minus_one(self.width.into(), 256)?)
                | SUPER_HEIGHT_MINUS_ONE.put(minus_one(self.height.into(), 256)?)
                | SUPER_FRAME_WIDTH.put(self.frame_width.into())
                | SUPER_FRAME_HEIGHT.put(self.frame_height.into())
                | SUPER_FRAME_WIDTH_TILES.put(fits(
                    SUPER_FRAME_WIDTH_TILES,
                    self.frame_width_tiles.into(),
                )?)
                | SUPER_FRAME_HEIGHT_TILES.put(fits(
                    SUPER_FRAME_HEIGHT_TILES,
                    self.frame_height_tiles.into(),
                )?),
        )
    }
}

/// `value`, from one to `most`, as its field holds it: one less.
fn minus_one(value: u32, most: u32) -> Result<u32, Unencodable> {
    if (1..=most).contains(&value) {
        Ok(value - 1)
    } else {
        Err(Unencodable::Range)
    }
}

fn below(value: u32, bound: u32) -> Result<u32, Unencodable> {
    if value < bound {
        Ok(value)
    } else {
        Err(Unencodable::Range)
    }
}

fn fits<const WIDTH: u32>(_: Field<WIDTH>, value: u32) -> Result<u32, Unencodable> {
    if Field::<WIDTH>::holds(value) {
        Ok(value)
    } else {
        Err(Unencodable::Range)
    }
}

/// The enums' field codes, one table per direction-free mapping.
macro_rules! coded {
    ($ty:ty { $($variant:ident = $code:expr),+ $(,)? }) => {
        impl $ty {
            const fn code(self) -> u32 {
                match self {
                    $(Self::$variant => $code,)+
                }
            }

            #[cfg(any(test, feature = "test-support"))]
            const fn from_code(code: u32) -> Option<Self> {
                match code {
                    $(c if c == $code => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

coded!(MemoryFormat {
    Raster = 0,
    LinearTile = 1,
    UbLinearOne = 2,
    UbLinearTwo = 3,
    Uif = 4,
    UifXor = 5,
});
coded!(ImageFormat { Rgba8Ui = 34 });
coded!(Decimate {
    SampleZero = 0,
    Four = 1,
    All = 3,
});
coded!(Bpp {
    Bits32 = 0,
    Bits64 = 1,
    Bits128 = 2,
});
coded!(BlockSize {
    Bytes64 = 0,
    Bytes128 = 1,
    Bytes256 = 2,
});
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
coded!(Clamp {
    None = 0,
    Norm = 1,
    Positive = 2,
    Int = 3,
});
coded!(DepthType {
    F32 = 0,
    D24 = 1,
    D16 = 2,
});

/// A tile buffer's code: a render target's number, or depth and stencil's.
const BUFFER_DEPTH: u32 = 9;
const BUFFER_STENCIL: u32 = 10;
const BUFFER_DEPTH_STENCIL: u32 = 11;

impl TileBuffer {
    fn code(self) -> Result<u32, Unencodable> {
        match self {
            Self::Colour(target) => below(target.into(), 4),
            Self::Depth => Ok(BUFFER_DEPTH),
            Self::Stencil => Ok(BUFFER_STENCIL),
            Self::DepthStencil => Ok(BUFFER_DEPTH_STENCIL),
        }
    }
}

/// A control list being written into `bytes`, whose first byte the device
/// reaches at `base`.
pub struct ListWriter<'a> {
    bytes: &'a mut [u8],
    len: usize,
    base: Address,
}

impl<'a> ListWriter<'a> {
    /// An empty list over `bytes`, reached at `base`.
    pub fn new(bytes: &'a mut [u8], base: Address) -> Self {
        Self {
            bytes,
            len: 0,
            base,
        }
    }

    /// Append `packet`.
    ///
    /// # Errors
    ///
    /// Why it has no encoding, or [`Unencodable::Full`] where the list has no
    /// room for it; the list is left as it was.
    pub fn push(&mut self, packet: &Packet) -> Result<(), Unencodable> {
        let rest = self.bytes.get_mut(self.len..).ok_or(Unencodable::Full)?;
        self.len += packet.encode(rest)?;
        Ok(())
    }

    /// Pad with zeros, which nothing runs, to a multiple of `align` bytes.
    ///
    /// # Errors
    ///
    /// [`Unencodable::Full`] where the list has no room for the padding.
    pub fn align(&mut self, align: usize) -> Result<(), Unencodable> {
        let padded = self.len.next_multiple_of(align);
        self.bytes
            .get_mut(self.len..padded)
            .ok_or(Unencodable::Full)?
            .fill(0);
        self.len = padded;
        Ok(())
    }

    /// The device address of the next byte written.
    ///
    /// # Errors
    ///
    /// [`Unencodable::Range`] where it lies past the device's addresses.
    pub fn address(&self) -> Result<Address, Unencodable> {
        u32::try_from(self.len)
            .ok()
            .and_then(|len| self.base.checked_add(len))
            .ok_or(Unencodable::Range)
    }

    /// The bytes written.
    #[must_use]
    pub fn written(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// Why bytes are no packet this driver writes.
#[cfg(any(test, feature = "test-support"))]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Undefined {
    /// An opcode no packet here has.
    Opcode(u8),
    /// The list ends inside the packet.
    Truncated,
    /// A field holding what no packet here does: its packet's opcode.
    Field(u8),
}

/// The packet at the start of `bytes`, and its length.
///
/// # Errors
///
/// Why the bytes are no packet this driver writes.
#[cfg(any(test, feature = "test-support"))]
pub fn decode(bytes: &[u8]) -> Result<(Packet, usize), Undefined> {
    let opcode = *bytes.first().ok_or(Undefined::Truncated)?;
    let shape = SHAPES
        .iter()
        .copied()
        .find(|shape| shape.opcode == opcode)
        .ok_or(Undefined::Opcode(opcode))?;
    let payload = bytes.get(1..shape.bytes()).ok_or(Undefined::Truncated)?;
    let mut low = [0u8; 8];
    let mut high = [0u8; 4];
    for (i, byte) in payload.iter().enumerate() {
        match i {
            0..8 => low[i] = *byte,
            _ => high[i - 8] = *byte,
        }
    }
    let low = u64::from_le_bytes(low);
    let address = u32::from_le_bytes(high);
    let packet = decode_payload(shape, low, address).ok_or(Undefined::Field(opcode))?;
    // A field this driver leaves zero must be: the round trip says so.
    let (again, again_address) = packet.payload().map_err(|_| Undefined::Field(opcode))?;
    if again != low || (shape.has_address_word() && again_address != address) {
        return Err(Undefined::Field(opcode));
    }
    Ok((packet, shape.bytes()))
}

#[cfg(any(test, feature = "test-support"))]
const SHAPES: [Shape; 21] = [
    FLUSH,
    START_TILE_BINNING,
    END_OF_RENDERING,
    RETURN,
    FLUSH_VCD_CACHE,
    GENERIC_TILE_LIST,
    BRANCH_TO_IMPLICIT_TILE_LIST,
    SUPERTILE_COORDINATES,
    CLEAR_TILE_BUFFERS,
    END_OF_LOADS,
    END_OF_TILE,
    STORE,
    LOAD,
    LAYERS,
    BINNING,
    RENDERING,
    SUPERTILES,
    TILE_LIST_BASE,
    TILE_COORDINATES,
    TILE_COORDINATES_IMPLICIT,
    INITIAL_BLOCK_SIZE,
];

#[cfg(any(test, feature = "test-support"))]
#[allow(clippy::cast_possible_truncation)] // each field is no wider than what it is cast to
fn decode_payload(shape: Shape, low: u64, address: u32) -> Option<Packet> {
    let flag = |field: Field<1>| field.get(low) != 0;
    Some(match shape.opcode {
        4 => Packet::Flush,
        6 => Packet::StartTileBinning,
        13 => Packet::EndOfRendering,
        18 => Packet::Return,
        19 => Packet::FlushVcdCache,
        20 => Packet::GenericTileList {
            start: GTL_START.get(low),
            end: GTL_END.get(low),
        },
        21 => Packet::BranchToImplicitTileList,
        23 => Packet::SupertileCoordinates {
            column: ST_COLUMN.byte(low),
            row: ST_ROW.byte(low),
        },
        25 => Packet::ClearTileBuffers {
            colour: flag(CLEAR_COLOUR),
            depth_stencil: flag(CLEAR_DEPTH_STENCIL),
        },
        26 => Packet::EndOfLoads,
        27 => Packet::EndOfTile,
        29 if MOVE_BUFFER.get(low) == BUFFER_NONE => Packet::StoreNone,
        29 => Packet::Store(decode_transfer(low, address)?),
        30 => Packet::Load(decode_transfer(low, address)?),
        119 => Packet::Layers(LAYERS_MINUS_ONE.get(low) as u16 + 1),
        120 => Packet::Binning(Binning {
            width: BIN_WIDTH_MINUS_ONE.get(low) + 1,
            height: BIN_HEIGHT_MINUS_ONE.get(low) + 1,
            targets: BIN_TARGETS_MINUS_ONE.byte(low) + 1,
            bpp: Bpp::from_code(BIN_BPP.get(low))?,
            multisample: flag(BIN_MULTISAMPLE),
            double_buffer: flag(BIN_DOUBLE_BUFFER),
            initial_block: BlockSize::from_code(BIN_INITIAL_BLOCK.get(low))?,
            block: BlockSize::from_code(BIN_BLOCK.get(low))?,
        }),
        121 => match RENDER_SUB_ID.get(low) {
            SUB_COMMON => Packet::Rendering(Rendering {
                width: COMMON_WIDTH.get(low) as u16,
                height: COMMON_HEIGHT.get(low) as u16,
                targets: COMMON_TARGETS_MINUS_ONE.byte(low) + 1,
                bpp: Bpp::from_code(COMMON_BPP.get(low))?,
                multisample: flag(COMMON_MULTISAMPLE),
                double_buffer: flag(COMMON_DOUBLE_BUFFER),
                early_z_disable: flag(COMMON_EARLY_Z_DISABLE),
                depth: DepthType::from_code(COMMON_DEPTH_TYPE.get(low))?,
            }),
            SUB_TARGETS => Packet::RenderTarget(TargetFormat {
                bpp: Bpp::from_code(TARGET0_BPP.get(low))?,
                kind: InternalType::from_code(TARGET0_TYPE.get(low))?,
                clamp: Clamp::from_code(TARGET0_CLAMP.get(low))?,
            }),
            SUB_DEPTH_STENCIL => Packet::DepthStencilClear {
                depth: DS_DEPTH.get(low),
                stencil: DS_STENCIL.byte(low),
            },
            SUB_CLEAR_COLOUR => Packet::ClearColour {
                target: CC_TARGET.byte(low),
                low: CC_LOW.get(low),
                next: CC_NEXT.get(low),
            },
            _ => return None,
        },
        122 => Packet::Supertiles(Supertiles {
            width: SUPER_WIDTH_MINUS_ONE.get(low) as u16 + 1,
            height: SUPER_HEIGHT_MINUS_ONE.get(low) as u16 + 1,
            frame_width: SUPER_FRAME_WIDTH.byte(low),
            frame_height: SUPER_FRAME_HEIGHT.byte(low),
            frame_width_tiles: SUPER_FRAME_WIDTH_TILES.get(low) as u16,
            frame_height_tiles: SUPER_FRAME_HEIGHT_TILES.get(low) as u16,
        }),
        123 => Packet::TileListBase(TLB_ADDRESS.get(low) << TLB_ADDRESS_SHIFT),
        124 => Packet::TileCoordinates {
            column: TC_COLUMN.get(low) as u16,
            row: TC_ROW.get(low) as u16,
        },
        125 => Packet::TileCoordinatesImplicit,
        126 => Packet::InitialBlockSize {
            size: BlockSize::from_code(IBS_SIZE.get(low))?,
            auto_chained: flag(IBS_AUTO_CHAINED),
        },
        _ => return None,
    })
}

#[cfg(any(test, feature = "test-support"))]
fn decode_transfer(low: u64, address: u32) -> Option<Transfer> {
    let buffer = match MOVE_BUFFER.get(low) {
        target @ 0..4 => TileBuffer::Colour(u8::try_from(target).ok()?),
        BUFFER_DEPTH => TileBuffer::Depth,
        BUFFER_STENCIL => TileBuffer::Stencil,
        BUFFER_DEPTH_STENCIL => TileBuffer::DepthStencil,
        _ => return None,
    };
    Some(Transfer {
        buffer,
        memory: MemoryFormat::from_code(MOVE_MEMORY.get(low))?,
        format: ImageFormat::from_code(MOVE_FORMAT.get(low))?,
        decimate: Decimate::from_code(MOVE_DECIMATE.get(low))?,
        stride: MOVE_STRIDE.get(low),
        address,
    })
}

#[cfg(test)]
#[path = "cl_tests.rs"]
mod tests;
