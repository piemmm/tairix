use alloc::vec;
use alloc::vec::Vec;

use super::forward;
use crate::compile::fixtures::{add, imm, lane, one, temp, uniform};
use crate::compile::mach::{Exit, Loc, MBlock, MInst, Op, Sig, Src};
use crate::compile::select::{Kept, TempInfo, Value};
use crate::qpu::{AddOp, BranchCond, Cond, Magic, MsfIgnore, MulOp, Push, Rotation, Unpack};

fn mul(dst: u32, a: Src, b: Src) -> MInst {
    MInst::alu(Op::Mul(MulOp::FMul), Some(Loc::Temp(dst)), Some(a), Some(b))
}

/// `t` given to the tile buffer: what reads it last.
fn given(t: u32) -> MInst {
    let out = Some(Loc::Magic(Magic::Tlb));
    MInst::alu(Op::Mul(MulOp::Mov), out, Some(temp(t)), None)
}

/// What the last instruction of `insts` reads once what is worked out again is read from
/// where it was first.
fn read_last(insts: &[MInst]) -> Option<Src> {
    let mut blocks = one(insts.to_vec());
    forward(&mut blocks, &mut vec![TempInfo::default(); 16]).expect("forwarded");
    blocks[0].insts.last().expect("an instruction").a
}

#[test]
fn work_done_again_is_read_from_where_it_was_done_first() {
    let start = [lane(0), lane(1)];
    let twice = |first: MInst, second: MInst| {
        let mut insts = start.to_vec();
        insts.extend([first, second, given(3)]);
        read_last(&insts)
    };
    let (x, y) = (temp(0), temp(1));
    let sum = |dst, a, b| add(AddOp::FAdd, dst, a, b);
    let difference = |dst, a, b| add(AddOp::FSub, dst, a, b);
    for (first, second) in [
        (sum(2, x, imm(1)), sum(3, x, imm(1))),
        (difference(2, x, imm(1)), difference(3, x, imm(1))),
        // Either way round where that makes nothing else.
        (sum(2, x, imm(1)), sum(3, imm(1), x)),
        (mul(2, x, imm(2)), mul(3, imm(2), x)),
        (add(AddOp::And, 2, x, imm(3)), add(AddOp::And, 3, imm(3), x)),
    ] {
        assert_eq!(twice(first, second), Some(temp(2)), "{first:?} {second:?}");
    }
    let mut low = sum(3, x, imm(1));
    low.unpack[0] = Unpack::L;
    for (first, second) in [
        (difference(2, x, imm(1)), difference(3, imm(1), x)),
        (sum(2, x, imm(1)), sum(3, x, imm(2))),
        (sum(2, x, imm(1)), sum(3, temp(2), imm(1))),
        (sum(2, x, imm(1)), difference(3, x, imm(1))),
        (sum(2, x, imm(1)), mul(3, x, imm(1))),
        (sum(2, x, imm(1)), low),
        (sum(2, x, imm(1)), mul(3, y, y)),
    ] {
        assert_eq!(twice(first, second), Some(temp(3)), "{first:?} {second:?}");
    }
}

/// The greater of two cannot be told of one twice, which the lesser can.
#[test]
fn the_greater_of_two_that_are_one_still_reads_two() {
    for (op, one) in [(AddOp::FMax, false), (AddOp::FMin, true)] {
        let mut blocks = vec![MBlock {
            insts: vec![
                lane(0),
                mul(1, temp(0), temp(0)),
                mul(2, temp(0), temp(0)),
                add(op, 3, temp(1), temp(2)),
                given(3),
            ],
            exit: Some(Exit::End),
        }];
        forward(&mut blocks, &mut [TempInfo::default(); 4]).expect("forwarded");
        let inst = blocks[0].insts[3];
        assert_eq!(inst.a == inst.b, one, "{inst:?}");
    }
}

/// What is worked out of two that are one is one in its turn.
#[test]
fn work_of_what_was_done_again_is_done_again() {
    let insts = [
        lane(0),
        mul(1, temp(0), temp(0)),
        mul(2, temp(0), temp(0)),
        add(AddOp::FAdd, 3, temp(1), imm(1)),
        add(AddOp::FAdd, 4, temp(2), imm(1)),
        given(4),
    ];
    assert_eq!(read_last(&insts), Some(temp(3)));
}

/// A uniform read twice is one value, but is read where it is wanted each time.
#[test]
fn a_uniform_is_one_value_however_often_it_is_read() {
    let of = |second: u32| {
        let insts = [
            lane(0),
            uniform(1, 4),
            mul(2, temp(0), temp(1)),
            uniform(3, second),
            mul(4, temp(0), temp(3)),
            given(4),
        ];
        let mut blocks = vec![MBlock {
            insts: insts.to_vec(),
            exit: Some(Exit::End),
        }];
        forward(&mut blocks, &mut [TempInfo::default(); 8]).expect("forwarded");
        blocks.remove(0).insts
    };
    let same = of(4);
    assert_eq!(same[4].b, Some(temp(3)), "its own read of it");
    assert_eq!(same[5].a, Some(temp(2)));
    assert_eq!(of(8)[5].a, Some(temp(4)));
}

/// A temporary written again holds another value, whole or in some lanes, and in another
/// block whatever reached it there.
#[test]
fn what_is_written_over_is_another_value() {
    let sum = |dst| add(AddOp::FAdd, dst, temp(0), imm(1));
    let mut some = lane(0);
    some.cond = Cond::IfA;
    for (between, read) in [
        (vec![], 2),
        (vec![lane(5)], 2),
        (vec![lane(0)], 3),
        (vec![some], 3),
    ] {
        let mut insts = vec![lane(0), lane(0), sum(2)];
        insts.extend(between);
        insts.extend([sum(3), given(3)]);
        assert_eq!(read_last(&insts), Some(temp(read)), "{insts:?}");
    }
}

/// Nothing that reads or writes the flags, rotates, reaches a peripheral in turn or keeps
/// half of what was there is the same as another alike.
#[test]
fn what_does_more_than_work_something_out_is_done_each_time() {
    let sum = |dst| add(AddOp::Sub, dst, temp(0), temp(1));
    let with = |change: &dyn Fn(&mut MInst)| {
        [2, 3].map(|dst| {
            let mut inst = sum(dst);
            change(&mut inst);
            inst
        })
    };
    let pushing = with(&|inst| inst.push = Push::C);
    let some = with(&|inst| inst.cond = Cond::IfNa);
    let rotated = [2, 3].map(|dst| MInst {
        sig: Sig::Rot(Rotation::new(1).expect("a rotation")),
        ..MInst::alu(
            Op::Mul(MulOp::Mov),
            Some(Loc::Temp(dst)),
            Some(temp(0)),
            None,
        )
    });
    let collected = [2, 3].map(|dst| MInst::signal(Sig::LdTmu, Some(Loc::Temp(dst))));
    let product = [2, 3].map(|dst| {
        let op = Op::Mul(MulOp::UMul24);
        MInst::alu(op, Some(Loc::Temp(dst)), Some(temp(0)), Some(temp(1)))
    });
    for pair in [pushing, some, rotated, collected, product] {
        let insts = [&[lane(0), lane(1)][..], &pair, &[given(3)]].concat();
        assert_eq!(read_last(&insts), Some(temp(3)), "{:?}", pair[0]);
    }
}

/// `insts` in blocks: a choice of one of two, and the join of both.
fn joined(blocks: [Vec<MInst>; 4]) -> Vec<Vec<MInst>> {
    let exits = [
        Exit::Branch {
            cond: BranchCond::AnyA,
            ignore: MsfIgnore::None,
            target: 2,
            otherwise: None,
        },
        Exit::Branch {
            cond: BranchCond::Always,
            ignore: MsfIgnore::None,
            target: 3,
            otherwise: None,
        },
        Exit::Next,
        Exit::End,
    ];
    let mut blocks: Vec<MBlock> = blocks
        .into_iter()
        .zip(exits)
        .map(|(insts, exit)| MBlock {
            insts,
            exit: Some(exit),
        })
        .collect();
    forward(&mut blocks, &mut vec![TempInfo::default(); 16]).expect("forwarded");
    blocks.into_iter().map(|block| block.insts).collect()
}

/// Only what runs first however the program goes stands for what is done after.
#[test]
fn work_done_on_one_way_alone_is_done_again_on_another() {
    let sum = |dst| add(AddOp::FAdd, dst, temp(0), imm(1));
    let product = |dst| mul(dst, temp(0), imm(2));
    let blocks = joined([
        vec![lane(0), sum(1)],
        vec![sum(2), product(3), given(2), given(3)],
        vec![sum(4), product(5), given(4), given(5)],
        vec![sum(6), product(7), given(6), given(7)],
    ]);
    for (block, [of_sum, of_product]) in blocks[1..].iter().zip([[1, 3], [1, 5], [1, 7]]) {
        assert_eq!(block[2].a, Some(temp(of_sum)));
        assert_eq!(block[3].a, Some(temp(of_product)));
    }
}

/// What stands for another is kept as either needs.
#[test]
fn what_stands_for_another_is_kept_as_it_was() {
    let insts = [
        lane(0),
        mul(1, temp(0), temp(0)),
        mul(2, temp(0), temp(0)),
        given(2),
    ];
    let mut blocks = one(insts.to_vec());
    let mut temps = vec![TempInfo::default(); 3];
    temps[2] = TempInfo {
        no_spill: true,
        late: true,
        holds: Value::Half,
        ..TempInfo::default()
    };
    forward(&mut blocks, &mut temps).expect("forwarded");
    assert_eq!(temps[1], temps[2]);
    // What lives in accumulators alone is no other's to read.
    let mut temps = vec![TempInfo::default(); 3];
    temps[1].kept = Kept::Rotated;
    let mut blocks = one(insts.to_vec());
    forward(&mut blocks, &mut temps).expect("forwarded");
    assert_eq!(blocks[0].insts[3].a, Some(temp(2)));
}
