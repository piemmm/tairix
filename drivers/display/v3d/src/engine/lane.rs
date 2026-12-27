//! What the GPU has in hand: the jobs of its current context it is working
//! through, and the frames of their passes, each written, then binned, then
//! rendered, in turn.
//!
//! The binner and the renderer are queues of their own. A frame is written and
//! binned behind those before it while they are still being drawn, wherever
//! shading its vertices reads nothing they write, so the renderer has its next
//! frame as it ends one. Everything else — a transfer's frame, which lies in its
//! context's one arena, and a compute job, which may read anything — runs with
//! nothing beside it.
//!
//! What a program's TMU writes is cleaned back once what ran it ends, before the
//! CPU reads or writes for the next frame, before a frame is rendered and before
//! a job is answered. A start flushes the L2T, which writes every dirty line
//! back before it drops it; what the TMU's combiner still holds then is the next
//! clean's. So one queue starts while another's programs write.

use core::ops::Range;

use tairix_dma_barrier::{dma_rmb, dma_wmb};
use tairix_gpu::{Job, Loss};
use tairix_inline::RingBuf;

use super::{
    arena_address, clean_caches, invalidate, kick_binning, Cursor, Failure, More, Phase,
    ResetCause, OVERFLOW_BYTES, OVERFLOW_OFFSET,
};
use crate::backend::{Own, Shared, V3d, V3dContext};
use crate::hang;
use crate::kept::{Taker, TileMemory};
use crate::lists::Lists;
use crate::platform::{Carve, Platform, Windows};
use crate::regs;

/// The most of a context's jobs in hand at once: what draws a frame an
/// application shows, what copies it out to be shown, and what draws the next.
pub(crate) const MAX_JOBS: usize = 3;

/// The most frames in hand at once: past the passes of one shown and the first
/// of the next, each costing a few words here, their memory bounding them first.
pub(crate) const MAX_FRAMES: usize = 8;

/// Frames in hand, oldest first.
type Frames = RingBuf<Frame, MAX_FRAMES>;

/// A job in hand.
pub(super) struct Turn<P: Platform> {
    /// Its number, later jobs' greater.
    pub(super) number: u64,
    pub(super) job: Job<V3d<P>>,
    pub(super) cursor: Cursor,
    /// Everything it does is in hand or done.
    pub(super) begun: bool,
    /// What it loses its context for once what is in hand of it has ended.
    pub(super) failed: Option<Loss>,
}

/// Where a frame in hand has got to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum At {
    Written,
    Binning,
    /// Its binner waits to be given more memory.
    Asking,
    Binned,
    Rendering,
}

impl At {
    /// Whether the binner has it.
    const fn bins(self) -> bool {
        matches!(self, Self::Binning | Self::Asking)
    }
}

/// What a pass's frame draws: its command's place in its job, and its draws of
/// that pass's.
#[derive(Clone, Debug)]
pub(super) struct Drawn {
    pub(super) command: usize,
    pub(super) draws: Range<usize>,
}

/// A frame in hand.
#[derive(Clone, Debug)]
pub(super) struct Frame {
    /// Its number, later frames' greater.
    pub(super) number: u64,
    /// The number of the job it is of, and where that had got to before it.
    pub(super) job: u64,
    pub(super) from: Cursor,
    /// What it draws: nothing for a transfer's, which has nothing beside it.
    pub(super) drawn: Option<Drawn>,
    pub(super) lists: Lists,
    pub(super) tiles: TileMemory,
    /// Where its binner is given more memory from, and the bytes of its lists' room
    /// so far.
    pub(super) more: More,
    pub(super) given: u32,
    /// Whether binning it leaves the TMU's cache holding what it wrote, and
    /// whether rendering it does.
    pub(super) dirties: [bool; 2],
    pub(super) at: At,
}

/// What the GPU has in hand.
pub(super) struct Lane<P: Platform> {
    /// Its jobs, oldest first, all of the context whose domain is current.
    pub(super) jobs: RingBuf<Turn<P>, MAX_JOBS>,
    /// Their frames not yet rendered.
    pub(super) frames: Frames,
    /// Whether a compute job runs.
    pub(super) computing: bool,
    /// Whether what ran since the caches were last cleaned wrote through the
    /// TMU.
    dirty: bool,
    /// The number of the oldest frame in hand as the next of the work was looked at
    /// and refused its place, for which it waits.
    held: Option<u64>,
}

impl<P: Platform> Default for Lane<P> {
    fn default() -> Self {
        Self {
            jobs: RingBuf::new(),
            frames: RingBuf::new(),
            computing: false,
            dirty: false,
            held: None,
        }
    }
}

impl<P: Platform> Lane<P> {
    /// Take `job`, numbered `number`, in hand, room having been seen for it.
    pub(super) fn take(&mut self, number: u64, job: Job<V3d<P>>) {
        let turn = Turn {
            number,
            job,
            cursor: Cursor::default(),
            begun: false,
            failed: None,
        };
        // One past the room is let go unanswered, which loses its context.
        drop(self.jobs.try_push_back(turn));
    }

    /// The place in hand of the first job nothing is begun behind: it has work still
    /// to begin, or is to lose them their context.
    fn stops(&self) -> Option<usize> {
        let stops = |turn: &Turn<P>| !turn.begun || turn.failed.is_some();
        self.jobs.iter().position(stops)
    }

    /// Whether another job may be taken in hand.
    pub(super) fn takes(&self) -> bool {
        !self.jobs.is_full() && self.stops().is_none()
    }

    /// The place in hand of the job the next of the work is of, where there is any.
    pub(super) fn unbegun(&self) -> Option<usize> {
        let begins = |&at: &usize| self.jobs.get(at).is_some_and(|turn| !turn.begun);
        self.stops().filter(begins)
    }

    /// The GPU's queues as what is in hand goes through them.
    pub(super) const fn queues<'q>(
        &'q mut self,
        shared: &'q Shared<P>,
        windows: &'q mut P::Windows,
    ) -> Queues<'q, P> {
        Queues {
            shared,
            windows,
            jobs: &self.jobs,
            frames: &mut self.frames,
            computing: &mut self.computing,
            dirty: &mut self.dirty,
        }
    }

    /// What the GPU runs of it, where it runs anything.
    pub(super) fn phase(&self) -> Option<Phase> {
        let runs = |at: fn(At) -> bool| self.frames.iter().any(|frame| at(frame.at));
        let renders = |at| at == At::Rendering;
        match (runs(At::bins), runs(renders), self.computing) {
            (true, true, _) => Some(Phase::Drawing),
            (true, false, _) => Some(Phase::Binning),
            (false, true, _) => Some(Phase::Rendering),
            (false, false, true) => Some(Phase::Computing),
            (false, false, false) => None,
        }
    }

    /// Whether nothing may be put beside what it has in hand.
    pub(super) fn alone(&self) -> bool {
        self.computing
            || self
                .frames
                .front()
                .is_some_and(|frame| frame.drawn.is_none())
    }

    /// The number of the oldest frame in hand.
    pub(super) fn oldest(&self) -> Option<u64> {
        self.frames.front().map(|frame| frame.number)
    }

    /// Have the next of the work, refused its place, wait for the frame `oldest` to
    /// be rendered, answering whether that is still in hand.
    pub(super) fn hold(&mut self, oldest: Option<u64>) -> bool {
        self.held = oldest;
        self.holds()
    }

    /// Whether it still waits.
    pub(super) fn holds(&self) -> bool {
        self.held.is_some() && self.held == self.oldest()
    }

    /// Whether the binner waits for memory that no frame before its own gives
    /// back.
    pub(super) fn starves(&self) -> bool {
        starves(&self.frames)
    }

    /// The place in hand of the job it then waits for.
    pub(super) fn starving(&self) -> Option<usize> {
        let job = self.frames.front().filter(|_| self.starves())?.job;
        self.jobs.iter().position(|turn| turn.number == job)
    }

    /// Take every frame behind the oldest, none of them the GPU's yet, out of
    /// hand: what they took is free, and each is written again once that one is
    /// rendered.
    pub(super) fn recall(&mut self) {
        while self.frames.len() > 1 {
            let Some(frame) = self.frames.pop_back() else {
                break;
            };
            let of = |turn: &Turn<P>| turn.number == frame.job;
            let turn = self.jobs.iter().position(of);
            if let Some(turn) = turn.and_then(|at| self.jobs.get_mut(at)) {
                if let Some(own) = turn.job.context().own() {
                    own.kept.leave(frame.number);
                }
                turn.cursor = frame.from;
                turn.begun = false;
                turn.failed = None;
            }
        }
        self.hold(self.oldest());
    }
}

/// Whether the oldest of `frames` waits for its binner to be given more.
fn starves(frames: &Frames) -> bool {
    frames.front().is_some_and(|frame| frame.at == At::Asking)
}

/// The GPU's queues as what is in hand goes through them: apart from its jobs,
/// which a frame being written borrows.
pub(super) struct Queues<'q, P: Platform> {
    pub(super) shared: &'q Shared<P>,
    pub(super) windows: &'q mut P::Windows,
    pub(super) jobs: &'q RingBuf<Turn<P>, MAX_JOBS>,
    pub(super) frames: &'q mut Frames,
    pub(super) computing: &'q mut bool,
    pub(super) dirty: &'q mut bool,
}

impl<P: Platform> Queues<'_, P> {
    /// Take what the GPU answered and give each queue that ended its next work,
    /// answering whether anything did. An answer with nothing in hand, which no
    /// job asks, is cleared so the line cannot storm.
    ///
    /// # Errors
    ///
    /// Why the GPU must be reset.
    pub(super) fn attend(&mut self) -> Result<bool, ResetCause> {
        let fault = ResetCause::Fault;
        let status = self.windows.read(regs::CTL_INT_STS).map_err(|_| fault)?;
        let served = status & regs::INT_SERVED;
        if served == 0 {
            return Ok(false);
        }
        self.windows
            .write(regs::CTL_INT_CLR, served)
            .map_err(|_| fault)?;
        if self.jobs.is_empty() {
            return Ok(false);
        }
        if served & regs::INT_FRDONE != 0 {
            let rendered = self
                .frames
                .front()
                .filter(|front| front.at == At::Rendering);
            let [_, dirties] = rendered.ok_or(fault)?.dirties;
            *self.dirty |= dirties;
            self.frames.discard_front(1);
        }
        if served & regs::INT_OUTOMEM != 0 {
            self.frame(At::bins).ok_or(fault)?.at = At::Asking;
        }
        // One left waiting may take what the frame rendered had.
        self.give_more()?;
        if served & regs::INT_FLDONE != 0 {
            let binned = self.frame(At::bins).ok_or(fault)?;
            binned.at = At::Binned;
            let [dirties, _] = binned.dirties;
            *self.dirty |= dirties;
        }
        if served & regs::INT_CSDDONE != 0 && !core::mem::take(self.computing) {
            return Err(fault);
        }
        // What the work stored is read only after its answer.
        dma_rmb();
        // The queues first: what an answer wakes may run in this thread's place.
        let fed = self.feed();
        self.answer_done()?;
        fed?;
        Ok(true)
    }

    /// The oldest frame that has got to where `at` says.
    fn frame(&mut self, at: impl Fn(At) -> bool) -> Option<&mut Frame> {
        let found = self.frames.iter().position(|frame| at(frame.at))?;
        self.frames.get_mut(found)
    }

    /// As [`Lane::starves`].
    pub(super) fn starves(&self) -> bool {
        starves(self.frames)
    }

    /// Answer each job all of whose work has ended, oldest first, what it wrote
    /// cleaned back before.
    pub(super) fn answer_done(&mut self) -> Result<(), ResetCause> {
        for turn in self.jobs {
            let in_hand = self.frames.iter().any(|frame| frame.job == turn.number);
            if !turn.begun || in_hand || *self.computing {
                break;
            }
            if turn.job.answered() {
                continue;
            }
            self.clean()?;
            match turn.failed {
                None => turn.job.answer(Ok(())),
                Some(loss) => lose(&turn.job, loss),
            }
        }
        Ok(())
    }

    /// Clean the caches of what the work ended wrote through the TMU.
    pub(super) fn clean(&mut self) -> Result<(), ResetCause> {
        if *self.dirty {
            clean_caches(&self.shared.platform, self.windows)?;
            *self.dirty = false;
            // What the TMU wrote is read only once it is cleaned.
            dma_rmb();
        }
        Ok(())
    }

    /// Whether the vertices of what `drawn` says of the job of `turn` may be
    /// shaded while every frame in hand is drawn.
    pub(super) fn may_shade(&self, turn: &Turn<P>, drawn: &Drawn) -> bool {
        let commands = turn.job.commands();
        self.frames.iter().all(|before| {
            let held = self.jobs.iter().find(|turn| turn.number == before.job);
            let shown = before.drawn.as_ref().zip(held);
            shown.is_some_and(|(shown, held)| {
                commands.shades_beside(
                    (drawn.command, drawn.draws.clone()),
                    (held.job.commands(), shown.command, shown.draws.clone()),
                )
            })
        })
    }

    /// Take `frame`, written, in hand, and give each idle queue its next work.
    pub(super) fn put(&mut self, frame: Frame) -> Result<(), Failure> {
        // Its lists, and what they name that was written, reach memory before
        // the GPU is told to read them.
        dma_wmb();
        self.frames
            .try_push_back(frame)
            .map_err(|_| Failure::Lost(Loss::Fault))?;
        self.feed().map_err(Failure::Reset)
    }

    /// Give the renderer the oldest frame, once binned, and the binner the
    /// oldest written, each where it has none.
    pub(super) fn feed(&mut self) -> Result<(), ResetCause> {
        let fault = |_| ResetCause::Fault;
        let at = |at| self.frames.iter().position(|frame| frame.at == at);
        let bins = self.frames.iter().any(|frame| frame.at.bins());
        let binned = at(At::Binned).filter(|&frame| frame == 0);
        let written = at(At::Written).filter(|_| !bins);
        let rests = binned.or_else(|| at(At::Rendering)).is_none();
        if binned.is_none() && written.is_none() {
            return Ok(());
        }
        if binned.is_some() {
            self.clean()?;
        }
        // What either reads was written before both start.
        invalidate(self.windows).map_err(fault)?;
        if let Some(frame) = binned.and_then(|at| self.frames.get_mut(at)) {
            let (start, end) = frame.lists.render;
            self.windows
                .write(regs::CLE_CT1QBA, start)
                .and_then(|()| self.windows.write(regs::CLE_CT1QEA, end))
                .map_err(fault)?;
            frame.at = At::Rendering;
        }
        if let Some(frame) = written.and_then(|at| self.frames.get_mut(at)) {
            // The counters are the work of a GPU that rested before it.
            if rests {
                hang::zero(self.windows).map_err(fault)?;
            }
            kick_binning(self.windows, frame.tiles, frame.lists.bin).map_err(fault)?;
            frame.at = At::Binning;
        }
        Ok(())
    }

    /// Give the binner the memory its frame waits for, where it waits for any: it
    /// is left waiting where there is none.
    pub(super) fn give_more(&mut self) -> Result<(), ResetCause> {
        let fault = ResetCause::Fault;
        let Some(oldest) = self.frames.front().map(|frame| frame.number) else {
            return Ok(());
        };
        let (shared, jobs) = (self.shared, self.jobs);
        let Some(frame) = self.frame(|at| at == At::Asking) else {
            return Ok(());
        };
        let turn = jobs.iter().find(|turn| turn.number == frame.job);
        let job = &turn.ok_or(fault)?.job;
        let own = job.context().own().ok_or(fault)?;
        let (pool, bytes) = match frame.more {
            More::Pool => {
                frame.more = More::Nowhere;
                let pool =
                    arena_address(own.arena.address(), OVERFLOW_OFFSET).map_err(|_| fault)?;
                (pool, OVERFLOW_BYTES)
            }
            More::Nowhere => return Err(fault),
            More::Kept => {
                let to = Taker {
                    shared,
                    own,
                    job,
                    number: frame.number,
                    oldest,
                };
                let Some(more) = own.kept.more(&to, frame.given) else {
                    return Ok(());
                };
                more
            }
        };
        frame.at = At::Binning;
        frame.given = frame.given.saturating_add(bytes);
        self.windows
            .write(regs::PTB_BPOA, pool)
            .and_then(|()| self.windows.write(regs::PTB_BPOS, bytes))
            .map_err(|_| fault)
    }
}

/// Answer `job` losing its context for `loss`, which none of its later jobs then
/// runs in.
pub(super) fn lose<P: Platform>(job: &Job<V3d<P>>, loss: Loss) {
    let context: &V3dContext<P> = job.context();
    context
        .lost
        .store(true, core::sync::atomic::Ordering::Release);
    job.answer(Err(loss));
}

/// What `job`'s context holds of the GPU.
pub(super) fn own_of<P: Platform>(job: &Job<V3d<P>>) -> Result<&Own<P>, Loss> {
    job.context().own().ok_or(Loss::Fault)
}
