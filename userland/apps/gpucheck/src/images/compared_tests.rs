use tairix_gpu::{Aspects, Format};

use super::{module, references};

/// Each depth is compared just past either end of what its format lets it
/// read as — a 16-bit code's half steps, a step either side of the 24 bits a
/// depth of the device's choosing keeps, a float's own bits — so a 16-bit
/// depth read over 2^16 rather than all ones falls below the first.
#[test]
fn a_depth_is_compared_just_past_either_end_of_its_reads() {
    let code = f32::from_bits(0x3f66_dee7);
    for (format, depth) in [
        (Format::Depth16Unorm, code),
        (Format::Depth16Unorm, 0.0),
        (Format::Depth16Unorm, 1.0),
        (Format::Depth32Float, 0.3),
        (Format::Depth24PlusStencil8, 0.7),
        (Format::Depth24PlusStencil8, 1.0),
    ] {
        let [below, above] = references(format, depth);
        let (low, high) = format
            .read_bounds(Aspects::DEPTH, 0, depth)
            .unwrap_or((depth, depth));
        assert_eq!(
            (below.next_up(), above.next_down()),
            (low, high),
            "{format:?} {depth}"
        );
    }
    let [below, _] = references(Format::Depth16Unorm, code);
    assert!(59_102.0 / 65_536.0 < below);
}

#[test]
fn the_comparisons_are_an_admitted_module() {
    assert!(module().is_ok());
}
