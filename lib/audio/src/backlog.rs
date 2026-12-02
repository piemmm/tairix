//! What a client's stream had no room for: kept, oldest first, and played
//! ahead of whatever follows, so a block's last frames are never dropped.
//!
//! A program that makes its sound as it goes — an emulator, a synthesiser —
//! appends each block at the stream's producer position, and the ring may take
//! less than the whole. The rest waits here and is offered again before the
//! next block. Past its bound the oldest waiting frames are let go: a client
//! that far ahead of its stream is one its pacing must steer back, and holding
//! more would only lengthen its latency. Its storage is committed when it is
//! made, so holding sound never allocates.

use tairix_collections::{ByteQueue, TryReserveError};

/// Sound waiting for room in a stream's ring.
#[derive(Debug)]
pub struct Backlog {
    /// Whole frames only, its bound a whole number of them.
    waiting: ByteQueue,
    frame: usize,
}

impl Backlog {
    /// A backlog of frames of `frame_bytes` bytes, at most `most_frames` of
    /// them waiting.
    ///
    /// # Errors
    ///
    /// [`TryReserveError`] where there is no memory for that many.
    pub fn new(frame_bytes: usize, most_frames: u32) -> Result<Self, TryReserveError> {
        let frame = frame_bytes.max(1);
        let most = usize::try_from(most_frames)
            .unwrap_or(usize::MAX)
            .saturating_mul(frame);
        Ok(Self {
            waiting: ByteQueue::committed(most - most % frame)?,
            frame,
        })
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

    /// The whole frames of `samples` played after what waits, which is
    /// offered first: offered straight to `append` where nothing is left
    /// waiting, and what it does not take kept. `append` answers the bytes
    /// the ring took.
    ///
    /// # Errors
    ///
    /// What `append` refuses, as [`Self::feed`].
    pub fn play<E>(
        &mut self,
        samples: &[u8],
        mut append: impl FnMut(&[u8]) -> Result<usize, E>,
    ) -> Result<(), E> {
        let mut rest = &samples[..self.whole(samples.len())];
        self.feed(&mut append)?;
        if self.waiting.is_empty() {
            let taken = self.whole(append(rest)?).min(rest.len());
            rest = &rest[taken..];
        }
        self.keep(rest);
        Ok(())
    }

    /// `rest`, whole frames, kept behind what waits, the oldest let go to
    /// make room; of a block larger than the bound only its last frames.
    fn keep(&mut self, rest: &[u8]) {
        let rest = &rest[rest.len().saturating_sub(self.waiting.bound())..];
        let over = rest.len().saturating_sub(self.waiting.room());
        self.waiting.consume(over);
        // Within the room of committed storage, which a push never grows.
        let _ = self.waiting.push_slice(rest);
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
        match append(self.waiting.pending()) {
            Ok(taken) => {
                self.waiting.consume(self.whole(taken));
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
}

#[cfg(test)]
#[path = "backlog_tests.rs"]
mod tests;
