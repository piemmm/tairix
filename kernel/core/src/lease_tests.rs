use super::*;
use crate::filelock::mint_owner;

const PINNED: NodeId = NodeId::from_raw(41);
const LIMIT: u64 = 8;

const READ: Access = Access {
    read: true,
    write: false,
};
const WRITE: Access = Access {
    read: true,
    write: true,
};

/// A registration of the test's own, so no other test's opens or leases
/// share its accounting, and two processes no other test names.
struct Rig {
    volume: Arc<VolumeNodes>,
    holder: ProcessId,
    other: ProcessId,
}

impl Rig {
    fn new() -> Self {
        Self {
            volume: Arc::new(VolumeNodes::new(3)),
            holder: ProcessId(crate::test_boot::claim_task()),
            other: ProcessId(crate::test_boot::claim_peer_task()),
        }
    }

    fn open(&self, process: ProcessId, access: Access) -> Counted {
        counted_on(&self.volume, PINNED, mint_owner(), process, access)
            .expect("room")
            .expect("counted")
    }

    fn conflict(&self, process: ProcessId, need: Need, now: u64) -> (Wait, bool) {
        conflict(&self.volume, PINNED, process, need, now)
    }

    fn force(&self, process: ProcessId, need: Need, now: u64) -> Option<Forced> {
        force(&self.volume, PINNED, process, need, now)
    }

    /// Descriptions counted, and leases held, on the node.
    fn counted(&self) -> (u32, usize) {
        counted_on_node(&self.volume, PINNED)
    }
}

fn rwh() -> LeaseLevel {
    LeaseLevel::from_bits(7).expect("a level")
}

fn take(counted: &Counted, level: LeaseLevel) -> Result<Set, Errno> {
    set(counted, level, LIMIT, Ok(()))
}

/// The deadline a pending break gives, whatever its node's key.
fn until(wait: Wait) -> Option<u64> {
    match wait {
        Wait::Until { deadline, .. } => Some(deadline),
        Wait::Clear => None,
    }
}

#[test]
fn a_read_lease_waits_for_no_other_processs_writer_and_a_write_lease_for_no_other_open() {
    let rig = Rig::new();
    let reader = rig.open(rig.holder, READ);
    let own_writer = rig.open(rig.holder, WRITE);
    assert_eq!(
        take(&reader, LeaseLevel::READ),
        Ok(Set::Raised),
        "its own writer is no other's"
    );
    let other = rig.open(rig.other, READ);
    assert_eq!(take(&own_writer, LeaseLevel::READ_WRITE), Err(Errno::Busy));
    drop(other);
    assert_eq!(take(&own_writer, LeaseLevel::READ_WRITE), Ok(Set::Raised));
    let _writer = rig.open(rig.other, WRITE);
    let late = rig.open(rig.holder, READ);
    assert_eq!(
        take(&late, LeaseLevel::READ),
        Err(Errno::Busy),
        "another process writes"
    );
    assert_eq!(
        take(&reader, LeaseLevel::READ_WRITE),
        Err(Errno::PermissionDenied),
        "a reading description caches no writes"
    );
    assert_eq!(usage(rig.holder), 2);
}

#[test]
fn another_processs_open_breaks_a_lease_to_what_it_leaves_room_for() {
    let rig = Rig::new();
    let holder = rig.open(rig.holder, WRITE);
    assert_eq!(take(&holder, rwh()), Ok(Set::Raised));
    assert!(leases_present());

    assert_eq!(
        rig.conflict(rig.holder, Need::Write, 5),
        (Wait::Clear, false),
        "never its own"
    );
    let (wait, started) = rig.conflict(rig.other, Need::Read, 100);
    assert_eq!(until(wait), Some(100 + LEASE_BREAK_NS));
    assert!(started);
    assert!(breaking(&holder));
    assert_eq!(
        status(&holder),
        LeaseStatus {
            held: rwh(),
            breaking_to: Some(LeaseLevel::READ_HANDLE),
        },
        "a reader takes write caching away and leaves the rest"
    );
    assert_eq!(
        take(&holder, rwh()),
        Ok(Set::Lowered),
        "holding still is no ack"
    );
    assert!(breaking(&holder));

    let (later, started) = rig.conflict(rig.other, Need::Write, 900);
    assert_eq!(later, wait, "the same node, by the first break's deadline");
    assert!(!started, "the break was already started");
    assert_eq!(status(&holder).breaking_to, Some(LeaseLevel::NONE));
    assert_eq!(
        take(&holder, LeaseLevel::READ_HANDLE),
        Ok(Set::Lowered),
        "not far enough yet"
    );
    let Wait::Until { key, .. } = wait else {
        panic!("a break waits");
    };
    assert_eq!(take(&holder, LeaseLevel::NONE), Ok(Set::BreakEnded(key)));
    assert_eq!(rig.counted(), (1, 0));
    assert_eq!(
        rig.conflict(rig.other, Need::Write, 1_000),
        (Wait::Clear, false)
    );
    assert_eq!(usage(rig.holder), 0);
}

#[test]
fn a_lease_is_never_raised_while_its_break_waits() {
    let rig = Rig::new();
    let holder = rig.open(rig.holder, WRITE);
    assert_eq!(take(&holder, LeaseLevel::READ), Ok(Set::Raised));
    let _ = rig.conflict(rig.other, Need::Write, 0);
    assert_eq!(take(&holder, LeaseLevel::READ_WRITE), Err(Errno::Busy));
}

#[test]
fn the_kernel_lowers_a_lease_whose_holder_let_the_deadline_pass() {
    let rig = Rig::new();
    let holder = rig.open(rig.holder, WRITE);
    assert_eq!(take(&holder, LeaseLevel::READ_WRITE), Ok(Set::Raised));
    let Some(deadline) = until(rig.conflict(rig.other, Need::Read, 7).0) else {
        panic!("a break waits");
    };
    assert_eq!(
        rig.force(rig.other, Need::Read, deadline - 1),
        None,
        "not before its time"
    );
    assert_eq!(
        rig.force(rig.other, Need::Read, deadline)
            .map(|forced| forced.holder),
        Some(rig.holder),
        "the holder is named"
    );
    assert_eq!(
        rig.force(rig.other, Need::Read, deadline),
        None,
        "lowered once"
    );
    assert_eq!(
        status(&holder),
        LeaseStatus {
            held: LeaseLevel::READ,
            breaking_to: Some(LeaseLevel::READ),
        },
        "lowered, with the acknowledgement still owed"
    );
    assert!(breaking(&holder), "the holder is told as of any break");
    assert_eq!(
        rig.conflict(rig.other, Need::Read, deadline),
        (Wait::Clear, false)
    );
    assert_eq!(
        take(&holder, LeaseLevel::READ_WRITE),
        Err(Errno::Busy),
        "nothing is raised before the acknowledgement"
    );
    let Wait::Until { key, .. } = rig.conflict(rig.other, Need::Write, deadline).0 else {
        panic!("a writer still waits on the read caching");
    };
    assert!(
        rig.force(rig.other, Need::Write, deadline).is_some(),
        "a stronger need gets no fresh grace from a break that ran out"
    );
    assert_eq!(
        take(&holder, LeaseLevel::NONE),
        Ok(Set::BreakEnded(key)),
        "the acknowledgement"
    );
    assert_eq!(rig.counted(), (1, 0));
}

#[test]
fn a_name_change_takes_only_the_handle() {
    let rig = Rig::new();
    let holder = rig.open(rig.holder, WRITE);
    assert_eq!(take(&holder, LeaseLevel::READ_WRITE), Ok(Set::Raised));
    assert_eq!(
        rig.conflict(rig.other, Need::Name, 0),
        (Wait::Clear, false),
        "no handle held"
    );
    assert_eq!(take(&holder, rwh()), Ok(Set::Raised));
    let (wait, _) = rig.conflict(rig.other, Need::Name, 0);
    assert_eq!(until(wait), Some(LEASE_BREAK_NS));
    assert_eq!(status(&holder).breaking_to, Some(LeaseLevel::READ_WRITE));
}

#[test]
fn closing_releases_the_lease_and_the_count() {
    let rig = Rig::new();
    let holder = rig.open(rig.holder, WRITE);
    let reader = rig.open(rig.holder, READ);
    assert_eq!(rig.counted(), (2, 0));
    assert_eq!(take(&holder, LeaseLevel::READ), Ok(Set::Raised));
    let _ = rig.conflict(rig.other, Need::Write, 0);
    drop(holder);
    assert_eq!(rig.counted(), (1, 0), "the lease went with its description");
    assert_eq!(usage(rig.holder), 0);
    assert_eq!(
        rig.conflict(rig.other, Need::Write, 0),
        (Wait::Clear, false),
        "nothing left to break"
    );
    assert_eq!(status(&reader), LeaseStatus::default());
    drop(reader);
    assert_eq!(
        rig.counted(),
        (0, 0),
        "the node's entry goes with its last open"
    );
}

#[test]
fn leases_are_held_within_the_processs_bound() {
    let rig = Rig::new();
    let first = rig.open(rig.holder, READ);
    let second = rig.open(rig.holder, READ);
    assert_eq!(set(&first, LeaseLevel::READ, 1, Ok(())), Ok(Set::Raised));
    assert_eq!(
        set(&second, LeaseLevel::READ, 1, Ok(())),
        Err(Errno::LimitExceeded)
    );
    assert_eq!(
        set(&first, LeaseLevel::READ_HANDLE, 1, Ok(())),
        Ok(Set::Raised)
    );
    assert_eq!(usage(rig.holder), 1, "raising a held lease takes no second");
    assert_eq!(
        set(&second, LeaseLevel::READ, 0, Ok(())),
        Err(Errno::LimitExceeded),
        "a zero bound holds none"
    );
}

#[test]
fn the_bound_spans_every_volume_a_process_holds_leases_on() {
    let rig = Rig::new();
    let elsewhere = Arc::new(VolumeNodes::new(4));
    let here = rig.open(rig.holder, READ);
    let there = counted_on(&elsewhere, PINNED, mint_owner(), rig.holder, READ)
        .expect("room")
        .expect("counted");
    assert_eq!(set(&here, LeaseLevel::READ, 1, Ok(())), Ok(Set::Raised));
    assert_eq!(
        set(&there, LeaseLevel::READ, 1, Ok(())),
        Err(Errno::LimitExceeded)
    );
    assert!(
        rig.conflict(rig.other, Need::Write, 0).1,
        "the first volume's lease breaks"
    );
    assert_eq!(
        conflict(&elsewhere, PINNED, rig.other, Need::Write, 0),
        (Wait::Clear, false),
        "one registration's node is not another's, whatever its id"
    );
}

#[test]
fn an_open_reaching_no_data_is_not_counted_and_a_write_lease_ignores_it() {
    let rig = Rig::new();
    let neither = Access {
        read: false,
        write: false,
    };
    assert!(
        counted_on(&rig.volume, PINNED, mint_owner(), rig.other, neither)
            .expect("room")
            .is_none()
    );
    let holder = rig.open(rig.holder, WRITE);
    assert_eq!(rig.counted(), (1, 0));
    assert_eq!(take(&holder, LeaseLevel::READ_WRITE), Ok(Set::Raised));
}

#[test]
fn the_owner_rule_refuses_only_a_raise() {
    let rig = Rig::new();
    let holder = rig.open(rig.holder, WRITE);
    assert_eq!(
        set(
            &holder,
            LeaseLevel::READ,
            LIMIT,
            Err(Errno::PermissionDenied)
        ),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(status(&holder), LeaseStatus::default(), "nothing taken");
    assert_eq!(take(&holder, rwh()), Ok(Set::Raised));
    let (wait, _) = rig.conflict(rig.other, Need::Read, 0);
    let Wait::Until { key, .. } = wait else {
        panic!("a break waits");
    };
    assert_eq!(
        set(
            &holder,
            LeaseLevel::READ_HANDLE,
            LIMIT,
            Err(Errno::PermissionDenied)
        ),
        Ok(Set::BreakEnded(key)),
        "a holder whose file changed hands still answers its break"
    );
    assert_eq!(
        set(&holder, rwh(), LIMIT, Err(Errno::Stale)),
        Err(Errno::Stale),
        "the verdict's own error"
    );
}

#[test]
fn a_break_waits_for_the_earliest_deadline_among_the_holders() {
    let rig = Rig::new();
    let first = rig.open(rig.holder, READ);
    let second = rig.open(rig.other, READ);
    assert_eq!(take(&first, LeaseLevel::READ), Ok(Set::Raised));
    assert_eq!(take(&second, LeaseLevel::READ), Ok(Set::Raised));
    let third = ProcessId(crate::test_boot::claim_peer_task());
    let (first_wait, _) = rig.conflict(rig.other, Need::Write, 10);
    assert_eq!(
        until(first_wait),
        Some(10 + LEASE_BREAK_NS),
        "only the first holder's"
    );
    let (both, started) = rig.conflict(third, Need::Write, 500);
    assert!(started, "the second holder's break begins now");
    assert_eq!(
        until(both),
        Some(10 + LEASE_BREAK_NS),
        "the earlier deadline bounds the wait"
    );
}

#[test]
fn a_process_counts_the_breaks_it_owes_until_each_is_answered() {
    let rig = Rig::new();
    let first = rig.open(rig.holder, WRITE);
    let second = rig.open(rig.holder, READ);
    assert_eq!(take(&first, LeaseLevel::READ_WRITE), Ok(Set::Raised));
    assert_eq!(take(&second, LeaseLevel::READ), Ok(Set::Raised));
    assert_eq!(breaks_pending(rig.holder), 0);
    let Some(deadline) = until(rig.conflict(rig.other, Need::Write, 0).0) else {
        panic!("both break");
    };
    assert_eq!(breaks_pending(rig.holder), 2, "one per lease");
    let _ = rig.conflict(rig.other, Need::Write, 5);
    assert_eq!(
        breaks_pending(rig.holder),
        2,
        "joining a break owes nothing more"
    );
    assert!(rig.force(rig.other, Need::Write, deadline).is_some());
    assert_eq!(
        breaks_pending(rig.holder),
        2,
        "a forced lowering is still owed"
    );
    assert_eq!(take(&second, LeaseLevel::NONE).map(|_| ()), Ok(()));
    assert_eq!(breaks_pending(rig.holder), 1);
    drop(first);
    assert_eq!(
        breaks_pending(rig.holder),
        0,
        "a close answers what it held"
    );
    assert_eq!(usage(rig.holder), 0);
}

#[test]
fn the_break_generation_moves_when_a_break_starts_asks_for_less_or_is_forced() {
    let rig = Rig::new();
    assert_eq!(break_generation(rig.holder), 0, "no lease, no generation");
    let holder = rig.open(rig.holder, WRITE);
    assert_eq!(take(&holder, rwh()), Ok(Set::Raised));
    assert_eq!(break_generation(rig.holder), 0, "a take is no break");
    let _ = rig.conflict(rig.other, Need::Read, 10);
    let started = break_generation(rig.holder);
    assert_ne!(started, 0);
    let _ = rig.conflict(rig.other, Need::Read, 20);
    assert_eq!(
        break_generation(rig.holder),
        started,
        "the same ask moves nothing"
    );
    let Wait::Until { key, .. } = rig.conflict(rig.other, Need::Write, 30).0 else {
        panic!("a writer waits");
    };
    let lowered = break_generation(rig.holder);
    assert_ne!(lowered, started, "asking for less");
    assert!(rig
        .force(rig.other, Need::Write, 10 + LEASE_BREAK_NS)
        .is_some());
    let forced = break_generation(rig.holder);
    assert_ne!(forced, lowered, "forced");
    assert_eq!(take(&holder, LeaseLevel::NONE), Ok(Set::BreakEnded(key)));
    assert_eq!(
        break_generation(rig.holder),
        0,
        "no lease left, no generation"
    );
}
