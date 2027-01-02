//! A plate of words laid over the window: what the demo says of itself as it runs, and all
//! there is to see while its scene is made.

use alloc::sync::Arc;

use tairix_gpu::kit::{
    flat, level_copy, whole, Drawing, Frames, Kit, Picture, Program, Staged, ONCE,
};
use tairix_gpu::{
    BindSet, Blend, Buffer, ClearValue, ColourAttachment, ColourTarget, CommandBuffer, Context,
    Device, Drawer, Error, Format, ImageDesc, ImageUsage, ImageView, Load, Pass, Rect, Resource,
    Sampler, SamplerDesc,
};
use tairix_raster::Surface;
use tairix_shaders::draws::{COVERED, COVERING};

use crate::shaders::{self, bound, words::Lies};

/// How a plate is held: as a surface holds it, each colour already covered by its share.
const HELD: Format = Format::Rgba8Unorm;
const PIXEL_BYTES: u32 = 4;

/// What is shown behind a plate that lies on nothing else.
const BEHIND: Load = Load::Clear(ClearValue::Float([0.016, 0.055, 0.125, 1.0]));

/// The plate as the device has it.
#[derive(Debug)]
struct Plate {
    size: (u32, u32),
    picture: Picture,
    set: BindSet,
}

/// Words over a window.
pub struct Words {
    kit: Kit,
    program: Program,
    sampler: Sampler,
    frames: Frames,
    said: Option<Surface>,
    /// Whether the device has `said` yet.
    carried: bool,
    plate: Option<Plate>,
    /// Where the plate's corner lies.
    corner: (u32, u32),
}

impl core::fmt::Debug for Words {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Words").finish_non_exhaustive()
    }
}

impl Words {
    /// Nothing said, over a window whose frames are encoded as `format`.
    ///
    /// # Errors
    ///
    /// The device's refusal of what they are drawn by.
    pub fn new((device, context): (&Device, &Arc<Context>), format: Format) -> Result<Self, Error> {
        let kit = Kit::new(device, context)?;
        Ok(Self {
            program: kit.program(&Drawing::new(
                COVERING.spirv,
                Some(shaders::WORDS.spirv),
                Some(ColourTarget::new(format, Some(Blend::OVER))),
            ))?,
            sampler: context.create_sampler(&SamplerDesc::LINEAR)?,
            frames: Frames::new(&kit)?,
            kit,
            said: None,
            carried: true,
            plate: None,
            corner: (0, 0),
        })
    }

    /// Lay `said`, its corner at `corner`, over the window from the next frame on, or
    /// nothing.
    pub fn say(&mut self, said: Option<Surface>, corner: (u32, u32)) {
        self.carried = said.is_none();
        (self.said, self.corner) = (said, corner);
    }

    /// Whether anything is said.
    #[must_use]
    pub const fn says(&self) -> bool {
        self.said.is_some()
    }

    /// Whether the plate has changed since the last frame it was laid in.
    #[must_use]
    pub const fn news(&self) -> bool {
        !self.carried
    }

    /// The queue a plate alone is drawn on.
    #[must_use]
    pub const fn queue(&self) -> &tairix_gpu::Queue {
        self.kit.queue()
    }

    /// Queue the plate alone, in the middle of `window`, a view of an image `size` pixels
    /// across and down.
    ///
    /// # Errors
    ///
    /// The device's refusal of its memory or its work.
    pub fn alone(&mut self, (window, size): (&ImageView, (u32, u32))) -> Result<(), Error> {
        let done = self.frames.done()?;
        let at = self.frames.free(&self.kit, done)?;
        if let Some(said) = &self.said {
            let middle = |all: u32, part: u32| all.saturating_sub(part) / 2;
            self.corner = (middle(size.0, said.width()), middle(size.1, said.height()));
        }
        // Taken out while it is written, so the plate may be changed beside it.
        let mut turn = core::mem::take(&mut self.frames.turn(at).ok_or(Error::Stale)?.staged);
        turn.begin();
        let from = self.stage(&mut turn)?;
        let staged = turn.write(&self.kit)?;
        let mut commands = self.kit.context().command_buffer();
        self.carry(&mut commands, (staged, from))?;
        let pass = Pass {
            colour: &[ColourAttachment {
                view: window,
                resolve: None,
                load: BEHIND,
            }],
            depth_stencil: None,
            area: whole(size),
        };
        commands.render_pass(&pass, |drawer| self.lay(drawer, size))?;
        let held = self.frames.turn(at).ok_or(Error::Stale)?;
        (held.staged, held.commands) = (turn, commands);
        self.frames.queue(&self.kit, at)?;
        self.arrived();
        Ok(())
    }

    /// The frame its plate was last carried in is the device's to draw, so the plate is the
    /// device's too: one that was refused leaves it to be carried again.
    pub(super) const fn arrived(&mut self) {
        self.carried = true;
    }

    /// Gather the plate in `staged` where the device has yet to have it, answering where it
    /// starts.
    pub(super) fn stage(&mut self, staged: &mut Staged) -> Result<u64, Error> {
        let start = staged.len();
        let Some(said) = self.said.as_ref().filter(|_| !self.carried) else {
            return Ok(start);
        };
        let size = (said.width(), said.height());
        if self.plate.as_ref().is_none_or(|plate| plate.size != size) {
            let picture = self.kit.picture(&ImageDesc {
                usage: ImageUsage::SAMPLED.with(ImageUsage::TRANSFER_DST),
                ..flat(size, HELD)
            })?;
            let read = Resource::ImageSampler(picture.view(), &self.sampler);
            let set = self.program.bind(&self.kit, &[(bound::SEEN, read)])?;
            self.plate = Some(Plate { size, picture, set });
        }
        let pixels = said.pixels();
        let bytes = staged.room(pixels.len() * PIXEL_BYTES as usize)?;
        let (bytes, _) = bytes.as_chunks_mut();
        for (bytes, pixel) in bytes.iter_mut().zip(pixels) {
            *bytes = [pixel.r, pixel.g, pixel.b, pixel.a];
        }
        Ok(start)
    }

    /// Have `commands` carry what [`Self::stage`] gathered, at `from` of `staged`, into the
    /// plate.
    pub(super) fn carry(
        &self,
        commands: &mut CommandBuffer,
        (staged, from): (&Buffer, u64),
    ) -> Result<(), Error> {
        let Some(plate) = self.plate.as_ref().filter(|_| !self.carried) else {
            return Ok(());
        };
        let copy = level_copy(&flat(plate.size, HELD), (0, 0), (from, PIXEL_BYTES));
        commands.copy_buffer_to_image(staged, plate.picture.image(), &[copy])
    }

    /// Lay the plate, if anything is said, over a window `size` pixels across and down.
    pub(super) fn lay(&self, drawer: &mut Drawer<'_>, size: (u32, u32)) -> Result<(), Error> {
        let Some(plate) = self.plate.as_ref().filter(|_| self.said.is_some()) else {
            return Ok(());
        };
        let (x, y) = self.corner;
        let (width, height) = plate.size;
        let area = Rect {
            x,
            y,
            width: width.min(size.0.saturating_sub(x)),
            height: height.min(size.1.saturating_sub(y)),
        };
        if area.width == 0 || area.height == 0 {
            return Ok(());
        }
        #[allow(
            clippy::cast_precision_loss,
            reason = "a plate's place, which a single counts exactly"
        )]
        let lies = Lies {
            corner: [x as f32, y as f32],
            over: crate::scene::over(plate.size),
        }
        .bytes();
        let sets = [&plate.set];
        let draw = tairix_gpu::Draw {
            scissor: area,
            ..self.program.over(size, (&sets, &lies), &[])
        };
        drawer.draw(&draw, COVERED, ONCE)
    }
}
