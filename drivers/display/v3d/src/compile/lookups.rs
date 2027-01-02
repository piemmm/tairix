//! What the TMU answers asked for together, so the threads switch once for several. Selection
//! issues each lookup, and each load of a binding, as it comes to it and has the lanes wait
//! once what one answers is read; but one waits for no other, save those it is worked out of.
//! So each run of a block that writes no memory but a lane's own goes by how many of them
//! deep its instructions lie: what those there are worked out of, and then the rest.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_shaderir::ir::{Inst, Root, Shader, VIRTUAL};

use super::select::looks_up;
use super::{filled, push, Refusal};

/// No instruction, and no link.
const NONE: u32 = u32::MAX;

/// The most words that the instructions of runs name and are gone over: each run past it
/// keeps its order, which is as right and only waits more.
const MAX_NAMED: usize = 1 << 24;

/// What an instruction is to the others of its run.
#[derive(Clone)]
enum Kind {
    /// A lookup, or a load of a binding: what the TMU answers.
    Lookup,
    /// Any other that reads and writes no more than registers.
    Plain,
    /// A load or store of these of a lane's own words.
    Own { words: Range<u32>, written: bool },
    /// What keeps its place, and so ends the run.
    Fixed,
}

/// What of a run reached each word, a register's or a lane's own: what wrote it last, and
/// the newest of a chain of links to those that read it since.
struct Reached {
    writer: Vec<u32>,
    newest: Vec<u32>,
    links: Vec<(u32, u32)>,
    touched: Vec<usize>,
}

impl Reached {
    fn new(words: usize) -> Result<Self, Refusal> {
        Ok(Self {
            writer: filled(words, NONE)?,
            newest: filled(words, NONE)?,
            links: Vec::new(),
            touched: Vec::new(),
        })
    }

    /// The words of a run past forgotten.
    fn forget(&mut self) -> Result<(), Refusal> {
        for word in self.touched.drain(..) {
            *self.writer.get_mut(word).ok_or(Refusal::Malformed)? = NONE;
            *self.newest.get_mut(word).ok_or(Refusal::Malformed)? = NONE;
        }
        self.links.clear();
        Ok(())
    }

    /// `word` named by instruction `i`, which answers in `waits` each it has to come after.
    fn name(
        &mut self,
        (word, written): (usize, bool),
        i: u32,
        waits: &mut Vec<u32>,
    ) -> Result<(), Refusal> {
        let writer = self.writer.get_mut(word).ok_or(Refusal::Malformed)?;
        let newest = self.newest.get_mut(word).ok_or(Refusal::Malformed)?;
        if *writer != NONE {
            push(waits, *writer)?;
        }
        if written {
            let mut link = core::mem::replace(newest, NONE);
            while let Some(&(reader, before)) = self.links.get(link as usize) {
                push(waits, reader)?;
                link = before;
            }
            *writer = i;
        } else {
            let link = u32::try_from(self.links.len()).map_err(|_| Refusal::Budget)?;
            push(&mut self.links, (i, core::mem::replace(newest, link)))?;
        }
        push(&mut self.touched, word)
    }
}

/// The instructions of each of `shader`'s blocks with every run ordered so that the TMU
/// answers more of than one; none of a block that has no such run.
pub(super) fn gathered(shader: &Shader) -> Result<Vec<Vec<Inst>>, Refusal> {
    let registers = shader.virtual_words();
    let mut gathering = Gathering {
        reached: Reached::new(registers as usize + own_words(shader)?)?,
        registers: registers as usize,
        shader,
        named: 0,
    };
    let mut blocks = Vec::new();
    for block in &shader.blocks {
        push(&mut blocks, gathering.block(&block.insts)?)?;
    }
    Ok(blocks)
}

/// How many words a lane holds of its own, those the lanes share among them.
fn own_words(shader: &Shader) -> Result<usize, Refusal> {
    let words = shader.private_words.checked_add(shader.shared_words);
    Ok(words.ok_or(Refusal::Budget)? as usize)
}

struct Gathering<'s> {
    shader: &'s Shader,
    reached: Reached,
    registers: usize,
    /// The words named by the runs gone over.
    named: usize,
}

impl Gathering<'_> {
    fn kind(&self, inst: &Inst) -> Result<Kind, Refusal> {
        let own = |root: Root, written: bool| -> Result<Kind, Refusal> {
            if root == Root::PushConstants && !written {
                return Ok(Kind::Plain);
            }
            let moved = self.shader.moved(inst)?;
            Ok(moved.map_or(Kind::Fixed, |words| Kind::Own { words, written }))
        };
        Ok(match *inst {
            Inst::Image(at) => {
                let image = self.shader.images.get(at as usize);
                if looks_up(image.ok_or(Refusal::Malformed)?.op) {
                    Kind::Lookup
                } else {
                    Kind::Fixed
                }
            }
            Inst::Load {
                root: Root::Binding(_),
                ..
            } => Kind::Lookup,
            Inst::Load { root, .. } => own(root, false)?,
            Inst::Store { root, .. } => own(root, true)?,
            Inst::Atomic { .. }
            | Inst::TexelPointer { .. }
            | Inst::Group { .. }
            | Inst::Fence(_) => Kind::Fixed,
            _ => Kind::Plain,
        })
    }

    /// A block's instructions, where any run of them is ordered anew.
    fn block(&mut self, insts: &[Inst]) -> Result<Vec<Inst>, Refusal> {
        let mut kinds = Vec::new();
        for inst in insts {
            push(&mut kinds, self.kind(inst)?)?;
        }
        let mut gathered = Vec::new();
        let mut from = 0;
        for run in kinds.split(|kind| matches!(kind, Kind::Fixed)) {
            let lookups = run.iter().filter(|kind| matches!(kind, Kind::Lookup));
            let of = insts.get(from..from + run.len());
            if lookups.count() > 1 && self.affords(of.ok_or(Refusal::Malformed)?) {
                if gathered.is_empty() {
                    for &inst in insts {
                        push(&mut gathered, inst)?;
                    }
                }
                let of = gathered.get_mut(from..from + run.len());
                self.run(of.ok_or(Refusal::Malformed)?, run)?;
            }
            from += run.len() + 1;
        }
        Ok(gathered)
    }

    /// Whether the words `insts` name are within what is left to be gone over, which they
    /// then are of.
    fn affords(&mut self, insts: &[Inst]) -> bool {
        let mut named = self.named;
        for inst in insts {
            inst.names(self.shader.beside(), &mut |_, of| {
                named = named.saturating_add(of.words as usize);
            });
        }
        let affords = named <= MAX_NAMED;
        if affords {
            self.named = named;
        }
        affords
    }

    /// Each instruction a run's waits on, by who waits; those of one together, in order.
    fn waits(&mut self, insts: &[Inst], kinds: &[Kind]) -> Result<Vec<(u32, u32)>, Refusal> {
        self.reached.forget()?;
        let mut all = Vec::new();
        let mut waits = Vec::new();
        for ((i, inst), kind) in (0u32..).zip(insts).zip(kinds) {
            let mut named = Ok(());
            let reached = &mut self.reached;
            inst.names(self.shader.beside(), &mut |reg, of| {
                let first = reg.slot().checked_sub(VIRTUAL);
                let words = first.filter(|_| !reg.is_constant()).map_or(0, |_| of.words);
                for word in (first.unwrap_or(0)..).take(words as usize) {
                    named = named.and(reached.name((word as usize, of.written), i, &mut waits));
                }
            });
            named?;
            if let Kind::Own { words, written } = kind {
                for word in words.clone() {
                    let word = self.registers + word as usize;
                    self.reached.name((word, *written), i, &mut waits)?;
                }
            }
            waits.sort_unstable();
            waits.dedup();
            for on in waits.drain(..).filter(|&on| on != i) {
                push(&mut all, (i, on))?;
            }
        }
        Ok(all)
    }

    fn run(&mut self, insts: &mut [Inst], kinds: &[Kind]) -> Result<(), Refusal> {
        let waits = self.waits(insts, kinds)?;
        let looks = |at: u32| matches!(kinds.get(at as usize), Some(Kind::Lookup));
        let mut deep = filled(insts.len(), 0u32)?;
        for &(i, on) in &waits {
            let past = deep.get(on as usize).copied().unwrap_or(0) + u32::from(looks(on));
            let deep = deep.get_mut(i as usize).ok_or(Refusal::Malformed)?;
            *deep = (*deep).max(past);
        }
        // Whether one as deep as it waits on each, whatever lies between.
        let mut wanted = filled(insts.len(), false)?;
        for &(i, on) in waits.iter().rev() {
            let needed = looks(i) || wanted.get(i as usize) == Some(&true);
            if needed && deep.get(i as usize) == deep.get(on as usize) {
                *wanted.get_mut(on as usize).ok_or(Refusal::Malformed)? = true;
            }
        }
        let mut order = Vec::new();
        for ((i, &deep), &wanted) in (0u32..).zip(&deep).zip(&wanted) {
            push(&mut order, (deep, !wanted, i))?;
        }
        order.sort_unstable();
        let mut ordered = Vec::new();
        for (_, _, i) in order {
            push(
                &mut ordered,
                *insts.get(i as usize).ok_or(Refusal::Malformed)?,
            )?;
        }
        insts.copy_from_slice(&ordered);
        Ok(())
    }
}

#[cfg(test)]
#[path = "lookups_tests.rs"]
mod tests;
