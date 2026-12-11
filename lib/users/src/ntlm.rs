//! The NT-hash store (`plans/SHARING.md` §2.1): the accounts SMB sign-in is
//! on for and, once an account's password has been seen, the NT hash of that
//! password.
//!
//! # Format (`tairix-ntlm-v1`)
//!
//! Line one is exactly [`NTLM_FORMAT_HEADER`]; each further line is one
//! account, in ascending uid order, and every line ends in a newline:
//!
//! ```text
//! tairix-ntlm-v1
//! 1000:waiting
//! 1001:ready:a4f49c406510bdcab6824ee7c30fd852
//! ```
//!
//! Only the kernel writes the store, so [`NtlmStore::parse`] admits exactly
//! what [`NtlmStore::serialise`] writes and refuses anything else whole: a
//! store has one spelling.

use alloc::vec::Vec;
use core::fmt;

use tairix_abi::ntlm::NT_HASH_LEN;
use tairix_crypto::ntlm::NtHash;
use tairix_util::conf::Located;
use tairix_util::secret::WipedBuf;

use crate::password::unhex;
use crate::record::{parse_canonical_u32, Uid};
use crate::MAX_USERS;

/// The exact first line of every store.
pub const NTLM_FORMAT_HEADER: &str = "tairix-ntlm-v1";

const WAITING: &str = "waiting";
const READY: &str = "ready";

/// The longest record: a ten-digit uid, then `:ready:` and the hash in hex.
const MAX_NTLM_LINE_LEN: usize = 10 + 1 + READY.len() + 1 + 2 * NT_HASH_LEN;

/// Largest store, in bytes, the parser considers: the header and a record for
/// every account the user database may hold. A validation bound, not a
/// capacity.
pub const MAX_NTLM_LEN: usize = NTLM_FORMAT_HEADER.len() + 1 + MAX_USERS * (MAX_NTLM_LINE_LEN + 1);

/// Why a store text was refused, or could not be built.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NtlmStoreError {
    /// The text exceeds [`MAX_NTLM_LEN`].
    TooLong,
    /// The first line is not exactly [`NTLM_FORMAT_HEADER`].
    Header,
    /// A record is not one [`NtlmStore::serialise`] writes, or the text does
    /// not end in a newline.
    Record,
    /// A record's uid is not above the one before it.
    Order,
    /// More records than the user database holds accounts.
    TooMany,
    /// The heap could not hold the store or its text.
    OutOfMemory,
}

impl NtlmStoreError {
    /// Short, stable cause for an audit record.
    #[must_use]
    pub const fn cause(self) -> &'static str {
        match self {
            Self::TooLong => "too_long",
            Self::Header => "header",
            Self::Record => "record",
            Self::Order => "order",
            Self::TooMany => "too_many",
            Self::OutOfMemory => "out_of_memory",
        }
    }
}

impl fmt::Display for NtlmStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooLong => "NT-hash store exceeds the maximum length",
            Self::Header => "NT-hash store does not begin with the format header",
            Self::Record => "NT-hash store holds a malformed record",
            Self::Order => "NT-hash store records are not in ascending uid order",
            Self::TooMany => "NT-hash store holds more records than accounts",
            Self::OutOfMemory => "NT-hash store could not be held in memory",
        })
    }
}

/// Where an account's SMB sign-in stands in the store.
#[derive(Debug)]
pub enum NtlmStanding<'a> {
    /// On, waiting for the account's password to reach `login`.
    Waiting,
    /// On, with the NT hash of the account's current password.
    Ready(&'a NtHash),
}

/// One account's record.
#[derive(Debug)]
struct Entry {
    uid: Uid,
    /// `None` while waiting.
    hash: Option<NtHash>,
}

/// A parsed store, ordered by uid. Every hash it holds is erased when it is
/// dropped or replaced.
#[derive(Debug, Default)]
pub struct NtlmStore {
    entries: Vec<Entry>,
}

impl NtlmStore {
    /// An empty store: SMB sign-in off for every account.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Parse a whole store text.
    ///
    /// # Errors
    ///
    /// The first defect, at the 1-based line that raised it.
    pub fn parse(text: &[u8]) -> Result<Self, Located<NtlmStoreError>> {
        if text.len() > MAX_NTLM_LEN {
            return Err(Located::whole(NtlmStoreError::TooLong));
        }
        let Some(lines) = text.strip_suffix(b"\n") else {
            return Err(Located::whole(NtlmStoreError::Record));
        };
        let mut lines = lines.split(|&byte| byte == b'\n');
        if lines.next() != Some(NTLM_FORMAT_HEADER.as_bytes()) {
            return Err(Located::at(1, NtlmStoreError::Header));
        }
        let mut store = Self::new();
        for (index, line) in lines.enumerate() {
            let number = index + 2;
            let entry = decode_line(line).ok_or(Located::at(number, NtlmStoreError::Record))?;
            if store
                .entries
                .last()
                .is_some_and(|last| last.uid >= entry.uid)
            {
                return Err(Located::at(number, NtlmStoreError::Order));
            }
            store
                .push(entry)
                .map_err(|refused| Located::at(number, refused))?;
        }
        Ok(store)
    }

    /// The text [`Self::parse`] reads back to this store, in a buffer erased
    /// when it is dropped.
    ///
    /// # Errors
    ///
    /// [`NtlmStoreError::OutOfMemory`] when the text cannot be held.
    pub fn serialise(&self) -> Result<WipedBuf, NtlmStoreError> {
        let len = self
            .entries
            .iter()
            .fold(NTLM_FORMAT_HEADER.len() + 1, |len, entry| {
                len + line_len(entry) + 1
            });
        let mut text = WipedBuf::with_capacity(len).map_err(|_| NtlmStoreError::OutOfMemory)?;
        let out = text.extend_zeroed(len).ok_or(NtlmStoreError::OutOfMemory)?;
        let mut at = put(out, 0, NTLM_FORMAT_HEADER.as_bytes());
        at = put(out, at, b"\n");
        for entry in &self.entries {
            let uid = u64::from(entry.uid.0);
            let end = at + tairix_digits::decimal::significant(uid);
            if let Some(digits) = out.get_mut(at..end) {
                tairix_digits::decimal::fill(digits, uid);
            }
            at = put(out, end, b":");
            match &entry.hash {
                None => at = put(out, at, WAITING.as_bytes()),
                Some(hash) => {
                    at = put(out, at, READY.as_bytes());
                    at = put(out, at, b":");
                    for &byte in hash.as_bytes() {
                        at = put(out, at, &tairix_digits::hex::digits(byte));
                    }
                }
            }
            at = put(out, at, b"\n");
        }
        Ok(text)
    }

    /// A copy, its hashes copied into storage of their own.
    ///
    /// # Errors
    ///
    /// [`NtlmStoreError::OutOfMemory`] when the copy cannot be held.
    pub fn try_clone(&self) -> Result<Self, NtlmStoreError> {
        let mut copy = Vec::new();
        copy.try_reserve_exact(self.entries.len())
            .map_err(|_| NtlmStoreError::OutOfMemory)?;
        copy.extend(self.entries.iter().map(|entry| {
            Entry {
                uid: entry.uid,
                hash: entry
                    .hash
                    .as_ref()
                    .map(|hash| NtHash::from_bytes(*hash.as_bytes())),
            }
        }));
        Ok(Self { entries: copy })
    }

    /// Where `uid`'s sign-in stands, or `None` when it is off.
    #[must_use]
    pub fn standing(&self, uid: Uid) -> Option<NtlmStanding<'_>> {
        let entry = &self.entries[self.find(uid).ok()?];
        Some(match &entry.hash {
            None => NtlmStanding::Waiting,
            Some(hash) => NtlmStanding::Ready(hash),
        })
    }

    /// Every account the store holds, in uid order, with where it stands.
    pub fn entries(&self) -> impl Iterator<Item = (Uid, NtlmStanding<'_>)> {
        self.entries.iter().map(|entry| {
            (
                entry.uid,
                match &entry.hash {
                    None => NtlmStanding::Waiting,
                    Some(hash) => NtlmStanding::Ready(hash),
                },
            )
        })
    }

    /// How many accounts the store holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether SMB sign-in is off for every account.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Turn `uid`'s sign-in on, waiting for its password; one already on is
    /// left as it stands. Answers whether the store changed.
    ///
    /// # Errors
    ///
    /// [`NtlmStoreError::TooMany`] past one record per account the user
    /// database holds, or [`NtlmStoreError::OutOfMemory`].
    pub fn turn_on(&mut self, uid: Uid) -> Result<bool, NtlmStoreError> {
        let Err(at) = self.find(uid) else {
            return Ok(false);
        };
        if self.entries.len() >= MAX_USERS {
            return Err(NtlmStoreError::TooMany);
        }
        self.entries
            .try_reserve(1)
            .map_err(|_| NtlmStoreError::OutOfMemory)?;
        self.entries.insert(at, Entry { uid, hash: None });
        Ok(true)
    }

    /// Turn `uid`'s sign-in off, erasing its hash. Answers whether the store
    /// changed.
    pub fn turn_off(&mut self, uid: Uid) -> bool {
        self.find(uid)
            .map(|at| drop(self.entries.remove(at)))
            .is_ok()
    }

    /// Return `uid` to waiting, erasing the hash of a password it no longer
    /// has. Answers whether the store changed.
    pub fn forget_password(&mut self, uid: Uid) -> bool {
        self.find(uid)
            .ok()
            .and_then(|at| self.entries[at].hash.take())
            .is_some()
    }

    /// Keep `hash` for `uid`, which must be waiting. Answers whether it was.
    pub fn capture(&mut self, uid: Uid, hash: NtHash) -> bool {
        match self.find(uid) {
            Ok(at) if self.entries[at].hash.is_none() => {
                self.entries[at].hash = Some(hash);
                true
            }
            _ => false,
        }
    }

    /// Where `uid`'s record is, or where it would go.
    fn find(&self, uid: Uid) -> Result<usize, usize> {
        self.entries.binary_search_by_key(&uid, |entry| entry.uid)
    }

    /// Append a record parsed in order.
    fn push(&mut self, entry: Entry) -> Result<(), NtlmStoreError> {
        if self.entries.len() >= MAX_USERS {
            return Err(NtlmStoreError::TooMany);
        }
        self.entries
            .try_reserve(1)
            .map_err(|_| NtlmStoreError::OutOfMemory)?;
        self.entries.push(entry);
        Ok(())
    }
}

/// One record line, or `None` for any line [`NtlmStore::serialise`] would
/// not write.
fn decode_line(line: &[u8]) -> Option<Entry> {
    let line = core::str::from_utf8(line).ok()?;
    let mut fields = line.split(':');
    let uid = Uid(parse_canonical_u32(fields.next()?)?);
    let hash = match (fields.next()?, fields.next(), fields.next()) {
        (WAITING, None, None) => None,
        (READY, Some(hex), None) => Some(NtHash::from_bytes(unhex(hex).ok()?)),
        _ => return None,
    };
    Some(Entry { uid, hash })
}

/// The length of `entry`'s line, without its newline.
fn line_len(entry: &Entry) -> usize {
    tairix_digits::decimal::significant(u64::from(entry.uid.0))
        + 1
        + entry
            .hash
            .as_ref()
            .map_or(WAITING.len(), |_| READY.len() + 1 + 2 * NT_HASH_LEN)
}

/// Copy `bytes` into `out` at `at`, answering where the next write goes.
///
/// `out` was sized from the same lengths, so the slice is always in bounds.
fn put(out: &mut [u8], at: usize, bytes: &[u8]) -> usize {
    let end = at + bytes.len();
    if let Some(slot) = out.get_mut(at..end) {
        slot.copy_from_slice(bytes);
    }
    end
}

#[cfg(test)]
#[path = "ntlm_tests.rs"]
mod tests;
