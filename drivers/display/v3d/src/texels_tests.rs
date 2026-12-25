//! A region's pieces find each of its texels once — each row side's state
//! within what a texel buffer holds and from an aligned base, its words
//! finding each texel where the region lays it — however far apart its
//! rows and slices lie; and a clear's texel, the bits a move keeps, and the
//! units a clear's ranges make.

use alloc::vec::Vec;

use tairix_gpu::{
    Aspects, ClearValue, Extent3d, Format, ImageDesc, ImageDimension, ImageRange, ImageUsage, Rect,
};

use super::*;
use crate::image::tests::view_of;
use crate::texture::{depth24, TextureState};

const MIB: u64 = 1 << 20;

/// A region of `extent` texels of `bytes` bytes each between two rows, from
/// `addresses` and stepping `pitches`.
fn rows(
    addresses: [u64; 2],
    bytes: u32,
    pitches: [[u64; 3]; 2],
    extent: [u32; 3],
) -> Region<'static> {
    let texel = of_bytes(bytes).expect("a texel");
    let place = |address, pitches| Place::Row {
        address,
        texel: bytes,
        pitches,
        read: (moved(texel), Aspects::COLOR),
    };
    Region {
        from: place(addresses[0], pitches[0]),
        to: place(addresses[1], pitches[1]),
        extent,
        texel,
        keep: 0,
        staged: None,
    }
}

/// The address of texel `[x, y, z]` of a row from `address` of `bytes`-byte
/// texels stepping `pitches`.
fn laid(address: u64, bytes: u32, [step, row, image]: [u64; 3], [x, y, z]: [u32; 3]) -> u64 {
    address + (u64::from(x) * step + u64::from(y) * row + u64::from(z) * image) * u64::from(bytes)
}

/// The address each side of a piece's move finds texel `at` of the piece
/// at, its state unpacked as the TMU reads it: within what a texel buffer
/// holds, from a base on the TMU's alignment.
fn found(planned: &Planned, bytes: u32, at: [u32; 3]) -> [u64; 2] {
    let words = [planned.push.from, planned.push.to];
    core::array::from_fn(|side| {
        let state = TextureState::unpack(planned.seen[side].state).expect("a state");
        assert_eq!(state.base % BASE_ALIGNMENT, 0, "an aligned base");
        let [before, step, row, image] = words[side].map(u64::from);
        let [x, y, z] = at.map(u64::from);
        let index = before + x * step + y * row + z * image;
        assert!(index < u64::from(state.row_texels()), "within its state");
        assert!(state.row_texels() <= MAX_ROW_TEXELS);
        u64::from(state.base) + index * u64::from(bytes)
    })
}

/// Every piece of `region` run, the addresses its moves find each texel at,
/// and how many pieces there were.
fn moved_through(region: &Region<'_>, bytes: u32) -> (Vec<[u64; 2]>, u32) {
    let mut seen = Vec::new();
    let mut piece = 0;
    while let Some(planned) = region
        .piece(piece)
        .unwrap_or_else(|loss| panic!("piece {piece}: {loss:?}"))
    {
        let [width, height] = planned.push.extent;
        for z in 0..planned.counts[2] {
            for y in 0..height {
                for x in 0..width {
                    seen.push(found(&planned, bytes, [x, y, z]));
                }
            }
        }
        piece += 1;
    }
    (seen, piece)
}

/// The addresses `region`, of rows from `addresses` stepping `pitches`,
/// lays its texels at, each side's.
fn expected(
    addresses: [u64; 2],
    bytes: u32,
    pitches: [[u64; 3]; 2],
    extent: [u32; 3],
) -> Vec<[u64; 2]> {
    let [width, height, depth] = extent;
    let mut all = Vec::new();
    for z in 0..depth {
        for y in 0..height {
            for x in 0..width {
                all.push(core::array::from_fn(|side| {
                    laid(addresses[side], bytes, pitches[side], [x, y, z])
                }));
            }
        }
    }
    all
}

/// A case of rows: its texels' bytes, each side's pitches, its extent, and
/// the pieces it is moved in.
type Rows = (u32, [[u64; 3]; 2], [u32; 3], u32);

/// Rows and slices however far apart are moved in pieces each state holds,
/// together where they fit, finding every texel where the region lays it,
/// once.
#[test]
fn rows_too_far_apart_for_one_state_are_moved_in_pieces_finding_each_texel_once() {
    let texel_budget = ROW_BUDGET;
    let cases: [Rows; 7] = [
        // Near: one piece.
        (4, [[1, 20, 200], [1, 9, 40]], [7, 4, 3], 1),
        // A slice a texel buffer's worth on: two slices a piece.
        (1, [[1, 10, texel_budget / 2], [1, 5, 15]], [5, 3, 4], 2),
        // A row half a texel buffer on: two rows a piece.
        (1, [[1, texel_budget / 2, 0], [1, 6, 30]], [5, 4, 2], 4),
        // A row past one: a row a piece, the one slice's pitch past a word.
        (
            2,
            [[1, texel_budget + 1, 1 << 40], [1, 8, 64]],
            [6, 3, 1],
            3,
        ),
        // Both sides far apart, the farther bounding the piece.
        (1, [[1, 2 * MIB, 0], [1, texel_budget / 3, 0]], [3, 7, 1], 3),
        // A clear's one texel, repeated.
        (8, [[0, 0, 0], [1, 300, 300 * 40]], [300, 40, 2], 1),
        // Three rows a state's texels exactly, from a base off alignment:
        // two a piece, the room the base takes left.
        (
            1,
            [[1, (u64::from(MAX_ROW_TEXELS) - 5) / 2, 0], [1, 6, 30]],
            [5, 3, 1],
            2,
        ),
    ];
    for (bytes, pitches, extent, pieces) in cases {
        // Off the TMU's alignment, so a piece's state starts before it.
        let addresses = [0x1000_0013 & !u64::from(bytes - 1), 0x2000_0040];
        let region = rows(addresses, bytes, pitches, extent);
        let (mut seen, made) = moved_through(&region, bytes);
        let mut all = expected(addresses, bytes, pitches, extent);
        seen.sort_unstable();
        all.sort_unstable();
        if pitches[0][0] != 0 {
            assert_eq!(seen, all, "{pitches:?} over {extent:?}");
        } else {
            assert!(
                seen.iter().all(|[from, _]| *from == addresses[0]),
                "the one texel"
            );
            let mut targets: Vec<u64> = seen.iter().map(|[_, to]| *to).collect();
            targets.dedup();
            assert_eq!(targets.len(), all.len(), "each target once");
        }
        assert_eq!(made, pieces, "{pitches:?} over {extent:?}");
    }
}

/// A pitch a piece does not step along is given as nought, so one past a
/// word moves nothing it need not.
#[test]
fn a_pitch_a_piece_does_not_step_along_is_nought() {
    let region = rows(
        [0x4000_0000, 0x5000_0000],
        1,
        [[1, ROW_BUDGET + 7, 1 << 40], [1, 9, 90]],
        [4, 2, 1],
    );
    let first = region.piece(0).expect("planned").expect("a piece");
    assert_eq!(first.push.extent, [4, 1]);
    assert_eq!(first.counts[2], 1);
    assert_eq!(
        first.push.from[2..],
        [0, 0],
        "neither the row nor the slice stepped"
    );
    assert!(
        region.piece(1).expect("planned").is_some(),
        "the second row"
    );
    assert!(region.piece(2).expect("planned").is_none(), "two pieces");
}

/// A clear of a V3D depth-stencil texel writes the planes it names, keeping
/// the other's bits; any other format's texel is `lib/gpu`'s, kept whole.
#[test]
fn a_clear_writes_the_planes_it_names_and_keeps_the_others() {
    let value = ClearValue::DepthStencil {
        depth: 0.5,
        stencil: 0x5a,
    };
    let d24 = Format::Depth24PlusStencil8;
    assert_eq!(
        cleared(d24, Aspects::DEPTH_STENCIL, value),
        Some(([depth24(0.5) | 0x5a, 0, 0, 0], 0))
    );
    assert_eq!(
        cleared(d24, Aspects::DEPTH, value),
        Some(([depth24(0.5), 0, 0, 0], STENCIL_BITS))
    );
    assert_eq!(
        cleared(d24, Aspects::STENCIL, value),
        Some(([0x5a, 0, 0, 0], !STENCIL_BITS))
    );
    assert_eq!(cleared(d24, Aspects::COLOR, value), None);
    assert_eq!(cleared(d24, Aspects::DEPTH, ClearValue::Uint([1; 4])), None);
    let colour = ClearValue::Float([1.0, 0.0, 0.5, 0.25]);
    assert_eq!(
        cleared(Format::Rgba8Unorm, Aspects::COLOR, colour),
        colour
            .texel(Format::Rgba8Unorm, Aspects::COLOR)
            .map(|texel| (texel, 0))
    );
    assert_eq!(
        cleared(Format::Depth32Float, Aspects::DEPTH, value),
        Some(([0.5f32.to_bits(), 0, 0, 0], 0))
    );
    assert_eq!(kept(d24, Aspects::DEPTH), STENCIL_BITS);
    assert_eq!(kept(d24, Aspects::STENCIL), !STENCIL_BITS);
    assert_eq!(kept(Format::R32Uint, Aspects::COLOR), 0);
    assert_eq!(kept(Format::Depth32Float, Aspects::DEPTH), 0);
}

/// A clear's ranges are its units level by level, range by range.
#[test]
fn a_clear_s_units_are_its_ranges_levels_in_turn() {
    let range = |base_level, levels| ImageRange {
        aspects: Aspects::COLOR,
        base_level,
        levels,
        base_layer: 0,
        layers: 1,
    };
    let ranges = [range(1, 2), range(0, 1), range(3, 3)];
    let units: Vec<_> = (0..7)
        .map(|unit| level_of(&ranges, unit).map(|(range, level)| (range.base_level, level)))
        .collect();
    assert_eq!(
        units,
        [
            Some((1, 1)),
            Some((1, 2)),
            Some((0, 0)),
            Some((3, 3)),
            Some((3, 4)),
            Some((3, 5)),
            None
        ]
    );
}

/// What a pass clears of a target is its area alone, in one move: each pixel
/// of four samples a square of two texels.
#[test]
fn an_area_s_clear_is_one_move_over_every_sample_of_its_pixels() {
    let area = Rect {
        x: 3,
        y: 5,
        width: 10,
        height: 7,
    };
    let value = ClearValue::Uint([9, 8, 7, 6]);
    for (samples, sides) in [(1, 1), (4, 2)] {
        let view = view_of(&ImageDesc {
            dimension: ImageDimension::D2,
            format: Format::Rgba8Uint,
            extent: Extent3d {
                width: 40,
                height: 24,
                depth: 1,
            },
            mip_levels: 1,
            array_layers: 1,
            samples,
            usage: ImageUsage::COLOR_ATTACHMENT,
        });
        let clear = Transfer::ClearArea {
            image: view.image(),
            value,
            aspects: Aspects::COLOR,
            at: view.first(),
            area,
            staged: 0x4000,
        };
        assert!(clear.has(0) && !clear.has(1));
        let planned = clear
            .plan(0, 0)
            .unwrap_or_else(|loss| panic!("{loss:?}"))
            .expect("a move");
        assert_eq!(planned.push.to, [3 * sides, 5 * sides, 0, 0], "{samples}");
        assert_eq!(planned.push.extent, [10 * sides, 7 * sides], "{samples}");
        assert_eq!(planned.counts[2], 1);
        assert_eq!(
            planned.staged,
            value.texel(Format::Rgba8Uint, Aspects::COLOR)
        );
        let past = clear.plan(0, 1).unwrap_or_else(|loss| panic!("{loss:?}"));
        assert!(past.is_none(), "{samples}: one move");
    }
}
