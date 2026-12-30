//! A picture moved whole by the tile buffer (`plans/GPU.md` GP9.15, GP9.16): a frame
//! of no draws, each of its tiles loaded from an image as it is tiled or from a
//! buffer's rows, or cleared, and stored to the other or to another image. It moves
//! what tiles hold whole: texels of the sizes the tile buffer keeps bit for bit, of a
//! part no tile of which reaches past it. The texel moves do every other (`texels`).

use tairix_gpu::{
    level_extent, Aspects, BufferImageCopy, ClearValue, Direction, ImageCopy, ImageDimension,
    ImageRange, JobCommand, Loss, Origin3d, Rect,
};

use crate::backend::V3d;
use crate::cl::{
    Address, Bpp, Clamp, Decimate, ImageFormat, InternalType, MemoryFormat, TargetFormat,
    TileBuffer, TileContents, Transfer, MAX_PITCH,
};
use crate::frame::Tiling;
use crate::image::V3dImage;
use crate::kept::Needs;
use crate::layout::TexelBytes;
use crate::lists::{Clear, FrameLists};
use crate::pass::{fault, write_undrawn, DrawBytes, Room, Written};
use crate::platform::{Carve, Platform};
use crate::texels;
use crate::texture::texel_bytes;

/// The frame moving one layer of a picture.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Picture {
    tiling: Tiling,
    /// The pixels it moves.
    area: Rect,
    /// How a tile holds a texel.
    target: TargetFormat,
    from: From,
    store: Transfer,
}

/// What each tile holds before it is stored.
#[derive(Copy, Clone, Debug, PartialEq)]
enum From {
    /// What it loads.
    Loaded(Transfer),
    /// What it is cleared to.
    Cleared(Clear),
}

/// What a command moves a layer at a time: a copy's region, or a level of a clear's
/// range.
#[derive(Copy, Clone)]
enum Unit<'a> {
    /// A region between an image and the buffer whose first byte is at this address.
    Rows(&'a V3dImage, &'a BufferImageCopy, Address, Direction),
    /// A region of an image copied to another.
    Across([&'a V3dImage; 2], &'a ImageCopy),
    /// This level of a range of an image, and what its texels become.
    Cleared(&'a V3dImage, &'a ImageRange, u32, ClearValue),
}

/// How the tile buffer moves a texel of `bytes` as it is, whatever it holds.
const fn held(bytes: TexelBytes) -> (ImageFormat, TargetFormat) {
    let (format, bpp, kind) = match bytes {
        TexelBytes::One => (ImageFormat::R8Ui, Bpp::Bits32, InternalType::U8),
        TexelBytes::Two => (ImageFormat::Rg8Ui, Bpp::Bits32, InternalType::U8),
        TexelBytes::Four => (ImageFormat::Rgba8Ui, Bpp::Bits32, InternalType::U8),
        TexelBytes::Eight => (ImageFormat::Rgba16Ui, Bpp::Bits64, InternalType::U16),
        TexelBytes::Sixteen => (ImageFormat::Rgba32Ui, Bpp::Bits128, InternalType::U32),
    };
    let target = TargetFormat {
        bpp,
        kind,
        clamp: Clamp::None,
    };
    (format, target)
}

/// What a tile holds: one target, held as `target`.
const fn contents(target: TargetFormat) -> TileContents {
    TileContents {
        targets: 1,
        bpp: target.bpp,
        multisample: false,
    }
}

/// The bytes of `image`'s texels, where it has two dimensions and `aspects` are all
/// they hold.
fn whole_texels(image: &V3dImage, aspects: Aspects) -> Option<TexelBytes> {
    let desc = image.desc();
    let whole = desc.dimension == ImageDimension::D2 && desc.format.aspects() == aspects;
    texel_bytes(desc.format).filter(|_| whole)
}

/// The texels across and down level `level` of `image` as it is laid out.
fn extent(image: &V3dImage, level: u32) -> (u32, u32) {
    let laid = texels::laid(image.desc());
    let size = level_extent(laid.extent, laid.dimension, level);
    (size.width, size.height)
}

/// The tiling of a frame that ends where `area` does, tiles holding `target`, where
/// every tile of it meeting `area` is `area`'s whole but past the edge of `within`,
/// the extent of what they are stored to.
fn tiled(area: Rect, within: (u32, u32), target: TargetFormat) -> Option<Tiling> {
    let right = area.x.checked_add(area.width)?;
    let bottom = area.y.checked_add(area.height)?;
    let tiling = Tiling::new(right, bottom, contents(target))?;
    tiling.holds_whole(area, within).then_some(tiling)
}

impl<'a> Unit<'a> {
    /// The unit of `command` at `at`: [`None`] past its last, or for a command that is
    /// neither a copy of an image nor its clear.
    ///
    /// # Errors
    ///
    /// [`Loss::Fault`] for a buffer past the GPU's addresses.
    fn of<P: Platform>(command: &JobCommand<'a, V3d<P>>, at: usize) -> Result<Option<Self>, Loss> {
        Ok(match *command {
            JobCommand::BufferImage {
                memory,
                offset,
                image,
                regions,
                direction,
            } => match regions.get(at) {
                Some(region) => {
                    let buffer = memory.address(offset)?;
                    Some(Self::Rows(image, region, buffer, direction))
                }
                None => None,
            },
            JobCommand::CopyImage { src, dst, regions } => regions
                .get(at)
                .map(|region| Self::Across([src, dst], region)),
            JobCommand::ClearImage {
                image,
                value,
                ranges,
            } => texels::level_of(ranges, at)
                .map(|(range, level)| Self::Cleared(image, range, level, value)),
            _ => None,
        })
    }

    const fn layers(&self) -> u32 {
        match self {
            Self::Rows(_, region, ..) => region.image.layers,
            Self::Across(_, region) => region.src.layers,
            Self::Cleared(_, range, ..) => range.layers,
        }
    }

    /// The frame moving layer `layer`, or [`None`] for one no whole tiles hold.
    fn layer(&self, layer: u32) -> Option<Picture> {
        match *self {
            Self::Rows(image, region, buffer, direction) => {
                Picture::rows(image, region, (buffer, layer), direction)
            }
            Self::Across(images, region) => Picture::across(images, region, layer),
            Self::Cleared(image, range, level, value) => {
                let place = (level, range.base_layer.checked_add(layer)?);
                Picture::cleared(image, place, (value, range.aspects))
            }
        }
    }

    /// The frame moving layer `layer`, and whether it is the last, where frames move
    /// every layer.
    fn framed(&self, layer: u32) -> Option<(Picture, bool)> {
        let last = self.layers().checked_sub(1)?;
        // A later layer may lie past the addresses its first does not.
        let whole = layer >= last || self.layer(last).is_some();
        self.layer(layer)
            .filter(|_| whole)
            .map(|picture| (picture, layer >= last))
    }
}

impl Picture {
    /// The frame moving layer `layer` of unit `at` of `command`, and whether it is the
    /// unit's last, where that is a copy or a clear of an image and the tile buffer
    /// moves every layer of the unit.
    ///
    /// # Errors
    ///
    /// [`Loss::Fault`] for a buffer past the GPU's addresses.
    pub(crate) fn of<P: Platform>(
        command: &JobCommand<'_, V3d<P>>,
        at: usize,
        layer: u32,
    ) -> Result<Option<(Self, bool)>, Loss> {
        Ok(Unit::of(command, at)?.and_then(|unit| unit.framed(layer)))
    }

    /// Between `region` of `image` and the buffer whose first byte is at `buffer`.
    fn rows(
        image: &V3dImage,
        region: &BufferImageCopy,
        (buffer, layer): (Address, u32),
        direction: Direction,
    ) -> Option<Self> {
        let bytes = whole_texels(image, region.image.aspect)?;
        if region.bytes_per_row > MAX_PITCH {
            return None;
        }
        let (moved, target) = held(bytes);
        let Origin3d { x, y, .. } = region.origin;
        let area = Rect {
            x,
            y,
            width: region.extent.width,
            height: region.extent.height,
        };
        let level = region.image.level;
        // Rows end where a region does.
        let within = match direction {
            Direction::ToBuffer => (0, 0),
            Direction::ToImage => extent(image, level),
        };
        let tiling = tiled(area, within, target)?;
        // The frame starts at the level's first texel, the region where it does.
        let pitch = u64::from(region.bytes_per_row);
        let layers = u64::from(layer) * u64::from(region.rows_per_image) * pitch;
        let first = u64::from(buffer)
            .checked_add(region.buffer_offset)?
            .checked_add(layers)?;
        let before = u64::from(y) * pitch + u64::from(x) * u64::from(bytes.get());
        let place = (level, region.image.base_layer.checked_add(layer)?);
        let tiles = Self::tiles(image, place, moved)?;
        let rows = Transfer {
            memory: MemoryFormat::Raster,
            pitch: region.bytes_per_row,
            address: u32::try_from(first.checked_sub(before)?).ok()?,
            ..tiles
        };
        let (load, store) = match direction {
            Direction::ToBuffer => (tiles, rows),
            Direction::ToImage => (rows, tiles),
        };
        Some(Self {
            tiling,
            area,
            target,
            from: From::Loaded(load),
            store,
        })
    }

    /// Of `region` of the first of `images` to the second.
    fn across([src, dst]: [&V3dImage; 2], region: &ImageCopy, layer: u32) -> Option<Self> {
        let bytes = whole_texels(src, region.src.aspect)?;
        let alike = whole_texels(dst, region.dst.aspect)? == bytes
            && region.src_origin == region.dst_origin;
        if !alike {
            return None;
        }
        let (moved, target) = held(bytes);
        let sides = texels::sides(dst.desc());
        let area = Rect {
            x: region.dst_origin.x.checked_mul(sides)?,
            y: region.dst_origin.y.checked_mul(sides)?,
            width: region.extent.width.checked_mul(sides)?,
            height: region.extent.height.checked_mul(sides)?,
        };
        let tiles = |image, of: &tairix_gpu::ImageSubresource| {
            Self::tiles(image, (of.level, of.base_layer.checked_add(layer)?), moved)
        };
        Some(Self {
            tiling: tiled(area, extent(dst, region.dst.level), target)?,
            area,
            target,
            from: From::Loaded(tiles(src, &region.src)?),
            store: tiles(dst, &region.dst)?,
        })
    }

    /// Of `aspects` of the level and layer `place` of `image`, cleared to `value`.
    fn cleared(
        image: &V3dImage,
        place: (u32, u32),
        (value, aspects): (ClearValue, Aspects),
    ) -> Option<Self> {
        let (moved, target) = held(whole_texels(image, aspects)?);
        let (words, _) = texels::cleared(image.desc().format, aspects, value)?;
        let within = extent(image, place.0);
        let area = Rect {
            x: 0,
            y: 0,
            width: within.0,
            height: within.1,
        };
        let tiling = tiled(area, within, target)?;
        let bits = words.iter().rev();
        let clear = Clear {
            pixel: bits.fold(0, |pixel, &word| pixel << u32::BITS | u128::from(word)),
            padded_blocks: image.stated_padding(place.0, tiling.height),
        };
        Some(Self {
            tiling,
            area,
            target,
            from: From::Cleared(clear),
            store: Self::tiles(image, place, moved)?,
        })
    }

    /// The tiles of the level and layer `place` of `image` moved as they are, their
    /// texels held as `moved`.
    fn tiles(image: &V3dImage, place: (u32, u32), moved: ImageFormat) -> Option<Transfer> {
        let colour = TileBuffer::Colour(0);
        image.moved(place, colour, (moved, false), Decimate::SampleZero)
    }

    /// How it falls in tiles.
    pub(crate) const fn tiling(&self) -> &Tiling {
        &self.tiling
    }

    /// What it needs of the memory its context keeps.
    pub(crate) fn needs(&self) -> Needs {
        DrawBytes::default().needs(self.tiling())
    }

    /// Write it into `room`.
    pub(crate) fn write<C: Carve>(self, room: Room<'_, C>) -> Result<Written, Loss> {
        let mut lists = FrameLists::new(self.tiling, contents(self.target), self.area);
        lists.targets[0] = self.target;
        match self.from {
            From::Loaded(load) => lists.loads.try_push(load).map_err(fault)?,
            From::Cleared(clear) => {
                lists.cleared = true;
                lists.clears[0] = Some(clear);
            }
        }
        lists.stores.try_push(self.store).map_err(fault)?;
        write_undrawn(lists, room)
    }
}

/// The most the frames of `command` need, where the tile buffer moves any of it.
pub(crate) fn needs<P: Platform>(command: &JobCommand<'_, V3d<P>>) -> Needs {
    let regions = match *command {
        JobCommand::BufferImage { regions, .. } => regions.len(),
        JobCommand::CopyImage { regions, .. } => regions.len(),
        _ => 0,
    };
    let copied = (0..regions).filter_map(|at| Unit::of(command, at).ok().flatten());
    let ranges = match *command {
        JobCommand::ClearImage {
            image,
            value,
            ranges,
        } => Some((image, value, ranges)),
        _ => None,
    };
    let cleared = ranges.into_iter().flat_map(|(image, value, ranges)| {
        ranges.iter().flat_map(move |range| {
            let levels = range.base_level..range.base_level.saturating_add(range.levels);
            levels.map(move |level| Unit::Cleared(image, range, level, value))
        })
    });
    copied
        .chain(cleared)
        .filter_map(|unit| unit.framed(0))
        .fold(Needs::default(), |most, (picture, _)| {
            most.most(picture.needs())
        })
}

/// Whether `command` copies or clears an image and has no unit `at`.
pub(crate) fn ended<P: Platform>(command: &JobCommand<'_, V3d<P>>, at: usize) -> bool {
    let moves = matches!(
        command,
        JobCommand::BufferImage { .. }
            | JobCommand::CopyImage { .. }
            | JobCommand::ClearImage { .. }
    );
    moves && matches!(Unit::of(command, at), Ok(None))
}

#[cfg(test)]
#[path = "pictures_tests.rs"]
mod tests;
