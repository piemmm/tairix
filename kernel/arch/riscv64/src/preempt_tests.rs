//! Host unit tests for the supervisor-timer preemption surface.
//!
//! The callback storage, each hart's one-shot, the `scause` decode, and the
//! interval arithmetic build and run on the host; the SBI re-arm and the
//! `sie.STIE` CSR write are exercised by the timer-drives-scheduler QEMU
//! vertical.

use super::*;

extern "C" fn host_cb(_cpu: CpuId) {}

#[test]
fn enable_bit_and_cause_match_privileged_spec() {
    assert_eq!(SIE_STIE, 0x20);
    assert_eq!(SCAUSE_SUPERVISOR_TIMER, 5);
}

#[test]
fn supervisor_timer_interrupt_is_recognised() {
    assert!(is_supervisor_timer_interrupt(
        crate::trap::SCAUSE_INTERRUPT_BIT | SCAUSE_SUPERVISOR_TIMER
    ));
}

#[test]
fn synchronous_exception_with_code_5_is_not_a_timer_interrupt() {
    // Cause 5 without the interrupt bit is a load access fault.
    assert!(!is_supervisor_timer_interrupt(SCAUSE_SUPERVISOR_TIMER));
}

#[test]
fn external_interrupt_is_not_a_timer_interrupt() {
    assert!(!is_supervisor_timer_interrupt(
        crate::trap::SCAUSE_INTERRUPT_BIT | crate::trap::SCAUSE_SUPERVISOR_EXTERNAL
    ));
}

#[test]
fn callback_round_trips() {
    let _guard = test_state_lock();
    clear_for_tests();
    assert!(timer_callback().is_none());
    // Coerce once: the slot is compared against *this* pointer value,
    // because two coercions of one `fn` item are not guaranteed to share
    // an address.
    let cb: extern "C" fn(CpuId) = host_cb;
    set_timer_callback(cb);
    assert_eq!(
        timer_callback().map(|f| f as *const ()),
        Some(cb as *const ())
    );
    clear_for_tests();
}

#[test]
fn software_interrupt_enable_bit_and_cause_match_privileged_spec() {
    assert_eq!(SIE_SSIE, 0x2);
    assert_eq!(SIP_SSIP, 0x2);
    assert_eq!(SCAUSE_SUPERVISOR_SOFTWARE, 1);
}

#[test]
fn supervisor_software_interrupt_is_recognised() {
    assert!(is_supervisor_software_interrupt(
        crate::trap::SCAUSE_INTERRUPT_BIT | SCAUSE_SUPERVISOR_SOFTWARE
    ));
    // Cause 1 without the interrupt bit is the "supervisor software"
    // *exception* slot, not the IPI.
    assert!(!is_supervisor_software_interrupt(
        SCAUSE_SUPERVISOR_SOFTWARE
    ));
    // A timer interrupt is not a software interrupt.
    assert!(!is_supervisor_software_interrupt(
        crate::trap::SCAUSE_INTERRUPT_BIT | SCAUSE_SUPERVISOR_TIMER
    ));
}

#[test]
fn ipi_callback_round_trips() {
    let _guard = test_state_lock();
    clear_for_tests();
    assert!(ipi_callback().is_none());
    let cb: extern "C" fn(CpuId) = host_cb;
    set_ipi_callback(cb);
    assert_eq!(
        ipi_callback().map(|f| f as *const ()),
        Some(cb as *const ())
    );
    clear_for_tests();
}

#[test]
fn preempt_callback_round_trips_through_its_own_slot() {
    let _guard = test_state_lock();
    clear_for_tests();
    assert!(preempt_callback().is_none());
    let cb: extern "C" fn(CpuId) = host_cb;
    set_preempt_callback(cb);
    assert_eq!(
        preempt_callback().map(|f| f as *const ()),
        Some(cb as *const ())
    );
    // The preempt slot is independent of the timer and IPI slots, so
    // arming U-mode preemption never disturbs the tick/IPI dispatch.
    assert!(timer_callback().is_none());
    assert!(ipi_callback().is_none());
    clear_for_tests();
}
