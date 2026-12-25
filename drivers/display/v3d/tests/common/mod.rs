//! What more than one of the driver's harnesses draws.

use tairix_drv_display_v3d::cl::BLEND_FACTORS;
use tairix_fuzzseed::Prng;
use tairix_gpu::{Blend, BlendOp};

/// Any blend of one source.
pub fn blend(rng: &mut Prng) -> Blend {
    Blend {
        source_color: *rng.pick(&BLEND_FACTORS),
        destination_color: *rng.pick(&BLEND_FACTORS),
        color: *rng.pick(&BlendOp::ALL),
        source_alpha: *rng.pick(&BLEND_FACTORS),
        destination_alpha: *rng.pick(&BLEND_FACTORS),
        alpha: *rng.pick(&BlendOp::ALL),
    }
}
