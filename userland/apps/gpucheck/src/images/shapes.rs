//! Images of every texel size and of shapes a tiled device lays out each its
//! own way — full chains in layers, tall and odd heights, a row and a column,
//! slices and rows in layers — each level of each layer filled with texels of
//! its own, cleared and copied in part between them, and read back whole, then
//! parts of some, from a tile's corner and from none. A device that sizes or
//! strides any level apart from where its copies place it leaves a neighbour's
//! texels where these differ.

use alloc::vec::Vec;

use tairix_gpu::{
    Aspects, BufferImageCopy, BufferUsage, ClearValue, CommandBuffer, Context, Error, Extent3d,
    Format, Image, ImageCopy, ImageDesc, ImageDimension, ImageRange, ImageSubresource, ImageUsage,
    Origin3d,
};

use super::{key_words, placed, read_back};
use crate::{buffer, submit};

/// What a shape is made for: copied into, out of and cleared.
const COPIED: ImageUsage = ImageUsage::TRANSFER_SRC.with(ImageUsage::TRANSFER_DST);

/// An image of `format`, `dimension` and first level `[width, height,
/// depth]`, of `levels` and `layers`.
const fn shape(
    format: Format,
    dimension: ImageDimension,
    [width, height, depth]: [u32; 3],
    (levels, layers): (u32, u32),
) -> ImageDesc {
    ImageDesc {
        dimension,
        format,
        extent: Extent3d {
            width,
            height,
            depth,
        },
        mip_levels: levels,
        array_layers: layers,
        samples: 1,
        usage: COPIED,
    }
}

/// The shapes the image work copies through, in the order it reads them
/// back.
pub const SHAPES: [ImageDesc; 11] = {
    use Format::{R16Uint, R32Uint, R8Uint, Rg32Uint, Rgba32Uint};
    use ImageDimension::{D1, D2, D3};
    [
        // A full chain in two layers of a texel of each size.
        shape(R8Uint, D2, [64, 64, 1], (7, 2)),
        shape(R16Uint, D2, [64, 64, 1], (7, 2)),
        shape(R32Uint, D2, [64, 64, 1], (7, 2)),
        shape(Rg32Uint, D2, [64, 64, 1], (7, 2)),
        shape(Rgba32Uint, D2, [64, 64, 1], (7, 2)),
        // Tall: a power of two, and a little past one.
        shape(R32Uint, D2, [64, 256, 1], (1, 1)),
        shape(R32Uint, D2, [64, 264, 1], (2, 1)),
        // A row and a column.
        shape(R32Uint, D2, [70, 3, 1], (1, 1)),
        shape(R32Uint, D2, [3, 70, 1], (1, 1)),
        shape(R32Uint, D3, [9, 10, 5], (3, 1)),
        shape(R8Uint, D1, [100, 1, 1], (3, 2)),
    ]
};

/// The chains, one of a texel of each size.
const CHAINS: core::ops::Range<usize> = 0..5;
/// The chain of four-byte texels, and the shapes copied into and out of it.
const CHAIN: usize = 2;
const TALL: usize = 5;
const PADDED: usize = 6;
const ROW: usize = 7;
const COLUMN: usize = 8;
const VOLUME: usize = 9;
const LINE: usize = 10;

/// Parts of the first level of some shapes, read back after the whole of each:
/// the shape, the part's first texel and its texels across and down. A tiled
/// device may copy one from the corner of a tile of 64 texels square, or half
/// that either way for wider texels, tile by tile.
const PARTS: [(usize, [u32; 2], [u32; 2]); 6] = [
    (CHAIN + 1, [0, 32], [64, 20]),
    (CHAIN + 2, [32, 32], [31, 32]),
    (TALL, [0, 64], [37, 100]),
    (TALL, [3, 70], [50, 60]),
    (PADDED, [0, 128], [64, 136]),
    (ROW, [64, 0], [6, 3]),
];

/// The first texels and extents of shape `index`'s parts.
fn parts(index: usize) -> impl Iterator<Item = ([u32; 2], [u32; 2])> {
    PARTS
        .into_iter()
        .filter(move |&(of, ..)| of == index)
        .map(|(_, from, extent)| (from, extent))
}

/// The bytes a texel of `desc`'s colour takes.
fn texel_bytes(desc: &ImageDesc) -> Result<u32, Error> {
    desc.format
        .copy_bytes(Aspects::COLOR)
        .ok_or(Error::Malformed)
}

/// The tightly packed copies of every level of `desc`, all its layers each,
/// one after another from offset 0, and the bytes they take together.
fn whole(desc: &ImageDesc) -> Result<(Vec<BufferImageCopy>, u64), Error> {
    let texel = texel_bytes(desc)?;
    let mut regions = Vec::new();
    regions
        .try_reserve_exact(desc.mip_levels as usize)
        .map_err(|_| Error::OutOfMemory)?;
    let mut offset = 0u64;
    for level in 0..desc.mip_levels {
        let extent = desc.level_extent(level);
        regions.push(BufferImageCopy {
            buffer_offset: offset,
            bytes_per_row: extent.width * texel,
            rows_per_image: extent.height,
            image: ImageSubresource {
                aspect: Aspects::COLOR,
                level,
                base_layer: 0,
                layers: desc.array_layers,
            },
            origin: Origin3d { x: 0, y: 0, z: 0 },
            extent,
        });
        offset += level_bytes(desc, level, texel);
    }
    Ok((regions, offset))
}

/// The bytes level `level` of `desc` takes packed, all its layers, of
/// texels of `texel` bytes.
fn level_bytes(desc: &ImageDesc, level: u32, texel: u32) -> u64 {
    let extent = desc.level_extent(level);
    u64::from(extent.width)
        * u64::from(extent.height)
        * u64::from(extent.depth)
        * u64::from(desc.array_layers)
        * u64::from(texel)
}

/// What is read back of shape `index`, of `desc`: the whole of it, then each of
/// its parts packed, and the bytes they take together.
fn read_out(index: usize, desc: &ImageDesc) -> Result<(Vec<BufferImageCopy>, u64), Error> {
    let texel = texel_bytes(desc)?;
    let (mut regions, mut offset) = whole(desc)?;
    regions
        .try_reserve_exact(parts(index).count())
        .map_err(|_| Error::OutOfMemory)?;
    for ([x, y], [width, height]) in parts(index) {
        regions.push(BufferImageCopy {
            buffer_offset: offset,
            bytes_per_row: width * texel,
            rows_per_image: height,
            image: at(0, 0),
            origin: Origin3d { x, y, z: 0 },
            extent: Extent3d {
                width,
                height,
                depth: 1,
            },
        });
        offset += u64::from(width) * u64::from(height) * u64::from(texel);
    }
    Ok((regions, offset))
}

/// Where byte `at` of what is read back of shape `index` lies: its level, its
/// layer and its byte within that layer of that level; `None` past its parts.
#[must_use]
pub fn place(index: usize, mut at: u64) -> Option<(u32, u32, u64)> {
    let desc = SHAPES.get(index)?;
    let texel = texel_bytes(desc).ok()?;
    for level in 0..desc.mip_levels {
        let bytes = level_bytes(desc, level, texel);
        if at < bytes {
            let layer_bytes = bytes / u64::from(desc.array_layers);
            let layer = u32::try_from(at / layer_bytes).ok()?;
            return Some((level, layer, at % layer_bytes));
        }
        at -= bytes;
    }
    let texel = u64::from(texel);
    for (from, extent) in parts(index) {
        let [x, y, width, height] = [from[0], from[1], extent[0], extent[1]].map(u64::from);
        let row = width * texel;
        if at < row * height {
            let above = (y + at / row) * u64::from(desc.extent.width);
            return Some((0, 0, (above + x) * texel + at % row));
        }
        at -= row * height;
    }
    None
}

/// Texels of their own for every byte of shape `index`.
fn texels(index: usize, len: u64) -> Result<Vec<u8>, Error> {
    let len = usize::try_from(len).map_err(|_| Error::TooLarge)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|_| Error::OutOfMemory)?;
    let seed = tairix_mix::numbered(SEED, index as u64);
    bytes.extend(
        (0..)
            .flat_map(|at| tairix_mix::numbered(seed, at).to_le_bytes())
            .take(len),
    );
    Ok(bytes)
}

/// The seed every shape's texels are keyed from.
const SEED: u64 = 0x5a4e_7e15;

/// A layer of a level of a colour image.
const fn at(level: u32, layer: u32) -> ImageSubresource {
    ImageSubresource {
        aspect: Aspects::COLOR,
        level,
        base_layer: layer,
        layers: 1,
    }
}

/// A copy of `[width, height]` from `src`'s `from` to `dst`'s `to`.
const fn copy(
    (src, from): (ImageSubresource, [u32; 3]),
    (dst, to): (ImageSubresource, [u32; 2]),
    [width, height]: [u32; 2],
) -> ImageCopy {
    ImageCopy {
        src,
        src_origin: Origin3d {
            x: from[0],
            y: from[1],
            z: from[2],
        },
        dst,
        dst_origin: Origin3d {
            x: to[0],
            y: to[1],
            z: 0,
        },
        extent: Extent3d {
            width,
            height,
            depth: 1,
        },
    }
}

/// Some levels of `chain`, shape `index`, cleared, and part of another copied
/// into its first.
fn clear_and_copy_within(
    commands: &mut CommandBuffer,
    chain: &Image,
    index: usize,
) -> Result<(), Error> {
    let cleared = ImageRange {
        aspects: Aspects::COLOR,
        base_level: 2,
        levels: 3,
        base_layer: 1,
        layers: 1,
    };
    let keys = [0, 1].map(|half| tairix_mix::numbered(SEED ^ 1, (index * 2 + half) as u64));
    let [[a, b], [c, d]] = keys.map(key_words);
    commands.clear_image(chain, ClearValue::Uint([a, b, c, d]), &[cleared])?;
    commands.copy_image(
        chain,
        chain,
        &[copy((at(1, 0), [3, 2, 0]), (at(0, 1), [40, 50]), [20, 11])],
    )
}

/// Each of [`SHAPES`] made in `context`, filled with its texels, cleared and
/// copied in part on a queue of family `transfer`, and read back whole and in
/// part through host-visible memory of type `near`.
pub(super) fn copied(
    context: &Context,
    (near, transfer): (u32, u32),
) -> Result<Vec<Vec<u8>>, Error> {
    let mut images = Vec::new();
    images
        .try_reserve_exact(SHAPES.len())
        .map_err(|_| Error::OutOfMemory)?;
    let mut commands = context.command_buffer();
    let mut stagings = Vec::new();
    stagings
        .try_reserve_exact(SHAPES.len())
        .map_err(|_| Error::OutOfMemory)?;
    for (index, desc) in SHAPES.iter().enumerate() {
        let (memory, image) = placed(context, desc)?;
        let (regions, size) = whole(desc)?;
        let (staging_memory, staging) = buffer(context, (near, size), BufferUsage::TRANSFER_SRC)?;
        staging_memory.write(0, &texels(index, size)?)?;
        commands.copy_buffer_to_image(&staging, &image, &regions)?;
        stagings.push((staging_memory, staging));
        images.push((memory, image));
    }
    let image = |index: usize| {
        images
            .get(index)
            .map(|(_, image)| image)
            .ok_or(Error::Malformed)
    };
    for index in CHAINS {
        clear_and_copy_within(&mut commands, image(index)?, index)?;
    }
    let crossings: [(usize, usize, ImageCopy); 5] = [
        (
            CHAIN,
            TALL,
            copy((at(0, 0), [5, 7, 0]), (at(0, 0), [9, 100]), [30, 20]),
        ),
        (
            TALL,
            PADDED,
            copy((at(0, 0), [3, 200, 0]), (at(0, 0), [17, 210]), [40, 50]),
        ),
        (
            COLUMN,
            CHAIN,
            copy((at(0, 0), [0, 10, 0]), (at(1, 1), [28, 5]), [3, 20]),
        ),
        (
            VOLUME,
            CHAIN,
            copy((at(0, 0), [0, 0, 2]), (at(2, 1), [3, 4]), [9, 10]),
        ),
        (
            ROW,
            CHAIN,
            copy((at(0, 0), [10, 0, 0]), (at(0, 0), [6, 60]), [50, 3]),
        ),
    ];
    for (from, to, region) in crossings {
        commands.copy_image(image(from)?, image(to)?, &[region])?;
    }
    let line = image(LINE)?;
    commands.copy_image(
        line,
        line,
        &[copy((at(0, 0), [10, 0, 0]), (at(1, 1), [5, 0]), [40, 1])],
    )?;
    let padded_second = ImageRange {
        aspects: Aspects::COLOR,
        base_level: 1,
        levels: 1,
        base_layer: 0,
        layers: 1,
    };
    commands.clear_image(
        image(PADDED)?,
        ClearValue::Uint([0x00c0_ffee; 4]),
        &[padded_second],
    )?;
    submit(context, transfer, &commands)?;
    drop(stagings);
    let mut read = Vec::new();
    read.try_reserve_exact(SHAPES.len())
        .map_err(|_| Error::OutOfMemory)?;
    for (index, (desc, (_, image))) in SHAPES.iter().zip(&images).enumerate() {
        let (regions, size) = read_out(index, desc)?;
        let parts = [(image, &regions[..], size)];
        read.push(read_back(context, (near, transfer), &parts)?);
    }
    Ok(read)
}

#[cfg(test)]
#[path = "shapes_tests.rs"]
mod tests;
