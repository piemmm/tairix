//! A frame: what one binning job and one rendering job cover. Its pixels
//! fall in tiles, the tile buffer's unit, and its tiles in supertiles, the
//! order the renderer walks them in; the binner writes each tile a list,
//! and the memory those lists and their state take is the frame's own.

use tairix_gpu::Rect;

use crate::cl::{BlockSize, Bpp, TileContents};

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

/// What a transfer's tiles hold: the one word of each pixel.
pub const TRANSFER_CONTENTS: TileContents = TileContents {
    targets: 1,
    bpp: Bpp::Bits32,
    multisample: false,
};

/// The widths and heights of a tile, the largest first.
const TILE_SIZES: [(u32, u32); 7] = [
    (64, 64),
    (64, 32),
    (32, 32),
    (32, 16),
    (16, 16),
    (16, 8),
    (8, 8),
];

/// The width and height of a tile of `contents`: halved as the pixel's widest
/// target, its targets or its samples double what the tile buffer holds of it.
#[must_use]
pub const fn tile_size(contents: TileContents) -> (u32, u32) {
    let targets = match contents.targets {
        0 | 1 => 0,
        2 => 1,
        _ => 2,
    };
    let samples = if contents.multisample { 2 } else { 0 };
    let pixel = match contents.bpp {
        Bpp::Bits32 => 0,
        Bpp::Bits64 => 1,
        Bpp::Bits128 => 2,
    };
    TILE_SIZES[targets + samples + pixel]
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
    /// The tiling of a frame of `width` by `height` pixels whose tiles hold
    /// `contents`, or `None` past [`MAX_FRAME`] or for no pixels.
    #[must_use]
    pub fn new(width: u32, height: u32, contents: TileContents) -> Option<Self> {
        if !(1..=MAX_FRAME).contains(&width) || !(1..=MAX_FRAME).contains(&height) {
            return None;
        }
        let (tile_width, tile_height) = tile_size(contents);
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

    /// Every pixel of it.
    #[must_use]
    pub const fn whole(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }
    }

    /// Whether `area` is every pixel of the supertiles it meets but those past the
    /// edge of `within`, the extent of what they are stored to.
    #[must_use]
    pub const fn holds_whole(&self, area: Rect, within: (u32, u32)) -> bool {
        const fn along(at: u32, size: u32, all: u32, supertile: u32) -> bool {
            let end = at.saturating_add(size);
            at.is_multiple_of(supertile) && (end.is_multiple_of(supertile) || end >= all)
        }
        let across = self.supertile_width * self.tile_width;
        let down = self.supertile_height * self.tile_height;
        along(area.x, area.width, within.0, across) && along(area.y, area.height, within.1, down)
    }

    /// Each supertile, column by row, that `area` of the frame meets, in the
    /// order the renderer is given them.
    pub fn supertiles(&self, area: Rect) -> impl Iterator<Item = (u32, u32)> {
        let met = |at: u32, size: u32, all: u32, supertile: u32| {
            let first = at / supertile;
            let end = if size == 0 {
                first
            } else {
                at.saturating_add(size).div_ceil(supertile).min(all)
            };
            first..end
        };
        let columns = met(
            area.x,
            area.width,
            self.supertiles_x,
            self.supertile_width * self.tile_width,
        );
        met(
            area.y,
            area.height,
            self.supertiles_y,
            self.supertile_height * self.tile_height,
        )
        .flat_map(move |row| columns.clone().map(move |column| (column, row)))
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
    let (tile_width, tile_height) = tile_size(TRANSFER_CONTENTS);
    let tile_rows = MAX_TRANSFER_TILES / width.div_ceil(tile_width);
    let most_rows = (tile_rows * tile_height).min(MAX_FRAME);
    let rows = u32::try_from((texels / u64::from(width)).min(u64::from(most_rows))).ok()?;
    Some((width, rows))
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
