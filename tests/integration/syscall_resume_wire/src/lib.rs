//! What the syscall-continuation vertical's kernel answers its program's calls
//! with (`tests/integration/syscall_resume_program`).
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The reading both programs' first `clock_get`, at the barrier, is answered
/// with. No clock produces any of these readings.
pub const AT_THE_BARRIER: u64 = 0x51a7_c011_71a0_0001;

/// The released program's call after the barrier, whose result is held across
/// its suspension.
pub const HELD: u64 = 0x51a7_c011_71a0_0002;

/// The other program's call while the first is suspended: a result the kernel
/// left anywhere but in its own task's context reaches the first program in
/// place of [`HELD`].
pub const COMPETING: u64 = 0x51a7_c011_71a0_0003;

/// The released program's role word.
pub const FIRST: &[u8] = b"first";

/// The other program's role word.
pub const SECOND: &[u8] = b"second";
