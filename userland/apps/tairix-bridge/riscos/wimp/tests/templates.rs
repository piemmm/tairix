//! The Window Manager's templates, held to what genuine RISC OS 5.30 was
//! probed giving for template files made here: the entry's size and its
//! indirected bytes asked for, its indirected data copied item by item with
//! its pointers made to follow, names found by wildcard from where the last
//! search stopped, fonts found once a load, and the refusals.

mod common;

use common::template::{named, probed, template, title, window, NONE};
use common::{font_session, swi, swi_number};
use tairix_fscopy::fixture::Tree;
use tairix_riscos_filing::session::{Session, DISC};
use tairix_riscos_kernel::os::Regs;
use tairix_riscos_kernel::swi::wimp;

const BLOCK: u32 = 0x9000;
const WORKSPACE: u32 = 0xA000;
const WORKSPACE_END: u32 = WORKSPACE + 600;
const FONTS: u32 = 0xB000;
const NAME: u32 = 0xB200;
const FILE: u32 = 0xB300;

/// A session whose disc holds `files`, each a template, and whose font
/// service answers every face.
fn with(files: &[(&str, Vec<u8>)]) -> Session {
    let mut tree = Tree::new().dir(DISC);
    for (name, bytes) in files {
        tree = tree.file(&format!("{DISC}/{name}"), bytes);
    }
    font_session(Some(&tree))
}

fn open(s: &mut Session, name: &str) -> Result<(), u32> {
    s.kernel
        .os()
        .write_terminated(FILE, name.as_bytes(), 0, 64)
        .expect("the name");
    swi_number(s, wimp::OPEN_TEMPLATE, &[0, FILE]).map(drop)
}

/// `Wimp_LoadTemplate` of `name` from `from`, into `block` with the
/// workspace to `end` and the font array `fonts`.
fn load(
    s: &mut Session,
    name: &[u8],
    block: u32,
    end: u32,
    fonts: u32,
    from: u32,
) -> Result<Regs, u32> {
    s.kernel
        .os()
        .write_bytes(NAME, &named(name))
        .expect("the name");
    swi_number(
        s,
        wimp::LOAD_TEMPLATE,
        &[0, block, WORKSPACE, end, fonts, NAME, from],
    )
}

fn bytes(s: &mut Session, at: u32, count: usize) -> Vec<u8> {
    let mut out = vec![0; count];
    s.kernel.os().read_bytes(at, &mut out).expect("read");
    out
}

fn word(s: &mut Session, at: u32) -> u32 {
    s.kernel.os().read_word(at).expect("a word")
}

fn opened() -> Session {
    let mut s = with(&[("Tmpl,fec", probed())]);
    open(&mut s, "HostFS:$.Tmpl").expect("opened");
    s
}

#[test]
fn a_size_query_gives_the_entry_s_size_and_its_indirected_bytes() {
    let mut s = opened();
    for asked in [0, NONE] {
        s.kernel
            .os()
            .write_bytes(NAME, b"info\rzzzzzzz")
            .expect("the name");
        let regs =
            swi_number(&mut s, wimp::LOAD_TEMPLATE, &[0, asked, 0, 0, 0, NAME, 0]).expect("asked");
        assert_eq!(
            (regs.r[1], regs.r[2], regs.r[6]),
            (200, 47, 0x40),
            "{asked:#X}"
        );
        assert_eq!(bytes(&mut s, NAME, 5), b"info\r");
    }
}

#[test]
fn a_window_s_indirected_data_is_copied_item_by_item_and_its_pointers_follow() {
    let mut s = opened();
    s.kernel
        .os()
        .write_bytes(FONTS, &[0; 256])
        .expect("cleared");
    let regs = load(&mut s, b"info", BLOCK, WORKSPACE_END, FONTS, 0).expect("loaded");
    assert_eq!(
        (regs.r[1], regs.r[2], regs.r[6]),
        (BLOCK, WORKSPACE + 47, 0x40)
    );
    assert_eq!(word(&mut s, BLOCK + 72), WORKSPACE, "the title first");
    assert_eq!(
        word(&mut s, BLOCK + 88 + 20),
        WORKSPACE + 20,
        "then the text, at its 20 bytes' end"
    );
    assert_eq!(
        word(&mut s, BLOCK + 88 + 24),
        WORKSPACE + 36,
        "then its validation"
    );
    assert_eq!(
        word(&mut s, BLOCK + 88 + 32 + 20),
        WORKSPACE + 39,
        "then the next icon's"
    );
    assert_eq!(
        word(&mut s, BLOCK + 88 + 32 + 24),
        NONE,
        "none left as none"
    );
    let mut copied = b"Information\r".to_vec();
    copied.resize(20, 0);
    copied.extend_from_slice(b"Hello\r");
    copied.resize(36, 0);
    copied.extend_from_slice(b"R2\rFont\r\0\0\0");
    assert_eq!(bytes(&mut s, WORKSPACE, 47), copied);
    assert_eq!(
        word(&mut s, BLOCK + 28),
        0xFF00_0002,
        "the flags as the file has them"
    );
    let font = word(&mut s, BLOCK + 88 + 32 + 16) >> 24;
    assert_ne!(font, 0, "the font found");
    assert_eq!(bytes(&mut s, FONTS + font, 1), [1], "and counted");
}

#[test]
fn names_match_by_wildcard_in_either_case_from_where_the_last_search_stopped() {
    let mut s = opened();
    let first = load(&mut s, b"ma*", BLOCK, WORKSPACE_END, NONE, 0).expect("found");
    assert_eq!(
        (first.r[2], first.r[6]),
        (WORKSPACE, 0x28),
        "main, with nothing indirected"
    );
    assert_eq!(bytes(&mut s, NAME, 5), b"main\r");
    s.kernel
        .os()
        .write_bytes(NAME, &named(b"ma*"))
        .expect("the name");
    let second = swi_number(
        &mut s,
        wimp::LOAD_TEMPLATE,
        &[0, BLOCK, WORKSPACE, WORKSPACE_END, NONE, NAME, first.r[6]],
    )
    .expect("found");
    assert_eq!(second.r[6], 0x58);
    assert_eq!(bytes(&mut s, NAME, 6), b"mainx\r", "info passed over");
    let third = load(&mut s, b"ma*", BLOCK, WORKSPACE_END, NONE, second.r[6]).expect("searched");
    assert_eq!((third.r[2], third.r[6]), (WORKSPACE, 0), "none left");
    assert_eq!(bytes(&mut s, NAME, 4), b"ma*\r", "the name left as it was");
    assert_eq!(
        load(&mut s, b"m#in", BLOCK, WORKSPACE_END, NONE, 0).map(|r| r.r[6]),
        Ok(0x28)
    );
    assert_eq!(
        load(&mut s, b"MAIN", BLOCK, WORKSPACE_END, NONE, 0).map(|r| r.r[6]),
        Ok(0x28)
    );
    assert_eq!(
        load(&mut s, b"zzz", BLOCK, WORKSPACE_END, NONE, 0).map(|r| r.r[6]),
        Ok(0)
    );
}

#[test]
fn refusals_are_those_risc_os_gives() {
    let mut s = with(&[
        ("Tmpl,fec", probed()),
        (
            "Plain,fff",
            b"just some text, not a template at all\n".to_vec(),
        ),
    ]);
    assert_eq!(
        load(&mut s, b"info", BLOCK, WORKSPACE_END, FONTS, 0).map(drop),
        Err(0xDE),
        "none open"
    );
    assert_eq!(open(&mut s, "HostFS:$.Nope"), Err(0xD6));
    open(&mut s, "HostFS:$.Tmpl").expect("opened");
    assert_eq!(
        open(&mut s, "HostFS:$.Tmpl"),
        Ok(()),
        "the first closed for the second"
    );
    assert_eq!(
        load(&mut s, b"info", BLOCK, WORKSPACE + 8, FONTS, 0).map(drop),
        Err(0x284)
    );
    assert_eq!(
        load(&mut s, b"info", BLOCK, WORKSPACE_END, NONE, 0).map(drop),
        Err(0x28E),
        "a font, and no array"
    );
    swi(&mut s, wimp::CLOSE_TEMPLATE, &[]).expect("closed");
    swi(&mut s, wimp::CLOSE_TEMPLATE, &[]).expect("none to close");
    assert_eq!(
        load(&mut s, b"info", BLOCK, WORKSPACE_END, FONTS, 0).map(drop),
        Err(0xDE),
        "closed"
    );
    assert_eq!(
        open(&mut s, "HostFS:$.Plain"),
        Ok(()),
        "no file is read as it opens"
    );
    assert_eq!(
        load(&mut s, b"x", BLOCK, WORKSPACE_END, NONE, 0).map(drop),
        Err(0x2A4)
    );
}

/// Where the second probe's `edge` holds its title, its icons' texts — one
/// of them of no size — and its sprite's name.
const EDGE_DATA: [u32; 6] = [248, 256, 264, 272, 276, 284];

/// The second probe's file: `other`, and `edge`, its title in font 2, a
/// text with a validation pointer of nought, a sprite by name, a text of no
/// size, and two icons in font 1.
fn second_probe() -> Vec<u8> {
    let [heading, text, sprite, empty, one, two] = EDGE_DATA;
    let icons = [
        [
            10,
            (-60i32).cast_unsigned(),
            200,
            (-20i32).cast_unsigned(),
            0x0700_0119,
            text,
            0,
            8,
        ],
        [
            10,
            (-110i32).cast_unsigned(),
            200,
            (-70i32).cast_unsigned(),
            0x0700_010A,
            sprite,
            1,
            8,
        ],
        [
            10,
            (-160i32).cast_unsigned(),
            200,
            (-120i32).cast_unsigned(),
            0x0700_0119,
            empty,
            NONE,
            0,
        ],
        [
            10,
            (-210i32).cast_unsigned(),
            200,
            (-170i32).cast_unsigned(),
            0x0100_0159,
            one,
            NONE,
            8,
        ],
        [
            10,
            (-260i32).cast_unsigned(),
            200,
            (-220i32).cast_unsigned(),
            0x0100_0159,
            two,
            NONE,
            8,
        ],
    ];
    let mut edge = window(0x0200_0159, [heading, NONE, 8], &icons);
    let mut data = vec![0u8; 44];
    data[0..6].copy_from_slice(b"Edge!\r");
    data[8..13].copy_from_slice(b"Text\r");
    data[16..24].copy_from_slice(b"file_fff");
    data[28..32].copy_from_slice(b"One\r");
    data[36..40].copy_from_slice(b"Two\r");
    edge.extend_from_slice(&data);
    let other = window(0x0700_0019, title(b"Other"), &[]);
    template(
        &[(b"other", 2, other), (b"edge", 1, edge)],
        &[b"Trinity.Medium", b"Homerton.Bold"],
    )
}

#[test]
fn entries_of_any_type_load_and_each_font_is_found_once_a_load() {
    let mut s = with(&[("Tmpl,fec", second_probe())]);
    open(&mut s, "HostFS:$.Tmpl").expect("opened");
    assert_eq!(
        load(&mut s, b"other", BLOCK, WORKSPACE_END, NONE, 0).map(|r| r.r[6]),
        Ok(0x28)
    );
    s.kernel
        .os()
        .write_bytes(FONTS, &[0; 256])
        .expect("cleared");
    let regs = load(&mut s, b"edge", BLOCK, WORKSPACE_END, FONTS, 0).expect("loaded");
    assert_eq!(regs.r[2], WORKSPACE + 40);
    let icon = |n: u32| BLOCK + 88 + 32 * n;
    assert_eq!(word(&mut s, BLOCK + 72), WORKSPACE);
    assert_eq!(
        [word(&mut s, icon(0) + 20), word(&mut s, icon(0) + 24)],
        [WORKSPACE + 8, 0],
        "nought stays"
    );
    assert_eq!(
        [word(&mut s, icon(1) + 20), word(&mut s, icon(1) + 24)],
        [WORKSPACE + 16, 1],
        "the sprite's name, its area kept"
    );
    assert_eq!(
        word(&mut s, icon(2) + 20),
        EDGE_DATA[3],
        "a text of no size stays"
    );
    assert_eq!(
        [word(&mut s, icon(3) + 20), word(&mut s, icon(4) + 20)],
        [WORKSPACE + 24, WORKSPACE + 32]
    );
    let trinity = word(&mut s, icon(3) + 16) >> 24;
    assert_eq!(
        word(&mut s, icon(4) + 16) >> 24,
        trinity,
        "font 1 found once"
    );
    let homerton = word(&mut s, BLOCK + 56) >> 24;
    assert_ne!(homerton, trinity, "the title's own font");
    let counts = bytes(&mut s, FONTS, 256);
    assert_eq!(
        counts.iter().map(|&count| u32::from(count)).sum::<u32>(),
        2,
        "each counted once"
    );
    assert_eq!(
        (counts[trinity as usize], counts[homerton as usize]),
        (1, 1)
    );
}

#[test]
fn a_font_name_filling_its_table_entry_is_found_by_those_bytes_alone() {
    const FILLING: &[u8; 40] = b"Homerton.Bold                           ";
    let mut file = second_probe();
    let name_at = file.len() - FILLING.len();
    file[name_at..].copy_from_slice(FILLING);
    let mut s = with(&[("Tmpl,fec", file)]);
    open(&mut s, "HostFS:$.Tmpl").expect("opened");
    s.kernel
        .os()
        .write_bytes(FONTS, &[0; 256])
        .expect("cleared");
    load(&mut s, b"edge", BLOCK, WORKSPACE_END, FONTS, 0).expect("loaded");
    let title_font = word(&mut s, BLOCK + 56) >> 24;
    let read_defn = tairix_riscos_kernel::swi::chunk::FONT + 0x03;
    swi(&mut s, read_defn, &[title_font, NAME, 0, 0]).expect("its definition");
    assert_eq!(bytes(&mut s, NAME, 14), b"Homerton.Bold\r");
}
