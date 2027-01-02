//! `daymark --time`: how long frames of the journey take, so a machine, its GPU, or one
//! version of either can be set beside another.

use core::fmt;

use tairix_abi::time::{MonotonicClock, NANOS_PER_SEC_U64};
use tairix_gpu::timing::{Round, Spread};
use tairix_gpu::{Error, ImageView};
use tairix_parallel::JobRunner;

use crate::gpu::{Engine, Part};
use crate::journey::Moment;
use crate::scene::{Frame, Scene, Wanted};
use crate::{Refused, OPENS};

/// The sizes frames are timed at: its window's, and a whole screen's as most are.
pub const SIZES: [(u32, u32); 2] = [OPENS, (1920, 1080)];

/// One stretch of the journey: what is seen in it, and the seconds it begins at.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Stretch {
    /// What is seen.
    pub name: &'static str,
    /// When.
    pub from: f64,
}

impl Stretch {
    /// The moment its frame `number` shows, each a turn of a display after the last.
    fn moment(&self, number: u64) -> Moment {
        #[allow(
            clippy::cast_precision_loss,
            reason = "a round's few frames, which a double counts exactly"
        )]
        let at = self.from + number as f64 * APART;
        Moment::at(at).since(APART)
    }
}

/// Those timed, in the order they come.
pub const STRETCHES: [Stretch; 6] = [
    Stretch {
        name: "the cove by day",
        from: 2.0,
    },
    Stretch {
        name: "past the rocks",
        from: 28.0,
    },
    Stretch {
        name: "through the turf",
        from: 43.0,
    },
    Stretch {
        name: "the sun going down",
        from: 54.0,
    },
    Stretch {
        name: "under the lamp",
        from: 74.0,
    },
    Stretch {
        name: "the cove by moonlight",
        from: 95.0,
    },
];

/// Those whose frames are timed part by part: by day, beside the rocks, and by night.
pub const PARTED: [usize; 3] = [0, 1, 4];

/// The frames each part is timed over.
const PART_FRAMES: usize = 7;

/// The seconds of the journey from one frame to the next: a display's turn.
const APART: f64 = 1.0 / 60.0;

/// The frames a device is given ahead of the one it is drawing, as a window's are.
const AHEAD: u64 = 2;

/// How long frames of one stretch took.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Timing {
    /// Their size.
    pub size: (u32, u32),
    /// What they show.
    pub stretch: Stretch,
    /// How many were drawn one after another, the next worked out as the last is drawn, and
    /// the nanoseconds they took.
    pub drawn: (u64, u64),
    /// What each took the cores to work out, alone.
    pub worked: Spread,
    /// What each then took to hand to the device.
    pub handed: Spread,
    /// What each took the device to draw, alone.
    pub device: Spread,
    /// The triangles of the last.
    pub triangles: u64,
}

/// Frames a second, to the tenth.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Rate(pub u64);

impl Rate {
    /// Of `frames` in `ns` nanoseconds.
    #[must_use]
    pub fn of((frames, ns): (u64, u64)) -> Self {
        Self(frames.saturating_mul(10 * NANOS_PER_SEC_U64) / ns.max(1))
    }
}

impl fmt::Display for Rate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{} frames a second", self.0 / 10, self.0 % 10)
    }
}

impl Timing {
    /// How often frames came, worked out and drawn at once.
    #[must_use]
    pub fn rate(&self) -> Rate {
        Rate::of(self.drawn)
    }
}

impl fmt::Display for Timing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (width, height) = self.size;
        write!(
            f,
            "{width}x{height} {}: {}, GPU {}, CPU {} and {} to hand over, {} triangles",
            self.stretch.name,
            self.rate(),
            self.device,
            self.worked,
            self.handed,
            self.triangles
        )
    }
}

/// Why frames could not be timed.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Untimed {
    /// One could not be worked out.
    Scene(Refused),
    /// The device refused one.
    Device(Error),
}

impl From<Refused> for Untimed {
    fn from(refused: Refused) -> Self {
        Self::Scene(refused)
    }
}

impl From<Error> for Untimed {
    fn from(error: Error) -> Self {
        Self::Device(error)
    }
}

impl fmt::Display for Untimed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scene(refused) => write!(f, "{refused}"),
            Self::Device(error) => write!(f, "{error}"),
        }
    }
}

/// What frames are timed by.
pub struct Timer<'a> {
    /// What they are worked out of.
    pub scene: &'a Scene,
    /// The cores there are.
    pub runner: &'a dyn JobRunner,
    /// What the time is read from.
    pub clock: &'a dyn MonotonicClock,
}

impl Timer<'_> {
    /// Time `engine` over frames of `stretch`, `size` pixels big, drawn onto `canvas`.
    ///
    /// # Errors
    ///
    /// The scene's refusal, and the device's.
    pub fn stretch(
        &self,
        engine: &mut Engine,
        (canvas, size): (&ImageView, (u32, u32)),
        stretch: Stretch,
    ) -> Result<Timing, Untimed> {
        let mut frame = Frame::default();
        let mut draw = |engine: &mut Engine, number: u64| {
            let wanted = Wanted::whole(size);
            let moment = stretch.moment(number);
            self.scene
                .work_out(&moment, &wanted, &mut frame, self.runner)?;
            let worked = self.clock.now_ns();
            engine.draw(&frame, (canvas, size), None)?;
            Ok::<_, Untimed>(worked)
        };
        // The first makes what the rest are drawn from.
        draw(engine, 0)?;
        engine.leave(0)?;
        let mut device = Round::new(self.clock)?;
        let (mut working, mut handing) = (Round::new(self.clock)?, Round::new(self.clock)?);
        let mut number = 0;
        while !device.over() {
            let began = self.clock.now_ns();
            let worked = draw(engine, number)?;
            let handed = self.clock.now_ns();
            engine.leave(0)?;
            working.note(worked.saturating_sub(began));
            handing.note(handed.saturating_sub(worked));
            device.note(self.clock.now_ns().saturating_sub(handed));
            number += 1;
        }
        let mut round = Round::new(self.clock)?;
        let began = self.clock.now_ns();
        let mut last = began;
        let mut frames = 0;
        while !round.over() {
            draw(engine, frames)?;
            engine.leave(AHEAD)?;
            let now = self.clock.now_ns();
            round.note(now.saturating_sub(last));
            last = now;
            frames += 1;
        }
        engine.leave(0)?;
        Ok(Timing {
            size,
            stretch,
            drawn: (frames, self.clock.now_ns().saturating_sub(began)),
            worked: working.spread(),
            handed: handing.spread(),
            device: device.spread(),
            triangles: engine.triangles(),
        })
    }

    /// How long each part of a frame of `stretch` takes `engine`, `size` pixels big and drawn
    /// onto `canvas`: what a frame drawn by it and all before it takes more than one drawn by
    /// those alone.
    ///
    /// # Errors
    ///
    /// The scene's refusal, and the device's.
    pub fn parts(
        &self,
        engine: &mut Engine,
        onto: (&ImageView, (u32, u32)),
        stretch: Stretch,
    ) -> Result<[(Part, u64); Part::ALL.len()], Untimed> {
        let mut frame = Frame::default();
        let (moment, wanted) = (stretch.moment(0), Wanted::whole(onto.1));
        self.scene
            .work_out(&moment, &wanted, &mut frame, self.runner)?;
        let mut before = 0;
        let mut timed = Part::ALL.map(|part| (part, 0));
        for (part, takes) in &mut timed {
            engine.draw_upto(*part);
            let mut took = [0; PART_FRAMES];
            for took in &mut took {
                engine.draw(&frame, onto, None)?;
                let handed = self.clock.now_ns();
                engine.leave(0)?;
                *took = self.clock.now_ns().saturating_sub(handed);
            }
            let upto = Spread::of(&mut took).middle;
            *takes = upto.saturating_sub(before);
            before = before.max(upto);
        }
        engine.draw_upto(Part::Finished);
        Ok(timed)
    }

    /// How long the scene takes to work out for a frame of `stretch`, `size` pixels big, by
    /// `runner`'s cores.
    ///
    /// # Errors
    ///
    /// The scene's refusal.
    pub fn working(
        &self,
        size: (u32, u32),
        stretch: Stretch,
        runner: &dyn JobRunner,
    ) -> Result<Spread, Untimed> {
        let (moment, wanted) = (stretch.moment(0), Wanted::whole(size));
        let mut frame = Frame::default();
        let mut round = Round::new(self.clock)?;
        while !round.over() {
            let began = self.clock.now_ns();
            self.scene.work_out(&moment, &wanted, &mut frame, runner)?;
            round.note(self.clock.now_ns().saturating_sub(began));
        }
        Ok(round.spread())
    }
}

#[cfg(test)]
#[path = "timing_tests.rs"]
mod tests;
