//! [`IrqTable`] — kernel IRQ binding table and per-handle ready
//! flag.
//!
//! See the crate-level docs for the design rationale; this module
//! is the implementation.

use alloc::boxed::Box;
use alloc::vec::Vec;

use tairix_abi::sysinfo::{IrqRecord, IRQ_FLAG_QUARANTINED};
use tairix_abi::{Errno, IrqHandle, NANOS_PER_SEC_U64};
use tairix_collections::HashMap;
use tairix_hash::BuildFastHash;
use tairix_inline::ArrayVec;
use tairix_kernel_sec::ProcessId;
use tairix_sync::{OnceCell, RwLock};

use crate::error::{ActivationError, IrqError, MaskError};
use crate::loom_compat::{fence, AtomicBool, AtomicU32, AtomicU64, Ordering};

/// One row in [`IrqTable`].
///
/// Public so kernel/core's `irq_release` audit emission can read
/// the bound owner; otherwise opaque.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct IrqEntry {
    /// Handle minted at [`IrqTable::bind`] time.
    pub handle: IrqHandle,
    /// The **process** that owns this binding.
    ///
    /// Process-scoped, not per-thread: a driver's interrupt binding is a
    /// process resource like an open file, so any thread of the owning
    /// process may wait on it and the binding outlives the particular thread
    /// that made it. The forgery check in [`IrqTable::try_wait_step`] compares
    /// against this, so a *different* process can never wait on the line.
    pub owner: ProcessId,
    /// Architecture-defined IRQ line. Stable for the lifetime of
    /// the binding.
    pub line: u32,
}

/// Controller-mask seam.
///
/// The production [`IrqTable::fire`] path calls
/// [`Self::mask`] before it advances the line's fire count — the
/// load-bearing safety property of the user-space IRQ contract
/// (`docs/src/security/irq.md`). Architecture ports without a
/// programmable controller return [`MaskError::Unsupported`].
pub trait IrqController {
    /// Mask `line` at the controller. Must complete before
    /// [`IrqTable::fire`] advances the line's fire count.
    ///
    /// # Errors
    ///
    /// * [`MaskError::Unsupported`] if the architecture has no
    ///   programmable interrupt controller wired in this build.
    /// * [`MaskError::OutOfRange`] if `line` exceeds the
    ///   controller's addressable range.
    fn mask(&self, line: u32) -> Result<(), MaskError>;

    /// Route `line` to a waiting CPU and unmask it so the next device
    /// interrupt on it is delivered.
    ///
    /// [`IrqTable::fire`] masks a line before a waiter observes the wake
    /// (mask-before-wake, `docs/src/security/irq.md`), so once a driver has
    /// drained the completion the line must be re-enabled for the next one.
    /// A user-space interrupt-driven driver cannot touch the controller, so
    /// the `irq_wait` park path re-arms the bound line through this method on
    /// the driver's behalf (no ambient hardware access). It
    /// is idempotent: re-routing an already-routed line and clearing an
    /// already-clear mask are both no-ops.
    ///
    /// The default is a no-op for controllers without a programmable unmask
    /// (placeholders, mask-only test doubles, or ports with no interrupt-driven
    /// user-space driver consumer yet, no interface ahead of a caller).
    /// The aarch64 `GicIrqController` overrides it to route the line to the
    /// boot CPU and clear its enable bit, which is what the user-space
    /// virtio-input keyboard driver's `irq_wait` park path drives.
    ///
    /// # Errors
    ///
    /// * [`MaskError::Unsupported`] if the architecture has no programmable
    ///   controller wired in this build.
    /// * [`MaskError::OutOfRange`] if `line` exceeds the controller's range.
    fn rearm(&self, line: u32) -> Result<(), MaskError> {
        let _ = line;
        Ok(())
    }

    /// Give `line` what it needs to deliver before it is first bound: on a
    /// vectored controller, a vector of its own. Idempotent, and the default
    /// for a controller whose every line is routed already.
    ///
    /// # Errors
    ///
    /// * [`ActivationError::OutOfRange`] if `line` exceeds the controller's range.
    /// * [`ActivationError::Exhausted`] if no vector is left to give it.
    /// * [`ActivationError::Unroutable`] if nothing it raises could reach a CPU.
    fn activate(&self, line: u32) -> Result<(), ActivationError> {
        let _ = line;
        Ok(())
    }

    /// Make `line` signal by `trigger` before it is first unmasked. The
    /// default is a controller whose lines all signal by level.
    ///
    /// # Errors
    ///
    /// * [`MaskError::Unsupported`] for a trigger the controller cannot give
    ///   the line now.
    /// * [`MaskError::OutOfRange`] if `line` exceeds the controller's range.
    fn set_trigger(&self, line: u32, trigger: Trigger) -> Result<(), MaskError> {
        let _ = line;
        match trigger {
            Trigger::Level => Ok(()),
            Trigger::Edge => Err(MaskError::Unsupported),
        }
    }

    /// What `line` is doing at the controller now, or [`None`] where the
    /// controller cannot read it back. Lets a wait whose device has gone
    /// quiet tell a raise left undelivered from one never made.
    fn line_state(&self, line: u32) -> Option<LineState> {
        let _ = line;
        None
    }
}

/// A line as its controller holds it ([`IrqController::line_state`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct LineState {
    /// Raised and not yet taken by any CPU.
    pub pending: bool,
    /// Taken by a CPU that has not completed it.
    pub active: bool,
    /// Unmasked, so a pending raise can reach a CPU.
    pub enabled: bool,
    /// The dense id of the CPU the line is routed to, where the controller
    /// routes it to one.
    pub target: Option<u32>,
}

/// How a wired line signals its device's interrupt.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Trigger {
    /// Asserted until the device is serviced.
    Level,
    /// By a pulse, which the controller must latch while the line is masked.
    Edge,
}

/// One device's hold on its interrupt line, which the kernel reads and closes
/// itself (`HwResourceKind::IrqGate`).
///
/// It is what lets a driver's device share a line a kernel service binds. It
/// sits in the driver's own register window, so the driver can open it again:
/// the kernel shuts it on every fire until the driver is told, and ends the
/// driver of a device that goes on storming the line.
pub trait Gate: Send + Sync {
    /// Whether the device is asserting its line now.
    fn raised(&self) -> bool;

    /// Stop the device asserting its line, the write having reached the
    /// device when this returns.
    fn shut(&self);
}

/// A node whose driver may join a line a kernel service binds, its device's
/// hold on that line, and the storms charged to it.
pub struct Sharer {
    /// The node, as the hardware tree numbers it.
    pub node: u32,
    /// Its device's hold on the line.
    pub gate: Box<dyn Gate>,
    /// Storms charged to it since [`Self::struck_ns`].
    strikes: u32,
    /// When its run of [`Self::strikes`] began.
    struck_ns: u64,
}

impl Sharer {
    /// `node`, whose device holds its line through `gate`.
    #[must_use]
    pub fn new(node: u32, gate: Box<dyn Gate>) -> Self {
        Self {
            node,
            gate,
            strikes: 0,
            struck_ns: 0,
        }
    }

    /// Charge it a storm at `now`, answering whether that is its [`STRIKES`]th,
    /// from which its count begins again.
    fn strike(&mut self, now: u64) -> bool {
        if now.saturating_sub(self.struck_ns) >= STRIKE_WINDOW_NS {
            self.strikes = 0;
        }
        if self.strikes == 0 {
            self.struck_ns = now;
        }
        self.strikes = (self.strikes + 1) % STRIKES;
        self.strikes == 0
    }
}

impl core::fmt::Debug for Sharer {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Sharer")
            .field("node", &self.node)
            .finish_non_exhaustive()
    }
}

/// How long a driver sharing a kernel service's line may leave its own
/// device's interrupt unserviced, the line masked meanwhile, before the kernel
/// silences the device: long enough to take the fire and turn the interrupt
/// off, which is all it must do before it waits again.
pub const SHARE_HOLD_NS: u64 = NANOS_PER_SEC_U64 / 50;

/// Storms a device sharing a kernel service's line may be charged within
/// [`STRIKE_WINDOW_NS`] of the first before the kernel ends its driver: one
/// that storms again after the kernel silenced it was turned back on.
pub const STRIKES: u32 = 3;

/// The span [`STRIKES`] are counted over.
pub const STRIKE_WINDOW_NS: u64 = 10 * NANOS_PER_SEC_U64;

/// What [`IrqTable::settle_shared`] did before a binding's park.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Settled {
    /// The sharers' devices silenced, for the caller to record, their waiters
    /// owed a wake.
    pub silences: ArrayVec<Silence, DELIVERY_BATCH>,
    /// When a sharer still holding the line will have held it for
    /// [`SHARE_HOLD_NS`], which bounds the service's park; `None` while none
    /// holds it.
    pub due_ns: Option<u64>,
}

/// A device the kernel silenced on a kernel service's line it shares, for the
/// caller to record.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Silence {
    /// Its driver, where one has bound the line.
    pub owner: Option<ProcessId>,
    /// Its node.
    pub node: u32,
    /// The line.
    pub line: u32,
    /// What it was silenced for.
    pub cause: SilenceCause,
}

/// What a device sharing a kernel service's line was silenced for.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SilenceCause {
    /// Its driver left it raising the line unserviced past [`SHARE_HOLD_NS`].
    Hold,
    /// The line stormed while it shared it.
    Storm,
}

/// What [`IrqTable::deliver`] asks of the kernel about the devices sharing its
/// services' lines, with the table's lock free.
pub trait SharerKeeper {
    /// Record `silence`.
    fn silenced(&self, silence: Silence);

    /// Whether a process drives `node`'s device, and so could turn it back on,
    /// whether or not it has bound the device's line.
    fn driven(&self, node: u32) -> bool;

    /// How many processes have been admitted to drive any device so far.
    fn admissions(&self) -> u64;

    /// End the process driving `node`'s device, if one is: the device was
    /// charged [`STRIKES`] storms of `line`.
    fn end_driver(&self, node: u32, line: u32);
}

/// Where a wait-set's IRQ member stands ([`IrqTable::member_state`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MemberState {
    /// Bound on `line`.
    Live {
        /// The line.
        line: u32,
    },
    /// Its device was silenced and its driver has yet to be told.
    Silenced,
    /// Its line was quarantined.
    Quarantined {
        /// The line.
        line: u32,
    },
}

/// Outcome of one [`IrqTable::try_wait_step`] poll.
///
/// The syscall handler runs the polling loop, mapping each
/// outcome to the documented stable `Errno`:
///
/// * [`Self::Ready`] → `Ok(())`
/// * [`Self::Continue`] → park the caller until the line fires or its
///   deadline passes, then poll again.
/// * [`Self::TimedOut`] → `Err(Errno::TimedOut)`.
/// * [`Self::NotFound`] → `Err(Errno::NotFound)` — handle was
///   not minted for the caller, or was released between two
///   polls (e.g. the task exited and `release_for` ran).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WaitStep {
    /// The line has fired since the binding last took a fire, which it
    /// has now taken. The waiter must observe `Ok(())`.
    Ready,
    /// No fire yet; the deadline has not yet been reached. The
    /// waiter should yield and retry.
    Continue,
    /// `now_ns >= deadline_ns` without a fire.
    TimedOut,
    /// The handle does not belong to the caller (forged), or the
    /// binding has been released since the last poll.
    NotFound,
    /// The bound line was **quarantined**: it fired far faster than any
    /// real device serviced through the user-space round-trip could, so
    /// [`IrqTable::fire`] disabled it (kept it masked, stopped delivering
    /// wakes) to stop it monopolising a CPU. A terminal, fail-closed
    /// outcome: the waiter must surface an error rather than re-arm and
    /// re-park, since re-arming would immediately re-storm. The binding is
    /// cleared for the line's next [`IrqTable::bind`].
    Quarantined,
    /// The kernel silenced the binding's device: it left its interrupt
    /// unserviced on a line a kernel service shares past [`SHARE_HOLD_NS`], or
    /// stormed it. The interrupt is off until its driver turns it on again,
    /// which it does before it next waits; the binding stands.
    Silenced,
}

/// Outcome of an [`IrqTable::bind`] success path.
///
/// A separate type rather than a bare `IrqHandle` so the syscall
/// handler's audit record can name the bound line explicitly
/// (without re-reading the table).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BindOutcome {
    /// Newly minted opaque handle.
    pub handle: IrqHandle,
    /// Line the binding is recorded against.
    pub line: u32,
    /// The line had no binding before: it is this binder's to activate and
    /// configure, where a later one would rewrite a line already in use.
    pub first: bool,
}

/// Outcome of [`IrqTable::fire`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FireOutcome {
    /// The line had a binding; its fire count advanced.
    /// Mask-before-wake was honoured.
    Marked,
    /// The line has no binding (a stray interrupt from a line no
    /// driver claims). The mask write still happened so the
    /// stray edge does not re-fire; ready was not touched.
    Stray,
    /// The line fired past its rate budget within the accounting window and
    /// has been **quarantined**: a device re-asserting it as fast as the
    /// kernel can mask and wake for it would otherwise peg a CPU. It stays
    /// masked until it is rebound, and delivers no fire; the wake that follows
    /// tells its waiters so ([`WaitStep::Quarantined`]).
    Quarantined,
    /// The line fired past its rate budget while devices the kernel can
    /// silence share it with a kernel service: the storm is charged to them
    /// rather than the service's line quarantined, and the deferred wake
    /// silences each ([`IrqTable::deliver`]) before it wakes anyone.
    Charged,
}

/// Placeholder [`IrqController`] for architecture ports without a
/// programmable interrupt controller wired in this build.
///
/// Every call to [`Self::mask`] returns [`MaskError::Unsupported`],
/// which [`IrqTable::fire`] translates to
/// [`IrqError::ArchUnsupported`] and the syscall handler in turn
/// translates to `Errno::NotImplemented`. The kernel binary's
/// startup audit log records one event naming the architecture
/// before installing the unsupported controller, per the
/// failure-mode table in `docs/src/security/irq.md`.
#[derive(Copy, Clone, Debug, Default)]
pub struct UnsupportedController;

impl IrqController for UnsupportedController {
    fn mask(&self, _line: u32) -> Result<(), MaskError> {
        Err(MaskError::Unsupported)
    }
}

/// Shared `'static` [`UnsupportedController`] suitable as the default
/// controller reference handed back from
/// `tairix_kernel_core::KernelArch::irq_routing` on architectures
/// or boot paths that have not yet installed a real controller.
///
/// Exposed as a `pub static` (not a `const`) so callers can take a
/// `&'static (dyn IrqController + Send + Sync)` reference without
/// risking the `clippy::declare_interior_mutable_const` footgun. The
/// unit-like type has no interior mutability, so the lint does not
/// fire here, but the `static` form keeps the address stable and
/// allows the type-erased reference to round-trip through the
/// `tairix_kernel_core` handover without surprise. It is an immutable
/// static, not global mutable state.
pub static UNSUPPORTED_CONTROLLER: UnsupportedController = UnsupportedController;

/// Outcome of [`IrqTable::release_for`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ReleaseOutcome {
    /// Number of bindings the call dropped.
    pub released: usize,
}

/// An [`IrqTable::set_observer`] call was rejected because an observer was
/// already installed. The hook is set-once at boot; a second install is a
/// defect, not a runtime condition.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ObserverAlreadyInstalled;

/// A passive observer notified on every interrupt dispatch.
///
/// [`IrqTable::fire`] calls [`Self::on_irq`] at its entry for **every**
/// interrupt arrival — bound *and* stray — before the controller mask and the
/// fire count's advance. The kernel installs one implementation whose only job is
/// to feed the interrupt-arrival *timing* into the kernel entropy pool
/// (`lib/rng`), turning the physically-unpredictable inter-arrival intervals
/// of real devices into an independent entropy input.
///
/// # Contract
///
/// * It runs in **interrupt context**: it must be wait-free and must never
///   block, take a lock, allocate, or panic.
/// * It must **not** influence the mask-before-wake path — it is purely
///   observational, so a slow or absent observer can never weaken the IRQ
///   security contract (`docs/src/security/irq.md`).
/// * The [`Sync`] supertrait lets a `&'static dyn IrqDispatchObserver` be
///   shared across CPUs, which every SMP IRQ path requires.
pub trait IrqDispatchObserver: Sync {
    /// Notify the observer that `line` fired. See the trait contract.
    fn on_irq(&self, line: u32);
}

/// Monotonic-clock seam the runaway-interrupt safety net reads.
///
/// [`IrqTable::fire`] runs in interrupt context and must stay wait-free, so
/// the rate-accounting clock is injected as a set-once, lock-free hook (like
/// [`IrqDispatchObserver`]) rather than threaded through every architecture's
/// dispatch call site. `kernel/irq` keeps no architecture dependency: the
/// kernel binary installs one whose `now_ns` reads the arch monotonic timer.
/// Until a clock is installed, rate accounting is inert (a line is never
/// quarantined), so a host test or an early-boot fire behaves exactly as
/// before.
///
/// # Contract
///
/// * It runs in **interrupt context**: it must be wait-free and must never
///   block, take a lock, allocate, or panic.
/// * `now_ns` must be non-decreasing on a given CPU; the accounting tolerates
///   cross-CPU skew (it is a coarse safety net, not a precise meter).
/// * The [`Sync`] supertrait lets a `&'static dyn MonotonicClock` be shared
///   across CPUs, which every SMP IRQ path requires.
pub trait MonotonicClock: Sync {
    /// Current kernel monotonic time in nanoseconds.
    fn now_ns(&self) -> u64;
}

/// Length of the sliding window over which a line's fires are counted, in
/// nanoseconds (1 second). Chosen with [`STORM_FIRE_BUDGET`] so the trip
/// threshold is a sustained *rate* no correctly-serviced device reaches.
pub(crate) const STORM_WINDOW_NS: u64 = NANOS_PER_SEC_U64;

/// Maximum fires one line may take within a [`STORM_WINDOW_NS`] window before
/// it is quarantined.
///
/// This is a **safety net against a runaway line**, not a throughput cap.
/// Under mask-before-wake a bound line can only re-fire *after* its
/// user-space driver drains the completion and the kernel re-arms it, so
/// every legitimate interrupt costs a full user-space round-trip (syscall →
/// driver work → syscall). No real device driven that way sustains anywhere
/// near 100 000 interrupts per second on one line; a line that does is
/// re-asserting with no work being done (a wedged controller, a
/// never-quiesced source, or a hostile device), i.e. exactly the storm that
/// would otherwise peg a CPU. The budget is deliberately generous so a busy
/// but healthy line never trips. A model checker, which explores every
/// interleaving of each fire, is given a storm it can finish.
pub(crate) const STORM_FIRE_BUDGET: u32 = if cfg!(loom) { 2 } else { 100_000 };

/// Where one fire leaves a line's rate budget ([`IrqTable::note_fire`]).
enum Budget {
    /// Within it.
    Within,
    /// Past it, charged to the devices sharing a kernel service's line.
    Charged,
    /// Past it, so the line is quarantined.
    Quarantined,
}

/// Kernel IRQ table.
///
/// One per running kernel, owned by `KernelState`. Bindings live behind a
/// writer-preference [`RwLock`]; everything [`IrqTable::fire`] touches is a
/// per-line atomic, so the interrupt path never takes the lock.
///
/// A line may be shared — a wired PCI INTx pin raised by several functions —
/// so each binding is woken by every fire of its line that may be its own. The
/// line stays masked from a fire until every such binding has answered it: a
/// level-triggered line one sharer's device still holds re-asserts as soon as
/// it is unmasked, so unmasking early would wake the others for nothing until
/// that sharer serviced its device.
pub struct IrqTable {
    inner: RwLock<Inner>,
    max_line: u32,
    /// Set-once, lock-free-read hook notified on every [`IrqTable::fire`]
    /// (see [`IrqDispatchObserver`]); a no-op while empty.
    observer: OnceCell<&'static dyn IrqDispatchObserver>,
    /// Set-once, lock-free-read clock the runaway-interrupt safety net reads
    /// (see [`MonotonicClock`]); while empty no line is quarantined.
    clock: OnceCell<&'static dyn MonotonicClock>,
    /// Per-line start of the current fire-accounting window (arch monotonic
    /// ns), paired with [`Self::storm_fire_count`].
    storm_window_start_ns: Vec<AtomicU64>,
    /// Per-line count of fires in the current window. Past
    /// [`STORM_FIRE_BUDGET`] the line is quarantined, or, where it is
    /// [`Self::gated`], [`IrqTable::deliver`] takes the count as one storm.
    storm_fire_count: Vec<AtomicU32>,
    /// Per-line sticky quarantine: [`IrqTable::fire`] stops delivering and
    /// nothing re-arms the line until its last binding goes.
    quarantined: Vec<AtomicBool>,
    /// Per-line count of every edge the line has taken since boot, strays
    /// and storm fires included, never reset. It is also the sequence a
    /// binding is woken by: one is ready while the count has moved past the
    /// last value it took.
    fires: Vec<AtomicU64>,
    /// Per-line instant of the latest fire, on the installed clock; zero
    /// before the first or while no clock is installed. Stamped before
    /// [`Self::fires`] advances, so a waiter that takes the fire sees it.
    last_fire_ns: Vec<AtomicU64>,
    /// Per-line "it has a binding" flags, written under the `Inner` write
    /// lock and read lock-free by [`IrqTable::fire`].
    bound: Vec<AtomicBool>,
    /// One bit per line that has fired, or whose driver is owed news, since
    /// the last [`IrqTable::deliver`], so the wake reaches that line's
    /// bindings alone rather than every task waiting on any line.
    owed: Vec<AtomicU64>,
    /// Per-line "devices the kernel can silence may share it with the kernel
    /// service binding it", bound by a driver or not: [`IrqTable::fire`]
    /// charges a storm to them rather than quarantine the service's line.
    gated: Vec<AtomicBool>,
}

/// Bindings one hold of the table's lock gathers to be acted on with it free:
/// past any ordinary line's, a line with more taking the lock again.
const DELIVERY_BATCH: usize = 8;

/// The line whose per-line state is at `slot`.
fn line_of(slot: usize) -> u32 {
    u32::try_from(slot).unwrap_or(u32::MAX)
}

impl core::fmt::Debug for IrqTable {
    /// Reports only lock-free fields: it must not take the `Inner` lock (a
    /// `fire`-context or parked-waiter deadlock hazard) and never reveals
    /// bindings. The observer is shown by presence only.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("IrqTable")
            .field("max_line", &self.max_line)
            .field(
                "observer_installed",
                &matches!(self.observer.get(), Ok(Some(_))),
            )
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct Inner {
    /// Monotonically incrementing source of fresh [`IrqHandle`]
    /// values. Starts at 1 because [`IrqHandle::INVALID`] is 0.
    next_handle: u64,
    /// Each line's bindings, by line: a hardware interrupt arrives addressed
    /// by line, not by handle.
    lines: Vec<Line>,
    /// `handle → line`, so a handle's binding is found without a scan.
    by_handle: HashMap<u64, u32, BuildFastHash>,
}

/// What a binding is made for ([`IrqTable::bind_as`]).
#[derive(Default)]
struct Claim {
    /// The line signals by level.
    level: bool,
    /// The node a driver's grant of the line came from.
    origin: Option<u32>,
    /// The devices sharing it with the kernel service taking it.
    kernel: Option<Vec<Sharer>>,
}

/// One line's bindings, in bind order.
#[derive(Debug, Default)]
struct Line {
    sharers: Vec<Binding>,
    /// The nodes whose drivers may join it while a kernel service binds it,
    /// each with its device's gate; empty while none does.
    gated: Vec<Sharer>,
    /// It signals by level, as its first binding configured it: a device not
    /// yet serviced raises it again as soon as it is unmasked.
    level: bool,
    /// The admissions there had been at the last storm charged to
    /// [`Self::gated`]'s devices, where no process drove any of them.
    undriven: Option<u64>,
}

impl Line {
    /// Whether a kernel service binds it.
    fn kernel_held(&self) -> bool {
        self.sharers.iter().any(|binding| binding.kernel)
    }

    /// The device of a driver granted the line by `origin`, where its node may
    /// share it with a kernel service.
    fn device_of(&self, origin: Option<u32>) -> Option<&Sharer> {
        let node = origin?;
        self.gated.iter().find(|sharer| sharer.node == node)
    }

    /// The bindings of the drivers sharing it with a kernel service.
    fn drivers(&self) -> impl Iterator<Item = &Binding> {
        self.sharers.iter().filter(|binding| !binding.kernel)
    }

    /// Whether `driver`'s device is raising the line now.
    fn raised_by(&self, driver: &Binding) -> bool {
        self.device_of(driver.origin)
            .is_none_or(|device| device.gate.raised())
    }

    /// Whether `driver` still holds the line after the fire numbered `fires`,
    /// having let it go where its device is not the one raising it.
    fn held_by(&self, driver: &Binding, fires: u64) -> bool {
        if !driver.holds(fires) {
            return false;
        }
        let raised = self.raised_by(driver);
        if !raised {
            driver.answer(fires);
        }
        raised
    }

    /// Shut the gate of `driver`'s device and mark it silenced, so it holds
    /// the line from no one until it is told; the device's node, or [`None`]
    /// where it has no gate to shut.
    fn silence(&self, driver: &Binding) -> Option<u32> {
        let device = self.device_of(driver.origin)?;
        device.gate.shut();
        driver.silenced.store(true, Ordering::SeqCst);
        Some(device.node)
    }
}

impl Inner {
    fn binding(&self, handle: IrqHandle) -> Option<&Binding> {
        let line = self.by_handle.get(&handle.as_u64())?;
        self.lines
            .get(*line as usize)?
            .sharers
            .iter()
            .find(|binding| binding.entry.handle == handle)
    }

    /// Every binding, in ascending line order and then bind order.
    fn bindings(&self) -> impl Iterator<Item = &Binding> + Clone {
        self.lines.iter().flat_map(|line| &line.sharers)
    }

    /// `handle`'s binding where `caller` owns it: the forgery check every
    /// handle-keyed operation makes before it acts.
    fn owned(&self, handle: IrqHandle, caller: ProcessId) -> Option<&Binding> {
        self.binding(handle)
            .filter(|binding| binding.entry.owner == caller)
    }
}

/// One owner's binding of a line.
#[derive(Debug)]
struct Binding {
    entry: IrqEntry,
    /// The line's fire count when this binding last took a fire. It and
    /// [`Self::armed`] only rise, so two answers racing leave the later one.
    taken: AtomicU64,
    /// The line's fire count this binding last let the line go at, with
    /// nothing left to take.
    armed: AtomicU64,
    /// The node its owner's grant of the line came from, where it came from
    /// one.
    origin: Option<u32>,
    /// A kernel service's binding.
    kernel: bool,
    /// Its device was silenced, which its next poll reports.
    silenced: AtomicBool,
    /// A kernel service's binding with no request outstanding: its device,
    /// its interrupt sources off, raises nothing, so it holds the line for no
    /// fire ([`IrqTable::idle`]).
    idle: AtomicBool,
}

impl Binding {
    /// Whether it keeps the line masked after the fire numbered `fires`: it
    /// has not let the line go since, and neither idles nor has its device
    /// silenced.
    fn holds(&self, fires: u64) -> bool {
        !self.idle.load(Ordering::SeqCst)
            && !self.silenced.load(Ordering::SeqCst)
            && self.armed.load(Ordering::SeqCst) < fires
    }

    /// Take every fire up to the one numbered `fires`, answering whether any
    /// was still to take.
    fn take(&self, fires: u64) -> bool {
        self.taken.fetch_max(fires, Ordering::SeqCst) < fires
    }

    /// Let the line go at the fire numbered `fires`, unless this binding has
    /// yet to take it: it is about to wake.
    fn arm(&self, fires: u64) {
        if self.taken.load(Ordering::SeqCst) >= fires {
            self.armed.fetch_max(fires, Ordering::SeqCst);
        }
    }

    /// Take every fire up to the one numbered `fires` and let the line go.
    fn answer(&self, fires: u64) {
        self.taken.fetch_max(fires, Ordering::SeqCst);
        self.armed.fetch_max(fires, Ordering::SeqCst);
    }

    /// Whether its waiter has something to be told after the fire numbered
    /// `fires`.
    fn has_news(&self, fires: u64) -> bool {
        self.silenced.load(Ordering::SeqCst)
            || (!self.idle.load(Ordering::SeqCst) && self.taken.load(Ordering::SeqCst) < fires)
    }
}

impl IrqTable {
    /// Construct an empty IRQ table.
    ///
    /// `max_line` is the inclusive upper bound on the architecture
    /// port's IRQ-line identifier space — on x86_64 this is the
    /// IO-APIC's `max_redirection_entry`; on architectures whose
    /// production [`IrqController::mask`] returns
    /// [`MaskError::Unsupported`], pass `0` so every `bind` call
    /// fails-fast with [`IrqError::LineOutOfRange`] before any
    /// state is touched (fail closed).
    #[must_use]
    pub fn new(max_line: u32) -> Self {
        // One slot per addressable line (`0..=max_line`); `bind` rejects any
        // line above `max_line`, so every bound line indexes a valid slot.
        let slots = (max_line as usize).saturating_add(1);
        Self {
            inner: RwLock::new(Inner {
                next_handle: 1,
                lines: (0..slots).map(|_| Line::default()).collect(),
                by_handle: HashMap::with_hasher(BuildFastHash::new()),
            }),
            max_line,
            observer: OnceCell::new(),
            clock: OnceCell::new(),
            storm_window_start_ns: (0..slots).map(|_| AtomicU64::new(0)).collect(),
            storm_fire_count: (0..slots).map(|_| AtomicU32::new(0)).collect(),
            quarantined: (0..slots).map(|_| AtomicBool::new(false)).collect(),
            fires: (0..slots).map(|_| AtomicU64::new(0)).collect(),
            last_fire_ns: (0..slots).map(|_| AtomicU64::new(0)).collect(),
            bound: (0..slots).map(|_| AtomicBool::new(false)).collect(),
            owed: (0..slots.div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            gated: (0..slots).map(|_| AtomicBool::new(false)).collect(),
        }
    }

    /// Install the set-once monotonic clock the runaway-interrupt safety net
    /// reads (see [`MonotonicClock`]).
    ///
    /// Called **exactly once** at boot, after the arch timer is discovered.
    /// Until it is installed, [`IrqTable::fire`] performs no rate accounting
    /// and no line is ever quarantined, so an early-boot interrupt behaves
    /// exactly as before.
    ///
    /// # Errors
    ///
    /// [`ObserverAlreadyInstalled`] if a clock is already installed — a
    /// second install is a defect (set-once), not a runtime condition.
    pub fn set_clock(
        &self,
        clock: &'static dyn MonotonicClock,
    ) -> Result<(), ObserverAlreadyInstalled> {
        self.clock.set(clock).map_err(|_| ObserverAlreadyInstalled)
    }

    /// Install the set-once interrupt-dispatch observer (see
    /// [`IrqDispatchObserver`]).
    ///
    /// Called **exactly once** at boot, after the arch entropy source is
    /// available, to feed interrupt-arrival timing into the kernel entropy
    /// pool. The observer reference outlives the running kernel (the kernel
    /// leaks it, like the table itself).
    ///
    /// # Errors
    ///
    /// [`ObserverAlreadyInstalled`] if an observer is already installed — a
    /// second install is a defect (set-once), not a runtime condition.
    pub fn set_observer(
        &self,
        observer: &'static dyn IrqDispatchObserver,
    ) -> Result<(), ObserverAlreadyInstalled> {
        self.observer
            .set(observer)
            .map_err(|_| ObserverAlreadyInstalled)
    }

    /// Inclusive upper bound on accepted line numbers.
    #[must_use]
    pub fn max_line(&self) -> u32 {
        self.max_line
    }

    /// Number of bindings currently recorded.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.read().by_handle.len()
    }

    /// `true` iff there are no recorded bindings.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.read().by_handle.is_empty()
    }

    /// Bind `line` to `owner`, minting a fresh [`IrqHandle`]: a line its
    /// grant names no node for, such as a vector allocated for its device.
    /// The line may already be bound to other owners, which then share it,
    /// unless a kernel service holds it.
    ///
    /// # Errors
    ///
    /// * [`IrqError::LineOutOfRange`] if `line > self.max_line()`.
    /// * [`IrqError::LineAlreadyBound`] if `owner` already binds `line`, or a
    ///   kernel service holds it.
    /// * [`IrqError::Exhausted`] if the binding cannot be recorded.
    pub fn bind(&self, line: u32, owner: ProcessId) -> Result<BindOutcome, IrqError> {
        self.bind_as(line, owner, Claim::default())
    }

    /// Bind the wired `line`, which signals by `trigger`, to `owner`, whose
    /// grant of it comes from `node`. It may join a line a kernel service holds
    /// only where the service let `node`'s drivers share it
    /// ([`Self::bind_kernel`]).
    ///
    /// # Errors
    ///
    /// As [`Self::bind`], and [`IrqError::LineAlreadyBound`] for a kernel
    /// service's line `node` may not share.
    pub fn bind_wired(
        &self,
        line: u32,
        trigger: Trigger,
        owner: ProcessId,
        node: u32,
    ) -> Result<BindOutcome, IrqError> {
        let claim = Claim {
            level: trigger == Trigger::Level,
            origin: Some(node),
            kernel: None,
        };
        self.bind_as(line, owner, claim)
    }

    /// Bind `line` to the kernel service `owner`, letting the drivers of
    /// `sharers`' nodes join it; it signals by `trigger` where it is wired, a
    /// message-signalled line having none. The kernel can silence each of
    /// their devices, so none can hold the line masked under the service or
    /// storm it into quarantine; no other binding may join, since nothing
    /// would bound how long one held the line.
    ///
    /// # Errors
    ///
    /// As [`Self::bind`], and [`IrqError::LineAlreadyBound`] for a line
    /// another kernel service binds, or that a driver binds whose device
    /// `sharers` cannot silence.
    pub fn bind_kernel(
        &self,
        line: u32,
        trigger: Option<Trigger>,
        owner: ProcessId,
        sharers: Vec<Sharer>,
    ) -> Result<BindOutcome, IrqError> {
        let claim = Claim {
            level: trigger == Some(Trigger::Level),
            origin: None,
            kernel: Some(sharers),
        };
        self.bind_as(line, owner, claim)
    }

    fn bind_as(&self, line: u32, owner: ProcessId, claim: Claim) -> Result<BindOutcome, IrqError> {
        let Claim {
            level,
            origin,
            kernel,
        } = claim;
        if line > self.max_line {
            return Err(IrqError::LineOutOfRange);
        }
        let slot = line as usize;
        let mut g = self.inner.write();
        let Inner {
            next_handle,
            lines,
            by_handle,
        } = &mut *g;
        let held = lines.get_mut(slot).ok_or(IrqError::LineOutOfRange)?;
        if held
            .sharers
            .iter()
            .any(|binding| binding.entry.owner == owner)
        {
            return Err(IrqError::LineAlreadyBound);
        }
        let admitted = match &kernel {
            Some(sharers) => {
                !held.kernel_held()
                    && held.sharers.iter().all(|binding| {
                        binding
                            .origin
                            .is_some_and(|node| sharers.iter().any(|sharer| sharer.node == node))
                    })
            }
            None => !held.kernel_held() || held.device_of(origin).is_some(),
        };
        if !admitted {
            return Err(IrqError::LineAlreadyBound);
        }
        let raw = *next_handle;
        held.sharers
            .try_reserve(1)
            .map_err(|_| IrqError::Exhausted)?;
        by_handle
            .try_insert(raw, line)
            .map_err(|_| IrqError::Exhausted)?;
        let first = held.sharers.is_empty();
        if first {
            // The first binding starts the line clean, recovering one a
            // previous owner's storm quarantined.
            self.storm_window_start_ns[slot].store(0, Ordering::SeqCst);
            self.storm_fire_count[slot].store(0, Ordering::SeqCst);
            self.quarantined[slot].store(false, Ordering::SeqCst);
            held.level = level;
        }
        let is_kernel = kernel.is_some();
        if let Some(sharers) = kernel {
            self.gated[slot].store(!sharers.is_empty(), Ordering::SeqCst);
            held.gated = sharers;
        }
        let handle = IrqHandle::from_raw(raw);
        // Fires before the bind are not this binding's to take.
        let fires = self.fires[slot].load(Ordering::SeqCst);
        held.sharers.push(Binding {
            entry: IrqEntry {
                handle,
                owner,
                line,
            },
            taken: AtomicU64::new(fires),
            armed: AtomicU64::new(fires),
            origin,
            kernel: is_kernel,
            silenced: AtomicBool::new(false),
            idle: AtomicBool::new(false),
        });
        // `next_handle` starts at 1 and is monotonic; saturating at
        // `u64::MAX` is a fail-closed limit, never a wrap onto a live handle.
        *next_handle = raw.saturating_add(1);
        self.bound[slot].store(true, Ordering::SeqCst);
        Ok(BindOutcome {
            handle,
            line,
            first,
        })
    }

    /// Inspect the binding for `handle` on behalf of `caller`, returning the
    /// next step the waiter takes.
    ///
    /// `now_ns` and `deadline_ns` come from `KernelArch::monotonic_ns`; the
    /// waiter computes the deadline once and passes it on every poll.
    ///
    /// # Ordering
    ///
    /// 1. An unknown handle, or one another task owns, is
    ///    [`WaitStep::NotFound`]: identify before any transition.
    /// 2. A quarantined line is [`WaitStep::Quarantined`] (terminal, fail
    ///    closed); it never delivers, so this masks no real fire.
    /// 3. A binding whose device was silenced is [`WaitStep::Silenced`], once,
    ///    and takes every fire up to the silence: its driver turns its device
    ///    on again, and reads its status, before it waits again.
    /// 4. A fire the binding has not taken is [`WaitStep::Ready`], and is
    ///    taken. It wins over a near-simultaneous deadline: the wake-up did
    ///    happen.
    /// 5. `now_ns >= deadline_ns` is [`WaitStep::TimedOut`].
    /// 6. Otherwise [`WaitStep::Continue`].
    #[must_use]
    pub fn try_wait_step(
        &self,
        handle: IrqHandle,
        caller: ProcessId,
        now_ns: u64,
        deadline_ns: u64,
    ) -> WaitStep {
        // A read guard only: `fire` takes no lock, so the same-CPU completion
        // interrupt cannot deadlock against a parked waiter holding it.
        let g = self.inner.read();
        let Some(binding) = g.owned(handle, caller) else {
            return WaitStep::NotFound;
        };
        let slot = binding.entry.line as usize;
        if self.quarantined[slot].load(Ordering::Acquire) {
            return WaitStep::Quarantined;
        }
        // `fire` advances the count after the controller mask, so taking it
        // here observes the mask (mask-before-wake).
        let fires = self.fires[slot].load(Ordering::SeqCst);
        if binding.silenced.load(Ordering::SeqCst) {
            // The answer stands for every fire so far: its device was quiet
            // through them, so it holds the line for none of them. Let go
            // before the silence lifts, so no sharer reads it as neither.
            binding.answer(fires);
            if binding.silenced.swap(false, Ordering::SeqCst) {
                return WaitStep::Silenced;
            }
        }
        if binding.take(fires) {
            return WaitStep::Ready;
        }
        if now_ns >= deadline_ns {
            return WaitStep::TimedOut;
        }
        WaitStep::Continue
    }

    /// Record that `caller`, waiting on `handle` with nothing left to take,
    /// is back for the next fire, and unmask the line through `controller`
    /// once every sharer is. [`None`] if the handle is unknown or another
    /// task's.
    ///
    /// The waiter calls this before each park: a user-space driver holds no
    /// controller access, so the kernel re-arms on its behalf. A binding with
    /// a fire it has not taken re-arms nothing — it is about to wake — and a
    /// quarantined line is never re-armed.
    pub fn rearm(
        &self,
        handle: IrqHandle,
        caller: ProcessId,
        controller: &dyn IrqController,
    ) -> Option<Result<(), MaskError>> {
        let g = self.inner.read();
        let binding = g.owned(handle, caller)?;
        let line = binding.entry.line;
        binding.arm(self.fires[line as usize].load(Ordering::SeqCst));
        Some(self.unmask_if_armed(&g, line, controller))
    }

    /// `caller` has serviced its device: let go of the line it binds through
    /// `handle` without waiting, and unmask it through `controller` once every
    /// sharer has. [`None`] if the handle is unknown or another task's.
    ///
    /// Every fire so far of a line signalling by level is answered, taken or
    /// not: a driver that finds its device's news by reading it never takes
    /// the fire that brought it, and a device not serviced after all raises
    /// the line again as soon as it is unmasked. An edge is raised once, so
    /// one not yet taken stays for the next wait and holds the line until
    /// then.
    pub fn serviced(
        &self,
        handle: IrqHandle,
        caller: ProcessId,
        controller: &dyn IrqController,
    ) -> Option<Result<(), MaskError>> {
        let g = self.inner.read();
        let binding = g.owned(handle, caller)?;
        let line = binding.entry.line;
        let slot = line as usize;
        let fires = self.fires[slot].load(Ordering::SeqCst);
        if g.lines.get(slot).is_some_and(|held| held.level) {
            binding.answer(fires);
        } else {
            binding.arm(fires);
        }
        Some(self.unmask_if_armed(&g, line, controller))
    }

    /// The kernel service `caller` has no request outstanding on the line it
    /// binds through `handle`, and has turned its device's interrupt sources
    /// off: it holds the line for no fire until [`Self::active`], so a driver
    /// sharing the line is never held up by a service with nothing to wait
    /// for. Every fire so far was another device's. [`None`] for a handle not
    /// `caller`'s, or not a kernel service's.
    pub fn idle(
        &self,
        handle: IrqHandle,
        caller: ProcessId,
        controller: &dyn IrqController,
    ) -> Option<Result<(), MaskError>> {
        let g = self.inner.read();
        let binding = g.owned(handle, caller).filter(|binding| binding.kernel)?;
        let line = binding.entry.line;
        binding.answer(self.fires[line as usize].load(Ordering::SeqCst));
        binding.idle.store(true, Ordering::SeqCst);
        Some(self.unmask_if_armed(&g, line, controller))
    }

    /// The kernel service `caller` is about to start a request on the line it
    /// binds through `handle`, before it turns its device's interrupt sources
    /// back on: the line's fires from here are its own to take. Nothing for a
    /// handle not `caller`'s, or not a kernel service's.
    pub fn active(&self, handle: IrqHandle, caller: ProcessId) {
        let g = self.inner.read();
        let Some(binding) = g.owned(handle, caller).filter(|binding| binding.kernel) else {
            return;
        };
        binding.answer(self.fires[binding.entry.line as usize].load(Ordering::SeqCst));
        binding.idle.store(false, Ordering::SeqCst);
    }

    /// Unmask `line` if no binding of it holds the line after its latest fire
    /// ([`Binding::holds`]) and it is not quarantined.
    fn unmask_if_armed(
        &self,
        g: &Inner,
        line: u32,
        controller: &dyn IrqController,
    ) -> Result<(), MaskError> {
        // Each caller has just stored its own binding's state; the fence
        // orders that before the reads below, so of two sharers finishing at
        // once at least one sees both. The fire count is read after it: a fire
        // landing meanwhile is one no binding has taken, so the line stays
        // masked for it.
        fence(Ordering::SeqCst);
        let slot = line as usize;
        let fires = self.fires[slot].load(Ordering::SeqCst);
        let armed = g.lines.get(slot).is_some_and(|held| {
            !held.sharers.is_empty() && !held.sharers.iter().any(|binding| binding.holds(fires))
        });
        if !armed || self.quarantined[slot].load(Ordering::Acquire) {
            return Ok(());
        }
        controller.rearm(line)
    }

    /// Ready `caller`'s binding `handle` for a park: arm it, and where it is a
    /// kernel service's, silence each driver's device that has raised the line
    /// unserviced for [`SHARE_HOLD_NS`] since it last fired, at `now_ns`; then
    /// unmask the line once no binding holds it. [`None`] for a handle not
    /// `caller`'s.
    ///
    /// The service bounds its park by what this answers: at once where more
    /// devices are past the budget than one call silences. A driver's own hold
    /// is no one's to settle.
    pub fn settle_shared(
        &self,
        handle: IrqHandle,
        caller: ProcessId,
        now_ns: Option<u64>,
        controller: &dyn IrqController,
    ) -> Option<Settled> {
        let g = self.inner.read();
        let binding = g.owned(handle, caller)?;
        let line = binding.entry.line;
        let slot = line as usize;
        let fires = self.fires[slot].load(Ordering::SeqCst);
        binding.arm(fires);
        let mut settled = Settled::default();
        if let (true, Some(held)) = (binding.kernel, g.lines.get(slot)) {
            let fired_at = self.last_fire_ns[slot].load(Ordering::Relaxed);
            let due = fired_at.saturating_add(SHARE_HOLD_NS);
            let overdue = now_ns.is_some_and(|now| fired_at != 0 && now >= due);
            for driver in held.drivers() {
                if !held.held_by(driver, fires) {
                    continue;
                }
                if !overdue || settled.silences.is_full() {
                    settled.due_ns = Some(due);
                } else if let Some(node) = held.silence(driver) {
                    let _ = settled.silences.try_push(Silence {
                        owner: Some(driver.entry.owner),
                        node,
                        line,
                        cause: SilenceCause::Hold,
                    });
                }
            }
            if !settled.silences.is_empty() {
                self.owe_wake(slot);
            }
        }
        // Best-effort like every re-arm: a refusal leaves the line as it was
        // and every wait stays bounded by its deadline.
        let _ = self.unmask_if_armed(&g, line, controller);
        Some(settled)
    }

    /// Deliver what each line fired since the last call, or owing its waiters
    /// news, has for its bindings, telling `wake` of each with something to
    /// be told. The deferred wake calls this in task context: a device access
    /// and the table's lock have no place in an interrupt handler.
    ///
    /// On a kernel service's line each driver's device is asked first whether
    /// it is raising the line. A fire another device raised is answered for
    /// the driver here, so it neither wakes for it nor keeps the line masked,
    /// however long it stays away. A device silenced already, its driver not
    /// yet told, is silenced again where it is raising the line: its gate sits
    /// in the driver's own register window.
    ///
    /// A storm [`Self::fire`] charged to the devices sharing such a line
    /// silences every one, told to `keeper`, which ends the driver of one
    /// charged its [`STRIKES`]. A second with no process driving any of them,
    /// nor admitted to since the first, quarantines the line: nobody can have
    /// turned one back on.
    pub fn deliver(
        &self,
        controller: &dyn IrqController,
        keeper: &dyn SharerKeeper,
        wake: &mut dyn FnMut(IrqHandle),
    ) {
        for (index, word) in self.owed.iter().enumerate() {
            if word.load(Ordering::Relaxed) == 0 {
                continue;
            }
            let mut bits = word.swap(0, Ordering::AcqRel);
            while bits != 0 {
                let slot = index * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if self.gated[slot].load(Ordering::SeqCst) {
                    self.attend(slot, controller, keeper);
                }
                self.tell(slot, wake);
            }
        }
    }

    /// Settle what a fire of the kernel service's line at `slot` is to the
    /// devices sharing it. One no binding holds then unmasks the line.
    fn attend(&self, slot: usize, controller: &dyn IrqController, keeper: &dyn SharerKeeper) {
        // Taken whole, so two deliveries at once charge one storm between them
        // and a fire meanwhile counts towards the next.
        let count = &self.storm_fire_count[slot];
        if count.load(Ordering::Relaxed) > STORM_FIRE_BUDGET
            && count.swap(0, Ordering::SeqCst) > STORM_FIRE_BUDGET
        {
            self.charge_storm(slot, keeper);
        }
        let g = self.inner.read();
        let Some(held) = g.lines.get(slot) else {
            return;
        };
        let fires = self.fires[slot].load(Ordering::SeqCst);
        for driver in held.drivers() {
            if !driver.silenced.load(Ordering::SeqCst) {
                let _ = held.held_by(driver, fires);
            } else if held.raised_by(driver) {
                let _ = held.silence(driver);
            }
        }
        // Best-effort like every re-arm: a refusal leaves the line as it was
        // and each wait stays bounded by its deadline.
        let _ = self.unmask_if_armed(&g, line_of(slot), controller);
    }

    /// Charge the storm on the kernel service's line at `slot` to every device
    /// that may share it, whether or not its driver has bound the line, and
    /// have the driver of one charged its [`STRIKES`] ended.
    fn charge_storm(&self, slot: usize, keeper: &dyn SharerKeeper) {
        let line = line_of(slot);
        let now = self.now_ns().unwrap_or(0);
        // Asked before any gate is shut, so one a process gone by then left
        // open stays shut.
        let undriven = self.undriven(slot, keeper);
        let mut at = 0;
        while let Some((silence, struck_out)) = self.silence_device(slot, at, now) {
            keeper.silenced(silence);
            if struck_out {
                keeper.end_driver(silence.node, line);
            }
            at += 1;
        }
        let mut g = self.inner.write();
        let Some(held) = g.lines.get_mut(slot) else {
            return;
        };
        let last = core::mem::replace(&mut held.undriven, undriven);
        // Every device was shut then and nobody has driven one since, so it is
        // none of theirs.
        if undriven.is_some() && undriven == last {
            self.quarantined[slot].store(true, Ordering::Release);
        }
    }

    /// The admissions so far, while no process drives a device that may share
    /// the line at `slot`; [`None`] where one does.
    fn undriven(&self, slot: usize, keeper: &dyn SharerKeeper) -> Option<u64> {
        // Counted first, so a driver admitted meanwhile is one since.
        let admissions = keeper.admissions();
        let mut at = 0;
        while let Some(node) = self.device_at(slot, at) {
            if keeper.driven(node) {
                return None;
            }
            at += 1;
        }
        Some(admissions)
    }

    /// The node of the device at `at` among those that may share the line at
    /// `slot`.
    fn device_at(&self, slot: usize, at: usize) -> Option<u32> {
        let g = self.inner.read();
        g.lines.get(slot)?.gated.get(at).map(|device| device.node)
    }

    /// Silence the device at `at` among those that may share the line at
    /// `slot`, charging it a storm at `now`: the silence to record, and whether
    /// its driver is to be ended.
    fn silence_device(&self, slot: usize, at: usize, now: u64) -> Option<(Silence, bool)> {
        let mut g = self.inner.write();
        let held = g.lines.get_mut(slot)?;
        let device = held.gated.get_mut(at)?;
        device.gate.shut();
        let struck_out = device.strike(now);
        let node = device.node;
        let mut owner = None;
        for driver in held.drivers().filter(|b| b.origin == Some(node)) {
            driver.silenced.store(true, Ordering::SeqCst);
            owner = Some(driver.entry.owner);
        }
        let silence = Silence {
            owner,
            node,
            line: line_of(slot),
            cause: SilenceCause::Storm,
        };
        Some((silence, struck_out))
    }

    /// Tell `wake` of each binding of the line at `slot` with news.
    fn tell(&self, slot: usize, wake: &mut dyn FnMut(IrqHandle)) {
        // Handles rise in bind order, so the last one woken marks the place.
        let mut after = 0;
        loop {
            let mut batch = ArrayVec::<IrqHandle, DELIVERY_BATCH>::new();
            {
                let g = self.inner.read();
                let Some(held) = g.lines.get(slot) else {
                    return;
                };
                let quarantined = self.quarantined[slot].load(Ordering::Acquire);
                let fires = self.fires[slot].load(Ordering::SeqCst);
                for binding in &held.sharers {
                    let handle = binding.entry.handle;
                    if handle.as_u64() > after
                        && (quarantined || binding.has_news(fires))
                        && batch.try_push(handle).is_err()
                    {
                        break;
                    }
                }
            }
            // With the lock free: a wake takes the scheduler's.
            for &handle in &batch {
                wake(handle);
            }
            match batch.last() {
                Some(last) if batch.len() == DELIVERY_BATCH => after = last.as_u64(),
                _ => return,
            }
        }
    }

    /// Owe `slot`'s bindings the news [`Self::deliver`] wakes them for.
    fn owe_wake(&self, slot: usize) {
        if let Some(word) = self.owed.get(slot / 64) {
            word.fetch_or(1 << (slot % 64), Ordering::Release);
        }
    }

    /// The line bound to `handle` for `caller`, or [`None`] if the handle is
    /// unknown or its binding is owned by another task.
    #[must_use]
    pub fn line_for(&self, handle: IrqHandle, caller: ProcessId) -> Option<u32> {
        self.inner
            .read()
            .owned(handle, caller)
            .map(|binding| binding.entry.line)
    }

    /// The task holding the earliest binding of `line`, or [`None`] if it
    /// is unbound.
    ///
    /// A read-only, owner-agnostic lookup the CPU-lockup watchdog uses to
    /// attribute a stuck line to a driver. It grants no authority.
    #[must_use]
    pub fn owner_of_line(&self, line: u32) -> Option<ProcessId> {
        self.inner
            .read()
            .lines
            .get(line as usize)?
            .sharers
            .first()
            .map(|binding| binding.entry.owner)
    }

    /// The wire-encoded IRQ-table page starting at record offset `first`, at
    /// most `max_records` whole [`IrqRecord`]s (`IntrospectDomain::Irqs`
    /// paging: an offset past the end returns the empty terminator).
    ///
    /// One record per binding, in ascending line order and then bind order:
    /// line id, the kernel-attested owning task, the line's fire count since
    /// boot, and its quarantine flag. Read-only; it grants no authority.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the page cannot be held.
    pub fn records(&self, first: u64, max_records: usize) -> Result<Vec<u8>, Errno> {
        let inner = self.inner.read();
        tairix_util::fallible::record_page(inner.bindings(), first, max_records, |binding| {
            let slot = binding.entry.line as usize;
            let flags = if self.quarantined[slot].load(Ordering::Acquire) {
                IRQ_FLAG_QUARANTINED
            } else {
                0
            };
            IrqRecord {
                line: binding.entry.line,
                flags,
                owner: binding.entry.owner.0,
                count: self.fires[slot].load(Ordering::Relaxed),
            }
            .to_le_bytes()
        })
    }

    /// Fire `line`: mask the controller, then advance the line's fire count
    /// every binding of it is woken by.
    ///
    /// **Mask-before-wake is the load-bearing invariant**
    /// (`docs/src/security/irq.md`): the controller-level mask is installed
    /// *before* a waiter can observe the fire, so the line cannot re-fire
    /// while its drivers drain their completions.
    ///
    /// # Errors
    ///
    /// * [`IrqError::ArchUnsupported`] if the controller's `mask`
    ///   returned [`MaskError::Unsupported`].
    /// * [`IrqError::LineOutOfRange`] if `controller.mask` returned
    ///   [`MaskError::OutOfRange`] — the arch port disagreed with
    ///   the table's `max_line`. A bug rather than a runtime
    ///   condition, but routed to a stable errno (fail closed, never panic).
    pub fn fire(&self, line: u32, controller: &dyn IrqController) -> Result<FireOutcome, IrqError> {
        // The entropy observer samples arrival timing first, as close to the
        // edge as possible; it is wait-free and touches nothing below.
        if let Ok(Some(observer)) = self.observer.get() {
            observer.on_irq(line);
        }
        controller.mask(line).map_err(|e| match e {
            MaskError::Unsupported => IrqError::ArchUnsupported,
            MaskError::OutOfRange => IrqError::LineOutOfRange,
        })?;
        // Interrupt context: only the lock-free per-line atomics. Taking
        // `Inner`'s lock here would deadlock a CPU whose parked task holds it.
        let slot = line as usize;
        let (Some(bound), Some(fires), Some(last_fire)) = (
            self.bound.get(slot),
            self.fires.get(slot),
            self.last_fire_ns.get(slot),
        ) else {
            return Ok(FireOutcome::Stray);
        };
        let now = self.now_ns();
        if let Some(now) = now {
            last_fire.store(now, Ordering::Relaxed);
        }
        // `mask` fenced before returning; advancing the count after it is
        // what a waiter's `SeqCst` take pairs with.
        fires.fetch_add(1, Ordering::SeqCst);
        if !bound.load(Ordering::SeqCst) {
            // Contained by the mask; the caller may audit the stray.
            return Ok(FireOutcome::Stray);
        }
        // A line firing past its rate budget stays masked and stops being
        // re-armed, so a never-quiesced or hostile source cannot peg a CPU
        // through the mask/wake/re-arm cycle.
        let outcome = match self.note_fire(slot, now) {
            Budget::Within => FireOutcome::Marked,
            Budget::Charged => FireOutcome::Charged,
            Budget::Quarantined => return Ok(FireOutcome::Quarantined),
        };
        self.owe_wake(slot);
        Ok(outcome)
    }

    /// Record one fire of `line` at `now` against its sliding-window rate
    /// budget, and say where that leaves it.
    ///
    /// Wait-free, for [`Self::fire`]'s interrupt context; inert until a
    /// clock is installed. Cross-CPU races on the count only shift the trip
    /// point by a few fires, immaterial against [`STORM_FIRE_BUDGET`].
    fn note_fire(&self, line: usize, now: Option<u64>) -> Budget {
        if self.quarantined[line].load(Ordering::Acquire) {
            return Budget::Quarantined;
        }
        let Some(now) = now else {
            return Budget::Within;
        };
        let start = self.storm_window_start_ns[line].load(Ordering::Relaxed);
        if now.saturating_sub(start) >= STORM_WINDOW_NS {
            self.storm_window_start_ns[line].store(now, Ordering::Relaxed);
            self.storm_fire_count[line].store(1, Ordering::Relaxed);
            return Budget::Within;
        }
        let count = self.storm_fire_count[line]
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        if count <= STORM_FIRE_BUDGET {
            return Budget::Within;
        }
        // While other devices may raise a kernel service's line, the storm is
        // theirs, silenced or not, since a driver can undo its silence: the
        // service's own device is serviced in the kernel, where nothing
        // re-arms a line that still asserts.
        if self.gated[line].load(Ordering::SeqCst) {
            return Budget::Charged;
        }
        self.quarantined[line].store(true, Ordering::Release);
        // Owed once: a waiter with no deadline would otherwise never hear.
        self.owe_wake(line);
        Budget::Quarantined
    }

    /// The installed clock's reading, or [`None`] before one is installed.
    #[must_use]
    pub fn now_ns(&self) -> Option<u64> {
        match self.clock.get() {
            Ok(Some(clock)) => Some(clock.now_ns()),
            _ => None,
        }
    }

    /// The instant, on the installed clock, the line bound to `handle` for
    /// `caller` last fired: [`None`] for a forged or foreign handle, or before
    /// a clock is installed or the line has fired.
    #[must_use]
    pub fn last_fire_ns(&self, handle: IrqHandle, caller: ProcessId) -> Option<u64> {
        let line = self.line_for(handle, caller)?;
        let at = self.last_fire_ns[line as usize].load(Ordering::Relaxed);
        (at != 0).then_some(at)
    }

    /// Whether the line bound to `handle` for `caller` has been
    /// quarantined by the runaway-line safety net.
    ///
    /// Owner-checked like [`Self::line_for`]: a forged or foreign handle
    /// reports `false`. A pure read, safe from any context.
    #[must_use]
    pub fn is_quarantined(&self, handle: IrqHandle, caller: ProcessId) -> bool {
        self.line_for(handle, caller)
            .is_some_and(|line| self.quarantined[line as usize].load(Ordering::Acquire))
    }

    /// Drop every binding owned by `process`, unmasking through `controller`
    /// a shared line it was holding masked once its other sharers are armed.
    ///
    /// Idempotent. Scoped to the process, not to one thread: a binding is a
    /// process resource like an open file. A device that may still be
    /// raising a shared line is silenced before this, or the line re-asserts
    /// as soon as it is unmasked.
    pub fn release_for(
        &self,
        process: ProcessId,
        controller: &dyn IrqController,
    ) -> ReleaseOutcome {
        let mut g = self.inner.write();
        let mut released = 0;
        // A search per binding rather than a list of them: this runs when a
        // process ends, where an allocation must not be able to fail it.
        loop {
            let next = g
                .bindings()
                .find(|binding| binding.entry.owner == process)
                .map(|binding| binding.entry.handle);
            let Some(handle) = next else {
                break;
            };
            self.drop_binding(&mut g, handle, controller);
            released += 1;
        }
        ReleaseOutcome { released }
    }

    /// `owner`'s binding on the lowest line above `after`, or on the lowest
    /// line of all when `after` is [`None`] — a cursor over one owner's
    /// bindings that holds the table lock only for each step.
    #[must_use]
    pub fn next_binding_of(&self, owner: ProcessId, after: Option<u32>) -> Option<IrqEntry> {
        let from = match after {
            Some(line) => line.checked_add(1)?,
            None => 0,
        };
        self.inner
            .read()
            .lines
            .get(from as usize..)?
            .iter()
            .flat_map(|held| &held.sharers)
            .find(|binding| binding.entry.owner == owner)
            .map(|binding| binding.entry)
    }

    /// Release the binding `handle`, returning whether `owner` still held it,
    /// unmasking as [`Self::release_for`] does.
    ///
    /// A parked [`Self::try_wait_step`] on the handle reports
    /// [`WaitStep::NotFound`] from its next poll. Keyed by handle, so a line
    /// the owner has since rebound is not released by a stale caller.
    pub fn release_binding(
        &self,
        handle: IrqHandle,
        owner: ProcessId,
        controller: &dyn IrqController,
    ) -> bool {
        let mut g = self.inner.write();
        if g.owned(handle, owner).is_none() {
            return false;
        }
        self.drop_binding(&mut g, handle, controller);
        true
    }

    /// Remove `handle`'s binding. The last binding of a line resets its
    /// lock-free state, so a late edge is a stray and a later bind starts
    /// clean; a binding that was holding a shared line masked lets the
    /// others' re-arm through.
    fn drop_binding(&self, g: &mut Inner, handle: IrqHandle, controller: &dyn IrqController) {
        let Some(line) = g.by_handle.remove(&handle.as_u64()) else {
            return;
        };
        let slot = line as usize;
        let Some(held) = g.lines.get_mut(slot) else {
            return;
        };
        let Some(at) = held.sharers.iter().position(|b| b.entry.handle == handle) else {
            return;
        };
        if !held.sharers[at].kernel && held.kernel_held() {
            // Silenced before it lets the line go: its device would otherwise
            // hold the kernel service's line up for as long as it asserts.
            if let Some(device) = held.device_of(held.sharers[at].origin) {
                device.gate.shut();
            }
        }
        let gone = held.sharers.remove(at);
        if gone.kernel {
            held.gated.clear();
            held.undriven = None;
            self.gated[slot].store(false, Ordering::SeqCst);
        }
        if held.sharers.is_empty() {
            self.bound[slot].store(false, Ordering::SeqCst);
            self.quarantined[slot].store(false, Ordering::SeqCst);
            self.storm_fire_count[slot].store(0, Ordering::SeqCst);
            self.storm_window_start_ns[slot].store(0, Ordering::SeqCst);
            return;
        }
        if gone.holds(self.fires[slot].load(Ordering::SeqCst)) {
            // Best-effort like every re-arm: a refusal leaves the line as it
            // was and each sharer's wait stays bounded by its deadline.
            let _ = self.unmask_if_armed(g, line, controller);
        }
    }

    /// Snapshot of an entry by handle, for diagnostic / audit
    /// emission only. Returns `None` if the handle is unknown.
    #[must_use]
    pub fn lookup(&self, handle: IrqHandle) -> Option<IrqEntry> {
        self.inner
            .read()
            .binding(handle)
            .map(|binding| binding.entry)
    }

    /// Whether `handle`'s binding has a fire it has not taken.
    ///
    /// Read-only: [`Self::try_wait_step`] and [`Self::take_fire`] take it.
    /// `false` for an unknown handle. Safe from any context, alongside an
    /// in-flight [`Self::fire`].
    #[must_use]
    pub fn ready_for(&self, handle: IrqHandle) -> bool {
        let g = self.inner.read();
        g.binding(handle).is_some_and(|binding| {
            let fires = self.fires[binding.entry.line as usize].load(Ordering::SeqCst);
            binding.taken.load(Ordering::SeqCst) < fires
        })
    }

    /// Take the fire `caller`'s binding `handle` has not taken, answering
    /// whether it had one. A silence of its device is left for
    /// [`Self::try_wait_step`] to report.
    pub fn take_fire(&self, handle: IrqHandle, caller: ProcessId) -> bool {
        let g = self.inner.read();
        g.owned(handle, caller).is_some_and(|binding| {
            binding.take(self.fires[binding.entry.line as usize].load(Ordering::SeqCst))
        })
    }

    /// Where `caller`'s binding `handle` stands for a wait-set member, in one
    /// lookup: [`None`] for a forged or foreign handle, or one released since
    /// the member was admitted. A pure read, safe from any context.
    #[must_use]
    pub fn member_state(&self, handle: IrqHandle, caller: ProcessId) -> Option<MemberState> {
        let g = self.inner.read();
        let binding = g.owned(handle, caller)?;
        let line = binding.entry.line;
        Some(if self.quarantined[line as usize].load(Ordering::Acquire) {
            MemberState::Quarantined { line }
        } else if binding.silenced.load(Ordering::SeqCst) {
            MemberState::Silenced
        } else {
            MemberState::Live { line }
        })
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    use alloc::sync::Arc;
    use core::cell::RefCell;

    extern crate std;

    #[global_allocator]
    static ALLOCATOR: tairix_fuzzseed::meter::Metered = tairix_fuzzseed::meter::Metered;

    /// A controller that cannot read its lines back says so, rather than
    /// reporting a line idle.
    #[test]
    fn a_controller_with_no_read_back_reports_no_line_state() {
        assert_eq!(UNSUPPORTED_CONTROLLER.line_state(9), None);
    }

    #[test]
    fn an_irq_page_the_heap_refuses_is_answered() {
        let t = IrqTable::new(15);
        t.bind(9, ProcessId(1)).expect("binds");
        assert_eq!(
            tairix_fuzzseed::meter::refusing_above(0, || t.records(0, 16)),
            Err(Errno::OutOfMemory)
        );
        assert_eq!(
            t.records(0, 16).map(|page| page.len()),
            Ok(IrqRecord::WIRE_LEN)
        );
    }

    #[test]
    fn a_bind_with_nothing_to_record_it_in_is_refused_and_leaves_no_trace() {
        let t = IrqTable::new(15);
        assert_eq!(
            tairix_fuzzseed::meter::refusing_above(0, || t.bind(9, ProcessId(1))),
            Err(IrqError::Exhausted)
        );
        assert!(t.is_empty());
        assert_eq!(t.owner_of_line(9), None);
        assert!(t.bind(9, ProcessId(1)).is_ok(), "and binds once it can");
    }

    /// What the deferred wake did: the bindings it told, the devices it
    /// silenced, and the drivers it had ended.
    type Told = (Vec<IrqHandle>, Vec<Silence>, Vec<(u32, u32)>);

    /// A keeper noting each silence and each driver it is to end, a process
    /// driving every node or none.
    #[derive(Default)]
    struct Recorder {
        driven: bool,
        admissions: u64,
        silences: RefCell<Vec<Silence>>,
        ended: RefCell<Vec<(u32, u32)>>,
    }

    impl Recorder {
        fn driving() -> Self {
            Self {
                driven: true,
                ..Self::default()
            }
        }

        fn deliver(&self, t: &IrqTable, ctl: &dyn IrqController) -> Told {
            let mut woken = Vec::new();
            t.deliver(ctl, self, &mut |handle| woken.push(handle));
            (woken, self.silences.take(), self.ended.take())
        }
    }

    impl SharerKeeper for Recorder {
        fn silenced(&self, silence: Silence) {
            self.silences.borrow_mut().push(silence);
        }

        fn driven(&self, _node: u32) -> bool {
            self.driven
        }

        fn admissions(&self) -> u64 {
            self.admissions
        }

        fn end_driver(&self, node: u32, line: u32) {
            self.ended.borrow_mut().push((node, line));
        }
    }

    /// The deferred wake, ending no driver: the bindings it told, and the
    /// devices it silenced.
    fn deliver(t: &IrqTable, ctl: &dyn IrqController) -> (Vec<IrqHandle>, Vec<Silence>) {
        let (woken, silences, ended) = Recorder::driving().deliver(t, ctl);
        assert!(ended.is_empty(), "ended {ended:?}");
        (woken, silences)
    }

    /// A fire is news to its own line's bindings alone, and once: a stray is
    /// news to none, and a second delivery finds nothing.
    #[test]
    fn a_fire_is_told_to_its_own_line_s_bindings_once() {
        let t = IrqTable::new(130);
        let ctl = MockController::ok();
        let low = t.bind(7, ProcessId(1)).expect("binds").handle;
        let high = t.bind(129, ProcessId(1)).expect("binds").handle;
        let quiet = t.bind(8, ProcessId(1)).expect("binds").handle;
        for line in [7, 129, 64] {
            let _ = t.fire(line, &ctl);
        }
        assert_eq!(deliver(&t, &ctl), (std::vec![low, high], Vec::new()));
        assert!(deliver(&t, &ctl).0.is_empty(), "told once");

        // One that took its fire before the wake reached it is told nothing.
        let _ = t.fire(8, &ctl);
        assert!(t.take_fire(quiet, ProcessId(1)));
        assert!(deliver(&t, &ctl).0.is_empty());
    }

    /// However many bindings share a line, each is told once, in bind order,
    /// and with the table free for what telling it does.
    #[test]
    fn a_line_with_more_bindings_than_a_batch_tells_every_one() {
        let t = IrqTable::new(15);
        let ctl = MockController::ok();
        let bound: Vec<IrqHandle> = (0..2 * DELIVERY_BATCH as u64 + 3)
            .map(|owner| t.bind(7, ProcessId(owner)).expect("binds").handle)
            .collect();
        let _ = t.fire(7, &ctl);
        let mut told = Vec::new();
        t.deliver(&ctl, &Recorder::default(), &mut |handle| {
            assert!(t.inner.try_write().is_some(), "told with the lock held");
            told.push(handle);
        });
        assert_eq!(told, bound);
    }

    /// A driver's device: whether it is raising its line, and how often the
    /// kernel shut its gate, which stops it.
    #[derive(Default)]
    struct Device {
        raised: AtomicBool,
        shut: AtomicU32,
    }

    impl Device {
        fn raise(&self, raised: bool) {
            self.raised.store(raised, Ordering::SeqCst);
        }

        fn shuts(&self) -> u32 {
            self.shut.load(Ordering::SeqCst)
        }

        fn sharer(self: &Arc<Self>, node: u32) -> Sharer {
            Sharer::new(node, Box::new(self.clone()))
        }
    }

    impl Gate for Arc<Device> {
        fn raised(&self) -> bool {
            self.raised.load(Ordering::SeqCst)
        }

        fn shut(&self) {
            self.raise(false);
            self.shut.fetch_add(1, Ordering::SeqCst);
        }
    }

    const SERVICE: ProcessId = ProcessId(0x5b6);
    const DRIVER: ProcessId = ProcessId(0x1_0000);
    const SHARING_NODE: u32 = 9;
    const LINE: u32 = 7;

    /// A kernel service binding `LINE`, letting `SHARING_NODE`'s driver join
    /// it, and that driver's device.
    fn shared_line() -> (IrqTable, BindOutcome, Arc<Device>) {
        let t = IrqTable::new(15);
        let device = Arc::new(Device::default());
        let service = t
            .bind_kernel(
                LINE,
                Some(Trigger::Level),
                SERVICE,
                std::vec![device.sharer(SHARING_NODE)],
            )
            .expect("binds");
        (t, service, device)
    }

    fn try_bind_driver(t: &IrqTable, node: u32) -> Result<BindOutcome, IrqError> {
        t.bind_wired(LINE, Trigger::Level, DRIVER, node)
    }

    fn bind_driver(t: &IrqTable) -> BindOutcome {
        try_bind_driver(t, SHARING_NODE).expect("joins")
    }

    /// The driver's device raises the line, which fires.
    fn raise(t: &IrqTable, device: &Device, ctl: &dyn IrqController) {
        device.raise(true);
        assert_eq!(t.fire(LINE, ctl), Ok(FireOutcome::Marked));
    }

    /// Ready the service's binding `handle` for a park now.
    fn settle(t: &IrqTable, handle: IrqHandle, ctl: &dyn IrqController) -> Settled {
        t.settle_shared(handle, SERVICE, t.now_ns(), ctl)
            .expect("the service's binding")
    }

    fn storm(t: &IrqTable, ctl: &dyn IrqController) -> FireOutcome {
        let mut outcome = FireOutcome::Marked;
        for _ in 0..=STORM_FIRE_BUDGET {
            outcome = t.fire(LINE, ctl).unwrap();
        }
        outcome
    }

    const HELD: Silence = Silence {
        owner: Some(DRIVER),
        node: SHARING_NODE,
        line: LINE,
        cause: SilenceCause::Hold,
    };
    const STORMED: Silence = Silence {
        cause: SilenceCause::Storm,
        ..HELD
    };
    const STORMED_UNBOUND: Silence = Silence {
        owner: None,
        ..STORMED
    };

    #[test]
    fn a_kernel_service_s_line_takes_only_a_sharer_it_can_silence() {
        let (t, service, _) = shared_line();
        assert_eq!(
            t.bind(LINE, DRIVER),
            Err(IrqError::LineAlreadyBound),
            "a binding with no node could hold it masked for ever"
        );
        assert_eq!(
            try_bind_driver(&t, SHARING_NODE + 1),
            Err(IrqError::LineAlreadyBound),
            "nor a node the service cannot silence"
        );
        assert!(try_bind_driver(&t, SHARING_NODE).is_ok());
        assert_eq!(
            t.bind_kernel(LINE, None, ProcessId(0x5b7), Vec::new()),
            Err(IrqError::LineAlreadyBound),
            "one kernel service a line"
        );
        assert!(t.release_binding(service.handle, SERVICE, &UnsupportedController));
        assert!(
            t.bind(LINE, ProcessId(0x1_0001)).is_ok(),
            "a plain line once it goes"
        );
    }

    #[test]
    fn a_kernel_service_takes_a_line_only_where_it_can_silence_every_sharer() {
        let t = IrqTable::new(15);
        bind_driver(&t);
        assert_eq!(
            t.bind_kernel(LINE, None, SERVICE, Vec::new()),
            Err(IrqError::LineAlreadyBound),
            "a driver already on it the service cannot silence"
        );
        let sharer = Arc::new(Device::default()).sharer(SHARING_NODE);
        assert!(t
            .bind_kernel(LINE, None, SERVICE, std::vec![sharer])
            .is_ok());
        t.set_clock(leak_clock(1_000)).unwrap();
        assert_eq!(
            storm(&t, &MockController::ok()),
            FireOutcome::Charged,
            "its storms the sharer's from then on"
        );
        t.bind(3, ProcessId(0x1_0001)).unwrap();
        assert_eq!(
            t.bind_kernel(3, None, SERVICE, Vec::new()),
            Err(IrqError::LineAlreadyBound),
            "nor one bound for no node"
        );
    }

    /// Regression: a driver had to come back for every fire of the line, so
    /// one busy with something else held up the disk sharing it for fires its
    /// own device had nothing to do with.
    #[test]
    fn a_fire_another_device_raised_neither_wakes_a_driver_nor_waits_for_it() {
        let (t, service, _) = shared_line();
        let ctl = MockController::ok();
        let driver = bind_driver(&t);
        for round in 1..=3 {
            assert_eq!(t.fire(LINE, &ctl), Ok(FireOutcome::Marked));
            assert_eq!(
                deliver(&t, &ctl),
                (std::vec![service.handle], Vec::new()),
                "the service alone is told"
            );
            assert!(!t.ready_for(driver.handle));
            assert_eq!(ctl.rearms().len(), round - 1, "masked until it has it");
            assert_eq!(
                t.try_wait_step(service.handle, SERVICE, 0, u64::MAX),
                WaitStep::Ready
            );
            assert_eq!(
                t.settle_shared(service.handle, SERVICE, Some(0), &ctl),
                Some(Settled::default()),
                "no driver holds it"
            );
            assert_eq!(ctl.rearms().len(), round);
        }

        // With the service idle too, nobody is left to hold it.
        let _ = t.idle(service.handle, SERVICE, &ctl);
        let before = ctl.rearms().len();
        let _ = t.fire(LINE, &ctl);
        assert!(deliver(&t, &ctl).0.is_empty());
        assert_eq!(ctl.rearms().len(), before + 1);
    }

    /// Regression: a driver finding its device's news by reading it never took
    /// the fire that brought it, and letting the line go then did nothing, so
    /// it held the line for as long as it went on working.
    #[test]
    fn a_driver_that_read_its_device_lets_the_line_go_without_waiting() {
        let (t, service, device) = shared_line();
        let ctl = MockController::ok();
        let driver = bind_driver(&t);
        raise(&t, &device, &ctl);
        assert_eq!(
            deliver(&t, &ctl).0,
            [service.handle, driver.handle],
            "its own device's fire"
        );
        let _ = t.try_wait_step(service.handle, SERVICE, 0, u64::MAX);
        let _ = t.rearm(service.handle, SERVICE, &ctl);
        assert!(ctl.rearms().is_empty(), "held until it is serviced");
        assert!(
            t.serviced(driver.handle, SERVICE, &ctl).is_none(),
            "owner-checked"
        );

        device.raise(false);
        assert_eq!(t.serviced(driver.handle, DRIVER, &ctl), Some(Ok(())));
        assert_eq!(ctl.rearms(), [LINE]);
        assert!(!t.ready_for(driver.handle), "the fire is answered");
    }

    /// An edge is raised once, so letting such a line go leaves a fire not yet
    /// taken where the next wait finds it.
    #[test]
    fn letting_an_edge_signalled_line_go_keeps_a_fire_not_yet_taken() {
        for message in [true, false] {
            let t = IrqTable::new(15);
            let ctl = MockController::ok();
            let bound = if message {
                t.bind(LINE, DRIVER)
            } else {
                t.bind_wired(LINE, Trigger::Edge, DRIVER, SHARING_NODE)
            }
            .expect("binds");
            let _ = t.fire(LINE, &ctl);
            assert_eq!(t.serviced(bound.handle, DRIVER, &ctl), Some(Ok(())));
            assert!(t.ready_for(bound.handle));
            assert!(ctl.rearms().is_empty(), "it is about to wake");
            assert!(t.take_fire(bound.handle, DRIVER));
            let _ = t.serviced(bound.handle, DRIVER, &ctl);
            assert_eq!(ctl.rearms(), [LINE]);
        }
    }

    /// The first binding decides how a line signals, as it configured it.
    #[test]
    fn a_later_binder_does_not_change_how_a_line_signals() {
        let t = IrqTable::new(15);
        let ctl = MockController::ok();
        bind_driver(&t);
        let late = t.bind(LINE, ProcessId(5)).expect("shares").handle;
        let _ = t.fire(LINE, &ctl);
        let _ = t.serviced(late, ProcessId(5), &ctl);
        assert!(!t.ready_for(late), "a level answered, as the line signals");
    }

    /// Regression: a driver away for longer than the budget was silenced for
    /// the disk's fires, its own device having raised none of them.
    #[test]
    fn a_driver_whose_device_is_quiet_is_never_silenced_however_long_it_is_away() {
        let (t, service, device) = shared_line();
        let clock = leak_clock(1_000);
        t.set_clock(clock).unwrap();
        let ctl = MockController::ok();
        bind_driver(&t);
        let _ = t.fire(LINE, &ctl);
        let _ = t.try_wait_step(service.handle, SERVICE, 1_000, u64::MAX);
        // Before the deferred wake has asked the device whose fire it was.
        clock.set(1_000 + 5 * SHARE_HOLD_NS);
        assert_eq!(settle(&t, service.handle, &ctl), Settled::default());
        assert_eq!(device.shuts(), 0);
        assert_eq!(ctl.rearms(), [LINE], "and the line goes on");
    }

    #[test]
    fn a_driver_leaving_its_device_unserviced_past_the_budget_is_silenced_and_told() {
        let (t, service, device) = shared_line();
        let clock = leak_clock(1_000);
        t.set_clock(clock).unwrap();
        let ctl = MockController::ok();
        let driver = bind_driver(&t);
        raise(&t, &device, &ctl);
        // The service takes the fire and comes back to wait; the driver does
        // not, so the line stays masked.
        assert_eq!(
            t.try_wait_step(service.handle, SERVICE, 1_000, u64::MAX),
            WaitStep::Ready
        );
        let held = settle(&t, service.handle, &ctl);
        assert!(held.silences.is_empty(), "within its budget");
        assert_eq!(held.due_ns, Some(1_000 + SHARE_HOLD_NS));
        assert_eq!(device.shuts(), 0);
        assert!(ctl.rearms().is_empty(), "masked while the driver holds it");
        let _ = deliver(&t, &ctl);

        clock.set(1_000 + SHARE_HOLD_NS);
        let settled = settle(&t, service.handle, &ctl);
        assert_eq!(*settled.silences, [HELD], "told as it is silenced");
        assert_eq!(settled.due_ns, None);
        assert_eq!(device.shuts(), 1, "its gate shut");
        assert_eq!(ctl.rearms(), [LINE], "and the line goes on for the service");
        assert_eq!(
            deliver(&t, &ctl).0,
            [driver.handle],
            "its waiter is owed the news"
        );

        assert_eq!(
            t.try_wait_step(driver.handle, DRIVER, 2_000, u64::MAX),
            WaitStep::Silenced
        );
        assert_eq!(
            t.try_wait_step(driver.handle, DRIVER, 2_000, 2_000),
            WaitStep::TimedOut,
            "told once, the fire it held taken with it"
        );
        assert_eq!(
            t.settle_shared(driver.handle, DRIVER, Some(9_999_999_999), &ctl),
            Some(Settled::default()),
            "a driver settles no one"
        );
    }

    /// However many drivers hold a line past the budget, each device is
    /// silenced and answered for once, those past a batch when the service
    /// next settles, which it is to do at once.
    #[test]
    fn more_devices_held_past_the_budget_than_a_batch_are_all_silenced() {
        let t = IrqTable::new(15);
        let clock = leak_clock(1_000);
        t.set_clock(clock).unwrap();
        let ctl = MockController::ok();
        let devices: Vec<Arc<Device>> = (0..DELIVERY_BATCH + 3).map(|_| Arc::default()).collect();
        let nodes = || (0_u32..).zip(&devices);
        let sharers = nodes().map(|(node, device)| device.sharer(node));
        let service = t
            .bind_kernel(LINE, Some(Trigger::Level), SERVICE, sharers.collect())
            .expect("binds")
            .handle;
        for (node, device) in nodes() {
            t.bind_wired(LINE, Trigger::Level, ProcessId(node.into()), node)
                .expect("joins");
            device.raise(true);
        }
        let _ = t.fire(LINE, &ctl);
        assert!(t.take_fire(service, SERVICE));
        clock.set(1_000 + SHARE_HOLD_NS);

        let first = settle(&t, service, &ctl);
        assert_eq!(first.due_ns, t.now_ns(), "the rest are due now");
        assert!(ctl.rearms().is_empty(), "and hold the line until then");
        let rest = settle(&t, service, &ctl);
        assert_eq!(rest.due_ns, None);
        assert_eq!(ctl.rearms(), [LINE]);
        let settles = [first, rest];
        let silenced = settles.iter().flat_map(|settled| &settled.silences);
        assert!(silenced
            .map(|silence| silence.node)
            .eq(nodes().map(|(node, _)| node)));
        assert!(devices.iter().all(|device| device.shuts() == 1));
    }

    /// A silenced driver's device is quiet, so a later fire is the service's
    /// alone to take: the line comes back on without the driver.
    #[test]
    fn a_silenced_sharer_holds_the_line_for_no_later_fire() {
        let (t, service, device) = shared_line();
        let clock = leak_clock(1_000);
        t.set_clock(clock).unwrap();
        let ctl = MockController::ok();
        let driver = bind_driver(&t);
        raise(&t, &device, &ctl);
        let _ = t.try_wait_step(service.handle, SERVICE, 1_000, u64::MAX);
        clock.set(1_000 + SHARE_HOLD_NS);
        assert_eq!(*settle(&t, service.handle, &ctl).silences, [HELD]);
        assert_eq!(ctl.rearms(), [LINE]);

        assert_eq!(t.fire(LINE, &ctl), Ok(FireOutcome::Marked));
        assert_eq!(
            t.try_wait_step(service.handle, SERVICE, 2_000, u64::MAX),
            WaitStep::Ready
        );
        let _ = t.rearm(service.handle, SERVICE, &ctl);
        assert_eq!(
            ctl.rearms(),
            [LINE, LINE],
            "on again with the driver untold"
        );

        // Told long after that fire, the driver holds nothing it could have
        // raised, so it is not silenced again before it can wait.
        clock.set(1_000 + 3 * SHARE_HOLD_NS);
        assert_eq!(
            t.try_wait_step(driver.handle, DRIVER, 3_000, u64::MAX),
            WaitStep::Silenced
        );
        assert_eq!(settle(&t, service.handle, &ctl), Settled::default());
        assert_eq!(
            t.try_wait_step(driver.handle, DRIVER, 3_000, 3_000),
            WaitStep::TimedOut,
            "the fire it was quiet through is not its to take"
        );
    }

    /// A wait set takes a member's fire but leaves its silence for the
    /// member's own wait to report.
    #[test]
    fn taking_a_fire_leaves_a_silence_to_be_told() {
        let (t, service, device) = shared_line();
        let clock = leak_clock(1_000);
        t.set_clock(clock).unwrap();
        let ctl = MockController::ok();
        let driver = bind_driver(&t);
        assert!(!t.take_fire(driver.handle, DRIVER), "nothing fired yet");
        raise(&t, &device, &ctl);
        assert!(t.ready_for(driver.handle));
        assert_eq!(
            t.member_state(driver.handle, DRIVER),
            Some(MemberState::Live { line: LINE })
        );
        clock.set(1_000 + SHARE_HOLD_NS);
        let _ = settle(&t, service.handle, &ctl);
        assert_eq!(
            t.member_state(driver.handle, DRIVER),
            Some(MemberState::Silenced)
        );
        assert_eq!(
            t.member_state(driver.handle, SERVICE),
            None,
            "owner-checked"
        );
        assert!(!t.take_fire(driver.handle, SERVICE), "owner-checked");

        assert!(t.take_fire(driver.handle, DRIVER));
        assert!(!t.ready_for(driver.handle), "a silence is no fire");
        assert_eq!(
            t.member_state(driver.handle, DRIVER),
            Some(MemberState::Silenced),
            "and is left standing"
        );
        assert_eq!(
            t.try_wait_step(driver.handle, DRIVER, 2_000, u64::MAX),
            WaitStep::Silenced
        );
        assert_eq!(
            t.member_state(driver.handle, DRIVER),
            Some(MemberState::Live { line: LINE })
        );
    }

    /// A kernel service with nothing to wait for holds up no fire of a driver
    /// it shares its line with, however many there are; busy again, the line's
    /// fires are its own to take.
    #[test]
    fn an_idle_service_holds_the_line_for_no_fire_of_another() {
        let (t, service, device) = shared_line();
        let ctl = MockController::ok();
        let driver = bind_driver(&t);
        assert!(t.idle(service.handle, SERVICE, &ctl).is_some());
        assert_eq!(ctl.rearms().len(), 1, "idle, it lets the line on");
        for round in 2..=3 {
            raise(&t, &device, &ctl);
            assert_eq!(deliver(&t, &ctl).0, [driver.handle], "it is not told");
            assert_eq!(ctl.rearms().len(), round - 1, "held by the driver");
            assert_eq!(
                t.try_wait_step(driver.handle, DRIVER, 0, u64::MAX),
                WaitStep::Ready
            );
            let _ = t.rearm(driver.handle, DRIVER, &ctl);
            assert_eq!(ctl.rearms().len(), round, "on again at each of its fires");
        }

        t.active(service.handle, SERVICE);
        raise(&t, &device, &ctl);
        let _ = t.try_wait_step(driver.handle, DRIVER, 0, u64::MAX);
        let _ = t.rearm(driver.handle, DRIVER, &ctl);
        assert_eq!(ctl.rearms().len(), 3, "held for the busy service");
        assert_eq!(
            t.try_wait_step(service.handle, SERVICE, 0, u64::MAX),
            WaitStep::Ready,
            "the fire since it went busy is its own"
        );
        let _ = t.rearm(service.handle, SERVICE, &ctl);
        assert_eq!(ctl.rearms().len(), 4);

        assert!(
            t.idle(driver.handle, DRIVER, &ctl).is_none(),
            "a service's alone"
        );
    }

    /// The gate sits in the driver's own register window, so a driver can
    /// turn its device back on before it is told: every fire meanwhile has
    /// the kernel shut it again.
    #[test]
    fn a_silenced_device_turned_back_on_is_silenced_again_at_the_next_fire() {
        let (t, service, device) = shared_line();
        let clock = leak_clock(1_000);
        t.set_clock(clock).unwrap();
        let ctl = MockController::ok();
        let driver = bind_driver(&t);
        raise(&t, &device, &ctl);
        let _ = t.try_wait_step(service.handle, SERVICE, 1_000, u64::MAX);
        clock.set(1_000 + SHARE_HOLD_NS);
        let _ = settle(&t, service.handle, &ctl);
        assert_eq!(device.shuts(), 1);

        let _ = t.fire(LINE, &ctl);
        let _ = deliver(&t, &ctl);
        assert_eq!(device.shuts(), 1, "still quiet, it is left alone");

        raise(&t, &device, &ctl);
        assert!(deliver(&t, &ctl).1.is_empty(), "shut again is no storm");
        assert_eq!(device.shuts(), 2);

        assert_eq!(
            t.try_wait_step(driver.handle, DRIVER, 2_000, u64::MAX),
            WaitStep::Silenced
        );
        raise(&t, &device, &ctl);
        let _ = deliver(&t, &ctl);
        assert_eq!(device.shuts(), 2, "told, it is its own again");
    }

    #[test]
    fn a_storm_on_a_shared_line_is_charged_to_its_sharers_silenced_or_not() {
        let (t, service, device) = shared_line();
        t.set_clock(leak_clock(1_000)).unwrap();
        let ctl = MockController::ok();
        let driver = bind_driver(&t);
        assert_eq!(storm(&t, &ctl), FireOutcome::Charged);
        assert!(!t.is_quarantined(service.handle, SERVICE));
        assert_eq!(
            deliver(&t, &ctl),
            (std::vec![service.handle, driver.handle], std::vec![STORMED]),
            "the deferred wake silences it, and its waiter is told"
        );
        assert!(deliver(&t, &ctl).1.is_empty(), "once");
        assert_eq!(device.shuts(), 1);

        // Silenced and untold, it is still the storm's: it may have undone
        // its silence, so the service's line is never the one quarantined.
        assert_eq!(storm(&t, &ctl), FireOutcome::Charged);
        assert!(t.take_fire(driver.handle, DRIVER));
        assert_eq!(
            deliver(&t, &ctl),
            (std::vec![service.handle, driver.handle], std::vec![STORMED]),
            "a silence is news of its own, the fires taken or not"
        );
        assert_eq!(
            t.try_wait_step(driver.handle, DRIVER, 1_000, u64::MAX),
            WaitStep::Silenced
        );
    }

    /// Regression: a device something before the kernel left raising the
    /// line, with no driver yet bound to it, stormed the service's line into
    /// quarantine and took the disk with it.
    #[test]
    fn a_device_nobody_drives_is_silenced_before_the_line_is_quarantined() {
        let (t, service, device) = shared_line();
        t.set_clock(leak_clock(1_000)).unwrap();
        let ctl = MockController::ok();
        let nobody = Recorder::default();
        let told = (
            std::vec![service.handle],
            std::vec![STORMED_UNBOUND],
            Vec::new(),
        );
        device.raise(true);
        assert_eq!(storm(&t, &ctl), FireOutcome::Charged);
        assert_eq!(nobody.deliver(&t, &ctl), told);
        assert_eq!(device.shuts(), 1);
        assert!(!t.is_quarantined(service.handle, SERVICE));

        // Nobody could have turned it back on, so the next is not its doing.
        assert_eq!(storm(&t, &ctl), FireOutcome::Charged);
        assert!(t.take_fire(service.handle, SERVICE));
        let rearmed = ctl.rearms().len();
        assert_eq!(
            nobody.deliver(&t, &ctl),
            told,
            "the service told, its fires taken or not"
        );
        assert!(t.is_quarantined(service.handle, SERVICE));
        assert_eq!(ctl.rearms().len(), rearmed, "and the line left masked");
        assert_eq!(t.fire(LINE, &ctl), Ok(FireOutcome::Quarantined));
    }

    #[test]
    fn a_kernel_service_s_line_nobody_may_share_is_quarantined_as_any_other() {
        let t = IrqTable::new(15);
        t.set_clock(leak_clock(1_000)).unwrap();
        let service = t.bind_kernel(LINE, None, SERVICE, Vec::new());
        assert_eq!(storm(&t, &MockController::ok()), FireOutcome::Quarantined);
        assert!(t.is_quarantined(service.expect("binds").handle, SERVICE));
    }

    /// Regression: a driver could turn its device on and end, storming the
    /// service's line with nobody left to charge it to, and the line went for
    /// it.
    #[test]
    fn a_driver_ending_with_its_device_turned_on_never_costs_the_line() {
        let (t, service, device) = shared_line();
        t.set_clock(leak_clock(1_000)).unwrap();
        let ctl = MockController::ok();
        for admissions in 1..=2 * STRIKES {
            device.raise(true);
            assert_eq!(storm(&t, &ctl), FireOutcome::Charged);
            let gone = Recorder {
                admissions: admissions.into(),
                ..Recorder::default()
            };
            assert_eq!(gone.deliver(&t, &ctl).1, [STORMED_UNBOUND]);
            assert_eq!(device.shuts(), admissions);
            assert!(!t.is_quarantined(service.handle, SERVICE));
        }
    }

    /// A device storming the line its third time in the strike window is one
    /// something keeps turning back on, so its driver is ended.
    ///
    /// Regression: only a driver that had bound the line was, so one that never
    /// did could storm the service's line into quarantine.
    #[test]
    fn the_driver_of_a_device_that_keeps_storming_is_ended_bound_or_not() {
        for (bound, silence) in [(true, STORMED), (false, STORMED_UNBOUND)] {
            let (t, service, device) = shared_line();
            t.set_clock(leak_clock(1_000)).unwrap();
            let ctl = MockController::ok();
            if bound {
                bind_driver(&t);
            }
            for _ in 1..STRIKES {
                assert_eq!(storm(&t, &ctl), FireOutcome::Charged);
                assert_eq!(deliver(&t, &ctl).1, [silence]);
            }
            assert_eq!(storm(&t, &ctl), FireOutcome::Charged);
            let (_, silences, ended) = Recorder::driving().deliver(&t, &ctl);
            assert_eq!(silences, [silence]);
            assert_eq!(ended, [(SHARING_NODE, LINE)]);
            assert_eq!(device.shuts(), STRIKES, "silenced at each storm");
            assert!(!t.is_quarantined(service.handle, SERVICE));

            // It runs on until its death lands, turning its device on again.
            assert_eq!(storm(&t, &ctl), FireOutcome::Charged);
            assert_eq!(deliver(&t, &ctl).1, [silence], "its count begun again");
        }
    }

    /// Regression: a driver being ended lost its binding at once, so it could
    /// turn its device back on before its death landed, with nothing left to
    /// silence it.
    #[test]
    fn an_ended_driver_s_device_is_silenced_as_its_death_lands() {
        let (t, _, device) = shared_line();
        t.set_clock(leak_clock(1_000)).unwrap();
        let ctl = MockController::ok();
        let driver = bind_driver(&t);
        for _ in 0..STRIKES {
            assert_eq!(storm(&t, &ctl), FireOutcome::Charged);
            let _ = Recorder::driving().deliver(&t, &ctl);
        }
        assert_eq!(
            t.member_state(driver.handle, DRIVER),
            Some(MemberState::Silenced),
            "its binding stands, holding the line for no fire"
        );
        device.raise(true);
        assert_eq!(t.release_for(DRIVER, &ctl).released, 1);
        assert!(!device.raised.load(Ordering::SeqCst));
        assert_eq!(device.shuts(), STRIKES + 1);
    }

    /// A process's end releases its interrupts through the table, and the
    /// kernel's records have locks of their own.
    #[test]
    fn the_keeper_is_asked_with_the_table_unlocked() {
        struct Unlocked<'a>(&'a IrqTable, RefCell<Vec<&'static str>>);
        impl Unlocked<'_> {
            fn note(&self, asked: &'static str) {
                assert!(self.0.inner.try_write().is_some(), "{asked} while locked");
                self.1.borrow_mut().push(asked);
            }
        }
        impl SharerKeeper for Unlocked<'_> {
            fn silenced(&self, _silence: Silence) {
                self.note("silenced");
            }
            fn driven(&self, _node: u32) -> bool {
                self.note("driven");
                true
            }
            fn admissions(&self) -> u64 {
                self.note("admissions");
                0
            }
            fn end_driver(&self, _node: u32, _line: u32) {
                self.note("end_driver");
            }
        }
        let (t, _, _) = shared_line();
        t.set_clock(leak_clock(1_000)).unwrap();
        let ctl = MockController::ok();
        for storms in 1..=STRIKES {
            let keeper = Unlocked(&t, RefCell::default());
            assert_eq!(storm(&t, &ctl), FireOutcome::Charged);
            t.deliver(&ctl, &keeper, &mut |_| {});
            let asked = keeper.1.take();
            assert_eq!(asked[..3], ["admissions", "driven", "silenced"]);
            assert_eq!(asked.get(3).is_some(), storms == STRIKES);
        }
    }

    /// Regression: the storm's count stood while it was answered, so each fire
    /// meanwhile, the disk's own among them, was charged as another, and one
    /// storm could end a driver.
    #[test]
    fn a_fire_as_a_storm_is_answered_is_not_charged_with_it() {
        struct Meanwhile<'a>(&'a IrqTable, RefCell<Vec<FireOutcome>>);
        impl SharerKeeper for Meanwhile<'_> {
            fn silenced(&self, _silence: Silence) {
                let outcome = self.0.fire(LINE, &MockController::ok());
                self.1.borrow_mut().push(outcome.expect("fires"));
            }
            fn driven(&self, _node: u32) -> bool {
                true
            }
            fn admissions(&self) -> u64 {
                0
            }
            fn end_driver(&self, node: u32, _line: u32) {
                panic!("ended the driver of node {node}");
            }
        }
        let (t, _, device) = shared_line();
        t.set_clock(leak_clock(1_000)).unwrap();
        let ctl = MockController::ok();
        let keeper = Meanwhile(&t, RefCell::default());
        assert_eq!(storm(&t, &ctl), FireOutcome::Charged);
        for _ in 0..=STRIKES {
            t.deliver(&ctl, &keeper, &mut |_| {});
        }
        assert_eq!(keeper.1.take(), [FireOutcome::Marked]);
        assert_eq!(device.shuts(), 1, "one storm, charged once");
    }

    /// Storms further apart than the strike window are separate faults, not a
    /// device turned back on.
    #[test]
    fn storms_apart_past_the_strike_window_never_end_the_driver() {
        let (t, _, _) = shared_line();
        let clock = leak_clock(1_000);
        t.set_clock(clock).unwrap();
        let ctl = MockController::ok();
        bind_driver(&t);
        for round in 0..2 * u64::from(STRIKES) {
            clock.set(1_000 + round * STRIKE_WINDOW_NS);
            assert_eq!(storm(&t, &ctl), FireOutcome::Charged);
            assert_eq!(deliver(&t, &ctl).1, [STORMED]);
        }
    }

    #[test]
    fn a_sharer_letting_the_line_go_is_silenced_first() {
        let (t, _, device) = shared_line();
        t.set_clock(leak_clock(1_000)).unwrap();
        let ctl = MockController::ok();
        bind_driver(&t);
        raise(&t, &device, &ctl);
        assert_eq!(t.release_for(DRIVER, &ctl).released, 1);
        assert_eq!(device.shuts(), 1, "silenced before it goes");
        assert_eq!(
            storm(&t, &ctl),
            FireOutcome::Charged,
            "and answerable for the line still"
        );
        // A plain line's driver is its own to silence.
        let plain = IrqTable::new(15);
        bind_driver(&plain);
        assert_eq!(plain.release_for(DRIVER, &ctl).released, 1);
    }

    /// Regression: the fire that quarantined a line was told to nobody, so a
    /// waiter with no deadline that had taken every one before it slept for
    /// ever.
    #[test]
    fn a_quarantined_line_s_waiters_are_told_once() {
        let t = IrqTable::new(15);
        t.set_clock(leak_clock(1_000)).unwrap();
        let ctl = MockController::ok();
        let bound = t.bind(LINE, DRIVER).unwrap().handle;
        for _ in 0..STORM_FIRE_BUDGET {
            assert_eq!(t.fire(LINE, &ctl), Ok(FireOutcome::Marked));
        }
        assert_eq!(deliver(&t, &ctl).0, [bound]);
        assert!(t.take_fire(bound, DRIVER));

        assert_eq!(t.fire(LINE, &ctl), Ok(FireOutcome::Quarantined));
        assert_eq!(deliver(&t, &ctl).0, [bound]);
        assert_eq!(
            t.try_wait_step(bound, DRIVER, 1_000, u64::MAX),
            WaitStep::Quarantined
        );
        assert_eq!(t.fire(LINE, &ctl), Ok(FireOutcome::Quarantined));
        assert!(deliver(&t, &ctl).0.is_empty(), "told once");
    }

    #[test]
    fn a_member_reads_quarantined_and_released_in_one_lookup() {
        let t = IrqTable::new(15);
        t.set_clock(leak_clock(1_000)).unwrap();
        let ctl = MockController::ok();
        let bound = t.bind(LINE, DRIVER).unwrap();
        assert_eq!(storm(&t, &ctl), FireOutcome::Quarantined);
        assert_eq!(
            t.member_state(bound.handle, DRIVER),
            Some(MemberState::Quarantined { line: LINE })
        );
        assert!(t.release_binding(bound.handle, DRIVER, &ctl));
        assert_eq!(t.member_state(bound.handle, DRIVER), None);
    }

    #[test]
    fn a_controller_routing_every_line_already_activates_each_as_it_is() {
        assert_eq!(UnsupportedController.activate(4), Ok(()));
        assert_eq!(UnsupportedController.activate(4), Ok(()));
    }

    #[test]
    fn an_activation_refused_for_want_of_a_vector_reads_as_an_exhausted_vector_space() {
        assert_eq!(ActivationError::Exhausted.to_errno(), Errno::OutOfRange);
        assert_eq!(ActivationError::OutOfRange.to_errno(), Errno::OutOfRange);
        assert_eq!(ActivationError::Unroutable.to_errno(), Errno::NotSupported);
    }

    #[test]
    fn a_controller_naming_no_trigger_gives_every_line_a_level() {
        assert_eq!(UnsupportedController.set_trigger(4, Trigger::Level), Ok(()));
        assert_eq!(
            UnsupportedController.set_trigger(4, Trigger::Edge),
            Err(MaskError::Unsupported)
        );
    }

    /// Deterministic mock controller. Records the sequence of
    /// `mask(line)` calls so tests can assert ordering against
    /// table state changes (the mask-before-wake invariant).
    struct MockController {
        calls: RefCell<Vec<u32>>,
        rearms: RefCell<Vec<u32>>,
        unsupported: bool,
        out_of_range_above: Option<u32>,
    }

    impl MockController {
        fn ok() -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                rearms: RefCell::new(Vec::new()),
                unsupported: false,
                out_of_range_above: None,
            }
        }

        fn unsupported() -> Self {
            Self {
                unsupported: true,
                ..Self::ok()
            }
        }

        fn with_max(max: u32) -> Self {
            Self {
                out_of_range_above: Some(max),
                ..Self::ok()
            }
        }

        fn calls(&self) -> Vec<u32> {
            self.calls.borrow().clone()
        }

        fn rearms(&self) -> Vec<u32> {
            self.rearms.borrow().clone()
        }
    }

    impl IrqController for MockController {
        fn mask(&self, line: u32) -> Result<(), MaskError> {
            if self.unsupported {
                return Err(MaskError::Unsupported);
            }
            if let Some(max) = self.out_of_range_above {
                if line > max {
                    return Err(MaskError::OutOfRange);
                }
            }
            self.calls.borrow_mut().push(line);
            Ok(())
        }

        fn rearm(&self, line: u32) -> Result<(), MaskError> {
            self.rearms.borrow_mut().push(line);
            Ok(())
        }
    }

    #[test]
    fn bind_mints_handle_and_records_owner() {
        let t = IrqTable::new(31);
        let out = t.bind(7, ProcessId(42)).expect("bind");
        assert_eq!(out.line, 7);
        assert_ne!(out.handle, IrqHandle::INVALID);
        let entry = t.lookup(out.handle).expect("present");
        assert_eq!(entry.line, 7);
        assert_eq!(entry.owner, ProcessId(42));
        assert!(!t.ready_for(out.handle));
    }

    #[test]
    fn owner_of_line_names_the_bound_task_and_is_none_when_unbound() {
        let t = IrqTable::new(31);
        // Unbound line: no owner.
        assert_eq!(t.owner_of_line(7), None);
        let _ = t.bind(7, ProcessId(42)).expect("bind");
        // Bound line: names the owner, without a caller check (any reader).
        assert_eq!(t.owner_of_line(7), Some(ProcessId(42)));
        // A different, still-unbound line stays None.
        assert_eq!(t.owner_of_line(8), None);
        // Releasing the owner's bindings makes the line unbound again.
        let _ = t.release_for(ProcessId(42), &MockController::ok());
        assert_eq!(t.owner_of_line(7), None);
    }

    #[test]
    fn records_report_bound_lines_with_counts_owners_and_paging() {
        let t = IrqTable::new(31);
        let ctl = MockController::ok();
        let _ = t.bind(5, ProcessId(7)).expect("bind 5");
        let _ = t.bind(10, ProcessId(9)).expect("bind 10");
        // Fire line 5 three times, line 10 once; each record counts every
        // edge on its line.
        for _ in 0..3 {
            t.fire(5, &ctl).expect("fire 5");
        }
        t.fire(10, &ctl).expect("fire 10");

        // The whole table: two records in ascending line order.
        let blob = t.records(0, 16).expect("a page");
        assert_eq!(blob.len(), 2 * IrqRecord::WIRE_LEN);
        let first = IrqRecord::from_bytes(&blob[..IrqRecord::WIRE_LEN]).expect("decode 0");
        let second = IrqRecord::from_bytes(&blob[IrqRecord::WIRE_LEN..]).expect("decode 1");
        assert_eq!(first.line, 5);
        assert_eq!(first.owner, 7);
        assert_eq!(first.count, 3);
        assert!(!first.is_quarantined());
        assert_eq!(second.line, 10);
        assert_eq!(second.owner, 9);
        assert_eq!(second.count, 1);

        // Paging: skip the first record, then a window past the end
        // terminates empty.
        let page = t.records(1, 16).expect("a page");
        assert_eq!(page.len(), IrqRecord::WIRE_LEN);
        let only = IrqRecord::from_bytes(&page).expect("decode page");
        assert_eq!(only.line, 10);
        assert!(t.records(2, 16).expect("a page").is_empty());
        assert!(t.records(99, 16).expect("a page").is_empty());

        // A limit of one takes only the first record.
        let capped = t.records(0, 1).expect("a page");
        assert_eq!(capped.len(), IrqRecord::WIRE_LEN);
    }

    #[test]
    fn records_report_a_quarantined_line() {
        let t = IrqTable::new(31);
        t.set_clock(leak_clock(0)).expect("clock");
        let ctl = MockController::ok();
        let _ = t.bind(5, ProcessId(7)).expect("bind");
        // Drive the line past its storm budget within one window so it
        // quarantines; the record must carry the flag.
        for _ in 0..=STORM_FIRE_BUDGET {
            let _ = t.fire(5, &ctl);
        }
        let blob = t.records(0, 16).expect("a page");
        let record = IrqRecord::from_bytes(&blob[..IrqRecord::WIRE_LEN]).expect("decode");
        assert_eq!(record.line, 5);
        assert!(record.is_quarantined());
        // Every edge is still counted, quarantined or not.
        assert!(record.count >= u64::from(STORM_FIRE_BUDGET));
    }

    #[test]
    fn an_owner_binds_a_line_once_and_others_share_it() {
        let t = IrqTable::new(31);
        let _ = t.bind(7, ProcessId(1)).unwrap();
        assert_eq!(t.bind(7, ProcessId(1)), Err(IrqError::LineAlreadyBound));
        let _ = t
            .bind(7, ProcessId(2))
            .expect("a second owner shares the line");
        assert_eq!(t.len(), 2);
        assert_eq!(t.owner_of_line(7), Some(ProcessId(1)), "the earliest");
        let blob = t.records(0, 16).expect("a page");
        assert_eq!(blob.len(), 2 * IrqRecord::WIRE_LEN, "one record each");
        let second = IrqRecord::from_bytes(&blob[IrqRecord::WIRE_LEN..]).expect("decode");
        assert_eq!((second.line, second.owner), (7, 2));
    }

    #[test]
    fn a_shared_line_wakes_every_sharer_and_unmasks_once_all_are_back() {
        let t = IrqTable::new(31);
        let ctl = MockController::ok();
        let a = t.bind(7, ProcessId(1)).unwrap().handle;
        let b = t.bind(7, ProcessId(2)).unwrap().handle;
        assert_eq!(t.fire(7, &ctl), Ok(FireOutcome::Marked));
        assert_eq!(t.try_wait_step(a, ProcessId(1), 0, 1), WaitStep::Ready);
        assert_eq!(t.try_wait_step(b, ProcessId(2), 0, 1), WaitStep::Ready);
        assert_eq!(t.try_wait_step(a, ProcessId(1), 0, 1), WaitStep::Continue);
        assert_eq!(t.rearm(a, ProcessId(1), &ctl), Some(Ok(())));
        assert!(ctl.rearms().is_empty(), "the other sharer is still busy");
        assert_eq!(t.try_wait_step(b, ProcessId(2), 0, 1), WaitStep::Continue);
        assert_eq!(t.rearm(b, ProcessId(2), &ctl), Some(Ok(())));
        assert_eq!(ctl.rearms(), std::vec![7]);
    }

    #[test]
    fn a_binding_with_a_fire_to_take_rearms_nothing() {
        let t = IrqTable::new(31);
        let ctl = MockController::ok();
        let a = t.bind(7, ProcessId(1)).unwrap().handle;
        t.fire(7, &ctl).unwrap();
        assert_eq!(t.rearm(a, ProcessId(1), &ctl), Some(Ok(())));
        assert!(ctl.rearms().is_empty(), "it is about to wake");
        assert_eq!(t.try_wait_step(a, ProcessId(1), 0, 1), WaitStep::Ready);
        assert_eq!(t.rearm(a, ProcessId(1), &ctl), Some(Ok(())));
        assert_eq!(ctl.rearms(), std::vec![7]);
        assert_eq!(t.rearm(a, ProcessId(2), &ctl), None, "another task's");
    }

    #[test]
    fn a_late_sharer_takes_no_earlier_fire() {
        let t = IrqTable::new(31);
        let ctl = MockController::ok();
        let a = t.bind(7, ProcessId(1)).unwrap().handle;
        t.fire(7, &ctl).unwrap();
        let b = t.bind(7, ProcessId(2)).unwrap().handle;
        assert_eq!(t.try_wait_step(b, ProcessId(2), 0, 1), WaitStep::Continue);
        assert_eq!(t.try_wait_step(a, ProcessId(1), 0, 1), WaitStep::Ready);
    }

    #[test]
    fn a_departing_sharer_that_held_the_line_masked_lets_the_others_through() {
        let t = IrqTable::new(31);
        let ctl = MockController::ok();
        let a = t.bind(7, ProcessId(1)).unwrap().handle;
        let b = t.bind(7, ProcessId(2)).unwrap().handle;
        t.fire(7, &ctl).unwrap();
        assert_eq!(t.try_wait_step(a, ProcessId(1), 0, 1), WaitStep::Ready);
        let _ = t.rearm(a, ProcessId(1), &ctl);
        assert!(ctl.rearms().is_empty());
        assert!(t.release_binding(b, ProcessId(2), &ctl));
        assert_eq!(ctl.rearms(), std::vec![7], "the departed sharer owed it");
    }

    #[test]
    fn a_departing_sharer_that_owed_nothing_unmasks_nothing() {
        let t = IrqTable::new(31);
        let ctl = MockController::ok();
        let a = t.bind(7, ProcessId(1)).unwrap().handle;
        let _ = t.bind(7, ProcessId(2)).unwrap();
        let _ = t.rearm(a, ProcessId(1), &ctl);
        assert_eq!(ctl.rearms(), std::vec![7], "both armed from the start");
        assert_eq!(t.release_for(ProcessId(2), &ctl).released, 1);
        assert_eq!(ctl.rearms(), std::vec![7]);
        assert_eq!(t.owner_of_line(7), Some(ProcessId(1)));
    }

    #[test]
    fn a_quarantined_line_is_never_rearmed() {
        let t = IrqTable::new(31);
        t.set_clock(leak_clock(0)).expect("clock");
        let ctl = MockController::ok();
        let a = t.bind(7, ProcessId(1)).unwrap().handle;
        for _ in 0..=STORM_FIRE_BUDGET {
            let _ = t.fire(7, &ctl);
        }
        let _ = t.try_wait_step(a, ProcessId(1), 0, 1);
        assert_eq!(t.rearm(a, ProcessId(1), &ctl), Some(Ok(())));
        assert!(ctl.rearms().is_empty());
    }

    #[test]
    fn bind_refuses_out_of_range_line() {
        let t = IrqTable::new(15);
        assert_eq!(t.bind(16, ProcessId(1)), Err(IrqError::LineOutOfRange));
        // Boundary case: max_line itself is accepted.
        let _ = t.bind(15, ProcessId(1)).expect("boundary accepted");
    }

    #[test]
    fn try_wait_step_returns_continue_when_no_ready_and_not_expired() {
        let t = IrqTable::new(31);
        let out = t.bind(7, ProcessId(42)).unwrap();
        assert_eq!(
            t.try_wait_step(out.handle, ProcessId(42), 0, 1_000),
            WaitStep::Continue
        );
    }

    #[test]
    fn try_wait_step_returns_ready_after_fire_and_consumes_flag() {
        let t = IrqTable::new(31);
        let ctl = MockController::ok();
        let out = t.bind(7, ProcessId(42)).unwrap();
        assert_eq!(t.fire(7, &ctl), Ok(FireOutcome::Marked));
        // The first poll takes the fire.
        assert_eq!(
            t.try_wait_step(out.handle, ProcessId(42), 0, 1_000),
            WaitStep::Ready
        );
        // Second poll without another fire is Continue.
        assert_eq!(
            t.try_wait_step(out.handle, ProcessId(42), 0, 1_000),
            WaitStep::Continue
        );
    }

    #[test]
    fn try_wait_step_returns_timed_out_when_now_meets_deadline() {
        let t = IrqTable::new(31);
        let out = t.bind(7, ProcessId(42)).unwrap();
        assert_eq!(
            t.try_wait_step(out.handle, ProcessId(42), 1_000, 1_000),
            WaitStep::TimedOut
        );
    }

    #[test]
    fn try_wait_step_returns_not_found_on_forged_handle() {
        let t = IrqTable::new(31);
        // No bind: any handle is unknown.
        assert_eq!(
            t.try_wait_step(IrqHandle::from_raw(0xDEAD_BEEF), ProcessId(42), 0, 1_000),
            WaitStep::NotFound
        );
    }

    #[test]
    fn try_wait_step_returns_not_found_on_handle_minted_for_another_task() {
        let t = IrqTable::new(31);
        let out = t.bind(7, ProcessId(42)).unwrap();
        // Same handle, different caller — forgery defence.
        assert_eq!(
            t.try_wait_step(out.handle, ProcessId(99), 0, 1_000),
            WaitStep::NotFound
        );
    }

    #[test]
    fn ready_beats_timeout_in_a_tie() {
        let t = IrqTable::new(31);
        let ctl = MockController::ok();
        let out = t.bind(7, ProcessId(42)).unwrap();
        t.fire(7, &ctl).unwrap();
        // The wake-up happened; even though `now == deadline` we
        // must surface `Ready` rather than `TimedOut`.
        assert_eq!(
            t.try_wait_step(out.handle, ProcessId(42), 1_000, 1_000),
            WaitStep::Ready
        );
    }

    #[test]
    fn fire_returns_stray_when_no_binding_but_still_masks() {
        let t = IrqTable::new(31);
        let ctl = MockController::ok();
        assert_eq!(t.fire(7, &ctl), Ok(FireOutcome::Stray));
        // Mask still happened — the controller-level write is
        // load-bearing even for stray edges.
        assert_eq!(ctl.calls(), std::vec![7]);
    }

    #[test]
    fn fire_returns_arch_unsupported_when_controller_unsupported() {
        let t = IrqTable::new(31);
        let ctl = MockController::unsupported();
        let _ = t.bind(7, ProcessId(42)).unwrap();
        assert_eq!(t.fire(7, &ctl), Err(IrqError::ArchUnsupported));
    }

    #[test]
    fn fire_returns_out_of_range_when_controller_rejects_line() {
        let t = IrqTable::new(31);
        let ctl = MockController::with_max(5);
        assert_eq!(t.fire(7, &ctl), Err(IrqError::LineOutOfRange));
    }

    #[test]
    fn mask_is_observed_before_wake() {
        // The binding must not read as ready while the controller's mask is
        // still in flight.
        struct OrderingProbe<'a> {
            table: &'a IrqTable,
            handle: IrqHandle,
            observed_ready_during_mask: RefCell<Option<bool>>,
        }
        impl IrqController for OrderingProbe<'_> {
            fn mask(&self, _line: u32) -> Result<(), MaskError> {
                *self.observed_ready_during_mask.borrow_mut() =
                    Some(self.table.ready_for(self.handle));
                Ok(())
            }
        }
        let t = IrqTable::new(31);
        let handle = t.bind(7, ProcessId(42)).unwrap().handle;
        let probe = OrderingProbe {
            table: &t,
            handle,
            observed_ready_during_mask: RefCell::new(None),
        };
        t.fire(7, &probe).unwrap();
        assert_eq!(
            *probe.observed_ready_during_mask.borrow(),
            Some(false),
            "not ready while the mask is executing"
        );
        assert!(t.ready_for(handle));
    }

    #[test]
    fn release_for_evicts_bindings_and_returns_subsequent_wait_with_not_found() {
        let t = IrqTable::new(31);
        let a = t.bind(7, ProcessId(42)).unwrap();
        let b = t.bind(9, ProcessId(42)).unwrap();
        let c = t.bind(10, ProcessId(99)).unwrap();
        let ctl = MockController::ok();
        assert_eq!(t.release_for(ProcessId(42), &ctl).released, 2);
        // Releases are idempotent.
        assert_eq!(t.release_for(ProcessId(42), &ctl).released, 0);
        // 42's handles are now unknown.
        assert_eq!(
            t.try_wait_step(a.handle, ProcessId(42), 0, 1_000),
            WaitStep::NotFound
        );
        assert_eq!(
            t.try_wait_step(b.handle, ProcessId(42), 0, 1_000),
            WaitStep::NotFound
        );
        // 99's binding survives.
        assert_eq!(
            t.try_wait_step(c.handle, ProcessId(99), 0, 1_000),
            WaitStep::Continue
        );
    }

    #[test]
    fn the_owner_cursor_visits_only_the_owners_bindings_in_line_order() {
        let t = IrqTable::new(31);
        let low = t.bind(3, ProcessId(42)).unwrap();
        let _ = t.bind(5, ProcessId(99)).unwrap();
        let high = t.bind(9, ProcessId(42)).unwrap();

        let first = t.next_binding_of(ProcessId(42), None).unwrap();
        assert_eq!(first.handle, low.handle);
        let second = t.next_binding_of(ProcessId(42), Some(first.line)).unwrap();
        assert_eq!(second.handle, high.handle);
        assert_eq!(t.next_binding_of(ProcessId(42), Some(second.line)), None);
        assert_eq!(t.next_binding_of(ProcessId(42), Some(u32::MAX)), None);
    }

    #[test]
    fn a_released_binding_fails_its_wait_and_frees_its_line() {
        let t = IrqTable::new(31);
        let mine = t.bind(7, ProcessId(42)).unwrap();
        let other = t.bind(8, ProcessId(42)).unwrap();
        let controller = MockController::ok();

        assert!(
            !t.release_binding(mine.handle, ProcessId(99), &controller),
            "another owner releases nothing"
        );
        assert!(t.release_binding(mine.handle, ProcessId(42), &controller));
        assert!(
            !t.release_binding(mine.handle, ProcessId(42), &controller),
            "idempotent"
        );
        assert_eq!(
            t.try_wait_step(mine.handle, ProcessId(42), 0, 1_000),
            WaitStep::NotFound
        );
        assert_eq!(
            t.try_wait_step(other.handle, ProcessId(42), 0, 1_000),
            WaitStep::Continue,
            "only the named binding goes"
        );
        assert_eq!(t.fire(7, &controller), Ok(FireOutcome::Stray), "unbound");
        assert!(
            t.bind(7, ProcessId(42)).is_ok(),
            "its owner may bind it again"
        );
    }

    #[test]
    fn a_stale_handle_does_not_release_the_line_rebound_under_a_new_one() {
        let t = IrqTable::new(31);
        let ctl = MockController::ok();
        let old = t.bind(7, ProcessId(42)).unwrap();
        assert!(t.release_binding(old.handle, ProcessId(42), &ctl));
        let new = t.bind(7, ProcessId(42)).unwrap();
        assert!(!t.release_binding(old.handle, ProcessId(42), &ctl));
        assert_eq!(
            t.try_wait_step(new.handle, ProcessId(42), 0, 1_000),
            WaitStep::Continue
        );
    }

    #[test]
    fn lookup_returns_none_for_unknown_handle() {
        let t = IrqTable::new(31);
        assert!(t.lookup(IrqHandle::from_raw(0xDEAD)).is_none());
    }

    #[test]
    fn len_and_is_empty_track_bindings() {
        let t = IrqTable::new(31);
        assert!(t.is_empty());
        let _ = t.bind(7, ProcessId(1)).unwrap();
        assert_eq!(t.len(), 1);
        assert!(!t.is_empty());
        let _ = t.bind(8, ProcessId(2)).unwrap();
        assert_eq!(t.len(), 2);
        let ctl = MockController::ok();
        t.release_for(ProcessId(1), &ctl);
        assert_eq!(t.len(), 1);
        t.release_for(ProcessId(2), &ctl);
        assert!(t.is_empty());
    }

    #[test]
    fn max_line_is_reported() {
        let t = IrqTable::new(23);
        assert_eq!(t.max_line(), 23);
    }

    #[test]
    fn handles_are_unique_across_rebinds() {
        let t = IrqTable::new(31);
        let a = t.bind(7, ProcessId(1)).unwrap();
        t.release_for(ProcessId(1), &MockController::ok());
        let b = t.bind(7, ProcessId(1)).unwrap();
        assert_ne!(a.handle, b.handle, "fresh bind must mint a fresh handle");
    }

    use core::sync::atomic::{AtomicU32, AtomicU64};

    /// Test observer: counts calls and remembers the last line, so a test can
    /// assert `fire` notified it. Interior-atomic so it is `Sync`, mirroring
    /// the production entropy observer's shape.
    struct CountingObserver {
        calls: AtomicU32,
        last_line: AtomicU64,
    }

    impl CountingObserver {
        fn new() -> Self {
            Self {
                calls: AtomicU32::new(0),
                last_line: AtomicU64::new(u64::MAX),
            }
        }
    }

    impl IrqDispatchObserver for CountingObserver {
        fn on_irq(&self, line: u32) {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.last_line.store(u64::from(line), Ordering::Relaxed);
        }
    }

    #[test]
    fn observer_is_notified_on_every_fire_including_strays() {
        let t = IrqTable::new(31);
        let obs: &'static CountingObserver =
            alloc::boxed::Box::leak(alloc::boxed::Box::new(CountingObserver::new()));
        t.set_observer(obs).expect("first install succeeds");
        let ctl = MockController::ok();
        // Bound line: fire notifies the observer.
        let _ = t.bind(7, ProcessId(1)).unwrap();
        t.fire(7, &ctl).expect("fire bound line");
        assert_eq!(obs.calls.load(Ordering::Relaxed), 1);
        assert_eq!(obs.last_line.load(Ordering::Relaxed), 7);
        // Stray (unbound) line: still an arrival, still fed to the observer.
        assert_eq!(t.fire(9, &ctl), Ok(FireOutcome::Stray));
        assert_eq!(obs.calls.load(Ordering::Relaxed), 2);
        assert_eq!(obs.last_line.load(Ordering::Relaxed), 9);
    }

    #[test]
    fn set_observer_is_set_once() {
        let t = IrqTable::new(31);
        let a: &'static CountingObserver =
            alloc::boxed::Box::leak(alloc::boxed::Box::new(CountingObserver::new()));
        let b: &'static CountingObserver =
            alloc::boxed::Box::leak(alloc::boxed::Box::new(CountingObserver::new()));
        assert_eq!(t.set_observer(a), Ok(()));
        assert_eq!(t.set_observer(b), Err(ObserverAlreadyInstalled));
    }

    #[test]
    fn fire_without_observer_is_a_noop() {
        // The observer is optional: a table with none installed fires exactly
        // as before (no panic, correct outcome).
        let t = IrqTable::new(31);
        let ctl = MockController::ok();
        let _ = t.bind(3, ProcessId(1)).unwrap();
        assert_eq!(t.fire(3, &ctl), Ok(FireOutcome::Marked));
    }

    /// Test monotonic clock with a settable time, so the runaway-line
    /// rate accounting can be driven deterministically. Interior-atomic so
    /// it is `Sync`, mirroring the production clock's shape.
    struct MockClock {
        now: AtomicU64,
    }

    impl MockClock {
        fn at(now: u64) -> Self {
            Self {
                now: AtomicU64::new(now),
            }
        }
        fn set(&self, now: u64) {
            self.now.store(now, Ordering::Relaxed);
        }
    }

    impl MonotonicClock for MockClock {
        fn now_ns(&self) -> u64 {
            self.now.load(Ordering::Relaxed)
        }
    }

    fn leak_clock(now: u64) -> &'static MockClock {
        alloc::boxed::Box::leak(alloc::boxed::Box::new(MockClock::at(now)))
    }

    #[test]
    fn a_fire_stamps_its_line_for_the_owner_alone() {
        let t = IrqTable::new(31);
        let ctl = MockController::ok();
        let out = t.bind(7, ProcessId(1)).unwrap();
        assert_eq!(t.fire(7, &ctl), Ok(FireOutcome::Marked));
        assert_eq!(
            t.last_fire_ns(out.handle, ProcessId(1)),
            None,
            "no clock yet"
        );

        let clock = leak_clock(500);
        t.set_clock(clock).expect("clock installs once");
        assert_eq!(
            t.last_fire_ns(out.handle, ProcessId(1)),
            None,
            "not fired since"
        );
        assert_eq!(t.fire(7, &ctl), Ok(FireOutcome::Marked));
        clock.set(900);
        assert_eq!(t.fire(7, &ctl), Ok(FireOutcome::Marked));
        assert_eq!(t.last_fire_ns(out.handle, ProcessId(1)), Some(900));
        assert_eq!(
            t.last_fire_ns(out.handle, ProcessId(2)),
            None,
            "a foreign caller"
        );
    }

    #[test]
    fn without_a_clock_a_line_is_never_quarantined() {
        // Rate accounting is inert until a clock is installed: even far past
        // the budget every fire is delivered exactly as before.
        let t = IrqTable::new(31);
        let ctl = MockController::ok();
        let out = t.bind(7, ProcessId(1)).unwrap();
        for _ in 0..(STORM_FIRE_BUDGET + 10) {
            assert_eq!(t.fire(7, &ctl), Ok(FireOutcome::Marked));
        }
        assert_eq!(
            t.try_wait_step(out.handle, ProcessId(1), 0, u64::MAX),
            WaitStep::Ready
        );
        assert!(!t.is_quarantined(out.handle, ProcessId(1)));
    }

    #[test]
    fn a_line_firing_past_its_budget_in_one_window_is_quarantined() {
        let t = IrqTable::new(31);
        t.set_clock(leak_clock(0)).expect("clock installs once");
        let ctl = MockController::ok();
        let out = t.bind(7, ProcessId(1)).unwrap();
        // Every fire lands at the same instant (one window). The budget-th
        // is still delivered; the one past it trips the quarantine.
        for _ in 0..STORM_FIRE_BUDGET {
            assert_eq!(t.fire(7, &ctl), Ok(FireOutcome::Marked));
        }
        assert_eq!(t.fire(7, &ctl), Ok(FireOutcome::Quarantined));
        // The tripping fire delivered no wake, and the waiter observes the
        // terminal, fail-closed quarantine rather than a ready or a spin.
        assert!(t.is_quarantined(out.handle, ProcessId(1)));
        assert_eq!(
            t.try_wait_step(out.handle, ProcessId(1), 0, u64::MAX),
            WaitStep::Quarantined
        );
        // A quarantined line keeps reporting quarantined and never re-delivers.
        assert_eq!(t.fire(7, &ctl), Ok(FireOutcome::Quarantined));
    }

    #[test]
    fn fires_spread_across_windows_never_trip_the_budget() {
        // A busy-but-healthy line: it fires the full budget, then the window
        // rolls over and the count resets, so it is never quarantined.
        let t = IrqTable::new(31);
        let clock = leak_clock(0);
        t.set_clock(clock).expect("clock installs once");
        let ctl = MockController::ok();
        let out = t.bind(7, ProcessId(1)).unwrap();
        for window in 0..4u64 {
            clock.set(window * STORM_WINDOW_NS);
            for _ in 0..STORM_FIRE_BUDGET {
                assert_eq!(t.fire(7, &ctl), Ok(FireOutcome::Marked));
                // Take each fire, as a driver servicing every interrupt does.
                let _ = t.try_wait_step(out.handle, ProcessId(1), 0, u64::MAX);
            }
        }
        assert!(!t.is_quarantined(out.handle, ProcessId(1)));
    }

    #[test]
    fn a_fresh_bind_clears_a_previous_quarantine() {
        let t = IrqTable::new(31);
        t.set_clock(leak_clock(0)).expect("clock installs once");
        let ctl = MockController::ok();
        let first = t.bind(7, ProcessId(1)).unwrap();
        for _ in 0..=STORM_FIRE_BUDGET {
            let _ = t.fire(7, &ctl);
        }
        assert!(t.is_quarantined(first.handle, ProcessId(1)));
        // The driver releases and rebinds the line to recover it.
        t.release_for(ProcessId(1), &ctl);
        let second = t.bind(7, ProcessId(1)).unwrap();
        assert!(!t.is_quarantined(second.handle, ProcessId(1)));
        assert_eq!(t.fire(7, &ctl), Ok(FireOutcome::Marked));
        assert_eq!(
            t.try_wait_step(second.handle, ProcessId(1), 0, u64::MAX),
            WaitStep::Ready
        );
    }

    #[test]
    fn is_quarantined_owner_checks_and_ignores_unknown_handles() {
        let t = IrqTable::new(31);
        t.set_clock(leak_clock(0)).expect("clock installs once");
        let ctl = MockController::ok();
        let out = t.bind(7, ProcessId(1)).unwrap();
        for _ in 0..=STORM_FIRE_BUDGET {
            let _ = t.fire(7, &ctl);
        }
        // Owner sees the quarantine; a foreign task and a forged handle do
        // not (identify before acting).
        assert!(t.is_quarantined(out.handle, ProcessId(1)));
        assert!(!t.is_quarantined(out.handle, ProcessId(2)));
        assert!(!t.is_quarantined(IrqHandle::from_raw(0xDEAD), ProcessId(1)));
    }

    #[test]
    fn set_clock_is_set_once() {
        let t = IrqTable::new(31);
        assert_eq!(t.set_clock(leak_clock(0)), Ok(()));
        assert_eq!(t.set_clock(leak_clock(0)), Err(ObserverAlreadyInstalled));
    }

    /// Two sharers coming back at once each store their own arm before they
    /// read the other's, so at least one of them unmasks the line: the
    /// store-buffering pairing in `unmask_if_armed`, run on real threads:
    /// these are `core` atomics, which no model interleaves.
    #[test]
    fn two_sharers_returning_at_once_never_both_leave_the_line_masked() {
        use std::sync::Arc;

        struct Counting(AtomicU64);
        impl IrqController for Counting {
            fn mask(&self, _line: u32) -> Result<(), MaskError> {
                Ok(())
            }
            fn rearm(&self, _line: u32) -> Result<(), MaskError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        }

        const ROUNDS: u64 = 400_000;
        let table = Arc::new(IrqTable::new(7));
        let ctl = Arc::new(Counting(AtomicU64::new(0)));
        let owners = [ProcessId(1), ProcessId(2)];
        let handles = owners.map(|owner| table.bind(1, owner).unwrap().handle);
        let round = Arc::new(AtomicU64::new(0));
        let done = Arc::new(AtomicU64::new(0));
        let workers: Vec<_> = (0..2)
            .map(|i| {
                let (table, ctl, round, done) =
                    (table.clone(), ctl.clone(), round.clone(), done.clone());
                let (handle, owner) = (handles[i], owners[i]);
                std::thread::spawn(move || {
                    for r in 1..=ROUNDS {
                        while round.load(Ordering::Acquire) != r {
                            core::hint::spin_loop();
                        }
                        let _ = table.rearm(handle, owner, &*ctl);
                        done.fetch_add(1, Ordering::AcqRel);
                    }
                })
            })
            .collect();
        for r in 1..=ROUNDS {
            table.fire(1, &*ctl).unwrap();
            for (handle, owner) in handles.iter().zip(owners) {
                assert_eq!(table.try_wait_step(*handle, owner, 0, 1), WaitStep::Ready);
            }
            let before = ctl.0.load(Ordering::SeqCst);
            round.store(r, Ordering::Release);
            while done.load(Ordering::Acquire) != 2 * r {
                core::hint::spin_loop();
            }
            assert!(
                ctl.0.load(Ordering::SeqCst) > before,
                "round {r}: both sharers left the line masked"
            );
        }
        for worker in workers {
            worker.join().unwrap();
        }
    }
}
