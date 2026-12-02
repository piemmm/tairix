use super::*;
use alloc::vec::Vec;

const FRAME: usize = 4;

/// A ring of `room` frames that plays nothing until told.
struct Ring {
    frame: usize,
    room: usize,
    held: Vec<u8>,
    refuse: bool,
}

impl Ring {
    fn of(frames: usize) -> Self {
        Self::framed(FRAME, frames)
    }

    fn framed(frame: usize, frames: usize) -> Self {
        Self {
            frame,
            room: frames,
            held: Vec::new(),
            refuse: false,
        }
    }

    fn append(&mut self, samples: &[u8]) -> Result<usize, ()> {
        if self.refuse {
            return Err(());
        }
        let free = self.room * self.frame - self.held.len();
        let taken = samples.len().min(free) / self.frame * self.frame;
        self.held.extend_from_slice(&samples[..taken]);
        Ok(taken)
    }

    fn play(&mut self, frames: usize) -> Vec<u8> {
        let n = (frames * self.frame).min(self.held.len());
        self.held.drain(..n).collect()
    }

    fn queued(&self) -> u32 {
        u32::try_from(self.held.len() / self.frame).unwrap()
    }
}

fn frames(from: u8, count: u8) -> Vec<u8> {
    (from..from + count).flat_map(|n| [n; FRAME]).collect()
}

fn backlog(frame: usize, most: u32) -> Backlog {
    Backlog::new(frame, most).unwrap()
}

fn play(backlog: &mut Backlog, ring: &mut Ring, samples: &[u8]) -> Result<(), ()> {
    backlog.play(samples, |bytes| ring.append(bytes))
}

fn feed(backlog: &mut Backlog, ring: &mut Ring) -> Result<(), ()> {
    backlog.feed(|bytes| ring.append(bytes))
}

#[test]
fn sound_goes_straight_through_and_waits_in_order_while_the_ring_is_full() {
    let (mut backlog, mut ring) = (backlog(FRAME, 100), Ring::of(4));
    play(&mut backlog, &mut ring, &frames(0, 3)).unwrap();
    assert_eq!(ring.queued() + backlog.frames(), 3);
    play(&mut backlog, &mut ring, &frames(3, 3)).unwrap();
    assert_eq!(ring.queued(), 4, "the ring full");
    assert_eq!(backlog.frames(), 2, "two waiting beside it");
    assert_eq!(ring.play(2), frames(0, 2));
    feed(&mut backlog, &mut ring).unwrap();
    play(&mut backlog, &mut ring, &frames(6, 1)).unwrap();
    assert_eq!(ring.play(4), frames(2, 4));
    feed(&mut backlog, &mut ring).unwrap();
    assert_eq!(ring.play(4), frames(6, 1), "in order, none lost");
}

#[test]
fn sound_too_far_ahead_drops_its_oldest() {
    let (mut backlog, mut ring) = (backlog(FRAME, 3), Ring::of(1));
    play(&mut backlog, &mut ring, &frames(0, 2)).unwrap();
    play(&mut backlog, &mut ring, &frames(2, 3)).unwrap();
    assert_eq!(
        ring.queued() + backlog.frames(),
        4,
        "the ring's one and the newest three"
    );
    ring.play(1);
    feed(&mut backlog, &mut ring).unwrap();
    assert_eq!(ring.play(1), frames(2, 1), "frame 1 was the oldest waiting");
    play(&mut backlog, &mut ring, &frames(10, 9)).unwrap();
    assert_eq!(ring.queued(), 1, "what waited went first");
    assert_eq!(
        backlog.frames(),
        3,
        "a block larger than the bound keeps its last three"
    );
    assert_eq!(ring.play(1), frames(3, 1));
    feed(&mut backlog, &mut ring).unwrap();
    assert_eq!(ring.play(1), frames(16, 1));
}

#[test]
fn what_waits_is_offered_before_the_bound_lets_any_go() {
    let (mut backlog, mut ring) = (backlog(FRAME, 2), Ring::of(4));
    play(&mut backlog, &mut ring, &frames(0, 6)).unwrap();
    assert_eq!(backlog.frames(), 2, "the bound full");
    assert_eq!(ring.play(4), frames(0, 4));
    play(&mut backlog, &mut ring, &frames(6, 2)).unwrap();
    assert_eq!(
        ring.play(4),
        frames(4, 4),
        "none let go while the ring had room"
    );
}

#[test]
fn a_ring_that_filled_is_offered_no_more() {
    let (mut backlog, mut ring) = (backlog(FRAME, 10), Ring::of(2));
    let mut offers = 0;
    backlog
        .play(&frames(0, 4), |bytes| {
            offers += 1;
            ring.append(bytes)
        })
        .unwrap();
    assert_eq!(offers, 1);
    assert_eq!(backlog.frames(), 2);
}

#[test]
fn a_bound_with_no_memory_for_it_is_refused() {
    assert!(Backlog::new(usize::MAX, 2).is_err());
}

#[test]
fn a_partial_frame_is_never_sent() {
    let (mut backlog, mut ring) = (backlog(FRAME, 10), Ring::of(10));
    let mut block = frames(0, 2);
    block.push(9);
    play(&mut backlog, &mut ring, &block).unwrap();
    assert_eq!(ring.held, frames(0, 2));
    assert_eq!(backlog.frames(), 0);
}

#[test]
fn a_refused_ring_drops_what_waits() {
    let (mut backlog, mut ring) = (backlog(FRAME, 10), Ring::of(1));
    play(&mut backlog, &mut ring, &frames(0, 3)).unwrap();
    ring.refuse = true;
    assert_eq!(feed(&mut backlog, &mut ring), Err(()));
    ring.refuse = false;
    assert_eq!(
        ring.queued() + backlog.frames(),
        1,
        "only the ring's own frame"
    );
}

#[test]
fn a_ring_refusing_the_first_offer_keeps_nothing() {
    let (mut backlog, mut ring) = (backlog(FRAME, 10), Ring::of(4));
    ring.refuse = true;
    assert_eq!(play(&mut backlog, &mut ring, &frames(0, 3)), Err(()));
    assert_eq!(backlog.frames(), 0);
}

#[test]
fn forgetting_lets_what_waits_go() {
    let (mut backlog, mut ring) = (backlog(FRAME, 10), Ring::of(1));
    play(&mut backlog, &mut ring, &frames(0, 4)).unwrap();
    assert_eq!(backlog.frames(), 3);
    backlog.forget();
    assert_eq!(backlog.frames(), 0);
    ring.play(1);
    feed(&mut backlog, &mut ring).unwrap();
    assert_eq!(ring.queued(), 0);
}

#[test]
fn a_mono_frame_is_two_bytes() {
    let (mut backlog, mut ring) = (backlog(2, 2), Ring::framed(2, 0));
    play(&mut backlog, &mut ring, &[1, 1, 2, 2, 3, 3, 4]).unwrap();
    assert_eq!(backlog.frames(), 2, "the newest two whole frames");
    ring.room = 2;
    feed(&mut backlog, &mut ring).unwrap();
    assert_eq!(ring.held, [2, 2, 3, 3]);
}
