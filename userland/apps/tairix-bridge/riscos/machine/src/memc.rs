//! MEMC's video and cursor address generators as tier 1 models them: Vinit,
//! Vstart, Vend and Cinit, each a physical address in sixteen-byte units
//! within the half mebibyte DMA reaches. MEMC loads its video pointer from
//! Vinit and its cursor pointer from Cinit at the vertical sync, so those
//! take effect at the next frame; a change of Vstart or Vend shows from the
//! next frame too, and one changed twice in a frame is a raster effect.
//!
//! The drivers program the registers as RISC OS 3.1's do: the buffer from
//! screen memory's first byte, on frame zero, to its last sixteen, and the
//! video pointer where the screen shown starts. A program's own value stands
//! until the drivers set that register again.

use tairix_riscos_vdu::hardware::{Counts, Placed};

/// The bytes MEMC's DMA address generators reach, in sixteen-byte units.
pub(crate) const REACH: u32 = 0x8_0000;
/// The bytes one DMA transfer moves.
pub(crate) const QUAD: u32 = 16;

/// A frame's video and cursor DMA as MEMC latched it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Video {
    /// The buffer's first sixteen bytes, physically.
    pub start: u32,
    /// Its last sixteen, which the pointer reads before it goes back to
    /// `start`.
    pub end: u32,
    /// Where the frame's pointer starts.
    pub init: u32,
    /// Where the cursor's data is, none where the drivers' own shape shows.
    pub cursor: Option<u32>,
}

/// A register MEMC's write names.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Register {
    Vinit,
    Vstart,
    Vend,
    Cinit,
}

/// A register as a program wrote it: its address, and how often the drivers
/// had set it then; a setting of theirs since stands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Written {
    address: u32,
    drivers: u32,
}

/// MEMC's video and cursor address generators.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Memc {
    written: [Option<Written>; 4],
    /// Vstart and Vend as the frame began with them.
    began: [u32; 2],
    /// Vstart and Vend as first changed this frame.
    changed: [Option<u32>; 2],
    /// What the last vertical sync latched.
    shown: Option<Video>,
    /// Cinit's writes.
    cursor_writes: u32,
}

impl Register {
    const fn index(self) -> usize {
        match self {
            Self::Vinit => 0,
            Self::Vstart => 1,
            Self::Vend => 2,
            Self::Cinit => 3,
        }
    }

    /// How often the drivers have set it, of `counts`.
    const fn count(self, counts: &Counts) -> u32 {
        match self {
            Self::Vinit => counts.placed,
            Self::Vstart | Self::Vend => counts.laid_out,
            Self::Cinit => counts.pointer,
        }
    }

    /// Its place among those whose change shows mid-frame on the hardware.
    const fn bound(self) -> Option<usize> {
        match self {
            Self::Vstart => Some(0),
            Self::Vend => Some(1),
            Self::Vinit | Self::Cinit => None,
        }
    }
}

impl Memc {
    pub(crate) const fn new() -> Self {
        Self {
            written: [None; 4],
            began: [0; 2],
            changed: [None; 2],
            shown: None,
            cursor_writes: 0,
        }
    }

    /// How many times a program has written Cinit.
    pub(crate) const fn cursor_writes(&self) -> u32 {
        self.cursor_writes
    }

    /// `register` written with `address`, a physical address in sixteen-byte
    /// units, the drivers' counts `counts`: false, writing nothing, where that
    /// changes Vstart or Vend a second time this frame.
    pub(crate) fn write(&mut self, register: Register, address: u32, counts: &Counts) -> bool {
        if let Some(bound) = register.bound() {
            if self.changed[bound]
                .is_some_and(|first| first != address && first != self.began[bound])
            {
                return false;
            }
            self.changed[bound] = Some(address);
        }
        if matches!(register, Register::Cinit) {
            self.cursor_writes = self.cursor_writes.wrapping_add(1);
        }
        self.written[register.index()] = Some(Written {
            address,
            drivers: register.count(counts),
        });
        true
    }

    /// What the next vertical sync latches, the drivers' counts and placing
    /// of the screen being `counts` and `placed`: each register the program
    /// wrote since the drivers last set it, the drivers' value for the rest.
    pub(crate) fn next(&self, counts: &Counts, placed: Placed) -> Video {
        let ours = |register: Register| {
            self.written[register.index()]
                .filter(|written| written.drivers == register.count(counts))
                .map(|written| written.address)
        };
        Video {
            start: ours(Register::Vstart).unwrap_or(0),
            end: ours(Register::Vend).unwrap_or(placed.size.saturating_sub(QUAD) % REACH),
            init: ours(Register::Vinit).unwrap_or(placed.start % REACH),
            cursor: ours(Register::Cinit),
        }
    }

    /// A vertical sync: `video`, what [`Memc::next`] gives, latched for the
    /// frame it begins.
    pub(crate) const fn frame(&mut self, video: Video) {
        self.began = [video.start, video.end];
        self.changed = [None; 2];
        self.shown = Some(video);
    }

    /// What the last vertical sync latched.
    pub(crate) const fn shown(&self) -> Option<Video> {
        self.shown
    }
}

impl Video {
    /// The physical address byte `offset` of the frame's video stream is
    /// read from: from `init` up, then from `start` again each time the
    /// sixteen bytes at `end` have been read, the pointer wrapping round the
    /// DMA's reach as its counter does.
    #[must_use]
    pub fn address(&self, offset: u32) -> u32 {
        let quad = offset / QUAD;
        let within = offset % QUAD;
        let to_end = (self.end.wrapping_sub(self.init) % REACH) / QUAD;
        let at = if quad <= to_end {
            self.init.wrapping_add(quad * QUAD)
        } else {
            let cycle = (self.end.wrapping_sub(self.start) % REACH) / QUAD + 1;
            self.start
                .wrapping_add(((quad - to_end - 1) % cycle) * QUAD)
        };
        (at % REACH) + within
    }

    /// How many bytes from `offset` on lie one after another in memory: up
    /// to the end of the sixteen at `end`, or the DMA's reach, whichever
    /// comes first.
    #[must_use]
    pub fn run_from(&self, offset: u32) -> u32 {
        let here = self.address(offset);
        let quad = here - here % QUAD;
        let to_end = (self.end.wrapping_sub(quad) % REACH) + QUAD;
        to_end.min(REACH - quad) - here % QUAD
    }
}

#[cfg(test)]
mod tests;
