use super::*;

#[test]
fn a_tile_holds_the_same_bytes_at_every_pixel_size() {
    assert_eq!(tile_size(Bpp::Bits32), (64, 64));
    assert_eq!(tile_size(Bpp::Bits64), (64, 32));
    assert_eq!(tile_size(Bpp::Bits128), (32, 32));
}

#[test]
fn a_frame_past_the_engine_s_or_of_no_pixels_has_no_tiling() {
    assert!(Tiling::new(0, 1, Bpp::Bits32).is_none());
    assert!(Tiling::new(1, 0, Bpp::Bits32).is_none());
    assert!(Tiling::new(MAX_FRAME + 1, 1, Bpp::Bits32).is_none());
    assert!(Tiling::new(1, MAX_FRAME + 1, Bpp::Bits32).is_none());
}

/// Every frame size's supertiles number at most the executor's, fewer along
/// either side, and cover every tile once.
#[test]
fn supertiles_cover_every_tile_once_within_the_executor_s_count() {
    for width in [1, 63, 64, 65, 1000, 2048, 4095, 4096] {
        for height in [1, 64, 300, 4096] {
            for bpp in [Bpp::Bits32, Bpp::Bits64, Bpp::Bits128] {
                let tiling = Tiling::new(width, height, bpp).expect("a tiling");
                let (tile_width, tile_height) = tile_size(bpp);
                assert_eq!(tiling.tiles_x, width.div_ceil(tile_width));
                assert_eq!(tiling.tiles_y, height.div_ceil(tile_height));
                assert!(
                    tiling.supertiles_x < MAX_SUPERTILES && tiling.supertiles_y < MAX_SUPERTILES
                );
                assert!(tiling.supertiles_x * tiling.supertiles_y <= MAX_SUPERTILES);
                let mut covered = alloc::vec![0u8; tiling.tiles() as usize];
                for (column, row) in tiling.supertiles() {
                    for ty in row * tiling.supertile_height
                        ..((row + 1) * tiling.supertile_height).min(tiling.tiles_y)
                    {
                        for tx in column * tiling.supertile_width
                            ..((column + 1) * tiling.supertile_width).min(tiling.tiles_x)
                        {
                            covered[(ty * tiling.tiles_x + tx) as usize] += 1;
                        }
                    }
                }
                assert!(covered.iter().all(|&count| count == 1), "{width}x{height}");
            }
        }
    }
}

#[test]
fn the_binner_is_given_each_tile_s_first_block_and_its_first_chunks() {
    let tiling = Tiling::new(4096, 256, Bpp::Bits32).expect("a tiling");
    assert_eq!(tiling.tiles(), 256);
    assert_eq!(tiling.tile_alloc_bytes(), 256 * 128 + 8192);
    assert_eq!(tiling.tile_state_bytes(), 256 * 256);
    let one = Tiling::new(1, 1, Bpp::Bits32).expect("a tiling");
    assert_eq!(one.tile_alloc_bytes(), 4096 + 8192, "a chunk for its block");
}

/// Every run of texels is cut into frames that move each texel once, each a
/// whole number of full rows within a transfer's tiles, only the last a row
/// of its own.
#[test]
fn a_transfer_s_frames_move_each_texel_once() {
    for texels in [
        1u64,
        2,
        63,
        64,
        4095,
        4096,
        4097,
        8191,
        1 << 20,
        (1 << 20) + 1,
        3 << 22,
        16_384 + 77,
    ] {
        let mut left = texels;
        let mut frames = 0;
        while let Some((width, height)) = transfer_frame(left) {
            let tiling = Tiling::new(width, height, TRANSFER_BPP).expect("a frame");
            assert!(
                tiling.tiles() <= MAX_TRANSFER_TILES,
                "{texels}: {width}x{height}"
            );
            let moved = u64::from(width) * u64::from(height);
            assert!(moved <= left);
            if moved < left {
                assert!(
                    height > 1 || width == MAX_FRAME,
                    "only the last is cut short"
                );
            }
            left -= moved;
            frames += 1;
        }
        assert_eq!(left, 0, "{texels}");
        let full = texels / (u64::from(MAX_FRAME) * 256);
        assert!(frames <= full + 2, "{texels}: {frames} frames");
    }
    assert_eq!(transfer_frame(0), None);
}
