//! Deterministic fuzz harness for the wireless service's store document.
//!
//! The document is the service's own, in its owner-only directory, but a
//! volume can be damaged and a disk imaged elsewhere: its decoder is driven
//! as untrusted input. The invariants:
//!
//! * decoding any bytes never panics and never reads out of bounds;
//! * a document that decodes re-encodes to exactly the bytes it came from,
//!   so nothing a check passed over rides along unseen;
//! * nothing decodes past the store's bounds.
//!
//! A plain `cargo test` runs the fixed smoke sweep; `cargo xtask fuzz`
//! extends the loop to a wall-clock budget.

use tairix_abi::wlan::{NetworkKey, SecurityFamily, Ssid, KNOWN_NETWORKS_MAX};
use tairix_fuzzseed::Prng;
use tairix_wlan::profile::{Known, Profile};
use tairix_wlan::MacAddress;
use tairix_wland::store::{decode, encode, Powers, RADIOS_REMEMBERED, STORE_MAX};

const SMOKE_ITERATIONS: u64 = 4_000;

/// A document holding one network of each credential and a radio.
fn seed() -> Vec<u8> {
    let mut known = Known::new(&[3; 32]);
    let network = |ssid: &[u8], family| NetworkKey {
        ssid: Ssid::new(ssid).expect("a seed name"),
        family,
    };
    known
        .insert(Profile::new(network(b"cafe", SecurityFamily::Open), b"").expect("open"))
        .expect("room");
    known
        .insert(
            Profile::new(network(b"home", SecurityFamily::Personal), b"correct horse")
                .expect("passphrase"),
        )
        .expect("room");
    known
        .insert(
            Profile::new(network(b"office", SecurityFamily::Personal), &[b'9'; 64]).expect("psk"),
        )
        .expect("room");
    let mut radios = Powers::default();
    radios.set(MacAddress::new([2, 0, 0, 0, 0, 1]), false);
    encode(&known, &radios).expect("the seed encodes").to_vec()
}

fn exercise(bytes: &[u8]) {
    let Ok(stored) = decode(bytes) else {
        return;
    };
    assert!(bytes.len() <= STORE_MAX);
    assert!(stored.known.len() <= KNOWN_NETWORKS_MAX);
    assert!(stored.radios.len() <= RADIOS_REMEMBERED);
    let again = encode(&stored.known, &stored.radios).expect("an accepted document re-encodes");
    assert_eq!(&again[..], bytes, "a document was normalised on decode");
}

#[test]
fn decoding_any_store_never_panics_and_round_trips() {
    let seed = seed();
    exercise(&seed);
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "decoding_any_store_never_panics_and_round_trips",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut iteration: u64 = 0;
    loop {
        let mut mutated = seed.clone();
        for _ in 0..rng.at_most(6) {
            let at = rng.below(mutated.len());
            mutated[at] ^= rng.next_u8();
        }
        exercise(&mutated);
        exercise(&mutated[..rng.at_most(mutated.len())]);
        let mut noise = vec![0u8; rng.at_most(400)];
        rng.fill(&mut noise);
        exercise(&noise);
        iteration += 1;
        if !tairix_fuzzseed::within_budget(deadline) && iteration >= SMOKE_ITERATIONS {
            break;
        }
    }
}
