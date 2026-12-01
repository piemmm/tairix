//! Host unit tests for the SMP bring-up surface.
//!
//! The slot registry, the set-once secondary-entry slot, and the
//! `StartHartError` decode build and run on the host. The `tp` read, the SBI
//! HSM call, and the secondary trampoline are exercised by the multi-hart
//! QEMU verticals.

use super::*;

extern "C" fn host_entry(_cpu: CpuId) -> ! {
    // Never invoked on the host: the tests only round-trip its address
    // through the set-once slot. Parking keeps the `-> !` signature
    // honest if it ever were called.
    loop {
        core::hint::spin_loop();
    }
}

#[test]
fn slots_are_published_once_and_bound_the_startable_cpus() {
    static STACKS: [SecondaryStack; 3] = [const { SecondaryStack::new() }; 3];
    static LATE: [SecondaryStack; 1] = [const { SecondaryStack::new() }; 1];

    assert_eq!(register_secondary_stacks(&STACKS), Ok(3));
    assert!(is_valid_cpu(0));
    assert!(is_valid_cpu(2));
    assert!(!is_valid_cpu(3));
    assert!(!is_valid_cpu(CpuId::MAX));
    assert!(slot(2).is_some_and(|slot| core::ptr::eq(slot, &raw const STACKS[2])));
    assert_eq!(
        register_secondary_stacks(&LATE),
        Err(CpuSlotsError::AlreadyPublished)
    );
}

/// A slot carries the ASID bits its hart probed to the boot hart, and a hart
/// that probed nothing reads as such rather than as a width.
#[test]
fn a_slot_carries_the_asid_bits_its_hart_probed() {
    static SLOT: SecondaryStack = SecondaryStack::new();
    assert_eq!(SLOT.recorded_asids(), None, "unprobed");
    for bits in [0, 9, 16] {
        SLOT.record_asids(Some(bits));
        assert_eq!(SLOT.recorded_asids(), Some(bits));
    }
    SLOT.record_asids(None);
    assert_eq!(SLOT.recorded_asids(), None);
}

/// The trampoline sets a started hart's stack pointer to its slot's end, so
/// the stack runs to that end, which is aligned for a stack pointer.
#[test]
fn a_slots_stack_runs_to_its_end_which_is_a_stack_pointer() {
    const STACK_POINTER_ALIGN: usize = 16;
    let size = core::mem::size_of::<SecondaryStack>();
    assert_eq!(
        core::mem::offset_of!(SecondaryStack, bytes) + SECONDARY_STACK_BYTES,
        size
    );
    assert!(size.is_multiple_of(STACK_POINTER_ALIGN));
}

/// A `static` slot lies in writable memory: a started hart's first push, at
/// the end of its slot, writes through a pointer carrying the slot's own
/// provenance, as the address the trampoline is handed does.
#[test]
fn a_static_slot_takes_a_harts_stack_writes() {
    static STACKS: [SecondaryStack; 2] = [const { SecondaryStack::new() }; 2];
    let slot = core::ptr::from_ref(&STACKS[1]).cast::<u8>().cast_mut();
    // SAFETY: the last byte of the slot, inside its stack bytes.
    let top = unsafe { slot.add(core::mem::size_of::<SecondaryStack>() - 1) };
    // SAFETY: `top` is the last byte of the slot's stack, and nothing else
    // reaches it.
    unsafe {
        top.write(0xA5);
        assert_eq!(top.read(), 0xA5);
    }
}

#[test]
fn secondary_entry_round_trips_and_is_set_once() {
    clear_secondary_entry_for_tests();
    assert_eq!(secondary_entry_addr(), 0);
    // Coerce once: the published address is compared against *this*
    // pointer value, because two coercions of one `fn` item are not
    // guaranteed to share an address.
    let entry: extern "C" fn(CpuId) -> ! = host_entry;
    set_secondary_entry(entry).expect("first install");
    assert_eq!(secondary_entry_addr(), entry as *const () as usize);
    assert_eq!(
        set_secondary_entry(entry),
        Err(SetEntryError::AlreadyInstalled)
    );
    clear_secondary_entry_for_tests();
}

#[test]
fn the_host_runs_the_boot_cpu() {
    assert_eq!(current_cpu(), tairix_arch_api::BOOT_CPU);
}

#[test]
fn start_hart_error_cause_strings_are_stable() {
    assert_eq!(
        StartHartError::CpuIdOutOfRange.as_str(),
        "cpu_id_out_of_range"
    );
    assert_eq!(
        StartHartError::NoEntryInstalled.as_str(),
        "no_secondary_entry_installed"
    );
    assert_eq!(
        StartHartError::SlotUnreachable.as_str(),
        "secondary_slot_unreachable"
    );
    assert_eq!(StartHartError::Sbi(-3).as_str(), "sbi_hart_start_failed");
    assert_eq!(
        StartHartError::StartTimedOut.as_str(),
        "hart_start_timed_out"
    );
}
