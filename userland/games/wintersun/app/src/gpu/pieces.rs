//! The figures and the shadows they stand on, as a device draws them: every one a flat
//! piece of one colour, its corners at their pixels and depths, in the order they are
//! painted in, so one draw paints them all.

use alloc::vec::Vec;

use tairix_gpu::kit::Staged;
use tairix_gpu::Error;
use tairix_inline::ArrayVec;
use tairix_raster::mesh::DepthPlane;
use tairix_raster::shape::{self, Scratch};
use tairix_raster::surface::SUBPIXEL;
use tairix_raster::Color;
use tairix_util::mathf;
use tairix_wintersun_figure::paint::Veil;
use tairix_wintersun_figure::rig::Strip;

use crate::figures::Stage;

/// The words of a piece's corner: its pixel across and down, its depth and its colour.
const CORNER_WORDS: u32 = 4;

/// The bytes one takes.
pub(super) const CORNER_BYTES: u32 = 4 * CORNER_WORDS;

/// What draws a frame's figures: the bytes their corners and their indices start at
/// among those it staged, and how many indices there are.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Figures {
    pub(super) corners_at: u64,
    pub(super) indices_at: u64,
    pub(super) indices: u32,
}

/// What laying a frame's figures out keeps for the next.
#[derive(Debug, Default)]
pub(super) struct Pieces {
    shape: Scratch,
    corners: u32,
    indices: Vec<u32>,
}

impl Pieces {
    /// Stage in `frame` every piece of `stage`'s figures, the farthest figure's first.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfMemory`] where they do not fit.
    pub(super) fn stage(&mut self, frame: &mut Staged, stage: &Stage) -> Result<Figures, Error> {
        self.corners = 0;
        self.indices.clear();
        let corners_at = frame.len();
        for (drawn, placement, veil) in stage.standing() {
            for ring in &drawn.shadow {
                let color = veil.over(ring.color);
                let outline = shape::outline(ring, &mut self.shape);
                let first = self.corners;
                for &at in outline {
                    corner(frame, at, (&drawn.depth, color))?;
                }
                let count = u32::try_from(outline.len()).map_err(|_| Error::TooMany)?;
                self.corners += count;
                // Its outline bulges everywhere, so a fan about any corner fills it.
                for past in 1..count.saturating_sub(1) {
                    self.push([first, first + past, first + past + 1])?;
                }
            }
            for strip in placement.strips() {
                self.strip(frame, &strip, veil)?;
            }
        }
        let indices_at = frame.len();
        frame.words(self.indices.iter().copied())?;
        Ok(Figures {
            corners_at,
            indices_at,
            indices: u32::try_from(self.indices.len()).map_err(|_| Error::TooMany)?,
        })
    }

    /// Stage `strip`, seen through `veil`.
    fn strip(&mut self, frame: &mut Staged, strip: &Strip<'_>, veil: Veil) -> Result<(), Error> {
        let drawn = (&strip.plane, veil.over(strip.color));
        let first = self.corners;
        for at in points(strip) {
            corner(frame, at, drawn)?;
            self.corners += 1;
        }
        for triangle in triangles(strip) {
            self.push(triangle.map(|at| first + at))?;
        }
        Ok(())
    }

    fn push(&mut self, triangle: [u32; 3]) -> Result<(), Error> {
        self.indices
            .try_reserve(3)
            .map_err(|_| Error::OutOfMemory)?;
        self.indices.extend(triangle);
        Ok(())
    }
}

/// The points `strip` is drawn by: each ring's two in turn, then the corners it has at its
/// ends.
fn points<'s>(strip: &Strip<'s>) -> impl Iterator<Item = (i32, i32)> + 's {
    let rings = strip.near.iter().zip(strip.far);
    let sides = rings.flat_map(|(near, far)| [*near, *far]);
    sides.chain(strip.corners.into_iter().flatten())
}

/// The triangles `strip` is drawn as, each by its corners' places among its [`points`].
fn triangles(strip: &Strip<'_>) -> impl Iterator<Item = [u32; 3]> {
    let rings = u32::try_from(strip.near.len()).unwrap_or(0);
    let above = strip.corners[0].map(|_| 2 * rings);
    let below = strip.corners[1].map(|_| 2 * rings + u32::from(above.is_some()));
    (1..rings).flat_map(move |ring| {
        let [near, far] = [2 * ring, 2 * ring + 1];
        let above = above.filter(|_| ring == 1);
        let below = below.filter(|_| ring + 1 == rings);
        // Round the quad between two rings, from a corner where it has one: that may turn
        // in, and a fan from there still covers no more than it goes round.
        let mut round = ArrayVec::<u32, 6>::new();
        let along = [Some(far), Some(far - 2), above, Some(near - 2), Some(near)];
        for at in below.into_iter().chain(along.into_iter().flatten()) {
            let _ = round.try_push(at);
        }
        let apex = match (above, below) {
            (Some(_), None) => 2,
            _ => 0,
        };
        let corners = round.len();
        let at = move |step: usize| round[(apex + step) % corners];
        (2..corners).map(move |step| [at(0), at(step - 1), at(step)])
    })
}

/// Stage the corner of a piece at `(x, y)` of the converter's sub-pixels, as deep as
/// `plane` lies there and of `color`.
fn corner(
    frame: &mut Staged,
    (x, y): (i32, i32),
    (plane, color): (&DepthPlane, Color),
) -> Result<(), Error> {
    let [x, y] = [x, y].map(|at| f64::from(at) / f64::from(SUBPIXEL));
    // A depth's steps span the reals from nought to one, as the ground's are drawn.
    let depth = mathf::clamp(plane.over(x, y) / f64::from(u32::MAX), 0.0, 1.0);
    let Color { r, g, b, a } = color;
    frame.words([
        mathf::single(x).to_bits(),
        mathf::single(y).to_bits(),
        mathf::single(depth).to_bits(),
        u32::from_le_bytes([r, g, b, a]),
    ])
}

#[cfg(test)]
#[path = "pieces_tests.rs"]
mod tests;
