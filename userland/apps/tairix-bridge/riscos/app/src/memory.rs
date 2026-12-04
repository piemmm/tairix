//! How one session's memory is divided (`plans/RISCOS-EMULATOR.md` §15.3):
//! the ceiling its worker is held to, the guest's RAM within it, the decoded
//! pages each processor keeps, and the slot each launch is given.
//!
//! The ceiling is all a session may take of the machine, lowered by the
//! user's address-space limit and the setting. The guest is given the most
//! the ceiling holds beside what the worker keeps for it: the sandbox's
//! baseline, the damage ring and the link's frames, the frames' bookkeeping,
//! the decoded pages, and the caches HostFS and the Font Manager hold. In
//! machine mode the guest is the machine's own RAM instead, and the worker
//! what keeps it, within the ceiling.

use tairix_riscos_arm::mmu::{BOOKKEEPING_SHARE, PAGE_SIZE};
use tairix_riscos_kernel::machine::Machine;
use tairix_riscos_kernel::memory::layout::{Layout, APPLICATION};
use tairix_riscos_kernel::memory::policy::{
    cache_budget, memo_bytes, session_bytes, Ceiling, MOST_PAGES,
};
use tairix_riscos_kernel::memory::Bits;
use tairix_riscos_session::protocol::{FRAME_MOST, MEMO_MOST};
use tairix_riscos_session::ring::RING_BYTES;
use tairix_sandbox::memory::WORKER_BASELINE_BYTES;

/// What the worker keeps whatever its guest: the sandbox's baseline, the
/// damage ring, and its link's frames — the one coming in, the one going
/// out, a relay's reply and the next encoded.
const FIXED_BYTES: u64 = WORKER_BASELINE_BYTES + RING_BYTES as u64 + 4 * FRAME_MOST as u64;

/// The least slot a launch is given: a RiscPC's default `WimpSlot`.
const SLOT_LEAST: u32 = 640 << 10;

/// The share of the guest's RAM each launch's slot is.
const SLOT_SHARE: u64 = 8;

/// The share of a machine's RAM machine mode's one program is given: more
/// than the software written for the machine expects, the rest left to its
/// screen and its system.
const MACHINE_SLOT_SHARE: u64 = 2;

/// The share of a session's ceiling its screens may take in the front end,
/// which holds each several times over.
const SCREENS_SHARE: u64 = 4;

/// Why a session has no plan.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Unplanned {
    /// Nothing bounds it: the machine's memory could not be read, and
    /// neither the user's limit nor the setting holds it.
    Unbounded,
    /// What bounds it holds the worker but not a guest of one slot.
    TooSmall,
}

/// One session's division of its memory.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Plan {
    /// The most the worker may map.
    pub worker_bytes: u64,
    /// The guest's RAM.
    pub guest: Ceiling,
    /// The decoded pages each processor keeps.
    pub memo_pages: u32,
    /// The slot every launch is given: whole pages, within what its layout
    /// gives a program of its kernel's profile.
    pub slot_bytes: u32,
    /// The most the front end may hold of this session's screens: a share
    /// of what bounds the session.
    pub screens_bytes: u64,
}

/// What bounds a session on a machine of `usable` bytes, the worker held to
/// the user's address-space `limit` and the `setting`, each where known.
fn bound(usable: Option<u64>, limit: Option<u64>, setting: Option<u64>) -> Result<u64, Unplanned> {
    [usable.map(session_bytes), limit, setting]
        .into_iter()
        .flatten()
        .min()
        .ok_or(Unplanned::Unbounded)
}

impl Plan {
    /// The division for a session in `layout` on a machine of `usable`
    /// bytes, the worker held to the user's address-space `limit` and the
    /// `setting`, each where known.
    ///
    /// # Errors
    ///
    /// [`Unplanned`]: none of the three is known, or the guest could not
    /// hold one slot.
    pub fn of(
        layout: &Layout,
        usable: Option<u64>,
        limit: Option<u64>,
        setting: Option<u64>,
    ) -> Result<Self, Unplanned> {
        let worker_bytes = bound(usable, limit, setting)?;
        let guest = largest_guest(worker_bytes).ok_or(Unplanned::TooSmall)?;
        let slot_bytes = slot_bytes(guest, layout);
        if guest.bytes() < u64::from(slot_bytes) {
            return Err(Unplanned::TooSmall);
        }
        Ok(Self {
            worker_bytes,
            guest,
            memo_pages: memo_pages(guest),
            slot_bytes,
            screens_bytes: worker_bytes / SCREENS_SHARE,
        })
    }

    /// The division for a session in machine mode modelling `machine` on a
    /// machine of `usable` bytes, held as [`Self::of`] holds one: the
    /// machine's own RAM, the slot its share of it, the worker what keeps
    /// them.
    ///
    /// # Errors
    ///
    /// [`Unplanned`]: none of the three is known, or what they allow could
    /// not hold the machine's worker.
    pub fn machine(
        machine: Machine,
        usable: Option<u64>,
        limit: Option<u64>,
        setting: Option<u64>,
    ) -> Result<Self, Unplanned> {
        let bound = bound(usable, limit, setting)?;
        let guest = Ceiling::of_pages(machine.ram_pages()).ok_or(Unplanned::TooSmall)?;
        let worker_bytes = guest.bytes().saturating_add(kept(guest));
        if worker_bytes > bound {
            return Err(Unplanned::TooSmall);
        }
        let share = guest.bytes() / MACHINE_SLOT_SHARE;
        Ok(Self {
            worker_bytes,
            guest,
            memo_pages: memo_pages(guest),
            slot_bytes: u32::try_from(share).map_or(0, |bytes| bytes / PAGE_SIZE * PAGE_SIZE),
            screens_bytes: bound / SCREENS_SHARE,
        })
    }
}

/// The largest guest whose RAM and what the worker keeps for it fit in
/// `worker_bytes`, of no pages where nothing does. What is kept grows with
/// the guest, so the pages are searched for rather than solved.
fn largest_guest(worker_bytes: u64) -> Option<Ceiling> {
    let fits = |pages: u32| {
        Ceiling::of_pages(pages)
            .is_some_and(|guest| guest.bytes().saturating_add(kept(guest)) <= worker_bytes)
    };
    let (mut fitting, mut beyond) = (0, u32::try_from(MOST_PAGES + 1).ok()?);
    while beyond - fitting > 1 {
        let middle = fitting + (beyond - fitting) / 2;
        if fits(middle) {
            fitting = middle;
        } else {
            beyond = middle;
        }
    }
    Ceiling::of_pages(fitting)
}

/// What the worker keeps beside a guest of `guest`.
fn kept(guest: Ceiling) -> u64 {
    let bytes = guest.bytes();
    FIXED_BYTES
        .saturating_add(bytes / u64::from(BOOKKEEPING_SHARE))
        .saturating_add(memo_bytes(memo_pages(guest)))
        .saturating_add(tairix_riscos_filing::hostfs::host_bytes(bytes))
        .saturating_add(tairix_riscos_font::host_bytes(bytes))
}

/// The decoded pages each processor of a guest of `guest` keeps: as many as
/// one cache's share of its RAM holds, one at least.
fn memo_pages(guest: Ceiling) -> u32 {
    let budget = cache_budget(guest.bytes()).hard() as u64;
    let pages = budget / memo_bytes(1);
    u32::try_from(pages.clamp(1, u64::from(MEMO_MOST))).unwrap_or(MEMO_MOST)
}

/// The slot each launch in a guest of `guest` in `layout` is given: its
/// share of the RAM, no less than the least and no more than the layout
/// gives a program of its kernel's profile, a launch's first, in whole
/// pages.
fn slot_bytes(guest: Ceiling, layout: &Layout) -> u32 {
    let top = match layout.kernel_bits() {
        Bits::Bit26 => layout.top_26bit,
        Bits::Bit32 => layout.top_32bit,
    };
    let most = top - APPLICATION;
    let share = u32::try_from(guest.bytes() / SLOT_SHARE).unwrap_or(most);
    share.clamp(SLOT_LEAST, most) / PAGE_SIZE * PAGE_SIZE
}

#[cfg(test)]
mod tests;
