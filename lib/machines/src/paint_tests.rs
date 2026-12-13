//! Unit tests for painting a window's damage and owing it.

use alloc::vec::Vec;
use core::cell::Cell;

use tairix_abi::driver::display::{DamageRect, DisplayFormat, DisplayMode};
use tairix_geometry::{Rect, Region};
use tairix_raster::{Color, Surface};
use tairix_window::Owed;

use super::{owe_painted, repaint, repaint_once};

/// A window 64 by 32.
const MODE: DisplayMode = DisplayMode {
    width_px: 64,
    height_px: 32,
    stride_bytes: 64 * DisplayFormat::Rgba8888.bytes_per_pixel(),
    format: DisplayFormat::Rgba8888,
};

/// What the window owes once its turns are folded in, as its rectangles.
fn owed_parts(owed: &mut Owed) -> Option<Vec<DamageRect>> {
    owed.take(&MODE).map(|parts| parts.rects().to_vec())
}

/// `rects` as damage.
fn damage(rects: &[Rect]) -> Region {
    let mut damage = Region::new();
    for &rect in rects {
        damage.add(rect);
    }
    damage
}

/// A black surface the shape of the window.
fn black() -> Surface {
    let mut surface = Surface::new(MODE.width_px, MODE.height_px).expect("a small surface");
    surface.fill(Color::rgb(0, 0, 0));
    surface
}

/// The defect: a turn that drew nothing owed the whole window, so a window
/// presenting once a turn presented itself whole on every turn.
#[test]
fn a_turn_that_painted_nothing_owes_nothing() {
    let (mut surface, mut owed, renders) = (black(), Owed::new(), Cell::new(0));
    repaint(&MODE, &mut surface, &mut owed, &Region::new(), |_| {
        renders.set(renders.get() + 1);
    });
    assert_eq!(owed_parts(&mut owed), None);
    repaint_once(&MODE, &mut surface, &mut owed, &Region::new(), |_| {
        renders.set(renders.get() + 1);
    });
    assert_eq!(owed_parts(&mut owed), None);
    owe_painted(&mut owed, &MODE, &Region::new());
    assert_eq!(owed_parts(&mut owed), None);
    assert_eq!(renders.get(), 0, "nothing was painted");
}

/// A damaged turn paints under each rect, or once under their bounds, and
/// owes exactly what it damaged, cut to the window.
#[test]
fn a_damaged_turn_paints_and_owes_exactly_its_damage() {
    let rects = [Rect::new(2, 2, 4, 4), Rect::new(60, 20, 10, 4)];
    let due = [
        DamageRect {
            x: 2,
            y: 2,
            width_px: 4,
            height_px: 4,
        },
        DamageRect {
            x: 60,
            y: 20,
            width_px: 4,
            height_px: 4,
        },
    ];
    let red = Color::rgb(0xFF, 0, 0);

    let (mut surface, mut owed, renders) = (black(), Owed::new(), Cell::new(0));
    repaint(&MODE, &mut surface, &mut owed, &damage(&rects), |surface| {
        renders.set(renders.get() + 1);
        surface.fill(red);
    });
    assert_eq!(renders.get(), 2, "once under each rect");
    assert_eq!(owed_parts(&mut owed), Some(Vec::from(due)));
    assert_eq!(surface.get(3, 3), Some(red.premultiply()));
    assert_eq!(
        surface.get(10, 10),
        Some(Color::rgb(0, 0, 0).premultiply()),
        "nothing beside the damage was painted"
    );

    let (mut surface, mut owed, renders) = (black(), Owed::new(), Cell::new(0));
    repaint_once(&MODE, &mut surface, &mut owed, &damage(&rects), |surface| {
        renders.set(renders.get() + 1);
        surface.fill(red);
    });
    assert_eq!(renders.get(), 1, "once under the bounds");
    assert_eq!(owed_parts(&mut owed), Some(Vec::from(due)));
}

/// What turns painted adds up until the window presents, and a turn that
/// painted nothing between them adds nothing.
#[test]
fn painted_turns_add_up_until_the_window_presents() {
    let mut owed = Owed::new();
    owe_painted(&mut owed, &MODE, &damage(&[Rect::new(0, 0, 8, 8)]));
    owe_painted(&mut owed, &MODE, &Region::new());
    owe_painted(&mut owed, &MODE, &damage(&[Rect::new(40, 16, 8, 8)]));
    assert_eq!(
        owed_parts(&mut owed),
        Some(Vec::from([
            DamageRect {
                x: 0,
                y: 0,
                width_px: 8,
                height_px: 8,
            },
            DamageRect {
                x: 40,
                y: 16,
                width_px: 8,
                height_px: 8,
            },
        ]))
    );
    assert_eq!(
        owed_parts(&mut owed),
        None,
        "presenting leaves nothing owed"
    );
}
