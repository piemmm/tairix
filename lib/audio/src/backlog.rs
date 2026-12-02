//! What a client's stream had no room for: kept, oldest first, and played
//! ahead of whatever follows, so a block's last frames are never dropped.
//!
//! A program that makes its sound as it goes — an emulator, a synthesiser —
//! appends each block at the stream's producer position, and the ring may take
//! less than the whole. The rest waits here and is offered again before the
//! next block. Past its bound the oldest waiting frames are let go: a client
//! that far ahead of its stream is one its pacing must steer back, and holding
//! more would only lengthen its latency.

use alloc::collections::VecDeque;

/// Sound waiting for room in a stream's ring.
#[derive(Debug)]
pub struct Backlog {
    waiting: VecDeque<u8>,
    frame: usize,
    most: usize,
}

impl Backlog {
    /// A backlog of frames of `frame_bytes` bytes, at most `most_frames` of
    /// them waiting.
    #[must_use]
    pub fn new(frame_bytes: usize, most_frames: u32) -> Self {
        let frame = frame_bytes.max(1);
        let most = usize::try_from(most_frames)
            .unwrap_or(usize::MAX)
            .saturating_mul(frame);
        Self {
            waiting: VecDeque::new(),
            frame,
            most,
        }
    }

    /// The frames waiting: queued, as far as a client's pacing is concerned.
    #[must_use]
    pub fn frames(&self) -> u32 {
        u32::try_from(self.waiting.len() / self.frame).unwrap_or(u32::MAX)
    }

    /// What waits let go: the sound it belongs to has stopped.
    pub fn forget(&mut self) {
        self.waiting.clear();
    }

    /// The whole frames of `samples` played after what waits: offered
    /// straight to `append` where nothing waits, and what it does not take
    /// kept. `append` answers the bytes the ring took.
    ///
    /// # Errors
    ///
    /// What `append` refuses, as [`Self::feed`].
    pub fn play<E>(
        &mut self,
        samples: &[u8],
        mut append: impl FnMut(&[u8]) -> Result<usize, E>,
    ) -> Result<(), E> {
        let whole = samples.len() - samples.len() % self.frame;
        let mut rest = &samples[..whole];
        if self.waiting.is_empty() {
            let taken = self.whole(append(rest)?).min(rest.len());
            rest = &rest[taken..];
        }
        self.keep(rest);
        self.feed(append)
    }

    /// `rest` kept, the oldest let go past the bound; where there is no room
    /// for it at all it is let go too, as a ring that far behind would be.
    fn keep(&mut self, mut rest: &[u8]) {
        if rest.len() >= self.most {
            self.waiting.clear();
            rest = &rest[rest.len() - self.most..];
        } else {
            let over = (self.waiting.len() + rest.len()).saturating_sub(self.most);
            self.waiting
                .drain(..self.whole_up(over).min(self.waiting.len()));
        }
        if self.waiting.try_reserve(rest.len()).is_ok() {
            self.waiting.extend(rest);
        }
    }

    /// What waits offered to `append`, as much as its ring takes.
    ///
    /// # Errors
    ///
    /// What `append` refuses; what waits is let go with it, as a ring that
    /// refuses takes nothing more.
    pub fn feed<E>(&mut self, mut append: impl FnMut(&[u8]) -> Result<usize, E>) -> Result<(), E> {
        if self.waiting.is_empty() {
            return Ok(());
        }
        // Whole, so no frame is split across the two halves of the queue.
        let waiting = self.waiting.make_contiguous();
        match append(waiting) {
            Ok(taken) => {
                let taken = (taken - taken % self.frame).min(waiting.len());
                self.waiting.drain(..taken);
                Ok(())
            }
            Err(error) => {
                self.waiting.clear();
                Err(error)
            }
        }
    }

    /// `bytes` rounded down to whole frames.
    const fn whole(&self, bytes: usize) -> usize {
        bytes - bytes % self.frame
    }

    /// `bytes` rounded up to whole frames.
    const fn whole_up(&self, bytes: usize) -> usize {
        bytes.div_ceil(self.frame) * self.frame
    }
}

#[cfg(test)]
#[path = "backlog_tests.rs"]
mod tests;
