use alloc::format;
use alloc::string::String;
use alloc::vec;
use core::fmt::Write;

use tairix_spirv::{assemble, Version};

use super::tests::{agrees, compiled_from, same_as_software};
use crate::program::{Program, Threads, Uniform};
use crate::qpu::{CondField, Instruction, Push};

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
fn what_a_loop_read_last_is_each_lane_s_as_it_left() {
    // What an atomic answers a lane that has left is not its own, whichever of two loops
    // the lanes still turning are in: each lane's last is read past both, and between them.
    let body = "%across = OpBitwiseAnd %uint %x %three
%down = OpShiftRightLogical %uint %x %two
%within = OpBitwiseAnd %uint %down %three
%pc = OpAccessChain %puint %src %zero %x
OpBranch %outer
%outer = OpLabel
%o = OpPhi %uint %zero %entry %no %again
%s = OpPhi %uint %zero %entry %ns %again
OpLoopMerge %after %again None
OpBranch %inner
%inner = OpLabel
%i = OpPhi %uint %zero %outer %ni %turn
OpLoopMerge %between %turn None
OpBranch %count
%count = OpLabel
%last = OpAtomicIAdd %uint %pc %one %zero %one
%inside = OpULessThan %bool %i %within
OpBranchConditional %inside %turn %between
%turn = OpLabel
%ni = OpIAdd %uint %i %one
OpBranch %inner
%between = OpLabel
%ns = OpIAdd %uint %s %last
%outside = OpULessThan %bool %o %across
OpBranchConditional %outside %again %after
%again = OpLabel
%no = OpIAdd %uint %o %one
OpBranch %outer
%after = OpLabel
%most = OpIMul %uint %last %k100
%r = OpIAdd %uint %most %ns
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %r";
    holds(16, 1, body, &[0; 16]);
}

/// The uint function `%found` of a uint `%n`, of `blocks`.
fn finding(blocks: &str) -> String {
    format!(
        "%look = OpTypeFunction %uint %uint
%found = OpFunction %uint None %look
%n = OpFunctionParameter %uint
{blocks}
OpFunctionEnd"
    )
}

/// `%found` of a few of each lane's numbers, stored.
const FOUND: &str = "%few = OpBitwiseAnd %uint %x %three
%r = OpFunctionCall %uint %found %few
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %r";

/// A lane may leave before the turn's load, which is read past the loop by those that leave
/// after it: whether that is little work or enough to be jumped past where none of them is
/// left, and whether the loop is left from its midst or as it ends: there by something else
/// than what was loaded too, which those leaving alone then read there.
#[test]
fn a_lane_returns_from_a_loop_before_what_outlasts_it_is_read() {
    let leaving = [
        // From its midst.
        "%big = OpUGreaterThan %bool %v %k20
OpBranchConditional %big %m %c
%c = OpLabel
%ni = OpIAdd %uint %i %one
OpBranch %h",
        // As it ends.
        "OpBranch %c
%c = OpLabel
%ni = OpIAdd %uint %i %one
%big = OpUGreaterThan %bool %v %k20
OpBranchConditional %big %m %h",
        "%odd = OpBitwiseAnd %uint %n %one
%looks = OpINotEqual %bool %odd %zero
OpSelectionMerge %met None
OpBranchConditional %looks %then %met
%then = OpLabel
%pn = OpAccessChain %puint %src %zero %n
%seen = OpLoad %uint %pn
OpBranch %met
%met = OpLabel
%more = OpPhi %uint %zero %go %seen %then
OpBranch %c
%c = OpLabel
%ni = OpIAdd %uint %i %one
%far = OpIAdd %uint %ni %more
%big = OpUGreaterThan %bool %far %three
OpBranchConditional %big %m %h",
    ];
    for (leaves, work) in leaving
        .into_iter()
        .flat_map(|leaves| [(leaves, 0), (leaves, 40)])
    {
        let mut worked = String::from("%mixed0 = OpLoad %uint %pv\n");
        for k in 0..work {
            let _ = writeln!(worked, "%mixed{} = OpBitwiseXor %uint %mixed{k} %i", k + 1);
        }
        let found = finding(&format!(
            "%start = OpLabel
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
{worked}%v = OpCopyObject %uint %mixed{work}
{leaves}
%m = OpLabel
%most = OpIAdd %uint %v %one
OpReturnValue %most"
        ));
        let text = kernel(16, &found, FOUND);
        for held in [[1, 30, 2, 40], [1, 2, 30, 4], [1, 2, 3, 4], [50, 1, 1, 1]] {
            let src = held.repeat(4);
            same_as_software(&text, &[vec![7; 16], src], &[], [1; 3]);
        }
    }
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

/// Lanes that part and all return leave a batch nothing to run, so nothing laid after
/// where the last of them did is run on into.
#[test]
fn a_workgroup_whose_lanes_all_return_runs_no_other_arm() {
    for low in ["OpReturn", "OpBranch %more\n%more = OpLabel\nOpReturn"] {
        let body = format!(
            "%p = OpAccessChain %puint %buf %zero %x
%high = OpUGreaterThanEqual %bool %l %k7
OpSelectionMerge %join None
OpSwitch %w %other 0 %part
%part = OpLabel
OpSelectionMerge %never None
OpBranchConditional %high %above %below
%above = OpLabel
OpStore %p %one
OpReturn
%below = OpLabel
OpStore %p %two
{low}
%never = OpLabel
OpUnreachable
%other = OpLabel
%made = OpIAdd %uint %x %k100
OpBranch %join
%join = OpLabel
OpStore %p %made"
        );
        holds(16, 3, &body, &[]);
    }
}

/// A batch sent past where a value is made, to a return a barrier keeps its lanes running on
/// from, reaches what reads the value with something written there.
#[test]
fn a_workgroup_running_on_reaches_what_one_arm_made_defined() {
    let body = "%p = OpAccessChain %puint %buf %zero %x
OpControlBarrier %workgroup %workgroup %sem
%made_by = OpIEqual %bool %w %zero
OpSelectionMerge %join None
OpBranchConditional %made_by %make %leave
%make = OpLabel
%made = OpIMul %uint %x %k20
OpBranch %join
%leave = OpLabel
OpStore %p %three
OpReturn
%join = OpLabel
%more = OpIAdd %uint %made %one
OpStore %p %more";
    holds(16, 3, body, &[]);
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

/// Which lanes of four workgroups take an `if`.
#[derive(Copy, Clone, Debug)]
enum Takes {
    /// One of the first workgroup.
    One,
    /// All of the first.
    First,
}

/// An `if` whose one block squares its lanes' numbers `steps` times and stores them, `takes`
/// by some, its block where its condition is true or where it is not: held to the software
/// device, and how many branches and tests of the lanes it compiles to.
fn told(steps: u32, takes: Takes, where_true: bool) -> (usize, usize) {
    let (one, ways) = match (takes, where_true) {
        (Takes::One, true) => ("OpLogicalAnd %bool %goes %waits", "%t %m"),
        (Takes::One, false) => ("OpLogicalOr %bool %stays %leaves", "%m %t"),
        // True of none that stays and of every one that goes, however it is made.
        (Takes::First, true) => ("OpLogicalAnd %bool %goes %is", "%t %m"),
        (Takes::First, false) => ("OpLogicalOr %bool %stays %never", "%m %t"),
    };
    let mut body = format!(
        "%to = OpAccessChain %puint %buf %zero %x
%goes = OpULessThan %bool %w %one
%waits = OpIEqual %bool %l %k7
%stays = OpUGreaterThanEqual %bool %w %one
%leaves = OpINotEqual %bool %l %k7
%is = OpULessThan %bool %l %k64
%never = OpUGreaterThan %bool %l %k64
%tells = {one}
OpSelectionMerge %m None
OpBranchConditional %tells {ways}
%t = OpLabel
%s0 = OpIAdd %uint %x %one
"
    );
    for k in 0..steps {
        let next = k + 1;
        writeln!(body, "%s{next} = OpIMul %uint %s{k} %s{k}").expect("written");
    }
    writeln!(body, "OpStore %to %s{steps}\nOpBranch %m\n%m = OpLabel").expect("written");
    let text = kernel(16, "", body.trim_end());
    same_as_software(&text, &[vec![3; 64], vec![0; 16]], &[], [4, 1, 1]);
    let program = compiled_from(&assemble::admit(&text).expect("admitted"));
    let (mut jumps, mut tests) = (0, 0);
    for word in &program.code {
        match Instruction::decode(*word).expect("decoded") {
            Instruction::Branch(_) => jumps += 1,
            Instruction::Alu(alu) => {
                if let CondField::Flags(flags) = alu.cond {
                    let pushed = [flags.add_push, flags.mul_push];
                    tests += pushed.iter().filter(|push| **push != Push::None).count();
                }
            }
        }
    }
    (jumps, tests)
}

/// What an `if` holds is jumped past where no lane waits for it and its work repays telling,
/// though it be one block alone; what is little work is run through.
#[test]
fn a_block_no_lane_waits_for_is_jumped_past_where_that_repays() {
    for takes in [Takes::One, Takes::First] {
        for where_true in [true, false] {
            let name = format!("{takes:?} {where_true}");
            let (run, tests) = told(2, takes, where_true);
            let (jumped, told) = told(40, takes, where_true);
            assert_eq!((run, jumped), (0, 1), "{name}");
            // What its lanes go by tells whether any does, and nothing tells which wait for
            // it.
            assert_eq!((tests, told), (6, 6), "{name}");
        }
    }
}

/// Lanes leaving a loop within an `if` at turns of their own, none at the first, all wait for
/// what follows it there, and those that never entered the `if` run none of it; whether a
/// turn is worth jumping past or not, and whether the loop ends where it begins or in a
/// block of its own.
#[test]
fn lanes_leaving_a_loop_in_an_if_wait_for_what_follows_it() {
    for (work, latch) in [(1, "b"), (40, "b"), (1, "c"), (40, "c")] {
        let mut body = format!(
            "%p = OpAccessChain %puint %buf %zero %x
%in = OpUGreaterThan %bool %x %three
%few = OpBitwiseAnd %uint %x %three
%n = OpIAdd %uint %few %one
OpSelectionMerge %m None
OpBranchConditional %in %b %m
%b = OpLabel
%i = OpPhi %uint %zero %entry %ni %{latch}
%s0 = OpPhi %uint %x %entry %ns %{latch}
"
        );
        for k in 0..work {
            let next = k + 1;
            writeln!(body, "%s{next} = OpIMul %uint %s{k} %three").expect("written");
        }
        let apart = if latch == "c" {
            "%c = OpLabel\nOpBranch %b\n"
        } else {
            ""
        };
        let rest = format!(
            "%ns = OpIAdd %uint %s{work} %one
%ni = OpIAdd %uint %i %one
%more = OpULessThanEqual %bool %ni %n
OpLoopMerge %after %{latch} None
OpBranchConditional %more %{latch} %after
{apart}%after = OpLabel
%r = OpIAdd %uint %ns %ni
OpStore %p %r
OpBranch %m
%m = OpLabel"
        );
        body.push_str(&rest);
        holds(16, 2, &body, &[0; 32]);
    }
}

/// Of two batches that part at a choice each makes whole, one's lanes all return, each its own
/// way, and run nothing of what the other leaves the construct for, which is laid out next; and
/// the other runs it. Which it is the batch learns only as it runs, whether or not the last of
/// those ways is worth jumping past where none of its lanes take it.
#[test]
fn a_batch_returns_whole_where_another_goes_on() {
    for work in [1, 40] {
        let mut body = String::from(
            "%p = OpAccessChain %puint %buf %zero %x
OpSelectionMerge %n None
OpSwitch %w %b
%b = OpLabel
%hit = OpULessThan %bool %w %two
OpSelectionMerge %m None
OpBranchConditional %hit %some %none
%some = OpLabel
%first = OpIEqual %bool %w %zero
%many = OpSelect %uint %first %k20 %three
%in = OpULessThan %bool %l %many
OpSelectionMerge %rest None
OpBranchConditional %in %few %rest
%few = OpLabel
OpStore %p %x
OpReturn
%rest = OpLabel
OpBranch %m
%none = OpLabel
OpStore %p %l
OpBranch %n
%m = OpLabel
%t0 = OpIAdd %uint %x %k20
",
        );
        for k in 0..work {
            let next = k + 1;
            writeln!(body, "%t{next} = OpIMul %uint %t{k} %three").expect("written");
        }
        let rest = format!(
            "OpStore %p %t{work}
OpReturn
%n = OpLabel
%past = OpAtomicIAdd %uint %p %one %zero %k100"
        );
        body.push_str(&rest);
        holds(16, 4, &body, &[0; 64]);
    }
}

/// Some of a batch's lanes leave an arm for where its choice ends and the rest go on through
/// it: none of them runs another arm laid before the end, which no lane of the batch chose.
#[test]
fn lanes_leaving_an_arm_early_run_no_other_laid_before_they_meet() {
    let body = "%low = OpBitwiseAnd %uint %x %one
%odd = OpIEqual %bool %low %one
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %k100
OpSelectionMerge %m None
OpSwitch %w %m 0 %a 1 %b
%a = OpLabel
OpSelectionMerge %rest None
OpBranchConditional %odd %m %rest
%rest = OpLabel
OpStore %p %one
OpBranch %m
%b = OpLabel
OpStore %p %two
OpBranch %m
%m = OpLabel";
    holds(16, 3, body, &[0; 48]);
}

/// The same of a function that returns early from within a choice its whole workgroup makes:
/// each lane keeps what it returned, whatever returns are laid after.
#[test]
fn a_value_returned_early_is_kept_past_the_returns_laid_after() {
    let decls = "%pick = OpTypeFunction %uint %uint %bool
%chosen = OpFunction %uint None %pick
%group = OpFunctionParameter %uint
%lane = OpFunctionParameter %bool
%start = OpLabel
%first = OpIEqual %bool %group %zero
OpSelectionMerge %after None
OpBranchConditional %first %within %after
%within = OpLabel
OpSelectionMerge %on None
OpBranchConditional %lane %early %on
%early = OpLabel
OpReturnValue %k7
%on = OpLabel
OpReturnValue %k8
%after = OpLabel
OpReturnValue %k20
OpFunctionEnd";
    let body = "%low = OpBitwiseAnd %uint %x %one
%odd = OpIEqual %bool %low %one
%got = OpFunctionCall %uint %chosen %w %odd
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %got";
    let text = kernel(16, decls, body);
    same_as_software(&text, &[vec![7; 32], vec![0; 32]], &[], [2, 1, 1]);
}

/// Lanes going on to a loop's next turn from within a choice its whole workgroup makes run
/// nothing of the turn that is laid after, whichever way of the choice that is.
#[test]
fn lanes_going_round_early_run_no_more_of_the_turn() {
    for ways in ["%u %rest", "%rest %u"] {
        let body = String::from(
            "%low = OpBitwiseAnd %uint %x %one
%odd = OpIEqual %bool %low %one
OpBranch %h
%h = OpLabel
%i = OpPhi %uint %zero %entry %ni %c
%sum = OpPhi %uint %zero %entry %ns %c
%more = OpULessThan %bool %i %three
OpLoopMerge %done %c None
OpBranchConditional %more %t %done
%t = OpLabel
%turn = OpIAdd %uint %i %w
%bit = OpBitwiseAnd %uint %turn %one
%even = OpIEqual %bool %bit %zero
OpSelectionMerge %n None
OpBranchConditional %even WAYS
%u = OpLabel
OpSelectionMerge %v None
OpBranchConditional %odd %c %v
%v = OpLabel
%s1 = OpIAdd %uint %sum %one
OpBranch %c
%rest = OpLabel
%s2 = OpIAdd %uint %sum %k100
OpBranch %n
%n = OpLabel
OpBranch %c
%c = OpLabel
%ns = OpPhi %uint %sum %u %s1 %v %s2 %n
%ni = OpIAdd %uint %i %one
OpBranch %h
%done = OpLabel
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %sum",
        );
        holds(16, 2, &body.replace("WAYS", ways), &[0; 32]);
    }
}

/// A choice between a block and itself is none, whatever it is made by.
#[test]
fn a_choice_between_a_block_and_itself_parts_no_lanes() {
    let body = "%low = OpBitwiseAnd %uint %x %one
%odd = OpIEqual %bool %low %one
OpSelectionMerge %m None
OpBranchConditional %odd %m %m
%m = OpLabel
%got = OpPhi %uint %x %entry
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %got";
    let text = kernel(16, "", body);
    // Versions before this let a branch name one block twice.
    let older = Version { major: 1, minor: 5 };
    let module = assemble::admit_version(&text, older).expect("admitted");
    agrees(module, &text, &[vec![7; 16], vec![0; 16]], &[], [1, 1, 1]);
}

/// The lanes of whichever of a switch's ways is laid out next to it run that as the others do
/// theirs: a case's, or the rest's.
#[test]
fn a_switch_s_lanes_each_run_their_own_case() {
    for rest in ["%other", "%m"] {
        let body = format!(
            "%p = OpAccessChain %puint %buf %zero %x
%sel = OpBitwiseAnd %uint %x %three
OpSelectionMerge %m None
OpSwitch %sel {rest} 0 %first 1 %second
%first = OpLabel
%f = OpIAdd %uint %x %k100
OpStore %p %f
OpBranch %m
%second = OpLabel
%g = OpIMul %uint %x %k20
OpStore %p %g
OpBranch %m
%other = OpLabel
OpStore %p %x
OpBranch %m
%m = OpLabel"
        );
        // Nothing may be laid out that nothing leads to.
        let body = if rest == "%m" {
            body.replace("%other = OpLabel\nOpStore %p %x\nOpBranch %m\n", "")
        } else {
            body
        };
        holds(16, 2, &body, &[0; 32]);
    }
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

/// Odd lanes each storing `values` words they computed, each of the one before
/// and the last stored first, in the block those lanes alone run. The program
/// compiled and held to the software device.
fn stored_apart(values: u32) -> Program {
    let last = values - 1;
    let mut decls = format!("%kn = OpConstant %uint {values}\n%kl = OpConstant %uint {last}\n");
    let mut body = String::from(
        "%odd = OpBitwiseAnd %uint %x %one
%run = OpINotEqual %bool %odd %zero
OpSelectionMerge %m None
OpBranchConditional %run %t %m
%t = OpLabel
%first = OpIMul %uint %x %kn
",
    );
    writeln!(body, "%a{last} = OpIAdd %uint %first %kl").expect("written");
    for k in 0..values {
        let value = 1000 + 3 * k;
        let before = k.checked_sub(1).map_or("x".into(), |k| format!("val{k}"));
        writeln!(decls, "%c{k} = OpConstant %uint {value}").expect("written");
        writeln!(body, "%val{k} = OpIAdd %uint %{before} %c{k}").expect("written");
    }
    for k in (0..values).rev() {
        if k < last {
            writeln!(body, "%a{k} = OpISub %uint %a{} %one", k + 1).expect("written");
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
    // Odd lanes compute values and carry each out through a phi, past as many
    // held for every lane, all of them more than two threads hold: the phi's
    // copies, the block's last instructions, are predicated on the activity
    // flag A holds across all of them, which every fill before a copy loses.
    let values: u32 = 40;
    let mut decls = format!("%kn = OpConstant %uint {values}\n");
    let mut body = String::from(
        "%odd = OpBitwiseAnd %uint %x %one
%run = OpINotEqual %bool %odd %zero
",
    );
    for k in 0..values {
        writeln!(body, "%all{k} = OpIMul %uint %x %c{k}").expect("written");
    }
    body.push_str(
        "OpSelectionMerge %m None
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
            "%p{k} = OpAccessChain %puint %buf %zero %a{k}
%s{k} = OpBitwiseXor %uint %r{k} %all{k}
OpStore %p{k} %s{k}"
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

/// As many values as two threads hold no room for, each of which a block some lanes run
/// gives anew: what each is where its lanes do not run it goes with the branch, a lane at a
/// time by what that is taken for. Every lane's is kept, the branch's block run by all of
/// them or by some.
#[test]
fn values_a_branch_carries_past_its_block_are_kept_however_many() {
    let values: u32 = 96;
    for within in [false, true] {
        let mut decls = format!("%kn = OpConstant %uint {values}\n");
        let mut body = String::from(
            "%odd = OpBitwiseAnd %uint %x %one
%run = OpINotEqual %bool %odd %zero
%in = OpUGreaterThan %bool %x %three
",
        );
        if within {
            body.push_str(
                "OpSelectionMerge %out None
OpBranchConditional %in %first %out
%first = OpLabel
",
            );
        }
        for k in 0..values {
            let value = 1000 + 3 * k;
            writeln!(decls, "%c{k} = OpConstant %uint {value}").expect("written");
            writeln!(body, "%all{k} = OpIMul %uint %x %c{k}").expect("written");
        }
        body.push_str(
            "OpSelectionMerge %m None
OpBranchConditional %run %t %m
%t = OpLabel
",
        );
        for k in 0..values {
            writeln!(body, "%val{k} = OpIAdd %uint %x %c{k}").expect("written");
        }
        body.push_str("OpBranch %m\n%m = OpLabel\n");
        let from = if within { "first" } else { "entry" };
        for k in 0..values {
            writeln!(body, "%r{k} = OpPhi %uint %val{k} %t %all{k} %{from}").expect("written");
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
        if within {
            body.push_str("OpBranch %out\n%out = OpLabel\n");
        }
        let text = kernel(16, &decls, body.trim_end());
        let buffers = [vec![7; 16 * values as usize], vec![0; 16]];
        same_as_software(&text, &buffers, &[], [1, 1, 1]);
    }
}
