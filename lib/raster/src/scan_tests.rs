//! Unit tests for the shared scan converter, exercised through the surface
//! fill entry points it serves.

use alloc::vec;
use alloc::vec::Vec;

use tairix_util::mathf;

use super::FillRule;
use crate::artwork::{Group, Layer, Node};
use crate::color::{Color, Pixel};
use crate::paint::{Gradient, GradientKind, GradientStop, Paint, Pattern, SpreadMethod, TileFold};
use crate::resample::Region;
use crate::surface::{Canvas, Surface};
use tairix_bezier::Affine;

const RED: Color = Color::rgb(255, 0, 0);
const BLACK: Color = Color::rgb(0, 0, 0);
const WHITE: Color = Color::rgb(255, 255, 255);

/// A `size`×`size` square with its top-left corner at `(at, at)`, wound
/// clockwise.
fn square(at: i32, size: i32) -> Vec<(i32, i32)> {
    vec![
        (at, at),
        (at + size, at),
        (at + size, at + size),
        (at, at + size),
    ]
}

/// The same square wound the other way, which is what tells the non-zero rule
/// a contour is a hole.
fn reversed_square(at: i32, size: i32) -> Vec<(i32, i32)> {
    let mut points = square(at, size);
    points.reverse();
    points
}

/// A regular `points`-gon inscribed in a circle of `radius` about
/// `(centre, centre)` — a stand-in for a flattened curve.
fn circle(centre: i32, radius: i32, points: u32) -> Vec<(i32, i32)> {
    (0..points)
        .map(|step| {
            let angle = 2.0 * core::f64::consts::PI * f64::from(step) / f64::from(points);
            let radius = f64::from(radius);
            (
                centre + mathf::round_i32(radius * mathf::cos(angle)),
                centre + mathf::round_i32(radius * mathf::sin(angle)),
            )
        })
        .collect()
}

#[test]
fn a_square_with_a_hole_is_hollow_under_even_odd() {
    let mut surface = Surface::new(16, 16).expect("allocates");
    let contours = vec![square(0, 16), square(4, 8)];
    surface.fill_contours(&contours, 16, FillRule::EvenOdd, &Paint::Solid(RED));

    assert_eq!(surface.get(1, 1), Some(RED.premultiply()), "the ring fills");
    assert_eq!(
        surface.get(8, 8),
        Some(Pixel::TRANSPARENT),
        "the hole stays empty"
    );
}

#[test]
fn a_hole_wound_the_same_way_fills_solid_under_non_zero() {
    // Two contours winding the same way accumulate to two, never back to
    // zero, so the non-zero rule sees one solid shape.
    let mut surface = Surface::new(16, 16).expect("allocates");
    let contours = vec![square(0, 16), square(4, 8)];
    surface.fill_contours(&contours, 16, FillRule::NonZero, &Paint::Solid(RED));

    assert!(
        surface.pixels().iter().all(|p| *p == RED.premultiply()),
        "every pixel must be filled"
    );
}

#[test]
fn a_hole_wound_the_other_way_is_hollow_under_non_zero() {
    let mut surface = Surface::new(16, 16).expect("allocates");
    let contours = vec![square(0, 16), reversed_square(4, 8)];
    surface.fill_contours(&contours, 16, FillRule::NonZero, &Paint::Solid(RED));

    assert_eq!(surface.get(1, 1), Some(RED.premultiply()));
    assert_eq!(surface.get(8, 8), Some(Pixel::TRANSPARENT));
    // The hole's own edge is where the two windings meet: it must be a clean
    // boundary, not a doubled fringe.
    assert_eq!(surface.get(3, 8), Some(RED.premultiply()));
    assert_eq!(surface.get(4, 8), Some(Pixel::TRANSPARENT));
}

#[test]
fn two_disjoint_contours_both_fill() {
    let mut surface = Surface::new(16, 16).expect("allocates");
    let contours = vec![square(1, 4), square(10, 4)];
    for rule in [FillRule::NonZero, FillRule::EvenOdd] {
        surface.fill(Color::TRANSPARENT);
        surface.fill_contours(&contours, 16, rule, &Paint::Solid(RED));
        assert_eq!(surface.get(2, 2), Some(RED.premultiply()), "{rule:?}");
        assert_eq!(surface.get(11, 11), Some(RED.premultiply()), "{rule:?}");
        assert_eq!(surface.get(7, 7), Some(Pixel::TRANSPARENT), "{rule:?}");
    }
}

#[test]
fn an_empty_contour_list_or_a_degenerate_contour_draws_nothing() {
    let mut surface = Surface::new(8, 8).expect("allocates");
    surface.fill_contours(&[], 8, FillRule::NonZero, &Paint::Solid(RED));
    let two_points = vec![vec![(0, 0), (8, 8)]];
    surface.fill_contours(&two_points, 8, FillRule::NonZero, &Paint::Solid(RED));
    let empty = vec![Vec::new()];
    surface.fill_contours(&empty, 8, FillRule::NonZero, &Paint::Solid(RED));
    assert!(surface.pixels().iter().all(|p| *p == Pixel::TRANSPARENT));
}

#[test]
fn a_degenerate_contour_beside_a_real_one_does_not_disturb_it() {
    let mut surface = Surface::new(8, 8).expect("allocates");
    let contours = vec![vec![(0, 0), (8, 0)], square(0, 8)];
    surface.fill_contours(&contours, 8, FillRule::NonZero, &Paint::Solid(RED));
    assert!(surface.pixels().iter().all(|p| *p == RED.premultiply()));
}

#[test]
fn a_zero_design_grid_is_read_as_one() {
    let mut surface = Surface::new(4, 4).expect("allocates");
    let contours = vec![square(0, 1)];
    surface.fill_contours(&contours, 0, FillRule::NonZero, &Paint::Solid(RED));
    assert!(surface.pixels().iter().all(|p| *p == RED.premultiply()));
}

#[test]
fn a_horizontal_edge_produces_no_spurious_crossing() {
    // A contour that runs flat along a sample row would, if its horizontal
    // edges were counted, toggle the inside state there and leave a bright or
    // missing line across the shape.
    let mut surface = Surface::new(8, 8).expect("allocates");
    let stepped = vec![vec![(0, 0), (8, 0), (8, 4), (4, 4), (4, 8), (0, 8)]];
    surface.fill_contours(&stepped, 8, FillRule::NonZero, &Paint::Solid(RED));
    for y in 0..8 {
        for x in 0..8 {
            let inside = y < 4 || x < 4;
            let want = if inside {
                RED.premultiply()
            } else {
                Pixel::TRANSPARENT
            };
            assert_eq!(surface.get(x, y), Some(want), "pixel ({x}, {y})");
        }
    }
}

#[test]
fn a_diagonal_edge_is_anti_aliased() {
    let mut surface = Surface::new(8, 8).expect("allocates");
    let triangle = vec![vec![(0, 0), (8, 0), (0, 8)]];
    surface.fill_contours(&triangle, 8, FillRule::NonZero, &Paint::Solid(RED));

    let edge = surface.get(3, 4).expect("in bounds");
    assert!(
        edge.a > 0 && edge.a < 255,
        "the diagonal must be partially covered: {edge:?}"
    );
    assert_eq!(surface.get(0, 0), Some(RED.premultiply()));
    assert_eq!(surface.get(7, 7), Some(Pixel::TRANSPARENT));
}

#[test]
fn a_gradient_paints_its_ends_and_midpoint() {
    // The ramp is authored in the contours' own design coordinates, so the
    // transform into canonical space is what places it across the shape.
    let mut surface = Surface::new(16, 1).expect("allocates");
    let contours = vec![square(0, 16)];
    let paint = Paint::Gradient(Gradient {
        kind: GradientKind::Linear,
        stops: vec![
            GradientStop {
                offset: 0.0,
                color: BLACK,
            },
            GradientStop {
                offset: 1.0,
                color: WHITE,
            },
        ],
        spread: SpreadMethod::Pad,
        to_gradient: Affine::scale(1.0 / 16.0, 1.0),
    });
    surface.fill_contours(&contours, 16, FillRule::NonZero, &paint);

    // Pixel centres sit half a design unit in, so the first and last pixels
    // are a half-step inside the ramp rather than exactly at its ends.
    let first = surface.get(0, 0).expect("in bounds");
    let middle = surface.get(8, 0).expect("in bounds");
    let last = surface.get(15, 0).expect("in bounds");
    assert_eq!(first.a, 255);
    assert_eq!(first.r, 8, "half a design unit into the ramp");
    assert_eq!(middle.r, 135, "8.5 of 16 design units along");
    assert_eq!(last.r, 247, "half a design unit short of the end");
}

#[test]
fn a_gradient_is_sampled_per_pixel_in_both_axes() {
    let mut surface = Surface::new(8, 8).expect("allocates");
    let contours = vec![square(0, 8)];
    let paint = Paint::Gradient(Gradient {
        kind: GradientKind::Linear,
        stops: vec![
            GradientStop {
                offset: 0.0,
                color: BLACK,
            },
            GradientStop {
                offset: 1.0,
                color: WHITE,
            },
        ],
        spread: SpreadMethod::Pad,
        // A ramp running down the shape rather than across it: the pixel
        // centre's y must reach the paint, not just its x.
        to_gradient: Affine::rotate_degrees(-90.0).then(Affine::scale(1.0 / 8.0, 1.0)),
    });
    surface.fill_contours(&contours, 8, FillRule::NonZero, &paint);

    let top = surface.get(4, 0).expect("in bounds");
    let bottom = surface.get(4, 7).expect("in bounds");
    assert!(top.r < bottom.r, "the ramp must run downward: {top:?}");
    // Every pixel of a row shares the row's colour.
    assert_eq!(surface.get(0, 3), surface.get(7, 3));
}

#[test]
fn a_gradient_with_no_stops_paints_nothing() {
    let mut surface = Surface::new(4, 4).expect("allocates");
    let paint = Paint::Gradient(Gradient {
        kind: GradientKind::Linear,
        stops: Vec::new(),
        spread: SpreadMethod::Pad,
        to_gradient: Affine::IDENTITY,
    });
    surface.fill_contours(&[square(0, 4)], 4, FillRule::NonZero, &paint);
    assert!(surface.pixels().iter().all(|p| *p == Pixel::TRANSPARENT));
}

#[test]
fn a_contour_of_several_thousand_points_fills_correctly() {
    // A flattened curve is thousands of short edges. The scan converter costs
    // the edges once per sample row rather than once per sub-sample, which is
    // what makes this shape drawable at all.
    let mut surface = Surface::new(64, 64).expect("allocates");
    // A design grid finer than the surface, so the vertices land between
    // pixel boundaries and the rim is a genuine anti-aliased curve rather than
    // a rectilinear staircase.
    let contours = vec![circle(512, 480, 4096)];
    surface.fill_contours(&contours, 1024, FillRule::NonZero, &Paint::Solid(RED));

    assert_eq!(surface.get(32, 32), Some(RED.premultiply()), "the centre");
    assert_eq!(
        surface.get(32, 5),
        Some(RED.premultiply()),
        "inside the top"
    );
    assert_eq!(surface.get(0, 0), Some(Pixel::TRANSPARENT), "the corner");
    assert_eq!(
        surface.get(63, 63),
        Some(Pixel::TRANSPARENT),
        "the far corner"
    );

    let partial = surface
        .pixels()
        .iter()
        .filter(|pixel| pixel.a > 0 && pixel.a < 255)
        .count();
    assert!(
        partial > 32,
        "the rim must be anti-aliased: {partial} pixels"
    );

    // Summing the coverage measures the filled area, so a missing span or a
    // leaked one shows up as an area the circle's own πr² does not explain.
    // Exact coverage lands within a pixel of it, where a sample count could
    // only bracket it.
    let area = surface
        .pixels()
        .iter()
        .map(|pixel| u32::from(pixel.a))
        .sum::<u32>()
        / 255;
    assert!((2826..=2828).contains(&area), "filled area {area}");
}

/// `polygon` cut down to the side of an axis-aligned line it lies on.
///
/// One step of the classic convex-window clip: an edge that straddles the line
/// contributes the point where it meets it, and only points on the kept side
/// survive.
fn clip_axis(polygon: &[(f64, f64)], axis: usize, bound: f64, keep_above: bool) -> Vec<(f64, f64)> {
    let value = |point: (f64, f64)| if axis == 0 { point.0 } else { point.1 };
    let inside = |point: (f64, f64)| {
        if keep_above {
            value(point) >= bound
        } else {
            value(point) <= bound
        }
    };
    let mut kept = Vec::new();
    let Some(&last) = polygon.last() else {
        return kept;
    };
    let mut previous = last;
    for &point in polygon {
        if inside(previous) != inside(point) {
            let step = (bound - value(previous)) / (value(point) - value(previous));
            kept.push((
                previous.0 + step * (point.0 - previous.0),
                previous.1 + step * (point.1 - previous.1),
            ));
        }
        if inside(point) {
            kept.push(point);
        }
        previous = point;
    }
    kept
}

/// The signed area a closed `polygon` encloses, by the shoelace formula.
fn signed_area(polygon: &[(f64, f64)]) -> f64 {
    let Some(&last) = polygon.last() else {
        return 0.0;
    };
    let mut previous = last;
    let mut sum = 0.0;
    for &point in polygon {
        sum += previous.0 * point.1 - point.0 * previous.1;
        previous = point;
    }
    sum / 2.0
}

/// The alpha pixel `(x, y)` must take: the exact area `contours` cover inside
/// it, run through `rule`.
///
/// The area is derived independently of the converter — each contour is
/// clipped to the pixel's own square and measured with the shoelace formula —
/// because an oracle that shared the code it checks would prove nothing. Its
/// cost is every edge for every pixel, which is why it lives in a test over
/// small shapes.
fn reference_alpha(contours: &[Vec<(f64, f64)>], x: u32, y: u32, rule: FillRule) -> u8 {
    let (left, top) = (f64::from(x), f64::from(y));
    let mut signed = 0.0;
    for contour in contours {
        let clipped = clip_axis(contour, 0, left, true);
        let clipped = clip_axis(&clipped, 0, left + 1.0, false);
        let clipped = clip_axis(&clipped, 1, top, true);
        let clipped = clip_axis(&clipped, 1, top + 1.0, false);
        signed += signed_area(&clipped);
    }
    let covered = match rule {
        FillRule::NonZero => mathf::fabs(signed).min(1.0),
        FillRule::EvenOdd => {
            let wrapped = signed - 2.0 * mathf::floor(signed / 2.0);
            if wrapped > 1.0 {
                2.0 - wrapped
            } else {
                wrapped
            }
        }
    };
    u8::try_from(mathf::round_i32(covered * 255.0)).unwrap_or(u8::MAX)
}

/// `contours` in pixel coordinates, snapped to the sub-unit grid the converter
/// places vertices on, so the oracle measures the shape the converter was
/// actually given rather than the one before quantisation.
fn in_pixels(contours: &[Vec<(i32, i32)>], design: u32, size: u32) -> Vec<Vec<(f64, f64)>> {
    let place = |coordinate: i32| {
        let units = f64::from(coordinate) * f64::from(size) * 256.0 / f64::from(design.max(1));
        f64::from(mathf::round_i32(units)) / 256.0
    };
    contours
        .iter()
        .map(|contour| contour.iter().map(|&(x, y)| (place(x), place(y))).collect())
        .collect()
}

/// Assert a filled shape takes the exact area of every pixel it covers.
///
/// One alpha step of slack: the converter rounds an edge's crossing of a
/// column boundary to the nearest sub-unit, which can move a pixel's area by
/// up to a 256th of it.
#[track_caller]
fn assert_matches_exact_area(contours: &[Vec<(i32, i32)>], design: u32, size: u32, rule: FillRule) {
    let mut surface = Surface::new(size, size).expect("allocates");
    surface.fill_contours(contours, design, rule, &Paint::Solid(RED));
    let placed = in_pixels(contours, design, size);

    for y in 0..size {
        for x in 0..size {
            let want = reference_alpha(&placed, x, y, rule);
            let got = surface.get(x, y).expect("in bounds").a;
            assert!(
                got.abs_diff(want) <= 1,
                "{rule:?} pixel ({x}, {y}): {got} is not the exact area {want}"
            );
        }
    }
}

#[test]
fn the_scan_converter_paints_the_exact_area_a_shape_covers() {
    // Sub-pixel geometry and nested contours of either winding must all come
    // out as the area they genuinely cover, not as a count of sample points
    // that happened to land inside.
    let triangle = vec![vec![(3, 1), (29, 7), (11, 30)]];
    let nested = vec![square(2, 28), reversed_square(9, 13)];
    let same_winding = vec![square(2, 28), square(9, 13)];
    for rule in [FillRule::NonZero, FillRule::EvenOdd] {
        assert_matches_exact_area(&triangle, 32, 16, rule);
        assert_matches_exact_area(&nested, 32, 32, rule);
        assert_matches_exact_area(&same_winding, 32, 32, rule);
    }
}

#[test]
fn a_fractionally_placed_edge_takes_its_exact_share_of_a_pixel() {
    // A rectangle spanning x = 2.34375 to x = 5.65625 pixels, so each end
    // pixel is 21/32 covered. That is not a multiple of a sixteenth, which is
    // all a 4×4 sample grid can say; failing to express it is what smears a
    // small shape. 21/32 of full alpha is 167.
    let mut surface = Surface::new(8, 8).expect("allocates");
    let rect = vec![vec![(75, 0), (181, 0), (181, 256), (75, 256)]];
    surface.fill_contours(&rect, 256, FillRule::NonZero, &Paint::Solid(RED));

    let alpha = |x: u32| surface.get(x, 4).expect("in bounds").a;
    assert_eq!(alpha(1), 0, "clear of the shape");
    assert_eq!(alpha(2), 167, "21/32 of the pixel");
    assert_eq!(alpha(3), 255, "wholly inside");
    assert_eq!(alpha(4), 255, "wholly inside");
    assert_eq!(alpha(5), 167, "21/32 of the pixel");
    assert_eq!(alpha(6), 0, "clear of the shape");
}

#[test]
fn a_shape_symmetric_about_its_centre_rasterises_symmetrically() {
    // The visible failure of point sampling: a bar's two edges are the same
    // distance from the pixel grid but round to different sample counts, so
    // one side of an icon comes out harder than the other. Exact area cannot
    // do that — the two shares are equal, so the two alphas are.
    let mut surface = Surface::new(24, 24).expect("allocates");
    // Deliberately off-grid on both axes: 1.7 to 22.3 pixels.
    let bar = vec![vec![(17, 43), (223, 43), (223, 197), (17, 197)]];
    surface.fill_contours(&bar, 240, FillRule::EvenOdd, &Paint::Solid(RED));

    for y in 0..24 {
        for x in 0..24 {
            let here = surface.get(x, y).expect("in bounds");
            assert_eq!(
                here,
                surface.get(23 - x, y).expect("in bounds"),
                "({x}, {y})"
            );
            assert_eq!(
                here,
                surface.get(x, 23 - y).expect("in bounds"),
                "({x}, {y})"
            );
        }
    }
}

#[test]
fn the_two_rules_disagree_where_a_contour_crosses_itself() {
    // A pentagram's core is wound twice: non-zero fills it, even-odd hollows
    // it. Its exact alpha at the five crossings is not pinned — a pixel that
    // holds regions of two different winding depths is the one place area
    // coverage approximates, since a pixel's area carries no record of which
    // part of it each depth occupied.
    let star: Vec<Vec<(i32, i32)>> = vec![vec![(16, 1), (23, 29), (1, 11), (31, 11), (9, 29)]];
    let mut surface = Surface::new(24, 24).expect("allocates");

    surface.fill_contours(&star, 32, FillRule::NonZero, &Paint::Solid(RED));
    assert_eq!(surface.get(12, 12), Some(RED.premultiply()), "core filled");

    surface.fill(Color::TRANSPARENT);
    surface.fill_contours(&star, 32, FillRule::EvenOdd, &Paint::Solid(RED));
    assert_eq!(
        surface.get(12, 12),
        Some(Pixel::TRANSPARENT),
        "core hollowed"
    );
    // Both rules agree inside a point of the star, which one winding reaches.
    assert_eq!(surface.get(12, 5), Some(RED.premultiply()), "a point fills");
}

#[test]
fn wild_coordinates_neither_panic_nor_paint_outside_the_surface() {
    let mut surface = Surface::new(8, 8).expect("allocates");
    let extremes = vec![
        vec![
            (i32::MIN, i32::MIN),
            (i32::MAX, i32::MIN),
            (i32::MAX, i32::MAX),
            (i32::MIN, i32::MAX),
        ],
        vec![(i32::MIN, 0), (0, i32::MAX), (i32::MAX, i32::MIN)],
        square(-3, i32::MAX),
    ];
    for rule in [FillRule::NonZero, FillRule::EvenOdd] {
        surface.fill_contours(&extremes, 1, rule, &Paint::Solid(RED));
        surface.fill_contours(&extremes, u32::MAX, rule, &Paint::Solid(RED));
    }
    let outlines: Vec<_> = extremes.iter().map(Vec::as_slice).collect();
    for at in [0, 3, u32::MAX] {
        let within = Region {
            x: at,
            y: at,
            width: u32::MAX,
            height: u32::MAX,
        };
        let mut scratch = super::ScanScratch::new();
        surface.fill_interior_subpixel(&outlines, within, RED, &[], &mut scratch);
    }
    // Nothing to assert about the pixels beyond that the calls returned; the
    // point is that no arithmetic overflowed and no index went out of bounds.
    assert_eq!(surface.width(), 8);
}

/// A pattern whose tile is `content` and whose repeat is `period` design
/// units square.
fn tiled(period: f64, content: Vec<Node>) -> Paint {
    folded(period, content, TileFold::default(), u8::MAX)
}

/// A pattern that folds `fold`'s further replicas into its one tile and
/// composites the assembled tile at `opacity`.
fn folded(period: f64, content: Vec<Node>, fold: TileFold, opacity: u8) -> Paint {
    Paint::Pattern(Pattern {
        content,
        to_tile: Affine::scale(1.0 / period, 1.0 / period),
        fold,
        opacity,
    })
}

/// One flat layer covering the left `fraction` of its own tile.
fn tile_stripe(fraction: i32, color: Color) -> Node {
    Node::Fill(Layer::filled(
        Paint::Solid(color),
        FillRule::NonZero,
        vec![square(0, fraction)],
    ))
}

#[test]
fn a_pattern_repeats_its_tile_across_the_shape() {
    // A design grid of 16 over a 16-pixel surface, so one design unit is one
    // pixel; the tile repeats every 4.
    let mut surface = Surface::new(16, 16).expect("allocates");
    let paint = tiled(4.0, vec![tile_stripe(8, RED)]);
    assert!(surface.fill_contours(&[square(0, 16)], 16, FillRule::NonZero, &paint));

    // The tile's own grid is 16 wide and its stripe covers half of it, so the
    // left two pixels of every four-pixel repeat are red and the right two
    // are clear.
    for tile in 0..4 {
        let base = tile * 4;
        assert_eq!(
            surface.get(base, 5),
            Some(RED.premultiply()),
            "repeat {tile} should start painted"
        );
        assert_eq!(
            surface.get(base + 3, 5),
            Some(Pixel::TRANSPARENT),
            "repeat {tile} should end clear"
        );
    }
}

#[test]
fn a_pattern_paints_only_inside_the_shape_it_fills() {
    let mut surface = Surface::new(16, 16).expect("allocates");
    let paint = tiled(4.0, vec![tile_stripe(16, RED)]);
    assert!(surface.fill_contours(&[square(4, 8)], 16, FillRule::NonZero, &paint));

    assert_eq!(surface.get(6, 6), Some(RED.premultiply()), "inside fills");
    assert_eq!(
        surface.get(1, 1),
        Some(Pixel::TRANSPARENT),
        "outside stays untouched"
    );
}

#[test]
fn an_empty_tile_paints_nothing_but_is_still_drawn() {
    let mut surface = Surface::new(8, 8).expect("allocates");
    let paint = tiled(4.0, Vec::new());
    assert!(surface.fill_contours(&[square(0, 8)], 8, FillRule::NonZero, &paint));
    assert!(surface
        .pixels()
        .iter()
        .all(|pixel| *pixel == Pixel::TRANSPARENT));
}

#[test]
fn a_tiling_that_collapses_paints_nothing_and_says_so() {
    let mut surface = Surface::new(8, 8).expect("allocates");
    let paint = Paint::Pattern(Pattern {
        content: vec![tile_stripe(16, RED)],
        to_tile: Affine::scale(0.0, 1.0),
        fold: TileFold::default(),
        opacity: u8::MAX,
    });
    assert!(!surface.fill_contours(&[square(0, 8)], 8, FillRule::NonZero, &paint));
    assert!(surface
        .pixels()
        .iter()
        .all(|pixel| *pixel == Pixel::TRANSPARENT));
}

/// A layer covering the tile square `at..at+size` on the tile's own grid.
fn tile_patch(at: i32, size: i32, color: Color) -> Node {
    Node::Fill(Layer::filled(
        Paint::Solid(color),
        FillRule::NonZero,
        vec![square(at, size)],
    ))
}

/// Content spilling past its tile is drawn once per replica that reaches the
/// period, so the spill appears where its neighbours put it.
///
/// The patch straddles the tile's far corner — three quarters of the way
/// across to one and a quarter — so a confined tile keeps only the corner
/// pixel inside it, while folding brings the other three corners in from the
/// three neighbours that reach it.
#[test]
fn a_folded_tile_draws_what_its_neighbours_spill_in() {
    let corners = TileFold {
        before: (1, 1),
        after: (0, 0),
    };
    let patch = || vec![tile_patch(12, 8, RED)];

    let mut spilling = Surface::new(16, 16).expect("allocates");
    let paint = folded(4.0, patch(), corners, u8::MAX);
    assert!(spilling.fill_contours(&[square(0, 16)], 16, FillRule::NonZero, &paint));

    let mut confined = Surface::new(16, 16).expect("allocates");
    assert!(confined.fill_contours(
        &[square(0, 16)],
        16,
        FillRule::NonZero,
        &tiled(4.0, patch())
    ));

    let red = Some(RED.premultiply());
    let clear = Some(Pixel::TRANSPARENT);
    for repeat in 0..4 {
        let (near, far) = (repeat * 4, repeat * 4 + 3);
        assert_eq!(confined.get(far, far), red, "repeat {repeat} keeps its own");
        assert_eq!(confined.get(near, near), clear, "and nothing else");
        for corner in [(near, near), (far, near), (near, far), (far, far)] {
            assert_eq!(
                spilling.get(corner.0, corner.1),
                red,
                "repeat {repeat} should show the spill at {corner:?}"
            );
        }
        assert_eq!(spilling.get(near + 1, near + 1), clear, "and no more");
    }
}

/// The opacity weakens the assembled tile once. Four replicas overlap every
/// pixel here, so weakening each of them would reach 239 rather than 128.
#[test]
fn an_assembled_tile_is_weakened_once_however_many_replicas_overlap() {
    let mut surface = Surface::new(16, 16).expect("allocates");
    let paint = folded(
        4.0,
        vec![tile_patch(0, 32, RED)],
        TileFold {
            before: (1, 1),
            after: (0, 0),
        },
        128,
    );
    assert!(surface.fill_contours(&[square(0, 16)], 16, FillRule::NonZero, &paint));
    assert_eq!(surface.get(2, 2), Some(RED.premultiply().scale_alpha(128)));
}

/// A fold assembled past the bound is refused rather than tiled for, so a
/// hand-built pattern cannot ask the renderer for an unbounded draw.
#[test]
fn a_tile_folded_past_the_bound_is_refused() {
    let mut surface = Surface::new(8, 8).expect("allocates");
    let paint = folded(
        4.0,
        vec![tile_patch(0, 16, RED)],
        TileFold {
            before: (crate::paint::MAX_TILE_FOLD + 1, 0),
            after: (0, 0),
        },
        u8::MAX,
    );
    assert!(!surface.fill_contours(&[square(0, 8)], 8, FillRule::NonZero, &paint));
    assert!(surface
        .pixels()
        .iter()
        .all(|pixel| *pixel == Pixel::TRANSPARENT));
}

#[test]
fn a_pattern_nested_past_the_composite_bound_is_refused() {
    // Each tile paints itself with a pattern, so every level is one more live
    // buffer; the renderer refuses rather than descending forever.
    let mut paint = tiled(4.0, vec![tile_stripe(16, RED)]);
    for _ in 0..crate::artwork::MAX_GROUP_DEPTH {
        paint = tiled(
            4.0,
            vec![Node::Fill(Layer::filled(
                paint,
                FillRule::NonZero,
                vec![square(0, 16)],
            ))],
        );
    }
    let mut surface = Surface::new(8, 8).expect("allocates");
    assert!(!surface.fill_contours(&[square(0, 8)], 8, FillRule::NonZero, &paint));
}

#[test]
fn a_group_and_a_tile_share_one_nesting_budget() {
    // A tile drawn inside the deepest group the renderer admits has no level
    // left of its own, so the drawing reports that it was not whole.
    let paint = tiled(4.0, vec![tile_stripe(16, RED)]);
    let mut nodes = vec![Node::Fill(Layer::filled(
        paint,
        FillRule::NonZero,
        vec![square(0, 8)],
    ))];
    for _ in 0..crate::artwork::MAX_GROUP_DEPTH {
        nodes = vec![Node::Group(Group {
            opacity: u8::MAX,
            mask: None,
            children: nodes,
        })];
    }
    let mut surface = Surface::new(8, 8).expect("allocates");
    assert!(!surface.draw_artwork(&nodes, 8));
}

/// The coverage `contour` leaves on each row of a `width`×`height` window,
/// every pixel outside the run a row answers taken as uncovered, and that run.
fn rows_of(
    contour: &[(i32, i32)],
    width: u32,
    height: u32,
) -> Vec<(Vec<u8>, core::ops::Range<usize>)> {
    let mut scratch = super::ScanScratch::new();
    let mut fill = super::ScanFill::new(
        core::slice::from_ref(&contour),
        super::SampleSpace::device(),
        FillRule::EvenOdd,
        &mut scratch,
    )
    .expect("a shape");
    assert!(fill.prepare(usize::try_from(width).expect("small")));
    (0..height)
        .map(|row| {
            let reached = fill.coverage_row(row, 0, usize::try_from(width).expect("small"));
            let alphas = (0..usize::try_from(width).expect("small"))
                .map(|at| {
                    if reached.contains(&at) {
                        fill.alphas()[at]
                    } else {
                        0
                    }
                })
                .collect();
            (alphas, reached)
        })
        .collect()
}

/// A long thin diagonal is worked a few cells a row, not across its whole
/// bounding box, and draws exactly what the flat fill of it draws.
#[test]
fn a_thin_diagonal_is_worked_only_where_it_lies() {
    let unit = crate::surface::SUBPIXEL;
    let line = [
        (0, 0),
        (2 * unit, 0),
        (200 * unit, 198 * unit),
        (198 * unit, 198 * unit),
    ];
    let rows = rows_of(&line, 200, 199);
    for (row, (_, reached)) in rows.iter().enumerate().take(198) {
        assert!(reached.len() <= 4, "row {row} works {reached:?}");
    }
    let mut surface = Surface::new(200, 199).expect("allocates");
    surface.fill_polygon_subpixel(&line, WHITE);
    for (row, (alphas, _)) in rows.iter().enumerate() {
        for (column, &alpha) in alphas.iter().enumerate() {
            let pixel = surface
                .get(
                    u32::try_from(column).expect("small"),
                    u32::try_from(row).expect("small"),
                )
                .expect("inside");
            assert_eq!(pixel.a, alpha, "({column}, {row})");
        }
    }
}

/// A shape spilling past either end of the window keeps the coverage it
/// carries in from the left, and the coverage it runs out to the right with,
/// out to the window's own ends.
#[test]
fn coverage_runs_on_to_the_window_where_a_shape_spills_past_it() {
    let unit = crate::surface::SUBPIXEL;
    let wide = [
        (-40 * unit, 2 * unit),
        (90 * unit, 2 * unit),
        (90 * unit, 6 * unit),
        (-40 * unit, 6 * unit),
    ];
    for (alphas, reached) in rows_of(&wide, 32, 8).into_iter().skip(2).take(4) {
        assert_eq!(reached, 0..32, "the whole row");
        assert!(alphas.iter().all(|&alpha| alpha == 255));
    }
    let slanted = [
        (-10 * unit, 0),
        (12 * unit, 0),
        (4 * unit, 8 * unit),
        (-10 * unit, 8 * unit),
    ];
    for (row, (alphas, reached)) in rows_of(&slanted, 16, 8).into_iter().enumerate() {
        assert_eq!(reached.start, 0, "row {row} carries in from the left");
        assert_eq!(alphas[0], 255, "row {row}");
        assert!(reached.end < 16, "row {row} ends where its edge does");
    }
    let empty = [(40 * unit, 0), (50 * unit, 0), (50 * unit, 8 * unit)];
    assert!(
        rows_of(&empty, 16, 8)
            .iter()
            .all(|(_, reached)| reached.is_empty()),
        "wholly right of it"
    );
}

/// Every row of `contours`, in `units` per pixel, over a `size`×`size`
/// window, as `coverage` reads it.
fn coverage_of(
    contours: &[Vec<(i32, i32)>],
    units: u32,
    rule: FillRule,
    coverage: super::Coverage,
    size: u32,
) -> Vec<Vec<u8>> {
    let mut scratch = super::ScanScratch::new();
    let Some(mut rows) = scratch.coverage_rows(contours, units, rule, coverage) else {
        return vec![vec![0; size as usize]; size as usize];
    };
    (0..size)
        .map(|y| {
            let mut row = vec![0xAA; size as usize];
            let covered = rows.row(y, 0, &mut row);
            assert!(row
                .iter()
                .enumerate()
                .all(|(x, &c)| c == 0 || covered.contains(&x)));
            row
        })
        .collect()
}

/// Whether `point` is inside `polygon` by the even-odd rule, the oracle the
/// centre-sampled rows are held to.
fn contains(polygon: &[(f64, f64)], point: (f64, f64)) -> bool {
    let mut inside = false;
    for (index, &(x0, y0)) in polygon.iter().enumerate() {
        let (x1, y1) = polygon[(index + 1) % polygon.len()];
        if (y0 > point.1) != (y1 > point.1) && point.0 < x0 + (point.1 - y0) * (x1 - x0) / (y1 - y0)
        {
            inside = !inside;
        }
    }
    inside
}

#[test]
fn coverage_rows_answer_the_exact_area_a_surface_fill_paints() {
    // From half a pixel to three and a half, in 256ths: its edge pixels are
    // half covered and its corners a quarter.
    let shape = vec![square(128, 768)];
    let rows = coverage_of(&shape, 256, FillRule::NonZero, super::Coverage::Area, 5);
    assert_eq!(rows[0], [64, 128, 128, 64, 0]);
    assert_eq!(rows[1], [128, 255, 255, 128, 0]);
    assert_eq!(rows[3], [64, 128, 128, 64, 0]);
    assert_eq!(rows[4], [0; 5]);
    // The same square in eighths reads the same.
    let eighths = vec![square(4, 24)];
    assert_eq!(
        coverage_of(&eighths, 8, FillRule::NonZero, super::Coverage::Area, 5),
        rows
    );
}

#[test]
fn centre_coverage_is_whole_where_a_pixels_centre_is_inside() {
    let triangle = vec![(37, 21), (1180, 300), (500, 1210)];
    let rows = coverage_of(
        core::slice::from_ref(&triangle),
        256,
        FillRule::NonZero,
        super::Coverage::Centre,
        6,
    );
    let real: Vec<(f64, f64)> = triangle
        .iter()
        .map(|&(x, y)| (f64::from(x) / 256.0, f64::from(y) / 256.0))
        .collect();
    for (y, row) in (0u32..).zip(&rows) {
        for (x, &cover) in (0u32..).zip(row) {
            let centre = (f64::from(x) + 0.5, f64::from(y) + 0.5);
            assert_eq!(
                cover == u8::MAX,
                contains(&real, centre),
                "pixel ({x}, {y})"
            );
            assert!(cover == 0 || cover == u8::MAX);
        }
    }
}

#[test]
fn centre_coverage_keeps_the_fill_rule_and_the_left_edge() {
    let ring = vec![square(0, 1536), square(512, 512)];
    let even_odd = coverage_of(&ring, 256, FillRule::EvenOdd, super::Coverage::Centre, 6);
    assert_eq!(
        even_odd[2],
        [255, 255, 0, 0, 255, 255],
        "the inner square is a hole"
    );
    let non_zero = coverage_of(&ring, 256, FillRule::NonZero, super::Coverage::Centre, 6);
    assert_eq!(non_zero[2], [255; 6], "wound alike, it is not");
    // An edge through a column of centres: the run to its right has them.
    let on_centres = vec![vec![(128, 0), (640, 0), (640, 256), (128, 256)]];
    assert_eq!(
        coverage_of(
            &on_centres,
            256,
            FillRule::NonZero,
            super::Coverage::Centre,
            3
        )[0],
        [255, 255, 0]
    );
}

#[test]
fn coverage_rows_of_a_window_and_of_nothing() {
    let shape = vec![square(256, 512)];
    let mut scratch = super::ScanScratch::new();
    let mut rows = scratch
        .coverage_rows(&shape, 256, FillRule::NonZero, super::Coverage::Area)
        .expect("a shape");
    // Conservative where a vertex sits on a pixel's edge.
    assert_eq!(rows.bounds((0, 0, 10, 10)), Some((1, 4, 1, 4)));
    assert_eq!(rows.bounds((5, 5, 3, 3)), None);
    let mut row = [9u8; 2];
    let covered = rows.row(1, 2, &mut row);
    assert_eq!(row, [255, 0], "a window from column two");
    assert!(covered.contains(&0));
    assert_eq!(rows.row(7, 0, &mut row), 0..0);
    assert_eq!(row, [0, 0]);
    let flat: [Vec<(i32, i32)>; 1] = [vec![(0, 0), (10, 0)]];
    assert!(scratch
        .coverage_rows(&flat, 256, FillRule::NonZero, super::Coverage::Area)
        .is_none());
}

/// A row's pieces are its edges clipped to it, in sub-units from the
/// drawing's origin, each travelling down with its contour's winding.
#[test]
fn a_rows_pieces_are_its_edges_clipped_to_it() {
    let mut scratch = super::ScanScratch::new();
    // A square two pixels in from the origin and four across, at one unit a
    // pixel, so its vertical sides cross every row it spans.
    let rows = scratch
        .coverage_rows(&[square(2, 4)], 1, FillRule::NonZero, super::Coverage::Area)
        .expect("a shape");
    assert_eq!(rows.rule(), FillRule::NonZero);
    let unit = i64::from(super::SCAN_UNIT);
    let pieces: Vec<super::RowPiece> = rows.pieces(3).collect();
    assert_eq!(pieces.len(), 2, "two sides cross row 3");
    for piece in &pieces {
        assert_eq!(piece.from.1, 3 * unit, "clipped to the row's top");
        assert_eq!(piece.to.1, 4 * unit, "and its bottom");
        assert_eq!(piece.from.0, piece.to.0, "a vertical side");
        assert!([2 * unit, 6 * unit].contains(&piece.from.0));
    }
    let windings: Vec<i32> = pieces.iter().map(|piece| piece.winding).collect();
    assert!(
        windings.contains(&1) && windings.contains(&-1),
        "{windings:?}"
    );
    assert_eq!(rows.pieces(1).count(), 0, "a row above the square");
    assert_eq!(rows.pieces(6).count(), 0, "and one below it");
}

/// Design-space rows cover exactly what `fill_polygon` lays from the same
/// grid over the same rectangle.
#[test]
fn design_rows_cover_what_the_design_fill_lays() {
    let shape = vec![(10, 4), (60, 30), (22, 58), (4, 20)];
    let (width, height) = (24, 20);
    let mut filled = Surface::new(width, height).expect("fits");
    filled.fill_polygon(&shape, 64, WHITE);
    let mut scratch = super::ScanScratch::new();
    let mut rows = scratch
        .design_rows(&[&shape], 64, (0, 0, width, height), FillRule::EvenOdd)
        .expect("a shape");
    let mut row = vec![0u8; width as usize];
    for y in 0..height {
        rows.row(y, 0, &mut row);
        for (x, &alpha) in (0..width).zip(&row) {
            assert_eq!(
                filled.get(x, y).map(|pixel| pixel.a),
                Some(alpha),
                "({x}, {y})"
            );
        }
    }
}

/// A straight side of an outline, in pixels, and which outline.
type Side = (usize, (f64, f64), (f64, f64));

/// The sides of `outlines`, in eighths of a pixel, that rise or fall.
fn sides(outlines: &[Vec<(i32, i32)>]) -> Vec<Side> {
    let pixels = |(x, y): (i32, i32)| (f64::from(x) / 8.0, f64::from(y) / 8.0);
    let mut sides = Vec::new();
    for (index, outline) in outlines.iter().enumerate() {
        let after = outline.iter().cycle().skip(1);
        for (&from, &to) in outline.iter().zip(after) {
            if from.1 != to.1 {
                sides.push((index, pixels(from), pixels(to)));
            }
        }
    }
    sides
}

/// The area between `least` and `most` that lies inside any of the outlines `sides` go
/// round, each its own shape by the non-zero rule.
///
/// Taken between every two heights at which a side begins, ends, or meets another or the
/// rectangle's own, between which every one runs straight and keeps its order, so what they
/// enclose there is its height by its breadth half way down.
fn enclosed_by_any(sides: &[Side], least: (f64, f64), most: (f64, f64)) -> f64 {
    let at = |&(_, a, b): &Side, y: f64| a.0 + (y - a.1) * (b.0 - a.0) / (b.1 - a.1);
    let slope = |&(_, a, b): &Side| (b.0 - a.0) / (b.1 - a.1);
    let mut heights = vec![least.1, most.1];
    for (index, side) in sides.iter().enumerate() {
        heights.extend([side.1 .1, side.2 .1]);
        if slope(side) != 0.0 {
            let meets = [least.0, most.0].map(|x| side.1 .1 + (x - side.1 .0) / slope(side));
            heights.extend(meets);
        }
        for other in &sides[index + 1..] {
            let closing = slope(side) - slope(other);
            if closing != 0.0 {
                heights.push(least.1 + (at(other, least.1) - at(side, least.1)) / closing);
            }
        }
    }
    heights.retain(|y| (least.1..=most.1).contains(y));
    heights.sort_by(f64::total_cmp);
    let mut area = 0.0;
    for pair in heights.windows(2) {
        let middle = f64::midpoint(pair[0], pair[1]);
        let mut crossed: Vec<(f64, usize, i32)> = sides
            .iter()
            .filter(|(_, a, b)| a.1.min(b.1) < middle && middle < a.1.max(b.1))
            .map(|side| {
                (
                    at(side, middle),
                    side.0,
                    if side.1 .1 < side.2 .1 { 1 } else { -1 },
                )
            })
            .collect();
        crossed.sort_by(|one, two| one.0.total_cmp(&two.0));
        let mut windings = vec![0; sides.last().map_or(0, |side| side.0 + 1)];
        let mut breadth = 0.0;
        for pair in crossed.windows(2) {
            windings[pair[0].1] += pair[0].2;
            if windings.iter().any(|&winding| winding != 0) {
                let (from, to) = (pair[0].0.max(least.0), pair[1].0.min(most.0));
                breadth += (to - from).max(0.0);
            }
        }
        area += (pair[1] - pair[0]) * breadth;
    }
    area
}

/// Which pixels of a `size`×`size` window [`super::ScanFill::whole_row`] has wholly inside
/// `outlines` between them, its rows asked for in the order `rows` gives them.
fn wholes(
    outlines: &[Vec<(i32, i32)>],
    size: u32,
    rows: impl Iterator<Item = u32>,
    scratch: &mut super::ScanScratch,
) -> Vec<Vec<bool>> {
    let width = usize::try_from(size).expect("small");
    let mut whole = vec![vec![false; width]; width];
    let space = super::SampleSpace::device();
    let Some(mut fill) = super::ScanFill::new(outlines, space, FillRule::NonZero, scratch) else {
        return whole;
    };
    assert!(fill.prepare(width));
    for row in rows {
        let reached = fill.whole_row(row, 0, width);
        for column in reached {
            let alpha = fill.alphas()[column];
            assert!(alpha == 0 || alpha == 255, "{alpha} is neither");
            whole[usize::try_from(row).expect("small")][column] = alpha == 255;
        }
    }
    whole
}

/// Outlines that overlap, cross themselves and go round either way, two of them in every
/// other set the pieces a line cuts one shape into.
fn some_outlines(rng: &mut tairix_fuzzseed::Prng) -> Vec<Vec<(i32, i32)>> {
    let mut point = || {
        let place = |at: usize| i32::try_from(at).expect("small") - 16;
        (place(rng.below(128)), place(rng.below(128)))
    };
    let line: Vec<_> = (0..4).map(|_| point()).collect();
    let mut outlines: Vec<Vec<_>> = [point(), point()]
        .into_iter()
        .map(|beside| line.iter().copied().chain([beside]).collect())
        .collect();
    outlines[1].reverse();
    for _ in 0..rng.below(3) {
        let mut point = || {
            let place = |at: usize| i32::try_from(at).expect("small") - 16;
            (place(rng.below(128)), place(rng.below(128)))
        };
        outlines.push((0..5).map(|_| point()).collect());
    }
    outlines
}

/// A pixel is whole exactly where no point of it lies outside every outline, whatever share
/// of it each of them covers.
#[test]
fn whole_rows_hold_every_point_of_a_pixel_to_the_outlines() {
    const SIZE: u32 = 12;
    let mut rng = tairix_fuzzseed::Prng::new(0x4A1F_0B1D_5EED_0010);
    let mut scratch = super::ScanScratch::new();
    let (mut shared, mut over) = (0, 0);
    for case in 0..250 {
        let outlines = some_outlines(&mut rng);
        let whole = wholes(&outlines, SIZE, 0..SIZE, &mut scratch);
        let sides = sides(&outlines);
        let placed: Vec<_> = outlines
            .iter()
            .map(|outline| {
                let pixels = |&(x, y): &(i32, i32)| (f64::from(x) / 8.0, f64::from(y) / 8.0);
                outline.iter().map(pixels).collect::<Vec<_>>()
            })
            .collect();
        for (y, x) in (0..SIZE).flat_map(|y| (0..SIZE).map(move |x| (y, x))) {
            let (left, top) = (f64::from(x), f64::from(y));
            let inside = enclosed_by_any(&sides, (left, top), (left + 1.0, top + 1.0));
            if whole[y as usize][x as usize] {
                assert!(
                    inside > 1.0 - 1.0 / 256.0,
                    "case {case}: {inside} of ({x}, {y}) of {outlines:?}"
                );
                let alone = (0..outlines.len()).any(|index| {
                    let own: Vec<_> = sides
                        .iter()
                        .copied()
                        .filter(|side| side.0 == index)
                        .collect();
                    enclosed_by_any(&own, (left, top), (left + 1.0, top + 1.0)) > 1.0 - 1e-9
                });
                shared += usize::from(!alone);
            } else {
                // No further out than the lines either side of a crossing are apart.
                let past = 1.0 / 16.0;
                let least = (left - past, top - past);
                let most = (left + 1.0 + past, top + 1.0 + past);
                let all = (1.0 + 2.0 * past) * (1.0 + 2.0 * past);
                assert!(
                    enclosed_by_any(&sides, least, most) < all - 1e-9,
                    "case {case}: ({x}, {y}) of {outlines:?}"
                );
                let signed = reference_alpha(&placed, x, y, FillRule::NonZero);
                over += usize::from(signed == 255 && inside < 0.95);
            }
        }
    }
    assert!(
        shared > 100,
        "{shared} pixels are whole by no outline alone"
    );
    assert!(over > 100, "{over} pixels are more by area than they hold");
}

/// A row is the same whichever were asked for before it, and whichever of its columns it is
/// asked for from.
#[test]
fn whole_rows_come_out_the_same_in_any_order_and_window() {
    const SIZE: u32 = 12;
    let mut rng = tairix_fuzzseed::Prng::new(0x4A1F_0B1D_5EED_0011);
    let mut scratch = super::ScanScratch::new();
    let mut whole = 0;
    for _ in 0..100 {
        let outlines = some_outlines(&mut rng);
        let down = wholes(&outlines, SIZE, 0..SIZE, &mut scratch);
        assert_eq!(down, wholes(&outlines, SIZE, (0..SIZE).rev(), &mut scratch));
        let every_third = (0..SIZE).map(|row| row * 5 % SIZE);
        assert_eq!(down, wholes(&outlines, SIZE, every_third, &mut scratch));
        let space = super::SampleSpace::device();
        let Some(mut fill) =
            super::ScanFill::new(&outlines, space, FillRule::NonZero, &mut scratch)
        else {
            continue;
        };
        for (row, expected) in (0..SIZE).zip(&down) {
            let first = rng.below(8);
            assert!(fill.prepare(4));
            let reached = fill.whole_row(row, u32::try_from(first).expect("small"), 4);
            for at in 0..4 {
                let here = reached.contains(&at) && fill.alphas()[at] == 255;
                assert_eq!(here, expected[first + at], "row {row} from {first}");
                whole += usize::from(here);
            }
        }
    }
    assert!(whole > 500, "{whole} pixels are little to go by");
}

/// Two shapes that hold the same half of a pixel leave it half empty, two that hold either
/// half of it between them do not, and one that crosses itself adds both its lobes and
/// takes nothing from another it lies over, whichever way it goes round.
#[test]
fn what_outlines_hold_between_them_is_whole_however_they_overlap() {
    let scratch = &mut super::ScanScratch::new();
    let mut row = |outlines: &[Vec<(i32, i32)>]| wholes(outlines, 4, 0..4, scratch)[1].clone();
    let left = vec![(0, 0), (12, 0), (12, 32), (0, 32)];
    let right = vec![(12, 0), (32, 0), (32, 32), (12, 32)];
    assert_eq!(
        row(&[left.clone(), left.clone()]),
        [true, false, false, false]
    );
    assert_eq!(row(&[left.clone(), right]), [true; 4]);
    let crossed = vec![(0, 0), (32, 32), (32, 0), (0, 32)];
    let turned = crossed.iter().rev().copied().collect();
    for crossed in [crossed, turned] {
        assert_eq!(row(&[left.clone(), crossed]), [true, false, false, true]);
    }
}
