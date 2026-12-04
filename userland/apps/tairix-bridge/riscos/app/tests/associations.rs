//! The bundle's manifest claims what RISC OS runs and every RISC OS filetype
//! nothing native opens, through the one media-type registry, so Open With, a
//! double-click and a drop offer the Bridge exactly that.

use tairix_browse::media::{media_for_name, MediaType};

/// The manifest's associations, each a registered media type.
fn associations() -> Vec<MediaType> {
    let manifest = include_str!("../AppInfo.toml");
    let start = manifest
        .find("associations = [")
        .expect("the manifest associates media");
    let list = &manifest[start..];
    let list = &list[list.find('[').expect("a list")..=list.find(']').expect("its end")];
    list.split(['[', ']', ','])
        .map(|item| item.trim().trim_matches('"'))
        .filter(|item| !item.is_empty())
        .map(|mime| {
            MediaType::from_media_str(mime)
                .unwrap_or_else(|| panic!("{mime} is a registered media type"))
        })
        .collect()
}

#[test]
fn every_type_risc_os_runs_itself_is_claimed() {
    let claimed = associations();
    for media in [
        MediaType::RiscOsApplication,
        MediaType::RiscOsAbsolute,
        MediaType::RiscOsUtility,
        MediaType::RiscOsModule,
        MediaType::RiscOsBasic,
        MediaType::RiscOsObey,
        MediaType::RiscOsDesktop,
        MediaType::RiscOsCommand,
    ] {
        assert!(claimed.contains(&media), "{media:?}");
    }
    for name in ["Boot,feb", "Task,fd7", "Exec,fd6", "Keys,ffe"] {
        let media = media_for_name(name).expect("a RISC OS type");
        assert!(claimed.contains(&media), "{name} runs as RISC OS runs it");
    }
}

#[test]
fn a_filetype_nothing_native_opens_is_claimed_as_a_risc_os_document() {
    let claimed = associations();
    assert!(claimed.contains(&MediaType::RiscOsDocument));
    let media = media_for_name("Diagram,1c9").expect("a RISC OS filetype");
    assert_eq!(media, MediaType::RiscOsDocument);
}
