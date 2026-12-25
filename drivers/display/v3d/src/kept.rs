//! The memory a context keeps for its passes (`plans/GPU.md` GP9.8 decisions
//! 4, 13 and 14): what a frame's lists and its draws' streams and records are
//! written in, which the GPU only reads, and what the binner writes every
//! tile's list and state in. Both are kept from one pass to the next, made
//! again larger where one needs more, and smaller once many passes have
//! needed far less. A binner asks for more before it is wholly out of what it
//! was given, so what it is then given is kept only as far as passes have
//! needed it. The index lists made for a pass go with it.
//!
//! A submission is charged what its passes need past what is kept, under the
//! device's lock, and the engine takes what it makes out of that charge. What
//! is kept is only ever cut where no other job of the context's is charged
//! against it.

use alloc::vec::Vec;
use core::ops::Range;
use core::sync::atomic::{AtomicU64, Ordering};

use tairix_abi::driver::DmaAccess;
use tairix_abi::memory::PAGE_SIZE;
use tairix_gpu::{Job, Loss, Upkeep};
use tairix_rt::sync::{Mutex, MutexGuard};

use crate::backend::V3d;
use crate::cl::WRITER_BYTES;
use crate::frame::CHUNK_BYTES;
use crate::platform::{Carve, Platform};

const PAGE: u64 = PAGE_SIZE as u64;

/// The passes a context runs between two looks at whether it keeps too much.
pub(crate) const PASSES_LOOKED_BACK: u32 = 128;

/// How many times what the passes looked back at needed a context may keep.
const KEPT_TIMES_NEEDED: u64 = 4;

/// The boundary each index list starts on: the widest index's.
const LIST_ALIGNMENT: usize = 4;

/// The bytes of each kind of memory a pass needs, or a context keeps.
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

    /// Both kinds together.
    const fn total(self) -> u64 {
        self.read.saturating_add(self.tile)
    }
}

/// `bytes` rounded up to a quarter of the largest power of two within them,
/// and to whole pages: a need growing a little at a time is met few times.
fn rounded(bytes: u64) -> u64 {
    let quarter = (1u64 << bytes.max(1).ilog2()) / 4;
    bytes
        .checked_next_multiple_of(quarter.max(PAGE))
        .unwrap_or(u64::MAX)
}

/// What is kept of a kind of memory once `need` of it is met beside `kept`.
fn met(kept: u64, need: u64) -> u64 {
    if need <= kept {
        kept
    } else {
        rounded(need)
    }
}

/// What a context keeps for its passes.
pub(crate) struct Kept<P: Platform> {
    /// The bytes of each kind, as submissions are charged past them. They
    /// carry no ordering: they are raised at any time, which a submission
    /// reading them late is only charged more for, and cut under the device's
    /// lock, which every submission reads them under.
    read: AtomicU64,
    tile: AtomicU64,
    held: Mutex<Carved<P>>,
}

/// The memory itself, which the engine alone looks at.
struct Carved<P: Platform> {
    read: Option<P::Carve>,
    tile: Option<P::Carve>,
    /// What the pass last binned asked for past `tile`: its own, until the
    /// next is fitted.
    more: Vec<P::Carve>,
    /// The blocks its index lists lie in, as long its own, and the bytes of
    /// the last of them taken.
    lists: Vec<P::Carve>,
    listed: usize,
    /// The bytes of lists the binner has been given room for by the pass it
    /// bins.
    given: u64,
    upkeep: Upkeep,
    /// The passes run since the last look back, and the most one of them
    /// needed.
    passes: u32,
    needed: Needs,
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

/// The memory kept for its context's passes, fitted to one of them, which
/// nothing else reaches until this is let go.
pub(crate) struct Fitted<'k, P: Platform>(MutexGuard<'k, Carved<P>>);

/// A list of indices to be made: the bytes `held` of `memory`, then zeros, of
/// `size` bytes in all.
pub(crate) struct IndexList<'c, C> {
    pub(crate) memory: &'c C,
    pub(crate) held: Range<u64>,
    pub(crate) size: u32,
}

/// Where the pass being written has its index lists made.
pub(crate) struct Lists<'f, P: Platform> {
    platform: &'f P,
    domain: &'f P::Domain,
    job: &'f Job<V3d<P>>,
    blocks: &'f mut Vec<P::Carve>,
    taken: &'f mut usize,
    upkeep: &'f mut Upkeep,
}

/// The bytes of `carves` together.
fn bytes_of<C: Carve>(carves: &[C]) -> u64 {
    let bytes = carves.iter().map(|carve| carve.len() as u64);
    bytes.fold(0, u64::saturating_add)
}

/// Make `len` bytes of `domain`'s among `held`, `upkeep` paying for them out of
/// `job`'s charge or its context's limit.
///
/// # Errors
///
/// [`Loss::OutOfMemory`] where they cannot be charged or made.
fn add<P: Platform>(
    (platform, domain): (&P, &P::Domain),
    job: &Job<V3d<P>>,
    (held, upkeep): (&mut Vec<P::Carve>, &mut Upkeep),
    (len, access): (usize, DmaAccess),
) -> Result<(), Loss> {
    let starved = Loss::OutOfMemory;
    held.try_reserve(1).map_err(|_| starved)?;
    let charged = job.keep(len as u64).map_err(|_| starved)?;
    let carve = platform.carve(domain, len, access).map_err(|_| starved)?;
    upkeep.absorb(charged).map_err(|_| starved)?;
    held.push(carve);
    Ok(())
}

impl<P: Platform> Carved<P> {
    /// The bytes of `kept` and of what the pass last run had made past it.
    fn with_more(&self, kept: Needs) -> Needs {
        Needs {
            read: kept.read.saturating_add(bytes_of(&self.lists)),
            tile: kept.tile.saturating_add(bytes_of(&self.more)),
        }
    }

    /// What to keep of `all` the pass last binned was given, `kept` of it kept
    /// already: every byte of it, so that a pass like that one asks for no
    /// more, but as far as passes have needed it alone.
    fn worth(&self, kept: Needs, all: Needs) -> Needs {
        let most = rounded(self.needed.tile).saturating_mul(KEPT_TIMES_NEEDED);
        Needs {
            tile: all.tile.min(most).max(kept.tile),
            ..kept
        }
    }
}

impl<P: Platform> Default for Kept<P> {
    fn default() -> Self {
        Self {
            read: AtomicU64::new(0),
            tile: AtomicU64::new(0),
            held: Mutex::new(Carved {
                read: None,
                tile: None,
                more: Vec::new(),
                lists: Vec::new(),
                listed: 0,
                given: 0,
                upkeep: Upkeep::default(),
                passes: 0,
                needed: Needs::default(),
            }),
        }
    }
}

impl<P: Platform> Kept<P> {
    fn kept(&self) -> Needs {
        Needs {
            read: self.read.load(Ordering::Relaxed),
            tile: self.tile.load(Ordering::Relaxed),
        }
    }

    fn keep(&self, kept: Needs) {
        self.read.store(kept.read, Ordering::Relaxed);
        self.tile.store(kept.tile, Ordering::Relaxed);
    }

    /// The bytes meeting `needs` makes past what is kept.
    pub(crate) fn growth(&self, needs: Needs) -> u64 {
        let kept = self.kept();
        kept.each(needs, |kept, need| met(kept, need) - kept)
            .total()
    }

    /// The memory fitted to a pass of `job` needing `needs`, made in `domain`
    /// where it is not kept, while the GPU runs nothing. The last pass's index
    /// lists go, and what more its binner asked for, made one with what is kept
    /// as far as that is worth keeping.
    ///
    /// # Errors
    ///
    /// [`Loss::OutOfMemory`] where it cannot be charged or made.
    pub(crate) fn fit(
        &self,
        (platform, domain): (&P, &P::Domain),
        job: &Job<V3d<P>>,
        needs: Needs,
    ) -> Result<Fitted<'_, P>, Loss> {
        let mut held = self.held.lock();
        let kept = self.kept();
        let paid = held.with_more(kept);
        let mut wanted = held.worth(kept, paid).each(needs, met);
        held.passes += 1;
        held.needed = held.needed.most(needs);
        if held.passes >= PASSES_LOOKED_BACK {
            let cut = wanted.each(held.needed, |kept, needed| {
                let enough = rounded(needed);
                if enough <= kept / KEPT_TIMES_NEEDED {
                    enough
                } else {
                    kept
                }
            });
            held.passes = 0;
            held.needed = Needs::default();
            // What grows is kept only once it is made.
            if cut != wanted && job.alone(|| self.keep(kept.each(cut, u64::min))) {
                wanted = cut;
            }
        }
        let growth = paid.each(wanted, |paid, wanted| wanted.saturating_sub(paid));
        if growth.total() > 0 {
            let charged = job
                .keep(growth.total())
                .and_then(|charged| held.upkeep.absorb(charged));
            charged.map_err(|_| Loss::OutOfMemory)?;
        }
        let carve = |bytes: u64, access| {
            usize::try_from(bytes)
                .ok()
                .and_then(|bytes| platform.carve(domain, bytes, access).ok())
        };
        let differs = |carve: &Option<P::Carve>, wanted: u64| {
            carve.as_ref().map_or(0, |carve| carve.len() as u64) != wanted
        };
        // What was kept goes before what replaces it is made, so the machine
        // never holds both.
        held.more.clear();
        held.lists.clear();
        if differs(&held.read, wanted.read) {
            held.read = None;
            held.read = carve(wanted.read, DmaAccess::Read);
        }
        if differs(&held.tile, wanted.tile) {
            held.tile = None;
            held.tile = carve(wanted.tile, DmaAccess::ReadWrite);
        }
        let made = Needs {
            read: held.read.as_ref().map_or(0, |_| wanted.read),
            tile: held.tile.as_ref().map_or(0, |_| wanted.tile),
        };
        self.keep(made);
        let paid = paid.each(growth, |paid, grown| paid + grown);
        held.upkeep.release(paid.total() - made.total());
        if made != wanted {
            return Err(Loss::OutOfMemory);
        }
        Ok(Fitted(held))
    }

    /// Room for more of the lists of the pass of `job` being binned: a block
    /// of `domain`'s as large as all it has been given, by its device address
    /// and bytes.
    ///
    /// # Errors
    ///
    /// [`Loss::OutOfMemory`] where it cannot be charged or made.
    pub(crate) fn more(
        &self,
        (platform, domain): (&P, &P::Domain),
        job: &Job<V3d<P>>,
    ) -> Result<(u32, u32), Loss> {
        let starved = Loss::OutOfMemory;
        let mut held = self.held.lock();
        let Carved {
            more,
            given,
            upkeep,
            ..
        } = &mut *held;
        let bytes = (*given).max(CHUNK_BYTES.into());
        // The list executor fetches past the last list it runs.
        let whole = bytes.checked_add(PAGE).ok_or(starved)?;
        let len = usize::try_from(whole).map_err(|_| starved)?;
        let room = u32::try_from(bytes).map_err(|_| starved)?;
        let access = DmaAccess::ReadWrite;
        add((platform, domain), job, (more, upkeep), (len, access))?;
        *given += bytes;
        let at = more.last().ok_or(starved)?.address();
        Ok((at, room))
    }

    /// The pass being binned left the binner `left` bytes of the room it was
    /// given.
    pub(crate) fn binned(&self, left: u32) {
        let mut held = self.held.lock();
        let given = held.with_more(self.kept());
        let taken = given.tile.saturating_sub(left.into());
        held.needed.tile = held.needed.tile.max(taken);
    }
}

impl<P: Platform> Fitted<'_, P> {
    /// The memory the GPU only reads, whose first bytes are the zeros it was
    /// made of, where nothing is written; and what makes the pass of `job` its
    /// index lists in `domain`.
    pub(crate) fn read<'f>(
        &'f mut self,
        (platform, domain): (&'f P, &'f P::Domain),
        job: &'f Job<V3d<P>>,
    ) -> Result<(&'f P::Carve, Lists<'f, P>), Loss> {
        let Carved {
            read,
            lists,
            listed,
            upkeep,
            ..
        } = &mut *self.0;
        let lists = Lists {
            platform,
            domain,
            job,
            blocks: lists,
            taken: listed,
            upkeep,
        };
        Ok((read.as_ref().ok_or(Loss::Fault)?, lists))
    }

    /// Where a frame whose tiles' state takes `state_bytes` is binned: its
    /// state past its lists, which the list executor fetches past.
    pub(crate) fn tiles(&mut self, state_bytes: u32) -> Result<TileMemory, Loss> {
        let tile = self.0.tile.as_ref().ok_or(Loss::Fault)?;
        let list_bytes = u32::try_from(tile.len())
            .ok()
            .and_then(|bytes| bytes.checked_sub(state_bytes))
            .map(|bytes| bytes / CHUNK_BYTES * CHUNK_BYTES)
            .ok_or(Loss::Fault)?;
        let lists = tile.address();
        let state = lists.checked_add(list_bytes).ok_or(Loss::Fault)?;
        self.0.given = list_bytes.into();
        Ok(TileMemory {
            lists,
            list_bytes,
            state,
        })
    }
}

impl<P: Platform> Lists<'_, P> {
    /// Make `list`, answering its device address, in a block no smaller than
    /// those before it together where the last has no room: however many lists
    /// a pass has, it has few blocks.
    ///
    /// # Errors
    ///
    /// [`Loss::OutOfMemory`] where its memory cannot be charged or made,
    /// [`Loss::Overran`] once its context is lost, and [`Loss::Fault`] for
    /// bytes its memory has not.
    pub(crate) fn make(&mut self, list: &IndexList<'_, P::Carve>) -> Result<u32, Loss> {
        let starved = Loss::OutOfMemory;
        let size = usize::try_from(list.size)
            .ok()
            .and_then(|size| size.checked_next_multiple_of(LIST_ALIGNMENT))
            .ok_or(starved)?;
        let left = |block: &P::Carve| block.len() - *self.taken;
        if self.blocks.last().map_or(0, left) < size {
            let before = usize::try_from(bytes_of(self.blocks)).map_err(|_| starved)?;
            let len = size.max(before);
            let len = len.checked_next_multiple_of(PAGE_SIZE).ok_or(starved)?;
            add(
                (self.platform, self.domain),
                self.job,
                (self.blocks, self.upkeep),
                (len, DmaAccess::Read),
            )?;
            *self.taken = 0;
        }
        let block = self.blocks.last().ok_or(starved)?;
        let at = *self.taken;
        *self.taken += size;
        self.copy(list, (block, at))?;
        u32::try_from(at)
            .ok()
            .and_then(|at| block.address().checked_add(at))
            .ok_or(Loss::Fault)
    }

    /// Copy what `list` holds to `at` in `block`, whose zeros the rest of it
    /// is. The watchdog ends it, as the engine does nothing else meanwhile.
    fn copy(
        &self,
        list: &IndexList<'_, P::Carve>,
        (block, at): (&P::Carve, usize),
    ) -> Result<(), Loss> {
        let within = |at: u64| usize::try_from(at).map_err(|_| Loss::Fault);
        let held = within(list.held.start)?..within(list.held.end)?;
        let mut buffer = [0; WRITER_BYTES];
        for (to, from) in (at..)
            .step_by(WRITER_BYTES)
            .zip(held.clone().step_by(WRITER_BYTES))
        {
            if self.job.context().lost.load(Ordering::Acquire) {
                return Err(Loss::Overran);
            }
            let bytes = &mut buffer[..WRITER_BYTES.min(held.end - from)];
            list.memory.read(from, bytes).map_err(|_| Loss::Fault)?;
            block.write(to, bytes).map_err(|_| Loss::Fault)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "kept_tests.rs"]
mod tests;
