//! What is said is what was heard, in words that fit their plate.

use super::*;

const MS: u64 = tairix_abi::time::NANOS_PER_MILLI;

fn hand(percent: u32) -> Hand {
    Hand {
        title: BitmapFont::monospace(22 * percent / 100),
        font: BitmapFont::monospace(14 * percent / 100),
        scale: Scale::from_percent(percent).expect("a scale"),
    }
}

#[test]
fn frames_are_counted_over_as_long_as_what_is_said_stands() {
    let mut heard = Heard::default();
    let mut said = alloc::vec::Vec::new();
    for frame in 0..=60 {
        let now = 5_000 * MS + frame * NANOS_PER_SEC_U64 / 60;
        said.extend(heard.hear((12 * MS, 9 * MS), 200_000 + frame, now));
    }
    assert_eq!(said.len(), 2, "twice in a second");
    for speed in said {
        assert!((595..=605).contains(&speed.tenths), "{speed:?}");
        assert_eq!((speed.device, speed.cores), (12 * MS, 9 * MS));
    }
}

#[test]
fn a_while_with_nothing_shown_is_not_counted() {
    let mut heard = Heard::default();
    assert_eq!(heard.hear((MS, MS), 1, 0), None);
    heard.forget();
    assert_eq!(heard.hear((MS, MS), 1, 60 * NANOS_PER_SEC_U64), None);
}

#[test]
fn speeds_read_plainly() {
    let speed = Speed {
        tenths: 596,
        device: 12_340_000,
        cores: 9_870_000,
        triangles: 1_203_456,
    };
    let sizes = ((800, 450), (1280, 720));
    assert_eq!(
        told(&speed, sizes, 4),
        [
            "60 frames a second",
            "GPU 12.3 ms   CPU 9.9 ms on 4 cores",
            "1280 \u{d7} 720, from 800 \u{d7} 450",
            "1,203,456 triangles",
        ]
    );
    let whole = ((1280, 720), (1280, 720));
    let [_, cores, ..] = told(&speed, whole, 1);
    assert_eq!(cores, "GPU 12.3 ms   CPU 9.9 ms on 1 core");
    assert_eq!(pictured(whole, 14), ["1280 \u{d7} 720", "14 triangles"]);
    assert_eq!(grouped(0), "0");
    assert_eq!(grouped(999), "999");
    assert_eq!(grouped(1_000), "1,000");
}

/// Pixels of `plate` that `wanted` picks out.
fn count(plate: &Surface, wanted: impl Fn(&tairix_raster::Pixel) -> bool) -> usize {
    plate.pixels().iter().filter(|pixel| wanted(pixel)).count()
}

#[test]
fn a_plate_lets_what_lies_behind_it_through_and_its_words_do_not() {
    for percent in [100, 200] {
        let hand = hand(percent);
        let plate = hand
            .speed(&Speed::default(), ((1, 1), (1, 1)), 4)
            .expect("a plate");
        assert!(count(&plate, |pixel| pixel.a == PLATE.a) > 0);
        assert!(count(&plate, |pixel| pixel.a == 255) > 100, "no words");
        let corner = plate.pixels().first().expect("a pixel");
        assert_eq!(corner.a, 0, "its corners are round");
    }
}

/// The bar grows with the share that is made, and never past its track.
#[test]
fn the_bar_says_how_much_is_made() {
    let hand = hand(100);
    let bar = |share| {
        let plate = hand.making(share).expect("a plate");
        let (width, height) = (plate.width() as usize, plate.height() as usize);
        let row = height - PAD as usize - BAR as usize / 2;
        let row = &plate.pixels()[row * width..][..width];
        let gold = |pixel: &&tairix_raster::Pixel| pixel.r > 200 && pixel.b < 150;
        row.iter().filter(gold).count()
    };
    let track = (WIDE - 2 * PAD) as usize;
    assert_eq!(bar(0.0), 0);
    let half = bar(0.5);
    assert!(half.abs_diff(track / 2) <= 2, "{half} of {track}");
    assert!(bar(1.0).abs_diff(track) <= 2);
    assert_eq!(bar(7.0), bar(1.0), "no more than all of it");
    assert_eq!(bar(f32::NAN), 0);
}

/// Held, there is no speed to tell: the plate says so, and how large the picture is.
#[test]
fn a_picture_held_is_told_in_fewer_lines() {
    let hand = hand(100);
    let sizes = ((640, 360), (1280, 720));
    let held = hand.held(sizes, 2_000).expect("a plate");
    let moving = hand.speed(&Speed::default(), sizes, 4).expect("a plate");
    assert_eq!(held.height() + hand.font.line_height(), moving.height());
    assert!(count(&held, |pixel| pixel.a == 255) > 100, "no words");
}
