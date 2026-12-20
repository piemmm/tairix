//! What a filtered sample is allowed of the software device's.

use super::FILTERED;
use tairix_gpu::MIN_FILTER_PRECISION_BITS;

#[test]
fn a_sample_is_allowed_a_step_of_each_weight_across_the_texels_it_weighs() {
    for each in FILTERED {
        for channel in 0..4 {
            let range = each.range(channel);
            assert!(
                range > 0.5,
                "{:?} channel {channel} spans {range}",
                each.format
            );
            let step = 1.0 / 256.0;
            assert_eq!(
                each.allowed(channel, [8, 8]).to_bits(),
                (range * (2.0 * step + step) + each.step).to_bits(),
            );
            assert!(each.allowed(channel, [4, 4]) > each.allowed(channel, [8, 8]));
            let coarsest = [MIN_FILTER_PRECISION_BITS; 2];
            assert!(
                each.allowed(channel, coarsest) < range / 2.0,
                "a wrong texel is past what even the coarsest filter is allowed"
            );
        }
    }
}
