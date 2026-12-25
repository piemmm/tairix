//! What an entry point's kept outputs need of it: every other output, and
//! each instruction, input and built-in only those needed, dropped.
//!
//! A word is live where a kept output, an effect or the way its lanes go reads
//! it. Copies, and loads and stores of a lane's own memory through a constant
//! pointer, carry liveness word for word, so one member of a structure kept
//! keeps no other; any other instruction making a live word makes every word
//! it reads live. An instruction kept is kept whole, so a word of it that
//! nothing live reads may be read from where nothing is left writing it. The
//! blocks and how they branch are left as they were.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_collections::BitVec;

use crate::bounded::{next_index, push};
use crate::ir::{
    virtual_index, Atomic, Carries, ImageOp, Inst, Order, Parts, Plan, Port, Reg, Root, Shader,
    Term, POINTER_WORDS, VIRTUAL,
};
use crate::lower::MAX_PROGRAM_INSTRUCTIONS;
use crate::Fault;

/// The most definitions and stores a walk back from the live words looks at:
/// past it every instruction is kept, which is as sound and only slower to run.
const MAX_VISITS: usize = 1 << 24;

impl Shader {
    /// Keep of the shader's outputs the words `keep` asks for — each located
    /// component asked for by itself, a built-in once for all its words — and
    /// drop every other, with each instruction, input and private word only
    /// they needed.
    ///
    /// # Errors
    ///
    /// [`Fault::Malformed`] for a guarantee of lowering's found broken,
    /// [`Fault::Budget`] past a lowering bound, and [`Fault::OutOfMemory`]
    /// where the memory it needs could not be had.
    pub fn keep_outputs(&mut self, mut keep: impl FnMut(Carries) -> bool) -> Result<(), Fault> {
        let outputs = core::mem::take(&mut self.outputs);
        self.outputs = narrowed(&outputs, |carries, _| keep(carries))?;
        let mut steps = core::mem::take(&mut self.steps);
        let mut images = core::mem::take(&mut self.images);
        let parts = Parts {
            steps: &mut steps,
            images: &mut images,
            plans: &self.plans,
        };
        let live = Live::of(self, parts);
        self.steps = steps;
        self.images = images;
        let Some(live) = live? else {
            return Ok(());
        };
        self.cut(&live)
    }

    /// The instructions and copies making a word `live` holds kept, and the
    /// inputs and built-ins read.
    fn cut(&mut self, live: &Live) -> Result<(), Fault> {
        let mut at = 0usize;
        for block in &mut self.blocks {
            block.insts.retain(|_| {
                at += 1;
                live.insts.get(at - 1) == Some(true)
            });
            for edge in block.term.edges_mut() {
                edge.copies.retain(|copy| live.any(copy.to, copy.words));
            }
        }
        let inputs = core::mem::take(&mut self.inputs);
        self.inputs = narrowed(&inputs, |_, words| live.any_held(words))?;
        let private_words = self.private_words;
        self.given.retain(|given| {
            held_words(private_words, given.root).is_none_or(|words| live.any_held(words))
        });
        Ok(())
    }

    /// The held words a load or store of `plan` through `ptr` moves one for
    /// one: of a lane's own memory, or the lanes' shared, through a constant
    /// pointer that lies within it. `None` for any other.
    fn held(&self, root: Root, ptr: Reg, plan: u32) -> Result<Option<Range<u32>>, Fault> {
        let words = match self.plans.get(plan as usize).ok_or(Fault::Malformed)? {
            Plan::Words(words) => *words,
            Plan::Scalars { .. } => return Ok(None),
        };
        let Some(all) = held_words(self.private_words, root) else {
            return Ok(None);
        };
        if !ptr.is_constant() {
            return Ok(None);
        }
        let offset = *self
            .constants
            .get(ptr.slot() as usize + 1)
            .ok_or(Fault::Malformed)?;
        if !offset.is_multiple_of(4) {
            return Ok(None);
        }
        let held = all
            .start
            .checked_add(offset / 4)
            .and_then(|first| Some(first..first.checked_add(words)?));
        Ok(held.filter(|held| held.end <= all.end))
    }
}

/// Where `root`'s words lie among those a lane holds: its private memory's,
/// then the shared words'. `None` for memory elsewhere.
fn held_words(private_words: u32, root: Root) -> Option<Range<u32>> {
    let (first, words) = match root {
        Root::Private { first, words } => (first, words),
        Root::Shared { first, words } => (private_words.checked_add(first)?, words),
        Root::Workgroup { .. } | Root::Binding(_) | Root::PushConstants => return None,
    };
    Some(first..first.checked_add(words)?)
}

/// `ports` cut to the words `keep` asks for, given what each carries and where
/// it lies: a located port's component by component, a built-in's together.
fn narrowed(
    ports: &[Port],
    mut keep: impl FnMut(Carries, Range<u32>) -> bool,
) -> Result<Vec<Port>, Fault> {
    let mut kept: Vec<Port> = Vec::new();
    for port in ports {
        let end = port.first.checked_add(port.words).ok_or(Fault::Malformed)?;
        let Carries::Located {
            location,
            component,
            index,
        } = port.carries
        else {
            if keep(port.carries, port.first..end) {
                push(&mut kept, *port, MAX_PROGRAM_INSTRUCTIONS)?;
            }
            continue;
        };
        let mut run: Option<Port> = None;
        for (first, component) in (port.first..end).zip(component..) {
            let carries = Carries::Located {
                location,
                component,
                index,
            };
            if !keep(carries, first..first + 1) {
                if let Some(done) = run.take() {
                    push(&mut kept, done, MAX_PROGRAM_INSTRUCTIONS)?;
                }
                continue;
            }
            match &mut run {
                Some(run) => run.words += 1,
                None => {
                    run = Some(Port {
                        carries,
                        first,
                        words: 1,
                    });
                }
            }
        }
        if let Some(done) = run {
            push(&mut kept, done, MAX_PROGRAM_INSTRUCTIONS)?;
        }
    }
    Ok(kept)
}

/// What writes a register's words.
#[derive(Copy, Clone)]
enum Writer {
    /// The shader's instruction of this number, in its block.
    Inst { at: u32, block: u32, index: u32 },
    /// A copy along an edge, of the words from this one on.
    Copy { from: Reg },
}

/// A run of a register's words written, by their places among the shader's
/// virtual words.
#[derive(Copy, Clone)]
struct Definition {
    first: u32,
    end: u32,
    writer: Writer,
}

/// A store to a lane's own memory: what is stored and the words it reaches,
/// one for one through a constant pointer, else any of them through this one.
struct Kept {
    at: u32,
    src: Reg,
    words: u32,
    held: Range<u32>,
    through: Option<Reg>,
}

/// The words live, and the instructions that make any of them.
struct Live {
    /// Each virtual word.
    registers: BitVec,
    /// Each word of private memory, then each shared.
    held: BitVec,
    /// Each instruction making one of them, or having an effect.
    insts: BitVec,
}

impl Live {
    /// The words live once `shader`'s outputs are as they are, or `None` where
    /// finding them would take more than its bound of work.
    fn of(shader: &Shader, parts: Parts<'_>) -> Result<Option<Self>, Fault> {
        let memory = |_| Fault::OutOfMemory;
        let words = shader.virtuals.last().map_or(0, |v| v.first + v.words);
        let held = shader
            .private_words
            .checked_add(shader.shared_words)
            .ok_or(Fault::Budget)?;
        let insts = shader.blocks.iter().map(|block| block.insts.len()).sum();
        let mut walk = Walk {
            shader,
            parts,
            live: Self {
                registers: BitVec::try_with_len(words as usize, false).map_err(memory)?,
                held: BitVec::try_with_len(held as usize, false).map_err(memory)?,
                insts: BitVec::try_with_len(insts, false).map_err(memory)?,
            },
            definitions: Vec::new(),
            first: Vec::new(),
            stores: Vec::new(),
            pending: Vec::new(),
            visits: 0,
        };
        walk.define()?;
        walk.root()?;
        while walk.drain()? && walk.stores()? {
            if walk.pending.is_empty() {
                return Ok(Some(walk.live));
            }
        }
        Ok(None)
    }

    /// Whether any of `reg`'s `words` words is live.
    fn any(&self, reg: Reg, words: u32) -> bool {
        let first = reg.slot().saturating_sub(VIRTUAL);
        any_in(&self.registers, first..first.saturating_add(words))
    }

    /// `words` words of `reg` live, each run newly so pending.
    fn words(&mut self, pending: &mut Vec<Range<u32>>, reg: Reg, words: u32) -> Result<(), Fault> {
        if reg.is_constant() || words == 0 {
            return Ok(());
        }
        let first = virtual_word(reg)?;
        let end = first.checked_add(words).ok_or(Fault::Malformed)?;
        mark(&mut self.registers, first..end, |run| {
            push(pending, run, MAX_PROGRAM_INSTRUCTIONS)
        })
    }

    /// Whether any of the held `words` is live.
    fn any_held(&self, words: Range<u32>) -> bool {
        any_in(&self.held, words)
    }
}

/// Whether any bit of `range` is set in `bits`.
fn any_in(bits: &BitVec, range: Range<u32>) -> bool {
    bits.next_one(range.start as usize)
        .is_some_and(|at| at < range.end as usize)
}

/// `reg`'s place among the virtual words.
fn virtual_word(reg: Reg) -> Result<u32, Fault> {
    if reg.is_constant() {
        return Err(Fault::Malformed);
    }
    reg.slot().checked_sub(VIRTUAL).ok_or(Fault::Malformed)
}

/// Every word of `bits` in `range` set, each run newly set told `fresh`.
fn mark(
    bits: &mut BitVec,
    range: Range<u32>,
    mut fresh: impl FnMut(Range<u32>) -> Result<(), Fault>,
) -> Result<(), Fault> {
    let end = range.end as usize;
    if end > bits.len() {
        return Err(Fault::Malformed);
    }
    let mut at = range.start as usize;
    while let Some(first) = bits.next_zero(at).filter(|&first| first < end) {
        let past = bits.next_one(first).map_or(end, |past| past.min(end));
        bits.set_range(first..past, true);
        let narrow = |at: usize| u32::try_from(at).map_err(|_| Fault::Budget);
        fresh(narrow(first)?..narrow(past)?)?;
        at = past;
    }
    Ok(())
}

/// The walk back from what is live to what makes it.
struct Walk<'s, 'p> {
    shader: &'s Shader,
    parts: Parts<'p>,
    live: Live,
    /// Every definition, a virtual register's together, from `first[v]` to
    /// `first[v + 1]`.
    definitions: Vec<Definition>,
    first: Vec<u32>,
    /// Every store to a lane's own memory.
    stores: Vec<Kept>,
    /// The runs of virtual words made live and not yet walked back from.
    pending: Vec<Range<u32>>,
    visits: usize,
}

impl Walk<'_, '_> {
    /// Every definition listed by the virtual register it writes, and every
    /// store to a lane's own memory.
    fn define(&mut self) -> Result<(), Fault> {
        let shader = self.shader;
        let mut found: Vec<(u32, Definition)> = Vec::new();
        let bound = 4 * MAX_PROGRAM_INSTRUCTIONS;
        let mut list = |reg: Reg, words: u32, writer: Writer| -> Result<(), Fault> {
            let index = virtual_index(&shader.virtuals, reg).ok_or(Fault::Malformed)?;
            let whole = shader.virtuals.get(index).ok_or(Fault::Malformed)?;
            let first = virtual_word(reg)?;
            let end = first.checked_add(words).ok_or(Fault::Malformed)?;
            if end > whole.first + whole.words {
                return Err(Fault::Malformed);
            }
            let index = u32::try_from(index).map_err(|_| Fault::Budget)?;
            push(
                &mut found,
                (index, Definition { first, end, writer }),
                bound,
            )
        };
        let mut at = 0u32;
        for (block, body) in (0u32..).zip(&shader.blocks) {
            for (index, inst) in (0u32..).zip(&body.insts) {
                let writer = Writer::Inst { at, block, index };
                let mut failed = None;
                let mut inst = *inst;
                inst.visit(&mut self.parts, &mut |reg, named| {
                    if named.written && failed.is_none() {
                        failed = list(*reg, named.words, writer).err();
                    }
                });
                if let Some(fault) = failed {
                    return Err(fault);
                }
                if let Inst::Store {
                    src,
                    root,
                    ptr,
                    plan,
                } = inst
                {
                    if let Some(all) = held_words(shader.private_words, root) {
                        let exact = shader.held(root, ptr, plan)?;
                        let plan = shader.plans.get(plan as usize);
                        push(
                            &mut self.stores,
                            Kept {
                                at,
                                src,
                                words: plan.ok_or(Fault::Malformed)?.words(),
                                through: exact.is_none().then_some(ptr),
                                held: exact.unwrap_or(all),
                            },
                            MAX_PROGRAM_INSTRUCTIONS,
                        )?;
                    }
                }
                at = at.checked_add(1).ok_or(Fault::Budget)?;
            }
            for edge in body.term.edges() {
                for copy in &edge.copies {
                    list(copy.to, copy.words, Writer::Copy { from: copy.from })?;
                }
            }
        }
        found.sort_by_key(|&(index, _)| index);
        let mut next = found.iter().copied().peekable();
        for virt in 0..next_index(&shader.virtuals)? {
            push(&mut self.first, next_index(&self.definitions)?, bound)?;
            while let Some((_, definition)) = next.next_if(|&(index, _)| index == virt) {
                push(&mut self.definitions, definition, bound)?;
            }
        }
        push(&mut self.first, next_index(&self.definitions)?, bound)
    }

    /// What is live whatever reads it: the outputs, every effect, and what
    /// each block chooses its way by.
    fn root(&mut self) -> Result<(), Fault> {
        let shader = self.shader;
        for port in &shader.outputs {
            let end = port.first.checked_add(port.words).ok_or(Fault::Malformed)?;
            self.hold(port.first..end)?;
        }
        let mut at = 0u32;
        for block in &shader.blocks {
            for inst in &block.insts {
                let effect = match *inst {
                    Inst::Store { root, .. } => held_words(shader.private_words, root).is_none(),
                    Inst::Atomic { op, order, .. } => op != Atomic::Load || order != Order::Relaxed,
                    Inst::Image(image) => self
                        .parts
                        .images
                        .get(image as usize)
                        .is_some_and(|image| matches!(image.op, ImageOp::Write { .. })),
                    Inst::Fence(_) => true,
                    _ => false,
                };
                if effect {
                    self.keep(at, *inst)?;
                }
                at += 1;
            }
            match block.term {
                Term::Conditional { cond, .. } => self.words(cond, 1)?,
                Term::Switch { selector, wide, .. } => {
                    self.words(selector, 1 + u32::from(wide))?;
                }
                Term::Branch(_) | Term::Barrier(_) | Term::Exit | Term::Kill => {}
            }
        }
        Ok(())
    }

    /// Every word pending walked back to what makes it, answering whether that
    /// took no more than the bound on it.
    fn drain(&mut self) -> Result<bool, Fault> {
        while let Some(run) = self.pending.pop() {
            let reg = Reg::varying(VIRTUAL + run.start);
            let index = virtual_index(&self.shader.virtuals, reg).ok_or(Fault::Malformed)?;
            let bounds = self.first.get(index..index + 2).ok_or(Fault::Malformed)?;
            let &[first, end] = bounds else {
                return Err(Fault::Malformed);
            };
            for at in first..end {
                self.visits += 1;
                if self.visits > MAX_VISITS {
                    return Ok(false);
                }
                let definition = *self.definitions.get(at as usize).ok_or(Fault::Malformed)?;
                let made = run.start.max(definition.first)..run.end.min(definition.end);
                if made.start < made.end {
                    self.make(&definition, &made)?;
                }
            }
        }
        Ok(true)
    }

    /// What `definition` makes the words `made` of made live.
    fn make(&mut self, definition: &Definition, made: &Range<u32>) -> Result<(), Fault> {
        let from = made.start - definition.first;
        let words = made.end - made.start;
        let (at, block, index) = match definition.writer {
            Writer::Copy { from: src } => return self.words(src.at(from), words),
            Writer::Inst { at, block, index } => (at, block, index),
        };
        let inst = *self
            .shader
            .blocks
            .get(block as usize)
            .and_then(|block| block.insts.get(index as usize))
            .ok_or(Fault::Malformed)?;
        match inst {
            Inst::Copy { src, .. } => {
                self.live.insts.set(at as usize, true);
                return self.words(src.at(from), words);
            }
            Inst::Load {
                root, ptr, plan, ..
            } => {
                if let Some(held) = self.shader.held(root, ptr, plan)? {
                    self.live.insts.set(at as usize, true);
                    let first = held.start + from;
                    return self.hold(first..first + words);
                }
                if let Some(all) = held_words(self.shader.private_words, root) {
                    self.hold(all)?;
                }
            }
            _ => {}
        }
        self.keep(at, inst)
    }

    /// Every store that reaches a live word of a lane's own memory live, its
    /// value's words with those it reaches, answering as [`Self::drain`] does.
    fn stores(&mut self) -> Result<bool, Fault> {
        self.visits += self.stores.len();
        if self.visits > MAX_VISITS {
            return Ok(false);
        }
        let stores = core::mem::take(&mut self.stores);
        for store in &stores {
            if !self.live.any_held(store.held.clone()) {
                continue;
            }
            self.live.insts.set(store.at as usize, true);
            if let Some(ptr) = store.through {
                self.words(store.src, store.words)?;
                self.words(ptr, POINTER_WORDS)?;
                continue;
            }
            let mut at = store.held.start as usize;
            let end = store.held.end as usize;
            while let Some(first) = self.live.held.next_one(at).filter(|&first| first < end) {
                let past = self.live.held.next_zero(first).unwrap_or(end).min(end);
                let from = first - store.held.start as usize;
                let narrow = |at: usize| u32::try_from(at).map_err(|_| Fault::Budget);
                self.words(store.src.at(narrow(from)?), narrow(past - first)?)?;
                at = past;
            }
        }
        self.stores = stores;
        Ok(true)
    }

    /// The instruction numbered `at` kept, and every word it reads live.
    fn keep(&mut self, at: u32, mut inst: Inst) -> Result<(), Fault> {
        if self.live.insts.set(at as usize, true) != Some(false) {
            return Ok(());
        }
        let (live, pending) = (&mut self.live, &mut self.pending);
        let mut failed = None;
        inst.visit(&mut self.parts, &mut |reg, named| {
            if !named.written && failed.is_none() {
                failed = live.words(pending, *reg, named.words).err();
            }
        });
        failed.map_or(Ok(()), Err)
    }

    /// `words` words of `reg` live.
    fn words(&mut self, reg: Reg, words: u32) -> Result<(), Fault> {
        self.live.words(&mut self.pending, reg, words)
    }

    /// The held `words` live.
    fn hold(&mut self, words: Range<u32>) -> Result<(), Fault> {
        mark(&mut self.live.held, words, |_| Ok(()))
    }
}

#[cfg(test)]
#[path = "prune_tests.rs"]
mod tests;
