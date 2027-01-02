//! What a pass's frame is written as: the early depth buffer's use as its
//! draws pass, a viewport and a clear as their packets hold them, state stated
//! only where it changes, and the indices of a record running past its buffer.

extern crate std;

use alloc::vec::Vec;

use tairix_abi::driver::DmaAccess;

use super::*;
use crate::backend::tests::backend;
use crate::cl::tests::listed;
use crate::cl::Packet;
use crate::gpu_model::{Model, ModelCarve};
use crate::image::tests::placed_view;
use crate::scene_tests::filling;
use DepthDirection::{Greater, Less};

/// A draw as the early depth buffer sees it.
const fn seen(way: Option<DepthDirection>, culls: bool, moves: [bool; 2]) -> DepthUse {
    DepthUse {
        culls,
        way,
        taken: way.is_some(),
        moves,
    }
}

const NEARER: DepthUse = seen(Some(Less), true, [true, false]);
const NEARER_READ: DepthUse = seen(Some(Less), true, [false; 2]);
const NEARER_LATE: DepthUse = seen(Some(Less), false, [true, false]);
const FARTHER: DepthUse = seen(Some(Greater), true, [false, true]);
const FARTHER_READ: DepthUse = seen(Some(Greater), true, [false; 2]);
const SAME: DepthUse = seen(None, true, [false; 2]);
const ANY: DepthUse = seen(None, false, [true; 2]);

/// The buffer goes one way through a frame, and hides nothing of a draw once
/// the depths held may lie past what it bounds.
#[test]
fn the_early_depth_buffer_is_used_only_while_it_bounds_what_is_held() {
    type Case<'a> = (&'a [DepthUse], &'a [bool], Option<DepthDirection>);
    let cases: [Case<'_>; 11] = [
        (&[NEARER, NEARER_READ], &[true, true], Some(Less)),
        (
            &[NEARER, FARTHER_READ, NEARER],
            &[true, false, true],
            Some(Less),
        ),
        (
            &[NEARER, FARTHER, NEARER],
            &[true, false, false],
            Some(Less),
        ),
        (
            &[FARTHER, NEARER, FARTHER],
            &[true, false, false],
            Some(Greater),
        ),
        (&[SAME], &[true], Some(Less)),
        (&[SAME, FARTHER], &[true, true], Some(Greater)),
        (&[NEARER, SAME], &[true, true], Some(Less)),
        (&[ANY, NEARER, FARTHER, SAME], &[false; 4], None),
        (&[NEARER_LATE, NEARER], &[false, true], Some(Less)),
        (&[NEARER_LATE, FARTHER], &[false, false], None),
        (&[NEARER_LATE, SAME], &[false, false], None),
    ];
    for (draws, used, told) in cases {
        let mut early = Early {
            allowed: true,
            ..Early::default()
        };
        let takes: Vec<bool> = draws.iter().map(|&draw| early.takes(draw)).collect();
        assert_eq!((&takes[..], early.told()), (used, told), "{draws:?}");
        let mut off = Early::default();
        assert!(!draws.iter().any(|&draw| off.takes(draw)));
        assert_eq!(off.told(), None);
    }
}

/// A viewport reversed goes from its far depth back, and one of no depth is
/// told as the shortest the clipper takes.
#[test]
fn a_viewport_is_its_centre_its_halves_and_its_depths() {
    let of = |min_depth, max_depth| {
        View::of(&Viewport {
            x: 10.0,
            y: -4.5,
            width: 100.0,
            height: 51.0,
            min_depth,
            max_depth,
        })
    };
    let view = of(0.25, 0.75);
    assert_eq!(
        view.centre,
        ViewportCentre {
            x: 60 * 256,
            y: 21 * 256
        }
    );
    assert_eq!(
        view.half,
        ClipperXy {
            half_width: 12_800.0,
            half_height: 6_528.0
        }
    );
    let least = single(LEAST_DEPTH_SCALE);
    for (depths, (min, max), scale) in [
        ((0.25, 0.75), (0.25, 0.75), 0.5),
        ((1.0, 0.0), (0.0, 1.0), -1.0),
        ((0.0, 0.0), (0.0, least), least),
    ] {
        let view = of(depths.0, depths.1);
        assert_eq!(view.depths, DepthRange { min, max }, "{depths:?}");
        let offset = depths.0;
        assert_eq!(view.clip_depth, ClipperZ { scale, offset }, "{depths:?}");
    }
}

/// A clear leaves in the tile what a draw of the same would: its channels in
/// their own order whatever memory's is, rounded as its format's texels are.
#[test]
fn a_clear_s_pixel_is_what_the_tile_holds_of_its_value() {
    let shade = ClearValue::Float([1.0, 0.5, 0.0, 1.0]);
    for (format, value, pixel) in [
        (Format::Rgba8Unorm, shade, 0xff00_80ff),
        (Format::Bgra8Unorm, shade, 0xff00_80ff),
        (Format::Rgba16Float, shade, 0x3c00_0000_3800_3c00),
        // A half is no code of ten bits: the nearest is a step above it.
        (Format::Rgb10A2Unorm, shade, 0x3c00_0000_3801_3c00),
        (
            Format::Rgba32Uint,
            ClearValue::Uint([1, 2, 3, 4]),
            0x0004_0000_0003_0000_0002_0000_0001,
        ),
    ] {
        let form = ColourForm::of(format).expect("rendered");
        let held = tile_pixel(value, format, form.target);
        assert_eq!(held, Some(pixel), "{format:?}");
    }
}

/// A frame's part of its memory: what its draws write, then its lists, what the
/// executor fetches past them left over.
#[test]
fn a_frame_s_part_holds_its_draws_then_its_lists_and_what_is_fetched_past() {
    let bytes = DrawBytes {
        data: 100,
        list: 20,
    };
    let lists = 612..1000 - LIST_PREFETCH_BYTES;
    assert_eq!(bytes.parts(512..1000), Some([512..612, lists]));
    let least = 612 + LIST_PREFETCH_BYTES;
    assert_eq!(bytes.parts(512..least), Some([512..612, 612..612]));
    assert_eq!(bytes.parts(512..least - 1), None);
    assert_eq!(bytes.parts(512..600), None);
}

/// What a frame of 64 pixels a side writes of draws of the triangles of the
/// driver's own resolve, each through a viewport and window over `counts`, of
/// the indices `index` where it is given, its lists made by `make_list` and
/// `attend` attended to as each record is written: the packets of its binning
/// list, or why it is written no further.
fn written(
    draws: &[(Viewport, Rect, &[DrawCounts])],
    index: Option<&Indices<'_, ModelCarve>>,
    make_list: &mut MakeList<'_, ModelCarve>,
    attend: &mut Attend<'_>,
) -> Result<Vec<Packet>, Loss> {
    let (backend, context) = backend(16 << 20);
    let own = context.own().expect("held");
    let resolve = backend.shared.programs.resolve();
    let contents = TileContents {
        targets: 1,
        bpp: Bpp::Bits32,
        multisample: false,
    };
    let tiling = Tiling::new(64, 64, contents).expect("a frame");
    let bytes = draws
        .iter()
        .fold(DrawBytes::default(), |bytes, (_, _, counts)| {
            let records = u32::try_from(counts.len()).expect("few");
            bytes.and(resolve, records, true)
        });
    let len = usize::try_from(bytes.needs(&tiling).read).expect("small");
    let read = backend
        .shared
        .platform
        .carve(&own.domain, len, DmaAccess::Read)
        .expect("memory");
    let mut lists = frame_lists(tiling, contents, tiling.whole(), core::iter::empty())?;
    let mut buffers = [[0; WRITER_BYTES]; 2];
    let room = Room {
        read: &read,
        part: 0..len,
        bytes,
        tile_lists: 0x1000,
        discard: 0,
        buffers: &mut buffers,
        make_list,
        attend,
    };
    let mut frame = Writer::open(room, &lists, Early::default())?;
    let view = placed_view(64);
    for &(viewport, window, counts) in draws {
        let call = Call {
            drawing: resolve,
            code: 0,
            scratch: 0,
            push: &[],
            attributes: &Attributes::none(),
            viewport,
            window,
            stencil_reference: 0,
            blend_constant: [0.0; 4],
        };
        let counts = counts.iter().map(|&counts| Ok(counts));
        frame.draw(&call, |_| Resolved(&view), (index, counts))?;
    }
    let written = frame.close(&mut lists)?;
    Ok(listed(&read, written.lists.bin))
}

/// A record of `positions` from `first`, of one instance.
const fn record(first: u32, positions: u32) -> DrawCounts {
    DrawCounts {
        first,
        positions,
        base_vertex: 0,
        first_instance: 0,
        instances: 1,
    }
}

/// Every pixel of a frame 64 a side.
const EVERY: Rect = Rect {
    x: 0,
    y: 0,
    width: 64,
    height: 64,
};

/// A draw of the pipeline before it states nothing of its own again, and of
/// what else it goes through only what differs; one touching no pixel, or
/// making no primitive, writes nothing at all.
#[test]
fn a_draw_states_only_what_the_one_before_it_did_not() {
    let (whole, half) = (filling([64, 64]), filling([32, 64]));
    let narrow = Rect { width: 9, ..EVERY };
    let none = Rect { width: 0, ..EVERY };
    let (triangle, line) = (&[record(0, 3)][..], &[record(0, 2)][..]);
    let packets = written(
        &[
            (whole, EVERY, triangle),
            (whole, EVERY, triangle),
            (half, EVERY, triangle),
            (half, narrow, triangle),
            (whole, none, triangle),
            (whole, EVERY, line),
        ],
        None,
        &mut |_, _| Err(Loss::Fault),
        &mut |_| Ok(()),
    )
    .unwrap_or_else(|loss| panic!("{loss:?}"));
    let stated = |of: fn(&Packet) -> bool| packets.iter().filter(|packet| of(packet)).count();
    assert_eq!(stated(|p| matches!(p, Packet::VertexDraw(_))), 4);
    assert_eq!(stated(|p| matches!(p, Packet::ShaderState(_))), 4);
    assert_eq!(stated(|p| matches!(p, Packet::ColourMasks(_))), 1);
    assert_eq!(stated(|p| matches!(p, Packet::Configuration(_))), 1);
    assert_eq!(stated(|p| matches!(p, Packet::ViewportCentre(_))), 2);
    assert_eq!(stated(|p| matches!(p, Packet::ClipWindow(_))), 2);
}

/// Records numbering their vertices and instances alike are drawn by one shader record,
/// each of its own indices, and one numbering either otherwise is drawn by its own.
#[test]
fn records_numbered_alike_are_drawn_by_one_shader_record() {
    let model = Model::new();
    let (domain, _) = model.domain(1 << 20).expect("a domain");
    let memory = model.carve(&domain, 64, DmaAccess::Read).expect("memory");
    let index = Indices {
        buffer: IndexBuffer {
            address: memory.address(),
            size: 64,
        },
        format: IndexFormat::U32,
        held: 16,
        memory: &memory,
        offset: 0,
    };
    let of = |first, base_vertex, first_instance| DrawCounts {
        base_vertex,
        first_instance,
        ..record(first, 3)
    };
    let records = [
        of(0, 0, 0),
        of(3, 0, 0),
        of(9, 0, 0),
        of(3, 2, 0),
        of(6, 2, 0),
        of(6, 2, 1),
        of(0, 0, 0),
    ];
    for (index, shaders) in [
        (
            Some(&index),
            &[true, false, false, true, false, true, true][..],
        ),
        // Its vertices are numbered from its first.
        (None, &[true, true, true, true, true, true, true][..]),
    ] {
        let packets = written(
            &[(filling([64, 64]), EVERY, &records)],
            index,
            &mut |_, _| Err(Loss::Fault),
            &mut |_| Ok(()),
        )
        .unwrap_or_else(|loss| panic!("{loss:?}"));
        let mut named = Vec::new();
        let mut fresh = false;
        for packet in &packets {
            match packet {
                Packet::ShaderState(_) => fresh = true,
                Packet::IndexedDraw(_) | Packet::VertexDraw(_) => {
                    named.push(core::mem::take(&mut fresh));
                }
                _ => {}
            }
        }
        assert_eq!(named, shaders);
    }
}

/// What is attended to while a frame is written is as each record is, one that
/// draws nothing among them, and ends the writing with its refusal.
#[test]
fn a_frame_s_writing_attends_as_each_record_is_written_and_ends_as_that_refuses() {
    let records = [record(0, 3), record(0, 0), record(3, 3), record(6, 3)];
    let draw = (filling([64, 64]), EVERY, &records[..]);
    for refused in 0..=records.len() {
        let mut attended = 0;
        let ended = written(
            &[draw],
            None,
            &mut |_, _| Err(Loss::Fault),
            &mut |records| {
                attended += usize::try_from(records).expect("few");
                (attended <= refused).then_some(()).ok_or(Loss::Overran)
            },
        );
        if refused == records.len() {
            assert_eq!(attended, records.len());
            assert!(ended.is_ok());
        } else {
            assert_eq!(attended, refused + 1);
            assert_eq!(ended.err(), Some(Loss::Overran));
        }
    }
}

/// Of any list running past its buffer the GPU is given every index held, and
/// noughts enough after them that what it draws lacks only primitives of two
/// corners past the end, alike and so of nothing.
#[test]
fn a_list_running_past_its_buffer_lacks_only_primitives_of_two_corners_alike() {
    let topologies = [
        Topology::Points,
        Topology::Lines,
        Topology::LineStrip,
        Topology::Triangles,
        Topology::TriangleStrip,
        Topology::TriangleFan,
    ];
    for topology in topologies {
        for (held, first, positions) in (0..8)
            .flat_map(|held| (0..10).flat_map(move |first| (0..14).map(move |n| (held, first, n))))
        {
            let what = std::format!("{topology:?}: {positions} from {first} of {held}");
            let index = Indices {
                buffer: IndexBuffer {
                    address: 0,
                    size: 2 * held,
                },
                format: IndexFormat::U16,
                held,
                memory: &(),
                offset: 0,
            };
            let (within, noughts) = index.reach(&record(first, positions), topology);
            assert_eq!(within, positions.min(held.saturating_sub(first)), "{what}");
            let made = |positions| {
                (0..topology.primitives(positions)).map(|primitive| {
                    let (corners, used) = topology.corners(primitive);
                    corners.map(|at| at < within)[..used].to_vec()
                })
            };
            let (whole, given) = (made(positions), made(within + noughts));
            let drawn = given.len();
            assert!(whole.clone().take(drawn).eq(given), "{what}");
            let past = |corners: Vec<bool>| corners.into_iter().filter(|held| !held).count();
            assert!(whole.skip(drawn).all(|lacked| past(lacked) >= 2), "{what}");
        }
    }
}

/// A record within its buffer is drawn from it, one running past it from a
/// list of the indices held and noughts after them, and one of nothing held
/// draws nothing: each buffer stated where it is not the last.
#[test]
fn a_record_running_past_its_buffer_is_drawn_from_a_list_of_its_own() {
    let model = Model::new();
    let (domain, _) = model.domain(1 << 20).expect("a domain");
    let memory = model.carve(&domain, 64, DmaAccess::Read).expect("memory");
    let own = IndexBuffer {
        address: memory.address() + 8,
        size: 21,
    };
    // Its last five bytes are no whole index.
    let index = Indices {
        buffer: own,
        format: IndexFormat::U32,
        held: 5,
        memory: &memory,
        offset: 8,
    };
    let mut made = Vec::new();
    // What a list is made of is as long as 100 records.
    let mut asked = |list: IndexList<'_, ModelCarve>, attend: &mut Attend<'_>| {
        assert!(ptr::eq(list.memory, &raw const memory));
        attend(100)?;
        made.push((list.held, list.size));
        Ok(0x4000 * u32::try_from(made.len()).expect("few"))
    };
    let mut attended = 0;
    let records = [
        record(2, 3),
        record(3, 9),
        record(0, 3),
        record(0, 5),
        record(1, 5),
        record(5, 6),
        record(9, 6),
        record(4, 9),
    ];
    let packets = written(
        &[(filling([64, 64]), EVERY, &records)],
        Some(&index),
        &mut asked,
        &mut |records| {
            attended += records;
            Ok(())
        },
    )
    .unwrap_or_else(|loss| panic!("{loss:?}"));
    assert_eq!(made, [(20..28, 12), (12..28, 20)]);
    assert_eq!(
        attended,
        8 + 2 * 100,
        "each record, and the lists as they are made"
    );
    let list = |at, size| IndexBuffer { address: at, size };
    let from = |offset, count| {
        Packet::IndexedDraw(IndexedDraw {
            topology: Topology::Triangles,
            count,
            format: IndexFormat::U32,
            restart: false,
            offset,
        })
    };
    let drawn: Vec<Packet> = packets
        .into_iter()
        .filter(|packet| matches!(packet, Packet::IndexBuffer(_) | Packet::IndexedDraw(_)))
        .collect();
    assert_eq!(
        drawn,
        [
            own.into(),
            from(8, 3),
            list(0x4000, 12).into(),
            from(0, 3),
            own.into(),
            from(0, 3),
            from(0, 5),
            list(0x8000, 20).into(),
            from(0, 5),
        ]
    );
}

/// A constant read for a normalised target is held to its range, and for any
/// other is what the draw gave.
#[test]
fn a_blend_constant_is_held_to_the_range_reading_it() {
    for (given, held) in [(-1.0f32, 0.0f32), (0.25, 0.25), (3.0, 1.0)] {
        assert_eq!(blend_constant(given, true).to_bits(), held.to_bits());
        assert_eq!(blend_constant(given, false).to_bits(), given.to_bits());
    }
}
