//! The far coast: a cliffed headland across the water to the right, and behind it a range
//! of hills blue with distance.

use core::f64::consts::PI;

use tairix_noise::{fbm2, noise2, ridged2, smoothstep};
use tairix_util::mathf::{cos, fmax, hypot, real, sin};
use tairix_util::space::Vec3;

use crate::solid::{Mesh, Paint};
use crate::Refused;

/// A stretch of coast as it is seen: from one way round to the other, in degrees to the
/// right of where the wallpaper looks, how far its nearest shore is and its last ground, in
/// metres, and how high it stands.
struct Coast {
    round: (f64, f64),
    far: (f64, f64),
    high: f64,
    cliffs: f64,
    seed: u32,
    /// How many places it is worked out at round and away.
    places: (usize, usize),
}

const COASTS: [Coast; 2] = [
    Coast {
        round: (26.5, 71.0),
        far: (6_300.0, 11_500.0),
        high: 190.0,
        cliffs: 128.0,
        seed: 401,
        places: (200, 16),
    },
    Coast {
        round: (14.6, 86.0),
        far: (15_500.0, 34_000.0),
        high: 1_650.0,
        cliffs: 210.0,
        seed: 431,
        places: (280, 14),
    },
];

impl Coast {
    /// How high it stands `round` degrees round and `away` of its depth in, from nought to
    /// one each way.
    fn height(&self, round: f64, away: f64) -> f64 {
        let at = |scale: f64| (round * scale, away * scale);
        let seed = self.seed;
        // It comes to a point on the left and runs on out of sight on the right.
        let along = (round - self.round.0) / (self.round.1 - self.round.0);
        let point = smoothstep(0.0, 0.34, along) * (1.0 - smoothstep(0.86, 1.0, along));
        let (x, z) = at(0.62);
        let bays =
            0.16 * noise2(round * 0.55, 3.1, seed) + 0.07 * noise2(round * 1.7, 5.3, seed + 1);
        let inland = away - 0.09 - bays * (1.0 - 0.5 * point);
        if inland <= 0.0 || along <= 0.0 {
            return -30.0;
        }
        let (rx, rz) = at(0.21);
        let hills = 0.52 * (0.5 + 0.5 * noise2(rx, 4.0 * rz, seed + 3))
            + 0.48 * ridged2(rx * 1.3 + 7.0, 2.6 * rz, seed + 5, 4);
        let folds = 0.10 * fbm2(x * 1.9, z * 9.0, seed + 9, (4, 0.5, 2.1));
        let shoulder = smoothstep(0.0, 0.62, inland) * (1.0 - smoothstep(0.86, 1.0, away));
        let face = self.cliffs
            * (0.35 + 0.65 * point)
            * (0.75 + 0.5 * noise2(round * 0.9, 1.7, seed + 11));
        let face = face * smoothstep(0.0, 0.045, inland);
        let gullies = 0.35
            * face
            * ridged2(round * 2.6, 9.0 * away, seed + 13, 3)
            * (1.0 - smoothstep(0.03, 0.14, inland));
        fmax(
            face - gullies + self.high * point * shoulder * fmax(hills + folds, 0.05),
            0.0,
        )
    }

    fn lay(&self, mesh: &mut Mesh) -> Result<(), Refused> {
        let (rounds, aways) = self.places;
        let place = |round: usize, away: usize| {
            let along = real(round) / real(rounds - 1);
            // More of them at the shore, where the cliffs are.
            let in_share = real(away) / real(aways - 1);
            let in_share = 0.35 * in_share + 0.65 * in_share * in_share * in_share;
            let degrees = self.round.0 + (self.round.1 - self.round.0) * along;
            let far = self.far.0 + (self.far.1 - self.far.0) * in_share;
            let angle = degrees * PI / 180.0;
            let high = self.height(degrees, in_share);
            // The Earth falls away under it.
            let sunk = far * far / (2.0 * 7_430_000.0);
            Vec3::new(far * sin(angle), high - sunk, -far * cos(angle))
        };
        let first = mesh.next()?;
        for round in 0..rounds {
            for away in 0..aways {
                let at = place(round, away);
                let across =
                    place((round + 1).min(rounds - 1), away) - place(round.saturating_sub(1), away);
                let back =
                    place(round, (away + 1).min(aways - 1)) - place(round, away.saturating_sub(1));
                let facing = across.cross(back).normalized();
                let facing = if facing.y < 0.0 { -facing } else { facing };
                let steep = 1.0 - smoothstep(0.62, 0.86, facing.y);
                let patchy = noise2(at.x / 260.0, at.z / 260.0, self.seed + 21);
                let turf = Vec3::new(0.115, 0.150, 0.040)
                    .lerp(Vec3::new(0.150, 0.120, 0.060), 0.5 + 0.5 * patchy);
                let rock = Vec3::new(0.36, 0.265, 0.20)
                    .lerp(Vec3::new(0.25, 0.225, 0.205), 0.5 - 0.5 * patchy);
                let paint = Paint::plain(turf.lerp(rock, steep));
                mesh.corner(at, facing, &paint)?;
            }
        }
        let small = |of: usize| u32::try_from(of).map_err(|_| Refused::Shape);
        for round in 0..small(rounds)? - 1 {
            for away in 0..small(aways)? - 1 {
                let wide = small(aways)?;
                let at = first + round * wide + away;
                mesh.triangle([at, at + 1, at + wide])?;
                mesh.triangle([at + 1, at + wide + 1, at + wide])?;
            }
        }
        Ok(())
    }
}

/// The far coast.
///
/// # Errors
///
/// [`Refused::Memory`] where there is no room for it.
pub(crate) fn coast() -> Result<Mesh, Refused> {
    let mut mesh = Mesh::default();
    for coast in &COASTS {
        coast.lay(&mut mesh)?;
    }
    Ok(mesh)
}

/// Whether a view that looks `ahead`, its right edge `across` it, has any of it in sight.
pub(crate) fn seen(ahead: Vec3, across: Vec3) -> bool {
    let middle = 50.0 * PI / 180.0;
    let toward = Vec3::new(sin(middle), 0.0, -cos(middle));
    let level = fmax(hypot(ahead.x, ahead.z), 1e-6);
    let facing = (ahead.x * toward.x + ahead.z * toward.z) / level;
    // Half of it is as wide as thirty-six degrees.
    let half = 36.0 * PI / 180.0 + tairix_util::mathf::atan(across.length() / level) + 0.1;
    half >= PI || facing > cos(half)
}

#[cfg(test)]
#[path = "far_tests.rs"]
mod tests;
