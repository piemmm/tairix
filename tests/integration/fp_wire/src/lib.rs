//! What the floating-point isolation vertical's kernel hands and expects of
//! its probe program (`tests/integration/fp_probe_program`).
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The probe's name: the first word of its argument vector, whose last word's
/// first byte is its seed.
pub const PROBE: &[u8] = b"fp";

/// Rounds of fill, trap and verify each probe makes: more than one, so a port
/// that preserved the file across only the first trap still fails.
pub const ROUNDS: u32 = 4;

/// The seed that runs an illegal instruction ahead of any floating point,
/// which must end the probe, on a port that retries a task's first illegal
/// instruction with a zeroed file.
pub const ILLEGAL_SEED: u8 = b'!';
