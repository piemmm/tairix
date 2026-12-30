//! Compiled vertex stages run on the QPU model over batches of the VPM
//! (`plans/GPU.md` GP9.8.2): the attributes each fetches held to what the
//! software device's vertices are given, and the rows each gives to what the
//! binner and the renderer read of them.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;

use tairix_gpu::testing::draw::{SceneCount, SceneDraw};
use tairix_gpu::{
    ColourTarget, Format, FormatFeatures, Topology, VertexAttribute, VertexBuffer, VertexStep,
};
use tairix_spirv::Component;

use super::tests::{admitted_text, try_compiled_for, wgsl};
use super::Refusal;
use crate::model::{listing, run_vertices, Lanes, Memory, Reach, Supply, VertexBatch, N};
use crate::program::{
    Attribute, Form, Gives, Program, Setting, VertexForm, VertexSetting, LANES, MAX_POINT_SIZE,
    PLACE_ROWS, SHADED_ROWS,
};
use crate::qpu::{Dest, Instruction, Magic};
use crate::scene_tests::{
    drawn_by_software, filling, replacing, whole, words_of, FILLED, ONE_SAMPLE,
};
use crate::texture::block_phase;

/// The vertices and the instances a test draws, each vertex a point on a
/// pixel of its own: its number's low bits along a row, its instance's down.
const SIDE: u32 = LANES;

/// Where a test's attributes and its line of zeros lie in the model's memory.
const ATTRIBUTES: u32 = 0x1000;
const ZEROS: u32 = 0x100;

/// How many bits each value a stage is given and gives has.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Width {
    Thirty2,
    Sixteen,
}

impl Width {
    /// The name of four of a component's.
    const fn four(self, component: Component) -> &'static str {
        match (self, component) {
            (Self::Thirty2, Component::Float) => "v4float",
            (Self::Thirty2, Component::Uint) => "v4uint",
            (Self::Thirty2, Component::Sint) => "v4int",
            (Self::Sixteen, Component::Float) => "v4half",
            (Self::Sixteen, Component::Uint) => "v4ushort",
            (Self::Sixteen, Component::Sint) => "v4short",
        }
    }

    /// What a module of them declares past `Shader`, and past [`TYPES`].
    const fn declared(self) -> (&'static str, &'static str) {
        match self {
            Self::Thirty2 => ("", ""),
            Self::Sixteen => (
                "OpCapability StorageInputOutput16\n",
                "%half = OpTypeFloat 16
%ushort = OpTypeInt 16 0
%short = OpTypeInt 16 1
%v4half = OpTypeVector %half 4
%v4ushort = OpTypeVector %ushort 4
%v4short = OpTypeVector %short 4
%i_v4half = OpTypePointer Input %v4half
%i_v4ushort = OpTypePointer Input %v4ushort
%i_v4short = OpTypePointer Input %v4short
%o_v4half = OpTypePointer Output %v4half
%o_v4ushort = OpTypePointer Output %v4ushort
%o_v4short = OpTypePointer Output %v4short
",
            ),
        }
    }

    /// The word a row gives of `component` as the 32 bits it is: an integer of
    /// 16 lies in its low half, the high one clear.
    fn given(self, component: Component, row: u32) -> u32 {
        if (self, component) != (Self::Sixteen, Component::Sint) {
            return row;
        }
        let [low, high, 0, 0] = row.to_le_bytes() else {
            panic!("{row:#x} is no 16-bit integer's word");
        };
        i32::from(i16::from_le_bytes([low, high])).cast_unsigned()
    }
}

const TYPES: &str = "%void = OpTypeVoid
%fn = OpTypeFunction %void
%float = OpTypeFloat 32
%uint = OpTypeInt 32 0
%int = OpTypeInt 32 1
%v4float = OpTypeVector %float 4
%v4uint = OpTypeVector %uint 4
%v4int = OpTypeVector %int 4
%i_v4float = OpTypePointer Input %v4float
%i_v4uint = OpTypePointer Input %v4uint
%i_v4int = OpTypePointer Input %v4int
%o_v4float = OpTypePointer Output %v4float
%o_v4uint = OpTypePointer Output %v4uint
%o_v4int = OpTypePointer Output %v4int
%o_float = OpTypePointer Output %float
%i_int = OpTypePointer Input %int
";

/// A vertex stage passing an attribute of four of each of `kinds` at its own
/// location through to its output there, its place that of its pixel.
fn passing(kinds: &[Component], width: Width) -> String {
    let (capability, types) = width.declared();
    let (mut interface, mut marks, mut decls, mut body) =
        (String::new(), String::new(), String::new(), String::new());
    for (k, kind) in kinds.iter().enumerate() {
        let kind = width.four(*kind);
        let _ = write!(interface, " %in{k} %out{k}");
        let _ = writeln!(
            marks,
            "OpDecorate %in{k} Location {k}
OpDecorate %out{k} Location {k}
OpDecorate %out{k} Flat"
        );
        let _ = writeln!(
            decls,
            "%in{k} = OpVariable %i_{kind} Input
%out{k} = OpVariable %o_{kind} Output"
        );
        let _ = writeln!(
            body,
            "%value{k} = OpLoad %{kind} %in{k}
OpStore %out{k} %value{k}"
        );
    }
    format!(
        r#"OpCapability Shader
{capability}OpMemoryModel Logical GLSL450
OpEntryPoint Vertex %main "main" %vertex %instance %position %size{interface}
OpDecorate %vertex BuiltIn VertexIndex
OpDecorate %instance BuiltIn InstanceIndex
OpDecorate %position BuiltIn Position
OpDecorate %size BuiltIn PointSize
{marks}{TYPES}{types}%vertex = OpVariable %i_int Input
%instance = OpVariable %i_int Input
%position = OpVariable %o_v4float Output
%size = OpVariable %o_float Output
%fifteen = OpConstant %int 15
%eighth = OpConstant %float 0.125
%first = OpConstant %float -0.9375
%zero = OpConstant %float 0.0
%one = OpConstant %float 1.0
{decls}%main = OpFunction %void None %fn
%entry = OpLabel
%v = OpLoad %int %vertex
%i = OpLoad %int %instance
%column = OpBitwiseAnd %int %v %fifteen
%row = OpBitwiseAnd %int %i %fifteen
%across = OpConvertSToF %float %column
%down = OpConvertSToF %float %row
%x0 = OpFMul %float %across %eighth
%y0 = OpFMul %float %down %eighth
%x = OpFAdd %float %x0 %first
%y = OpFAdd %float %y0 %first
%at = OpCompositeConstruct %v4float %x %y %zero %one
OpStore %position %at
OpStore %size %one
{body}OpReturn
OpFunctionEnd
"#
    )
}

/// The fragment stage writing each flat input of four of `kinds` to the
/// target at its location.
fn writing(kinds: &[Component], width: Width) -> String {
    let (capability, types) = width.declared();
    let (mut interface, mut marks, mut decls, mut body) =
        (String::new(), String::new(), String::new(), String::new());
    for (k, kind) in kinds.iter().enumerate() {
        let kind = width.four(*kind);
        let _ = write!(interface, " %in{k} %out{k}");
        let _ = writeln!(
            marks,
            "OpDecorate %in{k} Location {k}
OpDecorate %in{k} Flat
OpDecorate %out{k} Location {k}"
        );
        let _ = writeln!(
            decls,
            "%in{k} = OpVariable %i_{kind} Input
%out{k} = OpVariable %o_{kind} Output"
        );
        let _ = writeln!(
            body,
            "%value{k} = OpLoad %{kind} %in{k}
OpStore %out{k} %value{k}"
        );
    }
    format!(
        r#"OpCapability Shader
{capability}OpMemoryModel Logical GLSL450
OpEntryPoint Fragment %main "main"{interface}
OpExecutionMode %main OriginUpperLeft
{marks}{TYPES}{types}{decls}%main = OpFunction %void None %fn
%entry = OpLabel
{body}OpReturn
OpFunctionEnd
"#
    )
}

/// A buffer of attributes a test draws from: what an element of it is, the
/// bytes from one to the next, whether each instance steps it, how far into a
/// word its buffer starts, and its bytes, the first element's at `offset`.
#[derive(Clone)]
struct Source {
    format: Format,
    stride: u32,
    instanced: bool,
    start: u32,
    offset: u32,
    bytes: Vec<u8>,
}

impl Source {
    fn attribute(&self, location: u32) -> Attribute {
        Attribute {
            location,
            format: self.format,
            stride: self.stride,
            instanced: self.instanced,
            aligned: (self.stride | self.offset | self.start).is_multiple_of(4),
            phase: block_phase(self.offset),
        }
    }
}

/// `text`'s vertex stage compiled for `setting` and admitted.
fn compiled(text: &str, setting: &VertexSetting) -> Program {
    try_compiled_for(&admitted_text(text), &Setting::Vertex(setting.clone()))
        .unwrap_or_else(|refusal| panic!("{refusal:?}"))
}

fn form(program: &Program) -> VertexForm {
    match program.form {
        Form::Vertex(form) => form,
        ref form => panic!("{form:?}"),
    }
}

/// `bytes` at `address`.
fn put(memory: &mut Memory, address: u32, bytes: &[u8]) {
    for (at, byte) in (address..).zip(bytes) {
        memory.store_bytes(at, &[*byte]).expect("in memory");
    }
}

/// The model's memory with each of `sources` in it, and what a draw numbering
/// its vertices and instances from `bases` supplies of them.
fn supplied(sources: &[Source], (vertex_base, instance_base): (u32, u32)) -> (Memory, Supply) {
    let mut memory = Memory {
        words: vec![0xdead_beef; 1 << 16],
    };
    put(&mut memory, ZEROS, &[0; 16]);
    let mut at = ATTRIBUTES;
    let (mut attributes, mut on_blocks) = (Vec::new(), true);
    for source in sources {
        let start = at + source.start;
        put(&mut memory, start, &source.bytes);
        let held = u64::try_from(source.bytes.len()).expect("small");
        let last = held
            .checked_sub(u64::from(source.offset))
            .and_then(|bytes| source.attribute(0).last(bytes));
        attributes.push(match last {
            Some(last) => {
                let first = start + source.offset;
                on_blocks &= source.attribute(0).on_blocks_at(first);
                (first, last)
            }
            None => (ZEROS, 0),
        });
        at = (start + u32::try_from(source.bytes.len()).expect("small")).next_multiple_of(0x100);
    }
    let supply = Supply {
        vertex_base,
        instance_base,
        attributes,
        zeros: ZEROS,
        on_blocks,
        scratch: 0x2_0000,
        discard: 0x3_0000,
        viewport: [256.0 * 8.0, 256.0 * 8.0, 1.0, 0.0],
        ..Supply::default()
    };
    (memory, supply)
}

/// The rows a batch of `vertices` of instance `instance` gives.
fn rows(
    program: &Program,
    setting: &VertexSetting,
    (memory, supply): (&mut Memory, &Supply),
    (vertices, instance): (&[u32], u32),
) -> Vec<Lanes> {
    let batch = VertexBatch {
        vertices: vertices.to_vec(),
        instance,
        form: form(program),
        rows: form(program).sectors(setting.rows()) * 8,
    };
    let rows = run_vertices(program, memory, supply, &batch).unwrap_or_else(|fault| {
        panic!(
            "{fault:?}:\n{}",
            listing(program, fault.at().unwrap_or(0), 40)
        )
    });
    let given = setting.rows() as usize;
    assert!(rows[given..].iter().all(Option::is_none), "no more rows");
    rows.into_iter()
        .take(given)
        .map(|row| row.expect("every row"))
        .collect()
}

/// `value` as a location, vertex or row.
fn count(value: usize) -> u32 {
    u32::try_from(value).expect("small")
}

/// Whether a channel of `format` fetched as `got` is `want`: the same, or both
/// no number, or for a share of the most its code holds the value of its
/// `width` beside it, as the V3D multiplies where the software device divides —
/// but its ends exactly.
fn alike((format, width): (Format, Width), got: u32, want: u32) -> bool {
    if got == want || format.component() != Component::Float {
        return got == want;
    }
    let [g, w] = [got, want].map(f32::from_bits);
    let shares = format!("{format:?}").contains("norm");
    let end = w.to_bits().trailing_zeros() >= 23;
    let beside = match width {
        Width::Thirty2 => 1,
        Width::Sixteen => 1 << 13,
    };
    (g.is_nan() && w.is_nan()) || (shares && !end && got.abs_diff(want) == beside)
}

/// What the software device's vertices are given of `sources`, of components
/// `kinds`, numbered from `bases`: each source's texels, a vertex's on its own
/// pixel.
fn given_by_software(
    sources: &[Source],
    (kinds, width): (&[Component], Width),
    (vertex_base, instance_base): (u32, u32),
) -> Vec<Vec<[u32; 4]>> {
    let attributes: Vec<[VertexAttribute; 1]> = (0..)
        .zip(sources)
        .map(|(location, source)| {
            [VertexAttribute {
                location,
                format: source.format,
                offset: source.offset,
            }]
        })
        .collect();
    let buffers: Vec<(VertexBuffer<'_>, &[u8])> = sources
        .iter()
        .zip(&attributes)
        .map(|(source, attributes)| {
            let form = VertexBuffer {
                stride: source.stride,
                step: if source.instanced {
                    VertexStep::Instance
                } else {
                    VertexStep::Vertex
                },
                attributes,
            };
            (form, &source.bytes[..])
        })
        .collect();
    let formats: Vec<Format> = kinds
        .iter()
        .map(|kind| match kind {
            Component::Float => Format::Rgba32Float,
            Component::Uint => Format::Rgba32Uint,
            Component::Sint => Format::Rgba32Sint,
        })
        .collect();
    let targets: Vec<ColourTarget> = formats.iter().map(|&format| replacing(format)).collect();
    // A range of positions holds no wrap, so what starts near the end is
    // indexed.
    let indices: Vec<u8> = (0..SIDE)
        .flat_map(|v| vertex_base.wrapping_add(v).to_le_bytes())
        .collect();
    let draw = SceneDraw {
        vertex: admitted_text(&passing(kinds, width)),
        fragment: Some(admitted_text(&writing(kinds, width))),
        push: &[],
        given: &[],
        shares: &[],
        buffers: &buffers,
        bound: 0,
        indices: Some((tairix_gpu::IndexFormat::U32, &indices)),
        count: SceneCount::Direct {
            positions: 0..SIDE,
            base_vertex: 0,
            instances: instance_base..instance_base + SIDE,
        },
        topology: Topology::Points,
        restart: false,
        rasterization: FILLED,
        depth_stencil: None,
        multisample: ONE_SAMPLE,
        targets: &targets,
        viewport: filling([SIDE; 2]),
        scissor: whole([SIDE; 2]),
        stencil_reference: 0,
        blend_constant: [0.0; 4],
    };
    let pictures = drawn_by_software(vec![draw], &formats, [SIDE; 2]);
    pictures.colour.iter().map(|c| words_of(c)).collect()
}

/// `sources` fetched for sixteen vertices of sixteen instances, numbered from
/// `bases`, and passed through as values of `width`: each held to what the
/// software device's vertices are given.
fn fetched_alike(sources: &[Source], bases: (u32, u32), width: Width) {
    let kinds: Vec<Component> = sources
        .iter()
        .map(|source| source.format.component())
        .collect();
    let text = passing(&kinds, width);
    let varyings: Vec<(u32, u8)> = (0..count(sources.len()))
        .flat_map(|location| (0..4).map(move |component| (location, component)))
        .collect();
    let setting = VertexSetting {
        attributes: (0..)
            .zip(sources)
            .map(|(location, source)| source.attribute(location))
            .collect(),
        points: true,
        gives: Gives::Shaded(varyings),
    };
    let program = compiled(&text, &setting);
    let (mut memory, supply) = supplied(sources, bases);

    let software = given_by_software(sources, (&kinds, width), bases);
    let counted: Vec<u32> = (0..SIDE).collect();
    for instance in 0..SIDE {
        let given = rows(
            &program,
            &setting,
            (&mut memory, &supply),
            (&counted, instance),
        );
        let down = bases.1.wrapping_add(instance) & 15;
        for vertex in 0..SIDE {
            let across = bases.0.wrapping_add(vertex) & 15;
            let pixel = (down * SIDE + across) as usize;
            let lane = vertex as usize;
            for (k, (source, software)) in sources.iter().zip(&software).enumerate() {
                for (c, &want) in software[pixel].iter().enumerate() {
                    // The points' size lies before the varyings.
                    let row = given[SHADED_ROWS as usize + 1 + 4 * k + c][lane];
                    let got = width.given(kinds[k], row);
                    assert!(
                        alike((source.format, width), got, want),
                        "{:?} as {width:?} every {} bytes from {}, vertex {vertex} of instance {instance}, channel {c}: {got:#x}, not {want:#x}",
                        source.format,
                        source.stride,
                        source.offset,
                    );
                }
            }
        }
    }
}

/// `len` bytes unlike one another.
fn bytes(len: usize, seed: usize) -> Vec<u8> {
    (0..len)
        .map(|k| u8::try_from((k * 73 + k / 7 * 5 + seed) % 256).expect("a byte"))
        .collect()
}

/// Every format a vertex is read through into 32 bits and into 16, its elements
/// starting on whole words and wherever its channels' alignment lets them, its
/// codes of every kind: all ones, all noughts, the least and most of each sign
/// and the rest between.
#[test]
fn every_format_is_fetched_as_the_software_device_fetches_it() {
    let mut read = 0;
    for format in Format::ALL {
        if !format.features().contains(FormatFeatures::VERTEX_INPUT) {
            continue;
        }
        read += 1;
        let element = format
            .copy_bytes(tairix_gpu::Aspects::COLOR)
            .expect("a size");
        let alignment = format.attribute_alignment();
        // Where a word's start is not promised, no element's is.
        let astray = alignment % 4;
        for (start, stride, offset) in [
            (0, element.next_multiple_of(4), 0),
            (astray, element, 0),
            (astray, element + alignment, alignment),
            (astray, element.next_multiple_of(4) + 8, 4),
            (0, element.next_multiple_of(4) + 8, 4),
        ] {
            let mut bytes = bytes((offset + stride * (SIDE + 1)) as usize, 11);
            // The first vertices' codes are the ends of each channel's range:
            // each channel's high byte, and those below it.
            let ends = [(0xffu8, 0xffu8), (0x00, 0x00), (0x80, 0x00), (0x7f, 0xff)];
            for (k, (high, low)) in ends.into_iter().enumerate() {
                let at = offset as usize + k * stride as usize;
                for (b, byte) in bytes[at..at + element as usize].iter_mut().enumerate() {
                    let top = (b + 1).is_multiple_of(alignment as usize);
                    *byte = if top { high } else { low };
                }
            }
            let source = Source {
                format,
                stride,
                instanced: false,
                start,
                offset,
                bytes,
            };
            for width in [Width::Thirty2, Width::Sixteen] {
                fetched_alike(core::slice::from_ref(&source), (0, 0), width);
            }
        }
    }
    assert_eq!(read, 39, "each storage format's");
}

/// How many TMU accesses `program`'s code makes.
fn accesses(program: &Program) -> usize {
    let issues = |&word: &u64| {
        let Ok(Instruction::Alu(alu)) = Instruction::decode(word) else {
            return false;
        };
        [alu.add.dest, alu.mul.dest]
            .into_iter()
            .flatten()
            .any(|dest| matches!(dest, Dest::Magic(Magic::Tmua | Magic::Tmuau)))
    };
    program.code.iter().filter(|word| issues(word)).count()
}

/// Whole words of an attribute lying in one block are loaded together where its
/// buffer is bound so that they do, and one at a time where it is not, wherever it
/// starts.
#[test]
fn an_attribute_is_fetched_alike_wherever_its_buffer_is_bound() {
    for (format, strides) in [
        (Format::Rgba32Float, [0, 16, 20, 24, 32, 40]),
        (Format::Rgba32Uint, [0, 16, 28, 36, 44, 48]),
        (Format::Rg32Sint, [0, 8, 12, 16, 20, 24]),
        (Format::Rgba16Uint, [0, 8, 12, 16, 20, 24]),
    ] {
        for stride in strides {
            for offset in [0, 4, 8, 12] {
                for start in [0, 4, 8, 12] {
                    let source = |format, seed| Source {
                        format,
                        stride,
                        instanced: false,
                        start,
                        offset,
                        bytes: bytes((offset + stride * SIDE + 16) as usize, seed),
                    };
                    let beside = source(Format::R32Uint, 5);
                    let sources = [source(format, 3), beside];
                    fetched_alike(&sources, (0, 0), Width::Thirty2);
                }
            }
        }
    }
}

/// The accesses a stage's attributes take: of a buffer bound at a block's start, and
/// of one that is not, where the two differ.
#[test]
fn an_attribute_s_words_are_one_access_where_every_element_s_lie_in_one_block() {
    let made = |stride, offset, start| {
        let source = Source {
            format: Format::Rgba32Uint,
            stride,
            instanced: false,
            start,
            offset,
            bytes: Vec::new(),
        };
        let setting = VertexSetting {
            attributes: vec![source.attribute(0)],
            points: false,
            gives: Gives::Shaded((0..4).map(|component| (0, component)).collect()),
        };
        accesses(&compiled(
            &passing(&[Component::Uint], Width::Thirty2),
            &setting,
        ))
    };
    let apart = 4;
    assert_eq!(made(16, 0, 0), 1 + apart);
    assert_eq!(made(0, 0, 0), 1 + apart);
    assert_eq!(made(48, 4, 0), 2 + apart, "three words, then one");
    assert_eq!(made(24, 8, 0), 2 + apart, "two in each half of a block");
    assert_eq!(made(24, 4, 0), 3 + apart, "one, two and one");
    assert_eq!(made(20, 0, 0), apart, "anywhere in a block");
    // Each word lies in two that are read whole.
    assert_eq!(made(16, 0, 1), 2 * apart);

    // Only the words a stage reads are loaded.
    let source = "
@vertex fn main(@location(0) at: vec3<f32>, @location(1) over: vec2<f32>)
    -> @builtin(position) vec4<f32> {
    return vec4(at.yz, over.x, 1.0);
}";
    let attribute = |location, offset| Attribute {
        location,
        format: Format::Rgba32Float,
        stride: 32,
        instanced: false,
        aligned: true,
        phase: block_phase(offset),
    };
    let setting = Setting::Vertex(VertexSetting {
        attributes: vec![attribute(0, 0), attribute(1, 16)],
        points: false,
        gives: Gives::Place,
    });
    let program = try_compiled_for(&wgsl(source), &setting).expect("compiled");
    assert_eq!(accesses(&program), (1 + 1) + (2 + 1));
    // One word of each lies together with no other, so there is one way to load it.
    let source = "
@vertex fn main(@location(0) at: vec3<f32>, @location(1) over: vec2<f32>)
    -> @builtin(position) vec4<f32> {
    return vec4(at.x, over.y, 0.0, 1.0);
}";
    let program = try_compiled_for(&wgsl(source), &setting).expect("compiled");
    assert_eq!(accesses(&program), 1 + 1);
}

/// Every element lies in its block as it would were its buffer bound at a block's
/// start exactly where the first is said to.
#[test]
fn a_first_element_tells_where_every_other_lies_in_its_block() {
    for stride in 0..=64 {
        for offset in 0..32 {
            let source = Source {
                format: Format::Rg8Uint,
                stride,
                instanced: false,
                start: 0,
                offset,
                bytes: Vec::new(),
            };
            let attribute = source.attribute(0);
            // What any number of strides leaves known of a place in a block.
            let kept = (1..=16u32).rfind(|kept| 16 % kept == 0 && stride % kept == 0);
            let kept = kept.expect("one");
            for bound in 0x1000..0x1010 {
                let first = bound + offset;
                let alike = (0..17).all(|k| (first + k * stride) % kept == offset % kept);
                assert_eq!(
                    attribute.on_blocks_at(first),
                    alike,
                    "every {stride} from {offset}, bound at {bound:#x}"
                );
            }
        }
    }
}

/// Attributes of buffers of their own: one stepped by its vertex, one by its
/// instance, one the same for both, and one its vertices run past the end of,
/// numbered from where a draw says and past the last number.
#[test]
fn attributes_step_and_end_where_their_buffers_do() {
    let source = |format: Format, stride, instanced, len, seed| Source {
        format,
        stride,
        instanced,
        start: format.attribute_alignment() % 4,
        offset: 0,
        bytes: bytes(len, seed),
    };
    let sources = [
        source(Format::Rgba32Float, 20, false, 20 * 14 + 16, 3),
        source(Format::Rg16Uint, 6, true, 6 * 40, 5),
        source(Format::Rgba8Sint, 0, false, 4, 7),
        // Its last element is a byte short.
        source(Format::Rgb10A2Unorm, 12, false, 12 * 5 + 3, 9),
    ];
    for bases in [(0, 0), (3, 9), (u32::MAX - 7, 30)] {
        fetched_alike(&sources, bases, Width::Thirty2);
    }
    // Buffers holding no whole element give every vertex zeros, whether the
    // number they are read by is held to nought or their stride is.
    let none = [
        source(Format::Rgba32Uint, 16, false, 15, 1),
        source(Format::Rg8Unorm, 0, true, 1, 1),
    ];
    fetched_alike(&none, (0, 0), Width::Thirty2);
}

/// Sixteen attributes passed whole are the most varyings a vertex gives, some
/// in rows past those a small immediate names.
#[test]
fn the_most_attributes_give_the_most_varyings() {
    let source = |k: usize| Source {
        format: [Format::Rgba16Float, Format::Rgba8Unorm, Format::Rgba32Float][k % 3],
        stride: 32,
        instanced: k.is_multiple_of(5),
        start: 0,
        offset: 0,
        bytes: bytes(32 * 16, k),
    };
    let sources: Vec<Source> = (0..16).map(source).collect();
    let kinds = [Component::Float; 16];
    let varyings: Vec<(u32, u8)> = (0..16)
        .flat_map(|location| (0..4).map(move |component| (location, component)))
        .collect();
    let setting = VertexSetting {
        attributes: (0..)
            .zip(&sources)
            .map(|(location, source)| source.attribute(location))
            .collect(),
        points: false,
        gives: Gives::Shaded(varyings),
    };
    let program = compiled(&passing(&kinds, Width::Thirty2), &setting);
    assert_eq!(setting.rows(), SHADED_ROWS + 64);
    assert_eq!(form(&program).sectors(setting.rows()), 9);
    let (mut memory, supply) = supplied(&sources, (0, 0));
    let counted: Vec<u32> = (0..SIDE).collect();
    let all = rows(&program, &setting, (&mut memory, &supply), (&counted, 2));
    // Each alone gives what it gives among the rest.
    for (location, source) in (0u32..).zip(&sources) {
        let one = VertexSetting {
            gives: Gives::Shaded((0..4).map(|component| (location, component)).collect()),
            ..setting.clone()
        };
        let program = compiled(&passing(&kinds, Width::Thirty2), &one);
        let alone = rows(&program, &one, (&mut memory, &supply), (&counted, 2));
        for c in 0..4 {
            let row = (SHADED_ROWS + 4 * location) as usize + c;
            assert_eq!(
                alone[SHADED_ROWS as usize + c],
                all[row],
                "{:?}",
                source.format
            );
        }
    }
    let refused = VertexSetting {
        gives: Gives::Shaded(vec![(0, 0); 65]),
        ..setting
    };
    assert_eq!(
        try_compiled_for(
            &admitted_text(&passing(&kinds, Width::Thirty2)),
            &Setting::Vertex(refused)
        ),
        Err(Refusal::Budget)
    );
}

/// A vertex stage placing each vertex where its attributes say, sized by the
/// last component of the second.
const PLACING: &str = r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint Vertex %main "main" %in0 %in1 %position %size %out
OpDecorate %in0 Location 0
OpDecorate %in1 Location 1
OpDecorate %out Location 3
OpDecorate %out Component 1
OpDecorate %position BuiltIn Position
OpDecorate %size BuiltIn PointSize
"#;

fn placing() -> String {
    format!(
        "{PLACING}{TYPES}%in0 = OpVariable %i_v4float Input
%in1 = OpVariable %i_v4float Input
%position = OpVariable %o_v4float Output
%size = OpVariable %o_float Output
%out = OpVariable %o_float Output
%main = OpFunction %void None %fn
%entry = OpLabel
%at = OpLoad %v4float %in0
%more = OpLoad %v4float %in1
%big = OpCompositeExtract %float %more 3
%tint = OpCompositeExtract %float %more 0
OpStore %position %at
OpStore %size %big
OpStore %out %tint
OpReturn
OpFunctionEnd
"
    )
}

/// Sixteen vertices' positions, and beside each its colour and, last, its size
/// as a point.
fn places() -> [[[f32; 4]; N]; 2] {
    let mut place = [[0.0f32; 4]; N];
    let mut more = [[0.0f32; 4]; N];
    for (k, (place, more)) in place.iter_mut().zip(&mut more).enumerate() {
        let k = f32::from(u8::try_from(k).expect("small"));
        *place = [
            k * 0.37 - 3.0,
            2.5 - k * 0.61,
            k * 0.125 - 0.5,
            k * 0.25 + 0.5,
        ];
        *more = [k * 1.5, 0.0, 0.0, k * 40.0];
    }
    more[1][3] = f32::NAN;
    more[2][3] = -3.0;
    [place, more]
}

/// The binner reads a vertex's clip position and its place on screen, the
/// renderer its place, depth and one over W and what the fragment stage
/// loads, each the same place; a point's size is held to what a point may be,
/// one no comparison orders the least.
#[test]
fn a_vertex_gives_its_place_to_the_binner_and_the_renderer_alike() {
    let [place, more] = places();
    let sources = [place, more].map(|vertices| Source {
        format: Format::Rgba32Float,
        stride: 16,
        instanced: false,
        start: 0,
        offset: 0,
        bytes: vertices
            .iter()
            .flatten()
            .flat_map(|v| v.to_le_bytes())
            .collect(),
    });
    let (mut memory, mut supply) = supplied(&sources, (0, 0));
    let [half_width, half_height, depth, near] = [320.0f32, -200.0, 0.75, 0.125];
    supply.viewport = [half_width * 256.0, half_height * 256.0, depth, near];
    let counted: Vec<u32> = (0..SIDE).collect();
    let mut given = |points, gives| {
        let setting = VertexSetting {
            attributes: vec![sources[0].attribute(0), sources[1].attribute(1)],
            points,
            gives,
        };
        let program = compiled(&placing(), &setting);
        rows(&program, &setting, (&mut memory, &supply), (&counted, 0))
    };
    let binned = given(true, Gives::Place);
    // A component its stage does not write reads nought.
    let shaded = given(true, Gives::Shaded(vec![(3, 1), (3, 2), (7, 0)]));
    let lines = given(false, Gives::Place);
    assert_eq!(binned.len(), PLACE_ROWS as usize + 1);
    assert_eq!(shaded.len(), SHADED_ROWS as usize + 1 + 3);
    assert_eq!(
        lines,
        binned[..PLACE_ROWS as usize],
        "no size without points"
    );
    for lane in 0..N {
        let column = |rows: &[Lanes]| -> Vec<u32> { rows.iter().map(|row| row[lane]).collect() };
        let [x, y, z, w] = place[lane];
        assert_eq!(column(&binned[..4]), place[lane].map(f32::to_bits));
        // In 256ths of a pixel, rounded down.
        let on_screen = |at: f32, scale: f32| {
            let exact = f64::from(at) * f64::from(scale) * 256.0 / f64::from(w);
            tairix_util::mathf::floor(exact)
        };
        let screen = [on_screen(x, half_width), on_screen(y, half_height)];
        assert_eq!(column(&binned[4..6]), column(&shaded[..2]), "one place");
        for (got, exact) in column(&shaded[..2]).into_iter().zip(screen) {
            let got = f64::from(got.cast_signed());
            assert!(
                (got - exact).abs() <= 1.0,
                "lane {lane}: {got}, not {exact}"
            );
        }
        let deep = f32::from_bits(shaded[2][lane]);
        assert!(
            (deep - (z / w * depth + near)).abs() < 1.0e-6,
            "lane {lane}: {deep}"
        );
        let over = f32::from_bits(shaded[3][lane]);
        assert!((over * w - 1.0).abs() < 1.0e-6, "lane {lane}: {over}");
        let size = more[lane][3];
        let held = if size.is_nan() {
            1.0
        } else {
            size.clamp(1.0, MAX_POINT_SIZE)
        };
        let sizes = [binned[6][lane], shaded[4][lane]];
        assert_eq!(sizes, [held.to_bits(); 2], "lane {lane}");
        assert_eq!(column(&shaded[5..]), [more[lane][0].to_bits(), 0, 0]);
    }
}

/// A stage writing no position leaves its vertices at the clip's origin,
/// where nothing is drawn, and reads no attribute it has no use for.
#[test]
fn a_stage_that_places_nothing_gives_noughts() {
    let nowhere = format!(
        r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint Vertex %main "main" %in0 %out
OpDecorate %in0 Location 0
OpDecorate %out Location 0
{TYPES}%in0 = OpVariable %i_v4float Input
%out = OpVariable %o_v4float Output
%main = OpFunction %void None %fn
%entry = OpLabel
%v = OpLoad %v4float %in0
OpStore %out %v
OpReturn
OpFunctionEnd
"#
    );
    let source = Source {
        format: Format::Rgba32Float,
        stride: 16,
        instanced: false,
        start: 0,
        offset: 0,
        bytes: bytes(16 * 16, 1),
    };
    let setting = VertexSetting {
        attributes: vec![source.attribute(0)],
        points: true,
        gives: Gives::Place,
    };
    let program = compiled(&nowhere, &setting);
    assert_eq!(form(&program), VertexForm::default(), "no number read");
    assert!(program.uniforms.len() < 8, "nothing fetched");
    let (mut memory, supply) = supplied(&[source], (0, 0));
    let counted: Vec<u32> = (0..SIDE).collect();
    let given = rows(&program, &setting, (&mut memory, &supply), (&counted, 0));
    for row in &given[..4] {
        assert_eq!(*row, [0; N]);
    }
    assert_eq!(
        given[6],
        [1.0f32.to_bits(); N],
        "a point is a pixel at least"
    );
}

/// A batch of fewer vertices than lanes gives its own rows, whatever the lanes
/// beside them hold.
#[test]
fn a_batch_part_full_gives_its_vertices() {
    let source = Source {
        format: Format::Rgba32Uint,
        stride: 16,
        instanced: false,
        start: 0,
        offset: 0,
        bytes: bytes(16 * 16, 21),
    };
    let setting = VertexSetting {
        attributes: vec![source.attribute(0)],
        points: false,
        gives: Gives::Shaded((0..4).map(|component| (0, component)).collect()),
    };
    let program = compiled(&passing(&[Component::Uint], Width::Thirty2), &setting);
    let sources = [source.clone()];
    let (mut memory, supply) = supplied(&sources, (0, 0));
    let given = rows(&program, &setting, (&mut memory, &supply), (&[9, 2, 4], 0));
    for (lane, vertex) in [9usize, 2, 4].into_iter().enumerate() {
        for c in 0..4 {
            let at = 16 * vertex + 4 * c;
            let (word, _) = source.bytes[at..].as_chunks::<4>();
            assert_eq!(
                given[SHADED_ROWS as usize + c][lane],
                u32::from_le_bytes(word[0])
            );
        }
    }
}
