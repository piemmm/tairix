//! The engine drawing a [`Frame`] on a GPU (`plans/GPU.md` GP7).
//!
//! One pass draws all of it, four samples to a pixel: the ground, each quad's fragments
//! splatted and lit as they are shaded; the sky, wherever no ground lies; and the figures
//! over both, hidden where the ground is nearer. The samples are averaged into the
//! window's own image as the pass ends, or, where the frame is smaller than its window,
//! into one stretched over it.
//!
//! The device keeps what the next frame draws again: each mesh is carried to its memory
//! once, a ground's tiles as they are made, and the sun's gains as the light moves. So a
//! frame hands it the figures, a record of each run of the ground's indices, and what it
//! is the first to draw, all in one write.
//!
//! What takes longer than a frame has is made apart from them, on whichever thread the
//! client can spare: the engine itself, the images its frames are drawn in and its
//! grounds' tiles ([`desk`]).

#![allow(
    clippy::float_arithmetic,
    reason = "a GPU draws in reals: its frame is held to the software engine's within a \
              tolerance, not to its bits"
)]

pub mod desk;
mod materials;
mod meshes;
mod passes;
mod pieces;
pub mod shaders;

use alloc::sync::Arc;
use core::fmt;

use tairix_collections::try_arc;
use tairix_gpu::kit::{whole, Frames, Turn, BLACK, FARTHEST, ONCE};
use tairix_gpu::{
    BindSet, Buffer, ColourAttachment, CommandBuffer, Context, DepthStencilAttachment, Device,
    Drawer, Error, Format, ImageView, IndexFormat, Indices, Indirect, Pass, Queue,
    INDEXED_DRAW_RECORD_BYTES,
};
use tairix_shaders::draws::COVERED;

pub use self::materials::Tiles;
pub use self::passes::{Passes, Targets};

use self::materials::Materials;
use self::meshes::{Batch, Meshes};
use self::pieces::{Figures, Pieces};
use self::shaders::ground::Push;
use self::shaders::view::{Sides, Sky};
use crate::frame::Frame;

/// The engine: what draws a client's frames on one device.
pub struct Engine {
    passes: Arc<Passes>,
    /// The first of them the work that readied the materials.
    frames: Frames,
    /// The most records one draw takes.
    records: u32,
    meshes: Meshes,
    materials: Materials,
    bound: BindSet,
    pieces: Pieces,
    targets: Option<Targets>,
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Engine")
            .field("frames", &self.frames)
            .finish_non_exhaustive()
    }
}

impl Engine {
    /// An engine drawing on `device` in `context` for a window whose frames are encoded
    /// as `format`: its passes are made and its materials laid, each ground in its flat
    /// tone.
    ///
    /// # Errors
    ///
    /// The device's refusal of whatever it cannot draw with, or has no memory for.
    pub fn new((device, context): (&Device, &Arc<Context>), format: Format) -> Result<Self, Error> {
        let passes = Passes::new((device, context), format)?;
        let passes = try_arc(passes).map_err(|_| Error::OutOfMemory)?;
        let kit = passes.kit();
        let mut frames = Frames::new(kit)?;
        let at = frames.free(kit, 0)?;
        let turn = frames.turn(at).ok_or(Error::Stale)?;
        let materials = Materials::new(kit, &mut turn.commands)?;
        frames.queue(kit, at)?;
        let bound = passes.bind(&materials)?;
        Ok(Self {
            passes,
            frames,
            records: device.info().limits.max_draw_indirect_count,
            meshes: Meshes::default(),
            materials,
            bound,
            pieces: Pieces::default(),
            targets: None,
        })
    }

    /// What makes the images its frames are drawn in.
    #[must_use]
    pub const fn passes(&self) -> &Arc<Passes> {
        &self.passes
    }

    /// The queue its frames are drawn on.
    #[must_use]
    pub fn queue(&self) -> &Queue {
        self.passes.kit().queue()
    }

    /// Wait until every frame queued is drawn.
    ///
    /// # Errors
    ///
    /// The device's loss, and [`Error::TimedOut`] where it answers neither way in twice
    /// the longest a frame may take, which runs only from when it is begun.
    pub fn finish(&self) -> Result<(), Error> {
        self.frames.finish(self.passes.kit())
    }

    /// Draw frames in `targets` from here on, answering those they were drawn in: the
    /// device's driver is waited for as they are let go, which a thread that owes a frame
    /// leaves to another ([`desk::Desk::gone`]).
    pub fn fit(&mut self, targets: Targets) -> Option<Targets> {
        self.targets.replace(targets)
    }

    /// Draw in none from here on, answering those they were drawn in.
    pub fn unfit(&mut self) -> Option<Targets> {
        self.targets.take()
    }

    /// The frame's extent, and the window's, that it draws now.
    #[must_use]
    pub fn fitted(&self) -> Option<((u32, u32), (u32, u32))> {
        self.targets
            .as_ref()
            .map(|targets| (targets.extent, targets.window))
    }

    /// Queue the drawing of `frame` onto `window`, a view of an image as large as the
    /// targets were made for, reading what tiles its grounds lack from `tiles`: whether
    /// each ground is drawn in its tiles, rather than some in their flat tones yet.
    ///
    /// Memory that no frame is drawn from any more is kept for the next, until there is
    /// none for this one.
    ///
    /// # Errors
    ///
    /// [`Error::Shape`] where the frame is of another extent than its targets, and the
    /// device's refusal of its memory or its work. Nothing of a refused frame is drawn.
    pub fn draw(
        &mut self,
        frame: &Frame<'_>,
        tiles: &mut dyn Tiles,
        window: &ImageView,
    ) -> Result<bool, Error> {
        let done = self.frames.done()?;
        let of = (self.frames.free(self.passes.kit(), done)?, done);
        let mut queued = self.queue_frame(of, frame, tiles, window);
        if queued.is_err_and(Error::wants_memory) {
            self.forget();
            self.give_back(done);
            queued = self.queue_frame(of, frame, tiles, window);
        }
        let drawing = match queued {
            Ok(drawing) => drawing,
            Err(refused) => {
                self.forget();
                return Err(refused);
            }
        };
        self.meshes.carried(drawing);
        self.materials.carried();
        Ok(self.materials.whole(&frame.grounds))
    }

    /// Forget what a frame that was never queued was to carry to the device.
    fn forget(&mut self) {
        self.meshes.forget();
        self.materials.forget();
    }

    /// Give back the memory only frames through `done` were drawn from.
    fn give_back(&mut self, done: u64) {
        self.meshes.give_back(done);
        self.frames.give_back(done);
    }

    /// Record `frame` in the turn at `at` and queue it, those through `done` drawn: which
    /// of the frames it is.
    fn queue_frame(
        &mut self,
        (at, done): (usize, u64),
        frame: &Frame<'_>,
        tiles: &mut dyn Tiles,
        window: &ImageView,
    ) -> Result<u64, Error> {
        let targets = self
            .targets
            .as_ref()
            .filter(|targets| targets.extent == frame.size)
            .ok_or(Error::Shape)?;
        let passes = &*self.passes;
        let kit = passes.kit();
        let drawing = self.frames.next();
        let Turn {
            staged, commands, ..
        } = self.frames.turn(at).ok_or(Error::Stale)?;
        staged.begin();
        self.meshes.hold(kit, staged, &frame.meshes, done)?;
        self.materials
            .hold(staged, (&frame.grounds, tiles), frame.atmosphere)?;
        let figures = self.pieces.stage(staged, frame.stage)?;
        let records_at = staged.len();
        self.meshes
            .draw(staged, (&frame.meshes, frame.skirts), self.records)?;
        let staged = staged.write(kit)?;

        commands.clear();
        self.meshes.carry(commands, staged)?;
        self.materials.carry(commands, staged)?;
        let drawn = Drawn {
            passes,
            targets,
            staged,
            meshes: &self.meshes,
            records_at,
            materials: &self.bound,
            figures,
        };
        drawn.record(commands, frame, window)?;
        self.frames.queue(kit, at)?;
        Ok(drawing)
    }
}

/// What a frame's passes draw it from.
struct Drawn<'e> {
    passes: &'e Passes,
    targets: &'e Targets,
    staged: &'e Buffer,
    meshes: &'e Meshes,
    /// Where the ground's records start in what was staged.
    records_at: u64,
    materials: &'e BindSet,
    figures: Figures,
}

impl Drawn<'_> {
    /// Record in `commands` the drawing of `frame` onto `onto`.
    fn record(
        &self,
        commands: &mut CommandBuffer,
        frame: &Frame<'_>,
        onto: &ImageView,
    ) -> Result<(), Error> {
        let Targets {
            extent,
            window,
            samples,
            depths,
            reduced,
        } = self.targets;
        let averaged = reduced.as_ref().map_or(onto, |(picture, _)| picture.view());
        let pass = Pass {
            colour: &[ColourAttachment {
                view: samples.view(),
                resolve: Some(averaged),
                load: BLACK,
            }],
            depth_stencil: Some(DepthStencilAttachment {
                view: depths.view(),
                depth_load: FARTHEST,
                stencil_load: FARTHEST,
            }),
            area: whole(*extent),
        };
        commands.render_pass(&pass, |drawer| {
            self.ground(drawer, frame)?;
            self.sky(drawer, frame)?;
            self.figures(drawer)
        })?;
        let Some((_, stretched)) = reduced else {
            return Ok(());
        };
        let pass = Pass {
            colour: &[ColourAttachment {
                view: onto,
                resolve: None,
                load: BLACK,
            }],
            depth_stencil: None,
            area: whole(*window),
        };
        let push = Sides::of(1.0, *window).bytes();
        commands.render_pass(&pass, |drawer| {
            let sets = &[stretched];
            let draw = self.passes.stretched().over(*window, (sets, &push), &[]);
            drawer.draw(&draw, COVERED, ONCE)
        })
    }

    /// The ground, each slab's meshes by a draw of each kind of quad they have.
    fn ground(&self, drawer: &mut Drawer<'_>, frame: &Frame<'_>) -> Result<(), Error> {
        let push = Push::of(&frame.camera, frame.atmosphere.sky()).bytes();
        let sets = &[self.materials];
        for &Batch {
            kind,
            slab,
            first,
            count,
        } in self.meshes.batches()
        {
            let slab = self.meshes.slab(slab).ok_or(Error::Stale)?;
            let vertices = [(slab.buffer(), 0)];
            let ground = self.passes.ground(kind);
            drawer.draw_indexed_indirect(
                &ground.over(self.targets.extent, (sets, &push), &vertices),
                &Indices {
                    buffer: slab.buffer(),
                    offset: slab.indices_at(),
                    format: IndexFormat::U32,
                },
                &Indirect {
                    buffer: self.staged,
                    offset: self.records_at
                        + u64::from(first) * u64::from(INDEXED_DRAW_RECORD_BYTES),
                    count,
                    stride: INDEXED_DRAW_RECORD_BYTES,
                },
            )?;
        }
        Ok(())
    }

    /// The sky, where nothing is drawn yet.
    fn sky(&self, drawer: &mut Drawer<'_>, frame: &Frame<'_>) -> Result<(), Error> {
        let push = Sky::of(&frame.camera, frame.atmosphere.sky()).bytes();
        let sky = self.passes.sky();
        let draw = sky.over(self.targets.extent, (&[], &push), &[]);
        drawer.draw(&draw, COVERED, ONCE)
    }

    /// The figures and the shadows they stand on.
    fn figures(&self, drawer: &mut Drawer<'_>) -> Result<(), Error> {
        let Figures {
            corners_at,
            indices_at,
            indices,
        } = self.figures;
        if indices == 0 {
            return Ok(());
        }
        let push = Sides::of(2.0, self.targets.extent).bytes();
        let corners = [(self.staged, corners_at)];
        let figures = self.passes.figures();
        drawer.draw_indexed(
            &figures.over(self.targets.extent, (&[], &push), &corners),
            &Indices {
                buffer: self.staged,
                offset: indices_at,
                format: IndexFormat::U32,
            },
            (0..indices, 0),
            ONCE,
        )
    }
}

#[cfg(test)]
#[path = "gpu_tests.rs"]
mod tests;
