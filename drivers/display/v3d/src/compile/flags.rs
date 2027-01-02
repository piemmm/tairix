//! Flag A pushed no more often than it changes. Selection makes a Boolean of a comparison and
//! tests it again for each word it chooses by it, so where such tests are all that read the
//! Boolean the comparison is made in their place, and a push of what the flag holds already
//! is dropped.
//!
//! What a comparison is of is one value, as [`copies`] has it, and so the same where the
//! Boolean is tested.

use alloc::vec::Vec;

use super::graph::{ordered, peripheral};
use super::mach::{Exit, Loc, MBlock, MInst, Op, Sig, Src};
use super::select::TempInfo;
use super::{copies, filled, push, Refusal};
use crate::qpu::{BranchCond, Cond, Magic, MulOp, Push, SmallImm, Unpack, Update};

/// What decides a Boolean: a comparison, and whether the Boolean is true where the flag that
/// leaves is set.
#[derive(Copy, Clone)]
struct Decided {
    by: MInst,
    set: bool,
}

/// Whether `inst` pushes flag A by its operands alone, and does nothing else.
pub(super) fn compares(inst: &MInst) -> bool {
    inst.push != Push::None && !inst.reads_flags() && flags_alone(inst)
}

/// Whether `inst` changes flag A by its operands and what that holds, and does nothing else.
pub(super) fn updates(inst: &MInst) -> bool {
    let plain = MInst {
        update: Update::None,
        ..*inst
    };
    inst.update != Update::None
        && inst.push == Push::None
        && !plain.reads_flags()
        && flags_alone(inst)
}

/// Whether `inst` leaves nothing but what it may of the flags.
fn flags_alone(inst: &MInst) -> bool {
    matches!(inst.dst, None | Some(Loc::Magic(Magic::Nop)))
        && inst.sig == Sig::None
        && inst.uniform.is_none()
        && !ordered(inst)
        && !peripheral(inst)
}

/// The temporary `inst` does no more than push flag A where it is nought, if it does that.
fn tests(inst: &MInst) -> Option<u32> {
    let whole = inst.op == Op::Mul(MulOp::Mov) && inst.unpack == [Unpack::None; 2];
    let tested = inst.a.and_then(Src::temp);
    tested.filter(|_| whole && inst.push == Push::Z && compares(inst))
}

/// What is known of a program's temporaries.
struct Known {
    /// Whether each is one value.
    settled: Vec<bool>,
    /// Whether anything but a test of it reads each.
    read: Vec<bool>,
    decided: Vec<Option<Decided>>,
}

impl Known {
    fn of(blocks: &[MBlock], temps: &[TempInfo]) -> Result<Self, Refusal> {
        let mut known = Self {
            settled: copies::settled(blocks, temps)?,
            read: filled(temps.len(), false)?,
            decided: filled(temps.len(), None)?,
        };
        for block in blocks {
            known.decide(&block.insts)?;
        }
        Ok(known)
    }

    /// Whether `inst` pushes flag A, and nothing else, of what is the same wherever it is
    /// made.
    fn steady(&self, inst: &MInst) -> bool {
        let one = |src: Option<Src>| match src {
            None | Some(Src::Imm(_)) => true,
            Some(Src::Loc(Loc::Temp(t))) => self.settled.get(t as usize) == Some(&true),
            Some(Src::Loc(_)) => false,
        };
        compares(inst) && one(inst.a) && one(inst.b)
    }

    /// What `insts`, a block, read and the Booleans they make of a comparison: each a one or
    /// a nought written whole, and then the other where the flag says.
    fn decide(&mut self, insts: &[MInst]) -> Result<(), Refusal> {
        let bit = |inst: &MInst| match inst.a {
            Some(Src::Imm(value)) if inst.op == Op::Mul(MulOp::Mov) && !inst.writes_flags() => {
                Some(SmallImm::value(value)).filter(|&word| word < 2)
            }
            _ => None,
        };
        let mut flag: Option<MInst> = None;
        let mut before: Option<&MInst> = None;
        for inst in insts {
            for t in inst.reads().filter_map(Loc::temp) {
                *self.read.get_mut(t as usize).ok_or(Refusal::Malformed)? |= tests(inst) != Some(t);
            }
            if inst.writes_flags() {
                flag = Some(*inst).filter(|by| self.steady(by));
            } else if inst.switches() {
                flag = None;
            }
            if let Some(Loc::Temp(t)) = inst.dst {
                let whole = before.filter(|before| {
                    before.dst == inst.dst && before.copies() && inst.cond != Cond::Always
                });
                let bits = whole.and_then(bit).zip(bit(inst));
                let differ = bits.filter(|(otherwise, then)| otherwise != then);
                let decided = self.decided.get_mut(t as usize).ok_or(Refusal::Malformed)?;
                *decided = flag.zip(differ).map(|(by, (_, then))| Decided {
                    by,
                    set: (inst.cond == Cond::IfA) == (then == 1),
                });
            }
            before = Some(inst);
        }
        Ok(())
    }

    /// The comparison to make in place of `inst`, a test of a Boolean nothing else reads, and
    /// whether the flag is then set where the test would have left it clear.
    fn instead(&self, inst: &MInst) -> Option<(MInst, bool)> {
        let t = tests(inst)?;
        let decided = self.decided.get(t as usize).copied().flatten()?;
        let alone = self.read.get(t as usize) == Some(&false)
            && self.settled.get(t as usize) == Some(&true);
        alone.then_some((decided.by, decided.set))
    }
}

/// Whether flag A as each of `blocks` leaves it is read past the branch it ends with.
fn left(blocks: &[MBlock]) -> Result<Vec<bool>, Refusal> {
    // Whether what comes to each is read there, where that is told by it alone.
    let mut reads = Vec::new();
    for block in blocks {
        let first = block
            .insts
            .iter()
            .find(|inst| inst.reads_flags() || inst.writes_flags() || inst.switches());
        let branches =
            matches!(block.exit, Some(Exit::Branch { cond, .. }) if cond != BranchCond::Always);
        push(
            &mut reads,
            match first {
                Some(inst) => Some(inst.reads_flags()),
                None => branches.then_some(true),
            },
        )?;
    }
    let mut left = filled(blocks.len(), false)?;
    let mut changed = true;
    while changed {
        changed = false;
        for (at, block) in blocks.iter().enumerate().rev() {
            let read = block.successors(at).any(|next| {
                let own = reads.get(next).copied().flatten();
                own.unwrap_or(left.get(next) == Some(&true))
            });
            let left = left.get_mut(at).ok_or(Refusal::Malformed)?;
            changed |= read != *left;
            *left = read;
        }
    }
    Ok(left)
}

/// Whether all that reads flag A as `after` finds it only writes where it is set or where it
/// is clear, and so may do so the other way round; what a block leaves in it its own branch
/// alone reads where it `ends` there.
fn turns(after: &[MInst], ends: bool) -> bool {
    for inst in after {
        if inst.switches() {
            return true;
        }
        if inst.writes_flags() {
            return !inst.reads_flags();
        }
        let whatever = MInst {
            cond: Cond::Always,
            ..*inst
        };
        if whatever.reads_flags() {
            return false;
        }
    }
    ends
}

/// The most instructions a push is held for what reads it again: one held longer keeps back
/// the switch of threads that all who read it must run before.
const HELD_FOR: usize = 20;

/// Every comparison of `blocks`, over `temps`, made where its Boolean is tested, and none made
/// of what the flag holds from one shortly before.
pub(super) fn settle(blocks: &mut [MBlock], temps: &[TempInfo]) -> Result<(), Refusal> {
    let known = Known::of(blocks, temps)?;
    let left = left(blocks)?;
    for (block, left) in blocks.iter_mut().zip(left) {
        let mut kept = Vec::new();
        // What the flag holds, and where it was pushed.
        let mut held: Option<(MInst, usize)> = None;
        // Whether what reads the flag finds it the other way round.
        let mut turned = false;
        let insts = core::mem::take(&mut block.insts);
        for (at, inst) in insts.iter().enumerate() {
            let mut inst = *inst;
            if inst.writes_flags() {
                turned = false;
                let after = insts.get(at + 1..).unwrap_or(&[]);
                if let Some((by, set)) = known.instead(&inst).filter(|_| turns(after, !left)) {
                    (inst, turned) = (by, set);
                }
                if held.is_some_and(|(by, from)| by == inst && at - from <= HELD_FOR) {
                    continue;
                }
                held = known.steady(&inst).then_some((inst, at));
            } else if inst.switches() {
                held = None;
            } else if turned {
                inst.cond = inst.cond.turned();
            }
            push(&mut kept, inst)?;
        }
        if let (Some(Exit::Branch { cond, .. }), true) = (&mut block.exit, turned) {
            *cond = cond.turned();
        }
        block.insts = kept;
    }
    Ok(())
}

#[cfg(test)]
#[path = "flags_tests.rs"]
mod tests;
