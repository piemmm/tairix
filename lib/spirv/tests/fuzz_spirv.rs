//! Deterministic fuzz harness for the SPIR-V decoder and validator.
//!
//! A module is untrusted input — an application supplies it, and it may have
//! crossed a network — so each round mutates valid modules: bits flipped,
//! words overwritten with values near the boundaries the decoder checks, words
//! inserted, deleted and duplicated, the module cut short, and its byte order
//! reversed. The invariants are:
//!
//! 1. Nothing panics, whatever the input.
//! 2. A refusal names a word within the module.
//! 3. An accepted module re-encodes, instruction by instruction, to exactly
//!    its own bytes, and decodes from either byte order to the same module.
//! 4. Every id an accepted module defines resolves to the instruction that
//!    defines it, and every operand of every instruction has a value.
//! 5. The validator is total over every accepted module, deterministic, and
//!    its refusal names a word within the module.
//! 6. An admitted entry point agrees with a layout of exactly its own
//!    bindings and push constants, and a layout without its first binding
//!    is refused as missing it.
//! 7. The view answers what every type an admitted module declares is, and
//!    answers no type for any other id.
//! 8. A module the builder writes from a random structured program — nested
//!    selections and loops, early returns, arithmetic, extended instructions
//!    and the locals that carry values out of a construct — is admitted, and
//!    the same program builds the same bytes.
//! 9. Every specialization of an admitted module folds into a module the
//!    validator admits, holding no specialization constant and specializing
//!    to the same workgroup sizes, or is refused as too large.
//! 10. Every module a specialization of an admitted one folds into guards into a
//!     module the validator admits and the guard's independent check confirms,
//!     which guards into itself, or is refused as too large; and an admitted
//!     one no fold would keep is refused as unfolded.
//!
//! Runs the fixed smoke sweep under plain `cargo test`; keeps drawing from the
//! same seeded stream until `TAIRIX_FUZZ_BUDGET_SECS` elapses under
//! `cargo xtask fuzz`.

use tairix_fuzzseed::Prng;
use tairix_spirv::enumerant::{
    AddressingModel, BuiltIn, Capability, Decoration, Dim, ExecutionMode, ExecutionModel,
    ImageFormat, ImageOperands, MemoryModel, StorageClass,
};
use tairix_spirv::{
    Admitted, Arg, BuildError, Builder, Disagreement, EncodeError, Encoder, FoldError, Function,
    GlslStd450, GuardError, Id, Layout, Module, Op, SpecError, SpecValue, Specialized, Type,
    Version,
};

/// Rounds per sweep. Miri interprets every operation, so it drives a handful.
const ROUNDS_PER_SWEEP: u32 = if cfg!(miri) { 4 } else { 400 };

/// Mutants decoded per round.
const MUTANTS_PER_ROUND: u32 = if cfg!(miri) { 4 } else { 60 };

const SHADER: u32 = Capability::SHADER.0;
const LOGICAL: u32 = AddressingModel::LOGICAL.0;
const GLSL450: u32 = MemoryModel::GLSL450.0;
const FRAGMENT: u32 = ExecutionModel::FRAGMENT.0;
const ORIGIN_UPPER_LEFT: u32 = ExecutionMode::ORIGIN_UPPER_LEFT.0;
const LOCATION: u32 = Decoration::LOCATION.0;
const INPUT: u32 = StorageClass::INPUT.0;
const OUTPUT: u32 = StorageClass::OUTPUT.0;
const FUNCTION_STORAGE: u32 = StorageClass::FUNCTION.0;
const LOOP_DEPENDENCY_LENGTH: u32 = 8;
/// `GLSL.std.450`'s `FClamp`.
const FCLAMP: u32 = 43;

/// A fragment shader: interface variables, a vector type, a loop with a loop
/// control's parameter, a phi, a three-operand extended instruction, and a
/// composite construction.
fn fragment() -> Result<Vec<u8>, EncodeError> {
    let mut e = Encoder::new(Version { major: 1, minor: 3 }, 0x0001_0002)?;
    let mut ids = [None; 24];
    for slot in &mut ids {
        *slot = Some(e.next_id()?);
    }
    let id = |n: usize| ids[n].map_or(Arg::Word(0), Arg::Id);
    let [glsl, void, fn_ty, float, vec4, in_ptr, out_ptr, input, output, main, entry, zero, one, header, body, merge, latch, phi, next, clamped, colour, func_ptr, forever, boolean] =
        core::array::from_fn(id);
    e.emit(Op::CAPABILITY, &[Arg::Word(SHADER)])?;
    e.emit(Op::EXT_INST_IMPORT, &[glsl, Arg::Text("GLSL.std.450")])?;
    e.emit(Op::MEMORY_MODEL, &[Arg::Word(LOGICAL), Arg::Word(GLSL450)])?;
    e.emit(
        Op::ENTRY_POINT,
        &[Arg::Word(FRAGMENT), main, Arg::Text("frag"), input, output],
    )?;
    e.emit(Op::EXECUTION_MODE, &[main, Arg::Word(ORIGIN_UPPER_LEFT)])?;
    e.emit(Op::DECORATE, &[input, Arg::Word(LOCATION), Arg::Word(0)])?;
    e.emit(Op::DECORATE, &[output, Arg::Word(LOCATION), Arg::Word(0)])?;
    e.emit(Op::TYPE_VOID, &[void])?;
    e.emit(Op::TYPE_FUNCTION, &[fn_ty, void])?;
    e.emit(Op::TYPE_BOOL, &[boolean])?;
    e.emit(Op::TYPE_FLOAT, &[float, Arg::Word(32)])?;
    e.emit(Op::TYPE_VECTOR, &[vec4, float, Arg::Word(4)])?;
    e.emit(Op::TYPE_POINTER, &[in_ptr, Arg::Word(INPUT), float])?;
    e.emit(Op::TYPE_POINTER, &[out_ptr, Arg::Word(OUTPUT), vec4])?;
    e.emit(
        Op::TYPE_POINTER,
        &[func_ptr, Arg::Word(FUNCTION_STORAGE), float],
    )?;
    e.emit(Op::CONSTANT, &[float, zero, Arg::Word(0)])?;
    e.emit(Op::CONSTANT, &[float, one, Arg::Word(0x3f80_0000)])?;
    e.emit(Op::CONSTANT_TRUE, &[boolean, forever])?;
    e.emit(Op::VARIABLE, &[in_ptr, input, Arg::Word(INPUT)])?;
    e.emit(Op::VARIABLE, &[out_ptr, output, Arg::Word(OUTPUT)])?;
    e.emit(Op::FUNCTION, &[void, main, Arg::Word(0), fn_ty])?;
    e.emit(Op::LABEL, &[entry])?;
    e.emit(Op::BRANCH, &[header])?;
    e.emit(Op::LABEL, &[header])?;
    e.emit(Op::PHI, &[float, phi, zero, entry, next, latch])?;
    e.emit(
        Op::LOOP_MERGE,
        &[
            merge,
            latch,
            Arg::Word(LOOP_DEPENDENCY_LENGTH),
            Arg::Word(4),
        ],
    )?;
    e.emit(Op::BRANCH_CONDITIONAL, &[forever, body, merge])?;
    e.emit(Op::LABEL, &[body])?;
    e.emit(
        Op::EXT_INST,
        &[float, clamped, glsl, Arg::Word(FCLAMP), phi, zero, one],
    )?;
    e.emit(Op::BRANCH, &[latch])?;
    e.emit(Op::LABEL, &[latch])?;
    e.emit(Op::F_ADD, &[float, next, clamped, one])?;
    e.emit(Op::BRANCH, &[header])?;
    e.emit(Op::LABEL, &[merge])?;
    e.emit(Op::COMPOSITE_CONSTRUCT, &[vec4, colour, phi, phi, phi, one])?;
    e.emit(Op::STORE, &[output, colour])?;
    e.emit(Op::RETURN, &[])?;
    e.emit(Op::FUNCTION_END, &[])?;
    Ok(e.finish())
}

/// A compute shader doubling a storage buffer's floats where its invocation
/// id selects: a resource, a built-in, an access chain, a selection.
fn compute() -> Result<Vec<u8>, EncodeError> {
    let mut e = Encoder::new(Version { major: 1, minor: 6 }, 0)?;
    let mut ids = [None; 26];
    for slot in &mut ids {
        *slot = Some(e.next_id()?);
    }
    let id = |n: usize| ids[n].map_or(Arg::Word(0), Arg::Id);
    let [void, fn_ty, uint, v3, in_v3, gid, float, floats, block, sb_block, buf, sb_float, zero, main, entry, loaded, x, pointer, value, doubled, boolean, small, then, merge, sixteen, _spare] =
        core::array::from_fn(id);
    let word = Arg::Word;
    e.emit(Op::CAPABILITY, &[word(SHADER)])?;
    e.emit(Op::MEMORY_MODEL, &[word(LOGICAL), word(GLSL450)])?;
    e.emit(
        Op::ENTRY_POINT,
        &[
            word(ExecutionModel::GL_COMPUTE.0),
            main,
            Arg::Text("main"),
            gid,
            buf,
        ],
    )?;
    e.emit(
        Op::EXECUTION_MODE,
        &[
            main,
            word(ExecutionMode::LOCAL_SIZE.0),
            word(64),
            word(1),
            word(1),
        ],
    )?;
    e.emit(
        Op::DECORATE,
        &[
            gid,
            word(Decoration::BUILT_IN.0),
            word(BuiltIn::GLOBAL_INVOCATION_ID.0),
        ],
    )?;
    e.emit(
        Op::DECORATE,
        &[buf, word(Decoration::DESCRIPTOR_SET.0), word(0)],
    )?;
    e.emit(Op::DECORATE, &[buf, word(Decoration::BINDING.0), word(3)])?;
    e.emit(Op::DECORATE, &[block, word(Decoration::BLOCK.0)])?;
    e.emit(
        Op::MEMBER_DECORATE,
        &[block, word(0), word(Decoration::OFFSET.0), word(0)],
    )?;
    e.emit(
        Op::DECORATE,
        &[floats, word(Decoration::ARRAY_STRIDE.0), word(4)],
    )?;
    e.emit(Op::TYPE_VOID, &[void])?;
    e.emit(Op::TYPE_FUNCTION, &[fn_ty, void])?;
    e.emit(Op::TYPE_BOOL, &[boolean])?;
    e.emit(Op::TYPE_INT, &[uint, word(32), word(0)])?;
    e.emit(Op::TYPE_VECTOR, &[v3, uint, word(3)])?;
    e.emit(Op::TYPE_POINTER, &[in_v3, word(INPUT), v3])?;
    e.emit(Op::VARIABLE, &[in_v3, gid, word(INPUT)])?;
    e.emit(Op::TYPE_FLOAT, &[float, word(32)])?;
    e.emit(Op::TYPE_RUNTIME_ARRAY, &[floats, float])?;
    e.emit(Op::TYPE_STRUCT, &[block, floats])?;
    let storage = word(StorageClass::STORAGE_BUFFER.0);
    e.emit(Op::TYPE_POINTER, &[sb_block, storage, block])?;
    e.emit(Op::VARIABLE, &[sb_block, buf, storage])?;
    e.emit(Op::TYPE_POINTER, &[sb_float, storage, float])?;
    e.emit(Op::CONSTANT, &[uint, zero, word(0)])?;
    e.emit(Op::CONSTANT, &[uint, sixteen, word(16)])?;
    e.emit(Op::FUNCTION, &[void, main, word(0), fn_ty])?;
    e.emit(Op::LABEL, &[entry])?;
    e.emit(Op::LOAD, &[v3, loaded, gid])?;
    e.emit(Op::COMPOSITE_EXTRACT, &[uint, x, loaded, word(0)])?;
    e.emit(Op::U_LESS_THAN, &[boolean, small, x, sixteen])?;
    e.emit(Op::SELECTION_MERGE, &[merge, word(0)])?;
    e.emit(Op::BRANCH_CONDITIONAL, &[small, then, merge])?;
    e.emit(Op::LABEL, &[then])?;
    e.emit(Op::ACCESS_CHAIN, &[sb_float, pointer, buf, zero, x])?;
    e.emit(Op::LOAD, &[float, value, pointer])?;
    e.emit(Op::F_ADD, &[float, doubled, value, value])?;
    e.emit(Op::STORE, &[pointer, doubled])?;
    e.emit(Op::BRANCH, &[merge])?;
    e.emit(Op::LABEL, &[merge])?;
    e.emit(Op::RETURN, &[])?;
    e.emit(Op::FUNCTION_END, &[])?;
    Ok(e.finish())
}

/// A fragment shader sampling a combined image and sampler at its
/// interpolated coordinate, offset by a constant: the image instructions,
/// their operands, and a descriptor binding.
fn texture() -> Result<Vec<u8>, EncodeError> {
    let mut e = Encoder::new(Version { major: 1, minor: 6 }, 0)?;
    let mut ids = [None; 22];
    for slot in &mut ids {
        *slot = Some(e.next_id()?);
    }
    let id = |n: usize| ids[n].map_or(Arg::Word(0), Arg::Id);
    let [void, fn_ty, float, v2, v4, int, v2int, in_v2, uv, out_v4, colour, image, sampled, uc_sampled, tex, one, offset, main, entry, loaded, coordinate, texel] =
        core::array::from_fn(id);
    let word = Arg::Word;
    e.emit(Op::CAPABILITY, &[word(SHADER)])?;
    e.emit(Op::MEMORY_MODEL, &[word(LOGICAL), word(GLSL450)])?;
    e.emit(
        Op::ENTRY_POINT,
        &[word(FRAGMENT), main, Arg::Text("main"), uv, colour, tex],
    )?;
    e.emit(Op::EXECUTION_MODE, &[main, word(ORIGIN_UPPER_LEFT)])?;
    e.emit(Op::DECORATE, &[uv, word(LOCATION), word(0)])?;
    e.emit(Op::DECORATE, &[colour, word(LOCATION), word(0)])?;
    e.emit(
        Op::DECORATE,
        &[tex, word(Decoration::DESCRIPTOR_SET.0), word(0)],
    )?;
    e.emit(Op::DECORATE, &[tex, word(Decoration::BINDING.0), word(1)])?;
    e.emit(Op::TYPE_VOID, &[void])?;
    e.emit(Op::TYPE_FUNCTION, &[fn_ty, void])?;
    e.emit(Op::TYPE_FLOAT, &[float, word(32)])?;
    e.emit(Op::TYPE_VECTOR, &[v2, float, word(2)])?;
    e.emit(Op::TYPE_VECTOR, &[v4, float, word(4)])?;
    e.emit(Op::TYPE_INT, &[int, word(32), word(1)])?;
    e.emit(Op::TYPE_VECTOR, &[v2int, int, word(2)])?;
    e.emit(Op::TYPE_POINTER, &[in_v2, word(INPUT), v2])?;
    e.emit(Op::VARIABLE, &[in_v2, uv, word(INPUT)])?;
    e.emit(Op::TYPE_POINTER, &[out_v4, word(OUTPUT), v4])?;
    e.emit(Op::VARIABLE, &[out_v4, colour, word(OUTPUT)])?;
    let (dim, unknown) = (Dim::DIM_2D.0, ImageFormat::UNKNOWN.0);
    let sampled_by_a_sampler = 1;
    e.emit(
        Op::TYPE_IMAGE,
        &[
            image,
            float,
            word(dim),
            word(0),
            word(0),
            word(0),
            word(sampled_by_a_sampler),
            word(unknown),
        ],
    )?;
    e.emit(Op::TYPE_SAMPLED_IMAGE, &[sampled, image])?;
    e.emit(
        Op::TYPE_POINTER,
        &[uc_sampled, word(StorageClass::UNIFORM_CONSTANT.0), sampled],
    )?;
    e.emit(
        Op::VARIABLE,
        &[uc_sampled, tex, word(StorageClass::UNIFORM_CONSTANT.0)],
    )?;
    e.emit(Op::CONSTANT, &[int, one, word(1)])?;
    e.emit(Op::CONSTANT_COMPOSITE, &[v2int, offset, one, one])?;
    e.emit(Op::FUNCTION, &[void, main, word(0), fn_ty])?;
    e.emit(Op::LABEL, &[entry])?;
    e.emit(Op::LOAD, &[sampled, loaded, tex])?;
    e.emit(Op::LOAD, &[v2, coordinate, uv])?;
    e.emit(
        Op::IMAGE_SAMPLE_IMPLICIT_LOD,
        &[
            v4,
            texel,
            loaded,
            coordinate,
            word(ImageOperands::CONST_OFFSET.0),
            offset,
        ],
    )?;
    e.emit(Op::STORE, &[colour, texel])?;
    e.emit(Op::RETURN, &[])?;
    e.emit(Op::FUNCTION_END, &[])?;
    Ok(e.finish())
}

/// A module of every string length a word boundary changes.
fn strings() -> Result<Vec<u8>, EncodeError> {
    let mut e = Encoder::new(Version { major: 1, minor: 0 }, 0)?;
    let target: Id = e.next_id()?;
    e.emit(Op::CAPABILITY, &[Arg::Word(SHADER)])?;
    e.emit(Op::MEMORY_MODEL, &[Arg::Word(LOGICAL), Arg::Word(GLSL450)])?;
    for text in ["", "a", "ab", "abc", "abcd", "abcdefgh", "ünïcødé"] {
        e.emit(Op::NAME, &[Arg::Id(target), Arg::Text(text)])?;
    }
    e.emit(Op::TYPE_VOID, &[Arg::Id(target)])?;
    Ok(e.finish())
}

/// A compute shader whose constants every specialization operation reaches,
/// and whose workgroup size is specialized.
fn specialized() -> Vec<u8> {
    tairix_spirv::assemble::assemble(
        r#"
OpCapability Shader
OpCapability Int64
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main"
OpDecorate %x SpecId 0
OpDecorate %y SpecId 1
OpDecorate %flag SpecId 2
OpDecorate %size BuiltIn WorkgroupSize
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%uint = OpTypeInt 32 0
%int = OpTypeInt 32 1
%ulong = OpTypeInt 64 0
%v3uint = OpTypeVector %uint 3
%x = OpSpecConstant %uint 8
%y = OpSpecConstant %int -3
%flag = OpSpecConstantFalse %bool
%one = OpConstant %uint 1
%two = OpConstant %uint 2
%size = OpSpecConstantComposite %v3uint %x %one %one
%sum = OpSpecConstantOp %uint IAdd %x %one
%quotient = OpSpecConstantOp %int SDiv %y %y
%modulus = OpSpecConstantOp %int SMod %y %y
%shifted = OpSpecConstantOp %uint ShiftLeftLogical %x %two
%wide = OpSpecConstantOp %ulong UConvert %x
%less = OpSpecConstantOp %bool ULessThan %x %two
%either = OpSpecConstantOp %bool LogicalOr %less %flag
%chosen = OpSpecConstantOp %uint Select %either %x %two
%shuffled = OpSpecConstantOp %v3uint VectorShuffle %size %size 5 1 0
%taken = OpSpecConstantOp %uint CompositeExtract %shuffled 0
%placed = OpSpecConstantOp %v3uint CompositeInsert %taken %size 2
%main = OpFunction %void None %fn
%entry = OpLabel
OpReturn
OpFunctionEnd
"#,
        Version::NEWEST,
    )
}

/// A compute shader reaching function, private, workgroup and push-constant
/// memory through dynamic indexes in every place the guard splits a block:
/// the entry, a loop's header and continue target, a single-block loop, a
/// selection header, a switch header and a case falling through; and copying,
/// aliasing and selecting vector components. `{interface}` stands for the
/// globals its entry point lists from 1.4.
const BOUNDED: &str = r#"OpCapability Shader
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
%main = OpFunction %void None %fn
%entry = OpLabel
%local = OpVariable %fn_arr4 Function
%pairs_var = OpVariable %fn_pairs Function
%mat_var = OpVariable %fn_mat Function
%gidv = OpLoad %v3uint %gid
%i = OpCompositeExtract %uint %gidv 0
%lp = OpAccessChain %fn_uint %local %i
OpStore %lp %c3
%pv = OpAccessChain %priv_v4 %private %i
%v = OpLoad %v4float %pv
%pf = OpAccessChain %priv_float %pv %i
%pf2 = OpCopyObject %priv_float %pf
%f = OpLoad %float %pf2
%pp = OpAccessChain %fn_pair %pairs_var %i
%pair_v = OpLoad %pair %pp
%mc = OpAccessChain %fn_v4 %mat_var %i
%col = OpLoad %v4float %mc
%wp = OpAccessChain %wg_uint %shared %i
%old = OpAtomicIAdd %uint %wp %workgroup %relaxed %c1
%pcp = OpAccessChain %pc_uint %pc %c0 %i
OpCopyMemory %lp %pcp
%e = OpVectorExtractDynamic %float %col %i
%w = OpVectorInsertDynamic %v4float %v %e %i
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
OpStore %cp %old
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
%lv = OpLoad %uint %lp
%op = OpAccessChain %word_ptr %out %c0 %i
OpStore %op %lv
OpReturn
OpFunctionEnd
"#;

/// A fragment shader the guard leaves no line of as it was: promising that
/// integers never wrap, a value is uniform or less exact, a loop ends, a
/// function has no effect, pointers are aligned and in bounds and a point is
/// never reached; leaving integers open every way there is, a gather's offset
/// and an image's level among them; splitting a float through an index, between a
/// sampled image and what takes it; and leaving an output, a depth and a coverage
/// unwritten.
const PROMISING: &str = r#"OpCapability Shader
OpCapability ImageGatherExtended
OpCapability ImageQuery
%glsl = OpExtInstImport "GLSL.std.450"
OpMemoryModel Logical GLSL450
OpEntryPoint Fragment %main "main" %at %tex %how %store %held %colour %depth %mask
OpExecutionMode %main OriginUpperLeft
OpExecutionMode %main DepthReplacing
OpDecorate %at Location 0
OpDecorate %at Flat
OpDecorate %tex DescriptorSet 0
OpDecorate %tex Binding 0
OpDecorate %how DescriptorSet 0
OpDecorate %how Binding 2
OpDecorate %store DescriptorSet 0
OpDecorate %store Binding 1
OpDecorate %stored Block
OpMemberDecorate %stored 0 Offset 0
OpMemberDecorate %stored 0 RelaxedPrecision
OpMemberDecorate %stored 1 Offset 16
OpDecorate %four ArrayStride 4
OpDecorate %words ArrayStride 4
OpDecorate %colour Location 0
OpDecorate %depth BuiltIn FragDepth
OpDecorate %mask BuiltIn SampleMask
OpDecorate %sum NoSignedWrap
OpDecorate %left NoUnsignedWrap
OpDecorate %quotient Uniform
OpDecorateId %remainder UniformId %u3
OpDecorate %field RelaxedPrecision
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%uint = OpTypeInt 32 0
%int = OpTypeInt 32 1
%float = OpTypeFloat 32
%v2int = OpTypeVector %int 2
%v2float = OpTypeVector %float 2
%v4float = OpTypeVector %float 4
%parts = OpTypeStruct %float %int
%u0 = OpConstant %uint 0
%u1 = OpConstant %uint 1
%u3 = OpConstant %uint 3
%u4 = OpConstant %uint 4
%f0 = OpConstant %float 0.0
%f1 = OpConstant %float 1.0
%four = OpTypeArray %uint %u4
%words = OpTypeRuntimeArray %uint
%stored = OpTypeStruct %four %words
%ints = OpTypeArray %int %u4
%masks = OpTypeArray %int %u1
%image = OpTypeImage %float 2D 0 0 0 1 Unknown
%sampled = OpTypeSampledImage %image
%sampler = OpTypeSampler
%helper_fn = OpTypeFunction %uint %uint
%in_v2int = OpTypePointer Input %v2int
%tex_ptr = OpTypePointer UniformConstant %image
%how_ptr = OpTypePointer UniformConstant %sampler
%store_ptr = OpTypePointer StorageBuffer %stored
%word_ptr = OpTypePointer StorageBuffer %uint
%ints_ptr = OpTypePointer Private %ints
%int_ptr = OpTypePointer Private %int
%out_v4 = OpTypePointer Output %v4float
%out_float = OpTypePointer Output %float
%out_masks = OpTypePointer Output %masks
%at = OpVariable %in_v2int Input
%tex = OpVariable %tex_ptr UniformConstant
%how = OpVariable %how_ptr UniformConstant
%store = OpVariable %store_ptr StorageBuffer
%held = OpVariable %ints_ptr Private
%colour = OpVariable %out_v4 Output
%depth = OpVariable %out_float Output
%mask = OpVariable %out_masks Output
%main = OpFunction %void None %fn
%entry = OpLabel
%place = OpLoad %v2int %at
%x = OpCompositeExtract %int %place 0
%y = OpCompositeExtract %int %place 1
%ux = OpBitcast %uint %x
%uy = OpBitcast %uint %y
%wp = OpInBoundsAccessChain %word_ptr %store %u0 %ux
%w = OpLoad %uint %wp Aligned 16
%rp = OpAccessChain %word_ptr %store %u1 %uy
OpStore %rp %w Volatile|Aligned 4
OpCopyMemory %rp %wp Aligned 4 Aligned 64
%sum = OpIAdd %int %x %y
%left = OpShiftLeftLogical %uint %ux %uy
%quotient = OpSDiv %int %x %y
%remainder = OpSMod %int %x %y
%field = OpBitFieldSExtract %int %x %y %x
%fx = OpConvertSToF %float %x
%fy = OpBitcast %float %y
%whole = OpConvertFToU %uint %fy
%some = OpExtInst %int %glsl SClamp %sum %quotient %remainder
%mixed = OpVectorShuffle %v2int %place %place 0xFFFFFFFF 2
%im = OpLoad %image %tex
%sm = OpLoad %sampler %how
%t = OpSampledImage %sampled %im %sm
%ep = OpInBoundsAccessChain %int_ptr %held %some
%significand = OpExtInst %float %glsl Frexp %fy %ep
%split = OpExtInst %parts %glsl FrexpStruct %fx
%got = OpFunctionCall %uint %helper %whole
%middle = OpCompositeConstruct %v2float %fx %fy
%gathered = OpImageGather %v4float %t %middle %u0 Offset %place
%packed = OpExtInst %uint %glsl PackSnorm2x16 %middle
OpStore %rp %packed
%size = OpImageQuerySizeLod %v2int %im %y
%across = OpCompositeExtract %int %size 0
%sp = OpAccessChain %int_ptr %held %across
OpStore %sp %x
OpBranch %head
%head = OpLabel
%i = OpPhi %uint %u0 %entry %next %head
%hp = OpAccessChain %int_ptr %held %i
OpStore %hp %x
%next = OpIAdd %uint %i %u1
%again = OpULessThan %bool %next %got
OpLoopMerge %done %head MaxIterations|PartialCount 9 2
OpBranchConditional %again %head %done
%done = OpLabel
%lit = OpFOrdLessThan %bool %fx %f1
OpSelectionMerge %drawn None
OpBranchConditional %lit %draw %drawn
%draw = OpLabel
OpStore %colour %gathered
OpBranch %drawn
%drawn = OpLabel
%seen = OpLoad %float %depth
%deeper = OpFAdd %float %seen %significand
OpStore %depth %deeper
%all = OpLoad %masks %mask
OpStore %mask %all
OpReturn
OpFunctionEnd
%helper = OpFunction %uint Pure|DontInline %helper_fn
%n = OpFunctionParameter %uint
%helper_entry = OpLabel
%few = OpULessThan %bool %n %u4
OpSelectionMerge %met None
OpBranchConditional %few %met %never
%never = OpLabel
OpUnreachable
%met = OpLabel
OpReturnValue %n
OpFunctionEnd
"#;

/// [`BOUNDED`] at `version`.
fn bounded(version: Version) -> Vec<u8> {
    let interface = if version.minor >= 4 {
        "%out %pc %shared %private"
    } else {
        ""
    };
    tairix_spirv::assemble::assemble(&BOUNDED.replacen("{interface}", interface, 1), version)
}

fn words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect()
}

fn bytes_of(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// A value near one of the boundaries the decoder checks.
fn boundary(rng: &mut Prng, bound: u32) -> u32 {
    let any = rng.next_u32();
    *rng.pick(&[
        0,
        1,
        bound.wrapping_sub(1),
        bound,
        u32::MAX,
        0xffff,
        0x1_0000,
        0x0004_0000 | u32::from(Op::TYPE_INT.code()),
        0x0001_0000,
        any,
    ])
}

fn mutate(rng: &mut Prng, seed: &[u8]) -> Vec<u8> {
    let mut w = words(seed);
    let bound = w.get(3).copied().unwrap_or(1);
    for _ in 0..=rng.below(3) {
        if w.is_empty() {
            break;
        }
        let at = rng.below(w.len());
        match rng.below(7) {
            0 => w[at] ^= 1 << rng.below(32),
            1 => w[at] = boundary(rng, bound),
            2 => w.insert(at, boundary(rng, bound)),
            3 => {
                w.remove(at);
            }
            4 => {
                let copy = w[at];
                w.insert(at, copy);
            }
            5 => w.truncate(at.max(1)),
            _ => {
                let mut bytes = bytes_of(&w);
                let index = rng.below(bytes.len());
                bytes[index] = rng.next_u8();
                if rng.below(4) == 0 {
                    bytes.truncate(index);
                }
                return bytes;
            }
        }
    }
    bytes_of(&w)
}

fn swapped(bytes: &[u8]) -> Vec<u8> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[a, b, c, d]| [d, c, b, a])
        .collect()
}

/// Hold an accepted module to the third and fourth invariants.
fn check_accepted(module: &Module) {
    let mut encoder = Encoder::rewriting(module).expect("a header");
    for instruction in module.instructions() {
        encoder.copy(module, instruction).expect("copied");
        for operand in module.operands(instruction) {
            let _ = module.value(operand);
        }
        if let Some(id) = module.result(instruction) {
            assert_eq!(module.definition(id), Some(instruction), "{id:?} resolves");
        }
    }
    let rewritten = encoder.finish();
    assert_eq!(
        rewritten,
        module.bytes(),
        "an accepted module re-encodes exactly"
    );
    let other_order = Module::decode(&swapped(module.bytes())).expect("either byte order");
    assert_eq!(other_order.bytes(), module.bytes());
    assert_eq!(other_order.instructions(), module.instructions());
}

/// Invariant 10: `folded` guards into a module the validator admits and the
/// guard's independent check confirms, which guards into itself, or is refused
/// as too large.
fn check_guarded(folded: Admitted) {
    let guarded = match folded.guarded() {
        Ok(guarded) => guarded,
        Err(GuardError::TooLarge | GuardError::OutOfMemory) => return,
        Err(refused) => panic!("a folded module guards: {refused:?}"),
    };
    let bytes = guarded.admitted().module().bytes();
    let again = Module::decode(bytes).expect("a guarded module decodes");
    let again = Admitted::new(again).expect("a guarded module is admitted");
    let again = again.guarded().expect("a guarded module guards");
    assert_eq!(again.admitted().module().bytes(), bytes);
}

/// Hold a decoded module to the fifth to tenth invariants.
fn check_validated(input: &[u8], module: Module) {
    let words = module.bytes().len() / 4;
    let first = Admitted::new(module);
    let again = Admitted::new(Module::decode(input).expect("decodes again"));
    assert_eq!(
        format!("{first:?}"),
        format!("{again:?}"),
        "validation is deterministic"
    );
    let admitted = match first {
        Ok(admitted) => admitted,
        Err(refusal) => {
            assert!(
                refusal.word as usize <= words,
                "{refusal:?} names a word within the module"
            );
            return;
        }
    };
    for values in [
        &[][..],
        &[
            SpecValue { id: 0, bits: 0 },
            SpecValue {
                id: 1,
                bits: 0x8000_0000,
            },
            SpecValue { id: 2, bits: 1 },
        ][..],
        &[SpecValue {
            id: 0,
            bits: u64::MAX,
        }][..],
    ] {
        let sizes = |s: Specialized| {
            (0..admitted.entry_points().len())
                .map(|entry| s.workgroup_size(entry))
                .collect::<Vec<_>>()
        };
        let first = admitted.specialize(values).map(sizes);
        assert_ne!(
            first,
            Err(SpecError::Malformed),
            "an admitted module's constants evaluate"
        );
        assert_eq!(
            first,
            admitted.specialize(values).map(sizes),
            "specialization is deterministic"
        );
        if let Ok(specialized) = admitted.specialize(values) {
            check_folded(&admitted, specialized, sizes);
        }
    }
    for instruction in admitted.module().instructions() {
        let Some(id) = admitted.module().result(instruction) else {
            continue;
        };
        let declares = declares_type(instruction.op());
        assert_eq!(
            admitted.type_id(id).is_some(),
            declares,
            "the view answers a type for every type an admitted module declares, and no other id"
        );
        if let Some(ty) = admitted.type_id(id) {
            let Some(answered) = admitted.ty(ty) else {
                panic!("the view answers what each declared type is");
            };
            if let Type::Struct { members } = answered {
                for member in 0..=members {
                    let _ = admitted.member(ty, member);
                }
            }
            let _ = (admitted.array_stride(ty), admitted.parameter(ty, 0));
        }
    }
    for entry in admitted.entry_points() {
        let own = Layout {
            bindings: entry.bindings(),
            push_constants: entry.push_constants().unwrap_or(0),
            push_constant_stages: entry.stage().stages(),
        };
        assert_eq!(entry.agree(&own), Ok(()), "agrees with its own layout");
        if let Some((first, rest)) = entry.bindings().split_first() {
            let short = Layout {
                bindings: rest,
                ..own
            };
            assert_eq!(
                entry.agree(&short),
                Err(Disagreement::Missing(first.set, first.binding))
            );
        }
    }
    if let Ok(again) = again {
        check_unfolded(again);
    }
}

/// The last of invariant 10: `admitted`, where no fold would keep it as it is,
/// is refused as unfolded.
fn check_unfolded(admitted: Admitted) {
    let kept = admitted.specialize(&[]).is_ok_and(|specialized| {
        let folded = admitted.fold(&specialized);
        folded.is_ok_and(|folded| folded.module().bytes() == admitted.module().bytes())
    });
    if !kept {
        assert_eq!(admitted.guarded().err(), Some(GuardError::Unfolded));
    }
}

/// Invariant 9: `specialized`, of `admitted`, folds into a module the
/// validator admits, holding no specialization constant and specializing
/// with no values to what `sizes` read of it.
fn check_folded(
    admitted: &Admitted,
    specialized: Specialized,
    sizes: impl Fn(Specialized) -> Vec<Option<[u32; 3]>>,
) {
    let folded = match admitted.fold(&specialized) {
        Ok(folded) => folded,
        Err(FoldError::TooLarge | FoldError::OutOfMemory) => return,
        Err(refused) => panic!("an admitted module's specialization folds: {refused:?}"),
    };
    let left = folded.module().instructions().iter().any(|instruction| {
        matches!(
            instruction.op(),
            Op::SPEC_CONSTANT
                | Op::SPEC_CONSTANT_TRUE
                | Op::SPEC_CONSTANT_FALSE
                | Op::SPEC_CONSTANT_COMPOSITE
                | Op::SPEC_CONSTANT_OP
        )
    });
    assert!(!left, "a folded module holds no specialization constant");
    let again = folded.specialize(&[]).expect("a folded module specializes");
    assert_eq!(sizes(again), sizes(specialized), "its workgroup sizes stay");
    check_guarded(folded);
}

fn run_round(rng: &mut Prng, corpus: &[Vec<u8>]) {
    let seed = rng.pick(corpus);
    for _ in 0..MUTANTS_PER_ROUND {
        let mutant = mutate(rng, seed);
        let input = if rng.below(4) == 0 {
            swapped(&mutant)
        } else {
            mutant
        };
        match Module::decode(&input) {
            Ok(module) => {
                check_accepted(&module);
                check_validated(&input, module);
            }
            Err(refusal) => assert!(
                refusal.word as usize <= input.len() / 4,
                "{refusal:?} names a word within the module"
            ),
        }
    }
}

#[test]
fn the_decoder_is_total_over_mutated_modules() {
    let corpus = [
        fragment().expect("encoded"),
        compute().expect("encoded"),
        texture().expect("encoded"),
        specialized(),
        bounded(Version { major: 1, minor: 3 }),
        bounded(Version::NEWEST),
        tairix_spirv::assemble::assemble(PROMISING, Version::NEWEST),
        strings().expect("encoded"),
    ];
    for module in &corpus {
        check_accepted(&Module::decode(module).expect("the corpus is valid"));
    }
    for module in &corpus[..7] {
        Admitted::new(Module::decode(module).expect("decoded")).expect("the shaders are admitted");
    }
    let seed = Admitted::new(Module::decode(&corpus[3]).expect("decoded")).expect("admitted");
    let sized = seed
        .specialize(&[SpecValue { id: 0, bits: 32 }])
        .expect("specialized");
    assert_eq!(sized.workgroup_size(0), Some([32, 1, 1]));
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "the_decoder_is_total_over_mutated_modules",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    loop {
        for _ in 0..ROUNDS_PER_SWEEP {
            run_round(&mut rng, &corpus);
        }
        if !tairix_fuzzseed::within_budget(deadline) {
            break;
        }
    }
}

/// Whether `op` declares a type the validator may admit.
const fn declares_type(op: Op) -> bool {
    matches!(
        op,
        Op::TYPE_VOID
            | Op::TYPE_BOOL
            | Op::TYPE_INT
            | Op::TYPE_FLOAT
            | Op::TYPE_VECTOR
            | Op::TYPE_MATRIX
            | Op::TYPE_IMAGE
            | Op::TYPE_SAMPLER
            | Op::TYPE_SAMPLED_IMAGE
            | Op::TYPE_ARRAY
            | Op::TYPE_RUNTIME_ARRAY
            | Op::TYPE_STRUCT
            | Op::TYPE_POINTER
            | Op::TYPE_FUNCTION
    )
}

/// What a random program's statements reach: the buffer each stores to, the
/// types they compute in, and the local they carry a value out of a
/// construct through.
struct Reach {
    uint: Id,
    boolean: Id,
    word: Id,
    buffer: Id,
    carried: Id,
    counter: Id,
}

/// The deepest a random program nests its constructs.
const PROGRAM_DEPTH: u32 = 4;

/// Write a random run of statements over the values in `scope` at `depth`
/// constructs still to nest; what one defines stays in scope after it, and
/// what a construct defines does not.
fn statements(
    f: &mut Function<'_>,
    reach: &Reach,
    rng: &mut Prng,
    scope: &mut Vec<Id>,
    depth: u32,
) -> Result<(), BuildError> {
    for _ in 0..=rng.below(4) {
        let value = |rng: &mut Prng, scope: &[Id]| *rng.pick(scope);
        let nested = depth > 0;
        match rng.below(if nested { 9 } else { 4 }) {
            0 | 1 => {
                let op = *rng.pick(&[
                    Op::I_ADD,
                    Op::I_SUB,
                    Op::I_MUL,
                    Op::U_DIV,
                    Op::U_MOD,
                    Op::BITWISE_AND,
                    Op::BITWISE_OR,
                    Op::BITWISE_XOR,
                    Op::SHIFT_LEFT_LOGICAL,
                    Op::SHIFT_RIGHT_LOGICAL,
                ]);
                let (a, b) = (value(rng, scope), value(rng, scope));
                scope.push(f.op(op, reach.uint, &[a, b])?);
            }
            2 => {
                let inst = *rng.pick(&[GlslStd450::U_MIN, GlslStd450::U_MAX]);
                let (a, b) = (value(rng, scope), value(rng, scope));
                scope.push(f.glsl(inst, reach.uint, &[a, b])?);
            }
            3 => {
                let (at, stored) = (value(rng, scope), value(rng, scope));
                let zero = f.module().uint(0)?;
                let slot = f.op(Op::ACCESS_CHAIN, reach.word, &[reach.buffer, zero, at])?;
                f.emit(Op::STORE, &[slot, stored])?;
            }
            kind => {
                let (a, b) = (value(rng, scope), value(rng, scope));
                let holds = f.op(Op::U_LESS_THAN, reach.boolean, &[a, b])?;
                let laps = u32::from(rng.next_u8() & 7);
                let mut inner = scope.clone();
                let mut more = |f: &mut Function<'_>, inner: &mut Vec<Id>| {
                    statements(f, reach, rng, inner, depth - 1)?;
                    let last = *inner.last().unwrap_or(&a);
                    f.emit(Op::STORE, &[reach.carried, last])
                };
                match kind {
                    4 | 5 => f.if_then(holds, |f| more(f, &mut inner))?,
                    6 => f.if_else(
                        holds,
                        |f| more(f, &mut inner),
                        |f| f.emit(Op::STORE, &[reach.carried, b]),
                    )?,
                    7 => f.if_then(holds, |f| f.emit(Op::RETURN, &[]))?,
                    _ => {
                        let bound = f.module().uint(laps)?;
                        let zero = f.module().uint(0)?;
                        let one = f.module().uint(1)?;
                        f.emit(Op::STORE, &[reach.counter, zero])?;
                        f.while_loop(
                            |f| {
                                let at = f.op(Op::LOAD, reach.uint, &[reach.counter])?;
                                f.op(Op::U_LESS_THAN, reach.boolean, &[at, bound])
                            },
                            |f| more(f, &mut inner),
                            |f| {
                                let at = f.op(Op::LOAD, reach.uint, &[reach.counter])?;
                                let next = f.op(Op::I_ADD, reach.uint, &[at, one])?;
                                f.emit(Op::STORE, &[reach.counter, next])
                            },
                        )?;
                    }
                }
                scope.push(f.op(Op::LOAD, reach.uint, &[reach.carried])?);
            }
        }
    }
    Ok(())
}

/// A compute module whose `main` is a random structured program drawn from
/// `rng`.
fn built(rng: &mut Prng) -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::NEWEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (uint, boolean) = (b.int(32, false)?, b.boolean()?);
    let v3uint = b.vector(uint, 3)?;
    let array = b.runtime_array(uint)?;
    b.decorate(array, Decoration::ARRAY_STRIDE, &[4])?;
    let block = b.structure(&[array])?;
    b.decorate(block, Decoration::BLOCK, &[])?;
    b.member_decorate(block, 0, Decoration::OFFSET, &[0])?;
    let block_ptr = b.pointer(StorageClass::STORAGE_BUFFER, block)?;
    let buffer = b.variable(block_ptr, StorageClass::STORAGE_BUFFER)?;
    b.decorate(buffer, Decoration::DESCRIPTOR_SET, &[0])?;
    b.decorate(buffer, Decoration::BINDING, &[0])?;
    let input = b.pointer(StorageClass::INPUT, v3uint)?;
    let global = b.variable(input, StorageClass::INPUT)?;
    b.decorate(
        global,
        Decoration::BUILT_IN,
        &[BuiltIn::GLOBAL_INVOCATION_ID.0],
    )?;
    let word = b.pointer(StorageClass::STORAGE_BUFFER, uint)?;
    let local = b.pointer(StorageClass::FUNCTION, uint)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let reach = Reach {
            uint,
            boolean,
            word,
            buffer,
            carried: f.local(local)?,
            counter: f.local(local)?,
        };
        let id = f.op(Op::LOAD, v3uint, &[global])?;
        let index = f.op_args(Op::COMPOSITE_EXTRACT, uint, &[Arg::Id(id), Arg::Word(0)])?;
        let three = f.module().uint(3)?;
        f.emit(Op::STORE, &[reach.carried, three])?;
        let mut scope = vec![index, three];
        statements(f, &reach, rng, &mut scope, PROGRAM_DEPTH)?;
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(ExecutionModel::GL_COMPUTE, main, "main", &[global, buffer])?;
    b.execution_mode(main, ExecutionMode::LOCAL_SIZE, &[64, 1, 1])?;
    b.finish()
}

#[test]
fn the_builder_writes_only_modules_the_validator_admits() {
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "the_builder_writes_only_modules_the_validator_admits",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    loop {
        for _ in 0..ROUNDS_PER_SWEEP {
            let program = rng.next_u64();
            let first = built(&mut Prng::new(program));
            let admitted = first.unwrap_or_else(|error| panic!("program {program:#x}: {error}"));
            let again = built(&mut Prng::new(program)).expect("built again");
            assert_eq!(
                admitted.module().bytes(),
                again.module().bytes(),
                "program {program:#x} built two ways"
            );
        }
        if !tairix_fuzzseed::within_budget(deadline) {
            break;
        }
    }
}
