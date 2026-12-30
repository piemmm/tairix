//! Host tests of the ribbon behind the login column: what it paints, where it
//! keeps dark, the frames it asks for, and that a frame repaints only what it
//! reports.

use tairix_abi::driver::display::RefreshRate;
use tairix_geometry::{Point, Rect, Region};
use tairix_parallel::SERIAL;
use tairix_raster::Surface;
use tairix_ribbon::SKY;
use tairix_theme::motion::SceneClock;

use super::Scene;

/// The display the ribbon is paced on, and one of its scene frames.
const RATE: RefreshRate = RefreshRate::ASSUMED;
const FRAME_NS: u64 = SceneClock::frame_on(RATE);

/// A screen and a column across its upper middle, as the login screen lays
/// them out.
const SCREEN: Rect = Rect::new(0, 0, 640, 360);
const COLUMN: Rect = Rect::new(210, 20, 220, 210);

fn moving() -> Scene {
    Scene::new(SCREEN, COLUMN, (0, RATE), false, &SERIAL).expect("a ribbon")
}

/// Every pixel whose value differs between `before` and `after`.
fn changed(before: &Surface, after: &Surface) -> impl Iterator<Item = Point> {
    let (width, height) = (before.width(), before.height());
    let pairs: alloc::vec::Vec<Point> = (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .filter(|(x, y)| before.get(*x, *y) != after.get(*x, *y))
        .map(|(x, y)| {
            Point::new(
                i32::try_from(x).expect("a small screen"),
                i32::try_from(y).expect("a small screen"),
            )
        })
        .collect();
    pairs.into_iter()
}

/// Whether two regions of the screen are the same pixels, however each is cut up.
fn same_pixels(left: &Region, right: &Region) -> bool {
    let pixels = |region: &Region| -> alloc::vec::Vec<bool> {
        (SCREEN.top()..SCREEN.bottom())
            .flat_map(|y| (SCREEN.left()..SCREEN.right()).map(move |x| Point::new(x, y)))
            .map(|at| region.contains(at))
            .collect()
    };
    pixels(left) == pixels(right)
}

#[test]
fn the_ribbon_is_painted_as_it_is_raised_and_keeps_the_column_dark() {
    let scene = moving();
    let layer = scene.layer();
    let sky = SKY.premultiply();
    let lit = (0..SCREEN.height)
        .flat_map(|y| (0..SCREEN.width).map(move |x| (x, y)))
        .filter(|(x, y)| layer.get(*x, *y) != Some(sky))
        .count();
    assert!(lit > 0, "the ribbon shows");
    for y in 20..230 {
        for x in 210..430 {
            assert_eq!(layer.get(x, y), Some(sky), "light at ({x}, {y})");
        }
    }
}

#[test]
fn a_moving_ribbon_asks_for_its_frames_and_a_still_one_for_none() {
    let scene = moving();
    assert_eq!(scene.due_in(0), Some(FRAME_NS));
    assert_eq!(scene.due_in(FRAME_NS / 2), Some(FRAME_NS - FRAME_NS / 2));
    assert_eq!(
        scene.due_in(FRAME_NS * 3),
        Some(0),
        "an overdue frame is due now"
    );

    let mut still = Scene::new(SCREEN, COLUMN, (0, RATE), true, &SERIAL).expect("a ribbon");
    assert_eq!(still.due_in(0), None);
    still.advance(u64::MAX, RATE, &SERIAL);
    assert!(still.damage().is_empty(), "a still ribbon never moves");
}

#[test]
fn an_early_wake_moves_nothing() {
    let mut scene = moving();
    let before = scene.layer().clone();
    scene.advance(FRAME_NS - 1, RATE, &SERIAL);
    assert!(scene.damage().is_empty());
    assert_eq!(changed(&before, scene.layer()).count(), 0, "it repainted");
}

/// A frame repaints the ribbon's layer only within the damage it reports, so
/// composing that damage and nothing else leaves no stale pixel on screen.
#[test]
fn a_frame_repaints_only_what_it_reports() {
    let mut scene = moving();
    let mut now = 0;
    for _ in 0..12 {
        now += FRAME_NS;
        let before = scene.layer().clone();
        scene.shown();
        scene.advance(now, RATE, &SERIAL);
        let damage = scene.damage();
        assert!(!damage.is_empty(), "a frame moved the ribbon");
        for pixel in changed(&before, scene.layer()) {
            assert!(
                damage.rects().iter().any(|rect| rect.contains(pixel)),
                "{pixel:?} changed outside the damage"
            );
        }
        assert_eq!(
            scene.due_in(now),
            Some(FRAME_NS),
            "the next frame a frame on"
        );
    }
}

/// Frames of the ribbon a busy display never took are owed with the next it does:
/// what each of them moved adds up until it is shown.
#[test]
fn what_moved_adds_up_until_it_is_shown() {
    let (mut unshown, mut shown) = (moving(), moving());
    let mut moved = Region::new();
    for frame in 1..=5 {
        let now = frame * 20 * FRAME_NS;
        unshown.advance(now, RATE, &SERIAL);
        shown.advance(now, RATE, &SERIAL);
        let last = shown.damage().clone();
        shown.shown();
        assert!(shown.damage().is_empty(), "nothing is owed twice");
        moved.add_region(&last);
        assert!(same_pixels(unshown.damage(), &moved), "frame {frame}");
        if frame > 1 {
            assert!(!same_pixels(&last, &moved), "frame {frame} moved it all");
        }
    }
}

#[test]
fn an_empty_screen_has_no_ribbon() {
    assert!(Scene::new(Rect::new(0, 0, 0, 360), COLUMN, (0, RATE), false, &SERIAL).is_none());
}
