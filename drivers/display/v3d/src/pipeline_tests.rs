use alloc::collections::BTreeSet;
use alloc::vec;
use alloc::vec::Vec;
use core::mem::{discriminant, variant_count};

use tairix_abi::Errno;
use tairix_gpu::Error;
use tairix_sandbox::{SandboxError, WorkerEnd};

use super::*;
use crate::admit;
use crate::compile::Unsupported;
use crate::gpu_model::Model;
use crate::model::QPUS;
use crate::program::Threads;

/// A program of `instructions` reading `uniforms`, its workgroup of 64 taking
/// `workgroup_bytes`, each of its threads `scratch_bytes`.
fn program(
    instructions: usize,
    uniforms: Vec<Uniform>,
    workgroup_bytes: u32,
    scratch_bytes: u32,
) -> Program {
    Program {
        code: vec![0; instructions],
        uniforms,
        threads: Threads::Four,
        single_segment: false,
        bindings: Vec::new(),
        workgroup_size: [64, 1, 1],
        workgroup_bytes,
        scratch_bytes,
    }
}

/// One uniform of every kind a program reads.
const EVERY: [Uniform; 12] = [
    Uniform::Constant(7),
    Uniform::Push(4),
    Uniform::PushAddress,
    Uniform::PushRange,
    Uniform::Address {
        binding: 0,
        element: 1,
    },
    Uniform::Range {
        binding: 1,
        element: 0,
    },
    Uniform::Workgroups(Axis::Y),
    Uniform::WorkgroupBase(Axis::Z),
    Uniform::WorkgroupMemory,
    Uniform::Scratch,
    Uniform::ScratchStride,
    Uniform::Discard,
];

#[test]
fn a_compile_answering_no_program_is_told_as_lib_gpu_tells_it() {
    let sandbox = |failure| CompileFailure::Sandbox(failure);
    let ended = |end| sandbox(SandboxError::WorkerFailed(end));
    let cases = [
        (
            CompileFailure::Refused(Refusal::OutOfMemory),
            Error::OutOfMemory,
        ),
        (CompileFailure::NoMemory, Error::OutOfMemory),
        (sandbox(SandboxError::OutOfMemory), Error::OutOfMemory),
        (
            sandbox(SandboxError::WorkerUnavailable(Errno::OutOfMemory)),
            Error::OutOfMemory,
        ),
        (ended(WorkerEnd::OutOfMemory), Error::OutOfMemory),
        (CompileFailure::Refused(Refusal::Budget), Error::TooLarge),
        (CompileFailure::TooLarge, Error::TooLarge),
        (sandbox(SandboxError::RequestTooLarge), Error::TooLarge),
        (ended(WorkerEnd::OverBound), Error::TooLarge),
        (ended(WorkerEnd::Killed), Error::TooLarge),
        (
            CompileFailure::Refused(Refusal::Malformed),
            Error::Malformed,
        ),
        (CompileFailure::EntryPoint, Error::EntryPoint),
        (
            CompileFailure::Refused(Refusal::Unsupported(Unsupported::Image)),
            Error::Unsupported,
        ),
        (
            sandbox(SandboxError::WorkerUnavailable(Errno::PermissionDenied)),
            Error::Unsupported,
        ),
        (ended(WorkerEnd::Crashed), Error::Unsupported),
        (ended(WorkerEnd::TransportFailed), Error::Unsupported),
        (ended(WorkerEnd::Unknown), Error::Unsupported),
        (CompileFailure::RequestRefused, Error::Unsupported),
        (CompileFailure::ReplyMalformed, Error::Unsupported),
        (
            CompileFailure::Unadmitted(admit::Refusal::Size),
            Error::Unsupported,
        ),
    ];
    for (compiled, told) in cases {
        assert_eq!(failure(compiled), told, "{compiled:?}");
    }
}

/// Each entry of the stream is written by the pipeline as it is made, or by
/// each dispatch or job after it, never both: the pipeline's word for one
/// written after it is a placeholder.
#[test]
fn each_entry_of_the_stream_has_one_writer() {
    let kinds: BTreeSet<_> = EVERY
        .iter()
        .map(|&uniform| alloc::format!("{:?}", discriminant(&uniform)))
        .collect();
    assert_eq!(kinds.len(), variant_count::<Uniform>(), "every kind");
    let fixed = Fixed {
        push: 0x100,
        push_bytes: 16,
        workgroup_memory: 0x200,
        scratch: 0x300,
        scratch_stride: 48,
        discard: 0x400,
    };
    for uniform in EVERY {
        let value = match uniform {
            Uniform::Constant(word) => Some(word),
            Uniform::PushAddress => Some(0x100),
            Uniform::PushRange => Some(16),
            Uniform::WorkgroupMemory => Some(0x200),
            Uniform::Scratch => Some(0x300),
            Uniform::ScratchStride => Some(48),
            Uniform::Discard => Some(0x400),
            _ => None,
        };
        match Supplier::of(uniform) {
            Supplier::Pipeline => assert_eq!(Some(fixed.word(uniform)), value, "{uniform:?}"),
            Supplier::Dispatch(_) | Supplier::Job(_) => {
                assert_eq!(value, None, "{uniform:?}");
                assert_eq!(fixed.word(uniform), 0, "{uniform:?}");
            }
        }
    }
    let supplied: Vec<_> = EVERY
        .into_iter()
        .map(Supplier::of)
        .filter(|&by| by != Supplier::Pipeline)
        .collect();
    assert_eq!(
        supplied,
        [
            Supplier::Dispatch(Patch::Push(4)),
            Supplier::Dispatch(Patch::Address {
                binding: 0,
                element: 1
            }),
            Supplier::Dispatch(Patch::Range {
                binding: 1,
                element: 0
            }),
            Supplier::Dispatch(Patch::Workgroups(Axis::Y)),
            Supplier::Job(Axis::Z),
        ]
    );
}

/// The program and what the QPU fetches past it, the stream, the push
/// constants' copy and the scratch each start a line of their own, the
/// workgroup memory's slots and each thread's scratch packed within theirs.
#[test]
fn each_part_of_a_pipeline_s_memory_starts_a_line_of_its_own() {
    let line = u64::from(LINE_BYTES);
    let read = program(
        5,
        vec![Uniform::Constant(1), Uniform::PushAddress, Uniform::Discard],
        100,
        48,
    );
    let slots = Packing::of(64).and_then(|packing| packing.slots(100));
    let parts = Parts::of(&read, slots, 16, QPUS);
    let code = 5 * 8 + u64::from(PREFETCH_BYTES);
    assert_eq!(parts.stream, code.next_multiple_of(line));
    let copy = (parts.stream + 3 * 4).next_multiple_of(line);
    assert_eq!(parts.push, Some(copy));
    assert_eq!(parts.read, copy + 16);
    let slots = u64::from(slots.expect("slots"));
    assert_eq!(parts.scratch, (slots * 100).next_multiple_of(line));
    assert_eq!(
        parts.work,
        parts.scratch + u64::from(THREAD_SLOTS) * u64::from(QPUS) * 48
    );
}

#[test]
fn a_program_reading_its_push_constants_as_uniforms_holds_no_copy() {
    let parts = Parts::of(&program(1, vec![Uniform::Push(0)], 0, 0), None, 16, QPUS);
    assert_eq!(parts.push, None);
    assert_eq!(parts.read, parts.stream + 4);
    assert_eq!(parts.work, 0, "no memory the GPU writes");
}

#[test]
fn scratch_alone_starts_the_memory_the_gpu_writes() {
    let parts = Parts::of(&program(1, Vec::new(), 0, 32), None, 0, QPUS);
    assert_eq!(parts.scratch, 0);
    assert_eq!(parts.work, u64::from(THREAD_SLOTS) * u64::from(QPUS) * 32);
}

/// A part a program does not take is named by the discard line, so no
/// address the stream holds reaches past its context's memory.
#[test]
fn a_part_a_program_does_not_take_is_named_by_the_discard_line() {
    let model = Model::new();
    let (domain, _) = model.domain(16 << 20).expect("a domain");
    let code = model.carve(&domain, 4096, DmaAccess::Read).expect("code");
    let work = model
        .carve(&domain, 8192, DmaAccess::ReadWrite)
        .expect("work");
    let discard = 0x40;
    let scratch_only = program(1, vec![Uniform::Constant(0)], 0, 32);
    let parts = Parts::of(&scratch_only, None, 0, QPUS);
    let fixed = Fixed::of(&scratch_only, &parts, 0, (&code, Some(&work)), discard).expect("fixed");
    assert_eq!(fixed.push, discard, "no copy");
    assert_eq!(fixed.workgroup_memory, discard, "no workgroup memory");
    assert_eq!(fixed.scratch, work.address());
    let neither = program(1, vec![Uniform::PushAddress], 0, 0);
    let parts = Parts::of(&neither, None, 8, QPUS);
    let fixed = Fixed::of(&neither, &parts, 8, (&code, None), discard).expect("fixed");
    let copy = u32::try_from(parts.push.expect("a copy")).expect("small");
    assert_eq!(fixed.push, code.address() + copy);
    assert_eq!((fixed.workgroup_memory, fixed.scratch), (discard, discard));
}

#[test]
fn an_instruction_is_held_as_two_little_endian_words() {
    let words: Vec<_> =
        instruction_words(&[0x1122_3344_5566_7788, 0xffee_ddcc_bbaa_9900]).collect();
    assert_eq!(
        words,
        [
            (0, 0x5566_7788),
            (4, 0x1122_3344),
            (8, 0xbbaa_9900),
            (12, 0xffee_ddcc),
        ]
    );
}
