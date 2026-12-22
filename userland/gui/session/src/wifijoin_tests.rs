//! The join window: what it asks for each network, the join its fields ask
//! for or why they ask for none, and its arm.

use alloc::vec::Vec;

use tairix_abi::input::{KeyInput, KeyValue, Modifiers, NamedKeyCode, PhysicalKey};
use tairix_abi::net_ipc::IF_NAME_LEN;
use tairix_abi::wlan::{
    Band, BandSet, IfName, SecurityClass, SecurityFamily, Ssid, WlanNetworkRecord,
};
use tairix_wm::Compositor;

use super::{JoinOutcome, JoinTarget, JoinWindow, ALERT_ARM_NS};
use crate::shell::DesktopShell;
use crate::tests::headless_desktop;

fn iface() -> IfName {
    let mut name = [0u8; IF_NAME_LEN];
    name[..5].copy_from_slice(b"wlan0");
    name
}

fn office(security: SecurityClass) -> JoinTarget {
    JoinTarget::Seen {
        iface: iface(),
        network: WlanNetworkRecord {
            ssid: Ssid::new(b"office").unwrap(),
            security,
            signal_dbm: -60,
            quality: 80,
            bands: BandSet::of(Band::Ghz5),
            bss_count: 1,
            known: false,
            connected: false,
        },
    }
}

fn pressed(key: KeyValue) -> KeyInput {
    KeyInput::Pressed {
        key: Some(key),
        modifiers: Modifiers::default(),
        physical: PhysicalKey::A,
    }
}

/// Type `text` into the field the keyboard rests on, at `now_ns`.
fn typed(
    window: &mut JoinWindow,
    text: &str,
    now_ns: u64,
    (shell, comp): (&DesktopShell, &Compositor),
) {
    for ch in text.chars() {
        assert!(window
            .key(&pressed(KeyValue::Char(ch)), now_ns, shell, comp)
            .is_none());
    }
}

fn opened(target: JoinTarget) -> (JoinWindow, DesktopShell, Compositor) {
    let (mut shell, mut comp) = headless_desktop();
    let mut window = JoinWindow::open(target, &mut shell, &mut comp).expect("a window");
    window.stamp(0);
    (window, shell, comp)
}

const ARMED: u64 = ALERT_ARM_NS;

#[test]
fn a_secured_network_asks_for_its_passphrase_and_joins_with_it() {
    let (mut window, mut shell, mut comp) = opened(office(SecurityClass::Wpa3Personal));
    assert_eq!(
        comp.window_frame(window.wm())
            .expect("framed as a dialog")
            .title_bar()
            .title(),
        "Desktop \u{2014} Join Wi-Fi Network"
    );
    assert_eq!(
        shell.router().focused(),
        Some(window.wm()),
        "it takes the keyboard"
    );
    typed(&mut window, "staple gun ink", ARMED, (&shell, &comp));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    let Some(JoinOutcome::Join(ask)) = window.key(&enter, ARMED, &shell, &comp) else {
        panic!("Enter joins");
    };
    assert_eq!(ask.network.ssid.as_bytes(), b"office");
    assert_eq!(ask.network.family, SecurityFamily::Personal);
    assert_eq!(&ask.passphrase[..], b"staple gun ink");
    assert!(ask.remember);
    assert!(!ask.hidden);
    window.close(&mut shell, &mut comp);
}

#[test]
fn a_network_whose_name_mixes_scripts_is_said_to_maybe_not_be_what_it_looks_like() {
    let JoinTarget::Seen { iface, mut network } = office(SecurityClass::Wpa2Personal) else {
        unreachable!("a network in range");
    };
    network.ssid = Ssid::new("h\u{043e}me".as_bytes()).unwrap();
    let (window, mut shell, mut comp) = opened(JoinTarget::Seen { iface, network });
    assert_eq!(
        window.form.dialog().message(),
        Some(
            "\u{201c}h\u{043e}me\u{201d} asks for a passphrase. Name mixes scripts: \
             it may not be the network it looks like."
        )
    );
    window.close(&mut shell, &mut comp);
}

#[test]
fn a_passphrase_the_network_cannot_use_is_refused_in_the_window() {
    let (mut window, shell, comp) = opened(office(SecurityClass::Wpa2Personal));
    typed(&mut window, "short", ARMED, (&shell, &comp));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    assert!(window.key(&enter, ARMED, &shell, &comp).is_none());
    assert_eq!(
        window.form.dialog().reason(),
        Some("The passphrase is not one this network can use.")
    );
    typed(&mut window, " enough", ARMED, (&shell, &comp));
    assert_eq!(window.form.dialog().reason(), None, "an edit takes it back");
}

#[test]
fn nothing_answers_before_the_window_arms_and_escape_cancels() {
    let (mut window, shell, comp) = opened(office(SecurityClass::Wpa2Personal));
    typed(&mut window, "correct horse", 0, (&shell, &comp));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    assert!(window.key(&enter, ARMED - 1, &shell, &comp).is_none());
    let escape = pressed(KeyValue::Named(NamedKeyCode::Escape));
    assert!(matches!(
        window.key(&escape, ARMED, &shell, &comp),
        Some(JoinOutcome::Cancelled)
    ));
}

#[test]
fn another_network_is_named_and_may_be_open() {
    let (mut window, shell, comp) = opened(JoinTarget::Other { iface: iface() });
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    assert!(window.key(&enter, ARMED, &shell, &comp).is_none());
    assert_eq!(
        window.form.dialog().reason(),
        Some("Type the network's name.")
    );
    typed(&mut window, "attic", ARMED, (&shell, &comp));
    assert!(
        window.key(&enter, ARMED, &shell, &comp).is_none(),
        "no passphrase yet"
    );
    // Down to the security choice, then the second choice: none.
    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let _ = window.key(&down, ARMED, &shell, &comp);
    let _ = window.key(
        &pressed(KeyValue::Named(NamedKeyCode::Enter)),
        ARMED,
        &shell,
        &comp,
    );
    let _ = window.key(&down, ARMED, &shell, &comp);
    let _ = window.key(
        &pressed(KeyValue::Named(NamedKeyCode::Enter)),
        ARMED,
        &shell,
        &comp,
    );
    assert_eq!(window.other_family(), Some(SecurityFamily::Open));
    // Enter on the choice opens it again; from the name it joins.
    let up = pressed(KeyValue::Named(NamedKeyCode::Up));
    let _ = window.key(&up, ARMED, &shell, &comp);
    let joined: Vec<JoinOutcome> = window
        .key(&enter, ARMED, &shell, &comp)
        .into_iter()
        .collect();
    let [JoinOutcome::Join(ask)] = joined.as_slice() else {
        panic!("an open network is joined with nothing typed");
    };
    assert_eq!(ask.network.ssid.as_bytes(), b"attic");
    assert_eq!(ask.network.family, SecurityFamily::Open);
    assert!(ask.passphrase.is_empty());
    assert!(ask.hidden);
}

#[test]
fn the_window_is_announced_once_shown_and_armed() {
    let (mut shell, mut comp) = headless_desktop();
    let mut windows = super::JoinWindows::default();
    assert!(windows.open(office(SecurityClass::Wpa2Personal), &mut shell, &mut comp));
    let mut announced = 0;
    windows.report_newly_shown(0, true, || announced += 1);
    assert_eq!(announced, 0, "not stamped, so not armed");
    windows.stamp(0);
    windows.report_newly_shown(ARMED - 1, true, || announced += 1);
    assert_eq!(announced, 0);
    assert_eq!(windows.shown_deadline(), Some(ARMED));
    windows.report_newly_shown(ARMED, false, || announced += 1);
    windows.report_newly_shown(ARMED + 1, true, || announced += 1);
    assert_eq!(announced, 1);
    assert_eq!(windows.shown_deadline(), None);
}
