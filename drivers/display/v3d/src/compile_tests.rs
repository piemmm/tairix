use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write;

use tairix_gpu::testing::compute::SoftwareGpu;
use tairix_spirv::{assemble, Admitted, Module};

use super::flow::Flow;
use super::mach::Loc;
use super::select::{select, Selected};
use super::{compile, lanes};
use crate::admit::{admit, Layout};
use crate::model::{run, Memory, Supply};
use crate::program::{Program, Threads};

/// The entry point of `text` compiled, and admitted as the driver admits it.
fn compiled(text: &str) -> Program {
    compiled_from(&assemble::admit(text).unwrap_or_else(|refusal| panic!("{refusal:?} in\n{text}")))
}

/// The committed module `spirv` admitted.
fn admitted(spirv: &[u8]) -> Admitted {
    Admitted::new(Module::decode(spirv).expect("decoded")).expect("admitted")
}

/// `admitted`'s first entry point compiled and admitted as the driver
/// admits it.
pub(super) fn compiled_from(admitted: &Admitted) -> Program {
    try_compiled(admitted).unwrap_or_else(|refusal| panic!("compiled: {refusal:?}"))
}

/// `admitted`'s first entry point compiled, then admitted as the driver
/// admits it.
fn try_compiled(admitted: &Admitted) -> Result<Program, super::Refusal> {
    let entry = admitted
        .entry_points()
        .first()
        .expect("an entry point")
        .clone();
    let specialized = admitted.specialize(&[]).expect("specialized");
    let size = specialized.workgroup_size(0).expect("a size");
    let mut shader =
        tairix_shaderir::lower(admitted, &entry, &specialized, size, lanes(size)).expect("lowered");
    let flow = Flow::of(&shader);
    for threads in [Threads::Four, Threads::Two] {
        let Some(selected) = flow
            .as_ref()
            .ok()
            .and_then(|flow| select(&mut shader, flow, threads).ok())
        else {
            continue;
        };
        if let Some((block, inst)) = undefined_read(&selected) {
            panic!(
                "machine block {block} reads a temporary not written on every path at {inst}:\n{:#?}",
                selected.blocks[block]
            );
        }
    }
    let program = compile(shader)?;
    let bindings = program.bindings.clone();
    let layout = Layout {
        bindings: &bindings,
        max_workgroup_bytes: 1 << 16,
        max_scratch_bytes: 1 << 20,
        push_bytes: 256,
    };
    admit(&program, &layout).unwrap_or_else(|refusal| panic!("{refusal:?}"));
    Ok(program)
}

/// The first read selection makes — an operand, or what a predicated or
/// packed write keeps — of a temporary not written whole on every path to
/// it, by machine block and instruction. Admission sees registers after
/// allocation, where an earlier occupant's write can hide such a read.
fn undefined_read(selected: &Selected) -> Option<(usize, usize)> {
    let blocks = &selected.blocks;
    let words = selected.temps.len().div_ceil(64);
    // Each instruction's reads checked against `set`, then its whole write
    // added: the first unwritten read's place, if any.
    let through = |k: usize, set: &mut [u64]| -> Option<usize> {
        let mut first = None;
        for (at, inst) in blocks[k].insts.iter().enumerate() {
            let kept = inst.dst.filter(|_| inst.writes_partly());
            for loc in inst.reads().chain(kept) {
                if let Loc::Temp(t) = loc {
                    if set[t as usize / 64] & (1 << (t % 64)) == 0 {
                        first = first.or(Some(at));
                    }
                }
            }
            if let (Some(Loc::Temp(t)), false) = (inst.dst, inst.writes_partly()) {
                set[t as usize / 64] |= 1 << (t % 64);
            }
        }
        first
    };
    let mut entry = vec![vec![u64::MAX; words]; blocks.len()];
    entry[0].fill(0);
    let mut reached = vec![false; blocks.len()];
    reached[0] = true;
    let mut changed = true;
    while changed {
        changed = false;
        for k in 0..blocks.len() {
            if !reached[k] {
                continue;
            }
            let mut set = entry[k].clone();
            through(k, &mut set);
            for next in blocks[k].successors(k).filter(|&n| n < blocks.len()) {
                for (word, &bits) in entry[next].iter_mut().zip(&set) {
                    let meet = *word & bits;
                    changed |= meet != *word || !reached[next];
                    *word = meet;
                }
                reached[next] = true;
            }
        }
    }
    (0..blocks.len())
        .filter(|&k| reached[k])
        .find_map(|k| through(k, &mut entry[k].clone()).map(|at| (k, at)))
}

/// `program` run over `groups` workgroups with the buffer of `buffers` at
/// each binding's number bound there: what each buffer holds afterwards.
fn ran(program: &Program, buffers: &[Vec<u32>], push: &[u32], groups: [u32; 3]) -> Vec<Vec<u32>> {
    ran_skewed(program, buffers, (push, groups), 0)
}

/// [`ran`] on a model whose SFU estimates miss by up to `sfu_skew` ULPs.
pub(super) fn ran_skewed(
    program: &Program,
    buffers: &[Vec<u32>],
    (push, groups): (&[u32], [u32; 3]),
    sfu_skew: u32,
) -> Vec<Vec<u32>> {
    let mut memory = Memory {
        words: vec![0; 1 << 20],
    };
    let mut places = Vec::new();
    let mut at = 0x1000u32;
    for words in buffers {
        let first = (at / 4) as usize;
        memory.words[first..first + words.len()].copy_from_slice(words);
        places.push((at, u32::try_from(words.len() * 4).expect("small")));
        at += (u32::try_from(words.len()).expect("small") * 4)
            .next_multiple_of(0x1000)
            .max(0x1000);
    }
    let descriptors = program
        .bindings
        .iter()
        .map(|binding| vec![places[binding.number as usize]])
        .collect();
    let push_address = at;
    memory.words[(at / 4) as usize..(at / 4) as usize + push.len()].copy_from_slice(push);
    let supply = Supply {
        push: push.to_vec(),
        push_address,
        descriptors,
        workgroups: groups,
        workgroup_memory: 0x30_0000,
        scratch: 0x38_0000,
        discard: 0x3f_0000,
        steps: 0,
        sfu_skew,
    };
    run(program, &mut memory, &supply).unwrap_or_else(|fault| panic!("{fault:?}"));
    let mut out = Vec::new();
    let mut at = 0x1000u32;
    for words in buffers {
        let first = (at / 4) as usize;
        out.push(memory.words[first..first + words.len()].to_vec());
        at += (u32::try_from(words.len()).expect("small") * 4)
            .next_multiple_of(0x1000)
            .max(0x1000);
    }
    out
}

/// A compute shader over one storage buffer of words, `%buf`, whose body
/// reads `%x`, the invocation's global x.
fn over_buffer(size: u32, decls: &str, body: &str) -> alloc::string::String {
    alloc::format!(
        r#"OpCapability Shader
OpExtension "SPV_KHR_storage_buffer_storage_class"
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %gid %buf
OpExecutionMode %main LocalSize {size} 1 1
OpDecorate %gid BuiltIn GlobalInvocationId
OpDecorate %rta ArrayStride 4
OpMemberDecorate %block 0 Offset 0
OpDecorate %block Block
OpDecorate %buf DescriptorSet 0
OpDecorate %buf Binding 0
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%uint = OpTypeInt 32 0
%int = OpTypeInt 32 1
%float = OpTypeFloat 32
%v3 = OpTypeVector %uint 3
%pv3 = OpTypePointer Input %v3
%gid = OpVariable %pv3 Input
%rta = OpTypeRuntimeArray %uint
%block = OpTypeStruct %rta
%pblock = OpTypePointer StorageBuffer %block
%buf = OpVariable %pblock StorageBuffer
%puint = OpTypePointer StorageBuffer %uint
%zero = OpConstant %uint 0
%one = OpConstant %uint 1
{decls}
%main = OpFunction %void None %fn
%entry = OpLabel
%id = OpLoad %v3 %gid
%x = OpCompositeExtract %uint %id 0
{body}
OpReturn
OpFunctionEnd
"#
    )
}

#[test]
fn each_invocation_stores_the_square_of_its_index() {
    let text = over_buffer(
        16,
        "",
        "%p = OpAccessChain %puint %buf %zero %x\n%v = OpIMul %uint %x %x\nOpStore %p %v",
    );
    let program = compiled(&text);
    let out = ran(&program, &[vec![7; 20]], &[], [1, 1, 1]);
    let expected: Vec<u32> = (0..20).map(|i| if i < 16 { i * i } else { 7 }).collect();
    assert_eq!(out[0], expected);
}

#[test]
fn every_pinned_pass_runs_as_the_software_device_runs_it() {
    let gpu = SoftwareGpu::new(crate::program::LANES).expect("a software device");
    for pinned in tairix_shaders::SET {
        let sample = (pinned.sample)().expect("a sample");
        let program = try_compiled(&admitted(pinned.spirv))
            .unwrap_or_else(|refusal| panic!("{}: {refusal:?}", pinned.name));
        let buffers: Vec<&[u32]> = sample.buffers.iter().map(Vec::as_slice).collect();
        let expected = gpu
            .run(
                admitted(pinned.spirv),
                &sample.push,
                &buffers,
                sample.groups,
            )
            .expect("ran on the software device");
        let got = ran(&program, &sample.buffers, &sample.push, sample.groups);
        assert_eq!(got, expected, "{} on the QPU model", pinned.name);
    }
}

/// A compute shader of 64 invocations reading the words of buffers 0 to
/// `inputs` at its index as `%w0`, `%w1`, …, running `body`, and storing its
/// `%rw` at the index in the buffer after them.
pub(super) fn operation(inputs: usize, body: &str) -> alloc::string::String {
    let mut names = alloc::string::String::new();
    let mut decorations = alloc::string::String::new();
    let mut variables = alloc::string::String::new();
    let mut loads = alloc::string::String::new();
    for k in 0..=inputs {
        let _ = write!(names, " %b{k}");
        let _ = writeln!(
            decorations,
            "OpDecorate %b{k} DescriptorSet 0\nOpDecorate %b{k} Binding {k}"
        );
        let _ = writeln!(variables, "%b{k} = OpVariable %pblock StorageBuffer");
        let _ = writeln!(loads, "%p{k} = OpAccessChain %puint %b{k} %zero %x");
        if k < inputs {
            let _ = writeln!(loads, "%w{k} = OpLoad %uint %p{k}");
        }
    }
    alloc::format!(
        r#"OpCapability Shader
OpExtension "SPV_KHR_storage_buffer_storage_class"
%glsl = OpExtInstImport "GLSL.std.450"
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %gid{names}
OpExecutionMode %main LocalSize 64 1 1
OpDecorate %gid BuiltIn GlobalInvocationId
OpDecorate %rta ArrayStride 4
OpMemberDecorate %block 0 Offset 0
OpDecorate %block Block
{decorations}%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%uint = OpTypeInt 32 0
%int = OpTypeInt 32 1
%float = OpTypeFloat 32
%parts = OpTypeStruct %float %int
%v3 = OpTypeVector %uint 3
%pv3 = OpTypePointer Input %v3
%gid = OpVariable %pv3 Input
%rta = OpTypeRuntimeArray %uint
%block = OpTypeStruct %rta
%pblock = OpTypePointer StorageBuffer %block
{variables}%puint = OpTypePointer StorageBuffer %uint
%zero = OpConstant %uint 0
%one = OpConstant %uint 1
%main = OpFunction %void None %fn
%entry = OpLabel
%id = OpLoad %v3 %gid
%x = OpCompositeExtract %uint %id 0
{loads}{body}
OpStore %p{inputs} %rw
OpReturn
OpFunctionEnd
"#
    )
}

/// [`operation`] computing `%r` by `op` from `%a` and `%b`, buffers 0 and 1's
/// words read as `ty`, and storing it in buffer 2.
fn binary(ty: &str, op: &str) -> alloc::string::String {
    let conv = |name: &str, reg: &str| {
        if ty == "%uint" {
            alloc::format!("%{name} = OpCopyObject %uint {reg}")
        } else {
            alloc::format!("%{name} = OpBitcast {ty} {reg}")
        }
    };
    let back = if op.ends_with("%bool") {
        "%rw = OpSelect %uint %r %one %zero"
    } else if ty == "%uint" {
        "%rw = OpCopyObject %uint %r"
    } else {
        "%rw = OpBitcast %uint %r"
    };
    operation(
        2,
        &alloc::format!(
            "{}\n{}\n%r = {op} %a %b\n{back}",
            conv("a", "%w0"),
            conv("b", "%w1")
        ),
    )
}

/// Operands that reach the edges as well as the middle: zero, one, the
/// extremes, small counts and random words.
fn operands(seed: u64) -> Vec<u32> {
    let mut rng = tairix_fuzzseed::Prng::new(seed);
    let edges = [
        0u32,
        1,
        2,
        31,
        32,
        33,
        0x7fff_ffff,
        0x8000_0000,
        u32::MAX,
        u32::MAX - 1,
        16,
        255,
        256,
        65535,
        65536,
        3,
    ];
    (0..64)
        .map(|i| {
            edges.get(i).copied().unwrap_or_else(|| {
                rng.next_u32() >> u32::try_from(rng.below(32)).expect("below 32")
            })
        })
        .collect()
}

#[test]
fn every_integer_operation_computes_what_the_software_device_does() {
    let gpu = SoftwareGpu::new(crate::program::LANES).expect("a software device");
    let a = operands(1);
    let mut b = operands(2);
    b.rotate_left(5);
    let cases = [
        ("%uint", "OpIAdd %uint"),
        ("%uint", "OpISub %uint"),
        ("%uint", "OpIMul %uint"),
        ("%uint", "OpUDiv %uint"),
        ("%uint", "OpUMod %uint"),
        ("%int", "OpSDiv %int"),
        ("%int", "OpSRem %int"),
        ("%int", "OpSMod %int"),
        ("%uint", "OpBitwiseAnd %uint"),
        ("%uint", "OpBitwiseOr %uint"),
        ("%uint", "OpBitwiseXor %uint"),
        ("%uint", "OpShiftLeftLogical %uint"),
        ("%uint", "OpShiftRightLogical %uint"),
        ("%int", "OpShiftRightArithmetic %int"),
        ("%uint", "OpULessThan %bool"),
        ("%uint", "OpULessThanEqual %bool"),
        ("%uint", "OpUGreaterThan %bool"),
        ("%uint", "OpUGreaterThanEqual %bool"),
        ("%int", "OpSLessThan %bool"),
        ("%int", "OpSLessThanEqual %bool"),
        ("%int", "OpSGreaterThan %bool"),
        ("%int", "OpSGreaterThanEqual %bool"),
        ("%uint", "OpIEqual %bool"),
        ("%uint", "OpINotEqual %bool"),
    ];
    for (ty, op) in cases {
        let text = binary(ty, op);
        let module = assemble::admit(&text).unwrap_or_else(|refusal| panic!("{refusal:?} in {op}"));
        let program = compiled_from(&module);
        let buffers = [a.clone(), b.clone(), vec![0; 64]];
        let views: Vec<&[u32]> = buffers.iter().map(Vec::as_slice).collect();
        let expected = gpu.run(module, &[], &views, [1, 1, 1]).expect("ran");
        let got = ran(&program, &buffers, &[], [1, 1, 1]);
        for k in 0..64 {
            assert_eq!(
                got[2][k], expected[2][k],
                "{op} of {:#x} and {:#x}",
                a[k], b[k]
            );
        }
    }
}

/// `text` run over `buffers` on the model and on the software device, each
/// buffer's words after compared.
pub(super) fn same_as_software(text: &str, buffers: &[Vec<u32>], push: &[u32], groups: [u32; 3]) {
    let gpu = SoftwareGpu::new(crate::program::LANES).expect("a software device");
    let module = assemble::admit(text).unwrap_or_else(|refusal| panic!("{refusal:?} in\n{text}"));
    let program = compiled_from(&module);
    let views: Vec<&[u32]> = buffers.iter().map(Vec::as_slice).collect();
    let expected = gpu.run(module, push, &views, groups).expect("ran");
    let got = ran(&program, buffers, push, groups);
    assert_eq!(got, expected, "{text}");
}

#[test]
fn a_divergent_choice_runs_each_lane_down_its_own_side() {
    let body = "%odd = OpBitwiseAnd %uint %x %one
%c = OpINotEqual %bool %odd %zero
OpSelectionMerge %m None
OpBranchConditional %c %t %e
%t = OpLabel
%tv = OpIMul %uint %x %k3
OpBranch %m
%e = OpLabel
%ev = OpIAdd %uint %x %k100
OpBranch %m
%m = OpLabel
%v = OpPhi %uint %tv %t %ev %e
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %v";
    let text = over_buffer(
        32,
        "%k3 = OpConstant %uint 3\n%k100 = OpConstant %uint 100",
        body,
    );
    same_as_software(&text, &[vec![0; 32]], &[], [1, 1, 1]);
}

#[test]
fn a_loop_each_lane_leaves_after_its_own_count_keeps_each_lane_s_sum() {
    let body = "OpBranch %h
%h = OpLabel
%i = OpPhi %uint %zero %entry %ni %c
%s = OpPhi %uint %zero %entry %ns %c
%go = OpULessThan %bool %i %x
OpLoopMerge %m %c None
OpBranchConditional %go %b %m
%b = OpLabel
%ns = OpIAdd %uint %s %i
OpBranch %c
%c = OpLabel
%ni = OpIAdd %uint %i %one
OpBranch %h
%m = OpLabel
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %s";
    let text = over_buffer(32, "", body);
    same_as_software(&text, &[vec![0; 32]], &[], [1, 1, 1]);
}

#[test]
fn a_break_from_a_loop_carries_the_value_it_left_with() {
    let body = "OpBranch %h
%h = OpLabel
%i = OpPhi %uint %zero %entry %ni %c
%last = OpPhi %uint %zero %entry %sq %c
OpLoopMerge %m %c None
OpBranch %b
%b = OpLabel
%sq = OpIMul %uint %i %i
%done = OpUGreaterThan %bool %sq %x
OpBranchConditional %done %m %c
%c = OpLabel
%ni = OpIAdd %uint %i %one
OpBranch %h
%m = OpLabel
%out = OpIAdd %uint %sq %last
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %out";
    let text = over_buffer(32, "", body);
    same_as_software(&text, &[vec![0; 32]], &[], [1, 1, 1]);
}

#[test]
fn workgroup_memory_is_shared_across_the_batches_of_a_workgroup_after_a_barrier() {
    // Each of 64 invocations writes its index's square, then reads its
    // mirror's.
    let decls = "%k64 = OpConstant %uint 64
%k63 = OpConstant %uint 63
%arr = OpTypeArray %uint %k64
%parr = OpTypePointer Workgroup %arr
%pw = OpTypePointer Workgroup %uint
%shared = OpVariable %parr Workgroup
%k2 = OpConstant %uint 2
%k264 = OpConstant %uint 264";
    let body = "%lx = OpBitwiseAnd %uint %x %k63
%sq = OpIMul %uint %lx %lx
%mine = OpAccessChain %pw %shared %lx
OpStore %mine %sq
OpControlBarrier %k2 %k2 %k264
%mirror = OpISub %uint %k63 %lx
%theirs = OpAccessChain %pw %shared %mirror
%v = OpLoad %uint %theirs
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %v";
    let text =
        over_buffer(64, decls, body).replace(r#""main" %gid %buf"#, r#""main" %gid %buf %shared"#);
    same_as_software(&text, &[vec![0; 128]], &[], [2, 1, 1]);
}

#[test]
fn atomics_on_a_buffer_and_on_workgroup_memory_count_every_invocation() {
    let decls = "%arr1 = OpTypeArray %uint %one
%parr = OpTypePointer Workgroup %arr1
%pw = OpTypePointer Workgroup %uint
%shared = OpVariable %parr Workgroup
%k2 = OpConstant %uint 2
%k264 = OpConstant %uint 264
%k31 = OpConstant %uint 31";
    let body = "%counter = OpAccessChain %puint %buf %zero %zero
%old = OpAtomicIAdd %uint %counter %one %zero %one
%slot = OpAccessChain %pw %shared %zero
%m = OpBitwiseAnd %uint %x %k31
%max = OpAtomicUMax %uint %slot %one %zero %m
OpControlBarrier %k2 %k2 %k264
%seen = OpAtomicLoad %uint %slot %one %zero
%k1 = OpIAdd %uint %x %one
%p = OpAccessChain %puint %buf %zero %k1
OpStore %p %seen";
    let text =
        over_buffer(32, decls, body).replace(r#""main" %gid %buf"#, r#""main" %gid %buf %shared"#);
    // The count is the same however the atomics interleave; the order of
    // the old values is not, so only the count and the maximum are held.
    let module = assemble::admit(&text).expect("admitted");
    let program = compiled_from(&module);
    let got = ran(&program, &[vec![0; 40]], &[], [3, 1, 1]);
    assert_eq!(got[0][0], 96, "every invocation counted once");
    assert!(
        got[0][1..33].iter().all(|&v| v == 31),
        "each workgroup's maximum seen by each of its invocations"
    );
}

#[test]
fn a_private_array_indexed_by_each_lane_lives_in_its_scratch() {
    let decls = "%k8 = OpConstant %uint 8
%k7 = OpConstant %uint 7
%arr = OpTypeArray %uint %k8
%parr = OpTypePointer Function %arr
%pf = OpTypePointer Function %uint";
    let body = "%a = OpVariable %parr Function
OpBranch %fill
%fill = OpLabel
%i = OpPhi %uint %zero %entry %ni %fill
%slot = OpAccessChain %pf %a %i
%v = OpIMul %uint %i %x
OpStore %slot %v
%ni = OpIAdd %uint %i %one
%more = OpULessThan %bool %ni %k8
OpLoopMerge %done %fill None
OpBranchConditional %more %fill %done
%done = OpLabel
%j = OpBitwiseAnd %uint %x %k7
%at = OpAccessChain %pf %a %j
%r = OpLoad %uint %at
%past = OpIAdd %uint %j %k8
%out_of = OpAccessChain %pf %a %past
%z = OpLoad %uint %out_of
%sum = OpIAdd %uint %r %z
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %sum";
    let text = over_buffer(32, decls, body)
        .replace(
            "%entry = OpLabel\n",
            "%entry = OpLabel\n%a = OpVariable %parr Function\n",
        )
        .replace(
            "%a = OpVariable %parr Function\nOpBranch %fill",
            "OpBranch %fill",
        );
    same_as_software(&text, &[vec![0; 32]], &[], [1, 1, 1]);
}

/// `over_buffer` with a push-constant block of two words, `%n` and `%m`.
fn with_push(size: u32, decls: &str, body: &str) -> alloc::string::String {
    let decls = alloc::format!(
        "%pc = OpTypeStruct %uint %uint
%ppc = OpTypePointer PushConstant %pc
%push = OpVariable %ppc PushConstant
%ppu = OpTypePointer PushConstant %uint
{decls}"
    );
    let body = alloc::format!(
        "%pn = OpAccessChain %ppu %push %zero
%n = OpLoad %uint %pn
%pm = OpAccessChain %ppu %push %one
%m = OpLoad %uint %pm
{body}"
    );
    over_buffer(size, &decls, &body)
        .replace(r#""main" %gid %buf"#, r#""main" %gid %buf %push"#)
        .replace("OpDecorate %block Block", "OpDecorate %block Block\nOpDecorate %pc Block\nOpMemberDecorate %pc 0 Offset 0\nOpMemberDecorate %pc 1 Offset 4")
}

#[test]
fn a_uniform_loop_runs_the_push_constant_s_count_of_times_in_every_lane() {
    let body = "OpBranch %h
%h = OpLabel
%i = OpPhi %uint %zero %entry %ni %c
%s = OpPhi %uint %x %entry %ns %c
%go = OpULessThan %bool %i %n
OpLoopMerge %done %c None
OpBranchConditional %go %b %done
%b = OpLabel
%ns = OpIMul %uint %s %m
OpBranch %c
%c = OpLabel
%ni = OpIAdd %uint %i %one
OpBranch %h
%done = OpLabel
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %s";
    let text = with_push(16, "", body);
    same_as_software(&text, &[vec![0; 16]], &[5, 3], [1, 1, 1]);
}

#[test]
fn a_switch_takes_each_lane_to_its_case_and_a_uniform_one_every_lane_to_one() {
    let body = "%sel = OpBitwiseAnd %uint %x %k3
OpSelectionMerge %join None
OpSwitch %sel %d 0 %c0 1 %c1 2 %c2
%c0 = OpLabel
OpBranch %join
%c1 = OpLabel
OpBranch %join
%c2 = OpLabel
OpBranch %join
%d = OpLabel
OpBranch %join
%join = OpLabel
%v = OpPhi %uint %k10 %c0 %k20 %c1 %k30 %c2 %k40 %d
OpSelectionMerge %join2 None
OpSwitch %n %d2 7 %u7
%u7 = OpLabel
OpBranch %join2
%d2 = OpLabel
OpBranch %join2
%join2 = OpLabel
%w = OpPhi %uint %k1000 %u7 %k2000 %d2
%r = OpIAdd %uint %v %w
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %r";
    let decls = "%k3 = OpConstant %uint 3
%k10 = OpConstant %uint 10
%k20 = OpConstant %uint 20
%k30 = OpConstant %uint 30
%k40 = OpConstant %uint 40
%k1000 = OpConstant %uint 1000
%k2000 = OpConstant %uint 2000";
    let text = with_push(16, decls, body);
    same_as_software(&text, &[vec![0; 16]], &[7, 0], [1, 1, 1]);
    same_as_software(&text, &[vec![0; 16]], &[8, 0], [1, 1, 1]);
}

#[test]
fn small_workgroups_share_a_batch_each_with_its_own_ids() {
    let body = "%p = OpAccessChain %puint %buf %zero %x
%v = OpIMul %uint %x %k7
OpStore %p %v";
    let text = over_buffer(3, "%k7 = OpConstant %uint 7", body);
    same_as_software(&text, &[vec![0; 24]], &[], [7, 1, 1]);
}

#[test]
fn a_lane_returning_early_writes_nothing_more() {
    let body = "%odd = OpBitwiseAnd %uint %x %one
%c = OpINotEqual %bool %odd %zero
OpSelectionMerge %m None
OpBranchConditional %c %r %m
%r = OpLabel
OpReturn
%m = OpLabel
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %x";
    let text = over_buffer(32, "", body);
    same_as_software(&text, &[vec![9; 32]], &[], [1, 1, 1]);
}

#[test]
fn values_past_the_register_file_spill_and_come_back() {
    // Ninety values all live at once: more than four threads' registers.
    let mut decls = alloc::string::String::new();
    let mut body = alloc::string::String::new();
    for k in 0..90 {
        let _ = writeln!(decls, "%c{k} = OpConstant %uint {}", k * 7 + 1);
        let _ = writeln!(body, "%w{k} = OpIMul %uint %x %c{k}");
    }
    let mut acc = alloc::string::String::from("%x");
    for k in 0..90 {
        let _ = writeln!(body, "%s{k} = OpBitwiseXor %uint {acc} %w{}", 89 - k);
        acc = alloc::format!("%s{k}");
    }
    let _ = write!(
        body,
        "%p = OpAccessChain %puint %buf %zero %x
OpStore %p {acc}"
    );
    let text = over_buffer(16, &decls, &body);
    same_as_software(&text, &[vec![0; 16]], &[], [1, 1, 1]);
}

#[test]
fn a_loop_latch_a_skip_lands_on_reads_what_the_skip_passed() {
    // Each lane loops its own count: the body, skipped where no lane waits
    // for it, defines what the latch adds into the sum it carries back, and
    // the header, which may be skipped too, holds the counter the latch
    // steps.
    let body = "%n = OpBitwiseAnd %uint %x %c7
OpBranch %head
%head = OpLabel
%i = OpPhi %uint %zero %entry %ni %latch
%s = OpPhi %uint %zero %entry %carried %latch
OpLoopMerge %exit %latch None
OpBranch %check
%check = OpLabel
%go = OpULessThan %bool %i %n
OpBranchConditional %go %step %exit
%step = OpLabel
%a1 = OpIMul %uint %i %c3
%a2 = OpIAdd %uint %a1 %x
%a3 = OpBitwiseXor %uint %a2 %c7
%a4 = OpShiftLeftLogical %uint %a3 %one
%a5 = OpIAdd %uint %a4 %a1
%a6 = OpIMul %uint %a5 %a2
OpSelectionMerge %join None
OpBranchConditional %yes %then %other
%then = OpLabel
%t = OpIAdd %uint %a6 %one
OpBranch %join
%other = OpLabel
%o = OpISub %uint %a6 %one
OpBranch %join
%join = OpLabel
%v = OpPhi %uint %t %then %o %other
%ns = OpIAdd %uint %s %v
OpBranch %latch
%latch = OpLabel
%carried = OpIAdd %uint %ns %v
%ni = OpIAdd %uint %i %one
OpBranch %head
%exit = OpLabel
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %s";
    let text = over_buffer(
        32,
        "%c3 = OpConstant %uint 3\n%c7 = OpConstant %uint 7\n%yes = OpConstantTrue %bool",
        body,
    );
    same_as_software(&text, &[vec![0; 32]], &[], [1, 1, 1]);
}

#[test]
fn a_workgroup_past_what_the_payload_indexes_is_refused() {
    for size in ["512 1 1", "65536 65536 1"] {
        let text =
            over_buffer(1, "", "").replace("LocalSize 1 1 1", &alloc::format!("LocalSize {size}"));
        let module = assemble::admit(&text).unwrap_or_else(|refusal| panic!("{refusal:?}"));
        assert_eq!(try_compiled(&module), Err(super::Refusal::Budget), "{size}");
    }
    // Nor does the model run one, admitted or not.
    let mut program = compiled(&over_buffer(1, "", ""));
    for size in [[512, 1, 1], [65536, 65536, 1], [0, 1, 1]] {
        program.workgroup_size = size;
        let supply = Supply {
            push: Vec::new(),
            push_address: 0,
            descriptors: vec![vec![(0x1000, 4)]],
            workgroups: [1, 1, 1],
            workgroup_memory: 0,
            scratch: 0,
            discard: 0,
            steps: 0,
            sfu_skew: 0,
        };
        let mut memory = Memory {
            words: vec![0; 1 << 12],
        };
        assert_eq!(
            run(&program, &mut memory, &supply),
            Err(crate::model::Fault::Workgroup),
            "{size:?}"
        );
    }
}
