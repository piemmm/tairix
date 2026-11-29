//! What the service-ceiling vertical's kernel registers and its program
//! (`tests/integration/service_ceiling_program`) spawns: the roles of the one
//! program image and their registry paths and role words. The account the
//! parent switches into comes from the compiled account set, in its argument
//! vector.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The program's name: the first word of every role's argument vector.
pub const PROGRAM: &[u8] = b"sc";

tairix_test_roles::roles! {
    /// A role the program image runs.
    pub enum Role {
        /// Switches `svc` into a service account and propagates its verdict;
        /// `<uid>`.
        Parent = "parent" at "/bin/sc-parent",
        /// Proves the account's ceiling binds its over-wide manifest.
        Svc = "svc" at "/bin/sc-svc",
    }
}
