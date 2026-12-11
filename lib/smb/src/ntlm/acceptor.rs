//! NTLMv2 (MS-NLMP), the acceptor: the `CHALLENGE_MESSAGE` a standalone
//! server answers a client's `NEGOTIATE_MESSAGE` with, the
//! `AUTHENTICATE_MESSAGE` read into what the kernel verifies, and — once the
//! kernel has answered the session base key the proof established — the MIC
//! checked and the session key yielded.
//!
//! The acceptor never holds an NT hash: the proof is the kernel's to check.
//! What it checks itself is everything the proof does not cover — the MIC
//! binding the three messages together, and that the client asked for nothing
//! weaker than NTLMv2 with extended session security and no key exchange.

use alloc::vec::Vec;

use tairix_crypto::ct_eq;
use tairix_crypto::ntlm::{ntlm_checksum, ntlm_signing_key, NtlmDirection, NtlmKey};

use super::{
    av, av_pairs, flag, message_integrity, payload_field, AUTHENTICATE, AUTHENTICATE_FIXED,
    AV_FLAG_MIC, CHALLENGE, MIC, NEGOTIATE, SIGNATURE, SIGNATURE_LEN, VERSION,
};
use crate::wire::{owned, utf16le, utf16le_len, Encoder, Reader};
use crate::SmbError;

/// `NTLMSSP_TARGET_TYPE_SERVER`: the challenge names a server, not a domain.
const TARGET_TYPE_SERVER: u32 = 0x0002_0000;

/// What a standalone server's challenge agrees to: everything NTLMv2 needs,
/// and no key exchange.
pub const CHALLENGE_FLAGS: u32 = flag::UNICODE
    | flag::REQUEST_TARGET
    | flag::SIGN
    | flag::NTLM
    | flag::ALWAYS_SIGN
    | TARGET_TYPE_SERVER
    | flag::EXTENDED_SESSION_SECURITY
    | flag::TARGET_INFO
    | flag::VERSION
    | flag::KEY_128;

/// What a client must ask for, and its `AUTHENTICATE_MESSAGE` carry of the
/// agreement: Unicode names, and the extended session security the MIC and
/// the mechListMIC are keyed by. Every NTLMv2 client asks for both.
const REQUIRED: u32 = flag::UNICODE | flag::EXTENDED_SESSION_SECURITY;

/// `NTLMSSP_NEGOTIATE_KEY_EXCH`, which the challenge never offers.
const KEY_EXCH: u32 = 0x4000_0000;

/// `NTLMSSP_NEGOTIATE_ANONYMOUS`.
const ANONYMOUS: u32 = 0x0000_0800;

/// `AV_PAIR` ids only a challenge carries.
const AV_NB_COMPUTER: u16 = 0x0001;
const AV_NB_DOMAIN: u16 = 0x0002;
const AV_DNS_COMPUTER: u16 = 0x0003;
const AV_DNS_DOMAIN: u16 = 0x0004;

/// Where a `CHALLENGE_MESSAGE`'s payload starts.
const CHALLENGE_FIXED: usize = 56;

/// The longest `NEGOTIATE_MESSAGE` read: its fixed part, the two empty or
/// short OEM fields some clients fill, and room to spare.
const MAX_NEGOTIATE: usize = 1024;

/// An NTLMv2 response's fixed head, before its target information: the proof,
/// the two version bytes, six reserved, the time, the client challenge and
/// four reserved.
const RESPONSE_HEAD: usize = 16 + 28;

/// How a server names itself in its challenge.
#[derive(Copy, Clone, Debug)]
pub struct ServerNames<'a> {
    /// Its NetBIOS name, the challenge's target.
    pub netbios: &'a str,
    /// The NetBIOS name of its workgroup.
    pub workgroup: &'a str,
    /// Its DNS name.
    pub dns: &'a str,
}

/// A client's `NEGOTIATE_MESSAGE`, read and found acceptable, awaiting the
/// challenge it is answered with.
#[derive(Debug)]
pub struct Negotiate {
    message: Vec<u8>,
}

impl Negotiate {
    /// Read `message`.
    ///
    /// # Errors
    ///
    /// [`SmbError::Malformed`] for a message that is not a `NEGOTIATE_MESSAGE`
    /// or one asking for less than Unicode and extended session security;
    /// [`SmbError::TooLarge`] for one past any NTLM client's size.
    pub fn read(message: &[u8]) -> Result<Self, SmbError> {
        if message.len() > MAX_NEGOTIATE {
            return Err(SmbError::TooLarge);
        }
        let mut r = Reader::new(message);
        if r.array::<8>()? != SIGNATURE || r.u32()? != NEGOTIATE {
            return Err(SmbError::Malformed);
        }
        if r.u32()? & REQUIRED != REQUIRED {
            return Err(SmbError::Malformed);
        }
        Ok(Self {
            message: owned(message)?,
        })
    }

    /// Answer it with a challenge of `server_challenge`, stamped `filetime`.
    ///
    /// # Errors
    ///
    /// [`SmbError::OutOfMemory`] where the challenge cannot be made.
    pub fn challenge(
        self,
        server_challenge: [u8; 8],
        names: &ServerNames<'_>,
        filetime: u64,
    ) -> Result<Acceptor, SmbError> {
        let target_info = target_info(names, filetime)?;
        let challenge = challenge_message(
            CHALLENGE_FLAGS,
            server_challenge,
            names.netbios,
            &target_info,
        )?;
        Ok(Acceptor {
            negotiate: self.message,
            challenge,
            server_challenge,
        })
    }
}

/// One NTLM exchange, server side: what the MIC is computed over.
#[derive(Debug)]
pub struct Acceptor {
    negotiate: Vec<u8>,
    challenge: Vec<u8>,
    server_challenge: [u8; 8],
}

impl Acceptor {
    /// The `CHALLENGE_MESSAGE` to send.
    #[must_use]
    pub fn challenge_message(&self) -> &[u8] {
        &self.challenge
    }

    /// The challenge issued, which the kernel verifies the proof against.
    #[must_use]
    pub const fn server_challenge(&self) -> [u8; 8] {
        self.server_challenge
    }

    /// Check the MIC of `authenticate` under the session base key the kernel
    /// verified its proof to establish, and yield the session key: with no
    /// key exchange, the session base key itself.
    ///
    /// # Errors
    ///
    /// [`SmbError::Integrity`] for a MIC that does not verify.
    pub fn conclude(
        &self,
        authenticate: &Authenticate<'_>,
        session_base_key: &NtlmKey,
    ) -> Result<NtlmKey, SmbError> {
        let expected = message_integrity(
            session_base_key,
            &self.negotiate,
            &self.challenge,
            authenticate.message,
        )?;
        if !ct_eq(&expected, &authenticate.message[MIC]) {
            return Err(SmbError::Integrity);
        }
        Ok(*session_base_key)
    }
}

/// What a server reads of an `AUTHENTICATE_MESSAGE`: the pieces the kernel
/// verifies, and the service the client meant to reach.
#[derive(Copy, Clone, Debug)]
pub struct Authenticate<'a> {
    message: &'a [u8],
    /// The account name as sent, UTF-16LE.
    pub user: &'a [u8],
    /// The domain as sent, UTF-16LE; it keys the response.
    pub domain: &'a [u8],
    /// The client's `NTProofStr`.
    pub proof: [u8; 16],
    /// The NTLMv2 client challenge after the proof.
    pub blob: &'a [u8],
    /// The `MsvAvTargetName` the client bound its response to, UTF-16LE, where
    /// it named one.
    pub target: Option<&'a [u8]>,
}

impl<'a> Authenticate<'a> {
    /// Read `message`, refusing anything but an NTLMv2 response with a MIC,
    /// extended session security and no key exchange, from a named account.
    ///
    /// # Errors
    ///
    /// [`SmbError::Malformed`] for a message breaking those rules or the
    /// format; [`SmbError::Refused`] is never answered — a weaker sign-in is
    /// malformed to a server that offered nothing weaker.
    pub fn read(message: &'a [u8]) -> Result<Self, SmbError> {
        let mut r = Reader::new(message);
        if r.array::<8>()? != SIGNATURE || r.u32()? != AUTHENTICATE {
            return Err(SmbError::Malformed);
        }
        let lm = payload_field(message, &mut r)?;
        let nt = payload_field(message, &mut r)?;
        let domain = payload_field(message, &mut r)?;
        let user = payload_field(message, &mut r)?;
        payload_field(message, &mut r)?;
        let exchanged_key = payload_field(message, &mut r)?;
        let flags = r.u32()?;
        let weak = flags & REQUIRED != REQUIRED
            || flags & (KEY_EXCH | ANONYMOUS) != 0
            || !exchanged_key.is_empty()
            || lm.iter().any(|&byte| byte != 0);
        if weak || user.is_empty() || nt.len() < RESPONSE_HEAD + 4 {
            return Err(SmbError::Malformed);
        }
        // A MIC needs the VERSION field before it, so the payload starts past
        // both.
        if message.len() < AUTHENTICATE_FIXED {
            return Err(SmbError::Malformed);
        }
        let (proof, blob) = nt.split_at(16);
        if blob[..2] != [1, 1] {
            return Err(SmbError::Malformed);
        }
        let pairs = av_pairs(&blob[28..blob.len() - 4])?;
        let value = |id: u16| {
            pairs
                .iter()
                .find(|(pair, _)| *pair == id)
                .map(|(_, value)| *value)
        };
        let av_flags = value(av::FLAGS)
            .map(|bytes| <[u8; 4]>::try_from(bytes).map(u32::from_le_bytes))
            .transpose()
            .map_err(|_| SmbError::Malformed)?;
        if av_flags.is_none_or(|flags| flags & AV_FLAG_MIC == 0) {
            return Err(SmbError::Malformed);
        }
        if value(av::CHANNEL_BINDINGS).is_some_and(|bindings| bindings.iter().any(|&b| b != 0)) {
            return Err(SmbError::Malformed);
        }
        let mut proof_bytes = [0u8; 16];
        proof_bytes.copy_from_slice(proof);
        Ok(Self {
            message,
            user,
            domain,
            proof: proof_bytes,
            blob,
            target: value(av::TARGET_NAME).filter(|name| !name.is_empty()),
        })
    }
}

/// The NTLMSSP signature over `data` at `sequence` under `signing_key`: the
/// form a mechListMIC takes with no key exchange.
#[must_use]
pub fn signature(signing_key: &NtlmKey, sequence: u32, data: &[u8]) -> [u8; SIGNATURE_LEN] {
    let mut out = [0u8; SIGNATURE_LEN];
    out[..4].copy_from_slice(&1u32.to_le_bytes());
    out[4..12].copy_from_slice(&ntlm_checksum(signing_key, sequence, data));
    out[12..].copy_from_slice(&sequence.to_le_bytes());
    out
}

/// Whether `mic` is the client's mechListMIC over `mech_types` under the
/// session key, and the server's own in answer.
///
/// # Errors
///
/// [`SmbError::Integrity`] for a mechListMIC that does not verify.
pub fn mech_list_mics(
    session_key: &NtlmKey,
    mech_types: &[u8],
    mic: &[u8],
) -> Result<[u8; SIGNATURE_LEN], SmbError> {
    let client = ntlm_signing_key(session_key, NtlmDirection::ClientToServer);
    if !ct_eq(&signature(&client, 0, mech_types), mic) {
        return Err(SmbError::Integrity);
    }
    let server = ntlm_signing_key(session_key, NtlmDirection::ServerToClient);
    Ok(signature(&server, 0, mech_types))
}

/// The target information a challenge from `names` carries, stamped
/// `filetime`.
fn target_info(names: &ServerNames<'_>, filetime: u64) -> Result<Vec<u8>, SmbError> {
    let mut info = Encoder::new();
    for (id, text) in [
        (AV_NB_DOMAIN, names.workgroup),
        (AV_NB_COMPUTER, names.netbios),
        (AV_DNS_DOMAIN, names.dns),
        (AV_DNS_COMPUTER, names.dns),
    ] {
        info.u16(id);
        let len = info.u16_of(utf16le_len(text));
        info.u16(len);
        utf16le(text, &mut info);
    }
    info.u16(av::TIMESTAMP);
    info.u16(8);
    info.u64(filetime);
    info.u16(av::EOL);
    info.u16(0);
    info.finish()
}

/// A `CHALLENGE_MESSAGE` agreeing to `flags`, naming `target_name` and
/// carrying `target_info` as given.
pub(crate) fn challenge_message(
    flags: u32,
    server_challenge: [u8; 8],
    target_name: &str,
    target_info: &[u8],
) -> Result<Vec<u8>, SmbError> {
    let name_len = utf16le_len(target_name);
    let mut enc = Encoder::new();
    enc.bytes(&SIGNATURE);
    enc.u32(CHALLENGE);
    let len = enc.u16_of(name_len);
    enc.u16(len);
    enc.u16(len);
    let offset = enc.u32_of(CHALLENGE_FIXED);
    enc.u32(offset);
    enc.u32(flags);
    enc.bytes(&server_challenge);
    enc.zeros(8);
    let len = enc.u16_of(target_info.len());
    enc.u16(len);
    enc.u16(len);
    let offset = enc.u32_of(CHALLENGE_FIXED + name_len);
    enc.u32(offset);
    enc.bytes(&VERSION);
    utf16le(target_name, &mut enc);
    enc.bytes(target_info);
    enc.finish()
}

#[cfg(test)]
#[path = "acceptor_tests.rs"]
mod tests;
