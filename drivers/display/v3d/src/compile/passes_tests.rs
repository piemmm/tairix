//! Every pass over machine code held to what the code gives away, over runs made at random.

use alloc::format;
use alloc::vec::Vec;

use tairix_fuzzseed::{start, Prng, FUZZ_SEED_ENV};

use super::fixtures::{gives, one, random, EXEC};
use super::mach::{MBlock, MInst};
use super::select::TempInfo;
use super::{again, copies, dead, flags, halves, order, picks, Refusal};
use crate::program::Threads;
use crate::qpu::Pack;

type Pass = fn(&mut [MBlock], &mut Vec<TempInfo>) -> Result<(), Refusal>;

/// The passes in the order a program to be packed has them.
const PASSES: [(&str, Pass); 10] = [
    ("overwritten", |blocks, temps| {
        dead::drop_overwritten(blocks, temps.len(), (Some(EXEC), false))
    }),
    ("copies", |blocks, temps| {
        copies::forward(blocks, temps, Some(EXEC))
    }),
    ("overwritten last", |blocks, temps| {
        dead::drop_overwritten(blocks, temps.len(), (Some(EXEC), true))
    }),
    ("again", |blocks, temps| again::forward(blocks, temps)),
    ("dead", |blocks, temps| dead::drop_dead(blocks, temps.len())),
    ("flags", |blocks, temps| flags::settle(blocks, temps)),
    ("dead again", |blocks, temps| {
        dead::drop_dead(blocks, temps.len())
    }),
    ("picks", |blocks, temps| picks::settle(blocks, temps)),
    ("halves", |blocks, temps| {
        halves::round_in_place(blocks, temps)
    }),
    ("order", |blocks, temps| {
        order::order(blocks, temps, Threads::Two)
    }),
];

/// `insts`, over `temps`, as `passes` leave it, and over how many it is then.
fn through(insts: &[MInst], temps: &[TempInfo], passes: &[(&str, Pass)]) -> (Vec<MInst>, usize) {
    let mut blocks = one(insts.to_vec());
    let mut temps = temps.to_vec();
    for (name, pass) in passes {
        pass(&mut blocks, &mut temps).unwrap_or_else(|refusal| panic!("{name}: {refusal:?}"));
    }
    (blocks.remove(0).insts, temps.len())
}

/// Whatever is done to a run, it gives away what it did, in the same turns.
#[test]
fn every_pass_leaves_what_a_run_gives_away() {
    let mut rng = Prng::new(start(
        "every_pass_leaves_what_a_run_gives_away",
        FUZZ_SEED_ENV,
    ));
    let (mut long, mut short, mut rounded, mut parted) = (0, 0, 0, 0);
    for _ in 0..400 {
        let steps = 10 + rng.below(150);
        let (insts, temps) = random(&mut rng, steps);
        let given = gives(&insts, temps.len(), Some(EXEC));
        for alone in PASSES {
            let (left, count) = through(&insts, &temps, &[alone]);
            assert_eq!(gives(&left, count, None), given, "{}: {insts:?}", alone.0);
        }
        let (left, count) = through(&insts, &temps, &PASSES);
        assert_eq!(gives(&left, count, None), given, "all: {insts:?}");
        long += insts.len();
        parted += insts
            .iter()
            .filter(|inst| **inst == MInst::activity(EXEC))
            .count();
        short += left.len();
        rounded += left.iter().filter(|inst| inst.pack == Pack::L).count();
    }
    assert!(rounded > 100, "{rounded} halves rounded in place");
    assert!(parted > 500, "lanes told apart {parted} times");
    assert!(short * 4 < long * 3, "{}", format!("{short} of {long}"));
}
