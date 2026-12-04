use super::*;
use tairix_abi::window_ipc::{RiscOsMachine, RiscOsProfile};
use tairix_icon::riscos::BootClaims;

const HOME: &str = "/Users/ada";

fn claims(filetypes: &[u16], resource: bool) -> BootFound {
    BootFound::Claims(BootClaims {
        filetypes: filetypes.to_vec(),
        resource,
    })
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

/// `path` seen on the user's own storage and its `!Boot` read as `found`.
fn seen(registry: &mut Registry, path: &str, found: BootFound) -> NonZeroU32 {
    let entry = registry.seen(path, true).expect("registered");
    let reads = registry.owed_reads();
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
    let count = registry.claimants(filetype, &mut out);
    out[..count].iter().map(|app| app.key.get()).collect()
}

#[test]
fn a_kept_application_reads_back_as_it_was_spelled_and_nothing_else_reads() {
    let kept = KeptApplication {
        path: String::from("/Users/ada/Home/Apps/!Edit: two"),
        own: true,
        choices: RiscOsChoices {
            profile: RiscOsProfile::Bits32,
            machine: Some(RiscOsMachine::Archimedes),
        },
    };
    assert_eq!(KeptApplication::read(&kept.spelled()), Some(kept));
    for refused in [
        "",
        "100",
        "100:relative/!Edit",
        "200:/a",
        "130:/a",
        "103:/a",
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
    let key = key_of(path);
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
        record.make(&RegistryEdit::Keep(kept.clone())),
        Ok(alloc::vec![key.clone()])
    );
    assert_eq!(
        record.make(&RegistryEdit::Keep(kept.clone())),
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
        assert!(record.make(&RegistryEdit::Keep(kept)).is_ok());
    }
    assert_eq!(
        record.make(&RegistryEdit::Keep(KeptApplication {
            path: String::from("/Users/ada/!One-more"),
            ..kept
        })),
        Err(RegistryFull)
    );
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
        registry.owed_reads().is_empty(),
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
        machine: Some(RiscOsMachine::Archimedes),
    };
    registry.choose(launched.key, machine).expect("chosen");
    assert_eq!(registry.choices_of(path), machine);
    assert_eq!(
        registry.memory.live().get(path).map(|kept| kept.own),
        Some(false),
        "a choice is kept wherever it is"
    );
    registry
        .choose(launched.key, RiscOsChoices::default())
        .expect("chosen back");
    assert!(
        registry.memory.live().get(path).is_none(),
        "and forgotten with it"
    );
    assert_eq!(
        registry.choose(NonZeroU32::MAX, machine),
        Err(Errno::NotFound)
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
    assert_eq!(registry.claimant(0xFFF), Some(zap));
    registry.seen("/Users/ada/!Edit", true).expect("seen again");
    assert_eq!(keys(&registry, 0xFFF), alloc::vec![edit.get(), zap.get()]);
    assert_eq!(keys(&registry, 0xAFF), alloc::vec![draw.get()]);
    assert!(keys(&registry, 0x123).is_empty());

    registry.read(zap, BootFound::Gone);
    assert_eq!(keys(&registry, 0xFFF), alloc::vec![edit.get()]);
    assert!(registry.memory.live().get("/Users/ada/!Zap").is_none());
    assert_eq!(registry.path_of(zap), None);
}

#[test]
fn a_full_registry_forgets_the_least_recently_seen_holding_no_choice() {
    let mut held = registry();
    let first = seen(&mut held, "/Users/ada/!A0", claims(&[], false));
    let chosen = RiscOsChoices {
        profile: RiscOsProfile::Bits26,
        machine: None,
    };
    held.choose(first, chosen).expect("chosen");
    settle(&mut held);
    let second = seen(&mut held, "/Users/ada/!A1", claims(&[], false));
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
    assert_eq!(held.path_of(second), None, "the oldest with none goes");
    assert!(held.memory.live().get("/Users/ada/!A1").is_none());

    let mut full = registry();
    for n in 0..REGISTRY_MAX {
        let key = seen(
            &mut full,
            &alloc::format!("/Users/ada/!B{n}"),
            claims(&[], false),
        );
        full.choose(key, chosen).expect("chosen");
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
    for read in registry.owed_reads() {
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

#[test]
fn kept_applications_are_held_again_at_a_start_and_their_boots_read() {
    let mut first = registry();
    seen(&mut first, "/Users/ada/!Edit", claims(&[0xFFF], false));
    let record = first.memory.live().clone();

    let mut next = Registry::new();
    assert!(next.memory.next_load(0));
    next.memory.loaded(0, Some(record));
    next.adopt_kept();
    let reads = next.owed_reads();
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].path, "/Users/ada/!Edit");
    assert!(keys(&next, 0xFFF).is_empty(), "claims wait for the read");
    next.read(reads[0].key, claims(&[0xFFF], false));
    assert_eq!(keys(&next, 0xFFF), alloc::vec![reads[0].key.get()]);
    next.unasked(reads[0].key);
    assert_eq!(
        next.owed_reads().len(),
        1,
        "a read not carried is owed again"
    );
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
