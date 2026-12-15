//! Resumable kernel-thread task runtime (`plans/SPAWN.md` SP1).
//!
//! A `kernel/sched` task is admitted with a body closure
//! `FnMut(&mut TaskContext) -> TaskAction` that the scheduler invokes
//! once per dispatch step. That contract alone has no
//! notion of a task that *suspends mid-execution and later resumes*: the
//! body runs to a `TaskAction` and returns every time. Real multitasking
//! — and, ultimately, two EL0 user tasks timesharing a CPU
//! (`plans/SPAWN.md` SP2) — needs a task that owns a kernel stack and can
//! be parked at an arbitrary point and resumed exactly there.
//!
//! This module layers that *on top of* the closure contract without
//! changing it (the modularity guarantee): a **kthread** is a
//! resumable kernel thread driven through the Arch HAL context-switch
//! slice ([`tairix_arch_api::ContextSwitch`]). The body the
//! scheduler sees is a thin **shim** owned here; the task's real work runs
//! as a stackful coroutine on its own kernel stack.
//!
//! # The model
//!
//! Each kthread owns a `ThreadControl` block (heap-allocated for a
//! stable address) holding two [`TaskContext`] save areas — the task's and
//! the dispatcher's — its requested [`TaskAction`], a run-state, the work
//! closure, and its kernel stack. The shim closure handed to
//! [`tairix_kernel_sched_api::SchedulerPolicy::spawn`] does, on each
//! dispatch step:
//!
//! 1. on the **first** step, [`ContextSwitch::prepare`] the task's first
//!    frame so it lands in `trampoline`, then fall through;
//! 2. [`ContextSwitch::switch`] *into* the task (saving the dispatcher's
//!    context in `dispatch_ctx`);
//! 3. the task runs until it cooperatively suspends — [`Yielder::yield_now`]
//!    / [`Yielder::park`] switch back to `dispatch_ctx`, or the work
//!    returns and `trampoline` switches back with [`TaskAction::Exit`];
//! 4. control returns to the shim right after the step-2 switch; it reads
//!    the task's requested [`TaskAction`] and returns it to the scheduler.
//!
//! The scheduler crates (`kernel/sched/*`) are untouched.
//!
//! # Why raw pointers across the switch
//!
//! The shim (dispatcher side) and `trampoline`/[`Yielder`] (task side)
//! both reach the same `ThreadControl`, but **never concurrently**: a
//! cooperative context switch hands the single CPU from one to the other,
//! so they are temporally exclusive. To keep that sound under the aliasing
//! model, neither side holds a reference to the control block *across* a
//! switch — every access is through a raw pointer with a reference whose
//! scope ends before the switch, and the [`ContextSwitch`] handle is
//! copied out (`C: Copy`) rather than borrowed across the boundary.
//!
//! # Host vs. bare-metal
//!
//! [`ContextSwitch::switch`] only transfers control on a bare-metal target
//! (the host build's port `switch` is `unreachable!`), so the full
//! coroutine round-trip is proven by the per-arch QEMU verticals. The host
//! tests here cover the host-observable contract — the shim's state
//! machine, the fail-closed `prepare` rejection, and the stack-reclaim /
//! use-after-free discipline against the `kernel/mem` slab tag check — exactly as [`tairix_arch_api::context::conformance`]
//! tests only the host-testable `prepare`.

use alloc::alloc::Layout;
use alloc::boxed::Box;
use alloc::sync::Arc;
use core::ptr::{addr_of_mut, NonNull};
use core::sync::atomic::Ordering;

use tairix_arch_api::fatal::{StackCheck, StackCorruption};
use tairix_arch_api::{
    AddressTag, AddressTags, ContextSwitch, KernelStackRegion, TaskContext, STACK_ALIGN,
};
use tairix_kernel_mem::{LiveUserSpace, TlbContext};
use tairix_kernel_sched_api::{
    CpuId, Priority, SchedError, SchedResult, SchedulerArch, SchedulerPolicy, TaskAction, TaskId,
};
use tairix_memguard::{canary_intact, CANARY_BYTES, GUARD_BYTE};
use tairix_sync::once::OnceCell;

use crate::cpu_state::{self, LiveSpacePtr, ResumeHandle as UserResumeHandle};
use crate::dispatch_slot::RescheduleAction;
use crate::procsignal::ThreadGate;
use crate::procspace::ProcessSpace;
use crate::sleeplock::LineRow;
use crate::spawn::UserThreadEntry;

/// Default per-kthread kernel-stack size, in bytes — a **release-tuned
/// policy value**, not a single worst-case constant.
///
/// A **user** kthread's body does not merely set up a suspension point: once
/// it `eret`s into EL0, every syscall the task makes is handled *on this
/// stack* (the EL1 trap runs on the kthread's kernel stack). The deepest such
/// path is a full syscall dispatch — the arch trap prologue, the
/// `KernelDispatchHook` layers, a handler, and the validated user-memory copy
/// boundary ([`tairix_kernel_mem::uaccess`]) with its staging.
///
/// The working set of that path depends sharply on the optimisation level:
/// an unoptimised **debug** build spills generously at every frame, so its
/// real depth is far above an optimised build's. The charter requires a
/// resource sizing to prefer a release-tuned value over a worst-case debug
/// value where the two differ, so this bound is split by profile rather than
/// frozen at the debug worst case:
///
/// * **Debug** (`debug_assertions`): 64 KiB. Sixteen KiB was *not* enough — a
///   `wait` handler (reap + `copy_to_user`) overran a 16 KiB debug stack and
///   silently corrupted the adjacent heap allocation, the next task's frozen
///   address-space snapshot (`plans/PI.md` P6e-3b-ii) — so the debug profile
///   keeps the proven-ample 64 KiB.
/// * **Release**: 32 KiB. An optimised build's deepest dispatch frame is well
///   under half the debug working set, so 32 KiB clears it with margin while
///   halving the per-stack reservation — doubling how many stacks a given
///   arena block holds, which matters for the server profile. The production kernel image is a release build, so 32 KiB is the
///   value that actually ships.
///
/// Both values are a whole number of 4 KiB pages, so the guard page below the
/// usable region (see [`BoxStack`]) sits on a clean page boundary in either
/// profile.
///
/// This bound is **defence in depth**, not the only line of defence: the
/// [`BoxStack`] places a poison-filled guard page immediately
/// *below* the usable region, so an overrun runs off the bottom of the stack
/// into the guard instead of straight into the neighbouring heap allocation.
/// A contiguous overrun trips the guard's canary, which `dispatch_step`
/// checks every time the task hands the CPU back, and the kernel then stops
/// with a fatal report rather than run on memory the overrun may have reached.
/// The sizing still matters — the guard catches an overrun but a generous stack
/// avoids one in the first place — so each profile's bound must comfortably
/// exceed that profile's deepest syscall-handler call depth.
#[cfg(debug_assertions)]
pub const KTHREAD_STACK_BYTES: usize = 64 * 1024;

/// Release-tuned per-kthread kernel-stack size (see the `debug_assertions`
/// variant above for the full rationale): 32 KiB, half the debug worst case,
/// so a release image fits twice as many guarded stacks per arena block.
#[cfg(not(debug_assertions))]
pub const KTHREAD_STACK_BYTES: usize = 32 * 1024;

/// Width of the [`BoxStack`] guard region, in bytes: one 4 KiB page.
///
/// The guard sits immediately below the usable stack and absorbs a 4 KiB
/// overrun before it can reach the lower-addressed neighbour. It is the
/// software stand-in for the unmapped guard slot the window tier gives a
/// stack, used where no window tier is installed or it cannot supply a run
/// ([`crate::kstack::alloc_kernel_stack`]).
const STACK_GUARD_BYTES: usize = 4096;

/// A kernel-stack guard violation: the task overran its stack into the
/// [`BoxStack`] guard region.
///
/// Returned by [`KernelStack::check_guard`]. On real hardware the overrun
/// faults on the unmapped guard page; the software emulation surfaces the
/// same condition through this value, and `dispatch_step` turns it into the
/// same fatal stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StackGuardViolation;

/// A kthread's owned kernel stack: a stable, `STACK_ALIGN`-aligned region
/// whose exclusive top (`Self::top`) seeds the task's first frame and
/// whose storage is reclaimed when the value is dropped.
///
/// The runtime owns one per task inside its control block; when the
/// task exits the scheduler drops the body, which drops the control block,
/// which drops the stack — reclaiming it. Because an exited task is never
/// switched into again (the shim returns [`TaskAction::Exit`] and the
/// scheduler never re-invokes the body), nothing executes on the stack
/// after it is freed, so there is no use-after-free.
///
/// # Safety
///
/// [`Self::region`] must name the usable stack — excluding any guard —
/// upholding [`KernelStackRegion::new`]'s contract, with a
/// `STACK_ALIGN`-aligned top. [`Self::top`] and [`Self::usable_bytes`] are
/// derived from it, so a source states its geometry once and the two can
/// never disagree; the syscall-entry path dereferences [`Self::top`].
pub unsafe trait KernelStack {
    /// The usable stack: the region a first frame is seeded in
    /// ([`tairix_arch_api::ContextSwitch::prepare`]).
    fn region(&self) -> KernelStackRegion;

    /// Exclusive upper bound of the stack (one past its last byte),
    /// aligned to `STACK_ALIGN`.
    fn top(&self) -> u64 {
        self.region().top_addr()
    }

    /// Bytes of usable stack below [`Self::top`], so a caller can decide
    /// whether an address lies on *this* task's stack ([`Self::carries`]).
    ///
    /// Excludes any guard region: an address in the guard is an overrun
    /// ([`Self::check_guard`]), not a legitimate frame.
    fn usable_bytes(&self) -> u64 {
        self.region().len() as u64
    }

    /// Whether `addr` lies inside this stack's usable region — the test that
    /// tells the dispatcher whether a task's recorded suspension point is on
    /// its *own* stack rather than another task's.
    ///
    /// The one definition every stack source shares; a source that reports
    /// zero usable bytes carries nothing and answers `false`, so an unknown
    /// stack fails closed.
    fn carries(&self, addr: u64) -> bool {
        let top = self.top();
        let usable = self.usable_bytes();
        usable != 0 && addr < top && top - addr <= usable
    }

    /// Check this stack's overrun guard, if it has one.
    ///
    /// Returns [`StackGuardViolation`] if the task has run off the bottom of
    /// its usable stack into the guard region. `dispatch_step` calls this
    /// each time the task switches back to the dispatcher and stops the
    /// kernel with a fatal report on a violation, so an overrun is caught at
    /// the next reschedule instead of being run on.
    ///
    /// The default returns `Ok(())`: a stack source without a guard (a
    /// slab-backed or static test stack) has nothing to check. [`BoxStack`]
    /// overrides it with the poison-canary check.
    fn check_guard(&self) -> Result<(), StackGuardViolation> {
        Ok(())
    }
}

/// Heap-backed kernel stack: the production [`KernelStack`] source.
///
/// The allocation is laid out, from low to high address, as a
/// `STACK_GUARD_BYTES` guard region followed by the [`KTHREAD_STACK_BYTES`]
/// usable stack; [`Self::top`] is the exclusive upper bound of the *usable*
/// region. A kernel stack grows *downward* from `top`, so an overrun runs
/// off the bottom of the usable region into the guard — which is
/// poison-filled and verified ([`Self::check_guard`]) —
/// before it can reach the lower-addressed heap neighbour. The allocation
/// has a stable address for the value's lifetime and is freed on drop,
/// reclaiming the stack.
pub struct BoxStack {
    /// Base of the owned `[guard | usable]` allocation.
    ///
    /// A raw pointer rather than a `Box<[u8]>`: the task writes its frames
    /// through this while its owner is only borrowed shared, and a `Box`
    /// re-asserts uniqueness of its payload every time the value moves —
    /// which is once per admission, as the stack is boxed into the control
    /// block — invalidating the very pointer the task is running on.
    base: NonNull<u8>,
}

/// The whole allocation: the guard region below the usable stack.
const BOX_STACK_BYTES: usize = STACK_GUARD_BYTES + KTHREAD_STACK_BYTES;

/// The canary window must fit inside the guard region, and the guard is
/// whole pages, as the window tier's guard slot is. Allocating the whole
/// extent `STACK_ALIGN`-aligned is what lets the usable top be the
/// allocation's end rather than a rounded-down approximation of it.
const _STACK_LAYOUT_OK: () = {
    assert!(CANARY_BYTES <= STACK_GUARD_BYTES);
    assert!(STACK_GUARD_BYTES.is_multiple_of(4096));
    assert!(BOX_STACK_BYTES.is_multiple_of(STACK_ALIGN));
};

/// The allocation's layout: `STACK_ALIGN`-aligned, so the usable top is the
/// allocation's end and `prepare` cannot refuse it as misaligned.
///
/// A `const` so the invalid case is a build failure rather than a runtime
/// arm: substituting some other layout there would hand `new` a smaller
/// allocation than it then fills, and `dealloc` a layout that does not
/// match the one it was allocated with.
const BOX_STACK_LAYOUT: Layout = match Layout::from_size_align(BOX_STACK_BYTES, STACK_ALIGN) {
    Ok(layout) => layout,
    Err(_) => panic!("the kernel-stack layout is not representable"),
};

impl BoxStack {
    /// Allocate a fresh kernel stack on the heap: a poison-filled guard
    /// region below a zeroed usable stack.
    ///
    /// `None` when the heap cannot supply the ~68 KiB — the caller fails
    /// the spawn closed rather than the allocator aborting the kernel.
    #[must_use]
    pub fn new() -> Option<Self> {
        // SAFETY: the layout has a non-zero size.
        let raw = unsafe { alloc::alloc::alloc_zeroed(BOX_STACK_LAYOUT) };
        let base = NonNull::new(raw)?;
        // SAFETY: `alloc_zeroed` returned `BOX_STACK_BYTES` writable bytes
        // we now own exclusively; the guard is its lowest region.
        unsafe { base.write_bytes(GUARD_BYTE, STACK_GUARD_BYTES) };
        Some(Self { base })
    }
}

#[cfg(test)]
impl BoxStack {
    /// The whole `[guard | usable]` allocation, for the tests that inspect
    /// or corrupt the guard region directly.
    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the live allocation this value owns, borrowed uniquely.
        unsafe { core::slice::from_raw_parts_mut(self.base.as_ptr(), BOX_STACK_BYTES) }
    }
}

impl Drop for BoxStack {
    fn drop(&mut self) {
        // A kernel stack holds spilled capability tokens and every entry's
        // saved user SIMD state, so it is scrubbed before the heap reuses it.
        // Volatile: a plain fill before `dealloc` is a dead store the
        // compiler may delete.
        //
        // SAFETY: the usable stack is the top `KTHREAD_STACK_BYTES` of the
        // live allocation this sole owner holds, and nothing runs on it once
        // its owner is dropped.
        unsafe {
            let usable = self.base.as_ptr().add(STACK_GUARD_BYTES);
            tairix_util::secret::wipe(core::slice::from_raw_parts_mut(usable, KTHREAD_STACK_BYTES));
        }
        // SAFETY: `base` came from `alloc_zeroed` with this exact layout and
        // is freed once, here, when its sole owner is dropped.
        unsafe { alloc::alloc::dealloc(self.base.as_ptr(), BOX_STACK_LAYOUT) };
    }
}

// SAFETY: the allocation is owned exclusively by this value and reached
// only through it, so moving it across CPUs moves the sole owner.
unsafe impl Send for BoxStack {}

// SAFETY: `region` names the usable stack above the guard — writable,
// exclusive to this value, and live until the `Drop` above frees it. Its
// top is the allocation's end, which `BOX_STACK_LAYOUT` aligns to
// `STACK_ALIGN`.
unsafe impl KernelStack for BoxStack {
    fn region(&self) -> KernelStackRegion {
        // SAFETY: `[base + STACK_GUARD_BYTES, base + BOX_STACK_BYTES)` is
        // the usable part of the live allocation this value owns.
        unsafe { KernelStackRegion::new(self.base.add(STACK_GUARD_BYTES), KTHREAD_STACK_BYTES) }
    }

    fn check_guard(&self) -> Result<(), StackGuardViolation> {
        // The window immediately below the usable base, which a contiguous
        // downward overrun crosses first. Checking just this keeps the
        // scheduler switch-back path O(1); the full guard page provides
        // absorption.
        //
        // SAFETY: the window lies inside the guard region of the live
        // allocation this value owns, and is disjoint from the usable
        // region a task's frames occupy.
        let canary = unsafe {
            core::slice::from_raw_parts(
                self.base
                    .add(STACK_GUARD_BYTES - CANARY_BYTES)
                    .as_ptr()
                    .cast_const(),
                CANARY_BYTES,
            )
        };
        if canary_intact(canary) {
            Ok(())
        } else {
            Err(StackGuardViolation)
        }
    }
}

// SAFETY: every method forwards to the boxed `KernelStack`, which upholds
// the trait contract (a mapped, writable, exclusive, `STACK_ALIGN`-aligned
// region whose `top` stays valid for the value's life). Boxing erases the
// concrete stack source — `BoxStack` (the software-canary form) or an
// arch-built arena stack whose guard page is unmapped in the task's own
// root — so an arch spawn seam can hand `kernel/core` a stack of either
// kind without the concrete type leaking into the admission generics. The box owns its payload and is `Send`, so the
// admitted task may run on any CPU.
unsafe impl KernelStack for Box<dyn KernelStack + Send> {
    fn region(&self) -> KernelStackRegion {
        (**self).region()
    }

    fn check_guard(&self) -> Result<(), StackGuardViolation> {
        (**self).check_guard()
    }
}

/// Where a kthread is in its lifecycle, from the shim's point of view.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum RunState {
    /// The task's first frame has not been seeded yet; the next dispatch
    /// step calls [`ContextSwitch::prepare`].
    NotStarted,
    /// The task has been entered at least once and is suspended at a
    /// cooperative reschedule point, ready to resume.
    Running,
    /// The work has returned (or could not be started); the task is
    /// terminal and must never be switched into again.
    Finished,
}

/// How a kthread's body ends.
pub enum BodyEnd {
    /// The task is done.
    Exit,
    /// The task enters user mode at this entry once the body, and all it
    /// owns, has been dropped: user mode never returns to drop it.
    EnterUser(UserThreadEntry),
}

/// The work-closure type a kthread runs: a `Send` coroutine body that
/// drives a [`Yielder`] to suspend cooperatively and returns how the task
/// ends. Boxed and type-erased so [`ThreadControl`] does not carry the
/// concrete closure type (which would otherwise leak into every consumer's
/// generics).
type Work<C> = Box<dyn FnMut(&mut Yielder<C>) -> BodyEnd + Send + 'static>;

/// The suspension handle a kthread's work closure uses to cooperatively
/// yield the CPU back to the scheduler.
///
/// A `Yielder` borrows the three fields of its task's control block it
/// needs as raw pointers, plus a copy of the port's [`ContextSwitch`]
/// handle (`C: Copy`, so nothing is borrowed across the switch). Calling
/// [`Self::yield_now`] or [`Self::park`] records the requested
/// [`TaskAction`] and switches back to the dispatcher; the call returns
/// when the scheduler next dispatches this task and the shim switches back
/// in, so the work resumes exactly where it suspended.
pub struct Yielder<C: ContextSwitch + Copy> {
    cs: C,
    task_ctx: *mut TaskContext,
    dispatch_ctx: *mut TaskContext,
    action: *mut TaskAction,
    /// Raw pointer to this task's [`ThreadControl::pending_upgrade`] slot,
    /// written by [`Self::become_user`] so the dispatcher can install the
    /// task's freshly built user address space before the next switch-in.
    pending_upgrade: *mut Option<UserUpgrade>,
    /// Raw pointer to this task's [`ThreadControl::entered_user`] flag,
    /// written by [`Self::note_user_entry`].
    entered_user: *mut bool,
}

impl<C: ContextSwitch + Copy> Yielder<C> {
    /// Cooperatively yield: re-enqueue this task at its current priority, so
    /// the policy may run a task due the CPU first, resuming here on the next
    /// dispatch.
    pub fn yield_now(&mut self) {
        self.suspend(TaskAction::Yield);
    }

    /// Park this task: do not re-enqueue it until an external `unpark`
    /// wakes it, then resume here.
    pub fn park(&mut self) {
        self.suspend(TaskAction::Park);
    }

    /// Upgrade this **loading** kthread into a user kthread: deposit the
    /// task's freshly built page-table-root reactivation hook and retained
    /// live address space for the dispatcher to install, then yield so the
    /// next dispatch resumes the task as a fully-formed user kthread
    /// (`plans/FIX-DESKTOP.md` §2.6.5, the asynchronous process launch).
    ///
    /// Returns when the task is next dispatched — by which point the
    /// dispatcher's per-step logic has moved the deposited hook + live
    /// space into the control block, activated the task's user root, and
    /// published its
    /// syscall resume handle and live-space pointer — so the caller may then
    /// enter user mode. It **yields** (re-enqueue) rather than parking:
    /// nothing external wakes a loading task, so it must stay runnable to
    /// reach the install step.
    pub fn become_user(&mut self, pre_resume: PreResume, live: Arc<ProcessSpace>) {
        // SAFETY: `pending_upgrade` points at the live `pending_upgrade`
        // field of this task's `ThreadControl`, which outlives the running
        // work. The dispatcher side is suspended inside `switch` while the
        // work runs (cooperative hand-off), so this write does not alias a
        // live reference; the dispatcher takes the slot on its next step,
        // before it switches back in.
        unsafe {
            *self.pending_upgrade = Some(UserUpgrade { pre_resume, live });
        }
        self.suspend(TaskAction::Yield);
    }

    /// Record that this thread is about to enter user mode, after which it
    /// runs kernel code only inside a trap handler.
    ///
    /// Called with interrupts masked immediately before the entry, so
    /// nothing suspends the thread in between.
    pub(crate) fn note_user_entry(&mut self) {
        // SAFETY: `entered_user` points at the live field of this task's
        // `ThreadControl`, read and written only on the task's own control
        // flow.
        unsafe {
            *self.entered_user = true;
        }
    }

    /// Record `action` and switch back to the dispatcher's saved context.
    fn suspend(&mut self, action: TaskAction) {
        // SAFETY: `action`, `task_ctx`, and `dispatch_ctx` point at live,
        // disjoint fields of this task's `ThreadControl`, which outlives
        // the running work (it owns the closure). The CPU is exclusively
        // running this task during the work, so writing `*self.action`
        // and switching are race-free. `task_ctx` is the running task's
        // context (where `switch` saves our suspension point) and
        // `dispatch_ctx` was made runnable by the shim's switch into us,
        // satisfying `ContextSwitch::switch`'s contract.
        unsafe {
            *self.action = action;
            self.cs.switch(self.task_ctx, self.dispatch_ctx);
        }
    }
}

/// Object-safe cooperative-yield handle handed to an in-kernel service
/// body so it can suspend without naming the port's concrete
/// [`ContextSwitch`] type.
///
/// [`Yielder`] is generic over the arch context-switch type `C`, which a
/// type-erased [`InitSpawnCtx::spawn_kernel_service`](crate::InitSpawnCtx::spawn_kernel_service)
/// boundary cannot spell. A service body is therefore
/// written against `&mut dyn YieldHandle`; the core wraps the concrete
/// [`Yielder`] in [`YielderHandle`] so the erasure is a thin delegating
/// shim with exactly one yield definition.
pub trait YieldHandle {
    /// Cooperatively yield the CPU, resuming here on the next dispatch
    /// (see [`Yielder::yield_now`]).
    fn yield_now(&mut self);

    /// Park until an external wake re-enqueues this task, then resume
    /// here (see [`Yielder::park`]).
    fn park(&mut self);
}

/// The [`YieldHandle`] adapter over a borrowed concrete [`Yielder`].
///
/// Constructed by the core when it drives a service body spawned through
/// [`InitSpawnCtx::spawn_kernel_service`](crate::InitSpawnCtx::spawn_kernel_service),
/// so the body sees an object-safe handle while the actual suspension goes
/// through the one [`Yielder`] definition.
pub struct YielderHandle<'a, C: ContextSwitch + Copy> {
    yielder: &'a mut Yielder<C>,
}

impl<'a, C: ContextSwitch + Copy> YielderHandle<'a, C> {
    /// Wrap a borrowed [`Yielder`] as an object-safe [`YieldHandle`].
    #[must_use]
    pub fn new(yielder: &'a mut Yielder<C>) -> Self {
        Self { yielder }
    }
}

impl<C: ContextSwitch + Copy> YieldHandle for YielderHandle<'_, C> {
    fn yield_now(&mut self) {
        self.yielder.yield_now();
    }

    fn park(&mut self) {
        self.yielder.park();
    }
}

/// The boxed body of a kernel-only service kthread spawned through
/// [`InitSpawnCtx::spawn_kernel_service`](crate::InitSpawnCtx::spawn_kernel_service):
/// a `Send` coroutine that drives the object-safe [`YieldHandle`] to
/// suspend cooperatively (`plans/SPAWN.md` SP1). A type alias so the
/// object-safe boundary's signature stays readable.
pub type KernelServiceBody = Box<dyn FnMut(&mut dyn YieldHandle) + Send>;

/// Admit `body` as a kernel-only service kthread on `cpu`: the one way a
/// service's body is run, over the object-safe [`YieldHandle`] wrapping the
/// kthread's own [`Yielder`]. Answers the admitted task, or [`None`] when the
/// scheduler refused it.
pub fn spawn_service<C, A, P>(
    scheduler: &P,
    cs: C,
    cpu: CpuId,
    mut body: KernelServiceBody,
) -> Option<TaskId>
where
    C: ContextSwitch + Copy + Send + 'static,
    A: SchedulerArch,
    P: SchedulerPolicy<A>,
{
    let work = move |yielder: &mut Yielder<C>| {
        let mut handle = YielderHandle::new(yielder);
        body(&mut handle);
    };
    spawn_kthread(scheduler, cs, cpu, Priority::Normal, work).ok()
}

/// Map the dispatch-callback ABI's [`RescheduleAction`] onto the
/// scheduler's own `TaskAction` at the one boundary that needs it
/// (the two vocabularies meet here, nowhere else).
const fn to_task_action(action: RescheduleAction) -> TaskAction {
    match action {
        RescheduleAction::Yield => TaskAction::Yield,
        RescheduleAction::Park => TaskAction::Park,
        RescheduleAction::Exit => TaskAction::Exit,
    }
}

/// The [`UserResumeHandle`] thunk: suspend the `ThreadControl<C, S>` at
/// `block` with `action` and switch back to its dispatcher, returning when
/// the task is next resumed.
///
/// A thread that has entered user mode runs kernel code only inside a trap
/// handler, so its suspension is bracketed with the port's cooperative-park
/// hooks, which keep the user state the handler left in the registers
/// (x86_64's extended state) across the park. Before that — a kernel kthread
/// always, a user one until its first entry — it has no user state, nor an
/// area to save one in, so it suspends without them.
///
/// # Safety
///
/// `block` must address the live, boxed `ThreadControl<C, S>` the publishing
/// [`dispatch_step`] passed. The caller must run between that
/// `dispatch_step`'s switch-into-task and the task's switch-back, on the
/// task's own control flow, so the CPU exclusively owns the control block
/// (the kthread raw-pointer protocol, see the module docs).
unsafe fn suspend_thunk<C, S>(block: NonNull<()>, action: TaskAction)
where
    C: ContextSwitch + Copy,
    S: KernelStack,
{
    // The publisher paired this pointer with this thunk's `C, S`, so the cast
    // restores the type it was erased from.
    let ctl = block.cast::<ThreadControl<C, S>>().as_ptr();
    // SAFETY: `ctl` is the live control block per this function's contract.
    let (mut yielder, bracket) = unsafe { (yielder_of(ctl), (*ctl).entered_user) };
    if bracket {
        let cs = yielder.cs;
        // SAFETY: the thread runs inside a trap handler, on its own control
        // flow; the two calls bracket exactly one `Yielder::suspend`, so they
        // pair on this task. `Exit` never returns from `suspend`, so what
        // `enter` saved is never loaded — correct, since the task never
        // resumes.
        unsafe {
            cs.enter_cooperative_park();
            yielder.suspend(action);
            cs.leave_cooperative_park();
        }
    } else {
        yielder.suspend(action);
    }
}

/// The [`UserResumeHandle`] row thunk: the line row of the
/// `ThreadControl<C, S>` at `block`.
///
/// # Safety
///
/// As [`suspend_thunk`].
unsafe fn line_row_thunk<C, S>(block: NonNull<()>) -> Arc<LineRow>
where
    C: ContextSwitch + Copy,
    S: KernelStack,
{
    let ctl = block.cast::<ThreadControl<C, S>>().as_ptr();
    // SAFETY: `ctl` is the live control block per this function's contract,
    // and nothing writes its row after the block is built, so a shared borrow
    // of it aliases no write.
    Arc::clone(unsafe { &(*ctl).row })
}

/// The [`Yielder`] over the control block at `ctl`: the one construction the
/// trampoline and [`suspend_thunk`] share.
///
/// # Safety
///
/// `ctl` must address a live, boxed `ThreadControl<C, S>` the caller's
/// control flow exclusively owns.
unsafe fn yielder_of<C, S>(ctl: *mut ThreadControl<C, S>) -> Yielder<C>
where
    C: ContextSwitch + Copy,
    S: KernelStack,
{
    // SAFETY: `ctl` is live per the contract; `cs` is `Copy`, and the fields
    // addressed are distinct.
    unsafe {
        Yielder {
            cs: (*ctl).cs,
            task_ctx: addr_of_mut!((*ctl).task_ctx),
            dispatch_ctx: addr_of_mut!((*ctl).dispatch_ctx),
            action: addr_of_mut!((*ctl).action),
            pending_upgrade: addr_of_mut!((*ctl).pending_upgrade),
            entered_user: addr_of_mut!((*ctl).entered_user),
        }
    }
}

/// Suspend the kthread currently switched in on `cpu` with `action`,
/// returning when the scheduler next dispatches it (never, for
/// [`RescheduleAction::Exit`]).
///
/// `cpu` must be the CPU the caller runs on now, read after its last park:
/// a parked task can be woken on another core, and the core it left then
/// runs another task, which this would suspend instead. A wait loop parks
/// through [`crate::waitq::park_calling_task`], which reads it each time.
///
/// Two callers drive it: the bin-crate syscall-dispatch callback on a
/// [`DispatchOutcome::Reschedule`](crate::DispatchOutcome::Reschedule) (a
/// resumable user task that yielded, parked, or exited must be suspended
/// back to the scheduler rather than returned to immediately), and an
/// in-kernel blocking primitive suspending its own caller — a `SleepLock`
/// contention park, a block-device completion wait — which works equally
/// from a user task's syscall trap and a kthread's body. The suspend
/// switches to the dispatcher's saved context; control returns here — and
/// then to the caller — only when this task is dispatched again.
///
/// Returns `true` if a kthread was running on `cpu` and was suspended;
/// `false` if no resume handle is published for `cpu`, or the scheduler hook
/// places the caller on another CPU. A `false` is the fail-closed signal
/// that the caller was **not** the resumable task running there — the
/// pre-dispatch boot flow, a host test, an out-of-range `cpu`, or a `cpu`
/// read before the caller last parked and resumed elsewhere: the caller then
/// falls back (ordinary syscall return, or a bounded CPU park) rather than
/// perform an unsound switch.
#[must_use = "a false return means no user task was suspended; the caller must fall back to an ordinary syscall return"]
pub fn reschedule_current(cpu: CpuId, action: RescheduleAction) -> bool {
    if !caller_runs_on(cpu) {
        return false;
    }
    let Some(state) = cpu_state::get(cpu) else {
        return false;
    };
    // Lift the handle out from under the lock and release it *before*
    // switching: the switch suspends this task, and holding the slot lock
    // across it would deadlock the dispatcher-side clear that runs when the
    // task resumes (no lock held across a hand-off).
    let handle = *state.resume.lock();
    let Some(handle) = handle else {
        return false;
    };
    // SAFETY: `dispatch_step` published this handle for the task currently
    // switched in on this CPU, and the caller runs on this CPU (checked
    // above wherever a scheduler can say), so the call runs from that task's
    // own control flow and the control block is live and exclusively owned
    // (the kthread raw-pointer protocol).
    unsafe {
        handle.suspend(to_task_action(action));
    }
    true
}

/// Whether the caller runs on `cpu`, as far as the installed scheduler hook
/// can say; with none installed, no task can have moved between CPUs.
fn caller_runs_on(cpu: CpuId) -> bool {
    crate::waitq::wait_arch()
        .and_then(crate::waitq::WaitQueueArch::current_cpu)
        .is_none_or(|current| current == cpu)
}

/// The row the kthread switched in on `cpu` stands in a sleeping lock's line
/// with: [`None`] where none is, or the caller does not run there.
#[must_use]
pub(crate) fn current_line_row(cpu: CpuId) -> Option<Arc<LineRow>> {
    if !caller_runs_on(cpu) {
        return None;
    }
    let handle = (*cpu_state::get(cpu)?.resume.lock())?;
    // SAFETY: `dispatch_step` published this handle for the task switched in
    // on `cpu`, and the caller runs there, so it runs on that task's own
    // control flow and the control block is live — the protocol
    // `reschedule_current` relies on.
    unsafe { handle.line_row() }
}

/// The per-kthread control block: everything the dispatcher-side shim and
/// the task-side [`trampoline`]/[`Yielder`] share.
///
/// Heap-allocated (boxed by the shim) so its address is stable while both
/// sides reach it through raw pointers. It is reached from exactly one
/// side at a time — a cooperative context switch hands the CPU between
/// them — so the raw-pointer accesses never alias a live reference across
/// a switch (see the module docs).
struct ThreadControl<C: ContextSwitch + Copy, S: KernelStack> {
    /// The port's context-switch handle, copied into each [`Yielder`].
    cs: C,
    /// The task's saved kernel-stack pointer (its suspension point).
    task_ctx: TaskContext,
    /// The dispatcher's saved context, recorded when the shim switches in.
    dispatch_ctx: TaskContext,
    /// The action the task last requested of the scheduler.
    action: TaskAction,
    /// Lifecycle state from the shim's perspective.
    state: RunState,
    /// The task's owned kernel stack (reclaimed on drop).
    stack: S,
    /// The work to run, taken by the trampoline on first entry. `None`
    /// once taken; a never-started task that fails `prepare` leaves it
    /// `Some` and drops it with the control block.
    work: Option<Work<C>>,
    /// Optional hook run on the dispatcher side immediately before each
    /// switch into the task (`plans/SPAWN.md` SP2).
    ///
    /// `Some` marks this as a **user** kthread: the hook reactivates the
    /// task's user address space (its arch page-table root) so the trap
    /// path `eret`s back into EL0 with the correct translation regime. A
    /// plain kernel kthread leaves this `None`. It runs on the dispatcher's
    /// context, where the kernel mapping is identical across every user
    /// space, so switching the user root mid-step is sound.
    pre_resume: Option<PreResume>,
    /// The owning process's live, mutable user address space, or `None` for a
    /// task that has none (a kernel kthread, or a user task whose producer
    /// is not wired). When `Some`, [`dispatch_step`] publishes a pointer to
    /// it in the discovered per-CPU state for the running CPU so `mem_map` /
    /// `mmio_map` syscall producers can mutate the caller's own space
    /// (`plans/PI.md` 5d-0-ii (b′)). Every thread of the process holds a
    /// clone of the same handle, so the published pointer stays valid while
    /// *any* thread exists and the space (and its page-table frames) are
    /// reclaimed when the last one drops its control block.
    live: Option<Arc<ProcessSpace>>,
    /// A pending user-space upgrade a **loading** task's own body deposited
    /// through [`Yielder::become_user`], installed dispatcher-side by
    /// [`dispatch_step`] before the next switch-in (`plans/FIX-DESKTOP.md`
    /// §2.6.5). `None` for every task not mid-upgrade — a plain kernel or
    /// already-formed user kthread never carries one.
    pending_upgrade: Option<UserUpgrade>,
    /// The thread's kill gate, adopted from the gate registry at its first
    /// dispatch and published on its CPU for every run ([`publish_gate`]).
    /// `None` for a kernel service, which no admission gives one.
    gate: Option<Arc<ThreadGate>>,
    /// The row the thread stands in a sleeping lock's line with, made with it
    /// so a contended acquire never needs the heap.
    row: Arc<LineRow>,
    /// Set by the thread as it first enters user mode, after which it runs
    /// kernel code only inside a trap handler ([`suspend_thunk`]).
    entered_user: bool,
}

/// A user kthread's pre-resume hook: see [`ThreadControl::pre_resume`].
///
/// The dispatcher passes the task's own kernel-stack top (the value
/// [`KernelStack::top`] returns for this task's stack) so a port whose
/// syscall entry does not implicitly land on the running task's kernel
/// stack can repoint its per-CPU entry stack at it before the switch-in.
/// aarch64 reuses `SP_EL1` implicitly and ignores the argument; x86_64
/// uses it to set the resuming CPU's two ring-3 entry stacks (`plans/PI.md`
/// §X).
type PreResume = Box<dyn FnMut(u64, AddressTag) + Send + 'static>;

/// A deposited request to upgrade a currently kernel-form **loading** task
/// into a user task on its next dispatch step (`plans/FIX-DESKTOP.md`
/// §2.6.5).
///
/// A child spawned through the asynchronous launch path is admitted as a
/// plain kernel kthread and builds its own user image on its first slice.
/// When the build completes its body deposits the built page-table-root
/// reactivation hook and process address space here through
/// [`Yielder::become_user`] and yields; [`dispatch_step`] moves them into
/// the control block's `pre_resume`/`live` fields — the side that already
/// owns those fields — before the next switch-in, so the task resumes as a
/// fully-formed user kthread. `None` for every task not mid-upgrade.
struct UserUpgrade {
    pre_resume: PreResume,
    live: Arc<ProcessSpace>,
}

/// The entry point a freshly prepared kthread first runs.
///
/// Reached via [`ContextSwitch::switch`] into the frame
/// [`ContextSwitch::prepare`] seeded with `arg` = the task's
/// `*mut ThreadControl<C, S>`. It takes the work out of the control block
/// and runs it to completion (the work drives its [`Yielder`] to suspend and
/// resume in between). It then enters user mode at the entry the work ended
/// with, or marks the task terminal and switches back to the dispatcher,
/// never to be resumed.
///
/// # Safety
///
/// `arg` must be the exposed address of a live, boxed `ThreadControl<C, S>`
/// whose `task_ctx` was seeded by [`ContextSwitch::prepare`] with this
/// function as the entry. The scheduler/shim upholds this: it is the only
/// caller of `prepare`, and it exposes exactly that address.
unsafe extern "C" fn trampoline<C, S>(arg: usize) -> !
where
    C: ContextSwitch + Copy,
    S: KernelStack,
{
    // Genuinely an integer here: the port stashed it in the seeded frame and
    // its assembly loaded it into the argument register, so no pointer
    // survives that leg to carry provenance.
    let ctl = core::ptr::with_exposed_provenance_mut::<ThreadControl<C, S>>(arg);

    // Take the work out (a transient borrow of the `Option` field, dropped
    // before the work runs). `None` only if the task was somehow entered
    // twice — impossible on the shim's path — so a missing body simply
    // falls through to the terminal switch-back (fail closed).
    // SAFETY: `ctl` is the live control block per this function's contract.
    let work = unsafe { (*ctl).work.take() };
    if let Some(work) = work {
        // SAFETY: `ctl` is live, and the task's own control flow owns it.
        let mut yielder = unsafe { yielder_of(ctl) };
        if let BodyEnd::EnterUser(entry) = run_body(work, &mut yielder) {
            // Only a task whose switch-in hook reactivates its address space
            // may enter user mode; any other fails closed to exit.
            // SAFETY: `ctl` is live.
            if unsafe { (*ctl).pre_resume.is_some() } {
                // SAFETY: the dispatcher ran the task's switch-in hook before
                // it last resumed it, so its address space is the active one,
                // and the trap path is installed before any task is admitted.
                unsafe { enter_user(entry, &mut yielder) }
            }
        }
    }

    // The work returned: the task is terminal. Record `Exit` so the shim
    // reports it to the scheduler.
    // SAFETY: `ctl` is live.
    unsafe {
        (*ctl).action = TaskAction::Exit;
        (*ctl).state = RunState::Finished;
    }
    // SAFETY: `ctl` is live; `cs` is `Copy`.
    let cs = unsafe { (*ctl).cs };
    loop {
        // Switch back to the dispatcher. The scheduler observes `Exit` and
        // never dispatches this terminal task again, so control never
        // returns here; the loop is a fail-closed guard against an
        // erroneous resume, not an expected path.
        // SAFETY: `task_ctx`/`dispatch_ctx` are live, disjoint fields of
        // `*ctl`; `dispatch_ctx` holds the dispatcher's runnable context.
        unsafe {
            cs.switch(
                addr_of_mut!((*ctl).task_ctx),
                addr_of_mut!((*ctl).dispatch_ctx),
            );
        }
    }
}

/// Run `work` to its end and drop it, with all it owns, before returning how
/// it ended: a task entering user mode never comes back to drop it.
fn run_body<C: ContextSwitch + Copy>(mut work: Work<C>, yielder: &mut Yielder<C>) -> BodyEnd {
    work(yielder)
}

/// Diverge into user mode at `entry`, from the task `yielder` drives.
///
/// # Safety
///
/// As [`tairix_arch_api::EnterUser::enter_user`]: the task's address space
/// must be the active one on the calling CPU and the user→kernel trap path
/// installed, so its first syscall is handled.
unsafe fn enter_user<C: ContextSwitch + Copy>(
    entry: UserThreadEntry,
    yielder: &mut Yielder<C>,
) -> ! {
    // A reschedule latched before the thread's first entry is honoured now
    // rather than at its first interrupt. It returns with interrupts masked,
    // so nothing suspends the thread between the note and the entry.
    crate::preempt::settle_before_user();
    yielder.note_user_entry();
    // SAFETY: forwarded contract. A suspension above resumes through the
    // thread's switch-in hook, which makes its address space active on
    // whichever CPU resumes it.
    unsafe { entry.port.enter_user(entry.regs) }
}

/// Admit a resumable kthread onto `scheduler`, giving it a fresh
/// heap-backed kernel stack ([`BoxStack`]).
///
/// `work` is the coroutine body: it runs on the kthread's own kernel stack
/// and uses its [`Yielder`] to cooperatively suspend
/// ([`Yielder::yield_now`] / [`Yielder::park`]); returning from `work`
/// exits the task. The call returns the new [`TaskId`].
///
/// The scheduler's closure-body contract is preserved:
/// the body it receives is a thin shim owned here that drives `work`
/// through the [`ContextSwitch`] HAL.
///
/// # Errors
///
/// [`tairix_kernel_sched_api::SchedError::OutOfMemory`] if the heap cannot
/// supply the stack; otherwise propagates [`SchedulerPolicy::spawn`]'s
/// error (e.g. [`tairix_kernel_sched_api::SchedError::NoSuchCpu`] for an
/// out-of-range `home_cpu`).
pub fn spawn_kthread<C, A, P, W>(
    scheduler: &P,
    cs: C,
    home_cpu: CpuId,
    priority: Priority,
    work: W,
) -> SchedResult<TaskId>
where
    C: ContextSwitch + Copy + Send + 'static,
    A: SchedulerArch,
    P: SchedulerPolicy<A>,
    W: FnMut(&mut Yielder<C>) + Send + 'static,
{
    let stack = BoxStack::new().ok_or(SchedError::OutOfMemory)?;
    spawn_kthread_with_stack(scheduler, cs, stack, home_cpu, priority, work)
}

/// Admit a resumable kthread onto `scheduler` over a caller-supplied
/// kernel stack `stack`.
///
/// Identical to [`spawn_kthread`] but lets the caller own the stack source
/// — a guard-paged stack on a real port, a slab-backed stack the
/// use-after-free tag check covers, or a static stack
/// in a freestanding test. [`spawn_kthread`] is the common case
/// ([`BoxStack`]).
///
/// # Errors
///
/// As [`spawn_kthread`].
pub fn spawn_kthread_with_stack<C, A, P, S, W>(
    scheduler: &P,
    cs: C,
    stack: S,
    home_cpu: CpuId,
    priority: Priority,
    work: W,
) -> SchedResult<TaskId>
where
    C: ContextSwitch + Copy + Send + 'static,
    A: SchedulerArch,
    P: SchedulerPolicy<A>,
    S: KernelStack + Send + 'static,
    W: FnMut(&mut Yielder<C>) + Send + 'static,
{
    let mut work = work;
    spawn_control(
        scheduler,
        home_cpu,
        priority,
        cs,
        stack,
        move |yielder: &mut Yielder<C>| {
            work(yielder);
            BodyEnd::Exit
        },
        None,
        None,
        Admission::Runnable,
    )
}

/// Admit a resumable **plain kernel** kthread onto `scheduler` over a
/// caller-supplied stack, born **parked** (off every run queue).
///
/// The asynchronous process-launch path (`plans/FIX-DESKTOP.md` §2.6.5)
/// admits its loading child this way: the caller installs the child's
/// per-task state (its placeholder capability record, streams, limits, cwd,
/// grants, and parent/child wait link) under the returned [`TaskId`] and
/// only then unparks it, so no CPU can dispatch — and take work from — the
/// child before that state exists (the same born-parked discipline the user
/// admit path uses). The child later upgrades itself into a user kthread
/// through [`Yielder::become_user`] once it has built its image, and ends
/// with the entry it built.
///
/// # Errors
///
/// As [`spawn_kthread`].
pub fn spawn_kthread_with_stack_parked<C, A, P, S, W>(
    scheduler: &P,
    cs: C,
    stack: S,
    home_cpu: CpuId,
    priority: Priority,
    work: W,
) -> SchedResult<TaskId>
where
    C: ContextSwitch + Copy + Send + 'static,
    A: SchedulerArch,
    P: SchedulerPolicy<A>,
    S: KernelStack + Send + 'static,
    W: FnMut(&mut Yielder<C>) -> BodyEnd + Send + 'static,
{
    spawn_control(
        scheduler,
        home_cpu,
        priority,
        cs,
        stack,
        work,
        None,
        None,
        Admission::Parked,
    )
}

/// Admit a resumable user (EL0) kthread onto `scheduler` over a
/// caller-supplied kernel stack, sharing its process's live, mutable user
/// address space.
///
/// `pre_resume` runs immediately before every switch into the task and
/// reactivates its address space (`plans/SPAWN.md` SP2). The task's
/// `mem_map` / `mmio_map` syscalls mutate `live` through
/// [`with_current_live_space`], which the dispatcher publishes while the task
/// is switched in (`plans/PI.md` 5d-0-ii (b′)); the space is reclaimed when
/// the process's last thread exits. `work` ends with the entry the task
/// enters user mode at.
///
/// # Errors
///
/// As [`spawn_kthread`].
#[allow(clippy::too_many_arguments)]
pub fn spawn_user_kthread_with_stack_live<C, A, P, S, R, W>(
    scheduler: &P,
    cs: C,
    stack: S,
    home_cpu: CpuId,
    priority: Priority,
    pre_resume: R,
    live: Arc<ProcessSpace>,
    work: W,
    admission: Admission,
) -> SchedResult<TaskId>
where
    C: ContextSwitch + Copy + Send + 'static,
    A: SchedulerArch,
    P: SchedulerPolicy<A>,
    S: KernelStack + Send + 'static,
    R: FnMut(u64, AddressTag) + Send + 'static,
    W: FnMut(&mut Yielder<C>) -> BodyEnd + Send + 'static,
{
    let pre_resume: PreResume =
        Box::try_new(pre_resume).map_err(|_| tairix_kernel_sched_api::SchedError::OutOfMemory)?;
    spawn_control(
        scheduler,
        home_cpu,
        priority,
        cs,
        stack,
        work,
        Some(pre_resume),
        Some(live),
        admission,
    )
}

/// Shared admission path for [`spawn_kthread_with_stack`],
/// [`spawn_kthread_with_stack_parked`] and
/// [`spawn_user_kthread_with_stack_live`]: build the boxed [`ThreadControl`]
/// (kernel or user, per `pre_resume`) and hand the scheduler the
/// owning shim closure (one admission path).
///
/// Each parameter is a distinct piece of the task's construction (the
/// scheduler, placement, context-switch handle, stack, body, the optional
/// user pre-resume hook, and the optional process address space); bundling
/// them behind a one-use struct purely to satisfy the arg-count lint would
/// be the wrapper the charter forbids.
#[allow(clippy::too_many_arguments)]
fn spawn_control<C, A, P, S, W>(
    scheduler: &P,
    home_cpu: CpuId,
    priority: Priority,
    cs: C,
    stack: S,
    work: W,
    pre_resume: Option<PreResume>,
    live: Option<Arc<ProcessSpace>>,
    admission: Admission,
) -> SchedResult<TaskId>
where
    C: ContextSwitch + Copy + Send + 'static,
    A: SchedulerArch,
    P: SchedulerPolicy<A>,
    S: KernelStack + Send + 'static,
    W: FnMut(&mut Yielder<C>) -> BodyEnd + Send + 'static,
{
    if !cpu_state::ensure(scheduler.cpu_count(), home_cpu) {
        return Err(tairix_kernel_sched_api::SchedError::NoSuchCpu);
    }
    let out_of_memory = |_| tairix_kernel_sched_api::SchedError::OutOfMemory;
    let work = Box::try_new(work).map_err(out_of_memory)?;
    let row = Arc::try_new(LineRow::new()).map_err(out_of_memory)?;
    let mut control: Box<ThreadControl<C, S>> = Box::try_new(ThreadControl {
        cs,
        task_ctx: TaskContext::empty(),
        dispatch_ctx: TaskContext::empty(),
        action: TaskAction::Yield,
        state: RunState::NotStarted,
        stack,
        work: Some(work),
        pre_resume,
        live,
        pending_upgrade: None,
        gate: None,
        row,
        entered_user: false,
    })
    .map_err(out_of_memory)?;

    // The `move` closure owns the boxed control block, so its heap address
    // stays stable for the raw-pointer protocol; `&mut control` derefs to
    // the `&mut ThreadControl` the shim step takes. `step.cpu` keys the
    // per-CPU resume table for a user kthread.
    let body = move |step: &mut tairix_kernel_sched_api::TaskContext| {
        // Every admission of a user thread installs its gate before the first
        // dispatch, so one lookup for the thread's whole life finds it.
        if control.state == RunState::NotStarted {
            control.gate = crate::procsignal::gate_of(step.task_id);
        }
        // Kernel-activity breadcrumb: the CFQ dispatch handed control to
        // this task's body shim (still inside `Scheduler::dispatch`, so the
        // watchdog otherwise reports only the coarse `dispatch` region). A
        // wedge in the shim prologue (`pending_upgrade` install, a user
        // kthread's `pre_resume` address-space reactivation, resume/live
        // publication) is attributed to `task_body` with the task id, versus
        // the scheduler's own pick/steal machinery, which keeps the
        // `dispatch` crumb set before this closure runs (`crate::watchdog`).
        crate::watchdog::note_kernel_breadcrumb(
            step.cpu,
            crate::watchdog::KernelBreadcrumb::TaskBody,
            step.task_id,
        );
        // The frame-budget watch of the task about to run here, so its
        // syscall boundaries reach it through this CPU's own slot instead of
        // the authoritative map. Published per switch rather than per
        // syscall, and cleared on the way out so a later boundary cannot
        // reach a task that is no longer running here.
        #[cfg(feature = "watchdog-diagnostics")]
        crate::latency::publish(step.cpu, step.task_id);
        let action = match dispatch_step(&mut control, step.cpu, step.task_id) {
            Ok(action) => action,
            Err(corruption) => crate::panic::report_stack_corruption(corruption),
        };
        #[cfg(feature = "watchdog-diagnostics")]
        crate::latency::unpublish(step.cpu);
        // The task body returned; the CFQ post-run accounting tail
        // (`Scheduler::dispatch` after the body call) runs next, with device
        // interrupts still masked from the suspending task's exception entry
        // until the dispatch loop restores them — a wedge there is attributed
        // to `dispatch_tail` rather than to the body it already left.
        crate::watchdog::note_kernel_breadcrumb(
            step.cpu,
            crate::watchdog::KernelBreadcrumb::DispatchTail,
            step.task_id,
        );
        action
    };
    match admission {
        Admission::Runnable => scheduler.spawn(home_cpu, priority, body),
        Admission::Parked => scheduler.spawn_parked(home_cpu, priority, body),
        Admission::ParkedAs(id) => scheduler.spawn_parked_as(id, home_cpu, priority, body),
    }
}

/// How a new kthread is admitted to the scheduler.
///
/// Named rather than a boolean flag because there are three answers, and a
/// bare `true` at the end of an eight-argument call says nothing about which.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Admission {
    /// Enqueued runnable at once.
    Runnable,
    /// Registered parked, so the caller installs the task's per-task kernel
    /// state (capabilities, address space, streams, …) under the returned id
    /// before any CPU can dispatch — and take a syscall from — it.
    Parked,
    /// As [`Self::Parked`], at a reserved well-known id rather than a drawn
    /// one: PID 1, which a user expects to find `init` at.
    ParkedAs(TaskId),
}

/// Run one dispatch step of the kthread whose control block is `control`.
///
/// This is the shim's per-step logic, factored out so the host tests drive
/// it directly. It seeds the first frame on the first step, switches into
/// the task, and returns the [`TaskAction`] the task requested when it
/// switched back.
///
/// # Errors
///
/// The corruption found on `task`'s kernel stack — a foreign suspension point
/// before the switch, a disturbed guard after it — which the kernel may not run
/// past.
fn dispatch_step<C, S>(
    control: &mut ThreadControl<C, S>,
    cpu: CpuId,
    task: TaskId,
) -> Result<TaskAction, StackCorruption>
where
    C: ContextSwitch + Copy,
    S: KernelStack,
{
    // Taken before the one derivation below, which a later reborrow would
    // invalidate.
    let gate = control.gate.clone();
    // One derivation from `control`, which everything below hangs off: a
    // second reborrow of it would invalidate the raw pointer the field
    // accesses run through.
    let block: NonNull<ThreadControl<C, S>> = NonNull::from(&mut *control);
    let ctl: *mut ThreadControl<C, S> = block.as_ptr();

    // SAFETY (all `*ctl` accesses below): `ctl` is the address of the live
    // boxed control block `control` owns; no other reference to it is live
    // while this runs, and the task side only runs *between* our switch
    // calls (cooperative hand-off), never concurrently.
    match unsafe { (*ctl).state } {
        // A task that has already exited reports `Exit` every time the
        // scheduler asks again, and is never switched into.
        RunState::Finished => return Ok(TaskAction::Exit),
        RunState::NotStarted => {
            let cs = unsafe { (*ctl).cs };
            let stack = unsafe { (*ctl).stack.region() };
            // Seed the first frame at `trampoline`, passing the control
            // block address as the entry argument. The argument crosses the
            // port's assembly as a bare machine word, so the pointer is
            // *exposed* here and recovered there rather than carried.
            let prepared = cs.prepare(
                unsafe { &mut *addr_of_mut!((*ctl).task_ctx) },
                stack,
                trampoline::<C, S>,
                block.expose_provenance().get(),
            );
            if prepared.is_err() {
                // A stack that cannot seed a frame fails the task closed:
                // mark it terminal and exit rather than switch into an
                // unrunnable context.
                unsafe {
                    (*ctl).state = RunState::Finished;
                }
                return Ok(TaskAction::Exit);
            }
            unsafe {
                (*ctl).state = RunState::Running;
            }
        }
        RunState::Running => {}
    }

    // A suspension point must lie on this task's *own* kernel stack. Anything
    // else is a foreign continuation somebody wrote into this save area
    // (`plans/OPEN-DEFECTS.md` D44): another task's context is already lost,
    // so the kernel stops rather than switch into it.
    //
    // Checked before the switch-in hook activates the user root and before
    // either per-CPU publication below, so nothing names the task when the
    // report reads this CPU's state.
    // SAFETY: exclusive dispatcher-side access to `*ctl` (see above).
    let saved = unsafe { (*ctl).task_ctx.stack_pointer };
    // SAFETY: as above.
    if !unsafe { (*ctl).stack.carries(saved) } {
        // SAFETY: as above.
        let stack = unsafe { &(*ctl).stack };
        return Err(corruption(StackCheck::Suspension, task, saved, stack));
    }

    // A loading task that finished building its user image deposited the
    // upgrade through `become_user`; install it here, dispatcher-side —
    // the side that owns `pre_resume`/`live` — before deciding user-ness,
    // so the task resumes below as a fully-formed user kthread
    // (`plans/FIX-DESKTOP.md` §2.6.5). SAFETY: exclusive dispatcher-side
    // access to `*ctl` (see above).
    if let Some(up) = unsafe { (*ctl).pending_upgrade.take() } {
        unsafe {
            (*ctl).pre_resume = Some(up.pre_resume);
            (*ctl).live = Some(up.live);
        }
    }

    let cs = unsafe { (*ctl).cs };

    // A user kthread (one with a `pre_resume` hook) reactivates its user
    // address space and publishes it for its syscalls. Both run on the
    // dispatcher's context, where the kernel mapping is identical across
    // every user space, so switching the user root here is sound
    // (`plans/SPAWN.md` SP2).
    // SAFETY: exclusive dispatcher-side access to `*ctl` (see above).
    let is_user = unsafe { (*ctl).pre_resume.is_some() };
    if is_user {
        // The task's own kernel-stack top: a port whose syscall entry does
        // not implicitly resume on the running task's kernel stack (x86_64)
        // repoints its per-CPU entry stack at this before the switch-in
        // (`plans/PI.md` §X). SAFETY: exclusive dispatcher-side access.
        let stack_top = unsafe { (*ctl).stack.top() };
        // SAFETY: exclusive dispatcher-side access to `*ctl`.
        let context = unsafe { (*ctl).live.as_ref() }.map(|live| live.tlb_context());
        let tag = switch_in_tag(cpu, context);
        // SAFETY: `pre_resume` is `Some`; the field is exclusively ours
        // between switches, so the `&mut` borrow does not alias.
        if let Some(pre) = unsafe { (*ctl).pre_resume.as_mut() } {
            pre(stack_top, tag);
        }
        recheck_switch_in(cpu, tag, context);
        publish_live_space::<C, S>(cpu, block);
    }
    // Every kthread can suspend itself — a user one from its trap path, any
    // one from a blocking primitive its body calls — and without a handle a
    // kthread contending on a lock whose holder is parked could only spin.
    publish_resume::<C, S>(cpu, block);
    let gated = gate.is_some();
    publish_gate(cpu, gate);

    // Kernel-activity breadcrumb: the shim prologue is done and we are about
    // to context-switch into the task. A wedge in the arch switch itself or
    // in early task execution before the first trap is attributed here,
    // versus the shim prologue (`task_body`) above it (`crate::watchdog`).
    // The crumb names which *kind* of task got the CPU, because a stall
    // reported against a kernel-context sample means a different thing for
    // each: a user kthread runs at EL0 until its first syscall/fault
    // re-stamps the crumb (`user_switch`), whereas a kernel kthread never
    // leaves EL1, so nothing re-stamps it and `kernel_body` is held for the
    // whole body run. The dispatched task id is carried by the `task_body`
    // crumb this closure stamped, so the datum here is unused (`0`).
    let entered = if is_user {
        crate::watchdog::KernelBreadcrumb::UserSwitch
    } else {
        crate::watchdog::KernelBreadcrumb::KernelBody
    };
    crate::watchdog::note_kernel_breadcrumb(cpu, entered, 0);

    // Publish the stack we are about to run on, so a panic taken in the task
    // can be unwound: no port can identify a kthread stack, so without this
    // the report would carry no frame chain.
    publish_running_stack(cpu, unsafe { (*ctl).stack.region() });

    // SAFETY: switch into the task. `dispatch_ctx` saves our (the
    // dispatcher's) context; `task_ctx` was made runnable by `prepare`
    // (first step) or a prior `Yielder` suspension (later steps), so it
    // satisfies `ContextSwitch::switch`'s runnable-`next` contract.
    unsafe {
        cs.switch(
            addr_of_mut!((*ctl).dispatch_ctx),
            addr_of_mut!((*ctl).task_ctx),
        );
    }

    // Kernel-activity breadcrumb: the task switched back and we are now in
    // the dispatcher-side post-switch teardown below — retiring the resume
    // handle, clearing the live-space publication, and (for a user kthread)
    // parking this CPU's translation off the task's user root and checking
    // the guard. That teardown runs with device interrupts still masked
    // (inherited from the suspending task's exception entry), so a wedge in
    // it — notably the user-root translation-register park — is an
    // IRQ-masked section the maskable liveness sample cannot see. Attribute
    // it to `switch_return`, distinct from the arch switch / EL0 execution
    // above (`user_switch`) and the post-run accounting tail that follows
    // once this returns (`dispatch_tail`) (`crate::watchdog`). The task id
    // is carried by the preceding `task_body` crumb, so the datum is `0`.
    crate::watchdog::note_kernel_breadcrumb(
        cpu,
        crate::watchdog::KernelBreadcrumb::SwitchReturn,
        0,
    );

    // The task switched back to us. Retire the resume handle immediately:
    // the task is no longer the one running on `cpu` (it yielded, parked,
    // or exited), so its trap/body path must no longer reach this control
    // block. Its stack publication goes with it — we are back on the
    // dispatcher's own stack.
    clear_resume(cpu);
    clear_running_stack(cpu);
    if gated {
        clear_gate(cpu);
    }
    if is_user {
        clear_live_space(cpu);
        // Park this CPU's translation off the task's user root before the
        // action is reported: the invariant "a user root is active on a
        // CPU only while its task runs there" is what makes a dead task's
        // page-table teardown (the live-space drop at reap) safe on SMP —
        // without it a CPU that idled or ran kernel work after this task
        // would still walk the dead root while another CPU frees its
        // tables. The park is a single root-register write to the
        // permanent boot root; the next user resume reprograms the root
        // anyway, so no extra work lands on the resume path.
        //
        // A CPU off the root runs the space no more, so it leaves the set;
        // one still on the root keeps its place.
        // SAFETY: exclusive dispatcher-side access to `*ctl`.
        let left = park_translation(cpu);
        if let Some(live) = unsafe { (*ctl).live.as_ref() }.filter(|_| left) {
            live.tlb_context().leave(cpu);
        }
    }

    // An overrun that reached the guard may have run on past it, so what lies
    // below the stack can no longer be trusted either.
    // SAFETY: exclusive dispatcher-side access to `*ctl` (see above).
    if unsafe { (*ctl).stack.check_guard() }.is_err() {
        // SAFETY: as above.
        let (sp, stack) = unsafe { ((*ctl).task_ctx.stack_pointer, &(*ctl).stack) };
        return Err(corruption(StackCheck::Guard, task, sp, stack));
    }

    // Report the action the task requested.
    Ok(unsafe { (*ctl).action })
}

/// What `check` found on `stack`, the kernel stack of `task` suspended at
/// `sp`.
fn corruption<S: KernelStack>(
    check: StackCheck,
    task: TaskId,
    sp: u64,
    stack: &S,
) -> StackCorruption {
    let top = stack.top();
    StackCorruption {
        check,
        task,
        task_sp: sp,
        base: top.saturating_sub(stack.usable_bytes()),
        top,
    }
}

/// The port's address-space tags, which load the park root and discard a
/// tag's entries (see the [`dispatch_step`] call sites). Installed set-once
/// by [`crate::kernel_main`] from
/// [`crate::bootinfo::KernelArch::address_tags`]; absent (the host test arch,
/// a port with no user address spaces) every user root is loaded untagged
/// and the dispatcher skips the park, so teardown relies on the port's own
/// defensive re-park.
static ADDRESS_TAGS: OnceCell<&'static dyn AddressTags> = OnceCell::new();

/// Install the port's address-space tags (set-once; a later call changes
/// nothing — one boot installs one port).
pub fn install_address_tags(tags: &'static dyn AddressTags) {
    let _ = ADDRESS_TAGS.set(tags);
}

/// The port's tags, once installed.
fn address_tags() -> Option<&'static dyn AddressTags> {
    ADDRESS_TAGS.get().ok().flatten().copied()
}

/// Enter `cpu` into the set of the space it is about to run, with standing
/// `context`, and choose the tag its root is loaded under there.
///
/// Entered before the tag is chosen, so an unmap that advances the space's
/// generation and then reads the set either reaches this CPU or this CPU
/// reads the advance.
fn switch_in_tag(cpu: CpuId, context: Option<&TlbContext>) -> AddressTag {
    if let Some(context) = context {
        context.enter(cpu);
    }
    let Some(state) = cpu_state::get(cpu) else {
        return AddressTag::UNTAGGED;
    };
    let mut slots = state.tags.lock();
    match (context, address_tags()) {
        (Some(context), Some(tags)) => slots.tag(context, tags),
        _ => slots.untagged(),
    }
}

/// Discard `tag`'s entries again when an invalidation raced the switch that
/// just loaded it, and may have reached `cpu` only under the tag it left.
fn recheck_switch_in(cpu: CpuId, tag: AddressTag, context: Option<&TlbContext>) {
    let (Some(context), Some(tags), Some(state)) = (context, address_tags(), cpu_state::get(cpu))
    else {
        return;
    };
    if state.tags.lock().recheck(tag, context, tags) {
        // SAFETY: the dispatcher's context in kernel mode, with the root just
        // loaded under `tag`.
        unsafe { tags.flush_current_tag() };
    }
}

/// Note that `cpu` loaded a root under tag `0` behind the dispatcher's back,
/// as the init seam loads PID 1's, so its next park discards what that left.
pub(crate) fn note_untagged_load(cpu: CpuId) {
    if let Some(state) = cpu_state::get(cpu) {
        let _ = state.tags.lock().untagged();
    }
}

/// Park `cpu`'s translation on the park root, discarding its tag first only
/// when it went stale, and answer whether the CPU left the user root.
fn park_translation(cpu: CpuId) -> bool {
    let Some(tags) = address_tags() else {
        return false;
    };
    let Some(state) = cpu_state::get(cpu) else {
        // SAFETY: the dispatcher's context in kernel mode.
        return unsafe { tags.park(true) };
    };
    let mut slots = state.tags.lock();
    let flush = slots.park(tags);
    // SAFETY: the dispatcher's context in kernel mode.
    if !unsafe { tags.park(flush) } {
        slots.park_refused(flush);
        return false;
    }
    if slots.recheck_park(tags) {
        // SAFETY: as above, with the park root just loaded.
        unsafe { tags.flush_current_tag() };
    }
    true
}

/// The calling CPU cleared and discarded entries of the space `context`
/// stands for, advancing its generation from `from`: while the space's root is
/// loaded there, the discard reached the space's own tag, which therefore
/// stays current.
pub(crate) fn credit_own_flush(context: &TlbContext, from: u64) {
    let (Some(tags), Some(cpu)) = (address_tags(), crate::preempt::current_cpu()) else {
        return;
    };
    // Held only by this CPU's own dispatcher; a CPU that interrupted itself
    // there earns no credit, and is left to discard on its return.
    if let Some(mut slots) = cpu_state::get(cpu).and_then(|state| state.tags.try_lock()) {
        slots.credit(context, from, tags);
    }
}

/// Publish the per-CPU resume handle for the kthread `block`, about to be
/// switched in on `cpu` (the dispatcher side of [`reschedule_current`]).
///
/// Out-of-range or unconfigured `cpu` is a silent no-op: the task simply
/// cannot be rescheduled from its trap and falls closed there, which is the
/// same outcome [`reschedule_current`] gives.
fn publish_resume<C, S>(cpu: CpuId, block: NonNull<ThreadControl<C, S>>)
where
    C: ContextSwitch + Copy,
    S: KernelStack,
{
    if let Some(state) = cpu_state::get(cpu) {
        // SAFETY: both thunks are monomorphised over this call's `C, S`, which
        // is the type `block` addresses.
        let handle = unsafe {
            UserResumeHandle::new(block, suspend_thunk::<C, S>).with_row(line_row_thunk::<C, S>)
        };
        *state.resume.lock() = Some(handle);
    }
}

/// Clear the per-CPU resume handle for `cpu` once its user kthread has
/// switched back to the dispatcher (the counterpart of [`publish_resume`]).
fn clear_resume(cpu: CpuId) {
    if let Some(state) = cpu_state::get(cpu) {
        *state.resume.lock() = None;
    }
}

/// Publish the kernel stack of the task about to be switched in on `cpu`,
/// so a panic taken on it has a vouched region to unwind.
///
/// Out-of-range or unconfigured `cpu` is a silent no-op, exactly as
/// [`publish_resume`].
fn publish_running_stack(cpu: CpuId, region: KernelStackRegion) {
    if let Some(state) = cpu_state::get(cpu) {
        // Length first, root last: a reader that finds a non-null root
        // therefore finds the length that goes with it.
        state
            .running_stack_len
            .store(region.len(), Ordering::Relaxed);
        state
            .running_stack
            .store(region.base_ptr().as_ptr(), Ordering::Release);
    }
}

/// Retract the publication once the task has switched back (the counterpart
/// of [`publish_running_stack`]): the dispatcher runs on the port's own boot
/// stack, which the port vouches for itself.
fn clear_running_stack(cpu: CpuId) {
    if let Some(state) = cpu_state::get(cpu) {
        state
            .running_stack
            .store(core::ptr::null_mut(), Ordering::Release);
        state.running_stack_len.store(0, Ordering::Relaxed);
    }
}

/// The kernel stack `cpu` is running on, when `sp` is on the stack published
/// for the task currently switched in there.
///
/// The `sp` test is what makes the publication safe to read from a fault
/// path: an `sp` inside the region proves this CPU is executing on it, hence
/// that its pages are still mapped and that the publication is this task's
/// and not a stale predecessor's. Anything else is `None`, and the caller
/// falls back to the port's boot stack (fail closed — never a region nothing
/// vouches for).
#[must_use]
pub(crate) fn running_stack(cpu: CpuId, sp: u64) -> Option<KernelStackRegion> {
    let state = cpu_state::get(cpu)?;
    // A null root is the gate: the dispatcher nulls it before it lowers the
    // length and raises it after it sets one, so a publication caught
    // half-written reads as absent rather than as a mismatched pair.
    let base = NonNull::new(state.running_stack.load(Ordering::Acquire))?;
    let len = state.running_stack_len.load(Ordering::Relaxed);
    let low = base.addr().get() as u64;
    let high = low.checked_add(len as u64)?;
    if sp < low || sp >= high {
        return None;
    }
    // SAFETY: the `sp` test above proves this CPU is executing on the
    // published stack, so it is the live one its own dispatcher named from
    // the running `ThreadControl` — mapped, writable, and exclusive to that
    // task for as long as it runs, which is the constructor's contract. A
    // stack a retired task left published cannot pass the test, because this
    // CPU would not be running on it.
    Some(unsafe { KernelStackRegion::new(base, len) })
}

/// Publish the per-CPU address-space handle for the user kthread `ctl`,
/// about to be switched in on `cpu`, when it carries one
/// ([`ThreadControl::live`]). A task with no live space publishes nothing,
/// so its `mem_map` / `mmio_map` fall closed at the producer.
///
/// Out-of-range or unconfigured `cpu` is a silent no-op, exactly as
/// [`publish_resume`].
fn publish_live_space<C, S>(cpu: CpuId, block: NonNull<ThreadControl<C, S>>)
where
    C: ContextSwitch + Copy,
    S: KernelStack,
{
    let ctl = block.as_ptr();
    // SAFETY: dispatcher-side exclusive access to `*ctl` (the kthread
    // raw-pointer protocol; see `dispatch_step`). The shared borrow of the
    // `Arc` is taken only to form the borrowed handle published below; the
    // `Arc` itself stays in the control block, so the pointee outlives the
    // slot.
    let ptr = unsafe { (*ctl).live.as_ref().map(LiveSpacePtr::borrowed) };
    if let Some(ptr) = ptr {
        if let Some(state) = cpu_state::get(cpu) {
            *state.live_space.lock() = Some(ptr);
        }
    }
}

/// Clear the per-CPU address-space handle for `cpu` once its user kthread
/// has switched back (the counterpart of [`publish_live_space`]).
fn clear_live_space(cpu: CpuId) {
    if let Some(state) = cpu_state::get(cpu) {
        *state.live_space.lock() = None;
    }
}

/// Publish the kill gate of the thread about to be switched in on `cpu`, when
/// it has one. Out-of-range or unconfigured `cpu` is a silent no-op, exactly as
/// [`publish_resume`].
fn publish_gate(cpu: CpuId, gate: Option<Arc<ThreadGate>>) {
    if let (Some(gate), Some(state)) = (gate, cpu_state::get(cpu)) {
        *state.gate.lock() = Some(gate);
    }
}

/// Clear `cpu`'s published kill gate once its thread has switched back (the
/// counterpart of [`publish_gate`]).
fn clear_gate(cpu: CpuId) {
    if let Some(state) = cpu_state::get(cpu) {
        let released = state.gate.lock().take();
        drop(released);
    }
}

/// The kill gate of the thread switched in on `cpu`: the one the syscall
/// dispatcher and the fault resolver bracket a kernel body with, reached
/// without a structure another CPU contends on. [`None`] for a CPU running no
/// thread that has one.
#[must_use]
pub(crate) fn current_gate(cpu: CpuId) -> Option<Arc<ThreadGate>> {
    cpu_state::get(cpu)?.gate.lock().clone()
}

/// Run `read` against the kill gate published on `cpu` without taking a share
/// of it: a check of a word, made under the slot's lock. [`None`] for a CPU
/// running no thread that has one.
pub(crate) fn with_current_gate<R>(cpu: CpuId, read: impl FnOnce(&ThreadGate) -> R) -> Option<R> {
    cpu_state::get(cpu)?.gate.lock().as_deref().map(read)
}

/// Test-only: publish `gate` as the kill gate of the thread running on `cpu`,
/// returning a guard that clears the slot when dropped — the stand-in for a
/// dispatch of a thread that carries it.
#[cfg(test)]
pub(crate) fn publish_gate_for_test(cpu: CpuId, gate: Arc<ThreadGate>) -> GatePublishGuard {
    if let Some(state) = cpu_state::get(cpu) {
        *state.gate.lock() = Some(gate);
    }
    GatePublishGuard { cpu }
}

/// Clears a test publication of a kill gate when dropped.
#[cfg(test)]
pub(crate) struct GatePublishGuard {
    cpu: CpuId,
}

#[cfg(test)]
impl Drop for GatePublishGuard {
    fn drop(&mut self) {
        clear_gate(self.cpu);
    }
}

/// Run `f` against the live, mutable user address space of the process whose
/// thread is currently switched in on `cpu`, returning `None` (fail closed)
/// when that CPU has no published space.
///
/// This is the seam the `mem_map` / `mmio_map` syscall producers reach to
/// mutate the **caller's own** address space: the syscall handler runs on
/// the CPU servicing the trap, on which the calling thread is the one
/// currently switched in, so its process's space is exactly the slot for
/// `cpu`.
///
/// The exclusive borrow comes from [`ProcessSpace`]'s own lock, so a sibling
/// thread of the same process mutating the space on another CPU is
/// serialised rather than racing. `f` must not park while it holds it (see
/// the [`crate::procspace`] module docs).
///
/// # Safety of the borrow
///
/// The published pointer is reborrowed as a shared `&ProcessSpace`. That is
/// sound because the slot is `Some` only while a thread of that process runs
/// on `cpu`, and that thread's control block holds an `Arc` clone for its
/// whole life — so the pointee cannot be freed while the slot names it.
pub fn with_current_live_space<R>(
    cpu: CpuId,
    f: impl FnOnce(&mut dyn LiveUserSpace) -> R,
) -> Option<R> {
    let state = cpu_state::get(cpu)?;
    // Lift the (Copy) pointer out from under the per-CPU slot lock, then
    // release it before the (possibly lengthy, page-table-walking) `f` — the
    // slot is only ever written by this CPU's own dispatcher, so nothing can
    // change it while the task is trapped here (mirrors
    // `reschedule_current`'s lift-then-act).
    let ptr = {
        let guard = state.live_space.lock();
        *guard
    }?;
    // SAFETY: see the function's borrow argument — the pointee is kept alive
    // by the running thread's own `Arc` clone.
    let space: &ProcessSpace = unsafe { ptr.reborrow() };
    Some(space.with(f))
}

/// Clone the handle to the **process address space** of the thread currently
/// switched in on `cpu`, or [`None`] (fail closed) when that CPU has no
/// published space.
///
/// This is what `thread_create` reaches for: creating a thread needs the
/// process's whole user-execution context — its live address space to reserve
/// the new stack in, its switch-in hook, and its port's enter-user handle — and
/// an owning [`Arc`] to clone into the new thread's control block, not the
/// borrowed view [`with_current_live_space`] gives. Taking a *clone* is what
/// keeps the new thread's handle alive independently of the creating thread's.
///
/// # Safety of the reconstruction
///
/// A published handle can only be formed by borrowing from a live
/// `Arc<ProcessSpace>`, so the refcount this takes a share of is that
/// allocation's own; and the slot is `Some` only while a thread of that
/// process runs on `cpu`, so the allocation is live for the duration of this
/// call.
#[must_use]
pub fn current_process_space(cpu: CpuId) -> Option<Arc<ProcessSpace>> {
    let state = cpu_state::get(cpu)?;
    // Lift the (Copy) pointer out from under the slot lock before touching the
    // refcount, exactly as `with_current_live_space` does.
    let ptr = {
        let guard = state.live_space.lock();
        *guard
    }?;
    // SAFETY: see the reconstruction argument above.
    Some(unsafe { ptr.clone_owner() })
}

/// Test-only publication of a process space on a CPU, holding the strong
/// reference the publication borrows from — the stand-in for the running
/// thread's control block, which owns one for its whole life.
///
/// Owning the `Arc` here is what makes the test publication the same shape as
/// the production one: the slot cannot outlive the allocation it names, so
/// [`current_process_space`]'s reconstruction finds a live refcount.
#[cfg(test)]
pub(crate) struct LiveSpacePublishGuard {
    cpu: CpuId,
    /// Kept solely to hold the publication's pointee alive; the slot borrows
    /// from it.
    _owner: Arc<ProcessSpace>,
}

#[cfg(test)]
impl Drop for LiveSpacePublishGuard {
    fn drop(&mut self) {
        clear_live_space(self.cpu);
    }
}

/// Test-only: publish `space` as the current process space for `cpu`,
/// returning a guard that clears the slot when dropped.
///
/// Lets sibling in-crate test modules (notably `live_producer`) exercise the
/// [`with_current_live_space`] path without driving a full context switch.
#[cfg(test)]
pub(crate) fn publish_live_space_for_test(
    cpu: CpuId,
    space: Arc<ProcessSpace>,
) -> LiveSpacePublishGuard {
    assert!(
        crate::test_boot::is_claimed_cpu(cpu),
        "publish only on a CPU this test claimed"
    );
    if let Some(state) = cpu_state::get(cpu) {
        *state.live_space.lock() = Some(LiveSpacePtr::borrowed(&space));
    }
    LiveSpacePublishGuard { cpu, _owner: space }
}

/// Test-only: publish `region` as the stack the task running on `cpu` is
/// using, returning a guard that retracts it when dropped.
///
/// Lets a sibling in-crate test module (notably `panic`) exercise the
/// kthread-stack unwind path without driving a full context switch. The
/// guard mirrors production's publish/clear pairing, so no publication
/// leaks into a sibling test.
#[cfg(test)]
pub(crate) fn publish_running_stack_for_test(
    cpu: CpuId,
    region: KernelStackRegion,
) -> RunningStackPublishGuard {
    assert!(
        crate::test_boot::is_claimed_cpu(cpu),
        "publish only on a CPU this test claimed"
    );
    publish_running_stack(cpu, region);
    RunningStackPublishGuard { cpu }
}

/// Retracts a [`publish_running_stack_for_test`] publication on drop.
#[cfg(test)]
pub(crate) struct RunningStackPublishGuard {
    cpu: CpuId,
}

#[cfg(test)]
impl Drop for RunningStackPublishGuard {
    fn drop(&mut self) {
        clear_running_stack(self.cpu);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    extern crate std;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
    use std::sync::Arc;

    use tairix_arch_api::{PrepareError, TaskEntry};
    use tairix_kernel_mem::{Slab, SlabError, SlabHandle};
    use tairix_kernel_sched_api::{SchedulerConfig, TaskState};

    use crate::sched::Scheduler;
    use crate::test_arch::TestArch;

    /// The task the hand-driven dispatch steps run.
    const TASK: TaskId = 7;

    /// What a [`RecordingCs`] saw — one recorder per test, so parallel
    /// test threads never share state.
    struct Recorder {
        prepares: AtomicUsize,
        switches: AtomicUsize,
        last_stack_top: AtomicU64,
        last_arg: AtomicU64,
        last_prev: AtomicU64,
        last_next: AtomicU64,
        /// Cooperative-park bracket calls observed (`enter` + `leave` each
        /// count one), so a test can assert which suspend thunk ran.
        brackets: AtomicUsize,
        /// The CPU whose slots `switch` samples, mid-switch; `u32::MAX` for
        /// none.
        observed_cpu: AtomicU32,
        /// The observed CPU's resume slot was published at switch time.
        published_during_switch: AtomicBool,
        /// The observed CPU's kill-gate slot was published at switch time.
        gate_during_switch: AtomicBool,
        /// Once set, the next switch into a task parks it through the
        /// observed CPU's published handle, as its own control flow would.
        park_on_switch: AtomicBool,
        /// Once set, the next switch into a task runs this as the task's
        /// body would, with its root loaded.
        during_switch: tairix_sync::SpinLock<Option<Box<dyn FnOnce() + Send>>>,
        /// The observed CPU's kernel-activity crumb at switch time.
        #[cfg(feature = "watchdog-diagnostics")]
        crumb_during_switch: core::sync::atomic::AtomicU8,
    }

    impl Recorder {
        /// Const-constructible, so a test's recorder can be a `static`
        /// rather than an allocation.
        const fn new() -> Self {
            Self {
                prepares: AtomicUsize::new(0),
                switches: AtomicUsize::new(0),
                last_stack_top: AtomicU64::new(0),
                last_arg: AtomicU64::new(0),
                last_prev: AtomicU64::new(0),
                last_next: AtomicU64::new(0),
                brackets: AtomicUsize::new(0),
                observed_cpu: AtomicU32::new(u32::MAX),
                published_during_switch: AtomicBool::new(false),
                gate_during_switch: AtomicBool::new(false),
                park_on_switch: AtomicBool::new(false),
                during_switch: tairix_sync::SpinLock::new(None),
                #[cfg(feature = "watchdog-diagnostics")]
                crumb_during_switch: core::sync::atomic::AtomicU8::new(u8::MAX),
            }
        }
    }

    /// A faithful host [`ContextSwitch`] double. `prepare` seeds a
    /// plausible in-bounds frame and records its arguments; `switch` is a
    /// no-op (real control transfer is bare-metal only) that records the
    /// pointers it was handed. Carries a `&'static Recorder` so it stays
    /// `Copy + Send + Sync`.
    #[derive(Copy, Clone)]
    struct RecordingCs(&'static Recorder);

    /// Frame the double reserves below the region's top; below the kthread
    /// stacks, above the 16-byte too-small probe.
    const DOUBLE_FRAME: usize = 64;

    impl ContextSwitch for RecordingCs {
        fn prepare(
            &self,
            ctx: &mut TaskContext,
            stack: KernelStackRegion,
            _entry: TaskEntry,
            arg: usize,
        ) -> Result<(), PrepareError> {
            let frame = stack.seed_frame(DOUBLE_FRAME)?;
            self.0.prepares.fetch_add(1, Ordering::SeqCst);
            self.0
                .last_stack_top
                .store(stack.top_addr(), Ordering::SeqCst);
            self.0.last_arg.store(arg as u64, Ordering::SeqCst);
            ctx.stack_pointer = frame.addr().get() as u64;
            Ok(())
        }

        unsafe fn switch(&self, prev: *mut TaskContext, next: *mut TaskContext) {
            self.0.switches.fetch_add(1, Ordering::SeqCst);
            self.0.last_prev.store(prev as u64, Ordering::SeqCst);
            self.0.last_next.store(next as u64, Ordering::SeqCst);
            // The crumb stamped on the way in is overwritten by
            // `switch_return` the instant this returns, so it is observable
            // nowhere else.
            if let Some(state) = cpu_state::get(self.0.observed_cpu.load(Ordering::SeqCst)) {
                if state.resume.lock().is_some() {
                    self.0.published_during_switch.store(true, Ordering::SeqCst);
                }
                if state.gate.lock().is_some() {
                    self.0.gate_during_switch.store(true, Ordering::SeqCst);
                }
                #[cfg(feature = "watchdog-diagnostics")]
                self.0
                    .crumb_during_switch
                    .store(state.kbc_site.load(Ordering::SeqCst), Ordering::SeqCst);
            }
            let body = self.0.during_switch.lock().take();
            if let Some(body) = body {
                body();
            }
            if self.0.park_on_switch.swap(false, Ordering::SeqCst) {
                let cpu = self.0.observed_cpu.load(Ordering::SeqCst);
                assert!(reschedule_current(cpu, RescheduleAction::Park));
            }
            // No control transfer on the host (see the module docs); the
            // real switch is proven by the per-arch QEMU verticals.
        }

        unsafe fn enter_cooperative_park(&self) {
            self.0.brackets.fetch_add(1, Ordering::SeqCst);
        }

        unsafe fn leave_cooperative_park(&self) {
            self.0.brackets.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// A `ContextSwitch` double whose `prepare` always fails closed, used
    /// to prove the shim turns an unrunnable stack into a clean `Exit`.
    #[derive(Copy, Clone)]
    struct FailingCs;

    impl ContextSwitch for FailingCs {
        fn prepare(
            &self,
            _ctx: &mut TaskContext,
            _stack: KernelStackRegion,
            _entry: TaskEntry,
            _arg: usize,
        ) -> Result<(), PrepareError> {
            Err(PrepareError::TooSmall)
        }

        unsafe fn switch(&self, _prev: *mut TaskContext, _next: *mut TaskContext) {
            unreachable!("FailingCs never reaches a runnable task")
        }
    }

    /// This test's own recorder, as a `static` rather than a leaked box: the
    /// interpreter cannot tell a deliberately leaked fixture from a real
    /// leak, so the fixture allocates nothing at all. Each expansion declares
    /// its own `static`, so parallel test threads still never share one.
    macro_rules! recorder {
        () => {{
            static REC: Recorder = Recorder::new();
            &REC
        }};
    }

    /// A fresh zeroed counter for a user kthread's `pre_resume` hook to
    /// tick, allocation-free for the same reason the recorder is.
    macro_rules! pre_resume_counter {
        () => {{
            static HITS: AtomicUsize = AtomicUsize::new(0);
            &HITS
        }};
    }

    /// Build a boxed control block directly (bypassing the scheduler) so a
    /// test can drive [`dispatch_step`] and inspect the shim's state
    /// machine without a real context switch.
    ///
    /// Boxed for the stable heap address the raw-pointer protocol needs
    /// (the production `spawn` path boxes for the same reason).
    #[allow(clippy::unnecessary_box_returns)]
    fn control_with<C: ContextSwitch + Copy, S: KernelStack>(
        cs: C,
        stack: S,
    ) -> Box<ThreadControl<C, S>> {
        Box::new(ThreadControl {
            cs,
            task_ctx: TaskContext::empty(),
            dispatch_ctx: TaskContext::empty(),
            action: TaskAction::Yield,
            state: RunState::NotStarted,
            stack,
            work: Some(Box::new(|_y: &mut Yielder<C>| BodyEnd::Exit)),
            pre_resume: None,
            live: None,
            pending_upgrade: None,
            gate: None,
            row: Arc::new(LineRow::new()),
            entered_user: false,
        })
    }

    /// Like [`control_with`] but a **user** kthread: it carries a
    /// `pre_resume` hook that increments `hits` on every switch-in, so a
    /// test can prove the hook fires and the resume handle is published.
    #[allow(clippy::unnecessary_box_returns)]
    fn user_control_with<C: ContextSwitch + Copy, S: KernelStack>(
        cs: C,
        stack: S,
        hits: &'static AtomicUsize,
    ) -> Box<ThreadControl<C, S>> {
        Box::new(ThreadControl {
            cs,
            task_ctx: TaskContext::empty(),
            dispatch_ctx: TaskContext::empty(),
            action: TaskAction::Yield,
            state: RunState::NotStarted,
            stack,
            work: Some(Box::new(|_y: &mut Yielder<C>| BodyEnd::Exit)),
            pre_resume: Some(Box::new(move |_stack_top: u64, _tag: AddressTag| {
                hits.fetch_add(1, Ordering::SeqCst);
            })),
            live: None,
            pending_upgrade: None,
            gate: None,
            row: Arc::new(LineRow::new()),
            entered_user: false,
        })
    }

    #[test]
    fn first_dispatch_step_prepares_then_switches_in() {
        let rec = recorder!();
        let cs = RecordingCs(rec);
        let stack = BoxStack::new().expect("stack allocates");
        let top = stack.top();
        let mut control = control_with(cs, stack);
        let ctl_addr = addr_of_mut!(*control) as u64;

        let action = dispatch_step(&mut control, crate::test_boot::claim_cpu(), TASK);

        // One prepare, with the stack's top and the control block's exposed
        // address as the entry argument. That the *entry* is `trampoline` is
        // not checkable here: identifying a function by its address is
        // unspecified — two coercions of one item need not compare equal, and
        // the interpreter mints a fresh address per cast — and the host never
        // transfers control into the seeded frame. It is proven where the
        // transfer is real: every QEMU kthread vertical runs a task body,
        // which only the trampoline entry reaches.
        assert_eq!(rec.prepares.load(Ordering::SeqCst), 1);
        assert_eq!(rec.last_stack_top.load(Ordering::SeqCst), top);
        assert_eq!(rec.last_arg.load(Ordering::SeqCst), ctl_addr);
        // Then exactly one switch, dispatch_ctx -> task_ctx.
        assert_eq!(rec.switches.load(Ordering::SeqCst), 1);
        assert_eq!(control.state, RunState::Running);
        // The no-op double leaves the action at its initial value.
        assert_eq!(action, Ok(TaskAction::Yield));
    }

    /// A quantum that expires after the scheduler arms the timer but before
    /// the task reaches user mode must survive the dispatch preparation.
    /// The timer is one-shot, so erasing that latch would enter a CPU-bound
    /// task with neither an armed timer nor a pending reschedule.
    #[test]
    fn dispatch_step_preserves_a_tick_fired_after_policy_arm() {
        let cpu = crate::test_boot::claim_cpu();
        let rec = recorder!();
        let mut control = control_with(RecordingCs(rec), BoxStack::new().expect("stack allocates"));

        // Model the timer firing in EL1 after the policy arm and before the
        // context switch into user mode.
        crate::preempt::note_preempt_tick(cpu);
        let _ = dispatch_step(&mut control, cpu, TASK);

        assert!(crate::preempt::take_preempt_pending(cpu));
    }

    /// `dispatch_step` stamps the `user_switch` kernel-activity breadcrumb
    /// on the way into the context switch, so a CPU wedged in the arch
    /// switch or early task execution (before its first trap re-stamps the
    /// crumb) is diagnosed as `user_switch` rather than the coarse
    /// scheduler `dispatch` region.
    ///
    /// Observed from inside the switch, because the crumb is deliberately
    /// replaced by `switch_return` the moment control comes back; after
    /// `dispatch_step` returns there is nothing left to read.
    #[cfg(feature = "watchdog-diagnostics")]
    #[test]
    fn dispatch_step_stamps_the_user_switch_breadcrumb() {
        let cpu = crate::test_boot::claim_cpu();
        let rec = recorder!();
        rec.observed_cpu.store(cpu, Ordering::SeqCst);
        let hits = pre_resume_counter!();
        // A *user* kthread: a kernel one never leaves EL1 and is crumbed
        // `kernel_body` instead.
        let mut control = user_control_with(
            RecordingCs(rec),
            BoxStack::new().expect("stack allocates"),
            hits,
        );

        let _ = dispatch_step(&mut control, cpu, TASK);

        assert_eq!(
            rec.crumb_during_switch.load(Ordering::SeqCst),
            crate::watchdog::KernelBreadcrumb::UserSwitch as u8,
            "the crumb into the context switch is user_switch",
        );
        // And it is replaced on the way back out, so a wedge in the
        // dispatcher-side teardown is not misattributed to the task.
        let state = cpu_state::get(cpu).expect("test CPU index is in range");
        assert_eq!(
            state.kbc_site.load(Ordering::SeqCst),
            crate::watchdog::KernelBreadcrumb::SwitchReturn as u8,
        );
    }

    #[test]
    fn second_dispatch_step_skips_prepare() {
        let rec = recorder!();
        let mut control = control_with(RecordingCs(rec), BoxStack::new().expect("stack allocates"));

        let cpu = crate::test_boot::claim_cpu();
        let _ = dispatch_step(&mut control, cpu, TASK);
        let _ = dispatch_step(&mut control, cpu, TASK);

        // Prepare happens once; each step switches in.
        assert_eq!(rec.prepares.load(Ordering::SeqCst), 1);
        assert_eq!(rec.switches.load(Ordering::SeqCst), 2);
        assert_eq!(control.state, RunState::Running);
    }

    #[test]
    fn failed_prepare_exits_without_switching() {
        let mut control = control_with(FailingCs, BoxStack::new().expect("stack allocates"));

        let action = dispatch_step(&mut control, crate::test_boot::claim_cpu(), TASK);

        // Fail closed: report Exit, mark terminal, never switch into an
        // unrunnable context.
        assert_eq!(action, Ok(TaskAction::Exit));
        assert_eq!(control.state, RunState::Finished);
    }

    #[test]
    fn finished_task_reports_exit_without_touching_the_port() {
        let rec = recorder!();
        let mut control = control_with(RecordingCs(rec), BoxStack::new().expect("stack allocates"));
        control.state = RunState::Finished;

        let action = dispatch_step(&mut control, crate::test_boot::claim_cpu(), TASK);

        assert_eq!(action, Ok(TaskAction::Exit));
        // A terminal task is never prepared or switched into again.
        assert_eq!(rec.prepares.load(Ordering::SeqCst), 0);
        assert_eq!(rec.switches.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn yielder_yield_now_records_action_and_switches_back() {
        let rec = recorder!();
        let cs = RecordingCs(rec);
        let mut control = control_with(cs, BoxStack::new().expect("stack allocates"));
        let ctl: *mut ThreadControl<RecordingCs, BoxStack> = addr_of_mut!(*control);

        let mut yielder = unsafe { yielder_of(ctl) };

        yielder.yield_now();
        assert_eq!(control.action, TaskAction::Yield);
        yielder.park();
        assert_eq!(control.action, TaskAction::Park);

        // Each suspension switches task_ctx -> dispatch_ctx.
        assert_eq!(rec.switches.load(Ordering::SeqCst), 2);
        assert_eq!(
            rec.last_prev.load(Ordering::SeqCst),
            unsafe { addr_of_mut!((*ctl).task_ctx) } as u64
        );
        assert_eq!(rec.last_next.load(Ordering::SeqCst), unsafe {
            addr_of_mut!((*ctl).dispatch_ctx)
        } as u64);
    }

    #[test]
    fn a_body_and_all_it_owns_are_dropped_before_its_user_entry_is_taken() {
        let rec = recorder!();
        let mut control = control_with(RecordingCs(rec), BoxStack::new().expect("stack allocates"));
        let ctl: *mut ThreadControl<RecordingCs, BoxStack> = addr_of_mut!(*control);
        let mut yielder = unsafe { yielder_of(ctl) };
        let owned = Arc::new(());
        let held = Arc::clone(&owned);
        let entry = UserThreadEntry {
            port: &crate::test_arch::NEVER_ENTER_USER,
            regs: tairix_arch_api::UserEntry::new(0x1000, 0x2000, 0, 0),
        };
        let work: Work<RecordingCs> = Box::new(move |_| {
            assert_eq!(
                Arc::strong_count(&held),
                2,
                "the body runs holding its capture"
            );
            BodyEnd::EnterUser(entry)
        });

        let end = run_body(work, &mut yielder);

        assert!(matches!(end, BodyEnd::EnterUser(_)));
        assert_eq!(
            Arc::strong_count(&owned),
            1,
            "the body's captures outlived it"
        );
    }

    #[test]
    fn spawn_kthread_admits_a_task_on_a_live_scheduler() {
        let cpu = crate::test_boot::claim_cpu();
        let arch = Arc::new(TestArch::on_cpu(cpu));
        let scheduler = Scheduler::new(SchedulerConfig::defaults_for(cpu + 1), Arc::clone(&arch))
            .expect("scheduler builds");
        let rec = recorder!();

        let id = spawn_kthread(&scheduler, RecordingCs(rec), cpu, Priority::Normal, |_y| {})
            .expect("kthread admitted");
        assert_eq!(scheduler.live_task_count(), 1);

        // One dispatch step runs the shim body, which (with the host's
        // no-op switch) reports Yield, so the task is re-enqueued and stays
        // live. The real coroutine run-to-exit is proven under QEMU.
        let _ = scheduler.step(cpu);
        assert!(scheduler.run_count(id).expect("known task") >= 1);
        assert_ne!(scheduler.state_of(id), TaskState::Exited);
    }

    /// Admitting a kthread makes no allocation it cannot refuse: a heap that
    /// refuses its control block, its body, its line row or the scheduler's
    /// record answers `OutOfMemory` and admits nothing.
    #[test]
    fn a_kthread_the_heap_refuses_is_not_admitted() {
        let cpu = crate::test_boot::claim_cpu();
        let arch = Arc::new(TestArch::on_cpu(cpu));
        let scheduler = Scheduler::new(SchedulerConfig::defaults_for(cpu + 1), Arc::clone(&arch))
            .expect("scheduler builds");
        let rec = recorder!();
        let refused = Err(tairix_kernel_sched_api::SchedError::OutOfMemory);
        let admitted = crate::test_alloc::past_each_refusal(&refused, || {
            let answer =
                spawn_kthread(&scheduler, RecordingCs(rec), cpu, Priority::Normal, |_y| {})
                    .map(drop);
            if answer.is_err() {
                assert_eq!(scheduler.live_task_count(), 0, "a refusal admitted a task");
            }
            answer
        });
        assert_eq!(admitted, Ok(()));
        assert_eq!(scheduler.live_task_count(), 1);
    }

    // --- Stack reclaim + use-after-free -------------

    /// A kernel stack carved from a [`Slab`] slot so the slab's software
    /// use-after-free tag check covers it: freeing the
    /// stack rotates the slot tag, so the stale [`SlabHandle`] the freed
    /// stack held is rejected as a [`SlabError::TagMismatch`].
    struct SlabStack {
        slab: Rc<RefCell<Slab>>,
        handle: SlabHandle,
        /// Usable base inside the slot, carrying the slot's own write
        /// provenance rather than an address re-derived from an integer.
        base: NonNull<u8>,
    }

    impl SlabStack {
        /// Reserve a slot and align a kthread stack inside it.
        fn new(slab: &Rc<RefCell<Slab>>) -> (Self, SlabHandle) {
            let handle = slab.borrow_mut().alloc().expect("slab slot");
            let mut guard = slab.borrow_mut();
            let slot = guard.slot_mut(handle).expect("live slot");
            let start = slot.as_mut_ptr();
            // Align the usable base up to STACK_ALIGN within the slot; the
            // slot is oversized by STACK_ALIGN so the aligned stack fits.
            let pad = start.align_offset(STACK_ALIGN);
            // SAFETY: the slot is oversized by STACK_ALIGN, so the aligned
            // base and the whole stack above it stay inside it.
            let base = NonNull::new(unsafe { start.add(pad) }).expect("live slot base");
            drop(guard);
            (
                Self {
                    slab: Rc::clone(slab),
                    handle,
                    base,
                },
                handle,
            )
        }
    }

    // SAFETY: `region` is a STACK_ALIGN-aligned `KTHREAD_STACK_BYTES` run
    // inside the slab slot (oversized by STACK_ALIGN so it fits), reached
    // through the slot's own pointer. The slot stays valid until `Drop`
    // frees it, which is when the stack value itself is dropped.
    unsafe impl KernelStack for SlabStack {
        fn region(&self) -> KernelStackRegion {
            // SAFETY: the aligned run lies wholly inside the live slot.
            unsafe { KernelStackRegion::new(self.base, KTHREAD_STACK_BYTES) }
        }
    }

    impl Drop for SlabStack {
        fn drop(&mut self) {
            // Reclaim the slab slot; the tag rotation on the next alloc
            // makes the handle this stack held a detectable UAF.
            let _ = self.slab.borrow_mut().free(self.handle);
        }
    }

    #[test]
    fn exiting_kthread_reclaims_its_stack_and_a_stale_handle_is_a_uaf() {
        let slab = Rc::new(RefCell::new(
            // One slot, oversized so a 16-aligned stack fits inside it.
            Slab::new(KTHREAD_STACK_BYTES + STACK_ALIGN, 1).expect("slab"),
        ));
        let (stack, stale) = SlabStack::new(&slab);
        assert_eq!(slab.borrow().live(), 1);

        // The control block owns the stack, exactly as a spawned kthread's
        // shim body does. Dropping it models the scheduler dropping the
        // body when the task exits.
        let control = control_with(RecordingCs(recorder!()), stack);
        drop(control);

        // The stack was reclaimed.
        assert_eq!(slab.borrow().live(), 0);

        // Re-allocating the slot rotates its tag, so the stale handle the
        // freed stack held is now a use-after-free the slab rejects — there is no silent reuse of a dangling
        // kernel stack.
        let _fresh = slab.borrow_mut().alloc().expect("slot reused");
        assert_eq!(
            slab.borrow_mut().slot_mut(stale).err(),
            Some(SlabError::TagMismatch)
        );
    }

    // --- EL0 reschedule seam (plans/SPAWN.md SP2) ----------------------
    //
    // Each test claims its CPU of the shared resume table, and clears any
    // handle it publishes before returning.

    #[test]
    fn reschedule_current_without_a_published_handle_is_false() {
        // No user task is running on a fresh CPU, so the trap path is told
        // to fall back to an ordinary syscall return (fail closed).
        let cpu = crate::test_boot::claim_cpu();
        assert!(!reschedule_current(cpu, RescheduleAction::Yield));
        assert!(!reschedule_current(cpu, RescheduleAction::Exit));
    }

    /// A caller on another CPU cannot suspend the task switched in on `cpu`:
    /// a CPU id read before the caller last parked may name one it has since
    /// left, and suspending through it would run that task's dispatcher on
    /// the caller's core.
    #[test]
    fn reschedule_current_refuses_a_cpu_the_caller_is_not_on() {
        let _ = crate::test_boot::claim_scheduler();
        let (here, elsewhere) = (crate::test_boot::claim_cpu(), crate::test_boot::claim_cpu());
        crate::test_boot::run_claim_on(here);
        crate::test_boot::with_park_probe(
            elsewhere,
            |_| unreachable!("suspended the task on another CPU"),
            |probe| {
                assert!(!reschedule_current(elsewhere, RescheduleAction::Park));
                assert_eq!(probe.parks(), 0);
            },
        );
    }

    #[test]
    fn reschedule_current_out_of_range_cpu_is_false() {
        // A CPU index beyond the test table never indexes out of bounds; it
        // fails closed like an unpublished slot.
        assert!(!reschedule_current(CpuId::MAX, RescheduleAction::Yield));
    }

    #[test]
    fn reschedule_current_suspends_a_published_user_task() {
        let rec = recorder!();
        let cs = RecordingCs(rec);
        let mut control = control_with(cs, BoxStack::new().expect("stack allocates"));
        let block = NonNull::from(&mut *control);
        let ctl: *mut ThreadControl<RecordingCs, BoxStack> = block.as_ptr();
        let cpu = crate::test_boot::claim_cpu();

        // Model `dispatch_step`'s publish, then drive the trap-path entry
        // point directly. The handle's thunk reconstructs the task's
        // Yielder and suspends it: one switch, task_ctx -> dispatch_ctx,
        // with the requested action recorded.
        publish_resume::<RecordingCs, BoxStack>(cpu, block);
        assert!(reschedule_current(cpu, RescheduleAction::Exit));

        assert_eq!(rec.switches.load(Ordering::SeqCst), 1);
        assert_eq!(control.action, TaskAction::Exit);
        assert_eq!(
            rec.last_prev.load(Ordering::SeqCst),
            unsafe { addr_of_mut!((*ctl).task_ctx) } as u64
        );
        assert_eq!(rec.last_next.load(Ordering::SeqCst), unsafe {
            addr_of_mut!((*ctl).dispatch_ctx)
        } as u64);

        // After the dispatcher retires the handle, the slot is empty again.
        clear_resume(cpu);
        assert!(!reschedule_current(cpu, RescheduleAction::Yield));
    }

    /// A kthread's body reaches the row its control block was made with
    /// through the handle published for it, and none once that is withdrawn.
    #[test]
    fn a_published_kthread_answers_the_row_it_was_made_with() {
        let rec = recorder!();
        let mut control = control_with(RecordingCs(rec), BoxStack::new().expect("stack allocates"));
        let block = NonNull::from(&mut *control);
        let cpu = crate::test_boot::claim_cpu();
        publish_resume::<RecordingCs, BoxStack>(cpu, block);
        let row = current_line_row(cpu);
        clear_resume(cpu);
        assert!(
            row.is_some_and(|row| Arc::ptr_eq(&row, &control.row)),
            "its own row"
        );
        assert!(current_line_row(cpu).is_none(), "and none once withdrawn");
    }

    /// The corruption `check` found on `control`'s stack with the task
    /// suspended at `task_sp`.
    fn corruption_of<C: ContextSwitch + Copy, S: KernelStack>(
        check: StackCheck,
        control: &ThreadControl<C, S>,
        task_sp: u64,
    ) -> StackCorruption {
        let region = control.stack.region();
        StackCorruption {
            check,
            task: TASK,
            task_sp,
            base: region.base_addr(),
            top: region.top_addr(),
        }
    }

    /// `plans/OPEN-DEFECTS.md` D44's backstop: a saved kernel stack pointer
    /// off the task's own stack is a foreign continuation somebody wrote into
    /// this save area. Another task's context is already lost, so the step
    /// reports the corruption rather than switch into it.
    #[test]
    fn dispatch_step_refuses_a_suspension_point_on_a_foreign_stack() {
        let rec = recorder!();
        let cpu = crate::test_boot::claim_cpu();
        let mut control = control_with(RecordingCs(rec), BoxStack::new().expect("stack allocates"));

        // One ordinary step seeds a real, in-bounds suspension point.
        assert_eq!(
            dispatch_step(&mut control, cpu, TASK),
            Ok(TaskAction::Yield)
        );
        let switches = rec.switches.load(Ordering::SeqCst);
        assert!(control.stack.carries(control.task_ctx.stack_pointer));

        // Now poke a pointer into a *different* stack, exactly as a park
        // against a foreign control block would have left behind.
        let foreign = BoxStack::new().expect("stack allocates");
        let poked = foreign.top() - 64;
        control.task_ctx.stack_pointer = poked;
        assert_eq!(
            dispatch_step(&mut control, cpu, TASK),
            Err(corruption_of(StackCheck::Suspension, &control, poked))
        );
        assert_eq!(
            rec.switches.load(Ordering::SeqCst),
            switches,
            "a foreign suspension point must not be switched into"
        );
    }

    /// A refused task leaves this CPU naming nothing, so the report that
    /// follows walks the dispatcher's stack rather than the corrupt one.
    #[test]
    fn a_refused_dispatch_step_publishes_nothing_for_the_cpu() {
        let cpu = crate::test_boot::claim_cpu();
        let names_nothing = |sp: u64| {
            assert!(
                current_process_space(cpu).is_none(),
                "a refused task must leave no live-space publication"
            );
            assert!(
                !reschedule_current(cpu, RescheduleAction::Yield),
                "a refused task must leave no resume handle to switch into"
            );
            assert!(
                running_stack(cpu, sp).is_none(),
                "a refused task's stack must not be the one the report walks"
            );
        };
        let live = || {
            Some(Arc::new(crate::procspace::ProcessSpace::for_test(
                crate::procspace::host_test_space!(),
            )))
        };

        // Refused before the switch, at a foreign suspension point.
        let hits = pre_resume_counter!();
        let mut control = user_control_with(
            RecordingCs(recorder!()),
            BoxStack::new().expect("stack allocates"),
            hits,
        );
        control.live = live();
        // One ordinary step seeds a real suspension point, publishes both
        // handles across the switch, and clears them on the way back.
        assert_eq!(
            dispatch_step(&mut control, cpu, TASK),
            Ok(TaskAction::Yield)
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let foreign = BoxStack::new().expect("stack allocates");
        control.task_ctx.stack_pointer = foreign.top() - 64;
        assert!(dispatch_step(&mut control, cpu, TASK).is_err());
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "a refused task's switch-in hook must not run, so its user root is \
             never activated"
        );
        names_nothing(control.stack.top() - 64);

        // Refused after the switch, at a disturbed guard.
        let mut guarded = user_control_with(
            RecordingCs(recorder!()),
            GuardDouble {
                inner: BoxStack::new().expect("stack allocates"),
                violated: true,
            },
            pre_resume_counter!(),
        );
        guarded.live = live();
        assert!(dispatch_step(&mut guarded, cpu, TASK).is_err());
        names_nothing(guarded.stack.top() - 64);
    }

    #[test]
    fn a_kernel_stack_carries_only_its_own_usable_region() {
        let stack = BoxStack::new().expect("stack allocates");
        let top = stack.top();
        assert!(stack.carries(top - 8), "one word below the top is on-stack");
        assert!(
            stack.carries(top - stack.usable_bytes()),
            "the usable base is on-stack"
        );
        assert!(!stack.carries(top), "the exclusive top is past the end");
        assert!(
            !stack.carries(top - stack.usable_bytes() - 8),
            "the guard region below the usable base is not a legitimate frame"
        );
        assert!(
            !stack.carries(0),
            "a null suspension point is never on-stack"
        );
    }

    /// The published running stack is believed only for a stack pointer
    /// actually on it, so a publication a later task left behind can never
    /// aim the panic unwinder at a retired stack.
    #[test]
    #[should_panic(expected = "publish only on a CPU this test claimed")]
    fn a_live_space_published_on_an_unclaimed_cpu_is_refused() {
        // CPU 0 is the one every unpinned test reports: a space published
        // there is what a sibling's snapshot refreeze once picked up.
        let _ = publish_live_space_for_test(
            0,
            Arc::new(ProcessSpace::for_test(crate::procspace::host_test_space!())),
        );
    }

    #[test]
    #[should_panic(expected = "publish only on a CPU this test claimed")]
    fn a_running_stack_published_on_an_unclaimed_cpu_is_refused() {
        let stack = BoxStack::new().expect("stack allocates");
        let _ = publish_running_stack_for_test(7, stack.region());
    }

    #[test]
    fn the_published_running_stack_answers_only_for_an_sp_on_it() {
        let cpu = crate::test_boot::claim_cpu();
        let other = crate::test_boot::claim_cpu();
        let stack = BoxStack::new().expect("stack allocates");
        let region = stack.region();
        let base = region.base_addr();
        let top = region.top_addr();

        assert!(
            running_stack(cpu, base).is_none(),
            "nothing published, nothing vouched for"
        );

        let published = publish_running_stack_for_test(cpu, region);
        let found = running_stack(cpu, base).expect("sp on the published stack");
        assert_eq!(found.base_addr(), base);
        assert_eq!(found.top_addr(), top);
        assert!(running_stack(cpu, top - 8).is_some(), "last word is on it");
        assert!(running_stack(cpu, top).is_none(), "the top is exclusive");
        assert!(running_stack(cpu, base - 8).is_none(), "below the base");
        assert!(running_stack(cpu, 0).is_none(), "a null sp is never on it");

        // A different CPU's slot is untouched by this one's publication.
        assert!(
            running_stack(other, base).is_none(),
            "the publication is this CPU's alone"
        );

        drop(published);
        assert!(
            running_stack(cpu, base).is_none(),
            "the publication is retracted when the task switches out"
        );
    }

    #[test]
    fn reschedule_action_maps_onto_task_action() {
        assert_eq!(to_task_action(RescheduleAction::Yield), TaskAction::Yield);
        assert_eq!(to_task_action(RescheduleAction::Park), TaskAction::Park);
        assert_eq!(to_task_action(RescheduleAction::Exit), TaskAction::Exit);
    }

    #[test]
    fn user_dispatch_step_runs_pre_resume_and_publishes_then_clears() {
        let rec = recorder!();
        let hits = pre_resume_counter!();
        let cpu = crate::test_boot::claim_cpu();
        let mut control = user_control_with(
            RecordingCs(rec),
            BoxStack::new().expect("stack allocates"),
            hits,
        );

        // The host switch is a no-op that returns immediately, so a step
        // publishes the handle, runs `pre_resume`, switches in, and clears
        // the handle before returning.
        let _ = dispatch_step(&mut control, cpu, TASK);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        // Handle retired: nothing to reschedule on this CPU now.
        assert!(!reschedule_current(cpu, RescheduleAction::Yield));

        // `pre_resume` runs again on the next switch-in (every step
        // reactivates the user address space).
        let _ = dispatch_step(&mut control, cpu, TASK);
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn dispatch_step_installs_a_pending_user_upgrade_then_treats_the_task_as_user() {
        // A loading task's body deposits a `UserUpgrade` through
        // `become_user`; the next dispatch must move the built root-
        // activation hook + live space into the control block, consume the
        // pending slot, and resume the task as a fully-formed user kthread
        // (its `pre_resume` fires) — `plans/FIX-DESKTOP.md` §2.6.5.
        let rec = recorder!();
        let hits = pre_resume_counter!();
        let cpu = crate::test_boot::claim_cpu();
        let mut control = control_with(RecordingCs(rec), BoxStack::new().expect("stack allocates"));

        // Before the upgrade the task is a plain kernel kthread.
        assert!(control.pre_resume.is_none());

        // Deposit the upgrade exactly as `Yielder::become_user` would.
        control.pending_upgrade = Some(UserUpgrade {
            pre_resume: Box::new(move |_stack_top: u64, _tag: AddressTag| {
                hits.fetch_add(1, Ordering::SeqCst);
            }),
            live: crate::test_live::fake_process_space(),
        });

        let _ = dispatch_step(&mut control, cpu, TASK);

        // The deposited hook is now the task's own `pre_resume`, the pending
        // slot is drained, and the dispatcher ran the hook this very step
        // (treated the task as a user kthread).
        assert!(control.pending_upgrade.is_none());
        assert!(control.pre_resume.is_some());
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // The upgrade is one-shot: a later step runs the installed hook
        // again (an ordinary user step) but installs nothing new.
        let _ = dispatch_step(&mut control, cpu, TASK);
        assert!(control.pending_upgrade.is_none());
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn kernel_dispatch_step_publishes_a_body_handle_then_clears_it() {
        let rec = recorder!();
        let cpu = crate::test_boot::claim_cpu();
        rec.observed_cpu.store(cpu, Ordering::SeqCst);
        // A plain kernel kthread (no `pre_resume`) is enrolled in the
        // resume table for the duration of its step — its body can suspend
        // through a blocking primitive (`reschedule_current`) exactly like
        // a user task's syscall trap — and retired the instant it switches
        // back.
        let mut control = control_with(RecordingCs(rec), BoxStack::new().expect("stack allocates"));
        let _ = dispatch_step(&mut control, cpu, TASK);
        // The host double's `switch` observed the published slot while the
        // task was "running".
        assert!(
            rec.published_during_switch.load(Ordering::SeqCst),
            "a kernel kthread's step must publish a resume handle"
        );
        // Retired after the switch-back: nothing to reschedule now.
        assert!(!reschedule_current(cpu, RescheduleAction::Yield));
    }

    /// A thread's syscalls reach their kill gate through its CPU's slot, so
    /// the shim adopts the gate its admission installed at the first dispatch
    /// and publishes it for exactly the run: a gate left published after the
    /// switch-back would hand the next thread on the CPU another's.
    #[test]
    fn a_dispatch_adopts_the_installed_gate_and_publishes_it_for_the_run() {
        let rec = recorder!();
        let cpu = crate::test_boot::claim_cpu();
        rec.observed_cpu.store(cpu, Ordering::SeqCst);
        let arch = Arc::new(crate::test_arch::TestArch::with_cpus(cpu + 1));
        let scheduler = crate::sched::Scheduler::new(
            tairix_kernel_sched_api::SchedulerConfig::defaults_for(cpu + 1),
            arch,
        )
        .expect("the scheduler builds");
        let id = spawn_kthread_with_stack_parked(
            &scheduler,
            RecordingCs(rec),
            BoxStack::new().expect("stack allocates"),
            cpu,
            Priority::Normal,
            |_y: &mut Yielder<RecordingCs>| BodyEnd::Exit,
        )
        .expect("admitted parked");
        crate::procsignal::install_gate(id, tairix_kernel_sec::ProcessId(id))
            .expect("a gate installs");
        let gate = crate::procsignal::gate_of(id).expect("installed");
        scheduler.unpark(id).expect("woken");

        assert!(matches!(
            scheduler.step(cpu),
            Ok(tairix_kernel_sched_api::StepOutcome::Ran(_))
        ));
        assert!(
            rec.gate_during_switch.load(Ordering::SeqCst),
            "the thread's gate is published while it runs"
        );
        assert!(
            current_gate(cpu).is_none(),
            "and retracted when it switches back"
        );
        assert!(
            Arc::strong_count(&gate) > 2,
            "the thread holds its own share"
        );
        crate::procsignal::clear_kill_gate(id);
    }

    /// A thread's in-kernel wait loops check their own gate through its CPU's
    /// publication after every wake, so the read takes no share of it — no
    /// reference count every wake would bounce — and finds nothing on a CPU
    /// running no gated thread.
    #[test]
    fn the_published_gate_is_read_without_taking_a_share() {
        let cpu = crate::test_boot::claim_cpu();
        let task = crate::test_boot::claim_task();
        crate::procsignal::clear_kill_gate(task);
        crate::procsignal::install_gate(task, tairix_kernel_sec::ProcessId(task))
            .expect("a gate installs");
        let gate = crate::procsignal::gate_of(task).expect("installed");
        assert_eq!(with_current_gate(cpu, |_| ()), None, "nothing published");

        let _published = publish_gate_for_test(cpu, Arc::clone(&gate));
        let shares = Arc::strong_count(&gate);
        let read = with_current_gate(cpu, |published| {
            (
                core::ptr::eq(published, Arc::as_ptr(&gate)),
                Arc::strong_count(&gate),
            )
        });
        assert_eq!(read, Some((true, shares)), "read in place, no share taken");
        crate::procsignal::clear_kill_gate(task);
    }

    /// A suspension runs the port's park hooks (x86_64's extended-state save)
    /// only once the thread has entered user mode. Before that — a kernel
    /// kthread always, a user one until its first entry — it has no user
    /// state to save.
    #[test]
    fn only_a_thread_that_entered_user_mode_suspends_through_the_entry_bracket() {
        let rec = recorder!();
        let cpu = crate::test_boot::claim_cpu();
        install_address_tags(&COUNTING_TAGS);
        rec.observed_cpu.store(cpu, Ordering::SeqCst);

        let mut kernel = control_with(RecordingCs(rec), BoxStack::new().expect("stack allocates"));
        rec.park_on_switch.store(true, Ordering::SeqCst);
        assert_eq!(dispatch_step(&mut kernel, cpu, TASK), Ok(TaskAction::Park));
        assert_eq!(rec.brackets.load(Ordering::SeqCst), 0, "a kernel body");

        let mut user = user_control_with(
            RecordingCs(rec),
            BoxStack::new().expect("stack allocates"),
            pre_resume_counter!(),
        );
        rec.park_on_switch.store(true, Ordering::SeqCst);
        assert_eq!(dispatch_step(&mut user, cpu, TASK), Ok(TaskAction::Park));
        assert_eq!(
            rec.brackets.load(Ordering::SeqCst),
            0,
            "a user thread before its first entry"
        );

        // SAFETY: the control block is live and nothing else reaches it.
        unsafe { yielder_of(addr_of_mut!(*user)) }.note_user_entry();
        rec.park_on_switch.store(true, Ordering::SeqCst);
        assert_eq!(dispatch_step(&mut user, cpu, TASK), Ok(TaskAction::Park));
        assert_eq!(
            rec.brackets.load(Ordering::SeqCst),
            2,
            "a trap-path suspension enters and leaves the bracket"
        );
    }

    std::thread_local! {
        static PARKS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
        static DISCARDS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
        static PARKED_FLUSHING: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    }

    /// The port tags every test installs. The slot is process-global and
    /// set-once, so whichever test installs first installs these; the park and
    /// discard counts are thread-local, so each test sees only its own steps'.
    struct CountingTags;

    impl AddressTags for CountingTags {
        fn user_tags(&self) -> u16 {
            8
        }

        fn root_register(&self, root_phys: u64, tag: u16) -> u64 {
            root_phys | u64::from(tag)
        }

        fn invalidation_reaches_every_tag(&self) -> bool {
            false
        }

        unsafe fn flush_current_tag(&self) {
            DISCARDS.with(|discards| discards.set(discards.get() + 1));
        }

        unsafe fn park(&self, flush: bool) -> bool {
            PARKS.with(|parks| parks.set(parks.get() + 1));
            PARKED_FLUSHING.with(|parked| parked.set(flush));
            true
        }
    }

    static COUNTING_TAGS: CountingTags = CountingTags;

    #[test]
    fn a_user_task_holds_its_cpu_in_its_spaces_set_from_before_its_root_loads_until_it_parks() {
        let cpu = crate::test_boot::claim_cpu();
        install_address_tags(&COUNTING_TAGS);

        let space = Arc::new(crate::procspace::ProcessSpace::for_test(
            crate::procspace::host_test_space!(),
        ));
        let joined = Arc::new(AtomicBool::new(false));
        let rec = recorder!();
        let mut user = user_control_with(
            RecordingCs(rec),
            BoxStack::new().expect("stack allocates"),
            pre_resume_counter!(),
        );
        let (seen, watched) = (Arc::clone(&joined), Arc::clone(&space));
        user.pre_resume = Some(Box::new(move |_stack_top: u64, _tag: AddressTag| {
            seen.store(!watched.tlb_context().is_idle(), Ordering::SeqCst);
        }));
        user.live = Some(Arc::clone(&space));

        let _ = dispatch_step(&mut user, cpu, TASK);
        assert!(
            joined.load(Ordering::SeqCst),
            "the CPU joined the set before the hook loaded the space's root"
        );
        assert!(
            space.tlb_context().is_idle(),
            "and left it once parked off that root"
        );
    }

    /// A root loaded under the park root's tag behind the dispatcher's back,
    /// as the init seam loads PID 1's, is discarded by the next park, so a
    /// kernel thread on the park root sees none of that space's pages.
    #[test]
    fn the_park_after_a_root_loaded_behind_the_dispatcher_discards_its_entries() {
        let cpu = crate::test_boot::claim_cpu();
        install_address_tags(&COUNTING_TAGS);
        let rec = recorder!();
        let mut user = user_control_with(
            RecordingCs(rec),
            BoxStack::new().expect("stack allocates"),
            pre_resume_counter!(),
        );
        user.live = Some(Arc::new(crate::procspace::ProcessSpace::for_test(
            crate::procspace::host_test_space!(),
        )));
        let _ = dispatch_step(&mut user, cpu, TASK);
        let _ = dispatch_step(&mut user, cpu, TASK);
        assert!(
            !PARKED_FLUSHING.with(core::cell::Cell::get),
            "a park owing nothing keeps the park root's entries"
        );
        note_untagged_load(cpu);
        let _ = dispatch_step(&mut user, cpu, TASK);
        assert!(PARKED_FLUSHING.with(core::cell::Cell::get));
    }

    /// A thread's space is loaded under the tag its CPU gave it: discarded
    /// the first time, kept on the next switch in, and discarded again once
    /// an unmap advanced the space's generation while the CPU was away.
    #[test]
    fn a_space_runs_under_its_own_tag_and_keeps_its_entries_across_switches() {
        let cpu = crate::test_boot::claim_cpu();
        install_address_tags(&COUNTING_TAGS);
        let space = Arc::new(crate::procspace::ProcessSpace::for_test(
            crate::procspace::host_test_space!(),
        ));
        let loaded = Arc::new(tairix_sync::SpinLock::new(alloc::vec::Vec::new()));
        let rec = recorder!();
        let mut user = user_control_with(
            RecordingCs(rec),
            BoxStack::new().expect("stack allocates"),
            pre_resume_counter!(),
        );
        let record = Arc::clone(&loaded);
        user.pre_resume = Some(Box::new(move |_stack_top: u64, tag: AddressTag| {
            record.lock().push(tag);
        }));
        user.live = Some(Arc::clone(&space));
        let _ = dispatch_step(&mut user, cpu, TASK);
        let _ = dispatch_step(&mut user, cpu, TASK);
        let page = space
            .with(|live| live.reserve_anonymous(1))
            .expect("a page reserves");
        space
            .with(|live| live.map_anonymous(page, 1))
            .expect("the page maps");
        space
            .with(|live| live.unmap_anonymous(page, 1, &mut tairix_kernel_mem::Unpublished))
            .expect("the page unmaps");
        let _ = dispatch_step(&mut user, cpu, TASK);
        let tag = loaded
            .lock()
            .first()
            .map(|tag| tag.tag)
            .expect("a tag was loaded");
        assert_ne!(tag, 0, "a user space never shares the park root's tag");
        assert_eq!(
            *loaded.lock(),
            [
                AddressTag { tag, flush: true },
                AddressTag { tag, flush: false },
                AddressTag { tag, flush: true },
            ]
        );
    }

    /// A user thread over a space with one page mapped, recording the tag
    /// each switch loads its root under.
    struct TaggedThread {
        cpu: CpuId,
        space: Arc<crate::procspace::ProcessSpace>,
        page: u64,
        loaded: Arc<tairix_sync::SpinLock<alloc::vec::Vec<AddressTag>>>,
        user: Box<ThreadControl<RecordingCs, BoxStack>>,
        rec: &'static Recorder,
    }

    impl TaggedThread {
        fn new(rec: &'static Recorder) -> Self {
            let cpu = crate::test_boot::claim_cpu();
            crate::test_boot::run_claim_on(cpu);
            install_address_tags(&COUNTING_TAGS);
            let space = Arc::new(crate::procspace::ProcessSpace::for_test(
                crate::procspace::host_test_space!(),
            ));
            let page = space
                .with(|live| live.reserve_anonymous(1))
                .expect("a page reserves");
            space
                .with(|live| live.map_anonymous(page, 1))
                .expect("the page maps");
            let loaded = Arc::new(tairix_sync::SpinLock::new(alloc::vec::Vec::new()));
            let mut user = user_control_with(
                RecordingCs(rec),
                BoxStack::new().expect("stack allocates"),
                pre_resume_counter!(),
            );
            let record = Arc::clone(&loaded);
            user.pre_resume = Some(Box::new(move |_stack_top: u64, tag: AddressTag| {
                record.lock().push(tag);
            }));
            user.live = Some(Arc::clone(&space));
            Self {
                cpu,
                space,
                page,
                loaded,
                user,
                rec,
            }
        }

        /// The thread's own unmap of its page.
        fn unmap(&self) -> impl FnOnce() + Send + 'static {
            let (space, page) = (Arc::clone(&self.space), self.page);
            move || {
                space
                    .with(|live| live.unmap_anonymous(page, 1, &mut tairix_kernel_mem::Unpublished))
                    .expect("the page unmaps");
            }
        }

        fn step(&mut self) {
            let _ = dispatch_step(&mut self.user, self.cpu, TASK);
        }

        /// The tag of every switch so far, all of them one tag.
        fn loads(&self) -> alloc::vec::Vec<bool> {
            let loaded = self.loaded.lock();
            let tag = loaded.first().map(|tag| tag.tag).expect("a tag was loaded");
            assert!(loaded.iter().all(|load| load.tag == tag), "{loaded:?}");
            loaded.iter().map(|load| load.flush).collect()
        }
    }

    fn discards() -> usize {
        DISCARDS.with(core::cell::Cell::get)
    }

    /// A CPU that unmaps part of the space it runs discards the entries itself,
    /// under the space's own tag, so the next switch in keeps the tag.
    #[test]
    fn a_cpu_that_unmaps_the_space_it_runs_keeps_its_tag() {
        let _ = crate::test_boot::claim_scheduler();
        let mut thread = TaggedThread::new(recorder!());
        *thread.rec.during_switch.lock() = Some(Box::new(thread.unmap()));
        let before = discards();
        thread.step();
        thread.step();
        assert_eq!(discards(), before, "no switch owed a second discard");
        assert_eq!(thread.loads(), [true, false]);
    }

    /// An unmap the CPU makes once it has entered the space's set but before
    /// the space's root is loaded discards under the tag it left: the recheck
    /// after the load discards the space's tag itself.
    #[test]
    fn an_unmap_before_the_root_is_loaded_earns_no_credit() {
        let _ = crate::test_boot::claim_scheduler();
        let mut thread = TaggedThread::new(recorder!());
        let (mut unmap, record) = (Some(thread.unmap()), Arc::clone(&thread.loaded));
        thread.user.pre_resume = Some(Box::new(move |_stack_top: u64, tag: AddressTag| {
            if let Some(unmap) = unmap.take() {
                unmap();
            }
            record.lock().push(tag);
        }));
        let before = discards();
        thread.step();
        assert_eq!(discards(), before + 1, "the recheck discarded the tag");
        thread.step();
        assert_eq!(discards(), before + 1, "and the next switch kept it");
        assert_eq!(thread.loads(), [true, false]);
    }

    #[test]
    fn user_dispatch_step_parks_the_translation_after_switch_back() {
        // The I2 SMP-safety invariant: after a *user* task's step the
        // dispatcher re-parks the CPU's translation (so a dead task's
        // page-table teardown can never free a root a CPU still walks); a
        // kernel kthread's step, which activated no user root, does not.
        install_address_tags(&COUNTING_TAGS);

        let rec = recorder!();
        let hits = pre_resume_counter!();
        let mut user = user_control_with(
            RecordingCs(rec),
            BoxStack::new().expect("stack allocates"),
            hits,
        );
        let cpu = crate::test_boot::claim_cpu();
        let before = PARKS.with(core::cell::Cell::get);
        let _ = dispatch_step(&mut user, cpu, TASK);
        assert_eq!(
            PARKS.with(core::cell::Cell::get),
            before + 1,
            "a user-task switch-back parks the CPU's translation"
        );

        let rec = recorder!();
        let mut kernel = control_with(RecordingCs(rec), BoxStack::new().expect("stack allocates"));
        let before = PARKS.with(core::cell::Cell::get);
        let _ = dispatch_step(&mut kernel, cpu, TASK);
        assert_eq!(
            PARKS.with(core::cell::Cell::get),
            before,
            "a kernel kthread's step activates no user root and parks nothing"
        );
    }

    // --- Stack guard page -----------------------

    /// A guardless [`KernelStack`] host double, to prove the default
    /// [`KernelStack::check_guard`] is vacuously `Ok`. It owns a real
    /// [`BoxStack`] region and simply declines to override the check, which
    /// is the property under test.
    struct GuardlessStack(BoxStack);

    // SAFETY: `region` delegates to a real, owned, aligned `BoxStack`.
    unsafe impl KernelStack for GuardlessStack {
        fn region(&self) -> KernelStackRegion {
            self.0.region()
        }
    }

    /// A [`KernelStack`] over a real [`BoxStack`] whose guard check can be
    /// forced to report a violation, to drive [`dispatch_step`]'s fail-closed
    /// path without an actual (host-impossible) stack overrun.
    struct GuardDouble {
        inner: BoxStack,
        violated: bool,
    }

    // SAFETY: `region` delegates to a real, owned, aligned `BoxStack`;
    // `check_guard` reports a violation on demand. The host `switch` is a
    // no-op, so nothing executes on the stack.
    unsafe impl KernelStack for GuardDouble {
        fn region(&self) -> KernelStackRegion {
            self.inner.region()
        }

        fn check_guard(&self) -> Result<(), StackGuardViolation> {
            if self.violated {
                Err(StackGuardViolation)
            } else {
                self.inner.check_guard()
            }
        }
    }

    #[test]
    fn box_stack_guard_is_poisoned_and_usable_top_sits_above_it() {
        let mut stack = BoxStack::new().expect("stack allocates");
        let base = stack.base.addr().get() as u64;

        // The guard region (low) is poison-filled and the usable region
        // (high) is zeroed; `top` is the exclusive upper bound of the usable
        // region, above the guard.
        assert!(canary_intact(&stack.bytes()[..STACK_GUARD_BYTES]));
        assert!(stack.bytes()[STACK_GUARD_BYTES..].iter().all(|&b| b == 0));
        // The allocation is `STACK_ALIGN`-aligned and a whole multiple of it,
        // so the usable top is the allocation's end exactly — no rounding,
        // and nothing for `prepare` to refuse.
        assert_eq!(stack.top(), base + BOX_STACK_BYTES as u64);
        assert!(stack.top().is_multiple_of(STACK_ALIGN as u64));
        assert_eq!(stack.usable_bytes(), KTHREAD_STACK_BYTES as u64);
        assert!(stack.check_guard().is_ok());
    }

    #[test]
    fn box_stack_check_guard_detects_an_overrun_at_the_usable_base() {
        // The topmost guard byte sits immediately below the usable base — the
        // first byte a contiguous downward overrun crosses.
        let mut stack = BoxStack::new().expect("stack allocates");
        stack.bytes()[STACK_GUARD_BYTES - 1] = 0;
        assert_eq!(stack.check_guard(), Err(StackGuardViolation));
    }

    #[test]
    fn box_stack_check_guard_detects_an_overrun_at_the_canary_floor() {
        // The deepest byte the canary covers is still detected.
        let mut stack = BoxStack::new().expect("stack allocates");
        stack.bytes()[STACK_GUARD_BYTES - CANARY_BYTES] = 0;
        assert_eq!(stack.check_guard(), Err(StackGuardViolation));
    }

    #[test]
    fn default_check_guard_is_ok_for_a_guardless_stack() {
        let guardless = GuardlessStack(BoxStack::new().expect("stack allocates"));
        assert!(guardless.check_guard().is_ok());
    }

    /// An overrun that reached the guard may have run on past it, so the
    /// switch-back check reports the corruption rather than trust the task.
    #[test]
    fn dispatch_step_reports_a_guard_violation() {
        let stack = GuardDouble {
            inner: BoxStack::new().expect("stack allocates"),
            violated: true,
        };
        let mut control = control_with(RecordingCs(recorder!()), stack);

        let step = dispatch_step(&mut control, crate::test_boot::claim_cpu(), TASK);
        let suspended = control.task_ctx.stack_pointer;
        assert_eq!(
            step,
            Err(corruption_of(StackCheck::Guard, &control, suspended))
        );
    }

    #[test]
    fn dispatch_step_reports_the_action_when_the_guard_is_intact() {
        let rec = recorder!();
        let stack = GuardDouble {
            inner: BoxStack::new().expect("stack allocates"),
            violated: false,
        };
        let mut control = control_with(RecordingCs(rec), stack);

        // With the guard intact the shim reports the task's requested action
        // (the default `Yield`) and the task stays runnable.
        assert_eq!(
            dispatch_step(&mut control, crate::test_boot::claim_cpu(), TASK),
            Ok(TaskAction::Yield)
        );
        assert_eq!(control.state, RunState::Running);
    }
}
