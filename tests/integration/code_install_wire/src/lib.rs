//! What the code-install vertical's kernel registers and its program
//! (`tests/integration/code_install_program`) spawns: the roles of the one
//! program image and their registry paths and role words.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

tairix_test_roles::roles! {
    /// A role the program image runs.
    pub enum Role {
        /// Starts the workers and drives `code_install` between them.
        Parent = "parent" at "/bin/ci-parent",
        /// Answers the parent's requests over its pipes.
        Worker = "worker" at "/bin/ci-worker",
    }
}

impl Role {
    /// The role's argument vector: its path, then its word.
    #[must_use]
    pub const fn args(self) -> [&'static [u8]; 2] {
        [self.path().as_bytes(), self.word()]
    }
}
