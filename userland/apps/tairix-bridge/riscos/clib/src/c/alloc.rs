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
//! Nothing the client could have overwritten is trusted: a block whose size
//! no block could have, a bin's or the chain's block that is not a free block
//! of its kind, or a walk that leaves the heap or comes round again, ends the
//! program as a heap overwritten rather than spreading the damage.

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
        let end = self.read(os, at::HEAP_END)?;
        let span = self.span(os)?;
        let mut free = 0u32;
        let mut steps = span.steps();
        let mut block = Block(self.read(os, at::HEAP_BASE)?);
        let mut lap = Lap::from(block.0);
        let mut run: Option<Block> = None;
        while block.0 != end {
            steps = steps.checked_sub(1).ok_or(OVERWRITTEN)?;
            let (word, next) = span.stepped(os, block).ok_or(OVERWRITTEN)?;
            if lap.repeated(next.0) {
                return Err(OVERWRITTEN);
            }
            if word & (FREE | GAP) == FREE {
                run.get_or_insert(block);
            } else if let Some(start) = run.take() {
                free = free.wrapping_add(self.list(os, &mut tails, start, block)?);
            }
            block = next;
            os.yield_point()?;
        }
        if let Some(start) = run {
            free = free.wrapping_add(self.list(os, &mut tails, start, block)?);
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
        // A module's regions stay apart, each to go back to the RMA itself.
        let module = self.read(os, kernel_at::MODULE)? != 0;
        if !module && start == end.wrapping_add(END_BLOCK) {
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

    /// `length` bytes at `start`, apart from the last region: the block
    /// ending that made a gap reaching them, and they a region of their own,
    /// its piece last in the chain.
    fn apart(
        self,
        os: &mut Os<'_>,
        end: u32,
        start: u32,
        length: u32,
        counted: u32,
    ) -> Result<bool, Stop> {
        if length < REGION_LEAST {
            return Ok(false);
        }
        let last = Block(self.read(os, at::HEAP_LAST)?);
        if last.0 != 0 {
            self.span(os)?.listed(os, last)?;
        }
        let gap = start.wrapping_sub(end.wrapping_add(END_BLOCK));
        Block(end).mark(os, gap | GAP)?;
        let room = length - HEADER - END_BLOCK;
        Block(start).free_linked(os, room, 0)?;
        self.chained(os, last, Block(start))?;
        let new_end = start.wrapping_add(length - END_BLOCK);
        Block(new_end).mark(os, 0)?;
        self.write(os, at::HEAP_END, new_end)?;
        self.cover(os, start, start.wrapping_add(length))?;
        self.write(os, at::HEAP_FREE, counted.wrapping_add(room))?;
        Ok(true)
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
    /// room even grown, or was never begun.
    fn allocate(self, os: &mut Os<'_>, size: u32) -> Result<Option<u32>, Stop> {
        if self.read(os, at::HEAP_BASE)? == 0 {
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

    /// Walks a module's heap from `first`, its first region, to the block
    /// ending its last, handing `each` every region's start once the walk
    /// has read all it needs of it: whether the walk reached that block,
    /// every block sound, within the steps a sound heap takes.
    fn walk_regions<'o>(
        self,
        os: &mut Os<'o>,
        first: u32,
        mut each: impl FnMut(&mut Os<'o>, u32) -> Result<(), Fail>,
    ) -> Result<bool, Fail> {
        let end = self.read(os, at::HEAP_END)?;
        let span = self.span(os)?;
        let mut steps = span.steps();
        let mut region = first;
        let mut block = Block(first);
        let mut lap = Lap::from(first);
        while block.0 != end {
            let Some(left) = steps.checked_sub(1) else {
                return Ok(false);
            };
            steps = left;
            let Some((word, next)) = span.stepped(os, block) else {
                return Ok(false);
            };
            if lap.repeated(next.0) {
                return Ok(false);
            }
            if word & GAP != 0 {
                each(os, region)?;
                region = next.0;
            }
            block = next;
            os.yield_point()?;
        }
        each(os, region)?;
        Ok(true)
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

/// Memory for a region of at least `bytes`: an application's from the heap
/// `_kernel_alloc` takes from, a module's from the RMA. Its start and its
/// length; none where there is none.
fn claim_region(os: &mut Os<'_>, statics: Statics, bytes: u32) -> Result<Option<(u32, u32)>, Fail> {
    if statics.read(os, kernel_at::MODULE)? == 0 {
        let (start, words) = heap::take(os, statics, bytes.div_ceil(4))?;
        return Ok((words != 0).then_some((start, 4 * words)));
    }
    let Some(length) = bytes.max(REGION_CLAIM_LEAST).checked_next_multiple_of(4) else {
        return Ok(None);
    };
    match os.rma_claim(length) {
        Ok(start) => Ok(Some((start, length))),
        Err(Fail::Error(_)) => Ok(None),
        Err(unwind) => Err(unwind),
    }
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

/// A module's heap given back to the RMA, region by region, once a walk has
/// found the whole of it sound: a heap whose walk goes astray keeps what is
/// left of it rather than freeing memory it may not own.
pub(crate) fn release(os: &mut Os<'_>, statics: Statics) -> Result<(), Fail> {
    let heap = Heap(statics);
    let first = heap.read(os, at::HEAP_BASE)?;
    if statics.read(os, kernel_at::MODULE)? == 0 || first == 0 {
        return Ok(());
    }
    if !heap.walk_regions(os, first, |_, _| Ok(()))? {
        return Ok(());
    }
    heap.write(os, at::HEAP_BASE, 0)?;
    heap.walk_regions(os, first, Os::rma_free)?;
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
    let allocated = Heap(statics).malloc(os, size);
    settled(os, statics, allocated)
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
    let heap = Heap(statics);
    let kept = statics.read(os, field)?;
    if kept != 0 {
        let checked = heap.given(os, kept);
        let Some(size) = settled(os, statics, checked)? else {
            return Ok(None);
        };
        if size >= bytes {
            return Ok(Some(kept));
        }
        heap.release(os, kept, size)?;
        statics.write(os, field, 0)?;
    }
    let Some(data) = allocate(os, statics, malloc_size(bytes))?.filter(|&data| data != 0) else {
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
    let heap = Heap(statics);
    let checked = heap.given(os, data);
    if let Some(size) = settled(os, statics, checked)? {
        heap.release(os, data, size)?;
    }
    Ok(())
}

/// `aligned_alloc(alignment, size)`: a block of `size + alignment + 8`
/// bytes; where its data is not on the alignment, the first aligned place at
/// least a free block's room past its start, the part before freed as a
/// block of its own, as RISC OS 5.30 splits it. Nought for an alignment
/// that is no power of two, or where the heap has no room. A size of nought
/// is asked as the least size, so the block aligned is one `free` can take
/// back.
pub(crate) fn aligned_alloc(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let statics = context::statics_at(os, regs.r[10])?;
    let (alignment, size) = (regs.r[0], regs.r[1]);
    regs.r[0] = 0;
    let request = size
        .max(LEAST)
        .checked_add(alignment)
        .and_then(|n| n.checked_add(HEADER));
    let Some(request) = request.filter(|_| alignment.is_power_of_two()) else {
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

/// The size of the block at `data`, where it is one the heap holds and has
/// handed out; none, and nothing reported, otherwise.
pub(crate) fn size_of(os: &mut Os<'_>, statics: Statics, data: u32) -> Result<Option<u32>, Fail> {
    match Heap(statics).given(os, data) {
        Ok(size) => Ok(Some(size)),
        Err(Stop::Misuse(_)) => Ok(None),
        Err(Stop::Fail(fail)) => Err(fail),
    }
}

/// The block at `data` marked free and nothing more, as `__rt_freeauto`
/// marks one: neither binned nor counted, so only a merge takes it back.
/// Nothing for nought, or for anything that is not a block in use.
pub(crate) fn marked_free(os: &mut Os<'_>, statics: Statics, data: u32) -> Result<(), Fail> {
    if data == 0 {
        return Ok(());
    }
    match size_of(os, statics, data)? {
        Some(size) => Block::of_data(data).mark(os, size | FREE),
        None => Ok(()),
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
    let resized = Heap(statics).reallocate(os, regs.r[0], regs.r[1]);
    if let Some(data) = settled(os, statics, resized)? {
        regs.r[0] = data;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
