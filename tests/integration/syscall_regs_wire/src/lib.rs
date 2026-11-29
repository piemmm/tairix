//! What the syscall-register vertical's watch
//! (`tests/integration/syscall_regs_vertical`) and its probe
//! (`tests/integration/syscall_regs_program`) must agree on.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The probe's syscall number: one no syscall has, which the watch answers.
pub const PROBE_NUMBER: u64 = 0x5150;

/// The answer the watch gives the probe, which must reach it whole.
pub const PROBE_RETURN_SENTINEL: u64 = 0x0EC0_FFEE_5CA1_AB1E;

/// Loaded into the six argument registers: the kernel must marshal exactly
/// these, and hand back every one the result does not overwrite.
pub const ARG_SENTINELS: [u64; 6] = [
    0xA5A5_0001_1111_1101,
    0xA5A5_0002_2222_2202,
    0xA5A5_0003_3333_3303,
    0xA5A5_0004_4444_4404,
    0xA5A5_0005_5555_5505,
    0xA5A5_0006_6666_6606,
];

/// Loaded into the x86_64 probe's six callee-saved registers, which must come
/// back whole.
pub const SAVED_SENTINELS: [u64; 6] = [
    0x5EED_0007_7777_7707,
    0x5EED_0008_8888_8808,
    0x5EED_0009_9999_9909,
    0x5EED_000A_AAAA_AA0A,
    0x5EED_000B_BBBB_BB0B,
    0x5EED_000C_CCCC_CC0C,
];
