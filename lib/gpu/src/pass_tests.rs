//! A pass and its draws checked whole as a submission carries them: every
//! attachment of one extent and sample count, made for its use and named
//! once, its area within them, each resolve from four samples to one, each
//! draw's buffers, viewport and bindings as its pipeline needs, and nothing a
//! draw binds overlapping what the pass writes.

use crate::device::as_software;
use tairix_spirv::{Access, Component, ImageShape, Stages};

use crate::device_tests::{context, queue, submit};
use crate::render::tests::{
    bare, corners, floats, painting, passing, pipeline, plain, rendering, target, unkept, whole,
    Shape, Target, FILLED, ONE_SAMPLE, VEC4,
};
use crate::{
    BindSetLayout, ClearValue, ColourAttachment, ColourTarget, CommandBuffer, CompareOp, Context,
    DepthStencilAttachment, DepthStencilState, Draw, Drawer, Error, Format, IndexFormat, Indices,
    Indirect, Load, Pass, PipelineLayout, Rect, RenderPipeline, Topology, Viewport,
};

/// A pipeline of the plain stages under `layout`, its depth state `depth`.
pub(crate) fn plain_pipeline(
    context: &Context,
    layout: &PipelineLayout,
    targets: &[ColourTarget],
    depth: Option<DepthStencilState>,
) -> RenderPipeline {
    pipeline(
        context,
        layout,
        (&passing(VEC4, ""), Some(&painting(""))),
        &Shape {
            topology: Topology::Triangles,
            targets,
            depth_stencil: depth,
            multisample: ONE_SAMPLE,
            rasterization: FILLED,
            restart: false,
        },
    )
    .expect("a pipeline")
}

/// A colour attachment of `view`, cleared and kept.
pub(crate) fn attachment(view: &crate::ImageView) -> ColourAttachment<'_> {
    ColourAttachment {
        view,
        resolve: None,
        load: Load::Clear(ClearValue::Float([0.0; 4])),
    }
}

/// The command a submission of `commands` is refused at, and why.
fn refusal(context: &Context, commands: &CommandBuffer) -> Result<(), (Option<usize>, Error)> {
    submit(&queue(context), commands)
        .map(|_| ())
        .map_err(|refused| (refused.command, refused.error))
}

/// A buffer of three vertices of eight floats.
pub(crate) fn three(context: &Context) -> (crate::Allocation, crate::Buffer) {
    floats(context, &corners(&[([0.0; 4], [0.0; 4]); 3]))
}

#[test]
fn a_pass_whose_attachments_or_area_disagree_is_refused_at_the_pass() {
    let device = rendering();
    let context = context(&device);
    let layout = bare(&context);
    let targets = [plain(Format::Rgba8Unorm)];
    let pipeline = plain_pipeline(&context, &layout, &targets, None);
    let (_held, buffer) = three(&context);
    let small = target(&context, Format::Rgba8Unorm, (8, 8), 1);
    let large = target(&context, Format::Rgba8Unorm, (16, 8), 1);
    let (viewport, scissor) = whole((8, 8));
    let draw = Draw {
        pipeline: &pipeline,
        sets: &[],
        push_constants: &[],
        vertex_buffers: &[(&buffer, 0)],
        viewport,
        scissor,
        stencil_reference: 0,
        blend_constant: [0.0; 4],
    };
    let passes: [(&str, Error, &[ColourAttachment<'_>], Rect); 5] = [
        (
            "attachments of two extents",
            Error::Shape,
            &[attachment(&small.view), attachment(&large.view)],
            scissor,
        ),
        (
            "one attachment twice",
            Error::Overlap,
            &[attachment(&small.view), attachment(&small.view)],
            scissor,
        ),
        (
            "an area of nothing",
            Error::Empty,
            &[attachment(&small.view)],
            Rect {
                width: 0,
                ..scissor
            },
        ),
        (
            "an area past its attachments",
            Error::OutOfRange,
            &[attachment(&small.view)],
            Rect { x: 4, ..scissor },
        ),
        ("no attachment", Error::Empty, &[], scissor),
    ];
    for (what, error, colour, area) in passes {
        let mut commands = context.command_buffer();
        commands
            .render_pass(
                &Pass {
                    colour,
                    depth_stencil: None,
                    area,
                },
                |drawer| drawer.draw(&draw, 0..3, 0..1),
            )
            .expect("recorded");
        assert_eq!(
            refusal(&context, &commands),
            Err((Some(0), error)),
            "{what}"
        );
    }
    let four = target(&context, Format::Rgba8Unorm, (8, 8), 4);
    for (what, error, from, into) in [
        ("a resolve from one sample", Error::Samples, &small, &large),
        ("a resolve into another extent", Error::Shape, &four, &large),
    ] {
        let resolving = [ColourAttachment {
            resolve: Some(&into.view),
            ..attachment(&from.view)
        }];
        let mut commands = context.command_buffer();
        commands
            .render_pass(
                &Pass {
                    colour: &resolving,
                    depth_stencil: None,
                    area: scissor,
                },
                |_| Ok(()),
            )
            .expect("recorded");
        assert_eq!(
            refusal(&context, &commands),
            Err((Some(0), error)),
            "{what}"
        );
    }
}

#[test]
fn a_draw_its_pipeline_could_not_run_is_refused_at_the_draw() {
    let device = rendering();
    let context = context(&device);
    let layout = bare(&context);
    let targets = [plain(Format::Rgba8Unorm)];
    let pipeline = plain_pipeline(&context, &layout, &targets, None);
    let (_held, buffer) = three(&context);
    let small = target(&context, Format::Rgba8Unorm, (8, 8), 1);
    let (viewport, scissor) = whole((8, 8));
    let draw = Draw {
        pipeline: &pipeline,
        sets: &[],
        push_constants: &[],
        vertex_buffers: &[(&buffer, 0)],
        viewport,
        scissor,
        stencil_reference: 0,
        blend_constant: [0.0; 4],
    };
    let far = Viewport {
        x: 1.0e9,
        ..viewport
    };
    let record = |commands: &mut CommandBuffer,
                  body: &dyn Fn(&mut Drawer<'_>) -> Result<(), Error>| {
        commands
            .render_pass(
                &Pass {
                    colour: &[attachment(&small.view)],
                    depth_stencil: None,
                    area: scissor,
                },
                |drawer| body(drawer),
            )
            .expect("recorded");
    };
    let draws: [(&str, Error, Draw<'_>); 3] = [
        (
            "a viewport past the device's bounds",
            Error::OutOfRange,
            Draw {
                viewport: far,
                ..draw
            },
        ),
        (
            "vertex buffers its pipeline does not read",
            Error::Bindings,
            Draw {
                vertex_buffers: &[],
                ..draw
            },
        ),
        (
            "vertices bound off their attributes' alignment",
            Error::Misaligned,
            Draw {
                vertex_buffers: &[(&buffer, 2)],
                ..draw
            },
        ),
    ];
    for (what, error, draw) in draws {
        let mut commands = context.command_buffer();
        record(&mut commands, &|drawer| drawer.draw(&draw, 0..3, 0..1));
        assert_eq!(
            refusal(&context, &commands),
            Err((Some(1), error)),
            "{what}"
        );
    }
    let mut commands = context.command_buffer();
    let indices = Indices {
        buffer: &buffer,
        offset: 1,
        format: IndexFormat::U16,
    };
    record(&mut commands, &|drawer| {
        drawer.draw_indexed(&draw, &indices, (0..3, 0), 0..1)
    });
    assert_eq!(
        refusal(&context, &commands),
        Err((Some(1), Error::Misaligned)),
        "indices off their size"
    );
}

/// A draw given its counts makes no more vertices at once than its device
/// does, and reads no index past those it is given.
#[test]
fn a_draw_past_its_device_or_its_indices_is_refused() {
    let device = crate::binding::tests::device_stating(|info| {
        info.limits.max_draw_index = 5;
    });
    let context = context(&device);
    let layout = bare(&context);
    let targets = [plain(Format::Rgba8Unorm)];
    let pipeline = plain_pipeline(&context, &layout, &targets, None);
    let (_held, vertices) = floats(&context, &corners(&[([0.0; 4], [0.0; 4]); 6]));
    let small = target(&context, Format::Rgba8Unorm, (8, 8), 1);
    let (viewport, scissor) = whole((8, 8));
    let draw = Draw {
        pipeline: &pipeline,
        sets: &[],
        push_constants: &[],
        vertex_buffers: &[(&vertices, 0)],
        viewport,
        scissor,
        stencil_reference: 0,
        blend_constant: [0.0; 4],
    };
    let verdict = |range: core::ops::Range<u32>, from: Option<(u64, IndexFormat)>| {
        let mut commands = context.command_buffer();
        let pass = Pass {
            colour: &[attachment(&small.view)],
            depth_stencil: None,
            area: scissor,
        };
        commands
            .render_pass(&pass, |drawer| match from {
                Some((offset, format)) => {
                    let buffer = &vertices;
                    let indices = Indices {
                        buffer,
                        offset,
                        format,
                    };
                    drawer.draw_indexed(&draw, &indices, (range, 0), 0..0)
                }
                None => drawer.draw(&draw, range, 0..0),
            })
            .expect("recorded");
        refusal(&context, &commands)
    };
    assert_eq!(verdict(0..6, None), Ok(()));
    assert_eq!(verdict(0..7, None), Err((Some(1), Error::TooLarge)));

    let past = Err((Some(1), Error::OutOfRange));
    let bytes = 6 * 8 * 4;
    for (offset, format, held) in [
        (0, IndexFormat::U32, bytes / 4),
        (8, IndexFormat::U32, bytes / 4 - 2),
        (2, IndexFormat::U16, bytes / 2 - 1),
    ] {
        let from = Some((offset, format));
        assert_eq!(verdict(0..held, from), Ok(()), "{from:?}: every one");
        assert_eq!(verdict(held..held, from), Ok(()), "{from:?}: none");
        assert_eq!(verdict(held - 1..held + 1, from), past, "{from:?}");
        assert_eq!(verdict(held + 1..held + 1, from), past, "{from:?}");
        assert_eq!(verdict(u32::MAX - 1..u32::MAX, from), past, "{from:?}");
    }
}

/// A viewport's pixels are those whose point lies within it, its left and top
/// edges its own, however it is turned, and none left of or above the frame.
#[test]
fn a_viewport_s_pixels_are_those_whose_point_lies_within_it() {
    let of = |[x, y, width, height]: [f32; 4], into| {
        let viewport = Viewport {
            x,
            y,
            width,
            height,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        let Rect {
            x,
            y,
            width,
            height,
        } = viewport.pixels(into);
        [x, y, width, height]
    };
    let middle = [0.5; 2];
    assert_eq!(of([2.0, 3.0, 10.0, 5.0], middle), [2, 3, 10, 5]);
    assert_eq!(of([2.5, 3.5, 1.0, 1.0], middle), [2, 3, 1, 1]);
    assert_eq!(of([2.75, 3.25, 1.0, 1.0], middle), [3, 3, 1, 1]);
    assert_eq!(of([2.0, 3.0, 0.25, 0.25], middle), [2, 3, 0, 0]);
    assert_eq!(of([2.0, 3.0, 0.25, 0.25], [0.0; 2]), [2, 3, 1, 1]);
    assert_eq!(of([-4.0, -4.0, 6.0, 3.0], middle), [0, 0, 2, 0]);
    assert_eq!(of([2.0, 8.0, 4.0, -5.0], middle), [2, 3, 4, 5]);
}

/// A pass over an 8 × 8 target of one draw of three vertices, by the plain
/// pipeline, to record indirect draws into.
struct IndirectRig {
    pipeline: RenderPipeline,
    target: Target,
    vertices: (crate::Allocation, crate::Buffer),
}

impl IndirectRig {
    fn new(context: &Context) -> Self {
        let layout = bare(context);
        let targets = [plain(Format::Rgba8Unorm)];
        Self {
            pipeline: plain_pipeline(context, &layout, &targets, None),
            target: target(context, Format::Rgba8Unorm, (8, 8), 1),
            vertices: three(context),
        }
    }

    /// One pass drawing `records` — indexed, by the rig's vertices as
    /// sixteen-bit indices, where `indexed` — recorded.
    fn record(&self, context: &Context, indexed: bool, records: &Indirect<'_>) -> CommandBuffer {
        let (viewport, scissor) = whole((8, 8));
        let vertex_buffers = [(&self.vertices.1, 0)];
        let draw = Draw {
            pipeline: &self.pipeline,
            sets: &[],
            push_constants: &[],
            vertex_buffers: &vertex_buffers,
            viewport,
            scissor,
            stencil_reference: 0,
            blend_constant: [0.0; 4],
        };
        let indices = Indices {
            buffer: &self.vertices.1,
            offset: 0,
            format: IndexFormat::U16,
        };
        let mut commands = context.command_buffer();
        commands
            .render_pass(
                &Pass {
                    colour: &[attachment(&self.target.view)],
                    depth_stencil: None,
                    area: scissor,
                },
                |drawer| {
                    if indexed {
                        drawer.draw_indexed_indirect(&draw, &indices, records)
                    } else {
                        drawer.draw_indirect(&draw, records)
                    }
                },
            )
            .expect("recorded");
        commands
    }

    /// Where a submission of [`Self::record`]'s pass is refused.
    fn verdict(
        &self,
        context: &Context,
        indexed: bool,
        records: &Indirect<'_>,
    ) -> Result<(), (Option<usize>, Error)> {
        refusal(context, &self.record(context, indexed, records))
    }
}

#[test]
fn an_indirect_draw_s_records_are_checked_whole_at_the_draw() {
    let device = rendering();
    let context = context(&device);
    let rig = IndirectRig::new(&context);
    let memory = crate::device_tests::memory(&context, 64);
    let records = crate::device_tests::over(&context, &memory, 0, 48);
    let unread = context
        .create_buffer(
            &memory,
            &crate::BufferDesc {
                offset: 0,
                size: 48,
                usage: crate::BufferUsage::ALL.without(crate::BufferUsage::INDIRECT),
            },
        )
        .expect("a buffer");
    let read = |buffer, offset, count, stride| Indirect {
        buffer,
        offset,
        count,
        stride,
    };
    assert_eq!(
        rig.verdict(&context, false, &read(&unread, 0, 1, 16)),
        Err((Some(1), Error::Usage)),
        "a buffer not made for indirect use"
    );
    let (misaligned, past) = (Some(Error::Misaligned), Some(Error::OutOfRange));
    let cases = [
        ("an offset off a word", false, 2, 1, 16, misaligned),
        (
            "records a stride off a word apart",
            false,
            0,
            2,
            18,
            misaligned,
        ),
        ("records closer than a record", false, 0, 2, 12, past),
        (
            "indexed records a draw's record apart",
            true,
            0,
            2,
            16,
            past,
        ),
        ("a record past the buffer", false, 36, 1, 16, past),
        ("records to the buffer's end", false, 0, 3, 16, None),
        ("the last of several past it", false, 4, 3, 16, past),
        ("indexed records to its end", true, 0, 2, 28, None),
        ("the last indexed record past it", true, 4, 2, 28, past),
        ("no records, at the buffer's end", false, 48, 0, 0, None),
        ("no records, past its end", false, 52, 0, 0, past),
        ("one record, its stride unread", false, 32, 1, 3, None),
        (
            "past every count a buffer holds",
            false,
            0,
            u32::MAX,
            u32::MAX - 3,
            past,
        ),
    ];
    for (what, indexed, offset, count, stride, refused) in cases {
        let expected = refused.map_or(Ok(()), |error| Err((Some(1), error)));
        let records = read(&records, offset, count, stride);
        assert_eq!(rig.verdict(&context, indexed, &records), expected, "{what}");
    }
}

#[test]
fn records_in_a_buffer_dropped_since_they_were_recorded_are_refused() {
    let device = rendering();
    let context = context(&device);
    let rig = IndirectRig::new(&context);
    let memory = crate::device_tests::memory(&context, 64);
    let commands = {
        let gone = crate::device_tests::over(&context, &memory, 0, 48);
        let records = Indirect {
            buffer: &gone,
            offset: 0,
            count: 1,
            stride: 0,
        };
        rig.record(&context, false, &records)
    };
    assert_eq!(refusal(&context, &commands), Err((Some(1), Error::Stale)));
}

#[test]
fn an_indirect_draw_of_more_records_than_its_device_reads_is_refused() {
    let device = crate::binding::tests::device_stating(|info| {
        info.limits.max_draw_indirect_count = 1;
    });
    let context = context(&device);
    let rig = IndirectRig::new(&context);
    let (_memory, records) = crate::device_tests::buffer(&context, 64);
    for (count, expected) in [(1, Ok(())), (2, Err((Some(1), Error::TooLarge)))] {
        let records = Indirect {
            buffer: &records,
            offset: 0,
            count,
            stride: 16,
        };
        assert_eq!(
            rig.verdict(&context, false, &records),
            expected,
            "{count} records"
        );
    }
}

/// A layout of one sampled image of `sample` that `stages` read.
fn sampling(
    context: &Context,
    stages: Stages,
    sample: crate::SampleType,
) -> (BindSetLayout, PipelineLayout) {
    let set_layout = context
        .create_bind_set_layout(&[crate::LayoutBinding {
            binding: 0,
            kind: crate::DescriptorType::SampledImage(
                ImageShape {
                    dim: tairix_spirv::enumerant::Dim::DIM_2D,
                    arrayed: false,
                    multisampled: false,
                    component: Component::Float,
                    format: tairix_spirv::enumerant::ImageFormat::UNKNOWN,
                },
                sample,
            ),
            count: 1,
            access: Access::READ,
            stages,
        }])
        .expect("a layout");
    let layout = context
        .create_pipeline_layout(&[&set_layout], crate::PushConstants::NONE)
        .expect("a layout");
    (set_layout, layout)
}

/// Submit a pass drawing with `pipeline`, `sampled` bound, into `colour`
/// and, where given, `depth`, each loaded as it was.
fn draw_sampling(
    context: &Context,
    (pipeline, set_layout): (&RenderPipeline, &BindSetLayout),
    (colour, depth, sampled): (&Target, Option<&Target>, &Target),
) -> Result<(), (Option<usize>, Error)> {
    let set = context
        .create_bind_set(
            set_layout,
            &[crate::BindSetEntry {
                binding: 0,
                resources: &[crate::Resource::Image(&sampled.view)],
            }],
        )
        .expect("a set");
    let (_held, buffer) = three(context);
    let (viewport, scissor) = whole((8, 8));
    let mut commands = context.command_buffer();
    commands
        .render_pass(
            &Pass {
                colour: &[ColourAttachment {
                    load: Load::Keep,
                    ..attachment(&colour.view)
                }],
                depth_stencil: depth.map(|depth| DepthStencilAttachment {
                    view: &depth.view,
                    depth_load: Load::Keep,
                    stencil_load: Load::Keep,
                }),
                area: scissor,
            },
            |drawer| {
                drawer.draw(
                    &Draw {
                        pipeline,
                        sets: &[&set],
                        push_constants: &[],
                        vertex_buffers: &[(&buffer, 0)],
                        viewport,
                        scissor,
                        stencil_reference: 0,
                        blend_constant: [0.0; 4],
                    },
                    0..3,
                    0..1,
                )
            },
        )
        .expect("recorded");
    refusal(context, &commands)
}

#[test]
fn a_draw_binding_what_its_pass_writes_is_refused() {
    let device = rendering();
    let context = context(&device);
    let (set_layout, layout) = sampling(
        &context,
        Stages::FRAGMENT,
        crate::SampleType::UnfilterableFloat,
    );
    let targets = [plain(Format::Rgba8Unorm)];
    let pipeline = plain_pipeline(&context, &layout, &targets, None);
    let colour = target(&context, Format::Rgba8Unorm, (8, 8), 1);
    let other = target(&context, Format::Rgba8Unorm, (8, 8), 1);
    assert_eq!(
        draw_sampling(&context, (&pipeline, &set_layout), (&colour, None, &colour)),
        Err((Some(1), Error::Overlap))
    );
    draw_sampling(&context, (&pipeline, &set_layout), (&colour, None, &other))
        .expect("another image may be sampled");
}

#[test]
fn a_depth_attachment_only_tested_may_be_sampled_and_one_written_may_not() {
    let device = rendering();
    let context = context(&device);
    let (set_layout, layout) = sampling(
        &context,
        Stages::FRAGMENT,
        crate::SampleType::UnfilterableDepth,
    );
    let targets = [plain(Format::Rgba8Unorm)];
    let colour = target(&context, Format::Rgba8Unorm, (8, 8), 1);
    let depth = target(&context, Format::Depth32Float, (8, 8), 1);
    for (write, refused) in [(false, false), (true, true)] {
        let state = DepthStencilState {
            format: Format::Depth32Float,
            depth_compare: CompareOp::Less,
            depth_write: write,
            stencil: None,
        };
        let pipeline = plain_pipeline(&context, &layout, &targets, Some(state));
        let drawn = draw_sampling(
            &context,
            (&pipeline, &set_layout),
            (&colour, Some(&depth), &depth),
        );
        let expected = if refused {
            Err((Some(1), Error::Overlap))
        } else {
            Ok(())
        };
        assert_eq!(drawn, expected, "depth written: {write}");
    }
}

#[test]
fn an_image_no_pass_keeps_is_of_no_use_but_a_pass_s() {
    let device = rendering();
    let context = context(&device);
    let kept = target(&context, Format::Rgba8Unorm, (8, 8), 1);
    let transient = crate::ImageUsage::TRANSIENT;
    let rendered = crate::ImageUsage::COLOR_ATTACHMENT;
    let answered = |usage| {
        let desc = crate::ImageDesc {
            usage,
            ..*kept.image.desc()
        };
        context.image_requirements(&desc).map(drop)
    };
    assert_eq!(answered(transient.with(rendered)), Ok(()));
    assert_eq!(answered(transient), Err(Error::Usage));
    for other in [
        crate::ImageUsage::TRANSFER_SRC,
        crate::ImageUsage::TRANSFER_DST,
        crate::ImageUsage::SAMPLED,
        crate::ImageUsage::STORAGE,
    ] {
        for uses in [other, other.with(rendered)] {
            assert_eq!(
                answered(transient.with(uses)),
                Err(Error::Usage),
                "{uses:?}"
            );
        }
    }
}

#[test]
fn a_pass_keeps_nothing_of_an_image_no_pass_keeps() {
    let device = rendering();
    let context = context(&device);
    let unkept = |format, samples| unkept(&context, format, (8, 8), samples).view;
    let colour = unkept(Format::Rgba8Unorm, 1);
    let sampled = unkept(Format::Rgba8Unorm, 4);
    let kept = target(&context, Format::Rgba8Unorm, (8, 8), 4).view;
    let depth = unkept(Format::Depth32Float, 1);
    let both = unkept(Format::Depth32FloatStencil8, 1);
    let grey = Load::Clear(ClearValue::Float([0.5; 4]));
    let far = Load::Clear(ClearValue::DepthStencil {
        depth: 1.0,
        stencil: 0,
    });
    let area = Rect {
        x: 0,
        y: 0,
        width: 8,
        height: 8,
    };
    let passed = |colour: Option<ColourAttachment<'_>>, depth: Option<(&_, Load, Load)>| {
        let mut commands = context.command_buffer();
        let pass = Pass {
            colour: colour.as_slice(),
            depth_stencil: depth.map(|(view, depth_load, stencil_load)| DepthStencilAttachment {
                view,
                depth_load,
                stencil_load,
            }),
            area,
        };
        commands
            .render_pass(&pass, |_| Ok(()))
            .expect("a pass recorded");
        refusal(&context, &commands)
    };
    let refused = Err((Some(0), Error::Usage));
    let on = |view, load, resolve| {
        Some(ColourAttachment {
            view,
            resolve,
            load,
        })
    };
    assert_eq!(passed(on(&colour, grey, None), None), Ok(()));
    assert_eq!(passed(on(&colour, Load::Keep, None), None), refused);
    // Averaging into it would leave what nothing reads.
    assert_eq!(passed(on(&kept, grey, Some(&colour)), None), refused);
    assert_eq!(passed(on(&sampled, grey, None), None), Ok(()));

    assert_eq!(passed(None, Some((&depth, far, Load::Keep))), Ok(()));
    assert_eq!(passed(None, Some((&depth, Load::Keep, far))), refused);
    assert_eq!(passed(None, Some((&both, far, far))), Ok(()));
    assert_eq!(passed(None, Some((&both, Load::Keep, far))), refused);
    assert_eq!(passed(None, Some((&both, far, Load::Keep))), refused);
}

/// An image of `format` to render or copy to, `at` bytes into its allocation with
/// room past it there, its view, and a buffer from where it starts to its
/// allocation's end, one over its last bytes, and one over the room before it and
/// one over that past it.
pub(crate) struct Aliased {
    memory: crate::Allocation,
    at: u64,
    pub(crate) image: crate::Image,
    pub(crate) view: crate::ImageView,
    pub(crate) whole: crate::Buffer,
    pub(crate) last: crate::Buffer,
    pub(crate) before: crate::Buffer,
    pub(crate) past: crate::Buffer,
}

pub(crate) fn aliased(context: &Context, format: Format) -> Aliased {
    const ROOM: u64 = 256;
    let usage = if format.aspects() == crate::Aspects::COLOR {
        crate::ImageUsage::COLOR_ATTACHMENT
    } else {
        crate::ImageUsage::DEPTH_STENCIL_ATTACHMENT
    };
    let desc = crate::ImageDesc {
        dimension: crate::ImageDimension::D2,
        format,
        extent: crate::Extent3d {
            width: 8,
            height: 8,
            depth: 1,
        },
        mip_levels: 1,
        array_layers: 1,
        samples: 1,
        usage: usage
            .with(crate::ImageUsage::SAMPLED)
            .with(crate::ImageUsage::TRANSFER_DST),
    };
    let needs = context.image_requirements(&desc).expect("requirements");
    let at = ROOM.next_multiple_of(needs.alignment);
    let size = needs.size;
    let memory = crate::device_tests::memory(context, at + size + ROOM);
    let image = context.create_image(&memory, at, &desc).expect("an image");
    let view = context
        .create_image_view(
            &image,
            &crate::ImageViewDesc {
                format,
                dimension: crate::ViewDimension::D2,
                range: crate::ImageRange {
                    aspects: format.aspects(),
                    base_level: 0,
                    levels: 1,
                    base_layer: 0,
                    layers: 1,
                },
            },
        )
        .expect("a view");
    let over = |offset, size| crate::device_tests::over(context, &memory, offset, size);
    let (whole, last) = (over(at, size + ROOM), over(at + size - 64, 64));
    let (before, past) = (over(0, at), over(at + size, ROOM));
    Aliased {
        memory,
        at,
        image,
        view,
        whole,
        last,
        before,
        past,
    }
}

/// What a draw reads from where: its vertices; its indices or its records, so
/// many of them, the indexed ones with indices from elsewhere.
#[derive(Copy, Clone)]
enum Read<'b> {
    Vertices(&'b crate::Buffer, u64),
    Indices(&'b crate::Buffer, u64, u32),
    Records(&'b crate::Buffer, u64, u32),
    IndexedRecords(&'b crate::Buffer, u64, u32),
}

#[test]
fn a_draw_reading_as_vertices_indices_or_records_what_its_pass_renders_to_is_refused() {
    let device = rendering();
    let context = context(&device);
    let layout = bare(&context);
    let targets = [plain(Format::Rgba8Unorm)];
    let pipeline = plain_pipeline(&context, &layout, &targets, None);
    let rendered = aliased(&context, Format::Rgba8Unorm);
    let (viewport, scissor) = whole((8, 8));
    let pass = Pass {
        colour: &[attachment(&rendered.view)],
        depth_stencil: None,
        area: scissor,
    };
    let (_held, apart) = three(&context);
    let (over, beyond) = (&rendered.whole, &rendered.past);
    // Ends half way into the target, so a read from its end starts within it.
    let half = crate::device_tests::over(&context, &rendered.memory, rendered.at, 128);
    let cases = [
        ("vertices over the target", Read::Vertices(over, 0), true),
        ("indices over the target", Read::Indices(over, 0, 3), true),
        ("records over the target", Read::Records(over, 0, 1), true),
        ("vertices past it", Read::Vertices(beyond, 0), false),
        ("indices past it", Read::Indices(beyond, 0, 3), false),
        ("records past it", Read::IndexedRecords(beyond, 0, 1), false),
        (
            "no vertices from within it",
            Read::Vertices(&half, 128),
            false,
        ),
        (
            "no indices from within it",
            Read::Indices(&half, 128, 0),
            false,
        ),
        ("no records within it", Read::Records(over, 128, 0), false),
        ("a record within it", Read::Records(over, 128, 1), true),
    ];
    for (what, read, refused) in cases {
        let vertex_buffers = [match read {
            Read::Vertices(buffer, offset) => (buffer, offset),
            _ => (&apart, 0),
        }];
        let draw = Draw {
            pipeline: &pipeline,
            sets: &[],
            push_constants: &[],
            vertex_buffers: &vertex_buffers,
            viewport,
            scissor,
            stencil_reference: 0,
            blend_constant: [0.0; 4],
        };
        let mut commands = context.command_buffer();
        commands
            .render_pass(&pass, |drawer| {
                let indices = |buffer, offset| Indices {
                    buffer,
                    offset,
                    format: IndexFormat::U16,
                };
                let records = |buffer, offset, count| Indirect {
                    buffer,
                    offset,
                    count,
                    stride: 0,
                };
                match read {
                    Read::Vertices(..) => drawer.draw(&draw, 0..3, 0..1),
                    Read::Indices(buffer, offset, count) => {
                        let indices = indices(buffer, offset);
                        drawer.draw_indexed(&draw, &indices, (0..count, 0), 0..1)
                    }
                    Read::Records(buffer, offset, count) => {
                        drawer.draw_indirect(&draw, &records(buffer, offset, count))
                    }
                    Read::IndexedRecords(buffer, offset, count) => drawer.draw_indexed_indirect(
                        &draw,
                        &indices(&apart, 0),
                        &records(buffer, offset, count),
                    ),
                }
            })
            .expect("recorded");
        let expected = if refused {
            Err((Some(1), Error::Overlap))
        } else {
            Ok(())
        };
        assert_eq!(refusal(&context, &commands), expected, "{what}");
    }
}

/// A set of one storage buffer, `buffer`, its layout seen by `stages`, and a
/// pipeline layout of it.
pub(crate) fn storage_set(
    context: &Context,
    stages: Stages,
    buffer: &crate::Buffer,
) -> (crate::BindSet, BindSetLayout, PipelineLayout) {
    let (set_layout, layout) = crate::render::tests::counted_layout(context, stages);
    let set = context
        .create_bind_set(
            &set_layout,
            &[crate::BindSetEntry {
                binding: 0,
                resources: &[crate::Resource::Buffer {
                    buffer,
                    offset: 0,
                    size: 16,
                }],
            }],
        )
        .expect("a set");
    (set, set_layout, layout)
}

#[test]
fn a_binding_reaching_what_its_pass_renders_to_is_refused_only_where_its_stages_see_it() {
    let device = rendering();
    let context = context(&device);
    let rendered = aliased(&context, Format::Rgba8Unorm);
    let targets = [plain(Format::Rgba8Unorm)];
    let (_held, buffer) = three(&context);
    let (viewport, scissor) = whole((8, 8));
    let over_target = crate::device_tests::over(&context, &rendered.memory, rendered.at, 16);
    for (what, stages, bound, refused) in [
        (
            "seen by its fragment stage",
            Stages::FRAGMENT,
            &over_target,
            true,
        ),
        (
            "seen by compute alone",
            Stages::COMPUTE,
            &over_target,
            false,
        ),
        (
            "past it in its memory",
            Stages::FRAGMENT,
            &rendered.past,
            false,
        ),
    ] {
        let (set, _set_layout, layout) = storage_set(&context, stages, bound);
        let pipeline = plain_pipeline(&context, &layout, &targets, None);
        let mut commands = context.command_buffer();
        commands
            .render_pass(
                &Pass {
                    colour: &[attachment(&rendered.view)],
                    depth_stencil: None,
                    area: scissor,
                },
                |drawer| {
                    drawer.draw(
                        &Draw {
                            pipeline: &pipeline,
                            sets: &[&set],
                            push_constants: &[],
                            vertex_buffers: &[(&buffer, 0)],
                            viewport,
                            scissor,
                            stencil_reference: 0,
                            blend_constant: [0.0; 4],
                        },
                        0..3,
                        0..1,
                    )
                },
            )
            .expect("recorded");
        let expected = if refused {
            Err((Some(1), Error::Overlap))
        } else {
            Ok(())
        };
        assert_eq!(refusal(&context, &commands), expected, "a binding {what}");
    }
}

/// A set of one sampled image, `view`, seen by `stages`, and a pipeline layout
/// of it.
pub(crate) fn sampled_set(
    context: &Context,
    stages: Stages,
    view: &crate::ImageView,
) -> (crate::BindSet, BindSetLayout, PipelineLayout) {
    let (set_layout, layout) = sampling(context, stages, crate::SampleType::UnfilterableFloat);
    let set = context
        .create_bind_set(
            &set_layout,
            &[crate::BindSetEntry {
                binding: 0,
                resources: &[crate::Resource::Image(view)],
            }],
        )
        .expect("a set");
    (set, set_layout, layout)
}

#[test]
fn a_sampled_view_meets_an_attachment_by_subresource_of_its_image_and_placement_of_another() {
    let device = rendering();
    let context = context(&device);
    let desc = crate::ImageDesc {
        dimension: crate::ImageDimension::D2,
        format: Format::Rgba8Unorm,
        extent: crate::Extent3d {
            width: 8,
            height: 8,
            depth: 1,
        },
        mip_levels: 2,
        array_layers: 2,
        samples: 1,
        usage: crate::ImageUsage::SAMPLED.with(crate::ImageUsage::COLOR_ATTACHMENT),
    };
    let needs = context.image_requirements(&desc).expect("requirements");
    let past = needs.size.next_multiple_of(needs.alignment);
    let memory = crate::device_tests::memory(&context, past + needs.size);
    let rendered = context.create_image(&memory, 0, &desc).expect("an image");
    let aliasing = context.create_image(&memory, 0, &desc).expect("its alias");
    let apart = context
        .create_image(&memory, past, &desc)
        .expect("one past it");
    let view = |image: &crate::Image, level, layer| {
        context
            .create_image_view(
                image,
                &crate::ImageViewDesc {
                    format: Format::Rgba8Unorm,
                    dimension: crate::ViewDimension::D2,
                    range: crate::ImageRange {
                        aspects: crate::Aspects::COLOR,
                        base_level: level,
                        levels: 1,
                        base_layer: layer,
                        layers: 1,
                    },
                },
            )
            .expect("a view")
    };
    let target = view(&rendered, 0, 1);
    let targets = [plain(Format::Rgba8Unorm)];
    let (_held, buffer) = three(&context);
    let (viewport, scissor) = whole((8, 8));
    for (what, sampled, refused) in [
        ("its own level and layer", view(&rendered, 0, 1), true),
        ("another level of its image", view(&rendered, 1, 1), false),
        ("another layer of its image", view(&rendered, 0, 0), false),
        // Texels the software device's layout puts apart from the target's:
        // no backend says where an image's texels lie in its placement.
        ("an image placed over it", view(&aliasing, 1, 0), true),
        ("an image placed past it", view(&apart, 0, 1), false),
    ] {
        let (set, _set_layout, layout) = sampled_set(&context, Stages::FRAGMENT, &sampled);
        let pipeline = plain_pipeline(&context, &layout, &targets, None);
        let mut commands = context.command_buffer();
        commands
            .render_pass(
                &Pass {
                    colour: &[attachment(&target)],
                    depth_stencil: None,
                    area: scissor,
                },
                |drawer| {
                    drawer.draw(
                        &Draw {
                            pipeline: &pipeline,
                            sets: &[&set],
                            push_constants: &[],
                            vertex_buffers: &[(&buffer, 0)],
                            viewport,
                            scissor,
                            stencil_reference: 0,
                            blend_constant: [0.0; 4],
                        },
                        0..3,
                        0..1,
                    )
                },
            )
            .expect("recorded");
        let expected = if refused {
            Err((Some(1), Error::Overlap))
        } else {
            Ok(())
        };
        assert_eq!(refusal(&context, &commands), expected, "sampling {what}");
    }
}

#[test]
fn nothing_is_made_under_the_devices_lock() {
    use crate::fair::held::makings_under;
    let device = rendering();
    let context = context(&device);
    let before = makings_under();
    // Memory, an image's layout, a set's descriptors and reach, and both
    // kinds of pipeline with the working memory they reserve.
    let rendered = target(&context, Format::Rgba8Unorm, (8, 8), 1);
    let (_set, _set_layout, layout) = sampled_set(&context, Stages::FRAGMENT, &rendered.view);
    let _render = plain_pipeline(&context, &layout, &[plain(Format::Rgba8Unorm)], None);
    let _compute =
        crate::pipeline::tests::rig(&context, &crate::pipeline::tests::doubles(64), 256, &[])
            .expect("a compute pipeline");
    assert_eq!(makings_under(), before, "each made with the lock let go");
    // The note counts what is made under the lock.
    let held = as_software(&context.host).model.lock();
    let device = held.device(context.key).expect("live");
    let made = as_software(&context.host).image_form(&device, rendered.image.desc());
    drop(held);
    assert!(made.is_ok());
    assert_eq!(makings_under(), before + 1, "and so would catch one");
}

#[test]
fn a_draw_writing_a_depth_attachment_it_only_tests_is_refused() {
    let device = rendering();
    let context = context(&device);
    let colour = target(&context, Format::Rgba8Unorm, (8, 8), 1);
    let depth = aliased(&context, Format::Depth32Float);
    let over_depth = crate::device_tests::over(&context, &depth.memory, depth.at, 16);
    let (set, _set_layout, layout) = storage_set(&context, Stages::FRAGMENT, &over_depth);
    let counting = crate::render::tests::counting(false);
    let targets = [plain(Format::Rgba8Unorm)];
    let pipeline = pipeline(
        &context,
        &layout,
        (&passing(VEC4, ""), Some(&counting)),
        &Shape {
            topology: Topology::Triangles,
            targets: &targets,
            depth_stencil: Some(DepthStencilState {
                format: Format::Depth32Float,
                depth_compare: CompareOp::Less,
                depth_write: false,
                stencil: None,
            }),
            multisample: ONE_SAMPLE,
            rasterization: FILLED,
            restart: false,
        },
    )
    .expect("a pipeline");
    let (_held, buffer) = three(&context);
    let (viewport, scissor) = whole((8, 8));
    let mut commands = context.command_buffer();
    commands
        .render_pass(
            &Pass {
                colour: &[attachment(&colour.view)],
                depth_stencil: Some(DepthStencilAttachment {
                    view: &depth.view,
                    depth_load: Load::Keep,
                    stencil_load: Load::Keep,
                }),
                area: scissor,
            },
            |drawer| {
                drawer.draw(
                    &Draw {
                        pipeline: &pipeline,
                        sets: &[&set],
                        push_constants: &[],
                        vertex_buffers: &[(&buffer, 0)],
                        viewport,
                        scissor,
                        stencil_reference: 0,
                        blend_constant: [0.0; 4],
                    },
                    0..3,
                    0..1,
                )
            },
        )
        .expect("recorded");
    assert_eq!(refusal(&context, &commands), Err((Some(1), Error::Overlap)));
    drop(depth.image);
}

#[test]
fn an_attachment_of_a_format_the_device_does_not_render_to_is_refused() {
    let device = crate::binding::tests::device_stating(|info| {
        info.formats = crate::FormatTable::from_fn(|format| {
            let stated = format.features();
            if format == Format::Rgba8UnormSrgb {
                stated.without(crate::FormatFeatures::COLOR_ATTACHMENT)
            } else {
                stated
            }
        });
    });
    let context = context(&device);
    let rendered = target(&context, Format::Rgba8Unorm, (8, 8), 1);
    let twin = context
        .create_image_view(
            &rendered.image,
            &crate::ImageViewDesc {
                format: Format::Rgba8UnormSrgb,
                dimension: crate::ViewDimension::D2,
                range: crate::ImageRange {
                    aspects: crate::Aspects::COLOR,
                    base_level: 0,
                    levels: 1,
                    base_layer: 0,
                    layers: 1,
                },
            },
        )
        .expect("the sRGB twin's view");
    let (_, scissor) = whole((8, 8));
    for (view, expected) in [
        (&rendered.view, Ok(())),
        (&twin, Err((Some(0), Error::Unsupported))),
    ] {
        let mut commands = context.command_buffer();
        commands
            .render_pass(
                &Pass {
                    colour: &[attachment(view)],
                    depth_stencil: None,
                    area: scissor,
                },
                |_| Ok(()),
            )
            .expect("recorded");
        assert_eq!(refusal(&context, &commands), expected);
    }
}

#[test]
fn a_queued_pass_is_charged_for_its_own_bytes() {
    let device = rendering();
    let context = context(&device);
    let colour = target(&context, Format::Rgba8Unorm, (8, 8), 1);
    let (_, scissor) = whole((8, 8));
    let (_held, filled) = three(&context);
    let queue = queue(&context);
    let gate = context.create_timeline(0).expect("a gate");
    let opened = core::cell::Cell::new(0u64);
    // What a submission of an empty pass and one command more is charged
    // while it waits behind the gate, which then lets it run.
    let charged = |second_pass: bool| {
        let mut commands = context.command_buffer();
        let pass = Pass {
            colour: &[attachment(&colour.view)],
            depth_stencil: None,
            area: scissor,
        };
        commands.render_pass(&pass, |_| Ok(())).expect("recorded");
        if second_pass {
            commands.render_pass(&pass, |_| Ok(())).expect("recorded");
        } else {
            commands.fill_buffer(&filled, 0, 16, 0).expect("recorded");
        }
        let next = opened.get() + 1;
        let before = context.memory_used().objects;
        let fence = queue
            .submit(&crate::Submission {
                command_buffers: &[&commands],
                waits: &[(&gate, next)],
                signals: &[],
                deadline: crate::device_tests::SECOND,
            })
            .expect("admitted");
        let bytes = context.memory_used().objects - before;
        gate.signal(next).expect("opened");
        opened.set(next);
        fence.wait(crate::device_tests::SECOND).expect("ran");
        bytes
    };
    // Each table's room made first, so neither measure pays for room.
    charged(true);
    charged(false);
    let (with_fill, with_pass) = (charged(false), charged(true));
    let own = core::mem::size_of::<crate::software::PassWork>() as u64;
    assert!(
        with_pass.saturating_sub(with_fill) >= own,
        "a queued pass is charged for its own {own} bytes: {with_pass} against {with_fill}"
    );
}
