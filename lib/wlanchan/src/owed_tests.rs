//! What is held for the service: order, folding, the bound, and posting
//! through every refusal a port can answer.

use alloc::vec::Vec;

use tairix_abi::driver::wlan_channel::{ScanStatus, WlanEvent};
use tairix_abi::ipc::IPC_MEMORY_RETRY_NS;
use tairix_abi::Errno;

use super::{Flushed, Owed, EVENTS_HELD};

const PORT: u64 = 9;

/// Everything `owed` posts to a port that takes it all.
fn taken(owed: &mut Owed) -> Vec<Vec<u8>> {
    let mut inbox = Vec::new();
    let flushed = owed.flush(PORT, |port, frame| {
        assert_eq!(port, PORT);
        inbox.push(frame.to_vec());
        Ok(())
    });
    assert_eq!(flushed, Flushed::Settled);
    inbox
}

fn decoded(frames: &[Vec<u8>]) -> Vec<WlanEvent<'_>> {
    frames
        .iter()
        .map(|frame| WlanEvent::decode(frame).unwrap())
        .collect()
}

#[test]
fn state_events_supersede_their_own_kind_and_steps_never_fold() {
    let mut owed = Owed::default();
    owed.push(&WlanEvent::Signal { signal_dbm: -70 });
    owed.push(&WlanEvent::EapolRx {
        join: 1,
        frame: &[1],
    });
    owed.push(&WlanEvent::EapolRx {
        join: 1,
        frame: &[2],
    });
    owed.push(&WlanEvent::Signal { signal_dbm: -60 });
    owed.push(&WlanEvent::ScanDone {
        id: 1,
        status: ScanStatus::Complete,
    });
    owed.push(&WlanEvent::ScanDone {
        id: 2,
        status: ScanStatus::Aborted,
    });
    let frames = taken(&mut owed);
    assert_eq!(
        decoded(&frames),
        [
            WlanEvent::EapolRx {
                join: 1,
                frame: &[1]
            },
            WlanEvent::EapolRx {
                join: 1,
                frame: &[2]
            },
            WlanEvent::Signal { signal_dbm: -60 },
            WlanEvent::ScanDone {
                id: 2,
                status: ScanStatus::Aborted
            },
        ],
        "the newest of each state, behind what came first"
    );
    assert!(taken(&mut owed).is_empty());
}

#[test]
fn past_the_bound_the_oldest_is_given_up_and_counted() {
    let mut owed = Owed::default();
    for join in 0..u32::try_from(EVENTS_HELD).unwrap() + 3 {
        owed.push(&WlanEvent::PortAuthorized { join });
    }
    assert_eq!(owed.lost_to_report(), Some(3));
    assert_eq!(owed.lost_to_report(), None, "reported once per doubling");
    let frames = taken(&mut owed);
    assert_eq!(frames.len(), EVENTS_HELD);
    assert_eq!(decoded(&frames)[0], WlanEvent::PortAuthorized { join: 3 });
}

#[test]
fn a_full_port_holds_the_rest_in_order_until_its_room_wake() {
    let mut owed = Owed::default();
    for join in 0..3 {
        owed.push(&WlanEvent::PortAuthorized { join });
    }
    let mut inbox = Vec::new();
    let flushed = owed.flush(PORT, |_, frame| {
        if inbox.len() == 1 {
            return Err(Errno::WouldBlock);
        }
        inbox.push(frame.to_vec());
        Ok(())
    });
    assert_eq!(flushed, Flushed::Settled);
    assert_eq!(inbox.len(), 1);
    assert!(owed.wants_room() && !owed.starved());
    owed.push(&WlanEvent::PortAuthorized { join: 3 });
    assert!(
        taken(&mut owed).is_empty(),
        "nothing overtakes an event waiting on room"
    );
    let mut later = Vec::new();
    owed.retry_room(PORT, |_, frame| {
        later.push(frame.to_vec());
        Ok(())
    });
    assert!(!owed.wants_room());
    assert_eq!(
        decoded(&later),
        [1, 2, 3].map(|join| WlanEvent::PortAuthorized { join })
    );
}

#[test]
fn a_port_short_of_kernel_memory_is_retried_after_the_pause() {
    let mut owed = Owed::default();
    owed.push(&WlanEvent::RadioChanged { on: true });
    let refused = owed.flush(PORT, |_, _| Err(Errno::OutOfMemory));
    assert_eq!(refused, Flushed::Settled);
    assert!(owed.starved());
    assert_eq!(owed.next_retry(100), Some(IPC_MEMORY_RETRY_NS));
    assert_eq!(owed.next_retry(150), Some(IPC_MEMORY_RETRY_NS - 50));
    let mut inbox = Vec::new();
    let mut take = |_: u64, frame: &[u8]| {
        inbox.push(frame.to_vec());
        Ok(())
    };
    owed.retry_starved(150, PORT, &mut take);
    assert!(owed.starved(), "the pause has not run");
    owed.retry_starved(100 + IPC_MEMORY_RETRY_NS, PORT, &mut take);
    assert!(!owed.starved());
    assert_eq!(owed.next_retry(100 + IPC_MEMORY_RETRY_NS), None);
    assert_eq!(decoded(&inbox), [WlanEvent::RadioChanged { on: true }]);
}

#[test]
fn a_room_member_that_cannot_be_armed_falls_back_to_the_timed_retry() {
    let mut owed = Owed::default();
    owed.push(&WlanEvent::RadioChanged { on: false });
    owed.flush(PORT, |_, _| Err(Errno::LimitExceeded));
    assert!(owed.wants_room());
    owed.watch_refused();
    assert!(owed.starved() && !owed.wants_room());
    assert_eq!(owed.next_retry(0), Some(IPC_MEMORY_RETRY_NS));
}

#[test]
fn an_event_refused_for_good_is_given_up_and_the_rest_still_go() {
    let mut owed = Owed::default();
    owed.push(&WlanEvent::PortAuthorized { join: 1 });
    owed.push(&WlanEvent::PortAuthorized { join: 2 });
    let mut inbox = Vec::new();
    let flushed = owed.flush(PORT, |_, frame| {
        if WlanEvent::decode(frame) == Ok(WlanEvent::PortAuthorized { join: 1 }) {
            return Err(Errno::PermissionDenied);
        }
        inbox.push(frame.to_vec());
        Ok(())
    });
    assert_eq!(flushed, Flushed::Settled);
    assert_eq!(decoded(&inbox), [WlanEvent::PortAuthorized { join: 2 }]);
    assert_eq!(owed.lost_to_report(), Some(1));
}

#[test]
fn a_gone_port_is_reported_and_clearing_forgets_everything() {
    let mut owed = Owed::default();
    owed.push(&WlanEvent::PortAuthorized { join: 1 });
    assert_eq!(
        owed.flush(PORT, |_, _| Err(Errno::NotFound)),
        Flushed::PortGone
    );
    owed.flush(PORT, |_, _| Err(Errno::WouldBlock));
    assert!(owed.wants_room());
    owed.clear();
    assert!(!owed.wants_room() && !owed.starved());
    assert!(taken(&mut owed).is_empty());
}
