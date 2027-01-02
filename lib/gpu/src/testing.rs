//! A device served on a channel in this process, each request run and answered
//! on the thread that sends it: what the served device's tests and fuzz harness
//! drive as client processes would, journalling every request a connected
//! client sends so it can be sent again, changed.

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use tairix_abi::gpu::{GpuUsage, GPU_MAX_REPLY};
use tairix_abi::time::MonotonicClock;
use tairix_abi::{Errno, ProcId, ShareTerms, PROC_ID_LEN};
use tairix_inline::ArrayVec;
use tairix_parallel::JobRunner;
use tairix_rt::sync::Mutex;

use crate::device::Device;
use crate::host::Served;
use crate::remote::{Link, Remote};
use crate::serve::{Channel, Read, Region, Server, Written};
use crate::software::info;
use crate::wire::ops::ExportToken;
use crate::{Attachable, ClientRegion, DeviceInfo, Error, NoThreads, QueueFamily};

pub mod compute;
mod copier;
pub mod draw;
pub mod texel;

/// A clock that moves only when the harness moves it, and by its step at each
/// reading once given one: a wait's timeout passes when the caller says, and
/// work that would run on stops at its deadline after a bounded count of
/// readings, the same count however often it is run.
#[derive(Debug, Default)]
pub struct Manual {
    now: AtomicU64,
    step: AtomicU64,
}

impl Manual {
    /// One whose readings are `step` nanoseconds apart, the first nought.
    #[must_use]
    pub const fn stepping(step: u64) -> Self {
        Self {
            now: AtomicU64::new(0),
            step: AtomicU64::new(step),
        }
    }
}

impl MonotonicClock for Manual {
    fn now_ns(&self) -> u64 {
        let step = self.step.load(Ordering::SeqCst);
        match self
            .now
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |now| {
                Some(now.saturating_add(step))
            }) {
            Ok(now) | Err(now) => now,
        }
    }
}

/// The software device's statement for a machine of `memory` bytes, `second`
/// stated beside its own family where given: an engine its one worker runs as
/// it runs the first, so a harness holds a copy engine's rules on a device
/// that keeps the texels it moves.
fn stating(memory: u64, second: Option<QueueFamily>) -> Result<DeviceInfo, Error> {
    let mut stated = info(memory)?;
    if let Some(second) = second {
        stated
            .queue_families
            .try_push(second)
            .map_err(|_| Error::Malformed)?;
    }
    Ok(stated)
}

/// The software device of a machine of `memory` bytes, its work shared across
/// `runner` and run on the thread that readies it, `second` stated beside its
/// own family where given.
///
/// # Errors
///
/// The software device's refusal, or [`Error::Malformed`] for a family no
/// device states.
pub fn software(
    memory: u64,
    runner: Arc<dyn JobRunner + Send>,
    second: Option<QueueFamily>,
) -> Result<Device, Error> {
    let clock = Arc::new(Manual::default());
    Device::software_stating(stating(memory, second)?, clock, runner, &NoThreads)
}

/// The software device of a machine of `memory` bytes stating what `narrowed`
/// leaves of its own statement, its work shared across `runner` and run on the
/// thread that readies it: a device whose bounds, or whose want of a format, a
/// harness holds a client to.
///
/// # Errors
///
/// The software device's refusal.
pub fn software_stating(
    memory: u64,
    runner: Arc<dyn JobRunner + Send>,
    narrowed: impl FnOnce(&mut DeviceInfo),
) -> Result<Device, Error> {
    let mut stated = info(memory)?;
    narrowed(&mut stated);
    let clock = Arc::new(Manual::default());
    Device::software_stating(stated, clock, runner, &NoThreads)
}

impl Device {
    /// Answer every running job past its deadline at `now` as overran, as the
    /// runtime serving the device does; a device in another process is left
    /// to its own.
    pub fn expire(&self, now: u64) {
        if let Some(served) = &self.served {
            served.expire(now);
        }
    }

    /// What the device's heap has charged, where the device is in this
    /// process; nothing for one in another.
    #[must_use]
    pub fn heap_taken(&self) -> u64 {
        self.served.as_ref().map_or(0, |served| served.heap_taken())
    }
}

/// One request as a client sent it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Step {
    /// The client, by the byte its process id repeats.
    pub proc: u8,
    /// What it wrote into its region before sending it, in order: where,
    /// and the bytes.
    pub writes: Vec<(usize, Vec<u8>)>,
    /// The request frame.
    pub frame: Vec<u8>,
    /// The reply it was answered.
    pub reply: Vec<u8>,
}

/// The bytes of a line of the processes' caches: what is settled at once.
pub const CACHE_LINE: usize = 64;

/// A region's bytes, shared by its client and the runtime, its length kept
/// beside them as the runtime keeps it.
pub(crate) struct Bytes {
    len: usize,
    contents: Mutex<Contents>,
    /// How many times the server read the length.
    lengths_read: AtomicUsize,
}

/// A region as a device that snoops none of its processes' caches finds it, and
/// as they do.
struct Contents {
    memory: Vec<u8>,
    caches: Cached,
}

/// What the processes that map a region read of it, through caches a device
/// goes past to its memory.
pub struct Cached {
    bytes: Vec<u8>,
    /// Whether a process wrote in each line since it was last settled.
    dirty: Vec<bool>,
}

impl Cached {
    /// A region of `len` zeroed bytes, as its memory holds them.
    #[must_use]
    pub fn zeroed(len: usize) -> Self {
        Self {
            bytes: alloc::vec![0; len],
            dirty: alloc::vec![false; len.div_ceil(CACHE_LINE)],
        }
    }

    /// What they read.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The bytes at `at`, for a process to write: what it leaves in each line of
    /// them is what they read, and what the next settling leaves in memory.
    pub fn bytes_mut(&mut self, at: Range<usize>) -> Option<&mut [u8]> {
        if !at.is_empty() {
            let lines = at.start / CACHE_LINE..at.end.div_ceil(CACHE_LINE);
            self.dirty.get_mut(lines)?.fill(true);
        }
        self.bytes.get_mut(at)
    }

    /// Settle with `memory` the lines the bytes at `at` lie in, whole.
    pub fn settle(&mut self, memory: &mut [u8], at: Range<usize>) {
        if at.is_empty() {
            return;
        }
        let first = at.start / CACHE_LINE;
        let count = at.end.div_ceil(CACHE_LINE) - first;
        let cached = self.bytes.chunks_mut(CACHE_LINE);
        let lines = cached.zip(memory.chunks_mut(CACHE_LINE));
        for ((cached, memory), dirty) in lines.zip(&mut self.dirty).skip(first).take(count) {
            // The memory may run past the region, to whole words.
            let memory = &mut memory[..cached.len()];
            if core::mem::take(dirty) {
                memory.copy_from_slice(cached);
            }
            cached.copy_from_slice(memory);
        }
    }
}

impl Bytes {
    pub(crate) fn zeroed(len: usize) -> Self {
        Self {
            len,
            contents: Mutex::new(Contents {
                memory: alloc::vec![0; len],
                caches: Cached::zeroed(len),
            }),
            lengths_read: AtomicUsize::new(0),
        }
    }

    /// The `len` bytes at `at`, where the region has them.
    fn span(&self, at: usize, len: usize) -> Result<Range<usize>, Error> {
        let end = at.checked_add(len).filter(|&end| end <= self.len);
        Ok(at..end.ok_or(Error::OutOfRange)?)
    }

    /// Settle the `len` bytes at `at` between the processes that map them and a
    /// device that snoops none: what either wrote the other then reads.
    fn settle(&self, at: usize, len: usize) -> Result<(), Error> {
        let span = self.span(at, len)?;
        let Contents { memory, caches } = &mut *self.contents.lock();
        caches.settle(memory, span);
        Ok(())
    }

    /// Copy `data` into them at `at`, as a client's process does.
    pub(crate) fn write(&self, at: usize, data: &[u8]) -> Result<(), Error> {
        self.lend_mut(at, data.len(), &mut |_, bytes| {
            bytes.copy_from_slice(data);
            Ok(())
        })
    }

    /// Copy `out.len()` of them at `at` out.
    pub(crate) fn read(&self, at: usize, out: &mut [u8]) -> Result<(), Error> {
        self.lend(at, out.len(), &mut |_, bytes| {
            out.copy_from_slice(bytes);
            Ok(())
        })
    }

    /// How many times the server read the length.
    pub(crate) fn lengths_read(&self) -> usize {
        self.lengths_read.load(Ordering::Relaxed)
    }
}

impl Region for Bytes {
    fn len(&self) -> usize {
        self.lengths_read.fetch_add(1, Ordering::Relaxed);
        self.len
    }

    fn lend(&self, at: usize, len: usize, copy: &mut Read<'_>) -> Result<(), Error> {
        let span = self.span(at, len)?;
        let contents = self.contents.lock();
        copy(
            0,
            contents.caches.bytes().get(span).ok_or(Error::OutOfRange)?,
        )
    }

    fn lend_mut(&self, at: usize, len: usize, copy: &mut Written<'_>) -> Result<(), Error> {
        let span = self.span(at, len)?;
        let mut contents = self.contents.lock();
        copy(0, contents.caches.bytes_mut(span).ok_or(Error::OutOfRange)?)
    }
}

/// A region a client granted, as a device that snoops no cache reaches it.
#[derive(Clone)]
pub struct Shared(Arc<Bytes>);

impl Shared {
    /// Its bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len
    }

    /// Whether it has none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.len == 0
    }

    /// Write `data` at `at`, which no process reads until it is settled.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfRange`] past the region's end, nothing written.
    pub fn device_write(&self, at: usize, data: &[u8]) -> Result<(), Error> {
        let span = self.0.span(at, data.len())?;
        let mut contents = self.0.contents.lock();
        let memory = contents.memory.get_mut(span).ok_or(Error::OutOfRange)?;
        memory.copy_from_slice(data);
        Ok(())
    }

    /// Read `out.len()` bytes at `at`: none of what a process wrote since they
    /// were last settled.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfRange`] past the region's end.
    pub fn device_read(&self, at: usize, out: &mut [u8]) -> Result<(), Error> {
        let span = self.0.span(at, out.len())?;
        let contents = self.0.contents.lock();
        out.copy_from_slice(contents.memory.get(span).ok_or(Error::OutOfRange)?);
        Ok(())
    }
}

/// A region granted the device behind a [`Loopback`], as the process that
/// granted it reads it: what the device wrote there once settled. What it writes
/// here itself stays here.
pub struct Granted {
    loopback: Arc<Loopback>,
    grant: u64,
    read: Vec<u8>,
    settles: bool,
}

impl Granted {
    /// `len` zeroed bytes process `proc` grants.
    #[must_use]
    pub fn new(loopback: &Arc<Loopback>, proc: u8, len: usize) -> Self {
        Self {
            loopback: Arc::clone(loopback),
            grant: loopback.grant(proc, len),
            read: alloc::vec![0; len],
            settles: true,
        }
    }

    /// The same, read through the caches as they are however often it is
    /// settled.
    #[must_use]
    pub fn never_settled(self) -> Self {
        Self {
            settles: false,
            ..self
        }
    }

    /// The grant's handle.
    #[must_use]
    pub const fn grant(&self) -> u64 {
        self.grant
    }
}

impl Attachable for Granted {
    fn bytes(&self) -> &[u8] {
        &self.read
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.read
    }

    fn region(&self) -> Option<u64> {
        Some(self.grant)
    }

    fn sync(&mut self, at: usize, len: usize) -> Result<(), Error> {
        if self.settles {
            self.loopback.settle_region(self.grant, at, len)?;
        }
        let read = at
            .checked_add(len)
            .and_then(|end| self.read.get_mut(at..end));
        let read = read.ok_or(Error::OutOfRange)?;
        self.loopback.read_region(self.grant, at, read);
        Ok(())
    }
}

/// The regions a loopback's clients granted, as the device behind it reaches
/// them.
#[derive(Clone)]
pub struct Grants(Arc<Line>);

impl Grants {
    /// The region `region` names, where that client granted it, its memory as
    /// its processes left it: a device is mapped one only once it is settled.
    #[must_use]
    pub fn region(&self, region: ClientRegion) -> Option<Shared> {
        let (_, bytes) = self
            .0
            .region(region.grant)
            .filter(|&(owner, _)| owner == region.client)?;
        bytes.settle(0, bytes.len).ok()?;
        Some(Shared(bytes))
    }

    /// Whether the device reaches the frames of the regions granted it.
    #[must_use]
    pub fn reached(&self) -> bool {
        !self.0.unreached.load(Ordering::Relaxed)
    }
}

/// A reply as the runtime framed it, held in place: within the room kept for
/// replies, sending one takes no memory.
type Reply = ArrayVec<u8, GPU_MAX_REPLY>;

/// The loopback channel: replies collected for the sender to take, regions
/// kept by grant for the process that granted each.
#[derive(Default)]
struct Line {
    replies: Mutex<Vec<(u64, Reply)>>,
    told: Mutex<Vec<(u64, Result<GpuUsage, Errno>)>>,
    /// Grant `n` is entry `n - 1`.
    regions: Mutex<Vec<(ProcId, Arc<Bytes>)>>,
    tokens: AtomicU64,
    woken: AtomicBool,
    /// The device reaches none of the regions granted from now on.
    unreached: AtomicBool,
}

impl Line {
    fn region(&self, grant: u64) -> Option<(ProcId, Arc<Bytes>)> {
        let index = usize::try_from(grant.checked_sub(1)?).ok()?;
        self.regions
            .lock()
            .get(index)
            .map(|(owner, bytes)| (*owner, Arc::clone(bytes)))
    }
}

/// The kernel's bounds on mapping a granted region, as a channel double keeps
/// them: one shorter than `least`, or spanning more pages than `most` does,
/// maps nothing.
pub(crate) fn within(len: usize, least: usize, most: usize) -> Result<(), Errno> {
    let pages = |bytes: usize| bytes.div_ceil(tairix_abi::memory::PAGE_SIZE);
    if len < least || pages(len) > pages(most) {
        return Err(Errno::LengthOutOfRange);
    }
    Ok(())
}

impl Channel for Line {
    fn reply(&self, ticket: u64, frame: &[u8]) {
        let mut reply = Reply::new();
        // The runtime frames no reply past its bound.
        if reply.try_extend_from_slice(frame).is_ok() {
            self.replies.lock().push((ticket, reply));
        }
    }

    fn tell(&self, ticket: u64, usage: Result<GpuUsage, Errno>) {
        self.told.lock().push((ticket, usage));
    }

    fn map(
        &self,
        client: ProcId,
        grant: u64,
        least: usize,
        most: usize,
    ) -> Result<Arc<dyn Region>, Errno> {
        let (owner, bytes) = self.region(grant).ok_or(Errno::NotFound)?;
        if owner != client {
            return Err(Errno::PermissionDenied);
        }
        within(bytes.len(), least, most)?;
        Ok(bytes as Arc<dyn Region>)
    }

    fn watch(&self, _: ProcId) -> Result<(), Errno> {
        Ok(())
    }

    fn unwatch(&self, _: ProcId) {}

    // Counted, so a journal sent again names the tokens it named first.
    fn token(&self) -> Result<ExportToken, Errno> {
        let mut token = ExportToken::default();
        let count = self.tokens.fetch_add(1, Ordering::SeqCst) + 1;
        token[..8].copy_from_slice(&count.to_le_bytes());
        Ok(token)
    }

    fn wake(&self) {
        self.woken.store(true, Ordering::SeqCst);
    }
}

/// What one request was answered: its ticket, and every reply sent while it
/// was served — its own, unless it is a wait the runtime holds, and those of
/// the waits it settled.
#[derive(Debug)]
pub struct Answered {
    /// The request's ticket.
    pub ticket: u64,
    /// The replies sent, each with the ticket it answers.
    pub replies: Vec<(u64, Vec<u8>)>,
}

/// A device served on a loopback channel, its runtime running every request on
/// the thread that sends it.
pub struct Loopback {
    served: Arc<dyn Served>,
    server: Arc<Server>,
    line: Arc<Line>,
    clock: Arc<Manual>,
    tickets: AtomicU64,
    journal: Mutex<Vec<Step>>,
    passed: Mutex<Vec<(u64, ShareTerms)>>,
    engine: Mutex<Option<Engine>>,
}

/// A device's engine, answering whether it got anywhere.
type Engine = Box<dyn FnMut() -> bool + Send>;

impl Loopback {
    /// The software device of a machine of `memory` bytes, its work shared
    /// across `runner` and run on the thread that readies it, `second` stated
    /// beside its own family where given, served.
    ///
    /// # Errors
    ///
    /// The software device's refusal.
    pub fn new(
        memory: u64,
        runner: Arc<dyn JobRunner + Send>,
        second: Option<QueueFamily>,
    ) -> Result<Arc<Self>, Error> {
        let stated = stating(memory, second)?;
        Self::over(|clock, _| Device::software_stating(stated, clock, runner, &NoThreads))
    }

    /// A device of a machine of `memory` bytes that only transfers, and that
    /// reads and writes its clients' own memory where it lies
    /// ([`Context::map_client`](crate::Context::map_client)), served.
    ///
    /// # Errors
    ///
    /// The device's refusal.
    pub fn mapping_clients(memory: u64) -> Result<Arc<Self>, Error> {
        Self::over(|clock, grants| copier::device(memory, clock, grants))
    }

    /// The device `make` makes in this process served, its deadlines read from
    /// the clock and its clients' regions reached through the grants it is
    /// handed.
    ///
    /// # Errors
    ///
    /// `make`'s, and [`Error::Unsupported`] for a device of another process.
    pub fn over(
        make: impl FnOnce(Arc<dyn MonotonicClock + Send + Sync>, Grants) -> Result<Device, Error>,
    ) -> Result<Arc<Self>, Error> {
        let clock = Arc::new(Manual::default());
        let line = Arc::new(Line::default());
        let device = make(
            Arc::clone(&clock) as Arc<dyn MonotonicClock + Send + Sync>,
            Grants(Arc::clone(&line)),
        )?;
        let host = device.served.ok_or(Error::Unsupported)?;
        let server = Server::new(Arc::clone(&host), Arc::clone(&line) as Arc<dyn Channel>);
        Ok(Arc::new(Self {
            served: host,
            server,
            line,
            clock,
            tickets: AtomicU64::new(0),
            journal: Mutex::new(Vec::new()),
            passed: Mutex::new(Vec::new()),
            engine: Mutex::new(None),
        }))
    }

    /// Have a client that waits run `engine`, the device's as its driver runs
    /// it, answering whether it got anywhere: a device whose jobs run on no
    /// thread that serves its requests.
    pub fn while_waiting(&self, engine: impl FnMut() -> bool + Send + 'static) {
        *self.engine.lock() = Some(Box::new(engine));
    }

    fn run_engine(&self) -> bool {
        let mut engine = self.engine.lock();
        engine.as_mut().is_some_and(|engine| engine())
    }

    /// The device served, as its driver holds it.
    #[must_use]
    pub fn device(&self) -> Device {
        Device {
            host: Arc::clone(&self.served) as Arc<dyn crate::host::Host>,
            served: Some(Arc::clone(&self.served)),
        }
    }

    /// A region of `len` bytes, granted by process `proc`: its grant, the
    /// next in turn from 1.
    pub fn grant(&self, proc: u8, len: usize) -> u64 {
        let mut regions = self.line.regions.lock();
        regions.push((process(proc), Arc::new(Bytes::zeroed(len))));
        regions.len() as u64
    }

    /// Copy `data` into the region granted as `grant` at `at`, as its client
    /// would; nothing where it does not fit.
    pub fn write_region(&self, grant: u64, at: usize, data: &[u8]) {
        if let Some((_, bytes)) = self.line.region(grant) {
            let _ = bytes.write(at, data);
        }
    }

    /// Read `out.len()` bytes at `at` of the region granted as `grant`, as
    /// the server's mapping of it holds them; nothing where it has not so many.
    pub fn read_region(&self, grant: u64, at: usize, out: &mut [u8]) {
        if let Some((_, bytes)) = self.line.region(grant) {
            let _ = bytes.read(at, out);
        }
    }

    /// Have the regions mapped from now on lie where the device does not reach
    /// them, as frames past its addresses do.
    pub fn put_out_of_reach(&self) {
        self.line.unreached.store(true, Ordering::Relaxed);
    }

    /// Settle the [lines](CACHE_LINE) that the `len` bytes at `at` of the region
    /// granted as `grant` lie in, as its client would: what the device wrote
    /// there is then what its processes read, and what they wrote, what it does.
    ///
    /// # Errors
    ///
    /// [`Error::Stale`] for no region, and [`Error::OutOfRange`] past its end.
    pub fn settle_region(&self, grant: u64, at: usize, len: usize) -> Result<(), Error> {
        let (_, bytes) = self.line.region(grant).ok_or(Error::Stale)?;
        bytes.settle(at, len)
    }

    /// How many times the server read the length of the region granted as
    /// `grant`.
    #[must_use]
    pub fn region_lengths_read(&self, grant: u64) -> usize {
        self.line
            .region(grant)
            .map_or(0, |(_, bytes)| bytes.lengths_read())
    }

    /// How many mappings the server keeps of the region granted as `grant`.
    #[must_use]
    pub fn region_holders(&self, grant: u64) -> usize {
        // The loopback's own and the one looked up here are no mappings, and a
        // device's of it counts as one.
        self.line
            .region(grant)
            .map_or(0, |(_, bytes)| Arc::strong_count(&bytes).saturating_sub(2))
    }

    /// Process `proc`, connected through a region it grants that `at_once` bytes
    /// cross in at once, each request it sends journalled.
    ///
    /// # Errors
    ///
    /// As [`Device::connect`](crate::Device::connect).
    pub fn connect(self: &Arc<Self>, proc: u8, at_once: usize) -> Result<Device, Errno> {
        let len = crate::parts::region_for(at_once).ok_or(Errno::LengthOutOfRange)?;
        let grant = self.grant(proc, len);
        let link = Client {
            loopback: Arc::clone(self),
            proc,
            grant,
            len,
            writes: Mutex::new(Vec::new()),
        };
        let remote = Remote::open(Box::new(link), grant)?;
        Ok(Device {
            host: Arc::new(remote),
            served: None,
        })
    }

    /// Serve `frame` from process `proc`.
    pub fn serve(&self, proc: u8, frame: &[u8]) -> Answered {
        let ticket = self.send(proc, frame);
        Answered {
            ticket,
            replies: self.settle(),
        }
    }

    /// Serve `frame` from process `proc`, leaving what it sends and settles
    /// to [`Self::look`] and [`Self::take_replies`]: its ticket.
    pub fn send(&self, proc: u8, frame: &[u8]) -> u64 {
        let ticket = self.tickets.fetch_add(1, Ordering::SeqCst) + 1;
        self.server.serve(ticket, process(proc), frame, 0);
        ticket
    }

    /// Move the clock to the soonest a wait times out or a job overruns, and
    /// answer what fell due: the replies sent, or `None` where nothing is
    /// due at all.
    pub fn advance(&self) -> Option<Vec<(u64, Vec<u8>)>> {
        self.fall_due().then(|| self.settle())
    }

    /// [`Self::advance`], its replies left to [`Self::take_replies`]: whether
    /// anything was due.
    pub fn fall_due(&self) -> bool {
        let Some(due) = self.server.deadline() else {
            return false;
        };
        self.clock.now.fetch_max(due, Ordering::SeqCst);
        self.server.expire(self.clock.now_ns());
        true
    }

    /// Answer the waits what the device did meanwhile settled, the replies
    /// left to [`Self::take_replies`].
    pub fn look(&self) {
        if self.line.woken.swap(false, Ordering::SeqCst) {
            self.server.moved();
        }
    }

    /// Every reply sent and not yet taken, taken; the room they held is kept.
    pub fn take_replies(&self) -> Vec<(u64, Vec<u8>)> {
        self.line
            .replies
            .lock()
            .drain(..)
            .map(|(ticket, reply)| (ticket, reply.to_vec()))
            .collect()
    }

    /// Every answer given to a question of what the device has done, and not
    /// yet taken, taken.
    pub fn take_told(&self) -> Vec<(u64, Result<GpuUsage, Errno>)> {
        core::mem::take(&mut *self.line.told.lock())
    }

    /// Keep room for `count` more replies than are waiting to be taken.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfMemory`] where the room cannot be had.
    pub fn hold_replies(&self, count: usize) -> Result<(), Error> {
        self.line
            .replies
            .lock()
            .try_reserve(count)
            .map_err(|_| Error::OutOfMemory)
    }

    /// Move the clock on by `step` nanoseconds at every reading from now on,
    /// so work a request makes endless stops at its deadline.
    pub fn step_clock(&self, step: u64) {
        self.clock.step.store(step, Ordering::SeqCst);
    }

    /// Process `proc` exits.
    pub fn exit(&self, proc: u8) -> Vec<(u64, Vec<u8>)> {
        self.server.client_exited(process(proc), None, 0);
        self.settle()
    }

    /// Every request a connected client sent, in order, taken.
    pub fn take_journal(&self) -> Vec<Step> {
        core::mem::take(&mut *self.journal.lock())
    }

    /// Each region a connected client passed the device's driver, and on which
    /// terms, in order.
    #[must_use]
    pub fn passed(&self) -> Vec<(u64, ShareTerms)> {
        self.passed.lock().clone()
    }

    /// Who granted each region, and its bytes, in grant order.
    #[must_use]
    pub fn grants(&self) -> Vec<(u8, usize)> {
        self.line
            .regions
            .lock()
            .iter()
            .map(|(owner, bytes)| (owner.as_bytes()[0], bytes.len()))
            .collect()
    }

    /// What the device's heap has charged.
    #[must_use]
    pub fn heap_taken(&self) -> u64 {
        self.served.heap_taken()
    }

    /// The runtime serving the device.
    #[cfg(test)]
    pub(crate) fn server(&self) -> &Server {
        &self.server
    }

    /// Answer the waits what the device did meanwhile settled, and take
    /// every reply sent.
    fn settle(&self) -> Vec<(u64, Vec<u8>)> {
        self.look();
        self.take_replies()
    }
}

/// Process `proc`, as the tests name processes.
pub(crate) fn process(proc: u8) -> ProcId {
    ProcId::from_raw([proc; PROC_ID_LEN])
}

/// A client's link to the loopback, journalling what it sends.
struct Client {
    loopback: Arc<Loopback>,
    proc: u8,
    grant: u64,
    len: usize,
    writes: Mutex<Vec<(usize, Vec<u8>)>>,
}

impl Link for Client {
    fn call(&self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        let writes = core::mem::take(&mut *self.writes.lock());
        let served = self.loopback.serve(self.proc, request);
        let mut replies = served.replies;
        // A wait held: the client blocks until it is answered, so the device
        // gets on with it, and once it can no further time moves on to whatever
        // answers it first.
        let answer = loop {
            if let Some(at) = replies
                .iter()
                .position(|(ticket, _)| *ticket == served.ticket)
            {
                break replies.swap_remove(at).1;
            }
            replies = if self.loopback.run_engine() {
                self.loopback.settle()
            } else {
                self.loopback.advance().ok_or(Errno::Deadlock)?
            };
        };
        let out = reply.get_mut(..answer.len()).ok_or(Errno::BufferTooSmall)?;
        out.copy_from_slice(&answer);
        self.loopback.journal.lock().push(Step {
            proc: self.proc,
            writes,
            frame: request.to_vec(),
            reply: answer,
        });
        Ok(out.len())
    }

    fn region_len(&self) -> usize {
        self.len
    }

    fn write_region(&self, at: usize, data: &[u8]) -> Result<(), Error> {
        self.writes.lock().push((at, data.to_vec()));
        let granted = self.loopback.line.region(self.grant);
        granted.ok_or(Error::Stale)?.1.write(at, data)
    }

    fn read_region(&self, at: usize, out: &mut [u8]) -> Result<(), Error> {
        let granted = self.loopback.line.region(self.grant);
        granted.ok_or(Error::Stale)?.1.read(at, out)
    }

    // The loopback's grants are made by the test, which names one as the
    // region it attaches.
    fn grant(&self, region: u64, terms: ShareTerms) -> Result<u64, Errno> {
        self.loopback.passed.lock().push((region, terms));
        Ok(region)
    }
}
