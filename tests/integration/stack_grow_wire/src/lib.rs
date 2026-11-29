//! What the stack-growth vertical's kernel registers and its program
//! (`tests/integration/stack_grow_program`) spawns: the roles of the one
//! program image and their registry paths and role words. Each role's
//! numeric parameters come from the kernel's stack policy, in its argument
//! vector.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The program's name: the first word of every role's argument vector.
pub const PROGRAM: &[u8] = b"sg";

tairix_test_roles::roles! {
    /// A role the program image runs.
    pub enum Role {
        /// Spawns and reaps the other roles.
        Parent = "parent" at "/bin/sg-parent",
        /// Grows its stack far past the committed top; `<target-bytes>`.
        Grow = "grow" at "/bin/sg-grow",
        /// Lowers its stack bound and grows past it; `<limit-bytes>
        /// <target-bytes>`.
        Limit = "limit" at "/bin/sg-limit",
        /// Reads the guard page below its reserved span; `<reserve-bytes>`.
        Guard = "guard" at "/bin/sg-guard",
    }
}
