use alloc::format;
use alloc::string::String;
use core::fmt::Write;

use tairix_spirv::assemble::admit;
use tairix_spirv::Stage;

use tairix_shaderir::Fault;

use super::lower;
use crate::software::shader::ir::{Inst, Program, Term};

/// The program the entry point `name` of `text` lowers to: a compute
/// entry point's in its own workgroups, any other's one invocation apiece.
fn lowered(text: &str, name: &str) -> Result<Program, Fault> {
    let admitted = admit(text).unwrap_or_else(|refusal| panic!("{refusal:?} in\n{text}"));
    let index = admitted
        .entry_points()
        .iter()
        .position(|e| e.name() == name)
        .expect("the entry point");
    let entry = &admitted.entry_points()[index];
    let specialized = admitted.specialize(&[]).expect("no constants to set");
    let size = if entry.stage() == Stage::Compute {
        specialized.workgroup_size(index).expect("a size")
    } else {
        [1, 1, 1]
    };
    lower(&admitted, entry, &specialized, size)
}

/// A compute shader `main` whose types and constants are `decls` and whose
/// entry block's body is `body`.
fn compute(decls: &str, body: &str) -> String {
    format!(
        r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main"
OpExecutionMode %main LocalSize 1 1 1
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%uint = OpTypeInt 32 0
%zero = OpConstant %uint 0
%one = OpConstant %uint 1
{decls}
%main = OpFunction %void None %fn
%entry = OpLabel
{body}
OpFunctionEnd
"#
    )
}

#[test]
fn a_lowered_program_holds_no_room_past_its_entries() {
    // Enough of every kind of entry that a table grown by doubling would
    // hold room past its last.
    let mut decls = String::new();
    let mut body = String::from("%s0 = OpCompositeExtract %uint %id 0\n");
    for k in 0..37 {
        let _ = writeln!(decls, "%c{k} = OpConstant %uint {}", k + 2);
        let _ = writeln!(body, "%s{} = OpIAdd %uint %s{k} %c{k}", k + 1);
    }
    body.push_str("%result = OpCopyObject %uint %s37");
    let program = lowered(&over_ids(&decls, &body), "main").expect("lowered");
    let tables = [
        (
            "instructions",
            program.insts.len(),
            program.insts.capacity(),
        ),
        ("blocks", program.blocks.len(), program.blocks.capacity()),
        ("edges", program.edges.len(), program.edges.capacity()),
        ("moves", program.moves.len(), program.moves.capacity()),
        ("cases", program.cases.len(), program.cases.capacity()),
        ("steps", program.steps.len(), program.steps.capacity()),
        ("images", program.images.len(), program.images.capacity()),
        ("plans", program.plans.len(), program.plans.capacity()),
        ("scalars", program.scalars.len(), program.scalars.capacity()),
        (
            "bindings",
            program.bindings.len(),
            program.bindings.capacity(),
        ),
        ("given", program.given.len(), program.given.capacity()),
        (
            "constants",
            program.constants.len(),
            program.constants.capacity(),
        ),
    ];
    assert!(program.insts.len() > 37, "each addition lowered");
    for (table, len, capacity) in tables {
        assert_eq!(len, capacity, "the program's {table}");
    }
}

/// A compute shader reading its invocation's id, a vector of three words
/// per lane, as `body` says, its declarations beside `decls`.
fn over_ids(decls: &str, body: &str) -> String {
    format!(
        r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %gid %buf
OpExecutionMode %main LocalSize 64 1 1
OpDecorate %gid BuiltIn GlobalInvocationId
OpDecorate %buf DescriptorSet 0
OpDecorate %buf Binding 0
OpDecorate %block Block
OpMemberDecorate %block 0 Offset 0
OpDecorate %words ArrayStride 4
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%v2uint = OpTypeVector %uint 2
%v3uint = OpTypeVector %uint 3
%v4uint = OpTypeVector %uint 4
%zero = OpConstant %uint 0
%one = OpConstant %uint 1
%words = OpTypeRuntimeArray %uint
%block = OpTypeStruct %words
%block_ptr = OpTypePointer StorageBuffer %block
%word_ptr = OpTypePointer StorageBuffer %uint
%gid_ptr = OpTypePointer Input %v3uint
%gid = OpVariable %gid_ptr Input
%buf = OpVariable %block_ptr StorageBuffer
{decls}
%main = OpFunction %void None %fn
%entry = OpLabel
%id = OpLoad %v3uint %gid
{body}
%at = OpAccessChain %word_ptr %buf %zero %zero
OpStore %at %result
OpReturn
OpFunctionEnd
"#
    )
}

/// The words each copy `program` keeps moves, in order.
fn copies(program: &Program) -> alloc::vec::Vec<u32> {
    program
        .insts
        .iter()
        .filter_map(|inst| match inst {
            Inst::Copy { words, .. } => Some(*words),
            _ => None,
        })
        .collect()
}

/// `%{name}`, the sum of every component of the vector `%{of}`.
fn summed(name: &str, of: &str) -> String {
    let mut text = String::new();
    for k in 0..4 {
        let _ = writeln!(text, "%{name}_{k} = OpCompositeExtract %uint %{of} {k}");
    }
    let _ = writeln!(text, "%{name}_a = OpIAdd %uint %{name}_0 %{name}_1");
    let _ = writeln!(text, "%{name}_b = OpIAdd %uint %{name}_2 %{name}_3");
    let _ = writeln!(text, "%{name} = OpIAdd %uint %{name}_a %{name}_b");
    text
}

#[test]
fn an_insertion_into_a_value_it_outlives_takes_its_place() {
    let made = "%a = OpCompositeExtract %uint %id 0\n%b = OpCompositeExtract %uint %id 1\n%v0 = OpCompositeConstruct %v4uint %a %a %b %b\n";
    let inserted = "%v1 = OpCompositeInsert %v4uint %b %v0 0\n%v2 = OpCompositeInsert %v4uint %a %v1 1\n%v3 = OpCompositeInsert %v4uint %b %v2 2\n%v4 = OpCompositeInsert %v4uint %a %v3 3\n";
    let (first, last) = (summed("first", "v0"), summed("last", "v4"));
    let chain = format!("{made}{first}{inserted}{last}%result = OpIAdd %uint %first %last");
    let program = lowered(&over_ids("", &chain), "main").expect("lowered");
    // The first value's parts, the second read after the first as a run,
    // then each insertion's own word.
    assert_eq!(copies(&program), [1, 2, 1, 1, 1, 1, 1]);
    let kept_too = format!("{made}{inserted}{first}{last}%result = OpIAdd %uint %first %last");
    let program = lowered(&over_ids("", &kept_too), "main").expect("lowered");
    assert_eq!(
        copies(&program).iter().filter(|&&words| words == 4).count(),
        1,
        "a value still read is copied before it is changed"
    );
}

#[test]
fn a_cycle_of_phi_copies_is_broken_through_the_scratch_planes() {
    let body = "OpBranch %head
%head = OpLabel
%a = OpPhi %uint %one %entry %b %latch
%b = OpPhi %uint %zero %entry %a %latch
%more = OpULessThan %bool %a %b
OpLoopMerge %done %latch None
OpBranchConditional %more %latch %done
%latch = OpLabel
OpBranch %head
%done = OpLabel
OpReturn";
    let program = lowered(&compute("", body), "main").expect("lowered");
    let back = program
        .blocks
        .iter()
        .find_map(|block| match block.term {
            Term::Branch(edge) => program
                .edges
                .get(edge as usize)
                .filter(|edge| edge.copies.1 - edge.copies.0 == 3),
            _ => None,
        })
        .expect("the back edge, its swap sequenced");
    let swap = &program.moves[back.copies.0 as usize..back.copies.1 as usize];
    let scratch = swap[0].to;
    assert!(
        !scratch.is_uniform() && scratch.slot() >= program.varying_words - 1,
        "saved to the plane past every register: {swap:?}"
    );
    assert_eq!(swap[2].from, scratch, "and read back from it last");
}
