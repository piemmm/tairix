//! A frame: what one binning job and one rendering job cover. Its pixels
//! fall in tiles, the tile buffer's unit, and its tiles in supertiles, the
//! order the renderer walks them in; the binner writes each tile a list,
//! and the memory those lists and their state take is the frame's own.

use crate::cl::{BlockSize, Bpp};

/// The widest and tallest frame the 4.2 renders.
pub const MAX_FRAME: u32 = 4096;

/// The most supertiles a frame holds; a frame no more than one supertile
/// wide or tall must still hold fewer than this along it.
pub const MAX_SUPERTILES: u32 = 256;

/// A tile list's first block, which the binner hands every tile as it
/// starts.
pub const INITIAL_BLOCK: BlockSize = BlockSize::Bytes128;

/// Each further block of a tile list.
pub const LIST_BLOCK: BlockSize = BlockSize::Bytes64;

/// The tile state a tile takes.
pub const TILE_STATE_BYTES: u32 = 256;

/// What the binner takes its further blocks out of, at a time.
pub const CHUNK_BYTES: u32 = 4096;

/// The first two chunks the binner takes, which it takes before it can raise
/// an out-of-memory interrupt: provided, so none is raised while they last.
const FIRST_CHUNKS_BYTES: u32 = 2 * CHUNK_BYTES;

/// The most tiles a transfer's frame covers: what the context's tile memory
/// is sized for.
pub const MAX_TRANSFER_TILES: u32 = 256;

/// A transfer's texel: one 32-bit word, moved whole.
pub const TEXEL_BYTES: u32 = 4;

/// A transfer's pixel in the tile buffer: its one word.
pub const TRANSFER_BPP: Bpp = Bpp::Bits32;

/// A tile's width and height for one render target of one sample a pixel at
/// `bpp`: the tile buffer holds the same bytes whatever the pixel's size.
#[must_use]
pub const fn tile_size(bpp: Bpp) -> (u32, u32) {
    match bpp {
        Bpp::Bits32 => (64, 64),
        Bpp::Bits64 => (64, 32),
        Bpp::Bits128 => (32, 32),
    }
}

/// A frame's tiling.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Tiling {
    /// Its width in pixels.
    pub width: u32,
    /// Its height in pixels.
    pub height: u32,
    /// A tile's width in pixels.
    pub tile_width: u32,
    /// A tile's height in pixels.
    pub tile_height: u32,
    /// Its width in tiles.
    pub tiles_x: u32,
    /// Its height in tiles.
    pub tiles_y: u32,
    /// A supertile's width in tiles.
    pub supertile_width: u32,
    /// A supertile's height in tiles.
    pub supertile_height: u32,
    /// Its width in supertiles.
    pub supertiles_x: u32,
    /// Its height in supertiles.
    pub supertiles_y: u32,
}

impl Tiling {
    /// The tiling of a frame of `width` by `height` pixels of one render
    /// target and one sample a pixel at `bpp`, or `None` past
    /// [`MAX_FRAME`] or for no pixels.
    #[must_use]
    pub fn new(width: u32, height: u32, bpp: Bpp) -> Option<Self> {
        if !(1..=MAX_FRAME).contains(&width) || !(1..=MAX_FRAME).contains(&height) {
            return None;
        }
        let (tile_width, tile_height) = tile_size(bpp);
        let tiles_x = width.div_ceil(tile_width);
        let tiles_y = height.div_ceil(tile_height);
        let (mut supertile_width, mut supertile_height) = (1, 1);
        loop {
            let supertiles_x = tiles_x.div_ceil(supertile_width);
            let supertiles_y = tiles_y.div_ceil(supertile_height);
            if supertiles_x < MAX_SUPERTILES
                && supertiles_y < MAX_SUPERTILES
                && supertiles_x * supertiles_y <= MAX_SUPERTILES
            {
                return Some(Self {
                    width,
                    height,
                    tile_width,
                    tile_height,
                    tiles_x,
                    tiles_y,
                    supertile_width,
                    supertile_height,
                    supertiles_x,
                    supertiles_y,
                });
            }
            if supertile_width < supertile_height {
                supertile_width += 1;
            } else {
                supertile_height += 1;
            }
        }
    }

    /// Its tiles.
    #[must_use]
    pub const fn tiles(&self) -> u32 {
        self.tiles_x * self.tiles_y
    }

    /// The tile allocation memory its binning needs: every tile's first
    /// block, in whole chunks, and the chunks the binner takes first.
    #[must_use]
    pub const fn tile_alloc_bytes(&self) -> u32 {
        tile_alloc_bytes(self.tiles())
    }

    /// The tile state its binning writes.
    #[must_use]
    pub const fn tile_state_bytes(&self) -> u32 {
        self.tiles() * TILE_STATE_BYTES
    }

    /// Each supertile, column by row, in the order the renderer is given
    /// them.
    pub fn supertiles(&self) -> impl Iterator<Item = (u32, u32)> {
        let columns = self.supertiles_x;
        (0..self.supertiles_y).flat_map(move |row| (0..columns).map(move |column| (column, row)))
    }
}

/// The tile allocation memory a frame of `tiles` needs.
#[must_use]
pub const fn tile_alloc_bytes(tiles: u32) -> u32 {
    (tiles * INITIAL_BLOCK.bytes()).div_ceil(CHUNK_BYTES) * CHUNK_BYTES + FIRST_CHUNKS_BYTES
}

/// The width and height of the next frame of a transfer of `texels` more:
/// as wide as a frame is, as many whole rows as a transfer's tiles reach,
/// so at most the last frame is a row of its own. `None` for none.
#[must_use]
pub fn transfer_frame(texels: u64) -> Option<(u32, u32)> {
    let width = u32::try_from(texels.min(u64::from(MAX_FRAME))).ok()?;
    if width == 0 {
        return None;
    }
    let (tile_width, tile_height) = tile_size(TRANSFER_BPP);
    let tile_rows = MAX_TRANSFER_TILES / width.div_ceil(tile_width);
    let most_rows = (tile_rows * tile_height).min(MAX_FRAME);
    let rows = u32::try_from((texels / u64::from(width)).min(u64::from(most_rows))).ok()?;
    Some((width, rows))
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
