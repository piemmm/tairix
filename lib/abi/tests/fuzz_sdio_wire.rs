//! Deterministic fuzz harness for the `sdio-v1` wire: the channel between an
//! SDIO card's driver and the host controller's driver that publishes the
//! card.
//!
//! The host decodes every request from a driver it does not trust, and the
//! driver decodes every reply from a host it does not trust. The invariants
//! driven here:
//!
//! * decoding any byte image as a request or any reply never panics and
//!   never reads out of bounds;
//! * anything accepted re-encodes to exactly the bytes it came from, so no
//!   field a check passed over can ride along unseen;
//! * every operation of an accepted batch passes the checks the host relies
//!   on.
//!
//! A plain `cargo test` runs the fixed smoke sweep; `cargo xtask fuzz`
//! extends the loop to a wall-clock budget.

use tairix_abi::driver::sdio::{
    decode_facts_reply, decode_status, decode_transfer_reply, encode_facts_reply, encode_status,
    encode_transfer_reply, CardFacts, Direct, Extended, Extent, IoBatch, IoOp, SdioFault,
    SdioRequest, SDIO_MAX_OPS, SDIO_MAX_REPLY, SDIO_MAX_REQUEST,
};
use tairix_abi::Errno;
use tairix_fuzzseed::Prng;

const SMOKE_ITERATIONS: u64 = 4_000;

fn scramble(frame: &mut [u8], most: usize, rng: &mut Prng) {
    if frame.is_empty() {
        return;
    }
    for _ in 0..rng.at_most(most) {
        let pos = rng.below(frame.len());
        frame[pos] ^= rng.next_u8();
    }
}

fn encoded(request: &SdioRequest) -> Vec<u8> {
    let mut out = vec![0u8; SDIO_MAX_REQUEST];
    let len = request.encode(&mut out).expect("the seed encodes");
    out.truncate(len);
    out
}

fn request_seeds() -> Vec<Vec<u8>> {
    let batch = IoBatch::new(&[
        IoOp::Direct(Direct {
            function: 1,
            address: 0x1000E,
            write: None,
            read_back: false,
        }),
        IoOp::Direct(Direct {
            function: 1,
            address: 0x1000A,
            write: Some(0x2C),
            read_back: true,
        }),
        IoOp::Extended(Extended {
            function: 2,
            address: 0x8000,
            write: false,
            increment: false,
            extent: Extent::Bytes(64),
            offset: 512,
        }),
        IoOp::Extended(Extended {
            function: 2,
            address: 0x8000,
            write: true,
            increment: false,
            extent: Extent::Blocks(4),
            offset: 4096,
        }),
    ])
    .expect("a valid seed batch");
    [
        SdioRequest::Facts,
        SdioRequest::AwaitInterrupt,
        SdioRequest::EnableFunction {
            function: 2,
            enable: true,
        },
        SdioRequest::SetBlockSize {
            function: 2,
            size: 512,
        },
        SdioRequest::Transfer(batch),
    ]
    .iter()
    .map(encoded)
    .collect()
}

fn reply_seeds() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    let mut out = vec![0u8; SDIO_MAX_REPLY];
    for outcome in [Ok(()), Err(Errno::Busy)] {
        let len = encode_status(&mut out, outcome).expect("room for a status");
        seeds.push(out[..len].to_vec());
    }
    let facts = CardFacts {
        vendor: 0x02d0,
        device: 0xa9a6,
        functions: 3,
        wide_bus: true,
        clock_hz: 50_000_000,
        max_block: [64, 512, 512, 0, 0, 0, 0],
    };
    let len = encode_facts_reply(&mut out, &facts).expect("room for the facts");
    seeds.push(out[..len].to_vec());
    let mut read = [0u8; SDIO_MAX_OPS];
    read[0] = 0x43;
    let len = encode_transfer_reply(&mut out, Ok(&read)).expect("room for a transfer");
    seeds.push(out[..len].to_vec());
    let fault = SdioFault {
        at: 1,
        error: Errno::TimedOut,
    };
    let len = encode_transfer_reply(&mut out, Err((fault, &read))).expect("room for a fault");
    seeds.push(out[..len].to_vec());
    seeds
}

fn exercise_request(bytes: &[u8]) -> bool {
    let Ok(request) = SdioRequest::decode(bytes) else {
        return false;
    };
    if let SdioRequest::Transfer(batch) = &request {
        for op in batch.ops() {
            assert_eq!(op.validate(), Ok(()), "an accepted batch holds {op:?}");
        }
    }
    let mut out = vec![0u8; SDIO_MAX_REQUEST];
    let len = request
        .encode(&mut out)
        .expect("an accepted request re-encodes");
    assert_eq!(&out[..len], bytes, "a request was normalised on decode");
    true
}

fn exercise_replies(bytes: &[u8]) -> bool {
    let mut accepted = false;
    let mut out = vec![0u8; SDIO_MAX_REPLY];
    if let Some(status) = bytes
        .first_chunk::<4>()
        .filter(|_| bytes.len() == 4)
        .map(|word| i32::from_le_bytes(*word))
    {
        let outcome = match status {
            0 => Some(Ok(())),
            negative => Errno::try_from_status(negative).map(Err),
        };
        if let Some(outcome) = outcome {
            assert_eq!(decode_status(bytes), outcome);
            let len = encode_status(&mut out, outcome).expect("a status re-encodes");
            assert_eq!(&out[..len], bytes, "a status was normalised on decode");
            accepted = true;
        }
    }
    if let Ok(facts) = decode_facts_reply(bytes) {
        let len = encode_facts_reply(&mut out, &facts).expect("accepted facts re-encode");
        assert_eq!(&out[..len], bytes, "the facts were normalised on decode");
        accepted = true;
    }
    if let Ok(outcome) = decode_transfer_reply(bytes) {
        let len = match &outcome {
            Ok(read) => encode_transfer_reply(&mut out, Ok(read)),
            Err((fault, read)) => encode_transfer_reply(&mut out, Err((*fault, read))),
        }
        .expect("an accepted transfer reply re-encodes");
        assert_eq!(
            &out[..len],
            bytes,
            "a transfer reply was normalised on decode"
        );
        accepted = true;
    }
    accepted
}

/// Seeds and the check every frame of their kind gets.
type Family<'a> = (&'a [Vec<u8>], fn(&[u8]) -> bool);

fn mutate(seed: &[u8], rng: &mut Prng, exercise: fn(&[u8]) -> bool) {
    let mut mutated = seed.to_vec();
    scramble(&mut mutated, 8, rng);
    exercise(&mutated);
    exercise(&seed[..rng.at_most(seed.len())]);
    let mut longer = seed.to_vec();
    longer.push(rng.next_u8());
    exercise(&longer);
}

#[test]
fn decoding_any_sdio_frame_never_panics() {
    let requests = request_seeds();
    let replies = reply_seeds();
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "decoding_any_sdio_frame_never_panics",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let families: [Family<'_>; 2] = [(&requests, exercise_request), (&replies, exercise_replies)];
    for (seeds, exercise) in families {
        for seed in seeds {
            assert!(exercise(seed), "every seed decodes and round-trips");
        }
    }
    let mut iteration: u64 = 0;
    loop {
        let seed = rng.pick(&requests).clone();
        mutate(&seed, &mut rng, exercise_request);
        let seed = rng.pick(&replies).clone();
        mutate(&seed, &mut rng, exercise_replies);
        let mut noise = vec![0u8; rng.at_most(SDIO_MAX_REQUEST + 8)];
        rng.fill(&mut noise);
        exercise_request(&noise);
        exercise_replies(&noise);

        iteration += 1;
        if !tairix_fuzzseed::within_budget(deadline) && iteration >= SMOKE_ITERATIONS {
            break;
        }
    }
}
