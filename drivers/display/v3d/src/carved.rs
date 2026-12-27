//! A carve's bytes as this process reaches them: whichever of a client's calls
//! copy them at once, each piece is copied alone, and each caller has its turn
//! between another's pieces, so the engine never waits for a client's whole copy.

use core::ops::Range;

use tairix_abi::DriverError;
use tairix_gpu::Fair;

/// The most read in a turn, and the most written, which take a Pi 4 about as
/// long, a tenth of a millisecond: it reads memory the GPU shares at some tens of
/// megabytes a second, and writes it at a gigabyte or two.
const READ_BYTES: usize = 4 << 10;
const WRITTEN_BYTES: usize = 64 << 10;

/// The bytes `held` maps.
pub struct Carved<T> {
    held: Fair<T>,
    len: usize,
}

impl<T: AsMut<[u8]>> Carved<T> {
    /// The bytes `held` maps.
    pub fn new(mut held: T) -> Self {
        let len = held.as_mut().len();
        Self {
            held: Fair::new(held),
            len,
        }
    }

    /// How many there are.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether there are none.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Have `copy` each piece of `of` bytes of the `len` from `offset`, in turn.
    fn each(
        &self,
        (offset, len): (usize, usize),
        of: usize,
        mut copy: impl FnMut(&mut [u8]),
    ) -> Result<(), DriverError> {
        let Range { start, end } = self.range(offset, len)?;
        for at in (start..end).step_by(of) {
            let mut held = self.held.lock();
            let piece = held.as_mut().get_mut(at..end.min(at + of));
            copy(piece.ok_or(DriverError::OutOfRange)?);
        }
        Ok(())
    }

    /// Where the `len` bytes from `offset` lie, all of them held.
    fn range(&self, offset: usize, len: usize) -> Result<Range<usize>, DriverError> {
        let end = offset.checked_add(len).filter(|&end| end <= self.len);
        Ok(offset..end.ok_or(DriverError::OutOfRange)?)
    }

    /// Write `bytes` at `offset`.
    ///
    /// # Errors
    ///
    /// [`DriverError::OutOfRange`] past the end, nothing written.
    pub fn write(&self, offset: usize, bytes: &[u8]) -> Result<(), DriverError> {
        let mut from = bytes.chunks(WRITTEN_BYTES);
        self.each((offset, bytes.len()), WRITTEN_BYTES, |to| {
            if let Some(from) = from.next() {
                to.copy_from_slice(from);
            }
        })
    }

    /// Zero `len` bytes at `offset`.
    ///
    /// # Errors
    ///
    /// [`DriverError::OutOfRange`] past the end, nothing zeroed.
    pub fn zero(&self, offset: usize, len: usize) -> Result<(), DriverError> {
        self.each((offset, len), WRITTEN_BYTES, |to| to.fill(0))
    }

    /// Read `out.len()` bytes at `offset`.
    ///
    /// # Errors
    ///
    /// [`DriverError::OutOfRange`] past the end, nothing read.
    pub fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), DriverError> {
        let bytes = (offset, out.len());
        let mut to = out.chunks_mut(READ_BYTES);
        self.each(bytes, READ_BYTES, |from| {
            if let Some(to) = to.next() {
                to.copy_from_slice(from);
            }
        })
    }

    /// Write each of `words`, a little-endian word at its offset, in one turn.
    ///
    /// # Errors
    ///
    /// [`DriverError::OutOfRange`] for one past the end, those before it written.
    pub fn write_words(
        &self,
        words: impl IntoIterator<Item = (usize, u32)>,
    ) -> Result<(), DriverError> {
        let mut held = self.held.lock();
        let bytes = held.as_mut();
        for (offset, word) in words {
            let at = self.range(offset, size_of::<u32>())?;
            let to = bytes.get_mut(at).ok_or(DriverError::OutOfRange)?;
            to.copy_from_slice(&word.to_le_bytes());
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "carved_tests.rs"]
mod tests;
