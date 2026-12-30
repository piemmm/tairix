//! Copies and clears of images, run on the GPU as texel moves and as frames,
//! held to the software device: every format the V3D makes, every dimension,
//! every tiling a level takes, regions at offsets in levels and layers through
//! padded buffer rows from unaligned offsets, copies between formats of one size
//! and between 2D and 3D images, and depth and stencil a plane at a time.
//! Every image is read back whole after its work, and every byte of a buffer
//! copied into is compared, so one landing outside its region shows.

use alloc::format;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::Duration64;
use tairix_fuzzseed::Prng;
use tairix_gpu::{
    Allocation, AllocationDesc, Aspects, Buffer, BufferDesc, BufferImageCopy, BufferUsage,
    ClearValue, CommandBuffer, Context, ContextDesc, Device, Error, Extent3d, Format, Image,
    ImageCopy, ImageDesc, ImageDimension, ImageRange, ImageSubresource, ImageUsage, Origin3d,
};
use tairix_spirv::Component;

use super::tests::{rig, submit, Rig, DEADLINE, RAM};

/// The V3D's side of each pair.
const V3D: usize = 0;

/// What every image of a case is made for: copies alone.
const USAGE: ImageUsage = ImageUsage::TRANSFER_SRC.with(ImageUsage::TRANSFER_DST);

/// Both devices, and a context on each.
struct Pair {
    rig: Rig,
    _software: Device,
    contexts: [Context; 2],
}

/// An image on each device and the memory it lies in.
type Images = [(Allocation, Image); 2];

impl Pair {
    fn new() -> Self {
        let rig = rig();
        let software = tairix_gpu::testing::software(RAM, Arc::new(tairix_parallel::Serial), None)
            .expect("a software device");
        let contexts = [&rig.device, &software].map(|device| {
            device
                .create_context(&ContextDesc::default())
                .expect("a context")
        });
        Self {
            rig,
            _software: software,
            contexts,
        }
    }

    /// An image of `desc` on each device; `None` where the V3D makes none,
    /// which only a format whose texels the TMU holds none of is.
    fn images(&self, desc: &ImageDesc) -> Option<Images> {
        let made = self.contexts.each_ref().map(|context| {
            let needs = context.image_requirements(desc)?;
            let memory = context.allocate(&AllocationDesc {
                size: needs.size,
                memory_type: needs.memory_types.trailing_zeros(),
            })?;
            let image = context.create_image(&memory, 0, desc)?;
            Ok::<_, Error>((memory, image))
        });
        match made {
            [Ok(v3d), Ok(software)] => Some([v3d, software]),
            [Err(Error::Unsupported), Ok(_)] => {
                assert!(
                    matches!(desc.format, Format::Stencil8 | Format::Depth32FloatStencil8),
                    "{:?} refused",
                    desc.format
                );
                None
            }
            other => panic!("{desc:?}: {other:?}"),
        }
    }

    /// A buffer on each device holding `contents`.
    fn buffers(&self, contents: &[u8]) -> [(Allocation, Buffer); 2] {
        self.contexts.each_ref().map(|context| {
            let size = contents.len().max(4) as u64;
            let memory = context
                .allocate(&AllocationDesc {
                    size,
                    memory_type: 0,
                })
                .expect("memory");
            memory.write(0, contents).expect("written");
            let buffer = context
                .create_buffer(
                    &memory,
                    &BufferDesc {
                        offset: 0,
                        size,
                        usage: BufferUsage::TRANSFER_SRC.with(BufferUsage::TRANSFER_DST),
                    },
                )
                .expect("a buffer");
            (memory, buffer)
        })
    }

    /// `record` recorded and run on each device, the V3D's settled: both
    /// admit it and run it to its end.
    fn run(&mut self, record: impl Fn(usize, &mut CommandBuffer) -> Result<(), Error>) {
        for side in [V3D, 1] {
            let mut commands = self.contexts[side].command_buffer();
            record(side, &mut commands).expect("recorded");
            let fence = submit(&self.contexts[side], &commands);
            let wait = if side == V3D {
                self.rig.settle();
                Duration64::ZERO
            } else {
                DEADLINE
            };
            fence.wait(wait).expect("run to its end");
        }
    }

    /// `regions` of each image of `images` copied out on its device into a
    /// buffer of `bytes`, every byte of it then alike on both.
    fn copied_out(
        &mut self,
        images: &Images,
        (regions, bytes): (&[BufferImageCopy], usize),
        case: &str,
    ) {
        let buffers = self.buffers(&vec![0xee; bytes]);
        self.run(|side, c| c.copy_image_to_buffer(&images[side].1, &buffers[side].1, regions));
        let [v3d, software] = buffers.each_ref().map(|(memory, _)| {
            let mut out = vec![0; bytes];
            memory.read(0, &mut out).expect("read");
            out
        });
        assert_eq!(self.rig.model.breaches(), [], "{case}");
        let differs = tairix_fuzzseed::first_difference(&v3d, &software);
        assert_eq!(differs, None, "{case}: its first byte that differs");
    }

    /// Every texel of each image of `images` read back on its device, as
    /// [`whole`] lays them, alike on both.
    fn agree(&mut self, images: &Images, desc: &ImageDesc, case: &str) {
        let (regions, bytes) = whole(desc, read_plane(desc.format));
        self.copied_out(images, (&regions, bytes), &format!("{case}: {desc:?}"));
    }

    /// Each image of `images` filled with bytes drawn from `rng` through
    /// [`whole`]'s regions.
    fn fill(&mut self, images: &Images, desc: &ImageDesc, rng: &mut Prng) {
        let (regions, bytes) = whole(desc, read_plane(desc.format));
        let mut contents = vec![0; bytes];
        rng.fill(&mut contents);
        let buffers = self.buffers(&contents);
        self.run(|side, c| c.copy_buffer_to_image(&buffers[side].1, &images[side].1, &regions));
    }
}

/// A seeded generator for the case `name`.
fn rng(name: &str) -> Prng {
    Prng::new(tairix_fuzzseed::start(name, tairix_fuzzseed::FUZZ_SEED_ENV))
}

/// The plane of `format` a copy reads back: its colour, its depth, or the
/// stencil beside a depth whose bits are the device's own.
fn read_plane(format: Format) -> Aspects {
    match format.aspects() {
        Aspects::DEPTH_STENCIL if format.copy_bytes(Aspects::DEPTH).is_none() => Aspects::STENCIL,
        Aspects::DEPTH_STENCIL => Aspects::DEPTH,
        aspects => aspects,
    }
}

/// Regions copying plane `aspect` of every level and layer of an image of
/// `desc` tightly packed, each level from a whole word, as a depth's or
/// stencil's start must be, and the bytes they span.
fn whole(desc: &ImageDesc, aspect: Aspects) -> (Vec<BufferImageCopy>, usize) {
    let texel = desc.format.copy_bytes(aspect).expect("a plane");
    let mut offset = 0;
    let mut regions = Vec::new();
    for level in 0..desc.mip_levels {
        let extent = desc.level_extent(level);
        regions.push(BufferImageCopy {
            buffer_offset: offset,
            bytes_per_row: extent.width * texel,
            rows_per_image: extent.height,
            image: ImageSubresource {
                aspect,
                level,
                base_layer: 0,
                layers: desc.array_layers,
            },
            origin: Origin3d::default(),
            extent,
        });
        offset += u64::from(extent.width * extent.height * extent.depth * desc.array_layers)
            * u64::from(texel);
        offset = offset.next_multiple_of(4);
    }
    (regions, usize::try_from(offset).expect("small"))
}

/// An image of `format`, `dimension` and `extent`, of `levels` and `layers`.
const fn image_desc(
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
        usage: USAGE,
    }
}

/// A value of the kind `format` holds, past what its channels hold.
fn clear_value(format: Format) -> ClearValue {
    if format.aspects() != Aspects::COLOR {
        return ClearValue::DepthStencil {
            depth: 0.3,
            stencil: 0xa5,
        };
    }
    match format.component() {
        Component::Float => ClearValue::Float([0.214_041_14, -0.75, 1.5, 0.5]),
        Component::Sint => ClearValue::Sint([-70_000, 129, -1, i32::MIN]),
        Component::Uint => ClearValue::Uint([70_000, 300, 1, u32::MAX]),
    }
}

/// A colour format other than `format` whose texels take as many bytes.
fn twin(format: Format) -> Format {
    Format::ALL
        .into_iter()
        .find(|&other| {
            other != format
                && other.aspects() == Aspects::COLOR
                && other.copy_bytes(Aspects::COLOR) == format.copy_bytes(Aspects::COLOR)
        })
        .unwrap_or(format)
}

/// Every format the V3D makes, an image of each: filled, a region uploaded
/// at an offset through padded rows, a level of its layers cleared, and a
/// region copied into an image of another format of its texels' size — each
/// held to the software device texel for texel.
#[test]
fn every_format_s_copies_and_clears_land_as_on_the_software_device() {
    let mut pair = Pair::new();
    let mut rng = rng("every_format_s_copies_and_clears");
    for format in Format::ALL {
        let desc = image_desc(format, ImageDimension::D2, [7, 5, 1], (2, 3));
        let Some(image) = pair.images(&desc) else {
            continue;
        };
        pair.fill(&image, &desc, &mut rng);
        let plane = read_plane(format);
        let texel = format.copy_bytes(plane).expect("a plane");
        let mut contents = vec![0; (texel * 48 * 3) as usize];
        rng.fill(&mut contents);
        let staged = pair.buffers(&contents);
        let region = BufferImageCopy {
            // Whole words, as a depth's or stencil's start is, and off a line.
            buffer_offset: u64::from(texel) * 4,
            bytes_per_row: texel * 7,
            rows_per_image: 5,
            image: ImageSubresource {
                aspect: plane,
                level: 0,
                base_layer: 1,
                layers: 2,
            },
            origin: Origin3d { x: 2, y: 1, z: 0 },
            extent: Extent3d {
                width: 4,
                height: 3,
                depth: 1,
            },
        };
        let range = ImageRange {
            aspects: format.aspects(),
            base_level: 1,
            levels: 1,
            base_layer: 0,
            layers: 2,
        };
        let value = clear_value(format);
        pair.run(|side, c| {
            c.copy_buffer_to_image(&staged[side].1, &image[side].1, &[region])?;
            c.clear_image(&image[side].1, value, &[range])
        });
        pair.agree(&image, &desc, "uploaded and cleared");
        if format.aspects() != Aspects::COLOR {
            continue;
        }
        let other = image_desc(twin(format), ImageDimension::D2, [7, 5, 1], (2, 3));
        let into = pair.images(&other).expect("its twin");
        pair.fill(&into, &other, &mut rng);
        let copy = ImageCopy {
            src: ImageSubresource {
                aspect: Aspects::COLOR,
                level: 0,
                base_layer: 0,
                layers: 2,
            },
            src_origin: Origin3d { x: 1, y: 0, z: 0 },
            dst: ImageSubresource {
                aspect: Aspects::COLOR,
                level: 0,
                base_layer: 1,
                layers: 2,
            },
            dst_origin: Origin3d { x: 0, y: 2, z: 0 },
            extent: Extent3d {
                width: 5,
                height: 3,
                depth: 1,
            },
        };
        pair.run(|side, c| c.copy_image(&image[side].1, &into[side].1, &[copy]));
        pair.agree(&into, &other, "copied into its twin");
    }
}

/// A texel buffer ending mid-word is reached to its last texel alone: an
/// 8-bit image of 105 texels, filled from and read back into buffers of as
/// many bytes, each texel cleared in its level and layers, with no access
/// past the last byte its memory holds.
#[test]
fn a_buffer_ending_mid_word_is_reached_to_its_last_texel_alone() {
    let mut pair = Pair::new();
    let mut rng = rng("a_buffer_ending_mid_word");
    for (levels, layers) in [(1, 3), (2, 1), (2, 3)] {
        let desc = image_desc(
            Format::R8Unorm,
            ImageDimension::D2,
            [7, 5, 1],
            (levels, layers),
        );
        let image = pair.images(&desc).expect("made");
        pair.fill(&image, &desc, &mut rng);
        pair.agree(&image, &desc, "filled");
        let range = ImageRange {
            aspects: Aspects::COLOR,
            base_level: levels - 1,
            levels: 1,
            base_layer: 0,
            layers,
        };
        pair.run(|side, c| c.clear_image(&image[side].1, ClearValue::Float([0.5; 4]), &[range]));
        pair.agree(&image, &desc, "cleared");
    }
}

/// A number in `low..=high` drawn from `rng`.
fn between(rng: &mut Prng, low: u32, high: u32) -> u32 {
    low + u32::try_from(rng.below((high - low + 1) as usize)).expect("small")
}

/// A start and a length within `length` drawn from `rng`.
fn span(rng: &mut Prng, length: u32) -> (u32, u32) {
    let start = between(rng, 0, length - 1);
    (start, between(rng, 1, length - start))
}

/// The levels a full chain of an image of `dimension` and `extent` takes.
fn full_chain(dimension: ImageDimension, [width, height, depth]: [u32; 3]) -> u32 {
    let largest = match dimension {
        ImageDimension::D1 => width,
        ImageDimension::D2 => width.max(height),
        ImageDimension::D3 => width.max(height).max(depth),
    };
    u32::BITS - largest.leading_zeros()
}

/// A region of plane `aspect` of an image of `desc` drawn from `rng`, at a
/// buffer offset off a line through padded rows, and the bytes its buffer
/// side spans.
fn random_region(rng: &mut Prng, desc: &ImageDesc, aspect: Aspects) -> (BufferImageCopy, usize) {
    let texel = desc.format.copy_bytes(aspect).expect("a plane");
    let level = between(rng, 0, desc.mip_levels - 1);
    let size = desc.level_extent(level);
    let (x, width) = span(rng, size.width);
    let (y, height) = span(rng, size.height);
    let (z, depth) = span(rng, size.depth);
    let (base_layer, layers) = span(rng, desc.array_layers);
    let bytes_per_row = texel * (width + between(rng, 0, 3));
    let rows_per_image = height + between(rng, 0, 2);
    let buffer_offset = u64::from(4 * texel * between(rng, 0, 3));
    let slices = u64::from(depth * layers);
    let bytes = buffer_offset
        + (slices - 1) * u64::from(rows_per_image * bytes_per_row)
        + u64::from((height - 1) * bytes_per_row + width * texel);
    (
        BufferImageCopy {
            buffer_offset,
            bytes_per_row,
            rows_per_image,
            image: ImageSubresource {
                aspect,
                level,
                base_layer,
                layers,
            },
            origin: Origin3d { x, y, z },
            extent: Extent3d {
                width,
                height,
                depth,
            },
        },
        usize::try_from(bytes).expect("small"),
    )
}

/// A copy between two regions of an image of `desc` drawn from `rng`, of
/// plane `aspect`, reading nowhere it writes: from one level to another, or
/// between layers of one level that do not meet; `None` for an image of one
/// level and layer.
fn copy_within(rng: &mut Prng, desc: &ImageDesc, aspect: Aspects) -> Option<ImageCopy> {
    let (levels, layers) = (desc.mip_levels, desc.array_layers);
    let same_level = layers >= 2 && (levels < 2 || rng.below(2) == 0);
    let (from, to) = if same_level {
        let level = between(rng, 0, levels - 1);
        (level, level)
    } else if levels >= 2 {
        let from = between(rng, 0, levels - 1);
        (from, (from + between(rng, 1, levels - 1)) % levels)
    } else {
        return None;
    };
    let (a, b) = (desc.level_extent(from), desc.level_extent(to));
    let mut place = |a: u32, b: u32| {
        let length = between(rng, 1, a.min(b));
        (
            between(rng, 0, a - length),
            between(rng, 0, b - length),
            length,
        )
    };
    let (src_x, dst_x, width) = place(a.width, b.width);
    let (src_y, dst_y, height) = place(a.height, b.height);
    let (src_z, dst_z, depth) = place(a.depth, b.depth);
    let (src_layer, dst_layer, count) = if same_level {
        let count = between(rng, 1, layers / 2);
        let src = between(rng, 0, layers - 2 * count);
        (src, between(rng, src + count, layers - count), count)
    } else {
        let count = between(rng, 1, layers);
        (
            between(rng, 0, layers - count),
            between(rng, 0, layers - count),
            count,
        )
    };
    let sub = |level, base_layer| ImageSubresource {
        aspect,
        level,
        base_layer,
        layers: count,
    };
    Some(ImageCopy {
        src: sub(from, src_layer),
        src_origin: Origin3d {
            x: src_x,
            y: src_y,
            z: src_z,
        },
        dst: sub(to, dst_layer),
        dst_origin: Origin3d {
            x: dst_x,
            y: dst_y,
            z: dst_z,
        },
        extent: Extent3d {
            width,
            height,
            depth,
        },
    })
}

/// Every tiling a level takes — a line of utiles, UB-linear one and two
/// blocks wide, UIF and UIF swizzled every other column — in full chains of
/// 2D layers, 1D layers and 3D slices, for a texel of each size: filled,
/// random regions uploaded through padded rows from offsets off a line, a
/// random range cleared and regions copied between levels and layers, each
/// image read back whole, and random regions of it through such rows.
#[test]
fn every_layout_s_copies_and_clears_land_as_on_the_software_device() {
    use ImageDimension::{D1, D2, D3};
    let mut pair = Pair::new();
    let mut rng = rng("every_layout_s_copies_and_clears");
    let formats = [
        Format::R8Uint,
        Format::Rg8Unorm,
        Format::Rgba8Unorm,
        Format::Rgba16Float,
        Format::Rgba32Uint,
    ];
    let shapes = [
        (D2, [3, 70, 1], 2),
        (D2, [70, 3, 1], 2),
        (D2, [16, 12, 1], 2),
        (D2, [72, 72, 1], 2),
        (D2, [64, 512, 1], 1),
        (D1, [100, 1, 1], 3),
        (D3, [9, 10, 5], 1),
    ];
    for format in formats {
        for (dimension, extent, layers) in shapes {
            let levels = full_chain(dimension, extent);
            let desc = image_desc(format, dimension, extent, (levels, layers));
            let image = pair.images(&desc).expect("made");
            pair.fill(&image, &desc, &mut rng);
            let uploads: Vec<_> = (0..3)
                .map(|_| {
                    let (region, bytes) = random_region(&mut rng, &desc, Aspects::COLOR);
                    let mut contents = vec![0; bytes];
                    rng.fill(&mut contents);
                    (region, pair.buffers(&contents))
                })
                .collect();
            let (base_level, levels_cleared) = span(&mut rng, levels);
            let (base_layer, layers_cleared) = span(&mut rng, layers);
            let range = ImageRange {
                aspects: Aspects::COLOR,
                base_level,
                levels: levels_cleared,
                base_layer,
                layers: layers_cleared,
            };
            let copies: Vec<_> = (0..2)
                .filter_map(|_| copy_within(&mut rng, &desc, Aspects::COLOR))
                .collect();
            let value = clear_value(format);
            pair.run(|side, c| {
                for (region, buffers) in &uploads {
                    c.copy_buffer_to_image(&buffers[side].1, &image[side].1, &[*region])?;
                }
                c.clear_image(&image[side].1, value, &[range])?;
                for copy in &copies {
                    c.copy_image(&image[side].1, &image[side].1, &[*copy])?;
                }
                Ok(())
            });
            pair.agree(&image, &desc, "uploaded, cleared and copied within");
            for _ in 0..3 {
                let (region, bytes) = random_region(&mut rng, &desc, Aspects::COLOR);
                pair.copied_out(
                    &image,
                    (&[region], bytes),
                    &format!("{region:?} of {desc:?}"),
                );
            }
        }
    }
}

/// A region of an image copied: its level and layers, and where it starts and
/// ends in each.
type Part = (u32, [u32; 2], [u32; 3], [u32; 3]);

/// All three layers of an image of 200 by 140 pixels, and of its second level.
const ALL: Part = (0, [0, 3], [0; 3], [200, 140, 1]);
const SMALLER: Part = (1, [0, 3], [0; 3], [100, 70, 1]);

/// `parts` of plane `aspect` of an image of `desc`, one after another in a
/// buffer, the rows and layers of each spaced past what they hold, and the bytes
/// they span.
fn spaced(desc: &ImageDesc, aspect: Aspects, parts: &[Part]) -> (Vec<BufferImageCopy>, usize) {
    let texel = desc.format.copy_bytes(aspect).expect("a plane");
    let mut end = 0;
    let regions = parts
        .iter()
        .map(
            |&(level, [base_layer, layers], [x, y, z], [right, bottom, back])| {
                let extent = Extent3d {
                    width: right - x,
                    height: bottom - y,
                    depth: back - z,
                };
                let buffer_offset = end + u64::from(texel) * 4;
                let bytes_per_row = texel * (extent.width + 3);
                let rows_per_image = extent.height + 2;
                let images = u64::from(layers * extent.depth);
                end = buffer_offset + images * u64::from(rows_per_image) * u64::from(bytes_per_row);
                BufferImageCopy {
                    buffer_offset,
                    bytes_per_row,
                    rows_per_image,
                    image: ImageSubresource {
                        aspect,
                        level,
                        base_layer,
                        layers,
                    },
                    origin: Origin3d { x, y, z },
                    extent,
                }
            },
        )
        .collect();
    (regions, usize::try_from(end).expect("small"))
}

/// A region tiles hold whole is copied out by a frame for each of its layers and
/// any other by compute jobs, whichever one copy names first, and each lands its
/// texels alone.
#[test]
fn a_region_is_copied_out_by_frames_where_tiles_hold_it_whole() {
    use ImageDimension::{D1, D2, D3};
    const COLOR: Aspects = Aspects::COLOR;
    // A tile of words is 64 pixels across and down, of four of them half that,
    // and of two of them half as many down alone.
    const INNER: Part = (0, [1, 2], [64, 64, 0], [164, 100, 1]);
    const CORNER: Part = (1, [2, 1], [0; 3], [33, 7, 1]);
    const ACROSS: Part = (0, [0, 2], [1, 0, 0], [200, 140, 1]);
    const DOWN: Part = (0, [0, 1], [0, 32, 0], [200, 140, 1]);
    let mut pair = Pair::new();
    let mut rng = rng("a_region_is_copied_out_by_frames");
    let flat = |format| image_desc(format, D2, [200, 140, 1], (2, 3));
    let volume = image_desc(Format::Rgba8Unorm, D3, [70, 40, 4], (1, 1));
    let row = image_desc(Format::Rgba8Unorm, D1, [200, 1, 1], (1, 2));
    let cases: [(ImageDesc, Aspects, &[Part], u32, bool); 14] = [
        (flat(Format::Rgba8Unorm), COLOR, &[ALL], 3, false),
        (flat(Format::Rgba8Unorm), COLOR, &[INNER, CORNER], 3, false),
        (flat(Format::Rgba8Unorm), COLOR, &[ACROSS], 0, true),
        (flat(Format::Rgba8Unorm), COLOR, &[DOWN], 0, true),
        (
            flat(Format::Rgba8Unorm),
            COLOR,
            &[CORNER, DOWN, INNER],
            3,
            true,
        ),
        (flat(Format::Rgba8Unorm), COLOR, &[ACROSS, CORNER], 1, true),
        (flat(Format::R8Uint), COLOR, &[ALL, INNER], 5, false),
        (flat(Format::Rg8Unorm), COLOR, &[ALL, DOWN], 3, true),
        (flat(Format::Rgba16Float), COLOR, &[ALL, DOWN], 4, false),
        (flat(Format::Rgba32Uint), COLOR, &[INNER, DOWN], 3, false),
        (flat(Format::Depth32Float), Aspects::DEPTH, &[ALL], 3, false),
        (
            flat(Format::Depth24PlusStencil8),
            Aspects::STENCIL,
            &[ALL],
            0,
            true,
        ),
        (volume, COLOR, &[(0, [0, 1], [0; 3], [70, 40, 4])], 0, true),
        (row, COLOR, &[(0, [0, 2], [0; 3], [200, 1, 1])], 0, true),
    ];
    for (desc, aspect, parts, frames, moves) in cases {
        let case = format!("{:?} {:?}: {parts:?}", desc.dimension, desc.format);
        let images = pair.images(&desc).expect("made");
        pair.fill(&images, &desc, &mut rng);
        let (regions, bytes) = spaced(&desc, aspect, parts);
        let before = pair.rig.model.counts();
        pair.copied_out(&images, (&regions, bytes), &case);
        let after = pair.rig.model.counts();
        assert_eq!(after.frames - before.frames, frames, "{case}");
        assert_eq!(after.dispatches > before.dispatches, moves, "{case}");
    }
}

/// What a case does to an image, part by part.
#[derive(Copy, Clone, Debug)]
enum Moved<'a> {
    /// Copies each in from a buffer's rows.
    In(&'a [Part]),
    /// Copies each across from the same levels and layers of another image, so far
    /// right of and below where it lands.
    Across(&'a [Part], [u32; 2]),
    /// Clears these planes of these levels, each a first and a count, of these layers.
    Cleared(Aspects, [u32; 2], [u32; 2]),
}

/// The copy of `part` of plane `aspect` of one image from `by` right of and below it
/// in another.
const fn across(aspect: Aspects, part: &Part, by: [u32; 2]) -> ImageCopy {
    let &(level, [base_layer, layers], [x, y, z], [right, bottom, back]) = part;
    let image = ImageSubresource {
        aspect,
        level,
        base_layer,
        layers,
    };
    ImageCopy {
        src: image,
        src_origin: Origin3d {
            x: x + by[0],
            y: y + by[1],
            z,
        },
        dst: image,
        dst_origin: Origin3d { x, y, z },
        extent: Extent3d {
            width: right - x,
            height: bottom - y,
            depth: back - z,
        },
    }
}

impl Moved<'_> {
    /// Record it into `into`, an image of `desc`, from the like `from` and from
    /// `staged`.
    fn record(
        self,
        commands: &mut CommandBuffer,
        desc: &ImageDesc,
        (into, from, staged): (&Image, &Image, &Buffer),
    ) -> Result<(), Error> {
        let aspect = read_plane(desc.format);
        match self {
            Self::In(parts) => {
                commands.copy_buffer_to_image(staged, into, &spaced(desc, aspect, parts).0)
            }
            Self::Across(parts, by) => {
                let regions: Vec<_> = parts.iter().map(|part| across(aspect, part, by)).collect();
                commands.copy_image(from, into, &regions)
            }
            Self::Cleared(aspects, [base_level, levels], [base_layer, layers]) => {
                let range = ImageRange {
                    aspects,
                    base_level,
                    levels,
                    base_layer,
                    layers,
                };
                commands.clear_image(into, clear_value(desc.format), &[range])
            }
        }
    }

    /// The bytes its copies in are read from, as [`spaced`] lays them.
    fn staged(self, desc: &ImageDesc) -> usize {
        match self {
            Self::In(parts) => spaced(desc, read_plane(desc.format), parts).1,
            Self::Across(..) | Self::Cleared(..) => 0,
        }
    }
}

/// A picture is copied in or across, or cleared, by a frame for each layer of what
/// tiles hold whole, up to an edge of what it lands in, and by compute jobs for the
/// rest, and each lands its texels alone.
#[test]
fn a_picture_is_moved_into_by_frames_where_tiles_hold_it_whole() {
    use ImageDimension::{D1, D2, D3};
    use Moved::{Across, Cleared, In};
    const COLOR: Aspects = Aspects::COLOR;
    // To the image's far corner, to the edges of tiles of words, and short of either.
    const CORNER: Part = (0, [1, 2], [64, 64, 0], [200, 140, 1]);
    const TILES: Part = (0, [0, 1], [0; 3], [128, 64, 1]);
    const SHORT: Part = (0, [0, 1], [64, 64, 0], [164, 100, 1]);
    // To the edges of tiles of four words, and of no larger's.
    const SMALL_TILES: Part = (0, [0, 1], [32, 32, 0], [96, 96, 1]);
    const HERE: [u32; 2] = [0; 2];
    const VOLUME: [Part; 1] = [(0, [0, 1], [0; 3], [70, 40, 4])];
    const ROW: [Part; 1] = [(0, [0, 2], [0; 3], [200, 1, 1])];
    let mut pair = Pair::new();
    let mut rng = rng("a_picture_is_moved_into_by_frames");
    let flat = |format| image_desc(format, D2, [200, 140, 1], (2, 3));
    let words = flat(Format::Rgba8Unorm);
    let larger = flat(Format::Rgba32Uint);
    let both = flat(Format::Depth24PlusStencil8);
    // Whose third level lies in far more rows than it has.
    let tall = image_desc(Format::Rgba8Unorm, D2, [70, 1200, 1], (3, 1));
    let volume = image_desc(Format::Rgba8Unorm, D3, [70, 40, 4], (1, 1));
    let row = image_desc(Format::Rgba8Unorm, D1, [200, 1, 1], (1, 2));
    let cases = [
        (words, In(&[ALL]), 3, false),
        (words, In(&[SMALLER, CORNER, TILES]), 6, false),
        (words, In(&[SHORT]), 0, true),
        (words, In(&[SHORT, SMALLER]), 3, true),
        (words, In(&[SMALL_TILES]), 0, true),
        (larger, In(&[SMALL_TILES]), 1, false),
        (flat(Format::R8Uint), In(&[ALL, SMALLER]), 6, false),
        (flat(Format::Depth32Float), In(&[CORNER]), 2, false),
        (both, In(&[ALL]), 0, true),
        (volume, In(&VOLUME), 0, true),
        (row, In(&ROW), 0, true),
        (words, Across(&[ALL, SMALLER], HERE), 6, false),
        (words, Across(&[TILES], [64, 0]), 0, true),
        (words, Across(&[TILES], [0, 64]), 0, true),
        (words, Across(&[SHORT, CORNER], HERE), 2, true),
        (larger, Across(&[SMALL_TILES], HERE), 1, false),
        (flat(Format::Depth32Float), Across(&[ALL], HERE), 3, false),
        (both, Across(&[ALL], HERE), 0, true),
        (volume, Across(&VOLUME, HERE), 0, true),
        (words, Cleared(COLOR, [0, 2], [0, 3]), 6, false),
        (tall, Cleared(COLOR, [0, 3], [0, 1]), 3, false),
        (larger, Cleared(COLOR, [1, 1], [1, 2]), 2, false),
        (
            both,
            Cleared(Aspects::DEPTH_STENCIL, [0, 2], [2, 1]),
            2,
            false,
        ),
        (both, Cleared(Aspects::STENCIL, [0, 1], [0, 1]), 0, true),
        (volume, Cleared(COLOR, [0, 1], [0, 1]), 0, true),
        (row, Cleared(COLOR, [0, 1], [0, 2]), 0, true),
    ];
    for (desc, moved, frames, dispatched) in cases {
        let case = format!("{:?} {:?}: {moved:?}", desc.dimension, desc.format);
        let [into, from] = [(); 2].map(|()| {
            let images = pair.images(&desc).expect("made");
            pair.fill(&images, &desc, &mut rng);
            images
        });
        let mut contents = vec![0; moved.staged(&desc)];
        rng.fill(&mut contents);
        let staged = pair.buffers(&contents);
        let before = pair.rig.model.counts();
        pair.run(|side, commands| {
            let given = (&into[side].1, &from[side].1, &staged[side].1);
            moved.record(commands, &desc, given)
        });
        let after = pair.rig.model.counts();
        assert_eq!(after.frames - before.frames, frames, "{case}");
        assert_eq!(after.dispatches > before.dispatches, dispatched, "{case}");
        pair.agree(&into, &desc, &case);
    }
}

/// Whatever moves a picture, the frame that moves another next is binned while its
/// own is rendered.
#[test]
fn pictures_moved_one_after_another_are_begun_beside_each_other() {
    use crate::gpu_model::Knobs;
    const WHOLE: Part = (0, [0, 1], [0; 3], [200, 140, 1]);
    let mut pair = Pair::new();
    let desc = image_desc(
        Format::Rgba8Unorm,
        ImageDimension::D2,
        [200, 140, 1],
        (1, 1),
    );
    let [first, second] = [(); 2].map(|()| pair.images(&desc).expect("made"));
    let (regions, bytes) = spaced(&desc, Aspects::COLOR, &[WHOLE]);
    let rows = pair.buffers(&vec![0; bytes]);
    let range = ImageRange {
        aspects: Aspects::COLOR,
        base_level: 0,
        levels: 1,
        base_layer: 0,
        layers: 1,
    };
    pair.rig.model.set(Knobs {
        late: true,
        ..Knobs::default()
    });
    pair.run(|side, c| {
        let [first, second] = [&first, &second].map(|images| &images[side].1);
        c.clear_image(first, clear_value(desc.format), &[range])?;
        c.copy_image(first, second, &[across(Aspects::COLOR, &WHOLE, [0; 2])])?;
        c.copy_image_to_buffer(second, &rows[side].1, &regions)?;
        c.copy_buffer_to_image(&rows[side].1, first, &regions)?;
        c.clear_image(second, ClearValue::Float([1.0; 4]), &[range])
    });
    let counts = pair.rig.model.counts();
    assert_eq!((counts.frames, counts.beside), (5, 4));
    pair.agree(&first, &desc, "cleared, copied out and back in");
    pair.agree(&second, &desc, "copied into and cleared");
}

/// What records a move into, out of or between two images and a buffer.
type Move<'a> = &'a dyn Fn(&mut CommandBuffer, [&Image; 2], &Buffer) -> Result<(), Error>;

/// What the frames moving a picture lie in is charged as their command is submitted,
/// whichever of its parts takes most, so running them is charged no more.
#[test]
fn what_moves_a_picture_is_charged_as_it_is_submitted() {
    // The first's tiles take pages fewer than the second's.
    const PARTS: [Part; 2] = [
        (1, [0, 1], [0; 3], [500, 350, 1]),
        (0, [0, 1], [0; 3], [1000, 700, 1]),
    ];
    let desc = image_desc(
        Format::Rgba8Unorm,
        ImageDimension::D2,
        [1000, 700, 1],
        (2, 1),
    );
    let range = |base_level| ImageRange {
        aspects: Aspects::COLOR,
        base_level,
        levels: 1,
        base_layer: 0,
        layers: 1,
    };
    let regions = &spaced(&desc, Aspects::COLOR, &PARTS).0;
    let value = clear_value(desc.format);
    let moves: [(&str, Move<'_>); 4] = [
        ("out", &|c, [image, _], rows| {
            c.copy_image_to_buffer(image, rows, regions)
        }),
        ("in", &|c, [image, _], rows| {
            c.copy_buffer_to_image(rows, image, regions)
        }),
        ("across", &|c, [image, other], _| {
            let copies = PARTS.map(|part| across(Aspects::COLOR, &part, [0; 2]));
            c.copy_image(other, image, &copies)
        }),
        ("cleared", &|c, [image, _], _| {
            c.clear_image(image, value, &[range(1), range(0)])
        }),
    ];
    for (what, record) in moves {
        let mut pair = Pair::new();
        let [image, other] = [(); 2].map(|()| pair.images(&desc).expect("made"));
        let rows = pair.buffers(&vec![0; spaced(&desc, Aspects::COLOR, &PARTS).1]);
        let context = &pair.contexts[V3D];
        let mut commands = context.command_buffer();
        record(&mut commands, [&image[V3D].1, &other[V3D].1], &rows[V3D].1).expect("recorded");
        let before = context.memory_used().total();
        let fence = submit(context, &commands);
        let queued = context.memory_used().total();
        pair.rig.settle();
        fence.wait(Duration64::ZERO).expect("moved");
        assert_eq!(pair.rig.model.counts().frames, 2, "{what}");
        let kept = context.memory_used().total();
        assert!(
            before < kept && kept <= queued,
            "{what}: {before}, {queued}, {kept}"
        );
    }
}

/// The V3D's own texels of `desc`'s first level, by their layer and place, each
/// sample of one a texel, read from the memory its image of `images` lies in as the
/// layout places them.
fn v3d_words(images: &Images, desc: &ImageDesc) -> impl Fn(u32, [u32; 2]) -> u32 {
    let shape = crate::layout::Shape {
        texel: crate::texture::texel_bytes(desc.format).expect("a texel"),
        dimension: desc.dimension,
        extent: desc.extent,
        levels: desc.mip_levels,
        layers: desc.array_layers,
        multisampled: desc.samples > 1,
    };
    let layout = crate::layout::ImageLayout::new(shape).expect("laid out");
    let mut held = vec![0; usize::try_from(layout.size()).expect("small")];
    images[V3D]
        .0
        .read(0, &mut held)
        .expect("host-visible memory");
    move |layer, [x, y]| {
        let at = layout.texel_offset(0, layer, [x, y, 0]).expect("within");
        let word = held[usize::try_from(at).expect("small")..]
            .first_chunk()
            .expect("a word");
        u32::from_le_bytes(*word)
    }
}

/// Every sample of an image of four is copied across and cleared, by a frame for
/// each layer of all of it and by compute jobs for a part.
#[test]
fn every_sample_of_an_image_of_four_moves() {
    const FORMAT: Format = Format::Rgba8Unorm;
    const EXTENT: [u32; 2] = [100, 70];
    const PART: Part = (0, [0, 2], [8, 8, 0], [40, 30, 1]);
    let mut pair = Pair::new();
    let mut rng = rng("every_sample_of_an_image_of_four_moves");
    let desc = ImageDesc {
        samples: 4,
        // An image of four samples is one to render to.
        usage: USAGE.with(ImageUsage::COLOR_ATTACHMENT),
        ..image_desc(
            FORMAT,
            ImageDimension::D2,
            [EXTENT[0], EXTENT[1], 1],
            (1, 2),
        )
    };
    let [image, other] = [(); 2].map(|()| {
        let images = pair.images(&desc).expect("made");
        let mut held = vec![0; usize::try_from(images[V3D].0.size()).expect("small")];
        rng.fill(&mut held);
        images[V3D].0.write(0, &held).expect("host-visible memory");
        images
    });
    let whole = (0, [0, 2], [0; 3], [EXTENT[0], EXTENT[1], 1]);
    let source = v3d_words(&other, &desc);
    let texels = || {
        (0..2).flat_map(|layer| {
            let rows = (0..2 * EXTENT[1]).map(move |y| (layer, y));
            rows.flat_map(|(layer, y)| (0..2 * EXTENT[0]).map(move |x| (layer, [x, y])))
        })
    };
    for (part, frames) in [(PART, 0), (whole, 2)] {
        let was = v3d_words(&image, &desc);
        let before = pair.rig.model.counts().frames;
        let copy = across(Aspects::COLOR, &part, [0; 2]);
        pair.run(|side, c| c.copy_image(&other[side].1, &image[side].1, &[copy]));
        assert_eq!(pair.rig.model.counts().frames - before, frames);
        let (_, _, from, to) = part;
        let is = v3d_words(&image, &desc);
        for (layer, at) in texels() {
            let moved = (0..2).all(|axis| (2 * from[axis]..2 * to[axis]).contains(&at[axis]));
            let held = if moved { &source } else { &was };
            assert_eq!(
                is(layer, at),
                held(layer, at),
                "{layer}, {at:?} of {part:?}"
            );
        }
    }
    let range = ImageRange {
        aspects: Aspects::COLOR,
        base_level: 0,
        levels: 1,
        base_layer: 1,
        layers: 1,
    };
    let (was, before) = (v3d_words(&image, &desc), pair.rig.model.counts().frames);
    let value = ClearValue::Float([1.0, 0.0, 0.0, 1.0]);
    pair.run(|side, c| c.clear_image(&image[side].1, value, &[range]));
    assert_eq!(pair.rig.model.counts().frames - before, 1);
    let is = v3d_words(&image, &desc);
    for (layer, at) in texels() {
        let held = if layer == 1 {
            0xff00_00ff
        } else {
            was(layer, at)
        };
        assert_eq!(is(layer, at), held, "{layer}, {at:?} cleared");
    }
    assert_eq!(pair.rig.model.breaches(), []);
}

/// Depth and stencil move a plane at a time, the other kept: a stencil
/// uploaded and copied between images beside the depth, and a depth and a
/// stencil each cleared alone — the stencil held to the software device, and
/// the V3D's own texels holding each plane as written and the other as it
/// was.
#[test]
fn depth_and_stencil_move_a_plane_at_a_time_keeping_the_other() {
    use crate::texture::{depth24, DEPTH24_SHIFT};
    let mut pair = Pair::new();
    let mut rng = rng("depth_and_stencil_move_a_plane_at_a_time");
    let desc = image_desc(
        Format::Depth24PlusStencil8,
        ImageDimension::D2,
        [6, 5, 1],
        (2, 2),
    );
    let [image, other] = [0, 1].map(|_| pair.images(&desc).expect("made"));
    let whole = |depth, stencil| {
        let range = ImageRange {
            aspects: Aspects::DEPTH_STENCIL,
            base_level: 0,
            levels: 2,
            base_layer: 0,
            layers: 2,
        };
        (range, ClearValue::DepthStencil { depth, stencil })
    };
    let alone = |aspects, layer| ImageRange {
        aspects,
        base_level: 0,
        levels: 1,
        base_layer: layer,
        layers: 1,
    };
    let (first, second) = (whole(0.25, 0x11), whole(0.5, 0x22));
    pair.run(|side, c| {
        c.clear_image(&image[side].1, first.1, &[first.0])?;
        c.clear_image(&other[side].1, second.1, &[second.0])
    });
    pair.fill(&image, &desc, &mut rng);
    let stencil = |layer| ImageSubresource {
        aspect: Aspects::STENCIL,
        level: 0,
        base_layer: layer,
        layers: 1,
    };
    let copy = ImageCopy {
        src: stencil(0),
        src_origin: Origin3d { x: 1, y: 1, z: 0 },
        dst: stencil(1),
        dst_origin: Origin3d { x: 0, y: 2, z: 0 },
        extent: Extent3d {
            width: 4,
            height: 3,
            depth: 1,
        },
    };
    let depth = ClearValue::DepthStencil {
        depth: 0.75,
        stencil: 0x3c,
    };
    pair.run(|side, c| {
        c.copy_image(&image[side].1, &other[side].1, &[copy])?;
        c.clear_image(&image[side].1, depth, &[alone(Aspects::DEPTH, 0)])?;
        c.clear_image(&image[side].1, depth, &[alone(Aspects::STENCIL, 1)])
    });
    pair.agree(&image, &desc, "cleared a plane at a time");
    pair.agree(&other, &desc, "a stencil copied beside a depth");
    // The stencils are held to the software device above; the depths are
    // the V3D's own bits.
    let depth = |images: &Images, layer, at| {
        v3d_words(images, &desc)(layer, at) >> DEPTH24_SHIFT << DEPTH24_SHIFT
    };
    assert_eq!(depth(&image, 0, [3, 2]), depth24(0.75), "the depth cleared");
    assert_eq!(
        v3d_words(&image, &desc)(1, [3, 2]),
        depth24(0.25) | 0x3c,
        "the stencil cleared, the depth kept"
    );
    assert_eq!(
        depth(&other, 1, [0, 2]),
        depth24(0.5),
        "the depth kept beside the stencil copied in"
    );
}

/// Regions copy between a 2D image's layers and a 3D image's slices, and
/// between 1D images of two formats of one size, as on the software device.
#[test]
fn copies_between_2d_layers_3d_slices_and_1d_rows_land_as_on_the_software_device() {
    use ImageDimension::{D1, D2, D3};
    let mut pair = Pair::new();
    let mut rng = rng("copies_between_2d_layers_3d_slices_and_1d_rows");
    let planes = image_desc(Format::Rgba8Unorm, D2, [8, 6, 1], (2, 3));
    let volume = image_desc(Format::R32Float, D3, [8, 6, 4], (2, 1));
    let [layers, slices] = [planes, volume].map(|desc| {
        let image = pair.images(&desc).expect("made");
        pair.fill(&image, &desc, &mut rng);
        image
    });
    let sub = |level, base_layer| ImageSubresource {
        aspect: Aspects::COLOR,
        level,
        base_layer,
        layers: 1,
    };
    let into_slice = ImageCopy {
        src: sub(0, 1),
        src_origin: Origin3d { x: 1, y: 2, z: 0 },
        dst: sub(0, 0),
        dst_origin: Origin3d { x: 3, y: 0, z: 2 },
        extent: Extent3d {
            width: 5,
            height: 4,
            depth: 1,
        },
    };
    let into_layer = ImageCopy {
        src: sub(1, 0),
        src_origin: Origin3d { x: 0, y: 1, z: 1 },
        dst: sub(1, 2),
        dst_origin: Origin3d { x: 1, y: 0, z: 0 },
        extent: Extent3d {
            width: 3,
            height: 2,
            depth: 1,
        },
    };
    pair.run(|side, c| {
        c.copy_image(&layers[side].1, &slices[side].1, &[into_slice])?;
        c.copy_image(&slices[side].1, &layers[side].1, &[into_layer])
    });
    pair.agree(&layers, &planes, "a slice copied into a layer");
    pair.agree(&slices, &volume, "a layer copied into a slice");
    let rows = [Format::Rg16Uint, Format::Rgba8Snorm]
        .map(|format| image_desc(format, D1, [90, 1, 1], (3, 2)));
    let [from, into] = rows.map(|desc| {
        let image = pair.images(&desc).expect("made");
        pair.fill(&image, &desc, &mut rng);
        image
    });
    let row = ImageCopy {
        src: ImageSubresource {
            aspect: Aspects::COLOR,
            level: 1,
            base_layer: 0,
            layers: 2,
        },
        src_origin: Origin3d { x: 7, y: 0, z: 0 },
        dst: ImageSubresource {
            aspect: Aspects::COLOR,
            level: 0,
            base_layer: 0,
            layers: 2,
        },
        dst_origin: Origin3d { x: 50, y: 0, z: 0 },
        extent: Extent3d {
            width: 30,
            height: 1,
            depth: 1,
        },
    };
    pair.run(|side, c| c.copy_image(&from[side].1, &into[side].1, &[row]));
    pair.agree(&into, &rows[1], "a row copied between formats of one size");
}

/// A clear whose move never ends is answered overran at its deadline, the
/// GPU reset with the work recorded as computing and its context alone
/// lost; another context's copies and clears then land as on the software
/// device.
#[test]
fn a_move_that_never_ends_loses_its_own_context_alone() {
    use crate::engine::{Phase, Record, ResetCause};
    use crate::gpu_model::Knobs;
    let mut pair = Pair::new();
    let mut rng = rng("a_move_that_never_ends");
    let desc = image_desc(Format::Rgba8Unorm, ImageDimension::D3, [9, 7, 2], (1, 1));
    let hung = pair.rig.context();
    let needs = hung.image_requirements(&desc).expect("requirements");
    let memory = hung
        .allocate(&AllocationDesc {
            size: needs.size,
            memory_type: 0,
        })
        .expect("memory");
    let image = hung.create_image(&memory, 0, &desc).expect("an image");
    let mut commands = hung.command_buffer();
    let range = ImageRange {
        aspects: Aspects::COLOR,
        base_level: 0,
        levels: 1,
        base_layer: 0,
        layers: 1,
    };
    commands
        .clear_image(&image, clear_value(desc.format), &[range])
        .expect("recorded");
    pair.rig.model.set(Knobs {
        hang: true,
        ..Knobs::default()
    });
    let fence = submit(&hung, &commands);
    pair.rig.settle();
    assert!(pair.rig.engine.busy(), "the move runs on");
    pair.rig.overrun();
    pair.rig.settle();
    assert_eq!(
        fence.wait(Duration64::ZERO),
        Err(Error::Lost(tairix_gpu::Loss::Overran))
    );
    let computing = |record: &Record| {
        matches!(
            record,
            Record::Probed {
                work: Some(Phase::Computing),
                ..
            }
        )
    };
    assert_eq!(pair.rig.logged(computing), 1);
    assert_eq!(
        pair.rig.logged(|record| *record
            == Record::Reset {
                why: ResetCause::Overran
            }),
        1
    );
    pair.rig.model.set(Knobs::default());
    let images = pair.images(&desc).expect("made");
    pair.fill(&images, &desc, &mut rng);
    pair.run(|side, c| c.clear_image(&images[side].1, clear_value(desc.format), &[range]));
    pair.agree(&images, &desc, "after another context's move hung");
}
