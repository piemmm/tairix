use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use tairix_spirv::assemble;

use super::{Steps, Survey};
use crate::compile::tests::{dispatch, lowered};
use crate::compile::Refusal;

/// A compute stage whose lanes each have their own number, `%x`, over the words `%src`:
/// `functions`, and then `body`.
fn stage(functions: &str, body: &str) -> String {
    format!(
        r#"OpCapability Shader
OpExtension "SPV_KHR_storage_buffer_storage_class"
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %gid %src
OpExecutionMode %main LocalSize 16 1 1
OpDecorate %gid BuiltIn GlobalInvocationId
OpDecorate %rta ArrayStride 4
OpMemberDecorate %block 0 Offset 0
OpDecorate %block Block
OpDecorate %src DescriptorSet 0
OpDecorate %src Binding 0
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%uint = OpTypeInt 32 0
%v3 = OpTypeVector %uint 3
%pv3 = OpTypePointer Input %v3
%gid = OpVariable %pv3 Input
%rta = OpTypeRuntimeArray %uint
%block = OpTypeStruct %rta
%pblock = OpTypePointer StorageBuffer %block
%src = OpVariable %pblock StorageBuffer
%puint = OpTypePointer StorageBuffer %uint
%zero = OpConstant %uint 0
%one = OpConstant %uint 1
%many = OpConstant %uint 20
%look = OpTypeFunction %uint %uint
{functions}%main = OpFunction %void None %fn
%entry = OpLabel
%id = OpLoad %v3 %gid
%x = OpCompositeExtract %uint %id 0
%p = OpAccessChain %puint %src %zero %x
{body}
OpReturn
OpFunctionEnd
"#
    )
}

/// What `seen` makes of the survey of `text`'s stage.
pub(in crate::compile) fn surveyed<T>(
    text: &str,
    seen: impl FnOnce(Result<Survey<'_>, Refusal>) -> T,
) -> T {
    let module = assemble::admit(text).unwrap_or_else(|refusal| panic!("{refusal:?} in\n{text}"));
    let setting = dispatch(&module);
    let (shader, point) = lowered(&module, &setting);
    seen(Survey::of(&shader, point, &setting))
}

/// A lane leaving a loop takes with it what is read past that where it goes, and nothing
/// that may not have been made by then: of two ways out of one, the first before a value is
/// made and the second past it, the second alone carries it.
#[test]
fn a_lane_takes_out_of_a_loop_only_what_is_made_wherever_it_goes() {
    let found = "%found = OpFunction %uint None %look
%n = OpFunctionParameter %uint
%start = OpLabel
OpBranch %h
%h = OpLabel
%i = OpPhi %uint %zero %start %ni %c
OpLoopMerge %m %c None
OpBranch %t
%t = OpLabel
%early = OpIEqual %bool %i %n
OpSelectionMerge %go None
OpBranchConditional %early %ret %go
%ret = OpLabel
OpReturnValue %one
%go = OpLabel
%pv = OpAccessChain %puint %src %zero %i
%v = OpLoad %uint %pv
%big = OpUGreaterThan %bool %v %many
OpBranchConditional %big %m %c
%c = OpLabel
%ni = OpIAdd %uint %i %one
OpBranch %h
%m = OpLabel
%most = OpIAdd %uint %v %one
OpReturnValue %most
OpFunctionEnd
";
    let body = "%r = OpFunctionCall %uint %found %x\nOpStore %p %r";
    surveyed(&stage(found, body), |survey| {
        let survey = survey.expect("surveyed");
        let edges: Vec<(u32, u32)> = survey.carried.iter().map(|&(f, t, _)| (f, t)).collect();
        assert_eq!((survey.escapes.len(), edges.len()), (1, 1), "{edges:?}");
        let (from, to) = edges[0];
        let out: Vec<u32> = survey.carried_out(from, to).map(|e| e.virt).collect();
        assert_eq!(out, [survey.escapes[0].virt]);
        assert_eq!(survey.carried_out(to, from).count(), 0);
        // Where the other way out leads nothing is carried, and read where it was made.
        let virt = survey.escapes[0].virt;
        assert!(survey.escaped(virt, to).is_some() && survey.escaped(virt, from).is_none());
        // So none of its own is wanted before the first lane makes it.
        assert!(survey.unwritten.is_empty(), "{:?}", survey.unwritten);
    });
}

/// What is read past a loop is what its lanes left, so the value's own temporaries are zeroed
/// neither before the loop nor where a turn of one round it is skipped past.
#[test]
fn what_is_read_past_a_loop_is_not_zeroed_for_it() {
    let mut worked = String::from("%w0 = OpIAdd %uint %k %one\n");
    for k in 0..40 {
        let _ = writeln!(worked, "%w{} = OpBitwiseXor %uint %w{k} %n", k + 1);
    }
    let found = format!(
        "%found = OpFunction %uint None %look
%n = OpFunctionParameter %uint
%start = OpLabel
OpBranch %oh
%oh = OpLabel
%o = OpPhi %uint %zero %start %no %oc
OpLoopMerge %om %oc None
OpBranch %t
%t = OpLabel
%early = OpIEqual %bool %o %n
OpSelectionMerge %go None
OpBranchConditional %early %ret %go
%ret = OpLabel
OpReturnValue %one
%go = OpLabel
OpBranch %h
%h = OpLabel
%i = OpPhi %uint %zero %go %ni %c
OpLoopMerge %m %c None
OpBranch %b
%b = OpLabel
%k = OpIAdd %uint %o %i
{worked}%pv = OpAccessChain %puint %src %zero %k
%v = OpLoad %uint %pv
%big = OpUGreaterThan %bool %w40 %n
OpBranchConditional %big %m %c
%c = OpLabel
%ni = OpIAdd %uint %i %one
OpBranch %h
%m = OpLabel
OpBranch %oc
%oc = OpLabel
%no = OpIAdd %uint %o %one
%enough = OpUGreaterThan %bool %v %many
OpBranchConditional %enough %om %oh
%om = OpLabel
OpReturnValue %no
OpFunctionEnd
"
    );
    let body = "%r = OpFunctionCall %uint %found %x\nOpStore %p %r";
    surveyed(&stage(&found, body), |survey| {
        let survey = survey.expect("surveyed");
        let passed = survey.flow.skip.iter().flatten();
        assert!(passed.count() > 0 && !survey.escapes.is_empty());
        for escape in &survey.escapes {
            let virt = escape.virt;
            assert!(!survey.unwritten.contains(&virt), "{virt} is zeroed first");
            let skips = survey.skipped.iter().filter(|list| list.contains(&virt));
            assert_eq!(skips.count(), 0, "{virt} is zeroed each turn");
        }
    });
}

/// Loops one after another are surveyed in proportion to what they hold: what is read past
/// one is what its lanes left, so none of those before it is looked at again.
#[test]
fn loops_one_after_another_are_surveyed_in_proportion() {
    const LOOPS: usize = 600;
    let mut body = String::from("%r0 = OpIAdd %uint %x %one\n");
    for k in 0..LOOPS {
        let before = if k == 0 {
            String::from("entry")
        } else {
            format!("m{}", k - 1)
        };
        let _ = write!(
            body,
            "OpBranch %h{k}
%h{k} = OpLabel
%i{k} = OpPhi %uint %zero %{before} %j{k} %c{k}
OpLoopMerge %m{k} %c{k} None
OpBranch %b{k}
%b{k} = OpLabel
"
        );
        let mut last = format!("r{k}");
        for n in 0..60 {
            let _ = writeln!(body, "%w{k}_{n} = OpIMul %uint %{last} %i{k}");
            last = format!("w{k}_{n}");
        }
        let _ = write!(
            body,
            "%done{k} = OpUGreaterThan %bool %{last} %x
OpBranchConditional %done{k} %m{k} %c{k}
%c{k} = OpLabel
%j{k} = OpIAdd %uint %i{k} %one
OpBranch %h{k}
%m{k} = OpLabel
%r{} = OpIAdd %uint %{last} %r0
",
            k + 1
        );
    }
    let _ = write!(body, "OpStore %p %r{LOOPS}");
    surveyed(&stage("", &body), |survey| {
        let survey = survey.expect("within its steps");
        assert!(survey.escapes.len() >= LOOPS && !survey.carried.is_empty());
    });
}

/// The walks nesting multiplies are refused past their bound, and not before it.
#[test]
fn a_survey_takes_no_more_than_its_steps() {
    let mut steps = Steps(Steps::MOST - 1);
    assert_eq!(steps.take(), Ok(()));
    assert_eq!(steps.take(), Err(Refusal::Budget));
}
