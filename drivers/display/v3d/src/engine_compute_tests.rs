use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::memory::PAGE_SIZE;
use tairix_abi::Duration64;
use tairix_gpu::testing::compute::{dispatch, Layouts, SoftwareGpu};
use tairix_gpu::{
    Allocation, AllocationDesc, Buffer, BufferDesc, BufferUsage, CommandBuffer, Context,
    ContextDesc, CopyRegion, Error, Loss,
};
use tairix_spirv::{assemble, Admitted};

use super::tests::{rig, rig_with, submit, Rig, DEADLINE};
use super::{Phase, Record};
use crate::compile::tests::{admitted, neighboured, neighbours, numbered, numbering, wgsl};
use crate::csd::MAX_WORKGROUP_COUNT;
use crate::gpu_model::Knobs;
use crate::{hang, regs};

fn numbering_module() -> Admitted {
    assemble::admit(&numbering()).expect("admitted")
}

/// Memory holding `words`, and a buffer over the whole of it made for
/// `usage`.
fn holding(context: &Context, words: &[u32], usage: BufferUsage) -> (Allocation, Buffer) {
    let size = u64::try_from(words.len() * 4).expect("a size");
    let memory = context
        .allocate(&AllocationDesc {
            size,
            memory_type: 0,
        })
        .expect("memory");
    let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    memory.write(0, &bytes).expect("written");
    let buffer = context
        .create_buffer(
            &memory,
            &BufferDesc {
                offset: 0,
                size,
                usage,
            },
        )
        .expect("a buffer");
    (memory, buffer)
}

/// The first `len` words `memory` holds.
fn words(memory: &Allocation, len: usize) -> Vec<u32> {
    let mut bytes = vec![0u8; len * 4];
    memory.read(0, &mut bytes).expect("read");
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| u32::from_le_bytes(*word))
        .collect()
}

/// `commands` submitted and run to its answer.
fn run(rig: &mut Rig, context: &Context, commands: &CommandBuffer) -> Result<(), Error> {
    let fence = submit(context, commands);
    rig.settle();
    fence.wait(Duration64::ZERO)
}

/// Every pinned pass, each compiled by a worker of its own, runs on the GPU
/// as the software device runs it, within every rule the GPU sets.
#[test]
fn every_pinned_pass_runs_on_the_gpu_as_the_software_device_runs_it() {
    let software = SoftwareGpu::new(crate::program::LANES).expect("a software device");
    let mut rig = rig();
    let context = rig.context();
    for pinned in tairix_shaders::SET {
        let sample = (pinned.sample)().expect("a sample");
        let buffers: Vec<&[u32]> = sample.buffers.iter().map(Vec::as_slice).collect();
        let expected = software
            .run(
                admitted(pinned.spirv),
                &sample.push,
                &buffers,
                sample.groups,
            )
            .expect("ran on the software device");
        let dispatched = dispatch(
            &context,
            admitted(pinned.spirv),
            &sample.push,
            &buffers,
            (sample.groups, DEADLINE),
        )
        .unwrap_or_else(|error| panic!("{}: {error:?}", pinned.name));
        rig.settle();
        dispatched
            .fence()
            .wait(Duration64::ZERO)
            .unwrap_or_else(|error| panic!("{}: {error:?}", pinned.name));
        let got = dispatched.words().expect("read");
        assert_eq!(got, expected, "{} on the GPU", pinned.name);
    }
    assert_eq!(rig.model.breaches(), []);
    let made = u32::try_from(tairix_shaders::SET.len()).expect("a count");
    let counts = rig.model.counts();
    assert_eq!(
        counts.compiles,
        made + 1,
        "a worker for each pipeline, and one for the moves"
    );
    assert!(counts.dispatches >= made);
}

/// What a program reads of its buffers at places known as it is compiled is what
/// each binds, and nought past it.
#[test]
fn a_buffer_shorter_than_a_program_reads_of_it_reads_nought_past_its_end() {
    let source = "
struct Rows { a: mat4x4<f32>, b: array<vec4<f32>, 4> }
@group(0) @binding(0) var<storage, read_write> to: array<vec4<f32>>;
@group(0) @binding(1) var<uniform> rows: Rows;
@group(0) @binding(2) var<storage, read> pairs: array<vec2<f32>>;
@compute @workgroup_size(1) fn main() {
    to[0] = rows.a[0];
    to[1] = rows.a[3];
    to[2] = rows.b[1];
    to[3] = rows.b[3];
    to[4] = vec4(pairs[0], pairs[2]);
}";
    let software = SoftwareGpu::new(crate::program::LANES).expect("a software device");
    let mut rig = rig();
    let context = rig.context();
    let singles = |count: u8| -> Vec<u32> { (1..=count).map(|k| f32::from(k).to_bits()).collect() };
    for (rows, pairs) in [(32, 6), (28, 5), (24, 4), (12, 2), (4, 1)] {
        let buffers = [vec![7; 20], singles(rows), singles(pairs)];
        let buffers: Vec<&[u32]> = buffers.iter().map(Vec::as_slice).collect();
        let groups = [1, 1, 1];
        let expected = software.run(wgsl(source), &[], &buffers, groups);
        let dispatched = dispatch(&context, wgsl(source), &[], &buffers, (groups, DEADLINE));
        let dispatched = dispatched.expect("dispatched");
        rig.settle();
        dispatched.fence().wait(Duration64::ZERO).expect("ran");
        assert_eq!(dispatched.words(), expected, "{rows} and {pairs} words");
    }
    assert_eq!(rig.model.breaches(), []);
    // No uniform buffer ends partway into a block.
    let (to, rows) = (vec![7; 20], singles(5));
    let buffers: [&[u32]; 3] = [&to, &rows, &rows];
    let refused = dispatch(&context, wgsl(source), &[], &buffers, ([1; 3], DEADLINE));
    assert_eq!(refused.err(), Some(Error::Misaligned));
}

/// A dispatch past one job's batches runs as slabs, a job each — the whole
/// grid, its z planes, its rows — numbering every workgroup as one job would,
/// what each slab's TMU wrote cleaned back before the next begins. On a GPU
/// running each job in its own time, no slab's ids are written while the
/// slab before it may still read the stream.
#[test]
fn a_dispatch_past_one_job_runs_as_slabs_numbered_as_one_job_would() {
    let groups = [3, 5, 4];
    let expected = numbered(groups, 8);
    let zeros = vec![0; expected.len()];
    let shapes = [(16, 1), (4, 4), (1, 20)];
    for (late, (job_batches, jobs)) in [false, true]
        .into_iter()
        .flat_map(|late| shapes.map(|shape| (late, shape)))
    {
        let Rig {
            model,
            clock,
            device,
            engine,
        } = rig_with(Knobs {
            late,
            ..Knobs::default()
        });
        let mut rig = Rig {
            model,
            clock,
            device,
            engine: engine.with_job_batches(job_batches),
        };
        let context = rig.context();
        let dispatched = dispatch(
            &context,
            numbering_module(),
            &[],
            &[zeros.as_slice()],
            (groups, DEADLINE),
        )
        .expect("dispatched");
        rig.settle();
        dispatched.fence().wait(Duration64::ZERO).expect("done");
        let at_most =
            |what| alloc::format!("{what}, jobs of at most {job_batches} batches, late {late}");
        assert_eq!(
            dispatched.words().expect("read")[0],
            expected,
            "{}",
            at_most("numbered")
        );
        assert_eq!(rig.model.counts().dispatches, jobs, "{}", at_most("jobs"));
        assert_eq!(rig.model.breaches(), [], "{}", at_most("breaches"));
    }
}

/// A dispatch of more workgroups than its pipeline's workgroup memory has
/// slots runs as several jobs, each of its workgroups in a slot of its own
/// and none past the memory.
#[test]
fn a_dispatch_past_its_workgroup_memory_s_slots_runs_as_several_jobs() {
    let mut rig = rig();
    let context = rig.context();
    let words = crate::program::MAX_WORKGROUP_BYTES / 4;
    let module = assemble::admit(&neighbours(64, words)).expect("admitted");
    let slots = crate::csd::Packing::of(64, false)
        .and_then(|packing| packing.slots(words * 4))
        .expect("slots");
    let groups = slots + slots / 2;
    let expected = neighboured(64, groups);
    let zeros = vec![0; expected.len()];
    let dispatched = dispatch(
        &context,
        module,
        &[],
        &[zeros.as_slice()],
        ([groups, 1, 1], DEADLINE),
    )
    .expect("dispatched");
    rig.settle();
    dispatched.fence().wait(Duration64::ZERO).expect("done");
    assert_eq!(dispatched.words().expect("read")[0], expected);
    assert_eq!(
        rig.model.counts().dispatches,
        2,
        "a job for each slot's worth"
    );
    assert_eq!(rig.model.breaches(), []);
}

/// One pipeline, one job: a dispatch numbering the counts the next reads
/// indirectly, which reads them only once what the TMU wrote is cleaned back.
#[test]
fn an_indirect_dispatch_reads_the_counts_the_dispatch_before_it_wrote() {
    let mut rig = rig();
    let context = rig.context();
    let layouts = Layouts::new(&context, numbering_module(), 0).expect("layouts");
    let pipeline = layouts.pipeline(&context).expect("a pipeline");
    let (counts_memory, counts) = holding(
        &context,
        &[0; 4],
        BufferUsage::STORAGE.with(BufferUsage::INDIRECT),
    );
    let (out_memory, out) = holding(&context, &[0; 32], BufferUsage::STORAGE);
    let numbering_counts = layouts.set(&context, &[(&counts, 16)]).expect("a set");
    let numbering_out = layouts.set(&context, &[(&out, 128)]).expect("a set");
    let mut commands = context.command_buffer();
    commands
        .dispatch(&pipeline, &[&numbering_counts], &[], [1, 1, 1])
        .expect("recorded");
    commands
        .dispatch_indirect(&pipeline, &[&numbering_out], &[], (&counts, 0))
        .expect("recorded");
    run(&mut rig, &context, &commands).expect("done");
    assert_eq!(words(&counts_memory, 4), [1, 2, 3, 4]);
    assert_eq!(words(&out_memory, 32), numbered([1, 2, 3], 8));
    assert_eq!(rig.model.counts().dispatches, 2);
    assert_eq!(rig.model.breaches(), [], "the counts read once cleaned");
}

/// A copy after a dispatch in one job lands what the dispatch wrote, cleaned
/// back before the copy's frame loads it.
#[test]
fn a_copy_after_a_dispatch_lands_what_the_dispatch_wrote() {
    let mut rig = rig();
    let context = rig.context();
    let layouts = Layouts::new(&context, numbering_module(), 0).expect("layouts");
    let pipeline = layouts.pipeline(&context).expect("a pipeline");
    let (_numbers_memory, numbers) = holding(
        &context,
        &[0; 16],
        BufferUsage::STORAGE.with(BufferUsage::TRANSFER_SRC),
    );
    let (copy_memory, copy) = holding(&context, &[0; 16], BufferUsage::TRANSFER_DST);
    let set = layouts.set(&context, &[(&numbers, 64)]).expect("a set");
    let mut commands = context.command_buffer();
    commands
        .dispatch(&pipeline, &[&set], &[], [2, 2, 1])
        .expect("recorded");
    commands
        .copy_buffer(
            &numbers,
            &copy,
            &[CopyRegion {
                src_offset: 0,
                dst_offset: 0,
                size: 64,
            }],
        )
        .expect("recorded");
    run(&mut rig, &context, &commands).expect("done");
    assert_eq!(words(&copy_memory, 16), numbered([2, 2, 1], 0));
    assert_eq!(rig.model.counts().dispatches, 1);
    assert!(rig.model.counts().frames >= 1);
    assert_eq!(rig.model.breaches(), [], "loaded once cleaned");
}

/// A dispatch of no workgroups is done with no job, direct or indirect, a
/// count on the device's limit beside the none no matter; a count past it
/// loses the context, a count of none beside it no matter.
#[test]
fn a_dispatch_of_no_workgroups_runs_no_job_and_one_past_the_limit_loses_the_context() {
    for (counts, answer) in [
        ([MAX_WORKGROUP_COUNT, 0, 1], Ok(())),
        (
            [1, MAX_WORKGROUP_COUNT + 1, 0],
            Err(Error::Lost(Loss::Fault)),
        ),
    ] {
        let mut rig = rig();
        let context = rig.context();
        let layouts = Layouts::new(&context, numbering_module(), 0).expect("layouts");
        let pipeline = layouts.pipeline(&context).expect("a pipeline");
        let (_args_memory, args) = holding(&context, &counts, BufferUsage::INDIRECT);
        let (out_memory, out) = holding(&context, &[7; 8], BufferUsage::STORAGE);
        let set = layouts.set(&context, &[(&out, 32)]).expect("a set");
        let mut commands = context.command_buffer();
        commands
            .dispatch(&pipeline, &[&set], &[], [0, 2, 2])
            .expect("recorded");
        commands
            .dispatch_indirect(&pipeline, &[&set], &[], (&args, 0))
            .expect("recorded");
        assert_eq!(run(&mut rig, &context, &commands), answer, "{counts:?}");
        assert_eq!(rig.model.counts().dispatches, 0, "{counts:?}: no job");
        if answer.is_ok() {
            assert_eq!(words(&out_memory, 8), [7; 8], "untouched");
        }
        assert_eq!(rig.model.breaches(), [], "{counts:?}");
    }
}

/// A reset stopping a compute job reports it computing, counted from the
/// job's start.
#[test]
fn a_reset_stopping_a_compute_job_reports_it_computing_from_its_start() {
    let mut rig = rig();
    let context = rig.context();
    let layouts = Layouts::new(&context, numbering_module(), 0).expect("layouts");
    let pipeline = layouts.pipeline(&context).expect("a pipeline");
    let (_memory, out) = holding(&context, &[0; 8], BufferUsage::STORAGE);
    let set = layouts.set(&context, &[(&out, 32)]).expect("a set");
    let mut commands = context.command_buffer();
    commands
        .dispatch(&pipeline, &[&set], &[], [1, 1, 1])
        .expect("recorded");
    for &reg in &regs::PCTR {
        rig.model.set_register(reg, 7);
    }
    rig.model.set(Knobs {
        hang: true,
        ..Knobs::default()
    });
    let fence = submit(&context, &commands);
    rig.settle();
    assert!(rig.engine.busy(), "the job runs on");
    rig.overrun();
    rig.settle();
    assert_eq!(
        fence.wait(Duration64::ZERO),
        Err(Error::Lost(Loss::Overran))
    );
    let computing = |record: &Record| {
        matches!(
            record,
            Record::Probed {
                work: Some(Phase::Computing),
                ..
            }
        )
    };
    assert_eq!(rig.logged(computing), 1);
    let counted = Record::Counted {
        counts: [Some(0); hang::COUNTERS.len()],
        wrapped: Some(0),
    };
    assert_eq!(rig.logged(|record| *record == counted), 1);
}

/// Each pipeline is compiled by a worker of its own, its program, stream and
/// push constants' copy carved where the GPU only reads, and given back by
/// the engine once it is let go.
#[test]
fn each_pipeline_is_compiled_by_a_worker_of_its_own_into_memory_the_gpu_only_reads() {
    let mut rig = rig();
    let context = rig.context();
    let layouts = Layouts::new(&context, numbering_module(), 0).expect("layouts");
    let pipelines: Vec<_> = (0..2)
        .map(|_| layouts.pipeline(&context).expect("a pipeline"))
        .collect();
    // Past the one the moves were compiled by, and the context's moves.
    assert_eq!(rig.model.counts().compiles, 1 + 2);
    assert_eq!(rig.model.read_only_carves(), 1 + 2);
    drop(pipelines);
    assert_eq!(rig.model.read_only_carves(), 1 + 2, "not yet given back");
    rig.settle();
    assert_eq!(rig.model.read_only_carves(), 1, "the context's moves alone");
}

/// A pipeline's memory is charged to its context before any of it is carved:
/// with less room left than its program takes it is refused, nothing carved,
/// and made once the room is given back.
#[test]
fn a_pipeline_is_charged_before_any_of_its_memory_is_carved() {
    let mut rig = rig();
    let page = PAGE_SIZE as u64;
    let limit = 8 << 20;
    let context = rig
        .device
        .create_context(&ContextDesc {
            memory_limit: Some(limit),
        })
        .expect("a context");
    let layouts = Layouts::new(&context, numbering_module(), 0).expect("layouts");
    let before = context.memory_used().total();
    let one = context
        .allocate(&AllocationDesc {
            size: page,
            memory_type: 0,
        })
        .expect("a page");
    // What memory charges past its pages.
    let record = context.memory_used().total() - before - page;
    drop(one);
    rig.settle();
    let room = limit - context.memory_used().total();
    let taken = context
        .allocate(&AllocationDesc {
            size: (room - record) / page * page,
            memory_type: 0,
        })
        .expect("the room taken");
    assert!(
        limit - context.memory_used().total() < page,
        "no program fits"
    );
    let carves = rig.model.counts().carves;
    assert_eq!(layouts.pipeline(&context).err(), Some(Error::OverLimit));
    assert_eq!(rig.model.counts().carves, carves, "nothing carved");
    drop(taken);
    rig.settle();
    let _made = layouts.pipeline(&context).expect("made once there is room");
    assert_eq!(rig.model.counts().carves, carves + 1);
}

/// A pipeline the kernel refuses its memory gives its charge back at once,
/// though the GPU runs: it carved nothing the engine must wait to give back.
#[test]
fn a_pipeline_refused_its_memory_gives_its_charge_back_at_once() {
    let mut rig = rig_with(Knobs {
        late: true,
        ..Knobs::default()
    });
    let context = rig.context();
    let layouts = Layouts::new(&context, numbering_module(), 0).expect("layouts");
    let (memory, buffer) = holding(&context, &[0; 1024], BufferUsage::TRANSFER_DST);
    let mut commands = context.command_buffer();
    commands.fill_buffer(&buffer, 0, 4096, 7).expect("recorded");
    let fence = submit(&context, &commands);
    rig.step();
    assert!(rig.engine.busy(), "the fill runs");
    let before = context.memory_used().total();
    rig.model.set(Knobs {
        refuse_carves: 1,
        ..rig.model.knobs()
    });
    assert_eq!(layouts.pipeline(&context).err(), Some(Error::OutOfMemory));
    assert_eq!(context.memory_used().total(), before, "nothing kept for it");
    rig.settle();
    fence.wait(Duration64::ZERO).expect("done");
    assert_eq!(words(&memory, 1024), [7; 1024]);
    assert_eq!(rig.model.breaches(), []);
}

/// Each invocation's word of four push constants, the one its id names.
const PUSHED_BY_LANE: &str = r#"OpCapability Shader
OpExtension "SPV_KHR_storage_buffer_storage_class"
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %gid %buf %push
OpExecutionMode %main LocalSize 16 1 1
OpDecorate %gid BuiltIn GlobalInvocationId
OpDecorate %rta ArrayStride 4
OpMemberDecorate %block 0 Offset 0
OpDecorate %block Block
OpDecorate %buf DescriptorSet 0
OpDecorate %buf Binding 0
OpDecorate %words ArrayStride 4
OpMemberDecorate %pc 0 Offset 0
OpDecorate %pc Block
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%v3u = OpTypeVector %uint 3
%pv3 = OpTypePointer Input %v3u
%gid = OpVariable %pv3 Input
%rta = OpTypeRuntimeArray %uint
%block = OpTypeStruct %rta
%pblock = OpTypePointer StorageBuffer %block
%buf = OpVariable %pblock StorageBuffer
%pu = OpTypePointer StorageBuffer %uint
%u0 = OpConstant %uint 0
%u4 = OpConstant %uint 4
%words = OpTypeArray %uint %u4
%pc = OpTypeStruct %words
%ppc = OpTypePointer PushConstant %pc
%push = OpVariable %ppc PushConstant
%ppu = OpTypePointer PushConstant %uint
%main = OpFunction %void None %fn
%entry = OpLabel
%id = OpLoad %v3u %gid
%x = OpCompositeExtract %uint %id 0
%k = OpUMod %uint %x %u4
%pk = OpAccessChain %ppu %push %u0 %k
%v = OpLoad %uint %pk
%po = OpAccessChain %pu %buf %u0 %x
OpStore %po %v
OpReturn
OpFunctionEnd
"#;

/// Push constants a lane indexes are read from the copy each dispatch
/// writes where the program reads it, each dispatch's own.
#[test]
fn push_constants_a_lane_indexes_are_read_from_the_copy_each_dispatch_writes() {
    let mut rig = rig();
    let context = rig.context();
    for push in [[11, 22, 33, 44], [5, 6, 7, 8]] {
        let module = assemble::admit(PUSHED_BY_LANE).expect("admitted");
        let dispatched = dispatch(&context, module, &push, &[&[0; 16]], ([1, 1, 1], DEADLINE))
            .expect("dispatched");
        rig.settle();
        dispatched
            .fence()
            .wait(Duration64::ZERO)
            .expect("run to its end");
        let expected: Vec<u32> = (0..16).map(|x| push[x % 4]).collect();
        assert_eq!(dispatched.words().expect("read"), [expected]);
    }
    assert_eq!(rig.model.breaches(), []);
}
