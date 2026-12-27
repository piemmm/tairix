//! Which regions the tile buffer copies out, and where the frame of each loads
//! its texels from and stores them.

use tairix_gpu::{Aspects, Extent3d, Format, ImageDesc, ImageSubresource, ImageUsage, Origin3d};

use super::*;
use crate::image::tests::placed;

/// Where the buffers copied into start, above any frame's rows.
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

/// The region of plane `aspect` of `extent` texels from `origin` of the second
/// level of the last layers of an image of `desc`, its rows and layers spaced
/// past what they hold.
fn region(desc: &ImageDesc, aspect: Aspects, [origin, extent]: [(u32, u32); 2]) -> BufferImageCopy {
    let texel = desc.format.copy_bytes(aspect).expect("a plane");
    let base_layer = desc.array_layers / 3;
    BufferImageCopy {
        buffer_offset: u64::from(texel) * 4,
        bytes_per_row: texel * (extent.0 + 5),
        rows_per_image: extent.1 + 2,
        image: ImageSubresource {
            aspect,
            level: 1,
            base_layer,
            layers: desc.array_layers - base_layer,
        },
        origin: Origin3d {
            x: origin.0,
            y: origin.1,
            z: 0,
        },
        extent: Extent3d {
            width: extent.0,
            height: extent.1,
            depth: 1,
        },
    }
}

/// Each layer of a region is loaded from where the image holds it and stored
/// where the buffer lays it, whatever lies before the region in either, its
/// texels held alike by both.
#[test]
fn a_frame_loads_and_stores_each_layer_where_it_lies() {
    let (x, y) = (64, 64);
    for format in [
        Format::R8Unorm,
        Format::Depth16Unorm,
        Format::Bgra8UnormSrgb,
        Format::Rgba16Float,
        Format::Rgba32Uint,
    ] {
        let desc = desc(format, ImageDimension::D2);
        let image = placed(&desc);
        let copied = region(&desc, format.aspects(), [(x, y), (70, 30)]);
        let texel = format.copy_bytes(format.aspects()).expect("a texel");
        for layer in 0..copied.image.layers {
            let copy = CopyOut::layer(&image, &copied, (BUFFER, layer));
            let CopyOut { load, store, .. } = copy.expect("whole tiles");
            assert_eq!(load.format, store.format, "{format:?}");
            let from = image.layout().texel_offset(1, 1 + layer, [0; 3]);
            let from = image.address().map(u64::from).zip(from);
            assert_eq!(
                from.map(|(image, at)| image + at),
                Some(load.address.into())
            );
            let row = u64::from(copied.bytes_per_row);
            assert_eq!(u64::from(store.pitch), row);
            let first = u64::from(store.address) + u64::from(y) * row + u64::from(x * texel);
            let rows = u64::from(layer) * u64::from(copied.rows_per_image);
            let laid = u64::from(BUFFER) + copied.buffer_offset + rows * row;
            assert_eq!(first, laid, "{format:?}: layer {layer}");
        }
    }
}

/// A region is copied out by frames where every layer of it lands within the
/// GPU's addresses, and else none is.
#[test]
fn a_region_is_framed_only_where_its_every_layer_is() {
    let desc = desc(Format::Rgba8Unorm, ImageDimension::D2);
    let image = placed(&desc);
    let copied = region(&desc, Aspects::COLOR, [(0, 0), (150, 100)]);
    let layers = copied.image.layers;
    let framed = |buffer| {
        let layers = (0..layers).map(|layer| CopyOut::of_region(&image, &copied, (buffer, layer)));
        layers
            .map(|copy| copy.map(|(_, last)| last))
            .collect::<alloc::vec::Vec<_>>()
    };
    assert_eq!(layers, 2);
    assert_eq!(framed(BUFFER), [Some(false), Some(true)]);
    let layer = copied.rows_per_image * copied.bytes_per_row;
    let past = Address::MAX - layer;
    assert!(CopyOut::layer(&image, &copied, (past, 0)).is_some());
    assert_eq!(framed(past), [None, None], "the last lies past them");
}

/// A frame copies a region no tile of which reaches past it, of images laid as
/// it is tiled whose every bit the tile holds, to rows a store can state.
#[test]
fn a_region_tiles_do_not_hold_whole_or_a_store_cannot_place_has_no_frame() {
    use ImageDimension::{D1, D2, D3};
    let flat = desc(Format::Rgba8Unorm, D2);
    let image = placed(&flat);
    let whole = region(&flat, Aspects::COLOR, [(0, 0), (150, 100)]);
    let framed =
        |region: &BufferImageCopy, buffer| CopyOut::layer(&image, region, (buffer, 0)).is_some();
    for (place, held) in [
        ([(0, 0), (150, 100)], true),
        ([(0, 0), (33, 7)], true),
        ([(64, 64), (1, 1)], true),
        ([(1, 0), (149, 100)], false),
        ([(0, 32), (150, 68)], false),
    ] {
        let region = region(&flat, Aspects::COLOR, place);
        assert_eq!(framed(&region, BUFFER), held, "{place:?}");
    }
    for (bytes_per_row, stated) in [(MAX_PITCH & !3, true), (MAX_PITCH + 1, false)] {
        let spaced = BufferImageCopy {
            bytes_per_row,
            ..whole
        };
        assert_eq!(framed(&spaced, BUFFER), stated, "{bytes_per_row}");
    }
    let below = region(&flat, Aspects::COLOR, [(64, 64), (70, 30)]);
    assert!(framed(&below, BUFFER));
    assert!(
        !framed(&below, 0x1000),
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
        let copy = CopyOut::layer(&placed(&desc), &all, (BUFFER, 0));
        assert!(copy.is_none(), "{format:?} {dimension:?}");
    }
}
