//! What a module promises its host: each withdrawn wherever it stands, the
//! module it leaves admitted, and none believed by the check.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::super::tests::sampled;
use super::super::Guarded;
use crate::assemble::admit_folded;
use crate::enumerant::{FunctionControl, LoopControl, MemoryAccess};
use crate::{Admitted, Op, Value, Version};

/// A module of `version` promising nothing: a function returning a word of a
/// run-time array, and an entry point looping over it into a local array.
fn honest(version: Version) -> String {
    let interface = if version.minor >= 4 { "%out" } else { "" };
    format!(
        r#"OpCapability Shader
OpCapability GroupNonUniform
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" {interface}
OpExecutionMode %main LocalSize 1 1 1
OpDecorate %out DescriptorSet 0
OpDecorate %out Binding 0
OpDecorate %block Block
OpMemberDecorate %block 0 Offset 0
OpDecorate %words ArrayStride 4
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%uint = OpTypeInt 32 0
%c0 = OpConstant %uint 0
%c1 = OpConstant %uint 1
%c3 = OpConstant %uint 3
%c4 = OpConstant %uint 4
%four = OpTypeArray %uint %c4
%words = OpTypeRuntimeArray %uint
%block = OpTypeStruct %words
%word_fn = OpTypeFunction %uint %uint
%out_ptr = OpTypePointer StorageBuffer %block
%word_ptr = OpTypePointer StorageBuffer %uint
%fn_four = OpTypePointer Function %four
%fn_uint = OpTypePointer Function %uint
%out = OpVariable %out_ptr StorageBuffer
%word = OpFunction %uint None %word_fn
%at = OpFunctionParameter %uint
%word_entry = OpLabel
%wp = OpAccessChain %word_ptr %out %c0 %at
%held = OpLoad %uint %wp
%more = OpIAdd %uint %held %at
OpReturnValue %more
OpFunctionEnd
%main = OpFunction %void None %fn
%entry = OpLabel
%local = OpVariable %fn_four Function
OpBranch %head
%head = OpLabel
%n = OpPhi %uint %c0 %entry %next %head
%got = OpFunctionCall %uint %word %n
%low = OpBitwiseAnd %uint %got %c3
%within = OpULessThan %bool %low %c4
%i = OpSelect %uint %within %low %c3
%lp = OpAccessChain %fn_uint %local %i
OpStore %lp %got
%next = OpIAdd %uint %n %c1
%again = OpULessThan %bool %next %c4
OpLoopMerge %done %head None
OpBranchConditional %again %head %done
%done = OpLabel
%lv = OpLoad %uint %lp
%op = OpAccessChain %word_ptr %out %c0 %c0
OpStore %op %lv
%first = OpAccessChain %fn_uint %local %c0
OpCopyMemory %op %first
OpReturn
OpFunctionEnd
"#
    )
}

fn admitted(text: &str, version: Version) -> Admitted {
    admit_folded(text, version).unwrap_or_else(|refusal| panic!("{refusal:?} in\n{text}"))
}

/// What each instruction of `module` is, its words past its ids.
fn words(module: &Admitted) -> Vec<(Op, Vec<u32>)> {
    let module = module.module();
    let of = |instruction| {
        let words = module.operands(instruction).iter();
        words
            .filter_map(|operand| match module.value(operand) {
                Value::Word(word) => Some(word),
                _ => None,
            })
            .collect()
    };
    let instructions = module.instructions().iter();
    instructions
        .map(|instruction| (instruction.op(), of(instruction)))
        .collect()
}

/// [`honest`] with `from`, which it holds once, made `to`.
fn promising(version: Version, (from, to): (&str, &str)) -> String {
    let text = honest(version);
    assert_eq!(text.matches(from).count(), 1, "{from}");
    text.replace(from, to)
}

const V1_3: Version = Version { major: 1, minor: 3 };

#[test]
fn a_module_promising_nothing_is_kept_as_it_stands() {
    for version in [V1_3, Version::NEWEST] {
        let source = admitted(&honest(version), version);
        let bytes = source.module().bytes().to_vec();
        let guarded = source.guarded().expect("guarded");
        assert_eq!(guarded.admitted().module().bytes(), bytes);
    }
}

/// Each promise, made in [`honest`]'s place: withdrawn, the module is the one
/// that never made it.
#[test]
fn a_promise_is_withdrawn_wherever_it_stands() {
    let decorated = |decoration: &str| {
        let line = format!("OpDecorate %words ArrayStride 4\n{decoration}");
        ("OpDecorate %words ArrayStride 4", line)
    };
    let mut promises: Vec<(Version, &str, String)> = Vec::new();
    for decoration in [
        "OpDecorate %more NoUnsignedWrap",
        "OpDecorate %more NoSignedWrap",
        "OpDecorate %next RelaxedPrecision",
        "OpDecorate %local RelaxedPrecision",
        "OpMemberDecorate %block 0 RelaxedPrecision",
        "OpDecorate %got Uniform",
        "OpDecorateId %got UniformId %c3",
    ] {
        let (from, to) = decorated(decoration);
        promises.push((Version::NEWEST, from, to));
    }
    let newest = [
        (
            "OpLoopMerge %done %head None",
            "OpLoopMerge %done %head MaxIterations 2",
        ),
        (
            "OpLoopMerge %done %head None",
            "OpLoopMerge %done %head MinIterations|IterationMultiple 9 3",
        ),
        (
            "OpLoopMerge %done %head None",
            "OpLoopMerge %done %head DependencyInfinite",
        ),
        (
            "OpLoopMerge %done %head None",
            "OpLoopMerge %done %head DependencyLength|PeelCount 2 7",
        ),
        (
            "OpCopyMemory %op %first",
            "OpCopyMemory %op %first Aligned 4 Aligned 64",
        ),
        (
            "OpCopyMemory %op %first",
            "OpCopyMemory %op %first None Aligned 64",
        ),
    ];
    promises.extend(newest.map(|(from, to)| (Version::NEWEST, from, to.into())));
    let every = [
        (
            "%word = OpFunction %uint None %word_fn",
            "%word = OpFunction %uint Pure %word_fn",
        ),
        (
            "%word = OpFunction %uint None %word_fn",
            "%word = OpFunction %uint Const %word_fn",
        ),
        (
            "%wp = OpAccessChain %word_ptr %out %c0 %at",
            "%wp = OpInBoundsAccessChain %word_ptr %out %c0 %at",
        ),
        (
            "%lp = OpAccessChain %fn_uint %local %i",
            "%lp = OpInBoundsAccessChain %fn_uint %local %i",
        ),
        (
            "%held = OpLoad %uint %wp",
            "%held = OpLoad %uint %wp Aligned 4096",
        ),
        ("OpStore %lp %got", "OpStore %lp %got Aligned 16"),
        (
            "OpCopyMemory %op %first",
            "OpCopyMemory %op %first Aligned 16",
        ),
    ];
    for version in [V1_3, Version::NEWEST] {
        promises.extend(every.map(|(from, to)| (version, from, to.into())));
    }
    for (version, from, to) in sampled(promises) {
        let text = promising(version, (from, &to));
        let source = admitted(&text, version);
        assert!(
            Guarded::new(admitted(&text, version)).is_none(),
            "{to} is believed"
        );
        let guarded = source
            .guarded()
            .unwrap_or_else(|error| panic!("{error:?} withdrawing {to}"));
        let mut kept = words(guarded.admitted());
        let mut said = words(&admitted(&honest(version), version));
        // A mask left of nothing is as none.
        for list in [&mut kept, &mut said] {
            for (op, words) in list {
                if matches!(*op, Op::LOAD | Op::STORE | Op::COPY_MEMORY) {
                    assert!(words.iter().all(|&word| word == 0), "{to}: {words:?}");
                    words.clear();
                }
            }
        }
        assert_eq!(kept, said, "{to}");
    }
}

/// What a control only asks for stays, and an access keeps what else it says.
#[test]
fn what_is_only_asked_for_is_kept() {
    let asked = [
        (
            "OpLoopMerge %done %head None",
            "OpLoopMerge %done %head DontUnroll|MaxIterations 2",
            (Op::LOOP_MERGE, LoopControl::DONT_UNROLL.0),
        ),
        (
            "%word = OpFunction %uint None %word_fn",
            "%word = OpFunction %uint DontInline|Pure %word_fn",
            (Op::FUNCTION, FunctionControl::DONT_INLINE.0),
        ),
        (
            "%held = OpLoad %uint %wp",
            "%held = OpLoad %uint %wp Volatile|Aligned 4",
            (Op::LOAD, MemoryAccess::VOLATILE.0),
        ),
    ];
    for (from, to, kept) in asked {
        let text = promising(Version::NEWEST, (from, to));
        let guarded = admitted(&text, Version::NEWEST).guarded().expect("guarded");
        let found = words(guarded.admitted())
            .iter()
            .any(|(op, words)| (*op, words.as_slice()) == (kept.0, &[kept.1]));
        assert!(found, "{to}");
    }
    // Asked for alone, there is nothing to withdraw.
    let text = promising(
        Version::NEWEST,
        (
            "OpLoopMerge %done %head None",
            "OpLoopMerge %done %head Unroll",
        ),
    );
    assert!(Guarded::new(admitted(&text, Version::NEWEST)).is_some());
}

/// A loop header the pass splits keeps its merge at its head, less what that
/// promised.
#[test]
fn a_split_loop_header_promises_nothing_either() {
    let text = promising(
        Version::NEWEST,
        (
            "OpLoopMerge %done %head None",
            "OpLoopMerge %done %head MaxIterations 2",
        ),
    )
    .replace(
        "%i = OpSelect %uint %within %low %c3",
        "%i = OpCopyObject %uint %got",
    );
    let guarded = admitted(&text, Version::NEWEST).guarded().expect("guarded");
    let merges: Vec<_> = words(guarded.admitted())
        .into_iter()
        .filter(|(op, _)| *op == Op::LOOP_MERGE)
        .collect();
    assert_eq!(merges, [(Op::LOOP_MERGE, alloc::vec![0])]);
}

/// A point no lane is to reach returns: nought where its function returns a
/// value, whatever its type.
#[test]
fn a_point_never_reached_returns_nought() {
    let never = "%sure = OpULessThan %bool %held %c4
OpSelectionMerge %met None
OpBranchConditional %sure %met %never
%never = OpLabel
OpUnreachable
%met = OpLabel
OpReturnValue %more";
    let text = promising(Version::NEWEST, ("OpReturnValue %more", never))
        .replace("%done = OpLabel\n", "%done = OpLabel\nOpSelectionMerge %on None\nOpBranchConditional %again %never_main %on\n%never_main = OpLabel\nOpUnreachable\n%on = OpLabel\n");
    let source = admitted(&text, Version::NEWEST);
    let count = |admitted: &Admitted| {
        let instructions = admitted.module().instructions();
        [
            Op::UNREACHABLE,
            Op::RETURN_VALUE,
            Op::RETURN,
            Op::CONSTANT_NULL,
        ]
        .map(|op| instructions.iter().filter(|made| made.op() == op).count())
    };
    let [never, values, plain, nulls] = count(&source);
    assert_eq!([never, values, plain], [2, 1, 1]);
    let guarded = source.guarded().expect("guarded");
    assert_eq!(count(guarded.admitted()), [0, 2, 2, nulls + 1]);
}
