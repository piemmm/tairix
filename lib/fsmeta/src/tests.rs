//! Host unit tests for the shared extended-metadata model.

use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::driver::DriverError;
use tairix_abi::time::Time64;

use crate::attr;
use crate::key::{AttrKey, Namespace, NamespaceAccess};
use crate::preset::{acorn, amiga, atari, mac};
use crate::{
    AttrFlags, AttrSet, MetadataError, ATTRS_PER_INODE, KEY_MAX, TOTAL_ATTR_BYTES, VALUE_MAX,
};

/// Every request this binary makes, metered per thread, so a test can hold a
/// call to the allocations it makes.
#[global_allocator]
static ALLOC: tairix_fuzzseed::meter::Metered = tairix_fuzzseed::meter::Metered;

// --- key grammar ---------------------------------------------------------

/// A key is held inline, so a driver short of memory still reads one: the
/// parse asks the heap for nothing, and the longest key fits.
#[test]
fn parsing_a_key_allocates_nothing() {
    let longest = alloc::format!("user.{}", "k".repeat(KEY_MAX - "user.".len()));
    let (parsed, metering) = tairix_fuzzseed::meter::metered(|| {
        (
            AttrKey::parse(b"amiga.comment").is_ok(),
            AttrKey::parse(longest.as_bytes()).map(|key| key.as_str().len()),
        )
    });
    assert_eq!(parsed, (true, Ok(KEY_MAX)));
    assert_eq!(metering.allocations, 0);
}

/// A combining mark past its sequence's limits — a doubled accent — is
/// escaped as a hidden character is, so two values never look alike, and a
/// value holding one is never offered back as text.
#[test]
fn a_mark_past_its_sequences_limits_is_escaped_and_never_offered_back() {
    let doubled = "e\u{301}\u{301}x";
    assert_eq!(
        attr::display_value(doubled.as_bytes()),
        "e\u{301}\\xcc\\x81x"
    );
    assert_eq!(attr::text_value(doubled.as_bytes()), None);
    assert_eq!(
        attr::text_value("e\u{301}x".as_bytes()),
        Some("e\u{301}x"),
        "one accent is text"
    );
}

#[test]
fn a_character_that_hides_or_reorders_text_is_escaped_too() {
    assert_eq!(attr::text_value("rlo\u{202e}gpj".as_bytes()), None);
    assert_eq!(
        attr::display_value("rlo\u{202e}gpj".as_bytes()),
        "rlo\\xe2\\x80\\xaegpj"
    );
    assert_eq!(
        attr::display_value("caf\u{e9}\u{200b}".as_bytes()),
        "caf\u{e9}\\xe2\\x80\\x8b"
    );
}

#[test]
fn every_namespace_round_trips_its_name() {
    for ns in Namespace::ALL {
        assert_eq!(Namespace::from_name(ns.as_str()), Some(ns));
    }
}

#[test]
fn foreign_and_user_namespaces_are_file_permission() {
    for ns in [
        Namespace::User,
        Namespace::Acorn,
        Namespace::Amiga,
        Namespace::Atari,
        Namespace::Mac,
        Namespace::TAIRiX,
    ] {
        assert_eq!(ns.access(), NamespaceAccess::FilePermission);
        assert!(!ns.is_privileged());
    }
}

#[test]
fn system_and_trusted_namespaces_are_privileged() {
    for ns in [Namespace::System, Namespace::Trusted] {
        assert_eq!(ns.access(), NamespaceAccess::Privileged);
        assert!(ns.is_privileged());
    }
}

#[test]
fn valid_keys_parse_and_expose_their_namespace() {
    let key = AttrKey::parse(b"acorn.filetype").expect("valid");
    assert_eq!(key.namespace(), Namespace::Acorn);
    assert_eq!(key.as_bytes(), b"acorn.filetype");
    assert_eq!(key.access(), NamespaceAccess::FilePermission);
}

#[test]
fn unknown_namespace_is_rejected() {
    assert_eq!(
        AttrKey::parse(b"bogus.key"),
        Err(MetadataError::UnknownNamespace)
    );
}

#[test]
fn malformed_keys_are_rejected() {
    assert_eq!(AttrKey::parse(b""), Err(MetadataError::MalformedKey));
    assert_eq!(AttrKey::parse(b"nodot"), Err(MetadataError::MalformedKey));
    assert_eq!(AttrKey::parse(b"user."), Err(MetadataError::MalformedKey));
    assert_eq!(
        AttrKey::parse(b"user.a/b"),
        Err(MetadataError::MalformedKey)
    );
    assert_eq!(
        AttrKey::parse(b"user.a\0b"),
        Err(MetadataError::MalformedKey)
    );
    assert_eq!(
        AttrKey::parse(&[b'u', b's', b'e', b'r', b'.', 0xff, 0xfe]),
        Err(MetadataError::MalformedKey)
    );
}

#[test]
fn oversize_key_is_rejected() {
    let mut key = b"user.".to_vec();
    key.resize(KEY_MAX + 1, b'a');
    assert_eq!(AttrKey::parse(&key), Err(MetadataError::KeyTooLong));
}

#[test]
fn keys_are_case_sensitive() {
    // Distinct byte sequences are distinct keys.
    let mut set = AttrSet::new();
    set.set(b"user.Name", AttrFlags::empty(), b"a")
        .expect("set");
    set.set(b"user.name", AttrFlags::empty(), b"b")
        .expect("set");
    assert_eq!(set.len(), 2);
    assert_eq!(set.get(b"user.Name"), Some(&b"a"[..]));
    assert_eq!(set.get(b"user.name"), Some(&b"b"[..]));
}

// --- attribute set semantics --------------------------------------------

#[test]
fn set_get_list_remove_round_trip() {
    let mut set = AttrSet::new();
    assert!(set.is_empty());
    set.set(b"user.comment", AttrFlags::empty(), b"hello")
        .expect("set");
    set.set(b"acorn.filetype", AttrFlags::empty(), b"fff")
        .expect("set");
    assert_eq!(set.len(), 2);
    assert_eq!(set.get(b"user.comment"), Some(&b"hello"[..]));

    let keys: Vec<&[u8]> = set.iter().map(|e| e.key().as_bytes()).collect();
    assert_eq!(keys, vec![&b"user.comment"[..], &b"acorn.filetype"[..]]);

    assert!(set.remove(b"user.comment"));
    assert!(!set.remove(b"user.comment"));
    assert_eq!(set.get(b"user.comment"), None);
    assert_eq!(set.len(), 1);
}

#[test]
fn set_replaces_existing_key_in_place() {
    let mut set = AttrSet::new();
    set.set(b"user.k", AttrFlags::empty(), b"one").expect("set");
    set.set(b"user.k", AttrFlags::SYSTEM, b"two").expect("set");
    assert_eq!(set.len(), 1);
    assert_eq!(set.get(b"user.k"), Some(&b"two"[..]));
    let entry = set.iter().next().expect("entry");
    assert!(entry.flags().contains(AttrFlags::SYSTEM));
}

#[test]
fn oversize_value_is_rejected() {
    let mut set = AttrSet::new();
    let value = vec![0u8; VALUE_MAX + 1];
    assert_eq!(
        set.set(b"user.k", AttrFlags::empty(), &value),
        Err(MetadataError::ValueTooLong)
    );
}

#[test]
fn attribute_count_is_bounded() {
    let mut set = AttrSet::new();
    for i in 0..ATTRS_PER_INODE {
        let mut key = b"user.".to_vec();
        key.extend_from_slice(format_index(i).as_bytes());
        set.set(&key, AttrFlags::empty(), b"").expect("set");
    }
    assert_eq!(set.len(), ATTRS_PER_INODE);
    assert_eq!(
        set.set(b"user.overflow", AttrFlags::empty(), b""),
        Err(MetadataError::TooManyAttributes)
    );
}

#[test]
fn total_bytes_is_bounded() {
    let mut set = AttrSet::new();
    // Two of these plus their keys exceed the summed-bytes cap; one fits.
    let big = vec![b'x'; TOTAL_ATTR_BYTES / 2];
    set.set(b"user.a", AttrFlags::empty(), &big).expect("set");
    assert_eq!(
        set.set(b"user.b", AttrFlags::empty(), &big),
        Err(MetadataError::TotalBytesExceeded)
    );
    assert!(set.total_bytes() <= TOTAL_ATTR_BYTES);
}

// --- encode / decode -----------------------------------------------------

#[test]
fn encode_decode_round_trips() {
    let mut set = AttrSet::new();
    set.set(b"user.comment", AttrFlags::NO_BACKUP, b"note")
        .expect("set");
    set.set(b"mac.type", AttrFlags::empty(), b"TEXT")
        .expect("set");
    let encoded = set.encode();
    let decoded = AttrSet::decode(&encoded).expect("decode");
    assert_eq!(decoded, set);
}

#[test]
fn decode_ignores_trailing_block_padding() {
    let mut set = AttrSet::new();
    set.set(b"user.k", AttrFlags::empty(), b"v").expect("set");
    let mut encoded = set.encode();
    encoded.resize(4096, 0); // simulate a zero-padded metadata block
    let decoded = AttrSet::decode(&encoded).expect("decode");
    assert_eq!(decoded, set);
}

#[test]
fn decode_rejects_corrupt_encodings() {
    assert_eq!(AttrSet::decode(&[]), Err(MetadataError::Corrupt));
    assert_eq!(AttrSet::decode(&[0u8; 8]), Err(MetadataError::Corrupt));

    let mut set = AttrSet::new();
    set.set(b"user.k", AttrFlags::empty(), b"vv").expect("set");
    let good = set.encode();

    // Truncated mid-entry.
    assert_eq!(
        AttrSet::decode(&good[..good.len() - 1]),
        Err(MetadataError::Corrupt)
    );

    // Flipped version.
    let mut bad_version = good.clone();
    bad_version[4] ^= 0xff;
    assert_eq!(AttrSet::decode(&bad_version), Err(MetadataError::Corrupt));

    // A count claiming more entries than the bytes hold.
    let mut bad_count = good.clone();
    bad_count[6] = 0xff;
    assert_eq!(AttrSet::decode(&bad_count), Err(MetadataError::Corrupt));
}

#[test]
fn decode_rejects_unknown_flag_bits() {
    let mut set = AttrSet::new();
    set.set(b"user.k", AttrFlags::empty(), b"v").expect("set");
    let mut encoded = set.encode();
    // The flags byte sits at set-header(8) + key_len(2) + value_len(2) = 12.
    encoded[12] = 0x80;
    assert_eq!(AttrSet::decode(&encoded), Err(MetadataError::Corrupt));
}

#[test]
fn decode_rejects_duplicate_keys() {
    // Hand-build an encoding with two identical keys.
    let mut set = AttrSet::new();
    set.set(b"user.k", AttrFlags::empty(), b"a").expect("set");
    let single = set.encode();
    let mut doubled = single.clone();
    // count = 2
    doubled[6] = 2;
    // append a copy of the one entry (everything after the 8-byte set header)
    let entry = single[8..].to_vec();
    doubled.extend_from_slice(&entry);
    assert_eq!(AttrSet::decode(&doubled), Err(MetadataError::Corrupt));
}

// --- error mapping -------------------------------------------------------

#[test]
fn metadata_errors_map_to_fail_closed_driver_errors() {
    assert_eq!(
        DriverError::from(MetadataError::KeyTooLong),
        DriverError::LengthOutOfRange
    );
    assert_eq!(
        DriverError::from(MetadataError::ValueTooLong),
        DriverError::LengthOutOfRange
    );
    assert_eq!(
        DriverError::from(MetadataError::UnknownNamespace),
        DriverError::OutOfRange
    );
    assert_eq!(
        DriverError::from(MetadataError::NotRepresentable),
        DriverError::OutOfRange
    );
    assert_eq!(
        DriverError::from(MetadataError::TooManyAttributes),
        DriverError::NoSpace
    );
    assert_eq!(
        DriverError::from(MetadataError::Corrupt),
        DriverError::DeviceFault
    );
}

// --- preset: acorn -------------------------------------------------------

fn filetype(raw: u16) -> acorn::Filetype {
    acorn::Filetype::new(raw).expect("twelve bits")
}

#[test]
fn a_filetype_value_sets_the_type_in_either_case_and_keeps_the_stamp() {
    let (load, exec) = acorn::encode_typed(filetype(0xFFF), 0x12_3456_789A).expect("typed");
    let mut object = acorn::Object {
        load,
        exec,
        attr: 0,
    };
    object
        .set(acorn::FILETYPE_KEY, b"FFB", acorn::ATTR_BITS)
        .expect("a filetype");
    assert_eq!(
        acorn::decode_load_exec(object.load, object.exec),
        acorn::LoadExec::Typed {
            filetype: filetype(0xFFB),
            centiseconds: 0x12_3456_789A,
        }
    );
    for refused in [&b"ffff"[..], b"ffg", b"ff", b""] {
        assert_eq!(
            object.set(acorn::FILETYPE_KEY, refused, acorn::ATTR_BITS),
            Err(DriverError::OutOfRange),
            "{refused:?}"
        );
    }
}

#[test]
fn a_leaf_crosses_either_way_and_back_or_is_a_bad_name() {
    use acorn::BadName;

    for (riscos, tairix) in [
        (&b"ReadMe/txt"[..], "ReadMe.txt"),
        (b"!Boot", "!Boot"),
        (b"///", "..."),
        (b"Caf\xe9", "Caf\u{e9}"),
        (b"Euro\x80", "Euro\u{20ac}"),
        (b"Hard\xa0Space", "Hard Space"),
    ] {
        let crossed = acorn::leaf_from_riscos(riscos).expect("crosses");
        assert_eq!(crossed.as_bytes(), tairix.as_bytes());
        assert!(tairix_abi::fs::is_component(crossed.as_bytes()));
        let back = acorn::leaf_to_riscos(tairix.as_bytes()).expect("crosses back");
        assert_eq!(back.as_bytes(), riscos);
    }
    for (riscos, bad) in [
        (&b""[..], BadName::Empty),
        (b"/", BadName::NoEntry),
        (b"//", BadName::NoEntry),
        (b"a.b", BadName::Character),
        (b"a b", BadName::Character),
        (b"Bell\x07", BadName::Character),
        (b"Gap\x83", BadName::Character),
    ] {
        assert_eq!(acorn::leaf_from_riscos(riscos), Err(bad), "{riscos:?}");
    }
    for (tairix, bad) in [
        (&b""[..], BadName::Empty),
        (b".", BadName::NoEntry),
        (b"..", BadName::NoEntry),
        (b"a/b", BadName::Character),
        ("a\u{a0}b".as_bytes(), BadName::Character),
        ("smile\u{263a}".as_bytes(), BadName::Character),
        (b"\xff", BadName::Character),
    ] {
        assert_eq!(acorn::leaf_to_riscos(tairix), Err(bad), "{tairix:?}");
    }
    for &reserved in acorn::RESERVED_NAME_BYTES {
        assert_eq!(
            acorn::leaf_from_riscos(&[b'a', reserved]),
            Err(BadName::Character),
            "{reserved:?}"
        );
        let tairix = [b'a', acorn::crossed_name_byte(reserved)];
        assert_eq!(
            acorn::leaf_to_riscos(&tairix),
            Err(BadName::Character),
            "{reserved:?}"
        );
    }
    for byte in 0..=u8::MAX {
        if let Ok(crossed) = acorn::leaf_from_riscos(&[byte]) {
            let back = acorn::leaf_to_riscos(crossed.as_bytes()).expect("crosses back");
            assert_eq!(back.as_bytes(), [byte], "{byte:#04x}");
        }
    }
}

#[test]
fn a_leaf_is_bounded_by_the_side_it_crosses_to() {
    use acorn::{BadName, LEAF_MAX};

    let longest = acorn::leaf_from_riscos(&[b'a'; LEAF_MAX]).expect("fits");
    assert_eq!(longest.as_bytes().len(), LEAF_MAX);
    assert_eq!(
        acorn::leaf_from_riscos(&[b'a'; LEAF_MAX + 1]),
        Err(BadName::TooLong)
    );
    assert_eq!(
        acorn::leaf_from_riscos(&[0xE9; LEAF_MAX / 2 + 1]),
        Err(BadName::TooLong),
        "two bytes of UTF-8 a character"
    );
    assert_eq!(
        acorn::leaf_to_riscos(&[b'a'; LEAF_MAX + 1]),
        Err(BadName::TooLong)
    );
}

#[test]
fn a_risc_os_path_is_its_leaves_each_crossed() {
    let leaves: Vec<_> = acorn::path_from_riscos(b"Sprites.Read/Me")
        .map(|leaf| leaf.map(|leaf| leaf.as_bytes().to_vec()))
        .collect();
    assert_eq!(leaves, [Ok(b"Sprites".to_vec()), Ok(b"Read.Me".to_vec())]);
    for path in [&b"a..b"[..], b"a.", b".a", b""] {
        assert!(
            acorn::path_from_riscos(path).any(|leaf| leaf == Err(acorn::BadName::Empty)),
            "{path:?}"
        );
    }
}

#[test]
fn a_riscos_wildcard_matches_runs_and_single_characters() {
    assert!(acorn::names_match_wild(b"RamDisc*", b"RamDisc0"));
    assert!(acorn::names_match_wild(b"Ram#isc0", b"RamDisc0"));
    assert!(acorn::names_match_wild(b"*", b""), "a run may be empty");
    assert!(
        acorn::names_match_wild(b"a*b*c", b"aXbYbZc"),
        "a run tried again"
    );
    assert!(
        acorn::names_match_wild(b"\xE9*", b"\xC9t\xE9"),
        "through the upper case table, as a name matches"
    );
    assert!(
        !acorn::names_match_wild(b"RamDisc", b"RamDisc0"),
        "anchored at the end"
    );
    assert!(
        !acorn::names_match_wild(b"#", b""),
        "one character is not none"
    );
    assert!(!acorn::names_match_wild(b"a*c", b"abcd"));
    assert!(
        acorn::wildcard_matches(b"\xE9#", b"\xE9x", |b| b),
        "a folding that keeps every byte"
    );
    assert!(!acorn::wildcard_matches(b"\xE9", b"\xC9", |b| b.to_ascii_uppercase()));
}

#[test]
fn a_riscos_name_matches_and_sorts_through_its_upper_case_table() {
    assert!(acorn::names_match(b"ReadMe", b"README"));
    assert!(
        acorn::names_match(b"\xC9t\xE9", b"\xE9T\xC9"),
        "Latin-1's capitals fold"
    );
    assert!(
        acorn::names_match(b"\xFFx", b"Yx"),
        "y-diaeresis has no capital: it is Y"
    );
    assert!(
        acorn::names_match(b"\x82a", b"\x81a"),
        "RISC OS's own w-circumflex folds"
    );
    assert!(
        !acorn::names_match(b"\xD7", b"\xF7"),
        "the multiplication sign is no capital"
    );
    assert!(!acorn::names_match(b"\xDF", b"SS"), "nor is the sharp s");
    assert!(!acorn::names_match(b"Read", b"ReadMe"));
    let mut names: Vec<&[u8]> = vec![
        b"\xF7x", b"\xDFx", b"\xFEx", b"\xD7x", b"\xE9y", b"\xC9x", b"\xE0y", b"\xC0x", b"~x",
        b"{x", b"`x", b"_x", b"]x", b"[x", b"zy", b"Zx", b"\xFFx", b"Bx", b"a\xC9z", b"a\xE9",
        b"a_", b"aZ", b"ax", b"1x",
    ];
    names.sort_by(|a, b| acorn::name_order(a, b));
    let recorded: [&[u8]; 24] = [
        b"1x", b"ax", b"aZ", b"a_", b"a\xE9", b"a\xC9z", b"Bx", b"\xFFx", b"Zx", b"zy", b"[x",
        b"]x", b"_x", b"`x", b"{x", b"~x", b"\xC0x", b"\xE0y", b"\xC9x", b"\xE9y", b"\xD7x",
        b"\xFEx", b"\xDFx", b"\xF7x",
    ];
    assert_eq!(
        names, recorded,
        "the order RISC OS 5's FileCore was recorded keeping them in"
    );
}

#[test]
fn riscos_case_tables_are_each_others_inverse_but_for_y_diaeresis() {
    for byte in 0..=u8::MAX {
        let (upper, lower) = (
            acorn::UPPER_CASE[usize::from(byte)],
            acorn::LOWER_CASE[usize::from(byte)],
        );
        if byte != 0xFF {
            assert_eq!(
                acorn::LOWER_CASE[usize::from(upper)],
                if upper == byte { lower } else { byte },
                "{byte:#04x}"
            );
        }
        assert_eq!(
            acorn::UPPER_CASE[usize::from(upper)],
            upper,
            "{byte:#04x}: a capital is its own"
        );
    }
    assert_eq!(acorn::LOWER_CASE[usize::from(b'Y')], b'y');
    assert_eq!(
        (acorn::UPPER_CASE[0x9B], acorn::LOWER_CASE[0x9A]),
        (0x9A, 0x9B),
        "the oe ligature"
    );
}

#[test]
fn a_tairix_path_is_its_leaves_each_crossed_back() {
    let leaves: Vec<_> = acorn::path_to_riscos(b"Sprites/Read.Me")
        .map(|leaf| leaf.map(|leaf| leaf.as_bytes().to_vec()))
        .collect();
    assert_eq!(leaves, [Ok(b"Sprites".to_vec()), Ok(b"Read/Me".to_vec())]);
    for path in [&b"a//b"[..], b"a/", b"/a", b""] {
        assert!(
            acorn::path_to_riscos(path).any(|leaf| leaf == Err(acorn::BadName::Empty)),
            "{path:?}"
        );
    }
    assert!(acorn::path_to_riscos("a/no\u{a0}break".as_bytes())
        .any(|leaf| leaf == Err(acorn::BadName::Character)));
    for path in [
        &b"Apps/!Edit/Read.Me"[..],
        "Caf\u{E9}/r\u{E9}sum\u{E9}".as_bytes(),
    ] {
        let spelt: Vec<Vec<u8>> = acorn::path_to_riscos(path)
            .map(|leaf| leaf.map(|leaf| leaf.as_bytes().to_vec()))
            .collect::<Result<_, _>>()
            .expect("crosses");
        let back: Vec<u8> = spelt
            .join(&b'.')
            .split(|&byte| byte == b'.')
            .map(|leaf| {
                acorn::leaf_from_riscos(leaf)
                    .expect("crosses back")
                    .as_bytes()
                    .to_vec()
            })
            .collect::<Vec<_>>()
            .join(&b'/');
        assert_eq!(back, path, "a path that crosses turns back into itself");
    }
}

#[test]
fn risc_os_names_the_filetypes_it_allocates_itself() {
    for (raw, name) in [
        (0xFFF, "Text"),
        (0xFFD, "Data"),
        (0xFF9, "Sprite"),
        (0xFFB, "BASIC"),
        (0xFEB, "Obey"),
        (0xFD6, "TaskExec"),
        (0xFD7, "TaskObey"),
        (0xAFF, "DrawFile"),
        (0xAAE, "OrUpgrd"),
    ] {
        assert_eq!(
            acorn::filetype_name(filetype(raw)),
            Some(name),
            "{raw:#05x}"
        );
    }
    for raw in [0x000, 0x695, 0xB60, 0xDDC, 0x9FF, 0xE00, 0xFDD] {
        assert_eq!(acorn::filetype_name(filetype(raw)), None, "{raw:#05x}");
    }
}

#[test]
fn a_filetype_is_twelve_bits() {
    assert_eq!(
        acorn::Filetype::new(0xFFF).map(acorn::Filetype::get),
        Some(0xFFF)
    );
    assert_eq!(acorn::Filetype::new(0), Some(filetype(0)));
    assert_eq!(acorn::Filetype::new(0x1000), None);
    assert_eq!(acorn::Filetype::new(u16::MAX), None);
    assert_eq!(acorn::Filetype::DATA.get(), 0xFFD);
}

#[test]
fn a_name_crosses_between_risc_os_and_tairix_with_dot_and_slash_and_the_spaces_exchanged() {
    let crossed: Vec<u8> = b"Read\xA0Me/txt"
        .iter()
        .map(|&b| acorn::crossed_name_byte(b))
        .collect();
    assert_eq!(crossed, b"Read Me.txt");
    for byte in 0..=u8::MAX {
        assert_eq!(
            acorn::crossed_name_byte(acorn::crossed_name_byte(byte)),
            byte,
            "the exchange is its own inverse"
        );
        if ![b'.', b'/', b' ', 0xA0].contains(&byte) {
            assert_eq!(acorn::crossed_name_byte(byte), byte);
        }
    }
}

#[test]
fn acorn_load_exec_decodes_typed_object() {
    // A Text file (&FFF) with a load/exec-encoded type + timestamp.
    // High 12 bits FFF (typed marker), filetype FFF, top centisecond byte 0x12.
    let load = 0xFFFF_FF12u32;
    let exec = 0x3456_789A;
    match acorn::decode_load_exec(load, exec) {
        acorn::LoadExec::Typed {
            filetype,
            centiseconds,
        } => {
            assert_eq!(filetype, self::filetype(0xFFF));
            assert_eq!(centiseconds, (0x12u64 << 32) | 0x3456_789A);
            let (rload, rexec) = acorn::encode_typed(filetype, centiseconds).expect("re-encode");
            assert_eq!((rload, rexec), (load, exec));
        }
        acorn::LoadExec::Untyped { .. } => panic!("expected typed"),
    }
}

#[test]
fn acorn_load_exec_keeps_untyped_addresses() {
    match acorn::decode_load_exec(0x8000_0000, 0x0000_8000) {
        acorn::LoadExec::Untyped { load, exec } => {
            assert_eq!(load, 0x8000_0000);
            assert_eq!(exec, 0x0000_8000);
        }
        acorn::LoadExec::Typed { .. } => panic!("expected untyped"),
    }
}

#[test]
fn acorn_addr_round_trips() {
    assert_eq!(&acorn::addr_to_value(0xDEAD_BEEF), b"deadbeef");
    assert_eq!(&acorn::addr_to_value(0), b"00000000");
    assert_eq!(&acorn::addr_to_value(u32::MAX), b"ffffffff");
    assert_eq!(
        acorn::addr_from_value(b"deadbeef").expect("dec"),
        0xDEAD_BEEF
    );
    assert_eq!(
        acorn::addr_from_value(b"short"),
        Err(MetadataError::NotRepresentable)
    );
}

#[test]
fn acorn_datestamp_round_trips_across_boundaries() {
    // A pre-1970 instant (1950) is still after the 1900 RISC OS epoch, so it
    // is representable.
    for time in [
        Time64::from_secs(-631_152_000),                         // ~1950
        Time64::from_secs(0),                                    // 1970 epoch
        Time64::from_secs(2_147_483_648),                        // just past the 2038 i32 boundary
        Time64::new(1_000_000_000, 250_000_000).expect("valid"), // .25s -> 25 centis
    ] {
        let centis = acorn::time64_to_centiseconds(time).expect("to centis");
        let back = acorn::centiseconds_to_time64(centis).expect("from centis");
        assert_eq!(back, time);
    }
}

#[test]
fn acorn_datestamp_fails_closed_out_of_range() {
    // Sub-centisecond precision cannot be represented.
    let sub = Time64::new(0, 1).expect("valid");
    assert_eq!(
        acorn::time64_to_centiseconds(sub),
        Err(MetadataError::TimestampOutOfRange)
    );
    // Before 1900 cannot be represented.
    let ancient = Time64::from_secs(-3_000_000_000);
    assert_eq!(
        acorn::time64_to_centiseconds(ancient),
        Err(MetadataError::TimestampOutOfRange)
    );
    // Far future beyond the 40-bit centisecond range.
    let far = Time64::from_secs(20_000_000_000);
    assert_eq!(
        acorn::time64_to_centiseconds(far),
        Err(MetadataError::TimestampOutOfRange)
    );
}

#[test]
fn a_shown_stamp_is_what_a_clock_reading_the_instant_stamps() {
    let at = |secs, nanos| Time64::new(secs, nanos).expect("valid");
    let exact = |time| acorn::time64_to_centiseconds(time).expect("exact");
    let first = -acorn::RISC_OS_EPOCH_TO_UNIX_SECS;
    for (time, shown, why) in [
        (
            at(1_700_000_000, 120_000_000),
            exact(at(1_700_000_000, 120_000_000)),
            "held: itself",
        ),
        (
            at(1_700_000_000, 129_999_999),
            exact(at(1_700_000_000, 120_000_000)),
            "its centisecond",
        ),
        (
            at(-631_152_000, 999_999_999),
            exact(at(-631_152_000, 990_000_000)),
            "never forward",
        ),
        (
            at(first, 5_000_000),
            0,
            "1900's first centisecond is the unset stamp",
        ),
        (at(first - 1, 999_999_999), 0, "before 1900: never set"),
        (
            Time64::from_secs(20_000_000_000),
            0,
            "past the count: never set",
        ),
    ] {
        assert_eq!(acorn::stamp_centiseconds(time), shown, "{why}");
    }
    let last = acorn::centiseconds_to_time64(acorn::CENTIS_LIMIT - 1).expect("the last");
    assert_eq!(
        acorn::stamp_centiseconds(at(last.secs(), last.subsec_nanos() + 9_999_999)),
        acorn::CENTIS_LIMIT - 1,
        "the count's last centisecond"
    );
}

// --- preset: amiga -------------------------------------------------------

#[test]
fn amiga_protection_round_trips() {
    assert_eq!(&amiga::protection_to_value(0b1000_0000), b"h-------");
    assert_eq!(&amiga::protection_to_value(0b0000_0001), b"-------d");
    assert_eq!(&amiga::protection_to_value(0xFF), b"hsparwed");
    for bits in [0u8, 1, 0x55, 0xAA, 0xFF] {
        let value = amiga::protection_to_value(bits);
        assert_eq!(amiga::protection_from_value(&value).expect("parse"), bits);
    }
    assert_eq!(
        amiga::protection_from_value(b"xxxxxxxx"),
        Err(MetadataError::NotRepresentable)
    );
}

#[test]
fn amiga_comment_is_length_bounded() {
    assert!(amiga::validate_comment(&[b'x'; amiga::MAX_COMMENT_LEN]).is_ok());
    assert_eq!(
        amiga::validate_comment(&[b'x'; amiga::MAX_COMMENT_LEN + 1]),
        Err(MetadataError::ValueTooLong)
    );
}

#[test]
fn an_amiga_datestamp_round_trips_through_time64() {
    // 1978-01-01 00:00:00, AmigaDOS's epoch.
    assert_eq!(
        amiga::datestamp_to_time64(0, 0, 0),
        Ok(Time64::from_secs(252_460_800))
    );
    // 2038-01-19 03:14:08, past the 32-bit Unix boundary: day 21933.
    let after_2038 = amiga::datestamp_to_time64(21_933, 3 * 60 + 14, 8 * 50 + 25).unwrap();
    assert_eq!(after_2038.secs(), 2_147_483_648);
    assert_eq!(after_2038.subsec_nanos(), 500_000_000);
    assert_eq!(
        amiga::time64_to_datestamp(after_2038),
        Ok((21_933, 194, 425))
    );
    let far = amiga::datestamp_to_time64(u32::MAX, 1439, 2999).unwrap();
    assert_eq!(amiga::time64_to_datestamp(far), Ok((u32::MAX, 1439, 2999)));
    for (mins, ticks) in [(1440, 0), (0, 3000)] {
        assert_eq!(
            amiga::datestamp_to_time64(0, mins, ticks),
            Err(MetadataError::NotRepresentable)
        );
    }
    // Before 1978 and finer than a tick are refused, never truncated.
    assert_eq!(
        amiga::time64_to_datestamp(Time64::from_secs(-1)),
        Err(MetadataError::TimestampOutOfRange)
    );
    assert_eq!(
        amiga::time64_to_datestamp(Time64::from_secs(252_460_799)),
        Err(MetadataError::TimestampOutOfRange)
    );
    let fine = Time64::new(300_000_000, 30_000_001).unwrap();
    assert_eq!(
        amiga::time64_to_datestamp(fine),
        Err(MetadataError::TimestampOutOfRange)
    );
    let ticked = amiga::to_tick(fine);
    assert_eq!(ticked.subsec_nanos(), 20_000_000);
    assert!(amiga::time64_to_datestamp(ticked).is_ok());
    let past_days = Time64::from_secs(252_460_800 + (i64::from(u32::MAX) + 1) * 86_400);
    assert_eq!(
        amiga::time64_to_datestamp(past_days),
        Err(MetadataError::TimestampOutOfRange)
    );
}

#[test]
fn an_amiga_object_carries_only_what_it_records() {
    let full = amiga::Object {
        protection: Some(0b0100_0000),
        comment: b"Startup",
    };
    assert_eq!(full.key(0), Some(amiga::PROTECTION_KEY));
    assert_eq!(full.key(1), Some(amiga::COMMENT_KEY));
    assert_eq!(full.key(2), None);
    assert_eq!(
        full.value(amiga::PROTECTION_KEY)
            .map(|v| v.as_bytes().to_vec()),
        Some(b"-s------".to_vec())
    );
    assert_eq!(
        full.value(amiga::COMMENT_KEY),
        Some(amiga::Value::Comment(b"Startup"))
    );
    assert_eq!(full.value(b"amiga.other"), None);
    let bare = amiga::Object {
        protection: None,
        comment: b"",
    };
    assert_eq!(bare.key(0), None);
    assert!(!bare.carries(amiga::COMMENT_KEY));
    assert_eq!(bare.value(amiga::PROTECTION_KEY), None);
    let commented = amiga::Object {
        protection: None,
        comment: b"note",
    };
    assert_eq!(commented.key(0), Some(amiga::COMMENT_KEY));
}

// --- preset: atari -------------------------------------------------------

#[test]
fn atari_attributes_reject_unknown_bits() {
    assert!(atari::validate_attributes(atari::ATTR_READ_ONLY | atari::ATTR_ARCHIVE).is_ok());
    assert_eq!(
        atari::validate_attributes(0x80),
        Err(MetadataError::NotRepresentable)
    );
}

#[test]
fn atari_datetime_round_trips() {
    // 1980-01-01 00:00:00 is the FAT epoch.
    let (date, time) = (0b0000_0000_0010_0001, 0);
    let t = atari::datetime_to_time64(date, time).expect("to time");
    assert_eq!(
        atari::time64_to_datetime(t).expect("from time"),
        (date, time)
    );

    // A concrete instant: 2023-05-27 14:06:30.
    let t2 = atari::datetime_to_time64(0b0101_0110_1011_1011, 0b0111_0000_1100_1111);
    let t2 = t2.expect("valid");
    let (d2, tm2) = atari::time64_to_datetime(t2).expect("round trip");
    assert_eq!(atari::datetime_to_time64(d2, tm2).expect("valid"), t2);
}

#[test]
fn atari_datetime_fails_closed() {
    // Odd (non-two-second) seconds cannot be represented.
    let odd = Time64::from_secs(atari_epoch_secs() + 1);
    assert_eq!(
        atari::time64_to_datetime(odd),
        Err(MetadataError::TimestampOutOfRange)
    );
    // Sub-second precision cannot be represented.
    let sub = Time64::new(atari_epoch_secs(), 1).expect("valid");
    assert_eq!(
        atari::time64_to_datetime(sub),
        Err(MetadataError::TimestampOutOfRange)
    );
    // Before 1980 cannot be represented.
    let before = Time64::from_secs(0);
    assert_eq!(
        atari::time64_to_datetime(before),
        Err(MetadataError::TimestampOutOfRange)
    );
    // An out-of-range packed month is rejected on decode.
    assert_eq!(
        atari::datetime_to_time64(0, 0),
        Err(MetadataError::NotRepresentable)
    );
    // A day its month lacks names no date, never the day it would run on to:
    // 2023-02-30 is not 2023-03-02.
    let (year, month, day) = (2023 - 1980, 2, 30);
    let february_30 = (year << 9) | (month << 5) | day;
    assert_eq!(
        atari::datetime_to_time64(february_30, 0),
        Err(MetadataError::NotRepresentable)
    );
}

// --- preset: mac ---------------------------------------------------------

#[test]
fn mac_ostype_is_four_bytes() {
    assert!(mac::validate_ostype(b"TEXT").is_ok());
    assert_eq!(
        mac::validate_ostype(b"TOOLONG"),
        Err(MetadataError::NotRepresentable)
    );
}

#[test]
fn mac_finderflags_round_trip() {
    let value = mac::finderflags_to_value(0x1234);
    assert_eq!(value, [0x12, 0x34]);
    assert_eq!(mac::finderflags_from_value(&value).expect("parse"), 0x1234);
    assert_eq!(
        mac::finderflags_from_value(b"x"),
        Err(MetadataError::NotRepresentable)
    );
}

#[test]
fn finder_information_carries_only_what_it_records() {
    let mut finder = mac::FinderInfo::default();
    assert_eq!(finder.key(0), None);
    assert_eq!(finder.set(b"mac.type", b"TEXT"), Ok(true));
    assert_eq!(finder.set(b"mac.finderflags", &[0x01, 0x00]), Ok(true));
    assert_eq!(
        finder.set(b"mac.type", b"TOOLONG"),
        Err(MetadataError::NotRepresentable)
    );
    assert_eq!(finder.set(b"acorn.filetype", b"fff"), Ok(false));
    let keys: Vec<&[u8]> = (0..).map_while(|index| finder.key(index)).collect();
    assert_eq!(keys, [&b"mac.type"[..], b"mac.finderflags"]);
    let mut out = [0u8; mac::FINDER_VALUE_MAX];
    assert_eq!(finder.value(b"mac.type", &mut out), Some(4));
    assert_eq!(&out, b"TEXT");
    assert_eq!(finder.value(b"mac.finderflags", &mut out), Some(2));
    assert_eq!(&out[..2], &[0x01, 0x00]);
    assert_eq!(
        finder.value(b"mac.creator", &mut out),
        None,
        "a zero code records none"
    );
    assert!(finder.clear(b"mac.type"));
    assert!(!finder.clear(b"mac.type"));
    assert!(!finder.clear(b"mac.creator"));
    assert_eq!(finder.key(0), Some(&b"mac.finderflags"[..]));
}

#[test]
fn acorn_attr_round_trips() {
    // A locked, publicly readable directory in canonical order.
    let attr = 0b0010_1101; // R, L, D, r
    let (value, len) = acorn::attr_to_value(attr).expect("encode");
    assert_eq!(&value[..len], b"RLD/r");
    assert_eq!(acorn::attr_from_value(&value[..len]).expect("parse"), attr);
    // Letters parse in any order; duplicates and unknowns fail closed.
    assert_eq!(acorn::attr_from_value(b"DLR/r").expect("parse"), attr);
    assert_eq!(
        acorn::attr_from_value(b"RR/"),
        Err(MetadataError::NotRepresentable)
    );
    assert_eq!(
        acorn::attr_from_value(b"Q/"),
        Err(MetadataError::NotRepresentable)
    );
    assert_eq!(
        acorn::attr_from_value(b"RW"),
        Err(MetadataError::NotRepresentable)
    );
    assert_eq!(
        acorn::attr_from_value(b"R/w/e"),
        Err(MetadataError::NotRepresentable)
    );
    // Every defined bit survives the round trip.
    let (value, len) = acorn::attr_to_value(acorn::ATTR_BITS).expect("encode");
    assert_eq!(&value[..len], b"RWLDEP/rwe");
    assert_eq!(
        acorn::attr_from_value(&value[..len]).expect("parse"),
        acorn::ATTR_BITS
    );
    // Bits outside the defined set are not representable.
    assert_eq!(
        acorn::attr_to_value(0x0200),
        Err(MetadataError::NotRepresentable)
    );
}

#[test]
fn acorn_datestamp_round_trips() {
    let stamp = 0x0000_A1B2_C3D4_u64;
    let value = acorn::datestamp_to_value(stamp).expect("encode");
    assert_eq!(&value, b"00a1b2c3d4");
    assert_eq!(acorn::datestamp_to_value(0), Ok(*b"0000000000"));
    assert_eq!(acorn::datestamp_to_value((1 << 40) - 1), Ok(*b"ffffffffff"));
    assert_eq!(acorn::datestamp_from_value(&value).expect("parse"), stamp);
    // The stamp is 40 bits, the value exactly ten hex digits.
    assert_eq!(
        acorn::datestamp_to_value(1 << 40),
        Err(MetadataError::NotRepresentable)
    );
    assert_eq!(
        acorn::datestamp_from_value(b"123"),
        Err(MetadataError::NotRepresentable)
    );
    assert_eq!(
        acorn::datestamp_from_value(b"00a1b2c3dg"),
        Err(MetadataError::NotRepresentable)
    );
}

// --- value display and the assignment grammar ----------------------------

#[test]
fn a_text_value_reads_as_itself_and_round_trips_a_typed_line() {
    assert_eq!(attr::text_value(b"Hello, world"), Some("Hello, world"));
    assert_eq!(attr::display_value(b"Hello, world"), "Hello, world");
    // Empty is text: a stored attribute may legitimately hold no bytes.
    assert_eq!(attr::text_value(b""), Some(""));
    assert_eq!(attr::display_value(b""), "");
    // Non-ASCII UTF-8 is still text.
    assert_eq!(attr::text_value("café".as_bytes()), Some("café"));
}

#[test]
fn a_value_a_surface_could_not_show_is_escaped_and_never_offered_back() {
    // A control byte inside otherwise valid UTF-8: an escape sequence on a
    // terminal and nothing at all in a glyph run.
    assert_eq!(attr::text_value(b"a\x1b[31mb"), None);
    assert_eq!(attr::display_value(b"a\x1b[31mb"), "a\\x1b[31mb");

    // Bytes that are not UTF-8 at all.
    assert_eq!(attr::text_value(&[0xff, 0xfe]), None);
    assert_eq!(attr::display_value(&[0xff, 0xfe]), "\\xff\\xfe");

    // A packed foreign-metadata field: printable bytes kept, the rest escaped.
    assert_eq!(attr::display_value(b"FFF\x00\x00"), "FFF\\x00\\x00");
    assert_eq!(attr::display_value(b"\n"), "\\x0a");
}

#[test]
fn an_assignment_names_a_validated_key_and_takes_its_value_as_typed() {
    let (key, value) = attr::parse_assignment("user.note = hello").expect("a well-formed line");
    assert_eq!(key.as_bytes(), b"user.note");
    assert_eq!(key.namespace(), Namespace::User);
    assert_eq!(value, "hello");

    // The split is at the first `=`; a value may hold more.
    let (key, value) = attr::parse_assignment("user.expr=a=b").expect("a well-formed line");
    assert_eq!(key.as_bytes(), b"user.expr");
    assert_eq!(value, "a=b");

    // An empty value is a legitimate assignment, not a malformed line.
    let (_, value) = attr::parse_assignment("user.note=").expect("a well-formed line");
    assert_eq!(value, "");

    // Exactly one space after the separator is the separator's; anything
    // further is the value's own.
    let (_, value) = attr::parse_assignment("user.note =  padded ").expect("a well-formed line");
    assert_eq!(value, " padded ");
}

#[test]
fn an_assignment_fails_closed_on_a_key_the_kernel_would_refuse() {
    assert_eq!(
        attr::parse_assignment("no separator"),
        Err(MetadataError::MalformedKey)
    );
    assert_eq!(
        attr::parse_assignment("=value"),
        Err(MetadataError::MalformedKey)
    );
    assert_eq!(
        attr::parse_assignment("nodot=value"),
        Err(MetadataError::MalformedKey)
    );
    assert_eq!(
        attr::parse_assignment("nosuch.thing=value"),
        Err(MetadataError::UnknownNamespace)
    );
    // A privileged namespace parses — the *kernel* is what refuses the write,
    // and a surface that pre-judged it would be a second policy.
    let (key, _) = attr::parse_assignment("system.thing=v").expect("a well-formed key");
    assert_eq!(key.access(), NamespaceAccess::Privileged);
}

// --- helpers -------------------------------------------------------------

fn atari_epoch_secs() -> i64 {
    // 1980-01-01 00:00:00 UTC as a whole-second, even Unix timestamp.
    atari::datetime_to_time64(0b0000_0000_0010_0001, 0)
        .expect("epoch")
        .secs()
}

fn format_index(i: usize) -> alloc::string::String {
    use alloc::string::ToString;
    i.to_string()
}

#[test]
fn filecore_keeps_public_access_in_bits_four_and_five() {
    // RISC OS PRM vol. 2 ch. 28: R, W, L, D, then public read and write.
    let on_disc = 0b0011_0101;
    let attr = acorn::attr_from_filecore(on_disc);
    let (value, len) = acorn::attr_to_value(attr).expect("encode");
    assert_eq!(&value[..len], b"RL/rw");
    assert_eq!(acorn::attr_to_filecore(attr), on_disc);
    // Its reserved bits carry nothing, and a canonical bit it has no place
    // for is not stored.
    assert_eq!(acorn::attr_from_filecore(0b1100_0000), 0);
    assert_eq!(
        acorn::attr_to_filecore(acorn::ATTR_EXECUTE_ONLY | acorn::ATTR_PRIVATE),
        0
    );
    for byte in 0u8..=0b0011_1111 {
        assert_eq!(
            acorn::attr_to_filecore(acorn::attr_from_filecore(byte)),
            byte,
            "every defined bit round-trips"
        );
    }
    assert_eq!(
        acorn::attr_from_filecore(0xFF) & !acorn::FILECORE_ATTR_BITS,
        0
    );
}

#[test]
fn a_typed_object_carries_every_acorn_key_and_an_untyped_one_only_its_words() {
    let (load, exec) = acorn::encode_typed(filetype(0xFFF), 0x12_3456_789A).expect("typed");
    let typed = acorn::Object {
        load,
        exec,
        attr: acorn::ATTR_OWNER_READ | acorn::ATTR_PUBLIC_READ,
    };
    let keys: Vec<_> = (0..).map_while(|index| typed.key(index)).collect();
    assert_eq!(keys, acorn::KEYS);
    let mut out = [0u8; acorn::ATTR_VALUE_MAX];
    let mut value = |object: &acorn::Object, key: &[u8]| {
        object
            .value(key, &mut out)
            .expect("representable")
            .map(|len| out[..len].to_vec())
    };
    assert_eq!(
        value(&typed, acorn::FILETYPE_KEY).as_deref(),
        Some(&b"fff"[..])
    );
    assert_eq!(
        value(&typed, b"acorn.datestamp").as_deref(),
        Some(&b"123456789a"[..])
    );
    assert_eq!(value(&typed, b"acorn.attr").as_deref(), Some(&b"R/r"[..]));

    let untyped = acorn::Object {
        load: 0x8000,
        exec: 0x8004,
        attr: 0,
    };
    let keys: Vec<_> = (0..).map_while(|index| untyped.key(index)).collect();
    assert_eq!(keys, acorn::KEYS[..3]);
    assert_eq!(
        value(&untyped, b"acorn.loadaddr").as_deref(),
        Some(&b"00008000"[..])
    );
    assert_eq!(value(&untyped, b"acorn.filetype"), None);
    assert_eq!(value(&untyped, b"mac.type"), None);
}

#[test]
fn an_attribute_outside_the_canonical_bits_is_not_rendered() {
    let object = acorn::Object {
        load: 0,
        exec: 0,
        attr: 0x8000,
    };
    let mut out = [0u8; acorn::ATTR_VALUE_MAX];
    assert_eq!(
        object.value(b"acorn.attr", &mut out),
        Err(MetadataError::NotRepresentable)
    );
}

#[test]
fn fileswitch_attributes_map_by_meaning_not_by_position() {
    // RISC OS PRM vol. 2 ch. 27: R, W, owner execute-only, L, public read,
    // public write.
    let attr = acorn::attr_from_fileswitch(0b0011_1111);
    let (value, len) = acorn::attr_to_value(attr).expect("encode");
    assert_eq!(&value[..len], b"RWLE/rw");
    assert_eq!(
        acorn::attr_from_fileswitch(1 << 3),
        acorn::ATTR_LOCKED,
        "locked is bit 3 here, where FileCore keeps the directory bit"
    );
    assert_eq!(acorn::attr_from_fileswitch(0b1100_0000), 0, "reserved bits");
}

#[test]
fn risc_os_latin_1_spells_every_byte_one_way_and_back() {
    for byte in 0..=u8::MAX {
        match acorn::latin1_char(byte) {
            Some(ch) => assert_eq!(acorn::latin1_byte(ch), Some(byte), "{byte:#04x}"),
            None => assert!(
                byte < 0x20 || byte == 0x7F || matches!(byte, 0x83 | 0x84 | 0x87..=0x8B),
                "{byte:#04x}"
            ),
        }
    }
    assert_eq!(acorn::latin1_char(0x80), Some('\u{20AC}'));
    assert_eq!(acorn::latin1_char(0xA0), Some('\u{00A0}'));
    assert_eq!(acorn::latin1_char(0xE9), Some('\u{00E9}'));
    assert_eq!(acorn::latin1_byte('\u{FB02}'), Some(0x9F));
    for unspelt in ['\u{0080}', '\u{0100}', '\u{263A}', '\n'] {
        assert_eq!(acorn::latin1_byte(unspelt), None, "{unspelt:?}");
    }
}

#[test]
fn a_host_name_answers_to_its_risc_os_leaf_exactly_before_ignoring_case() {
    let found = |names: &[&str], leaf: &[u8]| acorn::host_name_index(names.iter().copied(), leaf);
    assert_eq!(
        found(&["!RUN", "!Run"], b"!Run"),
        Ok(Some(1)),
        "exact first"
    );
    assert_eq!(
        found(&["!run,feb"], b"!Run"),
        Ok(Some(0)),
        "its suffix taken off"
    );
    assert_eq!(found(&["!Runner"], b"!Run"), Ok(None));
    assert_eq!(
        found(&["", ".", "!Run"], b"!Run"),
        Ok(Some(2)),
        "unlisted names pass"
    );
    assert_eq!(
        found(&["!run", "!RUN,feb"], b"!Run"),
        Err(acorn::Ambiguous),
        "two alike ignoring case"
    );
    assert_eq!(
        found(&["!Boot,feb", "!BOOT", "!boot"], b"!Boot"),
        Ok(Some(0)),
        "an exact one wins however many are alike but for case"
    );
    assert_eq!(
        found(&["!Run", "!Run,feb"], b"!Run"),
        Err(acorn::Ambiguous),
        "two alike exactly"
    );
    assert_eq!(
        acorn::listed_as("Letter,fff").map(|leaf| leaf.as_bytes().to_vec()),
        Some(b"Letter".to_vec())
    );
}
