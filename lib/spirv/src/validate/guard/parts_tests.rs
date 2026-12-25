//! What the pass makes of a float split in two, and what the check believes of
//! one: `lib/gpu`'s tests run each at its edges.

use alloc::format;
use alloc::string::String;

use super::super::tests::sampled;
use super::super::Guarded;
use crate::assemble::admit_folded;
use crate::{Admitted, GlslStd450, Op, Value, Version};

/// A module splitting `%x`, a word of its push constants, in `body`, with a
/// local integer, a local float, a list of each, and a word `%i`.
fn splitting(body: &str) -> String {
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
%both = OpTypeStruct %float %int
%u0 = OpConstant %uint 0
%u1 = OpConstant %uint 1
%u4 = OpConstant %uint 4
%f0 = OpConstant %float 0.0
%f1 = OpConstant %float 1.0
%most = OpConstant %float 0x7f7fffff
%past = OpConstant %float 0x7f800000
%ints = OpTypeArray %int %u4
%floats = OpTypeArray %float %u4
%push = OpTypeStruct %float %uint
%pc_ptr = OpTypePointer PushConstant %push
%pc_float = OpTypePointer PushConstant %float
%pc_uint = OpTypePointer PushConstant %uint
%fn_int = OpTypePointer Function %int
%fn_float = OpTypePointer Function %float
%fn_ints = OpTypePointer Function %ints
%fn_floats = OpTypePointer Function %floats
%pc = OpVariable %pc_ptr PushConstant
%main = OpFunction %void None %fn
%entry = OpLabel
%whole = OpVariable %fn_int Function
%part = OpVariable %fn_float Function
%some_ints = OpVariable %fn_ints Function
%some_floats = OpVariable %fn_floats Function
%xp = OpAccessChain %pc_float %pc %u0
%x = OpLoad %float %xp
%ip = OpAccessChain %pc_uint %pc %u1
%i = OpLoad %uint %ip
{body}
OpReturn
OpFunctionEnd
"#
    )
}

fn admitted(body: &str) -> Admitted {
    let text = splitting(body);
    admit_folded(&text, Version::NEWEST).unwrap_or_else(|refusal| panic!("{refusal:?} in\n{text}"))
}

/// How many of `inst` and of `op` the guarded form of `body`'s module holds.
fn holds(body: &str, inst: GlslStd450, op: Op) -> (usize, usize) {
    let guarded = admitted(body)
        .guarded()
        .unwrap_or_else(|error| panic!("{error:?} guarding\n{body}"));
    let module = guarded.admitted().module();
    let instructions = module.instructions().iter();
    let extended = instructions.clone().filter(|instruction| {
        instruction.op() == Op::EXT_INST
            && module.operands(instruction).get(3).map(|o| module.value(o))
                == Some(Value::Word(inst.0))
    });
    let named = instructions.filter(|instruction| instruction.op() == op);
    (extended.count(), named.count())
}

/// Places in the lists, wherever `%i` says.
const PLACES: &str = "%an_int = OpAccessChain %fn_int %some_ints %i
%a_float = OpAccessChain %fn_float %some_floats %i";

/// A float whose exponent is held to one it has.
const HELD: &str = "%size = OpExtInst %float %glsl FAbs %x
%within = OpFOrdLessThan %bool %size %past
%h = OpSelect %float %within %x %f0";

#[test]
fn an_exponent_is_taken_only_of_a_float_that_has_one() {
    for (body, stores) in [
        ("%r = OpExtInst %float %glsl Frexp %x %whole", 1),
        ("%r = OpExtInst %both %glsl FrexpStruct %x", 0),
    ] {
        assert!(Guarded::new(admitted(body)).is_none(), "{body} is open");
        let found = holds(body, GlslStd450::FREXP_STRUCT, Op::STORE);
        assert_eq!(found, (1, stores), "{body}");
        assert_eq!(holds(body, GlslStd450::FREXP, Op::SELECT).0, 0, "{body}");
    }
}

/// A whole number through an index past its list is not stored, and one
/// through a plain pointer is left as it was asked for.
#[test]
fn a_part_through_an_index_is_stored_only_within_its_list() {
    for (inst, to, split) in [
        ("Modf", "%a_float", GlslStd450::MODF_STRUCT),
        ("Frexp", "%an_int", GlslStd450::FREXP_STRUCT),
    ] {
        let past = format!("{PLACES}\n%r = OpExtInst %float %glsl {inst} %x {to}");
        assert_eq!(
            holds(&past, split, Op::BRANCH_CONDITIONAL),
            (1, 1),
            "{inst}"
        );
    }
    let plain = "%r = OpExtInst %float %glsl Modf %x %part";
    assert_eq!(
        holds(plain, GlslStd450::MODF, Op::BRANCH_CONDITIONAL),
        (1, 0)
    );
}

#[test]
fn a_float_seen_to_have_an_exponent_is_split_as_it_stands() {
    for op in [
        "OpExtInst %float %glsl Frexp %h %whole",
        "OpExtInst %both %glsl FrexpStruct %h",
    ] {
        let source = admitted(&format!("{HELD}\n%r = {op}"));
        let bytes = source.module().bytes().to_vec();
        let guarded = source.guarded().expect("guarded");
        assert_eq!(guarded.admitted().module().bytes(), bytes, "{op}");
    }
}

#[test]
fn the_check_believes_a_float_held_and_nothing_less() {
    let honest = format!("{HELD}\n%r = OpExtInst %both %glsl FrexpStruct %h");
    assert!(Guarded::new(admitted(&honest)).is_some());
    for (from, to) in sampled([
        ("FAbs", "Floor"),
        (
            "%size = OpExtInst %float %glsl FAbs %x",
            "%size = OpExtInst %float %glsl FAbs %f1",
        ),
        ("OpFOrdLessThan", "OpFUnordLessThan"),
        ("OpFOrdLessThan", "OpFOrdLessThanEqual"),
        ("%size %past", "%size %most"),
        ("%size %past", "%past %size"),
        ("%within %x %f0", "%within %f0 %x"),
        ("%within %x %f0", "%within %x %f1"),
    ]) {
        assert_eq!(honest.matches(from).count(), 1, "{from}");
        let forged = honest.replace(from, to);
        assert!(
            Guarded::new(admitted(&forged)).is_none(),
            "{to} is believed"
        );
        admitted(&forged).guarded().expect("guarded");
    }
}
