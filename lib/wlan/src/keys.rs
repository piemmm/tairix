//! The RSNA key hierarchy (802.11-2020 §12.7.1): the PTK from a PMK, the
//! EAPOL-Key MIC each AKM uses, and the unwrapping of key data.

use tairix_abi::wlan::{Akm, Cipher};
use tairix_crypto::ieee80211::{
    aes128_key_unwrap, eapol_mic_hmac_sha1, kdf_sha256, prf_sha1, KCK_LEN, KEK_LEN,
    KEY_WRAP_OVERHEAD, PMK_LEN,
};
use tairix_crypto::kdf::KdfLengthError;
use tairix_util::secret::{Wiped, WipedBuf};

use crate::eapol::{EapolError, MIC_LEN, NONCE_LEN};
use crate::MacAddress;

/// The label the PTK is expanded under.
const PAIRWISE_EXPANSION: &[u8] = b"Pairwise key expansion";

/// The largest temporal key: a 256-bit cipher's.
pub const MAX_TK_LEN: usize = 32;

/// A PMK, wiped when dropped.
pub type Pmk = Wiped<PMK_LEN>;

/// The pairwise transient key, split into its parts, wiped when dropped.
pub struct Ptk {
    kck: Wiped<KCK_LEN>,
    kek: Wiped<KEK_LEN>,
    tk: Wiped<MAX_TK_LEN>,
    tk_len: usize,
}

impl Ptk {
    /// The key confirmation key: what the MICs are computed under.
    #[must_use]
    pub fn kck(&self) -> &[u8; KCK_LEN] {
        &self.kck
    }

    /// The key encryption key: what key data is wrapped under.
    #[must_use]
    pub fn kek(&self) -> &[u8; KEK_LEN] {
        &self.kek
    }

    /// The temporal key: what the radio encrypts pairwise traffic with.
    #[must_use]
    pub fn tk(&self) -> &[u8] {
        &self.tk[..self.tk_len]
    }
}

impl core::fmt::Debug for Ptk {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Ptk(..)")
    }
}

fn min_max<'a>(a: &'a [u8], b: &'a [u8]) -> (&'a [u8], &'a [u8]) {
    if a <= b {
        (a, b)
    } else {
        (b, a)
    }
}

/// Derive the PTK (802.11-2020 §12.7.1.3):
/// `PRF(PMK, "Pairwise key expansion", Min(AA,SPA) ‖ Max(AA,SPA) ‖
/// Min(ANonce,SNonce) ‖ Max(ANonce,SNonce))`, over PRF-SHA1 for PSK and the
/// SHA-256 KDF for PSK-SHA256 and SAE.
///
/// # Errors
///
/// [`KdfLengthError`] for a PTK outside the PRF's or the KDF's range, which
/// no cipher's is.
pub fn derive_ptk(
    akm: Akm,
    pairwise: Cipher,
    pmk: &[u8; PMK_LEN],
    aa: &MacAddress,
    spa: &MacAddress,
    anonce: &[u8; NONCE_LEN],
    snonce: &[u8; NONCE_LEN],
) -> Result<Ptk, KdfLengthError> {
    let (low_addr, high_addr) = min_max(aa.as_octets(), spa.as_octets());
    let (low_nonce, high_nonce) = min_max(anonce, snonce);
    let mut context = [0u8; 2 * 6 + 2 * NONCE_LEN];
    context[..6].copy_from_slice(low_addr);
    context[6..12].copy_from_slice(high_addr);
    context[12..44].copy_from_slice(low_nonce);
    context[44..].copy_from_slice(high_nonce);
    let tk_len = pairwise.key_len();
    let mut out = Wiped::<{ KCK_LEN + KEK_LEN + MAX_TK_LEN }>::new();
    let len = KCK_LEN + KEK_LEN + tk_len;
    match akm {
        Akm::Psk => prf_sha1(pmk, PAIRWISE_EXPANSION, &context, &mut out[..len]),
        Akm::PskSha256 | Akm::Sae => kdf_sha256(pmk, PAIRWISE_EXPANSION, &context, &mut out[..len]),
    }?;
    let mut ptk = Ptk {
        kck: Wiped::new(),
        kek: Wiped::new(),
        tk: Wiped::new(),
        tk_len,
    };
    ptk.kck.copy_from_slice(&out[..KCK_LEN]);
    ptk.kek.copy_from_slice(&out[KCK_LEN..KCK_LEN + KEK_LEN]);
    ptk.tk[..tk_len].copy_from_slice(&out[KCK_LEN + KEK_LEN..len]);
    Ok(ptk)
}

/// The key descriptor version an AKM's EAPOL-Key frames carry: 2 for PSK
/// (HMAC-SHA1, AES key wrap), 3 for PSK-SHA256 (AES-CMAC), 0 for SAE (the
/// AKM defines it: AES-CMAC).
#[must_use]
pub const fn descriptor_version(akm: Akm) -> u16 {
    match akm {
        Akm::Psk => 2,
        Akm::PskSha256 => 3,
        Akm::Sae => 0,
    }
}

/// The MIC under `kck`, as `akm` computes it, of the frame the concatenation
/// of `parts` spells: an EAPOL-Key frame with its MIC field zeroed.
#[must_use]
pub fn mic(akm: Akm, kck: &[u8; KCK_LEN], parts: &[&[u8]]) -> [u8; MIC_LEN] {
    match akm {
        Akm::Psk => eapol_mic_hmac_sha1(kck, parts),
        Akm::PskSha256 | Akm::Sae => tairix_crypto::mac::aes128_cmac_parts(kck, parts),
    }
}

/// Whether `received` is [`mic`] of `parts`, compared in constant time.
#[must_use]
pub fn mic_verifies(
    akm: Akm,
    kck: &[u8; KCK_LEN],
    parts: &[&[u8]],
    received: &[u8; MIC_LEN],
) -> bool {
    tairix_crypto::ct_eq(&mic(akm, kck, parts), received)
}

/// Unwrap encrypted key data under `kek`.
///
/// # Errors
///
/// [`EapolError::Truncated`] for wrapped data of an impossible length or that
/// fails its integrity check — a forgery, or a key that is not the AP's.
pub fn unwrap_key_data(kek: &[u8; KEK_LEN], wrapped: &[u8]) -> Result<WipedBuf, EapolError> {
    let plain_len = wrapped
        .len()
        .checked_sub(KEY_WRAP_OVERHEAD)
        .ok_or(EapolError::Truncated)?;
    let mut plain = WipedBuf::with_capacity(plain_len).map_err(|_| EapolError::Truncated)?;
    let out = plain
        .extend_zeroed(plain_len)
        .ok_or(EapolError::Truncated)?;
    aes128_key_unwrap(kek, wrapped, out).map_err(|_| EapolError::Truncated)?;
    Ok(plain)
}

#[cfg(test)]
#[path = "keys_tests.rs"]
mod tests;
