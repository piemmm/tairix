//! The callback a port's syscall path forwards each syscall to.
//!
//! Every port decodes its own trap frame; the callback and the slot it is
//! published through are the same on all of them and so live here once. The
//! slot is claimed once per boot, before user space can trap, and a syscall
//! taken with it empty fails closed.

use tairix_abi::SYSCALL_MAX_ARGS;
use tairix_sync::FnCell;

use crate::fault::{installed, SlotError};

/// The callback a port forwards each syscall to: the syscall `number` and the
/// arguments the trap gathered on its stack. Its answer goes back to user
/// space in the port's return register.
///
/// Unsafe to call: `args_ptr` addresses the trap's argument words, live for
/// the call.
pub type SyscallDispatchFn =
    unsafe extern "C" fn(number: u64, args_ptr: *const [u64; SYSCALL_MAX_ARGS]) -> u64;

static DISPATCH: FnCell<SyscallDispatchFn> = FnCell::empty();

/// Install the syscall dispatch callback, before user space is entered.
///
/// # Errors
///
/// [`SlotError::AlreadyInstalled`] on a second install: the callback already
/// published keeps serving every syscall.
pub fn set_dispatch_callback(callback: SyscallDispatchFn) -> Result<(), SlotError> {
    installed(DISPATCH.claim(callback))
}

/// The installed dispatch callback, if any.
#[must_use]
pub fn dispatch_callback() -> Option<SyscallDispatchFn> {
    DISPATCH.load()
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "C" fn host_dispatch(number: u64, _args_ptr: *const [u64; SYSCALL_MAX_ARGS]) -> u64 {
        number + 1
    }

    #[test]
    fn the_slot_is_claimed_once_and_reads_back_what_was_installed() {
        assert!(dispatch_callback().is_none());
        let callback: SyscallDispatchFn = host_dispatch;
        assert_eq!(set_dispatch_callback(callback), Ok(()));
        assert_eq!(
            set_dispatch_callback(callback),
            Err(SlotError::AlreadyInstalled)
        );
        assert_eq!(
            dispatch_callback().map(|f| f as *const ()),
            Some(callback as *const ())
        );
    }
}
