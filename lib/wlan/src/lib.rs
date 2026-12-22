//! The IEEE 802.11 engine (`plans/WIRELESS.md` §2): everything a station
//! decides, built pure so the service, the tests and the fuzz harnesses run
//! the same code.
//!
//! - [`ie`] — the information-element walk and the elements a BSS is read
//!   from.
//! - [`rsn`] — the RSNE and RSNXE, a BSS's security class, and the
//!   negotiation of AKM, ciphers and management-frame protection.
//! - [`bss`] — a BSS as the engine reasons about it, and scan results folded
//!   into networks.
//! - [`eapol`] — EAPOL-Key frames and their key data.
//! - [`keys`] — the PTK, the MICs and key-data wrapping.
//! - [`supplicant`] — the 4-way and group handshakes, with the
//!   key-reinstallation defences.
//! - [`sae`] — SAE's commit/confirm protocol and the PMKSA cache.
//! - [`profile`] — the networks a station may join, their credentials, and
//!   the private address each is joined from.
//! - [`select`] — which network and BSS to join, and when to roam.
//! - [`sme`] — the station management engine that drives a radio.
//! - [`status`] — 802.11 status and reason codes.
//!
//! No I/O, no clock, no randomness of its own: time is passed in and every
//! random value is drawn through [`Rng`]. Every decoder of over-the-air bytes
//! is total and bounded, and refuses what it cannot vouch for.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

extern crate alloc;

pub mod bss;
pub mod eapol;
pub mod ie;
pub mod keys;
pub mod profile;
pub mod rsn;
pub mod sae;
pub mod select;
pub mod sme;
pub mod status;
pub mod supplicant;

/// The engine's source of randomness: the service's CSPRNG, a test's fixed
/// stream.
pub trait Rng {
    /// Fill `out` with random bytes.
    fn fill(&mut self, out: &mut [u8]);
}

/// A station's or access point's 48-bit address.
pub use tairix_abi::driver::net::MacAddress;
