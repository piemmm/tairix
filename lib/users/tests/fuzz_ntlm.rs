//! Deterministic fuzz harness for the `lib/users` NT-hash store parser.
//!
//! `/System/Security/Ntlm` is read by the kernel at root unlock, so its bytes
//! are outside the reader's trust boundary: a corrupted store is refused,
//! never trusted. Two invariants are driven against arbitrary bytes:
//!
//! * [`tairix_users::NtlmStore::parse`] never panics, whatever it is fed;
//! * a store that parses serialises back to exactly the bytes it was parsed
//!   from, since the format admits one spelling per store.
//!
//! A plain `cargo test` runs the fixed [`SMOKE_ITERATIONS`] sweep;
//! `cargo xtask fuzz` exports `TAIRIX_FUZZ_BUDGET_SECS` to extend it to a
//! wall-clock budget.

use tairix_crypto::ntlm::NtHash;
use tairix_fuzzseed::Prng;
use tairix_users::{NtlmStore, Uid, NTLM_FORMAT_HEADER};

/// Fixed-iteration sweep run once by a plain `cargo test` (no budget set).
const SMOKE_ITERATIONS: u64 = 20_000;

/// Largest noise fed straight to the parser.
const MAX_NOISE: usize = 1024;

/// The format's own alphabet, so mutations reach past the first checks.
const ALPHABET: &[u8] = b"0123456789abcdefABCDEF:\nreadywaitingtairix-ntlm-v1 \xff";

/// Real stores built through the public operations, so the harness holds no
/// second copy of the format.
fn templates() -> Vec<Vec<u8>> {
    let mut stores = vec![NtlmStore::new()];
    let mut mixed = NtlmStore::new();
    for (uid, hash) in [
        (0, None),
        (1000, Some([0x5a; 16])),
        (u32::MAX, Some([0; 16])),
    ] {
        mixed.turn_on(Uid(uid)).expect("room");
        if let Some(bytes) = hash {
            assert!(mixed.capture(Uid(uid), NtHash::from_bytes(bytes)));
        }
    }
    stores.push(mixed);
    stores
        .iter()
        .map(|store| store.serialise().expect("held").to_vec())
        .collect()
}

/// Parse `text`; a store that parses must spell itself back exactly.
fn exercise(text: &[u8]) {
    let Ok(store) = NtlmStore::parse(text) else {
        return;
    };
    assert_eq!(
        &*store.serialise().expect("held"),
        text,
        "a parsed store has one spelling"
    );
}

#[test]
fn parsing_any_ntlm_store_never_panics_and_round_trips() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let corpus = templates();
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "parsing_any_ntlm_store_never_panics_and_round_trips",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));

    let mut iteration: u64 = 0;
    loop {
        let template = rng.pick(&corpus);
        let mut mutated = template.clone();
        for _ in 0..rng.at_most(8) {
            if mutated.is_empty() {
                break;
            }
            let at = rng.below(mutated.len());
            mutated[at] = *rng.pick(ALPHABET);
        }
        exercise(&mutated);

        exercise(&template[..rng.at_most(template.len())]);

        let mut spliced = Vec::from(NTLM_FORMAT_HEADER.as_bytes());
        spliced.push(b'\n');
        for _ in 0..rng.at_most(MAX_NOISE) {
            spliced.push(*rng.pick(ALPHABET));
        }
        exercise(&spliced);

        let noise: Vec<u8> = (0..rng.at_most(MAX_NOISE))
            .map(|_| *rng.pick(ALPHABET))
            .collect();
        exercise(&noise);

        iteration += 1;
        if !tairix_fuzzseed::within_budget(deadline) && iteration >= SMOKE_ITERATIONS {
            break;
        }
    }
}
