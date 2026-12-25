use alloc::vec;
use alloc::vec::Vec;

use super::join;
use crate::compile::mach::{Exit, Loc, MBlock, MInst, Sig};
use crate::program::Uniform;
use crate::qpu::{BranchCond, MsfIgnore};

/// A block loading the uniform its place names, so its instructions are
/// known by it.
fn block(at: u32, exit: Exit) -> MBlock {
    MBlock {
        insts: vec![MInst::signal(
            Sig::LdUnif(Uniform::Push(at)),
            Some(Loc::Temp(at)),
        )],
        exit: Some(exit),
    }
}

fn branch(cond: BranchCond, target: u32, otherwise: Option<u32>) -> Exit {
    Exit::Branch {
        cond,
        ignore: MsfIgnore::None,
        target,
        otherwise,
    }
}

/// The places of the blocks whose instructions each block of `blocks` holds.
fn held(blocks: &[MBlock]) -> Vec<Vec<u32>> {
    blocks
        .iter()
        .map(|block| {
            block
                .insts
                .iter()
                .map(|inst| match inst.dst {
                    Some(Loc::Temp(at)) => at,
                    _ => panic!("a load"),
                })
                .collect()
        })
        .collect()
}

#[test]
fn a_straight_run_is_one_block_and_every_branch_follows_what_it_lands_on() {
    // 0 and 1 fall on; 2 is a loop's header, landed on from 4; 3 falls from a
    // branch not taken; 5 is a branch's other way; 6 and 7 the end.
    let joined = join(vec![
        block(0, Exit::Next),
        block(1, Exit::Next),
        block(2, branch(BranchCond::AnyA, 5, None)),
        block(3, Exit::Next),
        block(4, branch(BranchCond::AnyA, 2, Some(6))),
        block(5, Exit::Next),
        block(6, Exit::Next),
        block(7, Exit::End),
    ])
    .expect("joined");
    assert_eq!(
        held(&joined),
        [vec![0, 1], vec![2], vec![3, 4], vec![5], vec![6, 7]]
    );
    let exits: Vec<Option<Exit>> = joined.iter().map(|block| block.exit).collect();
    assert_eq!(
        exits,
        [
            Some(Exit::Next),
            Some(branch(BranchCond::AnyA, 3, None)),
            Some(branch(BranchCond::AnyA, 1, Some(4))),
            Some(Exit::Next),
            Some(Exit::End),
        ]
    );
}

#[test]
fn a_block_that_falls_into_the_target_of_its_own_branch_is_left_apart() {
    let joined = join(vec![
        block(0, branch(BranchCond::AllNa, 2, None)),
        block(1, Exit::Next),
        block(2, Exit::End),
    ])
    .expect("joined");
    assert_eq!(held(&joined), [vec![0], vec![1], vec![2]]);
}

#[test]
fn a_branch_past_the_program_is_refused() {
    let refused = join(vec![block(0, branch(BranchCond::Always, 1, None))]);
    assert_eq!(refused.err(), Some(crate::compile::Refusal::Malformed));
}
