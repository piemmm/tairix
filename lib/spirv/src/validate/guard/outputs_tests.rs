//! What a stage's outputs start at: each stored before anything else its entry
//! point does, and none believed started that is not.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::super::Guarded;
use super::names;
use crate::assemble::admit_folded;
use crate::{Admitted, Op, Version};

/// A vertex stage beginning with `start`: a block of built-ins a front end
/// declares, naming its position alone, a colour and a second it lists and
/// never names.
fn vertex(start: &str) -> String {
    format!(
        r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint Vertex %main "main" %pv %colour %unnamed
OpDecorate %per_vertex Block
OpMemberDecorate %per_vertex 0 BuiltIn Position
OpMemberDecorate %per_vertex 1 BuiltIn PointSize
OpMemberDecorate %per_vertex 2 BuiltIn ClipDistance
OpMemberDecorate %per_vertex 3 BuiltIn CullDistance
OpDecorate %colour Location 0
OpDecorate %unnamed Location 1
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%int = OpTypeInt 32 1
%uint = OpTypeInt 32 0
%float = OpTypeFloat 32
%v4float = OpTypeVector %float 4
%u1 = OpConstant %uint 1
%i0 = OpConstant %int 0
%i1 = OpConstant %int 1
%f0 = OpConstant %float 0.0
%f1 = OpConstant %float 1.0
%yes = OpConstantTrue %bool
%no_colour = OpConstantNull %v4float
%white = OpConstantComposite %v4float %f1 %f1 %f1 %f1
%distances = OpTypeArray %float %u1
%per_vertex = OpTypeStruct %v4float %float %distances %distances
%out_block = OpTypePointer Output %per_vertex
%out_v4 = OpTypePointer Output %v4float
%out_float = OpTypePointer Output %float
%pv = OpVariable %out_block Output
%colour = OpVariable %out_v4 Output
%unnamed = OpVariable %out_v4 Output
%main = OpFunction %void None %fn
%entry = OpLabel
{start}
OpSelectionMerge %drawn None
OpBranchConditional %yes %draw %drawn
%draw = OpLabel
%position = OpAccessChain %out_v4 %pv %i0
OpStore %position %white
%red = OpAccessChain %out_float %colour %i0
OpStore %red %f1
OpBranch %drawn
%drawn = OpLabel
OpReturn
OpFunctionEnd
"#
    )
}

const STARTS: [&str; 4] = [
    "%sp = OpAccessChain %out_v4 %pv %i0\nOpStore %sp %no_colour",
    "%ss = OpAccessChain %out_float %pv %i1\nOpStore %ss %f1",
    "OpStore %colour %no_colour",
    "OpStore %unnamed %no_colour",
];

fn admitted(text: &str) -> Admitted {
    admit_folded(text, Version::NEWEST).unwrap_or_else(|refusal| panic!("{refusal:?} in\n{text}"))
}

/// What `module`'s entry point stores before it does anything else.
fn starts(module: &Admitted) -> Vec<(Op, Option<u32>)> {
    let source = module.module();
    let body = source.instructions().iter();
    let body = body.skip_while(|instruction| instruction.op() != Op::FUNCTION);
    let mut stores = Vec::new();
    for instruction in body.skip(2) {
        match instruction.op() {
            Op::ACCESS_CHAIN | Op::VARIABLE => {}
            Op::STORE => {
                let id = |n| super::operand_id(source, instruction, n).expect("an id");
                let (variable, member) = names(module, id(0)).expect("an output");
                let value = source.definition(id(1)).expect("a value").op();
                assert!(source.definition(variable).is_some());
                stores.push((value, member));
            }
            _ => break,
        }
    }
    stores
}

#[test]
fn every_output_is_started_before_anything_else() {
    let text = vertex("");
    assert!(Guarded::new(admitted(&text)).is_none());
    for version in [Version { major: 1, minor: 3 }, Version::NEWEST] {
        let source = admit_folded(&text, version).expect("admitted");
        let guarded = source.guarded().expect("guarded");
        // Its position and size, never the distances it only declares, and
        // both its colours.
        let mut stored = starts(guarded.admitted());
        stored.sort_unstable_by_key(|&(op, member)| (member, op.0));
        assert_eq!(
            stored,
            [
                (Op::CONSTANT_NULL, None),
                (Op::CONSTANT_NULL, None),
                (Op::CONSTANT_NULL, Some(0)),
                (Op::CONSTANT, Some(1)),
            ]
        );
    }
}

#[test]
fn outputs_started_already_are_left_as_they_are() {
    let source = admitted(&vertex(&STARTS.join("\n")));
    let bytes = source.module().bytes().to_vec();
    let guarded = source.guarded().expect("guarded");
    assert_eq!(guarded.admitted().module().bytes(), bytes);
}

#[test]
fn the_check_believes_an_output_started_and_nothing_less() {
    let without = |left: usize| {
        let kept = STARTS.iter().enumerate();
        let kept = kept.filter(|&(at, _)| at != left).map(|(_, start)| *start);
        kept.collect::<Vec<_>>().join("\n")
    };
    for (at, start) in STARTS.iter().enumerate() {
        assert!(
            Guarded::new(admitted(&vertex(&without(at)))).is_none(),
            "{start} left out"
        );
    }
    for (at, start, forged) in [
        (0, "%no_colour", "%white"),
        (1, "%f1", "%f0"),
        (2, "%no_colour", "%white"),
        // Begun, one past what is only read is not started before it.
        (2, "OpStore", "%seen = OpLoad %v4float %colour\nOpStore"),
    ] {
        let forged = STARTS[at].replace(start, forged);
        let start = format!("{}\n{forged}", without(at));
        assert!(
            Guarded::new(admitted(&vertex(&start))).is_none(),
            "{forged} believed"
        );
    }
}

/// One function two entry points name starts only what both list.
#[test]
fn a_function_two_entry_points_name_starts_what_each_lists() {
    let text = vertex("").replace(
        "OpDecorate %per_vertex Block",
        "OpEntryPoint Vertex %main \"other\" %pv %colour\nOpDecorate %per_vertex Block",
    );
    let guarded = admitted(&text).guarded().expect("guarded");
    assert_eq!(starts(guarded.admitted()).len(), 3);
}
