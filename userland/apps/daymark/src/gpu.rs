//! The engine: the scene kept in a device's memory, and each frame of it drawn.
//!
//! A frame's sea and sky are written where the device reads them and carried into images.
//! The tower is drawn as the light sees it, for its shadow; the land and all on it as the
//! sea mirrors them, three eighths as large each way; and then all of the scene in one pass, four
//! samples to a pixel. What is bright of that is gathered smaller and smaller and spread
//! back as its glow, and streamed from the sun, and all of it is brought within what a
//! screen shows as it is laid over the window.

mod lasting;
mod moving;
mod programs;
mod targets;
mod words;

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::Cell;
use core::ops::Range;

use tairix_collections::try_arc;
use tairix_gpu::kit::{
    flat, nearness, whole, Frames, Kit, Picture, Program, BLACK, FARTHEST, ONCE,
};
use tairix_gpu::{
    AddressMode, BindSet, Buffer, ClearValue, ColourAttachment, CommandBuffer, CompareOp, Context,
    DepthStencilAttachment, Device, Draw, Drawer, Error, Filter, Format, FormatFeatures, ImageDesc,
    ImageUsage, ImageView, Load, Pass, Queue, Rect, Sampler, SamplerDesc, Viewport,
};
use tairix_shaders::draws::COVERED;

use self::lasting::{Carried, Lasting, Shape};
use self::moving::{Grade, Moving};
use self::programs::Programs;
pub use self::targets::Targets;
pub use self::words::Words;
use crate::cast;
use crate::crag::CUTS;
use crate::grade::Mixed;
use crate::journey::BEAMS;
use crate::scene::{over, Frame, Stock, Told};
use crate::shaders::{finish::Finish, glow::Made, View, BEAM_CORNERS, GULLS, GULL_CORNERS};
use crate::turf;

/// The samples each pixel of the scene is drawn by.
const SAMPLES: u32 = 4;

/// How the scene's light is held on its way to the window, and what the sea mirrors: as no
/// brighter than white, or a lamp seen in a few pixels of it would be as many hard specks.
const LIGHT: Format = Format::Rg11B10Float;
const MIRROR: Format = Format::Rgba8UnormSrgb;

/// The texels a side of each of the two squares the light sees, which lie beside each other
/// on one picture, and how their depths are.
const CAST_SIDE: u32 = cast::SIDE as u32;
const CAST_DEPTHS: Format = Format::Depth16Unorm;

/// What the scene's images are read by, and what those drawn in are asked for beside it.
const READ: FormatFeatures = FormatFeatures::SAMPLED.with(FormatFeatures::FILTERED);
const DRAWN: FormatFeatures = READ.with(FormatFeatures::COLOR_ATTACHMENT);

/// The formats they are held in but for the scene's own depths, and what each is asked for.
const ASKED: [(Format, FormatFeatures); 9] = [
    (
        LIGHT,
        DRAWN
            .with(FormatFeatures::BLENDED)
            .with(FormatFeatures::MULTISAMPLED)
            .with(FormatFeatures::RESOLVED),
    ),
    (MIRROR, DRAWN),
    (
        CAST_DEPTHS,
        FormatFeatures::SAMPLED.with(FormatFeatures::DEPTH_STENCIL),
    ),
    (Format::R16Unorm, READ),
    (Format::Rgba8Unorm, READ),
    (Format::R8Unorm, READ),
    (Format::Rgb10A2Unorm, READ),
    (Format::Rgba16Float, READ),
    (Format::Rgba8Snorm, READ),
];

#[derive(Debug)]
struct Samplers {
    /// What does not repeat.
    held: Sampler,
    /// What does.
    tiled: Sampler,
    /// The same, seen edge on.
    slanted: Sampler,
    /// Depths, compared.
    compared: Sampler,
}

impl Samplers {
    fn new(context: &Context) -> Result<Self, Error> {
        let tiled = SamplerDesc {
            address: [AddressMode::Repeat; 3],
            ..SamplerDesc::LINEAR
        };
        Ok(Self {
            held: context.create_sampler(&SamplerDesc::LINEAR)?,
            tiled: context.create_sampler(&tiled)?,
            slanted: context.create_sampler(&SamplerDesc {
                max_anisotropy: 2,
                ..tiled
            })?,
            compared: context.create_sampler(&SamplerDesc {
                compare: Some(CompareOp::GreaterOrEqual),
                mag_filter: Filter::Nearest,
                min_filter: Filter::Nearest,
                mipmap_filter: Filter::Nearest,
                ..SamplerDesc::LINEAR
            })?,
        })
    }
}

/// What frames are drawn by, and what the images they are drawn in are made by: on
/// whichever thread has no frame to answer for.
pub struct Passes {
    kit: Kit,
    programs: Programs,
    samplers: Samplers,
    grade: Grade,
    depth: Format,
    format: Format,
}

impl core::fmt::Debug for Passes {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Passes").finish_non_exhaustive()
    }
}

impl Passes {
    /// What draws the scene on `device` in `context`, for a window whose frames are encoded
    /// as `format`: it waits for the device to take every program, and wants nothing of the
    /// scene, which may be made meanwhile.
    ///
    /// # Errors
    ///
    /// The device's refusal of whatever it cannot draw with.
    pub fn new((device, context): (&Device, &Arc<Context>), format: Format) -> Result<Self, Error> {
        let kit = Kit::new(device, context)?;
        let depth = nearness(device)?;
        Ok(Self {
            programs: Programs::new(&kit, depth, format)?,
            samplers: Samplers::new(context)?,
            grade: Grade::new(&kit)?,
            kit,
            depth,
            format,
        })
    }

    /// Images to draw frames `extent` pixels across and down in.
    ///
    /// # Errors
    ///
    /// The device's refusal of an image or its memory.
    pub fn targets(&self, extent: (u32, u32)) -> Result<Box<Targets>, Error> {
        Box::try_new(Targets::new(self, extent)?).map_err(|_| Error::OutOfMemory)
    }

    /// An image `size` pixels across and down that frames are drawn onto as they are onto a
    /// window.
    ///
    /// # Errors
    ///
    /// The device's refusal of it or its memory.
    pub fn canvas(&self, size: (u32, u32)) -> Result<Picture, Error> {
        self.kit.picture(&ImageDesc {
            usage: ImageUsage::COLOR_ATTACHMENT.with(ImageUsage::TRANSFER_SRC),
            ..flat(size, self.format)
        })
    }
}

/// What a frame is drawn by, in the order it is: each over what those before it left.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Part {
    /// Its sea and sky carried into the images the rest read.
    Carried,
    /// What the light sees, for shadows.
    Shadows,
    /// What the sea mirrors.
    Mirrored,
    /// The scene's pass, and nothing in it.
    Opened,
    /// What hides the rest of it, its depths alone.
    Hides,
    /// The tower.
    Tower,
    /// The rocks.
    Rocks,
    /// The blades of turf.
    Turf,
    /// The sea.
    Sea,
    /// The land.
    Land,
    /// The gulls.
    Gulls,
    /// The far coast.
    Far,
    /// The sky.
    Sky,
    /// The stars, the moon and the lamp's beams.
    Lights,
    /// What glows, and the shafts of the sun.
    Glow,
    /// All of it graded onto the window.
    Finished,
}

impl Part {
    /// Every one, in order.
    pub const ALL: [Self; 16] = [
        Self::Carried,
        Self::Shadows,
        Self::Mirrored,
        Self::Opened,
        Self::Hides,
        Self::Tower,
        Self::Rocks,
        Self::Turf,
        Self::Sea,
        Self::Land,
        Self::Gulls,
        Self::Far,
        Self::Sky,
        Self::Lights,
        Self::Glow,
        Self::Finished,
    ];

    /// What it is called.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Carried => "sea and sky carried in",
            Self::Shadows => "shadows",
            Self::Mirrored => "reflections",
            Self::Opened => "the empty scene",
            Self::Hides => "what hides the rest",
            Self::Tower => "lighthouse",
            Self::Rocks => "rocks",
            Self::Turf => "grass blades",
            Self::Land => "land",
            Self::Gulls => "gulls",
            Self::Sea => "sea",
            Self::Far => "far coast",
            Self::Sky => "sky",
            Self::Lights => "stars, moon and lamp",
            Self::Glow => "glow",
            Self::Finished => "grading",
        }
    }
}

/// The engine.
pub struct Engine {
    passes: Arc<Passes>,
    lasting: Lasting,
    cast: Picture,
    frames: Frames,
    moving: Vec<Moving>,
    /// What the grade the device has is mixed of.
    mixed: Option<Mixed>,
    targets: Option<Box<Targets>>,
    /// The triangles of the last frame.
    triangles: u64,
    /// The last part frames are drawn by.
    upto: Part,
}

impl core::fmt::Debug for Engine {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Engine").finish_non_exhaustive()
    }
}

/// What the sea mirrors is drawn over nothing, which lets the sky show.
const NOTHING: Load = Load::Clear(ClearValue::Float([0.0; 4]));

/// The vertices of a square's strip.
const SQUARE: u32 = 4;

impl Engine {
    /// Whether `device` has what the scene is held and drawn in.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] where it has not.
    pub fn suits(device: &Device) -> Result<(), Error> {
        let depths = (nearness(device)?, FormatFeatures::MULTISAMPLED);
        let formats = &device.info().formats;
        ASKED
            .into_iter()
            .chain([depths])
            .all(|(format, asked)| formats.get(format).contains(asked))
            .then_some(())
            .ok_or(Error::Unsupported)
    }

    /// An engine drawing the scene `stock` is of on `device` in `context`, for a window whose
    /// frames are encoded as `format`.
    ///
    /// # Errors
    ///
    /// The device's refusal of whatever it cannot draw with, or has no memory for.
    pub fn new(
        (device, context): (&Device, &Arc<Context>),
        format: Format,
        stock: &Stock,
    ) -> Result<Self, Error> {
        Self::of(Passes::new((device, context), format)?, stock)
    }

    /// One drawing the scene `stock` is of by `passes`.
    ///
    /// # Errors
    ///
    /// As [`Self::new`].
    pub fn of(passes: Passes, stock: &Stock) -> Result<Self, Error> {
        let kit = &passes.kit;
        // The first of them carries the scene to the device.
        let mut frames = Frames::new(kit)?;
        let at = frames.free(kit, 0)?;
        let turn = frames.turn(at).ok_or(Error::Stale)?;
        let mut carried = Carried::new(kit, &mut turn.commands);
        let lasting = Lasting::new(&mut carried, stock)?;
        let read = carried.held();
        frames.queue(kit, at)?;
        frames.finish(kit)?;
        drop(read);
        let cast = kit.picture(&ImageDesc {
            usage: ImageUsage::DEPTH_STENCIL_ATTACHMENT.with(ImageUsage::SAMPLED),
            ..flat((2 * CAST_SIDE, CAST_SIDE), CAST_DEPTHS)
        })?;
        Ok(Self {
            frames,
            passes: try_arc(passes).map_err(|_| Error::OutOfMemory)?,
            lasting,
            cast,
            moving: Vec::new(),
            mixed: None,
            targets: None,
            triangles: 0,
            upto: Part::Finished,
        })
    }

    /// What its frames are drawn by.
    #[must_use]
    pub const fn passes(&self) -> &Arc<Passes> {
        &self.passes
    }

    /// The queue its frames are drawn on.
    #[must_use]
    pub fn queue(&self) -> &Queue {
        self.passes.kit.queue()
    }

    /// The size its frames are drawn at, once there are images to draw them in.
    #[must_use]
    pub fn fitted(&self) -> Option<(u32, u32)> {
        self.targets.as_ref().map(|targets| targets.extent())
    }

    /// Draw frames in `targets` from here on, answering those they were drawn in.
    pub fn fit(&mut self, targets: Box<Targets>) -> Option<Box<Targets>> {
        self.targets.replace(targets)
    }

    /// Have nothing to draw frames in, answering what they were drawn in.
    pub fn unfit(&mut self) -> Option<Box<Targets>> {
        self.targets.take()
    }

    /// Wait until no more than the last `behind` of the frames queued are still to be drawn.
    ///
    /// # Errors
    ///
    /// The device's loss, or its taking longer than any frame may.
    pub fn leave(&self, behind: u64) -> Result<(), Error> {
        self.frames.leave(&self.passes.kit, behind)
    }

    /// Have frames from here on drawn by no part after `part`, so what each takes can be told:
    /// what they show is no scene until all are drawn again.
    pub const fn draw_upto(&mut self, part: Part) {
        self.upto = part;
    }

    /// The triangles all that is in the last frame was drawn by, in all its passes: those
    /// that cover a whole picture, one a pass, are not counted.
    #[must_use]
    pub const fn triangles(&self) -> u64 {
        self.triangles
    }

    /// Queue the drawing of `frame` onto `window`, a view of an image `size` pixels across
    /// and down, with `words` laid over it.
    ///
    /// # Errors
    ///
    /// [`Error::Shape`] where the frame was not worked out or there is nothing to draw it
    /// in, and the device's refusal of its memory or its work.
    pub fn draw(
        &mut self,
        frame: &Frame,
        (window, size): (&ImageView, (u32, u32)),
        words: Option<&mut Words>,
    ) -> Result<(), Error> {
        let Self {
            passes,
            lasting,
            cast,
            frames,
            moving,
            mixed,
            targets,
            triangles,
            upto,
        } = self;
        let passes = &**passes;
        let (kit, programs) = (&passes.kit, &passes.programs);
        let targets = targets.as_mut().ok_or(Error::Shape)?;
        let told = frame.told.as_ref().ok_or(Error::Shape)?;
        let done = frames.done()?;
        let at = frames.free(kit, done)?;
        let held = (passes, &*lasting, &*cast);
        provide(held, (moving, targets), (at, frame.sea_side))?;
        let (moving, targets) = (&moving[at], &*targets);

        let turn = frames.turn(at).ok_or(Error::Stale)?;
        turn.staged.begin();
        let staged = &mut turn.staged;
        let mut stage = |singles: &[f32]| {
            let start = staged.len();
            staged.words(singles.iter().map(|part| part.to_bits()))?;
            Ok::<_, Error>(start)
        };
        let mut starts = Starts {
            mirrored: stage(frame.mirrored.as_flattened())?,
            standing: stage(frame.standing.as_flattened())?,
            rocks: stage(frame.rocks.lying.as_flattened())?,
            sea: stage(&told.sea)?,
            ..Starts::default()
        };
        for (start, casting) in starts.casting.iter_mut().zip(&frame.casting) {
            *start = stage(casting.lying.as_flattened())?;
        }
        let lists = frame.patches.iter().flatten();
        for (start, list) in starts.patches.iter_mut().flatten().zip(lists) {
            *start = stage(list.as_flattened())?;
        }
        let lists = frame.turf.0.iter().flatten();
        for (start, list) in starts.turf.iter_mut().flatten().zip(lists) {
            *start = stage(list.as_flattened())?;
        }
        let mut words = words;
        let said = words.as_mut().map_or(Ok(0), |words| words.stage(staged))?;
        let drawing = Drawing {
            programs,
            lasting,
            moving,
            sea: &targets.seas[at],
            targets,
            frame,
            told,
            night: usize::from(told.night),
            push: told.view.bytes(),
            staged: turn.staged.write(kit)?,
            starts,
            triangles: Cell::new(0),
            upto: *upto,
        };
        let commands = &mut turn.commands;
        commands.clear();
        moving.carry(frame, (&passes.grade, *mixed), commands)?;
        if let Some(words) = words.as_ref() {
            words.carry(commands, (drawing.staged, said))?;
        }
        if drawing.by(Part::Shadows) {
            drawing.cast(commands, cast)?;
        }
        if drawing.by(Part::Mirrored) {
            drawing.mirror(commands)?;
        }
        if drawing.by(Part::Opened) {
            drawing.scene(commands)?;
        }
        if drawing.by(Part::Glow) {
            drawing.glow(commands)?;
        }
        if drawing.by(Part::Finished) {
            drawing.finish(commands, (window, size), words.as_deref())?;
        }
        *triangles = drawing.triangles.get();
        frames.queue(kit, at)?;
        // What it carries is the device's from here on, and not where it was refused.
        *mixed = frame.mixed;
        if let Some(words) = words {
            words.arrived();
        }
        Ok(())
    }
}

/// Make the images the frame in turn `at` has its sea, summed at `side`, and its sky in, and
/// bind all its sea reads of `targets`, where either is yet to be.
fn provide(
    (passes, lasting, cast): (&Passes, &Lasting, &Picture),
    (moving, targets): (&mut Vec<Moving>, &mut Targets),
    (at, side): (usize, usize),
) -> Result<(), Error> {
    while moving.len() <= at {
        moving.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
        moving.push(Moving::new((passes, lasting, cast), side)?);
    }
    while targets.seas.len() <= at {
        let next = &moving[targets.seas.len()];
        let sea = next.sea((passes, lasting), &targets.mirror.picture)?;
        targets
            .seas
            .try_reserve(1)
            .map_err(|_| Error::OutOfMemory)?;
        targets.seas.push(sea);
    }
    Ok(())
}

/// What one frame is drawn from.
struct Drawing<'e> {
    programs: &'e Programs,
    lasting: &'e Lasting,
    moving: &'e Moving,
    /// What the sea reads.
    sea: &'e BindSet,
    targets: &'e Targets,
    frame: &'e Frame,
    told: &'e Told,
    /// Which of each pair of programs is the hour's: by day, or by night.
    night: usize,
    push: [u8; crate::shaders::View::BYTES],
    staged: &'e Buffer,
    starts: Starts,
    /// The triangles of the shapes drawn so far.
    triangles: Cell<u64>,
    upto: Part,
}

/// Where each list starts in what a frame stages: the land's patches, those the sea mirrors,
/// the tower and the moon, the rocks, what the sea is told, the squares of turf, and the rocks
/// that cast shadows.
#[derive(Default)]
struct Starts {
    patches: [[u64; 2]; 2],
    mirrored: u64,
    standing: u64,
    rocks: u64,
    sea: u64,
    turf: [[u64; 2]; turf::COUNT],
    casting: [u64; 2],
}

/// `draw` in the square numbered `at` of those the light sees.
fn beside(draw: Draw<'_>, at: u8) -> Draw<'_> {
    let x = u32::from(at) * CAST_SIDE;
    Draw {
        viewport: Viewport {
            x: f32::from(at) * f32::from(cast::SIDE),
            ..draw.viewport
        },
        scissor: Rect { x, ..draw.scissor },
        ..draw
    }
}

/// How many bytes where one shape stands takes.
const STANDING: u64 = 32;

impl Drawing<'_> {
    /// Whether the frame is drawn by `part`.
    fn by(&self, part: Part) -> bool {
        part <= self.upto
    }

    /// Count `each` triangles drawn `times` over.
    fn note(&self, each: u32, times: u32) {
        let drawn = u64::from(each) * u64::from(times);
        self.triangles.set(self.triangles.get() + drawn);
    }

    /// `times` strips of `corners`, by `draw`.
    fn strips(
        &self,
        drawer: &mut Drawer<'_>,
        draw: &Draw<'_>,
        (corners, times): (u32, u32),
    ) -> Result<(), Error> {
        self.note(corners.saturating_sub(2), times);
        drawer.draw(draw, 0..corners, 0..times)
    }

    /// So many of the triangles `corners` of `shape` name, by `draw`.
    fn shape(
        &self,
        drawer: &mut Drawer<'_>,
        draw: &Draw<'_>,
        (shape, corners): (&Shape, Range<u32>),
        count: u32,
    ) -> Result<(), Error> {
        self.note((corners.end - corners.start) / 3, count);
        drawer.draw_indexed(draw, &shape.order(), (corners, 0), 0..count)
    }

    /// `count` of `shape` by `program`, each where what is staged `from` there says it stands.
    fn stand(
        &self,
        drawer: &mut Drawer<'_>,
        (program, extent): (&Program, (u32, u32)),
        (shape, corners, set): (&Shape, Range<u32>, &BindSet),
        (from, count): (u64, u32),
    ) -> Result<(), Error> {
        let vertices = [(shape.vertices.buffer(), 0), (self.staged, from)];
        let sets = [set];
        let draw = program.over(extent, (&sets, &self.push), &vertices);
        self.shape(drawer, &draw, (shape, corners), count)
    }

    fn tower(&self, drawer: &mut Drawer<'_>, painted: (&Program, (u32, u32))) -> Result<(), Error> {
        let tower = &self.lasting.tower;
        let shape = (tower, 0..tower.count, &self.moving.painted);
        self.stand(drawer, painted, shape, (self.starts.standing, 1))
    }

    /// What the light sees: the finer of its squares where anything throws a shadow in it, and
    /// the wider beside it.
    fn cast(&self, commands: &mut CommandBuffer, cast: &Picture) -> Result<(), Error> {
        let pass = Pass {
            colour: &[],
            depth_stencil: Some(DepthStencilAttachment {
                view: cast.view(),
                depth_load: FARTHEST,
                stencil_load: FARTHEST,
            }),
            area: whole((2 * CAST_SIDE, CAST_SIDE)),
        };
        let near = self.told.near.map(|cast| {
            let view = self.told.view;
            View { cast, ..view }.bytes()
        });
        commands.render_pass(&pass, |drawer| {
            let squares = [near.as_ref(), Some(&self.push)];
            let casting = self.frame.casting.iter().zip(self.starts.casting);
            for ((push, (casting, mut from)), at) in squares.into_iter().zip(casting).zip(0..) {
                let Some(push) = push else {
                    continue;
                };
                let (programs, lasting) = (self.programs, self.lasting);
                let mut drawn =
                    |program: &Program, (shape, corners): (&Shape, _), (start, count)| {
                        let vertices = [(shape.vertices.buffer(), 0), (self.staged, start)];
                        let draw = program.over((CAST_SIDE, CAST_SIDE), (&[], push), &vertices);
                        self.shape(drawer, &beside(draw, at), (shape, corners), count)
                    };
                let tower = (&lasting.tower, 0..lasting.tower.count);
                drawn(&programs.cast, tower, (self.starts.standing, 1))?;
                for run in &casting.runs {
                    let shape = &lasting.rocks[run.kind.shape][run.kind.cut];
                    let corners = shape.way(run.kind.way);
                    drawn(&programs.rock_cast, (shape, corners), (from, run.count))?;
                    from += u64::from(run.count) * STANDING;
                }
            }
            Ok(())
        })
    }

    /// The land's patches laid from `start` on.
    fn patches(
        &self,
        drawer: &mut Drawer<'_>,
        (program, extent, set): (&Program, (u32, u32), &BindSet),
        (start, count): (u64, usize),
    ) -> Result<(), Error> {
        let count = u32::try_from(count).map_err(|_| Error::TooMany)?;
        if count == 0 {
            return Ok(());
        }
        let patch = &self.lasting.patch;
        let vertices = [(patch.vertices.buffer(), 0), (self.staged, start)];
        let sets = [set];
        let draw = program.over(extent, (&sets, &self.push), &vertices);
        self.shape(drawer, &draw, (patch, 0..patch.count), count)
    }

    /// The rocks in view, each cut's by what `of` answers for it: the program, and the cut
    /// it is drawn by, or none where that is past the last.
    fn rocks<'p>(
        &self,
        drawer: &mut Drawer<'_>,
        extent: (u32, u32),
        of: impl Fn(usize) -> (&'p Program, usize),
    ) -> Result<(), Error> {
        let mut from = self.starts.rocks;
        for run in &self.frame.rocks.runs {
            let (program, by) = of(run.kind.cut);
            if let Some(shape) = self.lasting.rocks[run.kind.shape].get(by) {
                let shape = (shape, shape.way(run.kind.way), &self.moving.rocks);
                self.stand(drawer, (program, extent), shape, (from, run.count))?;
            }
            from += u64::from(run.count) * STANDING;
        }
        Ok(())
    }

    /// What the sea mirrors.
    fn mirror(&self, commands: &mut CommandBuffer) -> Result<(), Error> {
        let mirror = &self.targets.mirror;
        let [whole_of, ..] = &mirror.levels[..] else {
            return Err(Error::Stale);
        };
        let extent = whole_of.extent;
        let pass = Pass {
            colour: &[ColourAttachment {
                view: &whole_of.view,
                resolve: None,
                load: NOTHING,
            }],
            depth_stencil: Some(DepthStencilAttachment {
                view: mirror.depths.view(),
                depth_load: FARTHEST,
                stencil_load: FARTHEST,
            }),
            area: whole(extent),
        };
        let programs = self.programs;
        commands.render_pass(&pass, |drawer| {
            let patches = (self.starts.mirrored, self.frame.mirrored.len());
            let sunk = (&programs.mirrored_sunk, extent, &self.moving.sunk);
            self.patches(drawer, sunk, patches)?;
            self.tower(drawer, (&programs.mirrored_painted[self.night], extent))?;
            // At three eighths of the size and through the waves, the coarser cut shows as
            // much, and one a few pixels across nothing.
            let rocks = &programs.mirrored_rocks[self.night];
            self.rocks(drawer, extent, |cut| (rocks, cut + 1))?;
            let land = &programs.mirrored_land[self.night];
            self.patches(drawer, (land, extent, &self.moving.land), patches)
        })?;
        for pair in mirror.levels.windows(2) {
            let (from, to) = (&pair[0], &pair[1]);
            let told = self.making(to.extent, from.extent);
            let onto = (&to.view, to.extent, NOTHING);
            Self::make(commands, (&programs.halved, &from.read), onto, &told)?;
        }
        Ok(())
    }

    /// All of the scene.
    fn scene(&self, commands: &mut CommandBuffer) -> Result<(), Error> {
        let targets = self.targets;
        let extent = targets.extent;
        let pass = Pass {
            colour: &[ColourAttachment {
                view: targets.samples.view(),
                resolve: Some(targets.light.picture.view()),
                load: BLACK,
            }],
            depth_stencil: Some(DepthStencilAttachment {
                view: targets.depths.view(),
                depth_load: FARTHEST,
                stencil_load: FARTHEST,
            }),
            area: whole(extent),
        };
        let programs = self.programs;
        commands.render_pass(&pass, |drawer| {
            if self.by(Part::Hides) {
                let floor = programs.floor.over(extent, (&[], &self.push), &[]);
                drawer.draw(&floor, COVERED, ONCE)?;
                let lists = self.frame.patches.iter().flatten();
                for (list, &start) in lists.zip(self.starts.patches.iter().flatten()) {
                    let sunk = (&programs.sunk, extent, &self.moving.sunk);
                    self.patches(drawer, sunk, (start, list.len()))?;
                }
            }
            if self.by(Part::Tower) {
                self.tower(drawer, (&programs.painted[self.night], extent))?;
            }
            if self.by(Part::Rocks) {
                self.rocks(drawer, extent, |cut| {
                    let far = usize::from(cut > 0) + usize::from(cut + 2 >= CUTS);
                    (&programs.rocks[far][self.night], cut)
                })?;
            }
            if self.by(Part::Turf) {
                self.grass(drawer)?;
            }
            if self.by(Part::Sea) {
                self.sea(drawer)?;
            }
            if self.by(Part::Land) {
                let lists = programs.land.iter().flatten();
                let lists = lists.zip(self.frame.patches.iter().flatten());
                for ((by, list), &start) in lists.zip(self.starts.patches.iter().flatten()) {
                    let program = (&by[self.night], extent, &self.moving.land);
                    self.patches(drawer, program, (start, list.len()))?;
                }
            }
            if self.by(Part::Gulls) && self.told.view.burning() < 0.35 {
                let sets = [&self.moving.far];
                let draw = programs.gulls.over(extent, (&sets, &self.push), &[]);
                self.note(GULL_CORNERS / 3, GULLS);
                drawer.draw(&draw, 0..GULL_CORNERS, 0..GULLS)?;
            }
            if self.by(Part::Far) && self.told.far {
                let far = &self.lasting.far;
                let vertices = [(far.vertices.buffer(), 0)];
                let sets = [&self.moving.far];
                let draw = programs.far.over(extent, (&sets, &self.push), &vertices);
                self.shape(drawer, &draw, (far, 0..far.count), 1)?;
            }
            if self.by(Part::Sky) {
                let sky = (&[&self.moving.sky][..], &self.push[..]);
                drawer.draw(&programs.sky.over(extent, sky, &[]), COVERED, ONCE)?;
            }
            if self.by(Part::Lights) {
                self.lights(drawer)?;
            }
            Ok(())
        })
    }

    /// The turf near the eye.
    fn grass(&self, drawer: &mut Drawer<'_>) -> Result<(), Error> {
        let sets = [&self.moving.grass];
        let cuts = self.lasting.blades.iter();
        for ((cut, lists), starts) in cuts.zip(&self.frame.turf.0).zip(&self.starts.turf) {
            for ((by, list), &start) in self.programs.grass.iter().zip(lists).zip(starts) {
                if list.is_empty() {
                    continue;
                }
                let count = u32::try_from(list.len()).map_err(|_| Error::TooMany)?;
                let vertices = [(cut.vertices.buffer(), 0), (self.staged, start)];
                let program = &by[self.night];
                let draw = program.over(self.targets.extent, (&sets, &self.push), &vertices);
                self.shape(drawer, &draw, (cut, 0..cut.count), count)?;
            }
        }
        Ok(())
    }

    /// The sea's rings, where the water is open and then where the shore shows in it.
    fn sea(&self, drawer: &mut Drawer<'_>) -> Result<(), Error> {
        let rings = &self.lasting.rings;
        let vertices = [(rings.vertices.buffer(), 0), (self.staged, self.starts.sea)];
        let sets = [self.sea];
        for (by, runs) in self.programs.sea.iter().zip(&self.frame.rings) {
            let program = &by[self.night];
            let draw = program.over(self.targets.extent, (&sets, &self.push), &vertices);
            for &(from, to) in runs {
                self.shape(drawer, &draw, (rings, from..to), 1)?;
            }
        }
        Ok(())
    }

    /// The night's lights, where there are any.
    fn lights(&self, drawer: &mut Drawer<'_>) -> Result<(), Error> {
        let (programs, extent) = (self.programs, self.targets.extent);
        let plain = (&[][..], &self.push[..]);
        if self.told.moon {
            // It is laid as the tower is, and after it.
            let from = self.starts.standing + STANDING;
            let vertices = [(self.staged, from)];
            let moon = programs.moon.over(extent, plain, &vertices);
            self.strips(drawer, &moon, (SQUARE, 1))?;
        }
        if !self.told.night {
            return Ok(());
        }
        let vertices = [(self.lasting.stars.buffer(), 0)];
        let stars = programs.stars.over(extent, plain, &vertices);
        self.strips(drawer, &stars, (SQUARE, self.lasting.star_count))?;
        let beams = programs.beam.over(extent, plain, &[]);
        self.strips(drawer, &beams, (BEAM_CORNERS, BEAMS))?;
        let flare = programs.flare.over(extent, plain, &[]);
        self.strips(drawer, &flare, (SQUARE, 1))
    }

    /// What a program is told that makes an image of extent `made` of one of extent `of`.
    fn making(&self, made: (u32, u32), of: (u32, u32)) -> Made {
        Made {
            over: over(made),
            of: over(of),
            sun: self.told.streams,
            from: self.told.glows,
        }
    }

    /// Make an image `extent` large of another by `program`, over what `load` leaves of it.
    fn make(
        commands: &mut CommandBuffer,
        (program, set): (&Program, &BindSet),
        (view, extent, load): (&ImageView, (u32, u32), Load),
        told: &Made,
    ) -> Result<(), Error> {
        let pass = Pass {
            colour: &[ColourAttachment {
                view,
                resolve: None,
                load,
            }],
            depth_stencil: None,
            area: whole(extent),
        };
        let push = told.bytes();
        commands.render_pass(&pass, |drawer| {
            drawer.draw(&program.over(extent, (&[set], &push), &[]), COVERED, ONCE)
        })
    }

    /// Whether the sun is where its light would stream past what stands before it.
    fn streams(&self) -> bool {
        self.told.streams[2] > 0.0
    }

    /// What is bright gathered and spread, and streamed from the sun.
    fn glow(&self, commands: &mut CommandBuffer) -> Result<(), Error> {
        let (programs, targets) = (self.programs, self.targets);
        let mut from = &targets.light;
        for (at, to) in targets.glow.iter().enumerate() {
            let program = if at == 0 {
                &programs.brightest
            } else {
                &programs.gather
            };
            let onto = (to.picture.view(), to.extent, BLACK);
            let told = self.making(to.extent, from.extent);
            Self::make(commands, (program, &from.read), onto, &told)?;
            from = to;
        }
        if self.streams() {
            let [source, ..] = &targets.glow[..] else {
                return Err(Error::Stale);
            };
            let onto = (targets.shafts.view(), source.extent, BLACK);
            let told = self.making(source.extent, source.extent);
            Self::make(commands, (&programs.shafts, &source.read), onto, &told)?;
        }
        for pair in targets.glow.windows(2).rev() {
            let (to, from) = (&pair[0], &pair[1]);
            let onto = (to.picture.view(), to.extent, Load::Keep);
            let told = self.making(to.extent, from.extent);
            Self::make(commands, (&programs.spread, &from.read), onto, &told)?;
        }
        Ok(())
    }

    /// All of it over the window, `size` large, and `words` over that.
    fn finish(
        &self,
        commands: &mut CommandBuffer,
        (onto, size): (&ImageView, (u32, u32)),
        words: Option<&Words>,
    ) -> Result<(), Error> {
        let pass = Pass {
            colour: &[ColourAttachment {
                view: onto,
                resolve: None,
                load: BLACK,
            }],
            depth_stencil: None,
            area: whole(size),
        };
        let push = Finish {
            over: over(size),
            corners: 0.34,
            glow: 0.055,
        }
        .bytes();
        commands.render_pass(&pass, |drawer| {
            let sets = [&self.targets.finish];
            let finish = &self.programs.finish[usize::from(self.streams())];
            let draw = finish.over(size, (&sets, &push), &[]);
            drawer.draw(&draw, COVERED, ONCE)?;
            words.map_or(Ok(()), |words| words.lay(drawer, size))
        })
    }
}

#[cfg(test)]
#[path = "gpu_tests.rs"]
mod tests;
