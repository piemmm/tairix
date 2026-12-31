//! RAM proven before any of it is handed out.
//!
//! The pool is built over RAM nobody has looked at yet, and gives away no frame of
//! a section until [`crate::ramtest`] has proven the section: a draw proves those it
//! takes from, and a CPU with nothing to run asks for the next
//! ([`FrameAllocator::prove_next`]). So no boot waits for all of a machine's memory
//! to be read, and nothing is ever kept in memory that was not.
//!
//! A section owed its proof has never had a frame handed out, so every usable frame
//! of it is free and the test may write there.

use core::sync::atomic::Ordering;

use crate::ramtest::{self, RamFault};

use super::{
    first_slot, zone_of, AllocError, Frame, FrameAllocator, FrameAllocatorState, Meta, PhysMap,
    ALL_FREE, ALL_USED, PAGE_SIZE,
};

/// The order of a section: 2 MiB, a tenth of a millisecond's work on a small machine,
/// which is as long as the draw that proves one holds the pool's lock.
const SECTION_ORDER: u32 = 9;

/// Frames in a section.
const SECTION_FRAMES: usize = 1 << SECTION_ORDER;

/// What ends the machine over RAM that does not hold what it is given.
pub trait FaultyRam: Sync {
    /// Report `fault` and stop the machine.
    fn found(&self, fault: RamFault) -> !;
}

/// What proving the pool's RAM came to, in bytes.
///
/// A short `proven` has two very different causes and only one is a defect: RAM the
/// direct map does not reach is a kernel that cannot address its own memory.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RamProof {
    /// Bytes of which every page held what it was given.
    pub proven: u64,
    /// Bytes of usable RAM the direct map does not cover, so left untested rather
    /// than trusted.
    pub unreachable: u64,
}

/// What asking for the next section to be proven came to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Proving {
    /// One was.
    Proved,
    /// All of the pool's RAM has been, which is said once.
    Done(RamProof),
    /// There was none to take up.
    Nothing,
}

/// The RAM of a pool that is still to be proven.
pub(super) struct Unproven {
    phys: &'static (dyn PhysMap + Sync),
    faulty: &'static dyn FaultyRam,
    /// A bit per section from `first` on, set until somebody takes the section up.
    owed: Meta<u64>,
    /// The section the pool's lowest frame lies in.
    first: usize,
    /// No section of a bit from here on is owed.
    top: usize,
    /// Sections owed or out.
    left: usize,
    /// Sections out of the free lists to be proven. Their frames still count as free,
    /// which they are but for that moment.
    out: usize,
    /// Draws waiting for those that are out, while which none goes out.
    waiting: usize,
    proof: RamProof,
    told: bool,
}

impl Unproven {
    /// Bits an owed-section bitmap takes for `span` frames from `base`.
    pub(super) const fn sections(base: usize, span: usize) -> usize {
        ((base + span - 1) >> SECTION_ORDER) - (base >> SECTION_ORDER) + 1
    }

    /// Every section `runs` of frames lie in, owed its proof, `owed` holding a clear
    /// bit for each of the pool's from the one `base` lies in.
    pub(super) fn all_of(
        runs: &[(usize, usize)],
        base: usize,
        mut owed: Meta<u64>,
        phys: &'static (dyn PhysMap + Sync),
        faulty: &'static dyn FaultyRam,
        proof: RamProof,
    ) -> Self {
        let first = base >> SECTION_ORDER;
        for &(start, end) in runs {
            for bit in (start >> SECTION_ORDER) - first..=((end - 1) >> SECTION_ORDER) - first {
                owed[bit / 64] |= 1 << (bit % 64);
            }
        }
        let left = owed.iter().map(|word| word.count_ones() as usize).sum();
        Self {
            phys,
            faulty,
            top: owed.len() * 64,
            owed,
            first,
            left,
            out: 0,
            waiting: 0,
            proof,
            told: false,
        }
    }

    /// Take up `section`, where it is owed its proof.
    fn take(&mut self, section: usize) -> bool {
        let bit = section - self.first;
        let owed = self.owed[bit / 64] & (1 << (bit % 64)) != 0;
        self.owed[bit / 64] &= !(1 << (bit % 64));
        owed
    }

    /// Take up the highest section owed: draws take the highest memory first, so it is
    /// what they would soonest have to prove.
    fn take_highest(&mut self) -> Option<usize> {
        while self.top > 0 {
            let word = (self.top - 1) / 64;
            let Some(bit) = self.owed[word].checked_ilog2() else {
                self.top = word * 64;
                continue;
            };
            self.top = word * 64 + bit as usize;
            self.owed[word] &= !(1 << bit);
            return Some(self.first + self.top);
        }
        None
    }

    /// Prove `frames` free frames from `start`, ending the machine where they fail.
    fn prove(&mut self, start: usize, frames: usize) {
        let reached = prove_run(self.phys, self.faulty, start, frames);
        self.note(frames, reached);
    }

    /// Count `frames` frames looked at, or that the direct map does not reach.
    fn note(&mut self, frames: usize, reached: bool) {
        let bytes = (frames * PAGE_SIZE) as u64;
        if reached {
            self.proof.proven += bytes;
        } else {
            self.proof.unreachable += bytes;
        }
    }
}

/// Prove `frames` frames from `start` that nothing else uses, answering whether the
/// direct map reaches them and ending the machine where they fail.
pub(super) fn prove_run(
    phys: &dyn PhysMap,
    faulty: &dyn FaultyRam,
    start: usize,
    frames: usize,
) -> bool {
    match ramtest::prove(phys, Frame(start).start(), frames * PAGE_SIZE) {
        Ok(reached) => reached,
        Err(fault) => faulty.found(fault),
    }
}

/// What an idle CPU is given to prove.
enum Next {
    /// The section at this frame, out of the free lists, with what to prove it by.
    Out(usize, &'static (dyn PhysMap + Sync), &'static dyn FaultyRam),
    /// Nothing more than has just been done.
    Answered(Proving),
}

impl FrameAllocatorState {
    /// Prove each section that frames `[start, start + frames)`, about to be handed
    /// out, lie in and that is owed it.
    pub(super) fn prove_drawn(&mut self, start: usize, frames: usize) {
        let sections = start >> SECTION_ORDER..=(start + frames - 1) >> SECTION_ORDER;
        let Some(mut unproven) = self.unproven.take_if(|unproven| unproven.left > 0) else {
            return;
        };
        for section in sections {
            if unproven.take(section) {
                self.prove_in_place(&mut unproven, section);
            }
        }
        self.unproven = Some(unproven);
    }

    /// Prove `section`, just taken up, where it lies: every usable frame of it is free.
    fn prove_in_place(&self, unproven: &mut Unproven, section: usize) {
        let first = (section << SECTION_ORDER).max(self.base_frame) - self.base_frame;
        let end = (((section + 1) << SECTION_ORDER) - self.base_frame).min(self.span);
        let mut from = first;
        while let Some(free) = first_slot(&self.bitmap, from..end, |word| !word) {
            let past = first_slot(&self.bitmap, free..end, |word| word).unwrap_or(end);
            unproven.prove(self.base_frame + free, past - free);
            from = past;
        }
        unproven.left -= 1;
    }

    /// Whether a section is out to be proven.
    fn any_out(&self) -> bool {
        self.unproven
            .as_ref()
            .is_some_and(|unproven| unproven.out > 0)
    }

    /// Count a draw that waits for the sections that are out, or one that no longer
    /// does.
    fn note_waiting(&mut self, waits: bool) {
        if let Some(unproven) = &mut self.unproven {
            if waits {
                unproven.waiting += 1;
            } else {
                unproven.waiting -= 1;
            }
        }
    }

    /// The next section for an idle CPU to prove: one free whole goes out of the lists
    /// for it, so the pool serves others meanwhile, and a part of one is proven here.
    fn next_to_prove(&mut self) -> Next {
        let Some(mut unproven) = self.unproven.take() else {
            return Next::Answered(Proving::Nothing);
        };
        let next = self.next_of(&mut unproven);
        self.unproven = Some(unproven);
        next
    }

    fn next_of(&mut self, unproven: &mut Unproven) -> Next {
        if unproven.left == 0 {
            let told = core::mem::replace(&mut unproven.told, true);
            return Next::Answered(if told {
                Proving::Nothing
            } else {
                Proving::Done(unproven.proof)
            });
        }
        let section = (unproven.waiting == 0).then(|| unproven.take_highest());
        let Some(section) = section.flatten() else {
            return Next::Answered(Proving::Nothing);
        };
        let start = section << SECTION_ORDER;
        let whole = start >= self.base_frame && self.run_reads(start, SECTION_FRAMES, ALL_FREE);
        if !whole || self.claim_free_run(start, SECTION_ORDER).is_err() {
            self.prove_in_place(unproven, section);
            return Next::Answered(Proving::Proved);
        }
        self.mark_run(start, SECTION_FRAMES, ALL_USED);
        self.count_free(start, SECTION_FRAMES, true);
        unproven.out += 1;
        Next::Out(start, unproven.phys, unproven.faulty)
    }

    /// Put back the section at `start`, proven where `reached`.
    fn put_back(&mut self, start: usize, reached: bool) -> Result<(), AllocError> {
        if let Some(unproven) = &mut self.unproven {
            unproven.note(SECTION_FRAMES, reached);
            unproven.out -= 1;
            unproven.left -= 1;
        }
        self.count_free(start, SECTION_FRAMES, false);
        self.mark_run(start, SECTION_FRAMES, ALL_FREE);
        self.merge_free(start, SECTION_ORDER)
    }

    /// Count `frames` frames from `start` as free though they are on no list, or no
    /// longer.
    fn count_free(&mut self, start: usize, frames: usize, counted: bool) {
        let z = zone_of(&self.zones, start);
        for free in [&mut self.free_frames, &mut self.zones[z].free_frames] {
            if counted {
                *free += frames;
            } else {
                *free -= frames;
            }
        }
    }
}

impl FrameAllocator {
    /// `draw` from the pool. Where it finds no memory while a section is out to be
    /// proven, those come back first and it is tried again: they were free.
    pub(super) fn draw<T>(
        &self,
        mut draw: impl FnMut(&mut FrameAllocatorState) -> Result<T, AllocError>,
    ) -> Result<T, AllocError> {
        let mut state = self.inner.lock();
        let drawn = draw(&mut state);
        if !matches!(drawn, Err(AllocError::OutOfMemory)) || !state.any_out() {
            return drawn;
        }
        state.note_waiting(true);
        while state.any_out() {
            drop(state);
            core::hint::spin_loop();
            state = self.inner.lock();
        }
        state.note_waiting(false);
        draw(&mut state)
    }

    /// Prove one more section of the pool's RAM, for a CPU with nothing better to do;
    /// it is out of nobody's way, the pool serving others meanwhile.
    pub fn prove_next(&self) -> Proving {
        if self.proven.load(Ordering::Relaxed) {
            return Proving::Nothing;
        }
        let next = self.inner.lock().next_to_prove();
        match next {
            Next::Out(start, phys, faulty) => {
                let reached = prove_run(phys, faulty, start, SECTION_FRAMES);
                // One the lists refuse is bookkeeping gone wrong, and stays out of use.
                let _ = self.inner.lock().put_back(start, reached);
                Proving::Proved
            }
            Next::Answered(proving) => {
                if matches!(proving, Proving::Done(_)) {
                    self.proven.store(true, Ordering::Relaxed);
                }
                proving
            }
        }
    }
}

#[cfg(all(test, not(loom)))]
#[path = "proof_tests.rs"]
mod tests;
