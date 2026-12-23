//! A ring side's handle on the bytes it shares with its peer.

use core::fmt;
use core::marker::PhantomData;
use core::ptr::NonNull;

use crate::Errno;

/// One side's handle on a region its peer reads and writes concurrently,
/// through the protocol of a ring bound over it.
///
/// Every access goes through a raw pointer, so a handle asserts no exclusive
/// access to the bytes: the peer's own view — another process's mapping of the
/// region, or another thread's handle on it — leaves this one valid. Which side
/// touches which bytes when is the ring protocol's business, and every access
/// is bounds-checked.
pub struct SharedBytes<'a> {
    base: NonNull<u8>,
    len: usize,
    region: PhantomData<&'a mut [u8]>,
}

// SAFETY: a handle is neither `Copy` nor `Clone` and writes take `&mut self`,
// so one moved to another thread, or read through a shared reference there,
// cannot race with itself; every other view of the bytes came from
// `from_raw`, whose caller answers for keeping the two apart.
unsafe impl Send for SharedBytes<'_> {}
// SAFETY: as for `Send`: a shared handle only reads.
unsafe impl Sync for SharedBytes<'_> {}

impl<'a> From<&'a mut [u8]> for SharedBytes<'a> {
    fn from(bytes: &'a mut [u8]) -> Self {
        let len = bytes.len();
        Self {
            base: NonNull::from(bytes).cast(),
            len,
            region: PhantomData,
        }
    }
}

impl fmt::Debug for SharedBytes<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedBytes")
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

impl<'a> SharedBytes<'a> {
    /// A handle on the `len` bytes at `base`.
    ///
    /// # Safety
    ///
    /// The bytes are initialised and stay allocated for `'a`, and while the
    /// handle lives every other access to them is made through another handle,
    /// or a cell carved from one, under a protocol that keeps it from racing
    /// with this handle's: no two accesses touch one byte at once unless both
    /// read or both are atomic.
    #[must_use]
    pub const unsafe fn from_raw(base: NonNull<u8>, len: usize) -> Self {
        Self {
            base,
            len,
            region: PhantomData,
        }
    }

    /// Bytes the handle covers.
    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    /// The bytes before `mid` and the bytes from it.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] when `mid` lies past the end.
    #[cfg(not(loom))]
    pub(crate) fn split_at(self, mid: usize) -> Result<(Self, Self), Errno> {
        let rest = self.len.checked_sub(mid).ok_or(Errno::BufferTooSmall)?;
        // SAFETY: `mid <= len`, so the halves are disjoint parts of the bytes
        // this handle covered, under the contract that made it; consuming it
        // leaves no third handle on them.
        Ok(unsafe {
            (
                Self::from_raw(self.base, mid),
                Self::from_raw(self.base.add(mid), rest),
            )
        })
    }

    /// The first of the `len` bytes at `offset`, when all of them lie within
    /// the handle.
    fn span(&self, offset: usize, len: usize) -> Result<NonNull<u8>, Errno> {
        match offset.checked_add(len) {
            // SAFETY: `offset <= end <= self.len`, so the result stays within
            // the bytes the handle covers.
            Some(end) if end <= self.len => Ok(unsafe { self.base.add(offset) }),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// Copy the bytes at `offset` into `out`.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] when they run past the end.
    pub(crate) fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), Errno> {
        let from = self.span(offset, out.len())?;
        // SAFETY: `span` keeps the source within the handle's initialised
        // bytes, and `out` cannot overlap them: no reference into them exists
        // while a handle does.
        unsafe { core::ptr::copy_nonoverlapping(from.as_ptr(), out.as_mut_ptr(), out.len()) };
        Ok(())
    }

    /// Copy `bytes` in at `offset`.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] when they would run past the end.
    pub(crate) fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<(), Errno> {
        let to = self.span(offset, bytes.len())?;
        // SAFETY: as for `read`, the other way round.
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), to.as_ptr(), bytes.len()) };
        Ok(())
    }

    /// Set the `len` bytes at `offset` to `value`.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] when they would run past the end.
    pub(crate) fn fill(&mut self, offset: usize, len: usize, value: u8) -> Result<(), Errno> {
        let to = self.span(offset, len)?;
        // SAFETY: `span` keeps the destination within the handle's bytes.
        unsafe { core::ptr::write_bytes(to.as_ptr(), value, len) };
        Ok(())
    }

    /// The bytes as cells of the atomic `T`: a ring header both sides update
    /// in place.
    ///
    /// # Errors
    ///
    /// [`Errno::BadAlignment`] when the bytes are not aligned for `T` or are
    /// not a whole number of cells.
    #[cfg(not(loom))]
    pub(crate) fn into_cells<T: AtomicCell>(self) -> Result<&'a [T], Errno> {
        let first = self.base.cast::<T>();
        if !first.as_ptr().is_aligned() || !self.len.is_multiple_of(size_of::<T>()) {
            return Err(Errno::BadAlignment);
        }
        // SAFETY: the cells start aligned and end within the handle's
        // initialised bytes, every bit pattern is a valid `T`, and `T`'s
        // interior mutability is what lets the peer update the cells while
        // these shared references live. Consuming the handle leaves no plain
        // access to them on this side.
        Ok(unsafe { core::slice::from_raw_parts(first.as_ptr(), self.len / size_of::<T>()) })
    }
}

/// An atomic whose every bit pattern is a valid value, so a ring header's
/// initialised bytes may be viewed as cells of it.
///
/// # Safety
///
/// The type has the size and alignment of the integer it wraps, accepts every
/// bit pattern, and is accessed only through its interior mutability.
#[cfg(not(loom))]
pub(crate) unsafe trait AtomicCell {}

// SAFETY: `AtomicU32` has `u32`'s layout, and every `u32` is a valid value.
#[cfg(not(loom))]
unsafe impl AtomicCell for core::sync::atomic::AtomicU32 {}

// SAFETY: `AtomicU64` has `u64`'s layout, and every `u64` is a valid value.
#[cfg(not(loom))]
unsafe impl AtomicCell for core::sync::atomic::AtomicU64 {}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

    #[test]
    fn an_access_past_the_end_is_refused_and_one_at_it_is_not() {
        let mut backing = [0u8; 8];
        let mut bytes = SharedBytes::from(&mut backing[..]);
        let mut out = [0u8; 4];
        assert_eq!(bytes.read(5, &mut out), Err(Errno::OutOfRange));
        assert_eq!(bytes.write(5, &[1; 4]), Err(Errno::OutOfRange));
        assert_eq!(bytes.fill(usize::MAX, 2, 0), Err(Errno::OutOfRange));
        assert_eq!(bytes.write(4, &[7; 4]), Ok(()));
        assert_eq!(bytes.read(4, &mut out), Ok(()));
        assert_eq!(out, [7; 4]);
        assert_eq!(bytes.fill(0, 4, 9), Ok(()));
        assert_eq!(backing, [9, 9, 9, 9, 7, 7, 7, 7]);
    }

    #[test]
    fn a_split_hands_out_the_two_halves_and_refuses_a_point_past_the_end() {
        let mut backing = [0u8; 6];
        let (mut head, mut tail) = SharedBytes::from(&mut backing[..])
            .split_at(2)
            .expect("split");
        assert_eq!((head.len(), tail.len()), (2, 4));
        head.write(0, &[1, 2]).expect("head");
        tail.write(0, &[3, 4, 5, 6]).expect("tail");
        assert_eq!(tail.write(1, &[0; 4]), Err(Errno::OutOfRange));
        assert_eq!(backing, [1, 2, 3, 4, 5, 6]);
        let mut short = [0u8; 2];
        assert_eq!(
            SharedBytes::from(&mut short[..]).split_at(3).err(),
            Some(Errno::BufferTooSmall)
        );
    }

    #[test]
    fn two_handles_on_one_region_each_see_what_the_other_wrote() {
        let mut backing = [0u8; 4];
        let base = NonNull::from(&mut backing[..]).cast::<u8>();
        // SAFETY: the backing outlives both handles, which take turns on this
        // one thread.
        let (mut left, right) = unsafe {
            (
                SharedBytes::from_raw(base, 4),
                SharedBytes::from_raw(base, 4),
            )
        };
        left.write(1, &[5, 6]).expect("write");
        let mut out = [0u8; 4];
        right.read(0, &mut out).expect("read");
        assert_eq!(out, [0, 5, 6, 0]);
    }

    #[test]
    fn cells_are_carved_only_from_an_aligned_whole_number_of_them() {
        let mut backing = [0u64; 3];
        let base = NonNull::from(&mut backing[..]).cast::<u8>();
        // SAFETY: each handle covers part of the backing, which outlives it,
        // and only one handle is used at a time.
        let whole = unsafe { SharedBytes::from_raw(base, 16) };
        let cells: &[AtomicU64] = whole.into_cells().expect("cells");
        cells[1].store(0x1122_3344_5566_7788, Ordering::Relaxed);
        // SAFETY: as above; one byte in, so the start is misaligned.
        let skewed = unsafe { SharedBytes::from_raw(base.add(1), 8) };
        assert_eq!(
            skewed.into_cells::<AtomicU32>().err(),
            Some(Errno::BadAlignment)
        );
        // SAFETY: as above; aligned, but not a whole number of cells.
        let ragged = unsafe { SharedBytes::from_raw(base, 6) };
        assert_eq!(
            ragged.into_cells::<AtomicU32>().err(),
            Some(Errno::BadAlignment)
        );
        assert_eq!(backing[1], 0x1122_3344_5566_7788);
    }
}
