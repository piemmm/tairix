//! IEEE 802.11's key constructions (802.11-2020 §12.7): the PRF and the KDF
//! an RSNA derives its keys with, the passphrase PSK, the EAPOL-Key MICs,
//! AES key wrap for the group keys, and the HKDF SAE's hash-to-element seeds
//! itself from. SAE's group arithmetic is [`crate::sae`].
//!
//! Every construction is over the audited HMACs, CMAC and AES; none adds a
//! primitive. Outputs that are key material are written into the caller's
//! buffer, so a caller holding them in wiped storage never has a stray copy
//! made here; every intermediate block is erased before it goes out of scope.

use core::num::NonZeroU32;

use aes_kw::KwAes128;
use hkdf::Hkdf;
use hmac::digest::KeyInit as _;
use hmac::digest::OutputSizeUser;
use hmac::{EagerHash, Hmac, Mac};
use sha1::Sha1;
use sha2::{Sha256, Sha384};
use zeroize::Zeroize;

use crate::kdf::KdfLengthError;
use crate::mac::{hmac_blocks, hmac_keyed};

/// Length, in bytes, of a PMK: the passphrase PSK and SAE's PMK alike.
pub const PMK_LEN: usize = 32;

/// Length, in bytes, of the KCK and of the KEK for every AKM TAIRiX joins
/// with (PSK, PSK-SHA256, SAE over group 19).
pub const KCK_LEN: usize = 16;

/// Length, in bytes, of the KEK (see [`KCK_LEN`]).
pub const KEK_LEN: usize = 16;

/// Length, in bytes, of an EAPOL-Key MIC for those AKMs.
pub const EAPOL_MIC_LEN: usize = 16;

/// Bytes AES key wrap adds to what it wraps: the 64-bit integrity value.
pub const KEY_WRAP_OVERHEAD: usize = aes_kw::IV_LEN;

/// PBKDF2 rounds the passphrase PSK takes (802.11-2020 Annex J.4.1).
const PSK_ROUNDS: NonZeroU32 = NonZeroU32::new(4096).unwrap();

/// A key wrap or unwrap refused: a plaintext or ciphertext whose length is
/// not a whole number of 64-bit blocks at least two blocks long, an output
/// buffer of the wrong length, or — on unwrap — a ciphertext whose integrity
/// value did not check, which is a forgery or the wrong key.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct KeyWrapError(());

impl core::fmt::Display for KeyWrapError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("AES key wrap refused")
    }
}

/// Fill `out` with 802.11's PRF over HMAC-SHA1 (§12.7.1.2): block `i`, from
/// zero, is `HMAC-SHA1(key, label ‖ 0x00 ‖ data ‖ i)` with `i` one octet.
///
/// # Errors
///
/// [`KdfLengthError`] when `out` is empty or needs more than 256 blocks.
pub fn prf_sha1(
    key: &[u8],
    label: &[u8],
    data: &[u8],
    out: &mut [u8],
) -> Result<(), KdfLengthError> {
    let width = <Hmac<Sha1> as OutputSizeUser>::output_size();
    if out.is_empty() || out.len().div_ceil(width) > 256 {
        return Err(KdfLengthError::new());
    }
    hmac_blocks(&hmac_keyed::<Sha1>(key), out, 0, |mac, index| {
        mac.update(label);
        mac.update(&[0]);
        mac.update(data);
        // The block count is checked to 256, so the index is its low octet.
        mac.update(&index.to_le_bytes()[..1]);
    });
    Ok(())
}

/// 802.11's KDF-Hash-Length (§12.7.1.7.2) over HMAC-`D`: block `i`, from one,
/// is `HMAC(key, i ‖ label ‖ context ‖ L)` with `i` and `L` (the output in
/// bits) 16-bit little-endian, and no separator after the label.
fn kdf<D: EagerHash>(
    key: &[u8],
    label: &[u8],
    context: &[u8],
    out: &mut [u8],
) -> Result<(), KdfLengthError> {
    let bits = out
        .len()
        .checked_mul(8)
        .and_then(|bits| u16::try_from(bits).ok())
        .filter(|&bits| bits > 0)
        .ok_or(KdfLengthError::new())?;
    kdf_fill::<D>(key, label, context, out, bits);
    Ok(())
}

/// [`kdf`] past its length check: `out` is `bits` bits long.
fn kdf_fill<D: EagerHash>(key: &[u8], label: &[u8], context: &[u8], out: &mut [u8], bits: u16) {
    hmac_blocks(&hmac_keyed::<D>(key), out, 1, |mac, index| {
        // `L` is checked to 16 bits, so the index fits its low two octets.
        mac.update(&index.to_le_bytes()[..2]);
        mac.update(label);
        mac.update(context);
        mac.update(&bits.to_le_bytes());
    });
}

/// Fill `out`, its length fixed when it is compiled, with 802.11's KDF over
/// HMAC-SHA256: no length check can refuse it.
pub fn kdf_sha256_into<const N: usize>(
    key: &[u8],
    label: &[u8],
    context: &[u8],
    out: &mut [u8; N],
) {
    let bits = const {
        assert!(
            N > 0 && N <= u16::MAX as usize / 8,
            "a KDF output fits its 16-bit L"
        );
        // In range by the assertion above.
        #[allow(clippy::cast_possible_truncation)]
        let bits = (N * 8) as u16;
        bits
    };
    kdf_fill::<Sha256>(key, label, context, out, bits);
}

/// Fill `out` with 802.11's KDF over HMAC-SHA256: the PTK of the SHA-256
/// AKMs (PSK-SHA256, SAE) and SAE's own derivations.
///
/// # Errors
///
/// [`KdfLengthError`] when `out` is empty or its length in bits overflows
/// the 16-bit `L`.
pub fn kdf_sha256(
    key: &[u8],
    label: &[u8],
    context: &[u8],
    out: &mut [u8],
) -> Result<(), KdfLengthError> {
    kdf::<Sha256>(key, label, context, out)
}

/// Fill `out` with 802.11's KDF over HMAC-SHA384.
///
/// # Errors
///
/// As [`kdf_sha256`].
pub fn kdf_sha384(
    key: &[u8],
    label: &[u8],
    context: &[u8],
    out: &mut [u8],
) -> Result<(), KdfLengthError> {
    kdf::<Sha384>(key, label, context, out)
}

/// Write the PSK of `passphrase` on the network named `ssid` into `pmk`:
/// PBKDF2-HMAC-SHA1 over 4096 rounds with the SSID as salt (Annex J.4.1).
///
/// Which passphrases are acceptable — 8 to 63 printable ASCII characters —
/// is the caller's rule; this computes the derivation for any input.
pub fn psk_from_passphrase(passphrase: &[u8], ssid: &[u8], pmk: &mut [u8; PMK_LEN]) {
    crate::kdf::pbkdf2_sha1_into(passphrase, ssid, PSK_ROUNDS, pmk);
}

/// Write `HKDF-Extract(salt, ikm)` over SHA-256 into `prk`, where `ikm` is
/// the concatenation of `ikm_parts` (a password and its identifier, joined
/// here so no copy of the two together is made).
pub fn hkdf_sha256_extract(salt: &[u8], ikm_parts: &[&[u8]], prk: &mut [u8; 32]) {
    let mut mac = hmac_keyed::<Sha256>(salt);
    for part in ikm_parts {
        mac.update(part);
    }
    let mut block = mac.finalize().into_bytes();
    prk.copy_from_slice(&block);
    block.zeroize();
}

/// Fill `out` with `HKDF-Expand(prk, info, out.len())` over SHA-256.
///
/// # Errors
///
/// [`KdfLengthError`] when `out` is empty or longer than 255 blocks.
pub fn hkdf_sha256_expand(
    prk: &[u8; 32],
    info: &[u8],
    out: &mut [u8],
) -> Result<(), KdfLengthError> {
    if out.is_empty() {
        return Err(KdfLengthError::new());
    }
    let expander = Hkdf::<Sha256>::from_prk(prk).map_err(|_| KdfLengthError::new())?;
    expander
        .expand(info, out)
        .map_err(|_| KdfLengthError::new())
}

/// The EAPOL-Key MIC of key descriptor version 2 (§12.7.2): HMAC-SHA1
/// truncated to 128 bits, for the PSK AKM, over the concatenation of `parts`
/// (the frame, its MIC field zeroed).
#[must_use]
pub fn eapol_mic_hmac_sha1(kck: &[u8; KCK_LEN], parts: &[&[u8]]) -> [u8; EAPOL_MIC_LEN] {
    let mut mac = hmac_keyed::<Sha1>(kck);
    for part in parts {
        mac.update(part);
    }
    let mut block = mac.finalize().into_bytes();
    let mut mic = [0u8; EAPOL_MIC_LEN];
    mic.copy_from_slice(&block[..EAPOL_MIC_LEN]);
    block.zeroize();
    mic
}

/// Wrap `plaintext` under `kek` with AES key wrap (RFC 3394) into `out`, which
/// must be exactly [`KEY_WRAP_OVERHEAD`] longer.
///
/// # Errors
///
/// [`KeyWrapError`] for a plaintext that is not a whole number of 64-bit
/// blocks, at least two, or an `out` of the wrong length.
pub fn aes128_key_wrap(
    kek: &[u8; KEK_LEN],
    plaintext: &[u8],
    out: &mut [u8],
) -> Result<(), KeyWrapError> {
    if plaintext.len() < 16
        || !plaintext.len().is_multiple_of(8)
        || out.len() != plaintext.len() + KEY_WRAP_OVERHEAD
    {
        return Err(KeyWrapError(()));
    }
    let wrapper = KwAes128::new(kek.into());
    wrapper
        .wrap_key(plaintext, out)
        .map(|_| ())
        .map_err(|_| KeyWrapError(()))
}

/// Unwrap `ciphertext` under `kek` (RFC 3394) into `out`, which must be
/// exactly [`KEY_WRAP_OVERHEAD`] shorter. On any refusal `out` is zeroed, so
/// a forged wrap never leaves partial plaintext behind.
///
/// # Errors
///
/// [`KeyWrapError`] for a malformed length or an integrity value that did not
/// check.
pub fn aes128_key_unwrap(
    kek: &[u8; KEK_LEN],
    ciphertext: &[u8],
    out: &mut [u8],
) -> Result<(), KeyWrapError> {
    if ciphertext.len() < 24
        || !ciphertext.len().is_multiple_of(8)
        || out.len() + KEY_WRAP_OVERHEAD != ciphertext.len()
    {
        return Err(KeyWrapError(()));
    }
    let wrapper = KwAes128::new(kek.into());
    let result = wrapper.unwrap_key(ciphertext, out).map(|_| ());
    if result.is_err() {
        out.zeroize();
    }
    result.map_err(|_| KeyWrapError(()))
}

#[cfg(test)]
#[path = "ieee80211_tests.rs"]
mod tests;
