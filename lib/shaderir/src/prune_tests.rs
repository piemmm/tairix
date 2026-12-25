use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use super::*;
use crate::ir::{Fixed, Named, Op2};
use crate::lower::tests::{insts, located, lowered};

const POSITION: Carries = Carries::Fixed(Fixed::Position);

/// A vertex stage reading four-component floats at locations 0 to 2 as
/// `%in0` to `%in2`, and writing its position and one at each of locations 1
/// and 2 as `%position`, `%out1` and `%out2`; with a storage buffer of floats
/// `%buffer`.
fn vertex(decls: &str, body: &str) -> String {
    format!(
        r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint Vertex %main "main" %in0 %in1 %in2 %index %position %out1 %out2
OpDecorate %in0 Location 0
OpDecorate %in1 Location 1
OpDecorate %in2 Location 2
OpDecorate %index BuiltIn VertexIndex
OpDecorate %position BuiltIn Position
OpDecorate %out1 Location 1
OpDecorate %out2 Location 2
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%int = OpTypeInt 32 1
%uint = OpTypeInt 32 0
%float = OpTypeFloat 32
%v2float = OpTypeVector %float 2
%v4float = OpTypeVector %float 4
%in_v4 = OpTypePointer Input %v4float
%in_int = OpTypePointer Input %int
%out_v4 = OpTypePointer Output %v4float
%in0 = OpVariable %in_v4 Input
%in1 = OpVariable %in_v4 Input
%in2 = OpVariable %in_v4 Input
%index = OpVariable %in_int Input
%position = OpVariable %out_v4 Output
%out1 = OpVariable %out_v4 Output
%out2 = OpVariable %out_v4 Output
%fzero = OpConstant %float 0.0
%fone = OpConstant %float 1.0
%zero = OpConstant %uint 0
%one = OpConstant %uint 1
%two = OpConstant %uint 2
%four = OpConstant %uint 4
{decls}
%main = OpFunction %void None %fn
%entry = OpLabel
{body}
OpFunctionEnd
"#
    )
}

/// `text`'s `main` with the outputs `keep` asks for kept: every word live in
/// it written by all that wrote it before.
fn kept(text: &str, keep: impl FnMut(Carries) -> bool) -> Shader {
    let mut shader = lowered(text, "main").expect("lowered");
    let before = Written::of(&mut shader);
    shader.keep_outputs(keep).expect("cut");
    let after = Written::of(&mut shader);
    let mut chains = shader.steps.clone();
    let mut images = shader.images.clone();
    let parts = Parts {
        steps: &mut chains,
        images: &mut images,
        plans: &shader.plans,
    };
    let live = Live::of(&shader, parts).expect("walked").expect("bounded");
    for (bits, before, after) in [
        (&live.registers, &before.registers, &after.registers),
        (&live.held, &before.held, &after.held),
    ] {
        for word in bits.iter_ones() {
            assert_eq!(before.get(&word), after.get(&word), "live word {word}");
        }
    }
    shader
}

/// How many instructions, copies and ports write each register's and each
/// held word.
struct Written {
    registers: BTreeMap<usize, u32>,
    held: BTreeMap<usize, u32>,
}

impl Written {
    fn of(shader: &mut Shader) -> Self {
        let mut held = BTreeMap::new();
        let mut count = |words: Range<u32>| {
            for word in words {
                *held.entry(word as usize).or_insert(0) += 1;
            }
        };
        for port in &shader.inputs {
            count(port.first..port.first + port.words);
        }
        for given in &shader.given {
            count(held_words(shader.private_words, given.root).expect("held"));
        }
        for inst in insts(shader) {
            if let Inst::Store {
                root, ptr, plan, ..
            } = *inst
            {
                let exact = shader.held(root, ptr, plan).expect("a plan");
                if let Some(words) = exact.or_else(|| held_words(shader.private_words, root)) {
                    count(words);
                }
            }
        }
        let mut registers = BTreeMap::new();
        let mut note = |reg: Reg, named: Named| {
            if named.written && named.words > 0 {
                let first = virtual_word(reg).expect("virtual") as usize;
                for word in first..first + named.words as usize {
                    *registers.entry(word).or_insert(0) += 1;
                }
            }
        };
        let mut parts = Parts {
            steps: &mut shader.steps,
            images: &mut shader.images,
            plans: &shader.plans,
        };
        for block in &mut shader.blocks {
            for inst in &mut block.insts {
                inst.visit(&mut parts, &mut |reg, named| note(*reg, named));
            }
            block.term.visit(&mut |reg, named| note(*reg, named));
        }
        Self { registers, held }
    }
}

fn carried(ports: &[Port]) -> Vec<(Carries, u32)> {
    ports.iter().map(|p| (p.carries, p.words)).collect()
}

fn count(shader: &Shader, wanted: impl Fn(&Inst) -> bool) -> usize {
    insts(shader).filter(|inst| wanted(inst)).count()
}

const LIT: &str = "%p = OpLoad %v4float %in0
%c = OpLoad %v4float %in1
%n = OpLoad %v4float %in2
%lit = OpFMul %v4float %c %n
%sum = OpFAdd %v4float %p %p
OpStore %position %sum
OpStore %out1 %lit
OpStore %out2 %c
OpReturn";

#[test]
fn only_what_a_kept_output_needs_is_kept() {
    let text = vertex("", LIT);
    let placed = kept(&text, |carries| carries == POSITION);
    assert_eq!(carried(&placed.outputs), [(POSITION, 4)]);
    assert_eq!(carried(&placed.inputs), [(located(0, 0, 0), 4)]);
    assert_eq!(
        count(&placed, |inst| matches!(
            inst,
            Inst::Map2 { op: Op2::FMul, .. }
        )),
        0
    );
    assert_eq!(
        count(&placed, |inst| matches!(
            inst,
            Inst::Map2 { op: Op2::FAdd, .. }
        )),
        1
    );
    assert_eq!(count(&placed, |inst| matches!(inst, Inst::Store { .. })), 1);
    assert_eq!(count(&placed, |inst| matches!(inst, Inst::Load { .. })), 1);

    let all = kept(&text, |_| true);
    assert_eq!(all.outputs.len(), 3);
    assert_eq!(all.inputs.len(), 3, "each is read");
    let none = kept(&text, |_| false);
    assert_eq!(insts(&none).count(), 0);
    assert!(none.outputs.is_empty() && none.inputs.is_empty());
}

/// One component of an output asked for by itself keeps its word, its port's
/// runs parted where a component between them goes.
#[test]
fn an_output_is_kept_component_by_component() {
    let shader = kept(&vertex("", LIT), |carries| {
        [
            located(1, 0, 0),
            located(1, 2, 0),
            located(1, 3, 0),
            located(2, 1, 0),
        ]
        .contains(&carries)
    });
    assert_eq!(
        carried(&shader.outputs),
        [
            (located(1, 0, 0), 1),
            (located(1, 2, 0), 2),
            (located(2, 1, 0), 1),
        ]
    );
    assert_eq!(count(&shader, |inst| matches!(inst, Inst::Store { .. })), 2);
    // Location 1 multiplies whole vectors, so each it reads is read whole.
    assert_eq!(
        carried(&shader.inputs),
        [(located(1, 0, 0), 4), (located(2, 0, 0), 4)]
    );
}

/// A structure built up in a variable, loaded whole and taken apart: the one
/// member kept keeps no other's words, nor what made them.
#[test]
fn a_member_kept_of_a_structure_keeps_no_other() {
    let decls = "%all = OpTypeStruct %v4float %v4float %v2float
%fn_all = OpTypePointer Function %all
%fn_v4 = OpTypePointer Function %v4float
%fn_v2 = OpTypePointer Function %v2float";
    let body = "%local = OpVariable %fn_all Function
%p = OpLoad %v4float %in0
%c = OpLoad %v4float %in1
%n = OpLoad %v4float %in2
%lit = OpFMul %v4float %c %n
%uv = OpVectorShuffle %v2float %n %n 1 2
%to0 = OpAccessChain %fn_v4 %local %zero
OpStore %to0 %p
%to1 = OpAccessChain %fn_v4 %local %one
OpStore %to1 %lit
%to2 = OpAccessChain %fn_v2 %local %two
OpStore %to2 %uv
%whole = OpLoad %all %local
%at = OpCompositeExtract %v4float %whole 0
%colour = OpCompositeExtract %v4float %whole 1
%place = OpCompositeExtract %v2float %whole 2
%wide = OpVectorShuffle %v4float %place %place 0 1 0 1
OpStore %position %at
OpStore %out1 %colour
OpStore %out2 %wide
OpReturn";
    let text = vertex(decls, body);
    let placed = kept(&text, |carries| carries == POSITION);
    assert_eq!(carried(&placed.inputs), [(located(0, 0, 0), 4)]);
    assert_eq!(count(&placed, |inst| matches!(inst, Inst::Map2 { .. })), 0);
    let textured = kept(&text, |carries| carries == located(2, 1, 0));
    assert_eq!(
        carried(&textured.inputs),
        [(located(2, 2, 0), 1)],
        "the one component its shuffles carry there"
    );
}

/// A variable indexed as it is loaded keeps every store to it, and what each
/// stores.
#[test]
fn a_word_reached_through_a_computed_pointer_keeps_its_variable() {
    let decls = "%list = OpTypeArray %v4float %two
%fn_list = OpTypePointer Function %list
%fn_v4 = OpTypePointer Function %v4float";
    let body = "%local = OpVariable %fn_list Function
%p = OpLoad %v4float %in0
%c = OpLoad %v4float %in1
%n = OpLoad %v4float %in2
%i = OpLoad %int %index
%to0 = OpAccessChain %fn_v4 %local %zero
OpStore %to0 %p
%to1 = OpAccessChain %fn_v4 %local %one
OpStore %to1 %c
%from = OpAccessChain %fn_v4 %local %i
%at = OpLoad %v4float %from
OpStore %position %at
OpStore %out1 %n
OpReturn";
    let placed = kept(&vertex(decls, body), |carries| carries == POSITION);
    assert_eq!(
        carried(&placed.inputs),
        [
            (located(0, 0, 0), 4),
            (located(1, 0, 0), 4),
            (Carries::Fixed(Fixed::VertexIndex), 1),
        ]
    );
}

/// A loop carrying a value only a dropped output needs carries it no longer,
/// though it still turns as its count says.
#[test]
fn a_loop_carries_only_what_is_live() {
    let body = "%p = OpLoad %v4float %in0
%c = OpLoad %v4float %in1
OpBranch %header
%header = OpLabel
%k = OpPhi %uint %zero %entry %next %latch
%at = OpPhi %v4float %p %entry %moved %latch
%tint = OpPhi %v4float %c %entry %mixed %latch
%more = OpULessThan %bool %k %four
OpLoopMerge %after %latch None
OpBranchConditional %more %inside %after
%inside = OpLabel
%moved = OpFAdd %v4float %at %at
%mixed = OpFMul %v4float %tint %tint
OpBranch %latch
%latch = OpLabel
%next = OpIAdd %uint %k %one
OpBranch %header
%after = OpLabel
OpStore %position %at
OpStore %out1 %tint
OpReturn";
    let text = vertex("", body);
    let whole = lowered(&text, "main").expect("lowered");
    let placed = kept(&text, |carries| carries == POSITION);
    assert_eq!(placed.blocks.len(), whole.blocks.len());
    assert_eq!(placed.loops, whole.loops);
    let copied = |shader: &Shader| -> u32 {
        let mut words = 0;
        for block in &shader.blocks {
            for edge in block.term.edges() {
                words += edge.copies.iter().map(|copy| copy.words).sum::<u32>();
            }
        }
        words
    };
    assert_eq!(copied(&whole), 2 * (1 + 4 + 4));
    assert_eq!(copied(&placed), 2 * (1 + 4));
    assert_eq!(
        count(&placed, |inst| matches!(
            inst,
            Inst::Map2 { op: Op2::FMul, .. }
        )),
        0
    );
}

/// An effect is kept with what it needs, whatever outputs are not.
#[test]
fn an_effect_is_kept_whatever_outputs_go() {
    let text = r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint Fragment %main "main" %tint %place %colour %buffer
OpExecutionMode %main OriginUpperLeft
OpDecorate %tint Location 0
OpDecorate %place Location 1
OpDecorate %place Flat
OpDecorate %colour Location 0
OpDecorate %floats ArrayStride 4
OpDecorate %block Block
OpMemberDecorate %block 0 Offset 0
OpDecorate %buffer DescriptorSet 0
OpDecorate %buffer Binding 0
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%float = OpTypeFloat 32
%v4float = OpTypeVector %float 4
%in_v4 = OpTypePointer Input %v4float
%in_uint = OpTypePointer Input %uint
%out_v4 = OpTypePointer Output %v4float
%tint = OpVariable %in_v4 Input
%place = OpVariable %in_uint Input
%colour = OpVariable %out_v4 Output
%floats = OpTypeRuntimeArray %float
%block = OpTypeStruct %floats
%to_block = OpTypePointer StorageBuffer %block
%to_float = OpTypePointer StorageBuffer %float
%buffer = OpVariable %to_block StorageBuffer
%zero = OpConstant %uint 0
%main = OpFunction %void None %fn
%entry = OpLabel
%t = OpLoad %v4float %tint
%at = OpLoad %uint %place
%red = OpCompositeExtract %float %t 0
%to = OpAccessChain %to_float %buffer %zero %at
OpStore %to %red
OpStore %colour %t
OpReturn
OpFunctionEnd
"#;
    let shader = kept(text, |_| false);
    assert!(shader.outputs.is_empty());
    assert_eq!(
        count(&shader, |inst| matches!(
            inst,
            Inst::Store {
                root: Root::Binding(_),
                ..
            }
        )),
        1
    );
    assert_eq!(
        carried(&shader.inputs),
        [(located(0, 0, 0), 1), (located(1, 0, 0), 1)],
        "the one component stored and where it goes"
    );
}

/// However long the chain of variables a value passes through, each store to
/// one is found live once the next's load is.
#[test]
fn a_value_is_followed_through_every_variable_it_passes() {
    const LINKS: usize = 200;
    let decls = "%fn_v4 = OpTypePointer Function %v4float";
    let mut body = String::new();
    for link in 0..=LINKS {
        let _ = writeln!(body, "%v{link} = OpVariable %fn_v4 Function");
    }
    body.push_str("%p = OpLoad %v4float %in0\n%c = OpLoad %v4float %in1\n");
    body.push_str("OpStore %v0 %p\n");
    for link in 0..LINKS {
        let _ = writeln!(body, "%l{link} = OpLoad %v4float %v{link}");
        let _ = writeln!(body, "OpStore %v{} %l{link}", link + 1);
    }
    let _ = writeln!(body, "%last = OpLoad %v4float %v{LINKS}");
    body.push_str("OpStore %position %last\nOpStore %out1 %c\nOpReturn");
    let placed = kept(&vertex(decls, &body), |carries| carries == POSITION);
    assert_eq!(carried(&placed.inputs), [(located(0, 0, 0), 4)]);
    assert_eq!(
        count(&placed, |inst| matches!(inst, Inst::Store { .. })),
        LINKS + 2
    );
}
