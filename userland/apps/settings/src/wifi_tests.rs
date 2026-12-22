//! Host tests for the Wi-Fi pane: the plates a reading builds, what each
//! control asks of the wireless service, the join typed inline and sent once,
//! the question before a network is forgotten, and what the pane shows at
//! once.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::driver::net::MacAddress;
use tairix_abi::net_ipc::IF_NAME_LEN;
use tairix_abi::window_ipc::{AlertButtonRole, AlertOutcome};
use tairix_abi::wlan::{
    Band, BandSet, Channel, ChannelWidth, IfName, JoinFailure, JoinOutcome, NetworkKey,
    SecurityClass, SecurityFamily, Ssid, WlanAccess, WlanKnownRecord, WlanLink, WlanNetworkRecord,
    WlanState, WlanStatus,
};
use tairix_abi::Errno;
use tairix_controls::{
    AuthorityState, ControlRole, ControlState, FieldAction, FieldControl, FieldGroup, FieldRow,
    SelectionState, TextAction, ValidationState,
};
use tairix_geometry::Scale;
use tairix_wlanclient::trip::{Answer, Asked, Command, Fresh, Job, Unjoinable};
use tairix_wlanclient::WlanError;

use super::{
    forget_question, groups, JoinTarget, Moved, Said, WifiReading, WifiRow, WifiView, FORGET_ANSWER,
};
use crate::form::FormOutcome;
use crate::shell::{Shell, ShellOutcome};
use crate::test_support::{damage, row_at, showing, theme, WIDE};

fn iface(name: &str) -> IfName {
    let mut out = [0u8; IF_NAME_LEN];
    out[..name.len()].copy_from_slice(name.as_bytes());
    out
}

fn ssid(name: &str) -> Ssid {
    Ssid::new(name.as_bytes()).expect("a name")
}

fn key(name: &str, family: SecurityFamily) -> NetworkKey {
    NetworkKey {
        ssid: ssid(name),
        family,
    }
}

fn home() -> NetworkKey {
    key("home", SecurityFamily::Personal)
}

fn link(quality: u8) -> WlanLink {
    WlanLink {
        network: home(),
        security: SecurityClass::Wpa3Personal,
        bssid: MacAddress::new([2, 0, 0, 0, 0, 1]),
        channel: Channel::new(Band::Ghz5, 36).expect("a channel"),
        width: ChannelWidth::Mhz80,
        signal_dbm: -50,
        quality,
        tx_rate_kbps: 0,
        private: true,
        address: MacAddress::new([6, 1, 2, 3, 4, 5]),
        since_ns: 1,
    }
}

fn radio(name: &str, on: bool, state: WlanState, link: Option<WlanLink>) -> WlanStatus {
    WlanStatus {
        iface: iface(name),
        radio: on,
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

fn joined() -> WlanStatus {
    radio("wlan0", true, WlanState::Connected, Some(link(90)))
}

fn seen(name: &str, security: SecurityClass, quality: u8, known: bool) -> WlanNetworkRecord {
    WlanNetworkRecord {
        ssid: ssid(name),
        security,
        signal_dbm: -60,
        quality,
        bands: BandSet::of(Band::Ghz2_4).with(Band::Ghz5),
        bss_count: 1,
        known,
        connected: false,
    }
}

/// What a joined radio sees: the network it joined, an open one, a secured
/// one it does not remember, and one it cannot join.
fn in_range() -> Vec<WlanNetworkRecord> {
    let mut home = seen("home", SecurityClass::Wpa3Personal, 90, true);
    home.connected = true;
    vec![
        home,
        seen("cafe", SecurityClass::Open, 60, false),
        seen("neighbour", SecurityClass::Wpa2Personal, 80, false),
        seen("corp", SecurityClass::Enterprise, 95, false),
    ]
}

fn remembered(name: &str, family: SecurityFamily) -> WlanKnownRecord {
    WlanKnownRecord {
        network: key(name, family),
        autojoin: true,
        hidden: false,
        private: true,
    }
}

fn answer(access: WlanAccess, radios: Vec<WlanStatus>) -> Answer {
    let networks_of = radios.first().map(|status| status.iface);
    Answer {
        refused: None,
        joined: None,
        access: Ok(access),
        radios: Ok(radios),
        networks_of,
        networks: Ok(in_range()),
        known: Ok(vec![remembered("home", SecurityFamily::Personal)]),
        fresh: Fresh::ALL,
    }
}

fn reading(access: WlanAccess, radios: Vec<WlanStatus>) -> WifiReading {
    WifiReading::of(answer(access, radios))
}

fn captions(groups: &[FieldGroup]) -> Vec<&str> {
    groups.iter().map(FieldGroup::caption).collect()
}

fn labels(group: &FieldGroup) -> Vec<&str> {
    group.rows().iter().map(FieldRow::label).collect()
}

fn said(row: &FieldRow) -> &str {
    match row.control() {
        FieldControl::Reading(text) | FieldControl::Unmeasured(text) => text,
        FieldControl::Status(pill) => pill.label(),
        FieldControl::Button(button) => match button.content() {
            tairix_controls::ButtonContent::Label(label) => label,
            _ => "",
        },
        _ => "",
    }
}

fn denied(row: &FieldRow) -> bool {
    let state = row.state();
    !state.enabled && state.authority == AuthorityState::Denied
}

#[test]
fn an_unread_or_unreadable_service_says_so() {
    let (unread, owners) = groups(None, &WifiView::default());
    assert_eq!(captions(&unread), ["WI-FI"]);
    assert_eq!(owners, [vec![WifiRow::Statement(Said::Unread)]]);
    assert_eq!(said(&unread[0].rows()[0]), crate::machine::UNREAD);

    let refused = WlanError::Refused(Errno::PermissionDenied);
    let shut_out = WifiReading::of(Answer {
        refused: None,
        joined: None,
        access: Ok(WlanAccess::None),
        radios: Err(refused),
        networks_of: None,
        networks: Err(refused),
        known: Err(refused),
        fresh: Fresh::ALL,
    });
    let (groups, owners) = groups(Some(&shut_out), &WifiView::default());
    assert_eq!(
        captions(&groups),
        ["WI-FI"],
        "nothing is shown of the radios"
    );
    assert_eq!(owners, [vec![WifiRow::Statement(Said::Radios)]]);
    assert_eq!(said(&groups[0].rows()[0]), alloc::format!("{refused}"));
}

#[test]
fn a_machine_with_no_radio_says_so_and_still_lists_what_it_remembers() {
    let (groups, _) = groups(
        Some(&reading(WlanAccess::Control, Vec::new())),
        &WifiView::default(),
    );
    assert_eq!(captions(&groups), ["WI-FI", "KNOWN NETWORKS"]);
    assert_eq!(said(&groups[0].rows()[0]), "None");
    assert_eq!(labels(&groups[1])[0], "Network");
}

#[test]
fn a_joined_radio_shows_its_connection_and_leaves_it_out_of_what_is_in_range() {
    let reading = reading(WlanAccess::Control, vec![joined()]);
    let (groups, owners) = groups(Some(&reading), &WifiView::default());
    assert_eq!(
        captions(&groups),
        ["WI-FI", "CONNECTION", "NETWORKS", "KNOWN NETWORKS"]
    );
    assert_eq!(labels(&groups[0]), ["Wi-Fi", "Status"]);
    assert_eq!(
        said(&groups[0].rows()[1]),
        "Connected to \u{201c}home\u{201d}"
    );
    assert_eq!(
        labels(&groups[1]),
        [
            "Network",
            "Security",
            "Signal",
            "Channel",
            "Channel width",
            "Address",
            "Access point",
            ""
        ],
        "no transmit rate where the radio reports none"
    );
    assert_eq!(said(&groups[1].rows()[2]), "Excellent (90%)");
    assert_eq!(said(&groups[1].rows()[3]), "36 (5 GHz)");
    assert_eq!(said(&groups[1].rows()[7]), "Disconnect");
    assert_eq!(
        labels(&groups[2]),
        ["neighbour", "cafe", "corp", "Other network"],
        "the joined network is the connection's, so it is not listed again"
    );
    let nearby = groups[2].rows();
    assert_eq!(said(&nearby[0]), "Join\u{2026}", "a passphrase to type");
    assert_eq!(said(&nearby[1]), "Join", "an open network asks nothing");
    assert_eq!(said(&nearby[2]), "Not supported");
    assert_eq!(
        nearby[0].description(),
        Some("WPA2 Personal \u{b7} Excellent signal \u{b7} 2.4 and 5 GHz")
    );
    assert_eq!(owners[2].last(), Some(&WifiRow::Named));
}

#[test]
fn a_reader_who_may_only_look_sees_every_control_denied_but_what_it_shows() {
    let reading = reading(
        WlanAccess::Read,
        vec![joined(), radio("wlan1", false, WlanState::Off, None)],
    );
    let (groups, owners) = groups(Some(&reading), &WifiView::default());
    let row = |owner: WifiRow| {
        owners
            .iter()
            .zip(&groups)
            .find_map(|(owners, group)| {
                owners
                    .iter()
                    .position(|held| *held == owner)
                    .map(|at| group.rows()[at].clone())
            })
            .expect("the row is drawn")
    };
    assert!(denied(&row(WifiRow::Power(iface("wlan0")))));
    assert!(denied(&row(WifiRow::Disconnect(iface("wlan0")))));
    assert!(denied(&row(WifiRow::Named)));
    assert!(denied(&row(WifiRow::Forget)));
    assert!(
        !denied(&row(WifiRow::Device)),
        "which radio is shown is the reader's"
    );
    assert!(!denied(&row(WifiRow::Known)));
}

#[test]
fn another_radio_chosen_shows_its_own_networks_only_once_they_are_read() {
    let reading = reading(
        WlanAccess::Control,
        vec![joined(), radio("wlan1", true, WlanState::Idle, None)],
    );
    let view = WifiView {
        radio: Some(iface("wlan1")),
        ..WifiView::default()
    };
    let (groups, owners) = groups(Some(&reading), &view);
    assert_eq!(labels(&groups[0]), ["Device", "Wi-Fi", "Status"]);
    let FieldControl::Combo(chooser) = groups[0].rows()[0].control() else {
        panic!("the radios are a choice");
    };
    assert_eq!(chooser.selected(), Some(1));
    assert_eq!(captions(&groups), ["WI-FI", "NETWORKS", "KNOWN NETWORKS"]);
    assert_eq!(
        owners[1],
        [WifiRow::Statement(Said::NetworksUnread), WifiRow::Named],
        "the networks read are the other radio's"
    );
}

#[test]
fn an_open_join_asks_for_the_passphrase_beneath_its_network() {
    let reading = reading(WlanAccess::Control, vec![joined()]);
    let neighbour =
        tairix_wlanclient::Sighting::of(&seen("neighbour", SecurityClass::Wpa2Personal, 80, false));
    let view = WifiView {
        open: Some(JoinTarget::Nearby(neighbour)),
        ..WifiView::default()
    };
    let (groups, owners) = groups(Some(&reading), &view);
    let target = JoinTarget::Nearby(neighbour);
    assert_eq!(
        owners[2][..3],
        [
            WifiRow::Nearby(neighbour),
            WifiRow::Passphrase(target),
            WifiRow::Remember(target)
        ]
    );
    let FieldControl::Button(join) = groups[2].rows()[0].control() else {
        panic!("the network's join");
    };
    assert_eq!(join.role(), ControlRole::Recommended);
    assert_eq!(said(&groups[2].rows()[0]), "Join");
    assert!(matches!(
        groups[2].rows()[1].control(),
        FieldControl::Secret(_)
    ));
    assert!(matches!(
        groups[2].rows()[2].control(),
        FieldControl::Checkbox(remember) if remember.selection() == SelectionState::Selected
    ));
}

#[test]
fn a_network_by_name_asks_for_its_name_and_a_passphrase_only_where_it_is_secured() {
    let reading = reading(WlanAccess::Control, vec![joined()]);
    let mut view = WifiView {
        open: Some(JoinTarget::Named),
        ..WifiView::default()
    };
    let (_, owners) = groups(Some(&reading), &view);
    assert!(owners[2].ends_with(&[
        WifiRow::Named,
        WifiRow::NamedName,
        WifiRow::NamedSecurity,
        WifiRow::Passphrase(JoinTarget::Named),
        WifiRow::Remember(JoinTarget::Named),
    ]));
    view.security = 1;
    let (_, owners) = groups(Some(&reading), &view);
    assert!(owners[2].ends_with(&[
        WifiRow::NamedName,
        WifiRow::NamedSecurity,
        WifiRow::Remember(JoinTarget::Named),
    ]));
}

#[test]
fn the_remembered_networks_are_one_choice_and_the_chosen_ones_controls() {
    let mut answer = answer(WlanAccess::Control, vec![joined()]);
    let mut hidden = remembered("home", SecurityFamily::Personal);
    hidden.hidden = true;
    hidden.autojoin = false;
    answer.known = Ok(vec![
        hidden,
        remembered("cafe", SecurityFamily::Personal),
        remembered("cafe", SecurityFamily::Open),
    ]);
    let reading = WifiReading::of(answer);
    let (plates, owners) = groups(Some(&reading), &WifiView::default());
    let known = plates.last().expect("the remembered networks");
    let FieldControl::Combo(chooser) = known.rows()[0].control() else {
        panic!("the remembered networks are a choice");
    };
    assert_eq!(
        chooser.choices(),
        ["cafe (open)", "cafe (secured)", "home"],
        "by name, one remembered both ways told apart"
    );
    assert_eq!(chooser.selected(), Some(0));
    assert_eq!(
        reading
            .chosen_known(&WifiView::default())
            .map(|record| record.network),
        Some(key("cafe", SecurityFamily::Open)),
        "the rows below change the network chosen"
    );
    assert_eq!(
        owners.last().expect("its rows")[1..],
        [WifiRow::Autojoin, WifiRow::Private, WifiRow::Forget]
    );

    let view = WifiView {
        known: Some(home()),
        ..WifiView::default()
    };
    let (plates, _) = groups(Some(&reading), &view);
    let known = plates.last().expect("the remembered networks");
    assert!(known.rows()[0]
        .description()
        .is_some_and(|text| text.contains("name")));
    assert!(matches!(
        known.rows()[1].control(),
        FieldControl::Checkbox(autojoin) if autojoin.selection() == SelectionState::Unselected
    ));
}

#[test]
fn a_refused_join_says_why_on_the_row_at_fault() {
    let reading = reading(WlanAccess::Control, vec![joined()]);
    let view = WifiView {
        open: Some(JoinTarget::Named),
        refused: Some((JoinTarget::Named, Unjoinable::NameTooLong)),
        ..WifiView::default()
    };
    let (groups, owners) = groups(Some(&reading), &view);
    let at = |owner| {
        owners[2]
            .iter()
            .position(|held| *held == owner)
            .expect("drawn")
    };
    let name = &groups[2].rows()[at(WifiRow::NamedName)];
    assert_eq!(
        name.description(),
        Some("A network's name is at most 32 bytes.")
    );
    assert_eq!(name.state().validation, ValidationState::of(false));
    let passphrase = &groups[2].rows()[at(WifiRow::Passphrase(JoinTarget::Named))];
    assert_eq!(passphrase.description(), None);
    assert_ne!(passphrase.state().validation, ValidationState::of(false));
}

#[test]
fn a_failed_join_is_said_beneath_what_the_radio_is_doing() {
    let mut failed = radio("wlan0", true, WlanState::Idle, None);
    failed.outcome = JoinOutcome::Failed;
    failed.failure = JoinFailure::WrongPassphrase;
    let (groups, _) = groups(
        Some(&reading(WlanAccess::Control, vec![failed])),
        &WifiView::default(),
    );
    let status = &groups[0].rows()[1];
    assert_eq!(said(status), "Not connected");
    assert_eq!(
        status.description(),
        Some("The last join failed: the passphrase is not this network's.")
    );
}

#[test]
fn a_change_is_shown_as_the_service_will_hold_it() {
    let mut reading = Rc::new(reading(WlanAccess::Control, vec![joined()]));
    let radio_off = Command::SetRadio {
        iface: iface("wlan0"),
        on: false,
    };
    assert!(WifiReading::apply(&mut reading, &radio_off));
    assert!(!reading.radio_on(iface("wlan0")).expect("listed").1);
    assert!(
        !WifiReading::apply(&mut reading, &radio_off),
        "what it already shows moves nothing"
    );
    assert!(WifiReading::apply(
        &mut reading,
        &Command::SetAutojoin {
            network: home(),
            on: false
        }
    ));
    assert!(WifiReading::apply(
        &mut reading,
        &Command::SetPrivate {
            network: home(),
            on: false
        }
    ));
    let record = reading
        .chosen_known(&WifiView::default())
        .expect("remembered");
    assert!(!record.autojoin && !record.private);
    assert!(!WifiReading::apply(
        &mut reading,
        &Command::SetAutojoin {
            network: key("elsewhere", SecurityFamily::Open),
            on: true
        }
    ));
    assert!(!WifiReading::apply(
        &mut reading,
        &Command::Disconnect(iface("wlan0"))
    ));
}

#[test]
fn a_shared_reading_is_copied_only_for_a_command_that_changes_it() {
    let mut reading = Rc::new(reading(WlanAccess::Control, vec![joined()]));
    let other = Rc::clone(&reading);
    assert!(!WifiReading::apply(
        &mut reading,
        &Command::Disconnect(iface("wlan0"))
    ));
    assert!(
        Rc::ptr_eq(&reading, &other),
        "nothing to show: still shared"
    );
    assert!(WifiReading::apply(
        &mut reading,
        &Command::SetRadio {
            iface: iface("wlan0"),
            on: false
        }
    ));
    assert!(!Rc::ptr_eq(&reading, &other));
    assert!(
        other.radio_on(iface("wlan0")).expect("listed").1,
        "the other holder's is untouched"
    );
}

#[test]
fn the_question_before_forgetting_names_the_network_and_can_be_declined() {
    let question = forget_question(&home()).expect("a question");
    assert_eq!(question.headline(), "Forget \u{201c}home\u{201d}?");
    let buttons: Vec<_> = question.buttons().collect();
    assert_eq!(
        buttons[usize::from(FORGET_ANSWER)].role(),
        AlertButtonRole::Destructive
    );
    assert!(buttons
        .iter()
        .any(|button| button.role() == AlertButtonRole::Cancel));
}

/// The pane on show with `answer` landed on the trip it asked for as it came
/// on show, and the scan it then owes started and landed too.
fn showing_wifi(answer: &Answer) -> Shell {
    let mut shell = showing("wifi");
    let theme = theme();
    let seat = (WIDE, Scale::ONE, &theme);
    let first = shell
        .wifi_job()
        .expect("the pane reads as it comes on show");
    assert!(first.commands.is_empty() && first.reads.known);
    shell.adopt_wifi(answer.clone(), seat, &mut damage());
    let scan = shell.wifi_job().expect("and looks around");
    assert!(matches!(scan.commands[..], [Command::Scan(at)] if at == iface("wlan0")));
    shell.adopt_wifi(answer.clone(), seat, &mut damage());
    assert!(shell.wifi_job().is_none(), "nothing more is owed");
    shell
}

fn job_of(shell: &mut Shell) -> Job {
    shell.wifi_job().expect("a round trip is owed")
}

fn act(shell: &mut Shell, (group, row): (usize, usize), action: FieldAction) -> ShellOutcome {
    let theme = theme();
    shell.act_and_conclude_for_test((group, row), action, (WIDE, Scale::ONE, &theme))
}

#[test]
fn joining_a_secured_network_opens_its_passphrase_and_sends_it_once() {
    let answer = answer(WlanAccess::Control, vec![joined()]);
    let mut shell = showing_wifi(&answer);
    let neighbour = row_at(&shell, "NETWORKS", "neighbour");
    assert_eq!(
        act(&mut shell, neighbour, FieldAction::Activated),
        ShellOutcome::Changed
    );
    assert!(shell.wifi_job().is_none(), "opening the join asks nothing");
    let passphrase = row_at(&shell, "NETWORKS", "Passphrase");
    let form = shell.form_for_test().expect("a composed pane");
    assert_eq!(
        form.cursor(),
        Some(passphrase),
        "the keyboard is in the passphrase"
    );

    let form = shell.form_mut_for_test().expect("a composed pane");
    let _ = form.type_for_test(passphrase.0, passphrase.1, "short");
    let submitted = FieldAction::Text(TextAction::Submitted);
    assert_eq!(
        act(&mut shell, passphrase, submitted.clone()),
        ShellOutcome::Changed
    );
    assert!(
        shell.wifi_job().is_none(),
        "a passphrase WPA2 cannot use is not sent"
    );
    let refused =
        shell.form_for_test().expect("a pane").groups()[passphrase.0].rows()[passphrase.1].clone();
    assert_eq!(refused.state().validation, ValidationState::of(false));

    let form = shell.form_mut_for_test().expect("a composed pane");
    let _ = form.type_for_test(passphrase.0, passphrase.1, "long enough");
    assert_eq!(
        act(&mut shell, passphrase, submitted),
        ShellOutcome::Changed
    );
    let job = job_of(&mut shell);
    let [Command::Join(join)] = &job.commands[..] else {
        panic!("one join is asked");
    };
    assert_eq!(&join.passphrase[..], b"long enough");
    assert_eq!(join.network, key("neighbour", SecurityFamily::Personal));
    assert!(join.remember && !join.hidden);
    let form = shell.form_for_test().expect("a composed pane");
    assert!(
        !form
            .groups()
            .iter()
            .any(|group| group.rows().iter().any(|row| row.label() == "Passphrase")),
        "the passphrase's row went with the join, erasing it"
    );
}

/// Regression: a pane built again from another reading — the cursor sets
/// arriving, a zone, the output — built the Wi-Fi rows afresh, closing the
/// join the reader had open and erasing the passphrase typed into it.
#[test]
fn an_open_join_and_its_typed_passphrase_survive_the_pane_being_built_again() {
    let answer = answer(WlanAccess::Control, vec![joined()]);
    let mut shell = showing_wifi(&answer);
    let neighbour = row_at(&shell, "NETWORKS", "neighbour");
    let _ = act(&mut shell, neighbour, FieldAction::Activated);
    let passphrase = row_at(&shell, "NETWORKS", "Passphrase");
    let form = shell.form_mut_for_test().expect("a composed pane");
    let _ = form.type_for_test(passphrase.0, passphrase.1, "long enough");

    shell.adopt_cursor_sets(Vec::new());

    let passphrase = row_at(&shell, "NETWORKS", "Passphrase");
    let carried =
        shell.form_for_test().expect("a pane").groups()[passphrase.0].rows()[passphrase.1].clone();
    assert_ne!(
        carried.state().validation,
        ValidationState::of(false),
        "a passphrase is judged when it is used, not as it is carried"
    );
    let submitted = FieldAction::Text(TextAction::Submitted);
    let _ = act(&mut shell, passphrase, submitted);
    let job = job_of(&mut shell);
    let [Command::Join(join)] = &job.commands[..] else {
        panic!("one join is asked");
    };
    assert_eq!(&join.passphrase[..], b"long enough");
    assert_eq!(join.network, key("neighbour", SecurityFamily::Personal));
}

#[test]
fn a_network_that_asks_nothing_is_joined_at_once() {
    let answer = answer(WlanAccess::Control, vec![joined()]);
    let mut shell = showing_wifi(&answer);
    let cafe = row_at(&shell, "NETWORKS", "cafe");
    assert_eq!(
        act(&mut shell, cafe, FieldAction::Activated),
        ShellOutcome::Changed
    );
    let job = job_of(&mut shell);
    let [Command::Join(join)] = &job.commands[..] else {
        panic!("one join is asked");
    };
    assert!(join.passphrase.is_empty());
    assert!(
        join.remember,
        "an open network new to the machine is remembered"
    );
}

/// Regression: closing the window waited out the trip in flight and dropped
/// what was asked behind it, with nothing said of what was refused.
#[test]
fn a_join_owed_as_the_program_ends_is_made_and_its_refusal_stated() {
    let answer = answer(WlanAccess::Control, vec![joined()]);
    let mut shell = showing_wifi(&answer);
    let cafe = row_at(&shell, "NETWORKS", "cafe");
    let _ = act(&mut shell, cafe, FieldAction::Activated);
    let owed = shell.wifi_owed_job().expect("the join is owed");
    let [Command::Join(join)] = &owed.commands[..] else {
        panic!("one join is asked");
    };
    let mut refused = answer.clone();
    refused.refused = Some((
        Asked::Join(join.network),
        WlanError::Refused(Errno::DeviceOffline),
    ));
    let alerts = shell.wifi_landed(refused);
    let [alert] = &alerts[..] else {
        panic!("one refusal to state");
    };
    assert_eq!(alert.headline(), "Could not join \u{201c}cafe\u{201d}");
    assert_eq!(alert.detail(), "The Wi-Fi radio is off.");
    assert!(shell.wifi_owed_job().is_none(), "nothing more is owed");
}

#[test]
fn a_network_whose_name_may_pass_for_another_says_so() {
    let twin = seen("h\u{043e}me", SecurityClass::Wpa2Personal, 80, false);
    let row = super::nearby_row(&twin, &WifiView::default(), ControlState::idle());
    assert!(row
        .description()
        .is_some_and(|said| said.ends_with(tairix_visible::MIXED_SCRIPTS)));
    let plain = super::nearby_row(
        &seen("cafe", SecurityClass::Open, 40, false),
        &WifiView::default(),
        ControlState::idle(),
    );
    assert!(!plain
        .description()
        .is_some_and(|said| said.contains(tairix_visible::MIXED_SCRIPTS)));
}

#[test]
fn a_name_remembered_both_ways_says_how_each_is_secured_wherever_it_is_listed() {
    let mut answer = answer(WlanAccess::Control, vec![joined()]);
    answer.known = Ok(vec![
        remembered("home", SecurityFamily::Personal),
        remembered("cafe", SecurityFamily::Open),
        remembered("home", SecurityFamily::Open),
    ]);
    assert_eq!(
        super::known_names(&WifiReading::of(answer)),
        ["cafe", "home (open)", "home (secured)"]
    );
}

#[test]
fn a_network_by_name_is_joined_from_the_rows_it_opens() {
    let answer = answer(WlanAccess::Control, vec![joined()]);
    let mut shell = showing_wifi(&answer);
    let other = row_at(&shell, "NETWORKS", "Other network");
    let _ = act(&mut shell, other, FieldAction::Activated);
    let name = row_at(&shell, "NETWORKS", "Network name");
    assert_eq!(shell.form_for_test().expect("a pane").cursor(), Some(name));
    let form = shell.form_mut_for_test().expect("a composed pane");
    let _ = form.type_for_test(name.0, name.1, "hidden");
    let _ = act(&mut shell, name, FieldAction::Text(TextAction::Edited));
    let security = row_at(&shell, "NETWORKS", "Security");
    let _ = act(&mut shell, security, FieldAction::Selected { index: 1 });
    assert!(
        shell
            .form_for_test()
            .expect("a pane")
            .groups()
            .iter()
            .all(|group| group.rows().iter().all(|row| row.label() != "Passphrase")),
        "an open network asks no passphrase"
    );
    let name = row_at(&shell, "NETWORKS", "Network name");
    let typed = shell.form_for_test().expect("a pane").groups()[name.0].rows()[name.1].clone();
    assert!(
        matches!(typed.control(), FieldControl::Text(entry) if entry.text() == "hidden"),
        "the name typed survives the rows built again"
    );
    let _ = act(&mut shell, name, FieldAction::Text(TextAction::Submitted));
    let job = job_of(&mut shell);
    let [Command::Join(join)] = &job.commands[..] else {
        panic!("one join is asked");
    };
    assert_eq!(join.network, key("hidden", SecurityFamily::Open));
    assert!(join.hidden, "a network by name is asked for by name");
}

#[test]
fn turning_the_radio_off_shows_at_once_and_asks_the_service() {
    let answer = answer(WlanAccess::Control, vec![joined()]);
    let mut shell = showing_wifi(&answer);
    let power = row_at(&shell, "WI-FI", "Wi-Fi");
    let _ = act(&mut shell, power, FieldAction::Set { on: false });
    let job = job_of(&mut shell);
    assert!(matches!(
        job.commands[..],
        [Command::SetRadio { iface: at, on: false }] if at == iface("wlan0")
    ));
    let captions = crate::test_support::captions(&shell);
    assert_eq!(
        captions,
        ["WI-FI", "KNOWN NETWORKS", "THIS COMPUTER"],
        "an off radio shows no connection and nothing in range"
    );
}

/// Regression: a change shown at once flipped back when a reading from a
/// trip begun before it landed, and forth again when its own trip did.
#[test]
fn a_change_holds_while_a_reading_older_than_it_lands() {
    let on = answer(WlanAccess::Control, vec![joined()]);
    let mut shell = showing_wifi(&on);
    let theme = theme();
    let seat = (WIDE, Scale::ONE, &theme);
    let off_shown = ["WI-FI", "KNOWN NETWORKS", "THIS COMPUTER"];
    shell.wifi_moved(None);
    let older = job_of(&mut shell);
    assert!(older.commands.is_empty(), "a read set out");
    let power = row_at(&shell, "WI-FI", "Wi-Fi");
    let _ = act(&mut shell, power, FieldAction::Set { on: false });
    assert_eq!(crate::test_support::captions(&shell), off_shown);

    shell.adopt_wifi(on.clone(), seat, &mut damage());
    assert_eq!(
        crate::test_support::captions(&shell),
        off_shown,
        "a reading older than the change does not undo it"
    );
    let carrying = job_of(&mut shell);
    assert!(matches!(
        carrying.commands[..],
        [Command::SetRadio { on: false, .. }]
    ));
    let mut off = on.clone();
    off.radios = Ok(vec![radio("wlan0", false, WlanState::Off, None)]);
    shell.adopt_wifi(off, seat, &mut damage());
    assert_eq!(crate::test_support::captions(&shell), off_shown);
    assert!(shell.wifi_job().is_none(), "nothing more is owed");
}

/// Regression: a change was laid over the readings that landed after it was
/// asked, but not over the one already held, so the pane built from that one
/// when the reader came back to it before the next landed flipped the change
/// back.
#[test]
fn a_change_holds_in_a_pane_built_before_the_next_reading_lands() {
    let on = answer(WlanAccess::Control, vec![joined()]);
    let mut shell = showing_wifi(&on);
    let theme = theme();
    let power = row_at(&shell, "WI-FI", "Wi-Fi");
    let _ = act(&mut shell, power, FieldAction::Set { on: false });
    for pane in ["sound", "wifi"] {
        assert!(shell.go_to_pane(pane, WIDE, Scale::ONE, &theme, &mut damage()));
    }
    assert_eq!(
        crate::test_support::captions(&shell),
        ["WI-FI", "KNOWN NETWORKS", "THIS COMPUTER"],
        "the radio stays off as it was asked"
    );
}

#[test]
fn a_reader_who_may_only_look_asks_nothing_even_should_an_action_reach_a_control() {
    let answer = answer(WlanAccess::Read, vec![joined()]);
    let mut shell = showing("wifi");
    let theme = theme();
    let _ = shell.wifi_job();
    shell.adopt_wifi(answer, (WIDE, Scale::ONE, &theme), &mut damage());
    let _ = shell.wifi_job();
    let power = row_at(&shell, "WI-FI", "Wi-Fi");
    let form = shell.form_mut_for_test().expect("a composed pane");
    assert_eq!(
        form.act_for_test(power.0, power.1, FieldAction::Set { on: false }),
        FormOutcome::Changed
    );
}

#[test]
fn forgetting_asks_first_and_forgets_only_on_the_answer_that_forgets() {
    let answer = answer(WlanAccess::Control, vec![joined()]);
    let mut shell = showing_wifi(&answer);
    let forget = row_at(&shell, "KNOWN NETWORKS", "");
    assert_eq!(
        act(&mut shell, forget, FieldAction::Activated),
        ShellOutcome::ForgetWifi(home())
    );
    assert!(
        !shell.alert_closed(7, AlertOutcome::Dismissed),
        "no question is out"
    );
    shell.forget_asked(7, home());
    assert!(
        !shell.alert_closed(8, AlertOutcome::Dismissed),
        "another alert's answer"
    );
    assert!(shell.alert_closed(
        7,
        AlertOutcome::Chosen {
            index: FORGET_ANSWER + 1
        }
    ));
    assert!(shell.wifi_job().is_none(), "declined, nothing is forgotten");
    shell.forget_asked(9, home());
    assert!(shell.alert_closed(
        9,
        AlertOutcome::Chosen {
            index: FORGET_ANSWER
        }
    ));
    let job = job_of(&mut shell);
    assert!(matches!(job.commands[..], [Command::Forget(network)] if network == home()));
}

#[test]
fn a_signal_that_moves_restates_its_row_in_place() {
    let answer = answer(WlanAccess::Control, vec![joined()]);
    let mut shell = showing_wifi(&answer);
    shell.wifi_moved(None);
    let _ = job_of(&mut shell);
    let form = shell.form_mut_for_test().expect("a composed pane");
    let _ = form.take_reshaped();
    let mut weaker = answer.clone();
    weaker.radios = Ok(vec![radio(
        "wlan0",
        true,
        WlanState::Connected,
        Some(link(40)),
    )]);
    let theme = theme();
    shell.adopt_wifi(weaker, (WIDE, Scale::ONE, &theme), &mut damage());
    let form = shell.form_mut_for_test().expect("a composed pane");
    assert!(!form.take_reshaped(), "nothing was built again");
    let signal = row_at(&shell, "CONNECTION", "Signal");
    let row = &shell.form_for_test().expect("a pane").groups()[signal.0].rows()[signal.1];
    assert_eq!(said(row), "Fair (40%)");
}

/// Regression: choosing another remembered network built the whole pane
/// again, though only the rows of the network chosen move.
#[test]
fn choosing_another_remembered_network_restates_its_rows_in_place() {
    let mut answer = answer(WlanAccess::Control, vec![joined()]);
    let mut cafe = remembered("cafe", SecurityFamily::Open);
    cafe.autojoin = false;
    answer.known = Ok(vec![remembered("home", SecurityFamily::Personal), cafe]);
    let mut shell = showing_wifi(&answer);
    let checked = |shell: &Shell| {
        let at = row_at(shell, "KNOWN NETWORKS", "Join automatically");
        let form = shell.form_for_test().expect("a pane");
        match form.groups()[at.0].rows()[at.1].control() {
            FieldControl::Checkbox(box_) => box_.selection() == SelectionState::Selected,
            _ => panic!("joining on its own is a box"),
        }
    };
    assert!(!checked(&shell), "cafe, first by name, is chosen");
    let _ = shell
        .form_mut_for_test()
        .expect("a composed pane")
        .take_reshaped();
    let chooser = row_at(&shell, "KNOWN NETWORKS", "Network");
    let _ = act(&mut shell, chooser, FieldAction::Selected { index: 1 });
    assert!(checked(&shell), "home's rows now");
    assert!(
        !shell
            .form_mut_for_test()
            .expect("a composed pane")
            .take_reshaped(),
        "nothing was built again"
    );
}

#[test]
fn what_the_service_refused_is_held_for_the_reader() {
    let mut refused = answer(WlanAccess::Control, vec![joined()]);
    let mut shell = showing_wifi(&refused);
    assert!(shell.take_wifi_alert().is_none());
    let power = row_at(&shell, "WI-FI", "Wi-Fi");
    let _ = act(&mut shell, power, FieldAction::Set { on: false });
    let _ = job_of(&mut shell);
    refused.refused = Some((
        Asked::Radio { on: false },
        WlanError::Refused(Errno::ReadOnly),
    ));
    let theme = theme();
    shell.adopt_wifi(refused, (WIDE, Scale::ONE, &theme), &mut damage());
    let alert = shell.take_wifi_alert().expect("the refusal is raised");
    assert_eq!(alert.headline(), "Could not turn Wi-Fi off");
    assert!(shell.take_wifi_alert().is_none(), "once");
    let captions = crate::test_support::captions(&shell);
    assert_eq!(captions[1], "CONNECTION", "the service's answer stands");
}

#[test]
fn the_policy_rows_stage_like_every_machine_setting() {
    let answer = answer(WlanAccess::Control, vec![joined()]);
    let mut shell = showing_wifi(&answer);
    shell.adopt_zones(Some(crate::test_support::zones()));
    let _ = shell.adopt_config(Some(tairix_sysconfig::SystemConfig::default()));
    let country = row_at(&shell, "THIS COMPUTER", "Wi-Fi country or region");
    let row = &shell.form_for_test().expect("a pane").groups()[country.0].rows()[country.1];
    let FieldControl::Combo(choices) = row.control() else {
        panic!("the countries are a choice");
    };
    assert_eq!(
        choices.choices(),
        [
            "Worldwide",
            "India",
            "Ireland",
            "United Kingdom",
            "United States"
        ]
    );
    assert!(shell.choose_for_test(country.0, country.1, 3));
    let control = row_at(&shell, "THIS COMPUTER", "Who may change Wi-Fi");
    assert!(shell.choose_for_test(control.0, control.1, 1));
    let private = row_at(
        &shell,
        "THIS COMPUTER",
        "Private addresses for new networks",
    );
    assert!(shell.choose_for_test(private.0, private.1, 1));
    assert!(
        !shell.choose_for_test(private.0, private.1, 2),
        "fails closed past the list"
    );
    assert_eq!(
        crate::test_support::writes(shell.form_for_test().expect("a pane")),
        [
            (String::from("wireless.control"), String::from("admin")),
            (String::from("wireless.country"), String::from("GB")),
            (
                String::from("wireless.private-address"),
                String::from("off")
            ),
        ]
    );
}

/// Open the join of a network by its name and type `name` into it, the
/// keyboard left in the name.
fn typing_a_name(shell: &mut Shell, name: &str) -> (usize, usize) {
    let other = row_at(shell, "NETWORKS", "Other network");
    let _ = act(shell, other, FieldAction::Activated);
    let at = row_at(shell, "NETWORKS", "Network name");
    let form = shell.form_mut_for_test().expect("a composed pane");
    let _ = form.type_for_test(at.0, at.1, name);
    let _ = act(shell, at, FieldAction::Text(TextAction::Edited));
    at
}

fn name_typed(shell: &Shell) -> Option<String> {
    let at = row_at(shell, "NETWORKS", "Network name");
    match shell.form_for_test()?.groups()[at.0].rows()[at.1].control() {
        FieldControl::Text(entry) => Some(String::from(entry.text())),
        _ => None,
    }
}

#[test]
fn a_reading_that_moves_no_row_leaves_what_is_being_typed_alone() {
    let answer = answer(WlanAccess::Control, vec![joined()]);
    let mut shell = showing_wifi(&answer);
    let at = typing_a_name(&mut shell, "hid");
    shell.wifi_moved(None);
    let _ = job_of(&mut shell);
    let form = shell.form_mut_for_test().expect("a composed pane");
    let _ = form.take_reshaped();
    let mut weaker = answer.clone();
    weaker.radios = Ok(vec![radio(
        "wlan0",
        true,
        WlanState::Connected,
        Some(link(40)),
    )]);
    let theme = theme();
    shell.adopt_wifi(weaker, (WIDE, Scale::ONE, &theme), &mut damage());
    let form = shell.form_mut_for_test().expect("a composed pane");
    assert!(
        !form.take_reshaped(),
        "the rows stood, so none was built again"
    );
    assert_eq!(form.cursor(), Some(at));
    assert_eq!(name_typed(&shell).as_deref(), Some("hid"));
}

fn counted() -> WlanStatus {
    WlanStatus {
        scans: 4,
        attempt: 2,
        failure_code: 17,
        ..joined()
    }
}

#[test]
fn only_what_a_row_shows_tells_two_readings_apart() {
    let held = reading(WlanAccess::Control, vec![joined()]);
    let moved = |fresh: &WifiReading| held.moved(fresh);
    assert!(!moved(&reading(WlanAccess::Control, vec![counted()])).any());
    let weaker = radio("wlan0", true, WlanState::Connected, Some(link(40)));
    let link_moved = moved(&reading(WlanAccess::Control, vec![weaker]));
    assert!(link_moved.touches(WifiRow::Status));
    assert!(
        !link_moved.touches(WifiRow::Known),
        "the remembered rows stand"
    );
    assert_eq!(
        moved(&reading(WlanAccess::Read, vec![joined()])),
        Moved::EVERYTHING
    );
    let mut more = answer(WlanAccess::Control, vec![joined()]);
    if let Ok(networks) = more.networks.as_mut() {
        networks.push(seen("arrival", SecurityClass::Wpa2Personal, 99, false));
    }
    let arrived = moved(&WifiReading::of(more));
    assert!(arrived.touches(WifiRow::Named) && !arrived.touches(WifiRow::Status));
}

#[test]
fn a_count_no_row_shows_redraws_nothing() {
    let answer = answer(WlanAccess::Control, vec![joined()]);
    let mut shell = showing_wifi(&answer);
    let at = typing_a_name(&mut shell, "hid");
    shell.wifi_moved(None);
    let _ = job_of(&mut shell);
    let form = shell.form_mut_for_test().expect("a composed pane");
    let _ = form.take_reshaped();
    let mut moved = answer.clone();
    moved.radios = Ok(vec![counted()]);
    let theme = theme();
    let mut drew = damage();
    shell.adopt_wifi(moved, (WIDE, Scale::ONE, &theme), &mut drew);
    assert!(drew.is_empty(), "no row shows a count");
    let form = shell.form_mut_for_test().expect("a composed pane");
    assert!(!form.take_reshaped());
    assert_eq!(form.cursor(), Some(at));
    assert_eq!(name_typed(&shell).as_deref(), Some("hid"));
}

#[test]
fn a_network_that_comes_into_range_does_not_move_the_keyboard_off_its_row() {
    let answer = answer(WlanAccess::Control, vec![joined()]);
    let mut shell = showing_wifi(&answer);
    let typed_at = typing_a_name(&mut shell, "hid");
    shell.wifi_moved(None);
    let _ = job_of(&mut shell);
    let mut more = answer.clone();
    if let Ok(networks) = more.networks.as_mut() {
        networks.push(seen("arrival", SecurityClass::Wpa2Personal, 99, false));
    }
    let theme = theme();
    shell.adopt_wifi(more, (WIDE, Scale::ONE, &theme), &mut damage());
    let moved_to = row_at(&shell, "NETWORKS", "Network name");
    assert_eq!(
        moved_to,
        (typed_at.0, typed_at.1 + 1),
        "a row came in above it"
    );
    assert_eq!(
        shell.form_for_test().expect("a pane").cursor(),
        Some(moved_to),
        "the keyboard stays on the name, not on the place it was"
    );
    assert_eq!(name_typed(&shell).as_deref(), Some("hid"));
}
