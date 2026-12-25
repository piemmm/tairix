//! A transfer's frame: copies, fills and updates run through the tile buffer,
//! each frame a rectangle of 32-bit texels raster in memory, `width` to a row.
//! A copy loads each tile from its source and stores it; a fill stores tiles
//! cleared to its word. The binning list bins nothing, which writes every
//! tile's list empty for the rendering list's branch into it.
//!
//! Every list a frame runs, the binner's memory and a compute job's discard
//! line lie in its context's arena, at offsets fixed here.

use tairix_abi::memory::PAGE_SIZE;
use tairix_gpu::MAX_UPDATE_BYTES;

use tairix_inline::ArrayVec;

use crate::cl::{
    Address, Clamp, Decimate, DepthType, ImageFormat, InternalType, ListWriter, MemoryFormat,
    TargetFormat, TileBuffer, Transfer, Unencodable, MAX_TARGETS, WRITER_BYTES,
};
use crate::frame::{
    tile_alloc_bytes, Tiling, CHUNK_BYTES, MAX_TRANSFER_TILES, TEXEL_BYTES, TILE_STATE_BYTES,
    TRANSFER_CONTENTS,
};
use crate::info::LINE_BYTES;
use crate::lists::{Clear, FrameLists, Lists, FARTHEST};
use crate::platform::Carve;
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
        let tiling = Tiling::new(width, height, TRANSFER_CONTENTS)?;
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

/// Write `frame`'s lists into `arena`, a context's, `buffer` at a time.
///
/// # Errors
///
/// Why a packet has no encoding, [`Unencodable::Full`] among them.
pub fn write_lists<C: Carve>(
    frame: &TransferFrame,
    arena: &C,
    buffer: &mut [u8; WRITER_BYTES],
) -> Result<Lists, Unencodable> {
    let texels = |address| Transfer {
        buffer: TileBuffer::Colour(0),
        memory: MemoryFormat::Raster,
        format: ImageFormat::Rgba8Ui,
        blue_first: false,
        decimate: Decimate::SampleZero,
        pitch: frame.tiling.width * TEXEL_BYTES,
        address,
    };
    let mut targets = [TargetFormat::UNUSED; MAX_TARGETS];
    targets[0] = TargetFormat {
        bpp: TRANSFER_CONTENTS.bpp,
        kind: InternalType::U8,
        clamp: Clamp::None,
    };
    let mut clears = [None; MAX_TARGETS];
    let (mut loads, mut stores) = (ArrayVec::new(), ArrayVec::new());
    stores
        .try_push(texels(frame.dst))
        .map_err(|_| Unencodable::Full)?;
    match frame.source {
        Source::Word(word) => {
            clears[0] = Some(Clear {
                pixel: word.into(),
                padded_blocks: 0,
            });
        }
        Source::Texels(src) => loads.try_push(texels(src)).map_err(|_| Unencodable::Full)?,
    }
    let lists = FrameLists {
        tiling: frame.tiling,
        contents: TRANSFER_CONTENTS,
        targets,
        clears,
        depth: DepthType::F32,
        depth_clear: FARTHEST,
        cleared: clears[0].is_some(),
        early: None,
        area: frame.tiling.whole(),
        loads,
        stores,
        draws: false,
    };
    let part = LISTS_OFFSET as usize..(LISTS_OFFSET + LISTS_BYTES) as usize;
    let mut list = ListWriter::new(arena, part, buffer);
    let bin = (
        lists.open_binning(&mut list)?,
        FrameLists::close_binning(&mut list)?,
    );
    let tile_alloc = arena_address(arena.address(), TILE_ALLOC_OFFSET)?;
    let render = lists.write_rendering(tile_alloc, &mut list)?;
    list.finish()?;
    Ok(Lists { bin, render })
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
