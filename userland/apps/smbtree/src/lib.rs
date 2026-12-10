//! TAIRiX `smbtree` — the hosts the network offers shares from, and the
//! shares a host offers.
//!
//! With no operands it lists the hosts the catalogue of storage finds on the
//! network in the time it is given (`plans/ZEROCONF.md` Z8): what DNS-SD
//! advertises and WS-Discovery names, under the workgroup or domain each said
//! it belongs to. With `HOST` operands it signs in to each and lists its disk
//! shares through the network-share service (`plans/SMB.md`). Finding a host
//! never asks for a password; listing a host's shares does, since no server
//! here is reached anonymously.
//!
//! The operations that touch the outside world are injected seams, so every
//! parsing, rendering and routing decision is tested without a kernel:
//!
//! * [`Browser`] — a discovery session, its doorbell and the clock.
//! * [`Lister`] — the network-share service.
//! * [`SignInSeam`](tairix_netshare::credentials::SignInSeam) — the
//!   credentials file, the account directory and the password prompt.
//! * [`HelpSource`](tairix_help::HelpSource) — the bundle's own `Help/` tree.
//!
//! # Module map
//!
//! * [`command`] — [`Command`] and the [`parse`]r.
//! * [`error`] — [`SmbtreeError`] and the exit status each failure gives.
//! * [`io`] — the seams.
//! * [`client`] — the [`run`] entry point.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

extern crate alloc;

pub mod client;
pub mod command;
pub mod error;
pub mod io;

pub use client::{run, USAGE};
pub use command::{parse, Command, ShareAsk};
pub use error::SmbtreeError;
pub use io::{Browser, Lister, Output};
