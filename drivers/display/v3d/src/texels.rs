//! A copy or clear of an image as the texel moves run it (`plans/GPU.md`
//! GP9.7 decision 2): each region of a copy, each level of a clear's range,
//! and what a pass clears of a target its area holds no whole tiles of, one
//! move — a few, where a row of texels spans more than a texel buffer's state
//! holds — each side seen through a state of the unsigned integer format of
//! its texels' size, so a move carries their bits whatever format they hold.
//! A 1D image's level is a row, as a texel buffer is. A stencil beside a depth
//! is read with it, written into a buffer as the byte its format holds, and
//! written into an image as its whole texel with the depth's bits kept. A
//! four-sample image is moved as the one of twice its sides it is laid out as,
//! each pixel's samples a square of two texels.

use tairix_gpu::{
    level_extent, Aspects, BufferImageCopy, ClearValue, Direction, Format, ImageCopy, ImageDesc,
    ImageDimension, ImageRange, ImageViewDesc, Loss, Rect, ViewDimension,
};
use tairix_shaders::texels::{Move, Push, Side, Texel, SOURCE, TARGET};

use crate::image::{V3dImage, ViewWords};
use crate::layout::TexelBytes;
use crate::pipeline::Descriptors;
use crate::program::RecordKind;
use crate::texture::{
    depth24, texel_bytes, StateWords, TextureState, BASE_ALIGNMENT, DEPTH24_SHIFT, MAX_ROW_TEXELS,
};

/// The bits of a [`Format::Depth24PlusStencil8`] texel its stencil takes.
const STENCIL_BITS: u32 = (1 << DEPTH24_SHIFT) - 1;

/// The bits of each target texel a move writing `aspect` of `format` keeps:
/// the other plane's, of a depth-stencil texel of the V3D's own.
fn kept(format: Format, aspect: Aspects) -> u32 {
    match (format, aspect) {
        (Format::Depth24PlusStencil8, Aspects::DEPTH) => STENCIL_BITS,
        (Format::Depth24PlusStencil8, Aspects::STENCIL) => !STENCIL_BITS,
        _ => 0,
    }
}

/// A copy or clear of a job's, as its moves are planned.
#[derive(Copy, Clone)]
pub(crate) enum Transfer<'a> {
    /// Texels between `image` and a buffer whose first byte is at device
    /// address `buffer`.
    BufferImage {
        buffer: u32,
        image: &'a V3dImage,
        regions: &'a [BufferImageCopy],
        direction: Direction,
    },
    /// Texels between two images.
    Images {
        src: &'a V3dImage,
        dst: &'a V3dImage,
        regions: &'a [ImageCopy],
    },
    /// Every texel of `ranges` of `image` set to `value`, read from the one
    /// texel staged at device address `staged`.
    Clear {
        image: &'a V3dImage,
        value: ClearValue,
        ranges: &'a [ImageRange],
        staged: u32,
    },
    /// Every texel of `area` of `aspects` of one level and layer of `image`,
    /// `at`, set as [`Self::Clear`] sets them.
    ClearArea {
        image: &'a V3dImage,
        value: ClearValue,
        aspects: Aspects,
        at: (u32, u32),
        area: Rect,
        staged: u32,
    },
}

/// One dispatch of a move: the move, what its source and target see, its
/// push constants and workgroups, and the texel a clear's source holds,
/// staged before it runs.
pub(crate) struct Planned {
    pub(crate) moves: Move,
    seen: [Seen; 2],
    pub(crate) push: Push,
    pub(crate) counts: [u32; 3],
    pub(crate) staged: Option<[u32; 4]>,
}

/// What a move's binding sees: the state its texel accesses read, and its
/// view's words.
#[derive(Copy, Clone, Debug)]
struct Seen {
    state: StateWords,
    words: ViewWords,
}

impl Planned {
    fn seen(&self, binding: u32, element: u32) -> Option<&Seen> {
        match (binding, element) {
            (SOURCE, 0) => Some(&self.seen[0]),
            (TARGET, 0) => Some(&self.seen[1]),
            _ => None,
        }
    }
}

impl Descriptors for Planned {
    fn memory(&self, binding: u32, element: u32) -> Option<(u32, u32)> {
        let words = self.seen(binding, element)?.words;
        Some((words.address, words.range))
    }

    fn view(&self, binding: u32, element: u32) -> Option<ViewWords> {
        Some(self.seen(binding, element)?.words)
    }

    fn state(&self, kind: RecordKind, binding: u32, element: u32) -> Option<StateWords> {
        let seen = self.seen(binding, element)?;
        matches!(kind, RecordKind::Sampled | RecordKind::Texels).then_some(seen.state)
    }

    fn unnormalized(&self, _: u32, _: u32) -> Option<bool> {
        None
    }
}

/// Where one side of a region's texels lie.
#[derive(Copy, Clone)]
enum Place<'a> {
    /// A row from the region's first texel at device address `address`,
    /// `texel` bytes each read as `read` holds them: texel `(x, y, z)` lies
    /// `x·step + y·row + z·image` texels on, `pitches` holding those three.
    Row {
        address: u64,
        texel: u32,
        pitches: [u64; 3],
        read: (Format, Aspects),
    },
    /// `view` of `image`, an image of `of`, from texel `origin` of its first
    /// level and layer.
    Image {
        image: &'a V3dImage,
        of: ImageDesc,
        view: ImageViewDesc,
        origin: [u32; 3],
    },
}

/// A unit of a transfer — a copy's region, or a level of a clear's range —
/// before it is cut into pieces.
struct Region<'a> {
    from: Place<'a>,
    to: Place<'a>,
    extent: [u32; 3],
    texel: Texel,
    keep: u32,
    staged: Option<[u32; 4]>,
}

/// The unsigned integer format a texel moves as.
const fn moved(texel: Texel) -> Format {
    match texel {
        Texel::R8 => Format::R8Uint,
        Texel::R16 => Format::R16Uint,
        Texel::R32 => Format::R32Uint,
        Texel::Rg32 => Format::Rg32Uint,
        Texel::Rgba32 => Format::Rgba32Uint,
    }
}

/// The texel of `bytes` bytes.
fn of_bytes(bytes: u32) -> Result<Texel, Loss> {
    Texel::of_bytes(bytes).ok_or(Loss::Fault)
}

/// The bytes `image`'s texels take.
fn image_texel(image: &V3dImage) -> Result<u32, Loss> {
    texel_bytes(image.desc().format)
        .map(TexelBytes::get)
        .ok_or(Loss::Fault)
}

impl Transfer<'_> {
    /// Piece `piece` of unit `unit`: `Ok(None)` past the unit's last piece,
    /// and [`Loss::Fault`] past its last unit or for a unit no move runs.
    pub(crate) fn plan(&self, unit: usize, piece: u32) -> Result<Option<Planned>, Loss> {
        self.region(unit)?.ok_or(Loss::Fault)?.piece(piece)
    }

    /// Whether it has a unit `unit`.
    pub(crate) fn has(&self, unit: usize) -> bool {
        match *self {
            Self::BufferImage { regions, .. } => unit < regions.len(),
            Self::Images { regions, .. } => unit < regions.len(),
            Self::Clear { ranges, .. } => level_of(ranges, unit).is_some(),
            Self::ClearArea { .. } => unit == 0,
        }
    }

    fn region(&self, unit: usize) -> Result<Option<Region<'_>>, Loss> {
        match *self {
            Self::BufferImage {
                buffer,
                image,
                regions,
                direction,
            } => regions
                .get(unit)
                .map(|region| buffer_image(buffer, image, region, direction))
                .transpose(),
            Self::Images { src, dst, regions } => regions
                .get(unit)
                .map(|region| images(src, dst, region))
                .transpose(),
            Self::Clear {
                image,
                value,
                ranges,
                staged,
            } => level_of(ranges, unit)
                .map(|(range, level)| {
                    let desc = laid(image.desc());
                    let size = level_extent(desc.extent, desc.dimension, level);
                    let (first, slices) = if desc.dimension == ImageDimension::D3 {
                        (0, size.depth)
                    } else {
                        (range.base_layer, range.layers)
                    };
                    let all = [size.width, size.height, slices];
                    let part = (level, first, [0; 2], all);
                    clear(image, (value, range.aspects), part, staged)
                })
                .transpose(),
            Self::ClearArea {
                image,
                value,
                aspects,
                at: (level, layer),
                area,
                staged,
            } if unit == 0 => {
                let sides = sides(image.desc());
                let part = (
                    level,
                    layer,
                    [area.x * sides, area.y * sides],
                    [area.width * sides, area.height * sides, 1],
                );
                clear(image, (value, aspects), part, staged).map(Some)
            }
            Self::ClearArea { .. } => Ok(None),
        }
    }
}

/// The range of `ranges` unit `unit` of a clear lies in, each range's levels
/// a unit each in turn, and the unit's level.
pub(crate) fn level_of(ranges: &[ImageRange], unit: usize) -> Option<(&ImageRange, u32)> {
    let mut left = unit;
    for range in ranges {
        let levels = range.levels as usize;
        if left < levels {
            return Some((range, range.base_level + u32::try_from(left).ok()?));
        }
        left -= levels;
    }
    None
}

/// The texels along each side of a pixel an image of `desc` is laid out in: a
/// square of its samples'.
pub(crate) const fn sides(desc: &ImageDesc) -> u32 {
    if desc.samples > 1 {
        2
    } else {
        1
    }
}

/// An image of `desc` as it is laid out: a sample a texel.
pub(crate) const fn laid(desc: &ImageDesc) -> ImageDesc {
    let sides = sides(desc);
    let mut laid = *desc;
    laid.samples = 1;
    laid.extent.width *= sides;
    laid.extent.height *= sides;
    laid
}

/// Where `layers` of `image`'s level `level` lie from `base_layer`, from
/// texel `origin` as it is laid out, read as `read` holds them.
fn image_place(
    image: &V3dImage,
    (level, base_layer, layers): (u32, u32, u32),
    origin: [u32; 3],
    read: (Format, Aspects),
) -> Result<Place<'_>, Loss> {
    let desc = laid(image.desc());
    let (format, aspects) = read;
    let view = |dimension, (base_layer, layers)| ImageViewDesc {
        format,
        dimension,
        range: ImageRange {
            aspects,
            base_level: level,
            levels: 1,
            base_layer,
            layers,
        },
    };
    Ok(match desc.dimension {
        ImageDimension::D1 => {
            let layout = image.layout();
            let bytes = image_texel(image)?;
            let level_offset = layout
                .levels()
                .get(level as usize)
                .ok_or(Loss::Fault)?
                .offset;
            let address = u64::from(image.address().ok_or(Loss::Fault)?)
                + u64::from(base_layer) * layout.layer_stride()
                + level_offset
                + u64::from(origin[0]) * u64::from(bytes);
            Place::Row {
                address,
                texel: bytes,
                pitches: [1, 0, layout.layer_stride() / u64::from(bytes)],
                read,
            }
        }
        ImageDimension::D2 => Place::Image {
            image,
            of: desc,
            view: view(ViewDimension::D2Array, (base_layer, layers)),
            origin,
        },
        ImageDimension::D3 => Place::Image {
            image,
            of: desc,
            view: view(ViewDimension::D3, (0, 1)),
            origin,
        },
    })
}

/// A copy's region between `image` and the buffer at device address
/// `buffer`.
fn buffer_image<'a>(
    buffer: u32,
    image: &'a V3dImage,
    region: &BufferImageCopy,
    direction: Direction,
) -> Result<Region<'a>, Loss> {
    let desc = image.desc();
    let aspect = region.image.aspect;
    let (outside, inside) = (
        desc.format.copy_bytes(aspect).ok_or(Loss::Fault)?,
        image_texel(image)?,
    );
    let row = u64::from(region.bytes_per_row / outside);
    let buffer = Place::Row {
        address: u64::from(buffer) + region.buffer_offset,
        texel: outside,
        pitches: [1, row, row * u64::from(region.rows_per_image)],
        read: (moved(of_bytes(outside)?), Aspects::COLOR),
    };
    let sub = (
        region.image.level,
        region.image.base_layer,
        region.image.layers,
    );
    let origin = [region.origin.x, region.origin.y, region.origin.z];
    let extent = [
        region.extent.width,
        region.extent.height,
        region.extent.depth * region.image.layers,
    ];
    let inner = of_bytes(inside)?;
    let image_side = image_place(image, sub, origin, (moved(inner), Aspects::COLOR))?;
    Ok(match direction {
        Direction::ToImage => Region {
            from: buffer,
            to: image_side,
            extent,
            texel: inner,
            keep: kept(desc.format, aspect),
            staged: None,
        },
        Direction::ToBuffer => Region {
            from: image_side,
            to: buffer,
            extent,
            texel: of_bytes(outside)?,
            keep: 0,
            staged: None,
        },
    })
}

/// A copy's region between two images, of texels of one size and as many
/// samples.
fn images<'a>(
    src: &'a V3dImage,
    dst: &'a V3dImage,
    region: &ImageCopy,
) -> Result<Region<'a>, Loss> {
    let texel = of_bytes(image_texel(src)?)?;
    let sides = sides(src.desc());
    if image_texel(dst)? != image_texel(src)? || self::sides(dst.desc()) != sides {
        return Err(Loss::Fault);
    }
    let read = (moved(texel), Aspects::COLOR);
    let place = |image, sub: tairix_gpu::ImageSubresource, at: tairix_gpu::Origin3d| {
        image_place(
            image,
            (sub.level, sub.base_layer, sub.layers),
            [at.x * sides, at.y * sides, at.z],
            read,
        )
    };
    let extent = [
        region.extent.width * sides,
        region.extent.height * sides,
        region.extent.depth * region.src.layers,
    ];
    Ok(Region {
        from: place(src, region.src, region.src_origin)?,
        to: place(dst, region.dst, region.dst_origin)?,
        extent,
        texel,
        keep: kept(dst.desc().format, region.dst.aspect),
        staged: None,
    })
}

/// A part of a level of an image, in texels as it is laid out: the level, its
/// first layer, its first texel across and down, and its texels along each
/// axis, its layers or slices the third.
type Part = (u32, u32, [u32; 2], [u32; 3]);

/// The part of `image` cleared to `value` in `aspects`, read from the texel
/// staged at device address `staged`.
fn clear(
    image: &V3dImage,
    (value, aspects): (ClearValue, Aspects),
    (level, first, [x, y], extent): Part,
    staged: u32,
) -> Result<Region<'_>, Loss> {
    let desc = image.desc();
    let bytes = image_texel(image)?;
    let texel = of_bytes(bytes)?;
    let (words, keep) = cleared(desc.format, aspects, value).ok_or(Loss::Fault)?;
    let read = (moved(texel), Aspects::COLOR);
    Ok(Region {
        from: Place::Row {
            address: u64::from(staged),
            texel: bytes,
            pitches: [0; 3],
            read,
        },
        to: image_place(image, (level, first, extent[2]), [x, y, 0], read)?,
        extent,
        texel,
        keep,
        staged: Some(words),
    })
}

/// The texel a clear of `aspects` of `format` to `value` writes, and the
/// bits of each texel it keeps: a depth-stencil texel of the V3D's own, its
/// depth above its stencil, writing one plane alone keeps the other's.
pub(crate) fn cleared(
    format: Format,
    aspects: Aspects,
    value: ClearValue,
) -> Option<([u32; 4], u32)> {
    if format != Format::Depth24PlusStencil8 {
        return Some((value.texel(format, aspects)?, 0));
    }
    let ClearValue::DepthStencil { depth, stencil } = value else {
        return None;
    };
    let (depth, stencil) = (depth24(depth), u32::from(stencil));
    let (texel, keep) = match aspects {
        Aspects::DEPTH_STENCIL => (depth | stencil, 0),
        Aspects::DEPTH => (depth, STENCIL_BITS),
        Aspects::STENCIL => (stencil, !STENCIL_BITS),
        _ => return None,
    };
    Some(([texel, 0, 0, 0], keep))
}

/// The texels a row's state holds past those its base's alignment may put
/// before a piece's first.
const ROW_BUDGET: u64 = MAX_ROW_TEXELS as u64 - BASE_ALIGNMENT as u64;

/// The texels a row spans over `[width, rows, slices]` of texels of its
/// `pitches`, saturating: a pitch a region steps along once may be past any
/// buffer.
const fn footprint([step, row, image]: [u64; 3], [width, rows, slices]: [u64; 3]) -> u64 {
    (slices - 1)
        .saturating_mul(image)
        .saturating_add((rows - 1).saturating_mul(row))
        .saturating_add((width - 1).saturating_mul(step))
        .saturating_add(1)
}

impl Region<'_> {
    /// The rows of a slice and the slices each piece takes: the whole where
    /// every row side's state holds it, whole slices where one holds a
    /// slice, and as many rows of one slice as it holds otherwise.
    fn chunk(&self) -> Result<(u32, u32), Loss> {
        let [width, height, depth] = self.extent.map(u64::from);
        let pitches = [self.from, self.to]
            .into_iter()
            .filter_map(|place| match place {
                Place::Row { pitches, .. } => Some(pitches),
                Place::Image { .. } => None,
            });
        let fits = |rows, slices| {
            pitches
                .clone()
                .all(|pitch| footprint(pitch, [width, rows, slices]) <= ROW_BUDGET)
        };
        if fits(height, depth) {
            return Ok((self.extent[1], self.extent[2]));
        }
        let most = |rows: bool| {
            pitches.clone().fold(u64::MAX, |most, pitch| {
                let (used, stride) = if rows {
                    (footprint(pitch, [width, 1, 1]), pitch[1])
                } else {
                    (footprint(pitch, [width, height, 1]), pitch[2])
                };
                let left = ROW_BUDGET
                    .checked_sub(used)
                    .map_or(0, |left| left / stride.max(1) + 1);
                if stride == 0 {
                    most
                } else {
                    most.min(left)
                }
            })
        };
        let (rows, slices) = if fits(height, 1) {
            (height, most(false).min(depth))
        } else if fits(1, 1) {
            (most(true).min(height), 1)
        } else {
            return Err(Loss::Fault);
        };
        if rows == 0 || slices == 0 {
            return Err(Loss::Fault);
        }
        let narrow = |value: u64| u32::try_from(value).map_err(|_| Loss::Fault);
        Ok((narrow(rows)?, narrow(slices)?))
    }

    /// Piece `piece`, or `None` past its last.
    fn piece(&self, piece: u32) -> Result<Option<Planned>, Loss> {
        let [width, height, depth] = self.extent;
        let (rows, slices) = self.chunk()?;
        let across = height.div_ceil(rows);
        if piece >= depth.div_ceil(slices) * across {
            return Ok(None);
        }
        let (first_row, first_slice) = ((piece % across) * rows, (piece / across) * slices);
        let sub = [
            width,
            rows.min(height - first_row),
            slices.min(depth - first_slice),
        ];
        let (from, from_words) = seen(self.from, (first_row, first_slice), sub)?;
        let (to, to_words) = seen(self.to, (first_row, first_slice), sub)?;
        let moves = Move {
            from: side(self.from),
            to: side(self.to),
            texel: self.texel,
        };
        let workgroup = moves.workgroup();
        Ok(Some(Planned {
            moves,
            seen: [from, to],
            push: Push {
                from: from_words,
                to: to_words,
                extent: [sub[0], sub[1]],
                keep: self.keep,
            },
            counts: [
                sub[0].div_ceil(workgroup[0]),
                sub[1].div_ceil(workgroup[1]),
                sub[2],
            ],
            staged: self.staged,
        }))
    }
}

/// The side a move reaches `place` through.
fn side(place: Place<'_>) -> Side {
    match place {
        Place::Row { .. } => Side::Row,
        Place::Image { of, .. } if of.dimension == ImageDimension::D3 => Side::Volume,
        Place::Image { .. } => Side::Layers,
    }
}

/// What a move's binding sees of `place` for a piece of `sub` texels from
/// row `first_row` of slice `first_slice`, and its words for the move.
fn seen(
    place: Place<'_>,
    (first_row, first_slice): (u32, u32),
    sub: [u32; 3],
) -> Result<(Seen, [u32; 4]), Loss> {
    let narrow = |value: u64| u32::try_from(value).map_err(|_| Loss::Fault);
    match place {
        Place::Row {
            address,
            texel,
            pitches,
            read,
        } => {
            let [step, row, image] = pitches;
            let into = u64::from(first_row)
                .checked_mul(row)
                .zip(u64::from(first_slice).checked_mul(image))
                .and_then(|(rows, slices)| rows.checked_add(slices))
                .and_then(|texels| texels.checked_mul(u64::from(texel)))
                .ok_or(Loss::Fault)?;
            let start = address.checked_add(into).ok_or(Loss::Fault)?;
            let base = start & !u64::from(BASE_ALIGNMENT - 1);
            let before = (start - base) / u64::from(texel);
            let elements = before + footprint(pitches, sub.map(u64::from));
            let (base, elements) = (narrow(base)?, narrow(elements)?);
            let state = TextureState::of_texels(base, elements, read)
                .and_then(|state| state.pack())
                .ok_or(Loss::Fault)?;
            let bytes = elements.checked_mul(texel).ok_or(Loss::Fault)?;
            // A pitch the piece does not step along is nought, so none is
            // past a word.
            let along = |pitch: u64, count: u32| if count > 1 { narrow(pitch) } else { Ok(0) };
            Ok((
                Seen {
                    state,
                    words: ViewWords::of_texels(base, (elements, bytes), read.0),
                },
                [
                    narrow(before)?,
                    along(step, sub[0])?,
                    along(row, sub[1])?,
                    along(image, sub[2])?,
                ],
            ))
        }
        Place::Image {
            image,
            of,
            view,
            origin,
        } => {
            let at = (image.layout(), image.address().ok_or(Loss::Fault)?);
            let state = TextureState::of_view(at, &of, &view, RecordKind::Texels)
                .and_then(|state| state.pack())
                .ok_or(Loss::Fault)?;
            let words = ViewWords::of_view(at, &of, &view).ok_or(Loss::Fault)?;
            let origin = [
                origin[0],
                origin[1].checked_add(first_row).ok_or(Loss::Fault)?,
                origin[2].checked_add(first_slice).ok_or(Loss::Fault)?,
            ];
            Ok((Seen { state, words }, [origin[0], origin[1], origin[2], 0]))
        }
    }
}

#[cfg(test)]
#[path = "texels_tests.rs"]
mod tests;
