//! The Earth's air, as whatever works a sky out has it: the figures Hillaire
//! gives ("A Scalable and Production Ready Sky and Atmosphere Rendering
//! Technique", 2020) for red, green and blue light of 680, 550 and 440
//! nanometres, distances in kilometres.

use crate::mathf::fmax;
use crate::space::Vec3;

/// The Earth's radius.
pub const RADIUS: f64 = 6360.0;

/// What the air's molecules scatter at the sea's level, for each kilometre.
pub const RAYLEIGH: Vec3 = Vec3::new(5.802e-3, 13.558e-3, 33.1e-3);

/// The height over which they thin by `e`.
pub const RAYLEIGH_HEIGHT: f64 = 8.0;

/// What ozone takes where it is thickest, for each kilometre.
pub const OZONE: Vec3 = Vec3::new(0.650e-3, 1.881e-3, 0.085e-3);

/// How much of that it takes `height` up: all of it twenty-five kilometres
/// up, and less and less to none at fifteen above and below.
#[must_use]
pub fn ozone(height: f64) -> f64 {
    fmax(1.0 - (height - 25.0).abs() / 15.0, 0.0)
}

#[cfg(test)]
mod tests {
    use super::ozone;

    #[test]
    fn ozone_lies_about_its_own_height() {
        for (height, share) in [
            (0.0, 0.0),
            (10.0, 0.0),
            (17.5, 0.5),
            (25.0, 1.0),
            (32.5, 0.5),
            (41.0, 0.0),
        ] {
            assert!((ozone(height) - share).abs() < 1e-12, "{height}");
        }
    }
}
