//! A shader's loops as they nest: each a run of blocks from its header to its
//! latch, one inside another within its run.

use alloc::vec::Vec;

use tairix_shaderir::ir::Shader;

use super::{filled, push, Refusal};

/// Each loop's enclosing loop, and each block's innermost loop.
pub(super) struct Nest {
    parent: Vec<Option<u32>>,
    innermost: Vec<Option<u32>>,
}

impl Nest {
    /// The nest of `shader`'s loops, refused where one is no run of its blocks.
    pub(super) fn of(shader: &Shader) -> Result<Self, Refusal> {
        let count = u32::try_from(shader.blocks.len()).map_err(|_| Refusal::Budget)?;
        let mut order: Vec<(u32, core::cmp::Reverse<u32>, u32)> = Vec::new();
        for (at, lp) in (0u32..).zip(&shader.loops) {
            if lp.header > lp.end || lp.end >= count {
                return Err(Refusal::Malformed);
            }
            push(&mut order, (lp.header, core::cmp::Reverse(lp.end), at))?;
        }
        order.sort_unstable();
        let mut parent = filled(shader.loops.len(), None)?;
        let mut innermost = filled(shader.blocks.len(), None)?;
        let mut open: Vec<(u32, u32)> = Vec::new();
        let mut next = order.into_iter().peekable();
        for (block, slot) in (0u32..).zip(&mut innermost) {
            while open.last().is_some_and(|&(end, _)| end < block) {
                open.pop();
            }
            while let Some((_, end, at)) = next.next_if(|&(header, ..)| header == block) {
                let round = open.last().map(|&(_, at)| at);
                *parent.get_mut(at as usize).ok_or(Refusal::Malformed)? = round;
                push(&mut open, (end.0, at))?;
            }
            *slot = open.last().map(|&(_, at)| at);
        }
        Ok(Self { parent, innermost })
    }

    /// The innermost loop holding `block`.
    pub(super) fn innermost(&self, block: u32) -> Option<u32> {
        self.innermost.get(block as usize).copied().flatten()
    }

    /// The loop just round loop `lp`.
    pub(super) fn round(&self, lp: u32) -> Option<u32> {
        self.parent.get(lp as usize).copied().flatten()
    }

    /// The latch of the innermost loop of `shader` holding `block`.
    pub(super) fn latch(&self, shader: &Shader, block: u32) -> Option<u32> {
        let lp = shader.loops.get(self.innermost(block)? as usize)?;
        Some(lp.end)
    }

    /// The loops of `shader` holding block `from` and not block `to`, innermost first.
    pub(super) fn left<'a>(
        &'a self,
        shader: &'a Shader,
        from: u32,
        to: u32,
    ) -> impl Iterator<Item = u32> + 'a {
        core::iter::successors(self.innermost(from), |&lp| self.round(lp))
            .take_while(move |&lp| !holds(shader, lp, to))
    }
}

/// Whether loop `lp` of `shader` holds `block`.
pub(super) fn holds(shader: &Shader, lp: u32, block: u32) -> bool {
    shader
        .loops
        .get(lp as usize)
        .is_some_and(|l| (l.header..=l.end).contains(&block))
}

/// The block loop `lp` of `shader` starts at.
pub(super) fn header(shader: &Shader, lp: u32) -> Result<u32, Refusal> {
    let lp = shader.loops.get(lp as usize).ok_or(Refusal::Malformed)?;
    Ok(lp.header)
}
