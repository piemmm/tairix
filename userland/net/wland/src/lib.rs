//! The wireless service (`plans/WIRELESS.md` §4): one station engine per
//! radio the device manager hands over, the networks the machine remembers,
//! the machine's Wi-Fi policy and who may change what, and `wlan-v1` — the
//! protocol the `wifi` command, the desktop and Settings speak.
//!
//! - [`service`] — the service itself, pure, the kernel behind [`service::Io`].
//! - [`access`] — who may read and who may change.
//! - [`store`] — the document the remembered networks are kept in.
//! - [`events`] — its audit records.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

extern crate alloc;

pub mod access;
pub mod events;
mod radio;
pub mod service;
pub mod store;

pub use service::{Io, Watched, Wland};
