//! The `futex_wait` and `futex_wake` calls, over a borrowed word.
//!
//! Borrowing the word is what makes them safe to make: it is live and aligned
//! for as long as the kernel may read it. It is also what lets a host, which
//! has no kernel, serve them itself: a host test process is one TAIRiX
//! process, so a table keyed by the word's address is exactly the kernel's
//! per-process key space, and needs no address turned back into a pointer.

use core::sync::atomic::AtomicU32;

#[cfg(any(not(abi_trap_host_futex), feature = "host-seam"))]
use tairix_abi::{SyscallNumber, SYSCALL_MAX_ARGS};

#[cfg(any(not(abi_trap_host_futex), feature = "host-seam"))]
const WAIT: u64 = SyscallNumber::FUTEX_WAIT.as_u16() as u64;
#[cfg(any(not(abi_trap_host_futex), feature = "host-seam"))]
const WAKE: u64 = SyscallNumber::FUTEX_WAKE.as_u16() as u64;

/// Park until `word` is woken, unless it no longer holds `expected`, for at
/// most `timeout_ns` ([`NO_TIMEOUT_NS`](tairix_abi::NO_TIMEOUT_NS) for none).
///
/// The raw result register: `0` when woken, else `-errno` —
/// [`WouldBlock`](tairix_abi::Errno::WouldBlock) where the word did not hold
/// `expected`, [`TimedOut`](tairix_abi::Errno::TimedOut) where the timeout
/// elapsed. A wake is advisory, so a caller re-tests what it waits for.
#[must_use]
pub fn wait(word: &AtomicU32, expected: u32, timeout_ns: u64) -> u64 {
    #[cfg(all(not(abi_trap_native), feature = "host-seam"))]
    if let Some(answer) = crate::seam::dispatch(WAIT, &wait_args(word, expected, timeout_ns)) {
        return answer;
    }
    wait_unarmed(word, expected, timeout_ns)
}

/// Wake up to `count` threads parked on `word`, oldest first, `u32::MAX`
/// waking every one: the raw result register, how many were woken, else
/// `-errno`.
#[must_use]
pub fn wake(word: &AtomicU32, count: u32) -> u64 {
    #[cfg(all(not(abi_trap_native), feature = "host-seam"))]
    if let Some(answer) = crate::seam::dispatch(WAKE, &wake_args(word, count)) {
        // A wake a test records still reaches whatever waits on the word.
        #[cfg(abi_trap_host_futex)]
        let _ = crate::host_futex::wake(word, count);
        return answer;
    }
    wake_unarmed(word, count)
}

#[cfg(abi_trap_host_futex)]
fn wait_unarmed(word: &AtomicU32, expected: u32, timeout_ns: u64) -> u64 {
    crate::host_futex::wait(word, expected, timeout_ns)
}

#[cfg(not(abi_trap_host_futex))]
fn wait_unarmed(word: &AtomicU32, expected: u32, timeout_ns: u64) -> u64 {
    // SAFETY: `word` is borrowed for the whole call, so the kernel reads a
    // live, naturally aligned word of this process.
    unsafe { crate::raw_syscall(WAIT, wait_args(word, expected, timeout_ns)) }
}

#[cfg(abi_trap_host_futex)]
fn wake_unarmed(word: &AtomicU32, count: u32) -> u64 {
    crate::host_futex::wake(word, count)
}

#[cfg(not(abi_trap_host_futex))]
fn wake_unarmed(word: &AtomicU32, count: u32) -> u64 {
    // SAFETY: the kernel dereferences nothing here: the key is this process
    // and the word's address.
    unsafe { crate::raw_syscall(WAKE, wake_args(word, count)) }
}

#[cfg(any(not(abi_trap_host_futex), feature = "host-seam"))]
fn wait_args(word: &AtomicU32, expected: u32, timeout_ns: u64) -> [u64; SYSCALL_MAX_ARGS] {
    [address(word), u64::from(expected), timeout_ns, 0, 0, 0]
}

#[cfg(any(not(abi_trap_host_futex), feature = "host-seam"))]
fn wake_args(word: &AtomicU32, count: u32) -> [u64; SYSCALL_MAX_ARGS] {
    [address(word), u64::from(count), 0, 0, 0, 0]
}

/// The word's address, as the calls take it.
#[cfg(any(not(abi_trap_host_futex), feature = "host-seam"))]
fn address(word: &AtomicU32) -> u64 {
    word.as_ptr().addr() as u64
}

#[cfg(all(test, abi_trap_host_futex, feature = "host-seam"))]
mod tests {
    use std::sync::{mpsc, Arc};
    use std::thread;
    use std::time::Duration;

    use super::*;

    /// A thread a test armed answers its own waits from the seam rather than
    /// parking, and a wake it records still reaches the threads parked on the
    /// word, or a waiter elsewhere would never return.
    #[test]
    fn an_armed_thread_never_parks_and_its_wakes_still_land() {
        let word = Arc::new(AtomicU32::new(0));
        let parked = Arc::clone(&word);
        let (said, heard) = mpsc::channel();
        let waiting = thread::spawn(move || {
            let _ = said.send(wait(&parked, 0, u64::MAX));
        });
        assert!(crate::host_futex::parked(&word, 1));
        crate::seam::arm(7);
        assert_eq!(wait(&word, 0, u64::MAX), 7, "answered, not parked");
        assert_eq!(wake(&word, 1), 7);
        assert_eq!(crate::seam::last_call(), Some((WAKE, wake_args(&word, 1))));
        assert_eq!(heard.recv_timeout(Duration::from_secs(60)), Ok(0));
        waiting.join().expect("the waiter ends");
    }
}
