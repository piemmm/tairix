use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use tairix_spirv::assemble::admit;
use tairix_spirv::Stage;

use super::{lower, Lanes, MAX_CONSTANT_WORDS};
use crate::ir::{
    Builtin, Carries, Conv, Fixed, ImageDim, ImageOp, ImageShape, Inst, Port, Root, Shader, Step,
    Term,
};
use crate::Fault;

/// The shader the entry point `name` of `text` lowers to, its lanes grouped
/// as `lanes` says: a compute entry point's in its own workgroups, any
/// other's one invocation apiece.
fn lowered_as(text: &str, name: &str, lanes: Lanes) -> Result<Shader, Fault> {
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
    lower(&admitted, entry, &specialized, size, lanes)
}

pub(crate) fn lowered(text: &str, name: &str) -> Result<Shader, Fault> {
    lowered_as(text, name, Lanes::OneWorkgroup)
}

/// Every instruction of `shader`, block by block.
pub(crate) fn insts(shader: &Shader) -> impl Iterator<Item = &Inst> {
    shader.blocks.iter().flat_map(|block| &block.insts)
}

/// How many copies the edges of `shader` make in all.
fn edge_copies(shader: &Shader) -> usize {
    shader
        .blocks
        .iter()
        .map(|block| match &block.term {
            Term::Branch(edge) | Term::Barrier(edge) => edge.copies.len(),
            Term::Conditional { then, other, .. } => then.copies.len() + other.copies.len(),
            Term::Switch { edges, .. } => edges.iter().map(|edge| edge.copies.len()).sum(),
            Term::Exit | Term::Kill => 0,
        })
        .sum()
}

/// A compute shader `main` whose types and constants are `decls` and whose
/// entry block's body is `body`.
pub(crate) fn compute(decls: &str, body: &str) -> String {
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
fn a_switch_whose_labels_all_name_one_block_makes_that_edge_once() {
    const LABELS: usize = 1000;
    const PHIS: usize = 20;
    let mut decls = String::from("%slot = OpTypePointer Function %uint\n");
    for k in 0..PHIS {
        let _ = writeln!(decls, "%v{k} = OpConstant %uint {}", k + 2);
    }
    let mut body = String::from(
        "%var = OpVariable %slot Function
%which = OpLoad %uint %var
OpSelectionMerge %m None
OpSwitch %which %m",
    );
    for label in 0..LABELS {
        let _ = write!(body, " {} %x", label + 1);
    }
    body.push_str("\n%x = OpLabel\n");
    for k in 0..PHIS {
        let _ = writeln!(body, "%p{k} = OpPhi %uint %v{k} %entry");
    }
    body.push_str("OpBranch %m\n%m = OpLabel\nOpReturn");
    let shader = lowered(&compute(&decls, &body), "main").expect("lowered");
    assert_eq!(
        edge_copies(&shader),
        PHIS,
        "one edge's copies, not one per label"
    );
}

#[test]
fn zero_values_share_one_run_of_constants() {
    const UNDEFINED: usize = 1000;
    const WORDS: usize = 4096;
    let decls = format!("%c{WORDS} = OpConstant %uint {WORDS}\n%big = OpTypeArray %uint %c{WORDS}");
    let mut body = String::new();
    for k in 0..UNDEFINED {
        let _ = writeln!(body, "%u{k} = OpUndef %big");
    }
    body.push_str("OpReturn");
    let shader = lowered(&compute(&decls, &body), "main").expect("lowered");
    assert!(
        shader.constants.len() < 2 * WORDS + 64,
        "{} words of constants for {UNDEFINED} zero values of {WORDS} words",
        shader.constants.len()
    );
}

/// Declarations of a 65,536-word array type `%a65536` and a constant
/// `%k4096` of its element type, built up sixteen at a time.
fn tower() -> String {
    let mut decls = String::from("%c16 = OpConstant %uint 16\n");
    let mut element = String::from("%uint");
    let mut part = String::from("%one");
    for words in [16, 256, 4096, 65536] {
        let _ = writeln!(decls, "%a{words} = OpTypeArray {element} %c16");
        if words < 65536 {
            let parts = format!(" {part}").repeat(16);
            let _ = writeln!(decls, "%k{words} = OpConstantComposite %a{words}{parts}");
            part = format!("%k{words}");
        }
        element = format!("%a{words}");
    }
    decls
}

#[test]
fn constants_past_their_budget_are_refused() {
    let each = 65536;
    let fit = MAX_CONSTANT_WORDS / each - 1;
    let shader = |count: usize| {
        let mut decls = tower();
        let mut body = String::new();
        for k in 0..count {
            let parts = " %k4096".repeat(16);
            let _ = writeln!(decls, "%big{k} = OpConstantComposite %a65536{parts}");
            let _ = writeln!(body, "%e{k} = OpCompositeExtract %uint %big{k} 0 0 0 0");
        }
        body.push_str("OpReturn");
        lowered(&compute(&decls, &body), "main")
    };
    shader(fit).expect("within the budget");
    assert_eq!(shader(fit + 2).err(), Some(Fault::Budget));
}

#[test]
fn a_constant_structure_of_the_most_members_is_laid_out_in_one_walk() {
    const MEMBERS: usize = 16383;
    let members = " %uint".repeat(MEMBERS);
    let parts = " %one".repeat(MEMBERS);
    let decls = format!("%wide = OpTypeStruct{members}\n%all = OpConstantComposite %wide{parts}");
    let body = format!(
        "%last = OpCompositeExtract %uint %all {}\nOpReturn",
        MEMBERS - 1
    );
    lowered(&compute(&decls, &body), "main").expect("lowered within its member reads");
}

#[test]
fn another_entry_points_variables_are_not_lowered_or_counted() {
    let text = r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint Fragment %paint "paint" %colour
OpEntryPoint GLCompute %first "first" %shared_first
OpEntryPoint GLCompute %second "second" %shared_second
OpExecutionMode %paint OriginUpperLeft
OpExecutionMode %first LocalSize 1 1 1
OpExecutionMode %second LocalSize 1 1 1
OpDecorate %colour Location 0
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%float = OpTypeFloat 32
%v4float = OpTypeVector %float 4
%zero = OpConstant %uint 0
%one = OpConstant %uint 1
%fzero = OpConstant %float 0
%black = OpConstantComposite %v4float %fzero %fzero %fzero %fzero
%c6144 = OpConstant %uint 6144
%words = OpTypeArray %uint %c6144
%out_v4 = OpTypePointer Output %v4float
%wg_words = OpTypePointer Workgroup %words
%wg_uint = OpTypePointer Workgroup %uint
%colour = OpVariable %out_v4 Output
%shared_first = OpVariable %wg_words Workgroup
%shared_second = OpVariable %wg_words Workgroup
%paint = OpFunction %void None %fn
%paint_entry = OpLabel
OpStore %colour %black
OpReturn
OpFunctionEnd
%first = OpFunction %void None %fn
%first_entry = OpLabel
%a = OpAccessChain %wg_uint %shared_first %zero
OpStore %a %one
OpReturn
OpFunctionEnd
%second = OpFunction %void None %fn
%second_entry = OpLabel
%b = OpAccessChain %wg_uint %shared_second %zero
OpStore %b %one
OpReturn
OpFunctionEnd
"#;
    for name in ["first", "second"] {
        let shader = lowered(text, name).expect("lowered beside a fragment output");
        assert_eq!(
            shader.workgroup_words, 6144,
            "{name} counts its own memory only"
        );
    }
}

#[test]
fn a_vertex_stages_values_are_its_ports_in_its_lanes_own_words() {
    let text = r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint Vertex %main "main" %vertex %instance %at %pv %uv %w
OpDecorate %vertex BuiltIn VertexIndex
OpDecorate %instance BuiltIn InstanceIndex
OpDecorate %at Location 2
OpMemberDecorate %per_vertex 0 BuiltIn Position
OpMemberDecorate %per_vertex 1 BuiltIn PointSize
OpMemberDecorate %per_vertex 2 BuiltIn ClipDistance
OpMemberDecorate %per_vertex 3 BuiltIn CullDistance
OpDecorate %per_vertex Block
OpDecorate %uv Location 1
OpDecorate %w Location 1
OpDecorate %w Component 2
%void = OpTypeVoid
%fn = OpTypeFunction %void
%int = OpTypeInt 32 1
%uint = OpTypeInt 32 0
%float = OpTypeFloat 32
%v2float = OpTypeVector %float 2
%v3float = OpTypeVector %float 3
%v4float = OpTypeVector %float 4
%one = OpConstant %uint 1
%clip = OpTypeArray %float %one
%per_vertex = OpTypeStruct %v4float %float %clip %clip
%in_int = OpTypePointer Input %int
%in_v3 = OpTypePointer Input %v3float
%out_pv = OpTypePointer Output %per_vertex
%out_v2 = OpTypePointer Output %v2float
%out_float = OpTypePointer Output %float
%vertex = OpVariable %in_int Input
%instance = OpVariable %in_int Input
%at = OpVariable %in_v3 Input
%pv = OpVariable %out_pv Output
%uv = OpVariable %out_v2 Output
%w = OpVariable %out_float Output
%out_v4 = OpTypePointer Output %v4float
%izero = OpConstant %int 0
%ione = OpConstant %int 1
%fone = OpConstant %float 1.0
%corner = OpConstantComposite %v4float %fone %fone %fone %fone
%pair = OpConstantComposite %v2float %fone %fone
%main = OpFunction %void None %fn
%entry = OpLabel
%vi = OpLoad %int %vertex
%ii = OpLoad %int %instance
%a = OpLoad %v3float %at
%position = OpAccessChain %out_v4 %pv %izero
OpStore %position %corner
%size = OpAccessChain %out_float %pv %ione
OpStore %size %fone
OpStore %uv %pair
OpStore %w %fone
OpReturn
OpFunctionEnd
"#;
    let shader = lowered(text, "main").expect("lowered");
    let carried = |ports: &[Port]| -> Vec<(Carries, u32)> {
        ports.iter().map(|p| (p.carries, p.words)).collect()
    };
    assert_eq!(
        carried(&shader.inputs),
        [
            (Carries::Fixed(Fixed::VertexIndex), 1),
            (Carries::Fixed(Fixed::InstanceIndex), 1),
            (located(2, 0, 0), 3),
        ]
    );
    assert_eq!(
        carried(&shader.outputs),
        [
            (Carries::Fixed(Fixed::Position), 4),
            (Carries::Fixed(Fixed::PointSize), 1),
            (located(1, 0, 0), 2),
            (located(1, 2, 0), 1),
        ]
    );
    // The block's built-ins lie where its members do, its latent distances
    // beyond them carried by no port.
    let position = shader.outputs[0].first;
    assert_eq!(shader.outputs[1].first, position + 4);
    let mut spans: Vec<(u32, u32)> = shader
        .inputs
        .iter()
        .chain(&shader.outputs)
        .map(|p| (p.first, p.first + p.words))
        .collect();
    spans.sort_unstable();
    assert!(spans.windows(2).all(|w| w[0].1 <= w[1].0), "{spans:?}");
    assert!(spans.iter().all(|&(_, end)| end <= shader.private_words));
    assert!(shader.given.is_empty());
}

#[test]
fn a_fragment_stages_helper_flag_is_given_and_its_outputs_are_ports() {
    let text = r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint Fragment %main "main" %coord %facing %helper %id %colour %second %depth
OpExecutionMode %main OriginUpperLeft
OpExecutionMode %main DepthReplacing
OpDecorate %coord BuiltIn FragCoord
OpDecorate %facing BuiltIn FrontFacing
OpDecorate %helper BuiltIn HelperInvocation
OpDecorate %id Location 3
OpDecorate %id Flat
OpDecorate %colour Location 0
OpDecorate %second Location 0
OpDecorate %second Index 1
OpDecorate %depth BuiltIn FragDepth
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%uint = OpTypeInt 32 0
%float = OpTypeFloat 32
%v4float = OpTypeVector %float 4
%in_v4 = OpTypePointer Input %v4float
%in_bool = OpTypePointer Input %bool
%in_uint = OpTypePointer Input %uint
%out_v4 = OpTypePointer Output %v4float
%out_float = OpTypePointer Output %float
%coord = OpVariable %in_v4 Input
%facing = OpVariable %in_bool Input
%helper = OpVariable %in_bool Input
%id = OpVariable %in_uint Input
%colour = OpVariable %out_v4 Output
%second = OpVariable %out_v4 Output
%depth = OpVariable %out_float Output
%half = OpConstant %float 0.5
%grey = OpConstantComposite %v4float %half %half %half %half
%main = OpFunction %void None %fn
%entry = OpLabel
%c = OpLoad %v4float %coord
%f = OpLoad %bool %facing
%h = OpLoad %bool %helper
%i = OpLoad %uint %id
OpStore %colour %grey
OpStore %second %c
OpStore %depth %half
OpReturn
OpFunctionEnd
"#;
    let shader = lowered(text, "main").expect("lowered");
    let carried: Vec<Carries> = shader.inputs.iter().map(|p| p.carries).collect();
    assert_eq!(
        carried,
        [
            Carries::Fixed(Fixed::FragCoord),
            Carries::Fixed(Fixed::FrontFacing),
            located(3, 0, 0),
        ]
    );
    assert_eq!(shader.given.len(), 1);
    assert_eq!(shader.given[0].which, Builtin::HelperInvocation);
    let carried: Vec<Carries> = shader.outputs.iter().map(|p| p.carries).collect();
    assert_eq!(
        carried,
        [
            located(0, 0, 0),
            located(0, 0, 1),
            Carries::Fixed(Fixed::FragDepth),
        ]
    );
}

pub(crate) const fn located(location: u32, component: u32, index: u32) -> Carries {
    Carries::Located {
        location,
        component,
        index,
    }
}

#[test]
fn a_level_of_detail_query_reads_its_coordinate() {
    let text = r#"OpCapability Shader
OpCapability ImageQuery
OpMemoryModel Logical GLSL450
OpEntryPoint Fragment %main "main" %tex %out
OpExecutionMode %main OriginUpperLeft
OpDecorate %tex DescriptorSet 0
OpDecorate %tex Binding 0
OpDecorate %out DescriptorSet 0
OpDecorate %out Binding 1
OpDecorate %block Block
OpMemberDecorate %block 0 Offset 0
%void = OpTypeVoid
%fn = OpTypeFunction %void
%float = OpTypeFloat 32
%v2float = OpTypeVector %float 2
%uint = OpTypeInt 32 0
%zero = OpConstant %uint 0
%half = OpConstant %float 0.5
%centre = OpConstantComposite %v2float %half %half
%image_t = OpTypeImage %float 2D 0 0 0 1 Unknown
%si_t = OpTypeSampledImage %image_t
%si_ptr = OpTypePointer UniformConstant %si_t
%tex = OpVariable %si_ptr UniformConstant
%block = OpTypeStruct %v2float
%block_ptr = OpTypePointer StorageBuffer %block
%v2_ptr = OpTypePointer StorageBuffer %v2float
%out = OpVariable %block_ptr StorageBuffer
%main = OpFunction %void None %fn
%entry = OpLabel
%s = OpLoad %si_t %tex
%lod = OpImageQueryLod %v2float %s %centre
%p = OpAccessChain %v2_ptr %out %zero
OpStore %p %lod
OpReturn
OpFunctionEnd
"#;
    let shader = lowered(text, "main").expect("lowered");
    let query = shader
        .images
        .iter()
        .find(|image| image.op == ImageOp::QueryLod)
        .expect("the query");
    assert_ne!(query.coord, query.handle, "the coordinate, not the image");
    assert_eq!(query.coords, 2);
}

#[test]
fn an_image_operation_and_a_texel_pointer_carry_the_image_s_declared_shape() {
    let text = r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %img
OpExecutionMode %main LocalSize 1 1 1
OpDecorate %img DescriptorSet 0
OpDecorate %img Binding 0
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%v3uint = OpTypeVector %uint 3
%v4uint = OpTypeVector %uint 4
%zero = OpConstant %uint 0
%one = OpConstant %uint 1
%at = OpConstantComposite %v3uint %zero %zero %zero
%image_t = OpTypeImage %uint 2D 0 1 0 2 R32ui
%image_ptr = OpTypePointer UniformConstant %image_t
%texel_ptr = OpTypePointer Image %uint
%img = OpVariable %image_ptr UniformConstant
%main = OpFunction %void None %fn
%entry = OpLabel
%loaded = OpLoad %image_t %img
%texel = OpImageRead %v4uint %loaded %at
%tp = OpImageTexelPointer %texel_ptr %img %at %zero
%old = OpAtomicIAdd %uint %tp %one %zero %one
OpReturn
OpFunctionEnd
"#;
    let shader = lowered(text, "main").expect("lowered");
    let declared = ImageShape {
        dim: ImageDim::D2,
        arrayed: true,
        multisampled: false,
        format: tairix_spirv::enumerant::ImageFormat::R32UI,
    };
    let read = shader
        .images
        .iter()
        .find(|image| image.op == ImageOp::Read)
        .expect("the read");
    assert_eq!(read.shape, declared);
    let pointer = insts(&shader)
        .find_map(|inst| match *inst {
            Inst::TexelPointer { shape, .. } => Some(shape),
            _ => None,
        })
        .expect("the texel pointer");
    assert_eq!(pointer, declared);
}

#[test]
fn constants_sharing_parts_of_no_words_are_laid_out_without_walking_them() {
    let mut decls = String::from(
        "%empty = OpTypeStruct\n%c16 = OpConstant %uint 16\n%k0 = OpConstantNull %empty\n",
    );
    let mut element = String::from("%empty");
    for level in 1..=8 {
        let _ = writeln!(decls, "%a{level} = OpTypeArray {element} %c16");
        let parts = format!(" %k{}", level - 1).repeat(16);
        let _ = writeln!(decls, "%k{level} = OpConstantComposite %a{level}{parts}");
        element = format!("%a{level}");
    }
    decls.push_str("%t0 = OpTypeStruct %uint %a8\n%held = OpConstantComposite %t0 %one %k8\n");
    let body = "%x = OpCopyObject %a8 %k8\n%y = OpCompositeExtract %uint %held 0\nOpReturn";
    lowered(&compute(&decls, body), "main").expect("4 billion parts of nothing, never walked");
}

/// Declarations of a chain `%t{depth}` of one-element arrays of `%uint`,
/// its constant `%v{depth}`, and an array `%mid` of 4096 of them.
fn chain(depth: usize) -> String {
    let mut decls = String::from("%c4096 = OpConstant %uint 4096\n%v0 = OpConstant %uint 7\n");
    for level in 1..=depth {
        let below = if level == 1 {
            String::from("%uint")
        } else {
            format!("%t{}", level - 1)
        };
        let _ = writeln!(
            decls,
            "%t{level} = OpTypeArray {below} %one\n%v{level} = OpConstantComposite %t{level} %v{}",
            level - 1
        );
    }
    let _ = writeln!(decls, "%mid = OpTypeArray %t{depth} %c4096");
    decls
}

#[test]
fn the_parts_of_constants_laid_out_are_held_to_their_budget() {
    let shader = |count: usize| {
        let mut decls = chain(250);
        let mut body = String::new();
        let parts = " %v250".repeat(4096);
        for k in 0..count {
            let _ = writeln!(decls, "%m{k} = OpConstantComposite %mid{parts}");
            let _ = writeln!(body, "%x{k} = OpCopyObject %mid %m{k}");
        }
        body.push_str("OpReturn");
        lowered(&compute(&decls, &body), "main")
    };
    shader(4).expect("a million parts of each of four");
    assert_eq!(
        shader(17).err(),
        Some(Fault::Budget),
        "past sixteen million parts, though only 70 thousand words"
    );
}

#[test]
fn values_of_no_words_build_nothing_however_often_they_are_inlined() {
    let members = " %empty".repeat(16383);
    let decls = format!("%empty = OpTypeStruct\n%wide = OpTypeStruct{members}\n%e = OpConstantNull %empty\n%wfn = OpTypeFunction %wide");
    let parts = " %e".repeat(16383);
    let mut body = String::new();
    for k in 0..300 {
        let _ = writeln!(body, "%r{k} = OpFunctionCall %wide %build");
    }
    body.push_str("OpReturn\nOpFunctionEnd\n%build = OpFunction %wide None %wfn\n%b = OpLabel\n");
    let _ = write!(
        body,
        "%made = OpCompositeConstruct %wide{parts}\nOpReturnValue %made"
    );
    lowered(&compute(&decls, &body), "main").expect("five million copies of nothing, never made");
}

#[test]
fn a_call_s_result_of_no_words_is_a_value_like_any_other() {
    let decls = "%empty = OpTypeStruct\n%efn = OpTypeFunction %empty\n%e = OpConstantNull %empty\n%local = OpTypePointer Function %empty";
    let body = "%v = OpVariable %local Function\n%r = OpFunctionCall %empty %make\n%c = OpCopyObject %empty %r\nOpStore %v %r\nOpReturn\nOpFunctionEnd\n%make = OpFunction %empty None %efn\n%m = OpLabel\nOpReturnValue %e";
    lowered(&compute(decls, body), "main").expect("lowered");
}

#[test]
fn calls_one_after_another_share_their_callees_private_words() {
    let decls = "%c256 = OpConstant %uint 256\n%big = OpTypeArray %uint %c256\n%local = OpTypePointer Function %big\n%local_word = OpTypePointer Function %uint";
    let mut body = String::new();
    for k in 0..16 {
        let _ = writeln!(body, "%r{k} = OpFunctionCall %void %helper");
    }
    body.push_str("OpReturn\nOpFunctionEnd\n%helper = OpFunction %void None %fn\n%h = OpLabel\n%a = OpVariable %local Function\n%p = OpAccessChain %local_word %a %one\nOpStore %p %one\nOpReturn");
    let shader = lowered(&compute(decls, &body), "main").expect("lowered");
    assert_eq!(
        shader.private_words, 256,
        "one call's array at a time, not sixteen"
    );
}

#[test]
fn every_zero_value_shares_the_one_run_whatever_its_type() {
    let mut decls = String::from("%c65536 = OpConstant %uint 65536\n");
    let mut body = String::new();
    for k in 0..64 {
        // Each a type of its own, so no two nulls are the same constant.
        let _ = writeln!(
            decls,
            "%a{k} = OpTypeArray %uint %c65536\n%n{k} = OpConstantNull %a{k}"
        );
        let _ = writeln!(body, "%x{k} = OpCopyObject %a{k} %n{k}");
    }
    body.push_str("OpReturn");
    let shader = lowered(&compute(&decls, &body), "main").expect("lowered");
    assert!(
        shader.constants.len() < 2 * 65536 + 64,
        "{} words for 64 zero values of 65536 words",
        shader.constants.len()
    );
}

#[test]
fn a_type_s_explicit_layout_is_planned_once_however_often_it_is_loaded() {
    let mut loads = String::new();
    for k in 0..256 {
        let _ = writeln!(loads, "%l{k} = OpLoad %block %buf");
    }
    let text = format!(
        r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %buf
OpExecutionMode %main LocalSize 1 1 1
OpDecorate %buf DescriptorSet 0
OpDecorate %buf Binding 0
OpDecorate %block Block
OpMemberDecorate %block 0 Offset 0
OpMemberDecorate %block 1 Offset 16
OpMemberDecorate %inner 0 Offset 0
OpMemberDecorate %inner 1 Offset 4
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%zero = OpConstant %uint 0
%inner = OpTypeStruct %uint %uint
%block = OpTypeStruct %inner %inner
%block_ptr = OpTypePointer StorageBuffer %block
%buf = OpVariable %block_ptr StorageBuffer
%main = OpFunction %void None %fn
%entry = OpLabel
{loads}OpReturn
OpFunctionEnd
"#
    );
    let shader = lowered(&text, "main").expect("lowered");
    assert_eq!(shader.scalars.len(), 4, "one plan's four scalars");
}

#[test]
fn the_operands_each_inlined_instance_walks_are_held_to_their_budget() {
    let shader = |calls: usize| {
        let decls = "%empty = OpTypeStruct\n%c65532 = OpConstant %uint 65532\n%row = OpTypeArray %empty %c65532\n%e = OpConstantNull %empty";
        let parts = " %e".repeat(65532);
        let mut body = String::new();
        for k in 0..calls {
            let _ = writeln!(body, "%r{k} = OpFunctionCall %void %leaf");
        }
        body.push_str("OpReturn\nOpFunctionEnd\n%leaf = OpFunction %void None %fn\n%l = OpLabel\n");
        let _ = write!(body, "%built = OpCompositeConstruct %row{parts}\nOpReturn");
        lowered(&compute(decls, &body), "main")
    };
    shader(100).expect("six and a half million operands of nothing");
    assert_eq!(
        shader(130).err(),
        Some(Fault::Budget),
        "past eight million, though each builds nothing"
    );
}

/// A compute shader `main` over a storage buffer of items, each a word and a
/// pair of words, whose entry block's body is `body`.
fn over_items(body: &str) -> String {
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
OpMemberDecorate %item 0 Offset 0
OpMemberDecorate %item 1 Offset 8
OpDecorate %items ArrayStride 16
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%v2uint = OpTypeVector %uint 2
%v3uint = OpTypeVector %uint 3
%zero = OpConstant %uint 0
%one = OpConstant %uint 1
%item = OpTypeStruct %uint %v2uint
%items = OpTypeRuntimeArray %item
%block = OpTypeStruct %items
%block_ptr = OpTypePointer StorageBuffer %block
%uint_ptr = OpTypePointer StorageBuffer %uint
%gid_ptr = OpTypePointer Input %v3uint
%gid = OpVariable %gid_ptr Input
%buf = OpVariable %block_ptr StorageBuffer
%main = OpFunction %void None %fn
%entry = OpLabel
%id = OpLoad %v3uint %gid
%x = OpCompositeExtract %uint %id 0
{body}
OpReturn
OpFunctionEnd
"#
    )
}

#[test]
fn a_chain_takes_no_step_of_no_bytes_and_one_for_bytes_in_a_row() {
    // `buf.items[x].pair.y`: member 0, an index, member 1, component 1.
    let text = over_items(
        "%p = OpAccessChain %uint_ptr %buf %zero %x %one %one\n%v = OpLoad %uint %p\nOpStore %p %v",
    );
    let shader = lowered(&text, "main").expect("lowered");
    let steps = chained(&shader);
    assert!(
        matches!(steps, [Step::Index { stride: 16, .. }, Step::Bytes(12)]),
        "the index, then the pair's offset and the component's as one: {steps:?}"
    );
}

/// The steps of the first chain `shader` makes.
fn chained(shader: &Shader) -> &[Step] {
    insts(shader)
        .find_map(|inst| match inst {
            Inst::Chain {
                steps: (first, last),
                ..
            } => shader.steps.get(*first as usize..*last as usize),
            _ => None,
        })
        .expect("the chain")
}

/// A list in a buffer is stepped through as far as it is declared, and as far
/// as a pointer's offset holds the bytes of its elements.
#[test]
fn a_list_in_a_buffer_is_stepped_through_no_further_than_its_length() {
    let through = |list: &str| {
        let text = over_items(
            "%p = OpAccessChain %uint_ptr %buf %zero %x %zero\n%v = OpLoad %uint %p\nOpStore %p %v",
        )
        .replace("%items = OpTypeRuntimeArray %item", list);
        let shader = lowered(&text, "main").expect("lowered");
        match chained(&shader) {
            [Step::Index { stride, length, .. }] => (*stride, *length),
            steps => panic!("one step through the list: {steps:?}"),
        }
    };
    let listed = |length: u32| {
        through(&format!(
            "%length = OpConstant %uint {length}\n%items = OpTypeArray %item %length"
        ))
    };
    assert_eq!(through("%items = OpTypeRuntimeArray %item"), (16, None));
    assert_eq!(listed(4), (16, Some(4)));
    assert_eq!(listed(1 << 28), (16, Some(1 << 28)));
    assert_eq!(listed((1 << 28) + 1), (16, Some(1 << 28)));
    assert_eq!(listed(u32::MAX), (16, Some(1 << 28)));
}

#[test]
fn chains_folding_to_one_pointer_share_its_constant() {
    let once = "%p = OpAccessChain %uint_ptr %buf %zero %zero %one %one\n%v = OpLoad %uint %p\nOpStore %p %v";
    let twice = format!(
        "{once}\n%q = OpAccessChain %uint_ptr %buf %zero %zero %one %one\n%w = OpLoad %uint %q\nOpStore %q %w"
    );
    let constants = |body: &str| {
        let shader = lowered(&over_items(body), "main").expect("lowered");
        let chained = insts(&shader).any(|inst| matches!(inst, Inst::Chain { .. }));
        assert!(!chained, "each chain folded to a constant");
        shader.constants.len()
    };
    assert_eq!(constants(&twice), constants(once));
}

#[test]
fn loads_of_one_type_laid_out_alike_share_one_plan() {
    // A local, and a matrix a buffer's member lays out by its own stride.
    let module = |loads: usize| {
        let mut body = String::new();
        for k in 0..loads {
            let _ = writeln!(
                body,
                "%l{k} = OpLoad %uint %local\n%pm{k} = OpAccessChain %mat_ptr %mbuf %zero\n%m{k} = OpLoad %mat2 %pm{k}"
            );
        }
        format!(
            r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %mbuf
OpExecutionMode %main LocalSize 1 1 1
OpDecorate %mbuf DescriptorSet 0
OpDecorate %mbuf Binding 0
OpDecorate %mblock Block
OpMemberDecorate %mblock 0 Offset 0
OpMemberDecorate %mblock 0 ColMajor
OpMemberDecorate %mblock 0 MatrixStride 16
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%float = OpTypeFloat 32
%v2float = OpTypeVector %float 2
%mat2 = OpTypeMatrix %v2float 2
%zero = OpConstant %uint 0
%mblock = OpTypeStruct %mat2
%mblock_ptr = OpTypePointer StorageBuffer %mblock
%mat_ptr = OpTypePointer StorageBuffer %mat2
%fn_uint = OpTypePointer Function %uint
%mbuf = OpVariable %mblock_ptr StorageBuffer
%main = OpFunction %void None %fn
%entry = OpLabel
%local = OpVariable %fn_uint Function
OpStore %local %zero
{body}OpReturn
OpFunctionEnd
"#
        )
    };
    let tables = |loads: usize| {
        let shader = lowered(&module(loads), "main").expect("lowered");
        (shader.plans.len(), shader.scalars.len())
    };
    assert_eq!(tables(3), tables(1), "each load's plan made once");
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

/// The words each copy of `shader` moves, in order.
fn copies(shader: &Shader) -> Vec<u32> {
    insts(shader)
        .filter_map(|inst| match inst {
            Inst::Copy { words, .. } => Some(*words),
            _ => None,
        })
        .collect()
}

#[test]
fn components_and_runs_of_them_are_read_where_they_lie() {
    let read = |body: &str| {
        let text = over_ids("", body);
        copies(&lowered(&text, "main").expect("lowered"))
    };
    let components = "%x = OpCompositeExtract %uint %id 0\n%y = OpCompositeExtract %uint %id 2\n%result = OpIAdd %uint %x %y";
    assert_eq!(read(components), [], "components read in place");
    let run = "%yz = OpVectorShuffle %v2uint %id %id 1 2\n%result = OpCompositeExtract %uint %yz 1";
    assert_eq!(read(run), [], "a run of one source");
    let overlapping = "%xy = OpVectorShuffle %v2uint %id %id 0 1\n%yz = OpVectorShuffle %v2uint %id %id 1 2\n%v = OpCompositeConstruct %v4uint %xy %yz\n%result = OpCompositeExtract %uint %v 3";
    assert_eq!(
        read(overlapping),
        [2, 2],
        "one register's parts, not in order"
    );
    let wrapped =
        "%zx = OpVectorShuffle %v2uint %id %id 2 3\n%result = OpCompositeExtract %uint %zx 1";
    assert_eq!(read(wrapped), [1, 1], "a run never wraps round its source");
    let across = "%twice = OpIAdd %v3uint %id %id\n%xy = OpVectorShuffle %v2uint %id %twice 0 4\n%result = OpCompositeExtract %uint %xy 1";
    assert_eq!(
        read(across),
        [1, 1],
        "a run never crosses from one source to the next"
    );
    let swapped =
        "%zy = OpVectorShuffle %v2uint %id %id 2 1\n%result = OpCompositeExtract %uint %zy 0";
    assert_eq!(read(swapped), [1, 1], "no run");
    let spread =
        "%xxy = OpVectorShuffle %v3uint %id %id 0 0 1\n%result = OpCompositeExtract %uint %xxy 2";
    assert_eq!(read(spread), [1, 2], "a pick, then a run");
    let rebuilt = "%x = OpCompositeExtract %uint %id 0\n%y = OpCompositeExtract %uint %id 1\n%z = OpCompositeExtract %uint %id 2\n%v = OpCompositeConstruct %v3uint %x %y %z\n%result = OpCompositeExtract %uint %v 2";
    assert_eq!(read(rebuilt), [], "rebuilt from its own words in order");
}

#[test]
fn a_part_of_a_large_composite_is_copied_out() {
    let decls = "%c32 = OpConstant %uint 32\n%arr = OpTypeArray %uint %c32\n%fn_arr = OpTypePointer Function %arr";
    let body = "%x = OpCompositeExtract %uint %id 0\n%filled = OpCompositeConstruct %arr";
    let mut body = String::from(body);
    for _ in 0..32 {
        body.push_str(" %x");
    }
    body.push_str("\n%result = OpCompositeExtract %uint %filled 7");
    let shader = lowered(&over_ids(decls, &body), "main").expect("lowered");
    assert_eq!(
        copies(&shader),
        [1; 33],
        "the construction's own words, then the one part copied out"
    );
}

/// A float narrowing decorated `FPRoundingMode RTZ` lowers to the toward-zero
/// conversion, and one decorated `RTE`, or not at all, to nearest.
#[test]
fn a_narrowing_rounds_as_its_rounding_mode_says() {
    let text = |decoration: &str| {
        format!(
            r#"OpCapability Shader
OpCapability Float16
OpCapability StorageBuffer16BitAccess
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %buf %src
OpExecutionMode %main LocalSize 1 1 1
OpDecorate %buf DescriptorSet 0
OpDecorate %buf Binding 0
OpDecorate %src DescriptorSet 0
OpDecorate %src Binding 1
OpDecorate %block Block
OpDecorate %floats Block
OpMemberDecorate %block 0 Offset 0
OpMemberDecorate %floats 0 Offset 0
OpDecorate %halves ArrayStride 2
{decoration}
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%float = OpTypeFloat 32
%half = OpTypeFloat 16
%halves = OpTypeRuntimeArray %half
%block = OpTypeStruct %halves
%floats = OpTypeStruct %float
%sb_block = OpTypePointer StorageBuffer %block
%sb_floats = OpTypePointer StorageBuffer %floats
%buf = OpVariable %sb_block StorageBuffer
%src = OpVariable %sb_floats StorageBuffer
%sb_half = OpTypePointer StorageBuffer %half
%sb_float = OpTypePointer StorageBuffer %float
%zero = OpConstant %uint 0
%main = OpFunction %void None %fn
%entry = OpLabel
%q = OpAccessChain %sb_float %src %zero
%x = OpLoad %float %q
%p = OpAccessChain %sb_half %buf %zero %zero
%narrow = OpFConvert %half %x
OpStore %p %narrow
OpReturn
OpFunctionEnd
"#
        )
    };
    let conversion = |decoration: &str| {
        let shader = lowered(&text(decoration), "main").expect("lowered");
        let op = insts(&shader).find_map(|inst| match inst {
            Inst::Convert { op, .. } => Some(*op),
            _ => None,
        });
        op
    };
    assert_eq!(
        conversion("OpDecorate %narrow FPRoundingMode RTZ"),
        Some(Conv::FloatTowardZero)
    );
    assert_eq!(
        conversion("OpDecorate %narrow FPRoundingMode RTE"),
        Some(Conv::Float)
    );
    assert_eq!(conversion(""), Some(Conv::Float));
}

#[test]
fn the_lanes_a_back_end_runs_together_decide_whether_the_workgroup_id_is_theirs() {
    let text = r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %wid %buf
OpExecutionMode %main LocalSize 8 1 1
OpDecorate %wid BuiltIn WorkgroupId
OpDecorate %buf DescriptorSet 0
OpDecorate %buf Binding 0
OpDecorate %block Block
OpMemberDecorate %block 0 Offset 0
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%v3uint = OpTypeVector %uint 3
%zero = OpConstant %uint 0
%in_v3 = OpTypePointer Input %v3uint
%wid = OpVariable %in_v3 Input
%block = OpTypeStruct %uint
%block_ptr = OpTypePointer StorageBuffer %block
%uint_ptr = OpTypePointer StorageBuffer %uint
%buf = OpVariable %block_ptr StorageBuffer
%main = OpFunction %void None %fn
%entry = OpLabel
%w = OpLoad %v3uint %wid
%x = OpCompositeExtract %uint %w 0
%p = OpAccessChain %uint_ptr %buf %zero
OpStore %p %x
OpReturn
OpFunctionEnd
"#;
    let read = |lanes| {
        let shader = lowered_as(text, "main", lanes).expect("lowered");
        let given = shader
            .given
            .iter()
            .find(|given| given.which == Builtin::WorkgroupId)
            .expect("the workgroup's id given")
            .root;
        let loaded = insts(&shader)
            .find_map(|inst| match inst {
                Inst::Load { dst, root, .. } if *root == given => Some(*dst),
                _ => None,
            })
            .expect("its load");
        (given, loaded.is_uniform())
    };
    assert!(matches!(
        read(Lanes::OneWorkgroup),
        (Root::Shared { words: 3, .. }, true)
    ));
    assert!(matches!(
        read(Lanes::ManyWorkgroups),
        (Root::Private { words: 3, .. }, false)
    ));
}

#[test]
fn an_edge_s_phi_copies_are_one_parallel_move_its_back_end_sequences() {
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
    let shader = lowered(&compute("", body), "main").expect("lowered");
    let swap = shader
        .blocks
        .iter()
        .find_map(|block| match &block.term {
            Term::Branch(edge) if edge.copies.iter().all(|copy| !copy.from.is_constant()) => {
                Some(&edge.copies)
            }
            _ => None,
        })
        .expect("the back edge");
    assert_eq!(swap.len(), 2, "{swap:?}");
    assert_eq!(
        (swap[0].from, swap[0].to),
        (swap[1].to, swap[1].from),
        "a cycle left whole, as no back end's places are known here"
    );
    assert_eq!(shader.loops.len(), 1);
}

#[test]
fn a_switch_s_cases_are_sorted_by_their_literals() {
    let body = "%var = OpVariable %slot Function
%which = OpLoad %uint %var
OpSelectionMerge %m None
OpSwitch %which %m 5 %a 1 %b 3 %c
%a = OpLabel
OpBranch %m
%b = OpLabel
OpBranch %m
%c = OpLabel
OpBranch %m
%m = OpLabel
OpReturn";
    let decls = "%slot = OpTypePointer Function %uint";
    let shader = lowered(&compute(decls, body), "main").expect("lowered");
    let cases = shader
        .blocks
        .iter()
        .find_map(|block| match &block.term {
            Term::Switch { cases, .. } => Some(cases.clone()),
            _ => None,
        })
        .expect("the switch");
    // The edges in the order the switch names their blocks, the default's
    // first.
    assert_eq!(cases, [(1, 2), (3, 3), (5, 1)]);
}
