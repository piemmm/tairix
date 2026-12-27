//! The turns' render work: passes queued one submission after another, none
//! waited for until all are, so a device running work side by side has some of
//! several in hand at once. By turns a pass's fragments store a word for each
//! pixel, and the next pass draws points by them: read by its vertices, given
//! them as an attribute, naming them as indices, and counted by a record among
//! them. And passes by programs holding more words at once than any device's
//! registers follow one another, so what the vertices of one keep in memory lies
//! beside what the fragments of another do.
//!
//! Each turn stores words of its own, so points drawn before they are stored, or
//! once the next turn's are, lie elsewhere.

use alloc::vec;
use alloc::vec::Vec;

use tairix_gpu::{
    BindSet, BindSetLayout, BufferUsage, ClearValue, DescriptorType, Draw, Drawer, Error, Features,
    Fence, Format, FormatFeatures, IndexFormat, Indices, Indirect, LayoutBinding, Load, Pass,
    PipelineLayout, PushConstants, RenderPipeline, Resource, Topology, VertexAttribute,
    VertexBuffer, VertexStep, DRAW_RECORD_BYTES,
};
use tairix_spirv::enumerant::{
    BuiltIn, Capability, Decoration, ExecutionMode, ExecutionModel, StorageClass,
};
use tairix_spirv::{Access, Admitted, BuildError, Builder, Function, Id, Op, Stages, Version};

use super::picture::{Picture, Subject};
use super::programs::crowds;
use super::small::{
    asked, attach, everywhere, narrow, whole, Layer, Work, MEASURED, PLAINLY, SIDE, UNMEASURED,
    VIEWED,
};
use super::{
    built_in, flat, in_clip_space, located, module, part, Fixed, Held, Instance, Shades, SQUARE,
};
use crate::images::words_buffer;
use crate::shader::read_words;
use crate::{bytes_of, in_binding_order, queued, WAIT};

/// What each picture is called: the points drawn by words stored, those words,
/// and what the programs that spill show.
pub(super) const DRAWN: &str = "the picture of points placed by words just stored";
pub(super) const STORED: &str = "the words points are placed by";
pub(super) const SPILT: &str = "the picture of crowded programs in turn";
pub(super) const PICTURES: [&str; 3] = [DRAWN, STORED, SPILT];

/// The turns taken: each a submission.
pub(super) const TURNS: u32 = 10;

/// The words stored, one to each pixel.
pub(super) const WORDS: u32 = SIDE as u32 * SIDE as u32;

/// The points drawn each way, and where a record of theirs starts among the
/// words: the last it fits in.
pub(super) const POINTS: u32 = 32;
pub(super) const RECORD_WORDS: u32 = DRAW_RECORD_BYTES / 4;
pub(super) const RECORD: u32 = WORDS - RECORD_WORDS;

/// How far on a turn's words are from the last's, and the pixels of one word
/// from those of the next: every point of every turn has a pixel of its own, so
/// each one placed elsewhere is missed where it belongs.
pub(super) const LATER: u32 = WORDS / TURNS;
pub(super) const STEP: u32 = 611;

/// How the points come by their words.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum By {
    /// Their vertices read them.
    Read,
    /// They are an attribute of theirs.
    Fed,
    /// They are the indices naming their vertices.
    Named,
    /// A record of them numbers their vertices.
    Counted,
}

/// Every way, the points of each placed by a stretch of the words of its own.
pub(super) const WAYS: [By; 4] = [By::Read, By::Fed, By::Named, By::Counted];

/// The words a turn's stages are pushed: its number, and the way its points are
/// drawn.
struct Pushed {
    uint: Id,
    held: Id,
    word: Id,
}

const PUSHED: PushConstants = PushConstants {
    bytes: 8,
    stages: Stages::VERTEX.with(Stages::FRAGMENT),
};

impl Pushed {
    fn new(b: &mut Builder) -> Result<Self, BuildError> {
        let uint = b.int(32, false)?;
        let block = b.structure(&[uint, uint])?;
        b.decorate(block, Decoration::BLOCK, &[])?;
        b.member_decorate(block, 0, Decoration::OFFSET, &[0])?;
        b.member_decorate(block, 1, Decoration::OFFSET, &[4])?;
        let pointer = b.pointer(StorageClass::PUSH_CONSTANT, block)?;
        Ok(Self {
            uint,
            held: b.variable(pointer, StorageClass::PUSH_CONSTANT)?,
            word: b.pointer(StorageClass::PUSH_CONSTANT, uint)?,
        })
    }

    fn read(&self, f: &mut Function<'_>, at: u32) -> Result<Id, BuildError> {
        let at = f.module().uint(at)?;
        let word = f.op(Op::ACCESS_CHAIN, self.word, &[self.held, at])?;
        f.op(Op::LOAD, self.uint, &[word])
    }

    fn words(turn: u32, way: u32) -> Vec<u8> {
        bytes_of(&[turn, way])
    }
}

/// The first of the numbers of the first turn's vertices a record draws.
const COUNTED: u32 = 3 * POINTS;

/// The fragment stage storing each pixel's word, and showing it.
fn storing() -> Result<Admitted, BuildError> {
    let (input, output) = (StorageClass::INPUT, StorageClass::OUTPUT);
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (float, uint, boolean) = (b.float(32)?, b.int(32, false)?, b.boolean()?);
    let (v4, v4uint) = (b.vector(float, 4)?, b.vector(uint, 4)?);
    let place = built_in(&mut b, (input, v4), BuiltIn::FRAG_COORD)?;
    let written = located(&mut b, (output, v4uint), 0)?;
    let pushed = Pushed::new(&mut b)?;
    let (words, word) = words_buffer(&mut b, uint, 0)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let turn = pushed.read(f, 0)?;
        let lies = f.op(Op::LOAD, v4, &[place])?;
        let mut pixel = [lies; 2];
        for (at, axis) in (0..).zip(&mut pixel) {
            let along = part(f, float, lies, at)?;
            *axis = f.op(Op::CONVERT_F_TO_U, uint, &[along])?;
        }
        let side = f.module().uint(SIDE.into())?;
        let before = f.op(Op::I_MUL, uint, &[pixel[1], side])?;
        let at = f.op(Op::I_ADD, uint, &[before, pixel[0]])?;
        let (later, all) = (f.module().uint(LATER)?, f.module().uint(WORDS)?);
        let later = f.op(Op::I_MUL, uint, &[turn, later])?;
        let past = |f: &mut Function<'_>, from| {
            let sum = f.op(Op::I_ADD, uint, &[from, later])?;
            f.op(Op::U_MOD, uint, &[sum, all])
        };
        let mut value = past(f, at)?;
        let counted = f.module().uint(COUNTED)?;
        let first = past(f, counted)?;
        let (points, one) = (f.module().uint(POINTS)?, f.module().uint(1)?);
        let nought = f.module().uint(0)?;
        for (past, held) in (RECORD..).zip([points, one, first, nought]) {
            let there = f.module().uint(past)?;
            let there = f.op(Op::I_EQUAL, boolean, &[at, there])?;
            value = f.op(Op::SELECT, uint, &[there, held, value])?;
        }
        let of = f.op(Op::ACCESS_CHAIN, word, &[words, nought, at])?;
        f.emit(Op::STORE, &[of, value])?;
        let shown = f.op(Op::COMPOSITE_CONSTRUCT, v4uint, &[value, at, turn, one])?;
        f.emit(Op::STORE, &[written, shown])?;
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(ExecutionModel::FRAGMENT, main, "main", &[place, written])?;
    b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
    b.finish()
}

/// The vertex stage of points come by `by`: each at the pixel its word, or its
/// own number, is [`STEP`]s from the first; its pixel, its turn and its way
/// passed on.
fn placing(by: By) -> Result<Admitted, BuildError> {
    let (input, output) = (StorageClass::INPUT, StorageClass::OUTPUT);
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (float, uint, int) = (b.float(32)?, b.int(32, false)?, b.int(32, true)?);
    let (v4, v4uint) = (b.vector(float, 4)?, b.vector(uint, 4)?);
    let given = match by {
        By::Fed => located(&mut b, (input, uint), 0)?,
        By::Read | By::Named | By::Counted => {
            built_in(&mut b, (input, int), BuiltIn::VERTEX_INDEX)?
        }
    };
    let words = if by == By::Read {
        let (words, word) = words_buffer(&mut b, uint, 0)?;
        b.decorate(words, Decoration::NON_WRITABLE, &[])?;
        Some((words, word))
    } else {
        None
    };
    let position = built_in(&mut b, (output, v4), BuiltIn::POSITION)?;
    let across = built_in(&mut b, (output, float), BuiltIn::POINT_SIZE)?;
    let passed = flat(&mut b, (output, v4uint), 0)?;
    let pushed = Pushed::new(&mut b)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let mut number = if by == By::Fed {
            f.op(Op::LOAD, uint, &[given])?
        } else {
            let own = f.op(Op::LOAD, int, &[given])?;
            f.op(Op::BITCAST, uint, &[own])?
        };
        if let Some((words, word)) = words {
            let nought = f.module().uint(0)?;
            let of = f.op(Op::ACCESS_CHAIN, word, &[words, nought, number])?;
            number = f.op(Op::LOAD, uint, &[of])?;
        }
        let (step, all) = (f.module().uint(STEP)?, f.module().uint(WORDS)?);
        let along = f.op(Op::I_MUL, uint, &[number, step])?;
        let at = f.op(Op::U_MOD, uint, &[along, all])?;
        let (side, half) = (f.module().uint(SIDE.into())?, f.module().real(0.5)?);
        let mut pixel = [
            f.op(Op::U_MOD, uint, &[at, side])?,
            f.op(Op::U_DIV, uint, &[at, side])?,
        ];
        for axis in &mut pixel {
            let real = f.op(Op::CONVERT_U_TO_F, float, &[*axis])?;
            *axis = f.op(Op::F_ADD, float, &[real, half])?;
        }
        let place = in_clip_space(f, (VIEWED, pixel), (half, None))?;
        f.emit(Op::STORE, &[position, place])?;
        let unit = f.module().real(1.0)?;
        f.emit(Op::STORE, &[across, unit])?;
        let (turn, way) = (pushed.read(f, 0)?, pushed.read(f, 1)?);
        let one = f.module().uint(1)?;
        let shown = f.op(Op::COMPOSITE_CONSTRUCT, v4uint, &[at, turn, way, one])?;
        f.emit(Op::STORE, &[passed, shown])?;
        f.emit(Op::RETURN, &[])
    })?;
    let interface = [given, position, across, passed];
    b.entry_point(ExecutionModel::VERTEX, main, "main", &interface)?;
    b.finish()
}

/// The fragment stage showing what its point passed on.
fn showing() -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let uint = b.int(32, false)?;
    let v4uint = b.vector(uint, 4)?;
    let passed = flat(&mut b, (StorageClass::INPUT, v4uint), 0)?;
    let written = located(&mut b, (StorageClass::OUTPUT, v4uint), 0)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let shown = f.op(Op::LOAD, v4uint, &[passed])?;
        f.emit(Op::STORE, &[written, shown])?;
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(ExecutionModel::FRAGMENT, main, "main", &[passed, written])?;
    b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
    b.finish()
}

/// The words stored, and the two sets a stage reaches them by: fragments storing
/// them, and vertices reading them.
struct Cells {
    held: Held,
    stores: (PipelineLayout, BindSet),
    reads: (PipelineLayout, BindSet),
    /// The layout of points that reach none by a set.
    alone: PipelineLayout,
}

impl Cells {
    fn new(work: &Work<'_>) -> Result<Self, Error> {
        let context = work.context;
        let usage = BufferUsage::STORAGE
            .with(BufferUsage::VERTEX)
            .with(BufferUsage::INDEX)
            .with(BufferUsage::INDIRECT);
        let held = work.holding(&vec![0; WORDS as usize * 4], usage)?;
        let bound = |access, stages| {
            let layout: BindSetLayout = context.create_bind_set_layout(&[LayoutBinding {
                binding: 0,
                kind: DescriptorType::StorageBuffer,
                count: 1,
                access,
                stages,
            }])?;
            let resources = [Resource::Buffer {
                buffer: &held.1,
                offset: 0,
                size: u64::from(WORDS) * 4,
            }];
            let set = context.create_bind_set(&layout, &in_binding_order(&resources))?;
            Ok::<_, Error>((context.create_pipeline_layout(&[&layout], PUSHED)?, set))
        };
        let (stores, reads) = (
            bound(Access::WRITE, Stages::FRAGMENT)?,
            bound(Access::READ, Stages::VERTEX)?,
        );
        Ok(Self {
            alone: context.create_pipeline_layout(&[], PUSHED)?,
            held,
            stores,
            reads,
        })
    }
}

/// The word an attribute is fed from.
const WORD: [VertexAttribute; 1] = [VertexAttribute {
    location: 0,
    format: Format::R32Uint,
    offset: 0,
}];
const WORDS_FED: [VertexBuffer<'static>; 1] = [VertexBuffer {
    stride: 4,
    step: VertexStep::Vertex,
    attributes: &WORD,
}];

/// The points of a turn.
struct Points<'a> {
    cells: &'a Cells,
    pipelines: Vec<RenderPipeline>,
}

impl<'a> Points<'a> {
    fn new(work: &Work<'_>, cells: &'a Cells) -> Result<Self, Error> {
        let shows = module(work.context, showing())?;
        let pipeline = |&by: &By| {
            let vertex = module(work.context, placing(by))?;
            work.varied(&Fixed {
                shades: Shades::Both(&vertex, &shows),
                layout: Some(if by == By::Read {
                    &cells.reads.0
                } else {
                    &cells.alone
                }),
                vertex_buffers: if by == By::Fed { &WORDS_FED } else { &[] },
                ..Fixed::plain(Topology::Points, &[whole(MEASURED)])
            })
        };
        Ok(Self {
            cells,
            pipelines: WAYS.iter().map(pipeline).collect::<Result<_, _>>()?,
        })
    }

    /// Draw turn `turn`'s, each way's by its own stretch of the words.
    fn draw(&self, drawer: &mut Drawer<'_>, turn: u32) -> Result<(), Error> {
        let words = &self.cells.held.1;
        let sets = [&self.cells.reads.1];
        for ((way, by), pipeline) in (0..).zip(WAYS).zip(&self.pipelines) {
            let pushed = Pushed::words(turn, way);
            let from = way * POINTS;
            let fed = [(words, u64::from(from) * 4)];
            let bound: &[_] = if by == By::Fed { &fed } else { &[] };
            let points = Draw {
                sets: if by == By::Read { &sets } else { &[] },
                push_constants: &pushed,
                ..PLAINLY.draw(pipeline, bound)
            };
            match by {
                By::Read => drawer.draw(&points, from..from + POINTS, 0..1)?,
                By::Fed => drawer.draw(&points, 0..POINTS, 0..1)?,
                By::Named => {
                    let indices = Indices {
                        buffer: words,
                        offset: u64::from(from) * 4,
                        format: IndexFormat::U32,
                    };
                    drawer.draw_indexed(&points, &indices, (0..POINTS, 0), 0..1)?;
                }
                By::Counted => {
                    let record = Indirect {
                        buffer: words,
                        offset: u64::from(RECORD) * 4,
                        count: 1,
                        stride: DRAW_RECORD_BYTES,
                    };
                    drawer.draw_indirect(&points, &record)?;
                }
            }
        }
        Ok(())
    }
}

/// How the first turn finds a target, and how each after it does.
fn load(turn: u32) -> Load {
    if turn == 0 {
        Load::Clear(ClearValue::Uint(UNMEASURED))
    } else {
        Load::Keep
    }
}

/// Wait for all of `fences`: the first refused is why those after it are.
fn wait(fences: &[Fence]) -> Result<(), Error> {
    fences.iter().try_for_each(|fence| fence.wait(WAIT))
}

/// The points placed by words stored a pass before them, every turn queued
/// before any is waited for.
fn placed(work: &Work<'_>) -> Result<Vec<Picture>, Error> {
    let cells = Cells::new(work)?;
    let fragment = module(work.context, storing())?;
    let stores = work.varied(&Fixed {
        shades: Shades::Own(&fragment),
        layout: Some(&cells.stores.0),
        ..Fixed::plain(Topology::TriangleStrip, &[whole(MEASURED)])
    })?;
    let points = Points::new(work, &cells)?;
    let side = f32::from(SIDE);
    let all = work.hold(core::iter::once(Instance {
        rect: [0.0, 0.0, side, side],
        colour: [0.0; 4],
        depth: 0.5,
    }))?;
    let bound = work.bound(&all);
    let (beneath, shown) = (work.target(MEASURED, 1)?, work.target(MEASURED, 1)?);
    let mut fences = Vec::new();
    for turn in 0..TURNS {
        let mut commands = work.context.command_buffer();
        let storing = attach(core::iter::once(&beneath), load(0));
        let pushed = Pushed::words(turn, 0);
        commands.render_pass(
            &Pass {
                colour: &storing,
                depth_stencil: None,
                area: everywhere(),
            },
            |drawer| {
                let sets = [&cells.stores.1];
                let whole = Draw {
                    sets: &sets,
                    push_constants: &pushed,
                    ..PLAINLY.draw(&stores, &bound)
                };
                drawer.draw(&whole, 0..SQUARE, 0..1)
            },
        )?;
        let drawing = attach(core::iter::once(&shown), load(turn));
        commands.render_pass(
            &Pass {
                colour: &drawing,
                depth_stencil: None,
                area: everywhere(),
            },
            |drawer| points.draw(drawer, turn),
        )?;
        fences.push(queued(work.context, work.graphics, &commands)?);
    }
    wait(&fences)?;
    let mut left = work.pictures(core::iter::once(&shown), (1, None), |_| {
        Subject::Named(DRAWN)
    })?;
    left.push(Picture {
        of: Subject::Named(STORED),
        side: SIDE,
        samples: 1,
        sample_bytes: 4,
        bytes: bytes_of(&read_words(&cells.held.0, WORDS)?),
    });
    Ok(left)
}

/// The halves turn `turn` of the crowded programs draws, from a few rows below
/// where the turn before it started.
pub(super) fn halves(turn: u32) -> [Instance; 2] {
    let turn = narrow(turn);
    let (half, side) = (SIDE / 2, SIDE);
    let top = turn * (side / narrow(TURNS));
    [0, 1].map(|at: u16| Instance {
        rect: [at * half, top, half, side - top].map(f32::from),
        colour: [5 + 2 * at + turn, 11 + at, 3, 1].map(f32::from),
        depth: 0.5,
    })
}

/// The crowded programs' picture, a turn's drawn over the last's.
fn spilt(work: &Work<'_>) -> Result<Vec<Picture>, Error> {
    let crowds = crowds(work)?;
    let instances = work.hold((0..TURNS).flat_map(halves))?;
    let shown = work.target(MEASURED, 1)?;
    let mut fences = Vec::new();
    for turn in 0..TURNS {
        let layers: Vec<Layer<'_>> = (2 * turn..)
            .map(|at| at..at + 1)
            .zip(&crowds)
            .map(|(places, crowd)| (crowd, places))
            .collect();
        let mut commands = work.context.command_buffer();
        let pass = Pass {
            colour: &attach(core::iter::once(&shown), load(turn)),
            depth_stencil: None,
            area: everywhere(),
        };
        work.lay_squares(&mut commands, &pass, &instances, &layers)?;
        fences.push(queued(work.context, work.graphics, &commands)?);
    }
    wait(&fences)?;
    work.pictures(core::iter::once(&shown), (1, None), |_| {
        Subject::Named(SPILT)
    })
}

/// What passes queued one after another leave, where the device states it draws
/// them.
pub(super) fn pictures(work: &Work<'_>, left: &mut Vec<Picture>) -> Result<(), Error> {
    if !work.states(MEASURED, asked(1)) {
        return Ok(());
    }
    if work.offers(Features::FRAGMENT_STORES)
        && work.states(Format::R32Uint, FormatFeatures::VERTEX_INPUT)
    {
        left.extend(placed(work)?);
    }
    left.extend(spilt(work)?);
    Ok(())
}

#[cfg(test)]
#[path = "turns_tests.rs"]
mod tests;
