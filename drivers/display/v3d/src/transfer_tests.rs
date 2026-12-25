use tairix_abi::driver::DmaAccess;

use super::*;
use crate::cl::tests::listed;
use crate::cl::{ClearPart, Load, Packet, RenderConfig, Store, TileListBase};
use crate::gpu_model::{Model, ModelCarve};
use crate::platform::Platform as _;

/// A context's arena of a GPU of the test's own.
fn arena() -> ModelCarve {
    let model = Model::new();
    let (domain, _) = model.domain(64 << 20).expect("a domain");
    model
        .carve(&domain, ARENA_BYTES as usize, DmaAccess::ReadWrite)
        .expect("an arena")
}

/// The widest frame's lists, its every supertile named, fit their room.
#[test]
fn the_largest_frame_s_lists_fit() {
    let frame =
        TransferFrame::new(4096, 256, 0x0020_0000, Source::Texels(0x0040_0000)).expect("a frame");
    assert_eq!(frame.tiling.tiles(), MAX_TRANSFER_TILES);
    assert!(write_lists(&frame, &arena(), &mut [0; WRITER_BYTES]).is_ok());
    assert!(
        TransferFrame::new(4096, 320, 0, Source::Word(0)).is_none(),
        "past a transfer's tiles"
    );
}

#[test]
fn a_copy_s_frame_bins_nothing_and_loads_and_stores_each_tile() {
    let arena = arena();
    let frame =
        TransferFrame::new(100, 3, 0x0020_0000, Source::Texels(0x0040_0000)).expect("a frame");
    let lists = write_lists(&frame, &arena, &mut [0; WRITER_BYTES]).expect("written");
    let bin = listed(&arena, lists.bin);
    assert!(matches!(
        bin.as_slice(),
        [Packet::OneLayer, Packet::Binning(binning), Packet::FlushVcdCache, Packet::StartTileBinning, Packet::Flush]
            if binning.width == 100 && binning.height == 3
    ));
    let render = listed(&arena, lists.render);
    let tile = render
        .iter()
        .find_map(|packet| match packet {
            Packet::GenericTileList(tile) => Some(*tile),
            _ => None,
        })
        .expect("a generic tile list");
    assert_eq!(tile.start % 64, 0);
    let tile = listed(&arena, (tile.start, tile.end));
    let raster = |address| Transfer {
        buffer: TileBuffer::Colour(0),
        memory: MemoryFormat::Raster,
        format: ImageFormat::Rgba8Ui,
        blue_first: false,
        decimate: Decimate::SampleZero,
        pitch: 400,
        address,
    };
    assert_eq!(
        tile,
        [
            Packet::ImplicitTile,
            Packet::Load(Load(raster(0x0040_0000))),
            Packet::EndOfLoads,
            Packet::BranchToImplicitTileList,
            Packet::Store(Store(Some(raster(0x0020_0000)))),
            Packet::EndOfTile,
            Packet::Return,
        ]
    );
    assert!(render.contains(&TileListBase(arena.address() + TILE_ALLOC_OFFSET).into()));
    assert!(
        !render.iter().any(|packet| matches!(
            packet,
            Packet::RenderConfig(RenderConfig::ColourClear { .. }) | Packet::ClearTileBuffers
        )),
        "a copy clears nothing"
    );
    assert_eq!(render.last(), Some(&Packet::EndOfRendering));
}

#[test]
fn a_fill_s_frame_stores_tiles_its_first_tile_cleared_to_its_word() {
    let arena = arena();
    let frame =
        TransferFrame::new(4096, 128, 0x0050_0000, Source::Word(0x5a5a_a5a5)).expect("a frame");
    let lists = write_lists(&frame, &arena, &mut [0; WRITER_BYTES]).expect("written");
    let render = listed(&arena, lists.render);
    let cleared = RenderConfig::ColourClear {
        target: 0,
        part: ClearPart::First(0x5a5a_a5a5),
    };
    assert!(render.contains(&cleared.into()));
    let clears = render
        .iter()
        .filter(|packet| matches!(packet, Packet::ClearTileBuffers))
        .count();
    assert_eq!(clears, 1, "the first opening tile alone clears");
    let supertiles = render
        .iter()
        .filter(|packet| matches!(packet, Packet::SupertileCoordinates(_)))
        .count();
    assert_eq!(
        u32::try_from(supertiles),
        Ok(frame.tiling.supertiles_x * frame.tiling.supertiles_y)
    );
}
