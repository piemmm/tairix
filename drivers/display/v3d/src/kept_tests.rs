//! The sizes memory is kept in: how a need is rounded, what meeting one grows,
//! and what of a binner's room is worth keeping; and what a pass's index lists
//! hold. That it is all kept, cut and given back is the engine's passes' tests.

use alloc::vec;

use super::*;
use crate::engine::tests::rig_with;
use crate::gpu_model::{Knobs, Model};

/// A need is met by at most a quarter more than it, in whole pages, one size
/// serving every need up to it.
#[test]
fn a_need_is_rounded_to_a_quarter_of_its_power_of_two() {
    for (need, kept) in [
        (1, PAGE),
        (PAGE, PAGE),
        (PAGE + 1, 2 * PAGE),
        (16 * PAGE, 16 * PAGE),
        (16 * PAGE + 1, 20 * PAGE),
        (31 * PAGE, 32 * PAGE),
        (u64::MAX, u64::MAX),
    ] {
        assert_eq!(rounded(need), kept, "{need:#x}");
    }
    for need in (1..400).map(|at| at * 1000) {
        let kept = rounded(need);
        assert!(kept >= need && kept.is_multiple_of(PAGE), "{need}");
        assert!(kept - need < (need / 4).max(PAGE), "{need}: {kept}");
        assert_eq!(rounded(kept), kept, "{need}: a size of its own");
    }
}

/// What is kept grows by a need past it alone, each kind apart.
#[test]
fn meeting_a_need_grows_only_the_kind_short_of_it() {
    let kept = Kept::<Model>::default();
    let needs = |read, tile| Needs { read, tile };
    assert_eq!(kept.growth(needs(0, 0)), 0, "a job of no pass");
    assert_eq!(kept.growth(needs(1, 5 * PAGE)), 6 * PAGE);
    kept.keep(needs(PAGE, 5 * PAGE));
    assert_eq!(kept.growth(needs(PAGE, 5 * PAGE)), 0);
    assert_eq!(kept.growth(needs(PAGE + 1, 1)), PAGE);
    assert_eq!(kept.growth(needs(1, 6 * PAGE)), PAGE);
    assert_eq!(kept.growth(needs(u64::MAX, u64::MAX)), u64::MAX);
}

/// Memory the binner left unused is not counted as taken.
#[test]
fn what_a_binning_leaves_is_not_what_its_pass_needed() {
    let kept = Kept::<Model>::default();
    kept.keep(Needs {
        read: PAGE,
        tile: 8 * PAGE,
    });
    let needed = || kept.held.lock().needed.tile;
    let page = u32::try_from(PAGE).expect("a page");
    kept.binned(6 * page);
    assert_eq!(needed(), 2 * PAGE);
    kept.binned(7 * page);
    assert_eq!(needed(), 2 * PAGE, "the most of any pass");
    kept.binned(u32::MAX);
    assert_eq!(needed(), 2 * PAGE);
}

/// What a binner asked for past what is kept is kept as far as four times what
/// passes have needed, and what is kept already is never cut for it.
#[test]
fn what_a_binner_was_given_is_kept_as_far_as_passes_needed_it() {
    let model = Model::new();
    let (domain, _) = model.domain(64 << 20).expect("a domain");
    let kept = Kept::<Model>::default();
    let needs = Needs {
        read: PAGE,
        tile: 2 * PAGE,
    };
    let mut held = kept.held.lock();
    held.needed.tile = 9 * PAGE;
    let worth = |held: &Carved<Model>| held.worth(needs, held.with_more(needs));
    assert_eq!(worth(&held), needs, "nothing asked for");
    let more = 5 * PAGE_SIZE;
    let more = model.carve(&domain, more, DmaAccess::ReadWrite);
    held.more.push(more.expect("a carve"));
    for (needed, tile) in [(9, 7), (2, 7), (1, 4), (0, 2)] {
        held.needed.tile = needed * PAGE;
        let tile = tile * PAGE;
        assert_eq!(worth(&held), Needs { tile, ..needs }, "{needed} needed");
    }
}

/// An index list is the indices it is given and then noughts, starting on a
/// word however the one before it ended, in the last block where that has room
/// and else in one as large as all before it. It is copied no further once its
/// context is lost, and holds none past its memory.
#[test]
fn an_index_list_is_its_indices_and_then_noughts() {
    let rig = rig_with(Knobs::default());
    let context = rig.context();
    let job = rig.job(&context);
    let own = job.context().own().expect("held");
    let within = (&rig.model, &own.domain);
    let memory = rig.model.carve(&own.domain, 2 * PAGE_SIZE, DmaAccess::Read);
    let memory = memory.expect("memory");
    let bytes: Vec<u8> = (1..=251).cycle().take(memory.len()).collect();
    memory.write(0, &bytes).expect("written");
    let needs = Needs { read: 1, tile: 1 };
    let mut fitted = own.kept.fit(within, &job, needs).expect("fitted");
    let list = |held: Range<u64>, size| IndexList {
        memory: &memory,
        held,
        size,
    };
    // Where each lies: its block, and how far into it.
    for (held, size, block, at) in [
        (2..8, 10, 0, 0),
        (4..12, 12, 0, 12),
        (9..9, 6, 0, 24),
        (6..4998, 5010, 1, 0),
        (0..3000, 3000, 1, 5012),
        (0..8192, 8192, 2, 0),
    ] {
        let (_, mut lists) = fitted.read(within, &job).expect("read");
        let made = lists.make(&list(held.clone(), size)).expect("made");
        let block = &fitted.0.lists[block];
        assert_eq!(made, block.address() + at, "{held:?}");
        let mut left = vec![0xff; size as usize];
        block.read(at as usize, &mut left).expect("within");
        let held =
            usize::try_from(held.start).expect("small")..usize::try_from(held.end).expect("small");
        let (indices, noughts) = left.split_at(held.len());
        assert!(indices == &bytes[held.clone()], "{held:?}");
        assert!(noughts.iter().all(|&byte| byte == 0), "{held:?}");
    }
    let blocks: Vec<usize> = fitted.0.lists.iter().map(Carve::len).collect();
    let pages = |pages: usize| pages * PAGE_SIZE;
    assert_eq!(blocks, [pages(1), pages(2), pages(3)]);
    let (_, mut lists) = fitted.read(within, &job).expect("read");
    assert_eq!(lists.make(&list(8000..8200, 200)), Err(Loss::Fault));
    job.context().lost.store(true, Ordering::Release);
    assert_eq!(lists.make(&list(0..4, 8)), Err(Loss::Overran));
    drop(fitted);
    job.finish(Err(Loss::Overran));
}
