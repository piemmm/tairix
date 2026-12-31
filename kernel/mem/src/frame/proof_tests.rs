//! No frame is handed out before its section is proven, whoever proves it, and none
//! that has been handed out is written to again.

extern crate std;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::vec::Vec;

use tairix_fuzzseed::Prng;
use tairix_sync::Once;

use super::*;
use crate::bootinfo::{BootMemoryMap, MemoryRegion, RegionKind};
use crate::frame::{MemoryClass, PhysAddr};
use crate::phys::SimPhysMap;
use crate::test_fixture::{PanicsOver, StuckMap};

/// Usable RAM of just over four sections: a part of the first and of the last, and a
/// hole in the third.
const RUNS: [(usize, usize); 2] = [(16, 1040), (1100, 1000)];

/// One past the last of those frames.
const END: usize = 2100;

/// Frames of those [`RUNS`] the metadata of a pool over them takes, off their top.
const METADATA: usize = 9;

/// The usable frames of [`RUNS`] that are left.
fn usable() -> impl Iterator<Item = usize> {
    let [(low, frames), (high, more)] = RUNS;
    (low..low + frames).chain(high..high + more - METADATA)
}

fn map_of(runs: &[(usize, usize)]) -> BootMemoryMap {
    let mut map = BootMemoryMap::new();
    for &(first, frames) in runs {
        map.push(MemoryRegion {
            start: Frame(first).start(),
            length: (frames * PAGE_SIZE) as u64,
            kind: RegionKind::Usable,
        });
    }
    map
}

/// Simulated RAM of [`END`] frames, every one never written.
fn ram(cell: &'static Once<SimPhysMap>) -> &'static SimPhysMap {
    cell.call_once_infallible(|| SimPhysMap::new(PhysAddr::new(0), END * PAGE_SIZE))
        .expect("a fresh cell")
}

fn pool(phys: &'static (dyn PhysMap + Sync)) -> FrameAllocator {
    FrameAllocator::with_dma_reaches_carved(&map_of(&RUNS), &[], phys, &PanicsOver)
        .expect("RAM enough")
}

/// The first word of `frame`: what a proof of it leaves zero.
fn word_of(ram: &SimPhysMap, frame: usize) -> u64 {
    let at = ram.translate(Frame(frame).start(), 8).expect("inside");
    // SAFETY: the simulator's own allocation, `frame`'s holder's alone or nobody's.
    u64::from_ne_bytes(unsafe { at.cast::<[u8; 8]>().read_volatile() })
}

fn write_word(ram: &SimPhysMap, frame: usize, word: u64) {
    let at = ram.translate(Frame(frame).start(), 8).expect("inside");
    // SAFETY: as in `word_of`.
    unsafe { at.cast::<[u8; 8]>().write_volatile(word.to_ne_bytes()) };
}

const NEVER_WRITTEN: u64 = u64::from_ne_bytes([SimPhysMap::STALE; 8]);

/// The sections whose every usable frame has been looked at, and those none of which
/// has: no section is ever anything else.
fn looked_at(ram: &SimPhysMap) -> Vec<usize> {
    let mut sections: Vec<usize> = Vec::new();
    for section in 0..=(END - 1) >> SECTION_ORDER {
        let frames = usable().filter(|frame| frame >> SECTION_ORDER == section);
        let mut words: Vec<u64> = frames.map(|frame| word_of(ram, frame)).collect();
        words.dedup();
        match words[..] {
            [0] => sections.push(section),
            [NEVER_WRITTEN] => {}
            _ => panic!("section {section} was looked at in part: {words:x?}"),
        }
    }
    sections
}

fn free_of(pool: &FrameAllocator) -> usize {
    pool.free_frames()
}

/// A draw proves what it takes from and nothing else, once, and a pool that has just
/// been made has looked at nothing but where its metadata lies.
#[test]
fn a_draw_proves_the_section_it_takes_from() {
    static RAM: Once<SimPhysMap> = Once::new();
    let ram = ram(&RAM);
    let pool = pool(ram);
    assert_eq!(looked_at(ram), []);
    assert_eq!(free_of(&pool), usable().count());

    let ceiling = Frame(600).start();
    let low = pool
        .alloc_order_under(MemoryClass::Dma, 0, Some(ceiling))
        .expect("one is free");
    let section = low.frame.0 >> SECTION_ORDER;
    assert_eq!(looked_at(ram), [section]);

    write_word(ram, low.frame.0 + 1, 7);
    let again = pool
        .alloc_order_under(MemoryClass::Dma, 3, Some(ceiling))
        .expect("eight are free");
    assert_eq!(again.frame.0 >> SECTION_ORDER, section);
    assert_eq!(word_of(ram, low.frame.0 + 1), 7, "looked at no more");
}

/// A block of several sections has each of them proven.
#[test]
fn a_draw_across_sections_proves_each() {
    static RAM: Once<SimPhysMap> = Once::new();
    let ram = ram(&RAM);
    let map = map_of(&[(1024, END - 1024)]);
    let pool =
        FrameAllocator::with_dma_reaches_carved(&map, &[], ram, &PanicsOver).expect("RAM enough");
    let frames = SECTION_FRAMES + 1;
    let first = pool.alloc_run(MemoryClass::Kernel, frames);
    assert_eq!(first, Ok(Frame(1024)), "a block of two sections");
    for frame in 1024..2048 {
        assert_eq!(word_of(ram, frame), 0, "{frame}");
    }
    assert_eq!(word_of(ram, 2048), NEVER_WRITTEN);
}

/// Idle CPUs prove what is left, whole sections and parts of them, the highest first;
/// what is free counts as free all the while; and that all of it is proven is said
/// once.
#[test]
fn what_is_left_is_proven_a_section_at_a_time_and_said_once() {
    static RAM: Once<SimPhysMap> = Once::new();
    let ram = ram(&RAM);
    let pool = pool(ram);
    let free = free_of(&pool);
    let mut proven = Vec::new();
    while proven.len() < 5 {
        assert_eq!(pool.prove_next(), Proving::Proved);
        assert_eq!(free_of(&pool), free);
        let next = looked_at(ram).into_iter().find(|at| !proven.contains(at));
        proven.push(next.expect("another was looked at"));
    }
    assert_eq!(proven, [4, 3, 2, 1, 0]);
    let all = RamProof {
        proven: ((usable().count() + METADATA) * PAGE_SIZE) as u64,
        unreachable: 0,
    };
    assert_eq!(pool.prove_next(), Proving::Done(all));
    assert_eq!(pool.prove_next(), Proving::Nothing);

    let mut runs = Vec::new();
    pool.for_each_free_region(|base, len| runs.push((base.as_u64(), len)));
    let [(low, frames), (high, more)] = RUNS.map(|(first, frames)| (Frame(first).start(), frames));
    let bytes = |frames: usize| (frames * PAGE_SIZE) as u64;
    assert_eq!(
        runs,
        [
            (low.as_u64(), bytes(frames)),
            (high.as_u64(), bytes(more - METADATA))
        ]
    );
}

/// The last section proven by a draw is reported all the same, to the next idle CPU.
#[test]
fn ram_proven_by_draws_alone_is_reported_too() {
    static RAM: Once<SimPhysMap> = Once::new();
    let pool = pool(ram(&RAM));
    while pool.alloc(MemoryClass::Kernel).is_ok() {}
    assert!(matches!(pool.prove_next(), Proving::Done(_)));
}

/// RAM the direct map does not reach is left as it is and counted, never taken for
/// proven; and frame zero, which no pool enrols, is nobody's to look at.
#[test]
fn ram_out_of_reach_is_counted_and_not_called_proven() {
    static RAM: Once<SimPhysMap> = Once::new();
    let ram = ram(&RAM);
    let beyond = 4096;
    let map = map_of(&[(0, 1024), (beyond, 700)]);
    let pool =
        FrameAllocator::with_dma_reaches_carved(&map, &[], ram, &PanicsOver).expect("RAM enough");
    let proof = loop {
        match pool.prove_next() {
            Proving::Proved => {}
            Proving::Done(proof) => break proof,
            Proving::Nothing => panic!("it says when it is done"),
        }
    };
    let bytes = |frames: usize| (frames * PAGE_SIZE) as u64;
    assert_eq!((proof.proven, proof.unreachable), (bytes(1023), bytes(700)));
    assert_eq!(word_of(ram, 0), NEVER_WRITTEN);
}

/// A section out to be proven still counts as free. A draw that finds no memory
/// meanwhile waits for it rather than be refused, and none goes out for as long.
#[test]
fn a_draw_waits_for_memory_that_is_out_to_be_proven() {
    static RAM: Once<SimPhysMap> = Once::new();
    let pool = pool(ram(&RAM));
    let whole = || pool.alloc_order(MemoryClass::Kernel, SECTION_ORDER);
    let next = pool.inner.lock().next_to_prove();
    let Next::Answered(Proving::Proved) = next else {
        panic!("the highest section is not whole");
    };
    let before = pool.snapshot();
    let Next::Out(start, ..) = pool.inner.lock().next_to_prove() else {
        panic!("the one below it is");
    };
    assert_eq!(pool.snapshot(), before);
    let others: Vec<Frame> = core::iter::from_fn(|| {
        let more = pool
            .inner
            .lock()
            .alloc_order(MemoryClass::Kernel, SECTION_ORDER);
        more.ok().map(Frame)
    })
    .collect();
    assert!(others.iter().all(|frame| frame.0 != start));
    // Nor does a search by address, which looks at the bitmap, come upon it.
    let ceiling = start + SECTION_FRAMES;
    let below = pool
        .inner
        .lock()
        .alloc_order_under(MemoryClass::Kernel, SECTION_ORDER, ceiling);
    assert_eq!(below, Err(AllocError::OutOfMemory));
    std::thread::scope(|scope| {
        let waiter = scope.spawn(whole);
        let waits = || {
            let state = pool.inner.lock();
            state.unproven.as_ref().map(|unproven| unproven.waiting)
        };
        while waits() != Some(1) {
            std::thread::yield_now();
        }
        assert_eq!(pool.prove_next(), Proving::Nothing, "none goes out for it");
        pool.inner.lock().put_back(start, true).expect("it was out");
        assert_eq!(waiter.join().expect("no panic"), Ok(Frame(start)));
        assert_eq!(waits(), Some(0));
    });
    assert_eq!(whole(), Err(AllocError::OutOfMemory));
}

/// Memory that does not hold what it is given stops the machine, and is named, whether
/// a pool's own metadata would have lain there, a draw takes it or an idle CPU looks.
#[test]
fn faulty_memory_ends_the_machine_whoever_meets_it() {
    static STUCK: [Once<StuckMap>; 3] = [const { Once::new() }; 3];
    let at = [END - 2, 1500, 700].map(|frame| Frame(frame).start());
    let [metadata, drawn, idle] = [0, 1, 2].map(|which| {
        STUCK[which]
            .call_once_infallible(|| StuckMap {
                sim: SimPhysMap::new(PhysAddr::new(0), END * PAGE_SIZE),
                at: at[which],
                bit: 5,
            })
            .expect("a fresh cell")
    });
    let named = |ended: std::thread::Result<()>| {
        let why = ended.expect_err("the machine is stopped");
        why.downcast_ref::<std::string::String>().cloned()
    };
    let over = |at: PhysAddr| Some(std::format!("{at:?}"));

    let made = catch_unwind(|| drop(pool(metadata)));
    assert_eq!(named(made), over(at[0]));

    let by_draws = pool(drawn);
    let drew = catch_unwind(AssertUnwindSafe(|| {
        while by_draws.alloc(MemoryClass::Kernel).is_ok() {}
    }));
    assert_eq!(named(drew), over(at[1]));

    let by_idling = pool(idle);
    let idled = catch_unwind(AssertUnwindSafe(|| {
        while by_idling.prove_next() == Proving::Proved {}
    }));
    assert_eq!(named(idled), over(at[2]));
}

/// While CPUs draw and free whatever they like and others prove what is left, every
/// frame drawn has been proven, nobody's memory is written by a proof, and what is
/// free and what is drawn always make up the whole.
#[test]
fn memory_in_use_is_never_looked_at_again() {
    static RAM: Once<SimPhysMap> = Once::new();
    let (seeds, steps) = if cfg!(miri) { (1, 60) } else { (24, 600) };
    let ram = ram(&RAM);
    for seed in 0..seeds {
        usable().for_each(|frame| write_word(ram, frame, NEVER_WRITTEN));
        let pool = pool(ram);
        std::thread::scope(|scope| {
            for holder in 1..=2u64 {
                let pool = &pool;
                scope.spawn(move || holds_what_it_draws(pool, ram, holder, seed, steps));
            }
            for _ in 0..2 {
                let pool = &pool;
                scope.spawn(move || while pool.prove_next() != Proving::Nothing {});
            }
        });
        while pool.prove_next() != Proving::Nothing {}
        assert_eq!(free_of(&pool), usable().count());
    }
}

/// Draw and free at random, keeping a mark in each frame held.
fn holds_what_it_draws(
    pool: &FrameAllocator,
    ram: &SimPhysMap,
    holder: u64,
    seed: u64,
    steps: usize,
) {
    let mut random = Prng::new(seed << 8 | holder);
    let mark = |frame: usize| holder << 32 | frame as u64;
    let mut held: Vec<(Frame, usize)> = Vec::new();
    for _ in 0..steps {
        let more = held.len() < 8 && !random.next_u64().is_multiple_of(3);
        if more {
            let most = if random.next_u64().is_multiple_of(4) {
                700
            } else {
                12
            };
            let frames = 1 + usize::try_from(random.next_u64() % most).expect("small");
            let Ok(first) = pool.alloc_run(MemoryClass::Kernel, frames) else {
                continue;
            };
            for frame in first.0..first.0 + frames {
                assert_ne!(word_of(ram, frame), NEVER_WRITTEN, "drawn unproven");
                write_word(ram, frame, mark(frame));
            }
            held.push((first, frames));
        } else if !held.is_empty() {
            let at = usize::try_from(random.next_u64()).unwrap_or(0) % held.len();
            let (first, frames) = held.swap_remove(at);
            for frame in first.0..first.0 + frames {
                assert_eq!(word_of(ram, frame), mark(frame), "somebody wrote to it");
            }
            pool.free_run(first, frames).expect("its own");
        }
    }
    for (first, frames) in held {
        pool.free_run(first, frames).expect("its own");
    }
}
