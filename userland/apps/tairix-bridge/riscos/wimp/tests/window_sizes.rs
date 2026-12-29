//! How small and how large `Wimp_OpenWindow` makes a window, and where it
//! puts one too large for where it may go, held to what genuine RISC OS 5.30
//! was probed doing on a desktop 640 pixels by 480.

mod common;

use common::{bar_session, drain, poll, swi, BLOCK, NULLS_MASKED, TASK};
use tairix_riscos_filing::session::{command, Session};
use tairix_riscos_kernel::desktop::wimp::handle::NONE;
use tairix_riscos_kernel::swi::wimp;

type Size = (i32, i32);

const DEFINITION: u32 = 0xA000;
/// Where a test keeps an indirected title.
const TITLE: u32 = 0xB000;
/// A window's least size: one unit each way, or one alone.
const NAMED: [u32; 4] = [0, 0x1_0001, 1, 0x1_0000];
/// What a window is asked to open at in turn.
const ASKED: [[i32; 4]; 5] = [
    [300, -900, 3300, 600],
    [-500, -900, 2500, 1600],
    [300, 300, 700, 600],
    [1000, -100, 1400, 200],
    [-200, 700, 200, 1000],
];
const NESTED_ASKED: [[i32; 4]; 3] = [ASKED[0], ASKED[1], [300, 300, 310, 310]];

/// Each window's flags, the size it opens at asked for ten units each way —
/// titled "Probe" and then "Longer name", each naming no least size, then one
/// unit each way, one across and one down — and the size it opens at asked for
/// more than the screen.
const SIZES: [(u32, [[Size; 4]; 2], Size); 10] = [
    (
        0x8400_0002,
        [
            [(88, 10), (10, 10), (10, 10), (88, 10)],
            [(184, 10), (10, 10), (10, 10), (184, 10)],
        ],
        (1000, 918),
    ),
    (
        0xFF00_0002,
        [
            [(164, 118), (84, 10), (84, 118), (164, 10)],
            [(260, 118), (84, 10), (84, 118), (260, 10)],
        ],
        (1000, 880),
    ),
    (
        0x8000_0002,
        [
            [(10, 10), (10, 10), (10, 10), (10, 10)],
            [(10, 10), (10, 10), (10, 10), (10, 10)],
        ],
        (1000, 956),
    ),
    (
        0x8700_0002,
        [
            [(164, 10), (84, 10), (84, 10), (164, 10)],
            [(260, 10), (84, 10), (84, 10), (260, 10)],
        ],
        (1000, 918),
    ),
    (
        0x8F00_0002,
        [
            [(202, 10), (122, 10), (122, 10), (202, 10)],
            [(298, 10), (122, 10), (122, 10), (298, 10)],
        ],
        (1000, 918),
    ),
    (
        0x9000_0002,
        [
            [(10, 118), (10, 10), (10, 118), (10, 10)],
            [(10, 118), (10, 10), (10, 118), (10, 10)],
        ],
        (1000, 956),
    ),
    (
        0xC000_0002,
        [
            [(118, 10), (10, 10), (10, 10), (118, 10)],
            [(118, 10), (10, 10), (10, 10), (118, 10)],
        ],
        (1000, 918),
    ),
    (
        0xA000_0002,
        [
            [(10, 10), (10, 10), (10, 10), (10, 10)],
            [(10, 10), (10, 10), (10, 10), (10, 10)],
        ],
        (1000, 956),
    ),
    (
        0xB400_0002,
        [
            [(88, 156), (10, 38), (10, 156), (88, 38)],
            [(184, 156), (10, 38), (10, 156), (184, 38)],
        ],
        (1000, 918),
    ),
    (
        0xD400_0002,
        [
            [(118, 118), (10, 10), (10, 118), (118, 10)],
            [(184, 118), (10, 10), (10, 118), (184, 10)],
        ],
        (1000, 880),
    ),
];

/// The same of windows whose bars end in icons: named no least size, and then
/// one unit each way.
const CORNERED: [(u32, [Size; 2]); 8] = [
    (0xE000_0002, [(156, 10), (38, 10)]),
    (0xE400_0002, [(156, 10), (38, 10)]),
    (0xF000_0002, [(118, 118), (10, 10)]),
    (0xB000_0002, [(10, 156), (10, 38)]),
    (0xF400_0002, [(118, 118), (10, 10)]),
    (0xE800_0002, [(156, 10), (38, 10)]),
    (0x9C00_0002, [(88, 118), (10, 10)]),
    (0x9800_0002, [(10, 156), (10, 38)]),
];

/// The size a window of 40 units of work area opens at, asked for ten each way
/// and then for 400 by 300, naming no least size and then one unit each way.
const LITTLE: [(u32, [[Size; 2]; 2]); 4] = [
    (0x8400_0002, [[(88, 10), (88, 40)], [(10, 10), (40, 40)]]),
    (
        0xFF00_0002,
        [[(164, 118), (164, 118)], [(84, 10), (84, 40)]],
    ),
    (0x9000_0002, [[(10, 118), (40, 118)], [(10, 10), (40, 40)]]),
    (0xC000_0002, [[(118, 10), (118, 40)], [(10, 10), (40, 40)]]),
];

/// Where a window 3000 units each way opens nested in one whose work area lies
/// at (200, -300) to (1200, 700), asked for each of [`NESTED_ASKED`].
const NESTED: [(u32, [[i32; 4]; 3]); 4] = [
    (
        0x8000_0002,
        [
            [200, -300, 1200, 700],
            [200, -300, 1200, 700],
            [300, 300, 310, 310],
        ],
    ),
    (
        0x8000_0042,
        [
            [300, -900, 3300, 600],
            [-500, -900, 2500, 1600],
            [300, 300, 310, 310],
        ],
    ),
    (
        0x8400_0002,
        [
            [200, -300, 1200, 662],
            [200, -300, 1200, 662],
            [300, 300, 388, 310],
        ],
    ),
    (
        0xFF00_0002,
        [
            [200, -262, 1162, 662],
            [200, -262, 1162, 662],
            [300, 192, 464, 310],
        ],
    ),
];

/// Where a window 3000 units each way opens, asked for each of [`ASKED`] in
/// turn, by the `WimpFlags` configured and its own flags.
const PLACED: [(u32, u32, [[i32; 4]; 5]); 28] = [
    (
        0,
        0xFF00_0002,
        [
            [2, 40, 1240, 920],
            [2, 40, 1240, 920],
            [300, 300, 700, 600],
            [840, 40, 1240, 340],
            [2, 620, 402, 920],
        ],
    ),
    (
        0,
        0xFF00_0042,
        [
            [300, -900, 3300, 600],
            [-500, -900, 2500, 1600],
            [300, 300, 700, 600],
            [1000, -100, 1400, 200],
            [-200, 700, 200, 1000],
        ],
    ),
    (
        0,
        0x8000_0002,
        [
            [2, 2, 1278, 958],
            [2, 2, 1278, 958],
            [300, 300, 700, 600],
            [878, 2, 1278, 302],
            [2, 658, 402, 958],
        ],
    ),
    (
        0,
        0x8000_0042,
        [
            [300, -900, 3300, 600],
            [-500, -900, 2500, 1600],
            [300, 300, 700, 600],
            [1000, -100, 1400, 200],
            [-200, 700, 200, 1000],
        ],
    ),
    (
        0,
        0x8400_0002,
        [
            [2, 2, 1278, 920],
            [2, 2, 1278, 920],
            [300, 300, 700, 600],
            [878, 2, 1278, 302],
            [2, 620, 402, 920],
        ],
    ),
    (
        0,
        0x8400_2042,
        [
            [300, -900, 3300, 600],
            [-500, -900, 2500, 1600],
            [300, 300, 700, 600],
            [1000, -100, 1400, 200],
            [-200, 700, 200, 1000],
        ],
    ),
    (
        0,
        0x8400_2002,
        [
            [2, 2, 1278, 920],
            [2, 2, 1278, 920],
            [300, 300, 700, 600],
            [878, 2, 1278, 302],
            [2, 620, 402, 920],
        ],
    ),
    (
        96,
        0xFF00_0002,
        [
            [2, 40, 1240, 920],
            [-500, 720, 738, 1600],
            [300, 300, 700, 600],
            [1000, -100, 1400, 200],
            [-200, 700, 200, 1000],
        ],
    ),
    (
        96,
        0xFF00_0042,
        [
            [300, -900, 3300, 600],
            [-500, -900, 2500, 1600],
            [300, 300, 700, 600],
            [1000, -100, 1400, 200],
            [-200, 700, 200, 1000],
        ],
    ),
    (
        96,
        0x8000_0002,
        [
            [2, 2, 1278, 958],
            [-500, 644, 776, 1600],
            [300, 300, 700, 600],
            [1000, -100, 1400, 200],
            [-200, 700, 200, 1000],
        ],
    ),
    (
        96,
        0x8000_0042,
        [
            [300, -900, 3300, 600],
            [-500, -900, 2500, 1600],
            [300, 300, 700, 600],
            [1000, -100, 1400, 200],
            [-200, 700, 200, 1000],
        ],
    ),
    (
        96,
        0x8400_0002,
        [
            [2, 2, 1278, 920],
            [-500, 682, 776, 1600],
            [300, 300, 700, 600],
            [1000, -100, 1400, 200],
            [-200, 700, 200, 1000],
        ],
    ),
    (
        96,
        0x8400_2042,
        [
            [300, -900, 3300, 600],
            [-500, -900, 2500, 1600],
            [300, 300, 700, 600],
            [1000, -100, 1400, 200],
            [-200, 700, 200, 1000],
        ],
    ),
    (
        96,
        0x8400_2002,
        [
            [2, 2, 1278, 920],
            [2, 2, 1278, 920],
            [300, 300, 700, 600],
            [878, 2, 1278, 302],
            [2, 620, 402, 920],
        ],
    ),
    (
        32,
        0xFF00_0002,
        [
            [2, 40, 1240, 920],
            [2, 40, 1240, 920],
            [300, 300, 700, 600],
            [1000, -100, 1400, 200],
            [2, 620, 402, 920],
        ],
    ),
    (
        32,
        0xFF00_0042,
        [
            [300, -900, 3300, 600],
            [-500, -900, 2500, 1600],
            [300, 300, 700, 600],
            [1000, -100, 1400, 200],
            [-200, 700, 200, 1000],
        ],
    ),
    (
        32,
        0x8000_0002,
        [
            [2, 2, 1278, 958],
            [2, 2, 1278, 958],
            [300, 300, 700, 600],
            [1000, -100, 1400, 200],
            [2, 658, 402, 958],
        ],
    ),
    (
        32,
        0x8000_0042,
        [
            [300, -900, 3300, 600],
            [-500, -900, 2500, 1600],
            [300, 300, 700, 600],
            [1000, -100, 1400, 200],
            [-200, 700, 200, 1000],
        ],
    ),
    (
        32,
        0x8400_0002,
        [
            [2, 2, 1278, 920],
            [2, 2, 1278, 920],
            [300, 300, 700, 600],
            [1000, -100, 1400, 200],
            [2, 620, 402, 920],
        ],
    ),
    (
        32,
        0x8400_2042,
        [
            [300, -900, 3300, 600],
            [-500, -900, 2500, 1600],
            [300, 300, 700, 600],
            [1000, -100, 1400, 200],
            [-200, 700, 200, 1000],
        ],
    ),
    (
        32,
        0x8400_2002,
        [
            [2, 2, 1278, 920],
            [2, 2, 1278, 920],
            [300, 300, 700, 600],
            [878, 2, 1278, 302],
            [2, 620, 402, 920],
        ],
    ),
    (
        64,
        0xFF00_0002,
        [
            [2, 40, 1240, 920],
            [-500, 720, 738, 1600],
            [300, 300, 700, 600],
            [840, 40, 1240, 340],
            [-200, 700, 200, 1000],
        ],
    ),
    (
        64,
        0xFF00_0042,
        [
            [300, -900, 3300, 600],
            [-500, -900, 2500, 1600],
            [300, 300, 700, 600],
            [1000, -100, 1400, 200],
            [-200, 700, 200, 1000],
        ],
    ),
    (
        64,
        0x8000_0002,
        [
            [2, 2, 1278, 958],
            [-500, 644, 776, 1600],
            [300, 300, 700, 600],
            [878, 2, 1278, 302],
            [-200, 700, 200, 1000],
        ],
    ),
    (
        64,
        0x8000_0042,
        [
            [300, -900, 3300, 600],
            [-500, -900, 2500, 1600],
            [300, 300, 700, 600],
            [1000, -100, 1400, 200],
            [-200, 700, 200, 1000],
        ],
    ),
    (
        64,
        0x8400_0002,
        [
            [2, 2, 1278, 920],
            [-500, 682, 776, 1600],
            [300, 300, 700, 600],
            [878, 2, 1278, 302],
            [-200, 700, 200, 1000],
        ],
    ),
    (
        64,
        0x8400_2042,
        [
            [300, -900, 3300, 600],
            [-500, -900, 2500, 1600],
            [300, 300, 700, 600],
            [1000, -100, 1400, 200],
            [-200, 700, 200, 1000],
        ],
    ),
    (
        64,
        0x8400_2002,
        [
            [2, 2, 1278, 920],
            [2, 2, 1278, 920],
            [300, 300, 700, 600],
            [878, 2, 1278, 302],
            [2, 620, 402, 920],
        ],
    ),
];

/// A window of the caller's task with `flags`, `extent` units each way, the
/// least size `least` names and the title flags and words `title`: its handle.
fn made(s: &mut Session, flags: u32, extent: i32, least: u32, title: (u32, [u32; 3])) -> u32 {
    let mut words = [300, 300, 700, 600].map(i32::cast_unsigned).to_vec();
    words.extend([0, 0, NONE, flags]);
    words.extend([[7, 2, 7, 0], [3, 1, 12, 0]].map(u32::from_le_bytes));
    words.extend([0, -extent, extent, 0].map(i32::cast_unsigned));
    let (title_flags, title) = title;
    words.extend([title_flags, 0, 1, least]);
    words.extend(title);
    words.push(0);
    s.kernel
        .os()
        .write_words(DEFINITION, &words)
        .expect("the block");
    swi(s, wimp::CREATE_WINDOW, &[0, DEFINITION])
        .expect("made")
        .r[0]
}

/// `text` as a title holds it.
fn titled(text: &str) -> (u32, [u32; 3]) {
    let mut bytes = [0; 12];
    bytes[..text.len()].copy_from_slice(text.as_bytes());
    let words = core::array::from_fn(|n| {
        u32::from_le_bytes([
            bytes[4 * n],
            bytes[4 * n + 1],
            bytes[4 * n + 2],
            bytes[4 * n + 3],
        ])
    });
    (0x19, words)
}

/// Window `handle` asked to open at `asked`, nested in `parent` where there is
/// one: where it opened.
fn opened(s: &mut Session, handle: u32, asked: [i32; 4], parent: Option<u32>) -> [i32; 4] {
    let mut block = vec![handle];
    block.extend(asked.map(i32::cast_unsigned));
    block.extend([0, 0, NONE]);
    s.kernel.os().write_words(BLOCK, &block).expect("the block");
    let nested = parent.map_or([0; 3], |parent| [TASK, parent, 0]);
    let [task, parent, linkage] = nested;
    swi(s, wimp::OPEN_WINDOW, &[0, BLOCK, task, parent, linkage]).expect("opened");
    visible(s, handle)
}

/// Where window `handle` shows, as its state tells it.
fn visible(s: &mut Session, handle: u32) -> [i32; 4] {
    s.kernel.os().write_word(BLOCK, handle).expect("it");
    swi(s, wimp::GET_WINDOW_STATE, &[0, BLOCK]).expect("its state");
    let mut words = [0; 5];
    s.kernel.os().read_words(BLOCK, &mut words).expect("read");
    [words[1], words[2], words[3], words[4]].map(u32::cast_signed)
}

const fn size([x0, y0, x1, y1]: [i32; 4]) -> Size {
    (x1 - x0, y1 - y0)
}

fn delete(s: &mut Session, handle: u32) {
    s.kernel.os().write_word(BLOCK, handle).expect("it");
    swi(s, wimp::DELETE_WINDOW, &[0, BLOCK]).expect("gone");
}

/// What the desktop is told is the least window `handle` is made.
fn least_told(s: &mut Session, handle: u32) -> Size {
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Wimp's");
    let mut least = None;
    (desktop.windows)(&mut os, &mut |view| {
        if view.handle == handle {
            least = Some((view.least[0], view.least[1]));
        }
    });
    least.expect("told")
}

#[test]
fn a_window_opens_no_smaller_and_no_larger_than_genuine_risc_os_opens_it() {
    let mut s = bar_session();
    for (flags, sizes, most) in SIZES {
        for (title, sizes) in ["Probe", "Longer name"].into_iter().zip(sizes) {
            for (named, smallest) in NAMED.into_iter().zip(sizes) {
                let what = format!("{flags:X} {title:?} {named:X}");
                let handle = made(&mut s, flags, 1000, named, titled(title));
                let at = opened(&mut s, handle, [300, 300, 310, 310], None);
                assert_eq!((size(at), at[0], at[3]), (smallest, 300, 310), "{what}");
                let least = least_told(&mut s, handle);
                assert_eq!(
                    (least.0.max(10), least.1.max(10)),
                    smallest,
                    "{what}: told the desktop"
                );
                let at = opened(&mut s, handle, [300, -900, 2300, 600], None);
                assert_eq!(size(at), most, "{what}");
                delete(&mut s, handle);
            }
        }
    }
    for (flags, sizes) in CORNERED {
        for (named, smallest) in NAMED.into_iter().zip(sizes) {
            let handle = made(&mut s, flags, 1000, named, titled("Probe"));
            let at = opened(&mut s, handle, [300, 300, 310, 310], None);
            assert_eq!(size(at), smallest, "{flags:X} {named:X}");
            delete(&mut s, handle);
        }
    }
}

/// A window's work area bounds it only above its least size.
#[test]
fn a_window_s_least_size_wins_over_its_work_area_and_the_screen_over_both() {
    let mut s = bar_session();
    for (flags, sizes) in LITTLE {
        for (named, sizes) in NAMED.into_iter().zip(sizes) {
            let handle = made(&mut s, flags, 40, named, titled("Probe"));
            for (asked, expected) in [[300, 300, 310, 310], [300, 300, 700, 600]]
                .into_iter()
                .zip(sizes)
            {
                let at = opened(&mut s, handle, asked, None);
                assert_eq!(size(at), expected, "{flags:X} {named:X} {asked:?}");
            }
            delete(&mut s, handle);
        }
    }
    let least = |across: u32, down: u32| down << 16 | across;
    let handle = made(&mut s, 0x8400_0002, 300, least(500, 400), titled("Probe"));
    let at = opened(&mut s, handle, [300, 300, 310, 310], None);
    assert_eq!(at, [300, 2, 800, 402]);
    let handle = made(
        &mut s,
        0x8400_0002,
        3000,
        least(1500, 1200),
        titled("Probe"),
    );
    let at = opened(&mut s, handle, [300, 300, 310, 310], None);
    assert_eq!(at, [2, 2, 1278, 920]);
    // One that may go anywhere is as large as it asks, but no smaller than
    // its title.
    let handle = made(&mut s, 0x8400_0042, 3000, 0, titled("Probe"));
    let at = opened(&mut s, handle, [300, 300, 310, 310], None);
    assert_eq!(at, [300, 300, 388, 310]);
}

/// A window with neither border nor title has no least size, and one whose
/// title is not text little more than its icons.
#[test]
fn a_window_showing_no_text_is_as_small_as_its_icons() {
    let mut s = bar_session();
    for (flags, title_flags, named, width) in [
        (0x8400_0002, 0x19, 0, 8),
        (0x8400_0002, 0x19, 0x1_0001, 2),
        (0x8400_0002, 0x1A, 0, 4),
        (0x8400_0002, 0x1A, 0x1_0001, 2),
        (0x8500_0002, 0x1A, 0, 46),
        (0x8500_0002, 0x1A, 0x1_0001, 46),
        (0x8500_0002, 0x19, 0x1_0001, 46),
        (0x8000_0002, 0x1A, 0, 2),
    ] {
        let handle = made(&mut s, flags, 1000, named, (title_flags, [0; 3]));
        let at = opened(&mut s, handle, [300, 300, 302, 310], None);
        assert_eq!(size(at), (width, 10), "{flags:X} {title_flags:X} {named:X}");
    }
    // Down, a window that names no least of its own is four units at the
    // least, and one that names less than a pixel may be nothing.
    for (flags, named, asked, height) in [
        (0x8400_0002, 0, 0, 4),
        (0x8400_0002, 0, 2, 4),
        (0x8400_0002, 0, 6, 6),
        (0x8000_0002, 0, 2, 4),
        (0x8000_0012, 0, 0, 4),
        (0x8500_0002, 0, 2, 4),
        (0xC400_0002, 0, 0, 4),
        (0xFF00_0002, 0, 0, 118),
        (0x9400_0002, 0, 0, 118),
        (0x9000_0002, 0, 6, 118),
        (0x8400_0002, 0x1_0001, 0, 0),
        (0x9400_0002, 0x1_0001, 0, 0),
        (0xFF00_0002, 0x1_0001, 2, 2),
        (0x8000_0002, 0x2_0002, 0, 2),
    ] {
        let handle = made(&mut s, flags, 1000, named, (0x19, [0; 3]));
        let at = opened(&mut s, handle, [300, 300, 300, 300 + asked], None);
        assert_eq!(size(at).1, height, "{flags:X} {named:X} asked {asked}");
    }
    let mut words = [0; 22];
    let mut os = s.kernel.os();
    os.read_words(DEFINITION, &mut words).expect("the last");
    words[7] = 0xFF00_0002;
    words[8] |= 0xFF;
    os.write_words(DEFINITION, &words).expect("borderless");
    let handle = swi(&mut s, wimp::CREATE_WINDOW, &[0, DEFINITION])
        .expect("made")
        .r[0];
    let at = opened(&mut s, handle, [300, 300, 310, 310], None);
    assert_eq!(size(at), (10, 10));
    let at = opened(&mut s, handle, [-900, -900, 3000, 3000], None);
    assert_eq!(size(at), (1000, 960), "and the whole screen to fill");
}

#[test]
fn a_window_too_large_for_the_screen_is_fitted_where_genuine_risc_os_puts_it() {
    let mut s = bar_session();
    for (configured, flags, places) in PLACED {
        command(
            &mut s.kernel.os(),
            &format!("Configure WimpFlags {configured}"),
        )
        .expect("configured");
        let handle = made(&mut s, flags, 3000, 0, titled("Probe"));
        for (asked, place) in ASKED.into_iter().zip(places) {
            assert_eq!(
                opened(&mut s, handle, asked, None),
                place,
                "WimpFlags {configured}, {flags:X}, asked {asked:?}"
            );
        }
        delete(&mut s, handle);
    }
}

/// One nested in another keeps its furniture but its border within the
/// other's work area.
#[test]
fn a_nested_window_is_fitted_in_its_parent_s_work_area() {
    let mut s = bar_session();
    let parent = made(&mut s, 0x8400_0002, 1000, 0, titled("Probe"));
    opened(&mut s, parent, [200, 200, 800, 700], None);
    for (flags, places) in NESTED {
        let handle = made(&mut s, flags, 3000, 0, titled("Probe"));
        for (asked, place) in NESTED_ASKED.into_iter().zip(places) {
            assert_eq!(
                opened(&mut s, handle, asked, Some(parent)),
                place,
                "{flags:X}, asked {asked:?}"
            );
        }
        delete(&mut s, handle);
    }
}

/// A title is measured as its window is opened, so one its task changes
/// bounds it from then on.
#[test]
fn a_title_that_changes_bounds_its_window_as_it_is_next_opened() {
    let mut s = bar_session();
    let title = |s: &mut Session, text: &[u8]| {
        let mut os = s.kernel.os();
        os.write_terminated(TITLE, text, 13, 100).expect("its text");
    };
    title(&mut s, b"Probe");
    let indirected = (0x119, [TITLE, NONE, 100]);
    let handle = made(&mut s, 0x8400_0002, 1000, 0, indirected);
    let asked = [300, 300, 310, 310];
    assert_eq!(size(opened(&mut s, handle, asked, None)), (88, 10));
    title(&mut s, b"A longer name indeed");
    assert_eq!(visible(&mut s, handle), [300, 300, 388, 310], "until then");
    drain(&mut s);
    assert_eq!(size(opened(&mut s, handle, asked, None)), (328, 10));
    title(&mut s, b"B");
    drain(&mut s);
    assert_eq!(size(opened(&mut s, handle, asked, None)), (24, 10));
}

/// `Wimp_SetExtent` leaves an open window as it is, though it shows more than
/// there now is, until it is next opened.
#[test]
fn an_open_window_keeps_its_place_as_its_extent_changes() {
    let mut s = bar_session();
    let handle = made(&mut s, 0x8400_0002, 1000, 0, titled("Probe"));
    let mut block = vec![handle];
    block.extend([300, 300, 700, 600, 500, -400, -1].map(i32::cast_unsigned));
    s.kernel.os().write_words(BLOCK, &block).expect("the block");
    swi(&mut s, wimp::OPEN_WINDOW, &[0, BLOCK]).expect("opened");
    drain(&mut s);
    let scroll = |s: &mut Session| {
        let place = visible(s, handle);
        let mut words = [0; 2];
        let mut os = s.kernel.os();
        os.read_words(BLOCK + 20, &mut words).expect("its scroll");
        (place, words.map(u32::cast_signed))
    };
    let stood = ([300, 300, 700, 600], [500, -400]);
    for (across, down) in [(600, 500), (200, 200)] {
        let extent = [0, -down, across, 0].map(i32::cast_unsigned);
        s.kernel
            .os()
            .write_words(DEFINITION, &extent)
            .expect("its extent");
        swi(&mut s, wimp::SET_EXTENT, &[handle, DEFINITION]).expect("set");
        assert_eq!(scroll(&mut s), stood, "{across} by {down}");
    }
    assert!(poll(&mut s, NULLS_MASKED).is_err(), "nothing to draw again");
    let at = opened(&mut s, handle, [300, 300, 700, 600], None);
    assert_eq!(at, [300, 400, 500, 600]);
    assert_eq!(scroll(&mut s).1, [0, 0]);
}
