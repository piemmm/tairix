//! Host unit tests for the wasm32 syscall entry path.

use super::*;
use core::sync::atomic::{AtomicU64, Ordering};

/// Records the last `(number, args)` the callback saw so a test can
/// assert the packing reached the dispatcher intact.
static LAST_NUMBER: AtomicU64 = AtomicU64::new(0);
static LAST_ARG0: AtomicU64 = AtomicU64::new(0);
static LAST_ARG5: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" fn recording_dispatch(
    number: u64,
    args_ptr: *const [u64; SYSCALL_MAX_ARGS],
) -> u64 {
    // SAFETY: `forward` passes a pointer to a live, fully initialised
    // `[u64; SYSCALL_MAX_ARGS]` on its stack; the callback reads it before
    // returning, so the referent outlives this access.
    let args = unsafe { &*args_ptr };
    LAST_NUMBER.store(number, Ordering::Release);
    LAST_ARG0.store(args[0], Ordering::Release);
    LAST_ARG5.store(args[SYSCALL_MAX_ARGS - 1], Ordering::Release);
    number.wrapping_add(args[0])
}

#[test]
fn pack_raw_args_preserves_order() {
    let args = pack_raw_args(10, 20, 30, 40, 50, 60);
    assert_eq!(args, [10, 20, 30, 40, 50, 60]);
}

#[test]
fn dispatch_without_callback_fails_closed() {
    assert_eq!(forward(None, 7, [1, 2, 3, 4, 5, 6]), None);
}

#[test]
fn dispatch_marshals_number_and_args_to_the_callback() {
    let result = forward(Some(recording_dispatch), 3, [11, 0, 0, 0, 0, 99]);
    assert_eq!(result, Some(14));
    assert_eq!(LAST_NUMBER.load(Ordering::Acquire), 3);
    assert_eq!(LAST_ARG0.load(Ordering::Acquire), 11);
    assert_eq!(LAST_ARG5.load(Ordering::Acquire), 99);
}
