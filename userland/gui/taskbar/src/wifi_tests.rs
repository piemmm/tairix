//! The bar's Wi-Fi: the glyph the radio shows, the readout's lines for it,
//! and the panel a primary press on the network signal opens.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::driver::net::MacAddress;
use tairix_abi::net_ipc::{
    NetAddrFamily, NetAddrState, NetIfAddr, NetIfKind, NetInterfaceStateRecord, IF_NAME_LEN,
    NET_IF_MAX_ADDRS,
};
use tairix_abi::switchboard_ipc::NetworkReport;
use tairix_abi::wlan::{
    Band, BandSet, Channel, ChannelWidth, JoinFailure, JoinOutcome, NetworkKey, SecurityClass,
    SecurityFamily, Ssid, WlanLink, WlanNetworkRecord, WlanState, WlanStatus,
};
use tairix_abi::Errno;
use tairix_controls::damage::Repaint;
use tairix_geometry::{Point, Rect, Scale};
use tairix_icon::{IconArtwork, IconKind, NoArtwork};
use tairix_input::{InputEvent, Key, Modifiers, NamedKey, PointerButton, PointerFocus};
use tairix_raster::{Color, Surface};
use tairix_theme::Theme;

use super::{WifiAction, WifiState, WlanError, PANEL_NETWORKS_MAX};
use crate::input::{TaskbarInput, TaskbarResponse};
use crate::network::NetworkStatus;
use crate::notifications::StatusKind;
use crate::render::TaskbarRenderer;
use crate::taskbar::{Taskbar, TaskbarConfig};
use crate::tests::{landed_class_artwork, painted, pixels_moved, test_icon_cache, ClassArtwork};

fn iface() -> [u8; IF_NAME_LEN] {
    let mut name = [0u8; IF_NAME_LEN];
    name[..5].copy_from_slice(b"wlan0");
    name
}

fn link(ssid: &[u8], quality: u8) -> WlanLink {
    WlanLink {
        network: NetworkKey {
            ssid: Ssid::new(ssid).unwrap(),
            family: SecurityFamily::Personal,
        },
        security: SecurityClass::Wpa2Personal,
        bssid: MacAddress::new([2, 0, 0, 0, 0, 1]),
        channel: Channel::new(Band::Ghz5, 36).unwrap(),
        width: ChannelWidth::Mhz80,
        signal_dbm: -60,
        quality,
        tx_rate_kbps: 0,
        private: true,
        address: MacAddress::new([6, 1, 2, 3, 4, 5]),
        since_ns: 1,
    }
}

fn status(radio: bool, state: WlanState, link: Option<WlanLink>) -> WlanStatus {
    WlanStatus {
        iface: iface(),
        radio,
        state,
        attempt: 0,
        outcome: JoinOutcome::None,
        failure: JoinFailure::None,
        failure_code: 0,
        link,
        scans: 0,
        asked: tairix_abi::wlan::AskedJoin::NONE,
    }
}

fn network(ssid: &[u8], security: SecurityClass, quality: u8) -> WlanNetworkRecord {
    WlanNetworkRecord {
        ssid: Ssid::new(ssid).unwrap(),
        security,
        signal_dbm: -60,
        quality,
        bands: BandSet::of(Band::Ghz5),
        bss_count: 1,
        known: false,
        connected: false,
    }
}

/// The networks `state` read.
fn listing(state: &mut WifiState) -> &mut Vec<WlanNetworkRecord> {
    state.networks.as_mut().expect("the networks were read")
}

pub(crate) fn joined() -> WifiState {
    let mut home = network(b"home", SecurityClass::Wpa2Personal, 90);
    home.connected = true;
    home.known = true;
    WifiState {
        status: status(true, WlanState::Connected, Some(link(b"home", 90))),
        networks: Ok(alloc::vec![
            network(b"cafe", SecurityClass::Open, 40),
            home,
            network(b"office", SecurityClass::Wpa3Personal, 70),
        ]),
        may_change: true,
    }
}

fn interface(name: &str, kind: NetIfKind, connected: bool) -> NetInterfaceStateRecord {
    let mut bytes = [0u8; IF_NAME_LEN];
    bytes[..name.len()].copy_from_slice(name.as_bytes());
    let mut addrs = [NetInterfaceStateRecord::EMPTY_ADDR; NET_IF_MAX_ADDRS];
    addrs[0] = NetIfAddr {
        family: NetAddrFamily::V4,
        prefix: 24,
        state: NetAddrState::Preferred,
        addr: [10, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        temporary: false,
    };
    NetInterfaceStateRecord {
        name: bytes,
        kind,
        link_up: connected,
        addr_count: 1,
        addrs,
        discovery: tairix_abi::net_ipc::DiscoveryPosture::Browse,
    }
}

fn signal(status: &NetworkStatus) -> Option<StatusKind> {
    status.signal().map(|signal| signal.kind)
}

#[test]
fn the_radio_shows_its_strength_joining_nothing_or_off() {
    let mut state = joined();
    assert_eq!(state.signal(), StatusKind::Wifi(3));
    state.status.link = Some(link(b"home", 30));
    assert_eq!(state.signal(), StatusKind::Wifi(1));
    state.status.state = WlanState::Joining;
    assert_eq!(state.signal(), StatusKind::WifiJoining);
    state.status = status(true, WlanState::Idle, None);
    assert_eq!(state.signal(), StatusKind::WifiDisconnected);
    state.status.radio = false;
    assert_eq!(state.signal(), StatusKind::WifiOff);
}

#[test]
fn a_wire_that_is_connected_is_shown_before_the_radio() {
    let mut network = NetworkStatus::default();
    assert_eq!(signal(&network), None, "nothing to speak of");
    assert!(network.adopt_wifi(Some(&joined())));
    assert_eq!(
        signal(&network),
        Some(StatusKind::Wifi(3)),
        "the radio alone"
    );
    let wired = interface("eth0", NetIfKind::Ethernet, true);
    let radio = interface("wlan0", NetIfKind::Wireless, true);
    assert!(network.adopt(Some(NetworkReport::measured(&[wired, radio]))));
    assert_eq!(signal(&network), Some(StatusKind::Network));
    let unplugged = interface("eth0", NetIfKind::Ethernet, false);
    assert!(network.adopt(Some(NetworkReport::measured(&[unplugged, radio]))));
    assert_eq!(signal(&network), Some(StatusKind::Wifi(3)));
    assert!(network.adopt_wifi(None));
    assert_eq!(
        signal(&network),
        Some(StatusKind::Network),
        "an unreadable radio's interface still connects the machine"
    );
}

#[test]
fn only_what_is_drawn_moves_the_signal() {
    let mut network = NetworkStatus::default();
    let mut state = joined();
    assert!(network.adopt_wifi(Some(&state)));
    state.status.scans += 1;
    state.status.attempt += 1;
    state.networks = Ok(Vec::new());
    assert!(
        !network.adopt_wifi(Some(&state)),
        "nothing the bar draws moved"
    );
    if let Some(link) = state.status.link.as_mut() {
        link.tx_rate_kbps += 1_000;
        link.signal_dbm -= 2;
        link.bssid = MacAddress::new([2, 0, 0, 0, 0, 9]);
        link.since_ns += 1;
    }
    assert!(
        !network.adopt_wifi(Some(&state)),
        "the readout states none of the link's rate, access point or dBm"
    );
}

/// A reading moving only what no row draws — a network's dBm, a quality
/// within its bar, its access points counted — leaves the panel as built.
#[test]
fn a_reading_that_moves_no_bar_leaves_the_panel_as_built() {
    let mut bar = bar_with(Some(joined()));
    let mut input = TaskbarInput::new();
    let _ = open_panel(&mut bar, &mut input);
    let _ = bar.take_repaint();
    let mut drifted = joined();
    for network in listing(&mut drifted) {
        network.signal_dbm -= 1;
        network.bss_count += 1;
        network.quality += 2;
    }
    assert!(!bar.set_wifi(Some(drifted.clone()), Scale::ONE));
    let mut stronger = drifted;
    listing(&mut stronger)[0].quality = 90;
    assert!(
        bar.set_wifi(Some(stronger), Scale::ONE),
        "cafe gains its bars"
    );
}

fn facts(network: &NetworkStatus) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    for fact in network.facts().facts() {
        rows.push((String::from(fact.label()), String::from(fact.value())));
    }
    rows
}

#[test]
fn the_readout_names_the_network_beneath_its_radio() {
    let mut network = NetworkStatus::default();
    let radio = interface("wlan0", NetIfKind::Wireless, true);
    assert!(network.adopt(Some(NetworkReport::measured(&[radio]))));
    assert!(network.adopt_wifi(Some(&joined())));
    let rows = facts(&network);
    let labels: Vec<&str> = rows.iter().map(|(label, _)| label.as_str()).collect();
    assert_eq!(
        labels,
        ["wlan0", "Network", "Signal", "Security", "Channel", "IPv4"]
    );
    assert_eq!(rows[1].1, "home");
    assert_eq!(rows[2].1, "Excellent (90%)");
    assert_eq!(rows[3].1, "WPA2 Personal");
    assert_eq!(rows[4].1, "36 (5 GHz)");

    let mut alone = NetworkStatus::default();
    let mut off = joined();
    off.status = status(false, WlanState::Off, None);
    assert!(alone.adopt_wifi(Some(&off)));
    let rows = facts(&alone);
    assert_eq!(
        rows,
        [
            (String::from("wlan0"), String::from("Wi-Fi")),
            (String::from("Wi-Fi"), String::from("Off")),
        ],
        "a radio the report does not name is still stated"
    );
}

fn bar_with(state: Option<WifiState>) -> Taskbar {
    let mut bar = Taskbar::new(
        TaskbarConfig::bottom_bar(1000, 800),
        &Theme::dark().floating(),
    );
    let _ = bar.set_wifi(state, Scale::ONE);
    let _ = bar.take_repaint();
    bar
}

fn centre(rect: Rect) -> Point {
    Point::new(
        rect.left() + i32::try_from(rect.width / 2).unwrap_or(0),
        rect.top() + i32::try_from(rect.height / 2).unwrap_or(0),
    )
}

const PRESS: InputEvent = InputEvent::PointerPressed {
    button: PointerButton::Primary,
};
const RELEASE: InputEvent = InputEvent::PointerReleased {
    button: PointerButton::Primary,
};

/// A primary click at `at`, answering what the release asked.
fn click(input: &mut TaskbarInput, bar: &mut Taskbar, at: Point) -> TaskbarResponse {
    let _ = input.handle(InputEvent::PointerMoved { to: at }, bar, Scale::ONE, 0);
    let pressed = input.handle(PRESS, bar, Scale::ONE, 0);
    let released = input.handle(RELEASE, bar, Scale::ONE, 0);
    if pressed == TaskbarResponse::Ignored {
        released
    } else {
        pressed
    }
}

fn open_panel(bar: &mut Taskbar, input: &mut TaskbarInput) -> TaskbarResponse {
    let signal = bar.layout(Scale::ONE).notifications[0];
    click(input, bar, centre(signal))
}

/// The readout and the panel hang from the same signal, so one still up over
/// the panel covers the networks it lists. A hand resting on the signal it
/// just clicked never holds quite still: no motion under the open panel may
/// bring the readout back.
#[test]
fn the_press_that_opens_the_panel_takes_the_readout_down_for_as_long_as_it_is_open() {
    let mut bar = bar_with(Some(joined()));
    let mut input = TaskbarInput::new();
    let signal = centre(bar.layout(Scale::ONE).notifications[0]);
    let nudged = Point::new(signal.x + 1, signal.y);
    let rest = |input: &mut TaskbarInput, bar: &mut Taskbar, to: Point| {
        let _ = input.handle(InputEvent::PointerMoved { to }, bar, Scale::ONE, 0);
        bar.network_readout_layout(Scale::ONE).is_some()
    };
    assert!(rest(&mut input, &mut bar, signal), "the hover opens it");
    let _ = bar.take_repaint();

    let _ = input.handle(PRESS, &mut bar, Scale::ONE, 0);
    assert!(bar.wifi().is_open());
    assert!(bar.network_readout_layout(Scale::ONE).is_none());
    assert_eq!(bar.take_repaint().network, Repaint::Whole);
    assert!(!rest(&mut input, &mut bar, nudged), "a nudge while held");
    let _ = input.handle(RELEASE, &mut bar, Scale::ONE, 0);
    assert!(!rest(&mut input, &mut bar, signal), "a nudge once released");
    input.set_pointer_focus(PointerFocus::Left, &mut bar, Scale::ONE);
    input.set_pointer_focus(PointerFocus::Entered { at: signal }, &mut bar, Scale::ONE);
    assert!(
        bar.network_readout_layout(Scale::ONE).is_none(),
        "an arrival"
    );
    assert!(
        bar.take_repaint().network.is_clean(),
        "nothing of the readout's was redrawn under the panel"
    );

    let _ = key(&mut input, &mut bar, Key::Named(NamedKey::Escape));
    assert!(!bar.wifi().is_open());
    assert!(
        bar.network_readout_layout(Scale::ONE).is_none(),
        "closing the panel is no gesture toward the signal"
    );
    assert!(rest(&mut input, &mut bar, nudged), "the next motion is");
}

#[test]
fn a_primary_press_on_the_signal_opens_the_panel_and_looks_around() {
    let mut bar = bar_with(Some(joined()));
    let mut input = TaskbarInput::new();
    assert_eq!(
        open_panel(&mut bar, &mut input),
        TaskbarResponse::Wifi(WifiAction::Scan { iface: iface() })
    );
    assert!(bar.wifi().is_open());
    assert!(bar.modal_open());
    assert_eq!(
        bar.take_repaint().wifi,
        tairix_controls::damage::Repaint::Whole
    );
}

#[test]
fn with_no_radio_the_press_stays_inert() {
    let mut bar = bar_with(None);
    let report = NetworkReport::measured(&[interface("eth0", NetIfKind::Ethernet, true)]);
    assert!(bar.set_network(Some(report), Scale::ONE));
    let mut input = TaskbarInput::new();
    assert_eq!(open_panel(&mut bar, &mut input), TaskbarResponse::Ignored);
    assert!(!bar.wifi().is_open());
}

#[test]
fn the_joined_network_leads_then_the_remembered_then_the_strongest() {
    let mut state = joined();
    let mut known = network(b"library", SecurityClass::Wpa2Personal, 20);
    known.known = true;
    let listing = listing(&mut state);
    listing.push(known);
    listing.push(network(b"legacy", SecurityClass::Unsupported, 99));
    listing.push(network(b"", SecurityClass::Open, 80));
    let mut bar = bar_with(Some(state));
    let _ = open_panel(&mut bar, &mut TaskbarInput::new());
    let names: Vec<&[u8]> = bar
        .wifi()
        .listed()
        .iter()
        .map(|network| network.ssid.as_bytes())
        .collect();
    assert_eq!(
        names,
        [&b"home"[..], b"library", b"office", b"cafe", b"legacy",],
        "a network that hides its name is joined by name instead"
    );
    let mut crowded = joined();
    crowded.networks = Ok((0..20u8)
        .map(|at| network(&[b'a' + at], SecurityClass::Open, at))
        .collect());
    let mut bar = bar_with(Some(crowded));
    let _ = open_panel(&mut bar, &mut TaskbarInput::new());
    assert_eq!(bar.wifi().listed().len(), PANEL_NETWORKS_MAX);
}

/// Regression: every reading built the panel's rows, though the panel is
/// closed nearly all the time; a closed panel builds them as it opens.
#[test]
fn a_closed_panel_builds_its_rows_as_it_opens() {
    let mut bar = bar_with(Some(joined()));
    assert!(bar.wifi().listed().is_empty(), "nothing built while closed");
    let mut stronger = joined();
    listing(&mut stronger)[0].quality = 90;
    let _ = bar.set_wifi(Some(stronger), Scale::ONE);
    assert!(bar.wifi().listed().is_empty());
    let _ = open_panel(&mut bar, &mut TaskbarInput::new());
    let names: Vec<&[u8]> = bar
        .wifi()
        .listed()
        .iter()
        .map(|network| network.ssid.as_bytes())
        .collect();
    assert_eq!(
        names,
        [&b"home"[..], b"cafe", b"office"],
        "built from the latest reading"
    );
}

#[test]
fn each_control_asks_for_its_own_act() {
    let mut bar = bar_with(Some(joined()));
    bar.set_settings_installed(true);
    let mut input = TaskbarInput::new();
    let _ = open_panel(&mut bar, &mut input);
    let layout = bar.wifi_layout(Scale::ONE).expect("open");
    let office = bar.wifi().listed()[1];
    assert_eq!(office.ssid.as_bytes(), b"office");

    assert_eq!(
        click(&mut input, &mut bar, centre(layout.toggle)),
        TaskbarResponse::Wifi(WifiAction::SetRadio {
            iface: iface(),
            on: false
        })
    );
    assert!(
        bar.wifi().is_open(),
        "the radio turning is watched in place"
    );
    assert_eq!(
        click(
            &mut input,
            &mut bar,
            centre(layout.disconnect.expect("joined"))
        ),
        TaskbarResponse::Wifi(WifiAction::Disconnect { iface: iface() })
    );
    assert_eq!(
        click(&mut input, &mut bar, centre(layout.rows[0])),
        TaskbarResponse::Ignored,
        "the network joined is not joined again"
    );
    assert_eq!(
        click(&mut input, &mut bar, centre(layout.rows[1])),
        TaskbarResponse::Wifi(WifiAction::Join {
            iface: iface(),
            network: office
        })
    );
    assert!(!bar.wifi().is_open(), "a join carries the user on");

    let _ = open_panel(&mut bar, &mut input);
    let layout = bar.wifi_layout(Scale::ONE).expect("open");
    assert_eq!(
        click(&mut input, &mut bar, centre(layout.other)),
        TaskbarResponse::Wifi(WifiAction::JoinOther { iface: iface() })
    );
    let _ = open_panel(&mut bar, &mut input);
    let layout = bar.wifi_layout(Scale::ONE).expect("open");
    assert_eq!(
        click(&mut input, &mut bar, centre(layout.settings)),
        TaskbarResponse::Wifi(WifiAction::OpenSettings)
    );
}

#[test]
fn nothing_moves_between_a_press_and_its_release() {
    let mut bar = bar_with(Some(joined()));
    let mut input = TaskbarInput::new();
    let _ = open_panel(&mut bar, &mut input);
    let layout = bar.wifi_layout(Scale::ONE).expect("open");
    let office = bar.wifi().listed()[1];
    assert_eq!(office.ssid.as_bytes(), b"office");
    let _ = input.handle(
        InputEvent::PointerMoved {
            to: centre(layout.rows[1]),
        },
        &mut bar,
        Scale::ONE,
        0,
    );
    let _ = input.handle(PRESS, &mut bar, Scale::ONE, 0);
    let mut reading = joined();
    reading.status.scans += 1;
    assert!(!bar.set_wifi(Some(reading.clone()), Scale::ONE));
    listing(&mut reading)[2].quality = 10;
    assert!(
        !bar.set_wifi(Some(reading), Scale::ONE),
        "a reading that would reorder the rows waits for the release"
    );
    assert_eq!(bar.wifi().listed()[1], office);
    assert_eq!(
        input.handle(RELEASE, &mut bar, Scale::ONE, 0),
        TaskbarResponse::Wifi(WifiAction::Join {
            iface: iface(),
            network: office
        }),
        "the press made before the readings joins what it was made on"
    );
    assert_eq!(
        (bar.wifi().listed()[1].ssid, bar.wifi().listed()[1].quality),
        (office.ssid, 10),
        "the reading is shown once the press ends, in place under the pointer"
    );
}

#[test]
fn a_hover_redraws_only_the_rows_it_crosses() {
    let mut bar = bar_with(Some(joined()));
    let mut input = TaskbarInput::new();
    let _ = open_panel(&mut bar, &mut input);
    let layout = bar.wifi_layout(Scale::ONE).expect("open");
    let panel = layout.panel;
    let row = |at: usize| crate::layout::local_rect(layout.rows[at], panel.origin);
    let _ = bar.take_repaint();
    let mut hover = |at: usize| {
        let to = centre(layout.rows[at]);
        let _ = input.handle(InputEvent::PointerMoved { to }, &mut bar, Scale::ONE, 0);
        bar.take_repaint().wifi.area(panel.width, panel.height)
    };
    for (owed, rows) in [(hover(0), &[0][..]), (hover(1), &[0, 1][..])] {
        let mut beyond = owed.clone();
        for at in rows {
            beyond.subtract(row(*at));
        }
        assert!(beyond.is_empty(), "only rows {rows:?} are drawn again");
        assert!(owed.intersects(row(rows[rows.len() - 1])));
    }
}

#[test]
fn a_count_no_part_shows_leaves_the_panel_as_built() {
    let mut bar = bar_with(Some(joined()));
    let mut input = TaskbarInput::new();
    let _ = open_panel(&mut bar, &mut input);
    let built = bar.wifi().listed().as_ptr();
    let mut counted = joined();
    counted.status.scans += 4;
    counted.status.attempt += 2;
    counted.status.failure_code = 17;
    if let Some(link) = counted.status.link.as_mut() {
        link.tx_rate_kbps += 6_000;
        link.channel = Channel::new(Band::Ghz5, 36).expect("a channel");
    }
    let _ = bar.set_wifi(Some(counted.clone()), Scale::ONE);
    assert_eq!(
        bar.wifi().listed().as_ptr(),
        built,
        "nothing the panel shows moved, so nothing was built again"
    );
    listing(&mut counted)[2].quality = 10;
    assert!(bar.set_wifi(Some(counted), Scale::ONE));
    assert_eq!(bar.wifi().listed()[2].quality, 10);
}

#[test]
fn a_press_the_desktop_takes_leaves_the_panel_following_readings() {
    let mut bar = bar_with(Some(joined()));
    let mut input = TaskbarInput::new();
    let _ = open_panel(&mut bar, &mut input);
    let layout = bar.wifi_layout(Scale::ONE).expect("open");
    let to = centre(layout.rows[1]);
    let _ = input.handle(InputEvent::PointerMoved { to }, &mut bar, Scale::ONE, 0);
    let _ = input.handle(PRESS, &mut bar, Scale::ONE, 0);
    input.cancel_press(&mut bar, Scale::ONE);
    let mut fading = joined();
    listing(&mut fading)[2].quality = 10;
    assert!(
        bar.set_wifi(Some(fading), Scale::ONE),
        "no press holds the panel still once the desktop took it"
    );
    assert_eq!(
        input.handle(RELEASE, &mut bar, Scale::ONE, 0),
        TaskbarResponse::Ignored,
        "the cancelled press joins nothing"
    );
}

#[test]
fn a_press_the_panel_closed_under_acts_on_no_release_after_it_reopens() {
    let mut bar = bar_with(Some(joined()));
    let mut input = TaskbarInput::new();
    let _ = open_panel(&mut bar, &mut input);
    let row = centre(bar.wifi_layout(Scale::ONE).expect("open").rows[1]);
    let _ = input.handle(
        InputEvent::PointerMoved { to: row },
        &mut bar,
        Scale::ONE,
        0,
    );
    let _ = input.handle(PRESS, &mut bar, Scale::ONE, 0);
    let _ = key(&mut input, &mut bar, Key::Named(NamedKey::Escape));
    assert!(!bar.wifi().is_open());
    assert_ne!(bar.open_wifi(Scale::ONE), crate::wifi::Opened::No);
    let row = centre(bar.wifi_layout(Scale::ONE).expect("open").rows[1]);
    let _ = input.handle(
        InputEvent::PointerMoved { to: row },
        &mut bar,
        Scale::ONE,
        0,
    );
    assert_eq!(
        input.handle(RELEASE, &mut bar, Scale::ONE, 0),
        TaskbarResponse::Ignored
    );
}

#[test]
fn a_row_that_appears_under_the_pointer_takes_a_click_made_without_a_move() {
    let landing = {
        let mut probe = bar_with(Some(joined()));
        let _ = open_panel(&mut probe, &mut TaskbarInput::new());
        let office = probe.wifi().listed()[1];
        assert_eq!(office.ssid.as_bytes(), b"office");
        (
            centre(probe.wifi_layout(Scale::ONE).expect("open").rows[1]),
            office,
        )
    };
    let mut off = joined();
    off.status = status(false, WlanState::Idle, None);
    let mut bar = bar_with(Some(off));
    let mut input = TaskbarInput::new();
    let _ = open_panel(&mut bar, &mut input);
    assert!(bar.wifi().listed().is_empty());
    let (at, office) = landing;
    let _ = input.handle(InputEvent::PointerMoved { to: at }, &mut bar, Scale::ONE, 0);
    assert!(bar.set_wifi(Some(joined()), Scale::ONE));
    let _ = input.handle(PRESS, &mut bar, Scale::ONE, 0);
    assert_eq!(
        input.handle(RELEASE, &mut bar, Scale::ONE, 0),
        TaskbarResponse::Wifi(WifiAction::Join {
            iface: iface(),
            network: office
        })
    );
}

#[test]
fn the_list_holds_its_order_while_the_pointer_rests_on_it() {
    let mut bar = bar_with(Some(joined()));
    let mut input = TaskbarInput::new();
    let _ = open_panel(&mut bar, &mut input);
    let layout = bar.wifi_layout(Scale::ONE).expect("open");
    let names = |bar: &Taskbar| -> Vec<Vec<u8>> {
        bar.wifi()
            .listed()
            .iter()
            .map(|network| network.ssid.as_bytes().to_vec())
            .collect()
    };
    assert_eq!(names(&bar), [&b"home"[..], b"office", b"cafe"]);
    let _ = input.handle(
        InputEvent::PointerMoved {
            to: centre(layout.rows[2]),
        },
        &mut bar,
        Scale::ONE,
        0,
    );
    let mut fading = joined();
    listing(&mut fading)[2].quality = 10;
    let _ = bar.set_wifi(Some(fading), Scale::ONE);
    assert_eq!(
        names(&bar),
        [&b"home"[..], b"office", b"cafe"],
        "no row moves under the pointer"
    );
    let _ = bar.take_repaint();
    let _ = input.handle(
        InputEvent::PointerMoved {
            to: centre(layout.toggle),
        },
        &mut bar,
        Scale::ONE,
        0,
    );
    assert_eq!(
        names(&bar),
        [&b"home"[..], b"cafe", b"office"],
        "the reading's own order shows once the pointer leaves the rows"
    );
    let (width, height) = (layout.panel.width, layout.panel.height);
    assert_eq!(
        bar.take_repaint().wifi.area(width, height).rects(),
        [Rect::new(0, 0, width, height)],
        "the rows moved, so the panel is drawn again"
    );
}

/// Regression: the hold followed the rows' hover, which a row that cannot be
/// acted on loses when a reading builds it again, so the next reading
/// reordered the list under a pointer resting on one.
#[test]
fn the_list_holds_its_order_under_a_pointer_on_rows_it_cannot_act_on() {
    let mut reading = joined();
    reading.may_change = false;
    let mut bar = bar_with(Some(reading.clone()));
    let mut input = TaskbarInput::new();
    let _ = open_panel(&mut bar, &mut input);
    let layout = bar.wifi_layout(Scale::ONE).expect("open");
    let names = |bar: &Taskbar| -> Vec<Vec<u8>> {
        bar.wifi()
            .listed()
            .iter()
            .map(|network| network.ssid.as_bytes().to_vec())
            .collect()
    };
    let _ = input.handle(
        InputEvent::PointerMoved {
            to: centre(layout.rows[2]),
        },
        &mut bar,
        Scale::ONE,
        0,
    );
    listing(&mut reading)[1].quality = 20;
    let _ = bar.set_wifi(Some(reading.clone()), Scale::ONE);
    assert_eq!(
        names(&bar),
        [&b"home"[..], b"office", b"cafe"],
        "built again"
    );
    listing(&mut reading)[2].quality = 10;
    let _ = bar.set_wifi(Some(reading), Scale::ONE);
    assert_eq!(
        names(&bar),
        [&b"home"[..], b"office", b"cafe"],
        "no row moves under a pointer resting on the list"
    );
}

/// Regression: the bar's button said *Disconnect* while a join was under
/// way, where the Settings pane said *Stop Joining*.
#[test]
fn the_leave_button_says_what_leaving_does() {
    let label = |bar: &Taskbar| match bar.wifi().disconnect.content() {
        tairix_controls::ButtonContent::Label(label) => label.clone(),
        _ => String::new(),
    };
    let mut joining = joined();
    joining.status.state = WlanState::Joining;
    let mut bar = bar_with(Some(joining));
    let _ = open_panel(&mut bar, &mut TaskbarInput::new());
    assert_eq!(label(&bar), "Stop Joining");
    assert!(
        bar.set_wifi(Some(joined()), Scale::ONE),
        "the button says otherwise now"
    );
    assert_eq!(label(&bar), "Disconnect");
}

#[test]
fn settings_not_installed_is_not_offered() {
    let mut bar = bar_with(Some(joined()));
    let mut input = TaskbarInput::new();
    let _ = open_panel(&mut bar, &mut input);
    let layout = bar.wifi_layout(Scale::ONE).expect("open");
    assert_eq!(
        click(&mut input, &mut bar, centre(layout.settings)),
        TaskbarResponse::Ignored
    );
    assert!(bar.wifi().is_open());
}

#[test]
fn a_session_left_reading_sees_every_control_denied_and_why() {
    let mut state = joined();
    state.may_change = false;
    let mut bar = bar_with(Some(state));
    bar.set_settings_installed(true);
    let mut input = TaskbarInput::new();
    assert_eq!(
        open_panel(&mut bar, &mut input),
        TaskbarResponse::Ignored,
        "a session that may not change the radio asks it for nothing"
    );
    let layout = bar.wifi_layout(Scale::ONE).expect("open");
    assert!(layout.notice.is_some());
    let disconnect = layout.disconnect.expect("joined");
    for part in [layout.toggle, disconnect, layout.rows[1], layout.other] {
        assert_eq!(
            click(&mut input, &mut bar, centre(part)),
            TaskbarResponse::Ignored
        );
    }
    assert!(bar.wifi().is_open());
    assert_eq!(
        click(&mut input, &mut bar, centre(layout.settings)),
        TaskbarResponse::Wifi(WifiAction::OpenSettings),
        "Settings asks the wireless service for nothing, so it still opens"
    );
}

/// Regression: a listing that could not be read showed as no networks
/// around, with nothing to say it had failed.
#[test]
fn a_listing_that_could_not_be_read_says_so() {
    let mut state = joined();
    state.networks = Err(WlanError::Unreachable(Errno::TimedOut));
    let mut bar = bar_with(Some(state));
    let mut input = TaskbarInput::new();
    let _ = open_panel(&mut bar, &mut input);
    assert!(bar.wifi().listed().is_empty());
    assert_eq!(
        bar.wifi().notice.as_deref(),
        Some("Networks could not be listed: the wireless service did not answer in time.")
    );
    assert!(bar.wifi_layout(Scale::ONE).expect("open").notice.is_some());
}

/// A network whose name passes for another's: a Cyrillic letter in a Latin
/// name, or the name of one the machine knows with a space after it.
#[test]
fn a_name_that_may_pass_for_another_is_marked() {
    let state = joined();
    let mut twin = network("h\u{043e}me".as_bytes(), SecurityClass::Wpa2Personal, 95);
    assert_eq!(
        super::standing(&twin, &state),
        Some(tairix_visible::MIXED_SCRIPTS)
    );
    twin.known = true;
    assert_eq!(
        super::standing(&twin, &state),
        Some(tairix_visible::MIXED_SCRIPTS),
        "remembered or not"
    );
    let spaced = network(b"home ", SecurityClass::Wpa2Personal, 95);
    assert_eq!(super::standing(&spaced, &state), None);
    let mut bar = bar_with(Some(WifiState {
        networks: Ok(alloc::vec![spaced]),
        ..state
    }));
    let mut input = TaskbarInput::new();
    let _ = open_panel(&mut bar, &mut input);
    assert_eq!(bar.wifi().rows[0].label(), "home\\x20", "its space shown");
}

#[test]
fn the_panel_says_what_the_radio_does_in_the_one_wording() {
    let mut state = joined();
    assert_eq!(state.headline(), "Connected to \u{201c}home\u{201d}");
    assert!(state.joined());
    state.status.radio = false;
    assert_eq!(state.headline(), "Off");
    assert!(!state.joined());
}

fn key(input: &mut TaskbarInput, bar: &mut Taskbar, key: Key) -> TaskbarResponse {
    input.handle(
        InputEvent::KeyPressed {
            key,
            modifiers: Modifiers::default(),
        },
        bar,
        Scale::ONE,
        0,
    )
}

#[test]
fn the_keyboard_walks_the_panel_and_acts_where_it_rests() {
    let mut bar = bar_with(Some(joined()));
    let mut input = TaskbarInput::new();
    let _ = open_panel(&mut bar, &mut input);
    // The toggle, *Disconnect*, the joined network, then the next.
    for _ in 0..4 {
        let _ = key(&mut input, &mut bar, Key::Named(NamedKey::Down));
    }
    let office = bar.wifi().listed()[1];
    assert_eq!(
        key(&mut input, &mut bar, Key::Named(NamedKey::Enter)),
        TaskbarResponse::Wifi(WifiAction::Join {
            iface: iface(),
            network: office
        })
    );
    let _ = open_panel(&mut bar, &mut input);
    let _ = key(&mut input, &mut bar, Key::Named(NamedKey::Escape));
    assert!(!bar.wifi().is_open());
}

#[test]
fn a_press_outside_or_the_radio_going_takes_the_panel_down() {
    let mut bar = bar_with(Some(joined()));
    let mut input = TaskbarInput::new();
    let _ = open_panel(&mut bar, &mut input);
    let _ = click(&mut input, &mut bar, Point::new(10, 10));
    assert!(!bar.wifi().is_open());
    let _ = open_panel(&mut bar, &mut input);
    assert!(bar.set_wifi(None, Scale::ONE));
    assert!(!bar.wifi().is_open());
    assert!(bar.wifi_layout(Scale::ONE).is_none());
}

#[test]
fn the_open_panel_reports_each_listing_once() {
    let mut bar = bar_with(Some(joined()));
    let mut reported = Vec::new();
    bar.report_wifi_listed(|listed| reported.push(listed));
    assert!(
        reported.is_empty(),
        "nothing is listed while the panel is closed"
    );
    let mut input = TaskbarInput::new();
    let _ = open_panel(&mut bar, &mut input);
    bar.report_wifi_listed(|listed| reported.push(listed));
    bar.report_wifi_listed(|listed| reported.push(listed));
    assert_eq!(reported, [3]);
    let mut fewer = joined();
    listing(&mut fewer).pop();
    let _ = bar.set_wifi(Some(fewer), Scale::ONE);
    bar.report_wifi_listed(|listed| reported.push(listed));
    assert_eq!(reported, [3, 2], "a new listing is reported again");
}

/// The guard that keeps the panel's paint and the adopt path together: the
/// networks resolve their strength and padlock from the shared artwork cache
/// as they paint, so every pixel a landed picture moves must lie inside what
/// the adopt names.
#[test]
fn adopting_landed_artwork_covers_every_panel_pixel_it_moves() {
    let scale = Scale::ONE;
    let mut bar = bar_with(Some(joined()));
    let mut input = TaskbarInput::new();
    let _ = open_panel(&mut bar, &mut input);
    let _ = bar.take_repaint();
    let layout = bar.wifi_layout(scale).expect("open");
    let frame = layout.panel;
    let renderer = TaskbarRenderer::new(test_icon_cache());
    let paint = |artwork: &mut dyn IconArtwork| {
        painted(frame, |surface, rects| {
            renderer.paint_wifi(&bar, &layout, scale, artwork, surface, rects);
        })
        .expect("the panel renders")
    };
    let before = paint(&mut NoArtwork);
    let green = Color::rgb(0, 255, 0).premultiply();
    let after = paint(&mut ClassArtwork(
        Surface::filled(8, 8, green).expect("a picture"),
    ));
    let moved = pixels_moved(&before, &after, frame);
    assert!(
        !moved.is_empty(),
        "the fixture must resolve a picture, or it guards nothing"
    );

    bar.adopt_icon_artwork(&landed_class_artwork(&[IconKind::Bell]), scale);
    assert!(
        bar.take_repaint().wifi.is_clean(),
        "a picture the panel draws nowhere costs it nothing"
    );
    bar.adopt_icon_artwork(&landed_class_artwork(&tairix_icon::ICON_KINDS), scale);
    let owed = bar.take_repaint().wifi.area(frame.width, frame.height);
    for point in moved {
        assert!(
            owed.contains(Point::new(point.x - frame.left(), point.y - frame.top())),
            "the paint moved a pixel at {point:?} that the adopt did not name"
        );
    }
}
