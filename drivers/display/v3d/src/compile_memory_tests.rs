//! Compiled loads and stores of several scalars on the QPU model held to the
//! software device (`plans/GPU.md` GP9.13), wherever in a block they start and
//! wherever a buffer ends, and how many accesses they take.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write;

use tairix_fuzzseed::Prng;
use tairix_gpu::testing::compute::{Given, SoftwareGpu};

use super::image_tests::both;
use super::mach::{Loc, MInst, Sig};
use super::narrow::{HIGH_HALF, LOW_HALF};
use super::survey::Survey;
use super::tests::{
    admitted_text, chosen_from, compiled_from, dispatch, held_to_software, lowered, wgsl,
};
use super::{compile, compile_as, Refusal, MAX_SELECTED};
use crate::program::{Uniform, LANES};
use crate::qpu::Magic;

/// `source`'s program held to the software device's over each of `runs`, its
/// buffers and push constants.
fn held(source: &str, runs: impl IntoIterator<Item = (Vec<Vec<u32>>, Vec<u32>)>) {
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let program = compiled_from(&wgsl(source));
    for (buffers, push) in runs {
        let module = (&program, wgsl(source));
        held_to_software(&gpu, module, (&buffers, &push), [1, 1, 1]);
    }
}

/// How many of `insts` issue a TMU access.
fn issued(insts: &[MInst]) -> usize {
    let issues = |inst: &MInst| matches!(inst.dst, Some(Loc::Magic(Magic::Tmua | Magic::Tmuau)));
    insts.iter().filter(|inst| issues(inst)).count()
}

/// How many TMU accesses the first entry point of `source` makes.
fn accesses(source: &str) -> usize {
    issued(&chosen_from(&wgsl(source)))
}

/// `count` words of `rng`'s.
fn noise(rng: &mut Prng, count: u32) -> Vec<u32> {
    (0..count).map(|_| rng.next_u32()).collect()
}

/// `count` words, each a single no two devices tell apart.
fn singles(count: u32) -> Vec<u32> {
    let single = |k: u32| (f32::from(u16::try_from(k).expect("small")) * 0.5 + 1.0).to_bits();
    (0..count).map(single).collect()
}

/// A stage each of whose invocations copies `run` words, `skip` words into the
/// element of `source` its place in `at` names, to the same of `to`, elements of
/// `words` words; or where `parted`, those its place names an even one for.
fn copying((skip, run, words): (u32, u32, u32), parted: bool) -> String {
    let member = |name: &str, words: u32| {
        if words == 0 {
            String::new()
        } else {
            format!("{name}: array<u32, {words}>,")
        }
    };
    let when = if parted { "if (at[i] & 1u) == 0u" } else { "" };
    format!(
        "struct Cell {{ {} run: array<u32, {run}>, {} }}
@group(0) @binding(0) var<storage, read_write> to: array<Cell>;
@group(0) @binding(1) var<storage, read> source: array<Cell>;
@group(0) @binding(2) var<storage, read> at: array<u32>;
@compute @workgroup_size(16) fn main(@builtin(local_invocation_index) i: u32) {{
    {when} {{ to[at[i]].run = source[at[i]].run; }}
}}",
        member("skip", skip),
        member("pad", words - skip - run),
    )
}

/// Words that lie together are loaded and stored as the software device moves
/// them wherever in a block they start and whichever word a buffer ends at, by
/// lanes within it, past it and cut by its end, and by some lanes of a batch as by
/// all.
#[test]
fn words_are_moved_alike_wherever_a_buffer_ends() {
    let mut rng = Prng::new(0x9130);
    for skip in 0..4u32 {
        for run in 1..=6 {
            let packed = skip + run;
            for words in [packed.next_multiple_of(4), packed] {
                // Every lane a cell of its own: those before the last, it, and
                // some past the end, or past what a pointer holds.
                let mut at: Vec<u32> = (0..6).chain([8, 9, 10, 7]).collect();
                at.extend([1 << 20, 1 << 28, u32::MAX, u32::MAX / 2, 0x0aaa_aaaa, 11]);
                let mut run_of = |cut: u32| {
                    let held = |rng: &mut Prng, cut: u32| noise(rng, words * 9 - cut.min(words));
                    let buffers = vec![held(&mut rng, cut), held(&mut rng, 4 - cut), at.clone()];
                    (buffers, Vec::new())
                };
                let runs: Vec<_> = (0..=4).map(&mut run_of).collect();
                for parted in [false, true] {
                    held(&copying((skip, run, words), parted), runs.clone());
                }
            }
        }
    }
}

/// What a uniform buffer holds, read at places known as it is compiled and at
/// others, is what the software device reads, of buffers that end a number of
/// blocks short.
#[test]
fn a_uniform_buffer_is_read_alike_wherever_it_ends() {
    let source = "
struct Block {
    m: mat4x4<f32>,
    n: mat3x3<f32>,
    p: vec3<f32>,
    s: f32,
    q: vec2<f32>,
    r: vec2<f32>,
    t: u32,
    u: vec4<u32>,
}
struct Given {
    m: mat4x4<f32>,
    n: mat3x3<f32>,
    p: vec4<f32>,
    q: vec4<f32>,
    t: vec4<u32>,
    u: vec4<u32>,
}
@group(0) @binding(0) var<storage, read_write> to: array<Given>;
@group(0) @binding(1) var<uniform> held: array<Block, 3>;
fn given(b: Block) -> Given {
    return Given(b.m, b.n, vec4(b.p, b.s), vec4(b.q, b.r), vec4(b.t), b.u);
}
@compute @workgroup_size(16) fn main(@builtin(local_invocation_index) i: u32) {
    if i == 0 {
        to[i] = given(held[0]);
    } else if i == 1 {
        to[i] = given(held[2]);
    } else {
        to[i].m = held[i % 5].m;
        to[i].n = held[i % 5].n;
        to[i].p = vec4(held[i % 5].p, held[i % 5].s);
        to[i].q = vec4(held[i % 5].r, held[i % 5].q);
        to[i].t = vec4(held[i % 5].t);
        let whole = held[i % 5];
        to[i].u = whole.u;
    }
}";
    let element = 44;
    let runs = (0..=11).map(|short| {
        let buffers = vec![vec![7; 16 * 44], singles(3 * element - 4 * short)];
        (buffers, Vec::new())
    });
    held(source, runs);
}

/// 16-bit scalars that lie together are moved as the software device moves them,
/// each number of them, starting on a word or halfway into one.
#[test]
fn halves_are_moved_alike_wherever_a_buffer_ends() {
    let mut rng = Prng::new(0x9132);
    for of in [
        "vec2<f16>",
        "vec3<f16>",
        "vec4<f16>",
        "mat3x2<f16>",
        "mat4x4<f16>",
    ] {
        for first in ["", "a: f16,", "a: vec2<f16>,", "a: vec3<f16>,"] {
            let source = format!(
                "enable f16;
struct Cell {{ {first} v: {of}, w: {of}, b: f16 }}
@group(0) @binding(0) var<storage, read_write> to: array<Cell>;
@group(0) @binding(1) var<storage, read> source: array<Cell>;
@compute @workgroup_size(16) fn main(@builtin(local_invocation_index) i: u32) {{
    to[i].v = source[i].v;
    to[i].w = source[i].v + source[i].w;
    to[i].b = source[i].b + 1h;
}}"
            );
            // Halves from one to four of few bits, so that no sum is rounded.
            let mut half = || 0x3c00 | (rng.next_u32() & 7) << 8;
            let mut halves =
                |words: u32| -> Vec<u32> { (0..words).map(|_| half() | half() << 16).collect() };
            let mut run_of =
                |cut: u32| (vec![halves(260 - cut), halves(260 - (6 - cut))], Vec::new());
            let runs: Vec<_> = (0..=6).map(&mut run_of).collect();
            held(&source, runs);
        }
    }
}

/// Push constants read at an index each lane has are what the software device
/// reads, those past the last nought.
#[test]
fn push_constants_are_read_alike_at_any_index() {
    let source = "
struct Pushed { m: mat3x3<f32>, p: vec4<f32> }
var<immediate> pushed: Pushed;
@group(0) @binding(0) var<storage, read_write> to: array<Pushed>;
@compute @workgroup_size(16) fn main(@builtin(local_invocation_index) i: u32) {
    to[i].m[i % 3] = pushed.m[i % 5];
    to[i].p = pushed.p;
}";
    held(source, [(vec![vec![5; 16 * 16]], singles(16))]);
}

/// The words of each of an array's buffers are moved as the software device moves
/// them, each buffer of a length of its own.
#[test]
fn each_buffer_of_an_array_is_moved_alike_wherever_it_ends() {
    let text = r#"OpCapability Shader
OpExtension "SPV_KHR_storage_buffer_storage_class"
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %gid %to %source
OpExecutionMode %main LocalSize 16 1 1
OpDecorate %gid BuiltIn GlobalInvocationId
OpDecorate %rows ArrayStride 16
OpMemberDecorate %block 0 Offset 0
OpDecorate %block Block
OpDecorate %to DescriptorSet 0
OpDecorate %to Binding 0
OpDecorate %source DescriptorSet 0
OpDecorate %source Binding 1
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%v3 = OpTypeVector %uint 3
%v4 = OpTypeVector %uint 4
%pv3 = OpTypePointer Input %v3
%gid = OpVariable %pv3 Input
%zero = OpConstant %uint 0
%one = OpConstant %uint 1
%two = OpConstant %uint 2
%three = OpConstant %uint 3
%sixteen = OpConstant %uint 16
%rows = OpTypeArray %v4 %sixteen
%block = OpTypeStruct %rows
%tos = OpTypeArray %block %two
%sources = OpTypeArray %block %three
%ptos = OpTypePointer StorageBuffer %tos
%psources = OpTypePointer StorageBuffer %sources
%to = OpVariable %ptos StorageBuffer
%source = OpVariable %psources StorageBuffer
%pv4 = OpTypePointer StorageBuffer %v4
%main = OpFunction %void None %fn
%entry = OpLabel
%id = OpLoad %v3 %gid
%x = OpCompositeExtract %uint %id 0
%p0 = OpAccessChain %pv4 %source %zero %zero %x
%p1 = OpAccessChain %pv4 %source %one %zero %x
%p2 = OpAccessChain %pv4 %source %two %zero %x
%v0 = OpLoad %v4 %p0
%v1 = OpLoad %v4 %p1
%v2 = OpLoad %v4 %p2
%sum = OpIAdd %v4 %v0 %v1
%q0 = OpAccessChain %pv4 %to %zero %zero %x
%q1 = OpAccessChain %pv4 %to %one %zero %x
OpStore %q0 %sum
OpStore %q1 %v2
OpReturn
OpFunctionEnd
"#;
    let mut rng = Prng::new(0x9133);
    for cut in 0..4 {
        let mut buffer = |words| Given::Buffer(noise(&mut rng, words));
        let given = [
            vec![buffer(44 - cut), buffer(24 + cut)],
            vec![buffer(16 + cut), buffer(12), buffer(28 - cut)],
        ];
        let (model, software) = both(text, &given, [1, 1, 1]);
        assert_eq!(model, software, "cut by {cut}");
    }
}

/// The words of one block are one access, where the place in it of what is read is
/// known whichever element it is of.
#[test]
fn a_block_s_words_are_one_access() {
    let uniform = "@group(0) @binding(1) var<uniform> held: array<mat4x4<f32>, 4>;";
    let stored = "@group(0) @binding(1) var<storage, read> held: array<mat4x4<f32>>;";
    let pushed = "var<immediate> held: mat4x4<f32>;";
    let astray = |after: &str| {
        format!(
            "struct Astray {{ a: f32, v: array<f32, 4>, {after} }}
@group(0) @binding(1) var<storage, read> held: array<Astray>;
fn whole(v: array<f32, 4>) -> vec4<f32> {{ return vec4(v[0], v[1], v[2], v[3]); }}"
        )
    };
    let halves = "enable f16;
@group(0) @binding(1) var<storage, read> held: array<vec4<f16>>;";
    for (declared, read, loads) in [
        (uniform, "held[1] * vec4(1.0)", 4),
        (uniform, "held[i % 4] * vec4(1.0)", 4),
        (stored, "held[i] * vec4(1.0)", 4),
        // No answer is part of one: a block the buffer's end cuts is read a word at
        // a time where its place is checked as the stream is written.
        (stored, "held[1] * vec4(1.0)", 16),
        (pushed, "held[i % 4]", 1),
        // Three words, then the next block's one.
        (&astray("b: array<f32, 3>"), "whole(held[i].v)", 2),
        // Elements of five words start anywhere.
        (&astray(""), "whole(held[i].v)", 4),
        (halves, "vec4<f32>(held[i])", 1),
    ] {
        let source = format!(
            "{declared}
@group(0) @binding(0) var<storage, read_write> to: array<f32>;
@compute @workgroup_size(16) fn main(@builtin(local_invocation_index) i: u32) {{
    to[i] = dot({read}, vec4(1.0));
}}"
        );
        assert_eq!(accesses(&source), loads + 1, "{read} of {declared}");
    }
    // A pointer made from another lies as far into a block as both steps leave it.
    let row = "OpCapability Shader
OpExtension \"SPV_KHR_storage_buffer_storage_class\"
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main \"main\" %gid %buf
OpExecutionMode %main LocalSize 16 1 1
OpDecorate %gid BuiltIn GlobalInvocationId
OpMemberDecorate %cell 0 Offset 0
OpMemberDecorate %cell 1 Offset 16
OpDecorate %cells ArrayStride 32
OpMemberDecorate %block 0 Offset 0
OpDecorate %block Block
OpDecorate %buf DescriptorSet 0
OpDecorate %buf Binding 0
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%v3 = OpTypeVector %uint 3
%v4 = OpTypeVector %uint 4
%pv3 = OpTypePointer Input %v3
%gid = OpVariable %pv3 Input
%zero = OpConstant %uint 0
%one = OpConstant %uint 1
%cell = OpTypeStruct %v4 %v4
%cells = OpTypeRuntimeArray %cell
%block = OpTypeStruct %cells
%pblock = OpTypePointer StorageBuffer %block
%pcell = OpTypePointer StorageBuffer %cell
%pv4 = OpTypePointer StorageBuffer %v4
%puint = OpTypePointer StorageBuffer %uint
%buf = OpVariable %pblock StorageBuffer
%main = OpFunction %void None %fn
%entry = OpLabel
%id = OpLoad %v3 %gid
%x = OpCompositeExtract %uint %id 0
%row = OpAccessChain %pcell %buf %zero %x
%from = OpAccessChain %pv4 %row %one
%v = OpLoad %v4 %from
%sum = OpCompositeExtract %uint %v 2
%to = OpAccessChain %puint %row %zero %one
OpStore %to %sum
OpReturn
OpFunctionEnd
";
    let made = chosen_from(&admitted_text(row));
    assert_eq!(issued(&made), 1 + 1);
    // Halves that arrive two to a word are read where they lie in it.
    let source = format!(
        "{halves}
@group(0) @binding(0) var<storage, read_write> to: array<f32>;
@compute @workgroup_size(16) fn main(@builtin(local_invocation_index) i: u32) {{
    to[i] = dot(vec4<f32>(held[i]), vec4(1.0));
}}"
    );
    let parts = |inst: &&MInst| {
        let by = [LOW_HALF, HIGH_HALF].map(Uniform::Constant);
        matches!(inst.sig, Sig::LdUnif(uniform) if by.contains(&uniform))
    };
    let parted = chosen_from(&wgsl(&source)).iter().filter(parts).count();
    assert_eq!(parted, 0, "no half is moved to a word of its own");
    // A store of a block is one access, three words of it at most where a thread
    // has a quarter of the queue, and each word one more for what a buffer's end
    // cuts, which every lane passes over but at such an end.
    let source = "
@group(0) @binding(0) var<storage, read_write> to: array<vec4<f32>>;
@compute @workgroup_size(16) fn main(@builtin(local_invocation_index) i: u32) {
    to[i] = vec4(1.0, 2.0, 3.0, 4.0);
}";
    assert_eq!(accesses(source), 2 + 3);
}

/// A sum gathered in a variable, a few terms each turn of a loop, is read as what it was
/// last given and kept once a turn: a term more takes its own sum and no copy in or out.
#[test]
fn a_sum_gathered_in_a_variable_is_copied_for_no_term() {
    let copies = |terms: u32| {
        let mut body = String::from("var sum = a[i]; for (var t = 0u; t < 4u; t++) {");
        for k in 0..terms {
            let _ = write!(body, "sum = (sum ^ {k}u) + i;");
        }
        let source = format!(
            "@group(0) @binding(0) var<storage, read_write> to: array<u32>;
@group(0) @binding(1) var<storage, read> a: array<u32>;
@compute @workgroup_size(16) fn main(@builtin(global_invocation_id) id: vec3<u32>) {{
let i = id.x; {body} }} to[i] = sum; }}"
        );
        let insts = chosen_from(&wgsl(&source));
        insts.iter().filter(|inst| inst.copies()).count()
    };
    assert_eq!(copies(1), copies(9));
}

/// A shader of more values than any program could write, or of fewer whose moves take more
/// instructions than several programs hold, is refused as either is met, and not once all
/// of it is made.
#[test]
fn a_shader_of_more_than_is_selected_is_refused() {
    let moving = |rows: usize| {
        let mut body = String::new();
        for k in 0..rows {
            let _ = write!(body, "to[{k}] = a[{k}];");
        }
        format!(
            "@group(0) @binding(0) var<storage, read_write> to: array<array<u32, 65536>>;
@group(0) @binding(1) var<storage, read> a: array<array<u32, 65536>>;
@compute @workgroup_size(16) fn main() {{ {body} }}"
        )
    };
    let rewriting = format!(
        "var<private> p: array<u32, 1024>; var<private> q: array<u32, 1024>;
@group(0) @binding(0) var<storage, read_write> to: array<array<u32, 1024>>;
@compute @workgroup_size(16) fn main() {{ let v = q; {} to[0] = p; }}",
        "p = v; ".repeat(MAX_SELECTED / 1024)
    );
    let refused = |source: &str| {
        let module = wgsl(source);
        let setting = dispatch(&module);
        let (shader, point) = lowered(&module, &setting);
        let met = Survey::of(&shader, point, &setting).err();
        (met, compile(shader, point, &setting).err())
    };
    let bound = Some(Refusal::Budget);
    assert_eq!(refused(&moving(MAX_SELECTED / 65536 + 1)), (bound, bound));
    assert_eq!(refused(&rewriting), (None, bound));
    // One way past a bound is that way the less: the rest are tried all the same.
    let module = wgsl(&rewriting);
    let setting = dispatch(&module);
    let (shader, point) = lowered(&module, &setting);
    let one = compile_as(0, shader, point, &setting);
    assert!(matches!(one, Ok(None)), "{:?}", one.err());
}
