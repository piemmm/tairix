//! Copies forwarded: whatever reads a temporary that only holds what another
//! place does reads that place, and an operation reading the single a half is, or
//! a single's magnitude, reads the half or the single so; and each operation made
//! what it then comes to ([`folds`]). Selection copies wherever the IR names one
//! value twice — an input's word as a shader loads it, a result as its register
//! takes it — and unpacks a half wherever one is named; the copies nothing reads
//! any more are dropped as dead.
//!
//! A temporary is one value where one instruction writes it, whole, or a run of
//! them in one block none of which it is read among: the IR's values are, and
//! what lanes write apart is not. Its reads are reached only through its
//! writers, and so through its source's, which no path runs again between the
//! two. Any other is a variable, and holds what it is given of one value or a
//! constant as far as its next write in the block or those fallen into from it;
//! or, given to the running lanes alone, for them and as long as they run
//! ([`Turns`]).

use alloc::vec::Vec;

use super::folds::{self, Comes, Known};
use super::mach::{writers, Loc, MBlock, MInst, Op, Sig, Src};
use super::math::{MAGNITUDE, SIGN};
use super::narrow::{HIGH_HALF, LOW_HALF};
use super::select::{literal, TempInfo, Value};
use super::turns::Turns;
use super::{filled, imm, push, Refusal};
use crate::program::Uniform;
use crate::qpu::{AddOp, Cond, MulOp, Pack, SmallImm, Unpack};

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

/// A temporary as an operand reads it.
type Read = (u32, Unpack);

/// What reading a temporary may read in its place.
#[derive(Copy, Clone, Default)]
struct Held {
    /// The place that holds the same word.
    same: Option<Src>,
    /// The half it holds, its high half clear.
    half: Option<Read>,
    /// The half it is the single of.
    single: Option<Read>,
    /// The single it is the magnitude of, and the one it is the negation of.
    size: Option<Read>,
    negates: Option<Read>,
    /// How long that is known, where it is a variable.
    within: Option<Within>,
}

/// How long a variable is known to hold what it was given.
#[derive(Copy, Clone, Eq, PartialEq)]
enum Within {
    /// Within a region, in every lane.
    Region(u32),
    /// Within a turn, in the lanes running.
    Turn(u32),
}

/// Whether each of `temps` is one value once it is written, and may be read wherever it is:
/// what lives in accumulators alone is read where selection reads it and no later.
pub(super) fn settled(blocks: &[MBlock], temps: &[TempInfo]) -> Result<Vec<bool>, Refusal> {
    let mut written = filled(temps.len(), Written::Never)?;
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
    let mut settled = filled(temps.len(), false)?;
    for ((settled, written), temp) in settled.iter_mut().zip(written).zip(temps) {
        *settled = matches!(written, Written::Unread(_) | Written::Read) && !temp.kept.briefly();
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
    let otherwise = match unpack {
        Unpack::None if reads_halves(inst, k) && held.single.is_some() => held.single,
        Unpack::None if folds::reads_magnitudes(inst, k) => held.size,
        Unpack::L => held.half,
        _ => None,
    };
    let (src, unpack) = match (otherwise, held.same) {
        (Some((t, unpack)), _) => (Src::Loc(Loc::Temp(t)), unpack),
        // One instruction names one small immediate, whole.
        (None, Some(Src::Imm(_))) if unpack != Unpack::None => return None,
        (None, Some(src)) => (src, unpack),
        (None, None) => return None,
    };
    let other = if k == 0 { inst.b } else { inst.a };
    let two = matches!((src, other), (Src::Imm(x), Some(Src::Imm(y))) if x != y);
    (!two && takes(inst, k, (src, unpack))).then_some((src, unpack))
}

/// Whether operand `k` of `inst` may be `operand`, as far as the other goes: the greater of
/// two is told from the lesser by their order, so of one twice there is none.
pub(super) fn takes(inst: &MInst, k: usize, (src, unpack): (Src, Unpack)) -> bool {
    let other = if k == 0 { inst.b } else { inst.a };
    inst.op != Op::Add(AddOp::FMax) || other != Some(src) || inst.unpack[1 - k] != unpack
}

/// The word a place holds where that is a constant, whole.
fn constant(src: Option<Src>, temps: &[TempInfo]) -> Option<u32> {
    src.and_then(|src| literal(src, temps))
}

fn temp_of(src: Option<Src>) -> Option<u32> {
    src.and_then(Src::temp)
}

/// Whether all that reads each temporary takes what it holds negated as readily, and
/// something does: sums, and copies, products and differences whose own readers all do.
/// `once` tells which are written by one instruction, whole.
fn turned(blocks: &[MBlock], once: &[bool]) -> Result<Vec<bool>, Refusal> {
    let mut read = filled(once.len(), false)?;
    let mut turned = filled(once.len(), true)?;
    for inst in blocks
        .iter()
        .rev()
        .flat_map(|block| block.insts.iter().rev())
    {
        let plain = inst.pack == Pack::None && inst.sig == Sig::None && !inst.writes_flags();
        // What is read before it is made, as a loop has it, is made more than once.
        let passed = inst.cond == Cond::Always
            && inst.dst.and_then(Loc::temp).is_some_and(|dst| {
                let held = |of: &[bool]| of.get(dst as usize) == Some(&true);
                held(once) && held(&read) && held(&turned)
            });
        let same = inst.a == inst.b;
        for (k, t) in [inst.a, inst.b].into_iter().map(temp_of).enumerate() {
            let Some(t) = t else {
                continue;
            };
            let takes = inst.unpack[k] == Unpack::None
                && match inst.op {
                    Op::Add(AddOp::FAdd) => !same || passed,
                    Op::Add(AddOp::FSub) => k == 1 || passed,
                    // A square is the same of either.
                    Op::Mul(MulOp::FMul) => same || passed,
                    Op::Mul(MulOp::Mov) => passed,
                    _ => false,
                };
            *turned.get_mut(t as usize).ok_or(Refusal::Malformed)? &= plain && takes;
            *read.get_mut(t as usize).ok_or(Refusal::Malformed)? = true;
        }
    }
    for ((turned, read), once) in turned.iter_mut().zip(read).zip(once) {
        *turned &= read && *once;
    }
    Ok(turned)
}

/// The program gone over in its order, and what each of its temporaries holds as it goes.
struct Forwarding<'t> {
    temps: &'t mut Vec<TempInfo>,
    /// Which are one value, which of those one instruction writes, and which may be made the
    /// negation of what they were.
    settled: Vec<bool>,
    once: Vec<bool>,
    turned: Vec<bool>,
    held: Vec<Held>,
    /// Where the walk is.
    turns: Turns,
}

impl Forwarding<'_> {
    fn one(&self, t: u32) -> bool {
        self.settled.get(t as usize) == Some(&true)
    }

    /// Whether `t` is a variable: what lives in accumulators alone is neither, nor the
    /// execute register, which the lanes not running are told by.
    fn variable(&self, t: u32) -> bool {
        let temp = self.temps.get(t as usize);
        let brief = temp.is_none_or(|temp| temp.kept.briefly());
        !self.one(t) && !brief && !self.turns.is_exec(t)
    }

    fn held(&self, src: Option<Src>) -> Held {
        let held = temp_of(src).and_then(|t| self.held.get(t as usize));
        let here = |held: &&Held| match held.within {
            None => true,
            Some(Within::Region(region)) => region == self.turns.region(),
            Some(Within::Turn(turn)) => turn == self.turns.turn(),
        };
        held.filter(here).copied().unwrap_or_default()
    }

    /// What `from` reads read of `into` in its place, as late as it was.
    fn instead(&mut self, from: Option<Src>, into: Option<Src>) -> Result<(), Refusal> {
        let (Some(from), Some(into)) = (temp_of(from), temp_of(into)) else {
            return Ok(());
        };
        let late = self.temps.get(from as usize).is_some_and(|of| of.late);
        let into = self.temps.get_mut(into as usize);
        into.ok_or(Refusal::Malformed)?.late |= late;
        Ok(())
    }

    /// Each operand of `inst` read where what it holds is.
    fn reads(&mut self, inst: &mut MInst) -> Result<(), Refusal> {
        for k in 0..2 {
            let from = if k == 0 { inst.a } else { inst.b };
            let known = self.held(from);
            let Some((src, unpack)) = instead(inst, k, &known) else {
                continue;
            };
            if let (Src::Loc(Loc::Temp(s)), Some(t)) = (src, temp_of(from)) {
                self.instead(from, Some(src))?;
                let holds = self.temps.get(t as usize).map(|of| of.holds);
                if known.same == Some(src) && holds == Some(Value::Half) {
                    let into = self.temps.get_mut(s as usize);
                    into.ok_or(Refusal::Malformed)?.holds = Value::Half;
                }
            }
            *(if k == 0 { &mut inst.a } else { &mut inst.b }) = Some(src);
            inst.unpack[k] = unpack;
            if inst.op == Op::Mul(MulOp::Mov) && unpack != Unpack::None {
                inst.op = Op::Mul(MulOp::FMov);
            }
        }
        Ok(())
    }

    /// `inst` made what it comes to, and what has to follow it.
    fn folded(&mut self, inst: &mut MInst) -> Result<Option<MInst>, Refusal> {
        let known = [0, 1].map(|k| {
            let (src, unpack) = ([inst.a, inst.b][k], inst.unpack[k]);
            let whole = unpack == Unpack::None;
            let negates = self.held(src).negates.filter(|_| whole);
            Known {
                word: constant(src, self.temps).filter(|_| whole),
                negates: negates.map(|(t, unpack)| (Src::Loc(Loc::Temp(t)), unpack)),
            }
        });
        let dst = inst.dst.and_then(Loc::temp);
        let once = dst.filter(|&dst| self.once.get(dst as usize) == Some(&true));
        let turned = once.is_some_and(|dst| self.turned.get(dst as usize) == Some(&true));
        let (to, negated) = match folds::fold(inst, known, turned) {
            Comes::Same => return Ok(None),
            Comes::To(to) => (to, None),
            Comes::Negated(to) => (to, dst),
            Comes::Word(word) => {
                if let Some(value) = SmallImm::of_value(word) {
                    let of = Some(Src::Imm(value));
                    let to = MInst::alu(Op::Mul(MulOp::Mov), inst.dst, of, None);
                    *inst = MInst {
                        cond: inst.cond,
                        ..to
                    };
                } else if let Some(dst) = once {
                    let constant = Uniform::Constant(word);
                    *inst = MInst::signal(Sig::LdUnif(constant), inst.dst);
                    let info = self.temps.get_mut(dst as usize);
                    info.ok_or(Refusal::Malformed)?.remat = Some(constant);
                }
                return Ok(None);
            }
        };
        for from in [inst.a, inst.b] {
            for into in [to.a, to.b] {
                self.instead(from, into)?;
            }
        }
        *inst = to;
        let Some(dst) = negated else {
            return Ok(None);
        };
        let whole = u32::try_from(self.temps.len()).map_err(|_| Refusal::Budget)?;
        push(self.temps, TempInfo::default())?;
        push(&mut self.settled, true)?;
        push(&mut self.once, true)?;
        push(&mut self.turned, false)?;
        push(&mut self.held, Held::default())?;
        inst.dst = Some(Loc::Temp(whole));
        Ok(Some(MInst::alu(
            Op::Add(AddOp::FSub),
            Some(Loc::Temp(dst)),
            Some(Src::Imm(imm(0)?)),
            Some(Src::Loc(Loc::Temp(whole))),
        )))
    }

    /// What `inst` leaves its result holding noted.
    fn notes(&mut self, inst: &MInst) -> Result<(), Refusal> {
        let Some(Loc::Temp(t)) = inst.dst else {
            return Ok(());
        };
        let within = match self.turns.guarding(inst) {
            Some(turn) => Some(Within::Turn(turn)),
            None if !inst.writes_partly() => Some(Within::Region(self.turns.region())),
            None => None,
        };
        let holds = if self.one(t) && !inst.writes_partly() {
            self.holding(inst)
        } else if within.is_some() && inst.moves() && self.variable(t) {
            Held {
                same: self.moved(inst),
                within,
                ..Held::default()
            }
        } else {
            Held::default()
        };
        *self.held.get_mut(t as usize).ok_or(Refusal::Malformed)? = holds;
        Ok(())
    }

    /// What `inst`, which moves its operand, moves, where that is a constant or one value.
    fn moved(&self, inst: &MInst) -> Option<Src> {
        let steady = |t: u32| self.one(t);
        inst.a.filter(|src| match src {
            Src::Imm(_) => true,
            Src::Loc(loc) => loc.temp().is_some_and(steady),
        })
    }

    /// What `inst`, its operands forwarded, leaves its result holding.
    fn holding(&self, inst: &MInst) -> Held {
        let temp = |src: Option<Src>| temp_of(src).filter(|&t| self.one(t));
        let is = |src: Option<Src>, word: u32| constant(src, self.temps) == Some(word);
        let (a, b) = (temp(inst.a), temp(inst.b));
        let half = |t: Option<u32>, which| Held {
            half: t.map(|t| (t, which)),
            ..Held::default()
        };
        if inst.copies() {
            let of = self.held(inst.a);
            return Held {
                same: self.moved(inst),
                half: a.and(of.half),
                ..Held::default()
            };
        }
        if inst.writes_flags() {
            return Held::default();
        }
        match inst.op {
            Op::Mul(MulOp::FMov) => match inst.unpack[0] {
                which @ (Unpack::L | Unpack::H) => Held {
                    single: a.map(|t| (t, which)),
                    ..Held::default()
                },
                Unpack::Abs => Held {
                    size: a.map(|t| (t, Unpack::Abs)),
                    ..Held::default()
                },
                _ => Held::default(),
            },
            Op::Add(AddOp::And) if is(inst.b, LOW_HALF) => half(a, Unpack::L),
            Op::Add(AddOp::Shr) if is(inst.b, HIGH_HALF) => half(a, Unpack::H),
            Op::Add(AddOp::And) if is(inst.b, MAGNITUDE) => Held {
                size: a.map(|t| (t, Unpack::Abs)),
                ..Held::default()
            },
            Op::Add(AddOp::Xor) if is(inst.b, SIGN) => Held {
                negates: a.map(|t| (t, Unpack::None)),
                ..Held::default()
            },
            Op::Add(AddOp::FSub) if is(inst.a, 0) => Held {
                negates: b.map(|t| (t, inst.unpack[1])),
                ..Held::default()
            },
            _ => Held::default(),
        }
    }
}

/// Every read in `blocks` of a copy forwarded to what it copies, of a half's single to the
/// half and of a magnitude to what it is of, and each operation made what it comes to then;
/// `exec` is their execute register.
pub(super) fn forward(
    blocks: &mut [MBlock],
    temps: &mut Vec<TempInfo>,
    exec: Option<u32>,
) -> Result<(), Refusal> {
    let settled = settled(blocks, temps)?;
    let writes = writers(blocks, temps.len())?;
    let mut once = filled(temps.len(), false)?;
    for ((once, writes), settled) in once.iter_mut().zip(writes).zip(&settled) {
        *once = writes == 1 && *settled;
    }
    // What each temporary of one value holds is written before it is read, so one of another
    // holds what that one did.
    let mut forwarding = Forwarding {
        turned: turned(blocks, &once)?,
        held: filled(temps.len(), Held::default())?,
        settled,
        once,
        turns: Turns::of(blocks, exec)?,
        temps,
    };
    for (at, block) in blocks.iter_mut().enumerate() {
        forwarding.turns.enter(at);
        let mut kept = Vec::new();
        for mut inst in core::mem::take(&mut block.insts) {
            forwarding.reads(&mut inst)?;
            let then = forwarding.folded(&mut inst)?;
            for inst in [Some(inst), then].into_iter().flatten() {
                forwarding.notes(&inst)?;
                forwarding.turns.past(&inst);
                push(&mut kept, inst)?;
            }
        }
        block.insts = kept;
    }
    Ok(())
}

#[cfg(test)]
#[path = "copies_tests.rs"]
mod tests;
