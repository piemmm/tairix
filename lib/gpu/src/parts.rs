//! A client's region in parts: a request's bytes lie in one no other touches from writing
//! them to reading their answer.
//!
//! A device may take long over one request — a pipeline is compiled — while the client's
//! other threads go on drawing, so a request holds the part its bytes lie in and no more.
//! Short ones have as many parts as the client has calls out at once, so none waits for
//! another's answer; longer ones have the rest of the region, in turn, each until it is
//! answered.

use tairix_abi::gpu::{RegionSpan, GPU_CLIENT_CALLS, GPU_COPY_MAX, GPU_REGION_MAX, GPU_REGION_MIN};
use tairix_rt::sync::{Condvar, Mutex};

use crate::fair::{Fair, FairGuard};
use crate::Error;

/// The bytes of a short request's part: a pipeline's description, a frame's words.
const SHORT: usize = 16 << 10;
/// The bytes of all of them, at the region's end.
const BESIDE: usize = GPU_CLIENT_CALLS * SHORT;
const _: () = assert!(GPU_CLIENT_CALLS < u32::BITS as usize);
const _: () = assert!(GPU_REGION_MAX >= tairix_spirv::MAX_MODULE_BYTES + BESIDE);

/// The region a client grants to cross `long` bytes at once: none where a device's server
/// would refuse it.
pub(crate) fn region_for(long: usize) -> Option<usize> {
    let region = long.checked_add(BESIDE)?;
    (long >= GPU_REGION_MIN && region <= GPU_REGION_MAX).then_some(region)
}

/// Which of the region's parts requests hold.
pub(crate) struct Parts {
    /// The bytes of the one long part, from the region's start.
    long: usize,
    turn: Fair<()>,
    short: Mutex<Short>,
    given: Condvar,
}

/// The short parts none holds, a bit each, and how many requests wait for one.
struct Short {
    free: u32,
    waiting: usize,
}

impl Parts {
    /// Those of a region of `len` bytes: none where it has no room for them.
    pub(crate) fn of(len: usize) -> Option<Self> {
        Some(Self {
            long: len.checked_sub(BESIDE).filter(|&long| long > 0)?,
            turn: Fair::new(()),
            short: Mutex::new(Short {
                free: (1 << GPU_CLIENT_CALLS) - 1,
                waiting: 0,
            }),
            given: Condvar::new(),
        })
    }

    /// The most of a memory's bytes, or a command buffer's, to send at once.
    pub(crate) fn piece(&self) -> usize {
        self.long.min(GPU_COPY_MAX)
    }

    /// A part of `len` bytes, once one is free.
    ///
    /// # Errors
    ///
    /// [`Error::TooLarge`] for more than cross at once.
    pub(crate) fn take(&self, len: usize) -> Result<Part<'_>, Error> {
        if len > self.long {
            return Err(Error::TooLarge);
        }
        let len = u32::try_from(len).map_err(|_| Error::TooLarge)?;
        let (at, held) = if len as usize > SHORT {
            (0, Held::Long(self.turn.lock()))
        } else {
            let place = self.take_short();
            (self.long + place as usize * SHORT, Held::Short(self, place))
        };
        let offset = u32::try_from(at).map_err(|_| Error::TooLarge)?;
        Ok(Part {
            span: RegionSpan { offset, len },
            _held: held,
        })
    }

    /// A short part's place among them, taken.
    fn take_short(&self) -> u32 {
        let mut short = self.short.lock();
        while short.free == 0 {
            short.waiting += 1;
            short = self.given.wait(short);
            short.waiting -= 1;
        }
        let place = short.free.trailing_zeros();
        short.free &= !(1 << place);
        place
    }

    /// Whether a request waits for a part as long as `len`, all of them held.
    #[cfg(test)]
    pub(crate) fn awaited(&self, len: usize) -> bool {
        if len > SHORT {
            self.turn.turns() > 1
        } else {
            self.short.lock().waiting > 0
        }
    }
}

/// A part of the region, a request's until it is let go.
pub(crate) struct Part<'a> {
    pub(crate) span: RegionSpan,
    _held: Held<'a>,
}

impl Part<'_> {
    /// Where in the region it lies.
    pub(crate) fn at(&self) -> usize {
        self.span.offset as usize
    }
}

enum Held<'a> {
    Long(#[expect(dead_code, reason = "held for its turn alone")] FairGuard<'a, ()>),
    Short(&'a Parts, u32),
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        if let Self::Short(parts, place) = *self {
            let mut short = parts.short.lock();
            short.free |= 1 << place;
            let waited_for = short.waiting > 0;
            drop(short);
            if waited_for {
                parts.given.notify_one();
            }
        }
    }
}

#[cfg(test)]
#[path = "parts_tests.rs"]
mod tests;
