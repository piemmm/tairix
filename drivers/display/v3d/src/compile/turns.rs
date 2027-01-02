//! Which lanes run, as a program's machine blocks are gone over in their order: the same ones
//! from one write of the execute register to the next, and in every block only ever fallen
//! into from the one before.
//!
//! What the running lanes alone are given is theirs while they run, whatever the others hold:
//! nothing those leave in a temporary is read once they run again.

use alloc::vec::Vec;

use super::mach::{Loc, MBlock, MInst};
use super::{filled, Refusal};
use crate::qpu::{Cond, Pack};

/// Where a walk over a program's blocks is.
pub(super) struct Turns {
    /// The execute register, where any block runs predicated.
    exec: Option<u32>,
    /// Whether each block is come to by falling into it from the one before and no other way.
    falls: Vec<bool>,
    /// How many blocks there were so far that are come to otherwise.
    region: u32,
    /// How often the lanes running may have changed.
    turn: u32,
    /// Whether flag A holds which they are.
    told: bool,
}

impl Turns {
    /// Before the first of `blocks`, `exec` their execute register.
    pub(super) fn of(blocks: &[MBlock], exec: Option<u32>) -> Result<Self, Refusal> {
        let mut from = filled(blocks.len(), 0u32)?;
        let mut falls = filled(blocks.len(), false)?;
        for (at, block) in blocks.iter().enumerate() {
            for next in block.successors(at) {
                if let (Some(from), Some(falls)) = (from.get_mut(next), falls.get_mut(next)) {
                    *from = from.saturating_add(1);
                    *falls = *from == 1 && next == at + 1;
                }
            }
        }
        Ok(Self {
            exec,
            falls,
            region: 0,
            turn: 0,
            told: false,
        })
    }

    /// Whether `t` is the execute register.
    pub(super) fn is_exec(&self, t: u32) -> bool {
        self.exec == Some(t)
    }

    /// Into block `at`, the next.
    pub(super) fn enter(&mut self, at: usize) {
        if self.falls.get(at) != Some(&true) {
            self.region += 1;
            self.turn += 1;
            self.told = false;
        }
    }

    /// The run of blocks the walk is in, each but the first fallen into from the one before.
    pub(super) const fn region(&self) -> u32 {
        self.region
    }

    /// The turn of the lanes `inst`, the next, writes alone and whole, where those are the
    /// running ones.
    pub(super) fn guarding(&self, inst: &MInst) -> Option<u32> {
        let guarded = inst.cond == Cond::IfA && inst.pack == Pack::None;
        (self.told && guarded).then_some(self.turn)
    }

    /// The turn the walk is in.
    pub(super) const fn turn(&self) -> u32 {
        self.turn
    }

    /// Past `inst`.
    pub(super) fn past(&mut self, inst: &MInst) {
        if inst.writes_flags() {
            self.told = self.exec.map(MInst::activity).as_ref() == Some(inst);
        } else if inst.switches() {
            self.told = false;
        }
        if inst
            .dst
            .and_then(Loc::temp)
            .is_some_and(|t| self.is_exec(t))
        {
            self.turn += 1;
            self.told = false;
        }
    }
}

#[cfg(test)]
#[path = "turns_tests.rs"]
mod tests;
