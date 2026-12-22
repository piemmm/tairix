//! What the bar shows of each landed trip: the radio it speaks for, whether
//! the session may change it, and when a radio first appears.

use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::net_ipc::IF_NAME_LEN;
use tairix_abi::wlan::{IfName, JoinFailure, JoinOutcome, WlanAccess, WlanState, WlanStatus};
use tairix_abi::Errno;
use tairix_wlanclient::trip::{Answer, Fresh};
use tairix_wlanclient::WlanError;

use super::WifiSession;

fn iface(name: &str) -> IfName {
    let mut out = [0u8; IF_NAME_LEN];
    out[..name.len()].copy_from_slice(name.as_bytes());
    out
}

fn status(name: &str, radio: bool, state: WlanState) -> WlanStatus {
    WlanStatus {
        iface: iface(name),
        radio,
        state,
        attempt: 0,
        outcome: JoinOutcome::None,
        failure: JoinFailure::None,
        failure_code: 0,
        link: None,
        scans: 0,
        asked: tairix_abi::wlan::AskedJoin::NONE,
    }
}

fn answer(access: Result<WlanAccess, WlanError>, radios: Vec<WlanStatus>) -> Answer {
    Answer {
        refused: None,
        joined: None,
        access,
        radios: Ok(radios),
        networks_of: None,
        networks: Ok(Vec::new()),
        known: Ok(Vec::new()),
        fresh: Fresh::ALL,
    }
}

/// Land `answer` on a session whose trip is out.
fn land(session: &mut WifiSession, answer: Answer) -> super::Landed {
    session.refresh();
    let _ = session.next_job();
    session.landed(answer)
}

/// Regression: a networks read that failed reached the bar as no networks
/// around.
#[test]
fn a_networks_read_that_failed_reaches_the_bar_as_a_failure() {
    let mut session = WifiSession::new();
    let mut failed = answer(
        Ok(WlanAccess::Control),
        vec![status("wlan0", true, WlanState::Idle)],
    );
    failed.networks = Err(WlanError::Unreachable(Errno::TimedOut));
    let shown = land(&mut session, failed)
        .shown
        .expect("the radio is shown");
    assert_eq!(shown.networks, Err(WlanError::Unreachable(Errno::TimedOut)));
}

#[test]
fn the_bar_speaks_for_the_primary_radio_and_says_whether_it_may_change_it() {
    let mut session = WifiSession::new();
    let radios = vec![
        status("wlan0", false, WlanState::Off),
        status("wlan1", true, WlanState::Idle),
    ];
    let shown = land(
        &mut session,
        answer(Ok(WlanAccess::Control), radios.clone()),
    )
    .shown
    .expect("a radio");
    assert_eq!(shown.status.iface, iface("wlan1"));
    assert!(shown.may_change);
    let shown = land(&mut session, answer(Ok(WlanAccess::Read), radios))
        .shown
        .expect("read");
    assert!(!shown.may_change);
}

#[test]
fn a_radio_the_session_may_not_read_or_did_not_read_is_none() {
    let mut session = WifiSession::new();
    let radios = vec![status("wlan0", true, WlanState::Idle)];
    assert_eq!(
        land(&mut session, answer(Ok(WlanAccess::None), radios.clone())).shown,
        None
    );
    assert_eq!(
        land(
            &mut session,
            answer(Err(WlanError::Unreachable(Errno::NotFound)), radios)
        )
        .shown,
        None
    );
    let mut unread = answer(Ok(WlanAccess::Control), Vec::new());
    unread.radios = Err(WlanError::Unreachable(Errno::TimedOut));
    assert_eq!(land(&mut session, unread).shown, None);
}

#[test]
fn a_radio_appearing_is_told_once() {
    let mut session = WifiSession::new();
    let radios = vec![status("wlan0", true, WlanState::Idle)];
    assert!(
        land(
            &mut session,
            answer(Ok(WlanAccess::Control), radios.clone())
        )
        .appeared
    );
    assert!(
        !land(
            &mut session,
            answer(Ok(WlanAccess::Control), radios.clone())
        )
        .appeared
    );
    assert!(!land(&mut session, answer(Ok(WlanAccess::None), radios.clone())).appeared);
    assert!(
        land(&mut session, answer(Ok(WlanAccess::Control), radios)).appeared,
        "back after going"
    );
}
