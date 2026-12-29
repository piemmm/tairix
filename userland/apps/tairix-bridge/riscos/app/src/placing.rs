//! Where a Wimp window stands on the virtual screen, which is the desktop's
//! work area (`plans/RISCOS-EMULATOR.md` §9.3): a place in OS units, up from
//! the bottom, as the desktop's pixels down from the top, and back; a move
//! told in those pixels; and the distance in them between two places.

use tairix_riscos_kernel::desktop::DesktopScreen;

/// The pixel OS unit `os` lies in, `unit` of them to one.
const fn pixel(os: i32, unit: i32) -> i32 {
    os.div_euclid(if unit < 1 { 1 } else { unit })
}

/// The OS units a pixel of `screen` is across.
#[must_use]
pub const fn unit(screen: DesktopScreen) -> i32 {
    1 << screen.eig
}

/// The top left corner of visible area `visible`.
#[must_use]
pub const fn corner([x0, _, _, y1]: [i32; 4]) -> [i32; 2] {
    [x0, y1]
}

/// Where the desktop has the point `corner` of the virtual screen `screen`,
/// in pixels: rightwards and down from the top left of the work area that is.
#[must_use]
pub fn place([x, y]: [i32; 2], screen: DesktopScreen) -> (i32, i32) {
    let unit = unit(screen);
    (
        pixel(x, unit),
        screen.height.cast_signed().saturating_sub(pixel(y, unit)),
    )
}

/// The point of the virtual screen that lies where `corner` of `before`
/// does on the desktop, once the work area is `after`.
#[must_use]
pub fn rescreened(corner: [i32; 2], before: DesktopScreen, after: DesktopScreen) -> [i32; 2] {
    let (x, y) = place(corner, before);
    let up = after.height.cast_signed().saturating_sub(y);
    [x, up].map(|pixels| pixels.saturating_mul(unit(after)))
}

/// `point`, in OS units, moved `dx` across and `dy` down in pixels `unit` OS
/// units across.
#[must_use]
pub const fn shifted([x, y]: [i32; 2], (dx, dy): (i32, i32), unit: i32) -> [i32; 2] {
    [
        x.saturating_add(dx.saturating_mul(unit)),
        y.saturating_sub(dy.saturating_mul(unit)),
    ]
}

/// `visible`, a visible area in OS units, moved as [`shifted`] moves a point.
#[must_use]
pub const fn moved([x0, y0, x1, y1]: [i32; 4], by: (i32, i32), unit: i32) -> [i32; 4] {
    let ([x0, y0], [x1, y1]) = (shifted([x0, y0], by, unit), shifted([x1, y1], by, unit));
    [x0, y0, x1, y1]
}

/// The distance in pixels `unit` OS units across, rightwards and down, from
/// point `from` to `to`.
#[must_use]
pub fn distance(from: [i32; 2], to: [i32; 2], unit: i32) -> (i32, i32) {
    let pixel = |os: i32| pixel(os, unit);
    (
        pixel(to[0]).saturating_sub(pixel(from[0])),
        pixel(from[1]).saturating_sub(pixel(to[1])),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: [i32; 2] = [100, 600];

    fn screen(width: u32, height: u32, eig: u32) -> DesktopScreen {
        DesktopScreen {
            width,
            height,
            eig,
            ..DesktopScreen::REFERENCE
        }
    }

    #[test]
    fn a_window_s_place_is_down_from_the_work_area_s_top_where_risc_os_counts_up() {
        let screen = screen(1920, 1027, 1);
        assert_eq!(corner([100, 200, 700, 600]), AT);
        assert_eq!(place(AT, screen), (50, 1027 - 300));
        assert_eq!(place([0, 2054], screen), (0, 0), "its corner");
        assert_eq!(place([-40, -10], screen), (-20, 1032), "off it");
    }

    #[test]
    fn a_place_and_a_move_meet_where_the_move_s_place_is() {
        let screen = screen(1920, 1027, 1);
        let (x, y) = place(AT, screen);
        assert_eq!(
            place(shifted(AT, (30, -7), unit(screen)), screen),
            (x + 30, y - 7),
            "so both ends of a move agree"
        );
    }

    #[test]
    fn a_window_stays_where_it_stands_as_the_work_area_changes_under_it() {
        let before = screen(1024, 700, 1);
        for after in [
            before,
            screen(1024, 660, 1),
            screen(1920, 1027, 1),
            screen(2048, 1400, 0),
        ] {
            let kept = rescreened(AT, before, after);
            assert_eq!(place(kept, after), place(AT, before), "{after:?}");
        }
        assert_eq!(rescreened(AT, before, before), AT);
    }

    #[test]
    fn a_move_and_its_distance_are_one_another_s_inverse() {
        for (by, unit) in [((5, -3), 2), ((-40, 12), 1), ((0, 0), 4)] {
            assert_eq!(
                distance(AT, shifted(AT, by, unit), unit),
                by,
                "{by:?} at {unit}"
            );
        }
    }

    #[test]
    fn an_area_moves_as_its_corners_do() {
        assert_eq!(
            moved([100, 200, 700, 600], (30, 10), 2),
            [160, 180, 760, 580]
        );
    }

    #[test]
    fn a_distance_counts_whole_pixels_of_where_each_edge_falls() {
        assert_eq!(distance([101, 599], [104, 594], 2), (2, 2));
        assert_eq!(distance([-1, 1], [0, -1], 2), (1, 1));
    }
}
