//! The access-point side of IEEE 802.11 the station engine is tested
//! against: the elements an AP beacons ([`beacon`]), the authenticator's half
//! of the 4-way and group handshakes ([`authenticator`]), SAE's responder
//! ([`sae`]), and a simulated full-MAC radio among simulated APs
//! ([`radio`]).
//!
//! It is a test peer, not a product: it implements what a well-behaved AP
//! does, plus the hooks a test needs to misbehave (retransmitting a message,
//! re-keying, offering weaker security than it beacons).
//!
//! Frames are built and keys derived with the engine's own codecs, each
//! pinned to the standard's layout by the engine's known-answer tests. The
//! AP's own wire values — its RSNE, its KDE selectors — are written from the
//! standard, so a value the engine has wrong fails here rather than agreeing
//! with itself.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

extern crate alloc;

pub mod authenticator;
pub mod beacon;
pub mod radio;
pub mod sae;

/// A deterministic byte stream for the nonces and draws a test needs.
pub struct Stream(tairix_mix::SplitMix64);

impl Stream {
    /// The stream `seed` starts.
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self(tairix_mix::SplitMix64::new(seed))
    }
}

impl tairix_wlan::Rng for Stream {
    fn fill(&mut self, out: &mut [u8]) {
        for chunk in out.chunks_mut(8) {
            let word = self.0.next_u64().to_le_bytes();
            chunk.copy_from_slice(&word[..chunk.len()]);
        }
    }
}
