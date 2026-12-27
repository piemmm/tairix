//! A picture copied out by the tile buffer (`plans/GPU.md` GP9.15): a frame of no
//! draws, each of its tiles loaded from an image as it is tiled and stored to a
//! buffer in rows. It copies what tiles hold whole: texels of the sizes the tile
//! buffer keeps bit for bit, of a region no tile of which reaches past it. The
//! texel moves copy every other (`texels`).

use tairix_gpu::{BufferImageCopy, Direction, ImageDimension, JobCommand, Loss, Rect};

use crate::backend::V3d;
use crate::cl::{
    Address, Bpp, Clamp, Decimate, ImageFormat, InternalType, MemoryFormat, TargetFormat,
    TileBuffer, TileContents, Transfer, MAX_PITCH,
};
use crate::frame::Tiling;
use crate::image::V3dImage;
use crate::kept::Needs;
use crate::layout::TexelBytes;
use crate::lists::FrameLists;
use crate::pass::{fault, write_undrawn, DrawBytes, Room, Written};
use crate::platform::{Carve, Platform};
use crate::texture::texel_bytes;

/// The frame copying one layer of a region out of an image.
#[derive(Copy, Clone, Debug)]
pub(crate) struct CopyOut {
    tiling: Tiling,
    /// The pixels it copies.
    area: Rect,
    /// How a tile holds a texel.
    target: TargetFormat,
    load: Transfer,
    store: Transfer,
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

impl CopyOut {
    /// The frame copying layer `layer` of region `at` of `command`, and whether
    /// it is the region's last, where that is a copy out of an image and the tile
    /// buffer moves every layer of the region.
    ///
    /// # Errors
    ///
    /// [`Loss::Fault`] for a buffer past the GPU's addresses.
    pub(crate) fn of<P: Platform>(
        command: &JobCommand<'_, V3d<P>>,
        at: usize,
        layer: u32,
    ) -> Result<Option<(Self, bool)>, Loss> {
        let JobCommand::BufferImage {
            memory,
            offset,
            image,
            regions,
            direction: Direction::ToBuffer,
        } = *command
        else {
            return Ok(None);
        };
        let Some(region) = regions.get(at) else {
            return Ok(None);
        };
        let buffer = memory.address(offset)?;
        Ok(Self::of_region(image, region, (buffer, layer)))
    }

    /// The frame copying layer `layer` of `region` of `image` into the buffer
    /// whose first byte is at `buffer`, and whether it is the last, where frames
    /// copy every layer of it.
    fn of_region(
        image: &V3dImage,
        region: &BufferImageCopy,
        (buffer, layer): (Address, u32),
    ) -> Option<(Self, bool)> {
        let last = region.image.layers.checked_sub(1)?;
        let frame = |layer| Self::layer(image, region, (buffer, layer));
        // A later layer may lie past the addresses its first does not.
        let whole = layer >= last || frame(last).is_some();
        frame(layer)
            .filter(|_| whole)
            .map(|copy| (copy, layer >= last))
    }

    /// The frame copying layer `layer` of `region` of `image` into the buffer
    /// whose first byte is at `buffer`, or [`None`] for one no whole tiles hold.
    fn layer(
        image: &V3dImage,
        region: &BufferImageCopy,
        (buffer, layer): (Address, u32),
    ) -> Option<Self> {
        let format = image.desc().format;
        let aspect = region.image.aspect;
        let bytes = texel_bytes(format)?;
        let texel = bytes.get();
        let whole = format.aspects() == aspect && format.copy_bytes(aspect) == Some(texel);
        if image.desc().dimension != ImageDimension::D2 || !whole {
            return None;
        }
        let (moved, target) = held(bytes);
        let (x, y) = (region.origin.x, region.origin.y);
        let area = Rect {
            x,
            y,
            width: region.extent.width,
            height: region.extent.height,
        };
        let right = x.checked_add(area.width)?;
        let tiling = Tiling::new(right, y.checked_add(area.height)?, contents(target))?;
        if !tiling.holds_whole(area) || region.bytes_per_row > MAX_PITCH {
            return None;
        }
        // The frame starts at the level's first texel, the region where it does.
        let pitch = u64::from(region.bytes_per_row);
        let layers = u64::from(layer) * u64::from(region.rows_per_image) * pitch;
        let first = u64::from(buffer)
            .checked_add(region.buffer_offset)?
            .checked_add(layers)?;
        let before = u64::from(y) * pitch + u64::from(x) * u64::from(texel);
        let place = (
            region.image.level,
            region.image.base_layer.checked_add(layer)?,
        );
        let colour = TileBuffer::Colour(0);
        let load = image.moved(place, colour, (moved, false), Decimate::SampleZero)?;
        let store = Transfer {
            memory: MemoryFormat::Raster,
            pitch: region.bytes_per_row,
            address: u32::try_from(first.checked_sub(before)?).ok()?,
            ..load
        };
        Some(Self {
            tiling,
            area,
            target,
            load,
            store,
        })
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
        lists.loads.try_push(self.load).map_err(fault)?;
        lists.stores.try_push(self.store).map_err(fault)?;
        write_undrawn(lists, room)
    }
}

/// The most the frames of `command` need, where it is a copy out of an image.
pub(crate) fn needs<P: Platform>(command: &JobCommand<'_, V3d<P>>) -> Needs {
    let JobCommand::BufferImage { regions, .. } = command else {
        return Needs::default();
    };
    (0..regions.len())
        .filter_map(|at| CopyOut::of(command, at, 0).ok().flatten())
        .fold(Needs::default(), |most, (copy, _)| most.most(copy.needs()))
}

/// Whether `command` copies between an image and a buffer and has no region
/// `at`.
pub(crate) fn ended<P: Platform>(command: &JobCommand<'_, V3d<P>>, at: usize) -> bool {
    matches!(command, JobCommand::BufferImage { regions, .. } if at >= regions.len())
}

#[cfg(test)]
#[path = "copies_tests.rs"]
mod tests;
