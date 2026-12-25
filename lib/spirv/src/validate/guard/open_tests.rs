//! What the pass makes of an operation left open, what it leaves alone, and
//! what the check believes of one: `lib/gpu`'s tests run each at its edges.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::super::tests::sampled;
use super::super::Guarded;
use crate::assemble::admit_folded;
use crate::enumerant::Decoration;
use crate::{Admitted, Op, Value, Version};

/// A module computing `body` from `%x` and `%y`, words of its push constants,
/// the same as integers `%ix` and `%iy`, and a float `%fx`.
fn computing(body: &str) -> String {
    format!(
        r#"OpCapability Shader
%glsl = OpExtInstImport "GLSL.std.450"
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %pc
OpExecutionMode %main LocalSize 1 1 1
OpDecorate %push Block
OpMemberDecorate %push 0 Offset 0
OpMemberDecorate %push 1 Offset 4
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%uint = OpTypeInt 32 0
%int = OpTypeInt 32 1
%float = OpTypeFloat 32
%v2uint = OpTypeVector %uint 2
%v2bool = OpTypeVector %bool 2
%v2float = OpTypeVector %float 2
%u0 = OpConstant %uint 0
%u1 = OpConstant %uint 1
%u3 = OpConstant %uint 3
%u4 = OpConstant %uint 4
%u28 = OpConstant %uint 28
%u29 = OpConstant %uint 29
%u31 = OpConstant %uint 31
%u32 = OpConstant %uint 32
%u33 = OpConstant %uint 33
%i0 = OpConstant %int 0
%i1 = OpConstant %int 1
%i3 = OpConstant %int 3
%minus = OpConstant %int -1
%least = OpConstant %int -2147483648
%f0 = OpConstant %float 0.0
%fminus = OpConstant %float -1.0
%f2p31 = OpConstant %float 2147483648.0
%fm2p31 = OpConstant %float -2147483648.0
%f2p32 = OpConstant %float 4294967296.0
%under = OpConstant %float 4294967040.0
%some = OpConstantComposite %v2uint %u3 %u1
%none = OpConstantComposite %v2uint %u3 %u0
%nothing = OpConstantNull %v2uint
%noughts = OpConstantNull %v2float
%ends = OpConstantComposite %v2float %fminus %f2p32
%nan = OpConstant %float 0x7fc00000
%unsaid = OpConstantComposite %v2float %f0 %nan
%push = OpTypeStruct %uint %uint
%pc_ptr = OpTypePointer PushConstant %push
%pc_uint = OpTypePointer PushConstant %uint
%pc = OpVariable %pc_ptr PushConstant
%main = OpFunction %void None %fn
%entry = OpLabel
%xp = OpAccessChain %pc_uint %pc %u0
%x = OpLoad %uint %xp
%yp = OpAccessChain %pc_uint %pc %u1
%y = OpLoad %uint %yp
%ix = OpBitcast %int %x
%iy = OpBitcast %int %y
%fx = OpBitcast %float %x
%v = OpCompositeConstruct %v2uint %x %y
%fv = OpBitcast %v2float %v
{body}
OpReturn
OpFunctionEnd
"#
    )
}

fn admitted(body: &str) -> Admitted {
    let text = computing(body);
    admit_folded(&text, Version::NEWEST).unwrap_or_else(|refusal| panic!("{refusal:?} in\n{text}"))
}

/// The instructions `body`'s module holds once guarded.
fn guarded(body: &str) -> Vec<Op> {
    let guarded = admitted(body)
        .guarded()
        .unwrap_or_else(|error| panic!("{error:?} guarding\n{body}"));
    let module = guarded.admitted().module();
    module.instructions().iter().map(|i| i.op()).collect()
}

/// An unsigned divisor selected to be one where it is nought.
const DIVISOR: &str = "%z = OpIEqual %bool %y %u0\n%by = OpSelect %uint %z %u1 %y";

/// A signed one selected to be one there too, and where its dividend's quotient
/// by it overflows.
const SIGNED_DIVISOR: &str = "%z = OpIEqual %bool %iy %i0
%l = OpIEqual %bool %ix %least
%m = OpIEqual %bool %iy %minus
%o = OpLogicalAnd %bool %l %m
%a = OpLogicalOr %bool %z %o
%by = OpSelect %int %a %i1 %iy";

const SHIFT: &str = "%w = OpULessThan %bool %y %u32\n%by = OpSelect %uint %w %y %u0";

const SPAN: &str = "%w = OpULessThan %bool %y %u32
%at = OpSelect %uint %w %y %u0
%room = OpISub %uint %u32 %at
%fits = OpULessThan %bool %x %room
%few = OpSelect %uint %fits %x %room
%many = OpSelect %uint %w %few %u0";

const HELD: &str = "%above = OpFOrdGreaterThan %bool %fx %f0
%below = OpFOrdLessThan %bool %fx %f2p32
%w = OpLogicalAnd %bool %above %below
%h = OpSelect %float %w %fx %f0";

const SIGNED_HELD: &str = "%above = OpFOrdGreaterThan %bool %fx %fm2p31
%below = OpFOrdLessThan %bool %fx %f2p31
%w = OpLogicalAnd %bool %above %below
%h = OpSelect %float %w %fx %f0";

/// Floats selected to be nought where they are no number.
const NUMBERS: &str = "%n = OpFOrdNotEqual %v2bool %fv %noughts
%h = OpSelect %v2float %n %fv %noughts";

/// Every operation seen to answer its operands: constants it does, and shapes
/// that hold any other to one.
fn answered() -> Vec<String> {
    let after = |held: &str, op: &str| format!("{held}\n%r = {op}");
    [
        "%r = OpUDiv %uint %x %u3",
        "%r = OpUMod %uint %x %u4",
        "%r = OpSDiv %int %ix %i3",
        "%r = OpUDiv %v2uint %v %some",
        "%r = OpShiftLeftLogical %uint %x %u31",
        "%m = OpBitwiseAnd %uint %u31 %y\n%r = OpShiftRightLogical %uint %x %m",
        "%r = OpBitFieldUExtract %uint %x %u4 %u28",
        "%r = OpBitFieldInsert %uint %x %y %u32 %u0",
        "%h = OpExtInst %float %glsl NClamp %fx %f0 %under\n%r = OpConvertFToU %uint %h",
        "%h = OpExtInst %float %glsl NClamp %fx %fm2p31 %f0\n%r = OpConvertFToS %int %h",
        "%r = OpExtInst %uint %glsl UClamp %x %u3 %u4",
        "%r = OpExtInst %int %glsl SClamp %ix %minus %i3",
        "%r = OpExtInst %float %glsl FClamp %fx %fminus %f0",
        "%r = OpVectorShuffle %v2uint %v %v 3 0",
        "%r = OpExtInst %uint %glsl PackSnorm2x16 %ends",
        "%r = OpExtInst %uint %glsl PackHalf2x16 %fv",
    ]
    .map(String::from)
    .into_iter()
    .chain([
        after(DIVISOR, "OpUDiv %uint %x %by"),
        after(DIVISOR, "OpUMod %uint %x %by"),
        after(SIGNED_DIVISOR, "OpSDiv %int %ix %by"),
        after(SHIFT, "OpShiftLeftLogical %uint %x %by"),
        after(SPAN, "OpBitFieldUExtract %uint %x %at %many"),
        after(SPAN, "OpBitFieldInsert %uint %x %y %at %many"),
        after(HELD, "OpConvertFToU %uint %h"),
        after(SIGNED_HELD, "OpConvertFToS %int %h"),
        after(NUMBERS, "OpExtInst %uint %glsl PackUnorm2x16 %h"),
    ])
    .collect()
}

#[test]
fn an_operation_seen_to_answer_its_operands_is_kept_as_it_stands() {
    for body in sampled(answered()) {
        assert!(Guarded::new(admitted(&body)).is_some(), "{body}");
        let source = admitted(&body);
        let bytes = source.module().bytes().to_vec();
        let guarded = source.guarded().expect("guarded");
        assert_eq!(guarded.admitted().module().bytes(), bytes, "{body}");
    }
}

/// Each operation left open: what it is, and how many of it and of what else
/// its guarded module holds.
#[test]
fn an_operation_left_open_is_written_out_of_ones_that_are_not() {
    use Op as O;
    let cases: [(&str, &[(Op, usize)]); 18] = [
        ("OpUDiv %uint %x %y", &[(O::U_DIV, 1), (O::SELECT, 2)]),
        ("OpUMod %uint %x %y", &[(O::U_MOD, 1), (O::SELECT, 1)]),
        ("OpUDiv %v2uint %v %none", &[(O::U_DIV, 1), (O::SELECT, 2)]),
        (
            "OpUDiv %v2uint %v %nothing",
            &[(O::U_DIV, 1), (O::SELECT, 2)],
        ),
        ("OpSDiv %int %ix %iy", &[(O::S_DIV, 1), (O::SELECT, 2)]),
        ("OpSDiv %int %ix %minus", &[(O::S_DIV, 1), (O::SELECT, 2)]),
        (
            "OpSRem %int %ix %iy",
            &[(O::S_REM, 0), (O::S_DIV, 1), (O::SELECT, 1)],
        ),
        (
            "OpSRem %int %ix %i3",
            &[(O::S_REM, 0), (O::S_DIV, 1), (O::SELECT, 0)],
        ),
        (
            "OpSMod %int %ix %iy",
            &[(O::S_MOD, 0), (O::S_DIV, 1), (O::SELECT, 2)],
        ),
        // Of a divisor above nought, its remainder's sign alone is asked.
        (
            "OpSMod %int %ix %i3",
            &[(O::S_MOD, 0), (O::S_LESS_THAN, 1), (O::BITWISE_XOR, 0)],
        ),
        (
            "OpShiftRightLogical %uint %x %y",
            &[(O::SHIFT_RIGHT_LOGICAL, 1), (O::SELECT, 2)],
        ),
        (
            "OpBitFieldSExtract %int %ix %x %y",
            &[(O::BIT_FIELD_S_EXTRACT, 1), (O::SELECT, 3)],
        ),
        (
            "OpBitFieldUExtract %uint %x %u4 %u29",
            &[(O::BIT_FIELD_U_EXTRACT, 1), (O::SELECT, 3)],
        ),
        (
            "OpConvertFToS %int %fx",
            &[(O::CONVERT_F_TO_S, 1), (O::SELECT, 4)],
        ),
        (
            "OpExtInst %uint %glsl UClamp %x %u4 %u3",
            &[(O::EXT_INST, 2)],
        ),
        (
            "OpVectorShuffle %v2uint %v %v 0xFFFFFFFF 1",
            &[(O::VECTOR_SHUFFLE, 2)],
        ),
        (
            "OpExtInst %uint %glsl PackSnorm2x16 %fv",
            &[(O::EXT_INST, 1), (O::F_ORD_NOT_EQUAL, 1), (O::SELECT, 1)],
        ),
        (
            "OpExtInst %uint %glsl PackUnorm2x16 %unsaid",
            &[(O::EXT_INST, 1), (O::F_ORD_NOT_EQUAL, 1), (O::SELECT, 1)],
        ),
    ];
    for (op, held) in sampled(cases) {
        let body = format!("%r = {op}");
        assert!(Guarded::new(admitted(&body)).is_none(), "{op} is open");
        let made = guarded(&body);
        for &(named, count) in held {
            let found = made.iter().filter(|&&op| op == named).count();
            assert_eq!(found, count, "{op}: {named:?}");
        }
    }
}

/// Kept from being combined with others, which only an arithmetic instruction
/// may be, an operation written out of others is so no more.
#[test]
fn what_bars_combining_an_operation_goes_with_it() {
    let decorated = |op: &str| {
        let text = computing(&format!("%r = {op}"));
        let text = text.replacen(
            "OpDecorate %push Block",
            "OpDecorate %push Block\nOpDecorate %r NoContraction",
            1,
        );
        admit_folded(&text, Version::NEWEST)
            .unwrap_or_else(|refusal| panic!("{refusal:?} in\n{text}"))
    };
    let count = |admitted: &Admitted| {
        let module = admitted.module();
        let instructions = module.instructions().iter();
        instructions
            .filter(|instruction| {
                let named = module.operands(instruction).get(1);
                instruction.op() == Op::DECORATE
                    && named.map(|operand| module.value(operand))
                        == Some(Value::Word(Decoration::NO_CONTRACTION.0))
            })
            .count()
    };
    for (op, kept) in [
        ("OpSDiv %int %ix %iy", 0),
        ("OpUMod %uint %x %y", 0),
        ("OpUDiv %uint %x %u3", 1),
        ("OpFMul %float %fx %fx", 1),
    ] {
        assert_eq!(count(&decorated(op)), 1, "{op}");
        let guarded = decorated(op).guarded().expect("guarded");
        assert_eq!(count(guarded.admitted()), kept, "{op}");
    }
}

/// `held` with `from` in it made `to`, before `op`.
fn forged(held: &str, (from, to): (&str, &str), op: &str) -> String {
    assert_eq!(held.matches(from).count(), 1, "{from} in\n{held}");
    format!("{}\n%r = {op}", held.replace(from, to))
}

#[test]
fn the_check_believes_an_operand_held_and_nothing_less() {
    let (divided, shifted) = ("OpUDiv %uint %x %by", "OpShiftLeftLogical %uint %x %by");
    let (by_sign, field) = (
        "OpSDiv %int %ix %by",
        "OpBitFieldUExtract %uint %x %at %many",
    );
    let (made, signed) = ("OpConvertFToU %uint %h", "OpConvertFToS %int %h");
    let packed = "OpExtInst %uint %glsl PackSnorm2x16 %h";
    let cases = [
        forged(DIVISOR, ("%y %u0", "%x %u0"), divided),
        forged(DIVISOR, ("%y %u0", "%y %u1"), divided),
        forged(DIVISOR, ("%z %u1 %y", "%z %u0 %y"), divided),
        forged(DIVISOR, ("%z %u1 %y", "%z %y %u1"), divided),
        forged(DIVISOR, ("OpIEqual", "OpINotEqual"), divided),
        forged(SIGNED_DIVISOR, ("%z %o", "%z %z"), by_sign),
        forged(SIGNED_DIVISOR, ("OpLogicalOr", "OpLogicalAnd"), by_sign),
        forged(SIGNED_DIVISOR, ("%ix %least", "%iy %least"), by_sign),
        forged(SIGNED_DIVISOR, ("%iy %minus", "%iy %i3"), by_sign),
        // Its negatives are open whatever it divides by.
        format!("{SIGNED_DIVISOR}\n%r = OpSRem %int %ix %by"),
        format!("{SIGNED_DIVISOR}\n%r = OpSMod %int %ix %by"),
        forged(SHIFT, ("%y %u32", "%y %u33"), shifted),
        forged(SHIFT, ("%y %u32", "%x %u32"), shifted),
        forged(SHIFT, ("OpULessThan", "OpSLessThan"), shifted),
        forged(SHIFT, ("%w %y %u0", "%w %u0 %y"), shifted),
        "%m = OpBitwiseAnd %uint %y %u32\n%r = OpShiftLeftLogical %uint %x %m".into(),
        "%m = OpBitwiseOr %uint %y %u31\n%r = OpShiftLeftLogical %uint %x %m".into(),
        forged(SPAN, ("%y %u32", "%y %u33"), field),
        forged(SPAN, ("%u32 %at", "%u32 %y"), field),
        forged(SPAN, ("%u32 %at", "%u33 %at"), field),
        forged(SPAN, ("%x %room\n%few", "%x %u32\n%few"), field),
        forged(SPAN, ("%w %few %u0", "%fits %few %u0"), field),
        forged(HELD, ("%fx %f2p32", "%x_ %f2p32"), made).replace("%x_", "%f0"),
        forged(HELD, ("OpLogicalAnd", "OpLogicalOr"), made),
        forged(HELD, ("OpFOrdLessThan", "OpFUnordLessThan"), made),
        forged(HELD, ("%fx %f0\n%below", "%fx %fminus\n%below"), made),
        forged(HELD, ("%w %fx %f0", "%w %fx %fminus"), made),
        // Held to what one integer holds and another does not.
        format!("{HELD}\n%r = {signed}"),
        format!("{SIGNED_HELD}\n%r = {made}"),
        "%h = OpExtInst %float %glsl NClamp %fx %f0 %f2p32\n%r = OpConvertFToU %uint %h".into(),
        "%h = OpExtInst %float %glsl NClamp %fx %fminus %f0\n%r = OpConvertFToU %uint %h".into(),
        "%h = OpExtInst %float %glsl NClamp %fx %under %f0\n%r = OpConvertFToU %uint %h".into(),
        // One of no number stays so.
        "%h = OpExtInst %float %glsl FClamp %fx %f0 %under\n%r = OpConvertFToU %uint %h".into(),
        forged(NUMBERS, ("OpFOrdNotEqual", "OpFUnordNotEqual"), packed),
        forged(NUMBERS, ("%fv %noughts\n", "%ends %noughts\n"), packed),
        forged(NUMBERS, ("%fv %noughts\n", "%fv %ends\n"), packed),
        forged(NUMBERS, ("%n %fv %noughts", "%n %fv %unsaid"), packed),
        forged(NUMBERS, ("%n %fv %noughts", "%n %noughts %fv"), packed),
    ];
    for body in sampled(cases) {
        assert!(Guarded::new(admitted(&body)).is_none(), "believed:\n{body}");
        guarded(&body);
    }
}

/// A module of `version` asking the size of an image at the level `by`, made in
/// `body` from the word `%l` of its push constants.
fn sizing((body, by): (&str, &str), version: Version) -> String {
    let listed = if version.minor >= 4 {
        "%pc %tex %other"
    } else {
        ""
    };
    format!(
        r#"OpCapability Shader
OpCapability ImageQuery
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" {listed}
OpExecutionMode %main LocalSize 1 1 1
OpDecorate %push Block
OpMemberDecorate %push 0 Offset 0
OpDecorate %tex DescriptorSet 0
OpDecorate %tex Binding 0
OpDecorate %other DescriptorSet 0
OpDecorate %other Binding 1
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%uint = OpTypeInt 32 0
%float = OpTypeFloat 32
%v2uint = OpTypeVector %uint 2
%u0 = OpConstant %uint 0
%u1 = OpConstant %uint 1
%image = OpTypeImage %float 2D 0 0 0 1 Unknown
%tex_ptr = OpTypePointer UniformConstant %image
%push = OpTypeStruct %uint
%pc_ptr = OpTypePointer PushConstant %push
%pc_uint = OpTypePointer PushConstant %uint
%pc = OpVariable %pc_ptr PushConstant
%tex = OpVariable %tex_ptr UniformConstant
%other = OpVariable %tex_ptr UniformConstant
%main = OpFunction %void None %fn
%entry = OpLabel
%lp = OpAccessChain %pc_uint %pc %u0
%l = OpLoad %uint %lp
%im = OpLoad %image %tex
%im_other = OpLoad %image %other
{body}
%size = OpImageQuerySizeLod %v2uint %im {by}
OpReturn
OpFunctionEnd
"#
    )
}

/// A level held to one the image has.
const HAD: &str = "%n = OpImageQueryLevels %uint %im
%w = OpULessThan %bool %l %n
%by = OpSelect %uint %w %l %u0";

#[test]
fn a_size_is_asked_only_at_a_level_the_image_has() {
    let count = |admitted: &Admitted, op: Op| {
        let instructions = admitted.module().instructions().iter();
        instructions.filter(|made| made.op() == op).count()
    };
    for version in [Version { major: 1, minor: 3 }, Version::NEWEST] {
        let admitted = |of: (&str, &str)| {
            let text = sizing(of, version);
            admit_folded(&text, version).unwrap_or_else(|refusal| panic!("{refusal:?} in\n{text}"))
        };
        for of in [("", "%u0"), (HAD, "%by")] {
            let source = admitted(of);
            let bytes = source.module().bytes().to_vec();
            let guarded = source.guarded().expect("guarded");
            assert_eq!(guarded.admitted().module().bytes(), bytes, "{of:?}");
        }
        let forged = |from: &str, to: &str| {
            assert_eq!(HAD.matches(from).count(), 1, "{from}");
            HAD.replace(from, to)
        };
        for (body, by) in sampled([
            (String::new(), "%l"),
            (String::new(), "%u1"),
            (forged("%uint %im", "%uint %im_other"), "%by"),
            (forged("%l %n", "%n %l"), "%by"),
            (forged("OpULessThan", "OpSLessThan"), "%by"),
            (forged("%w %l %u0", "%w %l %u1"), "%by"),
            (forged("%w %l %u0", "%w %u0 %l"), "%by"),
        ]) {
            let of = (body.as_str(), by);
            assert!(Guarded::new(admitted(of)).is_none(), "{by} of\n{body}");
            let guarded = admitted(of).guarded().expect("guarded");
            for (op, more) in [(Op::IMAGE_QUERY_LEVELS, 1), (Op::SELECT, 2)] {
                let had = count(&admitted(of), op);
                assert_eq!(count(guarded.admitted(), op), had + more, "{by} of\n{body}");
            }
        }
    }
}

/// A gather of an image moved by the offset `by`, made in `body` from the
/// words `%ox` and `%oy` of the push constants.
fn gathering(body: &str, by: &str) -> String {
    format!(
        r#"OpCapability Shader
OpCapability ImageGatherExtended
OpMemoryModel Logical GLSL450
OpEntryPoint Fragment %main "main" %pc %tex %out
OpExecutionMode %main OriginUpperLeft
OpDecorate %push Block
OpMemberDecorate %push 0 Offset 0
OpDecorate %tex DescriptorSet 0
OpDecorate %tex Binding 0
OpDecorate %out Location 0
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%v2bool = OpTypeVector %bool 2
%uint = OpTypeInt 32 0
%int = OpTypeInt 32 1
%float = OpTypeFloat 32
%v2int = OpTypeVector %int 2
%v2float = OpTypeVector %float 2
%v4float = OpTypeVector %float 4
%c0 = OpConstant %uint 0
%half = OpConstant %float 0.5
%middle = OpConstantComposite %v2float %half %half
%m9 = OpConstant %int -9
%m8 = OpConstant %int -8
%p7 = OpConstant %int 7
%p8 = OpConstant %int 8
%least = OpConstantComposite %v2int %m8 %m8
%under = OpConstantComposite %v2int %m8 %m9
%most = OpConstantComposite %v2int %p7 %p7
%over = OpConstantComposite %v2int %p7 %p8
%nothing = OpConstantNull %v4float
%image = OpTypeImage %float 2D 0 0 0 1 Unknown
%sampled = OpTypeSampledImage %image
%tex_ptr = OpTypePointer UniformConstant %sampled
%push = OpTypeStruct %v2int
%pc_ptr = OpTypePointer PushConstant %push
%pc_v2int = OpTypePointer PushConstant %v2int
%out_ptr = OpTypePointer Output %v4float
%pc = OpVariable %pc_ptr PushConstant
%tex = OpVariable %tex_ptr UniformConstant
%out = OpVariable %out_ptr Output
%main = OpFunction %void None %fn
%entry = OpLabel
OpStore %out %nothing
%op = OpAccessChain %pc_v2int %pc %c0
%o = OpLoad %v2int %op
{body}
%t = OpLoad %sampled %tex
%g = OpImageGather %v4float %t %middle %c0 Offset {by}
OpStore %out %g
OpReturn
OpFunctionEnd
"#
    )
}

/// An offset held to those every device takes.
const NEAREST: &str = "%below = OpSLessThan %v2bool %o %least
%raised = OpSelect %v2int %below %least %o
%above = OpSGreaterThan %v2bool %raised %most
%by = OpSelect %v2int %above %most %raised";

#[test]
fn a_gather_is_moved_only_as_far_as_every_device_moves_one() {
    let admitted = |body: &str, by: &str| {
        let text = gathering(body, by);
        admit_folded(&text, Version::NEWEST)
            .unwrap_or_else(|refusal| panic!("{refusal:?} in\n{text}"))
    };
    for (body, by) in [("", "%least"), ("", "%most"), (NEAREST, "%by")] {
        let source = admitted(body, by);
        let bytes = source.module().bytes().to_vec();
        let guarded = source.guarded().expect("guarded");
        assert_eq!(guarded.admitted().module().bytes(), bytes, "{by}");
    }
    let forged = |from: &str, to: &str| {
        assert_eq!(NEAREST.matches(from).count(), 1, "{from}");
        NEAREST.replace(from, to)
    };
    for (body, by) in sampled([
        (String::new(), "%o"),
        (String::new(), "%under"),
        (String::new(), "%over"),
        (forged("%o %least\n", "%o %under\n"), "%by"),
        (forged("%below %least %o", "%below %under %o"), "%by"),
        (forged("%raised %most\n", "%raised %over\n"), "%by"),
        (
            forged("%above %most %raised", "%above %over %raised"),
            "%by",
        ),
        (forged("%above %most %raised", "%above %most %o"), "%by"),
        (
            forged(
                "OpSGreaterThan %v2bool %raised",
                "OpSGreaterThan %v2bool %o",
            ),
            "%by",
        ),
        (forged("OpSLessThan", "OpULessThan"), "%by"),
    ]) {
        assert!(
            Guarded::new(admitted(&body, by)).is_none(),
            "{by} of\n{body}"
        );
        let guarded = admitted(&body, by).guarded().expect("guarded");
        let module = guarded.admitted().module();
        let selects = module.instructions().iter();
        let selects = selects.filter(|made| made.op() == Op::SELECT).count();
        assert_eq!(selects, 2 + body.matches("OpSelect").count());
    }
}
