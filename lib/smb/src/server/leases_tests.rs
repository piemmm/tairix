use alloc::vec::Vec;

use tairix_abi::time::{Duration64, NANOS_PER_SEC_U64};

use super::{valid, Acked, Expired, Leases};
use crate::file::lease::{LeaseKey, LeaseState, LeaseVersion};
use crate::server::op::LeaseAsk;
use crate::status::NtStatus;

const R: LeaseState = LeaseState::READ;
const RH: LeaseState = LeaseState::READ.with(LeaseState::HANDLE);
const RW: LeaseState = LeaseState::READ.with(LeaseState::WRITE);
const RWH: LeaseState = LeaseState::ALL;
const NONE: LeaseState = LeaseState::from_bits(0);

fn ask(key: u8, state: LeaseState, version: LeaseVersion) -> LeaseAsk {
    LeaseAsk {
        key: [key; 16],
        state,
        parent: Some([0x70; 16]),
        epoch: 7,
        version,
    }
}

fn at(secs: u64) -> Duration64 {
    Duration64::from_nanos(secs * NANOS_PER_SEC_U64)
}

fn opened(
    leases: &mut Leases<u64, u8>,
    key: u8,
    file: u64,
    asked: LeaseState,
    granted: LeaseState,
) {
    let request = ask(key, asked, LeaseVersion::Two);
    leases.begin(&request, file).expect("begun");
    leases.opened(&[key; 16], asked, granted).expect("made");
}

#[test]
fn a_new_lease_starts_from_the_asked_epoch_and_moves_once_with_its_grant() {
    let mut leases: Leases<u64, u8> = Leases::new();
    for (key, version, epoch, parent) in [
        (1, LeaseVersion::Two, 8, Some([0x70; 16])),
        (2, LeaseVersion::One, 0, None),
    ] {
        let request = ask(key, RWH, version);
        leases.begin(&request, u64::from(key)).expect("begun");
        let grant = leases.opened(&[key; 16], RWH, RH).expect("made");
        assert_eq!(grant.state, RH, "no more than the holder can give");
        assert_eq!(
            (grant.epoch, grant.parent, grant.breaking),
            (epoch, parent, false)
        );
    }
    let request = ask(3, RWH, LeaseVersion::Two);
    leases.begin(&request, 3).expect("begun");
    let grant = leases.opened(&[3; 16], RWH, NONE).expect("made");
    assert_eq!(
        (grant.state, grant.epoch),
        (NONE, 7),
        "nothing granted moves nothing"
    );
}

#[test]
fn a_key_names_one_file_and_is_forgotten_with_its_last_open() {
    let mut leases: Leases<u64, u8> = Leases::new();
    opened(&mut leases, 1, 10, R, R);
    let elsewhere = ask(1, R, LeaseVersion::Two);
    assert_eq!(
        leases.begin(&elsewhere, 11),
        Err(NtStatus::INVALID_PARAMETER)
    );
    assert_eq!(leases.on(10).collect::<Vec<LeaseKey>>(), [[1; 16]]);
    *leases.holder_mut(&[1; 16]).expect("held") = 5;
    assert_eq!(
        leases.closed(&[1; 16]),
        Some(5),
        "what was kept comes back with the last open"
    );
    assert!(leases.get(&[1; 16]).is_none());
    assert_eq!(leases.on(10).count(), 0);
    leases.begin(&elsewhere, 11).expect("free again");
    assert_eq!(leases.abandon(&[1; 16]), Some(0));
    assert!(
        leases.get(&[1; 16]).is_none(),
        "an open that failed holds nothing"
    );
    assert_eq!(
        leases.opened(&[1; 16], R, R),
        Err(NtStatus::INVALID_PARAMETER)
    );
}

#[test]
fn a_lease_is_promoted_only_by_asking_a_superset_and_never_while_breaking() {
    let mut leases: Leases<u64, u8> = Leases::new();
    opened(&mut leases, 1, 10, RH, RH);
    let request = ask(1, R, LeaseVersion::Two);
    leases.begin(&request, 10).expect("begun");
    let grant = leases.opened(&[1; 16], R, RWH).expect("made");
    assert_eq!(
        (grant.state, grant.epoch),
        (RH, 8),
        "asking less keeps what is held"
    );
    let request = ask(1, RW, LeaseVersion::Two);
    leases.begin(&request, 10).expect("begun");
    let grant = leases.opened(&[1; 16], RW, RWH).expect("made");
    assert_eq!(grant.state, RH, "RW is no superset of RH");
    let notice = leases.break_to(&[1; 16], R, at(35)).expect("a break");
    assert!(notice.ack_required);
    let request = ask(1, RWH, LeaseVersion::Two);
    leases.begin(&request, 10).expect("begun");
    let grant = leases.opened(&[1; 16], RWH, RWH).expect("made");
    assert_eq!((grant.state, grant.breaking), (RH, true));
}

#[test]
fn asking_write_or_handle_caching_without_read_caching_holds_nothing() {
    assert_eq!(valid(LeaseState::WRITE.with(LeaseState::HANDLE)), NONE);
    assert_eq!(
        valid(LeaseState::from_bits(0xF0 | 1)),
        R,
        "unknown bits are no caching"
    );
    let mut leases: Leases<u64, u8> = Leases::new();
    let request = ask(1, LeaseState::WRITE, LeaseVersion::Two);
    leases.begin(&request, 10).expect("begun");
    let grant = leases
        .opened(&[1; 16], LeaseState::WRITE, RWH)
        .expect("made");
    assert_eq!(grant.state, NONE);
}

#[test]
fn a_read_lease_breaks_at_once_and_a_wider_one_waits_for_its_acknowledgment() {
    let mut leases: Leases<u64, u8> = Leases::new();
    opened(&mut leases, 1, 10, R, R);
    let notice = leases.break_to(&[1; 16], NONE, at(35)).expect("a break");
    assert!(!notice.ack_required);
    assert_eq!((notice.current, notice.new, notice.epoch), (R, NONE, 9));
    assert_eq!(leases.get(&[1; 16]).map(|lease| lease.state), Some(NONE));
    assert_eq!(
        leases.ack(&[1; 16], NONE, at(35)),
        Err(NtStatus::UNSUCCESSFUL)
    );

    opened(&mut leases, 2, 11, RWH, RWH);
    assert!(
        leases.break_to(&[2; 16], RWH, at(35)).is_none(),
        "nothing to take back"
    );
    let notice = leases.break_to(&[2; 16], RH, at(35)).expect("a break");
    assert!(notice.ack_required);
    assert_eq!((notice.current, notice.new), (RWH, RH));
    assert_eq!(leases.deadline(), Some(at(35)));
    assert_eq!(
        leases.ack(&[3; 16], R, at(35)),
        Err(NtStatus::OBJECT_NAME_NOT_FOUND)
    );
    assert_eq!(
        leases.ack(&[2; 16], RWH, at(35)),
        Err(NtStatus::REQUEST_NOT_ACCEPTED)
    );
    assert_eq!(
        leases.ack(&[2; 16], R, at(35)),
        Ok(Acked {
            state: R,
            further: None
        }),
        "less than the break left is accepted"
    );
    assert_eq!(leases.deadline(), None);
}

#[test]
fn a_break_asked_while_one_waits_is_sent_once_the_first_is_acknowledged() {
    let mut leases: Leases<u64, u8> = Leases::new();
    opened(&mut leases, 1, 10, RWH, RWH);
    let first = leases.break_to(&[1; 16], RH, at(35)).expect("a break");
    assert!(
        leases.break_to(&[1; 16], R, at(50)).is_none(),
        "told once only"
    );
    let acked = leases
        .ack(&[1; 16], RH, at(60))
        .expect("held to what was told");
    let further = acked.further.expect("the lower target follows");
    assert_eq!((further.current, further.new), (RH, R));
    assert_eq!(further.epoch, first.epoch.wrapping_add(1));
    assert_eq!(
        leases.deadline(),
        Some(at(60)),
        "a fresh wait for the fresh notice"
    );
    assert_eq!(
        leases.ack(&[1; 16], R, at(60)).map(|acked| acked.further),
        Ok(None)
    );
}

#[test]
fn a_break_left_unacknowledged_drops_the_lease_to_nothing() {
    let mut leases: Leases<u64, u8> = Leases::new();
    opened(&mut leases, 1, 10, RWH, RWH);
    opened(&mut leases, 2, 11, RH, RH);
    leases.break_to(&[1; 16], R, at(35)).expect("a break");
    leases.break_to(&[2; 16], R, at(40)).expect("a break");
    assert_eq!(leases.expire(at(34)), []);
    assert_eq!(
        leases.expire(at(35)),
        [Expired {
            key: [1; 16],
            file: 10
        }]
    );
    assert_eq!(leases.get(&[1; 16]).map(|lease| lease.state), Some(NONE));
    assert_eq!(
        leases.ack(&[1; 16], R, at(70)),
        Err(NtStatus::UNSUCCESSFUL),
        "too late"
    );
    leases.lapse(&[2; 16]);
    assert_eq!(leases.deadline(), None);
    assert_eq!(leases.get(&[2; 16]).map(|lease| lease.state), Some(NONE));
}
