//! Each level's picture held to what its two passes are defined to leave, and
//! a pass not keeping what a level held told by it.

use super::*;
use crate::render::rules::{every_pixel, found, hold, kept, masked, texel};
use crate::render::small::{PLACE, PLACES};
use crate::tests::expected;

/// What level `level` of `layer` of an image of `format` holds, its second pass
/// keeping what the first left where `keeping`.
fn left(format: Format, at: (u32, u32), keeping: bool) -> Vec<u8> {
    every_pixel(side(at.1))
        .flat_map(|pixel| {
            let ground = kept(format, GROUND);
            let first = drawn(at, 0, pixel).map_or(ground, |colour| kept(format, colour));
            let first = if keeping { first } else { ground };
            let second = drawn(at, 1, pixel);
            let left = second.map_or(first, |colour| masked(REDRAWN, kept(format, colour), first));
            texel(format, left)
        })
        .collect()
}

/// The far corner of target `reach`, its places coloured as `shifted` further
/// ones are.
fn cornered_by(reach: usize, shifted: u32) -> Vec<u8> {
    every_pixel(SIDE)
        .flat_map(|(x, y)| {
            let at = u32::from(y / PLACE) * u32::from(PLACES) + u32::from(x / PLACE);
            let colour = cornered(reach, (at + shifted) % LAYER);
            texel(COLOUR, kept(COLOUR, colour))
        })
        .collect()
}

#[test]
fn a_far_corner_holds_the_places_drawn_there() {
    let pictures = expected().render.expect("drawn").pictures;
    for (reach, (name, _)) in REACHES.into_iter().enumerate() {
        let rules = cornered_by(reach, 0);
        assert_ne!(cornered_by(reach, 1), rules, "{name}, a place across");
        assert_ne!(cornered_by(1 - reach, 0), rules, "{name}, the other's");
        hold(found(&pictures, Subject::Named(name)), rules);
    }
}

#[test]
fn each_level_holds_what_its_passes_leave() {
    let pictures = expected().render.expect("drawn").pictures;
    let mut seen = 0;
    let mut told = 0;
    for picture in &pictures {
        let Subject::Level(format, layer, level) = picture.of else {
            continue;
        };
        let rules = left(format, (layer, level), true);
        told += usize::from(left(format, (layer, level), false) != rules);
        hold(picture, rules);
        seen += 1;
    }
    let every = FORMATS.len() * (LAYERS * LEVELS) as usize;
    assert_eq!(seen, every);
    // Of a texel or four, nothing may be drawn that a second pass would lose.
    assert!(told >= every - 4 * FORMATS.len(), "{told} of {every} told");
}
