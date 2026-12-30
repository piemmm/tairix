//! The V3D served through `lib/gpu`: a context is a DMA context of its own,
//! its memory and pipelines carved into it, and its jobs run by the
//! [`Engine`](crate::engine::Engine), which alone drives the GPU.

use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};

use tairix_abi::driver::DmaAccess;
use tairix_abi::memory::PAGE_SIZE;
use tairix_abi::DriverError;
use tairix_collections::{SlotKey, SlotMap};
use tairix_gpu::{
    BufferViewDesc, ClientRegion, Clocks, Commands, Error, Hardware, ImageDesc, ImageViewDesc, Job,
    Keep, LayoutBinding, Loss, MemoryRequirements, PipelineStage, RenderStages, SamplerDesc,
    SetResource, Upkeep,
};
use tairix_rt::sync::Mutex;

use crate::image::{V3dBufferView, V3dImage, V3dSampler, V3dView};
use crate::info::MAX_ALLOCATION_BYTES;
use crate::kept::{Kept, Needs};
use crate::own::OwnPrograms;
use crate::pass::Pass;
use crate::pictures;
use crate::pipeline::{self, V3dCompute};
use crate::platform::{Carve, Client, Platform};
use crate::render::{self, V3dRender};
use crate::transfer::{arena_address, ARENA_BYTES, DISCARD_OFFSET};

/// What the GPU's one core states it holds.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Core {
    /// Its QPUs, each with a scratch slot of every pipeline for each thread it
    /// may run.
    pub qpus: u32,
    /// The bytes of the VPM its vertices' batches share.
    pub vpm_bytes: u32,
}

/// The V3D as `lib/gpu` drives it.
pub struct V3d<P: Platform> {
    pub(crate) shared: Arc<Shared<P>>,
    pub(crate) core: Core,
}

/// What the backend and the engine share.
pub(crate) struct Shared<P: Platform> {
    pub(crate) platform: P,
    pub(crate) work: Mutex<Work<P>>,
    /// The driver's own programs, which each context carves.
    pub(crate) programs: OwnPrograms,
}

/// The engine's work: jobs to run in order, what each context's memories and
/// pipelines let go, and contexts gone whose domains it ends.
pub(crate) struct Work<P: Platform> {
    pub(crate) jobs: VecDeque<Job<V3d<P>>>,
    /// Every live context's, by the number it goes by, and the number the last thing
    /// any let go took.
    let_go: SlotMap<SlotKey, LetGo<P>>,
    last: u64,
    /// Those of them with any, in the turn each has something given back in, and
    /// the contexts gone. Neither grows as one comes to it: room for every live
    /// one is had as it is made.
    turns: VecDeque<SlotKey>,
    pub(crate) retiring: VecDeque<Retiring<P>>,
}

/// What a context's memories and pipelines let go, oldest first, and how many still
/// hold anything. It never grows as one lets go: room for each is had as it is made.
struct LetGo<P: Platform> {
    released: VecDeque<Released<P>>,
    held: usize,
}

impl<P: Platform> LetGo<P> {
    /// Whether any of it was let go no later than what took the number `by`.
    fn any(&self, by: u64) -> bool {
        self.released
            .front()
            .is_some_and(|let_go| let_go.number <= by)
    }
}

/// A context gone, by its number, and what it held.
pub(crate) struct Retiring<P: Platform> {
    pub(crate) id: SlotKey,
    pub(crate) own: Own<P>,
}

impl<P: Platform> Work<P> {
    /// Room for a context more, by the number it is to go by.
    fn admit(&mut self) -> Result<SlotKey, Error> {
        // Beyond those already gone, as none may have been stepped.
        let live = self.let_go.len() + 1;
        let refused = |_| Error::OutOfMemory;
        self.turns.try_reserve(live).map_err(refused)?;
        self.retiring.try_reserve(live).map_err(refused)?;
        let none = LetGo {
            released: VecDeque::new(),
            held: 0,
        };
        self.let_go.try_insert(none).map_err(|_| Error::OutOfMemory)
    }

    /// The next of what the contexts `may` says may have it given back let go no later
    /// than what took the number `by`, each of them in turn.
    pub(crate) fn next_let_go(
        &mut self,
        by: u64,
        may: impl Fn(SlotKey) -> bool,
    ) -> Option<Released<P>> {
        let next = |&context: &SlotKey| may(context) && self.waits(context, by);
        let next = self.turns.iter().position(next)?;
        let context = self.turns.remove(next)?;
        let LetGo { released, .. } = self.let_go.get_mut(context)?;
        let next = released.pop_front();
        if !released.is_empty() {
            self.turns.push_back(context);
        }
        next
    }

    /// Whether anything `context` let go no later than what took the number `by` is
    /// yet to be given back.
    pub(crate) fn waits(&self, context: SlotKey, by: u64) -> bool {
        self.let_go
            .get(context)
            .is_some_and(|let_go| let_go.any(by))
    }

    /// The number the last thing let go took.
    pub(crate) const fn last_let_go(&self) -> u64 {
        self.last
    }

    /// How many contexts there are, those gone and not yet ended among them.
    pub(crate) fn contexts(&self) -> usize {
        self.let_go.len() + self.retiring.len()
    }
}

/// A context: a DMA context of its own, the arena in it its transfers' frames
/// lie in, and the driver's own programs.
pub struct V3dContext<P: Platform> {
    pub(crate) id: SlotKey,
    own: Option<Own<P>>,
    pub(crate) lost: AtomicBool,
    shared: Weak<Shared<P>>,
}

impl<P: Platform> Own<P> {
    /// `len` zeroed bytes carved into its domain, as [`Platform::carve`] does. Where
    /// the kernel has none for them, what it keeps and can do without goes.
    pub(crate) fn carve(
        &self,
        platform: &P,
        len: usize,
        access: DmaAccess,
    ) -> Result<P::Carve, Error> {
        self.asked(
            platform,
            platform.carve(&self.domain, len, access).map_err(error),
        )
    }

    /// `answer`, what the kernel said to memory asked for in the context: refused
    /// for want of room, what the context keeps and can do without is given back
    /// for the next.
    fn asked<T>(&self, platform: &P, answer: Result<T, Error>) -> Result<T, Error> {
        if matches!(answer, Err(Error::OutOfMemory)) {
            self.kept.refuse();
            platform.nudge();
        }
        answer
    }
}

/// What a live context holds, and what pays for it: every carve goes before
/// its domain is ended, and what pays for the domain once it is.
pub(crate) struct Own<P: Platform> {
    pub(crate) domain: P::Domain,
    pub(crate) arena: P::Carve,
    /// The driver's own programs, laid as [`OwnPrograms`] lays them, where
    /// the GPU only reads.
    pub(crate) programs: P::Carve,
    /// What its passes' frames lie in.
    pub(crate) kept: Kept<P>,
    pub(crate) upkeep: Upkeep,
}

impl<P: Platform> V3dContext<P> {
    /// Its domain and arena, which it holds until it is let go.
    pub(crate) const fn own(&self) -> Option<&Own<P>> {
        self.own.as_ref()
    }
}

/// Its domain goes to the engine, which ends it once no job runs in it.
impl<P: Platform> Drop for V3dContext<P> {
    fn drop(&mut self) {
        let (Some(own), Some(shared)) = (self.own.take(), self.shared.upgrade()) else {
            return;
        };
        let mut work = shared.work.lock();
        // Empty, as what is let go holds the context.
        drop(work.let_go.remove(self.id));
        // Room had as the context was made.
        work.retiring.push_back(Retiring { id: self.id, own });
        drop(work);
        shared.platform.nudge();
    }
}

/// What a memory or pipeline holds of the GPU: the carve it is reached
/// through and any beside it, or a client's own memory, the context they lie
/// in, and what pays for them. Let go holding any, it goes to the engine, which
/// gives it back while its context's domain is not current or the GPU runs
/// nothing: the kernel confirms memory gone from the domain current only once
/// the GPU falls idle, stopping the traffic of one still busy.
pub(crate) struct Held<P: Platform> {
    carve: Option<P::Carve>,
    beside: Option<P::Carve>,
    client: Option<P::Client>,
    context: Arc<V3dContext<P>>,
    upkeep: Upkeep,
}

/// What a memory or pipeline held, let go: its memory, which goes first, then
/// the context it lies in, then what paid for it.
pub(crate) struct Released<P: Platform> {
    /// What is let go later has a greater one.
    number: u64,
    _carve: Option<P::Carve>,
    _beside: Option<P::Carve>,
    _client: Option<P::Client>,
    _context: Arc<V3dContext<P>>,
    _upkeep: Upkeep,
}

impl<P: Platform> Held<P> {
    /// Nothing yet held in `context`, the engine's room for it had before
    /// any carve is made, so every carve reaches the engine.
    pub(crate) fn new(context: &Arc<V3dContext<P>>) -> Result<Self, Error> {
        let shared = context.shared.upgrade().ok_or(Error::Lost(Loss::Fault))?;
        let mut work = shared.work.lock();
        let let_go = work.let_go.get_mut(context.id);
        let let_go = let_go.ok_or(Error::Lost(Loss::Fault))?;
        // Beyond those already let go, as none may have been stepped.
        let room = let_go.held + 1;
        let_go
            .released
            .try_reserve(room)
            .map_err(|_| Error::OutOfMemory)?;
        let_go.held += 1;
        drop(work);
        Ok(Self {
            carve: None,
            beside: None,
            client: None,
            context: Arc::clone(context),
            upkeep: Upkeep::default(),
        })
    }

    /// The carve it is reached through.
    pub(crate) const fn carve(&self) -> Option<&P::Carve> {
        self.carve.as_ref()
    }

    /// The carve beside it.
    pub(crate) const fn beside(&self) -> Option<&P::Carve> {
        self.beside.as_ref()
    }

    pub(crate) fn keep(&mut self, carve: P::Carve) {
        self.carve = Some(carve);
    }

    pub(crate) fn keep_beside(&mut self, carve: P::Carve) {
        self.beside = Some(carve);
    }

    /// Where the GPU reaches the first byte of what it is reached through.
    fn address(&self) -> Option<u32> {
        let carved = self.carve.as_ref().map(Carve::address);
        carved.or_else(|| self.client.as_ref().map(Client::address))
    }

    pub(crate) fn pay(&mut self, upkeep: Upkeep) {
        self.upkeep = upkeep;
    }
}

impl<P: Platform> Drop for Held<P> {
    fn drop(&mut self) {
        let Some(shared) = self.context.shared.upgrade() else {
            return;
        };
        let mapped = self.carve.is_some() || self.beside.is_some() || self.client.is_some();
        let mut work = shared.work.lock();
        let Work {
            let_go,
            last,
            turns,
            ..
        } = &mut *work;
        // The context lives while this holds it.
        let Some(let_go) = let_go.get_mut(self.context.id) else {
            return;
        };
        let_go.held = let_go.held.saturating_sub(1);
        if mapped {
            if let_go.released.is_empty() {
                // Room had as the context was made.
                turns.push_back(self.context.id);
            }
            *last += 1;
            // Room had as it was made.
            let_go.released.push_back(Released {
                number: *last,
                _carve: self.carve.take(),
                _beside: self.beside.take(),
                _client: self.client.take(),
                _context: Arc::clone(&self.context),
                _upkeep: core::mem::take(&mut self.upkeep),
            });
        }
        drop(work);
        if mapped {
            shared.platform.nudge();
        }
    }
}

/// Memory of a context: a carve into its domain, or a client's own mapped into
/// it, held until the engine gives it back.
pub struct V3dMemory<P: Platform> {
    held: Held<P>,
}

impl<P: Platform> V3dMemory<P> {
    /// The carve it is, as the CPU reaches it: none for a client's own.
    pub(crate) const fn carve(&self) -> Option<&P::Carve> {
        self.held.carve()
    }

    /// The device address of byte `offset` of it.
    pub(crate) fn address(&self, offset: u64) -> Result<u32, Loss> {
        let first = self.held.address().ok_or(Loss::Fault)?;
        u32::try_from(offset)
            .ok()
            .and_then(|offset| first.checked_add(offset))
            .ok_or(Loss::Fault)
    }
}

impl<P: Platform> fmt::Debug for V3dMemory<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("V3dMemory")
            .field("address", &self.held.address())
            .field("carved", &self.carve().map(Carve::len))
            .finish_non_exhaustive()
    }
}

impl<P: Platform> V3d<P> {
    /// The backend over `platform`'s `core`, each context carving `programs`,
    /// and what the engine shares with it.
    pub(crate) fn new(platform: P, core: Core, programs: OwnPrograms) -> (Self, Arc<Shared<P>>) {
        let shared = Arc::new(Shared {
            platform,
            work: Mutex::new(Work {
                jobs: VecDeque::new(),
                let_go: SlotMap::new(),
                last: 0,
                turns: VecDeque::new(),
                retiring: VecDeque::new(),
            }),
            programs,
        });
        (
            Self {
                shared: Arc::clone(&shared),
                core,
            },
            shared,
        )
    }
}

/// The address bits the GPU drives.
pub(crate) const ADDRESS_BITS: u32 = u32::BITS;

/// Every device address the GPU issues.
pub(crate) const DEVICE_ADDRESSES: u64 = 1 << ADDRESS_BITS;

/// How many blocks of its largest carve a context asks to reach: above the
/// block holding address 0, which no carve takes, two whole ones, so one
/// stays whole beside the arena and the driver's own programs.
pub(crate) const LARGEST_BLOCK_SLOTS: u64 = 3;

/// The device memory a context keeps whatever it is asked, as the domain
/// places it: the arena and `programs` bytes of the driver's own programs,
/// each in a naturally aligned block of the power of two of its pages.
pub(crate) const fn kept_bytes(programs: u64) -> u64 {
    block(ARENA_BYTES as u64) + block(programs)
}

/// The naturally aligned block a carve of `bytes` takes in its domain.
const fn block(bytes: u64) -> u64 {
    bytes.next_multiple_of(PAGE_SIZE as u64).next_power_of_two()
}

/// The device addresses a context of `limit` bytes asks for, `carved` bytes
/// of which it keeps whatever it is asked, in blocks of `kept`:
/// [`LARGEST_BLOCK_SLOTS`] blocks of the largest carve within what the limit
/// leaves past `carved`, or of `kept` where that is larger, which
/// [`crate::open`] holds within the largest allocation.
fn reach(limit: u64, (carved, kept): (u64, u64)) -> u64 {
    // The domain's table, which the reach shapes, is left in: at worst the
    // block is one too large, the table twice what it need be.
    let largest = limit
        .saturating_sub(carved)
        .clamp(kept, MAX_ALLOCATION_BYTES)
        .next_power_of_two();
    largest * LARGEST_BLOCK_SLOTS
}

/// A context's arena carved in `domain`, and `programs`, laid.
fn carve_kept<P: Platform>(
    platform: &P,
    domain: &P::Domain,
    programs: &OwnPrograms,
) -> Result<(P::Carve, P::Carve), Error> {
    let arena = platform
        .carve(domain, ARENA_BYTES as usize, DmaAccess::ReadWrite)
        .map_err(error)?;
    let bytes = usize::try_from(programs.bytes()).map_err(|_| Error::TooLarge)?;
    let laid = platform
        .carve(domain, bytes, DmaAccess::Read)
        .map_err(error)?;
    let discard =
        arena_address(arena.address(), DISCARD_OFFSET).map_err(|_| Error::Lost(Loss::Fault))?;
    programs.lay(&laid, discard)?;
    Ok((arena, laid))
}

/// The most any frame of `commands` needs of the memory its context keeps for
/// them, `programs` averaging its samples.
pub(crate) fn needs_of<P: Platform>(
    commands: Commands<'_, V3d<P>>,
    programs: &OwnPrograms,
) -> Needs {
    let resolve = programs.resolve();
    let needs = commands.iter().map(|command| {
        let pass = Pass::of(&command).ok().flatten();
        pass.map_or_else(|| pictures::needs(&command), |pass| pass.needs(resolve))
    });
    needs.fold(Needs::default(), Needs::most)
}

/// The seam's error for the platform's refusal to make a domain or a carve.
pub(crate) fn error(refused: DriverError) -> Error {
    match refused {
        // Past the memory the driver's process may hold: the host refused it.
        DriverError::OutOfMemory | DriverError::NoSpace | DriverError::OutOfRange => {
            Error::OutOfMemory
        }
        DriverError::LengthOutOfRange => Error::TooLarge,
        DriverError::NotFound | DriverError::DeviceFault | DriverError::DeviceOffline => {
            Error::Lost(Loss::Fault)
        }
        _ => Error::Unsupported,
    }
}

/// The seam's error for a client's region the platform could not map, which the
/// client then does without.
fn unmapped(refused: DriverError) -> Error {
    match refused {
        DriverError::OutOfMemory | DriverError::NoSpace => Error::OutOfMemory,
        DriverError::LengthOutOfRange => Error::TooLarge,
        DriverError::NotFound => Error::Stale,
        _ => Error::Unsupported,
    }
}

/// What memory of `size` bytes takes past them: whole pages are mapped.
fn past(size: u64) -> Result<u64, Error> {
    size.checked_next_multiple_of(PAGE_SIZE as u64)
        .map(|pages| pages - size)
        .ok_or(Error::TooLarge)
}

impl<P: Platform> Hardware for V3d<P> {
    type Context = V3dContext<P>;
    type Memory = V3dMemory<P>;
    type Image = Arc<V3dImage>;
    type View = V3dView;
    type BufferView = V3dBufferView;
    type Sampler = V3dSampler;
    type Set = ();
    type Compute = V3dCompute<P>;
    type Render = V3dRender<P>;

    fn clocks(&self) -> Clocks {
        self.shared.platform.clocks()
    }

    /// Its domain's table, its arena and the driver's own programs are what
    /// the device keeps for it: a limit short of the last two is refused
    /// before the kernel makes anything, and one short of all three before
    /// either is carved.
    fn create_context(&self, limit: u64) -> Result<(V3dContext<P>, u64), Error> {
        let programs = &self.shared.programs;
        let fixed = u64::from(ARENA_BYTES) + programs.bytes();
        if limit < fixed {
            return Err(Error::OverLimit);
        }
        let platform = &self.shared.platform;
        let id = self.shared.work.lock().admit()?;
        let made = platform
            .domain(reach(limit, (fixed, kept_bytes(programs.bytes()))))
            .map_err(error)
            .and_then(|(domain, table)| {
                let carves = if table.saturating_add(fixed) > limit {
                    Err(Error::OverLimit)
                } else {
                    carve_kept(platform, &domain, programs)
                };
                match carves {
                    Ok((arena, laid)) => Ok((domain, arena, laid, table)),
                    Err(refused) => {
                        // Never current and holding nothing, its end is
                        // refused only once the kernel has let it go, with the
                        // GPU's grant or a fault.
                        let _ = platform.end_domain(&domain);
                        Err(refused)
                    }
                }
            });
        let (domain, arena, laid, table) = match made {
            Ok(made) => made,
            Err(refused) => {
                drop(self.shared.work.lock().let_go.remove(id));
                return Err(refused);
            }
        };
        let held = table.saturating_add((arena.len() + laid.len()) as u64);
        let context = V3dContext {
            id,
            own: Some(Own {
                domain,
                arena,
                programs: laid,
                kept: Kept::default(),
                upkeep: Upkeep::default(),
            }),
            lost: AtomicBool::new(false),
            shared: Arc::downgrade(&self.shared),
        };
        Ok((context, held))
    }

    fn keep(context: &mut V3dContext<P>, upkeep: Upkeep) {
        if let Some(own) = context.own.as_mut() {
            own.upkeep = upkeep;
        }
    }

    fn allocate(
        &self,
        context: &Arc<V3dContext<P>>,
        _memory_type: u32,
        size: u64,
    ) -> Result<(V3dMemory<P>, u64), Error> {
        let own = context.own().ok_or(Error::Lost(Loss::Fault))?;
        let len = usize::try_from(size).map_err(|_| Error::TooLarge)?;
        let past = past(size)?;
        let mut held = Held::new(context)?;
        held.keep(own.carve(&self.shared.platform, len, DmaAccess::ReadWrite)?);
        Ok((V3dMemory { held }, past))
    }

    fn map_client(
        &self,
        context: &Arc<V3dContext<P>>,
        region: ClientRegion,
        size: u64,
    ) -> Result<(V3dMemory<P>, u64), Error> {
        let own = context.own().ok_or(Error::Lost(Loss::Fault))?;
        let len = usize::try_from(size).map_err(|_| Error::TooLarge)?;
        let past = past(size)?;
        let mut held = Held::new(context)?;
        let platform = &self.shared.platform;
        let mapped = platform.map_client(&own.domain, region, len);
        held.client = Some(own.asked(platform, mapped.map_err(unmapped))?);
        Ok((V3dMemory { held }, past))
    }

    fn pay(memory: &mut V3dMemory<P>, upkeep: Upkeep) {
        memory.held.pay(upkeep);
    }

    fn write(&self, memory: &V3dMemory<P>, offset: u64, data: &[u8]) -> Result<(), Error> {
        let offset = usize::try_from(offset).map_err(|_| Error::OutOfRange)?;
        memory
            .carve()
            .ok_or(Error::Lost(Loss::Fault))?
            .write(offset, data)
            .map_err(|_| Error::OutOfRange)
    }

    fn read(&self, memory: &V3dMemory<P>, offset: u64, out: &mut [u8]) -> Result<(), Error> {
        let offset = usize::try_from(offset).map_err(|_| Error::OutOfRange)?;
        memory
            .carve()
            .ok_or(Error::Lost(Loss::Fault))?
            .read(offset, out)
            .map_err(|_| Error::OutOfRange)
    }

    /// An image holds no memory of its own: it lies in a memory it is placed
    /// in.
    fn image(
        &self,
        _: &Arc<V3dContext<P>>,
        desc: &ImageDesc,
    ) -> Result<(Arc<V3dImage>, MemoryRequirements), Error> {
        let (image, requirements) = V3dImage::new(desc)?;
        let image = Arc::try_new(image).map_err(|_| Error::OutOfMemory)?;
        Ok((image, requirements))
    }

    fn place(
        &self,
        image: &Arc<V3dImage>,
        memory: &V3dMemory<P>,
        offset: u64,
    ) -> Result<(), Error> {
        image.place(memory, offset)
    }

    fn view(
        &self,
        image: &Arc<V3dImage>,
        of: &ImageDesc,
        desc: &ImageViewDesc,
    ) -> Result<V3dView, Error> {
        V3dView::new(image, of, desc)
    }

    fn buffer_view(
        &self,
        memory: &V3dMemory<P>,
        offset: u64,
        desc: &BufferViewDesc,
    ) -> Result<V3dBufferView, Error> {
        V3dBufferView::new(memory, offset, desc)
    }

    fn sampler(&self, _: &Arc<V3dContext<P>>, desc: &SamplerDesc) -> Result<V3dSampler, Error> {
        V3dSampler::new(desc)
    }

    /// Nothing of its own: a dispatch reads each descriptor's address and
    /// range from what `lib/gpu` holds, every range proved within its memory.
    fn set(
        &self,
        _: &Arc<V3dContext<P>>,
        _: &[LayoutBinding],
        _: &[SetResource<'_, Self>],
    ) -> Result<(), Error> {
        Ok(())
    }

    fn compute(
        &self,
        context: &Arc<V3dContext<P>>,
        stage: PipelineStage<'_>,
        keep: Keep<'_>,
    ) -> Result<V3dCompute<P>, Error> {
        pipeline::create(self, context, stage, &keep)
    }

    fn render(
        &self,
        context: &Arc<V3dContext<P>>,
        stages: RenderStages<'_>,
        keep: Keep<'_>,
    ) -> Result<V3dRender<P>, Error> {
        render::create(self, context, stages, &keep)
    }

    fn run(&self, job: Job<Self>) {
        let mut work = self.shared.work.lock();
        if work.jobs.try_reserve(1).is_err() {
            drop(work);
            job.finish(Err(Loss::OutOfMemory));
            return;
        }
        work.jobs.push_back(job);
        drop(work);
        self.shared.platform.nudge();
    }

    /// What its frames need of the memory its context keeps for them past what
    /// it keeps: its other commands run in what the context and their
    /// pipelines hold.
    fn run_bytes(context: &Arc<V3dContext<P>>, commands: Commands<'_, Self>) -> u64 {
        let (Some(own), Some(shared)) = (context.own(), context.shared.upgrade()) else {
            return 0;
        };
        own.kept.growth(needs_of(commands, &shared.programs))
    }

    fn lost(&self, context: &Arc<V3dContext<P>>) {
        context.lost.store(true, Ordering::Release);
        self.shared.platform.nudge();
    }
}

#[cfg(test)]
#[path = "backend_tests.rs"]
pub(crate) mod tests;
