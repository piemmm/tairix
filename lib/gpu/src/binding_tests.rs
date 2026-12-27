//! Bind set layouts, bind sets, pipeline layouts and shader modules on the
//! software device.

use crate::device::as_software;
use alloc::sync::Arc;

use tairix_abi::time::MonotonicClock;
use tairix_parallel::Serial;
use tairix_spirv::assemble::admit;
use tairix_spirv::enumerant::{Capability, Dim, ImageFormat};
use tairix_spirv::{Access, Component, Disagreement, ImageShape, Stages};

use super::{
    BindSetEntry, DescriptorType, LayoutBinding, PushConstants, Resource, SampleType, SamplerType,
};
use crate::device_tests::{context, device, memory, over, Clock, RAM};
use crate::image_device_tests::image;
use crate::{
    Aspects, BufferUsage, BufferViewDesc, CompareOp, Context, Device, DeviceInfo, Error, Extent3d,
    Features, Filter, Format, FormatFeatures, ImageDesc, ImageDimension, ImageRange, ImageUsage,
    ImageViewDesc, NoThreads, SamplerDesc, ViewDimension,
};

const fn shape(dim: Dim, arrayed: bool, component: Component, format: ImageFormat) -> ImageShape {
    ImageShape {
        dim,
        arrayed,
        multisampled: false,
        component,
        format,
    }
}

const SAMPLED_2D: ImageShape = shape(Dim::DIM_2D, false, Component::Float, ImageFormat::UNKNOWN);
const STORAGE_2D: ImageShape = shape(Dim::DIM_2D, false, Component::Float, ImageFormat::RGBA8);
const TEXELS: ImageShape = shape(Dim::BUFFER, false, Component::Float, ImageFormat::UNKNOWN);

const fn entry(binding: u32, kind: DescriptorType, access: Access) -> LayoutBinding {
    LayoutBinding {
        binding,
        kind,
        count: 1,
        access,
        stages: Stages::ALL,
    }
}

const READ: Access = Access::READ;
const WRITE: Access = Access::WRITE;
const READ_WRITE: Access = Access::READ.with(Access::WRITE);

/// A binding of each kind, numbered in the order [`resources`] fills them.
const EVERY_KIND: [LayoutBinding; 8] = [
    entry(0, DescriptorType::Sampler(SamplerType::Filtering), READ),
    entry(
        1,
        DescriptorType::SampledImage(SAMPLED_2D, SampleType::Float),
        READ,
    ),
    entry(2, DescriptorType::StorageImage(STORAGE_2D), READ_WRITE),
    entry(
        3,
        DescriptorType::CombinedImageSampler(SAMPLED_2D, SampleType::Float, SamplerType::Filtering),
        READ,
    ),
    entry(4, DescriptorType::UniformTexelBuffer(TEXELS), READ),
    entry(5, DescriptorType::StorageTexelBuffer(TEXELS), READ_WRITE),
    entry(6, DescriptorType::UniformBuffer, READ),
    entry(7, DescriptorType::StorageBuffer, READ_WRITE),
];

fn image_desc(format: Format, usage: ImageUsage, levels: u32, layers: u32) -> ImageDesc {
    ImageDesc {
        dimension: ImageDimension::D2,
        format,
        extent: Extent3d {
            width: 8,
            height: 8,
            depth: 1,
        },
        mip_levels: levels,
        array_layers: layers,
        samples: 1,
        usage,
    }
}

fn view_desc(
    format: Format,
    dimension: ViewDimension,
    aspects: Aspects,
    levels: u32,
    layers: u32,
) -> ImageViewDesc {
    ImageViewDesc {
        format,
        dimension,
        range: ImageRange {
            aspects,
            base_level: 0,
            levels,
            base_layer: 0,
            layers,
        },
    }
}

/// What a bind set of [`EVERY_KIND`] binds, and what holds it.
struct Resources {
    sampler: crate::Sampler,
    view: crate::ImageView,
    texels: crate::BufferView,
    buffer: crate::Buffer,
    _memory: [crate::Allocation; 2],
    _image: crate::Image,
}

fn resources(context: &Context) -> Resources {
    let usage = ImageUsage::SAMPLED.with(ImageUsage::STORAGE);
    let (image_memory, picture) = image(context, &image_desc(Format::Rgba8Unorm, usage, 1, 1));
    let view = context
        .create_image_view(
            &picture,
            &view_desc(Format::Rgba8Unorm, ViewDimension::D2, Aspects::COLOR, 1, 1),
        )
        .expect("a view");
    let buffer_memory = memory(context, 4096);
    let buffer = over(context, &buffer_memory, 0, 4096);
    let texels = context
        .create_buffer_view(
            &buffer,
            &BufferViewDesc {
                offset: 0,
                size: 256,
                format: Format::Rgba8Unorm,
            },
        )
        .expect("a texel buffer");
    let sampler = context
        .create_sampler(&SamplerDesc::LINEAR)
        .expect("a sampler");
    Resources {
        sampler,
        view,
        texels,
        buffer,
        _memory: [image_memory, buffer_memory],
        _image: picture,
    }
}

impl Resources {
    fn each(&self) -> [Resource<'_>; 8] {
        let range = Resource::Buffer {
            buffer: &self.buffer,
            offset: 256,
            size: 512,
        };
        [
            Resource::Sampler(&self.sampler),
            Resource::Image(&self.view),
            Resource::Image(&self.view),
            Resource::ImageSampler(&self.view, &self.sampler),
            Resource::TexelBuffer(&self.texels),
            Resource::TexelBuffer(&self.texels),
            range,
            range,
        ]
    }
}

/// One entry per binding of [`EVERY_KIND`], each its one resource.
fn entries<'a>(each: &'a [Resource<'a>; 8]) -> [BindSetEntry<'a>; 8] {
    core::array::from_fn(|at| BindSetEntry {
        binding: EVERY_KIND[at].binding,
        resources: core::slice::from_ref(&each[at]),
    })
}

/// A device stating what the software device does, edited.
pub(crate) fn device_stating(edit: impl FnOnce(&mut DeviceInfo)) -> Device {
    let mut info = crate::software::info(RAM).expect("the software device");
    edit(&mut info);
    let clock: Arc<dyn MonotonicClock + Send + Sync> = Arc::new(Clock::default());
    Device::software_stating(info, clock, Arc::new(Serial), &NoThreads).expect("a device")
}

/// The one binding a layout is made of, refused for what is wrong with it.
fn refused(context: &Context, binding: LayoutBinding) -> Option<Error> {
    context.create_bind_set_layout(&[binding]).err()
}

#[test]
fn a_layout_takes_its_bindings_one_apiece_in_ascending_order() {
    let (device, _) = device();
    let context = context(&device);
    context
        .create_bind_set_layout(&EVERY_KIND)
        .expect("every kind");
    context
        .create_bind_set_layout(&[])
        .expect("no binding at all");
    let mut reversed = EVERY_KIND;
    reversed.swap(0, 1);
    assert_eq!(
        context.create_bind_set_layout(&reversed).err(),
        Some(Error::Bindings)
    );
    let repeated = [EVERY_KIND[0], EVERY_KIND[0]];
    assert_eq!(
        context.create_bind_set_layout(&repeated).err(),
        Some(Error::Bindings)
    );
}

#[test]
fn a_layout_binding_of_nothing_or_past_the_device_is_refused() {
    let (device, _) = device();
    let context = context(&device);
    let limit = device.info().limits.max_binding_number;
    let mut uniform = EVERY_KIND[6];
    uniform.count = 0;
    assert_eq!(refused(&context, uniform), Some(Error::Empty));
    uniform = EVERY_KIND[6];
    uniform.stages = Stages::NONE;
    assert_eq!(refused(&context, uniform), Some(Error::Empty));
    uniform = EVERY_KIND[6];
    uniform.binding = limit;
    assert_eq!(refused(&context, uniform), Some(Error::OutOfRange));
    uniform.binding = limit - 1;
    assert_eq!(
        refused(&context, uniform),
        None,
        "the last number is the device's"
    );
    uniform.access = READ_WRITE;
    assert_eq!(
        refused(&context, uniform),
        Some(Error::Shape),
        "a write to what is read"
    );
    uniform = EVERY_KIND[6];
    uniform.stages = Stages::from_bits(0x80);
    assert_eq!(
        refused(&context, uniform),
        Some(Error::Shape),
        "a stage there is not"
    );
}

#[test]
fn a_layout_binding_of_a_shape_no_module_declares_is_refused() {
    let (device, _) = device();
    let context = context(&device);
    let layered_box = shape(Dim::DIM_3D, true, Component::Float, ImageFormat::UNKNOWN);
    let mut multisampled = STORAGE_2D;
    multisampled.multisampled = true;
    let mut multisampled_cube = SAMPLED_2D;
    multisampled_cube.multisampled = true;
    multisampled_cube.dim = Dim::CUBE;
    let stored_texels = shape(Dim::BUFFER, false, Component::Float, ImageFormat::RGBA8);
    let float_r32ui = shape(Dim::BUFFER, false, Component::Float, ImageFormat::R32UI);
    let misshapen = [
        entry(
            0,
            DescriptorType::SampledImage(layered_box, SampleType::Float),
            READ,
        ),
        entry(0, DescriptorType::StorageImage(multisampled), READ_WRITE),
        entry(
            0,
            DescriptorType::SampledImage(multisampled_cube, SampleType::UnfilterableFloat),
            READ,
        ),
        entry(0, DescriptorType::StorageImage(stored_texels), READ_WRITE),
        entry(0, DescriptorType::UniformTexelBuffer(SAMPLED_2D), READ),
        entry(
            0,
            DescriptorType::StorageTexelBuffer(float_r32ui),
            READ_WRITE,
        ),
    ];
    for (at, binding) in misshapen.into_iter().enumerate() {
        assert_eq!(refused(&context, binding), Some(Error::Shape), "case {at}");
    }
}

#[test]
fn a_bind_set_is_made_whole_from_resources_of_its_bindings_kinds() {
    let (device, _) = device();
    let context = context(&device);
    let layout = context
        .create_bind_set_layout(&EVERY_KIND)
        .expect("every kind");
    let held = resources(&context);
    let each = held.each();
    context
        .create_bind_set(&layout, &entries(&each))
        .expect("a whole set");
    let swapped = {
        let mut each = each;
        each.swap(0, 1);
        each
    };
    assert_eq!(
        context.create_bind_set(&layout, &entries(&swapped)).err(),
        Some(Error::Shape),
        "a resource of another kind"
    );
}

#[test]
fn a_bind_set_that_does_not_fill_its_layout_is_refused() {
    let (device, _) = device();
    let context = context(&device);
    let layout = context
        .create_bind_set_layout(&EVERY_KIND)
        .expect("every kind");
    let held = resources(&context);
    let each = held.each();
    let whole = entries(&each);
    assert_eq!(
        context.create_bind_set(&layout, &whole[..7]).err(),
        Some(Error::Bindings),
        "a binding left unwritten"
    );
    let mut renumbered = whole;
    renumbered[7].binding = 8;
    assert_eq!(
        context.create_bind_set(&layout, &renumbered).err(),
        Some(Error::Bindings),
        "a binding the layout does not have"
    );
    let mut short = whole;
    short[2].resources = &[];
    assert_eq!(
        context.create_bind_set(&layout, &short).err(),
        Some(Error::Bindings),
        "fewer resources than the binding's count"
    );
    let pair = [each[6], each[6]];
    let mut long = whole;
    long[6].resources = &pair;
    assert_eq!(
        context.create_bind_set(&layout, &long).err(),
        Some(Error::Bindings),
        "more resources than the binding's count"
    );
}

/// A bind set of the one binding `binding` holding `resource`, refused for
/// what is wrong with the pair.
fn binds(context: &Context, binding: LayoutBinding, resource: Resource<'_>) -> Option<Error> {
    let layout = context
        .create_bind_set_layout(&[binding])
        .expect("a layout");
    context
        .create_bind_set(
            &layout,
            &[BindSetEntry {
                binding: binding.binding,
                resources: &[resource],
            }],
        )
        .err()
}

/// A view of `image` as `format`, `dimension` and `aspects` over its first
/// `levels` and `layers`.
fn view(
    context: &Context,
    image: &crate::Image,
    format: Format,
    dimension: ViewDimension,
    (aspects, levels, layers): (Aspects, u32, u32),
) -> crate::ImageView {
    context
        .create_image_view(
            image,
            &view_desc(format, dimension, aspects, levels, layers),
        )
        .expect("a view")
}

const COLOUR: (Aspects, u32, u32) = (Aspects::COLOR, 1, 1);

const UINT_2D: ImageShape = shape(Dim::DIM_2D, false, Component::Uint, ImageFormat::UNKNOWN);

#[test]
fn a_sampled_view_of_another_shape_or_use_is_refused() {
    let (device, _) = device();
    let context = context(&device);
    let sampled_only = image_desc(Format::Rgba8Unorm, ImageUsage::SAMPLED, 2, 6);
    let (_memory, picture) = image(&context, &sampled_only);
    let one = view(
        &context,
        &picture,
        Format::Rgba8Unorm,
        ViewDimension::D2,
        COLOUR,
    );
    let sampled = entry(
        0,
        DescriptorType::SampledImage(SAMPLED_2D, SampleType::Float),
        READ,
    );
    assert_eq!(binds(&context, sampled, Resource::Image(&one)), None);
    let storage = entry(0, DescriptorType::StorageImage(STORAGE_2D), READ_WRITE);
    assert_eq!(
        binds(&context, storage, Resource::Image(&one)),
        Some(Error::Usage),
        "an image not made for storage"
    );
    let faces = (Aspects::COLOR, 1, 6);
    let cube = view(
        &context,
        &picture,
        Format::Rgba8Unorm,
        ViewDimension::Cube,
        faces,
    );
    assert_eq!(
        binds(&context, sampled, Resource::Image(&cube)),
        Some(Error::Shape),
        "a cube for a rectangle"
    );
    let uint = entry(
        0,
        DescriptorType::SampledImage(UINT_2D, SampleType::Uint),
        READ,
    );
    assert_eq!(
        binds(&context, uint, Resource::Image(&one)),
        Some(Error::Shape),
        "floats for integers"
    );
}

#[test]
fn a_storage_view_of_more_levels_or_another_format_is_refused() {
    let (device, _) = device();
    let context = context(&device);
    let both = ImageUsage::SAMPLED.with(ImageUsage::STORAGE);
    let (_memory, writable) = image(&context, &image_desc(Format::Rgba8Unorm, both, 2, 1));
    let storage = entry(0, DescriptorType::StorageImage(STORAGE_2D), READ_WRITE);
    let two = (Aspects::COLOR, 2, 1);
    let levels = view(
        &context,
        &writable,
        Format::Rgba8Unorm,
        ViewDimension::D2,
        two,
    );
    assert_eq!(
        binds(&context, storage, Resource::Image(&levels)),
        Some(Error::Shape),
        "a storage view of more than one level"
    );
    let srgb = view(
        &context,
        &writable,
        Format::Rgba8UnormSrgb,
        ViewDimension::D2,
        COLOUR,
    );
    assert_eq!(
        binds(&context, storage, Resource::Image(&srgb)),
        Some(Error::Unsupported),
        "sRGB is never stored"
    );
    let plain = view(
        &context,
        &writable,
        Format::Rgba8Unorm,
        ViewDimension::D2,
        COLOUR,
    );
    assert_eq!(binds(&context, storage, Resource::Image(&plain)), None);
    let r32 = shape(Dim::DIM_2D, false, Component::Float, ImageFormat::R32F);
    let other = entry(0, DescriptorType::StorageImage(r32), READ_WRITE);
    assert_eq!(
        binds(&context, other, Resource::Image(&plain)),
        Some(Error::Shape),
        "another storage format"
    );
    let mut unknown = STORAGE_2D;
    unknown.format = ImageFormat::UNKNOWN;
    let any = entry(0, DescriptorType::StorageImage(unknown), READ_WRITE);
    assert_eq!(binds(&context, any, Resource::Image(&plain)), None);
}

#[test]
fn a_storage_binding_naming_no_format_accesses_a_format_only_as_it_offers() {
    let mut unknown = STORAGE_2D;
    unknown.format = ImageFormat::UNKNOWN;
    let named_texels = shape(Dim::BUFFER, false, Component::Float, ImageFormat::RGBA8);
    let images = (
        DescriptorType::StorageImage(unknown),
        DescriptorType::StorageImage(STORAGE_2D),
    );
    let texel_buffers = (
        DescriptorType::StorageTexelBuffer(TEXELS),
        DescriptorType::StorageTexelBuffer(named_texels),
    );
    let withheld = [
        (FormatFeatures::STORAGE_READ_WITHOUT_FORMAT, READ, images),
        (FormatFeatures::STORAGE_WRITE_WITHOUT_FORMAT, WRITE, images),
        (
            FormatFeatures::TEXEL_BUFFER_READ_WITHOUT_FORMAT,
            READ,
            texel_buffers,
        ),
        (
            FormatFeatures::TEXEL_BUFFER_WRITE_WITHOUT_FORMAT,
            WRITE,
            texel_buffers,
        ),
    ];
    for (feature, access, (unformatted, named)) in withheld {
        let device = device_stating(|info| {
            let stated = info.formats.clone();
            info.formats = crate::FormatTable::from_fn(|format| {
                let features = stated.get(format);
                if format == Format::Rgba8Unorm {
                    features.without(feature)
                } else {
                    features
                }
            });
        });
        let context = context(&device);
        let held = resources(&context);
        let resource = if unformatted == images.0 {
            Resource::Image(&held.view)
        } else {
            Resource::TexelBuffer(&held.texels)
        };
        let other = READ_WRITE.without(access);
        for (kind, access, refusal) in [
            (unformatted, access, Some(Error::Unsupported)),
            (unformatted, READ_WRITE, Some(Error::Unsupported)),
            (unformatted, other, None),
            (named, READ_WRITE, None),
        ] {
            assert_eq!(
                binds(&context, entry(0, kind, access), resource),
                refusal,
                "{feature:?} withheld, {kind:?} accessed as {access:?}"
            );
        }
    }
}

#[test]
fn a_depth_stencil_view_is_sampled_one_plane_at_a_time() {
    let (device, _) = device();
    let context = context(&device);
    let usage = ImageUsage::SAMPLED.with(ImageUsage::DEPTH_STENCIL_ATTACHMENT);
    let format = Format::Depth32FloatStencil8;
    let (_memory, stencilled) = image(&context, &image_desc(format, usage, 1, 1));
    let plane = |aspects| {
        view(
            &context,
            &stencilled,
            format,
            ViewDimension::D2,
            (aspects, 1, 1),
        )
    };
    let (both, depth, stencil) = (
        plane(Aspects::DEPTH_STENCIL),
        plane(Aspects::DEPTH),
        plane(Aspects::STENCIL),
    );
    let depths = entry(
        0,
        DescriptorType::SampledImage(SAMPLED_2D, SampleType::Depth),
        READ,
    );
    let floats = entry(
        0,
        DescriptorType::SampledImage(SAMPLED_2D, SampleType::Float),
        READ,
    );
    let uints = entry(
        0,
        DescriptorType::SampledImage(UINT_2D, SampleType::Uint),
        READ,
    );
    assert_eq!(
        binds(&context, depths, Resource::Image(&both)),
        Some(Error::Aspect),
        "two planes at once"
    );
    assert_eq!(binds(&context, depths, Resource::Image(&depth)), None);
    assert_eq!(binds(&context, uints, Resource::Image(&stencil)), None);
    assert_eq!(
        binds(&context, depths, Resource::Image(&stencil)),
        Some(Error::Aspect),
        "a stencil is not depth"
    );
    assert_eq!(
        binds(&context, floats, Resource::Image(&depth)),
        Some(Error::Aspect),
        "depth is not colour"
    );
}

const NEAREST: SamplerDesc = SamplerDesc {
    mag_filter: Filter::Nearest,
    min_filter: Filter::Nearest,
    mipmap_filter: Filter::Nearest,
    ..SamplerDesc::LINEAR
};

/// An integer image of two layers, made for sampling, and a view of its
/// first.
fn integers(context: &Context) -> (crate::Allocation, crate::Image, crate::ImageView) {
    let desc = image_desc(Format::R32Uint, ImageUsage::SAMPLED, 1, 2);
    let (memory, picture) = image(context, &desc);
    let first = view(
        context,
        &picture,
        Format::R32Uint,
        ViewDimension::D2,
        COLOUR,
    );
    (memory, picture, first)
}

#[test]
fn a_sampler_binding_takes_only_samplers_of_its_type() {
    let (device, _) = device();
    let context = context(&device);
    let (_memory, _image, uint) = integers(&context);
    let integer = entry(
        0,
        DescriptorType::CombinedImageSampler(UINT_2D, SampleType::Uint, SamplerType::Integer),
        READ,
    );
    let sampler = |desc: &SamplerDesc| context.create_sampler(desc).expect("a sampler");
    let (linear, point) = (sampler(&SamplerDesc::LINEAR), sampler(&NEAREST));
    assert_eq!(
        binds(&context, integer, Resource::ImageSampler(&uint, &linear)),
        Some(Error::Shape),
        "integers are never filtered"
    );
    assert_eq!(
        binds(&context, integer, Resource::ImageSampler(&uint, &point)),
        None
    );
    let comparing = sampler(&SamplerDesc {
        compare: Some(CompareOp::LessOrEqual),
        ..NEAREST
    });
    assert_eq!(
        binds(&context, integer, Resource::ImageSampler(&uint, &comparing)),
        Some(Error::Shape),
        "a comparison of what is not depth"
    );
    let filtering = entry(0, DescriptorType::Sampler(SamplerType::Filtering), READ);
    let nearest = entry(0, DescriptorType::Sampler(SamplerType::NonFiltering), READ);
    let compared = entry(0, DescriptorType::Sampler(SamplerType::Comparison), READ);
    let compared_nearest = entry(
        0,
        DescriptorType::Sampler(SamplerType::NonFilteringComparison),
        READ,
    );
    let linear_comparing = sampler(&SamplerDesc {
        compare: Some(CompareOp::Greater),
        ..SamplerDesc::LINEAR
    });
    for (binding, desc, outcome, what) in [
        (filtering, &linear, None, "filters"),
        (filtering, &point, None, "may filter"),
        (
            filtering,
            &comparing,
            Some(Error::Shape),
            "reads, not compares",
        ),
        (nearest, &point, None, "nearest"),
        (nearest, &linear, Some(Error::Shape), "does not filter"),
        (compared, &linear_comparing, None, "compares, filtered"),
        (compared, &linear, Some(Error::Shape), "compares, not reads"),
        (compared_nearest, &comparing, None, "compares, nearest"),
        (
            compared_nearest,
            &linear_comparing,
            Some(Error::Shape),
            "compares without filtering",
        ),
    ] {
        assert_eq!(
            binds(&context, binding, Resource::Sampler(desc)),
            outcome,
            "{what}"
        );
    }
}

#[test]
fn a_layout_s_sampling_types_agree_with_its_shapes_and_each_other() {
    let (device, _) = device();
    let context = context(&device);
    let mut multisampled = SAMPLED_2D;
    multisampled.multisampled = true;
    let mut arrayed = UINT_2D;
    arrayed.arrayed = true;
    let combined = |shape, sample, sampler| {
        entry(
            0,
            DescriptorType::CombinedImageSampler(shape, sample, sampler),
            READ,
        )
    };
    let misdeclared = [
        (
            entry(
                0,
                DescriptorType::SampledImage(UINT_2D, SampleType::Float),
                READ,
            ),
            "integers read as floats",
        ),
        (
            entry(
                0,
                DescriptorType::SampledImage(SAMPLED_2D, SampleType::Sint),
                READ,
            ),
            "floats read as integers",
        ),
        (
            entry(
                0,
                DescriptorType::SampledImage(multisampled, SampleType::Float),
                READ,
            ),
            "samples are never filtered",
        ),
        (
            entry(0, DescriptorType::Sampler(SamplerType::Unnormalized), READ),
            "unnormalised coordinates without their image",
        ),
        (
            combined(SAMPLED_2D, SampleType::Float, SamplerType::Integer),
            "an integer sampler of floats",
        ),
        (
            combined(UINT_2D, SampleType::Uint, SamplerType::NonFiltering),
            "a float sampler of integers",
        ),
        (
            combined(
                SAMPLED_2D,
                SampleType::UnfilterableFloat,
                SamplerType::Filtering,
            ),
            "filtering what is not filtered",
        ),
        (
            combined(SAMPLED_2D, SampleType::Float, SamplerType::Comparison),
            "comparing colour",
        ),
        (
            combined(
                SAMPLED_2D,
                SampleType::UnfilterableDepth,
                SamplerType::Comparison,
            ),
            "a filtered comparison of depth that is not filtered",
        ),
        (
            combined(arrayed, SampleType::Uint, SamplerType::Unnormalized),
            "unnormalised coordinates over layers",
        ),
    ];
    for (binding, what) in misdeclared {
        assert_eq!(refused(&context, binding), Some(Error::Shape), "{what}");
    }
    for binding in [
        combined(SAMPLED_2D, SampleType::Depth, SamplerType::Comparison),
        combined(
            SAMPLED_2D,
            SampleType::UnfilterableDepth,
            SamplerType::NonFilteringComparison,
        ),
        combined(SAMPLED_2D, SampleType::Depth, SamplerType::Filtering),
        combined(
            SAMPLED_2D,
            SampleType::UnfilterableFloat,
            SamplerType::NonFiltering,
        ),
        combined(UINT_2D, SampleType::Uint, SamplerType::Unnormalized),
    ] {
        assert_eq!(refused(&context, binding), None, "{binding:?}");
    }
}

#[test]
fn a_view_bound_to_be_filtered_is_of_a_format_the_device_filters() {
    let device = device_stating(|info| {
        let stated = info.formats.clone();
        info.formats = crate::FormatTable::from_fn(|format| {
            let features = stated.get(format);
            if format == Format::Rgba8Unorm {
                features.without(FormatFeatures::FILTERED)
            } else {
                features
            }
        });
    });
    let context = context(&device);
    let (_memory, picture) = image(
        &context,
        &image_desc(Format::Rgba8Unorm, ImageUsage::SAMPLED, 1, 1),
    );
    let one = view(
        &context,
        &picture,
        Format::Rgba8Unorm,
        ViewDimension::D2,
        COLOUR,
    );
    let filtered = entry(
        0,
        DescriptorType::SampledImage(SAMPLED_2D, SampleType::Float),
        READ,
    );
    let unfiltered = entry(
        0,
        DescriptorType::SampledImage(SAMPLED_2D, SampleType::UnfilterableFloat),
        READ,
    );
    assert_eq!(
        binds(&context, filtered, Resource::Image(&one)),
        Some(Error::Unsupported)
    );
    assert_eq!(binds(&context, unfiltered, Resource::Image(&one)), None);
}

#[test]
fn unnormalised_coordinates_take_one_level_and_layer_of_a_rectangle() {
    let (device, _) = device();
    let context = context(&device);
    let (_memory, _picture, uint) = integers(&context);
    let point = context.create_sampler(&NEAREST).expect("a sampler");
    let unnormalized = context
        .create_sampler(&SamplerDesc {
            unnormalized: true,
            lod_max: 0.0,
            ..NEAREST
        })
        .expect("a sampler");
    let combined = entry(
        0,
        DescriptorType::CombinedImageSampler(UINT_2D, SampleType::Uint, SamplerType::Unnormalized),
        READ,
    );
    assert_eq!(
        binds(
            &context,
            combined,
            Resource::ImageSampler(&uint, &unnormalized)
        ),
        None
    );
    let (_levelled_memory, levelled) = image(
        &context,
        &image_desc(Format::R32Uint, ImageUsage::SAMPLED, 2, 1),
    );
    let levels = view(
        &context,
        &levelled,
        Format::R32Uint,
        ViewDimension::D2,
        (Aspects::COLOR, 2, 1),
    );
    assert_eq!(
        binds(
            &context,
            combined,
            Resource::ImageSampler(&levels, &unnormalized)
        ),
        Some(Error::Shape),
        "unnormalised coordinates over levels"
    );
    assert_eq!(
        binds(&context, combined, Resource::ImageSampler(&uint, &point)),
        Some(Error::Shape),
        "normalised coordinates where they are not"
    );
}

/// An unnormalised sampler filters linearly only texels its binding reads as
/// filtered, so a stencil plane is never filtered by its depth plane's
/// format.
#[test]
fn an_unnormalised_sampler_filters_only_texels_read_as_filtered() {
    let (device, _) = device();
    let context = context(&device);
    let usage = ImageUsage::SAMPLED.with(ImageUsage::DEPTH_STENCIL_ATTACHMENT);
    let format = Format::Depth32FloatStencil8;
    let (_memory, stencilled) = image(&context, &image_desc(format, usage, 1, 1));
    let plane = |aspects| {
        view(
            &context,
            &stencilled,
            format,
            ViewDimension::D2,
            (aspects, 1, 1),
        )
    };
    let (depth, stencil) = (plane(Aspects::DEPTH), plane(Aspects::STENCIL));
    let linear = context
        .create_sampler(&SamplerDesc {
            unnormalized: true,
            mipmap_filter: Filter::Nearest,
            lod_max: 0.0,
            ..SamplerDesc::LINEAR
        })
        .expect("a sampler");
    let reading = |shape, sample| {
        entry(
            0,
            DescriptorType::CombinedImageSampler(shape, sample, SamplerType::Unnormalized),
            READ,
        )
    };
    let read = |entry, view| binds(&context, entry, Resource::ImageSampler(view, &linear));
    assert_eq!(
        read(reading(UINT_2D, SampleType::Uint), &stencil),
        Some(Error::Shape),
        "integer stencil texels"
    );
    assert_eq!(
        read(reading(SAMPLED_2D, SampleType::UnfilterableDepth), &depth),
        Some(Error::Shape),
        "depth read unfiltered"
    );
    assert_eq!(read(reading(SAMPLED_2D, SampleType::Depth), &depth), None);
}

/// A binding of more than one descriptor is refused by a device that takes
/// no arrays of them, and one of a single descriptor made.
#[test]
fn a_binding_array_is_refused_by_a_device_stating_none() {
    let device =
        device_stating(|info| info.features = info.features.without(Features::BINDING_ARRAYS));
    let context = context(&device);
    let mut array = EVERY_KIND[7];
    array.count = 2;
    assert_eq!(refused(&context, array), Some(Error::Unsupported));
    assert_eq!(refused(&context, EVERY_KIND[7]), None);
}

/// A device bounding a binding's reads at a granularity coarser than a
/// byte refuses a uniform or storage range that is not a whole number of
/// it, so a read past the range reads zero on every device.
#[test]
fn a_buffer_range_off_the_devices_size_alignment_is_refused() {
    let device = device_stating(|info| {
        info.limits.uniform_buffer_size_alignment = 16;
        info.limits.storage_buffer_size_alignment = 4;
    });
    let context = context(&device);
    let allocation = memory(&context, 1024);
    let buffer = over(&context, &allocation, 0, 1024);
    let range = |size| Resource::Buffer {
        buffer: &buffer,
        offset: 0,
        size,
    };
    let (uniform, storage) = (EVERY_KIND[6], EVERY_KIND[7]);
    assert_eq!(binds(&context, uniform, range(48)), None);
    assert_eq!(binds(&context, uniform, range(40)), Some(Error::Misaligned));
    assert_eq!(binds(&context, storage, range(12)), None);
    assert_eq!(binds(&context, storage, range(6)), Some(Error::Misaligned));
}

/// A device takes a module only at a SPIR-V version it states it runs.
#[test]
fn a_module_newer_than_the_device_runs_is_refused() {
    use tairix_spirv::assemble::admit_version;
    use tairix_spirv::Version;

    let oldest = Version { major: 1, minor: 3 };
    let device = device_stating(|info| info.spirv_version = oldest);
    let context = context(&device);
    // From 1.4 an entry point names every global it reaches; before, only
    // its inputs and outputs.
    let text = crate::pipeline::tests::doubles(4);
    let interface_of_1_3 = text.replace("%gid %buf", "%gid");
    let newer = Version { major: 1, minor: 4 };
    assert!(context
        .create_shader_module(admit_version(&interface_of_1_3, oldest).expect("admitted"))
        .is_ok());
    assert_eq!(
        context
            .create_shader_module(admit_version(&text, newer).expect("admitted"))
            .err(),
        Some(Error::Unsupported)
    );
}

#[test]
fn a_buffer_range_its_binding_cannot_take_is_refused() {
    let (device, _) = device();
    let context = context(&device);
    let limits = device.info().limits;
    let large = usize::try_from(limits.max_uniform_buffer_range).expect("small") * 2;
    let allocation = memory(&context, large as u64);
    let buffer = over(&context, &allocation, 0, large as u64);
    let uniform = EVERY_KIND[6];
    let range = |offset, size| Resource::Buffer {
        buffer: &buffer,
        offset,
        size,
    };
    assert_eq!(binds(&context, uniform, range(0, 64)), None);
    assert_eq!(binds(&context, uniform, range(0, 0)), Some(Error::Empty));
    assert_eq!(
        binds(
            &context,
            uniform,
            range(limits.uniform_buffer_alignment / 2, 64)
        ),
        Some(Error::Misaligned)
    );
    assert_eq!(
        binds(&context, uniform, range(large as u64 - 64, 128)),
        Some(Error::OutOfRange)
    );
    assert_eq!(
        binds(
            &context,
            uniform,
            range(0, limits.max_uniform_buffer_range + 16)
        ),
        Some(Error::TooLarge)
    );
    let storage_only = context
        .create_buffer(
            &allocation,
            &crate::BufferDesc {
                offset: 0,
                size: 256,
                usage: BufferUsage::STORAGE.with(BufferUsage::STORAGE_TEXEL),
            },
        )
        .expect("a storage buffer");
    assert_eq!(
        binds(
            &context,
            uniform,
            Resource::Buffer {
                buffer: &storage_only,
                offset: 0,
                size: 64,
            }
        ),
        Some(Error::Usage)
    );
    let texels = context
        .create_buffer_view(
            &storage_only,
            &BufferViewDesc {
                offset: 0,
                size: 64,
                format: Format::Rgba8Unorm,
            },
        )
        .expect("a storage texel buffer");
    assert_eq!(
        binds(&context, EVERY_KIND[4], Resource::TexelBuffer(&texels)),
        Some(Error::Usage),
        "a uniform texel buffer over a buffer made for storage texels"
    );
    assert_eq!(
        binds(&context, EVERY_KIND[5], Resource::TexelBuffer(&texels)),
        None
    );
}

#[test]
fn a_resource_of_another_context_is_refused() {
    let (device, _) = device();
    let (mine, theirs) = (context(&device), context(&device));
    let layout = mine
        .create_bind_set_layout(&EVERY_KIND[..1])
        .expect("a layout");
    let foreign = theirs
        .create_sampler(&SamplerDesc::LINEAR)
        .expect("a sampler");
    let entry = [BindSetEntry {
        binding: 0,
        resources: &[Resource::Sampler(&foreign)],
    }];
    assert_eq!(
        mine.create_bind_set(&layout, &entry).err(),
        Some(Error::Foreign)
    );
    assert_eq!(
        theirs.create_bind_set(&layout, &entry).err(),
        Some(Error::Foreign),
        "a layout of another context"
    );
    assert_eq!(
        theirs
            .create_pipeline_layout(&[&layout], PushConstants::NONE)
            .err(),
        Some(Error::Foreign)
    );
}

#[test]
fn a_bind_set_holds_what_it_binds_and_through_it_its_memory() {
    let (device, _) = device();
    let context = context(&device);
    let round = || {
        let layout = context
            .create_bind_set_layout(&EVERY_KIND)
            .expect("every kind");
        let held = resources(&context);
        let set = {
            let each = held.each();
            context
                .create_bind_set(&layout, &entries(&each))
                .expect("a whole set")
        };
        let used = context.memory_used().allocations;
        assert!(used > 0);
        drop(held);
        drop(layout);
        assert_eq!(
            context.memory_used().allocations,
            used,
            "the set holds the memory its resources are made over"
        );
        drop(set);
        assert_eq!(context.memory_used().allocations, 0);
        context.memory_used()
    };
    let kept = round();
    assert_eq!(
        round(),
        kept,
        "and lets it and every object it held go with itself, the room its tables grew to kept"
    );
}

/// A compute shader reading a uniform buffer at set 0, binding 1, and a
/// storage buffer at set 1, binding 0, with eight bytes of push constants.
const COMPUTE: &str = r#"
OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %ubo %ssbo %constants
OpExecutionMode %main LocalSize 1 1 1
OpDecorate %ubo DescriptorSet 0
OpDecorate %ubo Binding 1
OpDecorate %ssbo DescriptorSet 1
OpDecorate %ssbo Binding 0
OpDecorate %block Block
OpMemberDecorate %block 0 Offset 0
OpDecorate %push Block
OpMemberDecorate %push 0 Offset 0
OpMemberDecorate %push 1 Offset 4
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%zero = OpConstant %uint 0
%one = OpConstant %uint 1
%block = OpTypeStruct %uint
%push = OpTypeStruct %uint %uint
%ubo_ptr = OpTypePointer Uniform %block
%ssbo_ptr = OpTypePointer StorageBuffer %block
%push_ptr = OpTypePointer PushConstant %push
%uint_uniform = OpTypePointer Uniform %uint
%uint_storage = OpTypePointer StorageBuffer %uint
%uint_push = OpTypePointer PushConstant %uint
%ubo = OpVariable %ubo_ptr Uniform
%ssbo = OpVariable %ssbo_ptr StorageBuffer
%constants = OpVariable %push_ptr PushConstant
%main = OpFunction %void None %fn
%entry = OpLabel
%in = OpAccessChain %uint_uniform %ubo %zero
%value = OpLoad %uint %in
%extra = OpAccessChain %uint_push %constants %one
%more = OpLoad %uint %extra
%sum = OpIAdd %uint %value %more
%out = OpAccessChain %uint_storage %ssbo %zero
OpStore %out %sum
OpReturn
OpFunctionEnd
"#;

#[test]
fn a_pipeline_layout_is_what_an_entry_point_is_agreed_against() {
    let (device, _) = device();
    let context = context(&device);
    let module = context
        .create_shader_module(admit(COMPUTE).expect("admitted"))
        .expect("a module");
    let entry_point = &module.module().entry_points()[0];
    let uniform = LayoutBinding {
        binding: 1,
        ..EVERY_KIND[6]
    };
    let storage = LayoutBinding {
        binding: 0,
        ..EVERY_KIND[7]
    };
    let compute = |binding: LayoutBinding| LayoutBinding {
        stages: Stages::COMPUTE,
        ..binding
    };
    let push = PushConstants {
        bytes: 8,
        stages: Stages::COMPUTE,
    };
    let agreement = |sets: &[&crate::BindSetLayout], push| {
        let layout = context
            .create_pipeline_layout(sets, push)
            .expect("a pipeline layout");
        let model = as_software(&context.host).model.lock();
        let state = model
            .live(context.key)
            .expect("live")
            .pipeline_layouts
            .get(layout.key)
            .cloned()
            .expect("filed");
        drop(model);
        entry_point.agree(&state.agreement())
    };
    let set = |binding| context.create_bind_set_layout(&[binding]).expect("a set");
    let (first, second) = (set(compute(uniform)), set(compute(storage)));
    assert_eq!(agreement(&[&first, &second], push), Ok(()));
    let vertex = set(LayoutBinding {
        stages: Stages::VERTEX,
        ..storage
    });
    assert_eq!(
        agreement(&[&first, &vertex], push),
        Err(Disagreement::Stage(1, 0)),
        "a binding the compute stage does not see"
    );
    let fragment = PushConstants {
        stages: Stages::FRAGMENT,
        ..push
    };
    assert_eq!(
        agreement(&[&first, &second], fragment),
        Err(Disagreement::PushConstants)
    );
    assert_eq!(
        agreement(&[&second, &first], push),
        Err(Disagreement::Missing(0, 1)),
        "sets are numbered by their place"
    );
}

#[test]
fn a_pipeline_layout_past_the_devices_bounds_is_refused() {
    let (device, _) = device();
    let context = context(&device);
    let limits = device.info().limits;
    let empty = context.create_bind_set_layout(&[]).expect("an empty set");
    let too_many: alloc::vec::Vec<_> = (0..=limits.max_bind_sets).map(|_| &empty).collect();
    assert_eq!(
        context
            .create_pipeline_layout(&too_many, PushConstants::NONE)
            .err(),
        Some(Error::TooMany)
    );
    let push = |bytes, stages| PushConstants { bytes, stages };
    let cases = [
        (
            push(limits.max_push_constant_bytes + 4, Stages::ALL),
            Error::TooLarge,
        ),
        (push(6, Stages::ALL), Error::Misaligned),
        (push(8, Stages::NONE), Error::Empty),
        (push(0, Stages::VERTEX), Error::Empty),
        (push(8, Stages::from_bits(0x80)), Error::Shape),
    ];
    for (push, error) in cases {
        assert_eq!(
            context.create_pipeline_layout(&[&empty], push).err(),
            Some(error)
        );
    }
    context
        .create_pipeline_layout(
            &too_many[..too_many.len() - 1],
            push(limits.max_push_constant_bytes, Stages::ALL),
        )
        .expect("at the bounds");
}

#[test]
fn a_shader_module_needs_every_capability_it_declares_run() {
    const DOUBLES: &str = r#"
OpCapability Shader
OpCapability Float64
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main"
OpExecutionMode %main LocalSize 1 1 1
%void = OpTypeVoid
%fn = OpTypeFunction %void
%double = OpTypeFloat 64
%main = OpFunction %void None %fn
%entry = OpLabel
OpReturn
OpFunctionEnd
"#;
    let (device, _) = device();
    context(&device)
        .create_shader_module(admit(DOUBLES).expect("admitted"))
        .expect("the software device runs every capability");
    let singles = device_stating(|info| {
        info.capabilities.retain(|&c| c != Capability::FLOAT64);
    });
    assert_eq!(
        context(&singles)
            .create_shader_module(admit(DOUBLES).expect("admitted"))
            .err(),
        Some(Error::Unsupported)
    );
}

#[test]
fn a_cube_array_view_needs_a_device_that_samples_cube_arrays() {
    let cubes = ViewDimension::CubeArray;
    let desc = image_desc(Format::Rgba8Unorm, ImageUsage::SAMPLED, 1, 12);
    let view = view_desc(Format::Rgba8Unorm, cubes, Aspects::COLOR, 1, 12);
    let (device, _) = device();
    let able = context(&device);
    let (_m0, picture) = image(&able, &desc);
    able.create_image_view(&picture, &view)
        .expect("the software device samples cube arrays");
    let unable = device_stating(|info| {
        info.capabilities
            .retain(|&c| c != Capability::SAMPLED_CUBE_ARRAY && c != Capability::IMAGE_CUBE_ARRAY);
    });
    let context = context(&unable);
    let (_m1, picture) = image(&context, &desc);
    assert_eq!(
        context.create_image_view(&picture, &view).err(),
        Some(Error::Unsupported)
    );
}

#[test]
fn a_layout_is_checked_without_the_devices_lock_and_bounded_in_descriptors() {
    let (device, _) = device();
    let context = context(&device);
    let numbers = device.info().limits.max_binding_number;
    let long: alloc::vec::Vec<LayoutBinding> = (0..numbers + 64)
        .map(|number| entry(number, DescriptorType::UniformBuffer, READ))
        .collect();
    let before = crate::fair::held::takings();
    assert_eq!(
        context.create_bind_set_layout(&long).err(),
        Some(Error::OutOfRange)
    );
    assert_eq!(crate::fair::held::takings(), before, "refused before it");
    let most = device.info().limits.max_bind_set_descriptors;
    let mut uniform = EVERY_KIND[6];
    uniform.count = most;
    assert!(context.create_bind_set_layout(&[uniform]).is_ok());
    uniform.count = most + 1;
    assert_eq!(
        context.create_bind_set_layout(&[uniform]).err(),
        Some(Error::TooMany)
    );
    let mut split = [EVERY_KIND[6], EVERY_KIND[7]];
    split[0].count = most / 2;
    split[1].count = most / 2 + 1;
    assert_eq!(
        context.create_bind_set_layout(&split).err(),
        Some(Error::TooMany),
        "the bound is the layout's, its bindings' together"
    );
}

#[test]
fn a_set_past_its_contexts_limit_is_refused_before_its_descriptors_are_looked_up() {
    let (device, _) = device();
    let tight = device
        .create_context(&crate::ContextDesc {
            memory_limit: Some(64 << 10),
        })
        .expect("a context");
    let mut uniform = EVERY_KIND[6];
    uniform.count = 4096;
    let layout = tight.create_bind_set_layout(&[uniform]).expect("a layout");
    let allocation = memory(&tight, 256);
    let stored = tight
        .create_buffer(
            &allocation,
            &crate::BufferDesc {
                offset: 0,
                size: 256,
                usage: BufferUsage::STORAGE,
            },
        )
        .expect("a buffer");
    let resources = alloc::vec![
        Resource::Buffer {
            buffer: &stored,
            offset: 0,
            size: 256,
        };
        4096
    ];
    let entries = [BindSetEntry {
        binding: 6,
        resources: &resources,
    }];
    assert_eq!(
        tight.create_bind_set(&layout, &entries).err(),
        Some(Error::OverLimit),
        "no buffer of the wrong use is reached"
    );
}

/// A reach of hand-placed parts, merged as a set's are: buffer spans in
/// memories 1 and 2, image 10's placement in memory 1 seen at two levels,
/// images 11 and 12 placed over each other, and image 20 alone in memory 2.
fn a_reach() -> super::Reached {
    use super::{Reached, Run, Seen};
    let run = |memory, span, image| Run {
        memory,
        span,
        lone: Some(image),
    };
    let seen = |image, aspect: crate::format::Aspects, level, layers| Seen {
        image,
        aspect: aspect.bits(),
        level,
        layers,
    };
    let colour = crate::format::Aspects::COLOR;
    Reached::folded(
        alloc::vec![
            (1, 8..24),
            (1, 0..16),
            (1, 24..32),
            (1, 64..80),
            (2, 60..68)
        ],
        alloc::vec![
            run(1, 100..200, 10),
            run(1, 120..140, 10),
            run(1, 300..400, 11),
            run(1, 350..450, 12),
            run(2, 0..50, 20),
            run(4, 0..64, 13),
        ],
        alloc::vec![
            seen(10, colour, 0, 0..1),
            seen(10, colour, 0, 1..2),
            seen(10, colour, 2, 1..3),
            seen(13, crate::format::Aspects::STENCIL, 0, 0..1),
        ],
    )
    .expect("merged")
}

#[test]
fn a_reach_merges_what_meets_and_keeps_what_stands_apart() {
    let reached = a_reach();
    assert_eq!(reached.bytes, [(1, 0..32), (1, 64..80), (2, 60..68)]);
    let runs: alloc::vec::Vec<_> = reached
        .runs
        .iter()
        .map(|run| (run.memory, run.span.clone(), run.lone))
        .collect();
    assert_eq!(
        runs,
        [
            (1, 100..200, Some(10)),
            (1, 300..450, None),
            (2, 0..50, Some(20)),
            (4, 0..64, Some(13))
        ],
        "one image's views share its run; two images' make one of neither"
    );
    let seen: alloc::vec::Vec<_> = reached
        .seen
        .iter()
        .map(|seen| (seen.image, seen.level, seen.layers.clone()))
        .collect();
    assert_eq!(
        seen,
        [(10, 0, 0..2), (10, 2, 1..3), (13, 0, 0..1)],
        "touching layers merge"
    );
}

/// Two reaches meet where they share a byte of a buffer, a byte of a buffer and
/// a placement, two images' placements, or a layer of one image, whichever is
/// asked of the other; and nowhere else.
#[test]
fn two_reaches_meet_only_where_they_share_something() {
    use super::{Reached, Run, Seen};
    use alloc::vec::Vec;
    let reached = a_reach();
    let colour = crate::format::Aspects::COLOR.bits();
    let bytes = |memory, span| {
        Reached::folded(alloc::vec![(memory, span)], Vec::new(), Vec::new()).expect("merged")
    };
    let view = |(memory, span), image, level, layers| {
        let run = Run {
            memory,
            span,
            lone: Some(image),
        };
        let seen = Seen {
            image,
            aspect: colour,
            level,
            layers,
        };
        Reached::folded(Vec::new(), alloc::vec![run], alloc::vec![seen]).expect("merged")
    };
    for (other, meets, why) in [
        (bytes(1, 31..40), true, "a byte of a span"),
        (bytes(1, 32..64), false, "between two spans"),
        (bytes(1, 40..40), false, "no byte"),
        (bytes(3, 0..1024), false, "another memory"),
        (bytes(1, 199..210), true, "a byte of a placement"),
        (bytes(1, 200..300), false, "between two placements"),
        (view((1, 20..40), 30, 0, 0..1), true, "an image over a span"),
        (view((1, 100..200), 10, 0, 1..4), true, "a layer both see"),
        (
            view((1, 100..200), 10, 0, 2..4),
            false,
            "layers past those seen",
        ),
        (view((1, 100..200), 10, 1, 0..4), false, "a level not seen"),
        (
            view((1, 100..200), 10, 2, 0..1),
            false,
            "a layer before those seen",
        ),
        (
            view((1, 150..160), 30, 0, 0..1),
            true,
            "an image placed over another",
        ),
        (
            view((1, 360..370), 11, 0, 0..1),
            true,
            "an image of a run of two",
        ),
        (
            view((1, 200..300), 30, 0, 0..1),
            false,
            "an image placed between",
        ),
    ] {
        assert_eq!(reached.meets_reached(&other), meets, "{why}");
        assert_eq!(other.meets_reached(&reached), meets, "{why}, asked of it");
    }
    assert!(!Reached::default().meets_reached(&reached));
}

#[test]
fn a_reach_meets_only_what_it_takes() {
    use super::Touched;
    let reached = a_reach();
    let touched = |memory, placement, image, (level, layer)| Touched {
        memory,
        placement,
        image,
        aspects: crate::format::Aspects::COLOR,
        level,
        layer,
    };
    let planed = |aspects| Touched {
        aspects,
        ..touched(4, 0..64, 13, (0, 0))
    };
    for (attachment, meets, why) in [
        (
            touched(1, 100..200, 10, (1, 0)),
            false,
            "another level of a seen image",
        ),
        (
            touched(1, 100..200, 10, (0, 1)),
            true,
            "a layer a view sees",
        ),
        (
            touched(1, 100..200, 10, (2, 0)),
            false,
            "a layer no view sees",
        ),
        (
            touched(1, 100..200, 10, (2, 2)),
            true,
            "the last layer a view sees",
        ),
        (
            touched(1, 20..40, 30, (0, 0)),
            true,
            "an image a buffer aliases",
        ),
        (
            touched(1, 32..64, 30, (0, 0)),
            false,
            "an image between spans",
        ),
        (
            touched(1, 150..160, 30, (0, 0)),
            true,
            "an image another aliases",
        ),
        (
            touched(1, 360..370, 11, (0, 0)),
            true,
            "an image of a run of two",
        ),
        (
            touched(2, 0..50, 20, (0, 0)),
            false,
            "an image no view sees",
        ),
        (
            touched(2, 40..61, 21, (0, 0)),
            true,
            "a buffer's and an image's alias",
        ),
        (
            touched(3, 0..u64::MAX, 40, (0, 0)),
            false,
            "a memory nothing reaches",
        ),
        (
            planed(crate::format::Aspects::DEPTH_STENCIL),
            true,
            "a depth-stencil attachment whose stencil a view sees",
        ),
        (
            planed(crate::format::Aspects::DEPTH),
            false,
            "a plane no view sees",
        ),
    ] {
        assert_eq!(reached.meets(&attachment), meets, "{why}");
    }
    let nothing = super::Reached::default();
    assert!(!nothing.meets(&touched(1, 0..u64::MAX, 1, (0, 0))));
}
