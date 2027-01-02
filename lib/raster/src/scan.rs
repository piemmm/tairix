//! The one scan converter every filled shape goes through.
//!
//! A shape reaches here as a set of closed contours in integer coordinates,
//! and leaves as a per-pixel alpha: what the
//! [`Surface`](crate::surface::Surface) fill entry points composite. Solid
//! artwork, grid-fitted device-space chrome, and a multi-contour SVG path are
//! the same problem, so there is one converter rather than one per caller.
//!
//! # Coverage is the area, not a sample count
//!
//! A pixel's alpha is the *exact fraction of its area* the shape covers. Point
//! sampling instead quantises both the answer and the edge's position, which
//! reads as soft, lopsided artwork — a shape symmetric about its centre comes
//! out asymmetric — and downscaled icons, a 256-unit drawing in twenty-odd
//! pixels with strokes a fraction of a pixel wide, show it plainly.
//!
//! The area is accumulated the way FreeType's grey rasteriser does it. Each
//! pixel of a row owns two signed accumulators: `cover`, the vertical extent
//! of the edges crossing it, and `area`, twice the trapezoid area those edges
//! cut off to their left. One left-to-right sweep carrying the running `cover`
//! yields every pixel's signed coverage, which the [`FillRule`] turns into
//! alpha. Nothing is sorted and each edge is visited once per row it touches,
//! so a row costs its edges plus its pixels rather than a sorted pass per
//! sample row.
//!
//! Every coordinate is integer, so a shape rasterises identically on every
//! target. Vertices are clamped to a bound far outside any allocatable surface
//! on the way in, which keeps every product well inside `i64` and makes the
//! whole converter total for adversarial input.

use core::cmp::Ordering;
use core::ops::Range;

use alloc::vec::Vec;

use crate::resample::Region;
use crate::surface::SUBPIXEL;

pub use tairix_bezier::FillRule;

/// Sub-units per pixel along each axis inside the converter.
///
/// The grid every vertex is snapped to, so it is also the finest edge
/// placement the coverage can distinguish: a 256th of a pixel, far below the
/// 255 alpha levels the result is quoted in.
pub(crate) const UNIT: i64 = SCAN_UNIT as i64;

/// Sub-units per pixel along each axis inside the converter: what a
/// [`RowPiece`]'s ends are counted in.
pub const SCAN_UNIT: u32 = 256;

/// What a wholly covered pixel accumulates: twice its area, in sub-units
/// squared.
///
/// Twice, because a trapezoid's area is accumulated without its halving — the
/// factor cancels here rather than being carried through every edge.
const FULL: i64 = 2 * UNIT * UNIT;

/// The largest pixel extent a drawing may have for vector artwork to be
/// placed in it exactly.
///
/// A million pixels — no surface that can be allocated comes close to it, so
/// a shape placed inside one is unaffected, and a picture drawn this large is
/// already two hundred and seventy times a 4K screen. A drawing stated larger
/// would have its vertices clamped and be silently distorted, so an entry
/// point that takes a drawing extent refuses one above this rather than
/// clamping.
///
/// A fixed containment bound: it is what keeps the converter's arithmetic
/// exact, not a capacity anything is sized from.
pub const MAX_DRAWING_EXTENT: u32 = 1 << 20;

/// [`MAX_DRAWING_EXTENT`] in sub-units: the furthest from the origin a vertex
/// may sit.
///
/// Clamping to it bounds every product an intersection computes to roughly
/// `2^58`, so the arithmetic stays exact in `i64` for any `i32` input a
/// caller (or an attacker) supplies rather than overflowing.
pub(crate) const COORD_LIMIT: i64 = MAX_DRAWING_EXTENT as i64 * UNIT;

/// How a pixel an edge crosses is covered.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum Coverage {
    /// By the exact fraction of its area inside.
    #[default]
    Area,
    /// Wholly or not at all, by whether its centre is inside: what a picture
    /// that holds no partial coverage is drawn with.
    Centre,
}

/// The alpha a pixel that accumulated `signed` coverage takes under `rule`.
///
/// A pixel covered twice over accumulates twice [`FULL`]; the rule decides
/// whether that is opaque (non-zero) or cancels (even-odd), which is the
/// same question the rules answer for a point, asked of an area.
fn rule_alpha(rule: FillRule, signed: i64) -> u8 {
    let covered = match rule {
        FillRule::NonZero => i64::try_from(signed.unsigned_abs())
            .unwrap_or(FULL)
            .min(FULL),
        FillRule::EvenOdd => {
            let wrapped = signed.rem_euclid(2 * FULL);
            if wrapped > FULL {
                2 * FULL - wrapped
            } else {
                wrapped
            }
        }
    };
    let scaled = (covered * 255 + FULL / 2) / FULL;
    u8::try_from(scaled.clamp(0, 255)).unwrap_or(u8::MAX)
}

/// How a contour's own coordinates reach sub-units, and how a pixel centre
/// gets back to them.
///
/// The two directions are held separately on purpose: the forward map must be
/// exact integer arithmetic, because it decides the coverage, while the
/// backward map only feeds a [`Paint`](crate::paint::Paint) sampler that works
/// in `f64`.
#[derive(Copy, Clone, Debug)]
pub(crate) struct SampleSpace {
    /// Sub-units per `denominator` contour units, horizontally.
    numerator_x: i64,
    /// Sub-units per `denominator` contour units, vertically.
    numerator_y: i64,
    /// The contour-space span the numerators are quoted over; never zero.
    denominator: i64,
    /// Contour units per pixel, horizontally then vertically.
    contour_per_pixel: (f64, f64),
    /// The drawing pixel the mapped contour space starts at — a surface
    /// holding one rectangle of a larger drawing
    /// ([`Surface::with_origin`](crate::surface::Surface::with_origin)) places
    /// its artwork where the drawing says, not where its buffer begins.
    origin: (u32, u32),
}

impl SampleSpace {
    /// Artwork authored on a square `design`×`design` grid and stretched over
    /// the whole of the surface's own `(x, y, width, height)` rectangle of the
    /// drawing.
    ///
    /// A `design` of zero would divide by zero, so it is read as `1`.
    pub(crate) fn design(design: u32, rect: (u32, u32, u32, u32)) -> Self {
        let (x, y, width, height) = rect;
        let design = design.max(1);
        Self::new(
            i64::from(width) * UNIT,
            i64::from(height) * UNIT,
            i64::from(design),
            (
                f64::from(design) / f64::from(width.max(1)),
                f64::from(design) / f64::from(height.max(1)),
            ),
            (x, y),
        )
    }

    /// Vertices already in device [`SUBPIXEL`] units, placed from the
    /// drawing's own origin rather than stretched across the surface.
    pub(crate) fn device() -> Self {
        Self::per_pixel(SUBPIXEL.unsigned_abs())
    }

    /// Vertices in `units` per pixel, placed from the drawing's own origin.
    fn per_pixel(units: u32) -> Self {
        Self::new(
            UNIT,
            UNIT,
            i64::from(units),
            (f64::from(units), f64::from(units)),
            (0, 0),
        )
    }

    /// The one place the divisor is forced positive, so no mapping below can
    /// divide by zero.
    fn new(
        numerator_x: i64,
        numerator_y: i64,
        denominator: i64,
        contour_per_pixel: (f64, f64),
        origin: (u32, u32),
    ) -> Self {
        Self {
            numerator_x,
            numerator_y,
            denominator: denominator.max(1),
            contour_per_pixel,
            origin,
        }
    }

    /// `point` in sub-units.
    fn to_sample(self, point: (i32, i32)) -> (i64, i64) {
        (
            placed(
                scale_axis(point.0, self.numerator_x, self.denominator),
                self.origin.0,
            ),
            placed(
                scale_axis(point.1, self.numerator_y, self.denominator),
                self.origin.1,
            ),
        )
    }

    /// How many contour units one pixel spans, horizontally then vertically.
    ///
    /// What a pattern sizes its tile from, so the tile is rendered at the
    /// density the fill reads it back at.
    pub(crate) fn contour_per_pixel(self) -> (f64, f64) {
        self.contour_per_pixel
    }

    /// The contour-space coordinate of pixel `(x, y)`'s centre — where a
    /// gradient or a pattern is sampled for that pixel.
    pub(crate) fn pixel_centre(self, x: u32, y: u32) -> (f64, f64) {
        (
            (f64::from(x.saturating_sub(self.origin.0)) + 0.5) * self.contour_per_pixel.0,
            (f64::from(y.saturating_sub(self.origin.1)) + 0.5) * self.contour_per_pixel.1,
        )
    }
}

/// One non-horizontal edge of a contour, in sub-units, oriented downward.
///
/// A horizontal edge encloses no area and crosses no row, so it is never
/// built.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Edge {
    /// The y of the edge's upper endpoint.
    pub(crate) top: i64,
    /// The y of its lower endpoint.
    pub(crate) bottom: i64,
    /// The x at `top`.
    pub(crate) x_top: i64,
    /// The x at `bottom`.
    pub(crate) x_bottom: i64,
    /// `1` when the contour ran downward through this edge and `-1` when it
    /// ran upward: the winding the coverage accumulates.
    direction: i32,
    /// Which of its shape's contours it is of.
    contour: u32,
}

impl Edge {
    /// Where this edge sits at `y`, which the caller keeps inside
    /// `top..=bottom`.
    pub(crate) fn x_at(&self, y: i64) -> i64 {
        let rise = self.bottom - self.top;
        let run = self.x_bottom - self.x_top;
        if run == 0 || rise <= 0 {
            return self.x_top;
        }
        self.x_top + rounded_div(run * (y - self.top), rise)
    }

    /// The samples at or past this edge's crossing, [`Self::x_at`], on every
    /// row it spans.
    ///
    /// The crossing rounds half away from zero from `x_top`, so for an
    /// integer sample the comparison is an integer inequality, its constant
    /// differing with the sign of the run.
    pub(crate) fn at_or_past(&self) -> HalfPlane {
        let rise = self.bottom - self.top;
        let run = self.x_bottom - self.x_top;
        let half = rise / 2;
        let slack = if run > 0 { rise - half - 1 } else { half };
        HalfPlane {
            a: rise,
            b: -run,
            c: run * self.top - rise * self.x_top + slack,
        }
    }

    /// The samples inside this edge of a polygon whose signed area has the
    /// sign `winding`: past the crossing where the edge runs against the
    /// winding, short of it where it runs with it.
    pub(crate) fn inside(&self, winding: i64) -> HalfPlane {
        let past = self.at_or_past();
        if i64::from(self.direction) * winding < 0 {
            past
        } else {
            past.complement()
        }
    }
}

/// The samples one side of an edge: `(x, y)` sub-units, `y` among the rows
/// the edge spans, is inside where `a·x + b·y + c ≥ 0`.
///
/// The converter's coverage rule stated once, for a row walker and a block
/// evaluator alike: every product stays far inside `i64` for samples within
/// [`COORD_LIMIT`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct HalfPlane {
    pub(crate) a: i64,
    pub(crate) b: i64,
    pub(crate) c: i64,
}

impl HalfPlane {
    /// Its value at `(x, y)`: inside where non-negative.
    pub(crate) const fn at(self, x: i64, y: i64) -> i64 {
        self.a * x + self.b * y + self.c
    }

    /// The samples this half-plane leaves out.
    pub(crate) const fn complement(self) -> Self {
        Self {
            a: -self.a,
            b: -self.b,
            c: -self.c - 1,
        }
    }
}

/// The fraction bits a [`Walker`] holds its place to, which put it within an eighth of a
/// sub-unit at the far end of the longest edge there is.
const FRACTION: u32 = 32;

/// An edge being walked down.
#[derive(Copy, Clone, Debug)]
struct Walker {
    /// Where it is at the line the walk has reached and what it moves by a line, in
    /// sub-units and [`FRACTION`] bits below them, half a one added so that the whole part
    /// is the nearest.
    x: i64,
    step: i64,
    /// Where it comes into the slab it was last taken down and where it goes out, in
    /// sub-units.
    enters: i64,
    leaves: i64,
    bottom: i64,
    /// The winding it adds to everything right of it, and the contour it is that of.
    direction: i32,
    contour: u32,
}

impl Walker {
    /// `edge` where it is at `line`, which it runs on past.
    fn at(edge: &Edge, line: i64) -> Self {
        let rise = (edge.bottom - edge.top).max(1);
        let step = ((edge.x_bottom - edge.x_top) << FRACTION) / rise;
        Self {
            x: (edge.x_top << FRACTION) + (1 << (FRACTION - 1)) + step * (line - edge.top),
            step,
            enters: 0,
            leaves: 0,
            bottom: edge.bottom,
            direction: edge.direction,
            contour: edge.contour,
        }
    }
}

/// A walk down a shape's edges, a line at a time.
struct Walk<'s> {
    edges: &'s [Edge],
    /// Those that run on past the line reached.
    live: &'s mut Vec<Walker>,
    /// How often each contour winds about the place a sweep across them is at: nought for
    /// every one between sweeps, a contour being closed.
    windings: &'s mut Vec<i32>,
    /// How many have begun at or above it.
    begun: usize,
    at: i64,
}

impl<'s> Walk<'s> {
    /// A walk of `edges`, sorted by their tops, that has reached no line.
    const fn new(edges: &'s [Edge], live: &'s mut Vec<Walker>, windings: &'s mut Vec<i32>) -> Self {
        Self {
            edges,
            live,
            windings,
            begun: 0,
            at: i64::MAX,
        }
    }

    /// Go to `line`, over again from the top where it lies above the last: whether the
    /// edges that run on past it can be held.
    fn reach(&mut self, line: i64) -> bool {
        if line < self.at {
            self.live.clear();
            self.begun = 0;
            let last = self.edges.iter().map(|edge| edge.contour).max();
            let contours = last.map_or(0, |last| index(last) + 1);
            if self.live.try_reserve(self.edges.len()).is_err() || !fit(self.windings, contours) {
                return false;
            }
        } else {
            let down = line - self.at;
            self.live.retain_mut(|walker| {
                let runs_on = walker.bottom > line;
                if runs_on {
                    walker.x += walker.step * down;
                }
                runs_on
            });
        }
        self.at = line;
        let waiting = self.edges.iter().skip(self.begun);
        for edge in waiting.take_while(|edge| edge.top <= line) {
            self.begun += 1;
            if edge.bottom > line {
                self.live.push(Walker::at(edge, line));
            }
        }
        true
    }

    /// The first line past the one reached that an edge begins or ends at, or `floor`.
    fn next_vertex(&self, floor: i64) -> i64 {
        let begins = self.edges.get(self.begun).map_or(floor, |edge| edge.top);
        let ends = self.live.iter().map(|walker| walker.bottom);
        ends.fold(floor.min(begins), i64::min)
    }

    /// Take the live edges down the slab from the line reached to `end`, no further than
    /// [`Self::next_vertex`], and put them in the order they run down it in: the line
    /// above where the first of those beside each other cross, where any do.
    fn cross(&mut self, end: i64) -> Option<i64> {
        let down = end - self.at;
        for walker in self.live.iter_mut() {
            walker.enters = walker.x >> FRACTION;
            walker.leaves = (walker.x + walker.step * down) >> FRACTION;
        }
        self.live
            .sort_unstable_by_key(|walker| walker.enters + walker.leaves);
        let crossings = self.live.windows(2).filter_map(|pair| {
            let (entering, leaving) = (
                pair[1].enters - pair[0].enters,
                pair[1].leaves - pair[0].leaves,
            );
            let crossed = (entering < 0) != (leaving < 0) && entering != 0 && leaving != 0;
            crossed.then(|| self.at + down * entering / (entering - leaving))
        });
        crossings.min()
    }

    /// Hand `gap` each two neighbours in the slab last crossed that what lies between is
    /// inside no contour, each its own shape by `rule`.
    fn gaps(&mut self, rule: FillRule, mut gap: impl FnMut(&Walker, &Walker)) {
        let mut within = 0;
        for (at, near) in self.live.iter().enumerate() {
            if let Some(winding) = self.windings.get_mut(index(near.contour)) {
                let was = rule.inside(i64::from(*winding));
                *winding += near.direction;
                match (was, rule.inside(i64::from(*winding))) {
                    (false, true) => within += 1,
                    (true, false) => within -= 1,
                    _ => {}
                }
            }
            let Some(far) = self.live.get(at + 1) else {
                break;
            };
            if within == 0 && (far.enters > near.enters || far.leaves > near.leaves) {
                gap(near, far);
            }
        }
    }
}

/// Contour `contour` as a place in a list of them.
fn index(contour: u32) -> usize {
    usize::try_from(contour).unwrap_or(usize::MAX)
}

/// A straight piece of an edge, clipped to one pixel row and travelling
/// downward.
#[derive(Copy, Clone)]
struct Piece {
    from: (i64, i64),
    to: (i64, i64),
    /// The winding direction of the edge this piece came from.
    sign: i64,
}

impl Piece {
    /// Where the piece sits at `x`, kept inside its own y range so the pieces
    /// of one edge always join up.
    fn y_at(self, x: i64) -> i64 {
        let run = self.to.0 - self.from.0;
        if run == 0 {
            return self.from.1;
        }
        let rise = self.to.1 - self.from.1;
        let y = self.from.1 + rounded_div(rise * (x - self.from.0), run);
        y.clamp(self.from.1, self.to.1)
    }
}

/// One pixel row's accumulators: the signed vertical extent and twice the
/// signed left-hand trapezoid area each pixel's edges contribute.
struct Cells<'a> {
    cover: &'a mut [i64],
    area: &'a mut [i64],
    /// The cover of everything left of the window, which every pixel in it
    /// sees. Those pixels are not drawn, but their winding still decides
    /// whether the first drawn pixel is inside.
    carry: i64,
    /// One past the window's last sub-unit, in window-relative coordinates.
    right: i64,
    /// The first and last cells any edge has added to.
    touched: Option<(usize, usize)>,
}

impl Cells<'_> {
    /// Accumulate one downward piece of an edge, already clipped to the row
    /// and expressed relative to the window's first pixel.
    fn segment(&mut self, from: (i64, i64), to: (i64, i64), sign: i64) {
        if from.0 == to.0 {
            self.vertical(from, to, sign);
            return;
        }
        if let Some(piece) = self.clip(Piece { from, to, sign }) {
            self.walk(piece);
        }
    }

    /// A piece that stays in one column: no cell walk, just its own cell.
    fn vertical(&mut self, from: (i64, i64), to: (i64, i64), sign: i64) {
        if from.0 < 0 {
            self.carry += sign * (to.1 - from.1);
            return;
        }
        if from.0 >= self.right {
            return;
        }
        self.add(self.cell_of(from.0), from, to, sign);
    }

    /// Trim `piece` to the window, folding the part left of it into
    /// [`Self::carry`] and discarding the part right of it.
    ///
    /// Both are exact: a pixel's coverage depends on the winding of every cell
    /// to its left but on the geometry of none of them, and on nothing to its
    /// right at all.
    fn clip(&mut self, mut piece: Piece) -> Option<Piece> {
        let ascending = piece.from.0 < piece.to.0;
        let (low, high) = if ascending {
            (piece.from.0, piece.to.0)
        } else {
            (piece.to.0, piece.from.0)
        };
        if high <= 0 {
            self.carry += piece.sign * (piece.to.1 - piece.from.1);
            return None;
        }
        if low >= self.right {
            return None;
        }
        if low < 0 {
            let y = piece.y_at(0);
            if ascending {
                self.carry += piece.sign * (y - piece.from.1);
                piece.from = (0, y);
            } else {
                self.carry += piece.sign * (piece.to.1 - y);
                piece.to = (0, y);
            }
        }
        if high > self.right {
            let y = piece.y_at(self.right);
            if ascending {
                piece.to = (self.right, y);
            } else {
                piece.from = (self.right, y);
            }
        }
        Some(piece)
    }

    /// Split `piece` at each column boundary it crosses and accumulate every
    /// part into the cell that holds it.
    fn walk(&mut self, piece: Piece) {
        let first = self.cell_of(piece.from.0);
        let last = self.cell_of(piece.to.0);
        let mut at = piece.from;
        match last.cmp(&first) {
            Ordering::Equal => {}
            Ordering::Greater => {
                for cell in first..last {
                    at = self.step(cell, at, piece, cell_base(cell + 1));
                }
            }
            Ordering::Less => {
                for cell in ((last + 1)..=first).rev() {
                    at = self.step(cell, at, piece, cell_base(cell));
                }
            }
        }
        self.add(last, at, piece.to, piece.sign);
    }

    /// Accumulate `piece` from `at` to where it crosses `boundary`, and report
    /// that crossing as the next part's start.
    fn step(&mut self, cell: usize, at: (i64, i64), piece: Piece, boundary: i64) -> (i64, i64) {
        let crossing = (boundary, piece.y_at(boundary).clamp(at.1, piece.to.1));
        self.add(cell, at, crossing, piece.sign);
        crossing
    }

    /// Add the part of an edge running `from` → `to` within `cell`.
    fn add(&mut self, cell: usize, from: (i64, i64), to: (i64, i64), sign: i64) {
        let height = to.1 - from.1;
        if height == 0 {
            return;
        }
        let base = cell_base(cell);
        let (Some(cover), Some(area)) = (self.cover.get_mut(cell), self.area.get_mut(cell)) else {
            return;
        };
        *cover += sign * height;
        *area += sign * height * ((from.0 - base) + (to.0 - base));
        self.touched = Some(self.touched.map_or((cell, cell), |(first, last)| {
            (first.min(cell), last.max(cell))
        }));
    }

    /// The cell holding window-relative `x`, which the caller keeps in
    /// `0..=right`.
    fn cell_of(&self, x: i64) -> usize {
        let cell = usize::try_from(x / UNIT).unwrap_or(0);
        cell.min(self.cover.len().saturating_sub(1))
    }
}

/// The memory a scan conversion works in: its edge table, one row of
/// accumulators, that row's alphas, and a row of weights a wash multiplies
/// them into.
///
/// Held by a caller that fills many shapes — a scene of figures, a frame of
/// glyphs — so its fills allocate nothing once the buffers have grown to the
/// largest of them. Its accumulators and windings are all nought between
/// fills, which is what spares a fill clearing them; nothing else it holds
/// means anything.
#[derive(Debug, Default)]
pub struct ScanScratch {
    edges: Vec<Edge>,
    cover: Vec<i64>,
    area: Vec<i64>,
    alphas: Vec<u8>,
    weights: Vec<u8>,
    crossings: Vec<(i64, i32)>,
    live: Vec<Walker>,
    windings: Vec<i32>,
}

impl ScanScratch {
    /// Empty buffers.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            edges: Vec::new(),
            cover: Vec::new(),
            area: Vec::new(),
            alphas: Vec::new(),
            weights: Vec::new(),
            crossings: Vec::new(),
            live: Vec::new(),
            windings: Vec::new(),
        }
    }

    /// Scan-convert `contours`, their vertices `units` to a pixel from the
    /// drawing's origin, for a caller that lays coverage down itself a row
    /// at a time; `None` where they enclose nothing or their edges cannot be
    /// held.
    pub fn coverage_rows<C: AsRef<[(i32, i32)]>>(
        &mut self,
        contours: &[C],
        units: u32,
        rule: FillRule,
        coverage: Coverage,
    ) -> Option<CoverageRows<'_>> {
        let fill = ScanFill::new(contours, SampleSpace::per_pixel(units), rule, self)?;
        Some(CoverageRows { fill, coverage })
    }

    /// [`coverage_rows`](Self::coverage_rows) for contours authored on a
    /// square `design`×`design` grid stretched over the `(x, y, width,
    /// height)` rectangle `rect` of the drawing, as
    /// [`Surface::fill_polygon`](crate::Surface::fill_polygon) places them,
    /// covered by area.
    pub fn design_rows<C: AsRef<[(i32, i32)]>>(
        &mut self,
        contours: &[C],
        design: u32,
        rect: (u32, u32, u32, u32),
        rule: FillRule,
    ) -> Option<CoverageRows<'_>> {
        let fill = ScanFill::new(contours, SampleSpace::design(design, rect), rule, self)?;
        Some(CoverageRows {
            fill,
            coverage: Coverage::Area,
        })
    }
}

/// One edge of a shape clipped to one pixel row, travelling downward: its
/// ends in [`SCAN_UNIT`] sub-units a pixel from the drawing's origin, and the
/// winding the coverage accumulates along it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RowPiece {
    /// Its upper end.
    pub from: (i64, i64),
    /// Its lower end.
    pub to: (i64, i64),
    /// `1` where the contour ran downward through it, `-1` where upward.
    pub winding: i32,
}

/// The pieces of `edges`, sorted by their tops, that cross row `row`, each
/// clipped to it: what the row's coverage accumulates.
fn row_pieces(edges: &[Edge], row: u32) -> impl Iterator<Item = RowPiece> + '_ {
    let top = i64::from(row) * UNIT;
    let bottom = top + UNIT;
    edges
        .iter()
        .take_while(move |edge| edge.top < bottom)
        .filter_map(move |edge| {
            let from_y = edge.top.max(top);
            let to_y = edge.bottom.min(bottom);
            (from_y < to_y).then(|| RowPiece {
                from: (edge.x_at(from_y), from_y),
                to: (edge.x_at(to_y), to_y),
                winding: edge.direction,
            })
        })
}

/// A shape's coverage, a row at a time: what [`ScanScratch::coverage_rows`]
/// answers.
pub struct CoverageRows<'s> {
    fill: ScanFill<'s>,
    coverage: Coverage,
}

impl CoverageRows<'_> {
    /// The pixels `(x0, x1, y0, y1)`, half open, that can hold any coverage,
    /// within the `(x, y, width, height)` rectangle `within`; `None` where the
    /// shape misses it.
    #[must_use]
    pub fn bounds(&self, within: (u32, u32, u32, u32)) -> Option<(u32, u32, u32, u32)> {
        self.fill.bounds(within)
    }

    /// Row `y`'s pieces: every edge crossing it, clipped to it, in the order
    /// the converter accumulates them.
    pub fn pieces(&self, y: u32) -> impl Iterator<Item = RowPiece> + '_ {
        row_pieces(self.fill.edges, y)
    }

    /// The rule that decides which of the regions the edges enclose is
    /// inside.
    #[must_use]
    pub const fn rule(&self) -> FillRule {
        self.fill.rule
    }

    /// Write row `y`'s coverage of the pixels from column `x` into `out`, a
    /// pixel an entry and `255` wholly covered, answering the entries that
    /// may hold any; every other entry is written nought. A row the allocator
    /// refuses room for covers nothing rather than aborting.
    pub fn row(&mut self, y: u32, x: u32, out: &mut [u8]) -> Range<usize> {
        let covered = match self.coverage {
            Coverage::Area => {
                if !self.fill.prepare(out.len()) {
                    out.fill(0);
                    return 0..0;
                }
                let covered = self.fill.coverage_row(y, x, out.len());
                if let (Some(from), Some(into)) = (
                    self.fill.alphas().get(covered.clone()),
                    out.get_mut(covered.clone()),
                ) {
                    into.copy_from_slice(from);
                }
                covered
            }
            Coverage::Centre => return self.fill.centre_row(y, x, out),
        };
        if let Some(before) = out.get_mut(..covered.start) {
            before.fill(0);
        }
        if let Some(after) = out.get_mut(covered.end..) {
            after.fill(0);
        }
        covered
    }
}

/// A scan-converted shape: its edges, its extent, the rule that decides which
/// of the regions they enclose is inside, and the row buffers it works in.
pub(crate) struct ScanFill<'s> {
    edges: &'s [Edge],
    cover: &'s mut Vec<i64>,
    area: &'s mut Vec<i64>,
    alphas: &'s mut Vec<u8>,
    weights: &'s mut Vec<u8>,
    crossings: &'s mut Vec<(i64, i32)>,
    walk: Walk<'s>,
    rule: FillRule,
    /// The sub-unit bounding box of every vertex, as far as [`Self::narrow`] lets it.
    extent: Extent,
}

/// The sub-unit extremes of a shape's vertices.
struct Extent {
    min_x: i64,
    max_x: i64,
    min_y: i64,
    max_y: i64,
}

impl<'s> ScanFill<'s> {
    /// Build the converter for `contours` in `scratch`, or `None` when they
    /// enclose no area at all or the edge table does not fit.
    ///
    /// A contour is implicitly closed, and one with fewer than three points
    /// bounds nothing and is skipped; a list whose every contour is skipped —
    /// or which is empty — yields `None` so the caller draws nothing without
    /// scanning a single row.
    pub(crate) fn new<C: AsRef<[(i32, i32)]>>(
        contours: &[C],
        space: SampleSpace,
        rule: FillRule,
        scratch: &'s mut ScanScratch,
    ) -> Option<Self> {
        let ScanScratch {
            edges,
            cover,
            area,
            alphas,
            weights,
            crossings,
            live,
            windings,
        } = scratch;
        edges.clear();
        let points = contours.iter().fold(0usize, |count, contour| {
            count.saturating_add(contour.as_ref().len())
        });
        edges.try_reserve(points).ok()?;
        let mut extent = Extent {
            min_x: i64::MAX,
            max_x: i64::MIN,
            min_y: i64::MAX,
            max_y: i64::MIN,
        };
        for (index, contour) in (0..).zip(contours) {
            let points = contour.as_ref();
            if points.len() < 3 {
                continue;
            }
            let Some(&last) = points.last() else {
                continue;
            };
            let mut previous = space.to_sample(last);
            for &point in points {
                let (x, y) = space.to_sample(point);
                extent.min_x = extent.min_x.min(x);
                extent.max_x = extent.max_x.max(x);
                extent.min_y = extent.min_y.min(y);
                extent.max_y = extent.max_y.max(y);
                if let Some(edge) = edge_between(previous, (x, y)) {
                    edges.push(Edge {
                        contour: index,
                        ..edge
                    });
                }
                previous = (x, y);
            }
        }
        if edges.is_empty() {
            return None;
        }
        // Sorted by upper endpoint so a row's scan can stop at the first edge
        // that starts below it instead of testing the whole list.
        edges.sort_unstable_by_key(|edge| edge.top);
        let edges: &'s Vec<Edge> = edges;
        Some(Self {
            edges,
            cover,
            area,
            alphas,
            weights,
            crossings,
            walk: Walk::new(edges, live, windings),
            rule,
            extent,
        })
    }

    /// Write whole-or-nothing coverage of row `row` into `out`, its first
    /// entry pixel `first_pixel`: a pixel is covered wholly where its centre
    /// is inside. The edges crossing the row's centre line are found, ordered
    /// across it, and walked once, so a row costs its crossings and its
    /// width; a centre on an edge belongs to the run to its right. Answers
    /// the entries that hold any coverage.
    pub(crate) fn centre_row(
        &mut self,
        row: u32,
        first_pixel: u32,
        out: &mut [u8],
    ) -> Range<usize> {
        out.fill(0);
        let y = i64::from(row) * UNIT + UNIT / 2;
        self.crossings.clear();
        if self.crossings.try_reserve(self.edges.len()).is_err() {
            return 0..0;
        }
        for edge in self.edges {
            if edge.top > y {
                break;
            }
            if y < edge.bottom {
                self.crossings.push((edge.x_at(y), edge.direction));
            }
        }
        self.crossings.sort_unstable_by_key(|&(x, _)| x);
        let len = i64::try_from(out.len()).unwrap_or(i64::MAX);
        let column = |x: i64| {
            usize::try_from((first_centre_from(x) - i64::from(first_pixel)).clamp(0, len))
                .unwrap_or(0)
        };
        let mut written: Option<Range<usize>> = None;
        let mut winding = 0i64;
        for pair in self.crossings.windows(2) {
            winding += i64::from(pair[0].1);
            let (from, to) = (column(pair[0].0), column(pair[1].0));
            if !self.rule.inside(winding) || from >= to {
                continue;
            }
            if let Some(span) = out.get_mut(from..to) {
                span.fill(u8::MAX);
            }
            written = Some(written.map_or(from..to, |held| held.start.min(from)..held.end.max(to)));
        }
        written.unwrap_or(0..0)
    }

    /// Write which pixels of row `row` lie wholly inside the contours between them, each
    /// its own shape by the rule, as [`Self::coverage_row`] writes how much of each does:
    /// `255` for one that does and nought for one that does not, over the entries answered.
    ///
    /// Shapes that overlap come to more by area than they cover, two that hold the same
    /// half of a pixel to all of it, so this asks it of the points themselves. The row is
    /// taken in slabs its edges keep their order down, in which a gap between two of them
    /// is straight-sided and every pixel it reaches is not whole. The slab two cross in is
    /// one sub-unit deep and taken as it is half way down, so a gap that closes within it
    /// is not seen. Rows asked for from the top down cost the edges that reach each, and
    /// those again for each line two of them cross at, however many the shape has.
    pub(crate) fn whole_row(&mut self, row: u32, first_pixel: u32, width: usize) -> Range<usize> {
        let count = width.min(self.alphas.len());
        let (Some(alphas), Ok(columns)) = (self.alphas.get_mut(..count), i64::try_from(count))
        else {
            return 0..0;
        };
        let (top, left) = (i64::from(row) * UNIT, i64::from(first_pixel) * UNIT);
        let bottom = top + UNIT;
        let within = |x: i64| usize::try_from((x - left).div_euclid(UNIT).clamp(0, columns));
        let (holding, past) = (
            |x: i64| within(x).unwrap_or(0),
            |x: i64| within(x + UNIT - 1).unwrap_or(0),
        );
        alphas.fill(u8::MAX);
        let mut whole = 0..count;
        let (walk, mut at) = (&mut self.walk, top);
        while at < bottom {
            if !walk.reach(at) {
                return 0..0;
            }
            let mut end = walk.next_vertex(bottom);
            while let Some(line) = walk.cross(end).filter(|_| end - at > 1) {
                end = line.max(at + 1);
            }
            let (Some(first), Some(last)) = (walk.live.first(), walk.live.last()) else {
                return 0..0;
            };
            let begins = past(first.enters.max(first.leaves));
            let ends = holding(last.enters.min(last.leaves));
            whole = whole.start.max(begins)..whole.end.min(ends);
            if whole.is_empty() {
                return 0..0;
            }
            walk.gaps(self.rule, |near, far| {
                let gap = holding(near.enters.min(near.leaves))..past(far.enters.max(far.leaves));
                if let Some(gap) = alphas.get_mut(gap) {
                    gap.fill(0);
                }
            });
            at = end;
        }
        whole
    }

    /// Size the row buffers for rows `pixels` wide, answering whether they fit.
    ///
    /// The accumulators are all nought between rows — each row clears what it
    /// worked — so sizing them clears nothing, and a fill costs its rows
    /// rather than its width once more.
    ///
    /// A fill whose row the allocator refuses paints nothing rather than
    /// aborting: an undrawn shape beats a dead process.
    pub(crate) fn prepare(&mut self, pixels: usize) -> bool {
        fit(self.cover, pixels) && fit(self.area, pixels) && fit(self.alphas, pixels)
    }

    /// Look no further than the pixels of `within`.
    pub(crate) fn narrow(&mut self, within: Region) {
        let (left, top) = (i64::from(within.x) * UNIT, i64::from(within.y) * UNIT);
        let extent = &mut self.extent;
        extent.min_x = extent.min_x.max(left);
        extent.max_x = (extent.max_x).min(left + i64::from(within.width) * UNIT - 1);
        extent.min_y = extent.min_y.max(top);
        extent.max_y = (extent.max_y).min(top + i64::from(within.height) * UNIT - 1);
    }

    /// The alphas the last [`Self::coverage_row`] or [`Self::whole_row`] wrote.
    pub(crate) fn alphas(&self) -> &[u8] {
        self.alphas
    }

    /// The alphas the last [`Self::coverage_row`] wrote over `reached`, and as
    /// many weights beside them to write, or `None` when the allocator refuses
    /// the weights a row.
    pub(crate) fn weighed(&mut self, reached: Range<usize>) -> Option<(&[u8], &mut [u8])> {
        let covered = self.alphas.get(reached)?;
        if self.weights.len() < covered.len() && !fit(self.weights, covered.len()) {
            return None;
        }
        Some((covered, self.weights.get_mut(..covered.len())?))
    }

    /// The pixel box `(x0, x1, y0, y1)` — half open on both axes — that can
    /// hold any covered area, intersected with the surface's own
    /// `(x, y, width, height)` rectangle of the drawing. `None` when the shape
    /// misses that rectangle entirely.
    ///
    /// No part of a pixel outside the vertices' own extent can be inside the
    /// shape, so restricting the scan to this box paints exactly what scanning
    /// the whole canvas would: a cursor or an icon glyph costs its own area
    /// rather than the surface's.
    pub(crate) fn bounds(&self, rect: (u32, u32, u32, u32)) -> Option<(u32, u32, u32, u32)> {
        let (x, y, width, height) = rect;
        let (lo_x, lo_y) = (i64::from(x), i64::from(y));
        // A pixel `p` owns sub-units `[p * UNIT, (p + 1) * UNIT)`, so the
        // mathematical floor — correct for a vertex left of the origin too —
        // names the pixel each extreme sits in.
        let x0 = self.extent.min_x.div_euclid(UNIT).max(lo_x);
        let x1 = (self.extent.max_x.div_euclid(UNIT) + 1).min(lo_x + i64::from(width));
        let y0 = self.extent.min_y.div_euclid(UNIT).max(lo_y);
        let y1 = (self.extent.max_y.div_euclid(UNIT) + 1).min(lo_y + i64::from(height));
        if x0 >= x1 || y0 >= y1 {
            return None;
        }
        Some((
            u32::try_from(x0).ok()?,
            u32::try_from(x1).ok()?,
            u32::try_from(y0).ok()?,
            u32::try_from(y1).ok()?,
        ))
    }

    /// Write the alpha of row `row`'s pixels into [`Self::alphas`], whose
    /// first entry is pixel `first_pixel`, for the `width` pixels from it —
    /// at most the width [`Self::prepare`] sized the row for — and answer the
    /// entries that may hold any coverage: every pixel outside them is
    /// uncovered, and its entry is not written.
    ///
    /// Whatever of the shape lies left of the window is carried in as its
    /// winding alone and whatever lies right of it is passed over, so a fill
    /// clipped to a few columns works those columns, whatever its width.
    ///
    /// Only the cells an edge crosses are worked. A pixel's coverage depends
    /// on the winding of every cell to its left and on nothing to its right,
    /// so left of the first crossed cell it is the winding carried in from
    /// left of the window, and right of the last it is the row's whole
    /// winding: each one value. A thin diagonal therefore costs the cells it
    /// crosses, not the width of its bounding box. The accumulators of the
    /// cells worked are cleared again after, so they are all nought between
    /// rows.
    pub(crate) fn coverage_row(
        &mut self,
        row: u32,
        first_pixel: u32,
        width: usize,
    ) -> Range<usize> {
        let Self {
            edges,
            cover,
            area,
            alphas,
            rule,
            ..
        } = self;
        let count = width.min(alphas.len()).min(cover.len()).min(area.len());
        let (Ok(span), Some(alphas), Some(cover), Some(area)) = (
            i64::try_from(count),
            alphas.get_mut(..count),
            cover.get_mut(..count),
            area.get_mut(..count),
        ) else {
            return 0..0;
        };

        let origin = i64::from(first_pixel) * UNIT;
        let mut cells = Cells {
            cover,
            area,
            carry: 0,
            right: span * UNIT,
            touched: None,
        };
        for piece in row_pieces(edges, row) {
            cells.segment(
                (piece.from.0 - origin, piece.from.1),
                (piece.to.0 - origin, piece.to.1),
                i64::from(piece.winding),
            );
        }

        let mut running = cells.carry * 2 * UNIT;
        let lead = rule_alpha(*rule, running);
        let Some((first, last)) = cells.touched else {
            if lead == 0 {
                return 0..0;
            }
            alphas.fill(lead);
            return 0..count;
        };
        let worked = first..last + 1;
        if lead != 0 {
            if let Some(before) = alphas.get_mut(..first) {
                before.fill(lead);
            }
        }
        if let (Some(alphas), Some(cover), Some(area)) = (
            alphas.get_mut(worked.clone()),
            cells.cover.get_mut(worked.clone()),
            cells.area.get_mut(worked.clone()),
        ) {
            for ((alpha, cover), area) in alphas.iter_mut().zip(cover).zip(area) {
                running += *cover * 2 * UNIT;
                *alpha = rule_alpha(*rule, running - *area);
                *cover = 0;
                *area = 0;
            }
        }
        let trail = rule_alpha(*rule, running);
        if trail != 0 {
            if let Some(after) = alphas.get_mut(worked.end..) {
                after.fill(trail);
            }
        }
        let start = if lead == 0 { worked.start } else { 0 };
        let end = if trail == 0 { worked.end } else { count };
        start..end
    }
}

/// Make `buffer` exactly `len` entries long, answering whether it fits: the
/// entries it keeps are left as they are, and any it gains are nought.
fn fit<T: Copy + Default>(buffer: &mut Vec<T>, len: usize) -> bool {
    if buffer.len() >= len {
        buffer.truncate(len);
        return true;
    }
    if buffer.try_reserve(len - buffer.len()).is_err() {
        return false;
    }
    buffer.resize(len, T::default());
    true
}

/// The first pixel, along either axis, whose centre lies at or past sub-unit
/// `at`: what decides which pixels a centre-sampled run between two crossings
/// owns, so a centre exactly on an edge belongs to the run beyond it.
pub(crate) const fn first_centre_from(at: i64) -> i64 {
    (at + UNIT / 2 - 1).div_euclid(UNIT)
}

/// The left edge of `cell`, in window-relative sub-units.
fn cell_base(cell: usize) -> i64 {
    i64::try_from(cell).unwrap_or(i64::MAX / UNIT) * UNIT
}

/// `coord * numerator / denominator`, rounded to the nearest sub-unit and
/// clamped into the coordinate range.
///
/// Rounded rather than truncated because truncation pulls every vertex toward
/// the origin, which shifts a shape by up to a sub-unit and — being
/// directional — makes a symmetric shape rasterise asymmetrically.
fn scale_axis(coord: i32, numerator: i64, denominator: i64) -> i64 {
    let coord = i64::from(coord);
    let Some(product) = coord.checked_mul(numerator) else {
        return if coord < 0 { -COORD_LIMIT } else { COORD_LIMIT };
    };
    rounded_div(product, denominator).clamp(-COORD_LIMIT, COORD_LIMIT)
}

/// A scaled coordinate moved to where the surface's rectangle of the drawing
/// begins, kept inside the range the converter's arithmetic stays exact over.
///
/// The clamp is re-applied after the move because the placement is unbounded
/// where the scaled coordinate was not: a rectangle stated further out than
/// [`COORD_LIMIT`] reaches has no representable geometry, so it draws nothing
/// rather than overflowing.
fn placed(sample: i64, origin: u32) -> i64 {
    sample
        .saturating_add(i64::from(origin).saturating_mul(UNIT))
        .clamp(-COORD_LIMIT, COORD_LIMIT)
}

/// `numerator / denominator`, rounded half away from zero. A zero denominator
/// has no quotient and answers zero rather than trapping.
fn rounded_div(numerator: i64, denominator: i64) -> i64 {
    let (numerator, denominator) = if denominator < 0 {
        (numerator.saturating_neg(), denominator.saturating_neg())
    } else {
        (numerator, denominator)
    };
    if denominator == 0 {
        return 0;
    }
    let half = denominator / 2;
    let biased = if numerator < 0 {
        numerator.saturating_sub(half)
    } else {
        numerator.saturating_add(half)
    };
    biased / denominator
}

/// The edge from `from` to `to`, oriented downward, or `None` when it is
/// horizontal and encloses no area.
pub(crate) fn edge_between(from: (i64, i64), to: (i64, i64)) -> Option<Edge> {
    let (top, bottom, x_top, x_bottom, direction) = match from.1.cmp(&to.1) {
        Ordering::Less => (from.1, to.1, from.0, to.0, 1),
        Ordering::Greater => (to.1, from.1, to.0, from.0, -1),
        Ordering::Equal => return None,
    };
    Some(Edge {
        top,
        bottom,
        x_top,
        x_bottom,
        direction,
        contour: 0,
    })
}

#[cfg(test)]
#[path = "scan_tests.rs"]
mod tests;
