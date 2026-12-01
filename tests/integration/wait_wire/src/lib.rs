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

tairix_test_roles::roles! {
    /// A role the program image runs.
    pub enum Role {
        /// Spawns the child, lets it go, then blocks reaping whichever child
        /// ends.
        Parent = "parent" at "/bin/wt-parent",
        /// Ends with [`CHILD_EXIT_CODE`] once its parent lets it go.
        Child = "child" at "/bin/wt-child",
    }
}
