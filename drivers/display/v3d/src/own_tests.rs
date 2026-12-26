//! The driver's own programs: compiled, laid beside each other and bound.

use alloc::vec;

use tairix_abi::driver::DmaAccess;

use super::*;
use crate::backend::tests::{backend, CORE};
use crate::gpu_model::Model;
use crate::image::tests::placed_view;
use crate::program::{FragmentSetting, Pixel, PREFETCH_BYTES};

fn own() -> (Model, OwnPrograms) {
    let model = Model::new();
    let own = OwnPrograms::compile(&model, CORE).expect("compiled");
    (model, own)
}

/// Every program is compiled by one worker as the driver starts, and a context
/// is given them laid one after another, the averaging draw's past the moves.
#[test]
fn a_context_is_given_every_program_laid_apart() {
    let (model, own) = own();
    assert_eq!(model.counts().compiles, 1, "one worker");
    assert!(own.moves.bytes() < own.bytes());
    let programs = own.resolve().programs();
    let starts = programs.map(|program| program.word(0).expect("an address").code);
    assert!(u64::from(starts[0]) >= own.moves.bytes());
    assert!(starts.is_sorted_by(|a, b| a < b), "{starts:?}");
    assert!(u64::from(starts[2]) + u64::from(PREFETCH_BYTES) < own.bytes());

    let (domain, _) = model.domain(16 << 20).expect("a domain");
    let bytes = usize::try_from(own.bytes()).expect("small");
    let short = model.carve(&domain, bytes - 512, DmaAccess::Read);
    assert!(own.lay(&short.expect("a carve"), 0x1000).is_err());
    let whole = model.carve(&domain, bytes, DmaAccess::Read);
    let whole = whole.expect("a carve");
    own.lay(&whole, 0x1000).expect("laid");
    for start in starts {
        let mut word = [0; 8];
        whole.read(start as usize, &mut word).expect("read");
        assert_ne!(word, [0; 8], "an instruction at {start:#x}");
    }
}

/// The averaging draw takes nothing of its context but the image it reads: no
/// scratch, push constants or attributes, and it writes no memory.
#[test]
fn the_averaging_draw_reads_its_image_alone() {
    let (_, own) = own();
    let resolve = own.resolve();
    assert_eq!((resolve.scratch_bytes, resolve.push_bytes), (0, 0));
    assert!(!resolve.copies_push && !resolve.bins_dirty && !resolve.draws_dirty);
    assert!(resolve.attributes.is_empty() && !resolve.state.nothing);
    let view = placed_view(100);
    let bound = Resolved(&view);
    for record in &resolve.fragment.records {
        let state = bound.state(record.kind, record.binding, record.element);
        assert!(state.is_some(), "{record:?}");
    }
    assert_eq!(
        bound.view(0, 0).map(|words| words.address),
        Some(view.words.address)
    );
    for (binding, element) in [(1, 0), (0, 1)] {
        assert!(bound.memory(binding, element).is_none());
        assert!(bound.state(RecordKind::Texels, binding, element).is_none());
    }
    assert!(bound.state(RecordKind::Sampler, 0, 0).is_none());
}

/// A pipeline given no fragment stage runs one writing nothing, compiled for
/// what its fragments go through all the same.
#[test]
fn a_pipeline_of_no_fragment_stage_runs_one_writing_nothing() {
    let (backend, _) = backend(16 << 20);
    let shared = &backend.shared;
    let mut sandbox = shared.platform.compile_sandbox();
    for (multisample, alpha_to_coverage) in [(false, false), (true, false), (true, true)] {
        let setting = Setting::Fragment(FragmentSetting {
            targets: [None; 4],
            spare: Pixel::Words(1),
            multisample,
            points: false,
            alpha_to_coverage,
            tests_write: true,
        });
        let made = shared.programs.nothing(&mut sandbox, &setting);
        let (program, slots) = made.expect("compiled");
        assert!(program
            .fragment()
            .is_some_and(|form| form.varyings.is_empty()));
        assert_eq!(slots, vec![], "nothing bound");
        assert_eq!(program.scratch_bytes, 0);
    }
}

/// A refusal for want of memory is told apart: the driver that meets it may
/// yet start again.
#[test]
fn a_program_not_made_for_want_of_memory_is_told_apart() {
    assert_eq!(unmade(Error::OutOfMemory), DriverError::OutOfMemory);
    assert_eq!(unmade(Error::Malformed), DriverError::Unsupported);
    assert_eq!(unmade(Error::Unsupported), DriverError::Unsupported);
}
