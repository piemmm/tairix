//! Deterministic fuzz harness for PKZIP's imploding.
//!
//! Imploded members reach the system inside zips a stranger made, so the
//! decoder is an untrusted-input parser. Its invariant: for any flags and
//! any input — noise, or sound trees over noise, read in any pieces — it
//! never panics and never makes more than it is asked for.
//!
//! A plain `cargo test` runs [`SMOKE_ITERATIONS`] from a fresh, logged seed;
//! `TAIRIX_FUZZ_BUDGET_SECS` extends the loop to a wall-clock budget.

use tairix_compress::implode::{Decoder, Flags, WINDOW};
use tairix_compress::Input;
use tairix_fuzzseed::Prng;

const SMOKE_ITERATIONS: u64 = 300;

struct Bytes<'a>(&'a [u8]);

impl Input for Bytes<'_> {
    fn byte(&mut self) -> Option<u8> {
        let (&first, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(first)
    }
}

/// A tree whose `symbols` symbols all have one length, as stored.
fn even_tree(symbols: usize, length: u8) -> Vec<u8> {
    let runs = symbols / 16;
    let mut bytes = vec![u8::try_from(runs - 1).expect("runs")];
    bytes.extend(std::iter::repeat_n(0xF0 | (length - 1), runs));
    bytes
}

/// Sound trees for `flags`, of lengths that fill their codes, then noise.
fn trees_then_noise(rng: &mut Prng, flags: Flags) -> Vec<u8> {
    let mut stream = Vec::new();
    if flags.literal_tree {
        stream.extend(even_tree(256, 8));
    }
    stream.extend(even_tree(64, 6));
    stream.extend(even_tree(64, 6));
    let mut noise = vec![0u8; rng.at_most(8192)];
    rng.fill(&mut noise);
    stream.extend(noise);
    stream
}

fn decode(stream: &[u8], flags: Flags, want: usize, piece: usize) {
    let Ok(mut decoder) = Decoder::new(vec![0u8; WINDOW], flags) else {
        return;
    };
    let mut input = Bytes(stream);
    let mut out = vec![0u8; want];
    let mut made = 0;
    while made < want {
        let end = (made + piece.max(1)).min(want);
        let Ok(got) = decoder.read(&mut input, &mut out[made..end]) else {
            return;
        };
        assert!(
            got <= end - made,
            "the decoder makes no more than it is asked for"
        );
        if got == 0 {
            return;
        }
        made += got;
    }
}

#[test]
fn fuzz_implode() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "fuzz_implode",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut iteration = 0u64;
    loop {
        let flags = Flags {
            large_window: rng.below(2) == 0,
            literal_tree: rng.below(2) == 0,
        };
        let sound = trees_then_noise(&mut rng, flags);
        let mut noise = vec![0u8; rng.at_most(4096)];
        rng.fill(&mut noise);
        let mut broken = sound.clone();
        for _ in 0..=rng.below(4) {
            let at = rng.below(broken.len());
            broken[at] ^= rng.edge_biased_u8().max(1);
        }
        for stream in [&sound[..], &broken[..], &noise[..]] {
            decode(stream, flags, 1 + rng.below(1 << 16), 1 + rng.below(4096));
        }
        iteration += 1;
        if !tairix_fuzzseed::within_budget(deadline) && iteration >= SMOKE_ITERATIONS {
            break;
        }
    }
}
