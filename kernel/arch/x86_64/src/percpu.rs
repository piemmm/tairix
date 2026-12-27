//! Per-CPU bring-up (Stage 3a (c1)).
//!
//! This module owns the *integration* between the
//! [`crate::gdt::PerCpuGdt`] primitives (already on `main`), the
//! [`crate::interrupts::Idt`] surface introduced in (c2), and the
//! actual physical IST stack arenas every CPU needs in order to field
//! a `#DF` or `#NMI` without trampling its task stack. Every CPU
//! invokes `init` exactly once with its CPU index; `init` selects
//! the per-CPU slot in the static `PerCpu` arena, populates the IST
//! stack tops, finalises the GDT, installs it, and loads the IDT.
//!
//! A slot holds the CPU's [`CpuLocal`] block, which its GS base names
//! throughout ring 0: every entry from ring 3 `swapgs`es the user's base out
//! and every return swaps it back, so a `gs:` access in the kernel always
//! reaches the running CPU's own block. That makes `current_cpu` one load.
//!
//! # Why caller-provided storage and not a fixed `.bss` arena?
//!
//! `kernel/arch/x86_64` is deliberately `alloc`-free: the freestanding
//! QEMU test binaries link it without an allocator and `tairix-kernel`
//! is *not* on the `alloc` heap before the per-CPU IDT is installed —
//! there is no allocator yet. A fixed `static mut PER_CPU: [PerCpu;
//! MAX_CPUS]` would therefore size the per-CPU arena to a hand-picked
//! compile-time constant that a larger machine outgrows and a smaller
//! one wastes — exactly the "no fixed capacity ceiling" defect.
//!
//! Instead the per-CPU arena is a caller-owned [`PerCpuStorage`]: the
//! constructing boot path sizes `N` for the machine's-discovered
//! logical-CPU count, places it in a `static` (allocator-free bins) or a
//! leaked allocation, and publishes it through
//! [`PerCpuStorage::register`] before the first `init`. The per-CPU
//! entry points then index the registered slices, bounds-checked against
//! the published length; before registration — or for an out-of-range
//! index — they fail closed with [`InitError::CpuIndexOutOfRange`], as the
//! other ports' caller-sized secondary stacks (`tairix_arch_api::CpuSlots`)
//! and the crate's own `crate::kernel_arch::X86_64ArchStorage` do.
//!
//! # Why one IDT per CPU?
//!
//! The IDT is a CPU-local register (IDTR). Sharing one IDT across
//! cores is technically fine — every entry is read-only after install —
//! but per-CPU storage is the more defensive arrangement: an IST
//! reference inside an IDT entry indirectly addresses *this* CPU's
//! TSS (via the GDT) so each core gets its own copy by symmetry, and
//! a future commit that wants per-CPU exception statistics can mutate
//! its own copy without atomics.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};

use tairix_arch_api::fatal::REPORT_STACK_BYTES;

use crate::gdt::{self, PerCpuGdt};
use crate::interrupts::Idt;

/// Size of one IST stack in bytes: 16 KiB.
pub const IST_STACK_BYTES: usize = 16 * 1024;

// A double fault is reported from its own stack, with room for its handler.
const _: () = assert!(REPORT_STACK_BYTES <= IST_STACK_BYTES * 3 / 4);

/// IST index used for the `#DF` (Double Fault, vector 8) gate. SDM Vol
/// 3A §6.14.5 specifies that `#DF` *must* use an IST in any production
/// long-mode kernel.
pub const IST_INDEX_DF: u8 = 1;

/// IST index used for the `#NMI` (vector 2) gate.
pub const IST_INDEX_NMI: u8 = 2;

/// IST index used for the `#MC` (Machine Check, vector 18) gate.
pub const IST_INDEX_MC: u8 = 3;

/// The IST index vector `vector`'s gate must carry, or `0` for a gate
/// that runs on the interrupted stack.
///
/// `#DF` is the exception raised when the current stack cannot be used,
/// and `#NMI` and `#MC` can arrive at any instruction — among them the few
/// in which the `syscall` entry and exit run in ring 0 on the user's stack,
/// where a frame pushed in place would land in user memory. Every other
/// vector is fine on the interrupted stack.
///
/// One definition, read by both `init` (which populates the whole table)
/// and `install_vector` (which overwrites individual slots later), so an
/// overwrite cannot silently drop a gate's IST and defeat the stack swap.
#[must_use]
pub const fn ist_for_vector(vector: u8) -> u8 {
    match vector {
        2 => IST_INDEX_NMI,
        8 => IST_INDEX_DF,
        18 => IST_INDEX_MC,
        _ => 0,
    }
}

/// Errors returned by `init` or `install_vector`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitError {
    /// `cpu_index` was outside the registered [`PerCpuStorage`] (or no
    /// storage is registered yet — fail closed).
    CpuIndexOutOfRange,
    /// `init` was called more than once for this CPU index.
    AlreadyInitialised,
    /// One of the IST configurations was rejected by
    /// `PerCpuGdt::set_ist` (alignment / null / index).
    Ist(gdt::IstError),
    /// `install_vector` was called on a CPU that has not yet
    /// completed `init`. The per-CPU IDT is not safe to mutate
    /// until the latch is set, so the call is rejected fail-closed.
    NotInitialised,
    /// A kernel `RSP0` (the ring-0 stack the CPU loads on a `syscall`
    /// from ring 3) was rejected: null, not 16-byte aligned,
    /// non-canonical, or in the user half of the address space
    /// (stack-pivot / CVE-2019-1125 class).
    InvalidKernelStackPointer,
    /// A descriptor table broke a gate invariant before it was loaded, so
    /// it was never handed to the CPU.
    Idt(crate::interrupts::IdtError),
    /// This CPU's extended state could not be set up: its configuration
    /// differs from the boot CPU's, so a task could not migrate between them,
    /// or CPUID describes no layout a save fits.
    Xstate(crate::xstate::InitError),
    /// This CPU's timer calibration measured no tick of the LAPIC timer or
    /// the TSC, or differs from the one another CPU already runs on, so a
    /// deadline would fire at a different instant here.
    Calibration,
}

impl From<gdt::IstError> for InitError {
    fn from(e: gdt::IstError) -> Self {
        Self::Ist(e)
    }
}

// --- The GS block ---------------------------------------------------

/// The block a CPU's GS base names throughout ring 0.
#[repr(C, align(16))]
#[derive(Debug)]
pub struct CpuLocal {
    /// `RSP0`: the running task's kernel-stack entry point, directly below
    /// its extended-state area (`crate::xstate::rsp0_below`).
    pub kernel_rsp0: u64,
    /// The user `%rsp`, held only from the `syscall` entry's `swapgs` to its
    /// first push: a task parked mid-handler keeps its own on its frame.
    pub user_rsp_save: u64,
    /// This block's own address, so Rust reaches it through one `gs:` load.
    pub self_ptr: u64,
    /// The dense id of the CPU this block belongs to.
    pub cpu_index: u64,
    /// The area whose extended state this CPU's registers hold, or zero.
    pub xstate_owner: u64,
}

impl CpuLocal {
    /// A block belonging to no CPU yet.
    pub const ZERO: Self = Self {
        kernel_rsp0: 0,
        user_rsp_save: 0,
        self_ptr: 0,
        cpu_index: 0,
        xstate_owner: 0,
    };
}

#[cfg(all(target_arch = "x86_64", target_os = "none"))]
pub(crate) const KERNEL_RSP0_OFFSET: usize = core::mem::offset_of!(CpuLocal, kernel_rsp0);
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
pub(crate) const USER_RSP_SAVE_OFFSET: usize = core::mem::offset_of!(CpuLocal, user_rsp_save);
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
const SELF_PTR_OFFSET: usize = core::mem::offset_of!(CpuLocal, self_ptr);
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
const CPU_INDEX_OFFSET: usize = core::mem::offset_of!(CpuLocal, cpu_index);

/// The base the `gs:` prefix adds (Intel SDM Vol 4 §2.1).
pub const IA32_GS_BASE: u32 = 0xC000_0101;
/// The base `swapgs` exchanges with [`IA32_GS_BASE`]: the user's while the
/// CPU runs the kernel, the CPU's block while it runs ring 3.
pub const IA32_KERNEL_GS_BASE: u32 = 0xC000_0102;

// --- Per-CPU bundle -------------------------------------------------

/// All of the per-CPU storage `init` touches in one place.
///
/// `#[repr(C, align(16))]` ensures the IST stacks are 16-byte aligned —
/// `PerCpuGdt::set_ist` enforces that on the stack-top input but the
/// natural alignment of `[u8; 16*1024]` is only 1, so without the
/// explicit `align(16)` directive we would have to round each slot
/// pointer manually.
#[repr(C, align(16))]
pub struct PerCpu {
    /// The CPU's GS block.
    pub local: CpuLocal,
    /// Per-CPU GDT + TSS bundle.
    pub gdt: PerCpuGdt,
    /// Per-CPU IDT.
    pub idt: Idt,
    /// IST 1: `#DF` (Double Fault) stack.
    pub df_stack: [u8; IST_STACK_BYTES],
    /// IST 2: `#NMI` stack.
    pub nmi_stack: [u8; IST_STACK_BYTES],
    /// IST 3: `#MC` (Machine Check) stack.
    pub mc_stack: [u8; IST_STACK_BYTES],
}

impl PerCpu {
    /// `const`-constructible empty slot. Used to populate the static
    /// arena before `init` runs.
    #[must_use]
    pub const fn new_zeroed() -> Self {
        Self {
            local: CpuLocal::ZERO,
            gdt: PerCpuGdt::new(),
            idt: Idt::empty(),
            df_stack: [0; IST_STACK_BYTES],
            nmi_stack: [0; IST_STACK_BYTES],
            mc_stack: [0; IST_STACK_BYTES],
        }
    }

    /// Point both ring-3 entry stacks — the `syscall` one in the block and
    /// the trap one in the TSS — at `rsp0`, which must be a kernel stack top
    /// fit for either.
    ///
    /// # Errors
    ///
    /// [`InitError::InvalidKernelStackPointer`] for a null, misaligned,
    /// non-canonical or user-half `rsp0`, before either is written.
    #[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
    fn set_entry_stacks(&mut self, rsp0: u64) -> Result<(), InitError> {
        crate::syscall_entry::validate_kernel_rsp0(rsp0)?;
        self.gdt.set_privilege_stack(0, rsp0)?;
        self.local.kernel_rsp0 = rsp0;
        Ok(())
    }

    /// Linear address of the byte one-past-the-end of `df_stack` (i.e.
    /// the value the System V AMD64 ABI wants RSP to be initialised
    /// to). 16-byte aligned because the struct itself is `align(16)`.
    ///
    /// Only used by `init` (on the freestanding target) and by host
    /// unit tests; gated to keep clippy happy on cross-config builds.
    #[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
    fn df_stack_top(&self) -> u64 {
        let base = core::ptr::addr_of!(self.df_stack) as u64;
        base + IST_STACK_BYTES as u64
    }

    /// Linear address of the byte one-past-the-end of `nmi_stack`.
    #[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
    fn nmi_stack_top(&self) -> u64 {
        let base = core::ptr::addr_of!(self.nmi_stack) as u64;
        base + IST_STACK_BYTES as u64
    }

    /// Linear address of the byte one-past-the-end of `mc_stack`.
    #[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
    fn mc_stack_top(&self) -> u64 {
        let base = core::ptr::addr_of!(self.mc_stack) as u64;
        base + IST_STACK_BYTES as u64
    }
}

// --- Caller-provided per-CPU storage --------------------------------

/// Published base of the registered [`PerCpuStorage::cpus`] array
/// (`null` until a storage is registered, so every per-CPU entry point
/// fails closed before registration).
static PER_CPU_BASE: AtomicPtr<PerCpu> = AtomicPtr::new(core::ptr::null_mut());

/// Published base of the registered [`PerCpuStorage::initialised`]
/// one-shot latch array (`null` until a storage is registered). Latch
/// `i` is set the first time `init(i)` runs on any CPU.
static PER_CPU_INIT_BASE: AtomicPtr<AtomicBool> = AtomicPtr::new(core::ptr::null_mut());

/// Number of logical-CPU slots the registered storage covers (`0` until
/// a storage is registered, so an unregistered system fails closed —
/// every index is out of range).
static PER_CPU_LEN: AtomicUsize = AtomicUsize::new(0);

/// Set-once guard so a second [`PerCpuStorage::register`] is refused
/// rather than silently re-pointing the live per-CPU slices.
static PER_CPU_REGISTERED: AtomicBool = AtomicBool::new(false);

/// Failure mode of [`PerCpuStorage::register`].
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum PerCpuStorageError {
    /// Storage was already registered; the slot is set-once per boot
    /// (no silent re-pointing of the live arena).
    AlreadyRegistered,
}

/// Caller-owned, `&'static` per-CPU GDT/IDT/IST arena, sized by the
/// constructing caller for its machine (the per-CPU
/// arena is derived from the-discovered logical-CPU count, never a
/// fixed `const` ceiling baked into the arch crate).
///
/// The const parameter `N` is the number of logical CPUs the caller
/// sizes for: a single-CPU boot path uses `PerCpuStorage<1>`, and a
/// multi-core boot path sizes `N` from the ACPI MADT processor count.
/// The arch crate stays allocator-free (watch-out — no
/// `alloc` in a bare-metal arch crate, which would force a heap into the
/// freestanding QEMU bins), so the caller provides the storage as a
/// `static` (allocator-free bins) or a leaked allocation and publishes it
/// through [`PerCpuStorage::register`] before the first `init`.
#[repr(C, align(16))]
pub struct PerCpuStorage<const N: usize> {
    /// Per-CPU GDT/IDT/IST bundles, one slot per logical CPU. The
    /// `UnsafeCell` is load-bearing: `init` (and the AP-bring-up /
    /// `syscall` asm) mutate a slot through the published base while
    /// the storage is only borrowed `&'static` (shared), so the
    /// interior mutability is what makes those writes sound *and* keeps
    /// the `static` in writable memory rather than read-only `.rodata`.
    cpus: UnsafeCell<[PerCpu; N]>,
    /// One-shot `init` latches, one per slot (`false` until `init` runs).
    initialised: [AtomicBool; N],
}

// SAFETY: the `UnsafeCell<[PerCpu; N]>` is mutated only through the
// published base, and the bare-metal contract gives each CPU exclusive
// ownership of its own slot (`init` runs once per `cpu_index`, on that
// CPU); the host tests touch only the `AtomicBool` latches. No slot is
// shared mutably across threads/CPUs, so the storage is `Sync`.
unsafe impl<const N: usize> Sync for PerCpuStorage<N> {}

impl<const N: usize> PerCpuStorage<N> {
    /// A zeroed arena of `N` per-CPU bundles with every `init` latch
    /// clear. `const` so the allocator-free bins can place it in a
    /// `static`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            cpus: UnsafeCell::new([const { PerCpu::new_zeroed() }; N]),
            initialised: [const { AtomicBool::new(false) }; N],
        }
    }

    /// Publish this arena to the per-CPU entry points, then return the
    /// covered CPU count `N`. Must be called on the boot CPU, exactly
    /// once, before any `init`.
    ///
    /// # Errors
    ///
    /// [`PerCpuStorageError::AlreadyRegistered`] on the second publish
    /// (set-once per boot — never silently re-points the live arena).
    pub fn register(&'static self) -> Result<usize, PerCpuStorageError> {
        if PER_CPU_REGISTERED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(PerCpuStorageError::AlreadyRegistered);
        }
        PER_CPU_BASE.store(self.cpus.get().cast::<PerCpu>(), Ordering::Release);
        PER_CPU_INIT_BASE.store(self.initialised.as_ptr().cast_mut(), Ordering::Release);
        PER_CPU_LEN.store(N, Ordering::Release);
        Ok(N)
    }
}

impl<const N: usize> Default for PerCpuStorage<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// Number of logical-CPU slots the registered [`PerCpuStorage`] covers
/// (`0` until a storage is registered). Diagnostic observer.
#[must_use]
pub fn registered_cpu_count() -> usize {
    PER_CPU_LEN.load(Ordering::Acquire)
}

/// Raw pointer to the registered per-CPU slot for `cpu_index`, or
/// `None` if `cpu_index` is out of range or no storage is registered
/// yet (fail closed).
#[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
fn per_cpu_ptr(cpu_index: usize) -> Option<*mut PerCpu> {
    if cpu_index >= PER_CPU_LEN.load(Ordering::Acquire) {
        return None;
    }
    let base = PER_CPU_BASE.load(Ordering::Acquire);
    if base.is_null() {
        return None;
    }
    // SAFETY: a non-zero `PER_CPU_LEN` (checked above) is published in
    // the same `register` call that stores the non-null base from a
    // `&'static PerCpuStorage`'s `cpus` array of that length, and
    // `cpu_index < len`, so `base.add(cpu_index)` is in bounds.
    Some(unsafe { base.add(cpu_index) })
}

/// The `init` latch for `cpu_index`, or `None` if out of range / no
/// storage is registered (fail closed).
#[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
fn per_cpu_initialised(cpu_index: usize) -> Option<&'static AtomicBool> {
    if cpu_index >= PER_CPU_LEN.load(Ordering::Acquire) {
        return None;
    }
    let base = PER_CPU_INIT_BASE.load(Ordering::Acquire);
    if base.is_null() {
        return None;
    }
    // SAFETY: as for [`per_cpu_ptr`] — the non-null `initialised` base
    // and the matching `PER_CPU_LEN` are published together, and
    // `cpu_index < len`; the referent lives for `'static`.
    Some(unsafe { &*base.add(cpu_index) })
}

#[cfg(test)]
fn reset_per_cpu_storage_for_tests() {
    PER_CPU_REGISTERED.store(false, Ordering::Release);
    PER_CPU_LEN.store(0, Ordering::Release);
    PER_CPU_BASE.store(core::ptr::null_mut(), Ordering::Release);
    PER_CPU_INIT_BASE.store(core::ptr::null_mut(), Ordering::Release);
}

// --- Public init entry point ---------------------------------------

/// Initialise the per-CPU GDT + IDT for `cpu_index` on the currently
/// running CPU.
///
/// On a successful return,
///
/// * the per-CPU GDT for `cpu_index` is `lgdt`-installed (kernel CS /
///   DS reloaded, `ltr` issued),
/// * the per-CPU IDT is `lidt`-installed: every exception vector routes to
///   an entry that reports it (`#PF` to the resumable one), every other
///   vector to the fail-closed default thunk,
/// * `#DF` (vector 8) is routed through IST 1 backed by `df_stack`,
/// * `#NMI` (vector 2) is routed through IST 2 backed by `nmi_stack`,
/// * `#MC` (vector 18) is routed through IST 3 backed by `mc_stack`,
/// * the CPU's GS base names the slot's [`CpuLocal`] block,
/// * the CPU's extended state is set up and its configuration published or
///   matched (`crate::xstate`), ahead of its feature detection.
///
/// After return interrupts may safely be enabled on this CPU (no other
/// per-CPU state is required for the Stage-3a (c1/c2/c3) scope; LAPIC
/// timer arming is the (c5) commit's responsibility).
///
/// # Errors
///
/// * `InitError::CpuIndexOutOfRange` if `cpu_index` is outside the
///   registered [`PerCpuStorage`] (or no storage is registered).
/// * `InitError::AlreadyInitialised` if `init` already ran for this
///   index on any CPU.
/// * `InitError::Ist` if `PerCpuGdt::set_ist` rejected one of the
///   stack-top pointers (only possible if `IST_STACK_BYTES` is
///   misconfigured at compile time).
/// * `InitError::Xstate` if this CPU's extended state differs from the boot
///   CPU's, or CPUID describes no layout a save fits.
///
/// # Safety
///
/// The caller must guarantee that
///
/// * `init` runs exactly once per CPU (the per-CPU latch is the
///   diagnostic, not the guarantee — racing two CPUs on the same index
///   is undefined behaviour because both would write to the same
///   `PerCpu` slot);
/// * `init` runs *before* the CPU enables interrupts — there is no IDT
///   installed prior to the `lidt` here (the boot-time IDTR is invalid
///   per `boot.s` SAFETY-INVARIANT 6).
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
pub unsafe fn init(cpu_index: usize) -> Result<(), InitError> {
    // Fail closed before registration or for an out-of-range index: the registered storage's published
    // length is the only bound, not a baked-in `MAX_CPUS`.
    let slot_ptr = per_cpu_ptr(cpu_index).ok_or(InitError::CpuIndexOutOfRange)?;
    let latch = per_cpu_initialised(cpu_index).ok_or(InitError::CpuIndexOutOfRange)?;
    if latch
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err(InitError::AlreadyInitialised);
    }

    // SAFETY: per the function's safety contract, the caller runs us
    // exactly once for this `cpu_index`, so we hold the unique mutable
    // reference to the registered `PerCpu` slot for the duration of this
    // call. No other CPU touches this slot. `slot_ptr` came from
    // `per_cpu_ptr`, which proved it points inside the `&'static`
    // registered storage.
    let slot: &'static mut PerCpu = unsafe { &mut *slot_ptr };

    let ists = [
        (IST_INDEX_DF, slot.df_stack_top()),
        (IST_INDEX_NMI, slot.nmi_stack_top()),
        (IST_INDEX_MC, slot.mc_stack_top()),
    ];
    slot.idt = exception_table(ist_for_vector);
    let PerCpu {
        local, gdt, idt, ..
    } = slot;
    // SAFETY: the slot is this CPU's alone for the whole call and lives for
    // `'static`, and the caller's contract keeps interrupts disabled.
    unsafe {
        load(gdt, idt, &ists)?;
        install_local(local, cpu_index);
    }
    // After the tables, so a fault here is reported rather than a triple
    // fault. SAFETY: CPL 0 on the CPU being brought up, interrupts disabled.
    unsafe { crate::xstate::init_cpu() }.map_err(InitError::Xstate)?;
    // SAFETY: as above, with the root the CPU came up on loaded under PCID 0.
    unsafe { crate::paging::enable_pcids() };
    Ok(())
}

/// The table every CPU loads, the boot CPU's first one included: each
/// exception vector routed to its entry in `exceptions` (`#PF` to the
/// resumable one), every other vector to the fail-closed `default` thunk, each
/// gate on the IST `ist_for` names.
#[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
fn fatal_table(default: u64, exceptions: &[(u8, u64)], ist_for: fn(u8) -> u8) -> Idt {
    use crate::interrupts::IdtEntry;
    let selector = PerCpuGdt::selectors().kernel_cs;
    let mut idt = Idt::with_default_handler(default, selector, ist_for);
    for &(vector, handler) in exceptions {
        idt.entries[usize::from(vector)] =
            IdtEntry::interrupt_gate(handler, selector, ist_for(vector));
    }
    idt
}

/// [`fatal_table`] over this image's own entries.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
fn exception_table(ist_for: fn(u8) -> u8) -> Idt {
    fatal_table(
        crate::interrupts_default_isr_addr(),
        &crate::exceptions::exception_routes(),
        ist_for,
    )
}

/// Wire `ists` into `gdt`'s TSS, finalise it, and load it and `idt` on the
/// running CPU — the one install sequence the per-CPU and the boot tables
/// share. The table is checked against every gate invariant first, so one a
/// build or a stray write left malformed is refused rather than loaded.
///
/// # Safety
///
/// The tables must be the running CPU's alone, and its interrupts disabled.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
unsafe fn load(
    gdt: &'static mut PerCpuGdt,
    idt: &'static Idt,
    ists: &[(u8, u64)],
) -> Result<(), InitError> {
    idt.validate(PerCpuGdt::selectors().kernel_cs)
        .map_err(InitError::Idt)?;
    for &(index, top) in ists {
        gdt.set_ist(index, top)?;
    }
    gdt.finalize();
    // SAFETY: forwarded from the caller — `'static` tables this CPU owns,
    // installed with interrupts disabled.
    unsafe {
        gdt.install();
        idt.load();
    }
    Ok(())
}

/// The boot CPU's descriptor tables, from the trampoline until the kernel
/// installs its per-CPU ones through [`init`]. They live in memory the image
/// reserves beside the boot stack, which the trampoline hands to the entry.
///
/// Only `#DF` gets a stack of its own: a double fault is what an exception
/// raised on an unusable stack becomes, and nothing at boot can take an
/// `#NMI` onto a stack it cannot trust. The stack comes first so the
/// struct's own alignment is the stack top's. The boot CPU's first GS block
/// lives here too, so `gs:` names it from the entry on.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
#[repr(C, align(16))]
pub(crate) struct BootTables {
    df_stack: [u8; IST_STACK_BYTES],
    gdt: PerCpuGdt,
    idt: Idt,
    local: CpuLocal,
}

// The linker sizes the trampoline's reservation from this symbol, so the one
// definition of the tables' size is the type's own.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
core::arch::global_asm!(
    ".globl boot_tables_bytes",
    ".set boot_tables_bytes, {bytes}",
    bytes = const core::mem::size_of::<BootTables>(),
);

/// The IST index each vector's gate takes in the boot tables.
#[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
const fn boot_ist_for_vector(vector: u8) -> u8 {
    if vector == 8 {
        IST_INDEX_DF
    } else {
        0
    }
}

/// Install the boot CPU's descriptor tables in `tables`: every exception
/// routed to the fatal path, `#DF` on a stack of its own, and the GS base on
/// the boot CPU's first block.
///
/// The boot entry calls this before `kernel_main`, so no binary takes an
/// exception through the invalid IDTR `boot.s` leaves — a triple fault that
/// ends QEMU with nothing said.
///
/// # Errors
///
/// [`InitError::Ist`] if the `#DF` stack top were rejected.
///
/// # Safety
///
/// Once, on the boot CPU, before interrupts are enabled. `tables` is the
/// trampoline's reservation: aligned for a [`BootTables`], that size, and
/// used by nothing else for the rest of the boot.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
pub(crate) unsafe fn install_boot_tables(tables: *mut BootTables) -> Result<(), InitError> {
    // SAFETY: the caller hands over the reservation alone, for the life of
    // the boot; each descriptor table is written whole before any reference
    // to the tables is formed, and the stack's bytes are valid as they lie.
    let tables: &'static mut BootTables = unsafe {
        core::ptr::addr_of_mut!((*tables).gdt).write(PerCpuGdt::new());
        core::ptr::addr_of_mut!((*tables).idt).write(exception_table(boot_ist_for_vector));
        core::ptr::addr_of_mut!((*tables).local).write(CpuLocal::ZERO);
        &mut *tables
    };
    let BootTables {
        df_stack,
        gdt,
        idt,
        local,
    } = tables;
    let df_top = df_stack.as_ptr_range().end as u64;
    // SAFETY: the boot CPU's own `'static` tables and block, with interrupts
    // disabled per the caller's contract; the boot CPU is dense id 0.
    unsafe {
        load(gdt, idt, &[(IST_INDEX_DF, df_top)])?;
        install_local(local, tairix_arch_api::BOOT_CPU as usize);
    }
    Ok(())
}

/// Make `local` the calling CPU's GS block for `cpu_index`, with the user's
/// base, zero, parked in [`IA32_KERNEL_GS_BASE`] for the first return to
/// ring 3 to swap in.
///
/// # Safety
///
/// CPL 0 with interrupts disabled, on the CPU `cpu_index` names, with
/// `local` that CPU's block from now on.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
unsafe fn install_local(local: &'static mut CpuLocal, cpu_index: usize) {
    let address = core::ptr::addr_of_mut!(*local) as u64;
    *local = CpuLocal {
        self_ptr: address,
        cpu_index: cpu_index as u64,
        ..CpuLocal::ZERO
    };
    // SAFETY: both MSRs exist in long mode and take any canonical base; the
    // block's address is the kernel half's, so the base test the diverging
    // entries make reads it as the kernel's.
    unsafe {
        crate::msr::write(IA32_GS_BASE, address);
        crate::msr::write(IA32_KERNEL_GS_BASE, 0);
    }
}

/// The calling CPU's dense id: one `gs:` load, since ring 0 always runs on
/// its CPU's own block, the boot CPU's from its entry and every other's from
/// its [`init`].
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
#[must_use]
pub fn current_cpu() -> tairix_arch_api::CpuId {
    let cpu: u32;
    // SAFETY: GS names this CPU's live block, whose `cpu_index` the install
    // wrote; the id fits its low half, which is all the load reads.
    unsafe {
        core::arch::asm!(
            "mov {cpu:e}, gs:[{off}]",
            cpu = out(reg) cpu,
            off = const CPU_INDEX_OFFSET,
            options(nostack, preserves_flags, readonly),
        );
    }
    cpu
}

/// The calling CPU's GS block.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
#[must_use]
pub(crate) fn this_cpu() -> *mut CpuLocal {
    let block: u64;
    // SAFETY: as in `current_cpu`; `self_ptr` holds the block's own address.
    unsafe {
        core::arch::asm!(
            "mov {block}, gs:[{off}]",
            block = out(reg) block,
            off = const SELF_PTR_OFFSET,
            options(nostack, preserves_flags, readonly),
        );
    }
    block as *mut CpuLocal
}

/// Install a per-CPU IDT vector after `init` has finalised the CPU.
///
/// `cpu_index` selects which per-CPU IDT to mutate; `vector` is the
/// 0..=255 architecturally-fixed slot to overwrite; `handler` is the
/// linear address of the ISR entry point (typically the symbol of a
/// stub emitted by [`crate::define_isr`] or
/// [`crate::define_exception_isr`]). The IDT entry is built as a 64-bit
/// interrupt gate at DPL 0 whose IST index comes from the same
/// [`ist_for_vector`] mapping [`init`] used, so overwriting `#DF` or
/// `#NMI` keeps its dedicated stack rather than silently defeating the
/// stack swap.
///
/// The CPU re-reads the IDT base on every interrupt delivery, so
/// overwriting an entry while interrupts are disabled is safe; the
/// caller must keep interrupts disabled across this call.
///
/// # Errors
///
/// * `InitError::CpuIndexOutOfRange` if `cpu_index` is outside the
///   registered [`PerCpuStorage`] (or no storage is registered).
/// * `InitError::NotInitialised` if `init` has not run for
///   `cpu_index`. Fail-closed — a stray vector
///   install on an un-bootstrapped CPU is a kernel bug, not a
///   silent fixup.
///
/// # Safety
///
/// * Interrupts on the calling CPU must be disabled.
/// * `handler` must be the address of a valid ISR (either the
///   default thunk ([`crate::interrupts::tairix_arch_x86_64_isr_default`])
///   or a stub produced by
///   [`crate::define_isr`] / [`crate::define_exception_isr`]). Pointing
///   the slot at any other address makes the CPU jump to invalid code on
///   the next delivery.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
pub unsafe fn install_vector(cpu_index: usize, vector: u8, handler: u64) -> Result<(), InitError> {
    use crate::interrupts::IdtEntry;
    let slot_ptr = per_cpu_ptr(cpu_index).ok_or(InitError::CpuIndexOutOfRange)?;
    let latch = per_cpu_initialised(cpu_index).ok_or(InitError::CpuIndexOutOfRange)?;
    if !latch.load(Ordering::Acquire) {
        return Err(InitError::NotInitialised);
    }
    // SAFETY: the latch above is `true`, so `init` has finalised this
    // slot and the only writer from here on is the CPU it belongs to.
    // The caller's safety contract requires interrupts to be disabled
    // on the calling CPU, so a delivery cannot race the write.
    // `slot_ptr` points inside the `&'static` registered storage.
    unsafe {
        let entry_ptr = core::ptr::addr_of_mut!((*slot_ptr).idt.entries[vector as usize]);
        let selector = PerCpuGdt::selectors().kernel_cs;
        core::ptr::write_volatile(
            entry_ptr,
            IdtEntry::interrupt_gate(handler, selector, ist_for_vector(vector)),
        );
    }
    Ok(())
}

/// Point the calling CPU's two ring-3 entry stacks at `rsp0`: the one
/// `syscall` pivots onto (its block's `kernel_rsp0`) and the `TSS.RSP0` an
/// exception or interrupt taken from ring 3 loads.
///
/// Only an entry from ring 3 reads either, and none can reach this CPU while
/// it runs kernel code, so the writes race nothing. `rsp0` must be the top
/// of a kernel stack mapped in every address space the CPU runs.
///
/// # Errors
///
/// * [`InitError::CpuIndexOutOfRange`] or [`InitError::NotInitialised`] if
///   [`init`] has not finalised the calling CPU's slot.
/// * [`InitError::InvalidKernelStackPointer`] for a null, misaligned,
///   non-canonical or user-half `rsp0`, before either stack is written.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
pub(crate) fn set_entry_stacks(rsp0: u64) -> Result<(), InitError> {
    // SAFETY: the block GS names is the calling CPU's, and its id is
    // written once, at install.
    let cpu_index = usize::try_from(unsafe { (*this_cpu()).cpu_index })
        .map_err(|_| InitError::CpuIndexOutOfRange)?;
    let slot_ptr = per_cpu_ptr(cpu_index).ok_or(InitError::CpuIndexOutOfRange)?;
    let latch = per_cpu_initialised(cpu_index).ok_or(InitError::CpuIndexOutOfRange)?;
    if !latch.load(Ordering::Acquire) {
        return Err(InitError::NotInitialised);
    }
    // SAFETY: `init` finalised the slot, which only its own CPU writes from
    // then on, and `slot_ptr` points inside the `'static` registered storage.
    unsafe { (*slot_ptr).set_entry_stacks(rsp0) }
}

// --- Host-test surface ---------------------------------------------

/// Tests-only mirror of the bring-up logic, with the actual `lgdt` /
/// `lidt` instructions skipped. Validates that
///
/// * `cpu_index` bound checks fire,
/// * the IST stack tops are correctly derived from the arena layout
///   (alignment + non-null + above the slot base),
/// * the per-CPU IDT is populated with the documented IST mapping,
/// * the one-shot latch fires on a second call.
#[cfg(test)]
mod tests {
    use super::*;

    /// The three vectors that can arrive with the current stack unusable or
    /// user-chosen run on stacks of their own, and every other on the
    /// interrupted one. The populator and the later overwrites share the
    /// mapping, so an overwrite cannot silently drop a stack swap.
    #[test]
    fn only_the_double_fault_nmi_and_machine_check_gates_carry_an_ist() {
        assert_eq!(ist_for_vector(8), IST_INDEX_DF);
        assert_eq!(ist_for_vector(2), IST_INDEX_NMI);
        assert_eq!(ist_for_vector(18), IST_INDEX_MC);
        for vector in (0u8..=255).filter(|vector| ![2, 8, 18].contains(vector)) {
            assert_eq!(ist_for_vector(vector), 0, "vector {vector}");
        }
    }

    #[test]
    fn the_gs_msrs_match_intel_sdm() {
        assert_eq!(IA32_GS_BASE, 0xC000_0101);
        assert_eq!(IA32_KERNEL_GS_BASE, 0xC000_0102);
    }

    /// Both ring-3 entry stacks move together, and a top fit for neither
    /// moves neither.
    #[test]
    fn the_entry_stacks_are_repointed_together_or_not_at_all() {
        let mut slot = PerCpu::new_zeroed();
        let trap_stack = |slot: &PerCpu| { slot.gdt.tss.privilege_stack }[0];
        let top = 0xFFFF_8000_0010_0000;
        assert_eq!(slot.set_entry_stacks(top), Ok(()));
        assert_eq!(slot.local.kernel_rsp0, top);
        assert_eq!(trap_stack(&slot), top);
        for refused in [0, top + 8, 0x0000_7FFF_FFF0_0000, 0x0001_0000_0000_0000] {
            assert_eq!(
                slot.set_entry_stacks(refused),
                Err(InitError::InvalidKernelStackPointer),
                "{refused:#x}"
            );
            assert_eq!(slot.local.kernel_rsp0, top, "{refused:#x}");
            assert_eq!(trap_stack(&slot), top, "{refused:#x}");
        }
    }

    /// The boot tables give only `#DF` a stack, so no boot gate may name the
    /// `#NMI` IST: a TSS slot left empty would load a null `RSP` and turn the
    /// delivery itself into a double fault.
    #[test]
    fn the_boot_tables_route_only_the_double_fault_through_an_ist() {
        assert_eq!(boot_ist_for_vector(8), IST_INDEX_DF);
        for vector in (0u8..=255).filter(|&vector| vector != 8) {
            assert_eq!(boot_ist_for_vector(vector), 0, "vector {vector}");
        }
    }
    use core::sync::atomic::Ordering;

    /// A stand-in address for the entry of `vector`, distinct per vector.
    fn entry_of(vector: u8) -> u64 {
        0xffff_8000_0010_0000 + u64::from(vector) * 0x10
    }

    const DEFAULT_THUNK: u64 = 0xffff_8000_0020_0000;

    /// Every vector a fatal table routes, over stand-in entries: the table's
    /// contents are what is under test, not the stubs' addresses.
    fn stand_in_routes() -> [(u8, u64); crate::exceptions::EXCEPTION_ROUTES] {
        crate::exceptions::routed_vectors().map(|vector| (vector, entry_of(vector)))
    }

    /// Each exception reaches its own entry, every other vector the
    /// fail-closed thunk, and each gate its mapping's stack — for the boot
    /// tables and the per-CPU ones alike — and the result passes the checks
    /// the table must pass before it is loaded.
    #[test]
    fn a_fatal_table_routes_every_vector_as_its_mapping_says() {
        let kernel_cs = PerCpuGdt::selectors().kernel_cs;
        for ist_for in [boot_ist_for_vector as fn(u8) -> u8, ist_for_vector] {
            let idt = fatal_table(DEFAULT_THUNK, &stand_in_routes(), ist_for);
            assert_eq!(idt.validate(kernel_cs), Ok(()));
            for vector in 0u8..=255 {
                let gate = idt.entries[usize::from(vector)];
                let (handler, ist) = if vector <= 31 {
                    (entry_of(vector), ist_for(vector))
                } else {
                    (DEFAULT_THUNK, 0)
                };
                assert_eq!(gate.handler(), handler, "vector {vector} handler");
                assert_eq!({ gate.ist }, ist, "vector {vector} stack");
                assert_eq!({ gate.selector }, kernel_cs, "vector {vector} selector");
            }
        }
    }

    /// Every architecturally defined exception, `#PF` included, is routed to
    /// an entry of its own exactly once.
    #[test]
    fn every_exception_vector_is_routed_once() {
        let mut vectors = crate::exceptions::routed_vectors();
        vectors.sort_unstable();
        assert!(vectors.iter().copied().eq(0u8..=31), "{vectors:?}");
    }

    #[test]
    fn a_malformed_table_is_refused_before_it_is_loaded() {
        let kernel_cs = PerCpuGdt::selectors().kernel_cs;
        let mut routes = stand_in_routes();
        routes[0].1 = 0;
        let idt = fatal_table(DEFAULT_THUNK, &routes, ist_for_vector);
        assert!(matches!(
            idt.validate(kernel_cs),
            Err(crate::interrupts::IdtError::NullHandler { .. })
        ));
    }

    #[test]
    fn per_cpu_layout_is_aligned_and_sized() {
        // The struct must be 16-byte aligned so IST stacks inherit it.
        assert_eq!(core::mem::align_of::<PerCpu>() % 16, 0);
        // The IDT alone is 16 × 256 = 4096 bytes; sanity check that
        // the bundle is at least that big.
        assert!(core::mem::size_of::<PerCpu>() >= 16 * 256 + 3 * IST_STACK_BYTES);
    }

    #[test]
    fn ist_stack_tops_are_above_slot_base_and_aligned() {
        let slot = PerCpu::new_zeroed();
        let base = core::ptr::addr_of!(slot) as u64;
        let tops = [
            slot.df_stack_top(),
            slot.nmi_stack_top(),
            slot.mc_stack_top(),
        ];
        assert!(tops[0] > base);
        assert!(tops.windows(2).all(|pair| pair[1] > pair[0]), "{tops:x?}");
        assert!(tops.iter().all(|top| top % 16 == 0), "{tops:x?}");
    }

    #[test]
    fn ist_stack_bytes_matches_documentation() {
        assert_eq!(IST_STACK_BYTES, 16 * 1024);
    }

    #[test]
    fn ist_indices_use_documented_slots() {
        assert_eq!(IST_INDEX_DF, 1);
        assert_eq!(IST_INDEX_NMI, 2);
        assert_eq!(IST_INDEX_MC, 3);
    }

    #[test]
    fn per_cpu_storage_registration_publishes_runtime_sized_slices() {
        // A caller-sized backing covers exactly its `N` slots (the
        // capacity is the-discovered CPU count, not a baked-in
        // `MAX_CPUS`); a second backing proves registration is set-once.
        // Declared first so they precede the statements that drive them.
        static STORAGE: PerCpuStorage<4> = PerCpuStorage::new();
        static STORAGE2: PerCpuStorage<2> = PerCpuStorage::new();

        reset_per_cpu_storage_for_tests();

        // Before any storage is registered every per-CPU accessor fails
        // closed (`None` / `0`) instead of dereferencing a null base.
        assert_eq!(registered_cpu_count(), 0);
        assert!(per_cpu_ptr(0).is_none());
        assert!(per_cpu_initialised(0).is_none());

        assert_eq!(STORAGE.register(), Ok(4));
        assert_eq!(registered_cpu_count(), 4);
        assert!(per_cpu_ptr(0).is_some());
        assert!(per_cpu_ptr(3).is_some());
        // An out-of-range index is rejected, not clamped.
        assert!(per_cpu_ptr(4).is_none());
        assert!(per_cpu_initialised(4).is_none());

        // The one-shot `init` latch round-trips through the published
        // slice (the bare-metal `init` flips the same slot).
        let latch = per_cpu_initialised(2).expect("registered latch");
        assert!(latch
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok());
        assert!(latch
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err());

        // Registration is set-once: a second backing is refused rather
        // than silently re-pointing the live slices.
        assert_eq!(
            STORAGE2.register(),
            Err(PerCpuStorageError::AlreadyRegistered)
        );

        reset_per_cpu_storage_for_tests();
    }
}
