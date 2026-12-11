//! The stored password record: `pbkdf2-sha256$<iterations>$<salt>$<hash>`.
//!
//! A [`PasswordRecord`] is the only secret-bearing field of a user record.
//! It never stores the password itself: only the PBKDF2-HMAC-SHA256 hash
//! (`lib/crypto`), the per-record random salt, and the
//! iteration cost. Decoding is fail-closed: a record with
//! the wrong scheme tag, an out-of-range cost, or a salt/hash of the wrong
//! width yields no record. Verification is constant-time with respect to the
//! stored hash.

use core::fmt;
use core::num::NonZeroU32;

use alloc::string::String;

use tairix_crypto::{
    pbkdf2_sha256, pbkdf2_sha256_verify, PasswordHash, Sha256Digest, Sha256Stream,
    PASSWORD_HASH_LEN,
};
use tairix_util::fallible::written;
use tairix_util::secret::wipe;

use crate::ParseError;

// The digest a capture is bound by crosses the kernel boundary at the ABI's
// length.
const _: () = assert!(tairix_crypto::SHA256_OUTPUT_LEN == tairix_abi::ntlm::PASSWORD_DIGEST_LEN);

/// Scheme tag every `users-v1` password record begins with. Exactly one
/// scheme exists; an unknown tag is rejected, never guessed at.
pub const PASSWORD_SCHEME: &str = "pbkdf2-sha256";

/// Length, in bytes, of the per-record random salt.
pub const SALT_LEN: usize = 16;

/// A per-record random salt as raw bytes.
pub type Salt = [u8; SALT_LEN];

/// Inclusive PBKDF2 iteration bounds a record may carry. A cost below the
/// floor would make offline guessing cheap; one above the ceiling is a
/// denial-of-service on every login attempt. Both are validation
/// bounds, fixed by policy, not capacities.
pub const MIN_ITERATIONS: u32 = 1_000;
/// See [`MIN_ITERATIONS`].
pub const MAX_ITERATIONS: u32 = 10_000_000;

/// Default PBKDF2 cost for a newly set password (OWASP's 2023 floor for
/// PBKDF2-HMAC-SHA256).
pub const DEFAULT_ITERATIONS: u32 = 600_000;

/// The one password bound every prompt and wire shares.
pub use tairix_abi::account::MAX_PASSWORD_LEN;

/// A decoded, validated stored-password record.
#[derive(Clone, Eq, PartialEq)]
pub struct PasswordRecord {
    iterations: NonZeroU32,
    salt: Salt,
    hash: PasswordHash,
}

impl fmt::Debug for PasswordRecord {
    /// Redacted: the salt and hash are a credential verifier, so they never
    /// reach a log or a panic message.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordRecord")
            .field("iterations", &self.iterations)
            .finish_non_exhaustive()
    }
}

impl Drop for PasswordRecord {
    fn drop(&mut self) {
        wipe(&mut self.salt);
        wipe(&mut self.hash);
    }
}

impl PasswordRecord {
    /// Build a record by hashing `password` under a caller-supplied random
    /// `salt` and `iterations` cost.
    ///
    /// The caller draws `salt` from its platform entropy source; this crate
    /// stays deterministic and `no_std`. The password bytes are read once,
    /// hashed, and never stored.
    ///
    /// # Errors
    ///
    /// [`ParseError::PasswordRecord`] if `iterations` is outside
    /// [`MIN_ITERATIONS`]`..=`[`MAX_ITERATIONS`] or `password` exceeds
    /// [`MAX_PASSWORD_LEN`].
    pub fn new(password: &[u8], salt: Salt, iterations: u32) -> Result<Self, ParseError> {
        if password.len() > MAX_PASSWORD_LEN {
            return Err(ParseError::PasswordRecord);
        }
        let iterations = checked_iterations(iterations)?;
        Ok(Self {
            iterations,
            salt,
            hash: pbkdf2_sha256(password, &salt, iterations),
        })
    }

    /// Decode a record from its stored `pbkdf2-sha256$…` text form.
    ///
    /// # Errors
    ///
    /// [`ParseError::PasswordRecord`] on an unknown scheme tag, a malformed
    /// or out-of-range iteration count, or a salt/hash that is not exactly
    /// the expected width of lowercase hex.
    pub fn decode(text: &str) -> Result<Self, ParseError> {
        let mut fields = text.split('$');
        let scheme = fields.next().ok_or(ParseError::PasswordRecord)?;
        let iterations = fields.next().ok_or(ParseError::PasswordRecord)?;
        let salt = fields.next().ok_or(ParseError::PasswordRecord)?;
        let hash = fields.next().ok_or(ParseError::PasswordRecord)?;
        if fields.next().is_some() || scheme != PASSWORD_SCHEME {
            return Err(ParseError::PasswordRecord);
        }

        let iterations = iterations
            .parse::<u32>()
            .ok()
            .ok_or(ParseError::PasswordRecord)
            .and_then(checked_iterations)?;
        Ok(Self {
            iterations,
            salt: unhex::<SALT_LEN>(salt)?,
            hash: unhex::<PASSWORD_HASH_LEN>(hash)?,
        })
    }

    /// Encode the record into the stored text form [`Self::decode`] accepts.
    ///
    /// # Errors
    ///
    /// [`ParseError::OutOfMemory`] when the text cannot be held.
    pub fn encode(&self) -> Result<String, ParseError> {
        written(|out| self.write(out)).ok_or(ParseError::OutOfMemory)
    }

    /// Write the stored text form to `out`.
    fn write(&self, out: &mut dyn fmt::Write) -> fmt::Result {
        write!(out, "{}${}$", PASSWORD_SCHEME, self.iterations)?;
        write_hex(out, &self.salt)?;
        out.write_char('$')?;
        write_hex(out, &self.hash)
    }

    /// Verify an offered `password` against this record, in constant time
    /// with respect to the stored hash.
    ///
    /// An over-long password is rejected without deriving anything.
    #[must_use]
    pub fn verify(&self, password: &[u8]) -> bool {
        if password.len() > MAX_PASSWORD_LEN {
            return false;
        }
        pbkdf2_sha256_verify(password, &self.salt, self.iterations, &self.hash)
    }

    /// The record's PBKDF2 iteration cost.
    #[must_use]
    pub fn iterations(&self) -> u32 {
        self.iterations.get()
    }

    /// SHA-256 over the record — its cost, salt and hash: what ties something
    /// derived from a password this record accepted to this very record, so
    /// one replaced since cannot be matched by it.
    #[must_use]
    pub fn digest(&self) -> Sha256Digest {
        let mut stream = Sha256Stream::new();
        stream.update(PASSWORD_SCHEME.as_bytes());
        stream.update(&self.iterations.get().to_le_bytes());
        stream.update(&self.salt);
        stream.update(&self.hash);
        stream.finalize()
    }
}

/// The stored spelling of "this account has no password and never
/// authenticates" — the principled `*` of `/etc/shadow`. It can never
/// collide with a real record, which always begins with
/// [`PASSWORD_SCHEME`].
pub const NO_PASSWORD_MARKER: &str = "*";

/// What the password field of a user record stores: a real, verifiable
/// [`PasswordRecord`], or the explicit typed statement that the account
/// has no password and can never authenticate.
///
/// A system or service account carries [`Self::NeverAuthenticates`]
/// rather than a random throwaway hash: a hash that "should" never match
/// is a lie waiting to be brute-forced or misread, while the typed marker
/// is structurally incapable of verifying anything —
/// [`Self::verify`] is unconditionally `false` for it, fail closed by
/// construction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StoredPassword {
    /// A real salted PBKDF2 record an interactive account authenticates
    /// against.
    Password(PasswordRecord),
    /// No password exists and none will ever verify (stored as
    /// [`NO_PASSWORD_MARKER`]).
    NeverAuthenticates,
}

impl StoredPassword {
    /// Decode the password field of a user record: the
    /// [`NO_PASSWORD_MARKER`], or a full [`PasswordRecord`].
    ///
    /// # Errors
    ///
    /// [`ParseError::PasswordRecord`] for anything that is neither.
    pub fn decode(text: &str) -> Result<Self, ParseError> {
        if text == NO_PASSWORD_MARKER {
            return Ok(Self::NeverAuthenticates);
        }
        PasswordRecord::decode(text).map(Self::Password)
    }

    /// Write the stored text form [`Self::decode`] accepts to `out`.
    pub(crate) fn write(&self, out: &mut dyn fmt::Write) -> fmt::Result {
        match self {
            Self::Password(record) => record.write(out),
            Self::NeverAuthenticates => out.write_str(NO_PASSWORD_MARKER),
        }
    }

    /// Verify an offered `password`: constant-time against a real record,
    /// unconditionally `false` for [`Self::NeverAuthenticates`] (the
    /// caller equalises the timing of that refusal; see
    /// `UsersDb::authenticate`).
    #[must_use]
    pub fn verify(&self, password: &[u8]) -> bool {
        match self {
            Self::Password(record) => record.verify(password),
            Self::NeverAuthenticates => false,
        }
    }

    /// The PBKDF2 cost of a real record, or [`None`] for the marker.
    #[must_use]
    pub fn iterations(&self) -> Option<u32> {
        match self {
            Self::Password(record) => Some(record.iterations()),
            Self::NeverAuthenticates => None,
        }
    }
}

/// Validate an iteration count into the accepted [`NonZeroU32`] range.
fn checked_iterations(iterations: u32) -> Result<NonZeroU32, ParseError> {
    if !(MIN_ITERATIONS..=MAX_ITERATIONS).contains(&iterations) {
        return Err(ParseError::PasswordRecord);
    }
    NonZeroU32::new(iterations).ok_or(ParseError::PasswordRecord)
}

/// Decode exactly `N` bytes of lowercase hex, rejecting anything else.
pub(crate) fn unhex<const N: usize>(text: &str) -> Result<[u8; N], ParseError> {
    let bytes = text.as_bytes();
    if bytes.len() != 2 * N {
        return Err(ParseError::PasswordRecord);
    }
    let mut out = [0u8; N];
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = hex_value(bytes[2 * i])?;
        let lo = hex_value(bytes[2 * i + 1])?;
        *slot = (hi << 4) | lo;
    }
    Ok(out)
}

/// One lowercase hex digit's value; uppercase is rejected so each record has
/// exactly one valid spelling.
fn hex_value(byte: u8) -> Result<u8, ParseError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(ParseError::PasswordRecord),
    }
}

/// Write `bytes` to `out` as lowercase hex.
fn write_hex(out: &mut dyn fmt::Write, bytes: &[u8]) -> fmt::Result {
    for &byte in bytes {
        for digit in tairix_digits::hex::digits(byte) {
            out.write_char(char::from(digit))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{PasswordRecord, Salt, MAX_PASSWORD_LEN, MIN_ITERATIONS};
    use crate::ParseError;

    use alloc::string::String;
    use alloc::vec;

    const SALT: Salt = [0xA5; 16];

    fn record() -> PasswordRecord {
        PasswordRecord::new(b"byron", SALT, MIN_ITERATIONS).expect("valid record")
    }

    #[test]
    fn a_record_s_debug_shows_its_cost_and_never_its_salt_or_hash() {
        assert_eq!(
            alloc::format!("{:?}", record()),
            alloc::format!("PasswordRecord {{ iterations: {MIN_ITERATIONS}, .. }}")
        );
    }

    #[test]
    fn a_records_digest_is_its_own_and_moves_with_any_part_of_it() {
        let held = record();
        assert_eq!(
            held.digest(),
            record().digest(),
            "the same record, the same digest"
        );
        let other_password = PasswordRecord::new(b"ada", SALT, MIN_ITERATIONS).expect("valid");
        let other_salt = PasswordRecord::new(b"byron", [0x5A; 16], MIN_ITERATIONS).expect("valid");
        let other_cost = PasswordRecord::new(b"byron", SALT, MIN_ITERATIONS + 1).expect("valid");
        for other in [other_password, other_salt, other_cost] {
            assert_ne!(held.digest(), other.digest());
        }
    }

    #[test]
    fn a_record_erases_its_salt_and_hash_when_dropped() {
        assert!(core::mem::needs_drop::<PasswordRecord>());
    }

    #[test]
    fn encode_decode_round_trips() {
        let original = record();
        let text = original.encode().expect("encodes");
        assert!(text.starts_with("pbkdf2-sha256$1000$a5a5"));
        assert_eq!(PasswordRecord::decode(&text), Ok(original));
    }

    #[test]
    fn verify_accepts_the_password_and_rejects_others() {
        let record = record();
        assert!(record.verify(b"byron"));
        assert!(!record.verify(b"Byron"));
        assert!(!record.verify(b""));
    }

    #[test]
    fn an_oversized_password_is_rejected_everywhere() {
        let long = vec![b'x'; MAX_PASSWORD_LEN + 1];
        assert_eq!(
            PasswordRecord::new(&long, SALT, MIN_ITERATIONS),
            Err(ParseError::PasswordRecord)
        );
        assert!(!record().verify(&long));
    }

    #[test]
    fn iteration_bounds_are_enforced() {
        assert_eq!(
            PasswordRecord::new(b"x", SALT, MIN_ITERATIONS - 1),
            Err(ParseError::PasswordRecord)
        );
        assert_eq!(
            PasswordRecord::new(b"x", SALT, super::MAX_ITERATIONS + 1),
            Err(ParseError::PasswordRecord)
        );
        assert_eq!(
            PasswordRecord::new(b"x", SALT, 0),
            Err(ParseError::PasswordRecord)
        );
    }

    #[test]
    fn malformed_stored_records_are_rejected() {
        let good = record().encode().expect("encodes");
        for bad in [
            String::new(),
            String::from("pbkdf2-sha256"),
            String::from("pbkdf2-sha256$1000$aa"),
            good.replace("pbkdf2-sha256", "scrypt"),
            good.replace("1000", "0"),
            good.replace("1000", "999"),
            good.replace("1000", "10000001"),
            good.replace("1000", "ten"),
            good.replacen("a5", "A5", 1),
            good.clone() + "$extra",
            good.clone() + "ff",
        ] {
            assert_eq!(
                PasswordRecord::decode(&bad),
                Err(ParseError::PasswordRecord),
                "accepted: {bad}"
            );
        }
    }

    #[test]
    fn distinct_salts_yield_distinct_hashes() {
        let a = PasswordRecord::new(b"byron", [0x01; 16], MIN_ITERATIONS).expect("valid");
        let b = PasswordRecord::new(b"byron", [0x02; 16], MIN_ITERATIONS).expect("valid");
        assert_ne!(a.encode().expect("encodes"), b.encode().expect("encodes"));
    }
}
