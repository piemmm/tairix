//! Whether a pass's vertices may be shaded while one before it is still being
//! drawn: only where nothing they read is anything that drawing writes.

use alloc::sync::Arc;
use alloc::vec::Vec;

use tairix_spirv::Stages;

use super::{context, device, submit};
use crate::device_tests::{memory, over, Clock};
use crate::pass::tests::{aliased, attachment, plain_pipeline, sampled_set, storage_set, three};
use crate::render::tests::{
    bare, counting, counting_vertex, painting, passing, pipeline, plain, target, whole, Shape,
    FILLED, ONE_SAMPLE, VEC4,
};
use crate::{
    Aspects, BindSet, BindSetEntry, BindSetLayout, Buffer, BufferImageCopy, ClearValue,
    ColourAttachment, CommandBuffer, CompareOp, Context, DepthStencilAttachment, DepthStencilState,
    Draw, Drawer, Error, Extent3d, Format, ImageCopy, ImageRange, ImageSubresource, IndexFormat,
    Indices, Indirect, LayoutBinding, Load, Origin3d, Pass, PipelineLayout, RenderPipeline,
    Resource, Topology,
};

/// A pipeline of `stages` under `layout` into one 8-bit target.
fn drawn_by(context: &Context, layout: &PipelineLayout, stages: (&str, &str)) -> RenderPipeline {
    pipeline(
        context,
        layout,
        (stages.0, Some(stages.1)),
        &Shape {
            topology: Topology::Triangles,
            targets: &[plain(Format::Rgba8Unorm)],
            depth_stencil: None,
            multisample: ONE_SAMPLE,
            rasterization: FILLED,
            restart: false,
        },
    )
    .expect("a pipeline")
}

/// How a draw reads what it is given.
#[derive(Copy, Clone)]
enum Reads<'b> {
    Vertices,
    Indices(&'b Buffer),
    Records(&'b Buffer),
}

/// A draw of a test's pass: its pipeline, its set where its layout has one, its
/// vertices, and what else it reads.
#[derive(Copy, Clone)]
struct Case<'b> {
    pipeline: &'b RenderPipeline,
    set: Option<&'b BindSet>,
    vertices: &'b Buffer,
    reads: Reads<'b>,
}

fn record(drawer: &mut Drawer<'_>, case: Case<'_>) -> Result<(), Error> {
    let (viewport, scissor) = whole((8, 8));
    let bound = [(case.vertices, 0)];
    let sets: Vec<&BindSet> = case.set.into_iter().collect();
    let draw = Draw {
        pipeline: case.pipeline,
        sets: &sets,
        push_constants: &[],
        vertex_buffers: &bound,
        viewport,
        scissor,
        stencil_reference: 0,
        blend_constant: [0.0; 4],
    };
    match case.reads {
        Reads::Vertices => drawer.draw(&draw, 0..3, 0..1),
        Reads::Indices(buffer) => drawer.draw_indexed(
            &draw,
            &Indices {
                buffer,
                offset: 0,
                format: IndexFormat::U16,
            },
            (0..3, 0),
            0..1,
        ),
        Reads::Records(buffer) => drawer.draw_indirect(
            &draw,
            &Indirect {
                buffer,
                offset: 0,
                count: 1,
                stride: 0,
            },
        ),
    }
}

/// Everything a case is made of: the earlier pass's target with room past it in
/// its memory, the later's, buffers over and past the first, and one of each
/// pipeline a case needs under each layout.
struct Rig {
    context: Context,
    log: Arc<super::Log>,
}

impl Rig {
    fn new() -> Self {
        let (device, log) = device(&Arc::new(Clock::default()));
        Self {
            context: context(&device),
            log,
        }
    }

    /// Whether the draws of a pass of `later` into `into` may be shaded while a
    /// pass of `before` into `first` is drawn.
    fn beside(
        &self,
        (first, before): (ColourAttachment<'_>, &[Case<'_>]),
        (into, later): (ColourAttachment<'_>, &[Case<'_>]),
    ) -> bool {
        let (_, area) = whole((8, 8));
        let mut commands = self.context.command_buffer();
        for (colour, draws) in [(first, before), (into, later)] {
            let pass = Pass {
                colour: &[colour],
                depth_stencil: None,
                area,
            };
            commands
                .render_pass(&pass, |drawer| {
                    draws.iter().try_for_each(|&case| record(drawer, case))
                })
                .expect("recorded");
        }
        let _fence = submit(&self.context, &commands);
        let job = self.log.take().pop().expect("started");
        let run = job.commands();
        let answer = run.shades_beside((1, 0..later.len()), (run, 0, 0..before.len()));
        job.finish(Ok(()));
        answer
    }
}

#[test]
fn vertices_wait_for_a_pass_rendering_to_what_they_are_read_from() {
    let rig = Rig::new();
    let context = &rig.context;
    let layout = bare(context);
    let made = plain_pipeline(context, &layout, &[plain(Format::Rgba8Unorm)], None);
    let rendered = aliased(context, Format::Rgba8Unorm);
    let next = target(context, Format::Rgba8Unorm, (8, 8), 1);
    let (_held, apart) = three(context);
    let case = |vertices, reads| Case {
        pipeline: &made,
        set: None,
        vertices,
        reads,
    };
    let before = [case(&apart, Reads::Vertices)];
    for (what, later, may) in [
        ("nothing shared", case(&apart, Reads::Vertices), true),
        (
            "vertices over its target",
            case(&rendered.whole, Reads::Vertices),
            false,
        ),
        (
            "indices over it",
            case(&apart, Reads::Indices(&rendered.whole)),
            false,
        ),
        (
            "records over it",
            case(&apart, Reads::Records(&rendered.whole)),
            false,
        ),
        (
            "vertices past it in its memory",
            case(&rendered.past, Reads::Vertices),
            true,
        ),
        (
            "indices and records past it",
            case(&rendered.past, Reads::Indices(&rendered.past)),
            true,
        ),
    ] {
        let first = attachment(&rendered.view);
        let into = attachment(&next.view);
        assert_eq!(
            rig.beside((first, &before), (into, &[later])),
            may,
            "{what}"
        );
        // Read by any of its draws.
        let draws = [before[0], later, before[0]];
        assert_eq!(
            rig.beside((first, &before), (into, &draws)),
            may,
            "{what}, among others"
        );
    }
}

#[test]
fn vertices_wait_for_what_a_pass_resolves_into() {
    let rig = Rig::new();
    let context = &rig.context;
    let layout = bare(context);
    let samples = target(context, Format::Rgba8Unorm, (8, 8), 4);
    let averaged = aliased(context, Format::Rgba8Unorm);
    let next = target(context, Format::Rgba8Unorm, (8, 8), 1);
    let four = pipeline(
        context,
        &layout,
        (&passing(VEC4, ""), Some(&painting(""))),
        &Shape {
            topology: Topology::Triangles,
            targets: &[plain(Format::Rgba8Unorm)],
            depth_stencil: None,
            multisample: crate::Multisample {
                samples: 4,
                ..ONE_SAMPLE
            },
            rasterization: FILLED,
            restart: false,
        },
    )
    .expect("a pipeline of four samples");
    let one = plain_pipeline(context, &layout, &[plain(Format::Rgba8Unorm)], None);
    let (_held, apart) = three(context);
    let first = ColourAttachment {
        resolve: Some(&averaged.view),
        ..attachment(&samples.view)
    };
    let case = |pipeline, vertices| Case {
        pipeline,
        set: None,
        vertices,
        reads: Reads::Vertices,
    };
    for (vertices, may) in [(&averaged.whole, false), (&averaged.past, true)] {
        let later = [case(&one, vertices)];
        let into = attachment(&next.view);
        assert_eq!(
            rig.beside((first, &[case(&four, &apart)]), (into, &later)),
            may
        );
    }
}

#[test]
fn a_set_holds_vertices_back_only_through_what_the_vertex_stage_sees() {
    let rig = Rig::new();
    let context = &rig.context;
    let rendered = aliased(context, Format::Rgba8Unorm);
    let next = target(context, Format::Rgba8Unorm, (8, 8), 1);
    let (_held, apart) = three(context);
    let layout = bare(context);
    let first = plain_pipeline(context, &layout, &[plain(Format::Rgba8Unorm)], None);
    let before = [Case {
        pipeline: &first,
        set: None,
        vertices: &apart,
        reads: Reads::Vertices,
    }];
    let (aside, _aside, aside_layout) = storage_set(context, Stages::VERTEX, &rendered.past);
    let other = plain_pipeline(context, &aside_layout, &[plain(Format::Rgba8Unorm)], None);
    let another = Case {
        pipeline: &other,
        set: Some(&aside),
        ..before[0]
    };
    for (what, stages, bound, may) in [
        (
            "seen by both",
            Stages::VERTEX.with(Stages::FRAGMENT),
            &rendered.whole,
            false,
        ),
        (
            "seen by the vertex stage",
            Stages::VERTEX,
            &rendered.whole,
            false,
        ),
        (
            "seen by the fragment stage",
            Stages::FRAGMENT,
            &rendered.whole,
            true,
        ),
        ("past the target", Stages::VERTEX, &rendered.past, true),
    ] {
        let (set, _set_layout, layout) = storage_set(context, stages, bound);
        let made = plain_pipeline(context, &layout, &[plain(Format::Rgba8Unorm)], None);
        let later = Case {
            pipeline: &made,
            set: Some(&set),
            ..before[0]
        };
        for draws in [&[later][..], &[another, later, another]] {
            assert_eq!(
                rig.beside(
                    (attachment(&rendered.view), &before),
                    (attachment(&next.view), draws)
                ),
                may,
                "{what}, of {} draws",
                draws.len()
            );
        }
    }
}

/// A pass's depth is written as its colours are.
#[test]
fn vertices_wait_for_the_depth_a_pass_renders_to() {
    let rig = Rig::new();
    let context = &rig.context;
    let depth = aliased(context, Format::Depth32Float);
    let [first, next] = [(); 2].map(|()| target(context, Format::Rgba8Unorm, (8, 8), 1));
    let (_held, apart) = three(context);
    let layout = bare(context);
    let targets = [plain(Format::Rgba8Unorm)];
    let deep = plain_pipeline(
        context,
        &layout,
        &targets,
        Some(DepthStencilState {
            format: Format::Depth32Float,
            depth_compare: CompareOp::Less,
            depth_write: true,
            stencil: None,
        }),
    );
    let flat = plain_pipeline(context, &layout, &targets, None);
    let (_, area) = whole((8, 8));
    for (vertices, may) in [(&depth.whole, false), (&depth.past, true)] {
        let mut commands = context.command_buffer();
        for (colour, depth_stencil, pipeline, vertices) in [
            (&first.view, Some(&depth.view), &deep, &apart),
            (&next.view, None, &flat, vertices),
        ] {
            let pass = Pass {
                colour: &[attachment(colour)],
                depth_stencil: depth_stencil.map(|view| DepthStencilAttachment {
                    view,
                    depth_load: Load::Keep,
                    stencil_load: Load::Keep,
                }),
                area,
            };
            let case = Case {
                pipeline,
                set: None,
                vertices,
                reads: Reads::Vertices,
            };
            commands
                .render_pass(&pass, |drawer| record(drawer, case))
                .expect("recorded");
        }
        let _fence = submit(context, &commands);
        let job = rig.log.take().pop().expect("started");
        let run = job.commands();
        assert_eq!(run.shades_beside((1, 0..1), (run, 0, 0..1)), may);
        job.finish(Ok(()));
    }
}

/// Sets of many parts are judged as far as so many parts for a pass and each of
/// its draws go: past that its vertices wait, whatever the sets hold.
#[test]
fn vertices_wait_where_judging_what_they_read_would_take_long() {
    const PARTS: usize = 1024;
    let rig = Rig::new();
    let context = &rig.context;
    let [first, next] = [(); 2].map(|()| target(context, Format::Rgba8Unorm, (8, 8), 1));
    let (_held, apart) = three(context);
    let made = |stages, shades: (&str, &str)| {
        let binding = LayoutBinding {
            stages,
            count: u32::try_from(PARTS).expect("few"),
            ..crate::pipeline::tests::storage(0)
        };
        let of = context
            .create_bind_set_layout(&[binding])
            .expect("a layout");
        let layout = context
            .create_pipeline_layout(&[&of], crate::PushConstants::NONE)
            .expect("a layout");
        (drawn_by(context, &layout, shades), of)
    };
    let scattered = |of: &BindSetLayout| {
        let bytes = 32 * PARTS as u64;
        let held = memory(context, bytes);
        let buffer = over(context, &held, 0, bytes);
        let parts: Vec<Resource<'_>> = (0..PARTS as u64)
            .map(|at| Resource::Buffer {
                buffer: &buffer,
                offset: 32 * at,
                size: 16,
            })
            .collect();
        let entry = BindSetEntry {
            binding: 0,
            resources: &parts,
        };
        context.create_bind_set(of, &[entry]).expect("a set")
    };
    let (stores, into) = made(Stages::FRAGMENT, (&passing(VEC4, ""), &counting(false)));
    let (reads, from) = made(Stages::VERTEX, (&passing(VEC4, ""), &painting("")));
    let written = scattered(&into);
    let sets = [(); 2].map(|()| scattered(&from));
    let case = |pipeline, set| Case {
        pipeline,
        set: Some(set),
        vertices: &apart,
        reads: Reads::Vertices,
    };
    let before = [case(&stores, &written)];
    for (draws, differing, may) in [(4, true, true), (5, true, false), (64, false, true)] {
        let later: Vec<Case<'_>> = (0..draws)
            .map(|at| case(&reads, &sets[if differing { at % 2 } else { 0 }]))
            .collect();
        let into = (attachment(&first.view), attachment(&next.view));
        assert_eq!(
            rig.beside((into.0, &before), (into.1, &later)),
            may,
            "{draws} draws"
        );
    }
}

#[test]
fn vertices_wait_for_what_a_pass_s_stages_store() {
    let rig = Rig::new();
    let context = &rig.context;
    let [first, next] = [(); 2].map(|()| target(context, Format::Rgba8Unorm, (8, 8), 1));
    let (_held, apart) = three(context);
    let held = memory(context, 1024);
    let counted = over(context, &held, 0, 256);
    let past = over(context, &held, 512, 256);
    let (stored, _set_layout, layout) =
        storage_set(context, Stages::VERTEX.with(Stages::FRAGMENT), &counted);
    let (plain_stages, storing) = (
        (passing(VEC4, ""), painting("")),
        (passing(VEC4, ""), counting(false)),
    );
    let writes = drawn_by(context, &layout, (&storing.0, &storing.1));
    let only_binds = drawn_by(context, &layout, (&plain_stages.0, &plain_stages.1));
    let by_vertices = drawn_by(context, &layout, (&counting_vertex(), &plain_stages.1));
    let unbound = bare(context);
    let reads = plain_pipeline(context, &unbound, &[plain(Format::Rgba8Unorm)], None);
    let drawn = |pipeline| {
        [Case {
            pipeline,
            set: Some(&stored),
            vertices: &apart,
            reads: Reads::Vertices,
        }]
    };
    let reading = |vertices, reads_| {
        [Case {
            pipeline: &reads,
            set: None,
            vertices,
            reads: reads_,
        }]
    };
    let into = || (attachment(&first.view), attachment(&next.view));
    for (what, before, later, may) in [
        (
            "vertices stored",
            drawn(&writes),
            reading(&counted, Reads::Vertices),
            false,
        ),
        (
            "vertices its vertices store",
            drawn(&by_vertices),
            reading(&counted, Reads::Vertices),
            false,
        ),
        (
            "indices stored",
            drawn(&writes),
            reading(&apart, Reads::Indices(&counted)),
            false,
        ),
        (
            "vertices beside what is stored",
            drawn(&writes),
            reading(&past, Reads::Vertices),
            true,
        ),
        (
            "a binding no stage stores to",
            drawn(&only_binds),
            reading(&counted, Reads::Vertices),
            true,
        ),
    ] {
        let (first, next) = into();
        assert_eq!(rig.beside((first, &before), (next, &later)), may, "{what}");
    }
    // A set the later pass's vertex stage sees, over what the first stores.
    for (stages, may) in [(Stages::VERTEX, false), (Stages::FRAGMENT, true)] {
        let (seen, _set_layout, layout) = storage_set(context, stages, &counted);
        let made = drawn_by(context, &layout, (&plain_stages.0, &plain_stages.1));
        let later = [Case {
            pipeline: &made,
            set: Some(&seen),
            vertices: &apart,
            reads: Reads::Vertices,
        }];
        let (first, next) = into();
        assert_eq!(rig.beside((first, &drawn(&writes)), (next, &later)), may);
    }
}

#[test]
fn vertices_that_store_are_never_shaded_beside_a_pass() {
    let rig = Rig::new();
    let context = &rig.context;
    let [first, next] = [(); 2].map(|()| target(context, Format::Rgba8Unorm, (8, 8), 1));
    let (_held, apart) = three(context);
    let (_counts, counted) = crate::device_tests::buffer(context, 256);
    let (set, _set_layout, layout) = storage_set(context, Stages::VERTEX, &counted);
    let made = drawn_by(context, &layout, (&counting_vertex(), &painting("")));
    let unbound = bare(context);
    let reads = plain_pipeline(context, &unbound, &[plain(Format::Rgba8Unorm)], None);
    let before = [Case {
        pipeline: &reads,
        set: None,
        vertices: &apart,
        reads: Reads::Vertices,
    }];
    let later = [Case {
        pipeline: &made,
        set: Some(&set),
        ..before[0]
    }];
    let into = (attachment(&first.view), attachment(&next.view));
    assert!(!rig.beside((into.0, &before), (into.1, &later)));
}

/// Moves recorded after each other: a copy to or from an image, or its clear.
type Moves<'a> = &'a dyn Fn(&mut CommandBuffer) -> Result<(), Error>;

/// Each pass of `cases` may be shaded beside what `moves` records where it is said
/// to, and what `moves` records beside the pass, or beside itself, always.
fn moves_hold_back(rig: &Rig, moves: Moves<'_>, cases: &[(&str, Case<'_>, bool)]) {
    let context = &rig.context;
    let next = target(context, Format::Rgba8Unorm, (8, 8), 1);
    let pass = Pass {
        colour: &[attachment(&next.view)],
        depth_stencil: None,
        area: whole((8, 8)).1,
    };
    for &(what, later, may) in cases {
        let mut commands = context.command_buffer();
        moves(&mut commands).expect("recorded");
        commands
            .render_pass(&pass, |drawer| record(drawer, later))
            .expect("recorded");
        moves(&mut commands).expect("recorded");
        let _fence = submit(context, &commands);
        let job = rig.log.take().pop().expect("started");
        let run = job.commands();
        assert_eq!(run.shades_beside((1, 0..1), (run, 0, 0..0)), may, "{what}");
        for (before, drawn) in [(0, 0..0), (1, 0..1)] {
            assert!(run.shades_beside((2, 0..0), (run, before, drawn)), "{what}");
        }
        job.finish(Ok(()));
    }
}

/// All of an 8 by 8 image of words between it and a buffer.
const ROWS: BufferImageCopy = BufferImageCopy {
    buffer_offset: 0,
    bytes_per_row: 32,
    rows_per_image: 8,
    image: ALL,
    origin: Origin3d { x: 0, y: 0, z: 0 },
    extent: EXTENT,
};

const ALL: ImageSubresource = ImageSubresource {
    aspect: Aspects::COLOR,
    level: 0,
    base_layer: 0,
    layers: 1,
};

const EXTENT: Extent3d = Extent3d {
    width: 8,
    height: 8,
    depth: 1,
};

/// The cases of draws reading what a move writes, and what lies before and past it
/// and apart: their vertices, indices and records, and sets over it their vertices
/// or fragments see.
fn reading_over<'b>(
    unbound: &'b RenderPipeline,
    [over, before, past, apart]: [&'b Buffer; 4],
    sets: &'b [(RenderPipeline, BindSet, BindSetLayout); 2],
) -> [(&'static str, Case<'b>, bool); 7] {
    let reading = |vertices, reads| Case {
        pipeline: unbound,
        set: None,
        vertices,
        reads,
    };
    let bound = |(made, set, _): &'b (RenderPipeline, BindSet, BindSetLayout)| Case {
        pipeline: made,
        set: Some(set),
        vertices: apart,
        reads: Reads::Vertices,
    };
    [
        ("vertices", reading(over, Reads::Vertices), false),
        ("indices", reading(apart, Reads::Indices(over)), false),
        ("records", reading(apart, Reads::Records(over)), false),
        ("a set its vertices see", bound(&sets[0]), false),
        ("a set its fragments see", bound(&sets[1]), true),
        ("vertices before it", reading(before, Reads::Vertices), true),
        ("vertices past it", reading(past, Reads::Vertices), true),
    ]
}

/// A copy out of an image holds back what is read from anywhere in the buffer it
/// lands in, and shades nothing itself.
#[test]
fn vertices_wait_for_a_copy_out_into_what_they_are_read_from() {
    let rig = Rig::new();
    let context = &rig.context;
    let from = target(context, Format::Rgba8Unorm, (8, 8), 1);
    let (_held, apart) = three(context);
    let held = memory(context, 1536);
    let [before, into, past] = [0, 512, 1024].map(|offset| over(context, &held, offset, 512));
    // Past what the copy fills of it.
    let last = over(context, &held, 768, 256);
    let stages = (passing(VEC4, ""), painting(""));
    let unbound = drawn_by(context, &bare(context), (&stages.0, &stages.1));
    let sets = [Stages::VERTEX, Stages::FRAGMENT].map(|seen| {
        let (set, set_layout, layout) = storage_set(context, seen, &last);
        let made = drawn_by(context, &layout, (&stages.0, &stages.1));
        (made, set, set_layout)
    });
    moves_hold_back(
        &rig,
        &|commands| commands.copy_image_to_buffer(&from.image, &into, &[ROWS]),
        &reading_over(&unbound, [&last, &before, &past, &apart], &sets),
    );
}

/// A copy into an image, of a buffer or another image, and a clear of it hold back
/// what is read from anywhere it lies, and shade nothing themselves.
#[test]
fn vertices_wait_for_what_moves_into_the_image_they_are_read_from() {
    let rig = Rig::new();
    let context = &rig.context;
    let into = aliased(context, Format::Rgba8Unorm);
    let from = target(context, Format::Rgba8Unorm, (8, 8), 1);
    let (_held, apart) = three(context);
    let (_rows, rows) = crate::device_tests::buffer(context, 256);
    let stages = (passing(VEC4, ""), painting(""));
    let unbound = drawn_by(context, &bare(context), (&stages.0, &stages.1));
    let sets = [Stages::VERTEX, Stages::FRAGMENT].map(|seen| {
        let (set, set_layout, layout) = sampled_set(context, seen, &into.view);
        let made = drawn_by(context, &layout, (&stages.0, &stages.1));
        (made, set, set_layout)
    });
    let read = [&into.last, &into.before, &into.past, &apart];
    let cases = reading_over(&unbound, read, &sets);
    let across = ImageCopy {
        src: ALL,
        src_origin: Origin3d::default(),
        dst: ALL,
        dst_origin: Origin3d::default(),
        extent: EXTENT,
    };
    let range = ImageRange {
        aspects: Aspects::COLOR,
        base_level: 0,
        levels: 1,
        base_layer: 0,
        layers: 1,
    };
    let moves: [Moves<'_>; 3] = [
        &|commands| commands.copy_buffer_to_image(&rows, &into.image, &[ROWS]),
        &|commands| commands.copy_image(&from.image, &into.image, &[across]),
        &|commands| commands.clear_image(&into.image, ClearValue::Float([0.5; 4]), &[range]),
    ];
    for moves in moves {
        moves_hold_back(&rig, moves, &cases);
    }
}

/// More storing sets than are judged hold the next pass back, whatever they
/// reach, so judging costs no more however many a pass binds.
#[test]
fn a_pass_storing_through_more_sets_than_are_judged_holds_vertices_back() {
    let rig = Rig::new();
    let context = &rig.context;
    let [first, next] = [(); 2].map(|()| target(context, Format::Rgba8Unorm, (8, 8), 1));
    let (_held, apart) = three(context);
    let (_counts, counted) = crate::device_tests::buffer(context, 256);
    let (_, set_layout, layout) = storage_set(context, Stages::FRAGMENT, &counted);
    let sets: Vec<BindSet> = (0..=crate::pass::MAX_STORING_SETS)
        .map(|_| {
            let entry = crate::BindSetEntry {
                binding: 0,
                resources: &[crate::Resource::Buffer {
                    buffer: &counted,
                    offset: 0,
                    size: 16,
                }],
            };
            context
                .create_bind_set(&set_layout, &[entry])
                .expect("a set")
        })
        .collect();
    let stores = drawn_by(context, &layout, (&passing(VEC4, ""), &counting(false)));
    let unbound = bare(context);
    let reads = plain_pipeline(context, &unbound, &[plain(Format::Rgba8Unorm)], None);
    let later = [Case {
        pipeline: &reads,
        set: None,
        vertices: &apart,
        reads: Reads::Vertices,
    }];
    for (count, may) in [(sets.len() - 1, true), (sets.len(), false)] {
        let before: Vec<Case<'_>> = sets[..count]
            .iter()
            .map(|set| Case {
                pipeline: &stores,
                set: Some(set),
                ..later[0]
            })
            .collect();
        let into = (attachment(&first.view), attachment(&next.view));
        assert_eq!(
            rig.beside((into.0, &before), (into.1, &later)),
            may,
            "{count} sets"
        );
    }
}

/// Parts of one pass are judged as two passes are, and a command that is no
/// pass, or draws a pass has not, hold vertices back.
#[test]
fn parts_of_a_pass_are_judged_and_what_is_no_pass_holds_vertices_back() {
    let rig = Rig::new();
    let context = &rig.context;
    let into = target(context, Format::Rgba8Unorm, (8, 8), 1);
    let (_held, apart) = three(context);
    let (_counts, counted) = crate::device_tests::buffer(context, 256);
    let (set, _set_layout, layout) = storage_set(context, Stages::FRAGMENT, &counted);
    let stores = drawn_by(context, &layout, (&passing(VEC4, ""), &counting(false)));
    let unbound = bare(context);
    let reads = plain_pipeline(context, &unbound, &[plain(Format::Rgba8Unorm)], None);
    let reading = |vertices| Case {
        pipeline: &reads,
        set: None,
        vertices,
        reads: Reads::Vertices,
    };
    let storing = Case {
        pipeline: &stores,
        set: Some(&set),
        vertices: &apart,
        reads: Reads::Vertices,
    };
    let (_, area) = whole((8, 8));
    let mut commands = context.command_buffer();
    let pass = Pass {
        colour: &[ColourAttachment {
            load: Load::Keep,
            ..attachment(&into.view)
        }],
        depth_stencil: None,
        area,
    };
    commands
        .render_pass(&pass, |drawer| {
            [storing, reading(&apart), reading(&counted)]
                .into_iter()
                .try_for_each(|case| record(drawer, case))
        })
        .expect("recorded");
    commands.fill_buffer(&counted, 0, 16, 1).expect("recorded");
    let _fence = submit(context, &commands);
    let job = rig.log.take().pop().expect("started");
    let run = job.commands();
    let after = |shaded, drawn| run.shades_beside((0, shaded), (run, 0, drawn));
    assert!(after(1..2, 0..1), "its vertices lie apart");
    assert!(!after(1..3, 0..1), "one reads what the first draw stores");
    assert!(after(2..3, 1..2), "and what no draw being drawn does");
    assert!(!after(3..4, 0..1), "it has no fourth draw");
    assert!(!run.shades_beside((0, 0..1), (run, 1, 0..0)), "a fill");
    assert!(!run.shades_beside((1, 0..0), (run, 0, 0..1)), "a fill");
    job.finish(Ok(()));
}
