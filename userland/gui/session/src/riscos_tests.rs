use super::*;
use alloc::rc::Rc;
use core::cell::{Cell, RefCell};
use tairix_abi::window_ipc::{RiscOsColours, RiscOsMachine, RiscOsMachineMode, RiscOsProfile};
use tairix_abi::PROC_ID_LEN;
use tairix_fscopy::fixture::{Tree, TreeDir};
use tairix_fscopy::tree::Roots;
use tairix_fscopy::Source;

const HOME: &str = "/Users/ada";

/// The entry binary of the bundle the launches here go to.
const RUN_PATH: &str = "/System/Applications/Bridge.app/Run";

fn claims(filetypes: &[u16], resource: bool) -> BootFound {
    BootFound::Claims(BootClaims {
        filetypes: filetypes.iter().map(|&raw| filetype(raw)).collect(),
        resource,
    })
}

fn filetype(raw: u16) -> tairix_abi::fs::Filetype {
    tairix_abi::fs::Filetype::new(raw).expect("a filetype")
}

/// A change naming every one of `choices`.
const fn whole(choices: RiscOsChoices) -> RiscOsChoicesChange {
    RiscOsChoicesChange {
        profile: Some(choices.profile),
        machine_mode: Some(choices.machine_mode),
        colours: Some(choices.colours),
    }
}

/// The registry with its record read, empty.
fn registry() -> Registry {
    let mut registry = Registry::new();
    assert!(registry.memory.next_load(0));
    registry.memory.loaded(0, Some(KeptApplications::default()));
    registry
}

/// Every edit the record holds written and confirmed, as the private store's
/// worker does between gestures.
fn settle(registry: &mut Registry) {
    while let Some(ask) = registry.memory.next_store() {
        let kept = ask
            .changes
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        assert!(registry.memory.stored(ask.number, Ok(kept)).is_empty());
    }
}

/// The `!Boot`s owed a read, each marked asked, every folder on one lane.
fn owed(registry: &mut Registry) -> Vec<BootRead> {
    registry
        .owed_batches(|_| Lane::Unnamed)
        .into_iter()
        .flat_map(|(_, reads)| reads)
        .collect()
}

/// `path` seen on the user's own storage and its `!Boot` read as `found`.
fn seen(registry: &mut Registry, path: &str, found: BootFound) -> NonZeroU32 {
    let entry = registry.seen(path, true).expect("registered");
    let reads = owed(registry);
    assert!(
        reads.iter().all(|read| read.key == entry.key) && reads.len() <= 1,
        "only its own read is owed: {reads:?}"
    );
    if let Some(read) = reads.first() {
        registry.read(read.key, found);
    }
    settle(registry);
    entry.key
}

fn keys(registry: &Registry, filetype: u16) -> Vec<u32> {
    let mut out = [RegisteredApplication::BLANK; RISCOS_APPLICATIONS_MAX];
    let count = registry.claimants(self::filetype(filetype), &mut out);
    out[..count].iter().map(|app| app.key.get()).collect()
}

#[test]
fn a_kept_application_reads_back_as_it_was_spelled_and_nothing_else_reads() {
    let kept = KeptApplication {
        path: String::from("/Users/ada/Home/Apps/!Edit: two"),
        own: true,
        choices: RiscOsChoices {
            profile: RiscOsProfile::Bits32,
            machine_mode: RiscOsMachineMode::On(RiscOsMachine::Archimedes),
            colours: RiscOsColours::Automatic,
        },
    };
    assert_eq!(KeptApplication::read(&kept.spelled()), Some(kept));
    for refused in [
        "",
        "100",
        "100:relative/!Edit",
        "200:/a",
        "130:/a",
        "104:/a",
        "100;/a",
    ] {
        assert_eq!(KeptApplication::read(refused), None, "{refused:?}");
    }
}

#[test]
fn the_record_keeps_each_application_under_its_path_s_key_and_refuses_a_stray() {
    let path = "/Users/ada/Home/!Draw";
    let kept = KeptApplication {
        path: String::from(path),
        own: true,
        choices: RiscOsChoices::default(),
    };
    let key = RecordKey::of(path).spelled();
    let settings = [
        (key.as_str(), kept.spelled()),
        ("riscos.0000000000000001", kept.spelled()),
        ("pinboard.x", String::from("ignored")),
        ("riscos.0000000000000002", String::from(FORGOTTEN)),
    ];
    let (record, refused) =
        KeptApplications::read(settings.iter().map(|(key, value)| (*key, value.as_str())));
    assert_eq!(record.get(path), Some(&kept));
    assert_eq!(
        refused,
        alloc::vec![String::from("riscos.0000000000000001")]
    );

    let mut record = KeptApplications::default();
    assert_eq!(
        record.make(&RegistryEdit::Register(kept.clone())),
        Ok(alloc::vec![key.clone()])
    );
    assert_eq!(
        record.make(&RegistryEdit::Register(kept.clone())),
        Ok(alloc::vec![])
    );
    assert_eq!(record.kept(&key), Some(kept.spelled()));
    assert!(record.take(&key, None));
    assert_eq!(record.get(path), None);
    assert!(
        !record.take(&key, Some("100:/somewhere/else")),
        "a key not its path's"
    );
    assert!(
        record.take("other.key", Some("anything")),
        "outside the record"
    );

    for n in 0..REGISTRY_MAX {
        let kept = KeptApplication {
            path: alloc::format!("/Users/ada/!A{n}"),
            ..kept.clone()
        };
        assert!(record.make(&RegistryEdit::Register(kept)).is_ok());
    }
    assert_eq!(
        record.make(&RegistryEdit::Register(KeptApplication {
            path: String::from("/Users/ada/!One-more"),
            ..kept
        })),
        Err(RegistryFull)
    );
}

/// A store key reads as one of the record's only in the one spelling the
/// record writes.
#[test]
fn a_record_key_reads_back_only_as_it_is_spelled() {
    let key = RecordKey::of("/Users/ada/!Edit");
    assert_eq!(RecordKey::read(&key.spelled()), Some(key));
    for stray in [
        "riscos.",
        "riscos.1",
        "riscos.000000000000000G",
        "riscos.00000000000000AB",
        "riscos.+00000000000000a",
        "riscosx0000000000000001",
        "riscos.00000000000000001",
    ] {
        assert_eq!(RecordKey::read(stray), None, "{stray}");
    }
}

#[test]
fn an_application_on_the_user_s_own_storage_is_registered_when_seen_and_kept() {
    let mut registry = registry();
    let edit = seen(
        &mut registry,
        "/Users/ada/Home/Apps/!Edit",
        claims(&[0xFFF], false),
    );
    assert_eq!(keys(&registry, 0xFFF), alloc::vec![edit.get()]);
    assert!(
        registry
            .memory
            .live()
            .get("/Users/ada/Home/Apps/!Edit")
            .is_some(),
        "its place is kept for the next start"
    );
    let again = registry
        .seen("/Users/ada/Home/Apps/!Edit", true)
        .expect("seen again");
    assert_eq!(again.key, edit, "seen again is the same application");
    assert!(
        owed(&mut registry).is_empty(),
        "and its !Boot is not read again"
    );
}

#[test]
fn an_application_elsewhere_is_registered_only_once_launched_and_kept_only_with_a_choice() {
    let mut registry = registry();
    let path = "/Storage/Floppy/!Zarch";
    assert_eq!(registry.seen(path, false), Err(Errno::NotFound));
    let launched = registry
        .launched(path, false)
        .expect("registered at launch");
    assert!(registry.memory.live().get(path).is_none(), "not kept");
    assert_eq!(
        registry.seen(path, false).map(|entry| entry.key),
        Ok(launched.key),
        "a file surface showing it now finds it"
    );
    let machine = RiscOsChoices {
        profile: RiscOsProfile::Declared,
        machine_mode: RiscOsMachineMode::On(RiscOsMachine::Archimedes),
        colours: RiscOsColours::Automatic,
    };
    registry
        .choose(launched.key, whole(machine))
        .expect("chosen");
    assert_eq!(registry.choices_of(path), machine);
    assert_eq!(
        registry.memory.live().get(path).map(|kept| kept.own),
        Some(false),
        "a choice is kept wherever it is"
    );
    for (kept_so, why) in [
        (RiscOsMachineMode::Off, "machine mode refused"),
        (
            RiscOsMachineMode::Automatic(Some(RiscOsMachine::Archimedes)),
            "found to need it",
        ),
    ] {
        let choices = RiscOsChoices {
            profile: RiscOsProfile::Declared,
            machine_mode: kept_so,
            colours: RiscOsColours::Automatic,
        };
        registry
            .choose(launched.key, whole(choices))
            .expect("chosen");
        assert_eq!(
            registry.memory.live().get(path).map(|kept| kept.choices),
            Some(choices),
            "{why}: kept, not the default"
        );
    }
    registry
        .choose(launched.key, whole(RiscOsChoices::default()))
        .expect("chosen back");
    assert!(
        registry.memory.live().get(path).is_none(),
        "and forgotten with it"
    );
    assert_eq!(
        registry.choose(NonZeroU32::MAX, whole(machine)),
        Err(Errno::NotFound)
    );
}

#[test]
fn a_change_keeps_each_choice_it_leaves_unnamed() {
    let mut registry = registry();
    let path = "/Storage/Floppy/!Zarch";
    let key = registry.launched(path, false).expect("launched").key;
    let bits32 = RiscOsChoicesChange {
        profile: Some(RiscOsProfile::Bits32),
        machine_mode: None,
        colours: None,
    };
    registry.choose(key, bits32).expect("chosen");
    let machine = |machine_mode| RiscOsChoicesChange {
        profile: None,
        machine_mode: Some(machine_mode),
        colours: None,
    };
    registry
        .choose(
            key,
            machine(RiscOsMachineMode::On(RiscOsMachine::Archimedes)),
        )
        .expect("chosen");
    assert_eq!(
        registry.choices_of(path),
        RiscOsChoices {
            profile: RiscOsProfile::Bits32,
            machine_mode: RiscOsMachineMode::On(RiscOsMachine::Archimedes),
            colours: RiscOsColours::Automatic,
        },
        "machine mode chosen after the profile keeps it"
    );
    registry
        .choose(key, machine(RiscOsMachineMode::Off))
        .expect("chosen");
    assert_eq!(
        registry.choices_of(path),
        RiscOsChoices {
            profile: RiscOsProfile::Bits32,
            machine_mode: RiscOsMachineMode::Off,
            colours: RiscOsColours::Automatic,
        }
    );
}

#[test]
fn claimants_are_the_most_recently_seen_first_and_a_gone_application_is_forgotten() {
    let mut registry = registry();
    let edit = seen(
        &mut registry,
        "/Users/ada/!Edit",
        claims(&[0xFFF, 0xFEB], false),
    );
    let zap = seen(&mut registry, "/Users/ada/!Zap", claims(&[0xFFF], false));
    let draw = seen(&mut registry, "/Users/ada/!Draw", claims(&[0xAFF], false));
    assert_eq!(keys(&registry, 0xFFF), alloc::vec![zap.get(), edit.get()]);
    registry.seen("/Users/ada/!Edit", true).expect("seen again");
    assert_eq!(keys(&registry, 0xFFF), alloc::vec![edit.get(), zap.get()]);
    assert_eq!(keys(&registry, 0xAFF), alloc::vec![draw.get()]);
    assert!(keys(&registry, 0x123).is_empty());

    registry.read(zap, BootFound::Gone);
    assert_eq!(keys(&registry, 0xFFF), alloc::vec![edit.get()]);
    assert!(registry.memory.live().get("/Users/ada/!Zap").is_none());
    assert_eq!(registry.path_of(zap), None);
}

/// An application whose volume is not attached is kept, with the choice made
/// for it, claims nothing meanwhile, and is read again once the volumes move.
#[test]
fn an_application_away_is_kept_and_read_again_once_the_volumes_move() {
    let mut registry = registry();
    let path = "/Storage/Pen/!Zarch";
    let key = registry.launched(path, false).expect("launched").key;
    let chosen = RiscOsChoices {
        profile: RiscOsProfile::Bits26,
        machine_mode: RiscOsMachineMode::Automatic(None),
        colours: RiscOsColours::Automatic,
    };
    registry.choose(key, whole(chosen)).expect("chosen");
    settle(&mut registry);
    assert_eq!(owed(&mut registry).len(), 1);
    registry.read(key, BootFound::Away);
    assert_eq!(registry.path_of(key), Some(path), "held");
    assert_eq!(registry.choices_of(path), chosen, "its choice kept");
    assert!(
        registry.memory.live().get(path).is_some(),
        "and so is its place"
    );
    assert!(
        owed(&mut registry).is_empty(),
        "not read again before the volumes move"
    );
    registry.volumes_moved();
    assert_eq!(owed(&mut registry).len(), 1);
}

/// Application folders in an in-memory tree.
struct AppFolders(Tree);

impl ApplicationFolders for AppFolders {
    type Folder = TreeDir;

    fn enter(&mut self, path: &str) -> Result<TreeDir, Errno> {
        self.0.open_dir(path, false)
    }

    fn holder_present(&mut self, path: &str) -> bool {
        self.0.exists(tairix_path::dir_name(path))
    }

    fn read(
        &mut self,
        folder: &TreeDir,
        name: &str,
        most: usize,
    ) -> Result<Option<Vec<u8>>, Errno> {
        let mut file = tairix_fscopy::tree::Dir::open_file(folder, name, false)?;
        let size = usize::try_from(file.size()?).map_err(|_| Errno::LengthOutOfRange)?;
        if size > most {
            return Ok(None);
        }
        let mut text = alloc::vec![0; size];
        let read = file.read_at(0, &mut text)?;
        text.truncate(read);
        Ok(Some(text))
    }
}

/// A `!Boot` is found as `HostFS` finds one — exactly, else ignoring case and a
/// filetype suffix, the one alike but for case only where none is exact — and
/// an application gone from a folder that is there is gone, while one whose
/// holder is not there is away, its volume unattached.
#[test]
fn a_boot_is_found_as_hostfs_finds_one_and_an_unattached_volume_is_away() {
    let parse = |text: &[u8]| tairix_icon::riscos::boot_claims(text).ok();
    let edit: &[u8] = b"Set Alias$@RunType_FFF x\n";
    let run: &[u8] = b"";
    let mut fs = AppFolders(
        Tree::new()
            .file("/Users/ada/!Edit/!Run", run)
            .file("/Users/ada/!Edit/!boot,feb", edit)
            .file("/Users/ada/!Exact/!Boot", edit)
            .file("/Users/ada/!Plain/!Run", run)
            .file("/Users/ada/!Two/!BOOT", edit)
            .file("/Users/ada/!Two/!boot", edit)
            .file("/Users/ada/!Typed/!Boot,feb", edit)
            .file("/Users/ada/!Typed/!BOOT", run)
            .file("/Users/ada/!Typed/!boot", run),
    );
    let found = |fs: &mut AppFolders, path| read_boot(fs, path, parse);
    assert_eq!(found(&mut fs, "/Users/ada/!Edit"), claims(&[0xFFF], false));
    assert_eq!(found(&mut fs, "/Users/ada/!Exact"), claims(&[0xFFF], false));
    assert_eq!(
        found(&mut fs, "/Users/ada/!Typed"),
        claims(&[0xFFF], false),
        "the one exact but for its suffix, before two alike but for case"
    );
    assert_eq!(
        found(&mut fs, "/Users/ada/!Plain"),
        claims(&[], false),
        "no `!Boot` claims nothing"
    );
    assert_eq!(
        found(&mut fs, "/Users/ada/!Two"),
        BootFound::Unread,
        "two alike name neither"
    );
    assert_eq!(found(&mut fs, "/Users/ada/!Deleted"), BootFound::Gone);
    assert_eq!(found(&mut fs, "/Storage/Pen/!Zarch"), BootFound::Away);
}

#[test]
fn a_full_registry_forgets_the_least_recently_seen_holding_no_choice() {
    let mut held = registry();
    let first = seen(&mut held, "/Users/ada/!A0", claims(&[], false));
    let chosen = RiscOsChoices {
        profile: RiscOsProfile::Bits26,
        machine_mode: RiscOsMachineMode::Automatic(None),
        colours: RiscOsColours::Automatic,
    };
    held.choose(first, whole(chosen)).expect("chosen");
    settle(&mut held);
    let second = seen(&mut held, "/Users/ada/!A1", claims(&[], false));
    let found = RiscOsChoices {
        profile: RiscOsProfile::Declared,
        machine_mode: RiscOsMachineMode::Automatic(Some(RiscOsMachine::Archimedes)),
        colours: RiscOsColours::Automatic,
    };
    held.choose(second, whole(found)).expect("found");
    settle(&mut held);
    for n in 2..REGISTRY_MAX {
        seen(
            &mut held,
            &alloc::format!("/Users/ada/!A{n}"),
            claims(&[], false),
        );
    }
    seen(&mut held, "/Users/ada/!Over", claims(&[], false));
    assert_eq!(
        held.path_of(first),
        Some("/Users/ada/!A0"),
        "held for its choice"
    );
    assert_eq!(
        held.path_of(second),
        None,
        "the oldest with none goes, whatever it was found to need"
    );
    assert!(held.memory.live().get("/Users/ada/!A1").is_none());

    let mut full = registry();
    for n in 0..REGISTRY_MAX {
        let key = seen(
            &mut full,
            &alloc::format!("/Users/ada/!B{n}"),
            claims(&[], false),
        );
        full.choose(key, whole(chosen)).expect("chosen");
        settle(&mut full);
    }
    assert_eq!(
        full.seen("/Users/ada/!Over", true),
        Err(Errno::NoSpace),
        "every one holds a choice"
    );
}

#[test]
fn a_launch_is_handed_the_user_s_own_resources_outside_the_documents_folder() {
    let mut registry = registry();
    let documents = "/Users/ada/Home/Documents/RISC OS";
    seen(&mut registry, "/Users/ada/Home/!Fonts", claims(&[], true));
    seen(
        &mut registry,
        "/Users/ada/Home/Documents/RISC OS/!Boot/Resources/!System",
        claims(&[], true),
    );
    seen(
        &mut registry,
        "/Users/ada/Home/!Edit",
        claims(&[0xFFF], false),
    );
    registry
        .launched("/Storage/Pen/!Fonts", false)
        .expect("launched");
    for read in owed(&mut registry) {
        registry.read(read.key, claims(&[], true));
    }
    seen(&mut registry, "/Users/ada/Home/!Scrap", claims(&[], true));
    let edit = registry.key_of("/Users/ada/Home/!Edit");
    let paths = |boots: Vec<Booted>| {
        boots
            .into_iter()
            .map(|boot| (boot.path, boot.role, boot.writable))
            .collect::<Vec<_>>()
    };
    let resource = |path: &str| (String::from(path), RiscOsRole::Resource, false);
    assert_eq!(
        registry.boots(Some(documents), None, None).map(paths),
        Ok(alloc::vec![
            resource("/Users/ada/Home/!Scrap"),
            resource("/Users/ada/Home/!Fonts"),
        ])
    );
    assert_eq!(
        registry
            .boots(Some(documents), Some("/Users/ada/Home/!Scrap"), edit)
            .map(paths),
        Ok(alloc::vec![
            resource("/Users/ada/Home/!Fonts"),
            (
                String::from("/Users/ada/Home/!Edit"),
                RiscOsRole::Claimant,
                true
            ),
        ]),
        "never the application launched, and the claimant last"
    );
    for n in 0..LAUNCH_RESOURCES_MAX + 2 {
        seen(
            &mut registry,
            &alloc::format!("/Users/ada/!R{n}"),
            claims(&[], true),
        );
    }
    assert_eq!(
        registry.boots(None, None, None).map(|boots| boots.len()),
        Ok(LAUNCH_RESOURCES_MAX)
    );
}

/// A document's claimant that provides resources too is handed once, as the
/// claimant it is, never read-only among the resources besides.
#[test]
fn a_claimant_that_provides_resources_is_handed_only_as_the_claimant() {
    let mut registry = registry();
    let edit = seen(&mut registry, "/Users/ada/!Edit", claims(&[0xFFF], true));
    seen(&mut registry, "/Users/ada/!Fonts", claims(&[], true));
    let boots = registry.boots(None, None, Some(edit)).expect("listed");
    let roles: Vec<(&str, RiscOsRole)> = boots
        .iter()
        .map(|boot| (boot.path.as_str(), boot.role))
        .collect();
    assert_eq!(
        roles,
        [
            ("/Users/ada/!Fonts", RiscOsRole::Resource),
            ("/Users/ada/!Edit", RiscOsRole::Claimant),
        ]
    );
}

#[test]
fn kept_applications_are_held_again_at_a_start_and_their_boots_read() {
    let mut first = registry();
    seen(&mut first, "/Users/ada/!Edit", claims(&[0xFFF], false));
    let record = first.memory.live().clone();

    let mut next = Registry::new();
    assert!(next.memory.next_load(0));
    next.memory.loaded(0, Some(record));
    next.adopt_kept();
    let reads = owed(&mut next);
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].path, "/Users/ada/!Edit");
    assert!(keys(&next, 0xFFF).is_empty(), "claims wait for the read");
    next.read(reads[0].key, claims(&[0xFFF], false));
    assert_eq!(keys(&next, 0xFFF), alloc::vec![reads[0].key.get()]);
    next.unasked(reads[0].key);
    assert_eq!(owed(&mut next).len(), 1, "a read not carried is owed again");
}

/// Applications kept from an earlier start, of which the record keeps no
/// order, are held behind those this session saw.
#[test]
fn applications_kept_from_an_earlier_start_follow_those_seen_in_this_one() {
    let mut first = registry();
    seen(&mut first, "/Users/ada/!Old", claims(&[0xFFF], false));
    let record = first.memory.live().clone();

    let mut next = Registry::new();
    let new = next.seen("/Users/ada/!New", true).expect("seen").key;
    assert!(next.memory.next_load(0));
    next.memory.loaded(0, Some(record));
    next.adopt_kept();
    for read in owed(&mut next) {
        next.read(read.key, claims(&[0xFFF], false));
    }
    let old = next.key_of("/Users/ada/!Old").expect("adopted");
    assert_eq!(keys(&next, 0xFFF), [new.get(), old.get()]);
}

#[test]
fn only_a_folder_strictly_beneath_home_is_the_user_s_own() {
    assert!(own_storage("/Users/ada/Home/!Edit", Some(HOME)));
    assert!(own_storage("/Users/ada/!Edit", Some("/Users/ada/")));
    for elsewhere in [
        "/Users/adam/!Edit",
        "/Users/ada",
        "/Users/ada/",
        "/Storage/!Edit",
    ] {
        assert!(!own_storage(elsewhere, Some(HOME)), "{elsewhere}");
    }
    assert!(
        !own_storage("/Users/ada/!Edit", None),
        "no home, nothing is"
    );
    assert!(!own_storage("/!Edit", Some("")), "an empty home is none");
}

/// A path that spells its way out of the home it starts in is not the user's
/// own, however it begins.
#[test]
fn a_path_walking_out_of_home_is_not_the_user_s_own() {
    for walked in [
        "/Users/ada/Desktop/../../../Storage/Pen/!X",
        "/Users/ada/./!X",
        "/Users/ada//!X",
    ] {
        assert!(!own_storage(walked, Some(HOME)), "{walked}");
    }
}

/// A record holding `kept` alone, as the store reads one back.
fn record_of(kept: &KeptApplication) -> KeptApplications {
    let key = RecordKey::of(&kept.path).spelled();
    let value = kept.spelled();
    let (record, refused) = KeptApplications::read([(key.as_str(), value.as_str())].into_iter());
    assert!(refused.is_empty());
    record
}

#[test]
fn a_sighting_before_the_record_is_read_keeps_the_choices_it_holds() {
    let path = "/Users/ada/Home/Apps/!Edit";
    let chosen = KeptApplication {
        path: String::from(path),
        own: true,
        choices: RiscOsChoices {
            profile: RiscOsProfile::Bits26,
            machine_mode: RiscOsMachineMode::On(RiscOsMachine::Archimedes),
            colours: RiscOsColours::Automatic,
        },
    };
    let mut registry = Registry::new();
    let early = registry.seen(path, true).expect("seen");
    assert_eq!(early.choices, RiscOsChoices::default(), "nothing known yet");
    assert!(registry.memory.next_load(0));
    registry.memory.loaded(0, Some(record_of(&chosen)));
    assert_eq!(
        registry.choices_of(path),
        chosen.choices,
        "the record's own"
    );
    let written = registry.memory.next_store();
    let key = RecordKey::of(path).spelled();
    assert!(
        written
            .as_ref()
            .is_none_or(|ask| ask.changes.iter().all(|(held, _)| *held != key)),
        "nothing to write over it: {written:?}"
    );
}

/// A choice made before the record is read is made to what the record holds
/// once it is, so a choice it leaves alone stands: neither replaced by the
/// defaults it was first made to, nor the application forgotten for them.
#[test]
fn a_choice_made_before_the_record_is_read_keeps_what_the_record_holds() {
    let own = "/Users/ada/Home/Games/!Zarch";
    let away = "/Storage/Pen/!Elite";
    let stored = |path: &str, own| KeptApplication {
        path: String::from(path),
        own,
        choices: RiscOsChoices {
            profile: RiscOsProfile::Bits26,
            machine_mode: RiscOsMachineMode::On(RiscOsMachine::Archimedes),
            colours: RiscOsColours::Automatic,
        },
    };
    let mut registry = Registry::new();
    let zarch = registry.seen(own, true).expect("seen").key;
    let elite = registry.launched(away, false).expect("launched").key;
    let off = RiscOsChoicesChange {
        profile: None,
        machine_mode: Some(RiscOsMachineMode::Off),
        colours: None,
    };
    for key in [zarch, elite] {
        registry.choose(key, off).expect("chosen");
    }
    let kept = [stored(own, true), stored(away, false)];
    let spelled: Vec<(String, String)> = kept
        .iter()
        .map(|kept| (RecordKey::of(&kept.path).spelled(), kept.spelled()))
        .collect();
    let (record, refused) = KeptApplications::read(
        spelled
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str())),
    );
    assert!(refused.is_empty());
    assert!(registry.memory.next_load(0));
    registry.memory.loaded(0, Some(record));
    let held = RiscOsChoices {
        profile: RiscOsProfile::Bits26,
        machine_mode: RiscOsMachineMode::Off,
        colours: RiscOsColours::Automatic,
    };
    let ask = registry.memory.next_store().expect("a write owed");
    for path in [own, away] {
        assert_eq!(registry.choices_of(path), held, "the profile kept: {path}");
        let key = RecordKey::of(path).spelled();
        let written = ask
            .changes
            .iter()
            .find(|(at, _)| *at == key)
            .and_then(|(_, value)| value.as_deref())
            .and_then(KeptApplication::read);
        assert_eq!(
            written.map(|kept| kept.choices),
            Some(held),
            "and written so: {path}"
        );
    }
}

/// A launch before the record is read waits for it — answered busy, nothing
/// registered meanwhile — so it runs with what the user chose rather than the
/// defaults; one the user runs from the desktop meanwhile is refused, to be
/// run again.
#[test]
fn a_launch_before_the_record_is_read_waits_for_what_the_user_chose() {
    let handler = handler();
    let path = "/Users/ada/Home/Games/!Zarch";
    let stored = KeptApplication {
        path: String::from(path),
        own: true,
        choices: RiscOsChoices {
            profile: RiscOsProfile::Bits26,
            machine_mode: RiscOsMachineMode::Automatic(None),
            colours: RiscOsColours::Automatic,
        },
    };
    let launched = || Launched::Application {
        path: String::from(path),
        name: ApplicationName::new("!Zarch").expect("a name"),
        writable: true,
        registers: true,
    };
    let mut registry = Registry::new();
    assert_eq!(
        registry.launch_of(&handler, Some(HOME), launched()),
        Err(Errno::Busy)
    );
    assert_eq!(registry.key_of(path), None, "nothing registered meanwhile");
    let runner = Runner {
        handler: &handler,
        running: None,
        activation: Activation::Withheld,
    };
    let table = Table::default();
    let probed = Ok(ProbedFolder {
        folder: table.open(1),
        writable: true,
        path: Ok(String::from(path)),
    });
    let mut accepted = Vec::new();
    let early = registry.desktop_run(path, probed, (Runs::By(runner), Some(HOME)), &mut accepted);
    assert!(
        matches!(&early, DesktopRun::Refused(refusal) if refusal.detail() == CHOICES_UNREAD),
        "{early:?}"
    );
    assert!(accepted.is_empty() && table.closed() == [1]);

    assert!(registry.memory.next_load(0));
    registry.memory.loaded(0, Some(record_of(&stored)));
    let (_, target) = registry
        .launch_of(&handler, Some(HOME), launched())
        .expect("accepted");
    assert!(
        matches!(target, RunTarget::Application { choices, .. } if choices == stored.choices),
        "{target:?}"
    );
}

/// A launch that may not register its application — one handed over by a
/// caller that is not the file surface — registers nothing and moves nothing:
/// it claims no document and is not seen again, though one the registry
/// already keeps runs with what the user chose for it.
#[test]
fn a_launch_that_may_not_register_leaves_the_registry_as_it_was() {
    let mut registry = registry();
    let edit = seen(
        &mut registry,
        "/Users/ada/Home/!Edit",
        claims(&[0xFFF], false),
    );
    let zap = seen(
        &mut registry,
        "/Users/ada/Home/!Zap",
        claims(&[0xFFF], false),
    );
    let chosen = RiscOsChoices {
        profile: RiscOsProfile::Bits32,
        machine_mode: RiscOsMachineMode::Automatic(None),
        colours: RiscOsColours::Automatic,
    };
    registry.choose(edit, whole(chosen)).expect("chosen");
    settle(&mut registry);
    let handed = |path: &str| Launched::Application {
        path: String::from(path),
        name: ApplicationName::new(tairix_path::leaf_name(path)).expect("a name"),
        writable: true,
        registers: false,
    };
    let planted = "/Users/ada/Home/Documents/Hostile/!Evil";
    let (_, target) = registry
        .launch_of(&handler(), Some(HOME), handed(planted))
        .expect("accepted");
    assert!(
        matches!(target, RunTarget::Application { key: None, .. }),
        "{target:?}"
    );
    assert_eq!(registry.key_of(planted), None, "not registered");
    assert!(registry.memory.live().get(planted).is_none(), "nor kept");
    assert!(owed(&mut registry).is_empty(), "nor read");
    let (_, target) = registry
        .launch_of(&handler(), Some(HOME), handed("/Users/ada/Home/!Edit"))
        .expect("accepted");
    assert!(
        matches!(target, RunTarget::Application { key: Some(key), choices, .. }
            if key == edit && choices == chosen),
        "{target:?}"
    );
    assert_eq!(
        keys(&registry, 0xFFF),
        [zap.get(), edit.get()],
        "nor seen again"
    );
}

/// A read asked before the volumes moved that finds its folder unreachable is
/// asked again, since the volume it waited for may be the one attached; one
/// asked since waits for the next move.
#[test]
fn a_read_under_way_as_the_volumes_move_is_asked_again_where_it_finds_its_folder_away() {
    let mut registry = registry();
    let key = registry
        .launched("/Storage/Pen/!Zarch", false)
        .expect("launched")
        .key;
    assert_eq!(owed(&mut registry).len(), 1, "asked");
    registry.volumes_moved();
    registry.read(key, BootFound::Away);
    assert_eq!(owed(&mut registry).len(), 1, "asked again");
    registry.read(key, BootFound::Away);
    assert!(
        owed(&mut registry).is_empty(),
        "away since the volumes moved"
    );
}

#[test]
fn a_full_registry_before_the_record_is_read_forgets_nothing_the_record_keeps() {
    let mut registry = Registry::new();
    let first = "/Storage/Pen/!A0";
    for index in 0..REGISTRY_MAX {
        let path = alloc::format!("/Storage/Pen/!A{index}");
        registry.launched(&path, false).expect("launched");
    }
    assert!(
        !registry.memory.holds_unconfirmed(),
        "launches elsewhere keep nothing"
    );
    registry
        .launched("/Storage/Pen/!Over", false)
        .expect("one displaced for the session");
    assert_eq!(registry.key_of(first), None, "let go this session");
    let chosen = KeptApplication {
        path: String::from(first),
        own: false,
        choices: RiscOsChoices {
            profile: RiscOsProfile::Bits32,
            machine_mode: RiscOsMachineMode::Automatic(None),
            colours: RiscOsColours::Automatic,
        },
    };
    assert!(registry.memory.next_load(0));
    registry.memory.loaded(0, Some(record_of(&chosen)));
    assert_eq!(
        registry.memory.live().get(first),
        Some(&chosen),
        "the record keeps what it held"
    );
}

#[test]
fn a_folder_whose_key_another_holds_neither_replaces_nor_forgets_it() {
    let held = KeptApplication {
        path: String::from("/Users/ada/Home/Apps/!Held"),
        own: true,
        choices: RiscOsChoices::default(),
    };
    let other = "/Users/ada/Home/Apps/!Other";
    let mut record = KeptApplications::default();
    record.kept.insert(RecordKey::of(other), held.clone());
    let kept = KeptApplication {
        path: String::from(other),
        own: true,
        choices: RiscOsChoices::default(),
    };
    assert_eq!(
        record.make(&RegistryEdit::Choose {
            path: String::from(other),
            own: true,
            change: RiscOsChoicesChange::default(),
        }),
        Err(RegistryFull)
    );
    assert_eq!(
        record.make(&RegistryEdit::Register(kept)),
        Err(RegistryFull)
    );
    assert_eq!(
        record.make(&RegistryEdit::Forget(String::from(other))),
        Ok(Vec::new())
    );
    assert_eq!(record.kept.get(&RecordKey::of(other)), Some(&held));
}

/// An application whose place is longer than the store keeps is held, and
/// what the user chooses for it kept, for this session alone: never put in a
/// write, where it would spoil the write of everything batched with it.
#[test]
fn an_application_too_long_to_keep_is_held_for_the_session_and_spoils_no_write() {
    let mut registry = registry();
    let long = alloc::format!("/Users/ada/{}!Edit", "folder/".repeat(150));
    let key = registry.seen(&long, true).expect("held").key;
    let chosen = RiscOsChoices {
        profile: RiscOsProfile::Bits32,
        machine_mode: RiscOsMachineMode::Automatic(None),
        colours: RiscOsColours::Automatic,
    };
    registry.choose(key, whole(chosen)).expect("chosen");
    assert_eq!(registry.choices_of(&long), chosen, "for this session");
    let draw = registry.seen("/Users/ada/!Draw", true).expect("held").key;
    registry.choose(draw, whole(chosen)).expect("chosen");
    let ask = registry.memory.next_store().expect("a write owed");
    assert_eq!(ask.changes.len(), 1, "the one the store can keep");
    let mut host = tairix_appdata::fake::FakeService::for_word("desktop");
    let stored = crate::launcher::store_personal(&mut host, &ask.changes);
    assert!(stored.is_ok(), "{stored:?}");
    assert!(registry.memory.stored(ask.number, stored).is_empty());
    assert_eq!(registry.choices_of("/Users/ada/!Draw"), chosen);
    assert_eq!(registry.path_of(key), Some(long.as_str()));
}

/// The bundle the launches here go to, whose documents folder is `RISC OS`.
fn handler() -> Handler {
    Handler {
        bundle: String::from("/System/Applications/Bridge.app"),
        documents: Some(String::from("RISC OS")),
    }
}

/// A launch of an application registers it where the kernel tells it is —
/// the user's own only beneath their home — and never boots it as its own
/// resource.
#[test]
fn a_launch_registers_its_application_where_it_is_and_never_boots_it_as_a_resource() {
    let mut registry = registry();
    seen(&mut registry, "/Users/ada/Home/!Fonts", claims(&[], true));
    let launched = |path: &str| Launched::Application {
        path: String::from(path),
        name: ApplicationName::new(tairix_path::leaf_name(path)).expect("a name"),
        writable: true,
        registers: true,
    };
    let (boots, target) = registry
        .launch_of(&handler(), Some(HOME), launched("/Users/ada/Home/!Fonts"))
        .expect("accepted");
    assert!(boots.is_empty(), "never its own resource");
    let fonts = registry.key_of("/Users/ada/Home/!Fonts");
    assert!(matches!(target, RunTarget::Application { key, .. } if key == fonts));

    let (boots, _) = registry
        .launch_of(&handler(), Some(HOME), launched("/Storage/Pen/!Zarch"))
        .expect("accepted");
    assert_eq!(boots.len(), 1, "the user's own resource booted first");
    assert!(registry.key_of("/Storage/Pen/!Zarch").is_some());
    assert!(
        registry.memory.live().get("/Storage/Pen/!Zarch").is_none(),
        "not the user's own, so not kept"
    );
}

/// Descriptors a test hands out, and the numbers of those let go.
#[derive(Default)]
struct Table(Rc<RefCell<Vec<u32>>>);

impl Table {
    fn open(&self, number: u32) -> Desc {
        Desc {
            number,
            closed: Rc::clone(&self.0),
        }
    }

    fn closed(&self) -> Vec<u32> {
        self.0.borrow().clone()
    }
}

/// A descriptor that tells its table as it is let go.
#[derive(Debug)]
struct Desc {
    number: u32,
    closed: Rc<RefCell<Vec<u32>>>,
}

impl Descriptor for Desc {
    fn fd(&self) -> u32 {
        self.number
    }
}

impl Drop for Desc {
    fn drop(&mut self) {
        self.closed.borrow_mut().push(self.number);
    }
}

/// A run from the desktop shows the folder it is where it holds no `!Run` or
/// nothing installed runs one, and registers nothing then; one made before
/// the installed programs are known is refused, to be made again; one it can
/// run is registered where the kernel tells it is.
#[test]
fn a_run_from_the_desktop_shows_a_folder_without_run_and_registers_only_what_it_runs() {
    let handler = handler();
    let runner = Runner {
        handler: &handler,
        running: None,
        activation: Activation::Withheld,
    };
    let table = Table::default();
    let mut registry = registry();
    let mut accepted = Vec::new();
    let shown = "/Users/ada/Desktop/!Important";
    let probed = |path: &str, number| -> Result<ProbedFolder<Desc>, Errno> {
        Ok(ProbedFolder {
            folder: table.open(number),
            writable: true,
            path: Ok(String::from(path)),
        })
    };
    let refused = |err| Err::<ProbedFolder<Desc>, Errno>(err);
    let mut try_run =
        |probed, runs| registry.desktop_run(shown, probed, (runs, Some(HOME)), &mut accepted);
    assert_eq!(
        try_run(refused(Errno::NotFound), Runs::By(runner)),
        DesktopRun::Folder,
        "no `!Run`"
    );
    assert_eq!(
        try_run(refused(Errno::NotFound), Runs::Unknown),
        DesktopRun::Folder
    );
    assert_eq!(
        try_run(probed(shown, 1), Runs::Nothing),
        DesktopRun::Folder,
        "nothing runs it"
    );
    assert!(matches!(
        try_run(refused(Errno::PermissionDenied), Runs::By(runner)),
        DesktopRun::Refused(_)
    ));
    let early = try_run(probed(shown, 3), Runs::Unknown);
    assert!(
        matches!(&early, DesktopRun::Refused(refusal) if refusal.detail() == PROGRAMS_UNKNOWN),
        "{early:?}"
    );
    assert_eq!(table.closed(), [1, 3], "the folders not run let go");
    assert_eq!(registry.key_of(shown), None, "a folder is no application");
    assert!(accepted.is_empty());

    let real = "/Users/ada/Home/Games/!Zarch";
    let at = "/Users/ada/Desktop/!Zarch";
    assert_eq!(
        registry.desktop_run(
            at,
            probed(real, 2),
            (Runs::By(runner), Some(HOME)),
            &mut accepted
        ),
        DesktopRun::Accepted
    );
    let [(ask, folder)] = accepted.as_slice() else {
        panic!("one launch: {accepted:?}");
    };
    assert_eq!((folder.number, ask.run_path.as_str()), (2, RUN_PATH));
    let key = registry.key_of(real);
    assert!(
        key.is_some() && registry.key_of(at).is_none(),
        "by where it is"
    );
    assert!(matches!(ask.target, RunTarget::Application { key: held, .. } if held == key));
    assert!(
        registry.memory.live().get(real).is_some(),
        "the user's own, kept"
    );
}

/// A file worker that takes every part, or refuses each, the folders on
/// `/Storage/Pen` on one volume and every other on another.
#[derive(Default)]
struct Worker {
    parts: Vec<LaunchPart>,
    refuses: bool,
}

impl PartDesk<Desc> for Worker {
    fn lane_of(&self, path: &str) -> Lane {
        let volume = if path.starts_with("/Storage/Pen/") {
            1
        } else {
            2
        };
        Lane::of_volume([volume; tairix_abi::sysinfo::VOLUME_ID_LEN])
    }

    fn submit(&mut self, part: LaunchPart) -> Result<Option<PartOpened<Desc>>, Errno> {
        if self.refuses {
            return Err(Errno::OutOfMemory);
        }
        self.parts.push(part);
        Ok(None)
    }
}

/// `part` opened as the file worker opens one, its folders handed numbers on
/// from `first`.
fn opened(part: LaunchPart, table: &Table, first: u32) -> PartOpened<Desc> {
    PartOpened {
        launch: part.launch,
        folders: part
            .boots
            .into_iter()
            .zip(first..)
            .map(|((at, boot), number)| (at, boot, Ok(table.open(number))))
            .collect(),
    }
}

/// The children a test runs, the instance each is, and what the window server
/// takes for each.
#[derive(Default)]
struct Children {
    /// The pid of the child running from the bundle.
    running: Option<u64>,
    /// The pid the next start is given; none starts at zero.
    next: u64,
    starts: usize,
    instance: Option<ProcId>,
    reachable: Vec<ProcId>,
    busy: bool,
    handed: Vec<(ProcId, Vec<OpenEntry>)>,
}

impl Handlers for Children {
    fn running_from(&self, run_path: &str) -> Option<u64> {
        self.running.filter(|_| run_path == RUN_PATH)
    }

    fn start(&mut self, run_path: &str) -> Option<u64> {
        if run_path != RUN_PATH || self.next == 0 {
            return None;
        }
        self.starts += 1;
        self.running = Some(self.next);
        self.running
    }

    fn instance_of(&self, pid: u64) -> Option<ProcId> {
        self.instance.filter(|_| self.running == Some(pid))
    }

    fn reachable(&self, app: ProcId) -> bool {
        self.reachable.contains(&app)
    }

    fn hand_over(
        &mut self,
        app: ProcId,
        _activation: Activation,
        room: usize,
        make: &mut dyn FnMut() -> Result<Vec<OpenEntry>, Errno>,
    ) -> Result<(), Errno> {
        if self.busy {
            return Err(Errno::Busy);
        }
        let entries = make()?;
        assert!(entries.len() <= room, "a group within its room");
        self.handed.push((app, entries));
        Ok(())
    }
}

/// Mints handle 100 and on for every descriptor but those it refuses,
/// recording each it minted for.
#[derive(Default)]
struct Grants {
    minted: Vec<u32>,
    refused: Vec<u32>,
}

impl Delegations for Grants {
    fn delegate(
        &mut self,
        fd: u32,
        _writable: bool,
        _app: ProcId,
        _folder: bool,
    ) -> Result<u64, Errno> {
        if self.refused.contains(&fd) {
            return Err(Errno::OutOfRange);
        }
        self.minted.push(fd);
        Ok(100 + u64::try_from(self.minted.len()).expect("few"))
    }
}

/// Counts the launches it records handed over.
#[derive(Default)]
struct Handed(Cell<usize>);

impl tairix_log::Sink for Handed {
    fn write_event(&self, event: &tairix_log::Event<'_>) {
        if event.id == RISCOS_LAUNCH_HANDED {
            self.0.set(self.0.get() + 1);
        }
    }
}

/// The instance of the bundle the launches here reach.
fn app() -> ProcId {
    ProcId::from_raw([7; PROC_ID_LEN])
}

/// A launch of `!Zarch` booting `boots` first.
fn zarch(boots: &[&str]) -> LaunchAsk {
    LaunchAsk {
        run_path: String::from(RUN_PATH),
        running: None,
        activation: Activation::Withheld,
        boots: boots
            .iter()
            .zip(1..)
            .map(|(path, key)| Booted {
                path: String::from(*path),
                key: NonZeroU32::new(key).expect("a key"),
                writable: false,
                role: RiscOsRole::Resource,
                choices: RiscOsChoices::default(),
            })
            .collect(),
        target: RunTarget::Application {
            name: ApplicationName::new("!Zarch").expect("a name"),
            writable: true,
            key: None,
            choices: RiscOsChoices::default(),
        },
    }
}

/// The name the entry `entry` hands an application over by.
fn name_of(entry: &OpenEntry) -> &str {
    if let OpenEntry::Application { name, .. } = entry {
        name.as_str()
    } else {
        ""
    }
}

/// A launch's boots are opened one part for each volume they are on, each on
/// that volume's lane, whatever order the parts answer in, and handed over in
/// the order the launch named them, what it runs minted first and queued last.
#[test]
fn a_launch_opens_a_part_for_each_volume_and_hands_its_boots_over_in_order() {
    let table = Table::default();
    let mut launches = Launches::new();
    let mut worker = Worker::default();
    let mut words = Vec::new();
    let ask = zarch(&[
        "/Users/ada/!Fonts",
        "/Storage/Pen/!System",
        "/Users/ada/!Scrap",
    ]);
    launches.begin(ask, table.open(1), &mut worker, &mut |word| {
        words.push(word);
    });
    let places: Vec<Vec<usize>> = worker
        .parts
        .iter()
        .map(|part| part.boots.iter().map(|(at, _)| *at).collect())
        .collect();
    assert_eq!(
        places,
        [alloc::vec![0, 2], alloc::vec![1]],
        "one part a volume"
    );
    let pen = worker.parts.pop().expect("the stick's");
    let home = worker.parts.pop().expect("the home's");
    launches.answered(Ok(opened(pen, &table, 20)), &mut |word| words.push(word));
    launches.answered(Ok(opened(home, &table, 10)), &mut |word| words.push(word));

    let mut children = Children {
        next: 7,
        ..Children::default()
    };
    let mut grants = Grants::default();
    let audit = Handed::default();
    launches.deliver(&mut children, &mut grants, &audit, &mut |word| {
        words.push(word);
    });
    assert_eq!(children.starts, 1, "started once its folders are open");
    assert!(children.handed.is_empty(), "and waited for");
    children.instance = Some(app());
    children.reachable.push(app());
    launches.deliver(&mut children, &mut grants, &audit, &mut |word| {
        words.push(word);
    });
    let [(to, entries)] = children.handed.as_slice() else {
        panic!("one hand-over: {:?}", children.handed);
    };
    assert_eq!(*to, app());
    let names: Vec<&str> = entries.iter().map(name_of).collect();
    assert_eq!(names, ["!Fonts", "!System", "!Scrap", "!Zarch"]);
    assert_eq!(grants.minted, [1, 10, 20, 11], "what it runs minted first");
    assert!(launches.is_empty());
    assert_eq!(audit.0.get(), 1);
    assert!(words.is_empty(), "{words:?}");
}

/// The handler is started only once what a launch hands it is open: nothing
/// is started while its folders are, and the child started is waited for,
/// not started again.
#[test]
fn the_handler_is_started_only_once_the_launch_s_folders_are_open() {
    let table = Table::default();
    let mut launches = Launches::new();
    let mut worker = Worker::default();
    let mut words = Vec::new();
    let ask = zarch(&["/Users/ada/!Fonts"]);
    launches.begin(ask, table.open(1), &mut worker, &mut |word| {
        words.push(word);
    });
    let mut children = Children {
        next: 7,
        ..Children::default()
    };
    let audit = Handed::default();
    let mut grants = Grants::default();
    launches.deliver(&mut children, &mut grants, &audit, &mut |word| {
        words.push(word);
    });
    assert_eq!(children.starts, 0, "nothing started while it opens");
    let part = worker.parts.pop().expect("its part");
    launches.answered(Ok(opened(part, &table, 10)), &mut |word| words.push(word));
    for _ in 0..2 {
        launches.deliver(&mut children, &mut grants, &audit, &mut |word| {
            words.push(word);
        });
    }
    assert_eq!(children.starts, 1);
    assert!(!launches.is_empty() && words.is_empty(), "{words:?}");
}

/// Launches whose folders are still being opened count toward the bound, so
/// one past it is not run, said so as the desktop's own refusal, and its
/// descriptor is let go.
#[test]
fn launches_still_opening_count_toward_the_bound() {
    let table = Table::default();
    let mut launches = Launches::new();
    let mut worker = Worker::default();
    let mut words = Vec::new();
    for number in 1..=u32::try_from(LAUNCHES_HELD_MAX).expect("few") {
        let ask = zarch(&["/Users/ada/!Fonts"]);
        launches.begin(ask, table.open(number), &mut worker, &mut |word| {
            words.push(word);
        });
    }
    assert!(words.is_empty() && table.closed().is_empty());
    launches.begin(zarch(&[]), table.open(99), &mut worker, &mut |word| {
        words.push(word);
    });
    assert_eq!(table.closed(), [99]);
    let [LaunchWord::Unrun { refusal }] = words.as_slice() else {
        panic!("one refusal: {words:?}");
    };
    assert_eq!(refusal.detail(), HELD_FULL);
}

/// A group's room is made before anything is minted, so a launch with no
/// memory for it is not run and leaves nothing pending with its handler.
#[test]
fn a_launch_without_room_for_its_group_mints_nothing() {
    let table = Table::default();
    let mut launches = Launches::new();
    let mut worker = Worker::default();
    let mut words = Vec::with_capacity(4);
    let mut ask = zarch(&["/Users/ada/!Fonts"]);
    ask.running = Some(app());
    launches.begin(ask, table.open(1), &mut worker, &mut |word| {
        words.push(word);
    });
    let part = worker.parts.pop().expect("its part");
    launches.answered(Ok(opened(part, &table, 10)), &mut |word| words.push(word));
    let mut children = Children::default();
    children.reachable.push(app());
    let audit = Handed::default();
    let mut grants = Grants::default();
    grants.minted.reserve(4);
    let group = 2 * core::mem::size_of::<OpenEntry>();
    tairix_fuzzseed::meter::refusing_above(group - 1, || {
        launches.deliver(&mut children, &mut grants, &audit, &mut |word| {
            words.push(word);
        });
    });
    assert!(grants.minted.is_empty(), "minted: {:?}", grants.minted);
    assert!(launches.is_empty() && children.handed.is_empty());
    assert!(
        matches!(words.as_slice(), [LaunchWord::Unrun { .. }]),
        "{words:?}"
    );
}

/// A launch whose handler ended before it took it is not run, said so by the
/// application's own name, and let go with every descriptor it held.
#[test]
fn a_launch_whose_handler_ended_before_taking_it_is_not_run() {
    let table = Table::default();
    let mut launches = Launches::new();
    let mut words = Vec::new();
    let mut worker = Worker::default();
    let ask = zarch(&["/Users/ada/!Fonts"]);
    launches.begin(ask, table.open(1), &mut worker, &mut |word| {
        words.push(word);
    });
    let part = worker.parts.pop().expect("its part");
    launches.answered(Ok(opened(part, &table, 10)), &mut |word| words.push(word));
    let mut children = Children {
        next: 7,
        ..Children::default()
    };
    let audit = Handed::default();
    let mut grants = Grants::default();
    launches.deliver(&mut children, &mut grants, &audit, &mut |word| {
        words.push(word);
    });
    children.running = None;
    launches.deliver(&mut children, &mut grants, &audit, &mut |word| {
        words.push(word);
    });
    assert!(launches.is_empty());
    let mut closed = table.closed();
    closed.sort_unstable();
    assert_eq!(closed, [1, 10]);
    let [LaunchWord::Unrun { refusal }] = words.as_slice() else {
        panic!("one refusal: {words:?}");
    };
    assert_eq!(refusal.detail(), ENDED);
    assert_eq!(refusal.headline(), refusal_headline("!Zarch", "run"));
}

/// The instance a launch reached that has gone since is replaced by a fresh
/// start, and one whose handler cannot be started is not run.
#[test]
fn a_handler_gone_since_is_started_again_and_one_that_cannot_start_is_not_run() {
    let table = Table::default();
    let mut launches = Launches::new();
    let mut words = Vec::new();
    let mut ask = zarch(&[]);
    ask.running = Some(app());
    launches.begin(ask, table.open(1), &mut Worker::default(), &mut |word| {
        words.push(word);
    });
    let mut children = Children {
        next: 7,
        ..Children::default()
    };
    let audit = Handed::default();
    launches.deliver(&mut children, &mut Grants::default(), &audit, &mut |word| {
        words.push(word);
    });
    assert_eq!(children.starts, 1, "the instance gone is replaced");
    assert!(!launches.is_empty() && words.is_empty());

    let mut unstarted = Launches::new();
    unstarted.begin(
        zarch(&[]),
        table.open(2),
        &mut Worker::default(),
        &mut |word| words.push(word),
    );
    unstarted.deliver(
        &mut Children::default(),
        &mut Grants::default(),
        &audit,
        &mut |word| words.push(word),
    );
    assert!(unstarted.is_empty());
    let [LaunchWord::Unrun { refusal }] = words.as_slice() else {
        panic!("one refusal: {words:?}");
    };
    assert_eq!(refusal.detail(), NOT_STARTED);
}

/// A launch reaching a handler that has yet to pull what it was handed before
/// is held, and handed over the turn the handler can take it.
#[test]
fn a_launch_waits_for_a_handler_still_holding_targets() {
    let table = Table::default();
    let mut launches = Launches::new();
    let mut words = Vec::new();
    let mut ask = zarch(&[]);
    ask.running = Some(app());
    launches.begin(ask, table.open(1), &mut Worker::default(), &mut |word| {
        words.push(word);
    });
    let mut children = Children {
        busy: true,
        ..Children::default()
    };
    children.reachable.push(app());
    let audit = Handed::default();
    let mut grants = Grants::default();
    launches.deliver(&mut children, &mut grants, &audit, &mut |word| {
        words.push(word);
    });
    assert!(
        !launches.is_empty() && grants.minted.is_empty(),
        "held, nothing minted"
    );
    children.busy = false;
    launches.deliver(&mut children, &mut grants, &audit, &mut |word| {
        words.push(word);
    });
    assert!(launches.is_empty());
    assert_eq!((children.handed.len(), audit.0.get()), (1, 1));
    assert!(words.is_empty());
}

/// An application to boot that cannot be delegated is left out, said so,
/// while the rest go; what the launch runs refused delegation is the launch
/// not run.
#[test]
fn what_cannot_be_delegated_is_left_out_but_a_target_refused_refuses_the_launch() {
    let table = Table::default();
    let mut launches = Launches::new();
    let mut worker = Worker::default();
    let mut words = Vec::new();
    let mut ask = zarch(&["/Users/ada/!Fonts", "/Users/ada/!Scrap"]);
    ask.running = Some(app());
    launches.begin(ask, table.open(1), &mut worker, &mut |word| {
        words.push(word);
    });
    let part = worker.parts.pop().expect("its part");
    launches.answered(Ok(opened(part, &table, 10)), &mut |word| words.push(word));
    let mut children = Children::default();
    children.reachable.push(app());
    let audit = Handed::default();
    let mut grants = Grants {
        refused: alloc::vec![10],
        ..Grants::default()
    };
    launches.deliver(&mut children, &mut grants, &audit, &mut |word| {
        words.push(word);
    });
    let names: Vec<&str> = children.handed[0].1.iter().map(name_of).collect();
    assert_eq!(names, ["!Scrap", "!Zarch"]);
    assert!(
        matches!(words.as_slice(), [LaunchWord::Note(_)]),
        "{words:?}"
    );

    words.clear();
    let mut ask = zarch(&[]);
    ask.running = Some(app());
    launches.begin(ask, table.open(2), &mut worker, &mut |word| {
        words.push(word);
    });
    grants.refused.push(2);
    launches.deliver(&mut children, &mut grants, &audit, &mut |word| {
        words.push(word);
    });
    assert!(launches.is_empty());
    assert!(
        matches!(words.as_slice(), [LaunchWord::Unrun { .. }]),
        "{words:?}"
    );
}

/// A part no room was found for leaves its boots out, said so, and the
/// launch goes on without them; a part of a launch no longer held is let go.
#[test]
fn a_part_refused_room_leaves_its_boots_out_and_one_for_no_launch_is_let_go() {
    let table = Table::default();
    let mut launches = Launches::new();
    let mut words = Vec::new();
    let mut ask = zarch(&["/Users/ada/!Fonts"]);
    ask.running = Some(app());
    let mut refusing = Worker {
        refuses: true,
        ..Worker::default()
    };
    launches.begin(ask, table.open(1), &mut refusing, &mut |word| {
        words.push(word);
    });
    assert!(
        matches!(words.as_slice(), [LaunchWord::Note(_)]),
        "{words:?}"
    );
    let mut children = Children::default();
    children.reachable.push(app());
    let audit = Handed::default();
    launches.deliver(&mut children, &mut Grants::default(), &audit, &mut |word| {
        words.push(word);
    });
    let names: Vec<&str> = children.handed[0].1.iter().map(name_of).collect();
    assert_eq!(names, ["!Zarch"]);

    let stray = PartOpened {
        launch: LaunchId(42),
        folders: alloc::vec![(
            0,
            zarch(&["/Users/ada/!Fonts"]).boots.remove(0),
            Ok(table.open(5))
        )],
    };
    launches.answered(Ok(stray), &mut |word| words.push(word));
    assert!(table.closed().contains(&5));
}
