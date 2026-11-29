//! What the wait vertical's kernel registers and its program
//! (`tests/integration/wait_program`) spawns: the roles of the one program
//! image and the status the child ends with.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The program's name: the first word of every role's argument vector.
pub const PROGRAM: &[u8] = b"wt";

/// The status the child ends with: neither a clean exit nor a refused load's,
/// so neither can pass for it.
pub const CHILD_EXIT_CODE: i32 = 23;

/// How long the child parks before it ends: far longer than the parent takes
/// to reach `wait`, so the parent's reap always finds it running and parks.
pub const CHILD_LIFETIME_NS: u64 = 10_000_000;

tairix_test_roles::roles! {
    /// A role the program image runs.
    pub enum Role {
        /// Spawns the child, then blocks reaping whichever child ends.
        Parent = "parent" at "/bin/wt-parent",
        /// Parks for [`CHILD_LIFETIME_NS`], then ends with [`CHILD_EXIT_CODE`].
        Child = "child" at "/bin/wt-child",
    }
}
