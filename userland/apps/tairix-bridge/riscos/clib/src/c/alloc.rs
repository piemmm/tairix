//! The C library's heap, in the program's memory, kept as RISC OS 5.30's is.
//!
//! A block is a header — a guard word, then its size, the low bit set while
//! it is free — and then the size, a multiple of four, the next block's
//! header following it. Each region of the heap ends in an empty block, made
//! a gap reaching the next region where that lies elsewhere. A freed block of
//! up to 60 bytes goes to the head of its size's bin, a larger one is only
//! marked; both are counted free. A request is met from the bins, then from
//! the first piece of the chain it fits, carved from the piece's start —
//! once `_main` has run, one of up to 512 bytes from the top of the last,
//! what that leaves going to its bin where it is small enough for one.
//! Failing those the heap is merged — free neighbours joined, the bins and
//! the chain laid again in address order — where the count exceeds what the
//! chain holds, reaches a sixth of the heap and exceeds the request by 4092
//! bytes; else grown by `_kernel_alloc` enough to keep that sixth free, and
//! merged after all where it cannot grow.
//!
//! A module's library begins no heap as it is initialised: called from its
//! application, it begins one at the first block asked for, in the
//! application space; called in a privileged mode, each block is one of the
//! RMA's ([`rma`]), as RISC OS 5.30's library decides by the caller's mode.
//!
//! Nothing the client could have overwritten is trusted: a block whose size
//! no block could have, a bin's or the chain's block that is not a free block
//! of its kind, or a walk that leaves the heap or comes round again, ends the
//! program as a heap overwritten rather than spreading the damage.

use core::ops::ControlFlow;

use tairix_riscos_kernel::os::{Fail, Os, Regs};

use super::report;
use super::statics::{at, HEAP_BIN_WORDS};
use crate::kernel::frame::readable;
use crate::kernel::statics::{at as kernel_at, Statics};
use crate::kernel::{context, heap};
use crate::lap::Lap;

/// A header's guard word: `"<Li>"`.
const GUARD: u32 = 0x3E69_4C3C;
/// The size word's bit marking a free block, and the one marking a gap,
/// whose size reaches over memory not the heap's to the next region.
const FREE: u32 = 1;
const GAP: u32 = 2;
const SIZE_BITS: u32 = !(FREE | GAP);
const HEADER: u32 = 8;
/// The least size a block has.
const LEAST: u32 = 4;
/// The empty block a region ends in.
const END_BLOCK: u32 = HEADER;
/// The largest size a bin holds.
const BINNED_MOST: u32 = LEAST * (HEAP_BIN_WORDS - 1);
/// The least a piece of the chain is, its header counted: a block carved from
/// a piece that would leave less is given the rest.
const PIECE_LEAST: u32 = 72;
/// The largest request carved from the top of a piece once `_main` has
/// settled the heap.
const TOP_MOST: u32 = 512;
/// The least a carve from a piece's top leaves of it, its header counted: a
/// block that would leave less is given the whole piece.
const TOP_REST_LEAST: u32 = HEADER + 2 * LEAST;
/// How far the bytes counted free must exceed a request, its header counted,
/// for the heap to be merged before it grows.
const MERGE_MARGIN: i64 = 4092;
/// The least a region is made of: a piece of the least size and the block
/// ending it.
const REGION_LEAST: u32 = HEADER + LEAST + END_BLOCK;
/// The least a region is claimed as, as `_kernel_alloc` gives.
const REGION_CLAIM_LEAST: u32 = 4 * heap::ALLOC_LEAST_WORDS;
/// A module's heap base until its first block from the heap: none begun.
const NOT_BEGUN: u32 = 0x7FFF_FFFF;

/// Where a call's blocks come from and go back to: the client's heap, or,
/// for a module's library called in a privileged mode, the RMA.
#[derive(Clone, Copy)]
enum Source {
    Heap(Heap),
    Rma,
}

impl Source {
    fn of(os: &mut Os<'_>, statics: Statics) -> Result<Self, Fail> {
        let module = statics.read(os, kernel_at::MODULE)? != 0;
        Ok(if module && os.caller_privileged() {
            Self::Rma
        } else {
            Self::Heap(Heap(statics))
        })
    }

    /// A block of `size`: its data, or nought where there is none or no size
    /// at all; none where the program was ended for its misuse of the heap.
    fn take(
        self,
        os: &mut Os<'_>,
        statics: Statics,
        size: Option<u32>,
    ) -> Result<Option<u32>, Fail> {
        match (self, size) {
            (Self::Rma, Some(size)) => Ok(Some(rma::claim(os, size)?)),
            (Self::Rma, None) => Ok(Some(0)),
            (Self::Heap(heap), size) => {
                let allocated = heap.malloc(os, size);
                settled(os, statics, allocated)
            }
        }
    }

    /// The size of the block handed out at `data`; none where it is not one,
    /// a heap's misuse reported.
    fn size(self, os: &mut Os<'_>, statics: Statics, data: u32) -> Result<Option<u32>, Fail> {
        match self {
            Self::Rma => rma::held(os, data),
            Self::Heap(heap) => {
                let checked = heap.given(os, data);
                settled(os, statics, checked)
            }
        }
    }

    /// The block at `data`, of `size`, given back.
    fn give_back(self, os: &mut Os<'_>, data: u32, size: u32) -> Result<(), Fail> {
        match self {
            Self::Rma => rma::free(os, data),
            Self::Heap(heap) => heap.release(os, data, size),
        }
    }

    /// The block handed out at `data` given back; nothing where it is not
    /// one, a heap's misuse reported. The RMA checks a block as it frees it,
    /// so its size is not read first.
    fn free(self, os: &mut Os<'_>, statics: Statics, data: u32) -> Result<(), Fail> {
        if let Self::Rma = self {
            return rma::free(os, data);
        }
        match self.size(os, statics, data)? {
            Some(size) => self.give_back(os, data, size),
            None => Ok(()),
        }
    }
}

/// Why the heap stopped: its misuse, or the call's own failure.
enum Stop {
    Misuse(Misuse),
    Fail(Fail),
}

impl From<Fail> for Stop {
    fn from(fail: Fail) -> Self {
        Self::Fail(fail)
    }
}

impl From<tairix_riscos_kernel::os::Unwind> for Stop {
    fn from(unwind: tairix_riscos_kernel::os::Unwind) -> Self {
        Self::Fail(Fail::Unwind(unwind))
    }
}

/// What a client did wrong to the heap.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Misuse {
    /// A block freed that the heap does not hold, or holds free already.
    Free,
    /// A block freed whose header has been overwritten.
    FreeOverwritten,
    /// The heap's own words overwritten, met while looking for room.
    Overwritten,
}

const OVERWRITTEN: Stop = Stop::Misuse(Misuse::Overwritten);

/// What a request met with: its block's data, or none of the chain's pieces
/// fitting it, their rooms summed.
enum Taken {
    Given(u32),
    Short(u32),
}

/// Where a region apart from the heap's lies: past its last region, below
/// its first (which starts at the address given), or within a gap, which
/// reaches the address given.
enum Placed {
    After,
    Below(u32),
    Within { gap: Block, reach: u32 },
}

/// A block, by its header's address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Block(u32);

impl Block {
    const fn of_data(data: u32) -> Self {
        Self(data.wrapping_sub(HEADER))
    }

    const fn data(self) -> u32 {
        self.0.wrapping_add(HEADER)
    }

    /// The block after this one, of `size`.
    const fn after(self, size: u32) -> Self {
        Self(self.0.wrapping_add(HEADER).wrapping_add(size))
    }

    /// Its header, where the caller may read it.
    fn header(self, os: &mut Os<'_>) -> Option<(u32, u32)> {
        Some((readable(os, self.0)?, readable(os, self.0.wrapping_add(4))?))
    }

    fn mark(self, os: &mut Os<'_>, size_word: u32) -> Result<(), Fail> {
        os.as_caller().write_words(self.0, &[GUARD, size_word])
    }

    /// Made a free block of `size` whose link is `next`.
    fn free_linked(self, os: &mut Os<'_>, size: u32, next: u32) -> Result<(), Fail> {
        os.as_caller()
            .write_words(self.0, &[GUARD, size | FREE, next])
    }

    fn link(self, os: &mut Os<'_>) -> Result<u32, Fail> {
        os.as_caller().read_word(self.data())
    }

    fn set_link(self, os: &mut Os<'_>, next: u32) -> Result<(), Fail> {
        os.as_caller().write_word(self.data(), next)
    }
}

/// The bytes a heap spanning `span` from its first region's start to the
/// block ending its last keeps free as it grows: a sixth, as RISC OS 5.30
/// reckons it.
const fn reserve(span: u32) -> u32 {
    4 * ((span / 4 + 4) / 6)
}

/// The addresses the heap's regions cover, read once for a walk.
#[derive(Clone, Copy)]
struct Span {
    low: u32,
    high: u32,
}

impl Span {
    /// Whether a block may lie at `address`: word-aligned, within the span.
    fn holds(self, address: u32) -> bool {
        address.is_multiple_of(4) && (self.low..self.high).contains(&address)
    }

    /// Whether a block of `size` at `block`, which the span holds, ends
    /// within it: the least size at least, its end not wrapping.
    fn reaches(self, block: Block, size: u32) -> bool {
        let end = block
            .0
            .checked_add(HEADER)
            .and_then(|data| data.checked_add(size));
        size >= LEAST && end.is_some_and(|end| end <= self.high)
    }

    /// The most steps a sound walk takes: a block for every header's bytes
    /// the span covers.
    const fn steps(self) -> u32 {
        self.high.wrapping_sub(self.low) / HEADER + 1
    }

    /// `block`'s header, where the span holds it and the caller may read it.
    fn header(self, os: &mut Os<'_>, block: Block) -> Option<(u32, u32)> {
        if self.holds(block.0) {
            block.header(os)
        } else {
            None
        }
    }

    /// The free block at `block`, checked as one a bin or the chain may
    /// hold: its size.
    fn listed(self, os: &mut Os<'_>, block: Block) -> Result<u32, Stop> {
        let Some((GUARD, word)) = self.header(os, block) else {
            return Err(OVERWRITTEN);
        };
        let size = word & SIZE_BITS;
        if word & (FREE | GAP) != FREE || !self.reaches(block, size) {
            return Err(OVERWRITTEN);
        }
        Ok(size)
    }

    /// The block after `block` in a walk of the heap, and `block`'s size
    /// word — past a gap, the next region's first — where `block` is sound.
    fn stepped(self, os: &mut Os<'_>, block: Block) -> Option<(u32, Block)> {
        let Some((GUARD, word)) = self.header(os, block) else {
            return None;
        };
        let size = word & SIZE_BITS;
        let sound = match word & (FREE | GAP) {
            GAP => true,
            FREE | 0 => self.reaches(block, size),
            _ => false,
        };
        sound.then(|| (word, block.after(size)))
    }
}

/// The heap of a client's statics.
#[derive(Clone, Copy)]
struct Heap(Statics);

impl Heap {
    fn read(self, os: &mut Os<'_>, at: u32) -> Result<u32, Fail> {
        self.0.read(os, at)
    }

    fn write(self, os: &mut Os<'_>, at: u32, value: u32) -> Result<(), Fail> {
        self.0.write(os, at, value)
    }

    /// The word heading `size`'s bin; nought's heads the chain.
    fn bin(self, size: u32) -> u32 {
        self.0.field(at::HEAP_BINS + size)
    }

    fn count(self, os: &mut Os<'_>, bytes: u32) -> Result<(), Fail> {
        let free = self.read(os, at::HEAP_FREE)?;
        self.write(os, at::HEAP_FREE, free.wrapping_add(bytes))
    }

    fn uncount(self, os: &mut Os<'_>, bytes: u32) -> Result<(), Fail> {
        let free = self.read(os, at::HEAP_FREE)?;
        self.write(os, at::HEAP_FREE, free.wrapping_sub(bytes))
    }

    /// The span the heap's regions cover.
    fn span(self, os: &mut Os<'_>) -> Result<Span, Fail> {
        Ok(Span {
            low: self.read(os, at::HEAP_LOW)?,
            high: self.read(os, at::HEAP_HIGH)?,
        })
    }

    /// A block of `size` from the bins where they hold its size, else from
    /// the chain.
    fn take(self, os: &mut Os<'_>, size: u32) -> Result<Taken, Stop> {
        if size <= BINNED_MOST {
            if let Some(data) = self.take_binned(os, size)? {
                return Ok(Taken::Given(data));
            }
        }
        self.take_chained(os, size)
    }

    /// The head of the first bin from `size`'s on with a block, given whole.
    fn take_binned(self, os: &mut Os<'_>, size: u32) -> Result<Option<u32>, Stop> {
        let span = self.span(os)?;
        for binned in (size..=BINNED_MOST).step_by(LEAST as usize) {
            let head = self.bin(binned);
            let block = Block(os.as_caller().read_word(head)?);
            if block.0 == 0 {
                continue;
            }
            if span.listed(os, block)? != binned {
                return Err(OVERWRITTEN);
            }
            let next = block.link(os)?;
            os.as_caller().write_word(head, next)?;
            block.mark(os, binned)?;
            self.uncount(os, binned)?;
            return Ok(Some(block.data()));
        }
        Ok(None)
    }

    /// A block of `size` from the chain: once `_main` has settled the heap,
    /// one of up to 512 bytes from the top of the last piece it fits, small
    /// blocks kept apart from large; else from the start of the first.
    fn take_chained(self, os: &mut Os<'_>, size: u32) -> Result<Taken, Stop> {
        let from_top = size <= TOP_MOST && self.read(os, at::HEAP_OWN)? != 0;
        let span = self.span(os)?;
        let mut link = self.bin(0);
        let mut previous = None;
        let mut fitting = None;
        let mut rooms = 0u32;
        let mut steps = span.steps();
        let mut lap = Lap::from(0);
        loop {
            let piece = Block(os.as_caller().read_word(link)?);
            if piece.0 == 0 {
                break;
            }
            if lap.repeated(piece.0) {
                return Err(OVERWRITTEN);
            }
            let room = span.listed(os, piece)?;
            if room >= size {
                if !from_top {
                    return Ok(Taken::Given(
                        self.carve(os, link, previous, piece, room, size)?,
                    ));
                }
                fitting = Some((link, previous, piece, room));
            }
            rooms = rooms.saturating_add(room);
            steps = steps.checked_sub(1).ok_or(OVERWRITTEN)?;
            previous = Some(piece);
            link = piece.data();
            os.yield_point()?;
        }
        let Some((link, previous, piece, room)) = fitting else {
            return Ok(Taken::Short(rooms));
        };
        Ok(Taken::Given(
            self.carve_top(os, link, previous, piece, room, size)?,
        ))
    }

    /// `piece`, of `room`, which the word at `link` leads to after
    /// `previous`, made to give a block of `size` from its top: what is left
    /// keeps its place, or goes to the head of its bin where a bin holds its
    /// size — or the block is given the whole piece where less than a header
    /// and two words would be left.
    fn carve_top(
        self,
        os: &mut Os<'_>,
        link: u32,
        previous: Option<Block>,
        piece: Block,
        room: u32,
        size: u32,
    ) -> Result<u32, Fail> {
        let rest = room - size;
        if rest < TOP_REST_LEAST {
            return self.carve(os, link, previous, piece, room, size);
        }
        let kept = rest - HEADER;
        let block = piece.after(kept);
        block.mark(os, size)?;
        if kept > BINNED_MOST {
            piece.mark(os, kept | FREE)?;
            self.uncount(os, size + HEADER)?;
        } else {
            self.unchain(os, link, previous, piece)?;
            self.uncount(os, room)?;
            self.release(os, piece.data(), kept)?;
        }
        Ok(block.data())
    }

    /// `piece`, of `room`, which the word at `link` leads to after
    /// `previous`, made a block of `size` at its start, the rest left a piece
    /// in its place — or given to the block where it would be too small for
    /// one.
    fn carve(
        self,
        os: &mut Os<'_>,
        link: u32,
        previous: Option<Block>,
        piece: Block,
        room: u32,
        size: u32,
    ) -> Result<u32, Fail> {
        let rest = room - size;
        if rest < PIECE_LEAST {
            piece.mark(os, room)?;
            self.unchain(os, link, previous, piece)?;
            self.uncount(os, room)?;
            return Ok(piece.data());
        }
        let next = piece.link(os)?;
        let after = piece.after(size);
        after.free_linked(os, rest - HEADER, next)?;
        piece.mark(os, size)?;
        os.as_caller().write_word(link, after.0)?;
        if self.read(os, at::HEAP_LAST)? == piece.0 {
            self.write(os, at::HEAP_LAST, after.0)?;
        }
        self.uncount(os, size + HEADER)?;
        Ok(piece.data())
    }

    /// `piece`, which the word at `link` leads to after `previous`, taken
    /// out of the chain.
    fn unchain(
        self,
        os: &mut Os<'_>,
        link: u32,
        previous: Option<Block>,
        piece: Block,
    ) -> Result<(), Fail> {
        let next = piece.link(os)?;
        os.as_caller().write_word(link, next)?;
        if self.read(os, at::HEAP_LAST)? == piece.0 {
            self.write(os, at::HEAP_LAST, previous.map_or(0, |block| block.0))?;
        }
        Ok(())
    }

    /// The heap walked from its first region to the block ending its last,
    /// each run of free blocks made one and put at the end of its bin, or of
    /// the chain, and the count made what is free.
    fn merge(self, os: &mut Os<'_>) -> Result<(), Stop> {
        let mut tails = [0; HEAP_BIN_WORDS as usize];
        for (size, tail) in (0..).step_by(LEAST as usize).zip(&mut tails) {
            *tail = self.bin(size);
        }
        os.as_caller().fill(self.bin(0), 4 * HEAP_BIN_WORDS, 0)?;
        self.write(os, at::HEAP_LAST, 0)?;
        let mut free = 0u32;
        let mut run: Option<Block> = None;
        self.walk(os, |os, block, word, _| {
            if word & (FREE | GAP) == FREE {
                run.get_or_insert(block);
            } else if let Some(start) = run.take() {
                free = free.wrapping_add(self.list(os, &mut tails, start, block)?);
            }
            Ok(ControlFlow::<()>::Continue(()))
        })?;
        if let Some(start) = run {
            let end = Block(self.read(os, at::HEAP_END)?);
            free = free.wrapping_add(self.list(os, &mut tails, start, end)?);
        }
        self.write(os, at::HEAP_FREE, free)?;
        Ok(())
    }

    /// The free run from `start` to `end` made one block and put at the end
    /// of its bin, or of the chain: its size.
    fn list(
        self,
        os: &mut Os<'_>,
        tails: &mut [u32; HEAP_BIN_WORDS as usize],
        start: Block,
        end: Block,
    ) -> Result<u32, Fail> {
        // A run's blocks lie one after another in one region, each spanning
        // at least the least size, so it ends past its first header.
        let size = end.0 - start.0 - HEADER;
        let index = if size <= BINNED_MOST { size / LEAST } else { 0 };
        start.free_linked(os, size, 0)?;
        let tail = &mut tails[index as usize];
        os.as_caller().write_word(*tail, start.0)?;
        *tail = start.data();
        if index == 0 {
            self.write(os, at::HEAP_LAST, start.0)?;
        }
        Ok(size)
    }

    /// Whether a merge is worth trying before the heap grows for a block of
    /// `size` that none of the chain's pieces, of `rooms` between them,
    /// fitted: some of the bytes counted free lie outside the chain, they
    /// reach the reserve, and they exceed the block, its header counted, by
    /// the margin.
    fn merge_due(self, os: &mut Os<'_>, size: u32, rooms: u32) -> Result<bool, Fail> {
        let free = i64::from(self.read(os, at::HEAP_FREE)?.cast_signed());
        let span = self
            .read(os, at::HEAP_END)?
            .wrapping_sub(self.read(os, at::HEAP_BASE)?);
        Ok(free > i64::from(rooms)
            && free >= i64::from(reserve(span))
            && free - i64::from(size) - i64::from(HEADER) >= MERGE_MARGIN)
    }

    /// The heap grown for a block of `size`, as RISC OS 5.30 grows it: by
    /// the block, its header and an end block, and what the count falls
    /// short of the reserve by, a count below nought taken as none. Whether
    /// it gained memory it could use.
    fn grow(self, os: &mut Os<'_>, size: u32) -> Result<bool, Stop> {
        let counted = self
            .read(os, at::HEAP_FREE)?
            .cast_signed()
            .max(0)
            .cast_unsigned();
        let end = self.read(os, at::HEAP_END)?;
        let span = end.wrapping_sub(self.read(os, at::HEAP_BASE)?);
        let bytes = reserve(span)
            .saturating_sub(counted)
            .checked_add(size)
            .and_then(|bytes| bytes.checked_add(HEADER + END_BLOCK));
        let Some(bytes) = bytes else {
            return Ok(false);
        };
        let Some((start, length)) = claim_region(os, self.0, bytes)? else {
            return Ok(false);
        };
        if start == end.wrapping_add(END_BLOCK) {
            self.joined(os, end, length, counted)
        } else {
            self.apart(os, end, start, length, counted)
        }
    }

    /// `length` bytes from the block ending the last region on, joined to
    /// it: the chain's last piece grown where it reaches that block, else a
    /// piece of their own last in the chain. The count is what the reserve
    /// saw, and what the end block left, as RISC OS 5.30 counts it.
    fn joined(self, os: &mut Os<'_>, end: u32, length: u32, counted: u32) -> Result<bool, Stop> {
        let last = Block(self.read(os, at::HEAP_LAST)?);
        let reaching = if last.0 == 0 {
            None
        } else {
            Some(self.span(os)?.listed(os, last)?).filter(|&room| last.after(room).0 == end)
        };
        if let Some(room) = reaching {
            let Some(grown) = room.checked_add(length) else {
                return Ok(false);
            };
            last.mark(os, grown | FREE)?;
        } else if length >= LEAST + END_BLOCK {
            Block(end).free_linked(os, length - END_BLOCK, 0)?;
            self.chained(os, last, Block(end))?;
        } else {
            return Ok(false);
        }
        let new_end = end.wrapping_add(length);
        Block(new_end).mark(os, 0)?;
        self.write(os, at::HEAP_END, new_end)?;
        self.cover(os, end, new_end.wrapping_add(END_BLOCK))?;
        let free = counted.wrapping_add(length).wrapping_sub(END_BLOCK);
        self.write(os, at::HEAP_FREE, free)?;
        Ok(true)
    }

    /// `length` bytes at `start`, apart from the heap's regions: a region of
    /// their own, its piece last in the chain, linked into the walk where it
    /// lies. Past the last region, the block ending that becomes a gap
    /// reaching it. Below the first, as RISC OS 5.30 moves the base there,
    /// the region ends in a gap reaching the first; RISC OS leaves that
    /// unlinked, and a merge then finds its heap overwritten. Within a gap,
    /// it splits the gap. Memory the heap may already hold is refused.
    fn apart(
        self,
        os: &mut Os<'_>,
        end: u32,
        start: u32,
        length: u32,
        counted: u32,
    ) -> Result<bool, Stop> {
        let limit = start.checked_add(length);
        let Some(limit) = limit.filter(|_| length >= REGION_LEAST && start.is_multiple_of(4))
        else {
            return Ok(false);
        };
        let Some(placed) = self.placed(os, end, start, limit)? else {
            return Ok(false);
        };
        let tail = Block(limit - END_BLOCK);
        let last = Block(self.read(os, at::HEAP_LAST)?);
        if last.0 != 0 {
            self.span(os)?.listed(os, last)?;
        }
        let room = length - HEADER - END_BLOCK;
        Block(start).free_linked(os, room, 0)?;
        match placed {
            Placed::After => {
                let gap = start.wrapping_sub(end.wrapping_add(END_BLOCK));
                Block(end).mark(os, gap | GAP)?;
                tail.mark(os, 0)?;
                self.write(os, at::HEAP_END, tail.0)?;
            }
            Placed::Below(first) => {
                tail.mark(os, (first - limit) | GAP)?;
                self.write(os, at::HEAP_BASE, start)?;
            }
            Placed::Within { gap, reach } => {
                gap.mark(os, (start - gap.data()) | GAP)?;
                tail.mark(os, (reach - limit) | GAP)?;
            }
        }
        self.chained(os, last, Block(start))?;
        self.cover(os, start, limit)?;
        self.write(os, at::HEAP_FREE, counted.wrapping_add(room))?;
        Ok(true)
    }

    /// Where a region `start..limit` apart from the heap's lies, the heap's
    /// last region ending at `end`; none where the heap may already hold it.
    fn placed(
        self,
        os: &mut Os<'_>,
        end: u32,
        start: u32,
        limit: u32,
    ) -> Result<Option<Placed>, Stop> {
        if start >= end.saturating_add(END_BLOCK) {
            return Ok(Some(Placed::After));
        }
        let first = self.first(os)?;
        if limit <= first {
            return Ok(Some(Placed::Below(first)));
        }
        let within = self.gap_holding(os, start, limit)?;
        Ok(within.map(|(gap, reach)| Placed::Within { gap, reach }))
    }

    /// Where the heap's first region starts: before the library's own
    /// blocks where `_main` has moved the base past them.
    fn first(self, os: &mut Os<'_>) -> Result<u32, Fail> {
        let base = self.read(os, at::HEAP_BASE)?;
        Ok(match self.read(os, at::HEAP_OWN)? {
            0 => base,
            own => own.min(base),
        })
    }

    /// The gap a walk from the base meets that spans `start..limit` whole,
    /// and where it reaches; none where none does.
    fn gap_holding(
        self,
        os: &mut Os<'_>,
        start: u32,
        limit: u32,
    ) -> Result<Option<(Block, u32)>, Stop> {
        self.walk(os, |_, block, word, next| {
            Ok(
                if word & GAP != 0 && block.data() <= start && limit <= next.0 {
                    ControlFlow::Break((block, next.0))
                } else {
                    ControlFlow::Continue(())
                },
            )
        })
    }

    /// Walks the heap from its base to the block ending its last region,
    /// handing `each` every block, its size word and the block after it, until
    /// `each` breaks: what it broke with, none where the walk reached that
    /// block. A walk leaving the span, coming round again or taking more
    /// steps than a sound heap needs finds the heap overwritten.
    fn walk<'o, T>(
        self,
        os: &mut Os<'o>,
        mut each: impl FnMut(&mut Os<'o>, Block, u32, Block) -> Result<ControlFlow<T>, Stop>,
    ) -> Result<Option<T>, Stop> {
        let end = self.read(os, at::HEAP_END)?;
        let span = self.span(os)?;
        let mut steps = span.steps();
        let mut block = Block(self.read(os, at::HEAP_BASE)?);
        let mut lap = Lap::from(block.0);
        while block.0 != end {
            steps = steps.checked_sub(1).ok_or(OVERWRITTEN)?;
            let (word, next) = span.stepped(os, block).ok_or(OVERWRITTEN)?;
            if lap.repeated(next.0) {
                return Err(OVERWRITTEN);
            }
            if let ControlFlow::Break(found) = each(os, block, word, next)? {
                return Ok(Some(found));
            }
            block = next;
            os.yield_point()?;
        }
        Ok(None)
    }

    /// `piece` put at the chain's end, after `last` where the chain has a
    /// piece.
    fn chained(self, os: &mut Os<'_>, last: Block, piece: Block) -> Result<(), Fail> {
        if last.0 == 0 {
            os.as_caller().write_word(self.bin(0), piece.0)?;
        } else {
            last.set_link(os, piece.0)?;
        }
        self.write(os, at::HEAP_LAST, piece.0)
    }

    /// The span the heap's regions cover widened to `low..high`.
    fn cover(self, os: &mut Os<'_>, low: u32, high: u32) -> Result<(), Fail> {
        let covered = self.read(os, at::HEAP_LOW)?;
        self.write(os, at::HEAP_LOW, covered.min(low))?;
        let covered = self.read(os, at::HEAP_HIGH)?;
        self.write(os, at::HEAP_HIGH, covered.max(high))
    }

    /// A block of `size`: its data's address, none where the heap has no
    /// room even grown, or was never begun. A module's heap is begun here,
    /// at its first block.
    fn allocate(self, os: &mut Os<'_>, size: u32) -> Result<Option<u32>, Stop> {
        let base = self.read(os, at::HEAP_BASE)?;
        if base == 0 || (base == NOT_BEGUN && !begin(os, self.0)?) {
            return Ok(None);
        }
        let rooms = match self.take(os, size)? {
            Taken::Given(data) => return Ok(Some(data)),
            Taken::Short(rooms) => rooms,
        };
        let merged = self.merge_due(os, size, rooms)?;
        if merged {
            self.merge(os)?;
            if let Taken::Given(data) = self.take(os, size)? {
                return Ok(Some(data));
            }
        }
        if self.grow(os, size)? {
            if let Taken::Given(data) = self.take_chained(os, size)? {
                return Ok(Some(data));
            }
        }
        if merged {
            return Ok(None);
        }
        self.merge(os)?;
        Ok(match self.take(os, size)? {
            Taken::Given(data) => Some(data),
            Taken::Short(_) => None,
        })
    }

    /// The block whose data is at `data`, checked as one the heap holds and
    /// has handed out: its size.
    fn given(self, os: &mut Os<'_>, data: u32) -> Result<u32, Stop> {
        let span = self.span(os)?;
        let block = Block::of_data(data);
        let Some((guard, word)) = span.header(os, block) else {
            return Err(Stop::Misuse(Misuse::Free));
        };
        if guard != GUARD {
            return Err(Stop::Misuse(Misuse::FreeOverwritten));
        }
        if word & (FREE | GAP) != 0 {
            return Err(Stop::Misuse(Misuse::Free));
        }
        if !span.reaches(block, word) {
            return Err(Stop::Misuse(Misuse::FreeOverwritten));
        }
        Ok(word)
    }

    /// A block of `size`, as `malloc` answers: its data, or nought where
    /// there is no room or no size at all.
    fn malloc(self, os: &mut Os<'_>, size: Option<u32>) -> Result<u32, Stop> {
        Ok(match size {
            Some(size) => self.allocate(os, size)?.unwrap_or(0),
            None => 0,
        })
    }

    /// `realloc`'s block at `data` resized to `n` bytes: kept in place where
    /// it is large enough, a word over `n` where it can be, what it no longer
    /// needs freed; else moved, as `malloc` would size it. Where it now is,
    /// or nought where it is freed or there is no room for it.
    fn reallocate(self, os: &mut Os<'_>, data: u32, n: u32) -> Result<u32, Stop> {
        if data == 0 {
            return self.malloc(os, malloc_size(n));
        }
        let size = self.given(os, data)?;
        if n == 0 {
            self.release(os, data, size)?;
            return Ok(0);
        }
        let Some(wanted) = malloc_size(n) else {
            return Ok(0);
        };
        if wanted <= size {
            let kept = realloc_size(n).map_or(size, |kept| kept.min(size));
            if size - kept >= HEADER + LEAST {
                let block = Block::of_data(data);
                block.mark(os, kept)?;
                self.release(os, block.after(kept).data(), size - kept - HEADER)?;
            }
            return Ok(data);
        }
        let moved = self.malloc(os, Some(wanted))?;
        if moved != 0 {
            os.as_caller().copy_bytes(data, moved, size)?;
            self.release(os, data, size)?;
        }
        Ok(moved)
    }

    /// The block at `data`, of `size`, freed: put at the head of its size's
    /// bin where there is one, else only marked; counted free either way.
    fn release(self, os: &mut Os<'_>, data: u32, size: u32) -> Result<(), Fail> {
        let block = Block::of_data(data);
        if size <= BINNED_MOST {
            let head = self.bin(size);
            let next = os.as_caller().read_word(head)?;
            block.free_linked(os, size, next)?;
            os.as_caller().write_word(head, block.0)?;
        } else {
            block.mark(os, size | FREE)?;
        }
        self.count(os, size)
    }
}

/// The size `malloc` gives a request of `n` bytes.
fn malloc_size(n: u32) -> Option<u32> {
    Some(n.checked_add(3)? & !3).map(|size| size.max(LEAST))
}

/// The size `realloc` gives a block it keeps in place: a word more than
/// `malloc`'s, as RISC OS 5.30's gives.
fn realloc_size(n: u32) -> Option<u32> {
    Some(n.checked_add(7)? & !3)
}

/// Memory for a region of at least `bytes`, from the heap `_kernel_alloc`
/// takes from: its start and its length; none where there is none.
fn claim_region(os: &mut Os<'_>, statics: Statics, bytes: u32) -> Result<Option<(u32, u32)>, Fail> {
    let (start, words) = heap::take(os, statics, bytes.div_ceil(4))?;
    Ok((words != 0).then_some((start, 4 * words)))
}

/// The heap begun: its first region claimed and laid out. Whether there was
/// the memory.
pub(crate) fn begin(os: &mut Os<'_>, statics: Statics) -> Result<bool, Fail> {
    let Some((first, length)) = claim_region(os, statics, REGION_CLAIM_LEAST)? else {
        return Ok(false);
    };
    start(os, statics, first, length / 4)
}

/// The heap's first region laid in the `words` words at `start`: one piece,
/// and the block ending it. Whether they held them.
pub(crate) fn start(
    os: &mut Os<'_>,
    statics: Statics,
    start: u32,
    words: u32,
) -> Result<bool, Fail> {
    let Some(bytes) = words.checked_mul(4).filter(|&bytes| bytes >= REGION_LEAST) else {
        return Ok(false);
    };
    let room = bytes - HEADER - END_BLOCK;
    let end = start.wrapping_add(bytes - END_BLOCK);
    Block(start).free_linked(os, room, 0)?;
    Block(end).mark(os, 0)?;
    os.as_caller()
        .fill(statics.field(at::HEAP_BINS), 4 * HEAP_BIN_WORDS, 0)?;
    for (field, value) in [
        (at::HEAP_LOW, start),
        (at::HEAP_HIGH, start.wrapping_add(bytes)),
        (at::HEAP_BASE, start),
        (at::HEAP_END, end),
        (at::HEAP_OWN, 0),
        (at::HEAP_FREE, room),
        (at::HEAP_BINS, start),
        (at::HEAP_LAST, start),
    ] {
        statics.write(os, field, value)?;
    }
    Ok(true)
}

/// The heap's base moved to its chain's first piece, past the blocks the
/// library has laid for itself, as RISC OS 5.30's `_main` moves it: those
/// are left out of merges and of the span the reserve is reckoned from, and
/// small blocks are carved from the top of a piece from now on.
pub(crate) fn settle_base(os: &mut Os<'_>, statics: Statics) -> Result<(), Fail> {
    let front = statics.read(os, at::HEAP_BINS)?;
    if front != 0 {
        let base = statics.read(os, at::HEAP_BASE)?;
        statics.write(os, at::HEAP_OWN, base)?;
        statics.write(os, at::HEAP_BASE, front)?;
    }
    Ok(())
}

/// A module's heap left unbegun, as RISC OS 5.30's `_clib_initialise` leaves
/// it: begun at the first block its application asks for.
pub(crate) fn leave_unbegun(os: &mut Os<'_>, statics: Statics) -> Result<(), Fail> {
    os.as_caller()
        .fill(statics.field(at::HEAP_BINS), 4 * HEAP_BIN_WORDS, 0)?;
    for (field, value) in [
        (at::HEAP_LOW, 0),
        (at::HEAP_HIGH, 0),
        (at::HEAP_BASE, NOT_BEGUN),
        (at::HEAP_END, 0),
        (at::HEAP_OWN, 0),
        (at::HEAP_FREE, 0),
        (at::HEAP_LAST, 0),
    ] {
        statics.write(os, field, value)?;
    }
    Ok(())
}

/// `outcome`, or the program ended for its misuse of the heap.
fn settled<T>(
    os: &mut Os<'_>,
    statics: Statics,
    outcome: Result<T, Stop>,
) -> Result<Option<T>, Fail> {
    match outcome {
        Ok(value) => Ok(Some(value)),
        Err(Stop::Fail(fail)) => Err(fail),
        Err(Stop::Misuse(misuse)) => {
            let token = match misuse {
                Misuse::Free => "FreeFailed",
                Misuse::FreeOverwritten => "FreeOverwritten",
                Misuse::Overwritten => "HeapOverwritten",
            };
            report::unrecoverable(os, statics, token)?;
            Ok(None)
        }
    }
}

/// A block of `size` where there is one: its data, or nought.
fn allocate(os: &mut Os<'_>, statics: Statics, size: Option<u32>) -> Result<Option<u32>, Fail> {
    Source::of(os, statics)?.take(os, statics, size)
}

/// A block of at least `bytes` kept for the library's own use at `field`
/// of the statics: the one there where it is large enough, else a new one,
/// the old freed; none where the heap has no room.
pub(crate) fn kept_buffer(
    os: &mut Os<'_>,
    statics: Statics,
    field: u32,
    bytes: u32,
) -> Result<Option<u32>, Fail> {
    let source = Source::of(os, statics)?;
    let kept = statics.read(os, field)?;
    if kept != 0 {
        let Some(size) = source.size(os, statics, kept)? else {
            return Ok(None);
        };
        if size >= bytes {
            return Ok(Some(kept));
        }
        source.give_back(os, kept, size)?;
        statics.write(os, field, 0)?;
    }
    let taken = source.take(os, statics, malloc_size(bytes))?;
    let Some(data) = taken.filter(|&data| data != 0) else {
        return Ok(None);
    };
    statics.write(os, field, data)?;
    Ok(Some(data))
}

/// A block of `bytes` for the library's own use, as `malloc` gives one: its
/// data, or nought where the heap has no room.
pub(crate) fn allocated(os: &mut Os<'_>, statics: Statics, bytes: u32) -> Result<u32, Fail> {
    Ok(allocate(os, statics, malloc_size(bytes))?.unwrap_or(0))
}

/// The block at `data`, which the library had, given back as `free` gives
/// one back: nothing for nought.
pub(crate) fn freed(os: &mut Os<'_>, statics: Statics, data: u32) -> Result<(), Fail> {
    if data == 0 {
        return Ok(());
    }
    Source::of(os, statics)?.free(os, statics, data)
}

/// `aligned_alloc(alignment, size)`: a block of `size + alignment + 8`
/// bytes; where its data is not on the alignment, the first aligned place at
/// least a free block's room past its start, the part before freed as a
/// block of its own, as RISC OS 5.30 splits it. Nought for an alignment
/// that is no power of two, or where the heap has no room. A size of nought
/// is asked as the least size, so the block aligned is one `free` can take
/// back. A module's library called in a privileged mode claims it of the
/// RMA aligned.
pub(crate) fn aligned_alloc(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let statics = context::statics_at(os, regs.r[10])?;
    let (alignment, size) = (regs.r[0], regs.r[1].max(LEAST));
    regs.r[0] = 0;
    if !alignment.is_power_of_two() {
        return Ok(());
    }
    if let Source::Rma = Source::of(os, statics)? {
        regs.r[0] = rma::claim_aligned(os, size, alignment)?;
        return Ok(());
    }
    let request = size
        .checked_add(alignment)
        .and_then(|n| n.checked_add(HEADER));
    let Some(request) = request else {
        return Ok(());
    };
    let data = allocated(os, statics, request)?;
    if data == 0 || data.is_multiple_of(alignment) {
        regs.r[0] = data;
        return Ok(());
    }
    let heap = Heap(statics);
    let Some((_, word)) = Block::of_data(data).header(os) else {
        return Ok(());
    };
    let end = data.wrapping_add(word & SIZE_BITS);
    let mut aligned = data.next_multiple_of(alignment);
    while aligned - data < HEADER + LEAST {
        aligned += alignment;
    }
    heap.release(os, data, aligned - data - HEADER)?;
    Block::of_data(aligned).mark(os, end - aligned)?;
    regs.r[0] = aligned;
    Ok(())
}

/// The size of the block at `data`, where it is one handed out; none, and
/// nothing reported, otherwise.
pub(crate) fn size_of(os: &mut Os<'_>, statics: Statics, data: u32) -> Result<Option<u32>, Fail> {
    match Source::of(os, statics)? {
        Source::Rma => rma::held(os, data),
        Source::Heap(heap) => quietly_given(os, heap, data),
    }
}

/// The size of the heap's block handed out at `data`; none, and nothing
/// reported, where it is not one.
fn quietly_given(os: &mut Os<'_>, heap: Heap, data: u32) -> Result<Option<u32>, Fail> {
    match heap.given(os, data) {
        Ok(size) => Ok(Some(size)),
        Err(Stop::Misuse(_)) => Ok(None),
        Err(Stop::Fail(fail)) => Err(fail),
    }
}

/// The block at `data` marked free and nothing more, as `__rt_freeauto`
/// marks one: neither binned nor counted, so only a merge takes it back.
/// Nothing for nought, or for anything that is not a block in use. An RMA
/// block is given back.
pub(crate) fn marked_free(os: &mut Os<'_>, statics: Statics, data: u32) -> Result<(), Fail> {
    if data == 0 {
        return Ok(());
    }
    match Source::of(os, statics)? {
        Source::Rma => rma::free(os, data),
        Source::Heap(heap) => match quietly_given(os, heap, data)? {
            Some(size) => Block::of_data(data).mark(os, size | FREE),
            None => Ok(()),
        },
    }
}

/// `malloc(size)`, which the library kernel claims stack chunks through
/// too.
pub(crate) fn malloc(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let statics = context::statics_at(os, regs.r[10])?;
    if let Some(data) = allocate(os, statics, malloc_size(regs.r[0]))? {
        regs.r[0] = data;
    }
    Ok(())
}

/// `calloc(nmemb, size)`: zeroed.
pub(super) fn calloc(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let statics = context::statics_at(os, regs.r[10])?;
    let bytes = regs.r[0].checked_mul(regs.r[1]);
    if let Some(data) = allocate(os, statics, bytes.and_then(malloc_size))? {
        if let (Some(bytes), true) = (bytes, data != 0) {
            os.as_caller().fill(data, bytes, 0)?;
        }
        regs.r[0] = data;
    }
    Ok(())
}

/// `free(ptr)`, which the library kernel frees stack chunks through too:
/// nothing for nought.
pub(crate) fn free(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let statics = context::statics_at(os, regs.r[10])?;
    freed(os, statics, regs.r[0])
}

/// `realloc(ptr, size)`: kept in place where the block is large enough;
/// else moved, as `malloc` would size it. A size of nought frees it,
/// answering nought.
pub(super) fn realloc(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let statics = context::statics_at(os, regs.r[10])?;
    let (data, n) = (regs.r[0], regs.r[1]);
    match Source::of(os, statics)? {
        Source::Rma => regs.r[0] = rma_reallocated(os, data, n)?,
        Source::Heap(heap) => {
            let resized = heap.reallocate(os, data, n);
            if let Some(data) = settled(os, statics, resized)? {
                regs.r[0] = data;
            }
        }
    }
    Ok(())
}

/// `realloc` of a block of the RMA: one claimed for none, given back for a
/// size of nought, else resized as `OS_Module` extends it.
fn rma_reallocated(os: &mut Os<'_>, data: u32, n: u32) -> Result<u32, Fail> {
    let Some(size) = malloc_size(n) else {
        return Ok(0);
    };
    if data == 0 {
        return rma::claim(os, size);
    }
    if n == 0 {
        rma::free(os, data)?;
        return Ok(0);
    }
    rma::resized(os, data, size)
}

mod rma;
#[cfg(test)]
mod tests;
