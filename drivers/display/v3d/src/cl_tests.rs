use alloc::vec::Vec;
use core::mem::{discriminant, variant_count};

use tairix_abi::DriverError;
use tairix_gpu::{
    Blend, BlendFactor, BlendOp, ColourMask, CompareOp, IndexFormat, StencilFaceState, StencilOp,
    Topology,
};
use tairix_rt::sync::Mutex;

use super::*;

/// The bytes of `hex`.
fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).expect("hex"))
        .collect()
}

const fn raster(address: Address, pitch: u32) -> Transfer {
    Transfer {
        buffer: TileBuffer::Colour(0),
        memory: MemoryFormat::Raster,
        format: ImageFormat::Rgba8Ui,
        blue_first: false,
        decimate: Decimate::SampleZero,
        pitch,
        address,
    }
}

/// Every packet the driver writes, with its bytes as Mesa's
/// `v3d_packet.xml` (MIT) places its fields: packed from the XML by a script
/// that reads nothing of this crate's.
const VECTORS: [(Packet, &str); 63] = [
    (Packet::Flush, "04"),
    (Packet::StartTileBinning, "06"),
    (Packet::EndOfRendering, "0d"),
    (Packet::Return, "12"),
    (Packet::FlushVcdCache, "13"),
    (Packet::BranchToImplicitTileList, "1500"),
    (Packet::ClearTileBuffers, "1903"),
    (Packet::EndOfLoads, "1a"),
    (Packet::EndOfTile, "1b"),
    (Packet::FirstInstance, "3600000000"),
    (Packet::TriangleList, "3802"),
    (Packet::NoCentroid, "58"),
    (Packet::NoFlat, "61"),
    (Packet::EveryPerspective, "63"),
    (Packet::OneLayer, "7700"),
    (Packet::FirstTile, "7c000000"),
    (Packet::ImplicitTile, "7d"),
    (
        Packet::GenericTileList(GenericTileList {
            start: 0x0012_3440,
            end: 0x0012_3460,
        }),
        "144034120060341200",
    ),
    (
        Packet::SupertileCoordinates(SupertileCoordinates {
            column: 3,
            row: 200,
        }),
        "1703c8",
    ),
    (
        Packet::Store(Store(Some(raster(0x8765_4320, 16384)))),
        "1d002002000004000020436587",
    ),
    (
        Packet::Store(Store(Some(Transfer {
            buffer: TileBuffer::Colour(3),
            memory: MemoryFormat::UifXor,
            format: ImageFormat::Srgb8Alpha8,
            blue_first: true,
            decimate: Decimate::Four,
            pitch: 0xf_fff0,
            address: 0x0123_4000,
        }))),
        "1d53041000ffff000000402301",
    ),
    (Packet::Store(Store(None)), "1d080000000000000000000000"),
    (
        Packet::Load(Load(raster(0x0001_0000, 256))),
        "1e002002001000000000000100",
    ),
    (
        Packet::Load(Load(Transfer {
            buffer: TileBuffer::DepthStencil,
            memory: MemoryFormat::Uif,
            format: ImageFormat::D24S8,
            blue_first: false,
            decimate: Decimate::All,
            pitch: 136,
            address: 0xfedc_b000,
        })),
        "1e4bbc02800800000000b0dcfe",
    ),
    (
        Packet::IndexedDraw(IndexedDraw {
            topology: Topology::TriangleStrip,
            count: 0x7fff_fffe,
            format: IndexFormat::U32,
            restart: true,
            offset: 0x8000_0004,
        }),
        "2085feffffff04000080",
    ),
    (
        Packet::InstancedIndexedDraw(InstancedIndexedDraw {
            draw: IndexedDraw {
                topology: Topology::TriangleFan,
                count: 9,
                format: IndexFormat::U16,
                restart: false,
                offset: 0xfeed_beec,
            },
            instances: 0xc001_d00d,
        }),
        "2246090000000dd001c0ecbeedfe",
    ),
    (
        Packet::VertexDraw(VertexDraw {
            topology: Topology::Triangles,
            count: 0xffff_fffd,
        }),
        "2404fdffffff00000000",
    ),
    (
        Packet::InstancedVertexDraw(InstancedVertexDraw {
            draw: VertexDraw {
                topology: Topology::LineStrip,
                count: 6,
            },
            instances: 0x8000_0001,
        }),
        "2603060000000100008000000000",
    ),
    (
        Packet::IndexBuffer(IndexBuffer {
            address: 0x0fed_c002,
            size: 0x1234_5678,
        }),
        "2c02c0ed0f78563412",
    ),
    (Packet::ShaderState(ShaderState(0x7654_3220)), "4021325476"),
    (
        Packet::VertexCache(VertexCache {
            binning: 4,
            rendering: 3,
        }),
        "4734",
    ),
    (
        Packet::StencilConfig(StencilConfig {
            faces: Faces::Back,
            face: StencilFaceState {
                fail: StencilOp::DecrementAndWrap,
                pass: StencilOp::Replace,
                depth_fail: StencilOp::IncrementAndClamp,
                compare: CompareOp::NotEqual,
                compare_mask: 0xa5,
                write_mask: 0x3c,
            },
            reference: 0x81,
        }),
        "5081a5fd243c",
    ),
    (Packet::BlendEnables(BlendEnables(0b1011)), "530b"),
    (
        Packet::BlendConfig(BlendConfig {
            targets: 0b0101,
            blend: Blend {
                source_color: BlendFactor::SourceAlphaSaturate,
                destination_color: BlendFactor::OneMinusConstantColor,
                color: BlendOp::ReverseSubtract,
                source_alpha: BlendFactor::DestinationAlpha,
                destination_alpha: BlendFactor::OneMinusSourceAlpha,
                alpha: BlendOp::Max,
            },
        }),
        "548427be05",
    ),
    (
        Packet::BlendConstant(BlendConstant([1.0, -2.0, 0.25, 65504.0])),
        "56003c00c00034ff7b",
    ),
    (
        Packet::ColourMasks(ColourMasks([
            ColourMask::ALL,
            ColourMask::RED,
            ColourMask::GREEN.with(ColourMask::ALPHA),
            ColourMask::NONE,
        ])),
        "57e0f50000",
    ),
    (
        Packet::CentroidFlags(CentroidFlags(VaryingFlags {
            run: 0,
            flags: 0x00ab_cdef,
            alone: true,
        })),
        "5940efcdab",
    ),
    (
        Packet::FlatFlags(FlatFlags(VaryingFlags {
            run: 2,
            flags: 1,
            alone: true,
        })),
        "6252010000",
    ),
    (
        Packet::NoPerspectiveFlags(NoPerspectiveFlags(VaryingFlags {
            run: 1,
            flags: 0x0080_0000,
            alone: false,
        })),
        "6401000080",
    ),
    (Packet::SampleMask(SampleMask(0b0110)), "5b0600803f"),
    (
        Packet::Configuration(Configuration {
            stages: Stages::BACK_FACES
                .with(Stages::COUNTER_CLOCKWISE_FRONT)
                .with(Stages::FOUR_SAMPLES)
                .with(Stages::DEPTH_WRITE)
                .with(Stages::EARLY_DEPTH_WRITE)
                .with(Stages::BLEND),
            depth_compare: CompareOp::GreaterOrEqual,
        }),
        "6056e02a",
    ),
    (
        Packet::Configuration(Configuration {
            stages: Stages::FRONT_FACES
                .with(Stages::DEPTH_OFFSET)
                .with(Stages::EARLY_DEPTH)
                .with(Stages::STENCIL),
            depth_compare: CompareOp::Never,
        }),
        "60190025",
    ),
    (Packet::PointSize(PointSize { pixels: 12.5 }), "6800004841"),
    (Packet::LineWidth(LineWidth { pixels: 3.0 }), "6900004040"),
    (
        Packet::DepthOffset(DepthOffset {
            factor: -1.5,
            units: 256.0,
            limit: 0.125,
        }),
        "6ac0bf80430000003e",
    ),
    (
        Packet::ClipWindow(ClipWindow {
            x: 1,
            y: 0x0203,
            width: 0x0405,
            height: 0x0607,
        }),
        "6b0100030205040706",
    ),
    (
        Packet::ViewportCentre(ViewportCentre {
            x: 0x0001_2345,
            y: -0x101,
        }),
        "6c45230100ff3ec0ff",
    ),
    (
        Packet::DepthRange(DepthRange {
            min: 0.25,
            max: 1.0,
        }),
        "6d0000803e0000803f",
    ),
    (
        Packet::ClipperXy(ClipperXy {
            half_width: 81920.0,
            half_height: -61440.0,
        }),
        "6e0000a047000070c7",
    ),
    (
        Packet::ClipperZ(ClipperZ {
            scale: -0.75,
            offset: 1.0,
        }),
        "6f000040bf0000803f",
    ),
    (
        Packet::Binning(Binning {
            width: 4096,
            height: 256,
            contents: TileContents {
                targets: 1,
                bpp: Bpp::Bits32,
                multisample: false,
            },
            initial_block: BlockSize::Bytes128,
            block: BlockSize::Bytes64,
        }),
        "7804000000ff0fff00",
    ),
    (
        Packet::Binning(Binning {
            width: 1,
            height: 65536,
            contents: TileContents {
                targets: 4,
                bpp: Bpp::Bits128,
                multisample: true,
            },
            initial_block: BlockSize::Bytes64,
            block: BlockSize::Bytes256,
        }),
        "78206300000000ffff",
    ),
    (
        Packet::RenderConfig(RenderConfig::Frame(Rendering {
            width: 4096,
            height: 256,
            contents: TileContents {
                targets: 1,
                bpp: Bpp::Bits32,
                multisample: false,
            },
            early_depth: None,
            depth: DepthType::F32,
        })),
        "790000100001400000",
    ),
    (
        Packet::RenderConfig(RenderConfig::Frame(Rendering {
            width: 1023,
            height: 7,
            contents: TileContents {
                targets: 3,
                bpp: Bpp::Bits64,
                multisample: true,
            },
            early_depth: Some(DepthDirection::Greater),
            depth: DepthType::D24,
        })),
        "7920ff030700a50000",
    ),
    (
        Packet::RenderConfig(RenderConfig::Targets([
            TargetFormat {
                bpp: Bpp::Bits32,
                kind: InternalType::Unorm8,
                clamp: Clamp::None,
            },
            TargetFormat {
                bpp: Bpp::Bits128,
                kind: InternalType::F32,
                clamp: Clamp::None,
            },
            TargetFormat {
                bpp: Bpp::Bits64,
                kind: InternalType::F16,
                clamp: Clamp::Norm,
            },
            TargetFormat {
                bpp: Bpp::Bits64,
                kind: InternalType::U16,
                clamp: Clamp::Int,
            },
        ])),
        "7981a092550d000000",
    ),
    (
        Packet::RenderConfig(RenderConfig::Targets([
            TargetFormat {
                bpp: Bpp::Bits64,
                kind: InternalType::F16,
                clamp: Clamp::Positive,
            },
            TargetFormat {
                bpp: Bpp::Bits32,
                kind: InternalType::I8,
                clamp: Clamp::Int,
            },
            TargetFormat::UNUSED,
            TargetFormat::UNUSED,
        ])),
        "7991090c0000000000",
    ),
    (
        Packet::RenderConfig(RenderConfig::DepthStencilClear {
            depth: 0.5,
            stencil: 0x7e,
        }),
        "79027e0000003f0000",
    ),
    (
        Packet::RenderConfig(RenderConfig::ColourClear {
            target: 0,
            part: ClearPart::First(0x00c0_ffee_5a5a_a5a5),
        }),
        "7903a5a55a5aeeffc0",
    ),
    (
        Packet::RenderConfig(RenderConfig::ColourClear {
            target: 1,
            part: ClearPart::Second(0x0012_3456_789a_bcde),
        }),
        "7914debc9a78563412",
    ),
    (
        Packet::RenderConfig(RenderConfig::ColourClear {
            target: 3,
            part: ClearPart::Last {
                pixel: 0xfedc,
                padded_blocks: 0x1abc,
            },
        }),
        "7935dcfe0000bc1a00",
    ),
    (
        Packet::Supertiles(Supertiles {
            width: 1,
            height: 256,
            frame_width: 64,
            frame_height: 4,
            frame_width_tiles: 0xabc,
            frame_height_tiles: 0xdef,
        }),
        "7a00ff4004bcfade00",
    ),
    (
        Packet::TileListBase(TileListBase(0x0001_1040)),
        "7b40100100",
    ),
    (
        Packet::InitialBlockSize(InitialBlockSize(BlockSize::Bytes128)),
        "7e05",
    ),
];

#[test]
fn every_packet_encodes_as_mesa_s_table_places_it_and_decodes_back() {
    let mut seen = Vec::new();
    for (packet, hex) in VECTORS {
        let want = bytes(hex);
        let mut out = [0u8; MAX_PACKET_BYTES];
        let len = packet.encode(&mut out).expect("encodes");
        assert_eq!(&out[..len], want.as_slice(), "{packet:?}");
        assert_eq!(decode(&want), Ok((packet, len)), "{packet:?}");
        if !seen.contains(&discriminant(&packet)) {
            seen.push(discriminant(&packet));
        }
    }
    assert_eq!(seen.len(), variant_count::<Packet>(), "a packet of each");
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
        decode(&bytes("2b0000000000000000")),
        Err(Undefined::Opcode(0x2b)),
        "a draw's base vertex and instance"
    );
    assert_eq!(decode(&bytes("1d0820")), Err(Undefined::Truncated));
    assert_eq!(decode(&bytes("6000")), Err(Undefined::Truncated));
    for (hex, why) in [
        (
            "1d0f0000000000000000000000",
            "a store of no buffer the 4.2 has",
        ),
        ("790600000000000000", "a rendering configuration of no part"),
        ("7801000000ff0fff00", "a pad set"),
        ("1901", "a clear of colour alone"),
        ("77ff", "a frame of many layers"),
        ("24040000000000000000", "a draw of no vertices"),
        ("20040100000000000000", "a draw of indices of no size here"),
        ("4022325476", "a draw of two attributes"),
        ("60010000", "a line drawn through its pixels' diamonds"),
        ("6420000000", "flags setting another run's"),
        ("6c0000400000000000", "a centre spelled another way"),
    ] {
        let bytes = bytes(hex);
        assert_eq!(decode(&bytes), Err(Undefined::Field(bytes[0])), "{why}");
    }
}

/// `packet`'s bytes, or why it has none.
fn encoded(packet: impl Into<Packet>) -> Result<Vec<u8>, Unencodable> {
    let mut out = [0u8; MAX_PACKET_BYTES];
    let len = packet.into().encode(&mut out)?;
    Ok(out[..len].to_vec())
}

const TRIANGLE: VertexDraw = VertexDraw {
    topology: Topology::Triangles,
    count: 3,
};

const INDICES: IndexedDraw = IndexedDraw {
    topology: Topology::Triangles,
    count: 3,
    format: IndexFormat::U16,
    restart: false,
    offset: 0,
};

/// Each packet's refused for a value no field of it holds.
fn refused(packets: impl IntoIterator<Item = Packet>) {
    for packet in packets {
        assert_eq!(encoded(packet), Err(Unencodable::Range), "{packet:?}");
    }
}

#[test]
fn a_frame_s_value_past_its_field_has_no_encoding() {
    let binning = Binning {
        width: 1,
        height: 1,
        contents: TileContents {
            targets: 1,
            bpp: Bpp::Bits32,
            multisample: false,
        },
        initial_block: BlockSize::Bytes128,
        block: BlockSize::Bytes64,
    };
    let part = ClearPart::First(0);
    refused([
        Binning {
            width: 0,
            ..binning
        }
        .into(),
        Binning {
            height: (1 << 16) + 1,
            ..binning
        }
        .into(),
        Binning {
            contents: TileContents {
                targets: 5,
                ..binning.contents
            },
            ..binning
        }
        .into(),
        Store(Some(raster(0, 1 << 20))).into(),
        Load(Transfer {
            buffer: TileBuffer::Colour(4),
            ..raster(0, 0)
        })
        .into(),
        RenderConfig::ColourClear { target: 4, part }.into(),
        RenderConfig::ColourClear {
            target: 0,
            part: ClearPart::Second(1 << 56),
        }
        .into(),
        RenderConfig::ColourClear {
            target: 0,
            part: ClearPart::Last {
                pixel: 0,
                padded_blocks: 1 << 13,
            },
        }
        .into(),
        Supertiles {
            width: 257,
            height: 1,
            frame_width: 1,
            frame_height: 1,
            frame_width_tiles: 1,
            frame_height_tiles: 1,
        }
        .into(),
    ]);
    assert_eq!(encoded(TileListBase(0x1020)), Err(Unencodable::Misaligned));
    assert_eq!(
        Packet::Flush.encode(&mut []),
        Err(Unencodable::Full),
        "no room"
    );
}

#[test]
fn a_draw_s_value_past_its_field_has_no_encoding() {
    let blend = Blend::OVER;
    refused([
        VertexDraw {
            count: 0,
            ..TRIANGLE
        }
        .into(),
        InstancedVertexDraw {
            draw: TRIANGLE,
            instances: 0,
        }
        .into(),
        IndexedDraw {
            count: 1 << 31,
            ..INDICES
        }
        .into(),
        InstancedIndexedDraw {
            draw: IndexedDraw {
                count: 0,
                ..INDICES
            },
            instances: 2,
        }
        .into(),
        VertexCache {
            binning: 16,
            rendering: 0,
        }
        .into(),
        BlendEnables(0x10).into(),
        BlendConfig {
            targets: 0x10,
            blend,
        }
        .into(),
        BlendConfig {
            targets: 1,
            blend: Blend {
                destination_color: BlendFactor::Source1Color,
                ..blend
            },
        }
        .into(),
        FlatFlags(VaryingFlags {
            run: 16,
            flags: 1,
            alone: true,
        })
        .into(),
        CentroidFlags(VaryingFlags {
            run: 0,
            flags: 1 << FLAGGED_VARYINGS,
            alone: true,
        })
        .into(),
        SampleMask(0x10).into(),
        Configuration {
            stages: Stages::from_bits(1 << 20),
            depth_compare: CompareOp::Always,
        }
        .into(),
    ]);
    assert_eq!(encoded(ShaderState(0x1010)), Err(Unencodable::Misaligned));
}

/// The 4.2 holds an offset's factor and units to seven bits of mantissa: each
/// is the nearest of those, and one past the greatest the greatest.
#[test]
fn a_depth_offset_s_multiples_round_to_the_nearest_the_packet_holds() {
    let held = |factor: f32| {
        let bytes = encoded(DepthOffset {
            factor,
            units: 0.0,
            limit: 0.0,
        })?;
        match decode(&bytes) {
            Ok((Packet::DepthOffset(offset), _)) => Ok(offset.factor),
            other => panic!("{other:?}"),
        }
    };
    let step = 1.0 / 128.0;
    assert_eq!(held(1.0 + step), Ok(1.0 + step));
    assert_eq!(held(1.0 + step / 2.0), Ok(1.0), "a tie, to even");
    assert_eq!(
        held(1.0 + step * 1.5),
        Ok(1.0 + step * 2.0),
        "a tie, to even"
    );
    assert_eq!(held(-1.0 - step * 0.75), Ok(-1.0 - step));
    assert_eq!(held(-0.0).map(f32::to_bits), Ok((-0.0f32).to_bits()));
    let greatest = f32::from_bits(0x7f7f_0000);
    assert_eq!(held(f32::MAX), Ok(greatest));
    assert_eq!(held(f32::MIN), Ok(-greatest));
    for unheld in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
        assert_eq!(held(unheld), Err(Unencodable::Range));
    }
}

/// A centre before the frame lies past a coarse step before it, its fine part
/// having no sign; one after it is its fine part alone.
#[test]
fn a_viewport_s_centre_is_held_from_its_coarse_steps() {
    const PIXEL: i32 = 256;
    for x in [
        0,
        1,
        2048 * PIXEL + 128,
        (1 << 22) - 1,
        -1,
        -64 * PIXEL,
        -64 * PIXEL - 1,
        -8192 * PIXEL,
        -512 * 64 * PIXEL,
    ] {
        let centre = ViewportCentre {
            x,
            y: -x.max(-8192 * PIXEL),
        };
        let bytes = encoded(centre).unwrap_or_else(|why| panic!("{centre:?}: {why:?}"));
        assert_eq!(
            decode(&bytes),
            Ok((Packet::ViewportCentre(centre), bytes.len()))
        );
    }
    for past in [1 << 22, i32::MAX, -512 * 64 * PIXEL - 1, i32::MIN] {
        assert_eq!(
            encoded(ViewportCentre { x: 0, y: past }),
            Err(Unencodable::Range),
            "{past}"
        );
    }
}

/// A clear's parts are its target's pixel whole and no more, but where its
/// image's padding must be stated beside them.
#[test]
fn a_target_s_clear_is_the_parts_its_pixel_fills() {
    let pixel = 0xfedc_ba98_7654_3210_0123_4567_89ab_cdef_u128;
    let parts =
        |bpp, padded_blocks| ClearPart::of_pixel(pixel, bpp, padded_blocks).collect::<Vec<_>>();
    let first = ClearPart::First(0x0023_4567_89ab_cdef);
    let second = ClearPart::Second(0xba_9876_5432_1001);
    let last = |padded_blocks| ClearPart::Last {
        pixel: 0xfedc,
        padded_blocks,
    };
    assert_eq!(parts(Bpp::Bits32, 0), [first]);
    assert_eq!(parts(Bpp::Bits32, 40), [first, last(40)]);
    assert_eq!(parts(Bpp::Bits64, 0), [first, second]);
    assert_eq!(parts(Bpp::Bits128, 0), [first, second, last(0)]);
}

/// Memory of the host's own, reached at `address`.
pub(crate) struct Held {
    address: Address,
    bytes: Mutex<Vec<u8>>,
}

impl Held {
    pub(crate) fn new(address: Address, len: usize) -> Self {
        Self {
            address,
            bytes: Mutex::new(alloc::vec![0xee; len]),
        }
    }
}

impl Carve for Held {
    fn address(&self) -> u32 {
        self.address
    }

    fn len(&self) -> usize {
        self.bytes.lock().len()
    }

    fn write(&self, offset: usize, bytes: &[u8]) -> Result<(), DriverError> {
        self.bytes
            .lock()
            .get_mut(offset..offset + bytes.len())
            .ok_or(DriverError::OutOfRange)?
            .copy_from_slice(bytes);
        Ok(())
    }

    fn zero(&self, offset: usize, len: usize) -> Result<(), DriverError> {
        self.write(offset, &alloc::vec![0; len])
    }

    fn write_words(
        &self,
        words: impl IntoIterator<Item = (usize, u32)>,
    ) -> Result<(), DriverError> {
        words
            .into_iter()
            .try_for_each(|(at, word)| self.write(at, &word.to_le_bytes()))
    }

    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), DriverError> {
        let bytes = self.bytes.lock();
        out.copy_from_slice(
            bytes
                .get(offset..offset + out.len())
                .ok_or(DriverError::OutOfRange)?,
        );
        Ok(())
    }
}

/// The packets of the list `memory` holds from `start` to `end`.
pub(crate) fn listed<C: Carve>(memory: &C, (start, end): (Address, Address)) -> Vec<Packet> {
    let mut bytes = alloc::vec![0; (end - start) as usize];
    let at = (start - memory.address()) as usize;
    memory.read(at, &mut bytes).expect("read");
    decode_list(&bytes).expect("packets")
}

/// What a writer appends lands in its part of the memory in turn, however
/// many times its buffer fills, and nothing past the part's end or outside it.
#[test]
fn a_list_lands_in_its_part_and_names_its_next_byte() {
    let mut buffer = [0; WRITER_BYTES];
    let memory = Held::new(0x0010_0000, 64);
    let mut list = ListWriter::new(&memory, 16..40, &mut buffer);
    list.push(Packet::OneLayer).expect("fits");
    assert_eq!(list.address(), Ok(0x0010_0012));
    list.align(8).expect("pads");
    list.words([0x0102_0304, 0x0506_0708]).expect("fits");
    assert_eq!(list.address(), Ok(0x0010_0020));
    list.bytes(&[9; 8]).expect("fills the part");
    assert_eq!(list.finish(), Ok(40));
    let mut expected = alloc::vec![0xee; 64];
    expected[16..40].copy_from_slice(&[
        0x77, 0, 0, 0, 0, 0, 0, 0, 4, 3, 2, 1, 8, 7, 6, 5, 9, 9, 9, 9, 9, 9, 9, 9,
    ]);
    assert_eq!(*memory.bytes.lock(), expected);

    let mut list = ListWriter::new(&memory, 40..52, &mut buffer);
    assert_eq!(
        list.push(Store(None)),
        Err(Unencodable::Full),
        "a store does not fit the twelve bytes left"
    );

    let long = Held::new(0x0020_0000, 3 * WRITER_BYTES);
    let mut list = ListWriter::new(&long, 0..3 * WRITER_BYTES, &mut buffer);
    let mut packets = Vec::new();
    for at in 0..200u32 {
        let coordinates = SupertileCoordinates {
            column: at.to_le_bytes()[0],
            row: 7,
        };
        packets.push(Packet::from(coordinates));
        packets.push(Packet::from(TileListBase(at * 64)));
        list.push(coordinates).expect("fits");
        list.push(TileListBase(at * 64)).expect("fits");
    }
    let end = list.finish().expect("written");
    let written = long.bytes.lock()[..end].to_vec();
    assert_eq!(decode_list(&written), Ok(packets));

    let high = Held::new(u32::MAX - 1, 4);
    let mut list = ListWriter::new(&high, 0..4, &mut buffer);
    list.push(Packet::Flush).expect("fits");
    assert_eq!(list.address(), Ok(u32::MAX));
    list.push(Packet::Flush).expect("fits");
    assert_eq!(
        list.address(),
        Err(Unencodable::Range),
        "past the device's addresses"
    );
}
