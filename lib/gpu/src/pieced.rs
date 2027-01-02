//! Bytes several threads copy at once: each piece of a copy is copied alone, and every
//! other copy has its turn between two, so none waits for another's whole.

use core::ops::Range;

use crate::fair::Fair;
use crate::Error;

/// The most bytes read in a turn, and the most written.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Pieces {
    /// Read.
    pub read: usize,
    /// Written.
    pub written: usize,
}

impl Pieces {
    /// Those of ordinary memory: some microseconds of copying each.
    pub const ORDINARY: Self = Self {
        read: 64 << 10,
        written: 64 << 10,
    };
}

/// The bytes `T` holds, as many as it held when it was given.
pub struct Pieced<T> {
    held: Fair<T>,
    len: usize,
    of: Pieces,
}

impl<T: AsMut<[u8]>> Pieced<T> {
    /// The bytes `held` holds, copied in pieces `of` so many.
    pub fn new(mut held: T, of: Pieces) -> Self {
        let len = held.as_mut().len();
        Self {
            held: Fair::new(held),
            len,
            of,
        }
    }

    /// How many there are, told without waiting for a copy.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether there are none.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Have `copy` each piece of at most `of` of the `len` bytes at `at`, in turn, told
    /// where among them it lies.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfRange`] past the end, nothing copied, and `copy`'s.
    fn each(
        &self,
        (at, len): (usize, usize),
        of: usize,
        mut copy: impl FnMut(usize, &mut [u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let Range { start, end } = self.range(at, len)?;
        for at in (start..end).step_by(of.max(1)) {
            let mut held = self.held.lock();
            let piece = held.as_mut().get_mut(at..end.min(at.saturating_add(of)));
            copy(at - start, piece.ok_or(Error::OutOfRange)?)?;
        }
        Ok(())
    }

    /// Where the `len` bytes at `at` lie, all of them held.
    fn range(&self, at: usize, len: usize) -> Result<Range<usize>, Error> {
        let end = at.checked_add(len).filter(|&end| end <= self.len);
        Ok(at..end.ok_or(Error::OutOfRange)?)
    }

    /// Lend the `len` bytes at `at` to `copy`, which reads them a piece at a time, told
    /// where among them each lies.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfRange`] past the end, nothing lent, and `copy`'s.
    pub fn lend(
        &self,
        at: usize,
        len: usize,
        mut copy: impl FnMut(usize, &[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.each((at, len), self.of.read, |at, piece| copy(at, piece))
    }

    /// Lend the `len` bytes at `at` to `copy`, which writes them as [`Self::lend`]'s reads.
    ///
    /// # Errors
    ///
    /// As [`Self::lend`].
    pub fn lend_mut(
        &self,
        at: usize,
        len: usize,
        copy: impl FnMut(usize, &mut [u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.each((at, len), self.of.written, copy)
    }

    /// Write `bytes` at `at`.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfRange`] past the end, nothing written.
    pub fn write(&self, at: usize, bytes: &[u8]) -> Result<(), Error> {
        self.lend_mut(at, bytes.len(), |from, to| {
            if let Some(from) = bytes.get(from..from + to.len()) {
                to.copy_from_slice(from);
            }
            Ok(())
        })
    }

    /// Zero `len` bytes at `at`.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfRange`] past the end, nothing zeroed.
    pub fn zero(&self, at: usize, len: usize) -> Result<(), Error> {
        self.lend_mut(at, len, |_, to| {
            to.fill(0);
            Ok(())
        })
    }

    /// Read `out.len()` bytes at `at`.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfRange`] past the end, nothing read.
    pub fn read(&self, at: usize, out: &mut [u8]) -> Result<(), Error> {
        self.lend(at, out.len(), |to, from| {
            if let Some(to) = out.get_mut(to..to + from.len()) {
                to.copy_from_slice(from);
            }
            Ok(())
        })
    }

    /// Write each of `words`, a little-endian word at its offset, in one turn.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfRange`] for one past the end, those before it written.
    pub fn write_words(&self, words: impl IntoIterator<Item = (usize, u32)>) -> Result<(), Error> {
        let mut held = self.held.lock();
        let bytes = held.as_mut();
        for (at, word) in words {
            let at = self.range(at, size_of::<u32>())?;
            let to = bytes.get_mut(at).ok_or(Error::OutOfRange)?;
            to.copy_from_slice(&word.to_le_bytes());
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "pieced_tests.rs"]
mod tests;
