use alloc::vec::Vec;

use super::Turns;
use crate::compile::fixtures::{imm, mov, pushing, switch, temp, when};
use crate::compile::mach::{Exit, MBlock, MInst};
use crate::qpu::{AddOp, BranchCond, Cond, MsfIgnore, Pack, Push};

const EXEC: u32 = 1;

/// Blocks of no instructions ending as `exits` say.
fn blocks(exits: &[Exit]) -> Vec<MBlock> {
    let block = |&exit| MBlock {
        insts: Vec::new(),
        exit: Some(exit),
    };
    exits.iter().map(block).collect()
}

fn to(cond: BranchCond, target: u32) -> Exit {
    Exit::Branch {
        cond,
        ignore: MsfIgnore::Lane,
        target,
        otherwise: None,
    }
}

/// A block only ever fallen into is of one region and turn with the one before it: not one
/// another block goes to as well, nor one the block before goes past.
#[test]
fn a_block_fallen_into_alone_goes_on_from_the_one_before() {
    let blocks = blocks(&[
        to(BranchCond::AllNa, 2),
        Exit::Next,
        Exit::Next,
        to(BranchCond::AnyA, 3),
        to(BranchCond::Always, 6),
        Exit::Next,
        Exit::End,
    ]);
    let mut turns = Turns::of(&blocks, Some(EXEC)).expect("followed");
    let mut told = Vec::new();
    for at in 0..blocks.len() {
        let before = (turns.region(), turns.turn());
        turns.enter(at);
        told.push((turns.region(), turns.turn()) == before);
    }
    assert_eq!(told, [false, true, false, false, true, false, false]);
}

/// The lanes written alone are the running ones while flag A holds which those are, and the
/// same ones until the execute register is next written.
#[test]
fn a_guarded_write_is_of_the_turn_its_lanes_run_in() {
    let blocks = blocks(&[Exit::Next, Exit::End]);
    let mut turns = Turns::of(&blocks, Some(EXEC)).expect("followed");
    turns.enter(0);
    let guarded = when(Cond::IfA, mov(2, temp(0)));
    let activity = MInst::activity(EXEC);
    let mut after = |inst: MInst| {
        turns.past(&inst);
        turns.guarding(&guarded)
    };
    assert_eq!(after(mov(2, temp(0))), None, "nothing told yet");
    let first = after(activity);
    assert!(first.is_some());
    assert_eq!(after(guarded), first);
    assert_eq!(after(pushing(AddOp::Xor, temp(0), imm(1), Push::Z)), None);
    assert_eq!(after(activity), first, "the same lanes");
    assert_eq!(after(switch()), None, "the flag is lost");
    assert_eq!(after(activity), first);
    assert_eq!(after(when(Cond::IfA, mov(EXEC, imm(3)))), None);
    let second = after(activity);
    assert!(second.is_some() && second != first);
    turns.enter(1);
    assert_eq!(
        turns.guarding(&guarded),
        second,
        "told where it is fallen into"
    );
    assert_eq!(turns.guarding(&mov(2, temp(0))), None, "every lane");
    assert_eq!(turns.guarding(&when(Cond::IfNa, mov(2, temp(0)))), None);
    let half = MInst {
        pack: Pack::L,
        ..guarded
    };
    assert_eq!(turns.guarding(&half), None, "half a word");
    assert!(turns.is_exec(EXEC) && !turns.is_exec(0));
}
