//! A session's leases as MS-SMB2 keeps them (§3.3.5.9.8, §3.3.5.9.11,
//! §3.3.4.7, §3.3.5.22.2, §3.3.6.5): the file each key names, the caching it
//! holds, its epoch, and the break under way. What caching can be granted,
//! and when a break is due, is the holder's to judge; this is the protocol's
//! bookkeeping alone, so the one copy of it serves every holder.
//!
//! A key is the client's choice, so the table is ordered rather than hashed,
//! and bounded by the opens it records: a key no open holds or is being made
//! under is forgotten, and what the holder kept with it handed back.

use alloc::vec::Vec;

use tairix_abi::time::Duration64;
use tairix_collections::{OrderedMap, OrderedSet};

use super::op::{LeaseAsk, LeaseGrant};
use crate::file::lease::{LeaseBreak, LeaseKey, LeaseState, LeaseVersion};
use crate::status::NtStatus;

/// A lease, as the table holds it, with what its holder keeps beside it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Lease<F, P> {
    /// The file it caches.
    pub file: F,
    /// The caching held.
    pub state: LeaseState,
    /// The epoch: `0` throughout in the first version.
    pub epoch: u16,
    /// The context it was asked in.
    pub version: LeaseVersion,
    /// The parent directory's lease it recorded when made.
    pub parent: Option<LeaseKey>,
    /// The break under way, if one is.
    pub breaking: Option<Breaking>,
    /// What the holder keeps with the lease: a server's hold on the store's
    /// own lease, say.
    pub holder: P,
    opens: u32,
    making: u32,
}

/// A break waiting for its acknowledgment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Breaking {
    /// The most the client was told it may keep: what an acknowledgment is
    /// held to.
    pub to: LeaseState,
    /// The most it may keep now, lowered by breaks asked since it was told.
    pub wanted: LeaseState,
    /// When the server stops waiting and takes the caching back itself.
    pub deadline: Duration64,
}

/// What an acknowledgment came to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Acked {
    /// The caching the client keeps.
    pub state: LeaseState,
    /// The break to send next, where more was asked of the lease while the
    /// client acknowledged the last.
    pub further: Option<LeaseBreak>,
}

/// A lease whose break went unacknowledged past its deadline, now holding
/// nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Expired<F> {
    /// The lease's key.
    pub key: LeaseKey,
    /// The file it cached.
    pub file: F,
}

/// The most of `asked` a lease can hold: write and handle caching each ride
/// on read caching.
#[must_use]
pub const fn valid(asked: LeaseState) -> LeaseState {
    if asked.contains(LeaseState::READ) {
        LeaseState::from_bits(asked.bits() & LeaseState::ALL.bits())
    } else {
        LeaseState::from_bits(0)
    }
}

/// The caching `a` and `b` both allow.
const fn both(a: LeaseState, b: LeaseState) -> LeaseState {
    valid(LeaseState::from_bits(a.bits() & b.bits()))
}

/// A session's leases.
#[derive(Debug)]
pub struct Leases<F, P = ()> {
    by_key: OrderedMap<LeaseKey, Lease<F, P>>,
    by_file: OrderedSet<(F, LeaseKey)>,
}

impl<F: Copy + Ord, P: Default> Default for Leases<F, P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<F: Copy + Ord, P: Default> Leases<F, P> {
    /// An empty table.
    #[must_use]
    pub fn new() -> Self {
        Self {
            by_key: OrderedMap::new(),
            by_file: OrderedSet::new(),
        }
    }

    /// The lease `key` names.
    #[must_use]
    pub fn get(&self, key: &LeaseKey) -> Option<&Lease<F, P>> {
        self.by_key.get(key)
    }

    /// The lease `key` names, for its holder to change what it keeps.
    pub fn holder_mut(&mut self, key: &LeaseKey) -> Option<&mut P> {
        self.by_key.get_mut(key).map(|lease| &mut lease.holder)
    }

    /// The keys of every lease on `file`.
    pub fn on(&self, file: F) -> impl Iterator<Item = LeaseKey> + '_ {
        self.by_file
            .range((file, [0; 16])..=(file, [u8::MAX; 16]))
            .map(|(_, key)| *key)
    }

    /// Every lease, by key.
    pub fn iter(&self) -> impl Iterator<Item = (&LeaseKey, &Lease<F, P>)> {
        self.by_key.iter()
    }

    /// Begin an open of `file` under `ask`: the lease its key names, made
    /// holding nothing where there is none, and kept for the open until
    /// [`opened`](Self::opened) or [`abandon`](Self::abandon).
    ///
    /// # Errors
    ///
    /// `STATUS_INVALID_PARAMETER` where the key names a lease on another
    /// file; `STATUS_INSUFFICIENT_RESOURCES` where memory runs out.
    pub fn begin(&mut self, ask: &LeaseAsk, file: F) -> Result<(), NtStatus> {
        if let Some(lease) = self.by_key.get_mut(&ask.key) {
            if lease.file != file {
                return Err(NtStatus::INVALID_PARAMETER);
            }
            lease.making += 1;
            return Ok(());
        }
        let second = ask.version == LeaseVersion::Two;
        let lease = Lease {
            file,
            state: LeaseState::from_bits(0),
            epoch: if second { ask.epoch } else { 0 },
            version: ask.version,
            parent: ask.parent.filter(|_| second),
            breaking: None,
            holder: P::default(),
            opens: 0,
            making: 1,
        };
        self.by_file
            .try_insert((file, ask.key))
            .map_err(|_| NtStatus::INSUFFICIENT_RESOURCES)?;
        if self.by_key.try_insert(ask.key, lease).is_err() {
            self.by_file.remove(&(file, ask.key));
            return Err(NtStatus::INSUFFICIENT_RESOURCES);
        }
        Ok(())
    }

    /// An open begun under `key` failed: what the holder kept, if that was
    /// the lease's last use.
    pub fn abandon(&mut self, key: &LeaseKey) -> Option<P> {
        if let Some(lease) = self.by_key.get_mut(key) {
            lease.making = lease.making.saturating_sub(1);
        }
        self.forget_if_unused(key)
    }

    /// An open begun under `key` was made, asking for `asked`, with `granted`
    /// the most the holder can give: the lease is promoted where the asking
    /// is a superset of what it holds and no break is under way, and the grant
    /// states what it holds now.
    ///
    /// # Errors
    ///
    /// `STATUS_INVALID_PARAMETER` for a key no open was begun under.
    pub fn opened(
        &mut self,
        key: &LeaseKey,
        asked: LeaseState,
        granted: LeaseState,
    ) -> Result<LeaseGrant, NtStatus> {
        let lease = self
            .by_key
            .get_mut(key)
            .filter(|lease| lease.making > 0)
            .ok_or(NtStatus::INVALID_PARAMETER)?;
        lease.making -= 1;
        lease.opens += 1;
        let asked = valid(asked);
        let granted = both(granted, asked);
        if lease.breaking.is_none()
            && asked.contains(lease.state)
            && granted.contains(lease.state)
            && granted != lease.state
        {
            lease.state = granted;
            if lease.version == LeaseVersion::Two {
                lease.epoch = lease.epoch.wrapping_add(1);
            }
        }
        Ok(LeaseGrant {
            state: lease.state,
            epoch: lease.epoch,
            parent: lease.parent,
            breaking: lease.breaking.is_some(),
        })
    }

    /// An open made under `key` closed: what the holder kept, if that was the
    /// lease's last use.
    pub fn closed(&mut self, key: &LeaseKey) -> Option<P> {
        if let Some(lease) = self.by_key.get_mut(key) {
            lease.opens = lease.opens.saturating_sub(1);
        }
        self.forget_if_unused(key)
    }

    /// Break `key`'s lease to `to`, the client given until `deadline` to
    /// acknowledge: the notice to send, if one is due. A lease holding only
    /// read caching drops at once, unacknowledged; one already breaking has
    /// what it may keep lowered, and is told once it acknowledges the first.
    pub fn break_to(
        &mut self,
        key: &LeaseKey,
        to: LeaseState,
        deadline: Duration64,
    ) -> Option<LeaseBreak> {
        let lease = self.by_key.get_mut(key)?;
        if let Some(breaking) = lease.breaking.as_mut() {
            breaking.wanted = both(breaking.wanted, to);
            return None;
        }
        let to = both(to, lease.state);
        (to != lease.state).then(|| Self::notify(*key, lease, to, deadline))
    }

    fn notify(
        key: LeaseKey,
        lease: &mut Lease<F, P>,
        to: LeaseState,
        deadline: Duration64,
    ) -> LeaseBreak {
        if lease.version == LeaseVersion::Two {
            lease.epoch = lease.epoch.wrapping_add(1);
        }
        let ack_required = lease.state != LeaseState::READ;
        let notice = LeaseBreak {
            epoch: lease.epoch,
            ack_required,
            key,
            current: lease.state,
            new: to,
        };
        if ack_required {
            lease.breaking = Some(Breaking {
                to,
                wanted: to,
                deadline,
            });
        } else {
            lease.state = to;
        }
        notice
    }

    /// The client acknowledged `key`'s break, keeping `state`; a break asked
    /// meanwhile is begun with `deadline`.
    ///
    /// # Errors
    ///
    /// `STATUS_OBJECT_NAME_NOT_FOUND` for no such lease,
    /// `STATUS_UNSUCCESSFUL` for one not breaking, and
    /// `STATUS_REQUEST_NOT_ACCEPTED` for keeping more than the break left.
    pub fn ack(
        &mut self,
        key: &LeaseKey,
        state: LeaseState,
        deadline: Duration64,
    ) -> Result<Acked, NtStatus> {
        let lease = self
            .by_key
            .get_mut(key)
            .ok_or(NtStatus::OBJECT_NAME_NOT_FOUND)?;
        let breaking = lease.breaking.ok_or(NtStatus::UNSUCCESSFUL)?;
        if state.bits() & !breaking.to.bits() != 0 {
            return Err(NtStatus::REQUEST_NOT_ACCEPTED);
        }
        lease.state = valid(state);
        lease.breaking = None;
        let lower = both(breaking.wanted, lease.state);
        let further = (lower != lease.state).then(|| Self::notify(*key, lease, lower, deadline));
        Ok(Acked {
            state: valid(state),
            further,
        })
    }

    /// Every break unacknowledged at `now`: each lease drops to nothing.
    pub fn expire(&mut self, now: Duration64) -> Vec<Expired<F>> {
        let mut expired = Vec::new();
        for (key, lease) in &mut self.by_key {
            if lease
                .breaking
                .is_some_and(|breaking| breaking.deadline <= now)
            {
                lease.breaking = None;
                lease.state = LeaseState::from_bits(0);
                if expired.try_reserve(1).is_ok() {
                    expired.push(Expired {
                        key: *key,
                        file: lease.file,
                    });
                }
            }
        }
        expired
    }

    /// Take `key`'s break as unacknowledged now: the lease drops to nothing,
    /// as [`expire`](Self::expire) would drop it at its deadline.
    pub fn lapse(&mut self, key: &LeaseKey) {
        if let Some(lease) = self.by_key.get_mut(key) {
            lease.breaking = None;
            lease.state = LeaseState::from_bits(0);
        }
    }

    /// The earliest deadline of a break under way.
    #[must_use]
    pub fn deadline(&self) -> Option<Duration64> {
        self.by_key
            .values()
            .filter_map(|lease| lease.breaking.map(|breaking| breaking.deadline))
            .min()
    }

    fn forget_if_unused(&mut self, key: &LeaseKey) -> Option<P> {
        let lease = self.by_key.get(key)?;
        if lease.opens != 0 || lease.making != 0 {
            return None;
        }
        let file = lease.file;
        self.by_file.remove(&(file, *key));
        self.by_key.remove(key).map(|lease| lease.holder)
    }
}

#[cfg(test)]
#[path = "leases_tests.rs"]
mod tests;
