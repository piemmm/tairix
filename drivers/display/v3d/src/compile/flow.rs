//! The shader's control flow as a batch runs it: which blocks run predicated,
//! because lanes may reach them apart, and where a block no lane waits for is
//! skipped to.
//!
//! A divergent branch splits the lanes until its immediate post-dominator; a
//! branch in a block run predicated splits them too, whatever its condition,
//! since a lane may be waiting past where it would jump. Blocks run in their
//! structured order, each falling into the next, so whatever lies between a
//! block whose lanes part, or one run predicated, and the farthest it leads on
//! to is predicated as well: where that ends every lane waits for what follows.
//! A block's lanes all wait for blocks it dominates, but for a loop's: lanes
//! that left it wait past its latch, which no skip but one to the end passes.
//!
//! A choice that only discards fragments parts nobody: those discarded run on beside the
//! rest, covering nothing, which every operation leaves out as it does a lane no primitive
//! covers.

use alloc::vec::Vec;

use tairix_flowgraph::{Dominators, Graph};
use tairix_shaderir::ir::{Block, Inst, Shader, Term};

use super::nest::Nest;
use super::{filled, push, Refusal};

/// The most blocks a divergent region's walk visits, over every region
/// together: a bound on the work a shader of deeply nested divergent
/// branches makes.
const MAX_REGION_STEPS: usize = 1 << 24;

/// No block: the virtual exit every exit reaches.
const NONE: u32 = u32::MAX;

/// Where a block no lane waits for is skipped to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) struct Skip {
    /// The block skipped to.
    pub to: u32,
    /// The last block the skipped one dominates: at or past `to` where the
    /// skip stops at its loop's latch, so the blocks from `to` on still run
    /// past what was skipped.
    pub last: u32,
}

/// What the compiler needs of the control flow.
pub(super) struct Flow {
    /// Whether each block runs predicated: lanes may reach it apart.
    pub divergent: Vec<bool>,
    /// Where each predicated block skips to when no lane waits for it, where
    /// skipping is worth a branch.
    pub skip: Vec<Option<Skip>>,
    /// Whether each converged block is reached from a predicated one, so its
    /// lanes may arrive waiting for it.
    pub rejoins: Vec<bool>,
    /// Whether all that come to each block come from the one before it and go straight on
    /// into it: no lane waits for it.
    pub falls: Vec<bool>,
    /// Which blocks every way into each passes.
    pub dominators: Dominators,
    /// Whether any block ends at a barrier.
    pub barrier: bool,
    /// Of each block a batch whose lanes have ended would run on past, how many have.
    pub ended: Vec<Option<Ended>>,
    /// Of each block whose choice discards some of its lanes and parts none, whether it is
    /// those its condition holds of. None comes to the next, where it would discard them.
    pub drops: Vec<Option<bool>>,
}

/// How many of a batch's lanes have ended by the end of a block.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum Ended {
    /// Every one, whichever way they came.
    All,
    /// Every one or none, by which way the batch came.
    Together,
}

/// Whether a terminator chooses among edges by a lane's value.
fn chooses(term: &Term) -> bool {
    match term {
        Term::Conditional { .. } => true,
        Term::Switch { edges, .. } => edges.len() > 1,
        Term::Branch(_) | Term::Barrier(_) | Term::Exit | Term::Kill => false,
    }
}

/// The blocks laid between block `at`, which `term` ends, and each it leads on to.
fn passed(term: &Term, at: u32, spans: &mut Vec<(u32, u32)>) -> Result<(), Refusal> {
    for edge in term.edges().filter(|edge| edge.target > at + 1) {
        push(spans, (at + 1, edge.target - 1))?;
    }
    Ok(())
}

/// Whether a terminator's choice differs between lanes.
pub(super) fn varies(term: &Term) -> bool {
    match term {
        Term::Conditional { cond, .. } => !cond.is_uniform(),
        Term::Switch {
            selector, edges, ..
        } => edges.len() > 1 && !selector.is_uniform(),
        Term::Branch(_) | Term::Barrier(_) | Term::Exit | Term::Kill => false,
    }
}

/// About how many of an ALU's operations `inst` takes, and as many more where the lanes wait
/// for memory.
fn taken(inst: &Inst) -> usize {
    const WAITS: u32 = 8;
    let count = match *inst {
        Inst::Map1 { count, .. }
        | Inst::Map2 { count, .. }
        | Inst::Map3 { count, .. }
        | Inst::Shift { count, .. }
        | Inst::Compare { count, .. }
        | Inst::Convert { count, .. }
        | Inst::AnyAll { count, .. }
        | Inst::Wide { count, .. }
        | Inst::BitField { count, .. }
        | Inst::Ldexp { count, .. } => count,
        Inst::Copy { words, .. } | Inst::Zero { words, .. } | Inst::Select { words, .. } => words,
        Inst::Linear { .. } => 4,
        Inst::Image(_) | Inst::Load { .. } | Inst::Store { .. } | Inst::Atomic { .. } => WAITS,
        _ => 1,
    };
    count as usize
}

/// The first block at or past `at` no span has filled, the chain halved as
/// it is walked.
fn first_unfilled(unfilled: &mut [u32], mut at: u32) -> Result<u32, Refusal> {
    loop {
        let next = *unfilled.get(at as usize).ok_or(Refusal::Malformed)?;
        if next == at {
            return Ok(at);
        }
        let after = *unfilled.get(next as usize).ok_or(Refusal::Malformed)?;
        *unfilled.get_mut(at as usize).ok_or(Refusal::Malformed)? = after;
        at = after;
    }
}

/// Which of `blocks` blocks, entered at the first, run before which however a program goes,
/// `edges` leading between them.
pub(super) fn dominators(blocks: usize, edges: &[(u32, u32)]) -> Result<Dominators, Refusal> {
    let graph = Graph::of(blocks, edges.iter().copied())?;
    Ok(Dominators::of(&graph, &graph.reversed()?, 0)?)
}

impl Flow {
    /// The flow of `shader`'s blocks, its entry the first, its loops nested as `nest`.
    pub(super) fn of(shader: &Shader, nest: &Nest) -> Result<Self, Refusal> {
        let blocks = shader.blocks.len();
        let exit = u32::try_from(blocks).map_err(|_| Refusal::Budget)?;
        let mut forward = Vec::new();
        let mut barrier = false;
        for (at, block) in (0u32..).zip(&shader.blocks) {
            let mut ends = true;
            for edge in block.term.edges() {
                // One past the last would pass for an end.
                if edge.target >= exit {
                    return Err(Refusal::Malformed);
                }
                push(&mut forward, (at, edge.target))?;
                ends = false;
            }
            if ends {
                push(&mut forward, (at, exit))?;
            }
            barrier |= matches!(block.term, Term::Barrier(_));
        }
        let succ = Graph::of(blocks + 1, forward.iter().copied())?;
        let pred = succ.reversed()?;
        let dominators = Dominators::of(&succ, &pred, 0)?;
        let post = Dominators::of(&pred, &succ, exit)?;
        let mut drops = Self::drops(shader, &pred)?;
        let mut divergent = Self::divergent(shader, (&succ, &post), barrier, &drops)?;
        // A batch discarded whole has no vote, and lanes that go round a loop together leave
        // it by one: before such a loop a discard has its lanes wait for the end.
        let turns = |&(at, (block, &split)): &(u32, (&Block, &bool))| {
            !split && block.term.edges().any(|edge| edge.target <= at)
        };
        let looped = (0u32..).zip(shader.blocks.iter().zip(&divergent));
        if let Some((latch, _)) = looped.filter(turns).last() {
            let before = drops.iter_mut().take(latch as usize);
            if before.filter_map(Option::take).count() > 0 {
                divergent = Self::divergent(shader, (&succ, &post), barrier, &drops)?;
            }
        }
        for (drop, &split) in drops.iter_mut().zip(&divergent) {
            // Of lanes that came apart, those here alone discard theirs.
            *drop = drop.filter(|_| !split);
        }
        let ended = Self::ended(shader, &divergent)?;
        let skip = Self::skips(shader, &dominators, nest, (&divergent, &ended))?;
        let mut rejoins = filled(blocks, false)?;
        let split = |b: u32| divergent.get(b as usize).copied().unwrap_or(false);
        for &(from, to) in &forward {
            if split(from) && !split(to) {
                if let Some(slot) = rejoins.get_mut(to as usize) {
                    *slot = true;
                }
            }
        }
        let mut falls = filled(blocks, false)?;
        for ((at, falls), before) in (1u32..).zip(falls.iter_mut().skip(1)).zip(&shader.blocks) {
            // A lane leaving a latch for what follows waits for those that go round again.
            *falls = matches!(before.term, Term::Branch(_) | Term::Conditional { .. })
                && before.term.edges().all(|edge| edge.target >= at)
                && pred.successors(at).iter().all(|&from| from + 1 == at);
        }
        Ok(Self {
            divergent,
            skip,
            rejoins,
            falls,
            dominators,
            barrier,
            ended,
            drops,
        })
    }

    /// Whether no lane comes to block `at`: the block before discards what would.
    pub(super) fn unreached(&self, at: u32) -> bool {
        let before = at.checked_sub(1).and_then(|at| self.drops.get(at as usize));
        before.is_some_and(Option::is_some)
    }

    /// Of each block that chooses by a lane's value between discarding its fragment and going
    /// on past that, whether it discards those its condition holds of: where that is all the
    /// next block does, and for it alone. One whose others go back is a loop's way out.
    fn drops(shader: &Shader, pred: &Graph) -> Result<Vec<Option<bool>>, Refusal> {
        let mut drops = filled(shader.blocks.len(), None)?;
        let blocks = shader.blocks.iter().zip(shader.blocks.iter().skip(1));
        for ((next, (block, after)), drop) in (1u32..).zip(blocks).zip(&mut drops) {
            let Term::Conditional { then, other, .. } = &block.term else {
                continue;
            };
            let discards = after.term == Term::Kill
                && after.insts.is_empty()
                && pred.successors(next).len() == 1;
            let on = then.target == next;
            let (arm, kept) = if on { (then, other) } else { (other, then) };
            let forward = arm.target == next && kept.target > next;
            if discards && forward && varies(&block.term) {
                *drop = Some(on);
            }
        }
        Ok(drops)
    }

    /// Where a whole batch may have ended by a block's end: by the last of a run of predicated
    /// blocks some of which lanes end in, those past it run by every lane that comes to them.
    /// Of lanes that part, none meet again in such a block where one of them ended.
    fn ended(shader: &Shader, divergent: &[bool]) -> Result<Vec<Option<Ended>>, Refusal> {
        let mut ended = filled(divergent.len(), None)?;
        let mut first = 0;
        for run in divergent.chunk_by(|a, b| a == b) {
            let past = first + run.len();
            let blocks = shader.blocks.get(first..past).unwrap_or(&[]);
            let ends = |block: &Block| matches!(block.term, Term::Exit | Term::Kill);
            if run.first() == Some(&true) && past < shader.blocks.len() && blocks.iter().any(ends) {
                let mut edges = blocks.iter().flat_map(|block| block.term.edges());
                let leaves = edges.any(|edge| edge.target as usize >= past);
                *ended.get_mut(past - 1).ok_or(Refusal::Malformed)? =
                    Some(if leaves { Ended::Together } else { Ended::All });
            }
            first = past;
        }
        Ok(ended)
    }

    /// Each block reached from a divergent branch, but for one of `drops`, before its
    /// immediate post-dominator, a branch in such a block divergent in turn, and every
    /// block laid out between such a branch or any of those and one it leads on
    /// to, which runs as the lanes that left pass it. Where a barrier keeps an
    /// ended lane running to the end, every block after a return is predicated
    /// too.
    fn divergent(
        shader: &Shader,
        (succ, post): (&Graph, &Dominators),
        barrier: bool,
        drops: &[Option<bool>],
    ) -> Result<Vec<bool>, Refusal> {
        let blocks = shader.blocks.len();
        let mut divergent = filled(blocks, false)?;
        let mut branched = filled(blocks, false)?;
        let mut pending = Vec::new();
        let mut spans: Vec<(u32, u32)> = Vec::new();
        for ((at, block), drop) in (0u32..).zip(&shader.blocks).zip(drops) {
            if varies(&block.term) && drop.is_none() {
                push(&mut pending, at)?;
                passed(&block.term, at, &mut spans)?;
                *branched.get_mut(at as usize).ok_or(Refusal::Malformed)? = true;
            }
        }
        if barrier {
            let last = u32::try_from(blocks).map_err(|_| Refusal::Budget)?;
            for (at, block) in (0u32..).zip(&shader.blocks) {
                if matches!(block.term, Term::Exit) && at + 1 < last {
                    push(&mut spans, (at + 1, last - 1))?;
                }
            }
        }
        let mut steps = 0usize;
        let mut seen = filled(blocks + 1, NONE)?;
        let mut walk = Vec::new();
        // The first block at or past each that no span has filled, so each
        // block is filled once however many spans hold it.
        let mut unfilled: Vec<u32> =
            (0..=u32::try_from(blocks).map_err(|_| Refusal::Budget)?).collect();
        loop {
            while let Some(branch) = pending.pop() {
                let stop = post.idom(branch).unwrap_or(NONE);
                walk.clear();
                for &next in succ.successors(branch) {
                    push(&mut walk, next)?;
                }
                while let Some(node) = walk.pop() {
                    if node == stop || node as usize >= blocks {
                        continue;
                    }
                    let mark = seen.get_mut(node as usize).ok_or(Refusal::Malformed)?;
                    if *mark == branch {
                        continue;
                    }
                    *mark = branch;
                    steps += 1;
                    if steps > MAX_REGION_STEPS {
                        return Err(Refusal::Budget);
                    }
                    push(&mut spans, (node, node))?;
                    for &next in succ.successors(node) {
                        push(&mut walk, next)?;
                    }
                }
            }
            // A span filled: a block it adds may branch in turn, and pass others.
            let Some((lo, hi)) = spans.pop() else {
                break;
            };
            let mut at = first_unfilled(&mut unfilled, lo)?;
            while at <= hi {
                *divergent.get_mut(at as usize).ok_or(Refusal::Malformed)? = true;
                let term = &shader
                    .blocks
                    .get(at as usize)
                    .ok_or(Refusal::Malformed)?
                    .term;
                passed(term, at, &mut spans)?;
                let branched = branched.get_mut(at as usize).ok_or(Refusal::Malformed)?;
                if chooses(term) && !*branched {
                    *branched = true;
                    push(&mut pending, at)?;
                }
                *unfilled.get_mut(at as usize).ok_or(Refusal::Malformed)? = at + 1;
                at = first_unfilled(&mut unfilled, at + 1)?;
            }
        }
        Ok(divergent)
    }

    /// Where each predicated block skips to when no lane waits for it: past
    /// the blocks it dominates when those follow it in a run, or to the end
    /// where every lane has ended by theirs; but otherwise never past its
    /// innermost loop's latch, nor across a barrier, and only past enough work
    /// to repay the branch.
    fn skips(
        shader: &Shader,
        dominators: &Dominators,
        nest: &Nest,
        (divergent, ended): (&[bool], &[Option<Ended>]),
    ) -> Result<Vec<Option<Skip>>, Refusal> {
        /// The work a skip must pass over to repay its branch and what tells whether to
        /// take it, which every batch that does not takes besides.
        const WORTH: usize = 24;
        let blocks = shader.blocks.len();
        // A block's dominated blocks all follow it, so they are the run after
        // it exactly when their count reaches as far as the furthest.
        let mut size = filled(blocks, 1u32)?;
        let mut furthest: Vec<u32> =
            (0..u32::try_from(blocks).map_err(|_| Refusal::Budget)?).collect();
        for at in (1..blocks).rev() {
            let block = u32::try_from(at).map_err(|_| Refusal::Budget)?;
            let Some(parent) = dominators.idom(block) else {
                continue;
            };
            let (s, f) = (
                size.get(at).copied().unwrap_or(1),
                furthest.get(at).copied().unwrap_or(0),
            );
            if let Some(slot) = size.get_mut(parent as usize) {
                *slot += s;
            }
            if let Some(slot) = furthest.get_mut(parent as usize) {
                *slot = (*slot).max(f);
            }
        }
        let mut barriers = filled(blocks + 1, 0u32)?;
        let mut work = filled(blocks + 1, 0usize)?;
        for (at, block) in shader.blocks.iter().enumerate() {
            let b = u32::from(matches!(block.term, Term::Barrier(_)));
            let (pb, pw) = (
                barriers.get(at).copied().unwrap_or(0),
                work.get(at).copied().unwrap_or(0),
            );
            *barriers.get_mut(at + 1).ok_or(Refusal::Malformed)? = pb + b;
            let own: usize = block.insts.iter().map(taken).sum();
            *work.get_mut(at + 1).ok_or(Refusal::Malformed)? = pw + own;
        }
        let mut skip = filled(blocks, None)?;
        for (at, block) in (0..blocks).zip(0u32..) {
            if !divergent.get(at).copied().unwrap_or(false) {
                continue;
            }
            let (s, f) = (
                size.get(at).copied().unwrap_or(1) as usize,
                furthest.get(at).copied().unwrap_or(0) as usize,
            );
            if f + 1 - at != s {
                continue;
            }
            let mut to = f + 1;
            if let Some(end) = nest.latch(shader, block) {
                to = to.min(end as usize);
            }
            if to <= at {
                continue;
            }
            let crosses =
                barriers.get(to).copied().unwrap_or(0) != barriers.get(at).copied().unwrap_or(0);
            let passed = work.get(to).copied().unwrap_or(0) - work.get(at).copied().unwrap_or(0);
            // Past where the lanes may all have ended nothing may be skipped to but the end.
            let after = ended.get(to - 1).copied().flatten();
            let to = match after {
                Some(Ended::All) => blocks,
                _ => to,
            };
            if !crosses && passed >= WORTH && after != Some(Ended::Together) {
                *skip.get_mut(at).ok_or(Refusal::Malformed)? = Some(Skip {
                    to: u32::try_from(to).map_err(|_| Refusal::Budget)?,
                    last: u32::try_from(f).map_err(|_| Refusal::Budget)?,
                });
            }
        }
        Ok(skip)
    }
}
