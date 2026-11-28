//! The checks a submission makes of the commands that move texels: copies
//! between buffers and images and between images, and clears.
//!
//! A copy that writes a texel twice, or reads what it writes, is refused, as a
//! buffer copy is: what lands would depend on the order the regions run in.
//! Where two objects share a memory, one that overlaps the other in it is
//! taken to touch all of it, so no alias is ever both read and written.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;

use crate::backend::Backend;
use crate::command::{buffer, Op};
use crate::format::Aspects;
use crate::image::ImageUsage;
use crate::image::{BufferImageCopy, ClearValue, Extent3d, ImageCopy, ImageRange, Origin3d};
use crate::info::{BufferUsage, QueueFamily};
use crate::memory::overlaps;
use crate::model::{BufferKey, BufferState, ContextState, ImageKey};
use crate::resource::ImageState;
use crate::{Error, MAX_COPY_REGIONS};

/// Which way a copy between a buffer and an image moves texels.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Direction {
    /// From the buffer into the image.
    ToImage,
    /// From the image into the buffer.
    ToBuffer,
}

/// The image `key` names, made for `usage`.
pub(crate) fn image<B: Backend>(
    context: &ContextState<B>,
    key: ImageKey,
    usage: ImageUsage,
) -> Result<&Arc<ImageState<B>>, Error> {
    let image = context.images.table.get(key).ok_or(Error::Stale)?;
    if image.desc.usage.contains(usage) {
        Ok(image)
    } else {
        Err(Error::Usage)
    }
}

/// Refuse an empty list or one past [`MAX_COPY_REGIONS`].
fn bounded<T>(regions: &[T]) -> Result<(), Error> {
    if regions.is_empty() {
        return Err(Error::Empty);
    }
    if regions.len() > MAX_COPY_REGIONS {
        return Err(Error::TooMany);
    }
    Ok(())
}

fn copied<T: Copy>(regions: &[T]) -> Result<Vec<T>, Error> {
    tairix_util::fallible::copied(regions).ok_or(Error::OutOfMemory)
}

/// The bytes of its memory an image's texels may lie in.
const fn bytes_of<B: Backend>(image: &ImageState<B>) -> Range<u64> {
    image.offset..image.offset.saturating_add(image.size)
}

/// Whether a buffer's range and an image share a byte of one memory.
fn aliases<B: Backend>(buffer: &BufferState<B>, image: &ImageState<B>) -> bool {
    Arc::ptr_eq(&buffer.memory, &image.memory)
        && overlaps(
            &(buffer.offset..buffer.offset.saturating_add(buffer.size)),
            &bytes_of(image),
        )
}

/// One region of an image a copy or a clear touches.
#[derive(Copy, Clone, Debug)]
struct Region {
    level: u32,
    layers: (u32, u32),
    origin: Origin3d,
    extent: Extent3d,
    aspect: Aspects,
}

/// An axis a region spans along.
#[derive(Copy, Clone, Debug)]
enum Axis {
    X,
    Y,
    Z,
    Layers,
}

impl Region {
    /// Where it starts along `axis`, and where it ends.
    fn span(&self, axis: Axis) -> (u64, u64) {
        let (start, len) = match axis {
            Axis::X => (self.origin.x, self.extent.width),
            Axis::Y => (self.origin.y, self.extent.height),
            Axis::Z => (self.origin.z, self.extent.depth),
            Axis::Layers => self.layers,
        };
        (u64::from(start), u64::from(start) + u64::from(len))
    }

    fn meets(&self, other: &Self) -> bool {
        let along = |a: u32, a_len: u32, b: u32, b_len: u32| {
            let span = |start: u32, len: u32| u64::from(start)..u64::from(start) + u64::from(len);
            overlaps(&span(a, a_len), &span(b, b_len))
        };
        self.level == other.level
            && self.aspect.intersects(other.aspect)
            && along(self.layers.0, self.layers.1, other.layers.0, other.layers.1)
            && along(
                self.origin.x,
                self.extent.width,
                other.origin.x,
                other.extent.width,
            )
            && along(
                self.origin.y,
                self.extent.height,
                other.origin.y,
                other.extent.height,
            )
            && along(
                self.origin.z,
                self.extent.depth,
                other.origin.z,
                other.extent.depth,
            )
    }
}

/// Whether two of `regions`, each marked whether it is written, share a
/// texel that one of them writes: swept along the axis the fewest such pairs
/// share, so a region is tested only against the written regions it meets
/// along that axis, and read regions never against each other.
fn overlap(regions: &mut [(Region, bool)]) -> bool {
    let axis = [Axis::X, Axis::Y, Axis::Z, Axis::Layers]
        .into_iter()
        .min_by_key(|&axis| sharing(regions, axis))
        .unwrap_or(Axis::X);
    sort_along(regions, axis);
    candidates(regions, axis).any(|(region, met)| met.iter().any(|(other, _)| region.meets(other)))
}

/// `regions` written first, each part in order of level and start along
/// `axis`.
fn sort_along(regions: &mut [(Region, bool)], axis: Axis) {
    regions
        .sort_unstable_by_key(|(region, written)| (!*written, region.level, region.span(axis).0));
}

/// How many pairs of `regions`, one of them written, meet along `axis` at
/// one level.
fn sharing(regions: &mut [(Region, bool)], axis: Axis) -> u64 {
    sort_along(regions, axis);
    candidates(regions, axis).fold(0, |pairs, (_, met)| {
        pairs.saturating_add(u64::try_from(met.len()).unwrap_or(u64::MAX))
    })
}

/// Each region of `regions`, sorted as [`sort_along`] leaves them, with those
/// it is tested against, one of each pair written: the regions at its level
/// starting within its span along `axis`, or for a read region the written
/// ones starting after its own start. Of two spans that overlap, one holds the
/// other's start, so every such pair is offered, and offered once.
fn candidates(
    regions: &[(Region, bool)],
    axis: Axis,
) -> impl Iterator<Item = (&Region, &[(Region, bool)])> {
    let (written, read) = regions.split_at(regions.partition_point(|(_, written)| *written));
    let among_written = written.iter().enumerate().map(move |(at, (region, _))| {
        let later = written.get(at + 1..).unwrap_or(&[]);
        (
            region,
            starting_in(later, region, axis, region.span(axis).0),
        )
    });
    let reads_of_written = written
        .iter()
        .map(move |(region, _)| (region, starting_in(read, region, axis, region.span(axis).0)));
    let written_of_reads = read.iter().map(move |(region, _)| {
        let after = region.span(axis).0.saturating_add(1);
        (region, starting_in(written, region, axis, after))
    });
    among_written
        .chain(reads_of_written)
        .chain(written_of_reads)
}

/// Those of `sorted`, in order of level and start along `axis`, at
/// `region`'s level that start from `from` and before `region` ends along it.
fn starting_in<'r>(
    sorted: &'r [(Region, bool)],
    region: &Region,
    axis: Axis,
    from: u64,
) -> &'r [(Region, bool)] {
    let before = |at: u64| {
        sorted.partition_point(|(other, _)| (other.level, other.span(axis).0) < (region.level, at))
    };
    let (_, end) = region.span(axis);
    sorted.get(before(from)..before(end)).unwrap_or(&[])
}

/// Whether two of the byte spans `(offset, length)` share a byte.
fn spans_overlap(spans: &mut [(u64, u64)]) -> bool {
    spans.sort_unstable();
    let mut end = 0;
    spans.iter().any(|&(offset, length)| {
        let met = offset < end;
        end = end.max(offset.saturating_add(length));
        met
    })
}

/// Whether a copy of `copies` into an image writes a texel twice: decided
/// once as it is recorded, as it depends on nothing else.
pub(crate) fn to_image_overlaps(copies: &[BufferImageCopy]) -> Result<bool, Error> {
    let mut regions = tairix_util::fallible::collected(
        copies.len(),
        copies.iter().map(|copy| (of_copy(copy), true)),
    )
    .ok_or(Error::OutOfMemory)?;
    Ok(overlap(&mut regions))
}

/// Whether a copy of `copies` out of an image of `desc` writes a byte of its
/// buffer twice; one whose regions `desc` refuses is refused for that when
/// submitted, so it is not.
pub(crate) fn to_buffer_overlaps(
    copies: &[BufferImageCopy],
    desc: &crate::image::ImageDesc,
) -> Result<bool, Error> {
    let mut spans = Vec::new();
    spans
        .try_reserve_exact(copies.len())
        .map_err(|_| Error::OutOfMemory)?;
    for copy in copies {
        let Ok(span) = copy.check(desc) else {
            return Ok(false);
        };
        spans.push((copy.buffer_offset, span));
    }
    Ok(spans_overlap(&mut spans))
}

/// Whether a copy of `copies` between images writes a texel twice or, where
/// they are the `same` image, reads one it writes.
pub(crate) fn image_copy_overlaps(copies: &[ImageCopy], same: bool) -> Result<bool, Error> {
    let written = copies.iter().map(|c| {
        let region = Region {
            level: c.dst.level,
            layers: (c.dst.base_layer, c.dst.layers),
            origin: c.dst_origin,
            extent: c.extent,
            aspect: c.dst.aspect,
        };
        (region, true)
    });
    let read = copies.iter().filter(|_| same).map(|c| {
        let region = Region {
            level: c.src.level,
            layers: (c.src.base_layer, c.src.layers),
            origin: c.src_origin,
            extent: c.extent,
            aspect: c.src.aspect,
        };
        (region, false)
    });
    let count = copies.len().saturating_mul(1 + usize::from(same));
    let mut regions =
        tairix_util::fallible::collected(count, written.chain(read)).ok_or(Error::OutOfMemory)?;
    Ok(overlap(&mut regions))
}

const fn of_copy(copy: &BufferImageCopy) -> Region {
    Region {
        level: copy.image.level,
        layers: (copy.image.base_layer, copy.image.layers),
        origin: copy.origin,
        extent: copy.extent,
        aspect: copy.image.aspect,
    }
}

/// A copy between `buffer` and `image` checked whole: every region within
/// both, none overlapping another where it writes, which was decided as it
/// was recorded, and the two not sharing memory.
pub(crate) fn buffer_image<B: Backend>(
    context: &ContextState<B>,
    (buffer_key, image_key): (BufferKey, ImageKey),
    (copies, overlapping): (&[BufferImageCopy], bool),
    direction: Direction,
) -> Result<Op<B>, Error> {
    let (buffer_use, image_use) = match direction {
        Direction::ToImage => (BufferUsage::TRANSFER_SRC, ImageUsage::TRANSFER_DST),
        Direction::ToBuffer => (BufferUsage::TRANSFER_DST, ImageUsage::TRANSFER_SRC),
    };
    let held = buffer(context, buffer_key, buffer_use)?;
    let image = image(context, image_key, image_use)?;
    bounded(copies)?;
    for copy in copies {
        let span = copy.check(&image.desc)?;
        if copy
            .buffer_offset
            .checked_add(span)
            .is_none_or(|end| end > held.size)
        {
            return Err(Error::OutOfRange);
        }
    }
    if aliases(held, image) || overlapping {
        return Err(Error::Overlap);
    }
    Ok(Op::BufferImage {
        buffer: Arc::clone(held),
        image: Arc::clone(image),
        regions: copied(copies)?,
        direction,
    })
}

/// A copy between two images checked whole: every region within both, of a
/// plane each holds and texels of one size, of one sample count, and none
/// written twice or read where written, which was decided as it was
/// recorded.
pub(crate) fn image_image<B: Backend>(
    context: &ContextState<B>,
    (src_key, dst_key): (ImageKey, ImageKey),
    (copies, overlapping): (&[ImageCopy], bool),
) -> Result<Op<B>, Error> {
    let src = image(context, src_key, ImageUsage::TRANSFER_SRC)?;
    let dst = image(context, dst_key, ImageUsage::TRANSFER_DST)?;
    bounded(copies)?;
    if src.desc.samples != dst.desc.samples {
        return Err(Error::Samples);
    }
    for copy in copies {
        copy.check(&src.desc, &dst.desc)?;
        let aspect = copy.src.aspect;
        let sized = src.desc.format.copy_bytes(aspect) == dst.desc.format.copy_bytes(aspect);
        let colour = aspect == Aspects::COLOR;
        if !sized || (!colour && src.desc.format != dst.desc.format) {
            return Err(Error::Shape);
        }
    }
    let shared = !Arc::ptr_eq(src, dst)
        && Arc::ptr_eq(&src.memory, &dst.memory)
        && overlaps(&bytes_of(src), &bytes_of(dst));
    if overlapping || shared {
        return Err(Error::Overlap);
    }
    Ok(Op::CopyImage {
        src: Arc::clone(src),
        dst: Arc::clone(dst),
        regions: copied(copies)?,
    })
}

/// Refuse a transfer a queue of `family` does not run (Vulkan's rules for its
/// queue families): a colour clear where it neither computes nor draws; a
/// depth or stencil plane cleared, copied to or from a buffer, or copied
/// between multisampled images where it does not draw; and an image's side of
/// a copy off its granularity, or, on a copy engine, a buffer's side off a
/// whole word.
pub(crate) fn runs_on<B: Backend>(family: &QueueFamily, op: &Op<B>) -> Result<(), Error> {
    // A family whose engine draws runs every transfer, a texel at a time.
    if family.transfers_depth_stencil() {
        return Ok(());
    }
    let refuse = |refused: bool, error: Error| if refused { Err(error) } else { Ok(()) };
    let on_grid = |image: &ImageState<B>, level: u32, (origin, extent): (Origin3d, Extent3d)| {
        family
            .granularity
            .admits(origin, extent, image.desc.level_extent(level))
    };
    match op {
        Op::ClearImage { image, .. } => refuse(
            image.desc.format.aspects() != Aspects::COLOR || family.copies_alone(),
            Error::Unsupported,
        ),
        Op::BufferImage { image, regions, .. } => regions.iter().try_for_each(|region| {
            refuse(region.image.aspect != Aspects::COLOR, Error::Unsupported)?;
            let worded = !family.copies_alone() || region.buffer_offset.is_multiple_of(4);
            let placed = on_grid(image, region.image.level, (region.origin, region.extent));
            refuse(!(worded && placed), Error::Misaligned)
        }),
        Op::CopyImage { src, dst, regions } => {
            let multisampled = src.desc.samples > 1;
            regions.iter().try_for_each(|region| {
                refuse(
                    region.src.aspect != Aspects::COLOR && multisampled,
                    Error::Unsupported,
                )?;
                let placed = on_grid(src, region.src.level, (region.src_origin, region.extent))
                    && on_grid(dst, region.dst.level, (region.dst_origin, region.extent));
                refuse(!placed, Error::Misaligned)
            })
        }
        _ => Ok(()),
    }
}

/// A clear checked whole: a value of the kind the format holds, every range
/// within the image.
pub(crate) fn clear<B: Backend>(
    context: &ContextState<B>,
    image_key: ImageKey,
    value: ClearValue,
    ranges: &[ImageRange],
) -> Result<Op<B>, Error> {
    let image = image(context, image_key, ImageUsage::TRANSFER_DST)?;
    bounded(ranges)?;
    value.check(image.desc.format)?;
    for range in ranges {
        range.check(&image.desc)?;
    }
    Ok(Op::ClearImage {
        image: Arc::clone(image),
        value,
        ranges: copied(ranges)?,
    })
}

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "family_tests.rs"]
mod family_tests;
