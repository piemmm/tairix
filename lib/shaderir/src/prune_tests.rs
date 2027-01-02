use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use tairix_spirv::write::{Flat, Real, Shader as Stage};

use super::*;
use crate::ir::{Fixed, Image, Named, Op2};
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
/// it written by all that wrote it before, and nothing it keeps reading any
/// other.
fn kept(text: &str, keep: impl FnMut(Carries) -> bool) -> Shader {
    let mut shader = lowered(text, "main").expect("lowered");
    let before = Written::of(&shader);
    shader.keep_outputs(keep).expect("cut");
    let after = Written::of(&shader);
    let live = Live::of(&shader).expect("walked").expect("bounded");
    for (bits, before, after) in [
        (&live.registers, &before.registers, &after.registers),
        (&live.held, &before.held, &after.held),
    ] {
        for word in bits.iter_ones() {
            assert_eq!(before.get(&word), after.get(&word), "live word {word}");
        }
    }
    let read = |reg: Reg, words: u32| {
        for word in 0..if reg.is_constant() { 0 } else { words } {
            let word = virtual_word(reg.at(word)).expect("virtual") as usize;
            assert_eq!(live.registers.get(word), Some(true), "word {word} read");
        }
    };
    for inst in insts(&shader) {
        inst.names(shader.beside(), &mut |reg, named| {
            read(reg, if named.written { 0 } else { named.words });
        });
    }
    for copy in copies(&shader) {
        read(copy.from, copy.words);
    }
    shader
}

/// The copies of every edge of `shader`.
fn copies(shader: &Shader) -> impl Iterator<Item = &Move<Reg>> {
    let edges = shader.blocks.iter().flat_map(|block| block.term.edges());
    edges.flat_map(|edge| &edge.copies)
}

/// Each run of held words `shader`'s loads, or its stores, move through constant
/// pointers.
fn moves(shader: &Shader, stores: bool) -> Vec<Range<u32>> {
    let moving = insts(shader).filter(|inst| matches!(inst, Inst::Store { .. }) == stores);
    moving
        .filter_map(|inst| shader.moved(inst).expect("lowered"))
        .collect()
}

/// How many instructions, copies and ports write each register's and each
/// held word.
struct Written {
    registers: BTreeMap<usize, u32>,
    held: BTreeMap<usize, u32>,
}

impl Written {
    fn of(shader: &Shader) -> Self {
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
        for block in &shader.blocks {
            for inst in &block.insts {
                inst.names(shader.beside(), &mut note);
            }
        }
        for copy in copies(shader) {
            let named = Named {
                words: copy.words,
                written: true,
            };
            note(copy.to, named);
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
    let [first, second, third] = [0, 1, 2].map(|at| shader.outputs[at]);
    let stored = [first, second, third].map(|port| port.first..port.first + port.words);
    assert_eq!(moves(&shader, true), stored);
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

/// What moves words moves those that are read and no more: a copy, a store, a load
/// and what an edge carries, each parted where a word between them is not.
#[test]
fn only_the_words_read_are_moved() {
    let decls = "%fn_v4 = OpTypePointer Function %v4float
%v2v4 = OpTypeMatrix %v4float 2";
    let body = "%local = OpVariable %fn_v4 Function
%p = OpLoad %v4float %in0
%c = OpLoad %v4float %in1
%pair = OpCompositeConstruct %v2v4 %p %c
%x = OpCompositeExtract %float %p 0
%b = OpFOrdLessThan %bool %x %fone
OpSelectionMerge %met None
OpBranchConditional %b %one_way %met
%one_way = OpLabel
OpBranch %met
%met = OpLabel
%either = OpPhi %v4float %p %entry %c %one_way
OpStore %local %either
%back = OpLoad %v4float %local
%made = OpCompositeConstruct %v2v4 %back %back
%of = OpCompositeExtract %v4float %made 1
OpStore %out1 %of
OpReturn";
    let text = vertex(decls, body);
    let wanted = [located(1, 0, 0), located(1, 2, 0), located(1, 3, 0)];
    let shader = kept(&text, |carries| wanted.contains(&carries));
    let parted = |words: &[Range<u32>]| {
        let base = words[0].start;
        let from = words.iter().map(|run| run.start - base..run.end - base);
        from.collect::<Vec<_>>()
    };
    let read = [0..1, 2..4];
    for stores in [false, true] {
        let moved = moves(&shader, stores);
        let (pairs, rest) = moved.as_chunks::<2>();
        assert!(!pairs.is_empty() && rest.is_empty());
        for pair in pairs {
            assert_eq!(parted(pair), read, "stores: {stores}");
        }
    }
    let inputs = [0, 1].map(|at| [located(at, 0, 0), located(at, 2, 0)]);
    let inputs = inputs.concat().into_iter().zip([1, 2, 1, 2]);
    assert!(carried(&shader.inputs).into_iter().eq(inputs));
    let carried: Vec<u32> = copies(&shader).map(|copy| copy.words).collect();
    assert_eq!(carried, [1, 2, 1, 2]);
    let copied = insts(&shader).filter_map(|inst| match inst {
        Inst::Copy { words, .. } => Some(*words),
        _ => None,
    });
    let copied: Vec<u32> = copied.collect();
    assert!(!copied.is_empty() && copied.chunks(2).all(|words| words == [1, 2]));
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

/// `text` with binding `name` among what its stage reaches, and `decorations` among its own.
fn bound(name: &str, decorations: &str, text: &str) -> String {
    let first = "%void = OpTypeVoid";
    let binding = format!("OpDecorate {name} DescriptorSet 0\nOpDecorate {name} Binding 0");
    text.replacen(first, &format!("{decorations}\n{binding}\n{first}"), 1)
        .replacen("\"main\"", &format!("\"main\" {name}"), 1)
}

/// The images of a stage that samples twice at its input, the second result kept whole and
/// of the first one channel alone: what `position` keeps reads that.
fn sampled(decorations: &str, keep: impl FnMut(Carries) -> bool) -> Vec<Image> {
    let decls = "%image_t = OpTypeImage %float 2D 0 0 0 1 Unknown
%si_t = OpTypeSampledImage %image_t
%si_ptr = OpTypePointer UniformConstant %si_t
%image = OpVariable %si_ptr UniformConstant";
    let body = "%at = OpLoad %v4float %in0
%place = OpVectorShuffle %v2float %at %at 0 1
%other = OpVectorShuffle %v2float %at %at 2 3
%si = OpLoad %si_t %image
%first = OpImageSampleExplicitLod %v4float %si %place Lod %fzero
%second = OpImageSampleExplicitLod %v4float %si %other Lod %fzero
%green = OpCompositeExtract %float %first 1
%greens = OpCompositeConstruct %v4float %green %green %green %green
OpStore %position %greens
OpStore %out1 %second
OpReturn";
    let shader = kept(&bound("%image", decorations, &vertex(decls, body)), keep);
    let images = insts(&shader).filter_map(|inst| match *inst {
        Inst::Image(at) => Some(shader.images[at as usize]),
        _ => None,
    });
    images.collect()
}

/// An image is told which of its result's words anything left reads.
#[test]
fn an_image_is_told_which_of_its_words_are_read() {
    let wanted = |images: &[Image]| images.iter().map(|image| image.wanted).collect::<Vec<u8>>();
    assert_eq!(wanted(&sampled("", |_| true)), [0b0010, 0b1111]);
    assert_eq!(
        wanted(&sampled("", |carries| carries == POSITION)),
        [0b0010]
    );
}

/// A result said to need no more than a half's bits is, and no other.
#[test]
fn an_image_is_told_where_halves_hold_its_result() {
    let images = sampled("OpDecorate %first RelaxedPrecision", |_| true);
    let halves: Vec<bool> = images.iter().map(|image| image.halves).collect();
    assert_eq!(halves, [true, false]);
}

/// So is a texture a stage is written to read by halves, and a comparison of four depths, which
/// answers ones and noughts.
#[test]
fn a_texture_read_by_halves_is_written_so() {
    let mut stage = Stage::fragment();
    let place = stage.input::<Real, 2>(0);
    let colour = stage.output::<Real, 4>(0);
    let whole = stage.texture::<Flat>(0);
    let rounded = stage.texture::<Flat>(1).by_halves();
    let depths = stage.depths(2);
    let module = stage.main(|s| {
        let place = s.read(place);
        let sum = s.sample(whole, place) + s.sample(rounded, place);
        s.write(colour, sum * s.compare_four(depths, place, place.x()));
    });
    let admitted = module.expect("written");
    let specialized = admitted.specialize(&[]).expect("specialized");
    let point = &admitted.entry_points()[0];
    let shader = crate::lower(
        &admitted,
        point,
        &specialized,
        [1; 3],
        crate::Lanes::ManyWorkgroups,
    );
    let shader = shader.expect("lowered");
    let mut halves: Vec<(u32, bool)> = insts(&shader)
        .filter_map(|inst| match *inst {
            Inst::Image(at) => Some(&shader.images[at as usize]),
            _ => None,
        })
        .map(|image| (image.binding, image.halves))
        .collect();
    halves.sort_unstable();
    assert_eq!(halves, [(0, false), (1, true), (2, true)]);
}

/// A load or store of a lane's own words through a constant pointer tells which it moves; one
/// through a computed pointer, and a buffer's, does not.
#[test]
fn a_move_of_held_words_tells_which() {
    let decorations = "OpDecorate %block Block
OpMemberDecorate %block 0 Offset 0";
    let decls = "%array = OpTypeArray %v4float %four
%own_ptr = OpTypePointer Function %array
%element = OpTypePointer Function %v4float
%block = OpTypeStruct %v4float
%block_ptr = OpTypePointer Uniform %block
%member = OpTypePointer Uniform %v4float
%buffer = OpVariable %block_ptr Uniform";
    let body = "%own = OpVariable %own_ptr Function
%p = OpLoad %v4float %in0
%known = OpAccessChain %element %own %two
OpStore %known %p
%i = OpLoad %int %index
%computed = OpAccessChain %element %own %i
%a = OpLoad %v4float %computed
%b = OpLoad %v4float %known
%place = OpAccessChain %member %buffer %zero
%c = OpLoad %v4float %place
%ab = OpFAdd %v4float %a %b
%abc = OpFAdd %v4float %ab %c
OpStore %position %abc
OpReturn";
    let shader = kept(&bound("%buffer", decorations, &vertex(decls, body)), |_| {
        true
    });
    let moved = |inst: &Inst| shader.moved(inst).expect("a plan");
    let stored: Vec<_> = insts(&shader)
        .filter(|inst| matches!(inst, Inst::Store { .. }) && moved(inst).is_some())
        .map(moved)
        .collect();
    let loads = insts(&shader).filter(|inst| matches!(inst, Inst::Load { .. }));
    let loaded: Vec<_> = loads.map(moved).collect();
    let own = stored[0].clone().expect("held");
    assert_eq!(own.len(), 4);
    assert!(loaded.contains(&Some(own)), "{loaded:?}");
    assert_eq!(loaded.iter().filter(|held| held.is_none()).count(), 2);
}
