//! The wide render work: pictures many tiles across on a device drawing in
//! tiles, so what one keeps from tile to tile, and round a pass's area, is
//! asked of it. A pass over all of the picture draws two layers of thousands
//! of small cells and tests them nearer, then farther, and then three
//! triangles: two of a corner read past a buffer — an index a record names past
//! the indices, a place past the corners — where every device reads nought,
//! whatever its memory goes on with; and one of the last indices of a buffer
//! that ends with a page. One over part of it clears its colour there alone and
//! adds cells into it, nearer still; three of four samples clear it whole,
//! resolved and then not, and draw cells crossing pixels into a part, which
//! alone is averaged, and three more do the same of samples and depths no pass
//! keeps, the cells behind a rectangle; and one adds two overlapping layers into a ten-bit and an
//! eleven-bit float target, past all the first holds, and draws them into a
//! single float one at once, and then points, most of them of indices past
//! their buffer.
//!
//! Every value it leaves is exact on any conforming device, as the render
//! work's own are: no two depths compared are equal, and what a normalised
//! target is given past its range is held to it.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_gpu::{
    Aspects, Buffer, BufferUsage, ClearValue, ColourAttachment, ColourMask, ColourTarget,
    CompareOp, Context, DepthStencilAttachment, DepthStencilState, Error, Format, FormatFeatures,
    ImageUsage, IndexFormat, Indices, Indirect, Load, Multisample, Pass, Rect, RenderPipeline,
    Topology, Viewport, INDEXED_DRAW_RECORD_BYTES,
};
use tairix_spirv::Component;

use super::picture::{Picture, Subject};
use super::small::Work;
use super::{
    attached, begun, draw, filled, from_instance, nearer, painting, plane, plane_bytes, rect,
    square, target, Fixed, Held, Instance, Programs, Shades, Target, ADDING, COLOUR, FARTHEST,
    ONE_SAMPLE, RESOLVED_COLOUR, RESOLVING, SQUARE, TAGS,
};
use crate::images::read_back;
use crate::{bytes_of, states_uses, submit};

/// The side of every picture but the mixed targets': no whole number of tiles.
pub(super) const SIDE: u16 = 250;

/// The side of the mixed targets': no whole number of tiles either and, of the
/// small ones a device may draw three unlike targets in, more than twice as many
/// as it may render one by one. Their cells start so far in from the corner, and
/// so reach the edges across from it.
pub(super) const MIXED_SIDE: u16 = 370;
pub(super) const MIXED_FROM: f32 = 120.0;

/// The side of the square every viewport spans, a power of two so each place
/// in it is exact.
const VIEWED: u16 = 256;

/// The cells along each side of a layer.
const CELLS: u16 = 62;

/// The pixels from one cell to the next, and along each of a layer's sides.
const CELL: f32 = 4.0;

/// The cells of a layer.
const LAYER: u32 = CELLS as u32 * CELLS as u32;

/// Where each layer's instances start: the first and second of the pass over
/// all, the first of which the pass over part draws again; the four-sample
/// pass's; the mixed targets'; and then the farther rectangle, those the three
/// triangles are halves of — each of two read past its buffer, and that of a
/// buffer's last indices — and the one whose corners the points are.
const SECOND: u32 = LAYER;
const HALVED: u32 = 2 * LAYER;
const MIXED: u32 = 3 * LAYER;
const FARTHER: u32 = 4 * LAYER;
const PAST_INDICES: u32 = FARTHER + 1;
const PAST_CORNERS: u32 = FARTHER + 2;
const LAST_INDICES: u32 = FARTHER + 3;
const POINTS: u32 = FARTHER + 4;

/// The corners of a triangle: the unit square's second, third and, read past
/// its buffer, first.
const TRIANGLE: u32 = 3;

/// The indices and the corners a buffer of the first two is read past, the one
/// after them in its memory another than every device reads.
const SHORT_INDICES: [u32; 3] = [1, 2, 3];
const SHORT_CORNERS: [[f32; 2]; 3] = [[1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
const HELD_INDICES: u64 = 2 * 4;
const HELD_CORNERS: u64 = 2 * 8;

/// The records past [`SHORT_INDICES`]' buffer: a triangle's, and that of so
/// many points, all but two of them the same corner.
pub(super) const POINTS_DRAWN: u32 = 7;
const PAST_RECORDS: [u32; 10] = [TRIANGLE, 1, 0, 0, 0, POINTS_DRAWN, 1, 0, 0, 0];

/// The indices of a buffer a page long, whose last three alone make a triangle
/// of three corners.
const LAST_HELD: u32 = 1024;

/// The depth the pass over part's viewport spans from nought: its cells lie
/// nearer than any it finds.
const NEARER_DEPTH: f32 = 0.1875;

/// The part of the picture the second pass covers, and the part the
/// four-sample pass does.
pub(super) const PART: Rect = Rect {
    x: 37,
    y: 19,
    width: 149,
    height: 101,
};
pub(super) const AVERAGED_PART: Rect = Rect {
    x: 51,
    y: 33,
    width: 130,
    height: 140,
};

/// The depth attachment's format.
const DEPTH: Format = Format::Depth32Float;

/// What the first two passes are cleared to: their colour, the tags, and the
/// colour of the part.
pub(super) const GROUND: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
pub(super) const UNTAGGED: u32 = 11;
pub(super) const PART_GROUND: [f32; 4] = [0.0, 1.0, 0.0, 0.0];

/// What the four-sample target is cleared to in turn: all of it, averaged;
/// all of it, not; and its part.
pub(super) const SAMPLED_GROUNDS: [[f32; 4]; 3] = [
    [0.0, 1.0, 0.0, 1.0],
    [1.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 1.0],
];

/// How far down and across the mixed targets' second layer lies from their
/// first.
const MIXED_SHIFT: f32 = 2.0;

/// What each mixed target is cleared to.
pub(super) const MIXED_GROUNDS: [[f32; 4]; 3] = [
    [1.0, 0.0, 1.0, 1.0],
    [2.0, 0.0, 1.0, 1.0],
    [5.0, -3.0, 0.0, 1.0],
];

/// The mixed targets' formats.
const MIXED_FORMATS: [Format; 3] = [
    Format::Rgb10A2Unorm,
    Format::Rg11B10Float,
    Format::Rgba32Float,
];

const MIXED_TARGETS: [ColourTarget; 3] = [
    target(MIXED_FORMATS[0], Some(ADDING), ColourMask::ALL),
    target(MIXED_FORMATS[1], Some(ADDING), ColourMask::ALL),
    target(MIXED_FORMATS[2], None, ColourMask::ALL),
];

const TAGGED: [ColourTarget; 2] = [
    target(COLOUR, None, ColourMask::ALL),
    target(TAGS, None, ColourMask::ALL),
];

const ADDED: [ColourTarget; 2] = [
    target(COLOUR, Some(ADDING), ColourMask::ALL),
    target(TAGS, None, ColourMask::ALL),
];

const SAMPLED: [ColourTarget; 1] = [target(RESOLVED_COLOUR, None, ColourMask::ALL)];

/// Every picture's name, in the order the work leaves them.
pub(crate) const PICTURES: [&str; 8] = [
    "the wide colour picture",
    "the wide picture of tags",
    "the wide picture of depths",
    "the wide averaged picture",
    "the wide averaged picture of samples no pass keeps",
    "the wide ten-bit picture",
    "the wide eleven-bit picture",
    "the wide picture of single floats",
];

/// Cell `at` of a layer: its column and row.
pub(super) fn cell(at: u32) -> (u16, u16) {
    let narrow = |value: u32| u16::try_from(value).unwrap_or(u16::MAX);
    (narrow(at % u32::from(CELLS)), narrow(at / u32::from(CELLS)))
}

/// `count` as a float, exactly.
fn exactly(count: u16) -> f32 {
    f32::from(count)
}

/// Bit `bit` of `value`, as a channel.
fn channel(value: u16, bit: u32) -> f32 {
    exactly(value >> bit & 1)
}

/// Instance `at` of the work's.
pub(super) fn instance(at: u32) -> Instance {
    let (column, row) = cell(at % LAYER);
    let corner = [exactly(column) * CELL, exactly(row) * CELL];
    let from = |inset: f32, side: f32| [corner[0] + inset, corner[1] + inset, side, side];
    let bits = column ^ (row << 1);
    match at / LAYER {
        0 => Instance {
            rect: from(0.0, CELL),
            colour: [
                channel(column ^ row, 0),
                channel(column, 1),
                channel(row, 1),
                1.0,
            ],
            depth: (1.0 + exactly((column + row) & 3)) / 8.0,
        },
        // Never a multiple of an eighth, so never as deep as the first's.
        1 => Instance {
            rect: from(2.0, CELL),
            colour: [channel(row, 0), 1.0, channel(column, 0), channel(bits, 2)],
            depth: (3.0 + 2.0 * exactly((column + 3 * row) & 3)) / 16.0,
        },
        // Its edges cross pixels between the standard sample positions.
        2 => Instance {
            rect: from(0.5, 2.5),
            colour: [
                channel(bits, 0),
                channel(bits, 1),
                channel(bits, 2),
                channel(bits, 3),
            ],
            depth: 0.5,
        },
        3 => {
            let value = |shift: u16| exactly((column + shift * row) & 3);
            Instance {
                rect: from(1.0, CELL),
                colour: [value(1), value(2), value(3), 1.0],
                depth: 0.5,
            }
        }
        // Their sides are such that no pixel's centre lies on their diagonal.
        _ if at == PAST_INDICES => Instance {
            rect: [150.0, 160.0, 40.0, 41.0],
            colour: [0.0, 1.0, 0.0, 1.0],
            depth: 0.5,
        },
        _ if at == PAST_CORNERS => Instance {
            rect: [200.0, 160.0, 40.0, 41.0],
            colour: [0.0, 0.0, 1.0, 1.0],
            depth: 0.5,
        },
        _ if at == LAST_INDICES => Instance {
            rect: [100.0, 160.0, 40.0, 41.0],
            colour: [1.0, 1.0, 0.0, 1.0],
            depth: 0.5,
        },
        _ if at == POINTS => Instance {
            rect: [20.5, 220.5, 8.0, 6.0],
            colour: [1.0, 2.0, 1.0, 1.0],
            depth: 0.5,
        },
        _ => Instance {
            rect: [20.0, 60.0, 200.0, 90.0],
            colour: [1.0, 0.0, 1.0, 0.0],
            depth: 0.156_25,
        },
    }
}

/// The nearer fragment wins and records its depth; or the farther, or every
/// one, is shown and records nothing.
const NEARER: DepthStencilState = nearer(DEPTH);
const BEHIND: DepthStencilState = DepthStencilState {
    depth_compare: CompareOp::Greater,
    depth_write: false,
    ..NEARER
};
const SHOWN: DepthStencilState = DepthStencilState {
    depth_compare: CompareOp::Always,
    depth_write: false,
    ..NEARER
};

/// What the work draws with, in one context: its programs, the corners of the
/// unit square, every instance, the indices and corners read past, and those
/// indices ending with a page.
struct Wide<'a> {
    context: &'a Context,
    programs: Programs,
    corners: &'a Buffer,
    instances: Held,
    past_indices: Held,
    past_records: Held,
    past_corners: Held,
    last_indices: Held,
    /// The family drawing.
    graphics: u32,
    /// The host-visible memory type and the family reading back.
    reach: (u32, u32),
}

impl<'a> Wide<'a> {
    fn new(
        context: &'a Context,
        (near, transfer, graphics): (u32, u32, u32),
        corners: &'a Buffer,
    ) -> Result<Self, Error> {
        let held = |words: &[u32], usage| filled(context, near, (&bytes_of(words), usage));
        let short =
            |words: &[u32], held, usage| begun(context, (near, held), (&bytes_of(words), usage));
        let instances: Vec<u32> = (0..=POINTS).flat_map(|at| instance(at).words()).collect();
        let places: Vec<u32> = SHORT_CORNERS
            .iter()
            .flatten()
            .map(|at| at.to_bits())
            .collect();
        let last: Vec<u32> = (0..LAST_HELD - TRIANGLE)
            .map(|_| 0)
            .chain(0..TRIANGLE)
            .collect();
        Ok(Self {
            context,
            programs: Programs::new(context, VIEWED)?,
            corners,
            instances: held(&instances, BufferUsage::VERTEX)?,
            past_indices: short(&SHORT_INDICES, HELD_INDICES, BufferUsage::INDEX)?,
            past_records: held(&PAST_RECORDS, BufferUsage::INDIRECT)?,
            past_corners: short(&places, HELD_CORNERS, BufferUsage::VERTEX)?,
            last_indices: held(&last, BufferUsage::INDEX)?,
            graphics,
            reach: (near, transfer),
        })
    }

    /// The indices of `held`.
    const fn indices(held: &Held) -> Indices<'_> {
        Indices {
            buffer: &held.1,
            offset: 0,
            format: IndexFormat::U32,
        }
    }

    /// Record `at` of those past their indices.
    fn past_record(&self, at: u64) -> Indirect<'_> {
        Indirect {
            buffer: &self.past_records.1,
            offset: at * u64::from(INDEXED_DRAW_RECORD_BYTES),
            count: 1,
            stride: 0,
        }
    }

    /// The vertex buffers a draw binds, its instances from `first` on.
    fn bound(&self, first: u32) -> [(&Buffer, u64); 2] {
        from_instance((self.corners, &self.instances), first)
    }

    /// A pipeline drawing `topology`.
    fn pipeline(
        &self,
        (shades, topology): (Shades<'_>, Topology),
        targets: &[ColourTarget],
        (depth_stencil, multisample): (Option<DepthStencilState>, Multisample),
    ) -> Result<RenderPipeline, Error> {
        self.programs.pipeline(
            self.context,
            &Fixed {
                shades,
                depth_stencil,
                multisample,
                ..Fixed::plain(topology, targets)
            },
        )
    }

    /// Two passes over a colour, a target of tags and a depth: what each
    /// leaves.
    fn passes(&self) -> Result<Vec<Vec<u8>>, Error> {
        let copied = ImageUsage::TRANSFER_SRC;
        let image =
            |format, usage: ImageUsage| square(self.context, (format, SIDE, 1), usage.with(copied));
        let colour = image(COLOUR, ImageUsage::COLOR_ATTACHMENT)?;
        let tags = image(TAGS, ImageUsage::COLOR_ATTACHMENT)?;
        let depth = image(DEPTH, ImageUsage::DEPTH_STENCIL_ATTACHMENT)?;
        let tagging = |topology, targets, tests| {
            let shades = (Shades::Tagged, topology);
            self.pipeline(shades, targets, (Some(tests), ONE_SAMPLE))
        };
        let strip = Topology::TriangleStrip;
        let nearer = tagging(strip, &TAGGED, NEARER)?;
        let behind = tagging(strip, &TAGGED, BEHIND)?;
        let shown = tagging(Topology::Triangles, &TAGGED, SHOWN)?;
        let added = tagging(strip, &ADDED, NEARER)?;
        let bound = self.bound(0);
        let short = [(&self.past_corners.1, 0), bound[1]];
        // Not every device draws a record naming a first instance.
        let from_past = self.bound(PAST_INDICES);
        let (past, last) = (
            Self::indices(&self.past_indices),
            Self::indices(&self.last_indices),
        );
        let everything = rect(u32::from(SIDE), u32::from(SIDE));
        let mut commands = self.context.command_buffer();
        commands.render_pass(
            &Pass {
                colour: &[
                    attached(&colour, Load::Clear(ClearValue::Float(GROUND))),
                    attached(&tags, Load::Clear(ClearValue::Uint([UNTAGGED, 0, 0, 0]))),
                ],
                depth_stencil: Some(DepthStencilAttachment {
                    view: &depth.view,
                    depth_load: FARTHEST,
                    stencil_load: Load::Keep,
                }),
                area: everything,
            },
            |drawer| {
                let through = (viewport(1.0), everything);
                for (pipeline, instances) in [
                    (&nearer, 0..SECOND),
                    (&nearer, SECOND..HALVED),
                    (&behind, FARTHER..FARTHER + 1),
                ] {
                    drawer.draw(&draw(pipeline, &bound, through, 0), 0..SQUARE, instances)?;
                }
                let listed = draw(&shown, &from_past, through, 0);
                drawer.draw_indexed_indirect(&listed, &past, &self.past_record(0))?;
                drawer.draw(
                    &draw(&shown, &short, through, 0),
                    0..TRIANGLE,
                    PAST_CORNERS..PAST_CORNERS + 1,
                )?;
                drawer.draw_indexed(
                    &draw(&shown, &bound, through, 0),
                    &last,
                    (LAST_HELD % TRIANGLE..LAST_HELD, 0),
                    LAST_INDICES..LAST_INDICES + 1,
                )
            },
        )?;
        commands.render_pass(
            &Pass {
                colour: &[
                    attached(&colour, Load::Clear(ClearValue::Float(PART_GROUND))),
                    attached(&tags, Load::Keep),
                ],
                depth_stencil: Some(DepthStencilAttachment {
                    view: &depth.view,
                    depth_load: Load::Keep,
                    stencil_load: Load::Keep,
                }),
                area: PART,
            },
            |drawer| {
                let through = (viewport(NEARER_DEPTH), everything);
                drawer.draw(&draw(&added, &bound, through, 0), 0..SQUARE, 0..SECOND)
            },
        )?;
        submit(self.context, self.graphics, &commands)?;
        self.read(
            SIDE,
            &[
                (&colour, Aspects::COLOR, 4),
                (&tags, Aspects::COLOR, 4),
                (&depth, Aspects::DEPTH, 4),
            ],
        )
    }

    /// Three passes over a target of four samples, the first and last of them
    /// averaged: what the averages leave. Where the samples are not `kept`, nor
    /// are the depths a nearer rectangle in the last hides its cells by.
    fn averaged(&self, kept: bool) -> Result<Vec<Vec<u8>>, Error> {
        let attachment = ImageUsage::COLOR_ATTACHMENT;
        let within = if kept {
            ImageUsage::NONE
        } else {
            ImageUsage::TRANSIENT
        };
        let four = square(
            self.context,
            (RESOLVED_COLOUR, SIDE, 4),
            attachment.with(within),
        )?;
        let deep = ImageUsage::DEPTH_STENCIL_ATTACHMENT.with(within);
        let depth = (!kept)
            .then(|| square(self.context, (DEPTH, SIDE, 4), deep))
            .transpose()?;
        let averaged = square(
            self.context,
            (RESOLVED_COLOUR, SIDE, 1),
            attachment.with(ImageUsage::TRANSFER_SRC),
        )?;
        let samples = Multisample {
            samples: 4,
            mask: u32::MAX,
            alpha_to_coverage: false,
        };
        let shades = (Shades::Colour, Topology::TriangleStrip);
        let tests = depth.is_some().then_some(NEARER);
        let halved = self.pipeline(shades, &SAMPLED, (tests, samples))?;
        let bound = self.bound(0);
        let everything = rect(u32::from(SIDE), u32::from(SIDE));
        let [first, unaveraged, part] = SAMPLED_GROUNDS;
        let mut commands = self.context.command_buffer();
        let mut pass = |ground, resolves: bool, area, cells: Range<u32>| {
            commands.render_pass(
                &Pass {
                    colour: &[ColourAttachment {
                        view: &four.view,
                        resolve: resolves.then_some(&averaged.view),
                        load: Load::Clear(ClearValue::Float(ground)),
                    }],
                    depth_stencil: depth.as_ref().map(|depth| DepthStencilAttachment {
                        view: &depth.view,
                        depth_load: FARTHEST,
                        stencil_load: Load::Keep,
                    }),
                    area,
                },
                |drawer| {
                    let through = (viewport(1.0), everything);
                    let halved = draw(&halved, &bound, through, 0);
                    if depth.is_some() && !cells.is_empty() {
                        drawer.draw(&halved, 0..SQUARE, FARTHER..FARTHER + 1)?;
                    }
                    drawer.draw(&halved, 0..SQUARE, cells)
                },
            )
        };
        pass(first, true, everything, 0..0)?;
        pass(unaveraged, false, everything, 0..0)?;
        pass(part, true, AVERAGED_PART, HALVED..MIXED)?;
        submit(self.context, self.graphics, &commands)?;
        self.read(SIDE, &[(&averaged, Aspects::COLOR, 8)])
    }

    /// A pass over three targets of unlike formats: what it leaves of each.
    fn mixed(&self) -> Result<Vec<Vec<u8>>, Error> {
        let usage = ImageUsage::COLOR_ATTACHMENT.with(ImageUsage::TRANSFER_SRC);
        let mut targets = Vec::new();
        for format in MIXED_FORMATS {
            targets.push(square(self.context, (format, MIXED_SIDE, 1), usage)?);
        }
        let fragment = painting(self.context, (Component::Float, MIXED_FORMATS.len()))?;
        let mixing = |topology| {
            let shades = (Shades::Own(&fragment), topology);
            self.pipeline(shades, &MIXED_TARGETS, (None, ONE_SAMPLE))
        };
        let (mixed, pointed) = (mixing(Topology::TriangleStrip)?, mixing(Topology::Points)?);
        let colour: Vec<ColourAttachment<'_>> = targets
            .iter()
            .zip(MIXED_GROUNDS)
            .map(|(target, ground)| attached(target, Load::Clear(ClearValue::Float(ground))))
            .collect();
        let (bound, from_points) = (self.bound(0), self.bound(POINTS));
        let past = Self::indices(&self.past_indices);
        let everything = rect(u32::from(MIXED_SIDE), u32::from(MIXED_SIDE));
        let moved = |by: f32| Viewport {
            x: MIXED_FROM + by,
            y: MIXED_FROM + by,
            ..viewport(1.0)
        };
        let mut commands = self.context.command_buffer();
        commands.render_pass(
            &Pass {
                colour: &colour,
                depth_stencil: None,
                area: everything,
            },
            |drawer| {
                for by in [0.0, MIXED_SHIFT] {
                    let cells = draw(&mixed, &bound, (moved(by), everything), 0);
                    drawer.draw(&cells, 0..SQUARE, MIXED..FARTHER)?;
                }
                let points = draw(&pointed, &from_points, (moved(0.0), everything), 0);
                drawer.draw_indexed_indirect(&points, &past, &self.past_record(1))
            },
        )?;
        submit(self.context, self.graphics, &commands)?;
        let read: Vec<(&Target, Aspects, u32)> = targets
            .iter()
            .zip([4, 4, 16])
            .map(|(target, bytes)| (target, Aspects::COLOR, bytes))
            .collect();
        self.read(MIXED_SIDE, &read)
    }

    /// The plane of each of `parts`, `side` texels square of so many bytes each,
    /// read back.
    fn read(&self, side: u16, parts: &[(&Target, Aspects, u32)]) -> Result<Vec<Vec<u8>>, Error> {
        parts
            .iter()
            .map(|&(target, aspect, bytes)| {
                let copy = plane(aspect, side, bytes);
                let all = plane_bytes(side, bytes);
                read_back(self.context, self.reach, &[(&target.image, &copy, all)])
            })
            .collect()
    }
}

/// The square every draw is viewed through, its depths spanning `deep` from
/// nought.
fn viewport(deep: f32) -> Viewport {
    Viewport {
        x: 0.0,
        y: 0.0,
        width: f32::from(VIEWED),
        height: f32::from(VIEWED),
        min_depth: 0.0,
        max_depth: deep,
    }
}

/// Each wide picture the device states it holds.
pub(super) fn pictures(work: &Work<'_>, left: &mut Vec<Picture>) -> Result<(), Error> {
    const ADDED_INTO: FormatFeatures =
        FormatFeatures::COLOR_ATTACHMENT.with(FormatFeatures::BLENDED);
    let (near, transfer) = work.reach;
    let queues = (near, transfer, work.graphics);
    let wide = Wide::new(work.context, queues, &work.corners.1)?;
    let [colour, tags, depth, averaged, unkept, ten, eleven, singles] = PICTURES;
    let mut keep = |side, named: &[(&'static str, u32)], pictures: Vec<Vec<u8>>| {
        for (&(name, sample_bytes), bytes) in named.iter().zip(pictures) {
            left.push(Picture {
                of: Subject::Named(name),
                side,
                samples: 1,
                sample_bytes,
                bytes,
            });
        }
    };
    if states_uses(work.device, &[(DEPTH, FormatFeatures::DEPTH_STENCIL)]) {
        keep(SIDE, &[(colour, 4), (tags, 4), (depth, 4)], wide.passes()?);
    }
    if states_uses(work.device, &[(RESOLVED_COLOUR, RESOLVING)]) {
        keep(SIDE, &[(averaged, 8)], wide.averaged(true)?);
    }
    let sampled = FormatFeatures::DEPTH_STENCIL.with(FormatFeatures::MULTISAMPLED);
    if states_uses(
        work.device,
        &[(RESOLVED_COLOUR, RESOLVING), (DEPTH, sampled)],
    ) {
        keep(SIDE, &[(unkept, 8)], wide.averaged(false)?);
    }
    let mixes = [
        (MIXED_FORMATS[0], ADDED_INTO),
        (MIXED_FORMATS[1], ADDED_INTO),
        (MIXED_FORMATS[2], FormatFeatures::COLOR_ATTACHMENT),
    ];
    if states_uses(work.device, &mixes) {
        let three = [(ten, 4), (eleven, 4), (singles, 16)];
        keep(MIXED_SIDE, &three, wide.mixed()?);
    }
    Ok(())
}

#[cfg(test)]
#[path = "wide_tests.rs"]
mod tests;
