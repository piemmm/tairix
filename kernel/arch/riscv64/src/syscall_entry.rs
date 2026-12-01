//! riscv64 `ecall` syscall entry path.
//!
//! Unlike x86_64 (a dedicated `syscall`/`sysret` instruction pair with
//! its own MSR-programmed entry), riscv64 raises an *Environment call*
//! synchronous exception when user code executes `ecall`. It enters the
//! same S-mode trap vector as every other trap; this module owns the
//! syscall-specific slice of that path:
//!
//! * The `scause` codes for an environment call ([`SCAUSE_ECALL_FROM_U`]
//!   / [`SCAUSE_ECALL_FROM_S`]) the trap handler matches.
//! * Marshalling the register-passed arguments (`a0`–`a5`) and the
//!   syscall number (`a7`) out of the saved [`crate::trap::TrapFrame`]
//!   into the architecture-neutral `tairix_abi` `[u64; SYSCALL_MAX_ARGS]`
//!   layout — the same layout `kernel/arch/x86_64` builds (one ABI, no duplication).
//! * Forwarding each `ecall` to the dispatch callback the boot binary
//!   publishes through [`tairix_arch_api::syscall`].
//!
//! # Calling convention
//!
//! TAIRiX follows the established RISC-V Linux register convention: the
//! syscall number is in `a7`, arguments in `a0`–`a5` (six — exactly
//! `SYSCALL_MAX_ARGS`), and the result is returned in `a0`. After the
//! dispatch the handler advances `sepc` past the 4-byte `ecall`
//! instruction so `sret` resumes at the following instruction rather
//! than re-executing the trap.
//!
//! # Host testability
//!
//! The `scause` decode, the argument packing and the forward all build and
//! are unit-tested on the host ([`TrapFrame`] is host-constructible). The
//! `sepc` advance and `sret` live in the freestanding trap handler.

use tairix_abi::SYSCALL_MAX_ARGS;
use tairix_arch_api::syscall::{dispatch_callback, SyscallDispatchFn};

use crate::trap::{TrapFrame, SCAUSE_INTERRUPT_BIT};

/// `scause` cause code for an Environment call from U-mode (privileged
/// spec table 4.2) — the user-space syscall path.
pub const SCAUSE_ECALL_FROM_U: u64 = 8;

/// `scause` cause code for an Environment call from S-mode. Not used by
/// the user syscall path; matched only so the handler can distinguish
/// it from an unexpected fault.
pub const SCAUSE_ECALL_FROM_S: u64 = 9;

/// Byte length of the `ecall` instruction. `sepc` is advanced by this
/// after dispatch so `sret` resumes past the trap.
pub const ECALL_INSTR_LEN: u64 = 4;

/// `true` iff `scause` denotes an environment call from U-mode (the
/// interrupt bit is clear and the cause code is [`SCAUSE_ECALL_FROM_U`]).
#[must_use]
pub const fn is_ecall_from_user(scause: u64) -> bool {
    (scause & SCAUSE_INTERRUPT_BIT) == 0 && scause == SCAUSE_ECALL_FROM_U
}

/// Pack the six riscv64 syscall argument registers into the canonical
/// `tairix_abi` layout. The order matches the ABI definition pinned in
/// `lib/abi/src/syscalls.rs`, identical to the x86_64 port's
/// `pack_raw_args` (one ABI).
#[must_use]
pub const fn pack_raw_args(
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
) -> [u64; SYSCALL_MAX_ARGS] {
    [a0, a1, a2, a3, a4, a5]
}

/// Dispatch the `ecall` captured in `frame` to the installed callback, its
/// answer written into `a0`: `false`, with `frame` untouched, where none is
/// installed, which the trap handler fails closed on. `sepc` is the
/// handler's to advance.
#[must_use]
pub fn dispatch_ecall(frame: &mut TrapFrame) -> bool {
    forward(dispatch_callback(), frame)
}

fn forward(callback: Option<SyscallDispatchFn>, frame: &mut TrapFrame) -> bool {
    let Some(callback) = callback else {
        return false;
    };
    let args = pack_raw_args(frame.a0, frame.a1, frame.a2, frame.a3, frame.a4, frame.a5);
    // SAFETY: `args` is this frame's local copy, live for the call.
    frame.a0 = unsafe { callback(frame.a7, &raw const args) };
    true
}

#[cfg(test)]
#[path = "syscall_entry_tests.rs"]
mod tests;
