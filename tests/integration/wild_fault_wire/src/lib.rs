//! What the wild-fault vertical's kernel registers and its program
//! (`tests/integration/wild_fault_program`) spawns: the roles of the one
//! program image and their registry paths and role words.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The program's name: the first word of every role's argument vector.
pub const PROGRAM: &[u8] = b"wf";

tairix_test_roles::roles! {
    /// A role the program image runs.
    pub enum Role {
        /// Spawns and reaps the faulting roles.
        Parent = "parent" at "/bin/wf-parent",
        /// Calls into a No-Execute page: an instruction-fetch page fault.
        Jump = "jump" at "/bin/wf-jump",
        /// Executes an invalid opcode.
        InvalidOpcode = "ud" at "/bin/wf-ud",
        /// Executes a privileged instruction.
        Privileged = "gp" at "/bin/wf-gp",
    }
}

/// The faulting roles, in the order the parent drives them.
pub const FAULTING: [Role; 3] = [Role::Jump, Role::InvalidOpcode, Role::Privileged];
