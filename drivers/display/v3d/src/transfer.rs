//! A transfer's frame: copies, fills and updates run through the tile buffer,
//! each frame a rectangle of 32-bit texels raster in memory, `width` to a row.
//! A copy loads each tile from its source and stores it; a fill stores tiles
//! cleared to its word. The binning list bins nothing, which writes every
//! tile's list empty for the rendering list's branch into it, and the
//! rendering list's first two tiles store nothing, as Mesa's driver opens
//! every frame.
//!
//! Every list a frame runs, the binner's memory and a compute job's discard
//! line lie in its context's arena, at offsets fixed here.

use tairix_abi::memory::PAGE_SIZE;
use tairix_gpu::MAX_UPDATE_BYTES;

use crate::cl::{
    Address, Binning, Clamp, Decimate, DepthType, ImageFormat, InternalType, ListWriter,
    MemoryFormat, Packet, Rendering, Supertiles, TargetFormat, TileBuffer, Transfer, Unencodable,
};
use crate::frame::{
    tile_alloc_bytes, Tiling, CHUNK_BYTES, INITIAL_BLOCK, LIST_BLOCK, MAX_TRANSFER_TILES,
    TEXEL_BYTES, TILE_STATE_BYTES, TRANSFER_BPP,
};
use crate::info::LINE_BYTES;
use crate::program::DISCARD_BYTES;

/// Where a frame's lists are written in its arena.
pub const LISTS_OFFSET: u32 = 0;
/// The bytes a frame's lists may take: the arena's first page, but for the
/// discard line closing it.
#[allow(clippy::cast_possible_truncation)] // a page: asserted below
pub const LISTS_BYTES: u32 = PAGE_SIZE as u32 - LINE_BYTES;
/// Where a compute job's discarded accesses land: a line of its own, so none
/// the GPU writes back holds a byte of the lists the CPU writes.
pub const DISCARD_OFFSET: u32 = LISTS_OFFSET + LISTS_BYTES;
/// Where the binner's tile allocation memory lies in the arena.
pub const TILE_ALLOC_OFFSET: u32 = DISCARD_OFFSET + LINE_BYTES;
/// The tile allocation memory: a transfer frame's.
pub const TILE_ALLOC_BYTES: u32 = tile_alloc_bytes(MAX_TRANSFER_TILES);
/// Where the binner's tile state lies.
pub const TILE_STATE_OFFSET: u32 = TILE_ALLOC_OFFSET + TILE_ALLOC_BYTES;
/// The tile state a transfer frame's binning writes.
pub const TILE_STATE_ARENA_BYTES: u32 = MAX_TRANSFER_TILES * TILE_STATE_BYTES;
/// Where the binner's overflow pool lies, handed over once a binning job
/// asks for more than its tile memory.
pub const OVERFLOW_OFFSET: u32 = TILE_STATE_OFFSET + TILE_STATE_ARENA_BYTES;
/// The overflow pool: a chunk past what a frame that bins nothing can ask.
pub const OVERFLOW_BYTES: u32 = CHUNK_BYTES;
/// Where an update's bytes are staged for the copy that lands them.
pub const STAGING_OFFSET: u32 = OVERFLOW_OFFSET + OVERFLOW_BYTES;
/// The most an update stages.
#[allow(clippy::cast_possible_truncation)] // whole: asserted below
pub const STAGING_BYTES: u32 = MAX_UPDATE_BYTES as u32;
/// A context's arena, whole.
pub const ARENA_BYTES: u32 = STAGING_OFFSET + STAGING_BYTES;

const _: () = assert!(
    DISCARD_OFFSET.is_multiple_of(LINE_BYTES)
        && DISCARD_BYTES <= LINE_BYTES
        && TILE_ALLOC_OFFSET as usize == PAGE_SIZE
        && (TILE_STATE_OFFSET as usize).is_multiple_of(PAGE_SIZE)
        && (OVERFLOW_OFFSET as usize).is_multiple_of(PAGE_SIZE)
        && (STAGING_OFFSET as usize).is_multiple_of(PAGE_SIZE)
        && (ARENA_BYTES as usize).is_multiple_of(PAGE_SIZE)
        && STAGING_BYTES as usize == MAX_UPDATE_BYTES,
    "the discard line is one, the binner's memories start on pages, and staging holds an update"
);

/// What each list's start is aligned to.
const LIST_ALIGN: usize = 64;

/// What a frame's texels become.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Source {
    /// The texels at this address, as many and laid out as the frame's own.
    Texels(Address),
    /// This word, in every texel.
    Word(u32),
}

/// One frame of a transfer: its texels at `dst`, `width` to a row.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TransferFrame {
    /// Its tiling.
    pub tiling: Tiling,
    /// Its first texel in memory.
    pub dst: Address,
    /// What its texels become.
    pub source: Source,
}

impl TransferFrame {
    /// A frame of `width` by `height` texels at `dst` from `source`, or
    /// `None` past what a frame holds.
    #[must_use]
    pub fn new(width: u32, height: u32, dst: Address, source: Source) -> Option<Self> {
        let tiling = Tiling::new(width, height, TRANSFER_BPP)?;
        (tiling.tiles() <= MAX_TRANSFER_TILES).then_some(Self {
            tiling,
            dst,
            source,
        })
    }

    /// The bytes it moves.
    #[must_use]
    pub const fn bytes(&self) -> u64 {
        self.tiling.width as u64 * self.tiling.height as u64 * TEXEL_BYTES as u64
    }
}

/// Where a frame's two lists lie: each one's first byte and the byte past
/// its last, which starts it.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Lists {
    /// The binning list.
    pub bin: (Address, Address),
    /// The rendering list.
    pub render: (Address, Address),
    /// The bytes they take from the arena's lists' first.
    pub len: usize,
}

/// Write `frame`'s lists into `out`, the arena's lists' bytes, the arena
/// reached at `arena`.
///
/// # Errors
///
/// Why a packet has no encoding, [`Unencodable::Full`] among them.
pub fn write_lists(
    frame: &TransferFrame,
    arena: Address,
    out: &mut [u8],
) -> Result<Lists, Unencodable> {
    let mut list = ListWriter::new(out, arena_address(arena, LISTS_OFFSET)?);
    let bin = write_binning(frame, &mut list)?;
    list.align(LIST_ALIGN)?;
    let tile = write_tile(frame, &mut list)?;
    list.align(LIST_ALIGN)?;
    let render = write_rendering(frame, arena, tile, &mut list)?;
    Ok(Lists {
        bin,
        render,
        len: list.written().len(),
    })
}

/// The binning list: the frame binned, nothing in it.
fn write_binning(
    frame: &TransferFrame,
    list: &mut ListWriter<'_>,
) -> Result<(Address, Address), Unencodable> {
    let start = list.address()?;
    for packet in [
        Packet::Layers(1),
        Packet::Binning(Binning {
            width: frame.tiling.width,
            height: frame.tiling.height,
            targets: 1,
            bpp: TRANSFER_BPP,
            multisample: false,
            double_buffer: false,
            initial_block: INITIAL_BLOCK,
            block: LIST_BLOCK,
        }),
        Packet::FlushVcdCache,
        Packet::StartTileBinning,
        Packet::Flush,
    ] {
        list.push(&packet)?;
    }
    Ok((start, list.address()?))
}

/// The list every tile runs: a copy's source loaded, the tile's binned list
/// run, and the tile stored.
fn write_tile(
    frame: &TransferFrame,
    list: &mut ListWriter<'_>,
) -> Result<(Address, Address), Unencodable> {
    let stride = frame.tiling.width * TEXEL_BYTES;
    let texels = |address| Transfer {
        buffer: TileBuffer::Colour(0),
        memory: MemoryFormat::Raster,
        format: ImageFormat::Rgba8Ui,
        decimate: Decimate::SampleZero,
        stride,
        address,
    };
    let start = list.address()?;
    list.push(&Packet::TileCoordinatesImplicit)?;
    if let Source::Texels(src) = frame.source {
        list.push(&Packet::Load(texels(src)))?;
    }
    for packet in [
        Packet::EndOfLoads,
        Packet::BranchToImplicitTileList,
        Packet::Store(texels(frame.dst)),
        Packet::EndOfTile,
        Packet::Return,
    ] {
        list.push(&packet)?;
    }
    Ok((start, list.address()?))
}

/// The rendering list over the binned frame, its tiles running `tile`, its
/// tile memory in the arena at `arena`.
fn write_rendering(
    frame: &TransferFrame,
    arena: Address,
    (tile_start, tile_end): (Address, Address),
    list: &mut ListWriter<'_>,
) -> Result<(Address, Address), Unencodable> {
    let tiling = &frame.tiling;
    let narrow = |value: u32| u16::try_from(value).map_err(|_| Unencodable::Range);
    let count = |value: u32| u8::try_from(value).map_err(|_| Unencodable::Range);
    let start = list.address()?;
    list.push(&Packet::Rendering(Rendering {
        width: narrow(tiling.width)?,
        height: narrow(tiling.height)?,
        targets: 1,
        bpp: TRANSFER_BPP,
        multisample: false,
        double_buffer: false,
        early_z_disable: true,
        depth: DepthType::F32,
    }))?;
    let fill = match frame.source {
        Source::Word(word) => {
            list.push(&Packet::ClearColour {
                target: 0,
                low: word,
                next: 0,
            })?;
            true
        }
        Source::Texels(_) => false,
    };
    for packet in [
        Packet::RenderTarget(TargetFormat {
            bpp: TRANSFER_BPP,
            kind: InternalType::U8,
            clamp: Clamp::None,
        }),
        Packet::DepthStencilClear {
            depth: 1.0f32.to_bits(),
            stencil: 0,
        },
        Packet::InitialBlockSize {
            size: INITIAL_BLOCK,
            auto_chained: true,
        },
        Packet::TileListBase(arena_address(arena, TILE_ALLOC_OFFSET)?),
        Packet::Supertiles(Supertiles {
            width: narrow(tiling.supertile_width)?,
            height: narrow(tiling.supertile_height)?,
            frame_width: count(tiling.supertiles_x)?,
            frame_height: count(tiling.supertiles_y)?,
            frame_width_tiles: narrow(tiling.tiles_x)?,
            frame_height_tiles: narrow(tiling.tiles_y)?,
        }),
    ] {
        list.push(&packet)?;
    }
    // A frame's first tiles store nothing, the first also clearing what a
    // fill leaves in every tile (Broadcom's GFXH-1742).
    for clears in [fill, false] {
        list.push(&Packet::TileCoordinates { column: 0, row: 0 })?;
        list.push(&Packet::EndOfLoads)?;
        list.push(&Packet::StoreNone)?;
        if clears {
            list.push(&Packet::ClearTileBuffers {
                colour: true,
                depth_stencil: true,
            })?;
        }
        list.push(&Packet::EndOfTile)?;
    }
    list.push(&Packet::FlushVcdCache)?;
    list.push(&Packet::GenericTileList {
        start: tile_start,
        end: tile_end,
    })?;
    for (column, row) in tiling.supertiles() {
        list.push(&Packet::SupertileCoordinates {
            column: count(column)?,
            row: count(row)?,
        })?;
    }
    list.push(&Packet::EndOfRendering)?;
    Ok((start, list.address()?))
}

/// The device address `offset` into the arena reached at `arena`.
///
/// # Errors
///
/// [`Unencodable::Range`] past the device's addresses.
pub fn arena_address(arena: Address, offset: u32) -> Result<Address, Unencodable> {
    arena.checked_add(offset).ok_or(Unencodable::Range)
}

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;
