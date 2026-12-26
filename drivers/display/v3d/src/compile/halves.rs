//! Halves rounded where they are computed: a word of a result rounded to a half
//! and nothing else, the result read by nothing more, becomes the result itself
//! written as a half, over a word whose high half is clear already.
//!
//! Only what rounds to the same half either way: an operation of halves, whose
//! single holds more than twice a half's bits and two more, so that rounding
//! twice is rounding once; or one whose single is exact, or past every half.

use alloc::vec::Vec;

use super::mach::{Loc, MBlock, MInst, Op, Src};
use super::select::{TempInfo, Value};
use super::{filled, imm, push, Refusal};
use crate::qpu::{AddOp, Cond, MulOp, Pack, SmallImm, Unpack};

/// Where no instruction is.
const NONE: usize = usize::MAX;

/// A result to be written as a half where it is computed.
#[derive(Copy, Clone)]
struct Rounded {
    /// The word of it.
    into: u32,
    /// What that word starts as, its high half clear.
    over: Src,
}

/// Whether `x`, read as `unpack` says, is a half's single.
fn is_half(x: Option<Src>, unpack: Unpack) -> bool {
    match (x, unpack) {
        (_, Unpack::L | Unpack::H) => true,
        (Some(Src::Imm(value)), Unpack::None) => holds_half(value),
        _ => false,
    }
}

/// Whether the single `value` is a half.
fn holds_half(value: SmallImm) -> bool {
    let single = f32::from_bits(value.value());
    let half = tairix_util::mathf::to_half(single);
    tairix_util::mathf::from_half(half).to_bits() == value.value()
}

/// Whether `inst`'s single, rounded to a half, is what the ALU rounds to one.
fn rounds_once(inst: &MInst) -> bool {
    match inst.op {
        Op::Add(AddOp::FAdd | AddOp::FSub) | Op::Mul(MulOp::FMul) => {
            is_half(inst.a, inst.unpack[0]) && is_half(inst.b, inst.unpack[1])
        }
        Op::Add(
            AddOp::FRound
            | AddOp::FTrunc
            | AddOp::FFloor
            | AddOp::FCeil
            | AddOp::IToF
            | AddOp::UToF,
        ) => true,
        _ => false,
    }
}

/// The word of a half alone `inst` makes, and the temporary it rounds.
fn rounding(inst: &MInst) -> Option<(u32, u32)> {
    let clear = matches!(inst.b, Some(Src::Imm(value)) if value.value() == 0);
    match (inst.op, inst.dst, inst.a) {
        (Op::Add(AddOp::VfPack), Some(Loc::Temp(into)), Some(Src::Loc(Loc::Temp(of))))
            if clear && inst.unpack[0] == Unpack::None && inst.cond == Cond::Always =>
        {
            Some((into, of))
        }
        _ => None,
    }
}

/// How often each of `temps` temporaries is written, and read.
fn counts(blocks: &[MBlock], temps: usize) -> Result<(Vec<u32>, Vec<u32>), Refusal> {
    let mut written = filled(temps, 0u32)?;
    let mut read = filled(temps, 0u32)?;
    let count = |list: &mut Vec<u32>, loc| match loc {
        Loc::Temp(t) => match list.get_mut(t as usize) {
            Some(slot) => {
                *slot = slot.saturating_add(1);
                Ok(())
            }
            None => Err(Refusal::Malformed),
        },
        _ => Ok(()),
    };
    for inst in blocks.iter().flat_map(|block| &block.insts) {
        inst.reads().try_for_each(|loc| count(&mut read, loc))?;
        inst.dst.map_or(Ok(()), |loc| count(&mut written, loc))?;
    }
    Ok((written, read))
}

/// Each half in `blocks` rounded where it is computed, where nothing else reads
/// what is rounded.
pub(super) fn round_in_place(blocks: &mut [MBlock], temps: &[TempInfo]) -> Result<(), Refusal> {
    let (written, read) = counts(blocks, temps.len())?;
    let times = |list: &[u32], t: u32| list.get(t as usize).copied().unwrap_or(0);
    // Where in the block being gone through each temporary is written.
    let mut place = filled(temps.len(), (NONE, NONE))?;
    for (at, block) in blocks.iter_mut().enumerate() {
        let mut found: Vec<(usize, Rounded)> = Vec::new();
        let mut gone: Vec<usize> = Vec::new();
        for (k, inst) in block.insts.iter().enumerate() {
            if let Some((into, of)) = rounding(inst) {
                let alone =
                    times(&written, into) == 1 && times(&written, of) == 1 && times(&read, of) == 1;
                let made = place
                    .get(of as usize)
                    .filter(|&&(block, _)| alone && block == at);
                let source = made.and_then(|&(_, k)| Some((k, block.insts.get(k)?)));
                if let Some((from, over)) = source
                    .and_then(|(k, source)| Some((k, over(source, temps, |t| times(&read, t))?)))
                {
                    push(&mut found, (from, Rounded { into, over }))?;
                    push(&mut gone, k)?;
                    continue;
                }
            }
            if let Some(Loc::Temp(t)) = inst.dst {
                *place.get_mut(t as usize).ok_or(Refusal::Malformed)? = (at, k);
            }
        }
        if found.is_empty() {
            continue;
        }
        found.sort_unstable_by_key(|&(from, _)| from);
        let mut out = Vec::new();
        out.try_reserve_exact(block.insts.len())
            .map_err(|_| Refusal::OutOfMemory)?;
        let mut found = found.into_iter().peekable();
        let mut gone = gone.into_iter().peekable();
        for (k, inst) in block.insts.iter().enumerate() {
            if gone.next_if_eq(&k).is_some() {
                continue;
            }
            match found.next_if(|&(from, _)| from == k) {
                Some((_, rounded)) => {
                    for step in rounded.of(inst) {
                        push(&mut out, step)?;
                    }
                }
                None => push(&mut out, *inst)?,
            }
        }
        block.insts = out;
    }
    Ok(())
}

/// What a word starts as that `inst`'s result, rounded, is written into: a half
/// it alone reads, whose register the word then takes; or nought, where that
/// takes the multiply ALU what rounding takes the add ALU. `None` where
/// rounding it apart is as good, or is another half.
fn over(inst: &MInst, temps: &[TempInfo], read: impl Fn(u32) -> u32) -> Option<Src> {
    if !rounds_once(inst) || inst.cond != Cond::Always || inst.writes_flags() {
        return None;
    }
    let operands = [(inst.a, inst.unpack[0]), (inst.b, inst.unpack[1])];
    let named = |t: u32| {
        let same = |&&(src, _): &&(Option<Src>, Unpack)| src == Some(Src::Loc(Loc::Temp(t)));
        operands.iter().filter(same).count()
    };
    let last = operands.iter().find_map(|&(src, unpack)| match src {
        Some(Src::Loc(Loc::Temp(t)))
            if unpack == Unpack::L
                && temps
                    .get(t as usize)
                    .is_some_and(|info| info.holds == Value::Half)
                && u32::try_from(named(t)).is_ok_and(|named| read(t) == named) =>
        {
            Some(Src::Loc(Loc::Temp(t)))
        }
        _ => None,
    });
    match (last, inst.op) {
        (Some(_), _) => last,
        (None, Op::Add(_)) => imm(0).ok().map(Src::Imm),
        (None, _) => None,
    }
}

impl Rounded {
    /// `inst` written as a half into its word: the word started, then the half
    /// written over its low half, what it starts as read from there, so that
    /// the two may share a register.
    fn of(self, inst: &MInst) -> [MInst; 2] {
        let into = Loc::Temp(self.into);
        let start = MInst::alu(Op::Mul(MulOp::Mov), Some(into), Some(self.over), None);
        let from = |src: Option<Src>| {
            if src == Some(self.over) && matches!(self.over, Src::Loc(_)) {
                Some(Src::Loc(into))
            } else {
                src
            }
        };
        let half = MInst {
            dst: Some(into),
            pack: Pack::L,
            a: from(inst.a),
            b: from(inst.b),
            ..*inst
        };
        [start, half]
    }
}

#[cfg(test)]
#[path = "halves_tests.rs"]
mod tests;
