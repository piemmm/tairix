//! Deterministic fuzz harness for the software device's shader interpreter.
//!
//! Each round generates a random compute module the validator admits
//! (`tairix_fuzzseed::shader`, all of it) — arithmetic over every scalar
//! kind, vectors, conversions, selections and data-dependent loops with early
//! breaks, calls, barriers, subgroup operations, and private, workgroup and
//! input-buffer accesses at indexes drawn from the data — lowers it, and
//! dispatches it over random inputs; then mutates its words and runs
//! whichever mutants the validator admits.
//! The invariants are:
//!
//! 1. Nothing panics, and no admitted module faults the device: lowering and
//!    interpretation are total over every bit pattern.
//! 2. A dispatch completes or is stopped at its deadline, never later than a
//!    check of the clock past it.
//! 3. Nothing is written outside the bound output range: the allocation's
//!    other bytes, the read-only input among them, are unchanged.
//! 4. A generated module, which writes only its own invocation's words, gives
//!    the same bytes run on one core and split across several.
//!
//! Runs the fixed smoke sweep under plain `cargo test`; keeps drawing from the
//! same seeded stream until `TAIRIX_FUZZ_BUDGET_SECS` elapses under
//! `cargo xtask fuzz`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::vec::Vec;

use tairix_abi::time::MonotonicClock;
use tairix_abi::Duration64;
use tairix_fuzzseed::shader::{generate, mutant, Profile, Stage};
use tairix_fuzzseed::Prng;
use tairix_gpu::DescriptorType;
use tairix_gpu::{
    AllocationDesc, BindSetEntry, BufferDesc, BufferUsage, ComputePipelineDesc, ContextDesc,
    Device, Error, LayoutBinding, Loss, NoThreads, PushConstants, Resource, SoftwareDesc,
    Submission, DEFAULT_SUBGROUP_SIZE,
};
use tairix_spirv::{Access, Admitted, Module, Stages};

/// Rounds per sweep.
const ROUNDS_PER_SWEEP: u32 = 40;

/// Mutants of each round's module.
const MUTANTS_PER_ROUND: u32 = 12;

/// The words of the output range, and where it and the input lie in their
/// one allocation, sentinel bytes about both.
const OUTPUT_WORDS: u64 = 4096;
const OUTPUT_AT: u64 = 256;
const INPUT_WORDS: u64 = 256;
const INPUT_AT: u64 = OUTPUT_AT + OUTPUT_WORDS * 4 + 256;
const ALLOCATION: u64 = INPUT_AT + INPUT_WORDS * 4 + 256;
const SENTINEL: u8 = 0xa5;

/// A byte of the allocation, as an index.
fn place(byte: u64) -> usize {
    usize::try_from(byte).expect("within the allocation")
}

/// A clock a nanosecond on at every reading, so a submission given a
/// nanosecond is stopped at its second check, deterministically.
#[derive(Default)]
struct Ticking(AtomicU64);

impl MonotonicClock for Ticking {
    fn now_ns(&self) -> u64 {
        self.0.fetch_add(1, Ordering::Relaxed)
    }
}

fn device(runner: Arc<dyn tairix_parallel::JobRunner + Send>) -> Device {
    Device::software(&SoftwareDesc {
        memory_bytes: 64 << 20,
        clock: Arc::new(Ticking::default()),
        runner,
        threads: &NoThreads,
        subgroup_size: DEFAULT_SUBGROUP_SIZE,
    })
    .expect("a software device")
}

/// What one dispatch of a module left: its context's state and every byte
/// of its allocation, read through a context that imported it.
struct Ran {
    state: Result<(), Error>,
    bytes: Vec<u8>,
}

/// The inputs a round runs its modules over.
struct Inputs {
    allocation: Vec<u8>,
    push: [u8; 16],
    groups: u32,
}

/// Lower and dispatch `admitted` on `device`, or answer why a pipeline was
/// not made.
fn dispatch(device: &Device, admitted: Admitted, inputs: &Inputs) -> Result<Ran, Error> {
    let context = device.create_context(&ContextDesc::default())?;
    let watcher = device.create_context(&ContextDesc::default())?;
    let module = context.create_shader_module(admitted)?;
    let binding = |binding, access| LayoutBinding {
        binding,
        kind: DescriptorType::StorageBuffer,
        count: 1,
        access,
        stages: Stages::COMPUTE,
    };
    let set_layout = context.create_bind_set_layout(&[
        binding(0, Access::READ.with(Access::WRITE)),
        binding(1, Access::READ),
    ])?;
    let layout = context.create_pipeline_layout(
        &[&set_layout],
        PushConstants {
            bytes: 16,
            stages: Stages::COMPUTE,
        },
    )?;
    let pipeline = context.create_compute_pipeline(&ComputePipelineDesc {
        module: &module,
        entry_point: "main",
        layout: &layout,
        specialization: &[],
    })?;
    let memory = context.allocate(&AllocationDesc {
        size: ALLOCATION,
        memory_type: 0,
    })?;
    memory.write(0, &inputs.allocation)?;
    let seen = watcher.import(memory.export()?)?;
    let buffer = context.create_buffer(
        &memory,
        &BufferDesc {
            offset: 0,
            size: ALLOCATION,
            usage: BufferUsage::STORAGE,
        },
    )?;
    let output = [Resource::Buffer {
        buffer: &buffer,
        offset: OUTPUT_AT,
        size: OUTPUT_WORDS * 4,
    }];
    let input = [Resource::Buffer {
        buffer: &buffer,
        offset: INPUT_AT,
        size: INPUT_WORDS * 4,
    }];
    let set = context.create_bind_set(
        &set_layout,
        &[
            BindSetEntry {
                binding: 0,
                resources: &output,
            },
            BindSetEntry {
                binding: 1,
                resources: &input,
            },
        ],
    )?;
    let mut commands = context.command_buffer();
    commands.dispatch(&pipeline, &[&set], &inputs.push, [inputs.groups, 1, 1])?;
    let queue = context.queue(0, 0)?;
    let submitted = queue.submit(&Submission {
        command_buffers: &[&commands],
        waits: &[],
        signals: &[],
        deadline: Duration64::from_nanos(1),
    });
    if let Err(refused) = submitted {
        panic!("a checked dispatch was refused: {refused:?}");
    }
    let mut bytes = vec![0u8; place(ALLOCATION)];
    seen.read(0, &mut bytes)?;
    Ok(Ran {
        state: context.status(),
        bytes,
    })
}

/// Hold one run to the first three invariants.
fn check(ran: &Ran, inputs: &Inputs) {
    assert!(
        matches!(ran.state, Ok(()) | Err(Error::Lost(Loss::Overran))),
        "a dispatch ended {:?}",
        ran.state
    );
    let output = place(OUTPUT_AT)..place(OUTPUT_AT + OUTPUT_WORDS * 4);
    for (at, (&now, &before)) in ran.bytes.iter().zip(&inputs.allocation).enumerate() {
        if !output.contains(&at) {
            assert_eq!(now, before, "byte {at}, outside the output, was written");
        }
    }
}

fn run_round(rng: &mut Prng, serial: &Device, split: &Device) {
    let size = *rng.pick(&[1u32, 7, 32, 64, 100]);
    let text = generate(rng, Stage::Compute(size), Profile::ALL);
    let admitted = tairix_spirv::assemble::admit(&text)
        .unwrap_or_else(|refusal| panic!("{refusal:?} refused the generated module\n{text}"));
    let mut allocation = vec![SENTINEL; place(ALLOCATION)];
    let input = place(INPUT_AT)..place(INPUT_AT + INPUT_WORDS * 4);
    rng.fill(&mut allocation[input]);
    let mut push = [0u8; 16];
    rng.fill(&mut push);
    let inputs = Inputs {
        allocation,
        push,
        groups: 1 + rng.next_u32() % 3,
    };
    let module = admitted.module().bytes().to_vec();
    match dispatch(serial, admitted, &inputs) {
        Ok(ran) => {
            check(&ran, &inputs);
            let again = tairix_spirv::assemble::admit(&text).expect("admitted again");
            let other = dispatch(split, again, &inputs).expect("made on the other device too");
            check(&other, &inputs);
            if ran.state.is_ok() && other.state.is_ok() {
                assert!(
                    ran.bytes == other.bytes,
                    "one core and several disagree over\n{text}"
                );
            }
        }
        Err(Error::TooLarge) => {}
        Err(error) => panic!("{error:?} making a pipeline of\n{text}"),
    }
    for _ in 0..MUTANTS_PER_ROUND {
        let bytes = mutant(rng, &module);
        let Ok(module) = Module::decode(&bytes) else {
            continue;
        };
        let Ok(admitted) = Admitted::new(module) else {
            continue;
        };
        match dispatch(serial, admitted, &inputs) {
            Ok(ran) => check(&ran, &inputs),
            Err(
                Error::TooLarge | Error::EntryPoint | Error::Disagreement(_) | Error::Unsupported,
            ) => {}
            Err(error) => panic!("{error:?} making a pipeline of a mutant"),
        }
    }
}

#[test]
fn the_interpreter_is_total_contained_and_deterministic_over_generated_modules() {
    let serial = device(Arc::new(tairix_parallel::Serial));
    let split = device(Arc::new(tairix_parallel::Reversed::new(4)));
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "the_interpreter_is_total_contained_and_deterministic_over_generated_modules",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    loop {
        for _ in 0..ROUNDS_PER_SWEEP {
            run_round(&mut rng, &serial, &split);
        }
        if !tairix_fuzzseed::within_budget(deadline) {
            break;
        }
    }
}
