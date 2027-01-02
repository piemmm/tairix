//! Each subgroup operation compiled and run on the QPU model beside the
//! software device run at a batch's width, over workgroups filling batches,
//! filling none and spanning several, whose lanes run together or part; and
//! what a batch of vertices or of fragments computes together.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write;

use tairix_fuzzseed::Prng;
use tairix_gpu::testing::compute::SoftwareGpu;
use tairix_spirv::Admitted;

use super::super::fragment_stage_tests::{self as fragment, Stage, WORDS};
use super::super::tests::{admitted_text, compiled_from, ran_on, try_compiled_for, Model};
use crate::model::{run_fragments, run_vertices, Memory, Supply, VertexBatch, N};
use crate::program::{
    Form, Gives, Program, Setting, VertexForm, VertexSetting, LANES, SHADED_ROWS,
};

/// Workgroups of an invocation, of less than a batch however many of them one
/// would hold, of whole batches, and of some of each.
const SIZES: [u32; 9] = [1, 4, 5, 8, 15, 16, 24, 40, 64];

/// The workgroups each kernel is dispatched as.
const GROUPS: u32 = 3;

/// What a module asking for subgroup operations declares it does.
const CAPABILITIES: &str = "OpCapability GroupNonUniform
OpCapability GroupNonUniformVote
OpCapability GroupNonUniformArithmetic
OpCapability GroupNonUniformBallot
";

/// What a lane the hardware never started is tried holding.
const LEFTOVERS: [u32; 3] = [0x7fba_dbad, 1, u32::MAX];

/// How a kernel's lanes reach its operation.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Reached {
    /// Together.
    Together,
    /// Those whose word has its second bit set, the rest going round it.
    Parted,
    /// In a loop each lane leaves after one to four turns, the operation made
    /// again in each.
    Leaving,
}

/// Where an invocation leaves each of `results` words: `%s0` on.
fn places(results: u32) -> String {
    let place =
        |k| format!("%q{k} = OpIAdd %uint %at %c{k}\n%s{k} = OpAccessChain %puint %b1 %c0 %q{k}\n");
    (0..results).map(place).collect()
}

/// `%r0` on, `results` of them, each left where [`places`] says, summed into
/// what is there already.
fn stored(results: u32) -> String {
    let store = |k| {
        format!(
            "%was{k} = OpLoad %uint %s{k}\n%scaled{k} = OpIMul %uint %was{k} %c31\n\
             %more{k} = OpIAdd %uint %scaled{k} %r{k}\nOpStore %s{k} %more{k}\n"
        )
    };
    (0..results).map(store).collect()
}

/// A kernel of workgroups of `size` making `body`, which leaves a word in each
/// of `%r0` to `%r3` it names, `results` of them, from the invocation's own
/// `%u`, `%i`, `%f` and `%t`: the word at its index of the buffer, as each
/// type, no float a subnormal, which the V3D reads as nought, and its lowest
/// bit. What it leaves is summed over the turns it is made in, and stored from
/// four times its index in the second buffer.
fn kernel(size: u32, reached: Reached, (body, results): (&str, u32)) -> String {
    let made = format!("{body}\n{}{}", places(results), stored(results));
    let flow = match reached {
        Reached::Together => made,
        Reached::Parted => format!(
            "%second = OpBitwiseAnd %uint %u %c2\n%chosen = OpINotEqual %bool %second %c0\n\
             OpSelectionMerge %met None\nOpBranchConditional %chosen %in %met\n%in = OpLabel\n\
             {made}OpBranch %met\n%met = OpLabel\n"
        ),
        Reached::Leaving => format!(
            "%low = OpBitwiseAnd %uint %u %c3\nOpBranch %head\n%head = OpLabel\n\
             %turn = OpPhi %uint %c0 %entry %next %latch\nOpLoopMerge %met %latch None\n\
             OpBranch %in\n%in = OpLabel\n{made}%stays = OpULessThan %bool %turn %low\n\
             OpBranch %latch\n%latch = OpLabel\n%next = OpIAdd %uint %turn %c1\n\
             OpBranchConditional %stays %head %met\n%met = OpLabel\n"
        ),
    };
    dispatched(size, ("", "", ""), &flow)
}

/// A compute stage of workgroups of `size` running `body`, whose interface
/// names `interface` too, decorated and declared as `decorations` and `decls`
/// say, from what [`kernel`] gives it.
fn dispatched(
    size: u32,
    (interface, decorations, decls): (&str, &str, &str),
    body: &str,
) -> String {
    let mut constants = String::new();
    for k in [0, 1, 2, 3, 4, 5, 9, 15, 16, 31, 40, 1000] {
        writeln!(constants, "%c{k} = OpConstant %uint {k}").expect("written");
    }
    format!(
        r#"OpCapability Shader
{CAPABILITIES}OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %gid %b0 %b1 {interface}
OpExecutionMode %main LocalSize {size} 1 1
OpDecorate %gid BuiltIn GlobalInvocationId
{decorations}OpDecorate %words ArrayStride 4
OpMemberDecorate %block 0 Offset 0
OpDecorate %block Block
OpDecorate %b0 DescriptorSet 0
OpDecorate %b0 Binding 0
OpDecorate %b1 DescriptorSet 0
OpDecorate %b1 Binding 1
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%uint = OpTypeInt 32 0
%int = OpTypeInt 32 1
%float = OpTypeFloat 32
%v2float = OpTypeVector %float 2
%v3uint = OpTypeVector %uint 3
%v4uint = OpTypeVector %uint 4
%v4int = OpTypeVector %int 4
%v4float = OpTypeVector %float 4
%v2bool = OpTypeVector %bool 2
%pin = OpTypePointer Input %v3uint
%gid = OpVariable %pin Input
%words = OpTypeRuntimeArray %uint
%block = OpTypeStruct %words
%pblock = OpTypePointer StorageBuffer %block
%puint = OpTypePointer StorageBuffer %uint
%b0 = OpVariable %pblock StorageBuffer
%b1 = OpVariable %pblock StorageBuffer
%yes = OpConstantTrue %bool
%nan = OpConstant %uint 0x7fc00000
%least = OpConstant %uint 0x00800000
%top = OpConstant %uint 0x80000000
{constants}{decls}%main = OpFunction %void None %fn
%entry = OpLabel
%id = OpLoad %v3uint %gid
%x = OpCompositeExtract %uint %id 0
%at = OpIMul %uint %x %c4
%p = OpAccessChain %puint %b0 %c0 %x
%u = OpLoad %uint %p
%i = OpBitcast %int %u
%normal = OpBitwiseOr %uint %u %least
%f = OpBitcast %float %normal
%lowest = OpBitwiseAnd %uint %u %c1
%t = OpINotEqual %bool %lowest %c0
{body}OpReturn
OpFunctionEnd
"#
    )
}

/// What each of `kernel`'s results is, `of` an operation's answer `%a`, its type
/// `ty`: a word, or a Boolean's nought or one.
fn as_words(ty: &str) -> (String, u32) {
    let word = |ty: &str, of: &str, to: u32| match ty {
        "%uint" => format!("%r{to} = OpCopyObject %uint {of}\n"),
        "%bool" => format!("%r{to} = OpSelect %uint {of} %c1 %c0\n"),
        // Every `NaN` one.
        "%float" => format!(
            "%bits{to} = OpBitcast %uint {of}\n%unlike{to} = OpIsNan %bool {of}\n\
             %r{to} = OpSelect %uint %unlike{to} %nan %bits{to}\n"
        ),
        _ => format!("%r{to} = OpBitcast %uint {of}\n"),
    };
    let (part, count) = match ty {
        "%v2float" => ("%float", 2),
        "%v4float" => ("%float", 4),
        "%v4uint" => ("%uint", 4),
        "%v4int" => ("%int", 4),
        "%v2bool" => ("%bool", 2),
        _ => return (word(ty, "%a", 0), 1),
    };
    let mut text = String::new();
    for k in 0..count {
        writeln!(text, "%a{k} = OpCompositeExtract {part} %a {k}").expect("written");
        text += &word(part, &format!("%a{k}"), k);
    }
    (text, count)
}

/// Vectors made of what a kernel has, for an operation of several words.
const VECTORS: &str = "%u1 = OpIMul %uint %u %c31
%u2 = OpUDiv %uint %u %c9
%u3 = OpBitwiseXor %uint %u %c1000
%u4 = OpCompositeConstruct %v4uint %u %u1 %u2 %u3
%i4 = OpBitcast %v4int %u4
%shared = OpUDiv %uint %x %c40
%s4 = OpCompositeConstruct %v4uint %shared %c3 %shared %c9
%f1 = OpConvertUToF %float %u2
%f2 = OpConvertSToF %float %i
%f3 = OpFNegate %float %f1
%f4 = OpCompositeConstruct %v4float %f1 %f2 %f3 %f1
%f5 = OpCompositeConstruct %v2float %f1 %f
%sign = OpBitwiseAnd %uint %u %top
%zero = OpBitcast %float %sign
%no = OpLogicalNot %bool %t
%t2 = OpCompositeConstruct %v2bool %t %no
";

/// Every operation a module may ask of a subgroup, by the type of its answer
/// `%a`: each fold of each kind, of one value or several, as a reduction and
/// either scan, and the rest over what names each lane alike and apart.
fn operations() -> Vec<(String, (String, u32))> {
    let mut asked: Vec<(String, &str)> = Vec::new();
    let mut ask = |text: String, ty: &'static str| asked.push((text, ty));
    ask("%a = OpGroupNonUniformElect %bool %c3".into(), "%bool");
    for vote in ["All", "Any"] {
        for of in ["%t", "%no", "%yes"] {
            ask(
                format!("%a = OpGroupNonUniform{vote} %bool %c3 {of}"),
                "%bool",
            );
        }
    }
    // Noughts of either sign compare alike.
    for of in [
        "%u", "%f", "%t", "%shared", "%s4", "%u4", "%f4", "%f5", "%zero",
    ] {
        ask(
            format!("%a = OpGroupNonUniformAllEqual %bool %c3 {of}"),
            "%bool",
        );
    }
    for lane in ["%c0", "%c3", "%c5", "%c15", "%c16", "%c1000"] {
        ask(
            format!("%a = OpGroupNonUniformBroadcast %uint %c3 %u {lane}"),
            "%uint",
        );
        ask(
            format!("%a = OpGroupNonUniformBroadcast %v4float %c3 %f4 {lane}"),
            "%v4float",
        );
    }
    for (ty, of) in [
        ("%uint", "%u"),
        ("%v4uint", "%u4"),
        ("%bool", "%t"),
        ("%v2bool", "%t2"),
    ] {
        ask(
            format!("%a = OpGroupNonUniformBroadcastFirst {ty} %c3 {of}"),
            ty,
        );
    }
    ask(
        "%a = OpGroupNonUniformBallot %v4uint %c3 %t".into(),
        "%v4uint",
    );
    // Of a ballot all lanes hold, and of one each its own.
    for ballot in [
        "%cast = OpGroupNonUniformBallot %v4uint %c3 %t",
        "%cast = OpCopyObject %v4uint %u4",
    ] {
        for read in [
            "InverseBallot %bool %c3 %cast",
            "BallotBitExtract %bool %c3 %cast %c5",
            "BallotBitExtract %bool %c3 %cast %c16",
            "BallotBitExtract %bool %c3 %cast %u",
            "BallotBitExtract %bool %c3 %cast %c40",
        ] {
            ask(format!("{ballot}\n%a = OpGroupNonUniform{read}"), "%bool");
        }
        for read in [
            "BallotBitCount %uint %c3 Reduce %cast",
            "BallotBitCount %uint %c3 InclusiveScan %cast",
            "BallotBitCount %uint %c3 ExclusiveScan %cast",
            "BallotFindLSB %uint %c3 %cast",
            "BallotFindMSB %uint %c3 %cast",
        ] {
            ask(format!("{ballot}\n%a = OpGroupNonUniform{read}"), "%uint");
        }
    }
    asked.extend(folds());
    asked
        .into_iter()
        .map(|(text, ty)| {
            let (words, count) = as_words(ty);
            (text.clone(), (format!("{VECTORS}{text}\n{words}"), count))
        })
        .collect()
}

/// Each fold of each kind, of one value or several, every way it is scanned.
fn folds() -> Vec<(String, &'static str)> {
    let mut asked = Vec::new();
    for scan in ["Reduce", "InclusiveScan", "ExclusiveScan"] {
        for (ops, kinds) in [
            (
                &[
                    "IAdd",
                    "IMul",
                    "UMin",
                    "UMax",
                    "BitwiseAnd",
                    "BitwiseOr",
                    "BitwiseXor",
                ][..],
                &[("%uint", "%u"), ("%v4uint", "%u4")][..],
            ),
            (&["SMin", "SMax"], &[("%int", "%i"), ("%v4int", "%i4")]),
            (
                &["FAdd", "FMul", "FMin", "FMax"],
                &[("%float", "%f1"), ("%v4float", "%f4")],
            ),
            (&["FMin", "FMax"], &[("%float", "%f")]),
            (
                &["LogicalAnd", "LogicalOr", "LogicalXor"],
                &[("%bool", "%t"), ("%v2bool", "%t2")],
            ),
        ] {
            for op in ops {
                for &(ty, of) in kinds {
                    let fold = format!("%a = OpGroupNonUniform{op} {ty} %c3 {scan} {of}");
                    asked.push((fold, ty));
                }
            }
        }
    }
    asked
}

/// A word for each of `count` invocations: small ones, large ones, the floats a
/// minimum tells apart, a `NaN` and both infinities among them, and now and then
/// one word for all, itself at times a `NaN`.
fn words(rng: &mut Prng, count: u32) -> Vec<u32> {
    let floats = [
        1.5f32,
        -2.25,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        3.0e9,
        -1.0e-9,
    ];
    let alike = (rng.below(4) == 0).then(|| match rng.below(2) {
        0 => f32::NAN.to_bits(),
        _ => rng.next_u32() >> 4,
    });
    (0..count)
        .map(|_| {
            alike.unwrap_or_else(|| match rng.below(4) {
                0 => rng.next_u32() % 40,
                1 => rng.pick(&floats).to_bits(),
                _ => rng.next_u32() & 0xbfff_ffff,
            })
        })
        .collect()
}

/// `program` run over the words `given`, a lane the hardware never started
/// holding `leftover`: what each invocation left.
fn left(program: &Program, given: &[u32], leftover: u32) -> Vec<u32> {
    let buffers = [given.to_vec(), vec![0; given.len() * 4]];
    let model = Model {
        leftover,
        ..Model::default()
    };
    ran_on(program, &buffers, (&[], [GROUPS, 1, 1]), model).swap_remove(1)
}

/// What each invocation of `module` run over the words `given` on `gpu` left.
fn by_software(gpu: &SoftwareGpu, module: Admitted, given: &[u32]) -> Vec<u32> {
    let nothing = vec![0; given.len() * 4];
    gpu.run(module, &[], &[given, &nothing], [GROUPS, 1, 1])
        .expect("ran on the software device")
        .swap_remove(1)
}

/// `words`, of what `named` answers, less the sign of a nought where that is a sum
/// of floats: one of a nought and nothing else may be either.
fn unsigned(named: &str, mut words: Vec<u32>) -> Vec<u32> {
    let summed = named.contains("FAdd");
    for word in words.iter_mut().filter(|word| summed && **word == 1 << 31) {
        *word = 0;
    }
    words
}

/// Every operation leaves in every lane what the software device leaves there,
/// to the bit, whatever a lane never started holds: over each size of
/// workgroup, its lanes together, parted and leaving a loop.
#[test]
fn every_operation_answers_each_lane_as_the_software_device_does() {
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "every_operation_answers_each_lane_as_the_software_device_does",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    for (at, (named, body)) in operations().iter().enumerate() {
        for (k, reached) in [Reached::Together, Reached::Parted, Reached::Leaving]
            .into_iter()
            .enumerate()
        {
            // Each size with each operation some way, and each way with some.
            for (_, size) in SIZES
                .into_iter()
                .enumerate()
                .filter(|(s, _)| (s + at) % 3 == k)
            {
                let text = kernel(size, reached, (&body.0, body.1));
                let module = admitted_text(&text);
                let program = compiled_from(&module);
                let given = words(&mut rng, size * GROUPS);
                let expected = unsigned(named, by_software(&gpu, module, &given));
                for leftover in LEFTOVERS {
                    assert_eq!(
                        unsigned(named, left(&program, &given, leftover)),
                        expected,
                        "{named}\nin workgroups of {size}, {reached:?}, over {given:x?}, {leftover:#x} left"
                    );
                }
            }
        }
    }
}

/// A broadcast moves words, more of them than are folded side by side: a vector
/// of 64-bit floats, made and read as pairs of words, of a lane named, of the
/// first, and of one there is none of.
#[test]
fn a_broadcast_moves_more_words_than_go_side_by_side() {
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "a_broadcast_moves_more_words_than_go_side_by_side",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let (mut made, mut read) = (String::new(), String::new());
    for k in 0..4 {
        write!(
            made,
            "%low{k} = OpCompositeExtract %uint %u4 {k}\n\
             %pair{k} = OpCompositeConstruct %v2uint %low{k} %x\n\
             %long{k} = OpBitcast %double %pair{k}\n"
        )
        .expect("written");
        write!(
            read,
            "%part{k} = OpCompositeExtract %double %a {k}\n\
             %two{k} = OpBitcast %v2uint %part{k}\n\
             %first{k} = OpCompositeExtract %uint %two{k} 0\n\
             %second{k} = OpCompositeExtract %uint %two{k} 1\n\
             %times{k} = OpIMul %uint %first{k} %c31\n\
             %r{k} = OpIAdd %uint %times{k} %second{k}\n"
        )
        .expect("written");
    }
    let decls = "%v2uint = OpTypeVector %uint 2\n%double = OpTypeFloat 64\n\
                 %v4double = OpTypeVector %double 4\n";
    for asked in [
        "BroadcastFirst %v4double %c3 %wide",
        "Broadcast %v4double %c3 %wide %c3",
        "Broadcast %v4double %c3 %wide %c16",
    ] {
        for size in [5, 16, 24] {
            let body = format!(
                "{VECTORS}{made}\
                 %wide = OpCompositeConstruct %v4double %long0 %long1 %long2 %long3\n\
                 %a = OpGroupNonUniform{asked}\n{read}{}{}",
                places(4),
                stored(4)
            );
            let text = dispatched(size, ("", "", decls), &body).replacen(
                "OpCapability Shader\n",
                "OpCapability Shader\nOpCapability Float64\n",
                1,
            );
            let module = admitted_text(&text);
            let program = compiled_from(&module);
            let given = words(&mut rng, size * GROUPS);
            let expected = by_software(&gpu, module, &given);
            for leftover in LEFTOVERS {
                let left = left(&program, &given, leftover);
                assert_eq!(left, expected, "{asked} in workgroups of {size}");
            }
        }
    }
}

/// The instructions a kernel takes that stores what each operation makes of one word, in
/// whole batches: a rotation waits on what it rotates, and none here is made to wait more
/// often than it must be.
#[test]
fn an_operation_takes_few_instructions() {
    let taken = |made: &str| {
        let module = admitted_text(&kernel(LANES, Reached::Together, (made, 1)));
        compiled_from(&module).code.len()
    };
    let bits = "%r0 = OpBitcast %uint %a\n";
    let truth = "%r0 = OpSelect %uint %a %c1 %c0\n";
    let word = "%r0 = OpCopyObject %uint %a\n";
    for (made, stored, most) in [
        ("OpCopyObject %uint %u", word, 40),
        ("OpGroupNonUniformIAdd %uint %c3 Reduce %u", word, 48),
        ("OpGroupNonUniformIAdd %uint %c3 InclusiveScan %u", word, 50),
        ("OpGroupNonUniformUMax %uint %c3 ExclusiveScan %u", word, 53),
        ("OpGroupNonUniformFMin %float %c3 Reduce %f", bits, 50),
        ("OpGroupNonUniformFAdd %float %c3 Reduce %f", bits, 57),
        (
            "OpGroupNonUniformFAdd %float %c3 InclusiveScan %f",
            bits,
            73,
        ),
        (
            "OpGroupNonUniformFMul %float %c3 ExclusiveScan %f",
            bits,
            86,
        ),
        ("OpGroupNonUniformAny %bool %c3 %t", truth, 54),
        ("OpGroupNonUniformIMul %uint %c3 Reduce %u", word, 50),
        ("OpGroupNonUniformBroadcastFirst %uint %c3 %u", word, 41),
        ("OpGroupNonUniformBroadcast %uint %c3 %u %c5", word, 42),
    ] {
        let taken = taken(&format!("%a = {made}\n{stored}"));
        assert!(taken <= most, "{made}: {taken}");
    }
}

/// Zeros of either sign compare alike: which of them is least each lane would
/// find in an order of its own, and all are given one.
#[test]
fn an_extreme_of_zeros_is_one_of_them_in_every_lane() {
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "an_extreme_of_zeros_is_one_of_them_in_every_lane",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    for op in ["FMin", "FMax"] {
        let body = format!(
            "%zero = OpBitcast %float %u\n%a = OpGroupNonUniform{op} %float %c3 Reduce %zero\n\
             %r0 = OpBitcast %uint %a\n"
        );
        for size in [5, 16, 24] {
            let module = admitted_text(&kernel(size, Reached::Together, (&body, 1)));
            let program = compiled_from(&module);
            for _ in 0..8 {
                let zero = |_| (rng.next_u32() & 1) << 31;
                let given: Vec<u32> = (0..size * GROUPS).map(zero).collect();
                let left = left(&program, &given, LEFTOVERS[0]);
                let answers: Vec<u32> = left.into_iter().step_by(4).collect();
                for group in answers.chunks(size as usize) {
                    for lanes in group.chunks(N) {
                        assert!(
                            lanes.iter().all(|&word| word == lanes[0] && word << 1 == 0),
                            "{op} over {given:x?} in workgroups of {size}: {lanes:x?}"
                        );
                    }
                }
            }
        }
    }
}

/// Everything an invocation is told of its subgroup: each its own word, the
/// first three in turn beside the masks'.
fn told() -> (String, String, String) {
    let (mut decorations, mut decls, mut body) = (
        String::from(
            "OpDecorate %lane BuiltIn SubgroupLocalInvocationId
OpDecorate %size BuiltIn SubgroupSize
OpDecorate %which BuiltIn SubgroupId
OpDecorate %many BuiltIn NumSubgroups
",
        ),
        String::from(
            "%pword = OpTypePointer Input %uint
%pmask = OpTypePointer Input %v4uint
%lane = OpVariable %pword Input
%size = OpVariable %pword Input
%which = OpVariable %pword Input
%many = OpVariable %pword Input
",
        ),
        String::from(
            "%n0 = OpLoad %uint %lane
%n1 = OpLoad %uint %size
%n2 = OpLoad %uint %which
%n3 = OpLoad %uint %many
%h0 = OpIMul %uint %n1 %c1000
%h1 = OpIAdd %uint %h0 %n0
%h2 = OpIMul %uint %n3 %c1000
%h3 = OpIAdd %uint %h2 %n2
",
        ),
    );
    for (k, mask) in ["Eq", "Ge", "Gt", "Le", "Lt"].into_iter().enumerate() {
        writeln!(decorations, "OpDecorate %m{k} BuiltIn Subgroup{mask}Mask").expect("written");
        writeln!(decls, "%m{k} = OpVariable %pmask Input").expect("written");
        writeln!(body, "%l{k} = OpLoad %v4uint %m{k}").expect("written");
        for word in 0..4 {
            writeln!(body, "%l{k}w{word} = OpCompositeExtract %uint %l{k} {word}")
                .expect("written");
        }
    }
    // The masks' first words two to a word, and their others all together.
    let mut rest = String::from("%c0");
    for k in 0..5 {
        for word in 1..4 {
            writeln!(
                body,
                "%or{k}w{word} = OpBitwiseOr %uint {rest} %l{k}w{word}"
            )
            .expect("written");
            rest = format!("%or{k}w{word}");
        }
    }
    write!(
        body,
        "%hi0 = OpShiftLeftLogical %uint %l1w0 %c16
%pair0 = OpBitwiseOr %uint %hi0 %l0w0
%hi1 = OpShiftLeftLogical %uint %l3w0 %c16
%pair1 = OpBitwiseOr %uint %hi1 %l2w0
%pair2 = OpIAdd %uint %l4w0 {rest}
%mixed = OpIMul %uint %pair2 %c1000
%r0 = OpCopyObject %uint %h1
%r1 = OpIAdd %uint %h3 %mixed
%r2 = OpCopyObject %uint %pair0
%r3 = OpCopyObject %uint %pair1
"
    )
    .expect("written");
    (decorations, decls, body)
}

/// An invocation is told of its subgroup what the software device tells it,
/// whether its workgroup shares a batch with others or, its lanes computing
/// together, keeps one of its own.
#[test]
fn an_invocation_is_told_of_its_subgroup_however_its_workgroup_is_packed() {
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let (decorations, decls, body) = told();
    let elects = "%first = OpGroupNonUniformElect %bool %c3
%one = OpSelect %uint %first %c1 %c0
OpStore %s0 %one
";
    let interface = "%lane %size %which %many %m0 %m1 %m2 %m3 %m4";
    for size in [1u32, 2, 3, 4, 5, 8, 9, 12, 15, 16, 24, 40] {
        for together in [false, true] {
            let first = if together { elects } else { "" };
            let body = format!("{}{first}{}", places(4), body.clone() + &stored(4));
            let text = dispatched(size, (interface, &decorations, &decls), &body);
            let module = admitted_text(&text);
            let program = compiled_from(&module);
            let form = program.compute().expect("a compute program");
            assert_eq!(form.apart, together, "{size}");
            let shared = form.packing().expect("packed").groups() > 1;
            assert_eq!(shared, !together && size <= LANES / 2, "{size}");
            let given = vec![0; (size * GROUPS) as usize];
            let expected = by_software(&gpu, module, &given);
            for leftover in LEFTOVERS {
                assert_eq!(
                    left(&program, &given, leftover),
                    expected,
                    "{size}, {together}"
                );
            }
        }
    }
}

/// Folds either side of a barrier: each subgroup's own total left for the rest
/// of its workgroup, whose totals each then folds again.
const TOTALLED: &str = "%n = OpLoad %uint %which
%many = OpLoad %uint %count
%total = OpGroupNonUniformIAdd %uint %c3 Reduce %u
%mine = OpAccessChain %pshared %totals %n
OpStore %mine %total
OpControlBarrier %c2 %c2 %acquires
%turned = OpIAdd %uint %n %c1
%next = OpUMod %uint %turned %many
%theirs = OpAccessChain %pshared %totals %next
%other = OpLoad %uint %theirs
%lane_s = OpBitwiseXor %uint %other %x
%r0 = OpGroupNonUniformBitwiseXor %uint %c3 InclusiveScan %lane_s
%r1 = OpGroupNonUniformUMax %uint %c3 Reduce %lane_s
%r2 = OpCopyObject %uint %other
%r3 = OpCopyObject %uint %total
";

#[test]
fn folds_either_side_of_a_barrier_answer_as_the_software_device_does() {
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "folds_either_side_of_a_barrier_answer_as_the_software_device_does",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    for size in [5u32, 16, 24, 40, 64] {
        let text = dispatched(
            size,
            (
                "%which %count %totals",
                "OpDecorate %which BuiltIn SubgroupId\nOpDecorate %count BuiltIn NumSubgroups\n",
                "%pword = OpTypePointer Input %uint
%which = OpVariable %pword Input
%count = OpVariable %pword Input
%acquires = OpConstant %uint 264
%four = OpTypeArray %uint %c4
%pfour = OpTypePointer Workgroup %four
%pshared = OpTypePointer Workgroup %uint
%totals = OpVariable %pfour Workgroup
",
            ),
            &format!("{TOTALLED}{}{}", places(4), stored(4)),
        );
        let module = admitted_text(&text);
        let program = compiled_from(&module);
        let given = words(&mut rng, size * GROUPS);
        let expected = by_software(&gpu, module, &given);
        for leftover in LEFTOVERS {
            assert_eq!(left(&program, &given, leftover), expected, "{size}");
        }
    }
}

/// A value paths leave where they meet, folded there first of all: where a
/// choice every lane makes alike rejoins, and at the head of a loop they all
/// turn.
#[test]
fn what_paths_leave_is_folded_where_they_meet() {
    const REJOINED: &str = "OpSelectionMerge %met None
OpBranchConditional %chosen %one %other
%one = OpLabel
%left = OpIAdd %uint %u %c1
OpBranch %met
%other = OpLabel
OpBranch %met
%met = OpLabel
%v = OpPhi %uint %left %one %u %other
%sum = OpGroupNonUniformIAdd %uint %c3 InclusiveScan %v
%r0 = OpBitwiseXor %uint %sum %u
";
    const TURNED: &str = "OpBranch %head
%head = OpLabel
%turn = OpPhi %uint %c0 %entry %next %latch
%v = OpPhi %uint %u %entry %new %latch
%sum = OpGroupNonUniformIAdd %uint %c3 InclusiveScan %v
OpLoopMerge %met %latch None
OpBranch %latch
%latch = OpLabel
%new = OpBitwiseXor %uint %sum %x
%next = OpIAdd %uint %turn %c1
%again = OpULessThan %bool %next %many
OpBranchConditional %again %head %met
%met = OpLabel
%r0 = OpCopyObject %uint %sum
";
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "what_paths_leave_is_folded_where_they_meet",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let counted = (
        "%counts",
        "OpDecorate %counts BuiltIn NumWorkgroups\n",
        "%counts = OpVariable %pin Input\n",
    );
    for (met, by) in [(REJOINED, "%c1"), (REJOINED, "%c4"), (TURNED, "%c1")] {
        let body = format!(
            "{}%groups = OpLoad %v3uint %counts\n%many = OpCompositeExtract %uint %groups 0\n\
             %bit = OpBitwiseAnd %uint %many {by}\n%chosen = OpINotEqual %bool %bit %c0\n\
             {met}{}",
            places(1),
            stored(1)
        );
        for size in [16, 48, 64] {
            let module = admitted_text(&dispatched(size, counted, &body));
            let program = compiled_from(&module);
            let given = words(&mut rng, size * GROUPS);
            let expected = by_software(&gpu, module, &given);
            let left = left(&program, &given, LEFTOVERS[0]);
            assert_eq!(left, expected, "in workgroups of {size}:\n{met}");
        }
    }
}

/// The values a kernel holds at once past what a thread's registers do.
const HELD: u32 = 70;

/// Values held across folds and scans, more of them than a thread's registers,
/// are spilled round what lives in accumulators alone and never into it.
#[test]
fn values_held_across_folds_are_spilled_round_them() {
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "values_held_across_folds_are_spilled_round_them",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut body = String::from("%v0 = OpBitwiseXor %uint %u %x\n");
    for k in 1..HELD {
        write!(
            body,
            "%w{k} = OpIMul %uint %v{} %c{}\n%v{k} = OpIAdd %uint %w{k} %x\n",
            k - 1,
            [31, 9, 1000][k as usize % 3]
        )
        .expect("written");
    }
    // Each held until the last fold is done, and folded some way.
    let (mut summed, mut met) = (String::from("%c0"), String::new());
    for k in 0..HELD {
        let how = [
            format!("%f{k} = OpGroupNonUniformIAdd %uint %c3 Reduce %v{k}\n"),
            format!("%f{k} = OpGroupNonUniformUMin %uint %c3 InclusiveScan %v{k}\n"),
            format!("%f{k} = OpGroupNonUniformBroadcastFirst %uint %c3 %v{k}\n"),
            format!("%f{k} = OpGroupNonUniformIMul %uint %c3 ExclusiveScan %v{k}\n"),
            format!(
                "%e{k} = OpGroupNonUniformAllEqual %bool %c3 %v{k}\n\
                 %f{k} = OpSelect %uint %e{k} %c5 %c9\n"
            ),
        ];
        body += &how[k as usize % how.len()];
    }
    for k in 0..HELD {
        write!(
            met,
            "%a{k} = OpBitwiseXor %uint %f{k} %v{}\n%s_{k} = OpIAdd %uint {summed} %a{k}\n\
             %t{k} = OpIMul %uint %s_{k} %c31\n",
            HELD - 1 - k
        )
        .expect("written");
        summed = format!("%t{k}");
    }
    writeln!(body, "{met}%r0 = OpCopyObject %uint {summed}").expect("written");
    for size in [5u32, 16, 24] {
        let text = dispatched(
            size,
            ("", "", ""),
            &format!("{body}{}{}", places(1), stored(1)),
        );
        let module = admitted_text(&text);
        let program = compiled_from(&module);
        assert!(program.scratch_bytes > 0, "{size}: spilled");
        let given = words(&mut rng, size * GROUPS);
        let expected = by_software(&gpu, module, &given);
        for leftover in LEFTOVERS {
            assert_eq!(left(&program, &given, leftover), expected, "{size}");
        }
    }
}

/// A batch of some vertices, or fragments, taking part in what its lanes
/// compute together: by lane, what each has where it does.
struct Taking<T>([Option<T>; N]);

impl<T: Copy> Taking<T> {
    /// Those taking part, in the order of their lanes.
    fn each(&self) -> impl Iterator<Item = (usize, T)> + '_ {
        let lanes = self.0.iter().enumerate();
        lanes.filter_map(|(lane, value)| value.map(|value| (lane, value)))
    }

    /// `of` each lane taking part, a nought for any other.
    fn answered(&self, of: impl Fn(usize) -> u32) -> [u32; N] {
        core::array::from_fn(|lane| self.0[lane].map_or(0, |_| of(lane)))
    }
}

impl Taking<u32> {
    /// Whether a lane is the first, how many there are, the sum of all of them
    /// and that of those below it.
    fn folds(&self) -> [[u32; N]; 4] {
        let first = self.each().next().map(|(lane, _)| lane);
        let below = |lane| self.each().filter(move |&(at, _)| at < lane);
        [
            self.answered(|lane| u32::from(Some(lane) == first)),
            self.answered(|_| u32::try_from(self.each().count()).expect("small")),
            self.answered(|_| self.each().map(|(_, value)| value).sum()),
            self.answered(|lane| below(lane).map(|(_, value)| value).sum()),
        ]
    }

    /// What the first holds, what lane `named` does, and a bit for each lane
    /// holding an odd number.
    fn shown(&self, named: usize) -> [[u32; N]; 3] {
        let first = self.each().next().map_or(0, |(_, value)| value);
        let odd = self.each().filter(|&(_, value)| value % 2 == 1);
        let odd: u32 = odd.map(|(lane, _)| 1u32 << lane).sum();
        [first, self.0[named].unwrap_or(0), odd].map(|word| self.answered(|_| word))
    }
}

/// What [`Taking::folds`] and [`Taking::shown`] answer of `%n`, in `%w0` to
/// `%w6`, given `%bool`, `%uint` and `%v4u`, and the constants the two stages
/// below declare.
const ASKED: &str = "%low = OpBitwiseAnd %uint %n %u1
%is_odd = OpINotEqual %bool %low %u0
%is_first = OpGroupNonUniformElect %bool %u3
%w0 = OpSelect %uint %is_first %u1 %u0
%w1 = OpGroupNonUniformIAdd %uint %u3 Reduce %u1
%w2 = OpGroupNonUniformIAdd %uint %u3 Reduce %n
%w3 = OpGroupNonUniformIAdd %uint %u3 ExclusiveScan %n
%w4 = OpGroupNonUniformBroadcastFirst %uint %u3 %n
%w5 = OpGroupNonUniformBroadcast %uint %u3 %n %u2
%cast = OpGroupNonUniformBallot %v4u %u3 %is_odd
%w6 = OpCompositeExtract %uint %cast 0
";

/// The locations a test's vertices give four words of each: enough that some
/// lie in rows of the VPM no small immediate names.
const LOCATIONS: u32 = 5;

/// A vertex stage giving [`ASKED`] of its vertices' numbers — of all of them,
/// or of those no multiple of three — in its first two locations, noughts to
/// the rest, and its number in every other.
fn numbering(parted: bool) -> String {
    let (mut names, mut marks, mut decls, mut given) =
        (String::new(), String::new(), String::new(), String::new());
    for k in 0..LOCATIONS {
        write!(names, " %o{k}").expect("written");
        write!(
            marks,
            "OpDecorate %o{k} Location {k}\nOpDecorate %o{k} Flat\n"
        )
        .expect("written");
        writeln!(decls, "%o{k} = OpVariable %pwords Output").expect("written");
        writeln!(given, "OpStore %o{k} %every").expect("written");
    }
    let taking = if parted {
        "%third = OpUMod %uint %n %u3\n%takes = OpINotEqual %bool %third %u0\n"
    } else {
        "%takes = OpCopyObject %bool %yes\n"
    };
    format!(
        r#"OpCapability Shader
{CAPABILITIES}OpMemoryModel Logical GLSL450
OpEntryPoint Vertex %main "main" %vertex %position{names}
OpDecorate %vertex BuiltIn VertexIndex
OpDecorate %position BuiltIn Position
{marks}%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%float = OpTypeFloat 32
%uint = OpTypeInt 32 0
%int = OpTypeInt 32 1
%v4 = OpTypeVector %float 4
%v4u = OpTypeVector %uint 4
%ii = OpTypePointer Input %int
%pplace = OpTypePointer Output %v4
%pwords = OpTypePointer Output %v4u
%vertex = OpVariable %ii Input
%position = OpVariable %pplace Output
{decls}%yes = OpConstantTrue %bool
%f1 = OpConstant %float 1.0
%u0 = OpConstant %uint 0
%u1 = OpConstant %uint 1
%u2 = OpConstant %uint 2
%u3 = OpConstant %uint 3
%none = OpConstantComposite %v4u %u0 %u0 %u0 %u0
%ones = OpConstantComposite %v4 %f1 %f1 %f1 %f1
%main = OpFunction %void None %fn
%entry = OpLabel
%number = OpLoad %int %vertex
%n = OpBitcast %uint %number
%every = OpCompositeConstruct %v4u %n %n %n %n
OpStore %position %ones
{given}OpStore %o0 %none
OpStore %o1 %none
{taking}OpSelectionMerge %met None
OpBranchConditional %takes %in %met
%in = OpLabel
{ASKED}%first = OpCompositeConstruct %v4u %w0 %w1 %w2 %w3
%second = OpCompositeConstruct %v4u %w4 %w5 %w6 %n
OpStore %o0 %first
OpStore %o1 %second
OpBranch %met
%met = OpLabel
OpReturn
OpFunctionEnd
"#
    )
}

/// The vertices of a batch compute together, and no lane given none takes part:
/// the first of several is each batch's own first, and what they answer lies
/// in every row asked for.
#[test]
fn a_batch_s_vertices_compute_together_and_a_lane_given_none_takes_no_part() {
    let setting = VertexSetting {
        attributes: Vec::new(),
        points: false,
        gives: Gives::Shaded(
            (0..LOCATIONS)
                .flat_map(|location| (0..4).map(move |component| (location, component)))
                .collect(),
        ),
    };
    for parted in [false, true] {
        let module = admitted_text(&numbering(parted));
        let program = try_compiled_for(&module, &Setting::Vertex(setting.clone()))
            .unwrap_or_else(|refusal| panic!("{refusal:?}"));
        let form = match program.form {
            Form::Vertex(form @ VertexForm { vertex: true, .. }) => form,
            ref form => panic!("{form:?}"),
        };
        for (held, leftover) in [(N, 1), (N - 3, 1), (5, 0x7fba_dbad), (1, u32::MAX)] {
            let vertices: Vec<u32> = (0u32..).map(|k| 7 + k * 5 % 23).take(held).collect();
            let taking = Taking(core::array::from_fn(|lane| {
                let number = vertices.get(lane).copied();
                number.filter(|number| !parted || number % 3 != 0)
            }));
            let supply = Supply {
                viewport: [1.0; 4],
                leftover,
                ..Supply::default()
            };
            let batch = VertexBatch {
                vertices: vertices.clone(),
                instance: 0,
                form,
                rows: form.sectors(setting.rows()) * 8,
            };
            let mut memory = Memory {
                words: vec![0; 1 << 16],
            };
            let rows = run_vertices(&program, &mut memory, &supply, &batch)
                .unwrap_or_else(|fault| panic!("{fault:?}"));
            let given = |k: usize, lane: usize| {
                let row = rows[SHADED_ROWS as usize + k].expect("a row given");
                row[lane]
            };
            let expected = [&taking.folds()[..], &taking.shown(2)[..]].concat();
            for (lane, &number) in vertices.iter().enumerate() {
                for (k, words) in expected.iter().enumerate() {
                    assert_eq!(given(k, lane), words[lane], "{held}, word {k}, lane {lane}");
                }
                for k in 8..LOCATIONS as usize * 4 {
                    assert_eq!(given(k, lane), number, "{held}, word {k}, lane {lane}");
                }
            }
        }
    }
}

/// How a test's fragments leave, before its batch computes together.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Leaving {
    /// None does.
    None,
    /// Those numbered by a multiple of three are discarded.
    Discarded,
    /// They go round what the rest compute, and answer noughts.
    Parted,
}

/// A fragment stage writing [`ASKED`] of its fragments' columns and rows, all
/// but the first word, whose difference across each quad it writes in its
/// place where `quads`.
fn shading(leaving: Leaving, quads: bool) -> String {
    let leaves = match leaving {
        Leaving::None => "",
        Leaving::Discarded => {
            "%third = OpUMod %uint %n %u3\n%goes = OpIEqual %bool %third %u0\n\
             OpSelectionMerge %stays None\nOpBranchConditional %goes %out %stays\n\
             %out = OpLabel\nOpKill\n%stays = OpLabel\n"
        }
        Leaving::Parted => {
            "%third = OpUMod %uint %n %u3\n%takes = OpINotEqual %bool %third %u0\n\
             OpSelectionMerge %met None\nOpBranchConditional %takes %in %met\n%in = OpLabel\n"
        }
    };
    let mut given = String::from("%u4 = OpCopyObject %uint %w4\n");
    for (k, word) in ["w0", "w1", "w2", "w3", "w5", "w6"].into_iter().enumerate() {
        let made = if leaving == Leaving::Parted {
            format!("OpPhi %uint %u0 %entry %{word} %in")
        } else {
            format!("OpCopyObject %uint %{word}")
        };
        writeln!(given, "%g{k} = {made}").expect("written");
    }
    let given = if leaving == Leaving::Parted {
        format!(
            "OpBranch %met\n%met = OpLabel\n{}",
            &given[given.find('\n').map_or(0, |at| at + 1)..]
        )
    } else {
        given
    };
    let first = if quads {
        "%wide = OpConvertUToF %float %g1\n%step = OpDPdx %float %wide\n\
         %back = OpConvertFToS %int %step\n%word = OpBitcast %uint %back\n"
    } else {
        "%word = OpCopyObject %uint %g0\n"
    };
    let body = format!(
        "%at = OpLoad %v4 %coord\n%across = OpCompositeExtract %float %at 0\n\
         %down = OpCompositeExtract %float %at 1\n%column = OpConvertFToU %uint %across\n\
         %row = OpConvertFToU %uint %down\n%tens = OpIMul %uint %row %u100\n\
         %n = OpIAdd %uint %tens %column\n{leaves}{ASKED}{given}{first}\
         %fifth = OpShiftLeftLogical %uint %g4 %u16\n%both = OpBitwiseOr %uint %fifth %g5\n\
         %all = OpCompositeConstruct %v4u %word %g2 %g3 %both\nOpStore %colour %all"
    );
    Stage {
        capabilities: CAPABILITIES,
        interface: "%coord %colour",
        decorations: "OpDecorate %coord BuiltIn FragCoord\nOpDecorate %colour Location 0",
        decls: "%coord = OpVariable %i4 Input\n%colour = OpVariable %o4u Output\n\
                %u16 = OpConstant %uint 16\n%u100 = OpConstant %uint 100",
        body: &body,
        ..Stage::default()
    }
    .text()
}

/// The fragments of a batch compute together, and neither one discarded, a
/// lane beside a primitive nor a quad the hardware never gave takes part: a
/// lane beside one, read by its quad, holds nought.
#[test]
fn a_batch_s_fragments_compute_together_and_no_lane_beside_one_takes_part() {
    for leaving in [Leaving::None, Leaving::Discarded, Leaving::Parted] {
        for quads in [false, true] {
            let program = fragment::compiled(&shading(leaving, quads), &WORDS);
            assert_eq!(fragment::form(&program).quads, quads);
            for (covered, leftover) in [
                (0xffffu32, 1),
                (0x0ff0, 0x7fba_dbad),
                (0xa3c5, u32::MAX),
                (0x1000, 1),
            ] {
                let mut batch = fragment::quads();
                batch.coverage = core::array::from_fn(|lane| (covered >> lane & 1) as u8);
                let number = |lane: usize| batch.pixels[lane].1 * 100 + batch.pixels[lane].0;
                let taking = Taking(core::array::from_fn(|lane| {
                    let takes = leaving == Leaving::None || number(lane) % 3 != 0;
                    (batch.coverage[lane] != 0 && takes).then(|| number(lane))
                }));
                let supply = Supply {
                    leftover,
                    ..Supply::default()
                };
                let mut memory = Memory {
                    words: vec![0; 1 << 16],
                };
                let shaded = run_fragments(&program, &mut memory, &supply, &batch)
                    .unwrap_or_else(|fault| panic!("{fault:?}"));
                let [first, count, sum, below] = taking.folds();
                let [_, named, odd] = taking.shown(2);
                let step =
                    core::array::from_fn(|lane| count[lane | 1].wrapping_sub(count[lane & !1]));
                let both = core::array::from_fn(|lane| named[lane] << 16 | odd[lane]);
                let expected = [if quads { step } else { first }, sum, below, both];
                let written = shaded.colours[0].as_ref().expect("written");
                for lane in 0..N {
                    let kept = batch.coverage[lane] != 0
                        && (leaving != Leaving::Discarded || number(lane) % 3 != 0);
                    assert_eq!(shaded.coverage[lane] != 0, kept, "lane {lane}");
                    if kept {
                        assert_eq!(
                            written
                                .words
                                .iter()
                                .map(|word| word[lane])
                                .collect::<Vec<_>>(),
                            expected.map(|word| word[lane]),
                            "{leaving:?}, quads {quads}, over {covered:#x}, lane {lane}"
                        );
                    }
                }
            }
        }
    }
}
