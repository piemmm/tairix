//! MEMC's video and cursor address generators as tier 1 models them: Vinit,
//! Vstart, Vend and Cinit, each holding a physical address in sixteen-byte
//! units within the half mebibyte DMA reaches. MEMC loads its video pointer
//! from Vinit and its cursor pointer from Cinit at the vertical sync, so
//! those take effect at the next frame; a change of Vstart or Vend shows
//! from the next frame too, and one changed twice in a frame is a raster
//! effect.
//!
//! The drivers program the registers as RISC OS 3.1's do: the buffer from
//! screen memory's first byte, on frame zero, to its last sixteen, and the
//! video pointer at the sixteen bytes the screen shown starts in. A
//! program's own value stands until the drivers set that register again.

use core::ops::Range;

use tairix_riscos_vdu::hardware::{Counts, Placed};

pub(crate) use tairix_riscos_kernel::memory::layout::MEMC_DMA_REACH as REACH;

/// The bytes one DMA transfer moves.
const QUAD: u32 = 16;

/// `address` as a DMA address register holds it: the sixteen bytes it lies
/// in, within the reach.
const fn quad(address: u32) -> u32 {
    (address % REACH) & !(QUAD - 1)
}

/// MEMC's video buffer, each address held as its register holds it: from
/// `start` to the sixteen bytes at `end`, which the pointer reads before it
/// goes back to `start`, a frame's pointer starting at `init`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Buffer {
    start: u32,
    end: u32,
    init: u32,
}

/// A frame's video and cursor DMA as MEMC latched it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Video {
    /// What the picture is read from.
    pub(crate) buffer: Buffer,
    /// Where the cursor's data is, none where the drivers' own shape shows.
    pub(crate) cursor: Option<u32>,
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
    /// Vstart and Vend as last written this frame.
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

    /// `register` written with `address`, the physical address it holds,
    /// the drivers' counts `counts`: false, writing nothing, where that
    /// changes Vstart or Vend a second time this frame.
    pub(crate) fn write(&mut self, register: Register, address: u32, counts: &Counts) -> bool {
        if let Some(bound) = register.bound() {
            if self.changed[bound].is_some_and(|last| last != address && last != self.began[bound])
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
            buffer: Buffer::new(
                ours(Register::Vstart).unwrap_or(0),
                ours(Register::Vend).unwrap_or(placed.size.saturating_sub(QUAD)),
                ours(Register::Vinit).unwrap_or(placed.start),
            ),
            cursor: ours(Register::Cinit),
        }
    }

    /// A vertical sync: `video`, what [`Memc::next`] gives, latched for the
    /// frame it begins.
    pub(crate) const fn frame(&mut self, video: Video) {
        self.began = [video.buffer.start, video.buffer.end];
        self.changed = [None; 2];
        self.shown = Some(video);
    }

    /// The drivers having laid the buffer out anew mid-frame, `video` what
    /// [`Memc::next`] gives now: Vstart and Vend, where the program has not
    /// written them this frame, change from there, as a colour register the
    /// drivers set does.
    pub(crate) fn follow(&mut self, video: Video) {
        let set = [video.buffer.start, video.buffer.end];
        for ((began, changed), value) in self.began.iter_mut().zip(self.changed).zip(set) {
            if changed.is_none() {
                *began = value;
            }
        }
    }

    /// What the last vertical sync latched.
    pub(crate) const fn shown(&self) -> Option<Video> {
        self.shown
    }
}

impl Buffer {
    /// The buffer from `start` to the sixteen bytes at `end`, a frame's
    /// pointer starting at `init`, each held to the sixteen bytes it lies in
    /// within the reach, as MEMC's registers hold them.
    pub(crate) const fn new(start: u32, end: u32, init: u32) -> Self {
        Self {
            start: quad(start),
            end: quad(end),
            init: quad(init),
        }
    }

    /// The bytes the pointer reads from `init` to the end of the sixteen at
    /// `end`, before it first goes back to `start`.
    const fn opening(self) -> u32 {
        (self.end.wrapping_sub(self.init) % REACH) + QUAD
    }

    /// The bytes it reads each time round from `start`.
    const fn cycle(self) -> u32 {
        (self.end.wrapping_sub(self.start) % REACH) + QUAD
    }

    /// The physical address byte `offset` of the frame's video stream is
    /// read from: from `init` up, then from `start` again each time the
    /// sixteen bytes at `end` have been read, the pointer wrapping round the
    /// DMA's reach as its counter does.
    pub(crate) const fn address(self, offset: u32) -> u32 {
        let opening = self.opening();
        let at = if offset < opening {
            self.init.wrapping_add(offset)
        } else {
            self.start.wrapping_add((offset - opening) % self.cycle())
        };
        at % REACH
    }

    /// How many bytes from `offset` on lie one after another in memory, at
    /// least one: up to the end of the sixteen at `end`, or the DMA's reach,
    /// whichever comes first.
    pub(crate) fn run_from(self, offset: u32) -> u32 {
        let opening = self.opening();
        let to_end = if offset < opening {
            opening - offset
        } else {
            self.cycle() - (offset - opening) % self.cycle()
        };
        to_end.min(REACH - self.address(offset))
    }

    /// Hands `each` the runs of the stream's first `total` bytes read from
    /// physical `range`, as offsets into the stream; where the span from
    /// `start` recurs more often than every `line` bytes, the run from its
    /// first reading to `total`, every line from there showing it.
    pub(crate) fn readings(
        self,
        range: &Range<u32>,
        total: u32,
        line: u32,
        each: &mut dyn FnMut(Range<u32>),
    ) {
        let opening = self.opening();
        for (at, bytes) in pieces(self.init, opening, range) {
            if at < total {
                each(at..at.saturating_add(bytes).min(total));
            }
        }
        let cycle = self.cycle();
        for (at, bytes) in pieces(self.start, cycle, range) {
            let mut from = opening.saturating_add(at);
            if cycle < line {
                if from < total {
                    each(from..total);
                }
                continue;
            }
            while from < total {
                each(from..from.saturating_add(bytes).min(total));
                from = from.saturating_add(cycle);
            }
        }
    }
}

/// Where physical `range` lies among the `bytes` the pointer reads from
/// `from` up, round the reach: each part's offset among them, and its bytes.
fn pieces(from: u32, bytes: u32, range: &Range<u32>) -> impl Iterator<Item = (u32, u32)> {
    let (first, last) = (range.start, range.end);
    let from = from % REACH;
    let below = bytes.min(REACH - from);
    [(0, from, below), (below, 0, bytes - below)]
        .into_iter()
        .filter_map(move |(at, physical, length)| {
            let lo = first.max(physical);
            let hi = last.min(physical + length);
            if lo < hi {
                Some((at + (lo - physical), hi - lo))
            } else {
                None
            }
        })
}

#[cfg(test)]
mod tests;
