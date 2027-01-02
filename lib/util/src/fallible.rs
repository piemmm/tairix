//! Fallible allocation for buffers whose size comes from the data.
//!
//! Userland's heap answers exhaustion with a null pointer, which `alloc`
//! turns into `handle_alloc_error` — a process abort. A buffer sized by
//! image geometry or by a decoded payload is close to a megabyte at desktop
//! scale, so it is what a machine short of memory actually refuses, and a
//! program that has to degrade through that state cannot reach it through an
//! infallible growth. These reserve first and report the refusal, so it
//! reaches the caller that already publishes one.
//!
//! Two growth policies, because the buffers have two lifetimes: a one-shot
//! buffer reserves exactly what it needs, and a scratch that is grown across
//! uses reserves amortised so repeated growth is not quadratic.

use alloc::boxed::Box;
use alloc::collections::TryReserveError;
use alloc::string::String;
use alloc::vec::Vec;
use core::alloc::Layout;
use core::fmt;

use tairix_abi::Errno;

/// `count` copies of `value`, or `None` when the allocator refuses room for
/// them.
pub fn filled<T: Clone>(count: usize, value: T) -> Option<Vec<T>> {
    let mut buffer = Vec::new();
    buffer.try_reserve_exact(count).ok()?;
    buffer.resize(count, value);
    Some(buffer)
}

/// A type all-zero bytes are a value of, which a zeroed allocation may
/// therefore be read as without being written.
///
/// # Safety
///
/// All-zero bytes are a value of the type.
pub unsafe trait Zeroable: Copy {}

macro_rules! zeroable {
    ($($integer:ty),*) => {
        $(
            // SAFETY: nought is a value of every integer.
            unsafe impl Zeroable for $integer {}
        )*
    };
}

zeroable!(u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize);

/// `count` zeros, or `None` when the allocator refuses room for them.
///
/// Asked of the allocator as zeroed memory, so one handing out pages still as
/// the kernel mapped them writes none of them: a large buffer its writer goes
/// on to fill only in part costs the pages written, not its length.
#[must_use]
pub fn zeroed<T: Zeroable>(count: usize) -> Option<Vec<T>> {
    const { assert!(size_of::<T>() > 0, "a type with bytes to be zero") };
    if count == 0 {
        return Some(Vec::new());
    }
    let layout = Layout::array::<T>(count).ok()?;
    // SAFETY: `layout` is not zero-sized: neither `count` nor the type's size
    // is nought.
    let block = unsafe { alloc::alloc::alloc_zeroed(layout) }.cast::<T>();
    if block.is_null() {
        return None;
    }
    // SAFETY: the global allocator gave `block` for `layout`, `count` values
    // of `T` at its alignment, the allocation a boxed slice of `count` of them
    // holds and frees with; it zeroed all of them, and all-zero is a value of
    // every `Zeroable` type.
    let values = unsafe { Box::from_raw(core::ptr::slice_from_raw_parts_mut(block, count)) };
    Some(values.into_vec())
}

/// `N` copies of `value` in a boxed array, or `None` when the allocator
/// refuses room for them. Built on the heap, never staged on the stack, so a
/// sector-sized buffer costs a caller on a small kernel stack nothing.
pub fn boxed_array<T: Clone, const N: usize>(value: T) -> Option<Box<[T; N]>> {
    filled(N, value)?.into_boxed_slice().try_into().ok()
}

/// The first `count` of `items`, or `None` when the allocator refuses room
/// for them.
///
/// The take is what keeps the reservation exact: an iterator yielding more
/// than it claimed would otherwise grow the buffer past what was reserved.
pub fn collected<T>(count: usize, items: impl Iterator<Item = T>) -> Option<Vec<T>> {
    let mut buffer = Vec::new();
    buffer.try_reserve_exact(count).ok()?;
    buffer.extend(items.take(count));
    Some(buffer)
}

/// One page of a record list: at most `max_records` of `records` from index
/// `offset`, each through `encode`, end to end in a buffer of exactly their
/// length.
///
/// The one definition of record paging, so no list's pages can diverge in how
/// an out-of-range offset behaves: one past the last record, or one too large
/// for this target's `usize`, gives the empty page every paged list ends
/// with. `records` is walked twice, to size the page and to fill it.
///
/// # Errors
///
/// [`Errno::OutOfMemory`] when the page cannot be held.
pub fn record_page<I, const N: usize>(
    records: I,
    offset: u64,
    max_records: usize,
    encode: impl Fn(I::Item) -> [u8; N],
) -> Result<Vec<u8>, Errno>
where
    I: IntoIterator,
    I::IntoIter: Clone,
{
    let page = records
        .into_iter()
        .skip(usize::try_from(offset).unwrap_or(usize::MAX))
        .take(max_records);
    let bytes = page
        .clone()
        .count()
        .checked_mul(N)
        .ok_or(Errno::OutOfMemory)?;
    let mut out = Vec::new();
    out.try_reserve_exact(bytes)
        .map_err(|_| Errno::OutOfMemory)?;
    for record in page {
        out.extend_from_slice(&encode(record));
    }
    Ok(out)
}

/// A copy of `items`, or `None` when the allocator refuses room for it.
#[must_use]
pub fn copied<T: Copy>(items: &[T]) -> Option<Vec<T>> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(items.len()).ok()?;
    copy.extend_from_slice(items);
    Some(copy)
}

/// Lengthen a reused `scratch` to `count` copies, padding with `value`,
/// reporting whether it now holds them. A scratch already that long keeps
/// its capacity.
#[must_use]
pub fn grow_to<T: Clone>(scratch: &mut Vec<T>, count: usize, value: T) -> bool {
    let Some(extra) = count.checked_sub(scratch.len()) else {
        return true;
    };
    if scratch.try_reserve(extra).is_err() {
        return false;
    }
    scratch.resize(count, value);
    true
}

/// Make a reused `scratch` exactly `count` copies of `value`, reporting whether it
/// now is: empty where the allocator refused room for them. It keeps the memory it
/// holds.
#[must_use]
pub fn refill<T: Clone>(scratch: &mut Vec<T>, count: usize, value: T) -> bool {
    scratch.clear();
    grow_to(scratch, count, value)
}

/// Read a whole snapshot through `read` into `buffer`, answering its length:
/// for a source that copies all of it or none and does not say how much it
/// needs, such as the hardware tree. An empty `buffer` starts at `initial`
/// bytes, and each [`Errno::BufferTooSmall`] doubles it, so a snapshot of any
/// size is read rather than refused.
///
/// # Errors
///
/// Any other refusal `read` answers, [`Errno::OutOfMemory`] when the buffer
/// cannot grow, or [`Errno::OutOfRange`] when doubling it would overflow.
pub fn read_snapshot(
    buffer: &mut Vec<u8>,
    initial: usize,
    mut read: impl FnMut(&mut [u8]) -> Result<usize, Errno>,
) -> Result<usize, Errno> {
    if buffer.is_empty() && !grow_to(buffer, initial.max(1), 0) {
        return Err(Errno::OutOfMemory);
    }
    loop {
        match read(buffer.as_mut_slice()) {
            Err(Errno::BufferTooSmall) => {
                let doubled = buffer.len().checked_mul(2).ok_or(Errno::OutOfRange)?;
                if !grow_to(buffer, doubled, 0) {
                    return Err(Errno::OutOfMemory);
                }
            }
            answered => return answered,
        }
    }
}

/// `parts` joined end to end in a string of exactly their length, or `None`
/// when the allocator refuses it.
#[must_use]
pub fn concatenated(parts: &[&str]) -> Option<String> {
    let len = parts
        .iter()
        .try_fold(0usize, |len, part| len.checked_add(part.len()))?;
    let mut joined = String::new();
    joined.try_reserve_exact(len).ok()?;
    for part in parts {
        joined.push_str(part);
    }
    Some(joined)
}

/// `parts` joined end to end in a buffer of exactly their length, or `None`
/// when the allocator refuses it.
#[must_use]
pub fn joined<T: Copy>(parts: &[&[T]]) -> Option<Vec<T>> {
    let len = parts
        .iter()
        .try_fold(0usize, |len, part| len.checked_add(part.len()))?;
    let mut whole = Vec::new();
    whole.try_reserve_exact(len).ok()?;
    for part in parts {
        whole.extend_from_slice(part);
    }
    Some(whole)
}

/// What `write` writes, in a string reserved once to its exact length, or
/// `None` when the allocator refuses it or `write` fails: `write` runs
/// twice, measuring and then filling, and a fill writing past what was
/// measured fails rather than growing the string.
#[must_use]
pub fn written(write: impl Fn(&mut dyn fmt::Write) -> fmt::Result) -> Option<String> {
    struct Measured(usize);
    impl fmt::Write for Measured {
        fn write_str(&mut self, part: &str) -> fmt::Result {
            self.0 = self.0.checked_add(part.len()).ok_or(fmt::Error)?;
            Ok(())
        }
    }
    struct Within<'s>(&'s mut String);
    impl fmt::Write for Within<'_> {
        fn write_str(&mut self, part: &str) -> fmt::Result {
            if self.0.capacity() - self.0.len() < part.len() {
                return Err(fmt::Error);
            }
            self.0.push_str(part);
            Ok(())
        }
    }
    let mut measured = Measured(0);
    write(&mut measured).ok()?;
    let mut out = String::new();
    out.try_reserve_exact(measured.0).ok()?;
    write(&mut Within(&mut out)).ok()?;
    Some(out)
}

/// A string grown only fallibly, for text written a piece at a time whose
/// length is not known until it is written: a piece the heap cannot hold
/// fails the write, as `fmt::Error`, and leaves what was written before it.
/// Its room doubles as it fills, as a [`push`]ed vector's does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Text(String);

impl Text {
    /// No text, holding no allocation.
    #[must_use]
    pub const fn new() -> Self {
        Self(String::new())
    }

    /// Room for `count` more bytes.
    ///
    /// # Errors
    ///
    /// `fmt::Error` when the heap refuses it.
    pub fn reserve(&mut self, count: usize) -> fmt::Result {
        self.0.try_reserve(count).map_err(|_| fmt::Error)
    }

    /// What was written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Its length in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether nothing was written.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The written text, as a string.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Write for Text {
    fn write_str(&mut self, piece: &str) -> fmt::Result {
        self.reserve(piece.len())?;
        self.0.push_str(piece);
        Ok(())
    }
}

/// Room in `buffer` for `count` more items, reporting whether the allocator
/// granted it — for a buffer filled by pushing rather than by resizing.
#[must_use]
pub fn reserve<T>(buffer: &mut Vec<T>, count: usize) -> bool {
    buffer.try_reserve_exact(count).is_ok()
}

/// Append `item` to `buffer`, reporting whether the allocator granted the
/// room: a full buffer's room doubles, so a list pushed an item at a time
/// costs amortised constant time where reserving each item exactly would
/// copy the whole list on every push.
#[must_use]
pub fn push<T>(buffer: &mut Vec<T>, item: T) -> bool {
    try_push(buffer, item).is_ok()
}

/// Append `item` to `buffer` as [`push`] does, answering the allocator's
/// refusal as an error a caller's `?` converts into its own.
///
/// # Errors
///
/// The allocator's refusal of the room, `buffer` left as it was.
pub fn try_push<T>(buffer: &mut Vec<T>, item: T) -> Result<(), TryReserveError> {
    buffer.try_reserve(1)?;
    buffer.push(item);
    Ok(())
}

/// Move `buffer` into an allocation of exactly its length where the allocator
/// grants one, and leave it as it is where none is: a refusal never aborts, as
/// `Vec::shrink_to_fit`'s does.
pub fn trim<T>(buffer: &mut Vec<T>) {
    if buffer.capacity() == buffer.len() {
        return;
    }
    let mut exact = Vec::new();
    if exact.try_reserve_exact(buffer.len()).is_ok() {
        exact.append(buffer);
        *buffer = exact;
    }
}

/// The bytes `buffer`'s allocation holds: its capacity's worth, not its
/// length's, as that is what the allocator gave it.
#[must_use]
pub fn held<T>(buffer: &Vec<T>) -> u64 {
    (buffer.capacity() as u64).saturating_mul(core::mem::size_of::<T>() as u64)
}

#[cfg(test)]
#[path = "fallible_tests.rs"]
mod tests;
