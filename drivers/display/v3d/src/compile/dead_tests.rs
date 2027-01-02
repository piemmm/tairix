use alloc::vec;
use alloc::vec::Vec;

use super::{drop_dead, drop_overwritten, MAX_LIVE_BITS, MAX_LIVE_STEPS};
use crate::compile::mach::{Exit, Loc, MBlock, MInst, Op, Sig, Src};
use crate::program::Uniform;
use crate::qpu::{AddOp, BranchCond, Cond, Magic, MsfIgnore, MulOp, Push, Rotation, Update};

fn temp(t: u32) -> Loc {
    Loc::Temp(t)
}

fn add(op: AddOp, dst: u32, a: u32, b: u32) -> MInst {
    MInst::alu(
        Op::Add(op),
        Some(temp(dst)),
        Some(Src::Loc(temp(a))),
        Some(Src::Loc(temp(b))),
    )
}

fn mul(op: MulOp, dst: Loc, a: u32, b: u32) -> MInst {
    MInst::alu(
        Op::Mul(op),
        Some(dst),
        Some(Src::Loc(temp(a))),
        Some(Src::Loc(temp(b))),
    )
}

fn mov(dst: Loc, src: u32) -> MInst {
    MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(dst),
        Some(Src::Loc(temp(src))),
        None,
    )
}

fn load(dst: u32) -> MInst {
    MInst::signal(Sig::LdUnif(Uniform::Push(4 * dst)), Some(temp(dst)))
}

/// Temporary `src` stored through the TMU: an effect.
fn stored(src: u32) -> MInst {
    mov(Loc::Magic(Magic::Tmud), src)
}

/// Whether `a` compares with `b`, left in flag A.
fn compared(a: u32, b: u32) -> MInst {
    let mut inst = add(AddOp::Sub, 0, a, b);
    inst.dst = Some(Loc::Magic(Magic::Nop));
    inst.push = Push::C;
    inst
}

fn kept_if(mut inst: MInst, cond: Cond) -> MInst {
    inst.cond = cond;
    inst
}

/// What is left of blocks of `insts` ending as `exits` say.
fn left(blocks: &[(&[MInst], Exit)]) -> Vec<Vec<MInst>> {
    let mut blocks: Vec<MBlock> = blocks
        .iter()
        .map(|&(insts, exit)| MBlock {
            insts: insts.to_vec(),
            exit: Some(exit),
        })
        .collect();
    drop_dead(&mut blocks, 16).expect("dropped");
    blocks.into_iter().map(|block| block.insts).collect()
}

fn left_of(insts: &[MInst]) -> Vec<MInst> {
    left(&[(insts, Exit::End)]).concat()
}

#[test]
fn a_value_nothing_reads_goes_with_what_only_it_read() {
    let insts = [
        load(0),
        load(1),
        load(2),
        add(AddOp::FAdd, 3, 0, 1),
        add(AddOp::FAdd, 4, 1, 2),
        add(AddOp::FMax, 5, 4, 4),
        stored(3),
    ];
    assert_eq!(left_of(&insts), [insts[0], insts[1], insts[3], insts[6]]);
}

/// A flag goes with the last instruction reading it, one combined with
/// another staying as long as it is.
#[test]
fn a_flag_lives_as_long_as_what_reads_it() {
    let narrowed = {
        let mut inst = compared(1, 2);
        inst.push = Push::None;
        inst.update = Update::AndZ;
        inst
    };
    let insts = [
        load(0),
        load(1),
        load(2),
        compared(0, 1),
        mov(temp(3), 0),
        kept_if(mov(temp(3), 1), Cond::IfA),
        compared(0, 2),
        narrowed,
        mov(temp(4), 0),
        kept_if(mov(temp(4), 2), Cond::IfA),
        stored(4),
        compared(2, 2),
    ];
    // The first choice's value is read by nothing; the last flag may be read
    // past the block.
    assert_eq!(
        left_of(&insts),
        [&insts[..3], &insts[6..]].concat(),
        "the second choice alone"
    );
}

#[test]
fn a_product_s_cross_terms_go_with_it() {
    let insts = [
        load(0),
        load(1),
        mul(MulOp::MultOp, Loc::Magic(Magic::Nop), 0, 1),
        mul(MulOp::UMul24, temp(2), 0, 1),
        mul(MulOp::MultOp, Loc::Magic(Magic::Nop), 1, 1),
        mul(MulOp::UMul24, temp(3), 1, 1),
        stored(3),
    ];
    assert_eq!(
        left_of(&insts),
        [insts[1], insts[4], insts[5], insts[6]],
        "each with its own multop"
    );
}

/// A value only a loop carries round to itself is no more live for it.
#[test]
fn a_loop_keeps_no_value_only_it_reads() {
    let round = [
        add(AddOp::Add, 1, 1, 2),
        add(AddOp::FAdd, 0, 0, 0),
        compared(1, 2),
    ];
    let blocks = left(&[
        (&[load(0), load(1), load(2)], Exit::Next),
        (
            &round,
            Exit::Branch {
                cond: BranchCond::AnyA,
                ignore: MsfIgnore::Lane,
                target: 1,
                otherwise: None,
            },
        ),
        (&[], Exit::End),
    ]);
    assert_eq!(blocks[0], [load(1), load(2)]);
    assert_eq!(blocks[1], [round[0], round[2]], "its count and its choice");
}

#[test]
fn an_effect_stays_whatever_reads_its_answer() {
    let mut coverage = add(AddOp::SetMsf, 0, 0, 0);
    coverage.dst = Some(Loc::Magic(Magic::Nop));
    coverage.b = None;
    let insts = [
        load(0),
        stored(0),
        mov(Loc::Magic(Magic::Tmua), 0),
        MInst::signal(Sig::Thrsw, None),
        MInst::signal(Sig::LdTmu, Some(temp(1))),
        MInst::alu(
            Op::Add(AddOp::TmuWt),
            Some(Loc::Magic(Magic::Nop)),
            None,
            None,
        ),
        coverage,
    ];
    assert_eq!(left_of(&insts), insts);
}

/// What is left of blocks of `insts` ending as `exits` say once their
/// overwritten writes are dropped.
fn overwritten(blocks: &[(&[MInst], Exit)]) -> Vec<Vec<MInst>> {
    let mut blocks: Vec<MBlock> = blocks
        .iter()
        .map(|&(insts, exit)| MBlock {
            insts: insts.to_vec(),
            exit: Some(exit),
        })
        .collect();
    let insts = blocks.iter().flat_map(|block| &block.insts);
    let named = insts.flat_map(|inst| inst.dst.into_iter().chain(inst.reads()));
    let temps = named.filter_map(Loc::temp).max().map_or(0, |t| t + 1);
    drop_overwritten(&mut blocks, temps as usize, (None, true)).expect("dropped");
    blocks.into_iter().map(|block| block.insts).collect()
}

fn to(cond: BranchCond, target: u32, otherwise: Option<u32>) -> Exit {
    Exit::Branch {
        cond,
        ignore: MsfIgnore::Lane,
        target,
        otherwise,
    }
}

#[test]
fn a_write_another_is_always_made_over_goes() {
    let insts = [
        load(0),
        load(1),
        mov(temp(2), 0),
        mov(temp(2), 1),
        stored(2),
        mov(temp(2), 0),
        kept_if(mov(temp(2), 1), Cond::IfA),
        stored(2),
        mov(temp(2), 0),
        load(2),
    ];
    // A write some lanes make reads what the rest keep; what is written last
    // is read by nothing.
    assert_eq!(
        overwritten(&[(&insts, Exit::End)]),
        [[&insts[..2], &insts[3..8]].concat()]
    );
}

/// What the running lanes are given goes where they are given another while they run and
/// nothing reads it until then; and what tells which those are only once nothing more goes
/// by it.
#[test]
fn what_running_lanes_are_given_again_before_it_is_read_goes() {
    const EXEC: u32 = 3;
    let given = |t: u32| kept_if(mov(temp(2), t), Cond::IfA);
    let stays = [
        load(0),
        load(1),
        mov(temp(2), 0),
        mov(temp(EXEC), 0),
        MInst::activity(EXEC),
        given(1),
        stored(2),
        given(0),
        kept_if(mov(temp(EXEC), 1), Cond::IfA),
        MInst::activity(EXEC),
        given(1),
        stored(2),
    ];
    let dropped = |insts: &[MInst], last: bool| {
        let mut blocks = [MBlock {
            insts: insts.to_vec(),
            exit: Some(Exit::End),
        }];
        drop_overwritten(&mut blocks, 16, (Some(EXEC), last)).expect("dropped");
        blocks[0].insts.clone()
    };
    assert_eq!(dropped(&stays, true), stays);
    let twice = [&stays[..5], &[given(0)], &stays[5..]].concat();
    assert_eq!(dropped(&twice, true), stays);
    let told = [&stays[..], &[mov(temp(EXEC), 0)]].concat();
    assert_eq!(dropped(&told, false), told);
    assert_eq!(dropped(&told, true), stays);
    // Nor is what a block gives them given again by the one before, whose last it is.
    let end = [stored(2), mov(temp(EXEC), 1)];
    let parts = [&stays[..3], &stays[3..6], &[given(0)], &end];
    let mut blocks = parts.map(|insts| MBlock {
        insts: insts.to_vec(),
        exit: Some(Exit::Next),
    });
    blocks[3].exit = Some(Exit::End);
    drop_overwritten(&mut blocks, 16, (Some(EXEC), false)).expect("dropped");
    assert_eq!(blocks[2].insts, [given(0)]);
}

/// A value first given where a construct starts goes where every way through
/// it gives another, and stays where one does not.
#[test]
fn a_first_value_stays_only_for_the_way_that_reads_it() {
    let first = [load(0), load(1), mov(temp(2), 0), compared(0, 1)];
    let given = [mov(temp(2), 1)];
    let read = [stored(2)];
    let whole = |second: &[MInst]| {
        overwritten(&[
            (&first, to(BranchCond::AnyA, 2, None)),
            (&given, to(BranchCond::Always, 3, None)),
            (second, Exit::Next),
            (&read, Exit::End),
        ])
    };
    let kept = whole(&[]);
    assert_eq!(kept[0], first);
    let gone = whole(&[mov(temp(2), 0)]);
    assert_eq!(gone[0], [first[0], first[1], first[3]]);
    assert_eq!(gone[1], given);
}

/// What a loop reads before it writes it again is live round it.
#[test]
fn a_loop_s_value_is_read_by_its_next_round() {
    let entry = [load(0), load(1), mov(temp(2), 0)];
    let round = [add(AddOp::Add, 3, 2, 1), mov(temp(2), 3), compared(3, 1)];
    let blocks = overwritten(&[
        (&entry, Exit::Next),
        (&round, to(BranchCond::AnyA, 1, None)),
        (&[], Exit::End),
    ]);
    assert_eq!(blocks[0], entry);
    assert_eq!(blocks[1], round);
}

/// Loops within loops have what is live gone over once for each: past the steps that may
/// take every write is kept, and short of them what is written over goes.
#[test]
fn what_is_live_is_told_in_bounded_steps() {
    const DEPTH: u32 = 1000;
    const BLOCKS: u32 = 2 * DEPTH + 2;
    let nested = |temps: u32| -> Vec<Vec<MInst>> {
        let given: Vec<MInst> = (0..temps).flat_map(|t| [load(t), load(t)]).collect();
        let read = [stored(0)];
        let mut blocks: Vec<(&[MInst], Exit)> = vec![(&given, Exit::Next)];
        for level in 0..DEPTH {
            // Out to the latch of the loop round it, or from the outermost to the end.
            let out = BLOCKS - 1 - level;
            let insts: &[MInst] = if level == 0 { &read } else { &[] };
            blocks.push((insts, to(BranchCond::AnyA, out, None)));
        }
        for level in (0..DEPTH).rev() {
            blocks.push((&[], to(BranchCond::Always, 1 + level, None)));
        }
        blocks.push((&[], Exit::End));
        overwritten(&blocks)
    };
    assert_eq!(nested(64)[0], [load(0)]);
    let round = u32::try_from(MAX_LIVE_STEPS).expect("steps") / DEPTH;
    let temps = 64 * (round / BLOCKS + 1);
    assert!((temps * BLOCKS) as usize <= MAX_LIVE_BITS);
    assert_eq!(nested(temps)[0].len(), 2 * temps as usize);
}

/// A write that does more than write keeps doing it.
#[test]
fn an_overwritten_write_with_an_effect_stays() {
    let word = MInst::signal(Sig::LdTmu, Some(temp(2)));
    let mut flagged = mov(temp(2), 0);
    flagged.push = Push::Z;
    let insts = [load(0), word, flagged, mov(temp(2), 0), stored(2)];
    assert_eq!(overwritten(&[(&insts, Exit::End)]), [insts]);
}

/// A rotation nothing reads goes with what it alone read, and the first lane of
/// a flag with the flag.
#[test]
fn what_crosses_the_lanes_for_nothing_is_dropped() {
    let turned = |dst, src| {
        let mut inst = mov(temp(dst), src);
        inst.sig = Sig::Rot(Rotation::up(1).expect("a lane"));
        inst
    };
    let first = |dst| MInst::alu(Op::Add(AddOp::FlaFirst), Some(temp(dst)), None, None);
    let pushed = compared(1, 2);
    let insts = [
        load(0),
        load(1),
        load(2),
        turned(3, 0),
        turned(4, 1),
        pushed,
        first(5),
        add(AddOp::Add, 6, 4, 5),
        stored(6),
    ];
    assert_eq!(left_of(&insts), [&insts[1..3], &insts[4..]].concat());
    let flagless = [
        load(1),
        load(2),
        pushed,
        first(5),
        compared(1, 1),
        stored(1),
    ];
    let left = left_of(&flagless);
    assert!(
        !left.contains(&first(5)) && !left.contains(&pushed),
        "{left:?}"
    );
}
