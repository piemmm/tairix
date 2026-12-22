//! Concurrency proof for the frame-ring transport.
//!
//! Across processes the two sides of a [`FrameRing`] run at the same time:
//! a NIC driver woken by its device interrupt fills the receive ring and
//! rings a doorbell, and the network stack drains that ring without calling
//! back into the driver. The counters are therefore atomics with a
//! release/acquire discipline, and this test is what holds that discipline
//! honest — the in-crate unit tests drive one side at a time and cannot.
//!
//! The two sides each bind their *own* `FrameRing` over the *same* bytes,
//! exactly as two processes each map one `shm` region. That aliasing is the
//! situation being tested, so it is created deliberately here (a test may
//! use `unsafe`; the shipped code never aliases a region within one address
//! space).
//!
//! What it proves: every frame crosses exactly once, in order, with its
//! payload intact, and the consumer never reads a slot the producer had not
//! finished writing — a torn slot would show up as a payload that does not
//! match its sequence stamp. Copies made for another attachment are
//! interleaved, and none is ever taken.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use tairix_abi::driver::net_ring::{aligned_region, FrameRing, RingGeometry, REGION_ALIGN_PADDING};
use tairix_fuzzseed::region::SharedRegion;

/// Ring dimensions: enough slots to allow real overlap, small enough that
/// the ring genuinely fills and the producer has to wait.
const SLOTS: u32 = 8;

/// Slot capacity, comfortably above the stamped payload below.
const CAP: u32 = 256;

/// Frames pushed through the ring. Large enough that the counters cycle the
/// slot array hundreds of times and both sides block on each other often.
const FRAMES: u32 = 20_000;

/// Payload length of each frame.
const PAYLOAD_LEN: usize = 200;

/// The attachment the consumer is on, which the frames that must arrive are
/// made for.
const LIVE: u32 = 2;

/// The attachment the copies that must never arrive are made for.
const STALE: u32 = 1;

/// One frame in this many is preceded by copies made for [`STALE`].
const STALE_EVERY: u32 = 3;

/// The copies before such a frame: more than two rings' worth, so a consumer
/// shedding them meets more than one ring's worth at once.
const STALE_RUN: u32 = 2 * SLOTS + 1;

/// Build the frame for `seq`: the sequence number little-endian, then a
/// byte pattern derived from it, so a torn or stale slot cannot masquerade
/// as a valid frame.
fn frame_for(seq: u32) -> Vec<u8> {
    let mut frame = vec![0u8; PAYLOAD_LEN];
    frame[..4].copy_from_slice(&seq.to_le_bytes());
    let fill = u8::try_from(seq & 0xff).expect("masked to a byte");
    for (offset, byte) in frame[4..].iter_mut().enumerate() {
        *byte = fill ^ u8::try_from(offset & 0xff).expect("masked to a byte");
    }
    frame
}

/// Queue `frame` for `attachment`, yielding while the ring is full: that is
/// back-pressure, not an error. Answers `false`, queueing nothing, once the
/// consumer is gone, so a consumer that failed fails the test rather than
/// leaving the producer waiting on a ring nobody drains.
fn push_waiting(
    ring: &mut FrameRing<'_>,
    attachment: u32,
    frame: &[u8],
    consumer_gone: &AtomicBool,
) -> bool {
    loop {
        match ring.push(attachment, frame) {
            Ok(()) => return true,
            Err(tairix_abi::Errno::NoSpace) if consumer_gone.load(Ordering::Acquire) => {
                return false;
            }
            Err(tairix_abi::Errno::NoSpace) => thread::yield_now(),
            Err(other) => panic!("producer push failed: {other:?}"),
        }
    }
}

/// Says the consumer is gone as it goes, however it goes.
struct Gone(Arc<AtomicBool>);

impl Drop for Gone {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[test]
fn a_concurrent_producer_and_consumer_move_every_frame_exactly_once() {
    // One ring's length, via the public geometry (both directions share
    // the slot count and capacity here).
    let ring_len = RingGeometry::new(SLOTS, SLOTS, CAP, CAP, 1)
        .expect("valid geometry")
        .rx_ring_len();
    let region = aligned_region(vec![0; ring_len + REGION_ALIGN_PADDING].leak(), ring_len)
        .expect("aligned region");
    let shared = Arc::new(SharedRegion::over(region));
    // Set when the producer has pushed its last frame, so a consumer that
    // finds the ring empty knows whether more is coming.
    let done = Arc::new(AtomicBool::new(false));
    let consumer_gone = Arc::new(AtomicBool::new(false));

    let producer = {
        let shared = Arc::clone(&shared);
        let done = Arc::clone(&done);
        let consumer_gone = Arc::clone(&consumer_gone);
        thread::spawn(move || {
            // SAFETY: this thread is the ring's sole producer, as `view`
            // requires.
            let region = unsafe { shared.view() };
            let mut ring = FrameRing::bind(region, SLOTS, CAP).expect("producer binds");
            for seq in 0..FRAMES {
                let frame = frame_for(seq);
                // A stale copy carries the very bytes the consumer expects
                // next, so taking it would desynchronise every later frame.
                let stale = if seq % STALE_EVERY == 0 { STALE_RUN } else { 0 };
                let queued = (0..stale)
                    .all(|_| push_waiting(&mut ring, STALE, &frame, &consumer_gone))
                    && push_waiting(&mut ring, LIVE, &frame, &consumer_gone);
                if !queued {
                    return;
                }
            }
            done.store(true, Ordering::Release);
        })
    };

    let consumer = {
        let shared = Arc::clone(&shared);
        let done = Arc::clone(&done);
        let gone = Gone(Arc::clone(&consumer_gone));
        thread::spawn(move || {
            let _gone = gone;
            // SAFETY: this thread is the ring's sole consumer, as `view`
            // requires.
            let region = unsafe { shared.view() };
            let mut ring = FrameRing::bind(region, SLOTS, CAP).expect("consumer binds");
            let mut out = vec![0u8; CAP as usize];
            let mut expected = 0u32;
            while expected < FRAMES {
                // Read the flag *before* the pop. Read after, it could
                // report pushes that happened since the ring was observed
                // empty, and the emptiness check below would fire on a
                // healthy run — the flag has to be the older observation
                // for "finished and empty" to mean "drained".
                let finished = done.load(Ordering::Acquire);
                match ring.pop(LIVE, &mut out) {
                    Ok(Some(len)) => {
                        assert_eq!(len, PAYLOAD_LEN, "frame {expected} arrived truncated");
                        assert_eq!(
                            &out[..len],
                            frame_for(expected).as_slice(),
                            "frame {expected} arrived torn, stale, or out of order"
                        );
                        expected += 1;
                    }
                    // Empty is not end-of-stream unless the producer had
                    // already finished when we looked.
                    Ok(None) => {
                        assert!(
                            !finished,
                            "producer finished but only {expected} of {FRAMES} frames arrived"
                        );
                        thread::yield_now();
                    }
                    Err(other) => panic!("consumer pop failed: {other:?}"),
                }
            }
            expected
        })
    };

    let received = consumer.join().expect("consumer thread");
    producer.join().expect("producer thread");
    assert_eq!(received, FRAMES, "every frame crossed exactly once");
}
