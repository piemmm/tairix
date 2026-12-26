//! Copies forwarded: whatever reads a temporary that only holds what another
//! place does reads that place, and an operation reading the single a half is
//! reads the half. Selection copies wherever the IR names one value twice — an
//! input's word as a shader loads it, a result as its register takes it — and
//! unpacks a half wherever one is named; the copies nothing reads any more are
//! dropped as dead.
//!
//! A temporary is one value where one instruction writes it, whole, or a run of
//! them in one block none of which it is read among: the IR's values are, and
//! what lanes write apart is not. Its reads are reached only through its
//! writers, and so through its source's, which no path runs again between the
//! two.

use alloc::vec::Vec;

use super::mach::{Loc, MBlock, MInst, Op, Src};
use super::narrow::{HIGH_HALF, LOW_HALF};
use super::select::{TempInfo, Value};
use super::{filled, Refusal};
use crate::program::Uniform;
use crate::qpu::{AddOp, MulOp, Unpack};

/// How a temporary is written, as far as it matters.
#[derive(Copy, Clone, Eq, PartialEq)]
enum Written {
    Never,
    /// Whole, then in part, in the block of this place, and not yet read.
    Unread(usize),
    /// So, and read since.
    Read,
    /// Otherwise.
    Again,
}

/// A half of a temporary: which, as an operand reads it.
type Half = (u32, Unpack);

/// What reading a temporary may read in its place.
#[derive(Copy, Clone, Default)]
struct Held {
    /// The place that holds the same word.
    same: Option<Src>,
    /// The half it holds, its high half clear.
    half: Option<Half>,
    /// The half it is the single of.
    single: Option<Half>,
}

/// Whether each of `temps` temporaries is one value once it is written.
fn settled(blocks: &[MBlock], temps: usize) -> Result<Vec<bool>, Refusal> {
    let mut written = filled(temps, Written::Never)?;
    for (at, inst) in blocks
        .iter()
        .enumerate()
        .flat_map(|(at, block)| block.insts.iter().map(move |inst| (at, inst)))
    {
        for loc in inst.reads() {
            if let Loc::Temp(t) = loc {
                let slot = written.get_mut(t as usize).ok_or(Refusal::Malformed)?;
                if matches!(slot, Written::Unread(_)) {
                    *slot = Written::Read;
                }
            }
        }
        if let Some(Loc::Temp(t)) = inst.dst {
            let slot = written.get_mut(t as usize).ok_or(Refusal::Malformed)?;
            *slot = match *slot {
                Written::Never if !inst.writes_partly() => Written::Unread(at),
                Written::Unread(first) if first == at => Written::Unread(at),
                _ => Written::Again,
            };
        }
    }
    let mut settled = filled(temps, false)?;
    for (settled, written) in settled.iter_mut().zip(written) {
        *settled = matches!(written, Written::Unread(_) | Written::Read);
    }
    Ok(settled)
}

/// Whether operand `k` of `inst` may be read as the single a half is.
fn reads_halves(inst: &MInst, k: usize) -> bool {
    match inst.op {
        Op::Add(
            AddOp::FAdd | AddOp::FSub | AddOp::FMin | AddOp::FMax | AddOp::FCmp | AddOp::VfPack,
        )
        | Op::Mul(MulOp::FMul) => true,
        Op::Add(
            AddOp::FRound
            | AddOp::FToIn
            | AddOp::FTrunc
            | AddOp::FToIz
            | AddOp::FFloor
            | AddOp::FToUz
            | AddOp::FCeil
            | AddOp::FDx
            | AddOp::FDy,
        )
        | Op::Mul(MulOp::FMov) => k == 0,
        // As a float's it answers no flags.
        Op::Mul(MulOp::Mov) => k == 0 && !inst.writes_flags(),
        _ => false,
    }
}

/// What operand `k` of `inst`, a temporary holding `held`, reads instead, if
/// anything: where, and how.
fn instead(inst: &MInst, k: usize, held: &Held) -> Option<(Src, Unpack)> {
    let unpack = inst.unpack[k];
    let half = match unpack {
        Unpack::None if reads_halves(inst, k) => held.single,
        Unpack::L => held.half,
        _ => None,
    };
    let (src, unpack) = match (half, held.same) {
        (Some((t, unpack)), _) => (Src::Loc(Loc::Temp(t)), unpack),
        // One instruction names one small immediate, whole.
        (None, Some(Src::Imm(_))) if unpack != Unpack::None => return None,
        (None, Some(src)) => (src, unpack),
        (None, None) => return None,
    };
    let other = if k == 0 { inst.b } else { inst.a };
    let two = matches!((src, other), (Src::Imm(x), Some(Src::Imm(y))) if x != y);
    // The greater of two is told from the lesser by their order, so of one
    // twice there is none.
    let twice =
        inst.op == Op::Add(AddOp::FMax) && other == Some(src) && inst.unpack[1 - k] == unpack;
    (!two && !twice).then_some((src, unpack))
}

/// Every read in `blocks` of a copy forwarded to what it copies, and of a
/// half's single to the half.
pub(super) fn forward(blocks: &mut [MBlock], temps: &mut [TempInfo]) -> Result<(), Refusal> {
    let mut settled = settled(blocks, temps.len())?;
    // What lives in accumulators alone is read where selection reads it: by a
    // rotation, which reads nothing else, and no later.
    for (settled, temp) in settled.iter_mut().zip(temps.iter()) {
        *settled &= !temp.kept.briefly();
    }
    let one = |t: u32| settled.get(t as usize) == Some(&true);
    // What each temporary of one value holds. What it holds is written before
    // it is read, so one of another holds what that one did.
    let mut held = filled(temps.len(), Held::default())?;
    for inst in blocks.iter_mut().flat_map(|block| &mut block.insts) {
        for k in 0..2 {
            let Some(Src::Loc(Loc::Temp(t))) = (if k == 0 { inst.a } else { inst.b }) else {
                continue;
            };
            let known = held.get(t as usize).ok_or(Refusal::Malformed)?;
            let Some((src, unpack)) = instead(inst, k, known) else {
                continue;
            };
            if let Src::Loc(Loc::Temp(s)) = src {
                let (same, of) = (known.same == Some(src), temps.get(t as usize).copied());
                let of = of.ok_or(Refusal::Malformed)?;
                let into = temps.get_mut(s as usize).ok_or(Refusal::Malformed)?;
                into.late |= of.late;
                if same && of.holds == Value::Half {
                    into.holds = of.holds;
                }
            }
            *(if k == 0 { &mut inst.a } else { &mut inst.b }) = Some(src);
            inst.unpack[k] = unpack;
            if inst.op == Op::Mul(MulOp::Mov) && unpack != Unpack::None {
                inst.op = Op::Mul(MulOp::FMov);
            }
        }
        if let Some(Loc::Temp(t)) = inst.dst {
            let holds = if one(t) && !inst.writes_partly() {
                holding(inst, &held, temps, one)
            } else {
                Held::default()
            };
            *held.get_mut(t as usize).ok_or(Refusal::Malformed)? = holds;
        }
    }
    Ok(())
}

/// What `inst`, its operands forwarded, leaves its result holding: of what
/// `held` says each temporary does, `one` which are one value.
fn holding(inst: &MInst, held: &[Held], temps: &[TempInfo], one: impl Fn(u32) -> bool) -> Held {
    let temp = |src: Option<Src>| match src {
        Some(Src::Loc(Loc::Temp(t))) if one(t) => Some(t),
        _ => None,
    };
    let constant = |src: Option<Src>| match src? {
        Src::Imm(value) => Some(value.value()),
        Src::Loc(Loc::Temp(t)) => match temps.get(t as usize)?.remat {
            Some(Uniform::Constant(word)) => Some(word),
            _ => None,
        },
        Src::Loc(_) => None,
    };
    let half = |t: Option<u32>, which| Held {
        half: t.map(|t| (t, which)),
        ..Held::default()
    };
    if inst.copies() {
        let source = temp(inst.a);
        return Held {
            same: match inst.a {
                Some(value @ Src::Imm(_)) => Some(value),
                _ => source.map(|t| Src::Loc(Loc::Temp(t))),
            },
            half: source.and_then(|t| held.get(t as usize)?.half),
            single: None,
        };
    }
    if inst.writes_flags() {
        return Held::default();
    }
    match inst.op {
        Op::Mul(MulOp::FMov) if matches!(inst.unpack[0], Unpack::L | Unpack::H) => Held {
            single: temp(inst.a).map(|t| (t, inst.unpack[0])),
            ..Held::default()
        },
        Op::Add(AddOp::And) if constant(inst.b) == Some(LOW_HALF) => half(temp(inst.a), Unpack::L),
        Op::Add(AddOp::Shr) if constant(inst.b) == Some(HIGH_HALF) => half(temp(inst.a), Unpack::H),
        _ => Held::default(),
    }
}

#[cfg(test)]
#[path = "copies_tests.rs"]
mod tests;
