//! Unit tests for picturing a RISC OS application by its own sprite.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;

use tairix_abi::fs::{DocumentStamp, FileId};
use tairix_abi::time::Time64;
use tairix_geometry::Rect;

use super::{
    application_picture, boot_claims, boot_sprite_files, is_application_path, BootClaims,
    SpriteNames, MAX_APPLICATION_PICTURE_BYTES, MAX_APPLICATION_SPRITES_BYTES, MAX_BOOT_BYTES,
    MAX_CLAIMS, MAX_SPRITE_FILES,
};
use crate::artwork::{ArtworkRasteriser, ArtworkReader};
use crate::picture::Fitted;
use crate::thumbnail::ArtworkDocument;

const APP: &str = "/Storage/disc/Apps/!Edit";
const SIDE: u32 = 4;

fn files(boot: &str) -> Vec<String> {
    boot_sprite_files(boot.as_bytes())
}

fn types(raw: &[u16]) -> Vec<tairix_fsmeta::preset::acorn::Filetype> {
    raw.iter()
        .map(|&raw| tairix_fsmeta::preset::acorn::Filetype::new(raw).expect("a filetype"))
        .collect()
}

#[test]
fn the_run_types_a_boot_file_sets_are_its_claims_each_once() {
    let claims = boot_claims(
        b"Set Edit$Dir <Obey$Dir>\n\
          Set Alias$@RunType_FFF /<Edit$Dir>.!Run %%*0\n\
          set alias$@runtype_feb /<Edit$Dir>.!Run %%*0\n\
          Set Alias$@RunType_FFF /<Edit$Dir>.!Run %%*0\n\
          Set File$Type_FFF Text\n\
          IconSprites <Edit$Dir>.!Sprites\n",
    );
    assert_eq!(
        claims,
        Ok(BootClaims {
            filetypes: types(&[0xFFF, 0xFEB]),
            resource: false,
        })
    );
}

#[test]
fn an_unset_run_type_is_no_claim_and_a_bad_filetype_none_at_all() {
    let claims = boot_claims(
        b"Set Alias$@RunType_FFD x\nUnset Alias$@RunType_FFD\n\
          Set Alias$@RunType_XYZ x\nSet Alias$@RunType_1000 x\nSet Alias$@RunType_ff8 x\n",
    )
    .unwrap();
    assert_eq!(claims.filetypes, types(&[0xFF8]));
}

#[test]
fn a_resource_sets_the_system_or_font_path_however_it_is_guarded() {
    let fonts = boot_claims(b"If \"<Font$Path>\" = \"\" Then Set Font$Path <Obey$Dir>.\n");
    assert!(fonts.unwrap().resource);
    let system = boot_claims(b"SetMacro System$Path <Obey$Dir>.\n");
    assert!(system.unwrap().resource);
    assert!(
        !boot_claims(b"Set Edit$Path <Obey$Dir>.\n")
            .unwrap()
            .resource
    );
}

#[test]
fn many_claims_neither_crowd_out_other_variables_nor_pass_the_bound() {
    let mut boot = String::new();
    for filetype in 0..0x40 {
        let _ = writeln!(boot, "Set Alias$@RunType_{filetype:03X} x");
        let _ = writeln!(boot, "Set File$Type_{filetype:03X} T{filetype}");
    }
    boot.push_str("Set Font$Path <Obey$Dir>.\n");
    let claims = boot_claims(boot.as_bytes()).unwrap();
    assert_eq!(claims.filetypes.len(), MAX_CLAIMS);
    assert_eq!(claims.filetypes[0].get(), 0);
    assert!(claims.resource, "read to the end");
}

#[test]
fn an_overlong_or_binary_boot_file_claims_nothing() {
    let long = "Set Alias$@RunType_FFF x\n".repeat(MAX_BOOT_BYTES / 20);
    assert_eq!(boot_claims(long.as_bytes()), Ok(BootClaims::default()));
    assert_eq!(
        boot_claims(b"Set Alias$@RunType_FFF x\n\x01"),
        Ok(BootClaims::default())
    );
}

#[test]
fn an_application_is_shown_by_its_name_large_and_behind_sm_small() {
    let names = SpriteNames::of("!Edit").expect("a sprite name");
    assert_eq!(names.large(), b"!edit");
    assert_eq!(names.small(), b"sm!edit");
    let long = SpriteNames::of("!StrongHelpPlus").expect("cut to a sprite name");
    assert_eq!(long.large(), b"!stronghelpp");
    assert_eq!(long.small(), b"sm!stronghel");
    assert_eq!(SpriteNames::of(""), None);
}

/// A name is the one RISC OS spells: a space its hard space, a dot its slash,
/// and any other character its own byte, cut by the byte. One RISC OS could
/// not write names no sprite.
#[test]
fn an_application_s_sprites_are_called_what_risc_os_spells_it() {
    let of = |name: &str| {
        let names = SpriteNames::of(name)?;
        Some((names.large().to_vec(), names.small().to_vec()))
    };
    for (name, large, small) in [
        ("!Burn 'Out", &b"!burn\xA0'out"[..], &b"sm!burn\xA0'out"[..]),
        ("!My.App", b"!my/app", b"sm!my/app"),
        ("!Käse", b"!k\xE4se", b"sm!k\xE4se"),
        ("!Élan", b"!\xC9lan", b"sm!\xC9lan"),
        (
            "!äöüäöüäöüäöü",
            b"!\xE4\xF6\xFC\xE4\xF6\xFC\xE4\xF6\xFC\xE4\xF6",
            b"sm!\xE4\xF6\xFC\xE4\xF6\xFC\xE4\xF6\xFC",
        ),
    ] {
        assert_eq!(of(name), Some((large.to_vec(), small.to_vec())), "{name}");
    }
    for name in ["!日本", "!R&D", "!a\u{A0}b", "!a\u{7}b"] {
        assert_eq!(of(name), None, "{name:?}");
    }
}

#[test]
fn icon_sprites_names_a_file_inside_the_application() {
    assert_eq!(files("IconSprites <Obey$Dir>.!Sprites"), ["!Sprites"]);
    assert_eq!(
        files("  **iconsprites   <obey$dir>.Themes.!Sprites  \r\n"),
        ["Themes/!Sprites"]
    );
    assert_eq!(
        files("%IconSprites <Obey$Dir>.Res/ources.!Sprites"),
        ["Res.ources/!Sprites"],
        "a slash in a RISC OS name is a dot here"
    );
    let spelt = |boot: &[u8]| boot_sprite_files(boot);
    assert_eq!(
        spelt(b"IconSprites <Obey$Dir>.Big\xA0Icons.K\xE4se"),
        ["Big Icons/Käse"],
        "each name as TAIRiX spells it"
    );
    assert_eq!(
        spelt(b"IconSprites <Obey$Dir>.K\xE4se\nIconSprites <Obey$Dir>.K\xC4SE"),
        ["Käse"],
        "alike but for case, as RISC OS folds it"
    );
}

#[test]
fn the_variables_a_boot_file_sets_are_read_as_risc_os_reads_them() {
    let boot = "| !Boot file for !Edit\n\
                Set Edit$Dir <Obey$Dir>\n\
                IconSprites <Edit$Dir>.!Sprites\n";
    assert_eq!(files(boot), ["!Sprites"]);
    let idiom = "If \"<Edit$Dir>\"=\"\" Then Set Edit$Dir <Obey$Dir>\n\
                 IconSprites <Edit$Dir>.Icons";
    assert_eq!(files(idiom), ["Icons"]);
    let macro_ = "SetMacro Here <Obey$Dir>\nIconSprites <Here>.!Sprites";
    assert_eq!(files(macro_), ["!Sprites"]);
    let path = "Set Edit$Path <Obey$Dir>.,<Obey$Dir>.Resources.\nIconSprites Edit:!Sprites";
    assert_eq!(files(path), ["!Sprites", "Resources/!Sprites"]);
    let unset = "Set Here <Obey$Dir>\nUnset Here\nIconSprites <Here>.!Sprites";
    assert!(
        files(unset).is_empty(),
        "an unset variable expands to nothing"
    );
}

#[test]
fn an_if_takes_the_branch_its_comparison_chooses_and_no_other() {
    let chosen = "Set Mode wide\n\
                  If \"<Mode>\"=\"wide\" Then IconSprites <Obey$Dir>.Wide Else IconSprites <Obey$Dir>.Narrow\n\
                  If \"<Mode>\"<>\"wide\" Then IconSprites <Obey$Dir>.Never";
    assert_eq!(files(chosen), ["Wide"]);
    let otherwise = "If \"a\"=\"b\" Then IconSprites <Obey$Dir>.A Else IconSprites <Obey$Dir>.B";
    assert_eq!(files(otherwise), ["B"]);
    let unset = "If Boot$OSVersion >= 500 Then IconSprites <Obey$Dir>.New";
    assert!(
        files(unset).is_empty(),
        "a condition naming an unset variable fails, and neither branch runs"
    );
    let judged = "Set V 520\nIf V >= 500 Then IconSprites <Obey$Dir>.New";
    assert_eq!(files(judged), ["New"], "any expression is judged");
    let nested = "If \"a\"=\"a\" Then If \"b\"=\"b\" Then IconSprites <Obey$Dir>.Deep";
    assert_eq!(
        files(nested),
        ["Deep"],
        "the chosen command runs as any command does, another If among them"
    );
    let quoted_then =
        "If \"x Then y\"=\"\" Then IconSprites <Obey$Dir>.A Else IconSprites <Obey$Dir>.B";
    assert!(
        files(quoted_then).is_empty(),
        "If finds Then whatever the quotes say, leaving a broken condition"
    );
}

#[test]
fn a_file_outside_the_application_is_never_named() {
    for boot in [
        "IconSprites $.Secrets.!Sprites",
        "IconSprites ADFS::HardDisc4.$.Apps.!Edit.!Sprites",
        "IconSprites <Wimp$ScrapDir>.!Sprites",
        "IconSprites <Obey$Dir>.^.!Other.!Sprites",
        "IconSprites <Obey$Dir>.a.b.c.d.e",
        "IconSprites <Obey$Dir>",
        "IconSprites <Obey$Dir>.",
        "IconSprites <Obey$Dir>..x",
        "IconSprites <Obey$Dir>.*",
        "IconSprites <Obey$Dir>./",
        "IconSprites Resources:$.Apps.!Sprites",
        "Set Obey$Dir $.Elsewhere\nIconSprites $.Elsewhere.!Sprites",
    ] {
        assert!(files(boot).is_empty(), "{boot:?}");
    }
}

#[test]
fn a_control_character_ends_a_name_and_one_opening_it_starts_in_the_application() {
    assert_eq!(files("IconSprites <Obey$Dir>.Icons|@Rest"), ["Icons"]);
    assert_eq!(files("IconSprites <Obey$Dir>.Icons<7>Rest"), ["Icons"]);
    assert!(files("IconSprites <Obey$Dir>.|@Icons").is_empty());
    for opened in ["IconSprites |@.Icons", "IconSprites <0>.Icons"] {
        assert_eq!(files(opened), ["Icons"], "{opened}");
    }
}

#[test]
fn each_file_is_named_once_and_comments_name_none() {
    let boot = "| IconSprites <Obey$Dir>.Commented\n\
                IconSprites <Obey$Dir>.!Sprites\n\
                IconSprites <Obey$Dir>.!sprites\n\
                IconSprites <Obey$Dir>.!Sprites\n\
                Run <Obey$Dir>.!Run\n\
                IconSprites <Obey$Dir>.Second";
    assert_eq!(
        files(boot),
        ["!Sprites", "Second"],
        "names alike but for case are one"
    );
}

/// Macros nested to fan out cost a bounded scan: each reference expanded is
/// counted, so a file cannot ask for work beyond the bound however it nests
/// them, and what it named before the bound is kept.
#[test]
fn nested_macros_cost_a_bounded_scan() {
    let fan = |name: &str| alloc::format!("<{name}>").repeat(60);
    let mut boot = String::from("IconSprites <Obey$Dir>.Icons\n");
    for (name, inner) in [("a", "z"), ("b", "a"), ("c", "b"), ("d", "c")] {
        writeln!(boot, "SetMacro {name} {}", fan(inner)).expect("a string takes any line");
    }
    for _ in 0..40 {
        writeln!(boot, "IconSprites {}", fan("d")).expect("a string takes any line");
    }
    writeln!(boot, "IconSprites <Obey$Dir>.Late").expect("a string takes any line");
    assert!(boot.len() <= MAX_BOOT_BYTES);
    assert_eq!(files(&boot), ["Icons"]);
}

#[test]
fn a_path_inside_an_application_is_plain_names_no_deeper_than_the_bound() {
    for inside in [
        "!Sprites",
        "Themes/!Sprites",
        "Res.ources/!Sprites",
        "a/b/c/d",
    ] {
        assert!(is_application_path(inside), "{inside}");
    }
    for outside in [
        "",
        "/abs",
        "..",
        "a/../b",
        "./x",
        "a//b",
        "a/b/c/d/e",
        "a\0b",
    ] {
        assert!(!is_application_path(outside), "{outside:?}");
    }
}

#[test]
fn a_boot_file_beyond_its_bounds_is_not_read() {
    let mut long = String::from("IconSprites <Obey$Dir>.!Sprites\n");
    long.extend(core::iter::repeat_n(' ', MAX_BOOT_BYTES));
    assert!(boot_sprite_files(long.as_bytes()).is_empty());
    assert!(boot_sprite_files(b"IconSprites <Obey$Dir>.!Sprites\n\0").is_empty());
    let mut many = String::new();
    for index in 0..MAX_SPRITE_FILES * 2 {
        writeln!(many, "IconSprites <Obey$Dir>.S{index}").expect("a string takes any line");
    }
    assert_eq!(boot_sprite_files(many.as_bytes()).len(), MAX_SPRITE_FILES);
    let line = alloc::format!("IconSprites <Obey$Dir>.{}", "x".repeat(1024));
    assert!(files(&line).is_empty(), "a line past RISC OS's own length");
    let leaf = alloc::format!("IconSprites <Obey$Dir>.{}", "x".repeat(300));
    assert!(files(&leaf).is_empty(), "a leaf longer than any name");
    let loop_ = "SetMacro A <B>\nSetMacro B <A>\nIconSprites <A>.!Sprites";
    assert!(files(loop_).is_empty(), "macros naming each other end");
    let latin1 = b"Set A \xa3\nIconSprites <Obey$Dir>.!Sprites";
    assert_eq!(boot_sprite_files(latin1), ["!Sprites"]);
}

/// An in-memory file whose bytes say whether it holds the application's
/// sprite, and the size it is listed at.
struct Memory(Vec<u8>, u64);

impl ArtworkDocument for Memory {
    fn stamp(&self) -> DocumentStamp {
        DocumentStamp {
            size: self.1,
            modified: Time64::UNIX_EPOCH,
            id: FileId::NONE,
            content_gen: 0,
        }
    }

    fn read_at(&mut self, offset: u64, into: &mut [u8]) -> Option<usize> {
        let held = self.0.get(usize::try_from(offset).ok()?..)?;
        let len = held.len().min(into.len());
        into[..len].copy_from_slice(&held[..len]);
        Some(len)
    }
}

/// An application's files, by path, served only through the confined open:
/// the picture reads nothing any other way.
#[derive(Default)]
struct Files {
    held: Vec<(String, Vec<u8>, u64)>,
    opened: Vec<String>,
}

impl Files {
    fn with(self, name: &str, bytes: &[u8]) -> Self {
        let size = bytes.len() as u64;
        self.listed(name, bytes, size)
    }

    /// `name` holding `bytes` but listed at `size`.
    fn listed(mut self, name: &str, bytes: &[u8], size: u64) -> Self {
        self.held
            .push((alloc::format!("{APP}/{name}"), bytes.to_vec(), size));
        self
    }
}

impl ArtworkReader for Files {
    fn read(&mut self, _path: &str) -> Option<Vec<u8>> {
        None
    }

    fn open_inside(&mut self, dir: &str, inside: &str) -> Option<Box<dyn ArtworkDocument + '_>> {
        let path = alloc::format!("{dir}/{inside}");
        let held = self.held.iter().find(|(held, ..)| *held == path).cloned();
        self.opened.push(path);
        let (_, bytes, size) = held?;
        Some(Box::new(Memory(bytes, size)))
    }
}

/// A rasteriser that draws an area holding `HAS`, recording the names it was
/// asked for, and reads a `!Boot` as the sandbox does unless told what to
/// answer.
#[derive(Default)]
struct Sprites {
    asked: Vec<(Vec<u8>, Vec<u8>)>,
    short: bool,
    answer: Option<Vec<String>>,
}

impl ArtworkRasteriser for Sprites {
    fn rasterise(&mut self, _side: u32, _bytes: &[u8]) -> Option<Vec<u8>> {
        None
    }

    fn boot_sprite_files(&mut self, boot: &[u8]) -> Option<Vec<String>> {
        Some(
            self.answer
                .clone()
                .unwrap_or_else(|| boot_sprite_files(boot)),
        )
    }

    fn application_sprite(
        &mut self,
        side: u32,
        names: &SpriteNames,
        document: &mut dyn ArtworkDocument,
    ) -> Option<Fitted> {
        self.asked
            .push((names.large().to_vec(), names.small().to_vec()));
        let mut head = [0u8; 3];
        (document.read_at(0, &mut head)? == 3 && head == *b"HAS").then(|| Fitted {
            pixels: vec![0xFF; side as usize * side as usize * 4 - usize::from(self.short)],
            bounds: Rect::new(1, 1, side - 2, side - 2),
        })
    }
}

fn opened(files: &Files) -> Vec<&str> {
    files
        .opened
        .iter()
        .map(|path| path.strip_prefix(APP).unwrap_or(path))
        .collect()
}

#[test]
fn the_boot_files_sprites_come_first_each_at_its_finest() {
    let mut files = Files::default()
        .with("!Boot", b"IconSprites <Obey$Dir>.Themes.Icons")
        .with("Themes/Icons22", b"HAS")
        .with("!Sprites", b"HAS");
    let mut sprites = Sprites::default();
    let picture =
        application_picture(&mut files, &mut sprites, APP, SIDE).expect("the application's sprite");
    assert_eq!(
        picture.frame(),
        None,
        "an application's sprite is an icon, never framed as a thumbnail is"
    );
    assert_eq!(
        opened(&files),
        ["/!Boot", "/Themes/Icons11", "/Themes/Icons22"]
    );
    assert_eq!(sprites.asked, [(b"!edit".to_vec(), b"sm!edit".to_vec())]);
}

#[test]
fn with_no_boot_file_the_application_s_own_sprites_are_sniffed() {
    let mut files = Files::default()
        .with("!Sprites22", b"not it")
        .with("!Sprites", b"HAS");
    let mut sprites = Sprites::default();
    assert!(application_picture(&mut files, &mut sprites, APP, SIDE).is_some());
    assert_eq!(
        opened(&files),
        ["/!Boot", "/!Sprites11", "/!Sprites22", "/!Sprites"],
        "every resolution, finest first, until one holds the sprite"
    );
}

#[test]
fn a_boot_file_naming_no_sprite_that_serves_falls_back_to_the_applications_own() {
    let mut files = Files::default()
        .with("!Boot", b"IconSprites <Obey$Dir>.Elsewhere")
        .with("!Sprites", b"HAS");
    assert!(application_picture(&mut files, &mut Sprites::default(), APP, SIDE).is_some());
    assert_eq!(
        opened(&files),
        [
            "/!Boot",
            "/Elsewhere11",
            "/Elsewhere22",
            "/Elsewhere",
            "/!Sprites11",
            "/!Sprites22",
            "/!Sprites"
        ]
    );
}

#[test]
fn an_application_with_no_sprite_that_serves_has_no_picture_of_its_own() {
    let mut empty = Files::default();
    assert!(application_picture(&mut empty, &mut Sprites::default(), APP, SIDE).is_none());
    let mut refused = Files::default().with("!Sprites", b"nothing");
    assert!(application_picture(&mut refused, &mut Sprites::default(), APP, SIDE).is_none());
    let mut files = Files::default().with("!Sprites", b"HAS");
    assert!(application_picture(&mut files, &mut Sprites::default(), APP, 0).is_none());
    let dir = "/Storage/disc/!日本";
    let mut named = Files {
        held: vec![(alloc::format!("{dir}/!Sprites"), b"HAS".to_vec(), 3)],
        ..Files::default()
    };
    assert!(
        application_picture(&mut named, &mut Sprites::default(), dir, SIDE).is_none(),
        "a name RISC OS could not give an application"
    );
}

/// What the sandbox answers for a `!Boot` is believed only as files inside
/// the application, so a lying worker cannot have a file outside it read.
#[test]
fn a_file_the_scan_answers_outside_the_application_is_never_opened() {
    let mut files = Files::default()
        .with("!Boot", b"anything")
        .with("Inside", b"HAS");
    let mut sprites = Sprites {
        answer: Some(
            ["../Other/!Sprites", "a/b/c/d/e", "/abs", "Inside"]
                .map(String::from)
                .to_vec(),
        ),
        ..Sprites::default()
    };
    assert!(application_picture(&mut files, &mut sprites, APP, SIDE).is_some());
    assert_eq!(
        opened(&files),
        ["/!Boot", "/Inside11", "/Inside22", "/Inside"]
    );
}

/// The application is named for its sprites as RISC OS spells it: a space in
/// the name is RISC OS's hard space.
#[test]
fn an_application_is_sought_by_the_name_risc_os_gives_it() {
    let dir = "/Storage/disc/Apps/!Burn 'Out";
    let mut files = Files {
        held: vec![(alloc::format!("{dir}/!Sprites"), b"HAS".to_vec(), 3)],
        ..Files::default()
    };
    let mut sprites = Sprites::default();
    assert!(application_picture(&mut files, &mut sprites, dir, SIDE).is_some());
    assert_eq!(
        sprites.asked,
        [(b"!burn\xA0'out".to_vec(), b"sm!burn\xA0'out".to_vec())]
    );
}

/// The sprite files one picture streams to the sandbox are bounded in total
/// as well as one by one.
#[test]
fn an_application_streams_no_more_than_its_pictures_budget() {
    let each = MAX_APPLICATION_SPRITES_BYTES;
    let mut files = Files::default().with("!Boot", b"anything");
    for name in ["One", "Two", "Three"] {
        files = files.listed(name, b"not it", each);
    }
    let mut sprites = Sprites {
        answer: Some(["One", "Two", "Three"].map(String::from).to_vec()),
        ..Sprites::default()
    };
    assert!(application_picture(&mut files, &mut sprites, APP, SIDE).is_none());
    assert_eq!(MAX_APPLICATION_PICTURE_BYTES, 2 * each);
    assert_eq!(sprites.asked.len(), 2, "the third would pass the budget");
}

#[test]
fn a_reply_not_exactly_the_square_asked_for_is_not_believed() {
    let mut files = Files::default().with("!Sprites", b"HAS");
    let mut sprites = Sprites {
        short: true,
        ..Sprites::default()
    };
    assert!(application_picture(&mut files, &mut sprites, APP, SIDE).is_none());
}

#[test]
fn a_sprite_file_past_its_bound_is_not_streamed_to_the_sandbox() {
    let mut big = b"HAS".to_vec();
    big.resize(
        usize::try_from(MAX_APPLICATION_SPRITES_BYTES).expect("fits") + 1,
        0,
    );
    let mut files = Files::default().with("!Sprites", &big);
    let mut sprites = Sprites::default();
    assert!(application_picture(&mut files, &mut sprites, APP, SIDE).is_none());
    assert!(sprites.asked.is_empty());
}

/// The application's picture is the one decode `render_artwork` makes of its
/// key, and never one a thread owing a frame makes inline: it reads the
/// application's own files.
#[test]
fn an_application_is_rendered_through_its_key_and_never_inline() {
    use crate::artwork::{render_artwork, ArtworkKey, ArtworkResolver, InlineArtwork, Resolved};
    let key = ArtworkKey::RiscOsApplication {
        dir: String::from(APP),
        stamp: None,
    };
    let mut files = Files::default().with("!Sprites", b"HAS");
    assert!(render_artwork(&mut files, &mut Sprites::default(), &key, SIDE).is_some());
    let mut inline = InlineArtwork::new(
        Files::default().with("!Sprites", b"HAS"),
        Sprites::default(),
    );
    assert!(matches!(inline.resolve(&key, SIDE), Resolved::Done(None)));
}

#[test]
fn a_file_inside_an_application_is_found_as_hostfs_finds_one() {
    use tairix_fscopy::fixture::Tree;
    use tairix_fscopy::tree::Roots;
    let tree = Tree::new()
        .dir("/Apps")
        .dir("/Apps/!Edit")
        .file("/Apps/!Edit/!boot,feb", b"Set Edit$Dir <Obey$Dir>")
        .dir("/Apps/!Edit/themes")
        .file("/Apps/!Edit/themes/!Sprites22,ff9", b"sprites")
        .file("/Apps/!Edit/!Help", b"one")
        .file("/Apps/!Edit/!HELP,fff", b"two")
        .file("/Apps/!Edit/!sprites", b"one")
        .file("/Apps/!Edit/!SPRITES,ff9", b"two");
    let walk = |inside: &str| {
        let app = tree
            .open_dir("/Apps/!Edit", false)
            .expect("the application");
        crate::thumbnail::walk_inside(app, inside).is_some()
    };
    assert!(walk("!Boot"), "case and a suffix aside");
    assert!(walk("Themes/!Sprites22"), "at every component");
    assert!(walk("!Help"), "an exact spelling first");
    assert!(!walk("!Sprites"), "two alike ignoring case is no answer");
    assert!(!walk("!Missing"));
    assert!(!walk("../!Edit/!Help"), "nothing outside the folder");
}
