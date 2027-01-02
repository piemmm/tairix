//! Putting a placed figure on a surface, and what that costs.
//!
//! The order is the whole of it, and it is a contract rather than a habit:
//! the contact shadow is on the ground and everything the figure is made of
//! stands on it, and the figure's own strips are already sorted far-first by
//! the placement. Re-sorting them here would undo the depth key that makes
//! one body frame serve every heading.
//!
//! There is one home for that order because there are two consumers — the
//! art harness that renders the contact sheets and the game client that
//! draws the same figure in a scene — and two copies of a paint order drift
//! the moment one of them grows a part.

use tairix_inline::ArrayVec;
use tairix_raster::mesh::{DepthBuffer, DepthPlane, Occlusion};
use tairix_raster::shape::{fill, fill_occluded, Placed, Scratch};
use tairix_raster::surface::{Canvas, Piece, SUBPIXEL};
use tairix_raster::{Color, CompareOp, Region, ScanScratch};
use tairix_util::mathf;

use crate::mesh::{BANDS, EDGES, MAX_RINGS};
use crate::rig::{bounds, Placement, Side, Strip};

/// The most outline points one placed figure traces.
///
/// A budget on the scan converter's work, held against every figure of the
/// reference grid by the art harness: a rig that quietly doubled its parts
/// would be paying for it on every frame of every figure on screen.
pub const MAX_FIGURE_POINTS: u32 = 2048;

/// A closed outline: a strip's or a whole surface's, down one side of it, across its last
/// ring, up the other side and across its first; or what a surface shows of a ring.
type Outline = ArrayVec<(i32, i32), { 2 * (MAX_RINGS + EDGES + BANDS - 2) }>;

/// What drawing one placed figure costs.
///
/// Both halves of the scan converter's work: how many outline points it
/// transforms, and how much area it fills. The area is the sum over strips
/// rather than the union, so a pixel two strips cover counts twice — which
/// is the overdraw, and is exactly what the converter pays.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Cost {
    /// How many outline points the whole figure traces.
    pub points: u32,
    /// The area, in surface pixels, filled across every strip and looked over for the
    /// beds beneath their seams.
    pub fill_area: f64,
}

/// The buffers an outline is walked and scan-converted through, and a shadow's
/// shapes traced through.
///
/// Held by the caller across figures, so drawing a scene of them costs no
/// allocation at all once the buffers have grown to the largest part.
#[derive(Debug, Default)]
pub struct Brush {
    outlines: [Outline; BANDS],
    scans: [ScanScratch; BANDS],
    shape: Scratch,
}

impl Brush {
    /// Empty buffers.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// A tone every stroke of a figure is mixed toward, and how far, out of 255:
/// the air between the figure and whoever is looking at it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Veil {
    /// The tone mixed toward.
    pub tone: Color,
    /// How far, out of 255.
    pub amount: u8,
}

impl Veil {
    /// Clear air: every stroke drawn as it was placed.
    pub const NONE: Self = Self {
        tone: Color::rgb(0, 0, 0),
        amount: 0,
    };

    /// `color` seen through this veil, its own alpha kept.
    #[must_use]
    pub fn over(self, color: Color) -> Color {
        if self.amount == 0 {
            return color;
        }
        let mix = |from: u8, to: u8| {
            let (from, to) = (i32::from(from), i32::from(to));
            let moved = from + (to - from) * i32::from(self.amount) / 255;
            u8::try_from(moved.clamp(0, 255)).unwrap_or(u8::MAX)
        };
        Color::rgba(
            mix(color.r, self.tone.r),
            mix(color.g, self.tone.g),
            mix(color.b, self.tone.b),
            color.a,
        )
    }
}

/// Draw `placement` onto `canvas` through `veil`, the rings of its contact
/// `shadow` first and outermost first.
///
/// A canvas is a whole surface or one band of one, so a figure drawn band by
/// band on several cores is exactly the figure drawn whole.
pub fn draw<C: Canvas>(
    canvas: &mut C,
    shadow: &[Placed],
    placement: &Placement,
    brush: &mut Brush,
    veil: Veil,
) {
    ground(canvas, shadow, brush, veil);
    figure(canvas, placement, brush, veil);
}

/// The first half of [`draw`]: the contact shadow's rings, outermost first.
///
/// Apart from the figure for a caller that lays every shadow before it stands
/// any figure up, as a scene does: a shadow is on the ground, and a figure
/// nearer the eye is drawn over it.
pub fn ground<C: Canvas + ?Sized>(
    canvas: &mut C,
    shadow: &[Placed],
    brush: &mut Brush,
    veil: Veil,
) {
    for ring in shadow {
        let seen = Placed {
            color: veil.over(ring.color),
            ..*ring
        };
        fill(canvas, &seen, &mut brush.shape);
    }
}

/// [`ground`] in a scene: hidden wherever `scene` holds something nearer than
/// `plane`, the shadow's own depth.
pub fn ground_occluded<C: Canvas + ?Sized>(
    canvas: &mut C,
    shadow: &[Placed],
    plane: DepthPlane,
    scene: &DepthBuffer,
    brush: &mut Brush,
    veil: Veil,
) {
    let occlusion = Occlusion {
        depth: scene,
        plane,
        compare: CompareOp::Greater,
    };
    for ring in shadow {
        let seen = Placed {
            color: veil.over(ring.color),
            ..*ring
        };
        fill_occluded(canvas, &seen, &occlusion, &mut brush.shape);
    }
}

/// The second half of [`draw`]: the figure's own surfaces, far-first.
pub fn figure<C: Canvas>(canvas: &mut C, placement: &Placement, brush: &mut Brush, veil: Veil) {
    surfaces(canvas, placement, None, brush, veil);
}

/// [`figure`] in a scene: each strip hidden wherever `scene` holds something
/// nearer than the strip's own plane.
///
/// The scene's depth is read and never written, so the figure's own parts
/// still cover one another by the far-first order alone.
pub fn figure_occluded<C: Canvas>(
    canvas: &mut C,
    placement: &Placement,
    scene: &DepthBuffer,
    brush: &mut Brush,
    veil: Veil,
) {
    surfaces(canvas, placement, Some(scene), brush, veil);
}

/// Draw `placement`'s surfaces, far-first, each hidden wherever `scene` holds something
/// nearer: of each the bed under every seam it shares with one drawn after it, then its
/// strips.
fn surfaces<C: Canvas>(
    canvas: &mut C,
    placement: &Placement,
    scene: Option<&DepthBuffer>,
    brush: &mut Brush,
    veil: Veil,
) {
    let hidden = |depth, plane| Occlusion {
        depth,
        plane,
        compare: CompareOp::Greater,
    };
    let Brush {
        outlines, scans, ..
    } = brush;
    for side in placement.sides() {
        beds(side, outlines, |bed, within, tone, other| {
            let behind = scene.map(|depth| [side, other].map(|side| hidden(depth, side.beneath())));
            let behind = behind.as_ref().map_or(&[][..], |behind| behind);
            let bed = bed.each_ref().map(|outline| &outline[..]);
            let tone = veil.over(tone);
            canvas.fill_interior_subpixel(&bed, within, tone, behind, &mut scans[0]);
        });
        for (strip, outline) in side.strips().zip(outlines.iter_mut()) {
            fill_in(outline, walk(&strip));
        }
        let pieces = core::array::from_fn(|band| {
            let strip = side.strip(band);
            Piece {
                outline: &outlines[band],
                color: veil.over(strip.color),
                occlusion: scene.map(|depth| hidden(depth, strip.plane)),
            }
        });
        canvas.fill_pieces_subpixel(pieces, scans);
    }
}

/// The outlines a bed is laid of: two surfaces, and what each shows of the ring they share.
const BEDDING: usize = 4;

const _: () = assert!(BEDDING == BANDS, "the outlines a brush holds serve both");

/// Walk into `outlines` the bed beneath each seam `side` shares with a surface drawn after
/// it, and give it to `lay` with the pixels it is wanted in, the tone it is laid in and the
/// other. Two surfaces that each cover their own part of a pixel would else let what is
/// behind the figure through it, where an edge of each crosses it: which is only where both
/// reach. Inside a sharp bend their edges part from the ring itself before they meet, and
/// what lies within that is the figure's too.
fn beds<'p>(
    side: Side<'p>,
    outlines: &mut [Outline; BEDDING],
    mut lay: impl FnMut(&[Outline; BEDDING], Region, Color, Side<'p>),
) {
    // Of a tone seen through, a bed would show as well as what lies on it.
    let tone = side.strip(BANDS / 2).color;
    if tone.a != u8::MAX {
        return;
    }
    for (other, end) in side.meets() {
        let [own, its, own_cut, its_cut] = &mut *outlines;
        fill_in(own, round(side));
        fill_in(its, round(other));
        let Some(within) = common([own, its]) else {
            continue;
        };
        fill_in(own_cut, side.across(end));
        fill_in(its_cut, other.across(1 - end));
        lay(outlines, within, tone, other);
    }
}

/// The pixels both of `outlines` reach.
fn common(outlines: [&Outline; 2]) -> Option<Region> {
    let (mut least, mut most) = ((0, 0), (i32::MAX, i32::MAX));
    for outline in outlines {
        let (left, top, right, bottom) = bounds(outline.iter().copied())?;
        let [left, top, right, bottom] =
            [left, top, right, bottom].map(|at| at.div_euclid(SUBPIXEL));
        least = (left.max(least.0), top.max(least.1));
        most = (right.min(most.0), bottom.min(most.1));
    }
    let along = |least: i32, most: i32| {
        let pixels = u32::try_from(most.checked_sub(least)?).ok()? + 1;
        Some((u32::try_from(least).ok()?, pixels))
    };
    let ((x, width), (y, height)) = (along(least.0, most.0)?, along(least.1, most.1)?);
    Some(Region {
        x,
        y,
        width,
        height,
    })
}

/// The points round the whole of `side`.
fn round(side: Side<'_>) -> impl Iterator<Item = (i32, i32)> + '_ {
    // Each boundary between the two rings the ends are walked across.
    let between = |edge| {
        let down = side.boundary(edge);
        down.get(1..down.len().saturating_sub(1))
            .unwrap_or_default()
    };
    let down = between(0).iter().copied();
    let up = between(BANDS).iter().rev().copied();
    down.chain(side.across(1))
        .chain(up)
        .chain(side.across(0).rev())
}

/// Hold `points` in `out`, and nothing else.
fn fill_in(out: &mut Outline, points: impl Iterator<Item = (i32, i32)>) {
    out.clear();
    for point in points {
        let _ = out.try_push(point);
    }
}

/// What drawing `placement` would cost.
///
/// Measured off the outlines the painter would fill rather than estimated
/// from the parts' extents, so a part whose mesh grew more rings shows up
/// here.
#[must_use]
pub fn cost(placement: &Placement) -> Cost {
    let mut outlines: [Outline; BANDS] = Default::default();
    let mut cost = Cost {
        points: 0,
        fill_area: 0.0,
    };
    let mut add = |points: usize, area: f64| {
        let points = u32::try_from(points).unwrap_or(u32::MAX);
        cost.points = cost.points.saturating_add(points);
        cost.fill_area += area;
    };
    for side in placement.sides() {
        beds(side, &mut outlines, |bed, within, _, _| {
            add(
                bed.iter().map(ArrayVec::len).sum(),
                f64::from(within.width) * f64::from(within.height),
            );
        });
        for strip in side.strips() {
            fill_in(&mut outlines[0], walk(&strip));
            add(outlines[0].len(), enclosed(&outlines[0]));
        }
    }
    cost
}

/// The points round `strip`, in the scan converter's own units.
fn walk<'s>(strip: &Strip<'s>) -> impl Iterator<Item = (i32, i32)> + 's {
    let [first, last] = strip.corners;
    let down = strip.near.iter().copied();
    let up = strip.far.iter().rev().copied();
    down.chain(last).chain(up).chain(first)
}

/// The area an outline in sub-pixel units encloses, in whole pixels.
fn enclosed(outline: &[(i32, i32)]) -> f64 {
    let after = outline.iter().cycle().skip(1);
    let twice: f64 = outline
        .iter()
        .zip(after)
        .map(|(&(x0, y0), &(x1, y1))| f64::from(x0) * f64::from(y1) - f64::from(x1) * f64::from(y0))
        .sum();
    let unit = f64::from(SUBPIXEL) * f64::from(SUBPIXEL);
    mathf::fabs(twice) * 0.5 / unit
}

#[cfg(test)]
#[path = "paint/tests.rs"]
mod tests;
