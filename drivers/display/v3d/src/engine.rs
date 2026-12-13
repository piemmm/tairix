//! The engine: the one thread that drives the GPU. It runs one job at a time,
//! making the job's context's domain current first; each of a job's
//! transfers runs as frames, each a binning job then a rendering job, each
//! started by its list's end address and answered by its interrupt.
//!
//! The V3D's caches sit ahead of its MMU, indexed by device address: every
//! binning and rendering job begins with them invalidated, so none reads what
//! another job or context left, and a context is switched away from only
//! once they are cleaned, so nothing it dirtied is written back through
//! another's table.
//!
//! A job the GPU may still be running when it fails is answered at once but
//! held until a reset has stopped the GPU, so the memory it reaches outlives
//! every access the GPU makes. A refused reset leaves the GPU untouched, its
//! domain current: each later job asks for the reset again, losing its
//! context while it is refused.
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
use tairix_gpu::{Job, JobCommand, Loss, Upkeep};

use crate::backend::{Retiring, Shared, V3d, V3dContext};
use crate::frame::{transfer_frame, TEXEL_BYTES};
use crate::platform::{Carve, Platform, Refused, Windows};
use crate::regs;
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

/// What a frame in flight waits for.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Phase {
    Binning,
    Rendering,
}

/// Where a job's commands have got to.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct Cursor {
    command: usize,
    /// A copy's span.
    span: usize,
    /// Bytes of the command, or of its span, already moved.
    done: u64,
    /// Whether an update's bytes are in the arena.
    staged: bool,
}

/// The job the GPU runs.
struct Running<P: Platform> {
    job: Job<V3d<P>>,
    cursor: Cursor,
    lists: Lists,
    phase: Phase,
    /// Whether the binner's overflow pool went to the frame binning.
    overflowed: bool,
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
    NextFrame,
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
}

impl<P: Platform, L: Recorder<Record>> Engine<P, L> {
    /// The engine for the backend sharing `shared`: the GPU reset, which the
    /// kernel holds it in until its driver asks, and checked a V3D 4.2 of one
    /// core. Its clock works from the reset, whose bridges answer only with it
    /// running.
    ///
    /// # Errors
    ///
    /// The step that refused: the reset's refusal, or
    /// [`DriverError::Unsupported`] for another GPU.
    pub(crate) fn open(shared: Arc<Shared<P>>, mut log: L) -> Result<Self, OpenRefused> {
        if let Err(reason) = shared.platform.pace(true) {
            log.record(Record::ClockRefused { reason });
        }
        let mut windows = shared.platform.reset(None).map_err(|refused| OpenRefused {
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
        settle(&mut windows).map_err(OpenRefused::at("gpu: its interrupts would not settle"))?;
        let since = shared.platform.now_ns();
        Ok(Self {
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
        })
    }

    /// Do what can be done now: take the GPU's answer, let a lost context's
    /// job go, end the domains of contexts gone, start the next job, and let
    /// the clock of a GPU long idle rest.
    pub fn step(&mut self) {
        match self.answer() {
            After::Wait => {}
            After::NextFrame => self.next_frame(),
            After::Fail(failure) => self.fail(failure),
        }
        self.drop_lost();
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

    /// Reset the GPU for `why`, answering whether it came back. A job it runs
    /// is doomed: answered, it is held while a refusal leaves the GPU as it
    /// was. Once reset the GPU runs nothing, so a doomed job goes and no
    /// domain is current however its windows then fare.
    fn reset(&mut self, why: ResetCause) -> bool {
        let down = Gpu::Down {
            why,
            kept: None,
            doomed: None,
        };
        let (windows, mut doomed) = match core::mem::replace(&mut self.gpu, down) {
            Gpu::Up { windows, running } => (Some(windows), running.map(|running| running.job)),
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

    /// Take the GPU's answer to the frame in flight. One raised while none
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
            served & (regs::INT_FLDONE | regs::INT_FRDONE),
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
                After::NextFrame
            }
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
                upkeep,
            }) = self.shared.work.lock().retiring.pop()
            else {
                return;
            };
            if self.current == Some(id) {
                self.leave_current();
            }
            drop(arena);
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
        });
        self.next_frame();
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

    /// Write the TMU's combined writes and the L2T's dirty lines back, each
    /// waited for within its budget, or answer why the GPU must be reset
    /// instead.
    fn clean(&mut self) -> Result<(), ResetCause> {
        let platform = &self.shared.platform;
        let windows = match &mut self.gpu {
            Gpu::Up { windows, .. } => windows,
            Gpu::Down { why, .. } => return Err(*why),
        };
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

    /// Start the running job's next frame, or answer the job once it has
    /// none left.
    fn next_frame(&mut self) {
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

    /// Write the running job's next frame's lists and start its binning,
    /// answering whether it had one. Between frames the GPU runs nothing, so
    /// a job the watchdog lost goes with no reset.
    fn kick_next(&mut self) -> Result<bool, Failure> {
        let Gpu::Up {
            windows,
            running: Some(running),
        } = &mut self.gpu
        else {
            return Ok(false);
        };
        if running.job.context().lost.load(Ordering::Acquire) {
            return Err(Failure::Lost(Loss::Overran));
        }
        let lost = Failure::Lost(Loss::Fault);
        let own = running.job.context().own().ok_or(lost)?;
        let arena = own.arena.address();
        let Some(frame) =
            next(&running.job, &mut running.cursor, &own.arena).map_err(Failure::Lost)?
        else {
            return Ok(false);
        };
        let lists = write_lists(&frame, arena, &mut self.lists).map_err(|_| lost)?;
        let written = self.lists.get(..lists.len).ok_or(lost)?;
        own.arena
            .write(LISTS_OFFSET as usize, written)
            .map_err(|_| lost)?;
        running.lists = lists;
        running.phase = Phase::Binning;
        running.overflowed = false;
        // The lists, and what an update staged, reach memory before the GPU
        // is told to read them.
        dma_wmb();
        kick_binning(windows, arena, lists).map_err(|_| Failure::Reset(ResetCause::Fault))?;
        Ok(true)
    }
}

/// Set the GPU's invariant state after a reset: every L2T flush whole, the
/// interrupts it serves alone open, none pending.
fn settle<W: Windows>(windows: &mut W) -> Result<(), DriverError> {
    windows.write(regs::CTL_L2TFLSTA, 0)?;
    windows.write(regs::CTL_L2TFLEND, u32::MAX)?;
    windows.write(regs::CTL_INT_MSK_SET, regs::INT_ALL & !regs::INT_SERVED)?;
    windows.write(regs::CTL_INT_MSK_CLR, regs::INT_SERVED)?;
    windows.write(regs::CTL_INT_CLR, regs::INT_ALL)?;
    // The MMU's are the kernel's, and the TFU runs nothing yet.
    windows.write(regs::HUB_INT_MSK_SET, regs::HUB_INT_ALL)?;
    windows.write(regs::HUB_INT_CLR, regs::HUB_INT_ALL)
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

/// Start binning `lists`' frame, its tile memory in the arena at `arena`.
pub(crate) fn kick_binning<W: Windows>(
    windows: &mut W,
    arena: u32,
    lists: Lists,
) -> Result<(), DriverError> {
    let at = |offset| arena_address(arena, offset).map_err(|_| DriverError::OutOfRange);
    invalidate(windows)?;
    // No overflow pool a previous frame was given.
    windows.write(regs::PTB_BPOS, 0)?;
    windows.write(regs::CLE_CT0QMA, at(TILE_ALLOC_OFFSET)?)?;
    windows.write(regs::CLE_CT0QMS, TILE_ALLOC_BYTES)?;
    windows.write(regs::CLE_CT0QTS, at(TILE_STATE_OFFSET)? | regs::QTS_ENABLE)?;
    windows.write(regs::CLE_CT0QBA, lists.bin.0)?;
    windows.write(regs::CLE_CT0QEA, lists.bin.1)
}

/// What a command's piece at a cursor moves: its bytes, where they land, and
/// what lands.
struct Piece {
    len: u64,
    dst: u32,
    source: Source,
}

/// The next frame of `job` from `cursor`, which it moves past the frame, an
/// update's bytes staged into `arena` as its first frame is made; `None` once
/// every command is done.
fn next<P: Platform>(
    job: &Job<V3d<P>>,
    cursor: &mut Cursor,
    arena: &P::Carve,
) -> Result<Option<TransferFrame>, Loss> {
    let commands = job.commands();
    loop {
        let Some(command) = commands.get(cursor.command) else {
            return Ok(None);
        };
        let piece = match command {
            JobCommand::Copy { src, dst, spans } => match spans.get(cursor.span) {
                Some(span) => Some(Piece {
                    len: span.len,
                    dst: device(&dst.carve, span.dst)?,
                    source: Source::Texels(device(&src.carve, span.src)?),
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
                dst: device(&dst.carve, offset)?,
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
                    dst: device(&dst.carve, offset)?,
                    source: Source::Texels(staged),
                })
            }
            JobCommand::Fill { .. } | JobCommand::Update { .. } => None,
            // The device states no work but transfers.
            _ => return Err(Loss::Fault),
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
            *cursor = Cursor {
                span: cursor.span + 1,
                done: 0,
                ..*cursor
            };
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
        return Ok(Some(frame));
    }
}

/// The device address `offset` into `carve`.
fn device<C: Carve>(carve: &C, offset: u64) -> Result<u32, Loss> {
    u32::try_from(offset)
        .ok()
        .and_then(|offset| carve.address().checked_add(offset))
        .ok_or(Loss::Fault)
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;
