//! What the light that casts shadows sees: a square of the scene about what is looked at, and
//! a finer one close about the eye, where a shadow's edge is seen from a few steps away.

use tairix_util::mathf::{self, clamp, exp2, log2, single};
use tairix_util::space::Vec3;

/// The texels a side of each square.
pub(crate) const SIDE: u16 = 1024;

/// How far the finer one reaches either way, and how far ahead of the eye its middle is, in
/// shares of that.
const NEAR: f64 = 17.0;
const AHEAD: f64 = 0.55;

/// How far the other may reach.
const FAR: (f64, f64) = (34.0, 178.0);

/// How far behind itself, in its own reaches, a shadow is looked for, and how far before it
/// what throws one.
const LONG: f64 = 3.0;

/// A square across the light's way, and how the light sees what is about it.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Cast {
    middle: Vec3,
    /// One over how far it reaches either way.
    over: f64,
    toward: Vec3,
    across: Vec3,
    up: Vec3,
}

impl Cast {
    /// The square about `middle`, reaching `reach` either way, of a light `toward` which it
    /// comes.
    ///
    /// It lies on whole texels from a place that stays while what it is about moves a way,
    /// so the edges it draws lie still as it follows.
    fn about(middle: Vec3, reach: f64, toward: Vec3) -> Self {
        let across = Vec3::new(toward.z, 0.0, -toward.x).normalized();
        let up = toward.cross(across);
        let apart = 0.5 * reach;
        let near = |part: f64| apart * mathf::floor(part / apart + 0.5);
        let stays = Vec3::new(near(middle.x), near(middle.y), near(middle.z));
        let texel = 2.0 * reach / f64::from(SIDE);
        let whole = |way: Vec3| {
            let off = (middle - stays).dot(way) / texel;
            way * (texel * mathf::floor(off + 0.5))
        };
        Self {
            middle: stays + whole(across) + whole(up) + toward * (middle - stays).dot(toward),
            over: 1.0 / reach,
            toward,
            across,
            up,
        }
    }

    /// The one close about an `eye` looking `ahead`.
    pub(crate) fn near(eye: Vec3, ahead: Vec3, toward: Vec3) -> Self {
        Self::about(eye + ahead * (AHEAD * NEAR), NEAR, toward)
    }

    /// The one about a place `off` away that is looked at. It reaches one of a few steps, so
    /// its texels stay as large while that changes a little.
    pub(crate) fn far((place, off): (Vec3, f64), toward: Vec3) -> Self {
        let reach = clamp(0.62 * off, FAR.0, FAR.1);
        let steps = 2.0 * log2(reach / FAR.0);
        let stepped = FAR.0 * exp2(0.5 * mathf::ceil(steps - 1e-9));
        Self::about(place, mathf::fmin(stepped, FAR.1), toward)
    }

    /// `off`, from its middle, as the light sees it: across, up and toward it, in its
    /// reaches.
    fn seen(&self, off: Vec3) -> [f64; 3] {
        [self.across, self.up, self.toward].map(|way| off.dot(way) * self.over)
    }

    /// Whether anything of what is within `half` of `at` lies over the square, from `from` to
    /// `to` of its reaches toward the light.
    fn over(&self, (at, half): (Vec3, f64), (from, to): (f64, f64)) -> bool {
        let [across, up, along] = self.seen(at - self.middle);
        let half = half * self.over;
        across.abs() < 1.0 + half
            && up.abs() < 1.0 + half
            && (from - half..to + half).contains(&along)
    }

    /// Whether what it sees may throw a shadow on anything within `half` of `at`.
    pub(crate) fn reaches(&self, at: Vec3, half: f64) -> bool {
        self.over((at, half), (-LONG, 1.0))
    }

    /// Whether anything within `half` of `at` throws a shadow it sees.
    pub(crate) fn sees(&self, at: Vec3, half: f64) -> bool {
        self.over((at, half), (-1.0, LONG))
    }

    /// Where it is and how far it reaches, as a program is told them.
    pub(crate) fn told(&self) -> [f32; 4] {
        let Vec3 { x, y, z } = self.middle;
        [x, y, z, self.over].map(single)
    }

    /// What takes a place as this one sees it to where `other`, of the same light, does: how
    /// many times farther it is from the middle, and how much farther each way.
    pub(crate) fn onto(&self, other: &Self) -> [f32; 4] {
        let [x, y, z] = other.seen(self.middle - other.middle);
        [other.over / self.over, x, y, z].map(single)
    }
}

/// What a program is told of the finer square where nothing it sees throws a shadow: every
/// place lies outside it.
pub(crate) const NOWHERE: [f32; 4] = [0.0, 9.0, 9.0, 0.0];

#[cfg(test)]
#[path = "cast_tests.rs"]
mod tests;
