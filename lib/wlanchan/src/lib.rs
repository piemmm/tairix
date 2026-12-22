//! The driver side of `wlanchan-v1` (`plans/WIRELESS.md` §3): what every
//! Wi-Fi radio's driver serves the wireless service through.
//!
//! - [`server`] — admission, the requests dispatched to the driver's
//!   [`Radio`], and what the radio reports.
//! - [`table`] — the bounded table of BSSes heard, paged out on request.
//! - [`owed`] — the events posted to the service, held while its port has no
//!   room.
//! - `serve_radio` — a radio driver's whole loop: the device's frames over
//!   `netchan-v1` beside its control, the `WlanChannel` that borrows the
//!   device. Compiled only for the bare-metal targets a driver binary is
//!   built for.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

extern crate alloc;

pub mod backlog;
pub mod owed;
pub mod server;
pub mod table;

pub use server::{Answer, Radio, Reports, WlanChannelServer};

#[cfg(target_os = "none")]
mod serve;
#[cfg(target_os = "none")]
pub use serve::{serve_radio, WlanChannel};
