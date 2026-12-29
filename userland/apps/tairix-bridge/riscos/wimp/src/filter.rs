//! The Wimp's filters (`plans/RISCOS-EMULATOR.md` §9.2): the routines the
//! Filter Manager registers with `Wimp_RegisterFilter`, one of each kind,
//! called as RISC OS 5 calls them: the pre-filter once a poll, with the mask
//! it may change; the post-filter for each event the poll would give, which
//! it may change or claim, the Wimp then looking for the next without the
//! pre-filter; the copy filter before `Wimp_BlockCopy` copies; and for each
//! rectangle a redraw draws, the rectangle filter before it is begun, the
//! post-rectangle filter once its background is drawn and the post-icon
//! filter once its icons are. Each is entered in SVC mode with interrupts
//! enabled and R12 the word it was registered with; the last four change
//! nothing.

use tairix_riscos_kernel::memory::Bits;
use tairix_riscos_kernel::os::{Entry, Fail, Os, Regs, Target};

use crate::messages::BAD_FILTER_REASON;
use crate::rect::Rect;

/// The kinds `Wimp_RegisterFilter` takes, as it numbers them.
pub(crate) mod kind {
    /// How many there are.
    pub(crate) const COUNT: usize = 6;
    pub(crate) const PRE: usize = 0;
    pub(crate) const POST: usize = 1;
    pub(crate) const COPY: usize = 2;
    pub(crate) const RECTANGLE: usize = 3;
    pub(crate) const POST_RECTANGLE: usize = 4;
    pub(crate) const POST_ICON: usize = 5;
}
/// What a post-filter leaves in R0 to claim an event.
pub(crate) const CLAIMED: u32 = u32::MAX;

/// The low half of task `handle`'s handle: what a filter is given, and how a
/// filter names the task it is for.
pub(crate) const fn low_half(handle: u32) -> u32 {
    handle & 0xFFFF
}

/// The points in a rectangle's redraw a filter is called at.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Stage {
    /// Before it is begun, the graphics window not yet set to it.
    Begun,
    /// Once its background is drawn, or would have been.
    Background,
    /// Once its icons are drawn.
    Icons,
}

impl Stage {
    /// The kind of filter called at it.
    const fn kind(self) -> usize {
        match self {
            Self::Begun => kind::RECTANGLE,
            Self::Background => kind::POST_RECTANGLE,
            Self::Icons => kind::POST_ICON,
        }
    }
}

/// A routine a task or a module lends the Wimp, a filter's among them: its
/// address, its R12 and the profile it runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Routine {
    pub(crate) address: u32,
    pub(crate) workspace: u32,
    pub(crate) bits: Bits,
}

impl Routine {
    /// Entered with `regs`, R12 its workspace, in SVC mode with interrupts
    /// enabled, as every one is.
    pub(crate) fn enter(self, os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
        regs.r[12] = self.workspace;
        let target = Target {
            address: self.address,
            bits: self.bits,
        };
        os.call(target, regs, Entry::SupervisorIrq)?;
        Ok(())
    }

    /// Entered with R0 to R2 `low`: what it leaves in R0.
    pub(crate) fn call(self, os: &mut Os<'_>, low: [u32; 3]) -> Result<u32, Fail> {
        let mut regs = Regs::default();
        regs.r[..3].copy_from_slice(&low);
        self.enter(os, &mut regs)?;
        Ok(regs.r[0])
    }
}

/// The filters registered, by kind.
#[derive(Debug)]
pub(crate) struct Filters([Option<Routine>; kind::COUNT]);

impl Filters {
    pub(crate) const fn new() -> Self {
        Self([None; kind::COUNT])
    }
}

/// What a post-filter made of an event.
pub(crate) enum Filtered {
    /// Given with this reason.
    Given(u32),
    /// Claimed: the poll looks for the next.
    Claimed,
}

/// `Wimp_RegisterFilter`: R1's routine, with R2 its R12, made the filter of
/// kind R0; none for R1 0.
pub(crate) fn register(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let kind = regs.r[0] as usize;
    if kind >= kind::COUNT {
        return Err(os.own_error(crate::own, BAD_FILTER_REASON, &[]));
    }
    let filter = (regs.r[1] != 0).then(|| Routine {
        address: regs.r[1],
        workspace: regs.r[2],
        bits: os.caller_bits(),
    });
    crate::with(os, |wimp| wimp.filters.0[kind] = filter)
}

fn registered(os: &mut Os<'_>, kind: usize) -> Result<Option<Routine>, Fail> {
    crate::with(os, |wimp| wimp.filters.0[kind])
}

/// The mask task `task`'s poll is made with: what the pre-filter leaves of
/// `mask`, none where there is no pre-filter.
pub(crate) fn pre(os: &mut Os<'_>, mask: u32, block: u32, task: u32) -> Result<Option<u32>, Fail> {
    let Some(filter) = registered(os, kind::PRE)? else {
        return Ok(None);
    };
    Ok(Some(filter.call(os, [mask, block, low_half(task)])?))
}

/// What the post-filter makes of the event of `reason` in task `task`'s
/// `block`; none where there is no post-filter.
pub(crate) fn post(
    os: &mut Os<'_>,
    reason: u32,
    block: u32,
    task: u32,
) -> Result<Option<Filtered>, Fail> {
    let Some(filter) = registered(os, kind::POST)? else {
        return Ok(None);
    };
    let reason = filter.call(os, [reason, block, low_half(task)])?;
    Ok(Some(if reason == CLAIMED {
        Filtered::Claimed
    } else {
        Filtered::Given(reason)
    }))
}

/// The filter of `stage`, if any, told of `rect`, in screen units, in
/// window `handle` of task `owner`: R2 the low half of its handle, R6 to R9
/// the rectangle and R10 the window's handle less one, its definition's
/// address on RISC OS.
pub(crate) fn rectangle(
    os: &mut Os<'_>,
    stage: Stage,
    handle: u32,
    owner: u32,
    rect: Rect,
) -> Result<(), Fail> {
    let Some(filter) = registered(os, stage.kind())? else {
        return Ok(());
    };
    let mut regs = Regs::default();
    regs.r[2] = low_half(owner);
    regs.r[6..10].copy_from_slice(&rect.words());
    regs.r[10] = handle.wrapping_sub(1);
    filter.enter(os, &mut regs)
}

/// The copy filter, if any, told that `from` of window `handle`, in screen
/// units, is about to be copied to `to`: R2 to R5 the destination, R6 to R9
/// the source with its last pixel's corner, as a VDU block copy takes it,
/// and R10 the window's handle less one. `pixel` is a pixel's size.
pub(crate) fn copy(
    os: &mut Os<'_>,
    handle: u32,
    to: Rect,
    from: Rect,
    pixel: i32,
) -> Result<(), Fail> {
    let Some(filter) = registered(os, kind::COPY)? else {
        return Ok(());
    };
    let mut regs = Regs::default();
    regs.r[2..6].copy_from_slice(&to.words());
    let last = Rect::new(from.x0, from.y0, from.x1 - pixel, from.y1 - pixel);
    regs.r[6..10].copy_from_slice(&last.words());
    regs.r[10] = handle.wrapping_sub(1);
    filter.enter(os, &mut regs)
}
