//! The memory a context keeps for its passes (`plans/GPU.md` GP9.8 decision 13,
//! GP9.11 decision 3): what a frame's lists and its draws' streams and records are
//! written in, which the GPU only reads, and what the binner writes every tile's
//! list and state in. A frame takes a block of each, and more as index lists are
//! made for it and as its binner runs out of room, all its own until it is
//! rendered ([`pool`]).
//!
//! A submission is charged what the largest frame of its passes needs of the first
//! two past what is assured to one, under the device's lock, and the engine takes
//! what it makes of them out of that charge. What is assured is only ever cut where
//! no other job of the context's is charged against it, and to no less than its own
//! frames need. Nothing is let go while the GPU runs the context's work: what its
//! limit or the machine needs back, and what frames enough have not needed, goes
//! once those in hand are rendered.

use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tairix_abi::driver::DmaAccess;
use tairix_abi::memory::PAGE_SIZE;
use tairix_gpu::{Job, Loss};
use tairix_rt::sync::{Mutex, MutexGuard};

use crate::backend::{needs_of, V3d};
use crate::cl::shader::DEFAULT_ATTRIBUTE_BYTES;
use crate::cl::WRITER_BYTES;
use crate::frame::CHUNK_BYTES;
use crate::info::LINE_BYTES;
use crate::own::OwnPrograms;
use crate::pass::Attend;
use crate::platform::{Carve, Platform};
use pool::{pages, rounded, Ask, Pool, PAGE};

pub(crate) use pool::Taker;

mod pool;

/// The frames a context runs between two looks at whether it keeps too much.
pub(crate) const FRAMES_LOOKED_BACK: u32 = 128;

/// The boundary each index list starts on: the widest index's.
const LIST_ALIGNMENT: usize = 4;

/// The zeros each block the GPU only reads starts with, which no frame writes:
/// what an attribute past its buffer reads, and what one lacks of its channels.
const ZEROS_BYTES: usize = (DEFAULT_ATTRIBUTE_BYTES as usize).next_multiple_of(LINE_BYTES as usize);

/// The noughts an index list is given at a time, which take no longer than what
/// it holds takes to read, [`WRITER_BYTES`] at a time.
const NOUGHTS_BYTES: usize = 64 << 10;

/// How many of a frame's records either takes as long as: a Pi 4 may read memory
/// the GPU shares at no more than some tens of megabytes a second.
const RECORDS_A_PIECE: u32 = 8;

/// The bytes of each kind of memory a frame needs, or is assured.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Needs {
    /// What the GPU only reads.
    pub(crate) read: u64,
    /// What the binner writes.
    pub(crate) tile: u64,
}

impl Needs {
    /// `of` each kind of `self` and `other`.
    fn each(self, other: Self, of: impl Fn(u64, u64) -> u64) -> Self {
        Self {
            read: of(self.read, other.read),
            tile: of(self.tile, other.tile),
        }
    }

    /// The more of each kind.
    pub(crate) fn most(self, other: Self) -> Self {
        self.each(other, u64::max)
    }

    /// Each kind [`rounded`].
    fn rounded(self) -> Self {
        Self {
            read: rounded(self.read),
            tile: rounded(self.tile),
        }
    }

    /// Both kinds together.
    const fn total(self) -> u64 {
        self.read.saturating_add(self.tile)
    }

    /// What the blocks a frame of these needs takes hold: its own, past the zeros
    /// what is read starts with.
    fn in_blocks(self) -> Self {
        if self == Self::default() {
            return self;
        }
        Self {
            read: self.read.saturating_add(ZEROS_BYTES as u64),
            ..self
        }
    }
}

/// The bytes of each kind assured to a context's frame, as its submissions are
/// charged past them. They carry no ordering: they are raised at any time, which
/// a submission reading them late is only charged more for, and cut under the
/// device's lock, which every submission reads them under.
#[derive(Default)]
struct Assured {
    read: AtomicU64,
    tile: AtomicU64,
}

impl Assured {
    fn get(&self) -> Needs {
        Needs {
            read: self.read.load(Ordering::Relaxed),
            tile: self.tile.load(Ordering::Relaxed),
        }
    }

    fn set(&self, assured: Needs) {
        self.read.store(assured.read, Ordering::Relaxed);
        self.tile.store(assured.tile, Ordering::Relaxed);
    }
}

/// What a context keeps for its passes.
pub(crate) struct Kept<P: Platform> {
    assured: Assured,
    /// Whether the kernel has refused the context memory since what it can do
    /// without last went for it, and since anything last made way for it.
    refused: AtomicBool,
    refused_again: AtomicBool,
    read: Mutex<ReadOnly<P>>,
    /// What the binner writes: apart, as it asks for more while a frame is
    /// written.
    tiles: Mutex<Pool<P>>,
}

/// What the GPU only reads.
struct ReadOnly<P: Platform> {
    /// What frames are written in.
    parts: Pool<P>,
    /// What their index lists are.
    lists: Pool<P>,
    /// The frames written since the last look back, and the number of the first:
    /// the last that one looked at.
    written: u32,
    looked: u64,
}

/// Where a frame's tiles are binned into, by device address.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct TileMemory {
    /// Each tile's list, the first block of each and then what more they take.
    pub(crate) lists: u32,
    pub(crate) list_bytes: u32,
    /// Each tile's state.
    pub(crate) state: u32,
}

impl TileMemory {
    /// All of `block`, whose tiles' state takes `state_bytes`: past their lists,
    /// which the list executor fetches past.
    fn of<C: Carve>(block: &C, state_bytes: u32) -> Option<Self> {
        let bytes = u32::try_from(block.len()).ok()?.checked_sub(state_bytes)?;
        let list_bytes = bytes / CHUNK_BYTES * CHUNK_BYTES;
        let lists = block.address();
        Some(Self {
            lists,
            list_bytes,
            state: lists.checked_add(list_bytes)?,
        })
    }
}

/// The memory a frame is written in, which nothing else reaches until this is
/// let go.
pub(crate) struct Fitted<'k, P: Platform> {
    read: MutexGuard<'k, ReadOnly<P>>,
    /// The block the frame's part of what is read lies in.
    at: usize,
    part: Range<usize>,
    tiles: TileMemory,
}

/// A list of indices to be made: the bytes `held` of `memory`, then zeros, of
/// `size` bytes in all.
pub(crate) struct IndexList<'c, C> {
    pub(crate) memory: &'c C,
    pub(crate) held: Range<u64>,
    pub(crate) size: u32,
}

/// The memory the GPU only reads, a frame's part of it, and what makes the
/// frame's index lists.
pub(crate) type ReadPart<'f, P> = (&'f <P as Platform>::Carve, Range<usize>, Lists<'f, P>);

/// What makes the index lists of the frame being written.
pub(crate) struct Lists<'f, P: Platform> {
    to: &'f Taker<'f, P>,
    blocks: &'f mut Pool<P>,
    /// The block the last lies in, and the bytes of it taken.
    open: Option<(usize, usize)>,
    /// The bytes of every block taken for them.
    taken: u64,
}

impl<P: Platform> Default for Kept<P> {
    fn default() -> Self {
        Self {
            assured: Assured::default(),
            refused: AtomicBool::new(false),
            refused_again: AtomicBool::new(false),
            read: Mutex::new(ReadOnly {
                parts: Pool::new(DmaAccess::Read, true),
                lists: Pool::new(DmaAccess::Read, false),
                written: 0,
                looked: 0,
            }),
            tiles: Mutex::new(Pool::new(DmaAccess::ReadWrite, true)),
        }
    }
}

impl<P: Platform> ReadOnly<P> {
    /// Whether the next frame written is looked back from.
    const fn late(&self) -> bool {
        self.written >= FRAMES_LOOKED_BACK
    }

    /// Whether anything of it or `tiles` goes for the next frame written, once none
    /// is in hand: what the context's limit needs the room of, or all it can do
    /// without where memory is `short`, and what frames enough have not needed.
    fn yields(&self, tiles: &Pool<P>, short: bool) -> bool {
        let goes = |pool: &Pool<P>| {
            let unused = self.late() && pool.unused(self.looked);
            unused || pool.yields(short)
        };
        goes(&self.parts) || goes(&self.lists) || goes(tiles)
    }
}

impl<P: Platform> Kept<P> {
    /// The bytes meeting a frame of `needs` makes past what is assured.
    pub(crate) fn growth(&self, needs: Needs) -> u64 {
        let past = |need, assured| {
            if need <= assured {
                0
            } else {
                rounded(need) - assured
            }
        };
        needs.in_blocks().each(self.assured.get(), past).total()
    }

    /// Memory for the frame `to` of `needs`, its tiles' state taking `state_bytes`
    /// of it. Where it is refused, [`Self::leave`] has what was taken for it free.
    ///
    /// # Errors
    ///
    /// [`Loss::OutOfMemory`] where there is none for it: with others in hand,
    /// until the oldest of them is rendered.
    pub(crate) fn place(
        &self,
        to: &Taker<'_, P>,
        (needs, state_bytes): (Needs, u32),
    ) -> Result<Fitted<'_, P>, Loss> {
        let refused = Loss::OutOfMemory;
        if to.first() {
            self.ease(to.shared.platform.scarce());
        }
        let mut read = self.read.lock();
        let mut tiles = self.tiles.lock();
        read.lists.unpromise(to.oldest);
        if !to.first() {
            let short = self.refused.load(Ordering::Relaxed) || to.shared.platform.scarce();
            if read.yields(&tiles, short) {
                return Err(refused);
            }
        }
        let blocks = needs.in_blocks();
        let tile = tiles.take(to, Ask::charged(blocks.tile));
        let part = tile.and_then(|_| read.parts.take(to, Ask::charged(blocks.read)));
        self.assured.set(Needs {
            read: read.parts.assured(),
            tile: tiles.assured(),
        });
        let (tile, at) = tile.zip(part).ok_or(refused)?;
        let end = usize::try_from(blocks.read).map_err(|_| refused)?;
        let tile = tiles.carve(tile);
        let tiles = tile.and_then(|block| TileMemory::of(block, state_bytes));
        Ok(Fitted {
            read,
            at,
            part: ZEROS_BYTES..end,
            tiles: tiles.ok_or(Loss::Fault)?,
        })
    }

    /// Note the frame `to` written, everything it takes but what its binner may ask
    /// for taken. Once enough have been since this last looked back over them it
    /// does: the blocks none took go, and what is assured past what they needed, and
    /// what `to`'s job may need yet, is from then on what the context can do without.
    pub(crate) fn wrote(&self, to: &Taker<'_, P>) {
        let mut read = self.read.lock();
        if !read.late() {
            read.written += 1;
            return;
        }
        let mut tiles = self.tiles.lock();
        let ReadOnly {
            parts,
            lists,
            written,
            looked,
        } = &mut *read;
        if to.first() {
            for pool in [&mut *parts, &mut *lists, &mut *tiles] {
                pool.drop_unused(*looked);
            }
        }
        let wasteful = |pool: &Pool<P>| pool.worth(0) < pool.assured();
        if wasteful(parts) || wasteful(&tiles) {
            let needs = assured_of(to.job, &to.shared.programs);
            let worth = Needs {
                read: parts.worth(needs.read),
                tile: tiles.worth(needs.tile),
            };
            self.assure_only(to.job, (parts, &mut tiles), worth);
        }
        for pool in [parts, lists, &mut *tiles] {
            pool.look_from(to.number);
        }
        (*written, *looked) = (1, to.number);
    }

    /// Have what is assured past `needs` of each kind be what the context can do
    /// without, where no job of its but `job` is charged against it.
    fn assure_only(
        &self,
        job: &Job<V3d<P>>,
        (parts, tiles): (&mut Pool<P>, &mut Pool<P>),
        needs: Needs,
    ) {
        job.alone(|| {
            parts.cut(needs.read);
            tiles.cut(needs.tile);
            self.assured.set(Needs {
                read: parts.assured(),
                tile: tiles.assured(),
            });
        });
    }

    /// Have what is assured make way for memory refused a frame of `job`, but for what
    /// its frames need, `programs` averaging their samples, and what the binner of any
    /// one in hand, from `oldest` on, has been given: the program could else take that
    /// room, and the binner be refused beside what it has.
    pub(crate) fn cut(&self, job: &Job<V3d<P>>, programs: &OwnPrograms, oldest: Option<u64>) {
        self.refused_again.store(false, Ordering::Relaxed);
        let mut read = self.read.lock();
        let mut tiles = self.tiles.lock();
        let oldest = oldest.unwrap_or(u64::MAX);
        read.lists.unpromise(oldest);
        let mut needs = assured_of(job, programs);
        needs.tile = needs.tile.max(tiles.most_held(oldest));
        self.assure_only(job, (&mut read.parts, &mut tiles), needs);
    }

    /// Room for more of the lists of the frame `to`, given `given` bytes already:
    /// a block, by its device address and the bytes of it to be binned into, or
    /// [`None`] where there is no memory for one.
    pub(crate) fn more(&self, to: &Taker<'_, P>, given: u32) -> Option<(u32, u32)> {
        // As much again as all it has been given, so it asks few times; the list
        // executor fetches past the last list it runs.
        let whole = |bytes: u32| pages(bytes.into()) + PAGE;
        let ask = Ask::beyond(whole(CHUNK_BYTES), whole(given.max(CHUNK_BYTES)));
        let mut tiles = self.tiles.lock();
        let at = tiles.take(to, ask);
        self.assured.tile.store(tiles.assured(), Ordering::Relaxed);
        let block = tiles.carve(at?)?;
        let room = u32::try_from(block.len() - PAGE_SIZE).ok()?;
        Some((block.address(), room))
    }

    /// Have `of` each kind of what is kept.
    fn each(&self, mut of: impl FnMut(&mut Pool<P>)) {
        let mut read = self.read.lock();
        of(&mut read.parts);
        of(&mut read.lists);
        of(&mut self.tiles.lock());
    }

    /// Have all that frame `number` took free.
    pub(crate) fn leave(&self, number: u64) {
        self.each(|pool| pool.leave(number));
    }

    /// Give everything back, with none of its frames in hand.
    pub(crate) fn clear(&self) {
        self.each(Pool::clear);
    }

    /// Note that the kernel has refused the context memory.
    pub(crate) fn refuse(&self) {
        self.refused.store(true, Ordering::Relaxed);
        self.refused_again.store(true, Ordering::Relaxed);
    }

    /// Whether it has since [`Self::cut`], or since this was last asked: more is then
    /// to make way for it.
    pub(crate) fn refused_again(&self) -> bool {
        self.refused_again.swap(false, Ordering::Relaxed)
    }

    /// Give back what the context can do without where its limit needs the room, the
    /// kernel has refused it memory or the machine is `short` of it, with none of its
    /// frames in hand. Answers whether any went.
    pub(crate) fn ease(&self, short: bool) -> bool {
        let refused = self.refused.swap(false, Ordering::Relaxed);
        let mut gave = false;
        self.each(|pool| {
            pool.unpromise(u64::MAX);
            gave |= pool.ease(short || refused);
            if refused {
                pool.refuse();
            }
        });
        gave
    }
}

/// What the largest frames of `job` are to be assured, `programs` averaging their
/// samples.
fn assured_of<P: Platform>(job: &Job<V3d<P>>, programs: &OwnPrograms) -> Needs {
    needs_of(job.commands(), programs).in_blocks().rounded()
}

impl<P: Platform> Fitted<'_, P> {
    /// Where the frame is binned.
    pub(crate) const fn tiles(&self) -> TileMemory {
        self.tiles
    }

    /// The memory the GPU only reads, whose first bytes are the zeros it was
    /// made of, the part of it of the frame `to`, and what makes that its index
    /// lists.
    pub(crate) fn read<'f>(&'f mut self, to: &'f Taker<'f, P>) -> Result<ReadPart<'f, P>, Loss> {
        let ReadOnly { parts, lists, .. } = &mut *self.read;
        let lists = Lists {
            to,
            blocks: lists,
            open: None,
            taken: 0,
        };
        let carve = parts.carve(self.at).ok_or(Loss::Fault)?;
        Ok((carve, self.part.clone(), lists))
    }
}

impl<P: Platform> Lists<'_, P> {
    /// Make `list`, answering its device address, in a block no smaller than
    /// those before it together where the last has no room: however many lists
    /// a pass has, it has few blocks. `attend` is attended to as it is copied.
    ///
    /// # Errors
    ///
    /// [`Loss::OutOfMemory`] where there is no memory for it, [`Loss::Fault`] for
    /// bytes its memory has not, and whatever `attend` refuses with.
    pub(crate) fn make(
        &mut self,
        list: &IndexList<'_, P::Carve>,
        attend: &mut Attend<'_>,
    ) -> Result<u32, Loss> {
        let refused = Loss::OutOfMemory;
        let size = usize::try_from(list.size)
            .ok()
            .and_then(|size| size.checked_next_multiple_of(LIST_ALIGNMENT))
            .ok_or(refused)?;
        let holds = |&(at, taken): &(usize, usize)| {
            let block = self.blocks.carve(at);
            block.is_some_and(|block| block.len() - taken >= size)
        };
        let (block, at) = if let Some(open) = self.open.filter(holds) {
            open
        } else {
            let least = pages(size as u64);
            let ask = Ask::beyond(least, least.max(self.taken));
            let block = self.blocks.take(self.to, ask).ok_or(refused)?;
            let bytes = self.blocks.carve(block).map_or(0, Carve::len);
            self.taken = self.taken.saturating_add(bytes as u64);
            (block, 0)
        };
        self.open = Some((block, at + size));
        let block = self.blocks.carve(block).ok_or(refused)?;
        copy(list, (block, at, size), attend)?;
        u32::try_from(at)
            .ok()
            .and_then(|at| block.address().checked_add(at))
            .ok_or(Loss::Fault)
    }
}

/// Copy what `list` holds to `at` in `block`, the rest of its `size` bytes
/// zeros, attending to `attend` before each piece.
fn copy<C: Carve>(
    list: &IndexList<'_, C>,
    (block, at, size): (&C, usize, usize),
    attend: &mut Attend<'_>,
) -> Result<(), Loss> {
    let within = |at: u64| usize::try_from(at).map_err(|_| Loss::Fault);
    let held = within(list.held.start)?..within(list.held.end)?;
    let copied = at.saturating_add(held.len());
    let end = at.saturating_add(size);
    let mut buffer = [0; WRITER_BYTES];
    for (to, from) in (at..)
        .step_by(WRITER_BYTES)
        .zip(held.clone().step_by(WRITER_BYTES))
    {
        attend(RECORDS_A_PIECE)?;
        let bytes = &mut buffer[..WRITER_BYTES.min(held.end - from)];
        list.memory.read(from, bytes).map_err(|_| Loss::Fault)?;
        block.write(to, bytes).map_err(|_| Loss::Fault)?;
    }
    // The block may hold what another frame's lists left there.
    for to in (copied..end).step_by(NOUGHTS_BYTES) {
        attend(RECORDS_A_PIECE)?;
        block
            .zero(to, NOUGHTS_BYTES.min(end - to))
            .map_err(|_| Loss::Fault)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "kept_tests.rs"]
mod tests;
