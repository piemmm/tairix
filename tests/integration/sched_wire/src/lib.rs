//! What the scheduling vertical's kernel registers and its program
//! (`tests/integration/sched_program`) spawns and runs: the roles of the one
//! program image and their parameters.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The program's name: the first word of every role's argument vector.
pub const PROGRAM: &[u8] = b"sd";

/// The yielders the parent runs side by side.
pub const YIELDERS: usize = 2;

/// The yields each yielder makes.
pub const YIELDS: u32 = 16;

/// The rounds each thread of the pair waits out for the other.
pub const HANDOFFS: u32 = 4;

/// The iterations the lone spinner makes: long enough that a periodic tick
/// would have preempted it many times over.
pub const SOLO_SPINS: u64 = 50_000_000;

tairix_test_roles::roles! {
    /// A role the program image runs.
    pub enum Role {
        /// Runs [`YIELDERS`] yielders side by side, then the pair.
        Parent = "parent" at "/bin/sd-parent",
        /// Yields [`YIELDS`] times.
        Yielder = "yielder" at "/bin/sd-yielder",
        /// Two threads, each able to finish only once the other has run.
        Pair = "pair" at "/bin/sd-pair",
        /// Spins [`SOLO_SPINS`] times without a syscall.
        Solo = "solo" at "/bin/sd-solo",
        /// Makes one `clock_get`, then spins as [`Role::Solo`] does.
        Struck = "struck" at "/bin/sd-struck",
    }
}
