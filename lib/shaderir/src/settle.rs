//! What a shader's constants settle once specialization has given them: a choice made by one
//! taken, a product by one and a sum with nought what they are of, a way chosen by one gone,
//! the blocks nothing reaches after dropped, and those only ever run one after another made
//! one.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_codegen::moves::Move;
use tairix_collections::BitVec;

use crate::bounded::{filled, push};
use crate::ir::{Beside, Block, Cmp, Edge, Inst, Num, Op1, Op2, Reg, Shader, Term, VIRTUAL};
use crate::lower::MAX_PROGRAM_INSTRUCTIONS;
use crate::Fault;

/// The virtual words known to hold one constant, whichever way the shader runs: each written
/// before all that reads it.
struct Settled<'s> {
    constants: &'s [u32],
    known: BitVec,
    words: Vec<u32>,
}

/// The most virtual words that are followed, those of the lowest places: what is further on is
/// never known, which is as sound and only slower to run.
const MAX_FOLLOWED: usize = 1 << 20;

/// The times what is settled is gone over: a variable set where a way was never taken holds
/// one constant once that way is gone, which settles more, but seldom another way.
const ROUNDS: usize = 4;

/// What a component of an operation of two operands comes to.
#[derive(Copy, Clone, Eq, PartialEq)]
enum Comes {
    /// What the operation makes of both.
    Made,
    /// The first, or the second.
    First,
    Second,
}

/// What the floating-point `op` makes of two components, each known to hold what is given
/// for it: a shader may not ask that the sign of a nought be kept.
fn comes(op: Op2, a: Option<u32>, b: Option<u32>) -> Comes {
    let one = |word: Option<u32>| word == Some(1.0f32.to_bits());
    let nought = |word: Option<u32>| matches!(word.map(f32::from_bits), Some(0.0));
    match op {
        Op2::FMul | Op2::FDiv if one(b) => Comes::First,
        Op2::FMul if one(a) => Comes::Second,
        Op2::FAdd | Op2::FSub if nought(b) => Comes::First,
        Op2::FAdd if nought(a) => Comes::Second,
        _ => Comes::Made,
    }
}

/// Give `out` each run of the `count` components that `of` answers alike for, and what it
/// does.
fn runs<T: PartialEq>(
    count: u32,
    of: impl Fn(u32) -> T,
    mut out: impl FnMut(T, Range<u32>) -> Result<(), Fault>,
) -> Result<(), Fault> {
    let mut from = 0;
    while from < count {
        let answer = of(from);
        let to = (from + 1..count)
            .find(|&k| of(k) != answer)
            .unwrap_or(count);
        out(answer, from..to)?;
        from = to;
    }
    Ok(())
}

/// The Boolean operation `op` of what is known of its two operands.
fn both(op: Op2, a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (op, a, b) {
        (Op2::LogicalAnd, Some(false), _) | (Op2::LogicalAnd, _, Some(false)) => Some(false),
        (Op2::LogicalOr, Some(true), _) | (Op2::LogicalOr, _, Some(true)) => Some(true),
        (Op2::LogicalAnd, Some(a), Some(b)) => Some(a && b),
        (Op2::LogicalOr, Some(a), Some(b)) => Some(a || b),
        (Op2::LogicalEqual, Some(a), Some(b)) => Some(a == b),
        (Op2::LogicalNotEqual, Some(a), Some(b)) => Some(a != b),
        _ => None,
    }
}

/// How words compare as `op` says, but as floats.
fn compared(op: Cmp, a: u32, b: u32) -> Option<bool> {
    let (x, y) = (a.cast_signed(), b.cast_signed());
    Some(match op {
        Cmp::IEqual => a == b,
        Cmp::INotEqual => a != b,
        Cmp::UGreater => a > b,
        Cmp::UGreaterEqual => a >= b,
        Cmp::ULess => a < b,
        Cmp::ULessEqual => a <= b,
        Cmp::SGreater => x > y,
        Cmp::SGreaterEqual => x >= y,
        Cmp::SLess => x < y,
        Cmp::SLessEqual => x <= y,
        Cmp::Float { .. } => return None,
    })
}

impl Settled<'_> {
    /// The word at `reg`, where it is settled.
    fn word(&self, reg: Reg) -> Option<u32> {
        if reg.is_constant() {
            return self.constants.get(reg.slot() as usize).copied();
        }
        let at = reg.slot().checked_sub(VIRTUAL)? as usize;
        let word = self.words.get(at).copied();
        word.filter(|_| self.known.get(at) == Some(true))
    }

    fn truth(&self, reg: Reg) -> Option<bool> {
        self.word(reg).map(|word| word != 0)
    }

    /// Each of `count` words from `dst` on known to be what `of` answers for its place.
    fn learn(&mut self, dst: Reg, count: u32, of: impl Fn(&Self, u32) -> Option<u32>) {
        for k in 0..count {
            let at = dst.at(k).slot().checked_sub(VIRTUAL);
            if let (Some(at), Some(word)) = (at, of(self, k)) {
                if let Some(held) = self.words.get_mut(at as usize) {
                    *held = word;
                    self.known.set(at as usize, true);
                }
            }
        }
    }

    /// Nothing known of what `inst` writes: a composite's word may be written again over
    /// the whole it was copied with.
    fn forget(&mut self, inst: Inst, beside: Beside<'_>) {
        inst.names(beside, &mut |reg, named| {
            if let Some(at) = reg.slot().checked_sub(VIRTUAL).filter(|_| named.written) {
                let end = (at as usize + named.words as usize).min(self.words.len());
                self.known.set_range(at as usize..end, false);
            }
        });
    }

    /// What `inst` makes learnt, where it is settled.
    fn learn_of(&mut self, inst: Inst) {
        match inst {
            Inst::Copy { dst, src, words } => {
                self.learn(dst, words, |held, k| held.word(src.at(k)));
            }
            Inst::Map1 {
                op: Op1::LogicalNot,
                count,
                dst,
                a,
                ..
            } => self.learn(dst, count, |held, k| Some(u32::from(!held.truth(a.at(k))?))),
            Inst::Map2 {
                op,
                num: Num::Bool,
                count,
                dst,
                a,
                b,
            } => self.learn(dst, count, |held, k| {
                both(op, held.truth(a.at(k)), held.truth(b.at(k))).map(u32::from)
            }),
            Inst::Compare {
                op,
                num: Num::I32,
                count,
                dst,
                a,
                b,
            } => self.learn(dst, count, |held, k| {
                compared(op, held.word(a.at(k))?, held.word(b.at(k))?).map(u32::from)
            }),
            _ => {}
        }
    }

    /// What `inst` is once each choice it makes is taken where that is settled and what it
    /// does nothing to is copied, a component or a run of them at a time, each given to `out`
    /// in turn.
    fn simpler(
        &self,
        inst: Inst,
        mut out: impl FnMut(Inst) -> Result<(), Fault>,
    ) -> Result<(), Fault> {
        if let Inst::Select {
            dst,
            cond,
            a,
            b,
            words,
            per,
        } = inst
        {
            let count = words.checked_div(per).ok_or(Fault::Malformed)?;
            let of = |k: u32| self.truth(cond.at(k));
            return runs(count, of, |first, run| {
                let (from, words) = (run.start * per, (run.end - run.start) * per);
                let [dst, a, b] = [dst, a, b].map(|reg| reg.at(from));
                out(match first {
                    Some(first) => Inst::Copy {
                        dst,
                        src: if first { a } else { b },
                        words,
                    },
                    None => Inst::Select {
                        dst,
                        cond: cond.at(run.start),
                        a,
                        b,
                        words,
                        per,
                    },
                })
            });
        }
        let Inst::Map2 {
            op,
            num: num @ Num::F32,
            count,
            dst,
            a,
            b,
        } = inst
        else {
            return out(inst);
        };
        let of = |k: u32| comes(op, self.word(a.at(k)), self.word(b.at(k)));
        runs(count, of, |comes, run| {
            let words = run.end - run.start;
            let [dst, a, b] = [dst, a, b].map(|reg| reg.at(run.start));
            let copy = |src: Reg| Inst::Copy { dst, src, words };
            out(match comes {
                Comes::First => copy(a),
                Comes::Second => copy(b),
                Comes::Made => Inst::Map2 {
                    op,
                    num,
                    count: words,
                    dst,
                    a,
                    b,
                },
            })
        })
    }

    /// The edge every lane leaves by `term` along, where it chooses among several by what
    /// is settled.
    fn way(&self, term: &mut Term) -> Option<Edge> {
        let nowhere = Edge {
            target: 0,
            copies: Vec::new(),
        };
        let edge = match term {
            Term::Conditional { cond, then, other } => {
                if self.truth(*cond)? {
                    then
                } else {
                    other
                }
            }
            Term::Switch {
                selector,
                wide,
                edges,
                cases,
                default,
            } => {
                let high = if *wide { self.word(selector.at(1))? } else { 0 };
                let held = u64::from(high) << 32 | u64::from(self.word(*selector)?);
                // The cases are in the order of their literals.
                let case = cases.binary_search_by_key(&held, |&(literal, _)| literal);
                let case = case.ok().and_then(|at| cases.get(at));
                edges.get_mut(case.map_or(*default, |&(_, edge)| edge) as usize)?
            }
            Term::Branch(_) | Term::Barrier(_) | Term::Exit | Term::Kill => return None,
        };
        Some(core::mem::replace(edge, nowhere))
    }
}

impl Shader {
    /// Take each choice its constants make, and drop what is then never run.
    ///
    /// # Errors
    ///
    /// [`Fault::Malformed`] for a guarantee of lowering's found broken, and
    /// [`Fault::OutOfMemory`] where the memory it needs could not be had.
    pub(crate) fn settle(&mut self) -> Result<(), Fault> {
        for _ in 0..ROUNDS {
            let chose = self.settled()?;
            if chose {
                self.drop_unreached()?;
            }
            self.join()?;
            if !chose {
                break;
            }
        }
        Ok(())
    }

    /// What its constants settle settled once over, and whether a way was chosen.
    fn settled(&mut self) -> Result<bool, Fault> {
        let words = self.virtual_words() as usize;
        let words = words.min(MAX_FOLLOWED);
        let mut settled = Settled {
            constants: &self.constants,
            known: BitVec::try_with_len(words, false).map_err(|_| Fault::OutOfMemory)?,
            words: filled(words, 0)?,
        };
        let beside = Beside {
            steps: &self.steps,
            images: &self.images,
            plans: &self.plans,
        };
        let mut gone = false;
        for block in &mut self.blocks {
            let mut insts = Vec::new();
            for inst in core::mem::take(&mut block.insts) {
                let from = insts.len();
                settled.simpler(inst, |inst| {
                    push(&mut insts, inst, MAX_PROGRAM_INSTRUCTIONS)
                })?;
                for &inst in insts.get(from..).unwrap_or(&[]) {
                    settled.forget(inst, beside);
                    settled.learn_of(inst);
                }
            }
            block.insts = insts;
            if let Some(edge) = settled.way(&mut block.term) {
                block.term = Term::Branch(edge);
                gone = true;
            }
        }
        Ok(gone)
    }

    /// Make one of each block and the next where the lanes only ever go from the one to the
    /// other, what the edge between them copies among its instructions.
    fn join(&mut self) -> Result<(), Fault> {
        let mut entered = filled(self.blocks.len(), 0u32)?;
        for edge in self.blocks.iter().flat_map(|block| block.term.edges()) {
            let entered = entered.get_mut(edge.target as usize);
            *entered.ok_or(Fault::Malformed)? += 1;
        }
        // A loop goes round whole blocks: its first is entered again, and its last left so.
        for lp in &self.loops {
            for at in [lp.header, lp.end + 1] {
                if let Some(entered) = entered.get_mut(at as usize) {
                    *entered += 1;
                }
            }
        }
        let mut places = Vec::new();
        let mut joined: Vec<Block> = Vec::new();
        for (at, mut block) in (0u32..).zip(core::mem::take(&mut self.blocks)) {
            let alone = entered.get(at as usize) == Some(&1);
            let last = joined.last_mut().filter(|last| {
                alone && matches!(&last.term, Term::Branch(edge) if edge.target == at)
            });
            if let Some(last) = last {
                for Move { to, from, words } in last.term.edges().flat_map(|edge| &edge.copies) {
                    let copy = Inst::Copy {
                        dst: *to,
                        src: *from,
                        words: *words,
                    };
                    push(&mut last.insts, copy, MAX_PROGRAM_INSTRUCTIONS)?;
                }
                let more = last.insts.try_reserve(block.insts.len());
                more.map_err(|_| Fault::OutOfMemory)?;
                last.insts.append(&mut block.insts);
                last.term = block.term;
            } else {
                push(&mut joined, block, MAX_PROGRAM_INSTRUCTIONS)?;
            }
            let place = u32::try_from(joined.len() - 1).map_err(|_| Fault::Budget)?;
            push(&mut places, place, MAX_PROGRAM_INSTRUCTIONS)?;
        }
        self.blocks = joined;
        let place = |at: u32| places.get(at as usize).copied().ok_or(Fault::Malformed);
        for lp in &mut self.loops {
            (lp.header, lp.end) = (place(lp.header)?, place(lp.end)?);
        }
        for block in &mut self.blocks {
            for edge in block.term.edges_mut() {
                edge.target = place(edge.target)?;
            }
        }
        Ok(())
    }

    /// Drop each block no edge leads to any more, and each loop nothing goes round.
    fn drop_unreached(&mut self) -> Result<(), Fault> {
        // Every edge but a loop's back to its header leads forward, so one pass finds all.
        let mut reached = filled(self.blocks.len(), false)?;
        if let Some(first) = reached.first_mut() {
            *first = true;
        }
        for (at, block) in self.blocks.iter().enumerate() {
            if reached.get(at) == Some(&true) {
                for edge in block.term.edges() {
                    *reached
                        .get_mut(edge.target as usize)
                        .ok_or(Fault::Malformed)? = true;
                }
            }
        }
        let mut places = Vec::new();
        places
            .try_reserve_exact(reached.len())
            .map_err(|_| Fault::OutOfMemory)?;
        let mut kept = 0u32;
        for &reached in &reached {
            places.push(reached.then_some(kept));
            kept += u32::from(reached);
        }
        let place = |at: u32| places.get(at as usize).copied().flatten();
        let blocks = &self.blocks;
        self.loops.retain(|lp| {
            let end = blocks
                .get(lp.end as usize)
                .filter(|_| place(lp.end).is_some());
            end.is_some_and(|end| end.term.edges().any(|edge| edge.target == lp.header))
        });
        for lp in &mut self.loops {
            lp.header = place(lp.header).ok_or(Fault::Malformed)?;
            lp.end = place(lp.end).ok_or(Fault::Malformed)?;
        }
        let mut reached = reached.into_iter();
        self.blocks.retain(|_| reached.next() == Some(true));
        for edge in self
            .blocks
            .iter_mut()
            .flat_map(|block| block.term.edges_mut())
        {
            edge.target = place(edge.target).ok_or(Fault::Malformed)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "settle_tests.rs"]
mod tests;
