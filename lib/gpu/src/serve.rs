//! The served device: `gpu-v1`'s runtime, one device hosted on its driver's
//! channel for every client process.
//!
//! A request is received on the serve loop and run on one of the runtime's
//! workers, which answers it, each client's in turn with every other's. One
//! client has only its share of the workers, as has what a client can make take
//! long — memory or an image zeroed, a module checked, a pipeline compiled — and
//! each client a share of that, so it holds back neither that client's other
//! requests nor another's; what copies or carries a great many bytes is several
//! requests. A wait is held on
//! the loop with room kept for its answer, so answering it never needs
//! memory, and answered when its value lands, its context ends, its timeline
//! goes, or its timeout passes. A client's exit, watched from its `Open`,
//! lets go of everything it held, its requests not begun refused and its
//! contexts destroyed by a worker. The
//! loop's own wait is bounded by the soonest of those timeouts and the
//! device's soonest job deadline: the watchdog.
//!
//! A client names a context by the id the runtime answered it, found among
//! the caller's own — the caller its kernel-attested process — before
//! anything else is read; an object within it by its key, which the model's
//! tables check. A context of another client and one that never was are
//! refused alike, as stale.

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;

use tairix_abi::gpu::{
    encode_reply, GpuOp, GpuRequest, GpuStatus, GpuUsage, RegionSpan, GPU_ATTACHED_MAX,
    GPU_COPY_MAX, GPU_MAX_REPLY, GPU_REGION_MAX, GPU_REGION_MIN, MAX_CLIENT_ATTACHMENTS,
    MAX_CLIENT_CONTEXTS, MAX_CLIENT_EXPORTS,
};
use tairix_abi::reply::encode_status_reply;
use tairix_abi::{Errno, ProcId};
use tairix_collections::{IndexedHeap, Key};
use tairix_inline::ArrayVec;
use tairix_rt::sync::{Condvar, Mutex};
use tairix_spirv::{Admitted, Module, SpecValue, MAX_BINDINGS, MAX_MODULE_BYTES, MAX_SPECIALIZED};

use crate::binding::{Named, SetRequest};
use crate::command::{Command, Recorded};
use crate::hardware::ClientRegion;
use crate::host::{ExportId, Served};
use crate::memory::Charge;
use crate::model::{
    context_limit, BindSetLayoutKey, ContextKey, ImageKey, Request, TimelineKey, Watch,
};
use crate::pieced::Pieced;
use crate::render::OwnedRender;
use crate::requests::{Begun, Requests};
use crate::software::Spawn;
use crate::wire::ops::{self, ContextId, ExportToken, NAMED_BYTES};
use crate::wire::{
    put_error, put_info, put_submit_error, take_commands, take_name, Arrival, Body, Reader, Wire,
    Writer, LAYOUT_BINDING_BYTES,
};
use crate::{
    DeviceInfo, Error, ImageDesc, LayoutBinding, SubmitError, MAX_SUBMISSION_BUFFERS,
    MAX_SUBMISSION_COMMANDS, MAX_SUBMISSION_POINTS,
};

/// What the runtime asks of the channel it serves: its answers, its clients'
/// regions and exits, the randomness of an export token, and its own wake.
pub(crate) trait Channel: Send + Sync {
    /// Answer the call `ticket`; a caller gone meanwhile is no one to answer.
    fn reply(&self, ticket: u64, frame: &[u8]);
    /// Answer the question `ticket` of what the device has done, asked beside
    /// the channel; one who asked and is gone is no one to answer.
    fn tell(&self, ticket: u64, usage: Result<GpuUsage, Errno>);
    /// Map the region `client` granted as `grant`, refused unmapped where it
    /// is shorter than `least` or spans more pages than `most` does.
    fn map(
        &self,
        client: ProcId,
        grant: u64,
        least: usize,
        most: usize,
    ) -> Result<Arc<dyn Region>, Errno>;
    /// Be told when `client` exits.
    fn watch(&self, client: ProcId) -> Result<(), Errno>;
    /// Be told no longer.
    fn unwatch(&self, client: ProcId);
    /// A fresh export token, which no client can guess.
    fn token(&self) -> Result<ExportToken, Errno>;
    /// Rouse the serve loop: the device changed something a wait may be
    /// owed for.
    fn wake(&self);
}

/// A client's region, as the runtime maps it: shared with the client, which
/// may change it at any time, so the runtime copies out what it reads as a
/// description, and lends bytes only to a copy into or out of memory.
pub(crate) trait Region: Send + Sync {
    /// The region's byte length, fixed once it is mapped. Read without
    /// waiting on a copy holding the region.
    fn len(&self) -> usize;
    /// Lend `len` bytes at `at` to `copy`, which reads them in order, a piece
    /// at a time, told where among them each lies.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfRange`] past the region's end, and `copy`'s.
    fn lend(&self, at: usize, len: usize, copy: &mut Read<'_>) -> Result<(), Error>;
    /// Lend `len` bytes at `at` to `copy`, which writes them so.
    ///
    /// # Errors
    ///
    /// As [`Self::lend`].
    fn lend_mut(&self, at: usize, len: usize, copy: &mut Written<'_>) -> Result<(), Error>;
}

/// What reads lent bytes, and what writes them.
pub(crate) type Read<'c> = dyn FnMut(usize, &[u8]) -> Result<(), Error> + 'c;
pub(crate) type Written<'c> = dyn FnMut(usize, &mut [u8]) -> Result<(), Error> + 'c;

impl<T: AsMut<[u8]> + Send> Region for Pieced<T> {
    fn len(&self) -> usize {
        Self::len(self)
    }

    fn lend(&self, at: usize, len: usize, copy: &mut Read<'_>) -> Result<(), Error> {
        Self::lend(self, at, len, copy)
    }

    fn lend_mut(&self, at: usize, len: usize, copy: &mut Written<'_>) -> Result<(), Error> {
        Self::lend_mut(self, at, len, copy)
    }
}

/// A client with its region open.
struct Client {
    proc: ProcId,
    region: Arc<dyn Region>,
    contexts: Vec<ContextKey>,
    exports: usize,
    /// Its attachments, at most [`MAX_CLIENT_ATTACHMENTS`].
    attachments: Vec<Attached>,
    /// The id its next attachment takes.
    next_attachment: u32,
    /// Its requests admitted and not yet answered; its waits are not among
    /// them, as they are answered when its session ends.
    in_service: usize,
    session: Session,
}

/// Whether a client's calls are served.
#[derive(Clone, Copy)]
enum Session {
    Open,
    /// It exited, or closed with this `Close` to answer: its calls are
    /// refused, and the session ends once its last request in service is
    /// answered.
    Ending(Option<u64>),
}

impl Client {
    /// What its attachments make the server map: each whole grant, whatever
    /// extent it names.
    fn attached_bytes(&self) -> u64 {
        self.attachments
            .iter()
            .map(|attached| attached.charged)
            .sum()
    }
}

/// A region of a client's own it attached, and how many of its bytes.
struct Attached {
    id: u32,
    region: Arc<dyn Region>,
    len: usize,
    /// The bytes mapped for it, as charged when it was mapped: accounting
    /// under the server's lock never reaches into a region.
    charged: u64,
}

/// A wait the runtime holds for a client.
struct Waiter {
    ticket: u64,
    timeline: TimelineKey,
    value: u64,
    deadline: u64,
}

/// What a submission's uploads left for it to run.
#[derive(Default)]
struct Staged {
    /// What its client numbers it: what an earlier one left unsubmitted is none of it.
    submission: u32,
    buffers: Vec<Vec<Command>>,
    open: Vec<Command>,
    counted: usize,
    charges: Vec<Charge>,
}

/// A context a client holds.
struct Held {
    key: ContextKey,
    client: ProcId,
    staged: Staged,
    waits: Vec<Waiter>,
}

impl Held {
    /// What is staged for `submission`, and what was for another, to let go of without the
    /// runtime's lock.
    fn staged_for(&mut self, submission: u32) -> (&mut Staged, Option<Staged>) {
        let earlier = (self.staged.submission != submission).then(|| {
            let fresh = Staged {
                submission,
                ..Staged::default()
            };
            core::mem::replace(&mut self.staged, fresh)
        });
        (&mut self.staged, earlier)
    }

    /// Move each wait `settled` answers into `answers`, keeping the rest: the
    /// soonest timeout among those kept.
    fn settle(
        &mut self,
        answers: &mut Vec<(u64, Result<(), Error>)>,
        mut settled: impl FnMut(&Waiter) -> Option<Result<(), Error>>,
    ) -> Option<u64> {
        let mut soonest = None::<u64>;
        self.waits.retain(|waiter| {
            let Some(answer) = settled(waiter) else {
                soonest = Some(soonest.map_or(waiter.deadline, |at| at.min(waiter.deadline)));
                return true;
            };
            // Within the room the wait kept when it was taken.
            answers.push((waiter.ticket, answer));
            false
        });
        soonest
    }
}

/// An export token, the export it names, and whose it is.
struct Exported {
    token: ExportToken,
    export: ExportId,
    client: ProcId,
}

#[derive(Default)]
struct State {
    /// By process, ascending.
    clients: Vec<Client>,
    /// By the slot a context's key names.
    held: Vec<Option<Held>>,
    /// By token, ascending.
    exports: Vec<Exported>,
    /// By the slot a context's key names, the soonest timeout among the waits
    /// it holds: held from its first wait to its last, so what falls due is
    /// found among the contexts it is due in alone.
    timeouts: IndexedHeap<u64>,
    /// The waits the contexts hold, each with room for its answer in
    /// [`Server::answers`].
    waiting: usize,
}

/// A request a worker runs.
struct Job {
    ticket: u64,
    caller: ProcId,
    op: GpuOp,
    body: Body,
}

/// What a worker runs.
#[allow(
    clippy::large_enum_variant,
    reason = "a request carries its body inline, so queuing one allocates nothing, and requests are most of what workers run"
)]
enum Task {
    Request(Begun, Job),
    Own(Own),
}

/// The runtime's own work, no client's request.
enum Own {
    /// The contexts a client left as it exited or closed, destroyed off the
    /// loop, and the `Close` to answer once they are, where it closed.
    Teardown {
        contexts: Vec<ContextKey>,
        closed: Option<u64>,
    },
    /// The question asked as this ticket, of what the device has done.
    Usage(u64),
}

/// Whether what `op` takes grows with what its client asks past what one request
/// carries or copies ([`GPU_COPY_MAX`]), or with the work it has running: memory and
/// images are zeroed, by the device behind that work where the CPU does not reach them,
/// a module checked and a pipeline's programs compiled. Of a device that makes a context's
/// things `in_turn`, whatever it makes may wait behind those.
const fn takes_long(op: GpuOp, in_turn: bool) -> bool {
    match op {
        GpuOp::Allocate
        | GpuOp::CreateImage
        | GpuOp::CreateShaderModule
        | GpuOp::CreateComputePipeline
        | GpuOp::CreateRenderPipeline => true,
        GpuOp::CreateContext
        | GpuOp::MapClient
        | GpuOp::ImageRequirements
        | GpuOp::CreateView
        | GpuOp::CreateBufferView
        | GpuOp::CreateSampler
        | GpuOp::CreateBindSet => in_turn,
        _ => false,
    }
}

/// What waits for a worker.
#[derive(Default)]
struct Work {
    /// The runtime's own, which goes first: it gives back what a client left.
    own: VecDeque<Own>,
    requests: Requests<Job>,
    /// How many workers wait for a task: with none, waking one is a call to the kernel for
    /// nothing, as each looks again before it waits.
    parked: usize,
    closed: bool,
}

impl Work {
    /// The next task for a worker, begun.
    fn next(&mut self) -> Option<Task> {
        if let Some(own) = self.own.pop_front() {
            return Some(Task::Own(own));
        }
        let (begun, job) = self.requests.begin()?;
        Some(Task::Request(begun, job))
    }

    /// Whether a worker would find a task.
    fn ready(&self) -> bool {
        !self.own.is_empty() || self.requests.ready()
    }
}

/// What the model told the runtime of meanwhile.
#[derive(Default)]
struct Moved {
    changes: Vec<(ContextKey, Option<TimelineKey>)>,
    /// A change the list had no room for: every wait is looked at again.
    overflowed: bool,
}

/// The model's watcher: notes each change and rouses the loop, as it does for
/// a job due sooner than the deadline its wait is bounded by.
struct Watcher {
    moved: Mutex<Moved>,
    channel: Arc<dyn Channel>,
}

impl Watch for Watcher {
    fn moved(&self, context: ContextKey, timeline: Option<TimelineKey>) {
        {
            let mut moved = self.moved.lock();
            if moved.changes.try_reserve(1).is_ok() {
                moved.changes.push((context, timeline));
            } else {
                moved.overflowed = true;
            }
        }
        self.channel.wake();
    }

    fn sooner(&self) {
        self.channel.wake();
    }
}

/// The runtime: a device, the channel it is served on, and every client's
/// state.
pub(crate) struct Server {
    host: Arc<dyn Served>,
    channel: Arc<dyn Channel>,
    watcher: Arc<Watcher>,
    state: Mutex<State>,
    /// Empty but while answers go out, with room for one to every wait held,
    /// kept as each wait is taken: answering what settles never needs memory,
    /// so a loop short of it neither spins on a timeout nor loses an answer.
    /// Locked before `state`.
    answers: Mutex<Vec<(u64, Result<(), Error>)>>,
    work: Mutex<Work>,
    /// Rings a worker for each task queued.
    queued: Condvar,
    /// The most memory one context may be given: half the device's.
    ceiling: u64,
}

/// What an op answers: its body, or why it refused.
#[allow(
    clippy::large_enum_variant,
    reason = "the body is framed in place, and most ops answer one"
)]
enum Outcome {
    Done(Body),
    Refused(Error),
    SubmitRefused(SubmitError),
}

impl Outcome {
    /// What a wait answered `answer` sends.
    fn waited(answer: Result<(), Error>) -> Self {
        answer.map_or_else(Self::Refused, |()| none())
    }
}

impl Server {
    /// The runtime for the device `host`, served on `channel`.
    pub(crate) fn new(host: Arc<dyn Served>, channel: Arc<dyn Channel>) -> Arc<Self> {
        let ceiling = context_limit(host.info(), None) / 2;
        let watcher = Arc::new(Watcher {
            moved: Mutex::new(Moved::default()),
            channel: Arc::clone(&channel),
        });
        host.watch(Arc::clone(&watcher) as Arc<dyn Watch>);
        Arc::new(Self {
            host,
            channel,
            watcher,
            state: Mutex::new(State::default()),
            answers: Mutex::new(Vec::new()),
            work: Mutex::new(Work::default()),
            queued: Condvar::new(),
            ceiling,
        })
    }

    /// Start `count` workers on `threads`, answering how many started; with
    /// none, each request runs on the loop's own thread.
    pub(crate) fn start_workers(self: &Arc<Self>, threads: &dyn Spawn, count: usize) -> usize {
        self.work.lock().requests.share(count);
        let started = (0..count)
            .take_while(|_| {
                let server = Arc::clone(self);
                threads.spawn(alloc::boxed::Box::new(move || server.work_loop()))
            })
            .count();
        self.work.lock().requests.share(started);
        started
    }

    /// Stop the workers once the requests queued are run.
    #[cfg(test)]
    pub(crate) fn close(&self) {
        self.work.lock().closed = true;
        self.queued.notify_all();
    }

    fn work_loop(&self) {
        let mut on = None;
        loop {
            let task = {
                let mut work = self.work.lock();
                let ended = on.take();
                if let Some(begun) = ended {
                    work.requests.done(begun);
                }
                let task = loop {
                    if let Some(task) = work.next() {
                        break task;
                    }
                    if work.closed {
                        return;
                    }
                    work.parked += 1;
                    work = self.queued.wait(work);
                    work.parked -= 1;
                };
                // The end of one request may let two be begun, where its client and what
                // takes long both had their share.
                if ended.is_some() && work.parked > 0 && work.ready() {
                    self.queued.notify_one();
                }
                task
            };
            match task {
                Task::Request(begun, job) => {
                    on = Some(begun);
                    self.execute(&job);
                }
                Task::Own(own) => self.run_own(own),
            }
        }
    }

    fn run_own(&self, own: Own) {
        match own {
            Own::Teardown { contexts, closed } => self.tear_down(contexts, closed),
            Own::Usage(ticket) => self
                .channel
                .tell(ticket, self.host.usage().ok_or(Errno::NotSupported)),
        }
    }

    /// Queue what the runtime does of its own for the workers: handed back where the queue
    /// has no room for it.
    fn queue(&self, own: Own) -> Result<(), Own> {
        let parked = {
            let mut work = self.work.lock();
            if work.own.try_reserve(1).is_err() {
                return Err(own);
            }
            work.own.push_back(own);
            work.parked > 0
        };
        if parked {
            self.queued.notify_one();
        }
        Ok(())
    }

    /// Serve the call `ticket` from `caller`, whose frame is `frame`; with
    /// `workers` started, a request is queued for them.
    ///
    /// On the serve loop's own turn: a wait it holds is bounded by the
    /// timeout the loop's next [`Self::before_wait`] asks for.
    pub(crate) fn serve(&self, ticket: u64, caller: ProcId, frame: &[u8], workers: usize) {
        let request = match GpuRequest::decode(frame) {
            Ok(request) => request,
            Err(errno) => return self.refuse_call(ticket, errno),
        };
        match request.op {
            GpuOp::Open => return self.open(ticket, caller, request.body),
            GpuOp::Close => {
                self.channel.unwatch(caller);
                return self.client_exited(caller, Some(ticket), workers);
            }
            _ => {}
        }
        let waits = request.op == GpuOp::Wait;
        if !self.admit(caller, !waits) {
            return self.refuse(ticket, request.op, Errno::NotFound);
        }
        if waits {
            return self.wait(ticket, caller, request.body);
        }
        let mut body = Body::new();
        if body.try_extend_from_slice(request.body).is_err() {
            self.refuse(ticket, request.op, Errno::LengthOutOfRange);
            return self.finished(caller);
        }
        let job = Job {
            ticket,
            caller,
            op: request.op,
            body,
        };
        if workers == 0 {
            return self.execute(&job);
        }
        let long = takes_long(job.op, self.host.makes_in_turn());
        let (queued, parked) = {
            let mut work = self.work.lock();
            let queued = work.requests.push(caller, long, job).is_ok();
            (queued, work.parked > 0)
        };
        if !queued {
            // Never run here instead: the loop never waits on the device.
            self.refuse(ticket, request.op, Errno::OutOfMemory);
            self.finished(caller);
        } else if parked {
            self.queued.notify_one();
        }
    }

    /// Answer the question `ticket` of what the device has done: by a worker,
    /// with `workers` started, as its clocks may be another process's to tell.
    pub(crate) fn tell(&self, ticket: u64, workers: usize) {
        if workers == 0 {
            return self.run_own(Own::Usage(ticket));
        }
        if self.queue(Own::Usage(ticket)).is_err() {
            self.channel.tell(ticket, Err(Errno::OutOfMemory));
        }
    }

    /// Whether `caller`'s session is open to a call; a request admitted, as
    /// `counted`, is in service until [`Self::finished`].
    fn admit(&self, caller: ProcId, counted: bool) -> bool {
        let mut state = self.state.lock();
        let Some(client) = client_of_mut(&mut state, caller) else {
            return false;
        };
        if matches!(client.session, Session::Ending(_)) {
            return false;
        }
        if counted {
            client.in_service += 1;
        }
        true
    }

    /// A request of `caller`'s was answered: the last in service of an
    /// ending session ends it, here.
    fn finished(&self, caller: ProcId) {
        let ended = {
            let mut state = self.state.lock();
            let Ok(at) = state
                .clients
                .binary_search_by_key(&caller, |client| client.proc)
            else {
                return;
            };
            let Some(client) = state.clients.get_mut(at) else {
                return;
            };
            client.in_service -= 1;
            match client.session {
                Session::Ending(closed) if client.in_service == 0 => {
                    (end_session(&mut state, at), closed)
                }
                _ => return,
            }
        };
        let (client, closed) = ended;
        let contexts = self.let_waits_go(client);
        self.tear_down(contexts, closed);
    }

    fn open(&self, ticket: u64, caller: ProcId, body: &[u8]) {
        let refuse = |errno| self.refuse(ticket, GpuOp::Open, errno);
        let Ok(open) = decode::<ops::Open>(body) else {
            return refuse(Errno::BadMagic);
        };
        if self.client_region(caller).is_some() {
            return refuse(Errno::Busy);
        }
        let region = match self
            .channel
            .map(caller, open.grant, GPU_REGION_MIN, GPU_REGION_MAX)
        {
            Ok(region) => region,
            Err(errno) => return refuse(errno),
        };
        // Answered only once its exit is watched: one already gone, or one
        // that cannot be watched, holds nothing.
        if let Err(errno) = self.channel.watch(caller) {
            return refuse(errno);
        }
        let mut state = self.state.lock();
        let Err(at) = state
            .clients
            .binary_search_by_key(&caller, |client| client.proc)
        else {
            drop(state);
            return refuse(Errno::Busy);
        };
        if state.clients.try_reserve(1).is_err() {
            drop(state);
            self.channel.unwatch(caller);
            return refuse(Errno::OutOfMemory);
        }
        state.clients.insert(
            at,
            Client {
                proc: caller,
                region,
                contexts: Vec::new(),
                exports: 0,
                attachments: Vec::new(),
                next_attachment: 1,
                in_service: 0,
                session: Session::Open,
            },
        );
        drop(state);
        self.answer(ticket, GpuOp::Open, none());
    }

    /// End `client`'s session: it exited, or closed with the `Close` sent as
    /// `closed`. Its calls are refused from now on, those no worker has begun
    /// among them; once the rest are answered, its waits are answered as
    /// destroyed, its export tokens dropped and its contexts destroyed — by a
    /// worker, with `workers` started — and then its `Close`, so all it held is
    /// gone by the answer. A `Close` while it ends is refused `Busy`.
    pub(crate) fn client_exited(&self, client: ProcId, closed: Option<u64>, workers: usize) {
        {
            let mut state = self.state.lock();
            let Some(record) = client_of_mut(&mut state, client) else {
                drop(state);
                return self.tear_down(Vec::new(), closed);
            };
            if let Session::Ending(_) = record.session {
                drop(state);
                if let Some(ticket) = closed {
                    self.refuse(ticket, GpuOp::Close, Errno::Busy);
                }
                return;
            }
            record.session = Session::Ending(closed);
        }
        let mut withdrawn = 0;
        let left = self.work.lock().requests.leave(client);
        for job in left {
            self.refuse(job.ticket, job.op, Errno::NotFound);
            withdrawn += 1;
        }
        let ended = {
            let mut state = self.state.lock();
            let Ok(at) = state
                .clients
                .binary_search_by_key(&client, |held| held.proc)
            else {
                // The last a worker was on ended it meanwhile.
                return;
            };
            let Some(record) = state.clients.get_mut(at) else {
                return;
            };
            record.in_service -= withdrawn;
            if record.in_service > 0 {
                return;
            }
            end_session(&mut state, at)
        };
        let contexts = self.let_waits_go(ended);
        // Nothing to destroy is run here, and an exit is never refused: with
        // no room to queue it, it runs here too.
        let ours = workers == 0 || contexts.is_empty();
        let teardown = Own::Teardown { contexts, closed };
        let unqueued = if ours {
            Err(teardown)
        } else {
            self.queue(teardown)
        };
        if let Err(teardown) = unqueued {
            self.run_own(teardown);
        }
    }

    /// Answer the waits held on the contexts of `client`, whose session
    /// ended, as destroyed, their records gone with them: its contexts, to
    /// destroy. What else it held goes here, without the runtime's lock.
    fn let_waits_go(&self, client: Client) -> Vec<ContextKey> {
        let Client { contexts, .. } = client;
        for &context in &contexts {
            // A context destroyed meanwhile may have left its slot to another.
            let held = {
                let mut state = self.state.lock();
                let index = context.slot().index();
                let slot = state.held.get_mut(index);
                let held = slot
                    .filter(|slot| slot.as_ref().is_some_and(|held| held.key == context))
                    .and_then(Option::take);
                if let Some(held) = &held {
                    state.waiting -= held.waits.len();
                    state.timeouts.remove(index);
                }
                held
            };
            for waiter in held.into_iter().flat_map(|held| held.waits) {
                self.answer(
                    waiter.ticket,
                    GpuOp::Wait,
                    Outcome::Refused(Error::Destroyed),
                );
            }
        }
        contexts
    }

    /// Destroy the contexts a client left, then answer its `Close`, where it
    /// closed: all it held is gone by the answer.
    fn tear_down(&self, contexts: Vec<ContextKey>, closed: Option<u64>) {
        for context in contexts {
            self.host.destroy_context(context);
        }
        if let Some(ticket) = closed {
            self.answer(ticket, GpuOp::Close, none());
        }
    }

    /// How many waits the runtime holds.
    #[cfg(test)]
    pub(crate) fn waiting(&self) -> usize {
        let state = self.state.lock();
        state
            .held
            .iter()
            .flatten()
            .map(|held| held.waits.len())
            .sum()
    }

    /// The waits the runtime counts, and how many answers its room holds.
    #[cfg(test)]
    pub(crate) fn answer_room(&self) -> (usize, usize) {
        let answers = self.answers.lock();
        (self.state.lock().waiting, answers.capacity())
    }

    /// When the loop must next look: the soonest wait's timeout or job's
    /// deadline, on the device's clock.
    pub(crate) fn deadline(&self) -> Option<u64> {
        let waits = self
            .state
            .lock()
            .timeouts
            .peek()
            .map(|(_, soonest)| soonest);
        match (waits, self.host.earliest_deadline()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (one, other) => one.or(other),
        }
    }

    /// Answer what fell due by `now`: overrunning jobs, then timed-out waits.
    /// A wait whose value has landed or whose context has ended is answered
    /// with that, never as timed out, though the change that settled it is
    /// still to be looked at: the loss an overrun makes lands first.
    pub(crate) fn expire(&self, now: u64) {
        self.host.expire(now);
        let mut answers = self.answers.lock();
        {
            let mut state = self.state.lock();
            let State {
                held,
                timeouts,
                waiting,
                ..
            } = &mut *state;
            while let Some((slot, soonest)) = timeouts.peek() {
                if soonest > now {
                    break;
                }
                let Some(context) = held.get_mut(slot).and_then(Option::as_mut) else {
                    timeouts.remove(slot);
                    continue;
                };
                let key = context.key;
                let kept = context.settle(&mut answers, |waiter| {
                    (waiter.deadline <= now).then(|| {
                        match self.host.reached(key, waiter.timeline, waiter.value) {
                            Ok(false) => Err(Error::TimedOut),
                            reached => reached.map(drop),
                        }
                    })
                });
                keep_soonest(timeouts, slot, kept);
            }
            *waiting -= answers.len();
        }
        for (ticket, answer) in answers.drain(..) {
            self.answer(ticket, GpuOp::Wait, Outcome::waited(answer));
        }
    }

    /// Answer what has fallen due, then how long the loop may wait before
    /// more falls due, where any is to: asked every turn, so a channel that
    /// is never quiet long enough for a wait to time out still answers what
    /// falls due.
    pub(crate) fn before_wait(&self) -> Option<u64> {
        let now = self.host.now();
        let due = self.deadline()?;
        if due > now {
            return Some(due - now);
        }
        self.expire(now);
        let next = self.deadline()?;
        Some(next.saturating_sub(self.host.now()))
    }

    /// Answer every wait the model's changes since the last look settled.
    pub(crate) fn moved(&self) {
        let Moved {
            changes,
            overflowed,
        } = core::mem::take(&mut *self.watcher.moved.lock());
        let mut answers = self.answers.lock();
        {
            let mut state = self.state.lock();
            let State {
                held,
                timeouts,
                waiting,
                ..
            } = &mut *state;
            let mut look = |context: &mut Held, timeline: Option<TimelineKey>| {
                let key = context.key;
                let kept = context.settle(&mut answers, |waiter| {
                    if timeline.is_some_and(|moved| moved != waiter.timeline) {
                        return None;
                    }
                    match self.host.reached(key, waiter.timeline, waiter.value) {
                        Ok(false) => None,
                        Ok(true) => Some(Ok(())),
                        Err(error) => Some(Err(error)),
                    }
                });
                keep_soonest(timeouts, key.slot().index(), kept);
            };
            if overflowed {
                for context in held.iter_mut().flatten() {
                    look(context, None);
                }
            }
            for (key, timeline) in changes {
                if let Some(Some(context)) = held.get_mut(key.slot().index()) {
                    if context.key == key {
                        look(context, timeline);
                    }
                }
            }
            *waiting -= answers.len();
        }
        for (ticket, answer) in answers.drain(..) {
            self.answer(ticket, GpuOp::Wait, Outcome::waited(answer));
        }
    }

    fn wait(&self, ticket: u64, caller: ProcId, body: &[u8]) {
        let Ok(wait) = decode::<ops::Wait>(body) else {
            return self.answer(ticket, GpuOp::Wait, Outcome::Refused(Error::Malformed));
        };
        let deadline = self
            .host
            .now()
            .saturating_add(wait.timeout.saturating_total_nanos());
        let mut answers = self.answers.lock();
        let mut state = self.state.lock();
        let State {
            held,
            timeouts,
            waiting,
            ..
        } = &mut *state;
        let Some(context) = held_in(held, caller, wait.context) else {
            drop(state);
            drop(answers);
            return self.answer(ticket, GpuOp::Wait, Outcome::Refused(Error::Stale));
        };
        let slot = context.key.slot().index();
        let soonest = timeouts.get(slot).map_or(deadline, |at| at.min(deadline));
        // Looked at under the runtime's lock, so a change landing after it is
        // seen by the next look at the waits it now joins.
        let outcome = match self.host.reached(context.key, wait.timeline, wait.value) {
            Ok(false)
                if answers.try_reserve(waiting.saturating_add(1)).is_ok()
                    && context.waits.try_reserve(1).is_ok()
                    && timeouts.try_insert(slot, soonest).is_ok() =>
            {
                context.waits.push(Waiter {
                    ticket,
                    timeline: wait.timeline,
                    value: wait.value,
                    deadline,
                });
                *waiting += 1;
                None
            }
            Ok(false) => Some(Outcome::Refused(Error::OutOfMemory)),
            Ok(true) => Some(none()),
            Err(error) => Some(Outcome::Refused(error)),
        };
        drop(state);
        drop(answers);
        if let Some(outcome) = outcome {
            self.answer(ticket, GpuOp::Wait, outcome);
        }
    }

    fn execute(&self, job: &Job) {
        let outcome = match self.run(job) {
            Ok(outcome) => outcome,
            Err(error) => Outcome::Refused(error),
        };
        self.answer(job.ticket, job.op, outcome);
        self.finished(job.caller);
    }

    fn run(&self, job: &Job) -> Result<Outcome, Error> {
        match job.op {
            GpuOp::Info
            | GpuOp::CreateContext
            | GpuOp::DestroyContext
            | GpuOp::Status
            | GpuOp::MemoryUsed
            | GpuOp::Release => self.run_device(job),
            GpuOp::Allocate
            | GpuOp::MapClient
            | GpuOp::Write
            | GpuOp::Read
            | GpuOp::Export
            | GpuOp::Import
            | GpuOp::DropExport
            | GpuOp::CreateBuffer => self.run_memory(job),
            GpuOp::CreateTimeline
            | GpuOp::TimelineValue
            | GpuOp::Signal
            | GpuOp::Reached
            | GpuOp::Upload
            | GpuOp::Submit
            | GpuOp::Discard => self.run_work(job),
            GpuOp::CreateBindSetLayout
            | GpuOp::CreatePipelineLayout
            | GpuOp::CreateShaderModule
            | GpuOp::CreateComputePipeline
            | GpuOp::CreateRenderPipeline => self.run_described(job),
            GpuOp::Attach | GpuOp::Detach | GpuOp::ReadInto | GpuOp::WriteFrom => {
                self.run_attachment(job)
            }
            GpuOp::Open | GpuOp::Close | GpuOp::Wait => Err(Error::Malformed),
            _ => self.run_object(job),
        }
    }

    /// Run a request for the device's description and its contexts.
    fn run_device(&self, job: &Job) -> Result<Outcome, Error> {
        let caller = job.caller;
        let body = &job.body[..];
        Ok(match job.op {
            GpuOp::Info => {
                let ops::Spanned { span } = decode(body)?;
                let mut bytes = Vec::new();
                put_info(&mut Writer::new(&mut bytes), self.host.info())?;
                let len = u32::try_from(bytes.len()).map_err(|_| Error::TooLarge)?;
                if len > span.len {
                    return Err(Error::TooLarge);
                }
                self.write_region(caller, span, &bytes)?;
                done(&ops::Written { len })?
            }
            GpuOp::CreateContext => {
                let ops::CreateContext { memory_limit } = decode(body)?;
                done(&ops::OfContext {
                    context: self.create_context(caller, memory_limit)?,
                })?
            }
            GpuOp::DestroyContext => {
                let ops::OfContext { context } = decode(body)?;
                self.destroy_context(caller, context)?;
                none()
            }
            GpuOp::Status => {
                let ops::OfContext { context } = decode(body)?;
                self.host.status(self.context(caller, context)?)?;
                none()
            }
            GpuOp::MemoryUsed => {
                let ops::OfContext { context } = decode(body)?;
                let used = self.host.memory_used(self.context(caller, context)?);
                done(&ops::Used { used })?
            }
            GpuOp::Release => {
                let ops::Release { context, object } = decode(body)?;
                self.host.release(self.context(caller, context)?, object);
                none()
            }
            _ => return Err(Error::Malformed),
        })
    }

    /// Run a request for memory and buffers.
    fn run_memory(&self, job: &Job) -> Result<Outcome, Error> {
        let caller = job.caller;
        let body = &job.body[..];
        Ok(match job.op {
            GpuOp::Allocate => {
                let ops::Allocate { context, desc } = decode(body)?;
                let key = self.host.allocate(self.context(caller, context)?, &desc)?;
                done(&ops::Made::of(key))?
            }
            GpuOp::MapClient => {
                let ops::MapClient {
                    context,
                    grant,
                    len,
                } = decode(body)?;
                let region = ClientRegion {
                    client: caller,
                    grant,
                };
                let key = self
                    .host
                    .map_granted(self.context(caller, context)?, region, len)?;
                done(&ops::Made::of(key))?
            }
            GpuOp::Write => {
                let access: ops::HostAccess = decode(body)?;
                let key = self.context(caller, access.context)?;
                let region = self.client_region(caller).ok_or(Error::Stale)?;
                let range = lying(crossing(access.span)?, &*region)?;
                region.lend(range.start, range.len(), &mut |at, bytes| {
                    let offset = past(access.offset, at)?;
                    self.host.write(key, access.allocation, offset, bytes)
                })?;
                none()
            }
            GpuOp::Read => {
                let access: ops::HostAccess = decode(body)?;
                let key = self.context(caller, access.context)?;
                let region = self.client_region(caller).ok_or(Error::Stale)?;
                let range = lying(crossing(access.span)?, &*region)?;
                region.lend_mut(range.start, range.len(), &mut |at, bytes| {
                    let offset = past(access.offset, at)?;
                    self.host.read(key, access.allocation, offset, bytes)
                })?;
                none()
            }
            GpuOp::Export => {
                let ops::Export {
                    context,
                    allocation,
                } = decode(body)?;
                done(&ops::Token {
                    token: self.export(caller, context, allocation)?,
                })?
            }
            GpuOp::Import => {
                let ops::Import { context, token } = decode(body)?;
                let key = self.context(caller, context)?;
                let export = self.take_export(token).ok_or(Error::Stale)?;
                let imported = self.host.import(key, export)?;
                done(&ops::Imported {
                    allocation: imported.allocation,
                    desc: imported.desc,
                })?
            }
            GpuOp::DropExport => {
                let ops::Token { token } = decode(body)?;
                if let Some(export) = self.take_export(token) {
                    self.host.drop_export(export);
                }
                none()
            }
            GpuOp::CreateBuffer => {
                let ops::CreateBuffer {
                    context,
                    allocation,
                    desc,
                } = decode(body)?;
                let key =
                    self.host
                        .create_buffer(self.context(caller, context)?, allocation, &desc)?;
                done(&ops::Made::of(key))?
            }
            _ => return Err(Error::Malformed),
        })
    }

    /// Run a request for timelines and work.
    fn run_work(&self, job: &Job) -> Result<Outcome, Error> {
        let caller = job.caller;
        let body = &job.body[..];
        Ok(match job.op {
            GpuOp::CreateTimeline => {
                let ops::CreateTimeline { context, initial } = decode(body)?;
                let key = self
                    .host
                    .create_timeline(self.context(caller, context)?, initial)?;
                done(&ops::Made::of(key))?
            }
            GpuOp::TimelineValue => {
                let ops::OfTimeline { context, timeline } = decode(body)?;
                let value = self
                    .host
                    .timeline_value(self.context(caller, context)?, timeline)?;
                done(&ops::Value { value })?
            }
            GpuOp::Signal => {
                let ops::AtValue {
                    context,
                    timeline,
                    value,
                } = decode(body)?;
                self.host
                    .signal(self.context(caller, context)?, timeline, value)?;
                none()
            }
            GpuOp::Reached => {
                let ops::AtValue {
                    context,
                    timeline,
                    value,
                } = decode(body)?;
                let truth = self
                    .host
                    .reached(self.context(caller, context)?, timeline, value)?;
                done(&ops::Truth { truth })?
            }
            GpuOp::Upload => {
                let upload: ops::Upload = decode(body)?;
                self.upload(caller, &upload)?;
                none()
            }
            GpuOp::Submit => {
                let submit: ops::Submit = decode(body)?;
                match self.submit(caller, &submit)? {
                    Ok(fence) => done(&fence)?,
                    Err(refused) => Outcome::SubmitRefused(refused),
                }
            }
            GpuOp::Discard => {
                let ops::OfContext { context } = decode(body)?;
                let staged = {
                    let mut state = self.state.lock();
                    let held = held_mut(&mut state, caller, context).ok_or(Error::Stale)?;
                    core::mem::take(&mut held.staged)
                };
                drop(staged);
                none()
            }
            _ => return Err(Error::Malformed),
        })
    }

    /// Run a request for the objects pipelines are made of.
    fn run_object(&self, job: &Job) -> Result<Outcome, Error> {
        let caller = job.caller;
        let body = &job.body[..];
        Ok(match job.op {
            GpuOp::CreateBindSet => {
                let ops::CreateBindSet {
                    context,
                    layout,
                    span,
                } = decode(body)?;
                let key = self.context(caller, context)?;
                let bytes = self.read_region(caller, span, set_bytes(self.host.info()))?;
                done(&ops::Made::of(self.create_bind_set(key, layout, &bytes)?))?
            }
            GpuOp::ImageRequirements => {
                let ops::ImageRequirements { context, desc } = decode(body)?;
                let requirements = self
                    .host
                    .image_requirements(self.context(caller, context)?, &desc)?;
                done(&ops::Requirements { requirements })?
            }
            GpuOp::CreateImage => {
                let ops::CreateImage {
                    context,
                    allocation,
                    offset,
                    desc,
                } = decode(body)?;
                let key = self.host.create_image(
                    self.context(caller, context)?,
                    (allocation, offset),
                    &desc,
                )?;
                done(&ops::Made::of(key))?
            }
            GpuOp::CreateView => {
                let ops::CreateView {
                    context,
                    image,
                    desc,
                } = decode(body)?;
                let key = self
                    .host
                    .create_view(self.context(caller, context)?, image, &desc)?;
                done(&ops::Made::of(key))?
            }
            GpuOp::CreateBufferView => {
                let ops::CreateBufferView {
                    context,
                    buffer,
                    desc,
                } = decode(body)?;
                let key =
                    self.host
                        .create_buffer_view(self.context(caller, context)?, buffer, &desc)?;
                done(&ops::Made::of(key))?
            }
            GpuOp::CreateSampler => {
                let ops::CreateSampler { context, desc } = decode(body)?;
                let key = self
                    .host
                    .create_sampler(self.context(caller, context)?, &desc)?;
                done(&ops::Made::of(key))?
            }
            _ => return Err(Error::Malformed),
        })
    }

    /// Run a request for an object whose description lies in the region.
    fn run_described(&self, job: &Job) -> Result<Outcome, Error> {
        let caller = job.caller;
        let body = &job.body[..];
        Ok(match job.op {
            GpuOp::CreateBindSetLayout => {
                let ops::Described { context, span } = decode(body)?;
                let key = self.context(caller, context)?;
                let bytes = self.read_region(caller, span, LAYOUT_BYTES)?;
                let mut reader = Reader::new(&bytes);
                let bindings: Vec<LayoutBinding> = reader.list(MAX_BINDINGS, Wire::take)?;
                reader.finish()?;
                done(&ops::Made::of(
                    self.host.create_bind_set_layout(key, &bindings)?,
                ))?
            }
            GpuOp::CreatePipelineLayout => {
                let ops::CreatePipelineLayout {
                    context,
                    push_constants,
                    span,
                } = decode(body)?;
                let key = self.context(caller, context)?;
                let bytes = self.read_region(caller, span, sets_bytes(self.host.info()))?;
                let mut reader = Reader::new(&bytes);
                let most = self.host.info().limits.max_bind_sets as usize;
                let sets: Vec<BindSetLayoutKey> = reader.list(most, Wire::take)?;
                reader.finish()?;
                done(&ops::Made::of(self.host.create_pipeline_layout(
                    key,
                    &sets,
                    push_constants,
                )?))?
            }
            GpuOp::CreateShaderModule => {
                let ops::Described { context, span } = decode(body)?;
                let key = self.context(caller, context)?;
                let bytes = self.read_region(caller, span, MAX_MODULE_BYTES)?;
                // Admitted again where it arrives: the client's admission is
                // not the device's.
                let module = Module::decode(&bytes).map_err(|_| Error::Malformed)?;
                let admitted = Admitted::new(module).map_err(|_| Error::Malformed)?;
                let admitted = crate::shared(admitted)?;
                done(&ops::Made::of(
                    self.host.create_shader_module(key, &admitted)?,
                ))?
            }
            GpuOp::CreateComputePipeline => {
                let ops::CreateComputePipeline {
                    context,
                    module,
                    layout,
                    span,
                } = decode(body)?;
                let key = self.context(caller, context)?;
                let bytes = self.read_region(caller, span, GPU_REGION_MAX)?;
                let mut reader = Reader::new(&bytes);
                let entry = take_name(&mut reader)?;
                let specialization: Vec<SpecValue> = reader.list(MAX_SPECIALIZED, Wire::take)?;
                reader.finish()?;
                done(&ops::Made::of(self.host.create_compute_pipeline(
                    key,
                    (module, &entry, &specialization),
                    layout,
                )?))?
            }
            GpuOp::CreateRenderPipeline => {
                let ops::Described { context, span } = decode(body)?;
                let key = self.context(caller, context)?;
                let bytes = self.read_region(caller, span, GPU_REGION_MAX)?;
                let mut reader = Reader::new(&bytes);
                let owned = OwnedRender::take(&mut reader)?;
                reader.finish()?;
                let made =
                    owned.with_request(|request| self.host.create_render_pipeline(key, request))?;
                done(&ops::Made::of(made))?
            }
            _ => return Err(Error::Malformed),
        })
    }

    /// Answer `ticket`'s op with `outcome`.
    /// Framed in place, so answering takes no memory, whatever the outcome.
    fn answer(&self, ticket: u64, op: GpuOp, outcome: Outcome) {
        let mut detail = Body::new();
        let status = match outcome {
            Outcome::Done(body) => {
                detail = body;
                Ok(GpuStatus::Ok)
            }
            Outcome::Refused(error) => {
                put_error(&mut Writer::body(&mut detail), error).map(GpuStatus::Device)
            }
            Outcome::SubmitRefused(refused) => {
                put_submit_error(&mut Writer::body(&mut detail), refused).map(GpuStatus::Device)
            }
        };
        // Every refusal's detail fits a body; a reply never names a detail it
        // does not carry.
        let Ok(status) = status else {
            return self.refuse(ticket, op, Errno::LengthOutOfRange);
        };
        let mut frame = [0u8; GPU_MAX_REPLY];
        if let Ok(len) = encode_reply(op, status, &detail, &mut frame) {
            self.channel.reply(ticket, &frame[..len]);
        }
    }

    /// Refuse the call `ticket` in the shared status frame, having no op to
    /// name: a frame that does not decode, or a caller the kernel could not
    /// attest.
    pub(crate) fn refuse_call(&self, ticket: u64, errno: Errno) {
        self.channel.reply(ticket, &encode_status_reply(Err(errno)));
    }

    fn refuse(&self, ticket: u64, op: GpuOp, errno: Errno) {
        let mut frame = [0u8; GPU_MAX_REPLY];
        if let Ok(len) = encode_reply(op, GpuStatus::Refused(errno), &[], &mut frame) {
            self.channel.reply(ticket, &frame[..len]);
        }
    }

    /// Run a request for a region of the client's own: attach it, let it
    /// go, or copy host-visible memory into or out of it.
    fn run_attachment(&self, job: &Job) -> Result<Outcome, Error> {
        let caller = job.caller;
        let body = &job.body[..];
        Ok(match job.op {
            GpuOp::Attach => {
                let ops::Attach { grant, len } = decode(body)?;
                done(&ops::Attached {
                    attachment: self.attach(caller, grant, len)?,
                })?
            }
            GpuOp::Detach => {
                let ops::Attached { attachment } = decode(body)?;
                self.detach(caller, attachment)?;
                none()
            }
            GpuOp::ReadInto | GpuOp::WriteFrom => {
                let transfer: ops::Transfer = decode(body)?;
                let key = self.context(caller, transfer.context)?;
                let (region, extent) = self.attachment(caller, transfer.attachment)?;
                let at = usize::try_from(transfer.at).map_err(|_| Error::OutOfRange)?;
                let len = usize::try_from(transfer.len).map_err(|_| Error::OutOfRange)?;
                if at.checked_add(len).is_none_or(|end| end > extent) {
                    return Err(Error::OutOfRange);
                }
                if len > GPU_COPY_MAX {
                    return Err(Error::TooLarge);
                }
                let (allocation, offset) = (transfer.allocation, transfer.offset);
                if job.op == GpuOp::ReadInto {
                    region.lend_mut(at, len, &mut |at, bytes| {
                        self.host.read(key, allocation, past(offset, at)?, bytes)
                    })?;
                } else {
                    region.lend(at, len, &mut |at, bytes| {
                        self.host.write(key, allocation, past(offset, at)?, bytes)
                    })?;
                }
                none()
            }
            _ => return Err(Error::Malformed),
        })
    }

    /// Map `len` bytes of the region `caller` granted as `grant`, within its
    /// bounds, answering the attachment's id.
    fn attach(&self, caller: ProcId, grant: u64, len: u64) -> Result<u32, Error> {
        if len == 0 {
            return Err(Error::Empty);
        }
        let extent = usize::try_from(len).map_err(|_| Error::TooLarge)?;
        let fits = |client: &Client, mapped: u64| {
            if client.attachments.len() >= MAX_CLIENT_ATTACHMENTS {
                return Err(Error::TooMany);
            }
            match client.attached_bytes().checked_add(mapped) {
                Some(total) if total <= GPU_ATTACHED_MAX => Ok(()),
                _ => Err(Error::TooLarge),
            }
        };
        {
            let state = self.state.lock();
            fits(client_of(&state, caller).ok_or(Error::Stale)?, len)?;
        }
        let region = self
            .channel
            .map(caller, grant, extent, extent)
            .map_err(attach_refusal)?;
        let mapped = region.len() as u64;
        let mut state = self.state.lock();
        let client = client_of_mut(&mut state, caller).ok_or(Error::Stale)?;
        // Charged the whole pages it maps; and another worker may have
        // attached for it while the grant was mapped.
        fits(client, mapped)?;
        client
            .attachments
            .try_reserve(1)
            .map_err(|_| Error::OutOfMemory)?;
        let mut id = client.next_attachment;
        while id == 0 || client.attachments.iter().any(|held| held.id == id) {
            id = id.wrapping_add(1);
        }
        client.next_attachment = id.wrapping_add(1);
        client.attachments.push(Attached {
            id,
            region,
            len: extent,
            charged: mapped,
        });
        Ok(id)
    }

    /// Let `caller`'s attachment `id` go: its mapping goes once no copy holds
    /// it.
    fn detach(&self, caller: ProcId, id: u32) -> Result<(), Error> {
        let mut state = self.state.lock();
        let client = client_of_mut(&mut state, caller).ok_or(Error::Stale)?;
        let at = client
            .attachments
            .iter()
            .position(|held| held.id == id)
            .ok_or(Error::Stale)?;
        drop(client.attachments.swap_remove(at));
        Ok(())
    }

    /// `caller`'s attachment `id` and how many of its bytes it attached.
    fn attachment(&self, caller: ProcId, id: u32) -> Result<(Arc<dyn Region>, usize), Error> {
        let state = self.state.lock();
        client_of(&state, caller)
            .and_then(|client| client.attachments.iter().find(|held| held.id == id))
            .map(|held| (Arc::clone(&held.region), held.len))
            .ok_or(Error::Stale)
    }

    fn client_region(&self, caller: ProcId) -> Option<Arc<dyn Region>> {
        let state = self.state.lock();
        client_of(&state, caller).map(|client| Arc::clone(&client.region))
    }

    /// The context `id` names among `caller`'s own.
    fn context(&self, caller: ProcId, id: ContextId) -> Result<ContextKey, Error> {
        let mut state = self.state.lock();
        held_mut(&mut state, caller, id)
            .map(|held| held.key)
            .ok_or(Error::Stale)
    }

    /// A copy of the bytes `caller` put in `span` of its region, refused past `most`: as
    /// many as one request carries, or as describe what it asks for.
    fn read_region(&self, caller: ProcId, span: RegionSpan, most: usize) -> Result<Vec<u8>, Error> {
        if span.len as usize > most {
            return Err(Error::TooLarge);
        }
        let region = self.client_region(caller).ok_or(Error::Stale)?;
        let range = lying(span, &*region)?;
        let mut bytes = tairix_util::fallible::zeroed(range.len()).ok_or(Error::OutOfMemory)?;
        region.lend(range.start, range.len(), &mut |at, from| {
            let to = bytes.get_mut(at..at + from.len());
            to.ok_or(Error::OutOfRange)?.copy_from_slice(from);
            Ok(())
        })?;
        Ok(bytes)
    }

    fn write_region(&self, caller: ProcId, span: RegionSpan, bytes: &[u8]) -> Result<(), Error> {
        let region = self.client_region(caller).ok_or(Error::Stale)?;
        let range = lying(span, &*region)?;
        if bytes.len() > range.len() {
            return Err(Error::TooLarge);
        }
        region.lend_mut(range.start, bytes.len(), &mut |at, to| {
            let from = bytes.get(at..at + to.len()).ok_or(Error::OutOfRange)?;
            to.copy_from_slice(from);
            Ok(())
        })
    }

    fn create_context(&self, caller: ProcId, limit: Option<u64>) -> Result<ContextId, Error> {
        {
            let state = self.state.lock();
            let client = client_of(&state, caller).ok_or(Error::Stale)?;
            if client.contexts.len() >= MAX_CLIENT_CONTEXTS {
                return Err(Error::TooMany);
            }
        }
        let limit = Some(limit.unwrap_or(self.ceiling).min(self.ceiling));
        let key = self.host.create_context(limit)?;
        let filed = (|| {
            let mut state = self.state.lock();
            let index = key.slot().index();
            let more = (index + 1).saturating_sub(state.held.len());
            state
                .held
                .try_reserve(more)
                .map_err(|_| Error::OutOfMemory)?;
            // So holding its waits' timeout never needs memory.
            state
                .timeouts
                .try_reserve_slot(index)
                .map_err(|_| Error::OutOfMemory)?;
            if state.held.len() <= index {
                state.held.resize_with(index + 1, || None);
            }
            let client = client_of_mut(&mut state, caller).ok_or(Error::Stale)?;
            // Two requests at once may both have passed the look above.
            if client.contexts.len() >= MAX_CLIENT_CONTEXTS {
                return Err(Error::TooMany);
            }
            client
                .contexts
                .try_reserve(1)
                .map_err(|_| Error::OutOfMemory)?;
            client.contexts.push(key);
            if let Some(slot) = state.held.get_mut(index) {
                *slot = Some(Held {
                    key,
                    client: caller,
                    staged: Staged::default(),
                    waits: Vec::new(),
                });
            }
            Ok(())
        })();
        match filed {
            Ok(()) => Ok(key.slot().to_bits()),
            Err(error) => {
                self.host.destroy_context(key);
                Err(error)
            }
        }
    }

    fn destroy_context(&self, caller: ProcId, id: ContextId) -> Result<(), Error> {
        let (key, waits) = {
            let mut state = self.state.lock();
            let held = held_mut(&mut state, caller, id).ok_or(Error::Stale)?;
            let key = held.key;
            let waits = core::mem::take(&mut held.waits);
            state.waiting -= waits.len();
            if let Some(slot) = state.held.get_mut(key.slot().index()) {
                *slot = None;
            }
            state.timeouts.remove(key.slot().index());
            if let Some(client) = client_of_mut(&mut state, caller) {
                client.contexts.retain(|&context| context != key);
            }
            (key, waits)
        };
        self.host.destroy_context(key);
        for waiter in waits {
            self.answer(
                waiter.ticket,
                GpuOp::Wait,
                Outcome::Refused(Error::Destroyed),
            );
        }
        Ok(())
    }

    fn export(
        &self,
        caller: ProcId,
        id: ContextId,
        allocation: crate::model::AllocationKey,
    ) -> Result<ExportToken, Error> {
        let key = self.context(caller, id)?;
        let token = self.channel.token().map_err(|_| Error::OutOfMemory)?;
        let export = self.host.export(key, allocation)?;
        let filed = (|| {
            let mut state = self.state.lock();
            // Room first, so a refusal leaves the count as it found it.
            state
                .exports
                .try_reserve(1)
                .map_err(|_| Error::OutOfMemory)?;
            let client = client_of_mut(&mut state, caller).ok_or(Error::Stale)?;
            if client.exports >= MAX_CLIENT_EXPORTS {
                return Err(Error::TooMany);
            }
            client.exports += 1;
            let at = state
                .exports
                .binary_search_by_key(&token, |exported| exported.token)
                .unwrap_or_else(|at| at);
            state.exports.insert(
                at,
                Exported {
                    token,
                    export,
                    client: caller,
                },
            );
            Ok(())
        })();
        match filed {
            Ok(()) => Ok(token),
            Err(error) => {
                self.host.drop_export(export);
                Err(error)
            }
        }
    }

    /// The export `token` names, spent.
    fn take_export(&self, token: ExportToken) -> Option<ExportId> {
        let mut state = self.state.lock();
        let at = state
            .exports
            .binary_search_by_key(&token, |exported| exported.token)
            .ok()?;
        let exported = state.exports.remove(at);
        if let Some(client) = client_of_mut(&mut state, exported.client) {
            client.exports = client.exports.saturating_sub(1);
        }
        Some(exported.export)
    }

    fn create_bind_set(
        &self,
        context: ContextKey,
        layout: BindSetLayoutKey,
        bytes: &[u8],
    ) -> Result<crate::model::BindSetKey, Error> {
        let most = self.host.info().limits.max_bind_set_descriptors as usize;
        let mut reader = Reader::new(bytes);
        let entries = reader.list(MAX_BINDINGS, |reader| {
            let binding = u32::take(reader)?;
            let count = usize::try_from(u32::take(reader)?).map_err(|_| Error::Malformed)?;
            Ok((binding, count))
        })?;
        let resources: Vec<Named> = reader.list(most, Wire::take)?;
        reader.finish()?;
        self.host.create_bind_set(
            context,
            &SetRequest {
                layout,
                entries: &entries,
                resources: &resources,
            },
        )
    }

    fn upload(&self, caller: ProcId, upload: &ops::Upload) -> Result<(), Error> {
        let key = self.context(caller, upload.context)?;
        let bytes = self.read_region(caller, upload.span, GPU_COPY_MAX)?;
        let (room, earlier) = {
            let mut state = self.state.lock();
            let held = held_mut(&mut state, caller, upload.context).ok_or(Error::Stale)?;
            let (staged, earlier) = held.staged_for(upload.submission);
            let room = MAX_SUBMISSION_COMMANDS.saturating_sub(staged.counted);
            (room, earlier)
        };
        drop(earlier);
        // What the commands keep queued until submitted is charged to the
        // context, as the bytes they arrived as.
        let charge = self.host.charge(key, bytes.len() as u64)?;
        let arrival = Arriving {
            host: &*self.host,
            context: key,
        };
        let mut commands = Vec::new();
        let mut leading = Vec::new();
        let mut reader = Reader::new(&bytes);
        let counted = take_commands(&mut reader, &arrival, (&mut commands, &mut leading), room)?;
        reader.finish()?;
        let mut state = self.state.lock();
        let held = held_mut(&mut state, caller, upload.context).ok_or(Error::Stale)?;
        let staged = &mut held.staged;
        if staged.submission != upload.submission {
            // Another of its client's began meanwhile.
            return Err(Error::Stale);
        }
        let total = staged
            .counted
            .checked_add(counted)
            .filter(|&total| total <= MAX_SUBMISSION_COMMANDS)
            .ok_or(Error::TooMany)?;
        if upload.last && staged.buffers.len() >= MAX_SUBMISSION_BUFFERS {
            return Err(Error::TooMany);
        }
        staged
            .open
            .try_reserve(commands.len())
            .map_err(|_| Error::OutOfMemory)?;
        staged
            .charges
            .try_reserve(1)
            .map_err(|_| Error::OutOfMemory)?;
        if upload.last {
            staged
                .buffers
                .try_reserve(1)
                .map_err(|_| Error::OutOfMemory)?;
        }
        if !leading.is_empty() {
            match staged.open.last_mut() {
                Some(Command::Pass(pass)) => pass.extend(&mut leading)?,
                _ => return Err(Error::Malformed),
            }
        }
        staged.open.append(&mut commands);
        staged.charges.push(charge);
        staged.counted = total;
        if upload.last {
            let buffer = core::mem::take(&mut staged.open);
            staged.buffers.push(buffer);
        }
        Ok(())
    }

    /// What is staged in the context `id` names for `submission`, taken.
    fn take_staged(&self, caller: ProcId, id: ContextId, submission: u32) -> Result<Staged, Error> {
        let (staged, earlier) = {
            let mut state = self.state.lock();
            let held = held_mut(&mut state, caller, id).ok_or(Error::Stale)?;
            let (staged, earlier) = held.staged_for(submission);
            (core::mem::take(staged), earlier)
        };
        drop(earlier);
        Ok(staged)
    }

    fn submit(
        &self,
        caller: ProcId,
        submit: &ops::Submit,
    ) -> Result<Result<ops::Fence, SubmitError>, Error> {
        let key = self.context(caller, submit.context)?;
        // The uploads are spent whatever the answer.
        let staged = self.take_staged(caller, submit.context, submit.submission)?;
        let bytes = self.read_region(caller, submit.span, POINTS_BYTES)?;
        let mut reader = Reader::new(&bytes);
        let point = |reader: &mut Reader<'_>| Ok((TimelineKey::take(reader)?, u64::take(reader)?));
        let waits = reader.list(MAX_SUBMISSION_POINTS, point)?;
        let signals = reader.list(MAX_SUBMISSION_POINTS, point)?;
        reader.finish()?;
        if !staged.open.is_empty() {
            return Err(Error::Malformed);
        }
        let mut buffers: ArrayVec<&[Command], MAX_SUBMISSION_BUFFERS> = ArrayVec::new();
        for buffer in &staged.buffers {
            buffers
                .try_push(buffer.as_slice())
                .map_err(|_| Error::TooMany)?;
        }
        let request = Request {
            queue: usize::try_from(submit.queue).map_err(|_| Error::NoSuchQueue)?,
            buffers: &buffers,
            waits: &waits,
            signals: &signals,
            span: submit.deadline.saturating_total_nanos(),
        };
        Ok(self
            .host
            .submit(key, &request)
            .map(|(timeline, value)| ops::Fence { timeline, value }))
    }
}

/// What uploaded commands ask of the context they arrive for.
struct Arriving<'a> {
    host: &'a dyn Served,
    context: ContextKey,
}

impl Arrival for Arriving<'_> {
    fn record_update(&self, bytes: Vec<u8>) -> Result<Arc<Recorded>, Error> {
        self.host.record_update(self.context, bytes)
    }

    fn image_desc(&self, image: ImageKey) -> Option<ImageDesc> {
        self.host.image_desc(self.context, image)
    }
}

/// The context `id` names among `caller`'s own.
fn held_mut(state: &mut State, caller: ProcId, id: ContextId) -> Option<&mut Held> {
    held_in(&mut state.held, caller, id)
}

/// The context `id` names among `caller`'s own in `held`.
fn held_in(held: &mut [Option<Held>], caller: ProcId, id: ContextId) -> Option<&mut Held> {
    let slot = tairix_collections::SlotKey::from_bits(id)?;
    let context = held.get_mut(slot.index())?.as_mut()?;
    (context.key.slot() == slot && context.client == caller).then_some(context)
}

/// Hold `slot` at `soonest`, the soonest timeout among the waits its context
/// keeps, or withdraw it where it keeps none.
fn keep_soonest(timeouts: &mut IndexedHeap<u64>, slot: usize, soonest: Option<u64>) {
    match soonest {
        // A context keeping a wait has been held since its first.
        Some(at) => {
            timeouts.set(slot, at);
        }
        None => {
            timeouts.remove(slot);
        }
    }
}

/// End the session of the client at `at`: its record, and the tokens naming
/// memory of its contexts, gone. Answered for the caller to let go of without
/// the runtime's lock.
fn end_session(state: &mut State, at: usize) -> Client {
    let client = state.clients.remove(at);
    state
        .exports
        .retain(|exported| exported.client != client.proc);
    client
}

/// `caller`'s record, if its region is open.
fn client_of(state: &State, caller: ProcId) -> Option<&Client> {
    let at = state
        .clients
        .binary_search_by_key(&caller, |client| client.proc)
        .ok()?;
    state.clients.get(at)
}

/// `caller`'s record, to change, if its region is open.
fn client_of_mut(state: &mut State, caller: ProcId) -> Option<&mut Client> {
    let at = state
        .clients
        .binary_search_by_key(&caller, |client| client.proc)
        .ok()?;
    state.clients.get_mut(at)
}

/// What a refusal to map an attachment's grant answers: a grant not there is
/// stale, one of another process's foreign, one short of what is attached out
/// of range, and the kernel's want of memory is the host's.
const fn attach_refusal(errno: Errno) -> Error {
    match errno {
        Errno::NotFound => Error::Stale,
        Errno::PermissionDenied => Error::Foreign,
        Errno::OutOfMemory => Error::OutOfMemory,
        _ => Error::OutOfRange,
    }
}

/// The most bytes a list of at most `most` takes, each of `bytes` at most: a count, and them.
const fn list_bytes(most: usize, bytes: usize) -> usize {
    size_of::<u32>().saturating_add(most.saturating_mul(bytes))
}

/// The most bytes that describe a bind set's layout, and the work a submission waits on and
/// signals.
const LAYOUT_BYTES: usize = list_bytes(MAX_BINDINGS, LAYOUT_BINDING_BYTES);
const POINTS_BYTES: usize = 2 * list_bytes(MAX_SUBMISSION_POINTS, 2 * size_of::<u64>());

/// The most bytes that describe a pipeline's layout on the device `info` describes.
fn sets_bytes(info: &DeviceInfo) -> usize {
    list_bytes(info.limits.max_bind_sets as usize, size_of::<u64>())
}

/// The most that describe a bind set there: each binding's number and count, and each
/// descriptor's resource.
fn set_bytes(info: &DeviceInfo) -> usize {
    let descriptors = info.limits.max_bind_set_descriptors as usize;
    list_bytes(MAX_BINDINGS, 2 * size_of::<u32>())
        .saturating_add(list_bytes(descriptors, NAMED_BYTES))
}

/// `span`, where one request may copy as much ([`GPU_COPY_MAX`]).
fn crossing(span: RegionSpan) -> Result<RegionSpan, Error> {
    if span.len as usize > GPU_COPY_MAX {
        return Err(Error::TooLarge);
    }
    Ok(span)
}

/// Where in `region` `span` lies.
fn lying(span: RegionSpan, region: &dyn Region) -> Result<Range<usize>, Error> {
    span.within(region.len()).map_err(|_| Error::OutOfRange)
}

/// `at` bytes past `offset`.
fn past(offset: u64, at: usize) -> Result<u64, Error> {
    offset.checked_add(at as u64).ok_or(Error::OutOfRange)
}

/// A body read whole.
fn decode<T: Wire>(body: &[u8]) -> Result<T, Error> {
    let mut reader = Reader::new(body);
    let value = T::take(&mut reader)?;
    reader.finish()?;
    Ok(value)
}

/// `value`'s body.
fn done<T: Wire>(value: &T) -> Result<Outcome, Error> {
    let mut body = Body::new();
    value.put(&mut Writer::body(&mut body))?;
    Ok(Outcome::Done(body))
}

const fn none() -> Outcome {
    Outcome::Done(Body::new())
}

#[cfg(test)]
#[path = "serve_tests.rs"]
pub(crate) mod tests;
