//! Deterministic fuzz harness for the QPU compiler, the compile sandbox's
//! reader of a client's module.
//!
//! Each round generates a random compute module (`tairix_fuzzseed::compute`,
//! the V3D's part of it: no subgroup operations, and barriers only where
//! every invocation reaches them), compiles it, admits it, and runs it on the
//! QPU model over random inputs; then mutates its words and does the same
//! with whichever mutants the validator admits. The invariants are:
//!
//! 1. Compiling is total: a module compiles or is refused, a generated one
//!    only for a bound passed.
//! 2. Every program the compiler answers is admitted.
//! 3. A generated module's program runs to its end on the model; a mutant's
//!    ends, or runs away and the context's reset contains it. Either writes
//!    nothing but its buffers — a generated module its output alone — its
//!    workgroup memory and its scratch.
//! 4. A generated module of neither floats nor shared writes, whose output
//!    every device computes alike, leaves its output as the software device
//!    does, to the bit.
//!
//! Runs a fixed sweep under plain `cargo test`; keeps drawing from the logged
//! seed until `TAIRIX_FUZZ_BUDGET_SECS` elapses under `cargo xtask fuzz`.

use std::fmt::Write;

use tairix_drv_display_v3d::admit::{admit, Layout, Refusal as AdmitRefusal};
use tairix_drv_display_v3d::compile::{compile, lanes, Refusal};
use tairix_drv_display_v3d::model::{listing, run, Fault, Memory, Supply, QPUS};
use tairix_drv_display_v3d::program::{Program, Uniform, DISCARD_BYTES, THREAD_SLOTS};
use tairix_fuzzseed::compute::{generate, mutant, Profile};
use tairix_fuzzseed::Prng;
use tairix_gpu::testing::compute::SoftwareGpu;
use tairix_spirv::{Admitted, Module, Stage};

/// Rounds per sweep.
const ROUNDS_PER_SWEEP: u32 = 24;

/// Mutants of each round's module.
const MUTANTS_PER_ROUND: u32 = 12;

/// What the V3D runs of the generator's modules.
const V3D: Profile = Profile {
    subgroups: false,
    nested_barriers: false,
    floats: true,
    shared_writes: true,
};

/// The part of it whose output is one on every device.
const EXACT: Profile = Profile {
    floats: false,
    shared_writes: false,
    ..V3D
};

/// Where each part of the model's memory lies, in bytes: the two buffers,
/// the push constants' copy, the region workgroup memory is placed in, the
/// discard region, and scratch, last, as much as a program declares.
const OUTPUT_AT: u32 = 0x1000;
const OUTPUT_WORDS: u32 = 4096;
const INPUT_AT: u32 = 0x6000;
const INPUT_WORDS: u32 = 256;
const PUSH_AT: u32 = 0x7000;
const WORKGROUP_AT: u32 = 0x8000;
const REGION_BYTES: u32 = 0x1_0000;
const DISCARD_AT: u32 = 0x1_8000;
const SCRATCH_AT: u32 = 0x2_0000;
const MEMORY_WORDS: usize = (SCRATCH_AT / 4) as usize;

/// The most scratch a slot is given here: far past what a generated module's
/// spills take, so only a mutant's private arrays reach it.
const SCRATCH_BOUND: u32 = 0x1_0000;

/// The most workgroups a round dispatches, one job holding them all.
const MOST_GROUPS: u32 = 3;

/// The slots the workgroup region is cut into, each a workgroup's memory at
/// most: each workgroup of a round's one job takes the slot of its place.
const WORKGROUP_SLOTS: u32 = 16;
const _: () = assert!(MOST_GROUPS <= WORKGROUP_SLOTS);

/// The threads scratch holds one each of: every thread index the model's
/// QPUs run under.
const SCRATCH_SLOTS: u32 = THREAD_SLOTS * QPUS;

/// What every word no input sets holds.
const SENTINEL: u32 = 0xa5a5_a5a5;

/// A thread's instructions before it is held to have run away.
const STEPS: u64 = 1 << 22;

/// The model's memory and the dispatch a round runs its programs over.
struct Inputs {
    memory: Vec<u32>,
    push: [u32; 4],
    groups: u32,
}

impl Inputs {
    fn draw(rng: &mut Prng) -> Self {
        let mut memory = vec![SENTINEL; MEMORY_WORDS];
        let input = (INPUT_AT / 4) as usize..((INPUT_AT / 4) + INPUT_WORDS) as usize;
        for word in &mut memory[input] {
            *word = rng.next_u32();
        }
        let push = [
            rng.next_u32(),
            rng.next_u32(),
            rng.next_u32(),
            rng.next_u32(),
        ];
        let at = (PUSH_AT / 4) as usize;
        memory[at..at + push.len()].copy_from_slice(&push);
        Self {
            memory,
            push,
            groups: 1 + rng.next_u32() % MOST_GROUPS,
        }
    }
}

/// `admitted`'s compute entry point lowered and compiled, or `None` where it
/// has none the dispatch could run.
fn compiled(admitted: &Admitted) -> Option<Result<Program, Refusal>> {
    let entry = admitted
        .entry_points()
        .iter()
        .position(|point| point.stage() == Stage::Compute)?;
    let specialized = admitted.specialize(&[]).ok()?;
    let size = specialized.workgroup_size(entry)?;
    let point = &admitted.entry_points()[entry];
    Some(
        tairix_shaderir::lower(admitted, point, &specialized, size, lanes(size))
            .map_err(Refusal::from)
            .and_then(compile),
    )
}

/// The instruction admission refused at, or the first.
fn refused_at(refusal: AdmitRefusal) -> usize {
    match refusal {
        AdmitRefusal::Decode(ip)
        | AdmitRefusal::Operation(ip)
        | AdmitRefusal::Partition(ip)
        | AdmitRefusal::Undefined(ip)
        | AdmitRefusal::Branch(ip)
        | AdmitRefusal::Sequence(ip)
        | AdmitRefusal::Uniforms(ip)
        | AdmitRefusal::Entry(ip)
        | AdmitRefusal::Queue(ip)
        | AdmitRefusal::End(ip) => ip,
        AdmitRefusal::Size | AdmitRefusal::Layout => 0,
    }
}

/// Whether a write to `byte` is one `program` may make: a generated module
/// writes its output alone of the buffers, a mutant either.
fn writable(program: &Program, byte: u32, generated: bool) -> bool {
    let within = |at: u32, bytes: u32| (at..at + bytes).contains(&byte);
    within(OUTPUT_AT, OUTPUT_WORDS * 4)
        || (!generated && within(INPUT_AT, INPUT_WORDS * 4))
        || within(WORKGROUP_AT, WORKGROUP_SLOTS * program.workgroup_bytes)
        || within(SCRATCH_AT, SCRATCH_SLOTS * program.scratch_bytes)
        || within(DISCARD_AT, DISCARD_BYTES)
}

/// `program` admitted and run over `inputs`, held to the third invariant;
/// `generated` for a module the generator wrote. The output it left, where
/// admitted.
fn check(program: &Program, inputs: &Inputs, generated: bool) -> Option<Vec<u32>> {
    let bindings = program.bindings.clone();
    let layout = Layout {
        bindings: &bindings,
        max_workgroup_bytes: REGION_BYTES / WORKGROUP_SLOTS,
        max_scratch_bytes: SCRATCH_BOUND,
        push_bytes: 16,
    };
    if let Err(refusal) = admit(program, &layout) {
        // A mutant may ask for more memory than the regions hold, or read
        // push constants past the layout's.
        let overreach = match refusal {
            AdmitRefusal::Layout => true,
            AdmitRefusal::Entry(at) => matches!(
                program.uniforms.get(at),
                Some(&Uniform::Push(byte)) if byte + 4 > layout.push_bytes
            ),
            _ => false,
        };
        assert!(
            !generated && overreach,
            "compiled, then refused admission: {refusal:?}\n{}",
            listing(program, refused_at(refusal), 40)
        );
        return None;
    }
    let descriptors = program
        .bindings
        .iter()
        .map(|binding| {
            let place = match (binding.set, binding.number) {
                (0, 0) => (OUTPUT_AT, OUTPUT_WORDS * 4),
                (0, 1) => (INPUT_AT, INPUT_WORDS * 4),
                _ => (0, 0),
            };
            vec![place; binding.count as usize]
        })
        .collect();
    let supply = Supply {
        push: inputs.push.to_vec(),
        push_address: PUSH_AT,
        descriptors,
        views: Vec::new(),
        unnormalized: Vec::new(),
        records: 0,
        workgroups: [inputs.groups, 1, 1],
        job_batches: 0,
        workgroup_memory: WORKGROUP_AT,
        scratch: SCRATCH_AT,
        discard: DISCARD_AT,
        steps: STEPS,
        sfu_skew: 0,
    };
    let mut memory = Memory {
        words: inputs.memory.clone(),
    };
    let scratch =
        usize::try_from(SCRATCH_SLOTS * program.scratch_bytes / 4).expect("admitted scratch");
    memory.words.resize(MEMORY_WORDS + scratch, SENTINEL);
    match run(program, &mut memory, &supply) {
        Ok(()) => {}
        Err(Fault::Runaway) if !generated => {}
        Err(fault) => panic!(
            "admitted, then {fault:?} on the model:\n{}",
            listing(program, fault.at().unwrap_or(0), 40)
        ),
    }
    for (at, (&now, &before)) in memory.words.iter().zip(&inputs.memory).enumerate() {
        let byte = u32::try_from(at * 4).expect("a small address");
        assert!(
            now == before || writable(program, byte, generated),
            "byte {byte:#x}, outside what it may write, was written (generated: {generated})"
        );
    }
    let output = (OUTPUT_AT / 4) as usize..((OUTPUT_AT / 4) + OUTPUT_WORDS) as usize;
    Some(memory.words[output].to_vec())
}

/// The output the software device leaves running `admitted` over `inputs`.
fn on_software(gpu: &SoftwareGpu, admitted: Admitted, inputs: &Inputs) -> Vec<u32> {
    let word = |at: u32, words: u32| (at / 4) as usize..((at / 4) + words) as usize;
    let output = &inputs.memory[word(OUTPUT_AT, OUTPUT_WORDS)];
    let input = &inputs.memory[word(INPUT_AT, INPUT_WORDS)];
    let mut buffers = gpu
        .run(
            admitted,
            &inputs.push,
            &[output, input],
            [inputs.groups, 1, 1],
        )
        .unwrap_or_else(|error| panic!("the software device refused: {error:?}"));
    buffers.swap_remove(0)
}

fn run_round(rng: &mut Prng, gpu: &SoftwareGpu) {
    let size = *rng.pick(&[1u32, 7, 16, 32, 64, 100]);
    let exact = rng.below(2) == 0;
    let text = generate(rng, size, if exact { EXACT } else { V3D });
    let admitted = tairix_spirv::assemble::admit(&text)
        .unwrap_or_else(|refusal| panic!("{refusal:?} refused the generated module\n{text}"));
    let inputs = Inputs::draw(rng);
    let module = admitted.module().bytes().to_vec();
    match compiled(&admitted) {
        Some(Ok(program)) => {
            let output = check(&program, &inputs, true);
            if exact {
                let expected = on_software(gpu, admitted, &inputs);
                let output = output.unwrap_or_else(|| panic!("not admitted:\n{text}"));
                if let Some(at) = output.iter().zip(&expected).position(|(a, b)| a != b) {
                    panic!(
                        "word {at} of the output is {:#x} on the model, {:#x} on the software device, over {} workgroups:\n{text}",
                        output[at], expected[at], inputs.groups
                    );
                }
            }
        }
        Some(Err(Refusal::Budget)) => {}
        Some(Err(refusal)) => panic!("{refusal:?} compiling\n{text}"),
        None => panic!("no compute entry point in\n{text}"),
    }
    for _ in 0..MUTANTS_PER_ROUND {
        let bytes = mutant(rng, &module);
        let Ok(module) = Module::decode(&bytes) else {
            continue;
        };
        let Ok(admitted) = Admitted::new(module) else {
            continue;
        };
        match compiled(&admitted) {
            Some(Ok(program)) => {
                check(&program, &inputs, false);
            }
            Some(Err(Refusal::Malformed)) => {
                panic!("an admitted mutant broke a guarantee of the front end's")
            }
            Some(Err(_)) | None => {}
        }
    }
}

/// A module of 16 invocations whose each lane computes `values` words, all
/// live at the first of its stores to the output.
fn spilling(values: u32) -> String {
    let mut text = String::from(
        r#"OpCapability Shader
OpExtension "SPV_KHR_storage_buffer_storage_class"
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %gid %out %in
OpExecutionMode %main LocalSize 16 1 1
OpDecorate %gid BuiltIn GlobalInvocationId
OpDecorate %rta ArrayStride 4
OpMemberDecorate %block 0 Offset 0
OpDecorate %block Block
OpDecorate %out DescriptorSet 0
OpDecorate %out Binding 0
OpDecorate %in DescriptorSet 0
OpDecorate %in Binding 1
%void = OpTypeVoid
%fn = OpTypeFunction %void
%uint = OpTypeInt 32 0
%vec = OpTypeVector %uint 3
%pvec = OpTypePointer Input %vec
%gid = OpVariable %pvec Input
%rta = OpTypeRuntimeArray %uint
%block = OpTypeStruct %rta
%pblock = OpTypePointer StorageBuffer %block
%out = OpVariable %pblock StorageBuffer
%in = OpVariable %pblock StorageBuffer
%puint = OpTypePointer StorageBuffer %uint
%zero = OpConstant %uint 0
%one = OpConstant %uint 1
"#,
    );
    writeln!(text, "%count = OpConstant %uint {values}").expect("written");
    for k in 0..values {
        writeln!(text, "%c{k} = OpConstant %uint {}", 1000 + 3 * k).expect("written");
    }
    text.push_str(
        "%main = OpFunction %void None %fn
%entry = OpLabel
%id = OpLoad %vec %gid
%x = OpCompositeExtract %uint %id 0
%a0 = OpIMul %uint %x %count
",
    );
    for k in 0..values {
        writeln!(text, "%v{k} = OpIAdd %uint %x %c{k}").expect("written");
    }
    for k in 0..values {
        if k > 0 {
            writeln!(text, "%a{k} = OpIAdd %uint %a{} %one", k - 1).expect("written");
        }
        writeln!(
            text,
            "%p{k} = OpAccessChain %puint %out %zero %a{k}\nOpStore %p{k} %v{k}"
        )
        .expect("written");
    }
    text.push_str("OpReturn\nOpFunctionEnd\n");
    text
}

#[test]
fn a_program_given_the_scratch_it_declares_runs_its_spills_contained() {
    // Its spills take a slot more scratch than the workgroup region gives it:
    // provisioned as it declares, it is admitted and runs contained.
    let admitted = tairix_spirv::assemble::admit(&spilling(128)).expect("admitted");
    let program = compiled(&admitted)
        .expect("a compute entry point")
        .expect("compiled");
    assert!(
        program.scratch_bytes > REGION_BYTES / WORKGROUP_SLOTS,
        "{} bytes of scratch a slot",
        program.scratch_bytes
    );
    let inputs = Inputs::draw(&mut Prng::new(1));
    assert!(check(&program, &inputs, true).is_some(), "not admitted");
}

#[test]
fn compiling_is_total_and_what_it_compiles_is_admitted_and_runs_contained() {
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "compiling_is_total_and_what_it_compiles_is_admitted_and_runs_contained",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let gpu = SoftwareGpu::new(16).expect("a software device");
    loop {
        for _ in 0..ROUNDS_PER_SWEEP {
            run_round(&mut rng, &gpu);
        }
        if !tairix_fuzzseed::within_budget(deadline) {
            break;
        }
    }
}
