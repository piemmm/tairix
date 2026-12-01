//! x86_64 `syscall`/`sysret` entry path (Stage 3a (c6)).
//!
//! This module owns the per-CPU machine state required to take a
//! user-space `syscall` instruction, marshal its register-passed
//! arguments into the architecture-neutral
//! `tairix_kernel_syscall::RawArgs` layout, and return to user space
//! via `sysretq`. The architecture-neutral dispatcher (validation,
//! capability checks, audit) is owned by `kernel/syscall` and is
//! re-used verbatim — this crate never duplicates the
//! `SYSCALL_TABLE_HASH` validation surface.
//!
//! # Layout
//!
//! Three concerns are separated:
//!
//! 1. **Pure MSR-value math** ([`encode_star`], [`efer_with_sce`],
//!    [`fmask_value`], [`pack_raw_args`]). Host-testable, no
//!    architectural side effects.
//! 2. **Per-CPU state** — the CPU's [`crate::percpu::CpuLocal`] block,
//!    which ring 0 runs with as its GS base and ring 3 holds in
//!    `IA32_KERNEL_GS_BASE`, so the entry's `swapgs` brings it back and two
//!    `gs:`-relative moves swap stacks.
//! 3. **Bare-metal entry path** — the naked `syscall_entry_stub` and
//!    its Rust trampoline `tairix_arch_x86_64_syscall_dispatch`,
//!    both gated to `target_os = "none"`. The trampoline forwards
//!    the syscall to a binary-installed callback (mirroring the
//!    [`crate::preempt`] timer-callback design); the (c7) binary
//!    glue is the only writer of that callback and wires it to a
//!    real `tairix_kernel_syscall::Dispatcher`.
//!
//! # MSR programming
//!
//! `init_local_syscalls` writes four MSRs (Intel SDM Vol 3A §5.8.8,
//! §2.7); the GS bases are [`crate::percpu`]'s:
//!
//! | MSR | Address | Purpose |
//! | --- | --- | --- |
//! | [`IA32_EFER`] | `0xC000_0080` | Sets [`EFER_SCE`] (bit 0) to enable the `syscall`/`sysret` instructions. |
//! | [`IA32_STAR`] | `0xC000_0081` | Encodes the kernel CS/SS pair (entry) and the user CS/SS triplet (sysret). |
//! | [`IA32_LSTAR`] | `0xC000_0082` | Linear address of the syscall entry stub. |
//! | [`IA32_FMASK`] | `0xC000_0084` | Bits to clear in `RFLAGS` on entry (`IF`/`TF`/`DF`/`AC`/`NT`/`RF`/`VM`/`IOPL`). |
//!
//! `STAR[47:32]` is loaded into `CS` on entry (and `STAR[47:32] + 8`
//! into `SS`). On 64-bit `sysret`, `STAR[63:48] + 16` is loaded into
//! `CS` and `STAR[63:48] + 8` into `SS` — so the user-CS field passed
//! to [`encode_star`] is the *base*, i.e. the compat-mode user CS
//! selector that sits 16 bytes below the 64-bit user CS in the GDT.
//! Callers that only have a "64-bit user CS" should subtract 16
//! before calling.
//!
//! # `RFLAGS` mask
//!
//! [`fmask_value`] clears `IF`, `TF`, `DF`, `AC`, `NT`, `RF`,
//! `VM`, and `IOPL`. The motivations are:
//!
//! * `IF` — entry must be interrupt-free until the kernel has swapped to
//!   its GS base and pivoted onto the kernel stack. The entry stub then
//!   issues a single `sti` in that well-defined kernel context so the
//!   *syscall body* runs with device interrupts deliverable (a long,
//!   non-blocking syscall must not monopolise the CPU with interrupts
//!   masked), and `cli`s again before restoring the user frame. The kernel
//!   stays non-preemptible: an interrupt taken at CPL=0 during the body
//!   only latches a reschedule (honoured at return-to-user), it never
//!   switches away mid-syscall.
//! * `TF` — drop a stray single-step before kernel code runs.
//! * `DF` — System V AMD64 ABI requires `DF=0` at function entry.
//! * `AC` — defence against SMAP bypass / explicit alignment quirks.
//! * `IOPL` — a user task must never carry I/O privilege into ring 0;
//!   clearing `IOPL` on entry means kernel code always runs at
//!   `IOPL=0` regardless of the caller's `RFLAGS` (`SYSCALL` clears every
//!   `RFLAGS` bit set in `IA32_FMASK`, Intel SDM Vol. 3A §6.8.8;
//!   `tests/SECURITY.md` §5, CWE-696).
//! * `NT`, `RF`, `VM` — task-switching and virtual-8086 holdovers
//!   that have no meaning in long mode and must not affect kernel
//!   state.
//!
//! # Why a callback?
//!
//! `kernel/arch/x86_64` is dep-light by design (one production dep,
//! `tairix-abi`, see `Cargo.toml`). Pulling in `kernel/syscall` here
//! would invert the layering — the dispatcher already depends on
//! `kernel/sec`, `kernel/sched`, `lib/log`, and `lib/crypto`. The
//! trampoline instead forwards to the callback the binary publishes through
//! [`tairix_arch_api::syscall`]; argument validation, capability checks and
//! audit emission all stay in `kernel/syscall`.

use tairix_abi::SYSCALL_MAX_ARGS;

// --- MSR addresses (Intel SDM Vol 3A §2.7, §5.8.8) ------------------

/// Extended Feature Enable Register.
pub const IA32_EFER: u32 = 0xC000_0080;
/// Syscall target selector pair (kernel/user CS encoding).
pub const IA32_STAR: u32 = 0xC000_0081;
/// Long-mode syscall entry RIP.
pub const IA32_LSTAR: u32 = 0xC000_0082;
/// RFLAGS bits cleared on syscall entry.
pub const IA32_FMASK: u32 = 0xC000_0084;

// --- Bit constants --------------------------------------------------

/// `IA32_EFER.SCE` (System Call Enable) — bit 0.
///
/// Setting this enables `syscall`/`sysret`. Cleared on cold reset
/// (Intel SDM Vol 3A §2.2.1 Table 2-2).
pub const EFER_SCE: u64 = 1 << 0;

/// `IA32_EFER.LME` (Long Mode Enable) — bit 8, which each boot entry sets.
pub const EFER_LME: u64 = 1 << 8;

/// `IA32_EFER.NXE` (No-Execute Enable) — bit 11, which each boot entry sets
/// only where the CPU offers execute-disable; elsewhere it is reserved.
pub const EFER_NXE: u64 = 1 << 11;

/// `RFLAGS` mask written to `IA32_FMASK`.
///
/// Bits cleared on syscall entry: `TF` (bit 8, `0x100`), `IF`
/// (bit 9, `0x200`), `DF` (bit 10, `0x400`), `IOPL` (bits 12..13,
/// `0x3000`), `NT` (bit 14, `0x4000`), `RF` (bit 16, `0x1_0000`),
/// `VM` (bit 17, `0x2_0000`), `AC` (bit 18, `0x4_0000`). See
/// module-level docs for the rationale. The numeric value
/// `0x7_7700` is the bitwise OR of those flags.
pub const RFLAGS_MASK: u64 = 0x7_7700;

// --- MSR-value math (pure, host-testable) ---------------------------

/// Encode the `IA32_STAR` MSR value.
///
/// * `kernel_cs` populates bits 47..32 — the CPU loads `CS = kernel_cs`
///   and `SS = kernel_cs + 8` on syscall entry.
/// * `sysret_user_base` populates bits 63..48 — the CPU loads
///   `CS = sysret_user_base + 16` (long mode) and
///   `SS = sysret_user_base + 8` on `sysretq`. Callers that have a
///   "64-bit user CS" selector must pass `user_cs - 16`.
///
/// Bits 31..0 are reserved and written as zero; they hold the
/// 32-bit-mode `sysenter` CS, which the long-mode syscall path does
/// not use.
#[must_use]
pub const fn encode_star(kernel_cs: u16, sysret_user_base: u16) -> u64 {
    ((sysret_user_base as u64) << 48) | ((kernel_cs as u64) << 32)
}

/// Return `prev | EFER_SCE` — i.e. the value to write to `IA32_EFER`
/// after reading its current value, in order to enable `syscall`.
///
/// Preserves every other bit (`LME`, `LMA`, `NXE`, …) so callers
/// must not clobber other features the firmware/UEFI loader set up.
#[must_use]
pub const fn efer_with_sce(prev: u64) -> u64 {
    prev | EFER_SCE
}

/// Return the `IA32_FMASK` value as a `u64`. Constant by design but
/// exposed as a function so host tests can cross-check the bit set
/// against the documentation above.
#[must_use]
pub const fn fmask_value() -> u64 {
    RFLAGS_MASK
}

/// Pack the six System V AMD64 syscall-argument registers into the
/// canonical layout expected by [`tairix_abi`]'s syscall ABI.
///
/// The x86_64 `syscall` instruction passes the user-space arguments
/// in `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9` (System V — `r10` in
/// place of `rcx`, because `rcx` is clobbered by the instruction
/// itself to hold the saved RIP). The order returned here matches
/// the ABI definition pinned in `lib/abi/src/syscalls.rs`.
#[must_use]
pub const fn pack_raw_args(
    rdi: u64,
    rsi: u64,
    rdx: u64,
    r10: u64,
    r8: u64,
    r9: u64,
) -> [u64; SYSCALL_MAX_ARGS] {
    [rdi, rsi, rdx, r10, r8, r9]
}

/// First non-canonical address above the lower (user) half of the
/// x86_64 48-bit virtual address space.
///
/// Gated to the bare-metal target or host tests, as its consumers
/// [`validate_kernel_rsp0`] and [`validate_user_buffer`] are.
#[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
const CANONICAL_LOWER_LIMIT: u64 = 0x0000_8000_0000_0000;
/// First address of the canonical higher half (kernel space); also the
/// lowest valid kernel `RSP0`.
#[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
const CANONICAL_HIGHER_BASE: u64 = 0xFFFF_8000_0000_0000;

/// The end of user space: the lower half less its last page. A `syscall`
/// ending in that page would hand `sysretq` the non-canonical address past
/// it, whose `#GP` Intel raises in ring 0 on the user's stack
/// (CVE-2012-0217).
#[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
pub const USER_VA_TOP: u64 = CANONICAL_LOWER_LIMIT - tairix_abi::PAGE_SIZE as u64;

/// `true` if `addr` is a canonical 48-bit x86_64 virtual address — bits
/// `63:47` are all equal (Intel SDM Vol 1 §3.3.7.1). The CPU `#GP`s (or,
/// for some MSR loads, faults at the consuming instruction) on a
/// non-canonical address.
#[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
const fn is_canonical(addr: u64) -> bool {
    addr < CANONICAL_LOWER_LIMIT || addr >= CANONICAL_HIGHER_BASE
}

/// Validate a kernel `RSP0` before it is installed for `syscall` entry.
///
/// On a `syscall` from ring 3 the entry stub pivots onto this stack
/// (loaded from the per-CPU TLS via `swapgs`). A hostile or buggy value
/// is a stack-pivot / privilege-boundary vector (
/// CVE-2019-1125 class): a **non-canonical** top faults inside kernel
/// entry, and a **user-range** top would run kernel entry on
/// attacker-controlled memory. The stack top must therefore be non-null,
/// 16-byte aligned (System V AMD64), canonical, and in the kernel
/// (higher) half. Anything else is rejected fail-closed.
///
/// # Errors
///
/// [`crate::percpu::InitError::InvalidKernelStackPointer`] if `rsp0` is
/// null, misaligned, non-canonical, or in the user half.
#[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
pub(crate) const fn validate_kernel_rsp0(rsp0: u64) -> Result<(), crate::percpu::InitError> {
    if rsp0 == 0 || !rsp0.is_multiple_of(16) {
        return Err(crate::percpu::InitError::InvalidKernelStackPointer);
    }
    // The kernel half is by definition canonical, but check canonicity
    // explicitly so the intent is legible and a future split of the two
    // constants cannot silently admit a non-canonical address.
    if !is_canonical(rsp0) || rsp0 < CANONICAL_HIGHER_BASE {
        return Err(crate::percpu::InitError::InvalidKernelStackPointer);
    }
    Ok(())
}

/// Why a user-supplied `(ptr, len)` buffer failed the copy-from-user
/// boundary check ([`validate_user_buffer`]).
///
/// Each variant names one fail-closed reason; the
/// caller maps it to its public `Errno` and never proceeds with the
/// access.
#[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserBufferError {
    /// The base pointer is null.
    Null,
    /// The base pointer is non-canonical — it lands in the 48-bit
    /// address hole, so the CPU would `#GP` dereferencing it.
    NonCanonical,
    /// The base pointer, or any byte of the buffer, lies in the kernel
    /// (canonical higher) half. A user buffer must live entirely in the
    /// lower half (ret2usr / `copy_from_user` class).
    KernelRange,
    /// `ptr + len` overflows the 64-bit address space (CWE-190): the
    /// length wraps the buffer back over the start.
    Overflows,
}

/// Validate a user-supplied `(ptr, len)` buffer before the kernel copies
/// to or from it (the `copy_from_user` / `copy_to_user` boundary / `tests/SECURITY.md` §5, CWE-367 / CWE-822).
///
/// A user task hands the kernel raw 64-bit register values. Before the
/// kernel may touch the buffer it must prove the whole `[ptr, ptr + len)`
/// range is a legitimate *user* address window. This rejects, fail-closed:
///
/// * a **null** base ([`UserBufferError::Null`]);
/// * a **non-canonical** base in the 48-bit hole, which would `#GP` on
///   access ([`UserBufferError::NonCanonical`]);
/// * a base — or a buffer end — in the **kernel half**, the classic
///   ret2usr / kernel-pointer-confusion vector
///   ([`UserBufferError::KernelRange`]);
/// * a length that makes `ptr + len` **wrap** the address space
///   ([`UserBufferError::Overflows`]).
///
/// `len == 0` is accepted for any in-range, canonical, non-null base: an
/// empty copy touches no memory. The exclusive end `ptr + len` may equal
/// the first non-user address (one past the last user byte) but not
/// exceed it.
///
/// This is the host-testable validator the Stage-6 `copy_from_user` fault
/// path gates on (per-access page-fault fix-up is Stage-6); landing it
/// now pins the boundary semantics as a real conformance target
/// (`tests/SECURITY.md` §5 — "land host validators now").
///
/// # Errors
///
/// A [`UserBufferError`] naming the first invariant the buffer breaks.
#[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
pub const fn validate_user_buffer(ptr: u64, len: u64) -> Result<(), UserBufferError> {
    if ptr == 0 {
        return Err(UserBufferError::Null);
    }
    if ptr >= CANONICAL_HIGHER_BASE {
        return Err(UserBufferError::KernelRange);
    }
    // Above the user half but below the kernel half is the non-canonical
    // hole; `is_canonical` already covers it, but naming the case keeps
    // the diagnostic precise.
    if !is_canonical(ptr) || ptr >= CANONICAL_LOWER_LIMIT {
        return Err(UserBufferError::NonCanonical);
    }
    let Some(end) = ptr.checked_add(len) else {
        return Err(UserBufferError::Overflows);
    };
    // The exclusive end may sit exactly on the first non-user address
    // (one past the last byte) but a buffer that reaches any further has
    // crossed out of the user half.
    if end > CANONICAL_LOWER_LIMIT {
        return Err(UserBufferError::KernelRange);
    }
    Ok(())
}

// --- Per-resume entry stack -----------------------------------------

/// Repoint the calling CPU's two ring-3 entry stacks — the one `syscall`
/// pivots onto (`gs:0`) and the trap one (`TSS.RSP0`) — at the `RSP0` below
/// `stack_top`, the kernel stack of the task about to run.
///
/// The per-resume half of the user-kthread `pre_resume` hook (`plans/PI.md`
/// §X). Both entry kinds read a per-CPU field rather than the stack they
/// interrupt, so they move together and neither can land one task on
/// another's stack; the CPU is whichever is resuming the task.
///
/// # Errors
///
/// The errors of `crate::xstate::rsp0_below` for `stack_top`, and
/// [`crate::percpu::InitError::NotInitialised`] before the CPU's
/// [`crate::percpu::init`].
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
pub fn set_kernel_rsp0(stack_top: u64) -> Result<(), crate::percpu::InitError> {
    crate::percpu::set_entry_stacks(crate::xstate::rsp0_below(stack_top)?)
}

// --- Rust trampoline (called from the naked stub) -------------------

/// The registers [`syscall_entry_stub`] saves on the task's kernel stack,
/// lowest address first: the argument array the dispatcher reads, the
/// callee-saved registers the stub zeroes for the call, and the return
/// state `sysretq` consumes.
#[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
#[repr(C)]
pub(crate) struct SyscallFrame {
    /// `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9`, as [`pack_raw_args`] orders them.
    pub(crate) args: [u64; SYSCALL_MAX_ARGS],
    pub(crate) r15: u64,
    pub(crate) r14: u64,
    pub(crate) r13: u64,
    pub(crate) r12: u64,
    /// The user's frame pointer.
    pub(crate) rbp: u64,
    pub(crate) rbx: u64,
    /// The user `RFLAGS`, which `syscall` left in `r11`.
    pub(crate) rflags: u64,
    /// The user `rip`, which `syscall` left in `rcx`.
    pub(crate) rip: u64,
    /// The user `rsp`.
    pub(crate) rsp: u64,
}

/// Rust trampoline called by the naked assembly entry stub.
///
/// The dispatch callback **must** be installed via
/// [`tairix_arch_api::syscall::set_dispatch_callback`] before
/// [`init_local_syscalls`] enables `syscall` on any CPU — this is part of
/// the safety contract of `init_local_syscalls`. If the trampoline is nevertheless reached
/// without a callback, the port reports the broken boot order and parks
/// the CPU.
///
/// # Safety
///
/// Must only be invoked from `syscall_entry_stub`, with `frame` the
/// [`SyscallFrame`] it built on this task's kernel stack, which outlives
/// the call.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
#[no_mangle]
unsafe extern "C" fn tairix_arch_x86_64_syscall_dispatch(
    number: u64,
    frame: *const SyscallFrame,
) -> u64 {
    if let Some(observe) = tairix_arch_api::userentry::user_entry_observer() {
        // SAFETY: the caller's contract makes `frame` this call's live frame.
        let (user_pc, user_frame_ptr) = unsafe { ((*frame).rip, (*frame).rbp) };
        observe(crate::percpu::current_cpu(), user_pc, user_frame_ptr, true);
    }
    let Some(cb) = tairix_arch_api::syscall::dispatch_callback() else {
        // SAFETY-INVARIANT: the dispatcher is installed before any task can
        // reach ring 3 to issue a syscall.
        crate::panic::refuse("a syscall arrived before the kernel installed its dispatcher");
    };
    // SAFETY: as above; the argument array is the frame's first field, live on
    // this kernel stack for the call.
    unsafe { cb(number, &raw const (*frame).args) }
}

// --- Naked entry stub ----------------------------------------------

/// Linear address of [`syscall_entry_stub`]. The value to write to
/// `IA32_LSTAR` on every CPU. Only meaningful on the freestanding
/// target.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
#[must_use]
pub fn syscall_entry_addr() -> u64 {
    syscall_entry_stub as *const () as usize as u64
}

/// Offset from the stub's `%rsp` above its SSE frame to the frame top: the
/// pad word, then the [`SyscallFrame`] below `RSP0`.
#[cfg(any(test, all(target_arch = "x86_64", target_os = "none")))]
pub(crate) const SYSCALL_ABOVE_FP_FRAME: usize = 8 + core::mem::size_of::<SyscallFrame>();

/// The single `IA32_LSTAR` target for every CPU in the system.
///
/// Sequence:
///
/// 1. `swapgs` — `%gs` now points at this CPU's
///    [`CpuLocal`](crate::percpu::CpuLocal) block.
/// 2. Transiently stash the user `%rsp` in the block's `user_rsp_save` and
///    load `RSP0` from its `kernel_rsp0`.
/// 3. Build the `SyscallFrame`: the user `%rsp` (read straight back out
///    of the block, so its durable save is *this task's* frame rather than a
///    per-CPU slot a concurrent task's syscall would clobber across a
///    cooperative mid-handler park, `plans/PI.md` X2), `%rcx` and `%r11`,
///    the callee-saved registers, and the argument array.
/// 4. Pass the syscall number and the frame, zero every other
///    general-purpose register so no user value is live in Rust, and save
///    the task's SSE state under the kernel `MXCSR` (`crate::fp_frame_save`).
///    One pad word keeps the frame, and the `call`, 16-byte aligned.
/// 5. Call `tairix_arch_x86_64_syscall_dispatch` with device interrupts
///    deliverable; its return value stays in `%rax`.
/// 6. With interrupts masked again, load the task's extended state if its
///    park left it pending (`crate::xstate`), then restore its SSE state.
/// 7. Pop the frame back into the registers it came from. The argument
///    registers are restored rather than dropped: the user-side trap stub
///    declares only `rax`/`rcx`/`r11` clobbered, so dispatch residue would
///    both miscompile the caller and leak kernel register contents.
/// 8. `popq %rsp`, `swapgs`, clear the microarchitectural buffers, and
///    `sysretq`, with a trap behind it for straight-line speculation.
///
/// # Safety
///
/// Only the CPU's `syscall` instruction may transfer control here.
/// Direct calls from Rust are undefined behaviour — there is no
/// return address on the stack and `%rcx`/`%r11` are interpreted as
/// the user-space saved RIP/RFLAGS, not callee-saved scratch.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
#[unsafe(naked)]
#[no_mangle]
pub unsafe extern "C" fn syscall_entry_stub() {
    core::arch::naked_asm!(
        // 1. Switch to kernel GS.
        "swapgs",
        // 2. Transiently stash user rsp, load kernel rsp.
        "movq %rsp, %gs:{user_rsp}",
        "movq %gs:{rsp0}, %rsp",
        // 3. The `SyscallFrame`, top field first.
        "pushq %gs:{user_rsp}",
        "pushq %rcx",
        "pushq %r11",
        "pushq %rbx",
        "pushq %rbp",
        "pushq %r12",
        "pushq %r13",
        "pushq %r14",
        "pushq %r15",
        "pushq %r9",
        "pushq %r8",
        "pushq %r10",
        "pushq %rdx",
        "pushq %rsi",
        "pushq %rdi",
        // 4. rdi = number, rsi = &frame; nothing else the user chose stays live.
        "movq %rsp, %rsi",
        "movq %rax, %rdi",
        crate::scrub_nonargument_gprs!(),
        "xorl %ecx, %ecx",
        "xorl %edx, %edx",
        "xorl %r8d, %r8d",
        "xorl %r9d, %r9d",
        "subq $8, %rsp",
        crate::fp_frame_save!(),
        // 5. Run the syscall body with device interrupts deliverable, so a
        //    long body cannot monopolise the CPU. An interrupt taken here is
        //    taken at CPL=0 on this same kernel stack (no IST for these
        //    vectors) and never reschedules the non-preemptible kernel: the
        //    ISRs gate preemption on the saved ring-3 CS, and a tick taken in
        //    ring 0 only latches its reschedule for return-to-user
        //    (`completion_outcome`). `sysretq` restores the user's own IF
        //    from `%r11`.
        "sti",
        "call {dispatch}",
        "cli",
        // 6. The load clobbers rax and rdx, so the result rides in rsi,
        //    which step 7 restores from the frame anyway.
        "cmpb $0, {frame_top}(%rsp)",
        "je 2f",
        "movq %rax, %rsi",
        "leaq {frame_top}(%rsp), %rdi",
        "call tairix_arch_x86_64_xstate_load",
        "movq %rsi, %rax",
        "2:",
        crate::fp_frame_restore!(),
        "addq $8, %rsp",
        // 7. Restore what step 3 saved.
        "popq %rdi",
        "popq %rsi",
        "popq %rdx",
        "popq %r10",
        "popq %r8",
        "popq %r9",
        "popq %r15",
        "popq %r14",
        "popq %r13",
        "popq %r12",
        "popq %rbp",
        "popq %rbx",
        "popq %r11",
        "popq %rcx",
        // 8. Back to user space.
        "popq %rsp",
        "swapgs",
        "verw {verw_sel}(%rip)",
        "sysretq",
        "int3",
        dispatch = sym tairix_arch_x86_64_syscall_dispatch,
        user_rsp = const crate::percpu::USER_RSP_SAVE_OFFSET,
        rsp0 = const crate::percpu::KERNEL_RSP0_OFFSET,
        fp_frame = const crate::fpu::FP_FRAME_BYTES,
        fp_mxcsr = const crate::fpu::FP_FRAME_MXCSR,
        kernel_mxcsr = sym crate::fpu::KERNEL_MXCSR,
        verw_sel = sym crate::sidechannel::VERW_SELECTOR,
        frame_top = const crate::fpu::FP_FRAME_BYTES + SYSCALL_ABOVE_FP_FRAME,
        options(att_syntax),
    )
}

// --- Init ----------------------------------------------------------

/// Initialise `syscall`/`sysret` on the calling CPU, with both of its
/// ring-3 entry stacks — the `syscall` one in its GS block and `TSS.RSP0`
/// for traps and interrupts — at the `RSP0` below `stack_top`.
///
/// Programs `IA32_EFER.SCE`, `IA32_STAR`, `IA32_LSTAR` and `IA32_FMASK`
/// from the [`encode_star`] / [`fmask_value`] / [`syscall_entry_addr`]
/// outputs.
///
/// # Errors
///
/// The errors of [`set_kernel_rsp0`].
///
/// # Safety
///
/// * `kernel_cs` and `sysret_user_base` must be valid GDT selectors
///   (see [`encode_star`]).
/// * `stack_top` must be one past the top of a kernel stack reserved for
///   entries on this CPU and mapped in every address space it runs.
/// * Must run with interrupts disabled and *before* this CPU
///   transitions to user space.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
pub unsafe fn init_local_syscalls(
    kernel_cs: u16,
    sysret_user_base: u16,
    stack_top: u64,
) -> Result<(), crate::percpu::InitError> {
    set_kernel_rsp0(stack_top)?;
    // SAFETY: each `wrmsr` writes a fixed, host-tested constant or a
    // caller-checked value. The MSRs touched (EFER/STAR/LSTAR/FMASK) are
    // documented in Intel SDM Vol 3A §2.7, §5.8.8 and have no cross-CPU side
    // effects. Reading and ORing EFER preserves bits (LME/LMA/NXE/…) the
    // firmware set up.
    unsafe {
        let efer = rdmsr(IA32_EFER);
        wrmsr(IA32_EFER, efer_with_sce(efer));
        wrmsr(IA32_STAR, encode_star(kernel_cs, sysret_user_base));
        wrmsr(IA32_LSTAR, syscall_entry_addr());
        wrmsr(IA32_FMASK, fmask_value());
    }

    Ok(())
}

// --- MSR primitives ------------------------------------------------

#[cfg(all(target_arch = "x86_64", target_os = "none"))]
use crate::msr::{read as rdmsr, write as wrmsr};

// --- Tests ---------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msr_addresses_match_intel_sdm() {
        // Intel SDM Vol 4 Table 2-2 ("IA-32 Architectural MSRs").
        assert_eq!(IA32_EFER, 0xC000_0080);
        assert_eq!(IA32_STAR, 0xC000_0081);
        assert_eq!(IA32_LSTAR, 0xC000_0082);
        assert_eq!(IA32_FMASK, 0xC000_0084);
    }

    #[test]
    fn encode_star_packs_kernel_and_user_selectors() {
        // Kernel CS = 0x08, user base = 0x18 (so user 64-bit CS is at
        // selector 0x28 per the sysret +16 quirk). The encoded value
        // must place 0x18 in bits 63..48 and 0x08 in bits 47..32.
        let v = encode_star(0x0008, 0x0018);
        assert_eq!((v >> 48) & 0xFFFF, 0x0018);
        assert_eq!((v >> 32) & 0xFFFF, 0x0008);
        // Bits 31..0 are reserved-zero.
        assert_eq!(v & 0xFFFF_FFFF, 0);
    }

    #[test]
    fn encode_star_preserves_high_bits() {
        // The full 16-bit selector encoding (incl. RPL, TI) must
        // round-trip — no field truncation to 13 bits.
        let v = encode_star(0xABCD, 0x1234);
        assert_eq!((v >> 48) & 0xFFFF, 0x1234);
        assert_eq!((v >> 32) & 0xFFFF, 0xABCD);
    }

    #[test]
    fn efer_with_sce_sets_bit_zero_and_preserves_rest() {
        // LME=bit 8, LMA=bit 10, NXE=bit 11 — a typical firmware
        // EFER value after UEFI hand-off.
        let prev = (1 << 8) | (1 << 10) | (1 << 11);
        let next = efer_with_sce(prev);
        assert_eq!(next & 1, 1, "SCE bit must be set");
        assert_eq!(next & !1, prev, "other bits must be unchanged");
    }

    #[test]
    fn fmask_clears_documented_rflags_bits() {
        let m = fmask_value();
        // IF, TF, DF, AC, NT, RF, VM, IOPL.
        assert_eq!(m & 0x0000_0200, 0x0000_0200, "IF");
        assert_eq!(m & 0x0000_0100, 0x0000_0100, "TF");
        assert_eq!(m & 0x0000_0400, 0x0000_0400, "DF");
        assert_eq!(m & 0x0004_0000, 0x0004_0000, "AC");
        assert_eq!(m & 0x0000_4000, 0x0000_4000, "NT");
        assert_eq!(m & 0x0001_0000, 0x0001_0000, "RF");
        assert_eq!(m & 0x0002_0000, 0x0002_0000, "VM");
        assert_eq!(m & 0x0000_3000, 0x0000_3000, "IOPL");
        // No other bits should be set — anything else would be an
        // undocumented effect the kernel must justify.
        let documented = 0x0000_0200
            | 0x0000_0100
            | 0x0000_0400
            | 0x0004_0000
            | 0x0000_4000
            | 0x0001_0000
            | 0x0002_0000
            | 0x0000_3000;
        assert_eq!(m, documented);
    }

    #[test]
    fn fmask_neutralises_an_adversarial_user_rflags() {
        // `tests/SECURITY.md` §5 (CWE-696): the CPU computes the kernel
        // entry `RFLAGS` as `user_rflags & !IA32_FMASK`. A malicious
        // user must not be able to carry `AC=1` (SMAP bypass), `DF=1`
        // (string-op direction), or a non-zero `IOPL` (ring-0 I/O
        // privilege) past the boundary.
        let malicious: u64 = 0x0004_0000 // AC
            | 0x0000_0400 // DF
            | 0x0000_3000 // IOPL = 3
            | 0x0000_0100 // TF
            | 0x0000_0002; // the always-set reserved bit 1
        let kernel_rflags = malicious & !fmask_value();
        assert_eq!(kernel_rflags & 0x0004_0000, 0, "AC must be masked off");
        assert_eq!(kernel_rflags & 0x0000_0400, 0, "DF must be masked off");
        assert_eq!(kernel_rflags & 0x0000_3000, 0, "IOPL must be masked off");
        assert_eq!(kernel_rflags & 0x0000_0100, 0, "TF must be masked off");
    }

    #[test]
    fn pack_raw_args_orders_system_v_registers() {
        let a = pack_raw_args(0x11, 0x22, 0x33, 0x44, 0x55, 0x66);
        assert_eq!(a, [0x11, 0x22, 0x33, 0x44, 0x55, 0x66]);
    }

    #[test]
    fn pack_raw_args_width_matches_abi_constant() {
        // The packed array width is the ABI-frozen constant; a
        // mismatch would be a layering bug (we would silently lose
        // arguments past the sixth).
        assert_eq!(SYSCALL_MAX_ARGS, 6);
        let a = pack_raw_args(0, 0, 0, 0, 0, 0);
        assert_eq!(a.len(), SYSCALL_MAX_ARGS);
    }

    // kernel-RSP0 stack-pivot validation (CVE-2019-1125) ----
    //
    // The repoint itself writes the CPU's GS block and TSS, but its input
    // check is the pure, host-testable `validate_kernel_rsp0`. These pin the
    // fail-closed behaviour the QEMU stack-pivot test (tests/SECURITY.md §5)
    // gates on.

    use crate::percpu::InitError;

    /// A `syscall` whose last byte is the last of user space returns to the
    /// ceiling itself, which `sysretq` must find canonical; and only the one
    /// page below the hole is given up for it.
    #[test]
    fn no_user_syscall_returns_through_sysret_to_a_non_canonical_address() {
        let page = tairix_abi::PAGE_SIZE as u64;
        assert!(is_canonical(USER_VA_TOP));
        assert!(!is_canonical(USER_VA_TOP + page));
        assert!(USER_VA_TOP.is_multiple_of(page));
    }

    #[test]
    fn validate_kernel_rsp0_accepts_a_canonical_aligned_kernel_stack() {
        // A 16-byte-aligned address in the canonical higher half.
        assert_eq!(validate_kernel_rsp0(0xFFFF_8000_0010_0000), Ok(()));
        assert_eq!(validate_kernel_rsp0(CANONICAL_HIGHER_BASE), Ok(()));
    }

    #[test]
    fn validate_kernel_rsp0_rejects_null_and_misaligned() {
        assert_eq!(
            validate_kernel_rsp0(0),
            Err(InitError::InvalidKernelStackPointer)
        );
        // Higher-half but not 16-byte aligned.
        assert_eq!(
            validate_kernel_rsp0(0xFFFF_8000_0010_0008),
            Err(InitError::InvalidKernelStackPointer)
        );
    }

    #[test]
    fn validate_kernel_rsp0_rejects_a_user_range_stack() {
        // A 16-byte-aligned, canonical *lower-half* (user) address: a
        // stack-pivot vector — kernel entry must never run on it.
        assert_eq!(
            validate_kernel_rsp0(0x0000_7FFF_FFF0_0000),
            Err(InitError::InvalidKernelStackPointer)
        );
    }

    #[test]
    fn validate_kernel_rsp0_rejects_a_non_canonical_stack() {
        // Inside the non-canonical hole (bits 63:47 not all equal),
        // 16-byte aligned. The CPU would fault loading it.
        assert_eq!(
            validate_kernel_rsp0(0x0001_0000_0000_0000),
            Err(InitError::InvalidKernelStackPointer)
        );
    }

    #[test]
    fn is_canonical_matches_the_48_bit_rule() {
        assert!(is_canonical(0));
        assert!(is_canonical(CANONICAL_LOWER_LIMIT - 1));
        assert!(!is_canonical(CANONICAL_LOWER_LIMIT));
        assert!(!is_canonical(CANONICAL_HIGHER_BASE - 1));
        assert!(is_canonical(CANONICAL_HIGHER_BASE));
        assert!(is_canonical(u64::MAX));
    }

    // copy_from_user user-buffer validation (CWE-367 / CWE-822) ----
    //
    // `validate_user_buffer` is the pure, host-testable boundary check the
    // Stage-6 `copy_from_user` fault path gates on (per-access page-fault
    // fix-up is Stage-6). These pin the fail-closed semantics.

    #[test]
    fn validate_user_buffer_accepts_an_in_range_user_window() {
        // A page-aligned buffer well inside the user (lower) half.
        assert_eq!(validate_user_buffer(0x1000, 0x4000), Ok(()));
        // A zero-length buffer at a valid base touches nothing.
        assert_eq!(validate_user_buffer(0x1000, 0), Ok(()));
        // The exclusive end may sit exactly one past the last user byte.
        assert_eq!(
            validate_user_buffer(CANONICAL_LOWER_LIMIT - 0x1000, 0x1000),
            Ok(())
        );
    }

    #[test]
    fn validate_user_buffer_rejects_a_null_base() {
        assert_eq!(validate_user_buffer(0, 0), Err(UserBufferError::Null));
        assert_eq!(validate_user_buffer(0, 0x10), Err(UserBufferError::Null));
    }

    #[test]
    fn validate_user_buffer_rejects_a_kernel_range_base() {
        // A canonical higher-half (kernel) base: the ret2usr /
        // kernel-pointer-confusion vector.
        assert_eq!(
            validate_user_buffer(CANONICAL_HIGHER_BASE, 0x10),
            Err(UserBufferError::KernelRange)
        );
        assert_eq!(
            validate_user_buffer(0xFFFF_FFFF_FFFF_FFF0, 0),
            Err(UserBufferError::KernelRange)
        );
    }

    #[test]
    fn validate_user_buffer_rejects_a_non_canonical_base() {
        // Inside the 48-bit hole (≥ user limit but < kernel base).
        assert_eq!(
            validate_user_buffer(CANONICAL_LOWER_LIMIT, 0x10),
            Err(UserBufferError::NonCanonical)
        );
        assert_eq!(
            validate_user_buffer(CANONICAL_HIGHER_BASE - 1, 0),
            Err(UserBufferError::NonCanonical)
        );
    }

    #[test]
    fn validate_user_buffer_rejects_a_buffer_that_crosses_out_of_the_user_half() {
        // A valid base whose length pushes the end past the user half:
        // the buffer would straddle the non-canonical hole.
        assert_eq!(
            validate_user_buffer(CANONICAL_LOWER_LIMIT - 0x1000, 0x2000),
            Err(UserBufferError::KernelRange)
        );
    }

    #[test]
    fn validate_user_buffer_rejects_a_length_that_wraps() {
        // `ptr + len` overflows u64 (CWE-190) — the length wraps the
        // buffer back over its own start.
        assert_eq!(
            validate_user_buffer(0x1000, u64::MAX),
            Err(UserBufferError::Overflows)
        );
    }
}
