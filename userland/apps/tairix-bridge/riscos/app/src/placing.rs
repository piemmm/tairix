//! Where a Wimp window stands on the virtual screen as the desktop places it
//! (`plans/RISCOS-EMULATOR.md` §9.3): a move told in the desktop's pixels
//! carried into OS units, and the distance in pixels between two places.

/// `visible`, a visible area in OS units, moved `dx` across and `dy` down in
/// pixels `unit` OS units across.
#[must_use]
pub const fn moved(visible: [i32; 4], (dx, dy): (i32, i32), unit: i32) -> [i32; 4] {
    let (across, down) = (dx.saturating_mul(unit), dy.saturating_mul(unit));
    let [x0, y0, x1, y1] = visible;
    [
        x0.saturating_add(across),
        y0.saturating_sub(down),
        x1.saturating_add(across),
        y1.saturating_sub(down),
    ]
}

/// The distance in pixels `unit` OS units across, rightwards and down, from
/// visible area `from` to `to`.
#[must_use]
pub fn distance(from: [i32; 4], to: [i32; 4], unit: i32) -> (i32, i32) {
    let pixel = |os: i32| os.div_euclid(unit.max(1));
    (pixel(to[0]) - pixel(from[0]), pixel(from[3]) - pixel(to[3]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: [i32; 4] = [100, 200, 700, 600];

    #[test]
    fn a_move_and_its_distance_are_one_another_s_inverse() {
        for (by, unit) in [((5, -3), 2), ((-40, 12), 1), ((0, 0), 4)] {
            assert_eq!(
                distance(AT, moved(AT, by, unit), unit),
                by,
                "{by:?} at {unit}"
            );
        }
    }

    #[test]
    fn a_refused_move_is_taken_back_by_its_own_distance_reversed() {
        let unit = 2;
        let asked = moved(AT, (30, 10), unit);
        let (dx, dy) = distance(AT, asked, unit);
        assert_eq!(moved(asked, (-dx, -dy), unit), AT);
    }

    #[test]
    fn a_distance_counts_whole_pixels_of_where_each_edge_falls() {
        assert_eq!(distance([101, 0, 0, 599], [104, 0, 0, 594], 2), (2, 2));
        assert_eq!(distance([-1, 0, 0, 1], [0, 0, 0, -1], 2), (1, 1));
    }
}
