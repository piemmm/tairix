//! The stream table held to MS-FSA's sharing, conflict, lock and unlock
//! rules.

use alloc::vec::Vec;

use super::{Locked, Settled, StreamTable, MAX_LOCKS_PER_OPEN};
use crate::file::create::{Access, ShareAccess};
use crate::server::op::LockRange;
use crate::status::NtStatus;
use tairix_hash::HashSeed;

const FILE: u64 = 7;
const OTHER_FILE: u64 = 8;

fn table() -> StreamTable<u64> {
    StreamTable::new(HashSeed::from_words(1, 2))
}

fn read() -> Access {
    Access::READ_DATA
}

fn write() -> Access {
    Access::READ_DATA.with(Access::WRITE_DATA)
}

fn all_sharing() -> ShareAccess {
    ShareAccess::READ
        .with(ShareAccess::WRITE)
        .with(ShareAccess::DELETE)
}

/// A table holding opens `ids` of `FILE`, each reading and writing and
/// sharing everything.
fn opened(ids: &[u64]) -> StreamTable<u64> {
    let mut table = table();
    for &id in ids {
        table
            .admit(FILE, id, write(), all_sharing(), false)
            .expect("admitted");
    }
    table
}

fn range(offset: u64, length: u64, exclusive: bool) -> LockRange {
    LockRange {
        offset,
        length,
        exclusive,
    }
}

#[test]
fn sharing_is_checked_both_ways_over_data_access_only() {
    let mut table = table();
    table
        .admit(FILE, 1, read(), ShareAccess::READ, false)
        .expect("first");
    table
        .admit(FILE, 2, read(), ShareAccess::READ, false)
        .expect("readers sharing reading");
    assert_eq!(
        table.admit(FILE, 3, write(), all_sharing(), false),
        Err(NtStatus::SHARING_VIOLATION),
        "the readers share no writing"
    );
    assert_eq!(
        table.admit(FILE, 3, read(), ShareAccess::from_bits(0), false),
        Err(NtStatus::SHARING_VIOLATION),
        "nor does it share the reading they hold"
    );
    let attributes = Access::READ_ATTRIBUTES;
    table
        .admit(FILE, 4, attributes, ShareAccess::from_bits(0), false)
        .expect("no data access takes no part");
    table
        .admit(OTHER_FILE, 5, write(), ShareAccess::from_bits(0), false)
        .expect("another file is its own");
    let mut on_file: alloc::vec::Vec<_> = table.opens_on(&FILE).collect();
    on_file.sort_unstable();
    assert_eq!(on_file, [1, 2, 4], "every open of the file, and only them");
    table.release(4);
    assert_eq!(
        table.opens_on(&OTHER_FILE).collect::<alloc::vec::Vec<_>>(),
        [5]
    );
    table
        .admit(FILE, 4, attributes, ShareAccess::from_bits(0), false)
        .expect("again");
    assert_eq!(
        table.admit(FILE, 1, read(), all_sharing(), false),
        Err(NtStatus::INVALID_PARAMETER),
        "an id already admitted"
    );
    table.release(1);
    table.release(2);
    table
        .admit(FILE, 6, write(), all_sharing(), false)
        .expect("once the readers are gone");
}

#[test]
fn a_file_pending_deletion_admits_no_open() {
    let mut table = opened(&[1]);
    table.set_delete_pending(1, true);
    assert!(table.delete_pending(1));
    assert_eq!(
        table.admit(FILE, 2, read(), all_sharing(), false),
        Err(NtStatus::DELETE_PENDING)
    );
    table.set_delete_pending(1, false);
    table
        .admit(FILE, 2, read(), all_sharing(), false)
        .expect("undone");
    table.set_delete_pending(1, true);
    table.release(1);
    table.release(2);
    assert!(table.streams.is_empty(), "the file is forgotten whole");
    table
        .admit(FILE, 3, read(), all_sharing(), false)
        .expect("a file of that identity again");
}

#[test]
fn lock_conflicts_follow_ms_fsa() {
    let mut table = opened(&[1, 2]);
    assert_eq!(
        table.lock(1, &[range(10, 10, true)], None),
        Ok(Locked::Granted)
    );
    assert_eq!(
        table.lock(2, &[range(15, 1, false)], None),
        Err(NtStatus::LOCK_NOT_GRANTED),
        "another open's exclusive lock"
    );
    assert_eq!(
        table.lock(1, &[range(19, 5, true)], None),
        Err(NtStatus::LOCK_NOT_GRANTED),
        "exclusive locks never overlap, even one owner's"
    );
    assert_eq!(
        table.lock(1, &[range(12, 2, false)], None),
        Ok(Locked::Granted),
        "a shared lock over its own exclusive one"
    );
    assert_eq!(
        table.lock(1, &[range(30, 5, false)], None),
        Ok(Locked::Granted)
    );
    assert_eq!(
        table.lock(2, &[range(32, 10, false)], None),
        Ok(Locked::Granted),
        "shared locks overlap"
    );
    assert_eq!(
        table.lock(1, &[range(31, 1, true)], None),
        Err(NtStatus::LOCK_NOT_GRANTED),
        "a shared lock holds back exclusive intent, its owner's too"
    );
    assert_eq!(
        table.lock(2, &[range(20, 10, true)], None),
        Ok(Locked::Granted),
        "ranges that only touch do not overlap"
    );
}

#[test]
fn zero_length_ranges_overlap_only_strictly_inside() {
    let mut table = opened(&[1, 2]);
    table.lock(1, &[range(10, 10, true)], None).expect("locked");
    assert_eq!(
        table.lock(2, &[range(10, 0, true)], None),
        Ok(Locked::Granted),
        "at its first byte"
    );
    assert_eq!(
        table.lock(2, &[range(11, 0, false)], None),
        Err(NtStatus::LOCK_NOT_GRANTED),
        "strictly inside"
    );
    assert_eq!(
        table.lock(2, &[range(20, 0, false)], None),
        Ok(Locked::Granted),
        "just past it"
    );
    assert_eq!(
        table.lock(2, &[range(0, 0, true)], None),
        Ok(Locked::Granted),
        "the empty range at zero conflicts with nothing"
    );
    let mut table = opened(&[1, 2]);
    table.lock(1, &[range(0, 0, true)], None).expect("locked");
    assert_eq!(
        table.lock(2, &[range(0, 100, true)], None),
        Ok(Locked::Granted),
        "nothing overlaps the empty lock at zero"
    );
    table.lock(1, &[range(500, 0, true)], None).expect("locked");
    assert_eq!(
        table.check_write(2, 400, 200),
        Err(NtStatus::FILE_LOCK_CONFLICT),
        "a zero-length lock is overlapped by a range starting before it"
    );
    assert_eq!(table.check_write(2, 500, 10), Ok(()), "or not, from it");
}

#[test]
fn reads_and_writes_are_held_back_as_ms_fsa_says() {
    let mut table = opened(&[1, 2]);
    table
        .lock(1, &[range(0, 100, true), range(200, 100, false)], None)
        .expect("locked");
    assert_eq!(
        table.check_read(2, 50, 10),
        Err(NtStatus::FILE_LOCK_CONFLICT)
    );
    assert_eq!(table.check_read(1, 50, 10), Ok(()), "its own lock");
    assert_eq!(table.check_write(1, 50, 10), Ok(()));
    assert_eq!(table.check_read(2, 250, 10), Ok(()), "shared admits reads");
    assert_eq!(
        table.check_write(1, 250, 10),
        Err(NtStatus::FILE_LOCK_CONFLICT),
        "a shared lock holds back its own owner's writes"
    );
    assert_eq!(table.check_write(2, 100, 100), Ok(()), "between them");
    assert_eq!(
        table.check_append(2),
        Err(NtStatus::FILE_LOCK_CONFLICT),
        "an append could land anywhere"
    );
    table.unlock(1, &[(200, 100)]).expect("unlocked");
    assert_eq!(table.check_append(1), Ok(()), "its own exclusive lock");
}

#[test]
fn a_batch_locks_whole_or_not_at_all() {
    let mut table = opened(&[1, 2]);
    table.lock(2, &[range(50, 5, true)], None).expect("locked");
    assert_eq!(
        table.lock(
            1,
            &[range(0, 10, true), range(20, 5, false), range(52, 1, false)],
            None
        ),
        Err(NtStatus::LOCK_NOT_GRANTED)
    );
    assert_eq!(table.check_read(2, 0, 30), Ok(()), "nothing stayed locked");
    assert_eq!(
        table.lock(1, &[range(0, 10, true), range(5, 1, true)], None),
        Err(NtStatus::LOCK_NOT_GRANTED),
        "a batch's ranges conflict with each other too"
    );
    assert_eq!(table.opens.get(&1).map(|open| open.locks), Some(0));
}

#[test]
fn unlock_matches_exactly_and_prefers_the_exclusive_lock() {
    let mut table = opened(&[1, 2]);
    table
        .lock(1, &[range(10, 10, true), range(10, 10, false)], None)
        .expect("exclusive, then shared over it");
    table.unlock(1, &[(10, 10)]).expect("unlocked");
    assert_eq!(
        table.check_read(2, 10, 1),
        Ok(()),
        "the exclusive one went first"
    );
    assert_eq!(
        table.check_write(2, 10, 1),
        Err(NtStatus::FILE_LOCK_CONFLICT)
    );
    assert_eq!(
        table.unlock(2, &[(10, 10)]),
        Err(NtStatus::RANGE_NOT_LOCKED),
        "another open's lock"
    );
    assert_eq!(
        table.unlock(1, &[(10, 9)]),
        Err(NtStatus::RANGE_NOT_LOCKED),
        "not exactly as locked"
    );
    table.lock(1, &[range(40, 1, true)], None).expect("locked");
    assert_eq!(
        table.unlock(1, &[(40, 1), (10, 10), (99, 1)]),
        Err(NtStatus::RANGE_NOT_LOCKED)
    );
    assert_eq!(table.check_write(2, 0, 100), Ok(()), "those before it went");
    assert_eq!(table.opens.get(&1).map(|open| open.locks), Some(0));
    assert_eq!(
        table.unlock(1, &[(u64::MAX, 2)]),
        Err(NtStatus::INVALID_LOCK_RANGE)
    );
}

#[test]
fn a_waiting_lock_is_granted_once_the_locks_in_its_way_go() {
    let mut table = opened(&[1, 2, 3]);
    table.lock(1, &[range(0, 10, true)], None).expect("locked");
    assert_eq!(
        table.lock(2, &[range(5, 1, true)], Some(20)),
        Ok(Locked::Waiting)
    );
    assert_eq!(
        table.lock(3, &[range(0, 1, true)], Some(30)),
        Ok(Locked::Waiting)
    );
    assert_eq!(
        table.lock(2, &[range(8, 1, false)], Some(20)),
        Err(NtStatus::INVALID_PARAMETER),
        "an id already waiting"
    );
    assert!(table.take_settled().is_empty());
    table.unlock(1, &[(0, 10)]).expect("unlocked");
    assert_eq!(
        table.take_settled(),
        [
            Settled {
                id: 20,
                result: Ok(())
            },
            Settled {
                id: 30,
                result: Ok(())
            },
        ],
        "in the order they queued, each now unopposed"
    );
    assert_eq!(table.check_read(1, 5, 1), Err(NtStatus::FILE_LOCK_CONFLICT));
    assert!(table.waits.is_empty());
}

#[test]
fn closing_an_open_grants_what_it_held_back_and_cancels_what_it_awaited() {
    let mut table = opened(&[1, 2, 3]);
    table.lock(1, &[range(0, 10, true)], None).expect("locked");
    table.lock(2, &[range(20, 10, true)], None).expect("locked");
    assert_eq!(
        table.lock(2, &[range(0, 1, true)], Some(21)),
        Ok(Locked::Waiting)
    );
    assert_eq!(
        table.lock(3, &[range(25, 1, false)], Some(31)),
        Ok(Locked::Waiting)
    );
    table.release(2);
    assert_eq!(
        table.take_settled(),
        [
            Settled {
                id: 21,
                result: Err(NtStatus::CANCELLED)
            },
            Settled {
                id: 31,
                result: Ok(())
            },
        ]
    );
    assert_eq!(
        table.lock(3, &[range(5, 1, false)], Some(32)),
        Ok(Locked::Waiting)
    );
    assert!(table.cancel(32));
    assert!(!table.cancel(32), "once");
    assert_eq!(
        table.take_settled(),
        [Settled {
            id: 32,
            result: Err(NtStatus::CANCELLED)
        }]
    );
    table.release(1);
    table.release(3);
    assert!(table.streams.is_empty());
    assert!(table.opens.is_empty());
    assert!(table.waits.is_empty());
}

#[test]
fn a_long_lock_is_found_however_far_before_a_range_it_starts() {
    let mut table = opened(&[1, 2]);
    table
        .lock(1, &[range(0, 1 << 40, true)], None)
        .expect("locked");
    for offset in (0..20).map(|step| step * 1000) {
        table
            .lock(2, &[range((1 << 41) + offset, 10, false)], None)
            .expect("past it");
    }
    assert_eq!(
        table.check_write(2, (1 << 40) - 1, 1),
        Err(NtStatus::FILE_LOCK_CONFLICT)
    );
    table.unlock(1, &[(0, 1 << 40)]).expect("unlocked");
    assert_eq!(
        table.streams.get(&FILE).map(|stream| stream.widest),
        Some(10)
    );
    assert_eq!(table.check_write(1, 1 << 39, 1), Ok(()));
    assert_eq!(
        table.check_write(1, (1 << 41) + 5, 1),
        Err(NtStatus::FILE_LOCK_CONFLICT)
    );
}

#[test]
fn locks_are_refused_where_they_cannot_be() {
    let mut table = opened(&[1]);
    assert_eq!(
        table.lock(1, &[range(u64::MAX, 2, true)], None),
        Err(NtStatus::INVALID_LOCK_RANGE)
    );
    assert_eq!(
        table.lock(1, &[range(u64::MAX, 1, true)], None),
        Ok(Locked::Granted),
        "the last byte itself"
    );
    assert_eq!(
        table.lock(9, &[range(0, 1, true)], None),
        Err(NtStatus::FILE_CLOSED)
    );
    assert_eq!(
        table.lock(1, &[range(0, 1, true), range(5, 1, true)], Some(1)),
        Err(NtStatus::INVALID_PARAMETER),
        "only one range may wait"
    );
    table
        .admit(OTHER_FILE, 2, read(), all_sharing(), true)
        .expect("a directory");
    assert_eq!(
        table.lock(2, &[range(0, 1, false)], None),
        Err(NtStatus::INVALID_PARAMETER)
    );
    let many: Vec<LockRange> = (0..MAX_LOCKS_PER_OPEN as u64)
        .map(|at| range(at * 2 + 10, 1, false))
        .collect();
    assert_eq!(
        table.lock(1, &many, None),
        Err(NtStatus::INSUFFICIENT_RESOURCES),
        "past the bound, counting the one it holds"
    );
    assert_eq!(
        table.lock(1, &many[1..], None),
        Ok(Locked::Granted),
        "up to it"
    );
}
