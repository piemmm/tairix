//! What a program works out again read from where it worked it out first.
//!
//! Selection takes each IR instruction by itself, so what two of them have in common, and
//! what one does alike for each component, is worked out each time. Two instructions doing
//! the same to the same values leave the same, and where one runs before the other however
//! the program goes, whatever reads the second may read the first.
//!
//! What a temporary holds is one value where one instruction alone writes it, which runs
//! before every read of it; and where more do, from one write to the next in one block.

use alloc::vec::Vec;

use tairix_collections::OrderedMap;
use tairix_flowgraph::Dominators;

use super::copies::takes;
use super::flow::dominators;
use super::graph::{ordered, peripheral, sfu};
use super::mach::{writers, Loc, MBlock, MInst, Op, Sig, Src};
use super::select::{TempInfo, Value};
use super::{filled, push, Refusal};
use crate::program::Uniform;
use crate::qpu::{AddOp, MulOp, Pack, SmallImm, Unpack};

/// An operand by what it holds: a value's number, or an immediate, and how it is read.
#[derive(Copy, Clone, Eq, Ord, PartialEq, PartialOrd)]
enum Operand {
    None,
    Value(u32, u8),
    Imm(u32),
}

/// What an instruction works out: its operation, on which ALU, and of what.
type Work = (u8, bool, Operand, Operand);

/// Which of `blocks` run before which however the program goes.
fn order(blocks: &[MBlock]) -> Result<Dominators, Refusal> {
    let mut edges = Vec::new();
    for (at, block) in blocks.iter().enumerate() {
        let from = u32::try_from(at).map_err(|_| Refusal::Budget)?;
        for to in block.successors(at).filter(|&to| to < blocks.len()) {
            let to = u32::try_from(to).map_err(|_| Refusal::Budget)?;
            push(&mut edges, (from, to))?;
        }
    }
    dominators(blocks.len(), &edges)
}

/// What is known of each temporary.
struct Known {
    /// Whether one instruction alone writes it.
    one: Vec<bool>,
    /// The number of the value it holds, and the block it was last known in, where it is
    /// written more than once.
    held: Vec<(u32, u32)>,
    /// The one of the same value read in its place.
    first: Vec<Option<u32>>,
    /// The numbers given.
    given: u32,
}

/// No block.
const NOWHERE: u32 = u32::MAX;

impl Known {
    fn of(blocks: &[MBlock], temps: &[TempInfo]) -> Result<Self, Refusal> {
        let given = u32::try_from(temps.len()).map_err(|_| Refusal::Budget)?;
        let mut held = filled(temps.len(), (0, NOWHERE))?;
        for (slot, number) in held.iter_mut().zip(0..given) {
            slot.0 = number;
        }
        let mut one = filled(temps.len(), false)?;
        let writes = writers(blocks, temps.len())?;
        for ((one, writes), temp) in one.iter_mut().zip(writes).zip(temps) {
            *one = writes == 1 && !temp.kept.briefly();
        }
        Ok(Self {
            one,
            held,
            first: filled(temps.len(), None)?,
            given,
        })
    }

    fn one(&self, t: u32) -> bool {
        self.one.get(t as usize) == Some(&true)
    }

    fn number(&mut self) -> Result<u32, Refusal> {
        let number = self.given;
        self.given = number.checked_add(1).ok_or(Refusal::Budget)?;
        Ok(number)
    }

    /// The number of what `t` holds, read in `block`.
    fn value(&mut self, t: u32, block: u32) -> Result<u32, Refusal> {
        let slot = self.held.get(t as usize).copied();
        let (number, known) = slot.ok_or(Refusal::Malformed)?;
        if self.one(t) || known == block {
            return Ok(number);
        }
        let number = self.number()?;
        self.hold(t, number, block)?;
        Ok(number)
    }

    fn hold(&mut self, t: u32, number: u32, block: u32) -> Result<(), Refusal> {
        *self.held.get_mut(t as usize).ok_or(Refusal::Malformed)? = (number, block);
        Ok(())
    }

    /// `src`, read as `unpack` says in `block`, by what it holds; `None` of a place no value
    /// is known to stay in.
    fn operand(
        &mut self,
        (src, unpack): (Option<Src>, Unpack),
        block: u32,
    ) -> Result<Option<Operand>, Refusal> {
        Ok(match src {
            None => Some(Operand::None),
            Some(Src::Imm(value)) => Some(Operand::Imm(SmallImm::value(value))),
            Some(Src::Loc(Loc::Temp(t))) => {
                Some(Operand::Value(self.value(t, block)?, unpack as u8))
            }
            Some(Src::Loc(_)) => None,
        })
    }
}

/// Whether `inst` leaves what its operands alone decide, and does nothing else.
fn works_out(inst: &MInst) -> bool {
    let steady = !matches!(
        inst.op,
        Op::None
            | Op::Mul(MulOp::Nop)
            | Op::Add(
                AddOp::Nop
                    | AddOp::FlaPush
                    | AddOp::FlbPush
                    | AddOp::FlPop
                    | AddOp::VfLa
                    | AddOp::VfLna
                    | AddOp::VfLb
                    | AddOp::VfLnb
                    | AddOp::Revf
                    | AddOp::SetRevf
                    | AddOp::VpmSetup
            )
    );
    steady
        && inst.sig == Sig::None
        && inst.pack == Pack::None
        && inst.uniform.is_none()
        && !inst.reads_flags()
        && !inst.writes_flags()
        && !ordered(inst)
        && (sfu(inst) || !peripheral(inst))
}

/// Whether `op` is of its operands in either order.
fn either_way(op: Op) -> bool {
    matches!(
        op,
        Op::Add(AddOp::FAdd | AddOp::Add | AddOp::And | AddOp::Or | AddOp::Xor)
            | Op::Mul(MulOp::FMul | MulOp::SMul24)
    )
}

/// Every read in `blocks` of what is worked out again made of where it was first.
pub(super) fn forward(blocks: &mut [MBlock], temps: &mut [TempInfo]) -> Result<(), Refusal> {
    let order = order(blocks)?;
    let mut known = Known::of(blocks, temps)?;
    let mut worked: OrderedMap<Work, (u32, u32)> = OrderedMap::new();
    let mut loaded: OrderedMap<Uniform, u32> = OrderedMap::new();
    for (block, body) in (0u32..).zip(blocks) {
        for inst in &mut body.insts {
            for k in 0..2 {
                let Some(Src::Loc(Loc::Temp(t))) = (if k == 0 { inst.a } else { inst.b }) else {
                    continue;
                };
                let first = known.first.get(t as usize).copied().flatten();
                let first = first.map(|first| Src::Loc(Loc::Temp(first)));
                if let Some(src) = first.filter(|&src| takes(inst, k, (src, inst.unpack[k]))) {
                    *(if k == 0 { &mut inst.a } else { &mut inst.b }) = Some(src);
                }
            }
            let Some(Loc::Temp(t)) = inst.dst else {
                continue;
            };
            let one = known.one(t);
            if let Some(uniform) = match inst.sig {
                Sig::LdUnif(uniform) if one => Some(uniform),
                _ => None,
            } {
                // It is read again where it is wanted, which keeps no register for it.
                if let Some(&number) = loaded.get(&uniform) {
                    known.hold(t, number, block)?;
                } else {
                    let number = known.value(t, block)?;
                    let out = |_| Refusal::OutOfMemory;
                    loaded.try_insert(uniform, number).map_err(out)?;
                }
                continue;
            }
            if !one {
                let number = known.number()?;
                known.hold(t, number, block)?;
                continue;
            }
            if !works_out(inst) {
                continue;
            }
            let a = known.operand((inst.a, inst.unpack[0]), block)?;
            let b = known.operand((inst.b, inst.unpack[1]), block)?;
            let (Some(mut a), Some(mut b)) = (a, b) else {
                continue;
            };
            if either_way(inst.op) && b < a {
                core::mem::swap(&mut a, &mut b);
            }
            let (op, multiplies) = match inst.op {
                Op::Add(op) => (op as u8, false),
                Op::Mul(op) => (op as u8, true),
                Op::None => continue,
            };
            let work = (op, multiplies, a, b);
            if let Some(&(first, at)) = worked.get(&work) {
                if order.dominates(at, block) {
                    let number = known.value(first, at)?;
                    known.hold(t, number, block)?;
                    stands(temps, (first, t))?;
                    *known.first.get_mut(t as usize).ok_or(Refusal::Malformed)? = Some(first);
                    continue;
                }
            }
            let out = |_| Refusal::OutOfMemory;
            worked.try_insert(work, (t, block)).map_err(out)?;
        }
    }
    Ok(())
}

/// `first` standing for `then` besides itself: whatever either needs, it does.
fn stands(temps: &mut [TempInfo], (first, then): (u32, u32)) -> Result<(), Refusal> {
    let then = *temps.get(then as usize).ok_or(Refusal::Malformed)?;
    let first = temps.get_mut(first as usize).ok_or(Refusal::Malformed)?;
    first.late |= then.late;
    first.no_spill |= then.no_spill;
    if then.holds == Value::Half {
        first.holds = then.holds;
    }
    Ok(())
}

#[cfg(test)]
#[path = "again_tests.rs"]
mod tests;
