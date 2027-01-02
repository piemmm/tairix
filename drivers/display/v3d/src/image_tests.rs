use alloc::sync::Arc;
use alloc::vec;

use tairix_gpu::{
    Aspects, Extent3d, Format, Hardware, ImageDimension, ImageRange, ImageUsage, ViewDimension,
};

use super::*;
use crate::backend::tests::backend as limited;
use crate::backend::{V3d, V3dContext};
use crate::gpu_model::Model;
use crate::program::{UtileStep, ViewField};
use crate::texture::{TextureState, TextureType};

const PAGE: u64 = 4096;

fn backend() -> (V3d<Model>, Arc<V3dContext<Model>>) {
    limited(16 << 20)
}

fn cube_array(side: u32) -> ImageDesc {
    ImageDesc {
        dimension: ImageDimension::D2,
        format: Format::Rgba8Unorm,
        extent: Extent3d {
            width: side,
            height: side,
            depth: 1,
        },
        mip_levels: 3,
        array_layers: 12,
        samples: 1,
        usage: ImageUsage::SAMPLED.with(ImageUsage::STORAGE),
    }
}

/// Memory of `bytes`, each byte `fill`.
fn filled(
    backend: &V3d<Model>,
    context: &Arc<V3dContext<Model>>,
    bytes: u64,
    fill: u8,
) -> V3dMemory<Model> {
    let (memory, _) = backend.allocate(context, 0, bytes).expect("memory");
    let len = usize::try_from(bytes).expect("a length");
    backend.write(&memory, 0, &vec![fill; len]).expect("filled");
    memory
}

fn bytes(backend: &V3d<Model>, memory: &V3dMemory<Model>, at: u64, len: u64) -> vec::Vec<u8> {
    let mut out = vec![0; usize::try_from(len).expect("a length")];
    backend.read(memory, at, &mut out).expect("read");
    out
}

/// A view of an image of `side` texels each way, as [`view_of`] makes one:
/// what a test overwrites the states of.
pub(crate) fn placed_view(side: u32) -> V3dView {
    view_of(&cube_array(side))
}

/// An image of `desc`, placed in memory gone since.
pub(crate) fn placed(desc: &ImageDesc) -> Arc<V3dImage> {
    let (backend, context) = backend();
    let (image, requirements) = backend.image(&context, desc).expect("an image");
    let memory = filled(&backend, &context, requirements.size, 0);
    backend.place(&image, &memory, 0).expect("placed");
    image
}

/// A view of the first level and layer of an image of `desc`, [`placed`].
pub(crate) fn view_of(desc: &ImageDesc) -> V3dView {
    let view = ImageViewDesc {
        format: desc.format,
        dimension: ViewDimension::D2,
        range: ImageRange {
            aspects: Aspects::COLOR,
            base_level: 0,
            levels: 1,
            base_layer: 0,
            layers: 1,
        },
    };
    V3dView::new(&placed(desc), desc, &view).expect("a view")
}

/// An image is laid out as the TMU derives it, and placing it zeroes the
/// bytes it spans and no others.
#[test]
fn an_image_is_placed_zeroed_over_what_it_spans() {
    let (backend, context) = backend();
    let desc = cube_array(100);
    let (image, requirements) = backend.image(&context, &desc).expect("an image");
    assert_eq!(requirements.size, image.layout.size());
    assert_eq!(requirements.alignment, PAGE);
    assert_eq!(requirements.memory_types, 1);
    let total = requirements.size + 2 * PAGE;
    let memory = filled(&backend, &context, total, 0xa5);
    backend.place(&image, &memory, PAGE).expect("placed");
    assert!(bytes(&backend, &memory, 0, PAGE).iter().all(|&b| b == 0xa5));
    assert!(bytes(&backend, &memory, PAGE, requirements.size)
        .iter()
        .all(|&b| b == 0));
    let after = PAGE + requirements.size;
    assert!(bytes(&backend, &memory, after, total - after)
        .iter()
        .all(|&b| b == 0xa5));
}

/// An image no pass keeps is placed within its memory as any other is, past it refused, and
/// what its memory held is left.
#[test]
fn an_image_no_pass_keeps_is_placed_within_its_memory_and_zeroed_nowhere() {
    let (backend, context) = backend();
    let desc = ImageDesc {
        mip_levels: 1,
        array_layers: 1,
        usage: ImageUsage::COLOR_ATTACHMENT.with(ImageUsage::TRANSIENT),
        ..cube_array(100)
    };
    let (image, requirements) = backend.image(&context, &desc).expect("an image");
    let size = requirements.size + PAGE;
    let memory = filled(&backend, &context, size, 0x5a);
    for past in [2 * PAGE, size, u64::MAX - PAGE + 1] {
        let refused = backend.place(&image, &memory, past);
        assert_eq!(refused, Err(Error::OutOfRange), "{past:#x}");
    }
    backend
        .place(&image, &memory, PAGE)
        .expect("placed at the end");
    let held = bytes(&backend, &memory, 0, size);
    assert!(held.iter().all(|&b| b == 0x5a));
}

/// An image is placed once, within its memory: a second placement, or one
/// past the memory, is refused and zeroes nothing.
#[test]
fn an_image_is_placed_once_within_its_memory() {
    let (backend, context) = backend();
    let (image, requirements) = backend.image(&context, &cube_array(100)).expect("an image");
    let memory = filled(&backend, &context, requirements.size + PAGE, 0x5a);
    assert_eq!(
        backend.place(&image, &memory, 2 * PAGE),
        Err(Error::OutOfRange)
    );
    assert!(bytes(&backend, &memory, 0, requirements.size + PAGE)
        .iter()
        .all(|&b| b == 0x5a));
    backend.place(&image, &memory, 0).expect("placed");
    // Where a second placement would zero.
    backend
        .write(&memory, PAGE, &[1; 8])
        .expect("written over the image");
    assert_eq!(
        backend.place(&image, &memory, PAGE),
        Err(Error::Unsupported)
    );
    assert_eq!(bytes(&backend, &memory, PAGE, 8), [1; 8]);
}

/// A format the TMU holds no image of is refused.
#[test]
fn an_image_the_tmu_holds_none_of_is_refused() {
    let (backend, context) = backend();
    for format in [Format::Stencil8, Format::Depth32FloatStencil8] {
        let desc = ImageDesc {
            format,
            usage: ImageUsage::SAMPLED,
            ..cube_array(100)
        };
        assert_eq!(
            backend.image(&context, &desc).map(|_| ()),
            Err(Error::Unsupported)
        );
    }
}

/// A view's states name its first layer's first level where its image was
/// placed: a cube array's sampled state its cubes, its texel state its
/// layers. An image not placed has no view.
#[test]
fn a_view_names_where_its_image_lies() {
    let (backend, context) = backend();
    let desc = cube_array(100);
    let (image, requirements) = backend.image(&context, &desc).expect("an image");
    let view = ImageViewDesc {
        format: Format::Rgba8Unorm,
        dimension: ViewDimension::CubeArray,
        range: ImageRange {
            aspects: Aspects::COLOR,
            base_level: 1,
            levels: 2,
            base_layer: 6,
            layers: 6,
        },
    };
    assert_eq!(
        backend.view(&image, &desc, &view).map(|_| ()),
        Err(Error::Unsupported)
    );
    let memory = filled(&backend, &context, requirements.size + PAGE, 0);
    backend.place(&image, &memory, PAGE).expect("placed");
    let made = backend.view(&image, &desc, &view).expect("a view");
    let sampled = TextureState::unpack(made.sampled).expect("a sampled state");
    let texels = TextureState::unpack(made.texels).expect("a texel state");
    let carve = memory.carve().expect("a carve");
    let first = image.layout.levels()[0].offset;
    let base = u64::from(carve.address()) + PAGE + first + 6 * image.layout.layer_stride();
    assert_eq!(u64::from(sampled.base), base);
    assert_eq!((sampled.depth, texels.depth), (1, 6));
    assert_eq!((sampled.base_level, sampled.max_level), (1, 2));
    assert_eq!(sampled.texture.ty, TextureType::Rgba8);
    assert_eq!(
        texels,
        TextureState {
            depth: 6,
            ..sampled
        }
    );
    // What it gives a program's stream: its first level's sizes, its layers
    // and levels, and where its first level's first texel lies.
    let words = made.words;
    let level = image.layout.levels()[1];
    let address = carve.address() + u32::try_from(PAGE).expect("small");
    assert_eq!(
        [
            ViewField::Width,
            ViewField::Height,
            ViewField::Depth,
            ViewField::Layers,
            ViewField::Levels,
            ViewField::Samples,
            ViewField::Alpha,
        ]
        .map(|field| words.get(field)),
        [50, 50, 1, 6, 2, 1, 0]
    );
    let stride = image.layout.layer_stride();
    assert_eq!(
        u64::from(words.get(ViewField::Base)),
        level.offset + 6 * stride
    );
    assert_eq!(u64::from(words.get(ViewField::LayerBytes)), stride);
    assert_eq!(
        u64::from(words.get(ViewField::SliceBytes)),
        level.slice_bytes
    );
    let steps = level
        .utile_steps(image.layout.shape().texel)
        .expect("a tiled level");
    let named = [
        UtileStep::Right,
        UtileStep::Down,
        UtileStep::Block,
        UtileStep::Column,
        UtileStep::Row,
        UtileStep::Swizzle,
    ]
    .map(|step| words.get(ViewField::Utile(step)));
    assert_eq!(named, steps);
    assert_eq!(
        (words.address, u64::from(words.range)),
        (address, image.layout.size())
    );
}

/// A depth view gives its comparison's reference; a view no comparison reads
/// gives zeros.
#[test]
fn a_depth_view_gives_its_comparison_s_reference() {
    let words = |format, aspects| {
        let desc = ImageDesc {
            format,
            mip_levels: 1,
            array_layers: 1,
            usage: ImageUsage::SAMPLED,
            ..cube_array(100)
        };
        let layout = ImageLayout::new(Shape {
            texel: texel_bytes(format).expect("a texel"),
            dimension: desc.dimension,
            extent: desc.extent,
            levels: 1,
            layers: 1,
            multisampled: false,
        })
        .expect("laid out");
        let view = ImageViewDesc {
            format,
            dimension: ViewDimension::D2,
            range: ImageRange {
                aspects,
                base_level: 0,
                levels: 1,
                base_layer: 0,
                layers: 1,
            },
        };
        let words = ViewWords::of_view((&layout, 0x1000), &desc, &view).expect("words");
        [
            ViewField::ReferenceScale,
            ViewField::ReferenceFloor,
            ViewField::ReferenceCeiling,
        ]
        .map(|field| words.get(field))
    };
    for format in [
        Format::Depth16Unorm,
        Format::Depth32Float,
        Format::Depth24PlusStencil8,
    ] {
        let reference = Reference::of(format, Aspects::DEPTH).expect("a depth");
        assert_eq!(
            words(format, Aspects::DEPTH),
            [reference.scale, reference.floor, reference.ceiling].map(f32::to_bits),
            "{format:?}"
        );
    }
    assert_eq!(words(Format::Depth24PlusStencil8, Aspects::STENCIL), [0; 3]);
    assert_eq!(words(Format::R16Unorm, Aspects::COLOR), [0; 3]);
}

/// What a texel of zeros reads as in its fourth channel: the zero it holds,
/// or the one a texel lacking it reads as, a float's or an integer's.
#[test]
fn a_texel_of_zeros_reads_its_alpha_as_its_format_lacks_or_holds_it() {
    let alpha = |format| ViewWords::of_texels(0, (1, 4), format).get(ViewField::Alpha);
    assert_eq!(alpha(Format::Rgba8Unorm), 0);
    assert_eq!(alpha(Format::Rgb10A2Uint), 0);
    assert_eq!(alpha(Format::Rg16Float), 1.0f32.to_bits());
    assert_eq!(alpha(Format::R32Uint), 1);
    assert_eq!(alpha(Format::Rg8Sint), 1);
    assert_eq!(alpha(Format::Rg11B10Float), 1.0f32.to_bits());
    let texels = ViewWords::of_texels(0x40, (7, 28), Format::R32Uint);
    assert_eq!(
        [
            ViewField::Width,
            ViewField::Layers,
            ViewField::Levels,
            ViewField::Base
        ]
        .map(|field| texels.get(field)),
        [7, 1, 1, 0]
    );
    assert_eq!((texels.address, texels.range), (0x40, 28));
}

/// A texel buffer's state names its texels where they lie in its memory.
#[test]
fn a_texel_buffer_names_its_texels() {
    let (backend, context) = backend();
    let memory = filled(&backend, &context, PAGE, 0);
    let desc = BufferViewDesc {
        offset: 0,
        size: 4 * 100,
        format: Format::R32Float,
    };
    let texels = backend
        .buffer_view(&memory, 3 * 64, &desc)
        .expect("a texel buffer");
    let state = TextureState::unpack(texels.state).expect("a state");
    let carve = memory.carve().expect("a carve");
    assert_eq!(state.base, carve.address() + 3 * 64);
    assert_eq!((state.width, state.height, state.depth), (100, 0, 1));
    assert_eq!(state.texture.ty, TextureType::R32F);
    let past = BufferViewDesc {
        format: Format::Stencil8,
        ..desc
    };
    assert_eq!(
        backend.buffer_view(&memory, 0, &past).map(|_| ()),
        Err(Error::Unsupported)
    );
}

/// A sampler keeps its state, and whether its coordinates count texels.
#[test]
fn a_sampler_keeps_its_state_and_its_coordinates() {
    let (backend, context) = backend();
    let desc = SamplerDesc {
        unnormalized: true,
        ..SamplerDesc::LINEAR
    };
    let sampler = backend.sampler(&context, &desc).expect("a sampler");
    assert!(sampler.unnormalized);
    assert_eq!(
        Some(sampler.state),
        SamplerState::of(&SamplerDesc::LINEAR).pack()
    );
}
