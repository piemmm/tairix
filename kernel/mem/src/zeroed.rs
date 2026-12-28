//! Memory that reads as zeros, and memory that may not.
//!
//! No program may read what another left behind, so what one held is cleared
//! as it is given back. The pool keeps which frames were
//! ([`FrameAllocator`](crate::frame::FrameAllocator)), and only the others are
//! cleared as they are drawn: nothing is cleared twice, nor what its drawer
//! writes whole. [`Zeroed`] is the claim whoever cleared hands to the pool, and
//! the pool to whoever maps.

use core::ops::Deref;

use crate::frame::{Chunks, Frame, FrameBlock, FrameCount, PAGE_SIZE};
use crate::phys::PhysMap;
use crate::ptr::slice_within;

/// Frames as their holder names them: one, or blocks of them.
pub trait Frames {
    /// Each run of contiguous frames: its first, and how many it has.
    fn runs(&self) -> impl Iterator<Item = (Frame, FrameCount)>;
}

impl Frames for Frame {
    fn runs(&self) -> impl Iterator<Item = (Frame, FrameCount)> {
        core::iter::once((*self, 1))
    }
}

impl Frames for FrameBlock {
    fn runs(&self) -> impl Iterator<Item = (Frame, FrameCount)> {
        core::iter::once((self.frame, 1 << self.order))
    }
}

impl<T: Deref<Target = [FrameBlock]>> Frames for T {
    fn runs(&self) -> impl Iterator<Item = (Frame, FrameCount)> {
        self.iter().flat_map(FrameBlock::runs)
    }
}

/// Memory that reads as zeros.
///
/// Made by clearing it, or by the pool from memory given back as such.
#[derive(Debug, PartialEq, Eq)]
#[must_use = "memory dropped is memory nobody gives back"]
pub struct Zeroed<T>(T);

impl<T: Frames> Zeroed<T> {
    /// `memory`, cleared through the direct map `phys`.
    ///
    /// It must be the caller's alone: drawn by it, and past the reach of every
    /// mapping, TLB and device that could write it.
    ///
    /// # Errors
    ///
    /// `memory`, some of it perhaps cleared, where `phys` does not reach it all.
    pub fn clear(phys: &dyn PhysMap, memory: T) -> Result<Self, T> {
        let reached = memory
            .runs()
            .all(|(start, frames)| clear_run(phys, start, frames));
        if reached {
            Ok(Self(memory))
        } else {
            Err(memory)
        }
    }
}

impl<T> Zeroed<T> {
    /// Vouch for `memory`.
    ///
    /// # Safety
    ///
    /// It reads as zeros, and nothing can write it but through the result: the
    /// CPUs and devices walk page tables in memory vouched for here, and
    /// programs are shown the rest.
    pub const unsafe fn vouched(memory: T) -> Self {
        Self(memory)
    }

    /// The memory, for its holder to write.
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> Deref for Zeroed<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

/// What memory holds, as far as is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Holds {
    /// Zeros.
    Zeros,
    /// Zeros in each frame the pool's record says so of, unwritten since it was
    /// drawn, and anything in the rest.
    AsRecorded,
    /// Anything: whoever held it may have written it.
    Anything,
}

/// Memory as it crosses the pool's edge, either way, with what is known of what
/// it holds.
///
/// Drawn, it may hold what its last holder left, so no program is shown it
/// before it is [`Zeroed`] or written whole. A holder takes it out
/// ([`into_inner`](Self::into_inner)) to write it, so handed back as it was
/// drawn it holds what it did.
#[derive(Debug, PartialEq, Eq)]
#[must_use = "memory dropped is memory nobody gives back"]
pub struct Pooled<T> {
    memory: T,
    holds: Holds,
}

impl<T> Pooled<T> {
    pub(crate) const fn holding(memory: T, holds: Holds) -> Self {
        Self { memory, holds }
    }

    /// `memory` as the pool draws it, `zeroed` where its record says that every
    /// frame of it reads as zeros.
    pub(crate) const fn drawn(memory: T, zeroed: bool) -> Self {
        let holds = if zeroed {
            Holds::Zeros
        } else {
            Holds::AsRecorded
        };
        Self::holding(memory, holds)
    }

    pub(crate) const fn holds(&self) -> Holds {
        self.holds
    }

    /// Whether all of it is known to read as zeros.
    #[must_use]
    pub const fn is_zeroed(&self) -> bool {
        matches!(self.holds, Holds::Zeros)
    }

    /// The memory, whatever it holds: for a holder that shows it to no
    /// program, or writes it whole first.
    pub fn into_inner(self) -> T {
        self.memory
    }
}

impl<T> Deref for Pooled<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.memory
    }
}

/// Memory its holder may have written.
impl<T: Frames> From<T> for Pooled<T> {
    fn from(memory: T) -> Self {
        Self::holding(memory, Holds::Anything)
    }
}

impl<T> From<Zeroed<T>> for Pooled<T> {
    fn from(memory: Zeroed<T>) -> Self {
        Self::holding(memory.0, Holds::Zeros)
    }
}

impl Pooled<FrameBlock> {
    /// Its first frame: all of it, for a block of one.
    pub(crate) fn into_first_frame(self) -> Pooled<Frame> {
        Pooled::holding(self.memory.frame, self.holds)
    }

    /// The block, as a draw of several holds one.
    pub fn into_chunks(self) -> Pooled<Chunks> {
        let mut chunks = Chunks::new();
        // The first block sits inline, so the push allocates nothing.
        let _ = chunks.try_push(self.memory);
        Pooled::holding(chunks, self.holds)
    }
}

impl Pooled<Frame> {
    /// The frame reading as zeros: cleared through the direct map `phys`
    /// unless it is known to already.
    ///
    /// # Errors
    ///
    /// The frame, to give back, where `phys` does not reach it.
    pub fn zeroed(self, phys: &dyn PhysMap) -> Result<Zeroed<Frame>, Self> {
        let reached = if self.is_zeroed() {
            reaches(phys, self.memory, 1)
        } else {
            clear_run(phys, self.memory, 1)
        };
        if reached {
            Ok(vouch(phys, self.memory))
        } else {
            Err(self)
        }
    }

    /// The frame holding `content` from its start and zeros after it, written
    /// through the direct map `phys`.
    ///
    /// # Errors
    ///
    /// The frame, unwritten and to give back, where `phys` does not reach it or
    /// `content` is longer than it.
    pub fn filled(self, phys: &dyn PhysMap, content: &[u8]) -> Result<Frame, Self> {
        let page = reach(phys, self.memory, 1);
        let Some((head, tail)) = page.and_then(|page| page.split_at_mut_checked(content.len()))
        else {
            return Err(self);
        };
        head.copy_from_slice(content);
        if self.is_zeroed() {
            debug_assert!(
                !CHECKED || is_zeros(tail),
                "{:?} was not clear",
                self.memory
            );
        } else {
            tairix_pagezero::zero(tail);
        }
        Ok(self.memory)
    }
}

/// Whether what the pool says memory holds is checked against it: in host
/// tests alone, whose direct map is ordinary memory.
const CHECKED: bool = cfg!(any(test, feature = "host-tests"));

/// Vouch for `memory`, its holder's alone, every frame of it cleared or known
/// by the pool to read as zeros.
pub(crate) fn vouch<T: Frames>(phys: &dyn PhysMap, memory: T) -> Zeroed<T> {
    if CHECKED {
        for (start, frames) in memory.runs() {
            let zeroed = reach(phys, start, frames).is_none_or(|bytes| is_zeros(bytes));
            debug_assert!(zeroed, "{start:?} and the {frames} from it were not clear");
        }
    }
    Zeroed(memory)
}

/// Whether the direct map `phys` reaches the `frames` frames from `start`.
pub(crate) fn reaches(phys: &dyn PhysMap, start: Frame, frames: FrameCount) -> bool {
    reach(phys, start, frames).is_some()
}

/// Clear the `frames` frames from `start`, their holder's alone, through the
/// direct map `phys`, answering whether it reaches them.
pub(crate) fn clear_run(phys: &dyn PhysMap, start: Frame, frames: FrameCount) -> bool {
    reach(phys, start, frames)
        .map(tairix_pagezero::zero)
        .is_some()
}

/// The `frames` frames from `start`, their holder's alone, as the direct map
/// `phys` reaches them.
fn reach<'a>(phys: &dyn PhysMap, start: Frame, frames: FrameCount) -> Option<&'a mut [u8]> {
    let len = frames.checked_mul(PAGE_SIZE)?;
    let base = phys.translate(start.start(), len)?;
    // SAFETY: `translate` reached `len` bytes of the frames, which whoever
    // drew them holds alone: no mapping, TLB or device can touch them.
    unsafe { slice_within(base.as_ptr(), len, 0, len) }
}

/// Whether every one of `bytes` is zero.
fn is_zeros(bytes: &[u8]) -> bool {
    static ZEROS: [u8; PAGE_SIZE] = [0; PAGE_SIZE];
    bytes
        .chunks(PAGE_SIZE)
        .all(|chunk| *chunk == ZEROS[..chunk.len()])
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;
    use crate::frame::PhysAddr;
    use crate::phys::SimPhysMap;
    use alloc::vec::Vec;

    /// The first frame of the simulated RAM.
    const FIRST: Frame = Frame(16);

    fn ram(frames: usize) -> SimPhysMap {
        SimPhysMap::new(FIRST.start(), frames * PAGE_SIZE)
    }

    /// What the `frames` frames from `start` hold.
    fn held(ram: &SimPhysMap, start: Frame, frames: usize) -> Vec<u8> {
        let len = frames * PAGE_SIZE;
        let base = ram.translate(start.start(), len).expect("in the RAM");
        // SAFETY: the RAM is the test's, and nothing writes it meanwhile.
        unsafe { core::slice::from_raw_parts(base.as_ptr(), len) }.to_vec()
    }

    fn stale(bytes: &[u8]) -> bool {
        bytes.iter().all(|&byte| byte == SimPhysMap::STALE)
    }

    #[test]
    fn a_frame_not_known_to_read_as_zeros_is_cleared_and_no_other() {
        let ram = ram(3);
        let frame = Pooled::from(Frame(17)).zeroed(&ram).expect("in reach");
        assert_eq!(*frame, Frame(17));
        assert!(is_zeros(&held(&ram, Frame(17), 1)));
        assert!(stale(&held(&ram, Frame(16), 1)) && stale(&held(&ram, Frame(18), 1)));
    }

    /// A frame the pool knows to read as zeros is taken at its word: here,
    /// where the pool is wrong, the host tests' check of it says so.
    #[test]
    #[should_panic(expected = "were not clear")]
    fn a_frame_known_to_read_as_zeros_is_not_cleared_again() {
        let _ = Pooled::drawn(FIRST, true).zeroed(&ram(1));
    }

    #[test]
    #[should_panic(expected = "was not clear")]
    fn the_rest_of_a_filled_frame_known_to_read_as_zeros_is_not_cleared_again() {
        let _ = Pooled::drawn(FIRST, true).filled(&ram(1), &[7]);
    }

    #[test]
    fn a_filled_frame_holds_what_it_was_given_and_zeros_past_it() {
        for known in [false, true] {
            for len in [0, 1, 63, 64, 65, PAGE_SIZE - 1, PAGE_SIZE] {
                let ram = ram(2);
                let content: Vec<u8> = (0..len).map(|at| at.to_le_bytes()[0] | 1).collect();
                let frame = if known {
                    Zeroed::clear(&ram, FIRST).expect("in reach").into()
                } else {
                    Pooled::from(FIRST)
                };
                assert_eq!(frame.filled(&ram, &content), Ok(FIRST));
                let page = held(&ram, FIRST, 1);
                assert_eq!(page[..len], content[..], "{len} known {known}");
                assert!(is_zeros(&page[len..]), "{len} known {known}");
                assert!(stale(&held(&ram, Frame(17), 1)), "nothing past it");
            }
        }
    }

    #[test]
    fn what_a_frame_cannot_hold_or_the_map_cannot_reach_is_refused_unwritten() {
        let ram = ram(1);
        let long = [7; PAGE_SIZE + 1];
        assert_eq!(
            Pooled::from(FIRST).filled(&ram, &long),
            Err(Pooled::from(FIRST))
        );
        let past = Frame(17);
        assert_eq!(
            Pooled::from(past).filled(&ram, &[7]),
            Err(Pooled::from(past))
        );
        assert_eq!(Pooled::from(past).zeroed(&ram), Err(Pooled::from(past)));
        assert_eq!(
            Pooled::drawn(past, true).zeroed(&ram),
            Err(Pooled::drawn(past, true)),
            "nor one said to be clear"
        );
        assert!(stale(&held(&ram, FIRST, 1)));
    }

    /// Every run a holder names is cleared and nothing beside them, whichever
    /// way it names them.
    #[test]
    fn clearing_reaches_exactly_the_frames_named() {
        let block = |frame, order| FrameBlock {
            frame: Frame(frame),
            order,
        };
        let ram = ram(8);
        let named = [block(17, 0), block(20, 1)];
        let cleared = Zeroed::clear(&ram, &named[..]).expect("in reach");
        assert_eq!(*cleared, &named[..]);
        for frame in 16..24 {
            let page = held(&ram, Frame(frame), 1);
            let among = [17, 20, 21].contains(&frame);
            assert!(
                if among { is_zeros(&page) } else { stale(&page) },
                "{frame}"
            );
        }
        let past = [block(16, 0), block(24, 0)];
        assert_eq!(Zeroed::clear(&ram, &past[..]), Err(&past[..]));
        assert_eq!(
            Zeroed::clear(&ram, block(16, 4)),
            Err(block(16, 4)),
            "nor a block it reaches in part"
        );
    }

    #[test]
    fn a_block_as_chunks_is_that_block_as_well_known() {
        let block = FrameBlock {
            frame: FIRST,
            order: 3,
        };
        for known in [false, true] {
            let chunks = Pooled::drawn(block, known).into_chunks();
            assert_eq!(
                (chunks.as_slice(), chunks.is_zeroed()),
                (&[block][..], known)
            );
        }
    }

    #[test]
    fn an_address_past_the_space_is_out_of_reach() {
        let ram = ram(1);
        assert!(!reaches(&ram, FIRST, usize::MAX / PAGE_SIZE + 1));
        assert!(!reaches(&ram, Frame::containing(PhysAddr::new(0)), 1));
        assert!(reaches(&ram, FIRST, 1));
    }
}
