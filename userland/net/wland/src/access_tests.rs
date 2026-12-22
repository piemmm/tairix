//! Who may read and who may change the machine's Wi-Fi.

use tairix_abi::seat::{DisplayLease, ReleaseSurface};
use tairix_abi::{
    CapabilityId, CapabilitySummary, Errno, Origin, ProcId, TrustDomain, ORIGIN_CONSOLE_NONE,
};
use tairix_sysconfig::WirelessControl;

use tairix_abi::wlan::WlanAccess;

use super::{access_of, at_the_machine};

const SESSION: ProcId = ProcId::from_raw([0x51; 16]);
const OTHER: ProcId = ProcId::from_raw([0x52; 16]);

fn caller(session: Option<ProcId>, console: u64, caps: &[CapabilityId]) -> Origin {
    let mut held = CapabilitySummary::EMPTY;
    for cap in caps {
        held.insert(*cap);
    }
    let origin = Origin::new(
        TrustDomain::User,
        1000,
        1000,
        40,
        ProcId::from_raw([0x40; 16]),
        held,
        console,
    );
    match session {
        Some(session) => origin.with_login_session(session),
        None => origin,
    }
}

fn held_by(session: ProcId) -> DisplayLease {
    DisplayLease::held(3, session)
}

#[test]
fn the_session_holding_the_display_is_at_the_machine_and_no_other() {
    let desktop = caller(Some(SESSION), ORIGIN_CONSOLE_NONE, &[]);
    assert!(at_the_machine(&desktop, held_by(SESSION)));
    assert!(!at_the_machine(&desktop, held_by(OTHER)));
    let remote = caller(None, ORIGIN_CONSOLE_NONE, &[]);
    assert!(!at_the_machine(&remote, held_by(SESSION)));
}

#[test]
fn a_console_login_is_at_the_machine_while_the_screen_is_the_consoles() {
    let console = caller(Some(SESSION), 0, &[]);
    assert!(at_the_machine(&console, DisplayLease::UNHELD));
    assert!(at_the_machine(
        &console,
        DisplayLease::ended(4, ReleaseSurface::Text)
    ));
    assert!(
        !at_the_machine(&console, DisplayLease::ended(4, ReleaseSurface::Handover)),
        "the screen is changing hands"
    );
    assert!(
        !at_the_machine(&console, held_by(OTHER)),
        "a desktop holds the screen"
    );
    assert!(!at_the_machine(
        &caller(Some(SESSION), ORIGIN_CONSOLE_NONE, &[]),
        DisplayLease::UNHELD
    ));
    assert!(
        !at_the_machine(&caller(None, 0, &[]), DisplayLease::UNHELD),
        "a daemon on the console is nobody's login"
    );
}

#[test]
fn the_policy_decides_what_whoever_is_at_the_machine_may_do() {
    let desktop = caller(Some(SESSION), ORIGIN_CONSOLE_NONE, &[]);
    let lease = held_by(SESSION);
    assert_eq!(
        access_of(&desktop, lease, WirelessControl::Seat),
        WlanAccess::Control
    );
    let locked = access_of(&desktop, lease, WirelessControl::Admin);
    assert_eq!(locked, WlanAccess::Read);
    assert_eq!(locked.admits(WlanAccess::Read), Ok(()));
    assert_eq!(locked.admits(WlanAccess::Control), Err(Errno::ReadOnly));
}

#[test]
fn an_administrator_may_do_anything_and_a_stranger_nothing() {
    let admin = caller(None, ORIGIN_CONSOLE_NONE, &[CapabilityId::NET_ADMIN]);
    assert_eq!(
        access_of(&admin, held_by(OTHER), WirelessControl::Admin),
        WlanAccess::Control
    );
    let stranger = caller(Some(OTHER), ORIGIN_CONSOLE_NONE, &[CapabilityId::NET_RAW]);
    let access = access_of(&stranger, held_by(SESSION), WirelessControl::Seat);
    assert_eq!(access, WlanAccess::None);
    assert_eq!(
        access.admits(WlanAccess::Read),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(
        access.admits(WlanAccess::Control),
        Err(Errno::PermissionDenied)
    );
    let broker = caller(
        None,
        ORIGIN_CONSOLE_NONE,
        &[CapabilityId::SYSINFO_INTROSPECT],
    );
    assert_eq!(
        access_of(&broker, held_by(SESSION), WirelessControl::Seat),
        WlanAccess::Read
    );
}
