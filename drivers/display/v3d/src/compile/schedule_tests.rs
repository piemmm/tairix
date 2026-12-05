use alloc::vec::Vec;

use super::{schedule_run, Word};
use crate::compile::mach::{Loc, MInst, Op, Src};
use crate::qpu::{AddOp, MulOp, SmallImm};

fn rf(r: u8) -> Loc {
    Loc::Rf(r)
}

fn imm(value: i32) -> Src {
    Src::Imm(SmallImm::of_value(value.cast_unsigned()).expect("a small immediate"))
}

/// The word each of `run`'s instructions was placed in.
fn placed(run: &[MInst], words: &[Word]) -> Vec<usize> {
    run.iter()
        .map(|inst| {
            words
                .iter()
                .position(|word| {
                    word.insts
                        .iter()
                        .any(|w| w.dst == inst.dst && w.a == inst.a && w.b == inst.b)
                })
                .expect("placed")
        })
        .collect()
}

#[test]
fn an_sfu_result_lands_before_anything_reads_or_overwrites_its_register() {
    // A result no one reads, its register reused at once: written one
    // instruction on, the SFU's late write would land over it.
    let sfu = MInst::alu(
        Op::Add(AddOp::Recip),
        Some(rf(3)),
        Some(Src::Loc(rf(1))),
        None,
    );
    let over = MInst::alu(
        Op::Add(AddOp::Add),
        Some(rf(3)),
        Some(Src::Loc(rf(2))),
        Some(imm(1)),
    );
    let read = MInst::alu(
        Op::Add(AddOp::Add),
        Some(rf(4)),
        Some(Src::Loc(rf(3))),
        Some(imm(2)),
    );
    for run in [[sfu, over], [sfu, read]] {
        let words = schedule_run(&run).expect("scheduled");
        let at = placed(&run, &words);
        assert!(at[1] >= at[0] + 2, "{:?} placed at {at:?}", run[1].op);
    }
    // An ordinary write is read or overwritten one instruction on.
    let plain = MInst::alu(
        Op::Add(AddOp::Add),
        Some(rf(3)),
        Some(Src::Loc(rf(1))),
        Some(imm(3)),
    );
    for run in [[plain, over], [plain, read]] {
        let words = schedule_run(&run).expect("scheduled");
        let at = placed(&run, &words);
        assert_eq!(at[1], at[0] + 1, "{:?} placed at {at:?}", run[1].op);
    }
}

#[test]
fn a_read_shares_a_word_with_the_write_after_it_but_never_the_one_before() {
    // Operands are read before the instruction writes, so an overwrite may
    // join its reader; a read may never join the write it reads. Each pair
    // encodes as one word, so the dependence alone decides.
    let read = MInst::alu(
        Op::Add(AddOp::Add),
        Some(rf(4)),
        Some(Src::Loc(Loc::Acc(2))),
        Some(imm(2)),
    );
    let overwrite = MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(Loc::Acc(2)),
        Some(Src::Loc(Loc::Acc(1))),
        None,
    );
    let words = schedule_run(&[read, overwrite]).expect("scheduled");
    assert_eq!(words.len(), 1, "the overwrite joins its reader");
    let write = MInst::alu(
        Op::Add(AddOp::Add),
        Some(Loc::Acc(2)),
        Some(Src::Loc(Loc::Acc(1))),
        Some(imm(1)),
    );
    let reader = MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(rf(6)),
        Some(Src::Loc(Loc::Acc(2))),
        None,
    );
    let words = schedule_run(&[write, reader]).expect("scheduled");
    assert_eq!(words.len(), 2, "a read waits for the write before it");
    // Unrelated, the same two share a word.
    let apart = MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(rf(6)),
        Some(Src::Loc(Loc::Acc(3))),
        None,
    );
    let words = schedule_run(&[write, apart]).expect("scheduled");
    assert_eq!(words.len(), 1, "independent instructions pair");
}
