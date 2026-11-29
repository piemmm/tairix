//! What the threads vertical's kernel registers and its program
//! (`tests/integration/threads_program`) spawns and runs: the roles of the one
//! program image, their registry paths and role words, and the parameters
//! they run with, so the two halves cannot drift.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The program's name: the first word of every role's argument vector.
pub const PROGRAM: &[u8] = b"th";

/// Threads the `counter` role runs: enough for genuine contention on its futex
/// mutex.
pub const COUNTER_THREADS: u64 = 4;

/// Increments each `counter` thread makes: enough that an unsynchronised
/// increment would almost certainly lose an update.
pub const COUNTER_INCREMENTS: u64 = 250;

/// Threads the `tls` role runs, each with its own thread-local block.
pub const TLS_THREADS: u64 = 3;

/// Worker threads the `parallel` role's pool asks for beside the dispatching
/// thread, so its barrier genuinely waits for several acknowledgements.
pub const PARALLEL_WORKERS: usize = 3;

/// Rounds the `parallel` role runs its divided pass for: enough that a lost
/// wake or a mis-claimed piece cannot pass by luck.
pub const PARALLEL_ROUNDS: u64 = 32;

/// The status the `groupexit` role ends its process with, and the parent
/// requires of it.
pub const GROUP_EXIT_CODE: i32 = 41;

tairix_test_roles::roles! {
    /// A role the program image runs.
    pub enum Role {
        /// Spawns and reaps the other roles, then proves a session ends whole.
        Parent = "parent" at "/bin/th-parent",
        /// Threads incrementing a shared counter under a futex mutex.
        Counter = "counter" at "/bin/th-counter",
        /// A condition-variable wait a worker's notification ends.
        Rendezvous = "rendezvous" at "/bin/th-rendezvous",
        /// Per-thread thread pointers.
        Tls = "tls" at "/bin/th-tls",
        /// A thread that ends itself.
        ExitEarly = "exitearly" at "/bin/th-exitearly",
        /// A `lib/parallel` worker pool.
        Parallel = "parallel" at "/bin/th-parallel",
        /// A child reaped from a thread that is not the leader.
        ReapChild = "reapchild" at "/bin/th-reapchild",
        /// A group exit that must end a parked sibling.
        GroupExit = "groupexit" at "/bin/th-groupexit",
        /// A session's anchor.
        SessionAnchor = "sanchor" at "/bin/th-sanchor",
        /// A member of the anchor's session.
        SessionMember = "smember" at "/bin/th-smember",
        /// A process that reports once and parks until killed.
        SessionHold = "shold" at "/bin/th-shold",
    }
}

/// The child roles the parent spawns and reaps, in order. Each exits 0 but
/// the last, which exits [`GROUP_EXIT_CODE`].
pub const PARENT_DRIVES: [Role; 7] = [
    Role::Counter,
    Role::Rendezvous,
    Role::Tls,
    Role::ExitEarly,
    Role::Parallel,
    Role::ReapChild,
    Role::GroupExit,
];

#[cfg(test)]
mod tests {
    use super::{Role, PARENT_DRIVES};

    #[test]
    fn the_parent_drives_only_child_roles_and_ends_on_the_group_exit() {
        assert!(!PARENT_DRIVES.contains(&Role::Parent));
        assert_eq!(PARENT_DRIVES.last(), Some(&Role::GroupExit));
    }
}
