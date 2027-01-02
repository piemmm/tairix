use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use tairix_abi::gpu::{GPU_CLIENT_CALLS, GPU_COPY_MAX, GPU_REGION_MAX, GPU_REGION_MIN};

use super::{region_for, Parts, BESIDE, SHORT};
use crate::Error;

const REGION: usize = 4 << 20;

/// Whether no two of `spans` share a byte, and none leaves the region.
fn apart(mut spans: Vec<(usize, usize)>) -> bool {
    spans.sort_unstable();
    spans.windows(2).all(|pair| pair[0].1 <= pair[1].0)
        && spans.iter().all(|&(_, end)| end <= REGION)
}

/// As many short requests as a client has calls out, and a long one, hold the region at
/// once, no byte of it two of them's.
#[test]
fn a_clients_requests_lie_apart() {
    let parts = Parts::of(REGION).expect("parted");
    let mut held: Vec<_> = (0..GPU_CLIENT_CALLS)
        .map(|n| parts.take(if n == 0 { 0 } else { SHORT }).expect("a part"))
        .collect();
    held.push(parts.take(SHORT + 1).expect("the long part"));
    let spans = held.iter().map(|part| {
        let at = part.at();
        (at, at + part.span.len as usize)
    });
    assert!(apart(spans.collect()));
    // One let go is the next to be had.
    let freed = held.remove(3).at();
    assert_eq!(parts.take(1).expect("the part let go").at(), freed);
}

/// A request waits for a part to be let go where every one is held, and a long one for the
/// long part alone: none has one another holds yet.
#[test]
fn a_part_let_go_is_had_by_one_waiting() {
    let parts = Parts::of(REGION).expect("parted");
    for len in [SHORT, SHORT + 1] {
        let count = if len > SHORT { 1 } else { GPU_CLIENT_CALLS };
        let mut held: Vec<_> = (0..count).map(|_| parts.take(len).expect("held")).collect();
        let freed = held[0].at();
        let let_go = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| {
                let at = parts.take(len).expect("a part").at();
                (at, let_go.load(Ordering::SeqCst))
            });
            while !parts.awaited(len) {
                std::thread::yield_now();
            }
            let_go.store(true, Ordering::SeqCst);
            held.remove(0);
            let had = waiting.join().expect("had");
            assert_eq!(had, (freed, true), "the one let go, once it was");
        });
    }
}

#[test]
fn a_region_is_what_crosses_at_once_and_the_short_parts_beside_it() {
    assert_eq!(region_for(GPU_REGION_MIN), Some(GPU_REGION_MIN + BESIDE));
    assert_eq!(region_for(GPU_REGION_MIN - 1), None);
    assert!(region_for(tairix_spirv::MAX_MODULE_BYTES).is_some());
    assert_eq!(region_for(GPU_REGION_MAX - BESIDE), Some(GPU_REGION_MAX));
    assert_eq!(region_for(GPU_REGION_MAX - BESIDE + 1), None);
    assert!(Parts::of(BESIDE).is_none());
    let parts = Parts::of(REGION).expect("parted");
    assert_eq!((parts.long, parts.piece()), (REGION - BESIDE, GPU_COPY_MAX));
    assert_eq!(parts.take(parts.long + 1).err(), Some(Error::TooLarge));
    let least = Parts::of(GPU_REGION_MIN + BESIDE).expect("parted");
    assert_eq!(least.piece(), GPU_REGION_MIN);
}
