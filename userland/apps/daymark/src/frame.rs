//! One frame of the scene: what is told of the moment, worked out from the journey.

use tairix_util::mathf::single;
use tairix_util::space::Vec3;

/// The nearest anything is drawn, in metres.
const NEAREST: f64 = 0.25;

/// Half as tall as the view is a metre away: forty degrees of it are seen from top to bottom.
pub const TALL: f64 = 0.363_970_234_266_202_4;

/// Where the eye is and what of the scene falls in its view.
#[derive(Copy, Clone, Debug)]
pub struct Camera {
    /// Where it is.
    pub eye: Vec3,
    /// The way the middle of the view looks.
    pub ahead: Vec3,
    /// How much farther its right edge looks across, and its bottom down.
    pub across: Vec3,
    /// Its bottom edge.
    pub down: Vec3,
    /// Ways into the view from each of its four sides.
    sides: [Vec3; 4],
}

impl Camera {
    /// An eye at `eye` looking `ahead`, level across, over a picture `aspect` times as wide
    /// as it is tall.
    #[must_use]
    pub fn new(eye: Vec3, ahead: Vec3, aspect: f64) -> Self {
        let right = ahead.cross(Vec3::new(0.0, 1.0, 0.0)).normalized();
        let down = ahead.cross(right);
        let wide = TALL * aspect;
        Self {
            eye,
            ahead,
            across: right * wide,
            down: down * TALL,
            sides: [
                ahead * wide - right,
                ahead * wide + right,
                ahead * TALL - down,
                ahead * TALL + down,
            ],
        }
    }

    /// The eye as far under the sea as this one is over it, looking up as far as it looks
    /// down: what it sees is what this one sees mirrored.
    #[must_use]
    pub fn mirrored(&self) -> Self {
        let under = |of: Vec3| Vec3::new(of.x, -of.y, of.z);
        Self {
            eye: under(self.eye),
            ahead: under(self.ahead),
            across: under(self.across),
            down: under(self.down),
            sides: self.sides.map(under),
        }
    }

    /// The columns that take a place to where it is seen, nearness its depth: one at the
    /// nearest and nought without end.
    #[must_use]
    pub fn clip(&self) -> [[f32; 4]; 4] {
        // A row for each of clip space's axes, from how far a place is along the view's.
        let wide = self.across.length();
        let rows = [
            self.across * (1.0 / (wide * wide)),
            self.down * (1.0 / (TALL * TALL)),
            Vec3::splat(0.0),
            self.ahead,
        ];
        let eye = rows.map(|row| -row.dot(self.eye));
        let column = |part: fn(Vec3) -> f64| rows.map(|row| single(part(row)));
        [
            column(|row| row.x),
            column(|row| row.y),
            column(|row| row.z),
            [
                single(eye[0]),
                single(eye[1]),
                single(NEAREST),
                single(eye[3]),
            ],
        ]
    }

    /// Whether any of the box from `low` to `high` may be seen.
    #[must_use]
    pub fn sees(&self, low: Vec3, high: Vec3) -> bool {
        self.sides.iter().all(|side| {
            // The corner farthest in.
            let pick = |side: f64, low: f64, high: f64| if side > 0.0 { high } else { low };
            let corner = Vec3::new(
                pick(side.x, low.x, high.x),
                pick(side.y, low.y, high.y),
                pick(side.z, low.z, high.z),
            );
            side.dot(corner - self.eye) > 0.0
        })
    }
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
