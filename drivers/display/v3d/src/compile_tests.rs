use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write;

use tairix_gpu::testing::compute::SoftwareGpu;
use tairix_shaderir::ir::Shader;
use tairix_spirv::{assemble, Admitted, EntryPoint, Module, Stage};

use super::flow::Flow;
use super::mach::Loc;
use super::select::{Runs, Selected};
use super::{compile, form, lanes, selected};
use crate::admit::{admit, Layout};
use crate::model::{run, Memory, Supply};
use crate::program::{ComputeForm, Form, Program, Setting, Threads};

/// The entry point of `text` compiled, and admitted as the driver admits it.
fn compiled(text: &str) -> Program {
    compiled_from(&assemble::admit(text).unwrap_or_else(|refusal| panic!("{refusal:?} in\n{text}")))
}

/// The module `text` assembles to, admitted.
pub(crate) fn admitted_text(text: &str) -> Admitted {
    assemble::admit(text).unwrap_or_else(|refusal| panic!("{refusal:?} in\n{text}"))
}

/// The committed module `spirv` admitted.
pub(crate) fn admitted(spirv: &[u8]) -> Admitted {
    Admitted::new(Module::decode(spirv).expect("decoded")).expect("admitted")
}

/// `admitted`'s first entry point compiled and admitted as the driver
/// admits it.
pub(super) fn compiled_from(admitted: &Admitted) -> Program {
    try_compiled(admitted).unwrap_or_else(|refusal| panic!("compiled: {refusal:?}"))
}

/// What a pipeline fixes of `admitted`'s first entry point, a compute one: the
/// size of its workgroups.
pub(super) fn dispatch(admitted: &Admitted) -> Setting {
    let specialized = admitted.specialize(&[]).expect("specialized");
    Setting::Compute(specialized.workgroup_size(0).expect("a size"))
}

/// The entry point of `admitted` of `setting`'s stage, lowered for it.
pub(super) fn lowered<'a>(admitted: &'a Admitted, setting: &Setting) -> (Shader, &'a EntryPoint) {
    let (at, point) = admitted
        .entry_points()
        .iter()
        .enumerate()
        .find(|(_, point)| point.stage() == setting.stage())
        .expect("an entry point of the stage");
    let specialized = admitted.specialize(&[]).expect("specialized");
    let size = match point.stage() {
        Stage::Compute => specialized.workgroup_size(at).expect("a size"),
        _ => [1; 3],
    };
    let lanes = lanes(setting);
    let shader =
        tairix_shaderir::lower(admitted, point, &specialized, size, lanes).expect("lowered");
    (shader, point)
}

/// `admitted`'s first entry point compiled, then admitted as the driver
/// admits it.
fn try_compiled(admitted: &Admitted) -> Result<Program, super::Refusal> {
    try_compiled_for(admitted, &dispatch(admitted))
}

/// `admitted`'s entry point of `setting`'s stage compiled, then admitted as
/// the driver admits it.
pub(crate) fn try_compiled_for(
    admitted: &Admitted,
    setting: &Setting,
) -> Result<Program, super::Refusal> {
    let (mut shader, point) = lowered(admitted, setting);
    let form = form(&mut shader, point, setting)?;
    let flow = Flow::of(&shader);
    for threads in [Threads::Four, Threads::Two] {
        let Some(selected) = flow.as_ref().ok().and_then(|flow| {
            let runs = Runs::of(setting, &form).ok()?;
            selected(&mut shader, flow, runs, threads).ok()
        }) else {
            continue;
        };
        if let Some((block, inst)) = undefined_read(&selected) {
            panic!(
                "machine block {block} reads a temporary not written on every path at {inst}:\n{:#?}",
                selected.blocks[block]
            );
        }
    }
    let (shader, _) = lowered(admitted, setting);
    let program = compile(shader, point, setting)?;
    let bindings = program.bindings.clone();
    let layout = Layout {
        bindings: &bindings,
        max_workgroup_bytes: 1 << 16,
        max_scratch_bytes: 1 << 20,
        push_bytes: 256,
    };
    admit(&program, setting, &layout).unwrap_or_else(|refusal| {
        panic!(
            "{refusal:?} in\n{}",
            crate::model::listing(&program, 0, usize::MAX)
        )
    });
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
    ran_on(program, buffers, (push, groups), Model::default())
}

/// What a model [`ran_on`] differs in from the plainest.
#[derive(Copy, Clone, Default)]
pub(super) struct Model {
    /// The most ULPs its SFU's estimates miss by.
    pub(super) sfu_skew: u32,
    /// The most batches one job runs, the driver's own limit where zero.
    pub(super) job_batches: u64,
}

/// [`ran`] on `model`.
pub(super) fn ran_on(
    program: &Program,
    buffers: &[Vec<u32>],
    (push, groups): (&[u32], [u32; 3]),
    model: Model,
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
        views: Vec::new(),
        unnormalized: Vec::new(),
        records: 0,
        workgroups: groups,
        job_batches: model.job_batches,
        workgroup_memory: 0x30_0000,
        scratch: 0x38_0000,
        discard: 0x3f_0000,
        sfu_skew: model.sfu_skew,
        ..Supply::default()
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

/// Workgroups of four invocations, each storing its number, counted from one
/// across the whole dispatch, at its flat index of `%buf`.
pub(crate) fn numbering() -> alloc::string::String {
    let decls = "%num = OpVariable %pv3 Input\n%k4 = OpConstant %uint 4";
    let body = "%n = OpLoad %v3 %num
%y = OpCompositeExtract %uint %id 1
%z = OpCompositeExtract %uint %id 2
%nx = OpCompositeExtract %uint %n 0
%ny = OpCompositeExtract %uint %n 1
%w = OpIMul %uint %nx %k4
%zy = OpIMul %uint %z %ny
%row = OpIAdd %uint %zy %y
%start = OpIMul %uint %row %w
%flat = OpIAdd %uint %start %x
%v = OpIAdd %uint %flat %one
%p = OpAccessChain %puint %buf %zero %flat
OpStore %p %v";
    over_buffer(4, decls, body)
        .replace(r#""main" %gid %buf"#, r#""main" %gid %num %buf"#)
        .replace(
            "OpDecorate %gid BuiltIn GlobalInvocationId",
            "OpDecorate %gid BuiltIn GlobalInvocationId\nOpDecorate %num BuiltIn NumWorkgroups",
        )
}

/// What [`numbering`] leaves over `groups` workgroups in a buffer of zeros
/// holding `spare` words past them.
pub(crate) fn numbered(groups: [u32; 3], spare: u32) -> Vec<u32> {
    let invocations = groups.iter().product::<u32>() * 4;
    (0..invocations + spare)
        .map(|i| if i < invocations { i + 1 } else { 0 })
        .collect()
}

#[test]
fn a_dispatch_run_as_slabs_numbers_every_workgroup_as_one_job_would() {
    let program = compiled(&numbering());
    // From one job, through z planes, to y rows of one workgroup or more,
    // and on a grid of longer rows, runs of a row.
    for groups in [[3, 5, 4], [9, 2, 3]] {
        let expected = numbered(groups, 8);
        for job_batches in [0, 16, 8, 5, 4, 3, 2, 1] {
            let model = Model {
                job_batches,
                ..Model::default()
            };
            let out = ran_on(&program, &[vec![0; expected.len()]], (&[], groups), model);
            assert_eq!(
                out[0], expected,
                "{groups:?}, jobs of at most {job_batches} batches"
            );
        }
    }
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
%v2float = OpTypeVector %float 2
%v4float = OpTypeVector %float 4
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

/// A workgroup of 256 whose invocations each store their index's square and
/// one, then read their mirror's: its batches lie on several QPUs whatever
/// threads it runs as.
fn mirrored(barrier: &str) -> alloc::string::String {
    let decls = "%k256 = OpConstant %uint 256
%k255 = OpConstant %uint 255
%arr = OpTypeArray %uint %k256
%parr = OpTypePointer Workgroup %arr
%pw = OpTypePointer Workgroup %uint
%shared = OpVariable %parr Workgroup
%k2 = OpConstant %uint 2
%k264 = OpConstant %uint 264";
    let body = alloc::format!(
        "%lx = OpBitwiseAnd %uint %x %k255
%sq = OpIMul %uint %lx %lx
%held = OpIAdd %uint %sq %one
%mine = OpAccessChain %pw %shared %lx
OpStore %mine %held
{barrier}
%mirror = OpISub %uint %k255 %lx
%theirs = OpAccessChain %pw %shared %mirror
%v = OpLoad %uint %theirs
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %v"
    );
    over_buffer(256, decls, &body).replace(r#""main" %gid %buf"#, r#""main" %gid %buf %shared"#)
}

#[test]
fn workgroup_memory_is_shared_across_the_qpus_a_workgroup_spans_after_a_barrier() {
    same_as_software(
        &mirrored("OpControlBarrier %k2 %k2 %k264"),
        &[vec![0; 512]],
        &[],
        [2, 1, 1],
    );
}

/// A memory barrier orders only an invocation's own accesses, and the model
/// runs one QPU's batches before the next's, so a barrier left out is caught
/// even where a thread switch follows the stores: the first invocation reads
/// its mirror unwritten, while the last reads its written.
#[test]
fn a_memory_barrier_alone_leaves_another_qpu_s_workgroup_memory_unwritten() {
    let out = ran(
        &compiled(&mirrored("OpMemoryBarrier %k2 %k264")),
        &[vec![0; 256]],
        &[],
        [1, 1, 1],
    );
    assert_eq!((out[0][0], out[0][255]), (0, 1));
}

/// A workgroup of `size`, taking `words` of workgroup memory, whose
/// invocations each store three times their index and one in their word of
/// it, then read their neighbour's across a barrier: a workgroup reading
/// another's memory reads a word no neighbour of it wrote.
pub(crate) fn neighbours(size: u32, words: u32) -> alloc::string::String {
    let decls = alloc::format!(
        "%ks = OpConstant %uint {size}
%kw = OpConstant %uint {words}
%arr = OpTypeArray %uint %kw
%parr = OpTypePointer Workgroup %arr
%pw = OpTypePointer Workgroup %uint
%shared = OpVariable %parr Workgroup
%k2 = OpConstant %uint 2
%k3 = OpConstant %uint 3
%k264 = OpConstant %uint 264"
    );
    let body = "%lane = OpUMod %uint %x %ks
%thrice = OpIMul %uint %x %k3
%held = OpIAdd %uint %thrice %one
%mine = OpAccessChain %pw %shared %lane
OpStore %mine %held
OpControlBarrier %k2 %k2 %k264
%after = OpIAdd %uint %lane %one
%next = OpUMod %uint %after %ks
%theirs = OpAccessChain %pw %shared %next
%v = OpLoad %uint %theirs
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %v";
    over_buffer(size, &decls, body).replace(r#""main" %gid %buf"#, r#""main" %gid %buf %shared"#)
}

/// What [`neighbours`] leaves over `groups` workgroups of `size`.
pub(crate) fn neighboured(size: u32, groups: u32) -> Vec<u32> {
    (0..size * groups)
        .map(|i| 3 * (i - i % size + (i % size + 1) % size) + 1)
        .collect()
}

/// The payload numbers a workgroup only by its place in its supergroup,
/// which every supergroup the core holds at once shares; each workgroup of a
/// job keeps memory of its own all the same, in one job, in runs of a row,
/// and in a job of a single workgroup after another's.
#[test]
fn workgroups_held_at_once_each_keep_their_own_workgroup_memory() {
    for (size, groups) in [(1u32, 1024u32), (5, 204), (24, 42), (64, 16)] {
        let program = compiled(&neighbours(size, size));
        let expected = neighboured(size, groups);
        for job_batches in [0, 5, 4] {
            let model = Model {
                job_batches,
                ..Model::default()
            };
            let zeros = vec![0; expected.len()];
            let out = ran_on(&program, &[zeros], (&[], [groups, 1, 1]), model);
            assert_eq!(
                out[0], expected,
                "workgroups of {size}, jobs of at most {job_batches} batches"
            );
        }
    }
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

/// A buffer of words, built up with the SPIR-V naming them.
#[derive(Default)]
struct Words {
    start: Vec<u32>,
    decls: alloc::string::String,
    body: alloc::string::String,
}

impl Words {
    /// The next word, starting as `value`: its number, with `%pN` pointing
    /// at it.
    fn next(&mut self, value: u32) -> usize {
        let n = self.start.len();
        self.start.push(value);
        let _ = writeln!(self.decls, "%i{n} = OpConstant %uint {n}");
        let _ = writeln!(self.body, "%p{n} = OpAccessChain %puint %buf %zero %i{n}");
        n
    }

    /// The next word, starting as `value`, read as `%vN`.
    fn read(&mut self, value: u32) -> usize {
        let n = self.next(value);
        let _ = writeln!(self.body, "%v{n} = OpLoad %uint %p{n}");
        n
    }
}

#[test]
fn every_atomic_on_a_word_of_its_own_answers_and_leaves_what_the_software_device_does() {
    let mut words = Words::default();
    let five_below = (-5i32).cast_unsigned();
    for (op, held, operand) in [
        ("OpAtomicExchange", 40, 2),
        ("OpAtomicIAdd", 40, 2),
        ("OpAtomicISub", 40, 3),
        ("OpAtomicSMin", five_below, 7),
        ("OpAtomicUMin", five_below, 7),
        ("OpAtomicSMax", five_below, 7),
        ("OpAtomicUMax", five_below, 7),
        ("OpAtomicAnd", 0b1100, 0b1010),
        ("OpAtomicOr", 0b1100, 0b1010),
        ("OpAtomicXor", 0b1100, 0b1010),
    ] {
        let (slot, value, out) = (words.next(held), words.read(operand), words.next(0));
        let _ = writeln!(
            words.body,
            "%r{slot} = {op} %uint %p{slot} %one %zero %v{value}\nOpStore %p{out} %r{slot}"
        );
    }
    for op in ["OpAtomicIIncrement", "OpAtomicIDecrement"] {
        let (slot, out) = (words.next(9), words.next(0));
        let _ = writeln!(
            words.body,
            "%r{slot} = {op} %uint %p{slot} %one %zero\nOpStore %p{out} %r{slot}"
        );
    }
    for comparator in [17, 18] {
        let (slot, value) = (words.next(17), words.read(23));
        let (against, out) = (words.read(comparator), words.next(0));
        let _ = writeln!(
            words.body,
            "%r{slot} = OpAtomicCompareExchange %uint %p{slot} %one %zero %zero %v{value} %v{against}\nOpStore %p{out} %r{slot}"
        );
    }
    let (slot, value, out) = (words.next(0), words.read(31_337), words.next(0));
    let _ = writeln!(
        words.body,
        "OpAtomicStore %p{slot} %one %zero %v{value}\n%r{slot} = OpAtomicLoad %uint %p{slot} %one %zero\nOpStore %p{out} %r{slot}"
    );
    let text = over_buffer(1, &words.decls, &words.body);
    same_as_software(&text, &[words.start], &[], [1, 1, 1]);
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

/// A list a buffer holds is read and written no further than its length,
/// however much of the buffer lies after it, and an index whose bytes come
/// round to its start in a word reaches nothing.
#[test]
fn an_index_past_a_list_in_a_buffer_reaches_nothing_after_it() {
    const HELD: u32 = 64;
    let indexes = [
        0,
        2,
        3,
        4,
        5,
        62,
        63,
        64,
        0x3fff_ffff,
        0x4000_0000,
        0x4000_0001,
        0x7fff_ffff,
        0x8000_0000,
        0xc000_0001,
        0xffff_fffc,
        u32::MAX,
    ];
    let body = "%from = OpAccessChain %puint %buf %zero %x
%i = OpLoad %uint %from
%at = OpAccessChain %puint %lists %zero %i
%v = OpLoad %uint %at
OpStore %from %v
OpStore %at %x";
    for length in [4, HELD, u32::MAX] {
        let decls = alloc::format!(
            "%length = OpConstant %uint {length}
%list = OpTypeArray %uint %length
%listed = OpTypeStruct %list
%plisted = OpTypePointer StorageBuffer %listed
%lists = OpVariable %plisted StorageBuffer"
        );
        let text = over_buffer(16, &decls, body)
            .replace("%gid %buf\n", "%gid %buf %lists\n")
            .replace(
                "%void = OpTypeVoid\n",
                "OpDecorate %list ArrayStride 4
OpMemberDecorate %listed 0 Offset 0
OpDecorate %listed Block
OpDecorate %lists DescriptorSet 0
OpDecorate %lists Binding 1
%void = OpTypeVoid\n",
            );
        let held: Vec<u32> = (0..HELD).map(|k| 100 + k).collect();
        let (mut read, mut written) = (indexes.to_vec(), held.clone());
        for (lane, index) in (0..).zip(&mut read) {
            let at = *index as usize;
            let within = *index < length.min(HELD);
            *index = if within { held[at] } else { 0 };
            if within {
                written[at] = lane;
            }
        }
        let out = ran(&compiled(&text), &[indexes.to_vec(), held], &[], [1, 1, 1]);
        assert_eq!(out, [read, written], "a list of {length}");
    }
}

#[test]
fn a_word_is_gathered_through_an_index_a_load_brings() {
    let decls = "%k16 = OpConstant %uint 16";
    let body = "%at = OpIAdd %uint %x %k16
%pi = OpAccessChain %puint %buf %zero %at
%i = OpLoad %uint %pi
%pv = OpAccessChain %puint %buf %zero %i
%v = OpLoad %uint %pv
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %v";
    let mut words: Vec<u32> = (0..32).map(|k| 100 + k).collect();
    for (lane, index) in words[16..].iter_mut().enumerate() {
        *index = 31 - u32::try_from(lane).expect("small");
    }
    same_as_software(&over_buffer(16, decls, body), &[words], &[], [1, 1, 1]);
}

#[test]
fn a_word_a_load_brings_is_collected_before_a_private_variable_keeps_it() {
    let decls = "%k2 = OpConstant %uint 2
%arr = OpTypeArray %uint %k2
%parr = OpTypePointer Function %arr
%pf = OpTypePointer Function %uint";
    let body = "%in = OpAccessChain %puint %buf %zero %one
%v = OpLoad %uint %in
%slot = OpAccessChain %pf %a %one
OpStore %slot %v
%back = OpLoad %uint %slot
%p = OpAccessChain %puint %buf %zero %zero
OpStore %p %back";
    let text = over_buffer(1, decls, body).replace(
        "%entry = OpLabel\n",
        "%entry = OpLabel\n%a = OpVariable %parr Function\n",
    );
    same_as_software(&text, &[vec![0, 77]], &[], [1, 1, 1]);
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

/// A function's result goes to scratch from the register file, the only place
/// the SFU leaves one: two to each whole number, exact on any device.
#[test]
fn functions_past_the_register_file_spill_and_come_back() {
    let mut body = alloc::string::String::from("%f0 = OpConvertUToF %float %w0\n");
    for k in 0..90 {
        let _ = writeln!(body, "%e{k} = OpExtInst %float %glsl Exp2 %f{k}");
        let _ = writeln!(body, "%b_{k} = OpBitcast %uint %e{k}");
        let _ = writeln!(body, "%f{} = OpFAdd %float %f{k} %e0", k + 1);
    }
    let mut acc = alloc::string::String::from("%w0");
    for k in 0..90 {
        let _ = writeln!(body, "%s{k} = OpBitwiseXor %uint {acc} %b_{}", 89 - k);
        acc = alloc::format!("%s{k}");
    }
    let _ = write!(body, "%rw = OpCopyObject %uint {acc}");
    let text = operation(1, &body);
    let program = compiled(&text);
    assert!(program.scratch_bytes > 0, "spilled");
    same_as_software(&text, &[vec![0; 64], vec![1; 64]], &[], [1, 1, 1]);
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
        program.form = Form::Compute(ComputeForm {
            workgroup_size: size,
            workgroup_bytes: 0,
        });
        let supply = Supply {
            descriptors: vec![vec![(0x1000, 4)]],
            workgroups: [1, 1, 1],
            ..Supply::default()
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

/// Workgroup memory past what the V3D gives a workgroup is refused, and up
/// to it is not.
#[test]
fn workgroup_memory_past_the_v3d_s_is_refused() {
    let most = crate::program::MAX_WORKGROUP_BYTES / 4;
    for (words, fits) in [(most, true), (most + 1, false)] {
        let decls = alloc::format!(
            "%kn = OpConstant %uint {words}
%arr = OpTypeArray %uint %kn
%parr = OpTypePointer Workgroup %arr
%pw = OpTypePointer Workgroup %uint
%shared = OpVariable %parr Workgroup"
        );
        let body = "%mine = OpAccessChain %pw %shared %x\nOpStore %mine %x";
        let text = over_buffer(64, &decls, body)
            .replace(r#""main" %gid %buf"#, r#""main" %gid %buf %shared"#);
        let module = assemble::admit(&text).expect("admitted");
        let compiled = try_compiled(&module)
            .map(|program| program.compute().expect("a dispatch's").workgroup_bytes);
        let wanted = if fits {
            Ok(words * 4)
        } else {
            Err(super::Refusal::Budget)
        };
        assert_eq!(compiled, wanted, "{words} words");
    }
}

/// Scratch past what an invocation holds beside its registers is refused.
#[test]
fn scratch_past_what_an_invocation_holds_is_refused() {
    for (words, fits) in [(2048, true), (4096, false)] {
        let decls = alloc::format!(
            "%kn = OpConstant %uint {words}
%arr = OpTypeArray %uint %kn
%parr = OpTypePointer Function %arr
%pf = OpTypePointer Function %uint"
        );
        let body = "%slot = OpAccessChain %pf %a %x
OpStore %slot %x
%other = OpBitwiseXor %uint %x %one
%there = OpAccessChain %pf %a %other
%v = OpLoad %uint %there
%p = OpAccessChain %puint %buf %zero %x
OpStore %p %v";
        let text = over_buffer(64, &decls, body).replace(
            "%entry = OpLabel\n",
            "%entry = OpLabel\n%a = OpVariable %parr Function\n",
        );
        let module = assemble::admit(&text).expect("admitted");
        let compiled = try_compiled(&module).map(|program| program.scratch_bytes);
        if fits {
            let held = words * crate::program::SLOT_BYTES;
            assert!(
                matches!(compiled, Ok(bytes) if bytes >= held),
                "{words} words: {compiled:?}"
            );
        } else {
            assert_eq!(compiled, Err(super::Refusal::Budget), "{words} words");
        }
    }
}
