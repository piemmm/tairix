//! Host unit tests for the riscv64 `ecall` syscall entry path.

use super::*;
use core::mem::offset_of;
use std::sync::atomic::{AtomicU64, Ordering};

#[test]
fn ecall_cause_codes_match_privileged_spec() {
    assert_eq!(SCAUSE_ECALL_FROM_U, 8);
    assert_eq!(SCAUSE_ECALL_FROM_S, 9);
    assert_eq!(ECALL_INSTR_LEN, 4);
}

#[test]
fn is_ecall_from_user_matches_only_the_u_mode_synchronous_cause() {
    assert!(is_ecall_from_user(SCAUSE_ECALL_FROM_U));
    // S-mode ecall is a different cause.
    assert!(!is_ecall_from_user(SCAUSE_ECALL_FROM_S));
    // The same code with the interrupt bit set is a (nonsensical) IRQ,
    // never a syscall.
    assert!(!is_ecall_from_user(
        SCAUSE_INTERRUPT_BIT | SCAUSE_ECALL_FROM_U
    ));
}

#[test]
fn pack_raw_args_orders_a0_through_a5() {
    let a = pack_raw_args(0x10, 0x20, 0x30, 0x40, 0x50, 0x60);
    assert_eq!(a, [0x10, 0x20, 0x30, 0x40, 0x50, 0x60]);
    assert_eq!(a.len(), SYSCALL_MAX_ARGS);
}

/// The GPR slots the vector's `SAVE_GPRS`/`RESTORE_GPRS` macros address by
/// literal offset. The CSR and `tp` slots are instead pinned against the
/// `OFF_*` `.equ`s in `trap.s` itself (`trap_layout_tests.rs`), so those have
/// one definition rather than a hand-copied second one here.
#[test]
fn trap_frame_gpr_layout_matches_trap_s_offsets() {
    assert_eq!(offset_of!(TrapFrame, ra), 0);
    assert_eq!(offset_of!(TrapFrame, t0), 8);
    assert_eq!(offset_of!(TrapFrame, t6), 56);
    assert_eq!(offset_of!(TrapFrame, a0), 64);
    assert_eq!(offset_of!(TrapFrame, a5), 104);
    assert_eq!(offset_of!(TrapFrame, a7), 120);
    // The callee-saved set (s0=fp .. s11) the vector saves for the
    // user-fault crash backtrace, appended after the caller-saved GPRs.
    assert_eq!(offset_of!(TrapFrame, s0), 128);
    assert_eq!(offset_of!(TrapFrame, s11), 216);
}

/// Records the (number, args) it was handed and returns a fixed value.
static SEEN_NUMBER: AtomicU64 = AtomicU64::new(0);
static SEEN_ARG0: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" fn recording_cb(number: u64, args_ptr: *const [u64; SYSCALL_MAX_ARGS]) -> u64 {
    // SAFETY: `forward` passes a pointer to a live stack array.
    let args = unsafe { &*args_ptr };
    SEEN_NUMBER.store(number, Ordering::SeqCst);
    SEEN_ARG0.store(args[0], Ordering::SeqCst);
    0xABCD
}

#[test]
fn an_ecall_with_no_callback_fails_closed_and_leaves_the_frame() {
    let mut frame = TrapFrame {
        a7: 7,
        ..TrapFrame::default()
    };
    assert!(!forward(None, &mut frame));
    assert_eq!(frame.a0, 0);
}

#[test]
fn an_ecall_forwards_its_number_and_arguments_and_lands_the_answer_in_a0() {
    let mut frame = TrapFrame {
        a7: 42,     // syscall number
        a0: 0x1111, // first argument
        a1: 0x2222,
        ..TrapFrame::default()
    };
    assert!(forward(Some(recording_cb), &mut frame));
    assert_eq!(SEEN_NUMBER.load(Ordering::SeqCst), 42);
    assert_eq!(SEEN_ARG0.load(Ordering::SeqCst), 0x1111);
    assert_eq!(frame.a0, 0xABCD);
}
