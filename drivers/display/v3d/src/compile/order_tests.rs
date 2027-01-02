use alloc::vec;
use alloc::vec::Vec;

use tairix_fuzzseed::Prng;

use super::{order, TOGETHER};
use crate::compile::fixtures::{given, lane, one, plain, temp, uniform};
use crate::compile::mach::{Loc, MInst, Op, Sig};
use crate::compile::regs::spans;
use crate::compile::select::{Kept, TempInfo};
use crate::program::Threads;
use crate::qpu::{AddOp, Cond, Magic, MulOp, Push, Rotation};

fn add(dst: u32, a: u32, b: u32) -> MInst {
    MInst::alu(
        Op::Add(AddOp::FAdd),
        Some(Loc::Temp(dst)),
        Some(temp(a)),
        Some(temp(b)),
    )
}

fn mul(dst: u32, a: u32, b: u32) -> MInst {
    MInst::alu(
        Op::Mul(MulOp::FMul),
        Some(Loc::Temp(dst)),
        Some(temp(a)),
        Some(temp(b)),
    )
}

/// `insts` ordered for `threads`.
fn ordered(insts: &[MInst], temps: &[TempInfo], threads: Threads) -> Vec<MInst> {
    let mut blocks = one(insts.to_vec());
    order(&mut blocks, temps, threads).expect("ordered");
    blocks.remove(0).insts
}

/// The most temporaries of `insts` held at once.
fn held(insts: &[MInst], temps: &[TempInfo]) -> usize {
    let spans = spans(&one(insts.to_vec()), temps).expect("the spans");
    let spans: Vec<_> = spans.into_iter().flatten().collect();
    let at = |at: u32| spans.iter().filter(move |s| s.start < at && s.end >= at);
    (0u32..)
        .take(insts.len())
        .map(|k| at(k).count())
        .max()
        .unwrap_or(0)
}

/// The places `insts` holds what `of` tells in.
fn places(insts: &[MInst], of: impl Fn(&MInst) -> bool) -> Vec<usize> {
    let found = insts.iter().enumerate().filter(|(_, inst)| of(inst));
    found.map(|(at, _)| at).collect()
}

/// Two chains, one of sums and one of products, go side by side.
#[test]
fn what_waits_on_nothing_alike_is_taken_together() {
    let mut insts = vec![lane(0)];
    insts.extend((1..9).map(|t| add(t, t - 1, 0)));
    insts.extend((9..17).map(|t| mul(t, if t == 9 { 0 } else { t - 1 }, 0)));
    insts.extend([given(8, Magic::Tlb), given(16, Magic::Tlb)]);
    let left = ordered(&insts, &plain(17), Threads::Four);
    let sums = places(&left, |inst| inst.op == Op::Add(AddOp::FAdd));
    let products = places(&left, |inst| inst.op == Op::Mul(MulOp::FMul));
    for (sum, product) in sums.into_iter().zip(products) {
        assert_eq!(sum.abs_diff(product), 1, "{left:?}");
    }
}

/// A uniform is read as what reads it is about to run, not as soon as it might be.
#[test]
fn a_uniform_is_read_just_before_it_is_wanted() {
    let mut insts = vec![lane(0)];
    for k in 0..40 {
        insts.extend([uniform(1 + 2 * k, 4 * k), add(2 + 2 * k, 2 * k, 1 + 2 * k)]);
    }
    insts.push(given(80, Magic::Tlb));
    let left = ordered(&insts, &plain(81), Threads::Four);
    for k in 0..40 {
        let named = |t: u32| places(&left, move |inst| inst.dst == Some(Loc::Temp(t)))[0];
        let (loaded, read) = (named(1 + 2 * k), named(2 + 2 * k));
        assert!(loaded < read && read - loaded <= 2, "{loaded} {read}");
    }
}

/// Values enough to fill the registers over and over: the order holds no more than there
/// are, whatever might be begun.
#[test]
fn no_more_is_held_than_there_are_registers() {
    for threads in [Threads::Four, Threads::Two] {
        let most = usize::from(threads.registers());
        let mut insts = vec![lane(0), lane(1)];
        let mut next = 2;
        let mut last = 0;
        for _ in 0..4 * most {
            insts.extend([
                mul(next, 0, 1),
                add(next + 1, next, 0),
                mul(next + 2, next + 1, 1),
                add(next + 3, last, next + 2),
            ]);
            last = next + 3;
            next += 4;
        }
        insts.push(given(last, Magic::Tlb));
        let temps = plain(next as usize);
        let left = ordered(&insts, &temps, threads);
        assert_ne!(left, insts);
        assert!(held(&left, &temps) <= most, "{}", held(&left, &temps));
    }
}

/// What leaves a place and is given to another, and the flags, keep their turns; what lives
/// in accumulators alone is held no more at once.
#[test]
fn what_takes_turns_keeps_them() {
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "what_takes_turns_keeps_them",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    for _ in 0..200 {
        let mut insts = vec![lane(0), lane(1)];
        let mut temps = plain(2);
        let mut short = 0;
        for _ in 0..rng.below(120) + 3 {
            let t = u32::try_from(temps.len()).expect("few");
            let any = |rng: &mut Prng| loop {
                let t = u32::try_from(rng.below(t as usize)).expect("few");
                if !temps_brief(&temps, t) {
                    break t;
                }
            };
            let (a, b) = (any(&mut rng), any(&mut rng));
            let before = insts.len();
            match rng.below(8) {
                0 => insts.push(given(a, Magic::Tmud)),
                1 => insts.push(given(a, Magic::Tlb)),
                2 => {
                    let mut test = add(0, a, b);
                    test.dst = Some(Loc::Magic(Magic::Nop));
                    test.push = Push::Z;
                    insts.push(test);
                }
                3 => {
                    insts.push(mul(t, a, b));
                    let mut some = add(t, b, a);
                    some.cond = Cond::IfA;
                    insts.push(some);
                }
                4 => insts.push(uniform(t, 4 * t)),
                5 => {
                    let rotate = |dst, of| MInst {
                        sig: Sig::Rot(Rotation::new(1).expect("a rotation")),
                        ..MInst::alu(
                            Op::Mul(MulOp::Mov),
                            Some(Loc::Temp(dst)),
                            Some(temp(of)),
                            None,
                        )
                    };
                    let brief = TempInfo {
                        kept: Kept::Rotated,
                        ..TempInfo::default()
                    };
                    insts.extend([add(t, a, b), rotate(t + 1, t), add(t + 2, t + 1, a)]);
                    temps.extend([brief, TempInfo::default(), TempInfo::default()]);
                    short += 1;
                    continue;
                }
                6 => insts.push(add(t, a, b)),
                _ => insts.push(mul(t, a, b)),
            }
            if insts[before..]
                .iter()
                .any(|inst| inst.dst == Some(Loc::Temp(t)))
            {
                temps.push(TempInfo::default());
            }
        }
        // What the TMU was given is waited for before the block ends.
        insts.push(MInst::alu(
            Op::Add(AddOp::TmuWt),
            Some(Loc::Magic(Magic::Nop)),
            None,
            None,
        ));
        let left = ordered(&insts, &temps, Threads::Two);
        in_turn(&insts, &left);
        assert_eq!(briefly_held(&insts, &temps), short.min(1));
        assert_eq!(briefly_held(&left, &temps), short.min(1));
    }
}

/// The most of what lives in accumulators alone that `insts` holds at once.
fn briefly_held(insts: &[MInst], temps: &[TempInfo]) -> usize {
    let (mut held, mut most) = (0usize, 0);
    for (at, inst) in insts.iter().enumerate() {
        let brief = |loc: &Loc| matches!(*loc, Loc::Temp(t) if temps_brief(temps, t));
        let last = |loc: &Loc| {
            !insts[at + 1..]
                .iter()
                .any(|next| next.reads().any(|r| r == *loc))
        };
        held -= inst.reads().filter(|loc| brief(loc) && last(loc)).count();
        held += inst.dst.iter().filter(|loc| brief(loc)).count();
        most = most.max(held);
    }
    most
}

fn temps_brief(temps: &[TempInfo], t: u32) -> bool {
    temps
        .get(t as usize)
        .is_some_and(|temp| temp.kept.briefly())
}

/// `left` holds what `insts` does, each place written and read in the same turns.
fn in_turn(insts: &[MInst], left: &[MInst]) {
    assert_eq!(insts.len(), left.len());
    let names = |insts: &[MInst], of: &dyn Fn(&MInst) -> bool| -> Vec<MInst> {
        insts.iter().filter(|inst| of(inst)).copied().collect()
    };
    let same = |of: &dyn Fn(&MInst) -> bool| assert_eq!(names(insts, of), names(left, of));
    same(&|inst| matches!(inst.dst, Some(Loc::Magic(Magic::Tmud | Magic::Tlb))));
    same(&|inst| inst.writes_flags());
    // What each read sees: the writes of its place before it, and of the flags.
    let temps = insts.iter().filter_map(|inst| match inst.dst {
        Some(Loc::Temp(t)) => Some(t as usize + 1),
        _ => None,
    });
    let temps = temps.max();
    let seen = |insts: &[MInst]| {
        let mut writes = vec![0u32; temps.unwrap_or(0)];
        let mut flags = 0;
        let mut seen: Vec<(MInst, [u32; 4])> = Vec::new();
        for &inst in insts {
            let mut saw = [0; 4];
            let partly = inst.dst.filter(|_| inst.writes_partly());
            for (slot, loc) in saw.iter_mut().zip(inst.reads().chain(partly)) {
                if let Loc::Temp(t) = loc {
                    *slot = writes[t as usize];
                }
            }
            if inst.reads_flags() {
                saw[3] = flags;
            }
            flags += u32::from(inst.writes_flags());
            if let Some(Loc::Temp(t)) = inst.dst {
                writes[t as usize] += 1;
            }
            seen.push((inst, saw));
        }
        seen
    };
    let (before, mut after) = (seen(insts), seen(left));
    for one in before {
        let at = after.iter().position(|other| *other == one);
        after.swap_remove(at.unwrap_or_else(|| panic!("{one:?} sees another")));
    }
}

/// A pixel is read of the tile buffer once all that does without it has gone, and no word of
/// what waits on it goes by for that.
#[test]
fn a_pixel_is_read_once_all_that_does_without_it_has_gone() {
    let apart = 12;
    let pixel = apart + 1;
    let mut insts = vec![
        lane(0),
        MInst::signal(Sig::LdTile(None), Some(Loc::Temp(pixel))),
    ];
    insts.extend((1..=apart).map(|t| add(t, t - 1, 0)));
    insts.extend([
        uniform(pixel + 1, 0),
        mul(pixel + 2, pixel, pixel + 1),
        add(pixel + 3, pixel + 2, apart),
        given(pixel + 3, Magic::Tlb),
        // Read by what comes after the run alone.
        uniform(pixel + 4, 4),
    ]);
    let temps = plain(pixel as usize + 5);
    let left = ordered(&insts, &temps, Threads::Four);
    let read = places(&left, |inst| matches!(inst.sig, Sig::LdTile(_)))[0];
    let last = places(&left, |inst| inst.dst == Some(Loc::Temp(apart)))[0];
    assert!(last < read, "{left:?}");
    in_turn(&insts, &left);
}

/// A run past what is ordered together is ordered in parts, each within itself.
#[test]
fn a_long_run_is_ordered_in_parts() {
    let half = u32::try_from(TOGETHER / 2).expect("few");
    let mut insts = Vec::new();
    for part in 0..3 {
        let first = 2 * half * part;
        insts.extend((first..first + half).map(|t| uniform(t, 4 * t)));
        insts.extend((first..first + half).map(|t| add(t + half, t, t)));
    }
    let temps = plain(3 * TOGETHER);
    let left = ordered(&insts, &temps, Threads::Two);
    assert_ne!(left, insts);
    for part in 0..3 {
        let range = part * TOGETHER..(part + 1) * TOGETHER;
        in_turn(&insts[range.clone()], &left[range]);
    }
}
