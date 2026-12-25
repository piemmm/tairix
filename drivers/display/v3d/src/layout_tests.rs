use alloc::vec;
use alloc::vec::Vec;

use super::*;
use crate::field::Coded as _;

/// Mesa's own layout of 130 images — its `v3dv` slice setup and its tiling
/// functions (MIT), compiled outside the tree and run over each texel size
/// and every tiling. An `S` line is an image: its texel bytes, dimension
/// (1, 2 or 3), width, height, depth, levels, layers and samples, then its
/// size, alignment and layer stride. Each `L` line after it is a level: its
/// number, tiling code, offset, stride, padded rows, column pad, slice bytes,
/// and an FNV-1a digest of every texel's offset in raster order over the
/// stored grid, each a little-endian word (zero where that grid passes 2^20
/// texels).
const VECTORS: &str = include_str!("layout_vectors.txt");

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// The most texels a vector's digest covers.
const DIGEST_TEXELS: u64 = 1 << 20;

fn number(field: Option<&str>) -> u64 {
    field.expect("field").parse().expect("number")
}

fn dimension(code: u64) -> ImageDimension {
    match code {
        1 => ImageDimension::D1,
        2 => ImageDimension::D2,
        3 => ImageDimension::D3,
        _ => panic!("dimension {code}"),
    }
}

/// The FNV-1a digest of `level`'s texel offsets, raster order.
fn digest(level: &Level, texel: TexelBytes) -> u64 {
    let mut hash = FNV_OFFSET;
    for y in 0..level.height {
        for x in 0..level.width {
            let offset = level.texel_offset(texel, [x, y, 0]).expect("within");
            let word = u32::try_from(offset).expect("a word");
            for byte in word.to_le_bytes() {
                hash = (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
            }
        }
    }
    hash
}

/// Every vector's image is laid out as Mesa lays it out, level for level and
/// texel for texel.
#[test]
fn every_image_is_laid_out_as_mesa_lays_it_out() {
    let mut lines = VECTORS.lines().peekable();
    let mut images = 0;
    while let Some(line) = lines.next() {
        let mut fields = line.split_whitespace();
        assert_eq!(fields.next(), Some("S"), "{line}");
        let texel = TexelBytes::new(u32::try_from(number(fields.next())).expect("bytes"))
            .expect("a texel size");
        let dim = dimension(number(fields.next()));
        let [width, height, depth, levels, layers, samples] =
            core::array::from_fn(|_| u32::try_from(number(fields.next())).expect("word"));
        assert_eq!(fields.next(), Some("->"));
        let [size, alignment, layer_stride] = core::array::from_fn(|_| number(fields.next()));
        let shape = Shape {
            texel,
            dimension: dim,
            extent: Extent3d {
                width,
                height,
                depth,
            },
            levels,
            layers,
            multisampled: samples == 4,
        };
        let layout = ImageLayout::new(shape).expect("laid out");
        assert_eq!(
            (layout.size(), layout.alignment(), layout.layer_stride()),
            (size, alignment, layer_stride),
            "{line}"
        );
        assert_eq!(layout.levels().len(), levels as usize, "{line}");
        for level in layout.levels() {
            let line = lines.next().expect("a level line");
            let mut fields = line.split_whitespace();
            assert_eq!(fields.next(), Some("L"), "{line}");
            let _number = number(fields.next());
            let tiling =
                MemoryFormat::from_code(u32::try_from(number(fields.next())).expect("code"))
                    .expect("a tiling");
            let [offset, stride, padded_height, column_pad, slice_bytes] =
                core::array::from_fn(|_| number(fields.next()));
            let expected = u64::from_str_radix(fields.next().expect("digest"), 16).expect("hex");
            assert_eq!(
                (
                    level.tiling,
                    level.offset,
                    level.stride,
                    u64::from(level.padded_height),
                    u64::from(level.column_pad),
                    level.slice_bytes,
                ),
                (
                    tiling,
                    offset,
                    stride,
                    padded_height,
                    column_pad,
                    slice_bytes
                ),
                "{line}"
            );
            if u64::from(level.width) * u64::from(level.height) <= DIGEST_TEXELS {
                assert_eq!(digest(level, texel), expected, "{line}");
            }
        }
        images += 1;
        assert!(lines.peek().is_none_or(|next| next.starts_with('S')));
    }
    assert_eq!(images, 130);
}

/// Every texel of every level, slice and layer lies within the image, its
/// bytes no other texel's, and each level within its own range below the
/// next layer's chain.
fn assert_texels_disjoint(layout: &ImageLayout) {
    let shape = layout.shape();
    let bytes = u64::from(shape.texel.get());
    let size = usize::try_from(layout.size()).expect("small");
    let mut owner = vec![false; size];
    for layer in 0..shape.layers {
        for (number, level) in layout.levels().iter().enumerate() {
            let number = u32::try_from(number).expect("a level");
            for z in 0..level.depth {
                for y in 0..level.height {
                    for x in 0..level.width {
                        let offset = layout
                            .texel_offset(number, layer, [x, y, z])
                            .expect("within the image");
                        let start = usize::try_from(offset).expect("small");
                        let end = start + usize::try_from(bytes).expect("small");
                        assert!(end <= size, "{shape:?} {number} {x},{y},{z} at {offset}");
                        for byte in &mut owner[start..end] {
                            assert!(
                                !*byte,
                                "{shape:?} {number} {x},{y},{z} overlaps at {offset}"
                            );
                            *byte = true;
                        }
                        let in_level = offset - u64::from(layer) * layout.layer_stride();
                        let level_end =
                            level.offset + level.slice_bytes * u64::from(level.depth.max(1));
                        assert!(
                            (level.offset..level_end).contains(&in_level),
                            "{shape:?} {number} {x},{y},{z} past its level"
                        );
                    }
                }
            }
        }
    }
}

fn shape(texel: TexelBytes, dimension: ImageDimension, extent: [u32; 3]) -> Shape {
    let [width, height, depth] = extent;
    Shape {
        texel,
        dimension,
        extent: Extent3d {
            width,
            height,
            depth,
        },
        levels: 1,
        layers: 1,
        multisampled: false,
    }
}

const TEXELS: [TexelBytes; 5] = [
    TexelBytes::One,
    TexelBytes::Two,
    TexelBytes::Four,
    TexelBytes::Eight,
    TexelBytes::Sixteen,
];

/// No two texels of an image share a byte, in every tiling, across levels,
/// slices and layers, and four samples.
#[test]
fn no_two_texels_share_a_byte() {
    for texel in TEXELS {
        for (dimension, extent, levels, layers, multisampled) in [
            (ImageDimension::D2, [37, 300, 1], 9, 2, false),
            (ImageDimension::D2, [260, 70, 1], 9, 1, false),
            (ImageDimension::D2, [128, 256, 1], 1, 1, false),
            (ImageDimension::D2, [48, 33, 1], 1, 2, true),
            (ImageDimension::D3, [19, 40, 9], 6, 1, false),
            (ImageDimension::D1, [300, 1, 1], 9, 3, false),
        ] {
            let layout = ImageLayout::new(Shape {
                levels,
                layers,
                multisampled,
                ..shape(texel, dimension, extent)
            })
            .expect("laid out");
            assert_texels_disjoint(&layout);
        }
    }
}

/// A texel's utile index, as a level's utile steps spell it out, finds it
/// where its level lays it, in every tiling but raster's and for every
/// texel size.
#[test]
fn a_texel_s_utile_steps_find_it_where_its_level_lays_it() {
    let mut tilings = Vec::new();
    for texel in TEXELS {
        let (w, h) = texel.utile();
        for (extent, levels) in [([3, 300, 1], 9), ([300, 3, 1], 9), ([260, 1500, 1], 11)] {
            let layout = ImageLayout::new(Shape {
                levels,
                ..shape(texel, ImageDimension::D2, extent)
            })
            .expect("laid out");
            for level in layout.levels() {
                let steps = level.utile_steps(texel).expect("tiled");
                let [right, down, block, column, row, swizzle] = steps.map(u64::from);
                for y in 0..level.height {
                    for x in 0..level.width {
                        let (ux, uy) = (u64::from(x / w), u64::from(y / h));
                        let odd = (ux >> 3) & 1;
                        let index = (ux & 1) * right
                            + (uy & 1) * down
                            + ((ux >> 1) & 3) * block
                            + (ux >> 3) * column
                            + ((uy >> 1) ^ (odd * swizzle)) * row;
                        let in_utile = u64::from((y % h) * w + x % w) * u64::from(texel.get());
                        assert_eq!(
                            Some(index * u64::from(UTILE_BYTES) + in_utile),
                            level.texel_offset(texel, [x, y, 0]),
                            "{texel:?} {level:?} at {x}, {y}"
                        );
                    }
                }
                if !tilings.contains(&level.tiling) {
                    tilings.push(level.tiling);
                }
            }
        }
    }
    for tiling in [
        MemoryFormat::LinearTile,
        MemoryFormat::UbLinearOne,
        MemoryFormat::UbLinearTwo,
        MemoryFormat::Uif,
        MemoryFormat::UifXor,
    ] {
        assert!(tilings.contains(&tiling), "{tiling:?} met");
    }
}

/// The first level starts on the image's alignment, every level of a tiled
/// image on its tiling's unit, and each layer's chain on 64 bytes.
#[test]
fn levels_start_where_the_tmu_finds_them() {
    for texel in TEXELS {
        let layout = ImageLayout::new(Shape {
            levels: 11,
            layers: 3,
            ..shape(texel, ImageDimension::D2, [2000, 1500, 1])
        })
        .expect("laid out");
        let first = layout.levels()[0];
        assert_eq!(first.offset % layout.alignment(), 0);
        assert!(matches!(
            first.tiling,
            MemoryFormat::Uif | MemoryFormat::UifXor
        ));
        assert_eq!(layout.layer_stride() % u64::from(ALIGNMENT_BYTES), 0);
        for pair in layout.levels().windows(2) {
            let [larger, smaller] = pair else {
                unreachable!()
            };
            assert!(smaller.offset < larger.offset, "smallest level first");
            let unit = match larger.tiling {
                MemoryFormat::Raster | MemoryFormat::LinearTile => u64::from(UTILE_BYTES),
                _ => 4 * u64::from(UTILE_BYTES),
            };
            assert_eq!(larger.offset % unit, 0, "{larger:?}");
        }
    }
}

/// A four-sample image's first level is UIF, however small, at twice its
/// width and height.
#[test]
fn four_samples_lay_out_a_uif_first_level_twice_the_size() {
    let layout = ImageLayout::new(Shape {
        multisampled: true,
        ..shape(TexelBytes::Four, ImageDimension::D2, [2, 2, 1])
    })
    .expect("laid out");
    let first = layout.levels()[0];
    assert!(matches!(
        first.tiling,
        MemoryFormat::Uif | MemoryFormat::UifXor
    ));
    assert_eq!((first.width, first.height), (4, 4));
}

/// A column a whole page cache tall is swizzled, its odd columns' rows moved
/// half a page cache; one just short of it is padded up to it; one of a page
/// and a half past is left alone.
#[test]
fn columns_are_padded_and_swizzled_by_their_height() {
    let (_, block_height) = TexelBytes::Four.block();
    let level = |rows: u32| {
        ImageLayout::new(shape(
            TexelBytes::Four,
            ImageDimension::D2,
            [256, rows * block_height, 1],
        ))
        .expect("laid out")
        .levels()[0]
    };
    let whole = level(PAGE_CACHE_ROWS);
    assert_eq!((whole.tiling, whole.column_pad), (MemoryFormat::UifXor, 0));
    let short = level(PAGE_CACHE_ROWS - 2);
    assert_eq!((short.tiling, short.column_pad), (MemoryFormat::UifXor, 2));
    let past = level(PAGE_CACHE_ROWS + PAGE_AND_HALF_ROWS);
    assert_eq!((past.tiling, past.column_pad), (MemoryFormat::Uif, 0));
    let just_past = level(PAGE_CACHE_ROWS + 1);
    assert_eq!(just_past.column_pad, PAGE_AND_HALF_ROWS - 1);
    // Within a page and a half of the cache's end a short column is padded
    // to it; at that distance it is not.
    let edge = PAGE_CACHE_ROWS - PAGE_AND_HALF_ROWS;
    let at_edge = level(edge);
    assert_eq!((at_edge.tiling, at_edge.column_pad), (MemoryFormat::Uif, 0));
    let inside_edge = level(edge + 1);
    assert_eq!(
        (inside_edge.tiling, inside_edge.column_pad),
        (MemoryFormat::UifXor, PAGE_AND_HALF_ROWS - 1)
    );
    // The swizzle moves an odd column's first block row half a page cache on.
    let (block_width, _) = TexelBytes::Four.block();
    let odd = whole
        .texel_offset(TexelBytes::Four, [COLUMN_BLOCKS * block_width, 0, 0])
        .expect("within");
    let even_row = whole
        .texel_offset(TexelBytes::Four, [0, XOR_ROWS * block_height, 0])
        .expect("within");
    let column_bytes = u64::from(PAGE_CACHE_ROWS * BLOCK_ROW_BYTES);
    assert_eq!(odd, column_bytes + even_row);
}

/// What the TMU lays out no image of is refused: no texels, a shape its
/// dimension does not take, past its sizes, or more levels than its size
/// halves through.
#[test]
fn shapes_the_tmu_lays_out_none_of_are_refused() {
    let base = shape(TexelBytes::Four, ImageDimension::D2, [64, 64, 1]);
    for (refused, error) in [
        (
            Shape {
                extent: Extent3d {
                    width: 0,
                    height: 1,
                    depth: 1,
                },
                ..base
            },
            Error::Empty,
        ),
        (Shape { levels: 0, ..base }, Error::Empty),
        (Shape { layers: 0, ..base }, Error::Empty),
        (
            shape(TexelBytes::Four, ImageDimension::D1, [64, 2, 1]),
            Error::Shape,
        ),
        (
            shape(TexelBytes::Four, ImageDimension::D2, [64, 64, 2]),
            Error::Shape,
        ),
        (
            Shape {
                layers: 2,
                ..shape(TexelBytes::Four, ImageDimension::D3, [8, 8, 8])
            },
            Error::Shape,
        ),
        (
            Shape {
                multisampled: true,
                levels: 2,
                ..base
            },
            Error::Shape,
        ),
        (
            Shape {
                multisampled: true,
                ..shape(TexelBytes::Four, ImageDimension::D3, [8, 8, 8])
            },
            Error::Shape,
        ),
        (
            shape(
                TexelBytes::Four,
                ImageDimension::D2,
                [MAX_IMAGE_DIMENSION + 1, 1, 1],
            ),
            Error::TooLarge,
        ),
        (
            Shape {
                layers: MAX_LAYERS + 1,
                ..base
            },
            Error::TooLarge,
        ),
        (Shape { levels: 8, ..base }, Error::TooLarge),
    ] {
        assert_eq!(ImageLayout::new(refused), Err(error), "{refused:?}");
    }
}

/// An image larger than the GPU addresses has no layout; the largest image
/// that fits does.
#[test]
fn an_image_past_the_gpus_addresses_is_refused() {
    let largest = shape(
        TexelBytes::Sixteen,
        ImageDimension::D2,
        [MAX_IMAGE_DIMENSION, MAX_IMAGE_DIMENSION, 1],
    );
    let one = ImageLayout::new(largest).expect("one layer fits");
    let fitting = u32::try_from(DEVICE_ADDRESSES / one.layer_stride()).expect("layers");
    assert!(ImageLayout::new(Shape {
        layers: fitting,
        ..largest
    })
    .is_ok());
    assert_eq!(
        ImageLayout::new(Shape {
            layers: fitting + 1,
            ..largest
        }),
        Err(Error::TooLarge)
    );
}

/// A texel past its level, slice, level count or layer count has no place.
#[test]
fn a_texel_past_the_image_has_no_place() {
    let layout = ImageLayout::new(Shape {
        levels: 3,
        layers: 2,
        ..shape(TexelBytes::Two, ImageDimension::D2, [20, 10, 1])
    })
    .expect("laid out");
    assert!(layout.texel_offset(0, 0, [19, 9, 0]).is_some());
    let past: Vec<_> = [
        (0, 0, [20, 0, 0]),
        (0, 0, [0, 10, 0]),
        (0, 0, [0, 0, 1]),
        (1, 0, [10, 0, 0]),
        (3, 0, [0, 0, 0]),
        (0, 2, [0, 0, 0]),
    ]
    .into_iter()
    .filter_map(|(level, layer, texel)| layout.texel_offset(level, layer, texel))
    .collect();
    assert!(past.is_empty(), "{past:?}");
}
