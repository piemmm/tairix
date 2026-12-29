//! What is drawn on a backdrop, against drawings laid out by hand and a
//! plain search of drawings made at random.

use alloc::string::String;
use alloc::vec::Vec;

use super::*;

const GROUND: u32 = 0x0077_7777;
const INK: u32 = 0x0012_3456;

/// A surface held on the host, its reads counted.
struct Sheet {
    width: usize,
    pixels: Vec<u32>,
    read: usize,
}

impl Sheet {
    fn blank(width: usize, height: usize) -> Self {
        Self {
            width,
            pixels: alloc::vec![GROUND; width * height],
            read: 0,
        }
    }

    /// One with `rows` drawn on it, ground at each full stop.
    fn of(rows: &[&str]) -> Self {
        let mut sheet = Self::blank(rows[0].len(), rows.len());
        for (y, row) in rows.iter().enumerate() {
            sheet.draw((0, y), row);
        }
        sheet
    }

    fn draw(&mut self, (x, y): (usize, usize), row: &str) {
        for (at, mark) in row.bytes().enumerate() {
            self.pixels[y * self.width + x + at] = if mark == b'.' { GROUND } else { INK };
        }
    }

    fn height(&self) -> usize {
        self.pixels.len() / self.width
    }

    fn backdrop(&self) -> Backdrop {
        Backdrop::new(GROUND, (len32(self.width), len32(self.height()))).expect("memory")
    }

    fn settle(&mut self, backdrop: &mut Backdrop) -> Option<bool> {
        backdrop.settle(|(x, y), out| {
            let at = y as usize * self.width + x as usize;
            out.copy_from_slice(&self.pixels[at..at + out.len()]);
            self.read += out.len();
            true
        })
    }

    /// What shows of it, a mark at each pixel that does.
    fn shown(&self, backdrop: &Backdrop) -> Vec<String> {
        (0..self.height())
            .map(|y| {
                let mut row = self.pixels[y * self.width..][..self.width].to_vec();
                let drawn = row.clone();
                backdrop.shade(len32(y), 0, &mut row);
                row.iter()
                    .zip(drawn)
                    .map(|(&pixel, drawn)| match pixel {
                        0 => '.',
                        _ if pixel != OPAQUE | crate::surface::rgb(drawn) => '?',
                        _ if drawn == GROUND => 'g',
                        _ => '#',
                    })
                    .collect()
            })
            .collect()
    }
}

/// The rows of its picture `backdrop` has yet to have shown again.
fn changed(backdrop: &mut Backdrop) -> Vec<usize> {
    let rows = backdrop.changed().iter_ones().collect();
    backdrop.changed().fill(false);
    rows
}

#[test]
fn what_is_drawn_shows_with_the_ground_it_encloses_and_no_other() {
    let mut sheet = Sheet::of(&[
        "..............",
        "..###..###.#..",
        "..#.#..#...##.",
        "..#.#..#.#.#.#",
        "..###..###.##.",
        "...........#..",
        "..#...........",
        ".#.#..........",
        "..#...........",
    ]);
    let mut backdrop = sheet.backdrop();
    assert_eq!(backdrop.picture(), None);
    assert_eq!(sheet.settle(&mut backdrop), Some(true));
    assert_eq!(
        sheet.shown(&backdrop),
        [
            "..............",
            "..###..###.#..",
            "..#g#..#...##.",
            "..#g#..#.#.#g#",
            "..###..###.##.",
            "...........#..",
            "..#...........",
            ".#g#..........",
            "..#...........",
        ],
        "a corner lets nothing through, and an opening lets all"
    );
}

#[test]
fn nothing_drawn_shows_nothing_and_leaves_no_picture() {
    let mut sheet = Sheet::blank(40, 40);
    let mut backdrop = sheet.backdrop();
    assert_eq!(sheet.settle(&mut backdrop), Some(false));
    assert_eq!(backdrop.picture(), None);
    assert!(!backdrop.is_touched());
    assert_eq!(sheet.settle(&mut backdrop), Some(false));
    assert_eq!(sheet.read, 1600, "looked at once");
}

#[test]
fn a_row_broken_up_past_what_is_kept_is_a_picture_shown_whole() {
    let mut sheet = Sheet::blank(400, 3);
    sheet.draw((10, 1), &"#.".repeat(RUNS_MOST));
    sheet.draw((10, 0), &"#.".repeat(RUNS_MOST + 1));
    let mut backdrop = sheet.backdrop();
    assert_eq!(sheet.settle(&mut backdrop), Some(true));
    let shown = sheet.shown(&backdrop);
    assert_eq!(shown[0].matches('g').count(), RUNS_MOST);
    assert_eq!(shown[1].matches('g').count(), 0, "each gap opens below");
}

#[test]
fn only_what_was_drawn_on_is_looked_at_and_only_what_changed_shown_again() {
    let mut sheet = Sheet::of(&[
        "..............",
        "..####........",
        "..#..#...#....",
        "..#..#...#....",
        "..#.##........",
        "..............",
    ]);
    let mut backdrop = sheet.backdrop();
    assert_eq!(sheet.settle(&mut backdrop), Some(true));
    assert_eq!(changed(&mut backdrop).len(), STEP as usize, "all of it");
    sheet.read = 0;
    // The gap at the foot closed, so the rows above it show their ground.
    sheet.draw((3, 4), "#");
    backdrop.touch(Rect::new(3, 4, 5, 5));
    assert_eq!(sheet.settle(&mut backdrop), Some(false));
    assert_eq!(sheet.read, 2);
    assert_eq!(sheet.shown(&backdrop)[2], "..#gg#...#....");
    assert_eq!(changed(&mut backdrop), [2, 3, 4]);
    // One of two drawings on a row rubbed out, the other kept.
    sheet.draw((8, 2), "...");
    backdrop.touch(Rect::new(8, 2, 11, 3));
    assert_eq!(sheet.settle(&mut backdrop), Some(false));
    assert_eq!(sheet.shown(&backdrop)[2], "..#gg#........");
    assert_eq!(changed(&mut backdrop), [2]);
}

#[test]
fn the_picture_follows_the_drawing_a_step_at_a_time_and_seldom_changes_size() {
    let mut sheet = Sheet::blank(400, 100);
    let mut backdrop = sheet.backdrop();
    let mut last = None;
    for x in (40..300).step_by(4) {
        sheet.pixels.fill(GROUND);
        for y in 60..98 {
            sheet.draw((x, y), &"#".repeat(64));
        }
        backdrop.touch(Rect::new(0, 60, 400, 98));
        let moved = sheet.settle(&mut backdrop).expect("settled");
        let picture = backdrop.picture().expect("a drawing");
        assert_eq!(moved, last != Some(picture), "told as it moves alone");
        last = Some(picture);
        assert_eq!((picture.x, picture.y), (len32(x) / STEP * STEP, 32));
        assert_eq!(
            (picture.width, picture.height),
            (96, 96),
            "a step past each end where the drawing needs it, and kept"
        );
    }
    sheet.pixels.fill(GROUND);
    sheet.draw((200, 70), "##");
    backdrop.touch(Rect::new(0, 60, 400, 98));
    assert_eq!(sheet.settle(&mut backdrop), Some(true));
    let small = backdrop.picture().expect("a drawing");
    assert_eq!(
        (small.x, small.y, small.width, small.height),
        (192, 64, 32, 32)
    );
    // Rubbed out, it is left where it was, showing nothing.
    let _ = changed(&mut backdrop);
    sheet.pixels.fill(GROUND);
    backdrop.touch(Rect::new(200, 70, 202, 71));
    assert_eq!(sheet.settle(&mut backdrop), Some(false));
    assert_eq!(backdrop.picture(), Some(small));
    assert_eq!(changed(&mut backdrop), [6]);
}

#[test]
fn one_laid_in_another_ground_is_looked_at_whole_for_that() {
    let mut sheet = Sheet::of(&["....", ".##.", "...."]);
    let mut backdrop = sheet.backdrop();
    assert_eq!(sheet.settle(&mut backdrop), Some(true));
    let other = GROUND ^ 0x0F0F;
    for pixel in &mut sheet.pixels {
        if *pixel == GROUND {
            *pixel = other | 0xFF00_0000;
        }
    }
    backdrop.laid_again(other);
    sheet.read = 0;
    assert_eq!(sheet.settle(&mut backdrop), Some(false));
    assert_eq!(sheet.read, 12);
    let mut row = sheet.pixels[4..8].to_vec();
    backdrop.shade(1, 0, &mut row);
    assert_eq!(
        row.iter().map(|&pixel| pixel >> 24).collect::<Vec<_>>(),
        [0, 0xFF, 0xFF, 0],
        "whatever a pixel's spare byte holds"
    );
}

#[test]
fn one_that_could_not_be_read_is_all_looked_at_again() {
    let mut sheet = Sheet::of(&["....", ".##.", "...."]);
    let mut backdrop = sheet.backdrop();
    assert_eq!(sheet.settle(&mut backdrop), Some(true));
    let _ = changed(&mut backdrop);
    backdrop.touch(Rect::new(0, 0, 1, 1));
    assert_eq!(backdrop.settle(|_, _| false), None);
    assert!(backdrop.is_touched());
    sheet.read = 0;
    assert_eq!(sheet.settle(&mut backdrop), Some(false));
    assert_eq!(sheet.read, 12);
    assert_eq!(changed(&mut backdrop), [0, 1, 2]);
}

/// What shows of `sheet` found by a plain search over its ground from its
/// edges.
fn searched(sheet: &Sheet) -> Vec<String> {
    let (width, height) = (sheet.width, sheet.height());
    let ground = |x: usize, y: usize| sheet.pixels[y * width + x] == GROUND;
    let mut open = alloc::vec![false; width * height];
    let mut ahead: Vec<(usize, usize)> = (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .filter(|&(x, y)| x == 0 || y == 0 || x + 1 == width || y + 1 == height)
        .collect();
    while let Some((x, y)) = ahead.pop() {
        if x >= width || y >= height || !ground(x, y) || open[y * width + x] {
            continue;
        }
        open[y * width + x] = true;
        let beside = [
            (x.wrapping_sub(1), y),
            (x + 1, y),
            (x, y.wrapping_sub(1)),
            (x, y + 1),
        ];
        ahead.extend(beside);
    }
    let mark = |x, y| match (ground(x, y), open[y * width + x]) {
        (true, true) => '.',
        (true, false) => 'g',
        _ => '#',
    };
    (0..height)
        .map(|y| (0..width).map(|x| mark(x, y)).collect())
        .collect()
}

#[test]
fn drawings_made_a_piece_at_a_time_show_what_a_search_of_them_finds() {
    let mut seed = 0x2545_F491_4F6C_DD1D_u64;
    let mut any = |most: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        usize::try_from(seed % most as u64).expect("small")
    };
    for _ in 0..200 {
        let (width, height) = (1 + any(40), 1 + any(24));
        let mut sheet = Sheet::blank(width, height);
        let mut backdrop = sheet.backdrop();
        for _ in 0..12 {
            let (x, y) = (any(width), any(height));
            let (across, down) = (1 + any(width - x), 1 + any(height - y));
            let thick = any(3);
            for row in y..y + down {
                for column in x..x + across {
                    let rim =
                        column == x || row == y || column + 1 == x + across || row + 1 == y + down;
                    let ink = match thick {
                        0 => rim,
                        1 => any(2) == 0,
                        _ => false,
                    };
                    sheet.pixels[row * width + column] = if ink { INK } else { GROUND };
                }
            }
            let [x0, y0, x1, y1] = [x, y, x + across, y + down].map(|at| len32(at).cast_signed());
            backdrop.touch(Rect::new(x0, y0, x1, y1));
            if any(3) > 0 {
                assert!(sheet.settle(&mut backdrop).is_some());
                assert_eq!(sheet.shown(&backdrop), searched(&sheet));
            }
        }
    }
}
