//! File leases: the `abi-v1` vocabulary the
//! [`FS_LEASE`](crate::SyscallNumber::FS_LEASE) and
//! [`FS_LEASE_QUERY`](crate::SyscallNumber::FS_LEASE_QUERY) syscalls speak
//! (`plans/LEASES.md`).
//!
//! A lease lets the holder of an open file description cache what it read,
//! and what it means to write, and tells it — before anyone else is let in —
//! when that caching must stop. It grants nothing and withholds nothing: it
//! delays only an operation on its holder's own file, and only for
//! [`LEASE_BREAK_NS`], after which the kernel lowers the lease itself.

use crate::time::NANOS_PER_SEC_U64;
use crate::Errno;

/// The longest an operation waits for a lease in its way to be lowered
/// before the kernel lowers it: an SMB client's own break timeout, so a
/// server answering its client within the client's bound is never cut short.
pub const LEASE_BREAK_NS: u64 = 35 * NANOS_PER_SEC_U64;

/// What a lease lets its holder cache.
///
/// Write caching implies read caching, and handle caching rides on read
/// caching, so the valid levels are none, read, read-write, read-handle and
/// read-write-handle; any other spelling is refused.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct LeaseLevel(u32);

impl LeaseLevel {
    /// No lease.
    pub const NONE: Self = Self(0);
    /// Reads: another description's write-open or truncation breaks it.
    pub const READ: Self = Self(1);
    /// Writes as well: any other description's open breaks it.
    pub const WRITE: Self = Self(2);
    /// The open itself: an unlink or rename of the file, or a rename over
    /// it, breaks it.
    pub const HANDLE: Self = Self(4);

    /// Reads and writes.
    pub const READ_WRITE: Self = Self(Self::READ.0 | Self::WRITE.0);
    /// Reads and the open itself.
    pub const READ_HANDLE: Self = Self(Self::READ.0 | Self::HANDLE.0);

    /// The level `bits` spells.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for an unknown bit, write without read, or
    /// handle without read.
    pub const fn from_bits(bits: u32) -> Result<Self, Errno> {
        let all = Self::READ.0 | Self::WRITE.0 | Self::HANDLE.0;
        let reads = bits & Self::READ.0 != 0;
        if bits & !all != 0 || (bits != 0 && !reads) {
            return Err(Errno::OutOfRange);
        }
        Ok(Self(bits))
    }

    /// The level's bits.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Whether this level caches everything `other` does.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether it caches nothing.
    #[must_use]
    pub const fn is_none(self) -> bool {
        self.0 == 0
    }

    /// What this level keeps of `allowed`: the caching both permit, read
    /// dropped with everything that rides on it when `allowed` leaves no
    /// reads.
    #[must_use]
    pub const fn within(self, allowed: Self) -> Self {
        let kept = self.0 & allowed.0;
        if kept & Self::READ.0 == 0 {
            Self::NONE
        } else {
            Self(kept)
        }
    }
}

/// Where a description's lease stands, as
/// [`FS_LEASE_QUERY`](crate::SyscallNumber::FS_LEASE_QUERY) answers it.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LeaseStatus {
    /// The caching held.
    pub held: LeaseLevel,
    /// The level a pending break asks the holder to lower to, `None` while no
    /// break is pending. Equal to `held` once the break ran out and the
    /// kernel lowered the lease itself: the holder acknowledges it as any
    /// break, and nothing is raised until it has.
    pub breaking_to: Option<LeaseLevel>,
}

/// The flag word's bit saying a break is pending.
const STATUS_BREAKING: u32 = 1;

impl LeaseStatus {
    /// Bytes on the wire: the held level, a flag word, and the level a
    /// pending break asks for.
    pub const WIRE_LEN: usize = 12;

    /// Encode little-endian.
    #[must_use]
    pub fn to_le_bytes(self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[..4].copy_from_slice(&self.held.bits().to_le_bytes());
        let (flags, to) = match self.breaking_to {
            Some(level) => (STATUS_BREAKING, level.bits()),
            None => (0, 0),
        };
        out[4..8].copy_from_slice(&flags.to_le_bytes());
        out[8..].copy_from_slice(&to.to_le_bytes());
        out
    }

    /// Decode, refusing an unknown flag, an invalid level, a breaking level
    /// above the held one, and a level named with no break pending.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] for a short buffer; [`Errno::OutOfRange`]
    /// for a malformed status.
    pub fn from_le_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        let word = |at: usize| -> Result<u32, Errno> {
            let raw = bytes
                .get(at..at + 4)
                .ok_or(Errno::BufferTooSmall)?
                .try_into()
                .map_err(|_| Errno::BufferTooSmall)?;
            Ok(u32::from_le_bytes(raw))
        };
        let held = LeaseLevel::from_bits(word(0)?)?;
        let flags = word(4)?;
        let to = LeaseLevel::from_bits(word(8)?)?;
        let breaking_to = match flags {
            0 if to.is_none() => None,
            STATUS_BREAKING if held.contains(to) => Some(to),
            _ => return Err(Errno::OutOfRange),
        };
        Ok(Self { held, breaking_to })
    }
}

/// One descriptor whose lease has a break pending, as
/// [`FS_LEASE_BREAKS`](crate::SyscallNumber::FS_LEASE_BREAKS) lists it.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LeaseBreakRecord {
    /// The descriptor.
    pub fd: u32,
    /// Where its lease stands: a break always pending.
    pub status: LeaseStatus,
}

impl LeaseBreakRecord {
    /// Bytes on the wire: the descriptor, then its status.
    pub const WIRE_LEN: usize = 4 + LeaseStatus::WIRE_LEN;

    /// Encode little-endian.
    #[must_use]
    pub fn to_le_bytes(self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[..4].copy_from_slice(&self.fd.to_le_bytes());
        out[4..].copy_from_slice(&self.status.to_le_bytes());
        out
    }

    /// Decode, refusing a status no lease could have or one with no break
    /// pending.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] for a short buffer; [`Errno::OutOfRange`]
    /// for a malformed record.
    pub fn from_le_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        let fd = bytes
            .get(..4)
            .and_then(|raw| raw.try_into().ok())
            .map(u32::from_le_bytes)
            .ok_or(Errno::BufferTooSmall)?;
        let status = LeaseStatus::from_le_bytes(bytes.get(4..).ok_or(Errno::BufferTooSmall)?)?;
        if status.breaking_to.is_none() {
            return Err(Errno::OutOfRange);
        }
        Ok(Self { fd, status })
    }
}

/// What a [`LeaseRoom`](crate::waitset::WaitSourceKind::LeaseRoom)
/// wait-set member waits for: room on the file a descriptor of the caller's
/// names, every other process's lease on it holding no more than `within`.
///
/// It is how a caller refused `WouldBlock` for a lease in its way learns when
/// to ask again, without a thread parked in the operation: `within` is the
/// level the refused operation leaves another process — read-handle for an
/// open that reads, none for one that writes or truncates, read-write for an
/// unlink or rename.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct LeaseRoom {
    /// The descriptor naming the file, of any access.
    pub fd: u32,
    /// The most another process's lease may hold.
    pub within: LeaseLevel,
}

impl LeaseRoom {
    /// The member's `id`: the descriptor in the low word, the level above it.
    #[must_use]
    pub const fn id(self) -> u64 {
        self.fd as u64 | ((self.within.bits() as u64) << 32)
    }

    /// The room an `id` names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for a level no lease can be.
    pub const fn from_id(id: u64) -> Result<Self, Errno> {
        let bytes = id.to_le_bytes();
        let [fd, level] = [
            [bytes[0], bytes[1], bytes[2], bytes[3]],
            [bytes[4], bytes[5], bytes[6], bytes[7]],
        ];
        match LeaseLevel::from_bits(u32::from_le_bytes(level)) {
            Ok(within) => Ok(Self {
                fd: u32::from_le_bytes(fd),
                within,
            }),
            Err(err) => Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_room_id_carries_its_descriptor_and_a_level_a_lease_can_be() {
        for within in [
            LeaseLevel::NONE,
            LeaseLevel::READ_HANDLE,
            LeaseLevel::READ_WRITE,
        ] {
            let room = LeaseRoom {
                fd: u32::MAX,
                within,
            };
            assert_eq!(LeaseRoom::from_id(room.id()), Ok(room));
        }
        assert_eq!(LeaseRoom::from_id(3 | (2 << 32)), Err(Errno::OutOfRange));
        assert_eq!(LeaseRoom::from_id(3 | (8 << 32)), Err(Errno::OutOfRange));
    }

    #[test]
    fn a_break_record_round_trips_and_names_only_a_pending_break() {
        let record = LeaseBreakRecord {
            fd: 9,
            status: LeaseStatus {
                held: LeaseLevel::READ_HANDLE,
                breaking_to: Some(LeaseLevel::READ),
            },
        };
        assert_eq!(
            LeaseBreakRecord::from_le_bytes(&record.to_le_bytes()),
            Ok(record)
        );
        let idle = LeaseBreakRecord {
            fd: 9,
            status: LeaseStatus::default(),
        };
        assert_eq!(
            LeaseBreakRecord::from_le_bytes(&idle.to_le_bytes()),
            Err(Errno::OutOfRange)
        );
        assert_eq!(
            LeaseBreakRecord::from_le_bytes(
                &record.to_le_bytes()[..LeaseBreakRecord::WIRE_LEN - 1]
            ),
            Err(Errno::BufferTooSmall)
        );
    }

    #[test]
    fn only_the_levels_a_lease_can_be_are_spelled() {
        for level in [0, 1, 3, 5, 7] {
            assert_eq!(
                LeaseLevel::from_bits(level).map(LeaseLevel::bits),
                Ok(level)
            );
        }
        for refused in [2, 4, 6, 8, 9, u32::MAX] {
            assert_eq!(
                LeaseLevel::from_bits(refused),
                Err(Errno::OutOfRange),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_level_kept_within_another_drops_what_rides_on_read() {
        let rwh = LeaseLevel::from_bits(7).unwrap();
        let rh = LeaseLevel::from_bits(5).unwrap();
        assert_eq!(rwh.within(rh), rh);
        assert_eq!(
            rwh.within(LeaseLevel::HANDLE),
            LeaseLevel::NONE,
            "no handle without read"
        );
        assert_eq!(rwh.within(LeaseLevel::NONE), LeaseLevel::NONE);
        assert_eq!(
            LeaseLevel::READ_WRITE.within(LeaseLevel::READ),
            LeaseLevel::READ
        );
        assert!(rwh.contains(rh) && !rh.contains(LeaseLevel::WRITE));
    }

    #[test]
    fn a_status_round_trips_and_refuses_what_no_lease_could_be() {
        for status in [
            LeaseStatus::default(),
            LeaseStatus {
                held: LeaseLevel::READ_WRITE,
                breaking_to: Some(LeaseLevel::READ),
            },
            LeaseStatus {
                held: LeaseLevel::READ,
                breaking_to: Some(LeaseLevel::NONE),
            },
            LeaseStatus {
                held: LeaseLevel::READ,
                breaking_to: Some(LeaseLevel::READ),
            },
        ] {
            assert_eq!(
                LeaseStatus::from_le_bytes(&status.to_le_bytes()),
                Ok(status)
            );
        }
        let mut upward = LeaseStatus {
            held: LeaseLevel::READ,
            breaking_to: Some(LeaseLevel::NONE),
        }
        .to_le_bytes();
        upward[8] = 3;
        assert_eq!(LeaseStatus::from_le_bytes(&upward), Err(Errno::OutOfRange));
        let mut unflagged = LeaseStatus::default().to_le_bytes();
        unflagged[8] = 1;
        assert_eq!(
            LeaseStatus::from_le_bytes(&unflagged),
            Err(Errno::OutOfRange)
        );
        let mut unknown = LeaseStatus::default().to_le_bytes();
        unknown[4] = 2;
        assert_eq!(LeaseStatus::from_le_bytes(&unknown), Err(Errno::OutOfRange));
        assert_eq!(
            LeaseStatus::from_le_bytes(&[0; LeaseStatus::WIRE_LEN - 1]),
            Err(Errno::BufferTooSmall)
        );
    }
}
