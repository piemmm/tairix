//! The engine: the one thread that drives the GPU, one context at a time, its
//! domain made current first. Each of a job's transfers and passes runs as
//! frames, each a binning job then a rendering job, each started by its list's
//! end address and answered by its interrupt; and each dispatch, and each move
//! of an image's texels, as compute jobs, a slab of its workgroups apiece, each
//! started by its configuration's first word and answered by its interrupt.
//! What the GPU has in hand of them goes through its queues as `lane` says.
//!
//! The V3D's caches sit ahead of its MMU, indexed by device address: every
//! start invalidates them, so nothing reads what another job or context left,
//! and a context is switched away from only once they are cleaned, so nothing
//! it dirtied is written back through another's table.
//!
//! The thread that writes a frame's lists is the one that answers the GPU, so it
//! looks at the GPU as it writes: a queue that ends meanwhile is given its next
//! work then. A job is answered as its own last frame is rendered, whatever of
//! the next is in hand.
//!
//! Writing a frame ahead is done without wherever it has a cost: one refused
//! memory beside those in hand waits for the oldest of them, one written before
//! its turn is taken back where the binner needs the memory it took, and none has
//! any made for it while the machine is short of memory.
//!
//! A job the GPU may still be running when it fails is answered at once but
//! held until a reset has stopped the GPU, so the memory it reaches outlives
//! every access the GPU makes. Memory and pipelines a program lets go in the
//! context whose domain is current are given back only while the GPU runs
//! nothing: the kernel confirms a carve gone from that domain only once the GPU
//! falls idle, and stops the traffic of one still busy, which would stop a job
//! mid-flight. So while any waits, no job begins beside another. Any other
//! context's memory is in none of the GPU's caches, so it goes whatever runs. A
//! reset stopping work records first what the GPU's registers and counters read
//! of it. A refused reset leaves the GPU untouched, its domain current: each
//! later job asks for the reset again, losing its context while it is refused.
//!
//! No program keeps another waiting without end by how much it asks: a step begins
//! one job at most and gives back one thing of each kind, each context's in turn,
//! and the next looks at the GPU before it does the same again. A job waits only for
//! what its own context had let go as it came to be the next on an idle GPU, and a
//! frame of its refused memory for what any had let go by then.
//!
//! The GPU's clocks are held at their most from a job's start and let rest once
//! the GPU has idled [`REST_AFTER_NS`], as is what its contexts keep only for
//! frames to be written ahead in.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::ops::Range;
use core::ptr;
use core::sync::atomic::Ordering;

use tairix_abi::time::NANOS_PER_SEC_U64;
use tairix_abi::DriverError;
use tairix_collections::SlotKey;
use tairix_dma_barrier::dma_wmb;
use tairix_drvrt::Recorder;
use tairix_gpu::{Counts, Job, JobCommand, Loss, Sets, Upkeep};
use tairix_shaders::texels::Move;

use crate::backend::{Core, Own, Retiring, Shared, V3d, V3dContext, V3dMemory};
use crate::cl::WRITER_BYTES;
use crate::csd::{Slabs, MAX_JOB_BATCHES, MAX_WORKGROUP_COUNT};
use crate::frame::{transfer_frame, Tiling, TEXEL_BYTES};
use crate::hang;
use crate::kept::{Taker, TileMemory};
use crate::lists::Span;
use crate::moves::Moves;
use crate::own::OwnPrograms;
use crate::pass::{resolve_bytes, DrawBytes, Pass, PassFrame, Room, Step, Written};
use crate::pictures::{self, Picture};
use crate::pipeline::V3dCompute;
use crate::platform::{Carve, Platform, Rates, Refused, Windows};
use crate::regs;
use crate::texels::Transfer;
use crate::transfer::{
    arena_address, write_lists, Source, TransferFrame, DISCARD_OFFSET, OVERFLOW_BYTES,
    OVERFLOW_OFFSET, STAGING_OFFSET, TILE_ALLOC_BYTES, TILE_ALLOC_OFFSET, TILE_STATE_OFFSET,
};
use crate::OpenRefused;
use lane::{own_of, At, Drawn, Frame, Lane, Queues, Turn, MAX_FRAMES};

mod lane;

pub(crate) use lane::MAX_JOBS;

/// How many of a frame's records, or what takes as long to write, is written
/// between two looks at the GPU: a queue that ends meanwhile waits no longer than
/// they take, some microseconds each, and looking costs little beside them.
const ATTEND_EVERY: u32 = 8;

/// The longest a cache's clean may take before the GPU is reset: far past
/// the microseconds a healthy one takes.
pub const CLEAN_BUDGET_NS: u64 = 100_000_000;

/// How long a clean is waited for spinning: one of little takes microseconds,
/// which a sleep would overshoot.
const CLEAN_SPIN_NS: u64 = 10_000;

/// How long each later wait for a clean sleeps.
const CLEAN_POLL_NS: u64 = 100_000;

/// How long the GPU idles before its clocks rest: a second, past any
/// display's frame interval, so work arriving at a frame's cadence never waits
/// on a raise.
pub const REST_AFTER_NS: u64 = NANOS_PER_SEC_U64;

/// What the engine records.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Record {
    /// The GPU was reset.
    Reset {
        /// Why.
        why: ResetCause,
    },
    /// A reset failed: the GPU is touched no more until one answers.
    ResetFailed {
        /// The refusal.
        reason: DriverError,
    },
    /// A domain could not be ended until the next reset.
    EndDeferred {
        /// The kernel's refusal.
        reason: DriverError,
    },
    /// The rates the GPU's clocks run at while it works: as it is first woken,
    /// and whenever they are raised to others.
    Clocked {
        /// The rates.
        rates: Rates,
    },
    /// A clock of the GPU's would not change, so the GPU runs on at the rate it
    /// has.
    ClockRefused {
        /// The clock's refusal.
        reason: DriverError,
    },
    /// What the GPU's registers read as a reset stops the work it runs,
    /// recorded ahead of that reset's own record.
    Probed {
        /// The work: none where it stopped between two pieces.
        work: Option<Phase>,
        /// Each of [`hang::PROBES`], `None` where its read was refused.
        probes: [Option<u32>; hang::PROBES.len()],
    },
    /// What the GPU's counters counted of that work, recorded after
    /// [`Record::Probed`].
    Counted {
        /// Each of [`hang::COUNTERS`], `None` where its read was refused.
        counts: [Option<u32>; hang::COUNTERS.len()],
        /// The counters that wrapped, a bit each in [`hang::COUNTERS`]'
        /// order.
        wrapped: Option<u32>,
    },
}

/// Why the GPU was reset.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ResetCause {
    /// A job ran past its deadline.
    Overran,
    /// The GPU answered what no job it was given asks.
    Fault,
    /// The kernel refused a context switch, the GPU's traffic stopped.
    Stopped,
    /// A cache did not clean within its budget.
    CacheStuck,
    /// The kernel would not switch from a domain to be ended, which no domain
    /// is current after a reset.
    Unswitched,
    /// The binner asked for more memory than its context's limit or the
    /// machine has.
    Starved,
}

impl ResetCause {
    /// What a job the GPU runs as it resets for this loses its context for.
    const fn loss(self) -> Loss {
        match self {
            Self::Overran => Loss::Overran,
            Self::Starved => Loss::OutOfMemory,
            Self::Fault | Self::Stopped | Self::CacheStuck | Self::Unswitched => Loss::Fault,
        }
    }
}

/// How the GPU's clocks have been asked to run.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Pace {
    /// At rest.
    Resting,
    /// At its most, for work.
    Working,
    /// At its most, the GPU idle since `since`.
    Idle { since: u64 },
}

/// What the GPU runs.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Phase {
    /// A frame's binning.
    Binning,
    /// A frame's rendering.
    Rendering,
    /// A frame's binning beside another's rendering.
    Drawing,
    /// A compute job.
    Computing,
}

/// Where a job's commands have got to.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Cursor {
    command: usize,
    /// A pass's step.
    step: usize,
    /// The draws of the pass the frames of its step have drawn.
    drawn: usize,
    /// A copy's span, or an image transfer's region or clear's level.
    span: usize,
    /// Bytes of the command, or of its span, already moved; or the pieces of
    /// an image transfer's region already run.
    done: u64,
    /// Whether an update's bytes are in the arena.
    staged: bool,
    /// A dispatch's slabs still to run, once its counts are read.
    slabs: Option<Slabs>,
    /// The texel move those slabs are of, for an image transfer.
    moving: Option<Move>,
}

/// Where the binner is given more memory from once it asks for it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum More {
    /// The arena's overflow pool, once: a transfer's frame bins nothing, so
    /// asks for no more.
    Pool,
    /// Nowhere, that pool given.
    Nowhere,
    /// What its context keeps for its passes, each time it asks.
    Kept,
}

/// What makes way for memory refused.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Way {
    /// First, what its context keeps where the GPU runs nothing, what it is assured
    /// past what its job needs, what programs have let go, and the contexts gone.
    Own,
    /// Then, each time it is asked again and the kernel refuses it, what another
    /// context can do without.
    Others,
}

/// What a job puts on the GPU next.
enum Work<'a, P: Platform> {
    /// A transfer's frame.
    Frame(TransferFrame),
    /// A compute job: its configuration, the first word starting it.
    Dispatch([u32; 7]),
    /// A frame in the memory its context keeps.
    Laid(Laid<'a, P>),
}

/// A frame in the memory its context keeps, which others may lie beside.
enum Laid<'a, P: Platform> {
    /// A pass's.
    Pass(Pass<'a, P>, PassFrame<'a, P>),
    /// What moves a picture whole.
    Picture(Picture),
}

impl<P: Platform> Laid<'_, P> {
    /// The draws of its pass's it draws.
    fn draws(&self) -> Range<usize> {
        match self {
            Self::Pass(_, PassFrame::Draw(part)) => part.draws.clone(),
            Self::Pass(_, PassFrame::Resolve(_)) | Self::Picture(_) => 0..0,
        }
    }

    const fn tiling(&self) -> &Tiling {
        match self {
            Self::Pass(pass, _) => pass.tiling(),
            Self::Picture(picture) => picture.tiling(),
        }
    }

    /// What its draws take of its memory, `programs` averaging its samples.
    fn bytes(&self, programs: &OwnPrograms) -> DrawBytes {
        match self {
            Self::Pass(pass, PassFrame::Draw(part)) => pass.draw_bytes(part),
            Self::Pass(_, PassFrame::Resolve(_)) => resolve_bytes(programs.resolve()),
            Self::Picture(_) => DrawBytes::default(),
        }
    }

    /// Write it into `room`, `programs`, which lie from `code` on, averaging its
    /// samples.
    fn write(
        &self,
        (programs, code): (&OwnPrograms, u32),
        room: Room<'_, P::Carve>,
    ) -> Result<Written, Loss> {
        match self {
            Self::Pass(pass, PassFrame::Draw(part)) => pass.write(part, room),
            Self::Pass(pass, PassFrame::Resolve(target)) => {
                pass.write_resolve(target, (programs.resolve(), code), room)
            }
            Self::Picture(picture) => picture.write(room),
        }
    }
}

/// How a job failed.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Failure {
    /// With none of it on the GPU, its context lost for this.
    Lost(Loss),
    /// The GPU, which may be running it, must be reset for this first.
    Reset(ResetCause),
}

/// What kind of work a job does next.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Next {
    /// A frame of a pass.
    Frame,
    /// Anything else, which runs with nothing beside it.
    Alone,
    /// Nothing.
    Done,
}

/// The GPU as the engine holds it.
enum Gpu<P: Platform> {
    /// Out of reset and settled, its windows mapped.
    Up { windows: P::Windows, lane: Lane<P> },
    /// Touched no more until a reset for `why` answers.
    Down {
        why: ResetCause,
        /// Windows still mapped, which that reset gives back first.
        kept: Option<P::Windows>,
        /// Jobs the GPU may still be running, answered: they go, and what they
        /// reach with them, once that reset has stopped the GPU.
        doomed: Option<Lane<P>>,
    },
}

/// The one thread driving the GPU.
pub struct Engine<P: Platform, L: Recorder<Record>> {
    shared: Arc<Shared<P>>,
    gpu: Gpu<P>,
    log: L,
    /// The context whose domain is current, or may be after a refused reset.
    current: Option<SlotKey>,
    /// The contexts whose work has run since the clocks last rested: what they
    /// keep for frames to be written ahead in goes as they do.
    active: Vec<Weak<V3dContext<P>>>,
    /// The number the last job or frame in hand took, however often the GPU has
    /// been reset: what a context keeps is told free by them.
    numbered: u64,
    /// Domains a switch may still walk, ended at the next reset, each with
    /// what pays for it.
    stalled: Vec<(P::Domain, Upkeep)>,
    /// The context whose job is the next with none in hand, and the last thing let go
    /// as that was first looked at: what the context let go by then goes before it.
    let_go_by: Option<(SlotKey, u64)>,
    pace: Pace,
    /// The rates its clocks were last recorded at.
    clocked: Option<Rates>,
    /// What its frames are written through: their data, and their lists.
    buffers: [[u8; WRITER_BYTES]; 2],
    /// The most batches a compute job runs.
    job_batches: u64,
    /// The most frames in hand at once.
    most_frames: usize,
}

/// A GPU woken for its driver.
pub(crate) struct Woken<W> {
    /// Its windows.
    pub(crate) windows: W,
    /// What its core holds.
    pub(crate) core: Core,
    /// The rates its clocks run at, once they have said.
    clocked: Option<Rates>,
}

/// The GPU woken for its driver: its clocks asked to work, as the bridges a
/// reset cycles answer only with its own running; reset from the hold the kernel
/// keeps it in; checked a V3D 4.2 of one core; and settled.
///
/// # Errors
///
/// The step that refused: the reset's refusal, or
/// [`DriverError::Unsupported`] for another GPU or a core stating no QPUs or
/// no VPM.
pub(crate) fn wake<P: Platform, L: Recorder<Record>>(
    platform: &P,
    log: &mut L,
) -> Result<Woken<P::Windows>, OpenRefused> {
    let clocked = match platform.work() {
        Ok(rates) => {
            log.record(Record::Clocked { rates });
            Some(rates)
        }
        Err(reason) => {
            log.record(Record::ClockRefused { reason });
            None
        }
    };
    let mut windows = platform.reset(None).map_err(|refused| OpenRefused {
        step: if refused.reset {
            "gpu: its windows would not map after its reset"
        } else {
            "gpu: the kernel would not reset it"
        },
        reason: refused.reason,
    })?;
    let ident = windows
        .read(regs::HUB_IDENT1)
        .map_err(OpenRefused::at("gpu: its identity could not be read"))?;
    let (version, cores) = regs::ident(ident);
    if version != regs::VERSION || cores != 1 {
        return Err(OpenRefused {
            step: "gpu: it is no V3D 4.2 of one core",
            reason: DriverError::Unsupported,
        });
    }
    let core = windows
        .read(regs::CTL_IDENT1)
        .map(|word| Core {
            qpus: regs::qpus(word),
            vpm_bytes: regs::vpm_bytes(word),
        })
        .map_err(OpenRefused::at(
            "gpu: its core's identity could not be read",
        ))?;
    if core.qpus == 0 || core.vpm_bytes == 0 {
        return Err(OpenRefused {
            step: "gpu: its core states no QPUs or no VPM",
            reason: DriverError::Unsupported,
        });
    }
    settle(&mut windows).map_err(OpenRefused::at("gpu: its interrupts would not settle"))?;
    Ok(Woken {
        windows,
        core,
        clocked,
    })
}

impl<P: Platform, L: Recorder<Record>> Engine<P, L> {
    /// The engine for the backend sharing `shared`, over the GPU [`wake`]
    /// answered.
    pub(crate) fn new(shared: Arc<Shared<P>>, log: L, woken: Woken<P::Windows>) -> Self {
        let since = shared.platform.now_ns();
        Self {
            shared,
            gpu: Gpu::Up {
                windows: woken.windows,
                lane: Lane::default(),
            },
            clocked: woken.clocked,
            log,
            current: None,
            active: Vec::new(),
            numbered: 0,
            stalled: Vec::new(),
            let_go_by: None,
            pace: Pace::Idle { since },
            buffers: [[0; WRITER_BYTES]; 2],
            job_batches: MAX_JOB_BATCHES,
            most_frames: MAX_FRAMES,
        }
    }

    /// The same engine, each compute job running at most `batches`, so a
    /// test's dispatch runs as several.
    #[cfg(test)]
    pub(crate) const fn with_job_batches(mut self, batches: u64) -> Self {
        self.job_batches = batches;
        self
    }

    /// The same engine, each frame run to its end before the next is written, for
    /// what writing them ahead does to be held to.
    #[cfg(test)]
    pub(crate) const fn one_frame_at_a_time(mut self) -> Self {
        self.most_frames = 1;
        self
    }

    /// Do a little of each thing there is to do now: move what is in hand along, let
    /// a lost context's jobs go, begin the next job, and give one thing of each kind
    /// back; or, with none of it left, note the GPU idle, whose clocks rest once it
    /// long has. Answers whether there may be more to do at once.
    #[must_use]
    pub fn step(&mut self) -> bool {
        self.run();
        self.drop_lost();
        let began = self.start();
        let gave = self.release(u64::MAX) | self.retire() | self.ease();
        began || gave || self.idle()
    }

    /// Whether any job is in hand.
    #[must_use]
    pub fn busy(&self) -> bool {
        matches!(&self.gpu, Gpu::Up { lane, .. } if !lane.jobs.is_empty())
    }

    /// Whether the GPU runs nothing: nothing of what is in hand is on it, nor any a
    /// refused reset left it perhaps running.
    fn quiet(&self) -> bool {
        match &self.gpu {
            Gpu::Up { lane, .. } => lane.frames.is_empty() && !lane.computing,
            Gpu::Down { doomed, .. } => doomed.is_none(),
        }
    }

    /// Whether the GPU's interrupt is waited on: a settled GPU's alone, as
    /// only its windows clear what it raises.
    #[must_use]
    pub const fn serves_interrupt(&self) -> bool {
        matches!(self.gpu, Gpu::Up { .. })
    }

    /// When the clock rests if no job comes first, on [`Platform::now_ns`]'s
    /// clock: a step then lets it.
    #[must_use]
    pub const fn rests_at(&self) -> Option<u64> {
        match self.pace {
            Pace::Idle { since } => Some(since.saturating_add(REST_AFTER_NS)),
            Pace::Working | Pace::Resting => None,
        }
    }

    /// What it reaches the GPU through.
    #[must_use]
    pub fn platform(&self) -> &P {
        &self.shared.platform
    }

    /// Reset the GPU for `why`, answering whether it came back. What the GPU
    /// reads of a job it runs is recorded first, and the job is doomed:
    /// answered, it is held while a refusal leaves the GPU as it was. Once
    /// reset the GPU runs nothing, so a doomed job goes and no domain is
    /// current however its windows then fare.
    fn reset(&mut self, why: ResetCause) -> bool {
        let down = Gpu::Down {
            why,
            kept: None,
            doomed: None,
        };
        let (windows, doomed) = match core::mem::replace(&mut self.gpu, down) {
            Gpu::Up { windows, lane } => {
                let held = !lane.jobs.is_empty();
                if held {
                    self.log.record(Record::Probed {
                        work: lane.phase(),
                        probes: hang::probe(&windows),
                    });
                    let (counts, wrapped) = hang::count(&windows);
                    self.log.record(Record::Counted { counts, wrapped });
                }
                (Some(windows), held.then_some(lane))
            }
            Gpu::Down { kept, doomed, .. } => (kept, doomed),
        };
        let reset = self.shared.platform.reset(windows).and_then(|mut windows| {
            match settle(&mut windows) {
                Ok(()) => Ok(windows),
                Err(reason) => Err(Refused {
                    reason,
                    reset: true,
                    kept: Some(windows),
                }),
            }
        });
        match reset {
            Ok(windows) => {
                self.log.record(Record::Reset { why });
                self.gpu = Gpu::Up {
                    windows,
                    lane: Lane::default(),
                };
            }
            Err(Refused {
                reason,
                reset,
                kept,
            }) => {
                self.log.record(Record::ResetFailed { reason });
                if !reset {
                    for turn in doomed.iter().flat_map(|lane| &lane.jobs) {
                        lane::lose(&turn.job, why.loss());
                    }
                    self.gpu = Gpu::Down { why, kept, doomed };
                    return false;
                }
                self.gpu = Gpu::Down {
                    why,
                    kept,
                    doomed: None,
                };
            }
        }
        for turn in doomed.iter().flat_map(|lane| &lane.jobs) {
            lane::lose(&turn.job, why.loss());
        }
        drop(doomed);
        self.current = None;
        let Self {
            shared,
            log,
            stalled,
            ..
        } = self;
        stalled.retain(|(domain, _)| !end(&shared.platform, log, domain));
        matches!(self.gpu, Gpu::Up { .. })
    }

    /// Move what is in hand as far as it goes without waiting.
    fn run(&mut self) {
        loop {
            match self.advance() {
                Ok(true) => {}
                Ok(false) => return,
                Err(why) => {
                    self.reset(why);
                    return;
                }
            }
        }
    }

    /// Take what the GPU answered, let the jobs done go and put the next of the
    /// work on the GPU or behind what it runs, answering whether any of it moved.
    ///
    /// # Errors
    ///
    /// Why the GPU must be reset.
    fn advance(&mut self) -> Result<bool, ResetCause> {
        let shared = &*self.shared;
        let Gpu::Up { windows, lane } = &mut self.gpu else {
            return Ok(false);
        };
        let mut queues = lane.queues(shared, windows);
        let moved = queues.attend()?;
        queues.answer_done()?;
        while lane.jobs.front().is_some_and(|turn| turn.job.answered()) {
            // What it reaches is let go here, once nothing of it is in hand.
            drop(lane.jobs.pop_front());
        }
        if lane.starves() {
            // What was written before its turn took what the binner needs.
            lane.recall();
            return self.give_starved().map(|()| true);
        }
        if lane.alone() || lane.holds() {
            return Ok(moved);
        }
        let oldest = lane.oldest();
        let Some(at) = lane.unbegun() else {
            return Ok(moved);
        };
        let mut put = self.put_next(at);
        let mut way = Way::Own;
        while put == Err(Failure::Lost(Loss::OutOfMemory)) && self.make_way(at, way) {
            put = self.put_next(at);
            way = Way::Others;
        }
        let Gpu::Up { lane, .. } = &mut self.gpu else {
            return Ok(moved);
        };
        match put {
            Ok(true) => Ok(true),
            Ok(false) => {
                // What it waited for may have ended as it was looked at.
                let waits = lane.hold(oldest) && !lane.starves();
                Ok(moved || !waits)
            }
            Err(Failure::Reset(why)) => Err(why),
            Err(Failure::Lost(loss)) => {
                // What of it is in hand ends first.
                if let Some(turn) = lane.jobs.get_mut(at) {
                    turn.begun = true;
                    turn.failed = Some(loss);
                }
                Ok(true)
            }
        }
    }

    /// A number later than every one before it.
    const fn number(&mut self) -> u64 {
        self.numbered += 1;
        self.numbered
    }

    /// Give the binner that starves, its frame the oldest in hand and none behind it,
    /// what it waits for.
    ///
    /// # Errors
    ///
    /// [`ResetCause::Starved`] where there is none once what can go has made way,
    /// and why else the GPU must be reset.
    fn give_starved(&mut self) -> Result<(), ResetCause> {
        let mut way = Way::Own;
        loop {
            let Gpu::Up { windows, lane } = &mut self.gpu else {
                return Ok(());
            };
            lane.queues(&self.shared, windows).give_more()?;
            let Some(at) = lane.starving() else {
                return Ok(());
            };
            if !self.make_way(at, way) {
                return Err(ResetCause::Starved);
            }
            way = Way::Others;
        }
    }

    /// Have what can go now make way for the job at `at`, refused memory with none
    /// before what asks in hand, as `way` says. Answers whether to ask again.
    fn make_way(&mut self, at: usize, way: Way) -> bool {
        let Gpu::Up { lane, .. } = &self.gpu else {
            return false;
        };
        let Some(turn) = lane.jobs.get(at) else {
            return false;
        };
        let Some(own) = turn.job.context().own() else {
            return false;
        };
        match way {
            Way::Own => {
                if lane.frames.is_empty() {
                    own.kept.clear();
                }
                own.kept
                    .cut(&turn.job, &self.shared.programs, lane.oldest());
                self.give_back();
                true
            }
            Way::Others => {
                let other = |id| self.current != Some(id);
                own.kept.refused_again() && self.ease_next(true, other)
            }
        }
    }

    /// Let the jobs of contexts the watchdog lost go: those in hand once the GPU
    /// is reset, which stops them.
    fn drop_lost(&mut self) {
        let lost = |job: &Job<V3d<P>>| job.context().lost.load(Ordering::Acquire);
        if matches!(&self.gpu, Gpu::Up { lane, .. }
            if lane.jobs.iter().any(|turn| lost(&turn.job)))
        {
            self.reset(ResetCause::Overran);
        }
        loop {
            let job = {
                let mut work = self.shared.work.lock();
                let Some(at) = work.jobs.iter().position(lost) else {
                    break;
                };
                work.jobs.remove(at)
            };
            if let Some(job) = job {
                job.finish(Err(Loss::Overran));
            }
        }
    }

    /// Whether what lies in the domain of the context numbered `id` may be given back
    /// now.
    fn may_go(&self, id: SlotKey) -> bool {
        self.current != Some(id) || self.quiet()
    }

    /// Give back the next of what memories and pipelines let go no later than what took
    /// the number `by`, and that may go now, answering whether there was any.
    fn release(&self, by: u64) -> bool {
        let mut work = self.shared.work.lock();
        let next = work.next_let_go(by, |id| self.may_go(id));
        drop(work);
        next.is_some()
    }

    /// Give back all that was let go by now and may go, and end the contexts gone, as
    /// one is with the last of its own: what comes meanwhile waits its turn, so no
    /// program keeps this going.
    fn give_back(&mut self) {
        let (by, contexts) = {
            let work = self.shared.work.lock();
            (work.last_let_go(), work.contexts())
        };
        while self.release(by) {}
        for _ in 0..contexts {
            if !self.retire() {
                break;
            }
        }
    }

    /// End the domain of the next context gone, answering whether there was one.
    /// None runs a job, which holds its context; one current is switched from
    /// first. Room to keep a domain whose end is refused is had before its context
    /// is taken, so none is let go unended.
    fn retire(&mut self) -> bool {
        if self.shared.work.lock().retiring.is_empty() || self.stalled.try_reserve(1).is_err() {
            return false;
        }
        let Some(Retiring { id, own }) = self.shared.work.lock().retiring.pop_front() else {
            return false;
        };
        if self.current == Some(id) {
            self.leave_current();
        }
        let Own {
            domain,
            arena,
            programs,
            kept,
            upkeep,
        } = own;
        drop((arena, programs, kept));
        if !end(&self.shared.platform, &mut self.log, &domain) {
            self.stalled.push((domain, upkeep));
        }
        true
    }

    /// Switch from the current domain to the grant's own, the caches cleaned
    /// first, or reset the GPU, which leaves none current. Once the kernel
    /// has let the GPU's grant go, none is.
    fn leave_current(&mut self) {
        let left = self
            .clean()
            .and_then(|()| match self.shared.platform.select(None) {
                Ok(()) | Err(DriverError::NotFound | DriverError::DeviceOffline) => Ok(()),
                Err(refused) if stopped(refused) => Err(ResetCause::Stopped),
                Err(_) => Err(ResetCause::Unswitched),
            });
        match left {
            Ok(()) => self.current = None,
            Err(why) => {
                self.reset(why);
            }
        }
    }

    /// Begin the next job, answering whether there was one that may: alone, or, once
    /// nothing in hand is left to begin, beside that where it is the same context's.
    /// None does while anything its context let go waits, which goes only while the
    /// GPU runs nothing of its; but what is let go once it runs nothing waits for the
    /// job in turn, or a program could hold it back for ever.
    fn start(&mut self) -> bool {
        if matches!(&self.gpu, Gpu::Up { lane, .. } if !lane.takes()) {
            return false;
        }
        let beside = self.busy();
        let job = {
            let mut work = self.shared.work.lock();
            let Some(next) = work.jobs.front().map(|job| job.context().id) else {
                return false;
            };
            let by = if beside {
                u64::MAX
            } else {
                let noted = self.let_go_by.filter(|&(context, _)| context == next);
                let (_, by) = noted.unwrap_or((next, work.last_let_go()));
                self.let_go_by = Some((next, by));
                by
            };
            if (beside && self.current != Some(next)) || work.waits(next, by) {
                return false;
            }
            work.jobs.pop_front()
        };
        let Some(job) = job else {
            return false;
        };
        self.let_go_by = None;
        if beside {
            self.take(job);
        } else {
            self.begin(job);
        }
        true
    }

    /// Run `job`, the clock working and its context's domain current, or
    /// answer it lost where it cannot run. A GPU down is reset first, once.
    fn begin(&mut self, job: Job<V3d<P>>) {
        if job.context().lost.load(Ordering::Acquire) {
            job.finish(Err(Loss::Overran));
            return;
        }
        // Ahead of a reset, whose bridges answer only with the clock running.
        self.work_clocks();
        if let Gpu::Down { why, .. } = self.gpu {
            if !self.reset(why) {
                job.finish(Err(Loss::Fault));
                return;
            }
        }
        let context = Arc::clone(job.context());
        if let Err(loss) = self.make_current(&context) {
            job.finish(Err(loss));
            return;
        }
        self.note(&context);
        self.take(job);
    }

    /// Take `job`, its context's domain current, in hand, and put what may be of its
    /// work on the GPU.
    fn take(&mut self, job: Job<V3d<P>>) {
        let number = self.number();
        let Gpu::Up { lane, .. } = &mut self.gpu else {
            job.finish(Err(Loss::Fault));
            return;
        };
        lane.take(number, job);
        self.run();
    }

    /// Note that `context`'s work runs. One there is no room to note only keeps
    /// what it keeps until it next runs.
    fn note(&mut self, context: &Arc<V3dContext<P>>) {
        let noted = |active: &Weak<_>| ptr::eq(active.as_ptr(), Arc::as_ptr(context));
        if self.active.iter().any(noted) {
            return;
        }
        if self.active.len() == self.active.capacity() {
            self.active.retain(|active| active.strong_count() > 0);
        }
        if self.active.try_reserve(1).is_ok() {
            self.active.push(Arc::downgrade(context));
        }
    }

    /// Have the next context give back what it can do without, where that is to go:
    /// its limit needs the room, the kernel has refused it memory, the machine is short
    /// of it or the clocks rest. Answers whether any did.
    fn ease(&mut self) -> bool {
        let rests = self.pace == Pace::Resting;
        let short = rests || self.shared.platform.scarce();
        let eased = self.ease_next(short, |id| self.may_go(id));
        if rests && !eased && self.quiet() {
            self.active.clear();
        }
        eased
    }

    /// [`Self::ease`] the first there is of the contexts whose work has run since the
    /// clocks last rested and that `may` say have memory that may go, each to where
    /// memory is `short`.
    fn ease_next(&self, short: bool, may: impl Fn(SlotKey) -> bool) -> bool {
        self.active.iter().filter_map(Weak::upgrade).any(|context| {
            let own = context.own().filter(|_| may(context.id));
            own.is_some_and(|own| own.kept.ease(short))
        })
    }

    /// Hold the clocks at their most, unless they are already, recording what
    /// that runs them at where it is not what it did. A refusal is recorded and
    /// not asked again until the GPU next idles: it only leaves the GPU at the
    /// rate it has.
    fn work_clocks(&mut self) {
        if self.pace == Pace::Resting {
            match self.shared.platform.work() {
                Ok(rates) if self.clocked == Some(rates) => {}
                Ok(rates) => {
                    self.log.record(Record::Clocked { rates });
                    self.clocked = Some(rates);
                }
                Err(reason) => self.log.record(Record::ClockRefused { reason }),
            }
        }
        self.pace = Pace::Working;
    }

    /// Note the GPU idle where no job is in hand, letting its clocks rest once it has
    /// idled [`REST_AFTER_NS`]. A refusal is recorded as [`Self::work_clocks`]' is.
    /// Answers whether they have just come to: what contexts can do without then goes.
    fn idle(&mut self) -> bool {
        if self.busy() {
            return false;
        }
        let now = self.shared.platform.now_ns();
        match self.pace {
            Pace::Working => {
                self.pace = Pace::Idle { since: now };
                false
            }
            Pace::Idle { since } if now.saturating_sub(since) >= REST_AFTER_NS => {
                if let Err(reason) = self.shared.platform.rest() {
                    self.log.record(Record::ClockRefused { reason });
                }
                self.pace = Pace::Resting;
                true
            }
            Pace::Idle { .. } | Pace::Resting => false,
        }
    }

    /// Make `context`'s domain current, the caches cleaned before another's
    /// goes. The switch is asked for even where it is current, so a stream
    /// the kernel silenced since is found before a job waits on it: one
    /// refused with the GPU's traffic stopped resets it and is asked for once
    /// more, and one refused otherwise leaves the GPU as it is.
    fn make_current(&mut self, context: &V3dContext<P>) -> Result<(), Loss> {
        let own = context.own().ok_or(Loss::Fault)?;
        if self.current.is_some_and(|current| current != context.id) {
            if let Err(why) = self.clean() {
                if !self.reset(why) {
                    return Err(Loss::Fault);
                }
            }
        }
        match self.shared.platform.select(Some(&own.domain)) {
            Ok(()) => {}
            Err(refused) if stopped(refused) => {
                if !self.reset(ResetCause::Stopped) {
                    return Err(Loss::Fault);
                }
                self.shared
                    .platform
                    .select(Some(&own.domain))
                    .map_err(switch_loss)?;
            }
            Err(refused) => return Err(switch_loss(refused)),
        }
        self.current = Some(context.id);
        Ok(())
    }

    /// Clean the caches, or answer why the GPU must be reset instead.
    fn clean(&mut self) -> Result<(), ResetCause> {
        match &mut self.gpu {
            Gpu::Up { windows, .. } => clean_caches(&self.shared.platform, windows),
            Gpu::Down { why, .. } => Err(*why),
        }
    }

    /// Put the next work of the job at `at` in hand on the GPU, or a pass's frame
    /// behind what it runs, answering whether it did: not where that work must
    /// wait for what is in hand to end.
    fn put_next(&mut self, at: usize) -> Result<bool, Failure> {
        let number = self.number();
        let Self {
            shared,
            gpu,
            buffers,
            job_batches,
            most_frames,
            ..
        } = self;
        let Gpu::Up { windows, lane } = gpu else {
            return Ok(false);
        };
        let (fault, reset) = (Failure::Lost(Loss::Fault), Failure::Reset);
        let mut queues = lane.queues(shared, windows);
        let turn = queues.jobs.get(at).ok_or(fault)?;
        let from = turn.cursor.clone();
        let own = own_of(&turn.job).map_err(Failure::Lost)?;
        if !queues.frames.is_empty() {
            match next_kind(&turn.job, &from, own).map_err(Failure::Lost)? {
                Next::Frame => {}
                Next::Alone => return Ok(false),
                Next::Done => {
                    if let Some(turn) = lane.jobs.get_mut(at) {
                        turn.begun = true;
                    }
                    return Ok(true);
                }
            }
        }
        // What ended wrote is read by the CPU, and by the GPU past its caches.
        queues.clean().map_err(reset)?;
        if turn.job.context().lost.load(Ordering::Acquire) {
            return Err(Failure::Lost(Loss::Overran));
        }
        let mut cursor = from.clone();
        let moves = (own, &shared.programs.moves);
        let work = next(&turn.job, &mut cursor, moves, *job_batches).map_err(Failure::Lost)?;
        let begun = work.is_none();
        match work {
            None => {}
            Some(Work::Frame(frame)) => {
                let [_, buffer] = buffers;
                let lists = write_lists(&frame, &own.arena, buffer).map_err(|_| fault)?;
                queues.put(Frame {
                    number,
                    job: turn.number,
                    from,
                    drawn: None,
                    lists,
                    tiles: arena_tiles(own.arena.address()).ok_or(fault)?,
                    more: More::Pool,
                    given: 0,
                    dirties: [false; 2],
                    at: At::Written,
                })?;
            }
            Some(Work::Laid(laid)) => {
                let drawn = Drawn {
                    command: cursor.command,
                    draws: laid.draws(),
                };
                let room = queues.frames.len() < *most_frames;
                if !(room && queues.may_shade(turn, &drawn)) {
                    return Ok(false);
                }
                let written = framed(&laid, own, (turn, number), &mut queues, buffers)?;
                let Some((Written { lists, dirties }, tiles)) = written else {
                    return Ok(false);
                };
                queues.put(Frame {
                    number,
                    job: turn.number,
                    from,
                    drawn: Some(drawn),
                    lists,
                    tiles,
                    more: More::Kept,
                    given: tiles.list_bytes,
                    dirties,
                    at: At::Written,
                })?;
            }
            Some(Work::Dispatch(config)) => {
                *queues.computing = true;
                *queues.dirty = true;
                // The stream's values and the push constants' copy reach memory
                // before the GPU is told to read them.
                dma_wmb();
                hang::zero(queues.windows)
                    .and_then(|()| kick_dispatch(queues.windows, config))
                    .map_err(|_| reset(ResetCause::Fault))?;
            }
        }
        if let Some(turn) = lane.jobs.get_mut(at) {
            turn.cursor = cursor;
            turn.begun = begun;
        }
        Ok(true)
    }
}

/// What kind of work `job` does next from `cursor`, looked at alone: nothing is
/// read or written for it.
fn next_kind<P: Platform>(job: &Job<V3d<P>>, cursor: &Cursor, own: &Own<P>) -> Result<Next, Loss> {
    let staged = arena_address(own.arena.address(), STAGING_OFFSET).map_err(|_| Loss::Fault)?;
    let commands = job.commands();
    let mut from = cursor.clone();
    while let Some(command) = commands.get(from.command) {
        if let Some(pass) = Pass::of(&command)? {
            match pass.step(from.step, from.drawn, staged) {
                Some(Step::Frame(_)) => return Ok(Next::Frame),
                Some(Step::Clear(_)) => return Ok(Next::Alone),
                None => {}
            }
        } else if pictured(&command, &mut from.clone())?.is_some() {
            return Ok(Next::Frame);
        } else if !pictures::ended(&command, from.span) {
            return Ok(Next::Alone);
        }
        from = Cursor {
            command: from.command + 1,
            ..Cursor::default()
        };
    }
    Ok(Next::Done)
}

/// Have `laid`, numbered `number` and of the job of `turn`, written into the
/// memory its context keeps for its frames, answering its lists and where it is
/// binned, or [`None`] where there is no memory for it until one in hand is
/// rendered.
fn framed<P: Platform>(
    laid: &Laid<'_, P>,
    own: &Own<P>,
    (turn, number): (&Turn<P>, u64),
    queues: &mut Queues<'_, P>,
    buffers: &mut [[u8; WRITER_BYTES]; 2],
) -> Result<Option<(Written, TileMemory)>, Failure> {
    let to = Taker {
        shared: queues.shared,
        own,
        job: &turn.job,
        number,
        oldest: queues.frames.front().map_or(number, |frame| frame.number),
    };
    match write_frame(laid, own, &to, queues, buffers) {
        Ok(written) => {
            own.kept.wrote(&to);
            Ok(Some(written))
        }
        Err(failure) => {
            own.kept.leave(number);
            if failure == Failure::Lost(Loss::OutOfMemory) && !to.first() {
                Ok(None)
            } else {
                Err(failure)
            }
        }
    }
}

/// Write `laid`, the frame `to`, the GPU attended to meanwhile: given up as
/// memory it does not have where the binner waits for what it took.
fn write_frame<P: Platform>(
    laid: &Laid<'_, P>,
    own: &Own<P>,
    to: &Taker<'_, P>,
    queues: &mut Queues<'_, P>,
    buffers: &mut [[u8; WRITER_BYTES]; 2],
) -> Result<(Written, TileMemory), Failure> {
    let programs = &to.shared.programs;
    let (bytes, tiling) = (laid.bytes(programs), laid.tiling());
    let needs = (bytes.needs(tiling), tiling.tile_state_bytes());
    let mut fitted = own.kept.place(to, needs).map_err(Failure::Lost)?;
    let tiles = fitted.tiles();
    let (read, part, mut lists) = fitted.read(to).map_err(Failure::Lost)?;
    let (mut unseen, mut stopped) = (0, None);
    let mut attend = |records| {
        if to.job.context().lost.load(Ordering::Acquire) {
            return Err(Loss::Overran);
        }
        unseen += records;
        if unseen < ATTEND_EVERY || queues.frames.is_empty() {
            return Ok(());
        }
        unseen = 0;
        queues.attend().map_err(|why| {
            stopped = Some(why);
            why.loss()
        })?;
        if queues.starves() {
            return Err(Loss::OutOfMemory);
        }
        Ok(())
    };
    let room = Room {
        read,
        part,
        bytes,
        tile_lists: tiles.lists,
        discard: arena_address(own.arena.address(), DISCARD_OFFSET)
            .map_err(|_| Failure::Lost(Loss::Fault))?,
        buffers,
        make_list: &mut |list, attend| lists.make(&list, attend),
        attend: &mut attend,
    };
    let written = laid.write((programs, own.programs.address()), room);
    let failure = |loss| stopped.map_or(Failure::Lost(loss), Failure::Reset);
    Ok((written.map_err(failure)?, tiles))
}

/// Where a transfer's frame is binned in the arena at `arena`.
pub(crate) fn arena_tiles(arena: u32) -> Option<TileMemory> {
    let at = |offset| arena_address(arena, offset).ok();
    Some(TileMemory {
        lists: at(TILE_ALLOC_OFFSET)?,
        list_bytes: TILE_ALLOC_BYTES,
        state: at(TILE_STATE_OFFSET)?,
    })
}

/// Set the GPU's invariant state after a reset: every L2T flush whole, the
/// interrupts it serves alone open, none pending, and its counters counting.
fn settle<W: Windows>(windows: &mut W) -> Result<(), DriverError> {
    windows.write(regs::CTL_L2TFLSTA, 0)?;
    windows.write(regs::CTL_L2TFLEND, u32::MAX)?;
    windows.write(regs::CTL_INT_MSK_SET, regs::INT_ALL & !regs::INT_SERVED)?;
    windows.write(regs::CTL_INT_MSK_CLR, regs::INT_SERVED)?;
    windows.write(regs::CTL_INT_CLR, regs::INT_ALL)?;
    // The MMU's are the kernel's, and the TFU runs nothing.
    windows.write(regs::HUB_INT_MSK_SET, regs::HUB_INT_ALL)?;
    windows.write(regs::HUB_INT_CLR, regs::HUB_INT_ALL)?;
    hang::arm(windows)
}

/// Whether a refused switch is one a reset puts right: the GPU's traffic
/// stopped, or the switch overtaken.
const fn stopped(refused: DriverError) -> bool {
    matches!(refused, DriverError::DeviceFault | DriverError::Busy)
}

/// What a job loses its context for where its switch was refused.
const fn switch_loss(refused: DriverError) -> Loss {
    match refused {
        DriverError::OutOfMemory => Loss::OutOfMemory,
        _ => Loss::Fault,
    }
}

/// End `domain`, answering whether it is gone: one a switch may still walk,
/// or its unit could not let go, is refused until a reset, and one the kernel
/// has let go is asked no more.
fn end<P: Platform, L: Recorder<Record>>(platform: &P, log: &mut L, domain: &P::Domain) -> bool {
    match platform.end_domain(domain) {
        Ok(()) | Err(DriverError::NotFound | DriverError::DeviceOffline) => true,
        Err(reason) => {
            log.record(Record::EndDeferred { reason });
            false
        }
    }
}

/// Write the TMU's combined writes and the L2T's dirty lines back, each
/// waited for within its budget, or answer why the GPU must be reset instead.
pub(crate) fn clean_caches<P: Platform>(
    platform: &P,
    windows: &mut P::Windows,
) -> Result<(), ResetCause> {
    let deadline = platform.now_ns().saturating_add(CLEAN_BUDGET_NS);
    let write = |windows: &mut P::Windows, value| {
        windows
            .write(regs::CTL_L2TCACTL, value)
            .map_err(|_| ResetCause::Fault)
    };
    settled(platform, windows, regs::L2TCACTL_L2TFLS, deadline)?;
    write(windows, regs::L2TCACTL_TMUWCF)?;
    settled(platform, windows, regs::L2TCACTL_TMUWCF, deadline)?;
    write(windows, regs::L2TCACTL_L2TFLS | regs::L2TCACTL_CLEAN)?;
    settled(platform, windows, regs::L2TCACTL_L2TFLS, deadline)
}

/// Wait for the L2T to drop `bit`, a bounded handshake: spun on for
/// [`CLEAN_SPIN_NS`], slept between polls after, and stuck past `deadline`.
fn settled<P: Platform>(
    platform: &P,
    windows: &P::Windows,
    bit: u32,
    deadline: u64,
) -> Result<(), ResetCause> {
    let spun = platform.now_ns().saturating_add(CLEAN_SPIN_NS);
    while windows
        .read(regs::CTL_L2TCACTL)
        .map_err(|_| ResetCause::Fault)?
        & bit
        != 0
    {
        let now = platform.now_ns();
        if now >= deadline {
            return Err(ResetCause::CacheStuck);
        }
        if now < spun {
            core::hint::spin_loop();
        } else {
            platform.pause(CLEAN_POLL_NS.min(deadline - now));
        }
    }
    Ok(())
}

/// Invalidate the L2T and every slice cache, so a job reads only what memory
/// holds.
pub(crate) fn invalidate<W: Windows>(windows: &mut W) -> Result<(), DriverError> {
    windows.write(
        regs::CTL_L2TCACTL,
        regs::L2TCACTL_L2TFLS | regs::L2TCACTL_FLUSH,
    )?;
    windows.write(regs::CTL_SLCACTL, regs::SLCACTL_ALL)
}

/// Start binning the frame whose binning list is `bin` into `tiles`, the caches
/// invalidated since it was written.
pub(crate) fn kick_binning<W: Windows>(
    windows: &mut W,
    tiles: TileMemory,
    bin: Span,
) -> Result<(), DriverError> {
    // No overflow pool a previous frame was given.
    windows.write(regs::PTB_BPOS, 0)?;
    windows.write(regs::CLE_CT0QMA, tiles.lists)?;
    windows.write(regs::CLE_CT0QMS, tiles.list_bytes)?;
    windows.write(regs::CLE_CT0QTS, tiles.state | regs::QTS_ENABLE)?;
    windows.write(regs::CLE_CT0QBA, bin.0)?;
    windows.write(regs::CLE_CT0QEA, bin.1)
}

/// Start the compute job `config` states, the caches invalidated first: its
/// first word, written last, starts it.
pub(crate) fn kick_dispatch<W: Windows>(
    windows: &mut W,
    config: [u32; 7],
) -> Result<(), DriverError> {
    invalidate(windows)?;
    for (&reg, &word) in regs::CSD_QUEUED_CFG.iter().zip(&config).skip(1) {
        windows.write(reg, word)?;
    }
    windows.write(regs::CSD_QUEUED_CFG[0], config[0])
}

/// What a command's piece at a cursor moves: its bytes, where they land, and
/// what lands.
struct Piece {
    len: u64,
    dst: u32,
    source: Source,
}

/// The next work of `job` from `cursor`, which it moves past the work: a
/// transfer's frame, an update's bytes staged into its context's arena as its
/// first frame is made; a frame of a pass's; or a compute job of at most
/// `job_batches` — of a dispatch, its counts read and its stream's values
/// written as its first job is made, or of a texel move of an image transfer
/// or a pass's clear, one of `moves`. `None` once every command is done.
fn next<'j, P: Platform>(
    job: &'j Job<V3d<P>>,
    cursor: &mut Cursor,
    (own, moves): (&Own<P>, &Moves),
    job_batches: u64,
) -> Result<Option<Work<'j, P>>, Loss> {
    let arena = &own.arena;
    let commands = job.commands();
    loop {
        let Some(command) = commands.get(cursor.command) else {
            return Ok(None);
        };
        let piece = match command {
            JobCommand::Copy { src, dst, spans } => match spans.get(cursor.span) {
                Some(span) => Some(Piece {
                    len: span.len,
                    dst: dst.address(span.dst)?,
                    source: Source::Texels(src.address(span.src)?),
                }),
                None => None,
            },
            JobCommand::Fill {
                dst,
                offset,
                size,
                word,
            } if cursor.span == 0 => Some(Piece {
                len: size,
                dst: dst.address(offset)?,
                source: Source::Word(word),
            }),
            JobCommand::Update { dst, offset, data } if cursor.span == 0 => {
                if !cursor.staged {
                    arena
                        .write(STAGING_OFFSET as usize, data)
                        .map_err(|_| Loss::Fault)?;
                    cursor.staged = true;
                }
                let staged =
                    arena_address(arena.address(), STAGING_OFFSET).map_err(|_| Loss::Fault)?;
                Some(Piece {
                    len: data.len() as u64,
                    dst: dst.address(offset)?,
                    source: Source::Texels(staged),
                })
            }
            JobCommand::Fill { .. } | JobCommand::Update { .. } => None,
            JobCommand::Dispatch {
                pipeline,
                sets,
                push,
                counts,
            } => {
                if let Some(work) = dispatched(pipeline, (sets, push, counts), cursor, job_batches)?
                {
                    return Ok(Some(work));
                }
                None
            }
            JobCommand::BufferImage { .. }
            | JobCommand::CopyImage { .. }
            | JobCommand::ClearImage { .. } => {
                let transfer = image_transfer(command, arena)?;
                while transfer.has(cursor.span) {
                    if let Some(picture) = pictured(&command, cursor)? {
                        return Ok(Some(Work::Laid(Laid::Picture(picture))));
                    }
                    if let Some(work) = moved(&transfer, cursor, (own, moves), job_batches)? {
                        return Ok(Some(work));
                    }
                }
                None
            }
            JobCommand::Pass { .. } => {
                let pass = Pass::of(&command)?.ok_or(Loss::Fault)?;
                if let Some(work) = passed(pass, cursor, (own, moves), job_batches)? {
                    return Ok(Some(work));
                }
                None
            }
        };
        let Some(Piece { len, dst, source }) = piece else {
            *cursor = Cursor {
                command: cursor.command + 1,
                ..Cursor::default()
            };
            continue;
        };
        let remaining = len.saturating_sub(cursor.done);
        if remaining == 0 {
            cursor.span += 1;
            cursor.done = 0;
            continue;
        }
        let (width, height) =
            transfer_frame(remaining / u64::from(TEXEL_BYTES)).ok_or(Loss::Fault)?;
        let done = u32::try_from(cursor.done).map_err(|_| Loss::Fault)?;
        let advance = |address: u32| address.checked_add(done).ok_or(Loss::Fault);
        let source = match source {
            Source::Texels(src) => Source::Texels(advance(src)?),
            word @ Source::Word(_) => word,
        };
        let frame = TransferFrame::new(width, height, advance(dst)?, source).ok_or(Loss::Fault)?;
        cursor.done += frame.bytes();
        return Ok(Some(Work::Frame(frame)));
    }
}

/// The next work of `pass` from `cursor`, which it moves past the work: a
/// compute job of a clear's texel move, one of `moves`, or a frame. `None` once
/// its every step has run.
fn passed<'a, P: Platform>(
    pass: Pass<'a, P>,
    cursor: &mut Cursor,
    (own, moves): (&Own<P>, &Moves),
    job_batches: u64,
) -> Result<Option<Work<'a, P>>, Loss> {
    let staged = arena_address(own.arena.address(), STAGING_OFFSET).map_err(|_| Loss::Fault)?;
    while let Some(step) = pass.step(cursor.step, cursor.drawn, staged) {
        if let Step::Clear(transfer) = &step {
            while transfer.has(cursor.span) {
                if let Some(work) = moved(transfer, cursor, (own, moves), job_batches)? {
                    return Ok(Some(work));
                }
            }
        }
        let (next, drawn) = match &step {
            Step::Frame(PassFrame::Draw(part)) if !part.last => (cursor.step, part.draws.end),
            _ => (cursor.step + 1, 0),
        };
        *cursor = Cursor {
            command: cursor.command,
            step: next,
            drawn,
            ..Cursor::default()
        };
        if let Step::Frame(frame) = step {
            return Ok(Some(Work::Laid(Laid::Pass(pass, frame))));
        }
    }
    Ok(None)
}

/// The next compute job of a dispatch of `pipeline` from `cursor`, which it
/// moves past the job: its counts read and its stream's values written as
/// its first job is made. `None` once every slab has run.
fn dispatched<P: Platform>(
    pipeline: &V3dCompute<P>,
    (sets, push, counts): (Sets<'_, V3d<P>>, &[u32], Counts<'_, V3dMemory<P>>),
    cursor: &mut Cursor,
    job_batches: u64,
) -> Result<Option<Work<'static, P>>, Loss> {
    if cursor.slabs.is_none() {
        let counts = match counts {
            Counts::Direct(counts) => counts,
            Counts::Indirect { memory, offset } => indirect(memory, offset)?,
        };
        if counts.iter().any(|&count| count > MAX_WORKGROUP_COUNT) {
            return Err(Loss::Fault);
        }
        // A dispatch of no workgroups runs no job.
        if !counts.contains(&0) {
            cursor.slabs = Some(Slabs::new(counts, pipeline.most(job_batches)).ok_or(Loss::Fault)?);
            pipeline.supply(sets, push, counts)?;
        }
    }
    cursor
        .slabs
        .as_mut()
        .and_then(Iterator::next)
        .map(|slab| pipeline.job(&slab).map(Work::Dispatch))
        .transpose()
}

/// The texel moves the image transfer `command` runs, a clear's texel staged
/// in `arena`.
fn image_transfer<'a, P: Platform>(
    command: JobCommand<'a, V3d<P>>,
    arena: &P::Carve,
) -> Result<Transfer<'a>, Loss> {
    Ok(match command {
        JobCommand::BufferImage {
            memory,
            offset,
            image,
            regions,
            direction,
        } => Transfer::BufferImage {
            buffer: memory.address(offset)?,
            image,
            regions,
            direction,
        },
        JobCommand::CopyImage { src, dst, regions } => Transfer::Images { src, dst, regions },
        JobCommand::ClearImage {
            image,
            value,
            ranges,
        } => Transfer::Clear {
            image,
            value,
            ranges,
            staged: arena_address(arena.address(), STAGING_OFFSET).map_err(|_| Loss::Fault)?,
        },
        _ => return Err(Loss::Fault),
    })
}

/// The next frame of `command` from `cursor`, which it moves past the frame: a
/// layer of the copy's region or the clear's level there, where the tile buffer
/// moves it whole.
fn pictured<P: Platform>(
    command: &JobCommand<'_, V3d<P>>,
    cursor: &mut Cursor,
) -> Result<Option<Picture>, Loss> {
    let layer = u32::try_from(cursor.done).map_err(|_| Loss::Fault)?;
    let Some((picture, last)) = Picture::of(command, cursor.span, layer)? else {
        return Ok(None);
    };
    (cursor.span, cursor.done) = if last {
        (cursor.span + 1, 0)
    } else {
        (cursor.span, cursor.done + 1)
    };
    Ok(Some(picture))
}

/// The next compute job of the texel moves of `transfer`'s region at `cursor`,
/// which it moves past the job: each piece's stream, push constants and records
/// written into its context's carve of `moves` — and a clear's texel staged
/// in its arena — as its first job is made. `None` once every piece of the
/// region has run, `cursor` at the next.
fn moved<P: Platform>(
    transfer: &Transfer<'_>,
    cursor: &mut Cursor,
    (own, moves): (&Own<P>, &Moves),
    job_batches: u64,
) -> Result<Option<Work<'static, P>>, Loss> {
    loop {
        if let (Some(slabs), Some(moving)) = (cursor.slabs.as_mut(), cursor.moving) {
            if let Some(slab) = slabs.next() {
                let laid = moves.laid(moving).ok_or(Loss::Fault)?;
                return Ok(Some(Work::Dispatch(laid.job(&own.programs, &slab)?)));
            }
            cursor.slabs = None;
            cursor.moving = None;
            cursor.done += 1;
        }
        let piece = u32::try_from(cursor.done).map_err(|_| Loss::Fault)?;
        let Some(planned) = transfer.plan(cursor.span, piece)? else {
            cursor.span += 1;
            cursor.done = 0;
            return Ok(None);
        };
        if let Some(texel) = planned.staged {
            let mut bytes = [0; 16];
            for (at, word) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(texel) {
                *at = word.to_le_bytes();
            }
            own.arena
                .write(STAGING_OFFSET as usize, &bytes)
                .map_err(|_| Loss::Fault)?;
        }
        let laid = moves.laid(planned.moves).ok_or(Loss::Fault)?;
        laid.supply(
            &own.programs,
            &planned,
            &planned.push.words(),
            planned.counts,
        )?;
        cursor.slabs = Some(Slabs::new(planned.counts, laid.most(job_batches)).ok_or(Loss::Fault)?);
        cursor.moving = Some(planned.moves);
    }
}

/// The workgroup counts at `offset` into `memory`: three little-endian words.
fn indirect<P: Platform>(memory: &V3dMemory<P>, offset: u64) -> Result<[u32; 3], Loss> {
    let mut bytes = [0u8; 12];
    let offset = usize::try_from(offset).map_err(|_| Loss::Fault)?;
    memory
        .carve()
        .ok_or(Loss::Fault)?
        .read(offset, &mut bytes)
        .map_err(|_| Loss::Fault)?;
    let mut counts = [0u32; 3];
    for (count, word) in counts.iter_mut().zip(bytes.as_chunks::<4>().0) {
        *count = u32::from_le_bytes(*word);
    }
    Ok(counts)
}

#[cfg(test)]
#[path = "engine_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "engine_client_tests.rs"]
mod client_tests;

#[cfg(test)]
#[path = "engine_compute_tests.rs"]
mod compute_tests;

#[cfg(test)]
#[path = "engine_image_tests.rs"]
mod image_tests;

#[cfg(test)]
#[path = "engine_pass_tests.rs"]
pub(crate) mod pass_tests;

#[cfg(test)]
#[path = "engine_beside_tests.rs"]
mod beside_tests;
