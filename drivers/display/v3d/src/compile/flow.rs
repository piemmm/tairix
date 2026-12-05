//! The shader's control flow as a batch runs it: which blocks run predicated,
//! because lanes may reach them apart, and where a block no lane waits for is
//! skipped to.
//!
//! A divergent branch splits the lanes until its immediate post-dominator; a
//! branch in a block run predicated splits them too, whatever its condition,
//! since a lane may be waiting past where it would jump. Blocks run in their
//! structured order, so a block's lanes all wait for blocks it dominates, but
//! for a loop's: lanes that left it wait past its latch, which is never
//! skipped past.

use alloc::vec::Vec;

use tairix_shaderir::ir::{Shader, Term};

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
    /// Each block's immediate dominator, the entry its own.
    pub idom: Vec<u32>,
    /// Whether any block ends at a barrier.
    pub barrier: bool,
}

/// Each block's successors.
fn successors(term: &Term, f: &mut dyn FnMut(u32)) {
    match term {
        Term::Branch(edge) | Term::Barrier(edge) => f(edge.target),
        Term::Conditional { then, other, .. } => {
            f(then.target);
            f(other.target);
        }
        Term::Switch { edges, .. } => edges.iter().for_each(|edge| f(edge.target)),
        Term::Exit | Term::Kill => {}
    }
}

/// Whether a terminator chooses among edges by a lane's value.
fn chooses(term: &Term) -> bool {
    match term {
        Term::Conditional { .. } => true,
        Term::Switch { edges, .. } => edges.len() > 1,
        Term::Branch(_) | Term::Barrier(_) | Term::Exit | Term::Kill => false,
    }
}

/// Whether a terminator's choice differs between lanes.
fn varies(term: &Term) -> bool {
    match term {
        Term::Conditional { cond, .. } => !cond.is_uniform(),
        Term::Switch {
            selector, edges, ..
        } => edges.len() > 1 && !selector.is_uniform(),
        Term::Branch(_) | Term::Barrier(_) | Term::Exit | Term::Kill => false,
    }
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

/// A graph's edges in compressed rows.
struct Graph {
    starts: Vec<u32>,
    targets: Vec<u32>,
}

impl Graph {
    fn of(nodes: usize, edges: &[(u32, u32)]) -> Result<Self, Refusal> {
        let mut starts = filled(nodes + 1, 0u32)?;
        for &(from, _) in edges {
            let at = starts
                .get_mut(from as usize + 1)
                .ok_or(Refusal::Malformed)?;
            *at += 1;
        }
        for at in 1..starts.len() {
            let before = starts.get(at - 1).copied().unwrap_or(0);
            if let Some(slot) = starts.get_mut(at) {
                *slot += before;
            }
        }
        let mut fill = starts.clone();
        let mut targets = filled(edges.len(), 0u32)?;
        for &(from, to) in edges {
            let slot = fill.get_mut(from as usize).ok_or(Refusal::Malformed)?;
            *targets.get_mut(*slot as usize).ok_or(Refusal::Malformed)? = to;
            *slot += 1;
        }
        Ok(Self { starts, targets })
    }

    fn of_node(&self, node: u32) -> &[u32] {
        let from = self.starts.get(node as usize).copied().unwrap_or(0) as usize;
        let to = self.starts.get(node as usize + 1).copied().unwrap_or(0) as usize;
        self.targets.get(from..to).unwrap_or(&[])
    }

    /// The nodes reached from `root` in reverse postorder, and each node's
    /// place in it, `NONE` for one not reached.
    fn reverse_postorder(&self, root: u32) -> Result<(Vec<u32>, Vec<u32>), Refusal> {
        let nodes = self.starts.len() - 1;
        let mut place = filled(nodes, NONE)?;
        let mut order = Vec::new();
        let mut stack: Vec<(u32, u32)> = Vec::new();
        let mut seen = filled(nodes, false)?;
        push(&mut stack, (root, 0))?;
        *seen.get_mut(root as usize).ok_or(Refusal::Malformed)? = true;
        while let Some(&mut (node, ref mut next)) = stack.last_mut() {
            if let Some(&child) = self.of_node(node).get(*next as usize) {
                *next += 1;
                let mark = seen.get_mut(child as usize).ok_or(Refusal::Malformed)?;
                if !*mark {
                    *mark = true;
                    push(&mut stack, (child, 0))?;
                }
            } else {
                push(&mut order, node)?;
                stack.pop();
            }
        }
        order.reverse();
        for (at, &node) in order.iter().enumerate() {
            *place.get_mut(node as usize).ok_or(Refusal::Malformed)? =
                u32::try_from(at).map_err(|_| Refusal::Budget)?;
        }
        Ok((order, place))
    }

    /// Each node's immediate dominator from `root` over `preds`, `NONE` for
    /// a node not reached (Cooper, Harvey and Kennedy's iteration).
    fn dominators(&self, preds: &Self, root: u32) -> Result<Vec<u32>, Refusal> {
        let (order, place) = self.reverse_postorder(root)?;
        let nodes = self.starts.len() - 1;
        let mut idom = filled(nodes, NONE)?;
        *idom.get_mut(root as usize).ok_or(Refusal::Malformed)? = root;
        let rank = |node: u32| place.get(node as usize).copied().unwrap_or(NONE);
        let mut changed = true;
        while changed {
            changed = false;
            for &node in order.iter().skip(1) {
                let mut new = NONE;
                for &pred in preds.of_node(node) {
                    if idom.get(pred as usize).copied().unwrap_or(NONE) == NONE {
                        continue;
                    }
                    new = if new == NONE {
                        pred
                    } else {
                        let (mut a, mut b) = (pred, new);
                        while a != b {
                            while rank(a) > rank(b) {
                                a = idom.get(a as usize).copied().ok_or(Refusal::Malformed)?;
                            }
                            while rank(b) > rank(a) {
                                b = idom.get(b as usize).copied().ok_or(Refusal::Malformed)?;
                            }
                        }
                        a
                    };
                }
                let slot = idom.get_mut(node as usize).ok_or(Refusal::Malformed)?;
                if new != NONE && *slot != new {
                    *slot = new;
                    changed = true;
                }
            }
        }
        Ok(idom)
    }
}

impl Flow {
    /// The flow of `shader`'s blocks, its entry the first.
    pub(super) fn of(shader: &Shader) -> Result<Self, Refusal> {
        let blocks = shader.blocks.len();
        let count = u32::try_from(blocks).map_err(|_| Refusal::Budget)?;
        let exit = count;
        let mut forward = Vec::new();
        let mut barrier = false;
        for (at, block) in (0u32..).zip(&shader.blocks) {
            let mut fail = false;
            let mut any = false;
            successors(&block.term, &mut |to| {
                any = true;
                fail |= to >= count || push(&mut forward, (at, to)).is_err();
            });
            if fail {
                return Err(Refusal::Malformed);
            }
            if !any {
                push(&mut forward, (at, exit))?;
            }
            barrier |= matches!(block.term, Term::Barrier(_));
        }
        let mut backward = Vec::new();
        for &(from, to) in &forward {
            push(&mut backward, (to, from))?;
        }
        let succ = Graph::of(blocks + 1, &forward)?;
        let pred = Graph::of(blocks + 1, &backward)?;
        let idom = succ.dominators(&pred, 0)?;
        let post = pred.dominators(&succ, exit)?;

        // Each block's innermost loop's latch: the loop of the shortest span
        // holding it, whatever order the loops are listed in.
        let mut latch: Vec<Option<(u32, u32)>> = filled(blocks, None)?;
        for lp in &shader.loops {
            if lp.header > lp.end || lp.end >= count {
                return Err(Refusal::Malformed);
            }
            let span = lp.end - lp.header;
            for at in lp.header..=lp.end {
                let slot = latch.get_mut(at as usize).ok_or(Refusal::Malformed)?;
                if slot.is_none_or(|(inner, _)| span < inner) {
                    *slot = Some((span, lp.end));
                }
            }
        }
        let latch: Vec<Option<u32>> = latch.into_iter().map(|l| l.map(|(_, end)| end)).collect();

        let divergent = Self::divergent(shader, &succ, &post, barrier)?;
        let skip = Self::skips(shader, &idom, &latch, &divergent)?;
        let mut rejoins = filled(blocks, false)?;
        let split = |b: u32| divergent.get(b as usize).copied().unwrap_or(false);
        for &(from, to) in &forward {
            if split(from) && !split(to) {
                if let Some(slot) = rejoins.get_mut(to as usize) {
                    *slot = true;
                }
            }
        }
        let mut idom = idom;
        idom.truncate(blocks);
        Ok(Self {
            divergent,
            skip,
            rejoins,
            idom,
            barrier,
        })
    }

    /// Each block reached from a divergent branch before its immediate
    /// post-dominator, a branch in such a block divergent in turn, and every
    /// block laid out between two of a region's, which runs as the region's
    /// lanes pass it. Where a barrier keeps an ended lane running to the end,
    /// every block after a return is predicated too.
    fn divergent(
        shader: &Shader,
        succ: &Graph,
        ipdom: &[u32],
        barrier: bool,
    ) -> Result<Vec<bool>, Refusal> {
        let blocks = shader.blocks.len();
        let mut divergent = filled(blocks, false)?;
        let mut branched = filled(blocks, false)?;
        let mut pending = Vec::new();
        for (at, block) in (0u32..).zip(&shader.blocks) {
            if varies(&block.term) {
                push(&mut pending, at)?;
                *branched.get_mut(at as usize).ok_or(Refusal::Malformed)? = true;
            }
        }
        let mut spans: Vec<(u32, u32)> = Vec::new();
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
                let stop = ipdom.get(branch as usize).copied().unwrap_or(NONE);
                walk.clear();
                for &next in succ.of_node(branch) {
                    push(&mut walk, next)?;
                }
                let mut span: Option<(u32, u32)> = None;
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
                    span = Some(span.map_or((node, node), |(lo, hi)| (lo.min(node), hi.max(node))));
                    *divergent.get_mut(node as usize).ok_or(Refusal::Malformed)? = true;
                    let term = &shader
                        .blocks
                        .get(node as usize)
                        .ok_or(Refusal::Malformed)?
                        .term;
                    let branched = branched.get_mut(node as usize).ok_or(Refusal::Malformed)?;
                    if chooses(term) && !*branched {
                        *branched = true;
                        push(&mut pending, node)?;
                    }
                    for &next in succ.of_node(node) {
                        push(&mut walk, next)?;
                    }
                }
                if let Some(span) = span {
                    push(&mut spans, span)?;
                }
            }
            // A region's span filled: a block it adds may branch in turn.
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
    /// the blocks it dominates when those follow it in a run, but never past
    /// its innermost loop's latch or across a barrier, and only past enough
    /// work to repay the branch.
    fn skips(
        shader: &Shader,
        idom: &[u32],
        latch: &[Option<u32>],
        divergent: &[bool],
    ) -> Result<Vec<Option<Skip>>, Refusal> {
        /// The IR instructions a skip must pass over to repay its branch.
        const WORTH: usize = 6;
        let blocks = shader.blocks.len();
        // A block's dominated blocks all follow it, so they are the run after
        // it exactly when their count reaches as far as the furthest.
        let mut size = filled(blocks, 1u32)?;
        let mut furthest: Vec<u32> =
            (0..u32::try_from(blocks).map_err(|_| Refusal::Budget)?).collect();
        for at in (1..blocks).rev() {
            let parent = idom.get(at).copied().unwrap_or(NONE);
            if parent == NONE || parent as usize >= blocks || parent as usize == at {
                continue;
            }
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
            *work.get_mut(at + 1).ok_or(Refusal::Malformed)? = pw + block.insts.len() + 1;
        }
        let mut skip = filled(blocks, None)?;
        for at in 0..blocks {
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
            if let Some(end) = latch.get(at).copied().flatten() {
                to = to.min(end as usize);
            }
            if to <= at + 1 {
                continue;
            }
            let crosses =
                barriers.get(to).copied().unwrap_or(0) != barriers.get(at).copied().unwrap_or(0);
            let passed = work.get(to).copied().unwrap_or(0) - work.get(at).copied().unwrap_or(0);
            if !crosses && passed >= WORTH {
                *skip.get_mut(at).ok_or(Refusal::Malformed)? = Some(Skip {
                    to: u32::try_from(to).map_err(|_| Refusal::Budget)?,
                    last: u32::try_from(f).map_err(|_| Refusal::Budget)?,
                });
            }
        }
        Ok(skip)
    }
}
