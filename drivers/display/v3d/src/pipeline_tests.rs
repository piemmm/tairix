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
use crate::program::{
    ComputeForm, Form, Record, RecordKind, Threads, UtileStep, VertexForm, ViewField, ViewportTerm,
    RECORD_BYTES,
};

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
        records: Vec::new(),
        scratch_bytes,
        form: Form::Compute(ComputeForm {
            workgroup_size: [64, 1, 1],
            workgroup_bytes,
            apart: false,
        }),
    }
}

/// One uniform of every kind a program reads.
const EVERY: [Uniform; 24] = [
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
    Uniform::Within {
        binding: 1,
        element: 1,
        byte: 8,
        bytes: 4,
    },
    Uniform::Workgroups(Axis::Y),
    Uniform::WorkgroupBase(Axis::Z),
    Uniform::WorkgroupMemory,
    Uniform::Scratch,
    Uniform::ScratchStride,
    Uniform::Discard,
    Uniform::Texture {
        record: 1,
        words: 0b1001,
    },
    Uniform::Sampler {
        record: 0,
        halves: false,
        quads: true,
    },
    Uniform::View {
        binding: 2,
        element: 3,
        field: ViewField::Utile(UtileStep::Row),
    },
    Uniform::VertexBase,
    Uniform::InstanceBase,
    Uniform::Attribute(1),
    Uniform::AttributeLast(1),
    Uniform::Zeros,
    Uniform::BoundOnBlocks,
    Uniform::Viewport(ViewportTerm::ZScale),
    Uniform::BlendConstant {
        channel: 2,
        normalised: true,
    },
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
/// each dispatch, job or draw after it, never both: the pipeline's word for
/// one written after it is a placeholder.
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
        records: 0x2040,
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
            // The second record from the first's 0x2040.
            Uniform::Texture { .. } => Some(0x2060 | 0b1001),
            _ => None,
        };
        match Supplier::of(uniform) {
            Supplier::Pipeline => assert_eq!(Some(fixed.word(uniform)), value, "{uniform:?}"),
            Supplier::Dispatch | Supplier::Job(_) | Supplier::Draw => {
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
            Supplier::Dispatch,
            Supplier::Dispatch,
            Supplier::Dispatch,
            Supplier::Dispatch,
            Supplier::Dispatch,
            Supplier::Job(Axis::Z),
            Supplier::Dispatch,
            Supplier::Dispatch,
            Supplier::Draw,
            Supplier::Draw,
            Supplier::Draw,
            Supplier::Draw,
            Supplier::Draw,
            Supplier::Draw,
            Supplier::Draw,
            Supplier::Draw,
        ]
    );
}

/// A dispatch is laid out for no program a draw runs, nor one asking for what
/// only a draw supplies.
#[test]
fn a_dispatch_runs_no_program_of_a_draw() {
    let mut drawn = program(1, vec![Uniform::Constant(0)], 0, 0);
    drawn.form = Form::Vertex(VertexForm::default());
    assert!(matches!(
        Laid::new(&drawn, 0, 0, QPUS),
        Err(Error::Malformed)
    ));
    let asking = program(1, vec![Uniform::VertexBase], 0, 0);
    assert!(matches!(
        Laid::new(&asking, 0, 0, QPUS),
        Err(Error::Malformed)
    ));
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
    let slots = Packing::of(64, false).and_then(|packing| packing.slots(100));
    let workgroups = u64::from(slots.expect("slots")) * 100;
    let parts = Parts::of(&read, workgroups, 16, QPUS);
    let code = 5 * 8 + u64::from(PREFETCH_BYTES);
    assert_eq!(parts.stream, code.next_multiple_of(line));
    let copy = (parts.stream + 3 * 4).next_multiple_of(line);
    assert_eq!(parts.push, Some(copy));
    assert_eq!(parts.read, copy + 16, "no records, no line for them");
    let mut recorded = read.clone();
    recorded.records = vec![
        Record {
            binding: 0,
            element: 0,
            kind: RecordKind::Sampled,
        };
        3
    ];
    let with_records = Parts::of(&recorded, workgroups, 16, QPUS);
    let records = (copy + 16).next_multiple_of(line);
    assert_eq!(with_records.records, records);
    assert_eq!(with_records.read, records + 3 * u64::from(RECORD_BYTES));
    assert_eq!(parts.scratch, workgroups.next_multiple_of(line));
    assert_eq!(
        parts.work,
        parts.scratch + u64::from(THREAD_SLOTS) * u64::from(QPUS) * 48
    );
}

/// A program asking for bytes a buffer may not hold keeps a block of zeros, past all
/// else the GPU only reads.
#[test]
fn a_program_told_where_it_may_read_keeps_a_block_of_zeros() {
    let within = Uniform::Within {
        binding: 0,
        element: 0,
        byte: 16,
        bytes: 16,
    };
    let mut asking = program(3, vec![within, Uniform::PushAddress], 0, 0);
    let parts = Parts::of(&asking, 0, 20, QPUS);
    let copied = parts.push.expect("a copy") + 20;
    assert_eq!(parts.zeros, copied.next_multiple_of(16));
    assert_eq!(parts.read, parts.zeros + 16);
    asking.records = vec![Record {
        binding: 0,
        element: 0,
        kind: RecordKind::Texels,
    }];
    let parts = Parts::of(&asking, 0, 20, QPUS);
    assert_eq!(parts.zeros, parts.records + u64::from(RECORD_BYTES));
    assert_eq!(parts.shifted(4096).zeros, parts.zeros + 4096);
}

/// The bytes a program asks for are given where its descriptor holds them whole, and
/// else as the zeros.
#[test]
fn bytes_a_buffer_does_not_hold_whole_are_read_from_the_zeros() {
    /// Two buffers, of 24 bytes and of 48.
    struct Buffers;
    impl Descriptors for Buffers {
        fn memory(&self, binding: u32, element: u32) -> Option<(u32, u32)> {
            [(0x4000, 24), (0x8000, 48)]
                .get(element as usize)
                .copied()
                .filter(|_| binding == 1)
        }
        fn view(&self, _: u32, _: u32) -> Option<ViewWords> {
            None
        }
        fn state(&self, _: RecordKind, _: u32, _: u32) -> Option<StateWords> {
            None
        }
        fn unnormalized(&self, _: u32, _: u32) -> Option<bool> {
            None
        }
    }
    let zeros = 0x60;
    let read = |element, byte, bytes| {
        let within = Uniform::Within {
            binding: 1,
            element,
            byte,
            bytes,
        };
        given(within, &Buffers, &[], ((&[], 0), zeros))
    };
    assert_eq!(read(0, 0, 16), Some(0x4000));
    assert_eq!(read(0, 16, 8), Some(0x4010));
    assert_eq!(read(0, 16, 12), Some(zeros), "in part");
    assert_eq!(read(0, 32, 16), Some(zeros), "none of them");
    assert_eq!(read(1, 32, 16), Some(0x8020));
    assert_eq!(read(1, u32::MAX - 3, 4), Some(zeros), "past every address");
    assert_eq!(read(2, 0, 4), None, "no such descriptor");
}

#[test]
fn a_program_reading_its_push_constants_as_uniforms_holds_no_copy() {
    let parts = Parts::of(&program(1, vec![Uniform::Push(0)], 0, 0), 0, 16, QPUS);
    assert_eq!(parts.push, None);
    let fetched = u64::from(STREAM_PREFETCH_BYTES);
    assert_eq!(parts.read, parts.stream + 4 + fetched);
    assert_eq!(parts.work, 0, "no memory the GPU writes");
}

#[test]
fn scratch_alone_starts_the_memory_the_gpu_writes() {
    let parts = Parts::of(&program(1, Vec::new(), 0, 32), 0, 0, QPUS);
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
    let parts = Parts::of(&scratch_only, 0, 0, QPUS);
    let fixed = Fixed::of(&scratch_only, &parts, 0, (&code, Some(&work)), discard).expect("fixed");
    assert_eq!(fixed.push, discard, "no copy");
    assert_eq!(fixed.workgroup_memory, discard, "no workgroup memory");
    assert_eq!(fixed.scratch, work.address());
    let neither = program(1, vec![Uniform::PushAddress], 0, 0);
    let parts = Parts::of(&neither, 0, 8, QPUS);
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

/// Each record a dispatch writes is the state of its kind its descriptor
/// packs, each sampler word its record's address and whether its sampler's
/// coordinates count texels, and each view word its view's or texel
/// buffer's; a
/// descriptor of no such state, sampler or view answers none, which loses
/// the context at the dispatch.
#[test]
fn a_dispatch_writes_the_states_and_words_its_descriptors_hold() {
    use crate::image::{V3dBufferView, V3dSampler, ViewWords};
    use tairix_gpu::Format;
    type Resource<'a> = SetResource<'a, V3d<Model>>;
    let words = ViewWords::of_texels(0x4000, (12, 48), Format::R32Uint);
    let (mut view, mut colour) = (
        crate::image::tests::placed_view(100),
        crate::image::tests::placed_view(100),
    );
    for view in [&mut view, &mut colour] {
        view.sampled = [1, 2, 3, 4, 5, 6];
        view.texels = [7, 8, 9, 10, 11, 12];
        view.words = words;
    }
    view.compared = Some([25, 26, 27, 28, 29, 30]);
    colour.compared = None;
    let texels = V3dBufferView {
        state: [13, 14, 15, 16, 17, 18],
        words: ViewWords::of_texels(0x8000, (3, 12), Format::Rgba8Unorm),
    };
    let sampler = V3dSampler {
        state: [19, 20, 21, 22, 23, 24],
        unnormalized: true,
    };
    let image = || Resource::Image(&view);
    let combined = || Resource::ImageSampler(&view, &sampler);
    let buffer = || Resource::TexelBuffer(&texels);
    let alone = || Resource::Sampler(&sampler);
    assert_eq!(
        record_state(RecordKind::Sampled, &image()),
        Some(view.sampled)
    );
    assert_eq!(
        record_state(RecordKind::Texels, &combined()),
        Some(view.texels)
    );
    assert_eq!(
        record_state(RecordKind::Texels, &buffer()),
        Some(texels.state)
    );
    assert_eq!(
        record_state(RecordKind::Sampler, &combined()),
        Some(sampler.state)
    );
    assert_eq!(
        record_state(RecordKind::Sampler, &alone()),
        Some(sampler.state)
    );
    assert_eq!(
        record_state(RecordKind::Compared, &combined()),
        view.compared
    );
    assert_eq!(
        record_state(RecordKind::Compared, &Resource::Image(&colour)),
        None
    );
    assert_eq!(record_state(RecordKind::Compared, &buffer()), None);
    assert_eq!(record_state(RecordKind::Sampled, &buffer()), None);
    assert_eq!(record_state(RecordKind::Sampler, &image()), None);
    assert_eq!(record_state(RecordKind::Texels, &alone()), None);
    assert_eq!(sampler_unnormalized(&combined()), Some(true));
    assert_eq!(sampler_unnormalized(&image()), None);
    assert_eq!(view_words(&combined()), Some(words));
    assert_eq!(
        view_words(&buffer()).map(|w| (w.address, w.range)),
        Some((0x8000, 12))
    );
    assert_eq!(view_words(&alone()), None);
    assert_eq!(record_address(0x1040, 2), Some(0x1080));
    assert_eq!(
        record_address(u32::MAX - 0x1f, 1),
        None,
        "past the GPU's addresses"
    );
}
