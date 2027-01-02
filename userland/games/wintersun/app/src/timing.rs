//! `wintersun --time`: how long each engine takes over a frame, so a machine, its GPU, or
//! one version of either can be compared with another. No time is wrong, so an engine is
//! held to none.

use core::fmt;

use tairix_abi::time::MonotonicClock;
use tairix_gpu::timing::{Round, Spread};
use tairix_gpu::Error;
use tairix_parallel::JobRunner;
use tairix_raster::surface::Surface;
use tairix_wintersun_art::cache::{MaterialCache, TileKey};
use tairix_wintersun_art::material::{MaterialTile, Quality};
use tairix_wintersun_figure::motion::Clips;

use crate::budget::{BASELINE_HEIGHT, BASELINE_WIDTH};
use crate::camera::Tilt;
use crate::error::ClientError;
use crate::frame::{Describer, Renderer, Scene};
use crate::gpu::{Engine, Tiles};
use crate::quality::RenderScale;
use crate::reference::{Shot, World};
use crate::view::{Reach, Viewport};

/// The sizes frames are timed at: the one the frame budget is stated for, and a whole
/// screen, as most are.
pub const SIZES: [(u32, u32); 2] = [(BASELINE_WIDTH, BASELINE_HEIGHT), (1920, 1080)];

/// What of the reference scene is looked at.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Look {
    /// What the game opens on.
    Opening,
    /// Along the ground, out to where the fog has closed over it: the most there is to
    /// draw.
    Along,
}

impl Look {
    /// Every one, in the order they are timed.
    pub const ALL: [Self; 2] = [Self::Opening, Self::Along];

    /// What it is called.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Opening => "as the game opens",
            Self::Along => "along the ground",
        }
    }

    const fn shot(self, view: &Viewport) -> Shot<'_> {
        let opening = Shot::window(view);
        match self {
            Self::Opening => opening,
            Self::Along => Shot {
                tilt: Tilt::LOWEST,
                ..opening
            },
        }
    }
}

/// How long an engine took over frames of one view.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Timing {
    /// The frames' size.
    pub size: (u32, u32),
    /// What they show.
    pub look: Look,
    /// What the CPU took over each: the whole of it, or describing it and handing it to
    /// the device that drew it.
    pub cpu: Spread,
    /// What the device that drew them took over each, from being handed it.
    pub device: Option<Spread>,
}

impl fmt::Display for Timing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (width, height) = self.size;
        write!(f, "{width}x{height} {}: ", self.look.name())?;
        match self.device {
            Some(device) => write!(f, "GPU {device}, CPU {}", self.cpu),
            None => write!(f, "{}", self.cpu),
        }
    }
}

/// Why an engine could not be timed.
#[derive(Debug)]
pub enum Untimed {
    /// A frame could not be described, or drawn by the CPU.
    Frame(ClientError),
    /// The device refused one.
    Device(Error),
}

impl From<ClientError> for Untimed {
    fn from(refused: ClientError) -> Self {
        Self::Frame(refused)
    }
}

impl From<Error> for Untimed {
    fn from(refused: Error) -> Self {
        Self::Device(refused)
    }
}

impl fmt::Display for Untimed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Frame(refused) => write!(f, "{refused}"),
            Self::Device(refused) => write!(f, "{refused}"),
        }
    }
}

/// What engines are timed over: the reference scene, and what describes and times it.
pub struct Timer<'a> {
    /// The scene's world.
    pub world: &'a mut World,
    /// Its figures' motions.
    pub clips: &'a Clips<'a>,
    /// Its grounds' tiles.
    pub tiles: &'a mut MaterialCache,
    /// The cores there are.
    pub runner: &'a dyn JobRunner,
    /// What the time is read from.
    pub clock: &'a dyn MonotonicClock,
}

impl Timer<'_> {
    /// Time the software engine over frames of `look`, `size` pixels big: every one of
    /// them drawn, where a window that large would be given a smaller frame stretched.
    ///
    /// # Errors
    ///
    /// The scene's refusal, and [`ClientError::OutOfMemory`] where its tiles do not fit.
    pub fn software(&mut self, size: (u32, u32), look: Look) -> Result<Timing, ClientError> {
        let (tiles, runner, clock) = (&mut *self.tiles, self.runner, self.clock);
        let view = whole(size)?;
        let mut target = Surface::new(size.0, size.1).ok_or(ClientError::OutOfMemory)?;
        let shot = look.shot(&view);
        let cpu = self.world.scene(self.clips, shot, runner, |scene| {
            let mut renderer = Renderer::new();
            renderer.render_whole(&mut target, &view, scene, tiles, runner, clock)?;
            if renderer.scratch().refused_tiles() != 0 {
                return Err(ClientError::OutOfMemory);
            }
            let mut round = Round::new(clock).map_err(|_| ClientError::OutOfMemory)?;
            while !round.over() {
                let spent = renderer.render(&mut target, &view, scene, tiles, runner, clock)?;
                round.note(spent.total());
            }
            Ok(round.spread())
        })?;
        Ok(Timing {
            size,
            look,
            cpu,
            device: None,
        })
    }

    /// Time `engine` over frames of `look`, `size` pixels big, each drawn before the next
    /// is described.
    ///
    /// # Errors
    ///
    /// As [`Self::software`], and the device's refusal.
    pub fn device(
        &mut self,
        engine: &mut Engine,
        size: (u32, u32),
        look: Look,
    ) -> Result<Timing, Untimed> {
        let (runner, clock) = (self.runner, self.clock);
        let view = whole(size)?;
        let mut tiles = Kept {
            tiles: self.tiles,
            refused: false,
        };
        engine.fit(engine.passes().targets(size, size)?);
        let canvas = engine.passes().canvas(size)?;
        let mut timed = |scene: &Scene<'_>| {
            let mut describer = Describer::new();
            let frame = describer.describe_whole(&view, scene, runner, clock)?;
            while !engine.draw(&frame, &mut tiles, canvas.view())? {
                if tiles.refused {
                    return Err(ClientError::OutOfMemory.into());
                }
            }
            engine.finish()?;
            let (mut cpu, mut device) = (Round::new(clock)?, Round::new(clock)?);
            while !cpu.over() {
                let began = clock.now_ns();
                let frame = describer.describe(&view, scene, runner, clock)?;
                engine.draw(&frame, &mut tiles, canvas.view())?;
                let handed = clock.now_ns();
                engine.finish()?;
                cpu.note(handed.saturating_sub(began));
                device.note(clock.now_ns().saturating_sub(handed));
            }
            Ok::<_, Untimed>((cpu.spread(), device.spread()))
        };
        let shot = look.shot(&view);
        let (cpu, device) = self
            .world
            .scene(self.clips, shot, runner, |scene| Ok(timed(scene)))??;
        Ok(Timing {
            size,
            look,
            cpu,
            device: Some(device),
        })
    }
}

/// A view of a window `size` pixels big drawn a pixel for each of its own.
fn whole(size: (u32, u32)) -> Result<Viewport, ClientError> {
    Viewport::reaching(size, RenderScale::ONE, Reach::Whole)
}

/// Tiles made where a frame lacks them, and whether any could not be kept: its ground
/// would never be drawn in it.
struct Kept<'a> {
    tiles: &'a mut MaterialCache,
    refused: bool,
}

impl Tiles for Kept<'_> {
    fn tile(&mut self, quality: Quality, key: TileKey) -> Option<&MaterialTile> {
        let tile = self.tiles.tile(quality, key);
        self.refused |= tile.is_none();
        tile
    }
}

#[cfg(test)]
#[path = "timing_tests.rs"]
mod tests;
