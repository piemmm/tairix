//! Kernel seat registry (`plans/DISPLAY.md` D2 — fold the input-focus
//! arbiter into a per-seat sink; `plans/PI.md` P11 — input follows the
//! surface owner).
//!
//! A **seat** is one physical display plus the keyboard and pointer attached
//! to it. This module hosts the kernel's seat: the [`tairix_seat::SeatState`]
//! owner/lease/routing state machine (the one definition shared with the
//! future user-space seat manager) under the registry's own lock, plus the
//! two input sinks that state machine routes between:
//!
//! * **Text foreground** (the default, an unowned seat): a key *press* is
//!   encoded to the console (tty) bytes a terminal sends — through the one
//!   shared [`tairix_keymap::encode_key_input`] map, never a second copy —
//!   and enqueued on the seat's text sink, where a login/shell `stream_read`
//!   drains it.
//! * **Desktop foreground** (a held seat): the whole record is routed to the
//!   seat's keyboard channel, where the seat owner (the window manager)
//!   drains it with `keyboard_read`. Pointer events take the same shape
//!   through the seat's pointer channel (`pointer_inject` → `pointer_read`),
//!   and touch frames through its touch channel (`touch_inject` →
//!   `touch_read`); while the seat is unowned both are consumed and
//!   discarded, because the text console has no pointer consumer.
//!
//! Ownership is a kernel fact, not a capability side effect: a seat is
//! *given* to one party by the seat administrator ([`SeatRegistry::give`]) and
//! to nobody until then, `display_acquire` refuses every other caller
//! (`PermissionDenied`) and records the kernel-attested one as the seat owner
//! ([`SeatOwner`]), a second task's acquire is refused (`SeatBusy`) rather than
//! displacing the holder, `display_release` and the desktop keyboard drain are
//! owner-checked (`SeatNotOwner`), and every refusal is a typed error, never a
//! silent flip.
//! The keyboard follows the surface owner automatically — the desktop
//! analogue of "input follows the foreground tty". Routing is
//! kernel-arbitrated and capability-gated (the syscalls carry
//! `CAP_INPUT_INJECT` / `CAP_DISPLAY` / `CAP_INPUT_READ` *before* the owner
//! check); an unattached channel denies rather than leaking to a device.

use core::mem::MaybeUninit;
use core::ops::Deref;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use alloc::sync::Arc;
use alloc::vec::Vec;

use tairix_abi::driver::display::SeatGate;
use tairix_abi::input::{ClickDebounce, KeyEdge, KeyInput, PointerInput, TimedPointer};
use tairix_abi::seat::{DisplayLease, ReleaseSurface, SeatLease, SEAT_PRIMARY};
use tairix_abi::sysinfo::{SeatRecord, SEAT_FLAG_OWNED};
use tairix_abi::time::NANOS_PER_MILLI;
use tairix_abi::touch::TouchFrame;
use tairix_abi::ProcId;
use tairix_abi::{DriverError, Errno};
use tairix_fbcon::Surface;
use tairix_inline::{BitSet256, SecretRing};
use tairix_input::KeyboardState;
use tairix_keymap::{encode_key_input, key_record, MAX_KEY_BYTES};
use tairix_log::Field;
use tairix_seat::{
    Claimant, ConsoleIndex, Grantee, Lease, Route, SeatError, SeatInstance, SeatOwner, SeatState,
};
use tairix_sync::SpinLock;
use tairix_sysconfig::DEFAULT_CLICK_DEBOUNCE_MS;
use zeroize::Zeroize;

use crate::console::{ConsoleDevice, ConsoleInput, NULL_CONSOLE_INPUT};

/// Capacity, in [`KeyInput`] records, of the desktop keyboard channel's ring.
///
/// A **fixed bound**, not a scaling capacity: the channel is the desktop
/// analogue of a console's type-ahead FIFO, so a wedged or absent window
/// manager can never make a keyboard driver grow kernel memory. A full channel
/// refuses new presses rather than displacing old records, and it always has
/// room for the release of every press it queued, so a key the desktop saw go
/// down is always seen to come up.
pub const KEYBOARD_CHANNEL_CAPACITY: usize = 64;

/// Capacity, in [`TimedPointer`] records, of the desktop pointer channel's
/// ring.
///
/// The same **fixed bound** rationale as [`KEYBOARD_CHANNEL_CAPACITY`], sized
/// larger because a drag produces a motion record per hardware report,
/// hundreds per second. A full channel folds new motion and scrolling into the
/// newest record when it is of the same kind, so displacement is never lost
/// while intermediate samples are, and keeps a slot for every owed button
/// release, as the keyboard channel does.
pub const POINTER_CHANNEL_CAPACITY: usize = 256;

/// Capacity, in [`TouchFrame`]s, of the desktop touch channel's ring.
///
/// The same **fixed bound** rationale again: half a second of a touchpad
/// scanning at its usual 125 Hz, so a desktop busy for a frame or two loses
/// nothing, and overflow drops the oldest frame. The recogniser reads each
/// frame as the whole set of contacts down, so a dropped frame costs motion,
/// never a stuck contact.
pub const TOUCH_CHANNEL_CAPACITY: usize = 64;

/// A ring of fixed-width records that blanks every slot it vacates.
///
/// A key event can carry a typed character — a password keystroke transits
/// the keyboard channel between the driver and the desktop — so the ring
/// retains no copy once the consumer has taken it, and an undrained record is
/// gone before a destroyed seat's memory is freed.
type Ring<const REC: usize, const CAP: usize> = SecretRing<[u8; REC], CAP>;

/// One desktop channel's queue as the drain sees it: its records in order.
trait Records {
    /// The oldest record.
    fn oldest(&self) -> Option<&[u8]>;
    /// Take the oldest record, blanking its slot.
    fn take_oldest(&mut self);
    /// Whether no record is queued.
    fn is_drained(&self) -> bool;
    /// Discard every record and all the queue keeps about them, blanking the
    /// whole store.
    fn wipe(&mut self);
}

impl<const REC: usize, const CAP: usize> Records for Ring<REC, CAP> {
    fn oldest(&self) -> Option<&[u8]> {
        self.front().map(<[u8; REC]>::as_slice)
    }

    fn take_oldest(&mut self) {
        self.discard_front(1);
    }

    fn is_drained(&self) -> bool {
        self.is_empty()
    }

    fn wipe(&mut self) {
        self.purge();
    }
}

/// A queue of key or button edges, with the other records of its kind, that
/// never loses the release of a press it queued.
///
/// A slot is held for the release of every press queued, so the ring's
/// records and those releases together never exceed its capacity: a press
/// that would leave no room for its own release is refused, and so is the
/// release of any press the queue did not take. The keys or buttons are named
/// by their wire codes.
struct EdgeQueue<const REC: usize, const CAP: usize> {
    ring: Ring<REC, CAP>,
    /// The keys or buttons whose press was queued and whose release has not
    /// been.
    owed: BitSet256,
}

impl<const REC: usize, const CAP: usize> EdgeQueue<REC, CAP> {
    const fn new() -> Self {
        Self {
            ring: SecretRing::new([0u8; REC]),
            owed: BitSet256::EMPTY,
        }
    }

    /// Whether `records` more fit beside a slot for every owed release.
    fn has_room(&self, records: usize) -> bool {
        self.ring.len() + self.owed.len() as usize + records <= CAP
    }

    /// Queue `record`, the press (`pressed`) or release of `id`. A press of
    /// one already down tells the reader nothing and is dropped too.
    fn push_edge(&mut self, id: u16, pressed: bool, record: &[u8; REC]) {
        if pressed {
            if self.owed.contains(id) || !self.has_room(2) {
                return;
            }
            self.owed.insert(id);
        } else {
            if !self.owed.contains(id) {
                return;
            }
            self.owed.remove(id);
        }
        // The held slot guarantees room; were the invariant ever broken, the
        // record is dropped rather than displacing another.
        let _ = self.ring.try_push_back(*record);
    }

    /// Queue `record`, no edge, if it fits beside the owed releases; else hand
    /// the newest record to `fold`, which absorbs it or drops it.
    fn push_or_fold(&mut self, record: &[u8; REC], fold: impl FnOnce(&mut [u8; REC])) {
        if self.has_room(1) {
            let _ = self.ring.try_push_back(*record);
        } else if let Some(newest) = self.ring.back_mut() {
            fold(newest);
        }
    }
}

impl<const REC: usize, const CAP: usize> Records for EdgeQueue<REC, CAP> {
    fn oldest(&self) -> Option<&[u8]> {
        self.ring.oldest()
    }

    fn take_oldest(&mut self) {
        self.ring.take_oldest();
    }

    fn is_drained(&self) -> bool {
        self.ring.is_drained()
    }

    fn wipe(&mut self) {
        self.ring.wipe();
        self.owed = BitSet256::EMPTY;
    }
}

/// The desktop keyboard channel's queue: [`KeyInput`] records, drained by
/// `keyboard_read`.
type KeyQueue = EdgeQueue<{ InputKind::Key.wire_len() }, KEYBOARD_CHANNEL_CAPACITY>;

/// The desktop pointer channel's queue: [`TimedPointer`] records, drained by
/// `pointer_read`.
type PointerQueue = EdgeQueue<{ InputKind::Pointer.wire_len() }, POINTER_CHANNEL_CAPACITY>;

/// The desktop touch channel's queue: [`TouchFrame`]s, drained by
/// `touch_read`.
type TouchQueue = Ring<{ InputKind::Touch.wire_len() }, TOUCH_CHANNEL_CAPACITY>;

impl KeyQueue {
    fn push(&mut self, record: &KeyInput, bytes: &[u8; KeyInput::WIRE_LEN]) {
        self.push_edge(record.physical().usage(), record.is_press(), bytes);
    }
}

impl PointerQueue {
    fn push(&mut self, record: TimedPointer) {
        let bytes = record.to_le_bytes();
        match record.input {
            PointerInput::Pressed(button) => self.push_edge(button.code(), true, &bytes),
            PointerInput::Released(button) => self.push_edge(button.code(), false, &bytes),
            PointerInput::MovedBy { .. } | PointerInput::Scrolled { .. } => {
                self.push_or_fold(&bytes, |newest| fold_pointer(newest, record));
            }
        }
    }
}

/// Fold `record`, motion or scrolling, into the encoded `newest` when that is
/// of the same kind — their displacements add and the fold is stamped with
/// the later time — and drop it otherwise.
fn fold_pointer(newest: &mut [u8; TimedPointer::WIRE_LEN], record: TimedPointer) {
    let Ok(prior) = TimedPointer::from_bytes(newest) else {
        return;
    };
    let input = match (prior.input, record.input) {
        (PointerInput::MovedBy { dx, dy }, PointerInput::MovedBy { dx: x, dy: y }) => {
            PointerInput::MovedBy {
                dx: dx.saturating_add(x),
                dy: dy.saturating_add(y),
            }
        }
        (PointerInput::Scrolled { dx, dy }, PointerInput::Scrolled { dx: x, dy: y }) => {
            PointerInput::Scrolled {
                dx: dx.saturating_add(x),
                dy: dy.saturating_add(y),
            }
        }
        _ => return,
    };
    *newest = TimedPointer {
        input,
        at_ns: record.at_ns,
    }
    .to_le_bytes();
}

/// A desktop input channel: its queue behind its own lock, which the
/// injector and the drain take, nothing else.
struct InputChannel<Q> {
    queue: SpinLock<Q>,
}

impl<Q> InputChannel<Q> {
    const fn new(queue: Q) -> Self {
        Self {
            queue: SpinLock::new(queue),
        }
    }
}

/// A desktop input channel with its record width erased, so one drain, one
/// put-back and one purge serve every [`InputKind`].
trait InputQueue {
    /// Hand the oldest record to `deliver` and take it, its slot zeroed, only
    /// if `deliver` answers that it reached its reader, answering whether a
    /// record was there: a record its reader's buffer refuses stays first.
    fn deliver_one(&self, deliver: &mut dyn FnMut(&[u8]) -> bool) -> bool;

    /// Whether the channel holds an undrained record (the `SeatInput`
    /// wait-set readiness probe; nothing is consumed).
    fn pending(&self) -> bool;

    /// Discard every queued record, zeroing the whole backing store.
    ///
    /// Run at both ends of a lease. At the **end**, because an undrained
    /// record may hold a typed character — a passphrase keystroke transits
    /// this ring — and memory that held a credential is zeroed once it is no
    /// longer the holder's (zero-on-free). At the **acquire**, because an
    /// incoming owner must never be able to read a record it did not
    /// produce, whatever path ended the previous lease.
    fn purge(&self);
}

impl<Q: Records> InputQueue for InputChannel<Q> {
    fn deliver_one(&self, deliver: &mut dyn FnMut(&[u8]) -> bool) -> bool {
        let mut queue = self.queue.lock();
        let Some(record) = queue.oldest() else {
            return false;
        };
        if deliver(record) {
            queue.take_oldest();
        }
        true
    }

    fn pending(&self) -> bool {
        !self.queue.lock().is_drained()
    }

    fn purge(&self) {
        self.queue.lock().wipe();
    }
}

/// Map a typed seat refusal onto its stable ABI error code.
///
/// The one place [`SeatError`] meets [`Errno`], so the syscall handlers and
/// the owner-gated drain can never diverge. `SeatUnowned` (a `seat_revoke`
/// of a seat nobody holds) maps to the same "you do not hold it" refusal a
/// non-owner sees: there is no lease to revoke, and the mapping is total so
/// no call site can hit an unmapped variant.
#[must_use]
pub fn seat_errno(err: SeatError) -> Errno {
    match err {
        SeatError::NotGiven => Errno::PermissionDenied,
        SeatError::SeatBusy => Errno::SeatBusy,
        SeatError::AlreadyOwner => Errno::AlreadyExists,
        SeatError::NotOwner | SeatError::SeatUnowned => Errno::SeatNotOwner,
        SeatError::SeatRevoked => Errno::SeatRevoked,
    }
}

/// One seat's kernel-side backing: the shared [`SeatState`] owner/lease
/// state machine under its own lock, the seat's text sink, and its desktop
/// keyboard, pointer and touch channels.
///
/// Each seat's state and channel are independent — one seat's input, owner,
/// and revocations never touch another's — and each slot carries its own
/// lock so operating one seat never serialises the others.
struct SeatSlot {
    /// The seat's owner/lease/routing state machine — the one shared
    /// definition (`lib/seat`), never re-derived here.
    state: SpinLock<SeatState>,
    /// The text console's injectable input queue — the seat's text sink.
    /// A seat with no attached text console (a hotplugged display) uses
    /// [`NULL_CONSOLE_INPUT`], which fails closed.
    text_sink: &'static (dyn ConsoleInput + 'static),
    /// Every keyboard on the seat as their edges have left it: the keys down,
    /// the modifiers and the locks they share. Held while an edge is read and
    /// delivered, so two keyboards' records reach a sink in the order read.
    keyboard: SpinLock<KeyboardState>,
    /// The desktop keyboard channel — the seat's desktop keyboard sink.
    keys: InputChannel<KeyQueue>,
    /// The desktop pointer channel — the seat's desktop pointer sink.
    pointer: InputChannel<PointerQueue>,
    /// The desktop touch channel — the seat's desktop touch sink.
    touch: InputChannel<TouchQueue>,
    /// The seat's pointer-button chatter filter. The seat is the one funnel
    /// every pointer injector passes through, so the window is applied here
    /// rather than in each driver — and a driver holds no configuration
    /// authority to read the operator's window with.
    debounce: SpinLock<DeviceDebounce>,
    /// The seat is unowned and held cleared for a handover, written under
    /// `state`'s lock with every transition and read under it.
    handover: AtomicBool,
}

impl SeatSlot {
    const fn new(text_sink: &'static (dyn ConsoleInput + 'static)) -> Self {
        Self {
            state: SpinLock::new(SeatState::new(ConsoleIndex(0))),
            text_sink,
            keyboard: SpinLock::new(KeyboardState::new()),
            keys: InputChannel::new(KeyQueue::new()),
            pointer: InputChannel::new(PointerQueue::new()),
            touch: InputChannel::new(SecretRing::new([0u8; TouchFrame::WIRE_LEN])),
            debounce: SpinLock::new(DeviceDebounce::new()),
            handover: AtomicBool::new(false),
        }
    }

    /// A hotplugged seat's slot on the heap, or `None` when the heap refuses
    /// it. Assigned from a constant straight into the allocation: a slot holds
    /// kilobytes of input rings, too many to stage on a kernel stack.
    fn hotplug() -> Option<Arc<Self>> {
        let mut slot = Arc::try_new_uninit().ok()?;
        *Arc::get_mut(&mut slot)? = const { MaybeUninit::new(Self::new(&NULL_CONSOLE_INPUT)) };
        // SAFETY: the assignment above wrote the whole slot.
        Some(unsafe { slot.assume_init() })
    }

    /// The `kind` channel, its record width erased.
    fn queue(&self, kind: InputKind) -> &dyn InputQueue {
        match kind {
            InputKind::Key => &self.keys,
            InputKind::Pointer => &self.pointer,
            InputKind::Touch => &self.touch,
        }
    }

    /// Discard every desktop input channel's queued records, zeroing them.
    ///
    /// One call for every kind, so no lease transition can remember to purge
    /// the keystrokes and forget the pointer trail or the touches.
    fn purge_channels(&self) {
        for kind in InputKind::ALL {
            self.queue(kind).purge();
        }
    }

    /// Run `push` on `channel`'s queue while the seat is held, answering
    /// whether it was. The route is decided and the record delivered under
    /// one hold of the state: input routed to the outgoing owner must never
    /// land after the next owner acquired, the one way it could cross
    /// principals despite the purge.
    fn queue_if_held<Q>(&self, channel: &InputChannel<Q>, push: impl FnOnce(&mut Q)) -> bool {
        let state = self.state.lock();
        let held = matches!(state.route(), Route::Desktop(_));
        if held {
            push(&mut channel.queue.lock());
        }
        drop(state);
        if held {
            crate::waitq::seat_input_wake();
        }
        held
    }

    /// One wire-encodable snapshot of this seat, taken under its state lock
    /// so the owner, generation, and foreground are one consistent
    /// observation.
    fn record(&self, seat_id: u64) -> SeatRecord {
        let state = self.state.lock();
        let (owner_task, flags) = match state.owner() {
            Some(SeatOwner(task)) => (task, SEAT_FLAG_OWNED),
            None => (0, 0),
        };
        SeatRecord {
            seat_id,
            owner_task,
            generation: state.generation(),
            foreground_console: state.foreground_console().0,
            flags,
        }
    }

    /// The seat's lease as its notice carries it, the holder's login session
    /// named by `session_of`. Taken under the state lock, so the lease and its
    /// holder are one observation.
    fn lease(&self, session_of: &dyn Fn(SeatOwner) -> ProcId) -> DisplayLease {
        let state = self.state.lock();
        match state.owner() {
            Some(owner) => DisplayLease::held(state.generation(), session_of(owner)),
            None if self.handover.load(Ordering::Relaxed) => {
                DisplayLease::ended(state.generation(), ReleaseSurface::Handover)
            }
            None => DisplayLease::ended(state.generation(), ReleaseSurface::Text),
        }
    }
}

/// A seat slot's size: the least allocation a test refuses to refuse a seat,
/// and a stack too small to stage one on.
#[cfg(test)]
pub(crate) const HOTPLUG_SLOT_BYTES: usize = core::mem::size_of::<SeatSlot>();

/// One discovery-created seat: the display node it was minted for and its
/// shared backing. The `Arc` lets an operation resolve the slot under the
/// table lock and then run against the seat without holding that lock, so
/// a concurrent destroy is safe (the in-flight operation completes against
/// the still-alive slot; every later resolve fails closed `NotFound`).
struct HotplugSeat {
    seat_id: u64,
    node_id: u32,
    slot: Arc<SeatSlot>,
}

/// The discovery-created seats, and the room owed to reservations not yet
/// attached.
struct HotplugSeats {
    /// In creation order.
    seats: Vec<HotplugSeat>,
    /// Reservations outstanding; `seats` keeps spare capacity for each.
    reserved: usize,
}

/// A display seat reserved before its node is published
/// ([`SeatRegistry::reserve_display`]). Dropped unattached, it returns its
/// room and frees its slot.
#[must_use = "a reservation makes no seat until it is attached"]
pub struct SeatReservation<'r> {
    registry: &'r SeatRegistry,
    slot: Arc<SeatSlot>,
}

impl SeatReservation<'_> {
    /// The seat for the display-class node `node_id`, and its id: a new seat,
    /// unowned with no text console attached and its id minted from the
    /// never-reused counter, or the seat the node already has.
    #[must_use]
    pub fn attach(self, node_id: u32) -> u64 {
        let mut hotplug = self.registry.hotplug.lock();
        if let Some(existing) = hotplug.seats.iter().find(|seat| seat.node_id == node_id) {
            return existing.seat_id;
        }
        let seat_id = self.registry.next_seat_id.fetch_add(1, Ordering::Relaxed);
        // Within the room this reservation holds, so the push cannot allocate.
        hotplug.seats.push(HotplugSeat {
            seat_id,
            node_id,
            slot: Arc::clone(&self.slot),
        });
        seat_id
    }
}

impl Drop for SeatReservation<'_> {
    fn drop(&mut self) {
        // Each reservation counted itself once when it was made.
        self.registry.hotplug.lock().reserved -= 1;
    }
}

/// A resolved seat: either the inline boot seat or a shared hotplug slot.
enum SlotRef<'r> {
    Primary(&'r SeatSlot),
    Hotplug(Arc<SeatSlot>),
}

impl Deref for SlotRef<'_> {
    type Target = SeatSlot;

    fn deref(&self) -> &SeatSlot {
        match self {
            Self::Primary(slot) => slot,
            Self::Hotplug(slot) => slot,
        }
    }
}

/// The operator's pointer-button chatter window, in nanoseconds.
///
/// A process-global control on the same pattern as the cache switches: the
/// seat reads it on every button edge, so an operator's value takes effect on
/// the next click without a seat needing to be rebuilt. Zero disables the
/// filter.
pub static CLICK_DEBOUNCE: ClickDebounceControl = ClickDebounceControl::new();

/// The live pointer-button chatter window every seat consults.
pub struct ClickDebounceControl {
    window_ns: AtomicU64,
}

impl ClickDebounceControl {
    /// A control at the shipped default window.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            window_ns: AtomicU64::new(DEFAULT_CLICK_DEBOUNCE_MS as u64 * NANOS_PER_MILLI),
        }
    }

    /// The window in force, in nanoseconds.
    #[must_use]
    pub fn window_ns(&self) -> u64 {
        self.window_ns.load(Ordering::Relaxed)
    }

    /// Apply the operator's window in whole milliseconds; `0` disables the
    /// filter. Bounded by the configuration parser, so no clamp is needed here.
    pub fn set_ms(&self, ms: u16) {
        self.window_ns
            .store(u64::from(ms) * NANOS_PER_MILLI, Ordering::Relaxed);
    }
}

impl Default for ClickDebounceControl {
    fn default() -> Self {
        Self::new()
    }
}

/// The chatter history of the pointing device whose button edge reached a
/// seat last, kept under the process that injected it.
///
/// Chatter is one switch's: a button edge from another injector starts the
/// history afresh, so one device's release never judges another's press.
struct DeviceDebounce {
    injector: Option<u64>,
    history: ClickDebounce,
}

impl DeviceDebounce {
    const fn new() -> Self {
        Self {
            injector: None,
            history: ClickDebounce::new(),
        }
    }

    /// Whether `injector`'s button edge `record`, which its device reported at
    /// `at_ns` if its driver knows when, is delivered under a window of
    /// `window_ns`.
    fn admits(
        &mut self,
        injector: u64,
        record: PointerInput,
        at_ns: Option<u64>,
        window_ns: u64,
    ) -> bool {
        if self.injector != Some(injector) {
            self.injector = Some(injector);
            self.history = ClickDebounce::new();
        }
        self.history.admits(record, at_ns, window_ns)
    }
}

/// The kernel seat registry: every seat on the machine, each with its own
/// owner, lease, foreground console, and input routing (`plans/DISPLAY.md`
/// D6).
///
/// Seat [`SEAT_PRIMARY`] (id 0) is the **boot seat**: it always exists —
/// even on a headless build, where it is a text-only seat — and its text
/// sink is the console that owns the directly attached keyboard (a platform
/// with no injectable text console points it at [`NULL_CONSOLE_INPUT`],
/// which fails closed). Every further seat is minted by hardware discovery:
/// a display-class node published into the live hardware tree creates one
/// ([`Self::reserve_display`], driven by the `hw_emit_node` handler) and the
/// node's removal destroys it again ([`Self::detach_display`], driven by
/// `hw_remove_node`) — hotplug needs no reboot. Seat ids are minted
/// monotonically and **never reused**, so a stale lease or record can never
/// alias a later seat.
pub struct SeatRegistry {
    /// The boot seat (id [`SEAT_PRIMARY`]), inline so the registry is
    /// `const`-constructible for the boot path's `'static`.
    primary: SeatSlot,
    /// The installed system consoles, so a lease transition can hand the
    /// boot seat's display surface between its text console and the
    /// graphical session that holds it.
    ///
    /// Defaults to [`crate::console::NO_CONSOLES`]: a build with no console
    /// wiring (and every host test that constructs a bare registry) simply
    /// has no surface to hand over.
    consoles: &'static [ConsoleDevice],
    /// The discovery-created seats, and the room their reservations hold.
    hotplug: SpinLock<HotplugSeats>,
    /// The next seat id to mint; starts past [`SEAT_PRIMARY`] and only
    /// ever increases.
    next_seat_id: AtomicU64,
    /// One-shot latches, one per input kind: `false` until the first key
    /// edge (respectively pointer record, touch frame) is delivered to any
    /// seat, then `true` forever. They let the `key_inject` /
    /// `pointer_inject` / `touch_inject` syscall handlers emit one audit
    /// witness per input kind the first
    /// time a (typically autoloaded) driver of that kind delivers input —
    /// proof each input path is live and attributable per kind — without
    /// logging one record per event, which would leak typed secrets and
    /// their timing (no input-content/timing noise — secret hygiene).
    first_key_delivery: AtomicBool,
    first_pointer_delivery: AtomicBool,
    first_touch_delivery: AtomicBool,
}

/// The kind of a desktop input record: the seat channel that carries it and
/// the first-delivery witness ([`SeatRegistry::note_first_delivery`]) its
/// class of driver fires.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum InputKind {
    /// A keyboard key edge (`key_inject` → `keyboard_read`).
    Key,
    /// A pointer motion or button record (`pointer_inject` →
    /// `pointer_read`).
    Pointer,
    /// A touch frame (`touch_inject` → `touch_read`).
    Touch,
}

impl InputKind {
    /// Every kind, so what holds for all of a seat's channels is said once.
    pub const ALL: [Self; 3] = [Self::Key, Self::Pointer, Self::Touch];

    /// The widest record of any kind: a staging buffer this long holds each.
    pub const WIDEST: usize = {
        let mut widest = 0;
        let mut at = 0;
        while at < Self::ALL.len() {
            if Self::ALL[at].wire_len() > widest {
                widest = Self::ALL[at].wire_len();
            }
            at += 1;
        }
        widest
    };

    /// The stable `kind` field value the audit witness carries.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Key => "key",
            Self::Pointer => "pointer",
            Self::Touch => "touch",
        }
    }

    /// The length of one record of this kind, on its channel and in the
    /// reader's buffer.
    #[must_use]
    pub const fn wire_len(self) -> usize {
        match self {
            Self::Key => KeyInput::WIRE_LEN,
            Self::Pointer => TimedPointer::WIRE_LEN,
            Self::Touch => TouchFrame::WIRE_LEN,
        }
    }
}

impl SeatRegistry {
    /// Build a registry whose boot seat's text sink is `text_sink` and
    /// whose seats all start unowned (a freshly booted system is a text
    /// login until a desktop acquires a seat). Discovery-created seats are
    /// added later through [`Self::reserve_display`].
    ///
    /// `const` so the boot path can place it in a `'static`.
    #[must_use]
    pub const fn new(text_sink: &'static (dyn ConsoleInput + 'static)) -> Self {
        Self {
            primary: SeatSlot::new(text_sink),
            consoles: &crate::console::NO_CONSOLES,
            hotplug: SpinLock::new(HotplugSeats {
                seats: Vec::new(),
                reserved: 0,
            }),
            next_seat_id: AtomicU64::new(SEAT_PRIMARY + 1),
            first_key_delivery: AtomicBool::new(false),
            first_pointer_delivery: AtomicBool::new(false),
            first_touch_delivery: AtomicBool::new(false),
        }
    }

    /// Install the system console list whose display surface the boot seat's
    /// lease hands over.
    ///
    /// `const` so the boot path can chain it in the registry's `'static`
    /// initialiser, and the boot path passes the *same* list it installs on
    /// the syscall handlers, so the seat's `ConsoleIndex` and a descriptor's
    /// console index mean the same thing.
    #[must_use]
    pub const fn with_consoles(mut self, consoles: &'static [ConsoleDevice]) -> Self {
        self.consoles = consoles;
        self
    }

    /// Hand the boot seat's display surface to whoever its lease says holds
    /// it: the foreground text console while the seat is unowned, the
    /// graphical owner while it is held.
    ///
    /// `unowned` is what that foreground console does when the seat has no
    /// owner. Every path but one passes [`Surface::Shown`] — take the screen
    /// back and repaint the retained text. A release that handed the seat to
    /// another graphical presenter passes [`Surface::Blank`] instead, so the
    /// gap before that presenter's first frame shows neither the outgoing
    /// session's pixels nor a replay of a text screen nobody is returning to.
    /// `slot` records which of the two an unowned seat is in, because its
    /// lease reports it.
    ///
    /// The kernel's framebuffer text console paints the surface the
    /// architecture port brought up at boot, which is the **boot seat's**; a
    /// discovery-created seat's display carries no kernel text console, so a
    /// desktop that takes a second head leaves the boot console painting its
    /// own screen. A non-boot seat therefore hands nothing over, and
    /// `seat_id` is checked rather than assumed.
    ///
    /// `state` is the caller's **live guard** on the boot seat, so the
    /// decision and its application are one critical section: two CPUs
    /// transitioning the same seat cannot interleave and leave the surface
    /// with the loser's answer. The console's own render lock is a leaf
    /// (nothing it guards takes another lock), so the nesting cannot
    /// deadlock.
    fn apply_boot_surface(
        &self,
        slot: &SeatSlot,
        seat_id: u64,
        state: &SeatState,
        unowned: Surface,
    ) {
        let handing_over = state.owner().is_none() && unowned == Surface::Blank;
        slot.handover.store(handing_over, Ordering::Relaxed);
        // Before the surface is cleared, so that no line lands between the two.
        self.tell_awaited(seat_id, state);
        if seat_id != SEAT_PRIMARY {
            return;
        }
        let route = state.route();
        for (index, device) in self.consoles.iter().enumerate() {
            let surface = match route {
                Route::Text(console) if console.0 as usize == index => unowned,
                _ => Surface::Hidden,
            };
            device.set_surface(surface);
        }
    }

    /// Tell the consoles whether the unowned boot seat's next presenter is on its
    /// way, which decides whether a cleared screen waits for it.
    ///
    /// A seat that is held says nothing: its screen is not theirs to wait for.
    fn tell_awaited(&self, seat_id: u64, state: &SeatState) {
        if seat_id != SEAT_PRIMARY || state.owner().is_some() {
            return;
        }
        for device in self.consoles {
            device.await_presenter(state.is_awaited());
        }
    }

    /// Have `change` say whom seat `seat_id` is given to, and tell the consoles
    /// where that moves whether anybody is on their way to it. A gift that moves
    /// nothing waits on no console.
    fn regive(&self, slot: &SeatSlot, seat_id: u64, change: impl FnOnce(&mut SeatState)) {
        let mut state = slot.state.lock();
        let awaited = state.is_awaited();
        change(&mut state);
        if state.is_awaited() != awaited {
            self.tell_awaited(seat_id, &state);
        }
    }

    /// The boot seat's text console took its cleared screen back, which ends the
    /// hand-over the screen was cleared for: whoever was waiting it out — a
    /// display driver showing nothing, a service asking whose room it is — learns
    /// that the screen is the text console's.
    ///
    /// Takes no lock, so a console says so from inside its own, whether a
    /// program's write moved it or this registry did.
    pub fn text_took_screen(&self) {
        if self.primary.handover.swap(false, Ordering::AcqRel) {
            announce_lease(SEAT_PRIMARY);
        }
    }

    /// Resolve `seat_id` to its live slot.
    ///
    /// # Errors
    ///
    /// - [`Errno::NotFound`] — no live seat has that id (it never existed,
    ///   or its display node was hot-removed); fail closed, never guess.
    fn resolve(&self, seat_id: u64) -> Result<SlotRef<'_>, Errno> {
        if seat_id == SEAT_PRIMARY {
            return Ok(SlotRef::Primary(&self.primary));
        }
        self.hotplug
            .lock()
            .seats
            .iter()
            .find(|seat| seat.seat_id == seat_id)
            .map(|seat| SlotRef::Hotplug(Arc::clone(&seat.slot)))
            .ok_or(Errno::NotFound)
    }

    /// Whether a live seat has the id `seat_id`.
    #[must_use]
    pub fn is_live(&self, seat_id: u64) -> bool {
        self.resolve(seat_id).is_ok()
    }

    /// Give seat `seat_id`, as `giver`, to `grantee` in place of whomever it was
    /// given to, or to nobody: the one party [`Self::acquire`] admits from here
    /// on.
    ///
    /// A lease already held stands until it ends, so an administrator hands the
    /// screen on without cutting short whoever is leaving it, and takes it from
    /// one that will not leave with [`Self::revoke`]. A screen cleared for the
    /// next presenter waits, whatever programs write meanwhile, while the seat
    /// is given to one process and, once that has ended, until its giver says
    /// who is next.
    ///
    /// # Errors
    ///
    /// - [`Errno::NotFound`] — no live seat has that id.
    pub fn give(
        &self,
        seat_id: u64,
        giver: SeatInstance,
        grantee: Option<Grantee>,
    ) -> Result<(), Errno> {
        let slot = self.resolve(seat_id)?;
        self.regive(&slot, seat_id, |state| state.give(giver, grantee));
        Ok(())
    }

    /// The process that ran as `instance` has ended and holds no record any
    /// more, so nothing can be given to it: whatever seat it was given is nobody's
    /// to take, and what it gave waits on it no longer.
    pub fn process_ended(&self, instance: SeatInstance) {
        let ended = |state: &mut SeatState| state.process_ended(instance);
        self.regive(&self.primary, SEAT_PRIMARY, ended);
        for seat in &self.hotplug.lock().seats {
            self.regive(&seat.slot, seat.seat_id, ended);
        }
    }

    /// Grant seat `seat_id` to the kernel-attested `claimant`
    /// (`display_acquire`), returning the minted [`Lease`]: subsequently
    /// injected key edges route to that seat's keyboard channel, and the
    /// lease's generation is the handle the present path is later checked
    /// against ([`Self::present_gate`]).
    ///
    /// # Errors
    ///
    /// - [`Errno::NotFound`] — no live seat has that id.
    /// - [`Errno::PermissionDenied`] — the seat is not given to `claimant`.
    /// - [`Errno::SeatBusy`] — another task holds the seat; ownership
    ///   is never displaced.
    /// - [`Errno::AlreadyExists`] — `claimant` already holds it; a double
    ///   acquire is a caller bug, surfaced rather than silently succeeding.
    pub fn acquire(&self, seat_id: u64, claimant: Claimant) -> Result<Lease, Errno> {
        let slot = self.resolve(seat_id)?;
        let mut state = slot.state.lock();
        let lease = state.acquire(claimant).map_err(seat_errno)?;
        // Under the same guard as the grant: the incoming owner can never
        // read a record it did not produce, and the text console gives the
        // display surface up before the new owner presents its first frame.
        slot.purge_channels();
        self.apply_boot_surface(&slot, seat_id, &state, Surface::Shown);
        drop(state);
        announce_lease(seat_id);
        Ok(lease)
    }

    /// Release seat `seat_id` held by `owner` (`display_release`),
    /// returning its input to the text foreground.
    ///
    /// `next` is the outgoing owner's statement of what its screen becomes:
    /// the text console takes it back ([`ReleaseSurface::Text`]), or it is
    /// held cleared for the graphical presenter taking over
    /// ([`ReleaseSurface::Handover`]). Only a clean, owner-initiated release
    /// may ask for the latter — a revocation or a dead owner's reclaim
    /// always restores the text console, so a presenter that is evicted or dies
    /// leaves no dark screen.
    ///
    /// # Errors
    ///
    /// - [`Errno::NotFound`] — no live seat has that id.
    /// - [`Errno::SeatNotOwner`] — `owner` does not hold the seat; a
    ///   release is owner-checked, never a global "flip it back" switch.
    /// - [`Errno::SeatRevoked`] — `owner`'s lease was revoked; the
    ///   refusal acknowledges the pending revocation.
    pub fn release(
        &self,
        seat_id: u64,
        owner: SeatOwner,
        next: ReleaseSurface,
    ) -> Result<(), Errno> {
        let slot = self.resolve(seat_id)?;
        let released = {
            let mut state = slot.state.lock();
            let outcome = state.release(owner);
            // A `SeatRevoked` release *did* end the lease (it acknowledges a
            // pending eviction and returns the seat to unowned), so the
            // surface and the channels follow it exactly as a plain release;
            // only a `NotOwner` refusal changed nothing.
            if !matches!(outcome, Err(SeatError::NotOwner)) {
                slot.purge_channels();
                // An evicted presenter acknowledging its revocation hands
                // nothing over: the eviction gave the screen to the text
                // console, and a wedged presenter must not take it back dark.
                let unowned = match (next, &outcome) {
                    (ReleaseSurface::Handover, Ok(())) => Surface::Blank,
                    _ => Surface::Shown,
                };
                self.apply_boot_surface(&slot, seat_id, &state, unowned);
            }
            outcome.map_err(seat_errno)
        };
        if released.is_ok() {
            // A lease ending is a `SeatInput` readiness edge: wake any
            // parked observer so losing the seat is observable rather than
            // an eternal park.
            crate::waitq::seat_input_wake();
            announce_lease(seat_id);
        }
        released
    }

    /// Read one key edge on seat `seat_id` and route the record it makes to
    /// the seat's foreground sink, returning the bytes consumed from the edge
    /// ([`KeyEdge::WIRE_LEN`]).
    ///
    /// Every keyboard on the seat is read through its one [`KeyboardState`],
    /// so they share their modifiers and locks; a press of a key already down
    /// and a release of one not down are no edge and are consumed unread. A
    /// **held** seat queues the record on its keyboard channel. An **unowned**
    /// seat types a *press* into its text sink; a release, a modifier or a
    /// key with no terminal encoding types nothing. A short push to the
    /// bounded sink is best-effort, but a sink that accepts *no* injected
    /// input (a console with no keyboard, or a hotplugged display seat with no
    /// text console) fails closed and the error is surfaced to the driver.
    ///
    /// # Errors
    ///
    /// - [`Errno::NotFound`] — no live seat has that id.
    /// - The text sink's [`Errno`] (for example [`Errno::NotImplemented`]
    ///   for a console with no injectable input queue) when a press would
    ///   be typed there but the sink refuses it.
    pub fn inject(&self, seat_id: u64, edge: KeyEdge) -> Result<usize, Errno> {
        let slot = self.resolve(seat_id)?;
        let mut keyboard = slot.keyboard.lock();
        let Some(record) = key_record(&mut keyboard, edge.key, edge.pressed) else {
            return Ok(KeyEdge::WIRE_LEN);
        };
        // A key record can carry a typed character, so each staged copy of it
        // is wiped once delivered.
        let mut bytes = record.to_le_bytes();
        let queued = slot.queue_if_held(&slot.keys, |queue| queue.push(&record, &bytes));
        bytes.zeroize();
        if queued {
            return Ok(KeyEdge::WIRE_LEN);
        }
        let mut typed = [0u8; MAX_KEY_BYTES];
        // The shared map cannot overrun a `MAX_KEY_BYTES` buffer, so its
        // refusal is a map bug, surfaced rather than hidden.
        let pushed = match encode_key_input(&record, &mut typed) {
            Ok(0) => Ok(()),
            Ok(n) => typed
                .get(..n)
                .ok_or(Errno::BufferTooSmall)
                .and_then(|sequence| slot.text_sink.push(sequence))
                .map(drop),
            Err(_) => Err(Errno::BufferTooSmall),
        };
        typed.zeroize();
        pushed.map(|()| KeyEdge::WIRE_LEN)
    }

    /// Route one decoded pointer event, which the process `injector`'s device
    /// reported at monotonic `at_ns` if its driver knows when, to seat
    /// `seat_id`'s current foreground sink under a chatter window of
    /// `window_ns`, returning the number of bytes consumed from the record
    /// ([`PointerInput::WIRE_LEN`]). The record is queued timed by `at_ns`,
    /// or by `now_ns`, its arrival, where the driver stated none.
    ///
    /// A **held** seat routes the whole record to its pointer channel. An
    /// **unowned** seat consumes and discards the record: the text console
    /// has no pointer consumer, and dropping at the arbiter keeps the
    /// routing policy out of the device driver exactly as for key edges —
    /// the driver never learns (and never needs to learn) who holds the
    /// seat.
    ///
    /// # Errors
    ///
    /// - [`Errno::NotFound`] — no live seat has that id.
    pub fn inject_pointer(
        &self,
        seat_id: u64,
        record: PointerInput,
        injector: u64,
        at_ns: Option<u64>,
        window_ns: u64,
        now_ns: u64,
    ) -> Result<usize, Errno> {
        let slot = self.resolve(seat_id)?;
        // Chatter is filtered before the lease is consulted, so the filter's
        // per-button history stays continuous across a lease change: a press
        // dropped as chatter must still suppress the release that closes it,
        // whoever holds the seat by then. Motion never chatters, so it takes
        // no part in the filter.
        let edge = matches!(record, PointerInput::Pressed(_) | PointerInput::Released(_));
        if edge
            && !slot
                .debounce
                .lock()
                .admits(injector, record, at_ns, window_ns)
        {
            return Ok(PointerInput::WIRE_LEN);
        }
        let timed = TimedPointer {
            input: record,
            at_ns: at_ns.unwrap_or(now_ns),
        };
        slot.queue_if_held(&slot.pointer, |queue| queue.push(timed));
        Ok(PointerInput::WIRE_LEN)
    }

    /// Route one touch frame, already stamped with its injector and arrival,
    /// to seat `seat_id`'s current foreground sink, returning the bytes
    /// consumed ([`TouchFrame::WIRE_LEN`]).
    ///
    /// A **held** seat queues the frame on its touch channel; an **unowned**
    /// seat consumes and discards it, as it does a pointer record.
    ///
    /// # Errors
    ///
    /// - [`Errno::NotFound`] — no live seat has that id.
    pub fn inject_touch(&self, seat_id: u64, frame: &TouchFrame) -> Result<usize, Errno> {
        let slot = self.resolve(seat_id)?;
        // Contacts can spell what was typed on an on-screen keyboard.
        let mut bytes = frame.to_le_bytes();
        slot.queue_if_held(&slot.touch, |queue| {
            // A frame is the whole set of contacts down, so the newest
            // supersedes the oldest.
            if queue.is_full() {
                queue.discard_front(1);
            }
            let _ = queue.try_push_back(bytes);
        });
        bytes.zeroize();
        Ok(TouchFrame::WIRE_LEN)
    }

    /// Record that an input record of `kind` has been delivered to the
    /// seat and report whether this was the **first** delivery of that
    /// kind since boot.
    ///
    /// Returns `true` exactly once per input kind over the registry's
    /// lifetime — on the kind's first call — and `false` on every later
    /// call, through a one-shot compare-and-set on that kind's latch. The
    /// `key_inject` / `pointer_inject` handlers call this after a
    /// successful [`Self::inject`] / [`Self::inject_pointer`] and emit one
    /// audit witness ([`crate::audit::AuditEvent::InputDelivered`], with a
    /// `kind` field) per `true`, so the log records that an (autoloaded)
    /// driver of each input class is live — at most one record per kind over
    /// the kernel's lifetime, never one per event (no input-content/timing
    /// noise — secret hygiene). It carries no event content; only the fact
    /// of the kind's first delivery.
    #[must_use]
    pub fn note_first_delivery(&self, kind: InputKind) -> bool {
        let latch = match kind {
            InputKind::Key => &self.first_key_delivery,
            InputKind::Pointer => &self.first_pointer_delivery,
            InputKind::Touch => &self.first_touch_delivery,
        };
        latch
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Hand the oldest `kind` record on seat `seat_id`'s channel to `deliver`
    /// for the kernel-attested `owner`, taking it only once `deliver` answers
    /// that it reached its reader, and answering whether a record was there
    /// (`keyboard_read`, `pointer_read`, `touch_read`): a record its reader's
    /// buffer refuses stays first in the channel.
    ///
    /// Only the task that acquired the seat may take its records, so a second
    /// holder of `CAP_INPUT_READ` — even the owner of *another* seat — never
    /// observes this session's input. The lease is checked and the record
    /// handed over and taken under one hold of the seat's state: a revoke, a
    /// new owner's acquire and its first input all take that hold too, so
    /// none lands between the check and the take to hand the new owner's input
    /// to the old.
    ///
    /// # Errors
    ///
    /// - [`Errno::NotFound`] — no live seat has that id.
    /// - [`Errno::SeatNotOwner`] — `owner` does not hold the seat.
    /// - [`Errno::SeatRevoked`] — `owner`'s lease was revoked.
    pub fn read_with(
        &self,
        seat_id: u64,
        owner: SeatOwner,
        kind: InputKind,
        deliver: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<bool, Errno> {
        let (_, held) =
            self.under_lease(seat_id, owner, |slot| slot.queue(kind).deliver_one(deliver))?;
        Ok(held)
    }

    /// Run `op` on seat `seat_id` with `owner`'s lease checked in the same
    /// hold of the seat's state, answering the lease and what `op` returned.
    fn under_lease<R>(
        &self,
        seat_id: u64,
        owner: SeatOwner,
        op: impl FnOnce(&SeatSlot) -> R,
    ) -> Result<(Lease, R), Errno> {
        let slot = self.resolve(seat_id)?;
        let state = slot.state.lock();
        let lease = state.access(owner).map_err(seat_errno)?;
        let done = op(&slot);
        drop(state);
        Ok((lease, done))
    }

    /// The task currently holding seat `seat_id`, if any: whose login the
    /// user at the seat is judged by, which lets that user eject a removable
    /// volume. Input routing consults the live lease instead. `None` for an
    /// unowned *or* unknown seat.
    #[must_use]
    pub fn owner(&self, seat_id: u64) -> Option<SeatOwner> {
        let slot = self.resolve(seat_id).ok()?;
        let owner = slot.state.lock().owner();
        owner
    }

    /// One wire-encodable snapshot of seat `seat_id` for the seat
    /// inventory, taken under the seat's state lock so the owner,
    /// generation, and foreground are one consistent observation, or
    /// `None` for a seat that does not (or no longer) exist.
    #[must_use]
    pub fn record(&self, seat_id: u64) -> Option<SeatRecord> {
        let slot = self.resolve(seat_id).ok()?;
        Some(slot.record(seat_id))
    }

    /// The wire-encoded seat-inventory page starting at record offset
    /// `first`, at most `max_records` whole [`SeatRecord`]s
    /// (`IntrospectDomain::Seats` paging: an offset past the end returns
    /// the empty terminator).
    ///
    /// The boot seat pages first, then the discovery-created seats in
    /// creation order.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the page cannot be held.
    pub fn records(&self, first: u64, max_records: usize) -> Result<Vec<u8>, Errno> {
        let hotplug = self.hotplug.lock();
        let seats = core::iter::once((&self.primary, SEAT_PRIMARY))
            .chain(hotplug.seats.iter().map(|seat| (&*seat.slot, seat.seat_id)));
        tairix_util::fallible::record_page(seats, first, max_records, |(slot, seat_id)| {
            slot.record(seat_id).to_le_bytes()
        })
    }

    /// Reserve a seat for a display-class node about to be published
    /// (`plans/DISPLAY.md` D6): its slot and its room in the registry are
    /// taken now, so the `hw_emit_node` handler attaches it once the node is
    /// live with nothing left to refuse, and a hotplugged display gets its
    /// seat with no reboot.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the heap refuses either; nothing is held.
    pub fn reserve_display(&self) -> Result<SeatReservation<'_>, Errno> {
        // Built before the lock, so the hold copies no slot, and a refused
        // one is freed after the guard.
        let slot = SeatSlot::hotplug().ok_or(Errno::OutOfMemory)?;
        let mut hotplug = self.hotplug.lock();
        let reserved = hotplug.reserved + 1;
        hotplug
            .seats
            .try_reserve(reserved)
            .map_err(|_| Errno::OutOfMemory)?;
        hotplug.reserved = reserved;
        Ok(SeatReservation {
            registry: self,
            slot,
        })
    }

    /// Destroy the seat created for the display-class node `node_id`,
    /// returning its seat id and the owner whose lease it ended — or `None`
    /// when no seat was attached to that node (`plans/DISPLAY.md` D6).
    ///
    /// Driven by the `hw_remove_node` handler when the node leaves the live
    /// tree: unplugging a display destroys its seat with no reboot. Every
    /// subsequent operation naming the dead seat — an acquire, drain,
    /// present, switch, or revoke — fails closed `NotFound`, and the seat's
    /// keyboard channel is zeroed as it is freed (a ring that held typed
    /// characters never outlives its seat). The boot seat has no display
    /// node and can never be destroyed.
    pub fn detach_display(&self, node_id: u32) -> Option<(u64, Option<SeatOwner>)> {
        let seat = {
            let mut hotplug = self.hotplug.lock();
            let index = hotplug
                .seats
                .iter()
                .position(|seat| seat.node_id == node_id)?;
            hotplug.seats.remove(index)
        };
        let owner = seat.slot.state.lock().owner();
        // A destroyed seat is a `SeatInput` readiness edge for its (former)
        // owner, exactly like a revoke; wake outside the hotplug lock.
        crate::waitq::seat_input_wake();
        Some((seat.seat_id, owner))
    }

    /// Retarget seat `seat_id`'s foreground text console (`seat_switch`,
    /// `plans/DISPLAY.md` D3).
    ///
    /// Takes effect immediately for an unowned seat — including its display
    /// surface, which moves to the new foreground console — while a held seat
    /// keeps routing to its owner until the lease ends. The syscall handler
    /// checks `CAP_SEAT_ADMIN` *before* calling this.
    ///
    /// # Errors
    ///
    /// - [`Errno::NotFound`] — no live seat has that id, or `console` does
    ///   not name an installed console; a typo can never strand a seat's
    ///   input or pixels on a console that does not exist.
    pub fn switch_foreground(&self, seat_id: u64, console: ConsoleIndex) -> Result<(), Errno> {
        // The registry owns the console list, so it owns the one definition
        // of "is this a live console" — validated before any state changes.
        let index = usize::try_from(console.0).map_err(|_| Errno::NotFound)?;
        if self.consoles.get(index).is_none() {
            return Err(Errno::NotFound);
        }
        let slot = self.resolve(seat_id)?;
        let mut state = slot.state.lock();
        let ends_handover = slot.handover.load(Ordering::Relaxed);
        state.set_foreground_console(console);
        self.apply_boot_surface(&slot, seat_id, &state, Surface::Shown);
        drop(state);
        // The text console has the screen back, so whoever was waiting out
        // the handover learns the room is nobody's.
        if ends_handover {
            announce_lease(seat_id);
        }
        Ok(())
    }

    /// Forcibly revoke seat `seat_id`'s current lease (`seat_revoke`,
    /// `plans/DISPLAY.md` D3), returning the evicted owner for the audit
    /// record.
    ///
    /// The seat becomes acquirable immediately and its input returns to
    /// the text foreground; the evicted owner's next owner-gated call is
    /// refused with [`Errno::SeatRevoked`], so the loss is observable.
    ///
    /// # Errors
    ///
    /// - [`Errno::NotFound`] — no live seat has that id.
    /// - [`Errno::SeatNotOwner`] — no lease is held, so there is nothing
    ///   to revoke.
    pub fn revoke(&self, seat_id: u64) -> Result<SeatOwner, Errno> {
        let slot = self.resolve(seat_id)?;
        let evicted = {
            let mut state = slot.state.lock();
            let outcome = state.revoke();
            if outcome.is_ok() {
                // The lease ended, so the display surface returns to the
                // text console and the evicted owner's undrained records
                // are wiped — an eviction must not hand its keystrokes to
                // whoever takes the seat next.
                slot.purge_channels();
                self.apply_boot_surface(&slot, seat_id, &state, Surface::Shown);
            }
            outcome.map_err(seat_errno)
        };
        if evicted.is_ok() {
            // Wake the evicted owner parked on a `SeatInput` wait-set
            // member: its next drain fails closed `SeatRevoked`, so the
            // eviction is observed instead of parked through.
            crate::waitq::seat_input_wake();
            announce_lease(seat_id);
        }
        evicted
    }

    /// Reclaim every seat held by the **gone** task `owner`, returning the
    /// screen and the keyboard to the text console (`plans/DISPLAY.md` D8).
    ///
    /// Driven from the task-exit reclaim, so it covers every way a graphical
    /// session can end: a clean `exit` that forgot (or never reached) its
    /// `display_release`, a fault kill, a signal kill, a force-quit. Without
    /// it a dead task's lease is immortal — its input keeps routing to a
    /// channel nobody drains, every later `display_acquire` is refused
    /// `SeatBusy`, and the last composited frame is frozen on the display
    /// with no way back to text.
    ///
    /// Per seat it releases the lease, wipes both input channels (undrained
    /// keystrokes never outlive their session), and hands the display surface
    /// back — all under the seat's state guard, so a task racing to acquire
    /// the freed seat either sees it still held or gets it fully reset. A
    /// pending revocation naming the dead task is cleared too: an eviction
    /// record must not outlive its subject and be inherited by a later task
    /// that reuses the id.
    ///
    /// One `SeatLeaseReclaimed` record per reclaimed seat: a lease ending
    /// because its holder died is an ownership change, and it is attributable.
    pub fn release_owned_by(&self, owner: SeatOwner, audit: &(dyn tairix_log::Sink + Sync)) {
        let mut reclaimed = false;
        let mut reclaim = |slot: &SeatSlot, seat_id: u64| {
            let mut state = slot.state.lock();
            // `release` returns `SeatRevoked` when it clears a pending
            // eviction naming this task: the lease still ended, which is
            // exactly what has to be cleaned up.
            if matches!(state.release(owner), Err(SeatError::NotOwner)) {
                return;
            }
            slot.purge_channels();
            self.apply_boot_surface(slot, seat_id, &state, Surface::Shown);
            drop(state);
            announce_lease(seat_id);
            reclaimed = true;
            crate::audit::emit(
                audit,
                tairix_log::Level::Warn,
                crate::audit::AuditEvent::SeatLeaseReclaimed,
                &[
                    Field {
                        key: "seat",
                        value: tairix_log::FieldValue::UnsignedInt(seat_id),
                    },
                    Field {
                        key: "owner",
                        value: tairix_log::FieldValue::UnsignedInt(owner.0),
                    },
                ],
            );
        };
        reclaim(&self.primary, SEAT_PRIMARY);
        {
            let hotplug = self.hotplug.lock();
            for seat in &hotplug.seats {
                reclaim(&seat.slot, seat.seat_id);
            }
        }
        if reclaimed {
            // The lease ended, so wake anything parked on a `SeatInput`
            // member of a seat this task held — a sibling observer learns
            // the session is over instead of parking forever.
            crate::waitq::seat_input_wake();
        }
    }

    /// The boot seat's display lease, as the `DisplayLease` system notice
    /// carries it, the holder's login session named by `session_of` — which
    /// reads a table its caller locked before any seat's, never after.
    #[must_use]
    pub fn boot_lease(&self, session_of: &dyn Fn(SeatOwner) -> ProcId) -> DisplayLease {
        self.primary.lease(session_of)
    }

    /// The boot seat's lease word alone: the notice's generation, which every
    /// transition it reports moves and which names no holder.
    #[must_use]
    pub fn boot_lease_epoch(&self) -> u64 {
        self.primary.lease(&|_| ProcId::KERNEL).epoch()
    }

    /// The live lease `owner` currently holds on seat `seat_id`
    /// (`plans/DISPLAY.md` D7a): the owner-check behind adding a
    /// `SeatInput` wait-set member.
    ///
    /// # Errors
    ///
    /// - [`Errno::NotFound`] — no live seat has that id.
    /// - [`Errno::SeatNotOwner`] — `owner` does not hold the seat (it is
    ///   unowned or another task holds it).
    /// - [`Errno::SeatRevoked`] — `owner`'s lease was revoked and the
    ///   revocation is unacknowledged.
    pub fn live_lease(&self, seat_id: u64, owner: SeatOwner) -> Result<Lease, Errno> {
        let slot = self.resolve(seat_id)?;
        let lease = slot.state.lock().access(owner);
        lease.map_err(seat_errno)
    }

    /// What `claimant` is to seat `seat_id`: its live lease, or `None` where it
    /// holds none and the seat is its to take ([`SeatState::standing`]).
    ///
    /// # Errors
    ///
    /// Those of [`Self::live_lease`], with [`Errno::SeatNotOwner`] only where
    /// the seat is not given to `claimant` either.
    pub fn standing(&self, seat_id: u64, claimant: Claimant) -> Result<Option<Lease>, Errno> {
        let slot = self.resolve(seat_id)?;
        let standing = slot.state.lock().standing(claimant);
        standing.map_err(seat_errno)
    }

    /// Whether `owner` holds the live lease of **any** registered seat —
    /// the kernel-attested fact the seat-scoped reserved endpoints are bound
    /// under (`plans/APPWIN.md` AW3): whoever holds a lease — the desktop
    /// session, or the login screen while it draws — may bind the window,
    /// notification, tray-summary and pinboard rendezvous, and nothing else
    /// may. A revoked or released lease answers `false` (fail closed).
    #[must_use]
    pub fn holds_live_lease(&self, owner: SeatOwner) -> bool {
        if self.primary.state.lock().access(owner).is_ok() {
            return true;
        }
        self.hotplug
            .lock()
            .seats
            .iter()
            .any(|seat| seat.slot.state.lock().access(owner).is_ok())
    }

    /// Whether a `SeatInput` wait-set member observing seat `seat_id` for
    /// `owner` is ready (`plans/DISPLAY.md` D7a). A non-consuming peek:
    ///
    /// - a record is queued on the seat's keyboard, pointer **or** touch
    ///   channel while `owner` holds the live lease — there is input to
    ///   drain; or
    /// - `owner` no longer holds the live lease (released, revoked, seat
    ///   destroyed) — the loss itself is the event: the woken owner's next
    ///   drain returns the typed refusal and the session tears down.
    ///
    /// Only "the lease is live and every channel is empty" parks.
    #[must_use]
    pub fn input_ready(&self, seat_id: u64, owner: SeatOwner) -> bool {
        let Ok(slot) = self.resolve(seat_id) else {
            return true;
        };
        if slot.state.lock().access(owner).is_err() {
            return true;
        }
        InputKind::ALL
            .into_iter()
            .any(|kind| slot.queue(kind).pending())
    }

    /// The live seat-lease gate for the client holding `lease` — the one
    /// place the present right is derived from the seat registry
    /// (`plans/DISPLAY.md` D4). The returned gate is handed to a display
    /// driver's host as its `DriverHost::seat_gate`; the driver consults it
    /// at the top of every present/flip, so a revoked client cannot scan
    /// out even though its framebuffer mapping still exists.
    #[must_use]
    pub const fn present_gate(&self, lease: SeatLease) -> PresentGate<'_> {
        PresentGate {
            registry: self,
            lease,
        }
    }
}

/// A [`SeatGate`] bound to one client's [`SeatLease`] over the kernel seat
/// registry: the present-path check a display driver's host exposes
/// (`plans/DISPLAY.md` D4).
///
/// Every call re-resolves the handle's seat and re-reads its live lease
/// under the seat's lock — the gate caches nothing — so a `seat_revoke`
/// between two frames refuses the very next present, and a hot-removed
/// seat's handle is refused the instant the seat is destroyed. The bound
/// handle carries the mint-time generation, which is what makes a stale
/// pre-revoke handle refusable even after its owner reacquired the seat
/// ([`tairix_seat::SeatState::verify`], the one definition of the check).
pub struct PresentGate<'r> {
    registry: &'r SeatRegistry,
    lease: SeatLease,
}

impl SeatGate for PresentGate<'_> {
    fn check_present(&self) -> Result<(), DriverError> {
        // Resolve the handle's seat against the live registry on every
        // call: a seat that does not (or no longer) exist — a hot-removed
        // display — refuses exactly like a dead lease (fail closed, never
        // guess).
        let Ok(slot) = self.registry.resolve(self.lease.seat_id) else {
            return Err(DriverError::PermissionDenied);
        };
        let lease = Lease {
            owner: SeatOwner(self.lease.owner_task),
            generation: self.lease.generation,
        };
        let verdict = slot.state.lock().verify(lease);
        verdict.map_err(|err| match err {
            SeatError::SeatRevoked => DriverError::SeatRevoked,
            SeatError::NotGiven
            | SeatError::SeatBusy
            | SeatError::AlreadyOwner
            | SeatError::NotOwner
            | SeatError::SeatUnowned => DriverError::PermissionDenied,
        })
    }
}

/// The shared fail-closed registry a kernel build with no seat wiring
/// holds: its text sink is [`NULL_CONSOLE_INPUT`], so a `key_inject` on the
/// unowned seat fails closed with [`Errno::NotImplemented`] and a
/// `keyboard_read` denies for want of ownership (never fabricate a
/// destination).
pub static NULL_SEAT_REGISTRY: SeatRegistry = SeatRegistry::new(&NULL_CONSOLE_INPUT);

/// Wake the `DisplayLease` notice's subscribers after `seat_id`'s lease began
/// or ended. Only the boot seat's lease is the topic, so any other seat moves
/// nothing.
fn announce_lease(seat_id: u64) {
    if seat_id == SEAT_PRIMARY {
        crate::waitq::notice_wake(tairix_abi::NoticeTopic::DisplayLease);
    }
}

/// The process that gives the seats in tests.
#[cfg(test)]
pub(crate) const TEST_GIVER: SeatInstance = SeatInstance([0x61; 16]);

/// The instance the tests' one process numbered `owner` runs as.
#[cfg(test)]
pub(crate) fn test_instance(owner: SeatOwner) -> SeatInstance {
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&owner.0.to_be_bytes());
    SeatInstance(bytes)
}

#[cfg(test)]
impl SeatRegistry {
    /// Give seat `seat_id` to `owner`'s process alone and have it acquire.
    pub(crate) fn acquire_given(&self, seat_id: u64, owner: SeatOwner) -> Result<Lease, Errno> {
        let instance = test_instance(owner);
        self.give(seat_id, TEST_GIVER, Some(Grantee::Process(instance)))?;
        self.acquire(
            seat_id,
            Claimant {
                owner,
                instance,
                session: instance,
            },
        )
    }

    /// End `owner`'s process, as its teardown does.
    pub(crate) fn end_process(&self, owner: SeatOwner, audit: &(dyn tairix_log::Sink + Sync)) {
        self.release_owned_by(owner, audit);
        self.process_ended(test_instance(owner));
    }
}

#[cfg(test)]
mod tests {
    /// Monotonic time the seat tests inject at. Well past any configured
    /// chatter window, so no test edge is judged against a stale release.
    const TEST_NOW_NS: u64 = NANOS_PER_SEC_U64;

    /// The process every seat test injects pointer records as.
    const TEST_INJECTOR: u64 = 0x5EA7;

    /// The shipped chatter window, which the pointer tests run under.
    const TEST_WINDOW_NS: u64 = DEFAULT_CLICK_DEBOUNCE_MS as u64 * MS;

    use tairix_abi::input::PointerButtonCode;
    use tairix_abi::time::{NANOS_PER_MILLI as MS, NANOS_PER_SEC_U64};

    /// A read checks the lease and takes its record under one hold of the
    /// seat's state, the hold a revoke and a new owner's input also take, so
    /// nothing can land between the check and the drain: the drain runs with
    /// the state held, and a reader that has lost the lease takes nothing.
    #[test]
    fn a_read_checks_its_lease_and_drains_under_one_hold() {
        let seat = super::SeatRegistry::new(&super::NULL_CONSOLE_INPUT);
        seat.acquire_given(super::SEAT_PRIMARY, super::SeatOwner(7))
            .expect("acquired");
        let (_, held_while_draining) = seat
            .under_lease(super::SEAT_PRIMARY, super::SeatOwner(7), |slot| {
                slot.state.is_locked()
            })
            .expect("the owner reads");
        assert!(held_while_draining, "the drain ran under the hold");
        let drained = core::cell::Cell::new(false);
        assert_eq!(
            seat.under_lease(super::SEAT_PRIMARY, super::SeatOwner(8), |_| {
                drained.set(true);
            }),
            Err(tairix_abi::Errno::SeatNotOwner)
        );
        assert!(!drained.get(), "a reader without the lease drains nothing");
    }

    /// Every seat, the boot seat and one a display brought, starts given to
    /// nobody, and one is given on without touching the other.
    #[test]
    fn each_seat_is_nobodys_until_it_is_given_and_given_alone() {
        let seats = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        let hotplugged = seats.reserve_display().expect("room").attach(5);
        let desktop = SeatOwner(7);
        let claimant = Claimant {
            owner: desktop,
            instance: test_instance(desktop),
            session: test_instance(desktop),
        };
        for seat in [SEAT_PRIMARY, hotplugged] {
            assert!(seats.is_live(seat));
            assert_eq!(seats.acquire(seat, claimant), Err(Errno::PermissionDenied));
            assert_eq!(seats.owner(seat), None);
        }
        let to = Some(Grantee::Process(claimant.instance));
        assert_eq!(seats.give(hotplugged, TEST_GIVER, to), Ok(()));
        assert_eq!(
            seats.acquire(SEAT_PRIMARY, claimant),
            Err(Errno::PermissionDenied)
        );
        assert_eq!(
            seats.standing(SEAT_PRIMARY, claimant),
            Err(Errno::SeatNotOwner)
        );
        assert_eq!(seats.standing(hotplugged, claimant), Ok(None));
        let lease = seats.acquire(hotplugged, claimant).expect("given");
        assert_eq!(seats.standing(hotplugged, claimant), Ok(Some(lease)));

        assert!(!seats.is_live(hotplugged + 1));
        assert_eq!(
            seats.give(hotplugged + 1, TEST_GIVER, to),
            Err(Errno::NotFound)
        );
        assert_eq!(
            seats.acquire(hotplugged + 1, claimant),
            Err(Errno::NotFound)
        );
        assert_eq!(
            seats.standing(hotplugged + 1, claimant),
            Err(Errno::NotFound)
        );
    }

    /// Every pointer record seat `SEAT_PRIMARY` holds for `owner`, drained.
    fn drained(seat: &SeatRegistry, owner: SeatOwner) -> alloc::vec::Vec<PointerInput> {
        let mut buf = [0u8; TimedPointer::WIRE_LEN];
        let mut drained = alloc::vec::Vec::new();
        while seat
            .take(InputKind::Pointer, SEAT_PRIMARY, owner, &mut buf)
            .expect("drained")
            != 0
        {
            drained.push(TimedPointer::from_bytes(&buf).expect("decodes").input);
        }
        drained
    }

    const PRESS: PointerInput = PointerInput::Pressed(PointerButtonCode::Primary);
    const RELEASE: PointerInput = PointerInput::Released(PointerButtonCode::Primary);

    #[test]
    fn a_chattering_repress_never_reaches_the_pointer_channel() {
        // The on-metal fault: a worn switch emits a second press 16 ms after
        // the release. The seat drops it and the release that closes the same
        // pulse, so the desktop sees one click and no unpaired edge.
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        seat.acquire_given(SEAT_PRIMARY, SeatOwner(7))
            .expect("acquired");
        for (record, at) in [
            (PRESS, 0),
            (RELEASE, 80 * MS),
            (PRESS, 96 * MS),
            (RELEASE, 128 * MS),
        ] {
            seat.inject_pointer(
                SEAT_PRIMARY,
                record,
                TEST_INJECTOR,
                Some(at),
                TEST_WINDOW_NS,
                TEST_NOW_NS,
            )
            .expect("injected");
        }
        assert_eq!(
            drained(&seat, SeatOwner(7)),
            alloc::vec![PRESS, RELEASE],
            "the chatter pulse is dropped whole, not half"
        );
    }

    #[test]
    fn a_zero_window_delivers_a_rapid_fire_pair() {
        // A device whose rapid-fire mode emits click pairs at ~10 ms is
        // reporting real intent; zero must deliver every edge.
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        seat.acquire_given(SEAT_PRIMARY, SeatOwner(9))
            .expect("acquired");
        for step in 0..3u64 {
            for (record, at) in [(PRESS, step * 10 * MS), (RELEASE, step * 10 * MS + 5 * MS)] {
                seat.inject_pointer(
                    SEAT_PRIMARY,
                    record,
                    TEST_INJECTOR,
                    Some(at),
                    0,
                    TEST_NOW_NS,
                )
                .expect("injected");
            }
        }
        assert_eq!(
            drained(&seat, SeatOwner(9)).len(),
            6,
            "every edge of a deliberate rapid-fire run"
        );
    }

    #[test]
    fn distinct_clicks_a_late_driver_injects_back_to_back_are_delivered() {
        // Two clicks a driver read off its device together after a stall
        // arrive at the seat microseconds apart. A driver with no device time
        // states none, and one with a single reading states it for both; in
        // neither case is the second click judged chatter. Measuring by the
        // injections dropped it, and the launch that click asked for.
        for at in [None, Some(TEST_NOW_NS)] {
            let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
            seat.acquire_given(SEAT_PRIMARY, SeatOwner(5))
                .expect("acquired");
            for record in [PRESS, RELEASE, PRESS, RELEASE] {
                seat.inject_pointer(
                    SEAT_PRIMARY,
                    record,
                    TEST_INJECTOR,
                    at,
                    TEST_WINDOW_NS,
                    TEST_NOW_NS,
                )
                .expect("injected");
            }
            assert_eq!(
                drained(&seat, SeatOwner(5)),
                alloc::vec![PRESS, RELEASE, PRESS, RELEASE],
                "{at:?}"
            );
        }
    }

    #[test]
    fn one_devices_release_never_judges_anothers_press() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        seat.acquire_given(SEAT_PRIMARY, SeatOwner(6))
            .expect("acquired");
        for (record, injector, at) in [
            (PRESS, 1, 0),
            (RELEASE, 1, 80 * MS),
            (PRESS, 2, 86 * MS),
            (RELEASE, 2, 150 * MS),
        ] {
            seat.inject_pointer(
                SEAT_PRIMARY,
                record,
                injector,
                Some(at),
                TEST_WINDOW_NS,
                TEST_NOW_NS,
            )
            .expect("injected");
        }
        assert_eq!(drained(&seat, SeatOwner(6)).len(), 4);
    }

    use super::*;
    use crate::console::{ConsoleInputQueue, ConsoleRead, ConsoleWrite, NULL_CONSOLE_READ};
    use crate::test_sink::TestSink;
    use alloc::boxed::Box;
    use tairix_abi::input::{KeyValue, Modifiers, NamedKeyCode, PhysicalKey};
    use tairix_fbcon::{Cell, Geometry, TextConsole};

    /// The seat for display node `node`, through a reservation the heap grants.
    fn attach(seat: &SeatRegistry, node: u32) -> u64 {
        seat.reserve_display()
            .expect("the seat is reserved")
            .attach(node)
    }

    impl SeatRegistry {
        /// One `kind` record off seat `seat_id` for `owner`: its length, or
        /// `0` when the channel is empty.
        fn take(
            &self,
            kind: InputKind,
            seat_id: u64,
            owner: SeatOwner,
            out: &mut [u8],
        ) -> Result<usize, Errno> {
            let mut taken = 0;
            self.read_with(seat_id, owner, kind, &mut |record| {
                out[..record.len()].copy_from_slice(record);
                taken = record.len();
                true
            })?;
            Ok(taken)
        }
    }

    const WM: SeatOwner = SeatOwner(7);
    const INTRUDER: SeatOwner = SeatOwner(9);

    /// The lease names the holder's login session as its resolver does, and
    /// a handover's cleared gap is a phase of its own until the next presenter
    /// takes the seat or the text console takes it back.
    #[test]
    fn the_lease_names_the_holders_login_and_how_it_ended() {
        let (seat, _) = registry_with_surface();
        let desktop = ProcId::from_raw([0x7D; 16]);
        let session_of = |owner: SeatOwner| {
            if owner == WM {
                desktop
            } else {
                ProcId::KERNEL
            }
        };
        let lease = |seat: &SeatRegistry| seat.boot_lease(&session_of);
        assert_eq!(lease(&seat), DisplayLease::UNHELD);

        seat.acquire_given(SEAT_PRIMARY, WM).expect("seat acquired");
        let held = lease(&seat);
        assert_eq!(held.live_generation(), Some(1));
        assert_eq!(held.session(), Some(desktop));
        assert_eq!(held.epoch(), seat.boot_lease_epoch());

        seat.release(SEAT_PRIMARY, WM, ReleaseSurface::Handover)
            .expect("seat released");
        let gap = lease(&seat);
        assert_eq!(gap.released_to(), Some(ReleaseSurface::Handover));
        assert_eq!(gap.session(), None);
        assert!(gap.epoch() > held.epoch());

        seat.acquire_given(SEAT_PRIMARY, INTRUDER)
            .expect("reacquired");
        let next = lease(&seat);
        assert_eq!(next.live_generation(), Some(2));
        assert_eq!(next.session(), None, "no login encloses this holder");
        assert!(next.epoch() > gap.epoch());

        seat.release(SEAT_PRIMARY, INTRUDER, ReleaseSurface::Text)
            .expect("seat released");
        assert_eq!(lease(&seat).released_to(), Some(ReleaseSurface::Text));
        assert_eq!(lease(&seat).epoch(), seat.boot_lease_epoch());
    }

    /// An administrator's console switch during a handover gives the screen
    /// back to the text console, and the lease moves with it: a service
    /// waiting out the gap would otherwise wait for a presenter that is not
    /// coming.
    #[test]
    fn a_console_switch_that_ends_a_handover_moves_the_lease() {
        let (seat, console) = registry_with_surface();
        seat.acquire_given(SEAT_PRIMARY, WM).expect("seat acquired");
        seat.release(SEAT_PRIMARY, WM, ReleaseSurface::Handover)
            .expect("seat released");
        let gap = seat.boot_lease_epoch();

        seat.switch_foreground(SEAT_PRIMARY, ConsoleIndex(0))
            .expect("console switched");
        assert!(shown(console));
        let after = seat.boot_lease(&|_| ProcId::KERNEL);
        assert_eq!(after.released_to(), Some(ReleaseSurface::Text));
        assert!(after.epoch() > gap);

        // With no handover to end, a switch moves nothing.
        seat.switch_foreground(SEAT_PRIMARY, ConsoleIndex(0))
            .expect("console switched");
        assert_eq!(seat.boot_lease_epoch(), after.epoch());
    }

    /// An evicted presenter acknowledging its revocation cannot ask for the
    /// handover's cleared screen: the eviction gave the screen to the text
    /// console, and it stays there.
    #[test]
    fn an_evicted_presenter_cannot_hand_the_screen_over_cleared() {
        let (seat, console) = registry_with_surface();
        seat.acquire_given(SEAT_PRIMARY, WM).expect("seat acquired");
        assert_eq!(seat.revoke(SEAT_PRIMARY), Ok(WM));
        let evicted = seat.boot_lease_epoch();

        assert_eq!(
            seat.release(SEAT_PRIMARY, WM, ReleaseSurface::Handover),
            Err(Errno::SeatRevoked)
        );
        assert!(shown(console), "the text console keeps the screen");
        let lease = seat.boot_lease(&|_| ProcId::KERNEL);
        assert_eq!(lease.released_to(), Some(ReleaseSurface::Text));
        assert_eq!(lease.epoch(), evicted);
    }

    /// The key that types the lower-case letter `c`.
    fn letter(c: char) -> PhysicalKey {
        let offset = u16::try_from(u32::from(c) - u32::from('a')).expect("a letter");
        PhysicalKey::from_usage(0x04 + offset).expect("a key")
    }

    fn press(c: char) -> KeyEdge {
        KeyEdge {
            key: letter(c),
            pressed: true,
        }
    }

    fn release(c: char) -> KeyEdge {
        KeyEdge {
            key: letter(c),
            pressed: false,
        }
    }

    /// What pressing the letter `c` alone reads as.
    fn typed(c: char) -> KeyInput {
        KeyInput::Pressed {
            key: Some(KeyValue::Char(c)),
            modifiers: Modifiers::default(),
            physical: letter(c),
        }
    }

    /// The `i`-th of the keys `0x04..=0x27` (the letters and digits), none of
    /// them a modifier or a lock, so a run of them fills a channel.
    fn plain_key(i: usize) -> PhysicalKey {
        let usage = 0x04 + u16::try_from(i).expect("small");
        assert!(usage <= 0x27, "a letter or a digit");
        PhysicalKey::from_usage(usage).expect("a key")
    }

    /// What the `pressed` edge of `key`, a key that is no modifier, reads as
    /// with nothing else held.
    fn read_alone(key: PhysicalKey, pressed: bool) -> KeyInput {
        let mut keyboard = KeyboardState::new();
        let down = key_record(&mut keyboard, key, true).expect("a plain key reads");
        if pressed {
            down
        } else {
            key_record(&mut keyboard, key, false).expect("and comes up")
        }
    }

    fn edge(key: PhysicalKey, pressed: bool) -> KeyEdge {
        KeyEdge { key, pressed }
    }

    /// A touchscreen frame with one finger at `(x, 0)`, stamped as the
    /// kernel stamps it.
    fn touch_at(x: u16) -> TouchFrame {
        use tairix_abi::touch::{Contact, TouchButtons, TouchExtent, TouchSurface};
        let mut frame = TouchFrame::new(
            0,
            TouchSurface::Screen,
            TouchButtons::NONE,
            TouchExtent::default(),
        );
        frame
            .push(Contact::finger(1, x, 0))
            .expect("room for a contact");
        frame.stamped(WM.0, TEST_NOW_NS)
    }

    fn text_queue() -> &'static ConsoleInputQueue {
        crate::forever(Box::new(ConsoleInputQueue::new()))
    }

    /// The framebuffer console over memory of the test's own: what a screen
    /// shows of the D8 handover.
    struct SurfaceConsole {
        screen: SpinLock<(TextConsole<Vec<Cell>>, Vec<u32>)>,
        /// Whether some program writes a line the instant the screen is cleared.
        heckled: AtomicBool,
    }

    impl SurfaceConsole {
        const SIDE_PX: u32 = 64;

        fn new() -> Self {
            let geometry = Geometry::for_display(Self::SIDE_PX, Self::SIDE_PX, Self::SIDE_PX * 4)
                .expect("room for a cell");
            let grid = || alloc::vec![Cell::BLANK; geometry.cell_count()];
            Self {
                screen: SpinLock::new((
                    TextConsole::new(geometry, grid(), grid()),
                    alloc::vec![0; geometry.pixel_count()],
                )),
                heckled: AtomicBool::new(false),
            }
        }
    }

    impl ConsoleWrite for SurfaceConsole {
        fn write(&self, bytes: &[u8]) -> Result<usize, Errno> {
            let mut screen = self.screen.lock();
            let (console, pixels) = &mut *screen;
            console.write_bytes(pixels, bytes);
            Ok(bytes.len())
        }

        fn write_output(&self, bytes: &[u8]) -> Result<usize, Errno> {
            let mut screen = self.screen.lock();
            let (console, pixels) = &mut *screen;
            console.write_output_bytes(pixels, bytes);
            Ok(bytes.len())
        }

        fn set_surface(&self, surface: Surface) {
            let mut screen = self.screen.lock();
            let (console, pixels) = &mut *screen;
            match surface {
                Surface::Shown => {
                    console.show(pixels);
                }
                Surface::Hidden => console.hide(),
                Surface::Blank => {
                    console.blank(pixels);
                    if self.heckled.load(Ordering::Relaxed) {
                        console.write_output_bytes(pixels, b"a line");
                    }
                }
            }
        }

        fn await_presenter(&self, coming: bool) {
            let mut screen = self.screen.lock();
            let (console, pixels) = &mut *screen;
            console.await_presenter(pixels, coming);
        }
    }

    /// A registry over one surface-bearing console, plus the handle the
    /// test reads the surface state back through.
    fn registry_with_surface() -> (SeatRegistry, &'static SurfaceConsole) {
        let console: &'static SurfaceConsole = crate::forever(Box::new(SurfaceConsole::new()));
        let devices: &'static [ConsoleDevice] =
            crate::forever(Box::new([ConsoleDevice::new(console, &NULL_CONSOLE_READ)]));
        (
            SeatRegistry::new(&NULL_CONSOLE_INPUT).with_consoles(devices),
            console,
        )
    }

    fn surface_of(console: &SurfaceConsole) -> Surface {
        console.screen.lock().0.surface()
    }

    fn shown(console: &SurfaceConsole) -> bool {
        surface_of(console) == Surface::Shown
    }

    fn reclaimed_count(audit: &TestSink) -> usize {
        let id = crate::audit::AuditEvent::SeatLeaseReclaimed.id().0;
        audit.event_ids().iter().filter(|&&got| got == id).count()
    }

    /// The text console and a display client share one scan-out surface,
    /// so the lease decides which of them paints it: acquiring takes it,
    /// and every way the lease can end gives it back.
    #[test]
    fn the_lease_hands_the_display_surface_over_and_back() {
        let (seat, console) = registry_with_surface();
        assert!(shown(console), "a text login owns the screen at boot");

        seat.acquire_given(SEAT_PRIMARY, WM).expect("seat acquired");
        assert!(!shown(console), "the session owns the screen while held");

        seat.release(SEAT_PRIMARY, WM, ReleaseSurface::Text)
            .expect("seat released");
        assert!(shown(console), "a clean exit returns the screen");

        // A revoked lease ends the same way.
        seat.acquire_given(SEAT_PRIMARY, WM).expect("reacquired");
        assert!(!shown(console));
        assert_eq!(seat.revoke(SEAT_PRIMARY), Ok(WM));
        assert!(shown(console), "an eviction returns the screen");

        // The evicted owner's acknowledging release is refused but must
        // not disturb the surface it no longer owns.
        assert_eq!(
            seat.release(SEAT_PRIMARY, WM, ReleaseSurface::Text),
            Err(Errno::SeatRevoked),
            "the eviction is acknowledged"
        );
        assert!(shown(console));
    }

    /// A release that hands the seat to another graphical presenter leaves
    /// the screen cleared instead of replaying the text console into the
    /// gap, and the next acquire finds it that way.
    #[test]
    fn a_handover_release_leaves_the_screen_cleared() {
        let (seat, console) = registry_with_surface();
        seat.acquire_given(SEAT_PRIMARY, WM).expect("seat acquired");

        seat.release(SEAT_PRIMARY, WM, ReleaseSurface::Handover)
            .expect("seat released");
        assert_eq!(
            surface_of(console),
            Surface::Blank,
            "the gap before the next presenter shows nothing"
        );

        seat.acquire_given(SEAT_PRIMARY, INTRUDER)
            .expect("reacquired");
        assert_eq!(surface_of(console), Surface::Hidden);
    }

    /// A turn of events for a seat, and what to call it.
    type Turn<'a> = (&'a str, &'a dyn Fn(&SeatRegistry));

    /// A line some program writes between two presenters waits while the next is
    /// on its way, so nothing flashes up in the gap; and it is shown the moment
    /// nobody is, so no failure is left in the dark.
    #[test]
    fn a_cleared_screen_waits_for_the_program_it_is_given_to_and_for_its_giver_after() {
        let audit = TestSink::new();
        let next = Grantee::Process(test_instance(INTRUDER));
        let give = |seat: &SeatRegistry, to| {
            seat.give(SEAT_PRIMARY, TEST_GIVER, to)
                .expect("a live seat");
        };
        let nobody_is_coming: [Turn<'_>; 3] = [
            ("nobody has it", &|seat| give(seat, None)),
            ("a text login has it", &|seat| {
                give(seat, Some(Grantee::Session(test_instance(INTRUDER))));
            }),
            ("it ended, and so has whoever gave it", &|seat| {
                seat.end_process(INTRUDER, &audit);
                seat.process_ended(TEST_GIVER);
            }),
        ];
        // Given to the next before its holder leaves, and only after, having been
        // left to nobody as it was told to go.
        for given_first in [true, false] {
            for (why, nobody_is_coming) in nobody_is_coming {
                let (seat, console) = registry_with_surface();
                seat.acquire_given(SEAT_PRIMARY, WM).expect("seat acquired");
                give(&seat, given_first.then_some(next));
                seat.release(SEAT_PRIMARY, WM, ReleaseSurface::Handover)
                    .expect("seat released");
                give(&seat, Some(next));
                console.write_output(b"a line").expect("written");
                seat.end_process(SeatOwner(11), &audit);
                assert_eq!(surface_of(console), Surface::Blank, "{why}");

                nobody_is_coming(&seat);
                assert!(shown(console), "{why}");
            }
        }
    }

    /// Between the end of one program given the screen and the giver's next word
    /// there is a gap too, and nothing shows in it.
    #[test]
    fn a_program_that_ends_untaken_leaves_the_screen_dark_for_its_giver() {
        let (seat, console) = registry_with_surface();
        let audit = TestSink::new();
        seat.acquire_given(SEAT_PRIMARY, WM).expect("seat acquired");
        seat.release(SEAT_PRIMARY, WM, ReleaseSurface::Handover)
            .expect("seat released");
        seat.end_process(WM, &audit);
        console.write_output(b"a line").expect("written");
        assert_eq!(surface_of(console), Surface::Blank);

        seat.acquire_given(SEAT_PRIMARY, INTRUDER)
            .expect("the next");
        assert_eq!(surface_of(console), Surface::Hidden);
    }

    /// The text console taking a cleared screen back ends the hand-over, for
    /// everyone who waits one out: the lease says the screen is text's, under the
    /// generation that ended, and only once.
    #[test]
    fn text_taking_the_screen_back_ends_the_hand_over() {
        let (seat, _) = registry_with_surface();
        let lease = || seat.boot_lease(&|_| ProcId::KERNEL);
        seat.acquire_given(SEAT_PRIMARY, WM).expect("seat acquired");
        let held = lease();
        seat.text_took_screen();
        assert_eq!(lease(), held, "a held screen is not text's to take");

        seat.release(SEAT_PRIMARY, WM, ReleaseSurface::Handover)
            .expect("seat released");
        let gap = lease();
        assert_eq!(gap.released_to(), Some(ReleaseSurface::Handover));
        seat.text_took_screen();
        let text = lease();
        assert_eq!(text.released_to(), Some(ReleaseSurface::Text));
        assert!(text.epoch() > gap.epoch(), "whoever waits is woken");
        seat.text_took_screen();
        assert_eq!(lease(), text);
    }

    /// The console knows somebody is coming before the screen is cleared for them,
    /// so a line written the instant it is waits as any other does.
    #[test]
    fn a_line_written_as_the_screen_is_cleared_waits_too() {
        let (seat, console) = registry_with_surface();
        console.heckled.store(true, Ordering::Relaxed);
        // Held through its login session, so that nobody was ever on the way.
        let holder = Claimant {
            owner: WM,
            instance: test_instance(WM),
            session: test_instance(SeatOwner(1)),
        };
        seat.give(
            SEAT_PRIMARY,
            TEST_GIVER,
            Some(Grantee::Session(holder.session)),
        )
        .expect("a live seat");
        seat.acquire(SEAT_PRIMARY, holder).expect("seat acquired");
        let next = Grantee::Process(test_instance(INTRUDER));
        seat.give(SEAT_PRIMARY, TEST_GIVER, Some(next))
            .expect("a live seat");
        seat.release(SEAT_PRIMARY, WM, ReleaseSurface::Handover)
            .expect("seat released");
        assert_eq!(surface_of(console), Surface::Blank);
    }

    /// A presenter that comes takes the screen with nothing of the gap on it, and
    /// what was written there is on the text screen once that is back.
    #[test]
    fn a_program_that_comes_finds_a_dark_screen_whatever_was_written_meanwhile() {
        let (seat, console) = registry_with_surface();
        seat.acquire_given(SEAT_PRIMARY, WM).expect("seat acquired");
        seat.give(
            SEAT_PRIMARY,
            TEST_GIVER,
            Some(Grantee::Process(test_instance(INTRUDER))),
        )
        .expect("a live seat");
        seat.release(SEAT_PRIMARY, WM, ReleaseSurface::Handover)
            .expect("seat released");
        console.write_output(b"a line").expect("written");
        let dark = console.screen.lock().1.clone();
        assert!(dark.iter().all(|&pixel| pixel == dark[0]));

        seat.acquire_given(SEAT_PRIMARY, INTRUDER).expect("it came");
        assert_eq!(surface_of(console), Surface::Hidden);
        assert_eq!(console.screen.lock().1, dark, "taking it lit nothing");

        seat.release(SEAT_PRIMARY, INTRUDER, ReleaseSurface::Text)
            .expect("seat released");
        assert!(shown(console));
        assert_ne!(console.screen.lock().1, dark, "the line is on it");
    }

    /// A handover is the outgoing owner's own clean exit and nothing else:
    /// an eviction and a dead owner's reclaim always hand the screen back
    /// to the text console, so a wedged or hostile presenter cannot leave
    /// the machine dark.
    #[test]
    fn only_a_clean_release_may_hand_the_screen_over_cleared() {
        let (seat, console) = registry_with_surface();
        let audit = TestSink::new();

        seat.acquire_given(SEAT_PRIMARY, WM).expect("seat acquired");
        assert_eq!(seat.revoke(SEAT_PRIMARY), Ok(WM));
        assert!(shown(console), "an eviction returns the screen");

        seat.acquire_given(SEAT_PRIMARY, WM).expect("reacquired");
        seat.end_process(WM, &audit);
        assert!(shown(console), "a dead owner's seat returns the screen");
    }

    /// A refused acquire changes nothing: the text console keeps the
    /// screen, so a second desktop failing to start cannot blank the one
    /// that is running (fail closed).
    #[test]
    fn a_refused_acquire_leaves_the_surface_where_it_was() {
        let (seat, console) = registry_with_surface();
        seat.acquire_given(SEAT_PRIMARY, WM).expect("seat acquired");
        assert_eq!(
            seat.acquire_given(SEAT_PRIMARY, INTRUDER),
            Err(Errno::SeatBusy)
        );
        assert!(!shown(console), "the live owner still holds the screen");

        seat.release(SEAT_PRIMARY, WM, ReleaseSurface::Text)
            .expect("seat released");
        assert_eq!(
            seat.release(SEAT_PRIMARY, INTRUDER, ReleaseSurface::Text),
            Err(Errno::SeatNotOwner)
        );
        assert!(
            shown(console),
            "a non-owner's refused release changes nothing"
        );
    }

    /// The dead-owner reclaim is what returns the user to the terminal
    /// they started the desktop from: a session killed, faulted, or
    /// force-quit never runs its own release, so task exit must free the
    /// seat and repaint the text screen.
    #[test]
    fn a_dead_owner_loses_the_seat_and_the_screen() {
        let (seat, console) = registry_with_surface();
        let audit = TestSink::new();
        seat.acquire_given(SEAT_PRIMARY, WM).expect("seat acquired");
        assert!(!shown(console));

        seat.end_process(WM, &audit);

        assert!(shown(console), "the terminal's screen comes back");
        assert!(
            seat.acquire_given(SEAT_PRIMARY, INTRUDER).is_ok(),
            "the seat is acquirable again, not wedged SeatBusy"
        );
        assert_eq!(reclaimed_count(&audit), 1);
    }

    /// Reclaiming a task that holds nothing is inert — task exit runs it
    /// for every dying task, so it must not disturb a live session's
    /// screen or emit a record.
    #[test]
    fn reclaiming_a_task_that_holds_nothing_is_inert() {
        let (seat, console) = registry_with_surface();
        let audit = TestSink::new();
        seat.acquire_given(SEAT_PRIMARY, WM).expect("seat acquired");

        seat.end_process(INTRUDER, &audit);

        assert!(!shown(console), "the live owner keeps the screen");
        assert_eq!(reclaimed_count(&audit), 0);
        assert_eq!(
            seat.acquire_given(SEAT_PRIMARY, INTRUDER),
            Err(Errno::SeatBusy)
        );
    }

    /// A pending eviction naming the dead task is cleared with it, so a
    /// later task that reuses the id cannot inherit a refusal it never
    /// earned.
    #[test]
    fn the_reclaim_clears_a_pending_eviction_naming_the_dead_task() {
        let (seat, _console) = registry_with_surface();
        let audit = TestSink::new();
        seat.acquire_given(SEAT_PRIMARY, WM).expect("seat acquired");
        assert_eq!(seat.revoke(SEAT_PRIMARY), Ok(WM));

        seat.end_process(WM, &audit);

        // The same task id acquires cleanly rather than meeting the stale
        // `SeatRevoked` marker its predecessor left, and the reclaim of a
        // revoked-but-unacknowledged lease is still recorded.
        assert_eq!(reclaimed_count(&audit), 1);
        assert!(seat.acquire_given(SEAT_PRIMARY, WM).is_ok());
    }

    /// Undrained records never outlive their lease: a keystroke typed at
    /// one session (a passphrase at a lock screen) must be unreadable by
    /// whoever takes the seat next, however the lease ended.
    #[test]
    fn a_lease_boundary_purges_the_input_channels() {
        let ends: [&dyn Fn(&SeatRegistry); 3] = [
            &|seat| {
                seat.release(SEAT_PRIMARY, WM, ReleaseSurface::Text)
                    .expect("released");
            },
            &|seat| {
                assert_eq!(seat.revoke(SEAT_PRIMARY), Ok(WM));
            },
            &|seat| {
                seat.end_process(WM, &TestSink::new());
            },
        ];
        for end_lease in ends {
            let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
            seat.acquire_given(SEAT_PRIMARY, WM).expect("seat acquired");
            seat.inject(SEAT_PRIMARY, press('s')).expect("keyed");
            seat.inject_pointer(
                SEAT_PRIMARY,
                PointerInput::MovedBy { dx: 3, dy: 4 },
                TEST_INJECTOR,
                Some(TEST_NOW_NS),
                TEST_WINDOW_NS,
                TEST_NOW_NS,
            )
            .expect("moved");
            seat.inject_touch(SEAT_PRIMARY, &touch_at(5))
                .expect("touched");

            end_lease(&seat);
            seat.acquire_given(SEAT_PRIMARY, INTRUDER)
                .expect("reacquired");

            let mut key = [0u8; KeyInput::WIRE_LEN];
            assert_eq!(
                seat.take(InputKind::Key, SEAT_PRIMARY, INTRUDER, &mut key),
                Ok(0),
                "the previous session's keystroke is gone"
            );
            let mut ptr = [0u8; TimedPointer::WIRE_LEN];
            assert_eq!(
                seat.take(InputKind::Pointer, SEAT_PRIMARY, INTRUDER, &mut ptr),
                Ok(0),
                "the previous session's pointer trail is gone"
            );
            let mut touch = [0u8; TouchFrame::WIRE_LEN];
            assert_eq!(
                seat.take(InputKind::Touch, SEAT_PRIMARY, INTRUDER, &mut touch),
                Ok(0),
                "the previous session's touches are gone"
            );
            assert!(!seat.input_ready(SEAT_PRIMARY, INTRUDER));
        }
    }

    /// The foreground switch validates its target against the installed
    /// console list and moves the surface with the input, so a typo can
    /// never strand a seat's pixels on a console that does not exist.
    #[test]
    fn switching_the_foreground_validates_and_moves_the_surface() {
        let (seat, console) = registry_with_surface();
        assert_eq!(
            seat.switch_foreground(SEAT_PRIMARY, ConsoleIndex(1)),
            Err(Errno::NotFound),
            "an unknown console fails closed"
        );
        assert!(shown(console));

        assert_eq!(
            seat.switch_foreground(SEAT_PRIMARY, ConsoleIndex(0)),
            Ok(())
        );
        assert!(shown(console));

        // A held seat keeps routing to its owner, so a switch underneath
        // it must not take the screen back from the live session.
        seat.acquire_given(SEAT_PRIMARY, WM).expect("seat acquired");
        assert_eq!(
            seat.switch_foreground(SEAT_PRIMARY, ConsoleIndex(0)),
            Ok(())
        );
        assert!(!shown(console), "the owner keeps the screen");
    }

    /// The kernel's text console paints the **boot** seat's surface, so a
    /// session that takes a discovery-created second head leaves the boot
    /// console painting its own screen.
    #[test]
    fn a_hotplug_seats_lease_leaves_the_boot_console_alone() {
        let (seat, console) = registry_with_surface();
        let second = attach(&seat, 42);
        assert_ne!(second, SEAT_PRIMARY);

        seat.acquire_given(second, WM)
            .expect("second head acquired");
        assert!(shown(console), "the boot console keeps its own screen");

        seat.release(second, WM, ReleaseSurface::Text)
            .expect("released");
        assert!(shown(console));
    }

    /// The `SeatInput` readiness probe: only "the lease is live and every
    /// desktop channel is empty" parks. Queued input, a released or
    /// revoked lease, a foreign observer, and a destroyed seat are all
    /// ready — the loss of the seat is itself the observable event.
    #[test]
    fn input_ready_reports_queued_records_and_lease_loss() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        seat.acquire_given(SEAT_PRIMARY, WM).expect("seat acquired");
        // Held, both channels empty: the owner parks.
        assert!(!seat.input_ready(SEAT_PRIMARY, WM));
        // A key record queues: ready until drained.
        assert_eq!(seat.inject(SEAT_PRIMARY, press('k')), Ok(KeyEdge::WIRE_LEN));
        assert!(seat.input_ready(SEAT_PRIMARY, WM));
        let mut buf = [0u8; KeyInput::WIRE_LEN];
        assert_eq!(
            seat.take(InputKind::Key, SEAT_PRIMARY, WM, &mut buf),
            Ok(KeyInput::WIRE_LEN)
        );
        assert!(!seat.input_ready(SEAT_PRIMARY, WM));
        // A pointer record queues through the sibling channel: also ready.
        assert_eq!(
            seat.inject_pointer(
                SEAT_PRIMARY,
                PointerInput::MovedBy { dx: 1, dy: 2 },
                TEST_INJECTOR,
                Some(TEST_NOW_NS),
                TEST_WINDOW_NS,
                TEST_NOW_NS
            ),
            Ok(PointerInput::WIRE_LEN)
        );
        assert!(seat.input_ready(SEAT_PRIMARY, WM));
        let mut pbuf = [0u8; TimedPointer::WIRE_LEN];
        assert_eq!(
            seat.take(InputKind::Pointer, SEAT_PRIMARY, WM, &mut pbuf),
            Ok(TimedPointer::WIRE_LEN)
        );
        assert!(!seat.input_ready(SEAT_PRIMARY, WM));
        // And a touch frame through the third.
        assert_eq!(
            seat.inject_touch(SEAT_PRIMARY, &touch_at(9)),
            Ok(TouchFrame::WIRE_LEN)
        );
        assert!(seat.input_ready(SEAT_PRIMARY, WM));
        let mut tbuf = [0u8; TouchFrame::WIRE_LEN];
        assert_eq!(
            seat.take(InputKind::Touch, SEAT_PRIMARY, WM, &mut tbuf),
            Ok(TouchFrame::WIRE_LEN)
        );
        assert!(!seat.input_ready(SEAT_PRIMARY, WM));
        // A task that is not the live owner never parks unwoken: it is
        // "ready" and its drain returns the typed refusal.
        assert!(seat.input_ready(SEAT_PRIMARY, INTRUDER));
        // Revocation is a readiness edge for the evicted owner.
        assert_eq!(seat.revoke(SEAT_PRIMARY), Ok(WM));
        assert!(seat.input_ready(SEAT_PRIMARY, WM));
        // An unknown seat is ready (the wait must not park forever on a
        // hot-removed display).
        assert!(seat.input_ready(999, WM));
    }

    #[test]
    fn a_fresh_registry_has_one_unowned_boot_seat() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        assert_eq!(seat.owner(SEAT_PRIMARY), None);
        // The inventory holds exactly the boot seat.
        let page = seat.records(0, 8).expect("a page");
        assert_eq!(page.len(), SeatRecord::WIRE_LEN);
        let record = SeatRecord::from_bytes(&page).expect("record decodes");
        assert_eq!(record.seat_id, SEAT_PRIMARY);
        assert!(!record.owned());
    }

    #[test]
    fn an_unowned_seat_encodes_a_press_to_the_text_sink() {
        // A leaked queue stands in for the video console's input queue.
        let queue = text_queue();
        let seat = SeatRegistry::new(queue);
        assert_eq!(seat.inject(SEAT_PRIMARY, press('a')), Ok(KeyEdge::WIRE_LEN));
        let mut buf = [0u8; 8];
        let n = queue.read(&mut buf).expect("queue read");
        assert_eq!(&buf[..n], b"a");
    }

    /// An unowned seat types a press into its text sink and nothing for a
    /// release or a modifier, and refuses none of them.
    #[test]
    fn an_unowned_seat_types_presses_alone() {
        let queue = text_queue();
        let seat = SeatRegistry::new(queue);
        let mut buf = [0u8; 8];
        for (edge, types) in [
            (edge(PhysicalKey::LEFT_SHIFT, true), &b""[..]),
            (press('a'), b"A"),
            (release('a'), b""),
            (edge(PhysicalKey::LEFT_SHIFT, false), b""),
            (press('a'), b"a"),
        ] {
            assert_eq!(seat.inject(SEAT_PRIMARY, edge), Ok(KeyEdge::WIRE_LEN));
            let n = queue.read(&mut buf).expect("queue read");
            assert_eq!(&buf[..n], types, "{edge:?}");
        }
    }

    /// A held seat relays every edge, a modifier's too, each carrying the
    /// modifiers it left held: the desktop needs no other modifier record.
    #[test]
    fn a_held_seat_relays_every_edge_with_the_modifiers_it_left() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        for edge in [
            edge(PhysicalKey::LEFT_SHIFT, true),
            press('a'),
            release('a'),
            edge(PhysicalKey::LEFT_SHIFT, false),
        ] {
            assert_eq!(seat.inject(SEAT_PRIMARY, edge), Ok(KeyEdge::WIRE_LEN));
        }
        let capital = Some(KeyValue::Char('A'));
        assert_eq!(
            keys_left(&seat, WM),
            [
                KeyInput::Pressed {
                    key: None,
                    modifiers: shift,
                    physical: PhysicalKey::LEFT_SHIFT,
                },
                KeyInput::Pressed {
                    key: capital,
                    modifiers: shift,
                    physical: letter('a'),
                },
                KeyInput::Released {
                    key: capital,
                    modifiers: shift,
                    physical: letter('a'),
                },
                KeyInput::Released {
                    key: None,
                    modifiers: Modifiers::default(),
                    physical: PhysicalKey::LEFT_SHIFT,
                },
            ]
        );
    }

    /// Every keyboard on a seat is read through one state, so a press of a
    /// key already down — a keyboard's own repeat, or the same key on a
    /// second keyboard — and a release of a key not down are no edge.
    #[test]
    fn a_seat_reads_a_repeat_and_an_unheld_release_as_nothing() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        seat.acquire_given(SEAT_PRIMARY, WM).expect("acquired");
        for edge in [
            release('q'),
            press('q'),
            press('q'),
            release('q'),
            release('q'),
        ] {
            assert_eq!(seat.inject(SEAT_PRIMARY, edge), Ok(KeyEdge::WIRE_LEN));
        }
        assert_eq!(
            keys_left(&seat, WM),
            [
                read_alone(letter('q'), true),
                read_alone(letter('q'), false)
            ]
        );
    }

    #[test]
    fn an_unowned_seat_with_no_injectable_sink_fails_closed() {
        // The NULL sink accepts no injected input: a press that would be
        // enqueued there surfaces `NotImplemented` rather than dropping it.
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        assert_eq!(
            seat.inject(SEAT_PRIMARY, press('a')),
            Err(Errno::NotImplemented)
        );
    }

    #[test]
    fn a_held_seat_routes_records_to_the_owner_drain() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        let lease = seat
            .acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        assert_eq!(lease.owner, WM);
        assert_eq!(lease.generation, 1);
        assert_eq!(seat.owner(SEAT_PRIMARY), Some(WM));
        let enter = PhysicalKey::from_usage(0x28).expect("a key");
        assert_eq!(
            seat.inject(SEAT_PRIMARY, edge(enter, true)),
            Ok(KeyEdge::WIRE_LEN)
        );
        let mut buf = [0u8; KeyInput::WIRE_LEN];
        let n = seat
            .take(InputKind::Key, SEAT_PRIMARY, WM, &mut buf)
            .expect("owner drains");
        assert_eq!(n, KeyInput::WIRE_LEN);
        assert_eq!(
            KeyInput::from_bytes(&buf),
            Ok(KeyInput::Pressed {
                key: Some(KeyValue::Named(NamedKeyCode::Enter)),
                modifiers: Modifiers::default(),
                physical: enter,
            })
        );
        // Drained: the channel is now empty.
        assert_eq!(seat.take(InputKind::Key, SEAT_PRIMARY, WM, &mut buf), Ok(0));
    }

    #[test]
    fn a_non_owner_cannot_drain_the_desktop_channel() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        assert_eq!(seat.inject(SEAT_PRIMARY, press('s')), Ok(KeyEdge::WIRE_LEN));
        let mut buf = [0u8; KeyInput::WIRE_LEN];
        // Neither another task nor a reader of an unowned channel may
        // siphon the owner's keystrokes; the record stays queued.
        assert_eq!(
            seat.take(InputKind::Key, SEAT_PRIMARY, INTRUDER, &mut buf),
            Err(Errno::SeatNotOwner)
        );
        assert_eq!(
            seat.take(InputKind::Key, SEAT_PRIMARY, WM, &mut buf)
                .expect("owner drains"),
            KeyInput::WIRE_LEN
        );
    }

    #[test]
    fn reading_an_unowned_seat_is_refused() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        let mut buf = [0u8; KeyInput::WIRE_LEN];
        assert_eq!(
            seat.take(InputKind::Key, SEAT_PRIMARY, WM, &mut buf),
            Err(Errno::SeatNotOwner)
        );
    }

    #[test]
    fn a_second_task_cannot_steal_a_held_seat() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        assert_eq!(
            seat.acquire_given(SEAT_PRIMARY, INTRUDER),
            Err(Errno::SeatBusy)
        );
        assert_eq!(seat.owner(SEAT_PRIMARY), Some(WM));
    }

    #[test]
    fn a_non_owner_cannot_release_a_held_seat() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        assert_eq!(
            seat.release(SEAT_PRIMARY, INTRUDER, ReleaseSurface::Text),
            Err(Errno::SeatNotOwner)
        );
        assert_eq!(seat.owner(SEAT_PRIMARY), Some(WM));
    }

    #[test]
    fn release_returns_input_to_the_text_sink() {
        let queue = text_queue();
        let seat = SeatRegistry::new(queue);
        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        // A press routed to the desktop channel while held.
        assert_eq!(seat.inject(SEAT_PRIMARY, press('x')), Ok(KeyEdge::WIRE_LEN));
        assert_eq!(seat.release(SEAT_PRIMARY, WM, ReleaseSurface::Text), Ok(()));
        assert_eq!(seat.owner(SEAT_PRIMARY), None);
        // Now the press routes to the text sink instead.
        assert_eq!(seat.inject(SEAT_PRIMARY, press('y')), Ok(KeyEdge::WIRE_LEN));
        let mut buf = [0u8; 8];
        let n = queue.read(&mut buf).expect("queue read");
        assert_eq!(&buf[..n], b"y");
    }

    #[test]
    fn first_delivery_latch_fires_exactly_once_per_kind() {
        // Each input kind's one-shot witness latch returns `true` on its
        // first call and `false` forever after, regardless of routing or
        // ownership — so the `key_inject` / `pointer_inject` handlers emit
        // one audit witness per kind and never one per event. The two
        // kinds latch independently: a delivered keystroke says nothing
        // about the pointer path.
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        assert!(seat.note_first_delivery(InputKind::Key));
        assert!(!seat.note_first_delivery(InputKind::Key));
        assert!(seat.note_first_delivery(InputKind::Pointer));
        assert!(!seat.note_first_delivery(InputKind::Pointer));
        assert!(!seat.note_first_delivery(InputKind::Key));
        assert!(seat.note_first_delivery(InputKind::Touch));
        assert!(!seat.note_first_delivery(InputKind::Touch));
        assert_eq!(InputKind::Touch.as_str(), "touch");
    }

    #[test]
    fn a_held_seat_routes_pointer_records_to_the_owner_drain() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        let record = PointerInput::MovedBy { dx: 40, dy: -8 };
        assert_eq!(
            seat.inject_pointer(
                SEAT_PRIMARY,
                record,
                TEST_INJECTOR,
                Some(TEST_NOW_NS),
                TEST_WINDOW_NS,
                TEST_NOW_NS
            ),
            Ok(PointerInput::WIRE_LEN)
        );
        let mut buf = [0u8; TimedPointer::WIRE_LEN];
        let n = seat
            .take(InputKind::Pointer, SEAT_PRIMARY, WM, &mut buf)
            .expect("owner drains");
        assert_eq!(n, TimedPointer::WIRE_LEN);
        assert_eq!(
            TimedPointer::from_bytes(&buf).map(|timed| timed.input),
            Ok(record)
        );
        // Drained: the channel is now empty.
        assert_eq!(
            seat.take(InputKind::Pointer, SEAT_PRIMARY, WM, &mut buf),
            Ok(0)
        );
    }

    #[test]
    fn an_unowned_seat_discards_pointer_records() {
        // With no desktop owner there is no pointer consumer: the record is
        // consumed and dropped — never routed to the text sink, never an
        // error the driver must special-case per event.
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        let record = PointerInput::MovedBy { dx: 1, dy: 2 };
        assert_eq!(
            seat.inject_pointer(
                SEAT_PRIMARY,
                record,
                TEST_INJECTOR,
                Some(TEST_NOW_NS),
                TEST_WINDOW_NS,
                TEST_NOW_NS
            ),
            Ok(PointerInput::WIRE_LEN)
        );
        // Acquiring afterwards finds an empty channel: the pre-ownership
        // record was not retained.
        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        let mut buf = [0u8; TimedPointer::WIRE_LEN];
        assert_eq!(
            seat.take(InputKind::Pointer, SEAT_PRIMARY, WM, &mut buf),
            Ok(0)
        );
    }

    #[test]
    fn a_non_owner_cannot_drain_the_pointer_channel() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        let record = PointerInput::MovedBy { dx: 3, dy: 4 };
        assert_eq!(
            seat.inject_pointer(
                SEAT_PRIMARY,
                record,
                TEST_INJECTOR,
                Some(TEST_NOW_NS),
                TEST_WINDOW_NS,
                TEST_NOW_NS
            ),
            Ok(PointerInput::WIRE_LEN)
        );
        let mut buf = [0u8; TimedPointer::WIRE_LEN];
        // Holding CAP_INPUT_READ alone is not enough: the drain is gated on
        // the live lease, so the record stays queued for the owner.
        assert_eq!(
            seat.take(InputKind::Pointer, SEAT_PRIMARY, INTRUDER, &mut buf),
            Err(Errno::SeatNotOwner)
        );
        assert_eq!(
            seat.take(InputKind::Pointer, SEAT_PRIMARY, WM, &mut buf)
                .expect("owner drains"),
            TimedPointer::WIRE_LEN
        );
    }

    #[test]
    fn reading_pointer_of_an_unowned_seat_is_refused() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        let mut buf = [0u8; TimedPointer::WIRE_LEN];
        assert_eq!(
            seat.take(InputKind::Pointer, SEAT_PRIMARY, WM, &mut buf),
            Err(Errno::SeatNotOwner)
        );
    }

    /// Inject `records` onto the boot seat, each at `TEST_NOW_NS` plus its
    /// index, so a fold's stamp is observable.
    fn inject_pointers(seat: &SeatRegistry, records: impl IntoIterator<Item = PointerInput>) {
        for (at, record) in (TEST_NOW_NS..).zip(records) {
            assert_eq!(
                seat.inject_pointer(
                    SEAT_PRIMARY,
                    record,
                    TEST_INJECTOR,
                    Some(at),
                    0,
                    TEST_NOW_NS
                ),
                Ok(PointerInput::WIRE_LEN)
            );
        }
    }

    /// Every timed pointer record `owner` can take off the boot seat.
    fn timed_left(seat: &SeatRegistry, owner: SeatOwner) -> alloc::vec::Vec<TimedPointer> {
        let mut buf = [0u8; TimedPointer::WIRE_LEN];
        let mut left = alloc::vec::Vec::new();
        while seat.take(InputKind::Pointer, SEAT_PRIMARY, owner, &mut buf)
            == Ok(TimedPointer::WIRE_LEN)
        {
            left.push(TimedPointer::from_bytes(&buf).expect("decodes"));
        }
        left
    }

    /// A full pointer channel folds motion, and scrolling, into its newest
    /// record of the same kind, stamped with the later time: no displacement
    /// is lost, only the samples between.
    #[test]
    fn a_full_pointer_channel_folds_motion_into_its_newest_record() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        let step = PointerInput::MovedBy { dx: 1, dy: -2 };
        let extra = 10;
        inject_pointers(&seat, (0..POINTER_CHANNEL_CAPACITY + extra).map(|_| step));
        let left = timed_left(&seat, WM);
        assert_eq!(left.len(), POINTER_CHANNEL_CAPACITY);
        assert!(left[..POINTER_CHANNEL_CAPACITY - 1]
            .iter()
            .all(|timed| timed.input == step));
        let folded = i32::try_from(extra + 1).expect("small");
        assert_eq!(
            left.last().copied(),
            Some(TimedPointer {
                input: PointerInput::MovedBy {
                    dx: folded,
                    dy: -2 * folded,
                },
                at_ns: TEST_NOW_NS
                    + u64::try_from(POINTER_CHANNEL_CAPACITY + extra - 1).expect("small"),
            })
        );

        let scroll = PointerInput::Scrolled { dx: 0, dy: 120 };
        inject_pointers(&seat, (0..=POINTER_CHANNEL_CAPACITY).map(|_| scroll));
        let left = timed_left(&seat, WM);
        assert_eq!(left.len(), POINTER_CHANNEL_CAPACITY);
        assert_eq!(
            left.last().map(|timed| timed.input),
            Some(PointerInput::Scrolled { dx: 0, dy: 240 })
        );
    }

    /// A full pointer channel keeps the slot of every button release it owes,
    /// refuses a press it could not also take the release of, and drops the
    /// motion it cannot fold into a button edge.
    #[test]
    fn a_full_pointer_channel_keeps_its_owed_button_releases() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        let step = PointerInput::MovedBy { dx: 1, dy: 0 };
        let secondary = PointerButtonCode::Secondary;
        inject_pointers(&seat, (0..POINTER_CHANNEL_CAPACITY - 2).map(|_| step));
        inject_pointers(
            &seat,
            [
                PRESS,
                step,
                PointerInput::Pressed(secondary),
                RELEASE,
                PointerInput::Released(secondary),
            ],
        );
        let left: alloc::vec::Vec<_> = timed_left(&seat, WM)
            .into_iter()
            .map(|timed| timed.input)
            .collect();
        let mut queued = alloc::vec![step; POINTER_CHANNEL_CAPACITY - 2];
        queued.extend([PRESS, RELEASE]);
        assert_eq!(left, queued);
    }

    #[test]
    fn pointer_and_keyboard_channels_are_independent() {
        // One seat's two channels never bleed into each other: a key record
        // is only ever drained by `read_key`, a pointer record only by
        // `read_pointer`.
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        assert_eq!(seat.inject(SEAT_PRIMARY, press('k')), Ok(KeyEdge::WIRE_LEN));
        let mut buf = [0u8; TimedPointer::WIRE_LEN];
        assert_eq!(
            seat.take(InputKind::Pointer, SEAT_PRIMARY, WM, &mut buf),
            Ok(0)
        );
        assert_eq!(
            seat.take(InputKind::Key, SEAT_PRIMARY, WM, &mut buf),
            Ok(KeyInput::WIRE_LEN)
        );
    }

    #[test]
    fn a_held_seat_queues_touch_frames_for_its_owner_alone() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        // Unowned: the frame is consumed and gone.
        assert_eq!(
            seat.inject_touch(SEAT_PRIMARY, &touch_at(1)),
            Ok(TouchFrame::WIRE_LEN)
        );
        let mut buf = [0u8; TouchFrame::WIRE_LEN];
        assert_eq!(
            seat.take(InputKind::Touch, SEAT_PRIMARY, WM, &mut buf),
            Err(Errno::SeatNotOwner)
        );
        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        assert_eq!(
            seat.take(InputKind::Touch, SEAT_PRIMARY, WM, &mut buf),
            Ok(0)
        );
        let frame = touch_at(2);
        assert_eq!(
            seat.inject_touch(SEAT_PRIMARY, &frame),
            Ok(TouchFrame::WIRE_LEN)
        );
        assert_eq!(
            seat.take(InputKind::Touch, SEAT_PRIMARY, INTRUDER, &mut buf),
            Err(Errno::SeatNotOwner),
            "the frame stays queued for the owner"
        );
        assert_eq!(
            seat.take(InputKind::Touch, SEAT_PRIMARY, WM, &mut buf),
            Ok(TouchFrame::WIRE_LEN)
        );
        assert_eq!(TouchFrame::from_bytes(&buf), Ok(frame));
        assert_eq!(
            seat.inject_touch(999, &frame),
            Err(Errno::NotFound),
            "an unknown seat fails closed"
        );
    }

    #[test]
    fn touch_channel_drops_the_oldest_frame_on_overflow() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        for x in 0..=TOUCH_CHANNEL_CAPACITY {
            seat.inject_touch(SEAT_PRIMARY, &touch_at(u16::try_from(x).unwrap()))
                .expect("queued");
        }
        let mut buf = [0u8; TouchFrame::WIRE_LEN];
        assert_eq!(
            seat.take(InputKind::Touch, SEAT_PRIMARY, WM, &mut buf),
            Ok(TouchFrame::WIRE_LEN)
        );
        assert_eq!(TouchFrame::from_bytes(&buf), Ok(touch_at(1)));
        // The touch channel never answers a pointer or key drain.
        assert_eq!(
            seat.take(
                InputKind::Pointer,
                SEAT_PRIMARY,
                WM,
                &mut buf[..TimedPointer::WIRE_LEN]
            ),
            Ok(0)
        );
    }

    /// A full keyboard channel refuses a new press, and then its release,
    /// rather than displacing a record the desktop has yet to read.
    #[test]
    fn a_full_keyboard_channel_refuses_a_press_and_its_release() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        let taps = KEYBOARD_CHANNEL_CAPACITY / 2;
        for i in 0..=taps {
            for pressed in [true, false] {
                assert_eq!(
                    seat.inject(SEAT_PRIMARY, edge(plain_key(i), pressed)),
                    Ok(KeyEdge::WIRE_LEN)
                );
            }
        }
        let queued: alloc::vec::Vec<_> = (0..taps)
            .flat_map(|i| {
                [
                    read_alone(plain_key(i), true),
                    read_alone(plain_key(i), false),
                ]
            })
            .collect();
        assert_eq!(
            keys_left(&seat, WM),
            queued,
            "the last tap is refused whole"
        );
    }

    /// A full keyboard channel still takes the release of every press it
    /// queued, so no key the desktop saw go down stays down.
    #[test]
    fn a_full_keyboard_channel_takes_every_owed_release() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        let held = KEYBOARD_CHANNEL_CAPACITY / 2;
        for i in 0..=held {
            assert_eq!(
                seat.inject(SEAT_PRIMARY, edge(plain_key(i), true)),
                Ok(KeyEdge::WIRE_LEN)
            );
        }
        for i in 0..=held {
            assert_eq!(
                seat.inject(SEAT_PRIMARY, edge(plain_key(i), false)),
                Ok(KeyEdge::WIRE_LEN)
            );
        }
        let presses = (0..held).map(|i| read_alone(plain_key(i), true));
        let releases = (0..held).map(|i| read_alone(plain_key(i), false));
        assert_eq!(
            keys_left(&seat, WM),
            presses.chain(releases).collect::<alloc::vec::Vec<_>>(),
            "the press with no room, and its release, are refused"
        );
    }

    /// A key that went down while the text console had the seat comes up
    /// unseen by the desktop that took the seat meanwhile.
    #[test]
    fn a_release_whose_press_went_elsewhere_is_not_queued() {
        let queue = text_queue();
        let seat = SeatRegistry::new(queue);
        assert_eq!(seat.inject(SEAT_PRIMARY, press('h')), Ok(KeyEdge::WIRE_LEN));
        seat.acquire_given(SEAT_PRIMARY, WM).expect("acquired");
        assert_eq!(
            seat.inject(SEAT_PRIMARY, release('h')),
            Ok(KeyEdge::WIRE_LEN)
        );
        assert_eq!(keys_left(&seat, WM), []);
    }

    /// Every key record `owner` can take off the boot seat, oldest first.
    fn keys_left(seat: &SeatRegistry, owner: SeatOwner) -> alloc::vec::Vec<KeyInput> {
        let mut buf = [0u8; KeyInput::WIRE_LEN];
        let mut left = alloc::vec::Vec::new();
        while seat.take(InputKind::Key, SEAT_PRIMARY, owner, &mut buf) == Ok(KeyInput::WIRE_LEN) {
            left.push(KeyInput::from_bytes(&buf).expect("valid record"));
        }
        left
    }

    /// A record its reader's buffer refuses stays first, ahead of what
    /// arrived meanwhile, and is delivered once.
    ///
    /// Regression: the record was taken before the copy and put back only if
    /// the channel had room, so one that filled meanwhile lost it.
    #[test]
    fn a_record_its_reader_refuses_stays_first() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        seat.acquire_given(SEAT_PRIMARY, WM).expect("acquired");
        let taps = KEYBOARD_CHANNEL_CAPACITY / 2;
        let tap = |i: usize| {
            for pressed in [true, false] {
                assert!(seat
                    .inject(SEAT_PRIMARY, edge(plain_key(i), pressed))
                    .is_ok());
            }
        };
        for i in 0..taps - 1 {
            tap(i);
        }
        assert_eq!(
            seat.read_with(SEAT_PRIMARY, WM, InputKind::Key, &mut |_| false),
            Ok(true)
        );
        tap(taps - 1);
        let all: alloc::vec::Vec<_> = (0..taps)
            .flat_map(|i| {
                [
                    read_alone(plain_key(i), true),
                    read_alone(plain_key(i), false),
                ]
            })
            .collect();
        assert_eq!(keys_left(&seat, WM), all);
    }

    /// A record left by a refused read goes with its lease: the next lease —
    /// even the same owner's — never receives input from an earlier one.
    #[test]
    fn a_record_left_by_a_refused_read_goes_with_its_lease() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        seat.acquire_given(SEAT_PRIMARY, WM).expect("acquired");
        assert!(seat.inject(SEAT_PRIMARY, press('s')).is_ok());
        assert_eq!(
            seat.read_with(SEAT_PRIMARY, WM, InputKind::Key, &mut |_| false),
            Ok(true)
        );
        seat.release(SEAT_PRIMARY, WM, ReleaseSurface::Text)
            .expect("released");
        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("acquired again");
        assert!(seat.inject(SEAT_PRIMARY, press('t')).is_ok());
        assert_eq!(keys_left(&seat, WM), [typed('t')]);
    }

    #[test]
    fn revoke_evicts_the_owner_and_returns_input_to_text() {
        let queue = text_queue();
        let seat = SeatRegistry::new(queue);
        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        assert_eq!(seat.revoke(SEAT_PRIMARY), Ok(WM));
        assert_eq!(seat.owner(SEAT_PRIMARY), None);
        // The evicted owner's next drain observes the distinct refusal, and
        // only once; afterwards it is a plain non-owner.
        let mut buf = [0u8; KeyInput::WIRE_LEN];
        assert_eq!(
            seat.take(InputKind::Key, SEAT_PRIMARY, WM, &mut buf),
            Err(Errno::SeatRevoked)
        );
        // Input routes to the text foreground, never a stale desktop channel.
        assert_eq!(seat.inject(SEAT_PRIMARY, press('z')), Ok(KeyEdge::WIRE_LEN));
        let mut text = [0u8; 8];
        let n = queue.read(&mut text).expect("queue read");
        assert_eq!(&text[..n], b"z");
    }

    #[test]
    fn revoking_an_unowned_seat_is_refused() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        assert_eq!(seat.revoke(SEAT_PRIMARY), Err(Errno::SeatNotOwner));
    }

    #[test]
    fn switch_foreground_retargets_the_text_sink_route() {
        // Three installed consoles, because the registry validates the
        // target against the list whose surface it hands over.
        let devices: &'static [ConsoleDevice] =
            crate::forever(Box::new([(); 3].map(|()| {
                ConsoleDevice::new(&crate::console::NULL_CONSOLE, &NULL_CONSOLE_READ)
            })));
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT).with_consoles(devices);
        assert_eq!(
            seat.switch_foreground(SEAT_PRIMARY, ConsoleIndex(2)),
            Ok(())
        );
        let record = seat.record(SEAT_PRIMARY).expect("boot seat exists");
        assert_eq!(record.foreground_console, 2);

        // Past the end of the list fails closed and leaves the foreground
        // where it was — never a seat routed at a console that is not there.
        assert_eq!(
            seat.switch_foreground(SEAT_PRIMARY, ConsoleIndex(3)),
            Err(Errno::NotFound)
        );
        let record = seat.record(SEAT_PRIMARY).expect("boot seat exists");
        assert_eq!(record.foreground_console, 2);
    }

    #[test]
    fn record_reports_the_live_lease_and_generation() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        let fresh = seat.record(SEAT_PRIMARY).expect("boot seat exists");
        assert_eq!(fresh.seat_id, 0);
        assert!(!fresh.owned());
        assert_eq!(fresh.owner(), None);
        assert_eq!(fresh.generation, 0);

        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        let held = seat.record(SEAT_PRIMARY).expect("boot seat exists");
        assert!(held.owned());
        assert_eq!(held.owner(), Some(WM.0));
        assert_eq!(held.generation, 1);

        seat.revoke(SEAT_PRIMARY).expect("held seat revokes");
        let revoked = seat.record(SEAT_PRIMARY).expect("boot seat exists");
        assert!(!revoked.owned());
        assert_eq!(revoked.owner_task, 0);
        assert_eq!(revoked.generation, 1);
    }

    /// The abi-facing lease handle for `owner` under `generation` on the
    /// primary seat.
    fn handle(owner: SeatOwner, generation: u64) -> SeatLease {
        SeatLease {
            seat_id: SEAT_PRIMARY,
            owner_task: owner.0,
            generation,
        }
    }

    #[test]
    fn present_gate_admits_only_the_live_lease() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        let lease = seat
            .acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        assert_eq!(
            seat.present_gate(handle(WM, lease.generation))
                .check_present(),
            Ok(())
        );
        // A handle naming another task, a stale generation, or a seat that
        // does not exist is refused before any scanout.
        assert_eq!(
            seat.present_gate(handle(INTRUDER, lease.generation))
                .check_present(),
            Err(DriverError::PermissionDenied)
        );
        assert_eq!(
            seat.present_gate(handle(WM, lease.generation + 1))
                .check_present(),
            Err(DriverError::PermissionDenied)
        );
        let mut foreign = handle(WM, lease.generation);
        foreign.seat_id = 7;
        assert_eq!(
            seat.present_gate(foreign).check_present(),
            Err(DriverError::PermissionDenied)
        );
    }

    #[test]
    fn present_gate_refuses_a_revoked_lease_distinctly() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        let lease = seat
            .acquire_given(SEAT_PRIMARY, WM)
            .expect("fresh seat is acquirable");
        let gate_handle = handle(WM, lease.generation);
        seat.revoke(SEAT_PRIMARY).expect("held seat revokes");
        // The gate re-reads the live lease on every call: the very next
        // present after the revoke is refused, and the evicted client sees
        // the distinct refusal so it learns it lost the seat.
        assert_eq!(
            seat.present_gate(gate_handle).check_present(),
            Err(DriverError::SeatRevoked)
        );
        // The new foreground's fresh lease presents; the stale pre-revoke
        // handle stays dead even though its owner may reacquire later.
        let fresh = seat
            .acquire_given(SEAT_PRIMARY, INTRUDER)
            .expect("revoked seat is acquirable");
        assert_eq!(
            seat.present_gate(handle(INTRUDER, fresh.generation))
                .check_present(),
            Ok(())
        );
        assert_eq!(
            seat.present_gate(gate_handle).check_present(),
            Err(DriverError::PermissionDenied)
        );
    }

    #[test]
    fn every_seat_operation_fails_closed_for_an_unknown_seat() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        let mut buf = [0u8; KeyInput::WIRE_LEN];
        assert_eq!(seat.acquire_given(42, WM), Err(Errno::NotFound));
        assert_eq!(
            seat.release(42, WM, ReleaseSurface::Text),
            Err(Errno::NotFound)
        );
        assert_eq!(seat.inject(42, press('a')), Err(Errno::NotFound));
        assert_eq!(
            seat.take(InputKind::Key, 42, WM, &mut buf),
            Err(Errno::NotFound)
        );
        assert_eq!(
            seat.switch_foreground(42, ConsoleIndex(0)),
            Err(Errno::NotFound)
        );
        assert_eq!(seat.revoke(42), Err(Errno::NotFound));
        assert_eq!(seat.owner(42), None);
        assert_eq!(seat.record(42), None);
    }

    #[test]
    fn a_refused_reservation_holds_nothing() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        let made = crate::test_alloc::past_each_refusal(&Err(Errno::OutOfMemory), || {
            seat.reserve_display()
                .map(|reservation| reservation.attach(5))
        });
        assert_eq!(made, Ok(1), "no refused reservation spent an id");
        assert_eq!(seat.hotplug.lock().reserved, 0, "nor kept any room");
        assert_eq!(
            seat.records(0, 8).expect("a page").len(),
            2 * SeatRecord::WIRE_LEN
        );
    }

    #[test]
    fn every_reservation_keeps_room_so_no_attach_allocates() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        // More than a fresh vector's first allocation holds.
        let reservations: alloc::vec::Vec<_> = (0..9)
            .map(|_| seat.reserve_display().expect("the seat is reserved"))
            .collect();
        {
            let hotplug = seat.hotplug.lock();
            assert!(hotplug.seats.capacity() - hotplug.seats.len() >= hotplug.reserved);
        }
        let mut attached = [0; 9];
        crate::test_alloc::refuse_allocations_on_current_thread(true);
        for ((id, node), reservation) in attached.iter_mut().zip(10..).zip(reservations) {
            *id = reservation.attach(node);
        }
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        assert_eq!(attached, [1, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(seat.hotplug.lock().reserved, 0);
    }

    #[test]
    fn a_seat_page_the_heap_refuses_is_answered() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        let page =
            crate::test_alloc::past_each_refusal(&Err(Errno::OutOfMemory), || seat.records(0, 8));
        assert_eq!(page.map(|bytes| bytes.len()), Ok(SeatRecord::WIRE_LEN));
    }

    #[test]
    fn an_unattached_reservation_returns_its_room() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        let first = attach(&seat, 5);
        drop(seat.reserve_display().expect("the seat is reserved"));
        assert_eq!(attach(&seat, 5), first, "a node keeps the seat it has");
        assert_eq!(seat.hotplug.lock().reserved, 0);
        assert_eq!(
            seat.records(0, 8).expect("a page").len(),
            2 * SeatRecord::WIRE_LEN
        );
    }

    /// A slot is built on the heap, so a stack smaller than one still makes a
    /// seat; staging it there overflows the thread and aborts the run.
    #[test]
    fn a_seat_is_made_on_a_stack_smaller_than_its_slot() {
        let seat: &'static SeatRegistry =
            crate::forever(Box::new(SeatRegistry::new(&NULL_CONSOLE_INPUT)));
        let made = std::thread::Builder::new()
            .stack_size(HOTPLUG_SLOT_BYTES)
            .spawn(move || {
                seat.reserve_display()
                    .map(|reservation| reservation.attach(5))
            })
            .expect("the thread starts")
            .join()
            .expect("the thread returns");
        assert_eq!(made, Ok(1));
    }

    #[test]
    fn attaching_displays_mints_new_independent_seats_idempotently() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        let first = attach(&seat, 5);
        let second = attach(&seat, 9);
        assert_eq!(first, 1, "ids are minted past the boot seat");
        assert_eq!(second, 2, "ids are monotonic");
        // A re-publish of the same node keeps its seat, never a duplicate.
        assert_eq!(attach(&seat, 5), first);
        // The inventory pages all three, boot seat first.
        let page = seat.records(0, 8).expect("a page");
        assert_eq!(page.len(), 3 * SeatRecord::WIRE_LEN);
        let ids: alloc::vec::Vec<u64> = page
            .chunks(SeatRecord::WIRE_LEN)
            .map(|chunk| {
                SeatRecord::from_bytes(chunk)
                    .expect("record decodes")
                    .seat_id
            })
            .collect();
        assert_eq!(ids, alloc::vec![SEAT_PRIMARY, first, second]);
    }

    #[test]
    fn records_page_by_whole_record_offset() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        let first = attach(&seat, 5);
        // A window smaller than the set returns whole leading records; an
        // offset addresses the tail; past-the-end is the empty terminator.
        assert_eq!(
            seat.records(0, 1).expect("a page").len(),
            SeatRecord::WIRE_LEN
        );
        let tail = seat.records(1, 8).expect("a page");
        assert_eq!(tail.len(), SeatRecord::WIRE_LEN);
        let record = SeatRecord::from_bytes(&tail).expect("record decodes");
        assert_eq!(record.seat_id, first);
        assert!(seat.records(2, 8).expect("a page").is_empty());
        assert!(seat.records(0, 0).expect("a page").is_empty());
        assert!(seat.records(u64::MAX, 8).expect("a page").is_empty());
    }

    #[test]
    fn two_seats_route_input_to_their_own_owners_independently() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        let second = attach(&seat, 5);
        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("boot seat is acquirable");
        seat.acquire_given(second, INTRUDER)
            .expect("hotplug seat is acquirable by another owner");
        // Each seat's records land on its own channel…
        assert_eq!(seat.inject(SEAT_PRIMARY, press('a')), Ok(KeyEdge::WIRE_LEN));
        assert_eq!(seat.inject(second, press('b')), Ok(KeyEdge::WIRE_LEN));
        // …and only that seat's owner drains it: one seat's owner is a
        // plain non-owner on the other, so no cross-seat siphoning.
        let mut buf = [0u8; KeyInput::WIRE_LEN];
        assert_eq!(
            seat.take(InputKind::Key, SEAT_PRIMARY, INTRUDER, &mut buf),
            Err(Errno::SeatNotOwner)
        );
        assert_eq!(
            seat.take(InputKind::Key, second, WM, &mut buf),
            Err(Errno::SeatNotOwner)
        );
        seat.take(InputKind::Key, SEAT_PRIMARY, WM, &mut buf)
            .expect("boot-seat owner drains");
        assert_eq!(KeyInput::from_bytes(&buf), Ok(typed('a')));
        seat.take(InputKind::Key, second, INTRUDER, &mut buf)
            .expect("hotplug-seat owner drains");
        assert_eq!(KeyInput::from_bytes(&buf), Ok(typed('b')));
        // Each drain emptied only its own seat's channel.
        assert_eq!(seat.take(InputKind::Key, SEAT_PRIMARY, WM, &mut buf), Ok(0));
        assert_eq!(seat.take(InputKind::Key, second, INTRUDER, &mut buf), Ok(0));
    }

    #[test]
    fn revoking_one_seat_leaves_the_other_held() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        let second = attach(&seat, 5);
        seat.acquire_given(SEAT_PRIMARY, WM)
            .expect("boot seat is acquirable");
        seat.acquire_given(second, INTRUDER)
            .expect("hotplug seat is acquirable");
        assert_eq!(seat.revoke(second), Ok(INTRUDER));
        // The revoked seat's evicted owner observes the loss; the boot
        // seat's lease is untouched.
        let mut buf = [0u8; KeyInput::WIRE_LEN];
        assert_eq!(
            seat.take(InputKind::Key, second, INTRUDER, &mut buf),
            Err(Errno::SeatRevoked)
        );
        assert_eq!(seat.owner(SEAT_PRIMARY), Some(WM));
        assert_eq!(seat.take(InputKind::Key, SEAT_PRIMARY, WM, &mut buf), Ok(0));
    }

    #[test]
    fn detaching_a_display_destroys_its_seat() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        let second = attach(&seat, 5);
        let lease = seat
            .acquire_given(second, WM)
            .expect("hotplug seat is acquirable");
        let mut gate_handle = handle(WM, lease.generation);
        gate_handle.seat_id = second;
        assert_eq!(seat.present_gate(gate_handle).check_present(), Ok(()));

        assert_eq!(seat.detach_display(5), Some((second, Some(WM))));
        // Every operation naming the dead seat fails closed, including the
        // still-held present handle — unplugging the display ends the
        // lease's authority immediately.
        assert_eq!(seat.acquire_given(second, WM), Err(Errno::NotFound));
        assert_eq!(seat.owner(second), None);
        assert_eq!(
            seat.present_gate(gate_handle).check_present(),
            Err(DriverError::PermissionDenied)
        );
        // The inventory shrinks back to the boot seat; a second detach of
        // the vanished node reports nothing to destroy.
        assert_eq!(
            seat.records(0, 8).expect("a page").len(),
            SeatRecord::WIRE_LEN
        );
        assert_eq!(seat.detach_display(5), None);
    }

    #[test]
    fn seat_ids_are_never_reused_after_a_destroy() {
        let seat = SeatRegistry::new(&NULL_CONSOLE_INPUT);
        let first = attach(&seat, 5);
        assert_eq!(seat.detach_display(5), Some((first, None)));
        // A later display — even the same node replugged — mints a fresh
        // id, so a stale lease or record can never alias the new seat.
        let replugged = attach(&seat, 5);
        assert!(replugged > first);
    }

    #[test]
    fn seat_errno_maps_every_refusal_onto_its_abi_code() {
        assert_eq!(seat_errno(SeatError::NotGiven), Errno::PermissionDenied);
        assert_eq!(seat_errno(SeatError::SeatBusy), Errno::SeatBusy);
        assert_eq!(seat_errno(SeatError::AlreadyOwner), Errno::AlreadyExists);
        assert_eq!(seat_errno(SeatError::NotOwner), Errno::SeatNotOwner);
        assert_eq!(seat_errno(SeatError::SeatUnowned), Errno::SeatNotOwner);
        assert_eq!(seat_errno(SeatError::SeatRevoked), Errno::SeatRevoked);
    }
}
