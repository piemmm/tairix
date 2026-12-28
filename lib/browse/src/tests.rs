//! Headless unit tests for the filesystem browser.
//!
//! Every test drives the [`Browser`] against an in-memory [`MockFs`] tree, so
//! the navigation and rendering logic is exercised without a kernel or a real
//! VFS.

/// Every request this binary makes, metered per thread, so a test can count
/// what one call allocates.
#[global_allocator]
static ALLOC: tairix_fuzzseed::meter::Metered = tairix_fuzzseed::meter::Metered;

/// The key the desks under test index their listed bundles under.
pub(crate) const DESK_KEYS: tairix_hash::BuildSipHash13 =
    tairix_hash::BuildSipHash13::with_seed(tairix_hash::HashSeed::from_words(7, 7));

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use tairix_abi::blkio::{BlkMedium, BlkRotation, BlkRotationEvidence, BlkTransport};
use tairix_abi::fs::STORAGE_CATALOG;
use tairix_abi::time::NANOS_PER_SEC_U64;
use tairix_abi::Errno;
use tairix_font::BitmapFont;
use tairix_geometry::{Rect, Scale};
use tairix_icon::{IconArtwork, IconKind, IconPicture, IconRequest, NoArtwork};
use tairix_raster::{Color, Surface};
use tairix_theme::{TextRole, Theme};

use crate::browser::{Browser, Location};
use crate::clipboard::{plan_paste, Clipboard, ClipboardOp, PasteError};
use crate::delete::{DeletePlan, DeleteTarget};
use crate::entry::{Entry, Listed};
use crate::error::BrowseError;
use crate::execute::{paste_strategy, PasteStrategy, VolumeId};
use crate::media::MediaType;
use crate::places::{PlaceKind, Places, Volume, VolumeFacts};
use crate::presentation::{HiddenEndings, Pictures, Presentation};
use crate::select::Selection;
use crate::source::{DirectorySource, Listing, Probe};
use crate::watch::EntryChange;

/// The chrome these tests measure against unless they say otherwise: the
/// command band shown, so the listing has a header to be offset by. The
/// hidden band has its own tests.
const BAND: crate::ToolbarBand = crate::ToolbarBand::Shown;

/// A disk on an ATA bus that reported its rotation.
const HARD_DISK: BlkMedium = BlkMedium::of_transport(BlkTransport::Ata).with_rotation(
    BlkRotation::from_rate_field(7200, BlkRotationEvidence::AtaIdentify),
);

/// A solid-state disk on an ATA bus.
const SSD: BlkMedium = BlkMedium::of_transport(BlkTransport::Ata)
    .with_rotation(BlkRotation::NonRotating(BlkRotationEvidence::AtaIdentify));

/// An `NVMe` namespace.
const NVME: BlkMedium = BlkMedium::of_transport(BlkTransport::Nvme);

/// A USB unit that reported a non-rotating medium: served as removable.
const STICK: BlkMedium = BlkMedium::of_transport(BlkTransport::Usb).with_rotation(
    BlkRotation::NonRotating(BlkRotationEvidence::RotationRateVpd),
);

/// A USB unit whose bridge reported no rotation.
const USB_DRIVE: BlkMedium = BlkMedium::of_transport(BlkTransport::Usb);

/// A card in an SD slot.
const SD_CARD: BlkMedium = BlkMedium::of_transport(BlkTransport::Sd);

/// A paravirtual device.
const VIRTUAL: BlkMedium = BlkMedium::of_transport(BlkTransport::Virtual);

/// The entry the focus rests on, chosen or not.
pub(crate) fn focused<S: DirectorySource>(browser: &Browser<S>) -> Option<&Entry> {
    browser.focus_index().map(|index| &browser.entries()[index])
}

/// Paint `browser` into a freshly allocated `viewport`-sized surface.
///
/// The renderer paints into a surface its caller owns and keeps for the life
/// of its window; a test that only wants the pixels of one frame allocates one
/// here rather than each repeating the two lines.
fn paint<S: DirectorySource>(
    browser: &Browser<S>,
    scale: Scale,
    theme: &Theme,
    viewport: Rect,
    chrome: &crate::ManagerChrome<'_>,
    artwork: &mut dyn IconArtwork,
) -> Surface {
    let mut surface = Surface::new(viewport.width, viewport.height).expect("surface");
    crate::render_into(
        &mut surface,
        browser,
        scale,
        theme,
        viewport,
        chrome,
        artwork,
    );
    surface
}

/// The absolute-path key the mock indexes a directory by — the one shared
/// spelling, so tests, the model, and the VFS engine agree on the path
/// string.
fn key(components: &[String]) -> String {
    crate::vfs::spell_absolute_path(components)
}

// --- The places / devices rail -----------------------------------------

/// A home directory's path components, as the app reads them from the user's
/// own identity.
fn home() -> Vec<String> {
    vec!["Users".to_string(), "ann".to_string()]
}

/// One offered volume, serving and keeping no accounting.
fn volume(label: &str, target: &str, medium: Option<BlkMedium>) -> Volume {
    Volume {
        label: label.to_string(),
        target: target.to_string(),
        medium,
        facts: VolumeFacts {
            filesystem: String::new(),
            title: String::new(),
            class: tairix_abi::sysinfo::VolumeClass::Local,
            free: None,
            availability: tairix_abi::sysinfo::MountAvailability::Available,
            owner: None,
            volume_id: [0; 16],
            identity: [0; 16],
            read_only: false,
            titled: false,
            title_writes: false,
        },
        offered: true,
    }
}

/// Every row's label, in rail order.
fn place_labels(places: &Places) -> Vec<String> {
    places
        .rows()
        .iter()
        .map(|row| row.label().to_string())
        .collect()
}

#[test]
fn the_rail_lists_the_users_places_then_the_volumes_in_one_order() {
    let places = Places::new(
        &home(),
        &[
            volume("Scratch", "/Storage/Scratch", Some(SSD)),
            volume("Backup", "/Storage/Backup", Some(HARD_DISK)),
        ],
    );
    // The user's own places first, in their fixed order, then the volumes
    // sorted by label whatever order the mount table paged them out in.
    assert_eq!(
        place_labels(&places),
        ["Home", "Desktop", "Backup", "Scratch"]
    );
    assert_eq!(places.volume_start(), Some(2));
    assert_eq!(places.rows()[0].kind(), PlaceKind::Home);
    assert_eq!(places.rows()[1].kind(), PlaceKind::UserFolder);
    assert_eq!(places.rows()[2].kind(), PlaceKind::Volume);
    // The fixed places navigate where their names say, whether or not those
    // directories exist — the model performs no I/O and never checks. Home is
    // the user's own files, not the root of their home directory.
    assert_eq!(
        places.rows()[0].components(),
        ["Users", "ann", "Home"].map(String::from)
    );
    assert_eq!(
        places.rows()[1].components(),
        ["Users", "ann", "Desktop"].map(String::from)
    );
    assert_eq!(places.rows()[0].icon(), IconKind::Home);
    // With no volumes there is nothing to separate.
    assert_eq!(Places::new(&home(), &[]).volume_start(), None);
    // Without a home there is nothing for the home rows to hang off, and the
    // system's own tree is no place — never a row navigating nowhere.
    assert!(Places::new(&[], &[]).is_empty());
}

/// A file can be made anywhere that stores files but on a volume mounted
/// read-only, the deepest volume holding the folder deciding.
#[test]
fn a_folder_is_writable_unless_its_volume_is_mounted_read_only() {
    let mut disc = volume("Disc", "/Storage/Disc", None);
    disc.facts.read_only = true;
    let places = Places::new(&home(), &[disc, volume("Stick", "/Storage/Stick", None)]);
    let at = |path: &[&str]| {
        places.writable_at(&path.iter().copied().map(String::from).collect::<Vec<_>>())
    };
    assert!(at(&["Users", "ann", "Home"]), "on no listed volume");
    assert!(at(&["Storage", "Stick", "Notes"]));
    assert!(!at(&["Storage", "Disc"]), "the read-only volume's root");
    assert!(!at(&["Storage", "Disc", "Sub"]), "and what it holds");
    assert!(!at(&[]), "the root view stores nothing");
    assert!(!at(&["Storage"]), "nor the storage catalog");
    assert!(
        !at(&["System", "Applications"]),
        "nor the system's own tree"
    );
}

/// Only the storage catalog and the volumes directly beneath it are places:
/// the root volume and the system tree's own mounts are reached by
/// navigating, as any folder is.
#[test]
fn only_the_storage_catalog_and_its_volumes_are_offered_as_storage() {
    let places = Places::new(
        &home(),
        &[
            volume("System", "/System", None),
            volume("Logs", "/System/Logs", None),
            volume("Settings", "/System/Settings", None),
            volume("Root", "/", None),
            volume("Deep", "/Storage/Backup/Nested", None),
            volume("Storage", "/Storage", None),
            volume("Backup", "/Storage/Backup", Some(HARD_DISK)),
        ],
    );
    assert_eq!(
        place_labels(&places),
        ["Home", "Desktop", "Backup", "Storage"]
    );
    assert_eq!(
        places.rows()[3].components(),
        [STORAGE_CATALOG].map(String::from)
    );
    assert!(
        places.rows()[0].facts().is_none(),
        "a folder states no facts"
    );
    assert!(places.rows()[2].facts().is_some(), "a volume does");
}

/// A mount record for `target`, serving as `availability` says, with
/// `avail` 4 KiB blocks free to an ordinary write.
fn mount(
    target: &str,
    availability: tairix_abi::sysinfo::MountAvailability,
    avail: u64,
) -> tairix_abi::sysinfo::MountRecord {
    use tairix_abi::driver::filesystem::{MountFlags, VolumeStats};
    use tairix_abi::sysinfo::{MountRecord, MountVolumeState};
    MountRecord::new(
        b"usb0",
        target.as_bytes(),
        b"fat32",
        MountFlags::default(),
        MountVolumeState {
            usage: VolumeStats {
                block_size: 4096,
                in_reserve: false,
                total_blocks: 1000,
                free_blocks: avail,
                avail_blocks: avail,
                files: 0,
                files_free: 0,
            },
            availability,
            medium: Some(STICK),
        },
        [0; tairix_abi::sysinfo::VOLUME_ID_LEN],
    )
    .expect("a well-formed record")
}

/// A volume is offered while its data can be read, labelled by its mount
/// point's leaf and stating what its record says of it; one whose device has
/// gone is not offered.
#[test]
fn a_mount_is_offered_as_a_volume_while_it_serves() {
    use tairix_abi::sysinfo::MountAvailability;
    let degraded = Volume::from_mount(&mount("/Storage/Stick", MountAvailability::Degraded, 250))
        .expect("a degraded volume still serves");
    assert_eq!(degraded.label, "Stick");
    assert_eq!(degraded.target, "/Storage/Stick");
    assert_eq!(degraded.medium, Some(STICK));
    assert_eq!(degraded.facts.filesystem, "fat32");
    assert_eq!(degraded.facts.free, Some(250 * 4096));
    assert_eq!(degraded.facts.availability, MountAvailability::Degraded);
    assert!(degraded.offered);
    for gone in [
        MountAvailability::UnavailableDirty,
        MountAvailability::UnavailableLost,
    ] {
        let unavailable =
            Volume::from_mount(&mount("/Storage/Stick", gone, 1)).expect("a listed volume");
        assert!(!unavailable.offered, "its device is gone");
    }
    let root = Volume::from_mount(&mount("/", MountAvailability::Available, 1))
        .expect("the view's root is a volume");
    assert_eq!(
        root.label, "/",
        "it names no leaf, so it is labelled by itself"
    );
}

/// A volume attached for one principal is theirs to eject, by the identity its
/// record carries; a machine's volume is no one's.
#[test]
fn a_volume_attached_for_a_principal_is_theirs_to_eject() {
    use tairix_abi::sysinfo::{MountAvailability, MountRecord, VolumeClass};
    let machine = Volume::from_mount(&mount("/Storage/Stick", MountAvailability::Available, 1))
        .expect("a volume");
    assert_eq!(machine.facts.owner, None);
    assert!(!machine.facts.ejectable_by(1000));
    let record = mount("/Storage/floppy", MountAvailability::Available, 1);
    let image = MountRecord::new(
        record.source_bytes(),
        record.target_bytes(),
        record.fstype_bytes(),
        record.flags(),
        tairix_abi::sysinfo::MountVolumeState {
            usage: record.usage(),
            availability: record.availability(),
            medium: record.medium(),
        },
        [7; tairix_abi::sysinfo::VOLUME_ID_LEN],
    )
    .expect("a well-formed record")
    .with_owner(tairix_abi::sysinfo::MountOwner {
        uid: 1000,
        private: true,
    })
    .with_class(VolumeClass::Image)
    .with_title(tairix_abi::driver::filesystem::VolumeTitle::new("Lemmings").expect("a title"));
    let image = Volume::from_mount(&image).expect("a volume");
    assert_eq!(image.facts.owner, Some(1000));
    assert_eq!(
        (image.facts.title.as_str(), image.facts.class),
        ("Lemmings", VolumeClass::Image)
    );
    assert_eq!(
        (machine.facts.title.as_str(), machine.facts.class),
        ("", VolumeClass::Local),
        "a machine's volume carries no title"
    );
    assert_eq!(image.facts.volume_id, [7; 16]);
    assert!(image.facts.ejectable_by(1000));
    assert!(!image.facts.ejectable_by(1001), "someone else's");
    let unnamed = VolumeFacts {
        volume_id: tairix_abi::sysinfo::VOLUME_ID_UNPUBLISHED,
        ..image.facts.clone()
    };
    assert_eq!(unnamed.ejector(), None, "a detach could not name it");
    assert!(!unnamed.ejectable_by(1000));

    let stick = VolumeFacts {
        class: VolumeClass::Removable,
        owner: None,
        ..image.facts
    };
    assert_eq!(
        stick.ejector(),
        Some(crate::Ejector::AtTheSeat),
        "a removable device's is the user at the machine's to eject"
    );
    assert!(stick.ejectable_by(1000) && stick.ejectable_by(1001));
    let unnamed_stick = VolumeFacts {
        volume_id: tairix_abi::sysinfo::VOLUME_ID_UNPUBLISHED,
        ..stick
    };
    assert_eq!(unnamed_stick.ejector(), None);
}

/// A volume's record says whether its format takes a title, and one withheld
/// from its reader says it takes none.
#[test]
fn a_volume_carries_whether_its_format_takes_a_title() {
    use tairix_abi::sysinfo::MountAvailability;
    let record = mount("/Storage/Stick", MountAvailability::Available, 1);
    let titled = |record| Volume::from_mount(&record).expect("a volume").facts.titled;
    assert!(
        !titled(record),
        "until the kernel says its format takes one"
    );
    assert!(titled(record.with_titled(true)));
    assert!(!titled(record.with_titled(true).withheld()), "withheld");
}

/// Who may retitle a volume follows its class and claim: a disk image's owner
/// alone, anyone for a device's volume — the kernel deciding, and an
/// administrator asked where it refuses the authority — and no one for a share,
/// an image no one owns, or a volume no retitle could name.
#[test]
fn who_may_retitle_a_volume_follows_its_class_and_claim() {
    use crate::places::{REASON_NOT_YOURS, REASON_SHARE_TITLE, REASON_UNNAMED_VOLUME};
    use crate::{Retitler, Retitling};
    use tairix_abi::sysinfo::{VolumeClass, VOLUME_ID_UNPUBLISHED};

    let facts = |class, owner| VolumeFacts {
        class,
        owner,
        volume_id: [7; 16],
        titled: true,
        title_writes: true,
        ..volume("v", "/Storage/v", None).facts
    };
    let image = facts(VolumeClass::Image, Some(1000));
    assert_eq!(image.retitler(), Ok(Retitler::Owner(1000)));
    assert_eq!(
        image.retitling_by(Some(1000)),
        Retitling::Allowed(Retitler::Owner(1000))
    );
    assert_eq!(
        image.retitling_by(Some(1001)),
        Retitling::Refused(REASON_NOT_YOURS),
        "someone else's"
    );
    assert!(
        !Retitler::Owner(1000).administered(),
        "an image is its owner's alone"
    );
    for (device, retitler) in [
        (facts(VolumeClass::Removable, None), Retitler::AtTheSeat),
        (facts(VolumeClass::Local, None), Retitler::Administrator),
    ] {
        assert_eq!(device.retitler(), Ok(retitler));
        assert!(retitler.administered(), "an administrator may be asked");
        for uid in [1000, 1001] {
            assert_eq!(
                device.retitling_by(Some(uid)),
                Retitling::Allowed(retitler),
                "anyone may ask, the kernel deciding"
            );
        }
        let unnamed = VolumeFacts {
            volume_id: VOLUME_ID_UNPUBLISHED,
            ..device
        };
        assert_eq!(unnamed.retitler(), Err(REASON_UNNAMED_VOLUME));
    }
    assert_eq!(
        facts(VolumeClass::Network, Some(1000)).retitler(),
        Err(REASON_SHARE_TITLE)
    );
    assert_eq!(
        facts(VolumeClass::Image, None).retitler(),
        Err(REASON_NOT_YOURS),
        "an image no one owns"
    );
}

/// A viewer the rule admits is refused a format that keeps no title, and told
/// a read-only or absent volume is not retitled as it is; one the kernel would
/// not name retitles nothing.
#[test]
fn a_volume_is_retitled_only_where_its_format_and_mount_allow() {
    use crate::places::{
        REASON_NOT_YOURS, REASON_TITLE_ABSENT, REASON_TITLE_READ_ONLY, REASON_UNKNOWN_VIEWER,
        REASON_UNTITLED_FORMAT,
    };
    use crate::Retitling;
    use tairix_abi::sysinfo::{MountAvailability, VolumeClass};

    let stick = VolumeFacts {
        class: VolumeClass::Removable,
        volume_id: [7; 16],
        titled: true,
        title_writes: true,
        ..volume("v", "/Storage/v", None).facts
    };
    let changed = |change: fn(&mut VolumeFacts)| {
        let mut facts = stick.clone();
        change(&mut facts);
        facts.retitling_by(Some(1000))
    };
    assert_eq!(stick.retitling_by(Some(1000)).refusal(), None);
    assert_eq!(
        stick.retitling_by(None),
        Retitling::Refused(REASON_UNKNOWN_VIEWER)
    );
    assert_eq!(
        changed(|facts| facts.titled = false),
        Retitling::Refused(REASON_UNTITLED_FORMAT)
    );
    assert_eq!(
        changed(|facts| {
            facts.class = VolumeClass::Image;
            facts.owner = Some(1001);
            facts.titled = false;
        }),
        Retitling::Refused(REASON_NOT_YOURS),
        "another's image is refused as theirs, whatever its record withholds"
    );
    assert_eq!(
        changed(|facts| facts.title_writes = false),
        Retitling::Unavailable(REASON_TITLE_READ_ONLY)
    );
    assert_eq!(
        changed(|facts| facts.read_only = true).refusal(),
        None,
        "an image whose files take no writes may still take a title"
    );
    assert_eq!(
        changed(|facts| facts.availability = MountAvailability::RecoveryConflict),
        Retitling::Unavailable(REASON_TITLE_READ_ONLY)
    );
    assert_eq!(
        changed(|facts| facts.availability = MountAvailability::UnavailableLost),
        Retitling::Unavailable(REASON_TITLE_ABSENT)
    );
}

/// Another principal's private volume is withheld from this session, which
/// cannot open it, so it is no place on the rail; listed in `/Storage`, its
/// root is still a drive, so the catalog stays a list of drives.
#[test]
fn another_principals_private_volume_is_no_place_but_still_a_drive() {
    use tairix_abi::sysinfo::MountAvailability;
    let theirs = Volume::from_mount(
        &mount("/Storage/letters", MountAvailability::Available, 1)
            .with_owner(tairix_abi::sysinfo::MountOwner {
                uid: 1001,
                private: true,
            })
            .withheld(),
    )
    .expect("a volume");
    assert!(!theirs.offered);
    assert_eq!(theirs.facts.free, None, "its figures are withheld");
    let mine = volume("Backup", "/Storage/Backup", Some(HARD_DISK));
    let places = Places::new(&home(), &[mine, theirs]);
    assert_eq!(place_labels(&places), ["Home", "Desktop", "Backup"]);
    let mut fs = MockFs::fixture();
    fs.dirs.insert(
        "/Storage".to_string(),
        ["Backup", "letters"]
            .into_iter()
            .map(Entry::directory)
            .collect(),
    );
    let mut browser = Browser::open_at(fs, components("/Storage")).expect("Storage");
    assert!(browser.mark_volume_roots(&places));
    let marked = drives(&browser);
    assert!(
        marked.iter().all(|(_, drive)| drive.is_some()),
        "every entry is a drive: {marked:?}"
    );
}

/// A volume listed at a target an offered one holds marks no second drive
/// there: the offered one's facts are the drive's.
#[test]
fn an_unoffered_volume_never_marks_a_target_an_offered_one_holds() {
    use tairix_abi::sysinfo::MountAvailability;
    let mut gone = volume("Backup", "/Storage/Backup", None);
    gone.offered = false;
    gone.facts.availability = MountAvailability::UnavailableLost;
    let places = Places::new(
        &home(),
        &[gone, volume("Backup", "/Storage/Backup", Some(HARD_DISK))],
    );
    let mut fs = MockFs::fixture();
    fs.dirs.insert(
        "/Storage".to_string(),
        ["Backup"].into_iter().map(Entry::directory).collect(),
    );
    let mut browser = Browser::open_at(fs, components("/Storage")).expect("Storage");
    assert!(browser.mark_volume_roots(&places));
    assert_eq!(
        browser.entries()[0]
            .volume()
            .map(|facts| facts.availability),
        Some(MountAvailability::Available)
    );
}

/// A volume's facts are found by its identity whether or not the rail offers
/// it, and one the mount table did not list has none.
#[test]
fn a_volume_is_found_by_its_identity_offered_or_not() {
    use tairix_abi::sysinfo::MountAvailability;
    let mut gone = volume("Game", "/Storage/Game", None);
    gone.offered = false;
    gone.facts.availability = MountAvailability::UnavailableLost;
    gone.facts.volume_id = [4; 16];
    let mut backup = volume("Backup", "/Storage/Backup", Some(HARD_DISK));
    backup.facts.volume_id = [5; 16];
    let places = Places::new(&home(), &[gone, backup]);
    assert_eq!(
        places.volume_facts([4; 16]).map(|facts| facts.availability),
        Some(MountAvailability::UnavailableLost)
    );
    assert_eq!(
        places.volume_facts([5; 16]).map(|facts| facts.availability),
        Some(MountAvailability::Available)
    );
    assert!(places.volume_facts([6; 16]).is_none());
}

/// One row per target, whatever the order the mount table pages the volumes
/// out in: the least label survives a duplicate, and equal labels keep the
/// order they were offered in.
#[test]
fn a_duplicated_target_keeps_one_row_whatever_the_paging_order() {
    let offered = [
        volume("Zeta", "/Storage/a", None),
        volume("Same", "/Storage/second", None),
        volume("Alpha", "/Storage/a", None),
        volume("Same", "/Storage/first", None),
        volume("Home", "/Storage/a", None),
    ];
    let forwards = Places::new(&home(), &offered);
    assert_eq!(
        place_labels(&forwards),
        ["Home", "Desktop", "Alpha", "Same", "Same"]
    );
    let same: Vec<&[String]> = forwards.rows()[3..]
        .iter()
        .map(crate::places::Place::components)
        .collect();
    assert_eq!(
        same,
        [
            ["Storage", "second"].map(String::from).as_slice(),
            ["Storage", "first"].map(String::from).as_slice()
        ],
        "equal labels in the order offered"
    );
    let mut reversed = offered.clone();
    reversed.reverse();
    let backwards = Places::new(&home(), &reversed);
    assert_eq!(backwards.rows()[2], forwards.rows()[2], "the same survivor");
}

/// A bare open lands among the user's own files first and their home next;
/// the root view is the caller's last resort.
#[test]
fn a_bare_open_tries_the_user_files_then_the_home() {
    let [first, second] = crate::bare_open_places(&home());
    assert_eq!(first, ["Users", "ann", "Home"].map(String::from));
    assert_eq!(second, home());
}

#[test]
fn every_storage_medium_draws_its_own_drive_icon() {
    let places = Places::new(
        &[],
        &[
            volume("Disk", "/Storage/Disk", Some(HARD_DISK)),
            volume("Fast", "/Storage/Fast", Some(SSD)),
            volume("Stick", "/Storage/Stick", Some(STICK)),
            volume("Guest", "/Storage/Guest", Some(VIRTUAL)),
            volume("Plain", "/Storage/Plain", None),
        ],
    );
    let icons: Vec<(String, IconKind)> = places
        .rows()
        .iter()
        .filter(|row| row.kind() == PlaceKind::Volume)
        .map(|row| (row.label().to_string(), row.icon()))
        .collect();
    // Sorted by label: Disk, Fast, Guest, Plain, Stick. A paravirtual device
    // and an unreported medium both draw the generic drive — never a guess at
    // hardware that was not reported.
    assert_eq!(
        icons,
        [
            ("Disk".to_string(), IconKind::DiskHard),
            ("Fast".to_string(), IconKind::DiskSolidState),
            ("Guest".to_string(), IconKind::Disk),
            ("Plain".to_string(), IconKind::Disk),
            ("Stick".to_string(), IconKind::DiskUsb),
        ]
    );
}

#[test]
fn a_malformed_or_duplicate_volume_is_dropped_never_guessed_at() {
    let over_long = "v".repeat(crate::MAX_PLACE_LABEL + 1);
    let places = Places::new(
        &home(),
        &[
            volume("Good", "/Storage/Good", None),
            // No label to show.
            volume("", "/Storage/Nameless", None),
            // A label longer than a row will ever accept.
            volume(&over_long, "/Storage/Long", None),
            // A label carrying a control character.
            volume("Ba\nd", "/Storage/Control", None),
            // A target that is not an absolute path.
            volume("Relative", "Storage/Relative", None),
            // A second row for a target an accepted row already covers.
            volume("Twin", "/Storage/Good", None),
            // A volume landing on a fixed place's own target.
            volume("Shadow", "/Users/ann/Home", None),
        ],
    );
    assert_eq!(place_labels(&places), ["Home", "Desktop", "Good"]);
    // The colliding volume never displaced the fixed row.
    assert_eq!(places.rows()[0].kind(), PlaceKind::Home);
}

#[test]
fn the_rail_hit_test_inverts_the_layout_exactly_at_the_row_boundaries() {
    use tairix_geometry::Point;

    let theme = Theme::dark();
    let window = Rect::new(0, 0, 400, 400);
    let places = Places::new(&home(), &[volume("Backup", "/Storage/Backup", None)]);
    let view =
        crate::render::sidebar_view(window, Scale::ONE, &theme, Some(&places), BAND).expect("rail");
    assert_eq!(view.bar_rect(), None, "every row fits, so no bar");

    for index in 0..places.len() {
        let rect = view.shown_row_rect(index).expect("a shown row");
        let (left, top) = (rect.origin.x, rect.origin.y);
        let (right, bottom) = (rect.right() - 1, rect.bottom() - 1);
        // Both corners of the row resolve to it, and the pixel above its top
        // belongs to whatever is above — never to this row.
        assert_eq!(view.index_at(Point::new(left, top)), Some(index));
        assert_eq!(view.index_at(Point::new(right, bottom)), Some(index));
        assert_ne!(view.index_at(Point::new(left, top - 1)), Some(index));
    }
    // The separation between the user's places and the volumes is not a row.
    let band = view.separator_rect().expect("separator");
    assert_eq!(view.index_at(band.origin), None);
    // Nothing outside the rail resolves: past its right edge, or below the
    // last row.
    let width = i32::try_from(view.width()).expect("rail width");
    assert_eq!(view.index_at(Point::new(width, band.origin.y)), None);
    let last = view.shown_row_rect(places.len() - 1).expect("last row");
    assert_eq!(view.index_at(Point::new(0, last.bottom())), None);
}

/// A rail longer than the window scrolls: every row is laid out whole, the
/// rail carries a bar carved from its own trailing edge, and a row past the
/// window's end is reached by scrolling rather than dropped.
#[test]
fn a_rail_longer_than_its_window_scrolls_every_row_into_reach() {
    use tairix_abi::driver::input::SCROLL_UNITS_PER_DETENT;
    use tairix_geometry::Point;

    let theme = Theme::dark();
    let volumes: Vec<Volume> = (0..24)
        .map(|at| {
            volume(
                &alloc::format!("Disk {at:02}"),
                &alloc::format!("/Storage/d{at:02}"),
                None,
            )
        })
        .collect();
    let mut places = Places::new(&home(), &volumes);
    let window = Rect::new(0, 0, 400, 300);
    let rail = |places: &Places| {
        crate::render::sidebar_view(window, Scale::ONE, &theme, Some(places), BAND).expect("rail")
    };
    let view = rail(&places);
    let bar = view.bar_rect().expect("a rail this long carries a bar");
    assert_eq!(
        bar.right(),
        view.rail_rect().right(),
        "carved from the rail"
    );
    assert_eq!(view.rows_area().right(), bar.left(), "beside the rows");
    assert!(view.content_height() > u64::from(view.rail_rect().height));
    let last = places.len() - 1;
    assert!(view.row_rect(last).is_some(), "the last row is laid out");
    assert_eq!(view.shown_row_rect(last), None, "past the window's end");

    let mut damage = tairix_controls::damage::sink();
    let wheel = crate::render::sidebar_scroll_wheel(
        &mut places,
        (window, Scale::ONE, &theme),
        BAND,
        (0, 100 * SCROLL_UNITS_PER_DETENT),
        &mut damage,
    );
    assert!(wheel, "the wheel scrolled the rail");
    assert!(damage.bounds().contains(bar.origin), "the bar was reported");
    let view = rail(&places);
    let shown = view.shown_row_rect(last).expect("scrolled into view");
    let at = Point::new(shown.origin.x + 1, shown.origin.y + 1);
    assert_eq!(
        crate::render::sidebar_index_at(window, Scale::ONE, &theme, Some(&places), BAND, at),
        Some(last),
        "a press where the last row shows lands on it"
    );
    assert_eq!(
        view.index_at(Point::new(bar.origin.x, at.y)),
        None,
        "the bar is no row"
    );
}

/// A row the rail's edge cuts is drawn cut and still chosen where it shows,
/// and a key that moves the cursor off the shown rows scrolls it back in.
#[test]
fn a_part_scrolled_rail_row_is_chosen_where_it_shows_and_the_cursor_is_revealed() {
    use tairix_geometry::Point;

    let theme = Theme::dark();
    let volumes: Vec<Volume> = (0..24)
        .map(|at| {
            volume(
                &alloc::format!("Disk {at:02}"),
                &alloc::format!("/Storage/d{at:02}"),
                None,
            )
        })
        .collect();
    let mut places = Places::new(&home(), &volumes);
    let window = Rect::new(0, 0, 400, 300);
    places.scroll_mut().set_offset(5);
    let view =
        crate::render::sidebar_view(window, Scale::ONE, &theme, Some(&places), BAND).expect("rail");
    let whole = view.row_rect(0).expect("the first row");
    let cut = view.shown_row_rect(0).expect("part of it shows");
    assert!(
        cut.height < whole.height,
        "{cut:?} is only part of {whole:?}"
    );
    assert_eq!(
        cut.origin.y,
        view.rows_area().origin.y,
        "cut at the rail's top"
    );
    assert_eq!(
        view.index_at(Point::new(cut.origin.x, cut.origin.y)),
        Some(0)
    );

    places.set_cursor(places.len() - 1);
    let mut damage = tairix_controls::damage::sink();
    assert!(crate::render::sidebar_reveal(
        &mut places,
        (window, Scale::ONE, &theme),
        BAND,
        &mut damage
    ));
    let view =
        crate::render::sidebar_view(window, Scale::ONE, &theme, Some(&places), BAND).expect("rail");
    let shown = view.shown_row_rect(places.len() - 1).expect("revealed");
    assert_eq!(shown.height, whole.height, "revealed whole");
    assert!(
        !crate::render::sidebar_reveal(
            &mut places,
            (window, Scale::ONE, &theme),
            BAND,
            &mut damage
        ),
        "a row already shown whole needs no scroll"
    );
}

#[test]
fn the_content_area_is_inset_by_the_rail_and_untouched_without_one() {
    let theme = Theme::dark();
    let window = Rect::new(0, 0, 400, 300);
    let places = Places::new(&home(), &[]);
    let view =
        crate::render::sidebar_view(window, Scale::ONE, &theme, Some(&places), BAND).expect("rail");
    let rail = view.width();
    assert!(rail > 0);

    let inset = crate::render::content_area(window, Scale::ONE, &theme, Some(&places), BAND);
    assert_eq!(inset.origin.x, i32::try_from(rail).expect("rail width"));
    assert_eq!(inset.width, window.width - rail);
    assert_eq!(inset.origin.y, window.origin.y);
    assert_eq!(inset.height, window.height);
    // Everything the view lays out follows the inset, so the scrollbar sits
    // against the window's right edge rather than the rail's.
    let bar = crate::render::scrollbar_bounds(Scale::ONE, &theme, inset, BAND).expect("scrollbar");
    assert!(bar.origin.x > inset.origin.x);
    assert!(u32::try_from(bar.origin.x).expect("bar x") + bar.width <= window.width);

    // With no rail the area is the window, byte for byte, so a view without a
    // sidebar is laid out exactly as it was before there was one.
    assert_eq!(
        crate::render::content_area(window, Scale::ONE, &theme, None, BAND),
        window
    );
    // An empty rail is no rail at all.
    let empty = Places::default();
    assert!(crate::render::sidebar_view(window, Scale::ONE, &theme, Some(&empty), BAND).is_none());
    assert_eq!(
        crate::render::content_area(window, Scale::ONE, &theme, Some(&empty), BAND),
        window
    );
}

/// A hidden command band reserves nothing and resolves nothing: the listing
/// starts at the top of the window, the rail beside it does too, and no point
/// in the window answers as a toolbar command or a manager tool.
///
/// The file manager opens with the band hidden, so this is the layout every
/// window is drawn in until the user asks for the strip.
#[test]
fn a_hidden_toolbar_band_reserves_no_height_and_resolves_nothing() {
    use crate::chrome::{ManagerToolModel, ToolbarBand, MANAGER_TOOLS};
    use crate::render::{
        chrome_height, manager_tool_at, sidebar_view, toolbar_command_at, toolbar_height,
    };
    use tairix_geometry::Point;

    const HIDDEN: ToolbarBand = ToolbarBand::Hidden;

    let theme = Theme::dark();
    let window = Rect::new(0, 0, 400, 300);
    let places = Places::new(&home(), &[]);
    let browser = Browser::open_root(MockFs::fixture()).expect("root");

    assert!(
        toolbar_height(Scale::ONE, &theme) > 0,
        "the band has a size"
    );
    assert_eq!(
        chrome_height(Scale::ONE, &theme, HIDDEN),
        0,
        "but a window that does not draw it reserves none of it"
    );
    assert_eq!(
        chrome_height(Scale::ONE, &theme, BAND),
        toolbar_height(Scale::ONE, &theme)
    );

    // The rail starts at the top of the window rather than below a band that
    // is not there.
    let hidden_rail =
        sidebar_view(window, Scale::ONE, &theme, Some(&places), HIDDEN).expect("rail");
    let shown_rail = sidebar_view(window, Scale::ONE, &theme, Some(&places), BAND).expect("rail");
    assert_eq!(hidden_rail.rail_rect().origin.y, window.origin.y);
    assert!(shown_rail.rail_rect().origin.y > hidden_rail.rail_rect().origin.y);
    assert!(hidden_rail.rail_rect().height > shown_rail.rail_rect().height);

    // No point in the window resolves to a command or a tool: there is no
    // drawn button for a press to land on, and hit-testing a band that was
    // never painted would take presses from the listing beneath it.
    for (x, y) in (0..window.width).flat_map(|x| [0_i32, 4, 12, 40, 299].map(move |y| (x, y))) {
        let point = Point::new(i32::try_from(x).expect("window width"), y);
        assert_eq!(
            toolbar_command_at(&browser, Scale::ONE, &theme, window, HIDDEN, point),
            None,
            "no command at {point:?}"
        );
        assert_eq!(
            manager_tool_at(
                &browser,
                Scale::ONE,
                &theme,
                window,
                HIDDEN,
                point,
                MANAGER_TOOLS,
                ManagerToolModel::new(true),
            ),
            None,
            "no tool at {point:?}"
        );
    }
    // Shown, the same band answers — so the hidden case is the flag, not a
    // window that could never have resolved one.
    let band = toolbar_height(Scale::ONE, &theme);
    let hit = (0..band)
        .flat_map(|y| (0..window.width).map(move |x| (x, y)))
        .find_map(|(x, y)| {
            let point = Point::new(i32::try_from(x).ok()?, i32::try_from(y).ok()?);
            toolbar_command_at(&browser, Scale::ONE, &theme, window, BAND, point)
        })
        .is_some();
    assert!(hit, "the drawn band resolves a command");
}

/// The command toolbar is window chrome: its band spans the whole window, so
/// it reaches the leading edge and aligns with the rest of the desktop's
/// chrome whether or not a rail is drawn below it.
///
/// The band was inset by the rail, so the manager's toolbar started a rail's
/// width in from the window edge while the picker's did not.
#[test]
fn the_toolbar_band_spans_the_whole_window_above_the_rail() {
    use crate::chrome::{ManagerToolModel, ToolbarCommand, MANAGER_TOOLS};
    use crate::render::{sidebar_index_at, sidebar_view, toolbar_command_at, toolbar_height};
    use tairix_geometry::Point;

    let theme = Theme::dark();
    let window = Rect::new(0, 0, 400, 300);
    let places = Places::new(&home(), &[]);
    let band = toolbar_height(Scale::ONE, &theme);
    let rail = sidebar_view(window, Scale::ONE, &theme, Some(&places), BAND)
        .expect("rail")
        .width();
    assert!(rail > 0);

    // Descended, so the leading navigation command is enabled and resolves.
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.open_index(2).expect("enter System");

    let paint = |sidebar: Option<&Places>| {
        paint(
            &browser,
            Scale::ONE,
            &theme,
            window,
            &crate::ManagerChrome {
                tools: MANAGER_TOOLS,
                tool_model: ManagerToolModel::new(true),
                sidebar,
                toolbar: BAND,
                renaming: None,
            },
            &mut NoArtwork,
        )
    };
    // The band is measured from the window, so drawing a rail changes not one
    // pixel of it: the manager's toolbar sits exactly where the picker's does.
    let with_rail = paint(Some(&places));
    let without_rail = paint(None);
    for y in 0..band {
        for x in 0..window.width {
            assert_eq!(
                with_rail.get(x, y),
                without_rail.get(x, y),
                "the toolbar band differs at ({x}, {y}) when a rail is drawn"
            );
        }
    }

    // The leading command sits in the strip the rail covers below the band,
    // and a press there is chrome rather than a place.
    let y = i32::try_from(band / 2).expect("band mid");
    let (x, command) = (0..window.width)
        .find_map(|x| {
            let probe = Point::new(i32::try_from(x).ok()?, y);
            toolbar_command_at(&browser, Scale::ONE, &theme, window, BAND, probe)
                .map(|cmd| (x, cmd))
        })
        .expect("an enabled command is drawn in the band");
    assert_eq!(command, ToolbarCommand::Back);
    assert!(
        x < rail,
        "the leading command at x={x} is within the rail's own {rail}-pixel strip"
    );
    assert_eq!(
        sidebar_index_at(
            window,
            Scale::ONE,
            &theme,
            Some(&places),
            BAND,
            Point::new(i32::try_from(x).expect("command x"), y),
        ),
        None
    );
}

/// The rail is laid out below the toolbar band, so its rows land on exactly
/// the row grid the path bar and the listing rows share.
///
/// The rail ran the full window height from the very top, so its rows sat a
/// band out of step with the listing beside them and read as misaligned.
#[test]
fn the_rail_starts_below_the_toolbar_band_on_the_listings_row_grid() {
    use crate::render::{
        chrome_height, content_area, entry_rect, list_header_rect, row_height, sidebar_view,
        toolbar_height,
    };

    let theme = Theme::dark();
    let window = Rect::new(0, 0, 400, 400);
    let places = Places::new(&home(), &[volume("Backup", "/Storage/Backup", None)]);
    let band = toolbar_height(Scale::ONE, &theme);
    let row = row_height(Scale::ONE, &theme);
    let view = sidebar_view(window, Scale::ONE, &theme, Some(&places), BAND).expect("rail");

    let rail = view.rail_rect();
    assert_eq!(rail.origin.x, window.origin.x);
    assert_eq!(rail.origin.y, i32::try_from(band).expect("band"));
    assert_eq!(rail.height, window.height - band);

    // The toolbar is the whole chrome, so the first rail row shares its top
    // with the list's column header, the first thing beside it.
    let first = view.row_rect(0).expect("first row");
    assert_eq!(first.origin.y, i32::try_from(band).expect("band"));
    assert_eq!(first.height, row);

    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.select(0).expect("select the first entry");
    let area = content_area(window, Scale::ONE, &theme, Some(&places), BAND);
    let header = list_header_rect(&browser, Scale::ONE, &theme, area, BAND).expect("a list");
    assert_eq!(header.origin.y, first.origin.y);
    let listing = entry_rect(&browser, Scale::ONE, &theme, area, BAND, 0).expect("first row drawn");
    assert_eq!(
        listing.origin.y,
        i32::try_from(chrome_height(Scale::ONE, &theme, BAND) + header.height).expect("chrome")
    );

    // Every drawn row is on that grid, displaced only by the volumes' band.
    let separator = view.separator_rect().expect("separator").height;
    let volume_start = places.volume_start().expect("a volume is offered");
    for index in 0..places.len() {
        let Some(rect) = view.row_rect(index) else {
            break;
        };
        let step = u32::try_from(index).expect("row index");
        let expected = band + row * step + if index >= volume_start { separator } else { 0 };
        assert_eq!(u32::try_from(rect.origin.y).expect("row top"), expected);
    }
}

/// A press in the toolbar band belongs to the toolbar, never to the rail.
///
/// The rail owned the band's leading strip, so a click aimed at the first
/// command selected a place instead.
#[test]
fn a_press_in_the_toolbar_band_is_never_a_rail_row() {
    use crate::render::{sidebar_index_at, sidebar_view, toolbar_height};
    use tairix_geometry::Point;

    let theme = Theme::dark();
    let window = Rect::new(0, 0, 400, 400);
    let places = Places::new(&home(), &[volume("Backup", "/Storage/Backup", None)]);
    let band = toolbar_height(Scale::ONE, &theme);
    let rail = sidebar_view(window, Scale::ONE, &theme, Some(&places), BAND)
        .expect("rail")
        .width();

    for y in 0..band {
        for x in 0..rail {
            assert_eq!(
                sidebar_index_at(
                    window,
                    Scale::ONE,
                    &theme,
                    Some(&places),
                    BAND,
                    Point::new(i32::try_from(x).expect("x"), i32::try_from(y).expect("y")),
                ),
                None,
                "({x}, {y}) in the toolbar band resolved to a place"
            );
        }
    }
    // The first row of pixels below the band is the rail's first row.
    assert_eq!(
        sidebar_index_at(
            window,
            Scale::ONE,
            &theme,
            Some(&places),
            BAND,
            Point::new(0, i32::try_from(band).expect("band")),
        ),
        Some(0)
    );
}

/// Paint and hit-test agree about where a toolbar tool is: the tool is drawn
/// inside the very rectangle the window-based hit-test resolves it at, rail or
/// no rail. A view with no rail — the trusted file picker — keeps the whole
/// window and resolves no place at all.
///
/// The manager painted its band inset by the rail while the hit-tests measured
/// from the window, so the two disagreed by the rail's width.
#[test]
fn the_toolbar_is_painted_where_the_window_hit_test_finds_it() {
    use crate::chrome::{ManagerTool, ManagerToolModel, MANAGER_TOOLS};
    use crate::render::{content_area, manager_tool_rect, sidebar_index_at};
    use tairix_geometry::Point;

    let theme = Theme::dark();
    let window = Rect::new(0, 0, 400, 300);
    let browser = Browser::open_root(MockFs::fixture()).expect("root");
    let places = Places::new(&home(), &[]);

    // The picker keeps the whole window and lays out no rail to press.
    assert_eq!(content_area(window, Scale::ONE, &theme, None, BAND), window);
    assert_eq!(
        sidebar_index_at(window, Scale::ONE, &theme, None, BAND, Point::new(0, 0)),
        None
    );

    let rect = manager_tool_rect(
        &browser,
        Scale::ONE,
        &theme,
        window,
        BAND,
        MANAGER_TOOLS,
        ManagerTool::NewFolder,
    )
    .expect("the New Folder tool is laid out");
    let left = u32::try_from(rect.left()).expect("tool x");
    let top = u32::try_from(rect.top()).expect("tool y");

    let paint = |sidebar: Option<&Places>, tools: &[ManagerTool]| {
        paint(
            &browser,
            Scale::ONE,
            &theme,
            window,
            &crate::ManagerChrome {
                tools,
                tool_model: ManagerToolModel::new(true),
                sidebar,
                toolbar: BAND,
                renaming: None,
            },
            &mut NoArtwork,
        )
    };
    for sidebar in [None, Some(&places)] {
        // The write tools are the only difference between the two renders, so
        // a pixel differing inside the resolved rectangle is the tool itself.
        let drawn = paint(sidebar, MANAGER_TOOLS);
        let bare = paint(sidebar, &[]);
        let painted = (left..left + rect.width)
            .any(|x| (top..top + rect.height).any(|y| drawn.get(x, y) != bare.get(x, y)));
        assert!(
            painted,
            "the New Folder tool is drawn in the rectangle the hit-test resolves it at"
        );
    }
}

/// Every chrome geometry stays total on a window too small to hold it: no
/// panic, and no row a user could not have seen.
#[test]
fn the_chrome_geometry_stays_total_for_a_degenerate_window() {
    use crate::chrome::{ManagerToolModel, MANAGER_TOOLS};
    use crate::render::{content_area, sidebar_index_at, sidebar_view, toolbar_height};
    use tairix_geometry::Point;

    let theme = Theme::dark();
    let places = Places::new(&home(), &[volume("Backup", "/Storage/Backup", None)]);
    let browser = Browser::open_root(MockFs::fixture()).expect("root");
    assert!(toolbar_height(Scale::ONE, &theme) > 1);

    // Shorter than the toolbar band: the band owns every pixel, so the rail
    // has no height and nothing in the window resolves to a place.
    let squat = Rect::new(0, 0, 400, 1);
    let view = sidebar_view(squat, Scale::ONE, &theme, Some(&places), BAND).expect("rail");
    assert_eq!(view.rail_rect().height, 0);
    assert_eq!(view.shown_row_rect(0), None);
    assert_eq!(
        sidebar_index_at(
            squat,
            Scale::ONE,
            &theme,
            Some(&places),
            BAND,
            Point::new(0, 0)
        ),
        None
    );

    // Narrower than the rail: the rail is clamped to the window and the
    // content area keeps what is left rather than wrapping past the edge.
    let narrow = Rect::new(0, 0, 3, 400);
    let thin = sidebar_view(narrow, Scale::ONE, &theme, Some(&places), BAND).expect("rail");
    assert!(thin.width() <= narrow.width);
    let area = content_area(narrow, Scale::ONE, &theme, Some(&places), BAND);
    assert!(u32::try_from(area.origin.x).expect("area x") + area.width <= narrow.width);

    // No pixels at all: no row, and still a surface rather than a panic.
    let nothing = Rect::new(0, 0, 0, 0);
    let none = sidebar_view(nothing, Scale::ONE, &theme, Some(&places), BAND).expect("rail");
    assert_eq!(none.shown_row_rect(0), None);
    assert_eq!(
        sidebar_index_at(
            nothing,
            Scale::ONE,
            &theme,
            Some(&places),
            BAND,
            Point::new(0, 0)
        ),
        None
    );
    for window in [squat, narrow, nothing] {
        let surface = paint(
            &browser,
            Scale::ONE,
            &theme,
            window,
            &crate::ManagerChrome {
                tools: MANAGER_TOOLS,
                tool_model: ManagerToolModel::new(true),
                sidebar: Some(&places),
                toolbar: BAND,
                renaming: None,
            },
            &mut NoArtwork,
        );
        assert_eq!(surface.width(), window.width);
        assert_eq!(surface.height(), window.height);
    }
}

#[test]
fn the_rail_selects_the_row_matching_the_browsers_location() {
    let browser = Browser::open_root(MockFs::fixture()).expect("root");
    let places = Places::new(&home(), &[volume("Storage", "/Storage", None)]);
    // At the root, no place matches, so nothing is selected.
    assert_eq!(
        browser.folder().and_then(|folder| places.index_of(folder)),
        None
    );
    // Standing on a place selects exactly it.
    assert_eq!(places.index_of(&["Storage".to_string()]), Some(2));
    // A directory *inside* a place is not that place: an exact match only,
    // never a claim that the user is somewhere they are not.
    assert_eq!(
        places.index_of(&["Storage".to_string(), "Backup".to_string()]),
        None
    );

    // The selection reaches the drawn rail: the frame differs once the
    // browser stands on a place.
    let theme = Theme::dark();
    let viewport = Rect::new(0, 0, 400, 300);
    let chrome = crate::ManagerChrome {
        tools: &[],
        tool_model: crate::ManagerToolModel::none(),
        sidebar: Some(&places),
        toolbar: BAND,
        renaming: None,
    };
    let unselected = paint(
        &browser,
        Scale::ONE,
        &theme,
        viewport,
        &chrome,
        &mut NoArtwork,
    );
    let mut fs = MockFs::fixture();
    fs.dirs.insert("/Storage".to_string(), Vec::new());
    let mut at_place = Browser::open_root(fs).expect("root");
    at_place
        .navigate_to(vec!["Storage".to_string()])
        .expect("navigate to Storage");
    let selected = paint(
        &at_place,
        Scale::ONE,
        &theme,
        viewport,
        &chrome,
        &mut NoArtwork,
    );
    let rail = crate::render::sidebar_view(viewport, Scale::ONE, &theme, Some(&places), BAND)
        .expect("rail")
        .row_rect(2)
        .expect("the Storage row");
    let row_y = usize::try_from(rail.origin.y).expect("row top");
    let width = usize::try_from(viewport.width).expect("width");
    let at = row_y * width;
    assert_ne!(
        unselected.pixels()[at..at + usize::try_from(rail.width).expect("row width")],
        selected.pixels()[at..at + usize::try_from(rail.width).expect("row width")]
    );
}

#[test]
fn a_rail_row_carries_every_state_the_control_offers() {
    let mut places = Places::new(&home(), &[volume("Backup", "/Storage/Backup", None)]);
    // Focus, cursor, and hover are the rail's own; each is reachable and each
    // reports whether it actually moved so a caller repaints only when needed.
    assert!(!places.is_focused());
    places.set_focused(true);
    assert!(places.is_focused());
    assert_eq!(places.cursor(), 0);
    assert!(places.move_cursor(1));
    assert_eq!(places.cursor(), 1);
    assert!(places.move_cursor(-5));
    assert_eq!(places.cursor(), 0);
    // Clamped at both ends: a held arrow never wraps round the rail.
    assert!(!places.move_cursor(-1));
    assert!(places.move_cursor(1_000));
    assert_eq!(places.cursor(), places.len() - 1);
    assert!(!places.move_cursor(1));
    // An index the rail does not have is ignored rather than stored.
    places.set_cursor(places.len());
    assert_eq!(places.cursor(), places.len() - 1);

    assert_eq!(places.hovered(), None);
    assert!(places.set_hovered(Some(2)));
    assert_eq!(places.hovered(), Some(2));
    assert!(!places.set_hovered(Some(2)));
    // A row the rail does not have clears the highlight rather than storing
    // an index nothing will ever draw.
    assert!(places.set_hovered(Some(places.len())));
    assert_eq!(places.hovered(), None);

    // Availability is only ever *taken away*, and only for a row that exists.
    assert!(places.rows().iter().all(crate::Place::is_available));
    places.set_unavailable(1);
    assert!(!places.rows()[1].is_available());
    places.set_unavailable(places.len());
    assert_eq!(
        places.rows().iter().filter(|r| !r.is_available()).count(),
        1
    );
}

/// `/Storage` holding two mounted volumes, a folder no volume is mounted at,
/// and a file named like a mount point.
fn storage() -> MockFs {
    let mut fs = MockFs::fixture();
    fs.dirs.insert(
        "/Storage".to_string(),
        vec![
            Entry::directory("Backup"),
            Entry::directory("Camera"),
            Entry::directory("Stray"),
            Entry::file("Image"),
        ],
    );
    fs.dirs.insert(
        "/Storage/Backup".to_string(),
        vec![Entry::directory("2026")],
    );
    fs
}

/// The volumes [`storage`] has mounted, one elsewhere, and one at its file.
fn storage_volumes() -> Vec<Volume> {
    vec![
        volume("Backup", "/Storage/Backup", Some(NVME)),
        volume("Camera", "/Storage/Camera", Some(SD_CARD)),
        volume("Image", "/Storage/Image", Some(STICK)),
        volume("Deep", "/Archive/Deep", Some(HARD_DISK)),
    ]
}

/// The root-first components of an absolute `path`.
fn components(path: &str) -> Vec<String> {
    crate::vfs::components_from_absolute_path(path).expect("valid path")
}

/// Each entry's drive picture, by name.
fn drives(browser: &Browser<MockFs>) -> Vec<(&str, Option<IconKind>)> {
    browser
        .entries()
        .iter()
        .map(|entry| (entry.name(), entry.drive()))
        .collect()
}

#[test]
fn a_volume_root_is_drawn_as_the_drive_it_is_on() {
    let places = Places::new(&home(), &storage_volumes());
    let mut browser = Browser::open_at(storage(), components("/Storage")).expect("Storage");

    assert!(browser.mark_volume_roots(&places));
    assert_eq!(
        drives(&browser),
        [
            ("Backup", Some(IconKind::DiskNvme)),
            ("Camera", Some(IconKind::DiskSdCard)),
            ("Stray", None),
            // A file cannot be a mount point, whatever it is named.
            ("Image", None),
        ]
    );
    assert!(
        !browser.mark_volume_roots(&places),
        "marking again changes no picture"
    );
}

#[test]
fn every_volume_root_finds_its_drive_whatever_order_the_rail_lists_it_in() {
    // The rail orders volumes by label, and these labels run opposite to the
    // names they are mounted at, so a lookup that leaned on the rail's order
    // would hand out the wrong drives.
    let volumes = [
        volume("A", "/Storage/Zulu", Some(HARD_DISK)),
        volume("B", "/Storage/Mike", Some(SSD)),
        volume("C", "/Storage/Kilo", Some(NVME)),
        volume("D", "/Storage/Alfa", Some(USB_DRIVE)),
    ];
    let mut fs = MockFs::fixture();
    fs.dirs.insert(
        "/Storage".to_string(),
        ["Alfa", "Kilo", "Lima", "Mike", "Zulu"]
            .into_iter()
            .map(Entry::directory)
            .collect(),
    );
    let mut browser = Browser::open_at(fs, components("/Storage")).expect("Storage");
    assert!(browser.mark_volume_roots(&Places::new(&home(), &volumes)));
    assert_eq!(
        drives(&browser),
        [
            ("Alfa", Some(IconKind::DiskExternal)),
            ("Kilo", Some(IconKind::DiskNvme)),
            ("Lima", None),
            ("Mike", Some(IconKind::DiskSolidState)),
            ("Zulu", Some(IconKind::DiskHard)),
        ]
    );
}

#[test]
fn an_unmounted_volume_root_is_drawn_as_a_folder_again() {
    let mut browser = Browser::open_at(storage(), components("/Storage")).expect("Storage");
    assert!(browser.mark_volume_roots(&Places::new(&home(), &storage_volumes())));

    let unmounted = Places::new(&home(), &[]);
    assert!(browser.mark_volume_roots(&unmounted));
    assert!(drives(&browser).iter().all(|(_, drive)| drive.is_none()));
    assert!(!browser.mark_volume_roots(&unmounted));
}

#[test]
fn only_the_directory_holding_a_mount_point_marks_it() {
    let places = Places::new(&home(), &storage_volumes());
    // `/Archive` is not the parent `/Storage/Backup` is mounted under, and
    // the root lists `Storage` itself, which is no volume's mount point.
    let mut root = Browser::open_root(storage()).expect("root");
    assert!(!root.mark_volume_roots(&places));
    assert!(drives(&root).iter().all(|(_, drive)| drive.is_none()));

    // Inside a volume nothing is a volume root: leaving `/Storage` for one
    // shows its folders as folders.
    let mut browser = Browser::open_at(storage(), components("/Storage")).expect("Storage");
    assert!(browser.mark_volume_roots(&places));
    assert!(browser
        .navigate_to(components("/Storage/Backup"))
        .expect("Backup"));
    assert!(!browser.mark_volume_roots(&places));
    assert_eq!(drives(&browser), [("2026", None)]);
}

#[test]
fn a_volume_root_keeps_its_drive_across_a_change_to_it() {
    let places = Places::new(&home(), &storage_volumes());
    let mut browser = Browser::open_at(storage(), components("/Storage")).expect("Storage");
    assert!(browser.mark_volume_roots(&places));

    let touched = Entry::new(
        "Backup",
        EntryKind::Directory,
        0,
        Time64::from_secs(1_700_000_000),
    );
    browser
        .apply_changes(vec![crate::watch::EntryChange::Upsert(touched)])
        .expect("merged");
    assert_eq!(drives(&browser)[0], ("Backup", Some(IconKind::DiskNvme)));
    assert!(!browser.mark_volume_roots(&places));
}

/// An in-memory directory tree with an optional set of unreadable paths.
struct MockFs {
    dirs: BTreeMap<String, Vec<Entry>>,
    denied: BTreeSet<String>,
    /// Paths that list successfully once and then fail closed on every later
    /// read, modelling a directory that becomes unreadable underneath the
    /// browser (e.g. its capability is revoked between visits).
    deny_after_first: BTreeSet<String>,
    /// How many times each path has been listed, so the read-count-dependent
    /// behaviours below can trigger.
    reads: BTreeMap<String, usize>,
    root_after_refresh: Option<Vec<Entry>>,
}

impl MockFs {
    /// The-shaped fixture: the four top-level directories, a populated
    /// `/System`, an empty `/System/Fonts`, and a `/System/Security` that
    /// exists but is unreadable (capability-gated).
    fn fixture() -> Self {
        let mut dirs = BTreeMap::new();
        dirs.insert(
            "/".to_string(),
            vec![
                Entry::directory("System"),
                Entry::directory("Users"),
                Entry::directory("Archive"),
                Entry::directory("Storage"),
            ],
        );
        dirs.insert(
            "/System".to_string(),
            vec![
                Entry::directory("Fonts"),
                Entry::directory("Security"),
                Entry::file("Kernel"),
            ],
        );
        dirs.insert("/System/Fonts".to_string(), Vec::new());
        dirs.insert("/Users".to_string(), vec![Entry::directory("alice")]);

        let mut denied = BTreeSet::new();
        denied.insert("/System/Security".to_string());

        Self {
            dirs,
            denied,
            deny_after_first: BTreeSet::new(),
            reads: BTreeMap::new(),
            root_after_refresh: None,
        }
    }
}

impl DirectorySource for MockFs {
    fn list(&mut self, components: &[String]) -> Result<Listing, Errno> {
        let path = key(components);
        if self.denied.contains(&path) {
            return Err(Errno::PermissionDenied);
        }
        let reads = self.reads.entry(path.clone()).or_insert(0);
        *reads += 1;
        let count = *reads;
        if count > 1 && self.deny_after_first.contains(&path) {
            return Err(Errno::PermissionDenied);
        }
        if path == "/" && count > 1 {
            if let Some(after) = &self.root_after_refresh {
                return Ok(Listing::Ready(after.clone()));
            }
        }
        self.dirs
            .get(&path)
            .cloned()
            .map(Listing::Ready)
            .ok_or(Errno::NotFound)
    }
}

fn names(browser: &Browser<MockFs>) -> Vec<&str> {
    browser.entries().iter().map(Entry::name).collect()
}

#[test]
fn open_root_lists_the_four_top_level_directories() {
    let browser = Browser::open_root(MockFs::fixture()).expect("root lists");
    assert!(!browser.can_go_up());
    assert_eq!(browser.path().as_deref(), Some("/"));
    // The source lists the four in insertion order; the browser shows them in
    // the shared default order (directories, then case-insensitive by name).
    assert_eq!(names(&browser), ["Archive", "Storage", "System", "Users"]);
    assert_eq!(browser.focus_index(), Some(0));
}

#[test]
fn open_root_fails_closed_when_the_root_is_unreadable() {
    let mut fs = MockFs::fixture();
    fs.denied.insert("/".to_string());
    let result = Browser::open_root(fs);
    assert_eq!(
        result.err(),
        Some(BrowseError::Source(Errno::PermissionDenied))
    );
}

#[test]
fn open_at_starts_at_the_named_directory_with_working_climb() {
    // Opening at `/System` starts *there* — its listing, its breadcrumb — and
    // climbing returns toward the root exactly as a descent would have.
    let start = crate::vfs::components_from_absolute_path("/System").expect("valid path");
    let mut browser = Browser::open_at(MockFs::fixture(), start).expect("System lists");
    assert!(browser.can_go_up());
    assert_eq!(browser.path().as_deref(), Some("/System"));
    assert_eq!(names(&browser), ["Fonts", "Security", "Kernel"]);
    assert_eq!(browser.focus_index(), Some(0));
    // A fresh open has no back history, so the first climb goes to the parent
    // rather than a remembered directory.
    assert_eq!(browser.go_up(), Ok(true));
    assert_eq!(browser.path().as_deref(), Some("/"));
    assert_eq!(names(&browser), ["Archive", "Storage", "System", "Users"]);
}

#[test]
fn open_at_empty_components_is_exactly_open_root() {
    // `open_root` is defined as `open_at(source, [])`; prove the empty path
    // opens the root so the trusted picker's home-or-root fallback is honest.
    let browser = Browser::open_at(MockFs::fixture(), Vec::new()).expect("root lists");
    assert!(!browser.can_go_up());
    assert_eq!(browser.path().as_deref(), Some("/"));
    assert_eq!(names(&browser), ["Archive", "Storage", "System", "Users"]);
}

#[test]
fn open_at_fails_closed_when_the_directory_is_unreadable() {
    // A start directory that cannot be listed refuses the open (an `Err`), so
    // the caller can fall back to a directory it can name rather than opening
    // an empty or guessed view.
    let start = crate::vfs::components_from_absolute_path("/System/Security").expect("valid path");
    let result = Browser::open_at(MockFs::fixture(), start);
    assert_eq!(
        result.err(),
        Some(BrowseError::Source(Errno::PermissionDenied))
    );
}

#[test]
fn components_from_absolute_path_parses_and_collapses_slashes() {
    use crate::vfs::components_from_absolute_path as parse;
    // The bare root and the empty string carry no components.
    assert_eq!(parse("/"), Ok(Vec::new()));
    assert_eq!(parse(""), Ok(Vec::new()));
    // Leading, trailing, and repeated separators collapse to the same list.
    let want = vec!["Users".to_string(), "root".to_string()];
    assert_eq!(parse("/Users/root"), Ok(want.clone()));
    assert_eq!(parse("/Users/root/"), Ok(want.clone()));
    assert_eq!(parse("//Users//root//"), Ok(want));
    // The parse is the exact inverse of the shared spelling.
    let round = parse("/Users/root").expect("parses");
    assert_eq!(crate::vfs::spell_absolute_path(&round), "/Users/root");
}

#[test]
fn components_from_absolute_path_rejects_a_malformed_segment() {
    use crate::vfs::components_from_absolute_path as parse;
    // `.`/`..` and a resource-reference `:` are not real leaf names, so the
    // whole path is refused rather than silently reinterpreted.
    assert_eq!(parse("/Users/.."), Err(Errno::OutOfRange));
    assert_eq!(parse("/Users/."), Err(Errno::OutOfRange));
    assert_eq!(parse("/disk:backup"), Err(Errno::OutOfRange));
}

#[test]
fn descend_and_climb_track_the_path_and_entries() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    // Sorted root order is [Archive, Storage, System, Users]; System is index 2.
    browser.open_index(2).expect("enter System");
    assert!(browser.can_go_up());
    assert_eq!(browser.path().as_deref(), Some("/System"));
    assert_eq!(names(&browser), ["Fonts", "Security", "Kernel"]);

    assert_eq!(browser.go_up(), Ok(true));
    assert_eq!(browser.path().as_deref(), Some("/"));
    assert_eq!(names(&browser), ["Archive", "Storage", "System", "Users"]);
}

#[test]
fn go_up_at_the_root_is_a_no_op() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    assert_eq!(browser.go_up(), Ok(false));
    assert!(!browser.can_go_up());
    assert_eq!(names(&browser), ["Archive", "Storage", "System", "Users"]);
}

#[test]
fn opening_a_regular_file_is_rejected_and_changes_nothing() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.open_index(2).expect("enter System");
    // Index 2 under /System is the regular file "Kernel".
    assert_eq!(browser.open_index(2), Err(BrowseError::NotADirectory));
    assert_eq!(browser.path().as_deref(), Some("/System"));
    assert_eq!(names(&browser), ["Fonts", "Security", "Kernel"]);
}

#[test]
fn opening_an_out_of_range_index_is_rejected() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    assert_eq!(browser.open_index(99), Err(BrowseError::NoSuchEntry));
    assert!(!browser.can_go_up());
}

#[test]
fn descending_into_an_unreadable_directory_fails_closed() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.open_index(2).expect("enter System");
    // Index 1 under /System is "Security", which exists but is denied: the
    // read fails and the browser stays on /System with its entries intact.
    assert_eq!(
        browser.open_index(1),
        Err(BrowseError::Source(Errno::PermissionDenied))
    );
    assert_eq!(browser.path().as_deref(), Some("/System"));
    assert_eq!(names(&browser), ["Fonts", "Security", "Kernel"]);
}

#[test]
fn an_empty_directory_has_no_selection() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.open_index(2).expect("enter System");
    browser.open_index(0).expect("enter Fonts");
    assert_eq!(browser.path().as_deref(), Some("/System/Fonts"));
    assert!(browser.entries().is_empty());
    assert_eq!(browser.focus_index(), None);
    assert_eq!(focused(&browser), None);
}

#[test]
fn open_selected_descends_into_the_selected_directory() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    // Sorted root order is [Archive, Storage, System, Users]; Users is index 3.
    browser.select(3).expect("select Users");
    browser.open_selected().expect("enter Users");
    assert_eq!(browser.path().as_deref(), Some("/Users"));
    assert_eq!(names(&browser), ["alice"]);
}

#[test]
fn selection_movement_clamps_at_both_ends() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.select_previous();
    assert_eq!(browser.focus_index(), Some(0));
    for _ in 0..10 {
        browser.select_next();
    }
    assert_eq!(browser.focus_index(), Some(3));
    assert_eq!(browser.select(99), Err(BrowseError::NoSuchEntry));
    assert_eq!(browser.focus_index(), Some(3));
}

#[test]
fn refresh_clamps_a_stale_selection_into_the_new_listing() {
    // The root shrinks to a single entry the next time it is read, modelling
    // the directory changing underneath the browser.
    let mut fs = MockFs::fixture();
    fs.root_after_refresh = Some(vec![Entry::directory("System")]);
    let mut browser = Browser::open_root(fs).expect("root");
    browser.select(3).expect("select Storage");

    browser.refresh().expect("refresh");
    assert_eq!(names(&browser), ["System"]);
    assert_eq!(browser.focus_index(), Some(0));
}

#[test]
fn render_produces_a_surface_the_size_of_the_viewport() {
    let browser = Browser::open_root(MockFs::fixture()).expect("root");
    let theme = Theme::dark();
    let surface = paint(
        &browser,
        Scale::ONE,
        &theme,
        Rect::new(0, 0, 200, 120),
        &crate::ManagerChrome::none(),
        &mut NoArtwork,
    );
    assert_eq!(surface.width(), 200);
    assert_eq!(surface.height(), 120);
}

#[test]
fn render_gives_the_selected_entry_the_shared_selection_chrome() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.select(1).expect("select second entry");
    let theme = Theme::dark();
    // Measured on the face the engine itself resolves: a hand-picked one
    // answers a question about a face nothing draws with.
    let font = BitmapFont::for_role(theme.fonts(), TextRole::Body, Scale::ONE);
    let row_height = font.glyph_height() + 4;
    let header = list_top(&theme);
    let surface = paint(
        &browser,
        Scale::ONE,
        &theme,
        Rect::new(0, 0, 200, header + row_height * 3),
        &crate::ManagerChrome::none(),
        &mut NoArtwork,
    );

    let accent = Color::from(theme.palette().accent).premultiply();
    let raised = Color::from(theme.palette().surface_raised).premultiply();
    let base = Color::from(theme.palette().surface).premultiply();
    // The chrome strip (toolbar over the path bar, top-left) carries the
    // raised role.
    assert_eq!(surface.get(0, 0), Some(raised));

    // The list is drawn through the shared `TableRow` chrome below the toolbar
    // and path bar, so entry index 0 is the first content row and the selected
    // entry index 1 the next. The selected row lifts to the raised surface
    // and shows the accent *selection rail* in its leading gutter (not a full
    // accent fill), and an unselected row stays the base surface — the one
    // selection look every collection view shares. We sample inside the
    // content column (x = 100), clear of the leading rail gutter and of the
    // reserved right-edge scrollbar gutter.
    // Entry rows begin below the toolbar and the column header: entry 0 is
    // the first content row and the selected entry 1 the second.
    let unselected_y = header + 1;
    let selected_y = header + row_height + 1;
    // The unselected row's body is the base surface.
    assert_eq!(surface.get(100, unselected_y), Some(base));
    // The selected row's body lifts to the raised surface.
    assert_eq!(surface.get(100, selected_y), Some(raised));
    // The accent selection rail sits in the selected row's leading gutter.
    let has_accent_rail = (0..20).any(|x| surface.get(x, selected_y) == Some(accent));
    assert!(
        has_accent_rail,
        "the selected row shows the shared accent selection rail"
    );
}

/// Every selected entry is drawn selected, not just the one the focus rests
/// on: a multi-selection the view did not show was one the user could not
/// see they had made. A listing with nothing selected draws no row selected.
#[test]
fn render_draws_every_selected_entry_and_none_while_nothing_is_selected() {
    let theme = Theme::dark();
    let font = BitmapFont::for_role(theme.fonts(), TextRole::Body, Scale::ONE);
    let row_height = font.glyph_height() + 4;
    let header = list_top(&theme);
    let raised = Color::from(theme.palette().surface_raised).premultiply();
    let rows_lifted = |browser: &Browser<MockFs>| -> Vec<bool> {
        let surface = paint(
            browser,
            Scale::ONE,
            &theme,
            Rect::new(0, 0, 200, header + row_height * 4),
            &crate::ManagerChrome::none(),
            &mut NoArtwork,
        );
        (0..4)
            .map(|row| surface.get(100, header + row_height * row + 1) == Some(raised))
            .collect()
    };

    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    assert_eq!(rows_lifted(&browser), [false; 4]);
    browser.select(0).expect("first");
    browser.toggle_selection(2).expect("and third");
    assert_eq!(rows_lifted(&browser), [true, false, true, false]);
}

#[test]
fn render_into_a_tiny_viewport_does_not_panic() {
    let browser = Browser::open_root(MockFs::fixture()).expect("root");
    let theme = Theme::dark();
    // Too short for even the path bar: paints what it can and returns a
    // surface rather than panicking.
    let surface = paint(
        &browser,
        Scale::ONE,
        &theme,
        Rect::new(0, 0, 4, 3),
        &crate::ManagerChrome::none(),
        &mut NoArtwork,
    );
    assert_eq!(surface.width(), 4);
    assert_eq!(surface.height(), 3);
}

/// A tile is exactly as tall as its picture and two name lines under it: the
/// picture keeps the side tiles have always drawn, the name sits half an inset
/// beneath it, and nothing is left over below.
#[test]
fn a_grid_tile_is_as_tall_as_its_picture_and_two_name_lines() {
    use crate::render::Tiles;

    let theme = Theme::dark();
    for (percent, picture, height) in [(100, 37, 86), (200, 74, 174)] {
        let scale = Scale::from_percent(percent).expect("a valid scale");
        let tiles = Tiles::Large.metrics(scale, &theme);
        assert_eq!(tiles.cell_height, height, "at {percent}%");
        let cell = Rect::new(0, 0, tiles.cell_width, tiles.cell_height);
        let layout = Tiles::Large.layout();
        assert_eq!(layout.icon_side(cell, scale, &theme), picture);
        assert_eq!(layout.label_lines(cell, scale, &theme), 2);
    }
}

/// A tile keeps whatever ends a name whole when it has to cut it: the
/// extension after the last dot, or a RISC OS file type after the last comma.
#[test]
fn a_tile_cuts_a_name_in_its_middle_keeping_its_ending() {
    use crate::render::name_cut;
    use tairix_font::Cut;

    for (name, keep) in [
        ("holiday.jpeg", 5),
        ("archive.tar.gz", 3),
        ("Sprites,ff9", 4),
        ("Makefile", 0),
        (".profile", 0),
        ("Editor.app", 4),
    ] {
        assert_eq!(name_cut(name), Cut::Middle { keep }, "{name}");
    }
}

/// A rename opens with the name's stem selected — what typing replaces —
/// keeping what ends it; a folder's name is selected whole.
#[test]
fn a_rename_selects_the_stem_and_keeps_the_ending() {
    use crate::rename_text;

    for (entry, range) in [
        (Entry::file("holiday.jpeg"), 0..7),
        (Entry::file("Sprites,ff9"), 0..7),
        (Entry::file("archive.tar.gz"), 0..11),
        (Entry::file("Makefile"), 0..8),
        (Entry::file(".profile"), 0..8),
        (
            Entry::new("Editor.app", EntryKind::Bundle, 0, Time64::UNIX_EPOCH),
            0..6,
        ),
        (Entry::directory("v1.2"), 0..4),
    ] {
        let (text, selected) = rename_text(&entry, crate::HiddenEndings::NONE);
        assert_eq!((text, selected), (entry.name(), range), "{}", entry.name());
    }
}

/// With its ending hidden a name opens for renaming as it is shown, selected
/// whole; what is typed keeps the hidden ending unless it says it again, and
/// typing nothing names nothing.
#[test]
fn a_rename_of_a_name_shown_without_its_ending_keeps_the_ending() {
    use crate::{rename_text, renamed};

    let hiding = HiddenEndings {
        applications: true,
        known_types: true,
    };
    let bundle = Entry::new("Editor.app", EntryKind::Bundle, 0, Time64::UNIX_EPOCH);
    assert_eq!(rename_text(&bundle, hiding), ("Editor", 0..6));
    assert_eq!(renamed(&bundle, hiding, "Writer"), "Writer.app");
    assert_eq!(renamed(&bundle, hiding, "Writer.APP"), "Writer.APP");
    assert_eq!(renamed(&bundle, hiding, ""), "");
    let notes = Entry::file("my.notes.txt");
    assert_eq!(rename_text(&notes, hiding), ("my.notes", 0..8));
    assert_eq!(renamed(&notes, hiding, "todo"), "todo.txt");
    assert_eq!(renamed(&notes, crate::HiddenEndings::NONE, "todo"), "todo");
}

/// A rename prepared in a window hiding endings is to the name the entry would
/// have, the hidden ending restored.
#[test]
fn a_rename_prepared_where_endings_are_hidden_restores_them() {
    use crate::RenameError;

    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser
        .set_presentation(Presentation {
            endings: HiddenEndings {
                applications: true,
                known_types: false,
            },
            ..Presentation::EXACT
        })
        .expect("presented");
    let editor = browser
        .entries()
        .iter()
        .position(|entry| entry.name() == "Editor.app")
        .expect("listed");
    browser.select(editor).expect("select Editor.app");
    let shown = browser.presentation().endings;
    let pending = browser.prepare_rename("Writer", shown).expect("a new name");
    assert_eq!(pending.to(), "/Writer.app");
    assert_eq!(
        browser.prepare_rename("Editor", shown).map(|_| ()),
        Err(RenameError::Unchanged)
    );
    assert_eq!(
        browser.prepare_rename("", shown).map(|_| ()),
        Err(RenameError::Empty)
    );
    // A field opened hiding the ending keeps it however the window has been
    // presented since.
    browser
        .set_presentation(Presentation::EXACT)
        .expect("presented");
    let pending = browser.prepare_rename("Writer", shown).expect("a new name");
    assert_eq!(pending.to(), "/Writer.app");
}

/// Every chrome length tracks the desktop's density, not just the glyphs.
///
/// The renderer had no `Scale` at all and pinned every length it derived from
/// the theme at 100%, so the toolbar strip, the scrollbar gutter, the rail's
/// padding, the tile grid and the overlays' title bands measured exactly the
/// same at 200% as at 100% while only the text around them grew.
#[test]
fn the_chrome_scales_with_the_desktop_density_not_only_its_text() {
    use crate::render::{
        chrome_height, open_with_chooser_extent, row_height, scrollbar_bounds, sidebar_view,
        toolbar_height, Tiles,
    };

    let theme = Theme::dark();
    let hidpi = Scale::from_percent(200).expect("200% is a valid scale");
    let vp = Rect::new(0, 0, 600, 600);
    let browser = Browser::open_root(MockFs::fixture()).expect("root");
    let places = Places::new(&home(), &[]);

    // The horizontal bands, top to bottom.
    assert!(toolbar_height(hidpi, &theme) > toolbar_height(Scale::ONE, &theme));
    assert!(row_height(hidpi, &theme) > row_height(Scale::ONE, &theme));
    assert!(chrome_height(hidpi, &theme, BAND) > chrome_height(Scale::ONE, &theme, BAND));

    // The reserved scrollbar gutter, and the header it begins below.
    let bar = scrollbar_bounds(Scale::ONE, &theme, vp, BAND).expect("a gutter at 100%");
    let bar_hidpi = scrollbar_bounds(hidpi, &theme, vp, BAND).expect("a gutter at 200%");
    assert!(bar_hidpi.width > bar.width);
    assert!(bar_hidpi.origin.y > bar.origin.y);

    // The places rail and the icon grid's tiles.
    let rail = sidebar_view(vp, Scale::ONE, &theme, Some(&places), BAND).expect("a rail at 100%");
    let rail_hidpi = sidebar_view(vp, hidpi, &theme, Some(&places), BAND).expect("a rail at 200%");
    assert!(rail_hidpi.width() > rail.width());
    for tiles in [Tiles::Large, Tiles::Small] {
        let at_one = tiles.metrics(Scale::ONE, &theme);
        let at_two = tiles.metrics(hidpi, &theme);
        assert!(at_two.cell_width > at_one.cell_width, "{tiles:?}");
        assert!(at_two.cell_height > at_one.cell_height, "{tiles:?}");
        assert!(at_two.gap > at_one.gap, "{tiles:?}");
    }

    // The overlay this surface still owns: the "Open With…" chooser. The
    // right-click menu and every question are not among them — their windows
    // are the desktop's, sized by the one shared rule that reads the
    // desktop's own density — and an operation's progress is a window of its
    // own.
    // The chooser is its own popup, sized to its content, so what scales with
    // the density is the extent it asks that popup to be — in both axes, since
    // both are measured from what it draws.
    {
        use crate::open_with::{AppAssociation, OpenWithChooser};
        let apps: alloc::vec::Vec<AppAssociation> = (0..3)
            .map(|n| {
                AppAssociation::new(
                    alloc::format!("App{n}"),
                    "/System/Applications/A.app",
                    alloc::vec![],
                )
            })
            .collect();
        let refs: alloc::vec::Vec<&AppAssociation> = apps.iter().collect();
        let chooser = OpenWithChooser::new(&refs, "/f", "f").expect("three candidates");
        let dense = open_with_chooser_extent(&chooser, hidpi, &theme, vp);
        let plain = open_with_chooser_extent(&chooser, Scale::ONE, &theme, vp);
        assert!(dense.0 > plain.0 && dense.1 > plain.1);
    }

    // And the whole view still paints at the higher density.
    assert!(paint(
        &browser,
        hidpi,
        &theme,
        vp,
        &crate::ManagerChrome::none(),
        &mut NoArtwork,
    )
    .pixels()
    .iter()
    .any(|p| p.a > 0));
}

// --- The VFS engine ------------------------------------------------------
//
// `VfsDirectorySource` is the production source; these tests drive it (and
// a `Browser` over it) against in-memory *encoded* `DirEntry` streams — the
// exact bytes a kernel `fs_readdir` transfer produces — so the spelling,
// decode, and refusal branches are all host-proven.

use tairix_abi::fs::{DirEntry, FileKind, FS_PATH_MAX};
use tairix_abi::time::Time64;
use tairix_fsmeta::preset::acorn::Filetype;

use crate::entry::LinkTarget;
use crate::vfs::{
    absolute_path, entries_from_dir_stream, EntryReader, LinkInfo, ListingOnly, VfsDirectorySource,
};

/// Encode `(name, kind)` children as one packed `DirEntry` stream.
fn encoded_stream(children: &[(&[u8], FileKind)]) -> Vec<u8> {
    let mut buf = vec![0u8; 4096];
    let mut off = 0;
    for (name, kind) in children {
        off += DirEntry {
            kind: *kind,
            size: 0,
            allocated: 0,
            modified: Time64::UNIX_EPOCH,
            id: tairix_abi::FileId::NONE,
            nlink: 1,
            name,
            content_gen: 0,
        }
        .encode_into(&mut buf[off..])
        .expect("fits");
    }
    buf.truncate(off);
    buf
}

/// An [`EntryReader`] over an in-memory table of `link path -> (target, kind)`,
/// where a `None` kind is a link whose target cannot be reached.
#[derive(Clone, Default)]
struct FixtureLinks {
    links: BTreeMap<String, (String, Option<FileKind>)>,
}

impl FixtureLinks {
    /// A link at `path` naming `target`, which resolves to `kind` (or to
    /// nothing when `kind` is `None`).
    fn with(mut self, path: &str, target: &str, kind: Option<FileKind>) -> Self {
        self.links
            .insert(path.to_string(), (target.to_string(), kind));
        self
    }
}

impl EntryReader for FixtureLinks {
    fn describe_link(&mut self, path: &str) -> Option<LinkInfo> {
        self.links.get(path).map(|(target, kind)| LinkInfo {
            target: target.clone(),
            kind: *kind,
        })
    }
}

/// A source over an in-memory path → encoded-stream tree, with no links.
fn tree_source(
    dirs: BTreeMap<String, Vec<u8>>,
) -> VfsDirectorySource<impl FnMut(&str) -> Result<Vec<u8>, Errno>, ListingOnly> {
    VfsDirectorySource::new(
        move |path: &str| dirs.get(path).cloned().ok_or(Errno::NotFound),
        ListingOnly,
    )
}

/// A source over an in-memory tree whose links `links` describes.
fn tree_source_with_links(
    dirs: BTreeMap<String, Vec<u8>>,
    links: FixtureLinks,
) -> VfsDirectorySource<impl FnMut(&str) -> Result<Vec<u8>, Errno>, FixtureLinks> {
    VfsDirectorySource::new(
        move |path: &str| dirs.get(path).cloned().ok_or(Errno::NotFound),
        links,
    )
}

/// A message names a place with what hides in each name shown; the path a
/// read opens stays byte-exact.
#[test]
fn a_place_a_message_names_is_spelled_with_what_hides_in_it_shown() {
    let hiding = ["Users".to_string(), "a\u{202e}b".to_string()];
    assert_eq!(crate::vfs::spell_shown_path(&hiding), "/Users/a\u{fffd}b");
    assert_eq!(crate::vfs::spell_shown_path(&[]), "/");
    assert_eq!(absolute_path(&hiding).expect("a path"), "/Users/a\u{202e}b");
}

#[test]
fn absolute_path_spells_root_and_nested_directories() {
    assert_eq!(absolute_path(&[]).expect("root"), "/");
    assert_eq!(
        absolute_path(&["System".to_string(), "Fonts".to_string()]).expect("nested"),
        "/System/Fonts"
    );
}

#[test]
fn absolute_path_refuses_malformed_components() {
    for bad in ["", ".", "..", "a/b", "nul\0byte"] {
        assert_eq!(
            absolute_path(&[bad.to_string()]),
            Err(Errno::OutOfRange),
            "component {bad:?} must be refused before any syscall"
        );
    }
}

#[test]
fn absolute_path_enforces_the_kernel_path_bound() {
    // Each component is a valid single name (well within the per-name bound),
    // so the *whole-path* FS_PATH_MAX bound is what trips: enough 250-byte
    // components that the spelled path runs past FS_PATH_MAX.
    let component = "a".repeat(250);
    let deep: Vec<String> = core::iter::repeat_n(component, FS_PATH_MAX / 250 + 1).collect();
    assert_eq!(
        absolute_path(&deep),
        Err(Errno::LengthOutOfRange),
        "a spelled path over FS_PATH_MAX must never reach the kernel"
    );
}

#[test]
fn absolute_path_refuses_an_over_long_component() {
    // A single component past the per-name bound is refused as a malformed
    // component, before the whole-path length is even considered.
    let huge = "a".repeat(300);
    assert_eq!(absolute_path(&[huge]), Err(Errno::OutOfRange));
}

/// An [`EntryReader`] holding the filetypes a volume records, by name,
/// keeping each question it is asked.
#[derive(Default)]
struct RecordedTypes {
    types: BTreeMap<&'static str, u16>,
    links: FixtureLinks,
    asked: Vec<(String, String, bool)>,
}

impl RecordedTypes {
    fn holding(types: &[(&'static str, u16)]) -> Self {
        Self {
            types: types.iter().copied().collect(),
            ..Self::default()
        }
    }
}

impl EntryReader for RecordedTypes {
    fn describe_link(&mut self, path: &str) -> Option<LinkInfo> {
        self.links.describe_link(path)
    }

    fn recorded_filetype(
        &mut self,
        directory: &str,
        name: &str,
        through_link: bool,
    ) -> Option<Filetype> {
        self.asked
            .push((directory.to_string(), name.to_string(), through_link));
        self.types.get(name).copied().and_then(Filetype::new)
    }
}

/// A listing asks for the filetype a volume records only for a file its name
/// does not type: never for one it does, or for a folder, and through the link
/// for a link to a file.
#[test]
fn a_listing_reads_a_recorded_filetype_only_where_the_name_says_nothing() {
    let stream = encoded_stream(&[
        (b"!Edit", FileKind::Directory),
        (b"ReadMe", FileKind::Regular),
        (b"notes.txt", FileKind::Regular),
        (b"Shortcut", FileKind::Symlink),
        (b"Mystery", FileKind::Regular),
    ]);
    let mut reader =
        RecordedTypes::holding(&[("ReadMe", 0xFFF), ("notes.txt", 0xFFB), ("Shortcut", 0xFF9)]);
    reader.links = FixtureLinks::default().with("/disc/Shortcut", "Icons", Some(FileKind::Regular));
    let entries = entries_from_dir_stream("/disc", &stream, &mut reader).expect("valid stream");
    let typed: Vec<(&str, Option<u16>)> = entries
        .iter()
        .map(|entry| (entry.name(), entry.filetype().map(Filetype::get)))
        .collect();
    assert_eq!(
        typed,
        [
            ("!Edit", None),
            ("ReadMe", Some(0xFFF)),
            ("notes.txt", None),
            ("Shortcut", Some(0xFF9)),
            ("Mystery", None),
        ]
    );
    let asked: Vec<(&str, &str, bool)> = reader
        .asked
        .iter()
        .map(|(dir, name, through)| (dir.as_str(), name.as_str(), *through))
        .collect();
    assert_eq!(
        asked,
        [
            ("/disc", "ReadMe", false),
            ("/disc", "Shortcut", true),
            ("/disc", "Mystery", false)
        ]
    );
    assert_eq!(
        crate::media_for_entry(&entries[1], &["disc".to_string()]),
        MediaType::TextPlain
    );
    assert_eq!(
        crate::media_for_entry(&entries[3], &["disc".to_string()]),
        MediaType::ImageSprite
    );
}

/// A folder's probe types the members of the batch it read by the filetypes
/// their volume records, as a listing would.
#[test]
fn a_probe_types_its_members_by_their_recorded_filetypes() {
    let batch = encoded_stream(&[
        (b"ReadMe", FileKind::Regular),
        (b"Prog", FileKind::Regular),
        (b"Inner", FileKind::Directory),
    ]);
    let mut reader = RecordedTypes::holding(&[("ReadMe", 0xFFF), ("Prog", 0xFFB)]);
    let answers = crate::vfs::probe_batch(
        vec![vec!["disc".to_string(), "App".to_string()]],
        |_: &str, buf: &mut [u8]| {
            buf[..batch.len()].copy_from_slice(&batch);
            Ok(batch.len())
        },
        &mut reader,
    );
    let Some((_, Ok(Probe::Holds(sample)))) = answers.first() else {
        panic!("the folder holds something: {answers:?}");
    };
    let kinds: Vec<IconKind> = sample.cards().map(tairix_icon::DrawnCard::kind).collect();
    assert_eq!(kinds, [IconKind::Text, IconKind::BasicProgram]);
    assert_eq!(
        reader.asked.len(),
        2,
        "a folder in the batch is not asked about"
    );
}

#[test]
fn entries_from_dir_stream_maps_names_and_kinds_in_order() {
    let stream = encoded_stream(&[
        (b"Logs", FileKind::Directory),
        (b"motd.txt", FileKind::Regular),
    ]);
    let entries = entries_from_dir_stream("/", &stream, &mut ListingOnly).expect("valid stream");
    assert_eq!(
        entries,
        vec![Entry::directory("Logs"), Entry::file("motd.txt")]
    );
}

/// A listed entry names the file, and the version of its data, its record
/// named — which a thumbnail checks an open against — and a new version is a
/// changed listing.
#[test]
fn a_listed_entry_names_the_file_and_version_its_record_named() {
    let id = tairix_abi::FileId {
        volume: [3; 16],
        node: 9,
    };
    let mut buf = vec![0u8; 256];
    let len = DirEntry {
        kind: FileKind::Regular,
        size: 5,
        allocated: 0,
        modified: Time64::UNIX_EPOCH,
        id,
        nlink: 1,
        content_gen: 42,
        name: b"cat.png",
    }
    .encode_into(&mut buf)
    .expect("fits");
    let entries =
        entries_from_dir_stream("/", &buf[..len], &mut ListingOnly).expect("valid stream");
    let [entry] = entries.as_slice() else {
        panic!("one entry: {entries:?}");
    };
    assert_eq!(
        entry.stamp(),
        tairix_abi::fs::DocumentStamp {
            size: 5,
            modified: Time64::UNIX_EPOCH,
            id,
            content_gen: 42,
        }
    );
    let rewritten = entry.clone().with_content_gen(43);
    assert!(!entry.same_listing(&rewritten), "a new version is a change");
}

#[test]
fn entries_from_dir_stream_refuses_a_non_utf8_name_whole() {
    let stream = encoded_stream(&[(b"ok", FileKind::Regular), (b"\xff\xfe", FileKind::Regular)]);
    assert_eq!(
        entries_from_dir_stream("/", &stream, &mut ListingOnly),
        Err(Errno::OutOfRange)
    );
}

#[test]
fn entries_from_dir_stream_refuses_a_truncated_stream_whole() {
    let mut stream = encoded_stream(&[(b"ok", FileKind::Regular)]);
    stream.extend_from_slice(&[0u8; 3]);
    assert_eq!(
        entries_from_dir_stream("/", &stream, &mut ListingOnly),
        Err(Errno::BufferTooSmall)
    );
}

#[test]
fn a_browser_navigates_the_vfs_source_end_to_end() {
    let mut dirs = BTreeMap::new();
    dirs.insert(
        "/".to_string(),
        encoded_stream(&[(b"System", FileKind::Directory)]),
    );
    dirs.insert(
        "/System".to_string(),
        encoded_stream(&[
            (b"Fonts", FileKind::Directory),
            (b"motd.txt", FileKind::Regular),
        ]),
    );
    dirs.insert("/System/Fonts".to_string(), encoded_stream(&[]));

    let mut browser = Browser::open_root(tree_source(dirs)).expect("root opens");
    assert_eq!(browser.entries(), &[Entry::directory("System")]);

    browser.open_index(0).expect("descend into /System");
    assert_eq!(browser.path().as_deref(), Some("/System"));
    assert_eq!(
        browser.entries(),
        &[Entry::directory("Fonts"), Entry::file("motd.txt")]
    );

    browser.open_index(0).expect("descend into /System/Fonts");
    assert_eq!(browser.path().as_deref(), Some("/System/Fonts"));
    assert!(browser.entries().is_empty());

    assert!(browser.go_up().expect("climb back"));
    assert_eq!(browser.path().as_deref(), Some("/System"));
}

#[test]
fn entry_index_at_mirrors_the_rendered_rows() {
    use crate::render::{entry_index_at, row_height};
    use tairix_geometry::Point;

    let theme = Theme::dark();
    let browser = Browser::open_root(MockFs::fixture()).expect("root opens");
    let row = row_height(Scale::ONE, &theme);
    // The toolbar and the column header reserved above the first entry row.
    let header = list_top(&theme);
    // A window wide enough for content beside the scrollbar gutter, the chrome
    // plus several entry rows tall. Clicks land in the content column (x=4).
    let vp = |h: u32| Rect::new(0, 0, 200, h);
    let at = |b: &Browser<MockFs>, h: u32, y: u32| {
        entry_index_at(
            b,
            Scale::ONE,
            &theme,
            vp(h),
            BAND,
            Point::new(4, i32::try_from(y).unwrap()),
        )
    };
    let viewport_height = header + row * 4;

    // The chrome and the header resolve to no entry; the first list row is
    // entry 0.
    assert_eq!(at(&browser, viewport_height, 0), None);
    assert_eq!(at(&browser, viewport_height, header - 1), None);
    assert_eq!(at(&browser, viewport_height, header), Some(0));
    assert_eq!(
        at(&browser, viewport_height, header + row + row / 2),
        Some(1)
    );
    // A row past the listing's end and a coordinate outside the viewport
    // resolve to nothing rather than a clamped guess.
    let last = u32::try_from(browser.entries().len()).expect("a tiny fixture listing");
    assert_eq!(
        at(&browser, header + row * (last + 1), header + row * last),
        None
    );
    assert_eq!(at(&browser, viewport_height, viewport_height), None);
    // A degenerate viewport (chrome only) has no clickable rows.
    assert_eq!(at(&browser, header, header), None);
    // A click in the reserved scrollbar gutter resolves to no row.
    assert_eq!(
        entry_index_at(
            &browser,
            Scale::ONE,
            &theme,
            vp(viewport_height),
            BAND,
            Point::new(199, i32::try_from(header).unwrap())
        ),
        None
    );
}

#[test]
fn entry_index_at_accounts_for_the_scroll_anchor() {
    use crate::render::{entry_index_at, reveal_selection, row_height};
    use tairix_geometry::Point;

    let theme = Theme::dark();
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root opens");
    let row = row_height(Scale::ONE, &theme);
    let header = list_top(&theme);
    // Two visible entry rows below the chrome; select the last entry and reveal
    // it so the list scrolls to keep it on the bottom row — as the app does.
    let viewport_height = header + row * 2;
    let vp = Rect::new(0, 0, 200, viewport_height);
    let last = browser.entries().len() - 1;
    browser.select(last).expect("selectable");
    reveal_selection(&mut browser, Scale::ONE, &theme, vp, BAND);
    // The bottom visible row is the selected (last) entry; the row above
    // it is its predecessor — exactly what `render` draws.
    assert_eq!(
        entry_index_at(
            &browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            Point::new(4, i32::try_from(header + row).unwrap())
        ),
        Some(last)
    );
    assert_eq!(
        entry_index_at(
            &browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            Point::new(4, i32::try_from(header).unwrap())
        ),
        Some(last - 1)
    );
}

#[test]
fn a_missing_directory_surfaces_the_fetch_refusal() {
    let mut source = tree_source(BTreeMap::new());
    assert_eq!(
        source.list(&["System".to_string()]),
        Err(Errno::NotFound),
        "the engine adds no authority and fabricates no listing"
    );
}

// --- FM1: richer entries, bundle recognition, and the shared sort --------

use crate::entry::EntryKind;
use crate::sort::{sort_entries, SortDirection, SortKey, SortMode};

/// Encode `(name, kind, size, modified)` children as one packed `DirEntry`
/// stream — the metadata-carrying sibling of [`encoded_stream`].
fn encoded_stream_meta(children: &[(&[u8], FileKind, u64, Time64)]) -> Vec<u8> {
    let mut buf = vec![0u8; 4096];
    let mut off = 0;
    for (name, kind, size, modified) in children {
        off += DirEntry {
            kind: *kind,
            size: *size,
            allocated: 0,
            modified: *modified,
            id: tairix_abi::FileId::NONE,
            nlink: 1,
            name,
            content_gen: 0,
        }
        .encode_into(&mut buf[off..])
        .expect("fits");
    }
    buf.truncate(off);
    buf
}

#[test]
fn entries_carry_size_and_modified_from_the_stream() {
    let modified = Time64::new(1_700_000_000, 500).expect("canonical");
    let stream = encoded_stream_meta(&[
        (b"data.bin", FileKind::Regular, 4096, modified),
        (b"Docs", FileKind::Directory, 0, Time64::from_secs(-100)),
    ]);
    let entries = entries_from_dir_stream("/", &stream, &mut ListingOnly).expect("valid");
    // The stream order is preserved here (the browser applies the sort).
    assert_eq!(entries[0].name(), "data.bin");
    assert_eq!(entries[0].size(), 4096);
    assert_eq!(entries[0].modified(), modified);
    assert_eq!(entries[0].kind(), EntryKind::File);
    assert_eq!(entries[1].name(), "Docs");
    assert_eq!(entries[1].size(), 0);
    assert_eq!(entries[1].modified(), Time64::from_secs(-100));
    assert_eq!(entries[1].kind(), EntryKind::Directory);
}

#[test]
fn a_bad_record_still_refuses_the_whole_listing() {
    // A directory record whose kind byte is corrupt fails the whole stream:
    // the metadata path never shows a partial listing (fail closed).
    let mut stream = encoded_stream_meta(&[(b"ok", FileKind::Regular, 1, Time64::UNIX_EPOCH)]);
    let mut bad = encoded_stream_meta(&[(b"x", FileKind::Regular, 0, Time64::UNIX_EPOCH)]);
    bad[0] = 9;
    stream.extend_from_slice(&bad);
    assert_eq!(
        entries_from_dir_stream("/", &stream, &mut ListingOnly),
        Err(Errno::OutOfRange)
    );
}

#[test]
fn a_dot_app_directory_is_a_bundle_not_a_folder_to_descend() {
    let stream = encoded_stream(&[
        (b"Editor.app", FileKind::Directory),
        (b"plain", FileKind::Directory),
        // A regular file that merely ends in .app is a file, not a bundle:
        // only a *directory* named <Name>.app is a bundle.
        (b"report.app", FileKind::Regular),
    ]);
    let entries = entries_from_dir_stream("/", &stream, &mut ListingOnly).expect("valid");
    assert_eq!(entries[0].kind(), EntryKind::Bundle);
    assert!(entries[0].is_bundle());
    assert!(!entries[0].is_directory(), "a bundle is not descended into");
    assert_eq!(entries[1].kind(), EntryKind::Directory);
    assert!(entries[1].is_directory());
    assert_eq!(entries[2].kind(), EntryKind::File);
}

#[test]
fn a_browser_refuses_to_descend_into_a_bundle() {
    let mut dirs = BTreeMap::new();
    dirs.insert(
        "/".to_string(),
        encoded_stream(&[(b"Editor.app", FileKind::Directory)]),
    );
    let mut browser = Browser::open_root(tree_source(dirs)).expect("root opens");
    // The bundle is modelled as a sealed unit: the browser opens nothing
    // itself (launching is the app layer's job), so descending is refused.
    assert_eq!(browser.open_index(0), Err(BrowseError::NotADirectory));
    assert!(!browser.can_go_up());
}

/// A short listing spanning both groups and mixed case, in a deliberately
/// unsorted source order.
fn mixed_listing() -> Vec<Entry> {
    vec![
        Entry::new("banana.txt", EntryKind::File, 30, Time64::from_secs(300)),
        Entry::directory("Zebra"),
        Entry::new("Apple.txt", EntryKind::File, 10, Time64::from_secs(100)),
        Entry::directory("apricot"),
        Entry::new("Editor.app", EntryKind::Bundle, 0, Time64::from_secs(200)),
        Entry::new("cherry.txt", EntryKind::File, 20, Time64::from_secs(400)),
    ]
}

#[test]
fn default_sort_is_directories_first_then_case_insensitive_name() {
    let mut entries = mixed_listing();
    sort_entries(&mut entries, SortMode::default_order().into());
    let ordered: Vec<&str> = entries.iter().map(Entry::name).collect();
    // Directories first (apricot < Zebra, case-folded); then files and the
    // bundle together, case-insensitively by name.
    assert_eq!(
        ordered,
        [
            "apricot",
            "Zebra",
            "Apple.txt",
            "banana.txt",
            "cherry.txt",
            "Editor.app",
        ]
    );
}

#[test]
fn sort_by_size_descending_keeps_directories_first() {
    let mut entries = mixed_listing();
    sort_entries(
        &mut entries,
        SortMode {
            key: SortKey::Size,
            direction: SortDirection::Descending,
            ..SortMode::default_order()
        }
        .into(),
    );
    let ordered: Vec<&str> = entries.iter().map(Entry::name).collect();
    // Directories still lead (grouping is fixed); among the rest, largest
    // size first, with the two zero-size entries settled by the name tiebreak.
    assert_eq!(
        ordered,
        [
            "apricot",
            "Zebra",
            "banana.txt",
            "cherry.txt",
            "Apple.txt",
            "Editor.app",
        ]
    );
}

#[test]
fn sort_by_modified_orders_within_the_file_group() {
    let mut entries = mixed_listing();
    sort_entries(
        &mut entries,
        SortMode {
            key: SortKey::Modified,
            direction: SortDirection::Ascending,
            ..SortMode::default_order()
        }
        .into(),
    );
    let files: Vec<&str> = entries
        .iter()
        .filter(|e| !e.is_directory())
        .map(Entry::name)
        .collect();
    // Earliest modified first: Apple(100) < Editor(200) < banana(300) < cherry(400).
    assert_eq!(
        files,
        ["Apple.txt", "Editor.app", "banana.txt", "cherry.txt"]
    );
}

#[test]
fn sort_by_kind_clusters_a_typed_name_by_its_extension() {
    let mut entries = vec![
        Entry::new("b.zip", EntryKind::File, 0, Time64::from_secs(0)),
        Entry::new("c.txt", EntryKind::File, 0, Time64::from_secs(0)),
        Entry::new("a.zip,a91", EntryKind::File, 0, Time64::from_secs(0)),
    ];
    sort_entries(
        &mut entries,
        SortMode {
            key: SortKey::Kind,
            direction: SortDirection::Ascending,
            ..SortMode::default_order()
        }
        .into(),
    );
    let ordered: Vec<&str> = entries.iter().map(Entry::name).collect();
    assert_eq!(ordered, ["c.txt", "a.zip,a91", "b.zip"]);
}

#[test]
fn sort_by_kind_clusters_bundles_ahead_of_files_within_the_non_directory_group() {
    let mut entries = mixed_listing();
    sort_entries(
        &mut entries,
        SortMode {
            key: SortKey::Kind,
            direction: SortDirection::Ascending,
            ..SortMode::default_order()
        }
        .into(),
    );
    let ordered: Vec<&str> = entries.iter().map(Entry::name).collect();
    // Directories still lead (grouping is fixed, and both are unaffected by
    // kind); among the rest, the bundle sorts ahead of the plain files (all
    // sharing one extension, so the name tiebreak settles them) — a genuinely
    // different order from name or size, which both put the bundle last.
    assert_eq!(
        ordered,
        [
            "apricot",
            "Zebra",
            "Editor.app",
            "Apple.txt",
            "banana.txt",
            "cherry.txt",
        ]
    );
}

#[test]
fn sort_of_an_empty_listing_is_a_no_op() {
    let mut entries: Vec<Entry> = Vec::new();
    sort_entries(&mut entries, SortMode::default_order().into());
    assert!(entries.is_empty());
}

#[test]
fn set_sort_mode_keeps_the_selection_on_the_same_entry() {
    // A source whose entries only sort differently under each mode.
    let mut dirs = BTreeMap::new();
    dirs.insert(
        "/".to_string(),
        encoded_stream_meta(&[
            (b"a.txt", FileKind::Regular, 300, Time64::UNIX_EPOCH),
            (b"b.txt", FileKind::Regular, 100, Time64::UNIX_EPOCH),
            (b"c.txt", FileKind::Regular, 200, Time64::UNIX_EPOCH),
        ]),
    );
    let mut browser = Browser::open_root(tree_source(dirs)).expect("root");
    // Default (name asc): [a, b, c]; select "b".
    assert_eq!(browser.select(1), Ok(()));
    assert_eq!(focused(&browser).map(Entry::name), Some("b.txt"));

    browser.set_sort_mode(SortMode {
        key: SortKey::Size,
        direction: SortDirection::Ascending,
        ..SortMode::default_order()
    });
    // Now [b(100), c(200), a(300)]; the selection followed "b" to index 0.
    let names: Vec<&str> = browser.entries().iter().map(Entry::name).collect();
    assert_eq!(names, ["b.txt", "c.txt", "a.txt"]);
    assert_eq!(focused(&browser).map(Entry::name), Some("b.txt"));
    assert_eq!(browser.focus_index(), Some(0));
    assert_eq!(browser.sort_mode().key, SortKey::Size);
}

#[test]
fn set_sort_mode_is_a_no_op_when_the_mode_is_unchanged() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.select(2).expect("select");
    let before: Vec<String> = browser
        .entries()
        .iter()
        .map(|e| e.name().to_string())
        .collect();
    browser.set_sort_mode(SortMode::default_order());
    let after: Vec<String> = browser
        .entries()
        .iter()
        .map(|e| e.name().to_string())
        .collect();
    assert_eq!(before, after);
    assert_eq!(browser.focus_index(), Some(2));
}

// --- FM2b: the view toggle, the icon grid, and the drawn scrollbar -------

use crate::layout::ViewMode;

/// A browser over a root of `n` regular files (`f0`, `f1`, …), enough to
/// scroll a modest window.
fn many_files(n: usize) -> Browser<MockFs> {
    let mut dirs = BTreeMap::new();
    dirs.insert(
        "/".to_string(),
        (0..n)
            .map(|i| Entry::file(alloc::format!("f{i:03}")))
            .collect(),
    );
    let fs = MockFs {
        dirs,
        denied: BTreeSet::new(),
        deny_after_first: BTreeSet::new(),
        reads: BTreeMap::new(),
        root_after_refresh: None,
    };
    Browser::open_root(fs).expect("root opens")
}

#[test]
fn the_view_mode_defaults_to_list_and_toggles_preserving_selection() {
    let mut browser = many_files(20);
    assert_eq!(browser.view_mode(), ViewMode::List);
    browser.select(7).expect("selectable");
    let names_before: Vec<String> = browser
        .entries()
        .iter()
        .map(|e| e.name().to_string())
        .collect();

    browser.set_view_mode(ViewMode::LargeIcons);
    assert_eq!(browser.view_mode(), ViewMode::LargeIcons);
    // The selection stays on the same entry and the listing is untouched.
    assert_eq!(browser.focus_index(), Some(7));
    let names_after: Vec<String> = browser
        .entries()
        .iter()
        .map(|e| e.name().to_string())
        .collect();
    assert_eq!(names_before, names_after);
    // Switching unit resets the scroll to the top.
    assert_eq!(browser.scroll_offset(), 0);
    // Toggling back is symmetric.
    browser.set_view_mode(ViewMode::List);
    assert_eq!(browser.view_mode(), ViewMode::List);
    assert_eq!(browser.focus_index(), Some(7));
}

/// One wheel detent, in the seat's scroll units.
const DETENT: i32 = tairix_abi::driver::input::SCROLL_UNITS_PER_DETENT;

/// Turn the wheel over `browser`'s listing by `(0, dy)` scroll units at
/// [`Scale::ONE`], answering whether it moved and what it reported.
fn turn(
    browser: &mut Browser<MockFs>,
    theme: &Theme,
    vp: Rect,
    dy: i32,
) -> (bool, tairix_geometry::Region) {
    let mut damage = tairix_controls::damage::sink();
    let moved =
        crate::render::scroll_wheel(browser, Scale::ONE, theme, vp, BAND, (0, dy), &mut damage);
    (moved, damage)
}

/// How far below the window's top a list's first row begins.
fn list_top(theme: &Theme) -> u32 {
    crate::render::listing_top(ViewMode::List, Scale::ONE, theme, BAND)
}

/// A window the chrome plus `rows` list rows tall.
fn rows_tall(theme: &Theme, rows: u32) -> Rect {
    let row = crate::render::row_height(Scale::ONE, theme);
    Rect::new(0, 0, 200, list_top(theme) + row * rows)
}

#[test]
fn a_wheel_detent_moves_the_listing_the_wheel_step_and_clamps_at_the_ends() {
    use crate::render::row_height;
    use tairix_controls::scroll::WHEEL_STEP;

    let theme = Theme::dark();
    let mut browser = many_files(20);
    let row = row_height(Scale::ONE, &theme);
    let vp = rows_tall(&theme, 4);

    assert!(
        !turn(&mut browser, &theme, vp, -DETENT).0,
        "already at the top"
    );
    assert_eq!(browser.scroll_offset(), 0);
    assert!(turn(&mut browser, &theme, vp, DETENT).0);
    assert_eq!(
        browser.scroll_offset(),
        u64::from(Scale::ONE.scale_length(WHEEL_STEP)),
        "a detent is a fixed distance, not a count of rows"
    );
    // Twenty rows through four: the view can rest sixteen rows down at most.
    assert!(turn(&mut browser, &theme, vp, DETENT * 1000).0);
    assert_eq!(browser.scroll_offset(), u64::from(row * 16));
    assert!(!turn(&mut browser, &theme, vp, DETENT).0);
    assert_eq!(browser.scroll_offset(), u64::from(row * 16));
}

/// The listing's bar keeps what a turn leaves short of a pixel, so turns too
/// small to move it on their own add up across calls instead of being lost.
#[test]
fn a_wheel_turn_short_of_a_pixel_carries_into_the_next() {
    use tairix_controls::scroll::WHEEL_STEP;

    let theme = Theme::dark();
    let mut browser = many_files(20);
    let vp = rows_tall(&theme, 4);
    let per_pixel = DETENT.unsigned_abs().div_ceil(WHEEL_STEP);
    for _ in 1..per_pixel {
        assert!(
            !turn(&mut browser, &theme, vp, 1).0,
            "a unit is under a pixel"
        );
    }
    assert_eq!(browser.scroll_offset(), 0);
    assert!(
        turn(&mut browser, &theme, vp, 1).0,
        "the carried units add up"
    );
    assert_eq!(browser.scroll_offset(), 1);
}

/// A wheel scroll repaints what it moved: the bar's thumb and every item in
/// the list area — and nothing of the chrome above them.
#[test]
fn a_wheel_scroll_reports_the_bar_and_the_items_it_slid() {
    use crate::render::{chrome_height, entry_rect, scrollbar_bounds, visible_range};

    let theme = Theme::dark();
    let mut browser = many_files(20);
    let vp = rows_tall(&theme, 4);
    let (moved, damage) = turn(&mut browser, &theme, vp, DETENT);
    assert!(moved);
    let covered = damage.bounds();
    let bar = scrollbar_bounds(Scale::ONE, &theme, vp, BAND).expect("a gutter");
    assert_eq!(covered.intersection(&bar), bar, "the thumb moved");
    for index in visible_range(&browser, Scale::ONE, &theme, vp, BAND) {
        let item = entry_rect(&browser, Scale::ONE, &theme, vp, BAND, index).expect("shown");
        assert_eq!(covered.intersection(&item), item, "row {index} moved");
    }
    let header = chrome_height(Scale::ONE, &theme, BAND);
    assert_eq!(
        covered.top(),
        i32::try_from(header).unwrap(),
        "the toolbar band did not move"
    );
    let (_, idle) = turn(&mut browser, &theme, vp, 0);
    assert!(
        idle.is_empty(),
        "a turn that moves nothing repaints nothing"
    );
}

#[test]
fn the_drawn_scrollbar_reflects_the_scroll_offset() {
    use crate::render::{row_height, scroll_model};
    use tairix_controls::{ScrollBar, ScrollOrientation};

    let theme = Theme::dark();
    let mut browser = many_files(40);
    let row = row_height(Scale::ONE, &theme);
    let vp = Rect::new(0, 0, 200, row * 6);
    // Twenty times more content than the viewport shows: the bar is a real,
    // draggable thumb, not a full-track placeholder.
    let model = scroll_model(&browser, Scale::ONE, &theme, vp, BAND);
    assert!(model.range().is_scrollable());

    let bar_bounds = Rect::new(184, i32::try_from(row).unwrap(), 16, row * 5);
    let bar = ScrollBar::new(ScrollOrientation::Vertical, model);
    let geometry = bar
        .geometry(bar_bounds, Scale::ONE, &theme)
        .expect("a live bar");
    assert!(geometry.draggable());
    let top_thumb = geometry.thumb().start;

    // Scroll to the end; the drawn thumb moves to the bottom of its travel.
    turn(&mut browser, &theme, vp, DETENT * 1000);
    let bar = ScrollBar::new(
        ScrollOrientation::Vertical,
        scroll_model(&browser, Scale::ONE, &theme, vp, BAND),
    );
    let end_geometry = bar
        .geometry(bar_bounds, Scale::ONE, &theme)
        .expect("a live bar");
    assert!(end_geometry.thumb().start > top_thumb);
    assert_eq!(end_geometry.thumb().start, end_geometry.travel());
}

/// The pixels of `rows` of `surface`, `width` columns from its left edge — the
/// part of a frame one scroll offset shifts against another.
fn item_rows(
    surface: &Surface,
    width: u32,
    rows: core::ops::Range<u32>,
) -> Vec<Vec<Option<tairix_raster::Pixel>>> {
    rows.map(|y| (0..width).map(|x| surface.get(x, y)).collect())
        .collect()
}

/// A listing resting part-way through a row draws the row its top edge
/// crosses whole and cut there, and the one its foot crosses the same way:
/// every row of the item area is the unscrolled frame's row half a row
/// further down, so no row was squeezed into what shows and none was skipped.
#[test]
fn a_list_scrolled_part_way_draws_the_rows_its_edges_cut_whole() {
    use crate::render::{entry_index_at, item_area, row_height};
    use tairix_geometry::Point;

    let theme = Theme::dark();
    let row = row_height(Scale::ONE, &theme);
    let header = list_top(&theme);
    let mut browser = many_files(20);
    browser.select(0).expect("the first entry");
    let vp = rows_tall(&theme, 4);
    let half = row / 2;
    // The reference is taller by a row, so the row the scrolled frame's foot
    // cuts is laid out whole in it.
    let tall = Rect::new(0, 0, vp.width, vp.height + row);
    let chrome = crate::ManagerChrome::none();
    let reference = paint(&browser, Scale::ONE, &theme, tall, &chrome, &mut NoArtwork);
    browser.set_scroll_offset(u64::from(half));
    let scrolled = paint(&browser, Scale::ONE, &theme, vp, &chrome, &mut NoArtwork);

    let width = item_area(Scale::ONE, &theme, vp).width;
    assert_eq!(
        item_rows(&scrolled, width, header..vp.height),
        item_rows(&reference, width, header + half..vp.height + half),
        "every item row is the unscrolled one shifted up by the scroll"
    );
    // The bar beside the column header moves with the scroll; nothing else
    // above the rows may.
    let band = crate::render::chrome_height(Scale::ONE, &theme, BAND);
    assert_eq!(
        item_rows(&scrolled, vp.width, 0..band),
        item_rows(&reference, vp.width, 0..band),
        "nothing was drawn over the toolbar"
    );
    assert_eq!(
        item_rows(&scrolled, width, band..header),
        item_rows(&reference, width, band..header),
        "nor over the column header"
    );
    let at = |y: u32| {
        entry_index_at(
            &browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            Point::new(4, i32::try_from(y).unwrap()),
        )
    };
    assert_eq!(
        at(header),
        Some(0),
        "the sliver of the first row is its own"
    );
    assert_eq!(at(header + half), Some(1));
    assert_eq!(
        at(vp.height - 1),
        Some(4),
        "the row the foot cuts is hit where it shows"
    );
}

/// The same for the grid: a view resting part-way through a line of tiles
/// draws the tiles either edge crosses whole and cut, and a press on the part
/// of a tile that shows finds it.
#[test]
fn a_grid_scrolled_part_way_draws_the_tiles_its_edges_cut_whole() {
    use crate::render::{chrome_height, entry_index_at, entry_rect, item_area, Tiles};
    use tairix_geometry::Point;

    let theme = Theme::dark();
    let header = chrome_height(Scale::ONE, &theme, BAND);
    let metrics = Tiles::Large.metrics(Scale::ONE, &theme);
    let pitch = metrics.cell_height + metrics.gap;
    let mut browser = many_files(40);
    browser.set_view_mode(ViewMode::LargeIcons);
    browser.select(0).expect("the first entry");
    // Two lines and a quarter of a tile: resting half a tile down, the foot
    // cuts the third line through its tiles, not through the gap after them.
    let vp = Rect::new(0, 0, 400, header + pitch * 2 + metrics.cell_height / 4);
    let tall = Rect::new(0, 0, vp.width, vp.height + pitch);
    let chrome = crate::ManagerChrome::none();
    let reference = paint(&browser, Scale::ONE, &theme, tall, &chrome, &mut NoArtwork);
    let offset = metrics.cell_height / 2;
    browser.set_scroll_offset(u64::from(offset));
    let scrolled = paint(&browser, Scale::ONE, &theme, vp, &chrome, &mut NoArtwork);

    let width = item_area(Scale::ONE, &theme, vp).width;
    assert_eq!(
        item_rows(&scrolled, width, header..vp.height),
        item_rows(&reference, width, header + offset..vp.height + offset),
        "every tile row is the unscrolled one shifted up by the scroll"
    );
    let first = entry_rect(&browser, Scale::ONE, &theme, vp, BAND, 0).expect("cut, not gone");
    assert_eq!(first.top(), i32::try_from(header).unwrap());
    assert_eq!(first.height, metrics.cell_height - offset);
    // The cut tile is hit on its name, which shows; the ground beside it is
    // not the tile.
    let across = i32::try_from(metrics.cell_width / 2).unwrap();
    let name = Tiles::Large
        .layout()
        .label_rect(
            Rect::new(0, 0, metrics.cell_width, metrics.cell_height),
            Scale::ONE,
            &theme,
        )
        .expect("a name band");
    let on_name = Point::new(
        first.left() + across,
        first.top() + name.top() + 2 - i32::try_from(offset).unwrap(),
    );
    assert_eq!(
        entry_index_at(&browser, Scale::ONE, &theme, vp, BAND, on_name),
        Some(0)
    );
    assert_eq!(
        entry_index_at(
            &browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            Point::new(first.left() + 1, first.top())
        ),
        None
    );
    // The third line of tiles shows only its head at the foot, and is hit
    // there all the same.
    let per_line = crate::render::visible_range(&browser, Scale::ONE, &theme, vp, BAND).len() / 3;
    let foot = entry_rect(&browser, Scale::ONE, &theme, vp, BAND, per_line * 2)
        .expect("the third line shows its head");
    assert_eq!(foot.bottom(), i32::try_from(vp.height).unwrap());
    assert!(foot.height < metrics.cell_height);
    assert_eq!(
        entry_index_at(
            &browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            Point::new(foot.left() + across, foot.bottom() - 1)
        ),
        Some(per_line * 2)
    );
}

/// A row past the whole rows a window holds is still a row: shown to the
/// foot, and hit where it shows.
#[test]
fn a_row_past_the_whole_rows_that_fit_is_hit_where_it_shows() {
    use crate::render::{entry_index_at, entry_rect, row_height};
    use tairix_geometry::Point;

    let theme = Theme::dark();
    let row = row_height(Scale::ONE, &theme);
    let header = list_top(&theme);
    let browser = many_files(20);
    let vp = Rect::new(0, 0, 200, header + row * 3 + row / 3);
    let partial = entry_rect(&browser, Scale::ONE, &theme, vp, BAND, 3).expect("shown");
    assert_eq!(partial.height, row / 3);
    assert_eq!(
        entry_index_at(
            &browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            Point::new(4, i32::try_from(header + row * 3).unwrap())
        ),
        Some(3)
    );
    assert_eq!(entry_rect(&browser, Scale::ONE, &theme, vp, BAND, 4), None);
}

/// Revealing a selection scrolls the least number of *pixels* that shows it
/// whole: a row below the fold rests its foot on the list's, one above rests
/// its head on the list's, and one already whole leaves the view alone.
#[test]
fn revealing_the_selection_scrolls_the_least_pixels_that_show_it_whole() {
    use crate::render::{entry_rect, reveal_selection, row_height};

    let theme = Theme::dark();
    let row = row_height(Scale::ONE, &theme);
    let header = list_top(&theme);
    let mut browser = many_files(20);
    let seen = row * 2 + row / 2;
    let vp = Rect::new(0, 0, 200, header + seen);
    browser.select(5).expect("selectable");
    reveal_selection(&mut browser, Scale::ONE, &theme, vp, BAND);
    assert_eq!(browser.scroll_offset(), u64::from(row * 6 - seen));
    let shown = entry_rect(&browser, Scale::ONE, &theme, vp, BAND, 5).expect("revealed");
    assert_eq!(shown.height, row, "whole, not cut");
    assert_eq!(shown.bottom(), i32::try_from(vp.height).unwrap());

    browser.select(4).expect("selectable");
    reveal_selection(&mut browser, Scale::ONE, &theme, vp, BAND);
    assert_eq!(
        browser.scroll_offset(),
        u64::from(row * 6 - seen),
        "already whole"
    );

    browser.select(2).expect("selectable");
    reveal_selection(&mut browser, Scale::ONE, &theme, vp, BAND);
    assert_eq!(browser.scroll_offset(), u64::from(row * 2));
}

#[test]
fn scrollbar_bounds_matches_the_reserved_gutter() {
    use crate::render::scrollbar_bounds;

    let theme = Theme::dark();
    let vp = Rect::new(0, 0, 200, 200);
    let header = crate::render::chrome_height(Scale::ONE, &theme, BAND);
    let bounds = scrollbar_bounds(Scale::ONE, &theme, vp, BAND).expect("a gutter exists");
    // The bar sits in the reserved right-edge gutter (its right edge is the
    // window's right edge), below the chrome header, and is a real strip wide.
    assert_eq!(bounds.right(), i32::try_from(vp.width).unwrap());
    assert_eq!(bounds.top(), i32::try_from(header).unwrap());
    assert!(bounds.width > 0);
    assert!(bounds.left() > 0 && bounds.left() < i32::try_from(vp.width).unwrap());
    // A window too short for any item area has no gutter.
    assert!(scrollbar_bounds(Scale::ONE, &theme, Rect::new(0, 0, 200, header), BAND).is_none());
}

#[test]
fn scrollbar_click_on_the_increment_button_scrolls_down() {
    use crate::render::{row_height, scroll_pointer, scrollbar_bounds};
    use tairix_controls::damage::sink;
    use tairix_geometry::Point;
    use tairix_input::{InputEvent, PointerButton};

    let theme = Theme::dark();
    let mut browser = many_files(40);
    let row = row_height(Scale::ONE, &theme);
    let vp = Rect::new(
        0,
        0,
        200,
        crate::render::chrome_height(Scale::ONE, &theme, BAND) + row * 6,
    );
    let bounds = scrollbar_bounds(Scale::ONE, &theme, vp, BAND).expect("a gutter exists");
    let cx = bounds.left() + i32::try_from(bounds.width).unwrap() / 2;

    // A press on the increment (down) button at the bottom of the bar steps
    // the offset one line — the arrow button now scrolls the listing.
    let down = Point::new(cx, bounds.bottom() - 1);
    let press = InputEvent::PointerPressed {
        button: PointerButton::Primary,
    };
    assert_eq!(
        scroll_pointer(
            &mut browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            down,
            &press,
            &mut sink()
        ),
        Some(true)
    );
    assert_eq!(browser.scroll_offset(), u64::from(row), "one row a line");

    // A press away from the gutter is not the scrollbar's: it falls through to
    // the content (the helper reports it did not consume it).
    let off = Point::new(10, bounds.top() + 4);
    assert_eq!(
        scroll_pointer(
            &mut browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            off,
            &press,
            &mut sink()
        ),
        None
    );
}

#[test]
fn scrollbar_thumb_drag_scrolls_and_release_ends_the_capture() {
    use crate::render::{row_height, scroll_model, scroll_pointer, scrollbar_bounds};
    use tairix_controls::damage::sink;
    use tairix_controls::{ScrollBar, ScrollOrientation, ScrollPart};
    use tairix_geometry::Point;
    use tairix_input::{InputEvent, PointerButton};

    let theme = Theme::dark();
    let mut browser = many_files(60);
    let row = row_height(Scale::ONE, &theme);
    let vp = Rect::new(
        0,
        0,
        200,
        crate::render::chrome_height(Scale::ONE, &theme, BAND) + row * 6,
    );
    let bounds = scrollbar_bounds(Scale::ONE, &theme, vp, BAND).expect("a gutter exists");
    let cx = bounds.left() + i32::try_from(bounds.width).unwrap() / 2;

    // Find a point on the thumb using the same layout the router uses.
    let probe = ScrollBar::new(
        ScrollOrientation::Vertical,
        scroll_model(&browser, Scale::ONE, &theme, vp, BAND),
    );
    let thumb_y = (bounds.top()..bounds.bottom())
        .find(|&y| {
            probe.part_at(bounds, Point::new(cx, y), Scale::ONE, &theme) == ScrollPart::Thumb
        })
        .expect("the bar has a draggable thumb");

    // Press the thumb: the drag is captured but nothing has moved yet.
    let press = InputEvent::PointerPressed {
        button: PointerButton::Primary,
    };
    assert_eq!(
        scroll_pointer(
            &mut browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            Point::new(cx, thumb_y),
            &press,
            &mut sink()
        ),
        Some(true)
    );
    assert_eq!(browser.scroll_offset(), 0);

    // Dragging the thumb toward the bottom scrolls the listing down.
    let to = Point::new(cx, bounds.bottom() - 2);
    let moved = InputEvent::PointerMoved { to };
    assert_eq!(
        scroll_pointer(
            &mut browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            to,
            &moved,
            &mut sink()
        ),
        Some(true)
    );
    assert!(browser.scroll_offset() > 0);

    // Releasing ends the capture; a later move off the bar is no longer the
    // scrollbar's (it reports it consumed nothing).
    let release = InputEvent::PointerReleased {
        button: PointerButton::Primary,
    };
    assert_eq!(
        scroll_pointer(
            &mut browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            to,
            &release,
            &mut sink()
        ),
        Some(true)
    );
    let off = InputEvent::PointerMoved {
        to: Point::new(10, bounds.top() + 3),
    };
    assert_eq!(
        scroll_pointer(
            &mut browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            Point::new(10, bounds.top() + 3),
            &off,
            &mut sink()
        ),
        None
    );
}

#[test]
fn the_grid_view_renders_and_hit_tests_the_first_tile() {
    use crate::render::{entry_index_at, entry_rect};
    use tairix_geometry::Point;

    let theme = Theme::dark();
    let mut browser = many_files(20);
    browser.set_view_mode(ViewMode::LargeIcons);
    browser.select(0).expect("the first entry");
    // A window wide and tall enough for several tiles.
    let vp = Rect::new(0, 0, 400, 400);
    let surface = paint(
        &browser,
        Scale::ONE,
        &theme,
        vp,
        &crate::ManagerChrome::none(),
        &mut NoArtwork,
    );
    assert_eq!(surface.width(), 400);

    // The row shares its leftover width out between its tiles, so the first
    // tile is asked where it is rather than assumed to hug the window's edge.
    let first =
        entry_rect(&browser, Scale::ONE, &theme, vp, BAND, 0).expect("the first tile is on screen");
    assert!(
        first.left() > 0,
        "the shared-out width reaches the row's leading end: {first:?}"
    );
    // A click on that tile's picture resolves to entry 0, and one on the
    // ground in its cell's corner to none.
    let core = crate::render::tile_core(crate::render::Tiles::Large, Scale::ONE, &theme).center();
    assert_eq!(
        entry_index_at(
            &browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            Point::new(first.left() + core.x, first.top() + core.y)
        ),
        Some(0)
    );
    assert_eq!(
        entry_index_at(
            &browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            Point::new(first.left() + 1, first.top() + 1)
        ),
        None
    );
    // The margin before it belongs to no entry.
    assert_eq!(
        entry_index_at(
            &browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            Point::new(0, first.top() + 1)
        ),
        None
    );
    // A click on the header resolves to nothing.
    assert_eq!(
        entry_index_at(&browser, Scale::ONE, &theme, vp, BAND, Point::new(4, 0)),
        None
    );
}

/// An artwork lookup that answers every request with one solid-colour square
/// and records what it was asked for, so a render can be proven to have gone
/// through the seam rather than straight to the built-in glyph.
struct RecordingArtwork {
    art: Surface,
    asked: Vec<(IconKind, u32)>,
}

impl RecordingArtwork {
    fn new(side: u32, color: Color) -> Self {
        let mut art = Surface::new(side, side).expect("artwork surface");
        art.fill(color);
        Self {
            art,
            asked: Vec::new(),
        }
    }
}

impl IconArtwork for RecordingArtwork {
    fn artwork(&mut self, request: IconRequest<'_>, side: u32) -> Option<IconPicture<'_>> {
        self.asked.push((request.icon_kind(), side));
        Some(IconPicture::coloured(&self.art))
    }
}

/// Whether `surface` shows `color` anywhere.
fn shows(surface: &Surface, color: Color) -> bool {
    let wanted = color.premultiply();
    (0..surface.height()).any(|y| (0..surface.width()).any(|x| surface.get(x, y) == Some(wanted)))
}

/// A frame painted a damaged part at a time draws the rail, the toolbar and
/// the scrollbar only for the parts that reach them, so a part inside the
/// listing asks the artwork for none of their icons.
#[test]
fn a_part_inside_the_listing_draws_none_of_the_chrome() {
    use crate::chrome::{ManagerToolModel, MANAGER_TOOLS};

    let theme = Theme::dark();
    let window = Rect::new(0, 0, 400, 300);
    let places = Places::new(&home(), &[]);
    let mut browser = many_files(20);
    browser.set_view_mode(ViewMode::LargeIcons);
    let chrome = crate::ManagerChrome {
        tools: MANAGER_TOOLS,
        tool_model: ManagerToolModel::new(true),
        sidebar: Some(&places),
        toolbar: BAND,
        renaming: None,
    };
    let colour = Color::rgb(255, 0, 255);
    let mut whole = RecordingArtwork::new(24, colour);
    paint(&browser, Scale::ONE, &theme, window, &chrome, &mut whole);
    assert!(
        whole.asked.iter().any(|(kind, _)| *kind != IconKind::File),
        "the whole frame draws the chrome's icons"
    );

    let mut part = RecordingArtwork::new(24, colour);
    let mut surface = Surface::new(window.width, window.height).expect("surface");
    surface.with_clip(300, 200, 40, 40, |surface| {
        crate::render_into(
            surface,
            &browser,
            Scale::ONE,
            &theme,
            window,
            &chrome,
            &mut part,
        );
    });
    assert!(
        part.asked.iter().all(|(kind, _)| *kind == IconKind::File),
        "{:?}",
        part.asked
    );
}

#[test]
fn the_grid_resolves_each_tile_through_the_artwork_lookup_and_draws_what_it_returns() {
    let theme = Theme::dark();
    let mut browser = many_files(20);
    browser.set_view_mode(ViewMode::LargeIcons);
    let vp = Rect::new(0, 0, 400, 400);

    // The fixture's names carry no extension, so every tile classifies as the
    // generic content type and asks for that kind's artwork at the card's own
    // icon slot.
    let art_colour = Color::rgb(255, 0, 255);
    let mut artwork = RecordingArtwork::new(24, art_colour);
    let drawn = paint(
        &browser,
        Scale::ONE,
        &theme,
        vp,
        &crate::ManagerChrome::none(),
        &mut artwork,
    );
    assert!(!artwork.asked.is_empty(), "the grid consults the lookup");
    assert!(!content_kinds(&artwork.asked).is_empty());
    assert!(content_kinds(&artwork.asked)
        .iter()
        .all(|kind| *kind == IconKind::File));
    assert!(artwork.asked.iter().all(|(_, side)| *side > 0));
    assert!(
        shows(&drawn, art_colour),
        "the supplied artwork reaches the tile"
    );

    // Without a lookup the same grid draws the built-in glyph instead, so the
    // colour above can only have come through the seam.
    let plain = paint(
        &browser,
        Scale::ONE,
        &theme,
        vp,
        &crate::ManagerChrome::none(),
        &mut NoArtwork,
    );
    assert!(!shows(&plain, art_colour));
}

#[test]
fn the_list_view_resolves_each_rows_icon_through_the_artwork_lookup() {
    // A row's icon costs a cache lookup, never a rasterise: the built-in glyph
    // is the lookup's last tier, so a list of a hundred rows scrolling past
    // resolves coverage once per (kind, side) rather than once per row drawn.
    let theme = Theme::dark();
    let browser = many_files(20);
    let mut artwork = RecordingArtwork::new(24, Color::rgb(255, 0, 255));
    paint(
        &browser,
        Scale::ONE,
        &theme,
        Rect::new(0, 0, 400, 400),
        &crate::ManagerChrome::none(),
        &mut artwork,
    );
    let asked = content_kinds(&artwork.asked);
    assert!(!asked.is_empty(), "the list consults the lookup");
    // The fixture's names carry no extension, so every row is the generic
    // content type — asked for by *class*, never by naming a bundle: a
    // row-height picture cannot show one application apart from another, and
    // reading each bundle's manifest to find out would be work the reader
    // never sees.
    assert!(asked.iter().all(|kind| *kind == IconKind::File));
    assert!(artwork.asked.iter().all(|(_, side)| *side > 0));
}

// --- The grid over the real shipped-artwork cache ------------------------
//
// The file manager draws its grid through the shared reclaim-governed
// `ArtworkCache` bound to a read seam and a *sandboxed* rasterise seam. These
// tests drive that exact composition with fakes for the two seams — no live
// sandbox — so the safety properties are host-proven: the fallback chain is
// total, a reply that cannot be believed is refused, and the cache decodes
// each `(asset, side)` once no matter how many tiles want it.

use alloc::boxed::Box;

use tairix_icon::{
    artwork_cache, icon_artwork_path, icon_vector_path, ArtworkCache, ArtworkRasteriser,
    ArtworkReader, IconArtworkSource, InlineArtwork, MAX_ARTWORK_BYTES,
};
use tairix_log::DiscardSink;
use tairix_reclaim::pressure::{PressureBand, ReportedPressure};

/// A reader over an in-memory asset table that records every path it was
/// asked for, so a test can prove which kinds were resolved and that a second
/// tile of the same kind was served from the cache rather than read again.
struct CountingReader {
    assets: BTreeMap<String, Vec<u8>>,
    read: Vec<String>,
}

impl CountingReader {
    fn new() -> Self {
        Self {
            assets: BTreeMap::new(),
            read: Vec::new(),
        }
    }

    /// Ship `bytes` as the raster master for `kind`, at the one shared asset
    /// path the desktop resolves that kind to.
    fn shipping(mut self, kind: IconKind, bytes: Vec<u8>) -> Self {
        self.assets
            .insert(icon_artwork_path(kind).expect("room for a path"), bytes);
        self
    }

    /// Hold `bytes` at an exact path — a bundle's own manifest or the icon
    /// asset that manifest names.
    fn holding(mut self, path: &str, bytes: Vec<u8>) -> Self {
        self.assets.insert(path.to_string(), bytes);
        self
    }
}

impl ArtworkReader for CountingReader {
    fn read(&mut self, path: &str) -> Option<Vec<u8>> {
        self.read.push(path.to_string());
        self.assets.get(path).cloned()
    }
}

/// A rasteriser that answers with one solid opaque colour at the requested
/// side and counts every decode, standing in for the sandboxed worker.
struct CountingRasteriser {
    color: Color,
    decodes: usize,
}

impl CountingRasteriser {
    fn new(color: Color) -> Self {
        Self { color, decodes: 0 }
    }
}

impl ArtworkRasteriser for CountingRasteriser {
    fn rasterise(&mut self, side: u32, _bytes: &[u8]) -> Option<Vec<u8>> {
        self.decodes += 1;
        let pixel = [self.color.r, self.color.g, self.color.b, 0xff];
        Some(
            pixel
                .iter()
                .copied()
                .cycle()
                .take((side as usize) * (side as usize) * 4)
                .collect(),
        )
    }
}

/// A rasteriser whose reply is the wrong length, modelling a worker that
/// lies about the geometry it produced.
struct ShortRasteriser;

impl ArtworkRasteriser for ShortRasteriser {
    fn rasterise(&mut self, _side: u32, _bytes: &[u8]) -> Option<Vec<u8>> {
        Some(vec![0xff; 3])
    }
}

/// A rasteriser that must never run: the caller is required to refuse the
/// input before any decode happens.
struct PanicRasteriser;

impl ArtworkRasteriser for PanicRasteriser {
    fn rasterise(&mut self, _side: u32, _bytes: &[u8]) -> Option<Vec<u8>> {
        panic!("no byte of a missing or over-long asset may reach the decoder");
    }
}

/// The shared artwork cache wired as the file manager wires it, at a normal
/// pressure band so it retains what it decodes.
fn test_artwork_cache() -> ArtworkCache {
    let gauge: &'static ReportedPressure = Box::leak(Box::new(ReportedPressure::unknown()));
    gauge.report(PressureBand::Normal);
    let sink: &'static DiscardSink = Box::leak(Box::new(DiscardSink));
    artwork_cache("browse.test-artwork", 1, (1920 * 1080 * 4, 0), gauge, sink)
}

/// Render `browser` into `vp` through the artwork lookup `artwork`.
fn grid_surface<S: DirectorySource>(
    browser: &Browser<S>,
    vp: Rect,
    artwork: &mut dyn IconArtwork,
) -> Surface {
    paint(
        browser,
        Scale::ONE,
        &Theme::dark(),
        vp,
        &crate::ManagerChrome::none(),
        artwork,
    )
}

/// The toolbar's own icons. Every window render resolves its chrome through the
/// same cache as its content, so a test about the content filters these out
/// rather than restating the toolbar's contents beside its own subject.
const CHROME_KINDS: &[IconKind] = &[
    IconKind::NavBack,
    IconKind::NavForward,
    IconKind::NavUp,
    IconKind::Refresh,
    IconKind::ViewToggle,
    IconKind::Sort,
];

/// `asked` with the window chrome's own icons dropped: what the *content*
/// asked for.
fn content_kinds(asked: &[(IconKind, u32)]) -> Vec<IconKind> {
    asked
        .iter()
        .map(|(kind, _)| *kind)
        .filter(|kind| !CHROME_KINDS.contains(kind))
        .collect()
}

/// `read` with the window chrome's own asset paths dropped.
fn content_reads(read: &[String]) -> Vec<String> {
    let chrome: Vec<String> = CHROME_KINDS
        .iter()
        .flat_map(|&kind| {
            [
                icon_artwork_path(kind).expect("room for a path"),
                icon_vector_path(kind).expect("room for a path"),
            ]
        })
        .collect();
    read.iter()
        .filter(|path| !chrome.contains(path))
        .cloned()
        .collect()
}

/// A grid of `n` extension-less files, every one of them the generic content
/// type, so all tiles resolve to the same icon kind.
fn generic_grid(n: usize) -> Browser<MockFs> {
    let mut browser = many_files(n);
    browser.set_view_mode(ViewMode::LargeIcons);
    browser
}

/// A grid holding one application bundle, so its tile resolves through the
/// bundle tier: the icon the bundle itself carries, then the class artwork,
/// then the glyph.
fn bundle_grid() -> Browser<MockFs> {
    let mut dirs = BTreeMap::new();
    dirs.insert(
        "/".to_string(),
        vec![Entry::new(
            "Editor.app",
            EntryKind::Bundle,
            0,
            Time64::UNIX_EPOCH,
        )],
    );
    let mut browser = Browser::open_root(MockFs {
        dirs,
        denied: BTreeSet::new(),
        deny_after_first: BTreeSet::new(),
        reads: BTreeMap::new(),
        root_after_refresh: None,
    })
    .expect("root");
    browser.set_view_mode(ViewMode::LargeIcons);
    browser
}

/// A grid whose first `png` entries are PNG images and whose last `txt`
/// entries are plain text, so the two halves resolve to different icon kinds
/// and sort into that order.
fn two_kind_grid(png: usize, txt: usize) -> Browser<MockFs> {
    let mut entries = Vec::new();
    for i in 0..png {
        entries.push(Entry::file(format!("a{i:03}.png")));
    }
    for i in 0..txt {
        entries.push(Entry::file(format!("z{i:03}.txt")));
    }
    let mut dirs = BTreeMap::new();
    dirs.insert("/".to_string(), entries);
    let mut browser = Browser::open_root(MockFs {
        dirs,
        denied: BTreeSet::new(),
        deny_after_first: BTreeSet::new(),
        reads: BTreeMap::new(),
        root_after_refresh: None,
    })
    .expect("root");
    browser.set_view_mode(ViewMode::LargeIcons);
    browser
}

#[test]
fn a_grid_tile_blits_shipped_artwork_and_falls_back_to_the_glyph_without_it() {
    let browser = generic_grid(6);
    let vp = Rect::new(0, 0, 400, 400);
    let art_colour = Color::rgb(0x11, 0x22, 0x33);
    // The all-glyph frame every fallback case below must reproduce exactly.
    let glyphs = grid_surface(&browser, vp, &mut NoArtwork);

    // The system ships artwork for the tile's kind: the decoded pixels reach
    // the tile.
    let mut cache = test_artwork_cache();
    let mut reader = CountingReader::new().shipping(IconKind::File, vec![0xab; 64]);
    let mut rasteriser = CountingRasteriser::new(art_colour);
    let drawn = grid_surface(
        &browser,
        vp,
        &mut IconArtworkSource::new(
            &mut cache,
            &mut InlineArtwork::new(&mut reader, &mut rasteriser),
        ),
    );
    assert_eq!(rasteriser.decodes, 1);
    assert!(shows(&drawn, art_colour), "the shipped artwork is blitted");
    assert_ne!(drawn.pixels(), glyphs.pixels());

    // No asset on disk: nothing is decoded and the tile is the built-in glyph
    // — never a blank tile.
    let mut cache = test_artwork_cache();
    let mut absent = CountingReader::new();
    let missing = grid_surface(
        &browser,
        vp,
        &mut IconArtworkSource::new(
            &mut cache,
            &mut InlineArtwork::new(&mut absent, &mut PanicRasteriser),
        ),
    );
    assert_eq!(missing.pixels(), glyphs.pixels());

    // An asset longer than the shared artwork ceiling is refused *before* the
    // decoder runs — `PanicRasteriser` would fire if a byte of it reached one
    // — and the tile is the glyph again.
    let mut cache = test_artwork_cache();
    let mut oversize =
        CountingReader::new().shipping(IconKind::File, vec![0u8; MAX_ARTWORK_BYTES + 1]);
    let refused = grid_surface(
        &browser,
        vp,
        &mut IconArtworkSource::new(
            &mut cache,
            &mut InlineArtwork::new(&mut oversize, &mut PanicRasteriser),
        ),
    );
    assert_eq!(refused.pixels(), glyphs.pixels());
}

#[test]
fn a_bundle_tile_draws_the_icon_the_bundle_itself_carries() {
    let browser = bundle_grid();
    let vp = Rect::new(0, 0, 400, 400);
    let art_colour = Color::rgb(0x44, 0x55, 0x66);
    let glyphs = grid_surface(&browser, vp, &mut NoArtwork);

    let mut cache = test_artwork_cache();
    let mut reader = CountingReader::new()
        .holding(
            "/Editor.app/AppInfo",
            build_appinfo("Editor", Some("editor.png"), &[]),
        )
        .holding("/Editor.app/Resources/editor.png", vec![0xab; 64])
        // The class artwork is shipped too, so preferring the bundle's own
        // icon is a choice the resolver made rather than the only asset it
        // could find.
        .shipping(IconKind::AppBundle, vec![0xcd; 64]);
    let mut rasteriser = CountingRasteriser::new(art_colour);
    let drawn = grid_surface(
        &browser,
        vp,
        &mut IconArtworkSource::new(
            &mut cache,
            &mut InlineArtwork::new(&mut reader, &mut rasteriser),
        ),
    );

    assert!(
        shows(&drawn, art_colour),
        "the bundle's own icon is blitted"
    );
    assert_ne!(drawn.pixels(), glyphs.pixels());
    assert!(
        reader.read.iter().any(|p| p == "/Editor.app/AppInfo"),
        "the tile asks the bundle's own manifest which icon it carries: {:?}",
        reader.read
    );
    assert!(
        reader
            .read
            .iter()
            .any(|p| p == "/Editor.app/Resources/editor.png"),
        "the named asset is read from inside the bundle: {:?}",
        reader.read
    );
    assert!(
        !reader
            .read
            .iter()
            .any(|p| *p == icon_artwork_path(IconKind::AppBundle).expect("room for a path")),
        "the class artwork is not consulted when the bundle has its own: {:?}",
        reader.read
    );
    assert_eq!(rasteriser.decodes, 1);
}

#[test]
fn a_bundle_with_no_icon_of_its_own_falls_back_to_the_class_artwork_then_the_glyph() {
    let browser = bundle_grid();
    let vp = Rect::new(0, 0, 400, 400);
    let art_colour = Color::rgb(0x77, 0x11, 0x22);
    let glyphs = grid_surface(&browser, vp, &mut NoArtwork);

    // A manifest that names no icon: the shipped class artwork answers.
    let mut cache = test_artwork_cache();
    let mut reader = CountingReader::new()
        .holding("/Editor.app/AppInfo", build_appinfo("Editor", None, &[]))
        .shipping(IconKind::AppBundle, vec![0xcd; 64]);
    let mut rasteriser = CountingRasteriser::new(art_colour);
    let drawn = grid_surface(
        &browser,
        vp,
        &mut IconArtworkSource::new(
            &mut cache,
            &mut InlineArtwork::new(&mut reader, &mut rasteriser),
        ),
    );
    assert!(shows(&drawn, art_colour), "the class artwork is blitted");
    assert!(reader
        .read
        .iter()
        .any(|p| *p == icon_artwork_path(IconKind::AppBundle).expect("room for a path")));

    // Neither a manifest nor class artwork: the tile is the built-in glyph,
    // never a blank tile — and no byte ever reaches a decoder.
    let mut cache = test_artwork_cache();
    let mut bare = CountingReader::new();
    let plain = grid_surface(
        &browser,
        vp,
        &mut IconArtworkSource::new(
            &mut cache,
            &mut InlineArtwork::new(&mut bare, &mut PanicRasteriser),
        ),
    );
    assert_eq!(plain.pixels(), glyphs.pixels());
}

#[test]
fn a_rasteriser_reply_of_the_wrong_length_is_refused_and_never_reaches_the_frame() {
    let browser = generic_grid(6);
    let vp = Rect::new(0, 0, 400, 400);
    let glyphs = grid_surface(&browser, vp, &mut NoArtwork);

    // The worker claims success but hands back three bytes where a full
    // square was promised: the reply is not believed, so the frame is the
    // glyph frame exactly — no partial blit, no torn tile.
    let mut cache = test_artwork_cache();
    let mut reader = CountingReader::new().shipping(IconKind::File, vec![0xab; 64]);
    let drawn = grid_surface(
        &browser,
        vp,
        &mut IconArtworkSource::new(
            &mut cache,
            &mut InlineArtwork::new(&mut reader, &mut ShortRasteriser),
        ),
    );
    assert_eq!(drawn.width(), vp.width);
    assert_eq!(drawn.height(), vp.height);
    assert_eq!(drawn.pixels(), glyphs.pixels());
}

#[test]
fn a_hundred_tiles_of_one_kind_are_read_and_decoded_exactly_once() {
    let browser = generic_grid(100);
    let vp = Rect::new(0, 0, 400, 400);
    let art_colour = Color::rgb(0x11, 0x22, 0x33);

    let mut cache = test_artwork_cache();
    let mut reader = CountingReader::new().shipping(IconKind::File, vec![0xab; 64]);
    let mut rasteriser = CountingRasteriser::new(art_colour);
    let drawn = grid_surface(
        &browser,
        vp,
        &mut IconArtworkSource::new(
            &mut cache,
            &mut InlineArtwork::new(&mut reader, &mut rasteriser),
        ),
    );
    assert!(shows(&drawn, art_colour));
    // Every tile shares one `(asset, side)` key, so a hundred-entry grid costs
    // one read of that asset and one decode, not a hundred of each. The
    // toolbar above the grid resolves its own icons through the same cache, so
    // the count is asserted for the *tiles'* asset rather than over the whole
    // window.
    let tile_asset = icon_artwork_path(IconKind::File).expect("room for a path");
    assert_eq!(
        reader
            .read
            .iter()
            .filter(|path| **path == tile_asset)
            .count(),
        1
    );

    // And the cost does not grow with the grid: a ten-tile grid of the same
    // kind reads and decodes exactly as much as the hundred-tile one.
    let mut small_reader = CountingReader::new().shipping(IconKind::File, vec![0xab; 64]);
    let mut small_rasteriser = CountingRasteriser::new(art_colour);
    let mut small_cache = test_artwork_cache();
    let _ = grid_surface(
        &generic_grid(10),
        vp,
        &mut IconArtworkSource::new(
            &mut small_cache,
            &mut InlineArtwork::new(&mut small_reader, &mut small_rasteriser),
        ),
    );
    assert_eq!(reader.read.len(), small_reader.read.len());
    assert_eq!(rasteriser.decodes, small_rasteriser.decodes);
}

#[test]
fn scrolling_to_new_entries_decodes_only_the_newly_visible_kinds() {
    let mut browser = two_kind_grid(40, 40);
    let vp = Rect::new(0, 0, 400, 400);
    let png = icon_artwork_path(IconKind::ImagePng).expect("room for a path");
    let text = icon_artwork_path(IconKind::Text).expect("room for a path");

    let mut cache = test_artwork_cache();
    let mut reader = CountingReader::new()
        .shipping(IconKind::ImagePng, vec![0xab; 64])
        .shipping(IconKind::Text, vec![0xcd; 64]);
    let mut rasteriser = CountingRasteriser::new(Color::rgb(0x11, 0x22, 0x33));

    // The first page is all images: the text kind is never touched, so a tile
    // scrolled out of view costs nothing.
    grid_surface(
        &browser,
        vp,
        &mut IconArtworkSource::new(
            &mut cache,
            &mut InlineArtwork::new(&mut reader, &mut rasteriser),
        ),
    );
    assert_eq!(content_reads(&reader.read), core::slice::from_ref(&png));

    // Scroll to the end (the layout clamps the request to the last page):
    // only the kind that just became visible is read and decoded, and the
    // image artwork already held is not resolved again.
    browser.set_scroll_offset(u64::from(u32::MAX));
    grid_surface(
        &browser,
        vp,
        &mut IconArtworkSource::new(
            &mut cache,
            &mut InlineArtwork::new(&mut reader, &mut rasteriser),
        ),
    );
    assert_eq!(content_reads(&reader.read), [png, text]);
    // The chrome's own icons were resolved on the first frame and are not
    // resolved again, so the only new decodes are the content's.
    assert_eq!(
        content_reads(&reader.read).len(),
        2,
        "the image artwork already held is not read a second time"
    );
}

#[test]
fn teardown_releases_the_retained_artwork() {
    let browser = generic_grid(6);
    let vp = Rect::new(0, 0, 400, 400);

    let mut cache = test_artwork_cache();
    let mut reader = CountingReader::new().shipping(IconKind::File, vec![0xab; 64]);
    let mut rasteriser = CountingRasteriser::new(Color::rgb(0x11, 0x22, 0x33));
    grid_surface(
        &browser,
        vp,
        &mut IconArtworkSource::new(
            &mut cache,
            &mut InlineArtwork::new(&mut reader, &mut rasteriser),
        ),
    );
    assert!(cache.charged_bytes() > 0, "the decode is retained");

    // Closing the window ends the cache: the decoded pixels are given back.
    cache.teardown();
    assert_eq!(cache.charged_bytes(), 0);
}

// --- FM4: navigation history and breadcrumb navigation -----------------

#[test]
fn descending_records_back_history_and_go_back_returns() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    assert!(!browser.can_go_back());
    assert!(!browser.can_go_forward());

    // Sorted root order is [Archive, Storage, System, Users]; System is index 2.
    browser.open_index(2).expect("enter System");
    assert_eq!(browser.path().as_deref(), Some("/System"));
    // The directory left behind is now on the back history.
    assert!(browser.can_go_back());
    assert!(!browser.can_go_forward());

    // Back returns to the root and offers the visited directory forward again.
    assert_eq!(browser.go_back(), Ok(true));
    assert_eq!(browser.path().as_deref(), Some("/"));
    assert!(!browser.can_go_up());
    assert!(!browser.can_go_back());
    assert!(browser.can_go_forward());
    // The listing came back in the shared sorted order.
    assert_eq!(names(&browser), ["Archive", "Storage", "System", "Users"]);

    // Forward steps back into the directory we came from.
    assert_eq!(browser.go_forward(), Ok(true));
    assert_eq!(browser.path().as_deref(), Some("/System"));
    assert!(browser.can_go_back());
    assert!(!browser.can_go_forward());
}

#[test]
fn go_back_and_go_forward_are_no_ops_with_empty_history() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    assert_eq!(browser.go_back(), Ok(false));
    assert_eq!(browser.go_forward(), Ok(false));
    assert!(!browser.can_go_up());
    assert_eq!(names(&browser), ["Archive", "Storage", "System", "Users"]);
}

#[test]
fn go_up_records_history_like_any_navigation() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.open_index(2).expect("enter System");
    // Climbing up records /System so Back can return into it.
    assert_eq!(browser.go_up(), Ok(true));
    assert_eq!(browser.path().as_deref(), Some("/"));
    assert!(browser.can_go_back());
    assert_eq!(browser.go_back(), Ok(true));
    assert_eq!(browser.path().as_deref(), Some("/System"));
}

#[test]
fn a_fresh_navigation_clears_the_forward_history() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.open_index(2).expect("enter System");
    assert_eq!(browser.go_back(), Ok(true));
    assert!(browser.can_go_forward());

    // A new descent (root → Users) abandons the forward branch, exactly as a
    // web browser's forward history is discarded when you take a new turn.
    browser.open_index(3).expect("enter Users");
    assert_eq!(browser.path().as_deref(), Some("/Users"));
    assert!(!browser.can_go_forward());
    assert!(browser.can_go_back());
    assert_eq!(browser.go_back(), Ok(true));
    assert_eq!(browser.path().as_deref(), Some("/"));
}

#[test]
fn go_back_is_transactional_when_the_previous_directory_becomes_unreadable() {
    // /System lists once (on the way in) and is refused on every later read,
    // modelling its capability being revoked while we are inside /System/Fonts.
    let mut fs = MockFs::fixture();
    fs.deny_after_first.insert("/System".to_string());
    let mut browser = Browser::open_root(fs).expect("root");
    browser.open_index(2).expect("enter System");
    browser.open_index(0).expect("enter Fonts");
    assert_eq!(browser.path().as_deref(), Some("/System/Fonts"));

    // Back to the now-unreadable /System fails closed: the browser and its
    // history are left exactly as they were, so Back can still be retried.
    assert_eq!(
        browser.go_back(),
        Err(BrowseError::Source(Errno::PermissionDenied))
    );
    assert_eq!(browser.path().as_deref(), Some("/System/Fonts"));
    assert!(browser.can_go_back());
    assert!(!browser.can_go_forward());
}

#[test]
fn navigation_history_is_bounded_and_drops_the_oldest() {
    use crate::browser::HISTORY_MAX;

    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    // Alternate root → /System → root … more times than the history bound, so
    // the back stack is driven well past its cap. Each move records exactly
    // one location on the back stack (and clears forward, so forward stays
    // empty throughout the building phase).
    for _ in 0..(HISTORY_MAX + 50) {
        if browser.can_go_up() {
            assert_eq!(browser.go_up(), Ok(true));
        } else {
            browser.open_index(2).expect("enter System");
        }
    }

    // However far we drove it, the retained history is capped at HISTORY_MAX:
    // exactly that many Back steps succeed before it is exhausted, proving the
    // oldest locations were dropped rather than the stack growing unbounded.
    let mut steps = 0usize;
    while browser.go_back().expect("readable both ways") {
        steps += 1;
    }
    assert_eq!(steps, HISTORY_MAX);
    assert!(!browser.can_go_back());
}

// --- In-place rename (FM5) ---------------------------------------------
//
// The rename model is host-proven end to end over `MockFs`: the injected
// `rename` seam records the two paths it is asked to move between (or refuses),
// and `MockFs::root_after_refresh` supplies the post-rename listing the commit
// re-reads — so validation, the transactional VFS call, and the refresh all run
// without a kernel.

mod rename_model {
    use super::BAND;

    use tairix_abi::Errno;
    use tairix_controls::TextField;
    use tairix_geometry::{Rect, Scale};
    use tairix_theme::Theme;

    use super::{focused, names, MockFs};
    use crate::browser::Browser;
    use crate::entry::Entry;
    use crate::rename::{validate_new_name, RenameError};

    /// A `MockFs` whose root re-reads as `after` once a commit refreshes it.
    fn fs_with_refreshed_root(after: alloc::vec::Vec<Entry>) -> MockFs {
        let mut fs = MockFs::fixture();
        fs.root_after_refresh = Some(after);
        fs
    }

    #[test]
    fn commit_moves_the_selected_item_and_refreshes_onto_the_new_name() {
        // Root sorts to [Archive, Storage, System, Users]; rename Archive -> Downloads.
        let fs = fs_with_refreshed_root(alloc::vec![
            Entry::directory("Downloads"),
            Entry::directory("Storage"),
            Entry::directory("System"),
            Entry::directory("Users"),
        ]);
        let mut browser = Browser::open_root(fs).expect("root");
        browser.select(0).expect("select Archive");
        assert_eq!(focused(&browser).map(Entry::name), Some("Archive"));

        let pending = browser
            .prepare_rename("Downloads", crate::HiddenEndings::NONE)
            .expect("a valid rename");
        assert_eq!((pending.from(), pending.to()), ("/Archive", "/Downloads"));
        assert_eq!(browser.finish_rename(&pending, Ok(())), Ok(true));
        // The listing refreshed and the selection followed the entry.
        assert_eq!(names(&browser), ["Downloads", "Storage", "System", "Users"]);
        assert_eq!(focused(&browser).map(Entry::name), Some("Downloads"));
    }

    /// A rename answered after the view left its folder changes nothing here:
    /// following its new name in another folder could select an unrelated
    /// entry of that name.
    #[test]
    fn a_rename_answered_elsewhere_follows_nothing() {
        let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
        browser.select(0).expect("select Archive");
        let pending = browser
            .prepare_rename("Downloads", crate::HiddenEndings::NONE)
            .expect("a valid rename");
        browser.open_index(2).expect("enter System");
        let before = focused(&browser).map(|entry| alloc::string::String::from(entry.name()));
        assert_eq!(browser.finish_rename(&pending, Ok(())), Ok(false));
        assert_eq!(
            focused(&browser).map(|entry| alloc::string::String::from(entry.name())),
            before
        );
    }

    #[test]
    fn an_invalid_name_is_refused_before_any_syscall() {
        let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
        browser.select(0).expect("select Archive");

        for (name, expected) in [
            ("", RenameError::Empty),
            (".", RenameError::Reserved),
            ("..", RenameError::Reserved),
            ("a/b", RenameError::Separator),
            ("bad:name", RenameError::Invalid),
        ] {
            assert_eq!(
                browser.prepare_rename(name, crate::HiddenEndings::NONE),
                Err(expected)
            );
        }
        // The listing is untouched.
        assert_eq!(names(&browser), ["Archive", "Storage", "System", "Users"]);
        assert_eq!(focused(&browser).map(Entry::name), Some("Archive"));
    }

    #[test]
    fn a_clash_with_an_existing_sibling_is_refused_before_any_syscall() {
        let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
        browser.select(0).expect("select Archive");
        assert_eq!(
            browser.prepare_rename("System", crate::HiddenEndings::NONE),
            Err(RenameError::Clash)
        );
        assert_eq!(names(&browser), ["Archive", "Storage", "System", "Users"]);
    }

    #[test]
    fn renaming_to_the_same_name_is_a_no_op() {
        let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
        browser.select(0).expect("select Archive");
        assert_eq!(
            browser.prepare_rename("Archive", crate::HiddenEndings::NONE),
            Err(RenameError::Unchanged)
        );
        assert_eq!(names(&browser), ["Archive", "Storage", "System", "Users"]);
    }

    #[test]
    fn a_vfs_refusal_is_surfaced_and_leaves_the_listing_unchanged() {
        let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
        browser.select(0).expect("select Archive");
        let pending = browser
            .prepare_rename("Downloads", crate::HiddenEndings::NONE)
            .expect("a valid rename");
        assert_eq!(
            browser.finish_rename(&pending, Err(Errno::PermissionDenied)),
            Err(RenameError::Refused(Errno::PermissionDenied))
        );
        // No refresh happened: the original listing and selection stand.
        assert_eq!(names(&browser), ["Archive", "Storage", "System", "Users"]);
        assert_eq!(focused(&browser).map(Entry::name), Some("Archive"));
    }

    /// The volume decides a clash under its own rule — a sibling spelled
    /// differently in case only, where case is ignored — and refuses the
    /// no-replace move; that is a clash to the user, not an opaque refusal.
    #[test]
    fn a_name_the_volume_finds_taken_is_a_clash() {
        let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
        browser.select(0).expect("select Archive");
        let pending = browser
            .prepare_rename("STORAGE", crate::HiddenEndings::NONE)
            .expect("no exact clash");
        assert_eq!(
            browser.finish_rename(&pending, Err(Errno::AlreadyExists)),
            Err(RenameError::Clash)
        );
        assert_eq!(names(&browser), ["Archive", "Storage", "System", "Users"]);
    }

    /// A re-spelling of the entry's own name is a real rename: the exact
    /// pre-check passes it to the volume, which renames the entry itself.
    #[test]
    fn a_re_spelling_of_the_entry_s_own_name_is_offered_to_the_volume() {
        let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
        browser.select(0).expect("select Archive");
        let pending = browser
            .prepare_rename("APPS", crate::HiddenEndings::NONE)
            .expect("a case change is a change");
        assert!(pending.to().ends_with("/APPS"));
    }

    #[test]
    fn an_empty_directory_reports_no_selection() {
        let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
        // Enter the empty /System/Fonts.
        browser.open_index(2).expect("enter System");
        browser
            .open_index(0)
            .expect("enter the empty Fonts directory");
        assert_eq!(focused(&browser).map(Entry::name), None);
        assert_eq!(
            browser.prepare_rename("x", crate::HiddenEndings::NONE),
            Err(RenameError::NoSelection)
        );
    }

    #[test]
    fn validate_new_name_is_pure_and_covers_the_model_rules() {
        let siblings = alloc::vec![Entry::directory("Archive"), Entry::file("notes.txt")];
        assert_eq!(validate_new_name("Documents", "Archive", &siblings), Ok(()));
        assert_eq!(
            validate_new_name("Archive", "Archive", &siblings),
            Err(RenameError::Unchanged)
        );
        assert_eq!(
            validate_new_name("notes.txt", "Archive", &siblings),
            Err(RenameError::Clash)
        );
    }

    #[test]
    fn every_rename_error_has_a_nonempty_message() {
        for err in [
            RenameError::NoSelection,
            RenameError::Empty,
            RenameError::Reserved,
            RenameError::Separator,
            RenameError::Invalid,
            RenameError::TooLong,
            RenameError::Clash,
            RenameError::Unchanged,
            RenameError::Refused(Errno::PermissionDenied),
            RenameError::Source(Errno::NotFound),
        ] {
            assert!(!err.message().is_empty());
        }
    }

    #[test]
    fn entry_rect_locates_a_drawn_row_and_is_none_when_the_view_seats_nothing() {
        let theme = Theme::dark();
        let viewport = Rect::new(0, 0, 200, 200);

        let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
        let rect = crate::render::entry_rect(&browser, Scale::ONE, &theme, viewport, BAND, 1)
            .expect("a drawn row has a rectangle");
        // It lies within the window and below the one-row path-bar header.
        let header = crate::render::row_height(Scale::ONE, &theme);
        assert!(rect.origin.y >= i32::try_from(header).unwrap());
        assert!(rect.width > 0 && rect.height > 0);

        // The empty /System/Fonts seats no entry, hence no rectangle.
        browser.open_index(2).expect("enter System");
        browser.open_index(0).expect("enter Fonts");
        assert_eq!(
            crate::render::entry_rect(&browser, Scale::ONE, &theme, viewport, BAND, 0),
            None
        );
    }

    /// The in-place rename field goes over the item's **name**, in every view
    /// — not over the whole row (icon, name, size and date) or the whole tile
    /// (picture above the label) — as one field line, its own height, centred
    /// on the name's first line.
    ///
    /// Regression: the editor was drawn at the item rectangle, so in the list
    /// view it covered the icon and both trailing columns and in the icon view
    /// it covered the picture; and then two name lines tall, so the field's
    /// one-line plate left the name's second line showing beneath it.
    #[test]
    fn the_rename_field_sits_over_the_name_in_both_views() {
        use crate::layout::ViewMode;

        let theme = Theme::dark();
        let viewport = Rect::new(0, 0, 400, 300);
        let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
        browser.select(1).expect("select the second entry");

        for view in [ViewMode::List, ViewMode::LargeIcons, ViewMode::SmallIcons] {
            browser.set_view_mode(view);
            let item = crate::render::entry_rect(&browser, Scale::ONE, &theme, viewport, BAND, 1)
                .expect("the selected item is drawn");
            let name =
                crate::render::selection_name_rect(&browser, Scale::ONE, &theme, viewport, BAND)
                    .expect("and so is its name");
            let pressed =
                crate::render::entry_name_target(&browser, Scale::ONE, &theme, viewport, BAND, 1)
                    .expect("the name's own lines");
            assert_eq!(
                name.height,
                TextField::height(Scale::ONE, &theme),
                "{view:?}: one field line"
            );
            assert!(
                name.left() >= item.left() && name.right() <= item.right(),
                "{view:?}: the field stays within the item's columns: {name:?} of {item:?}"
            );
            assert!(
                name.top() <= pressed.top() && name.bottom() >= pressed.top(),
                "{view:?}: the field stands on the name's first line: {name:?} over {pressed:?}"
            );
            assert!(
                name.width < item.width,
                "{view:?}: the name is a part of the item, not the whole of it: \
                 {name:?} of {item:?}"
            );
        }

        // In the list view the name is the leading cell, so the field starts
        // past the icon and stops well before the size and date columns.
        browser.set_view_mode(ViewMode::List);
        let item = crate::render::entry_rect(&browser, Scale::ONE, &theme, viewport, BAND, 1)
            .expect("the row");
        let name = crate::render::selection_name_rect(&browser, Scale::ONE, &theme, viewport, BAND)
            .expect("the name cell");
        assert!(
            name.left() > item.left(),
            "the row's icon is not under the field"
        );
        assert!(
            name.right() < item.right(),
            "and neither are the size and date columns"
        );

        // In the icon view the name is the label band, so the field is below
        // the picture.
        browser.set_view_mode(ViewMode::LargeIcons);
        let tile = crate::render::entry_rect(&browser, Scale::ONE, &theme, viewport, BAND, 1)
            .expect("the tile");
        let label =
            crate::render::selection_name_rect(&browser, Scale::ONE, &theme, viewport, BAND)
                .expect("the label band");
        assert!(
            label.top() > tile.top(),
            "the tile's picture is not under the field"
        );

        // Nothing selected, nothing to edit.
        browser.open_index(2).expect("enter System");
        browser.open_index(0).expect("enter the empty Fonts");
        assert_eq!(
            crate::render::selection_name_rect(&browser, Scale::ONE, &theme, viewport, BAND),
            None
        );
    }

    /// While an entry is renamed in place its tile draws no name, so nothing
    /// of the old name shows around or under the editor laid over it.
    #[test]
    fn a_tile_being_renamed_draws_no_name_under_its_editor() {
        use crate::layout::ViewMode;
        use crate::render::entry_name_target;

        let theme = Theme::dark();
        let viewport = Rect::new(0, 0, 400, 300);
        let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
        browser.set_view_mode(ViewMode::LargeIcons);
        browser.select(1).expect("select the second entry");
        let drawn = |renaming| {
            super::paint(
                &browser,
                Scale::ONE,
                &theme,
                viewport,
                &crate::ManagerChrome {
                    tools: &[],
                    tool_model: crate::ManagerToolModel::none(),
                    sidebar: None,
                    toolbar: BAND,
                    renaming,
                },
                &mut super::NoArtwork,
            )
        };
        let name = entry_name_target(&browser, Scale::ONE, &theme, viewport, BAND, 1)
            .expect("the name's lines");
        let at = |v: i32| u32::try_from(v).expect("on the surface");
        let distinct = |surface: &tairix_raster::Surface| {
            let mut seen = alloc::vec::Vec::new();
            for y in at(name.top())..at(name.bottom()) {
                for x in at(name.left())..at(name.right()) {
                    let pixel = surface.get(x, y).expect("on the surface");
                    if !seen.contains(&pixel) {
                        seen.push(pixel);
                    }
                }
            }
            seen.len()
        };
        assert!(distinct(&drawn(None)) > 1, "a named tile draws its name");
        assert_eq!(
            distinct(&drawn(Some(1))),
            1,
            "a renamed tile leaves its name's place bare for the editor"
        );
    }

    /// A press on an entry's name lands on its drawn text, in both views: the
    /// list row's name cell rather than its icon or trailing columns, and the
    /// tile's lines below its picture, each inside what a press on the entry
    /// hits at all.
    #[test]
    fn a_press_on_the_name_lands_on_its_drawn_text_in_both_views() {
        use crate::layout::ViewMode;

        let theme = Theme::dark();
        let viewport = Rect::new(0, 0, 400, 300);
        let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
        for view in [ViewMode::List, ViewMode::LargeIcons] {
            browser.set_view_mode(view);
            let item = crate::render::entry_rect(&browser, Scale::ONE, &theme, viewport, BAND, 1)
                .expect("the entry is drawn");
            let name =
                crate::render::entry_name_target(&browser, Scale::ONE, &theme, viewport, BAND, 1)
                    .expect("and so is its name");
            assert_eq!(
                name.intersection(&item),
                name,
                "{view:?}: {name:?} of {item:?}"
            );
            assert!(
                name.width < item.width || name.height < item.height,
                "{view:?}: the name is part of the entry: {name:?} of {item:?}"
            );
            let centre = tairix_geometry::Point::new(
                name.left() + i32::try_from(name.width / 2).expect("small"),
                name.top() + i32::try_from(name.height / 2).expect("small"),
            );
            assert_eq!(
                crate::render::entry_index_at(&browser, Scale::ONE, &theme, viewport, BAND, centre),
                Some(1),
                "{view:?}: a press on the name is a press on its entry"
            );
        }
        browser.set_view_mode(ViewMode::LargeIcons);
        let tile = crate::render::entry_rect(&browser, Scale::ONE, &theme, viewport, BAND, 1)
            .expect("the tile");
        let name =
            crate::render::entry_name_target(&browser, Scale::ONE, &theme, viewport, BAND, 1)
                .expect("the tile's name");
        assert!(name.top() > tile.top(), "the picture is not the name");
        assert_eq!(
            crate::render::entry_name_target(&browser, Scale::ONE, &theme, viewport, BAND, 99),
            None,
            "no entry, no name"
        );
    }
}

// --- The New ▸ create model over the `MockFs` fixture -----------------------

mod create_model {
    use core::cell::RefCell;

    use alloc::string::ToString;

    use tairix_abi::Errno;

    use super::{focused, names, MockFs};
    use crate::browser::Browser;
    use crate::create::{validate_new_entry_name, CreateError};
    use crate::entry::Entry;

    /// A `MockFs` whose root re-reads as `after` once a commit refreshes it.
    fn fs_with_refreshed_root(after: alloc::vec::Vec<Entry>) -> MockFs {
        let mut fs = MockFs::fixture();
        fs.root_after_refresh = Some(after);
        fs
    }

    #[test]
    fn an_entry_made_after_the_view_moved_on_leaves_the_view_where_it_went() {
        let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
        let pending = browser.prepare_entry("Downloads").expect("a free name");
        assert_eq!(pending.path(), "/Downloads");
        browser
            .navigate_to(alloc::vec!["System".to_string()])
            .expect("lists");
        let before: alloc::vec::Vec<alloc::string::String> =
            names(&browser).iter().map(ToString::to_string).collect();
        assert_eq!(browser.finish_entry(&pending, Ok(())), Ok(false));
        assert_eq!(
            names(&browser),
            before,
            "the folder the user moved to is untouched"
        );
        assert_eq!(
            browser.finish_entry(&pending, Err(Errno::ReadOnly)),
            Err(CreateError::Refused(Errno::ReadOnly)),
            "a refusal is the volume's whatever the view"
        );
    }

    #[test]
    fn commit_creates_the_folder_and_follows_the_selection_onto_it() {
        // Root sorts to [Archive, Storage, System, Users]; create Downloads.
        let fs = fs_with_refreshed_root(alloc::vec![
            Entry::directory("Archive"),
            Entry::directory("Downloads"),
            Entry::directory("Storage"),
            Entry::directory("System"),
            Entry::directory("Users"),
        ]);
        let mut browser = Browser::open_root(fs).expect("root");

        let seen = RefCell::new(None);
        let result = browser.create_now("Downloads", |path| {
            *seen.borrow_mut() = Some(path.to_string());
            Ok(())
        });

        assert_eq!(result, Ok(()));
        assert_eq!(*seen.borrow(), Some("/Downloads".to_string()));
        // The listing refreshed and the selection landed on the new folder,
        // ready for the app's inline rename.
        assert_eq!(
            names(&browser),
            ["Archive", "Downloads", "Storage", "System", "Users"]
        );
        assert_eq!(focused(&browser).map(Entry::name), Some("Downloads"));
    }

    /// What a file manager shows a file in its folder with: the name is
    /// selected alone at once when the listing has it, and otherwise waits
    /// for a listing that does, moving nothing meanwhile.
    #[test]
    fn following_a_name_selects_it_alone_now_or_once_a_listing_shows_it() {
        let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
        browser.select_all();
        browser.follow("System");
        assert_eq!(focused(&browser).map(Entry::name), Some("System"));
        assert_eq!(browser.selection().len(), 1, "selected alone");
        assert_eq!(browser.focus_pending(), None);
        browser.follow("Not yet listed");
        assert_eq!(browser.focus_pending(), Some("Not yet listed"));
        assert_eq!(
            focused(&browser).map(Entry::name),
            Some("System"),
            "nothing moved while the name waits"
        );
        let users = browser
            .entries()
            .iter()
            .position(|entry| entry.name() == "Users")
            .expect("the root lists Users");
        browser.open_index(users).expect("lists");
        assert_eq!(
            browser.focus_pending(),
            None,
            "a name in one folder is not looked for in another"
        );
    }

    #[test]
    fn an_invalid_name_is_refused_before_any_syscall() {
        let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
        for (name, expected) in [
            ("", CreateError::Empty),
            (".", CreateError::Reserved),
            ("..", CreateError::Reserved),
            ("a/b", CreateError::Separator),
            ("bad:name", CreateError::Invalid),
        ] {
            let result = browser.create_now(name, |_| {
                panic!("the VFS must not be touched for an invalid name");
            });
            assert_eq!(result, Err(expected));
        }
        // The listing is untouched.
        assert_eq!(names(&browser), ["Archive", "Storage", "System", "Users"]);
    }

    #[test]
    fn a_clash_with_an_existing_sibling_is_refused_before_any_syscall() {
        let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
        let result = browser.create_now("System", |_| {
            panic!("a clashing create must not reach the VFS");
        });
        assert_eq!(result, Err(CreateError::Clash));
        assert_eq!(names(&browser), ["Archive", "Storage", "System", "Users"]);
    }

    #[test]
    fn a_vfs_refusal_is_surfaced_and_leaves_the_listing_unchanged() {
        let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
        let result = browser.create_now("Downloads", |_| Err(Errno::PermissionDenied));
        assert_eq!(result, Err(CreateError::Refused(Errno::PermissionDenied)));
        // No refresh happened: the original listing stands.
        assert_eq!(names(&browser), ["Archive", "Storage", "System", "Users"]);
    }

    #[test]
    fn a_name_the_volume_finds_taken_is_a_clash() {
        let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
        let result = browser.create_now("SYSTEM", |_| Err(Errno::AlreadyExists));
        assert_eq!(result, Err(CreateError::Clash));
        assert_eq!(names(&browser), ["Archive", "Storage", "System", "Users"]);
    }

    #[test]
    fn a_create_in_an_empty_directory_needs_no_selection() {
        let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
        // Enter the empty /System/Fonts — nothing is selected there.
        browser.open_index(2).expect("enter System");
        browser
            .open_index(0)
            .expect("enter the empty Fonts directory");
        assert_eq!(focused(&browser).map(Entry::name), None);

        let seen = RefCell::new(None);
        let result = browser.create_now("New Folder", |path| {
            *seen.borrow_mut() = Some(path.to_string());
            Ok(())
        });
        assert_eq!(result, Ok(()));
        assert_eq!(*seen.borrow(), Some("/System/Fonts/New Folder".to_string()));
    }

    #[test]
    fn a_failed_post_create_relist_is_surfaced() {
        let mut fs = MockFs::fixture();
        // The root lists once (open_root) and then refuses, modelling a
        // directory that becomes unreadable between the create and the refresh.
        fs.deny_after_first.insert("/".to_string());
        let mut browser = Browser::open_root(fs).expect("root");
        let result = browser.create_now("Downloads", |_| Ok(()));
        assert_eq!(result, Err(CreateError::Source(Errno::PermissionDenied)));
    }

    #[test]
    fn validate_new_entry_name_is_pure_and_covers_the_model_rules() {
        let siblings = alloc::vec![Entry::directory("Archive"), Entry::file("notes.txt")];
        assert_eq!(validate_new_entry_name("Documents", &siblings), Ok(()));
        assert_eq!(
            validate_new_entry_name("Archive", &siblings),
            Err(CreateError::Clash)
        );
        assert_eq!(
            validate_new_entry_name("notes.txt", &siblings),
            Err(CreateError::Clash)
        );
        assert_eq!(
            validate_new_entry_name("", &siblings),
            Err(CreateError::Empty)
        );
        assert_eq!(
            validate_new_entry_name("..", &siblings),
            Err(CreateError::Reserved)
        );
    }

    #[test]
    fn every_create_error_has_a_nonempty_message() {
        for err in [
            CreateError::Empty,
            CreateError::Reserved,
            CreateError::Separator,
            CreateError::Invalid,
            CreateError::TooLong,
            CreateError::Clash,
            CreateError::Refused(Errno::PermissionDenied),
            CreateError::Source(Errno::NotFound),
        ] {
            assert!(!err.message().is_empty());
        }
    }
}

// --- FM8b: the permission-edit model (validate + commit a new mode) --------
//
// Every validation branch of a new mode runs in `cargo test` without a
// kernel.

mod mode_edit_model {
    use tairix_abi::fs::FS_MODE_MASK;

    use crate::mode_edit::{validate_mode, InvalidMode};

    #[test]
    fn validate_mode_accepts_the_whole_mask_and_refuses_above_it() {
        // Every bit of the settable permission word is accepted, including the
        // setuid/setgid/sticky bits.
        assert_eq!(validate_mode(0), Ok(()));
        assert_eq!(validate_mode(FS_MODE_MASK), Ok(()));
        assert_eq!(validate_mode(0o755), Ok(()));
        // One bit above the mask fails closed, never masked into a lesser word.
        assert_eq!(validate_mode(FS_MODE_MASK + 1), Err(InvalidMode));
        assert_eq!(validate_mode(0xFFFF_F000), Err(InvalidMode));
        assert!(!InvalidMode.message().is_empty());
    }
}

// --- FM8b: the ownership-edit model (validate + commit a new owner) --------
//
// Every validation branch of an ownership change runs in `cargo test`
// without a kernel. The authority rule itself
// (`CAP_FS_CHOWN`, group membership, set-*id* strip) is the kernel's and is
// proven in `kernel/core`; here the engine only names the change and surfaces
// the seam's outcome.

mod owner_edit_model {
    use tairix_abi::fs::FS_OWNER_UNCHANGED;
    use tairix_abi::Errno;

    use crate::owner_edit::{owner_ids, validate_owner, OwnerChange, OwnerError};

    #[test]
    fn a_change_of_both_spells_both_ids() {
        let change = OwnerChange {
            uid: Some(1000),
            gid: Some(50),
        };
        assert_eq!(owner_ids(change), Ok((1000, 50)));
    }

    #[test]
    fn an_unchanged_field_is_spelt_as_the_sentinel() {
        // A group-only change leaves the uid to the reserved sentinel, never
        // a fabricated id.
        assert_eq!(
            owner_ids(OwnerChange::group(7)),
            Ok((FS_OWNER_UNCHANGED, 7))
        );
    }

    #[test]
    fn a_sentinel_target_is_refused_before_any_call() {
        assert_eq!(
            owner_ids(OwnerChange::user(FS_OWNER_UNCHANGED)),
            Err(OwnerError::Invalid)
        );
    }

    #[test]
    fn validate_owner_accepts_real_ids_and_refuses_the_sentinel() {
        assert_eq!(validate_owner(OwnerChange::default()), Ok(()));
        assert_eq!(validate_owner(OwnerChange::user(0)), Ok(()));
        assert_eq!(validate_owner(OwnerChange::group(1000)), Ok(()));
        assert_eq!(
            validate_owner(OwnerChange {
                uid: Some(1),
                gid: Some(2)
            }),
            Ok(())
        );
        assert_eq!(
            validate_owner(OwnerChange::user(FS_OWNER_UNCHANGED)),
            Err(OwnerError::Invalid)
        );
        assert_eq!(
            validate_owner(OwnerChange::group(FS_OWNER_UNCHANGED)),
            Err(OwnerError::Invalid)
        );
    }

    #[test]
    fn owner_change_constructors_and_is_empty() {
        assert_eq!(OwnerChange::user(5).uid, Some(5));
        assert_eq!(OwnerChange::user(5).gid, None);
        assert_eq!(OwnerChange::group(9).gid, Some(9));
        assert_eq!(OwnerChange::group(9).uid, None);
        assert!(OwnerChange::default().is_empty());
        assert!(!OwnerChange::user(0).is_empty());
    }

    #[test]
    fn every_owner_error_has_a_nonempty_message() {
        for err in [
            OwnerError::Invalid,
            OwnerError::Refused(Errno::PermissionDenied),
        ] {
            assert!(!err.message().is_empty());
        }
    }
}

// --- FM6a: activating an entry (descend / launch a bundle / open a file) --

use crate::activate::{Activation, BundleIntent};

/// A file activated is handed on with the filetype its listing found
/// recorded for it, and one recorded as a disc image is mounted.
#[test]
fn a_recorded_filetype_rides_with_the_file_it_types() {
    let mut dirs = BTreeMap::new();
    dirs.insert(
        "/".to_string(),
        encoded_stream(&[
            (b"Floppy", FileKind::Regular),
            (b"ReadMe", FileKind::Regular),
        ]),
    );
    let source = VfsDirectorySource::new(
        move |path: &str| dirs.get(path).cloned().ok_or(Errno::NotFound),
        RecordedTypes::holding(&[("Floppy", 0xFCE), ("ReadMe", 0xFFF)]),
    );
    let mut browser = Browser::open_root(source).expect("root");
    browser.select(0).expect("select Floppy");
    assert_eq!(
        browser.activate_selected(BundleIntent::Browse),
        Ok(Activation::MountImage {
            path: "/Floppy".to_string()
        })
    );
    browser.select(1).expect("select ReadMe");
    assert_eq!(
        browser.activate_selected(BundleIntent::Browse),
        Ok(Activation::OpenFile {
            path: "/ReadMe".to_string(),
            recorded: Filetype::new(0xFFF),
        })
    );
}

/// A tree source whose root holds a plain subdirectory, an application
/// bundle, and a regular file — the three activation kinds side by side.
fn activation_source() -> VfsDirectorySource<impl FnMut(&str) -> Result<Vec<u8>, Errno>, ListingOnly>
{
    let mut dirs = BTreeMap::new();
    dirs.insert(
        "/".to_string(),
        encoded_stream(&[
            (b"Docs", FileKind::Directory),
            (b"Editor.app", FileKind::Directory),
            (b"notes.txt", FileKind::Regular),
        ]),
    );
    dirs.insert("/Docs".to_string(), encoded_stream(&[]));
    // A bundle is a real directory on disk, so the browse-intent activation
    // has something to list.
    dirs.insert(
        "/Editor.app".to_string(),
        encoded_stream(&[(b"AppInfo", FileKind::Regular), (b"Run", FileKind::Regular)]),
    );
    tree_source(dirs)
}

/// A hand-off deselects the entry it handed while that entry, by its path and
/// node, is still the one chosen, and leaves any other selection alone.
#[test]
fn a_hand_off_deselects_only_the_entry_still_chosen_alone() {
    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(2).expect("select notes.txt");
    let handed = browser
        .listed_selection()
        .pop()
        .expect("notes.txt as listed");
    assert!(browser.deselect_handed(&handed));
    assert!(browser.selection().is_empty());
    assert!(
        !browser.deselect_handed(&handed),
        "nothing is chosen any more"
    );

    browser.select(0).expect("then Docs");
    assert!(!browser.deselect_handed(&handed), "chosen again since");
    assert_eq!(browser.chosen_index(), Some(0));

    browser.select(2).expect("notes.txt again");
    browser.toggle_selection(0).expect("and Docs");
    assert!(
        !browser.deselect_handed(&handed),
        "grown into several since"
    );
    assert_eq!(browser.selection().len(), 2);

    browser.select(2).expect("notes.txt alone");
    let replaced = Listed {
        id: node(9),
        ..handed.clone()
    };
    assert!(
        !browser.deselect_handed(&replaced),
        "another node under the name"
    );
    assert_eq!(browser.chosen_index(), Some(2));
}

/// A hand-off made before the window moved elsewhere leaves the selection
/// there alone.
#[test]
fn a_hand_off_leaves_a_folder_moved_to_alone() {
    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(1).expect("select Editor.app");
    let handed = browser
        .listed_selection()
        .pop()
        .expect("Editor.app as listed");
    assert_eq!(
        browser.activate_selected(BundleIntent::Browse),
        Ok(Activation::Descended)
    );
    browser.select(0).expect("select AppInfo");
    assert!(!browser.deselect_handed(&handed));
    assert_eq!(browser.chosen_name(), Some("AppInfo"));
}

#[test]
fn activating_a_directory_descends_into_it() {
    let mut browser = Browser::open_root(activation_source()).expect("root");
    // Default order: the directory first, then the bundle and the file.
    assert_eq!(
        browser.activate_selected(BundleIntent::Launch),
        Err(BrowseError::NoSuchEntry),
        "nothing is chosen until the user picks it"
    );
    browser.select(0).expect("select Docs");
    assert_eq!(focused(&browser).map(Entry::name), Some("Docs"));
    assert_eq!(
        browser.activate_selected(BundleIntent::Launch),
        Ok(Activation::Descended)
    );
    // The engine performed the navigation itself: the listing changed.
    assert_eq!(browser.path().as_deref(), Some("/Docs"));
    assert!(browser.can_go_up());
}

#[test]
fn activating_a_bundle_names_it_for_launch_without_descending() {
    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(1).expect("select Editor.app");
    assert_eq!(focused(&browser).map(Entry::name), Some("Editor.app"));
    // A bundle is a sealed unit: the engine names it for the launcher and does
    // not descend — the browser stays exactly where it was.
    assert_eq!(
        browser.activate_selected(BundleIntent::Launch),
        Ok(Activation::LaunchBundle {
            path: "/Editor.app".to_string()
        })
    );
    assert!(!browser.can_go_up());
    assert_eq!(focused(&browser).map(Entry::name), Some("Editor.app"));
}

#[test]
fn browsing_a_bundle_descends_into_it_instead_of_launching_it() {
    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(1).expect("select Editor.app");
    // Shift-activation: a bundle is also a directory, and this is the gesture
    // that says which the user meant.
    assert_eq!(
        browser.activate_selected(BundleIntent::Browse),
        Ok(Activation::Descended)
    );
    assert_eq!(browser.path().as_deref(), Some("/Editor.app"));
    assert!(browser.can_go_up());
    // What is inside a bundle is what the user asked to see.
    let inside: Vec<&str> = browser.entries().iter().map(Entry::name).collect();
    assert_eq!(inside, ["AppInfo", "Run"]);
}

#[test]
fn the_browse_intent_changes_nothing_for_a_directory_or_a_file() {
    // Only a bundle and a RISC OS application are ambiguous; every other kind
    // activates the same way whether or not the modifier was held.
    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(0).expect("select Docs");
    assert_eq!(
        browser.activate_selected(BundleIntent::Browse),
        Ok(Activation::Descended)
    );
    assert_eq!(browser.path().as_deref(), Some("/Docs"));

    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(2).expect("select notes.txt");
    assert_eq!(
        browser.activate_selected(BundleIntent::Browse),
        Ok(Activation::OpenFile {
            path: "/notes.txt".to_string(),
            recorded: None,
        })
    );
    assert!(!browser.can_go_up());
}

#[test]
fn a_disk_image_of_any_kind_is_activated_as_a_mount() {
    let mut dirs = BTreeMap::new();
    dirs.insert(
        "/".to_string(),
        encoded_stream(&[
            (b"Lemmings.adf", FileKind::Regular),
            (b"install.iso", FileKind::Regular),
            (b"notes.txt", FileKind::Regular),
            (b"Work.hdf", FileKind::Regular),
        ]),
    );
    let mut browser = Browser::open_root(tree_source(dirs)).expect("root");
    let mut activated = |name: &str| {
        let at = browser
            .entries()
            .iter()
            .position(|entry| entry.name() == name)
            .expect("listed");
        browser.activate_index(at, BundleIntent::Launch)
    };
    for name in ["Lemmings.adf", "install.iso", "Work.hdf"] {
        assert_eq!(
            activated(name),
            Ok(Activation::MountImage {
                path: alloc::format!("/{name}")
            }),
            "{name}"
        );
    }
    assert_eq!(
        activated("notes.txt"),
        Ok(Activation::OpenFile {
            path: "/notes.txt".to_string(),
            recorded: None,
        })
    );
}

#[test]
fn browsing_an_unreadable_bundle_fails_closed_and_stays_put() {
    let mut dirs = BTreeMap::new();
    dirs.insert(
        "/".to_string(),
        encoded_stream(&[(b"Sealed.app", FileKind::Directory)]),
    );
    // `/Sealed.app` is deliberately absent from the tree, so listing it fails.
    let mut browser = Browser::open_root(tree_source(dirs)).expect("root");
    browser.select(0).expect("select Sealed.app");
    assert!(matches!(
        browser.activate_selected(BundleIntent::Browse),
        Err(BrowseError::Source(_))
    ));
    assert_eq!(browser.path().as_deref(), Some("/"));
    assert_eq!(focused(&browser).map(Entry::name), Some("Sealed.app"));
}

#[test]
fn activating_a_file_names_it_for_open_without_descending() {
    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(2).expect("select notes.txt");
    assert_eq!(
        browser.activate_selected(BundleIntent::Launch),
        Ok(Activation::OpenFile {
            path: "/notes.txt".to_string(),
            recorded: None,
        })
    );
    assert!(!browser.can_go_up());
    assert_eq!(focused(&browser).map(Entry::name), Some("notes.txt"));
}

#[test]
fn activate_index_spells_a_nested_target_path() {
    let mut dirs = BTreeMap::new();
    dirs.insert(
        "/".to_string(),
        encoded_stream(&[(b"System", FileKind::Directory)]),
    );
    dirs.insert(
        "/System".to_string(),
        encoded_stream(&[(b"motd.txt", FileKind::Regular)]),
    );
    let mut browser = Browser::open_root(tree_source(dirs)).expect("root");
    browser.open_index(0).expect("enter /System");
    // The named target is spelled through the one shared path spelling, so it
    // reflects the current directory, not just the leaf name.
    assert_eq!(
        browser.activate_index(0, BundleIntent::Launch),
        Ok(Activation::OpenFile {
            path: "/System/motd.txt".to_string(),
            recorded: None,
        })
    );
}

#[test]
fn activating_with_no_selection_is_refused() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    // Descend into the empty /System/Fonts, which has no selection.
    browser.open_index(2).expect("enter System");
    browser.open_index(0).expect("enter the empty Fonts");
    assert_eq!(focused(&browser).map(Entry::name), None);
    assert_eq!(
        browser.activate_selected(BundleIntent::Launch),
        Err(BrowseError::NoSuchEntry)
    );
}

#[test]
fn activating_an_out_of_range_index_is_refused() {
    let mut browser = Browser::open_root(activation_source()).expect("root");
    assert_eq!(
        browser.activate_index(99, BundleIntent::Launch),
        Err(BrowseError::NoSuchEntry)
    );
    // The browser is untouched by the refused activation.
    assert!(!browser.can_go_up());
}

#[test]
fn activating_an_unreadable_directory_fails_closed_and_stays_put() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.open_index(2).expect("enter System");
    // /System/Security exists but is capability-gated (unreadable).
    let names_before: Vec<String> = names(&browser).iter().map(ToString::to_string).collect();
    let security = browser
        .entries()
        .iter()
        .position(|e| e.name() == "Security")
        .expect("Security is listed");
    assert_eq!(
        browser.activate_index(security, BundleIntent::Launch),
        Err(BrowseError::Source(Errno::PermissionDenied))
    );
    // The descent failed before any state changed: the browser is still on
    // /System, showing the same entries.
    assert_eq!(browser.path().as_deref(), Some("/System"));
    assert_eq!(names(&browser), names_before);
}

// --- open_with: the "Open With…" type→bundle association model (FM6b) ---

use crate::open_with::{applications_for, AppAssociation};

/// The association model derives a file's type through the shared registry, so
/// the type a bundle is matched against is exactly the one the tile draws
/// (the registry's own mapping is proven in `media_tests.rs`).
#[test]
fn the_offered_type_is_the_registry_type() {
    for (name, media) in [
        ("notes.txt", MediaType::TextPlain),
        ("README.md", MediaType::TextMarkdown),
        ("data.json", MediaType::Json),
        ("photo.png", MediaType::ImagePng),
        ("tool.rxe", MediaType::TairixRxe),
    ] {
        let claimant = AppAssociation::new(
            "claimant",
            "/System/Applications/claimant.app",
            vec![media.as_str().to_string()],
        );
        let offered = applications_for(name, None, core::slice::from_ref(&claimant));
        assert_eq!(offered.len(), 1, "{name}");
    }
}

/// A file its name does not type is offered to the applications claiming the
/// type its volume records for it.
#[test]
fn a_recorded_filetype_types_the_file_an_application_is_offered() {
    let text = AppAssociation::new(
        "text",
        "/System/Applications/text.app",
        vec!["text/plain".to_string()],
    );
    let bundles = [text];
    assert_eq!(
        applications_for("ReadMe", Filetype::new(0xFFF), &bundles).len(),
        1
    );
    assert_eq!(
        applications_for("!Boot", Filetype::new(0xFEB), &bundles).len(),
        1,
        "an Obey file is text"
    );
    assert!(applications_for("ReadMe", None, &bundles).is_empty());
    assert!(applications_for("Prog", Filetype::new(0xFFB), &bundles).is_empty());
}

#[test]
fn a_file_the_registry_cannot_type_is_bytes() {
    // An unrecognised extension, no extension at all, and a bare dotfile are
    // each bytes: an application claiming bytes is offered them, and one
    // claiming only text is not.
    let bytes = AppAssociation::new(
        "bytes",
        "/System/Applications/bytes.app",
        vec!["application/octet-stream".to_string()],
    );
    let text = AppAssociation::new(
        "text",
        "/System/Applications/text.app",
        vec!["text/plain".to_string()],
    );
    let bundles = [text, bytes];
    for name in ["mystery.xyz", "Makefile", ".profile", "archive."] {
        let offered = applications_for(name, None, &bundles);
        assert_eq!(offered.len(), 1, "{name}");
        assert_eq!(offered[0].name(), "bytes", "{name}");
    }
    assert!(
        applications_for("", None, &bundles).is_empty(),
        "an empty name names no file"
    );
}

#[test]
fn a_byte_editor_is_offered_every_file_behind_what_claims_it_exactly() {
    let viewer = AppAssociation::new(
        "viewer",
        "/System/Applications/viewer.app",
        vec!["image/png".to_string()],
    );
    let bytes = AppAssociation::new(
        "bytes",
        "/System/Applications/bytes.app",
        vec!["application/octet-stream".to_string()],
    );
    let bundles = [bytes, viewer];
    let offered: Vec<&str> = applications_for("photo.png", None, &bundles)
        .iter()
        .map(|app| app.name())
        .collect();
    assert_eq!(offered, ["viewer", "bytes"], "the exact claim ranks first");
    let program: Vec<&str> = applications_for("Run.rxe", None, &bundles)
        .iter()
        .map(|app| app.name())
        .collect();
    assert_eq!(program, ["bytes"]);
}

#[test]
fn handles_matches_a_declared_type_case_insensitively() {
    let assoc = AppAssociation::new(
        "viewer",
        "/System/Applications/viewer.app",
        vec!["text/plain".to_string(), "text/markdown".to_string()],
    );
    assert!(assoc.handles("text/plain"));
    assert!(assoc.handles("TEXT/PLAIN"));
    assert!(!assoc.handles("image/png"));
    assert_eq!(assoc.name(), "viewer");
    assert_eq!(assoc.bundle_path(), "/System/Applications/viewer.app");
    assert_eq!(assoc.mime_types(), ["text/plain", "text/markdown"]);
}

#[test]
fn only_a_system_bundle_claiming_them_runs_risc_os_applications() {
    let claiming = |path: &str| {
        AppAssociation::new(
            "bridge",
            path,
            vec![MediaType::RiscOsApplication.as_str().to_string()],
        )
    };
    assert!(claiming("/System/Applications/TAIRiXBridge.app").runs_riscos_applications());
    assert!(
        !claiming("/Users/ada/Applications/Bridge.app").runs_riscos_applications(),
        "a claim a user's bundle makes is a display hint"
    );
    assert!(
        !claiming("/System/Applications/../../Users/ada/Applications/Bridge.app")
            .runs_riscos_applications(),
        "nor one a path only spells as a system store"
    );
    let viewer = AppAssociation::new(
        "viewer",
        "/System/Applications/viewer.app",
        vec!["text/plain".to_string()],
    );
    assert!(!viewer.runs_riscos_applications());
}

/// A text viewer, an image viewer, and a "studio" that claims both — the
/// shapes the match / bundle / none cases need.
fn open_with_store() -> Vec<AppAssociation> {
    vec![
        AppAssociation::new(
            "viewer",
            "/System/Applications/viewer.app",
            vec!["text/plain".to_string()],
        ),
        AppAssociation::new(
            "images",
            "/System/Applications/images.app",
            vec!["image/png".to_string(), "image/jpeg".to_string()],
        ),
        AppAssociation::new(
            "studio",
            "/System/Applications/studio.app",
            vec!["text/plain".to_string(), "image/png".to_string()],
        ),
    ]
}

#[test]
fn applications_for_offers_every_bundle_that_claims_the_type_in_order() {
    let bundles = open_with_store();
    // A text file is offered the text viewer and the studio, in enumeration
    // order — never the image-only bundle.
    let names: Vec<&str> = applications_for("notes.txt", None, &bundles)
        .iter()
        .map(|b| b.name())
        .collect();
    assert_eq!(names, ["viewer", "studio"]);
}

#[test]
fn applications_for_offers_a_single_matching_bundle() {
    let bundles = open_with_store();
    let matches = applications_for("scan.jpeg", None, &bundles);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].name(), "images");
    assert_eq!(matches[0].bundle_path(), "/System/Applications/images.app");
}

#[test]
fn applications_for_is_empty_when_no_bundle_claims_a_known_type() {
    let bundles = open_with_store();
    // A recognised type (gzip archive) that no installed bundle handles is an
    // honest "no application" answer, not a fabricated default.
    assert!(applications_for("backup.tgz", None, &bundles).is_empty());
}

#[test]
fn new_offers_each_type_a_writing_application_declares_exactly() {
    use crate::open_with::blank_documents;

    let nouns = |bundles: &[AppAssociation]| -> Vec<&'static str> {
        blank_documents(bundles)
            .iter()
            .map(|document| document.noun())
            .collect()
    };
    let editor = |types: &[&str]| {
        AppAssociation::new(
            "editor",
            "/System/Applications/editor.app",
            types.iter().map(ToString::to_string).collect(),
        )
        .writing_documents()
    };
    // A viewer opens text but makes none.
    assert!(nouns(&open_with_store()).is_empty());
    assert_eq!(nouns(&[editor(&["text/plain"])]), ["Text Document"]);
    // Opening Rust source through the subclass chain is not declaring it.
    assert_eq!(
        nouns(&[editor(&["text/plain"]), editor(&["text/x-rust"])]),
        ["Text Document", "Rust Source File"]
    );
    // An empty file is not a picture, or JSON.
    assert!(nouns(&[editor(&["image/png", "application/json"])]).is_empty());
    // Registry order, once each, however the bundles declare them.
    assert_eq!(
        nouns(&[
            editor(&["TEXT/MARKDOWN", "text/plain"]),
            editor(&["text/plain"]),
        ]),
        ["Text Document", "Markdown Document"]
    );
}

#[test]
fn a_drop_copies_by_default_moves_with_shift_and_refuses_what_moves_nothing() {
    use crate::clipboard::drop_operation;
    use tairix_abi::window_ipc::DropOperation;

    let path = |parts: &[&str]| -> Vec<String> { parts.iter().map(ToString::to_string).collect() };
    let items = [
        listed(&["Users", "ann", "a.txt"]),
        listed(&["Users", "ann", "Work"]),
    ];
    let elsewhere = path(&["Users", "ann", "Desktop"]);
    assert_eq!(
        drop_operation(&items, &elsewhere, false),
        Some(DropOperation::Copy)
    );
    assert_eq!(
        drop_operation(&items, &elsewhere, true),
        Some(DropOperation::Move)
    );
    // Back into the folder they came from moves nothing.
    assert_eq!(
        drop_operation(&items, &path(&["Users", "ann"]), false),
        None
    );
    // A folder into itself, or anywhere inside it, is refused outright.
    assert_eq!(
        drop_operation(&items, &path(&["Users", "ann", "Work"]), false),
        None
    );
    assert_eq!(
        drop_operation(&items, &path(&["Users", "ann", "Work", "Deep"]), true),
        None
    );
    // A sibling whose name only starts like an item's is not inside it.
    assert_eq!(
        drop_operation(&items, &path(&["Users", "ann", "Workshop"]), false),
        Some(DropOperation::Copy)
    );
    // Nothing dragged, and the root, move nothing.
    assert_eq!(drop_operation(&[], &elsewhere, false), None);
    assert_eq!(drop_operation(&[listed(&[])], &elsewhere, false), None);
}

/// A volume dragged out of the storage catalog is linked wherever a file can
/// be made, never copied or moved, and a drag mixing it with other items is
/// refused.
#[test]
fn a_volume_dragged_from_storage_is_linked_never_copied_or_moved() {
    use crate::clipboard::drop_operation;
    use tairix_abi::window_ipc::DropOperation;

    let path = |parts: &[&str]| -> Vec<String> { parts.iter().map(ToString::to_string).collect() };
    let stick = [listed(&["Storage", "USB"])];
    let desktop = path(&["Users", "ann", "Desktop"]);
    for shift in [false, true] {
        assert_eq!(
            drop_operation(&stick, &desktop, shift),
            Some(DropOperation::Link)
        );
    }
    assert_eq!(
        drop_operation(&stick, &path(&["Storage", "Backup", "Links"]), false),
        Some(DropOperation::Link),
        "onto another volume"
    );
    let mixed = [
        listed(&["Storage", "USB"]),
        listed(&["Users", "ann", "a.txt"]),
    ];
    assert_eq!(drop_operation(&mixed, &desktop, false), None);
    for nowhere in [
        path(&["Storage"]),
        path(&[]),
        path(&["Storage", "USB", "Photos"]),
    ] {
        assert_eq!(drop_operation(&stick, &nowhere, false), None, "{nowhere:?}");
    }
}

#[test]
fn a_drop_lands_in_the_folder_under_the_point_or_the_listing_s_own() {
    use crate::chrome::ToolbarBand;
    use crate::render::{drop_folder_at, entry_rect, listing_area};

    let theme = Theme::dark();
    let window = Rect::new(0, 0, 480, 320);
    let band = ToolbarBand::Shown;
    let browser = Browser::open_root(activation_source()).expect("root");
    let at = |index: usize| {
        entry_rect(&browser, Scale::ONE, &theme, window, band, index)
            .expect("the entry shows")
            .center()
    };
    let drop = |point| drop_folder_at(&browser, Scale::ONE, &theme, window, band, point);
    assert_eq!(
        drop(at(0)),
        Some((alloc::vec!["Docs".to_string()], Some(0))),
        "a folder takes the drop itself"
    );
    assert_eq!(
        drop(at(1)),
        Some((Vec::new(), None)),
        "a bundle is no folder to drop in"
    );
    assert_eq!(drop(at(2)), Some((Vec::new(), None)), "nor is a file");
    let area = listing_area(&browser, Scale::ONE, &theme, window, band);
    assert_eq!(
        drop(Point::new(area.left() + 4, area.bottom() - 2)),
        Some((Vec::new(), None)),
        "the ground below the entries is the listing's own folder"
    );
    assert_eq!(
        drop(Point::new(area.left() + 4, area.top() - 1)),
        None,
        "the toolbar takes none"
    );
}

#[test]
fn a_drop_mark_lights_one_listed_entry_until_the_listing_changes() {
    let mut browser = Browser::open_root(activation_source()).expect("root");
    assert_eq!(browser.set_drop_mark(Some(9)), None);
    assert_eq!(
        browser.drop_mark(),
        None,
        "an index past the listing lights nothing"
    );
    assert_eq!(browser.set_drop_mark(Some(0)), None);
    assert_eq!(browser.set_drop_mark(Some(0)), Some(0));
    assert_eq!(browser.drop_mark(), Some(0));
    browser.set_sort_mode(browser.sort_mode().next());
    assert_eq!(browser.drop_mark(), None, "a reorder puts it out");
    browser.set_drop_mark(Some(1));
    browser.refresh().expect("relisted");
    assert_eq!(browser.drop_mark(), None, "a relist puts it out");
}

#[test]
fn applications_for_is_empty_for_an_unrecognised_type() {
    let bundles = open_with_store();
    // The file's type cannot be derived, so nothing is offered even though
    // bundles exist.
    assert!(applications_for("mystery.xyz", None, &bundles).is_empty());
    assert!(applications_for("Makefile", None, &bundles).is_empty());
}

/// An application declaring only the broad `text/plain` type — a plain text
/// editor, the case the subclass chain exists for.
fn plain_text_editor() -> AppAssociation {
    AppAssociation::new(
        "editor",
        "/System/Applications/editor.app",
        vec!["text/plain".to_string()],
    )
}

#[test]
fn a_generic_text_application_opens_a_specific_text_file() {
    let bundles = [plain_text_editor()];
    for name in [
        "notes.txt",
        "main.rs",
        "install.sh",
        "parse.c",
        "parse.h",
        "README.md",
        "rows.csv",
        "data.json",
        "deploy.yaml",
        "layout.xml",
        "index.html",
        "Main.java",
        "logo.svg",
    ] {
        let offered = applications_for(name, None, &bundles);
        assert_eq!(offered.len(), 1, "{name}");
        assert_eq!(offered[0].name(), "editor", "{name}");
    }
}

#[test]
fn a_generic_text_application_is_not_offered_for_binary_content() {
    // The chain widens a type, it does not open everything: nothing binary
    // subclasses plain text.
    let bundles = [plain_text_editor()];
    for name in [
        "photo.png",
        "release.zip",
        "manual.pdf",
        "tool.rxe",
        "tile.spr",
    ] {
        assert!(applications_for(name, None, &bundles).is_empty(), "{name}");
    }
}

#[test]
fn a_specific_declaration_outranks_a_generic_one() {
    // The generic editor is enumerated first, so only specificity ranking can
    // put the Rust application ahead of it.
    let bundles = [
        plain_text_editor(),
        AppAssociation::new(
            "rustide",
            "/System/Applications/rustide.app",
            vec!["text/x-rust".to_string()],
        ),
    ];
    let offered: Vec<&str> = applications_for("main.rs", None, &bundles)
        .iter()
        .map(|b| b.name())
        .collect();
    assert_eq!(offered, ["rustide", "editor"]);
    // A file the specific application does not claim leaves the answer alone.
    let offered: Vec<&str> = applications_for("notes.txt", None, &bundles)
        .iter()
        .map(|b| b.name())
        .collect();
    assert_eq!(offered, ["editor"]);
}

#[test]
fn a_two_step_chain_ranks_each_ancestor_in_turn() {
    // An SVG is XML and XML is text, so all three are offered — nearest claim
    // first, whatever order the store enumerated them in.
    let bundles = [
        plain_text_editor(),
        AppAssociation::new(
            "xmltool",
            "/System/Applications/xmltool.app",
            vec!["application/xml".to_string()],
        ),
        AppAssociation::new(
            "draw",
            "/System/Applications/draw.app",
            vec!["image/svg+xml".to_string()],
        ),
    ];
    let offered: Vec<&str> = applications_for("logo.svg", None, &bundles)
        .iter()
        .map(|b| b.name())
        .collect();
    assert_eq!(offered, ["draw", "xmltool", "editor"]);
}

#[test]
fn a_bundle_claiming_both_a_type_and_its_ancestor_is_offered_once() {
    let bundles = [
        AppAssociation::new(
            "studio",
            "/System/Applications/studio.app",
            vec!["text/plain".to_string(), "text/x-rust".to_string()],
        ),
        plain_text_editor(),
    ];
    let offered: Vec<&str> = applications_for("main.rs", None, &bundles)
        .iter()
        .map(|b| b.name())
        .collect();
    assert_eq!(offered, ["studio", "editor"]);
}

/// Build a well-formed `AppInfo` wire image — the neutral shared header, then
/// the MIME table these tests are actually about.
///
/// The signature is left zero: [`association_of`](crate::open_with::association_of)
/// reads the declared types as a display hint and never verifies one (the
/// signed load gate does that at launch), so an unsigned fixture exercises
/// exactly the decode. The header is an application's.
fn build_appinfo(name: &str, icon: Option<&str>, mimes: &[&str]) -> Vec<u8> {
    use tairix_abi::{manifest_header, MIME_ENTRY_LEN, MIME_TYPE_MAX};

    let mut header = manifest_header("os.tairix.fixture", name);
    if let Some(icon) = icon {
        header.library_icon_len = u8::try_from(icon.len()).expect("icon fits");
        header.library_icon[..icon.len()].copy_from_slice(icon.as_bytes());
    }
    header.mime_count = u16::try_from(mimes.len()).expect("mime count fits");
    let mut bytes = header.to_le_bytes().to_vec();
    for mime in mimes {
        let mut entry = [0u8; MIME_ENTRY_LEN];
        assert!(mime.len() <= MIME_TYPE_MAX);
        entry[0] = u8::try_from(mime.len()).expect("mime fits");
        entry[1..=mime.len()].copy_from_slice(mime.as_bytes());
        bytes.extend_from_slice(&entry);
    }
    bytes
}

/// `bytes` re-signed — in the fixture's sense — as declaring `kind`.
fn of_kind(mut bytes: Vec<u8>, kind: tairix_abi::ProgramKind) -> Vec<u8> {
    let mut header = tairix_abi::AppInfoHeader::from_bytes(&bytes).expect("decodes");
    header.kind = kind.to_wire();
    bytes[..tairix_abi::AppInfoHeader::WIRE_LEN].copy_from_slice(&header.to_le_bytes());
    bytes
}

/// Decode `bytes` and build the association for the bundle at `path`, the way
/// the shared store walk hands a bundle over.
fn association(path: &str, bytes: &[u8]) -> Option<crate::open_with::AppAssociation> {
    let header = tairix_abi::AppInfoHeader::from_bytes(bytes).ok()?;
    crate::open_with::association_of(&tairix_appstore::Bundle {
        path,
        root: 0,
        header: &header,
        manifest: bytes,
    })
}

#[test]
fn an_association_reads_the_bundle_name_and_its_declared_types() {
    let bytes = build_appinfo("viewer", None, &["text/plain", "text/markdown"]);
    let assoc = association("/System/Applications/viewer.app", &bytes).expect("decodes");
    assert_eq!(assoc.name(), "viewer");
    assert_eq!(assoc.bundle_path(), "/System/Applications/viewer.app");
    assert_eq!(assoc.mime_types(), ["text/plain", "text/markdown"]);
    // It composes with the matcher exactly as the mock store does.
    assert!(
        applications_for("notes.txt", None, core::slice::from_ref(&assoc))
            .iter()
            .any(|b| b.name() == "viewer")
    );
}

#[test]
fn an_editor_s_signed_claim_to_edit_reaches_its_association_and_candidate() {
    let viewer = association(
        "/System/Applications/view.app",
        &build_appinfo("view", None, &["text/plain"]),
    )
    .expect("decodes");
    assert!(
        !viewer.writes_documents(),
        "a manifest that says nothing edits nothing"
    );
    let mut bytes = build_appinfo("TextEdit", None, &["text/plain"]);
    let mut header = tairix_abi::AppInfoHeader::from_bytes(&bytes).expect("decodes");
    header.flags |= tairix_abi::APPINFO_FLAG_DOCUMENT_WRITE;
    bytes[..tairix_abi::AppInfoHeader::WIRE_LEN].copy_from_slice(&header.to_le_bytes());
    let editor = association("/System/Applications/TextEdit.app", &bytes).expect("decodes");
    assert!(editor.writes_documents());
    assert!(crate::open_with::OpenWithCandidate::of(&editor).writes_documents());
    assert!(!crate::open_with::OpenWithCandidate::of(&viewer).writes_documents());
}

#[test]
fn an_association_carries_the_documents_folder_its_manifest_names() {
    let bytes = build_appinfo("viewer", None, &[]);
    let plain = association("/System/Applications/viewer.app", &bytes).expect("decodes");
    assert_eq!(plain.documents_folder(), None);
    let mut header = tairix_abi::AppInfoHeader::from_bytes(&bytes).expect("decodes");
    header.documents_folder_len = 10;
    header.documents_folder[..10].copy_from_slice(b"Open Micro");
    let mut bytes = bytes;
    bytes[..tairix_abi::AppInfoHeader::WIRE_LEN].copy_from_slice(&header.to_le_bytes());
    let micro = association("/System/Applications/OpenMicro.app", &bytes).expect("decodes");
    assert_eq!(micro.documents_folder(), Some("Open Micro"));
}

#[test]
fn a_bundle_that_declares_no_types_is_never_an_open_with_candidate() {
    // A pure command declares no associations: it decodes to an empty MIME
    // set (never an error) and is simply never an "open with" candidate.
    let bytes = of_kind(
        build_appinfo("printf", None, &[]),
        tairix_abi::ProgramKind::Command,
    );
    let assoc = association("/System/Commands/printf.app", &bytes).expect("decodes");
    assert!(assoc.mime_types().is_empty());
    assert!(applications_for("notes.txt", None, core::slice::from_ref(&assoc)).is_empty());
}

#[test]
fn an_association_fails_closed_on_a_mime_table_the_body_does_not_carry() {
    let mut bytes = build_appinfo("viewer", None, &["text/plain"]);
    let short = bytes.len() - 4;
    bytes.truncate(short);
    assert!(
        tairix_abi::AppInfoHeader::from_bytes(&bytes).is_ok(),
        "the header still decodes"
    );
    assert!(
        association("/x.app", &bytes).is_none(),
        "a header claiming an entry the body does not hold is skipped, never guessed"
    );
}

/// Program stores laid out in memory, as the store walk reads them: each
/// folder's listing and each bundle's manifest.
#[derive(Default)]
struct Stores {
    dirs: BTreeMap<String, Vec<tairix_appstore::DirEntry>>,
    manifests: BTreeMap<String, Vec<u8>>,
}

impl Stores {
    /// Plant a bundle of `kind` declaring `mimes` at the absolute `path`, with
    /// every folder above it listing the next.
    fn plant(&mut self, path: &str, kind: tairix_abi::ProgramKind, mimes: &[&str]) -> &mut Self {
        let mut dir = String::new();
        for part in path.trim_start_matches('/').split('/') {
            let parent = if dir.is_empty() { "/" } else { dir.as_str() };
            let listing = self.dirs.entry(parent.to_string()).or_default();
            if !listing.iter().any(|entry| entry.name == part) {
                listing.push(tairix_appstore::DirEntry {
                    name: part.to_string(),
                    directory: true,
                });
            }
            dir.push('/');
            dir.push_str(part);
        }
        self.manifests.insert(
            path.to_string(),
            of_kind(build_appinfo("fixture", None, mimes), kind),
        );
        self
    }

    /// The open-with table a walk of `roots` builds.
    fn table<S: AsRef<str>>(&self, roots: &[S]) -> Vec<AppAssociation> {
        let mut table = Vec::new();
        tairix_appstore::walk(self, roots, |bundle| {
            table.extend(crate::open_with::association_of(&bundle));
            tairix_appstore::Verdict::Accepted
        })
        .expect("the walk completes");
        table
    }
}

impl tairix_appstore::StoreReader for Stores {
    fn list_dir(&self, path: &str) -> Result<Option<Vec<tairix_appstore::DirEntry>>, Errno> {
        Ok(self.dirs.get(path).cloned())
    }

    fn read_appinfo(&self, bundle: &str) -> Result<Option<Vec<u8>>, Errno> {
        Ok(self.manifests.get(bundle).cloned())
    }
}

#[test]
fn only_a_program_a_user_starts_from_where_it_may_run_opens_documents() {
    use tairix_abi::ProgramKind::{Application, Command, Component, Screensaver, Service};
    use tairix_abi::{
        SYSTEM_APPLICATION_STORE, SYSTEM_COMMAND_STORE, SYSTEM_COMPONENT_STORE,
        SYSTEM_SCREENSAVER_STORE, SYSTEM_SERVICE_STORE,
    };

    let home = Some("/Users/ada");
    let users = tairix_appstore::user_roots(home);
    let saver = &tairix_appstore::saver_roots(home)[1];
    let opens = |store: &str, kind| {
        let bytes = of_kind(build_appinfo("fixture", None, &["text/plain"]), kind);
        association(&format!("{store}/fixture.app"), &bytes).is_some()
    };
    assert!(opens(SYSTEM_APPLICATION_STORE, Application));
    assert!(opens(SYSTEM_COMMAND_STORE, Command));
    assert!(opens(&users[0], Command));
    assert!(opens(&users[1], Application));
    assert!(
        opens(&users[0], Application),
        "a user's stores hold either kind"
    );
    for (store, kind) in [
        (SYSTEM_SERVICE_STORE, Service),
        (SYSTEM_COMPONENT_STORE, Component),
        (SYSTEM_SCREENSAVER_STORE, Screensaver),
        (saver.as_str(), Screensaver),
    ] {
        assert!(
            !opens(store, kind),
            "the system starts a {kind:?}, never with a document"
        );
    }
    assert!(
        !opens(SYSTEM_COMMAND_STORE, Application),
        "the load gate refuses an application in the command store"
    );
    assert!(
        !opens(&users[1], Screensaver),
        "a screensaver runs only from a screensaver store"
    );
}

#[test]
fn the_desktop_s_walk_and_the_file_manager_s_offer_one_table_in_store_precedence() {
    use tairix_abi::ProgramKind::{Application, Command, Component, Screensaver, Service};

    let home = Some("/Users/ada");
    let [commands, applications] = tairix_appstore::MACHINE_ROOTS;
    let users = tairix_appstore::user_roots(home);
    let nested = format!("{applications}/Utilities/view.app");
    let mut stores = Stores::default();
    stores
        .plant(
            &format!("{}/edit.app", users[1]),
            Application,
            &["text/plain"],
        )
        .plant(&format!("{}/more.app", users[0]), Command, &["text/plain"])
        .plant(&nested, Application, &["text/plain"])
        .plant(&format!("{commands}/vim.app"), Command, &["text/plain"]);
    for (kind, store) in [
        (Service, tairix_abi::SYSTEM_SERVICE_STORE),
        (Component, tairix_abi::SYSTEM_COMPONENT_STORE),
        (Screensaver, tairix_abi::SYSTEM_SCREENSAVER_STORE),
    ] {
        stores.plant(&format!("{store}/started.app"), kind, &["text/plain"]);
    }

    let desktop = stores.table(&tairix_appstore::identity_roots(home));
    let files = stores.table(&tairix_appstore::store_roots(home));
    assert_eq!(desktop, files, "both surfaces offer one table");
    let offered: Vec<&str> = applications_for("notes.txt", None, &files)
        .iter()
        .map(|app| app.bundle_path())
        .collect();
    assert_eq!(
        offered,
        [
            format!("{commands}/vim.app"),
            nested,
            format!("{}/more.app", users[0]),
            format!("{}/edit.app", users[1]),
        ],
        "a nested system bundle outranks the user's own at one specificity"
    );
}

#[test]
fn opens_is_the_one_matching_rule_open_with_applies() {
    let editor = AppAssociation::new(
        "editor",
        "/System/Applications/editor.app",
        vec!["TEXT/Plain".to_string()],
    );
    assert!(
        editor.opens("main.rs", None),
        "Rust source is text, and a declaration matches however it is cased"
    );
    assert!(editor.opens("ReadMe", Filetype::new(0xFFF)));
    assert!(!editor.opens("scan.jpeg", None));
    assert!(!editor.opens("", None), "an empty name names no file");
    for name in ["main.rs", "notes.txt", "scan.jpeg", "backup.tgz", ""] {
        assert_eq!(
            editor.opens(name, None),
            !applications_for(name, None, core::slice::from_ref(&editor)).is_empty(),
            "{name}"
        );
    }
}

/// One record a test's surface made: its id, message and fields.
type Record = (u32, String, Vec<(String, String)>);

/// Every record a test's surface made.
#[derive(Default)]
struct Records(core::cell::RefCell<Vec<Record>>);

impl tairix_log::Sink for Records {
    fn write_event(&self, event: &tairix_log::Event<'_>) {
        let fields = event
            .fields
            .iter()
            .map(|field| {
                let value = match field.value {
                    tairix_log::FieldValue::Str(text) => text.to_string(),
                    other => format!("{other:?}"),
                };
                (field.key.to_string(), value)
            })
            .collect();
        self.0
            .borrow_mut()
            .push((event.id.0, event.message.to_string(), fields));
    }
}

#[test]
fn an_open_records_the_application_and_access_and_never_the_document_s_name() {
    use crate::open_with::{
        note_handed, Unclaimed, DOCUMENT_HANDED, DOCUMENT_HANDED_MESSAGE, DOCUMENT_UNCLAIMED,
        DOCUMENT_UNCLAIMED_MESSAGE,
    };

    let records = Records::default();
    note_handed(&records, "/System/Applications/TextEdit.app", true);
    note_handed(&records, "/System/Applications/View.app", false);
    let unclaimed = Unclaimed::of("backup.tgz", None);
    unclaimed.note(&records);
    let pair = |key: &str, value: &str| (key.to_string(), value.to_string());
    assert_eq!(
        *records.0.borrow(),
        [
            (
                DOCUMENT_HANDED.0,
                DOCUMENT_HANDED_MESSAGE.to_string(),
                vec![
                    pair("application", "/System/Applications/TextEdit.app"),
                    pair("access", "write"),
                ],
            ),
            (
                DOCUMENT_HANDED.0,
                DOCUMENT_HANDED_MESSAGE.to_string(),
                vec![
                    pair("application", "/System/Applications/View.app"),
                    pair("access", "read"),
                ],
            ),
            (
                DOCUMENT_UNCLAIMED.0,
                DOCUMENT_UNCLAIMED_MESSAGE.to_string(),
                vec![pair("type", unclaimed.media().as_str())],
            ),
        ]
    );
    assert_ne!(unclaimed.media(), MediaType::ApplicationOctetStream);
}

/// A RISC OS application folder handed over is recorded under its own event,
/// since what it delegates is the whole folder rather than one document.
#[test]
fn an_application_folder_handed_over_is_recorded_as_one() {
    use crate::open_with::{
        note_application_handed, APPLICATION_HANDED, APPLICATION_HANDED_MESSAGE, DOCUMENT_HANDED,
    };

    let records = Records::default();
    note_application_handed(&records, "/System/Applications/TAIRiXBridge.app", true);
    assert_ne!(APPLICATION_HANDED, DOCUMENT_HANDED);
    let pair = |key: &str, value: &str| (key.to_string(), value.to_string());
    assert_eq!(
        *records.0.borrow(),
        [(
            APPLICATION_HANDED.0,
            APPLICATION_HANDED_MESSAGE.to_string(),
            vec![
                pair("application", "/System/Applications/TAIRiXBridge.app"),
                pair("access", "write"),
            ],
        )]
    );
}

/// A source that records every folder it is asked to list.
struct RecordingSource(
    BTreeMap<String, Vec<Entry>>,
    alloc::rc::Rc<core::cell::RefCell<Vec<String>>>,
);

impl DirectorySource for RecordingSource {
    fn list(&mut self, components: &[String]) -> Result<Listing, Errno> {
        let path = key(components);
        self.1.borrow_mut().push(path.clone());
        self.0
            .get(&path)
            .cloned()
            .map(Listing::Ready)
            .ok_or(Errno::NotFound)
    }
}

#[test]
fn listing_and_browsing_launch_and_open_nothing() {
    let bundle = |name: &str| Entry::new(name, EntryKind::Bundle, 0, Time64::UNIX_EPOCH);
    let mut tree = BTreeMap::new();
    tree.insert(
        "/".to_string(),
        vec![
            Entry::directory("Projects"),
            Entry::directory("!Edit"),
            bundle("Chess.app"),
            Entry::file("notes.txt"),
            Entry::file("disc.adf"),
        ],
    );
    tree.insert(
        "/Projects".to_string(),
        vec![Entry::file("main.rs"), bundle("Tool.app")],
    );
    tree.insert(
        "/!Edit".to_string(),
        vec![
            Entry::file("!Boot"),
            Entry::file("!Run"),
            Entry::file("!Sprites"),
        ],
    );
    tree.insert(
        "/Chess.app".to_string(),
        vec![Entry::file("AppInfo"), Entry::file("Run")],
    );
    let folders: BTreeSet<String> = tree.keys().cloned().collect();
    let asked = alloc::rc::Rc::default();
    let mut browser =
        Browser::open_root(RecordingSource(tree, alloc::rc::Rc::clone(&asked))).expect("lists");

    for mode in [
        SortMode {
            key: SortKey::Size,
            direction: SortDirection::Descending,
            ..SortMode::default_order()
        },
        SortMode {
            key: SortKey::Kind,
            ..SortMode::default_order()
        },
        SortMode::default_order(),
    ] {
        browser.set_sort_mode(mode);
    }
    browser.select_all();
    browser.select_previous();
    browser.select_next();
    browser.refresh().expect("relists");
    // Into every folder and back: a folder, a RISC OS application folder and
    // a bundle browsed rather than run are all descended into.
    for name in ["Projects", "!Edit", "Chess.app"] {
        let index = names_of(&browser)
            .iter()
            .position(|shown| shown == name)
            .expect(name);
        let intent = if name == "Projects" {
            BundleIntent::Launch
        } else {
            BundleIntent::Browse
        };
        assert_eq!(
            browser.activate_index(index, intent),
            Ok(Activation::Descended),
            "{name}"
        );
        for index in 0..browser.entries().len() {
            browser.select(index).expect("selects");
        }
        assert_eq!(browser.go_up(), Ok(true));
    }
    let listed: BTreeSet<String> = asked.borrow().iter().cloned().collect();
    assert_eq!(
        listed, folders,
        "only folders were ever read, and each one asked about"
    );

    // Only activating a program or a document names one.
    let at = |browser: &Browser<RecordingSource>, name: &str| {
        names_of(browser)
            .iter()
            .position(|shown| shown == name)
            .expect(name)
    };
    assert!(matches!(
        browser.activate_index(at(&browser, "Chess.app"), BundleIntent::Launch),
        Ok(Activation::LaunchBundle { .. })
    ));
    assert!(matches!(
        browser.activate_index(at(&browser, "notes.txt"), BundleIntent::Launch),
        Ok(Activation::OpenFile { .. })
    ));
    assert_eq!(
        browser.activate_index(at(&browser, "!Edit"), BundleIntent::Launch),
        Ok(Activation::LaunchRiscOsApplication {
            path: "/!Edit".to_string()
        }),
        "the application named, nothing in it read"
    );
    let listed: BTreeSet<String> = asked.borrow().iter().cloned().collect();
    assert_eq!(listed, folders, "naming a launch reads nothing more");
}

#[test]
fn a_link_to_a_risc_os_application_launches_it_where_it_lies() {
    let mut tree = BTreeMap::new();
    tree.insert(
        "/".to_string(),
        vec![Entry::new(
            "Edit",
            EntryKind::Link(LinkTarget::Directory),
            0,
            Time64::UNIX_EPOCH,
        )
        .with_target("Apps/!Edit")],
    );
    let mut browser =
        Browser::open_root(RecordingSource(tree, alloc::rc::Rc::default())).expect("lists");
    browser.select(0).expect("selects");
    let model = crate::chrome::ContextMenuModel::for_browser(&browser, false);
    assert_eq!(
        model.reason(crate::chrome::ContextCommand::OpenAsFolder),
        "",
        "an application opens as the folder it is"
    );
    assert_eq!(
        browser.activate_index(0, BundleIntent::Launch),
        Ok(Activation::LaunchRiscOsApplication {
            path: "/Apps/!Edit".to_string()
        })
    );
}

/// A volume the catalog of attached volumes lists is a volume whatever its
/// title: one titled as an application is browsed into, never handed to RISC
/// OS, and offers no folder view of an application.
#[test]
fn a_volume_titled_as_a_risc_os_application_is_browsed() {
    let mut tree = BTreeMap::new();
    tree.insert("/Storage".to_string(), vec![Entry::directory("!Games")]);
    tree.insert("/Storage/!Games".to_string(), vec![Entry::file("!Run")]);
    let mut browser = Browser::open_at(
        RecordingSource(tree, alloc::rc::Rc::default()),
        vec![STORAGE_CATALOG.to_string()],
    )
    .expect("lists");
    browser.select(0).expect("selects");
    let model = crate::chrome::ContextMenuModel::for_browser(&browser, false);
    assert_eq!(
        model.reason(crate::chrome::ContextCommand::OpenAsFolder),
        "only an application opens as a folder"
    );
    assert_eq!(
        browser.activate_index(0, BundleIntent::Launch),
        Ok(Activation::Descended)
    );
    assert_eq!(
        browser.folder(),
        Some(&[STORAGE_CATALOG.to_string(), "!Games".to_string()][..])
    );
}

/// The names `browser` shows, in the order it shows them.
fn names_of<S: DirectorySource>(browser: &Browser<S>) -> Vec<String> {
    browser
        .entries()
        .iter()
        .map(|entry| entry.name().to_string())
        .collect()
}

// ---------------------------------------------------------------------------
// FM7 — multi-selection and the cut/copy clipboard (pure engine model).
// ---------------------------------------------------------------------------

/// Build a root-first component path from string literals.
fn comps(parts: &[&str]) -> Vec<String> {
    parts.iter().copied().map(str::to_string).collect()
}

/// `parts`, listed with no node of its own.
fn listed(parts: &[&str]) -> Listed {
    Listed {
        path: comps(parts),
        id: tairix_abi::FileId::NONE,
    }
}

/// `parts` queued for removal, listed with no node of its own, as a folder
/// when `is_directory`.
fn target(parts: &[&str], is_directory: bool) -> DeleteTarget {
    let kind = if is_directory {
        EntryKind::Directory
    } else {
        EntryKind::File
    };
    DeleteTarget::new(listed(parts), kind)
}

/// A node on a volume of its own, for the identities a listing names.
fn node(number: u64) -> tairix_abi::FileId {
    tairix_abi::FileId {
        volume: [7; 16],
        node: number,
    }
}

/// The fixture with `/System`'s entries listed as nodes 1, 2 and 3.
fn identified_fixture() -> MockFs {
    let mut fs = MockFs::fixture();
    fs.dirs.insert(
        "/System".to_string(),
        vec![
            Entry::directory("Fonts").with_id(node(1)),
            Entry::directory("Security").with_id(node(2)),
            Entry::file("Kernel").with_id(node(3)),
        ],
    );
    fs
}

/// The selected indices, low-to-high, as a `Vec` for assertions.
fn selected(selection: &Selection) -> Vec<usize> {
    selection.iter().collect()
}

#[test]
fn selection_single_replaces_and_sets_the_anchor() {
    let mut s = Selection::new();
    s.single(3);
    assert_eq!(selected(&s), [3]);
    assert_eq!(s.anchor(), Some(3));
    s.single(1);
    assert_eq!(selected(&s), [1]);
    assert_eq!(s.anchor(), Some(1));
}

#[test]
fn selection_toggle_adds_then_removes_and_moves_the_anchor() {
    let mut s = Selection::new();
    s.toggle(2);
    assert!(s.contains(2));
    assert_eq!(s.anchor(), Some(2));
    s.toggle(4);
    assert_eq!(selected(&s), [2, 4]);
    assert_eq!(s.anchor(), Some(4));
    s.toggle(2);
    assert_eq!(selected(&s), [4]);
    // Un-selecting still moves the anchor to the acted-on entry.
    assert_eq!(s.anchor(), Some(2));
}

#[test]
fn selection_range_to_covers_both_directions_and_keeps_the_anchor() {
    let mut s = Selection::new();
    s.single(2);
    s.range_to(5);
    assert_eq!(selected(&s), [2, 3, 4, 5]);
    assert_eq!(s.anchor(), Some(2));
    // A second shift-click re-grows from the same anchor, replacing the range.
    s.range_to(0);
    assert_eq!(selected(&s), [0, 1, 2]);
    assert_eq!(s.anchor(), Some(2));
}

#[test]
fn selection_range_to_without_an_anchor_is_a_single_select() {
    let mut s = Selection::new();
    s.range_to(4);
    assert_eq!(selected(&s), [4]);
    assert_eq!(s.anchor(), Some(4));
}

#[test]
fn selection_select_all_selects_the_range_and_empty_stays_empty() {
    let mut s = Selection::new();
    s.select_all(3);
    assert_eq!(selected(&s), [0, 1, 2]);
    assert_eq!(s.anchor(), Some(0));
    s.select_all(0);
    assert!(s.is_empty());
    assert_eq!(s.anchor(), None);
}

/// A listing change carries each member to where its entry went, drops one
/// whose entry went, and spans the new count; the anchor follows its entry
/// even when a toggle left it out.
#[test]
fn selection_remap_carries_members_and_the_anchor_to_a_new_count() {
    let mut s = Selection::new();
    s.single(1);
    s.toggle(4);
    s.toggle(6);
    s.toggle(6);
    assert_eq!(s.anchor(), Some(6), "a toggle off still moves the anchor");
    let moved = |before: usize| match before {
        1 => Some(9),
        4 => None,
        6 => Some(0),
        other => Some(other),
    };
    s.remap(12, moved);
    assert_eq!(selected(&s), [9]);
    assert_eq!(s.anchor(), Some(0));
    s.select_all(12);
    assert_eq!(s.len(), 12);
}

/// A fresh listing starts empty over its own count.
#[test]
fn selection_reset_empties_it_over_the_new_listing() {
    let mut s = Selection::new();
    s.select_all(40);
    s.reset(3);
    assert!(s.is_empty());
    assert_eq!(s.anchor(), None);
    s.range_to(2);
    assert_eq!(selected(&s), [2]);
}

#[test]
fn selection_clear_drops_everything() {
    let mut s = Selection::new();
    s.select_all(4);
    s.clear();
    assert!(s.is_empty());
    assert_eq!(s.anchor(), None);
}

/// A listing opens with nothing selected: the focus rests on the first entry
/// without choosing it, so no verb acts until the user picks something, and
/// the first arrow key picks the entry the focus rests on.
#[test]
fn a_listing_opens_with_nothing_selected() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    assert!(browser.selection().is_empty());
    assert_eq!(browser.focus_index(), Some(0));
    assert_eq!(browser.chosen_index(), None);
    browser.select_next();
    assert_eq!(selected(browser.selection()), [0]);
    browser.select_next();
    assert_eq!(selected(browser.selection()), [1]);
}

#[test]
fn select_all_selects_every_entry_in_the_listing() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.select_all();
    assert_eq!(selected(browser.selection()), [0, 1, 2, 3]);
}

#[test]
fn toggle_and_extend_build_a_multi_selection() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.select(0).expect("focus 0");
    browser.toggle_selection(2).expect("toggle 2");
    assert_eq!(selected(browser.selection()), [0, 2]);
    // Extend grows from the toggle's anchor (2) to 3.
    browser.extend_selection_to(3).expect("extend 3");
    assert_eq!(selected(browser.selection()), [2, 3]);
    assert_eq!(browser.focus_index(), Some(3));
}

#[test]
fn out_of_range_selection_ops_are_refused_and_change_nothing() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.select(1).expect("focus 1");
    assert_eq!(browser.toggle_selection(99), Err(BrowseError::NoSuchEntry));
    assert_eq!(
        browser.extend_selection_to(99),
        Err(BrowseError::NoSuchEntry)
    );
    assert_eq!(selected(browser.selection()), [1]);
    assert_eq!(browser.focus_index(), Some(1));
}

#[test]
fn an_unmodified_move_collapses_a_multi_selection() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.select_all();
    assert_eq!(browser.selection().len(), 4);
    browser.select_next();
    assert_eq!(selected(browser.selection()), [1]);
}

/// A fresh directory selects nothing: the old indices name nothing there.
#[test]
fn navigation_clears_the_selection() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.select_all();
    // Enter /System (index 2 in the sorted root).
    browser.open_index(2).expect("enter System");
    assert_eq!(browser.path().as_deref(), Some("/System"));
    assert!(browser.selection().is_empty());
    assert_eq!(browser.focus_index(), Some(0));
}

/// A reorder carries the selection and the focus with the entries they named,
/// rather than with the positions those entries left.
#[test]
fn a_reorder_keeps_the_selection_on_its_entries() {
    use crate::sort::{SortDirection, SortKey, SortMode};
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.select(0).expect("first");
    browser.toggle_selection(2).expect("third");
    let chosen: BTreeSet<String> = browser
        .selection()
        .iter()
        .map(|i| browser.entries()[i].name().to_string())
        .collect();
    let focus = focused(&browser).map(|e| e.name().to_string());
    browser.set_sort_mode(SortMode {
        key: SortKey::Name,
        direction: SortDirection::Descending,
        ..SortMode::default_order()
    });
    let after: BTreeSet<String> = browser
        .selection()
        .iter()
        .map(|i| browser.entries()[i].name().to_string())
        .collect();
    assert_eq!(after, chosen);
    assert_eq!(focused(&browser).map(|e| e.name().to_string()), focus);
}

#[test]
fn an_empty_directory_has_an_empty_selection() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.open_index(2).expect("enter System");
    // /System index 0 is Fonts, an empty directory.
    browser.open_index(0).expect("enter Fonts");
    assert_eq!(browser.path().as_deref(), Some("/System/Fonts"));
    assert!(browser.entries().is_empty());
    assert!(browser.selection().is_empty());
    assert!(browser.clipboard(ClipboardOp::Copy).is_none());
}

#[test]
fn clipboard_captures_the_selected_entries_and_the_nodes_they_were_listed_as() {
    let mut browser = Browser::open_root(identified_fixture()).expect("root");
    browser.open_index(2).expect("enter System");
    // /System sorted: [Fonts, Security, Kernel]. Select Fonts and Kernel.
    browser.select(0).expect("focus Fonts");
    browser.toggle_selection(2).expect("also Kernel");
    let clipboard = browser.clipboard(ClipboardOp::Cut).expect("clipboard");
    assert_eq!(clipboard.op(), ClipboardOp::Cut);
    assert_eq!(
        clipboard.items(),
        &[
            Listed {
                path: comps(&["System", "Fonts"]),
                id: node(1)
            },
            Listed {
                path: comps(&["System", "Kernel"]),
                id: node(3)
            },
        ]
    );
    let plan = plan_paste(&clipboard, &comps(&["Users"])).expect("plan");
    assert_eq!(plan.items()[1].source_id(), node(3));
}

#[test]
fn clipboard_is_none_when_nothing_is_selected() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.clear_selection();
    assert!(browser.selection().is_empty());
    assert!(browser.clipboard(ClipboardOp::Copy).is_none());
}

#[test]
fn clipboard_new_refuses_empty_or_root_items() {
    assert!(Clipboard::new(ClipboardOp::Copy, Vec::new()).is_none());
    // A root (empty component) item is not a real entry.
    assert!(Clipboard::new(ClipboardOp::Copy, vec![listed(&[])]).is_none());
    assert!(Clipboard::new(ClipboardOp::Copy, vec![listed(&["a"]), listed(&[])]).is_none());
    let ok = Clipboard::new(ClipboardOp::Copy, vec![listed(&["a"])]).expect("built");
    assert_eq!(ok.len(), 1);
    assert!(!ok.is_empty());
}

#[test]
fn plan_paste_maps_each_source_into_the_target() {
    let clipboard = Clipboard::new(
        ClipboardOp::Cut,
        vec![listed(&["Users", "alice"]), listed(&["System", "Kernel"])],
    )
    .expect("clipboard");
    let plan = plan_paste(&clipboard, &comps(&["Storage"])).expect("plan");
    assert_eq!(plan.op(), ClipboardOp::Cut);
    assert_eq!(plan.items().len(), 2);
    assert_eq!(
        plan.items()[0].source(),
        comps(&["Users", "alice"]).as_slice()
    );
    assert_eq!(
        plan.items()[0].dest(),
        comps(&["Storage", "alice"]).as_slice()
    );
    assert!(!plan.items()[0].overwrites_source());
    assert_eq!(
        plan.items()[1].dest(),
        comps(&["Storage", "Kernel"]).as_slice()
    );
}

#[test]
fn plan_paste_flags_a_paste_back_into_the_same_directory() {
    let clipboard =
        Clipboard::new(ClipboardOp::Copy, vec![listed(&["System", "Fonts"])]).expect("clipboard");
    // Paste into /System, where Fonts already lives.
    let plan = plan_paste(&clipboard, &comps(&["System"])).expect("plan");
    let item = &plan.items()[0];
    assert_eq!(item.dest(), comps(&["System", "Fonts"]).as_slice());
    assert!(item.overwrites_source());
}

#[test]
fn plan_paste_refuses_a_folder_into_itself_or_a_descendant() {
    let clipboard = Clipboard::new(ClipboardOp::Cut, vec![listed(&["System"])]).expect("clipboard");
    // Into itself.
    assert_eq!(
        plan_paste(&clipboard, &comps(&["System"])),
        Err(PasteError::WouldRecurse)
    );
    // Into a descendant.
    assert_eq!(
        plan_paste(&clipboard, &comps(&["System", "Fonts"])),
        Err(PasteError::WouldRecurse)
    );
    // A sibling prefix (`/Systematic`) is not a descendant.
    assert!(plan_paste(&clipboard, &comps(&["Systematic"])).is_ok());
}

#[test]
fn paste_error_message_is_non_empty() {
    assert!(!PasteError::WouldRecurse.to_string().is_empty());
}

// ---- FM7b: the delete model (`delete`) ----

/// The delete target whose leaf name is `name`, for order-independent
/// assertions (a `plan_delete` orders by listing, not by selection order).
fn delete_target<'a>(
    plan: &'a crate::delete::DeletePlan,
    name: &str,
) -> &'a crate::delete::DeleteTarget {
    plan.targets()
        .iter()
        .find(|t| t.name() == name)
        .expect("a target with that name")
}

#[test]
fn plan_delete_captures_the_selected_targets_their_kinds_and_their_nodes() {
    let mut browser = Browser::open_root(identified_fixture()).expect("root");
    browser.open_index(2).expect("enter System");
    // /System sorted: [Fonts (dir), Security (dir), Kernel (file)]. Select the
    // directory Fonts and the file Kernel.
    browser.select(0).expect("focus Fonts");
    browser.toggle_selection(2).expect("also Kernel");

    let plan = browser.plan_delete().expect("a plan");
    assert_eq!(plan.len(), 2);
    assert!(!plan.is_empty());
    assert!(plan.has_directories());

    let fonts = delete_target(&plan, "Fonts");
    assert_eq!(fonts.path(), comps(&["System", "Fonts"]).as_slice());
    assert!(fonts.is_directory());
    assert_eq!(fonts.id(), node(1));

    let kernel = delete_target(&plan, "Kernel");
    assert_eq!(kernel.path(), comps(&["System", "Kernel"]).as_slice());
    assert!(!kernel.is_directory());
    assert_eq!(kernel.id(), node(3));
}

#[test]
fn plan_delete_is_none_when_nothing_is_selected() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.clear_selection();
    assert!(browser.selection().is_empty());
    assert!(browser.plan_delete().is_none());
}

#[test]
fn plan_delete_of_only_files_has_no_directories() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.open_index(2).expect("enter System");
    // Select only the regular file Kernel (index 2).
    browser.select(2).expect("focus Kernel");
    let plan = browser.plan_delete().expect("a plan");
    assert_eq!(plan.len(), 1);
    assert!(!plan.has_directories());
    assert!(!plan.targets()[0].is_directory());
}

#[test]
fn plan_delete_marks_a_bundle_as_directory_backed() {
    use tairix_abi::time::Time64;
    let mut fs = MockFs::fixture();
    fs.dirs.insert(
        "/Archive".to_string(),
        vec![
            Entry::new(
                "Example.app",
                crate::entry::EntryKind::Bundle,
                0,
                Time64::UNIX_EPOCH,
            ),
            Entry::file("notes.txt"),
        ],
    );
    let mut browser = Browser::open_root(fs).expect("root");
    // Sorted root order is [Archive, Storage, System, Users]; Archive is index 0.
    browser.open_index(0).expect("enter Archive");
    browser.select_all();

    let plan = browser.plan_delete().expect("a plan");
    assert_eq!(plan.len(), 2);
    // A bundle is directory-backed on disk even though the browser does not
    // descend into it, so it is removed recursively as the directory it is.
    assert!(delete_target(&plan, "Example.app").is_directory());
    assert!(!delete_target(&plan, "notes.txt").is_directory());
    assert!(plan.has_directories());
}

#[test]
fn delete_plan_new_refuses_empty_or_root_targets() {
    // Nothing to delete.
    assert!(DeletePlan::new(Vec::new()).is_none());
    // A root (empty component) target could remove the root itself.
    assert!(DeletePlan::new(vec![target(&[], true)]).is_none());
    // Any root target in the set poisons the whole plan (fail closed).
    assert!(DeletePlan::new(vec![target(&["a"], false), target(&[], true)]).is_none());

    let plan = DeletePlan::new(vec![target(&["System", "Kernel"], false)]).expect("a valid plan");
    assert_eq!(plan.len(), 1);
    let target = &plan.targets()[0];
    assert_eq!(target.name(), "Kernel");
    assert_eq!(target.path(), comps(&["System", "Kernel"]).as_slice());
    assert!(!target.is_directory());
}

// ---- FM7b: the paste-execution model (`execute`) ----

/// Two distinct volume ids so the move-vs-copy tests read clearly.
fn vol(tag: u8) -> VolumeId {
    let mut bytes = [0u8; 16];
    bytes[0] = tag;
    VolumeId::new(bytes)
}

#[test]
fn volume_id_round_trips_its_bytes_and_compares() {
    let bytes = *b"0123456789abcdef";
    assert_eq!(VolumeId::new(bytes).bytes(), bytes);
    assert_eq!(vol(1), vol(1));
    assert_ne!(vol(1), vol(2));
}

#[test]
fn a_copy_always_streams_regardless_of_volume() {
    assert_eq!(
        paste_strategy(ClipboardOp::Copy, vol(1), vol(1)),
        PasteStrategy::Copy
    );
    assert_eq!(
        paste_strategy(ClipboardOp::Copy, vol(1), vol(2)),
        PasteStrategy::Copy
    );
}

#[test]
fn a_cut_within_one_volume_renames() {
    assert_eq!(
        paste_strategy(ClipboardOp::Cut, vol(7), vol(7)),
        PasteStrategy::Rename
    );
}

#[test]
fn a_cut_across_volumes_copies_then_deletes() {
    assert_eq!(
        paste_strategy(ClipboardOp::Cut, vol(1), vol(2)),
        PasteStrategy::CopyThenDelete
    );
}

// ---------------------------------------------------------------------------
// FM4b — the toolbar + breadcrumb frame model (pure chrome model).
// ---------------------------------------------------------------------------

#[test]
fn the_toolbar_disables_back_forward_and_up_at_the_root() {
    use crate::chrome::{ToolbarCommand, ToolbarModel};

    // At the root, fresh: no history either way and no parent to climb to, so
    // the three navigation tools render disabled; refresh, view, and sort are
    // always actionable.
    let browser = Browser::open_root(MockFs::fixture()).expect("root");
    let toolbar = ToolbarModel::for_browser(&browser);
    assert!(!toolbar.is_enabled(ToolbarCommand::Back));
    assert!(!toolbar.is_enabled(ToolbarCommand::Forward));
    assert!(!toolbar.is_enabled(ToolbarCommand::Up));
    assert!(toolbar.is_enabled(ToolbarCommand::Refresh));
    assert!(toolbar.is_enabled(ToolbarCommand::ToggleView));
    assert!(toolbar.is_enabled(ToolbarCommand::Sort));
}

#[test]
fn the_toolbar_enables_back_and_up_after_descending() {
    use crate::chrome::{ToolbarCommand, ToolbarModel};

    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.open_index(2).expect("enter System");
    let toolbar = ToolbarModel::for_browser(&browser);
    // We can climb to the parent and go back to the root, but there is nothing
    // ahead of us yet.
    assert!(toolbar.is_enabled(ToolbarCommand::Up));
    assert!(toolbar.is_enabled(ToolbarCommand::Back));
    assert!(!toolbar.is_enabled(ToolbarCommand::Forward));
}

#[test]
fn the_toolbar_enables_forward_only_after_going_back() {
    use crate::chrome::{ToolbarCommand, ToolbarModel};

    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.open_index(2).expect("enter System");
    assert_eq!(browser.go_back(), Ok(true));
    let toolbar = ToolbarModel::for_browser(&browser);
    // Back to the root: Forward is now available, Back and Up are not.
    assert!(toolbar.is_enabled(ToolbarCommand::Forward));
    assert!(!toolbar.is_enabled(ToolbarCommand::Back));
    assert!(!toolbar.is_enabled(ToolbarCommand::Up));
}

#[test]
fn the_toolbar_reports_the_active_view_and_sort() {
    use crate::chrome::ToolbarModel;
    use crate::layout::ViewMode;
    use crate::sort::{SortDirection, SortKey, SortMode};

    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    let toolbar = ToolbarModel::for_browser(&browser);
    assert_eq!(toolbar.view_mode(), ViewMode::List);
    assert_eq!(toolbar.sort_mode(), SortMode::default_order());

    browser.set_view_mode(ViewMode::LargeIcons);
    let by_size_desc = SortMode {
        key: SortKey::Size,
        direction: SortDirection::Descending,
        ..SortMode::default_order()
    };
    browser.set_sort_mode(by_size_desc);
    let toolbar = ToolbarModel::for_browser(&browser);
    assert_eq!(toolbar.view_mode(), ViewMode::LargeIcons);
    assert_eq!(toolbar.sort_mode(), by_size_desc);
}

#[test]
fn toolbar_commands_list_covers_every_variant_once() {
    use crate::chrome::{ToolbarCommand, TOOLBAR_COMMANDS};

    // The drawn chrome iterates TOOLBAR_COMMANDS, so it must hold each command
    // exactly once, in a stable order.
    assert_eq!(
        TOOLBAR_COMMANDS,
        &[
            ToolbarCommand::Back,
            ToolbarCommand::Forward,
            ToolbarCommand::Up,
            ToolbarCommand::Refresh,
            ToolbarCommand::ToggleView,
            ToolbarCommand::Sort,
        ]
    );
}

#[test]
fn the_context_menu_needs_a_selection_for_the_item_commands() {
    use crate::chrome::{ContextCommand, ContextMenuModel};

    // An empty directory offers no selection, so every command that acts on a
    // selected entry renders disabled; Paste still depends only on the held
    // clipboard.
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.open_index(2).expect("enter System");
    browser.open_index(0).expect("enter the empty Fonts");
    assert_eq!(focused(&browser).map(Entry::name), None);

    let menu = ContextMenuModel::for_browser(&browser, false);
    for command in [
        ContextCommand::Open,
        ContextCommand::OpenWith,
        ContextCommand::Rename,
        ContextCommand::Cut,
        ContextCommand::Copy,
        ContextCommand::ClearSelection,
        ContextCommand::GetInfo,
        ContextCommand::Delete,
    ] {
        assert!(!menu.is_enabled(command), "{command:?} without a selection");
        assert_eq!(
            menu.reason(command),
            "nothing selected",
            "{command:?} says why"
        );
    }
    assert!(!menu.is_enabled(ContextCommand::Paste));
}

#[test]
fn select_all_needs_an_entry_left_and_clear_selection_a_selection() {
    use crate::chrome::{ContextCommand, ContextMenuModel};

    let mut browser = Browser::open_root(activation_source()).expect("root");
    let nothing = ContextMenuModel::for_browser(&browser, false);
    assert_eq!(nothing.reason(ContextCommand::SelectAll), "");
    assert_eq!(
        nothing.reason(ContextCommand::ClearSelection),
        "nothing selected"
    );

    browser.select(1).expect("one entry");
    let one = ContextMenuModel::for_browser(&browser, false);
    assert!(one.is_enabled(ContextCommand::SelectAll));
    assert!(one.is_enabled(ContextCommand::ClearSelection));

    browser.select_all();
    let every = ContextMenuModel::for_browser(&browser, false);
    assert_eq!(
        every.reason(ContextCommand::SelectAll),
        "everything is selected"
    );
    assert!(every.is_enabled(ContextCommand::ClearSelection));

    let mut empty = Browser::open_root(MockFs::fixture()).expect("root");
    empty.open_index(2).expect("enter System");
    empty.open_index(0).expect("enter the empty Fonts");
    assert_eq!(
        ContextMenuModel::for_browser(&empty, false).reason(ContextCommand::SelectAll),
        "the folder is empty"
    );
}

#[test]
fn the_context_menu_offers_single_entry_verbs_only_for_one_chosen_entry() {
    use crate::chrome::{ContextCommand, ContextMenuModel};

    let mut browser = Browser::open_root(activation_source()).expect("root");
    let nothing = ContextMenuModel::for_browser(&browser, true);
    for command in [ContextCommand::Open, ContextCommand::Delete] {
        assert_eq!(nothing.reason(command), "nothing selected", "{command:?}");
    }
    assert_eq!(nothing.reason(ContextCommand::Paste), "");

    // Several selected: the set verbs act on them all, and the verbs that act
    // on one entry say why they cannot rather than picking one.
    browser.select(1).expect("Editor.app");
    browser.toggle_selection(2).expect("and notes.txt");
    let several = ContextMenuModel::for_browser(&browser, false);
    for command in [
        ContextCommand::Cut,
        ContextCommand::Copy,
        ContextCommand::Delete,
    ] {
        assert!(several.is_enabled(command), "{command:?}");
    }
    for command in [
        ContextCommand::Open,
        ContextCommand::OpenWith,
        ContextCommand::Rename,
        ContextCommand::GetInfo,
    ] {
        assert_eq!(
            several.reason(command),
            "several items selected",
            "{command:?}"
        );
    }
}

#[test]
fn the_context_menu_enables_the_item_commands_on_a_directory() {
    use crate::chrome::{ContextCommand, ContextMenuModel};

    // A directory descends on Open; every selection-scoped command is offered,
    // but Open With… is not — a directory has no application to choose.
    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(0).expect("select Docs");
    assert_eq!(focused(&browser).map(Entry::name), Some("Docs"));
    let menu = ContextMenuModel::for_browser(&browser, false);
    assert!(menu.is_enabled(ContextCommand::Open));
    assert!(!menu.is_enabled(ContextCommand::OpenWith));
    assert!(menu.is_enabled(ContextCommand::Rename));
    assert!(menu.is_enabled(ContextCommand::Cut));
    assert!(menu.is_enabled(ContextCommand::Copy));
    assert!(menu.is_enabled(ContextCommand::GetInfo));
    assert!(menu.is_enabled(ContextCommand::Delete));
}

#[test]
fn the_context_menu_enables_the_item_commands_on_a_bundle() {
    use crate::chrome::{ContextCommand, ContextMenuModel};

    // A bundle is a selection like any other: Open launches it, and the
    // selection-scoped commands apply. Open With… is not offered — a bundle
    // launches itself, so there is no application to choose for it.
    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(1).expect("select Editor.app");
    assert!(focused(&browser).expect("bundle").is_bundle());
    let menu = ContextMenuModel::for_browser(&browser, false);
    assert!(menu.is_enabled(ContextCommand::Open));
    assert!(!menu.is_enabled(ContextCommand::OpenWith));
    assert!(menu.is_enabled(ContextCommand::Rename));
    assert!(menu.is_enabled(ContextCommand::GetInfo));
    assert!(menu.is_enabled(ContextCommand::Delete));
}

#[test]
fn the_context_menu_enables_the_item_commands_on_a_file() {
    use crate::chrome::{ContextCommand, ContextMenuModel};

    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(2).expect("select notes.txt");
    assert_eq!(focused(&browser).map(Entry::name), Some("notes.txt"));
    let menu = ContextMenuModel::for_browser(&browser, false);
    assert!(menu.is_enabled(ContextCommand::Open));
    // Open With… is offered only for a regular file, so it is enabled here.
    assert!(menu.is_enabled(ContextCommand::OpenWith));
    assert!(menu.is_enabled(ContextCommand::Rename));
    assert!(menu.is_enabled(ContextCommand::Cut));
    assert!(menu.is_enabled(ContextCommand::Copy));
    assert!(menu.is_enabled(ContextCommand::GetInfo));
    assert!(menu.is_enabled(ContextCommand::Delete));
}

#[test]
fn the_context_menu_enables_paste_only_when_a_clipboard_is_held() {
    use crate::chrome::{ContextCommand, ContextMenuModel};

    // Paste targets the current directory and needs a held clipboard, not a
    // selection: the app threads its own clipboard state in.
    let browser = Browser::open_root(activation_source()).expect("root");
    assert!(!ContextMenuModel::for_browser(&browser, false).is_enabled(ContextCommand::Paste));
    assert!(ContextMenuModel::for_browser(&browser, true).is_enabled(ContextCommand::Paste));
}

#[test]
fn context_commands_list_covers_every_variant_once() {
    use crate::chrome::{ContextCommand, CONTEXT_COMMANDS};

    // The declared menu iterates CONTEXT_COMMANDS and a row's id is a command's
    // position in it, so it must hold each command exactly once in a stable
    // order: the selection's plate top to bottom, then the root plate's. New
    // Folder is New ▸'s row, not a command of its own.
    assert_eq!(
        CONTEXT_COMMANDS,
        &[
            ContextCommand::Open,
            ContextCommand::OpenAsFolder,
            ContextCommand::OpenWith,
            ContextCommand::MountReadOnly,
            ContextCommand::Eject,
            ContextCommand::GetInfo,
            ContextCommand::Rename,
            ContextCommand::Cut,
            ContextCommand::Copy,
            ContextCommand::Delete,
            ContextCommand::SelectAll,
            ContextCommand::ClearSelection,
            ContextCommand::Paste,
            ContextCommand::EmptyTrash,
        ]
    );
    for command in CONTEXT_COMMANDS {
        assert_eq!(
            command.acts_on_selection(),
            !matches!(
                command,
                ContextCommand::SelectAll
                    | ContextCommand::ClearSelection
                    | ContextCommand::Paste
                    | ContextCommand::EmptyTrash
            ),
            "{command:?}"
        );
    }
}

#[test]
fn the_context_menu_row_ids_are_the_inverse_of_the_command_list() {
    use crate::chrome::{context_choice_from_item, ContextChoice, CONTEXT_COMMANDS};
    use crate::open_with::OPEN_WITH_QUICK_MAX;
    use tairix_abi::window_ipc::{
        AppMenuItemId, RiscOsColours, RiscOsMachine, RiscOsMachineMode, RiscOsProfile,
    };

    // The numbering runs: the commands in CONTEXT_COMMANDS order, the Rename
    // row's quick-entry field, a block as long as a plate offers candidates,
    // one as long as a registry answer is, New ▸ Folder, Display ▸'s
    // displays, every sort key and both directions,
    // then the New ▸ documents. Reading a chosen row back is the exact inverse
    // of numbering it, so no kind of answer can be mistaken for another.
    let id = |index: usize| {
        AppMenuItemId::new(u16::try_from(index + 1).expect("a small index")).expect("non-zero")
    };
    for (index, &command) in CONTEXT_COMMANDS.iter().enumerate() {
        assert_eq!(
            context_choice_from_item(id(index)),
            Some(ContextChoice::Command(command))
        );
    }
    assert_eq!(
        context_choice_from_item(id(CONTEXT_COMMANDS.len())),
        Some(ContextChoice::RenameCommit)
    );
    for candidate in 0..OPEN_WITH_QUICK_MAX {
        assert_eq!(
            context_choice_from_item(id(CONTEXT_COMMANDS.len() + 1 + candidate)),
            Some(ContextChoice::OpenWithCandidate(candidate))
        );
    }
    let first_riscos = CONTEXT_COMMANDS.len() + 1 + OPEN_WITH_QUICK_MAX;
    let riscos_max = tairix_abi::window_ipc::RISCOS_APPLICATIONS_MAX;
    for application in 0..riscos_max {
        assert_eq!(
            context_choice_from_item(id(first_riscos + application)),
            Some(ContextChoice::OpenWithRiscOs(application))
        );
    }
    let mut next = first_riscos + riscos_max;
    for choice in [
        ContextChoice::RiscOsMachineMode(RiscOsMachineMode::Automatic(None)),
        ContextChoice::RiscOsMachineMode(RiscOsMachineMode::On(RiscOsMachine::Archimedes)),
        ContextChoice::RiscOsMachineMode(RiscOsMachineMode::Off),
        ContextChoice::RiscOsProfile(RiscOsProfile::Declared),
        ContextChoice::RiscOsProfile(RiscOsProfile::Bits26),
        ContextChoice::RiscOsProfile(RiscOsProfile::Bits32),
        ContextChoice::RiscOsColours(RiscOsColours::Automatic),
        ContextChoice::RiscOsColours(RiscOsColours::Sixteen),
        ContextChoice::RiscOsColours(RiscOsColours::TwoHundredAndFiftySix),
        ContextChoice::RiscOsColours(RiscOsColours::Millions),
    ] {
        assert_eq!(context_choice_from_item(id(next)), Some(choice));
        next += 1;
    }
    let new_folder = next;
    assert_eq!(
        context_choice_from_item(id(new_folder)),
        Some(ContextChoice::NewFolder)
    );
    for (offset, &mode) in ViewMode::ALL.iter().enumerate() {
        assert_eq!(
            context_choice_from_item(id(new_folder + 1 + offset)),
            Some(ContextChoice::Display(mode))
        );
    }
    let first_key = new_folder + 1 + ViewMode::ALL.len();
    for (offset, &key) in SortKey::ALL.iter().enumerate() {
        assert_eq!(
            context_choice_from_item(id(first_key + offset)),
            Some(ContextChoice::SortBy(key))
        );
    }
    let first_direction = first_key + SortKey::ALL.len();
    for (offset, &direction) in SortDirection::ALL.iter().enumerate() {
        assert_eq!(
            context_choice_from_item(id(first_direction + offset)),
            Some(ContextChoice::SortIn(direction))
        );
    }
    let first_document = first_direction + SortDirection::ALL.len();
    for document in 0..4 {
        assert_eq!(
            context_choice_from_item(id(first_document + document)),
            Some(ContextChoice::NewDocument(document))
        );
    }
}

#[test]
fn the_root_plate_reads_display_the_selection_new_then_the_folder_verbs() {
    use crate::chrome::{
        context_choice_from_item, context_menu, ContextChoice, ContextMenuModel, ContextQuick,
    };
    use crate::media::{BlankDocument, MediaType};
    use tairix_abi::window_ipc::AppMenuRowView;

    let browser = Browser::open_root(activation_source()).expect("root");
    let documents = [
        BlankDocument::of(MediaType::TextPlain).expect("text starts empty"),
        BlankDocument::of(MediaType::TextMarkdown).expect("markdown starts empty"),
    ];
    let menu = context_menu(
        ContextMenuModel::for_browser(&browser, false),
        "Files",
        ContextQuick {
            documents: &documents,
            ..ContextQuick::default()
        },
    )
    .expect("the rows fit the bounds");
    let rows: alloc::vec::Vec<_> = menu.rows().collect();
    let root: alloc::vec::Vec<_> = rows
        .iter()
        .enumerate()
        .filter(|(_, (_, parent))| parent.is_none())
        .map(|(at, (row, _))| (at, *row))
        .collect();
    let described: alloc::vec::Vec<_> = root
        .iter()
        .map(|(_, row)| match row {
            AppMenuRowView::Item(item) => (item.label, item.enabled, item.reason),
            AppMenuRowView::Submenu {
                label,
                enabled,
                reason,
                ..
            } => (*label, *enabled, *reason),
            AppMenuRowView::Separator => ("---", false, ""),
            AppMenuRowView::Info => ("Info", true, ""),
        })
        .collect();
    assert_eq!(
        described,
        [
            ("Display", true, ""),
            ("---", false, ""),
            ("Selection", false, "nothing selected"),
            ("New", true, ""),
            ("---", false, ""),
            ("Select All", true, ""),
            ("Clear Selection", false, "nothing selected"),
            ("---", false, ""),
            ("Paste", false, "nothing to paste"),
        ]
    );
    let selection_at = root[2].0;
    assert!(
        rows.iter().all(|(_, parent)| *parent != Some(selection_at)),
        "a plate that never opens holds nothing"
    );

    let new_at = root[3].0;
    let children: alloc::vec::Vec<_> = rows
        .iter()
        .filter(|(_, parent)| *parent == Some(new_at))
        .filter_map(|(row, _)| match row {
            AppMenuRowView::Item(item) => Some(*item),
            _ => None,
        })
        .collect();
    let labels: alloc::vec::Vec<_> = children.iter().map(|item| item.label).collect();
    assert_eq!(labels, ["Folder", "Text Document", "Markdown Document"]);
    assert_eq!(children[0].shortcut, "Ctrl+Shift+N");
    let choices: alloc::vec::Vec<_> = children
        .iter()
        .map(|item| context_choice_from_item(item.id))
        .collect();
    assert_eq!(
        choices,
        [
            Some(ContextChoice::NewFolder),
            Some(ContextChoice::NewDocument(0)),
            Some(ContextChoice::NewDocument(1)),
        ]
    );
}

/// One chosen item's row says what it is and what it is called, the name cut
/// in the middle to fit with its extension kept; several are a selection.
#[test]
fn the_selection_row_names_the_one_item_it_acts_on() {
    use crate::chrome::{context_menu, ContextMenuModel, ContextQuick};
    use tairix_abi::window_ipc::{AppMenuRowView, AppMenuSymbol, APP_MENU_LABEL_MAX};
    use tairix_font::ELLIPSIS;

    let selection_row = |browser: &Browser<_>, name: &str| {
        let chosen = Entry::file(name);
        let menu = context_menu(
            ContextMenuModel::for_browser(browser, false),
            "Files",
            ContextQuick {
                chosen: Some(&chosen),
                ..ContextQuick::default()
            },
        )
        .expect("the rows fit the bounds");
        let found = menu.rows().find_map(|(row, parent)| match row {
            AppMenuRowView::Submenu {
                label,
                enabled,
                symbol,
                ..
            } if parent.is_none() && label != "Display" && label != "New" => {
                Some((alloc::string::String::from(label), enabled, symbol))
            }
            _ => None,
        });
        found.expect("the selection's row")
    };

    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(2).expect("select notes.txt");
    assert_eq!(
        selection_row(&browser, "notes.txt"),
        (
            alloc::string::String::from("File \u{2018}notes.txt\u{2019}"),
            true,
            AppMenuSymbol::File
        )
    );
    let long = "an-extremely-long-name-for-a-photograph.jpeg";
    let (label, _, _) = selection_row(&browser, long);
    assert!(label.len() <= APP_MENU_LABEL_MAX, "{label:?}");
    assert!(
        label.ends_with(&alloc::format!("{ELLIPSIS}.jpeg\u{2019}")),
        "{label:?} keeps the extension"
    );
    assert!(label.starts_with("File \u{2018}an-extremely"), "{label:?}");
    let (label, _, _) = selection_row(&browser, "line\nbreak.txt");
    assert_eq!(label, "File \u{2018}line\u{FFFD}break.txt\u{2019}");

    browser.select(0).expect("select Docs");
    assert_eq!(
        selection_row(&browser, "Docs"),
        (
            alloc::string::String::from("Folder \u{2018}Docs\u{2019}"),
            true,
            AppMenuSymbol::Folder
        )
    );
    browser.select(1).expect("select Editor.app");
    assert_eq!(
        selection_row(&browser, "Editor.app").2,
        AppMenuSymbol::Application
    );

    browser.select_all();
    assert_eq!(
        selection_row(&browser, ""),
        (
            alloc::string::String::from("Selection"),
            true,
            AppMenuSymbol::File
        )
    );
}

/// A name the Rename field cannot hold leaves the row opening the in-place
/// editor, and the menu still opens: a hostile name never takes the whole menu
/// away.
#[test]
fn a_name_the_rename_field_cannot_hold_still_opens_the_menu() {
    use crate::chrome::{context_menu, ContextCommand, ContextMenuModel, ContextQuick};
    use tairix_abi::window_ipc::AppMenuRowView;

    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(2).expect("select notes.txt");
    let menu = context_menu(
        ContextMenuModel::for_browser(&browser, false),
        "Files",
        ContextQuick {
            chosen: Some(&Entry::file("bell\u{7}.txt")),
            ..ContextQuick::default()
        },
    )
    .expect("a control character refuses nothing");
    let rename = menu
        .rows()
        .find_map(|(row, _)| match row {
            AppMenuRowView::Item(item) if item.label == ContextCommand::Rename.label() => {
                Some(item)
            }
            _ => None,
        })
        .expect("the Rename row");
    assert!(rename.enabled);
    assert!(rename.entry.is_none(), "no field it could not hold");
}

/// The Rename row's field opens with what every other way into a rename
/// selects: a file's stem, keeping its ending, and a folder's whole name.
#[test]
fn the_rename_rows_field_opens_with_the_names_stem_selected() {
    use crate::chrome::{context_menu, ContextCommand, ContextMenuModel, ContextQuick};
    use tairix_abi::window_ipc::AppMenuRowView;

    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(2).expect("select notes.txt");
    for (chosen, selected) in [
        (Entry::file("notes.txt"), 0..5),
        (Entry::directory("Docs.d"), 0..6),
    ] {
        let menu = context_menu(
            ContextMenuModel::for_browser(&browser, false),
            "Files",
            ContextQuick {
                chosen: Some(&chosen),
                ..ContextQuick::default()
            },
        )
        .expect("the rows fit the bounds");
        let field = menu
            .rows()
            .find_map(|(row, _)| match row {
                AppMenuRowView::Item(item) if item.label == ContextCommand::Rename.label() => {
                    item.entry
                }
                _ => None,
            })
            .expect("the Rename row carries a field");
        assert_eq!(field.initial, chosen.name());
        assert_eq!(field.selected.range(), selected, "{:?}", chosen.name());
    }
}

/// `look` at Display ▸'s items, in plate order.
fn with_display_items<S: DirectorySource, R>(
    browser: &Browser<S>,
    quick: crate::chrome::ContextQuick<'_>,
    look: impl FnOnce(&[tairix_abi::window_ipc::AppMenuItemView<'_>]) -> R,
) -> R {
    use crate::chrome::{context_menu, ContextMenuModel};
    use tairix_abi::window_ipc::AppMenuRowView;

    let menu = context_menu(
        ContextMenuModel::for_browser(browser, false),
        "Files",
        quick,
    )
    .expect("the rows fit the bounds");
    let rows: alloc::vec::Vec<_> = menu.rows().collect();
    let display_at = rows
        .iter()
        .position(|(row, _)| {
            matches!(
                row,
                AppMenuRowView::Submenu {
                    label: "Display",
                    ..
                }
            )
        })
        .expect("Display is declared");
    let items: alloc::vec::Vec<_> = rows
        .iter()
        .filter(|(_, parent)| *parent == Some(display_at))
        .filter_map(|(row, _)| match row {
            AppMenuRowView::Item(item) => Some(*item),
            _ => None,
        })
        .collect();
    look(&items)
}

/// Display ▸ offers every view, the one the window shows marked as the
/// group's choice and refused with its reason, and each row reads back as
/// its view.
#[test]
fn display_offers_every_view_and_marks_the_one_in_force() {
    use crate::chrome::{context_choice_from_item, ContextChoice, ContextQuick};
    use crate::layout::ViewMode;
    use tairix_abi::window_ipc::AppMenuMark;

    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.set_view_mode(ViewMode::SmallIcons);
    with_display_items(&browser, ContextQuick::default(), |items| {
        let views = &items[..ViewMode::ALL.len()];
        let labels: alloc::vec::Vec<_> = views.iter().map(|item| item.label).collect();
        assert_eq!(labels, ["Large icons", "Small icons", "List"]);
        for (item, mode) in views.iter().zip(ViewMode::ALL) {
            assert_eq!(
                context_choice_from_item(item.id),
                Some(ContextChoice::Display(mode))
            );
            assert_eq!(item.symbol, Some(mode.symbol()));
            let shown = mode == ViewMode::SmallIcons;
            assert_eq!(item.mark == AppMenuMark::Radio, shown, "{mode:?}");
            assert_eq!(item.enabled, !shown, "{mode:?}");
            assert_eq!(item.reason.is_empty(), !shown, "{mode:?}");
        }
    });
}

/// After the views Display ▸ offers the listing's own orders, the keys its
/// columns sort by and both directions, the order in force marked in each
/// group and refused with its reason; each row reads back as its order.
#[test]
fn display_offers_the_listing_s_orders_and_marks_the_one_in_force() {
    use crate::chrome::{context_choice_from_item, ContextChoice, ContextQuick};
    use crate::layout::ViewMode;
    use tairix_abi::window_ipc::AppMenuMark;

    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.set_sort_mode(SortMode {
        key: SortKey::Size,
        direction: SortDirection::Descending,
        ..SortMode::default_order()
    });
    with_display_items(&browser, ContextQuick::default(), |items| {
        let orders = &items[ViewMode::ALL.len()..];
        let labels: alloc::vec::Vec<_> = orders.iter().map(|item| item.label).collect();
        assert_eq!(
            labels,
            [
                "Sort by Name",
                "Sort by Size",
                "Sort by Date Modified",
                "Sort by Type",
                "Ascending",
                "Descending",
            ],
            "the listing's columns, in their order, then the directions"
        );
        let chosen: alloc::vec::Vec<_> = orders
            .iter()
            .map(|item| context_choice_from_item(item.id))
            .collect();
        assert_eq!(
            chosen,
            [
                Some(ContextChoice::SortBy(SortKey::Name)),
                Some(ContextChoice::SortBy(SortKey::Size)),
                Some(ContextChoice::SortBy(SortKey::Modified)),
                Some(ContextChoice::SortBy(SortKey::Kind)),
                Some(ContextChoice::SortIn(SortDirection::Ascending)),
                Some(ContextChoice::SortIn(SortDirection::Descending)),
            ]
        );
        for item in orders {
            let in_force = matches!(item.label, "Sort by Size" | "Descending");
            assert_eq!(item.mark == AppMenuMark::Radio, in_force, "{}", item.label);
            assert_eq!(item.enabled, !in_force, "{}", item.label);
            assert_eq!(item.reason.is_empty(), !in_force, "{}", item.label);
        }
        assert_eq!(orders[1].symbol, Some(SortKey::Size.symbol()));
        assert_eq!(orders[5].symbol, Some(SortDirection::Descending.symbol()));
    });
}

/// A listing of drives alone offers the orders its own columns sort by.
#[test]
fn display_offers_a_listing_of_drives_its_own_orders() {
    use crate::chrome::{context_choice_from_item, ContextChoice, ContextQuick};
    use crate::layout::ViewMode;

    let mut fs = MockFs::fixture();
    fs.dirs.insert(
        "/Storage".to_string(),
        vec![Entry::directory("Backup"), Entry::directory("Camera")],
    );
    let places = Places::new(&home(), &storage_volumes());
    let mut browser = Browser::open_at(fs, components("/Storage")).expect("Storage");
    assert!(browser.mark_volume_roots(&places));
    let keys: alloc::vec::Vec<_> = with_display_items(&browser, ContextQuick::default(), |items| {
        items[ViewMode::ALL.len()..]
            .iter()
            .filter_map(|item| match context_choice_from_item(item.id) {
                Some(ContextChoice::SortBy(key)) => Some(key),
                _ => None,
            })
            .collect()
    });
    assert_eq!(
        keys,
        [
            SortKey::Name,
            SortKey::Free,
            SortKey::Filesystem,
            SortKey::Health
        ]
    );
}

/// Display ▸'s rows are fixed, so they are seated before what grows with the
/// machine: a menu whose New ▸ documents and candidates fill the text budget
/// still offers every view and order.
#[test]
fn a_full_menu_still_offers_every_view_and_order() {
    use crate::chrome::ContextQuick;
    use crate::layout::ViewMode;
    use crate::media::{BlankDocument, ALL as MEDIA};
    use crate::open_with::OPEN_WITH_QUICK_MAX;

    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(2).expect("select notes.txt");
    let documents: alloc::vec::Vec<_> = MEDIA
        .iter()
        .filter_map(|&media| BlankDocument::of(media))
        .collect();
    let long = "x".repeat(200);
    let apps: alloc::vec::Vec<_> = (0..OPEN_WITH_QUICK_MAX)
        .map(|n| {
            AppAssociation::new(
                alloc::format!("app{n}"),
                alloc::format!("/System/Applications/{long}{n}.app"),
                vec!["text/plain".to_string()],
            )
        })
        .collect();
    let candidates: alloc::vec::Vec<_> = apps
        .iter()
        .map(crate::open_with::OpenWithCandidate::of)
        .collect();
    let chosen = browser.chosen_entry().cloned();
    let quick = ContextQuick {
        chosen: chosen.as_ref(),
        candidates: &candidates,
        riscos: &[],
        riscos_choices: None,
        documents: &documents,
    };
    let shown = with_display_items(&browser, quick, |items| items.len());
    assert_eq!(shown, ViewMode::ALL.len() + 4 + SortDirection::ALL.len());
}

#[test]
fn new_offers_folder_when_no_editor_makes_a_document() {
    use crate::chrome::{context_menu, ContextMenuModel, ContextQuick};
    use tairix_abi::window_ipc::AppMenuRowView;

    let browser = Browser::open_root(activation_source()).expect("root");
    let menu = context_menu(
        ContextMenuModel::for_browser(&browser, false),
        "Files",
        ContextQuick::default(),
    )
    .expect("the rows fit the bounds");
    let rows: alloc::vec::Vec<_> = menu.rows().collect();
    let new_at = rows
        .iter()
        .position(|(row, _)| matches!(row, AppMenuRowView::Submenu { label: "New", .. }))
        .expect("New is declared");
    let children: alloc::vec::Vec<_> = rows
        .iter()
        .filter(|(_, parent)| *parent == Some(new_at))
        .collect();
    assert_eq!(children.len(), 1);
    assert!(matches!(children[0].0, AppMenuRowView::Item(item) if item.label == "Folder"));
}

/// The registry's RISC OS applications follow every signed claim under Open
/// With, each by its name without the `!`, drawn by its folder's sprite, and
/// answering an id of their own.
#[test]
fn risc_os_applications_follow_the_signed_claims_under_open_with() {
    use crate::chrome::{
        context_choice_from_item, context_menu, ContextChoice, ContextMenuModel, ContextQuick,
    };
    use tairix_abi::window_ipc::{
        AppMenuIconView, AppMenuRowView, ApplicationName, IconPath, RegisteredApplication,
    };

    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(2).expect("select notes.txt");
    let viewer = AppAssociation::new("Viewer", "/System/Applications/Viewer.app", alloc::vec![]);
    let candidates = alloc::vec![crate::open_with::OpenWithCandidate::of(&viewer)];
    let edit = RegisteredApplication {
        key: core::num::NonZeroU32::new(4).expect("a key"),
        name: ApplicationName::new("!Edit").expect("a name"),
        icon: IconPath::new("/Users/ada/Home/!Edit").expect("a path"),
    };
    let notes = Entry::file("notes.txt");
    for signed in [true, false] {
        let quick = ContextQuick {
            chosen: Some(&notes),
            candidates: if signed { &candidates } else { &[] },
            riscos: core::slice::from_ref(&edit),
            riscos_choices: None,
            documents: &[],
        };
        let menu = context_menu(
            ContextMenuModel::for_browser(&browser, false),
            "Files",
            quick,
        )
        .expect("the rows fit");
        let rows: alloc::vec::Vec<_> = menu.rows().collect();
        let open_with = rows
            .iter()
            .position(|(row, _)| {
                matches!(row, AppMenuRowView::Item(item) if item.label.starts_with("Open With"))
            })
            .expect("Open With is declared");
        let under: alloc::vec::Vec<_> = rows
            .iter()
            .filter(|(_, parent)| *parent == Some(open_with))
            .map(|(row, _)| *row)
            .collect();
        let last = under.last().expect("rows under Open With");
        let AppMenuRowView::Item(item) = last else {
            panic!("an application row, not {last:?}");
        };
        assert_eq!(item.label, "Edit");
        assert_eq!(
            item.icon,
            AppMenuIconView::RiscOsApplication("/Users/ada/Home/!Edit")
        );
        assert_eq!(
            context_choice_from_item(item.id),
            Some(ContextChoice::OpenWithRiscOs(0))
        );
        assert_eq!(
            under.len(),
            if signed { 3 } else { 1 },
            "a rule parts them from the signed claims"
        );
    }
}

/// The rule between the signed claims and the registry's applications stands
/// before the first application shown, even where the first answered has a
/// name no row can hold.
#[test]
fn the_rule_before_the_risc_os_applications_stands_before_the_first_shown() {
    use crate::chrome::{context_menu, ContextMenuModel, ContextQuick};
    use tairix_abi::window_ipc::{
        AppMenuRowView, ApplicationName, IconPath, RegisteredApplication, APP_MENU_LABEL_MAX,
    };

    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(2).expect("select notes.txt");
    let viewer = AppAssociation::new("Viewer", "/System/Applications/Viewer.app", alloc::vec![]);
    let candidates = alloc::vec![crate::open_with::OpenWithCandidate::of(&viewer)];
    let registered = |key: u32, name: &str| RegisteredApplication {
        key: core::num::NonZeroU32::new(key).expect("a key"),
        name: ApplicationName::new(name).expect("a name"),
        icon: IconPath::new("").expect("no path"),
    };
    let unlabelled = alloc::format!("!{}", "W".repeat(APP_MENU_LABEL_MAX + 1));
    let riscos = [registered(1, &unlabelled), registered(2, "!Edit")];
    let notes = Entry::file("notes.txt");
    let quick = ContextQuick {
        chosen: Some(&notes),
        candidates: &candidates,
        riscos: &riscos,
        riscos_choices: None,
        documents: &[],
    };
    let menu = context_menu(
        ContextMenuModel::for_browser(&browser, false),
        "Files",
        quick,
    )
    .expect("the rows fit");
    let rows: alloc::vec::Vec<_> = menu.rows().collect();
    let open_with = rows
        .iter()
        .position(|(row, _)| {
            matches!(row, AppMenuRowView::Item(item) if item.label.starts_with("Open With"))
        })
        .expect("Open With is declared");
    let under: alloc::vec::Vec<_> = rows
        .iter()
        .filter(|(_, parent)| *parent == Some(open_with))
        .map(|(row, _)| *row)
        .collect();
    assert!(
        matches!(
            under.as_slice(),
            [AppMenuRowView::Item(signed), AppMenuRowView::Separator, AppMenuRowView::Item(edit)]
                if signed.label == "Viewer" && edit.label == "Edit"
        ),
        "{under:?}"
    );
}

/// A RISC OS application the registry keeps shows its choices on the
/// selection's plate: Machine Mode ▸, Processor ▸ and Colours ▸, the one
/// chosen of each marked and each kept up as it is chosen.
#[test]
fn a_risc_os_application_s_choices_are_shown_and_answer_their_own_ids() {
    use crate::chrome::{
        context_choice_from_item, context_menu, ContextChoice, ContextMenuModel, ContextQuick,
    };
    use tairix_abi::window_ipc::{
        AppMenuMark, AppMenuRowView, RiscOsChoices, RiscOsColours, RiscOsMachine,
        RiscOsMachineMode, RiscOsProfile,
    };

    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(0).expect("select the first entry");
    let app = Entry::directory("!Zarch");
    let choices = RiscOsChoices {
        profile: RiscOsProfile::Bits26,
        machine_mode: RiscOsMachineMode::On(RiscOsMachine::Archimedes),
        colours: RiscOsColours::Sixteen,
    };
    let quick = ContextQuick {
        chosen: Some(&app),
        candidates: &[],
        riscos: &[],
        riscos_choices: Some(choices),
        documents: &[],
    };
    let menu = context_menu(
        ContextMenuModel::for_browser(&browser, false),
        "Files",
        quick,
    )
    .expect("the rows fit");
    let rows: alloc::vec::Vec<_> = menu.rows().collect();
    let item = |label: &str| {
        rows.iter().find_map(|(row, _)| match row {
            AppMenuRowView::Item(item) if item.label == label => Some(*item),
            _ => None,
        })
    };
    let submenus: alloc::vec::Vec<_> = rows
        .iter()
        .filter_map(|(row, _)| match row {
            AppMenuRowView::Submenu { label, .. } => Some(*label),
            _ => None,
        })
        .collect();
    for label in ["Machine Mode", "Processor", "Colours"] {
        assert!(submenus.contains(&label), "{label}: {submenus:?}");
    }
    let mode = ContextChoice::RiscOsMachineMode;
    let profile = ContextChoice::RiscOsProfile;
    let colours = ContextChoice::RiscOsColours;
    for (label, choice, chosen) in [
        ("Automatic", mode(RiscOsMachineMode::Automatic(None)), false),
        ("On", mode(choices.machine_mode), true),
        ("Off", mode(RiscOsMachineMode::Off), false),
        ("26-bit", profile(RiscOsProfile::Bits26), true),
        ("32-bit", profile(RiscOsProfile::Bits32), false),
        ("16", colours(RiscOsColours::Sixteen), true),
        ("256", colours(RiscOsColours::TwoHundredAndFiftySix), false),
        ("Millions", colours(RiscOsColours::Millions), false),
    ] {
        let row = item(label).expect("a choice's row");
        let mark = if chosen {
            AppMenuMark::Radio
        } else {
            AppMenuMark::None
        };
        assert_eq!(row.mark, mark, "{label}");
        assert!(row.repeatable, "{label}");
        assert_eq!(context_choice_from_item(row.id), Some(choice));
    }

    let unkept = ContextQuick {
        riscos_choices: None,
        ..quick
    };
    let menu = context_menu(
        ContextMenuModel::for_browser(&browser, false),
        "Files",
        unkept,
    )
    .expect("the rows fit");
    assert!(
        !menu.rows().any(|(row, _)| matches!(
            row,
            AppMenuRowView::Submenu { label, .. } if label == "Machine Mode"
        )),
        "nothing kept, nothing shown"
    );
}

/// An application found to need machine mode still shows Automatic chosen: what
/// it was found to need is not the user's choice.
#[test]
fn what_a_risc_os_application_was_found_to_need_shows_as_automatic() {
    use crate::chrome::{context_menu, ContextMenuModel, ContextQuick};
    use tairix_abi::window_ipc::{
        AppMenuMark, AppMenuRowView, RiscOsChoices, RiscOsColours, RiscOsMachine,
        RiscOsMachineMode, RiscOsProfile,
    };

    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(0).expect("select the first entry");
    let quick = ContextQuick {
        chosen: Some(&Entry::directory("!Zarch")),
        candidates: &[],
        riscos: &[],
        riscos_choices: Some(RiscOsChoices {
            profile: RiscOsProfile::Declared,
            machine_mode: RiscOsMachineMode::Automatic(Some(RiscOsMachine::Archimedes)),
            colours: RiscOsColours::Automatic,
        }),
        documents: &[],
    };
    let menu = context_menu(
        ContextMenuModel::for_browser(&browser, false),
        "Files",
        quick,
    )
    .expect("the rows fit");
    let mark = |label: &str| {
        menu.rows().find_map(|(row, _)| match row {
            AppMenuRowView::Item(item) if item.label == label => Some(item.mark),
            _ => None,
        })
    };
    assert_eq!(mark("Automatic"), Some(AppMenuMark::Radio));
    for label in ["On", "Off"] {
        assert_eq!(mark(label), Some(AppMenuMark::None), "{label}");
    }
}

#[test]
fn more_candidates_than_a_plate_offers_never_reach_the_new_rows_ids() {
    use crate::chrome::{
        context_choice_from_item, context_menu, ContextChoice, ContextMenuModel, ContextQuick,
    };
    use crate::open_with::OPEN_WITH_QUICK_MAX;
    use tairix_abi::window_ipc::AppMenuRowView;

    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(2).expect("select notes.txt");
    let apps: alloc::vec::Vec<_> = (0..OPEN_WITH_QUICK_MAX + 3)
        .map(|n| {
            AppAssociation::new(
                alloc::format!("app{n}"),
                alloc::format!("/System/Applications/app{n}.app"),
                vec!["text/plain".to_string()],
            )
        })
        .collect();
    let candidates: alloc::vec::Vec<_> = apps
        .iter()
        .map(crate::open_with::OpenWithCandidate::of)
        .collect();
    let menu = context_menu(
        ContextMenuModel::for_browser(&browser, false),
        "Files",
        ContextQuick {
            chosen: Some(&Entry::file("notes.txt")),
            candidates: &candidates,
            riscos: &[],
            riscos_choices: None,
            documents: &[],
        },
    )
    .expect("the rows fit the bounds");
    let offered: alloc::vec::Vec<_> = menu
        .rows()
        .filter_map(|(row, _)| match row {
            AppMenuRowView::Item(item) => context_choice_from_item(item.id),
            _ => None,
        })
        .filter(|choice| matches!(choice, ContextChoice::OpenWithCandidate(_)))
        .collect();
    assert_eq!(offered.len(), OPEN_WITH_QUICK_MAX);
}

#[test]
fn the_context_menu_declares_one_row_per_command_with_its_label_and_caption() {
    use crate::chrome::{context_menu, ContextMenuModel, ContextQuick, CONTEXT_COMMANDS};
    use tairix_abi::window_ipc::AppMenuRowView;

    // The desktop draws the menu, so what this asserts is the *declaration*:
    // one item row per command in order, on the plate it belongs to, carrying
    // that command's own label and accelerator caption. Separators are
    // declared too, but the chain folds each into the following row's group
    // break, so they are not rows a reader has to skip to line a command up
    // with its id.
    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(2).expect("select notes.txt");
    // Shown the Trash, so every command is declared.
    let model = ContextMenuModel::for_browser(&browser, true).showing_trash(true);
    let notes = Entry::file("notes.txt");
    let quick = ContextQuick {
        chosen: Some(&notes),
        ..ContextQuick::default()
    };
    let menu = context_menu(model, "Files", quick).expect("the fixed rows fit the bounds");
    assert_eq!(menu.title(), "Files");

    let rows: alloc::vec::Vec<_> = menu.rows().collect();
    let selection_at = rows
        .iter()
        .position(|(row, parent)| {
            parent.is_none()
                && matches!(row, AppMenuRowView::Submenu { label, .. } if label.starts_with("File"))
        })
        .expect("the selection's row");
    let items: alloc::vec::Vec<_> = rows
        .iter()
        .filter_map(|(row, parent)| match row {
            AppMenuRowView::Item(item) if parent.is_none() || *parent == Some(selection_at) => {
                Some((*item, *parent))
            }
            _ => None,
        })
        .collect();
    assert_eq!(items.len(), CONTEXT_COMMANDS.len());
    for ((item, parent), &command) in items.iter().zip(CONTEXT_COMMANDS) {
        assert_eq!(item.label, command.label(), "{command:?} label");
        assert_eq!(item.shortcut, command.shortcut(), "{command:?} caption");
        assert_eq!(
            *parent,
            command.acts_on_selection().then_some(selection_at),
            "{command:?} plate"
        );
    }
}

#[test]
fn a_declared_context_row_is_disabled_with_its_reason_never_left_out() {
    use crate::chrome::{context_menu, ContextCommand, ContextMenuModel, ContextQuick};
    use tairix_abi::window_ipc::AppMenuRowView;

    // An empty directory makes every command inactionable. A plate's shape
    // must not move with the selection, so each root command is declared
    // *disabled with its reason* rather than omitted — which is also what keeps
    // a row's id equal to its command's position however few are actionable —
    // and the selection's own row is disabled with its reason.
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    browser.open_index(2).expect("enter System");
    browser.open_index(0).expect("enter the empty Fonts");
    assert_eq!(focused(&browser).map(Entry::name), None);

    let model = ContextMenuModel::for_browser(&browser, false);
    let menu = context_menu(model, "Files", ContextQuick::default())
        .expect("the fixed rows fit the bounds");
    let mut declared = 0;
    for (row, parent) in menu.rows() {
        match row {
            AppMenuRowView::Item(item) if parent.is_none() => {
                let command = crate::chrome::CONTEXT_COMMANDS
                    .iter()
                    .copied()
                    .find(|command| command.label() == item.label)
                    .expect("a command row");
                assert!(!item.enabled, "{command:?} is inactionable here");
                assert_eq!(item.reason, model.reason(command), "{command:?} reason");
                assert!(!item.reason.is_empty(), "{command:?} says why");
                declared += 1;
            }
            AppMenuRowView::Submenu {
                label: "Selection",
                enabled,
                reason,
                ..
            } => {
                assert!(!enabled);
                assert_eq!(reason, "nothing selected");
            }
            _ => {}
        }
    }
    assert_eq!(declared, 3, "Select All, Clear Selection and Paste");
    // The reasons are the model's, never the builder's invention.
    assert_eq!(model.reason(ContextCommand::Paste), "nothing to paste");

    // With one item chosen every verb on its plate is declared, the ones that
    // cannot act on it disabled with their reasons.
    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(0).expect("select Docs");
    let model = ContextMenuModel::for_browser(&browser, false);
    let menu = context_menu(
        model,
        "Files",
        ContextQuick {
            chosen: Some(&Entry::directory("Docs")),
            ..ContextQuick::default()
        },
    )
    .expect("the fixed rows fit the bounds");
    let on_plate: alloc::vec::Vec<_> = menu
        .rows()
        .filter_map(|(row, parent)| match row {
            AppMenuRowView::Item(item) if parent.is_some() => Some(item),
            _ => None,
        })
        .filter(|item| {
            crate::chrome::CONTEXT_COMMANDS
                .iter()
                .any(|command| command.acts_on_selection() && command.label() == item.label)
        })
        .collect();
    assert_eq!(on_plate.len(), 10);
    for (command, reason) in [
        (
            ContextCommand::OpenAsFolder,
            "only an application opens as a folder",
        ),
        (
            ContextCommand::OpenWith,
            "only a file opens with an application",
        ),
        (ContextCommand::MountReadOnly, "only a disk image mounts"),
        (ContextCommand::Eject, "only a volume ejects"),
    ] {
        let row = on_plate
            .iter()
            .find(|item| item.label == command.label())
            .expect("declared");
        assert!(!row.enabled, "{command:?}");
        assert_eq!(row.reason, reason, "{command:?}");
    }
}

/// A read-only mount of an image no path can name is refused, saying why, as
/// an open of it is; one of a nameable image mounts, and anything else asks
/// for none.
#[test]
fn mount_read_only_of_an_unnamable_image_is_refused_not_dropped() {
    use crate::error::Unnamable;
    use crate::mount::MountAct;
    use tairix_abi::fs::FS_NAME_MAX;

    let deep: Vec<String> = (0..16).map(|at| alloc::format!("{at:0>250}")).collect();
    let long_image = alloc::format!("{}.adf", "x".repeat(FS_NAME_MAX - 4));
    let mut dirs = BTreeMap::new();
    dirs.insert(
        "/".to_string(),
        encoded_stream(&[
            (b"backup:2024.iso", FileKind::Regular),
            (b"game.adf", FileKind::Regular),
            (b"notes.txt", FileKind::Regular),
        ]),
    );
    let mut at = String::new();
    for (level, part) in deep.iter().enumerate() {
        let parent = if at.is_empty() {
            "/".to_string()
        } else {
            at.clone()
        };
        at = alloc::format!("{at}/{part}");
        if level > 0 {
            dirs.insert(
                parent,
                encoded_stream(&[(part.as_bytes(), FileKind::Directory)]),
            );
        }
    }
    dirs.insert(
        at,
        encoded_stream(&[(long_image.as_bytes(), FileKind::Regular)]),
    );
    let mut browser = Browser::open_root(tree_source(dirs)).expect("root");
    assert_eq!(
        MountAct::read_only_of(&mut browser),
        Ok(None),
        "nothing chosen"
    );
    let chosen = |browser: &mut Browser<_>, name: &str| {
        let at = browser
            .entries()
            .iter()
            .position(|entry| entry.name() == name)
            .expect("listed");
        browser.select(at).expect("selects");
        MountAct::read_only_of(browser)
    };
    assert_eq!(
        chosen(&mut browser, "backup:2024.iso"),
        Err(BrowseError::Unnamable(Unnamable::Name))
    );
    assert_eq!(
        browser.activate_selected(BundleIntent::Launch),
        Err(BrowseError::Unnamable(Unnamable::Name)),
        "an open of it is refused alike"
    );
    assert_eq!(
        chosen(&mut browser, "game.adf"),
        Ok(Some(MountAct::Attach {
            path: "/game.adf".to_string(),
            read_only: true,
            handoff: None,
        }))
    );
    assert_eq!(chosen(&mut browser, "notes.txt"), Ok(None), "no disk image");
    browser.navigate_to(deep).expect("the deep folder lists");
    assert_eq!(
        chosen(&mut browser, &long_image),
        Err(BrowseError::Unnamable(Unnamable::Length))
    );
}

/// A lost volume is no place on the rail, but its catalog entry still ejects
/// it, for its attacher alone, as an eject that lets its loss go.
#[test]
fn the_chosen_lost_volume_is_ejected_letting_its_loss_go() {
    use crate::mount::MountAct;
    use tairix_abi::sysinfo::MountAvailability;

    let mut dirs = BTreeMap::new();
    dirs.insert(
        "/".to_string(),
        encoded_stream(&[(b"Storage", FileKind::Directory)]),
    );
    dirs.insert(
        "/Storage".to_string(),
        encoded_stream(&[(b"game", FileKind::Directory)]),
    );
    let places = Places::new(
        &["Users".to_string(), "ann".to_string()],
        &[Volume {
            label: "game".to_string(),
            target: "/Storage/game".to_string(),
            medium: None,
            facts: VolumeFacts {
                filesystem: String::from("affs"),
                title: String::new(),
                class: tairix_abi::sysinfo::VolumeClass::Image,
                free: None,
                availability: MountAvailability::UnavailableLost,
                owner: Some(1000),
                volume_id: [5; 16],
                identity: [5; 16],
                read_only: false,
                titled: false,
                title_writes: false,
            },
            offered: false,
        }],
    );
    let mut browser = Browser::open_root(tree_source(dirs)).expect("root");
    browser
        .navigate_to(alloc::vec!["Storage".to_string()])
        .expect("navigates");
    browser.mark_volume_roots(&places);
    browser.select(0).expect("selects game");
    assert_eq!(
        MountAct::eject_chosen(&browser, Some(1000)),
        Some(MountAct::Eject {
            volume_id: [5; 16],
            name: String::from("game"),
            asked: crate::mount::EjectAsked::LettingGo,
        })
    );
    assert_eq!(
        MountAct::eject_chosen(&browser, Some(1001)),
        None,
        "another's"
    );
    assert_eq!(
        MountAct::eject_chosen(&browser, None),
        None,
        "an unknown viewer"
    );
}

#[test]
fn a_disk_image_mounts_read_only_and_only_its_attachers_volume_ejects() {
    use crate::chrome::{ContextCommand, ContextMenuModel};
    use crate::places::{Places, Volume, VolumeFacts};
    use tairix_abi::sysinfo::MountAvailability;

    let mut dirs = BTreeMap::new();
    dirs.insert(
        "/".to_string(),
        encoded_stream(&[(b"Storage", FileKind::Directory)]),
    );
    dirs.insert(
        "/Storage".to_string(),
        encoded_stream(&[
            (b"floppy", FileKind::Directory),
            (b"stick", FileKind::Directory),
            (b"Lemmings.adf", FileKind::Regular),
        ]),
    );
    let volume = |label: &str, owner| Volume {
        label: label.to_string(),
        target: alloc::format!("/Storage/{label}"),
        medium: None,
        facts: VolumeFacts {
            filesystem: String::from("affs"),
            title: String::new(),
            class: tairix_abi::sysinfo::VolumeClass::Image,
            free: None,
            availability: MountAvailability::Available,
            owner,
            volume_id: [5; 16],
            identity: [5; 16],
            read_only: false,
            titled: false,
            title_writes: false,
        },
        offered: true,
    };
    let places = Places::new(
        &["Users".to_string(), "ann".to_string()],
        &[volume("floppy", Some(1000)), volume("stick", None)],
    );
    let mut browser = Browser::open_root(tree_source(dirs)).expect("root");
    browser
        .navigate_to(alloc::vec!["Storage".to_string()])
        .expect("navigates");
    browser.mark_volume_roots(&places);
    let reasons = |browser: &Browser<_>, name: &str, viewer: u32| {
        let model = ContextMenuModel::for_browser(browser, false).viewed_by(viewer);
        (
            model.reason(ContextCommand::MountReadOnly),
            model.reason(ContextCommand::Eject),
            name.to_string(),
        )
    };
    let select = |browser: &mut Browser<_>, name: &str| {
        let at = browser
            .entries()
            .iter()
            .position(|entry| entry.name() == name)
            .expect("listed");
        browser.select(at).expect("selects");
    };
    select(&mut browser, "Lemmings.adf");
    assert_eq!(
        reasons(&browser, "Lemmings.adf", 1000),
        ("", "only a volume ejects", String::from("Lemmings.adf"))
    );
    select(&mut browser, "floppy");
    assert_eq!(
        reasons(&browser, "floppy", 1000),
        ("only a disk image mounts", "", String::from("floppy"))
    );
    assert_eq!(
        reasons(&browser, "floppy", 1001).1,
        crate::chrome::REASON_NOT_EJECTABLE
    );
    select(&mut browser, "stick");
    assert_eq!(
        reasons(&browser, "stick", 1000).1,
        crate::chrome::REASON_NOT_EJECTABLE,
        "a machine's volume is no one's to eject here"
    );
}

#[test]
fn the_context_menu_reason_distinguishes_why_a_row_cannot_act() {
    use crate::chrome::{ContextCommand, ContextMenuModel};

    // Enablement alone cannot say *why*, and a row that greys out with no
    // reason is the thing the wire model's reason field exists to fix. A
    // directory and a bundle each turn Open With… down, and each states why.
    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(0).expect("select Docs");
    assert_eq!(focused(&browser).map(Entry::name), Some("Docs"));
    let on_directory = ContextMenuModel::for_browser(&browser, false);
    assert_eq!(
        on_directory.reason(ContextCommand::OpenWith),
        "only a file opens with an application"
    );
    assert_eq!(on_directory.reason(ContextCommand::Open), "");
    assert_eq!(
        on_directory.reason(ContextCommand::OpenAsFolder),
        "only an application opens as a folder"
    );

    browser.select(1).expect("select Editor.app");
    let on_bundle = ContextMenuModel::for_browser(&browser, false);
    assert_eq!(
        on_bundle.reason(ContextCommand::OpenWith),
        "only a file opens with an application",
        "a bundle launches itself"
    );
    assert_eq!(on_bundle.reason(ContextCommand::OpenAsFolder), "");

    browser.select(2).expect("select notes.txt");
    let on_file = ContextMenuModel::for_browser(&browser, false);
    assert_eq!(on_file.reason(ContextCommand::OpenWith), "");
    assert_eq!(
        on_file.reason(ContextCommand::OpenAsFolder),
        "only an application opens as a folder"
    );
    // Enablement is derived from the reason, so the two cannot disagree.
    for command in crate::chrome::CONTEXT_COMMANDS {
        assert_eq!(
            on_file.is_enabled(*command),
            on_file.reason(*command).is_empty(),
            "{command:?}"
        );
    }
}

/// A declared reason is tip text: the decoded row states it for the seat to
/// show on dwell, and the drawn row carries none of it.
///
/// The reported defect was the other half of that — every reason drawn beside
/// its label, so this menu was as wide as "only a file opens with an
/// application".
#[test]
fn a_declared_context_reason_reaches_a_tip_and_never_the_drawn_row() {
    use crate::chrome::{context_menu, ContextCommand, ContextMenuModel, ContextQuick};
    use tairix_controls::{ChainModel, Menu};
    use tairix_geometry::Scale;
    use tairix_theme::Theme;

    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(0).expect("select Docs");
    assert_eq!(
        focused(&browser).map(Entry::name),
        Some("Docs"),
        "a directory"
    );
    let model = ContextMenuModel::for_browser(&browser, false);
    let refused = model.reason(ContextCommand::OpenWith);
    assert!(!refused.is_empty(), "the directory refuses Open With…");

    let wire = context_menu(model, "Files", ContextQuick::default())
        .expect("the fixed rows fit the bounds");
    let decoded = ChainModel::from_app_menu("Files", &wire, None);
    let row = decoded
        .rows()
        .iter()
        .find(|row| row.drawn().label() == ContextCommand::OpenWith.label())
        .expect("the Open With… row is declared, not left out");

    assert_eq!(row.tip(), Some(refused), "the row still says why, as a tip");
    assert!(
        ContextCommand::OpenWith.shortcut().is_empty(),
        "the row advertises no accelerator, so its drawn form is bare"
    );
    assert_eq!(
        row.drawn(),
        &tairix_controls::MenuItem::new(ContextCommand::OpenWith.label())
            .with_icon(tairix_icon::menu_symbol_icon(
                ContextCommand::OpenWith.symbol()
            ))
            .with_state(tairix_controls::ControlState::default().with_enabled(false)),
        "the drawn row is its picture, the label and the refusal, with no reason on it"
    );

    // And the plate is the width of its labels: no reason is measured into it.
    let theme = Theme::dark();
    let drawn = Menu::new(
        decoded
            .rows()
            .iter()
            .map(|row| row.drawn().clone())
            .collect::<alloc::vec::Vec<_>>(),
    );
    let widest_label = decoded
        .rows()
        .iter()
        .map(|row| row.drawn().label().len())
        .max()
        .expect("rows");
    assert!(
        widest_label >= ContextCommand::Open.label().len(),
        "the widest label is a label, not an excuse"
    );
    assert!(
        drawn.preferred_width(Scale::ONE, &theme)
            < Menu::new(alloc::vec![tairix_controls::MenuItem::new(refused)])
                .preferred_width(Scale::ONE, &theme),
        "a plate carrying no reason is narrower than one reason would make it"
    );
}

#[test]
fn only_removal_declares_the_destructive_emphasis() {
    use crate::chrome::{
        context_menu, ContextCommand, ContextMenuModel, ContextQuick, CONTEXT_COMMANDS,
    };
    use tairix_abi::window_ipc::{AppMenuRole, AppMenuRowView};

    // Emphasis is a property of the command, not of whether it is actionable,
    // so it is asserted over a fully-enabled menu, shown the Trash: exactly the
    // rows whose verbs destroy something wear the destructive role.
    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(2).expect("select notes.txt");
    let menu = context_menu(
        ContextMenuModel::for_browser(&browser, true).showing_trash(true),
        "Files",
        ContextQuick::default(),
    )
    .expect("the fixed rows fit the bounds");
    let roles: alloc::vec::Vec<_> = menu
        .rows()
        .filter_map(|(row, _parent)| match row {
            AppMenuRowView::Item(item) => Some(item.role),
            _ => None,
        })
        .collect();
    for (role, &command) in roles.iter().zip(CONTEXT_COMMANDS) {
        let expected = if matches!(command, ContextCommand::Delete | ContextCommand::EmptyTrash) {
            AppMenuRole::Destructive
        } else {
            AppMenuRole::Neutral
        };
        assert_eq!(*role, expected, "{command:?} emphasis");
    }
}

/// The Trash's own window offers Empty Trash last on its root plate, beneath
/// a rule and with the destructive emphasis, greyed with its reason while the
/// Trash lists nothing; no other window offers it at all.
#[test]
fn only_the_trashs_window_offers_empty_trash_last_on_its_root_plate() {
    use crate::chrome::{context_menu, ContextCommand, ContextMenuModel, ContextQuick};
    use tairix_abi::window_ipc::{AppMenuRole, AppMenuRowView};

    let offered = |model: ContextMenuModel| {
        let menu = context_menu(model, "Files", ContextQuick::default()).expect("the rows fit");
        let root: alloc::vec::Vec<_> = menu
            .rows()
            .filter(|(_, parent)| parent.is_none())
            .map(|(row, _)| row)
            .collect();
        match root.as_slice() {
            [.., AppMenuRowView::Separator, AppMenuRowView::Item(item)]
                if item.label == ContextCommand::EmptyTrash.label() =>
            {
                assert_eq!(item.role, AppMenuRole::Destructive);
                Some(String::from(item.reason))
            }
            _ => None,
        }
    };
    let browser = Browser::open_root(activation_source()).expect("root");
    let model = ContextMenuModel::for_browser(&browser, false);
    assert_eq!(offered(model), None, "a window elsewhere offers none");
    assert_eq!(
        offered(model.showing_trash(true)),
        Some(String::new()),
        "the Trash's own window, listing something, offers it"
    );

    let mut empty = Browser::open_root(MockFs::fixture()).expect("root");
    empty.open_index(2).expect("enter System");
    empty.open_index(0).expect("enter the empty Fonts");
    let model = ContextMenuModel::for_browser(&empty, false).showing_trash(true);
    assert_eq!(offered(model), Some(String::from("the Trash is empty")));
    assert_eq!(
        model.reason(ContextCommand::EmptyTrash),
        "the Trash is empty"
    );
}

#[test]
fn a_context_menu_title_the_bounds_refuse_opens_nothing() {
    use crate::chrome::{context_menu, ContextMenuModel, ContextQuick};
    use tairix_abi::window_ipc::APP_MENU_LABEL_MAX;

    // The title is untrusted display text bounded exactly as a row label is, so
    // an over-long one is refused at build rather than encoded and quietly
    // trimmed: the caller reports the refusal and opens no menu.
    let browser = Browser::open_root(activation_source()).expect("root");
    let model = ContextMenuModel::for_browser(&browser, false);
    let over_long = "F".repeat(APP_MENU_LABEL_MAX + 1);
    assert!(context_menu(model, &over_long, ContextQuick::default()).is_err());
    assert!(context_menu(model, "Files", ContextQuick::default()).is_ok());
}

/// The chooser keeps the filetype its file's volume records, so the
/// application chosen from it opens the file as its "Open With" row would.
#[test]
fn the_open_with_chooser_carries_the_filetype_its_file_s_volume_records() {
    use crate::open_with::OpenWithChooser;

    let viewer = AppAssociation::new(
        "Viewer",
        "/System/Applications/Viewer.app",
        alloc::vec![String::from("text/plain")],
    );
    let draw = Filetype::new(0xAFF).expect("a filetype");
    let chooser = OpenWithChooser::new(&[&viewer], "/f", "f").expect("a candidate");
    assert_eq!(chooser.recorded(), None);
    assert_eq!(chooser.with_recorded(Some(draw)).recorded(), Some(draw));
}

#[test]
fn the_open_with_chooser_needs_a_candidate_and_keeps_the_ranked_order() {
    use crate::open_with::{AppAssociation, OpenWithChooser};

    // No installed application claiming the type is an honest empty answer the
    // caller states on its error stream; a chooser is never built over nothing,
    // so its selection always names a real row.
    assert!(OpenWithChooser::new(&[], "/Users/u/notes.txt", "notes.txt").is_none());

    let editor = AppAssociation::new(
        "Editor",
        "/System/Applications/Editor.app",
        alloc::vec![String::from("text/plain")],
    );
    let viewer = AppAssociation::new(
        "Viewer",
        "/System/Applications/Viewer.app",
        alloc::vec![String::from("text/plain")],
    );
    let chooser = OpenWithChooser::new(&[&editor, &viewer], "/Users/u/notes.txt", "notes.txt")
        .expect("two candidates");
    assert_eq!(chooser.candidates().len(), 2);
    assert_eq!(chooser.candidates()[0].name(), "Editor");
    assert_eq!(
        chooser.candidates()[1].bundle_path(),
        "/System/Applications/Viewer.app"
    );
    assert_eq!(chooser.file_path(), "/Users/u/notes.txt");
    assert_eq!(chooser.display_name(), "notes.txt");
    // The first candidate is current, so an immediate activation opens the file
    // with the same application the default open would have picked.
    assert_eq!(chooser.selected(), 0);
    assert_eq!(chooser.chosen().expect("a current row").name(), "Editor");
}

#[test]
fn the_open_with_selection_clamps_at_both_ends() {
    use crate::open_with::{AppAssociation, OpenWithChooser};

    let apps: alloc::vec::Vec<AppAssociation> = (0..3)
        .map(|n| {
            AppAssociation::new(
                alloc::format!("App{n}"),
                "/System/Applications/A.app",
                alloc::vec![],
            )
        })
        .collect();
    let refs: alloc::vec::Vec<&AppAssociation> = apps.iter().collect();
    let mut chooser = OpenWithChooser::new(&refs, "/f", "f").expect("three candidates");

    assert!(chooser.step(1));
    assert_eq!(chooser.selected(), 1);
    assert!(chooser.step(5));
    assert_eq!(chooser.selected(), 2, "stops at the last candidate");
    assert!(!chooser.step(1), "already at the end: nothing moved");
    assert!(chooser.step(-9));
    assert_eq!(chooser.selected(), 0, "stops at the first candidate");
    assert!(chooser.select(99));
    assert_eq!(chooser.selected(), 2, "an out-of-range index clamps");
}

/// A chooser over `count` candidates, and the popup it asks for on a modest
/// screen.
fn chooser_of(count: usize) -> (crate::OpenWithChooser, Rect) {
    use crate::open_with::{AppAssociation, OpenWithChooser};
    use crate::render::open_with_chooser_extent;

    let apps: Vec<AppAssociation> = (0..count)
        .map(|n| AppAssociation::new(format!("App{n}"), "/System/Applications/A.app", vec![]))
        .collect();
    let refs: Vec<&AppAssociation> = apps.iter().collect();
    let chooser = OpenWithChooser::new(&refs, "/f", "f").expect("a candidate");
    let (w, h) = open_with_chooser_extent(
        &chooser,
        Scale::ONE,
        &Theme::dark(),
        Rect::new(0, 0, 800, 600),
    );
    (chooser, Rect::new(0, 0, w, h))
}

/// The candidates the chooser's list shows any part of, top to bottom, found
/// by pressing down its rows' own column — so what is asserted is what a press
/// reaches, not a re-derivation of the band.
fn chooser_rows(chooser: &crate::OpenWithChooser, vp: Rect) -> Vec<usize> {
    let theme = Theme::dark();
    let mut found = Vec::new();
    for y in vp.top()..vp.bottom() {
        if let Some(index) =
            crate::render::open_with_row_at(chooser, vp, Scale::ONE, &theme, Point::new(4, y))
        {
            if found.last() != Some(&index) {
                found.push(index);
            }
        }
    }
    found
}

/// Revealing the current candidate scrolls the least number of pixels that
/// shows it whole — the rule keyboard traversal moves through, so a selection
/// can never sit outside the drawn rows.
#[test]
fn the_open_with_list_reveals_the_selection_by_the_least_pixels() {
    use crate::render::{open_with_reveal, row_height, OPEN_WITH_MAX_ROWS};

    let theme = Theme::dark();
    let row = u64::from(row_height(Scale::ONE, &theme));
    let (mut chooser, vp) = chooser_of(OPEN_WITH_MAX_ROWS + 2);
    chooser.select(OPEN_WITH_MAX_ROWS + 1);
    assert!(open_with_reveal(&mut chooser, Scale::ONE, &theme, vp));
    assert_eq!(
        chooser.offset(),
        row * 2,
        "the last row sits at the list's foot"
    );
    assert_eq!(
        chooser_rows(&chooser, vp).last(),
        Some(&(OPEN_WITH_MAX_ROWS + 1))
    );
    chooser.select(0);
    assert!(open_with_reveal(&mut chooser, Scale::ONE, &theme, vp));
    assert_eq!(chooser.offset(), 0, "the first row sits at its head");
    chooser.select(1);
    assert!(
        !open_with_reveal(&mut chooser, Scale::ONE, &theme, vp),
        "already whole: nothing moved"
    );
}

/// The chooser's wheel moves its list a fixed distance a detent, carries what
/// is short of a pixel, stops at either end, and does nothing to a list that
/// shows everything.
#[test]
fn the_open_with_wheel_scrolls_the_list_and_clamps_at_the_ends() {
    use crate::render::{open_with_scroll_wheel, row_height, OPEN_WITH_MAX_ROWS};
    use tairix_controls::damage::sink;
    use tairix_controls::scroll::WHEEL_STEP;

    let theme = Theme::dark();
    let row = u64::from(row_height(Scale::ONE, &theme));
    let (mut chooser, vp) = chooser_of(OPEN_WITH_MAX_ROWS + 20);
    let turn = |chooser: &mut crate::OpenWithChooser, dy: i32| {
        open_with_scroll_wheel(chooser, Scale::ONE, &theme, vp, (0, dy), &mut sink())
    };
    assert!(!turn(&mut chooser, -DETENT), "already at the top");
    assert!(turn(&mut chooser, DETENT));
    assert_eq!(chooser.offset(), u64::from(WHEEL_STEP));
    assert!(turn(&mut chooser, DETENT * 1000));
    assert_eq!(chooser.offset(), row * 20, "the last row rests at the foot");
    assert!(!turn(&mut chooser, DETENT));

    let (mut short, short_vp) = chooser_of(3);
    assert!(!open_with_scroll_wheel(
        &mut short,
        Scale::ONE,
        &theme,
        short_vp,
        (0, DETENT),
        &mut sink()
    ));
    assert_eq!(short.offset(), 0);
}

/// A list resting a pixel into its first row shows that row cut at the top
/// and a sliver of the next one past the popup's rows at the foot; both are
/// drawn whole and cut, and each is hit where it shows.
/// A candidate's name hiding a direction override draws as the name with
/// that character shown, never as the name it would pass for.
#[test]
fn a_chooser_row_shows_what_hides_in_an_applications_name() {
    use crate::open_with::{AppAssociation, OpenWithChooser};
    use crate::render::draw_open_with_chooser;

    let theme = Theme::dark();
    let drawn = |name: &str| {
        let app = AppAssociation::new(name, "/System/Applications/A.app", vec![]);
        let chooser = OpenWithChooser::new(&[&app], "/f", "f").expect("a candidate");
        let vp = Rect::new(0, 0, 420, 200);
        let mut surface = Surface::new(vp.width, vp.height).expect("surface");
        draw_open_with_chooser(
            &mut surface,
            &chooser,
            Scale::ONE,
            &theme,
            vp,
            &mut NoArtwork,
        );
        surface.pixels().to_vec()
    };
    assert_eq!(drawn("View\u{202e}er"), drawn("View\u{fffd}er"));
}

#[test]
fn a_chooser_scrolled_part_way_draws_and_hits_the_rows_its_edges_cut() {
    use crate::render::{draw_open_with_chooser, open_with_scroll_wheel, OPEN_WITH_MAX_ROWS};
    use tairix_controls::damage::sink;
    use tairix_controls::scroll::WHEEL_STEP;

    let theme = Theme::dark();
    let (mut chooser, vp) = chooser_of(OPEN_WITH_MAX_ROWS + 4);
    let rows = chooser_rows(&chooser, vp);
    assert_eq!(rows, (0..OPEN_WITH_MAX_ROWS).collect::<Vec<_>>());
    let band_top = (vp.top()..vp.bottom())
        .find(|&y| {
            crate::render::open_with_row_at(&chooser, vp, Scale::ONE, &theme, Point::new(4, y))
                .is_some()
        })
        .expect("a row shows");
    let row = crate::render::row_height(Scale::ONE, &theme);
    let band_foot =
        band_top + i32::try_from(row * u32::try_from(OPEN_WITH_MAX_ROWS).unwrap()).unwrap();

    let mut before = Surface::new(vp.width, vp.height).expect("surface");
    draw_open_with_chooser(
        &mut before,
        &chooser,
        Scale::ONE,
        &theme,
        vp,
        &mut NoArtwork,
    );
    // The fewest units that make up one whole pixel of scroll.
    let per_pixel = i32::try_from(DETENT.unsigned_abs().div_ceil(WHEEL_STEP)).unwrap();
    assert!(open_with_scroll_wheel(
        &mut chooser,
        Scale::ONE,
        &theme,
        vp,
        (0, per_pixel),
        &mut sink()
    ));
    assert_eq!(chooser.offset(), 1);
    let mut after = Surface::new(vp.width, vp.height).expect("surface");
    draw_open_with_chooser(&mut after, &chooser, Scale::ONE, &theme, vp, &mut NoArtwork);

    let at = |y: i32| {
        crate::render::open_with_row_at(&chooser, vp, Scale::ONE, &theme, Point::new(4, y))
    };
    assert_eq!(at(band_top), Some(0), "the first row, cut by a pixel");
    assert_eq!(
        at(band_foot - 1),
        Some(OPEN_WITH_MAX_ROWS),
        "the sliver of the next row is hit where it shows"
    );
    assert_eq!(at(band_foot), None, "and the band ends where it did");
    let rows_wide = 40;
    let top = u32::try_from(band_top).unwrap();
    let foot = u32::try_from(band_foot).unwrap();
    assert_eq!(
        item_rows(&after, rows_wide, top..foot - 1),
        item_rows(&before, rows_wide, top + 1..foot),
        "the rows moved up by the pixel the list scrolled, drawn whole"
    );
}

#[test]
fn the_open_with_chooser_draws_and_hit_tests_the_same_rows() {
    use crate::render::{
        draw_open_with_chooser, open_with_chooser_rect, open_with_reveal, open_with_row_at,
        row_height, OPEN_WITH_MAX_ROWS,
    };
    use tairix_icon::NoArtwork;

    // Paint and press resolve through one placement, so a click lands on
    // exactly the row the user saw — including after a scroll, where the row at
    // a given position on screen is a *different* candidate. A press off the
    // rows resolves to nothing (fail closed).
    let theme = Theme::dark();
    let (mut chooser, vp) = chooser_of(20);
    assert_eq!(
        chooser_rows(&chooser, vp),
        (0..OPEN_WITH_MAX_ROWS).collect::<Vec<_>>(),
        "a list longer than the bound fills the popup the bound sizes, and scrolls inside it"
    );

    let bounds = open_with_chooser_rect(vp);
    // Probe down the panel's own column until a row answers, so this asserts
    // the slot → candidate mapping rather than re-deriving the band's height.
    let topmost = |chooser: &crate::OpenWithChooser| {
        let bottom = bounds.top() + i32::try_from(bounds.height).unwrap_or(i32::MAX);
        (bounds.top()..bottom).find_map(|y| {
            open_with_row_at(
                chooser,
                vp,
                Scale::ONE,
                &theme,
                Point::new(bounds.left() + 4, y),
            )
        })
    };
    assert_eq!(
        topmost(&chooser),
        Some(0),
        "unscrolled, the top row is the first"
    );
    chooser.select(OPEN_WITH_MAX_ROWS + 4);
    assert!(open_with_reveal(&mut chooser, Scale::ONE, &theme, vp));
    assert_eq!(
        chooser.offset(),
        u64::from(row_height(Scale::ONE, &theme)) * 5
    );
    assert_eq!(topmost(&chooser), Some(5), "scrolled, it is the sixth");

    // Off the panel entirely, and on its title band, resolve to nothing.
    assert_eq!(
        open_with_row_at(&chooser, vp, Scale::ONE, &theme, Point::new(-10, -10)),
        None
    );
    assert_eq!(
        open_with_row_at(
            &chooser,
            vp,
            Scale::ONE,
            &theme,
            Point::new(bounds.left() + 4, bounds.top())
        ),
        None,
        "the identity band naming the file is not a row"
    );

    // Drawing is clip-safe: a viewport with no room for the panel paints
    // nothing rather than faulting.
    let mut surface = Surface::new(480, 480).expect("surface");
    draw_open_with_chooser(
        &mut surface,
        &chooser,
        Scale::ONE,
        &theme,
        vp,
        &mut NoArtwork,
    );
    let mut tiny = Surface::new(8, 8).expect("surface");
    draw_open_with_chooser(
        &mut tiny,
        &chooser,
        Scale::ONE,
        &theme,
        Rect::new(0, 0, 8, 8),
        &mut NoArtwork,
    );
}

/// The popup is sized to its content: a chooser with one candidate is one row
/// tall, not eight, and whatever it is sized to is what its list shows.
///
/// Regression: the chooser was always eight rows tall and 80% of the window
/// wide however many candidates there were, while the row count was derived
/// independently from the content height — so the sizing and the list
/// disagreed and a single candidate got a plate of dead space.
#[test]
fn the_open_with_chooser_is_sized_to_its_candidates_and_its_rows_agree() {
    use crate::open_with::{AppAssociation, OpenWithChooser};
    use crate::render::{open_with_chooser_extent, OPEN_WITH_MAX_ROWS};

    let theme = Theme::dark();
    let screen = Rect::new(0, 0, 800, 600);

    let mut last = 0;
    for count in [1usize, 2, 3, OPEN_WITH_MAX_ROWS, OPEN_WITH_MAX_ROWS + 12] {
        let (chooser, vp) = chooser_of(count);
        assert_eq!(chooser.candidates().len(), count);
        let (w, h) = (vp.width, vp.height);
        assert_eq!(
            chooser_rows(&chooser, vp),
            (0..count.min(OPEN_WITH_MAX_ROWS)).collect::<Vec<_>>(),
            "{count} candidates: the popup shows exactly the whole rows its extent was sized for"
        );
        // Growing the list grows the popup, up to the bound.
        if count <= OPEN_WITH_MAX_ROWS {
            assert!(
                h > last,
                "{count} candidates: a shorter list is a shorter popup"
            );
        } else {
            assert_eq!(
                h, last,
                "past the bound the popup stops growing and scrolls"
            );
        }
        last = h;
        // The width is its content's too, and never the letterbox proportion
        // of a screen it is not drawn over: every candidate's row, the title,
        // and the action band fit, and nothing else widens it.
        assert!(
            w < screen.width,
            "{count} candidates: a chooser of short names is not four fifths of the display"
        );
        assert!(
            w >= Scale::ONE.scale_length(200),
            "{count} candidates: nor a sliver"
        );
    }

    // A candidate whose name is longer than the floor widens the popup to hold
    // it; one that would outgrow the screen is clamped to it instead.
    let long = AppAssociation::new(
        "An Application With A Remarkably Long Display Name Indeed",
        "/System/Applications/Long.app",
        alloc::vec![],
    );
    let refs = alloc::vec![&long];
    let chooser = OpenWithChooser::new(&refs, "/f", "f").expect("one candidate");
    let (wide, _) = open_with_chooser_extent(&chooser, Scale::ONE, &theme, screen);
    let short = AppAssociation::new("A", "/System/Applications/A.app", alloc::vec![]);
    let refs = alloc::vec![&short];
    let brief = OpenWithChooser::new(&refs, "/f", "f").expect("one candidate");
    let (narrow, _) = open_with_chooser_extent(&brief, Scale::ONE, &theme, screen);
    assert!(wide > narrow, "the width is measured from what it draws");
    let narrow_screen = Rect::new(0, 0, 120, 600);
    let (clamped, _) = open_with_chooser_extent(&chooser, Scale::ONE, &theme, narrow_screen);
    assert!(
        clamped <= narrow_screen.width,
        "a popup never asks to be wider than the screen"
    );
}

/// The chooser's Open and Cancel actions are drawn and hit-tested through one
/// definition, and Open with no current candidate resolves to nothing.
#[test]
fn the_open_with_chooser_offers_open_and_cancel() {
    use crate::open_with::{AppAssociation, OpenWithChooser};
    use crate::render::{
        open_with_action_at, open_with_chooser_extent, open_with_row_at, OpenWithAction,
    };
    use tairix_geometry::Point;

    let theme = Theme::dark();
    let screen = Rect::new(0, 0, 800, 600);
    let app = AppAssociation::new("Viewer", "/System/Applications/Viewer.app", alloc::vec![]);
    let refs = alloc::vec![&app];
    let chooser = OpenWithChooser::new(&refs, "/f", "f").expect("one candidate");
    let (w, h) = open_with_chooser_extent(&chooser, Scale::ONE, &theme, screen);
    let vp = Rect::new(0, 0, w, h);

    // Both actions are reachable, and each resolves to itself.
    let found: alloc::vec::Vec<OpenWithAction> = (vp.top()..vp.bottom())
        .flat_map(|y| (vp.left()..vp.right()).map(move |x| Point::new(x, y)))
        .filter_map(|at| open_with_action_at(&chooser, vp, Scale::ONE, &theme, at))
        .collect();
    assert!(
        found.contains(&OpenWithAction::Open) && found.contains(&OpenWithAction::Cancel),
        "a chooser that cannot be left by a button is one Escape away from being stuck"
    );

    // The action band is not a candidate row, so a press on Open never also
    // selects a row.
    let on_open = (vp.top()..vp.bottom())
        .flat_map(|y| (vp.left()..vp.right()).map(move |x| Point::new(x, y)))
        .find(|at| {
            open_with_action_at(&chooser, vp, Scale::ONE, &theme, *at) == Some(OpenWithAction::Open)
        })
        .expect("Open is drawn");
    assert_eq!(
        open_with_row_at(&chooser, vp, Scale::ONE, &theme, on_open),
        None
    );
}

/// The quick submenu offers the highest-ranked candidates a plate can hold,
/// and the complete chooser still holds the rest.
#[test]
fn the_quick_open_with_candidates_are_the_top_of_the_ranked_list() {
    use crate::open_with::{quick_applications, AppAssociation, OPEN_WITH_QUICK_MAX};

    let apps: alloc::vec::Vec<AppAssociation> = (0..OPEN_WITH_QUICK_MAX + 5)
        .map(|n| {
            AppAssociation::new(
                alloc::format!("App{n}"),
                "/System/Applications/A.app",
                alloc::vec![],
            )
        })
        .collect();
    let ranked: alloc::vec::Vec<&AppAssociation> = apps.iter().collect();
    let quick = quick_applications(&ranked);
    assert_eq!(quick.len(), OPEN_WITH_QUICK_MAX, "bounded by the plate");
    let names: alloc::vec::Vec<&str> = quick.iter().map(|app| app.name()).collect();
    assert_eq!(
        names,
        ranked
            .iter()
            .take(OPEN_WITH_QUICK_MAX)
            .map(|app| app.name())
            .collect::<alloc::vec::Vec<&str>>(),
        "in the ranked order, so the first row is the best match"
    );
    // A shorter list is offered whole, and an empty one offers nothing.
    let two: alloc::vec::Vec<&AppAssociation> = apps.iter().take(2).collect();
    assert_eq!(quick_applications(&two).len(), 2);
    assert!(quick_applications(&[]).is_empty());
}

/// A row keeps its menu up under a secondary click only where its work is done
/// in place: the clipboard and selection verbs, and Display's views and orders.
#[test]
fn only_a_context_row_acting_in_place_keeps_its_menu_up() {
    use crate::chrome::{
        context_choice_from_item, context_menu, ContextChoice, ContextCommand, ContextMenuModel,
        ContextQuick,
    };
    use crate::open_with::{AppAssociation, OpenWithCandidate};
    use tairix_abi::window_ipc::AppMenuRowView;

    let viewer = AppAssociation::new("Viewer", "/System/Applications/Viewer.app", alloc::vec![]);
    let candidates = alloc::vec![OpenWithCandidate::of(&viewer)];
    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(2).expect("select notes.txt");
    let notes = Entry::file("notes.txt");
    let quick = ContextQuick {
        chosen: Some(&notes),
        candidates: &candidates,
        riscos: &[],
        riscos_choices: None,
        documents: &[],
    };
    let menu = context_menu(
        ContextMenuModel::for_browser(&browser, true),
        "Files",
        quick,
    )
    .expect("the rows fit");
    let mut kept = 0;
    for (row, _) in menu.rows() {
        let AppMenuRowView::Item(item) = row else {
            continue;
        };
        let in_place = match context_choice_from_item(item.id).expect("a row it declares") {
            ContextChoice::Command(command) => matches!(
                command,
                ContextCommand::Cut
                    | ContextCommand::Copy
                    | ContextCommand::SelectAll
                    | ContextCommand::ClearSelection
            ),
            ContextChoice::Display(_) | ContextChoice::SortBy(_) | ContextChoice::SortIn(_) => true,
            _ => false,
        };
        assert_eq!(item.repeatable, in_place, "{}", item.label);
        kept += usize::from(in_place);
    }
    assert!(kept > 0, "the menu offers rows that act in place");
}

/// The Rename row carries a pre-filled field and the "Open With…" row carries
/// the candidates, each only where its own row is actionable.
#[test]
fn the_context_menu_offers_its_quick_actions_only_where_the_row_can_act() {
    use crate::chrome::{
        context_menu, ContextCommand, ContextMenuModel, ContextQuick, CONTEXT_COMMANDS,
    };
    use crate::open_with::AppAssociation;
    use tairix_abi::window_ipc::AppMenuRowView;

    let viewer = AppAssociation::new("Viewer", "/System/Applications/Viewer.app", alloc::vec![]);
    let candidates = alloc::vec![crate::open_with::OpenWithCandidate::of(&viewer)];
    let mut browser = Browser::open_root(activation_source()).expect("root");
    browser.select(2).expect("select notes.txt");
    let model = ContextMenuModel::for_browser(&browser, true);
    let notes = Entry::file("notes.txt");
    let quick = ContextQuick {
        chosen: Some(&notes),
        candidates: &candidates,
        riscos: &[],
        riscos_choices: None,
        documents: &[],
    };
    let menu = context_menu(model, "Files", quick).expect("the rows fit");

    let rows: alloc::vec::Vec<(AppMenuRowView<'_>, Option<usize>)> = menu.rows().collect();
    let rename = rows
        .iter()
        .find_map(|(row, _)| match row {
            AppMenuRowView::Item(item) if item.label == ContextCommand::Rename.label() => {
                Some(*item)
            }
            _ => None,
        })
        .expect("the Rename row");
    let field = rename.entry.expect("it carries a field");
    assert_eq!(
        field.initial, "notes.txt",
        "pre-filled with the current name"
    );
    assert_ne!(field.id, rename.id, "and answering an id of its own");

    // The candidate is filed under the Open With… row, carries its bundle,
    // and the commands all come first.
    let open_with = rows
        .iter()
        .position(|(row, _)| {
            matches!(row, AppMenuRowView::Item(item) if item.label == ContextCommand::OpenWith.label())
        })
        .expect("the Open With… row");
    let (candidate, parent) = rows
        .iter()
        .find(|(row, _)| matches!(row, AppMenuRowView::Item(item) if item.label == "Viewer"))
        .expect("the candidate row");
    assert_eq!(*parent, Some(open_with));
    let AppMenuRowView::Item(candidate) = candidate else {
        panic!("the candidate is an item");
    };
    assert_eq!(
        candidate.icon,
        tairix_abi::window_ipc::AppMenuIconView::Bundle("/System/Applications/Viewer.app")
    );
    let last_command = rows
        .iter()
        .rposition(|(row, _)| {
            matches!(row, AppMenuRowView::Item(item)
                if CONTEXT_COMMANDS.iter().any(|c| c.label() == item.label))
        })
        .expect("a command row");
    assert!(
        rows.iter().position(
            |(row, _)| matches!(row, AppMenuRowView::Item(item) if item.label == "Viewer")
        ) > Some(last_command),
        "every command is pushed before any candidate, so a long list crowds none off the plate"
    );

    // An empty directory leaves nothing to act on, so neither quick action is
    // offered — a field could not commit a rename that cannot happen, and a
    // submenu could not open a file that is not selected.
    let mut empty = Browser::open_root(MockFs::fixture()).expect("root");
    empty.open_index(2).expect("enter System");
    empty.open_index(0).expect("enter the empty Fonts");
    let menu = context_menu(ContextMenuModel::for_browser(&empty, false), "Files", quick)
        .expect("the rows fit");
    assert!(
        menu.rows().all(|(row, _)| match row {
            AppMenuRowView::Item(item) => item.entry.is_none() && item.label != "Viewer",
            _ => true,
        }),
        "no field and no candidate where no row can act"
    );
}

// ---------------------------------------------------------------------------
// FM4b — the drawn toolbar: command dispatch, glyphs, and pointer resolution.
// ---------------------------------------------------------------------------

#[test]
fn the_view_command_steps_through_every_display_and_wraps() {
    use crate::layout::ViewMode;
    let mut mode = ViewMode::ALL[0];
    for expected in ViewMode::ALL
        .iter()
        .cycle()
        .skip(1)
        .take(ViewMode::ALL.len())
    {
        mode = mode.next();
        assert_eq!(mode, *expected);
    }
    assert_eq!(mode, ViewMode::ALL[0], "back where it began");
}

#[test]
fn sort_mode_next_cycles_through_all_eight_modes_and_wraps() {
    use crate::sort::SortMode;
    // The Sort command walks every (key, direction) once, in a fixed order,
    // then returns to the start — a total cycle with no unreachable mode.
    let start = SortMode::default_order();
    let mut mode = start;
    let mut seen = Vec::new();
    for _ in 0..8 {
        seen.push(mode);
        mode = mode.next();
    }
    // Back to the start after eight steps.
    assert_eq!(mode, start);
    // All eight are distinct.
    for (i, a) in seen.iter().enumerate() {
        for b in &seen[i + 1..] {
            assert_ne!(a, b, "sort cycle repeated a mode early");
        }
    }
    assert_eq!(seen.len(), 8);
}

#[test]
fn toolbar_command_icon_maps_each_command_to_a_distinct_glyph() {
    use crate::chrome::{ToolbarCommand, TOOLBAR_COMMANDS};
    use tairix_icon::IconKind;

    // Each command draws its own glyph and no two share one, so the toolbar
    // reads unambiguously.
    assert_eq!(ToolbarCommand::Back.icon(), IconKind::NavBack);
    assert_eq!(ToolbarCommand::Forward.icon(), IconKind::NavForward);
    assert_eq!(ToolbarCommand::Up.icon(), IconKind::NavUp);
    assert_eq!(ToolbarCommand::Refresh.icon(), IconKind::Refresh);
    assert_eq!(ToolbarCommand::ToggleView.icon(), IconKind::ViewToggle);
    assert_eq!(ToolbarCommand::Sort.icon(), IconKind::Sort);

    let icons: Vec<IconKind> = TOOLBAR_COMMANDS.iter().map(|c| c.icon()).collect();
    for (i, a) in icons.iter().enumerate() {
        for b in &icons[i + 1..] {
            assert_ne!(a, b, "two toolbar commands share a glyph");
        }
    }
}

#[test]
fn apply_command_drives_navigation_view_and_sort() {
    use crate::apply_command;
    use crate::chrome::ToolbarCommand;
    use crate::layout::ViewMode;

    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    // Back at the root has no history: a no-op, not an error, and no change.
    assert_eq!(apply_command(&mut browser, ToolbarCommand::Back), Ok(false));

    // The view command steps to the next display and reports a change.
    assert_eq!(browser.view_mode(), ViewMode::List);
    assert_eq!(
        apply_command(&mut browser, ToolbarCommand::ToggleView),
        Ok(true)
    );
    assert_eq!(browser.view_mode(), ViewMode::LargeIcons);

    // Sort advances to the next mode in the cycle.
    let before = browser.sort_mode();
    assert_eq!(apply_command(&mut browser, ToolbarCommand::Sort), Ok(true));
    assert_eq!(browser.sort_mode(), before.next());

    // Descend, then Up climbs back to the root. (The Sort above re-ordered the
    // listing, so find System by name rather than a fixed index.)
    let sys = browser
        .entries()
        .iter()
        .position(|e| e.name() == "System")
        .expect("fixture has System");
    browser.open_index(sys).expect("enter System");
    assert_eq!(browser.path().as_deref(), Some("/System"));
    assert_eq!(apply_command(&mut browser, ToolbarCommand::Up), Ok(true));
    assert!(!browser.can_go_up());

    // Back now returns to /System (there is history), reporting a change.
    assert_eq!(apply_command(&mut browser, ToolbarCommand::Back), Ok(true));
    assert_eq!(browser.path().as_deref(), Some("/System"));
}

#[test]
fn apply_command_refresh_fails_closed_and_leaves_the_browser_put() {
    use crate::apply_command;
    use crate::chrome::ToolbarCommand;

    // The root lists once (at open) and is refused on every later read.
    let mut fs = MockFs::fixture();
    fs.deny_after_first.insert("/".to_string());
    let mut browser = Browser::open_root(fs).expect("root lists once");
    let before: Vec<String> = names(&browser).iter().map(ToString::to_string).collect();

    // Refresh re-reads the root, which now fails closed; the error is surfaced
    // and the previously loaded listing is left exactly as it was.
    assert!(matches!(
        apply_command(&mut browser, ToolbarCommand::Refresh),
        Err(BrowseError::Source(_))
    ));
    assert_eq!(names(&browser), before);
}

#[test]
fn render_toolbar_command_at_resolves_enabled_commands_and_fails_closed() {
    use crate::chrome::ToolbarCommand;
    use crate::render::{chrome_height, toolbar_command_at, toolbar_height};
    use tairix_geometry::Point;

    let theme = Theme::dark();
    let vp = Rect::new(0, 0, 400, chrome_height(Scale::ONE, &theme, BAND) + 40);

    // Scan the toolbar strip's middle row and collect every command a click
    // resolves to, so the test does not depend on each tool's exact pixel x.
    let commands_along_toolbar = |browser: &Browser<MockFs>| -> Vec<ToolbarCommand> {
        let y = i32::try_from(toolbar_height(Scale::ONE, &theme) / 2).unwrap();
        let mut found = Vec::new();
        for x in 0..vp.width {
            if let Some(cmd) = toolbar_command_at(
                browser,
                Scale::ONE,
                &theme,
                vp,
                BAND,
                Point::new(i32::try_from(x).unwrap(), y),
            ) {
                if !found.contains(&cmd) {
                    found.push(cmd);
                }
            }
        }
        found
    };

    // At the root the three navigation tools are disabled, so a click on them
    // resolves to nothing (fail closed); the always-enabled tools resolve.
    let browser = Browser::open_root(MockFs::fixture()).expect("root");
    let at_root = commands_along_toolbar(&browser);
    assert!(!at_root.contains(&ToolbarCommand::Back));
    assert!(!at_root.contains(&ToolbarCommand::Forward));
    assert!(!at_root.contains(&ToolbarCommand::Up));
    assert!(at_root.contains(&ToolbarCommand::Refresh));
    assert!(at_root.contains(&ToolbarCommand::ToggleView));
    assert!(at_root.contains(&ToolbarCommand::Sort));

    // After descending, Back and Up become enabled and now resolve.
    let mut deep = Browser::open_root(MockFs::fixture()).expect("root");
    deep.open_index(2).expect("enter System");
    let at_deep = commands_along_toolbar(&deep);
    assert!(at_deep.contains(&ToolbarCommand::Back));
    assert!(at_deep.contains(&ToolbarCommand::Up));
    assert!(!at_deep.contains(&ToolbarCommand::Forward));

    // A click below the toolbar strip (the path bar / item area) is never a
    // toolbar command.
    assert_eq!(
        toolbar_command_at(
            &browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            Point::new(
                4,
                i32::try_from(toolbar_height(Scale::ONE, &theme)).unwrap()
            )
        ),
        None
    );
}

#[test]
fn render_manager_tool_at_resolves_new_folder_disjoint_from_the_read_only_commands() {
    use crate::chrome::{ManagerTool, ManagerToolModel, MANAGER_TOOLS};
    use crate::render::{manager_tool_at, toolbar_command_at, toolbar_height};
    use tairix_geometry::Point;

    // Every manager tool enabled, so the scan sees the full write-tool set
    // (the Empty Trash tool's own enable state is exercised separately).
    let tool_model = ManagerToolModel::new(true);

    let theme = Theme::dark();
    let vp = Rect::new(
        0,
        0,
        400,
        crate::render::chrome_height(Scale::ONE, &theme, BAND) + 40,
    );
    let browser = Browser::open_root(MockFs::fixture()).expect("root");
    let y = i32::try_from(toolbar_height(Scale::ONE, &theme) / 2).unwrap();

    // Scan the toolbar's middle row: the manager write tool resolves somewhere,
    // and no pixel resolves to *both* a read-only command and a write tool —
    // the two hit-tests cover disjoint regions.
    let mut saw_new_folder = false;
    for x in 0..vp.width {
        let point = Point::new(i32::try_from(x).unwrap(), y);
        let command = toolbar_command_at(&browser, Scale::ONE, &theme, vp, BAND, point);
        let tool = manager_tool_at(
            &browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            point,
            MANAGER_TOOLS,
            tool_model,
        );
        assert!(
            !(command.is_some() && tool.is_some()),
            "a pixel resolved to both a command and a write tool"
        );
        if tool == Some(ManagerTool::NewFolder) {
            saw_new_folder = true;
        }
    }
    assert!(
        saw_new_folder,
        "the New Folder tool is drawn and hit-testable"
    );

    // The read-only picker hands no write tools, so none is ever resolved —
    // the type separation keeps a write action out of the picker entirely.
    for x in 0..vp.width {
        let point = Point::new(i32::try_from(x).unwrap(), y);
        assert_eq!(
            manager_tool_at(
                &browser,
                Scale::ONE,
                &theme,
                vp,
                BAND,
                point,
                &[],
                tool_model
            ),
            None
        );
    }

    // A click below the toolbar strip is never a write tool either.
    assert_eq!(
        manager_tool_at(
            &browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            Point::new(
                4,
                i32::try_from(toolbar_height(Scale::ONE, &theme)).unwrap()
            ),
            MANAGER_TOOLS,
            tool_model,
        ),
        None
    );
}

#[test]
fn render_manager_tool_rect_is_the_forward_mirror_of_manager_tool_at() {
    use crate::chrome::{ManagerTool, ManagerToolModel, MANAGER_TOOLS};
    use crate::render::{manager_tool_at, manager_tool_rect};
    use tairix_geometry::Point;

    let tool_model = ManagerToolModel::new(true);

    let theme = Theme::dark();
    let vp = Rect::new(0, 0, 400, 200);
    let browser = Browser::open_root(MockFs::fixture()).expect("root");

    // The New Folder tool has a rect, and that rect's centre hit-tests back
    // to exactly the New Folder tool — paint, hit-test, and aim geometry are
    // one definition.
    let rect = manager_tool_rect(
        &browser,
        Scale::ONE,
        &theme,
        vp,
        BAND,
        MANAGER_TOOLS,
        ManagerTool::NewFolder,
    )
    .expect("the New Folder tool is laid out");
    let centre = Point::new(
        rect.left() + i32::try_from(rect.width).unwrap() / 2,
        rect.top() + i32::try_from(rect.height).unwrap() / 2,
    );
    assert_eq!(
        manager_tool_at(
            &browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            centre,
            MANAGER_TOOLS,
            tool_model
        ),
        Some(ManagerTool::NewFolder),
    );

    // The read-only picker (no write tools) never lays a write tool out.
    assert_eq!(
        manager_tool_rect(
            &browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            &[],
            ManagerTool::NewFolder
        ),
        None,
    );
}

#[test]
fn render_manager_tool_at_gates_empty_trash_on_the_model() {
    use crate::chrome::{ManagerTool, ManagerToolModel, MANAGER_TOOLS};
    use crate::render::{manager_tool_at, toolbar_height};
    use tairix_geometry::Point;

    let theme = Theme::dark();
    let vp = Rect::new(0, 0, 400, 200);
    let browser = Browser::open_root(MockFs::fixture()).expect("root");
    let y = i32::try_from(toolbar_height(Scale::ONE, &theme) / 2).unwrap();

    // With the model reporting the current directory is *not* a populated
    // Trash, the Empty Trash tool is drawn (its rect exists) but renders
    // disabled, so a click on it resolves to nothing — fail closed. The
    // always-enabled New Folder tool still resolves.
    let disabled = ManagerToolModel::new(false);
    let mut saw_new_folder = false;
    for x in 0..vp.width {
        let point = Point::new(i32::try_from(x).unwrap(), y);
        let tool = manager_tool_at(
            &browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            point,
            MANAGER_TOOLS,
            disabled,
        );
        assert_ne!(
            tool,
            Some(ManagerTool::EmptyTrash),
            "a disabled Empty Trash tool must never resolve to an action"
        );
        if tool == Some(ManagerTool::NewFolder) {
            saw_new_folder = true;
        }
    }
    assert!(saw_new_folder, "New Folder stays actionable");

    // With the model reporting a populated Trash, the same pixels resolve the
    // Empty Trash tool — it is enabled in exactly the same place it was drawn.
    let enabled = ManagerToolModel::new(true);
    let mut saw_empty_trash = false;
    for x in 0..vp.width {
        let point = Point::new(i32::try_from(x).unwrap(), y);
        if manager_tool_at(
            &browser,
            Scale::ONE,
            &theme,
            vp,
            BAND,
            point,
            MANAGER_TOOLS,
            enabled,
        ) == Some(ManagerTool::EmptyTrash)
        {
            saw_empty_trash = true;
        }
    }
    assert!(
        saw_empty_trash,
        "an enabled Empty Trash tool is hit-testable"
    );
}

#[test]
fn browser_navigate_to_jumps_to_an_off_spine_location_and_records_history() {
    // Start at `/System`; `/Users` is neither an ancestor nor a child of it,
    // so only the jump-to-arbitrary-location primitive can reach it.
    let start = crate::vfs::components_from_absolute_path("/System").expect("valid path");
    let mut browser = Browser::open_at(MockFs::fixture(), start).expect("System lists");
    assert_eq!(browser.path().as_deref(), Some("/System"));
    assert!(!browser.can_go_back());

    let moved = browser
        .navigate_to(vec!["Users".to_string()])
        .expect("Users lists");
    assert!(moved);
    assert_eq!(browser.path().as_deref(), Some("/Users"));
    assert_eq!(names(&browser), ["alice"]);
    // History records the move like any navigation, so Back returns to where
    // the jump started.
    assert!(browser.can_go_back());
    assert!(browser.go_back().expect("back to System"));
    assert_eq!(browser.path().as_deref(), Some("/System"));
}

#[test]
fn browser_navigate_to_the_current_directory_is_a_no_op() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    // Navigating to the directory already shown changes nothing and records no
    // history — a no-op, not an error.
    let moved = browser.navigate_to(Vec::new()).expect("no-op");
    assert!(!moved);
    assert!(!browser.can_go_back());
    assert_eq!(browser.path().as_deref(), Some("/"));
}

#[test]
fn browser_navigate_to_an_unlistable_location_fails_closed() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    // `/System/Security` exists but is capability-denied; the jump is refused
    // and the browser stays exactly where it was, with no history recorded.
    let target = crate::vfs::components_from_absolute_path("/System/Security").expect("valid");
    let result = browser.navigate_to(target);
    assert_eq!(
        result.err(),
        Some(BrowseError::Source(Errno::PermissionDenied))
    );
    assert_eq!(browser.path().as_deref(), Some("/"));
    assert!(!browser.can_go_back());
}

#[test]
fn a_new_folder_takes_the_first_free_number() {
    use crate::create::{NewEntry, NEW_FOLDER_BASE};

    let folder = |siblings: &[Entry]| NewEntry::Folder.suggest_name(siblings);
    assert_eq!(folder(&[]), NEW_FOLDER_BASE);
    assert_eq!(
        folder(&[Entry::directory("Documents"), Entry::file("notes.txt")]),
        NEW_FOLDER_BASE
    );
    assert_eq!(folder(&[Entry::directory(NEW_FOLDER_BASE)]), "New Folder 2");
    assert_eq!(
        folder(&[
            Entry::directory(NEW_FOLDER_BASE),
            Entry::directory("New Folder 2"),
            Entry::directory("New Folder 3"),
        ]),
        "New Folder 4"
    );
    // A gap is filled by the smallest free number, not the next after the
    // largest.
    assert_eq!(
        folder(&[
            Entry::directory(NEW_FOLDER_BASE),
            Entry::directory("New Folder 3"),
        ]),
        "New Folder 2"
    );
    // A file holds a name as surely as a folder does.
    assert_eq!(folder(&[Entry::file(NEW_FOLDER_BASE)]), "New Folder 2");
}

#[test]
fn only_the_exact_spelling_of_a_number_holds_it() {
    use crate::create::{NewEntry, NEW_FOLDER_BASE};

    // None of these is "New Folder 2", so none keeps it from being offered.
    let near_misses = [
        Entry::directory(NEW_FOLDER_BASE),
        Entry::directory("New Folder 02"),
        Entry::directory("New Folder  2"),
        Entry::directory("New Folder 2a"),
        Entry::directory("New Folder +2"),
        Entry::directory("New Folder "),
        Entry::directory("New Folders 2"),
        Entry::directory("new folder 2"),
        Entry::directory("New Folder 1"),
        Entry::directory("New Folder 99999999999999999999999999"),
    ];
    assert_eq!(NewEntry::Folder.suggest_name(&near_misses), "New Folder 2");
}

#[test]
fn a_new_document_is_numbered_before_its_extension() {
    use crate::create::NewEntry;
    use crate::media::{BlankDocument, MediaType};

    let text = BlankDocument::of(MediaType::TextPlain).expect("text starts empty");
    let document = |siblings: &[Entry]| NewEntry::Document(text).suggest_name(siblings);
    assert_eq!(document(&[]), "New Text Document.txt");
    // A folder of the bare stem does not hold the document's name.
    assert_eq!(
        document(&[Entry::directory("New Text Document")]),
        "New Text Document.txt"
    );
    assert_eq!(
        document(&[
            Entry::file("New Text Document.txt"),
            Entry::file("New Text Document 2.txt"),
        ]),
        "New Text Document 3.txt"
    );
    // Another extension is another name.
    assert_eq!(
        document(&[Entry::file("New Text Document.md")]),
        "New Text Document.txt"
    );
}

#[test]
fn a_listing_holding_every_number_gets_the_one_past_it() {
    use alloc::format;

    use crate::create::{NewEntry, NEW_FOLDER_BASE};

    let count = 20_000;
    let mut siblings = alloc::vec![Entry::directory(NEW_FOLDER_BASE)];
    siblings.extend(
        (2..=count)
            .rev()
            .map(|n| Entry::directory(format!("New Folder {n}"))),
    );
    assert_eq!(
        NewEntry::Folder.suggest_name(&siblings),
        format!("New Folder {}", count + 1)
    );
}

// --- FM8b: the Properties window's facts + chosen_target_path -------------

use crate::properties::Properties;
use crate::render::{general_facts, mode_reading_for_test};
use tairix_abi::fs::{FileId, FileStat};
use tairix_abi::NodeTimes;

/// A `FileStat` fixture with the given kind and mode; a 1.5 KiB file taking
/// 4 KiB on disk, owned by uid 1000 / gid 100, with a kept access time left at
/// the epoch (so the blank-stamp path is exercised).
fn props_stat(kind: FileKind, mode: u32) -> FileStat {
    FileStat {
        kind,
        acl: false,
        nlink: 1,
        size: 1536,
        allocated: 4096,
        mode,
        uid: 1000,
        gid: 100,
        id: FileId::NONE,
        times: NodeTimes {
            created: Time64::from_secs(1_609_459_200),
            modified: Time64::from_secs(1_609_459_200 + 3661),
            accessed: Time64::UNIX_EPOCH,
            changed: Time64::from_secs(1_700_000_000),
        },
        content_gen: 0,
    }
}

#[test]
fn the_general_section_states_every_fact_in_order_from_the_model() {
    let props = Properties::from_stat(
        "notes.txt",
        crate::entry::EntryKind::File,
        &props_stat(FileKind::Regular, 0o644),
    );
    let facts = general_facts(&props);
    // A file stores no target, so it shows no alias row.
    let labels: Vec<&str> = facts.iter().map(|(label, _)| *label).collect();
    assert_eq!(
        labels,
        ["Kind", "Size", "Created", "Modified", "Accessed", "Changed"]
    );
    let value = |name: &str| -> String {
        facts
            .iter()
            .find(|(label, _)| *label == name)
            .map(|(_, v)| v.clone())
            .expect("fact present")
    };
    assert_eq!(value("Kind"), "File");
    assert_eq!(value("Size"), "1.5 KiB (4.0 KiB on disk)");
    assert_eq!(value("Modified"), "2021-01-01 01:01:01");
    // A stamp the backing does not keep renders blank, never a fabricated
    // wall time.
    assert_eq!(value("Accessed"), "");
    assert_eq!(mode_reading_for_test(&props), "-rw-r--r-- (0644)");
}

#[test]
fn a_bundle_reads_as_an_application_yet_keeps_a_directory_mode() {
    // A `<Name>.app` bundle is labelled "Application" but is a directory on
    // disk, so the mode reading still leads with `d`.
    let props = Properties::from_stat(
        "Editor.app",
        crate::entry::EntryKind::Bundle,
        &props_stat(FileKind::Directory, 0o755),
    );
    let facts = general_facts(&props);
    let kind = facts
        .iter()
        .find(|(label, _)| *label == "Kind")
        .map(|(_, value)| value.clone());
    assert_eq!(kind.as_deref(), Some("Application"));
    assert_eq!(mode_reading_for_test(&props), "drwxr-xr-x (0755)");
}

/// An alias says what it points at. Without the row a broken one gave a reader
/// nothing to explain why it is broken, and a working one nothing to say where
/// it goes.
#[test]
fn the_general_section_shows_where_an_alias_points_and_only_for_an_alias() {
    use crate::entry::LinkTarget;

    let props = Properties::from_stat(
        "Documents",
        crate::entry::EntryKind::Link(LinkTarget::Directory),
        &props_stat(FileKind::Symlink, 0o777),
    )
    .with_target("../Storage/docs");
    let facts = general_facts(&props);
    let labels: Vec<&str> = facts.iter().map(|(label, _)| *label).collect();
    assert_eq!(
        labels.first().copied(),
        Some("Kind"),
        "the kind still leads"
    );
    assert_eq!(
        labels.get(1).copied(),
        Some("Alias to"),
        "and the target reads beside it"
    );
    let target = facts
        .iter()
        .find(|(label, _)| *label == "Alias to")
        .expect("the row");
    assert_eq!(
        target.1, "../Storage/docs",
        "the spelling the link holds, verbatim"
    );

    let hiding = Properties::from_stat(
        "Documents",
        crate::entry::EntryKind::Link(LinkTarget::Directory),
        &props_stat(FileKind::Symlink, 0o777),
    )
    .with_target("../a\u{202e}b");
    assert!(
        general_facts(&hiding)
            .iter()
            .any(|(label, value)| *label == "Alias to" && value == "../a\u{fffd}b"),
        "what hides in a target is shown"
    );

    // A link with no target attached shows no row rather than an empty one.
    let unattached = Properties::from_stat(
        "gone",
        crate::entry::EntryKind::Link(LinkTarget::Dangling),
        &props_stat(FileKind::Symlink, 0o777),
    );
    assert!(general_facts(&unattached)
        .iter()
        .all(|(label, _)| *label != "Alias to"));
}

#[test]
fn chosen_target_path_spells_the_chosen_node_and_is_none_without_one() {
    let mut browser = Browser::open_root(MockFs::fixture()).expect("root");
    // Default sort: the four view-binding directories in name order.
    browser
        .select(
            browser
                .entries()
                .iter()
                .position(|e| e.name() == "System")
                .expect("System listed"),
        )
        .expect("select System");
    assert_eq!(
        browser.chosen_target_path(),
        Some(Ok("/System".to_string()))
    );

    // Nested: the path reflects the current directory, not just the leaf.
    let system = browser
        .entries()
        .iter()
        .position(|e| e.name() == "System")
        .expect("System listed");
    browser.open_index(system).expect("descend into System");
    assert_eq!(browser.chosen_target_path(), None, "nothing chosen yet");
    browser.select(0).expect("the first entry");
    let first = focused(&browser)
        .map(Entry::name)
        .expect("a selection")
        .to_string();
    assert_eq!(
        browser.chosen_target_path(),
        Some(Ok(alloc::format!("/System/{first}")))
    );

    // The empty /System/Fonts has no selection, hence no target path.
    let mut b2 = Browser::open_root(MockFs::fixture()).expect("root");
    b2.open_index(
        b2.entries()
            .iter()
            .position(|e| e.name() == "System")
            .unwrap(),
    )
    .expect("enter System");
    b2.open_index(
        b2.entries()
            .iter()
            .position(|e| e.name() == "Fonts")
            .unwrap(),
    )
    .expect("enter Fonts");
    assert_eq!(b2.chosen_target_path(), None);
}

// --- The Properties window: fields, toggles, ownership, attributes --------

use crate::properties::{Attribute, Attributes};
use crate::render::{
    draw_properties_window, permission_cells, properties_attr_editor_rect, properties_hit,
    properties_owner_editor_rect, properties_permissions_key, properties_reveal,
    properties_scroll_pointer, properties_scroll_wheel, properties_window_extent, AttrAction,
    Identity, OwnerField, PermsCursor, PermsKeyed, PermsPanel, PropertiesControls, PropertiesFrame,
    PropertiesStrip, PropertiesTab, PropertiesTarget, PropertiesView, SectionsShown,
    PERMISSION_BITS,
};
use crate::ScrollColumn;
use tairix_controls::text::TextField;
use tairix_geometry::Point;
use tairix_input::{Key, NamedKey};

/// The window the Properties surface is laid out in for these tests: the
/// extent it actually opens at, so what is asserted is what a user sees.
fn props_window() -> Rect {
    let (w, h) = properties_window_extent(PropertiesStrip::Node, Scale::ONE, &Theme::dark());
    Rect::new(0, 0, w, h)
}

/// A file with the attribute set a test needs.
fn props_with(attributes: Attributes) -> Properties {
    Properties::from_stat(
        "notes.txt",
        crate::entry::EntryKind::File,
        &props_stat(FileKind::Regular, 0o644),
    )
    .with_attributes(attributes)
}

/// `count` attributes, keyed apart so a row can be told from its neighbours.
fn some_attributes(count: usize) -> Attributes {
    Attributes::Visible(
        (0..count)
            .map(|n| {
                Attribute::new(
                    alloc::format!("user.k{n}"),
                    alloc::format!("value {n}").into_bytes(),
                )
            })
            .collect(),
    )
}

/// What the identity band of the window these tests lay out names.
fn props_identity() -> Identity<'static> {
    Identity {
        name: "notes.txt",
        detail: "Text document · 0 B",
        art: IconRequest::kind(IconKind::Text),
    }
}

/// The controls a window with nothing being typed into draws.
fn resting<'a>(
    bar: &'a ScrollColumn,
    editor: &'a TextField,
    perms: &'a PermsPanel,
) -> PropertiesControls<'a> {
    PropertiesControls {
        identity: props_identity(),
        can_chown: true,
        owner: None,
        attribute: editor,
        scrollbar: bar.scrollbar(),
        perms,
        drive: None,
    }
}

/// What a window with nothing being typed into composes its Permissions
/// section from, kept in `perms`.
fn shown(perms: &PermsPanel, can_chown: bool) -> SectionsShown<'_> {
    SectionsShown {
        can_chown,
        owner: None,
        panel: perms,
        drive: None,
    }
}

/// What a scan of every section found, grouped by the kind of control.
struct Scanned {
    /// Each permission toggle's bounding box, taken from the hit-test itself —
    /// so this measures the grid a user can actually press.
    toggles: BTreeMap<u32, (i32, i32, i32, i32)>,
    owners: BTreeSet<OwnerField>,
    rows: BTreeSet<usize>,
    actions: BTreeSet<AttrAction>,
    tabs: BTreeSet<PropertiesTab>,
    editor_points: usize,
}

/// Scan every section of the window, gathering what each resolved and
/// asserting as it goes that no section resolved another's controls.
///
/// `editor` is the attribute editor's rectangle, so an action button resolved
/// over it can be caught where it is found.
fn scan_every_section(props: &Properties, window: Rect, editor: Rect) -> Scanned {
    let mut found = Scanned {
        toggles: BTreeMap::new(),
        owners: BTreeSet::new(),
        rows: BTreeSet::new(),
        actions: BTreeSet::new(),
        tabs: BTreeSet::new(),
        editor_points: 0,
    };
    // A drive's strip offers every section, so scanning it reaches them all.
    for tab in PropertiesStrip::Drive.tabs().iter().copied() {
        let view = PropertiesView {
            strip: PropertiesStrip::Drive,
            tab,
            ..PropertiesView::default()
        };
        for (at, target) in scan(props, view, window) {
            match target {
                PropertiesTarget::Tab(named) => {
                    found.tabs.insert(named);
                }
                PropertiesTarget::Permission(bit) => {
                    assert_eq!(tab, PropertiesTab::Permissions, "a toggle off its own tab");
                    assert!(PERMISSION_BITS.contains(&bit), "resolved a non-grid bit");
                    let cell = found.toggles.entry(bit).or_insert((at.x, at.y, at.x, at.y));
                    cell.0 = cell.0.min(at.x);
                    cell.1 = cell.1.min(at.y);
                    cell.2 = cell.2.max(at.x);
                    cell.3 = cell.3.max(at.y);
                }
                PropertiesTarget::Owner(which) => {
                    assert_eq!(tab, PropertiesTab::Permissions, "an owner off its own tab");
                    found.owners.insert(which);
                }
                PropertiesTarget::Attribute(index) => {
                    assert_eq!(tab, PropertiesTab::Attributes, "a row off its own tab");
                    found.rows.insert(index);
                }
                PropertiesTarget::Action(action) => {
                    assert_eq!(tab, PropertiesTab::Attributes, "an action off its own tab");
                    found.actions.insert(action);
                    assert!(
                        at.x >= editor.left() + i32::try_from(editor.width).unwrap(),
                        "an action button overlaps the editor it sits beside"
                    );
                }
                PropertiesTarget::Editor => {
                    assert_eq!(tab, PropertiesTab::Attributes, "the editor off its own tab");
                    found.editor_points += 1;
                }
                PropertiesTarget::Title => {
                    assert_eq!(tab, PropertiesTab::Drive, "the title off its own tab");
                }
            }
        }
    }
    found
}

/// Every target the window resolves over its whole surface, in scan order.
fn scan(props: &Properties, view: PropertiesView, window: Rect) -> Vec<(Point, PropertiesTarget)> {
    let theme = Theme::dark();
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let editor = TextField::new();
    let controls = resting(&bar, &editor, &perms_panel);
    let mut found = Vec::new();
    for y in 0..i32::try_from(window.height).unwrap() {
        for x in 0..i32::try_from(window.width).unwrap() {
            let at = Point::new(x, y);
            if let Some(target) =
                properties_hit(props, view, &controls, window, Scale::ONE, &theme, at)
            {
                found.push((at, target));
            }
        }
    }
    found
}

/// A node's strip offers its own three sections and resolves a press on each
/// tab to that tab, though the drive's strip seats one more ahead of them.
#[test]
fn a_nodes_strip_resolves_only_its_own_three_tabs() {
    let props = props_with(some_attributes(1));
    let window = props_window();
    let theme = Theme::dark();
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let editor = TextField::new();
    let controls = resting(&bar, &editor, &perms_panel);
    let band = crate::render::identity_height(Scale::ONE, &theme);
    let mut tabs = BTreeSet::new();
    for y in i32::try_from(band).unwrap()..i32::try_from(band + 40).unwrap() {
        for x in 0..i32::try_from(window.width).unwrap() {
            let at = Point::new(x, y);
            if let Some(PropertiesTarget::Tab(tab)) = properties_hit(
                &props,
                PropertiesView::default(),
                &controls,
                window,
                Scale::ONE,
                &theme,
                at,
            ) {
                tabs.insert(tab);
            }
        }
    }
    assert_eq!(
        tabs,
        PropertiesStrip::Node.tabs().iter().copied().collect(),
        "a node's window offers no Drive section"
    );
}

/// One scan of each drawn section, asserting everything the window's geometry
/// must get right at once.
///
/// Every point of the client is resolved on every tab, which is the only way
/// to show that each control is reachable, that none overlaps another, that a
/// press on nothing resolves to nothing, and that a section resolves *only*
/// its own controls — a press cannot reach a toggle on a tab the user is not
/// looking at. It is one test rather than five because the scan is what costs
/// — the font client memoises behind a process-wide lock, so several of these
/// serialise against each other and each pays for the rest.
#[test]
fn each_section_resolves_every_control_it_draws_and_nothing_else() {
    let props = props_with(some_attributes(3));
    let window = props_window();
    let theme = Theme::dark();
    let field = properties_attr_editor_rect(window, Scale::ONE, &theme).expect("a field");

    let Scanned {
        toggles,
        owners,
        rows,
        actions,
        tabs,
        editor_points,
    } = scan_every_section(&props, window, field);

    assert_eq!(
        tabs,
        PropertiesTab::ALL.into_iter().collect(),
        "every section is reachable from every other"
    );
    assert_eq!(
        toggles.len(),
        PERMISSION_BITS.len(),
        "every settable bit has a reachable toggle"
    );
    for cell in toggles.values() {
        assert!(
            cell.2 - cell.0 >= 3 && cell.3 - cell.1 >= 3,
            "checkbox too small to hit"
        );
    }
    // The layout this replaced crammed nine boxes one glyph apart, so they
    // piled on top of one another.
    let cells: Vec<&(i32, i32, i32, i32)> = toggles.values().collect();
    for (i, a) in cells.iter().enumerate() {
        for b in &cells[i + 1..] {
            let disjoint_x = a.2 < b.0 || b.2 < a.0;
            let disjoint_y = a.3 < b.1 || b.3 < a.1;
            assert!(disjoint_x || disjoint_y, "permission checkboxes overlap");
        }
    }
    assert_eq!(
        owners,
        [OwnerField::Uid, OwnerField::Gid].into_iter().collect(),
        "both owning ids are reachable"
    );
    assert_eq!(rows, [0, 1, 2].into_iter().collect());
    assert_eq!(
        actions,
        [AttrAction::Set, AttrAction::Remove].into_iter().collect(),
        "a set the user cannot apply and a row they cannot remove are both dead ends"
    );
    assert!(editor_points > 0, "the field must be clickable to focus");

    // A press outside the client resolves nothing.
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let empty = TextField::new();
    assert_eq!(
        properties_hit(
            &props,
            PropertiesView::default(),
            &resting(&bar, &empty, &perms_panel),
            window,
            Scale::ONE,
            &theme,
            Point::new(-5, -5)
        ),
        None
    );
}

/// The controls a session without `CAP_FS_CHOWN` draws, with nothing being
/// typed into.
fn refused<'a>(
    bar: &'a ScrollColumn,
    editor: &'a TextField,
    perms: &'a PermsPanel,
) -> PropertiesControls<'a> {
    PropertiesControls {
        can_chown: false,
        ..resting(bar, editor, perms)
    }
}

/// A session that may not reassign an owner is shown the cell refused, so a
/// press on it resolves to nothing rather than opening an editor whose commit
/// could only be refused.
#[test]
fn an_ownership_value_resolves_only_for_a_session_that_may_reassign_it() {
    let props = props_with(Attributes::Unsupported);
    let window = props_window();
    let theme = Theme::dark();
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let empty = TextField::new();
    let view = PropertiesView {
        tab: PropertiesTab::Permissions,
        ..PropertiesView::default()
    };
    let cell = properties_owner_editor_rect(
        &props,
        PropertiesView::default(),
        shown(&perms_panel, true),
        (window, Scale::ONE, &theme),
        OwnerField::Uid,
    )
    .expect("the row fits the window it opens at");
    let at = Point::new(cell.left() + 2, cell.top() + 2);
    assert_eq!(
        properties_hit(
            &props,
            view,
            &resting(&bar, &empty, &perms_panel),
            window,
            Scale::ONE,
            &theme,
            at
        ),
        Some(PropertiesTarget::Owner(OwnerField::Uid))
    );
    assert_eq!(
        properties_hit(
            &props,
            view,
            &refused(&bar, &empty, &perms_panel),
            window,
            Scale::ONE,
            &theme,
            at
        ),
        None,
        "without CAP_FS_CHOWN the cell is refused, not a control"
    );
    // The capability-free toggles stay reachable either way.
    let perm = scan_first_permission(&props, view, window);
    assert!(
        properties_hit(
            &props,
            view,
            &refused(&bar, &empty, &perms_panel),
            window,
            Scale::ONE,
            &theme,
            perm
        )
        .is_some(),
        "a mode bit is editable without the chown capability"
    );
}

/// Regression: a press on the id editor being typed into resolved to its
/// ownership cell, and opening that cell again reset the editor to the stored
/// id — so clicking into the field threw the typing away.
#[test]
fn a_press_on_the_open_id_editor_leaves_the_typing_alone() {
    let props = props_with(Attributes::Unsupported);
    let window = props_window();
    let theme = Theme::dark();
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let empty = TextField::new();
    let typing = TextField::new().with_text("10");
    let editing = PropertiesControls {
        owner: Some((OwnerField::Uid, &typing)),
        ..resting(&bar, &empty, &perms_panel)
    };
    let hit = |controls: PropertiesControls<'_>, at: Point| {
        properties_hit(
            &props,
            perms_view(),
            &controls,
            window,
            Scale::ONE,
            &theme,
            at,
        )
    };
    let uid = properties_owner_editor_rect(
        &props,
        PropertiesView::default(),
        shown(&perms_panel, true),
        (window, Scale::ONE, &theme),
        OwnerField::Uid,
    )
    .expect("the row fits");
    let gid = properties_owner_editor_rect(
        &props,
        PropertiesView::default(),
        shown(&perms_panel, true),
        (window, Scale::ONE, &theme),
        OwnerField::Gid,
    )
    .expect("the row fits");
    let into = |rect: Rect| Point::new(rect.left() + 2, rect.top() + 2);
    assert_eq!(hit(editing, into(uid)), None, "the field keeps its typing");
    assert_eq!(
        hit(editing, into(gid)),
        Some(PropertiesTarget::Owner(OwnerField::Gid)),
        "the other id still opens"
    );
    assert_eq!(
        hit(resting(&bar, &empty, &perms_panel), into(uid)),
        Some(PropertiesTarget::Owner(OwnerField::Uid))
    );
}

/// The first point on the permissions toggles, found down the column every
/// control in the section begins at — the ownership cells share it — rather
/// than by scanning the whole client.
fn scan_first_permission(props: &Properties, view: PropertiesView, window: Rect) -> Point {
    let theme = Theme::dark();
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let empty = TextField::new();
    let controls = resting(&bar, &empty, &perms_panel);
    let column = properties_owner_editor_rect(
        props,
        PropertiesView::default(),
        shown(&perms_panel, true),
        (window, Scale::ONE, &theme),
        OwnerField::Uid,
    )
    .expect("the section is seated at the window's own open size")
    .left();
    (0..i32::try_from(window.height).unwrap())
        .map(|y| Point::new(column, y))
        .find(|at| {
            matches!(
                properties_hit(props, view, &controls, window, Scale::ONE, &theme, *at),
                Some(PropertiesTarget::Permission(_))
            )
        })
        .expect("the toggles must be reachable at the window's own open size")
}

/// The sections walk without wrapping, and a strip index round-trips to the
/// section it names, in both strips.
#[test]
fn the_section_strip_walks_without_wrapping_past_either_end() {
    assert_eq!(PropertiesTab::default(), PropertiesTab::General);
    assert_eq!(PropertiesStrip::default(), PropertiesStrip::Node);
    for strip in [PropertiesStrip::Node, PropertiesStrip::Drive] {
        for (index, tab) in strip.tabs().iter().copied().enumerate() {
            assert_eq!(strip.at(index), Some(tab));
            assert_eq!(strip.index_of(tab), index);
            assert!(!tab.label().is_empty());
        }
        assert_eq!(strip.at(strip.tabs().len()), None);
        assert_eq!(
            strip.stepped(strip.first(), -1),
            strip.first(),
            "a walk off the leading end stays put"
        );
        assert_eq!(
            strip.stepped(PropertiesTab::Attributes, 1),
            PropertiesTab::Attributes,
            "a walk off the trailing end stays put"
        );
        assert_eq!(
            strip.stepped(strip.first(), i32::MAX),
            PropertiesTab::Attributes
        );
        assert_eq!(
            strip.stepped(PropertiesTab::Attributes, i32::MIN),
            strip.first()
        );
    }
    assert_eq!(
        PropertiesStrip::Node.tabs(),
        [
            PropertiesTab::General,
            PropertiesTab::Permissions,
            PropertiesTab::Attributes
        ]
    );
    assert_eq!(PropertiesStrip::Drive.first(), PropertiesTab::Drive);
    assert_eq!(
        PropertiesStrip::Drive.stepped(PropertiesTab::Drive, 1),
        PropertiesTab::General
    );
    assert_eq!(
        PropertiesStrip::Node.index_of(PropertiesTab::Drive),
        0,
        "a section the strip does not offer reads as its first"
    );
}

/// The attributes the list shows any part of at `scroll`, top to bottom,
/// found by pressing down the rows' own column rather than by re-deriving
/// where the band sits.
fn attributes_seen(props: &Properties, window: Rect, scroll: u64) -> Vec<usize> {
    let theme = Theme::dark();
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let empty = TextField::new();
    let view = PropertiesView {
        tab: PropertiesTab::Attributes,
        scroll,
        ..PropertiesView::default()
    };
    let mut found = Vec::new();
    for y in 0..i32::try_from(window.height).unwrap() {
        if let Some(PropertiesTarget::Attribute(index)) = properties_hit(
            props,
            view,
            &resting(&bar, &empty, &perms_panel),
            window,
            Scale::ONE,
            &theme,
            Point::new(12, y),
        ) {
            if found.last() != Some(&index) {
                found.push(index);
            }
        }
    }
    found
}

/// Scrolled on, a row names a later attribute — the scroll is what maps a
/// pressed row to the attribute under it — a row the list's edge cuts is found
/// where it shows, and the end of the list names nothing past its last row.
#[test]
fn a_scrolled_attribute_list_names_the_row_under_the_press() {
    let props = props_with(some_attributes(20));
    let window = props_window();
    let row = crate::render::row_height(Scale::ONE, &Theme::dark());
    let top = attributes_seen(&props, window, 0);
    assert_eq!(top.first(), Some(&0));
    assert!(
        top.len() < 20,
        "twenty attributes outgrow the band: {top:?}"
    );
    let down = attributes_seen(&props, window, u64::from(row));
    assert_eq!(
        down.first(),
        Some(&1),
        "a row down, the first row is the second"
    );
    let part = attributes_seen(&props, window, u64::from(row / 2));
    assert_eq!(&part[..2], &[0, 1], "the row the top edge cuts is found");
    assert!(
        part.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "and every row below it in turn: {part:?}"
    );
    let end = attributes_seen(&props, window, u64::MAX);
    assert_eq!(end.last(), Some(&19), "the end rests on the last row");

    // A list that fits its band has nowhere to scroll to.
    let short = props_with(some_attributes(3));
    assert_eq!(
        attributes_seen(&short, window, u64::from(row)),
        vec![0, 1, 2]
    );
}

#[test]
fn permission_bits_are_the_nine_settable_rwx_bits_row_major() {
    // Owner, group, other triads, each read/write/execute — the familiar
    // `rwx` set, and their union is exactly the low nine bits (0o777).
    assert_eq!(
        PERMISSION_BITS,
        [0o400, 0o200, 0o100, 0o040, 0o020, 0o010, 0o004, 0o002, 0o001]
    );
    let union = PERMISSION_BITS.iter().fold(0u32, |acc, &b| acc | b);
    assert_eq!(union, 0o777);
    // All nine bits are distinct.
    let set: BTreeSet<u32> = PERMISSION_BITS.iter().copied().collect();
    assert_eq!(set.len(), PERMISSION_BITS.len());
}

#[test]
fn permission_cells_report_exactly_the_set_rwx_bits() {
    // A clear mode shows no cell; a full 0o777 shows all nine.
    assert_eq!(permission_cells(0o000), [false; 9]);
    assert_eq!(permission_cells(0o777), [true; 9]);
    // 0o644 = owner rw-, group r--, other r--.
    assert_eq!(
        permission_cells(0o644),
        [true, true, false, true, false, false, true, false, false]
    );
    // 0o755 = owner rwx, group r-x, other r-x.
    assert_eq!(
        permission_cells(0o755),
        [true, true, true, true, false, true, true, false, true]
    );
    // The setuid/setgid/sticky and file-type bits are not part of the control:
    // 0o4755 reads the same nine cells as 0o755.
    assert_eq!(permission_cells(0o4755), permission_cells(0o755));
    assert_eq!(permission_cells(0o170_755), permission_cells(0o755));
}

#[test]
fn a_window_too_small_for_a_band_resolves_and_draws_nothing_there() {
    let props = props_with(some_attributes(2));
    let theme = Theme::dark();
    // A window dragged smaller than any of its bands places no control off
    // its own surface and offers no editor to type into.
    let tiny = Rect::new(0, 0, 20, 16);
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let empty = TextField::new();
    for tab in PropertiesTab::ALL {
        let view = PropertiesView {
            tab,
            ..PropertiesView::default()
        };
        for y in 0..i32::try_from(tiny.height).unwrap() {
            for x in 0..i32::try_from(tiny.width).unwrap() {
                assert_eq!(
                    properties_hit(
                        &props,
                        view,
                        &resting(&bar, &empty, &perms_panel),
                        tiny,
                        Scale::ONE,
                        &theme,
                        Point::new(x, y)
                    ),
                    None
                );
            }
        }
    }
    for tab in PropertiesTab::ALL {
        let view = PropertiesView {
            tab,
            ..PropertiesView::default()
        };
        let mut scroll = ScrollColumn::new();
        assert!(!properties_scroll_wheel(
            &mut scroll,
            &props,
            view,
            shown(&perms_panel, true),
            (tiny, Scale::ONE, &theme),
            (0, DETENT),
            &mut tairix_controls::damage::sink()
        ));
        assert_eq!(scroll.offset(), 0, "{tab:?} has nothing to scroll");
    }
    assert_eq!(properties_attr_editor_rect(tiny, Scale::ONE, &theme), None);
    assert_eq!(
        properties_owner_editor_rect(
            &props,
            PropertiesView::default(),
            shown(&perms_panel, true),
            (tiny, Scale::ONE, &theme),
            OwnerField::Uid
        ),
        None
    );
}

#[test]
fn each_owning_id_carries_the_editor_it_opens_inside_the_client() {
    let perms_panel = PermsPanel::default();
    let window = props_window();
    let theme = Theme::dark();
    let props = props_with(Attributes::Unsupported);
    for field in [OwnerField::Uid, OwnerField::Gid] {
        let rect = properties_owner_editor_rect(
            &props,
            PropertiesView::default(),
            shown(&perms_panel, true),
            (window, Scale::ONE, &theme),
            field,
        )
        .expect("the row fits the window it opens at");
        assert!(rect.width > 0 && rect.height > 0);
        assert!(rect.left() >= window.left());
        assert!(
            rect.left() + i32::try_from(rect.width).unwrap()
                <= window.left() + i32::try_from(window.width).unwrap(),
            "the editor never runs past the client it is drawn in"
        );
        assert_eq!(
            rect.height,
            Scale::ONE.scale_length(theme.metrics().control_height),
            "an ownership cell is a control plate, not a text row"
        );
    }
    // Each owning id gets its own labelled row, one below the other.
    let uid = properties_owner_editor_rect(
        &props,
        PropertiesView::default(),
        shown(&perms_panel, true),
        (window, Scale::ONE, &theme),
        OwnerField::Uid,
    )
    .expect("uid");
    let gid = properties_owner_editor_rect(
        &props,
        PropertiesView::default(),
        shown(&perms_panel, true),
        (window, Scale::ONE, &theme),
        OwnerField::Gid,
    )
    .expect("gid");
    assert_eq!(uid.left(), gid.left());
    assert!(gid.top() > uid.top());
}

/// The window's frame is resolved from the client alone, so which fields a
/// node happens to show never moves a control under the pointer — the defect
/// the old single-column layout had, where an alias row pushed every band
/// below it down a line.
#[test]
fn the_frame_does_not_move_with_the_node_it_describes() {
    use crate::entry::LinkTarget;

    let theme = Theme::dark();
    let window = props_window();
    let link = Properties::from_stat(
        "Documents",
        crate::entry::EntryKind::Link(LinkTarget::Directory),
        &props_stat(FileKind::Symlink, 0o777),
    )
    .with_target("/Storage/docs")
    .with_attributes(Attributes::Unsupported);
    let plain = props_with(Attributes::Unsupported);
    assert!(
        link.target().is_some() && plain.target().is_none(),
        "the two nodes must differ in their field set for this to mean anything"
    );

    let perms_view = PropertiesView {
        tab: PropertiesTab::Permissions,
        ..PropertiesView::default()
    };
    assert_eq!(
        scan_first_permission(&link, perms_view, window),
        scan_first_permission(&plain, perms_view, window),
        "the grid sits in the same place whatever the node shows above it"
    );
    assert_eq!(
        properties_attr_editor_rect(window, Scale::ONE, &theme),
        properties_attr_editor_rect(window, Scale::ONE, &theme)
    );
}

/// The identity band names its node with what hides in the name shown, so a
/// direction override cannot make it read as another.
#[test]
fn the_identity_band_shows_what_hides_in_a_name() {
    use tairix_icon::NoArtwork;
    use tairix_raster::Surface;

    let theme = Theme::dark();
    let window = props_window();
    let bar = ScrollColumn::new();
    let perms = PermsPanel::default();
    let editor = TextField::new();
    let drawn = |name: &str| {
        let controls = PropertiesControls {
            identity: Identity {
                name,
                ..props_identity()
            },
            ..resting(&bar, &editor, &perms)
        };
        let mut surface = Surface::new(window.width, window.height).expect("surface");
        draw_properties_window(
            &mut surface,
            PropertiesFrame::Reading,
            PropertiesView::default(),
            &controls,
            Scale::ONE,
            &theme,
            window,
            &mut NoArtwork,
        );
        surface.pixels().to_vec()
    };
    assert_eq!(drawn("a\u{202e}b.txt"), drawn("a\u{fffd}b.txt"));
}

#[test]
fn a_window_paints_each_state_it_can_be_in_without_panicking() {
    use tairix_icon::NoArtwork;
    use tairix_raster::Surface;

    let theme = Theme::dark();
    let window = props_window();
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let empty = TextField::new().with_placeholder("namespace.name = value");
    let props = props_with(some_attributes(3));

    let paint =
        |frame: PropertiesFrame<'_>, view: PropertiesView, controls: PropertiesControls<'_>| {
            let mut surface = Surface::new(window.width, window.height).expect("surface");
            draw_properties_window(
                &mut surface,
                frame,
                view,
                &controls,
                Scale::ONE,
                &theme,
                window,
                &mut NoArtwork,
            );
            surface.pixels().to_vec()
        };
    let general = PropertiesView::default();
    let perms = PropertiesView {
        tab: PropertiesTab::Permissions,
        ..PropertiesView::default()
    };
    let attrs = PropertiesView {
        tab: PropertiesTab::Attributes,
        ..PropertiesView::default()
    };

    let reading = paint(
        PropertiesFrame::Reading,
        general,
        resting(&bar, &empty, &perms_panel),
    );
    let refused = paint(
        PropertiesFrame::Refused("no such file"),
        general,
        resting(&bar, &empty, &perms_panel),
    );
    let ready = paint(
        PropertiesFrame::Ready(&props),
        general,
        resting(&bar, &empty, &perms_panel),
    );
    assert_ne!(reading, refused, "a refusal states its own reason");
    assert_ne!(ready, reading, "the fields replace the reading notice");

    // Each section draws its own content, so switching tab changes the body.
    let on_perms = paint(
        PropertiesFrame::Ready(&props),
        perms,
        resting(&bar, &empty, &perms_panel),
    );
    let on_attrs = paint(
        PropertiesFrame::Ready(&props),
        attrs,
        resting(&bar, &empty, &perms_panel),
    );
    assert_ne!(ready, on_perms);
    assert_ne!(ready, on_attrs);
    assert_ne!(on_perms, on_attrs);

    // A volume with no attribute storage says so, which must read differently
    // from a node that simply carries none.
    let unsupported = props_with(Attributes::Unsupported);
    let none = props_with(Attributes::Visible(Vec::new()));
    assert_ne!(
        paint(
            PropertiesFrame::Ready(&unsupported),
            attrs,
            resting(&bar, &empty, &perms_panel)
        ),
        paint(
            PropertiesFrame::Ready(&none),
            attrs,
            resting(&bar, &empty, &perms_panel)
        )
    );

    // A degenerate client draws nothing and does not panic.
    let mut tiny = Surface::new(2, 2).expect("tiny surface");
    draw_properties_window(
        &mut tiny,
        PropertiesFrame::Ready(&props),
        general,
        &resting(&bar, &empty, &perms_panel),
        Scale::ONE,
        &theme,
        Rect::new(0, 0, 2, 2),
        &mut NoArtwork,
    );
}

/// The live editors draw in the cells they belong to, an ownership cell the
/// user may not change is drawn refused, and the identity band is drawn from
/// what the caller named.
#[test]
fn a_window_draws_its_live_controls_and_its_named_subject() {
    let theme = Theme::dark();
    let window = props_window();
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let empty = TextField::new().with_placeholder("namespace.name = value");
    let props = props_with(some_attributes(3));
    let perms = PropertiesView {
        tab: PropertiesTab::Permissions,
        ..PropertiesView::default()
    };
    let attrs = PropertiesView {
        tab: PropertiesTab::Attributes,
        ..PropertiesView::default()
    };
    let paint = |view: PropertiesView, controls: PropertiesControls<'_>| {
        let mut surface = Surface::new(window.width, window.height).expect("surface");
        draw_properties_window(
            &mut surface,
            PropertiesFrame::Ready(&props),
            view,
            &controls,
            Scale::ONE,
            &theme,
            window,
            &mut NoArtwork,
        );
        surface.pixels().to_vec()
    };
    let on_perms = paint(perms, resting(&bar, &empty, &perms_panel));
    let on_attrs = paint(attrs, resting(&bar, &empty, &perms_panel));

    // Regression: an *idle* text field drew identically to the live one over
    // it, so a reader could not tell whether their keys were landing.
    let editor = TextField::new().with_text("1000");
    let editing = paint(
        perms,
        PropertiesControls {
            owner: Some((OwnerField::Uid, &editor)),
            ..resting(&bar, &empty, &perms_panel)
        },
    );
    assert_ne!(
        editing, on_perms,
        "a cell being typed into must not draw like the plate that opens it"
    );
    // And it is drawn exactly where the rectangle the host feeds it keys
    // against says, so a key's repaint covers the editor it changed.
    let cell = properties_owner_editor_rect(
        &props,
        PropertiesView::default(),
        shown(&perms_panel, true),
        (window, Scale::ONE, &theme),
        OwnerField::Uid,
    )
    .expect("the row fits the window it opens at");
    let width = usize::try_from(window.width).unwrap();
    for (index, (now, before)) in editing.iter().zip(&on_perms).enumerate() {
        if now != before {
            let at = Point::new(
                i32::try_from(index % width).unwrap(),
                i32::try_from(index / width).unwrap(),
            );
            assert!(
                cell.contains(at),
                "the editor drew at {at:?}, outside {cell:?}"
            );
        }
    }

    let typed = TextField::new().with_text("user.note = hi");
    assert_ne!(
        paint(
            attrs,
            PropertiesControls {
                attribute: &typed,
                ..resting(&bar, &empty, &perms_panel)
            },
        ),
        on_attrs
    );

    // A session without `CAP_FS_CHOWN` is shown the cells refused, wearing the
    // Authority Mark and the sentence saying why.
    assert_ne!(
        paint(
            perms,
            PropertiesControls {
                can_chown: false,
                ..resting(&bar, &empty, &perms_panel)
            },
        ),
        on_perms
    );

    // The identity band names its subject, so two nodes differing only in
    // name draw differently even before a field is read.
    let general = PropertiesView::default();
    assert_ne!(
        paint(
            general,
            PropertiesControls {
                identity: Identity {
                    name: "other.txt",
                    detail: "Text document",
                    art: IconRequest::kind(IconKind::Text),
                },
                ..resting(&bar, &empty, &perms_panel)
            },
        ),
        paint(general, resting(&bar, &empty, &perms_panel)),
        "the identity band is drawn from what the caller named"
    );
}

/// A value from a volume is whatever somebody wrote there: control bytes
/// reaching a surface are an escape sequence, and bytes that are not text at
/// all are nothing a reader can check.
#[test]
fn an_attribute_value_is_shown_escaped_and_offered_back_only_when_it_round_trips() {
    let text = Attribute::new("user.note", b"hello".to_vec());
    assert_eq!(text.text(), Some("hello"));
    assert_eq!(text.display(), "hello");

    let binary = Attribute::new("acorn.filetype", vec![0xff, 0x0a]);
    assert_eq!(binary.text(), None, "never offered back for editing");
    assert_eq!(binary.display(), "\\xff\\x0a");

    // The key grammar bans only `/` and NUL, so a corrupt or hostile volume
    // can store one carrying an escape sequence. It is shown escaped and is
    // never offered back for editing either.
    let hostile = Attribute::new("user.a\u{1b}[31m", b"v".to_vec());
    assert_eq!(hostile.key_text(), None);
    assert_eq!(hostile.key_display(), "user.a\\x1b[31m");
    assert_eq!(
        hostile.key(),
        "user.a\u{1b}[31m",
        "the stored key is unchanged"
    );
    let plain = Attribute::new("user.note", b"v".to_vec());
    assert_eq!(plain.key_text(), Some("user.note"));
    assert_eq!(plain.key_display(), "user.note");
}

/// A node whose attributes were never read must not read as one that has
/// none: the trusted picker never asks, and its panel says nothing about them.
#[test]
fn an_unread_attribute_set_claims_nothing() {
    let props = Properties::from_stat(
        "notes.txt",
        crate::entry::EntryKind::File,
        &props_stat(FileKind::Regular, 0o644),
    );
    assert_eq!(*props.attributes(), Attributes::Unread);
    assert!(props.attributes().visible().is_empty());
    assert_eq!(
        *props_with(Attributes::Unsupported).attributes(),
        Attributes::Unsupported
    );
}

/// The window opens tall enough for its tallest section, and scrolls the
/// attribute list rather than losing a control, whatever it is resized to.
#[test]
fn the_window_opens_sized_to_its_tallest_section_and_scrolls_its_list() {
    let perms_panel = PermsPanel::default();
    let theme = Theme::dark();
    let (w, h) = properties_window_extent(PropertiesStrip::Node, Scale::ONE, &theme);
    assert!(w > 0 && h > 0);
    let window = Rect::new(0, 0, w, h);
    let full = props_with(some_attributes(20));

    // Every section's own controls fit at the open size.
    assert!(properties_owner_editor_rect(
        &full,
        PropertiesView::default(),
        shown(&perms_panel, true),
        (window, Scale::ONE, &theme),
        OwnerField::Gid
    )
    .is_some());
    let mut scroll = ScrollColumn::new();
    assert!(
        properties_scroll_wheel(
            &mut scroll,
            &full,
            PropertiesView {
                tab: PropertiesTab::Attributes,
                ..PropertiesView::default()
            },
            shown(&perms_panel, true),
            (window, Scale::ONE, &theme),
            (0, DETENT),
            &mut tairix_controls::damage::sink()
        ),
        "a long list scrolls"
    );
    // The identity band and the tab strip are both reserved above the body,
    // so no section opens already clipped.
    let head = crate::render::identity_height(Scale::ONE, &theme);
    assert!(
        h > head,
        "the window must leave room below its identity band"
    );
    let perms_view = PropertiesView {
        tab: PropertiesTab::Permissions,
        ..PropertiesView::default()
    };
    assert!(
        scan_first_permission(&full, perms_view, window).y > i32::try_from(head).unwrap(),
        "no control is drawn over the identity band"
    );

    // A hidpi window is proportionally larger, not the same pixel count.
    let hidpi = Scale::from_dpi(192).expect("a valid scale");
    let (hw, hh) = properties_window_extent(PropertiesStrip::Node, hidpi, &theme);
    assert!(hw > w && hh > h, "the window is authored in logical pixels");
}

/// The Permissions section on show, with the keyboard still on the strip.
fn perms_view() -> PropertiesView {
    PropertiesView {
        tab: PropertiesTab::Permissions,
        ..PropertiesView::default()
    }
}

/// The Permissions body of a window showing `props` under `controls`, painted
/// through `draw_properties_window`.
fn painted_perms(
    props: &Properties,
    controls: &PropertiesControls<'_>,
) -> Vec<tairix_raster::Pixel> {
    let window = props_window();
    let mut surface = Surface::new(window.width, window.height).expect("surface");
    draw_properties_window(
        &mut surface,
        PropertiesFrame::Ready(props),
        perms_view(),
        controls,
        Scale::ONE,
        &Theme::dark(),
        window,
        &mut NoArtwork,
    );
    surface.pixels().to_vec()
}

/// Every pointer motion over a Properties window is routed to the section's
/// bar, and a press is hit-tested, through the section the window keeps, so
/// neither composes it again: each costs fewer allocations than the same
/// motion or press over a section composed for it, by what composing costs.
#[test]
fn a_motion_or_press_over_a_kept_permissions_section_composes_nothing() {
    let props = props_with(Attributes::Unsupported);
    let window = props_window();
    let theme = Theme::dark();
    let kept = PermsPanel::default();
    let at = Point::new(
        tairix_geometry::to_i32(window.width / 2),
        tairix_geometry::to_i32(window.height / 2),
    );
    let motion = tairix_input::InputEvent::PointerMoved { to: at };
    let mut scroll = ScrollColumn::new();
    let mut damage = tairix_controls::damage::sink();
    let mut route = |panel: &PermsPanel| {
        tairix_fuzzseed::meter::metered(|| {
            properties_scroll_pointer(
                &mut scroll,
                &props,
                perms_view(),
                shown(panel, true),
                (window, Scale::ONE, &theme),
                (at, &motion),
                &mut damage,
            )
        })
        .1
        .allocations
    };
    let _ = route(&kept);
    let over_kept = route(&kept);
    let over_fresh = route(&PermsPanel::default());
    assert!(
        over_kept < over_fresh,
        "a motion over the kept section composes nothing ({over_kept} against {over_fresh})"
    );

    let bar = ScrollColumn::new();
    let empty = TextField::new();
    let press = |panel: &PermsPanel| {
        tairix_fuzzseed::meter::metered(|| {
            properties_hit(
                &props,
                perms_view(),
                &resting(&bar, &empty, panel),
                window,
                Scale::ONE,
                &theme,
                at,
            )
        })
        .1
        .allocations
    };
    let _ = press(&kept);
    let on_kept = press(&kept);
    let on_fresh = press(&PermsPanel::default());
    assert!(
        on_kept < on_fresh,
        "nor does a press on it ({on_kept} against {on_fresh})"
    );
}

/// The kept section is composed again whenever what it shows moved — the
/// node's mode, its owning ids, the keyboard cursor, the text being typed into
/// an id editor — so it always draws exactly what a fresh one would.
#[test]
fn a_kept_permissions_section_draws_what_a_fresh_one_would() {
    let bar = ScrollColumn::new();
    let empty = TextField::new();
    let kept = PermsPanel::default();
    let readable = props_with(Attributes::Unsupported);
    let private = Properties::from_stat(
        "notes.txt",
        crate::entry::EntryKind::File,
        &props_stat(FileKind::Regular, 0o600),
    );
    let first = painted_perms(&readable, &resting(&bar, &empty, &kept));
    let moved = painted_perms(&private, &resting(&bar, &empty, &kept));
    assert_ne!(first, moved, "a changed mode is drawn");
    assert_eq!(
        moved,
        painted_perms(&private, &resting(&bar, &empty, &PermsPanel::default()))
    );

    let ten = TextField::new().with_text("10");
    let hundred = TextField::new().with_text("100");
    let at_ten = painted_perms(
        &private,
        &PropertiesControls {
            owner: Some((OwnerField::Uid, &ten)),
            ..resting(&bar, &empty, &kept)
        },
    );
    let at_hundred = painted_perms(
        &private,
        &PropertiesControls {
            owner: Some((OwnerField::Uid, &hundred)),
            ..resting(&bar, &empty, &kept)
        },
    );
    assert_ne!(at_ten, at_hundred, "the typing is drawn as it moves");
    assert_eq!(
        at_hundred,
        painted_perms(
            &private,
            &PropertiesControls {
                owner: Some((OwnerField::Uid, &hundred)),
                ..resting(&bar, &empty, &PermsPanel::default())
            },
        )
    );
    assert_eq!(
        painted_perms(&private, &resting(&bar, &empty, &kept)),
        moved,
        "and its closing"
    );
}

/// Each permission toggle's horizontal extent `(left, right)`, measured
/// through the hit-test along one line through each class row — found down
/// the column the section's controls begin at, so the probe costs a few
/// lines rather than a whole-client scan.
fn toggle_extents(
    props: &Properties,
    window: Rect,
    scale: Scale,
    theme: &Theme,
) -> BTreeMap<u32, (i32, i32)> {
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let empty = TextField::new();
    let controls = resting(&bar, &empty, &perms_panel);
    let hit = |at: Point| properties_hit(props, perms_view(), &controls, window, scale, theme, at);
    let column = properties_owner_editor_rect(
        props,
        PropertiesView::default(),
        shown(&perms_panel, true),
        (window, scale, theme),
        OwnerField::Uid,
    )
    .expect("the section is seated")
    .left();
    let mut lines: Vec<i32> = Vec::new();
    let mut last = None;
    for y in 0..i32::try_from(window.height).unwrap() {
        let bit = match hit(Point::new(column + 1, y)) {
            Some(PropertiesTarget::Permission(bit)) => Some(bit),
            _ => None,
        };
        if bit.is_some() && bit != last {
            // A few pixels into the row, clear of its edge.
            lines.push(y + 3);
        }
        last = bit;
    }
    let mut extents = BTreeMap::new();
    for y in lines {
        for x in 0..i32::try_from(window.width).unwrap() {
            if let Some(PropertiesTarget::Permission(bit)) = hit(Point::new(x, y)) {
                let extent = extents.entry(bit).or_insert((x, x));
                extent.0 = extent.0.min(x);
                extent.1 = extent.1.max(x);
            }
        }
    }
    extents
}

/// The flags of one class, as the section builds them, measured.
fn class_flags_width(scale: Scale, theme: &Theme) -> u32 {
    use tairix_controls::{Checkbox, FlagSet, SelectionState};
    FlagSet::new(
        ["Read", "Write", "Execute"]
            .into_iter()
            .map(|label| Checkbox::new(label, SelectionState::Unselected))
            .collect(),
    )
    .measured_width(scale, theme)
}

/// At the size the window opens at, every class's three flags are seated
/// whole — no label the reader needs is cut — under the shipped themes, at
/// double density, and under a wider type ladder than either carries.
///
/// Regression: the section's column is capped at half a row, and the window's
/// hand-picked width left too little of a row for three labelled flags.
#[test]
fn every_flag_is_seated_whole_at_the_size_the_window_opens_at() {
    use tairix_controls::testkit::text_ladder;

    let props = props_with(Attributes::Unsupported);
    let cases = [
        (Theme::dark(), Scale::ONE),
        (Theme::light(), Scale::ONE),
        (Theme::dark(), Scale::from_percent(200).expect("scale")),
        (text_ladder(22), Scale::ONE),
    ];
    for (theme, scale) in cases {
        let (w, h) = properties_window_extent(PropertiesStrip::Node, scale, &theme);
        let window = Rect::new(0, 0, w, h);
        let extents = toggle_extents(&props, window, scale, &theme);
        assert_eq!(extents.len(), PERMISSION_BITS.len(), "{}", theme.name());
        for class in PERMISSION_BITS.chunks(3) {
            let left = extents[&class[0]].0;
            let right = extents[&class[2]].1;
            assert_eq!(
                u32::try_from(right - left + 1).unwrap(),
                class_flags_width(scale, &theme),
                "a class's flags were narrowed under {} at {}%",
                theme.name(),
                scale.percent()
            );
        }
    }
}

/// The smallest window the manager declares still seats every toggle: the
/// labels give way, and never a box.
#[test]
fn the_narrowest_window_still_seats_every_toggle_apart() {
    let theme = Theme::dark();
    let props = props_with(Attributes::Unsupported);
    let crate::WindowSizing::Resizable { min_width_px, .. } =
        crate::properties_sizing(Scale::ONE, &theme)
    else {
        panic!("the manager's windows are resizable");
    };
    let (_, h) = properties_window_extent(PropertiesStrip::Node, Scale::ONE, &theme);
    let window = Rect::new(0, 0, min_width_px, h);
    let extents = toggle_extents(&props, window, Scale::ONE, &theme);
    assert_eq!(extents.len(), PERMISSION_BITS.len());
    let side = Scale::ONE.scale_length(theme.metrics().selector_extent);
    let mut spans: Vec<(i32, i32)> = extents.values().copied().collect();
    spans.sort_unstable();
    for (left, right) in &spans {
        assert!(
            u32::try_from(right - left + 1).unwrap() >= side,
            "a box was cut"
        );
    }
    // Three to a class row, and the three apart.
    for class in PERMISSION_BITS.chunks(3) {
        for pair in class.windows(2) {
            assert!(extents[&pair[0]].1 < extents[&pair[1]].0, "toggles overlap");
        }
    }
}

/// Feed `key` to the Permissions section, keeping the cursor it answers.
fn perms_press(
    props: &Properties,
    view: &mut PropertiesView,
    controls: &PropertiesControls<'_>,
    key: Key,
) -> PermsKeyed {
    let keyed = properties_permissions_key(
        props,
        *view,
        controls,
        props_window(),
        Scale::ONE,
        &Theme::dark(),
        tairix_controls::testkit::keystroke(key),
        &mut tairix_controls::damage::sink(),
    );
    view.perms = keyed.cursor;
    keyed
}

/// Everything a press can reach on the section — every toggle and both owning
/// ids, as the whole-client scan above establishes — the keyboard reaches
/// too, and names it the same way, so a toggle flipped from the keyboard is
/// the one the pointer would have flipped.
#[test]
fn the_keyboard_reaches_every_control_the_pointer_does() {
    let props = props_with(Attributes::Unsupported);
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let empty = TextField::new();
    let controls = resting(&bar, &empty, &perms_panel);
    let mut view = perms_view();
    let named = Key::Named;

    assert!(!view.perms.holds());
    perms_press(&props, &mut view, &controls, named(NamedKey::Down));
    assert_eq!(view.perms.row, Some((0, 0)), "Down takes the keyboard in");

    let mut reached = Vec::new();
    for _ in 0..6 {
        for _ in 0..3 {
            perms_press(&props, &mut view, &controls, named(NamedKey::Left));
        }
        for _ in 0..3 {
            if let Some(target) = perms_press(&props, &mut view, &controls, Key::Char(' ')).target {
                if !reached.contains(&target) {
                    reached.push(target);
                }
            }
            perms_press(&props, &mut view, &controls, named(NamedKey::Right));
        }
        perms_press(&props, &mut view, &controls, named(NamedKey::Down));
    }
    let pressable = PERMISSION_BITS
        .iter()
        .copied()
        .map(PropertiesTarget::Permission)
        .chain([OwnerField::Uid, OwnerField::Gid].map(PropertiesTarget::Owner));
    for target in pressable {
        assert!(reached.contains(&target), "{target:?} is pointer-only");
    }
    assert_eq!(reached.len(), PERMISSION_BITS.len() + 2, "{reached:?}");
}

/// The cursor walks a column of flags, carries between the two groups, and
/// hands the keyboard back to the strip; a refused ownership cell is reached
/// and read but opens nothing.
#[test]
fn the_permissions_cursor_walks_carries_and_steps_back_out() {
    let props = props_with(Attributes::Unsupported);
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let empty = TextField::new();
    let controls = resting(&bar, &empty, &perms_panel);
    let mut view = perms_view();
    let press = |view: &mut PropertiesView, key| perms_press(&props, view, &controls, key);
    let named = Key::Named;

    // Nothing but Down or Tab takes the keyboard in from the strip.
    assert_eq!(
        press(&mut view, Key::Char(' ')).cursor,
        PermsCursor::default()
    );
    press(&mut view, named(NamedKey::Tab));
    assert_eq!(view.perms.row, Some((0, 0)));
    assert_eq!(
        press(&mut view, named(NamedKey::Up)).cursor.row,
        Some((0, 0)),
        "the top of the section clamps"
    );

    // Down into the owner class, across to Write, and down the Write column.
    press(&mut view, named(NamedKey::Down));
    press(&mut view, named(NamedKey::Right));
    assert_eq!(
        press(&mut view, Key::Char(' ')).target,
        Some(PropertiesTarget::Permission(0o200)),
        "the owner's write bit"
    );
    press(&mut view, named(NamedKey::Down));
    assert_eq!(view.perms.flag, 1, "walking down a column stays in it");
    assert_eq!(
        press(&mut view, named(NamedKey::Enter)).target,
        Some(PropertiesTarget::Permission(0o020)),
        "the group's write bit"
    );

    // Off the last class and into the ownership group, then back.
    press(&mut view, named(NamedKey::Down));
    press(&mut view, named(NamedKey::Down));
    assert_eq!(
        view.perms.row,
        Some((1, 0)),
        "Down carries into the next group"
    );
    assert_eq!(
        press(&mut view, Key::Char(' ')).target,
        Some(PropertiesTarget::Owner(OwnerField::Uid))
    );
    press(&mut view, named(NamedKey::Down));
    assert_eq!(
        press(&mut view, named(NamedKey::Down)).cursor.row,
        Some((1, 1)),
        "the bottom of the section clamps"
    );
    press(&mut view, named(NamedKey::Up));
    press(&mut view, named(NamedKey::Up));
    assert_eq!(
        view.perms.row,
        Some((0, 3)),
        "Up carries back to the last class"
    );

    // Escape and Tab both hand the keyboard back.
    press(&mut view, named(NamedKey::Escape));
    assert!(!view.perms.holds());
    press(&mut view, named(NamedKey::Down));
    press(&mut view, named(NamedKey::Tab));
    assert!(!view.perms.holds());

    // A refused session reaches its ownership rows, and opens nothing there.
    let locked = refused(&bar, &empty, &perms_panel);
    let mut view = PropertiesView {
        perms: PermsCursor {
            row: Some((1, 0)),
            flag: 0,
        },
        ..perms_view()
    };
    assert_eq!(
        perms_press(&props, &mut view, &locked, Key::Char(' ')).target,
        None
    );

    // While an id editor is open the keyboard is the editor's: the cursor
    // neither moves nor acts.
    let typing = TextField::new().with_text("10");
    let editing = PropertiesControls {
        owner: Some((OwnerField::Uid, &typing)),
        ..resting(&bar, &empty, &perms_panel)
    };
    for key in [
        named(NamedKey::Down),
        named(NamedKey::Escape),
        Key::Char(' '),
    ] {
        let keyed = perms_press(&props, &mut view, &editing, key);
        assert_eq!(keyed.cursor.row, Some((1, 0)), "{key:?} moved the cursor");
        assert_eq!(keyed.target, None);
    }
}

/// Taking the keyboard in and moving it reports the rows it changed, so the
/// host repaints them rather than the window.
#[test]
fn the_permissions_cursor_reports_what_it_repaints() {
    let props = props_with(Attributes::Unsupported);
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let empty = TextField::new();
    let controls = resting(&bar, &empty, &perms_panel);
    let theme = Theme::dark();
    let window = props_window();
    let key = |view: PropertiesView, key: Key| {
        let mut damage = tairix_controls::damage::sink();
        let keyed = properties_permissions_key(
            &props,
            view,
            &controls,
            window,
            Scale::ONE,
            &theme,
            tairix_controls::testkit::keystroke(key),
            &mut damage,
        );
        (keyed, damage)
    };
    let (entered, damage) = key(perms_view(), Key::Named(NamedKey::Down));
    assert!(!damage.is_empty(), "the first row gains its ring");
    let area = |region: &tairix_geometry::Region| {
        region
            .rects()
            .iter()
            .map(|rect| u64::from(rect.width) * u64::from(rect.height))
            .sum::<u64>()
    };
    assert!(
        area(&damage) < u64::from(window.width) * u64::from(window.height) / 4,
        "a ring move is not a whole-window repaint"
    );
    let (_, idle) = key(
        PropertiesView {
            perms: entered.cursor,
            ..perms_view()
        },
        Key::Char('x'),
    );
    assert!(
        idle.is_empty(),
        "a key that changes nothing repaints nothing"
    );
}

/// The gutter bar moves the same list the wheel and the rows do, and a move
/// repaints the rows it slid as well as the bar.
///
/// Regression: the bar reported only its own rectangle, so a press on its
/// track moved the thumb and left the rows it scrolled standing where they had
/// been drawn.
#[test]
fn a_press_on_the_gutter_scrolls_the_attribute_list_and_repaints_its_rows() {
    use tairix_input::{InputEvent, PointerButton};
    let perms_panel = PermsPanel::default();

    let theme = Theme::dark();
    let window = props_window();
    let props = props_with(some_attributes(40));
    let mut scroll = ScrollColumn::new();
    let press = InputEvent::PointerPressed {
        button: PointerButton::Primary,
    };
    // A press somewhere down the gutter pages toward the end. Where the band
    // insets its gutter is the layout's business, so the probe sweeps the
    // trailing edge rather than assuming an offset into it.
    let right = i32::try_from(window.width).unwrap();
    let mut moved = None;
    'probe: for x in (right - 40..right).rev() {
        for y in 0..i32::try_from(window.height).unwrap() {
            let view = PropertiesView {
                tab: PropertiesTab::Attributes,
                scroll: scroll.offset(),
                ..PropertiesView::default()
            };
            let mut damage = tairix_controls::damage::sink();
            let taken = properties_scroll_pointer(
                &mut scroll,
                &props,
                view,
                shown(&perms_panel, true),
                (window, Scale::ONE, &theme),
                (Point::new(x, y), &press),
                &mut damage,
            );
            if taken == Some(true) && scroll.offset() > 0 {
                moved = Some(damage);
                break 'probe;
            }
        }
    }
    let damage = moved.expect("the drawn bar must move the list it depicts");
    let row = crate::render::row_height(Scale::ONE, &theme);
    assert!(
        scroll.offset() <= u64::from(row * 40),
        "and never past what the list holds"
    );
    // Every row the list now shows lies inside what the press repainted.
    let shown = attributes_seen(&props, window, scroll.offset());
    assert!(!shown.is_empty());
    for y in 0..i32::try_from(window.height).unwrap() {
        let at = Point::new(12, y);
        let bar = ScrollColumn::new();
        let perms_panel = PermsPanel::default();
        let empty = TextField::new();
        let view = PropertiesView {
            tab: PropertiesTab::Attributes,
            scroll: scroll.offset(),
            ..PropertiesView::default()
        };
        if let Some(PropertiesTarget::Attribute(_)) = properties_hit(
            &props,
            view,
            &resting(&bar, &empty, &perms_panel),
            window,
            Scale::ONE,
            &theme,
            at,
        ) {
            assert!(damage.contains(at), "the row at {at:?} was not repainted");
        }
    }
}

/// The shortest Properties window the manager declares, at the width it opens
/// at.
fn shortest_props_window(theme: &Theme) -> Rect {
    let crate::WindowSizing::Resizable { min_height_px, .. } =
        crate::properties_sizing(Scale::ONE, theme)
    else {
        panic!("the manager's windows are resizable");
    };
    let (w, _) = properties_window_extent(PropertiesStrip::Node, Scale::ONE, theme);
    Rect::new(0, 0, w, min_height_px)
}

/// Paint `props` in `window` at `view`, returning the frame.
fn props_frame(props: &Properties, view: PropertiesView, window: Rect) -> Surface {
    let theme = Theme::dark();
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let empty = TextField::new();
    let mut surface = Surface::new(window.width, window.height).expect("surface");
    draw_properties_window(
        &mut surface,
        PropertiesFrame::Ready(props),
        view,
        &resting(&bar, &empty, &perms_panel),
        Scale::ONE,
        &theme,
        window,
        &mut NoArtwork,
    );
    surface
}

/// In the shortest window the manager declares, the General section's facts
/// outgrow the body: they are laid out at their natural height and scrolled
/// through it — a detent moves them, and what shows is the unscrolled column
/// shifted up, every fact the edges cross drawn whole and cut there.
#[test]
fn the_general_section_scrolls_its_facts_in_a_short_window() {
    let perms_panel = PermsPanel::default();
    let theme = Theme::dark();
    let window = shortest_props_window(&theme);
    let props = props_with(some_attributes(0));
    let view = PropertiesView::default();
    let mut scroll = ScrollColumn::new();
    let mut damage = tairix_controls::damage::sink();
    assert!(properties_scroll_wheel(
        &mut scroll,
        &props,
        view,
        shown(&perms_panel, true),
        (window, Scale::ONE, &theme),
        (0, DETENT),
        &mut damage
    ));
    let offset = scroll.offset();
    assert!(offset > 0);
    let rest = props_frame(&props, view, window);
    let moved = props_frame(
        &props,
        PropertiesView {
            scroll: offset,
            ..view
        },
        window,
    );

    // The body starts beneath the identity band and the strip, which neither
    // scroll nor redraw.
    let head = crate::render::identity_height(Scale::ONE, &theme);
    let body_top = (head..window.height)
        .find(|&y| {
            item_rows(&rest, window.width, y..y + 1) != item_rows(&moved, window.width, y..y + 1)
        })
        .expect("the body moved");
    assert!(body_top > head);
    assert_eq!(
        item_rows(&moved, window.width, 0..body_top),
        item_rows(&rest, window.width, 0..body_top),
        "nothing above the body moved"
    );
    let shift = u32::try_from(offset).unwrap();
    let columns = window.width / 2;
    assert_eq!(
        item_rows(&moved, columns, body_top..window.height - shift),
        item_rows(&rest, columns, body_top + shift..window.height),
        "the facts moved up by the scroll, drawn whole"
    );
    assert!(!damage.is_empty(), "and the move was reported");
}

/// In a short window the keyboard walks the Permissions section onto rows
/// the body cannot show at once, and each row it lands on is revealed: the
/// row is then whole on screen, and a press there finds the control on it.
#[test]
fn the_permissions_cursor_reveals_the_rows_it_walks_onto() {
    let theme = Theme::dark();
    let window = shortest_props_window(&theme);
    let props = props_with(Attributes::Unsupported);
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let empty = TextField::new();
    let controls = resting(&bar, &empty, &perms_panel);
    let mut scroll = ScrollColumn::new();
    let mut view = perms_view();
    let key = |view: &mut PropertiesView, scroll: &mut ScrollColumn, key: Key| {
        let keyed = properties_permissions_key(
            &props,
            *view,
            &controls,
            window,
            Scale::ONE,
            &theme,
            tairix_controls::testkit::keystroke(key),
            &mut tairix_controls::damage::sink(),
        );
        view.perms = keyed.cursor;
        properties_reveal(
            scroll,
            &props,
            *view,
            shown(&perms_panel, true),
            (window, Scale::ONE, &theme),
            &mut tairix_controls::damage::sink(),
        );
        view.scroll = scroll.offset();
    };
    key(&mut view, &mut scroll, Key::Named(NamedKey::Down));
    assert_eq!(view.perms.row, Some((0, 0)));
    for _ in 0..5 {
        key(&mut view, &mut scroll, Key::Named(NamedKey::Down));
    }
    assert_eq!(
        view.perms.row,
        Some((1, 1)),
        "the group id, the section's last row"
    );
    assert!(view.scroll > 0, "the body scrolled to follow the cursor");
    let cell = properties_owner_editor_rect(
        &props,
        view,
        shown(&perms_panel, true),
        (window, Scale::ONE, &theme),
        OwnerField::Gid,
    )
    .expect("the row the cursor reached shows");
    let control = Scale::ONE.scale_length(theme.metrics().control_height);
    assert_eq!(cell.height, control, "whole, not cut");
    assert_eq!(
        properties_hit(
            &props,
            view,
            &controls,
            window,
            Scale::ONE,
            &theme,
            Point::new(cell.left() + 2, cell.top() + 2)
        ),
        Some(PropertiesTarget::Owner(OwnerField::Gid)),
        "a press lands on the control the scroll shows there"
    );
    // Walking back up to the first row brings the top of the section back.
    for _ in 0..5 {
        key(&mut view, &mut scroll, Key::Named(NamedKey::Up));
    }
    assert_eq!(view.perms.row, Some((0, 0)));
    assert!(
        view.scroll < scroll_bottom(&props, window),
        "{}",
        view.scroll
    );
}

/// How far the Permissions section can scroll in `window`: the offset a
/// wheel turn far past the end settles on.
fn scroll_bottom(props: &Properties, window: Rect) -> u64 {
    let perms_panel = PermsPanel::default();
    let mut scroll = ScrollColumn::new();
    properties_scroll_wheel(
        &mut scroll,
        props,
        perms_view(),
        shown(&perms_panel, true),
        (window, Scale::ONE, &Theme::dark()),
        (0, DETENT * 1000),
        &mut tairix_controls::damage::sink(),
    );
    scroll.offset()
}

/// The attribute list reveals the row the keyboard lands on in a window too
/// short to show more than a few, and the scroll gutter beside the rows is no
/// row at all.
#[test]
fn the_attribute_cursor_is_revealed_and_the_gutter_is_not_a_row() {
    let perms_panel = PermsPanel::default();
    let theme = Theme::dark();
    let window = shortest_props_window(&theme);
    let props = props_with(some_attributes(20));
    let mut scroll = ScrollColumn::new();
    let view = PropertiesView {
        tab: PropertiesTab::Attributes,
        cursor: 12,
        ..PropertiesView::default()
    };
    assert!(properties_reveal(
        &mut scroll,
        &props,
        view,
        shown(&perms_panel, true),
        (window, Scale::ONE, &theme),
        &mut tairix_controls::damage::sink()
    ));
    let seen = attributes_seen(&props, window, scroll.offset());
    assert_eq!(
        seen.last(),
        Some(&12),
        "the cursor row rests at the list's foot"
    );
    let revealed = PropertiesView {
        scroll: scroll.offset(),
        ..view
    };
    assert!(
        !properties_reveal(
            &mut scroll,
            &props,
            revealed,
            shown(&perms_panel, true),
            (window, Scale::ONE, &theme),
            &mut tairix_controls::damage::sink()
        ),
        "a cursor already whole moves nothing"
    );
    // The gutter sits along the band's trailing edge; nothing there is a row.
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let empty = TextField::new();
    let row_y = (0..i32::try_from(window.height).unwrap())
        .find(|&y| {
            matches!(
                properties_hit(
                    &props,
                    revealed,
                    &resting(&bar, &empty, &perms_panel),
                    window,
                    Scale::ONE,
                    &theme,
                    Point::new(12, y)
                ),
                Some(PropertiesTarget::Attribute(_))
            )
        })
        .expect("a row shows");
    let pad = Scale::ONE.scale_length(4) * 2;
    let gutter_x = i32::try_from(window.width - pad - 2).unwrap();
    assert_eq!(
        properties_hit(
            &props,
            revealed,
            &resting(&bar, &empty, &perms_panel),
            window,
            Scale::ONE,
            &theme,
            Point::new(gutter_x, row_y)
        ),
        None
    );
}

// --- FM7b, FM10: the delete question ----------------------------------------

use crate::render::{delete_alert, DELETE_CANCEL_INDEX, DELETE_CONFIRM_INDEX};
use crate::trash::DeleteDisposition;
use tairix_abi::window_ipc::{AlertButtonRole, AlertSeverity};

/// A plan removing a single regular file.
fn one_file_plan() -> DeletePlan {
    DeletePlan::new(vec![target(&["System", "Kernel"], false)]).expect("a plan")
}

/// A plan removing two items, one of them a directory.
fn folder_plan() -> DeletePlan {
    DeletePlan::new(vec![
        target(&["System", "Fonts"], true),
        target(&["System", "Kernel"], false),
    ])
    .expect("a plan")
}

/// The roles of `alert`'s buttons, in order.
fn roles(alert: &tairix_abi::window_ipc::AlertSpec) -> Vec<AlertButtonRole> {
    alert
        .buttons()
        .map(tairix_abi::window_ipc::AlertButton::role)
        .collect()
}

/// The question [`delete_alert`] puts before removing `plan` as
/// `disposition` says, in a window showing every name whole.
fn delete_question(
    plan: &DeletePlan,
    disposition: DeleteDisposition,
) -> tairix_abi::window_ipc::AlertSpec {
    delete_alert(plan, disposition, HiddenEndings::NONE).expect("an alert")
}

#[test]
fn a_delete_question_names_a_single_target() {
    let alert = delete_question(&one_file_plan(), DeleteDisposition::Permanent);
    assert!(alert.headline().contains("Kernel"));
    assert!(alert.detail().contains("cannot be undone"));
    assert!(!alert.detail().to_ascii_lowercase().contains("folder"));
}

/// The question naming what it removes shows what would hide in the name.
#[test]
fn a_delete_question_shows_what_would_hide_in_the_name() {
    let plan = DeletePlan::new(vec![target(&["Home", "a\u{200b}b"], false)]).expect("a plan");
    let alert = delete_question(&plan, DeleteDisposition::Permanent);
    assert!(
        alert.headline().contains("a\u{fffd}b"),
        "{}",
        alert.headline()
    );
}

/// One item is named as the window shows it: an application without the
/// `.app` ending a window hides.
#[test]
fn a_delete_question_names_its_item_as_the_window_shows_it() {
    let editor = DeleteTarget::new(listed(&["Users", "Editor.app"]), EntryKind::Bundle);
    let plan = DeletePlan::new(vec![editor]).expect("a plan");
    let hiding = HiddenEndings {
        applications: true,
        known_types: false,
    };
    let alert = delete_alert(&plan, DeleteDisposition::Trash, hiding).expect("an alert");
    assert!(
        alert.headline().contains("\u{201c}Editor\u{201d}"),
        "{}",
        alert.headline()
    );
    let exact = delete_question(&plan, DeleteDisposition::Trash);
    assert!(
        exact.headline().contains("\u{201c}Editor.app\u{201d}"),
        "{}",
        exact.headline()
    );
}

#[test]
fn a_delete_question_reports_the_honest_count_and_folder_warning() {
    let alert = delete_question(&folder_plan(), DeleteDisposition::Permanent);
    assert!(alert.headline().contains('2'));
    assert!(alert.detail().to_ascii_lowercase().contains("folder"));
}

#[test]
fn a_permanent_delete_is_destructive_and_warns() {
    let alert = delete_question(&one_file_plan(), DeleteDisposition::Permanent);
    assert_eq!(alert.severity(), AlertSeverity::Warning);
    assert!(alert
        .headline()
        .to_ascii_lowercase()
        .contains("permanently"));
    let roles = roles(&alert);
    assert_eq!(roles[DELETE_CANCEL_INDEX], AlertButtonRole::Cancel);
    assert_eq!(
        roles[DELETE_CONFIRM_INDEX],
        AlertButtonRole::Destructive,
        "the removal is never the answer Enter gives"
    );
}

#[test]
fn a_move_to_trash_is_recoverable_and_the_default() {
    let alert = delete_question(&one_file_plan(), DeleteDisposition::Trash);
    assert_eq!(alert.severity(), AlertSeverity::Question);
    assert!(alert.headline().contains("Kernel") && alert.headline().contains("Trash"));
    assert!(alert.detail().contains("restore"));
    assert!(!alert
        .detail()
        .to_ascii_lowercase()
        .contains("cannot be undone"));
    let roles = roles(&alert);
    assert_eq!(roles[DELETE_CANCEL_INDEX], AlertButtonRole::Cancel);
    assert_eq!(roles[DELETE_CONFIRM_INDEX], AlertButtonRole::Default);
}

#[test]
fn a_delete_question_about_a_very_long_name_still_asks() {
    let long = "n".repeat(255);
    let plan = DeletePlan::new(vec![target(&["System", long.as_str()], false)]).expect("a plan");
    let alert = delete_question(&plan, DeleteDisposition::Trash);
    assert!(
        alert.headline().ends_with('\u{2026}'),
        "shortened, not refused"
    );
}

// --- FM10: the shared Trash-directory location ----------------------------

#[test]
fn trash_dir_is_the_library_trash_subtree_of_home() {
    use crate::trash::{trash_dir, TRASH_LEAF_DIR, TRASH_LIBRARY_DIR};
    let home = comps(&["Users", "root"]);
    assert_eq!(
        trash_dir(&home),
        comps(&["Users", "root", TRASH_LIBRARY_DIR, TRASH_LEAF_DIR])
    );
    // It reads only `home` — nothing is fabricated for an empty home (that
    // parses to no components, the root, upstream), and the leaves are the
    // shared constants, so the location cannot drift from the app's.
    assert_eq!(trash_dir(&[]), comps(&["Library", "Trash"]));
}

// --- FM7b: the long-operation progress + cancel surface -------------------

use crate::progress::{Clash, ProgressModel, ProgressOp, Reading, Subject, Tally};
use crate::render::{
    build_progress_cancel, draw_progress_window, progress_cancel_at, progress_state,
    progress_window_extent,
};
use tairix_controls::state::ActivityState;

use tairix_abi::time::NANOS_PER_SEC_U64 as SEC_NS;

fn reading(done: Tally, total: Option<Tally>, preparing: bool) -> Reading {
    Reading {
        done,
        total,
        preparing,
        removing: false,
    }
}

fn tally(items: u64, bytes: u64) -> Tally {
    Tally { items, bytes }
}

fn copying_to_backup() -> ProgressModel {
    ProgressModel::new(
        ProgressOp::Copy,
        Subject::One(String::from("Photos")),
        Some(String::from("Backup")),
    )
}

#[test]
fn the_headline_says_what_moves_where() {
    assert_eq!(
        copying_to_backup().headline(),
        "Copying \u{201c}Photos\u{201d} to \u{201c}Backup\u{201d}"
    );
    let deleting = ProgressModel::new(ProgressOp::Delete, Subject::Many(12), None);
    assert_eq!(deleting.headline(), "Deleting 12 items");
    assert!(deleting.title().starts_with("Deleting"));
    let trash = ProgressModel::new(ProgressOp::Trash, Subject::Many(1), None);
    assert_eq!(trash.headline(), "Moving 1 item to Trash");
    assert!(trash.title().starts_with("Moving to Trash"));
    let moving = ProgressModel::new(
        ProgressOp::Move,
        Subject::Many(2),
        Some(String::from("Archive")),
    );
    assert_eq!(moving.title(), "Moving\u{2026}");
    assert_eq!(moving.stopped_title(), "Move stopped");
    assert_eq!(trash.stopped_title(), "Move to Trash stopped");
}

/// A whole that is counted is shown as a share of it; until it is counted,
/// and where it could not be, the window states what it has done and no
/// share at all.
#[test]
fn the_share_shown_is_of_a_counted_whole_and_reaches_all_of_it() {
    let mut model = copying_to_backup();
    model.observe(reading(tally(40, 4_000), None, true), "", 0);
    assert!(model.reading().preparing);
    assert_eq!(model.fraction(), None, "no share while it counts");
    assert!(model.figures().starts_with("Preparing"));
    assert!(model.figures().contains("40 items"));

    let whole = tally(100, 10_000_000);
    model.observe(
        reading(tally(50, 2_500_000), Some(whole), false),
        "one.jpg",
        SEC_NS,
    );
    assert_eq!(model.fraction(), Some(250), "a copy goes by its bytes");
    assert_eq!(model.current(), "one.jpg");
    model.observe(reading(whole, Some(whole), false), "last.jpg", 2 * SEC_NS);
    assert_eq!(model.fraction(), Some(1000), "the bar reaches the end");

    let mut uncounted = ProgressModel::new(ProgressOp::Delete, Subject::Many(3), None);
    uncounted.observe(reading(tally(7, 0), None, false), "", 0);
    assert_eq!(uncounted.fraction(), None);
    assert_eq!(uncounted.figures(), "7 items");
    assert!(!uncounted.figures().contains('%'));

    let mut removal = ProgressModel::new(ProgressOp::Delete, Subject::Many(3), None);
    removal.observe(reading(tally(3, 0), Some(tally(12, 900)), false), "", 0);
    assert_eq!(removal.fraction(), Some(250), "a removal goes by its items");
    assert_eq!(removal.figures(), "3 of 12 items");
}

/// A rate is taken only from work against a counted whole: the time an
/// operation spent waiting its turn, or counting, is not time it spent going
/// slowly.
#[test]
fn waiting_and_counting_never_slow_the_stated_rate() {
    let mut model = copying_to_backup();
    let whole = tally(10, 100 * 1024 * 1024);
    let mib = 1024 * 1024;
    model.set_waiting(true);
    model.observe(reading(Tally::default(), None, false), "", 0);
    model.set_waiting(false);
    model.observe(reading(tally(4, 0), None, true), "", 60 * SEC_NS);
    for second in 0..=3 {
        model.observe(
            reading(tally(second, second * 10 * mib), Some(whole), false),
            "",
            (90 + second) * SEC_NS,
        );
    }
    let figures = model.figures();
    assert!(figures.contains("10.0 MiB/s"), "{figures}");
    assert!(figures.contains("about 5 seconds left"), "{figures}");
}

/// A move across volumes removing the originals it carried says so in place of
/// a time left, and the pause does not slow the rate it states once it
/// carries on.
#[test]
fn removing_originals_is_stated_and_never_slows_the_rate() {
    let mut model = ProgressModel::new(
        ProgressOp::Move,
        Subject::One(String::from("Photos")),
        Some(String::from("Backup")),
    );
    let whole = tally(10, 100 * 1024 * 1024);
    let mib = 1024 * 1024;
    for second in 0..=3 {
        model.observe(
            reading(tally(second, second * 10 * mib), Some(whole), false),
            "",
            second * SEC_NS,
        );
    }
    let removing = Reading {
        removing: true,
        ..reading(tally(3, 30 * mib), Some(whole), false)
    };
    model.observe(removing, "", 4 * SEC_NS);
    assert_eq!(model.figures(), "Removing the originals\u{2026}");
    for second in 0..=1 {
        model.observe(
            reading(
                tally(3 + second, (3 + second) * 10 * mib),
                Some(whole),
                false,
            ),
            "",
            (60 + second) * SEC_NS,
        );
    }
    let figures = model.figures();
    assert!(figures.contains("10.0 MiB/s"), "{figures}");
}

/// A pace that has all but stopped is still stated in hours rather than
/// overflowing on the way to them.
#[test]
fn an_all_but_stopped_pace_is_stated_in_hours() {
    let mut model = copying_to_backup();
    let whole = tally(1, u64::MAX);
    model.observe(reading(tally(0, 0), Some(whole), false), "", 0);
    model.observe(reading(tally(0, 3), Some(whole), false), "", 3 * SEC_NS);
    let figures = model.figures();
    assert!(figures.contains("hours left"), "{figures}");
}

/// The rate and the time left are stated only once the readings have held
/// long enough to mean something.
#[test]
fn the_rate_and_time_left_wait_for_the_pace_to_settle() {
    let mut model = copying_to_backup();
    let whole = tally(10, 100 * 1024 * 1024);
    let mib = 1024 * 1024;
    model.observe(reading(tally(0, 0), Some(whole), false), "", 0);
    model.observe(reading(tally(1, 10 * mib), Some(whole), false), "", SEC_NS);
    assert!(!model.figures().contains("left"), "too soon to say");
    for second in 2..=4 {
        model.observe(
            reading(tally(second, second * 10 * mib), Some(whole), false),
            "",
            second * SEC_NS,
        );
    }
    let figures = model.figures();
    assert!(figures.starts_with("40.0 MiB of 100.0 MiB"), "{figures}");
    assert!(figures.contains("10.0 MiB/s"), "{figures}");
    assert!(figures.contains("about 5 seconds left"), "{figures}");
}

#[test]
fn a_waiting_operation_says_so_and_shows_a_still_track() {
    let mut model = copying_to_backup();
    model.set_waiting(true);
    assert!(model.is_waiting());
    assert_eq!(model.figures(), "Waiting for the operations before it");
    assert_eq!(progress_state(&model).activity, ActivityState::Idle);
    model.set_waiting(false);
    model.observe(reading(tally(1, 0), None, true), "", 0);
    assert_eq!(progress_state(&model).activity, ActivityState::Working);
}

/// An operation asking about a name already taken names it and the folder it
/// is taken in, a folder as a folder, and its bar holds still until it is
/// answered.
#[test]
fn a_question_names_the_taken_name_and_holds_the_bar_still() {
    let mut model = copying_to_backup();
    model.observe(reading(tally(1, 0), None, true), "", 0);
    assert_eq!(progress_state(&model).activity, ActivityState::Working);
    model.set_asking(Some(Clash {
        name: String::from("one.jpg"),
        folder: String::from("Photos"),
        folders: false,
    }));
    assert_eq!(
        model.question().as_deref(),
        Some("An item named \u{201c}one.jpg\u{201d} already exists in \u{201c}Photos\u{201d}.")
    );
    assert_eq!(progress_state(&model).activity, ActivityState::Idle);
    model.set_asking(Some(Clash {
        name: String::from("Photos"),
        folder: String::new(),
        folders: true,
    }));
    assert_eq!(
        model.question().as_deref(),
        Some("A folder named \u{201c}Photos\u{201d} already exists there.")
    );
    model.set_asking(None);
    assert_eq!(model.question(), None);
    assert_eq!(progress_state(&model).activity, ActivityState::Working);
}

#[test]
fn progress_cancel_is_latched_and_shown() {
    let mut model = ProgressModel::new(ProgressOp::Delete, Subject::Many(2), None);
    assert!(!model.is_cancel_requested());
    model.request_cancel();
    assert!(model.is_cancel_requested());
    assert!(model.title().starts_with("Cancelling"));
    assert_eq!(
        model.headline(),
        "Deleting 2 items",
        "the headline still names the work"
    );
    assert_eq!(model.figures(), "Cancelling\u{2026}");
    model.request_cancel();
    assert!(model.is_cancel_requested());
    let running = ProgressModel::new(ProgressOp::Delete, Subject::Many(2), None);
    assert_ne!(
        build_progress_cancel(&model).state(),
        build_progress_cancel(&running).state()
    );
}

#[test]
fn a_progress_window_is_sized_to_its_content_and_grows_with_the_density() {
    let theme = Theme::dark();
    let (width, height) = progress_window_extent(Scale::ONE, &theme, false);
    assert!(width > 0 && height > 0);
    let dense = Scale::from_percent(200).expect("a scale");
    let (wide, tall) = progress_window_extent(dense, &theme, false);
    assert!(wide > width && tall > height);
}

#[test]
fn a_progress_window_paints_its_lines_and_bar_without_panicking() {
    use tairix_controls::value::Progress;
    use tairix_raster::Surface;

    let theme = Theme::dark();
    let (width, height) = progress_window_extent(Scale::ONE, &theme, false);
    let client = Rect::new(0, 0, width, height);
    let mut model = copying_to_backup();
    model.observe(
        reading(tally(3, 30), Some(tally(10, 100)), false),
        "three.jpg",
        0,
    );
    let mut trace = Progress::new().uncaptioned();
    trace.set_state(progress_state(&model));
    let mut surface = Surface::new(width, height).expect("surface");
    let before = surface.pixels().to_vec();
    draw_progress_window(
        &mut surface,
        (&model, &trace, None),
        Scale::ONE,
        &theme,
        client,
    );
    assert_ne!(surface.pixels().to_vec(), before);

    let mut tiny = Surface::new(2, 2).expect("tiny surface");
    draw_progress_window(
        &mut tiny,
        (&model, &trace, None),
        Scale::ONE,
        &theme,
        Rect::new(0, 0, 2, 2),
    );
}

/// A window the desktop fitted shorter than its extent keeps its Cancel on
/// show, raised to the client's foot.
#[test]
fn a_progress_window_fitted_shorter_keeps_its_cancel() {
    let theme = Theme::dark();
    let (width, height) = progress_window_extent(Scale::ONE, &theme, false);
    let short = Rect::new(0, 0, width, height - height / 4);
    let reachable = (0..i32::try_from(short.height).unwrap()).any(|y| {
        (0..i32::try_from(width).unwrap())
            .any(|x| progress_cancel_at(short, Scale::ONE, &theme, Point::new(x, y)))
    });
    assert!(
        reachable,
        "Cancel is drawn wholly inside the shorter client"
    );
}

#[test]
fn progress_cancel_at_mirrors_the_cancel_button_and_fails_closed_off_it() {
    let theme = Theme::dark();
    let (width, height) = progress_window_extent(Scale::ONE, &theme, false);
    let client = Rect::new(0, 0, width, height);
    let mut hits = 0u32;
    for y in 0..i32::try_from(height).unwrap() {
        for x in 0..i32::try_from(width).unwrap() {
            if progress_cancel_at(client, Scale::ONE, &theme, Point::new(x, y)) {
                hits += 1;
                assert!(x > i32::try_from(width / 2).unwrap());
                assert!(y > i32::try_from(height / 2).unwrap());
            }
        }
    }
    assert!(hits > 0, "the Cancel button is reachable");
    assert!(!progress_cancel_at(
        client,
        Scale::ONE,
        &theme,
        Point::new(-5, -5)
    ));
    let tiny = Rect::new(0, 0, 4, 4);
    assert!(!progress_cancel_at(
        tiny,
        Scale::ONE,
        &theme,
        Point::new(1, 1)
    ));
}

mod trash {
    use alloc::string::String;
    use alloc::vec;
    use alloc::vec::Vec;

    use crate::entry::Entry;
    use crate::execute::VolumeId;
    use crate::trash::{
        empty_trash_plan, trash_dest_path, trash_strategy, TrashError, TrashStrategy,
    };

    fn vol(byte: u8) -> VolumeId {
        VolumeId::new([byte; 16])
    }

    fn owned(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|p| String::from(*p)).collect()
    }

    fn child(name: &str, is_dir: bool) -> Entry {
        if is_dir {
            Entry::directory(name)
        } else {
            Entry::file(name)
        }
    }

    #[test]
    fn same_volume_moves_and_cross_volume_unlinks() {
        // An item on the same volume as Trash is a cheap recoverable rename;
        // a different volume falls back to the irreversible unlink.
        assert_eq!(trash_strategy(vol(7), vol(7)), TrashStrategy::Move);
        assert_eq!(trash_strategy(vol(1), vol(2)), TrashStrategy::Unlink);
    }

    #[test]
    fn a_free_name_lands_unchanged_under_the_trash_dir() {
        let trash = owned(&["Users", "root", "Library", "Trash"]);
        let dest = trash_dest_path(&trash, "notes.txt", &[]).expect("free name");
        assert_eq!(
            dest,
            owned(&["Users", "root", "Library", "Trash", "notes.txt"])
        );
    }

    #[test]
    fn a_clashing_name_disambiguates_before_the_extension() {
        let trash = owned(&["Trash"]);
        let taken = owned(&["notes.txt"]);
        let dest = trash_dest_path(&trash, "notes.txt", &taken).expect("disambiguated");
        assert_eq!(dest.last().map(String::as_str), Some("notes (2).txt"));
    }

    #[test]
    fn a_clashing_typed_name_disambiguates_before_its_file_type() {
        let trash = owned(&["Trash"]);
        for (leaf, expected) in [
            ("Logo,b60", "Logo (2),b60"),
            ("notes.txt,fff", "notes (2).txt,fff"),
        ] {
            let taken = owned(&[leaf]);
            let dest = trash_dest_path(&trash, leaf, &taken).expect("disambiguated");
            assert_eq!(dest.last().map(String::as_str), Some(expected), "{leaf}");
        }
    }

    #[test]
    fn disambiguation_skips_every_taken_suffix_in_order() {
        let trash = owned(&["Trash"]);
        let taken = owned(&["notes.txt", "notes (2).txt", "notes (3).txt"]);
        let dest = trash_dest_path(&trash, "notes.txt", &taken).expect("disambiguated");
        assert_eq!(dest.last().map(String::as_str), Some("notes (4).txt"));
    }

    #[test]
    fn a_name_with_no_extension_disambiguates_as_a_whole() {
        let trash = owned(&["Trash"]);
        let taken = owned(&["report"]);
        let dest = trash_dest_path(&trash, "report", &taken).expect("disambiguated");
        assert_eq!(dest.last().map(String::as_str), Some("report (2)"));
    }

    #[test]
    fn a_dotfile_disambiguates_after_the_whole_name() {
        // A leading-dot name has no extension to split on, so the suffix lands
        // after the whole name rather than before the leading dot.
        let trash = owned(&["Trash"]);
        let taken = owned(&[".profile"]);
        let dest = trash_dest_path(&trash, ".profile", &taken).expect("disambiguated");
        assert_eq!(dest.last().map(String::as_str), Some(".profile (2)"));
    }

    #[test]
    fn a_root_trash_dir_is_refused() {
        assert_eq!(
            trash_dest_path(&[], "notes.txt", &[]),
            Err(TrashError::RootTrash)
        );
    }

    #[test]
    fn an_invalid_original_name_is_refused() {
        let trash = owned(&["Trash"]);
        for bad in ["", ".", "..", "a/b", "a:b"] {
            assert_eq!(
                trash_dest_path(&trash, bad, &[]),
                Err(TrashError::InvalidName),
                "name {bad:?} must be refused"
            );
        }
    }

    #[test]
    fn a_disambiguation_past_the_name_limit_is_refused() {
        // The original leaf is exactly at the 255-byte per-name limit (a valid
        // name), but a forced " (2)" disambiguation would push it over: refused
        // (TooLong), never truncated to a name that could collide.
        let trash = owned(&["Trash"]);
        let leaf = "a".repeat(255); // exactly the per-name limit: a valid leaf.
        let taken = vec![leaf.clone()];
        assert_eq!(
            trash_dest_path(&trash, &leaf, &taken),
            Err(TrashError::TooLong)
        );
    }

    // --- FM11: emptying the Trash --------------------------------------------

    #[test]
    fn emptying_removes_every_child_under_the_trash_dir_not_the_dir_itself() {
        let trash = owned(&["Users", "root", "Library", "Trash"]);
        let children = vec![
            child("notes.txt", false).with_id(super::node(1)),
            child("old_project", true),
        ];
        let plan = empty_trash_plan(&trash, &children)
            .expect("a valid listing")
            .expect("a non-empty Trash yields a plan");

        // One target per child, in listing order — the Trash directory itself is
        // never a target, so emptying leaves the (now-empty) folder in place.
        assert_eq!(plan.len(), 2);
        let targets = plan.targets();
        assert_eq!(
            targets[0].path(),
            owned(&["Users", "root", "Library", "Trash", "notes.txt"]).as_slice()
        );
        assert!(!targets[0].is_directory());
        // Each child carries the node the listing showed, so a name swapped
        // since the listing is left alone.
        assert_eq!(targets[0].id(), super::node(1));
        assert_eq!(
            targets[1].path(),
            owned(&["Users", "root", "Library", "Trash", "old_project"]).as_slice()
        );
        assert!(targets[1].is_directory());
        // A directory-backed child is removed with everything beneath it.
        assert!(plan.has_directories());
    }

    #[test]
    fn emptying_an_already_empty_trash_is_a_no_op_not_an_error() {
        let trash = owned(&["Users", "root", "Library", "Trash"]);
        assert_eq!(empty_trash_plan(&trash, &[]), Ok(None));
    }

    #[test]
    fn emptying_a_root_trash_dir_is_refused() {
        // An empty Trash path would spell each child as a top-level root entry:
        // refused rather than risk removing outside Trash.
        let children = vec![child("notes.txt", false)];
        assert_eq!(empty_trash_plan(&[], &children), Err(TrashError::RootTrash));
    }

    #[test]
    fn an_invalid_child_name_refuses_the_whole_empty() {
        let trash = owned(&["Trash"]);
        for bad in ["", ".", "..", "a/b", "a:b"] {
            let children = vec![child("safe.txt", false), child(bad, false)];
            assert_eq!(
                empty_trash_plan(&trash, &children),
                Err(TrashError::InvalidName),
                "a child named {bad:?} must refuse the whole empty"
            );
        }
    }
}

// --- The location a window title carries ----------------------------------

mod title_location {
    use super::comps;
    use crate::vfs::{
        push_shown_name, spell_absolute_path, spell_title_location, write_document_title,
    };
    use alloc::string::String;
    use tairix_abi::window_ipc::{WindowTitle, WINDOW_TITLE_MAX};
    use tairix_font::ELLIPSIS;

    /// The title budget an app really has, so the tests measure the fit the
    /// window channel will accept rather than a number of their own.
    const BUDGET: usize = WINDOW_TITLE_MAX;

    #[test]
    fn a_path_that_fits_is_spelled_whole() {
        assert_eq!(spell_title_location(&comps(&[]), BUDGET), "/");
        assert_eq!(
            spell_title_location(&comps(&["Users", "root", "Documents"]), BUDGET),
            "/Users/root/Documents"
        );
    }

    /// The folder the window is *in* is what the reader needs, so the oldest
    /// ancestors go first and the leaf always survives.
    #[test]
    fn a_long_path_drops_leading_components_behind_the_mark() {
        let deep = comps(&["Users", "root", "Documents", "Projects", "tairix", "plans"]);
        let fitted = spell_title_location(&deep, 24);

        assert!(fitted.len() <= 24, "{fitted:?} exceeds the budget");
        assert!(fitted.starts_with(ELLIPSIS), "{fitted:?} carries no mark");
        assert!(fitted.ends_with("/plans"), "{fitted:?} dropped the leaf");
        assert_eq!(fitted, alloc::format!("{ELLIPSIS}/tairix/plans"));
    }

    /// Whole components are dropped, never a partial name: what is shown is a
    /// real path suffix, so it cannot read as a directory that does not exist.
    #[test]
    fn every_kept_component_is_whole() {
        let deep = comps(&["alpha", "bravo", "charlie", "delta"]);
        for budget in 0..=40 {
            let fitted = spell_title_location(&deep, budget);
            assert!(fitted.len() <= budget, "{fitted:?} exceeds {budget}");
            let Some(tail) = fitted.strip_prefix(ELLIPSIS) else {
                continue;
            };
            for component in tail.split('/').filter(|part| !part.is_empty()) {
                assert!(
                    deep.iter().any(|whole| whole == component) || "delta".starts_with(component),
                    "{component:?} is neither a whole component nor a cut leaf"
                );
            }
        }
    }

    /// A name a foreign volume can carry but a title field refuses must still
    /// yield a usable title, or a window could never state where it is. The
    /// path spelled for *opening* the directory keeps the byte as it is.
    #[test]
    fn a_control_character_in_a_name_is_shown_not_refused() {
        let hostile = comps(&["Users", "note\u{7}here"]);

        let title = spell_title_location(&hostile, BUDGET);

        assert!(
            WindowTitle::new(&title).is_ok(),
            "the channel must accept {title:?}"
        );
        assert_eq!(title, "/Users/note\u{FFFD}here");
        assert!(
            spell_absolute_path(&hostile).contains('\u{7}'),
            "the path opened is spelled exactly as it is on disk"
        );
    }

    /// A name that would hide, reorder or stack over what it says is shown
    /// escaped, so a title can never read as a name it is not.
    #[test]
    fn a_name_that_hides_what_it_says_is_shown_escaped() {
        let hostile = comps(&[
            "Users",
            "invoice\u{202e}fdp.exe",
            "a\u{200b}b\u{301}\u{301}",
        ]);

        let title = spell_title_location(&hostile, BUDGET);

        assert_eq!(
            title,
            "/Users/invoice\u{FFFD}fdp.exe/a\u{FFFD}b\u{301}\u{FFFD}"
        );
        assert!(WindowTitle::new(&title).is_ok());
    }

    /// The replacement mark is wider than the byte it stands for, so a name
    /// made entirely of them must still be fitted, not overflow the field.
    #[test]
    fn a_name_of_control_characters_still_fits_the_budget() {
        let noisy = comps(&["Users", &"\u{7}".repeat(40)]);

        let title = spell_title_location(&noisy, BUDGET);

        assert!(title.len() <= BUDGET, "{title:?} exceeds the budget");
        assert!(WindowTitle::new(&title).is_ok());
    }

    /// A document name is spelled into a title within any budget: whole when
    /// it fits, otherwise a prefix cut on a character before the mark, with
    /// every control character shown — so the channel always accepts it.
    #[test]
    fn a_document_name_fits_any_budget_the_channel_accepts() {
        for name in [
            "notes.txt",
            "\u{4e2d}\u{6587}\u{6587}\u{4ef6}.txt",
            "bad\u{7}name.conf",
            "invoice\u{202e}fdp.exe",
            "e\u{301}\u{301}\u{301}\u{301}\u{301}.txt",
        ] {
            for budget in 0..=24 {
                let mut title = String::from("*");
                push_shown_name(&mut title, name, budget);
                let spelled = &title[1..];
                assert!(spelled.len() <= budget, "{spelled:?} exceeds {budget}");
                assert!(WindowTitle::new(&title).is_ok(), "{title:?} is refused");
                let shown: String = tairix_visible::shown_chars(name).collect();
                if shown.len() <= budget {
                    assert_eq!(spelled, shown);
                } else if budget >= ELLIPSIS.len() {
                    let (start, end) = spelled.split_once(ELLIPSIS).expect("the mark");
                    assert!(
                        shown.starts_with(start),
                        "{start:?} is not where {shown:?} starts"
                    );
                    assert!(
                        end.is_empty() || (end.starts_with('.') && shown.ends_with(end)),
                        "{end:?} is not {shown:?}'s extension"
                    );
                } else {
                    assert!(shown.starts_with(spelled));
                }
            }
        }
    }

    /// A name too long for its field gives up its middle: the start reads as
    /// the name and the extension still says what kind of file it is, unless
    /// keeping it would leave the start less room than the extension takes.
    #[test]
    fn a_shortened_name_keeps_its_extension() {
        let mut shown = String::new();
        push_shown_name(&mut shown, "averyveryverylongfilename.extension", 25);
        assert_eq!(shown, alloc::format!("averyveryver{ELLIPSIS}.extension"));

        shown.clear();
        push_shown_name(&mut shown, "report.a-very-long-extension-indeed", 25);
        assert_eq!(shown, alloc::format!("report.a-very-long-ext{ELLIPSIS}"));

        shown.clear();
        push_shown_name(&mut shown, ".a-hidden-name-with-no-extension", 16);
        assert_eq!(shown, alloc::format!(".a-hidden-nam{ELLIPSIS}"));
    }

    /// A budget too small even for the mark and the leaf still yields a
    /// readable name rather than nothing. The name shown is always a prefix of
    /// the real one, so a multi-byte `char` is never cut in half.
    #[test]
    fn a_budget_too_small_for_the_leaf_cuts_the_name() {
        const NAME: &str = "Ünterlagen";
        let leaf = comps(&[NAME]);
        for budget in 0..=16 {
            let fitted = spell_title_location(&leaf, budget);
            assert!(fitted.len() <= budget, "{fitted:?} exceeds {budget}");
            let shown = fitted
                .strip_prefix(ELLIPSIS)
                .unwrap_or(fitted.as_str())
                .trim_start_matches('/');
            assert!(
                NAME.starts_with(shown),
                "{shown:?} is not a prefix of the real name"
            );
        }
        assert_eq!(spell_title_location(&leaf, 0), "");
    }

    /// A document window's title leads with the changed mark, follows the
    /// name with the read-only one, ends with the application, and — for any
    /// name at all — is one the channel accepts, the name giving way first.
    #[test]
    fn a_document_title_carries_its_marks_and_always_fits() {
        let mut title = String::from("stale");
        write_document_title(&mut title, "notes.txt", false, false, "TextEdit");
        assert_eq!(title, "notes.txt \u{2014} TextEdit");
        write_document_title(&mut title, "notes.txt", true, true, "TextEdit");
        assert_eq!(title, "*notes.txt (read-only) \u{2014} TextEdit");

        let long = "n".repeat(4 * WINDOW_TITLE_MAX);
        write_document_title(&mut title, &long, true, true, "Paint");
        assert!(WindowTitle::new(&title).is_ok(), "{title:?} is refused");
        assert!(title.starts_with("*nnn"));
        assert!(title.ends_with(&alloc::format!("{ELLIPSIS} (read-only) \u{2014} Paint")));
    }
}

// --- Folder occupancy ----------------------------------------------------
//
// A directory's `size` is `0` and no VFS surface reports a child count, so
// "does this folder hold anything?" is a separate, per-child directory read.
// These tests pin what that read costs as much as what it draws.

mod occupancy {
    use super::BAND;
    use super::*;

    use alloc::rc::Rc;
    use core::cell::RefCell;

    use tairix_abi::fs::FileKind;
    use tairix_abi::time::Time64;
    use tairix_icon::{FolderSample, SampleCard};

    use crate::entry::{EntryKind, Occupancy};
    use crate::media::{folder_sample, icon_for_entry};
    use crate::render::visible_range;
    use crate::vfs::VfsDirectorySource;

    /// The probe tally a test reads while the browser holds the source.
    type Probes = Rc<RefCell<BTreeMap<String, usize>>>;

    /// A source over an in-memory tree that counts every occupancy probe, so
    /// a test can assert what the browser *asked the filesystem*, not only
    /// what it drew.
    struct ProbeFs {
        dirs: BTreeMap<String, Vec<Entry>>,
        refused: BTreeSet<String>,
        probes: Probes,
    }

    impl ProbeFs {
        fn new(root: Vec<Entry>) -> Self {
            let mut dirs = BTreeMap::new();
            dirs.insert("/".to_string(), root);
            Self {
                dirs,
                refused: BTreeSet::new(),
                probes: Probes::default(),
            }
        }

        fn with_dir(mut self, path: &str, children: Vec<Entry>) -> Self {
            self.dirs.insert(path.to_string(), children);
            self
        }

        fn refusing(mut self, path: &str) -> Self {
            self.refused.insert(path.to_string());
            self
        }

        fn tally(&self) -> Probes {
            Rc::clone(&self.probes)
        }
    }

    impl DirectorySource for ProbeFs {
        fn list(&mut self, components: &[String]) -> Result<Listing, Errno> {
            self.dirs
                .get(&key(components))
                .cloned()
                .map(Listing::Ready)
                .ok_or(Errno::NotFound)
        }

        fn has_children(&mut self, components: &[String]) -> Result<Probe, Errno> {
            let path = key(components);
            *self.probes.borrow_mut().entry(path.clone()).or_insert(0) += 1;
            if self.refused.contains(&path) {
                return Err(Errno::PermissionDenied);
            }
            self.dirs
                .get(&path)
                .map(|children| {
                    if children.is_empty() {
                        Probe::Empty
                    } else {
                        Probe::Holds(FolderSample::default())
                    }
                })
                .ok_or(Errno::NotFound)
        }
    }

    /// How many times `path` was probed.
    fn probes_of(tally: &Probes, path: &str) -> usize {
        tally.borrow().get(path).copied().unwrap_or(0)
    }

    /// How many probes were made in total.
    fn total_probes(tally: &Probes) -> usize {
        tally.borrow().values().sum()
    }

    /// The viewport every test in this module renders and measures against.
    fn viewport() -> Rect {
        Rect::new(0, 0, 400, 400)
    }

    /// A root holding one empty and one occupied directory.
    fn empty_and_full() -> ProbeFs {
        ProbeFs::new(vec![
            Entry::directory("aa-empty"),
            Entry::directory("bb-full"),
        ])
        .with_dir("/aa-empty", Vec::new())
        .with_dir("/bb-full", vec![Entry::file("child")])
    }

    /// Resolve occupancy for everything the browser would draw — what the app
    /// does at the head of each frame — answering whether any cue moved.
    fn resolve_visible<S: DirectorySource>(browser: &mut Browser<S>) -> bool {
        let range = visible_range(browser, Scale::ONE, &Theme::dark(), viewport(), BAND);
        browser.resolve_occupancy(range)
    }

    /// Render `browser` with no artwork, so every icon is the built-in glyph.
    fn frame<S: DirectorySource>(browser: &Browser<S>, artwork: &mut dyn IconArtwork) -> Surface {
        paint(
            browser,
            Scale::ONE,
            &Theme::dark(),
            viewport(),
            &crate::ManagerChrome::none(),
            artwork,
        )
    }

    /// The icon kind each tile of a grid render asked artwork for, in order.
    fn tile_kinds<S: DirectorySource>(browser: &Browser<S>) -> Vec<IconKind> {
        let mut artwork = RecordingArtwork::new(8, Color::rgb(0x10, 0x20, 0x30));
        let _ = frame(browser, &mut artwork);
        content_kinds(&artwork.asked)
    }

    /// A probe batch of `entries`, as one read of a directory answers it.
    fn batch(entries: &[(&str, FileKind)]) -> Vec<u8> {
        let mut out = Vec::new();
        for &(name, kind) in entries {
            let mut record = [0u8; tairix_abi::fs::DirEntry::MAX_LEN];
            let len = tairix_abi::fs::DirEntry {
                kind,
                size: 0,
                allocated: 0,
                modified: tairix_abi::time::Time64::UNIX_EPOCH,
                id: tairix_abi::fs::FileId::NONE,
                nlink: 1,
                name: name.as_bytes(),
                content_gen: 0,
            }
            .encode_into(&mut record)
            .expect("encodes");
            out.extend_from_slice(&record[..len]);
        }
        out
    }

    #[test]
    fn a_probing_vfs_source_samples_what_one_batch_holds() {
        let held = batch(&[
            ("a.jpg", FileKind::Regular),
            ("sub", FileKind::Directory),
            ("b.jpg", FileKind::Regular),
            ("notes.txt", FileKind::Regular),
        ]);
        // The listing names no file, so the pictures are drawn as their kind.
        let want = FolderSample::new([
            SampleCard::Kind(IconKind::ImageJpeg),
            SampleCard::Kind(IconKind::Text),
            SampleCard::Kind(IconKind::ImageJpeg),
        ]);
        for (records, want) in [(Vec::new(), Probe::Empty), (held, Probe::Holds(want))] {
            let mut source = VfsDirectorySource::probing(
                |_: &str| Err::<Vec<u8>, _>(Errno::NotImplemented),
                ListingOnly,
                move |_: &str, buf: &mut [u8]| {
                    buf[..records.len()].copy_from_slice(&records);
                    Ok(records.len())
                },
            );
            assert_eq!(source.has_children(&["d".to_string()]), Ok(want));
        }

        // Any other refusal is surfaced, never guessed at.
        let mut refusing = VfsDirectorySource::probing(
            |_: &str| Err::<Vec<u8>, _>(Errno::NotImplemented),
            ListingOnly,
            |_: &str, _: &mut [u8]| Err(Errno::PermissionDenied),
        );
        assert_eq!(
            refusing.has_children(&["d".to_string()]),
            Err(Errno::PermissionDenied)
        );
    }

    /// One listed member of the folder `/d`: identified when `node` is
    /// non-zero.
    fn member(name: &'static str, kind: FileKind, node: u64) -> tairix_abi::fs::DirEntry<'static> {
        tairix_abi::fs::DirEntry {
            kind,
            size: 64,
            allocated: 64,
            modified: Time64::from_secs(1_700_000_000),
            id: if node == 0 {
                tairix_abi::fs::FileId::NONE
            } else {
                tairix_abi::fs::FileId {
                    volume: [5; 16],
                    node,
                }
            },
            nlink: 1,
            name: name.as_bytes(),
            content_gen: 0,
        }
    }

    /// What each card of `sample` is: the member's kind, and the path of the
    /// picture it prints, if it prints one.
    fn cards(sample: &FolderSample) -> Vec<(IconKind, Option<String>)> {
        sample
            .cards()
            .map(|card| {
                (
                    card.kind(),
                    card.picture().map(|picture| picture.path.clone()),
                )
            })
            .collect()
    }

    fn sample_of(members: &[tairix_abi::fs::DirEntry<'_>]) -> FolderSample {
        folder_sample(
            &["d".to_string()],
            members.iter().map(|member| (*member, None)),
        )
    }

    /// Variety first: one card for each of the most frequent families, ties
    /// going to whichever was seen first, each the family's first member in
    /// listing order — an identified picture as its own content. Folders and
    /// files of no recognised type make no card, and a bundle is a program.
    #[test]
    fn a_folder_sample_shows_each_frequent_family_first() {
        let sample = sample_of(&[
            member("song.mp3", FileKind::Regular, 1),
            member("a.png", FileKind::Regular, 2),
            member("b.jpg", FileKind::Regular, 3),
            member("c.jpg", FileKind::Regular, 4),
            member("film.mkv", FileKind::Regular, 5),
            member("other.mp3", FileKind::Regular, 6),
            member("blob.bin", FileKind::Regular, 7),
            member("Folder", FileKind::Directory, 8),
            member("Paint.app", FileKind::Directory, 9),
        ]);
        assert_eq!(
            cards(&sample),
            [
                (IconKind::ImagePng, Some(String::from("/d/a.png"))),
                (IconKind::Audio, None),
                (IconKind::Video, None),
            ],
            "three pictures, two songs, then a video and a program tied, the video seen first"
        );
        assert!(sample_of(&[
            member("Folder", FileKind::Directory, 1),
            member("x.bin", FileKind::Regular, 2),
        ])
        .is_empty());
    }

    /// Then fill: cards left over go round the families again while one has
    /// members not yet shown, so a folder of photos shows three of them, of
    /// text three text cards, and of photos and one PDF two photos and the PDF.
    #[test]
    fn a_folder_sample_fills_from_the_families_it_holds() {
        let photos = sample_of(&[
            member("1.jpg", FileKind::Regular, 1),
            member("2.jpg", FileKind::Regular, 2),
            member("3.jpg", FileKind::Regular, 3),
            member("4.jpg", FileKind::Regular, 4),
        ]);
        assert_eq!(
            cards(&photos),
            ["/d/1.jpg", "/d/2.jpg", "/d/3.jpg"]
                .map(|path| (IconKind::ImageJpeg, Some(String::from(path))))
        );
        let mixed = sample_of(&[
            member("1.jpg", FileKind::Regular, 1),
            member("2.jpg", FileKind::Regular, 2),
            member("report.pdf", FileKind::Regular, 3),
            member("3.jpg", FileKind::Regular, 4),
        ]);
        assert_eq!(
            cards(&mixed),
            [
                (IconKind::ImageJpeg, Some(String::from("/d/1.jpg"))),
                (IconKind::Pdf, None),
                (IconKind::ImageJpeg, Some(String::from("/d/2.jpg"))),
            ]
        );
        let text = sample_of(&[
            member("a.txt", FileKind::Regular, 1),
            member("b.txt", FileKind::Regular, 2),
            member("c.txt", FileKind::Regular, 3),
            member("d.txt", FileKind::Regular, 4),
        ]);
        assert_eq!(cards(&text), vec![(IconKind::Text, None); 3]);
        let one = sample_of(&[member("only.txt", FileKind::Regular, 1)]);
        assert_eq!(cards(&one), [(IconKind::Text, None)]);
    }

    /// A picture the listing names no file for, or one that is a link, is
    /// drawn as its kind: there is nothing an open could be checked against.
    #[test]
    fn an_unidentified_or_linked_picture_is_drawn_as_its_kind() {
        let sample = sample_of(&[
            member("plain.png", FileKind::Regular, 0),
            member("link.png", FileKind::Symlink, 2),
        ]);
        assert!(!sample.has_pictures(), "{sample:?}");
    }

    #[test]
    fn a_source_built_without_a_probe_offers_none() {
        // The trusted picker's source: it never reads a directory it is only
        // displaying, so the cue degrades to the plain folder.
        let mut picker =
            VfsDirectorySource::new(|_: &str| Err::<Vec<u8>, _>(Errno::NotFound), ListingOnly);
        assert_eq!(
            picker.has_children(&["d".to_string()]),
            Err(Errno::NotImplemented)
        );
    }

    #[test]
    fn the_grid_draws_the_filled_folder_only_for_a_directory_that_holds_something() {
        let mut browser = Browser::open_root(empty_and_full()).expect("root");
        browser.set_view_mode(ViewMode::LargeIcons);

        assert_eq!(
            tile_kinds(&browser),
            vec![IconKind::Folder, IconKind::Folder],
            "an unprobed folder never claims contents"
        );

        resolve_visible(&mut browser);
        assert_eq!(
            tile_kinds(&browser),
            vec![IconKind::Folder, IconKind::FolderFilled]
        );
    }

    #[test]
    fn the_list_row_draws_the_filled_folder_only_for_a_directory_that_holds_something() {
        let mut browser = Browser::open_root(empty_and_full()).expect("root");
        browser.set_view_mode(ViewMode::List);
        let plain = frame(&browser, &mut NoArtwork).pixels().to_vec();

        resolve_visible(&mut browser);
        assert_eq!(
            browser
                .entries()
                .iter()
                .map(|entry| icon_for_entry(entry, browser.folder().expect("a folder")))
                .collect::<Vec<_>>(),
            vec![IconKind::Folder, IconKind::FolderFilled]
        );
        assert_ne!(frame(&browser, &mut NoArtwork).pixels(), plain.as_slice());

        // A refused probe is indistinguishable from an empty folder on
        // screen: an unknown answer never claims contents.
        let mut refused = Browser::open_root(empty_and_full().refusing("/bb-full")).expect("root");
        refused.set_view_mode(ViewMode::List);
        resolve_visible(&mut refused);
        assert_eq!(frame(&refused, &mut NoArtwork).pixels(), plain.as_slice());
    }

    #[test]
    fn a_refused_probe_is_recorded_and_never_retried() {
        let source = ProbeFs::new(vec![Entry::directory("locked")]).refusing("/locked");
        let tally = source.tally();
        let mut browser = Browser::open_root(source).expect("root");

        for _ in 0..5 {
            resolve_visible(&mut browser);
        }

        assert_eq!(probes_of(&tally, "/locked"), 1);
        assert_eq!(browser.entries()[0].occupancy(), &Occupancy::Indeterminate);
        assert_eq!(
            icon_for_entry(&browser.entries()[0], browser.folder().expect("a folder")),
            IconKind::Folder
        );
    }

    /// A source that probes elsewhere leaves the entry unanswered, so a paint
    /// may resolve occupancy without doing any I/O and the cue is drawn a frame
    /// later. The re-ask is what makes that work: latching a pending probe as
    /// indeterminate would mean the answer never arrived.
    #[test]
    fn a_pending_probe_leaves_the_entry_unanswered_and_is_asked_again() {
        /// A source whose probe is answered by somebody else: the first ask
        /// records it, a later one answers.
        struct Deferring {
            entries: Vec<Entry>,
            asks: usize,
        }

        impl DirectorySource for Deferring {
            fn list(&mut self, _components: &[String]) -> Result<Listing, Errno> {
                Ok(Listing::Ready(self.entries.clone()))
            }

            fn has_children(&mut self, _components: &[String]) -> Result<Probe, Errno> {
                self.asks += 1;
                if self.asks > 2 {
                    return Ok(Probe::Holds(FolderSample::default()));
                }
                Ok(Probe::Pending)
            }
        }

        let mut browser = Browser::open_root(Deferring {
            entries: vec![Entry::directory("later")],
            asks: 0,
        })
        .expect("root");

        resolve_visible(&mut browser);
        assert_eq!(
            browser.entries()[0].occupancy(),
            &Occupancy::Unprobed,
            "a pending probe must not latch an answer"
        );
        resolve_visible(&mut browser);
        assert_eq!(browser.entries()[0].occupancy(), &Occupancy::Unprobed);
        resolve_visible(&mut browser);
        assert_eq!(
            browser.entries()[0].occupancy(),
            &Occupancy::NonEmpty(FolderSample::default())
        );
    }

    /// A deferring app repaints on the resolve that *adopts* an answer, so the
    /// resolve has to say whether one moved: a delivery that answered nothing
    /// the window is showing must not cost a frame.
    /// A source whose probe is answered by somebody else, as the deferring
    /// app's is.
    struct Deferring {
        answer: Rc<RefCell<Option<bool>>>,
    }

    impl DirectorySource for Deferring {
        fn list(&mut self, _components: &[String]) -> Result<Listing, Errno> {
            Ok(Listing::Ready(vec![Entry::directory("later")]))
        }

        fn has_children(&mut self, _components: &[String]) -> Result<Probe, Errno> {
            Ok(match *self.answer.borrow() {
                Some(true) => Probe::Holds(FolderSample::default()),
                Some(false) => Probe::Empty,
                None => Probe::Pending,
            })
        }
    }

    #[test]
    fn a_resolve_reports_whether_any_cue_moved() {
        let mut browser = Browser::open_root(empty_and_full()).expect("root");

        assert!(
            resolve_visible(&mut browser),
            "the first resolve answers both folders"
        );
        assert!(
            !resolve_visible(&mut browser),
            "nothing is left unprobed, so nothing moved and no frame is owed"
        );

        // A refused probe is an answer too: it moves the entry off
        // `Unprobed`, so it is adopted once and never asked again. Like an
        // empty folder it draws the plain picture it drew before, so neither
        // owes a frame.
        let source = empty_and_full().refusing("/bb-full");
        let tally = source.tally();
        let mut refused = Browser::open_root(source).expect("root");
        assert!(!resolve_visible(&mut refused));
        assert_eq!(refused.entries()[1].occupancy(), &Occupancy::Indeterminate);
        assert!(!resolve_visible(&mut refused));
        assert_eq!(probes_of(&tally, "/bb-full"), 1, "never asked again");

        // A source that answers elsewhere moves nothing until its answer
        // lands, which is exactly the deferred app's case.
        let answer = Rc::new(RefCell::new(None));
        let mut deferred = Browser::open_root(Deferring {
            answer: Rc::clone(&answer),
        })
        .expect("root");
        assert!(
            !resolve_visible(&mut deferred),
            "a pending probe moves nothing, so a paint that only asked owes no second frame"
        );
        *answer.borrow_mut() = Some(true);
        assert!(resolve_visible(&mut deferred));
        assert_eq!(
            icon_for_entry(&deferred.entries()[0], deferred.folder().expect("a folder")),
            IconKind::FolderFilled
        );
        assert!(!resolve_visible(&mut deferred));
    }

    #[test]
    fn files_and_bundles_are_never_probed() {
        let source = ProbeFs::new(vec![
            Entry::file("notes.txt"),
            Entry::new("Thing.app", EntryKind::Bundle, 0, Time64::UNIX_EPOCH),
        ])
        .with_dir("/Thing.app", vec![Entry::file("Run")]);
        let tally = source.tally();
        let mut browser = Browser::open_root(source).expect("root");

        resolve_visible(&mut browser);

        assert_eq!(total_probes(&tally), 0);
        assert!(browser
            .entries()
            .iter()
            .all(|entry| entry.occupancy() == &Occupancy::Unprobed));
    }

    #[test]
    fn an_answered_entry_is_not_probed_again_and_a_reload_re_probes() {
        let source = empty_and_full();
        let tally = source.tally();
        let mut browser = Browser::open_root(source).expect("root");

        resolve_visible(&mut browser);
        resolve_visible(&mut browser);
        assert_eq!(probes_of(&tally, "/aa-empty"), 1);
        assert_eq!(probes_of(&tally, "/bb-full"), 1);

        // A reload probes every folder again, but shows each previous answer
        // meanwhile rather than blinking back to the plain folder.
        let answered: Vec<Occupancy> = browser
            .entries()
            .iter()
            .map(|entry| entry.occupancy().clone())
            .collect();
        browser.refresh().expect("refresh");
        let shown: Vec<Occupancy> = browser
            .entries()
            .iter()
            .map(|entry| entry.occupancy().clone())
            .collect();
        assert_eq!(shown, answered);
        assert!(browser
            .entries()
            .iter()
            .filter(|entry| entry.is_directory())
            .all(Entry::needs_occupancy_probe));
        resolve_visible(&mut browser);
        assert_eq!(probes_of(&tally, "/aa-empty"), 2);
        assert_eq!(probes_of(&tally, "/bb-full"), 2);
    }

    #[test]
    fn a_huge_listing_probes_only_what_is_on_screen() {
        const ENTRIES: usize = 100_000;
        let mut root = Vec::with_capacity(ENTRIES);
        for i in 0..ENTRIES {
            root.push(Entry::directory(format!("d{i:06}")));
        }
        let mut source = ProbeFs::new(root);
        for i in 0..ENTRIES {
            source.dirs.insert(format!("/d{i:06}"), Vec::new());
        }
        let tally = source.tally();
        let mut browser = Browser::open_root(source).expect("root");
        browser.set_view_mode(ViewMode::List);

        let on_screen = visible_range(&browser, Scale::ONE, &Theme::dark(), viewport(), BAND).len();
        assert!(
            on_screen > 0 && on_screen < ENTRIES,
            "the window, not the listing"
        );

        resolve_visible(&mut browser);
        assert_eq!(total_probes(&tally), on_screen);

        // Scrolling one row on pays for the row that entered the window and
        // re-asks nothing already answered.
        browser.set_scroll_offset(u64::from(crate::render::row_height(
            Scale::ONE,
            &Theme::dark(),
        )));
        resolve_visible(&mut browser);
        assert_eq!(total_probes(&tally), on_screen + 1);

        // Scrolling back over answered rows costs nothing at all.
        browser.set_scroll_offset(0);
        resolve_visible(&mut browser);
        assert_eq!(total_probes(&tally), on_screen + 1);
    }
}

// --- Entry labels --------------------------------------------------------

mod entry_labels {
    use super::*;

    use crate::render::entry_label;

    /// One entry named `name`, of `kind`, rendered in the list view.
    fn one_entry_list(entry: Entry) -> Surface {
        let mut dirs = BTreeMap::new();
        dirs.insert("/".to_string(), vec![entry]);
        let mut browser = Browser::open_root(MockFs {
            dirs,
            denied: BTreeSet::new(),
            deny_after_first: BTreeSet::new(),
            reads: BTreeMap::new(),
            root_after_refresh: None,
        })
        .expect("root");
        browser.set_view_mode(ViewMode::List);
        paint(
            &browser,
            Scale::ONE,
            &Theme::dark(),
            Rect::new(0, 0, 400, 400),
            &crate::ManagerChrome::none(),
            &mut NoArtwork,
        )
    }

    #[test]
    fn a_label_is_the_bare_name_whatever_the_entry_is() {
        assert_eq!(
            entry_label(&Entry::directory("thing"), crate::HiddenEndings::NONE),
            "thing"
        );
        assert_eq!(
            entry_label(&Entry::file("thing"), crate::HiddenEndings::NONE),
            "thing"
        );
        assert_eq!(
            entry_label(
                &Entry::new(
                    "Thing.app",
                    crate::entry::EntryKind::Bundle,
                    0,
                    tairix_abi::time::Time64::UNIX_EPOCH,
                ),
                crate::HiddenEndings::NONE
            ),
            "Thing.app"
        );
    }

    /// A character that would draw nothing is shown in a name, so a name that
    /// differs from another only by one never looks like it.
    #[test]
    fn a_label_shows_what_would_hide_in_its_name() {
        assert_eq!(
            entry_label(
                &Entry::file("report\u{200b}.pdf"),
                crate::HiddenEndings::NONE
            ),
            "report\u{fffd}.pdf"
        );
        assert_ne!(
            entry_label(&Entry::file("ab"), crate::HiddenEndings::NONE),
            entry_label(&Entry::file("a\u{202e}b"), crate::HiddenEndings::NONE)
        );
    }

    #[test]
    fn a_list_row_tells_a_directory_from_a_file_by_its_icon_alone() {
        // The labels are now identical, so any difference on screen is the
        // row's leading icon — the cue that replaced the name suffix.
        let folder = one_entry_list(Entry::directory("thing"));
        let file = one_entry_list(Entry::file("thing"));
        assert_ne!(folder.pixels(), file.pixels());
    }
}

/// The asynchronous-source half of the navigation model: a listing that is not
/// ready yet, and the `resume` that commits it.
mod deferred {
    use super::*;

    use alloc::rc::Rc;
    use core::cell::RefCell;

    /// A source that answers `Pending` for every directory until the test says
    /// the answer has landed — the shape a session's worker-thread source has,
    /// with the wake replaced by a test's own `deliver`.
    #[derive(Clone)]
    struct Deferred {
        tree: BTreeMap<String, Vec<Entry>>,
        /// Directories whose answer has been delivered.
        ready: Rc<RefCell<BTreeSet<String>>>,
        /// Directories the source has been asked for, in order, so a test can
        /// see that asking twice for the same one starts no second read.
        asked: Rc<RefCell<Vec<String>>>,
        /// Directories that answer with a refusal once delivered.
        refused: Rc<RefCell<BTreeSet<String>>>,
        /// Directories the source was asked to read afresh, in order.
        refreshed: Rc<RefCell<Vec<String>>>,
    }

    impl Deferred {
        fn new(tree: BTreeMap<String, Vec<Entry>>) -> Self {
            Self {
                tree,
                ready: Rc::new(RefCell::new(BTreeSet::new())),
                asked: Rc::new(RefCell::new(Vec::new())),
                refused: Rc::new(RefCell::new(BTreeSet::new())),
                refreshed: Rc::new(RefCell::new(Vec::new())),
            }
        }

        fn deliver(&self, path: &str) {
            self.ready.borrow_mut().insert(String::from(path));
        }

        fn refuse(&self, path: &str) {
            self.refused.borrow_mut().insert(String::from(path));
            self.deliver(path);
        }

        fn asked_for(&self, path: &str) -> usize {
            self.asked
                .borrow()
                .iter()
                .filter(|asked| asked.as_str() == path)
                .count()
        }

        fn refreshed_for(&self, path: &str) -> usize {
            self.refreshed
                .borrow()
                .iter()
                .filter(|refreshed| refreshed.as_str() == path)
                .count()
        }
    }

    impl DirectorySource for Deferred {
        fn list(&mut self, components: &[String]) -> Result<Listing, Errno> {
            let path = key(components);
            if !self.ready.borrow().contains(&path) {
                self.asked.borrow_mut().push(path);
                return Ok(Listing::Pending);
            }
            if self.refused.borrow().contains(&path) {
                return Err(Errno::PermissionDenied);
            }
            self.tree
                .get(&path)
                .cloned()
                .map(Listing::Ready)
                .ok_or(Errno::NotFound)
        }

        fn refresh(&mut self, components: &[String]) -> Result<Listing, Errno> {
            self.refreshed.borrow_mut().push(key(components));
            self.list(components)
        }
    }

    fn tree() -> BTreeMap<String, Vec<Entry>> {
        let mut tree = BTreeMap::new();
        tree.insert(
            String::from("/"),
            alloc::vec![Entry::directory("Users"), Entry::file("readme")],
        );
        tree.insert(String::from("/Users"), alloc::vec![Entry::file("who")]);
        tree
    }

    fn browser() -> (Browser<Deferred>, Deferred) {
        let source = Deferred::new(tree());
        let browser = Browser::open_root(source.clone()).expect("open");
        (browser, source)
    }

    #[test]
    fn an_open_whose_listing_is_not_ready_yet_is_empty_and_listing() {
        let (browser, source) = browser();
        assert!(browser.is_listing());
        assert_eq!(
            browser.listing_target(),
            Some(&Location::Folder(Vec::new()))
        );
        assert!(browser.entries().is_empty());
        assert_eq!(source.asked_for("/"), 1);
    }

    #[test]
    fn resume_starts_no_second_read_and_commits_when_the_answer_lands() {
        let (mut browser, source) = browser();
        assert!(!browser.resume().expect("resume"), "nothing arrived yet");
        assert!(browser.entries().is_empty());
        assert_eq!(
            source.asked_for("/"),
            2,
            "each ask is the source's own to deduplicate; the browser asks once per resume"
        );

        source.deliver("/");
        assert!(browser.resume().expect("resume"), "the answer committed");
        assert!(!browser.is_listing());
        assert_eq!(browser.entries().len(), 2);
        assert!(!browser.resume().expect("resume"), "nothing left pending");
    }

    #[test]
    fn a_pending_navigation_moves_nothing_until_it_commits() {
        let (mut browser, source) = browser();
        source.deliver("/");
        browser.resume().expect("resume");

        let before = browser.folder().expect("a folder").to_vec();
        let _ = browser.select(0);
        browser.open_selected().expect("navigate");
        assert!(browser.is_listing());
        assert_eq!(
            browser.folder(),
            Some(before.as_slice()),
            "the location moved before the listing arrived"
        );
        assert!(!browser.can_go_back(), "the history moved early");
        assert_eq!(browser.entries().len(), 2, "the entries were thrown away");

        source.deliver("/Users");
        assert!(browser.resume().expect("resume"));
        assert_eq!(browser.folder(), Some(&[String::from("Users")][..]));
        assert!(browser.can_go_back(), "the departure was not recorded");
        assert_eq!(browser.entries().len(), 1);
    }

    #[test]
    fn a_second_navigation_replaces_the_pending_one() {
        let (mut browser, source) = browser();
        source.deliver("/");
        browser.resume().expect("resume");

        let _ = browser.select(0);
        browser.open_selected().expect("navigate");
        assert_eq!(
            browser.listing_target(),
            Some(&Location::Folder(vec![String::from("Users")]))
        );
        // Asking to re-read where it still is, while `/Users` is in flight: the
        // last gesture wins and the earlier target is forgotten.
        source.ready.borrow_mut().clear();
        browser.refresh().expect("refresh");
        assert_eq!(
            browser.listing_target(),
            Some(&Location::Folder(Vec::new()))
        );
        source.deliver("/Users");
        assert!(
            !browser.resume().expect("resume"),
            "the abandoned target must not commit"
        );
    }

    #[test]
    fn a_refused_pending_listing_leaves_the_browser_where_it_was() {
        let (mut browser, source) = browser();
        source.deliver("/");
        browser.resume().expect("resume");

        let _ = browser.select(0);
        browser.open_selected().expect("navigate");
        source.refuse("/Users");
        assert!(matches!(
            browser.resume(),
            Err(BrowseError::Source(Errno::PermissionDenied))
        ));
        assert!(!browser.is_listing(), "a refusal leaves nothing pending");
        assert_eq!(browser.folder(), Some(&[][..]), "the location moved");
        assert!(!browser.can_go_back(), "the history moved");
        assert_eq!(browser.entries().len(), 2, "the entries were lost");
    }

    #[test]
    fn back_and_forward_commit_their_own_history_move() {
        let (mut browser, source) = browser();
        source.deliver("/");
        source.deliver("/Users");
        browser.resume().expect("resume");
        let _ = browser.select(0);
        browser.open_selected().expect("navigate");
        browser.resume().expect("resume");
        assert_eq!(browser.folder(), Some(&[String::from("Users")][..]));

        // Back and forward are pending too, and each commits exactly the move
        // its own step owes.
        source.ready.borrow_mut().clear();
        assert!(browser.go_back().expect("back"));
        assert_eq!(
            browser.folder(),
            Some(&[String::from("Users")][..]),
            "back moved early"
        );
        source.deliver("/");
        assert!(browser.resume().expect("resume"));
        assert_eq!(browser.folder(), Some(&[][..]));
        assert!(browser.can_go_forward());

        source.ready.borrow_mut().clear();
        assert!(browser.go_forward().expect("forward"));
        source.deliver("/Users");
        assert!(browser.resume().expect("resume"));
        assert_eq!(browser.folder(), Some(&[String::from("Users")][..]));
        assert!(browser.can_go_back());
        assert!(!browser.can_go_forward());
    }

    /// A reload is asked because the directory may have changed, so only it
    /// asks the source for a read that begins now; opening, moving and
    /// resuming collect what is on its way.
    #[test]
    fn only_a_reload_asks_the_source_afresh() {
        let (mut browser, source) = browser();
        source.deliver("/");
        source.deliver("/Users");
        browser.resume().expect("resume");
        let _ = browser.select(0);
        browser.open_selected().expect("navigate");
        browser.resume().expect("resume");
        assert!(browser.go_back().expect("back"));
        assert_eq!(source.refreshed_for("/"), 0, "a move asked afresh");

        browser.refresh().expect("refresh");
        assert_eq!(source.refreshed_for("/"), 1);
        assert_eq!(source.refreshed_for("/Users"), 0);
    }

    /// Asking for the folder shown while a navigation is on its way elsewhere
    /// gives that navigation up, says the view changed, and re-reads the
    /// folder: the source then stops reading the place given up, so nothing
    /// of it lands, nor is held, and a climb starts afresh.
    #[test]
    fn asking_for_the_folder_shown_gives_up_a_navigation_elsewhere() {
        let (mut browser, source) = browser();
        source.deliver("/");
        browser.resume().expect("resume");
        let _ = browser.select(0);
        browser.open_selected().expect("navigate");
        assert!(
            browser.listing_elsewhere(),
            "the premise: /Users is on its way"
        );
        let counted = browser.navigations();
        source.ready.borrow_mut().clear();

        assert_eq!(browser.navigate_to(Vec::new()), Ok(true), "the cue goes");
        assert!(!browser.listing_elsewhere());
        assert_eq!(
            browser.listing_target(),
            Some(&Location::Folder(Vec::new())),
            "the folder shown is read afresh"
        );
        assert_eq!(source.refreshed_for("/"), 1, "its source asked for it anew");
        assert_eq!(
            browser.navigations(),
            counted + 1,
            "the user stayed: a navigation"
        );
        source.deliver("/Users");
        source.deliver("/");
        assert!(browser.resume().expect("resume"), "the fresh read commits");
        assert_eq!(browser.folder(), Some(&[][..]), "never the place given up");
        assert_eq!(
            browser.navigate_to(Vec::new()),
            Ok(false),
            "with nothing on its way, staying changes nothing"
        );
    }

    /// A place asked for before the user moved on is not where they are
    /// taken: the move they made is the latest thing they asked for.
    #[test]
    fn a_place_asked_for_before_a_move_is_not_followed() {
        let (mut browser, source) = browser();
        source.deliver("/");
        source.deliver("/Users");
        browser.resume().expect("resume");
        let asked_at = browser.navigations();
        let _ = browser.select(0);
        browser.open_selected().expect("navigate");
        browser.resume().expect("resume");
        assert_eq!(
            browser.navigate_as_asked(Vec::new(), asked_at),
            Ok(false),
            "the user went to /Users since"
        );
        assert_eq!(browser.folder(), Some(&[String::from("Users")][..]));
        let asked_at = browser.navigations();
        assert_eq!(browser.navigate_as_asked(Vec::new(), asked_at), Ok(true));
        browser.resume().expect("resume");
        assert_eq!(browser.folder(), Some(&[][..]));
    }

    /// Every move counts as a navigation, and no re-read of the place shown.
    #[test]
    fn a_move_is_a_navigation_and_a_reload_is_none() {
        let (mut browser, source) = browser();
        source.deliver("/");
        source.deliver("/Users");
        browser.resume().expect("resume");
        let at = browser.navigations();
        browser.refresh().expect("refresh");
        browser.resume().expect("resume");
        assert_eq!(browser.navigations(), at);
        let _ = browser.select(0);
        browser.open_selected().expect("navigate");
        assert_eq!(browser.navigations(), at + 1);
        browser.resume().expect("resume");
        assert!(browser.go_back().expect("back"));
        assert_eq!(browser.navigations(), at + 2);
        assert!(browser.navigate_to_network());
        assert_eq!(browser.navigations(), at + 3);
    }

    #[test]
    fn a_refresh_that_is_pending_keeps_showing_what_it_had() {
        let (mut browser, source) = browser();
        source.deliver("/");
        browser.resume().expect("resume");

        source.ready.borrow_mut().clear();
        browser.refresh().expect("refresh");
        assert!(browser.is_listing());
        assert_eq!(browser.entries().len(), 2, "a reload blanked the view");
        source.deliver("/");
        assert!(browser.resume().expect("resume"));
        assert_eq!(browser.entries().len(), 2);
    }
}

/// The listing cue: what the view shows while a read is in flight.
mod listing_cue {
    use super::*;
    use crate::render::LISTING_MESSAGE;

    /// A source that never answers, so every view built over it is listing.
    pub(super) struct NeverReady;

    impl DirectorySource for NeverReady {
        fn list(&mut self, _components: &[String]) -> Result<Listing, Errno> {
            Ok(Listing::Pending)
        }
    }

    fn painted<S: DirectorySource>(browser: &Browser<S>) -> Surface {
        paint(
            browser,
            Scale::ONE,
            &Theme::dark(),
            Rect::new(0, 0, 320, 240),
            &crate::ManagerChrome::none(),
            &mut NoArtwork,
        )
    }

    #[test]
    fn the_cue_is_shown_while_a_first_listing_is_in_flight() {
        let waiting = Browser::open_root(NeverReady).expect("open");
        let ready = Browser::open_root(MockFs::fixture()).expect("open");
        assert!(waiting.is_listing());
        assert_ne!(
            painted(&waiting).pixels(),
            painted(&ready).pixels(),
            "a listing view drew the same pixels as a listed one"
        );
        assert!(!LISTING_MESSAGE.is_empty(), "the cue has text to draw");
    }

    /// A source whose root holds `count` files and whose every other folder is
    /// still being read.
    struct RootThenPending(usize);

    impl DirectorySource for RootThenPending {
        fn list(&mut self, components: &[String]) -> Result<Listing, Errno> {
            if components.is_empty() {
                Ok(Listing::Ready(
                    (0..self.0)
                        .map(|n| Entry::file(alloc::format!("f{n}")))
                        .collect(),
                ))
            } else {
                Ok(Listing::Pending)
            }
        }
    }

    /// The window [`painted`] draws, and the band its chrome shows.
    const WINDOW: Rect = Rect::new(0, 0, 320, 240);
    const BAND: crate::ToolbarBand = crate::ManagerChrome::none().toolbar;

    #[test]
    fn the_bar_stands_beside_the_cue_as_it_does_beside_an_empty_folder() {
        let theme = Theme::dark();
        let bar = crate::render::scrollbar_bounds(Scale::ONE, &theme, WINDOW, BAND)
            .expect("the window has a gutter");
        let gutter = |surface: &Surface| -> Vec<_> {
            let (x, y) = (
                u32::try_from(bar.left()).expect("on screen"),
                u32::try_from(bar.top()).expect("on screen"),
            );
            (y..y + bar.height)
                .flat_map(|row| (x..x + bar.width).map(move |column| (column, row)))
                .map(|(column, row)| surface.get(column, row))
                .collect()
        };
        let waiting = painted(&Browser::open_root(NeverReady).expect("open"));
        let empty = painted(&Browser::open_root(RootThenPending(0)).expect("open"));
        assert_eq!(
            gutter(&waiting),
            gutter(&empty),
            "the cue keeps the resting bar a listed folder shows"
        );
        let ground = waiting.get(2, WINDOW.height - 3);
        assert!(
            gutter(&waiting).iter().any(|pixel| *pixel != ground),
            "a bar is drawn there, not the bare ground"
        );
    }

    #[test]
    fn nothing_undrawn_answers_while_another_folder_is_read() {
        let theme = Theme::dark();
        let mut browser = Browser::open_root(RootThenPending(200)).expect("open");
        browser.set_view_mode(crate::ViewMode::LargeIcons);
        let shown = crate::render::entry_rect(&browser, Scale::ONE, &theme, WINDOW, BAND, 0)
            .expect("the premise: the root's entries show");
        browser
            .navigate_to(alloc::vec![String::from("Elsewhere")])
            .expect("the read starts");
        assert!(browser.is_listing(), "the other folder is still being read");
        assert!(
            crate::render::visible_range(&browser, Scale::ONE, &theme, WINDOW, BAND).is_empty(),
            "the entries the cue stands in for are not on screen"
        );
        assert_eq!(
            crate::render::entry_rect(&browser, Scale::ONE, &theme, WINDOW, BAND, 0),
            None
        );
        assert_eq!(
            crate::render::entry_index_at(
                &browser,
                Scale::ONE,
                &theme,
                WINDOW,
                BAND,
                shown.center()
            ),
            None,
            "a press where an undrawn entry was finds nothing"
        );
        assert!(
            !crate::render::scroll_model(&browser, Scale::ONE, &theme, WINDOW, BAND)
                .range()
                .is_scrollable(),
            "and the bar beside the cue has nothing to scroll"
        );
    }

    #[test]
    fn a_reload_of_what_is_already_shown_keeps_showing_it() {
        // A re-read of the current directory must not blank the view: a
        // periodic re-list would otherwise flicker every time.
        let mut browser = Browser::open_root(MockFs::fixture()).expect("open");
        let settled = painted(&browser).pixels().to_vec();
        let mut deferring = Browser::open_root(MockFs::fixture()).expect("open");
        deferring.refresh().expect("refresh");
        assert!(!deferring.is_listing(), "the mock source answers at once");
        browser.refresh().expect("refresh");
        assert_eq!(painted(&browser).pixels(), settled.as_slice());
    }
}

/// A file-manager window fitted to its listing (`plans/NEW-FILEMANAGER.md`
/// FM16, FM17): the height a listing fills, the ceiling that declares it, the
/// height a window opens at, and the glass it is drawn on.
mod window_fit {
    use super::*;
    use crate::render::{entry_rect, fitted_height, render_into, visible_range};
    use crate::{
        browser_floor, fitted_sizing, manager_opening, win_floor_width, ToolbarBand,
        MANAGER_TOOLBAR_BAND, MANAGER_VIEW_MODE, WIN_HEIGHT, WIN_WIDTH,
    };
    use tairix_controls::testkit::text_ladder;
    use tairix_controls::{ground_fill, ChromeLayer};

    /// A root listing `count` files.
    struct Files(usize);

    impl DirectorySource for Files {
        fn list(&mut self, _components: &[String]) -> Result<Listing, Errno> {
            let entries = (0..self.0)
                .map(|n| Entry::file(alloc::format!("f{n}")))
                .collect();
            Ok(Listing::Ready(entries))
        }
    }

    fn grid(count: usize) -> Browser<Files> {
        let mut browser = Browser::open_root(Files(count)).expect("the root lists");
        browser.set_view_mode(MANAGER_VIEW_MODE);
        browser
    }

    fn fitted(count: usize, width: u32, theme: &Theme) -> u32 {
        fitted_height(
            &grid(count),
            width,
            Scale::ONE,
            theme,
            None,
            MANAGER_TOOLBAR_BAND,
        )
        .expect("a listed folder fits")
    }

    #[test]
    fn a_listing_fills_more_as_it_grows_and_less_as_it_widens() {
        let theme = Theme::dark();
        assert_eq!(
            fitted(0, WIN_WIDTH, &theme),
            0,
            "an empty folder fills nothing"
        );
        assert!(fitted(1, WIN_WIDTH, &theme) > 0);
        assert!(fitted(40, WIN_WIDTH, &theme) > fitted(4, WIN_WIDTH, &theme));
        assert!(
            fitted(40, WIN_WIDTH * 2, &theme) < fitted(40, WIN_WIDTH, &theme),
            "a wider grid folds into fewer lines"
        );
        let waiting = Browser::open_root(listing_cue::NeverReady).expect("open");
        assert_eq!(
            fitted_height(
                &waiting,
                WIN_WIDTH,
                Scale::ONE,
                &theme,
                None,
                MANAGER_TOOLBAR_BAND
            ),
            None,
            "a listing still being read fits nothing yet"
        );
    }

    /// The floor a manager window opens with at `scale` in `theme`.
    fn opening_floor(scale: Scale, theme: &Theme) -> crate::WindowSizing {
        browser_floor(
            win_floor_width(scale, theme),
            MANAGER_VIEW_MODE,
            MANAGER_TOOLBAR_BAND,
            scale,
            theme,
        )
    }

    /// A root listing `count` files, shown in `view`.
    fn viewed(count: usize, view: ViewMode) -> Browser<Files> {
        let mut browser = Browser::open_root(Files(count)).expect("the root lists");
        browser.set_view_mode(view);
        browser
    }

    /// The window can be made exactly one row of its listing tall: the floor is
    /// what a one-row listing fills, and a window at it draws one whole row and
    /// nothing of the next — for both views, either band, at any density.
    #[test]
    fn the_floor_is_one_whole_row_of_the_listing_beneath_the_bands() {
        for theme in [Theme::dark(), text_ladder(30)] {
            for scale in [Scale::ONE, Scale::from_percent(200).expect("scale")] {
                for view in [ViewMode::LargeIcons, ViewMode::List] {
                    for toolbar in [ToolbarBand::Hidden, ToolbarBand::Shown] {
                        let width = scale.scale_length(WIN_WIDTH);
                        let floor = browser_floor(
                            win_floor_width(scale, &theme),
                            view,
                            toolbar,
                            scale,
                            &theme,
                        )
                        .min_height_px();
                        let one_row =
                            fitted_height(&viewed(1, view), width, scale, &theme, None, toolbar);
                        assert_eq!(one_row, Some(floor), "{view:?} {toolbar:?} {scale:?}");

                        let long = viewed(200, view);
                        let window = Rect::new(0, 0, width, floor);
                        let shown = visible_range(&long, scale, &theme, window, toolbar);
                        assert!(!shown.is_empty());
                        let first = entry_rect(&long, scale, &theme, window, toolbar, 0)
                            .expect("the first row shows");
                        for index in shown.clone() {
                            let rect = entry_rect(&long, scale, &theme, window, toolbar, index)
                                .expect("drawn");
                            assert_eq!(
                                (rect.top(), rect.height),
                                (first.top(), first.height),
                                "{view:?} {toolbar:?}: entry {index} is one whole row's"
                            );
                            assert!(rect.bottom() <= window.bottom());
                        }
                        assert!(
                            entry_rect(&long, scale, &theme, window, toolbar, shown.end).is_none(),
                            "{view:?} {toolbar:?}: nothing of the next row shows"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_ceiling_is_the_listing_and_never_below_the_floor() {
        let theme = Theme::dark();
        let floor = opening_floor(Scale::ONE, &theme);
        let short = fitted_sizing(floor, 1);
        assert_eq!(short.min_height_px(), floor.min_height_px());
        assert_eq!(
            short.max_height_px(),
            floor.min_height_px(),
            "a listing shorter than the floor is held to it"
        );
        let tall = fitted_sizing(floor, 5000);
        assert_eq!(tall.max_height_px(), 5000);
        assert_eq!(tall.min_width_px(), floor.min_width_px());
        assert_eq!(tall.max_width_px(), 0, "a listing re-flows into any width");
    }

    #[test]
    fn a_window_opens_as_tall_as_its_listing_up_to_the_browser_height() {
        let theme = Theme::dark();
        let size = (WIN_WIDTH, WIN_HEIGHT);
        let floor = opening_floor(Scale::ONE, &theme).min_height_px();
        let (empty, sizing) = manager_opening(&grid(0), size, Scale::ONE, &theme);
        assert_eq!(
            empty,
            (WIN_WIDTH, floor),
            "an empty folder opens a short window"
        );
        assert_eq!(sizing.max_height_px(), floor);
        let some = fitted(10, WIN_WIDTH, &theme);
        assert!(
            some > floor && some < WIN_HEIGHT,
            "the fixture must sit between the floor and the browser height: {some}"
        );
        let (opened, sizing) = manager_opening(&grid(10), size, Scale::ONE, &theme);
        assert_eq!(opened, (WIN_WIDTH, some));
        assert_eq!(sizing.max_height_px(), some);
        let (full, sizing) = manager_opening(&grid(500), size, Scale::ONE, &theme);
        assert_eq!(full, size, "a long listing opens at the browser height");
        assert!(
            sizing.max_height_px() > WIN_HEIGHT,
            "and may be dragged taller"
        );
        let mut waiting = Browser::open_root(listing_cue::NeverReady).expect("open");
        waiting.set_view_mode(MANAGER_VIEW_MODE);
        assert_eq!(
            manager_opening(&waiting, size, Scale::ONE, &theme),
            (size, opening_floor(Scale::ONE, &theme)),
            "a listing still being read opens at the browser height, unbounded"
        );
    }

    #[test]
    fn the_ground_is_glass_on_a_frosted_theme_and_solid_on_an_opaque_one() {
        for theme in [Theme::dark(), Theme::light()] {
            for drawn in [theme.clone(), theme.clone().frosted()] {
                let mut surface = Surface::new(200, 120).expect("surface");
                render_into(
                    &mut surface,
                    &grid(0),
                    Scale::ONE,
                    &drawn,
                    Rect::new(0, 0, 200, 120),
                    &crate::ManagerChrome::none(),
                    &mut NoArtwork,
                );
                let ground = ground_fill(&drawn, drawn.palette().surface, ChromeLayer::Ground);
                // Below the toolbar band, in the empty listing.
                assert_eq!(
                    surface.get(10, 110),
                    Some(Color::from(ground).premultiply()),
                    "{} on {:?}",
                    drawn.name(),
                    drawn.ground()
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Symbolic links: two facts about one entry (`plans/SYMLINKS.md` S4)
// ---------------------------------------------------------------------------

/// The four link shapes side by side: to a folder, to a file, to a bundle,
/// and one that names nothing.
fn link_tree() -> (BTreeMap<String, Vec<u8>>, FixtureLinks) {
    let mut dirs = BTreeMap::new();
    dirs.insert(
        "/".to_string(),
        encoded_stream(&[
            (b"Docs", FileKind::Symlink),
            (b"notes", FileKind::Symlink),
            (b"Editor", FileKind::Symlink),
            (b"gone", FileKind::Symlink),
            (b"plain.txt", FileKind::Regular),
        ]),
    );
    let links = FixtureLinks::default()
        .with("/Docs", "/Storage/docs", Some(FileKind::Directory))
        .with("/notes", "/Users/me/notes.txt", Some(FileKind::Regular))
        .with(
            "/Editor",
            "/System/Applications/Editor.app",
            Some(FileKind::Directory),
        )
        .with("/gone", "../removed", None);
    (dirs, links)
}

fn link_entries() -> Vec<Entry> {
    let (dirs, mut links) = link_tree();
    let stream = dirs.get("/").expect("root stream").clone();
    entries_from_dir_stream("/", &stream, &mut links).expect("valid stream")
}

#[test]
fn a_link_is_classified_by_its_target_and_still_shown_as_a_link() {
    let entries = link_entries();
    let kinds: Vec<EntryKind> = entries.iter().map(Entry::kind).collect();
    assert_eq!(
        kinds,
        vec![
            EntryKind::Link(LinkTarget::Directory),
            EntryKind::Link(LinkTarget::File),
            // The *target's* leaf name decides bundle-ness: a shortcut is
            // named for the application, not for `<Name>.app`.
            EntryKind::Link(LinkTarget::Bundle),
            EntryKind::Link(LinkTarget::Dangling),
            EntryKind::File,
        ]
    );
    // Every link is still a link — the fact the user must see.
    for entry in entries.iter().take(4) {
        assert!(entry.is_link(), "{} reads as a link", entry.name());
    }
    assert!(!entries[4].is_link());
}

#[test]
fn a_link_carries_the_target_it_stores_verbatim() {
    let entries = link_entries();
    assert_eq!(entries[0].target(), Some("/Storage/docs"));
    // A dangling link still shows the spelling that explains why.
    assert_eq!(entries[3].target(), Some("../removed"));
    // A plain file has no target at all.
    assert_eq!(entries[4].target(), None);
}

#[test]
fn a_link_is_never_directory_backed_however_it_resolves() {
    // The structural reading a management verb takes: removing a link must
    // unlink the *link*, never recurse into the tree it points at.
    let entries = link_entries();
    for entry in &entries {
        assert!(
            !entry.is_directory_backed(),
            "{} is a leaf on disk",
            entry.name()
        );
    }
    // A link to a directory is nevertheless one the browser descends.
    assert!(entries[0].is_directory());
    assert!(!entries[1].is_directory());
}

#[test]
fn a_link_to_a_bundle_reads_as_a_bundle_and_a_dangling_one_does_not() {
    let entries = link_entries();
    assert!(entries[2].is_bundle());
    assert!(!entries[3].is_bundle());
    // Resolution is the content reading; a dangling link resolves to nothing
    // rather than to a guessed kind.
    assert_eq!(entries[2].kind().resolved(), Some(EntryKind::Bundle));
    assert_eq!(entries[3].kind().resolved(), None);
}

#[test]
fn a_link_a_reader_cannot_describe_is_dangling_not_a_file() {
    // The fail-closed answer: with nothing describing the link, it is not
    // silently downgraded to a plain file.
    let (dirs, _) = link_tree();
    let stream = dirs.get("/").expect("root stream").clone();
    let entries = entries_from_dir_stream("/", &stream, &mut ListingOnly).expect("valid stream");
    for entry in entries.iter().take(4) {
        assert_eq!(entry.kind(), EntryKind::Link(LinkTarget::Dangling));
        assert_eq!(entry.target(), None);
    }
}

#[test]
fn the_classifier_refuses_to_trust_a_target_that_is_itself_a_link() {
    // Resolution follows every hop, so a backing reporting a link as a
    // resolved target is not trusted to name anything.
    let link = LinkInfo {
        target: "next".to_string(),
        kind: Some(FileKind::Symlink),
    };
    let kind = EntryKind::for_listing(FileKind::Symlink, "chain", Some(&link));
    assert_eq!(kind, EntryKind::Link(LinkTarget::Dangling));
}

#[test]
fn a_link_sorts_and_classifies_as_what_it_names() {
    use crate::media::{media_for_entry, MediaType};
    use crate::sort::{sort_entries, SortDirection, SortKey, SortMode};
    let mut entries = link_entries();
    sort_entries(
        &mut entries,
        SortMode {
            key: SortKey::Kind,
            direction: SortDirection::Ascending,
            ..SortMode::default_order()
        }
        .into(),
    );
    // Directories first, then bundles, then the leaves: a shortcut sorts
    // with what it names.
    let names: Vec<&str> = entries.iter().map(Entry::name).collect();
    assert_eq!(names[0], "Docs");
    assert_eq!(names[1], "Editor");
    // And its content type is its target's.
    let entries = link_entries();
    assert_eq!(media_for_entry(&entries[0], &[]), MediaType::InodeDirectory);
    assert_eq!(media_for_entry(&entries[2], &[]), MediaType::TairixApp);
}

#[test]
fn activating_a_link_acts_on_what_it_names() {
    let (dirs, links) = link_tree();
    let mut dirs = dirs;
    // The kernel resolves the link when a listing names it, so the path
    // spelled *through* the link is what a descent reads.
    dirs.insert("/Docs".to_string(), encoded_stream(&[]));
    let mut browser = Browser::open_root(tree_source_with_links(dirs, links)).expect("open");

    // A link to a directory descends *through* the link, so the browser's
    // location reads as the user navigated.
    select_named(&mut browser, "Docs");
    assert_eq!(
        browser.activate_selected(BundleIntent::Launch),
        Ok(Activation::Descended)
    );
    assert_eq!(browser.folder(), Some(["Docs".to_string()].as_slice()));
    browser.go_up().expect("climb back");

    // A link to a file is opened through the link: the kernel follows the
    // final link on open, so the link's own path names the right bytes.
    select_named(&mut browser, "notes");
    assert_eq!(
        browser.activate_selected(BundleIntent::Launch),
        Ok(Activation::OpenFile {
            path: "/notes".to_string(),
            recorded: None,
        })
    );

    // A link to a bundle launches the **resolved** target, because the spawn
    // gate parses an entry point as `…/<Name>.app/Run` and a link named after
    // the program is not that shape.
    select_named(&mut browser, "Editor");
    assert_eq!(
        browser.activate_selected(BundleIntent::Launch),
        Ok(Activation::LaunchBundle {
            path: "/System/Applications/Editor.app".to_string()
        })
    );

    // A link that names nothing has nothing to activate.
    select_named(&mut browser, "gone");
    assert_eq!(
        browser.activate_selected(BundleIntent::Launch),
        Err(crate::error::BrowseError::Source(Errno::NotFound))
    );
}

/// A shortcut to a volume asks for the volume, which no walk reaches; one to
/// a folder or a file under another root is reached at that root, never
/// through the link.
#[test]
fn activating_a_shortcut_rooted_elsewhere_reaches_its_target() {
    let mut dirs = BTreeMap::new();
    dirs.insert(
        "/".to_string(),
        encoded_stream(&[
            (b"USB", FileKind::Symlink),
            (b"Apps", FileKind::Symlink),
            (b"Notes", FileKind::Symlink),
        ]),
    );
    dirs.insert("/System/Applications".to_string(), encoded_stream(&[]));
    let stick = crate::mount::volume_root([7; 16]);
    let links = FixtureLinks::default()
        .with("/USB", &stick, None)
        .with("/Apps", "System:/Applications", Some(FileKind::Directory))
        .with("/Notes", "Users:/me/notes.txt", Some(FileKind::Regular));
    let mut browser = Browser::open_root(tree_source_with_links(dirs, links)).expect("open");

    select_named(&mut browser, "USB");
    assert_eq!(
        browser.activate_selected(BundleIntent::Launch),
        Ok(Activation::OpenVolume {
            name: "USB".to_string(),
            target: stick,
        })
    );
    select_named(&mut browser, "Notes");
    assert_eq!(
        browser.activate_selected(BundleIntent::Launch),
        Ok(Activation::OpenFile {
            path: "/Users/me/notes.txt".to_string(),
            recorded: None,
        })
    );
    select_named(&mut browser, "Apps");
    assert_eq!(
        browser.activate_selected(BundleIntent::Launch),
        Ok(Activation::Descended)
    );
    assert_eq!(
        browser.folder(),
        Some(["System".to_string(), "Applications".to_string()].as_slice()),
        "the folder the link names, never one through it"
    );
}

/// Select the entry called `name` in the browser's *sorted* listing, so a
/// test names what it means rather than a position the sort decides.
fn select_named<S: DirectorySource>(browser: &mut Browser<S>, name: &str) {
    let index = browser
        .entries()
        .iter()
        .position(|entry| entry.name() == name)
        .unwrap_or_else(|| panic!("the listing holds {name}"));
    browser.select(index).expect("select");
}

#[test]
fn a_relative_link_target_resolves_against_the_links_own_directory() {
    // Concatenation, never a lexical collapse: a `..` is left for the kernel
    // to resolve physically against the nodes the walk really passes through.
    assert_eq!(
        crate::entry::resolve_target("/Users/me", "notes.txt"),
        "/Users/me/notes.txt"
    );
    assert_eq!(
        crate::entry::resolve_target("/Users/me", "../shared/x"),
        "/Users/me/../shared/x"
    );
    // An absolute target names itself.
    assert_eq!(
        crate::entry::resolve_target("/Users/me", "/System/Applications/Editor.app"),
        "/System/Applications/Editor.app"
    );
    // A root parent is not doubled.
    assert_eq!(crate::entry::resolve_target("/", "x"), "/x");
}

#[test]
fn open_with_is_offered_for_a_link_to_a_file_only() {
    use crate::chrome::{ContextCommand, ContextMenuModel};
    let (dirs, links) = link_tree();
    let mut browser = Browser::open_root(tree_source_with_links(dirs, links)).expect("open");
    for (name, offered) in [
        ("Docs", false),
        ("notes", true),
        ("Editor", false),
        ("gone", false),
        ("plain.txt", true),
    ] {
        select_named(&mut browser, name);
        let menu = ContextMenuModel::for_browser(&browser, false);
        assert_eq!(menu.is_enabled(ContextCommand::OpenWith), offered, "{name}");
    }
}

/// The chooser's action band is made of control plates, not text rows — the
/// defect that left every button in it an empty plate, because a plate laid
/// out on a text row pitch is shorter than the vertical budget its content
/// used to be charged.
#[test]
fn the_open_with_actions_are_control_plates_that_carry_their_labels() {
    use crate::open_with::{AppAssociation, OpenWithChooser};
    use crate::render::{
        draw_open_with_chooser, open_with_action_at, open_with_chooser_extent, OpenWithAction,
    };
    use tairix_icon::NoArtwork;
    use tairix_raster::{Color, Pixel};

    let theme = Theme::dark();
    let screen = Rect::new(0, 0, 800, 600);
    let apps = [AppAssociation::new(
        "Editor",
        "/System/Applications/Editor.app",
        alloc::vec![],
    )];
    let refs: alloc::vec::Vec<&AppAssociation> = apps.iter().collect();
    let chooser =
        OpenWithChooser::new(&refs, "/Users/u/notes.txt", "notes.txt").expect("one candidate");
    let (w, h) = open_with_chooser_extent(&chooser, Scale::ONE, &theme, screen);
    let vp = Rect::new(0, 0, w, h);

    // Both actions are reachable, and each spans at least a control plate's
    // height — sweeping for them rather than assuming where the band sits.
    let mut spans: alloc::collections::BTreeMap<&str, (i32, i32)> =
        alloc::collections::BTreeMap::new();
    for y in 0..i32::try_from(h).unwrap() {
        for x in 0..i32::try_from(w).unwrap() {
            let Some(action) =
                open_with_action_at(&chooser, vp, Scale::ONE, &theme, Point::new(x, y))
            else {
                continue;
            };
            let key = match action {
                OpenWithAction::Open => "Open",
                OpenWithAction::Cancel => "Cancel",
            };
            let span = spans.entry(key).or_insert((y, y));
            span.0 = span.0.min(y);
            span.1 = span.1.max(y);
        }
    }
    assert_eq!(spans.len(), 2, "both actions must be pressable");
    let plate = Scale::ONE.scale_length(theme.metrics().control_height);
    for (label, span) in &spans {
        assert_eq!(
            u32::try_from(span.1 - span.0 + 1).unwrap(),
            plate,
            "the {label} button is not a control plate"
        );
    }

    // And the labels actually ink: an empty plate is the reported defect.
    let mut surface = Surface::new(w, h).expect("surface");
    draw_open_with_chooser(
        &mut surface,
        &chooser,
        Scale::ONE,
        &theme,
        vp,
        &mut NoArtwork,
    );
    let band = spans.values().fold((i32::MAX, 0), |acc, span| {
        (acc.0.min(span.0), acc.1.max(span.1))
    });
    let label: Pixel = Color::from(theme.palette().on_surface).premultiply();
    let accent: Pixel = Color::from(theme.palette().on_accent).premultiply();
    let inked = (u32::try_from(band.0).unwrap()..=u32::try_from(band.1).unwrap())
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .filter(|(x, y)| matches!(surface.get(*x, *y), Some(p) if p == label || p == accent))
        .count();
    assert!(inked > 0, "the action band drew no label text at all");
}

/// The chooser marks which application a plain *Open* would have used, because
/// the chooser is reached to override exactly that choice.
#[test]
fn the_open_with_chooser_marks_the_default_candidate() {
    use crate::open_with::{AppAssociation, OpenWithChooser};
    use crate::render::{draw_open_with_chooser, open_with_chooser_extent};
    use tairix_icon::NoArtwork;

    let theme = Theme::dark();
    let screen = Rect::new(0, 0, 800, 600);
    let apps: alloc::vec::Vec<AppAssociation> = (0..3)
        .map(|n| {
            AppAssociation::new(
                alloc::format!("App{n}"),
                "/System/Applications/A.app",
                alloc::vec![],
            )
        })
        .collect();
    let refs: alloc::vec::Vec<&AppAssociation> = apps.iter().collect();
    let many = OpenWithChooser::new(&refs, "/f", "f").expect("three candidates");
    let one = OpenWithChooser::new(&refs[..1], "/f", "f").expect("one candidate");

    let paint = |chooser: &OpenWithChooser| {
        let (w, h) = open_with_chooser_extent(chooser, Scale::ONE, &theme, screen);
        let mut surface = Surface::new(w, h).expect("surface");
        draw_open_with_chooser(
            &mut surface,
            chooser,
            Scale::ONE,
            &theme,
            Rect::new(0, 0, w, h),
            &mut NoArtwork,
        );
        surface.pixels().to_vec()
    };
    // Only the first row carries the mark, so a chooser whose selection has
    // moved off it still says which one was the default.
    let mut moved = OpenWithChooser::new(&refs, "/f", "f").expect("three candidates");
    assert!(moved.select(2));
    assert_ne!(
        paint(&many),
        paint(&moved),
        "the selection is drawn, and it is not the default mark"
    );
    assert!(!paint(&one).is_empty());
}

// --- The Drive section ----------------------------------------------------

use crate::drive::{Drive, DriveChange, DrivePanels, DriveSample};
use crate::render::properties_drive_damage;
use tairix_abi::blkio::{BlkDeviceName, BlkIoCounters};
use tairix_abi::driver::filesystem::{MountFlags, VolumeStats};
use tairix_abi::sysinfo::{MountAvailability, MountRecord, MountVolumeState, VolumeIoStatsRecord};
use tairix_geometry::Region;

/// A drive read twice a second apart, `free` of its 1000 blocks unallocated
/// at the second reading, its device busy reading.
fn read_drive(free: u64) -> Drive {
    let record = |free: u64| {
        MountRecord::new(
            b"nvme0p2",
            b"/Storage/Backup",
            b"arxfs",
            MountFlags::default(),
            MountVolumeState {
                usage: VolumeStats {
                    block_size: 4096,
                    in_reserve: false,
                    total_blocks: 1000,
                    free_blocks: free,
                    avail_blocks: free,
                    files: 0,
                    files_free: 0,
                },
                availability: MountAvailability::Available,
                medium: Some(NVME),
            },
            [0x5f; 16],
        )
        .expect("a valid record")
    };
    let service = |read: u64| {
        VolumeIoStatsRecord::new(
            [0x5f; 16],
            9,
            BlkIoCounters {
                read_bytes: read,
                ..BlkIoCounters::default()
            },
            BlkDeviceName::new("Samsung-970"),
        )
    };
    let mut drive = Drive::new();
    drive.adopt(&DriveSample {
        mount: Some(record(400)),
        service: Some(service(0)),
        at_ns: 0,
    });
    drive.adopt(&DriveSample {
        mount: Some(record(free)),
        service: Some(service(8 << 20)),
        at_ns: NANOS_PER_SEC_U64,
    });
    drive
}

/// What a drive's window draws at `view`.
fn drive_frame(drive: &Drive, view: PropertiesView, window: Rect) -> Surface {
    let theme = Theme::dark();
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let editor = TextField::new();
    let props = props_with(some_attributes(1));
    let controls = PropertiesControls {
        drive: Some(drive),
        ..resting(&bar, &editor, &perms_panel)
    };
    let mut surface = Surface::new(window.width, window.height).expect("surface");
    draw_properties_window(
        &mut surface,
        PropertiesFrame::Ready(&props),
        view,
        &controls,
        Scale::ONE,
        &theme,
        window,
        &mut NoArtwork,
    );
    surface
}

fn drive_view() -> PropertiesView {
    PropertiesView {
        strip: PropertiesStrip::Drive,
        tab: PropertiesStrip::Drive.first(),
        ..PropertiesView::default()
    }
}

#[test]
fn a_drives_window_opens_tall_enough_to_show_its_whole_drive_section() {
    let theme = Theme::dark();
    let (node_w, node_h) = properties_window_extent(PropertiesStrip::Node, Scale::ONE, &theme);
    let (w, h) = properties_window_extent(PropertiesStrip::Drive, Scale::ONE, &theme);
    assert_eq!(w, node_w);
    assert!(h >= node_h);

    let drive = read_drive(300);
    let window = Rect::new(0, 0, w, h);
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let editor = TextField::new();
    let controls = PropertiesControls {
        drive: Some(&drive),
        ..resting(&bar, &editor, &perms_panel)
    };
    let mut column = ScrollColumn::new();
    let mut damage = Region::new();
    assert!(
        !properties_scroll_wheel(
            &mut column,
            &props_with(some_attributes(1)),
            drive_view(),
            controls.sections(),
            (window, Scale::ONE, &theme),
            (0, -3),
            &mut damage,
        ),
        "a section that fits its body has nothing to scroll"
    );
}

#[test]
fn a_drives_section_draws_its_ring_its_trace_and_its_facts() {
    let theme = Theme::dark();
    let (w, h) = properties_window_extent(PropertiesStrip::Drive, Scale::ONE, &theme);
    let window = Rect::new(0, 0, w, h);
    let drive = read_drive(300);
    let surface = drive_frame(&drive, drive_view(), window);
    // A ring's first part wears its resource's own signal colour.
    let used = Color::from(theme.palette().signal(tairix_theme::SignalRole::Disk)).premultiply();
    assert!(
        surface.pixels().contains(&used),
        "the used part of the ring is drawn in its own tint"
    );
    let general = drive_frame(
        &drive,
        PropertiesView {
            tab: PropertiesTab::General,
            ..drive_view()
        },
        window,
    );
    assert!(
        !general.pixels().contains(&used),
        "the ring is the Drive section's"
    );

    // Until a reading lands the section says it is reading, and draws no ring.
    let unread = drive_frame(&Drive::new(), drive_view(), window);
    assert!(!unread.pixels().contains(&used));
}

#[test]
fn a_readings_damage_is_the_panel_it_moved_and_only_on_the_drive_section() {
    let theme = Theme::dark();
    let (w, h) = properties_window_extent(PropertiesStrip::Drive, Scale::ONE, &theme);
    let window = Rect::new(0, 0, w, h);
    let drive = read_drive(300);
    let perms_panel = PermsPanel::default();
    let sections = SectionsShown {
        drive: Some(&drive),
        ..shown(&perms_panel, true)
    };
    let frame = (window, Scale::ONE, &theme);

    let mut activity = Region::new();
    let moved = DriveChange::Panels(DrivePanels {
        activity: true,
        ..DrivePanels::default()
    });
    assert!(properties_drive_damage(
        drive_view(),
        sections,
        frame,
        moved,
        &mut activity
    ));
    let mut capacity = Region::new();
    let filled = DriveChange::Panels(DrivePanels {
        capacity: true,
        ..DrivePanels::default()
    });
    assert!(properties_drive_damage(
        drive_view(),
        sections,
        frame,
        filled,
        &mut capacity
    ));
    let (a, c) = (bounds(&activity), bounds(&capacity));
    assert!(
        a.top() > c.bottom() - 1,
        "the trace sits below the ring, apart from it"
    );
    assert!(
        a.height < h / 2 && c.height < h / 2,
        "a panel's change repaints that panel, not the window"
    );

    let mut whole = Region::new();
    let restated = DriveChange::Layout;
    assert!(properties_drive_damage(
        drive_view(),
        sections,
        frame,
        restated,
        &mut whole
    ));
    assert!(
        bounds(&whole).height > a.height + c.height,
        "facts lay the body out again"
    );

    let mut none = Region::new();
    let elsewhere = PropertiesView {
        tab: PropertiesTab::General,
        ..drive_view()
    };
    assert!(!properties_drive_damage(
        elsewhere, sections, frame, restated, &mut none
    ));
    assert!(!properties_drive_damage(
        drive_view(),
        sections,
        frame,
        DriveChange::default(),
        &mut none
    ));
    assert!(none.is_empty());
}

/// The least rectangle holding all of `region`.
fn bounds(region: &Region) -> Rect {
    let rects = region.rects();
    let left = rects.iter().map(Rect::left).min().unwrap_or(0);
    let top = rects.iter().map(Rect::top).min().unwrap_or(0);
    let right = rects.iter().map(Rect::right).max().unwrap_or(0);
    let bottom = rects.iter().map(Rect::bottom).max().unwrap_or(0);
    Rect::new(
        left,
        top,
        u32::try_from(right - left).unwrap_or(0),
        u32::try_from(bottom - top).unwrap_or(0),
    )
}

#[test]
fn a_drive_whose_root_cannot_be_read_still_shows_its_drive_section() {
    // The mount table describes a drive whatever its root's own permissions
    // or health, so a refused node read costs the node's sections, not the
    // drive's.
    let theme = Theme::dark();
    let (w, h) = properties_window_extent(PropertiesStrip::Drive, Scale::ONE, &theme);
    let window = Rect::new(0, 0, w, h);
    let drive = read_drive(300);
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let editor = TextField::new();
    let controls = PropertiesControls {
        drive: Some(&drive),
        ..resting(&bar, &editor, &perms_panel)
    };
    let used = Color::from(theme.palette().signal(tairix_theme::SignalRole::Disk)).premultiply();
    for tab in [PropertiesTab::Drive, PropertiesTab::General] {
        let mut surface = Surface::new(w, h).expect("surface");
        draw_properties_window(
            &mut surface,
            PropertiesFrame::Refused("could not be read: permission denied"),
            PropertiesView {
                tab,
                ..drive_view()
            },
            &controls,
            Scale::ONE,
            &theme,
            window,
            &mut NoArtwork,
        );
        assert_eq!(
            surface.pixels().contains(&used),
            tab == PropertiesTab::Drive,
            "{tab:?}: the ring is drawn on the Drive tab alone"
        );
    }
}

/// A drive read for `viewer` at `/Storage/Backup`, titled "Backup" in a format
/// that takes a title where `takes_title`.
fn titled_drive(viewer: Option<u32>, takes_title: bool) -> Drive {
    let record = MountRecord::new(
        b"nvme0p2",
        b"/Storage/Backup",
        b"arxfs",
        MountFlags::default(),
        MountVolumeState {
            usage: VolumeStats::default(),
            availability: MountAvailability::Available,
            medium: Some(NVME),
        },
        [0x5f; 16],
    )
    .expect("a valid record")
    .with_title(tairix_abi::driver::filesystem::VolumeTitle::new("Backup").expect("a title"))
    .with_titled(takes_title)
    .with_title_writes(takes_title);
    let mut drive = Drive::new().acting_for(viewer);
    let _ = drive.adopt(&DriveSample {
        mount: Some(record),
        service: None,
        at_ns: 0,
    });
    drive
}

/// A drive's *Title* field is pressed only where its viewer may retitle the
/// volume, whatever became of the node's own read, at the rectangle the field
/// is published at.
#[test]
fn a_drives_title_field_is_pressed_only_where_its_viewer_may_retitle() {
    use crate::render::{properties_drive_hit, properties_title_rect};
    let theme = Theme::dark();
    let (w, h) = properties_window_extent(PropertiesStrip::Drive, Scale::ONE, &theme);
    let window = Rect::new(0, 0, w, h);
    let bar = ScrollColumn::new();
    let perms_panel = PermsPanel::default();
    let editor = TextField::new();
    let props = props_with(some_attributes(1));
    for (viewer, takes_title, pressable) in [
        (Some(1000), true, true),
        (None, true, false),
        (Some(1000), false, false),
    ] {
        let drive = titled_drive(viewer, takes_title);
        let controls = PropertiesControls {
            drive: Some(&drive),
            ..resting(&bar, &editor, &perms_panel)
        };
        let field = properties_title_rect(drive_view(), Some(&drive), (window, Scale::ONE, &theme))
            .expect("the field shows");
        let at = Point::new(field.left() + 4, field.top() + 4);
        let target = pressable.then_some(PropertiesTarget::Title);
        assert_eq!(
            properties_hit(
                &props,
                drive_view(),
                &controls,
                window,
                Scale::ONE,
                &theme,
                at
            ),
            target,
            "{viewer:?} {takes_title}"
        );
        assert_eq!(
            properties_drive_hit(drive_view(), Some(&drive), window, (Scale::ONE, &theme), at),
            target,
            "whatever became of the node's read"
        );
        assert_eq!(drive.title().text(), "Backup");
    }
    let node = PropertiesView {
        strip: PropertiesStrip::Node,
        ..drive_view()
    };
    assert_eq!(
        properties_drive_hit(node, None, window, (Scale::ONE, &theme), Point::new(4, 4)),
        None,
        "a node's window has no drive to press"
    );
}

// --- Presentation ---------------------------------------------------------

/// A root holding two hidden items among two others, and a folder holding one
/// of each.
fn with_hidden_items() -> MockFs {
    let mut fs = MockFs::fixture();
    fs.dirs.insert(
        "/".to_string(),
        vec![
            Entry::file(".profile"),
            Entry::file("a.txt"),
            Entry::directory(".cache"),
            Entry::directory("b"),
        ],
    );
    fs.dirs.insert(
        "/b".to_string(),
        vec![Entry::file(".secret"), Entry::file("c.txt")],
    );
    fs
}

fn listed_names<S: DirectorySource>(browser: &Browser<S>) -> Vec<&str> {
    browser.entries().iter().map(Entry::name).collect()
}

const LEAVING_HIDDEN_OUT: Presentation = Presentation {
    hidden_items: false,
    ..Presentation::EXACT
};

#[test]
fn leaving_hidden_items_out_takes_them_from_the_listing_and_keeps_the_selection() {
    let mut browser = Browser::open_root(with_hidden_items()).expect("root");
    assert_eq!(listed_names(&browser), [".cache", "b", ".profile", "a.txt"]);
    browser.select(3).expect("select a.txt");

    assert_eq!(browser.set_presentation(LEAVING_HIDDEN_OUT), Ok(true));
    assert_eq!(listed_names(&browser), ["b", "a.txt"]);
    assert_eq!(browser.chosen_name(), Some("a.txt"));
    assert_eq!(browser.presentation(), &LEAVING_HIDDEN_OUT);
}

#[test]
fn listing_hidden_items_again_reads_the_folder_afresh() {
    let mut browser = Browser::open_root(with_hidden_items()).expect("root");
    browser
        .set_presentation(LEAVING_HIDDEN_OUT)
        .expect("presented");
    browser.select(1).expect("select a.txt");

    assert_eq!(browser.set_presentation(Presentation::EXACT), Ok(true));
    assert_eq!(listed_names(&browser), [".cache", "b", ".profile", "a.txt"]);
    assert_eq!(browser.chosen_name(), Some("a.txt"));
}

#[test]
fn every_listing_and_change_adopted_leaves_hidden_items_out() {
    let mut browser = Browser::open_root(with_hidden_items()).expect("root");
    browser
        .set_presentation(LEAVING_HIDDEN_OUT)
        .expect("presented");
    browser.select(0).expect("select b");
    browser.open_selected().expect("into b");
    assert_eq!(listed_names(&browser), ["c.txt"]);

    let changes = vec![
        EntryChange::Upsert(Entry::file(".swap")),
        EntryChange::Upsert(Entry::file("d.txt")),
    ];
    browser.apply_changes(changes).expect("merged");
    assert_eq!(listed_names(&browser), ["c.txt", "d.txt"]);
}

#[test]
fn a_presentation_listing_the_same_names_leaves_the_listing_alone() {
    let mut browser = Browser::open_root(with_hidden_items()).expect("root");
    browser.select(3).expect("select a.txt");
    let shown = Presentation {
        endings: HiddenEndings {
            applications: true,
            known_types: true,
        },
        pictures: Pictures {
            thumbnails: false,
            folder_contents: false,
        },
        ..Presentation::EXACT
    };
    assert_eq!(browser.set_presentation(shown), Ok(false));
    assert_eq!(listed_names(&browser), [".cache", "b", ".profile", "a.txt"]);
    assert_eq!(browser.chosen_name(), Some("a.txt"));
}

/// Hiding an ending re-sorts the listing by the names now shown, keeping the
/// selection on its entry.
#[test]
fn hiding_an_ending_re_sorts_the_listing_keeping_the_selection() {
    let mut dirs = BTreeMap::new();
    dirs.insert(
        "/".to_string(),
        encoded_stream(&[
            (b"Ab-2", FileKind::Regular),
            (b"Ab.app", FileKind::Directory),
        ]),
    );
    dirs.insert("/Ab.app".to_string(), encoded_stream(&[]));
    let mut browser = Browser::open_root(tree_source(dirs)).expect("root");
    assert_eq!(listed_names(&browser), ["Ab-2", "Ab.app"]);
    browser.select(0).expect("select Ab-2");
    let hiding = Presentation {
        endings: HiddenEndings {
            applications: true,
            known_types: false,
        },
        ..Presentation::EXACT
    };
    assert_eq!(browser.set_presentation(hiding), Ok(true));
    assert_eq!(listed_names(&browser), ["Ab.app", "Ab-2"]);
    assert_eq!(browser.chosen_name(), Some("Ab-2"));
    assert_eq!(
        browser.set_presentation(hiding),
        Ok(false),
        "nothing moves twice"
    );
}

#[test]
fn a_rail_menu_ejects_only_a_volume_its_viewer_attached_or_one_that_can_be_pulled() {
    use crate::chrome::{context_choice_from_item, place_menu, ContextChoice, ContextCommand};
    use crate::places::{Places, Volume, VolumeFacts};
    use tairix_abi::sysinfo::MountAvailability;
    use tairix_abi::sysinfo::VolumeClass;
    use tairix_abi::window_ipc::AppMenuRowView;

    let volume = |label: &str, owner, class| Volume {
        label: label.to_string(),
        target: alloc::format!("/Storage/{label}"),
        medium: None,
        facts: VolumeFacts {
            filesystem: String::from("iso9660"),
            title: String::new(),
            class,
            free: None,
            availability: MountAvailability::Available,
            owner,
            volume_id: [3; 16],
            identity: [3; 16],
            read_only: false,
            titled: false,
            title_writes: false,
        },
        offered: true,
    };
    let places = Places::new(
        &["Users".to_string(), "ann".to_string()],
        &[
            volume("disc", Some(1000), VolumeClass::Image),
            volume("stick", None, VolumeClass::Local),
            volume("card", None, VolumeClass::Removable),
        ],
    );
    let rows = |label: &str, viewer| {
        let place = places
            .rows()
            .iter()
            .find(|place| place.label() == label)
            .expect("a row");
        let menu = place_menu(place, viewer, "Files").expect("fits");
        menu.rows()
            .filter_map(|(row, _)| match row {
                AppMenuRowView::Item(item) => Some((
                    context_choice_from_item(item.id),
                    item.enabled,
                    String::from(item.reason),
                )),
                _ => None,
            })
            .collect::<alloc::vec::Vec<_>>()
    };
    let open = Some(ContextChoice::Command(ContextCommand::Open));
    let eject = Some(ContextChoice::Command(ContextCommand::Eject));
    assert_eq!(
        rows("disc", Some(1000)),
        [(open, true, String::new()), (eject, true, String::new())]
    );
    assert_eq!(
        rows("disc", Some(1001))[1],
        (
            eject,
            false,
            String::from(crate::chrome::REASON_NOT_EJECTABLE)
        )
    );
    assert_eq!(
        rows("stick", Some(1000))[1],
        (
            eject,
            false,
            String::from(crate::chrome::REASON_NOT_EJECTABLE)
        )
    );
    assert_eq!(
        rows("card", Some(1001)),
        [(open, true, String::new()), (eject, true, String::new())],
        "a removable device's is anyone at the machine's to eject"
    );
    assert_eq!(
        rows("Home", Some(1000))[1],
        (eject, false, String::from("only a volume ejects"))
    );
    // The icon bar's plate asks the very rule the rail's menu does.
    for place in places.rows().iter().filter(|place| place.facts().is_some()) {
        for viewer in [1000, 1001] {
            assert_eq!(
                rows(place.label(), Some(viewer))[1].1,
                place
                    .facts()
                    .is_some_and(|facts| facts.ejectable_by(viewer)),
                "{}",
                place.label()
            );
        }
    }
}

/// A file can be made in every folder but the root view and the catalog of
/// attached volumes; a volume in the catalog stores files.
#[test]
fn files_are_stored_in_every_folder_but_the_root_view_and_the_catalog() {
    let folder = |path: &str| crate::vfs::components_from_absolute_path(path).expect("valid path");
    assert!(!crate::vfs::stores_files(&folder("/")));
    assert!(!crate::vfs::stores_files(&folder("/Storage")));
    assert!(crate::vfs::stores_files(&folder("/Storage/Backup")));
    assert!(crate::vfs::stores_files(&folder("/Users")));
    assert!(crate::vfs::stores_files(&folder("/Users/ann/Home")));
}
