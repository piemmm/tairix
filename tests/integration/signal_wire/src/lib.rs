//! What the signal vertical's kernel registers and its program
//! (`tests/integration/signal_program`) spawns and runs.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The program's name: the first word of every role's argument vector.
pub const PROGRAM: &[u8] = b"sig";

tairix_test_roles::roles! {
    /// A role the program image runs.
    pub enum Role {
        /// Stops, continues and terminates the child, reaping it each time.
        Parent = "parent" at "/bin/sig-parent",
        /// Spins, so each signal lands on a running or queued task.
        Child = "child" at "/bin/sig-child",
        /// Opts in to signal intake, takes the first interrupt, then leaves
        /// the rest undrained.
        Intake = "intake" at "/bin/sig-intake",
    }
}
