//! The Sharing pane: the shares the mount table shows the reader, the floor
//! their connections are held to, and what this computer offers.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use tairix_abi::driver::filesystem::{MountFlags, VolumeStats};
use tairix_abi::netshare_ipc::DialectFloor;
use tairix_abi::sysinfo::{
    MountAvailability, MountOwner, MountRecord, MountVolumeState, VolumeClass, MOUNT_SOURCE_MAX,
};
use tairix_controls::{FieldControl, StatusPill};
use tairix_geometry::Scale;
use tairix_sysconfig::{Key, SystemConfig};
use tairix_theme::SignalRole;
use tairix_wallpaper::DesktopSettings;

use crate::form::FormOutcome;
use crate::registry::{Board, PaneBacking, PaneContent, CATEGORIES};
use crate::sharing::{share_rows, ShareReading, SharesKnown};
use crate::shell::Shell;
use crate::test_support::{click, damage, theme, value_of, walked, writes, WIDE};
use crate::volumes::VolumeReading;

/// A volume the mount table reports from `source` at `target`, of `class`,
/// its attacher's alone.
fn mounted(
    source: &[u8],
    target: &[u8],
    class: VolumeClass,
    availability: MountAvailability,
    flags: MountFlags,
) -> VolumeReading {
    attached(source, target, class, availability, flags, true)
}

/// As [`mounted`], presented to its attacher alone where `private`.
fn attached(
    source: &[u8],
    target: &[u8],
    class: VolumeClass,
    availability: MountAvailability,
    flags: MountFlags,
    private: bool,
) -> VolumeReading {
    let record = MountRecord::new(
        source,
        target,
        b"smb3",
        flags,
        MountVolumeState {
            usage: VolumeStats::default(),
            availability,
            medium: None,
        },
        [0; 16],
    )
    .expect("a record")
    .with_class(class)
    .with_owner(MountOwner { uid: 1000, private });
    VolumeReading::of(&record).expect("shown to its reader")
}

fn share(source: &[u8], availability: MountAvailability) -> VolumeReading {
    mounted(
        source,
        b"/Storage/photos",
        VolumeClass::Network,
        availability,
        MountFlags::NOEXEC,
    )
}

/// A shell showing the Network Shares pane, the store read as `config`.
fn sharing(config: SystemConfig) -> Shell {
    let mut shell = Shell::new(DesktopSettings::default(), Board::default()).expect("a registry");
    shell.adopt_config(Some(config));
    let mut sink = damage();
    assert!(shell.go_to_pane("network-shares", WIDE, Scale::ONE, &theme(), &mut sink));
    shell.lay_out(WIDE, Scale::ONE, &theme());
    shell
}

/// The shares `readings` are, as a whole walk found them.
fn known(readings: Vec<ShareReading>) -> SharesKnown {
    SharesKnown {
        shares: Some(readings.into()),
        refused: false,
    }
}

/// A walk of the table that failed partway.
fn refused_walk(shell: &mut Shell, volumes: Vec<VolumeReading>) {
    shell.adopt_volumes(volumes, false, (WIDE, Scale::ONE, &theme()), &mut damage());
}

#[test]
fn a_network_volume_is_read_as_its_share_on_its_host() {
    let reading = ShareReading::of(&share(b"//nas.local/Photos", MountAvailability::Available))
        .expect("a share");
    let rows = share_rows(Some(&[reading]), None);
    let [row] = &rows[..] else {
        panic!("one row per share");
    };
    assert_eq!(row.label(), "Photos");
    assert_eq!(row.description(), Some("on nas.local · /Storage/photos"));
    assert_eq!(value_of(row), "Connected");
    assert_eq!(
        ShareReading::of(&mounted(
            b"/dev/disk0",
            b"/Storage/usb1",
            VolumeClass::Removable,
            MountAvailability::Available,
            MountFlags::NOEXEC,
        )),
        None,
        "a disk is no share"
    );
}

/// A share's standing is toned by what it means, so a glance down the plate
/// finds the one not reached.
#[test]
fn a_share_reads_as_its_server_stands() {
    for (availability, word, tone) in [
        (
            MountAvailability::Available,
            "Connected",
            SignalRole::Success,
        ),
        (
            MountAvailability::Recovering,
            "Reconnecting",
            SignalRole::Warning,
        ),
        (
            MountAvailability::Unreachable,
            "Unreachable",
            SignalRole::Recovery,
        ),
        (MountAvailability::Degraded, "Degraded", SignalRole::Warning),
    ] {
        let reading = ShareReading::of(&share(b"//nas/a", availability)).expect("a share");
        let rows = share_rows(Some(&[reading]), None);
        assert_eq!(
            *rows[0].control(),
            FieldControl::Status(StatusPill::new(word).with_tone(tone)),
            "{availability:?}"
        );
    }
    let read_only = ShareReading::of(&mounted(
        b"//[fe80::10%eth0]/b",
        b"/Storage/b",
        VolumeClass::Network,
        MountAvailability::Available,
        MountFlags::NOEXEC.union(MountFlags::READ_ONLY),
    ))
    .expect("a share");
    let rows = share_rows(Some(&[read_only]), None);
    assert_eq!(
        rows[0].description(),
        Some("on [fe80::10%eth0] · /Storage/b · read only")
    );
}

#[test]
fn a_source_the_table_cut_is_never_read_as_the_whole() {
    let within_share = b"//fileserver.corp.example.com/Finance-Quarterly-Archive-2026-and-beyond";
    assert!(
        within_share.len() > MOUNT_SOURCE_MAX,
        "longer than the table keeps"
    );
    let reading = ShareReading::of(&share(within_share, MountAvailability::Available))
        .expect("a share all the same");
    let rows = share_rows(Some(&[reading]), None);
    assert!(
        rows[0].label().starts_with("Finance-Quarterly") && rows[0].label().ends_with('…'),
        "the start of its name, marked cut: {}",
        rows[0].label()
    );
    assert_eq!(
        rows[0].description(),
        Some("on fileserver.corp.example.com · /Storage/photos")
    );
    let within_host = [b"//".as_slice(), &[b'h'; 80], b"/share"].concat();
    let reading = ShareReading::of(&share(&within_host, MountAvailability::Available))
        .expect("a share all the same");
    let rows = share_rows(Some(&[reading]), None);
    assert!(rows[0].label().starts_with("//hhh") && rows[0].label().ends_with('…'));
    assert_eq!(rows[0].description(), Some("/Storage/photos"));
    // A cut that falls inside a character leaves the character out.
    let within_character = [b"//nas/".as_slice(), "€".repeat(40).as_bytes()].concat();
    let reading = ShareReading::of(&share(&within_character, MountAvailability::Available))
        .expect("a share all the same");
    let rows = share_rows(Some(&[reading]), None);
    assert!(
        !rows[0].label().contains('\u{FFFD}') && rows[0].label().ends_with("€…"),
        "{}",
        rows[0].label()
    );
}

#[test]
fn a_share_name_that_would_rewrite_its_row_is_shown_not_obeyed() {
    let hostile = "//nas/report\u{202E}fdp.exe".as_bytes();
    let reading = ShareReading::of(&share(hostile, MountAvailability::Available))
        .expect("a share all the same");
    let rows = share_rows(Some(&[reading]), None);
    assert!(
        rows[0].label().starts_with("report") && !rows[0].label().contains('\u{202E}'),
        "{:?}",
        rows[0].label()
    );
}

#[test]
fn an_administrators_share_for_everyone_is_marked_so() {
    let everyone = attached(
        b"//nas/Projects",
        b"/Storage/projects",
        VolumeClass::Network,
        MountAvailability::Available,
        MountFlags::NOEXEC,
        false,
    );
    let rows = share_rows(Some(&[ShareReading::of(&everyone).expect("a share")]), None);
    assert_eq!(
        rows[0].description(),
        Some("on nas · /Storage/projects · shared by an administrator")
    );
}

#[test]
fn the_plate_wears_the_standing_of_the_worst_off_share() {
    use crate::sharing::shares_badge;
    let of = |availability| ShareReading::of(&share(b"//nas/a", availability)).expect("a share");
    assert_eq!(
        shares_badge(Some(&[of(MountAvailability::Available)])),
        None
    );
    assert_eq!(shares_badge(None), None);
    let reconnecting = shares_badge(Some(&[
        of(MountAvailability::Available),
        of(MountAvailability::Recovering),
    ]))
    .expect("a pill");
    let unreachable = shares_badge(Some(&[
        of(MountAvailability::Recovering),
        of(MountAvailability::Unreachable),
    ]))
    .expect("a pill");
    assert_ne!(reconnecting, unreachable, "the worst-off decides");
    assert_eq!(reconnecting.label(), "1 reconnecting");
    let two = shares_badge(Some(&[
        of(MountAvailability::Unreachable),
        of(MountAvailability::Recovering),
        of(MountAvailability::Unreachable),
    ]))
    .expect("a pill");
    assert_eq!(
        two.label(),
        "2 unreachable",
        "how many stand worst off, in their connection's words"
    );
    // One band holds several standings; the worst of them is the word, and
    // only the shares standing so are counted under it.
    let lost = shares_badge(Some(&[
        of(MountAvailability::Unreachable),
        of(MountAvailability::UnavailableLost),
    ]))
    .expect("a pill");
    assert_eq!(lost.label(), "1 unavailable (lost)");
    let degraded = shares_badge(Some(&[
        of(MountAvailability::Degraded),
        of(MountAvailability::Recovering),
        of(MountAvailability::Degraded),
    ]))
    .expect("a pill");
    assert_eq!(degraded.label(), "1 reconnecting");
}

#[test]
fn shares_are_listed_as_a_reader_looks_them_up() {
    let mut shell = sharing(SystemConfig::default());
    walked(
        &mut shell,
        alloc::vec![
            share(b"//nas/zebra", MountAvailability::Available),
            share(b"//nas/Apples", MountAvailability::Available),
            share(b"//nas/mango", MountAvailability::Available),
        ],
    );
    let labels: Vec<String> = shell.form_for_test().expect("a form").groups()[0]
        .rows()
        .iter()
        .map(|row| String::from(row.label()))
        .collect();
    assert_eq!(labels, ["Apples", "mango", "zebra"]);
}

/// A walk refused partway is said, with *Try Again*: never shown as a list
/// still being looked for, and never taking the last whole list away.
#[test]
fn a_walk_refused_partway_leaves_the_last_whole_list() {
    let mut shell = sharing(SystemConfig::default());
    refused_walk(
        &mut shell,
        alloc::vec![share(b"//nas/a", MountAvailability::Available)],
    );
    let rows = shell.form_for_test().expect("a form").groups()[0].rows();
    assert_eq!(
        rows.len(),
        1,
        "a table not read whole is no list of what it held"
    );
    assert!(matches!(rows[0].control(), FieldControl::Button(_)));
    assert_eq!(
        rows[0].description(),
        Some("The list of shares connected to this computer could not be read.")
    );
    walked(
        &mut shell,
        alloc::vec![share(b"//nas/kept", MountAvailability::Available)],
    );
    let rows = shell.form_for_test().expect("a form").groups()[0].rows();
    assert_eq!(rows.len(), 1, "a whole walk takes the retry away");
    assert_eq!(rows[0].label(), "kept");
    refused_walk(
        &mut shell,
        alloc::vec![share(b"//nas/other", MountAvailability::Available)],
    );
    let rows = shell.form_for_test().expect("a form").groups()[0].rows();
    assert!(matches!(rows[0].control(), FieldControl::Button(_)));
    assert_eq!(
        rows[0].description(),
        Some("The list could not be refreshed, so the shares below are as it was last read.")
    );
    assert_eq!(
        rows[1].label(),
        "kept",
        "nor does it take the last whole list away"
    );
}

/// *Try Again* asks for the table again, and a walk answering it whole puts
/// the list in its place.
#[test]
fn try_again_reads_the_shares_again() {
    let theme = theme();
    let mut shell = sharing(SystemConfig::default());
    refused_walk(&mut shell, Vec::new());
    assert!(!shell.volumes_wanted(), "the failed walk was answered");
    assert_eq!(
        shell
            .form_mut_for_test()
            .expect("a form")
            .activate_for_test(0, 0),
        FormOutcome::ReadShares
    );
    refused_walk(&mut shell, Vec::new());
    shell.lay_out(WIDE, Scale::ONE, &theme);
    let retry = shell
        .row_control_rect_for_test((0, 0), WIDE, Scale::ONE, &theme)
        .expect("the retry row shows");
    click(&mut shell, retry.center(), WIDE, &theme);
    assert!(shell.volumes_wanted(), "the press asks for the table again");
    walked(
        &mut shell,
        alloc::vec![share(b"//nas/Photos", MountAvailability::Available)],
    );
    let rows = shell.form_for_test().expect("a form").groups()[0].rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].label(), "Photos");
}

#[test]
fn a_share_moving_standing_restates_its_row_alone() {
    use tairix_controls::testkit::covers;
    use tairix_controls::ColumnPlace;
    let theme = theme();
    let mut shell = sharing(SystemConfig::default());
    let readings = |b| {
        alloc::vec![
            ShareReading::of(&share(b"//nas/a", MountAvailability::Unreachable)).expect("a share"),
            ShareReading::of(&share(b"//nas/b", b)).expect("a share"),
        ]
    };
    walked(
        &mut shell,
        alloc::vec![
            share(b"//nas/a", MountAvailability::Unreachable),
            share(b"//nas/b", MountAvailability::Available),
        ],
    );
    let form = shell.form_mut_for_test().expect("a composed form");
    form.take_reshaped();
    let place = ColumnPlace {
        bounds: WIDE,
        viewport: WIDE,
        scale: Scale::ONE,
        theme: &theme,
    };
    let held_row = form
        .row_rect_for_test(0, 0, place)
        .expect("the first share");
    let moving_row = form
        .row_rect_for_test(0, 1, place)
        .expect("the second share");
    let mut drew = damage();
    // The worst-off share stays unreachable, so the plate's pill stands.
    form.adopt_shares(
        &known(readings(MountAvailability::Recovering)),
        place,
        &mut drew,
    );
    assert!(!form.take_reshaped(), "nothing was built again");
    assert_eq!(value_of(&form.groups()[0].rows()[1]), "Reconnecting");
    assert!(
        covers(&drew, moving_row),
        "the share that moved is repainted"
    );
    assert!(!drew.intersects(held_row), "the one that did not is not");
    let mut again = damage();
    form.adopt_shares(
        &known(readings(MountAvailability::Recovering)),
        place,
        &mut again,
    );
    assert!(again.is_empty(), "the shares already shown move nothing");
}

/// The shell's own walk reaches the same scoped restate: a share moving
/// standing repaints its row, not the pane.
#[test]
fn a_landed_walk_repaints_only_the_share_that_moved() {
    use tairix_controls::testkit::covers;
    let theme = theme();
    let mut shell = sharing(SystemConfig::default());
    let table = |b| {
        alloc::vec![
            share(b"//nas/a", MountAvailability::Unreachable),
            share(b"//nas/b", b),
        ]
    };
    walked(&mut shell, table(MountAvailability::Available));
    shell.lay_out(WIDE, Scale::ONE, &theme);
    let held = shell
        .row_rect_for_test((0, 0), WIDE, Scale::ONE, &theme)
        .expect("the first share shows");
    let moving = shell
        .row_rect_for_test((0, 1), WIDE, Scale::ONE, &theme)
        .expect("the second share shows");
    let mut drew = damage();
    assert!(!shell.adopt_volumes(
        table(MountAvailability::Recovering),
        true,
        (WIDE, Scale::ONE, &theme),
        &mut drew,
    ));
    assert!(covers(&drew, moving), "the share that moved is repainted");
    assert!(!drew.intersects(held), "the one that did not is not");
}

#[test]
fn no_shares_and_an_unread_table_are_told_apart() {
    let unread = share_rows(None, None);
    assert_eq!(
        *unread[0].control(),
        FieldControl::Unmeasured(String::from("Looking…")),
        "a table not yet read is no list of none"
    );
    let none = share_rows(Some(&[]), None);
    assert_eq!(value_of(&none[0]), "none");
}

#[test]
fn the_pane_is_composed_and_lists_the_readers_shares() {
    let mut shell = sharing(SystemConfig::default());
    assert!(
        shell.volumes_wanted(),
        "coming on show asks for the mount table"
    );
    let captions: Vec<String> = shell
        .form_for_test()
        .expect("a composed pane")
        .groups()
        .iter()
        .map(|group| group.caption().to_string())
        .collect();
    assert_eq!(captions, ["NETWORK SHARES", "CONNECTING TO SERVERS"]);
    walked(
        &mut shell,
        alloc::vec![
            share(b"//nas/Photos", MountAvailability::Recovering),
            mounted(
                b"ARXFSRoot",
                b"/",
                VolumeClass::Local,
                MountAvailability::Available,
                MountFlags::default(),
            ),
        ],
    );
    let form = shell.form_for_test().expect("a form");
    let rows = form.groups()[0].rows();
    assert_eq!(rows.len(), 1, "the root volume is no share");
    assert_eq!(rows[0].label(), "Photos");
    assert_eq!(value_of(&rows[0]), "Reconnecting");
    assert_eq!(
        form.groups()[0].badge().map(StatusPill::label),
        Some("1 reconnecting"),
        "the built plate wears the standing of a share not reached"
    );
}

#[test]
fn the_floor_is_staged_for_the_one_store_writer() {
    let mut shell = sharing(SystemConfig::default());
    let floor = &shell.form_for_test().expect("a form").groups()[1].rows()[0];
    assert_eq!(floor.label(), "Oldest SMB version");
    let FieldControl::Combo(choices) = floor.control() else {
        panic!("a chooser");
    };
    assert_eq!(
        choices.choices(),
        [
            "SMB 3.0 — most compatible",
            "SMB 3.0.2",
            "SMB 3.1.1 — most secure"
        ]
        .map(String::from)
    );
    assert!(shell.choose_for_test(1, 0, 2), "the row stages its change");
    assert_eq!(
        shell_pending(&shell),
        alloc::vec![(
            Key::SmbDialectFloor.name().to_string(),
            DialectFloor::Smb311.as_str().to_string()
        )]
    );
    walked(
        &mut shell,
        alloc::vec![share(b"//nas/Photos", MountAvailability::Available)],
    );
    assert_eq!(
        shell_pending(&shell),
        alloc::vec![(Key::SmbDialectFloor.name().to_string(), "3.1.1".to_string())],
        "a share list landing keeps what the reader staged"
    );
}

#[test]
fn a_staged_floor_outlives_a_move_elsewhere_and_yields_to_a_move_of_its_own() {
    let floor = || Key::SmbDialectFloor.name().to_string();
    let mut shell = sharing(SystemConfig::default());
    assert!(shell.choose_for_test(1, 0, 2), "3.1.1 staged");
    assert!(!shell.config_wanted());
    shell.configuration_moved();
    assert!(shell.config_wanted(), "a move anywhere is read again");
    let mut elsewhere = SystemConfig::default();
    elsewhere
        .set(Key::TimeNetwork, "off")
        .expect("a value the key takes");
    shell.adopt_config(Some(elsewhere.clone()));
    assert!(!shell.config_wanted());
    assert_eq!(
        shell_pending(&shell),
        alloc::vec![(floor(), "3.1.1".to_string())],
        "a move of another setting keeps what the reader staged"
    );
    let mut moved = elsewhere;
    moved
        .set(Key::SmbDialectFloor, "3.0.2")
        .expect("a value the key takes");
    shell.adopt_config(Some(moved));
    assert!(
        shell_pending(&shell).is_empty(),
        "a floor moved under the staged choice is the truth"
    );
    let FieldControl::Combo(choices) =
        shell.form_for_test().expect("a form").groups()[1].rows()[0].control()
    else {
        panic!("a chooser");
    };
    assert_eq!(
        choices.selected(),
        Some(1),
        "the row shows what the store holds"
    );
}

/// A staged change a move elsewhere discarded is said on its row until the
/// reader stages it again; one the store moved *to* is simply in effect.
#[test]
fn a_change_discarded_by_a_move_elsewhere_is_said_not_lost_unseen() {
    let floor_row = |shell: &Shell| {
        shell.form_for_test().expect("a form").groups()[1].rows()[0]
            .description()
            .map(String::from)
            .unwrap_or_default()
    };
    let mut shell = sharing(SystemConfig::default());
    let stated = floor_row(&shell);
    assert!(shell.choose_for_test(1, 0, 2), "3.1.1 staged");
    let mut moved = SystemConfig::default();
    moved
        .set(Key::SmbDialectFloor, "3.0.2")
        .expect("a value the key takes");
    assert!(
        shell.adopt_config(Some(moved)),
        "the row says what happened"
    );
    assert!(shell_pending(&shell).is_empty());
    let noted = floor_row(&shell);
    assert!(
        noted.starts_with(&stated) && noted.ends_with("so your change was discarded."),
        "{noted}"
    );
    assert!(shell.choose_for_test(1, 0, 2), "staged again");
    assert_eq!(
        floor_row(&shell),
        stated,
        "the change is the reader's once more"
    );

    let mut shell = sharing(SystemConfig::default());
    assert!(shell.choose_for_test(1, 0, 2), "3.1.1 staged");
    let mut applied = SystemConfig::default();
    applied
        .set(Key::SmbDialectFloor, "3.1.1")
        .expect("a value the key takes");
    shell.adopt_config(Some(applied));
    assert!(shell_pending(&shell).is_empty(), "in effect now");
    assert_eq!(floor_row(&shell), stated, "nothing was discarded");
}

/// Shares landing while the floor's list is open are held until it closes,
/// so the rows never move under an open list.
#[test]
fn shares_landing_through_a_gesture_are_adopted_when_it_ends() {
    let theme = theme();
    let mut shell = sharing(SystemConfig::default());
    let floor = shell
        .row_control_rect_for_test((1, 0), WIDE, Scale::ONE, &theme)
        .expect("the floor row shows");
    click(&mut shell, floor.center(), WIDE, &theme);
    assert!(
        shell.form_for_test().expect("a form").mid_gesture(),
        "the list is open"
    );
    walked(
        &mut shell,
        alloc::vec![share(b"//nas/Photos", MountAvailability::Available)],
    );
    let rows = shell.form_for_test().expect("a form").groups()[0].rows();
    assert_eq!(
        value_of(&rows[0]),
        "Looking…",
        "held while the list is open"
    );
    let _ = shell.on_key(
        tairix_controls::testkit::keystroke(tairix_input::Key::Named(
            tairix_input::NamedKey::Escape,
        )),
        WIDE,
        Scale::ONE,
        &theme,
        &mut damage(),
    );
    assert!(!shell.form_for_test().expect("a form").mid_gesture());
    let rows = shell.form_for_test().expect("a form").groups()[0].rows();
    assert_eq!(rows[0].label(), "Photos", "adopted once it closed");
}

/// A move of a setting the pane does not show rebuilds and repaints nothing.
#[test]
fn a_move_of_another_panes_setting_builds_nothing_again() {
    let mut shell = sharing(SystemConfig::default());
    let _ = shell.form_mut_for_test().expect("a form").take_reshaped();
    let mut elsewhere = SystemConfig::default();
    elsewhere
        .set(Key::TimeNetwork, "off")
        .expect("a value the key takes");
    assert!(
        !shell.adopt_config(Some(elsewhere.clone())),
        "nothing shown moved"
    );
    assert!(
        !shell.form_mut_for_test().expect("a form").take_reshaped(),
        "nor was anything built again"
    );
    let mut floor = elsewhere;
    floor
        .set(Key::SmbDialectFloor, "3.1.1")
        .expect("a value the key takes");
    assert!(
        shell.adopt_config(Some(floor)),
        "the pane's own setting moved"
    );
}

/// A volume whose standing moves on the Storage pane restates its own card:
/// the damage is that card, and the pane is not laid out again.
#[test]
fn a_standing_moving_on_the_storage_pane_restates_its_card_alone() {
    let mut shell = Shell::new(DesktopSettings::default(), Board::default()).expect("a registry");
    let theme = theme();
    let seat = (WIDE, Scale::ONE, &theme);
    let mut sink = damage();
    assert!(shell.go_to_pane("storage", WIDE, Scale::ONE, &theme, &mut sink));
    let listed = alloc::vec![
        share(b"//nas/a", MountAvailability::Available),
        share(b"//nas/b", MountAvailability::Available),
    ];
    assert!(
        shell.adopt_volumes(listed, true, seat, &mut damage()),
        "the first listing lays the column out"
    );
    shell.lay_out(WIDE, Scale::ONE, &theme);
    let moved = alloc::vec![
        share(b"//nas/a", MountAvailability::Available),
        share(b"//nas/b", MountAvailability::Recovering),
    ];
    let mut drew = damage();
    assert!(
        !shell.adopt_volumes(moved, true, seat, &mut drew),
        "not laid out again"
    );
    let pane = shell.pane_region(WIDE, Scale::ONE, &theme);
    let readings = shell.readings_for_test().expect("the Storage pane");
    assert_eq!(
        readings.pill(1).map(StatusPill::label),
        Some("Degraded"),
        "the card states the move"
    );
    let [card] = drew.rects() else {
        panic!("one card drawn: {:?}", drew.rects());
    };
    assert!(
        pane.intersection(card) == *card && card.height < pane.height,
        "{card:?} within and short of {pane:?}"
    );
}

/// A reading asked for before a move that lands after the reader left the
/// pane is no answer to the move: the pane reads again when it is back.
#[test]
fn a_reading_older_than_a_move_leaves_the_pane_to_read_again() {
    let mut shell = sharing(SystemConfig::default());
    let mut sink = damage();
    shell.configuration_moved();
    assert!(shell.config_wanted());
    assert!(shell.go_to_pane("storage", WIDE, Scale::ONE, &theme(), &mut sink));
    shell.configuration_moved();
    shell.adopt_config(Some(SystemConfig::default()));
    assert!(shell.go_to_pane("network-shares", WIDE, Scale::ONE, &theme(), &mut sink));
    assert!(
        shell.config_wanted(),
        "what landed was asked for before the move"
    );
}

/// A re-read the service refuses leaves the pane showing the last reading,
/// and asks again when the pane next comes on show.
#[test]
fn a_refused_re_read_leaves_the_last_reading_to_be_read_again() {
    let mut shell = sharing(SystemConfig::default());
    let mut sink = damage();
    assert!(!shell.adopt_config(None), "the pane stays as it was");
    assert!(shell.go_to_pane("storage", WIDE, Scale::ONE, &theme(), &mut sink));
    assert!(shell.go_to_pane("network-shares", WIDE, Scale::ONE, &theme(), &mut sink));
    assert!(shell.config_wanted(), "and it is read again");
}

#[test]
fn a_move_seen_away_from_the_pane_is_read_as_it_comes_on_show() {
    let mut shell = Shell::new(DesktopSettings::default(), Board::default()).expect("a registry");
    shell.adopt_config(Some(SystemConfig::default()));
    let mut sink = damage();
    assert!(shell.go_to_pane("storage", WIDE, Scale::ONE, &theme(), &mut sink));
    shell.configuration_moved();
    assert!(!shell.config_wanted(), "no pane on show states it");
    assert!(shell.go_to_pane("network-shares", WIDE, Scale::ONE, &theme(), &mut sink));
    assert!(
        shell.config_wanted(),
        "the reading held may have moved since"
    );
}

#[test]
fn a_refused_reading_leaves_the_pane_as_it_was() {
    let mut shell = sharing(SystemConfig::default());
    assert!(shell.choose_for_test(1, 0, 2), "3.1.1 staged");
    shell.configuration_moved();
    assert!(!shell.adopt_config(None), "nothing on screen changed");
    assert_eq!(
        shell_pending(&shell),
        alloc::vec![(Key::SmbDialectFloor.name().to_string(), "3.1.1".to_string())]
    );
    let floor = &shell.form_for_test().expect("a form").groups()[1].rows()[0];
    assert!(
        matches!(floor.control(), FieldControl::Combo(_)),
        "still a chooser"
    );
}

/// What the pane has staged, as the elevated run is handed it.
fn shell_pending(shell: &Shell) -> Vec<(String, String)> {
    writes(shell.form_for_test().expect("a form"))
}

#[test]
fn the_registry_composes_the_pane_and_indexes_its_rows() {
    let pane = CATEGORIES
        .iter()
        .flat_map(|category| category.panes.iter())
        .find(|pane| pane.name == "network-shares")
        .expect("the registry carries the pane");
    assert!(matches!(
        pane.backing,
        PaneBacking::Composed(PaneContent::Form(crate::form::Composition::NetworkShares))
    ));
    for term in ["Oldest SMB version", "NETWORK SHARES", "Connected shares"] {
        assert!(pane.settings.contains(&term), "{term}");
    }
}

#[test]
fn a_share_is_named_as_the_desktop_shows_any_name_from_elsewhere() {
    let reading = ShareReading::of(&share(
        "//nas/Pho\u{200B}tos".as_bytes(),
        MountAvailability::Available,
    ))
    .expect("a share");
    let rows = share_rows(Some(&[reading]), None);
    assert_eq!(
        rows[0].label(),
        "Pho\u{FFFD}tos",
        "a hidden character is shown, never hidden"
    );
}
