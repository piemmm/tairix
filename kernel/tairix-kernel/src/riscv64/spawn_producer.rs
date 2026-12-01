//! riscv64 runtime `spawn` producer —
//! `plans/PI.md` RV-P3 / `plans/SPAWN.md` `SP3b`.
//!
//! [`RiscvProcessSpawn`] implements the architecture-neutral
//! [`tairix_kernel_core::ArchImageBuilder`] seam the boot pipeline installs
//! into the [`tairix_kernel_core::BootInfo`] hand-off
//! (`riscv64::boot::try_boot` → `BootInfo::with_spawn`). When a task that
//! holds `CAP_PROC_SPAWN` issues the `spawn` syscall, the kernel resolves
//! the requested path against the shared
//! [`crate::spawn_layout::PROGRAM_REGISTRY`], admits a parked **loading**
//! child, and returns its PID at once. On the child's own first scheduled
//! slice this producer's
//! [`build`](tairix_kernel_core::ArchImageBuilder::build) builds it a *fresh,
//! hardware-isolated* Sv39 address space and populates it through the
//! production capability-checked, audited spawn caller ([`spawn_image`],
//! gated on `CAP_PROC_SPAWN`). Unlike the PID-1
//! [`tairix_kernel_core::InitSpawn`] seam (`init_spawn_riscv64.rs`) it does
//! **not** switch the active translation regime (`satp`) or enter user mode
//! from the caller: the spawning caller keeps running under its own root, and
//! the child enters user mode from its own loading body when the scheduler
//! next steps it (a true concurrent, non-blocking spawn, not an `exec`-style
//! hand-off) — the riscv64 sibling of the `Aarch64ProcessSpawn` / x86_64
//! producers.
//!
//! The child's `rxe`, its relocation bias ([`CHILD_USER_BIAS`]), and the
//! kernel's syscall CFI tag are baked at build time (`build.rs` →
//! `tairix_itest_harness::elf2rxe`), exactly like PID 1, so there is one
//! conversion path. Spawning is *not* a privileged
//! bypass: the child receives only the authority its registered program
//! declares intersected with its user's grants;
//! this seam only authorises the *act* of spawning under `CAP_PROC_SPAWN`.
//!
//! Each spawned child's kernel stack is drawn from the window-backed tier
//! ([`tairix_kernel_core::kstack::alloc_kernel_stack`]) before this seam
//! runs. Its guard slot is unmapped in every root at once, so an overrun of
//! the child's kernel stack takes a synchronous store page fault under the
//! child's `satp` and this producer owes the child's Sv39 root nothing.

use alloc::boxed::Box;

use tairix_abi::rxe::LoadImage;
use tairix_abi::Errno;
use tairix_arch_api::AddressTag;
use tairix_arch_riscv64::paging::{self, activate_user_root, AddressSpace as ArchAddressSpace};
use tairix_arch_riscv64::userentry::USER_MODE;
use tairix_kernel_core::spawn::build_retained;
use tairix_kernel_core::{
    refuse_build, spawn_image, ArchImageBuilder, BuiltImage, ImageBuildCtx, SpawnMode,
};
use tairix_kernel_mem::{
    AddressSpace, DirectPhysMap, FrameAllocator, FrameTableSource, PhysAddr, PhysMap,
};
use tairix_kernel_syscall::SYSCALL_TABLE_HASH;
use tairix_sync::Once;

use crate::spawn_layout;
// Re-exported so out-of-crate consumers of this producer (the QEMU
// file-mapping vertical) can pin their fixture `rxe`'s relocation bias to
// the exact bias this producer maps every child at — the aarch64 port's
// `USER_IMAGE_BIAS` export, mirrored (one definition, no copied constant).
pub use crate::spawn_layout::CHILD_USER_BIAS;

/// A spawned child's four fixed guarded-window bases (`plans/PI.md`
/// 5d-0-ii (b′)/(c)), derived from the one shared offset set the retained
/// [`LiveSpace`](tairix_kernel_mem::LiveSpace)'s window allocators are configured with.
const WINDOWS: spawn_layout::WindowBases = spawn_layout::window_bases(CHILD_USER_BIAS);

/// The kernel's direct physical map: the upper-half window at
/// [`paging::PHYSMAP_VMA_BASE`] the boot path sized from the discovered
/// memory map, where physical `p` is reachable at `PHYSMAP_VMA_BASE + p`.
///
/// It is the view every kernel path that reaches a frame by pointer uses —
/// the child image write, the shared-region zero-on-free scrub, the kernel
/// slab page supply, the root-unlock DMA pool, and the page-table walk's own
/// table recovery — so there is one map, not a second that could cover
/// different RAM. Being above the user region is what lets every process
/// root carry it: its extent is bounded by Sv39's own layout rather than by
/// where the child image sits, and a root-level leaf is already a gigapage,
/// so a process pays no page tables for it.
///
/// The limit is re-derived from the live map on every call
/// ([`paging::physmap_bytes`]) rather than frozen at a build-time gigabyte
/// count a real machine outgrows. A frame outside it still fails the
/// translate and its consumer fails closed rather than fabricating a
/// pointer.
///
/// Board MMIO stays on the identity window
/// ([`KERNEL_IDENTITY_GIGAPAGES`](tairix_arch_riscv64::paging::KERNEL_IDENTITY_GIGAPAGES)) rather
/// than moving here, unlike a higher-half-linked port: this kernel is
/// identity-linked, so every root it can execute under carries that window
/// anyway.
pub struct ConfiguredPhysMap;

impl ConfiguredPhysMap {
    /// The live map as a linear window, re-read so a caller can never
    /// hold a stale extent.
    ///
    /// `None` when the live map covers nothing a pointer could address, so
    /// every consumer fails closed rather than reaching a fabricated one.
    fn window() -> Option<DirectPhysMap> {
        // SAFETY: the boot paging code installed this direct map in every
        // translation root it builds and never tears it down, so the window
        // is live for as long as the kernel runs.
        unsafe { DirectPhysMap::new(paging::PHYSMAP_VMA_BASE, paging::physmap_bytes()) }
    }
}

impl PhysMap for ConfiguredPhysMap {
    fn translate(&self, phys: PhysAddr, len: usize) -> Option<core::ptr::NonNull<u8>> {
        Self::window()?.translate(phys, len)
    }

    fn reverse(&self, virt: usize) -> Option<PhysAddr> {
        Self::window()?.reverse(virt)
    }

    fn clean_invalidate(&self, phys: PhysAddr, len: usize) {
        if let Some(window) = Self::window() {
            window.clean_invalidate(phys, len);
        }
    }

    fn sync_instruction_cache(&self, phys: PhysAddr, len: usize) {
        if let Some(window) = Self::window() {
            window.sync_instruction_cache(phys, len);
        }
    }

    fn fence_instruction_fetch(&self) -> bool {
        // Nothing to clean on this port, but every hart's fetch must be
        // fenced past the stores.
        tairix_arch_riscv64::kernel_arch::fence_instruction_fetch()
    }
}

/// The single, `'static` [`ConfiguredPhysMap`] the page-table frame source
/// borrows.
///
/// Also handed to the kernel core as the arch direct physical map: it covers
/// the same RAM the allocator draws from, so any frame the kernel must reach
/// by pointer is reachable.
pub static SPAWN_TABLE_PHYSMAP: ConfiguredPhysMap = ConfiguredPhysMap;

/// The single, `'static` allocator-backed page-table frame source every
/// spawned child's Sv39 hierarchy is built from.
///
/// Page-table frames come from the kernel's live [`FrameAllocator`] through
/// [`FrameTableSource`], so the spawn capacity **scales with discovered RAM
/// and grows on demand**: each child draws only the handful of Sv39 tables
/// it needs, and the system spawns processes until physical RAM is genuinely
/// exhausted, when its table allocation returns `None` and the
/// build fails closed with [`Errno::NoSpace`] (deterministic OOM, never a panic). The frames live exactly as long as the child: its
/// retained live space returns every table frame through
/// [`FrameTableSource`] when the task exits and the space is
/// dropped at reap (`plans/APPS.md` I2), so spawn/exit cycles hold the
/// allocator steady.
///
/// Initialised on the first `spawn` from the boot-threaded `'static`
/// allocator and reused thereafter — the source is stateless (its state
/// lives in the allocator), so one shared instance serves every CPU.
static SPAWN_FRAME_SOURCE: Once<FrameTableSource> = Once::new();

/// Borrow the `'static` allocator-backed page-table frame source,
/// initialising it from `frames` on the first call.
///
/// Fails closed with [`Errno::NotImplemented`] if the one-shot initialiser
/// was poisoned by a panicking earlier attempt — [`FrameTableSource::new`]
/// cannot panic, so this is unreachable in practice, but it is never
/// papered over.
pub(crate) fn page_table_source(
    frames: &'static FrameAllocator,
) -> Result<&'static FrameTableSource, Errno> {
    let source = SPAWN_FRAME_SOURCE
        .call_once_infallible(|| FrameTableSource::new(frames, &SPAWN_TABLE_PHYSMAP))
        .map_err(|_| Errno::NotImplemented)?;
    // The fault-time access-flag fix-up walks whichever root is active
    // with no `AddressSpace` in hand, so it needs a source that reaches
    // any table in RAM. This one does — its direct map covers the
    // discovered RAM — and publishing it here, where it is created, means
    // no consumer ordering can leave the fault path without one.
    tairix_arch_api::frames::publish_active_frames(source);
    Ok(source)
}

/// The riscv64 runtime `spawn` producer installed into the
/// [`tairix_kernel_core::BootInfo`] hand-off by `riscv64::boot::try_boot`.
pub struct RiscvProcessSpawn;

/// The single, `'static` [`RiscvProcessSpawn`] the boot path borrows.
pub static RISCV_PROCESS_SPAWN: RiscvProcessSpawn = RiscvProcessSpawn;

impl ArchImageBuilder for RiscvProcessSpawn {
    fn build(
        &self,
        rxe: &[u8],
        ctx: &dyn ImageBuildCtx,
        args: &[&[u8]],
        env: &[&[u8]],
    ) -> Result<BuiltImage, Errno> {
        // The child's Sv39 hierarchy is drawn from the kernel's live frame
        // allocator: there is no fixed page-table reserve and so no hard cap
        // on how many processes can be spawned — the capacity scales with
        // discovered RAM and grows on demand. A build with no `'static`
        // allocator wired fails closed, as does genuine RAM exhaustion below.
        let pt_frames = ctx
            .page_table_allocator()
            .ok_or_else(|| refuse_build(ctx, "page_table_allocator_unwired"))?;
        let table_frames = page_table_source(pt_frames)?;
        let dynamic = spawn_layout::dynamic_windows(&WINDOWS, super::USER_VA_TOP);

        // Parsed against the kernel's own compiled-in syscall CFI tag (a
        // mismatch fails closed), placed, and given its CPU set before the
        // child's space exists, so none of these refusals leaves anything
        // behind.
        let image = LoadImage::parse(rxe, &SYSCALL_TABLE_HASH).map_err(|_| Errno::BadMagic)?;
        let (request, stack_span, load_base) =
            spawn_layout::child_request(ctx, &image, rxe, args, env, dynamic.heap)?;
        let tlb = ctx
            .space_tlb()
            .map_err(|_| refuse_build(ctx, "space_tlb_unallocated"))?;

        // Build an Sv39 address space identity-mapping the kernel + MMIO and
        // carrying the direct physical map, and capture its root *without*
        // switching to it: the loading child runs on its own kernel stack
        // under the kernel's boot regime, so the running task is never moved
        // out from under itself. The child's own root is reactivated by its
        // `pre_resume` hook before the scheduler first resumes it as a user
        // task (`plans/SPAWN.md` SP2). An allocator exhausted of even the
        // root table fails closed.
        let arch = ArchAddressSpace::new_identity_gigapages(
            table_frames,
            paging::KERNEL_IDENTITY_GIGAPAGES,
        )
        .ok_or_else(|| refuse_build(ctx, "page_table_frames_exhausted"))?;
        let child_root_phys = arch.root_phys();

        let physmap = ConfiguredPhysMap;

        // The image and stack are *user* pages, so they draw through the
        // reserve-gated user path: a spawn cannot dip into the kernel
        // reserve, nor steal a frame a prior `mem_map`/stack reservation is
        // guaranteeing, so it fails closed under genuine memory pressure
        // rather than overcommitting. (The child's page-table frames are
        // kernel structures drawn separately from the reserve above.)
        let frames = ctx.frames();
        // Build the child's U-mode image (emits `ProcessSpawned`), then hand
        // its space to the child's threads as their process address space
        // whatever the build answered, so their `mem_map` / `mmio_map` mutate
        // exactly the mappings the snapshot describes and a refusal returns
        // the frames rather than dropping the space bare.
        let retained = build_retained(
            ctx.audit(),
            frames,
            AddressSpace::new(arch),
            |space| {
                // SAFETY: building the image is itself safe; the returned
                // `UserEntry` is only entered later, once the child is
                // dispatched and its switch-in hook has made `space` active
                // (the `spawn_image` contract).
                unsafe {
                    spawn_image(
                        &spawn_layout::SpawnAuthority,
                        SpawnMode::General,
                        ctx.audit(),
                        space,
                        &physmap,
                        &request,
                        move || frames.alloc_user(spawn_layout::SPAWN_IMAGE_CLASS).ok(),
                    )
                }
            },
            |space| {
                spawn_layout::live_space(
                    space,
                    tlb,
                    ConfiguredPhysMap,
                    pt_frames,
                    &WINDOWS,
                    &dynamic,
                )
            },
            // The child's user-address-space reactivation hook (`plans/SPAWN.md`
            // SP2): the core runs it on the dispatcher's context immediately
            // before every switch into the child, so it `sret`s into U-mode under
            // its own `satp` root. It captures only the `u64` root, so it is
            // `Send`. The kernel-stack top it is handed is unused on riscv64
            // (`sscratch` is per-task hardware state armed by `enter_user`).
            move |_stack_top: u64, _tls_base: u64, tag: AddressTag| {
                // SAFETY: paging is enabled and `child_root_phys` is the Sv39 root
                // of the child's space, which identity-maps the low kernel window
                // the running kernel executes from — exactly `activate_user_root`'s
                // contract.
                unsafe { activate_user_root(child_root_phys, tag) };
            },
            &USER_MODE,
        )?;

        Ok(BuiltImage {
            frozen: retained.frozen,
            physmap: Box::new(physmap),
            stack_span,
            load_base,
            live: retained.live,
            pre_resume: retained.pre_resume,
            entry: retained.entry,
        })
    }
}
