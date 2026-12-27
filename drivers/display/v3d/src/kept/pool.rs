//! One kind of the memory a context keeps for its passes, in blocks. A frame
//! takes one as it is written and more as it comes to need them, each free again
//! once every frame in hand is a later one. Where no free one will do, one is
//! made: so a frame lies beside those in hand wherever there is memory for a
//! block more, and waits for the oldest of them where there is not.
//!
//! What the most one frame has taken comes to is assured: charged to the context
//! as memory its work needs, out of what the frame's submission was charged where
//! it was charged for that. What is held past it only lets frames lie beside each
//! other. It is charged as memory the context can do without, and goes once the
//! context's limit needs its room, or the machine does.
//!
//! What no submission is charged for is assured only the frames in hand that hold
//! it: a promise of it to those to come would be made of what they may not need.

use alloc::vec::Vec;
use core::cmp::Reverse;

use tairix_abi::driver::DmaAccess;
use tairix_abi::memory::PAGE_SIZE;
use tairix_gpu::{Job, Reserved, Upkeep};

use crate::backend::{Own, Shared, V3d};
use crate::platform::{Carve, Platform};

pub(super) const PAGE: u64 = PAGE_SIZE as u64;

/// How many times what a frame asks for the block it lies in may be where one
/// nearer can be made, and what frames have needed what is assured them.
const TIMES_NEEDED: u64 = 4;

/// `bytes` rounded up to whole pages.
pub(super) fn pages(bytes: u64) -> u64 {
    bytes.checked_next_multiple_of(PAGE).unwrap_or(u64::MAX)
}

/// `bytes` rounded up to a quarter of the largest power of two within them, and
/// to whole pages: a need growing a little at a time is met few times.
pub(super) fn rounded(bytes: u64) -> u64 {
    let quarter = (1u64 << bytes.max(1).ilog2()) / 4;
    bytes
        .checked_next_multiple_of(quarter.max(PAGE))
        .unwrap_or(u64::MAX)
}

/// What a frame asks of a pool: a block of `least` bytes or more, as near `wanted`
/// as may be, and whether its submission was charged for that.
#[derive(Copy, Clone, Debug)]
pub(super) struct Ask {
    pub(super) least: u64,
    pub(super) wanted: u64,
    pub(super) charged: bool,
}

impl Ask {
    /// A block for the `need` bytes its submission was charged for.
    pub(super) fn charged(need: u64) -> Self {
        Self {
            least: pages(need),
            wanted: rounded(need),
            charged: true,
        }
    }

    /// A block of `least` bytes, or as near `wanted` as may be, past that.
    pub(super) const fn beyond(least: u64, wanted: u64) -> Self {
        Self {
            least,
            wanted,
            charged: false,
        }
    }
}

/// A frame as it takes memory: of `job`, of the context holding `own`.
pub(crate) struct Taker<'t, P: Platform> {
    pub(crate) shared: &'t Shared<P>,
    pub(crate) own: &'t Own<P>,
    pub(crate) job: &'t Job<V3d<P>>,
    /// Its number, later frames' greater, and that of the oldest in hand: its own
    /// where none is before it.
    pub(crate) number: u64,
    pub(crate) oldest: u64,
}

impl<P: Platform> Taker<'_, P> {
    /// Whether no frame in hand is before it.
    pub(crate) const fn first(&self) -> bool {
        self.number == self.oldest
    }
}

/// A block, the number of the frame that last took it, and the bytes that one
/// asked for.
struct Block<C> {
    carve: C,
    user: u64,
    asked: u64,
}

impl<C: Carve> Block<C> {
    fn bytes(&self) -> u64 {
        self.carve.len() as u64
    }
}

/// The blocks of one kind of memory, and what pays for them.
pub(super) struct Pool<P: Platform> {
    access: DmaAccess,
    /// Whether submissions are charged past what is assured, which is then so for
    /// the frames to come too.
    promised: bool,
    blocks: Vec<Block<P::Carve>>,
    assured: Upkeep,
    spare: Upkeep,
    /// The most one frame has asked for in all since the last look back.
    needed: u64,
    /// Whether memory has been refused since then, for a block that could be done
    /// without or by the kernel: none is made for one until the next.
    refused: bool,
}

impl<P: Platform> Pool<P> {
    pub(super) fn new(access: DmaAccess, promised: bool) -> Self {
        Self {
            access,
            promised,
            blocks: Vec::new(),
            assured: Upkeep::default(),
            spare: Upkeep::default(),
            needed: 0,
            refused: false,
        }
    }

    /// The bytes assured to one frame.
    pub(super) fn assured(&self) -> u64 {
        self.assured.bytes()
    }

    /// Block `at`'s memory.
    pub(super) fn carve(&self, at: usize) -> Option<&P::Carve> {
        self.blocks.get(at).map(|block| &block.carve)
    }

    /// The bytes of every block.
    fn held(&self) -> u64 {
        let bytes = self.blocks.iter().map(Block::bytes);
        bytes.fold(0, u64::saturating_add)
    }

    /// `of` each block frame `number` took, together.
    fn taken(&self, number: u64, of: fn(&Block<P::Carve>) -> u64) -> u64 {
        let own = self.blocks.iter().filter(|block| block.user == number);
        own.map(of).fold(0, u64::saturating_add)
    }

    /// A block for the frame `to` as it asks: the free one nearest what it wants, or
    /// one made where that is far larger, which it lies in only for want of memory
    /// for another. [`None`] where there is none of either.
    pub(super) fn take(&mut self, to: &Taker<'_, P>, ask: Ask) -> Option<usize> {
        let Ask { least, wanted, .. } = ask;
        let asked = self.taken(to.number, |block| block.asked);
        let free = self.blocks.iter().enumerate().filter_map(|(at, block)| {
            let free = block.user < to.oldest && block.bytes() >= least;
            free.then(|| (at, block.bytes()))
        });
        let nearest = free.min_by_key(|(_, bytes)| bytes.abs_diff(wanted));
        let near = nearest.filter(|(_, bytes)| *bytes <= wanted.saturating_mul(TIMES_NEEDED));
        let spare = nearest.is_some() || !to.first();
        let made = || self.make(to, ask, spare);
        let at = near.map(|(at, _)| at).or_else(made);
        let at = at.or(nearest.map(|(at, _)| at))?;
        let block = self.blocks.get_mut(at)?;
        block.user = to.number;
        block.asked = block.bytes().min(wanted);
        let asked = asked.saturating_add(block.asked);
        self.needed = self.needed.max(asked);
        // A frame as large is met again however little can be spared.
        if let Some(kept) = self.short_of(asked, (to.job, ask.charged)) {
            // Of this context's memory, so not refused.
            let _ = self.assured.absorb(kept.pay());
        }
        self.respare();
        Some(at)
    }

    /// A block made for the frame `to`: as large as it wants, or as near as there is
    /// memory for. None is where it is `spare`, one the frame can do without or wait
    /// for, and memory is short.
    fn make(&mut self, to: &Taker<'_, P>, ask: Ask, spare: bool) -> Option<usize> {
        if spare && (self.refused || to.shared.platform.scarce()) {
            return None;
        }
        self.blocks.try_reserve(1).ok()?;
        let Ask { least, wanted, .. } = ask;
        let mut bytes = wanted;
        loop {
            if let Some(carve) = self.made(to, bytes, ask.charged) {
                self.blocks.push(Block {
                    carve,
                    user: 0,
                    asked: 0,
                });
                return Some(self.blocks.len() - 1);
            }
            if bytes <= least {
                self.refused |= spare;
                return None;
            }
            bytes = pages(bytes / 2).max(least);
        }
    }

    /// `bytes` more made and paid for, out of what the submission of the frame `to`
    /// was `charged` where that was for them: all the frame then has as assured, so
    /// one with nothing beside it is refused only what the limit has no room for.
    /// Refused, nothing is charged for it.
    fn made(&mut self, to: &Taker<'_, P>, bytes: u64, charged: bool) -> Option<P::Carve> {
        let len = usize::try_from(bytes).ok()?;
        let whole = self.taken(to.number, Block::bytes).checked_add(bytes)?;
        let held = self.held().checked_add(bytes)?;
        let kept = self.short_of(whole, (to.job, charged))?;
        let paid = self.assured() + kept.bytes() + self.spare.bytes();
        let spare = to.job.spare(held.saturating_sub(paid)).ok()?;
        let carve = to.own.carve(&to.shared.platform, len, self.access).ok()?;
        // Each is of this context's memory, so neither is refused.
        self.assured.absorb(kept.pay()).ok()?;
        self.spare.absorb(spare).ok()?;
        Some(carve)
    }

    /// The charge for what is assured to come to `bytes`, where there is room for
    /// it.
    fn short_of<'j>(
        &self,
        bytes: u64,
        (job, charged): (&'j Job<V3d<P>>, bool),
    ) -> Option<Reserved<'j>> {
        let short = bytes.saturating_sub(self.assured());
        let kept = if charged {
            job.keep(short)
        } else {
            job.keep_beyond(short)
        };
        kept.ok()
    }

    /// Have what is assured of what no submission is charged for be only what one of
    /// the frames numbered from `oldest`, those in hand, holds.
    pub(super) fn unpromise(&mut self, oldest: u64) {
        if !self.promised {
            self.cut(self.most_held(oldest));
        }
    }

    /// The most bytes any one of the frames numbered from `oldest` on holds.
    pub(super) fn most_held(&self, oldest: u64) -> u64 {
        let users = self.blocks.iter().map(|block| block.user);
        let in_hand = users.filter(|&user| user >= oldest);
        let held = in_hand.map(|user| self.taken(user, Block::bytes));
        held.max().unwrap_or(0)
    }

    /// Give back what pays for more than is held.
    fn respare(&mut self) {
        let wanted = self.held().saturating_sub(self.assured());
        let past = self.spare.bytes().saturating_sub(wanted);
        self.spare.release(past);
    }

    /// Have no block made that can be done without until the next look back.
    pub(super) fn refuse(&mut self) {
        self.refused = true;
    }

    /// Have what frame `number` took free.
    pub(super) fn leave(&mut self, number: u64) {
        for block in &mut self.blocks {
            if block.user == number {
                (block.user, block.asked) = (0, 0);
            }
        }
    }

    /// Whether it holds what the context can do without and that must go: its
    /// limit needs the room, or the machine is `short` of memory.
    pub(super) fn yields(&self, short: bool) -> bool {
        self.spare.bytes() > 0 && (short || self.spare.over())
    }

    /// Give that back, with none of its frames in hand, answering whether there was
    /// any.
    pub(super) fn ease(&mut self, short: bool) -> bool {
        let yields = self.yields(short);
        if yields {
            self.settle();
        }
        yields
    }

    /// Give back every block, with none of its frames in hand.
    pub(super) fn clear(&mut self) {
        self.blocks.clear();
        self.respare();
    }

    /// Give back every block but as many of the largest as what is assured pays for.
    fn settle(&mut self) {
        let mut left = self.assured();
        self.blocks
            .sort_unstable_by_key(|block| Reverse(block.bytes()));
        self.blocks.retain(|block| {
            let rest = left.checked_sub(block.bytes());
            left = rest.unwrap_or(left);
            rest.is_some()
        });
        self.respare();
    }

    /// Whether any block was taken by none of the frames numbered from `since`.
    pub(super) fn unused(&self, since: u64) -> bool {
        self.blocks.iter().any(|block| block.user < since)
    }

    /// Give back each such block, with none of its frames in hand.
    pub(super) fn drop_unused(&mut self, since: u64) {
        self.blocks.retain(|block| block.user >= since);
        self.respare();
    }

    /// What is worth assuring a frame after those looked back at, or after one of
    /// `least` bytes: what is, but where they needed far less.
    pub(super) fn worth(&self, least: u64) -> u64 {
        let (assured, needed) = (self.assured(), self.needed.max(least));
        if needed <= assured / TIMES_NEEDED {
            needed
        } else {
            assured
        }
    }

    /// Have `worth` bytes assured, what is past them held from now on as what the
    /// context can do without.
    pub(super) fn cut(&mut self, worth: u64) {
        let past = self.assured().saturating_sub(worth);
        if past > 0 {
            // Of this context's memory, so not refused.
            let _ = self.spare.absorb(self.assured.spare(past));
            self.respare();
        }
    }

    /// Look back from frame `number` on.
    pub(super) fn look_from(&mut self, number: u64) {
        self.needed = self.taken(number, |block| block.asked);
        self.refused = false;
    }
}

#[cfg(test)]
#[path = "pool_tests.rs"]
mod tests;
