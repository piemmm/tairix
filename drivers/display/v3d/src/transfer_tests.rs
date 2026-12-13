use alloc::vec::Vec;

use super::*;
use crate::cl::{decode, Packet};

fn packets(bytes: &[u8]) -> Vec<Packet> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let (packet, len) = decode(&bytes[at..]).expect("a packet");
        out.push(packet);
        at += len;
    }
    out
}

/// The list from `start` to `end` of lists written at `arena`.
fn list(lists: &[u8], arena: u32, (start, end): (u32, u32)) -> Vec<Packet> {
    let at = |address: u32| (address - arena - LISTS_OFFSET) as usize;
    packets(&lists[at(start)..at(end)])
}

/// The widest frame's lists, its every supertile named, fit their room.
#[test]
fn the_largest_frame_s_lists_fit() {
    let mut out = [0u8; LISTS_BYTES as usize];
    let frame =
        TransferFrame::new(4096, 256, 0x0020_0000, Source::Texels(0x0040_0000)).expect("a frame");
    assert_eq!(frame.tiling.tiles(), MAX_TRANSFER_TILES);
    assert!(write_lists(&frame, 0x0001_0000, &mut out).is_ok());
    assert!(
        TransferFrame::new(4096, 320, 0, Source::Word(0)).is_none(),
        "past a transfer's tiles"
    );
}

#[test]
fn a_copy_s_frame_bins_nothing_and_loads_and_stores_each_tile() {
    let arena = 0x0001_0000;
    let mut out = [0u8; LISTS_BYTES as usize];
    let frame =
        TransferFrame::new(100, 3, 0x0020_0000, Source::Texels(0x0040_0000)).expect("a frame");
    let lists = write_lists(&frame, arena, &mut out).expect("written");
    let bin = list(&out, arena, lists.bin);
    assert!(matches!(
        bin.as_slice(),
        [Packet::Layers(1), Packet::Binning(binning), Packet::FlushVcdCache, Packet::StartTileBinning, Packet::Flush]
            if binning.width == 100 && binning.height == 3
    ));
    let render = list(&out, arena, lists.render);
    let Some(Packet::GenericTileList { start, end }) = render
        .iter()
        .find(|packet| matches!(packet, Packet::GenericTileList { .. }))
        .copied()
    else {
        panic!("a generic tile list");
    };
    assert_eq!(start % 64, 0);
    let tile = list(&out, arena, (start, end));
    let raster = |address| crate::cl::Transfer {
        buffer: crate::cl::TileBuffer::Colour(0),
        memory: crate::cl::MemoryFormat::Raster,
        format: crate::cl::ImageFormat::Rgba8Ui,
        decimate: crate::cl::Decimate::SampleZero,
        stride: 400,
        address,
    };
    assert_eq!(
        tile,
        [
            Packet::TileCoordinatesImplicit,
            Packet::Load(raster(0x0040_0000)),
            Packet::EndOfLoads,
            Packet::BranchToImplicitTileList,
            Packet::Store(raster(0x0020_0000)),
            Packet::EndOfTile,
            Packet::Return,
        ]
    );
    assert!(render.contains(&Packet::TileListBase(arena + TILE_ALLOC_OFFSET)));
    assert!(
        !render.iter().any(|packet| matches!(
            packet,
            Packet::ClearColour { .. } | Packet::ClearTileBuffers { .. }
        )),
        "a copy clears nothing"
    );
    assert_eq!(render.last(), Some(&Packet::EndOfRendering));
}

#[test]
fn a_fill_s_frame_stores_tiles_its_first_tile_cleared_to_its_word() {
    let arena = 0x0003_0000;
    let mut out = [0u8; LISTS_BYTES as usize];
    let frame =
        TransferFrame::new(4096, 128, 0x0050_0000, Source::Word(0x5a5a_a5a5)).expect("a frame");
    let lists = write_lists(&frame, arena, &mut out).expect("written");
    let render = list(&out, arena, lists.render);
    assert!(render.contains(&Packet::ClearColour {
        target: 0,
        low: 0x5a5a_a5a5,
        next: 0
    }));
    let clears = render
        .iter()
        .filter(|packet| matches!(packet, Packet::ClearTileBuffers { .. }))
        .count();
    assert_eq!(clears, 1, "the first opening tile alone clears");
    let supertiles = render
        .iter()
        .filter(|packet| matches!(packet, Packet::SupertileCoordinates { .. }))
        .count();
    assert_eq!(
        u32::try_from(supertiles),
        Ok(frame.tiling.supertiles_x * frame.tiling.supertiles_y)
    );
}
