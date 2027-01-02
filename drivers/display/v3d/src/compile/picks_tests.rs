use alloc::vec;
use alloc::vec::Vec;

use super::settle;
use crate::compile::fixtures::{
    add, given, gives, imm, lane, mov, nought, one, plain, temp, uniform, when,
};
use crate::compile::mach::{Exit, Loc, MBlock, MInst, Src};
use crate::compile::select::{Kept, TempInfo};
use crate::qpu::{AddOp, Cond, Magic};

/// `insts` settled, and what became of `temps`.
fn settled(insts: &[MInst], mut temps: Vec<TempInfo>) -> (Vec<MInst>, Vec<TempInfo>) {
    let mut blocks = one(insts.to_vec());
    settle(&mut blocks, &mut temps).expect("settled");
    (blocks.remove(0).insts, temps)
}

/// Temporary 2 made of 0 and 1, and a choice of `over` where a flag is set and of
/// `otherwise` where it is clear, into temporary 3.
fn run(otherwise: Src, over: Src) -> Vec<MInst> {
    vec![
        lane(0),
        uniform(1, 0),
        add(AddOp::Sub, 2, temp(0), temp(1)),
        nought(0),
        mov(3, otherwise),
        when(Cond::IfA, mov(3, over)),
        given(3, Magic::Tlb),
    ]
}

/// What the choice alone reads is made where it goes, and the other copied over it: as the
/// flag says where that is what is chosen where it is clear, and the other way round where it
/// is the one chosen where it is set.
#[test]
fn a_choice_is_made_where_one_of_its_two_is() {
    for (insts, cond) in [
        (run(temp(2), temp(1)), Cond::IfA),
        (run(temp(1), temp(2)), Cond::IfNa),
        (run(imm(5), temp(2)), Cond::IfNa),
    ] {
        let sides = [insts[4].a, insts[5].a].into_iter().flatten();
        let other = sides.rev().find(|&src| src != temp(2)).expect("another");
        let (left, _) = settled(&insts, plain(4));
        let expected = [
            lane(0),
            uniform(1, 0),
            add(AddOp::Sub, 3, temp(0), temp(1)),
            nought(0),
            when(cond, mov(3, other)),
            given(3, Magic::Tlb),
        ];
        assert_eq!(left, expected);
        assert_eq!(gives(&left, 4, None), gives(&insts, 4, None));
    }
}

/// Neither is made elsewhere where something more reads each, or neither is made.
#[test]
fn a_choice_between_what_is_read_again_copies_both() {
    let mut read = run(temp(2), temp(1));
    read.push(given(2, Magic::Tlb));
    assert_eq!(settled(&read, plain(4)).0, read);
    let made = run(imm(1), imm(5));
    assert_eq!(settled(&made, plain(4)).0, made);
}

/// A place read after its choice's half is made and before the choice holds something else
/// until then; one written a third time is no choice's alone; and one written to by halves is
/// not written whole.
#[test]
fn a_choice_s_place_is_free_from_where_its_half_is_made() {
    let base = run(temp(2), temp(1));
    let mut read = base.clone();
    read.insert(3, given(3, Magic::Tlb));
    assert_eq!(settled(&read, plain(4)).0, read, "read between");
    let mut thrice = base.clone();
    thrice.push(mov(3, imm(1)));
    assert_eq!(settled(&thrice, plain(4)).0, thrice);
    let mut partly = base;
    partly[2].cond = Cond::IfNa;
    partly.insert(2, mov(2, imm(0)));
    assert_eq!(settled(&partly, plain(4)).0, partly);
}

/// What another block makes stays there, and so does a copy of a register the program
/// starts with.
#[test]
fn what_is_made_elsewhere_stays_there() {
    let insts = run(temp(2), temp(1));
    let (first, second) = insts.split_at(3);
    let block = |insts: &[MInst], exit| MBlock {
        insts: insts.to_vec(),
        exit: Some(exit),
    };
    let mut blocks = [block(first, Exit::Next), block(second, Exit::End)];
    settle(&mut blocks, &mut plain(4)).expect("settled");
    assert_eq!(blocks[0].insts, first);
    assert_eq!(blocks[1].insts, second);
    let mut entry = run(temp(2), imm(1));
    entry[2] = mov(2, Src::Loc(Loc::Rf(1)));
    assert_eq!(settled(&entry, plain(4)).0, entry);
}

/// A choice lives where what is made in its place has to, and what an accumulator alone
/// holds, or nothing may spill, is no choice's.
#[test]
fn a_choice_lives_where_its_half_must() {
    let insts = run(temp(2), temp(1));
    let mut temps = plain(4);
    (temps[2].kept, temps[2].late) = (Kept::File, true);
    let (left, temps) = settled(&insts, temps);
    assert_eq!(left.len(), insts.len() - 1);
    assert_eq!((temps[3].kept, temps[3].late), (Kept::File, true));
    for bound in [
        TempInfo {
            kept: Kept::Rotated,
            ..TempInfo::default()
        },
        TempInfo {
            no_spill: true,
            ..TempInfo::default()
        },
    ] {
        let mut temps = plain(4);
        temps[2] = bound;
        assert_eq!(settled(&insts, temps).0, insts);
    }
    let mut temps = plain(4);
    temps[3].kept = Kept::Rotated;
    assert_eq!(settled(&insts, temps).0, insts);
}
