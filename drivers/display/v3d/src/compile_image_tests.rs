//! Compiled image operations on the QPU model held to the software device
//! (`plans/GPU.md` GP9.7.4): each image laid out as the driver lays it, each
//! state record the program reads written beside its stream as a dispatch
//! writes it, and every buffer and image the run leaves compared.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;

use tairix_gpu::testing::compute::{image_bytes, texel_byte, Given, GivenImage, Held, SoftwareGpu};
use tairix_gpu::{
    level_extent, AddressMode, Aspects, BorderColor, CompareOp, Extent3d, Filter, Format,
    ImageDesc, ImageDimension, ImageRange, ImageUsage, ImageViewDesc, SampleType, SamplerDesc,
    SamplerType, ViewDimension,
};
use tairix_shaderir::ir::ImageOp;
use tairix_spirv::enumerant::{Dim, ImageFormat};
use tairix_spirv::{BindingKind, Component, ImageShape};

use super::tests::{
    admitted_text, dispatch, lowered, stored, taken, unwritten, ASTRAY, WORKGROUP_MEMORY, ZEROS,
};
use crate::image::ViewWords;
use crate::layout::{ImageLayout, Shape};
use crate::model::{run, Memory, Reach, Supply};
use crate::program::{Program, RecordKind, LANES, RECORD_BYTES};
use crate::texture::{texel_bytes, SamplerState, TextureState};

/// Where the model's memory holds what a run binds: below the workgroup
/// memory, scratch and discard region `ran_on` places from `0x30_0000`.
const FIRST: u32 = 0x1000;
const LIMIT: u32 = WORKGROUP_MEMORY;

/// A descriptor placed in the model's memory: what the dispatch gives the
/// program for it, and where its words or texels lie.
pub(super) struct Placed {
    address: u32,
    range: u32,
    words: ViewWords,
    states: [Option<[u32; 6]>; 4],
    unnormalized: bool,
    image: Option<(ImageDesc, ImageLayout)>,
}

/// Where [`Placed::states`] holds the state of `kind`.
const fn slot(kind: RecordKind) -> usize {
    match kind {
        RecordKind::Sampled => 0,
        RecordKind::Texels => 1,
        RecordKind::Sampler => 2,
        RecordKind::Compared => 3,
    }
}

/// The bytes at `address`, a word at a time.
fn put_bytes(memory: &mut Memory, address: u32, bytes: &[u8]) {
    for (k, &byte) in (0u32..).zip(bytes) {
        let at = address + k;
        let word = memory.load(at & !3).expect("in memory");
        let shift = (at & 3) * 8;
        let word = (word & !(0xff << shift)) | (u32::from(byte) << shift);
        memory.store(at & !3, word).expect("in memory");
    }
}

fn get_bytes(memory: &mut Memory, address: u32, len: usize) -> Vec<u8> {
    (0u32..)
        .take(len)
        .map(|k| {
            let at = address + k;
            let word = memory.load(at & !3).expect("in memory");
            word.to_le_bytes()[(at & 3) as usize]
        })
        .collect()
}

/// `given` placed from `*at` on, as the driver places and states it.
fn place(memory: &mut Memory, at: &mut u32, given: &Given) -> Placed {
    let mut placed = Placed {
        address: 0,
        range: 0,
        words: ViewWords::default(),
        states: [None; 4],
        unnormalized: false,
        image: None,
    };
    match given {
        Given::Buffer(words) | Given::TexelBuffer(_, words) => {
            let address = *at;
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            put_bytes(memory, address, &bytes);
            placed.address = address;
            placed.range = u32::try_from(bytes.len()).expect("small");
            if let Given::TexelBuffer(format, _) = given {
                let texel = texel_bytes(*format).expect("a texel").get();
                let elements = placed.range / texel;
                placed.states[slot(RecordKind::Texels)] =
                    TextureState::of_texels(address, elements, (*format, Aspects::COLOR))
                        .and_then(|state| state.pack());
                placed.words = ViewWords::of_texels(address, (elements, elements * texel), *format);
            }
            *at = (address + placed.range.max(4)).next_multiple_of(0x1000);
        }
        Given::Sampler(desc, _) => {
            placed.states[slot(RecordKind::Sampler)] = SamplerState::of(desc).pack();
            placed.unnormalized = desc.unnormalized;
        }
        Given::Image(image) => {
            let desc = image.desc;
            let layout = ImageLayout::new(Shape {
                texel: texel_bytes(desc.format).expect("a texel"),
                dimension: desc.dimension,
                extent: desc.extent,
                levels: desc.mip_levels,
                layers: desc.array_layers,
                multisampled: desc.samples > 1,
            })
            .expect("laid out");
            let address =
                u32::try_from(u64::from(*at).next_multiple_of(layout.alignment())).expect("small");
            // One given no texels holds noughts, as the software device's does.
            let words = usize::try_from(layout.size().div_ceil(4)).expect("small");
            memory.words[(address / 4) as usize..][..words].fill(0);
            let texel = layout.shape().texel.get() as usize;
            if !image.texels.is_empty() {
                for level in 0..desc.mip_levels {
                    let extent = level_extent(desc.extent, desc.dimension, level);
                    for layer in 0..desc.array_layers {
                        for z in 0..extent.depth {
                            for y in 0..extent.height {
                                for x in 0..extent.width {
                                    let from = texel_byte(&desc, level, layer, [x, y, z])
                                        .expect("a texel");
                                    let to = layout
                                        .texel_offset(level, layer, [x, y, z])
                                        .expect("laid out");
                                    put_bytes(
                                        memory,
                                        address + u32::try_from(to).expect("small"),
                                        &image.texels[from..from + texel],
                                    );
                                }
                            }
                        }
                    }
                }
            }
            for kind in [
                RecordKind::Sampled,
                RecordKind::Texels,
                RecordKind::Compared,
            ] {
                placed.states[slot(kind)] =
                    TextureState::of_view((&layout, address), &desc, &image.view, kind)
                        .and_then(|state| state.pack());
            }
            placed.words =
                ViewWords::of_view((&layout, address), &desc, &image.view).expect("words");
            placed.address = address;
            placed.range = u32::try_from(layout.size()).expect("small");
            if let Some((sampler, _)) = image.sampler {
                placed.states[slot(RecordKind::Sampler)] = SamplerState::of(&sampler).pack();
                placed.unnormalized = sampler.unnormalized;
            }
            *at = (address + placed.range).next_multiple_of(0x1000);
            placed.image = Some((desc, layout));
        }
    }
    assert!(*at < LIMIT, "past the room the model's memory gives");
    placed
}

/// What `placed` holds after a run, as the software device answers it.
fn held(memory: &mut Memory, given: &Given, placed: &Placed) -> Held {
    match (given, &placed.image) {
        (Given::Buffer(words) | Given::TexelBuffer(_, words), _) => Held::Words(
            (0u32..)
                .take(words.len())
                .map(|k| memory.load(placed.address + 4 * k).expect("in memory"))
                .collect(),
        ),
        (Given::Image(image), Some((desc, layout))) if image.desc.samples == 1 => {
            let mut out = vec![0u8; image_bytes(desc).expect("bytes")];
            let texel = layout.shape().texel.get() as usize;
            for level in 0..desc.mip_levels {
                let extent = level_extent(desc.extent, desc.dimension, level);
                for layer in 0..desc.array_layers {
                    for z in 0..extent.depth {
                        for y in 0..extent.height {
                            for x in 0..extent.width {
                                let to =
                                    texel_byte(desc, level, layer, [x, y, z]).expect("a texel");
                                let from = layout
                                    .texel_offset(level, layer, [x, y, z])
                                    .expect("laid out");
                                let bytes = get_bytes(
                                    memory,
                                    placed.address + u32::try_from(from).expect("small"),
                                    texel,
                                );
                                out[to..to + texel].copy_from_slice(&bytes);
                            }
                        }
                    }
                }
            }
            Held::Texels(out)
        }
        _ => Held::Nothing,
    }
}

/// `program` run on the model over `given`, each binding's descriptors at
/// its number, as a dispatch of `groups` workgroups gives them.
fn ran_given(
    program: &Program,
    given: &[Vec<Given>],
    push: &[u32],
    groups: [u32; 3],
) -> Vec<Vec<Held>> {
    let (mut memory, placed, supply) = prepared(program, given, push, groups);
    run(program, &mut memory, &supply).unwrap_or_else(|fault| panic!("{fault:?}"));
    let left = given
        .iter()
        .zip(&placed)
        .map(|(descriptors, placed)| {
            descriptors
                .iter()
                .zip(placed)
                .map(|(g, p)| held(&mut memory, g, p))
                .collect()
        })
        .collect();
    let own = placed.iter().flatten().map(|p| (p.address, p.range));
    let records = u32::try_from(program.records.len()).expect("small") * RECORD_BYTES;
    let pushed = u32::try_from(push.len() * 4).expect("small");
    let beside = [
        (ZEROS, 16),
        (supply.records, records),
        (supply.push_address, pushed),
    ];
    for part in own.chain(beside) {
        taken(&mut memory, part);
    }
    unwritten(&memory);
    left
}

/// The model's memory and supply for `program` over `given`, as
/// [`ran_given`] runs it, and where each descriptor lies.
pub(super) fn prepared(
    program: &Program,
    given: &[Vec<Given>],
    push: &[u32],
    groups: [u32; 3],
) -> (Memory, Vec<Vec<Placed>>, Supply) {
    let mut memory = Memory {
        words: vec![ASTRAY; 1 << 20],
    };
    memory.words[(ZEROS / 4) as usize..][..4].fill(0);
    let mut at = FIRST;
    let placed: Vec<Vec<Placed>> = given
        .iter()
        .map(|descriptors| {
            descriptors
                .iter()
                .map(|g| place(&mut memory, &mut at, g))
                .collect()
        })
        .collect();
    let of_binding = |k: usize| &placed[program.bindings[k].number as usize];
    let descriptors = (0..program.bindings.len())
        .map(|k| of_binding(k).iter().map(|p| (p.address, p.range)).collect())
        .collect();
    let views = (0..program.bindings.len())
        .map(|k| of_binding(k).iter().map(|p| p.words).collect())
        .collect();
    let unnormalized = (0..program.bindings.len())
        .map(|k| of_binding(k).iter().map(|p| p.unnormalized).collect())
        .collect();
    let records = at;
    for (k, record) in (0u32..).zip(&program.records) {
        let p = &of_binding(record.binding as usize)[record.element as usize];
        let state = p.states[slot(record.kind)].expect("a state of the kind the record names");
        for (i, &word) in (0u32..).zip(&state) {
            memory
                .store(records + k * RECORD_BYTES + 4 * i, word)
                .expect("in memory");
        }
    }
    let push_address = (records
        + u32::try_from(program.records.len()).expect("small") * RECORD_BYTES)
        .next_multiple_of(0x1000);
    for (k, &word) in (0u32..).zip(push) {
        memory.store(push_address + 4 * k, word).expect("in memory");
    }
    assert!(push_address + 0x1000 < LIMIT);
    let supply = Supply {
        push: push.to_vec(),
        push_address,
        descriptors,
        views,
        unnormalized,
        records,
        workgroups: groups,
        workgroup_memory: WORKGROUP_MEMORY,
        scratch: 0x38_0000,
        discard: 0x3f_0000,
        zeros: ZEROS,
        ..Supply::default()
    };
    (memory, placed, supply)
}

/// `text` compiled and run on the model and on the software device over
/// `given`: both answers, which each test holds to one another.
pub(super) fn both(
    text: &str,
    given: &[Vec<Given>],
    groups: [u32; 3],
) -> (Vec<Vec<Held>>, Vec<Vec<Held>>) {
    let module = admitted_text(text);
    let program = super::tests::compiled_from(&module);
    let model = ran_given(&program, given, &[], groups);
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let software = gpu
        .run_given(admitted_text(text), &[], given, groups)
        .expect("ran on the software device");
    (model, software)
}

/// The words binding 0's buffer holds in `held`.
fn words(held: &[Vec<Held>]) -> &[u32] {
    match &held[0][0] {
        Held::Words(words) => words,
        other => panic!("{other:?}"),
    }
}

/// A compute shader of 64 invocations, its interface past its output
/// `interface`, its capabilities past `Shader` `caps`, declaring `decls` and
/// running `body` over `%x`, the invocation's index; `%out` the buffer at
/// binding 0, `%pu` a pointer to one of its words.
fn shader(caps: &str, interface: &str, decls: &str, body: &str) -> String {
    let (annotations, types): (Vec<&str>, Vec<&str>) = decls
        .lines()
        .partition(|line| line.trim_start().starts_with("OpDecorate"));
    let (annotations, decls) = (annotations.join("\n"), types.join("\n"));
    alloc::format!(
        r#"OpCapability Shader
{caps}
OpExtension "SPV_KHR_storage_buffer_storage_class"
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %gid %out {interface}
OpExecutionMode %main LocalSize 64 1 1
OpDecorate %gid BuiltIn GlobalInvocationId
OpDecorate %rta ArrayStride 4
OpMemberDecorate %block 0 Offset 0
OpDecorate %block Block
OpDecorate %out DescriptorSet 0
OpDecorate %out Binding 0
{annotations}
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%uint = OpTypeInt 32 0
%int = OpTypeInt 32 1
%float = OpTypeFloat 32
%v2u = OpTypeVector %uint 2
%v3u = OpTypeVector %uint 3
%v4u = OpTypeVector %uint 4
%v2i = OpTypeVector %int 2
%v3i = OpTypeVector %int 3
%v4i = OpTypeVector %int 4
%v2f = OpTypeVector %float 2
%v3f = OpTypeVector %float 3
%v4f = OpTypeVector %float 4
%pv3 = OpTypePointer Input %v3u
%gid = OpVariable %pv3 Input
%rta = OpTypeRuntimeArray %uint
%block = OpTypeStruct %rta
%pblock = OpTypePointer StorageBuffer %block
%out = OpVariable %pblock StorageBuffer
%pu = OpTypePointer StorageBuffer %uint
%u0 = OpConstant %uint 0
%u1 = OpConstant %uint 1
%u2 = OpConstant %uint 2
%u3 = OpConstant %uint 3
%u4 = OpConstant %uint 4
%u5 = OpConstant %uint 5
%u6 = OpConstant %uint 6
%u7 = OpConstant %uint 7
%u8 = OpConstant %uint 8
%u10 = OpConstant %uint 10
%i0 = OpConstant %int 0
%i1 = OpConstant %int 1
%im1 = OpConstant %int -1
%f0 = OpConstant %float 0.0
%fh = OpConstant %float 0.5
%f1 = OpConstant %float 1.0
%f2 = OpConstant %float 2.0
{decls}
%main = OpFunction %void None %fn
%entry = OpLabel
%id = OpLoad %v3u %gid
%x = OpCompositeExtract %uint %id 0
{body}
OpReturn
OpFunctionEnd
"#
    )
}

/// The SPIR-V storing each of `values` at word `offsets` past `stride` words
/// for each invocation of binding 0's buffer.
fn stores(stride: u32, offsets: &[u32], values: &[&str]) -> String {
    let mut text = alloc::format!("\n%base = OpIMul %uint %x %u{stride}\n");
    for (k, (offset, value)) in offsets.iter().zip(values).enumerate() {
        let _ = write!(
            text,
            "%at{k} = OpIAdd %uint %base %u{offset}\n%ptr{k} = OpAccessChain %pu %out %u0 %at{k}\nOpStore %ptr{k} {value}\n"
        );
    }
    text
}

/// `n` words of output, each starting at `fill`.
fn output(n: usize, fill: u32) -> Vec<Given> {
    vec![Given::Buffer(vec![fill; n])]
}

/// An image of `format` and `dimension`, every level and layer viewed, its
/// texels each byte a different pattern.
pub(crate) fn image(
    format: Format,
    dimension: (ImageDimension, ViewDimension),
    extent: [u32; 3],
    (levels, layers): (u32, u32),
) -> GivenImage {
    let [width, height, depth] = extent;
    let desc = ImageDesc {
        dimension: dimension.0,
        format,
        extent: Extent3d {
            width,
            height,
            depth,
        },
        mip_levels: levels,
        array_layers: layers,
        samples: 1,
        usage: ImageUsage::SAMPLED
            .with(ImageUsage::STORAGE)
            .with(ImageUsage::TRANSFER_SRC)
            .with(ImageUsage::TRANSFER_DST),
    };
    let bytes = image_bytes(&desc).expect("bytes");
    GivenImage {
        desc,
        view: ImageViewDesc {
            format,
            dimension: dimension.1,
            range: ImageRange {
                aspects: format.aspects(),
                base_level: 0,
                levels,
                base_layer: 0,
                layers,
            },
        },
        texels: (0..bytes)
            .map(|k| u8::try_from((k * 37 + 11) % 256).expect("a byte"))
            .collect(),
        sample: SampleType::UnfilterableFloat,
        sampler: None,
    }
}

/// A storage image's texels read where the view holds them and as zeros
/// past it, and texels written where it holds them alone, packed as the
/// software device packs them.
#[test]
fn storage_texels_are_read_and_written_where_the_view_holds_them() {
    let decls = r"
OpDecorate %src DescriptorSet 0
OpDecorate %src Binding 1
OpDecorate %dst DescriptorSet 0
OpDecorate %dst Binding 2
%src_t = OpTypeImage %uint 2D 0 0 0 2 R32ui
%dst_t = OpTypeImage %float 2D 0 0 0 2 Rgba8
%psrc = OpTypePointer UniformConstant %src_t
%pdst = OpTypePointer UniformConstant %dst_t
%src = OpVariable %psrc UniformConstant
%dst = OpVariable %pdst UniformConstant
%k64 = OpConstant %float 64.0";
    let body = r"
%xm = OpUMod %uint %x %u10
%xd = OpUDiv %uint %x %u10
%xi = OpBitcast %int %xm
%yi = OpBitcast %int %xd
%cx = OpISub %int %xi %i1
%cy = OpISub %int %yi %i1
%at = OpCompositeConstruct %v2i %cx %cy
%s = OpLoad %src_t %src
%texel = OpImageRead %v4u %s %at
%t0 = OpCompositeExtract %uint %texel 0
%t3 = OpCompositeExtract %uint %texel 3
%i2 = OpIMul %uint %x %u2
%i2b = OpIAdd %uint %i2 %u1
%p0 = OpAccessChain %pu %out %u0 %i2
%p1 = OpAccessChain %pu %out %u0 %i2b
OpStore %p0 %t0
OpStore %p1 %t3
%xf = OpConvertUToF %float %x
%r = OpFDiv %float %xf %k64
%value = OpCompositeConstruct %v4f %r %fh %f0 %f2
%d = OpLoad %dst_t %dst
OpImageWrite %d %at %value";
    let text = shader("", "%src %dst", decls, body);
    let src = image(
        Format::R32Uint,
        (ImageDimension::D2, ViewDimension::D2),
        [8, 8, 1],
        (1, 1),
    );
    let mut dst = image(
        Format::Rgba8Unorm,
        (ImageDimension::D2, ViewDimension::D2),
        [8, 8, 1],
        (1, 1),
    );
    dst.texels.clear();
    let given = vec![
        output(128, 7),
        vec![Given::Image(src)],
        vec![Given::Image(dst)],
    ];
    let (model, software) = both(&text, &given, [1, 1, 1]);
    assert_eq!(model, software);
    let read = words(&model);
    assert!(read.chunks(2).any(|pair| pair[0] > 1), "texels read");
    assert!(
        read.chunks(2).any(|pair| pair == [0, 1]),
        "a texel past the view read as zeros"
    );
    match &model[2][0] {
        Held::Texels(texels) => assert!(texels.iter().any(|&b| b != 0), "texels written"),
        other => panic!("{other:?}"),
    }
}

/// A sampler reading texels, of every filter `filter` and address `address`.
fn sampler(filter: Filter, mip: Filter, address: AddressMode) -> SamplerDesc {
    SamplerDesc {
        mag_filter: filter,
        min_filter: filter,
        mipmap_filter: mip,
        address: [address; 3],
        lod_max: 16.0,
        border: BorderColor::OpaqueWhite,
        ..SamplerDesc::LINEAR
    }
}

/// `image`, its texels read as filtered floats.
pub(crate) fn sampled(mut image: GivenImage) -> GivenImage {
    image.sample = SampleType::Float;
    image
}

/// A texel fetched at a level and an offset reads where the level holds
/// it, and zeros past the view's levels or the level's texels.
#[test]
fn a_fetch_reads_its_level_at_its_offset_and_zeros_past_the_view() {
    let decls = r"
OpDecorate %img DescriptorSet 0
OpDecorate %img Binding 1
%img_t = OpTypeImage %float 2D 0 0 0 1 Unknown
%pimg = OpTypePointer UniformConstant %img_t
%img = OpVariable %pimg UniformConstant
%off = OpConstantComposite %v2i %i1 %im1";
    let body = [
        r"
%xm = OpUMod %uint %x %u8
%xd = OpUDiv %uint %x %u8
%cx = OpBitcast %int %xm
%cy = OpBitcast %int %xd
%at = OpCompositeConstruct %v2i %cx %cy
%lm = OpUMod %uint %x %u4
%lod = OpBitcast %int %lm
%i = OpLoad %img_t %img
%t = OpImageFetch %v4f %i %at Lod|ConstOffset %lod %off",
        r"
%t0 = OpCompositeExtract %float %t 0
%t3 = OpCompositeExtract %float %t 3
%w0 = OpBitcast %uint %t0
%w3 = OpBitcast %uint %t3",
        &stores(4, &[0, 3], &["%w0", "%w3"]),
    ]
    .concat();
    let text = shader("", "%img", decls, &body);
    let img = image(
        Format::Rg16Float,
        (ImageDimension::D2, ViewDimension::D2),
        [8, 8, 1],
        (3, 1),
    );
    let given = vec![output(256, 7), vec![Given::Image(img)]];
    let (model, software) = both(&text, &given, [1, 1, 1]);
    assert_eq!(model, software);
    assert!(
        words(&model).contains(&1.0f32.to_bits()),
        "zeros past the view"
    );
}

/// Samples at a level, at coordinates in and past the image, as each filter
/// and address mode reads and blends texels and levels.
#[test]
fn a_sample_at_a_level_reads_and_blends_as_its_sampler_says() {
    let decls = r"
OpDecorate %img DescriptorSet 0
OpDecorate %img Binding 1
OpDecorate %smp DescriptorSet 0
OpDecorate %smp Binding 2
%img_t = OpTypeImage %float 2D 0 0 0 1 Unknown
%smp_t = OpTypeSampler
%si_t = OpTypeSampledImage %img_t
%pimg = OpTypePointer UniformConstant %img_t
%psmp = OpTypePointer UniformConstant %smp_t
%img = OpVariable %pimg UniformConstant
%smp = OpVariable %psmp UniformConstant
%fq = OpConstant %float 0.21875
%fo = OpConstant %float 0.40625";
    let body = [
        r"
%xm = OpUMod %uint %x %u8
%xd = OpUDiv %uint %x %u8
%fm = OpConvertUToF %float %xm
%fd = OpConvertUToF %float %xd
%u = OpFMul %float %fm %fq
%us = OpFSub %float %u %fo
%v = OpFMul %float %fd %fq
%uv = OpCompositeConstruct %v2f %us %v
%lod0 = OpFMul %float %fd %fh
%lod = OpFSub %float %lod0 %fh
%i = OpLoad %img_t %img
%s = OpLoad %smp_t %smp
%si = OpSampledImage %si_t %i %s
%t = OpImageSampleExplicitLod %v4f %si %uv Lod %lod",
        r"
%t0 = OpCompositeExtract %float %t 0
%t1 = OpCompositeExtract %float %t 1
%w0 = OpBitcast %uint %t0
%w1 = OpBitcast %uint %t1",
        &stores(4, &[0, 1], &["%w0", "%w1"]),
    ]
    .concat();
    let text = shader("", "%img %smp", decls, &body);
    let img = sampled(image(
        Format::Rgba8Unorm,
        (ImageDimension::D2, ViewDimension::D2),
        [8, 8, 1],
        (4, 1),
    ));
    for filter in [Filter::Nearest, Filter::Linear] {
        for mip in [Filter::Nearest, Filter::Linear] {
            for address in [
                AddressMode::Repeat,
                AddressMode::MirroredRepeat,
                AddressMode::ClampToEdge,
                AddressMode::ClampToBorder,
            ] {
                let given = vec![
                    output(256, 7),
                    vec![Given::Image(img.clone())],
                    vec![Given::Sampler(
                        sampler(filter, mip, address),
                        SamplerType::Filtering,
                    )],
                ];
                let (model, software) = both(&text, &given, [1, 1, 1]);
                assert_eq!(model, software, "{filter:?} {mip:?} {address:?}");
            }
        }
    }
}

/// A cube's sample reads the face its direction meets, an array's its
/// layer, rounded and held to the view, and a volume blends its slices.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "a module's text, an instruction a line"
)]
fn cubes_arrays_and_volumes_sample_their_faces_layers_and_slices() {
    let decls = r"
OpDecorate %cube DescriptorSet 0
OpDecorate %cube Binding 1
OpDecorate %arr DescriptorSet 0
OpDecorate %arr Binding 2
OpDecorate %vol DescriptorSet 0
OpDecorate %vol Binding 3
OpDecorate %smp DescriptorSet 0
OpDecorate %smp Binding 4
%cube_t = OpTypeImage %float Cube 0 0 0 1 Unknown
%arr_t = OpTypeImage %float 2D 0 1 0 1 Unknown
%vol_t = OpTypeImage %float 3D 0 0 0 1 Unknown
%smp_t = OpTypeSampler
%sc_t = OpTypeSampledImage %cube_t
%sa_t = OpTypeSampledImage %arr_t
%sv_t = OpTypeSampledImage %vol_t
%pcube = OpTypePointer UniformConstant %cube_t
%parr = OpTypePointer UniformConstant %arr_t
%pvol = OpTypePointer UniformConstant %vol_t
%psmp = OpTypePointer UniformConstant %smp_t
%cube = OpVariable %pcube UniformConstant
%arr = OpVariable %parr UniformConstant
%vol = OpVariable %pvol UniformConstant
%smp = OpVariable %psmp UniformConstant
%fq = OpConstant %float 0.375
%fm1 = OpConstant %float -1.0";
    let body = [
        r"
%a = OpUMod %uint %x %u4
%b0 = OpUDiv %uint %x %u4
%b = OpUMod %uint %b0 %u4
%c = OpUDiv %uint %x %u8
%fa = OpConvertUToF %float %a
%fb = OpConvertUToF %float %b
%fc = OpConvertUToF %float %c
%dx = OpFSub %float %fa %f1
%dy0 = OpFMul %float %fb %fh
%dy = OpFSub %float %dy0 %fh
%dz0 = OpFMul %float %fc %fq
%dz = OpFSub %float %dz0 %f1
%dir = OpCompositeConstruct %v3f %dx %dy %dz
%s = OpLoad %smp_t %smp
%ci = OpLoad %cube_t %cube
%cs = OpSampledImage %sc_t %ci %s
%tc = OpImageSampleExplicitLod %v4f %cs %dir Lod %f0
%layer = OpFSub %float %fa %fh
%u = OpFMul %float %fb %fq
%at = OpCompositeConstruct %v3f %u %fh %layer
%ai = OpLoad %arr_t %arr
%as = OpSampledImage %sa_t %ai %s
%ta = OpImageSampleExplicitLod %v4f %as %at Lod %f0
%w = OpFMul %float %fc %fq
%vat = OpCompositeConstruct %v3f %u %fh %w
%vi = OpLoad %vol_t %vol
%vs = OpSampledImage %sv_t %vi %s
%tv = OpImageSampleExplicitLod %v4f %vs %vat Lod %fh",
        r"
%c0 = OpCompositeExtract %float %tc 0
%a0 = OpCompositeExtract %float %ta 0
%v0 = OpCompositeExtract %float %tv 0
%v1 = OpCompositeExtract %float %tv 1
%wc = OpBitcast %uint %c0
%wa = OpBitcast %uint %a0
%wv0 = OpBitcast %uint %v0
%wv1 = OpBitcast %uint %v1",
        &stores(4, &[0, 1, 2, 3], &["%wc", "%wa", "%wv0", "%wv1"]),
    ]
    .concat();
    let text = shader(
        "OpCapability SampledCubeArray",
        "%cube %arr %vol %smp",
        decls,
        &body,
    );
    let cube = sampled(image(
        Format::R32Float,
        (ImageDimension::D2, ViewDimension::Cube),
        [4, 4, 1],
        (1, 6),
    ));
    let arr = sampled(image(
        Format::Rgba8Unorm,
        (ImageDimension::D2, ViewDimension::D2Array),
        [4, 4, 1],
        (1, 3),
    ));
    let vol = sampled(image(
        Format::Rgba8Unorm,
        (ImageDimension::D3, ViewDimension::D3),
        [4, 4, 4],
        (2, 1),
    ));
    for filter in [Filter::Nearest, Filter::Linear] {
        let given = vec![
            output(256, 7),
            vec![Given::Image(cube.clone())],
            vec![Given::Image(arr.clone())],
            vec![Given::Image(vol.clone())],
            vec![Given::Sampler(
                sampler(filter, filter, AddressMode::Repeat),
                SamplerType::Filtering,
            )],
        ];
        let (model, software) = both(&text, &given, [1, 1, 1]);
        assert_eq!(model, software, "{filter:?}");
    }
}

/// A depth image's texels compared with a reference, projected and not, at
/// a level and gathered.
#[test]
fn a_comparison_filters_and_gathers_each_texel_s_pass() {
    let decls = r"
OpDecorate %img DescriptorSet 0
OpDecorate %img Binding 1
OpDecorate %smp DescriptorSet 0
OpDecorate %smp Binding 2
%img_t = OpTypeImage %float 2D 1 0 0 1 Unknown
%smp_t = OpTypeSampler
%si_t = OpTypeSampledImage %img_t
%pimg = OpTypePointer UniformConstant %img_t
%psmp = OpTypePointer UniformConstant %smp_t
%img = OpVariable %pimg UniformConstant
%smp = OpVariable %psmp UniformConstant
%fq = OpConstant %float 0.1875
%k64 = OpConstant %float 0.015625";
    let body = [
        r"
%xm = OpUMod %uint %x %u8
%xd = OpUDiv %uint %x %u8
%fm = OpConvertUToF %float %xm
%fd = OpConvertUToF %float %xd
%u = OpFMul %float %fm %fq
%v = OpFMul %float %fd %fq
%uv = OpCompositeConstruct %v2f %u %v
%xf = OpConvertUToF %float %x
%ref = OpFMul %float %xf %k64
%i = OpLoad %img_t %img
%s = OpLoad %smp_t %smp
%si = OpSampledImage %si_t %i %s
%d = OpImageSampleDrefExplicitLod %float %si %uv %ref Lod %f0
%uq = OpFMul %float %u %f2
%vq = OpFMul %float %v %f2
%uvq = OpCompositeConstruct %v3f %uq %vq %f2
%ref2 = OpFMul %float %ref %f2
%dp = OpImageSampleProjDrefExplicitLod %float %si %uvq %ref2 Lod %f0
%g = OpImageDrefGather %v4f %si %uv %ref",
        r"
%wd = OpBitcast %uint %d
%wp = OpBitcast %uint %dp
%g0 = OpCompositeExtract %float %g 0
%g2 = OpCompositeExtract %float %g 2
%wg0 = OpBitcast %uint %g0
%wg2 = OpBitcast %uint %g2",
        &stores(4, &[0, 1, 2, 3], &["%wd", "%wp", "%wg0", "%wg2"]),
    ]
    .concat();
    let text = shader("", "%img %smp", decls, &body);
    let floats: Vec<u8> = (0..16u16)
        .flat_map(|k| (f32::from(k) / 16.0).to_bits().to_le_bytes())
        .collect();
    let codes: Vec<u8> = (0..16u16).flat_map(|k| (k * 4369).to_le_bytes()).collect();
    for (format, texels) in [
        (Format::Depth32Float, floats),
        (Format::Depth16Unorm, codes),
    ] {
        let depth = depth_image(format, texels, SampleType::Depth);
        for (filter, compare) in [
            (Filter::Nearest, CompareOp::LessOrEqual),
            (Filter::Linear, CompareOp::Greater),
        ] {
            let comparing = SamplerDesc {
                compare: Some(compare),
                ..sampler(filter, Filter::Nearest, AddressMode::ClampToEdge)
            };
            let given = vec![
                output(256, 7),
                vec![Given::Image(depth.clone())],
                vec![Given::Sampler(comparing, SamplerType::Comparison)],
            ];
            let (model, software) = both(&text, &given, [1, 1, 1]);
            assert_eq!(model, software, "{format:?} {filter:?} {compare:?}");
        }
    }
}

/// A depth compared with itself, as its own fetch reads it, answers as
/// equal at every code, sampled and gathered — a gather at a texel's centre
/// answers the texel itself fourth: a 16-bit code is compared as its format
/// defines it, where the depth type alone would compare a code past nought as
/// less. A reference a whole one either side is held to a normalised depth's
/// range.
#[test]
fn a_depth_compared_with_its_own_read_is_equal() {
    let decls = r"
OpDecorate %img DescriptorSet 0
OpDecorate %img Binding 1
OpDecorate %smp DescriptorSet 0
OpDecorate %smp Binding 2
%img_t = OpTypeImage %float 2D 1 0 0 1 Unknown
%smp_t = OpTypeSampler
%si_t = OpTypeSampledImage %img_t
%pimg = OpTypePointer UniformConstant %img_t
%psmp = OpTypePointer UniformConstant %smp_t
%img = OpVariable %pimg UniformConstant
%smp = OpVariable %psmp UniformConstant
%fq = OpConstant %float 0.25
%fe = OpConstant %float 0.125";
    let body = [
        r"
%xm = OpUMod %uint %x %u4
%xq = OpUDiv %uint %x %u4
%xd = OpUMod %uint %xq %u4
%fm = OpConvertUToF %float %xm
%fd = OpConvertUToF %float %xd
%um = OpFMul %float %fm %fq
%vm = OpFMul %float %fd %fq
%u = OpFAdd %float %um %fe
%v = OpFAdd %float %vm %fe
%uv = OpCompositeConstruct %v2f %u %v
%i = OpLoad %img_t %img
%ix = OpBitcast %int %xm
%iy = OpBitcast %int %xd
%at = OpCompositeConstruct %v2i %ix %iy
%fetched = OpImageFetch %v4f %i %at Lod %i0
%own = OpCompositeExtract %float %fetched 0
%s = OpLoad %smp_t %smp
%si = OpSampledImage %si_t %i %s
%d = OpImageSampleDrefExplicitLod %float %si %uv %own Lod %f0
%below = OpFSub %float %own %f1
%above = OpFAdd %float %own %f1
%dl = OpImageSampleDrefExplicitLod %float %si %uv %below Lod %f0
%dh = OpImageSampleDrefExplicitLod %float %si %uv %above Lod %f0
%g = OpImageDrefGather %v4f %si %uv %own
%g3 = OpCompositeExtract %float %g 3
%wd = OpBitcast %uint %d
%wl = OpBitcast %uint %dl
%wh = OpBitcast %uint %dh
%wg = OpBitcast %uint %g3",
        &stores(4, &[0, 1, 2, 3], &["%wd", "%wl", "%wh", "%wg"]),
    ]
    .concat();
    let text = shader("", "%img %smp", decls, &body);
    let codes: Vec<u8> = [
        0u16, 1, 2, 255, 16_383, 16_384, 32_767, 32_768, 32_769, 40_000, 49_151, 59_102, 65_000,
        65_533, 65_534, 65_535,
    ]
    .into_iter()
    .flat_map(u16::to_le_bytes)
    .collect();
    let floats: Vec<u8> = (0..16u16)
        .flat_map(|k| (f32::from(k) / 15.0).to_bits().to_le_bytes())
        .collect();
    for (format, texels) in [
        (Format::Depth16Unorm, codes),
        (Format::Depth32Float, floats),
    ] {
        let depth = depth_image(format, texels, SampleType::Depth);
        for (compare, equal) in [
            (CompareOp::LessOrEqual, true),
            (CompareOp::GreaterOrEqual, true),
            (CompareOp::Equal, true),
            (CompareOp::Less, false),
            (CompareOp::Greater, false),
            (CompareOp::NotEqual, false),
        ] {
            let comparing = SamplerDesc {
                compare: Some(compare),
                ..sampler(Filter::Nearest, Filter::Nearest, AddressMode::ClampToEdge)
            };
            let given = vec![
                output(4 * 64, 7),
                vec![Given::Image(depth.clone())],
                vec![Given::Sampler(comparing, SamplerType::Comparison)],
            ];
            let (model, software) = both(&text, &given, [1, 1, 1]);
            assert_eq!(model, software, "{format:?} {compare:?}");
            let answer = if equal { 1.0f32 } else { 0.0 };
            assert!(
                words(&model)
                    .chunks(4)
                    .all(|texel| [texel[0], texel[3]] == [answer.to_bits(); 2]),
                "{format:?} {compare:?}"
            );
        }
    }
}

/// A 4×4 depth image of `format` holding `texels`, bound as `sample`.
fn depth_image(format: Format, texels: Vec<u8>, sample: SampleType) -> GivenImage {
    let mut depth = image(
        format,
        (ImageDimension::D2, ViewDimension::D2),
        [4, 4, 1],
        (1, 1),
    );
    depth.sample = sample;
    depth.desc.usage = ImageUsage::SAMPLED
        .with(ImageUsage::TRANSFER_SRC)
        .with(ImageUsage::TRANSFER_DST);
    depth.texels = texels;
    depth
}

/// A depth image's texels sampled and fetched read as their format defines
/// them: a 16-bit code past half as itself, which the depth types read
/// nearer the code below.
#[test]
fn a_depth_read_keeps_its_code() {
    let decls = r"
OpDecorate %img DescriptorSet 0
OpDecorate %img Binding 1
OpDecorate %smp DescriptorSet 0
OpDecorate %smp Binding 2
%img_t = OpTypeImage %float 2D 1 0 0 1 Unknown
%smp_t = OpTypeSampler
%si_t = OpTypeSampledImage %img_t
%pimg = OpTypePointer UniformConstant %img_t
%psmp = OpTypePointer UniformConstant %smp_t
%img = OpVariable %pimg UniformConstant
%smp = OpVariable %psmp UniformConstant
%fq = OpConstant %float 0.25
%fe = OpConstant %float 0.125";
    let body = [
        r"
%xm = OpUMod %uint %x %u4
%xq = OpUDiv %uint %x %u4
%xd = OpUMod %uint %xq %u4
%fm = OpConvertUToF %float %xm
%fd = OpConvertUToF %float %xd
%um = OpFMul %float %fm %fq
%vm = OpFMul %float %fd %fq
%u = OpFAdd %float %um %fe
%v = OpFAdd %float %vm %fe
%uv = OpCompositeConstruct %v2f %u %v
%i = OpLoad %img_t %img
%s = OpLoad %smp_t %smp
%si = OpSampledImage %si_t %i %s
%read = OpImageSampleExplicitLod %v4f %si %uv Lod %f0
%ix = OpBitcast %int %xm
%iy = OpBitcast %int %xd
%at = OpCompositeConstruct %v2i %ix %iy
%fetched = OpImageFetch %v4f %i %at Lod %i0
%r0 = OpCompositeExtract %float %read 0
%t0 = OpCompositeExtract %float %fetched 0
%wr = OpBitcast %uint %r0
%wt = OpBitcast %uint %t0",
        &stores(2, &[0, 1], &["%wr", "%wt"]),
    ]
    .concat();
    let text = shader("", "%img %smp", decls, &body);
    let codes: Vec<u8> = (0..16u16)
        .map(|k| if k == 15 { u16::MAX } else { 32_769 + 2047 * k })
        .flat_map(u16::to_le_bytes)
        .collect();
    let floats: Vec<u8> = (0..16u16)
        .flat_map(|k| (f32::from(k) / 15.0).to_bits().to_le_bytes())
        .collect();
    for (format, texels) in [
        (Format::Depth16Unorm, codes),
        (Format::Depth32Float, floats),
    ] {
        let given = vec![
            output(128, 7),
            vec![Given::Image(depth_image(
                format,
                texels,
                SampleType::UnfilterableDepth,
            ))],
            vec![Given::Sampler(
                sampler(Filter::Nearest, Filter::Nearest, AddressMode::ClampToEdge),
                SamplerType::NonFiltering,
            )],
        ];
        let (model, software) = both(&text, &given, [1, 1, 1]);
        assert_eq!(model, software, "{format:?}");
        let last = &words(&model)[30..32];
        assert_eq!(
            last,
            [1.0f32.to_bits(); 2],
            "{format:?}'s last texel reads one"
        );
    }
}

/// A gather answers a component of its footprint in the software device's
/// order, at a constant offset, a computed one held to the offsets every
/// device takes, and four offsets; a cube's from the faces beside.
#[test]
fn a_gather_answers_its_footprint_in_the_software_device_s_order() {
    let decls = r"
OpDecorate %img DescriptorSet 0
OpDecorate %img Binding 1
OpDecorate %cube DescriptorSet 0
OpDecorate %cube Binding 2
OpDecorate %smp DescriptorSet 0
OpDecorate %smp Binding 3
%img_t = OpTypeImage %float 2D 0 0 0 1 Unknown
%cube_t = OpTypeImage %float Cube 0 0 0 1 Unknown
%smp_t = OpTypeSampler
%si_t = OpTypeSampledImage %img_t
%sc_t = OpTypeSampledImage %cube_t
%pimg = OpTypePointer UniformConstant %img_t
%pcube = OpTypePointer UniformConstant %cube_t
%psmp = OpTypePointer UniformConstant %smp_t
%img = OpVariable %pimg UniformConstant
%cube = OpVariable %pcube UniformConstant
%smp = OpVariable %psmp UniformConstant
%fq = OpConstant %float 0.15625
%i2 = OpConstant %int 2
%im2 = OpConstant %int -2
%off = OpConstantComposite %v2i %im1 %i1
%o0 = OpConstantComposite %v2i %i0 %i0
%o1 = OpConstantComposite %v2i %i2 %i0
%o2 = OpConstantComposite %v2i %i0 %im2
%o3 = OpConstantComposite %v2i %im1 %i1
%arr4 = OpTypeArray %v2i %u4
%four = OpConstantComposite %arr4 %o0 %o1 %o2 %o3
%k3 = OpConstant %int 3";
    let body = [
        r"
%xm = OpUMod %uint %x %u8
%xd = OpUDiv %uint %x %u8
%fm = OpConvertUToF %float %xm
%fd = OpConvertUToF %float %xd
%u = OpFMul %float %fm %fq
%v = OpFMul %float %fd %fq
%uv = OpCompositeConstruct %v2f %u %v
%i = OpLoad %img_t %img
%s = OpLoad %smp_t %smp
%si = OpSampledImage %si_t %i %s
%g1 = OpImageGather %v4f %si %uv %u1 ConstOffset %off
%sx = OpBitcast %int %xm
%cx = OpISub %int %sx %k3
%cxx = OpIMul %int %cx %k3
%sy = OpBitcast %int %xd
%cy = OpISub %int %sy %k3
%cyy = OpIMul %int %cy %k3
%comp = OpCompositeConstruct %v2i %cxx %cyy
%g2 = OpImageGather %v4f %si %uv %u2 Offset %comp
%g3 = OpImageGather %v4f %si %uv %u0 ConstOffsets %four
%dx = OpFSub %float %u %fh
%dy = OpFSub %float %v %fh
%dir = OpCompositeConstruct %v3f %dx %f1 %dy
%ci = OpLoad %cube_t %cube
%cs = OpSampledImage %sc_t %ci %s
%g4 = OpImageGather %v4f %cs %dir %u0",
        r"
%a = OpCompositeExtract %float %g1 0
%b = OpCompositeExtract %float %g2 1
%c = OpCompositeExtract %float %g3 2
%d = OpCompositeExtract %float %g4 3
%wa = OpBitcast %uint %a
%wb = OpBitcast %uint %b
%wc = OpBitcast %uint %c
%wd = OpBitcast %uint %d",
        &stores(4, &[0, 1, 2, 3], &["%wa", "%wb", "%wc", "%wd"]),
    ]
    .concat();
    let text = shader(
        "OpCapability ImageGatherExtended",
        "%img %cube %smp",
        decls,
        &body,
    );
    let img = sampled(image(
        Format::Rgba8Unorm,
        (ImageDimension::D2, ViewDimension::D2),
        [8, 8, 1],
        (1, 1),
    ));
    let cube = sampled(image(
        Format::Rgba8Unorm,
        (ImageDimension::D2, ViewDimension::Cube),
        [4, 4, 1],
        (1, 6),
    ));
    for address in [AddressMode::Repeat, AddressMode::ClampToBorder] {
        let given = vec![
            output(256, 7),
            vec![Given::Image(img.clone())],
            vec![Given::Image(cube.clone())],
            vec![Given::Sampler(
                sampler(Filter::Linear, Filter::Nearest, address),
                SamplerType::Filtering,
            )],
        ];
        let (model, software) = both(&text, &given, [1, 1, 1]);
        assert_eq!(model, software, "{address:?}");
    }
}

/// A view's size at a level, zero past its levels; its levels and its
/// samples; a texel buffer's elements; a cube array's cubes.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "a module's text, an instruction a line"
)]
fn queries_read_the_view_s_sizes_from_the_stream() {
    let decls = r"
OpDecorate %img DescriptorSet 0
OpDecorate %img Binding 1
OpDecorate %ms DescriptorSet 0
OpDecorate %ms Binding 2
OpDecorate %tb DescriptorSet 0
OpDecorate %tb Binding 3
OpDecorate %ca DescriptorSet 0
OpDecorate %ca Binding 4
%img_t = OpTypeImage %float 3D 0 0 0 1 Unknown
%ms_t = OpTypeImage %float 2D 0 0 1 1 Unknown
%tb_t = OpTypeImage %float Buffer 0 0 0 1 Unknown
%ca_t = OpTypeImage %float Cube 0 1 0 1 Unknown
%pimg = OpTypePointer UniformConstant %img_t
%pms = OpTypePointer UniformConstant %ms_t
%ptb = OpTypePointer UniformConstant %tb_t
%pca = OpTypePointer UniformConstant %ca_t
%img = OpVariable %pimg UniformConstant
%ms = OpVariable %pms UniformConstant
%tb = OpVariable %ptb UniformConstant
%ca = OpVariable %pca UniformConstant
%k5 = OpConstant %uint 5";
    let body = [
        r"
%lm = OpUMod %uint %x %k5
%lod = OpBitcast %int %lm
%i = OpLoad %img_t %img
%size = OpImageQuerySizeLod %v3i %i %lod
%levels = OpImageQueryLevels %int %i
%m = OpLoad %ms_t %ms
%samples = OpImageQuerySamples %int %m
%t = OpLoad %tb_t %tb
%elements = OpImageQuerySize %int %t
%c = OpLoad %ca_t %ca
%cubes = OpImageQuerySizeLod %v3i %c %i0",
        r"
%s0 = OpCompositeExtract %int %size 0
%s1 = OpCompositeExtract %int %size 1
%s2 = OpCompositeExtract %int %size 2
%c2 = OpCompositeExtract %int %cubes 2
%words = OpCompositeConstruct %v4i %s0 %s1 %s2 %levels
%more = OpCompositeConstruct %v4i %samples %elements %c2 %i0
%w0 = OpCompositeExtract %int %words 0
%w1 = OpCompositeExtract %int %words 1
%w2 = OpCompositeExtract %int %words 2
%w3 = OpCompositeExtract %int %words 3
%w4 = OpCompositeExtract %int %more 0
%w5 = OpCompositeExtract %int %more 1
%w6 = OpCompositeExtract %int %more 2
%u0w = OpBitcast %uint %w0
%u1w = OpBitcast %uint %w1
%u2w = OpBitcast %uint %w2
%u3w = OpBitcast %uint %w3
%u4w = OpBitcast %uint %w4
%u5w = OpBitcast %uint %w5
%u6w = OpBitcast %uint %w6",
        &stores(
            8,
            &[0, 1, 2, 3, 4, 5, 6],
            &["%u0w", "%u1w", "%u2w", "%u3w", "%u4w", "%u5w", "%u6w"],
        ),
    ]
    .concat();
    let text = shader(
        "OpCapability ImageQuery\nOpCapability SampledBuffer\nOpCapability SampledCubeArray",
        "%img %ms %tb %ca",
        decls,
        &body,
    );
    let vol = image(
        Format::Rgba8Unorm,
        (ImageDimension::D3, ViewDimension::D3),
        [16, 8, 4],
        (4, 1),
    );
    let mut ms = image(
        Format::Rgba8Unorm,
        (ImageDimension::D2, ViewDimension::D2),
        [4, 4, 1],
        (1, 1),
    );
    ms.desc.samples = 4;
    ms.desc.usage = ImageUsage::SAMPLED.with(ImageUsage::COLOR_ATTACHMENT);
    ms.texels.clear();
    let ca = image(
        Format::Rgba8Unorm,
        (ImageDimension::D2, ViewDimension::CubeArray),
        [4, 4, 1],
        (1, 12),
    );
    let given = vec![
        output(512, 7),
        vec![Given::Image(vol)],
        vec![Given::Image(ms)],
        vec![Given::TexelBuffer(Format::Rgba8Unorm, vec![0; 13])],
        vec![Given::Image(ca)],
    ];
    let (model, software) = both(&text, &given, [1, 1, 1]);
    assert_eq!(model, software);
    let out = words(&model);
    assert_eq!(&out[..8], &[16, 8, 4, 4, 4, 13, 2, 7], "the first level's");
    assert_eq!(&out[32..36], &[0, 0, 0, 4], "past the view's levels");
}

/// An atomic through a texel pointer reaches the texel where its level lays
/// it, in each tiling, layer and slice, and in a texel buffer; one past the
/// view reaches nothing and reads zero.
#[test]
fn a_texel_pointer_s_atomic_reaches_the_texel_its_layout_places() {
    let decls = r"
OpDecorate %img DescriptorSet 0
OpDecorate %img Binding 1
%img_t = OpTypeImage %uint 2D 0 1 0 2 R32ui
%pimg = OpTypePointer UniformConstant %img_t
%img = OpVariable %pimg UniformConstant
%ptexel = OpTypePointer Image %uint
%k7 = OpConstant %uint 7
%k5 = OpConstant %uint 5
%k3 = OpConstant %uint 3
%k100 = OpConstant %uint 100";
    let body = r"
%a = OpIMul %uint %x %k7
%b = OpIMul %uint %x %k5
%xm = OpUMod %uint %a %k100
%ym = OpUMod %uint %b %k100
%lm = OpUMod %uint %x %k3
%cx = OpBitcast %int %xm
%cy = OpBitcast %int %ym
%cl = OpBitcast %int %lm
%at = OpCompositeConstruct %v3i %cx %cy %cl
%tp = OpImageTexelPointer %ptexel %img %at %u0
%old = OpAtomicIAdd %uint %tp %u1 %u0 %x
%p = OpAccessChain %pu %out %u0 %x
OpStore %p %old";
    let text = shader("", "%img", decls, body);
    for extent in [
        [3, 70, 1],
        [70, 3, 1],
        [16, 12, 1],
        [72, 72, 1],
        [64, 512, 1],
    ] {
        let img = image(
            Format::R32Uint,
            (ImageDimension::D2, ViewDimension::D2Array),
            extent,
            (1, 2),
        );
        let given = vec![output(64, 7), vec![Given::Image(img)]];
        let (model, software) = both(&text, &given, [1, 1, 1]);
        assert_eq!(model, software, "{extent:?}");
        assert!(
            words(&model).contains(&0),
            "a texel past the view reads zero"
        );
    }
}

/// A texel pointer whose thread switched since its last multiply, which
/// loses rtop: its address is still each of its utile's bits times the
/// view's step for it, admitted and reaching the texel the layout places, in
/// every tiling.
#[test]
fn a_texel_pointer_after_a_thread_switch_is_admitted_and_reaches_its_texel() {
    let decls = r"
OpDecorate %img DescriptorSet 0
OpDecorate %img Binding 1
%img_t = OpTypeImage %uint 2D 0 1 0 2 R32ui
%pimg = OpTypePointer UniformConstant %img_t
%img = OpVariable %pimg UniformConstant
%ptexel = OpTypePointer Image %uint";
    let body = r"
%y = OpShiftRightLogical %uint %x %u1
%cx = OpBitcast %int %x
%cy = OpBitcast %int %y
%at = OpCompositeConstruct %v3i %cx %cy %i0
%loaded = OpLoad %img_t %img
%read = OpImageRead %v4u %loaded %at
%was = OpCompositeExtract %uint %read 0
%tp = OpImageTexelPointer %ptexel %img %at %u0
%old = OpAtomicIAdd %uint %tp %u1 %u0 %x
%sum = OpIAdd %uint %old %was
%p = OpAccessChain %pu %out %u0 %x
OpStore %p %sum";
    let text = shader("", "%img", decls, body);
    for extent in [[3, 70, 1], [16, 12, 1], [72, 72, 1], [64, 512, 1]] {
        let img = image(
            Format::R32Uint,
            (ImageDimension::D2, ViewDimension::D2Array),
            extent,
            (1, 1),
        );
        let given = vec![output(64, 7), vec![Given::Image(img)]];
        let (model, software) = both(&text, &given, [1, 1, 1]);
        assert_eq!(model, software, "{extent:?}");
    }
}

/// A descriptor each lane names for itself, which no module the validator
/// admits yields but the IR may: each lane's fetch, query and write that
/// descriptor's, and a lane naming one past its binding answered as one past
/// it is — the IR's handles pointed at a varying register to name them.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "a module's text, an instruction a line"
)]
fn a_descriptor_each_lane_names_answers_that_lane_alone() {
    let decls = r"
OpDecorate %imgs DescriptorSet 0
OpDecorate %imgs Binding 1
OpDecorate %dsts DescriptorSet 0
OpDecorate %dsts Binding 2
%img_t = OpTypeImage %uint 2D 0 0 0 1 Unknown
%dst_t = OpTypeImage %uint 2D 0 0 0 2 R32ui
%arr_t = OpTypeArray %img_t %u3
%darr_t = OpTypeArray %dst_t %u2
%pimgs = OpTypePointer UniformConstant %arr_t
%pdsts = OpTypePointer UniformConstant %darr_t
%pimg = OpTypePointer UniformConstant %img_t
%pdst = OpTypePointer UniformConstant %dst_t
%imgs = OpVariable %pimgs UniformConstant
%dsts = OpVariable %pdsts UniformConstant";
    let body = [
        r"
%k = OpUMod %uint %x %u4
%ki = OpBitcast %int %k
%at = OpCompositeConstruct %v2i %ki %i0
%pi = OpAccessChain %pimg %imgs %u0
%i = OpLoad %img_t %pi
%f = OpImageFetch %v4u %i %at
%size = OpImageQuerySizeLod %v2i %i %i0",
        r"
%fx0 = OpCompositeExtract %uint %f 0
%fx3 = OpCompositeExtract %uint %f 3
%s0 = OpCompositeExtract %int %size 0
%w2 = OpBitcast %uint %s0
%pd = OpAccessChain %pdst %dsts %u0
%d = OpLoad %dst_t %pd
%xm = OpUMod %uint %x %u8
%xd = OpUDiv %uint %x %u8
%xi = OpBitcast %int %xm
%yi = OpBitcast %int %xd
%dat = OpCompositeConstruct %v2i %xi %yi
%value = OpCompositeConstruct %v4u %x %u0 %u0 %u0
OpImageWrite %d %dat %value",
        &stores(4, &[0, 1, 2], &["%fx0", "%fx3", "%w2"]),
    ]
    .concat();
    let text = shader("OpCapability ImageQuery", "%imgs %dsts", decls, &body);
    let module = admitted_text(&text);
    let setting = dispatch(&module);
    let (mut lowered, point) = lowered(&module, &setting);
    // A fetch's and a query's handle the register holding the fetch's
    // coordinate, naming descriptor `x % 4` of three; a write's its own,
    // naming `x % 8` of two. A query's coordinate is its handle.
    let fetched = lowered
        .images
        .iter()
        .find(|image| image.op == ImageOp::Fetch)
        .expect("the fetch")
        .coord;
    for image in &mut lowered.images {
        image.handle = match image.op {
            ImageOp::Write { .. } => image.coord,
            _ => fetched,
        };
    }
    let program = super::compile(lowered, point, &setting).expect("compiled");
    let stores: Vec<u8> = program.bindings.iter().map(|b| stored(point, b)).collect();
    crate::admit::admit(
        &program,
        &setting,
        &crate::admit::Layout {
            bindings: &program.bindings,
            stores: &stores,
            max_workgroup_bytes: 1 << 16,
            max_scratch_bytes: 1 << 20,
            push_bytes: 256,
        },
    )
    .expect("admitted");
    let imgs = (0u32..3)
        .map(|e| {
            let mut img = image(
                Format::R32Uint,
                (ImageDimension::D2, ViewDimension::D2),
                [4 + e, 1, 1],
                (1, 1),
            );
            img.sample = SampleType::Uint;
            img.texels = (0..4 + e).flat_map(|_| (10 + e).to_le_bytes()).collect();
            Given::Image(img)
        })
        .collect();
    let dsts = (0..2)
        .map(|_| {
            let mut dst = image(
                Format::R32Uint,
                (ImageDimension::D2, ViewDimension::D2),
                [8, 8, 1],
                (1, 1),
            );
            dst.texels.clear();
            Given::Image(dst)
        })
        .collect();
    let given = vec![output(256, 7), imgs, dsts];
    let ran = ran_given(&program, &given, &[], [1, 1, 1]);
    let out = words(&ran);
    for lane in 0..64u32 {
        let k = lane % 4;
        let at = (lane * 4) as usize;
        let expected = if k < 3 { [10 + k, 1, 4 + k] } else { [0, 1, 0] };
        assert_eq!(&out[at..at + 3], &expected, "lane {lane}");
    }
    for (e, held) in ran[2].iter().enumerate() {
        let Held::Texels(texels) = held else {
            panic!("{held:?}");
        };
        for lane in 0..64u32 {
            let (x, y) = (lane % 8, lane / 8);
            let at = ((y * 8 + x) * 4) as usize;
            let word = u32::from_le_bytes(texels[at..at + 4].try_into().expect("a word"));
            let expected = if x as usize == e { lane } else { 0 };
            assert_eq!(word, expected, "descriptor {e} at {x}, {y}");
        }
    }
}

/// Each storage format a texel is written in, packed as the software device
/// packs it: values past each channel's range, negatives, infinities and
/// `NaN`s among them.
#[test]
fn each_storage_format_packs_a_texel_as_the_software_device_packs_it() {
    let mut written = 0;
    for format in Format::ALL {
        let Some(declared) = format.storage_format() else {
            continue;
        };
        let (sampled_type, vector, value) = match format.component() {
            Component::Float => (
                "%float",
                "%v4f",
                "%xf = OpConvertUToF %float %x\n%a = OpFMul %float %xf %k16\n%b = OpFSub %float %a %k15\n%nan = OpBitcast %float %knan\n%inf = OpBitcast %float %kinf\n%sel = OpULessThan %bool %x %u2\n%c = OpSelect %float %sel %nan %b\n%sel2 = OpUGreaterThan %bool %x %k60\n%d = OpSelect %float %sel2 %inf %a\n%fine = OpFMul %float %xf %k128\n%e = OpFAdd %float %fine %f1\n%coarse = OpFMul %float %xf %k64\n%g = OpFAdd %float %coarse %f1\n%h = OpSelect %float %sel2 %d %e\n%value = OpCompositeConstruct %v4f %c %h %g %a",
            ),
            Component::Sint => (
                "%int",
                "%v4i",
                "%xi = OpBitcast %int %x\n%a = OpIMul %int %xi %kp\n%b = OpISub %int %a %km\n%value = OpCompositeConstruct %v4i %a %b %xi %b",
            ),
            Component::Uint => (
                "%uint",
                "%v4u",
                "%a = OpIMul %uint %x %kup\n%b = OpISub %uint %a %kum\n%value = OpCompositeConstruct %v4u %a %b %x %b",
            ),
        };
        let _ = vector;
        let decls = alloc::format!(
            "OpDecorate %dst DescriptorSet 0\nOpDecorate %dst Binding 1\n%dst_t = OpTypeImage {sampled_type} 2D 0 0 0 2 {}\n%pdst = OpTypePointer UniformConstant %dst_t\n%dst = OpVariable %pdst UniformConstant\n%k16 = OpConstant %float 0.0625\n%k15 = OpConstant %float 1.5\n%k128 = OpConstant %float 0.0078125\n%k64 = OpConstant %float 0.015625\n%knan = OpConstant %uint 0x7fc00001\n%kinf = OpConstant %uint 0xff800000\n%k60 = OpConstant %uint 60\n%kp = OpConstant %int 4111\n%km = OpConstant %int 70000\n%kup = OpConstant %uint 4111\n%kum = OpConstant %uint 70000",
            declared.0
        );
        let body = alloc::format!(
            "%xm = OpUMod %uint %x %u8\n%xd = OpUDiv %uint %x %u8\n%cx = OpBitcast %int %xm\n%cy = OpBitcast %int %xd\n%at = OpCompositeConstruct %v2i %cx %cy\n{value}\n%target = OpLoad %dst_t %dst\nOpImageWrite %target %at %value"
        );
        let text = shader(
            "OpCapability StorageImageExtendedFormats",
            "%dst",
            &decls,
            &body,
        );
        let mut dst = image(
            format,
            (ImageDimension::D2, ViewDimension::D2),
            [8, 8, 1],
            (1, 1),
        );
        dst.texels.clear();
        let given = vec![output(4, 0), vec![Given::Image(dst)]];
        let module = admitted_text(&text);
        let gpu = SoftwareGpu::new(LANES).expect("a software device");
        let Ok(software) = gpu.run_given(module, &[], &given, [1, 1, 1]) else {
            // A format the software device writes no image of.
            continue;
        };
        let program = super::tests::compiled_from(&admitted_text(&text));
        let model = ran_given(&program, &given, &[], [1, 1, 1]);
        assert_eq!(model, software, "{format:?}");
        written += 1;
    }
    assert!(written >= 30, "{written} formats written");
}

/// A storage image and a storage texel buffer whose bindings name no
/// format read each texel as their view's format holds it, every format the
/// V3D stores, as the software device reads them.
#[test]
fn storage_reads_naming_no_format_read_each_texel_as_its_format_holds_it() {
    let mut read = 0;
    for format in Format::ALL {
        if !format.storage_format().is_some_and(crate::compile::writes) {
            continue;
        }
        let (sampled_type, vector, words_of) = match format.component() {
            Component::Float => ("%float", "%v4f", "OpBitcast"),
            Component::Sint => ("%int", "%v4i", "OpBitcast"),
            Component::Uint => ("%uint", "%v4u", "OpCopyObject"),
        };
        let decls = alloc::format!(
            "OpDecorate %img DescriptorSet 0\nOpDecorate %img Binding 1\nOpDecorate %buf DescriptorSet 0\nOpDecorate %buf Binding 2\n%img_t = OpTypeImage {sampled_type} 2D 0 0 0 2 Unknown\n%buf_t = OpTypeImage {sampled_type} Buffer 0 0 0 2 Unknown\n%pimg = OpTypePointer UniformConstant %img_t\n%pbuf = OpTypePointer UniformConstant %buf_t\n%img = OpVariable %pimg UniformConstant\n%buf = OpVariable %pbuf UniformConstant"
        );
        let mut body = alloc::format!(
            "%xm = OpUMod %uint %x %u8\n%xd = OpUDiv %uint %x %u8\n%cx = OpBitcast %int %xm\n%cy = OpBitcast %int %xd\n%at = OpCompositeConstruct %v2i %cx %cy\n%xi = OpBitcast %int %x\n%i = OpLoad %img_t %img\n%it = OpImageRead {vector} %i %at\n%iu = {words_of} %v4u %it\n%b = OpLoad %buf_t %buf\n%bt = OpImageRead {vector} %b %xi\n%bu = {words_of} %v4u %bt\n"
        );
        for k in 0..4 {
            let _ = write!(
                body,
                "%ic{k} = OpCompositeExtract %uint %iu {k}\n%bc{k} = OpCompositeExtract %uint %bu {k}\n"
            );
        }
        body.push_str(&stores(
            8,
            &[0, 1, 2, 3, 4, 5, 6, 7],
            &[
                "%ic0", "%ic1", "%ic2", "%ic3", "%bc0", "%bc1", "%bc2", "%bc3",
            ],
        ));
        let text = shader(
            "OpCapability StorageImageReadWithoutFormat\nOpCapability ImageBuffer",
            "%img %buf",
            &decls,
            &body,
        );
        let texel = format.copy_bytes(Aspects::COLOR).expect("a colour");
        let words = (0..(64 * texel).div_ceil(4))
            .map(|k| k.wrapping_mul(0x9e37_79b9) ^ 0x0102_0304)
            .collect();
        let given = vec![
            output(64 * 8, 7),
            vec![Given::Image(image(
                format,
                (ImageDimension::D2, ViewDimension::D2),
                [8, 8, 1],
                (1, 1),
            ))],
            vec![Given::TexelBuffer(format, words)],
        ];
        let (model, software) = both(&text, &given, [1, 1, 1]);
        assert_eq!(model, software, "{format:?}");
        read += 1;
    }
    assert!(read >= 30, "{read} formats read");
}

/// Texel buffers, rows of layers and volumes read, written and reached by
/// an atomic where they hold each texel, and nowhere past them.
#[test]
fn texel_buffers_rows_and_volumes_are_read_written_and_reached() {
    let decls = r"
OpDecorate %tb DescriptorSet 0
OpDecorate %tb Binding 1
OpDecorate %ub DescriptorSet 0
OpDecorate %ub Binding 2
OpDecorate %row DescriptorSet 0
OpDecorate %row Binding 3
OpDecorate %vol DescriptorSet 0
OpDecorate %vol Binding 4
%tb_t = OpTypeImage %uint Buffer 0 0 0 2 R32ui
%ub_t = OpTypeImage %float Buffer 0 0 0 1 Unknown
%row_t = OpTypeImage %uint 1D 0 1 0 2 R32ui
%vol_t = OpTypeImage %uint 3D 0 0 0 2 R32ui
%ptb = OpTypePointer UniformConstant %tb_t
%pub = OpTypePointer UniformConstant %ub_t
%prow = OpTypePointer UniformConstant %row_t
%pvol = OpTypePointer UniformConstant %vol_t
%tb = OpVariable %ptb UniformConstant
%ub = OpVariable %pub UniformConstant
%row = OpVariable %prow UniformConstant
%vol = OpVariable %pvol UniformConstant
%ptexel = OpTypePointer Image %uint
%k3 = OpConstant %uint 3
%k5 = OpConstant %uint 5
%k70 = OpConstant %uint 70";
    let body = [
        r"
%e = OpISub %uint %x %u3
%ei = OpBitcast %int %e
%t = OpLoad %tb_t %tb
%r = OpImageRead %v4u %t %ei
%r0 = OpCompositeExtract %uint %r 0
%sq = OpIMul %uint %x %x
%wv = OpCompositeConstruct %v4u %sq %u0 %u0 %u0
OpImageWrite %t %ei %wv
%u = OpLoad %ub_t %ub
%f = OpImageFetch %v4f %u %ei
%f1x = OpCompositeExtract %float %f 1
%f1w = OpBitcast %uint %f1x
%xm = OpUMod %uint %x %u10
%xd = OpUDiv %uint %x %u10
%xi = OpBitcast %int %xm
%li = OpBitcast %int %xd
%rat = OpCompositeConstruct %v2i %xi %li
%rw = OpLoad %row_t %row
%rr = OpImageRead %v4u %rw %rat
%rr0 = OpCompositeExtract %uint %rr 0
OpImageWrite %rw %rat %wv
%a = OpUMod %uint %x %u4
%b0 = OpUDiv %uint %x %u4
%b = OpUMod %uint %b0 %k5
%c = OpUDiv %uint %x %u10
%ai = OpBitcast %int %a
%bi = OpBitcast %int %b
%ci = OpBitcast %int %c
%vat = OpCompositeConstruct %v3i %ai %bi %ci
%tp = OpImageTexelPointer %ptexel %vol %vat %u0
%old = OpAtomicIAdd %uint %tp %u1 %u0 %x
%tq = OpImageTexelPointer %ptexel %tb %ei %u0
%oldb = OpAtomicIAdd %uint %tq %u1 %u0 %k70",
        &stores(
            8,
            &[0, 1, 2, 3, 4],
            &["%r0", "%f1w", "%rr0", "%old", "%oldb"],
        ),
        r"",
    ]
    .concat();
    let text = shader(
        "OpCapability ImageBuffer\nOpCapability SampledBuffer\nOpCapability Image1D",
        "%tb %ub %row %vol",
        decls,
        &body,
    );
    let row = image(
        Format::R32Uint,
        (ImageDimension::D1, ViewDimension::D1Array),
        [9, 1, 1],
        (1, 5),
    );
    let vol = image(
        Format::R32Uint,
        (ImageDimension::D3, ViewDimension::D3),
        [4, 5, 5],
        (1, 1),
    );
    let given = vec![
        output(512, 7),
        vec![Given::TexelBuffer(Format::R32Uint, (100..150).collect())],
        vec![Given::TexelBuffer(
            Format::Rgba8Unorm,
            (0..40).map(|k| k * 0x0103_0507).collect(),
        )],
        vec![Given::Image(row)],
        vec![Given::Image(vol)],
    ];
    let (model, software) = both(&text, &given, [1, 1, 1]);
    assert_eq!(model, software);
}

/// A sample at a level its derivatives give, projected, offset, or through
/// coordinates counting texels, as the software device samples it: the
/// level found in the shader to within the SFU's estimates.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "a module's text, an instruction a line"
)]
fn derivatives_projections_offsets_and_texel_coordinates_sample_as_the_software_device() {
    let decls = r"
OpDecorate %img DescriptorSet 0
OpDecorate %img Binding 1
OpDecorate %cube DescriptorSet 0
OpDecorate %cube Binding 2
OpDecorate %flat DescriptorSet 0
OpDecorate %flat Binding 3
OpDecorate %smp DescriptorSet 0
OpDecorate %smp Binding 4
%img_t = OpTypeImage %float 2D 0 0 0 1 Unknown
%cube_t = OpTypeImage %float Cube 0 0 0 1 Unknown
%smp_t = OpTypeSampler
%si_t = OpTypeSampledImage %img_t
%sc_t = OpTypeSampledImage %cube_t
%pimg = OpTypePointer UniformConstant %img_t
%pcube = OpTypePointer UniformConstant %cube_t
%pflat = OpTypePointer UniformConstant %si_t
%psmp = OpTypePointer UniformConstant %smp_t
%img = OpVariable %pimg UniformConstant
%cube = OpVariable %pcube UniformConstant
%flat = OpVariable %pflat UniformConstant
%smp = OpVariable %psmp UniformConstant
%fq = OpConstant %float 0.0625
%fe = OpConstant %float 0.125
%i2 = OpConstant %int 2
%off = OpConstantComposite %v2i %i2 %im1";
    let body = [
        r"
%xm = OpUMod %uint %x %u8
%xd = OpUDiv %uint %x %u8
%fm = OpConvertUToF %float %xm
%fd = OpConvertUToF %float %xd
%u = OpFMul %float %fm %fe
%v = OpFMul %float %fd %fe
%uv = OpCompositeConstruct %v2f %u %v
%g = OpFMul %float %fd %fq
%dx = OpCompositeConstruct %v2f %g %f0
%dy = OpCompositeConstruct %v2f %f0 %fq
%i = OpLoad %img_t %img
%s = OpLoad %smp_t %smp
%si = OpSampledImage %si_t %i %s
%tg = OpImageSampleExplicitLod %v4f %si %uv Grad %dx %dy
%uq = OpFMul %float %u %f2
%vq = OpFMul %float %v %f2
%uvq = OpCompositeConstruct %v3f %uq %vq %f2
%tp = OpImageSampleProjExplicitLod %v4f %si %uvq Lod %fh
%to = OpImageSampleExplicitLod %v4f %si %uv Lod|ConstOffset %f0 %off
%dirx = OpFSub %float %u %fh
%dir = OpCompositeConstruct %v3f %dirx %f1 %v
%gc = OpCompositeConstruct %v3f %g %f0 %fq
%ci = OpLoad %cube_t %cube
%cs = OpSampledImage %sc_t %ci %s
%tc = OpImageSampleExplicitLod %v4f %cs %dir Grad %gc %gc
%fl = OpLoad %si_t %flat
%tx = OpFMul %float %fm %f2
%ty = OpFMul %float %fd %fh
%txy = OpCompositeConstruct %v2f %tx %ty
%tu = OpImageSampleExplicitLod %v4f %fl %txy Lod %f0",
        r"
%g0 = OpCompositeExtract %float %tg 0
%p0x = OpCompositeExtract %float %tp 0
%o0 = OpCompositeExtract %float %to 0
%c0 = OpCompositeExtract %float %tc 0
%u0x = OpCompositeExtract %float %tu 0
%w0 = OpBitcast %uint %g0
%w1 = OpBitcast %uint %p0x
%w2 = OpBitcast %uint %o0
%w3 = OpBitcast %uint %c0
%w4 = OpBitcast %uint %u0x",
        &stores(8, &[0, 1, 2, 3, 4], &["%w0", "%w1", "%w2", "%w3", "%w4"]),
    ]
    .concat();
    let text = shader("", "%img %cube %flat %smp", decls, &body);
    let img = sampled(image(
        Format::Rgba8Unorm,
        (ImageDimension::D2, ViewDimension::D2),
        [16, 16, 1],
        (5, 1),
    ));
    let cube = sampled(image(
        Format::Rgba8Unorm,
        (ImageDimension::D2, ViewDimension::Cube),
        [8, 8, 1],
        (4, 6),
    ));
    let mut flat = sampled(image(
        Format::Rgba8Unorm,
        (ImageDimension::D2, ViewDimension::D2),
        [16, 4, 1],
        (1, 1),
    ));
    flat.sampler = Some((
        SamplerDesc {
            unnormalized: true,
            lod_max: 0.0,
            ..sampler(Filter::Linear, Filter::Nearest, AddressMode::ClampToEdge)
        },
        SamplerType::Unnormalized,
    ));
    let given = vec![
        output(512, 7),
        vec![Given::Image(img)],
        vec![Given::Image(cube)],
        vec![Given::Image(flat)],
        vec![Given::Sampler(
            sampler(Filter::Linear, Filter::Linear, AddressMode::Repeat),
            SamplerType::Filtering,
        )],
    ];
    let (model, software) = both(&text, &given, [1, 1, 1]);
    let (model, software) = (words(&model), words(&software));
    for (k, (&m, &s)) in model.iter().zip(software).enumerate() {
        let (m, s) = (f32::from_bits(m), f32::from_bits(s));
        // Gradients' levels the SFU's logarithm and root estimate.
        let close = if k % 8 == 0 || k % 8 == 3 {
            (m - s).abs() <= 1.0 / 128.0
        } else {
            m.to_bits() == s.to_bits()
        };
        assert!(
            close,
            "word {k}: {m} on the model, {s} on the software device"
        );
    }
}

/// A four-sample image's sample `s` of texel `(x, y)` fetched from texel
/// `(2x + s % 2, 2y + s / 2)` of its doubled level, and a sample past its
/// four read as zeros: the model alone, as no copy fills such an image.
#[test]
fn a_sample_of_a_four_sample_image_is_fetched_from_its_doubled_level() {
    let decls = r"
OpDecorate %ms DescriptorSet 0
OpDecorate %ms Binding 1
%ms_t = OpTypeImage %uint 2D 0 0 1 1 Unknown
%pms = OpTypePointer UniformConstant %ms_t
%ms = OpVariable %pms UniformConstant
%k5 = OpConstant %uint 5";
    let body = r"
%s = OpUMod %uint %x %k5
%rest = OpUDiv %uint %x %k5
%xm = OpUMod %uint %rest %u4
%yd = OpUDiv %uint %rest %u4
%si = OpBitcast %int %s
%xi = OpBitcast %int %xm
%yi = OpBitcast %int %yd
%at = OpCompositeConstruct %v2i %xi %yi
%m = OpLoad %ms_t %ms
%f = OpImageFetch %v4u %m %at Sample %si
%first = OpCompositeExtract %uint %f 0
%p = OpAccessChain %pu %out %u0 %x
OpStore %p %first";
    let text = shader("", "%ms", decls, body);
    let program = super::tests::compiled_from(&admitted_text(&text));
    let mut ms = image(
        Format::R32Uint,
        (ImageDimension::D2, ViewDimension::D2),
        [4, 4, 1],
        (1, 1),
    );
    ms.desc.samples = 4;
    ms.desc.usage = ImageUsage::SAMPLED.with(ImageUsage::COLOR_ATTACHMENT);
    ms.texels.clear();
    let given = vec![output(64, 7), vec![Given::Image(ms)]];
    let (mut memory, placed, supply) = prepared(&program, &given, &[], [1, 1, 1]);
    let image = &placed[1][0];
    let (_, layout) = image.image.as_ref().expect("an image");
    // Each texel of the doubled level holds its own place.
    for y in 0..8 {
        for x in 0..8 {
            let offset = layout.texel_offset(0, 0, [x, y, 0]).expect("laid out");
            memory
                .store(
                    image.address + u32::try_from(offset).expect("small"),
                    y * 8 + x,
                )
                .expect("in memory");
        }
    }
    run(&program, &mut memory, &supply).unwrap_or_else(|fault| panic!("{fault:?}"));
    let out = placed[0][0].address;
    for lane in 0..64u32 {
        let (s, rest) = (lane % 5, lane / 5);
        let (x, y) = (rest % 4, rest / 4);
        let expected = if s < 4 && y < 4 {
            (2 * y + s / 2) * 8 + 2 * x + s % 2
        } else {
            0
        };
        let got = memory.load(out + 4 * lane).expect("in memory");
        assert_eq!(got, expected, "lane {lane}: sample {s} of {x}, {y}");
    }
}

/// A coordinate of other words than its image's declared shape takes is a
/// broken front-end guarantee, refused rather than read past.
#[test]
fn a_coordinate_unlike_its_image_s_shape_is_refused() {
    let decls = r"
OpDecorate %src DescriptorSet 0
OpDecorate %src Binding 1
%src_t = OpTypeImage %uint 2D 0 1 0 2 R32ui
%psrc = OpTypePointer UniformConstant %src_t
%src = OpVariable %psrc UniformConstant";
    let body = r"
%xi = OpBitcast %int %x
%at = OpCompositeConstruct %v3i %xi %i0 %i0
%s = OpLoad %src_t %src
%texel = OpImageRead %v4u %s %at
%first = OpCompositeExtract %uint %texel 0
%p = OpAccessChain %pu %out %u0 %x
OpStore %p %first";
    let module = admitted_text(&shader("", "%src", decls, body));
    let setting = dispatch(&module);
    let compiled = |coords: u8| {
        let (mut shader, point) = lowered(&module, &setting);
        for image in &mut shader.images {
            image.coords = coords;
        }
        super::compile(shader, point, &setting).map(drop)
    };
    assert_eq!(compiled(3), Ok(()));
    assert_eq!(compiled(2), Err(super::Refusal::Malformed));
}

/// What admission is told a texel takes is as many words as its bytes fill, of every format
/// the compiler writes.
#[test]
fn a_stored_texel_s_words_are_what_its_bytes_fill() {
    let mut written = 0;
    for format in Format::ALL {
        let Some(declared) = format.storage_format() else {
            continue;
        };
        let shape = ImageShape {
            dim: Dim::DIM_2D,
            arrayed: false,
            multisampled: false,
            component: Component::Float,
            format: declared,
        };
        for kind in [
            BindingKind::StorageImage(shape),
            BindingKind::StorageTexelBuffer(shape),
        ] {
            let words = super::stored_words(kind);
            assert_eq!(words != 0, super::writes(declared), "{format:?}");
            if words != 0 {
                let bytes = texel_bytes(format).expect("a texel").get();
                assert_eq!(u32::from(words), bytes.div_ceil(4), "{format:?}");
                written += 1;
            }
        }
        assert_eq!(super::stored_words(BindingKind::SampledImage(shape)), 0);
    }
    assert!(written > 40, "{written}");
    let unsaid = ImageShape {
        dim: Dim::DIM_2D,
        arrayed: false,
        multisampled: false,
        component: Component::Float,
        format: ImageFormat::UNKNOWN,
    };
    assert_eq!(super::stored_words(BindingKind::StorageImage(unsaid)), 0);
}
