//! Preparing the desktop's wallpaper off the session's event loop
//! (`plans/FIX-DESKTOP.md` DESK-4).
//!
//! Painting the backdrop means reading a user-chosen image file — up to
//! `tairix_wallpaper::MAX_WALLPAPER_BYTES` of untrusted bytes — and decoding and
//! fitting it in a capability-empty sandbox worker. Run on the session's own
//! task that is a visible stall at login and again on every settings change: a
//! file read from a slow disk, then a round trip through another process.
//!
//! [`WallpaperDesk`] is the arrangement's whole policy, and it holds no lock, no
//! thread, and no syscall: what the desktop wants painted, what has come back,
//! and the staleness rule that discards a picture prepared for a screen or a
//! choice the desktop has since moved on from. The `Run` binary wraps it in the
//! runtime's futex mutex and parks a worker on a condition variable over it.
//!
//! # Their own sandbox workers, deliberately
//!
//! The icon rasteriser's sandbox worker stays where it is, driven from the
//! session's own task through the handle it has always used. Each wallpaper
//! preparer thread owns another, created inside the thread, so no sandbox
//! handle ever has to cross a thread boundary and the icon path is not changed
//! by any of this. A sandbox is spawned only when its preparer first has work,
//! so an idle preparer costs a parked thread, not a process.
//!
//! # The choosers' previews share the same preparers
//!
//! The Settings application browses the shipped pictures through the desktop
//! rather than reading them itself — the wallpapers, and each screensaver's
//! preview — so a chooser's picture is prepared here too: the same read and
//! the same sandboxed decode. The desktop runs a preparer per CPU, and its
//! renders share a memory budget, so as many run at once as fit it — one alone
//! while memory is short; a client may have no more pending than it has
//! preparers across all its windows, which bounds how much decoding any one
//! application can set going, and the backdrop is always handed out first: the
//! picture the user is actually looking at never waits behind a thumbnail. A request is admitted before its
//! region is mapped, and the preparer draws straight into that region, so a
//! refusal costs no mapping and the serve loop copies no pixels.
//!
//! What a closed window still has waiting is withdrawn with it and the regions
//! it granted are let go. A render a preparer has already taken for it is
//! refused its memory, never queued again, and answers into nothing, freeing
//! its slot, so closing and reopening windows can neither queue decodes ahead
//! of another window's nor pin regions in the desktop: a closed window costs at
//! most the renders already under way.
//!
//! # A wallpaper is never load-bearing
//!
//! Every refusal — an unreadable file, one larger than any wallpaper, a
//! malformed image, a crashed worker, a reply that does not fill the screen —
//! answers "no surface", and the desktop paints its backdrop colour. The reason
//! travels *with* the answer rather than being written where it was noticed:
//! `stderr` is one descriptor and a formatted line reaches it in several writes,
//! so two threads stating something at once would interleave into an unreadable
//! diagnosis. The session states it, once, on its own thread. The desktop never
//! fails over a picture.

use alloc::boxed::Box;
use alloc::collections::{TryReserveError, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::window_ipc::{PreviewOutcome, PreviewSubject};
use tairix_abi::{Errno, ProcId};
use tairix_geometry::Rect;
use tairix_raster::Surface;
use tairix_reclaim::PressureBand;
use tairix_wallpaper::{
    DesktopSettings, SlideSource, WallpaperChoice, WallpaperFit, WallpaperPath,
};
use tairix_window::PreviewSize;

/// Everything a prepared wallpaper depends on: the chosen file, how it is
/// placed, and the screen it was placed on.
///
/// Preparing one reads a file and runs a sandboxed decode, so it happens only
/// when one of these really changed — never on a frame path. Comparing the whole
/// value is what makes that decision exact, and what lets a picture prepared for
/// a screen size the session has since left be discarded rather than stretched.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WallpaperSource {
    /// The user's choice: a colour-only backdrop, or an image file.
    pub choice: WallpaperChoice,
    /// How the image is placed on the screen.
    pub fit: WallpaperFit,
    /// Screen width in physical pixels.
    pub width: u32,
    /// Screen height in physical pixels.
    pub height: u32,
}

impl WallpaperSource {
    /// The most bytes preparing this source holds beside its render: the surface it is
    /// drawn into, and the [layer](Paper::new) laid over it.
    #[must_use]
    pub fn surface_bytes(&self) -> u64 {
        2 * u64::from(self.width) * u64::from(self.height) * 4
    }

    /// What `settings` ask for on a `screen`-sized display.
    ///
    /// The one place the desktop's settings and its output become a wallpaper
    /// request, so the comparison that decides whether to prepare and the
    /// request that is prepared cannot disagree.
    #[must_use]
    pub fn wanted(settings: &DesktopSettings, screen: Rect) -> Self {
        Self {
            choice: settings.wallpaper.clone(),
            fit: settings.fit,
            width: screen.width,
            height: screen.height,
        }
    }

    /// What a desktop drawn by `settings` on an `output`-sized display will want, for
    /// a preparer to begin on before there is such a desktop.
    #[must_use]
    pub fn foreseen(settings: &DesktopSettings, output: (u32, u32)) -> Self {
        let (width, height) = settings.resolution.on(output);
        Self::wanted(settings, Rect::new(0, 0, width, height))
    }

    /// The image file this source names, or `None` for a colour-only backdrop
    /// that needs no preparation at all.
    #[must_use]
    pub fn image_path(&self) -> Option<&str> {
        match &self.choice {
            WallpaperChoice::None => None,
            WallpaperChoice::Image(path) => Some(path.as_str()),
        }
    }
}

/// A wallpaper fitted to the screen it was prepared for.
#[derive(Debug)]
pub struct Paper {
    picture: Surface,
    /// The desktop's layer as the picture leaves it, for the icons to be drawn on:
    /// the picture again, where nothing beneath it shows.
    layer: Option<Surface>,
}

impl Paper {
    /// `picture`, the screen's size, with the desktop's layer laid over it.
    ///
    /// Laying a layer takes longer the larger the screen, and a frame of a fade has no
    /// room for it, so it is done where the picture is prepared. One that lets the
    /// backdrop's colour through, or that the heap has no room to lay, leaves the layer
    /// to the desktop.
    #[must_use]
    pub fn new(picture: Surface) -> Self {
        let pixels = picture.pixels();
        let hides_all = tairix_raster::leading_opaque(pixels) == pixels.len();
        let layer = hides_all.then(|| picture.try_clone()).flatten();
        Self { picture, layer }
    }

    /// The picture, and the layer laid over it where there is one.
    #[must_use]
    pub fn into_parts(self) -> (Surface, Option<Surface>) {
        (self.picture, self.layer)
    }
}

/// One chooser preview the desktop has been asked to render: which picture,
/// at what size, for which window of which client.
///
/// The picture is named by a closed [`PreviewSubject`] rather than by a path,
/// because the asking application named it that way: it browses a store it
/// cannot read, so it can only point at what the desktop offers.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PreviewRequest {
    /// The asking window, which the conclusion is delivered to.
    pub window_id: u64,
    /// The client the kernel attests owns the window: what a render's share
    /// of the preparers is counted against, however many windows it opens.
    pub client: ProcId,
    /// The picture, and the size to render it at.
    pub size: PreviewSize,
}

impl PreviewRequest {
    /// How many bytes the rendered straight-alpha RGBA8 picture is, or `None`
    /// when that does not fit this target's address width.
    #[must_use]
    pub fn pixel_bytes(&self) -> Option<usize> {
        usize::from(self.size.width)
            .checked_mul(usize::from(self.size.height))?
            .checked_mul(4)
    }

    /// The bytes of `target` its picture is drawn into: exactly its pixels,
    /// or `None` where the region holds fewer.
    pub fn canvas<'a>(&self, target: &'a mut dyn PreviewTarget) -> Option<&'a mut [u8]> {
        target.bytes_mut().get_mut(..self.pixel_bytes()?)
    }
}

/// Where a rendered preview's pixels go: the asking client's own region,
/// mapped for the one render and let go with it.
pub trait PreviewTarget: Send {
    /// The region's bytes.
    fn bytes_mut(&mut self) -> &mut [u8];
}

/// A preview the worker has taken: the request, the file to read for it —
/// resolved against what the desktop holds before it left the serve loop —
/// with the most bytes that kind of picture may be, and where it is drawn.
pub struct PreviewJob {
    /// What was asked for.
    pub request: PreviewRequest,
    /// The absolute path of the shipped picture to read.
    pub path: String,
    /// The largest file this picture's kind may be.
    pub bound: usize,
    /// The client's region the preparer draws the picture into, so no copy
    /// of it is made on the serve loop.
    pub target: Box<dyn PreviewTarget>,
}

impl core::fmt::Debug for PreviewJob {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PreviewJob")
            .field("request", &self.request)
            .field("path", &self.path)
            .field("bound", &self.bound)
            .finish_non_exhaustive()
    }
}

/// A concluded preview: the request it answers, and how it concluded.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PreviewDone {
    /// What was asked for.
    pub request: PreviewRequest,
    /// Whether the picture was drawn, and if not, whether asking again could
    /// help.
    pub outcome: PreviewOutcome,
}

/// Conclude `job` as `outcome`, letting its region go before the conclusion is
/// told, so the client's own mapping is the only one left once it is.
#[must_use]
pub fn land_preview(job: PreviewJob, outcome: PreviewOutcome) -> PreviewDone {
    drop(job.target);
    PreviewDone {
        request: job.request,
        outcome,
    }
}

/// What previews render within: the bytes renders may hold together, what a
/// render holds before its worker has planned it, the preparers there are to
/// run them, and whether one may run whatever it costs.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PreviewBudget {
    bytes: u64,
    preparation: u64,
    preparers: usize,
    lone: bool,
}

impl PreviewBudget {
    /// One render at a time and nothing beside it: a desk's budget until it is
    /// told the machine.
    pub const SERIAL: Self = Self {
        bytes: 0,
        preparation: u64::MAX,
        preparers: 1,
        lone: true,
    };

    /// The budget `preparers` threads render within on a machine of `total`
    /// bytes in `band`, a render holding `preparation` until it is planned.
    ///
    /// While memory is plentiful, renders share the machine's speculative
    /// budget; while it is not, one runs with nothing beside it; and while it
    /// is critical none starts, since no speculative work runs then.
    #[must_use]
    pub fn of_machine(total: u64, band: PressureBand, preparers: usize, preparation: u64) -> Self {
        Self {
            bytes: if band == PressureBand::Normal {
                tairix_reclaim::speculative_budget(total)
            } else {
                0
            },
            preparation,
            preparers: preparers.max(1),
            lone: band != PressureBand::Critical,
        }
    }

    /// Whether a render reserving `cost` — needing the machine to itself when
    /// `alone` — may start beside `running` renders reserving `reserved`.
    const fn admits(self, running: usize, reserved: u64, cost: u64, alone: bool) -> bool {
        if running >= self.preparers {
            return false;
        }
        if running == 0 {
            return self.lone || cost <= self.bytes;
        }
        !alone && reserved.saturating_add(cost) <= self.bytes
    }

    /// Whether no unplanned render fits the budget at all, so renders only
    /// ever run one at a time.
    const fn lean(self) -> bool {
        self.bytes < self.preparation
    }
}

/// What the desk decides for a preview its worker has planned.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Acquisition {
    /// It holds what it planned and goes on.
    Granted,
    /// It does not fit beside the renders under way: it is queued again,
    /// first, at that cost ([`WallpaperDesk::requeue_preview`]).
    Wait,
    /// It cannot run now — memory is critical, the desk is stopping, or its
    /// window has closed — and concludes unavailable.
    Unavailable,
}

/// A preview accepted and waiting for a preparer.
struct Queued {
    job: PreviewJob,
    /// Its last render ran out of memory beside others, so it runs next with
    /// the machine to itself.
    alone: bool,
    /// What its worker planned when it last started, which it holds when it
    /// starts again.
    cost: Option<u64>,
}

/// A preview a preparer has taken and not yet answered.
struct Rendering {
    request: PreviewRequest,
    /// The bytes it holds against the budget: its preparation until its
    /// worker planned it, then what that plan said.
    reserved: u64,
    /// Nothing starts beside it: it is retrying with the machine to itself,
    /// or its plan was granted past the budget.
    alone: bool,
    /// Its window has closed: it runs no further than it has, and its answer
    /// is dropped.
    forgotten: bool,
}

/// How a preparer's render of a preview ended.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PreviewRun {
    /// It concluded.
    Concluded(PreviewOutcome),
    /// Its plan, of the carried bytes, did not fit beside the renders under
    /// way: it waits in the queue for room.
    Deferred(u64),
    /// The desk withheld the memory its plan needs ([`Acquisition::Unavailable`]):
    /// memory is critical, the desk is stopping, or its window has closed.
    Withheld,
}

/// Which saver wanted a slide, and which of the slides it was offered: what
/// the prepared picture is handed back with.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SlideWant {
    /// The saver's instance.
    pub saver: u64,
    /// The slide's place among those it was offered.
    pub index: u16,
}

/// A slideshow picture a preparer has taken and not yet answered.
struct Slide {
    want: SlideWant,
    source: WallpaperSource,
    /// The bytes it holds against the budget.
    reserved: u64,
    /// The screensaver went down while it was prepared: its answer is
    /// dropped, but it holds its share until the preparer is done with it.
    abandoned: bool,
}

/// One unit of work a wallpaper preparer takes.
pub enum WallpaperJob {
    /// The desktop's own backdrop, which is always taken first.
    Backdrop(WallpaperSource),
    /// One picture of the screensaver's slideshow.
    Slide(WallpaperSource),
    /// One gallery tile for a browsing application.
    Preview(PreviewJob),
}

/// What the desk has for a wallpaper request right now.
pub enum Prepared {
    /// The preparation finished.
    Ready {
        /// The wallpaper to paint the desktop layer over, or `None` for "paint the
        /// backdrop colour" — the answer both for a colour-only choice and for
        /// every refusal, since a wallpaper is never load-bearing.
        paper: Option<Paper>,
        /// Why there is no wallpaper, for the session to state once on its own
        /// thread. `None` when nothing went wrong.
        refusal: Option<String>,
    },
    /// The preparation is under way somewhere else. The desktop keeps whatever
    /// it is painting until the answer arrives.
    Pending,
}

impl From<Result<Paper, String>> for Prepared {
    fn from(outcome: Result<Paper, String>) -> Self {
        match outcome {
            Ok(paper) => Self::Ready {
                paper: Some(paper),
                refusal: None,
            },
            Err(refusal) => Self::Ready {
                paper: None,
                refusal: Some(refusal),
            },
        }
    }
}

/// The wallpaper arrangement's policy: what is wanted, what has been prepared,
/// and whether a preparer is already working on it.
///
/// Deliberately free of locks, threads, and syscalls, so every rule below is a
/// host test rather than an argument.
pub struct WallpaperDesk {
    /// What the desktop wants painted, cleared when its answer is stored.
    wanted: Option<WallpaperSource>,
    /// What a preparer has taken of [`WallpaperDesk::wanted`] and not yet
    /// answered, so the same picture is never prepared twice at once and an
    /// eject knows what is being read.
    preparing: Option<WallpaperSource>,
    /// The prepared wallpaper (or the reason there is none), kept until the
    /// desktop asks for that same source.
    done: Option<(WallpaperSource, Result<Paper, String>)>,
    /// The bytes the backdrop in preparation holds against the budget.
    preparing_reserved: u64,
    /// Previews accepted and not yet taken by a preparer, oldest first.
    previews: VecDeque<Queued>,
    /// Previews a preparer has taken and not yet answered.
    rendering: Vec<Rendering>,
    /// Concluded previews waiting for the serve loop, oldest first.
    rendered: VecDeque<PreviewDone>,
    /// What renders run within.
    budget: PreviewBudget,
    /// The slideshow picture asked for and not yet taken by a preparer.
    wanted_slide: Option<(SlideWant, WallpaperSource)>,
    /// The slideshow picture a preparer has taken and not yet answered.
    preparing_slide: Option<Slide>,
    /// The prepared slideshow picture waiting for the serve loop.
    slide_done: Option<(SlideWant, Result<Surface, String>)>,
    /// The places each volume whose eject is under way is shown at, by its
    /// hold: no backdrop or slide is read from within one until the eject is
    /// made. Previews read shipped pictures alone, which no eject takes.
    held: Vec<(u64, Vec<Vec<String>>)>,
    /// The hold the next eject is given.
    next_hold: u64,
    /// Set once the embedder is tearing down, so a parked preparer leaves.
    stopping: bool,
}

impl Default for WallpaperDesk {
    fn default() -> Self {
        Self::new()
    }
}

impl WallpaperDesk {
    /// A desk with nothing wanted and nothing prepared, rendering one preview
    /// at a time until told the machine it renders on.
    #[must_use]
    pub fn new() -> Self {
        Self {
            wanted: None,
            preparing: None,
            preparing_reserved: 0,
            done: None,
            previews: VecDeque::new(),
            rendering: Vec::new(),
            rendered: VecDeque::new(),
            budget: PreviewBudget::SERIAL,
            wanted_slide: None,
            preparing_slide: None,
            slide_done: None,
            held: Vec::new(),
            next_hold: 0,
            stopping: false,
        }
    }

    /// Render within `budget` from now on, answering whether parked preparers
    /// must be woken: for a preview the new budget lets start, or to let their
    /// workers go now that renders run one at a time.
    ///
    /// Tightening it recalls nothing: renders already taken finish, and no
    /// more start until what they hold fits the new budget.
    pub fn set_budget(&mut self, budget: PreviewBudget) -> bool {
        let became_lean = budget.lean() && !self.budget.lean();
        self.budget = budget;
        became_lean || self.has_preview_work()
    }

    /// Whether renders run only one at a time, so a preparer with nothing to
    /// do lets its worker go rather than hold a whole process idle.
    #[must_use]
    pub const fn lean(&self) -> bool {
        self.budget.lean()
    }

    /// How many renders of any kind are under way.
    fn running(&self) -> usize {
        self.rendering.len()
            + usize::from(self.preparing.is_some())
            + usize::from(self.preparing_slide.is_some())
    }

    /// The bytes every render under way holds against the budget.
    fn reserved(&self) -> u64 {
        let slide = self
            .preparing_slide
            .as_ref()
            .map_or(0, |slide| slide.reserved);
        self.rendering.iter().map(|render| render.reserved).fold(
            self.preparing_reserved.saturating_add(slide),
            u64::saturating_add,
        )
    }

    /// Answer the desktop's request for `source`, recording it if this desk does
    /// not already hold the answer.
    ///
    /// [`Prepared::Ready`] once — the desktop installs the wallpaper, so a later
    /// ask for the same source means it genuinely wants it prepared again. One
    /// prepared for a *different* source is dropped as stale rather than
    /// stretched onto the wrong screen.
    ///
    /// A colour-only choice needs nothing prepared and is answered at once, so
    /// the common case never reaches a worker at all.
    pub fn take(&mut self, source: &WallpaperSource) -> Prepared {
        if source.image_path().is_none() {
            self.wanted = None;
            self.done = None;
            return Prepared::Ready {
                paper: None,
                refusal: None,
            };
        }
        match self.done.take() {
            Some((prepared, outcome)) if prepared == *source => return outcome.into(),
            Some(_) | None => {}
        }
        if self.wanted.as_ref() != Some(source) {
            self.wanted = Some(source.clone());
        }
        Prepared::Pending
    }

    /// Whether a wallpaper is wanted that no preparer has taken.
    #[must_use]
    pub fn has_work(&self) -> bool {
        !self.stopping
            && (self.has_backdrop_work() || self.has_slide_work() || self.has_preview_work())
    }

    /// Whether the backdrop is wanted, no preparer has taken it, and no eject
    /// holds it back.
    fn has_backdrop_work(&self) -> bool {
        self.preparing.is_none()
            && self
                .wanted
                .as_ref()
                .is_some_and(|source| !self.is_held(source))
    }

    /// Whether a slideshow picture is wanted, no preparer has taken it, and no
    /// eject holds it back.
    fn has_slide_work(&self) -> bool {
        self.preparing_slide.is_none()
            && self
                .wanted_slide
                .as_ref()
                .is_some_and(|(_, source)| !self.is_held(source))
    }

    /// Whether `source` is read from within a volume an eject holds.
    fn is_held(&self, source: &WallpaperSource) -> bool {
        source.image_path().is_some_and(|path| {
            self.held
                .iter()
                .any(|(_, roots)| tairix_browse::mount::path_within(roots, path))
        })
    }

    /// Whether the oldest waiting preview may start now. Nothing starts beside
    /// a render retrying with the machine to itself.
    fn has_preview_work(&self) -> bool {
        !self.rendering.iter().any(|render| render.alone)
            && self.previews.front().is_some_and(|queued| {
                self.budget.admits(
                    self.running(),
                    self.reserved(),
                    queued.cost.unwrap_or(self.budget.preparation),
                    queued.alone,
                )
            })
    }

    /// Take the next thing to prepare, or `None` when there is nothing to
    /// do.
    ///
    /// The desktop's own backdrop is always taken first: it is the picture
    /// the user is looking at, and a gallery of thumbnails must never make
    /// it wait.
    pub fn next_job(&mut self) -> Option<WallpaperJob> {
        if self.stopping {
            return None;
        }
        // The desktop's own pictures start whatever the budget says, but hold
        // their share of it, so no preview starts beside them unless it fits.
        if self.has_backdrop_work() {
            let source = self.wanted.clone()?;
            self.preparing = Some(source.clone());
            self.preparing_reserved = self
                .budget
                .preparation
                .saturating_add(source.surface_bytes());
            return Some(WallpaperJob::Backdrop(source));
        }
        if self.has_slide_work() {
            let (want, source) = self.wanted_slide.take()?;
            self.preparing_slide = Some(Slide {
                want,
                source: source.clone(),
                reserved: self
                    .budget
                    .preparation
                    .saturating_add(source.surface_bytes()),
                abandoned: false,
            });
            return Some(WallpaperJob::Slide(source));
        }
        if !self.has_preview_work() {
            return None;
        }
        let Queued { job, alone, cost } = self.previews.pop_front()?;
        self.rendering.push(Rendering {
            request: job.request,
            reserved: cost.unwrap_or(self.budget.preparation),
            alone,
            forgotten: false,
        });
        Some(WallpaperJob::Preview(job))
    }

    /// The worker rendering `request` planned it to hold `planned` bytes.
    ///
    /// It holds that if it fits beside the renders under way, or if nothing
    /// else is under way — then running with nothing beside it, so one render
    /// always makes progress. Otherwise it waits for room, unless memory is
    /// critical. One whose window has closed is refused.
    pub fn acquire_preview(&mut self, request: &PreviewRequest, planned: u64) -> Acquisition {
        let running = self.running();
        let reserved = self.reserved();
        let budget = self.budget;
        let stopping = self.stopping;
        let Some(render) = self
            .rendering
            .iter_mut()
            .find(|render| render.request == *request)
        else {
            return Acquisition::Unavailable;
        };
        let others = reserved.saturating_sub(render.reserved);
        if stopping || render.forgotten {
            return Acquisition::Unavailable;
        }
        if others.saturating_add(planned) <= budget.bytes {
            render.reserved = planned;
            return Acquisition::Granted;
        }
        if !budget.lone {
            return Acquisition::Unavailable;
        }
        if running > 1 {
            return Acquisition::Wait;
        }
        render.reserved = planned;
        render.alone = true;
        Acquisition::Granted
    }

    /// Queue `job` again, first, to start once the `planned` bytes its worker
    /// asked for fit ([`Acquisition::Wait`]). Answers `job` back when it
    /// cannot be queued, to be concluded unavailable.
    pub fn requeue_preview(&mut self, job: PreviewJob, planned: u64) -> Option<PreviewJob> {
        self.requeue_first(job, planned, false)
    }

    /// The backdrop's preparation planned to hold `planned` bytes, its surface
    /// included, which it holds whatever the budget says, answering whether a
    /// waiting preview may now start beside it.
    pub fn plan_backdrop(&mut self, planned: u64) -> bool {
        if self.preparing.is_some() {
            self.preparing_reserved = planned;
        }
        self.has_preview_work()
    }

    /// The preparation of slide `source` planned to hold `planned` bytes, its
    /// surface included, which it holds whatever the budget says, answering
    /// whether a waiting preview may now start beside it.
    pub fn plan_slide(&mut self, source: &WallpaperSource, planned: u64) -> bool {
        if let Some(slide) = self
            .preparing_slide
            .as_mut()
            .filter(|slide| slide.source == *source)
        {
            slide.reserved = planned;
        }
        self.has_preview_work()
    }

    /// Take `job`'s render off the list under way and queue it first again,
    /// to start holding `cost`, with nothing beside it when `alone`. Answers
    /// `job` back when the desk is not rendering it, its window has closed,
    /// the desk is stopping, or it cannot be queued.
    fn requeue_first(&mut self, job: PreviewJob, cost: u64, alone: bool) -> Option<PreviewJob> {
        let Some(at) = self
            .rendering
            .iter()
            .position(|render| render.request == job.request && !render.forgotten)
        else {
            return Some(job);
        };
        if self.stopping || self.previews.try_reserve(1).is_err() {
            return Some(job);
        }
        self.rendering.swap_remove(at);
        self.previews.push_front(Queued {
            job,
            alone,
            cost: Some(cost),
        });
        None
    }

    /// The render of `job` ran out of memory. Beside other renders, that is
    /// the company it kept rather than the picture, so it is queued first to
    /// run again with the machine to itself, and `None` is answered. Alone,
    /// or alone already, memory is genuinely short: `job` is answered back to
    /// be concluded as unavailable.
    pub fn retry_preview(&mut self, job: PreviewJob) -> Option<PreviewJob> {
        let Some(render) = self
            .rendering
            .iter()
            .find(|render| render.request == job.request)
        else {
            return Some(job);
        };
        if render.alone || self.running() <= 1 {
            return Some(job);
        }
        let cost = render.reserved;
        self.requeue_first(job, cost, true)
    }

    /// Whether a preview of `request` would be accepted now: asked before its
    /// region is mapped, so a refusal costs the serve loop no mapping.
    ///
    /// A client may have no more pending — accepted and not yet handed over,
    /// across all its windows — than render at once, so no client can hold
    /// another's picture back by more than those: the bound that also caps
    /// how much sandboxed decoding one application can set going.
    ///
    /// # Errors
    ///
    /// * [`Errno::AlreadyExists`] — the window already has this picture
    ///   pending at this size.
    /// * [`Errno::LimitExceeded`] — the client already has as many previews
    ///   pending as render at once; it asks again once one is answered.
    /// * [`Errno::Busy`] — the desk is stopping.
    pub fn admits(&self, request: &PreviewRequest) -> Result<(), Errno> {
        if self.stopping {
            return Err(Errno::Busy);
        }
        let queued = self.previews.iter().map(|queued| &queued.job.request);
        let taken = self.rendering.iter().map(|render| &render.request);
        let answered = self.rendered.iter().map(|done| &done.request);
        let mut pending = 0usize;
        for held in queued.chain(taken).chain(answered) {
            if held.client != request.client {
                continue;
            }
            if held == request {
                return Err(Errno::AlreadyExists);
            }
            pending += 1;
        }
        if pending >= self.budget.preparers {
            return Err(Errno::LimitExceeded);
        }
        Ok(())
    }

    /// Record a wanted preview behind those already waiting; they are
    /// rendered in the order they were accepted.
    ///
    /// # Errors
    ///
    /// [`admits`](Self::admits)'s refusals, and [`Errno::OutOfMemory`] when
    /// the queue cannot grow.
    pub fn want_preview(&mut self, job: PreviewJob) -> Result<(), Errno> {
        self.admits(&job.request)?;
        self.previews
            .try_reserve(1)
            .map_err(|_| Errno::OutOfMemory)?;
        self.previews.push_back(Queued {
            job,
            alone: false,
            cost: None,
        });
        Ok(())
    }

    /// Record the result of rendering a preview, answering whether the desk
    /// kept it (and so owes the serve loop a wake).
    ///
    /// An answer to a request the desk is not rendering is dropped, so a
    /// preparer answering twice cannot conclude a request nobody made, and so
    /// is one for a window that has closed, its slot freed.
    pub fn deliver_preview(&mut self, done: PreviewDone) -> bool {
        let Some(at) = self
            .rendering
            .iter()
            .position(|render| render.request == done.request)
        else {
            return false;
        };
        if self.rendering.swap_remove(at).forgotten {
            return false;
        }
        self.rendered.push_back(done);
        true
    }

    /// Where `job`'s render, ended as `run`, goes next: the outcome it
    /// concludes with and the job to land it with, or `None` where the desk
    /// queued it to run again.
    ///
    /// A render short of memory beside others runs again alone, one that did
    /// not fit beside them waits for room, and one the desk withheld memory
    /// from concludes unavailable at once.
    pub fn after_preview(
        &mut self,
        job: PreviewJob,
        run: PreviewRun,
    ) -> (PreviewOutcome, Option<PreviewJob>) {
        match run {
            PreviewRun::Concluded(PreviewOutcome::Unavailable) => {
                (PreviewOutcome::Unavailable, self.retry_preview(job))
            }
            PreviewRun::Concluded(outcome) => (outcome, Some(job)),
            PreviewRun::Deferred(planned) => (
                PreviewOutcome::Unavailable,
                self.requeue_preview(job, planned),
            ),
            PreviewRun::Withheld => (PreviewOutcome::Unavailable, Some(job)),
        }
    }

    /// Take the oldest rendered preview waiting to be handed over, if any.
    pub fn take_preview(&mut self) -> Option<PreviewDone> {
        self.rendered.pop_front()
    }

    /// `window_id` has closed: withdraw the previews it has waiting and those
    /// rendered for it but not yet handed over, answering the withdrawn jobs
    /// so the caller lets their regions go outside whatever guards the desk.
    ///
    /// Its renders a preparer has already taken are refused their memory,
    /// never queued again, and finish into nothing, freeing their slots.
    #[must_use]
    pub fn forget_window(&mut self, window_id: u64) -> Vec<PreviewJob> {
        let (withdrawn, kept): (Vec<_>, Vec<_>) = core::mem::take(&mut self.previews)
            .into_iter()
            .partition(|queued| queued.job.request.window_id == window_id);
        self.previews = kept.into();
        self.rendered
            .retain(|done| done.request.window_id != window_id);
        for render in &mut self.rendering {
            render.forgotten |= render.request.window_id == window_id;
        }
        withdrawn.into_iter().map(|queued| queued.job).collect()
    }

    /// Record a wanted slideshow picture, replacing one not yet taken:
    /// only the newest slide is worth showing. Answers whether it was taken:
    /// a desk with no preparer takes none.
    pub fn want_slide(&mut self, want: SlideWant, source: WallpaperSource) -> bool {
        if self.stopping {
            return false;
        }
        self.wanted_slide = Some((want, source));
        true
    }

    /// Record the result of preparing slide `source`, answering whether the
    /// desk kept it (and so owes the serve loop a wake).
    ///
    /// An answer for a slide no longer being prepared is dropped: the
    /// screensaver went down, or moved on to a newer picture.
    pub fn deliver_slide(
        &mut self,
        source: &WallpaperSource,
        outcome: Result<Surface, String>,
    ) -> bool {
        let Some(slide) = self
            .preparing_slide
            .take_if(|slide| slide.source == *source)
        else {
            return false;
        };
        if slide.abandoned {
            return false;
        }
        self.slide_done = Some((slide.want, outcome));
        true
    }

    /// Take the prepared slideshow picture, if one is waiting, with who
    /// wanted it.
    pub fn take_slide(&mut self) -> Option<(SlideWant, Result<Surface, String>)> {
        self.slide_done.take()
    }

    /// Forget every slide wanted, in preparation, or prepared: the
    /// screensaver has gone. One in preparation holds its share of the budget
    /// until its preparer is done, and its answer is dropped.
    pub fn forget_slides(&mut self) {
        self.wanted_slide = None;
        if let Some(slide) = self.preparing_slide.as_mut() {
            slide.abandoned = true;
        }
        self.slide_done = None;
    }

    /// Record the result of preparing `source`.
    ///
    /// Answers `false` — and keeps nothing — when the desktop has since asked
    /// for something else, so an abandoned preparation owes the session no wake
    /// and its pixels are dropped rather than painted.
    ///
    /// An accepted answer **clears the request it answers**. Leaving it standing
    /// made the desk workable again the instant it was answered, so a preparer
    /// handed itself the same picture forever — a decode loop, and this one
    /// reads and rasterises a whole screen's worth each time round.
    pub fn deliver(&mut self, source: WallpaperSource, outcome: Result<Paper, String>) -> bool {
        self.preparing = None;
        self.preparing_reserved = 0;
        if self.wanted.as_ref() != Some(&source) {
            return false;
        }
        self.wanted = None;
        self.done = Some((source, outcome));
        true
    }

    /// Hold back every backdrop and slide read from within `roots`, the
    /// places of a volume about to be ejected, until the hold answered is
    /// [`release`](Self::release)d. `None` where the heap has no room to note
    /// it.
    pub fn hold_within(&mut self, roots: &[&[String]]) -> Option<u64> {
        let mut owned = Vec::new();
        owned.try_reserve_exact(roots.len()).ok()?;
        for root in roots {
            let mut parts = Vec::new();
            parts.try_reserve_exact(root.len()).ok()?;
            for part in *root {
                parts.push(tairix_util::fallible::concatenated(&[part])?);
            }
            owned.push(parts);
        }
        self.held.try_reserve(1).ok()?;
        let hold = self.next_hold;
        self.next_hold = self.next_hold.wrapping_add(1);
        self.held.push((hold, owned));
        Some(hold)
    }

    /// Whether a backdrop or slide is being read from within `roots` now: what
    /// a hold of them waits out.
    #[must_use]
    pub fn reads_within(&self, roots: &[&[String]]) -> bool {
        let slide = self.preparing_slide.as_ref().map(|slide| &slide.source);
        self.preparing
            .iter()
            .chain(slide)
            .filter_map(WallpaperSource::image_path)
            .any(|path| tairix_browse::mount::path_within(roots, path))
    }

    /// Whether an eject holds a volume, so a preparer ending a read wakes it.
    #[must_use]
    pub fn holds(&self) -> bool {
        !self.held.is_empty()
    }

    /// End `hold`, answering whether a picture is now wanted that a preparer
    /// must be woken for.
    pub fn release(&mut self, hold: u64) -> bool {
        self.held.retain(|(held, _)| *held != hold);
        self.has_work()
    }

    /// Stop handing out work, so a parked preparer leaves its loop.
    pub fn stop(&mut self) {
        self.stopping = true;
    }

    /// Whether the embedder has asked preparers to leave.
    #[must_use]
    pub const fn stopping(&self) -> bool {
        self.stopping
    }
}

/// The desktop's shipped-picture service as the window channel reaches it:
/// the wallpaper catalog a browsing application may list, and the previews
/// it may ask for.
///
/// A seam because the two answers need the session's own filesystem reach,
/// its parser sandbox, and its shared-memory mapping — none of which the
/// host-testable bridge has — while the rules around them (who owns the
/// catalog, how many render at once, a closed window owes nothing) are policy
/// worth testing without any of it.
pub trait WallpaperService {
    /// The flat catalog of shipped wallpapers this desktop offers, in
    /// catalog order. Empty for a desktop whose store could not be listed.
    fn catalog(&self) -> &[tairix_window::WallpaperName];

    /// Render `request` into `region`, concluding to `window_id`.
    ///
    /// Accepting is all this does: the read and the decode happen off the
    /// compositing loop, and the conclusion is delivered later.
    ///
    /// # Errors
    ///
    /// * [`Errno::NotFound`] — no such catalog entry, or the region is not one
    ///   its client granted.
    /// * [`Errno::LengthOutOfRange`] — the region is too small for the size
    ///   asked for.
    /// * [`Errno::AlreadyExists`] — the window already has this picture
    ///   pending at this size.
    /// * [`Errno::LimitExceeded`] — the client already has as many previews
    ///   pending, across all its windows, as the desktop renders at once; it
    ///   asks again once one is answered.
    fn render(
        &mut self,
        window_id: u64,
        region: tairix_window::ClientRegion,
        request: PreviewSize,
    ) -> Result<(), Errno>;
}

/// The file a preview of `subject` is read from and the most bytes it may be,
/// resolved against the wallpaper `catalog` or the screensaver `savers`:
/// `None` for a position the desktop does not hold.
///
/// The one place a subject becomes a path, so the window channel can only
/// ever make the session read a picture it ships itself.
#[must_use]
pub fn preview_source(
    subject: PreviewSubject,
    catalog: &[tairix_window::WallpaperName],
    savers: &crate::saver::SaverCatalog,
) -> Option<(String, usize)> {
    match subject {
        PreviewSubject::Wallpaper(index) => catalog.get(usize::from(index)).map(|name| {
            (
                tairix_wallpaper::wallpaper_path(&name.category, &name.file),
                tairix_wallpaper::MAX_WALLPAPER_BYTES,
            )
        }),
        PreviewSubject::Screensaver(index) => savers
            .preview_path(index)
            .map(|path| (path, tairix_wallpaper::MAX_SCREENSAVER_PREVIEW_BYTES)),
    }
}

/// Record in `positions` the places of `catalog` the slides feed offers for
/// `source`, in the catalog's order and no more than a saver can number; a
/// category the catalog no longer holds offers every picture rather than
/// none.
///
/// # Errors
///
/// The heap's refusal to hold them; `positions` is then empty.
pub fn slide_positions(
    catalog: &[tairix_window::WallpaperName],
    source: &SlideSource,
    positions: &mut Vec<usize>,
) -> Result<(), TryReserveError> {
    positions.clear();
    let category = source.category().filter(|category| {
        catalog
            .iter()
            .any(|name| name.category == category.as_str())
    });
    let offered = |name: &tairix_window::WallpaperName| {
        category.is_none_or(|category| category.as_str() == name.category)
    };
    let count = catalog
        .iter()
        .filter(|name| offered(name))
        .count()
        .min(usize::from(u16::MAX));
    positions.try_reserve_exact(count)?;
    positions.extend(
        catalog
            .iter()
            .enumerate()
            .filter(|(_, name)| offered(name))
            .map(|(at, _)| at)
            .take(count),
    );
    Ok(())
}

/// The picture at `catalog` place `position`, fitted to fill a `screen`.
#[must_use]
pub fn slide_source(
    catalog: &[tairix_window::WallpaperName],
    position: usize,
    screen: Rect,
) -> Option<WallpaperSource> {
    let name = catalog.get(position)?;
    let path = tairix_wallpaper::wallpaper_path(&name.category, &name.file);
    Some(WallpaperSource {
        choice: WallpaperChoice::Image(WallpaperPath::new(&path).ok()?),
        fit: WallpaperFit::Fill,
        width: screen.width,
        height: screen.height,
    })
}

#[cfg(test)]
#[path = "wallpaper_tests.rs"]
mod tests;
