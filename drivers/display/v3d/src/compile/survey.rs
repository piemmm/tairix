//! What selection takes of a shader however its program is then tried: how its blocks
//! flow, where each word of its memory is held, and what of its values has to be made
//! whole where lanes that run apart may pass what writes them.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_collections::BitVec;
use tairix_shaderir::ir::{virtual_index, Edge, Inst, Reg, Root, Shader, Term, VIRTUAL};
use tairix_spirv::EntryPoint;

use super::flow::{dominators, varies, Ended, Flow};
use super::nest::{header, holds, Nest};
use super::runs::Places;
use super::{filled, lookups, push, vertex, Refusal, MAX_SELECTED};
use crate::program::Setting;

/// Where a word of a lane's private memory is held.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum Held {
    /// In a temporary.
    Temp(u32),
    /// In the lane's scratch slot of this number.
    Scratch(u32),
}

/// A value a divergent loop leaves, held for each lane as it last left. Once a lane has left
/// a loop round that one too it writes this no more, so a value has one at most: of the
/// innermost such loop round its definition.
#[derive(Copy, Clone, Debug)]
pub(super) struct Escape {
    /// The value, by its place in the shader's virtuals, and its words.
    pub virt: u32,
    pub words: u32,
    /// The loop, by its place in the shader's loops.
    lp: u32,
    /// The first temporary holding it after the loop.
    pub base: u32,
}

/// What selection takes of a shader.
pub(super) struct Survey<'s> {
    pub shader: &'s Shader,
    pub point: &'s EntryPoint,
    pub flow: Flow,
    /// How each block's instructions go where lookups among them may be waited for
    /// together; none of a block that is as well as it was.
    pub gathered: Vec<Vec<Inst>>,
    /// How many words the virtual registers take, each the temporary of its own place.
    pub virtual_words: u32,
    /// Each private word's place.
    pub private: Vec<Held>,
    /// The temporaries the words the lanes share are held in.
    pub shared: Range<u32>,
    /// The scratch slots private words take.
    pub scratch_slots: u32,
    /// The first temporary none of those takes.
    pub free: u32,
    /// What is known of how far into its block each pointer lies.
    pub places: Places,
    /// The machine blocks before the shader's first.
    pub entry: u32,
    /// The values divergent loops leave, in their order.
    pub escapes: Vec<Escape>,
    /// What lanes leaving a loop take with them: the block and the one it leads on to, and
    /// each value's place in `escapes`, in order.
    carried: Vec<Carried>,
    /// For each block, the phis made whole as it ends.
    pub held_phis: Vec<Vec<(Reg, u32)>>,
    /// For each block, the virtuals its entry zeroes before it may be skipped past their
    /// definitions.
    pub skipped: Vec<Vec<u32>>,
    /// The virtuals the prologue zeroes, as a batch may come to their reads past no write.
    pub unwritten: Vec<u32>,
}

impl<'s> Survey<'s> {
    /// That of `shader`, `point`'s, compiled for a pipeline fixing `setting`.
    pub(super) fn of(
        shader: &'s Shader,
        point: &'s EntryPoint,
        setting: &Setting,
    ) -> Result<Self, Refusal> {
        let virtual_words = shader.virtual_words();
        let shared = past(virtual_words, shader.private_words)?;
        let shared = shared..past(shared, shader.shared_words)?;
        let nest = Nest::of(shader)?;
        let flow = Flow::of(shader, &nest)?;
        let (private, scratch_slots) = private_words(shader, virtual_words)?;
        let mut steps = Steps::default();
        let held_phis = held_phis(shader, &flow, &nest, virtual_words, &mut steps)?;
        // Lanes that run together pass whatever any of them does.
        let uses = if flow.barrier || flow.divergent.contains(&true) {
            Uses::of(shader)?
        } else {
            Uses::default()
        };
        let (escapes, free) = escapes(shader, &flow, &nest, &uses, shared.end, &mut steps)?;
        let carried = carried(shader, &flow, &nest, (&uses, &escapes), &mut steps)?;
        let made = Made {
            defined: uses.defined,
            read: own_reads(shader, &uses.used, &escapes, &carried)?,
        };
        let skipped = skipped(shader, &flow, &nest, &made, &held_phis, &mut steps)?;
        let unwritten = unwritten(shader, &flow, &made, &held_phis)?;
        Ok(Self {
            shader,
            point,
            gathered: lookups::gathered(shader)?,
            virtual_words,
            private,
            shared,
            scratch_slots,
            free,
            places: Places::of(shader, virtual_words)?,
            entry: match setting {
                Setting::Vertex(setting) => vertex::entry_blocks(shader, setting)?,
                Setting::Compute(_) | Setting::Fragment(_) => 1,
            },
            flow,
            escapes,
            carried,
            held_phis,
            skipped,
            unwritten,
        })
    }

    /// What block `block` reads in place of `virt`, where it lies past the loop that leaves
    /// that.
    pub(super) fn escaped(&self, virt: u32, block: u32) -> Option<&Escape> {
        escaped(self.shader, &self.escapes, virt, block)
    }

    /// The values lanes take with them from block `from` to block `to`, out of the divergent
    /// loops that leaves, each still in its own temporaries there.
    pub(super) fn carried_out(&self, from: u32, to: u32) -> impl Iterator<Item = &Escape> {
        let first = self
            .carried
            .partition_point(|&(f, t, _)| (f, t) < (from, to));
        let rest = self.carried.get(first..).unwrap_or(&[]);
        rest.iter()
            .take_while(move |&&(f, t, _)| (f, t) == (from, to))
            .filter_map(|&(.., at)| self.escapes.get(at as usize))
    }
}

/// A block a lane leaves a loop from, the one it goes on to, and the place among the escapes
/// of a value it takes with it.
type Carried = (u32, u32, u32);

/// What block `block` of `shader` reads in place of `virt`, where it lies past the loop that
/// leaves that, of `escapes`.
fn escaped<'e>(
    shader: &Shader,
    escapes: &'e [Escape],
    virt: u32,
    block: u32,
) -> Option<&'e Escape> {
    let at = escapes.binary_search_by_key(&virt, |escape| escape.virt);
    let escape = escapes.get(at.ok()?)?;
    (!holds(shader, escape.lp, block)).then_some(escape)
}

/// `words` temporaries past the first `from`, refused where no program could write them
/// all.
fn past(from: u32, words: u32) -> Result<u32, Refusal> {
    from.checked_add(words)
        .filter(|&end| end as usize <= MAX_SELECTED)
        .ok_or(Refusal::Budget)
}

/// The steps of walks that loops within loops, and many ways out of them, multiply, refused
/// past a bound on them all.
#[derive(Default)]
struct Steps(usize);

impl Steps {
    const MOST: usize = 1 << 24;

    fn take(&mut self) -> Result<(), Refusal> {
        self.0 += 1;
        if self.0 > Self::MOST {
            return Err(Refusal::Budget);
        }
        Ok(())
    }
}

/// Each private word's place, and the scratch slots they take: a variable some access
/// reaches through a pointer not constant is held in scratch, and any other in
/// temporaries from `base` on.
fn private_words(shader: &Shader, base: u32) -> Result<(Vec<Held>, u32), Refusal> {
    let words = shader.private_words as usize;
    let mut scratch = BitVec::try_with_len(words, false).map_err(|_| Refusal::OutOfMemory)?;
    for inst in shader.blocks.iter().flat_map(|block| &block.insts) {
        let (Inst::Load { root, ptr, .. }
        | Inst::Store { root, ptr, .. }
        | Inst::Atomic { root, ptr, .. }
        | Inst::ArrayLength { root, ptr, .. }) = *inst
        else {
            continue;
        };
        let Root::Private { first, words } = root else {
            continue;
        };
        let end = first.saturating_add(words) as usize;
        let apart = scratch.next_zero(first as usize).is_some_and(|at| at < end);
        if apart && !ptr.is_constant() {
            scratch.set_range(first as usize..end, true);
        }
    }
    let mut private = Vec::new();
    let mut slots = 0u32;
    for (word, temp) in (0..words).zip(base..) {
        let held = if scratch.get(word) == Some(true) {
            slots += 1;
            Held::Scratch(slots - 1)
        } else {
            Held::Temp(temp)
        };
        push(&mut private, held)?;
    }
    Ok((private, slots))
}

/// For each block, the phis some lanes may reach unwritten — of a predicated
/// block, which lanes that have ended pass too, or given by copies some lanes write
/// alone: along a predicated edge, or on either side of a uniform choice, which
/// predicates its copies by the choice — listed at the nearest of their
/// block's dominators outside every loop the block is not in: it precedes
/// every copy, and runs once however often a loop the block follows repeats.
fn held_phis(
    shader: &Shader,
    flow: &Flow,
    nest: &Nest,
    words: u32,
    steps: &mut Steps,
) -> Result<Vec<Vec<(Reg, u32)>>, Refusal> {
    let mut held: Vec<Vec<(Reg, u32)>> = filled(shader.blocks.len(), Vec::new())?;
    let listed = BitVec::try_with_len(words as usize, false);
    let mut listed = listed.map_err(|_| Refusal::OutOfMemory)?;
    let predicated = |at: usize| flow.divergent.get(at).copied().unwrap_or(false);
    for (at, block) in shader.blocks.iter().enumerate() {
        let apart =
            predicated(at) || matches!(block.term, Term::Conditional { .. } | Term::Switch { .. });
        for edge in block.term.edges() {
            let alone = apart || predicated(edge.target as usize);
            if !alone || edge.copies.is_empty() {
                continue;
            }
            let dominator = outer_dominator(shader, flow, nest, edge.target, steps)?;
            let list = held.get_mut(dominator as usize).ok_or(Refusal::Malformed)?;
            for copy in &edge.copies {
                let word = copy.to.slot().checked_sub(VIRTUAL);
                let was = word.and_then(|word| listed.set(word as usize, true));
                if !was.ok_or(Refusal::Malformed)? {
                    push(list, (copy.to, copy.words))?;
                }
            }
        }
    }
    Ok(held)
}

/// The nearest of block `block`'s dominators outside every loop it is not in.
fn outer_dominator(
    shader: &Shader,
    flow: &Flow,
    nest: &Nest,
    block: u32,
    steps: &mut Steps,
) -> Result<u32, Refusal> {
    let idom = |of: u32| flow.dominators.idom(of);
    let mut dominator = idom(block).ok_or(Refusal::Malformed)?;
    loop {
        let mut outermost = None;
        for lp in nest.left(shader, dominator, block) {
            steps.take()?;
            outermost = Some(lp);
        }
        let Some(lp) = outermost else {
            return Ok(dominator);
        };
        dominator = idom(header(shader, lp)?).ok_or(Refusal::Malformed)?;
    }
}

/// The edges of `shader`'s blocks, each with the block it leaves.
fn edges(shader: &Shader) -> impl Iterator<Item = (u32, &Edge)> {
    let blocks = (0u32..).zip(&shader.blocks);
    blocks.flat_map(|(from, block)| block.term.edges().map(move |edge| (from, edge)))
}

/// Where the values of a shader are defined and used.
#[derive(Default)]
struct Uses {
    /// Each virtual's defining block, a phi's its own.
    defined: Vec<u32>,
    /// Each use: the virtual, and the block it is used in.
    used: Vec<(u32, u32)>,
}

impl Uses {
    fn of(shader: &Shader) -> Result<Self, Refusal> {
        let mut uses = Self {
            defined: filled(shader.virtuals.len(), u32::MAX)?,
            used: Vec::new(),
        };
        for (at, block) in (0u32..).zip(&shader.blocks) {
            for inst in &block.insts {
                let mut noted = Ok(());
                inst.names(shader.beside(), &mut |reg, named| {
                    if noted.is_ok() && named.words > 0 {
                        noted = uses.note(shader, (reg, named.written), at);
                    }
                });
                noted?;
            }
            for edge in block.term.edges() {
                for copy in &edge.copies {
                    uses.note(shader, (copy.to, true), edge.target)?;
                    uses.note(shader, (copy.from, false), at)?;
                }
            }
            let choice = match &block.term {
                Term::Conditional { cond, .. } => Some(*cond),
                Term::Switch { selector, .. } => Some(*selector),
                Term::Branch(_) | Term::Barrier(_) | Term::Exit | Term::Kill => None,
            };
            if let Some(reg) = choice {
                uses.note(shader, (reg, false), at)?;
            }
        }
        Ok(uses)
    }

    /// `reg` named in block `at`, as what is `written` there or read.
    fn note(
        &mut self,
        shader: &Shader,
        (reg, written): (Reg, bool),
        at: u32,
    ) -> Result<(), Refusal> {
        let Some(virt) = virtual_index(&shader.virtuals, reg) else {
            return Ok(());
        };
        if written {
            *self.defined.get_mut(virt).ok_or(Refusal::Malformed)? = at;
            return Ok(());
        }
        let virt = u32::try_from(virt).map_err(|_| Refusal::Budget)?;
        push(&mut self.used, (virt, at))
    }
}

/// Where each value is made, and what reads its own temporaries.
struct Made {
    /// Each virtual's defining block, a phi's its own.
    defined: Vec<u32>,
    /// Each read: the virtual, and the block it is read in.
    read: Vec<(u32, u32)>,
}

/// Each read of a value's own temporaries: where it is `used`, but past the loop it leaves,
/// and by the lanes leaving that, each keeping it among `escapes` as `carried` says.
fn own_reads(
    shader: &Shader,
    used: &[(u32, u32)],
    escapes: &[Escape],
    carried: &[Carried],
) -> Result<Vec<(u32, u32)>, Refusal> {
    let mut reads = Vec::new();
    for &(virt, block) in used {
        if escaped(shader, escapes, virt, block).is_none() {
            push(&mut reads, (virt, block))?;
        }
    }
    for &(from, _, at) in carried {
        let escape = escapes.get(at as usize).ok_or(Refusal::Malformed)?;
        push(&mut reads, (escape.virt, from))?;
    }
    Ok(reads)
}

/// What the lanes each of `shader`'s edges leads out of divergent loops take with them, of
/// those loops' `escapes`: whatever is read where that may lead, which is made on every way
/// there.
fn carried(
    shader: &Shader,
    flow: &Flow,
    nest: &Nest,
    (uses, escapes): (&Uses, &[Escape]),
    steps: &mut Steps,
) -> Result<Vec<Carried>, Refusal> {
    let mut by_loop: Vec<Vec<u32>> = filled(shader.loops.len(), Vec::new())?;
    for (at, escape) in (0u32..).zip(escapes) {
        let of = by_loop.get_mut(escape.lp as usize);
        push(of.ok_or(Refusal::Malformed)?, at)?;
    }
    let mut carried = Vec::new();
    for (from, edge) in edges(shader) {
        for lp in nest.left(shader, from, edge.target) {
            steps.take()?;
            for &at in by_loop.get(lp as usize).into_iter().flatten() {
                steps.take()?;
                let escape = escapes.get(at as usize).ok_or(Refusal::Malformed)?;
                let defined = uses.defined.get(escape.virt as usize);
                let defined = *defined.ok_or(Refusal::Malformed)?;
                if flow.dominators.dominates(defined, edge.target) {
                    push(&mut carried, (from, edge.target, at))?;
                }
            }
        }
    }
    carried.sort_unstable();
    carried.dedup();
    Ok(carried)
}

/// The ways a batch runs: from a predicated block, or one that splits it, on into the block
/// laid after, whether or not a lane was sent there, but where every lane has ended; round
/// its loop; and from any other where its lanes are sent.
fn runs_along(shader: &Shader, flow: &Flow) -> Result<Vec<(u32, u32)>, Refusal> {
    let mut ways = Vec::new();
    let last = shader.blocks.len().saturating_sub(1);
    for (at, block) in (0u32..).zip(&shader.blocks) {
        let place = at as usize;
        let apart = flow.divergent.get(place) == Some(&true) || varies(&block.term);
        for edge in block.term.edges() {
            if !apart || edge.target <= at {
                push(&mut ways, (at, edge.target))?;
            }
        }
        let on = if apart {
            flow.ended.get(place) != Some(&Some(Ended::All))
        } else {
            flow.barrier && block.term == Term::Exit
        };
        if on && place < last {
            push(&mut ways, (at, at + 1))?;
        }
    }
    Ok(ways)
}

/// The values a batch may come to the read of with none written: one sent into the midst of
/// blocks others run through in turn has passed none of those before. No lane of it waits for
/// the value there, but what its registers hold is written all the same. Each is known
/// written from the block making it, or a phi `held` makes whole from where it does.
fn unwritten(
    shader: &Shader,
    flow: &Flow,
    made: &Made,
    held: &[Vec<(Reg, u32)>],
) -> Result<Vec<u32>, Refusal> {
    if made.read.is_empty() {
        return Ok(Vec::new());
    }
    let mut from = Vec::new();
    for &defined in &made.defined {
        push(&mut from, defined)?;
    }
    for (at, list) in (0u32..).zip(held) {
        for &(reg, _) in list {
            let virt = virtual_index(&shader.virtuals, reg).ok_or(Refusal::Malformed)?;
            *from.get_mut(virt).ok_or(Refusal::Malformed)? = at;
        }
    }
    let ran = dominators(shader.blocks.len(), &runs_along(shader, flow)?)?;
    let mut found = Vec::new();
    for &(virt, read) in &made.read {
        let at = *from.get(virt as usize).ok_or(Refusal::Malformed)?;
        if !ran.dominates(at, read) {
            push(&mut found, virt)?;
        }
    }
    found.sort_unstable();
    found.dedup();
    Ok(found)
}

/// For each block, the virtuals to zero at its entry before it may be
/// skipped: those defined in what a skip passes over and read where it lands.
/// A skip stopped at its loop's latch lands in blocks the skipped block still
/// dominates, so they may read what it passed, but past the loop only as lanes
/// left it; the list is the first block's skipping to that latch, whose entry
/// precedes every other's. A phi is
/// written along the edges into its block, before that block's entry, so the
/// first block's own phis are whole there and never listed, while a phi
/// copied along an edge from what the skip passes into where it lands is —
/// but for one `held` makes whole before the skip, which lanes leaving the
/// loop wrote alone and still hold.
fn skipped(
    shader: &Shader,
    flow: &Flow,
    nest: &Nest,
    made: &Made,
    held: &[Vec<(Reg, u32)>],
    steps: &mut Steps,
) -> Result<Vec<Vec<u32>>, Refusal> {
    let blocks = shader.blocks.len();
    // The last block a skip of `at`'s lands in, of those as far as `last`.
    let lands_by = |at: u32, last: u32| -> Result<u32, Refusal> {
        let Some(lp) = nest.innermost(at) else {
            return Ok(last);
        };
        let apart = flow.divergent.get(header(shader, lp)? as usize) == Some(&true);
        let latch = nest.latch(shader, at).filter(|_| apart);
        Ok(latch.map_or(last, |latch| last.min(latch)))
    };
    // The first block skipping to each landing, and the last its runs reach.
    let mut lands: Vec<Option<(u32, u32)>> = filled(blocks, None)?;
    for (at, skip) in (0u32..).zip(&flow.skip) {
        let Some(skip) = skip.filter(|skip| skip.to <= skip.last) else {
            continue;
        };
        let by = lands_by(at, skip.last)?;
        let slot = lands.get_mut(skip.to as usize).ok_or(Refusal::Malformed)?;
        *slot = Some(slot.map_or((at, by), |(first, last)| (first.min(at), last.max(by))));
    }
    let mut zero: Vec<Vec<u32>> = filled(blocks, Vec::new())?;
    // For each block, the landings it lies in, each with the first block skipping there.
    let mut within: Vec<Vec<(u32, u32)>> = filled(blocks, Vec::new())?;
    let mut lies_in = |to: u32, (first, last): (u32, u32)| -> Result<(), Refusal> {
        for block in to..=last {
            steps.take()?;
            let block = within.get_mut(block as usize);
            push(block.ok_or(Refusal::Malformed)?, (to, first))?;
        }
        Ok(())
    };
    let mut any = false;
    for (to, land) in (0u32..).zip(&lands) {
        if let Some(land) = *land {
            lies_in(to, land)?;
            any = true;
        }
    }
    if !any {
        return Ok(zero);
    }
    let landings = |block: u32| within.get(block as usize).map_or(&[][..], Vec::as_slice);
    let mut list = |first: u32, virt: u32| {
        let of = zero.get_mut(first as usize);
        push(of.ok_or(Refusal::Malformed)?, virt)
    };
    let virt = |reg: Reg| virtual_index(&shader.virtuals, reg).ok_or(Refusal::Malformed);
    let mut phi = filled(shader.virtuals.len(), false)?;
    for (_, edge) in edges(shader) {
        for copy in &edge.copies {
            *phi.get_mut(virt(copy.to)?).ok_or(Refusal::Malformed)? = true;
        }
    }
    for &(virt, block) in &made.read {
        let defined = made.defined.get(virt as usize).copied();
        let defined = defined.ok_or(Refusal::Malformed)?;
        let phi = phi.get(virt as usize) == Some(&true);
        for &(to, first) in landings(block) {
            steps.take()?;
            if (first..to).contains(&defined) && !(phi && defined == first) {
                list(first, virt)?;
            }
        }
    }
    // The block whose terminator makes each phi whole, where `held` lists it.
    let mut whole_at = filled(shader.virtuals.len(), u32::MAX)?;
    for (at, list) in (0u32..).zip(held) {
        for &(reg, _) in list {
            *whole_at.get_mut(virt(reg)?).ok_or(Refusal::Malformed)? = at;
        }
    }
    // The phis copied along edges from what a skip passes into where it
    // lands: on the skip's path no copy writes them.
    for (from, edge) in edges(shader) {
        for &(to, first) in landings(edge.target) {
            steps.take()?;
            if !(first..to).contains(&from) {
                continue;
            }
            for copy in &edge.copies {
                steps.take()?;
                let virt = virt(copy.to)?;
                if whole_at.get(virt).is_none_or(|&at| at >= first) {
                    list(first, u32::try_from(virt).map_err(|_| Refusal::Budget)?)?;
                }
            }
        }
    }
    for list in &mut zero {
        list.sort_unstable();
        list.dedup();
    }
    Ok(zero)
}

/// The values used past the innermost divergent loop round their definition, each a run of
/// temporaries from `free` on. And the first temporary past them.
fn escapes(
    shader: &Shader,
    flow: &Flow,
    nest: &Nest,
    uses: &Uses,
    mut free: u32,
    steps: &mut Steps,
) -> Result<(Vec<Escape>, u32), Refusal> {
    let mut apart = Vec::new();
    for &block in &uses.defined {
        let mut round = nest.innermost(block);
        while let Some(lp) = round {
            steps.take()?;
            if flow.divergent.get(header(shader, lp)? as usize) == Some(&true) {
                break;
            }
            round = nest.round(lp);
        }
        push(&mut apart, round)?;
    }
    let mut leaves = filled(apart.len(), false)?;
    for &(virt, used) in &uses.used {
        let lp = apart.get(virt as usize).ok_or(Refusal::Malformed)?;
        if lp.is_some_and(|lp| !holds(shader, lp, used)) {
            *leaves.get_mut(virt as usize).ok_or(Refusal::Malformed)? = true;
        }
    }
    let mut list = Vec::new();
    let left = apart.into_iter().zip(leaves);
    for ((virt, of), (lp, leaves)) in (0u32..).zip(&shader.virtuals).zip(left) {
        let Some(lp) = lp.filter(|_| leaves) else {
            continue;
        };
        let escape = Escape {
            virt,
            words: of.words,
            lp,
            base: free,
        };
        free = past(free, of.words)?;
        push(&mut list, escape)?;
    }
    Ok((list, free))
}

#[cfg(test)]
#[path = "survey_tests.rs"]
pub(super) mod tests;
