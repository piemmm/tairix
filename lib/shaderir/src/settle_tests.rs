use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use tairix_spirv::assemble::admit;
use tairix_spirv::SpecValue;

use crate::ir::{Cmp, Edge, Inst, Loop, Op2, Reg, Shader, Term};
use crate::lower::tests::{compute, insts};
use crate::settle::MAX_FOLLOWED;
use crate::{lower, Lanes};

/// Two Booleans and a word a pipeline gives, `%on`, `%off` and `%which`, and a storage
/// buffer's word at `%place`.
const GIVEN: &str = "%on = OpSpecConstantTrue %bool
%off = OpSpecConstantFalse %bool
%which = OpSpecConstant %uint 5
%two = OpConstant %uint 2
%five = OpConstant %uint 5
%v2bool = OpTypeVector %bool 2
%v4bool = OpTypeVector %bool 4
%both = OpSpecConstantComposite %v2bool %on %on
%block = OpTypeStruct %uint
%ptr_block = OpTypePointer StorageBuffer %block
%float = OpTypeFloat 32
%v4 = OpTypeVector %float 4
%f0 = OpConstant %float 0.0
%f1 = OpConstant %float 1.0
%fn0 = OpConstant %float -0.0
%ones = OpConstantComposite %v4 %f1 %f1 %f1 %f1
%noughts = OpConstantComposite %v4 %f0 %f0 %f0 %f0
%none = OpConstantComposite %v4 %fn0 %fn0 %fn0 %fn0
%some = OpConstantComposite %v4 %f1 %f0 %f0 %f1
%ptr_uint = OpTypePointer StorageBuffer %uint
%buffer = OpVariable %ptr_block StorageBuffer
%many = OpConstant %uint 65536
%row = OpTypeArray %uint %many
%blank = OpConstantNull %row";

/// `body`, `%word` a word no constant gives and `%truth` a Boolean made of it, lowered as
/// `values` specialize it.
fn settled(body: &str, values: &[SpecValue]) -> Shader {
    let body = format!(
        "%place = OpAccessChain %ptr_uint %buffer %zero
%word = OpLoad %uint %place
%truth = OpIEqual %bool %word %one
{body}"
    );
    let text = compute(GIVEN, &body)
        .replacen("\"main\"", "\"main\" %buffer", 1)
        .replacen(
            "OpMemoryModel",
            "OpExtension \"SPV_KHR_storage_buffer_storage_class\"\nOpMemoryModel",
            1,
        )
        .replacen(
            "%void = OpTypeVoid",
            "OpDecorate %on SpecId 0
OpDecorate %off SpecId 1
OpDecorate %which SpecId 2
OpDecorate %block Block
OpMemberDecorate %block 0 Offset 0
OpDecorate %buffer DescriptorSet 0
OpDecorate %buffer Binding 0
%void = OpTypeVoid",
            1,
        );
    let admitted = admit(&text).unwrap_or_else(|refusal| panic!("{refusal:?} in\n{text}"));
    let entry = &admitted.entry_points()[0];
    let specialized = admitted.specialize(values).expect("specialized");
    lower(&admitted, entry, &specialized, [1; 3], Lanes::OneWorkgroup).expect("lowered")
}

fn given(id: u32, bits: u64) -> SpecValue {
    SpecValue { id, bits }
}

/// A choice by `cond` of `%two` or `%five` for `%made`, stored.
fn chosen(cond: &str) -> String {
    format!(
        "OpSelectionMerge %m None
OpBranchConditional {cond} %a %b
%a = OpLabel
OpBranch %m
%b = OpLabel
OpBranch %m
%m = OpLabel
%made = OpPhi %uint %two %a %five %b
OpStore %place %made
OpReturn"
    )
}

/// The constant words the phis of `shader` are given, by the edges into them, and by the
/// copies of those whose way is the only one.
fn carried(shader: &Shader) -> Vec<u32> {
    let edges = shader.blocks.iter().flat_map(|block| block.term.edges());
    let carried = edges
        .flat_map(|edge: &Edge| &edge.copies)
        .map(|copy| copy.from);
    let copied = insts(shader).filter_map(|inst| match *inst {
        Inst::Copy { src, .. } => Some(src),
        _ => None,
    });
    carried
        .chain(copied)
        .map(|from| {
            assert!(from.is_constant());
            shader.constants[from.slot() as usize]
        })
        .collect()
}

fn chooses(shader: &Shader) -> bool {
    shader
        .blocks
        .iter()
        .any(|block| matches!(block.term, Term::Conditional { .. } | Term::Switch { .. }))
}

#[test]
fn a_way_a_constant_chooses_is_the_only_one_left() {
    for (body, made) in [
        (chosen("%on"), 2),
        (chosen("%off"), 5),
        (format!("%n = OpLogicalNot %bool %on\n{}", chosen("%n")), 5),
        (
            format!("%n = OpLogicalAnd %bool %truth %off\n{}", chosen("%n")),
            5,
        ),
        (
            format!("%n = OpLogicalOr %bool %on %truth\n{}", chosen("%n")),
            2,
        ),
        (
            format!("%n = OpLogicalEqual %bool %on %off\n{}", chosen("%n")),
            5,
        ),
        (
            format!("%n = OpLogicalNotEqual %bool %on %off\n{}", chosen("%n")),
            2,
        ),
        (
            format!("%n = OpIEqual %bool %which %five\n{}", chosen("%n")),
            2,
        ),
        (
            format!("%n = OpUGreaterThan %bool %two %which\n{}", chosen("%n")),
            5,
        ),
    ] {
        let shader = settled(&body, &[]);
        assert!(!chooses(&shader), "{body}");
        assert_eq!(shader.blocks.len(), 1, "{body}");
        assert_eq!(carried(&shader), [made], "{body}");
    }
    // What a pipeline gives decides it, not what the module would have had.
    assert_eq!(carried(&settled(&chosen("%on"), &[given(0, 0)])), [5]);
    assert_eq!(carried(&settled(&chosen("%off"), &[given(1, 1)])), [2]);
}

#[test]
fn a_way_no_constant_chooses_is_left() {
    for body in [
        chosen("%truth"),
        format!("%n = OpLogicalNot %bool %truth\n{}", chosen("%n")),
        format!("%n = OpLogicalAnd %bool %truth %on\n{}", chosen("%n")),
        format!("%n = OpLogicalOr %bool %off %truth\n{}", chosen("%n")),
    ] {
        let shader = settled(&body, &[]);
        assert!(chooses(&shader), "{body}");
        assert_eq!(carried(&shader).len(), 2, "{body}");
    }
}

/// A word of a composite written over is what was written, not what the whole held.
#[test]
fn a_word_written_over_is_not_known_by_what_it_held() {
    let over = |at: u32| {
        format!(
            "%mixed = OpCompositeInsert %v2bool %truth %both 0
%n = OpCompositeExtract %bool %mixed {at}
{}",
            chosen("%n")
        )
    };
    assert!(chooses(&settled(&over(0), &[])));
    assert!(!chooses(&settled(&over(1), &[])));
}

#[test]
fn only_so_many_words_are_followed() {
    let mut rows = String::new();
    for k in 0..MAX_FOLLOWED / 65536 {
        let _ = writeln!(rows, "%row{k} = OpCompositeInsert %row %two %blank 0");
    }
    let (not, way) = ("%not = OpLogicalNot %bool %off\n", chosen("%not"));
    let near = settled(&format!("{not}{rows}{way}"), &[]);
    assert!(!chooses(&near));
    assert_eq!(carried(&near).last(), Some(&2));
    let far = settled(&format!("{rows}{not}{way}"), &[]);
    assert!(chooses(&far));
}

#[test]
fn a_value_a_constant_chooses_is_a_copy() {
    let of = |cond: &str| {
        let body =
            format!("%made = OpSelect %uint {cond} %word %two\nOpStore %place %made\nOpReturn");
        settled(&body, &[])
    };
    let selects = |shader: &Shader| insts(shader).any(|inst| matches!(inst, Inst::Select { .. }));
    assert!(selects(&of("%truth")));
    for (cond, constant) in [("%on", false), ("%off", true)] {
        let shader = of(cond);
        assert!(!selects(&shader), "{cond}");
        let copied =
            |inst: &Inst| matches!(inst, Inst::Copy { src, .. } if src.is_constant() == constant);
        assert!(insts(&shader).any(copied), "{cond}");
    }
}

/// A vector's choice is taken a component at a time: each that is settled copied from its own
/// side, those beside one another alike together, and the rest still chosen.
#[test]
fn only_the_components_a_constant_chooses_are_copied() {
    let made = "%other = OpFAdd %v4 %of %of
%by = OpCompositeConstruct %v4bool %on %truth %off %off
%made = OpSelect %v4 %by %other %of";
    let shader = made_of(made);
    let (other, of) = insts(&shader)
        .find_map(|inst| match *inst {
            Inst::Map2 {
                op: Op2::FAdd,
                dst,
                a,
                ..
            } => Some((dst, a)),
            _ => None,
        })
        .expect("added");
    let chosen: Vec<_> = insts(&shader)
        .filter_map(|inst| match *inst {
            Inst::Select {
                dst,
                cond,
                a,
                b,
                words,
                ..
            } => Some((dst, cond, a, b, words)),
            _ => None,
        })
        .collect();
    let [(dst, cond, a, b, 1)] = chosen[..] else {
        panic!("{chosen:?}");
    };
    assert_eq!((a, b), (other.at(1), of.at(1)));
    let copied = |into: &dyn Fn(Reg) -> bool| {
        insts(&shader).find_map(|inst| match *inst {
            Inst::Copy { dst, src, words } if into(dst) => Some((src, words)),
            _ => None,
        })
    };
    let truth = copied(&|to| to == cond).map(|(src, _)| src.is_constant());
    assert_eq!(truth, Some(false), "the one no constant is");
    assert_eq!(copied(&|to| to.at(1) == dst), Some((other, 1)));
    assert_eq!(copied(&|to| to == dst.at(1)), Some((of.at(2), 2)));
}

/// A vector of four floats no constant gives, `%of`, and `%made` of it, stored in part.
fn made_of(made: &str) -> Shader {
    let body = format!(
        "%single = OpConvertUToF %float %word
%of = OpCompositeConstruct %v4 %single %single %single %single
{made}
%part = OpCompositeExtract %float %made 1
%whole = OpConvertFToU %uint %part
OpStore %place %whole
OpReturn"
    );
    settled(&body, &[])
}

/// The floating-point operations of `shader` of two operands, by how many components each is
/// of, and the words copied whole from what is no constant.
fn left(shader: &Shader) -> (Vec<(Op2, u32)>, u32) {
    let mut ops = Vec::new();
    let mut copied = 0;
    for inst in insts(shader) {
        match *inst {
            Inst::Map2 {
                op,
                num: crate::ir::Num::F32,
                count,
                ..
            } => ops.push((op, count)),
            Inst::Copy { src, words, .. } if !src.is_constant() => copied += words,
            _ => {}
        }
    }
    (ops, copied)
}

#[test]
fn what_a_constant_does_nothing_to_is_a_copy() {
    let plain = left(&made_of("%made = OpFMul %v4 %of %of"));
    assert_eq!(plain.0, [(Op2::FMul, 4)]);
    for made in [
        "%made = OpFMul %v4 %of %ones",
        "%made = OpFMul %v4 %ones %of",
        "%made = OpFDiv %v4 %of %ones",
        "%made = OpFAdd %v4 %of %noughts",
        "%made = OpFAdd %v4 %noughts %of",
        "%made = OpFAdd %v4 %of %none",
        "%made = OpFSub %v4 %of %noughts",
        // By what a constant was copied into, as a variable set to one is.
        "%held = OpSelect %v4 %on %ones %of
%made = OpFMul %v4 %of %held",
    ] {
        let (ops, copied) = left(&made_of(made));
        assert_eq!((ops, copied), (Vec::new(), plain.1 + 4), "{made}");
    }
    for (made, op) in [
        ("%made = OpFDiv %v4 %ones %of", Op2::FDiv),
        ("%made = OpFSub %v4 %noughts %of", Op2::FSub),
        ("%made = OpFMul %v4 %of %noughts", Op2::FMul),
        ("%made = OpFAdd %v4 %of %ones", Op2::FAdd),
    ] {
        assert_eq!(left(&made_of(made)), (Vec::from([(op, 4)]), plain.1));
    }
}

#[test]
fn only_the_components_a_constant_does_nothing_to_are_copied() {
    let plain = left(&made_of("%made = OpFAdd %v4 %of %of"));
    let (ops, copied) = left(&made_of("%made = OpFAdd %v4 %of %some"));
    // `%some` is one, nought, nought and one.
    assert_eq!(ops, [(Op2::FAdd, 1), (Op2::FAdd, 1)]);
    assert_eq!(copied, plain.1 + 2);
}

#[test]
fn a_switch_on_a_constant_goes_to_its_case_or_the_default() {
    let body = "OpSelectionMerge %m None
OpSwitch %which %m 2 %a 5 %b
%a = OpLabel
OpBranch %m
%b = OpLabel
OpBranch %m
%m = OpLabel
%made = OpPhi %uint %zero %entry %two %a %five %b
OpStore %place %made
OpReturn";
    for (which, made) in [(5, 5), (2, 2), (9, 0)] {
        let shader = settled(body, &[given(2, which)]);
        assert!(!chooses(&shader), "{which}");
        assert_eq!(shader.blocks.len(), 1, "{which}");
        assert_eq!(carried(&shader), [made], "{which}");
    }
}

/// A loop over `%count` below `bound`, past a choice by a constant.
fn counted(bound: &str) -> String {
    format!(
        "OpSelectionMerge %start None
OpBranchConditional %off %never %start
%never = OpLabel
OpBranch %start
%start = OpLabel
OpBranch %head
%head = OpLabel
%count = OpPhi %uint %zero %start %next %latch
OpLoopMerge %past %latch None
OpBranch %test
%test = OpLabel
%go = {bound}
OpBranchConditional %go %latch %past
%latch = OpLabel
%next = OpIAdd %uint %count %one
OpBranch %head
%past = OpLabel
OpStore %place %count
OpReturn"
    )
}

#[test]
fn a_loop_keeps_its_place_as_blocks_before_it_go() {
    let shader = settled(&counted("OpULessThan %bool %count %word"), &[]);
    let &[Loop { header, end }] = &shader.loops[..] else {
        panic!("{:?}", shader.loops);
    };
    // What comes before it is one block, and so are its header and its test.
    assert_eq!((header, end, shader.blocks.len()), (1, 2, 4));
    let latch = &shader.blocks[end as usize];
    assert!(latch.term.edges().any(|edge| edge.target == header));
    for (at, block) in shader.blocks.iter().enumerate() {
        for edge in block.term.edges() {
            let on = edge.target as usize > at;
            assert!(on || (at == end as usize && edge.target == header));
        }
    }
}

#[test]
fn a_loop_nothing_goes_round_is_none() {
    let shader = settled(&counted("OpLogicalAnd %bool %on %off"), &[]);
    assert!(shader.loops.is_empty());
    assert!(!chooses(&shader));
    let adds = |inst: &Inst| matches!(inst, Inst::Map2 { op: Op2::IAdd, .. });
    assert!(!insts(&shader).any(adds), "its body is gone");
}

/// A variable set where a way is never taken holds what it was first set to.
#[test]
fn what_a_way_never_taken_sets_is_not_set() {
    let body = "OpSelectionMerge %m None
OpBranchConditional %off %a %m
%a = OpLabel
OpBranch %m
%m = OpLabel
%held = OpPhi %float %f1 %entry %f0 %a
%single = OpConvertUToF %float %word
%made = OpFMul %float %single %held
%whole = OpConvertFToU %uint %made
OpStore %place %whole
OpReturn";
    let (ops, _) = left(&settled(body, &[]));
    assert_eq!(ops, Vec::new());
    let (ops, _) = left(&settled(&body.replace("%off", "%truth"), &[]));
    assert_eq!(ops, [(Op2::FMul, 1)]);
}

/// Blocks run one after another are one, but not where a way comes in between them or a
/// loop goes round.
#[test]
fn blocks_only_ever_run_one_after_another_are_one() {
    let after = |cond: &str| {
        format!(
            "{}
OpSelectionMerge %n None
OpBranchConditional %on %c %n
%c = OpLabel
OpBranch %n
%n = OpLabel
OpReturn",
            chosen(cond).replace("\nOpReturn", "")
        )
    };
    // The ways no constant chooses, and what comes after.
    assert_eq!(settled(&after("%truth"), &[]).blocks.len(), 4);
    assert_eq!(settled(&after("%off"), &[]).blocks.len(), 1);
    // No constant chooses anything.
    let through = "OpBranch %n\n%n = OpLabel\nOpStore %place %two\nOpReturn";
    assert_eq!(settled(through, &[]).blocks.len(), 1);
}

#[test]
fn words_compare_as_they_are_read() {
    use super::compared;
    let (less, more) = (1u32, u32::MAX);
    for (op, holds) in [
        (Cmp::IEqual, [false, true, false]),
        (Cmp::INotEqual, [true, false, true]),
        (Cmp::ULess, [true, false, false]),
        (Cmp::ULessEqual, [true, true, false]),
        (Cmp::UGreater, [false, false, true]),
        (Cmp::UGreaterEqual, [false, true, true]),
        (Cmp::SLess, [false, false, true]),
        (Cmp::SLessEqual, [false, true, true]),
        (Cmp::SGreater, [true, false, false]),
        (Cmp::SGreaterEqual, [true, true, false]),
    ] {
        let pairs = [(less, more), (more, more), (more, less)];
        let found = pairs.map(|(a, b)| compared(op, a, b));
        assert_eq!(found, holds.map(Some), "{op:?}");
    }
}
