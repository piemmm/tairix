//! The user-execution context a process shares with every thread of its
//! thread group (`plans/THREADS.md` decision 4): its one live, mutable
//! address space, and the port's register program for resuming a thread in
//! it.
//!
//! A process's address space is process-scoped state, but the tasks that
//! mutate it are threads. [`ProcessSpace`] is therefore refcounted and
//! internally locked: each thread's kthread control block holds an
//! [`Arc`] clone, and the per-CPU publication the syscall
//! producers reach through [`crate::kthread::with_current_live_space`] takes
//! the lock for the duration of one operation. Ownership no longer rests
//! with a single task, so a second thread of the same process is a matter of
//! cloning the handle rather than of finding a new owner.
//!
//! The handle also carries the process's [`ProcessResume`] hook and its
//! port's [`EnterUser`] handle, because those are the other two things
//! process-wide that creating a thread needs. Keeping all three together is
//! what makes `thread_create` arch-neutral: it reaches the caller's own
//! handle ([`crate::kthread::current_process_space`]) and builds the new
//! thread's switch-in hook and entry from it, with no new per-arch producer
//! (decision 9).
//!
//! # Why a spin lock
//!
//! The demand-paging fault resolver mutates the space with interrupts
//! masked and cannot park, so the lock must be a spin lock rather than a
//! [`SleepLock`](crate::SleepLock). The discipline that makes that safe is
//! **never park while holding it**: every [`LiveUserSpace`] method is
//! park-free (frame allocation, a page-table write, a TLB flush), and file
//! content is read into a kernel buffer *before* the mapping call, so the
//! critical section stays bounded and short.
//!
//! The space is never touched from an interrupt handler, so a plain
//! [`SpinLock`] is correct — an `IrqSafeSpinLock` would mask interrupts for
//! page-table work no ISR can contend on.
//!
//! # Lock order
//!
//! `ProcessSpace` is acquired **before** the address-space registry
//! ([`crate::AddressSpaceRegistry`]), never after: the snapshot publication
//! reads each freshly mapped page's translation out of the live space while
//! it holds the registry write guard. No path takes the registry first and
//! the live space second.

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};

use tairix_arch_api::{AddressTag, CrossCpuTlbShootdown, EnterUser, UserEntry};
use tairix_kernel_mem::{AllocError, LiveUserSpace, SpaceTlb, TlbContext};
use tairix_sync::SpinLock;

use crate::spawn::{thread_pre_resume, ProcessResume, UserThreadEntry};

/// A process's live, mutable user address space.
///
/// Constructed by the spawn path from the same architecture address space
/// the registry snapshot was frozen from, so the snapshot and the live
/// space describe one set of mappings. Dropped when the last thread of the
/// process releases its handle, which returns the space's frames — image,
/// stack, anonymous, device and page-table alike — to the allocator.
pub struct ProcessSpace {
    space: SpinLock<Box<dyn LiveUserSpace + Send>>,
    /// The space's standing with the TLBs, kept outside the lock: the
    /// dispatcher records every switch in and out, and never takes it.
    context: Arc<TlbContext>,
    /// The port's switch-in hook for this process, shared by every thread.
    resume: ProcessResume,
    /// The port's "enter user mode" handle, so a thread created later is
    /// entered through the same transition the first one was.
    port: &'static dyn EnterUser,
    /// The id of the one space this one's memory may be installed into as
    /// code, or zero, which no space's id is, before the first install.
    code_target: AtomicU64,
}

#[cfg(test)]
impl ProcessSpace {
    /// A host-test context over `space`: an inert switch-in hook and a port
    /// double whose transition is never executed, so a test whose subject is
    /// the address-space half spells neither.
    pub(crate) fn for_test(space: Box<dyn LiveUserSpace + Send>) -> Self {
        Self::new(
            space,
            crate::test_arch::inert_process_resume(),
            &crate::test_arch::NEVER_ENTER_USER,
        )
    }
}

impl ProcessSpace {
    /// Wrap `space`, the process's switch-in hook, and its port's enter-user
    /// handle as the process's shared user-execution context.
    #[must_use]
    pub fn new(
        space: Box<dyn LiveUserSpace + Send>,
        resume: ProcessResume,
        port: &'static dyn EnterUser,
    ) -> Self {
        Self {
            context: space.tlb_context(),
            space: SpinLock::new(space),
            resume,
            port,
            code_target: AtomicU64::new(0),
        }
    }

    /// The space's standing with the TLBs.
    #[must_use]
    pub fn tlb_context(&self) -> &TlbContext {
        &self.context
    }

    /// Pair this space, a compiler's, with `target`, the one space its memory
    /// may ever be installed into as code, answering whether they are paired:
    /// newly, or already.
    ///
    /// The pair dies with this space, and a target is named by its space's
    /// id, which no other space of the boot bears, so a process that comes to
    /// hold either one's number inherits nothing.
    pub fn pair_code_target(&self, target: &Self) -> bool {
        let target = target.context.id();
        // The word is the whole of the state, so its atomicity alone decides
        // which pair a race settles on.
        match self
            .code_target
            .compare_exchange(0, target, Ordering::Relaxed, Ordering::Relaxed)
        {
            Ok(_) => true,
            Err(paired) => paired == target,
        }
    }

    /// Run `f` against the space under the lock.
    ///
    /// `f` must not park (see the module docs): it holds a spin lock the
    /// demand-paging fault path also takes with interrupts masked.
    pub fn with<R>(&self, f: impl FnOnce(&mut dyn LiveUserSpace) -> R) -> R {
        let mut guard = self.space.lock();
        f(&mut **guard)
    }

    /// Whether some thread holds the space's lock now.
    #[cfg(test)]
    pub(crate) fn is_held(&self) -> bool {
        self.space.is_locked()
    }

    /// The per-thread switch-in hook for a thread of this process whose
    /// thread pointer is `tls_base`.
    pub fn thread_pre_resume(&self, tls_base: u64) -> impl FnMut(u64, AddressTag) + Send + 'static {
        thread_pre_resume(&self.resume, tls_base)
    }

    /// The entry a thread of this process is dropped into user mode with.
    #[must_use]
    pub fn thread_entry(&self, regs: UserEntry) -> UserThreadEntry {
        UserThreadEntry {
            port: self.port,
            regs,
        }
    }
}

/// The reach a new user address space discards its cleared translations
/// through: `remote`, over a set sized to every CPU discovery found, crediting
/// the CPU that made an invalidation with the entries it discarded itself.
///
/// # Errors
///
/// [`AllocError::OutOfMemory`] when the set cannot be allocated.
pub fn new_space_tlb(
    remote: Option<&'static (dyn CrossCpuTlbShootdown + Sync)>,
) -> Result<SpaceTlb, AllocError> {
    Ok(
        SpaceTlb::new(TlbContext::new(crate::cpu_state::states().len())?, remote)
            .crediting(crate::kthread::credit_own_flush),
    )
}

/// The first address past a host test space's user address space.
#[cfg(test)]
pub(crate) const HOST_USER_VA_TOP: u64 = 1 << 39;

#[cfg(test)]
use tairix_kernel_mem::{FrameAllocator, PhysAddr, SimPhysMap, PAGE_SIZE};

/// The simulated RAM host test spaces share, and the frame pool over it.
#[cfg(test)]
pub(crate) struct TestRam {
    frames: tairix_sync::OnceCell<FrameAllocator>,
    sim: tairix_sync::OnceCell<SimPhysMap>,
}

#[cfg(test)]
impl TestRam {
    const START: PhysAddr = PhysAddr::new((PAGE_SIZE * 16) as u64);
    const BYTES: usize = 256 * PAGE_SIZE;

    pub(crate) const fn new() -> Self {
        Self {
            frames: tairix_sync::OnceCell::new(),
            sim: tairix_sync::OnceCell::new(),
        }
    }

    /// The pool every space over this RAM draws on.
    pub(crate) fn frames(&'static self) -> &'static FrameAllocator {
        use tairix_kernel_mem::{BootMemoryMap, MemoryRegion, RegionKind};
        self.frames
            .get_or_try_init(|| {
                let mut map = BootMemoryMap::new();
                map.push(MemoryRegion {
                    kind: RegionKind::Usable,
                    start: Self::START,
                    length: Self::BYTES as u64,
                });
                FrameAllocator::new(&map)
            })
            .expect("allocator")
    }

    fn sim(&'static self) -> &'static SimPhysMap {
        let fresh = || SimPhysMap::new(Self::START, Self::BYTES);
        self.sim
            .get_or_try_init(|| Ok::<_, core::convert::Infallible>(fresh()))
            .expect("infallible")
    }
}

/// A host [`LiveSpace`](tairix_kernel_mem::LiveSpace) over simulated RAM — the
/// production space over the host page-table and physical-map doubles, so a
/// test exercises the real thing rather than a bespoke stub.
///
/// Takes the caller's own RAM, which the `host_test_space!` macro
/// declares, and the reach its unmaps shoot other CPUs down through. Use that
/// macro rather than calling this directly.
#[cfg(test)]
pub(crate) fn host_test_space_over(
    ram: &'static TestRam,
    remote: Option<&'static (dyn CrossCpuTlbShootdown + Sync)>,
) -> Box<dyn LiveUserSpace + Send> {
    use tairix_kernel_mem::{AddressSpace, HostPageTable, LiveSpace, VirtAddr};

    let live = LiveSpace::new(
        AddressSpace::new(HostPageTable::new()),
        new_space_tlb(remote).expect("the set allocates"),
        ram.sim(),
        ram.frames(),
        VirtAddr::new(0x4000_0000),
        8,
        VirtAddr::new(0x5000_0000),
        8,
        VirtAddr::new(0x6000_0000),
        8,
        VirtAddr::new(0x7000_0000),
        8,
        VirtAddr::new(0x8000_0000),
        8,
        VirtAddr::new(0x9000_0000),
        8,
        VirtAddr::new(crate::procspace::HOST_USER_VA_TOP),
    )
    .expect("windows are valid");
    Box::new(live)
}

/// A host process space over this call site's **own** RAM.
///
/// `LiveSpace` borrows its allocator for `'static`. A leaked box would supply
/// that, but the interpreter cannot tell a deliberately leaked fixture from a
/// real leak, so the RAM is a `static` — one per expansion, so no two
/// concurrently-running tests share a frame budget.
#[cfg(test)]
macro_rules! host_test_space {
    () => {
        $crate::procspace::host_test_space!(None)
    };
    ($remote:expr) => {{
        static RAM: $crate::procspace::TestRam = $crate::procspace::TestRam::new();
        $crate::procspace::host_test_space_over(&RAM, $remote)
    }};
}

#[cfg(test)]
pub(crate) use host_test_space;

#[cfg(test)]
mod tests {
    use super::*;

    use alloc::sync::Arc;

    #[test]
    fn with_hands_the_closure_one_shared_space() {
        let shared = ProcessSpace::for_test(host_test_space!());
        let first = shared
            .with(|space| space.reserve_anonymous(2))
            .expect("reservation fits the window");
        let second = shared
            .with(|space| space.reserve_anonymous(2))
            .expect("second reservation fits");
        // Distinct windows prove the second call observed the first's
        // reservation, so both reached one space rather than a copy.
        assert_ne!(first, second);
    }

    #[test]
    fn the_lock_excludes_a_second_borrow_while_one_is_live() {
        let shared = ProcessSpace::for_test(host_test_space!());
        shared.with(|_| {
            assert!(
                shared.space.try_lock().is_none(),
                "the space must not be reachable twice at once"
            );
        });
        assert!(
            shared.space.try_lock().is_some(),
            "the lock is released when the closure returns"
        );
    }

    #[test]
    fn a_compiler_is_paired_with_the_first_target_it_names_and_no_other() {
        let compiler = ProcessSpace::for_test(host_test_space!());
        let target = ProcessSpace::for_test(host_test_space!());
        let other = ProcessSpace::for_test(host_test_space!());
        assert!(compiler.pair_code_target(&target), "the first pairs");
        assert!(compiler.pair_code_target(&target), "and holds");
        assert!(!compiler.pair_code_target(&other), "a second target never");
        assert!(
            other.pair_code_target(&compiler),
            "another space pairs apart"
        );
        assert!(compiler.pair_code_target(&target));
    }

    #[test]
    fn the_handle_is_shareable_across_threads() {
        fn assert_send_sync<T: Send + Sync>() {}
        // Every thread of a process holds an `Arc<ProcessSpace>` clone, and
        // a thread may run on any CPU, so the handle must be both.
        assert_send_sync::<ProcessSpace>();
    }

    /// Two CPUs may publish the *same* handle at once — one per running
    /// thread of the process — and both must reach the one space. This is
    /// what the former unique `&mut` publication could not express.
    #[test]
    fn two_published_cpus_reach_one_space() {
        let first_cpu = crate::test_boot::claim_cpu();
        let second_cpu = crate::test_boot::claim_cpu();

        let shared = Arc::new(ProcessSpace::for_test(host_test_space!()));
        let _first = crate::kthread::publish_live_space_for_test(first_cpu, Arc::clone(&shared));
        let _second = crate::kthread::publish_live_space_for_test(second_cpu, shared);

        let from_first =
            crate::kthread::with_current_live_space(first_cpu, |space| space.reserve_anonymous(2))
                .expect("the slot is published")
                .expect("reservation fits the window");
        let from_second =
            crate::kthread::with_current_live_space(second_cpu, |space| space.reserve_anonymous(2))
                .expect("the slot is published")
                .expect("reservation fits the window");
        assert_ne!(
            from_first, from_second,
            "the second CPU observed the first CPU's reservation"
        );
    }

    /// `thread_create`'s handle comes out of the publication's **own**
    /// refcount, and taking it leaves the publication intact.
    ///
    /// The per-CPU slot holds a bare pointer so the switch path pays no
    /// refcount traffic, which makes "the pointer always addresses the inside of
    /// a live `Arc`" the invariant the reconstruction rests on: published a
    /// leaked `Box` instead and the increment writes to the neighbouring heap
    /// block below the value (`plans/OPEN-DEFECTS.md` D45). Watching the count
    /// move on the handle that was published is what pins the increment to the
    /// right allocation.
    #[test]
    fn the_published_handle_is_what_a_reconstruction_shares() {
        let cpu = crate::test_boot::claim_cpu();

        let shared = Arc::new(ProcessSpace::for_test(host_test_space!()));
        let published = crate::kthread::publish_live_space_for_test(cpu, Arc::clone(&shared));
        assert_eq!(
            Arc::strong_count(&shared),
            2,
            "the publication owns one share; the slot only borrows"
        );

        let reconstructed =
            crate::kthread::current_process_space(cpu).expect("the slot is published");
        assert!(
            Arc::ptr_eq(&shared, &reconstructed),
            "the reconstruction names the published allocation"
        );
        assert_eq!(
            Arc::strong_count(&shared),
            3,
            "the reconstruction took a share of this allocation's own count"
        );

        drop(reconstructed);
        assert_eq!(
            Arc::strong_count(&shared),
            2,
            "dropping it releases that share and leaves the publication intact"
        );

        drop(published);
        assert!(
            crate::kthread::current_process_space(cpu).is_none(),
            "a cleared slot fails closed rather than handing out a stale space"
        );
        assert_eq!(Arc::strong_count(&shared), 1);
    }
}
