//! Unit tests for the shares document engine.

extern crate std;

use std::format;
use std::string::String;
use std::vec::Vec;

use super::*;

fn err(text: &str) -> (Option<usize>, ConfigError) {
    let refused = SharesConfig::parse(text).expect_err("refused");
    (refused.line, refused.kind)
}

const PHOTOS: &str = "\
share.photos.name Family Photos
share.photos.path /Users/alice/Pictures
share.photos.user.1001 ro
share.photos.group.100 rw
share.photos.others none
share.music.name Music
share.music.path /Storage/Backup/Music
";

#[test]
fn a_document_round_trips_through_its_canonical_render() {
    let config = SharesConfig::parse(PHOTOS).expect("parses");
    assert_eq!(config.shares().len(), 2);
    let photos = config.share("photos").expect("declared");
    assert_eq!(photos.name(), "Family Photos");
    assert_eq!(photos.path(), "/Users/alice/Pictures");
    assert_eq!(photos.users(), &[(1001, Access::ReadOnly)]);
    assert_eq!(photos.groups(), &[(100, Access::ReadWrite)]);
    assert_eq!(photos.others(), Some(Access::None));
    let rendered = config.render();
    assert!(rendered.contains("share.photos.name Family Photos\n"));
    assert_eq!(SharesConfig::parse(&rendered), Ok(config.clone()));
    assert_eq!(
        SharesConfig::parse(&rendered).map(|c| c.render()),
        Ok(rendered)
    );
    assert_eq!(SharesConfig::parse(""), Ok(SharesConfig::default()));
}

#[test]
fn a_name_or_folder_holding_what_the_grammar_cuts_is_stored_escaped() {
    let mut draft = SharesConfig::default().edit();
    for (key, value) in [
        (ShareKey::Name, " C# 100% "),
        (ShareKey::Path, "/Users/ada/C# notes/50% off "),
    ] {
        draft.set("code", key, value).expect("accepted");
    }
    let config = draft.commit().expect("whole");
    let rendered = config.render();
    assert!(
        rendered.contains("share.code.name %20C%23 100%25%20\n"),
        "{rendered}"
    );
    assert!(
        rendered.contains("share.code.path /Users/ada/C%23 notes/50%25 off%20\n"),
        "{rendered}"
    );
    let read = SharesConfig::parse(&rendered).expect("parses");
    assert_eq!(read.share("code").map(Share::name), Some(" C# 100% "));
    assert_eq!(
        read.value("code", ShareKey::Path).as_deref(),
        Some("/Users/ada/C# notes/50% off ")
    );
    // Only the one spelling the render writes is read back.
    for (path, why) in [
        ("/Users/a%41", "an escape of a character never escaped"),
        ("/Users/a%2a", "a lower-case escape"),
        ("/Users/a%2", "a cut escape"),
        ("/Users/a%ZZ", "not hex"),
        ("/Users/a%C3", "not UTF-8"),
    ] {
        let text = format!("share.x.name X\nshare.x.path {path}\n");
        assert_eq!(err(&text), (Some(2), ConfigError::InvalidValue), "{why}");
    }
}

#[test]
fn every_refusal_is_raised_at_its_line_or_for_the_whole_document() {
    let named = |rest: &str| format!("share.a.name A\nshare.a.path /Users/a\n{rest}\n");
    assert_eq!(
        err(&named("other.a.name B")),
        (Some(3), ConfigError::UnknownKey)
    );
    assert_eq!(
        err(&named("share.a.colour red")),
        (Some(3), ConfigError::UnknownKey)
    );
    assert_eq!(err(&named("share.a")), (Some(3), ConfigError::UnknownKey));
    assert_eq!(
        err(&named("share.A.name B")),
        (Some(3), ConfigError::InvalidShareId)
    );
    assert_eq!(
        err(&named("share.-a.name B")),
        (Some(3), ConfigError::InvalidShareId)
    );
    assert_eq!(
        err(&named("share.a.others all")),
        (Some(3), ConfigError::InvalidValue)
    );
    assert_eq!(
        err(&named("share.a.user.01 rw")),
        (Some(3), ConfigError::UnknownKey)
    );
    assert_eq!(
        err(&named("share.a.user.4294967296 rw")),
        (Some(3), ConfigError::UnknownKey)
    );
    assert_eq!(
        err(&named("share.a.others")),
        (Some(3), ConfigError::InvalidValue)
    );
    assert_eq!(
        err(&named("share.a.name A2")),
        (Some(3), ConfigError::DuplicateKey)
    );
    assert_eq!(
        err(&named("share.a.user.7 rw\nshare.a.user.7 ro")),
        (Some(4), ConfigError::DuplicateKey)
    );
    assert_eq!(
        err("share.a.name A\n"),
        (None, ConfigError::IncompleteShare)
    );
    assert_eq!(
        err("share.a.path /Users/a\n"),
        (None, ConfigError::IncompleteShare)
    );
    assert_eq!(
        err(&named("share.b.name a\nshare.b.path /Users/b")),
        (None, ConfigError::DuplicateName),
        "names one ignoring case"
    );
    assert_eq!(
        err(&"#".repeat(MAX_CONFIG_LEN + 1)),
        (None, ConfigError::TooLong)
    );
    let mut many = String::new();
    for share in 0..=MAX_SHARES {
        use core::fmt::Write as _;
        writeln!(
            many,
            "share.s{share}.name S{share}\nshare.s{share}.path /Users/s"
        )
        .expect("fits");
    }
    assert_eq!(
        err(&many),
        (Some(2 * MAX_SHARES + 1), ConfigError::TooManyShares)
    );
}

#[test]
fn a_share_lies_one_level_or_more_beneath_users_or_storage() {
    for path in [
        "/Users/ada",
        "/Users/ada/Public",
        "/Storage/Backup",
        "/Storage/Backup/a b",
    ] {
        assert!(valid_share_path(path), "{path}");
    }
    for path in [
        "/Users",
        "/Users/",
        "/Storage",
        "/Storage/",
        "/System/Settings",
        "/",
        "Users/ada",
        "/Users/ada/",
        "/Users//ada",
        "/Users/./ada",
        "/Users/ada/..",
        "/Users/../System",
        "/Users/ada\u{7}",
        "/UsersX/ada",
    ] {
        assert!(!valid_share_path(path), "{path}");
    }
    let long = format!("/Users/{}", "a".repeat(FS_PATH_MAX));
    assert!(!valid_share_path(&long));
}

#[test]
fn a_share_name_is_what_an_smb_client_can_name() {
    for name in ["Music", "Family Photos", "C# & co.", "Ünïcode", "😀"] {
        assert!(valid_share_name(name), "{name}");
    }
    for name in [
        "",
        "IPC$",
        "a/b",
        "a\\b",
        "a:b",
        "a*",
        "a?",
        "a\"",
        "a<",
        "a>",
        "a|",
        "tab\there",
    ] {
        assert!(!valid_share_name(name), "{name:?}");
    }
    assert!(valid_share_name(&"a".repeat(MAX_SHARE_NAME_UNITS)));
    assert!(!valid_share_name(&"a".repeat(MAX_SHARE_NAME_UNITS + 1)));
    assert!(
        !valid_share_name(&"😀".repeat(MAX_SHARE_NAME_UNITS / 2 + 1)),
        "counted in UTF-16 units"
    );
}

#[test]
fn an_accounts_own_entry_then_its_best_group_then_everyone_else_decides() {
    let config = SharesConfig::parse(PHOTOS).expect("parses");
    let photos = config.share("photos").expect("declared");
    assert_eq!(
        photos.access(1001, [100]),
        Access::ReadOnly,
        "its own entry wins"
    );
    assert_eq!(
        photos.access(1002, [7, 100]),
        Access::ReadWrite,
        "its best group"
    );
    assert_eq!(photos.access(1003, [7]), Access::None, "everyone else");
    let music = config.share("music").expect("declared");
    assert_eq!(
        music.access(1001, [100]),
        Access::None,
        "no access unless said"
    );
    let mut draft = config.edit();
    draft
        .set("music", ShareKey::Group(7), "ro")
        .expect("accepted");
    draft
        .set("music", ShareKey::Group(8), "rw")
        .expect("accepted");
    let music = draft.commit().expect("whole");
    let music = music.share("music").expect("declared");
    assert_eq!(music.access(1001, [7, 8]), Access::ReadWrite);
    assert_eq!(music.access(1001, [7]), Access::ReadOnly);
}

#[test]
fn a_share_is_found_by_its_name_ignoring_case() {
    let config = SharesConfig::parse(PHOTOS).expect("parses");
    assert_eq!(
        config.share_named("FAMILY photos").map(Share::id),
        Some("photos")
    );
    assert_eq!(config.share_named("Family"), None);
}

#[test]
fn a_draft_applies_whole_or_not_at_all() {
    let config = SharesConfig::parse(PHOTOS).expect("parses");
    let mut draft = config.edit();
    // A new share is incomplete until both its name and folder are set.
    draft
        .apply("docs", ShareKey::Name, "Documents")
        .expect("accepted");
    assert_eq!(draft.clone().commit(), Err(ConfigError::IncompleteShare));
    draft
        .apply("docs", ShareKey::Path, "/Users/ada/Documents")
        .expect("accepted");
    let added = draft.commit().expect("whole");
    assert_eq!(added.shares().len(), 3);

    // Clearing every key removes a share; the empty value clears one key.
    let mut draft = added.edit();
    for key in [ShareKey::Name, ShareKey::Path] {
        draft.apply("docs", key, "").expect("cleared");
    }
    let removed = draft.commit().expect("whole");
    assert_eq!(removed, config);

    // A refused value leaves the draft, and a new share, as they were.
    let mut draft = config.edit();
    assert_eq!(
        draft.set("new", ShareKey::Path, "/System"),
        Err(ConfigError::InvalidValue)
    );
    assert_eq!(draft.commit(), Ok(config.clone()));
    let mut draft = config.edit();
    draft
        .set("photos", ShareKey::Name, "music")
        .expect("a valid name");
    assert_eq!(draft.commit(), Err(ConfigError::DuplicateName));
}

#[test]
fn a_draft_past_the_document_bound_is_refused_rather_than_written() {
    let mut draft = SharesConfig::default().edit();
    let mut refused = None;
    'fill: for share in 0..MAX_SHARES {
        let id = format!("s{share}");
        draft
            .set(&id, ShareKey::Name, &format!("Share {share}"))
            .expect("ok");
        draft.set(&id, ShareKey::Path, "/Users/a").expect("ok");
        for uid in 0..200u32 {
            if let Err(error) = draft.set(&id, ShareKey::User(1000 + uid), "rw") {
                refused = Some(error);
                break 'fill;
            }
        }
    }
    assert_eq!(
        refused, None,
        "entries are bounded by the document, not each key"
    );
    assert_eq!(draft.commit(), Err(ConfigError::TooLong));
}

#[test]
fn a_setting_name_splits_into_its_share_and_key() {
    assert_eq!(
        resolve_name("share.photos.name"),
        Ok(("photos", ShareKey::Name))
    );
    assert_eq!(
        resolve_name("share.p-1.user.1001"),
        Ok(("p-1", ShareKey::User(1001)))
    );
    assert_eq!(
        resolve_name("share.p.group.0"),
        Ok(("p", ShareKey::Group(0)))
    );
    assert_eq!(resolve_name("share.p.others"), Ok(("p", ShareKey::Others)));
    assert_eq!(resolve_name("wan.mtu"), Err(ConfigError::UnknownKey));
    assert_eq!(resolve_name("share.photos"), Err(ConfigError::UnknownKey));
    assert_eq!(
        resolve_name("share.Photos.name"),
        Err(ConfigError::InvalidShareId)
    );
    let too_long = format!("share.{}.name", "a".repeat(MAX_SHARE_ID_LEN + 1));
    assert_eq!(resolve_name(&too_long), Err(ConfigError::InvalidShareId));
}

#[test]
fn every_setting_name_a_share_can_hold_is_spelled_and_read_back() {
    let id = "a".repeat(MAX_SHARE_ID_LEN);
    let mut buf = [0u8; MAX_KEY_LEN];
    let widest = ShareKey::Group(u32::MAX).setting_name(&id, &mut buf);
    assert_eq!(
        widest.len(),
        MAX_KEY_LEN,
        "the widest name fills the bound exactly"
    );
    let keys: Vec<ShareKey> = [
        ShareKey::Name,
        ShareKey::Path,
        ShareKey::User(0),
        ShareKey::Group(4_294_967_295),
        ShareKey::Others,
    ]
    .into();
    for key in keys {
        let mut buf = [0u8; MAX_KEY_LEN];
        let name = String::from(key.setting_name("p-1", &mut buf));
        assert_eq!(resolve_name(&name), Ok(("p-1", key)), "{name}");
    }
}

#[test]
fn a_shares_settings_are_listed_unescaped_in_render_order() {
    let config = SharesConfig::parse(PHOTOS).expect("parses");
    let settings: Vec<(ShareKey, String)> = config
        .share("photos")
        .expect("declared")
        .settings()
        .collect();
    assert_eq!(
        settings,
        [
            (ShareKey::Name, String::from("Family Photos")),
            (ShareKey::Path, String::from("/Users/alice/Pictures")),
            (ShareKey::User(1001), String::from("ro")),
            (ShareKey::Group(100), String::from("rw")),
            (ShareKey::Others, String::from("none")),
        ]
    );
}
