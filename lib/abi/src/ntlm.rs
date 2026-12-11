//! The kernel's part in NTLMv2 sign-in (`plans/SHARING.md` §2): the request
//! the SMB server makes of [`crate::SyscallNumber::NTLM_VERIFY`] and the
//! account it is answered, and the lengths `login`'s offer of an NT hash
//! ([`crate::SyscallNumber::NTLM_CAPTURE`]) is made in.
//!
//! Every length below is a fixed validation bound on what an untrusted client
//! sent, not a capacity.

use crate::account::{MAX_SUPPLEMENTARY_GIDS, MAX_USERNAME_LEN};
use crate::le::{put_u16, put_u32, read_u16, read_u32};
use crate::Errno;

/// Length of every NTLM key, proof and HMAC-MD5 output, the NT hash among
/// them.
pub const NTLM_KEY_LEN: usize = 16;

/// Length of an NT hash.
pub const NT_HASH_LEN: usize = NTLM_KEY_LEN;

/// Length of the digest of a password record (SHA-256).
pub const PASSWORD_DIGEST_LEN: usize = 32;

/// Length of the challenge a server issues.
pub const SERVER_CHALLENGE_LEN: usize = 8;

/// The longest account name a request carries, as UTF-16LE: no account's
/// name is longer.
pub const NTLM_USER_MAX: usize = 2 * MAX_USERNAME_LEN;

/// The longest domain a request carries, as UTF-16LE: a DNS name's 253
/// characters, and room to spare.
pub const NTLM_DOMAIN_MAX: usize = 512;

/// The longest NTLMv2 client challenge a request carries: its fixed head and
/// the AV pairs a client echoes and adds.
pub const NTLM_BLOB_MAX: usize = 2048;

/// The longest target name an answer carries, as UTF-16LE.
pub const NTLM_TARGET_MAX: usize = 512;

/// Magic identifying an [`NtlmVerifyRequest`] (`"NTLV"` little-endian).
pub const NTLM_VERIFY_MAGIC: u32 = u32::from_le_bytes(*b"NTLV");

/// Version of the verification request.
pub const NTLM_VERIFY_VERSION: u16 = 1;

/// Fixed head of a request: magic, version, the three lengths, the
/// challenge and the proof.
const REQUEST_HEAD_LEN: usize = 4 + 2 + 2 + 2 + 2 + SERVER_CHALLENGE_LEN + NTLM_KEY_LEN;

/// The longest request.
pub const NTLM_VERIFY_REQUEST_MAX: usize =
    REQUEST_HEAD_LEN + NTLM_USER_MAX + NTLM_DOMAIN_MAX + NTLM_BLOB_MAX;

/// An NTLMv2 sign-in for the kernel to verify: what the client's
/// `AUTHENTICATE_MESSAGE` carried, and the challenge the server issued.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NtlmVerifyRequest<'a> {
    /// The account name the client sent, as UTF-16LE.
    pub user: &'a [u8],
    /// The domain the client sent, as UTF-16LE; it keys the response.
    pub domain: &'a [u8],
    /// The challenge the server issued on this connection.
    pub server_challenge: [u8; SERVER_CHALLENGE_LEN],
    /// The client's `NTProofStr`.
    pub proof: [u8; NTLM_KEY_LEN],
    /// The NTLMv2 client challenge after the proof.
    pub blob: &'a [u8],
}

impl<'a> NtlmVerifyRequest<'a> {
    /// Encode into `buf`, answering the bytes written.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for a field past its bound or a UTF-16LE
    /// field of odd length; [`Errno::BufferTooSmall`] for a short `buf`.
    pub fn encode(&self, buf: &mut [u8]) -> Result<usize, Errno> {
        let (user, domain, blob) = bounded(self.user, self.domain, self.blob)?;
        let len = REQUEST_HEAD_LEN + self.user.len() + self.domain.len() + self.blob.len();
        let out = buf.get_mut(..len).ok_or(Errno::BufferTooSmall)?;
        put_u32(out, 0, NTLM_VERIFY_MAGIC);
        put_u16(out, 4, NTLM_VERIFY_VERSION);
        put_u16(out, 6, user);
        put_u16(out, 8, domain);
        put_u16(out, 10, blob);
        out[12..20].copy_from_slice(&self.server_challenge);
        out[20..REQUEST_HEAD_LEN].copy_from_slice(&self.proof);
        let mut at = REQUEST_HEAD_LEN;
        for field in [self.user, self.domain, self.blob] {
            out[at..at + field.len()].copy_from_slice(field);
            at += field.len();
        }
        Ok(len)
    }

    /// Decode a request, refusing it whole on any defect.
    ///
    /// # Errors
    ///
    /// [`Errno::BadMagic`] for another magic, [`Errno::AbiVersionUnsupported`]
    /// for another version, and [`Errno::LengthOutOfRange`] for a field past
    /// its bound, a UTF-16LE field of odd length, or a length that is not the
    /// request's own.
    pub fn decode(bytes: &'a [u8]) -> Result<Self, Errno> {
        let head = bytes
            .get(..REQUEST_HEAD_LEN)
            .ok_or(Errno::LengthOutOfRange)?;
        if read_u32(head, 0) != NTLM_VERIFY_MAGIC {
            return Err(Errno::BadMagic);
        }
        if read_u16(head, 4) != NTLM_VERIFY_VERSION {
            return Err(Errno::AbiVersionUnsupported);
        }
        let user_len = usize::from(read_u16(head, 6));
        let domain_len = usize::from(read_u16(head, 8));
        let blob_len = usize::from(read_u16(head, 10));
        let body = &bytes[REQUEST_HEAD_LEN..];
        if body.len() != user_len + domain_len + blob_len {
            return Err(Errno::LengthOutOfRange);
        }
        let (user, rest) = body.split_at(user_len);
        let (domain, blob) = rest.split_at(domain_len);
        bounded(user, domain, blob)?;
        let mut server_challenge = [0u8; SERVER_CHALLENGE_LEN];
        server_challenge.copy_from_slice(&head[12..20]);
        let mut proof = [0u8; NTLM_KEY_LEN];
        proof.copy_from_slice(&head[20..REQUEST_HEAD_LEN]);
        Ok(Self {
            user,
            domain,
            server_challenge,
            proof,
            blob,
        })
    }
}

/// The three variable fields' lengths as the wire carries them, each checked
/// against its bound, and the two UTF-16LE ones against their unit.
fn bounded(user: &[u8], domain: &[u8], blob: &[u8]) -> Result<(u16, u16, u16), Errno> {
    let utf16 = |field: &[u8], max: usize| {
        if field.is_empty() || field.len() > max || !field.len().is_multiple_of(2) {
            return Err(Errno::LengthOutOfRange);
        }
        u16::try_from(field.len()).map_err(|_| Errno::LengthOutOfRange)
    };
    let user = utf16(user, NTLM_USER_MAX)?;
    let domain = if domain.is_empty() {
        0
    } else {
        utf16(domain, NTLM_DOMAIN_MAX)?
    };
    if blob.is_empty() || blob.len() > NTLM_BLOB_MAX {
        return Err(Errno::LengthOutOfRange);
    }
    let blob = u16::try_from(blob.len()).map_err(|_| Errno::LengthOutOfRange)?;
    Ok((user, domain, blob))
}

/// Fixed head of an answer: the uid, the gid, the group count, the target's
/// length and the session base key.
const ANSWER_HEAD_LEN: usize = 4 + 4 + 2 + 2 + NTLM_KEY_LEN;

/// The longest answer.
pub const NTLM_VERIFIED_MAX: usize = ANSWER_HEAD_LEN + 4 * MAX_SUPPLEMENTARY_GIDS + NTLM_TARGET_MAX;

/// A verified sign-in: the account it proved, the session's key, and the
/// target the client named.
///
/// The session key is a secret: whoever holds one erases it once the key has
/// gone where it is used, as a [`crate::secret::Secret`]'s holder does.
#[derive(Clone, Eq, PartialEq)]
pub struct NtlmVerified {
    /// The account's uid.
    pub uid: u32,
    /// Its primary group.
    pub gid: u32,
    groups: [u32; MAX_SUPPLEMENTARY_GIDS],
    group_count: usize,
    /// The session base key the proof established.
    pub session_base_key: [u8; NTLM_KEY_LEN],
    target: [u8; NTLM_TARGET_MAX],
    target_len: Option<usize>,
}

impl NtlmVerified {
    /// The answer for `uid` in `gid` and `groups`, keyed `session_base_key`,
    /// whose client named `target`.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for more groups than an account holds or a
    /// target past its bound.
    pub fn new(
        (uid, gid, groups): (u32, u32, &[u32]),
        session_base_key: [u8; NTLM_KEY_LEN],
        target: Option<&[u8]>,
    ) -> Result<Self, Errno> {
        let mut held = [0u32; MAX_SUPPLEMENTARY_GIDS];
        held.get_mut(..groups.len())
            .ok_or(Errno::LengthOutOfRange)?
            .copy_from_slice(groups);
        let mut name = [0u8; NTLM_TARGET_MAX];
        if let Some(target) = target {
            name.get_mut(..target.len())
                .ok_or(Errno::LengthOutOfRange)?
                .copy_from_slice(target);
        }
        Ok(Self {
            uid,
            gid,
            groups: held,
            group_count: groups.len(),
            session_base_key,
            target: name,
            target_len: target.map(<[u8]>::len),
        })
    }

    /// The account's supplementary groups.
    #[must_use]
    pub fn groups(&self) -> &[u32] {
        &self.groups[..self.group_count]
    }

    /// The target name the client signed, as UTF-16LE, if it named one.
    #[must_use]
    pub fn target_name(&self) -> Option<&[u8]> {
        self.target_len.map(|len| &self.target[..len])
    }

    /// Encode into `buf`, answering the bytes written.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] for a short `buf`.
    pub fn encode(&self, buf: &mut [u8]) -> Result<usize, Errno> {
        let target = self.target_name().unwrap_or_default();
        let len = ANSWER_HEAD_LEN + 4 * self.group_count + target.len();
        let out = buf.get_mut(..len).ok_or(Errno::BufferTooSmall)?;
        put_u32(out, 0, self.uid);
        put_u32(out, 4, self.gid);
        // Both within their bounds by construction, which are far below u16.
        #[allow(clippy::cast_possible_truncation)]
        {
            put_u16(out, 8, self.group_count as u16);
            put_u16(out, 10, self.target_len.map_or(u16::MAX, |len| len as u16));
        }
        out[12..ANSWER_HEAD_LEN].copy_from_slice(&self.session_base_key);
        let mut at = ANSWER_HEAD_LEN;
        for gid in self.groups() {
            put_u32(out, at, *gid);
            at += 4;
        }
        out[at..].copy_from_slice(target);
        Ok(len)
    }

    /// Decode an answer, refusing it whole on any defect.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for a count past its bound or a length that
    /// is not the answer's own.
    pub fn decode(bytes: &[u8]) -> Result<Self, Errno> {
        let head = bytes
            .get(..ANSWER_HEAD_LEN)
            .ok_or(Errno::LengthOutOfRange)?;
        let group_count = usize::from(read_u16(head, 8));
        let target_len = match read_u16(head, 10) {
            u16::MAX => None,
            len => Some(usize::from(len)),
        };
        if group_count > MAX_SUPPLEMENTARY_GIDS
            || target_len.is_some_and(|len| len > NTLM_TARGET_MAX)
            || bytes.len() != ANSWER_HEAD_LEN + 4 * group_count + target_len.unwrap_or(0)
        {
            return Err(Errno::LengthOutOfRange);
        }
        let mut groups = [0u32; MAX_SUPPLEMENTARY_GIDS];
        for (index, gid) in groups[..group_count].iter_mut().enumerate() {
            *gid = read_u32(bytes, ANSWER_HEAD_LEN + 4 * index);
        }
        let mut session_base_key = [0u8; NTLM_KEY_LEN];
        session_base_key.copy_from_slice(&head[12..ANSWER_HEAD_LEN]);
        let target = target_len.map(|len| &bytes[bytes.len() - len..]);
        Self::new(
            (read_u32(head, 0), read_u32(head, 4), &groups[..group_count]),
            session_base_key,
            target,
        )
    }
}

impl core::fmt::Debug for NtlmVerified {
    /// The session key is never shown.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("NtlmVerified")
            .field("uid", &self.uid)
            .field("gid", &self.gid)
            .field("groups", &self.groups())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
#[path = "ntlm_tests.rs"]
mod tests;
