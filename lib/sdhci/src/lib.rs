//! The SD Host Controller standard layer (`plans/WIRELESS.md` W16).
//!
//! What every host following the SD Host Controller Simplified Specification
//! (v3.00) shares, whichever card it drives: the standard register block
//! ([`regs`]), the capabilities and the SD clock divided from the base clock
//! ([`caps`]), the 32-bit ADMA2 descriptor tables ([`adma`]), the command
//! encoding ([`command`]), the host seam ([`host`]) and the engine that
//! drives the controller over it ([`engine`]). Every access is 32 bits wide,
//! the one width every controller takes. The cards' own protocols, SD memory
//! and SDIO, stay with their drivers.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod adma;
pub mod caps;
pub mod command;
pub mod engine;
pub mod host;
pub mod regs;

#[cfg(test)]
mod engine_tests;
