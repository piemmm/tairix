//! How long frames take, for a program's own `--time`: a machine, its GPU, or one version of
//! either set beside another. No time is wrong, so none is judged.

use alloc::vec::Vec;
use core::fmt;

use tairix_abi::time::{MonotonicClock, NANOS_PER_MILLI, NANOS_PER_SEC_U64};

use crate::Error;

/// How long the frames of one round are drawn over, and the fewest and the most of them.
const ROUND_NS: u64 = NANOS_PER_SEC_U64;
const FEWEST: usize = 5;
const MOST: usize = 120;

/// What a [`Spread`] says as it is written, told before the first of them.
pub const HEADING: &str = "Milliseconds a frame: the middle one's, and in brackets the longest's.";

/// How long frames took, in nanoseconds: the middle one of them, and the longest.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Spread {
    /// The middle one's.
    pub middle: u64,
    /// The longest's.
    pub longest: u64,
}

impl Spread {
    /// Of `took`, in any order.
    #[must_use]
    pub fn of(took: &mut [u64]) -> Self {
        took.sort_unstable();
        Self {
            middle: took.get(took.len() / 2).copied().unwrap_or(0),
            longest: took.last().copied().unwrap_or(0),
        }
    }
}

impl fmt::Display for Spread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", Millis(self.middle), Millis(self.longest))
    }
}

/// Nanoseconds, told as milliseconds to the nearest tenth.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Millis(pub u64);

impl fmt::Display for Millis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const TENTH: u64 = NANOS_PER_MILLI / 10;
        let tenths = self.0.saturating_add(TENTH / 2) / TENTH;
        write!(f, "{}.{}", tenths / 10, tenths % 10)
    }
}

/// How long each frame of a round took.
pub struct Round<'a> {
    clock: &'a dyn MonotonicClock,
    began: u64,
    took: Vec<u64>,
}

impl fmt::Debug for Round<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Round")
            .field("took", &self.took)
            .finish_non_exhaustive()
    }
}

impl<'a> Round<'a> {
    /// One beginning now, by `clock`.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfMemory`] where there is no room for its frames.
    pub fn new(clock: &'a dyn MonotonicClock) -> Result<Self, Error> {
        let mut took = Vec::new();
        took.try_reserve_exact(MOST)
            .map_err(|_| Error::OutOfMemory)?;
        Ok(Self {
            clock,
            began: clock.now_ns(),
            took,
        })
    }

    /// Whether enough have been drawn for long enough.
    #[must_use]
    pub fn over(&self) -> bool {
        let gone = self.clock.now_ns().saturating_sub(self.began);
        self.took.len() >= MOST || (self.took.len() >= FEWEST && gone >= ROUND_NS)
    }

    /// Note a frame that took `ns`.
    pub fn note(&mut self, ns: u64) {
        self.took.push(ns);
    }

    /// How long they all took.
    #[must_use]
    pub fn spread(mut self) -> Spread {
        Spread::of(&mut self.took)
    }
}

#[cfg(test)]
#[path = "timing_tests.rs"]
mod tests;
