//! Test-only deterministic [`RandomSource`] for the engine tests: a
//! reproducible `SplitMix64` stream, so the engines behave the same run to run
//! while still drawing distinct, non-reserved identifiers.

use alloc::boxed::Box;

use tairix_mix::{SplitMix64, GOLDEN_GAMMA};

use crate::iface::RandomSource;

/// A deterministic randomness source: a `SplitMix64` stream, so
/// temporary identifiers are distinct across draws yet reproducible
/// run to run.
#[derive(Debug)]
pub(crate) struct SeqRandom {
    draws: SplitMix64,
}

impl SeqRandom {
    /// A source seeded with `SplitMix64`'s own increment.
    pub(crate) fn new() -> Self {
        Self::seeded(GOLDEN_GAMMA)
    }

    /// A source with a caller-chosen seed, so a test can force a
    /// distinct identifier stream.
    pub(crate) fn seeded(seed: u64) -> Self {
        Self {
            draws: SplitMix64::new(seed),
        }
    }
}

impl RandomSource for SeqRandom {
    fn fill_random(&mut self, out: &mut [u8]) {
        for chunk in out.chunks_mut(8) {
            let bytes = self.draws.next_u64().to_le_bytes();
            let len = chunk.len();
            chunk.copy_from_slice(&bytes[..len]);
        }
    }
}

/// A boxed deterministic source for `Iface::new` / `Stack::new`.
pub(crate) fn random_source() -> Box<dyn RandomSource> {
    Box::new(SeqRandom::new())
}
