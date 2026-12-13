use super::*;

/// The bytes of `hex`.
fn bytes(hex: &str) -> alloc::vec::Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).expect("hex"))
        .collect()
}

const fn raster(address: Address, stride: u32) -> Transfer {
    Transfer {
        buffer: TileBuffer::Colour(0),
        memory: MemoryFormat::Raster,
        format: ImageFormat::Rgba8Ui,
        decimate: Decimate::SampleZero,
        stride,
        address,
    }
}

/// Every packet the driver writes, with its bytes as Mesa's
/// `v3d_packet.xml` (MIT) places its fields: packed from the XML by a script
/// that reads nothing of this crate's.
const VECTORS: [(Packet, &str); 25] = [
    (Packet::Flush, "04"),
    (Packet::StartTileBinning, "06"),
    (Packet::EndOfRendering, "0d"),
    (Packet::Return, "12"),
    (Packet::FlushVcdCache, "13"),
    (
        Packet::GenericTileList {
            start: 0x0012_3440,
            end: 0x0012_3460,
        },
        "144034120060341200",
    ),
    (Packet::BranchToImplicitTileList, "1500"),
    (
        Packet::SupertileCoordinates {
            column: 3,
            row: 200,
        },
        "1703c8",
    ),
    (
        Packet::ClearTileBuffers {
            colour: true,
            depth_stencil: true,
        },
        "1903",
    ),
    (Packet::EndOfLoads, "1a"),
    (Packet::EndOfTile, "1b"),
    (
        Packet::Store(raster(0x8765_4320, 16384)),
        "1d002002000004000020436587",
    ),
    (Packet::StoreNone, "1d080000000000000000000000"),
    (
        Packet::Load(raster(0x0001_0000, 256)),
        "1e002002001000000000000100",
    ),
    (Packet::Layers(1), "7700"),
    (
        Packet::Binning(Binning {
            width: 4096,
            height: 256,
            targets: 1,
            bpp: Bpp::Bits32,
            multisample: false,
            double_buffer: false,
            initial_block: BlockSize::Bytes128,
            block: BlockSize::Bytes64,
        }),
        "7804000000ff0fff00",
    ),
    (
        Packet::Rendering(Rendering {
            width: 4096,
            height: 256,
            targets: 1,
            bpp: Bpp::Bits32,
            multisample: false,
            double_buffer: false,
            early_z_disable: true,
            depth: DepthType::F32,
        }),
        "790000100001400000",
    ),
    (
        Packet::RenderTarget(TargetFormat {
            bpp: Bpp::Bits32,
            kind: InternalType::U8,
            clamp: Clamp::None,
        }),
        "794100000000000000",
    ),
    (
        Packet::DepthStencilClear {
            depth: 1.0f32.to_bits(),
            stencil: 0,
        },
        "7902000000803f0000",
    ),
    (
        Packet::ClearColour {
            target: 0,
            low: 0x5a5a_a5a5,
            next: 0,
        },
        "7903a5a55a5a000000",
    ),
    (
        Packet::Supertiles(Supertiles {
            width: 1,
            height: 1,
            frame_width: 64,
            frame_height: 4,
            frame_width_tiles: 64,
            frame_height_tiles: 4,
        }),
        "7a0000400440400000",
    ),
    (Packet::TileListBase(0x0001_1000), "7b00100100"),
    (Packet::TileCoordinates { column: 0, row: 0 }, "7c000000"),
    (Packet::TileCoordinatesImplicit, "7d"),
    (
        Packet::InitialBlockSize {
            size: BlockSize::Bytes128,
            auto_chained: true,
        },
        "7e05",
    ),
];

#[test]
fn every_packet_encodes_as_mesa_s_table_places_it_and_decodes_back() {
    for (packet, hex) in VECTORS {
        let want = bytes(hex);
        let mut out = [0u8; MAX_PACKET_BYTES];
        let len = packet.encode(&mut out).expect("encodes");
        assert_eq!(&out[..len], want.as_slice(), "{packet:?}");
        assert_eq!(packet.len(), len, "{packet:?}");
        assert_eq!(decode(&want), Ok((packet, len)), "{packet:?}");
    }
}

/// A field this driver writes zero, holding anything else, is refused in its
/// packet's name: a decoded packet encodes back to its every byte.
#[test]
fn a_set_bit_no_packet_here_models_is_refused() {
    for (packet, hex) in VECTORS {
        let want = bytes(hex);
        for bit in 8..want.len() * 8 {
            let mut flipped = want.clone();
            flipped[bit / 8] ^= 1 << (bit % 8);
            match decode(&flipped) {
                Ok((decoded, len)) => {
                    let mut out = [0u8; MAX_PACKET_BYTES];
                    let again = decoded.encode(&mut out).expect("a decoded packet encodes");
                    assert_eq!(
                        (&out[..again], again),
                        (flipped.as_slice(), len),
                        "{packet:?} bit {bit}"
                    );
                }
                Err(refused) => {
                    assert_eq!(refused, Undefined::Field(want[0]), "{packet:?} bit {bit}");
                }
            }
        }
    }
}

#[test]
fn bytes_no_packet_here_has_are_refused() {
    assert_eq!(decode(&[]), Err(Undefined::Truncated));
    assert_eq!(decode(&[0x00]), Err(Undefined::Opcode(0x00)), "a halt");
    assert_eq!(
        decode(&[0x40]),
        Err(Undefined::Opcode(0x40)),
        "shader state"
    );
    assert_eq!(decode(&bytes("1d0820")), Err(Undefined::Truncated));
    assert_eq!(
        decode(&bytes("1d0f0000000000000000000000")),
        Err(Undefined::Field(0x1d)),
        "a store of no buffer the 4.2 has"
    );
    assert_eq!(
        decode(&bytes("790400000000000000")),
        Err(Undefined::Field(0x79)),
        "a rendering configuration of a part no packet here models"
    );
}

#[test]
fn a_value_past_its_field_has_no_encoding() {
    let mut out = [0u8; MAX_PACKET_BYTES];
    for packet in [
        Packet::Layers(0),
        Packet::Layers(257),
        Packet::Binning(Binning {
            width: 0,
            height: 1,
            targets: 1,
            bpp: Bpp::Bits32,
            multisample: false,
            double_buffer: false,
            initial_block: BlockSize::Bytes128,
            block: BlockSize::Bytes64,
        }),
        Packet::Store(raster(0, 1 << 20)),
        Packet::Store(Transfer {
            buffer: TileBuffer::Colour(4),
            ..raster(0, 0)
        }),
        Packet::ClearColour {
            target: 4,
            low: 0,
            next: 0,
        },
        Packet::ClearColour {
            target: 0,
            low: 0,
            next: 1 << 24,
        },
        Packet::TileCoordinates {
            column: 1 << 12,
            row: 0,
        },
    ] {
        assert_eq!(
            packet.encode(&mut out),
            Err(Unencodable::Range),
            "{packet:?}"
        );
    }
    assert_eq!(
        Packet::TileListBase(0x1020).encode(&mut out),
        Err(Unencodable::Misaligned)
    );
    assert_eq!(
        Packet::Flush.encode(&mut []),
        Err(Unencodable::Full),
        "no room"
    );
}

#[test]
fn a_list_appends_whole_packets_and_names_its_next_byte() {
    let mut bytes = [0u8; 16];
    let mut list = ListWriter::new(&mut bytes, 0x0010_0000);
    list.push(&Packet::Layers(1)).expect("fits");
    assert_eq!(list.address(), Ok(0x0010_0002));
    list.align(8).expect("pads");
    assert_eq!(list.address(), Ok(0x0010_0008));
    assert_eq!(
        list.push(&Packet::Store(raster(0, 0))),
        Err(Unencodable::Full),
        "a store does not fit the eight bytes left"
    );
    assert_eq!(
        list.written(),
        &[0x77, 0, 0, 0, 0, 0, 0, 0],
        "left as it was"
    );
    let mut tight = [0u8; 4];
    let mut list = ListWriter::new(&mut tight, u32::MAX - 1);
    list.push(&Packet::Flush).expect("fits");
    assert_eq!(list.address(), Ok(u32::MAX));
    list.push(&Packet::Flush).expect("fits");
    assert_eq!(
        list.address(),
        Err(Unencodable::Range),
        "past the device's addresses"
    );
}
