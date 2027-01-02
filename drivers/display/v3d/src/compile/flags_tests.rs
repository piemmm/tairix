use alloc::vec;
use alloc::vec::Vec;

use super::{settle, HELD_FOR};
use crate::compile::fixtures::{
    given, gives, imm, lane, mov, nought, one, plain, pushing, switch, temp, uniform, when,
};
use crate::compile::mach::{Exit, Loc, MBlock, MInst, Op, Src};
use crate::compile::select::{Kept, TempInfo};
use crate::qpu::{AddOp, BranchCond, Cond, Magic, MsfIgnore, Push, Update};

fn settled(insts: &[MInst], temps: &[TempInfo]) -> Vec<MInst> {
    let mut blocks = one(insts.to_vec());
    settle(&mut blocks, temps).expect("settled");
    blocks.remove(0).insts
}

const COMPARED: Push = Push::C;

/// Temporary 2, a Boolean: whether a comparison of temporaries 0 and 1 sets the flag, or
/// clears it.
fn truth(set: bool) -> [MInst; 3] {
    let bit = i32::from(set);
    [
        pushing(AddOp::Sub, temp(0), temp(1), COMPARED),
        mov(2, imm(1 - bit)),
        when(Cond::IfA, mov(2, imm(bit))),
    ]
}

/// Temporary 0 where temporary 2 is true and 1 where it is not, into `into`.
fn chosen(into: u32) -> [MInst; 3] {
    [
        nought(2),
        mov(into, temp(0)),
        when(Cond::IfA, mov(into, temp(1))),
    ]
}

/// The flag pushed of something else.
fn another() -> MInst {
    pushing(AddOp::Xor, temp(0), imm(1), Push::Z)
}

/// A run making temporary 2, pushing another flag, and then `rest`.
fn run(set: bool, rest: &[MInst]) -> Vec<MInst> {
    let mut insts = vec![lane(0), uniform(1, 0)];
    insts.extend(truth(set));
    insts.push(another());
    insts.extend(rest);
    insts
}

/// Where in a [`run`] the rest begins.
const REST: usize = 6;

/// A test of a Boolean is the comparison made again, and what it decides turned round where
/// the flag says the other.
#[test]
fn a_comparison_is_made_where_its_boolean_is_tested() {
    for (set, cond) in [(true, Cond::IfNa), (false, Cond::IfA)] {
        let mut rest = chosen(3).to_vec();
        rest.extend([another(), given(3, Magic::Tlb)]);
        let insts = run(set, &rest);
        let left = settled(&insts, &plain(4));
        assert_eq!(left[REST], truth(set)[0]);
        assert_eq!(left[REST + 2], when(cond, mov(3, temp(1))));
        assert_eq!(gives(&left, 4, None), gives(&insts, 4, None));
    }
}

/// Nothing is pushed that the flag holds already: a Boolean tested for one word after
/// another pushes it once.
#[test]
fn what_the_flag_holds_is_not_pushed_again() {
    let mut insts = vec![lane(0), uniform(1, 0)];
    insts.extend(truth(true));
    for into in 3..7 {
        insts.extend(chosen(into));
    }
    insts.push(another());
    insts.extend((3..7).map(|t| given(t, Magic::Tlb)));
    let left = settled(&insts, &plain(7));
    let pushes = left.iter().filter(|inst| inst.writes_flags()).count();
    assert_eq!(pushes, 2, "the comparison and another");
    assert_eq!(gives(&left, 7, None), gives(&insts, 7, None));
}

/// What the flag holds for long is pushed again for what reads it then, which may so come
/// after a switch of threads.
#[test]
fn what_the_flag_has_held_for_long_is_pushed_again() {
    let same = pushing(AddOp::Sub, temp(0), temp(1), COMPARED);
    let chosen = |into| [mov(into, temp(0)), when(Cond::IfA, mov(into, temp(1)))];
    for (apart, pushes) in [(HELD_FOR, 1), (HELD_FOR + 1, 2)] {
        let mut insts = vec![lane(0), uniform(1, 0), same];
        insts.extend(chosen(2));
        insts.extend((3..apart).map(|_| given(2, Magic::Tlb)));
        insts.push(same);
        insts.extend(chosen(3));
        insts.push(given(3, Magic::Tlb));
        let left = settled(&insts, &plain(4));
        assert_eq!(left.iter().filter(|&&inst| inst == same).count(), pushes);
        assert_eq!(gives(&left, 4, None), gives(&insts, 4, None));
    }
}

/// A switch of threads loses the flag, so what follows one pushes it for itself.
#[test]
fn a_flag_a_switch_loses_is_pushed_again() {
    let compared = truth(true)[0];
    let choice = |into| when(Cond::IfA, mov(into, temp(1)));
    let insts = [
        lane(0),
        uniform(1, 0),
        mov(3, temp(0)),
        mov(4, temp(0)),
        compared,
        choice(3),
        switch(),
        compared,
        choice(4),
    ];
    assert_eq!(settled(&insts, &plain(5)), insts);
    let mut together = insts.to_vec();
    together.remove(6);
    assert_eq!(settled(&together, &plain(5)).len(), together.len() - 1);
}

/// A test is left where the Boolean is also read as a word, or what was compared is no
/// longer what it was or is not to be read again.
#[test]
fn a_boolean_that_is_more_than_a_test_or_of_what_has_changed_is_tested() {
    let mut read = chosen(3).to_vec();
    read.extend([another(), given(3, Magic::Tlb), given(2, Magic::Tlb)]);
    let insts = run(true, &read);
    assert_eq!(settled(&insts, &plain(4)), insts, "read as a word");

    let mut changed = vec![given(1, Magic::Tlb), mov(1, imm(3))];
    changed.extend(chosen(3));
    changed.extend([another(), given(3, Magic::Tlb)]);
    let insts = run(true, &changed);
    assert_eq!(settled(&insts, &plain(4)), insts, "written again");

    let mut rest = chosen(3).to_vec();
    rest.push(another());
    let insts = run(true, &rest);
    let mut temps = plain(4);
    temps[1].kept = Kept::Rotated;
    assert_eq!(settled(&insts, &temps), insts, "an accumulator's alone");

    let mut entry = insts;
    entry[2].b = Some(Src::Loc(Loc::Rf(3)));
    assert_eq!(settled(&entry, &plain(4)), entry, "a register's");
}

/// A flag is turned round only for what writes by it: what reads it otherwise, or may past
/// the block, finds what the test left.
#[test]
fn a_flag_read_otherwise_than_to_write_by_is_what_the_test_left() {
    let first = MInst::alu(Op::Add(AddOp::FlaFirst), Some(Loc::Temp(4)), None, None);
    let updated = MInst {
        update: Update::AndZ,
        ..pushing(AddOp::Sub, temp(0), imm(2), Push::None)
    };
    let pushed = when(Cond::IfA, nought(0));
    for reads in [first, updated, pushed] {
        let mut rest = chosen(3).to_vec();
        rest.extend([reads, another(), given(3, Magic::Tlb)]);
        let insts = run(true, &rest);
        assert_eq!(settled(&insts, &plain(5)), insts, "{reads:?}");
    }
    // What a block leaves in it its own branch may read either way round, and another block
    // as it was.
    let branch = |cond| Exit::Branch {
        cond,
        ignore: MsfIgnore::Lane,
        target: 1,
        otherwise: None,
    };
    let insts = run(true, &chosen(3));
    for (reads, cond) in [(false, BranchCond::AllNa), (true, BranchCond::AllA)] {
        let after = if reads {
            when(Cond::IfA, mov(4, temp(0)))
        } else {
            given(3, Magic::Tlb)
        };
        let block = |insts: &[MInst], exit| MBlock {
            insts: insts.to_vec(),
            exit: Some(exit),
        };
        let mut blocks = [
            block(&insts, branch(BranchCond::AllA)),
            block(&[after], Exit::End),
        ];
        settle(&mut blocks, &plain(5)).expect("settled");
        assert_eq!(blocks[0].exit, Some(branch(cond)));
        let test = if reads { nought(2) } else { truth(true)[0] };
        assert_eq!(blocks[0].insts[REST], test);
    }
    // So may one past another that does nothing to it.
    let block = |insts: Vec<MInst>, exit| MBlock {
        insts,
        exit: Some(exit),
    };
    let mut blocks = [
        block(run(true, &chosen(3)), Exit::Next),
        block(vec![given(3, Magic::Tlb)], Exit::Next),
        block(vec![when(Cond::IfA, mov(4, temp(0)))], Exit::End),
    ];
    settle(&mut blocks, &plain(5)).expect("settled");
    assert_eq!(blocks[0].insts[REST], nought(2));
    // A switch loses it, so nothing reads it past one.
    let mut rest = chosen(3).to_vec();
    rest.push(switch());
    let insts = run(true, &rest);
    assert_eq!(settled(&insts, &plain(4))[REST], truth(true)[0]);
}
