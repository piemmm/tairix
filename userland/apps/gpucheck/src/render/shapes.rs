//! The shapes' render work: each shape a draw's corners make, drawn every way
//! a draw names them — counted, or by indices of either width, a strip or a fan
//! begun afresh among them, once or twice over — lines wider than a pixel, and
//! triangles reaching behind the eye, nearer than what is seen, farther and far
//! to a side. A fragment writes which corner its shape takes what does not vary
//! from, and whether it faces the front.
//!
//! No pixel's centre lies on a shape's edge, and a line starts and stops
//! nearest the middles of the pixels it runs from and to, so a device drawing
//! it as a rectangle and one walking its pixels cover the same. A triangle is
//! cut, too, a fifth of a pixel or more from every centre.

use alloc::vec::Vec;

use tairix_gpu::{
    BufferUsage, Error, Features, Format, IndexFormat, Indices, Rasterization, RenderPipeline,
    ShaderModule, Topology, VertexBuffer, VertexStep, Viewport,
};
use tairix_spirv::enumerant::{BuiltIn, Capability, ExecutionMode, ExecutionModel, StorageClass};
use tairix_spirv::{Admitted, BuildError, Builder, Function, Id, Op, Version};

use super::picture::Picture;
use super::small::{asked, count, narrow, whole, Through, Work, MEASURED, PLAINLY, VIEW, VIEWED};
use super::{
    attribute, built_in, flat, from_instance, in_clip_space, located, module, part, Fixed, Held,
    Inputs, Instance, Shades, UNCULLED,
};
use crate::bytes_of;

/// A shape's corners, in pixels from its own, and as many more as its strip or
/// fan is begun afresh with.
pub(super) struct Shape {
    pub(super) topology: Topology,
    pub(super) first: &'static [[f32; 2]],
    pub(super) second: &'static [[f32; 2]],
}

/// How many shapes there are, and how many ways each is drawn.
const SHAPE_COUNT: u32 = 6;
const DRAWN_WAYS: u32 = 5;

/// Every shape, each within eight pixels by three.
pub(super) const SHAPES: [Shape; SHAPE_COUNT as usize] = [
    Shape {
        topology: Topology::Points,
        first: &[[0.5, 0.5], [2.5, 1.5], [4.5, 0.5]],
        second: &[[6.5, 1.5], [7.5, 2.5]],
    },
    Shape {
        topology: Topology::Lines,
        first: &[[0.25, 0.5], [3.25, 0.5], [4.5, 0.25], [4.5, 2.25]],
        second: &[[7.75, 1.5], [5.75, 1.5]],
    },
    Shape {
        topology: Topology::LineStrip,
        first: &[[0.25, 0.375], [3.25, 0.375], [3.25, 2.375], [6.25, 2.375]],
        second: &[[7.5, 0.25], [7.5, 2.25]],
    },
    Shape {
        topology: Topology::Triangles,
        first: &[
            [0.0, 0.0],
            [4.0, 0.0],
            [0.0, 3.0],
            [0.0, 3.0],
            [4.0, 0.0],
            [4.0, 3.0],
        ],
        second: &[[5.0, 0.0], [8.0, 0.0], [5.0, 2.0]],
    },
    Shape {
        topology: Topology::TriangleStrip,
        first: &[[0.0, 0.0], [4.0, 0.0], [0.0, 3.0], [4.0, 3.0]],
        second: &[[5.0, 0.0], [8.0, 0.0], [5.0, 2.0]],
    },
    Shape {
        topology: Topology::TriangleFan,
        first: &[[0.0, 0.0], [4.0, 0.0], [4.0, 3.0], [0.0, 3.0]],
        second: &[[5.0, 0.0], [8.0, 0.0], [5.0, 2.0]],
    },
];

/// The ways each shape is drawn, side by side: by indices of a width or by
/// count, and so many times over, one below the other.
pub(super) const WAYS: [(Option<IndexFormat>, u32); DRAWN_WAYS as usize] = [
    (None, 1),
    (None, 2),
    (Some(IndexFormat::U16), 1),
    (Some(IndexFormat::U16), 2),
    (Some(IndexFormat::U32), 2),
];

/// The pixels from one way's shapes to the next, from one shape's to another's
/// and from one of two to the other.
pub(super) const WIDE: u16 = 8;
pub(super) const TALL: u16 = 6;
pub(super) const HALF_TALL: u16 = 3;

/// The lines drawn wide, in pixels from their own: one along each axis,
/// started from either end.
pub(super) const LINES: [[f32; 2]; 8] = [
    [1.25, 4.5],
    [7.25, 4.5],
    [12.5, 0.25],
    [12.5, 9.25],
    [24.75, 4.5],
    [18.75, 4.5],
    [30.5, 9.75],
    [30.5, 0.75],
];

/// A picture of wide lines: what it is called, and how wide each three of its
/// lines are, all of which a device must draw.
pub(super) type Widths = (&'static str, [u16; 3]);

/// The pictures of wide lines, and the pixels from one width's lines to the
/// next's.
pub(super) const WIDTHS: [Widths; 2] = [
    ("the picture of wide lines", [3, 5, 7]),
    ("the picture of the widest lines", [9, 1, 31]),
];
pub(super) const APART: u16 = 13;

/// What the picture of every shape is called, and that of the triangles cut.
pub(super) const SHAPED: &str = "the picture of shapes";
pub(super) const CUT: &str = "the picture of triangles cut";

/// Every picture's name.
pub(super) const PICTURES: [&str; 4] = [SHAPED, WIDTHS[0].0, WIDTHS[1].0, CUT];

/// A triangle a viewport cuts: each corner's place in pixels from the
/// viewport's own, its depth, and how far it is from the eye, below nought
/// behind it; and what each is given.
pub(super) type Reaching = ([[f32; 4]; 3], [f32; 3]);

/// The pixels along each side of a triangle's viewport, a power of two so its
/// places are exact, and the viewports side by side.
pub(super) const CELL: u16 = 8;
pub(super) const CELLS: u16 = 5;

/// The triangles: none, one and two corners of each eight behind the eye; whole,
/// cut where they are too near, too far, and at both; facing the front and away;
/// some reaching thousands of pixels off.
pub(super) const REACHING: [Reaching; (CELLS * CELLS) as usize] = [
    (
        [
            [3.0, 1.5, 0.75, 0.5],
            [11.0, 9.5, 0.25, 0.5],
            [3.0, 10.0, 0.75, 0.5],
        ],
        [2.0, 12.0, 19.0],
    ),
    (
        [
            [3.75, -2.5, 0.125, 4.0],
            [4.0, 8.25, 0.75, 2.0],
            [3200.0, -16.0, 0.5, 4.0],
        ],
        [12.0, 2.0, 17.0],
    ),
    (
        [
            [2.5, 10.25, -1.0, 1.0],
            [-0.75, -1.0, 0.375, 1.0],
            [10.25, 0.25, 0.25, 1.0],
        ],
        [32.0, 18.0, 30.0],
    ),
    (
        [
            [-0.75, -2.5, 0.625, 2.0],
            [-0.25, 9.25, 0.5, 2.0],
            [7.0, 5.5, -1.0, 1.0],
        ],
        [22.0, 7.0, 2.0],
    ),
    (
        [
            [10.75, 6.75, 0.625, 0.5],
            [-0.5, 6.75, 0.625, 1.0],
            [7.0, 0.25, 1.5, 2.0],
        ],
        [16.0, 9.0, 7.0],
    ),
    (
        [
            [-0.5, -1.75, 1.5, 4.0],
            [0.0, 8.25, 0.25, 0.5],
            [3072.0, 0.0, -0.5, 2.0],
        ],
        [22.0, 5.0, 2.0],
    ),
    (
        [
            [2.75, -0.75, -1.0, 0.5],
            [2816.0, 16.0, 0.5, 2.0],
            [3.25, 9.0, 1.5, 0.5],
        ],
        [1.0, 14.0, 19.0],
    ),
    (
        [
            [-0.25, -1.0, -1.0, 4.0],
            [-2.25, 9.0, 1.5, 1.0],
            [9.75, 9.25, 1.5, 4.0],
        ],
        [2.0, 6.0, 2.0],
    ),
    (
        [
            [-2.5, 4.0, 0.125, -1.0],
            [1.75, 10.25, 0.5, 0.5],
            [1.75, 4.0, 0.125, 4.0],
        ],
        [27.0, 6.0, 3.0],
    ),
    (
        [
            [208.0, 192.0, 1.5, 0.5],
            [4480.0, 4608.0, 0.75, -2.0],
            [2.75, 4.5, 0.125, 4.0],
        ],
        [7.0, 7.0, 6.0],
    ),
    (
        [
            [6.75, -1.75, 0.5, 2.0],
            [7.0, 11.0, 0.5, 1.0],
            [10.75, 3.5, 1.5, -0.5],
        ],
        [2.0, 23.0, 11.0],
    ),
    (
        [
            [5.0, -2.75, 1.5, -1.0],
            [10.5, -0.25, 0.75, 0.5],
            [1.0, -0.25, 0.75, 4.0],
        ],
        [3.0, 32.0, 12.0],
    ),
    (
        [
            [8.0, -2.5, 0.25, 4.0],
            [4.0, -2.5, -0.5, -0.25],
            [-0.25, 5.75, 0.25, 1.0],
        ],
        [20.0, 11.0, 0.0],
    ),
    (
        [
            [1.25, -0.5, 0.625, 4.0],
            [0.0, 1024.0, 0.625, 4.0],
            [-2.75, 3.25, 0.375, -2.0],
        ],
        [3.0, 16.0, 23.0],
    ),
    (
        [
            [5.0, 8.75, 0.625, 0.5],
            [8.5, 10.75, -0.5, -0.25],
            [8.5, 8.5, -0.5, 1.0],
        ],
        [22.0, 30.0, 11.0],
    ),
    (
        [
            [5.0, -1.25, 0.5, 2.0],
            [8.25, 3.75, -1.0, -2.0],
            [8.25, 5.25, -1.0, 4.0],
        ],
        [3.0, 16.0, 6.0],
    ),
    (
        [
            [0.0, 3.0, 0.625, -1.0],
            [3.0, 3.0, 0.5, 1.0],
            [3.0, 9.0, 0.625, -0.25],
        ],
        [5.0, 29.0, 8.0],
    ),
    (
        [
            [5376.0, 112.0, 1.5, -0.5],
            [3.0, -1.75, 0.125, -0.5],
            [3.0, 1.25, 0.25, 0.5],
        ],
        [19.0, 10.0, 31.0],
    ),
    (
        [
            [1.5, 3.25, -0.5, -0.5],
            [1.75, 5.25, 0.125, 2.0],
            [-0.5, 7.25, 0.75, -2.0],
        ],
        [5.0, 29.0, 32.0],
    ),
    (
        [
            [6.25, 10.25, 0.125, -1.0],
            [10.75, 4.5, 0.25, -1.0],
            [6.75, 4.75, 0.125, 2.0],
        ],
        [30.0, 29.0, 14.0],
    ),
    (
        [
            [1.75, 2.25, 0.5, -2.0],
            [10.75, 2.5, -1.0, -0.25],
            [3.25, 3.75, 0.5, 2.0],
        ],
        [7.0, 2.0, 14.0],
    ),
    (
        [
            [6.5, -0.25, 0.625, 0.5],
            [4736.0, -80.0, 0.625, -0.25],
            [5.0, -2.25, 0.5, -2.0],
        ],
        [9.0, 19.0, 12.0],
    ),
    (
        [
            [-0.25, 5.25, 0.125, 0.5],
            [0.5, 8.25, -0.5, -0.5],
            [-1.75, 2.25, 0.75, -0.25],
        ],
        [13.0, 1.0, 13.0],
    ),
    (
        [
            [4992.0, 48.0, 0.625, -0.25],
            [3.25, -1.75, 2.0, -0.5],
            [8.0, 0.25, 1.5, 2.0],
        ],
        [9.0, 21.0, 11.0],
    ),
    (
        [
            [384.0, -32.0, -0.5, -0.25],
            [1.75, -1.0, 0.125, 2.0],
            [2.25, 11.0, 0.5, 4.0],
        ],
        [5.0, 7.0, 30.0],
    ),
];

/// Whether `topology`'s corners may be begun afresh.
pub(super) const fn restarts(topology: Topology) -> bool {
    matches!(
        topology,
        Topology::LineStrip | Topology::TriangleStrip | Topology::TriangleFan
    )
}

impl Shape {
    /// All its corners.
    fn corners(&self) -> impl DoubleEndedIterator<Item = [f32; 2]> {
        self.first.iter().chain(self.second).copied()
    }

    /// How many corners it has.
    pub(super) fn count(&self) -> u32 {
        count(self.first) + count(self.second)
    }

    /// The indices of its corners, laid the last first, a restart between the
    /// two parts of a strip or fan.
    fn indices(&self) -> impl Iterator<Item = Option<u32>> {
        let last = self.count() - 1;
        let first = count(self.first);
        let restart = restarts(self.topology).then_some(None);
        (0..first)
            .map(Some)
            .chain(restart)
            .chain((first..=last).map(Some))
            .map(move |at| at.map(|at| last - at))
    }
}

/// Where a shape's corners start among all of them, as it is and then the last
/// first.
pub(super) fn starts(shape: u32) -> [u32; 2] {
    let shape = shape as usize;
    let before: u32 = SHAPES[..shape].iter().map(Shape::count).sum();
    [2 * before, 2 * before + SHAPES[shape].count()]
}

/// The instance drawing shape `shape`'s `copy` in way `way`: its corner alone.
pub(super) const fn instance(shape: u32, way: u32, copy: u32) -> u32 {
    2 * (DRAWN_WAYS * shape + way) + copy
}

/// The first instance drawing lines, past every shape's.
pub(super) const LINED: u32 = instance(SHAPE_COUNT, 0, 0);

/// Where instance `at` puts what it draws: a shape's, and then a width's lines.
pub(super) fn corner(at: u32) -> [f32; 2] {
    if at >= LINED {
        return [0.0, f32::from(narrow(at - LINED) * APART)];
    }
    let [way, shape, copy] = [at / 2 % DRAWN_WAYS, at / 2 / DRAWN_WAYS, at % 2].map(narrow);
    [
        f32::from(way * WIDE),
        f32::from(shape * TALL + copy * HALF_TALL),
    ]
}

/// The vertex stage: each corner where its instance puts it, a point a pixel
/// wide, and its own number and its instance's passed on.
fn numbering() -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (float, int, uint) = (b.float(32)?, b.int(32, true)?, b.int(32, false)?);
    let (v4, v2uint) = (b.vector(float, 4)?, b.vector(uint, 2)?);
    let (input, output) = (StorageClass::INPUT, StorageClass::OUTPUT);
    let inputs = Inputs::new(&mut b)?;
    let numbers = [BuiltIn::VERTEX_INDEX, BuiltIn::INSTANCE_INDEX];
    let numbers = [
        built_in(&mut b, (input, int), numbers[0])?,
        built_in(&mut b, (input, int), numbers[1])?,
    ];
    let position = built_in(&mut b, (output, v4), BuiltIn::POSITION)?;
    let size = built_in(&mut b, (output, float), BuiltIn::POINT_SIZE)?;
    let passed = flat(&mut b, (output, v2uint), 0)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let given = inputs.read(f)?;
        let place = in_clip_space(f, (VIEWED, given.pixel), (given.depth, None))?;
        f.emit(Op::STORE, &[position, place])?;
        let one = f.module().real(1.0)?;
        f.emit(Op::STORE, &[size, one])?;
        let mut words = [one; 2];
        for (word, number) in words.iter_mut().zip(numbers) {
            let number = f.op(Op::LOAD, int, &[number])?;
            *word = f.op(Op::BITCAST, uint, &[number])?;
        }
        let given = f.op(Op::COMPOSITE_CONSTRUCT, v2uint, &words)?;
        f.emit(Op::STORE, &[passed, given])?;
        f.emit(Op::RETURN, &[])
    })?;
    let interface = [&inputs.0[..], &numbers, &[position, size, passed]];
    b.entry_point(ExecutionModel::VERTEX, main, "main", &interface.concat())?;
    b.finish()
}

/// The fragment stage: the numbers passed on, whether it faces the front, and
/// one.
fn numbered() -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (uint, boolean) = (b.int(32, false)?, b.boolean()?);
    let (v2uint, v4uint) = (b.vector(uint, 2)?, b.vector(uint, 4)?);
    let input = StorageClass::INPUT;
    let passed = flat(&mut b, (input, v2uint), 0)?;
    let faces = built_in(&mut b, (input, boolean), BuiltIn::FRONT_FACING)?;
    let written = located(&mut b, (StorageClass::OUTPUT, v4uint), 0)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f: &mut Function<'_>, _: &[Id]| {
        let numbers = f.op(Op::LOAD, v2uint, &[passed])?;
        let front = f.op(Op::LOAD, boolean, &[faces])?;
        let (one, nought) = (f.module().uint(1)?, f.module().uint(0)?);
        let front = f.op(Op::SELECT, uint, &[front, one, nought])?;
        let shown = f.op(Op::COMPOSITE_CONSTRUCT, v4uint, &[numbers, front, one])?;
        f.emit(Op::STORE, &[written, shown])?;
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(
        ExecutionModel::FRAGMENT,
        main,
        "main",
        &[passed, faces, written],
    )?;
    b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
    b.finish()
}

/// The bytes of one of a triangle's corners: its place, and what it is given.
const REACHING_STRIDE: u32 = 20;

/// The vertex stage of the triangles cut: each corner where it is given, and what
/// it is given and its number passed on.
fn reaching() -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (float, int, uint) = (b.float(32)?, b.int(32, true)?, b.int(32, false)?);
    let v4 = b.vector(float, 4)?;
    let (input, output) = (StorageClass::INPUT, StorageClass::OUTPUT);
    let place = located(&mut b, (input, v4), 0)?;
    let given = located(&mut b, (input, float), 1)?;
    let number = built_in(&mut b, (input, int), BuiltIn::VERTEX_INDEX)?;
    let position = built_in(&mut b, (output, v4), BuiltIn::POSITION)?;
    let varied = located(&mut b, (output, float), 0)?;
    let numbered = flat(&mut b, (output, uint), 1)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let place = f.op(Op::LOAD, v4, &[place])?;
        f.emit(Op::STORE, &[position, place])?;
        let given = f.op(Op::LOAD, float, &[given])?;
        f.emit(Op::STORE, &[varied, given])?;
        let number = f.op(Op::LOAD, int, &[number])?;
        let number = f.op(Op::BITCAST, uint, &[number])?;
        f.emit(Op::STORE, &[numbered, number])?;
        f.emit(Op::RETURN, &[])
    })?;
    let interface = [place, given, number, position, varied, numbered];
    b.entry_point(ExecutionModel::VERTEX, main, "main", &interface)?;
    b.finish()
}

/// How many depths a triangle cut is told apart by.
pub(super) const DEPTHS: f32 = 16.0;

/// The fragment stage of the triangles cut: what varies, the fragment's depth,
/// the number passed on and whether it faces the front.
fn cut() -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (float, uint, boolean) = (b.float(32)?, b.int(32, false)?, b.boolean()?);
    let (v4, v4uint) = (b.vector(float, 4)?, b.vector(uint, 4)?);
    let input = StorageClass::INPUT;
    let varied = located(&mut b, (input, float), 0)?;
    let numbered = flat(&mut b, (input, uint), 1)?;
    let place = built_in(&mut b, (input, v4), BuiltIn::FRAG_COORD)?;
    let faces = built_in(&mut b, (input, boolean), BuiltIn::FRONT_FACING)?;
    let written = located(&mut b, (StorageClass::OUTPUT, v4uint), 0)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let varied = f.op(Op::LOAD, float, &[varied])?;
        let varied = f.op(Op::CONVERT_F_TO_U, uint, &[varied])?;
        let place = f.op(Op::LOAD, v4, &[place])?;
        let depth = part(f, float, place, 2)?;
        let depths = f.module().real(DEPTHS)?;
        let depth = f.op(Op::F_MUL, float, &[depth, depths])?;
        let depth = f.op(Op::CONVERT_F_TO_U, uint, &[depth])?;
        let number = f.op(Op::LOAD, uint, &[numbered])?;
        let front = f.op(Op::LOAD, boolean, &[faces])?;
        let (one, nought) = (f.module().uint(1)?, f.module().uint(0)?);
        let front = f.op(Op::SELECT, uint, &[front, one, nought])?;
        let shown = f.op(
            Op::COMPOSITE_CONSTRUCT,
            v4uint,
            &[varied, depth, number, front],
        )?;
        f.emit(Op::STORE, &[written, shown])?;
        f.emit(Op::RETURN, &[])
    })?;
    let interface = [varied, numbered, place, faces, written];
    b.entry_point(ExecutionModel::FRAGMENT, main, "main", &interface)?;
    b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
    b.finish()
}

/// The viewport of triangle `at`.
fn cell(at: u16) -> Viewport {
    let side = f32::from(CELL);
    Viewport {
        x: f32::from(at % CELLS) * side,
        y: f32::from(at / CELLS) * side,
        width: side,
        height: side,
        ..VIEW
    }
}

/// The triangles, each through a viewport of its own.
fn triangles_cut(work: &Work<'_>) -> Result<Vec<Picture>, Error> {
    let stages = [
        module(work.context, reaching())?,
        module(work.context, cut())?,
    ];
    let pipeline = work.varied(&Fixed {
        shades: Shades::Both(&stages[0], &stages[1]),
        vertex_buffers: &[VertexBuffer {
            stride: REACHING_STRIDE,
            step: VertexStep::Vertex,
            attributes: &[
                attribute(0, Format::Rgba32Float, 0),
                attribute(1, Format::R32Float, 16),
            ],
        }],
        rasterization: UNCULLED,
        ..Fixed::plain(Topology::Triangles, &[whole(MEASURED)])
    })?;
    let mut words = Vec::new();
    for (corners, given) in REACHING {
        for ([x, y, depth, away], given) in corners.into_iter().zip(given) {
            let [x, y] = [x, y].map(|at| at * 2.0 / f32::from(CELL) - 1.0);
            words.extend([x * away, y * away, depth * away, away, given].map(f32::to_bits));
        }
    }
    let (_memory, corners) = work.holding(&bytes_of(&words), BufferUsage::VERTEX)?;
    work.measured(CUT, |drawer| {
        for at in 0..CELLS * CELLS {
            let through = Through {
                viewport: cell(at),
                ..PLAINLY
            };
            let first = 3 * u32::from(at);
            drawer.draw(
                &through.draw(&pipeline, &[(&corners, 0)]),
                first..first + 3,
                0..1,
            )?;
        }
        Ok(())
    })
}

/// The indices before the first shape's in either buffer, in bytes: so the
/// first drawn is never the buffer's own.
const BEFORE: u64 = 4;

/// What draws the shapes.
struct Shaper<'w> {
    work: &'w Work<'w>,
    stages: [ShaderModule; 2],
    corners: Held,
    lines: Held,
    instances: Held,
    narrow: Held,
    wide: Held,
}

impl<'w> Shaper<'w> {
    fn new(work: &'w Work<'w>) -> Result<Self, Error> {
        let corners = |corners: &mut dyn Iterator<Item = [f32; 2]>| {
            let words: Vec<u32> = corners.flatten().map(f32::to_bits).collect();
            work.holding(&bytes_of(&words), BufferUsage::VERTEX)
        };
        let mut shapes = SHAPES
            .iter()
            .flat_map(|shape| shape.corners().chain(shape.corners().rev()));
        let placed = (0..LINED + count(&WIDTHS[0].1)).map(|at| {
            let [left, top] = corner(at);
            Instance {
                rect: [left, top, 1.0, 1.0],
                colour: [0.0; 4],
                depth: 0.5,
            }
        });
        let indices = || SHAPES.iter().flat_map(Shape::indices);
        let narrow: Vec<u8> = core::iter::repeat_n(None, 2)
            .chain(indices().map(|at| at.and_then(|at| u16::try_from(at).ok())))
            .flat_map(|at| at.unwrap_or(u16::MAX).to_le_bytes())
            .collect();
        let wide: Vec<u8> = core::iter::once(None)
            .chain(indices())
            .flat_map(|at| at.unwrap_or(u32::MAX).to_le_bytes())
            .collect();
        Ok(Self {
            work,
            stages: [
                module(work.context, numbering())?,
                module(work.context, numbered())?,
            ],
            corners: corners(&mut shapes)?,
            lines: corners(&mut LINES.into_iter())?,
            instances: work.hold(placed)?,
            narrow: work.holding(&narrow, BufferUsage::INDEX)?,
            wide: work.holding(&wide, BufferUsage::INDEX)?,
        })
    }

    /// A pipeline drawing `topology`, begun afresh where `restart`, its lines
    /// `width` pixels wide.
    fn pipeline(
        &self,
        (topology, restart): (Topology, bool),
        width: u16,
    ) -> Result<RenderPipeline, Error> {
        let [vertex, fragment] = &self.stages;
        self.work.varied(&Fixed {
            shades: Shades::Both(vertex, fragment),
            restart,
            rasterization: Rasterization {
                line_width: f32::from(width),
                ..UNCULLED
            },
            ..Fixed::plain(topology, &[whole(MEASURED)])
        })
    }

    /// Every shape, each way it is drawn.
    fn shapes(&self) -> Result<Vec<Picture>, Error> {
        let mut pipelines = Vec::new();
        for shape in &SHAPES {
            let topology = shape.topology;
            pipelines.push([
                self.pipeline((topology, false), 1)?,
                self.pipeline((topology, restarts(topology)), 1)?,
            ]);
        }
        let bound = from_instance((&self.corners.1, &self.instances), 0);
        self.work.measured(SHAPED, |drawer| {
            let mut from = 0;
            for (at, (shape, [counted, indexed])) in (0..).zip(SHAPES.iter().zip(&pipelines)) {
                let [forwards, backwards] = starts(at);
                let named = shape.count() + u32::from(restarts(shape.topology));
                // Counted, a strip or fan has no second part.
                let corners = if restarts(shape.topology) {
                    count(shape.first)
                } else {
                    shape.count()
                };
                for (way, (format, copies)) in (0..).zip(WAYS) {
                    let first = instance(at, way, 0);
                    let instances = first..first + copies;
                    let Some(format) = format else {
                        let drawn = PLAINLY.draw(counted, &bound);
                        drawer.draw(&drawn, forwards..forwards + corners, instances)?;
                        continue;
                    };
                    let (_, buffer) = match format {
                        IndexFormat::U16 => &self.narrow,
                        IndexFormat::U32 => &self.wide,
                    };
                    let indices = Indices {
                        buffer,
                        offset: BEFORE,
                        format,
                    };
                    let base = i32::try_from(backwards).map_err(|_| Error::TooLarge)?;
                    drawer.draw_indexed(
                        &PLAINLY.draw(indexed, &bound),
                        &indices,
                        (from..from + named, base),
                        instances,
                    )?;
                }
                from += named;
            }
            Ok(())
        })
    }

    /// Lines of each of `widths`, one width's below the last's.
    fn lines(&self, (name, widths): Widths) -> Result<Vec<Picture>, Error> {
        let pipelines: Vec<RenderPipeline> = widths
            .iter()
            .map(|&width| self.pipeline((Topology::Lines, false), width))
            .collect::<Result<_, _>>()?;
        let bound = from_instance((&self.lines.1, &self.instances), 0);
        self.work.measured(name, |drawer| {
            for (at, pipeline) in (LINED..).zip(&pipelines) {
                let drawn = PLAINLY.draw(pipeline, &bound);
                drawer.draw(&drawn, 0..count(&LINES), at..at + 1)?;
            }
            Ok(())
        })
    }
}

/// Every shape, and the lines as wide as the device draws them.
pub(super) fn pictures(work: &Work<'_>, left: &mut Vec<Picture>) -> Result<(), Error> {
    if !work.states(MEASURED, asked(1)) {
        return Ok(());
    }
    let shaper = Shaper::new(work)?;
    left.extend(shaper.shapes()?);
    for widths in WIDTHS {
        let widest = widths.1.into_iter().max().unwrap_or(1);
        if work.offers(Features::WIDE_LINES) && work.limits().max_line_width >= u32::from(widest) {
            left.extend(shaper.lines(widths)?);
        }
    }
    left.extend(triangles_cut(work)?);
    Ok(())
}

#[cfg(test)]
#[path = "shapes_tests.rs"]
mod tests;
