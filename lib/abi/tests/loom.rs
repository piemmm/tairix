//! Loom model-checking harness for the shared PCM and frame rings.
//!
//! Driven by `cargo xtask loom`, which is the only thing that builds this
//! file: loom replaces the ring's atomics wholesale, so it needs a
//! whole-crate rebuild under its own `--cfg` and cannot ride the ordinary
//! test pass. Directly, that is:
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p tairix-abi --test loom --release
//! ```
//!
//! Without the `loom` cfg the file compiles to an empty test binary, so the
//! default `cargo test` workflow stays fast.
//!
//! # What this catches that the matrix cannot
//!
//! [`PcmRing`] is a lock-free single-producer/single-consumer protocol: the
//! producer writes a frame's bytes then **releases** its position, and the
//! consumer **acquires** that position before reading them. On a
//! total-store-ordered host — every x86 developer machine and CI runner —
//! a release store and a relaxed one compile to the same instruction, so the
//! whole test suite would pass with both orderings downgraded and the defect
//! would surface years later on a weakly-ordered machine.
//!
//! A model over the counters alone could not catch that either: per-location
//! coherence already gives monotonicity, and the edge's whole purpose is the
//! visibility of the *data* it orders. So the model below hangs a payload off
//! the real edge. The producer writes a cell, then calls [`PcmRing::write`];
//! the consumer calls [`PcmRing::read`] and, **only** where that returned
//! frames, reads the cell. Nothing else connects the two threads — no join,
//! no lock, no second atomic — so the cell's two accesses are ordered by this
//! code's own release/acquire pair or not at all. Downgrade either and loom
//! reports the race on the cell.
//!
//! The two sides carry their own sample areas, because the shared byte region
//! two processes map is not something the model checker can see into: it
//! instruments its own cells and atomics, and plain bytes are invisible to it.
//! The "no torn frame" half therefore stays with `tests/audio_ring_spsc.rs`,
//! which drives both sides concurrently over one region, each through its own
//! handle, and with `fuzz_audio`, which drives every operation over positions
//! a hostile peer could have written.

#![cfg(loom)]

use loom::cell::UnsafeCell;
use loom::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use loom::sync::Arc;
use loom::thread;

use tairix_abi::driver::audio::SampleFormat;
use tairix_abi::driver::audio_ring::{PcmGeometry, PcmRing};
use tairix_abi::driver::net_ring::{FrameRing, RingGeometry, RING_HEADER_LEN};

/// Frames the modelled ring holds. Two is the protocol's own minimum and the
/// smallest state space that still lets the ring fill.
const FRAMES: u32 = 2;

/// The payload the ring's publication is being asked to order.
///
/// A cell rather than an atomic on purpose: loom only reports a causality
/// violation for an access it can see is unsynchronised, and an atomic would
/// be synchronised by definition.
struct Payload(UnsafeCell<u64>);

// SAFETY: the two accesses are ordered by the ring's own release/acquire
// pair, which is precisely the claim under test — if that ordering does not
// hold, loom reports it rather than the program misbehaving silently.
unsafe impl Sync for Payload {}
// SAFETY: as for `Sync` — the value is shared between the model's two
// threads and reached only through the ring's publication.
unsafe impl Send for Payload {}

/// The value the producer publishes, chosen so a stale read of the cell's
/// initial zero is unmistakable.
const PUBLISHED: u64 = 0xA5A5_5A5A_DEAD_BEEF;

fn geometry() -> PcmGeometry {
    PcmGeometry::new(FRAMES, SampleFormat::S16, 1).expect("a valid geometry")
}

/// One frame in the modelled geometry.
fn frame() -> [u8; 2] {
    [0x34, 0x12]
}

/// The producer's release must be what makes its payload visible to a
/// consumer that acquired the published position.
#[test]
fn loom_pcm_ring_publication_orders_the_frames_it_points_at() {
    loom::model(|| {
        let producer = Arc::new(AtomicU64::new(0));
        let consumer = Arc::new(AtomicU64::new(0));
        let payload = Arc::new(Payload(UnsafeCell::new(0)));

        let writer = {
            let producer = Arc::clone(&producer);
            let consumer = Arc::clone(&consumer);
            let payload = Arc::clone(&payload);
            thread::spawn(move || {
                // SAFETY: this thread is the sole writer of the cell, and it
                // writes before publishing the position the reader acquires.
                payload.0.with_mut(|slot| unsafe { *slot = PUBLISHED });
                let mut samples = [0u8; (FRAMES as usize) * 2];
                let mut ring =
                    PcmRing::over_counters(&producer, &consumer, &mut samples, geometry())
                        .expect("the producer binds");
                ring.write(&frame()).expect("a healthy ring");
            })
        };

        let mut samples = [0u8; (FRAMES as usize) * 2];
        let mut ring = PcmRing::over_counters(&producer, &consumer, &mut samples, geometry())
            .expect("the consumer binds");
        let mut out = [0u8; 2];
        // Bounded attempts rather than a spin: loom explores every ordering,
        // so the executions where the write is already visible are covered,
        // and the ones where it is not simply have nothing to assert. There
        // is deliberately no join before this — a join would order the two
        // threads by itself and hide exactly the defect being hunted.
        for _ in 0..3 {
            if ring.read(&mut out).expect("a healthy ring") > 0 {
                // SAFETY: the read returned frames, so this side acquired the
                // position the writer released after storing the payload.
                let seen = payload.0.with(|slot| unsafe { *slot });
                assert_eq!(
                    seen, PUBLISHED,
                    "a consumer that observed the position saw stale bytes"
                );
                break;
            }
            thread::yield_now();
        }

        writer.join().expect("the producer thread");
    });
}

/// Whatever the interleaving, neither side ever sees a pair the ring refuses
/// and neither position ever goes backwards.
#[test]
fn loom_pcm_ring_positions_stay_coherent_under_every_interleaving() {
    loom::model(|| {
        let producer = Arc::new(AtomicU64::new(0));
        let consumer = Arc::new(AtomicU64::new(0));

        let writer = {
            let producer = Arc::clone(&producer);
            let consumer = Arc::clone(&consumer);
            thread::spawn(move || {
                let mut samples = [0u8; (FRAMES as usize) * 2];
                let mut ring =
                    PcmRing::over_counters(&producer, &consumer, &mut samples, geometry())
                        .expect("the producer binds");
                let mut published = 0u64;
                for _ in 0..2 {
                    let taken = ring.write(&frame()).expect("positions stay sane");
                    published += u64::from(taken);
                    let now = ring.producer_position().expect("positions stay sane");
                    assert_eq!(now.get(), published, "the producer position lied");
                    assert!(
                        ring.writable_frames().expect("positions stay sane") <= FRAMES,
                        "the ring offered more room than it has"
                    );
                }
            })
        };

        let mut samples = [0u8; (FRAMES as usize) * 2];
        let mut ring = PcmRing::over_counters(&producer, &consumer, &mut samples, geometry())
            .expect("the consumer binds");
        let mut out = [0u8; 2];
        let mut taken_total = 0u64;
        for _ in 0..3 {
            let taken = ring.read(&mut out).expect("positions stay sane");
            taken_total += u64::from(taken);
            let now = ring.consumer_position().expect("positions stay sane");
            assert_eq!(now.get(), taken_total, "the consumer position lied");
            assert!(
                ring.readable_frames().expect("positions stay sane") <= FRAMES,
                "the ring offered more frames than it holds"
            );
        }

        writer.join().expect("the producer thread");
        assert!(
            ring.readable_frames().expect("positions stay sane") <= FRAMES,
            "the ring ended over-full"
        );
    });
}

/// Slots the modelled frame ring holds: the fewest that still lets a stale
/// frame stand ahead of a current one.
const SLOTS: u32 = 2;

/// Each slot's capacity: the least a ring may be built with.
const CAP: u32 = RingGeometry::MIN_SLOT_CAPACITY;

/// The attachment the consumer is on.
const LIVE: u32 = 2;

/// The attachment the consumer has left.
const STALE: u32 = 1;

/// A frame of the modelled ring.
const FRAME: [u8; 60] = [0x5A; 60];

/// Bytes of one frame ring's slot area.
fn slot_area_len() -> usize {
    RingGeometry::new(SLOTS, SLOTS, CAP, CAP, 1)
        .expect("a valid geometry")
        .rx_ring_len()
        - RING_HEADER_LEN
}

/// The consumer's slot area as `stamps` pushed in turn leave it.
///
/// The model checker sees only its own cells and atomics, never one region two
/// threads map, so the consumer reads a slot area of its own holding what the
/// producer's pushes write to theirs: the counters are the shared state, and
/// what the model covers is the ordering they carry.
fn as_pushed(stamps: &[u32]) -> Vec<u8> {
    let mut slots = vec![0u8; slot_area_len()];
    let (producer, consumer) = (AtomicU32::new(0), AtomicU32::new(0));
    let mut ring = FrameRing::over_counters(&producer, &consumer, &mut slots, SLOTS, CAP)
        .expect("the mirror binds");
    for &stamp in stamps {
        ring.push(stamp, &FRAME).expect("the mirror has room");
    }
    slots
}

/// A consumer that sheds the frame made for the attachment it left and takes
/// the one made for its own sees everything the producer published before
/// queueing it: the shedding walk reads under the same acquire as the take.
#[test]
fn loom_frame_ring_shedding_still_orders_the_frame_it_takes() {
    loom::model(|| {
        let producer = Arc::new(AtomicU32::new(0));
        let consumer = Arc::new(AtomicU32::new(0));
        let payload = Arc::new(Payload(UnsafeCell::new(0)));

        let writer = {
            let producer = Arc::clone(&producer);
            let consumer = Arc::clone(&consumer);
            let payload = Arc::clone(&payload);
            thread::spawn(move || {
                let mut slots = vec![0u8; slot_area_len()];
                let mut ring =
                    FrameRing::over_counters(&producer, &consumer, &mut slots, SLOTS, CAP)
                        .expect("the producer binds");
                ring.push(STALE, &FRAME).expect("room");
                // SAFETY: this thread is the sole writer of the cell, and it
                // writes before publishing the frame the reader may take.
                payload.0.with_mut(|slot| unsafe { *slot = PUBLISHED });
                ring.push(LIVE, &FRAME).expect("room");
            })
        };

        let mut slots = as_pushed(&[STALE, LIVE]);
        let mut ring = FrameRing::over_counters(&producer, &consumer, &mut slots, SLOTS, CAP)
            .expect("the consumer binds");
        let mut out = [0u8; CAP as usize];
        for _ in 0..3 {
            if ring.pop(LIVE, &mut out).expect("a healthy ring").is_some() {
                // SAFETY: the pop took the current frame, so this side
                // acquired the counter the writer released after the cell.
                let seen = payload.0.with(|slot| unsafe { *slot });
                assert_eq!(
                    seen, PUBLISHED,
                    "a frame taken past a stale one saw stale bytes"
                );
                break;
            }
            thread::yield_now();
        }

        writer.join().expect("the producer thread");
    });
}

/// A consumer releasing every stale frame it finds in one publication, while
/// the producer races to refill what it frees, never sees the counters pass
/// each other or the ring over-full.
#[test]
fn loom_frame_ring_shedding_keeps_the_counters_coherent() {
    loom::model(|| {
        let producer = Arc::new(AtomicU32::new(0));
        let consumer = Arc::new(AtomicU32::new(0));

        let writer = {
            let producer = Arc::clone(&producer);
            let consumer = Arc::clone(&consumer);
            thread::spawn(move || {
                let mut slots = vec![0u8; slot_area_len()];
                let mut ring =
                    FrameRing::over_counters(&producer, &consumer, &mut slots, SLOTS, CAP)
                        .expect("the producer binds");
                ring.push(STALE, &FRAME).expect("room");
                ring.push(STALE, &FRAME).expect("room");
                for _ in 0..2 {
                    if ring.push(STALE, &FRAME).is_ok() {
                        break;
                    }
                    thread::yield_now();
                }
                assert!(ring.len().expect("coherent counters") <= SLOTS);
            })
        };

        let mut slots = as_pushed(&[STALE, STALE]);
        let mut ring = FrameRing::over_counters(&producer, &consumer, &mut slots, SLOTS, CAP)
            .expect("the consumer binds");
        let mut out = [0u8; CAP as usize];
        for _ in 0..3 {
            assert_eq!(
                ring.pop(LIVE, &mut out).expect("coherent counters"),
                None,
                "no frame was made for this attachment"
            );
            assert!(ring.len().expect("coherent counters") <= SLOTS);
        }

        writer.join().expect("the producer thread");
        assert!(
            consumer.load(Ordering::Acquire) <= producer.load(Ordering::Acquire),
            "the consumer released a frame never queued"
        );
    });
}

/// A consumer discarding what is queued in one publication, while the
/// producer races to refill the room it frees, never releases a frame queued
/// after it looked, nor sees the counters pass each other or the ring
/// over-full.
#[test]
fn loom_frame_ring_discard_keeps_the_counters_coherent() {
    loom::model(|| {
        let producer = Arc::new(AtomicU32::new(0));
        let consumer = Arc::new(AtomicU32::new(0));

        let writer = {
            let producer = Arc::clone(&producer);
            let consumer = Arc::clone(&consumer);
            thread::spawn(move || {
                let mut slots = vec![0u8; slot_area_len()];
                let mut ring =
                    FrameRing::over_counters(&producer, &consumer, &mut slots, SLOTS, CAP)
                        .expect("the producer binds");
                ring.push(STALE, &FRAME).expect("room");
                ring.push(STALE, &FRAME).expect("room");
                for _ in 0..2 {
                    if ring.push(STALE, &FRAME).is_ok() {
                        break;
                    }
                    thread::yield_now();
                }
                assert!(ring.len().expect("coherent counters") <= SLOTS);
            })
        };

        let mut slots = as_pushed(&[STALE, STALE]);
        let mut ring = FrameRing::over_counters(&producer, &consumer, &mut slots, SLOTS, CAP)
            .expect("the consumer binds");
        ring.discard_queued().expect("coherent counters");
        assert!(ring.len().expect("coherent counters") <= SLOTS);

        writer.join().expect("the producer thread");
        assert!(
            consumer.load(Ordering::Acquire) <= producer.load(Ordering::Acquire),
            "the consumer released a frame never queued"
        );
    });
}

/// A pass against a ring its producer keeps refilling takes at most a ring's
/// worth, however the two interleave: a reader that took until it found the
/// ring empty could be held for as long as the producer kept up.
#[test]
fn loom_frame_ring_pass_takes_at_most_a_ring_from_a_ring_kept_full() {
    loom::model(|| {
        let producer = Arc::new(AtomicU32::new(SLOTS));
        let consumer = Arc::new(AtomicU32::new(0));

        let writer = {
            let producer = Arc::clone(&producer);
            let consumer = Arc::clone(&consumer);
            thread::spawn(move || {
                let mut slots = vec![0u8; slot_area_len()];
                let mut ring =
                    FrameRing::over_counters(&producer, &consumer, &mut slots, SLOTS, CAP)
                        .expect("the producer binds");
                for _ in 0..SLOTS {
                    for _ in 0..2 {
                        if ring.push(LIVE, &FRAME).is_ok() {
                            break;
                        }
                        thread::yield_now();
                    }
                }
            })
        };

        let mut slots = as_pushed(&[LIVE, LIVE]);
        let mut ring = FrameRing::over_counters(&producer, &consumer, &mut slots, SLOTS, CAP)
            .expect("the consumer binds");
        let mut scratch = [0u8; CAP as usize];
        let mut taken = 0;
        ring.take_pass(LIVE, &mut scratch, |_, _| {
            taken += 1;
            Ok(())
        })
        .expect("a healthy ring");
        assert!(taken <= SLOTS, "{taken} frames in one pass");

        writer.join().expect("the producer thread");
    });
}
