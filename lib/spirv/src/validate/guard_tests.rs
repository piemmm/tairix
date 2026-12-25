//! The guard held to what it promises: every dynamic index into bounded
//! memory clamped, in every place a block may stand, every module it writes
//! admitted again and confirmed, and nothing changed where nothing needs it.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

use super::{note, GuardError, Guarded};
use crate::assemble::{admit, admit_folded, admit_version};
use crate::enumerant::Capability;
use crate::{Admitted, Op, Version, MAX_NESTING};

const V1_3: Version = Version { major: 1, minor: 3 };

/// `cases`, each fifth of them interpreted: admitting and guarding a module
/// costs seconds there.
pub(super) fn sampled<T>(cases: impl IntoIterator<Item = T>) -> impl Iterator<Item = T> {
    cases.into_iter().step_by(if cfg!(miri) { 5 } else { 1 })
}

/// The declarations every module here shares, its entry point's interface
/// as `interface` lists it.
fn head(capabilities: &str, interface: &str) -> String {
    format!(
        r#"OpCapability Shader
{capabilities}
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %gid {interface}
OpExecutionMode %main LocalSize 4 1 1
OpDecorate %gid BuiltIn GlobalInvocationId
OpDecorate %out DescriptorSet 0
OpDecorate %out Binding 0
OpDecorate %block Block
OpMemberDecorate %block 0 Offset 0
OpDecorate %words ArrayStride 4
OpDecorate %push Block
OpMemberDecorate %push 0 Offset 0
OpDecorate %pc_words ArrayStride 4
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%uint = OpTypeInt 32 0
%float = OpTypeFloat 32
%v4float = OpTypeVector %float 4
%v3uint = OpTypeVector %uint 3
%c0 = OpConstant %uint 0
%c1 = OpConstant %uint 1
%c2 = OpConstant %uint 2
%c3 = OpConstant %uint 3
%c4 = OpConstant %uint 4
%c8 = OpConstant %uint 8
%workgroup = OpConstant %uint 2
%relaxed = OpConstant %uint 0
%arr4 = OpTypeArray %uint %c4
%arr8 = OpTypeArray %uint %c8
%vecs = OpTypeArray %v4float %c3
%pair = OpTypeArray %uint %c2
%pairs = OpTypeArray %pair %c3
%mat = OpTypeMatrix %v4float 4
%pc_words = OpTypeArray %uint %c4
%push = OpTypeStruct %pc_words
%words = OpTypeRuntimeArray %uint
%block = OpTypeStruct %words
%out_ptr = OpTypePointer StorageBuffer %block
%word_ptr = OpTypePointer StorageBuffer %uint
%gid_ptr = OpTypePointer Input %v3uint
%fn_arr4 = OpTypePointer Function %arr4
%fn_uint = OpTypePointer Function %uint
%priv_vecs = OpTypePointer Private %vecs
%priv_v4 = OpTypePointer Private %v4float
%priv_float = OpTypePointer Private %float
%wg_arr8 = OpTypePointer Workgroup %arr8
%wg_uint = OpTypePointer Workgroup %uint
%fn_pairs = OpTypePointer Function %pairs
%fn_pair = OpTypePointer Function %pair
%fn_mat = OpTypePointer Function %mat
%fn_v4 = OpTypePointer Function %v4float
%pc_ptr = OpTypePointer PushConstant %push
%pc_uint = OpTypePointer PushConstant %uint
%gid = OpVariable %gid_ptr Input
%out = OpVariable %out_ptr StorageBuffer
%pc = OpVariable %pc_ptr PushConstant
%shared = OpVariable %wg_arr8 Workgroup
%private = OpVariable %priv_vecs Private
"#
    )
}

/// What a module of `version` lists in its interface: before 1.4, only its
/// inputs and outputs.
const fn interface(version: Version) -> &'static str {
    if version.minor >= 4 {
        "%out %pc %shared %private"
    } else {
        ""
    }
}

/// Every kind of access the pass bounds, each through a dynamic index.
fn accesses(version: Version) -> String {
    let mut text = head("", interface(version));
    text.push_str(
        r"%main = OpFunction %void None %fn
%entry = OpLabel
%local = OpVariable %fn_arr4 Function
%pairs_var = OpVariable %fn_pairs Function
%mat_var = OpVariable %fn_mat Function
%gidv = OpLoad %v3uint %gid
%i = OpCompositeExtract %uint %gidv 0
%lp = OpAccessChain %fn_uint %local %i
OpStore %lp %c3
%lv = OpLoad %uint %lp
%pv = OpAccessChain %priv_v4 %private %i
%v = OpLoad %v4float %pv
%pf = OpInBoundsAccessChain %priv_float %pv %i
%f = OpLoad %float %pf
%pf2 = OpCopyObject %priv_float %pf
OpStore %pf2 %f
%pp = OpAccessChain %fn_pair %pairs_var %i
%pair_v = OpLoad %pair %pp
%pp0 = OpAccessChain %fn_pair %pairs_var %c0
OpStore %pp0 %pair_v
%mc = OpAccessChain %fn_v4 %mat_var %i
%col = OpLoad %v4float %mc
%wp = OpAccessChain %wg_uint %shared %i
%old = OpAtomicIAdd %uint %wp %workgroup %relaxed %c1
OpAtomicStore %wp %workgroup %relaxed %old
%pcp = OpAccessChain %pc_uint %pc %c0 %i
%pcv = OpLoad %uint %pcp
OpCopyMemory %lp %pcp
%l0 = OpAccessChain %fn_uint %local %c0
OpCopyMemory %l0 %lp
OpCopyMemory %pp %pp0
%e = OpVectorExtractDynamic %float %col %i
%w = OpVectorInsertDynamic %v4float %v %e %i
%op = OpAccessChain %word_ptr %out %c0 %i
OpStore %op %pcv
OpReturn
OpFunctionEnd
",
    );
    text
}

/// Guarded accesses in every place a block may stand: a loop header, a
/// single-block loop, a selection header storing twice before the branch
/// whose merge's phi names it, a switch header, and a case falling through.
fn shapes(version: Version) -> String {
    let mut text = head("", interface(version));
    text.push_str(
        r"%main = OpFunction %void None %fn
%entry = OpLabel
%local = OpVariable %fn_arr4 Function
%gidv = OpLoad %v3uint %gid
%i = OpCompositeExtract %uint %gidv 0
OpBranch %loop
%loop = OpLabel
%n = OpPhi %uint %c0 %entry %next %continue
%hp = OpAccessChain %fn_uint %local %n
OpStore %hp %n
%more = OpULessThan %bool %n %c8
OpLoopMerge %after %continue None
OpBranchConditional %more %body %after
%body = OpLabel
OpBranch %continue
%continue = OpLabel
%cp = OpAccessChain %fn_uint %local %n
OpStore %cp %c2
%next = OpIAdd %uint %n %c1
OpBranch %loop
%after = OpLabel
OpBranch %single
%single = OpLabel
%m = OpPhi %uint %c0 %after %m1 %single
%sp = OpAccessChain %fn_uint %local %m
OpStore %sp %m
%m1 = OpIAdd %uint %m %c1
%again = OpULessThan %bool %m1 %c8
OpLoopMerge %done %single None
OpBranchConditional %again %single %done
%done = OpLabel
%sel_p = OpAccessChain %fn_uint %local %i
OpStore %sel_p %c1
%sel_q = OpAccessChain %fn_uint %local %m1
OpStore %sel_q %c2
%odd = OpULessThan %bool %i %c2
OpSelectionMerge %joined None
OpBranchConditional %odd %then %joined
%then = OpLabel
OpBranch %joined
%joined = OpLabel
%which = OpPhi %uint %c1 %then %c2 %done
%sw_p = OpAccessChain %fn_uint %local %which
OpStore %sw_p %c3
OpSelectionMerge %switched None
OpSwitch %i %switched 0 %case0 1 %case1
%case0 = OpLabel
%c0p = OpAccessChain %fn_uint %local %i
OpStore %c0p %c0
OpBranch %case1
%case1 = OpLabel
OpBranch %switched
%switched = OpLabel
OpReturn
OpFunctionEnd
",
    );
    text
}

/// `text` admitted as `version`.
fn admitted(text: &str, version: Version) -> Admitted {
    admit_folded(text, version).unwrap_or_else(|refusal| panic!("{refusal:?} in\n{text}"))
}

/// `text`, which needs the pass, guarded.
fn guard(text: &str, version: Version) -> Guarded {
    assert!(
        Guarded::new(admitted(text, version)).is_none(),
        "unguarded, the module does not pass the check"
    );
    admitted(text, version)
        .guarded()
        .unwrap_or_else(|error| panic!("{error:?} guarding\n{text}"))
}

#[test]
fn every_kind_of_access_is_bounded_at_every_version() {
    for version in [V1_3, Version::NEWEST] {
        guard(&accesses(version), version);
    }
}

#[test]
fn every_place_a_block_may_stand_is_split_as_the_validator_admits() {
    for version in [V1_3, Version::NEWEST] {
        guard(&shapes(version), version);
    }
}

/// A module nothing of which the pass writes, once it is folded.
fn plain() -> String {
    let mut text = head("", interface(Version::NEWEST));
    text.push_str(
        r"%main = OpFunction %void None %fn
%entry = OpLabel
%local = OpVariable %fn_arr4 Function
%gidv = OpLoad %v3uint %gid
%i = OpCompositeExtract %uint %gidv 0
%lp = OpAccessChain %fn_uint %local %c3
%lv = OpLoad %uint %lp
%op = OpAccessChain %word_ptr %out %c0 %i
OpStore %op %lv
OpReturn
OpFunctionEnd
",
    );
    text
}

#[test]
fn a_module_needing_nothing_is_kept_as_it_stands() {
    let source = admitted(&plain(), Version::NEWEST);
    let bytes = source.module().bytes().to_vec();
    let guarded = source.guarded().expect("guarded");
    assert_eq!(guarded.admitted().module().bytes(), bytes.as_slice());
}

/// What a fold evaluates or defines, one a host would answer its own way, is
/// refused before anything else is asked of the module.
#[test]
fn a_module_not_folded_is_refused_as_such() {
    let folded = accesses(Version::NEWEST);
    let sized = folded.replacen(
        "%c1 = OpConstant %uint 1",
        "%c1 = OpSpecConstant %uint 1",
        1,
    );
    let read = folded.replacen(
        "%lv = OpLoad %uint %lp",
        "%lv = OpLoad %uint %lp\n%nothing = OpUndef %uint",
        1,
    );
    for text in [folded, sized, read] {
        let unfolded = admit_version(&text, Version::NEWEST).expect("admitted");
        assert_eq!(unfolded.guarded().err(), Some(GuardError::Unfolded));
        assert!(admitted(&text, Version::NEWEST).guarded().is_ok());
    }
    let unfolded = admit_version(&plain(), Version::NEWEST).expect("admitted");
    assert!(
        Guarded::new(unfolded).is_none(),
        "nor believed as it stands"
    );
    assert!(Guarded::new(admitted(&plain(), Version::NEWEST)).is_some());
}

#[test]
fn the_pass_writes_one_module_for_one_input() {
    let text = accesses(V1_3);
    let first = admitted(&text, V1_3).guarded().expect("guarded");
    let second = admitted(&text, V1_3).guarded().expect("guarded");
    assert_eq!(
        first.admitted().module().bytes(),
        second.admitted().module().bytes()
    );
}

/// A 16-bit index into 16-bit push constants a module may only move: the
/// index widened, so its arithmetic needs nothing, and the value selected,
/// which does.
#[test]
fn narrow_data_gains_the_arithmetic_capability_it_is_selected_with() {
    for version in [V1_3, Version::NEWEST] {
        let entry = if version.minor >= 4 { "%pc %out" } else { "" };
        let text = format!(
            r#"OpCapability Shader
OpCapability StoragePushConstant16
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" {entry}
OpExecutionMode %main LocalSize 1 1 1
OpDecorate %push Block
OpMemberDecorate %push 0 Offset 0
OpMemberDecorate %push 1 Offset 8
OpDecorate %halves ArrayStride 2
OpDecorate %out DescriptorSet 0
OpDecorate %out Binding 0
OpDecorate %block Block
OpMemberDecorate %block 0 Offset 0
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%float = OpTypeFloat 32
%half = OpTypeFloat 16
%ushort = OpTypeInt 16 0
%c0 = OpConstant %uint 0
%c1 = OpConstant %uint 1
%c4 = OpConstant %uint 4
%halves = OpTypeArray %half %c4
%push = OpTypeStruct %halves %ushort
%block = OpTypeStruct %float
%pc_ptr = OpTypePointer PushConstant %push
%pc_half = OpTypePointer PushConstant %half
%pc_ushort = OpTypePointer PushConstant %ushort
%out_ptr = OpTypePointer StorageBuffer %block
%out_float = OpTypePointer StorageBuffer %float
%pc = OpVariable %pc_ptr PushConstant
%out = OpVariable %out_ptr StorageBuffer
%main = OpFunction %void None %fn
%entry = OpLabel
%ip = OpAccessChain %pc_ushort %pc %c1
%i = OpLoad %ushort %ip
%hp = OpAccessChain %pc_half %pc %c0 %i
%h = OpLoad %half %hp
%f = OpFConvert %float %h
%op = OpAccessChain %out_float %out %c0
OpStore %op %f
OpReturn
OpFunctionEnd
"#
        );
        let source = admitted(&text, version);
        assert!(source
            .capabilities()
            .binary_search(&Capability::FLOAT16)
            .is_err());
        let guarded = guard(&text, version);
        let capabilities = guarded.admitted().capabilities();
        assert!(capabilities.binary_search(&Capability::FLOAT16).is_ok());
        assert!(capabilities.binary_search(&Capability::INT16).is_err());
    }
}

/// A module with no Boolean and no 32-bit integer: the pass declares both.
#[test]
fn the_types_a_module_lacks_are_declared() {
    let entry = "%pc %private";
    let text = format!(
        r#"OpCapability Shader
OpCapability Int64
OpCapability Int16
OpCapability StoragePushConstant16
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" {entry}
OpExecutionMode %main LocalSize 1 1 1
OpDecorate %push Block
OpMemberDecorate %push 0 Offset 0
%void = OpTypeVoid
%fn = OpTypeFunction %void
%ulong = OpTypeInt 64 0
%ushort = OpTypeInt 16 0
%zero = OpConstant %ulong 0
%one = OpConstant %ulong 1
%four = OpConstant %ulong 4
%longs = OpTypeArray %ulong %four
%push = OpTypeStruct %ushort
%pc_ptr = OpTypePointer PushConstant %push
%pc_ushort = OpTypePointer PushConstant %ushort
%priv_ptr = OpTypePointer Private %longs
%priv_ulong = OpTypePointer Private %ulong
%pc = OpVariable %pc_ptr PushConstant
%private = OpVariable %priv_ptr Private
%main = OpFunction %void None %fn
%entry = OpLabel
%ip = OpAccessChain %pc_ushort %pc %zero
%i = OpLoad %ushort %ip
%p = OpAccessChain %priv_ulong %private %i
OpStore %p %one
%wide = OpUConvert %ulong %i
%q = OpAccessChain %priv_ulong %private %wide
%v = OpLoad %ulong %q
OpStore %p %v
OpReturn
OpFunctionEnd
"#
    );
    guard(&text, Version::NEWEST);
}

/// A module indexing a private array by `index`, computed in `body` from a
/// push-constant word `%x` and a second `%y`.
fn computed(body: &str, index: &str) -> String {
    format!(
        r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %pc %private
OpExecutionMode %main LocalSize 1 1 1
OpDecorate %push Block
OpMemberDecorate %push 0 Offset 0
OpMemberDecorate %push 1 Offset 4
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%uint = OpTypeInt 32 0
%int = OpTypeInt 32 1
%c0 = OpConstant %uint 0
%c1 = OpConstant %uint 1
%c2 = OpConstant %uint 2
%c3 = OpConstant %uint 3
%c4 = OpConstant %uint 4
%c5 = OpConstant %uint 5
%words = OpTypeArray %uint %c4
%push = OpTypeStruct %uint %uint
%pc_ptr = OpTypePointer PushConstant %push
%pc_uint = OpTypePointer PushConstant %uint
%priv_ptr = OpTypePointer Private %words
%priv_uint = OpTypePointer Private %uint
%pc = OpVariable %pc_ptr PushConstant
%private = OpVariable %priv_ptr Private
%main = OpFunction %void None %fn
%entry = OpLabel
%xp = OpAccessChain %pc_uint %pc %c0
%x = OpLoad %uint %xp
%yp = OpAccessChain %pc_uint %pc %c1
%y = OpLoad %uint %yp
{body}
%p = OpAccessChain %priv_uint %private {index}
OpStore %p %c1
OpReturn
OpFunctionEnd
"#
    )
}

#[test]
fn the_check_believes_a_clamp_whoever_wrote_it_and_nothing_less() {
    let clamp =
        |compare: &str, select: &str| computed(&format!("%below = {compare}\n%k = {select}"), "%k");
    let honest = clamp("OpULessThan %bool %x %c4", "OpSelect %uint %below %x %c3");
    assert!(Guarded::new(admitted(&honest, Version::NEWEST)).is_some());
    let forged = [
        (
            "a bound past the level",
            clamp("OpULessThan %bool %x %c5", "OpSelect %uint %below %x %c4"),
        ),
        (
            "a last element short of the bound",
            clamp("OpULessThan %bool %x %c4", "OpSelect %uint %below %x %c2"),
        ),
        (
            "a signed comparison",
            clamp("OpSLessThan %bool %x %c4", "OpSelect %uint %below %x %c3"),
        ),
        (
            "another value compared",
            clamp("OpULessThan %bool %y %c4", "OpSelect %uint %below %x %c3"),
        ),
        (
            "the choices swapped",
            clamp("OpULessThan %bool %x %c4", "OpSelect %uint %below %c3 %x"),
        ),
        ("an unclamped index", computed("", "%x")),
    ];
    for (forgery, text) in forged {
        assert!(
            Guarded::new(admitted(&text, Version::NEWEST)).is_none(),
            "{forgery} is believed"
        );
    }
}

/// An access of a buffer in `body`: a storage buffer's list of four, matrix and
/// run-time list, and a uniform buffer's list of vectors, by the words `%i`
/// and `%j`.
fn buffers(body: &str) -> String {
    format!(
        r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %pc %store %given
OpExecutionMode %main LocalSize 1 1 1
OpDecorate %push Block
OpMemberDecorate %push 0 Offset 0
OpMemberDecorate %push 1 Offset 4
OpDecorate %store DescriptorSet 0
OpDecorate %store Binding 0
OpDecorate %given DescriptorSet 0
OpDecorate %given Binding 1
OpDecorate %stored Block
OpMemberDecorate %stored 0 Offset 0
OpMemberDecorate %stored 1 Offset 16
OpMemberDecorate %stored 1 ColMajor
OpMemberDecorate %stored 1 MatrixStride 16
OpMemberDecorate %stored 2 Offset 80
OpDecorate %taken Block
OpMemberDecorate %taken 0 Offset 0
OpDecorate %four ArrayStride 4
OpDecorate %vectors ArrayStride 16
OpDecorate %words ArrayStride 4
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%uint = OpTypeInt 32 0
%float = OpTypeFloat 32
%v4float = OpTypeVector %float 4
%mat = OpTypeMatrix %v4float 4
%c0 = OpConstant %uint 0
%c1 = OpConstant %uint 1
%c2 = OpConstant %uint 2
%c3 = OpConstant %uint 3
%c4 = OpConstant %uint 4
%f0 = OpConstant %float 0.0
%four = OpTypeArray %uint %c4
%vectors = OpTypeArray %v4float %c4
%words = OpTypeRuntimeArray %uint
%push = OpTypeStruct %uint %uint
%stored = OpTypeStruct %four %mat %words
%taken = OpTypeStruct %vectors
%pc_ptr = OpTypePointer PushConstant %push
%pc_uint = OpTypePointer PushConstant %uint
%stored_ptr = OpTypePointer StorageBuffer %stored
%word_ptr = OpTypePointer StorageBuffer %uint
%entry_ptr = OpTypePointer StorageBuffer %float
%taken_ptr = OpTypePointer Uniform %taken
%vector_ptr = OpTypePointer Uniform %v4float
%channel_ptr = OpTypePointer Uniform %float
%pc = OpVariable %pc_ptr PushConstant
%store = OpVariable %stored_ptr StorageBuffer
%given = OpVariable %taken_ptr Uniform
%main = OpFunction %void None %fn
%entry = OpLabel
%ip = OpAccessChain %pc_uint %pc %c0
%i = OpLoad %uint %ip
%jp = OpAccessChain %pc_uint %pc %c1
%j = OpLoad %uint %jp
{body}
OpReturn
OpFunctionEnd
"#
    )
}

/// Vulkan answers no index past a length a buffer's block declares, whatever
/// the buffer holds after it, so each is bounded as any other memory's is; an
/// array as long as its buffer the device bounds.
#[test]
fn an_index_into_a_buffer_is_held_to_every_length_its_block_declares() {
    for access in sampled([
        "%p = OpAccessChain %word_ptr %store %c0 %i\nOpStore %p %c1",
        "%p = OpAccessChain %word_ptr %store %c0 %i\n%v = OpLoad %uint %p",
        "%p = OpAccessChain %word_ptr %store %c0 %i\n%v = OpAtomicIAdd %uint %p %c1 %c0 %c1",
        "%p = OpAccessChain %entry_ptr %store %c1 %c0 %i\nOpStore %p %f0",
        "%p = OpAccessChain %entry_ptr %store %c1 %i %c0\nOpStore %p %f0",
        "%p = OpAccessChain %vector_ptr %given %c0 %i\n%v = OpLoad %v4float %p",
        "%p = OpAccessChain %channel_ptr %given %c0 %c1 %j\n%v = OpLoad %float %p",
    ]) {
        guard(&buffers(access), Version::NEWEST);
    }
    let own = "%p = OpAccessChain %word_ptr %store %c2 %i\nOpStore %p %c1";
    assert!(Guarded::new(admitted(&buffers(own), Version::NEWEST)).is_some());
}

/// An index its source clamps itself is not clamped again.
#[test]
fn an_index_clamped_already_is_kept_as_it_stands() {
    let text = computed(
        "%below = OpULessThan %bool %x %c4\n%k = OpSelect %uint %below %x %c3",
        "%k",
    );
    let source = admitted(&text, Version::NEWEST);
    let bytes = source.module().bytes().to_vec();
    let guarded = source.guarded().expect("guarded");
    assert_eq!(guarded.admitted().module().bytes(), bytes.as_slice());
    let once = guard(&accesses(Version::NEWEST), Version::NEWEST);
    let bytes = once.admitted().module().bytes().to_vec();
    let twice = crate::Module::decode(&bytes).expect("a module");
    let twice = Admitted::new(twice).expect("admitted").guarded();
    let twice = twice.expect("guarded again");
    assert_eq!(twice.admitted().module().bytes(), bytes.as_slice());
}

/// A fragment shader sampling through images it makes, `body` its entry block
/// from `%i`, a word of its push constants, on.
fn sampling(body: &str, version: Version) -> String {
    let listed = if version.minor >= 4 {
        "%pc %image %how %colour"
    } else {
        "%colour"
    };
    format!(
        r#"OpCapability Shader
OpCapability ImageGatherExtended
OpMemoryModel Logical GLSL450
OpEntryPoint Fragment %main "main" {listed}
OpExecutionMode %main OriginUpperLeft
OpDecorate %push Block
OpMemberDecorate %push 0 Offset 0
OpDecorate %image DescriptorSet 0
OpDecorate %image Binding 0
OpDecorate %how DescriptorSet 0
OpDecorate %how Binding 1
OpDecorate %colour Location 0
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%int = OpTypeInt 32 1
%v2int = OpTypeVector %int 2
%float = OpTypeFloat 32
%v2float = OpTypeVector %float 2
%v4float = OpTypeVector %float 4
%c0 = OpConstant %uint 0
%c4 = OpConstant %uint 4
%half = OpConstant %float 0.5
%middle = OpConstantComposite %v2float %half %half
%list = OpTypeArray %uint %c4
%image_t = OpTypeImage %float 2D 0 0 0 1 Unknown
%how_t = OpTypeSampler
%sampled_t = OpTypeSampledImage %image_t
%push = OpTypeStruct %uint
%pc_ptr = OpTypePointer PushConstant %push
%pc_uint = OpTypePointer PushConstant %uint
%image_ptr = OpTypePointer UniformConstant %image_t
%how_ptr = OpTypePointer UniformConstant %how_t
%out_ptr = OpTypePointer Output %v4float
%list_ptr = OpTypePointer Function %list
%word_ptr = OpTypePointer Function %uint
%pc = OpVariable %pc_ptr PushConstant
%image = OpVariable %image_ptr UniformConstant
%how = OpVariable %how_ptr UniformConstant
%colour = OpVariable %out_ptr Output
%main = OpFunction %void None %fn
%entry = OpLabel
%words = OpVariable %list_ptr Function
%ip = OpAccessChain %pc_uint %pc %c0
%i = OpLoad %uint %ip
%to = OpAccessChain %word_ptr %words %i
%im = OpLoad %image_t %image
%sm = OpLoad %how_t %how
{body}
OpReturn
OpFunctionEnd
"#
    )
}

/// A sampled image is taken only in the block that makes it, so one a split
/// leaves behind is made again past it: once for all that take it there.
#[test]
fn a_sampled_image_is_made_again_past_each_split_that_takes_it() {
    let made = "%a = OpSampledImage %sampled_t %im %sm\n%b = OpSampledImage %sampled_t %im %sm";
    let taken = |n: u32| {
        format!(
            "%s{n} = OpImageSampleImplicitLod %v4float %a %middle
%o{n} = OpBitcast %int %i
%v{n} = OpCompositeConstruct %v2int %o{n} %o{n}
%g{n} = OpImageGather %v4float %a %middle %c0 Offset %v{n}
%p{n} = OpImage %image_t %b
OpStore %colour %g{n}"
        )
    };
    let split = "OpStore %to %c4";
    for version in [V1_3, Version::NEWEST] {
        for (splits, sampled) in [(0, 2), (1, 4), (3, 8)] {
            let mut body = format!("{made}\n{}", taken(0));
            for n in 1..=splits {
                let _ = write!(body, "\n{split}\n{}", taken(n));
            }
            let guarded = guard(&sampling(&body, version), version);
            let module = guarded.admitted().module();
            let count = |op: Op| {
                let instructions = module.instructions().iter();
                instructions.filter(|made| made.op() == op).count()
            };
            assert_eq!(count(Op::SAMPLED_IMAGE), sampled, "{splits} splits");
        }
        // Past a split nothing takes it after, it is not.
        let body = format!("{made}\n{}\n{split}", taken(0));
        let guarded = guard(&sampling(&body, version), version);
        let module = guarded.admitted().module();
        let instructions = module.instructions().iter();
        let sampled = instructions.filter(|made| made.op() == Op::SAMPLED_IMAGE);
        assert_eq!(sampled.count(), 2);
    }
}

/// What a module names over and over is held a few times and no more, so a
/// module of nothing but operations to write out makes the pass hold no list as
/// long as it is; what differs is all held.
#[test]
fn what_is_noted_over_and_over_is_held_a_few_times() {
    let (over, apart_in_all) = if cfg!(miri) {
        (1_000, 200)
    } else {
        (100_000, 5_000)
    };
    let mut noted = Vec::new();
    for at in 0..over {
        note(&mut noted, at % 9).expect("noted");
    }
    assert!(noted.capacity() <= 64, "{} held", noted.capacity());
    noted.sort_unstable();
    noted.dedup();
    assert_eq!(noted, (0..9).collect::<Vec<u32>>());
    let mut apart = Vec::new();
    for at in (0..apart_in_all).rev() {
        note(&mut apart, at).expect("noted");
    }
    apart.sort_unstable();
    assert_eq!(apart, (0..apart_in_all).collect::<Vec<u32>>());
}

/// Selections nested `depth` deep, the innermost storing through a dynamic
/// index the guard splits around.
fn nested(depth: usize) -> String {
    let mut text = head("", interface(Version::NEWEST));
    text.push_str(
        "%main = OpFunction %void None %fn\n%entry = OpLabel\n%local = OpVariable %fn_arr4 Function\n%gidv = OpLoad %v3uint %gid\n%i = OpCompositeExtract %uint %gidv 0\n%t = OpULessThan %bool %i %c2\n",
    );
    for level in 0..depth {
        let _ = writeln!(
            text,
            "OpSelectionMerge %m{level} None\nOpBranchConditional %t %b{level} %m{level}\n%b{level} = OpLabel"
        );
    }
    text.push_str("%p = OpAccessChain %fn_uint %local %i\nOpStore %p %c1\n");
    for level in (0..depth).rev() {
        let _ = writeln!(text, "OpBranch %m{level}\n%m{level} = OpLabel");
    }
    text.push_str("OpReturn\nOpFunctionEnd\n");
    text
}

#[test]
fn a_split_past_the_deepest_nesting_is_too_large() {
    let deepest = (1..=MAX_NESTING)
        .rev()
        .find(|&depth| admit(&nested(depth)).is_ok())
        .expect("a nesting the validator admits");
    assert_eq!(
        deepest, MAX_NESTING,
        "the validator admits the deepest nesting"
    );
    let shallower = admitted(&nested(deepest - 1), Version::NEWEST);
    assert!(
        shallower.guarded().is_ok(),
        "one split short of the bound fits"
    );
    let deepest = admitted(&nested(deepest), Version::NEWEST);
    assert_eq!(deepest.guarded().err(), Some(GuardError::TooLarge));
}
