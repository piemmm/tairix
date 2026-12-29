//! `END=` moves BASIC's stack while loops and routines are on it, and what
//! points into it follows: a local array's variable, the pointer to one that
//! another hides, an element being assigned or returned to, and the place an
//! error handler takes the stack back to. `END=` is refused where something
//! else may point into it.

use alloc::vec::Vec;

use tairix_util::fallible;

use super::functions::Bracketed;
use super::lvalue::Place;
use super::statements::cont;
use super::{Machine, Step, MARGIN};
use crate::messages::Error;
use crate::stack::{block, local, Kind, LONG_HEADER};
use crate::workspace::{self as ws, reg};

/// A local array on the stack.
struct Array {
    from: u32,
    to: u32,
    /// Whether a pointer that follows the stack names it.
    named: bool,
}

/// The one of `arrays`, in the order of their addresses, that holds `at`.
fn holding(arrays: &mut [Array], at: u32) -> Option<&mut Array> {
    let after = arrays.partition_point(|array| array.from <= at);
    let array = arrays.get_mut(after.checked_sub(1)?)?;
    (at < array.to).then_some(array)
}

fn listed<T>(list: &mut Vec<T>, item: T) -> Step {
    if fallible::push(list, item) {
        Ok(())
    } else {
        Err(Error::NoRoom.into())
    }
}

/// Where the `index`th word a record at `at` carries is.
const fn word_at(at: u32, index: u32) -> u32 {
    at + 4 + 4 * index
}

impl Machine<'_, '_> {
    /// The stack moved to start at `himem`, with the words that point into
    /// it.
    pub(super) fn move_stack(&mut self, himem: u32) -> Step {
        let by = himem.wrapping_sub(self.himem);
        let in_use = self.himem - self.sp;
        let sp = himem
            .checked_sub(in_use)
            .filter(|&sp| sp >= self.fsa.saturating_add(MARGIN))
            .ok_or(Error::InsufficientMemory)?;
        for at in self.pointers_into_stack()? {
            let pointer = self.os.as_caller().read_word(at)?;
            self.os
                .as_caller()
                .write_word(at, pointer.wrapping_add(by))?;
        }
        self.os.as_caller().copy_bytes(self.sp, sp, in_use)?;
        self.sp = sp;
        self.himem = himem;
        Ok(self.os.as_caller().write_word(ws::HIMEM.at(), himem)?)
    }

    /// Where each word that points into the stack is. Refused while a block
    /// of bytes is on it, whose address the program keeps where it likes, or
    /// an array something else may point to.
    pub(super) fn pointers_into_stack(&mut self) -> Step<Vec<u32>> {
        let mut arrays: Vec<Array> = Vec::new();
        // The words that hold an address, those that may, and those that
        // hold one of the stack's own places.
        let mut addresses = Vec::new();
        let mut unsure = Vec::new();
        let mut places = Vec::new();
        listed(&mut places, reg::ON_ERROR_SP.at())?;
        let mut at = self.sp;
        while let Some(header) = self.header_at(at)? {
            match (header.kind, header.aux) {
                (Kind::LocalBlock, block::ARRAY) => {
                    let owner = at + LONG_HEADER;
                    let array = Array {
                        from: owner + 4,
                        to: at + header.length,
                        named: false,
                    };
                    listed(&mut arrays, array)?;
                    listed(&mut addresses, self.os.as_caller().read_word(owner)?)?;
                }
                (Kind::LocalBlock | Kind::Guest | Kind::Routine, _) => {
                    return Err(Error::EndInDimLocal.into());
                }
                (Kind::Local, aux) => {
                    listed(&mut addresses, word_at(at, 0))?;
                    if aux == local::SAVED {
                        self.saved_addresses(at, &mut addresses)?;
                    }
                }
                (Kind::LocalError, _) => listed(&mut places, word_at(at, 1))?,
                (Kind::For, _) | (Kind::Continuation, cont::ASSIGN) => {
                    listed(&mut addresses, word_at(at, 0))?;
                }
                (Kind::Arguments, aux) if aux == Bracketed::Subscript as u8 => {
                    listed(&mut addresses, word_at(at, 1))?;
                }
                (Kind::Continuation, _) => {
                    for index in 0..header.length / 4 - 1 {
                        listed(&mut unsure, word_at(at, index))?;
                    }
                }
                _ => {}
            }
            at += header.length;
        }
        for at in unsure {
            let word = self.os.as_caller().read_word(at)?;
            if holding(&mut arrays, word).is_some() {
                return Err(Error::UnreferencedArray.into());
            }
        }
        addresses.sort_unstable();
        addresses.dedup();
        let mut pointers = Vec::new();
        for at in addresses {
            let address = self.os.as_caller().read_word(at)?;
            if let Some(array) = holding(&mut arrays, address) {
                array.named |= address == array.from;
                listed(&mut pointers, at)?;
            }
        }
        if arrays.iter().any(|array| !array.named) {
            return Err(Error::UnreferencedArray.into());
        }
        for at in places {
            let place = self.os.as_caller().read_word(at)?;
            if (self.sp..=self.himem).contains(&place) {
                listed(&mut pointers, at)?;
            }
        }
        Ok(pointers)
    }

    /// The words that hold an address in the value a `LOCAL` or a parameter
    /// saved at `at`, or in what it was saved from: an array's pointers, and
    /// the argument a parameter returns to.
    fn saved_addresses(&mut self, at: u32, addresses: &mut Vec<u32>) -> Step {
        let mut words = [0; 6];
        self.os.as_caller().read_words(word_at(at, 0), &mut words)?;
        if let Some(Place::Array(_)) = Place::of_call_type(words[1], self.dialect()) {
            listed(addresses, words[0])?;
            listed(addresses, word_at(at, 2))?;
        }
        if words[5] != u32::MAX {
            listed(addresses, word_at(at, 4))?;
        }
        Ok(())
    }
}
