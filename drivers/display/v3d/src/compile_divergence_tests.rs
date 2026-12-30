use alloc::format;
use alloc::string::String;
use alloc::vec;
use core::fmt::Write;

use tairix_spirv::assemble;

use super::tests::{compiled_from, same_as_software};
use crate::program::{Program, Threads, Uniform};

/// A compute shader of `size` invocations over the word buffers `%buf`
/// (binding 0, the output) and `%src` (binding 1), with a workgroup array of
/// 64 words, `%shared`, whose body reads `%x`, the global x, `%w`, the
/// workgroup's x, and `%l`, the local index.
fn kernel(size: u32, decls: &str, body: &str) -> alloc::string::String {
    format!(
        r#"OpCapability Shader
OpExtension "SPV_KHR_storage_buffer_storage_class"
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %gid %wid %lid %buf %src %shared
OpExecutionMode %main LocalSize {size} 1 1
OpDecorate %gid BuiltIn GlobalInvocationId
OpDecorate %wid BuiltIn WorkgroupId
OpDecorate %lid BuiltIn LocalInvocationIndex
OpDecorate %rta ArrayStride 4
OpMemberDecorate %block 0 Offset 0
OpDecorate %block Block
OpDecorate %buf DescriptorSet 0
OpDecorate %buf Binding 0
OpDecorate %src DescriptorSet 0
OpDecorate %src Binding 1
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%uint = OpTypeInt 32 0
%v3 = OpTypeVector %uint 3
%pv3 = OpTypePointer Input %v3
%pu_in = OpTypePointer Input %uint
%gid = OpVariable %pv3 Input
%wid = OpVariable %pv3 Input
%lid = OpVariable %pu_in Input
%rta = OpTypeRuntimeArray %uint
%block = OpTypeStruct %rta
%pblock = OpTypePointer StorageBuffer %block
%buf = OpVariable %pblock StorageBuffer
%src = OpVariable %pblock StorageBuffer
%puint = OpTypePointer StorageBuffer %uint
%zero = OpConstant %uint 0
%one = OpConstant %uint 1
%two = OpConstant %uint 2
%three = OpConstant %uint 3
%k7 = OpConstant %uint 7
%k8 = OpConstant %uint 8
%k15 = OpConstant %uint 15
%k20 = OpConstant %uint 20
%k64 = OpConstant %uint 64
%k100 = OpConstant %uint 100
%arr = OpTypeArray %uint %k64
%parr = OpTypePointer Workgroup %arr
%pshared = OpTypePointer Workgroup %uint
%shared = OpVariable %parr Workgroup
%workgroup = OpConstant %uint 2
%sem = OpConstant %uint 264
{decls}
%main = OpFunction %void None %fn
%entry = OpLabel
%id = OpLoad %v3 %gid
%x = OpCompositeExtract %uint %id 0
%wv = OpLoad %v3 %wid
%w = OpCompositeExtract %uint %wv 0
%l = OpLoad %uint %lid
{body}
OpReturn
OpFunctionEnd
"#
    )
}

/// `body` run over 32 invocations in two workgroups of 16, `src` holding
/// `src`, held to the software device.
fn holds(size: u32, groups: u32, body: &str, src: &[u32]) {
    let text = kernel(size, "", body);
    let invocations = (size * groups) as usize;
    same_as_software(
        &text,
        &[vec![7; invocations], src.to_vec()],
        &[],
        [groups, 1, 1],
    );
}

#[test]
fn a_lane_leaving_a_loop_for_the_next_block_runs_no_more_of_it() {
    // A loop of one block, each lane repeating it its own count of times and
    // counting each turn in memory, which a turn too many would show.
    let body = "%n = OpBitwiseAnd %uint %x %three
%trips = OpIAdd %uint %n %one
%pc = OpAccessChain %puint %src %zero %x
OpBranch %b
%b = OpLabel
%c = OpPhi %uint %zero %entry %nc %b
%old = OpAtomicIAdd %uint %pc %one %zero %one
%nc = OpIAdd %uint %c %one
%more = OpULessThan %bool %nc %trips
OpLoopMerge %done %b None
OpBranchConditional %more %b %done
%done = OpLabel
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %nc";
    holds(16, 1, body, &[0; 16]);
}

#[test]
fn a_value_a_lane_leaves_a_loop_with_outlasts_the_loop() {
    // The merge's phi, written by lanes leaving from the header and by a
    // break, must keep each early leaver's value as the others repeat.
    let body = "OpBranch %h
%h = OpLabel
%i = OpPhi %uint %zero %entry %ni %c
%s = OpPhi %uint %zero %entry %ns %c
OpLoopMerge %m %c None
OpBranch %chk
%chk = OpLabel
%go = OpULessThan %bool %i %x
OpBranchConditional %go %body %m
%body = OpLabel
%ns = OpIAdd %uint %s %i
%big = OpUGreaterThan %bool %ns %k20
OpBranchConditional %big %m %c
%c = OpLabel
%ni = OpIAdd %uint %i %one
OpBranch %h
%m = OpLabel
%r = OpPhi %uint %s %chk %ns %body
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %r";
    holds(16, 2, body, &[0; 32]);
}

#[test]
fn lanes_returning_in_one_arm_of_a_uniform_choice_never_run_the_other() {
    let body = "%first = OpIEqual %bool %w %zero
OpSelectionMerge %join None
OpBranchConditional %first %then %else
%then = OpLabel
%hi = OpUGreaterThanEqual %bool %x %k8
OpSelectionMerge %go None
OpBranchConditional %hi %ret %go
%ret = OpLabel
OpReturn
%go = OpLabel
%p1 = OpAccessChain %puint %buf %zero %x
OpStore %p1 %one
OpBranch %join
%else = OpLabel
%p2 = OpAccessChain %puint %buf %zero %x
OpStore %p2 %two
OpBranch %join
%join = OpLabel";
    holds(16, 2, body, &[0; 32]);
}

#[test]
fn a_workgroup_returning_before_a_barrier_writes_nothing_after_it() {
    let body = "%first = OpIEqual %bool %w %zero
OpSelectionMerge %on None
OpBranchConditional %first %ret %on
%ret = OpLabel
OpReturn
%on = OpLabel
%ps = OpAccessChain %pshared %shared %l
OpStore %ps %l
OpControlBarrier %workgroup %workgroup %sem
%r = OpISub %uint %k15 %l
%pr = OpAccessChain %pshared %shared %r
%v = OpLoad %uint %pr
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %v";
    holds(16, 2, body, &[0; 32]);
}

/// Past a barrier a lane that has returned still runs to the end, so it reaches the
/// join after its return with none of the join's values given it, whichever arm is
/// laid out next to it.
#[test]
fn a_workgroup_returning_between_a_barrier_and_a_join_reaches_the_join_defined() {
    for arms in ["%first 2 %second", "%second 0 %first 1 %first"] {
        let body = format!(
            "%early = OpIEqual %bool %w %one
OpControlBarrier %workgroup %workgroup %sem
OpSelectionMerge %join None
OpSwitch %w {arms}
%first = OpLabel
OpSelectionMerge %leave None
OpBranchConditional %early %leave %stay
%stay = OpLabel
OpBranch %join
%leave = OpLabel
OpReturn
%second = OpLabel
OpBranch %join
%join = OpLabel
%kept = OpPhi %uint %x %stay %k100 %second
%sum = OpIAdd %uint %kept %one
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %sum"
        );
        holds(16, 3, &body, &[]);
    }
}

#[test]
fn lanes_never_dispatched_keep_no_loop_going() {
    // Eight invocations: half a batch's lanes are never dispatched, read
    // nothing, and so never see the flag that lets every dispatched lane
    // leave at once.
    let body = "%pf = OpAccessChain %puint %src %zero %x
%flag = OpLoad %uint %pf
OpBranch %h
%h = OpLabel
%i = OpPhi %uint %zero %entry %ni %c
%stop = OpINotEqual %bool %flag %zero
OpLoopMerge %m %c None
OpBranchConditional %stop %m %c
%c = OpLabel
%ni = OpIAdd %uint %i %one
OpBranch %h
%m = OpLabel
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %i";
    holds(8, 1, body, &[1; 8]);
}

#[test]
fn an_inner_loop_s_blocks_skip_to_its_own_latch() {
    // Low lanes break from the inner loop early; the rest return at its
    // third turn, before the work between, which a skip then passes: the
    // early lanes, waiting for the inner loop's end, must still reach it.
    let body = "OpBranch %oh
%oh = OpLabel
%o = OpPhi %uint %zero %entry %no %oc
OpLoopMerge %om %oc None
OpBranch %ochk
%ochk = OpLabel
%ogo = OpULessThan %bool %o %one
OpBranchConditional %ogo %ih %om
%ih = OpLabel
%j = OpPhi %uint %zero %ochk %nj %ic
OpLoopMerge %im %ic None
OpBranch %ib
%ib = OpLabel
%late = OpUGreaterThanEqual %bool %j %two
OpSelectionMerge %stay None
OpBranchConditional %late %ret %stay
%ret = OpLabel
OpReturn
%stay = OpLabel
%t1 = OpIMul %uint %j %three
%t2 = OpIAdd %uint %t1 %x
%t3 = OpBitwiseXor %uint %t2 %k7
%t4 = OpShiftLeftLogical %uint %t3 %one
%t5 = OpIAdd %uint %t4 %t1
%t6 = OpIMul %uint %t5 %t2
%low = OpULessThan %bool %x %k8
%m2 = OpBitwiseAnd %uint %x %one
%turn = OpIEqual %bool %j %m2
%brk = OpLogicalAnd %bool %low %turn
OpBranchConditional %brk %im %ic
%ic = OpLabel
%nj = OpIAdd %uint %j %one
OpBranch %ih
%im = OpLabel
%kept = OpBitwiseAnd %uint %t6 %zero
%mark = OpIAdd %uint %j %k100
%marked = OpIAdd %uint %mark %kept
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %marked
OpBranch %oc
%oc = OpLabel
%no = OpIAdd %uint %o %one
OpBranch %oh
%om = OpLabel";
    holds(16, 1, body, &[0; 16]);
}

#[test]
fn a_switch_of_one_edge_gives_every_lane_its_copies() {
    let body = "%sel = OpBitwiseAnd %uint %x %three
OpSelectionMerge %m None
OpSwitch %sel %m 0 %m
%m = OpLabel
%v = OpPhi %uint %x %entry
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %v";
    holds(16, 1, body, &[0; 16]);
}

#[test]
fn a_loop_latch_reads_its_phis_whole_when_no_lane_enters_the_body() {
    // A continue from inside the body: the latch's phi is copied along both
    // its edges, and every lane's count, read from the buffer, is zero.
    let body = "%pn = OpAccessChain %puint %src %zero %x
%n = OpLoad %uint %pn
OpBranch %h
%h = OpLabel
%i = OpPhi %uint %zero %entry %ni %c
%s = OpPhi %uint %zero %entry %ns %c
%go = OpULessThan %bool %i %n
OpLoopMerge %m %c None
OpBranchConditional %go %b %m
%b = OpLabel
%odd = OpBitwiseAnd %uint %x %one
%cnd = OpINotEqual %bool %odd %zero
OpSelectionMerge %e None
OpBranchConditional %cnd %t %e
%t = OpLabel
%s1 = OpIAdd %uint %s %one
OpBranch %c
%e = OpLabel
%s2 = OpIAdd %uint %s %two
OpBranch %c
%c = OpLabel
%ns = OpPhi %uint %s1 %t %s2 %e
%ni = OpIAdd %uint %i %one
OpBranch %h
%m = OpLabel
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %s";
    holds(16, 1, body, &[0; 16]);
}

#[test]
fn values_swapped_on_a_divergent_back_edge_keep_each_lane_s_pair() {
    let body = "%five = OpIAdd %uint %two %three
%nine = OpIAdd %uint %five %three
OpBranch %h
%h = OpLabel
%i = OpPhi %uint %zero %entry %ni %c
%a = OpPhi %uint %five %entry %bb %c
%bb = OpPhi %uint %nine %entry %a %c
%go = OpULessThan %bool %i %x
OpLoopMerge %m %c None
OpBranchConditional %go %c %m
%c = OpLabel
%ni = OpIAdd %uint %i %one
OpBranch %h
%m = OpLabel
%hund = OpIMul %uint %a %k100
%r = OpIAdd %uint %hund %bb
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %r";
    holds(16, 1, body, &[0; 16]);
}

/// Odd lanes each storing `values` words they computed, all live at the
/// first store, in the block those lanes alone run. The program compiled
/// and held to the software device.
fn stored_apart(values: u32) -> Program {
    let mut decls = format!("%kn = OpConstant %uint {values}\n");
    let mut body = String::from(
        "%odd = OpBitwiseAnd %uint %x %one
%run = OpINotEqual %bool %odd %zero
OpSelectionMerge %m None
OpBranchConditional %run %t %m
%t = OpLabel
%a0 = OpIMul %uint %x %kn
",
    );
    for k in 0..values {
        let value = 1000 + 3 * k;
        writeln!(decls, "%c{k} = OpConstant %uint {value}").expect("written");
        writeln!(body, "%val{k} = OpIAdd %uint %x %c{k}").expect("written");
    }
    for k in 0..values {
        if k > 0 {
            writeln!(body, "%a{k} = OpIAdd %uint %a{} %one", k - 1).expect("written");
        }
        writeln!(
            body,
            "%p{k} = OpAccessChain %puint %buf %zero %a{k}\nOpStore %p{k} %val{k}"
        )
        .expect("written");
    }
    body.push_str("OpBranch %m\n%m = OpLabel");
    let text = kernel(16, &decls, &body);
    same_as_software(
        &text,
        &[vec![7; 16 * values as usize], vec![0; 16]],
        &[],
        [1, 1, 1],
    );
    compiled_from(&assemble::admit(&text).expect("admitted"))
}

#[test]
fn a_divergent_block_four_threads_cannot_hold_runs_at_two() {
    // More values than four threads' registers hold and fewer than two's:
    // four threads, which never spill, give way to two, which hold them all.
    let program = stored_apart(40);
    assert_eq!(program.threads, Threads::Two);
    assert!(!program.uniforms.contains(&Uniform::Scratch), "spilled");
}

#[test]
fn values_spilled_where_lanes_run_apart_keep_each_lane_s_activity() {
    // More values than two threads hold, each filled where flag A holds the
    // lanes' activity, which every fill's thread switch loses.
    let program = stored_apart(96);
    assert_eq!(program.threads, Threads::Two);
    assert!(
        program.uniforms.contains(&Uniform::Scratch),
        "nothing spilled"
    );
}

#[test]
fn values_carried_out_of_a_block_some_lanes_run_keep_their_activity() {
    // Odd lanes compute values and carry each out through a phi, the values
    // and the phis more than two threads hold: the phi's copies, the block's
    // last instructions, are predicated on the activity flag A holds across
    // all of them, which every fill before a copy loses.
    let values: u32 = 40;
    let mut decls = format!("%kn = OpConstant %uint {values}\n");
    let mut body = String::from(
        "%odd = OpBitwiseAnd %uint %x %one
%run = OpINotEqual %bool %odd %zero
OpSelectionMerge %m None
OpBranchConditional %run %t %m
%t = OpLabel
",
    );
    for k in 0..values {
        let value = 1000 + 3 * k;
        writeln!(decls, "%c{k} = OpConstant %uint {value}").expect("written");
        writeln!(body, "%val{k} = OpIAdd %uint %x %c{k}").expect("written");
    }
    body.push_str("OpBranch %m\n%m = OpLabel\n");
    for k in 0..values {
        writeln!(body, "%r{k} = OpPhi %uint %val{k} %t %x %entry").expect("written");
    }
    body.push_str("%a0 = OpIMul %uint %x %kn\n");
    for k in 0..values {
        if k > 0 {
            writeln!(body, "%a{k} = OpIAdd %uint %a{} %one", k - 1).expect("written");
        }
        writeln!(
            body,
            "%p{k} = OpAccessChain %puint %buf %zero %a{k}\nOpStore %p{k} %r{k}"
        )
        .expect("written");
    }
    let text = kernel(16, &decls, body.trim_end());
    same_as_software(
        &text,
        &[vec![7; 16 * values as usize], vec![0; 16]],
        &[],
        [1, 1, 1],
    );
    let program = compiled_from(&assemble::admit(&text).expect("admitted"));
    assert!(
        program.uniforms.contains(&Uniform::Scratch),
        "nothing spilled"
    );
}
