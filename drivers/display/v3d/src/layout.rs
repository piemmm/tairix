//! Where an image's texels lie in the GPU's memory: the layouts the TMU
//! derives from an image's first level, as Mesa's `v3dv` lays images out
//! (MIT), so that what the driver places is what the TMU reads
//! (`plans/GPU.md` GP9.7 decision 1).
//!
//! Within a level a texel's place depends on the level's tiling alone: raster
//! rows; a line of utiles, each 64 bytes of texels in raster order; UIF
//! blocks, two utiles by two, in one or two columns; or UIF columns four
//! blocks wide, every other column's rows swizzled where a column is a whole
//! page cache tall.

use tairix_gpu::{Error, Extent3d, ImageDimension};
use tairix_inline::ArrayVec;

use crate::backend::DEVICE_ADDRESSES;
use crate::cl::MemoryFormat;

/// The widest, tallest and deepest image the TMU reads.
pub const MAX_IMAGE_DIMENSION: u32 = 4096;

/// The most levels an image holds: down to one texel from the widest.
pub const MAX_LEVELS: usize = MAX_IMAGE_DIMENSION.ilog2() as usize + 1;

/// The most layers an image holds.
pub const MAX_LAYERS: u32 = 2048;

/// What a raster row, the TMU's base address and an array's stride are
/// whole multiples of.
const ALIGNMENT_BYTES: u32 = 64;

/// A utile: the least unit of every tiling.
pub(crate) const UTILE_BYTES: u32 = 64;

/// The UIF blocks a UIF column is wide.
const COLUMN_BLOCKS: u32 = 4;

/// A row of a UIF column: four blocks of four utiles.
const BLOCK_ROW_BYTES: u32 = COLUMN_BLOCKS * 4 * UTILE_BYTES;

/// A page of one of the memory's banks, as the UIF configuration states it.
const BANK_PAGE_BYTES: u32 = 4096;

/// The banks the memory's pages are spread over.
const BANKS: u32 = 8;

/// The block rows of a column one bank page holds.
const PAGE_ROWS: u32 = BANK_PAGE_BYTES / BLOCK_ROW_BYTES;

/// The block rows of a column a page of every bank holds: the page cache.
const PAGE_CACHE_ROWS: u32 = PAGE_ROWS * BANKS;

/// The block rows a page and a half holds, the least distance a column's
/// padding keeps pages of one bank apart.
const PAGE_AND_HALF_ROWS: u32 = PAGE_ROWS * 3 / 2;

/// The block rows an odd column's rows are swizzled by: half the page cache,
/// so its banks are the even columns' others.
const XOR_ROWS: u32 = PAGE_CACHE_ROWS / 2;

const _: () = assert!(
    BANK_PAGE_BYTES.is_multiple_of(BLOCK_ROW_BYTES) && PAGE_AND_HALF_ROWS < PAGE_CACHE_ROWS,
    "a page holds whole block rows, and a page and a half less than the cache"
);

/// The bytes a texel takes: each size a utile holds a whole number of.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TexelBytes {
    /// One.
    One,
    /// Two.
    Two,
    /// Four.
    Four,
    /// Eight.
    Eight,
    /// Sixteen.
    Sixteen,
}

impl TexelBytes {
    /// Texels of `bytes`, or `None` for a size no tiling holds.
    #[must_use]
    pub const fn new(bytes: u32) -> Option<Self> {
        Some(match bytes {
            1 => Self::One,
            2 => Self::Two,
            4 => Self::Four,
            8 => Self::Eight,
            16 => Self::Sixteen,
            _ => return None,
        })
    }

    /// Its bytes.
    #[must_use]
    pub const fn get(self) -> u32 {
        match self {
            Self::One => 1,
            Self::Two => 2,
            Self::Four => 4,
            Self::Eight => 8,
            Self::Sixteen => 16,
        }
    }

    /// A utile's width and height in texels.
    #[must_use]
    pub const fn utile(self) -> (u32, u32) {
        match self {
            Self::One => (8, 8),
            Self::Two => (8, 4),
            Self::Four => (4, 4),
            Self::Eight => (4, 2),
            Self::Sixteen => (2, 2),
        }
    }

    /// A UIF block's width and height in texels.
    pub(crate) const fn block(self) -> (u32, u32) {
        let (width, height) = self.utile();
        (2 * width, 2 * height)
    }
}

/// The steps of the utile index of a texel of a level laid out in utiles:
/// for the texel's utile column `ux` and row `uy`, its utile lies at
/// `(ux & 1) * Right + (uy & 1) * Down + (ux >> 1 & 3) * Block +
/// (ux >> 3) * Column + by * Row`, where `by` is `uy >> 1`, exclusive-ored
/// with `Swizzle` in every odd column of `ux >> 3`. Each tiling but raster
/// is one choice of the six ([`Level::utile_steps`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum UtileStep {
    /// Utiles from an even utile column to the odd beside it.
    Right,
    /// Utiles from an even utile row to the odd below it.
    Down,
    /// Utiles from one pair of utile columns to the next within four.
    Block,
    /// Utiles from one run of four pairs of utile columns to the next.
    Column,
    /// Utiles from one pair of utile rows to the next.
    Row,
    /// The pairs of utile rows exclusive-ored in an odd run of columns.
    Swizzle,
}

/// How many [`UtileStep`]s there are.
pub const UTILE_STEPS: usize = core::mem::variant_count::<UtileStep>();

/// How an image is made, as far as its layout goes.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Shape {
    /// The bytes each texel takes.
    pub texel: TexelBytes,
    /// How many axes it has.
    pub dimension: ImageDimension,
    /// Its first level's size.
    pub extent: Extent3d,
    /// How many levels it has.
    pub levels: u32,
    /// How many layers it has: one for a 3D image.
    pub layers: u32,
    /// Whether it holds four samples a texel.
    pub multisampled: bool,
}

/// One level of an image, as each of its layers holds it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Level {
    /// How its texels lie.
    pub tiling: MemoryFormat,
    /// Its first byte, from its layer's first.
    pub offset: u64,
    /// Its texels across: twice the level's width for a four-sample image.
    pub width: u32,
    /// Its texels down, likewise.
    pub height: u32,
    /// Its slices: a 3D level's depth, else one.
    pub depth: u32,
    /// The bytes from one row of its padded texels to the next.
    pub stride: u64,
    /// Its rows, padding included.
    pub padded_height: u32,
    /// The UIF block rows padding a UIF level's columns.
    pub column_pad: u32,
    /// The bytes one slice takes.
    pub slice_bytes: u64,
}

impl Level {
    /// The byte of the texel at `x`, `y` and slice `z`, from the level's first
    /// byte; `None` past the level.
    #[must_use]
    pub fn texel_offset(&self, texel: TexelBytes, [x, y, z]: [u32; 3]) -> Option<u64> {
        (x < self.width && y < self.height && z < self.depth)
            .then(|| u64::from(z) * self.slice_bytes + self.place(texel, x, y))
    }

    /// Each [`UtileStep`] of the level's tiling, in their order, for texels
    /// of `texel` bytes; `None` for a raster level, whose texels lie in no
    /// utile.
    #[must_use]
    pub fn utile_steps(&self, texel: TexelBytes) -> Option<[u32; UTILE_STEPS]> {
        let (_, utile_height) = texel.utile();
        let (_, block_height) = texel.block();
        Some(match self.tiling {
            MemoryFormat::Raster => return None,
            // A line of utiles: across where the level is one utile tall,
            // else down.
            MemoryFormat::LinearTile if self.height <= utile_height => [1, 0, 2, 8, 0, 0],
            MemoryFormat::LinearTile => [0, 1, 0, 0, 2, 0],
            MemoryFormat::UbLinearOne => [1, 2, 4, 0, 4, 0],
            MemoryFormat::UbLinearTwo => [1, 2, 4, 0, 8, 0],
            MemoryFormat::Uif | MemoryFormat::UifXor => {
                let column = self.padded_height / block_height * COLUMN_BLOCKS * 4;
                let swizzle = if self.tiling == MemoryFormat::UifXor {
                    XOR_ROWS
                } else {
                    0
                };
                [1, 2, 4, column, COLUMN_BLOCKS * 4, swizzle]
            }
        })
    }

    /// The byte of `x`, `y` within a slice.
    fn place(&self, texel: TexelBytes, x: u32, y: u32) -> u64 {
        let utile = u64::from(UTILE_BYTES);
        let block_bytes = 4 * utile;
        let (utile_width, utile_height) = texel.utile();
        let (block_width, block_height) = texel.block();
        let in_utile =
            || u64::from(y % utile_height * utile_width + x % utile_width) * u64::from(texel.get());
        // A UIF block's four utiles: left then right, top then bottom.
        let in_block = || {
            in_utile()
                + u64::from(x % block_width >= utile_width) * utile
                + u64::from(y % block_height >= utile_height) * 2 * utile
        };
        match self.tiling {
            MemoryFormat::Raster => {
                u64::from(y) * self.stride + u64::from(x) * u64::from(texel.get())
            }
            // One of the two indices is zero: the level is a line of utiles.
            MemoryFormat::LinearTile => {
                u64::from(x / utile_width + y / utile_height) * utile + in_utile()
            }
            MemoryFormat::UbLinearOne | MemoryFormat::UbLinearTwo => {
                let columns = if self.tiling == MemoryFormat::UbLinearOne {
                    1
                } else {
                    2
                };
                u64::from(y / block_height * columns + x / block_width) * block_bytes + in_block()
            }
            MemoryFormat::Uif | MemoryFormat::UifXor => {
                let column_rows = self.padded_height / block_height;
                let (block_x, mut block_y) = (x / block_width, y / block_height);
                let column = block_x / COLUMN_BLOCKS;
                if self.tiling == MemoryFormat::UifXor && column % 2 == 1 {
                    block_y ^= XOR_ROWS;
                }
                let block = (u64::from(column) * u64::from(column_rows) + u64::from(block_y))
                    * u64::from(COLUMN_BLOCKS)
                    + u64::from(block_x % COLUMN_BLOCKS);
                block * block_bytes + in_block()
            }
        }
    }
}

/// A layer's mip chain as the TMU finds it from its first level: each
/// level's tiling and place, the smallest level first in memory and the
/// first level last, starting on the alignment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Chain {
    levels: ArrayVec<Level, MAX_LEVELS>,
    bytes: u64,
}

impl Chain {
    /// The `levels` levels of an image of `dimension` of texels of `texel`,
    /// its first level `extent` as laid — a four-sample image's twice as wide
    /// and tall — and UIF whatever its size where `uif`. `None` for no texels
    /// or levels, or more levels than the first level's size halves through.
    #[must_use]
    pub fn new(
        texel: TexelBytes,
        dimension: ImageDimension,
        extent: Extent3d,
        levels: u32,
        uif: bool,
    ) -> Option<Self> {
        let longest = extent.width.max(extent.height).max(extent.depth);
        if extent.width == 0 || extent.height == 0 || extent.depth == 0 || levels == 0 {
            return None;
        }
        if levels > longest.ilog2() + 1 || levels as usize > MAX_LEVELS {
            return None;
        }
        // From the second level's size, as the TMU pads them.
        let padded = |size: u32| 2 * minify(size, 1).next_power_of_two();
        let first = Laid {
            texel,
            dimension,
            extent,
            uif,
            padded: [
                padded(extent.width),
                padded(extent.height),
                padded(extent.depth),
            ],
        };
        let mut chain = ArrayVec::<Level, MAX_LEVELS>::new();
        let mut offset = 0u64;
        for level in (0..levels).rev() {
            let (laid, bytes) = first.level(level, offset);
            chain.try_push(laid).ok()?;
            offset += bytes;
        }
        chain.as_mut_slice().reverse();
        // The first level, last in the chain, starts on the alignment: what
        // that takes goes before the smallest level.
        let start = chain.first().map_or(0, |level| level.offset);
        let lead = start.next_multiple_of(alignment(dimension)) - start;
        for level in chain.as_mut_slice() {
            level.offset += lead;
        }
        Some(Self {
            levels: chain,
            bytes: offset + lead,
        })
    }

    /// Each level, the first first.
    #[must_use]
    pub fn levels(&self) -> &[Level] {
        &self.levels
    }

    /// The bytes the chain takes, from its lead to its first level's end.
    #[must_use]
    pub const fn bytes(&self) -> u64 {
        self.bytes
    }
}

/// An image's layout: each level's, each layer a whole mip chain.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImageLayout {
    shape: Shape,
    chain: Chain,
    layer_stride: u64,
    size: u64,
}

impl ImageLayout {
    /// The layout of an image of `shape`, as the TMU derives it.
    ///
    /// # Errors
    ///
    /// [`Error::Empty`] for no texels, levels or layers, [`Error::Shape`] for
    /// a size or sample count its dimension does not take, and
    /// [`Error::TooLarge`] past the TMU's sizes, past the levels its size
    /// halves through, or for an image larger than the GPU addresses.
    pub fn new(shape: Shape) -> Result<Self, Error> {
        check(&shape)?;
        let samples_side = u32::from(shape.multisampled);
        let laid = Extent3d {
            width: shape.extent.width << samples_side,
            height: shape.extent.height << samples_side,
            depth: shape.extent.depth,
        };
        // `check` bounds the levels by the size they halve through.
        let chain = Chain::new(
            shape.texel,
            shape.dimension,
            laid,
            shape.levels,
            shape.multisampled,
        )
        .ok_or(Error::TooLarge)?;
        let (layer_stride, size) = if shape.dimension == ImageDimension::D3 {
            (0, chain.bytes)
        } else {
            let stride = chain.bytes.next_multiple_of(u64::from(ALIGNMENT_BYTES));
            (stride, stride * u64::from(shape.layers - 1) + chain.bytes)
        };
        if size > DEVICE_ADDRESSES {
            return Err(Error::TooLarge);
        }
        Ok(Self {
            shape,
            chain,
            layer_stride,
            size,
        })
    }

    /// What it lays out.
    #[must_use]
    pub const fn shape(&self) -> &Shape {
        &self.shape
    }

    /// Each level, the first first.
    #[must_use]
    pub fn levels(&self) -> &[Level] {
        self.chain.levels()
    }

    /// The bytes from one layer's first byte to the next's: none for a 3D
    /// image, which has one.
    #[must_use]
    pub const fn layer_stride(&self) -> u64 {
        self.layer_stride
    }

    /// The bytes it takes, every layer included.
    #[must_use]
    pub const fn size(&self) -> u64 {
        self.size
    }

    /// What its first byte's address is a whole multiple of: a bank page for
    /// a tiled image, so its first level starts one.
    #[must_use]
    pub const fn alignment(&self) -> u64 {
        alignment(self.shape.dimension)
    }

    /// The byte of the texel at `texel`'s `x`, `y` and slice in `level` of
    /// `layer`, from the image's first byte; `None` past the image.
    #[must_use]
    pub fn texel_offset(&self, level: u32, layer: u32, texel: [u32; 3]) -> Option<u64> {
        if layer >= self.shape.layers {
            return None;
        }
        let level = self.levels().get(usize::try_from(level).ok()?)?;
        let within = level.texel_offset(self.shape.texel, texel)?;
        Some(u64::from(layer) * self.layer_stride + level.offset + within)
    }
}

/// Refuse a shape the TMU lays out no image of.
fn check(shape: &Shape) -> Result<(), Error> {
    let Extent3d {
        width,
        height,
        depth,
    } = shape.extent;
    if width == 0 || height == 0 || depth == 0 || shape.levels == 0 || shape.layers == 0 {
        return Err(Error::Empty);
    }
    let shaped = match shape.dimension {
        ImageDimension::D1 => height == 1 && depth == 1,
        ImageDimension::D2 => depth == 1,
        ImageDimension::D3 => shape.layers == 1,
    };
    let sampled =
        !shape.multisampled || (shape.dimension == ImageDimension::D2 && shape.levels == 1);
    if !shaped || !sampled {
        return Err(Error::Shape);
    }
    let longest = width.max(height).max(depth);
    if longest > MAX_IMAGE_DIMENSION
        || shape.layers > MAX_LAYERS
        || shape.levels > longest.ilog2() + 1
    {
        return Err(Error::TooLarge);
    }
    Ok(())
}

/// What a chain's levels are laid from: its first level as laid, whether
/// that is UIF whatever its size, and the size the levels past the second are
/// halved from.
struct Laid {
    texel: TexelBytes,
    dimension: ImageDimension,
    extent: Extent3d,
    uif: bool,
    padded: [u32; 3],
}

impl Laid {
    /// Level `level`, laid out from `offset`, and the bytes it takes.
    fn level(&self, level: u32, offset: u64) -> (Level, u64) {
        let Self {
            texel,
            dimension,
            extent,
            ..
        } = *self;
        let [padded_width, padded_height, padded_depth] = self.padded;
        let (width, height) = if level < 2 {
            (minify(extent.width, level), minify(extent.height, level))
        } else {
            (minify(padded_width, level), minify(padded_height, level))
        };
        let slices = if level == 0 {
            extent.depth
        } else {
            minify(padded_depth, level)
        };
        let may_line = level != 0 || !self.uif;
        let tiled = tile(texel, dimension, may_line, width, height);
        let (block_width, block_height) = texel.block();
        let stride = u64::from(tiled.width) * u64::from(texel.get());
        let slice_bytes = u64::from(tiled.height) * stride;
        let mut bytes = slice_bytes * u64::from(slices);
        // The TMU starts the second level on a page where a level from it
        // down may be swizzled.
        if level == 1
            && tiled.width > COLUMN_BLOCKS * block_width
            && tiled.height > (PAGE_CACHE_ROWS - PAGE_AND_HALF_ROWS) * block_height
        {
            bytes = bytes.next_multiple_of(u64::from(BANK_PAGE_BYTES));
        }
        let laid = Level {
            tiling: tiled.tiling,
            offset,
            width: minify(extent.width, level),
            height: minify(extent.height, level),
            depth: if dimension == ImageDimension::D3 {
                minify(extent.depth, level)
            } else {
                1
            },
            stride,
            padded_height: tiled.height,
            column_pad: tiled.column_pad,
            slice_bytes,
        };
        (laid, bytes)
    }
}

/// A level's tiling and the texels it is padded to.
struct Tiled {
    tiling: MemoryFormat,
    width: u32,
    height: u32,
    column_pad: u32,
}

/// How a level of an image of `dimension` holding `width` by `height` texels
/// is tiled; `may_line` where it may be other than UIF.
fn tile(
    texel: TexelBytes,
    dimension: ImageDimension,
    may_line: bool,
    width: u32,
    height: u32,
) -> Tiled {
    let (utile_width, utile_height) = texel.utile();
    let (block_width, block_height) = texel.block();
    let flat = |tiling, width, height| Tiled {
        tiling,
        width,
        height,
        column_pad: 0,
    };
    if dimension == ImageDimension::D1 {
        flat(
            MemoryFormat::Raster,
            width.next_multiple_of(ALIGNMENT_BYTES / texel.get()),
            height,
        )
    } else if may_line && (width <= utile_width || height <= utile_height) {
        flat(
            MemoryFormat::LinearTile,
            width.next_multiple_of(utile_width),
            height.next_multiple_of(utile_height),
        )
    } else if may_line && width <= 2 * block_width {
        let columns = width.div_ceil(block_width);
        let tiling = if columns == 1 {
            MemoryFormat::UbLinearOne
        } else {
            MemoryFormat::UbLinearTwo
        };
        flat(
            tiling,
            columns * block_width,
            height.next_multiple_of(block_height),
        )
    } else {
        let rows = height.div_ceil(block_height);
        let column_pad = pad_rows(rows);
        let rows = rows + column_pad;
        Tiled {
            tiling: if rows.is_multiple_of(PAGE_CACHE_ROWS) {
                MemoryFormat::UifXor
            } else {
                MemoryFormat::Uif
            },
            width: width.next_multiple_of(COLUMN_BLOCKS * block_width),
            height: rows * block_height,
            column_pad,
        }
    }
}

/// What an image of `dimension`'s first byte is a multiple of.
const fn alignment(dimension: ImageDimension) -> u64 {
    match dimension {
        ImageDimension::D1 => ALIGNMENT_BYTES as u64,
        ImageDimension::D2 | ImageDimension::D3 => BANK_PAGE_BYTES as u64,
    }
}

/// `size` halved `level` times, and never below one.
const fn minify(size: u32, level: u32) -> u32 {
    let halved = size >> level;
    if halved == 0 {
        1
    } else {
        halved
    }
}

/// The block rows a UIF column `rows` tall is padded by, as the TMU pads it:
/// so a page of one bank lies at least half a page from the same bank's page
/// in the next column, or up to a whole page cache, which the swizzle then
/// separates.
const fn pad_rows(rows: u32) -> u32 {
    let into_cache = rows % PAGE_CACHE_ROWS;
    if into_cache == 0 {
        0
    } else if into_cache < PAGE_AND_HALF_ROWS {
        if rows < PAGE_CACHE_ROWS {
            0
        } else {
            PAGE_AND_HALF_ROWS - into_cache
        }
    } else if into_cache > PAGE_CACHE_ROWS - PAGE_AND_HALF_ROWS {
        PAGE_CACHE_ROWS - into_cache
    } else {
        0
    }
}

#[cfg(test)]
#[path = "layout_tests.rs"]
mod tests;
