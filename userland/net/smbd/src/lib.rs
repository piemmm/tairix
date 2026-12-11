//! TAIRiX SMB 3 file server (`smbd`): this computer's shared folders served
//! to other computers (`plans/SHARING.md`).
//!
//! A client's bytes are a stranger's, so the server is several processes and
//! none that parses them holds authority:
//!
//! * The front holds the listeners, every socket, NT-hash verification and
//!   the authority to start the rest. It parses no SMB: it carries each
//!   connection's bytes to and from that connection's protocol worker,
//!   answers the worker's requests, and keeps every session's share modes
//!   and byte-range locks.
//! * [`protocol::Protocol`] runs one connection's `tairix_smb` server engine
//!   as a capability-empty sandbox session.
//! * A session's file worker runs as its signed-in account holding no
//!   capability: every file operation reaches the share folders delegated to
//!   it, authorised as the account by the kernel.
//! * A tree connect's opener runs as the account holding only filesystem
//!   access: it opens the share's folder, checks the shares document again,
//!   and delegates the folder to the session's file worker.
//!
//! The channels between them are [`frames`]; the front announces the server
//! on the link through [`announce`].

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

extern crate alloc;

pub mod announce;
pub mod events;
pub mod files;
pub mod frames;
pub mod front;
pub mod opener;
pub mod protocol;
#[cfg(all(freestanding, feature = "program"))]
pub mod rt;
pub mod shares;
#[cfg(test)]
mod testing;
#[cfg(test)]
mod vertical_tests;
