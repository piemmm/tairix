//! Capability-checked synchronous call/reply endpoints.
//!
//! A [`Port`](crate::port::Port) is fire-and-forget: a sender enqueues a
//! message and never hears back. A request/reply service instead needs
//! **synchronous** semantics: a caller posts a request, blocks until exactly
//! one matching reply arrives, and reads it. [`CallEndpoint`] is that
//! primitive.
//!
//! Like [`Port`](crate::port::Port) it is a kernel-owned endpoint identified
//! by a stable [`EndpointId`] and gated by capabilities (checked at create
//! and on every post; the single bound server does not re-check). Unlike a
//! port it correlates each request with one reply through an opaque,
//! unforgeable [`CallTicket`]:
//!
//! * a caller [`post`](CallEndpoint::post)s a request and receives a ticket;
//! * the server [`recv_call`](CallEndpoint::recv_call)s the next request in
//!   turn (moving it to an in-service table keyed by its ticket);
//! * the server [`reply`](CallEndpoint::reply)s with that ticket;
//! * the caller [`take_reply`](CallEndpoint::take_reply)s its ticket to claim
//!   the reply.
//!
//! # One lane per caller
//!
//! Every caller process's calls sit in a lane of their own
//! (`kernel/ipc/src/lanes.rs`), charged to that caller's own `ipc-queue-bytes`
//! limit as it grows and served in turn with every other caller's, each
//! caller's own requests oldest first. The endpoint's per-caller depth bounds
//! the calls a caller has waiting on the server, so no caller can make the
//! endpoint refuse another, and room comes back as the server answers. An
//! answer the caller has not collected is its own memory, paid for until it
//! collects it, and never holds that room, so a blocking call waits on the
//! server and never on its own caller. A caller holding
//! [`IPC_SENDER_DEPTH_MAX`] answers it has not collected is refused every post
//! until it holds fewer — the calls it posted below that may all be answered,
//! taking it up to its depth past it — so no search of a lane grows with the
//! caller's budget. Each slot an answer frees is handed to one thread of the
//! caller waiting for room, which holds it until it posts or leaves.
//!
//! # One room per call
//!
//! A call is given, as it is posted, one wiped-on-drop room as large as the
//! larger of its request and the most of an answer its caller can take, never
//! more than the endpoint allows ([`CallPayload`]), which its charge already
//! pays for. Only what is written into it is touched, so a room costs writes
//! in proportion to what it carries, never to its size. The request reaches
//! the server in it; the server hands it back wiped once it has read the
//! request ([`CallEndpoint::keep_room`]), and the answer is written into it
//! with the endpoint's lock released and published under it. So a reply never
//! needs memory, and a post the kernel has no memory for is refused to its own
//! caller: no server is handed a call without room for its answer.
//!
//! # Not a scheduler primitive
//!
//! This type is the request/reply *state machine* only; it never blocks. The
//! blocking — the caller parking until its ticket is replied, the server
//! parking until a request arrives — is layered above through the same
//! park seam the IRQ wait and `wait` syscalls use (`kernel/core`), so the
//! primitive stays synchronous-test-friendly and free of any scheduler
//! dependency.
//!
//! # Fail closed
//!
//! Every refused operation emits exactly one [`crate::audit`] event before
//! returning a stable [`Errno`]. A destroyed endpoint cancels every in-flight
//! ticket: an outstanding [`CallEndpoint::take_reply`] reports
//! [`ReplyOutcome::Cancelled`] so a parked caller wakes and abandons rather
//! than waiting forever.

extern crate alloc;

use alloc::collections::{TryReserveError, VecDeque};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::ops::Deref;

use tairix_abi::ipc::{IPC_MESSAGE_MAX_PAYLOAD_LEN, IPC_SENDER_DEPTH_MAX};
use tairix_abi::{Errno, LimitKind, Origin, ProcId};
use tairix_caps::CapabilitySet;
use tairix_collections::HashMap;
use tairix_hash::BuildFastHash;
use tairix_kernel_mem::sensitive::SensitiveRoom;
use tairix_kernel_mem::AllocError;
use tairix_kernel_sec::captable::TaskCapabilities;
use tairix_kernel_sec::Charge;
use tairix_log::{Field, Sink};
use tairix_util::fmt::{format_hex_u64, format_usize};

use crate::audit::{record, AuditEvent};
use crate::lanes::{
    lane_cost, Lane, Lanes, Opened, Retired, RoomWaiters, RoomWake, Watchers, SPARE_LANES,
    SPARE_LANE_ITEMS,
};
use crate::senders::{Noted, SenderIndex};

/// Why a reply was refused: the server's payload exceeded `max_reply`.
const REPLY_DENIED_OVERSIZE: Field<'static> = Field {
    key: "reason",
    value: tairix_log::FieldValue::Str("oversize_reply"),
};

/// Why a reply was refused: no call ever posted here bore the ticket.
const REPLY_DENIED_UNKNOWN_TICKET: Field<'static> = Field {
    key: "reason",
    value: tairix_log::FieldValue::Str("unknown_ticket"),
};
use crate::loom_compat::{AtomicU32, Ordering};
use crate::port::EndpointId;

/// Fixed atomic states a [`CallEndpoint`] can be in, encoded into one
/// `AtomicU32` so the post fast path observes liveness without the lock.
mod state {
    /// Open and accepting requests.
    pub(super) const OPEN: u32 = 0;
    /// `destroy()` has begun; posters fail closed and in-flight callers
    /// observe [`super::ReplyOutcome::Cancelled`].
    pub(super) const CLOSED: u32 = 1;
}

/// The in-service table capacity an endpoint keeps once it falls idle; more
/// than that is handed back, so a burst of callers leaves no lasting cost.
const IDLE_IN_SERVICE: usize = 16;

/// What entitles a creator to bind an endpoint.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum BindAuthority {
    /// The creator's own capabilities.
    Capability,
    /// The live seat lease the handler attested, for a seat-scoped reserved
    /// id.
    SeatLease,
    /// A serve the kernel accepted, for an id in the served range.
    ServedVolume,
    /// The handler attested the creator a driver loaded from this service's
    /// class of the driver store.
    Driver(tairix_abi::ipc::DriverService),
}

impl BindAuthority {
    /// How an attested bind's record names its authority.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Capability => "capability",
            Self::SeatLease => "seat-lease",
            Self::ServedVolume => "served-volume",
            Self::Driver(_) => "driver",
        }
    }
}

/// An opaque, unforgeable handle correlating a posted request with its
/// reply.
///
/// Minted by [`CallEndpoint::post`] from a per-endpoint monotonic counter
/// and surrendered to [`CallEndpoint::take_reply`]. The newtype keeps call
/// tickets distinct from endpoint, task, and capability identifiers.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct CallTicket(pub u64);

/// The outcome of a server-side [`CallEndpoint::recv_call`].
///
/// `recv_call` is *size-bounded*: it dequeues the next request only when it
/// fits the server's buffer, so a too-small buffer never silently drops a
/// queued request. The in-kernel server passes [`usize::MAX`] and so only ever
/// observes [`RecvCall::Empty`] or [`RecvCall::Received`].
#[derive(Debug)]
pub enum RecvCall {
    /// No request is pending; the server should park and retry (this never
    /// blocks).
    Empty,
    /// The next request is larger than the server's buffer; it is left
    /// queued and `request_len` is reported so the server can resize and
    /// retry (or fail the call closed). The kernel surfaces this as
    /// [`Errno::BufferTooSmall`].
    TooLarge {
        /// Byte length of the request the buffer could not hold.
        request_len: usize,
    },
    /// A request was dequeued for service.
    Received(ReceivedCall),
}

/// What [`CallEndpoint::recv_call_with`] did with the next request.
#[derive(Debug, PartialEq, Eq)]
pub enum RecvDelivered {
    /// No request is pending.
    Empty,
    /// The next request is larger than the server's buffer, left queued.
    TooLarge {
        /// Byte length of the request the buffer could not hold.
        request_len: usize,
    },
    /// The request, of `len` bytes, and its ticket were delivered and the
    /// call taken into service, its room kept for the answer.
    Call {
        /// The ticket delivered.
        ticket: CallTicket,
        /// The request's length.
        len: usize,
    },
}

/// What [`CallEndpoint::take_call`] took, `T` being what became of the
/// request's payload.
enum Taken<T> {
    Empty,
    TooLarge {
        request_len: usize,
    },
    Call {
        ticket: CallTicket,
        sender: u64,
        len: usize,
        kept: T,
    },
}

/// A request handed to the server by [`CallEndpoint::recv_call`].
#[derive(Debug)]
pub struct ReceivedCall {
    /// The ticket the server must [`reply`](CallEndpoint::reply) with.
    pub ticket: CallTicket,
    /// **Process** identifier of the caller that posted the request. The
    /// scheduler id of the *thread* its reply wakes is carried separately,
    /// because only that names the entity to wake.
    pub sender: u64,
    /// The request, in the room its answer is to be written into: handed back
    /// with [`CallEndpoint::keep_room`] once read, or answered through
    /// [`CallEndpoint::reply_with`]. Wiped when dropped.
    pub request: CallPayload,
}

/// A call's payload, in the one room the call is given as it is posted: a
/// wiped-on-drop room as large as the larger of its request and the most of
/// an answer its caller can take, so the answer is written where the request
/// came and a reply needs no memory of its own. Reads as the bytes it holds —
/// the request, then the answer.
pub struct CallPayload {
    room: SensitiveRoom,
    len: usize,
    too_long: bool,
}

impl CallPayload {
    /// `payload` in a room of at least `room` bytes.
    fn holding(payload: &[u8], room: usize) -> Result<Self, AllocError> {
        let mut held = SensitiveRoom::with_capacity(room.max(payload.len()))?;
        if let Some(head) = held.head_mut(payload.len()) {
            head.copy_from_slice(payload);
        }
        Ok(Self {
            room: held,
            len: payload.len(),
            too_long: false,
        })
    }

    /// An empty room of `room` bytes.
    fn empty(room: usize) -> Result<Self, AllocError> {
        Ok(Self {
            room: SensitiveRoom::with_capacity(room)?,
            len: 0,
            too_long: false,
        })
    }

    /// The answer to a call whose caller cannot take what its server wrote:
    /// none of it.
    const fn answer_too_long() -> Self {
        Self {
            room: SensitiveRoom::empty(),
            len: 0,
            too_long: true,
        }
    }

    /// Length of the payload in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// `true` when the payload holds no bytes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The payload's bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.room.head(self.len).unwrap_or_default()
    }

    /// `true` for the answer to a call whose caller could not take what its
    /// server wrote, which holds nothing.
    #[must_use]
    pub fn is_too_long(&self) -> bool {
        self.too_long
    }

    /// Wipe what the room holds, leaving it empty.
    fn wipe(&mut self) {
        self.room.wipe_to(self.len);
        self.len = 0;
    }

    /// Hold the `len` bytes `fill` writes in place of what the room held, or
    /// [`None`] when it cannot hold `len`. A failed fill leaves it wiped and
    /// empty.
    fn refill<E>(
        &mut self,
        len: usize,
        fill: &mut impl FnMut(&mut [u8]) -> Result<(), E>,
    ) -> Option<Result<(), E>> {
        if len > self.room.capacity() {
            return None;
        }
        self.wipe();
        let answer = self.room.head_mut(len)?;
        Some(match fill(answer) {
            Ok(()) => {
                self.len = len;
                Ok(())
            }
            Err(err) => {
                self.room.wipe_to(len);
                Err(err)
            }
        })
    }
}

impl Deref for CallPayload {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl core::fmt::Debug for CallPayload {
    /// Its lengths, never its bytes.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CallPayload")
            .field("len", &self.len)
            .field("room", &self.room.capacity())
            .field("too_long", &self.too_long)
            .finish()
    }
}

/// The result of [`CallEndpoint::take_reply`] for a given ticket.
#[derive(Debug)]
pub enum ReplyOutcome {
    /// The request has been posted (and perhaps received) but the server
    /// has not replied yet. The caller should park and retry.
    Pending,
    /// The reply is ready, returned in the call's room (wiped when dropped),
    /// and the ticket retired.
    Ready(CallPayload),
    /// The request's per-ticket deadline elapsed before a reply arrived; the
    /// ticket is retired so the caller fails closed with a timeout rather
    /// than parking forever on a wedged callee. Carries the thread of the
    /// caller's process the slot it freed was handed to, for the caller to
    /// wake.
    TimedOut(RoomWake<u64>),
    /// The endpoint was destroyed before a reply arrived; the caller must
    /// abandon the call.
    Cancelled,
    /// The ticket is unknown to this (open) endpoint for this caller — never
    /// posted here by it, or already claimed. Fail closed.
    Unknown,
}

/// The size and depth bounds a [`CallEndpoint`] is created with.
///
/// Grouped into one value so [`CallEndpoint::create`] stays a small,
/// reviewable constructor rather than a long positional argument list, and
/// so a caller cannot transpose the two payload caps.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CallEndpointLimits {
    /// Maximum request payload (bytes) [`CallEndpoint::post`] accepts.
    pub max_request: u32,
    /// Maximum reply payload (bytes) [`CallEndpoint::reply`] accepts.
    pub max_reply: u32,
    /// The most calls one caller process may have waiting on the server at
    /// once, posted or in service. A bound on each caller, never a total they
    /// share, so no caller can refuse another.
    pub per_sender: usize,
}

impl CallEndpointLimits {
    /// What the owner is charged against its `ipc-queue-bytes` limit: the
    /// endpoint's own bookkeeping and the spare lanes it keeps. Callers pay
    /// for their own lanes and calls ([`Self::call_charge`]).
    #[must_use]
    pub fn reservation(self) -> u64 {
        crate::queue_reservation(
            size_of::<CallEndpoint>() + SPARE_LANES * size_of::<CallLane>(),
            call_item_bytes(),
            0,
            SPARE_LANES * SPARE_LANE_ITEMS,
        )
    }

    /// What one outstanding call costs its caller against its own
    /// `ipc-queue-bytes` limit beyond its lane's storage: the larger of the
    /// two payload bounds, the most room the call can be given to hold its
    /// request and then its reply, and its place among the calls in service.
    /// Taken whole when the call is posted, so a reply never fails for its
    /// caller's budget.
    #[must_use]
    pub fn call_charge(self) -> u64 {
        crate::queue_reservation(
            0,
            SERVING_SLOT_BYTES,
            u64::from(self.max_request.max(self.max_reply)),
            1,
        )
    }
}

/// The storage one call takes in each of its lane's lists.
const fn call_item_bytes() -> usize {
    size_of::<PendingCall>() + size_of::<InServiceCall>() + size_of::<CompletedCall>()
}

/// A call's share of the in-service index: its slot and control byte, at
/// the lowest load the index runs at.
const SERVING_SLOT_BYTES: usize = 2 * (size_of::<(u64, u64)>() + 1);

/// A fill writing `reply` into an answer's room.
fn copying(reply: &[u8]) -> impl FnMut(&mut [u8]) -> Result<(), Infallible> + '_ {
    move |room| {
        room.copy_from_slice(reply);
        Ok(())
    }
}

/// Why one attempt at answering an in-service call did not.
enum Unanswered<E> {
    /// No call ever posted here bore the ticket.
    Unknown,
    /// The call is not in service: it ended before the answer came, or the
    /// server has not received it.
    NotServing,
    /// The call kept no room that holds the answer, and none was brought.
    Roomless,
    /// Writing the answer failed; the call stays in service.
    Unfilled(E),
}

/// Who takes a call's answer.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Collector {
    /// The posting thread, blocked in the call until it is answered.
    Poster,
    /// Whichever of the caller's threads reaps it, as a thread watching for
    /// the caller's answers learns — unless one comes to await it
    /// ([`CallEndpoint::await_by`]).
    Reaper,
}

/// The threads a call's answer wakes: the one awaiting it, and its poster,
/// which may be watching for it some other way.
///
/// An awaited answer is its awaiter's alone, so it wakes no thread watching
/// for the caller's answers and none of them sees it as theirs to reap: a
/// watcher woken for it would find nothing it may take, and park again on a
/// readiness only the awaiter can clear.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Wakes {
    poster: u64,
    awaiter: Option<u64>,
}

impl Wakes {
    const fn posted(poster: u64, collector: Collector) -> Self {
        Self {
            poster,
            awaiter: match collector {
                Collector::Poster => Some(poster),
                Collector::Reaper => None,
            },
        }
    }

    const fn awaited(self) -> bool {
        self.awaiter.is_some()
    }

    /// Make `waiter` the one thread awaiting the call.
    fn await_by(&mut self, waiter: u64) -> Result<(), Errno> {
        if self.awaiter.is_some_and(|awaiter| awaiter != waiter) {
            return Err(Errno::Busy);
        }
        self.awaiter = Some(waiter);
        Ok(())
    }

    /// The threads it names: the poster, and the awaiter when another.
    fn tasks(self) -> impl Iterator<Item = u64> {
        let awaiter = self.awaiter.filter(|&thread| thread != self.poster);
        [Some(self.poster), awaiter].into_iter().flatten()
    }
}

/// The threads a change to an endpoint leaves to be woken once its lock is
/// released: those a call's end concerns, the thread the slot it freed was
/// handed to, and, when its call names none of them, those watching for its
/// caller's answers.
#[must_use = "a thread left unwoken waits forever"]
#[derive(Debug)]
pub struct Woken {
    answer: Option<Wakes>,
    room: RoomWake<u64>,
    watchers: RoomWake<u64>,
}

impl Woken {
    /// Nobody to wake.
    pub const fn none() -> Self {
        Self {
            answer: None,
            room: RoomWake::none(),
            watchers: RoomWake::none(),
        }
    }

    /// Every scheduler task to wake. A `0` is a poster with no scheduler
    /// identity, which only a broadcast reaches.
    pub fn tasks(&self) -> impl Iterator<Item = u64> + '_ {
        self.answer
            .into_iter()
            .flat_map(Wakes::tasks)
            .chain(self.room.tasks())
            .chain(self.watchers.tasks())
    }
}

/// What a destroyed endpoint leaves to be woken once its locks are released:
/// the poster and awaiter of every call it cancelled unanswered, and every
/// thread parked for room or watching for an answer. It holds the cancelled
/// calls, whose payloads are wiped and charges returned when it drops.
#[must_use = "the threads a destruction names must be woken, or they park on an endpoint that is gone"]
pub struct Destroyed {
    lanes: Retired<u64, CallLane>,
    room: RoomWake<u64>,
    watchers: RoomWake<u64>,
}

impl Destroyed {
    /// Every scheduler task to wake. A `0` is a poster with no scheduler
    /// identity, which only a broadcast reaches.
    pub fn tasks(&self) -> impl Iterator<Item = u64> + '_ {
        self.lanes
            .iter()
            .flat_map(|(_, lane)| {
                let queued = lane.pending.iter().map(|call| call.wakes);
                queued.chain(lane.in_service.iter().map(|call| call.wakes))
            })
            .flat_map(Wakes::tasks)
            .chain(self.room.tasks())
            .chain(self.watchers.tasks())
    }

    /// Once its threads are woken, drop the cancelled calls a caller at a
    /// time, telling `released` each caller once what its calls held of its
    /// budget is given back.
    pub fn release_each(self, released: impl FnMut(u64)) {
        let Self { lanes, .. } = self;
        lanes.release_each(released);
    }
}

/// One posted request awaiting receipt.
struct PendingCall {
    ticket: u64,
    /// Who the call's answer wakes, so the reply path wakes exactly those
    /// threads instead of broadcasting.
    wakes: Wakes,
    /// The caller's kernel-attested identity, snapshotted at post so the
    /// server reads the principal that made *this* call, immune to later
    /// changes to that task or to PID reuse.
    origin: Origin,
    /// Absolute monotonic deadline (ns) after which an unanswered request is
    /// reaped as [`ReplyOutcome::TimedOut`]; [`u64::MAX`] means none.
    deadline: u64,
    /// The most of an answer its caller can take.
    answer_cap: usize,
    /// The request, in the room the call keeps for its answer.
    request: CallPayload,
    charge: Charge,
}

/// One call received by the server and awaiting [`CallEndpoint::reply`].
struct InServiceCall {
    ticket: u64,
    origin: Origin,
    wakes: Wakes,
    deadline: u64,
    /// The most of an answer its caller can take.
    answer_cap: usize,
    /// The call's room, wiped, once the server handed it back: its answer is
    /// written there.
    room: Option<CallPayload>,
    charge: Charge,
}

/// One replied call awaiting its poster's [`CallEndpoint::take_reply`].
struct CompletedCall {
    ticket: u64,
    reply: CallPayload,
    /// The thread awaiting the answer, whose alone it is.
    awaiter: Option<u64>,
    _charge: Charge,
}

/// One caller's calls at an endpoint.
struct CallLane {
    /// Posted and not yet received, oldest first.
    pending: VecDeque<PendingCall>,
    /// Received and not yet answered.
    in_service: Vec<InServiceCall>,
    /// Answered and not yet collected: fewer than [`IPC_SENDER_DEPTH_MAX`]
    /// plus the depth, since a post is refused once [`IPC_SENDER_DEPTH_MAX`]
    /// wait.
    completed: Vec<CompletedCall>,
    /// Unanswered calls carrying a deadline, so a lane with none is never
    /// searched for one.
    timed: usize,
    /// What the caller pays for the lane's storage; `None` while it is a
    /// spare the owner holds.
    paid: Option<Charge>,
}

impl CallLane {
    /// A lane with room for the first few calls, made outside any lock.
    fn fresh(per_sender: usize) -> Result<Self, TryReserveError> {
        let room = per_sender.min(SPARE_LANE_ITEMS);
        let mut pending = VecDeque::new();
        pending.try_reserve_exact(room)?;
        let mut in_service = Vec::new();
        in_service.try_reserve_exact(room)?;
        let mut completed = Vec::new();
        completed.try_reserve_exact(room)?;
        Ok(Self {
            pending,
            in_service,
            completed,
            timed: 0,
            paid: None,
        })
    }

    /// Calls waiting on the server: what the depth bounds.
    fn unanswered(&self) -> usize {
        self.pending.len() + self.in_service.len()
    }

    fn outstanding(&self) -> usize {
        self.unanswered() + self.completed.len()
    }

    /// The bytes the lane's storage holds, whatever is in it.
    fn storage(&self) -> u64 {
        Self::storage_for(
            self.pending.capacity(),
            self.in_service.capacity(),
            self.completed.capacity(),
        )
    }

    /// The bytes a lane with room for these many calls in each list holds.
    fn storage_for(pending: usize, in_service: usize, completed: usize) -> u64 {
        let bytes = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        bytes(lane_cost::<u64, Self>())
            .saturating_add(bytes(pending).saturating_mul(bytes(size_of::<PendingCall>())))
            .saturating_add(bytes(in_service).saturating_mul(bytes(size_of::<InServiceCall>())))
            .saturating_add(bytes(completed).saturating_mul(bytes(size_of::<CompletedCall>())))
    }

    /// Room for one more call in each list it will pass through, so its
    /// service and its answer need none later. The caller pays for the growth
    /// under `limit` before it is taken, so its limit bounds the lane too.
    fn reserve_post(&mut self, per_sender: usize, limit: u64) -> Result<(), Errno> {
        let pending =
            crate::grown_capacity(self.pending.capacity(), self.pending.len() + 1, per_sender);
        let in_service = crate::grown_capacity(
            self.in_service.capacity(),
            self.unanswered() + 1,
            per_sender,
        );
        // Calls posted below the uncollected bound may be answered past it.
        let completed = crate::grown_capacity(
            self.completed.capacity(),
            self.outstanding() + 1,
            IPC_SENDER_DEPTH_MAX - 1 + per_sender,
        );
        let wanted = Self::storage_for(pending, in_service, completed);
        let grown = wanted.saturating_sub(self.storage());
        if grown == 0 {
            return Ok(());
        }
        let Some(paid) = self.paid.as_mut() else {
            return Err(Errno::OutOfMemory);
        };
        paid.grow(grown, limit)?;
        let reserved = self
            .pending
            .try_reserve_exact(pending - self.pending.len())
            .is_ok()
            && self
                .in_service
                .try_reserve_exact(in_service - self.in_service.len())
                .is_ok()
            && self
                .completed
                .try_reserve_exact(completed - self.completed.len())
                .is_ok();
        // Paid for only as far as the heap granted it.
        let unspent = wanted.saturating_sub(self.storage());
        if let Some(paid) = self.paid.as_mut() {
            paid.shrink(unspent);
        }
        if reserved {
            Ok(())
        } else {
            Err(Errno::OutOfMemory)
        }
    }

    /// The deadlines of the unanswered calls no thread awaits, which a reaper
    /// learns of.
    fn reaped_deadlines(&self) -> impl Iterator<Item = u64> + '_ {
        self.unanswered_calls()
            .filter(|(wakes, _)| !wakes.awaited())
            .map(|(_, deadline)| deadline)
    }

    /// Who each unanswered call wakes, and its deadline.
    fn unanswered_calls(&self) -> impl Iterator<Item = (Wakes, u64)> + '_ {
        self.pending
            .iter()
            .map(|call| (call.wakes, call.deadline))
            .chain(
                self.in_service
                    .iter()
                    .map(|call| (call.wakes, call.deadline)),
            )
    }

    /// Who the unanswered call `ticket` wakes, and its deadline.
    fn unanswered_mut(&mut self, ticket: u64) -> Option<(&mut Wakes, u64)> {
        self.pending
            .iter_mut()
            .find(|call| call.ticket == ticket)
            .map(|call| (&mut call.wakes, call.deadline))
            .or_else(|| {
                self.in_service
                    .iter_mut()
                    .find(|call| call.ticket == ticket)
                    .map(|call| (&mut call.wakes, call.deadline))
            })
    }

    /// Whether a reaper would make progress as of `now`: an answer no thread
    /// awaits is in, or such a call's deadline has passed.
    fn reapable(&self, now: u64) -> bool {
        self.completed.iter().any(|call| call.awaiter.is_none())
            || (self.timed > 0 && self.reaped_deadlines().any(|deadline| deadline <= now))
    }
}

impl Lane for CallLane {
    fn is_idle(&self) -> bool {
        self.outstanding() == 0
    }

    fn is_reusable(&self) -> bool {
        self.pending.capacity() <= SPARE_LANE_ITEMS
            && self.in_service.capacity() <= SPARE_LANE_ITEMS
            && self.completed.capacity() <= SPARE_LANE_ITEMS
    }

    fn release(&mut self) -> Option<Charge> {
        self.paid.take()
    }
}

/// The caller of each call in service, by ticket. Tickets are numbers the
/// endpoint mints, never chosen by a caller, so the fast unkeyed hash is safe.
type Serving = HashMap<u64, u64, BuildFastHash>;

const fn serving() -> Serving {
    HashMap::with_hasher(BuildFastHash::new())
}

/// The lock-guarded request/reply state of a [`CallEndpoint`].
///
/// Only a post and a thread's record of its wait for room or answers grow
/// anything here, fallibly, and a post reserves what the call will need later
/// — its place among the calls in service, and room in its lane for its
/// service and its reply — so receive, reply and collection never allocate
/// and cannot fail for memory.
struct Inner {
    /// Next ticket value; monotonic for the life of the endpoint.
    next_ticket: u64,
    lanes: Lanes<u64, CallLane>,
    /// The caller of each call in service, so an answer finds its caller's
    /// lane at once.
    serving: Serving,
    /// Calls posted and not yet received, across every lane: each will need
    /// a place in `serving`.
    pending: usize,
    /// Notes each caller in its registry's index as its lane first opens, so
    /// its exit visits this endpoint; a lane retiring per answer changes
    /// nothing here.
    noted: Noted<u64>,
    /// Callers' threads blocked in a call until their own lane has room, under
    /// the lock that frees it, so freeing a slot and handing it on are one
    /// critical section.
    room: RoomWaiters<u64>,
    /// Callers' threads watching through a wait-set for the answers their
    /// process awaits, which need not be the threads that posted.
    watchers: Watchers<u64>,
}

impl Inner {
    /// Reserve everything `sender`'s next call will need once it is posted,
    /// its caller paying for the lane storage that takes under `limit`.
    fn reserve_post(&mut self, sender: u64, per_sender: usize, limit: u64) -> Result<(), Errno> {
        let pending = self.pending;
        let Some(lane) = self.lanes.get_mut(sender) else {
            return Err(Errno::OutOfMemory);
        };
        lane.reserve_post(per_sender, limit)?;
        if self.serving.try_reserve(pending + 1).is_err() {
            return Err(Errno::OutOfMemory);
        }
        self.lanes.join_turn(sender);
        Ok(())
    }

    /// The in-service index, handed back once the endpoint falls idle with
    /// more room than an idle endpoint keeps.
    fn shed_idle_room(&mut self) -> Option<Serving> {
        (self.lanes.len() == 0
            && self.serving.is_empty()
            && self.serving.capacity() > IDLE_IN_SERVICE)
            .then(|| core::mem::replace(&mut self.serving, serving()))
    }
}

/// A kernel-owned synchronous call/reply endpoint.
///
/// Construct with [`CallEndpoint::create`] (which performs the bind-time
/// capability check) and tear down with [`CallEndpoint::destroy`]. Callers
/// [`post`](Self::post) requests; the single bound server drains them with
/// [`recv_call`](Self::recv_call) and answers with [`reply`](Self::reply);
/// callers claim answers with [`take_reply`](Self::take_reply).
///
/// `CallEndpoint` is [`Sync`]: the [`SpinLock`](tairix_sync::SpinLock) makes
/// interior access exclusive and the state word is atomic, so it may be
/// shared by `&` across CPUs exactly like a [`Port`](crate::port::Port).
pub struct CallEndpoint {
    id: EndpointId,
    required_send_caps: CapabilitySet,
    required_recv_caps: CapabilitySet,
    max_request: u32,
    max_reply: u32,
    per_sender: usize,
    /// What each outstanding call costs its caller ([`CallEndpointLimits::call_charge`]).
    call_charge: u64,
    /// **Process** that created and serves this endpoint. The kernel tears
    /// the endpoint down when that process exits so in-flight callers are
    /// released fail-closed rather than blocked forever; a single thread of a
    /// multi-threaded server exiting does not take the endpoint with it.
    owner: u64,
    /// The instance of [`Self::owner`] that bound the endpoint. The endpoint
    /// can be reached after its owner has ended, and the number with it.
    owner_instance: ProcId,
    /// Liveness read on the post fast path before taking the lock.
    state: AtomicU32,
    inner: tairix_sync::SpinLock<Inner>,
    /// What the owner is charged for the endpoint's bookkeeping, returned
    /// when the endpoint is dropped.
    _queue_charge: Charge,
}

impl CallEndpoint {
    /// Create a new capability-checked synchronous call endpoint.
    ///
    /// The authority model is identical to [`Port::create`](crate::port::Port::create):
    /// `creator` must already hold every capability in `required_recv_caps`
    /// (no ambient authority), and must additionally hold
    /// [`tairix_abi::CapabilityId::IPC_BIND_PRIVILEGED`] when
    /// `required_send_caps` is non-empty (a restricted-sender endpoint is by
    /// definition privileged) **or** when `id` is a reserved well-known
    /// service rendezvous, which only its owner may bind
    /// ([`tairix_abi::ipc::reserved_owner`]): even an open bind on a reserved
    /// id would let a squatter claim the rendezvous and receive traffic meant
    /// for the service (an elevation request carries an offered password), so
    /// it fails closed.
    ///
    /// # Errors
    ///
    /// * [`Errno::LengthOutOfRange`] if `max_request` or `max_reply` exceeds
    ///   [`IPC_MESSAGE_MAX_PAYLOAD_LEN`], or `per_sender` is `0` or above
    ///   [`IPC_SENDER_DEPTH_MAX`].
    /// * [`Errno::PermissionDenied`] if `creator` lacks the bind authority
    ///   above.
    /// * [`Errno::LimitExceeded`] if the endpoint's
    ///   [`reservation`](CallEndpointLimits::reservation) would carry the
    ///   creator past `queue_limit`, its `ipc-queue-bytes` limit.
    /// * [`Errno::OutOfMemory`] if the endpoint's bookkeeping cannot be
    ///   allocated.
    ///
    /// On any failure exactly one [`AuditEvent::CallEndpointCreateDenied`] is
    /// emitted; on success exactly one [`AuditEvent::CallEndpointCreated`],
    /// naming the process that now serves the endpoint.
    pub fn create<S: Sink + ?Sized>(
        id: EndpointId,
        creator: &TaskCapabilities,
        required_send_caps: CapabilitySet,
        required_recv_caps: CapabilitySet,
        limits: CallEndpointLimits,
        queue_limit: u64,
        audit: &S,
    ) -> Result<Self, Errno> {
        Self::create_gated(
            id,
            creator,
            required_send_caps,
            required_recv_caps,
            limits,
            queue_limit,
            BindAuthority::Capability,
            audit,
        )
    }

    /// Create a call endpoint on a **reserved** id whose bind authority is
    /// a fact the *syscall handler* kernel-attested instead of
    /// `CAP_IPC_BIND_PRIVILEGED` — today exactly one such fact exists: the
    /// creator holds a live seat lease, which entitles it to the
    /// seat-scoped desktop rendezvous — the window, notification, tray
    /// summary and pinboard channels
    /// (`tairix_abi::ipc::is_seat_scoped_endpoint`, `plans/APPWIN.md` AW3).
    /// The attestation must come from kernel state the handler resolved
    /// itself (the seat registry), never from anything the caller supplied.
    ///
    /// Everything else is [`Self::create`]: the limits are re-bounded, the
    /// creator must hold every required receive capability, and a
    /// restricted-**sender** endpoint still demands
    /// `CAP_IPC_BIND_PRIVILEGED` — the attestation substitutes only for
    /// the reserved-id half of the gate, and only for an id the seat owns
    /// (`tairix_abi::ipc::EndpointOwner::Seat`): any other is refused
    /// [`Errno::PermissionDenied`].
    ///
    /// # Errors
    ///
    /// As [`Self::create`].
    pub fn create_seat_attested<S: Sink + ?Sized>(
        id: EndpointId,
        creator: &TaskCapabilities,
        required_send_caps: CapabilitySet,
        required_recv_caps: CapabilitySet,
        limits: CallEndpointLimits,
        queue_limit: u64,
        audit: &S,
    ) -> Result<Self, Errno> {
        Self::create_gated(
            id,
            creator,
            required_send_caps,
            required_recv_caps,
            limits,
            queue_limit,
            BindAuthority::SeatLease,
            audit,
        )
    }

    /// Create a call endpoint on a rendezvous a class of drivers serves,
    /// for a creator the *syscall handler* kernel-attested to be a driver the
    /// kernel loaded from `service`'s class of the driver store. The
    /// attestation stands only for an id `service` owns
    /// (`tairix_abi::ipc::EndpointOwner::Driver`); everything else is
    /// [`Self::create`], the privilege included.
    ///
    /// # Errors
    ///
    /// As [`Self::create`].
    #[allow(
        clippy::too_many_arguments,
        reason = "the public constructors' inputs plus the service the handler attested"
    )]
    pub fn create_driver_attested<S: Sink + ?Sized>(
        id: EndpointId,
        creator: &TaskCapabilities,
        required_send_caps: CapabilitySet,
        required_recv_caps: CapabilitySet,
        limits: CallEndpointLimits,
        queue_limit: u64,
        service: tairix_abi::ipc::DriverService,
        audit: &S,
    ) -> Result<Self, Errno> {
        Self::create_gated(
            id,
            creator,
            required_send_caps,
            required_recv_caps,
            limits,
            queue_limit,
            BindAuthority::Driver(service),
            audit,
        )
    }

    /// Create the endpoint a filesystem driver serves its volume on, owned
    /// by `driver`, on an id in the served range
    /// (`tairix_abi::fsserve::is_served_endpoint`).
    ///
    /// The kernel creates it as part of a serve it accepted, so the bind
    /// authority is that acceptance rather than anything the driver holds.
    /// Its senders must hold `CAP_IPC_ENDPOINT` and, from user space, a grant
    /// for it that is never minted: only the kernel posts to it.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for an id outside the served range, and
    /// otherwise as [`Self::create`].
    pub fn create_served<S: Sink + ?Sized>(
        id: EndpointId,
        driver: &TaskCapabilities,
        limits: CallEndpointLimits,
        queue_limit: u64,
        audit: &S,
    ) -> Result<Self, Errno> {
        if !tairix_abi::fsserve::is_served_endpoint(id.0) {
            Self::record_create_denied(id, audit);
            return Err(Errno::OutOfRange);
        }
        let mut senders = CapabilitySet::empty();
        senders.insert(tairix_abi::CapabilityId::IPC_ENDPOINT);
        Self::create_gated(
            id,
            driver,
            senders,
            CapabilitySet::empty(),
            limits,
            queue_limit,
            BindAuthority::ServedVolume,
            audit,
        )
    }

    /// Record a bind refusal a caller resolved for itself, so every denied
    /// bind reaches the log through one event id.
    ///
    /// The kernel's `call_create` handler owns one authority this module
    /// cannot see: a link supplier's endpoint is served only by the driver
    /// holding its node's duty, which lives in the address-space registry. It
    /// refuses such a bind before the endpoint exists and calls this so the
    /// decision is auditable exactly like a capability refusal.
    pub fn record_create_denied<S: Sink + ?Sized>(id: EndpointId, audit: &S) {
        let mut id_buf = [0u8; 16];
        record(
            audit,
            AuditEvent::CallEndpointCreateDenied,
            &[Field {
                key: "endpoint",
                value: tairix_log::FieldValue::Str(format_hex_u64(id.0, &mut id_buf)),
            }],
        );
    }

    /// Whether `authority` entitles `creator` to bind `id` with senders
    /// required to hold `required_send_caps`.
    ///
    /// A reserved id is bound only for its owner. A restricted-sender
    /// endpoint is privileged unless the kernel made it for a serve it
    /// accepted, and so is a reserved id unless the handler kernel-attested
    /// the live seat lease that owns it. An attestation stands only for an id
    /// the owner it attests holds.
    fn may_bind(
        id: EndpointId,
        creator: &TaskCapabilities,
        required_send_caps: CapabilitySet,
        authority: BindAuthority,
    ) -> bool {
        let seat_attested = matches!(authority, BindAuthority::SeatLease);
        let driver = match authority {
            BindAuthority::Driver(service) => Some(service),
            _ => None,
        };
        let owner = tairix_abi::ipc::reserved_owner(id.0);
        let attested_owner = match authority {
            BindAuthority::SeatLease => Some(tairix_abi::ipc::EndpointOwner::Seat),
            BindAuthority::Driver(service) => Some(tairix_abi::ipc::EndpointOwner::Driver(service)),
            BindAuthority::Capability | BindAuthority::ServedVolume => None,
        };
        if attested_owner.is_some() && owner != attested_owner {
            return false;
        }
        let binder = tairix_abi::ipc::Binder {
            pid: creator.process().0,
            uid: creator.owner().0,
            seat: seat_attested,
            driver,
        };
        let not_owner = owner.is_some_and(|owner| !owner.admits(binder));
        let sender_unauthorized =
            !required_send_caps.is_empty() && !matches!(authority, BindAuthority::ServedVolume);
        let reserved_unauthorized = owner.is_some() && !seat_attested;
        !not_owner
            && (!(sender_unauthorized || reserved_unauthorized)
                || creator.has(tairix_abi::CapabilityId::IPC_BIND_PRIVILEGED))
    }

    /// The one create path the public constructors share, `authority` saying
    /// what entitles the creator to bind `id`.
    #[allow(
        clippy::too_many_arguments,
        reason = "the public constructors' inputs plus the one that tells them apart"
    )]
    fn create_gated<S: Sink + ?Sized>(
        id: EndpointId,
        creator: &TaskCapabilities,
        required_send_caps: CapabilitySet,
        required_recv_caps: CapabilitySet,
        limits: CallEndpointLimits,
        queue_limit: u64,
        authority: BindAuthority,
        audit: &S,
    ) -> Result<Self, Errno> {
        let CallEndpointLimits {
            max_request,
            max_reply,
            per_sender,
        } = limits;
        let mut id_buf = [0u8; 16];
        let id_field = Field {
            key: "endpoint",
            value: tairix_log::FieldValue::Str(format_hex_u64(id.0, &mut id_buf)),
        };

        if max_request > IPC_MESSAGE_MAX_PAYLOAD_LEN
            || max_reply > IPC_MESSAGE_MAX_PAYLOAD_LEN
            || per_sender == 0
            || per_sender > IPC_SENDER_DEPTH_MAX
        {
            record(audit, AuditEvent::CallEndpointCreateDenied, &[id_field]);
            return Err(Errno::LengthOutOfRange);
        }

        // The kernel-driven block-device identities name devices the kernel
        // drives itself, not rendezvous, and a consumer that groups volumes by
        // the device serving them relies on the two spaces being disjoint: an
        // endpoint sharing an identity with the boot disk would fold its
        // counters into that disk's and let its volumes answer for the disk's
        // removal check. Refused outright rather than merely privileged, so no
        // holder of any capability can create the collision.
        if tairix_abi::blkio::is_kernel_block_device(id.0) {
            record(audit, AuditEvent::CallEndpointCreateDenied, &[id_field]);
            return Err(Errno::OutOfRange);
        }
        // A served volume's endpoint is the kernel's to make, so a squatter
        // can never stand in for the driver of a volume it was not given.
        if tairix_abi::fsserve::is_served_endpoint(id.0)
            != matches!(authority, BindAuthority::ServedVolume)
        {
            record(audit, AuditEvent::CallEndpointCreateDenied, &[id_field]);
            return Err(Errno::OutOfRange);
        }

        if !required_recv_caps.is_subset_of(creator.effective())
            || !Self::may_bind(id, creator, required_send_caps, authority)
        {
            record(audit, AuditEvent::CallEndpointCreateDenied, &[id_field]);
            return Err(Errno::PermissionDenied);
        }

        let queue_charge = match creator.charges().charge(
            LimitKind::IpcQueueBytes,
            limits.reservation(),
            queue_limit,
        ) {
            Ok(charge) => charge,
            Err(err) => {
                record(audit, AuditEvent::CallEndpointCreateDenied, &[id_field]);
                return Err(err);
            }
        };
        let mut lanes = Lanes::new();
        if lanes.try_reserve_spares().is_err() {
            record(audit, AuditEvent::CallEndpointCreateDenied, &[id_field]);
            return Err(Errno::OutOfMemory);
        }
        Self::record_created(id_field, creator, authority, audit);

        Ok(Self {
            id,
            required_send_caps,
            required_recv_caps,
            max_request,
            max_reply,
            per_sender,
            call_charge: limits.call_charge(),
            owner: creator.process().0,
            owner_instance: creator.proc_id(),
            state: AtomicU32::new(state::OPEN),
            inner: tairix_sync::SpinLock::new(Inner {
                next_ticket: 0,
                lanes,
                serving: serving(),
                pending: 0,
                noted: Noted::new(),
                room: RoomWaiters::new(),
                watchers: Watchers::new(),
            }),
            _queue_charge: queue_charge,
        })
    }

    /// Record a bind that succeeded. A bind the kernel attested is a distinct
    /// security decision, recorded distinguishably from a
    /// capability-authorised one.
    fn record_created<S: Sink + ?Sized>(
        id_field: Field<'_>,
        creator: &TaskCapabilities,
        authority: BindAuthority,
        audit: &S,
    ) {
        let server_field = Field {
            key: "process",
            value: tairix_log::FieldValue::UnsignedInt(creator.process().0),
        };
        let _ = match authority {
            BindAuthority::Capability => record(
                audit,
                AuditEvent::CallEndpointCreated,
                &[id_field, server_field],
            ),
            BindAuthority::SeatLease | BindAuthority::ServedVolume | BindAuthority::Driver(_) => {
                record(
                    audit,
                    AuditEvent::CallEndpointCreated,
                    &[
                        id_field,
                        server_field,
                        Field {
                            key: "bind",
                            value: tairix_log::FieldValue::Str(authority.as_str()),
                        },
                    ],
                )
            }
        };
    }

    /// Endpoint identifier this endpoint was created with.
    #[must_use]
    pub fn id(&self) -> EndpointId {
        self.id
    }

    /// Maximum request payload (bytes) [`post`](Self::post) will accept.
    #[must_use]
    pub fn max_request(&self) -> u32 {
        self.max_request
    }

    /// Maximum reply payload (bytes) [`reply`](Self::reply) will accept.
    #[must_use]
    pub fn max_reply(&self) -> u32 {
        self.max_reply
    }

    /// The most calls one caller may have waiting on the server here at once.
    #[must_use]
    pub fn per_sender(&self) -> usize {
        self.per_sender
    }

    /// The slots a caller with `lane` has free: the depth less its calls
    /// waiting on the server.
    fn free_in(&self, lane: Option<&CallLane>) -> usize {
        lane.map_or(self.per_sender, |lane| {
            self.per_sender.saturating_sub(lane.unanswered())
        })
    }

    /// Capability set required of every caller.
    #[must_use]
    pub fn required_send_caps(&self) -> &CapabilitySet {
        &self.required_send_caps
    }

    /// Capability set required of the binder/server at create time.
    #[must_use]
    pub fn required_recv_caps(&self) -> &CapabilitySet {
        &self.required_recv_caps
    }

    /// Task id that created and serves this endpoint.
    ///
    /// The call-endpoint registry indexes by this so a task's endpoints can
    /// be torn down when it exits.
    #[must_use]
    pub fn owner(&self) -> u64 {
        self.owner
    }

    /// The process instance that bound this endpoint: what a mint aimed at
    /// its server resolves, where [`Self::owner`]'s number may since have
    /// been issued to a successor.
    #[must_use]
    pub fn owner_instance(&self) -> ProcId {
        self.owner_instance
    }

    /// Note each caller in the registry's `index` the first time its lane
    /// opens here, so its exit visits this endpoint; an index given already
    /// stays.
    pub fn note_senders_in(&self, index: Arc<SenderIndex<u64>>) {
        self.inner.lock().noted.note_in(index);
    }

    /// `true` once [`Self::destroy`] has run.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.state.load(Ordering::Acquire) == state::CLOSED
    }

    /// Number of outstanding calls (posted, in service, or unclaimed) across
    /// every caller.
    ///
    /// Snapshot only; production paths must not branch on it.
    #[must_use]
    pub fn outstanding(&self) -> usize {
        self.inner
            .lock()
            .lanes
            .iter()
            .map(|(_, lane)| lane.outstanding())
            .sum()
    }

    /// `true` if a posted request is waiting to be received (the readiness a
    /// wait-set member of kind `Endpoint` observes).
    ///
    /// Non-consuming: the subsequent [`recv_call`](Self::recv_call) is what
    /// takes the request. A closed endpoint is never ready (its lanes were
    /// cleared by [`destroy`](Self::destroy) and stay empty).
    #[must_use]
    pub fn has_pending(&self) -> bool {
        self.inner.lock().lanes.has_turn()
    }

    /// Mark the endpoint closed and cancel every in-flight call, answering the
    /// threads that leaves to be woken.
    ///
    /// Idempotent and fail-closed: subsequent [`post`](Self::post)s return
    /// [`Errno::NotFound`], outstanding [`take_reply`](Self::take_reply)s
    /// observe [`ReplyOutcome::Cancelled`], and any buffered request/reply
    /// bytes are wiped as they are dropped. Records one
    /// [`AuditEvent::CallEndpointDestroyed`], and forgets in its registry's
    /// index every caller it noted. Its answer may be dropped unwoken only for
    /// an endpoint nobody can be waiting on.
    pub fn destroy<S: Sink + ?Sized>(&self, audit: &S) -> Destroyed {
        self.state.store(state::CLOSED, Ordering::Release);
        // Taking the lanes, the in-service table and the noted callers
        // wholesale is a pointer swap, so the buffers wipe and free themselves
        // *after* the lock is released — the heap's own lock never nests
        // inside this endpoint's critical section.
        let (lanes, in_service, noted, room, watchers) = {
            let mut g = self.inner.lock();
            g.pending = 0;
            (
                g.lanes.take_all(),
                core::mem::replace(&mut g.serving, serving()),
                g.noted.take(),
                g.room.take_everyone(),
                g.watchers.take_everyone(),
            )
        };
        drop(in_service);
        noted.forget(self.id);
        let cancelled: usize = lanes.iter().map(|(_, lane)| lane.outstanding()).sum();
        let mut id_buf = [0u8; 16];
        let mut n_buf = [0u8; 12];
        record(
            audit,
            AuditEvent::CallEndpointDestroyed,
            &[
                Field {
                    key: "endpoint",
                    value: tairix_log::FieldValue::Str(format_hex_u64(self.id.0, &mut id_buf)),
                },
                Field {
                    key: "cancelled",
                    value: tairix_log::FieldValue::Str(format_usize(cancelled, &mut n_buf)),
                },
            ],
        );
        Destroyed {
            lanes,
            room,
            watchers,
        }
    }

    /// Cancel every in-flight call posted by the process `sender`, which has
    /// exited: queued requests are dropped before service, in-service
    /// tickets are retired (a later [`reply`](Self::reply) for one is
    /// refused fail-closed, its bytes going nowhere), and unclaimed
    /// replies are discarded, every buffer wiped as it drops. Returns the
    /// number of calls cancelled. It is forgotten among the callers noted
    /// here, so its number, drawn again once its teardown ends, is noted
    /// afresh.
    ///
    /// Without this, a dead caller's queued request would later be served
    /// on its ticket — the observed metal defect: an unloaded USB class
    /// driver's final request survived its death, was held by the
    /// host-controller driver after a fault recovery, and wedged the
    /// single-URB transport against the replacement driver. Records one
    /// [`AuditEvent::CallPosterVanished`] when anything was cancelled.
    pub fn cancel_posted_by<S: Sink + ?Sized>(&self, sender: u64, audit: &S) -> usize {
        // The lane is moved out whole, so nothing is freed inside the critical
        // section.
        let (lane, watched) = {
            let mut g = self.inner.lock();
            let Inner {
                lanes,
                serving,
                pending,
                noted,
                room,
                watchers,
                ..
            } = &mut *g;
            noted.sender_ended(sender);
            // Its threads have ended, so nothing it waited or watched with is
            // woken, whether or not it still held a lane.
            room.take_sender(sender);
            let watched = watchers.take_ended(sender);
            let lane = lanes.remove(sender);
            if let Some(lane) = &lane {
                *pending -= lane.pending.len();
                for call in &lane.in_service {
                    serving.remove(&call.ticket);
                }
            }
            (lane, watched)
        };
        drop(watched);
        let Some(lane) = lane else {
            return 0;
        };
        let cancelled = lane.outstanding();
        drop(lane);
        if cancelled > 0 {
            let mut id_buf = [0u8; 16];
            let mut sender_buf = [0u8; 16];
            let mut n_buf = [0u8; 12];
            record(
                audit,
                AuditEvent::CallPosterVanished,
                &[
                    Field {
                        key: "endpoint",
                        value: tairix_log::FieldValue::Str(format_hex_u64(self.id.0, &mut id_buf)),
                    },
                    Field {
                        key: "sender",
                        value: tairix_log::FieldValue::Str(format_hex_u64(sender, &mut sender_buf)),
                    },
                    Field {
                        key: "cancelled",
                        value: tairix_log::FieldValue::Str(format_usize(cancelled, &mut n_buf)),
                    },
                ],
            );
        }
        cancelled
    }

    /// [`Self::post_within`] for a reaped call whose caller takes any answer
    /// the endpoint allows: an in-kernel client, or a posted call whose answer
    /// is collected into a buffer named only then.
    ///
    /// # Errors
    ///
    /// As [`Self::post_within`].
    pub fn post<S: Sink + ?Sized>(
        &self,
        caller: &TaskCapabilities,
        poster_sched: u64,
        request: &[u8],
        deadline: u64,
        sender_limit: u64,
        audit: &S,
    ) -> Result<CallTicket, Errno> {
        self.post_within(
            caller,
            (poster_sched, Collector::Reaper),
            request,
            usize::MAX,
            deadline,
            sender_limit,
            audit,
        )
    }

    /// Post `request`, its caller taking at most `reply_cap` bytes of answer,
    /// and obtain the [`CallTicket`] correlating its reply.
    ///
    /// The kernel enforces every check, mirroring [`Port::send`](crate::port::Port::send):
    ///
    /// 1. **Lock-free fast path.** A destroyed endpoint returns
    ///    [`Errno::NotFound`] without taking the lock and records one
    ///    [`AuditEvent::CallPostToClosedEndpoint`].
    /// 2. **Capability check.** Every capability in `required_send_caps` must
    ///    be in `caller.effective()`, else [`Errno::PermissionDenied`] +
    ///    [`AuditEvent::CallPostDenied`].
    /// 3. **Size check.** The request must be `<= max_request` (bounded again
    ///    by [`IPC_MESSAGE_MAX_PAYLOAD_LEN`]), else [`Errno::MessageTooLarge`]
    ///    + [`AuditEvent::CallRequestTooLarge`].
    /// 4. **Charge.** The call's [`call_charge`](CallEndpointLimits::call_charge)
    ///    is taken from the caller's own `ipc-queue-bytes` budget under
    ///    `sender_limit`, else [`Errno::LimitExceeded`] +
    ///    [`AuditEvent::IpcSenderLimitReached`].
    /// 5. **Uncollected check.** If the caller holds [`IPC_SENDER_DEPTH_MAX`]
    ///    or more answers it has not collected, [`Errno::LimitExceeded`] +
    ///    [`AuditEvent::IpcSenderLimitReached`], whatever its depth: only its
    ///    collecting enough to hold fewer lets it post again, so this refusal
    ///    is never waited out. The calls it posted below that may all be
    ///    answered, so it can come to hold up to its depth more.
    /// 6. **Depth check.** If the caller already has the endpoint's per-caller
    ///    depth of calls waiting on the server, or each slot it has free is
    ///    held by another of its threads waiting for room,
    ///    [`Errno::WouldBlock`] + [`AuditEvent::CallQueueFull`] — the server
    ///    answering one of them is what makes room. Its uncollected answers
    ///    never count toward it, and a slot `poster_sched` was handed is its
    ///    own.
    ///
    /// The caller's lane grows with its calls, the growth charged under
    /// `sender_limit` like the call itself and refused past it the same way.
    ///
    /// On success the request is held in the call's room ([`CallPayload`]), a
    /// kernel-owned buffer of the larger of the request and `reply_cap`, at
    /// most `max_reply` — so a request that carried a passphrase, key, or
    /// capability token is wiped when the endpoint releases it, however the
    /// call ends, and its answer needs no memory — a fresh ticket is minted,
    /// and one [`AuditEvent::CallPosted`] is emitted. An answer longer than
    /// `reply_cap` completes the call holding nothing
    /// ([`CallPayload::is_too_long`]). The returned ticket is later
    /// surrendered to [`take_reply`](Self::take_reply) by the *same* caller
    /// process.
    ///
    /// `poster_sched` is the posting task's kernel-attested *scheduler* id
    /// (never a caller-supplied value): [`reply`](Self::reply) names it among
    /// the threads to wake so the syscall layer wakes exactly this caller
    /// rather than broadcasting to every parked one. An in-kernel poster with
    /// no scheduler identity passes `0`, which only the broadcast wake reaches.
    /// `collector` says who takes the answer: a [`Collector::Poster`] blocked
    /// in the call takes it alone.
    ///
    /// `deadline` is the absolute monotonic time (ns) after which an
    /// unanswered request is reaped as [`ReplyOutcome::TimedOut`] by
    /// [`take_reply`](Self::take_reply); [`u64::MAX`] means no deadline (the
    /// deadline-less `ipc_call` park).
    ///
    /// # Errors
    ///
    /// As enumerated above, plus [`Errno::OutOfMemory`] if the call's room, or
    /// what its lane and service will need, cannot be allocated: the caller's
    /// answer, so no server is handed a call without room for its answer.
    #[allow(
        clippy::too_many_arguments,
        reason = "who posts, what, the answer it takes, until when and its budget are independent"
    )]
    pub fn post_within<S: Sink + ?Sized>(
        &self,
        caller: &TaskCapabilities,
        (poster_sched, collector): (u64, Collector),
        request: &[u8],
        reply_cap: usize,
        deadline: u64,
        sender_limit: u64,
        audit: &S,
    ) -> Result<CallTicket, Errno> {
        let mut id_buf = [0u8; 16];
        let mut sender_buf = [0u8; 16];
        let mut len_buf = [0u8; 12];
        let id_field = Field {
            key: "endpoint",
            value: tairix_log::FieldValue::Str(format_hex_u64(self.id.0, &mut id_buf)),
        };
        let sender_field = Field {
            key: "sender",
            value: tairix_log::FieldValue::Str(format_hex_u64(caller.process().0, &mut sender_buf)),
        };
        let len_field = Field {
            key: "len",
            value: tairix_log::FieldValue::Str(format_usize(request.len(), &mut len_buf)),
        };

        // 1. Fast path: reject posts to a closed endpoint without locking.
        if self.state.load(Ordering::Acquire) == state::CLOSED {
            record(
                audit,
                AuditEvent::CallPostToClosedEndpoint,
                &[id_field, sender_field],
            );
            return Err(Errno::NotFound);
        }

        // 2. Capability check.
        if !self.required_send_caps.is_subset_of(caller.effective()) {
            record(audit, AuditEvent::CallPostDenied, &[id_field, sender_field]);
            return Err(Errno::PermissionDenied);
        }

        // 3. Size check (endpoint-local plus the global ABI cap), computed in
        //    `u64` so a 32-bit target (wasm32) rejects oversize correctly.
        let effective_max = u64::from(self.max_request).min(u64::from(IPC_MESSAGE_MAX_PAYLOAD_LEN));
        if request.len() as u64 > effective_max {
            record(
                audit,
                AuditEvent::CallRequestTooLarge,
                &[id_field, sender_field, len_field],
            );
            return Err(Errno::MessageTooLarge);
        }

        // 4. The caller pays for its own call, whatever the server does.
        let charge =
            match caller
                .charges()
                .charge(LimitKind::IpcQueueBytes, self.call_charge, sender_limit)
            {
                Ok(charge) => charge,
                Err(err) => {
                    record(
                        audit,
                        AuditEvent::IpcSenderLimitReached,
                        &[id_field, sender_field],
                    );
                    return Err(err);
                }
            };

        // The call's room is made *before* the lock, for the request now and
        // the most of an answer its caller can take later: it wipes itself on
        // drop, so a request refused below leaves no plaintext behind, and the
        // allocation stays out of the critical section.
        let bound = usize::try_from(self.max_reply).unwrap_or(usize::MAX);
        let answer_cap = reply_cap.min(bound);
        let request = match CallPayload::holding(request, answer_cap) {
            Ok(room) => room,
            Err(err) => {
                record(
                    audit,
                    AuditEvent::PayloadAllocFailed,
                    &[id_field, sender_field, len_field],
                );
                return Err(err.as_errno());
            }
        };

        let posted = self.enqueue(
            caller,
            sender_limit,
            PendingCall {
                ticket: 0,
                wakes: Wakes::posted(poster_sched, collector),
                origin: caller.attest_origin(),
                deadline,
                answer_cap,
                request,
                charge,
            },
        );
        Self::record_post(posted, [id_field, sender_field, len_field], audit)
    }

    /// Record how a post that reached the lock ended, and answer it.
    fn record_post<S: Sink + ?Sized>(
        posted: Result<u64, Errno>,
        [id_field, sender_field, len_field]: [Field<'_>; 3],
        audit: &S,
    ) -> Result<CallTicket, Errno> {
        let (event, fields, answer) = match posted {
            Ok(ticket) => (
                AuditEvent::CallPosted,
                &[id_field, sender_field, len_field][..],
                Ok(CallTicket(ticket)),
            ),
            Err(Errno::NotFound) => (
                AuditEvent::CallPostToClosedEndpoint,
                &[id_field, sender_field][..],
                Err(Errno::NotFound),
            ),
            // The caller's own calls fill its depth; the server answering one is
            // what makes room, so this is back-pressure on the caller alone.
            Err(Errno::WouldBlock) => (
                AuditEvent::CallQueueFull,
                &[id_field, sender_field][..],
                Err(Errno::WouldBlock),
            ),
            // The caller's own limits refuse it, never the heap: its budget,
            // paying for its lane included, or the answers it left uncollected.
            Err(Errno::LimitExceeded) => (
                AuditEvent::IpcSenderLimitReached,
                &[id_field, sender_field][..],
                Err(Errno::LimitExceeded),
            ),
            Err(err) => (
                AuditEvent::PayloadAllocFailed,
                &[id_field, sender_field, len_field][..],
                Err(err),
            ),
        };
        record(audit, event, fields);
        answer
    }

    /// Put `call` at the back of its caller's lane, minting its ticket, once
    /// the lane has room for it and for everything it will need later.
    ///
    /// The lane is made outside the lock when the caller has none and no spare
    /// is free, and is paid for by the caller, as a spare it takes is; whatever
    /// is not kept — that lane, or the refused call with its payload and charge
    /// — drops after the lock is released.
    fn enqueue(
        &self,
        caller: &TaskCapabilities,
        sender_limit: u64,
        call: PendingCall,
    ) -> Result<u64, Errno> {
        let sender = caller.process().0;
        let poster_task = call.wakes.poster;
        let mut fresh: Option<CallLane> = None;
        let mut call = Some(call);
        let posted = loop {
            let mut g = self.inner.lock();
            // `destroy()` may have raced the post's fast path.
            if self.state.load(Ordering::Acquire) == state::CLOSED {
                break Err(Errno::NotFound);
            }
            // A caller is noted as its lane opens, so one that held a lane
            // already is noted.
            let made = match g.lanes.open(sender, &mut fresh) {
                Ok(Opened::Held) => false,
                Ok(Opened::Made) => true,
                Ok(Opened::NeedsFresh) => {
                    drop(g);
                    match self.fresh_lane(caller, sender_limit) {
                        Ok(lane) => fresh = Some(lane),
                        Err(err) => break Err(err),
                    }
                    continue;
                }
                Err(err) => break Err(err),
            };
            // A spare is paid for by the caller that takes it.
            let paid = match g.lanes.get_mut(sender) {
                Some(lane) if lane.paid.is_none() => caller
                    .charges()
                    .charge(LimitKind::IpcQueueBytes, lane.storage(), sender_limit)
                    .map(|paid| lane.paid = Some(paid)),
                Some(_) => Ok(()),
                None => Err(Errno::OutOfMemory),
            };
            // Past the ceiling no room waited for helps, so it refuses first. A
            // lane at its depth takes nothing whatever the room records say,
            // and a slot handed to a sibling waiting for room is that sibling's.
            let room = match g.lanes.get(sender) {
                Some(lane) if lane.completed.len() >= IPC_SENDER_DEPTH_MAX => {
                    Err(Errno::LimitExceeded)
                }
                Some(lane) => {
                    let free = self.free_in(Some(lane));
                    if free > 0 && g.room.has_room(poster_task, sender, free) {
                        Ok(())
                    } else {
                        Err(Errno::WouldBlock)
                    }
                }
                None => Err(Errno::OutOfMemory),
            };
            // The last ticket is never issued, so a reap of it names no call.
            let numbered = if g.next_ticket == tairix_abi::CALL_TICKET_NONE {
                Err(Errno::LimitExceeded)
            } else {
                Ok(())
            };
            let admitted = paid
                .and(room)
                .and(numbered)
                .and_then(|()| g.reserve_post(sender, self.per_sender, sender_limit));
            let admitted = if made {
                admitted.and_then(|()| g.noted.note(sender, self.id, self.is_closed()))
            } else {
                admitted
            };
            if let Err(err) = admitted {
                let idle = g.lanes.retire_if_idle(sender);
                drop(g);
                drop(idle);
                break Err(err);
            }
            let inner = &mut *g;
            let (Some(lane), Some(mut queued)) = (inner.lanes.get_mut(sender), call.take()) else {
                break Err(Errno::OutOfMemory);
            };
            let ticket = inner.next_ticket;
            inner.next_ticket += 1;
            inner.pending += 1;
            queued.ticket = ticket;
            lane.timed += usize::from(queued.deadline != u64::MAX);
            lane.pending.push_back(queued);
            // A slot the poster was handed while it waited is used.
            inner.room.consume(poster_task);
            break Ok(ticket);
        };
        drop(fresh);
        drop(call);
        posted
    }

    /// A lane for `caller`, made outside any lock and paid for by it.
    fn fresh_lane(&self, caller: &TaskCapabilities, sender_limit: u64) -> Result<CallLane, Errno> {
        let mut lane = CallLane::fresh(self.per_sender).map_err(|_| Errno::OutOfMemory)?;
        lane.paid = Some(caller.charges().charge(
            LimitKind::IpcQueueBytes,
            lane.storage(),
            sender_limit,
        )?);
        Ok(lane)
    }

    /// Take the next request in turn for the server to service, if it fits a
    /// buffer of `max_copy` bytes.
    ///
    /// Callers are served in turn — each caller's own requests oldest first —
    /// so a caller with many requests queued waits behind one from every other
    /// caller rather than ahead of them all. Returns [`RecvCall::Empty`] when
    /// nothing is pending (the server should park and retry — this never
    /// blocks), [`RecvCall::TooLarge`] when the next request exceeds
    /// `max_copy` (left queued, its turn kept, so no request is lost), or
    /// [`RecvCall::Received`] with the call moved into service so a later
    /// [`reply`](Self::reply) can match it. Performs no capability check: the
    /// server's authority is fixed at [`create`](Self::create) time, exactly
    /// like [`Port::recv`](crate::port::Port::recv); the syscall layer gates
    /// the caller against [`required_recv_caps`](Self::required_recv_caps).
    /// Never allocates.
    #[must_use]
    pub fn recv_call(&self, max_copy: usize) -> RecvCall {
        let Ok(received) = self.take_call(
            max_copy,
            |_, _| Ok::<(), core::convert::Infallible>(()),
            |_, request| request,
        );
        match received {
            Taken::Empty => RecvCall::Empty,
            Taken::TooLarge { request_len } => RecvCall::TooLarge { request_len },
            Taken::Call {
                ticket,
                sender,
                kept: request,
                ..
            } => RecvCall::Received(ReceivedCall {
                ticket,
                sender,
                request,
            }),
        }
    }

    /// [`Self::recv_call`], the request and its ticket handed to `deliver`
    /// under the lock first and the call taken into service only once
    /// `deliver` has them, its room kept for the answer at once: a request a
    /// server's buffer refuses stays queued with its turn, rather than taken
    /// into service and answered empty for want of a server that saw it.
    ///
    /// # Errors
    ///
    /// What `deliver` refused with; the request stays queued.
    pub fn recv_call_with<E>(
        &self,
        max_copy: usize,
        deliver: impl FnOnce(CallTicket, &[u8]) -> Result<(), E>,
    ) -> Result<RecvDelivered, E> {
        let received = self.take_call(max_copy, deliver, |call, mut request| {
            request.wipe();
            call.room = Some(request);
        })?;
        Ok(match received {
            Taken::Empty => RecvDelivered::Empty,
            Taken::TooLarge { request_len } => RecvDelivered::TooLarge { request_len },
            Taken::Call { ticket, len, .. } => RecvDelivered::Call { ticket, len },
        })
    }

    /// The next request in turn that fits `max_copy` bytes, handed to
    /// `deliver` under the lock and then taken into service, `keep` deciding
    /// what becomes of its payload: handed out, or kept as the answer's room.
    fn take_call<E, T>(
        &self,
        max_copy: usize,
        deliver: impl FnOnce(CallTicket, &[u8]) -> Result<(), E>,
        keep: impl FnOnce(&mut InServiceCall, CallPayload) -> T,
    ) -> Result<Taken<T>, E> {
        let mut g = self.inner.lock();
        let Inner {
            lanes,
            serving,
            pending,
            ..
        } = &mut *g;
        let Some(sender) = lanes.next_turn() else {
            return Ok(Taken::Empty);
        };
        let Some(lane) = lanes.get_mut(sender) else {
            return Ok(Taken::Empty);
        };
        let Some(request_len) = lane.pending.front().map(|c| c.request.len()) else {
            return Ok(Taken::Empty);
        };
        // Refuse to dequeue a request the server's buffer cannot hold: leave
        // it queued and report its size so the server can resize (the kernel
        // maps this to `BufferTooSmall`).
        if request_len > max_copy {
            return Ok(Taken::TooLarge { request_len });
        }
        // The room was reserved when the call was posted, so neither record
        // below allocates; without it the call is left queued.
        if lane.in_service.len() == lane.in_service.capacity()
            || serving.len() == serving.capacity()
        {
            return Ok(Taken::Empty);
        }
        if let Some(front) = lane.pending.front() {
            deliver(CallTicket(front.ticket), front.request.as_bytes())?;
        }
        let Some(call) = lane.pending.pop_front() else {
            return Ok(Taken::Empty);
        };
        let still_waiting = !lane.pending.is_empty();
        let PendingCall {
            ticket,
            wakes,
            origin,
            deadline,
            answer_cap,
            request,
            charge,
        } = call;
        let mut call = InServiceCall {
            ticket,
            origin,
            wakes,
            deadline,
            answer_cap,
            room: None,
            charge,
        };
        let kept = keep(&mut call, request);
        lane.in_service.push(call);
        let _ = serving.try_insert(ticket, sender);
        *pending -= 1;
        lanes.end_turn(still_waiting);
        Ok(Taken::Call {
            ticket: CallTicket(ticket),
            sender,
            len: request_len,
            kept,
        })
    }

    /// The kernel-attested [`Origin`] of the caller that posted the
    /// in-service call identified by `ticket`.
    ///
    /// Returns [`None`] unless `ticket` names a call this endpoint has handed
    /// to the server via [`recv_call`](Self::recv_call) and not yet replied —
    /// so a server reads a caller's identity only while actively servicing
    /// that caller's request, never for a pending, completed, or unknown
    /// ticket (fail closed). The origin was snapshotted from the caller's own
    /// kernel state at [`post`](Self::post) time and is unforgeable by the
    /// caller; the syscall layer additionally confirms the reader owns this
    /// endpoint before exposing it.
    #[must_use]
    pub fn peer_origin(&self, ticket: CallTicket) -> Option<Origin> {
        let g = self.inner.lock();
        let sender = *g.serving.get(&ticket.0)?;
        g.lanes
            .get(sender)?
            .in_service
            .iter()
            .find(|call| call.ticket == ticket.0)
            .map(|call| call.origin)
    }

    /// Hand back `call`'s room once its request has been read, wiped, so the
    /// answer is written there and its reply needs no memory. A call no longer
    /// in service — withdrawn, timed out, or its caller gone — takes nothing,
    /// and the room is dropped once the lock is released.
    pub fn keep_room(&self, call: ReceivedCall) {
        let ReceivedCall {
            ticket,
            request: mut room,
            ..
        } = call;
        room.wipe();
        self.return_room(ticket.0, room);
    }

    /// Give `room` to the in-service call `ticket` should it hold none,
    /// dropping it once the lock is released otherwise.
    fn return_room(&self, ticket: u64, room: CallPayload) {
        let mut room = Some(room);
        {
            let mut g = self.inner.lock();
            let held = Self::in_service(&mut g, ticket);
            if let Some(call) = held.filter(|call| call.room.is_none()) {
                call.room = room.take();
            }
        }
        drop(room);
    }

    /// The call `ticket` while it is in service.
    fn in_service(inner: &mut Inner, ticket: u64) -> Option<&mut InServiceCall> {
        let sender = inner.serving.get(&ticket).copied()?;
        let lane = inner.lanes.get_mut(sender)?;
        lane.in_service
            .iter_mut()
            .find(|call| call.ticket == ticket)
    }

    /// Deliver `reply` for the in-service call identified by `ticket`, written
    /// into the room the call kept ([`Self::keep_room`]) with the lock
    /// released, so it allocates nothing and holds no lock for the copy. A
    /// call whose room was not handed back is answered in one made for it: the
    /// only way a reply can need memory. A reply longer than the call's caller
    /// can take completes the call holding nothing, for its caller to be told
    /// so ([`CallPayload::is_too_long`]).
    ///
    /// The reply must be `<= max_reply` (bounded again by
    /// [`IPC_MESSAGE_MAX_PAYLOAD_LEN`]) and `ticket` must name a call the
    /// server is currently servicing (received but not yet replied), before
    /// and once the answer is written; otherwise the reply is refused
    /// fail-closed and one [`AuditEvent::CallReplyDenied`] is emitted. On
    /// success the reply is
    /// buffered in its caller's lane, one [`AuditEvent::CallReplied`] is
    /// emitted, and the threads to wake are returned: those the call's answer
    /// concerns, the caller's thread the slot it freed was handed to, and,
    /// when neither the call's poster nor its awaiter watches for its caller's
    /// answers, those that do.
    ///
    /// No capability check: the single bound server's authority is fixed at
    /// create time.
    ///
    /// # Errors
    ///
    /// * [`Errno::MessageTooLarge`] if the reply exceeds `max_reply`.
    /// * [`Errno::NotFound`] if `ticket` is not currently in service (unknown,
    ///   already replied, or cancelled by [`destroy`](Self::destroy)).
    /// * [`Errno::OutOfMemory`] if the call kept no room and none can be made
    ///   for its answer.
    pub fn reply<S: Sink + ?Sized>(
        &self,
        ticket: CallTicket,
        reply: &[u8],
        audit: &S,
    ) -> Result<Woken, Errno> {
        let Ok(answered) = self.answer_with(ticket, reply.len(), None, audit, copying(reply));
        answered
    }

    /// Deliver the `len`-byte answer `fill` writes into the in-service call
    /// `ticket`'s room, with the lock released: the copy a server's answer is
    /// taken through from memory the endpoint cannot see. A failed `fill`
    /// leaves the call in service, its room wiped, and answers its error, so a
    /// fill that can be retried — a page the server has yet to touch — is
    /// simply run again. A call withdrawn while `fill` runs is not answered.
    ///
    /// # Errors
    ///
    /// The outer error is `fill`'s; the inner one as [`Self::reply`]'s.
    pub fn reply_from<S: Sink + ?Sized, E>(
        &self,
        ticket: CallTicket,
        len: usize,
        audit: &S,
        fill: impl FnMut(&mut [u8]) -> Result<(), E>,
    ) -> Result<Result<Woken, Errno>, E> {
        self.answer_with(ticket, len, None, audit, fill)
    }

    /// Answer `call`, as [`Self::recv_call`] handed it over, with `reply`
    /// written over its request in the room the request came in, so the reply
    /// needs no memory. A call withdrawn meanwhile is refused as
    /// [`Self::reply`] refuses it, its room dropped once the lock is released.
    ///
    /// # Errors
    ///
    /// As [`Self::reply`], but never [`Errno::OutOfMemory`].
    pub fn reply_with<S: Sink + ?Sized>(
        &self,
        call: ReceivedCall,
        reply: &[u8],
        audit: &S,
    ) -> Result<Woken, Errno> {
        let ReceivedCall {
            ticket, request, ..
        } = call;
        let Ok(answered) =
            self.answer_with(ticket, reply.len(), Some(request), audit, copying(reply));
        answered
    }

    /// Answer the in-service call `ticket` with the `len` bytes `fill` writes:
    /// into `brought` when given, else the room the call kept, else one made
    /// for it, refused and recorded as [`Self::reply`] describes.
    fn answer_with<S: Sink + ?Sized, E>(
        &self,
        ticket: CallTicket,
        len: usize,
        brought: Option<CallPayload>,
        audit: &S,
        mut fill: impl FnMut(&mut [u8]) -> Result<(), E>,
    ) -> Result<Result<Woken, Errno>, E> {
        let mut id_buf = [0u8; 16];
        let mut ticket_buf = [0u8; 16];
        let mut len_buf = [0u8; 12];
        let id_field = Field {
            key: "endpoint",
            value: tairix_log::FieldValue::Str(format_hex_u64(self.id.0, &mut id_buf)),
        };
        let ticket_field = Field {
            key: "ticket",
            value: tairix_log::FieldValue::Str(format_hex_u64(ticket.0, &mut ticket_buf)),
        };
        let len_field = Field {
            key: "len",
            value: tairix_log::FieldValue::Str(format_usize(len, &mut len_buf)),
        };

        let effective_max = u64::from(self.max_reply).min(u64::from(IPC_MESSAGE_MAX_PAYLOAD_LEN));
        if len as u64 > effective_max {
            record(
                audit,
                AuditEvent::CallReplyDenied,
                &[id_field, ticket_field, len_field, REPLY_DENIED_OVERSIZE],
            );
            return Ok(Err(Errno::MessageTooLarge));
        }

        let mut brought = brought;
        loop {
            match self.answer(ticket.0, len, &mut brought, &mut fill) {
                Ok(woken) => {
                    record(
                        audit,
                        AuditEvent::CallReplied,
                        &[id_field, ticket_field, len_field],
                    );
                    return Ok(Ok(woken));
                }
                Err(Unanswered::Unknown) => {
                    drop(brought);
                    record(
                        audit,
                        AuditEvent::CallReplyDenied,
                        &[id_field, ticket_field, REPLY_DENIED_UNKNOWN_TICKET],
                    );
                    return Ok(Err(Errno::NotFound));
                }
                Err(Unanswered::NotServing) => {
                    drop(brought);
                    record(audit, AuditEvent::CallReplyLate, &[id_field, ticket_field]);
                    return Ok(Err(Errno::NotFound));
                }
                Err(Unanswered::Unfilled(err)) => return Err(err),
                // Made outside the lock, and wiped on drop like every room.
                Err(Unanswered::Roomless) => match CallPayload::empty(len) {
                    Ok(room) => brought = Some(room),
                    Err(err) => {
                        record(
                            audit,
                            AuditEvent::PayloadAllocFailed,
                            &[id_field, ticket_field, len_field],
                        );
                        return Ok(Err(err.as_errno()));
                    }
                },
            }
        }
    }

    /// One attempt at answering the in-service call `ticket`, answering the
    /// threads to wake: the answer `fill` writes lands in `brought`, else in
    /// the room the call kept, taken out under the lock and written with it
    /// released, and goes back where it came from should the fill fail. One
    /// longer than its caller can take completes the call holding nothing.
    fn answer<E>(
        &self,
        ticket: u64,
        len: usize,
        brought: &mut Option<CallPayload>,
        fill: &mut impl FnMut(&mut [u8]) -> Result<(), E>,
    ) -> Result<Woken, Unanswered<E>> {
        let mut g = self.inner.lock();
        let Some(call) = Self::in_service(&mut g, ticket) else {
            return Err(if ticket < g.next_ticket {
                Unanswered::NotServing
            } else {
                Unanswered::Unknown
            });
        };
        if len > call.answer_cap {
            let kept = call.room.take();
            let completed = self.complete(&mut g, ticket, CallPayload::answer_too_long());
            drop(g);
            drop((kept, brought.take()));
            return Self::published(completed);
        }
        let taken = match brought.take() {
            Some(room) => Some((room, false)),
            None => call.room.take().map(|room| (room, true)),
        };
        drop(g);
        let Some((mut room, kept)) = taken else {
            return Err(Unanswered::Roomless);
        };
        match room.refill(len, fill) {
            Some(Ok(())) => {
                let mut g = self.inner.lock();
                let completed = self.complete(&mut g, ticket, room);
                drop(g);
                Self::published(completed)
            }
            Some(Err(err)) => {
                self.give_back(ticket, room, kept, brought);
                Err(Unanswered::Unfilled(err))
            }
            None => {
                self.give_back(ticket, room, kept, brought);
                Err(Unanswered::Roomless)
            }
        }
    }

    /// Move the in-service call `ticket` to its caller's answered calls with
    /// `answer`, answering the threads to wake and the room the call kept, or
    /// handing `answer` back when the call is no longer in service.
    fn complete(
        &self,
        inner: &mut Inner,
        ticket: u64,
        answer: CallPayload,
    ) -> Result<(Woken, Option<CallPayload>), CallPayload> {
        let Inner {
            lanes,
            serving,
            room: waiters,
            watchers,
            ..
        } = inner;
        let Some(sender) = serving.get(&ticket).copied() else {
            return Err(answer);
        };
        let Some(lane) = lanes.get_mut(sender) else {
            return Err(answer);
        };
        let Some(pos) = lane.in_service.iter().position(|c| c.ticket == ticket) else {
            return Err(answer);
        };
        // Room for the answer was reserved at post, so the push below never
        // allocates.
        if lane.completed.len() >= lane.completed.capacity() {
            return Err(answer);
        }
        let InServiceCall {
            wakes,
            deadline,
            room: kept,
            charge,
            ..
        } = lane.in_service.swap_remove(pos);
        lane.timed -= usize::from(deadline != u64::MAX);
        let free = self.free_in(Some(&*lane));
        lane.completed.push(CompletedCall {
            ticket,
            reply: answer,
            awaiter: wakes.awaiter,
            _charge: charge,
        });
        serving.remove(&ticket);
        let watchers = if wakes.awaited() {
            RoomWake::none()
        } else {
            watchers.take_answered(sender, wakes.tasks())
        };
        let woken = Woken {
            answer: Some(wakes),
            room: waiters.hand_out(sender, free),
            watchers,
        };
        Ok((woken, kept))
    }

    /// The threads a completion wakes, or the refusal of an answer whose call
    /// is no longer in service; what either leaves is dropped here, once the
    /// lock is released.
    fn published<E>(
        completed: Result<(Woken, Option<CallPayload>), CallPayload>,
    ) -> Result<Woken, Unanswered<E>> {
        completed
            .map(|(woken, _kept)| woken)
            .map_err(|_withdrawn| Unanswered::NotServing)
    }

    /// Return a room whose fill failed where it came from: the call that kept
    /// it, or `brought`.
    fn give_back(
        &self,
        ticket: u64,
        room: CallPayload,
        kept: bool,
        brought: &mut Option<CallPayload>,
    ) {
        if kept {
            self.return_room(ticket, room);
        } else {
            *brought = Some(room);
        }
    }

    /// Claim the reply for `ticket` on behalf of `claimant` (the process that
    /// posted it), as of monotonic time `now` (ns).
    ///
    /// This is the caller's poll step; it never blocks and never allocates.
    /// The ticket is the unforgeable authority, and only `claimant`'s own lane
    /// is searched, so a ticket another process holds is indistinguishable
    /// from one that never existed.
    ///
    /// * [`ReplyOutcome::Ready`] — the reply is available; its bytes are
    ///   returned and the ticket retired.
    /// * [`ReplyOutcome::TimedOut`] — the ticket's per-post `deadline` has
    ///   passed with no reply; the ticket is retired so a wedged callee fails
    ///   the caller closed rather than parking it forever, and the slot it
    ///   held is handed to a thread of `claimant` waiting for one, which the
    ///   outcome names.
    /// * [`ReplyOutcome::Pending`] — posted or in service, not yet replied,
    ///   and still inside its deadline.
    /// * [`ReplyOutcome::Cancelled`] — the endpoint was destroyed; abandon.
    /// * [`ReplyOutcome::Unknown`] — no such ticket for `claimant`.
    #[must_use]
    pub fn take_reply<S: Sink + ?Sized>(
        &self,
        claimant: u64,
        ticket: CallTicket,
        now: u64,
        audit: &S,
    ) -> ReplyOutcome {
        let Ok(outcome) = self.take_reply_with(claimant, ticket, now, audit, |_| {
            Ok::<(), core::convert::Infallible>(())
        });
        outcome
    }

    /// [`Self::take_reply`], a ready answer handed to `deliver` under the
    /// endpoint's lock first and the ticket retired only once `deliver` has
    /// it: an answer its reader cannot take now — a buffer too small for it,
    /// or one refusing the copy — stays for the reader to claim again rather
    /// than going with its ticket.
    ///
    /// # Errors
    ///
    /// What `deliver` refused with; the answer and its ticket stay.
    pub fn take_reply_with<S: Sink + ?Sized, E>(
        &self,
        claimant: u64,
        ticket: CallTicket,
        now: u64,
        audit: &S,
        deliver: impl FnOnce(&CallPayload) -> Result<(), E>,
    ) -> Result<ReplyOutcome, E> {
        let mut g = self.inner.lock();
        let closed = self.is_closed();
        let Inner {
            lanes,
            serving,
            pending,
            room: waiters,
            ..
        } = &mut *g;
        let Some(lane) = lanes.get_mut(claimant) else {
            return Ok(if closed {
                ReplyOutcome::Cancelled
            } else {
                ReplyOutcome::Unknown
            });
        };
        if let Some(pos) = lane.completed.iter().position(|c| c.ticket == ticket.0) {
            if let Some(done) = lane.completed.get(pos) {
                deliver(&done.reply)?;
            }
            let done = lane.completed.swap_remove(pos);
            let idle = lanes.retire_if_idle(claimant);
            let shed = g.shed_idle_room();
            drop(g);
            drop(idle);
            drop(shed);
            return Ok(ReplyOutcome::Ready(done.reply));
        }
        // A ticket still waiting, wherever it sits; its deadline decides
        // between a timeout and a live wait.
        let queued = lane.pending.iter().position(|c| c.ticket == ticket.0);
        let served = queued
            .is_none()
            .then(|| lane.in_service.iter().position(|c| c.ticket == ticket.0))
            .flatten();
        let deadline = match (queued, served) {
            (Some(pos), _) => lane.pending.get(pos).map(|c| c.deadline),
            (None, Some(pos)) => lane.in_service.get(pos).map(|c| c.deadline),
            (None, None) => None,
        };
        Ok(match deadline {
            None => ReplyOutcome::Unknown,
            Some(deadline) if deadline > now => ReplyOutcome::Pending,
            Some(deadline) => {
                // Retired from wherever it sits so a late reply for it is
                // refused fail-closed, and its place in the lane handed to a
                // thread of its caller waiting for one. The call is moved out
                // and dropped after the lock.
                lane.timed -= usize::from(deadline != u64::MAX);
                let mut dead_request = None;
                let mut dead_service = None;
                if let Some(pos) = queued {
                    dead_request = lane.pending.remove(pos);
                    *pending -= 1;
                } else if let Some(pos) = served {
                    dead_service = Some(lane.in_service.swap_remove(pos));
                    serving.remove(&ticket.0);
                }
                let emptied = queued.is_some() && lane.pending.is_empty();
                let freed = waiters.hand_out(claimant, self.free_in(Some(&*lane)));
                if emptied {
                    lanes.leave_turn(claimant);
                }
                let idle = lanes.retire_if_idle(claimant);
                let shed = g.shed_idle_room();
                drop(g);
                drop(dead_request);
                drop(dead_service);
                drop(idle);
                drop(shed);
                // Recorded here rather than at each caller: an in-kernel
                // caller never reaches the syscall dispatcher's audit, so
                // this is the only trace that the server missed its budget.
                let mut id_buf = [0u8; 16];
                let mut ticket_buf = [0u8; 16];
                record(
                    audit,
                    AuditEvent::CallTimedOut,
                    &[
                        Field {
                            key: "endpoint",
                            value: tairix_log::FieldValue::Str(format_hex_u64(
                                self.id.0,
                                &mut id_buf,
                            )),
                        },
                        Field {
                            key: "ticket",
                            value: tairix_log::FieldValue::Str(format_hex_u64(
                                ticket.0,
                                &mut ticket_buf,
                            )),
                        },
                    ],
                );
                ReplyOutcome::TimedOut(freed)
            }
        })
    }

    /// Whether a reaper's [`take_reply`](Self::take_reply) for `claimant` as
    /// of `now` would make progress — an answer no thread awaits is in, or
    /// such a call of the claimant's has timed out, or the endpoint is closed.
    /// The non-consuming peek a [`tairix_abi::WaitSourceKind::CallReply`]
    /// wait-set member scans: the woken owner drains with `take_reply`, never
    /// the wait. An awaited call is its awaiter's to take, so it is never
    /// reported here.
    #[must_use]
    pub fn has_ready_reply_for(&self, claimant: u64, now: u64) -> bool {
        // A torn-down endpoint is "ready" so the parked reaper wakes and
        // observes `Cancelled`/`NotFound` rather than parking forever.
        if self.is_closed() {
            return true;
        }
        let g = self.inner.lock();
        g.lanes.get(claimant).is_some_and(|lane| lane.reapable(now))
    }

    /// The nearest (soonest) per-ticket deadline across every outstanding
    /// call `claimant` posted that no thread awaits, or [`u64::MAX`] if it has
    /// none (or all are deadline-less). The wait-set layer folds this into its
    /// one-shot timer arming so a wedged callee's deadline wakes the parked
    /// reaper; an awaited call's deadline is its awaiter's own.
    #[must_use]
    pub fn next_deadline_for(&self, claimant: u64) -> u64 {
        let g = self.inner.lock();
        g.lanes
            .get(claimant)
            .filter(|lane| lane.timed > 0)
            .and_then(|lane| lane.reaped_deadlines().min())
            .unwrap_or(u64::MAX)
    }

    /// Make `waiter` the thread awaiting `claimant`'s call `ticket`, returning
    /// the deadline that wait is bounded by: [`u64::MAX`] for none, and for a
    /// call already answered or unknown, which the reap that follows settles
    /// at once.
    ///
    /// A reply wakes the call's awaiter and its poster rather than every
    /// reaper, so a call awaited from a thread other than its poster must name
    /// that thread instead. From here the answer is the awaiter's alone: no
    /// thread watching for the caller's answers is woken for it or sees it as
    /// ready, until [`Self::abandon_await`] gives it back.
    ///
    /// # Errors
    ///
    /// [`Errno::Busy`] when another of the process's threads awaits the call
    /// already: one answer wakes one awaiter.
    pub fn await_by(&self, claimant: u64, ticket: CallTicket, waiter: u64) -> Result<u64, Errno> {
        let mut g = self.inner.lock();
        let Some((wakes, deadline)) = g
            .lanes
            .get_mut(claimant)
            .and_then(|lane| lane.unanswered_mut(ticket.0))
        else {
            return Ok(u64::MAX);
        };
        wakes.await_by(waiter)?;
        Ok(deadline)
    }

    /// End `waiter`'s await of `claimant`'s call `ticket` without taking its
    /// answer, answering whom to wake: the call is a reaper's again, so an
    /// answer already in wakes the threads watching for the caller's answers,
    /// and one still to come wakes them when it lands. A watcher counts the
    /// call's deadline from its next wait, which is when it reads deadlines.
    /// A call `waiter` does not await is left as it is.
    pub fn abandon_await(&self, claimant: u64, ticket: CallTicket, waiter: u64) -> Woken {
        let mut g = self.inner.lock();
        let Inner {
            lanes, watchers, ..
        } = &mut *g;
        let Some(lane) = lanes.get_mut(claimant) else {
            return Woken::none();
        };
        if let Some((wakes, _)) = lane.unanswered_mut(ticket.0) {
            if wakes.awaiter == Some(waiter) {
                wakes.awaiter = None;
            }
            return Woken::none();
        }
        let Some(answered) = lane
            .completed
            .iter_mut()
            .find(|call| call.ticket == ticket.0 && call.awaiter == Some(waiter))
        else {
            return Woken::none();
        };
        answered.awaiter = None;
        Woken {
            answer: None,
            room: RoomWake::none(),
            watchers: watchers.take_watching_as(claimant),
        }
    }

    /// Withdraw the single call `ticket` that `claimant` posted, wherever it
    /// sits (pending, in service, or replied-but-unclaimed), returning the
    /// threads to wake, or [`None`] when nothing was removed. A per-ticket form
    /// of [`cancel_posted_by`](Self::cancel_posted_by): a caller abandoning a
    /// wedged transfer frees its place deterministically, and a thread awaiting
    /// the call wakes to find it gone. Only `claimant`'s own lane is searched,
    /// so a foreign or unknown ticket removes nothing (no existence oracle).
    pub fn cancel_one(&self, claimant: u64, ticket: CallTicket) -> Option<Woken> {
        // The withdrawn payloads are moved out and dropped after the guard,
        // keeping the heap's lock out of this endpoint's critical section.
        let mut g = self.inner.lock();
        let Inner {
            lanes,
            serving,
            pending,
            room: waiters,
            ..
        } = &mut *g;
        let lane = lanes.get_mut(claimant)?;
        let mut dead_request = None;
        let mut dead_service = None;
        let mut dead_reply = None;
        let mut emptied = false;
        let answer = if let Some(pos) = lane.pending.iter().position(|c| c.ticket == ticket.0) {
            let call = lane.pending.remove(pos)?;
            *pending -= 1;
            emptied = lane.pending.is_empty();
            lane.timed -= usize::from(call.deadline != u64::MAX);
            let wakes = call.wakes;
            dead_request = Some(call);
            Some(wakes)
        } else if let Some(pos) = lane.in_service.iter().position(|c| c.ticket == ticket.0) {
            let call = lane.in_service.swap_remove(pos);
            serving.remove(&ticket.0);
            lane.timed -= usize::from(call.deadline != u64::MAX);
            let wakes = call.wakes;
            dead_service = Some(call);
            Some(wakes)
        } else {
            let pos = lane.completed.iter().position(|c| c.ticket == ticket.0)?;
            dead_reply = Some(lane.completed.swap_remove(pos));
            None
        };
        // Only an unanswered call held room, so only its withdrawal frees a
        // slot to hand on.
        let room = if answer.is_some() {
            waiters.hand_out(claimant, self.free_in(Some(&*lane)))
        } else {
            RoomWake::none()
        };
        if emptied {
            lanes.leave_turn(claimant);
        }
        let idle = lanes.retire_if_idle(claimant);
        let shed = g.shed_idle_room();
        drop(g);
        drop(dead_request);
        drop(dead_service);
        drop(dead_reply);
        drop(idle);
        drop(shed);
        Some(Woken {
            answer,
            room,
            watchers: RoomWake::none(),
        })
    }

    /// Whether `task`, a thread of process `sender` blocked in a call, may post
    /// now: it holds a slot an answer handed it, or one is free that no other
    /// thread of `sender` holds, which it then holds. Otherwise it waits in
    /// `sender`'s line for the next slot to free, keeping its place there if it
    /// waited before. A closed endpoint has room, so a woken caller posts and
    /// finds it gone. A wait the heap has no room to record is woken by the
    /// broadcast the next slot freed carries.
    pub fn room_or_wait(&self, task: u64, sender: u64) -> bool {
        let mut g = self.inner.lock();
        if self.is_closed() {
            return true;
        }
        let free = self.free_in(g.lanes.get(sender));
        g.room.look(task, sender, free)
    }

    /// End `task`'s wait for room, answering whom to wake: a slot it was
    /// handed and did not post into passes to the next thread waiting as its
    /// process. Run at every exit of a blocking call's wait, posted or not.
    #[must_use]
    pub fn leave_room_wait(&self, task: u64) -> RoomWake<u64> {
        let mut g = self.inner.lock();
        let Inner { lanes, room, .. } = &mut *g;
        let Some(sender) = room.leave(task) else {
            return RoomWake::none();
        };
        room.hand_out(sender, self.free_in(lanes.get(sender)))
    }

    /// Record `task`, a thread of process `claimant`, as watching through a
    /// wait-set for the answers `claimant` awaits here, so an answer to one of
    /// its calls that no thread the call names watches for wakes it, and note
    /// `claimant` so its end forgets the watch. Idempotent; a closed endpoint
    /// records nothing, since the watching member reports it gone. A watch the
    /// heap has no room to record is left to the broadcast the next answer
    /// here carries, so a wait never fails for want of the record.
    pub fn watch_replies(&self, task: u64, claimant: u64) {
        let mut g = self.inner.lock();
        if self.is_closed() {
            return;
        }
        if g.noted.note(claimant, self.id, self.is_closed()).is_err() {
            g.watchers.overflow();
            return;
        }
        g.watchers.watch(task, claimant);
    }

    /// Forget `task`'s watch for `claimant`'s answers.
    pub fn unwatch_replies(&self, task: u64, claimant: u64) {
        self.inner.lock().watchers.unwatch(task, claimant);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::RecordingSink;
    use tairix_abi::CapabilityId;
    use tairix_kernel_sec::captable::ProcessId;
    use tairix_kernel_sec::identity::UserId;

    /// The scheduler id the tests post under — arbitrary but non-zero, so
    /// `reply` hands it back verbatim.
    const POSTER_SCHED: u64 = 0x51;

    /// No budget, for the tests that are not about one.
    const NO_LIMIT: u64 = tairix_abi::RLIMIT_INFINITY;

    fn caps_of(items: &[CapabilityId]) -> CapabilitySet {
        let mut s = CapabilitySet::empty();
        for c in items {
            s.insert(*c);
        }
        s
    }

    fn task_with(task_id: u64, caps: &[CapabilityId]) -> TaskCapabilities {
        task_as(task_id, 1, caps)
    }

    fn task_as(task_id: u64, uid: u32, caps: &[CapabilityId]) -> TaskCapabilities {
        let sink = RecordingSink::new();
        let set = caps_of(caps);
        TaskCapabilities::derive(ProcessId(task_id), UserId(uid), set, set, &sink).expect("derived")
    }

    fn bind(
        id: u64,
        creator: &TaskCapabilities,
        sink: &RecordingSink,
    ) -> Result<CallEndpoint, Errno> {
        CallEndpoint::create(
            EndpointId(id),
            creator,
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: 64,
                max_reply: 64,
                per_sender: 8,
            },
            tairix_abi::RLIMIT_INFINITY,
            sink,
        )
    }

    /// An unrestricted endpoint any task may call, with generous bounds.
    fn open_endpoint(sink: &RecordingSink) -> CallEndpoint {
        let creator = task_with(1, &[]);
        CallEndpoint::create(
            EndpointId(0xC),
            &creator,
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: 128,
                max_reply: 128,
                per_sender: 8,
            },
            tairix_abi::RLIMIT_INFINITY,
            sink,
        )
        .expect("unrestricted endpoint")
    }

    /// The bytes of a `Ready` reply. Payload-carrying outcomes are not
    /// comparable with `==` (a secret is never compared, only read), so the
    /// tests assert the variant and the bytes separately.
    fn ready_bytes(outcome: ReplyOutcome) -> alloc::vec::Vec<u8> {
        match outcome {
            ReplyOutcome::Ready(bytes) => bytes.as_bytes().to_vec(),
            other => panic!("expected a ready reply, got {other:?}"),
        }
    }

    /// Every thread `woken` names, in order.
    fn tasks(woken: &Woken) -> alloc::vec::Vec<u64> {
        let mut tasks: alloc::vec::Vec<u64> = woken.tasks().collect();
        tasks.sort_unstable();
        tasks
    }

    /// The threads answering `ticket` wakes.
    fn replied(
        ep: &CallEndpoint,
        ticket: CallTicket,
        sink: &RecordingSink,
    ) -> alloc::vec::Vec<u64> {
        tasks(&ep.reply(ticket, b"r", sink).expect("replied"))
    }

    /// Unbounded receive for the tests: the test buffers are never the
    /// constraint, so map the size-bounded [`CallEndpoint::recv_call`] onto
    /// the simple `Option` the round-trip assertions read.
    fn recv_one(ep: &CallEndpoint) -> Option<ReceivedCall> {
        match ep.recv_call(usize::MAX) {
            RecvCall::Received(call) => Some(call),
            RecvCall::Empty => None,
            RecvCall::TooLarge { .. } => unreachable!("usize::MAX bounds nothing"),
        }
    }

    /// What `payload`'s room holds past its first `from` bytes, up to what was
    /// ever written there.
    fn slack(payload: &CallPayload, from: usize) -> &[u8] {
        let room = &payload.room;
        room.head(room.written())
            .and_then(|written| written.get(from..))
            .unwrap_or_default()
    }

    #[test]
    fn create_charges_the_owner_only_its_bookkeeping() {
        let sink = RecordingSink::new();
        let creator = task_with(1, &[]);
        let limits = CallEndpointLimits {
            max_request: 512,
            max_reply: 64,
            per_sender: 4,
        };
        let reservation = limits.reservation();
        assert_eq!(
            reservation,
            CallEndpointLimits {
                max_request: IPC_MESSAGE_MAX_PAYLOAD_LEN,
                max_reply: IPC_MESSAGE_MAX_PAYLOAD_LEN,
                per_sender: IPC_SENDER_DEPTH_MAX,
            }
            .reservation(),
            "the owner pays for no caller's calls, however large or deep"
        );
        let create = |limit| {
            CallEndpoint::create(
                EndpointId(0xC1),
                &creator,
                CapabilitySet::empty(),
                CapabilitySet::empty(),
                limits,
                limit,
                &sink,
            )
        };
        assert_eq!(
            create(reservation - 1).map(|ep| ep.id()),
            Err(Errno::LimitExceeded)
        );
        assert!(sink
            .ids()
            .contains(&AuditEvent::CallEndpointCreateDenied.id().0));
        assert_eq!(creator.charges().held(LimitKind::IpcQueueBytes), 0);
        let endpoint = create(reservation).expect("exactly fits");
        assert_eq!(
            creator.charges().held(LimitKind::IpcQueueBytes),
            reservation
        );
        drop(endpoint);
        assert_eq!(creator.charges().held(LimitKind::IpcQueueBytes), 0);
    }

    #[test]
    fn a_call_charges_its_caller_the_larger_payload_whatever_it_sends() {
        let limits = CallEndpointLimits {
            max_request: 512,
            max_reply: 64,
            per_sender: 4,
        };
        assert!(limits.call_charge() >= 512, "room for the larger payload");
        assert_eq!(
            limits.call_charge(),
            CallEndpointLimits {
                max_reply: 0,
                ..limits
            }
            .call_charge(),
            "but never both: a call holds its request or its reply"
        );
    }

    #[test]
    fn create_rejects_oversize_request_cap() {
        let sink = RecordingSink::new();
        let creator = task_with(1, &[]);
        let err = CallEndpoint::create(
            EndpointId(1),
            &creator,
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: IPC_MESSAGE_MAX_PAYLOAD_LEN + 1,
                max_reply: 8,
                per_sender: 8,
            },
            tairix_abi::RLIMIT_INFINITY,
            &sink,
        )
        .err()
        .expect("oversize request cap is refused");
        assert_eq!(err, Errno::LengthOutOfRange);
        assert!(sink
            .ids()
            .contains(&AuditEvent::CallEndpointCreateDenied.id().0));
    }

    /// The per-caller depth reaches `create` straight from the syscall's
    /// argument, so it needs a fixed ceiling of its own: a lane is searched by
    /// scanning, and an unbounded depth leaves that scan unbounded.
    #[test]
    fn create_rejects_a_depth_above_the_ceiling() {
        let sink = RecordingSink::new();
        let creator = task_with(1, &[]);
        let err = CallEndpoint::create(
            EndpointId(1),
            &creator,
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: 8,
                max_reply: 8,
                per_sender: IPC_SENDER_DEPTH_MAX + 1,
            },
            tairix_abi::RLIMIT_INFINITY,
            &sink,
        )
        .err()
        .expect("a depth above the ceiling is refused");
        assert_eq!(err, Errno::LengthOutOfRange);
        assert!(sink
            .ids()
            .contains(&AuditEvent::CallEndpointCreateDenied.id().0));
        // The ceiling itself is accepted, so the bound is inclusive.
        CallEndpoint::create(
            EndpointId(1),
            &creator,
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: 8,
                max_reply: 8,
                per_sender: IPC_SENDER_DEPTH_MAX,
            },
            tairix_abi::RLIMIT_INFINITY,
            &sink,
        )
        .expect("the ceiling is a legal depth");
    }

    #[test]
    fn create_rejects_oversize_reply_cap() {
        let sink = RecordingSink::new();
        let creator = task_with(1, &[]);
        let err = CallEndpoint::create(
            EndpointId(1),
            &creator,
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: 8,
                max_reply: IPC_MESSAGE_MAX_PAYLOAD_LEN + 1,
                per_sender: 8,
            },
            tairix_abi::RLIMIT_INFINITY,
            &sink,
        )
        .err()
        .expect("oversize reply cap is refused");
        assert_eq!(err, Errno::LengthOutOfRange);
    }

    #[test]
    fn create_rejects_a_zero_depth() {
        let sink = RecordingSink::new();
        let creator = task_with(1, &[]);
        let err = CallEndpoint::create(
            EndpointId(2),
            &creator,
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: 64,
                max_reply: 64,
                per_sender: 0,
            },
            tairix_abi::RLIMIT_INFINITY,
            &sink,
        )
        .err()
        .expect("zero capacity is refused");
        assert_eq!(err, Errno::LengthOutOfRange);
    }

    #[test]
    fn create_rejects_reserved_id_squat_without_bind_privilege() {
        let sink = RecordingSink::new();
        let squatter = task_with(1, &[]);
        for id in [
            tairix_abi::sysinfo::SYSINFO_ENDPOINT,
            tairix_abi::log_ingress::LOG_INGRESS_ENDPOINT,
            tairix_abi::elevate::ELEVATE_ENDPOINT_BASE,
            tairix_abi::elevate::ELEVATE_ENDPOINT_BASE
                + u64::from(tairix_abi::process::CONSOLE_INDEX_MAX),
        ] {
            let err = CallEndpoint::create(
                EndpointId(id),
                &squatter,
                CapabilitySet::empty(),
                CapabilitySet::empty(),
                CallEndpointLimits {
                    max_request: 64,
                    max_reply: 64,
                    per_sender: 8,
                },
                tairix_abi::RLIMIT_INFINITY,
                &sink,
            )
            .err()
            .expect("reserved-id squat is refused");
            assert_eq!(err, Errno::PermissionDenied);
        }
        assert!(sink
            .ids()
            .contains(&AuditEvent::CallEndpointCreateDenied.id().0));
    }

    #[test]
    fn create_allows_reserved_id_with_bind_privilege() {
        let sink = RecordingSink::new();
        let service = task_as(
            1,
            tairix_abi::system_account::SYSINFOD_UID,
            &[CapabilityId::IPC_BIND_PRIVILEGED],
        );
        let ep = bind(tairix_abi::sysinfo::SYSINFO_ENDPOINT, &service, &sink)
            .expect("privileged service binds its reserved rendezvous");
        assert_eq!(ep.id(), EndpointId(tairix_abi::sysinfo::SYSINFO_ENDPOINT));
        assert_eq!(
            sink.unsigned(AuditEvent::CallEndpointCreated.id().0, "process"),
            Some(service.process().0),
            "the record names the process that serves it"
        );
    }

    /// The privilege binds a service's own rendezvous, never another's: a
    /// service holding it cannot take the sysinfo or settings rendezvous
    /// while their services are away.
    #[test]
    fn a_reserved_id_is_bound_only_for_its_owner() {
        use tairix_abi::system_account::{SETTINGSD_UID, SYSTEM_UID, THERMALD_UID};
        let sink = RecordingSink::new();
        let privileged = [CapabilityId::IPC_BIND_PRIVILEGED];
        let thermald = task_as(1, THERMALD_UID, &privileged);
        for id in [
            tairix_abi::sysinfo::SYSINFO_ENDPOINT,
            tairix_abi::settings_ipc::SETTINGS_ENDPOINT,
            tairix_abi::rtc_ipc::RTC_ENDPOINT,
            tairix_abi::service_control::SERVICE_CONTROL_ENDPOINT,
        ] {
            assert_eq!(
                bind(id, &thermald, &sink).err(),
                Some(Errno::PermissionDenied)
            );
        }
        let system = task_as(0x2000, SYSTEM_UID, &privileged);
        assert_eq!(
            bind(tairix_abi::settings_ipc::SETTINGS_ENDPOINT, &system, &sink).err(),
            Some(Errno::PermissionDenied),
            "the system account is no service's"
        );
        let settingsd = task_as(3, SETTINGSD_UID, &[]);
        assert_eq!(
            bind(
                tairix_abi::settings_ipc::SETTINGS_ENDPOINT,
                &settingsd,
                &sink
            )
            .err(),
            Some(Errno::PermissionDenied),
            "its owner still needs the privilege"
        );
    }

    fn bind_as_driver(
        id: u64,
        creator: &TaskCapabilities,
        service: tairix_abi::ipc::DriverService,
        sink: &RecordingSink,
    ) -> Result<CallEndpoint, Errno> {
        CallEndpoint::create_driver_attested(
            EndpointId(id),
            creator,
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: 64,
                max_reply: 64,
                per_sender: 1,
            },
            tairix_abi::RLIMIT_INFINITY,
            service,
            sink,
        )
    }

    /// Every driver runs as the system account, so the account proves no
    /// driver-served rendezvous, init's, or the kernel's: each is bound only
    /// by the holder the kernel proves.
    ///
    /// Regression: any process running as the system account with the
    /// privilege could take the clock, display, mailbox and RAID rendezvous,
    /// and init's service-control endpoints.
    #[test]
    fn the_system_account_alone_binds_no_driver_init_or_kernel_rendezvous() {
        use tairix_abi::ipc::DriverService;
        use tairix_abi::process::{FIRST_DRAWN_PID, INIT_PID};
        use tairix_abi::system_account::{SYSTEM_UID, THERMALD_UID};
        let sink = RecordingSink::new();
        let privileged = [CapabilityId::IPC_BIND_PRIVILEGED];
        let driver = task_as(FIRST_DRAWN_PID + 9, SYSTEM_UID, &privileged);
        for id in [
            tairix_abi::rtc_ipc::RTC_ENDPOINT,
            tairix_abi::display_ipc::DISPLAY_ENDPOINT,
            tairix_abi::mailbox_ipc::MAILBOX_ENDPOINT,
            tairix_abi::raid_ipc::RAID_REGISTRY_ENDPOINT,
            tairix_abi::raid_admin::RAID_CONTROL_ENDPOINT,
            tairix_abi::service_control::SERVICE_CONTROL_ENDPOINT,
            tairix_abi::driver_store::DRIVER_STORE_ENDPOINT,
        ] {
            assert_eq!(
                bind(id, &driver, &sink).err(),
                Some(Errno::PermissionDenied),
                "{id:#x}"
            );
        }
        let rtc = tairix_abi::rtc_ipc::RTC_ENDPOINT;
        assert_eq!(
            bind_as_driver(rtc, &driver, DriverService::Display, &sink).err(),
            Some(Errno::PermissionDenied),
            "a display driver is no clock's"
        );
        assert!(bind_as_driver(rtc, &driver, DriverService::Rtc, &sink).is_ok());
        let unprivileged = task_as(FIRST_DRAWN_PID + 10, SYSTEM_UID, &[]);
        assert_eq!(
            bind_as_driver(
                tairix_abi::display_ipc::DISPLAY_ENDPOINT,
                &unprivileged,
                DriverService::Display,
                &sink
            )
            .err(),
            Some(Errno::PermissionDenied),
            "the class does not waive the privilege"
        );
        let service = task_as(FIRST_DRAWN_PID + 11, THERMALD_UID, &privileged);
        assert_eq!(
            bind_as_driver(
                tairix_abi::display_ipc::DISPLAY_ENDPOINT,
                &service,
                DriverService::Display,
                &sink
            )
            .err(),
            Some(Errno::PermissionDenied)
        );
        assert_eq!(
            bind_as_driver(
                tairix_abi::settings_ipc::SETTINGS_ENDPOINT,
                &driver,
                DriverService::Display,
                &sink
            )
            .err(),
            Some(Errno::PermissionDenied),
            "an attestation stands only for its own class's rendezvous"
        );

        let init = task_as(INIT_PID, SYSTEM_UID, &privileged);
        assert!(bind(
            tairix_abi::service_control::SERVICE_CONTROL_ENDPOINT,
            &init,
            &sink
        )
        .is_ok());
        let kernel = task_as(FIRST_DRAWN_PID - 0x10, SYSTEM_UID, &privileged);
        assert!(bind(
            tairix_abi::driver_store::DRIVER_STORE_ENDPOINT,
            &kernel,
            &sink
        )
        .is_ok());
    }

    /// A rendezvous another account owns is not the system account's however
    /// privileged, and a seat's channel is bound by nobody but the lease
    /// holder.
    #[test]
    fn another_account_s_or_a_seat_s_rendezvous_refuses_the_privilege_alone() {
        let sink = RecordingSink::new();
        let system = task_as(
            1,
            tairix_abi::system_account::SYSTEM_UID,
            &[CapabilityId::IPC_BIND_PRIVILEGED],
        );
        for id in [
            tairix_abi::log_ingress::LOG_INGRESS_ENDPOINT,
            tairix_abi::window_ipc::WINDOW_ENDPOINT,
        ] {
            assert_eq!(
                bind(id, &system, &sink).err(),
                Some(Errno::PermissionDenied)
            );
        }
    }

    /// A seat lease attests only the seat's own channels: an account's
    /// rendezvous asked for under one still needs the privilege.
    ///
    /// Regression: the lease waived the privilege for any reserved id the
    /// creator's account owned.
    #[test]
    fn a_seat_lease_waives_nothing_for_an_account_s_rendezvous() {
        use tairix_abi::system_account::{JOURNALD_UID, SETTINGSD_UID};
        let sink = RecordingSink::new();
        let limits = CallEndpointLimits {
            max_request: 64,
            max_reply: 64,
            per_sender: 8,
        };
        let attested = |id, creator: &TaskCapabilities| {
            CallEndpoint::create_seat_attested(
                EndpointId(id),
                creator,
                CapabilitySet::empty(),
                CapabilitySet::empty(),
                limits,
                tairix_abi::RLIMIT_INFINITY,
                &sink,
            )
            .err()
        };
        let settingsd = task_as(1, SETTINGSD_UID, &[]);
        assert_eq!(
            attested(tairix_abi::settings_ipc::SETTINGS_ENDPOINT, &settingsd),
            Some(Errno::PermissionDenied)
        );
        let journald = task_as(2, JOURNALD_UID, &[]);
        assert_eq!(
            attested(tairix_abi::log_ingress::LOG_INGRESS_ENDPOINT, &journald),
            Some(Errno::PermissionDenied)
        );
        assert_eq!(
            attested(tairix_abi::window_ipc::WINDOW_ENDPOINT, &settingsd),
            None,
            "the seat's own channel is the lease's to bind"
        );
    }

    #[test]
    fn create_rejects_recv_caps_not_held_by_creator() {
        let sink = RecordingSink::new();
        let creator = task_with(1, &[]); // holds nothing
        let required_recv = caps_of(&[CapabilityId::AUDIT_READ]);
        let err = CallEndpoint::create(
            EndpointId(3),
            &creator,
            CapabilitySet::empty(),
            required_recv,
            CallEndpointLimits {
                max_request: 64,
                max_reply: 64,
                per_sender: 8,
            },
            tairix_abi::RLIMIT_INFINITY,
            &sink,
        )
        .err()
        .expect("must not grant unheld authority");
        assert_eq!(err, Errno::PermissionDenied);
        assert!(sink
            .ids()
            .contains(&AuditEvent::CallEndpointCreateDenied.id().0));
    }

    #[test]
    fn create_requires_ipc_bind_privileged_for_restricted_sender() {
        let sink = RecordingSink::new();
        // Holds the send cap but lacks IPC_BIND_PRIVILEGED, so may not bind
        // an endpoint that restricts who may call it.
        let creator = task_with(1, &[CapabilityId::NET_RAW]);
        let err = CallEndpoint::create(
            EndpointId(4),
            &creator,
            caps_of(&[CapabilityId::NET_RAW]),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: 64,
                max_reply: 64,
                per_sender: 8,
            },
            tairix_abi::RLIMIT_INFINITY,
            &sink,
        )
        .err()
        .expect("privileged bind requires IPC_BIND_PRIVILEGED");
        assert_eq!(err, Errno::PermissionDenied);
    }

    const SERVED_LIMITS: CallEndpointLimits = CallEndpointLimits {
        max_request: 64,
        max_reply: 64,
        per_sender: 2,
    };

    #[test]
    fn a_served_volume_endpoint_is_the_kernels_to_make_and_takes_only_its_posts() {
        let sink = RecordingSink::new();
        let served = EndpointId(tairix_abi::fsserve::served_endpoint(7));
        // The driver holds no bind privilege: the kernel's acceptance of its
        // serve is the authority.
        let driver = task_with(9, &[]);
        let ep = CallEndpoint::create_served(
            served,
            &driver,
            SERVED_LIMITS,
            tairix_abi::RLIMIT_INFINITY,
            &sink,
        )
        .expect("the kernel makes it");
        assert_eq!(ep.owner(), 9);
        assert_eq!(
            ep.required_send_caps(),
            &caps_of(&[CapabilityId::IPC_ENDPOINT])
        );
        // A process naming the range itself is refused, privileged or not.
        let privileged = task_with(2, &[CapabilityId::IPC_BIND_PRIVILEGED]);
        assert_eq!(
            CallEndpoint::create(
                served,
                &privileged,
                CapabilitySet::empty(),
                CapabilitySet::empty(),
                SERVED_LIMITS,
                tairix_abi::RLIMIT_INFINITY,
                &sink,
            )
            .err(),
            Some(Errno::OutOfRange)
        );
        // …and the kernel makes no served endpoint outside it.
        assert_eq!(
            CallEndpoint::create_served(
                EndpointId(0x77),
                &driver,
                SERVED_LIMITS,
                tairix_abi::RLIMIT_INFINITY,
                &sink,
            )
            .err(),
            Some(Errno::OutOfRange)
        );
        // Only a sender holding the endpoint class capability may post.
        let stranger = task_with(3, &[]);
        assert_eq!(
            ep.post(&stranger, POSTER_SCHED, b"x", u64::MAX, NO_LIMIT, &sink)
                .err(),
            Some(Errno::PermissionDenied)
        );
        let kernel = task_with(4, &[CapabilityId::IPC_ENDPOINT]);
        assert!(ep
            .post(&kernel, POSTER_SCHED, b"x", u64::MAX, NO_LIMIT, &sink)
            .is_ok());
    }

    #[test]
    fn create_succeeds_and_exposes_its_parameters() {
        let sink = RecordingSink::new();
        let creator = task_with(
            1,
            &[CapabilityId::IPC_BIND_PRIVILEGED, CapabilityId::NET_RAW],
        );
        let ep = CallEndpoint::create(
            EndpointId(5),
            &creator,
            caps_of(&[CapabilityId::NET_RAW]),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: 100,
                max_reply: 200,
                per_sender: 4,
            },
            tairix_abi::RLIMIT_INFINITY,
            &sink,
        )
        .expect("authorised");
        assert_eq!(ep.id(), EndpointId(5));
        assert_eq!(ep.max_request(), 100);
        assert_eq!(ep.max_reply(), 200);
        assert!(ep.required_send_caps().contains(CapabilityId::NET_RAW));
        assert!(ep.required_recv_caps().is_empty());
        assert!(!ep.is_closed());
        assert_eq!(ep.outstanding(), 0);
        assert!(sink.ids().contains(&AuditEvent::CallEndpointCreated.id().0));
    }

    #[test]
    fn post_without_required_cap_is_denied_and_audited() {
        let sink = RecordingSink::new();
        let creator = task_with(
            1,
            &[CapabilityId::IPC_BIND_PRIVILEGED, CapabilityId::NET_RAW],
        );
        let ep = CallEndpoint::create(
            EndpointId(0xA),
            &creator,
            caps_of(&[CapabilityId::NET_RAW]),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: 64,
                max_reply: 64,
                per_sender: 4,
            },
            tairix_abi::RLIMIT_INFINITY,
            &sink,
        )
        .expect("authorised");
        let caller = task_with(7, &[]); // lacks NET_RAW
        let err = ep
            .post(&caller, POSTER_SCHED, b"hi", u64::MAX, NO_LIMIT, &sink)
            .expect_err("denied");
        assert_eq!(err, Errno::PermissionDenied);
        assert!(sink.ids().contains(&AuditEvent::CallPostDenied.id().0));
        assert_eq!(ep.outstanding(), 0);
    }

    /// The ticket that names no call is never issued: an endpoint that has
    /// numbered every other call takes no more, and the refusal holds nothing.
    #[test]
    fn the_ticket_naming_no_call_is_never_issued() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        ep.inner.lock().next_ticket = tairix_abi::CALL_TICKET_NONE - 1;
        let caller = task_with(7, &[]);
        let last = ep
            .post(&caller, POSTER_SCHED, b"x", u64::MAX, NO_LIMIT, &sink)
            .expect("the last ticket there is");
        assert_eq!(last.0, tairix_abi::CALL_TICKET_NONE - 1);
        assert_eq!(
            ep.post(&caller, POSTER_SCHED, b"y", u64::MAX, NO_LIMIT, &sink),
            Err(Errno::LimitExceeded)
        );
        assert_eq!(ep.outstanding(), 1, "only the call numbered holds a slot");
    }

    #[test]
    fn post_oversize_request_is_too_large() {
        let sink = RecordingSink::new();
        let creator = task_with(1, &[]);
        let ep = CallEndpoint::create(
            EndpointId(0xB),
            &creator,
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: 4,
                max_reply: 64,
                per_sender: 4,
            },
            tairix_abi::RLIMIT_INFINITY,
            &sink,
        )
        .expect("ok");
        let caller = task_with(7, &[]);
        let err = ep
            .post(
                &caller,
                POSTER_SCHED,
                b"too many bytes",
                u64::MAX,
                NO_LIMIT,
                &sink,
            )
            .expect_err("oversize");
        assert_eq!(err, Errno::MessageTooLarge);
        assert!(sink.ids().contains(&AuditEvent::CallRequestTooLarge.id().0));
    }

    #[test]
    fn post_to_closed_endpoint_is_not_found() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        drop(ep.destroy(&sink));
        let caller = task_with(7, &[]);
        let err = ep
            .post(&caller, POSTER_SCHED, b"x", u64::MAX, NO_LIMIT, &sink)
            .expect_err("closed");
        assert_eq!(err, Errno::NotFound);
        assert!(sink
            .ids()
            .contains(&AuditEvent::CallPostToClosedEndpoint.id().0));
        assert!(ep.is_closed());
    }

    /// Cancelling one sender's calls must leave the other sender's requests
    /// in arrival order: the server drains strictly FIFO, so a scrub that
    /// reordered survivors would silently serve requests out of sequence.
    #[test]
    fn cancelling_one_senders_calls_keeps_the_others_in_fifo_order() {
        let sink = RecordingSink::new();
        let creator = task_with(1, &[]);
        let ep = CallEndpoint::create(
            EndpointId(0x5F),
            &creator,
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: 64,
                max_reply: 64,
                per_sender: 8,
            },
            tairix_abi::RLIMIT_INFINITY,
            &sink,
        )
        .expect("ok");
        let keep = task_with(7, &[]);
        let doomed = task_with(9, &[]);
        // Interleaved so a reorder cannot pass by luck.
        ep.post(&keep, POSTER_SCHED, b"k1", u64::MAX, NO_LIMIT, &sink)
            .expect("k1");
        ep.post(&doomed, POSTER_SCHED, b"d1", u64::MAX, NO_LIMIT, &sink)
            .expect("d1");
        ep.post(&keep, POSTER_SCHED, b"k2", u64::MAX, NO_LIMIT, &sink)
            .expect("k2");
        ep.post(&doomed, POSTER_SCHED, b"d2", u64::MAX, NO_LIMIT, &sink)
            .expect("d2");
        ep.post(&keep, POSTER_SCHED, b"k3", u64::MAX, NO_LIMIT, &sink)
            .expect("k3");

        assert_eq!(ep.cancel_posted_by(9, &sink), 2);
        assert_eq!(ep.outstanding(), 3);
        for expected in [b"k1".as_slice(), b"k2".as_slice(), b"k3".as_slice()] {
            let call = recv_one(&ep).expect("survivor still queued");
            assert_eq!(call.sender, 7);
            assert_eq!(call.request.as_bytes(), expected);
        }
        assert!(recv_one(&ep).is_none());
    }

    /// A sender absent from an endpoint that is *not* empty cancels nothing
    /// and disturbs nothing — the case the empty-endpoint no-op above cannot
    /// reach, and the one a task exit hits on almost every live endpoint.
    #[test]
    fn cancelling_a_sender_absent_from_a_non_empty_endpoint_is_a_no_op() {
        let sink = RecordingSink::new();
        let creator = task_with(1, &[]);
        let ep = CallEndpoint::create(
            EndpointId(0x60),
            &creator,
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: 64,
                max_reply: 64,
                per_sender: 4,
            },
            tairix_abi::RLIMIT_INFINITY,
            &sink,
        )
        .expect("ok");
        let keep = task_with(7, &[]);
        ep.post(&keep, POSTER_SCHED, b"k", u64::MAX, NO_LIMIT, &sink)
            .expect("k");
        assert_eq!(ep.cancel_posted_by(9, &sink), 0);
        assert_eq!(ep.outstanding(), 1);
        assert!(!sink.ids().contains(&AuditEvent::CallPosterVanished.id().0));
    }

    #[test]
    fn a_post_beyond_the_callers_depth_is_queue_full() {
        let sink = RecordingSink::new();
        let creator = task_with(1, &[]);
        let ep = CallEndpoint::create(
            EndpointId(0xD),
            &creator,
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: 64,
                max_reply: 64,
                per_sender: 2,
            },
            tairix_abi::RLIMIT_INFINITY,
            &sink,
        )
        .expect("ok");
        let caller = task_with(7, &[]);
        ep.post(&caller, POSTER_SCHED, b"a", u64::MAX, NO_LIMIT, &sink)
            .expect("1");
        ep.post(&caller, POSTER_SCHED, b"b", u64::MAX, NO_LIMIT, &sink)
            .expect("2");
        let err = ep
            .post(&caller, POSTER_SCHED, b"c", u64::MAX, NO_LIMIT, &sink)
            .expect_err("full");
        // A full lane is retryable back-pressure on this caller alone, not a
        // malformed request, and therefore distinct from the
        // `LengthOutOfRange` a bad `CallEndpoint::create` configuration
        // returns.
        assert_eq!(err, Errno::WouldBlock);
        assert!(sink.ids().contains(&AuditEvent::CallQueueFull.id().0));
        assert_eq!(ep.outstanding(), 2);
    }

    #[test]
    fn full_round_trip_post_recv_reply_take() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);

        let ticket = ep
            .post(&caller, POSTER_SCHED, b"ping", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        // Before the server receives it, the caller sees Pending.
        assert!(matches!(
            ep.take_reply(7, ticket, 0, &sink),
            ReplyOutcome::Pending
        ));

        let received = recv_one(&ep).expect("a pending call");
        assert_eq!(received.ticket, ticket);
        assert_eq!(received.sender, 7);
        assert_eq!(received.request.as_bytes(), b"ping");
        // Received but unreplied is still Pending for the caller.
        assert!(matches!(
            ep.take_reply(7, ticket, 0, &sink),
            ReplyOutcome::Pending
        ));

        let _ = ep.reply(ticket, b"pong", &sink).expect("replied");
        assert!(sink.ids().contains(&AuditEvent::CallReplied.id().0));

        // The caller claims the reply exactly once.
        assert_eq!(ready_bytes(ep.take_reply(7, ticket, 0, &sink)), b"pong");
        // A second claim finds nothing.
        assert!(matches!(
            ep.take_reply(7, ticket, 0, &sink),
            ReplyOutcome::Unknown
        ));
        assert_eq!(ep.outstanding(), 0);
    }

    #[test]
    fn peer_origin_reflects_the_in_service_caller_and_fails_closed() {
        use tairix_abi::{ProcId, TrustDomain};
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        // A caller with a minted process instance and a real capability.
        let mut caller = task_with(7, &[CapabilityId::SYSINFO_GLOBAL]);
        let minted = ProcId::from_raw([0x9E; 16]);
        caller = caller.with_proc_id(minted);

        let ticket = ep
            .post(&caller, POSTER_SCHED, b"ping", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        // A pending (not-yet-received) call exposes no origin: the server
        // only learns a caller's identity while actively servicing it.
        assert_eq!(ep.peer_origin(ticket), None);
        // An unknown ticket never resolves.
        assert_eq!(ep.peer_origin(CallTicket(0xDEAD)), None);

        recv_one(&ep).expect("received");
        let origin = ep.peer_origin(ticket).expect("in-service origin");
        assert_eq!(origin.trust_domain(), TrustDomain::User);
        assert_eq!(origin.pid(), 7);
        assert_eq!(origin.proc_id(), minted);
        assert!(origin
            .capabilities()
            .holds_cap(CapabilityId::SYSINFO_GLOBAL));
        // It equals exactly what the caller's own record attests — proving
        // the server reads kernel-attested state, not anything on the wire.
        assert_eq!(origin, caller.attest_origin());

        // Once replied, the call leaves the in-service table and the origin
        // is no longer readable.
        let _ = ep.reply(ticket, b"pong", &sink).expect("replied");
        assert_eq!(ep.peer_origin(ticket), None);
    }

    #[test]
    fn recv_call_is_fifo_and_empty_yields_none() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        assert!(recv_one(&ep).is_none());

        let t1 = ep
            .post(&caller, POSTER_SCHED, b"1", u64::MAX, NO_LIMIT, &sink)
            .expect("1");
        let t2 = ep
            .post(&caller, POSTER_SCHED, b"2", u64::MAX, NO_LIMIT, &sink)
            .expect("2");
        assert_ne!(t1, t2);
        assert_eq!(recv_one(&ep).expect("first").ticket, t1);
        assert_eq!(recv_one(&ep).expect("second").ticket, t2);
        assert!(recv_one(&ep).is_none());
    }

    #[test]
    fn recv_call_too_large_leaves_the_request_queued() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let ticket = ep
            .post(&caller, POSTER_SCHED, b"four", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");

        // A buffer too small for the front request reports its size and does
        // not dequeue it (no lost request).
        assert!(matches!(
            ep.recv_call(3),
            RecvCall::TooLarge { request_len: 4 }
        ));
        assert_eq!(ep.outstanding(), 1);

        // A buffer that fits then receives the very same call.
        match ep.recv_call(4) {
            RecvCall::Received(call) => assert_eq!(call.ticket, ticket),
            other => panic!("expected the queued call, got {other:?}"),
        }
    }

    #[test]
    fn owner_reports_the_creating_task() {
        let sink = RecordingSink::new();
        let creator = task_with(0x4242, &[]).with_proc_id(tairix_abi::ProcId::from_raw([0x42; 16]));
        let ep = CallEndpoint::create(
            EndpointId(0xF),
            &creator,
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: 16,
                max_reply: 16,
                per_sender: 2,
            },
            tairix_abi::RLIMIT_INFINITY,
            &sink,
        )
        .expect("created");
        assert_eq!(ep.owner(), 0x4242);
        assert_eq!(
            ep.owner_instance(),
            tairix_abi::ProcId::from_raw([0x42; 16])
        );
    }

    #[test]
    fn take_reply_for_unknown_ticket_is_unknown() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        assert!(matches!(
            ep.take_reply(7, CallTicket(999), 0, &sink),
            ReplyOutcome::Unknown
        ));
    }

    #[test]
    fn a_reply_is_claimable_only_by_its_poster() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let ticket = ep
            .post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        recv_one(&ep).expect("received");
        let _ = ep.reply(ticket, b"r", &sink).expect("replied");

        // A different task may not claim it, and learns nothing.
        assert!(matches!(
            ep.take_reply(8, ticket, 0, &sink),
            ReplyOutcome::Unknown
        ));
        // The reply is preserved for its rightful owner.
        assert_eq!(ready_bytes(ep.take_reply(7, ticket, 0, &sink)), b"r");
    }

    #[test]
    fn pending_and_in_service_are_invisible_to_non_posters() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let ticket = ep
            .post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        // A non-poster polling the ticket while it is pending learns nothing.
        assert!(matches!(
            ep.take_reply(8, ticket, 0, &sink),
            ReplyOutcome::Unknown
        ));
        recv_one(&ep).expect("received");
        assert!(matches!(
            ep.take_reply(8, ticket, 0, &sink),
            ReplyOutcome::Unknown
        ));
    }

    #[test]
    fn reply_to_unknown_ticket_is_denied() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let err = ep
            .reply(CallTicket(42), b"r", &sink)
            .expect_err("unknown ticket");
        assert_eq!(err, Errno::NotFound);
        assert!(sink.ids().contains(&AuditEvent::CallReplyDenied.id().0));
    }

    /// A caller may end while its call is being served, so the server's
    /// answer is an ordinary race and not a refusal worth an alarm; the
    /// ticket after the last one posted never named a call.
    #[test]
    fn a_reply_to_a_call_that_ended_is_late_and_one_never_posted_is_denied() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let ticket = ep
            .post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        recv_one(&ep).expect("received");
        assert_eq!(ep.cancel_posted_by(7, &sink), 1);

        assert_eq!(
            ep.reply(ticket, b"r", &sink).expect_err("ended"),
            Errno::NotFound
        );
        assert!(!sink.ids().contains(&AuditEvent::CallReplyDenied.id().0));

        assert_eq!(
            ep.reply(CallTicket(ticket.0 + 1), b"r", &sink)
                .expect_err("never posted"),
            Errno::NotFound
        );
        assert!(sink.ids().contains(&AuditEvent::CallReplyDenied.id().0));
    }

    /// A stalled server that misses its deadline leaves a record of its own.
    ///
    /// Retiring the ticket is what makes the server's eventual reply bounce,
    /// and that bounce used to be the *only* trace of the whole episode — an
    /// ERROR reading "reply denied" that named neither a timeout nor a
    /// device. An in-kernel caller (the filesystem's block path) takes no
    /// route through the syscall dispatcher's audit, so without this record
    /// a disk that stopped answering was invisible.
    #[test]
    fn an_elapsed_deadline_is_recorded_before_the_late_reply_bounces() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let ticket = ep
            .post(&caller, POSTER_SCHED, b"q", 100, NO_LIMIT, &sink)
            .expect("posted");
        recv_one(&ep).expect("server took the request");

        // The deadline elapses before the server answers.
        assert!(matches!(
            ep.take_reply(7, ticket, 100, &sink),
            ReplyOutcome::TimedOut(_)
        ));
        assert!(
            sink.ids().contains(&AuditEvent::CallTimedOut.id().0),
            "the missed deadline must be recorded, not just its aftermath"
        );

        // The stalled server finally replies; the ticket is gone.
        let err = ep.reply(ticket, b"r", &sink).expect_err("ticket retired");
        assert_eq!(err, Errno::NotFound);
        assert!(!sink.ids().contains(&AuditEvent::CallReplyDenied.id().0));
    }

    /// Retiring the ticket makes the timeout edge-triggered: a wait loop that
    /// polls again after the deadline must not re-record it.
    #[test]
    fn a_timed_out_call_is_recorded_once_however_often_it_is_polled() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let ticket = ep
            .post(&caller, POSTER_SCHED, b"q", 100, NO_LIMIT, &sink)
            .expect("posted");
        recv_one(&ep).expect("server took the request");
        for now in [100_u64, 101, 200] {
            let _ = ep.take_reply(7, ticket, now, &sink);
        }
        assert_eq!(
            sink.ids()
                .iter()
                .filter(|id| **id == AuditEvent::CallTimedOut.id().0)
                .count(),
            1
        );
    }

    #[test]
    fn reply_twice_is_denied_the_second_time() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let ticket = ep
            .post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        recv_one(&ep).expect("received");
        let _ = ep.reply(ticket, b"r", &sink).expect("first reply");
        // The ticket left the in-service table on the first reply.
        let err = ep.reply(ticket, b"r2", &sink).expect_err("second reply");
        assert_eq!(err, Errno::NotFound);
    }

    #[test]
    fn oversize_reply_is_denied_and_leaves_the_call_in_service() {
        let sink = RecordingSink::new();
        let creator = task_with(1, &[]);
        let ep = CallEndpoint::create(
            EndpointId(0xE),
            &creator,
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: 64,
                max_reply: 4,
                per_sender: 4,
            },
            tairix_abi::RLIMIT_INFINITY,
            &sink,
        )
        .expect("ok");
        let caller = task_with(7, &[]);
        let ticket = ep
            .post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        recv_one(&ep).expect("received");
        let err = ep
            .reply(ticket, b"too long", &sink)
            .expect_err("oversize reply");
        assert_eq!(err, Errno::MessageTooLarge);
        assert!(sink.ids().contains(&AuditEvent::CallReplyDenied.id().0));
        // The call is still in service: a correctly-sized reply still works.
        let _ = ep.reply(ticket, b"ok", &sink).expect("retry");
        assert_eq!(ready_bytes(ep.take_reply(7, ticket, 0, &sink)), b"ok");
    }

    #[test]
    fn reply_returns_the_posters_scheduler_id() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let ticket = ep
            .post(&caller, 0xBEEF, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        recv_one(&ep).expect("received");
        // The reply names exactly the scheduler id the post captured, so the
        // syscall layer wakes that one caller and no other.
        assert_eq!(replied(&ep, ticket, &sink), [0xBEEF]);
    }

    #[test]
    fn destroy_cancels_in_flight_calls_and_audits_the_count() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        // Post three, then drive them into three distinct states: the first
        // received-and-replied (completed), the second received (in service),
        // the third never received (pending).
        let t_done = ep
            .post(&caller, POSTER_SCHED, b"d", u64::MAX, NO_LIMIT, &sink)
            .expect("done");
        let t_in_service = ep
            .post(&caller, POSTER_SCHED, b"s", u64::MAX, NO_LIMIT, &sink)
            .expect("in service");
        let t_pending = ep
            .post(&caller, POSTER_SCHED, b"p", u64::MAX, NO_LIMIT, &sink)
            .expect("pending");
        assert_eq!(recv_one(&ep).expect("first").ticket, t_done);
        assert_eq!(recv_one(&ep).expect("second").ticket, t_in_service);
        let _ = ep.reply(t_done, b"r", &sink).expect("reply the first");
        assert_eq!(ep.outstanding(), 3);

        drop(ep.destroy(&sink));

        for t in [t_pending, t_in_service, t_done] {
            assert!(matches!(
                ep.take_reply(7, t, 0, &sink),
                ReplyOutcome::Cancelled
            ));
        }
        assert_eq!(ep.outstanding(), 0);
        assert!(sink
            .ids()
            .contains(&AuditEvent::CallEndpointDestroyed.id().0));
    }

    #[test]
    fn destroy_is_idempotent() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        drop(ep.destroy(&sink));
        drop(ep.destroy(&sink));
        assert!(ep.is_closed());
    }

    #[test]
    fn cancel_posted_by_scrubs_every_state_of_the_dead_poster() {
        // The keyboard-wedge regression: a killed class driver's final
        // queued URB submit survived its death, was later received and held
        // by the HCD, and the replacement driver's every submit was refused
        // as AlreadyExists. Cancellation on the poster's exit must scrub the
        // dead task's calls in all three states.
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let t_done = ep
            .post(&caller, POSTER_SCHED, b"d", u64::MAX, NO_LIMIT, &sink)
            .expect("done");
        let t_in_service = ep
            .post(&caller, POSTER_SCHED, b"s", u64::MAX, NO_LIMIT, &sink)
            .expect("in service");
        let t_pending = ep
            .post(&caller, POSTER_SCHED, b"p", u64::MAX, NO_LIMIT, &sink)
            .expect("pending");
        assert_eq!(recv_one(&ep).expect("first").ticket, t_done);
        assert_eq!(recv_one(&ep).expect("second").ticket, t_in_service);
        let _ = ep.reply(t_done, b"r", &sink).expect("reply the first");
        assert_eq!(ep.outstanding(), 3);

        assert_eq!(ep.cancel_posted_by(7, &sink), 3);

        // The pending call is never handed to the server...
        assert!(!ep.has_pending());
        assert!(recv_one(&ep).is_none());
        // ...a reply to the retired in-service ticket is refused fail-closed...
        assert_eq!(
            ep.reply(t_in_service, b"r", &sink).expect_err("cancelled"),
            Errno::NotFound
        );
        // ...and the unclaimed completed reply is discarded.
        assert!(matches!(
            ep.take_reply(7, t_pending, 0, &sink),
            ReplyOutcome::Unknown
        ));
        assert!(matches!(
            ep.take_reply(7, t_done, 0, &sink),
            ReplyOutcome::Unknown
        ));
        assert_eq!(ep.outstanding(), 0);
        assert!(sink.ids().contains(&AuditEvent::CallPosterVanished.id().0));
    }

    #[test]
    fn cancel_posted_by_leaves_other_posters_calls_untouched() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let dead = task_with(7, &[]);
        let live = task_with(8, &[]);
        ep.post(&dead, POSTER_SCHED, b"dead", u64::MAX, NO_LIMIT, &sink)
            .expect("dead");
        let t_live = ep
            .post(&live, POSTER_SCHED, b"live", u64::MAX, NO_LIMIT, &sink)
            .expect("live");

        assert_eq!(ep.cancel_posted_by(7, &sink), 1);

        // The live poster's call is still delivered and answerable.
        let got = recv_one(&ep).expect("live call survives");
        assert_eq!(got.ticket, t_live);
        assert_eq!(got.sender, 8);
        let _ = ep.reply(t_live, b"r", &sink).expect("replied");
        assert_eq!(ready_bytes(ep.take_reply(8, t_live, 0, &sink)), b"r");
    }

    #[test]
    fn cancel_posted_by_with_nothing_in_flight_is_silent() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let before = sink.len();
        assert_eq!(ep.cancel_posted_by(7, &sink), 0);
        // No calls cancelled: no audit record is emitted.
        assert_eq!(sink.len(), before);
    }

    #[test]
    fn a_pending_call_times_out_only_once_its_deadline_passes() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        // A request with an absolute deadline of 100ns.
        let ticket = ep
            .post(&caller, POSTER_SCHED, b"slow", 100, NO_LIMIT, &sink)
            .expect("posted");
        // Before the deadline the caller is still pending, even received.
        assert!(matches!(
            ep.take_reply(7, ticket, 50, &sink),
            ReplyOutcome::Pending
        ));
        recv_one(&ep).expect("received");
        assert!(matches!(
            ep.take_reply(7, ticket, 99, &sink),
            ReplyOutcome::Pending
        ));
        // At/after the deadline with no reply, it fails closed and the ticket
        // is retired so the endpoint slot is freed.
        assert!(matches!(
            ep.take_reply(7, ticket, 100, &sink),
            ReplyOutcome::TimedOut(_)
        ));
        assert_eq!(ep.outstanding(), 0);
        // A late reply for the retired ticket is refused fail-closed.
        assert_eq!(
            ep.reply(ticket, b"late", &sink).expect_err("retired"),
            Errno::NotFound
        );
    }

    #[test]
    fn a_ready_reply_beats_an_elapsed_deadline() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let ticket = ep
            .post(&caller, POSTER_SCHED, b"q", 100, NO_LIMIT, &sink)
            .expect("posted");
        recv_one(&ep).expect("received");
        let _ = ep.reply(ticket, b"r", &sink).expect("replied");
        // Even well past the deadline, a delivered reply is returned, never a
        // spurious timeout that would discard a completed answer.
        assert_eq!(
            ready_bytes(ep.take_reply(7, ticket, 1_000_000, &sink)),
            b"r"
        );
    }

    #[test]
    fn has_ready_reply_for_is_a_faithful_peek() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let ticket = ep
            .post(&caller, POSTER_SCHED, b"q", 100, NO_LIMIT, &sink)
            .expect("posted");
        // Nothing to reap while pending and inside the deadline.
        assert!(!ep.has_ready_reply_for(7, 50));
        // A non-poster never sees the reply as ready.
        assert!(!ep.has_ready_reply_for(8, 50));
        // The elapsed deadline is itself a reap-worthy event (a timeout).
        assert!(ep.has_ready_reply_for(7, 100));
        // A delivered reply is ready regardless of time.
        recv_one(&ep).expect("received");
        let _ = ep.reply(ticket, b"r", &sink).expect("replied");
        assert!(ep.has_ready_reply_for(7, 0));
        assert!(!ep.has_ready_reply_for(8, 0));
    }

    #[test]
    fn next_deadline_for_reports_the_soonest_outstanding_deadline() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        assert_eq!(ep.next_deadline_for(7), u64::MAX);
        ep.post(&caller, POSTER_SCHED, b"a", 300, NO_LIMIT, &sink)
            .expect("a");
        ep.post(&caller, POSTER_SCHED, b"b", 150, NO_LIMIT, &sink)
            .expect("b");
        // Both are still pending; the nearest deadline is reported, and only
        // for the querying poster.
        assert_eq!(ep.next_deadline_for(7), 150);
        assert_eq!(ep.next_deadline_for(8), u64::MAX);
    }

    #[test]
    fn an_awaited_call_wakes_its_awaiter_wherever_it_sits() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let queued = ep
            .post(&caller, POSTER_SCHED, b"a", 300, NO_LIMIT, &sink)
            .expect("a");
        let served = ep
            .post(&caller, POSTER_SCHED, b"b", u64::MAX, NO_LIMIT, &sink)
            .expect("b");
        assert_eq!(ep.await_by(7, queued, 0xA1), Ok(300), "its own deadline");
        let first = recv_one(&ep).expect("a received");
        let second = recv_one(&ep).expect("b received");
        assert_eq!(
            ep.await_by(7, served, 0xB2),
            Ok(u64::MAX),
            "in service it is still named, and has no deadline"
        );
        // The awaiter is woken, and so is the poster, which may be watching
        // for the answer some other way.
        assert_eq!(replied(&ep, first.ticket, &sink), [POSTER_SCHED, 0xA1]);
        assert_eq!(replied(&ep, second.ticket, &sink), [POSTER_SCHED, 0xB2]);
    }

    /// One answer wakes one awaiter, so a second thread awaiting the same call
    /// is refused rather than left asleep when the first takes the answer.
    #[test]
    fn a_call_is_awaited_by_one_thread_at_a_time() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let ticket = ep
            .post(&caller, POSTER_SCHED, b"a", u64::MAX, NO_LIMIT, &sink)
            .expect("a");
        assert_eq!(ep.await_by(7, ticket, 0xA1), Ok(u64::MAX));
        assert_eq!(
            ep.await_by(7, ticket, 0xA1),
            Ok(u64::MAX),
            "again, the same thread"
        );
        assert_eq!(ep.await_by(7, ticket, 0xB2), Err(Errno::Busy));
        let call = recv_one(&ep).expect("received");
        assert_eq!(
            ep.await_by(7, ticket, 0xB2),
            Err(Errno::Busy),
            "in service too"
        );
        assert_eq!(replied(&ep, call.ticket, &sink), [POSTER_SCHED, 0xA1]);
    }

    /// A call withdrawn while a thread awaits it wakes that thread, which
    /// then finds it gone rather than waiting for an answer that never comes.
    #[test]
    fn withdrawing_an_awaited_call_wakes_its_awaiter() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let queued = ep
            .post(&caller, POSTER_SCHED, b"a", u64::MAX, NO_LIMIT, &sink)
            .expect("a");
        let served = ep
            .post(&caller, POSTER_SCHED, b"b", u64::MAX, NO_LIMIT, &sink)
            .expect("b");
        let _ = recv_one(&ep).expect("a received");
        assert_eq!(ep.await_by(7, queued, 0xA1), Ok(u64::MAX));
        assert_eq!(ep.await_by(7, served, 0xB2), Ok(u64::MAX));
        for (ticket, awaiter) in [(queued, 0xA1), (served, 0xB2)] {
            let woken = ep.cancel_one(7, ticket).expect("withdrawn");
            assert_eq!(tasks(&woken), [POSTER_SCHED, awaiter]);
            assert!(matches!(
                ep.take_reply(7, ticket, 0, &sink),
                ReplyOutcome::Unknown
            ));
        }
    }

    #[test]
    fn awaiting_a_call_settled_or_not_the_callers_changes_nothing() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let ticket = ep
            .post(&caller, POSTER_SCHED, b"a", 300, NO_LIMIT, &sink)
            .expect("a");
        assert_eq!(ep.await_by(8, ticket, 0xA1), Ok(u64::MAX), "another's call");
        let call = recv_one(&ep).expect("received");
        assert_eq!(replied(&ep, call.ticket, &sink), [POSTER_SCHED]);
        assert_eq!(ep.await_by(7, ticket, 0xA1), Ok(u64::MAX), "answered");
        assert_eq!(ready_bytes(ep.take_reply(7, ticket, 0, &sink)), b"r");
    }

    #[test]
    fn cancel_one_withdraws_only_the_posters_ticket() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let ticket = ep
            .post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        // A foreign claimant cancels nothing (no existence oracle).
        assert!(ep.cancel_one(8, ticket).is_none());
        assert_eq!(ep.outstanding(), 1);
        // The rightful poster withdraws it, freeing the slot.
        assert!(ep.cancel_one(7, ticket).is_some());
        assert_eq!(ep.outstanding(), 0);
        // A second cancel finds nothing.
        assert!(ep.cancel_one(7, ticket).is_none());
    }

    /// Every room the endpoint promises later operations is reserved, and the
    /// turn order names exactly the callers with a request waiting.
    fn assert_room_reserved(ep: &CallEndpoint) {
        let g = ep.inner.lock();
        let pending: usize = g.lanes.iter().map(|(_, lane)| lane.pending.len()).sum();
        assert_eq!(pending, g.pending, "the pending count is the lanes' sum");
        assert!(
            g.serving.capacity() >= g.serving.len() + g.pending,
            "every pending call has its place among the calls in service"
        );
        let served: usize = g.lanes.iter().map(|(_, lane)| lane.in_service.len()).sum();
        assert_eq!(served, g.serving.len(), "every call in service is indexed");
        for (sender, lane) in g.lanes.iter() {
            assert!(
                lane.in_service.capacity() >= lane.in_service.len() + lane.pending.len(),
                "every pending call has its place in service"
            );
            assert!(
                lane.completed.capacity() >= lane.completed.len() + lane.unanswered(),
                "every call a caller is owed has its reply slot"
            );
            let timed = lane
                .unanswered_calls()
                .filter(|&(_, deadline)| deadline != u64::MAX)
                .count();
            assert_eq!(timed, lane.timed, "every timed call is counted");
            for call in &lane.in_service {
                assert_eq!(g.serving.get(&call.ticket), Some(&sender));
            }
            assert_eq!(
                lane.paid.as_ref().map(Charge::units),
                Some(lane.storage()),
                "a lane in use is its caller's, storage and all"
            );
        }
        assert_eq!(
            g.lanes.has_turn(),
            g.pending > 0,
            "a caller with a request waiting is in the turn order"
        );
    }

    fn endpoint_of_depth(per_sender: usize, sink: &RecordingSink) -> CallEndpoint {
        let creator = task_with(1, &[]);
        CallEndpoint::create(
            EndpointId(0xE0),
            &creator,
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            CallEndpointLimits {
                max_request: 64,
                max_reply: 64,
                per_sender,
            },
            NO_LIMIT,
            sink,
        )
        .expect("endpoint")
    }

    /// The lock-out a shared total allowed: a caller that posted and never
    /// collected its replies held the endpoint against every other caller.
    #[test]
    fn a_full_caller_holds_only_its_own_depth() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(2, &sink);
        let hog = task_with(9, &[]);
        for request in [b"a", b"b"] {
            ep.post(&hog, POSTER_SCHED, request, u64::MAX, NO_LIMIT, &sink)
                .expect("posted");
        }
        assert_eq!(
            ep.post(&hog, POSTER_SCHED, b"c", u64::MAX, NO_LIMIT, &sink),
            Err(Errno::WouldBlock),
            "its own unanswered calls fill its own depth"
        );
        let other = task_with(7, &[]);
        for request in [b"x", b"y"] {
            ep.post(&other, POSTER_SCHED, request, u64::MAX, NO_LIMIT, &sink)
                .expect("another caller is never refused for the hog's calls");
        }
        assert_room_reserved(&ep);
    }

    /// Room comes back as the server answers, never as the caller collects:
    /// a blocking call waiting for room waits on the server, so a caller whose
    /// answers wait for it to collect them can never wait on itself.
    #[test]
    fn the_depth_bounds_unanswered_calls_and_an_answer_frees_room() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(2, &sink);
        let caller = task_with(9, &[]);
        let post = || ep.post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink);
        for _ in 0..2 {
            post().expect("posted");
        }
        assert!(!ep.room_or_wait(0x10, 9), "recorded");
        assert_eq!(post(), Err(Errno::WouldBlock));
        let call = recv_one(&ep).expect("received");
        let woken = ep.reply(call.ticket, b"r", &sink).expect("replied");
        assert_eq!(
            tasks(&woken),
            [0x10, POSTER_SCHED],
            "the answer wakes what waits for room"
        );
        ep.post(&caller, 0x10, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("the answer made room for the thread it was handed to");
        assert!(ep.leave_room_wait(0x10).is_empty(), "a used slot");
        assert_eq!(post(), Err(Errno::WouldBlock));
        while let Some(call) = recv_one(&ep) {
            let _ = ep.reply(call.ticket, b"r", &sink).expect("replied");
        }
        for _ in 0..2 {
            post().expect("uncollected answers never hold room");
        }
        assert_room_reserved(&ep);
    }

    #[test]
    fn recv_call_serves_callers_in_turn_each_oldest_first() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(4, &sink);
        let (a, b, c) = (task_with(1, &[]), task_with(2, &[]), task_with(3, &[]));
        for request in [b"a1", b"a2", b"a3"] {
            ep.post(&a, POSTER_SCHED, request, u64::MAX, NO_LIMIT, &sink)
                .expect("a");
        }
        ep.post(&b, POSTER_SCHED, b"b1", u64::MAX, NO_LIMIT, &sink)
            .expect("b");
        ep.post(&c, POSTER_SCHED, b"c1", u64::MAX, NO_LIMIT, &sink)
            .expect("c");
        ep.post(&b, POSTER_SCHED, b"b2", u64::MAX, NO_LIMIT, &sink)
            .expect("b");
        let order: alloc::vec::Vec<alloc::vec::Vec<u8>> = core::iter::from_fn(|| recv_one(&ep))
            .map(|call| call.request.as_bytes().to_vec())
            .collect();
        let order: alloc::vec::Vec<&[u8]> = order.iter().map(alloc::vec::Vec::as_slice).collect();
        assert_eq!(order, [&b"a1"[..], b"b1", b"c1", b"a2", b"b2", b"a3"]);
        assert_room_reserved(&ep);
    }

    #[test]
    fn a_too_large_request_keeps_its_callers_turn() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(4, &sink);
        let (a, b) = (task_with(1, &[]), task_with(2, &[]));
        ep.post(&a, POSTER_SCHED, b"large", u64::MAX, NO_LIMIT, &sink)
            .expect("a");
        ep.post(&b, POSTER_SCHED, b"s", u64::MAX, NO_LIMIT, &sink)
            .expect("b");
        assert!(matches!(
            ep.recv_call(2),
            RecvCall::TooLarge { request_len: 5 }
        ));
        assert_eq!(recv_one(&ep).expect("a's turn").sender, 1);
        assert_eq!(recv_one(&ep).expect("then b's").sender, 2);
    }

    #[test]
    fn a_call_is_charged_to_its_caller_until_it_ends_however_it_ends() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(8, &sink);
        let caller = task_with(7, &[]);
        let charge = CallEndpointLimits {
            max_request: 64,
            max_reply: 64,
            per_sender: 8,
        }
        .call_charge();
        let held = || caller.charges().held(LimitKind::IpcQueueBytes);
        let lane = || ep.inner.lock().lanes.get(7).map_or(0, CallLane::storage);
        let post = |deadline| {
            ep.post(&caller, POSTER_SCHED, b"q", deadline, NO_LIMIT, &sink)
                .expect("posted")
        };
        // Collected.
        let collected = post(u64::MAX);
        assert_eq!(held(), lane() + charge, "the call and the lane it opened");
        let call = recv_one(&ep).expect("received");
        assert_eq!(
            held(),
            lane() + charge,
            "a call in service is still its caller's"
        );
        let _ = ep.reply(call.ticket, b"r", &sink).expect("replied");
        assert_eq!(
            held(),
            lane() + charge,
            "an uncollected reply is still its caller's"
        );
        assert_eq!(ready_bytes(ep.take_reply(7, collected, 0, &sink)), b"r");
        assert_eq!(held(), 0, "the idle lane went back to the owner's spares");
        // Timed out, pending and in service.
        let queued = post(10);
        assert!(matches!(
            ep.take_reply(7, queued, 10, &sink),
            ReplyOutcome::TimedOut(_)
        ));
        let served = post(10);
        let _ = recv_one(&ep).expect("received");
        assert!(matches!(
            ep.take_reply(7, served, 10, &sink),
            ReplyOutcome::TimedOut(_)
        ));
        assert_eq!(held(), 0);
        // Withdrawn.
        let withdrawn = post(u64::MAX);
        assert!(ep.cancel_one(7, withdrawn).is_some());
        assert_eq!(held(), 0);
        // Its caller gone, or the endpoint torn down.
        let _ = post(u64::MAX);
        let _ = post(u64::MAX);
        assert_eq!(ep.cancel_posted_by(7, &sink), 2);
        assert_eq!(held(), 0);
        let _ = post(u64::MAX);
        drop(ep.destroy(&sink));
        assert_eq!(held(), 0);
    }

    #[test]
    fn a_caller_past_its_own_budget_is_refused_and_charged_nothing() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(8, &sink);
        let caller = task_with(7, &[]);
        let lane = CallLane::fresh(8).expect("a lane").storage();
        let limit = lane
            + CallEndpointLimits {
                max_request: 64,
                max_reply: 64,
                per_sender: 8,
            }
            .call_charge();
        ep.post(&caller, POSTER_SCHED, b"one", u64::MAX, limit, &sink)
            .expect("fits");
        assert_eq!(
            ep.post(&caller, POSTER_SCHED, b"two", u64::MAX, limit, &sink),
            Err(Errno::LimitExceeded)
        );
        assert!(sink
            .ids()
            .contains(&AuditEvent::IpcSenderLimitReached.id().0));
        assert_eq!(caller.charges().held(LimitKind::IpcQueueBytes), limit);
        assert_eq!(ep.outstanding(), 1);
        let other = task_with(9, &[]);
        ep.post(&other, POSTER_SCHED, b"mine", u64::MAX, limit, &sink)
            .expect("one caller's budget is never another's");
    }

    /// Paying for its lane is the caller's own budget refusing it, whether the
    /// lane is fresh or a spare another caller left, and is recorded as that,
    /// never as the heap failing.
    #[test]
    fn a_caller_that_cannot_pay_for_its_lane_is_refused_as_over_its_limit() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(8, &sink);
        let charge = CallEndpointLimits {
            max_request: 64,
            max_reply: 64,
            per_sender: 8,
        }
        .call_charge();
        let fresh = task_with(7, &[]);
        assert_eq!(
            ep.post(&fresh, POSTER_SCHED, b"q", u64::MAX, charge, &sink),
            Err(Errno::LimitExceeded),
            "the call fits its budget but a fresh lane does not"
        );
        let early = task_with(8, &[]);
        let ticket = ep
            .post(&early, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        let call = recv_one(&ep).expect("received");
        let _ = ep.reply(call.ticket, b"r", &sink).expect("replied");
        let _ = ready_bytes(ep.take_reply(8, ticket, 0, &sink));
        assert_eq!(ep.inner.lock().lanes.spares(), 1, "its lane is kept");
        let late = task_with(9, &[]);
        assert_eq!(
            ep.post(&late, POSTER_SCHED, b"q", u64::MAX, charge, &sink),
            Err(Errno::LimitExceeded),
            "nor does the spare it would take"
        );
        let refused = AuditEvent::IpcSenderLimitReached.id().0;
        assert_eq!(sink.ids().iter().filter(|&&id| id == refused).count(), 2);
        assert!(!sink.ids().contains(&AuditEvent::PayloadAllocFailed.id().0));
        for caller in [&fresh, &late] {
            assert_eq!(caller.charges().held(LimitKind::IpcQueueBytes), 0);
        }
    }

    /// A lane grows as its caller's calls need, and only as far as the caller
    /// can pay: its budget bounds what it holds, the lane's storage included.
    #[test]
    fn a_lane_grows_only_as_far_as_its_caller_can_pay() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(8, &sink);
        let caller = task_with(7, &[]);
        let charge = CallEndpointLimits {
            max_request: 64,
            max_reply: 64,
            per_sender: 8,
        }
        .call_charge();
        let limit = CallLane::fresh(8).expect("a lane").storage() + 5 * charge;
        let post = || ep.post(&caller, POSTER_SCHED, b"q", u64::MAX, limit, &sink);
        for _ in 0..SPARE_LANE_ITEMS {
            post().expect("the lane as made has room");
        }
        assert_eq!(
            post(),
            Err(Errno::LimitExceeded),
            "growing the lane would carry its caller past its limit"
        );
        assert!(caller.charges().held(LimitKind::IpcQueueBytes) <= limit);
        assert_eq!(ep.outstanding(), SPARE_LANE_ITEMS);
        assert_room_reserved(&ep);
    }

    /// A caller that never collects its answers is refused once it holds the
    /// ceiling of them, however large its budget, so its lane stays a bounded
    /// search; collecting one lets it post again, and no other caller is
    /// refused for it.
    #[test]
    fn a_caller_leaving_its_answers_uncollected_is_refused_at_the_ceiling() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(1, &sink);
        let hoarder = task_with(9, &[]);
        let post = || ep.post(&hoarder, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink);
        let mut answered = alloc::vec::Vec::new();
        for _ in 0..IPC_SENDER_DEPTH_MAX {
            answered.push(post().expect("below the ceiling"));
            let call = recv_one(&ep).expect("received");
            let _ = ep.reply(call.ticket, b"r", &sink).expect("replied");
        }
        assert_eq!(post(), Err(Errno::LimitExceeded));
        assert!(sink
            .ids()
            .contains(&AuditEvent::IpcSenderLimitReached.id().0));
        assert_eq!(ep.outstanding(), IPC_SENDER_DEPTH_MAX);
        let other = task_with(7, &[]);
        ep.post(&other, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("another caller is never refused for it");
        let _ = ready_bytes(ep.take_reply(9, answered[0], 0, &sink));
        post().expect("a collected answer lets it post again");
        assert_room_reserved(&ep);
    }

    /// The calls posted below the ceiling may all be answered, taking a caller
    /// past it, and it is then refused, never told to wait, until it has
    /// collected enough to hold fewer: collecting one is not always enough.
    #[test]
    fn a_caller_answered_past_the_ceiling_collects_below_it_to_post() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(2, &sink);
        let hoarder = task_with(9, &[]);
        let post = || ep.post(&hoarder, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink);
        let answer = || {
            let call = recv_one(&ep).expect("received");
            let _ = ep.reply(call.ticket, b"r", &sink).expect("replied");
        };
        let mut answered = alloc::vec::Vec::new();
        for _ in 1..IPC_SENDER_DEPTH_MAX {
            answered.push(post().expect("below the ceiling"));
            answer();
        }
        for _ in 0..2 {
            answered.push(post().expect("below the ceiling, to its depth"));
        }
        answer();
        answer();
        assert_eq!(
            post(),
            Err(Errno::LimitExceeded),
            "past it, never WouldBlock"
        );
        assert!(ep.room_or_wait(0x10, 9), "no room is waited for");
        drop(ep.leave_room_wait(0x10));
        let _ = ready_bytes(ep.take_reply(9, answered[0], 0, &sink));
        assert_eq!(
            post(),
            Err(Errno::LimitExceeded),
            "one collected is not enough"
        );
        let _ = ready_bytes(ep.take_reply(9, answered[1], 0, &sink));
        post().expect("below the ceiling again");
        assert_room_reserved(&ep);
    }

    /// Room is the depth of calls waiting on the server, exactly what refuses
    /// a post `WouldBlock`: an answer leaves room whether or not it is
    /// collected, and a closed endpoint has room, so a woken caller posts and
    /// finds it gone.
    #[test]
    fn room_is_the_depth_of_calls_waiting_on_the_server() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(2, &sink);
        let caller = task_with(9, &[]);
        let post = || ep.post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink);
        for _ in 0..2 {
            post().expect("posted");
        }
        assert!(
            !ep.room_or_wait(0x10, 9),
            "its depth is waiting on the server"
        );
        assert_eq!(post(), Err(Errno::WouldBlock));
        assert!(
            ep.room_or_wait(0x20, 7),
            "another caller's room is untouched"
        );
        let call = recv_one(&ep).expect("received");
        let woken = ep.reply(call.ticket, b"r", &sink).expect("replied");
        assert!(
            woken.tasks().any(|task| task == 0x10),
            "an answer makes room, collected or not"
        );
        assert!(ep.room_or_wait(0x10, 9), "for the thread woken");
        drop(ep.leave_room_wait(0x10));
        drop(ep.destroy(&sink));
        assert!(
            ep.room_or_wait(0x10, 9),
            "a closed endpoint has room to find it gone"
        );
    }

    fn named(wake: &RoomWake<u64>) -> alloc::vec::Vec<u64> {
        let mut tasks: alloc::vec::Vec<u64> = wake.tasks().collect();
        tasks.sort_unstable();
        tasks
    }

    /// Fill caller 7's depth of one on `ep` and leave `waiters` waiting as it.
    fn waiting_at_depth_one(ep: &CallEndpoint, waiters: &[u64], sink: &RecordingSink) {
        let caller = task_with(7, &[]);
        ep.post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, sink)
            .expect("fills the depth");
        for &waiter in waiters {
            assert!(!ep.room_or_wait(waiter, 7), "{waiter}");
        }
    }

    /// Two threads of one caller wait at its full depth: an answer frees one
    /// slot and wakes one of them, the first to wait, and no sibling may take
    /// that slot from it.
    #[test]
    fn one_answer_to_two_threads_waiting_as_one_caller_wakes_one() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(1, &sink);
        waiting_at_depth_one(&ep, &[0x10, 0x11], &sink);
        assert!(ep.room_or_wait(0x20, 8), "another caller has room");
        let call = recv_one(&ep).expect("received");
        assert_eq!(
            replied(&ep, call.ticket, &sink),
            [0x10, POSTER_SCHED],
            "the first to wait, and the call's poster"
        );
        let caller = task_with(7, &[]);
        assert_eq!(
            ep.post(&caller, 0x11, b"q", u64::MAX, NO_LIMIT, &sink),
            Err(Errno::WouldBlock),
            "the slot is the woken thread's"
        );
        ep.post(&caller, 0x10, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("its own slot");
        assert!(ep.leave_room_wait(0x10).is_empty(), "used up");
        let call = recv_one(&ep).expect("received");
        assert!(
            replied(&ep, call.ticket, &sink).contains(&0x11),
            "the next answer wakes the next"
        );
        for waiter in [0x11, 0x20] {
            drop(ep.leave_room_wait(waiter));
        }
    }

    /// A thread an answer woke that leaves its wait without posting — its post
    /// refused, or the thread killed — passes the slot to the next thread
    /// waiting as its caller.
    #[test]
    fn a_woken_caller_leaving_unposted_passes_the_wake_on() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(1, &sink);
        waiting_at_depth_one(&ep, &[0x10, 0x11, 0x12], &sink);
        let call = recv_one(&ep).expect("received");
        let _ = ep.reply(call.ticket, b"r", &sink).expect("replied");
        let caller = task_with(7, &[]);
        assert_eq!(
            ep.post(&caller, 0x10, b"q", u64::MAX, 0, &sink),
            Err(Errno::LimitExceeded),
            "refused for its budget, though the slot was its own"
        );
        assert_eq!(
            named(&ep.leave_room_wait(0x10)),
            [0x11],
            "refused, it hands on"
        );
        assert_eq!(named(&ep.leave_room_wait(0x11)), [0x12], "killed, too");
        ep.post(&caller, 0x12, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("the last posts");
        assert!(ep.leave_room_wait(0x12).is_empty());
    }

    /// A thread that looks for room again keeps its place in its caller's line,
    /// so a wait re-entered after a spurious wake is never overtaken.
    #[test]
    fn a_rewatch_keeps_its_place_in_line() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(1, &sink);
        waiting_at_depth_one(&ep, &[0x10, 0x11, 0x10, 0x11], &sink);
        let call = recv_one(&ep).expect("received");
        let woken = replied(&ep, call.ticket, &sink);
        assert!(woken.contains(&0x10) && !woken.contains(&0x11));
        for waiter in [0x10, 0x11] {
            drop(ep.leave_room_wait(waiter));
        }
    }

    /// A lane at its depth takes no call, whatever slot its room records claim
    /// a thread holds: the depth refuses on its own, failing closed should the
    /// records and the lane ever disagree.
    #[test]
    fn a_full_lane_refuses_a_holder_whatever_the_room_records_say() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(1, &sink);
        let caller = task_with(7, &[]);
        ep.post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("fills the depth");
        assert!(
            ep.inner.lock().room.look(0x10, 7, 1),
            "records that disagree with the lane"
        );
        assert_eq!(
            ep.post(&caller, 0x10, b"q", u64::MAX, NO_LIMIT, &sink),
            Err(Errno::WouldBlock)
        );
        assert_eq!(ep.outstanding(), 1, "the depth holds");
        drop(ep.leave_room_wait(0x10));
    }

    /// A caller that has ended is never woken for room, and leaves no record
    /// behind to be woken in its place later.
    #[test]
    fn an_ended_caller_leaves_no_wait_for_room_behind() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(1, &sink);
        waiting_at_depth_one(&ep, &[0x10], &sink);
        assert_eq!(ep.cancel_posted_by(7, &sink), 1);
        assert!(ep.leave_room_wait(0x10).is_empty());
        let named: alloc::vec::Vec<u64> = ep.destroy(&sink).tasks().collect();
        assert!(named.is_empty(), "its wait went with it");
    }

    /// The answer lands in the room the request came in, handed back wiped, so
    /// none of the request is left in the answer's slack.
    #[test]
    fn a_kept_room_is_wiped_between_request_and_answer() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let request = [0xAB; 64];
        let ticket = ep
            .post(&caller, POSTER_SCHED, &request, u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        let call = recv_one(&ep).expect("received");
        assert_eq!(call.request.as_bytes(), request);
        assert_eq!(call.request.room.capacity(), 128, "for the largest answer");
        assert_eq!(call.request.room.written(), 64, "only the request touched");
        ep.keep_room(call);
        let _ = ep.reply(ticket, b"r", &sink).expect("replied");
        let ReplyOutcome::Ready(answer) = ep.take_reply(7, ticket, 0, &sink) else {
            panic!("answered");
        };
        assert_eq!(answer.as_bytes(), b"r");
        assert_eq!(answer.room.written(), 64);
        assert!(
            slack(&answer, 1).iter().all(|&byte| byte == 0),
            "no request byte is left in the slack"
        );
    }

    /// An answer given with the call itself is written over its request, wiped
    /// first.
    #[test]
    fn an_answer_given_with_the_call_is_written_over_its_wiped_request() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let request = [0xAB; 64];
        let ticket = ep
            .post(&caller, POSTER_SCHED, &request, u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        let call = recv_one(&ep).expect("received");
        let _ = ep.reply_with(call, b"ok", &sink).expect("replied");
        let ReplyOutcome::Ready(answer) = ep.take_reply(7, ticket, 0, &sink) else {
            panic!("answered");
        };
        assert_eq!(answer.as_bytes(), b"ok");
        assert!(slack(&answer, 2).iter().all(|&byte| byte == 0));
    }

    /// A call withdrawn while the server holds its room is gone when the room
    /// comes back: the room is dropped, the answer refused, and nothing is left
    /// charged.
    #[test]
    fn a_call_cancelled_while_its_room_is_out_drops_the_room_cleanly() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let post = || ep.post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink);
        let ticket = post().expect("posted");
        let call = recv_one(&ep).expect("received");
        assert!(ep.cancel_one(7, ticket).is_some());
        ep.keep_room(call);
        assert_eq!(ep.reply(ticket, b"r", &sink).err(), Some(Errno::NotFound));
        let again = post().expect("posted");
        let call = recv_one(&ep).expect("received");
        assert!(ep.cancel_one(7, again).is_some());
        assert_eq!(
            ep.reply_with(call, b"r", &sink).err(),
            Some(Errno::NotFound)
        );
        assert_eq!(ep.outstanding(), 0);
        assert_eq!(caller.charges().held(LimitKind::IpcQueueBytes), 0);
    }

    /// An answer whose fill fails leaves its call in service and its room
    /// wiped, so the fill can be run again.
    #[test]
    fn a_failed_fill_leaves_the_call_in_service_and_its_room_wiped() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let ticket = ep
            .post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        ep.keep_room(recv_one(&ep).expect("received"));
        let failed = ep.reply_from(ticket, 4, &sink, |room| {
            room.fill(0xEE);
            Err(Errno::BadAddress)
        });
        assert_eq!(failed.err(), Some(Errno::BadAddress));
        let landed = ep.reply_from(ticket, 2, &sink, |room| {
            room.copy_from_slice(b"ok");
            Ok::<(), Errno>(())
        });
        assert!(matches!(landed, Ok(Ok(_))));
        let ReplyOutcome::Ready(answer) = ep.take_reply(7, ticket, 0, &sink) else {
            panic!("answered");
        };
        assert_eq!(answer.as_bytes(), b"ok");
        assert!(slack(&answer, 2).iter().all(|&byte| byte == 0));
    }

    /// A call is given room for what its caller can take, never more than the
    /// endpoint allows, and touches only its request.
    #[test]
    fn a_call_takes_a_room_for_what_its_caller_can_take() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        ep.post_within(
            &caller,
            (POSTER_SCHED, Collector::Poster),
            b"q",
            16,
            u64::MAX,
            NO_LIMIT,
            &sink,
        )
        .expect("posted");
        let call = recv_one(&ep).expect("received");
        assert_eq!(call.request.room.capacity(), 16);
        assert_eq!(call.request.room.written(), 1);
        ep.post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        let any = recv_one(&ep).expect("received");
        assert_eq!(any.request.room.capacity(), 128, "the endpoint's bound");
    }

    /// An answer longer than its caller can take completes the call holding
    /// nothing, so the caller is told rather than handed part of it.
    #[test]
    fn an_answer_longer_than_its_caller_can_take_completes_the_call_holding_nothing() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let ticket = ep
            .post_within(
                &caller,
                (POSTER_SCHED, Collector::Poster),
                b"q",
                2,
                u64::MAX,
                NO_LIMIT,
                &sink,
            )
            .expect("posted");
        ep.keep_room(recv_one(&ep).expect("received"));
        let _ = ep
            .reply(ticket, b"long", &sink)
            .expect("the call completes");
        let ReplyOutcome::Ready(answer) = ep.take_reply(7, ticket, 0, &sink) else {
            panic!("answered");
        };
        assert!(answer.is_too_long());
        assert!(answer.is_empty());
        assert_eq!(ep.outstanding(), 0);
        assert_eq!(caller.charges().held(LimitKind::IpcQueueBytes), 0);
    }

    /// An answer is written with the endpoint's lock released, so the copy of
    /// a large answer holds up no poster, receiver or collector.
    #[test]
    fn an_answer_is_written_with_the_endpoints_lock_released() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let ticket = ep
            .post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        ep.keep_room(recv_one(&ep).expect("received"));
        let answered = ep.reply_from(ticket, 2, &sink, |room| {
            assert!(ep.inner.try_lock().is_some(), "the lock is free");
            room.copy_from_slice(b"ok");
            Ok::<(), Errno>(())
        });
        assert!(matches!(answered, Ok(Ok(_))));
        assert_eq!(ready_bytes(ep.take_reply(7, ticket, 0, &sink)), b"ok");
    }

    /// A call withdrawn while its answer is written is not answered: the
    /// answer is refused and dropped, and the call leaves nothing behind.
    #[test]
    fn a_call_withdrawn_while_its_answer_is_written_is_not_answered() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        let ticket = ep
            .post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        ep.keep_room(recv_one(&ep).expect("received"));
        let answered = ep.reply_from(ticket, 2, &sink, |room| {
            // A lock still held here would make the withdrawal spin for ever.
            assert!(ep.inner.try_lock().is_some());
            assert!(ep.cancel_one(7, ticket).is_some(), "withdrawn meanwhile");
            room.copy_from_slice(b"ok");
            Ok::<(), Errno>(())
        });
        assert_eq!(
            answered.map(core::result::Result::err),
            Ok(Some(Errno::NotFound))
        );
        assert!(!sink.ids().contains(&AuditEvent::CallReplyDenied.id().0));
        assert!(matches!(
            ep.take_reply(7, ticket, 0, &sink),
            ReplyOutcome::Unknown
        ));
        assert_eq!(ep.outstanding(), 0);
        assert_eq!(caller.charges().held(LimitKind::IpcQueueBytes), 0);
    }

    /// A destruction tells each caller whose calls it cancelled, once what
    /// those calls held of its budget is back.
    #[test]
    fn a_destruction_tells_each_caller_once_its_charges_come_back() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let callers = [task_with(7, &[]), task_with(8, &[])];
        for caller in &callers {
            ep.post(caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
                .expect("posted");
        }
        let mut told = alloc::vec::Vec::new();
        ep.destroy(&sink).release_each(|caller| {
            let held = callers
                .iter()
                .find(|task| task.process().0 == caller)
                .map(|task| task.charges().held(LimitKind::IpcQueueBytes));
            told.push((caller, held));
        });
        told.sort_unstable();
        assert_eq!(told, [(7, Some(0)), (8, Some(0))]);
    }

    /// A reply finds its call by ticket, whichever of many callers posted it.
    #[test]
    fn a_reply_finds_its_caller_among_many() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(4, &sink);
        let callers: alloc::vec::Vec<TaskCapabilities> =
            (1..=40).map(|id| task_with(id, &[])).collect();
        for caller in &callers {
            for _ in 0..2 {
                ep.post(caller, caller.process().0, b"q", u64::MAX, NO_LIMIT, &sink)
                    .expect("posted");
            }
        }
        let mut received = alloc::vec::Vec::new();
        while let Some(call) = recv_one(&ep) {
            assert_eq!(
                ep.peer_origin(call.ticket).map(|origin| origin.pid()),
                Some(call.sender)
            );
            received.push(call);
        }
        assert_room_reserved(&ep);
        for call in received.into_iter().rev() {
            assert_eq!(replied(&ep, call.ticket, &sink), [call.sender]);
        }
        assert_room_reserved(&ep);
    }

    #[test]
    fn receive_reply_and_collection_find_their_room_reserved() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(4, &sink);
        let callers = [task_with(1, &[]), task_with(2, &[]), task_with(3, &[])];
        let mut tickets = alloc::vec::Vec::new();
        for caller in &callers {
            for _ in 0..3 {
                let ticket = ep
                    .post(caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
                    .expect("posted");
                tickets.push((caller.process().0, ticket));
                assert_room_reserved(&ep);
            }
        }
        while let Some(call) = recv_one(&ep) {
            assert_room_reserved(&ep);
            let _ = ep.reply(call.ticket, b"r", &sink).expect("replied");
            assert_room_reserved(&ep);
        }
        for (caller, ticket) in tickets {
            assert_eq!(ready_bytes(ep.take_reply(caller, ticket, 0, &sink)), b"r");
            assert_room_reserved(&ep);
        }
        assert_eq!(ep.outstanding(), 0);
    }

    #[test]
    fn a_callers_lane_is_kept_for_reuse_once_it_holds_nothing() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(4, &sink);
        let caller = task_with(7, &[]);
        for _ in 0..3 {
            let ticket = ep
                .post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
                .expect("posted");
            let call = recv_one(&ep).expect("received");
            let _ = ep.reply(call.ticket, b"r", &sink).expect("replied");
            let _ = ready_bytes(ep.take_reply(7, ticket, 0, &sink));
            assert_eq!(ep.inner.lock().lanes.len(), 0, "an idle lane is retired");
        }
        assert_eq!(
            ep.inner.lock().lanes.spares(),
            1,
            "and its storage kept, so the next post allocates no lane"
        );
    }

    #[test]
    fn an_idle_endpoint_hands_back_an_in_service_table_a_burst_grew() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(IPC_SENDER_DEPTH_MAX, &sink);
        let caller = task_with(7, &[]);
        let tickets: alloc::vec::Vec<CallTicket> = (0..2 * IDLE_IN_SERVICE)
            .map(|_| {
                ep.post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
                    .expect("posted")
            })
            .collect();
        while let Some(call) = recv_one(&ep) {
            let _ = ep.reply(call.ticket, b"r", &sink).expect("replied");
        }
        assert!(ep.inner.lock().serving.capacity() > IDLE_IN_SERVICE);
        for ticket in tickets {
            let _ = ready_bytes(ep.take_reply(7, ticket, 0, &sink));
        }
        assert_eq!(
            ep.inner.lock().serving.capacity(),
            0,
            "nothing a burst grew outlives it"
        );
    }

    /// A caller is noted in the index the first time its lane opens here, and
    /// the endpoint going takes its own notes and leaves another's.
    #[test]
    fn a_destroyed_endpoint_takes_its_notes_with_it() {
        let sink = RecordingSink::new();
        let index = Arc::new(SenderIndex::new());
        let going = open_endpoint(&sink);
        let staying = endpoint_of_depth(4, &sink);
        for ep in [&going, &staying] {
            ep.note_senders_in(Arc::clone(&index));
        }
        let (seven, eight) = (task_with(7, &[]), task_with(8, &[]));
        for (ep, caller) in [(&going, &seven), (&going, &eight), (&staying, &seven)] {
            ep.post(caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
                .expect("posted");
        }
        assert_eq!(index.uses(7), [going.id(), staying.id()]);
        assert_eq!(index.uses(8), [going.id()]);
        drop(going.destroy(&sink));
        assert_eq!(index.uses(7), [staying.id()]);
        assert!(index.uses(8).is_empty());
    }

    /// A lane retires with every answer collected and opens again with the
    /// next call, and only its first opening notes the caller: the endpoint's
    /// own filter answers the rest, so a call takes no other lock. A caller
    /// that ended is noted afresh should its number be drawn again.
    #[test]
    fn a_lane_reopened_many_times_is_noted_once() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let index = Arc::new(SenderIndex::new());
        ep.note_senders_in(Arc::clone(&index));
        let caller = task_with(7, &[]);
        let round = || {
            let ticket = ep
                .post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
                .expect("posted");
            let call = recv_one(&ep).expect("received");
            let _ = ep.reply(call.ticket, b"r", &sink).expect("replied");
            let _ = ready_bytes(ep.take_reply(7, ticket, 0, &sink));
            assert_eq!(ep.inner.lock().lanes.len(), 0, "its lane retired");
        };
        round();
        assert_eq!(index.uses(7), [ep.id()]);
        // Taken behind the endpoint's back, so a second note would show.
        drop(index.take(7));
        for _ in 0..8 {
            round();
        }
        assert!(index.uses(7).is_empty(), "noted once");
        assert_eq!(ep.cancel_posted_by(7, &sink), 0);
        round();
        assert_eq!(index.uses(7), [ep.id()], "noted afresh");
    }

    /// A teardown names the threads waiting on this endpoint — the poster and
    /// awaiter of every call it cancels unanswered, and every thread parked
    /// for room — and no other: an answered call's poster was woken already.
    #[test]
    fn destroy_names_exactly_the_threads_waiting_on_the_endpoint() {
        let sink = RecordingSink::new();
        let ep = endpoint_of_depth(1, &sink);
        let queued = task_with(7, &[]);
        let served = task_with(8, &[]);
        let answered = task_with(9, &[]);
        let in_service = ep
            .post(&served, 0x18, b"s", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        assert_eq!(recv_one(&ep).expect("received").ticket, in_service);
        assert_eq!(ep.await_by(8, in_service, 0x28), Ok(u64::MAX));
        let done = ep
            .post(&answered, 0x19, b"d", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        assert_eq!(recv_one(&ep).expect("received").ticket, done);
        let _ = ep.reply(done, b"r", &sink).expect("replied");
        ep.post(&queued, 0x17, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        assert!(!ep.room_or_wait(0x27, 7), "recorded");
        let elsewhere = open_endpoint(&sink);
        elsewhere
            .post(&queued, 0x37, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        assert!(elsewhere.room_or_wait(0x47, 7), "recorded");
        ep.watch_replies(0x57, 9);
        elsewhere.watch_replies(0x67, 7);
        let mut named: alloc::vec::Vec<u64> = ep.destroy(&sink).tasks().collect();
        named.sort_unstable();
        assert_eq!(named, [0x17, 0x18, 0x27, 0x28, 0x57]);
    }

    /// An answer wakes the threads watching for its caller's answers, which
    /// need not be the thread that posted, and no other caller's watcher.
    #[test]
    fn an_answer_wakes_the_threads_watching_for_it() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        ep.watch_replies(0x77, 7);
        ep.watch_replies(0x88, 8);
        let ticket = ep
            .post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        let call = recv_one(&ep).expect("received");
        let woken: alloc::vec::Vec<u64> = ep
            .reply(call.ticket, b"r", &sink)
            .expect("replied")
            .tasks()
            .collect();
        assert!(woken.contains(&POSTER_SCHED), "its poster wakes");
        assert!(woken.contains(&0x77), "and the thread watching for it");
        assert!(!woken.contains(&0x88), "another caller's watcher does not");
        let _ = ready_bytes(ep.take_reply(7, ticket, 0, &sink));
        let again = ep
            .post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        let call = recv_one(&ep).expect("received");
        let woken: alloc::vec::Vec<u64> = ep
            .reply(call.ticket, b"r", &sink)
            .expect("replied")
            .tasks()
            .collect();
        assert!(!woken.contains(&0x77), "a watch is taken by the answer");
        let _ = ready_bytes(ep.take_reply(7, again, 0, &sink));
    }

    /// An answer whose poster watches for it wakes that poster alone, however
    /// many of its caller's threads watch, and leaves their watches standing;
    /// one collected by a thread other than its poster still wakes them all.
    ///
    /// Regression: every answer woke every watcher of its caller.
    #[test]
    fn an_answer_its_poster_watches_for_wakes_that_poster_alone() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        for watcher in [POSTER_SCHED, 0x52, 0x53] {
            ep.watch_replies(watcher, 7);
        }
        let ticket = ep
            .post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        let call = recv_one(&ep).expect("received");
        assert_eq!(
            replied(&ep, call.ticket, &sink),
            [POSTER_SCHED],
            "its poster alone"
        );
        let _ = ready_bytes(ep.take_reply(7, ticket, 0, &sink));
        let delegated = ep
            .post(&caller, 0x5F, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        let call = recv_one(&ep).expect("received");
        assert_eq!(
            replied(&ep, call.ticket, &sink),
            [POSTER_SCHED, 0x52, 0x53, 0x5F],
            "a poster not watching wakes every watcher, whose watches stood"
        );
        let _ = ready_bytes(ep.take_reply(7, delegated, 0, &sink));
    }

    /// A caller's end forgets its watchers though it holds no lane, so
    /// nothing names a thread of a process that is gone.
    #[test]
    fn an_ended_callers_watchers_are_forgotten() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        ep.watch_replies(0x77, 7);
        ep.watch_replies(0x78, 7);
        assert_eq!(ep.cancel_posted_by(7, &sink), 0, "it held no lane");
        let named: alloc::vec::Vec<u64> = ep.destroy(&sink).tasks().collect();
        assert!(named.is_empty(), "its watchers went with it");
    }

    /// Watching notes the caller in the index, so the exit of a process that
    /// only ever watched still visits the endpoint.
    #[test]
    fn a_watch_notes_its_caller() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let index = Arc::new(SenderIndex::new());
        ep.note_senders_in(Arc::clone(&index));
        ep.watch_replies(0x77, 7);
        assert_eq!(index.uses(7), [ep.id()]);
    }

    /// An answer a thread awaits — a blocking call's, or one a thread named
    /// itself awaiting — wakes that thread alone and is never reported to a
    /// reaper, whose watch stands for the next answer it may take.
    ///
    /// Regression: such an answer woke every watcher of its caller and kept
    /// their reply members ready until the awaiting thread took it, so a loop
    /// parked beside a worker making blocking calls spun for every one.
    #[test]
    fn an_awaited_answer_is_its_awaiters_alone() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        ep.watch_replies(0x77, 7);

        let blocking = ep
            .post_within(
                &caller,
                (POSTER_SCHED, Collector::Poster),
                b"q",
                16,
                u64::MAX,
                NO_LIMIT,
                &sink,
            )
            .expect("posted");
        let call = recv_one(&ep).expect("received");
        assert_eq!(replied(&ep, call.ticket, &sink), [POSTER_SCHED]);
        assert!(!ep.has_ready_reply_for(7, 0), "the poster's alone");
        let _ = ready_bytes(ep.take_reply(7, blocking, 0, &sink));

        let named = ep
            .post(&caller, POSTER_SCHED, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        assert_eq!(ep.await_by(7, named, 0xA1), Ok(u64::MAX));
        let call = recv_one(&ep).expect("received");
        assert_eq!(replied(&ep, call.ticket, &sink), [POSTER_SCHED, 0xA1]);
        assert!(!ep.has_ready_reply_for(7, 0), "the awaiter's alone");
        let _ = ready_bytes(ep.take_reply(7, named, 0, &sink));

        let reaped = ep
            .post(&caller, 0x5F, b"q", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        let call = recv_one(&ep).expect("received");
        assert_eq!(
            replied(&ep, call.ticket, &sink),
            [0x5F, 0x77],
            "the watch stood for an answer a reaper may take"
        );
        assert!(ep.has_ready_reply_for(7, 0));
        let _ = ready_bytes(ep.take_reply(7, reaped, 0, &sink));
    }

    /// An await ended without its answer hands the call back to the reapers:
    /// an answer already in wakes the caller's watchers and is reported to
    /// them, and one still to come is theirs when it lands. Another thread's
    /// abandon changes nothing.
    #[test]
    fn an_abandoned_await_hands_the_call_back_to_the_reapers() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        ep.watch_replies(0x77, 7);
        let answered = ep
            .post(&caller, POSTER_SCHED, b"a", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        assert_eq!(ep.await_by(7, answered, 0xA1), Ok(u64::MAX));
        let call = recv_one(&ep).expect("received");
        assert_eq!(replied(&ep, call.ticket, &sink), [POSTER_SCHED, 0xA1]);

        assert!(tasks(&ep.abandon_await(7, answered, 0xB2)).is_empty());
        assert!(!ep.has_ready_reply_for(7, 0), "still the awaiter's");
        assert_eq!(tasks(&ep.abandon_await(7, answered, 0xA1)), [0x77]);
        assert!(ep.has_ready_reply_for(7, 0), "a reaper's again");
        let _ = ready_bytes(ep.take_reply(7, answered, 0, &sink));

        ep.watch_replies(0x77, 7);
        let unanswered = ep
            .post(&caller, POSTER_SCHED, b"b", u64::MAX, NO_LIMIT, &sink)
            .expect("posted");
        assert_eq!(ep.await_by(7, unanswered, 0xA1), Ok(u64::MAX));
        assert!(
            tasks(&ep.abandon_await(7, unanswered, 0xA1)).is_empty(),
            "nothing is in to take"
        );
        let call = recv_one(&ep).expect("received");
        assert_eq!(replied(&ep, call.ticket, &sink), [POSTER_SCHED, 0x77]);
        assert!(ep.has_ready_reply_for(7, 0));
        let _ = ready_bytes(ep.take_reply(7, unanswered, 0, &sink));
    }

    /// An awaited call's deadline is its awaiter's to keep: a reaper is
    /// neither woken for it nor told of its passing.
    #[test]
    fn an_awaited_calls_deadline_is_not_a_reapers() {
        let sink = RecordingSink::new();
        let ep = open_endpoint(&sink);
        let caller = task_with(7, &[]);
        ep.post(&caller, POSTER_SCHED, b"a", 300, NO_LIMIT, &sink)
            .expect("a");
        let awaited = ep
            .post(&caller, POSTER_SCHED, b"b", 150, NO_LIMIT, &sink)
            .expect("b");
        assert_eq!(ep.next_deadline_for(7), 150);
        assert_eq!(ep.await_by(7, awaited, 0xA1), Ok(150));
        assert_eq!(ep.next_deadline_for(7), 300, "the reaped call's alone");
        assert!(!ep.has_ready_reply_for(7, 200), "the awaited one passed");
        assert!(ep.has_ready_reply_for(7, 300), "the reaped one passed");
    }
}
