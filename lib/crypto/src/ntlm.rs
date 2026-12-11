//! NTLMv2's constructions (MS-NLMP §3.3.2, §3.4.4, §3.4.5) — beside the PDF
//! security handler's (`crate::pdf`), the only place TAIRiX computes MD4 or
//! MD5.
//!
//! NTLM is a foreign protocol TAIRiX cannot choose: a workgroup SMB server
//! authenticates no other way. Its digests are broken — MD4 outright, MD5 for
//! collisions — so neither is offered as a digest. This module exposes the
//! protocol's constructions alone, each over the input the protocol fixes, so
//! nothing outside NTLM can reach for them. HMAC-MD5 is offered as NTLM's
//! keyed function: as a MAC and PRF it is weakened rather than broken, which
//! is what NTLMv2's security rests on.
//!
//! The constructions are the extended-session-security forms without key
//! exchange, the only ones TAIRiX negotiates: no checksum is RC4-sealed and no
//! session key is RC4-wrapped.

use hmac::Mac;
use md4::{Digest as _, Md4};
use md5::Md5;
use zeroize::Zeroize;

use crate::constant_time::ct_eq;

/// Length, in bytes, of every NTLM key, proof and HMAC-MD5 output.
pub use tairix_abi::ntlm::NTLM_KEY_LEN;

/// Length, in bytes, of an NTLMSSP message signature's checksum.
pub const NTLM_CHECKSUM_LEN: usize = 8;

/// An NTLM key, proof or HMAC-MD5 output as raw bytes.
pub type NtlmKey = [u8; NTLM_KEY_LEN];

/// An NTLMSSP message signature's checksum as raw bytes.
pub type NtlmChecksum = [u8; NTLM_CHECKSUM_LEN];

/// HMAC-MD5 under `key` over the concatenation of `parts`.
#[must_use]
pub fn ntlm_hmac(key: &NtlmKey, parts: &[&[u8]]) -> NtlmKey {
    hmac_md5(key, parts)
}

/// Verify that `expected` is [`ntlm_hmac`] of `parts` under `key`, in
/// constant time with respect to its contents.
#[must_use]
pub fn ntlm_hmac_verify(key: &NtlmKey, parts: &[&[u8]], expected: &NtlmKey) -> bool {
    ct_eq(&hmac_md5(key, parts), expected)
}

fn hmac_md5(key: &NtlmKey, parts: &[&[u8]]) -> NtlmKey {
    let mut mac = crate::mac::keyed_hmac!(Md5, key, NTLM_KEY_LEN);
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

/// The NT hash, `MD4(UNICODE(password))`: a password equivalent, so it is
/// erased when dropped, never cloned, and never shown.
pub struct NtHash(NtlmKey);

impl NtHash {
    /// The NT hash of `password`, encoded as UTF-16LE while it is hashed, so
    /// no copy of the password is made.
    #[must_use]
    pub fn of_password(password: &str) -> Self {
        let mut md4 = Md4::new();
        let mut chunk = [0u8; 64];
        let mut held = 0;
        for unit in password.encode_utf16() {
            chunk[held..held + 2].copy_from_slice(&unit.to_le_bytes());
            held += 2;
            if held == chunk.len() {
                md4.update(chunk);
                held = 0;
            }
        }
        md4.update(&chunk[..held]);
        chunk.zeroize();
        Self(md4.finalize().into())
    }

    /// The NT hash held as `bytes`, as a store keeps it.
    #[must_use]
    pub const fn from_bytes(bytes: NtlmKey) -> Self {
        Self(bytes)
    }

    /// Its bytes, for the store that keeps it.
    #[must_use]
    pub const fn as_bytes(&self) -> &NtlmKey {
        &self.0
    }

    /// NTOWFv2 (MS-NLMP §3.3.2): `HMAC-MD5(NT hash, identity)`, the NTLMv2
    /// response key, where `identity_utf16le` is
    /// `UNICODE(Uppercase(user) ‖ domain)`, whose case mapping and encoding
    /// are the protocol layer's.
    #[must_use]
    pub fn response_key(&self, identity_utf16le: &[u8]) -> NtlmKey {
        hmac_md5(&self.0, &[identity_utf16le])
    }
}

impl Drop for NtHash {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl core::fmt::Debug for NtHash {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("NtHash(..)")
    }
}

/// Length of the fixed head of an NTLMv2 client challenge (MS-NLMP §2.2.2.7):
/// the two response types, reserved fields, the timestamp and the client's
/// own challenge, before its AV pairs.
pub const NTLMV2_BLOB_HEAD_LEN: usize = 28;

/// The AV id of an NTLMv2 client challenge's target name (MS-NLMP §2.2.2.1):
/// the service principal name the client meant to sign in to.
pub const AV_TARGET_NAME: u16 = 0x0009;

/// The AV id that ends a list of AV pairs.
pub const AV_EOL: u16 = 0x0000;

/// The AV pairs of `list`, each `(id, value)`, as a list of them lays them
/// out: an id, a length, the value, ended by [`AV_EOL`].
///
/// Yields `Err(())` once, and nothing after, for a list that runs past its
/// bytes or ends without its terminator; the caller refuses the whole list.
pub struct AvPairs<'a> {
    rest: Option<&'a [u8]>,
}

impl<'a> AvPairs<'a> {
    /// The pairs `list` holds.
    #[must_use]
    pub const fn of(list: &'a [u8]) -> Self {
        Self { rest: Some(list) }
    }
}

impl<'a> Iterator for AvPairs<'a> {
    type Item = Result<(u16, &'a [u8]), ()>;

    fn next(&mut self) -> Option<Self::Item> {
        let rest = self.rest.take()?;
        let (Some(&[id_lo, id_hi, len_lo, len_hi]), Some(body)) = (rest.get(..4), rest.get(4..))
        else {
            return Some(Err(()));
        };
        let id = u16::from_le_bytes([id_lo, id_hi]);
        let len = usize::from(u16::from_le_bytes([len_lo, len_hi]));
        if id == AV_EOL {
            return None;
        }
        let (Some(value), Some(after)) = (body.get(..len), body.get(len..)) else {
            return Some(Err(()));
        };
        self.rest = Some(after);
        Some(Ok((id, value)))
    }
}

/// What a verified NTLMv2 response proves: the session base key, and the
/// target name the client wrote into the response, as UTF-16LE, if it wrote
/// one. The key is erased when this is dropped and never shown.
pub struct Ntlmv2Verified<'b> {
    /// The session base key (MS-NLMP §3.3.2), the session's key absent key
    /// exchange.
    pub session_base_key: NtlmKey,
    /// The client's `MsvAvTargetName`, inside the proof's HMAC.
    pub target_name: Option<&'b [u8]>,
}

impl Drop for Ntlmv2Verified<'_> {
    fn drop(&mut self) {
        self.session_base_key.zeroize();
    }
}

impl core::fmt::Debug for Ntlmv2Verified<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Ntlmv2Verified")
            .field("target_name", &self.target_name)
            .finish_non_exhaustive()
    }
}

/// Verify an NTLMv2 response (MS-NLMP §3.3.2) under `response_key`: `proof`
/// is its `NTProofStr`, `blob` the client challenge after it, and
/// `server_challenge` the one the server issued. `None` for a wrong proof, or
/// for a blob that is not a client challenge or whose AV pairs are malformed
/// or name two targets.
///
/// The proof is compared in constant time, and the blob's AV pairs read only
/// once it has verified, so what is read is what the client signed.
#[must_use]
pub fn ntlmv2_verify<'b>(
    response_key: &NtlmKey,
    server_challenge: &[u8; 8],
    proof: &NtlmKey,
    blob: &'b [u8],
) -> Option<Ntlmv2Verified<'b>> {
    let pairs = match blob {
        [1, 1, ..] if blob.len() >= NTLMV2_BLOB_HEAD_LEN => &blob[NTLMV2_BLOB_HEAD_LEN..],
        _ => return None,
    };
    if !ntlm_hmac_verify(response_key, &[server_challenge, blob], proof) {
        return None;
    }
    let mut target_name = None;
    for pair in AvPairs::of(pairs) {
        match pair {
            Ok((AV_TARGET_NAME, value)) if target_name.replace(value).is_some() => return None,
            Ok(_) => {}
            Err(()) => return None,
        }
    }
    Some(Ntlmv2Verified {
        session_base_key: ntlm_hmac(response_key, &[proof]),
        target_name,
    })
}

/// Which way an NTLMSSP signature travels.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum NtlmDirection {
    /// Signed by the client, verified by the server.
    ClientToServer,
    /// Signed by the server, verified by the client.
    ServerToClient,
}

impl NtlmDirection {
    const fn magic(self) -> &'static [u8] {
        match self {
            Self::ClientToServer => b"session key to client-to-server signing key magic constant\0",
            Self::ServerToClient => b"session key to server-to-client signing key magic constant\0",
        }
    }
}

/// SIGNKEY (MS-NLMP §3.4.5.2): `MD5(exported session key ‖ magic)` for
/// `direction`.
#[must_use]
pub fn ntlm_signing_key(exported_session_key: &NtlmKey, direction: NtlmDirection) -> NtlmKey {
    let mut digest = Md5::new();
    digest.update(exported_session_key);
    digest.update(direction.magic());
    digest.finalize().into()
}

/// The checksum of an NTLMSSP message signature (MS-NLMP §3.4.4.2):
/// `HMAC-MD5(signing key, sequence ‖ message)[..8]`.
#[must_use]
pub fn ntlm_checksum(signing_key: &NtlmKey, sequence: u32, message: &[u8]) -> NtlmChecksum {
    let mut full = hmac_md5(signing_key, &[&sequence.to_le_bytes(), message]);
    let mut checksum = [0u8; NTLM_CHECKSUM_LEN];
    checksum.copy_from_slice(&full[..NTLM_CHECKSUM_LEN]);
    full.zeroize();
    checksum
}

/// Verify that `expected` is [`ntlm_checksum`] of `message` at `sequence`,
/// in constant time with respect to its contents.
#[must_use]
pub fn ntlm_checksum_verify(
    signing_key: &NtlmKey,
    sequence: u32,
    message: &[u8],
    expected: &NtlmChecksum,
) -> bool {
    ct_eq(&ntlm_checksum(signing_key, sequence, message), expected)
}

#[cfg(test)]
#[path = "ntlm_tests.rs"]
mod tests;
