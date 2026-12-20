//! The engine: the one thread that drives the GPU. It runs one job at a time,
//! making the job's context's domain current first; each of a job's
//! transfers runs as frames, each a binning job then a rendering job, each
//! started by its list's end address and answered by its interrupt, and each
//! dispatch as compute jobs, a slab of its workgroups apiece, each started by
//! its configuration's first word and answered by its interrupt.
//!
//! The V3D's caches sit ahead of its MMU, indexed by device address: every
//! job begins with them invalidated, so none reads what another job or
//! context left, and a context is switched away from only once they are
//! cleaned, so nothing it dirtied is written back through another's table.
//! What a compute job's TMU writes is cleaned back once it ends, before the
//! CPU reads a count or writes a list and before its job is answered.
//!
//! A job the GPU may still be running when it fails is answered at once but
//! held until a reset has stopped the GPU, so the memory it reaches outlives
//! every access the GPU makes. Memory and pipelines let go are given back
//! only while the GPU runs nothing: the kernel confirms a carve gone from the
//! domain current only once the GPU falls idle, and stops the traffic of one
//! still busy, which would stop a job mid-flight. A reset stopping work records first what the
//! GPU's registers and counters read of it. A refused reset leaves the GPU
//! untouched, its domain current: each later job asks for the reset again,
//! losing its context while it is refused.
//!
//! The GPU's clock is held at its most from a job's start and let rest once
//! the GPU has idled [`REST_AFTER_NS`].

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

use tairix_abi::time::NANOS_PER_SEC_U64;
use tairix_abi::DriverError;
use tairix_dma_barrier::{dma_rmb, dma_wmb};
use tairix_drvrt::Recorder;
use tairix_gpu::{Counts, Job, JobCommand, Loss, Sets, Upkeep};
use tairix_shaders::texels::Move;

use crate::backend::{Own, Retiring, Shared, V3d, V3dContext, V3dMemory};
use crate::csd::{Slabs, MAX_JOB_BATCHES, MAX_WORKGROUP_COUNT};
use crate::frame::{transfer_frame, TEXEL_BYTES};
use crate::hang;
use crate::moves::Moves;
use crate::pipeline::V3dCompute;
use crate::platform::{Carve, Platform, Refused, Windows};
use crate::regs;
use crate::texels::Transfer;
use crate::transfer::{
    arena_address, write_lists, Lists, Source, TransferFrame, LISTS_BYTES, LISTS_OFFSET,
    OVERFLOW_BYTES, OVERFLOW_OFFSET, STAGING_OFFSET, TILE_ALLOC_BYTES, TILE_ALLOC_OFFSET,
    TILE_STATE_OFFSET,
};
use crate::OpenRefused;

/// The longest a cache's clean may take before the GPU is reset: far past
/// the microseconds a healthy one takes.
pub const CLEAN_BUDGET_NS: u64 = 100_000_000;

/// How long a clean is waited for spinning: one of little takes microseconds,
/// which a sleep would overshoot.
const CLEAN_SPIN_NS: u64 = 10_000;

/// How long each later wait for a clean sleeps.
const CLEAN_POLL_NS: u64 = 100_000;

/// How long the GPU idles before its clock rests: a second, past any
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
    /// The GPU's clock would not change, so the GPU runs on at the rate it
    /// has.
    ClockRefused {
        /// The clock's refusal.
        reason: DriverError,
    },
    /// What the GPU's registers read as a reset stops the work it runs,
    /// recorded ahead of that reset's own record.
    Probed {
        /// The work.
        work: Phase,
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
}

impl ResetCause {
    /// What a job the GPU runs as it resets for this loses its context for.
    const fn loss(self) -> Loss {
        match self {
            Self::Overran => Loss::Overran,
            Self::Fault | Self::Stopped | Self::CacheStuck | Self::Unswitched => Loss::Fault,
        }
    }
}

/// How the GPU's clock has been asked to run.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Pace {
    /// At rest.
    Resting,
    /// At its most, for work.
    Working,
    /// At its most, the GPU idle since `since`.
    Idle { since: u64 },
}

/// What the work in flight waits for.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Phase {
    /// A frame's binning.
    Binning,
    /// A frame's rendering.
    Rendering,
    /// A compute job.
    Computing,
}

/// Where a job's commands have got to.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Cursor {
    command: usize,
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

/// The job the GPU runs.
struct Running<P: Platform> {
    job: Job<V3d<P>>,
    cursor: Cursor,
    lists: Lists,
    phase: Phase,
    /// Whether the binner's overflow pool went to the frame binning.
    overflowed: bool,
    /// Whether a compute job ran since the caches were last cleaned.
    dirty: bool,
}

/// What the running job puts on the GPU next.
enum Work {
    /// A transfer's frame.
    Frame(TransferFrame),
    /// A compute job: its configuration, the first word starting it.
    Dispatch([u32; 7]),
}

/// How a job failed.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Failure {
    /// With none of it on the GPU, its context lost for this.
    Lost(Loss),
    /// The GPU, which may be running it, must be reset for this first.
    Reset(ResetCause),
}

/// What the GPU's answer leaves to do.
enum After {
    Wait,
    Advance,
    Fail(Failure),
}

/// The GPU as the engine holds it.
enum Gpu<P: Platform> {
    /// Out of reset and settled, its windows mapped.
    Up {
        windows: P::Windows,
        running: Option<Running<P>>,
    },
    /// Touched no more until a reset for `why` answers.
    Down {
        why: ResetCause,
        /// Windows still mapped, which that reset gives back first.
        kept: Option<P::Windows>,
        /// A job the GPU may still be running, answered: it goes, and what
        /// it reaches with it, once that reset has stopped the GPU.
        doomed: Option<Job<V3d<P>>>,
    },
}

/// The one thread driving the GPU.
pub struct Engine<P: Platform, L: Recorder<Record>> {
    shared: Arc<Shared<P>>,
    gpu: Gpu<P>,
    log: L,
    /// The context whose domain is current, or may be after a refused reset.
    current: Option<u64>,
    /// Domains a switch may still walk, ended at the next reset, each with
    /// what pays for it.
    stalled: Vec<(P::Domain, Upkeep)>,
    pace: Pace,
    lists: [u8; LISTS_BYTES as usize],
    /// The most batches a compute job runs.
    job_batches: u64,
}

/// The GPU woken for its driver: its clock asked to work, as the bridges a
/// reset cycles answer only with it running; reset from the hold the kernel
/// keeps it in; checked a V3D 4.2 of one core; and settled. Its windows, and
/// the QPUs its core holds.
///
/// # Errors
///
/// The step that refused: the reset's refusal, or
/// [`DriverError::Unsupported`] for another GPU or a core stating no QPUs.
pub(crate) fn wake<P: Platform, L: Recorder<Record>>(
    platform: &P,
    log: &mut L,
) -> Result<(P::Windows, u32), OpenRefused> {
    if let Err(reason) = platform.pace(true) {
        log.record(Record::ClockRefused { reason });
    }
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
    let qpus = windows
        .read(regs::CTL_IDENT1)
        .map(regs::qpus)
        .map_err(OpenRefused::at(
            "gpu: its core's identity could not be read",
        ))?;
    if qpus == 0 {
        return Err(OpenRefused {
            step: "gpu: its core states no QPUs",
            reason: DriverError::Unsupported,
        });
    }
    settle(&mut windows).map_err(OpenRefused::at("gpu: its interrupts would not settle"))?;
    Ok((windows, qpus))
}

impl<P: Platform, L: Recorder<Record>> Engine<P, L> {
    /// The engine for the backend sharing `shared`, over the GPU [`wake`]
    /// answered `windows` of.
    pub(crate) fn new(shared: Arc<Shared<P>>, log: L, windows: P::Windows) -> Self {
        let since = shared.platform.now_ns();
        Self {
            shared,
            gpu: Gpu::Up {
                windows,
                running: None,
            },
            log,
            current: None,
            stalled: Vec::new(),
            pace: Pace::Idle { since },
            lists: [0; LISTS_BYTES as usize],
            job_batches: MAX_JOB_BATCHES,
        }
    }

    /// The same engine, each compute job running at most `batches`, so a
    /// test's dispatch runs as several.
    #[cfg(test)]
    pub(crate) const fn with_job_batches(mut self, batches: u64) -> Self {
        self.job_batches = batches;
        self
    }

    /// Do what can be done now: take the GPU's answer, let a lost context's
    /// job go, give back what was let go while the GPU runs nothing, end the
    /// domains of contexts gone, start the next job, and let the clock of a
    /// GPU long idle rest.
    pub fn step(&mut self) {
        match self.answer() {
            After::Wait => {}
            After::Advance => self.advance(),
            After::Fail(failure) => self.fail(failure),
        }
        self.drop_lost();
        if self.quiet() {
            self.release();
        }
        self.retire();
        if !self.busy() {
            self.start();
        }
        if !self.busy() {
            self.idle();
        }
    }

    /// Whether a job runs.
    #[must_use]
    pub const fn busy(&self) -> bool {
        matches!(
            self.gpu,
            Gpu::Up {
                running: Some(_),
                ..
            }
        )
    }

    /// Whether the GPU runs nothing: no job, and none a refused reset left it
    /// perhaps running.
    const fn quiet(&self) -> bool {
        !matches!(
            self.gpu,
            Gpu::Up {
                running: Some(_),
                ..
            } | Gpu::Down {
                doomed: Some(_),
                ..
            }
        )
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
        let (windows, mut doomed) = match core::mem::replace(&mut self.gpu, down) {
            Gpu::Up { windows, running } => {
                if let Some(running) = &running {
                    self.log.record(Record::Probed {
                        work: running.phase,
                        probes: hang::probe(&windows),
                    });
                    let (counts, wrapped) = hang::count(&windows);
                    self.log.record(Record::Counted { counts, wrapped });
                }
                (Some(windows), running.map(|running| running.job))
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
                    running: None,
                };
            }
            Err(Refused {
                reason,
                reset,
                kept,
            }) => {
                self.log.record(Record::ResetFailed { reason });
                if !reset {
                    if let Some(job) = doomed.as_mut() {
                        job.answer(Err(why.loss()));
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
        if let Some(job) = doomed {
            job.finish(Err(why.loss()));
        }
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

    /// Let the running job go losing its context, the GPU reset first where
    /// it may still be running it.
    fn fail(&mut self, failure: Failure) {
        match failure {
            Failure::Reset(why) => {
                self.reset(why);
            }
            Failure::Lost(loss) => {
                if let Gpu::Up { running, .. } = &mut self.gpu {
                    if let Some(running) = running.take() {
                        running.job.finish(Err(loss));
                    }
                }
            }
        }
    }

    /// Take the GPU's answer to the work in flight. One raised while none
    /// is, which no job asks, is cleared so the line cannot storm.
    fn answer(&mut self) -> After {
        let Gpu::Up { windows, running } = &mut self.gpu else {
            return After::Wait;
        };
        let fault = After::Fail(Failure::Reset(ResetCause::Fault));
        let Ok(status) = windows.read(regs::CTL_INT_STS) else {
            return fault;
        };
        let served = status & regs::INT_SERVED;
        if served == 0 {
            return After::Wait;
        }
        if windows.write(regs::CTL_INT_CLR, served).is_err() {
            return fault;
        }
        let Some(running) = running.as_mut() else {
            return After::Wait;
        };
        if served & regs::INT_OUTOMEM != 0 {
            if running.phase != Phase::Binning || running.overflowed {
                return fault;
            }
            running.overflowed = true;
            let pool = running
                .job
                .context()
                .own()
                .and_then(|own| arena_address(own.arena.address(), OVERFLOW_OFFSET).ok());
            let given = pool.is_some_and(|pool| {
                windows.write(regs::PTB_BPOA, pool).is_ok()
                    && windows.write(regs::PTB_BPOS, OVERFLOW_BYTES).is_ok()
            });
            if !given {
                return fault;
            }
        }
        match (
            running.phase,
            served & (regs::INT_FLDONE | regs::INT_FRDONE | regs::INT_CSDDONE),
        ) {
            (_, 0) => After::Wait,
            (Phase::Binning, regs::INT_FLDONE) => {
                let render = running.lists.render;
                let kicked = invalidate(windows)
                    .and_then(|()| windows.write(regs::CLE_CT1QBA, render.0))
                    .and_then(|()| windows.write(regs::CLE_CT1QEA, render.1));
                if kicked.is_err() {
                    return fault;
                }
                running.phase = Phase::Rendering;
                After::Wait
            }
            (Phase::Rendering, regs::INT_FRDONE) => {
                // What the frame stored is read only after its answer.
                dma_rmb();
                After::Advance
            }
            (Phase::Computing, regs::INT_CSDDONE) => After::Advance,
            _ => fault,
        }
    }

    /// Let the jobs of contexts the watchdog lost go: the running one once
    /// the GPU is reset, which stops it.
    fn drop_lost(&mut self) {
        let lost = |job: &Job<V3d<P>>| job.context().lost.load(Ordering::Acquire);
        if matches!(&self.gpu, Gpu::Up {
            running: Some(running),
            ..
        } if lost(&running.job))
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

    /// Give back what memories and pipelines let go, a context among them
    /// retiring as its last goes.
    fn release(&self) {
        loop {
            let Some(released) = self.shared.work.lock().released.pop() else {
                return;
            };
            drop(released);
        }
    }

    /// End the domains of contexts gone. None runs a job, which holds its
    /// context; one current is switched from first. Room to keep a domain
    /// whose end is refused is had before its context is taken, so none is
    /// let go unended.
    fn retire(&mut self) {
        while !self.shared.work.lock().retiring.is_empty() && self.stalled.try_reserve(1).is_ok() {
            let Some(Retiring {
                id,
                domain,
                arena,
                moves,
                upkeep,
            }) = self.shared.work.lock().retiring.pop()
            else {
                return;
            };
            if self.current == Some(id) {
                self.leave_current();
            }
            drop((arena, moves));
            if !end(&self.shared.platform, &mut self.log, &domain) {
                self.stalled.push((domain, upkeep));
            }
        }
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

    /// Start jobs until one runs or none is left.
    fn start(&mut self) {
        while !self.busy() {
            let Some(job) = self.shared.work.lock().jobs.pop_front() else {
                return;
            };
            self.begin(job);
        }
    }

    /// Run `job`, the clock working and its context's domain current, or
    /// answer it lost where it cannot run. A GPU down is reset first, once.
    fn begin(&mut self, job: Job<V3d<P>>) {
        if job.context().lost.load(Ordering::Acquire) {
            job.finish(Err(Loss::Overran));
            return;
        }
        // Ahead of a reset, whose bridges answer only with the clock running.
        self.work_clock();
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
        let Gpu::Up { running, .. } = &mut self.gpu else {
            job.finish(Err(Loss::Fault));
            return;
        };
        *running = Some(Running {
            job,
            cursor: Cursor::default(),
            lists: Lists::default(),
            phase: Phase::Binning,
            overflowed: false,
            dirty: false,
        });
        self.advance();
    }

    /// Hold the clock at its most, unless it is already.
    fn work_clock(&mut self) {
        if self.pace == Pace::Resting {
            self.pace_clock(true);
        }
        self.pace = Pace::Working;
    }

    /// Note the GPU idle, letting its clock rest once it has idled
    /// [`REST_AFTER_NS`].
    fn idle(&mut self) {
        let now = self.shared.platform.now_ns();
        match self.pace {
            Pace::Working => self.pace = Pace::Idle { since: now },
            Pace::Idle { since } if now.saturating_sub(since) >= REST_AFTER_NS => {
                self.pace_clock(false);
                self.pace = Pace::Resting;
            }
            Pace::Idle { .. } | Pace::Resting => {}
        }
    }

    /// Ask the clock to work or rest. A refusal is recorded and not asked
    /// again until the GPU next idles or works: it only leaves the GPU at
    /// the rate it has.
    fn pace_clock(&mut self, working: bool) {
        if let Err(reason) = self.shared.platform.pace(working) {
            self.log.record(Record::ClockRefused { reason });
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

    /// Start the running job's next work, or answer the job once it has none
    /// left.
    fn advance(&mut self) {
        match self.kick_next() {
            Ok(true) => {}
            Ok(false) => {
                if let Gpu::Up { running, .. } = &mut self.gpu {
                    if let Some(running) = running.take() {
                        running.job.finish(Ok(()));
                    }
                }
            }
            Err(failure) => self.fail(failure),
        }
    }

    /// Start the running job's next work — a frame's binning, its lists
    /// written, or a compute job — answering whether it had any. Between them
    /// the GPU runs nothing, so a job the watchdog lost goes with no reset.
    fn kick_next(&mut self) -> Result<bool, Failure> {
        let Gpu::Up {
            windows,
            running: Some(running),
        } = &mut self.gpu
        else {
            return Ok(false);
        };
        if running.dirty {
            clean_caches(&self.shared.platform, windows).map_err(Failure::Reset)?;
            running.dirty = false;
            // What the TMU wrote is read only once it is cleaned.
            dma_rmb();
        }
        if running.job.context().lost.load(Ordering::Acquire) {
            return Err(Failure::Lost(Loss::Overran));
        }
        let lost = Failure::Lost(Loss::Fault);
        let own = running.job.context().own().ok_or(lost)?;
        let arena = own.arena.address();
        let Some(work) = next(
            &running.job,
            &mut running.cursor,
            (own, &self.shared.moves),
            self.job_batches,
        )
        .map_err(Failure::Lost)?
        else {
            return Ok(false);
        };
        let kicked = match work {
            Work::Frame(frame) => {
                let lists = write_lists(&frame, arena, &mut self.lists).map_err(|_| lost)?;
                let written = self.lists.get(..lists.len).ok_or(lost)?;
                own.arena
                    .write(LISTS_OFFSET as usize, written)
                    .map_err(|_| lost)?;
                running.lists = lists;
                running.phase = Phase::Binning;
                running.overflowed = false;
                // The lists, and what an update staged, reach memory before
                // the GPU is told to read them.
                dma_wmb();
                kick_binning(windows, arena, lists)
            }
            Work::Dispatch(config) => {
                running.phase = Phase::Computing;
                running.dirty = true;
                // The stream's values and the push constants' copy reach
                // memory before the GPU is told to read them.
                dma_wmb();
                kick_dispatch(windows, config)
            }
        };
        kicked.map_err(|_| Failure::Reset(ResetCause::Fault))?;
        Ok(true)
    }
}

/// Set the GPU's invariant state after a reset: every L2T flush whole, the
/// interrupts it serves alone open, none pending, and its counters counting.
fn settle<W: Windows>(windows: &mut W) -> Result<(), DriverError> {
    windows.write(regs::CTL_L2TFLSTA, 0)?;
    windows.write(regs::CTL_L2TFLEND, u32::MAX)?;
    windows.write(regs::CTL_INT_MSK_SET, regs::INT_ALL & !regs::INT_SERVED)?;
    windows.write(regs::CTL_INT_MSK_CLR, regs::INT_SERVED)?;
    windows.write(regs::CTL_INT_CLR, regs::INT_ALL)?;
    // The MMU's are the kernel's, and the TFU runs nothing yet.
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

/// Start binning `lists`' frame, its tile memory in the arena at `arena`, the
/// caches invalidated and the counters zeroed first.
pub(crate) fn kick_binning<W: Windows>(
    windows: &mut W,
    arena: u32,
    lists: Lists,
) -> Result<(), DriverError> {
    let at = |offset| arena_address(arena, offset).map_err(|_| DriverError::OutOfRange);
    invalidate(windows)?;
    hang::zero(windows)?;
    // No overflow pool a previous frame was given.
    windows.write(regs::PTB_BPOS, 0)?;
    windows.write(regs::CLE_CT0QMA, at(TILE_ALLOC_OFFSET)?)?;
    windows.write(regs::CLE_CT0QMS, TILE_ALLOC_BYTES)?;
    windows.write(regs::CLE_CT0QTS, at(TILE_STATE_OFFSET)? | regs::QTS_ENABLE)?;
    windows.write(regs::CLE_CT0QBA, lists.bin.0)?;
    windows.write(regs::CLE_CT0QEA, lists.bin.1)
}

/// Start the compute job `config` states, the caches invalidated and the
/// counters zeroed first: its first word, written last, starts it.
pub(crate) fn kick_dispatch<W: Windows>(
    windows: &mut W,
    config: [u32; 7],
) -> Result<(), DriverError> {
    invalidate(windows)?;
    hang::zero(windows)?;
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
/// first frame is made, or a compute job of at most `job_batches` — of a
/// dispatch, its counts read and its stream's values written as its first job
/// is made, or of a texel move of an image transfer, one of `moves`. `None`
/// once every command is done.
fn next<P: Platform>(
    job: &Job<V3d<P>>,
    cursor: &mut Cursor,
    (own, moves): (&Own<P>, &Moves),
    job_batches: u64,
) -> Result<Option<Work>, Loss> {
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
                    dst: device(dst, span.dst)?,
                    source: Source::Texels(device(src, span.src)?),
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
                dst: device(dst, offset)?,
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
                    dst: device(dst, offset)?,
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
                if let Some(work) = moved(&transfer, cursor, (own, moves), job_batches)? {
                    return Ok(Some(work));
                }
                None
            }
            // The device states no drawing.
            JobCommand::Pass { .. } => return Err(Loss::Fault),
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

/// The next compute job of a dispatch of `pipeline` from `cursor`, which it
/// moves past the job: its counts read and its stream's values written as
/// its first job is made. `None` once every slab has run.
fn dispatched<P: Platform>(
    pipeline: &V3dCompute<P>,
    (sets, push, counts): (Sets<'_, V3d<P>>, &[u32], Counts<'_, V3dMemory<P>>),
    cursor: &mut Cursor,
    job_batches: u64,
) -> Result<Option<Work>, Loss> {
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
            buffer: device(memory, offset)?,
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

/// The next compute job of `transfer`'s texel moves from `cursor`, which it
/// moves past the job: each piece's stream, push constants and records
/// written into its context's carve of `moves` — and a clear's texel staged
/// in its arena — as its first job is made. `None` once every piece has run.
fn moved<P: Platform>(
    transfer: &Transfer<'_>,
    cursor: &mut Cursor,
    (own, moves): (&Own<P>, &Moves),
    job_batches: u64,
) -> Result<Option<Work>, Loss> {
    loop {
        if let (Some(slabs), Some(moving)) = (cursor.slabs.as_mut(), cursor.moving) {
            if let Some(slab) = slabs.next() {
                let laid = moves.laid(moving).ok_or(Loss::Fault)?;
                return Ok(Some(Work::Dispatch(laid.job(&own.moves, &slab)?)));
            }
            cursor.slabs = None;
            cursor.moving = None;
            cursor.done += 1;
        }
        if !transfer.has(cursor.span) {
            return Ok(None);
        }
        let piece = u32::try_from(cursor.done).map_err(|_| Loss::Fault)?;
        let Some(planned) = transfer.plan(cursor.span, piece)? else {
            cursor.span += 1;
            cursor.done = 0;
            continue;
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
        laid.supply(&own.moves, &planned, &planned.push.words(), planned.counts)?;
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

/// The device address `offset` into `memory`.
fn device<P: Platform>(memory: &V3dMemory<P>, offset: u64) -> Result<u32, Loss> {
    let carve = memory.carve().ok_or(Loss::Fault)?;
    u32::try_from(offset)
        .ok()
        .and_then(|offset| carve.address().checked_add(offset))
        .ok_or(Loss::Fault)
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "engine_compute_tests.rs"]
mod compute_tests;

#[cfg(test)]
#[path = "engine_image_tests.rs"]
mod image_tests;
