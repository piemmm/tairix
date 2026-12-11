//! What every open of one file shares, whichever session holds it: the
//! sharing modes its opens were admitted under, the byte-range locks they
//! hold, and the lock requests waiting, with Windows' semantics as MS-FSA
//! states them (§2.1.4.10 conflicts, §2.1.5.1.2.2 sharing, §2.1.5.8 lock,
//! §2.1.5.9 unlock).
//!
//! The holder keys each file by its identity, so two names for one file share
//! one entry, and numbers each open and each waiting request itself. Locks are
//! advisory to everything outside the table: they bind the opens admitted to
//! it, through the checks its holder makes before each read and write.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;
use core::hash::Hash;

use tairix_collections::HashMap;
use tairix_hash::{BuildFastHash, BuildSipHash13, HashSeed};

use super::op::LockRange;
use crate::file::create::{Access, ShareAccess};
use crate::status::NtStatus;

/// The holder's number for an open, unique within one table.
pub type OpenId = u64;

/// The holder's number for a lock request that waits.
pub type WaitId = u64;

/// Locks one open may hold at once: a fixed bound on what one client may make
/// the server keep, refused past.
pub const MAX_LOCKS_PER_OPEN: usize = 4096;

/// The access sharing is decided over: reading or executing, writing or
/// appending, and deleting.
const READS: Access = Access::READ_DATA.with(Access::EXECUTE);
const WRITES: Access = Access::WRITE_DATA.with(Access::APPEND_DATA);
const SHARED_ACCESS: Access = READS.with(WRITES).with(Access::DELETE);

/// How a waiting lock request ended.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Settled {
    /// The request.
    pub id: WaitId,
    /// Granted; `STATUS_CANCELLED` once cancelled or its open closed; or
    /// `STATUS_INSUFFICIENT_RESOURCES` where its open came to hold
    /// [`MAX_LOCKS_PER_OPEN`] meanwhile.
    pub result: Result<(), NtStatus>,
}

/// What a lock request came to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Locked {
    /// Every range is locked.
    Granted,
    /// The one range waits for the locks in its way to go.
    Waiting,
}

#[derive(Copy, Clone, Debug)]
struct Admitted<K> {
    key: K,
    access: Access,
    share: ShareAccess,
    directory: bool,
    locks: usize,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Lock {
    offset: u64,
    length: u64,
    exclusive: bool,
    owner: OpenId,
}

#[derive(Copy, Clone, Debug)]
struct Waiting {
    id: WaitId,
    owner: OpenId,
    range: LockRange,
}

#[derive(Debug, Default)]
struct Stream {
    opens: Vec<OpenId>,
    /// Keyed by offset, then by the table's sequence, so equal offsets keep
    /// apart.
    locks: BTreeMap<(u64, u64), Lock>,
    /// No held lock is longer: how far before a range a lock overlapping it
    /// can start.
    widest: u64,
    waiting: VecDeque<Waiting>,
    delete_pending: bool,
}

impl Stream {
    fn is_unused(&self) -> bool {
        self.opens.is_empty() && self.locks.is_empty() && self.waiting.is_empty()
    }

    /// The locks that may overlap `offset`/`length`: those starting no
    /// further before it than the widest lock is long.
    fn candidates(&self, offset: u64, length: u64) -> impl Iterator<Item = &Lock> {
        let last = last_byte(offset, length);
        let first = offset.saturating_sub(self.widest.saturating_sub(1));
        (first <= last)
            .then(|| self.locks.range((first, 0)..=(last, u64::MAX)))
            .into_iter()
            .flatten()
            .map(|(_, lock)| lock)
    }

    /// MS-FSA §2.1.4.10: whether access to the range by `owner`, with
    /// exclusive intent or not, for a lock or for I/O, conflicts with a lock.
    fn conflicts(
        &self,
        owner: OpenId,
        offset: u64,
        length: u64,
        exclusive: bool,
        lock_intent: bool,
    ) -> bool {
        if offset == 0 && length == 0 {
            return false;
        }
        self.candidates(offset, length).any(|lock| {
            overlaps(lock, offset, length)
                && if lock.exclusive {
                    lock.owner != owner || (exclusive && lock_intent)
                } else {
                    exclusive
                }
        })
    }

    fn insert(&mut self, sequence: u64, lock: Lock) {
        self.widest = self.widest.max(lock.length);
        self.locks.insert((lock.offset, sequence), lock);
    }

    fn remove(&mut self, key: (u64, u64)) {
        if let Some(gone) = self.locks.remove(&key) {
            if gone.length == self.widest {
                self.widest = self
                    .locks
                    .values()
                    .map(|lock| lock.length)
                    .max()
                    .unwrap_or(0);
            }
        }
    }
}

/// A range's last byte as MS-FSA reckons it: for a zero length, the byte
/// before its offset.
const fn last_byte(offset: u64, length: u64) -> u64 {
    match length {
        0 => offset.wrapping_sub(1),
        _ => offset.saturating_add(length - 1),
    }
}

/// Whether `lock` overlaps the range; a lock or a range at offset zero of
/// length zero overlaps nothing.
const fn overlaps(lock: &Lock, offset: u64, length: u64) -> bool {
    if (lock.offset == 0 && lock.length == 0) || (offset == 0 && length == 0) {
        return false;
    }
    offset <= last_byte(lock.offset, lock.length) && last_byte(offset, length) >= lock.offset
}

/// Whether a range reaches past the last 64-bit offset.
const fn out_of_range(offset: u64, length: u64) -> bool {
    length != 0 && offset.checked_add(length - 1).is_none()
}

/// MS-FSA §2.1.5.1.2.2: whether two opens' access and sharing exclude each
/// other, each side's access checked against the other's sharing.
fn excludes(
    access: Access,
    share: ShareAccess,
    other_access: Access,
    other_share: ShareAccess,
) -> bool {
    let denied = |access: Access, share: ShareAccess| {
        (access.intersects(READS) && !share.contains(ShareAccess::READ))
            || (access.intersects(WRITES) && !share.contains(ShareAccess::WRITE))
            || (access.contains(Access::DELETE) && !share.contains(ShareAccess::DELETE))
    };
    denied(access, other_share) || denied(other_access, share)
}

/// The sharing, locking and waiting state of every file the holder's opens
/// reach.
#[derive(Debug)]
pub struct StreamTable<K> {
    /// Keyed by file identity, which a client can steer by making files, so
    /// hashed under the holder's seed.
    streams: HashMap<K, Stream, BuildSipHash13>,
    /// Keyed by the holder's own numbers, never a client's choice.
    opens: HashMap<OpenId, Admitted<K>, BuildFastHash>,
    /// The file each waiting request waits on.
    waits: HashMap<WaitId, K, BuildFastHash>,
    settled: Vec<Settled>,
    next_lock: u64,
}

impl<K: Copy + Eq + Hash> StreamTable<K> {
    /// An empty table whose file keys are hashed under `seed`.
    #[must_use]
    pub fn new(seed: HashSeed) -> Self {
        Self {
            streams: HashMap::with_hasher(BuildSipHash13::with_seed(seed)),
            opens: HashMap::with_hasher(BuildFastHash::new()),
            waits: HashMap::with_hasher(BuildFastHash::new()),
            settled: Vec::new(),
            next_lock: 0,
        }
    }

    /// Admit `open` to the file `key` with `access` granted and `share`
    /// allowed to every other open; `directory` refuses it byte-range locks.
    ///
    /// # Errors
    ///
    /// `STATUS_DELETE_PENDING` for a file whose deletion is pending,
    /// `STATUS_SHARING_VIOLATION` where its access or sharing excludes an
    /// open already admitted, `STATUS_INVALID_PARAMETER` for an id already
    /// admitted, and `STATUS_INSUFFICIENT_RESOURCES` where memory runs out.
    pub fn admit(
        &mut self,
        key: K,
        open: OpenId,
        access: Access,
        share: ShareAccess,
        directory: bool,
    ) -> Result<(), NtStatus> {
        if self.opens.contains_key(&open) {
            return Err(NtStatus::INVALID_PARAMETER);
        }
        if let Some(stream) = self.streams.get(&key) {
            if stream.delete_pending {
                return Err(NtStatus::DELETE_PENDING);
            }
            if access.intersects(SHARED_ACCESS) {
                let excluded =
                    stream
                        .opens
                        .iter()
                        .filter_map(|id| self.opens.get(id))
                        .any(|held| {
                            held.access.intersects(SHARED_ACCESS)
                                && excludes(access, share, held.access, held.share)
                        });
                if excluded {
                    return Err(NtStatus::SHARING_VIOLATION);
                }
            }
        }
        let admitted = Admitted {
            key,
            access,
            share,
            directory,
            locks: 0,
        };
        self.opens
            .try_insert(open, admitted)
            .map_err(|_| NtStatus::INSUFFICIENT_RESOURCES)?;
        if !self.streams.contains_key(&key)
            && self.streams.try_insert(key, Stream::default()).is_err()
        {
            self.opens.remove(&open);
            return Err(NtStatus::INSUFFICIENT_RESOURCES);
        }
        let Some(stream) = self.streams.get_mut(&key) else {
            self.opens.remove(&open);
            return Err(NtStatus::INSUFFICIENT_RESOURCES);
        };
        if stream.opens.try_reserve(1).is_err() {
            if stream.is_unused() {
                self.streams.remove(&key);
            }
            self.opens.remove(&open);
            return Err(NtStatus::INSUFFICIENT_RESOURCES);
        }
        stream.opens.push(open);
        Ok(())
    }

    /// The opens admitted to the file `key`.
    pub fn opens_on(&self, key: &K) -> impl Iterator<Item = OpenId> + '_ {
        self.streams
            .get(key)
            .into_iter()
            .flat_map(|stream| stream.opens.iter().copied())
    }

    /// Release `open`: its sharing, every lock it holds, and its waiting
    /// requests, each settled cancelled. Requests its locks held back are
    /// granted.
    pub fn release(&mut self, open: OpenId) {
        let Some(admitted) = self.opens.remove(&open) else {
            return;
        };
        let Some(stream) = self.streams.get_mut(&admitted.key) else {
            return;
        };
        stream.opens.retain(|&id| id != open);
        let held: Vec<(u64, u64)> = stream
            .locks
            .iter()
            .filter(|(_, lock)| lock.owner == open)
            .map(|(key, _)| *key)
            .collect();
        for key in held {
            stream.remove(key);
        }
        let (settled, waits) = (&mut self.settled, &mut self.waits);
        stream.waiting.retain(|waiting| {
            let ours = waiting.owner == open;
            if ours {
                waits.remove(&waiting.id);
                settled.push(Settled {
                    id: waiting.id,
                    result: Err(NtStatus::CANCELLED),
                });
            }
            !ours
        });
        self.regrant(admitted.key);
    }

    /// Lock every one of `ranges` for `open`, or none; with `wait`, the one
    /// range waits under that id where a lock is in its way.
    ///
    /// # Errors
    ///
    /// `STATUS_FILE_CLOSED` for an open not admitted,
    /// `STATUS_INVALID_PARAMETER` on a directory or for a wait over more than
    /// one range, `STATUS_INVALID_LOCK_RANGE` for a range past the last
    /// offset, `STATUS_LOCK_NOT_GRANTED` where a lock is in the way of one
    /// that does not wait, and `STATUS_INSUFFICIENT_RESOURCES` past
    /// [`MAX_LOCKS_PER_OPEN`].
    pub fn lock(
        &mut self,
        open: OpenId,
        ranges: &[LockRange],
        wait: Option<WaitId>,
    ) -> Result<Locked, NtStatus> {
        let admitted = *self.opens.get(&open).ok_or(NtStatus::FILE_CLOSED)?;
        if admitted.directory || (wait.is_some() && ranges.len() != 1) {
            return Err(NtStatus::INVALID_PARAMETER);
        }
        if ranges
            .iter()
            .any(|range| out_of_range(range.offset, range.length))
        {
            return Err(NtStatus::INVALID_LOCK_RANGE);
        }
        if admitted.locks.saturating_add(ranges.len()) > MAX_LOCKS_PER_OPEN {
            return Err(NtStatus::INSUFFICIENT_RESOURCES);
        }
        let stream = self
            .streams
            .get_mut(&admitted.key)
            .ok_or(NtStatus::FILE_CLOSED)?;
        let first = self.next_lock;
        for (index, range) in ranges.iter().enumerate() {
            if stream.conflicts(open, range.offset, range.length, range.exclusive, true) {
                for (undone, done) in ranges.iter().enumerate().take(index) {
                    stream.remove((done.offset, first + undone as u64));
                }
                let Some(id) = wait else {
                    return Err(NtStatus::LOCK_NOT_GRANTED);
                };
                if self.waits.contains_key(&id) {
                    return Err(NtStatus::INVALID_PARAMETER);
                }
                stream
                    .waiting
                    .try_reserve(1)
                    .map_err(|_| NtStatus::INSUFFICIENT_RESOURCES)?;
                self.waits
                    .try_insert(id, admitted.key)
                    .map_err(|_| NtStatus::INSUFFICIENT_RESOURCES)?;
                stream.waiting.push_back(Waiting {
                    id,
                    owner: open,
                    range: *range,
                });
                return Ok(Locked::Waiting);
            }
            stream.insert(
                first + index as u64,
                Lock {
                    offset: range.offset,
                    length: range.length,
                    exclusive: range.exclusive,
                    owner: open,
                },
            );
        }
        self.next_lock = first + ranges.len() as u64;
        if let Some(admitted) = self.opens.get_mut(&open) {
            admitted.locks += ranges.len();
        }
        Ok(Locked::Granted)
    }

    /// Unlock each of `ranges`, by offset and length, as `open` locked it,
    /// in order; requests its locks held back are granted.
    ///
    /// # Errors
    ///
    /// `STATUS_FILE_CLOSED` for an open not admitted,
    /// `STATUS_INVALID_PARAMETER` on a directory, `STATUS_INVALID_LOCK_RANGE`
    /// for a range past the last offset, and `STATUS_RANGE_NOT_LOCKED` at
    /// the first range the open does not hold; those before it stay
    /// unlocked.
    pub fn unlock(&mut self, open: OpenId, ranges: &[(u64, u64)]) -> Result<(), NtStatus> {
        let admitted = *self.opens.get(&open).ok_or(NtStatus::FILE_CLOSED)?;
        if admitted.directory {
            return Err(NtStatus::INVALID_PARAMETER);
        }
        if ranges
            .iter()
            .any(|&(offset, length)| out_of_range(offset, length))
        {
            return Err(NtStatus::INVALID_LOCK_RANGE);
        }
        let stream = self
            .streams
            .get_mut(&admitted.key)
            .ok_or(NtStatus::FILE_CLOSED)?;
        let mut outcome = Ok(());
        let mut unlocked = 0;
        for &(offset, length) in ranges {
            // An exclusive match is the one removed where both kinds match.
            let mut chosen = None;
            for (key, lock) in stream.locks.range((offset, 0)..=(offset, u64::MAX)) {
                if lock.owner == open && lock.length == length {
                    chosen = Some(*key);
                    if lock.exclusive {
                        break;
                    }
                }
            }
            let Some(key) = chosen else {
                outcome = Err(NtStatus::RANGE_NOT_LOCKED);
                break;
            };
            stream.remove(key);
            unlocked += 1;
        }
        if let Some(admitted) = self.opens.get_mut(&open) {
            admitted.locks -= unlocked;
        }
        if unlocked > 0 {
            self.regrant(admitted.key);
        }
        outcome
    }

    /// Cancel the waiting request `id`, settling it cancelled; whether it
    /// was waiting.
    pub fn cancel(&mut self, id: WaitId) -> bool {
        let Some(key) = self.waits.remove(&id) else {
            return false;
        };
        let Some(stream) = self.streams.get_mut(&key) else {
            return false;
        };
        stream.waiting.retain(|waiting| waiting.id != id);
        self.settled.push(Settled {
            id,
            result: Err(NtStatus::CANCELLED),
        });
        if stream.is_unused() {
            self.streams.remove(&key);
        }
        true
    }

    /// Whether `open` may read the range.
    ///
    /// # Errors
    ///
    /// `STATUS_FILE_LOCK_CONFLICT` where another open's exclusive lock
    /// overlaps it.
    pub fn check_read(&self, open: OpenId, offset: u64, length: u64) -> Result<(), NtStatus> {
        self.check_io(open, offset, length, false)
    }

    /// Whether `open` may write the range.
    ///
    /// # Errors
    ///
    /// `STATUS_FILE_LOCK_CONFLICT` where another open's exclusive lock or
    /// any shared lock, its own among them, overlaps it.
    pub fn check_write(&self, open: OpenId, offset: u64, length: u64) -> Result<(), NtStatus> {
        self.check_io(open, offset, length, true)
    }

    /// Whether `open` may write at the end of the file, wherever that is: no
    /// lock that would hold back a write anywhere may stand.
    ///
    /// # Errors
    ///
    /// `STATUS_FILE_LOCK_CONFLICT` where such a lock stands.
    pub fn check_append(&self, open: OpenId) -> Result<(), NtStatus> {
        self.check_io(open, 0, u64::MAX, true)
    }

    fn check_io(
        &self,
        open: OpenId,
        offset: u64,
        length: u64,
        write: bool,
    ) -> Result<(), NtStatus> {
        let stream = self
            .opens
            .get(&open)
            .and_then(|admitted| self.streams.get(&admitted.key));
        match stream {
            Some(stream) if stream.conflicts(open, offset, length, write, false) => {
                Err(NtStatus::FILE_LOCK_CONFLICT)
            }
            _ => Ok(()),
        }
    }

    /// Mark the file `open` reaches as to be deleted, or not, once its opens
    /// close; while marked, no open is admitted to it.
    pub fn set_delete_pending(&mut self, open: OpenId, pending: bool) {
        if let Some(stream) = self
            .opens
            .get(&open)
            .and_then(|admitted| self.streams.get_mut(&admitted.key))
        {
            stream.delete_pending = pending;
        }
    }

    /// Whether the file `open` reaches is to be deleted once its opens close.
    #[must_use]
    pub fn delete_pending(&self, open: OpenId) -> bool {
        self.opens
            .get(&open)
            .and_then(|admitted| self.streams.get(&admitted.key))
            .is_some_and(|stream| stream.delete_pending)
    }

    /// The waiting requests that ended since last asked, in the order they
    /// ended.
    pub fn take_settled(&mut self) -> Vec<Settled> {
        core::mem::take(&mut self.settled)
    }

    /// Grant, in the order they queued, the waiting requests on `key` no lock
    /// now holds back; forget the file once nothing of it is left.
    fn regrant(&mut self, key: K) {
        let Some(stream) = self.streams.get_mut(&key) else {
            return;
        };
        let mut index = 0;
        while index < stream.waiting.len() {
            let waiting = stream.waiting[index];
            let range = waiting.range;
            if stream.conflicts(
                waiting.owner,
                range.offset,
                range.length,
                range.exclusive,
                true,
            ) {
                index += 1;
                continue;
            }
            stream.waiting.remove(index);
            self.waits.remove(&waiting.id);
            let Some(admitted) = self
                .opens
                .get_mut(&waiting.owner)
                .filter(|admitted| admitted.locks < MAX_LOCKS_PER_OPEN)
            else {
                self.settled.push(Settled {
                    id: waiting.id,
                    result: Err(NtStatus::INSUFFICIENT_RESOURCES),
                });
                continue;
            };
            admitted.locks += 1;
            let sequence = self.next_lock;
            self.next_lock += 1;
            stream.insert(
                sequence,
                Lock {
                    offset: range.offset,
                    length: range.length,
                    exclusive: range.exclusive,
                    owner: waiting.owner,
                },
            );
            self.settled.push(Settled {
                id: waiting.id,
                result: Ok(()),
            });
        }
        if stream.is_unused() {
            self.streams.remove(&key);
        }
    }
}

#[cfg(test)]
#[path = "streams_tests.rs"]
mod tests;
