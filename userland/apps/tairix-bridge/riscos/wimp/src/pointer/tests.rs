use super::*;

use tairix_image::{decode_sprite, sprite_area, DecodeLimits};

#[test]
fn the_arrow_s_area_holds_the_arrow_alone_at_the_standard_resolution() {
    let area = arrow_area().expect("room for it");
    let word = |at: u32| {
        let at = at as usize;
        u32::from_le_bytes([area[at], area[at + 1], area[at + 2], area[at + 3]])
    };
    assert_eq!(
        word(sprite_area::SIZE) as usize,
        area.len(),
        "its size word"
    );
    assert_eq!(word(sprite_area::COUNT), 1, "one sprite");
    assert_eq!(
        word(sprite_area::FIRST),
        sprite_area::LEN,
        "first after the block"
    );
    assert_eq!(
        word(sprite_area::FREE) as usize,
        area.len(),
        "no room past it"
    );
    let limits = DecodeLimits::new(64, 64, 1 << 12, 0);
    let arrow = decode_sprite(&area[sprite_area::LEN as usize..], &limits).expect("readable");
    assert_eq!(
        (STANDARD_SPRITE_EIG, STANDARD_SPRITE_EIG),
        arrow.eig,
        "the standard resolution, which the screen's scales it from"
    );
    assert_eq!(
        (arrow.image.width(), arrow.image.height()),
        (11, 17),
        "the art's size"
    );
    for (row, art) in ARROW_ART.iter().enumerate() {
        for (column, &stands) in art.iter().enumerate() {
            let at = (row * art.len() + column) * 4;
            let rgba = &arrow.image.pixels()[at..at + 4];
            let colour = COLOURS[usize::from(colour(stands))];
            assert_eq!(rgba, colour, "row {row}, column {column}");
        }
    }
}

#[test]
fn the_arrow_s_tip_is_its_top_left_pixel_and_its_outline_closes_it() {
    assert_eq!(colour(ARROW_ART[0][0]), 2, "the tip, the active point");
    for (row, art) in ARROW_ART.iter().enumerate() {
        let drawn: alloc::vec::Vec<usize> = art
            .iter()
            .enumerate()
            .filter(|&(_, &b)| b != b'.')
            .map(|(column, _)| column)
            .collect();
        let (Some(&first), Some(&last)) = (drawn.first(), drawn.last()) else {
            panic!("row {row} draws nothing");
        };
        assert_eq!(art[first], b'2', "row {row} starts on its outline");
        assert_eq!(art[last], b'2', "row {row} ends on its outline");
    }
}
