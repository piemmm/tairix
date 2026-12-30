use tairix_inline::ArrayVec;

use super::*;
use crate::cl::tests::Held;
use crate::cl::{
    Clamp, Decimate, DepthDirection, DepthType, ImageFormat, InternalType, ListWriter,
    MemoryFormat, TargetFormat, TileBuffer, Transfer, MAX_TARGETS, WRITER_BYTES,
};
use crate::info::LINE_BYTES;
use crate::lists::{Clear, FrameLists, BINNING_BYTES, FARTHEST, RENDERING_BYTES};

const fn contents(targets: u8, bpp: Bpp, multisample: bool) -> TileContents {
    TileContents {
        targets,
        bpp,
        multisample,
    }
}

/// Every contents a tile may hold.
fn every_contents() -> impl Iterator<Item = TileContents> {
    [1, 2, 3, 4].into_iter().flat_map(|targets| {
        [Bpp::Bits32, Bpp::Bits64, Bpp::Bits128]
            .into_iter()
            .flat_map(move |bpp| {
                [false, true]
                    .into_iter()
                    .map(move |multisample| contents(targets, bpp, multisample))
            })
    })
}

/// A tile of every contents lies in the tile buffer's colour memory: 16 KiB,
/// each target taking as much of it as a power of two of them.
#[test]
fn a_tile_s_pixels_fill_the_tile_buffer() {
    for held in every_contents() {
        let (width, height) = tile_size(held);
        let pixel = match held.bpp {
            Bpp::Bits32 => 4,
            Bpp::Bits64 => 8,
            Bpp::Bits128 => 16,
        };
        let samples = if held.multisample { 4 } else { 1 };
        let targets = u32::from(held.targets).next_power_of_two();
        assert_eq!(
            width * height * pixel * samples * targets,
            16 << 10,
            "{held:?}: {width}x{height}"
        );
    }
}

#[test]
fn a_frame_past_the_engine_s_or_of_no_pixels_has_no_tiling() {
    for (width, height) in [
        (0, 1),
        (1, 0),
        (MAX_FRAME + 1, 1),
        (1, MAX_FRAME + 1),
        (u32::MAX, u32::MAX),
    ] {
        assert!(
            Tiling::new(width, height, TRANSFER_CONTENTS).is_none(),
            "{width}x{height}"
        );
    }
}

/// Every frame size's supertiles number at most the executor's, fewer along
/// either side, and cover every tile once.
#[test]
fn supertiles_cover_every_tile_once_within_the_executor_s_count() {
    for width in [1, 63, 64, 65, 1000, 2048, 4095, 4096] {
        for height in [1, 64, 300, 4096] {
            for held in every_contents() {
                let tiling = Tiling::new(width, height, held).expect("a tiling");
                let (tile_width, tile_height) = tile_size(held);
                assert_eq!(tiling.tiles_x, width.div_ceil(tile_width));
                assert_eq!(tiling.tiles_y, height.div_ceil(tile_height));
                assert!(
                    tiling.supertiles_x < MAX_SUPERTILES && tiling.supertiles_y < MAX_SUPERTILES
                );
                assert!(tiling.supertiles_x * tiling.supertiles_y <= MAX_SUPERTILES);
                let mut covered = alloc::vec![0u8; tiling.tiles() as usize];
                for (column, row) in tiling.supertiles(tiling.whole()) {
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

/// An area's supertiles are those holding one of its pixels, row by row.
#[test]
fn an_area_meets_the_supertiles_its_pixels_lie_in() {
    let held = contents(2, Bpp::Bits64, true);
    let tiling = Tiling::new(1000, 700, held).expect("a tiling");
    let (width, height) = (
        tiling.supertile_width * tiling.tile_width,
        tiling.supertile_height * tiling.tile_height,
    );
    assert!(width > 1 && height > 1 && tiling.supertiles_x > 2 && tiling.supertiles_y > 2);
    let spans = |all: u32, side: u32| {
        [
            (0, 1),
            (0, side),
            (0, side + 1),
            (side - 1, 1),
            (side - 1, 2),
            (side, side),
            (all - 1, 1),
            (0, all),
            (3, 0),
        ]
    };
    for (x, across) in spans(1000, width) {
        for (y, down) in spans(700, height) {
            let area = Rect {
                x,
                y,
                width: across,
                height: down,
            };
            let mut wanted = alloc::vec::Vec::new();
            for row in 0..tiling.supertiles_y {
                for column in 0..tiling.supertiles_x {
                    let meets = |at: u32, size: u32, supertile: u32, side: u32| {
                        (at..at + size).any(|pixel| pixel / side == supertile)
                    };
                    if meets(x, across, column, width) && meets(y, down, row, height) {
                        wanted.push((column, row));
                    }
                }
            }
            let met: alloc::vec::Vec<_> = tiling.supertiles(area).collect();
            assert_eq!(met, wanted, "{area:?}");
        }
    }
}

#[test]
fn the_binner_is_given_each_tile_s_first_block_and_its_first_chunks() {
    let tiling = Tiling::new(4096, 256, TRANSFER_CONTENTS).expect("a tiling");
    assert_eq!(tiling.tiles(), 256);
    assert_eq!(tiling.tile_alloc_bytes(), 256 * 128 + 8192);
    assert_eq!(tiling.tile_state_bytes(), 256 * 256);
    let one = Tiling::new(1, 1, TRANSFER_CONTENTS).expect("a tiling");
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
            let tiling = Tiling::new(width, height, TRANSFER_CONTENTS).expect("a frame");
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

/// An area holds whole the supertiles it meets where every pixel of theirs
/// the frame has is its own.
#[test]
fn an_area_is_whole_where_it_leaves_no_pixel_of_the_supertiles_it_meets() {
    // Of one tile to a supertile, and of several.
    for (width, height) in [(150, 90), (4096, 4000)] {
        let tiling = Tiling::new(width, height, TRANSFER_CONTENTS).expect("a tiling");
        let across = tiling.supertile_width * tiling.tile_width;
        let down = tiling.supertile_height * tiling.tile_height;
        assert_eq!(across > tiling.tile_width, width > 150, "{width}");
        let last = |all: u32, side: u32| (all - 1) / side * side;
        let (right, bottom) = (last(width, across), last(height, down));
        let area = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        let held = |area| tiling.holds_whole(area, (width, height));
        for whole in [
            tiling.whole(),
            area(0, 0, across, down),
            area(right, bottom, width - right, height - bottom),
            area(across, 0, width - across, height),
        ] {
            assert!(held(whole), "{whole:?} of {tiling:?}");
        }
        // A tile's column or row alone is whole only where it is a supertile's.
        let column = area(0, 0, tiling.tile_width, height);
        assert_eq!(held(column), tiling.supertile_width == 1);
        let row = area(0, 0, width, tiling.tile_height);
        assert_eq!(held(row), tiling.supertile_height == 1);
        for part in [
            area(1, 0, width - 1, height),
            area(0, 0, width - 1, height),
            area(0, 0, width, height - 1),
            area(0, 1, width, height - 1),
            area(0, 0, across + 1, down),
            area(across - 1, 0, 1, down),
        ] {
            assert!(!held(part), "{part:?} of {tiling:?}");
        }
        // One ending partway into a supertile is whole only where what it is stored
        // to ends there too, or before.
        let part = area(0, 0, across + 1, down);
        for (right, whole) in [(across + 1, true), (across, true), (across + 2, false)] {
            assert_eq!(tiling.holds_whole(part, (right, down)), whole, "{right}");
        }
    }
}

/// A frame of as many supertiles as any, whose every target is of the widest
/// pixels, cleared, loaded, averaged and stored, is written in the room its
/// lists are given, wherever that starts.
#[test]
fn a_frame_at_its_most_fits_the_room_its_lists_are_given() {
    let contents = contents(4, Bpp::Bits128, true);
    let tiling = Tiling::new(MAX_FRAME, MAX_FRAME, contents).expect("a tiling");
    assert_eq!(tiling.supertiles(tiling.whole()).count(), 256);
    let moved = |buffer, decimate| Transfer {
        buffer,
        memory: MemoryFormat::UifXor,
        format: ImageFormat::Rgba32F,
        blue_first: false,
        decimate,
        pitch: 1024,
        address: 0x4000,
    };
    let depth = moved(TileBuffer::DepthStencil, Decimate::All);
    let (mut loads, mut stores) = (ArrayVec::new(), ArrayVec::new());
    for target in 0..4 {
        let colour = |decimate| moved(TileBuffer::Colour(target), decimate);
        loads.try_push(colour(Decimate::All)).expect("room");
        stores.try_push(colour(Decimate::Four)).expect("room");
        stores.try_push(colour(Decimate::All)).expect("room");
    }
    loads.try_push(depth).expect("room");
    stores.try_push(depth).expect("room");
    let lists = FrameLists {
        tiling,
        contents,
        targets: [TargetFormat {
            bpp: Bpp::Bits128,
            kind: InternalType::F32,
            clamp: Clamp::None,
        }; MAX_TARGETS],
        clears: [Some(Clear {
            pixel: u128::MAX,
            padded_blocks: 1024,
        }); MAX_TARGETS],
        depth: DepthType::D24,
        depth_clear: FARTHEST,
        cleared: true,
        early: Some(DepthDirection::Less),
        area: tiling.whole(),
        loads,
        stores,
        draws: true,
    };
    let mut buffer = [0; WRITER_BYTES];
    for from in 0..LINE_BYTES as usize {
        let rendering = from + BINNING_BYTES;
        let end = rendering + RENDERING_BYTES;
        let memory = Held::new(0x0010_0000, end);
        let mut list = ListWriter::new(&memory, from..rendering, &mut buffer);
        lists.open_binning(&mut list).expect("fits");
        FrameLists::close_binning(&mut list).expect("fits");
        list.finish().expect("written");
        let mut list = ListWriter::new(&memory, rendering..end, &mut buffer);
        lists.write_rendering(0x8000, &mut list).expect("fits");
        list.finish().expect("written");
    }
}
