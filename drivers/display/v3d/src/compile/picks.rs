//! A choice made where one of the two it is between is. Selection copies what is chosen where
//! a flag is clear, and then over it what is where the flag is set; where nothing but the
//! choice reads one of the two, that is made where the choice goes and the other alone is
//! copied.

use alloc::vec::Vec;

use super::mach::{readers, writers, Loc, MBlock, MInst, Src};
use super::select::{Kept, TempInfo};
use super::{filled, Refusal};
use crate::qpu::Cond;

/// Where an instruction is: its block, and its place there.
type At = (usize, usize);

/// What is known of each temporary.
struct Known {
    /// How many instructions write it, and how many operands read it.
    writes: Vec<u32>,
    reads: Vec<u32>,
    /// Of the instructions gone over, the last to read it, and the last to write it where
    /// that was whole and no copy of a register the program starts with, which it keeps.
    read: Vec<Option<At>>,
    made: Vec<Option<At>>,
}

impl Known {
    fn of(blocks: &[MBlock], temps: usize) -> Result<Self, Refusal> {
        Ok(Self {
            writes: writers(blocks, temps)?,
            reads: readers(blocks, temps)?,
            read: filled(temps, None)?,
            made: filled(temps, None)?,
        })
    }

    /// `inst`, at `at`, gone over.
    fn pass(&mut self, inst: &MInst, at: At) -> Result<(), Refusal> {
        for t in inst.reads().filter_map(Loc::temp) {
            *self.read.get_mut(t as usize).ok_or(Refusal::Malformed)? = Some(at);
        }
        if let Some(t) = inst.dst.and_then(Loc::temp) {
            let moves = !inst.writes_partly() && inst.reads().all(|loc| loc.temp().is_some());
            *self.made.get_mut(t as usize).ok_or(Refusal::Malformed)? = moves.then_some(at);
        }
        Ok(())
    }

    /// The choice `over`, at `at`, makes of what `first` before it copied: where it goes, if
    /// the two are all that writes that.
    fn choice(&self, first: &MInst, over: &MInst, temps: &[TempInfo]) -> Option<u32> {
        let copied = MInst {
            cond: Cond::Always,
            ..*over
        };
        let chosen = over.dst.and_then(Loc::temp)?;
        let free = temps
            .get(chosen as usize)
            .is_some_and(|temp| !temp.kept.briefly());
        let both = first.copies() && copied.copies() && over.cond != Cond::Always;
        (both && free && first.dst == over.dst && self.writes.get(chosen as usize) == Some(&2))
            .then_some(chosen)
    }

    /// The temporary `src` is and the place in block `block` of what makes it, where a choice
    /// into `chosen` is all that reads it and `chosen` is free from there.
    fn alone(
        &self,
        src: Option<Src>,
        (chosen, block): (u32, usize),
        temps: &[TempInfo],
    ) -> Option<(u32, usize)> {
        let Some(Src::Loc(Loc::Temp(t))) = src else {
            return None;
        };
        let at = t as usize;
        let once = self.writes.get(at) == Some(&1) && self.reads.get(at) == Some(&1);
        let free = temps
            .get(at)
            .is_some_and(|temp| !temp.kept.briefly() && !temp.no_spill);
        let (made, place) = self.made.get(at).copied().flatten()?;
        let read = self.read.get(chosen as usize).copied().flatten();
        let apart = read.is_none_or(|read| read < (made, place));
        (once && free && apart && made == block).then_some((t, place))
    }
}

/// `chosen` held as what is made where it goes, `t`, has to be.
fn joined(temps: &mut [TempInfo], (t, chosen): (u32, u32)) -> Result<(), Refusal> {
    let of = *temps.get(t as usize).ok_or(Refusal::Malformed)?;
    let into = temps.get_mut(chosen as usize).ok_or(Refusal::Malformed)?;
    into.late |= of.late;
    if of.kept == Kept::File {
        into.kept = Kept::File;
    }
    Ok(())
}

/// Every choice in `blocks`, over `temps`, made where one of its two is.
pub(super) fn settle(blocks: &mut [MBlock], temps: &mut [TempInfo]) -> Result<(), Refusal> {
    let mut known = Known::of(blocks, temps.len())?;
    for (number, block) in blocks.iter_mut().enumerate() {
        let mut gone = filled(block.insts.len(), false)?;
        let mut before: Option<MInst> = None;
        for at in 0..block.insts.len() {
            let inst = *block.insts.get(at).ok_or(Refusal::Malformed)?;
            let choice = before.and_then(|first| {
                let chosen = known.choice(&first, &inst, temps)?;
                let whole = known.alone(first.a, (chosen, number), temps);
                let made = whole.or_else(|| known.alone(inst.a, (chosen, number), temps))?;
                Some((first, chosen, made, whole.is_some()))
            });
            if let Some((first, chosen, (t, place), whole)) = choice {
                block.insts.get_mut(place).ok_or(Refusal::Malformed)?.dst = Some(Loc::Temp(chosen));
                *gone.get_mut(at - 1).ok_or(Refusal::Malformed)? = true;
                if !whole {
                    let over = block.insts.get_mut(at).ok_or(Refusal::Malformed)?;
                    over.a = first.a;
                    over.cond = inst.cond.turned();
                }
                joined(temps, (t, chosen))?;
            }
            known.pass(&inst, (number, at))?;
            before = Some(inst);
        }
        let mut gone = gone.into_iter();
        block.insts.retain(|_| gone.next() != Some(true));
    }
    Ok(())
}

#[cfg(test)]
#[path = "picks_tests.rs"]
mod tests;
