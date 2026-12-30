//! Which parts of a picture the tile buffer moves whole, and where the frame of each
//! loads its texels from, or what it clears them to, and where it stores them.

use tairix_gpu::{Extent3d, Format, ImageDesc, ImageSubresource, ImageUsage};

use super::*;
use crate::image::tests::placed;
use Direction::{ToBuffer, ToImage};

/// Where the buffers copied into and out of start, above any frame's rows.
const BUFFER: Address = 0x0100_0000;

/// An image of `format` and `dimension`, of two levels, and of three layers but
/// for a volume.
const fn desc(format: Format, dimension: ImageDimension) -> ImageDesc {
    let (height, depth, array_layers) = match dimension {
        ImageDimension::D1 => (1, 1, 3),
        ImageDimension::D2 => (200, 1, 3),
        ImageDimension::D3 => (200, 4, 1),
    };
    ImageDesc {
        dimension,
        format,
        extent: Extent3d {
            width: 300,
            height,
            depth,
        },
        mip_levels: 2,
        array_layers,
        samples: 1,
        usage: ImageUsage::TRANSFER_SRC,
    }
}

/// One of four samples a texel.
const fn sampled(format: Format) -> ImageDesc {
    ImageDesc {
        mip_levels: 1,
        samples: 4,
        ..desc(format, ImageDimension::D2)
    }
}

const fn rect((x, y): (u32, u32), (width, height): (u32, u32)) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

const fn flat((width, height): (u32, u32)) -> Extent3d {
    Extent3d {
        width,
        height,
        depth: 1,
    }
}

const fn origin((x, y): (u32, u32)) -> Origin3d {
    Origin3d { x, y, z: 0 }
}

/// Plane `aspect` of the last of `desc`'s levels, of its layers but the first.
fn plane(desc: &ImageDesc, aspect: Aspects) -> ImageSubresource {
    let base_layer = desc.array_layers / 3;
    ImageSubresource {
        aspect,
        level: desc.mip_levels - 1,
        base_layer,
        layers: desc.array_layers - base_layer,
    }
}

/// The region of plane `aspect` of `extent` texels from `at` of [`plane`]'s part of
/// an image of `desc`, its rows and layers spaced past what they hold.
fn region(desc: &ImageDesc, aspect: Aspects, [at, extent]: [(u32, u32); 2]) -> BufferImageCopy {
    let texel = desc.format.copy_bytes(aspect).expect("a plane");
    BufferImageCopy {
        buffer_offset: u64::from(texel) * 4,
        bytes_per_row: texel * (extent.0 + 5),
        rows_per_image: extent.1 + 2,
        image: plane(desc, aspect),
        origin: origin(at),
        extent: flat(extent),
    }
}

/// The device address of the first texel of `layer` of level `level` of `image`.
fn first_texel(image: &V3dImage, level: u32, layer: u32) -> Option<u64> {
    let within = image.layout().texel_offset(level, layer, [0; 3])?;
    Some(u64::from(image.address()?) + within)
}

fn loaded(picture: &Picture) -> Transfer {
    match picture.from {
        From::Loaded(load) => load,
        From::Cleared(clear) => panic!("cleared to {clear:?}"),
    }
}

/// The formats of every size of texel the tile buffer moves.
const FORMATS: [Format; 5] = [
    Format::R8Unorm,
    Format::Depth16Unorm,
    Format::Bgra8UnormSrgb,
    Format::Rgba16Float,
    Format::Rgba32Uint,
];

/// Each layer of a region between an image and a buffer is loaded from where one
/// holds it and stored where the other does, whatever lies before the region in
/// either, its texels held alike by both.
#[test]
fn a_frame_loads_and_stores_each_layer_where_it_lies() {
    let (x, y) = (64, 64);
    for (format, direction) in FORMATS
        .iter()
        .flat_map(|&format| [ToBuffer, ToImage].map(|direction| (format, direction)))
    {
        let desc = desc(format, ImageDimension::D2);
        let image = placed(&desc);
        // To the level's edges, which every region may end at.
        let copied = region(&desc, format.aspects(), [(x, y), (150 - x, 100 - y)]);
        let texel = format.copy_bytes(format.aspects()).expect("a texel");
        for layer in 0..copied.image.layers {
            let picture = Picture::rows(&image, &copied, (BUFFER, layer), direction);
            let picture = picture.expect("whole tiles");
            assert_eq!(picture.area, rect((x, y), (150 - x, 100 - y)));
            let (load, store) = (loaded(&picture), picture.store);
            assert_eq!(load.format, store.format, "{format:?}");
            let (tiles, rows) = match direction {
                ToBuffer => (load, store),
                ToImage => (store, load),
            };
            let first = first_texel(&image, 1, 1 + layer);
            assert_eq!(
                first,
                Some(tiles.address.into()),
                "{format:?} {direction:?}"
            );
            assert_eq!(rows.memory, MemoryFormat::Raster);
            let row = u64::from(copied.bytes_per_row);
            assert_eq!(u64::from(rows.pitch), row);
            let first = u64::from(rows.address) + u64::from(y) * row + u64::from(x * texel);
            let before = u64::from(layer) * u64::from(copied.rows_per_image);
            let laid = u64::from(BUFFER) + copied.buffer_offset + before * row;
            assert_eq!(first, laid, "{format:?}: layer {layer}");
        }
    }
}

/// A region is moved by frames where every layer of it lies within the GPU's
/// addresses, and else none is.
#[test]
fn a_region_is_framed_only_where_its_every_layer_is() {
    let desc = desc(Format::Rgba8Unorm, ImageDimension::D2);
    let image = placed(&desc);
    let copied = region(&desc, Aspects::COLOR, [(0, 0), (150, 100)]);
    let layers = copied.image.layers;
    let framed = |buffer| {
        let unit = Unit::Rows(&image, &copied, buffer, ToBuffer);
        (0..layers)
            .map(|layer| unit.framed(layer).map(|(_, last)| last))
            .collect::<alloc::vec::Vec<_>>()
    };
    assert_eq!(layers, 2);
    assert_eq!(framed(BUFFER), [Some(false), Some(true)]);
    let layer = copied.rows_per_image * copied.bytes_per_row;
    let past = Address::MAX - layer;
    assert!(Picture::rows(&image, &copied, (past, 0), ToBuffer).is_some());
    assert_eq!(framed(past), [None, None], "the last lies past them");
}

/// A frame moves a region no tile of which reaches past it — into an image, but past
/// the image's own edge — of images laid as it is tiled whose every bit the tile
/// holds, between rows a load or store can state.
#[test]
fn a_region_tiles_do_not_hold_whole_or_rows_cannot_place_has_no_frame() {
    use ImageDimension::{D1, D2, D3};
    let flat = desc(Format::Rgba8Unorm, D2);
    let image = placed(&flat);
    let whole = region(&flat, Aspects::COLOR, [(0, 0), (150, 100)]);
    let framed = |region: &BufferImageCopy, buffer, direction| {
        Picture::rows(&image, region, (buffer, 0), direction).is_some()
    };
    for (place, out, into) in [
        ([(0, 0), (150, 100)], true, true),
        ([(64, 64), (86, 36)], true, true),
        ([(0, 0), (64, 100)], true, true),
        ([(0, 64), (128, 36)], true, true),
        // Ending partway into a tile the image goes on past.
        ([(0, 0), (33, 7)], true, false),
        ([(0, 0), (149, 100)], true, false),
        ([(0, 0), (150, 99)], true, false),
        ([(64, 64), (1, 1)], true, false),
        ([(1, 0), (149, 100)], false, false),
        ([(0, 32), (150, 68)], false, false),
    ] {
        let region = region(&flat, Aspects::COLOR, place);
        assert_eq!(framed(&region, BUFFER, ToBuffer), out, "{place:?} out");
        assert_eq!(framed(&region, BUFFER, ToImage), into, "{place:?} in");
    }
    for direction in [ToBuffer, ToImage] {
        for (bytes_per_row, stated) in [(MAX_PITCH & !3, true), (MAX_PITCH + 1, false)] {
            let spaced = BufferImageCopy {
                bytes_per_row,
                ..whole
            };
            assert_eq!(
                framed(&spaced, BUFFER, direction),
                stated,
                "{bytes_per_row}"
            );
        }
        let below = region(&flat, Aspects::COLOR, [(64, 64), (86, 36)]);
        assert!(framed(&below, BUFFER, direction));
        assert!(
            !framed(&below, 0x1000, direction),
            "its frame would start below nought"
        );
        for (format, dimension, aspect) in [
            (Format::Rgba8Unorm, D1, Aspects::COLOR),
            (Format::Rgba8Unorm, D3, Aspects::COLOR),
            (Format::Depth24PlusStencil8, D2, Aspects::STENCIL),
        ] {
            let desc = desc(format, dimension);
            let height = desc.level_extent(1).height;
            let all = region(&desc, aspect, [(0, 0), (150, height)]);
            let picture = Picture::rows(&placed(&desc), &all, (BUFFER, 0), direction);
            assert!(picture.is_none(), "{format:?} {dimension:?}");
        }
    }
}

/// The copy of `extent` texels between [`plane`]'s part of images of `from` and `to`,
/// from texel `at` of each.
fn between(from: &ImageDesc, to: &ImageDesc, [at, extent]: [(u32, u32); 2]) -> ImageCopy {
    ImageCopy {
        src: plane(from, from.format.aspects()),
        src_origin: origin(at),
        dst: plane(to, to.format.aspects()),
        dst_origin: origin(at),
        extent: flat(extent),
    }
}

/// A region copied between images is loaded from one's tiles and stored to the
/// other's, layer by layer, where it lies at the same place in both and ends with
/// what it is copied to, every sample of images of four, and where its texels hold
/// no plane it leaves.
#[test]
fn a_region_between_images_is_moved_where_it_lies_alike_in_both() {
    let level = [(0, 0), (150, 100)];
    for format in FORMATS {
        let desc = desc(format, ImageDimension::D2);
        let (src, dst) = (placed(&desc), placed(&desc));
        let copied = between(&desc, &desc, level);
        for layer in 0..copied.src.layers {
            let picture = Picture::across([&src, &dst], &copied, layer).expect("whole tiles");
            let from = first_texel(&src, 1, 1 + layer);
            assert_eq!(from, Some(loaded(&picture).address.into()), "{format:?}");
            let to = first_texel(&dst, 1, 1 + layer);
            assert_eq!(to, Some(picture.store.address.into()), "{format:?}");
            assert_eq!(loaded(&picture).format, picture.store.format);
        }
    }
    let of = |format| desc(format, ImageDimension::D2);
    let (words, others) = (of(Format::Rgba8Unorm), of(Format::R32Float));
    let framed = |src: &ImageDesc, dst: &ImageDesc, copied: &ImageCopy| {
        Picture::across([&placed(src), &placed(dst)], copied, 0)
    };
    let copied = |place| between(&words, &others, place);
    assert!(framed(&words, &others, &copied(level)).is_some());
    let part = copied([(64, 64), (86, 36)]);
    let picture = framed(&words, &others, &part).expect("whole tiles");
    assert_eq!(picture.area, rect((64, 64), (86, 36)));
    for place in [
        [(0, 0), (149, 100)],
        [(0, 0), (150, 99)],
        [(1, 0), (149, 100)],
    ] {
        assert!(
            framed(&words, &others, &copied(place)).is_none(),
            "{place:?}"
        );
    }
    let bytes = of(Format::R8Unorm);
    let all = between(&words, &bytes, level);
    assert!(
        framed(&words, &bytes, &all).is_none(),
        "texels of other sizes"
    );
    // The whole of a smaller image is part of a larger, and of it no whole tiles.
    let smaller = ImageDesc {
        extent: flat((200, 200)),
        ..words
    };
    let all = between(&smaller, &words, [(0, 0), (100, 100)]);
    assert!(framed(&smaller, &words, &all).is_none());
    let into = between(&words, &smaller, [(0, 0), (100, 100)]);
    assert!(framed(&words, &smaller, &into).is_some());
    let moved = ImageCopy {
        src_origin: origin((64, 0)),
        extent: flat((64, 100)),
        ..copied(level)
    };
    assert!(framed(&words, &others, &moved).is_none(), "another place");
    // Four samples are a square of texels as they are laid out.
    let squares = sampled(Format::Rgba8Unorm);
    let all = between(&squares, &squares, [(0, 0), (300, 200)]);
    let picture = framed(&squares, &squares, &all).expect("whole tiles");
    assert_eq!(picture.area, rect((0, 0), (600, 400)));
    let volume = desc(Format::Rgba8Unorm, ImageDimension::D3);
    let all = between(&volume, &volume, level);
    assert!(
        framed(&volume, &volume, &all).is_none(),
        "of three dimensions"
    );
    let both = of(Format::Depth24PlusStencil8);
    for aspect in [Aspects::DEPTH, Aspects::STENCIL] {
        let [src, dst] = [plane(&both, aspect); 2];
        let alone = ImageCopy {
            src,
            dst,
            ..between(&both, &both, level)
        };
        assert!(framed(&both, &both, &alone).is_none(), "{aspect:?}");
    }
}

/// A level is cleared to what its texels become, bit for bit, every sample of it,
/// where that is all they hold.
#[test]
fn a_level_is_cleared_to_what_its_texels_become() {
    let deep = ClearValue::DepthStencil {
        depth: 1.0,
        stencil: 0x5a,
    };
    let colour = ClearValue::Float([1.0, 0.0, 0.5, 1.0]);
    let whole = |format: Format, value, pixel| (format, format.aspects(), value, pixel);
    for (format, aspects, value, pixel) in [
        whole(Format::Rgba8Unorm, colour, Some(0xff80_00ff)),
        whole(Format::Bgra8Unorm, colour, Some(0xffff_0080)),
        whole(Format::R8Unorm, colour, Some(0xff)),
        whole(Format::Rgba16Float, colour, Some(0x3c00_3800_0000_3c00)),
        whole(
            Format::Rgba32Uint,
            ClearValue::Uint([1, 2, 3, 4]),
            Some(0x0004_0000_0003_0000_0002_0000_0001),
        ),
        whole(Format::Depth32Float, deep, Some(0x3f80_0000)),
        whole(Format::Depth24PlusStencil8, deep, Some(0xffff_ff5a)),
        (Format::Depth24PlusStencil8, Aspects::DEPTH, deep, None),
        (Format::Depth24PlusStencil8, Aspects::STENCIL, deep, None),
    ] {
        let desc = desc(format, ImageDimension::D2);
        let image = placed(&desc);
        let picture = Picture::cleared(&image, (1, 2), (value, aspects));
        assert_eq!(picture.is_some(), pixel.is_some(), "{format:?} {aspects:?}");
        let Some((picture, pixel)) = picture.zip(pixel) else {
            continue;
        };
        let cleared = Clear {
            pixel,
            padded_blocks: 0,
        };
        assert_eq!(picture.from, From::Cleared(cleared), "{format:?}");
        assert_eq!(picture.area, rect((0, 0), (150, 100)));
        let to = first_texel(&image, 1, 2);
        assert_eq!(to, Some(picture.store.address.into()), "{format:?}");
    }
    // A third level is laid out in as many rows as a power of two past the first's.
    let tall = placed(&ImageDesc {
        extent: flat((300, 1200)),
        mip_levels: 3,
        ..desc(Format::Rgba8Unorm, ImageDimension::D2)
    });
    let picture = Picture::cleared(&tall, (2, 0), (colour, Aspects::COLOR)).expect("whole tiles");
    let cleared = Clear {
        pixel: 0xff80_00ff,
        padded_blocks: 512 / 8,
    };
    assert_eq!(picture.from, From::Cleared(cleared), "300 rows of 512");
    let squares = placed(&sampled(Format::Rgba8Unorm));
    let picture = Picture::cleared(&squares, (0, 0), (colour, Aspects::COLOR));
    assert_eq!(picture.expect("whole tiles").area, rect((0, 0), (600, 400)));
    let volume = placed(&desc(Format::Rgba8Unorm, ImageDimension::D3));
    let picture = Picture::cleared(&volume, (0, 0), (colour, Aspects::COLOR));
    assert!(picture.is_none(), "of three dimensions");
}
