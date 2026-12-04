//! Building that is refused past a bound rather than grown without one, and
//! refused rather than aborted where memory runs out: how every stage of a
//! lowering builds what an untrusted module asks it to.

use alloc::vec::Vec;

use crate::Fault;

/// `item` pushed onto `list`, which may grow to `bound` items.
pub fn push<T>(list: &mut Vec<T>, item: T, bound: usize) -> Result<(), Fault> {
    if list.len() >= bound {
        return Err(Fault::Budget);
    }
    list.try_reserve(1).map_err(|_| Fault::OutOfMemory)?;
    list.push(item);
    Ok(())
}

/// `len` copies of `value`.
pub fn filled<T: Clone>(len: usize, value: T) -> Result<Vec<T>, Fault> {
    let mut list = Vec::new();
    list.try_reserve_exact(len)
        .map_err(|_| Fault::OutOfMemory)?;
    list.resize(len, value);
    Ok(list)
}

/// The index the next item of `list` takes.
pub fn next_index<T>(list: &[T]) -> Result<u32, Fault> {
    u32::try_from(list.len()).map_err(|_| Fault::Budget)
}
