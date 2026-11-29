//! What the riscv64 thread-pointer vertical's program
//! (`tests/integration/tp_probe_program`) writes into `tp` before each trap.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The hostile thread pointers, one per round. The first names hart 1 in its
/// low word, so a kernel that took it as an identity would reach a plausible
/// sibling; the second differs from it in every byte, so a vector that zeroed
/// `tp` or restored a stale value fails its round.
pub const SENTINELS: [u64; 2] = [0xDEAD_BEEF_0000_0001, 0x0123_4567_89AB_CDEF];
