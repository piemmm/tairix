//! What the memory-pinning vertical's kernel registers and serves and its
//! program (`tests/integration/mem_pin_program`) spawns and calls: the roles
//! of the one program image, their registry paths and role words, and the
//! private call endpoint the `ipc` role blocks on. The pinning roles' byte
//! counts come from the kernel's stack policy, in their argument vectors.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The program's name: the first word of every role's argument vector.
pub const PROGRAM: &[u8] = b"mp";

/// The private call endpoint the kernel's echo server serves.
pub const MIGRATION_ENDPOINT: u64 = 0x4d49_4752_4154_4501;

/// Blocking calls the `ipc` role makes on [`MIGRATION_ENDPOINT`].
pub const IPC_ROUNDS: u64 = 64;

/// Each echo request and reply: the round number, little-endian.
pub const IPC_MESSAGE: usize = core::mem::size_of::<u64>();

/// [`IPC_MESSAGE`] as an endpoint's limit names it.
// Eight bytes, which `u32` holds.
#[allow(clippy::cast_possible_truncation)]
pub const IPC_MESSAGE_LIMIT: u32 = IPC_MESSAGE as u32;

tairix_test_roles::roles! {
    /// A role the program image runs.
    pub enum Role {
        /// Reaps `deny` and `pin`, then pins itself and spawns `child`;
        /// `<bound>`.
        Parent = "parent" at "/bin/mp-parent",
        /// Holds no `CAP_MEM_PIN`: its pin is refused, its unpin answered.
        Deny = "deny" at "/bin/mp-deny",
        /// Pins itself under a lowered bound; `<bound> <within> <over>`.
        Pin = "pin" at "/bin/mp-pin",
        /// Spawned by a pinned parent, it starts unpinned; `<over>`.
        Child = "child" at "/bin/mp-child",
        /// Blocks on the endpoint round after round, its state intact.
        Ipc = "ipc" at "/bin/mp-ipc",
    }
}
