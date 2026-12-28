//! The session's sound seam (`plans/RISCOS-EMULATOR.md` §11.1): the speaker
//! the host plays the session's sound through, and the sound device, whose
//! buffer fills are the session's one source of interrupts besides the clock.
//!
//! The sound modules attach the device while `SoundDMA` is live. Its interrupt
//! falls due by the speaker's demand while the session has a speaker, so the
//! stream's clock paces the guest's sound handlers, and by the session's
//! clock while it has none; while nothing sounds it never falls due.

use crate::clock::Moment;
use crate::os::{Os, Unwind};

/// The channels a frame the speaker plays holds: left, then right.
pub const CHANNELS: usize = 2;
/// A sample's bytes: signed 16-bit, little-endian.
pub const SAMPLE_BYTES: usize = 2;
/// A frame's bytes.
pub const FRAME_BYTES: usize = CHANNELS * SAMPLE_BYTES;

/// The speaker a session's sound plays through.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Speaker {
    /// Its rate, in hertz.
    pub rate: u32,
    /// The frames it takes before it holds the latency it keeps.
    pub wanted: u32,
}

/// The sound device the sound modules attach.
pub struct SoundDevice {
    /// When its interrupt next falls due, a moment already passed meaning
    /// now, or never while nothing sounds.
    pub due: for<'a, 'b> fn(&'a mut Os<'b>) -> Option<Moment>,
    /// Its interrupt's work.
    pub interrupt: for<'a, 'b> fn(&'a mut Os<'b>) -> Result<(), Unwind>,
}

impl Os<'_> {
    /// `device` attached as the session's sound device, in place of any.
    pub fn attach_sound(&mut self, device: &'static SoundDevice) {
        self.world.sound = Some(device);
    }

    /// The sound device detached.
    pub fn detach_sound(&mut self) {
        self.world.sound = None;
    }

    /// The speaker, if the session has one.
    pub fn speaker(&mut self) -> Option<Speaker> {
        self.world.host.speaker()
    }

    /// `frames` played after those before: signed 16-bit little-endian
    /// samples at the speaker's rate, left then right.
    pub fn play(&mut self, frames: &[u8]) {
        self.world.host.play(frames);
    }

    /// The session's sound has fallen silent: nothing more is played until
    /// the next [`Self::play`].
    pub fn hush(&mut self) {
        self.world.host.hush();
    }

    /// When the sound device's interrupt next falls due.
    pub(crate) fn sound_due(&mut self) -> Option<Moment> {
        let device = self.world.sound?;
        (device.due)(self)
    }

    /// The sound device's interrupt, where it has fallen due by `now`.
    pub(crate) fn sound_interrupt(&mut self, now: Moment) -> Result<(), Unwind> {
        let Some(device) = self.world.sound else {
            return Ok(());
        };
        if (device.due)(self).is_some_and(|due| due <= now) {
            (device.interrupt)(self)?;
        }
        Ok(())
    }
}
