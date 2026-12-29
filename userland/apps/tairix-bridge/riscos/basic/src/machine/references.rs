//! What the program's text names, remembered by where it names it, as BASIC V
//! remembers its variables: a name met again is not looked up again. Each is
//! kept with the words of text it was read from, which are compared before it
//! is believed, so text a program changes, or another evaluated in the same
//! place, is read afresh. What a name names never moves until the variables
//! are cleared, which empties the memory.

use alloc::vec::Vec;

use tairix_riscos_kernel::os::Os;
use tairix_riscos_kernel::Lent;

use super::lvalue::Lvalue;
use super::routines::Body;
use super::{Machine, Step};

/// The words of text a name is kept with: its own, and the byte that ends it.
const TEXT_WORDS: usize = 4;

/// How many places in the text a variable is remembered at, and a routine:
/// powers of two.
const VARIABLES: usize = 1024;
const ROUTINES: usize = 256;

/// A routine as its catalogue entry has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Known {
    /// Its entry's first parameter, or the zero after its last.
    pub(super) parameters: u32,
    /// How many parameters it has.
    pub(super) count: u32,
    /// Its body.
    pub(super) body: Body,
}

/// A name in the text and what it names.
#[derive(Clone, Copy)]
struct Reference<T> {
    /// Where it starts, zero for none.
    at: u32,
    /// Its bytes.
    length: u8,
    /// The text from the word it starts in.
    text: [u32; TEXT_WORDS],
    named: Option<T>,
}

/// The words of text a name of `length` bytes at `at`, and the byte after
/// it, lie in.
const fn words_of(at: u32, length: u32) -> usize {
    ((at % 4 + length) / 4 + 1) as usize
}

/// Names of one kind by where they are in the text, each place holding the
/// last met of those that share it.
struct Names<T>(Vec<Reference<T>>);

impl<T: Copy> Names<T> {
    const NONE: Reference<T> = Reference {
        at: 0,
        length: 0,
        text: [0; TEXT_WORDS],
        named: None,
    };

    fn of(places: usize) -> Option<Self> {
        let mut names = Vec::new();
        names.try_reserve_exact(places).ok()?;
        names.resize(places, Self::NONE);
        Some(Self(names))
    }

    const fn place(&self, at: u32) -> usize {
        (at ^ (at >> 10)) as usize & (self.0.len() - 1)
    }

    fn clear(&mut self) {
        self.0.fill(Self::NONE);
    }

    /// The name at `at` where it is remembered and the text still spells it
    /// so: its bytes, and what it names.
    #[inline]
    fn find(&self, os: &mut Os<'_>, at: u32) -> Option<(u32, T)> {
        let reference = &self.0[self.place(at)];
        if reference.at != at {
            return None;
        }
        let length = u32::from(reference.length);
        for (n, &word) in (0..).zip(&reference.text[..words_of(at, length)]) {
            if os.as_caller().peek_word((at & !3) + 4 * n) != Some(word) {
                return None;
            }
        }
        reference.named.map(|named| (length, named))
    }

    /// The name of `length` bytes at `at` remembered as `named`, where it is
    /// short enough to be.
    fn keep(&mut self, os: &mut Os<'_>, at: u32, length: u32, named: T) {
        let words = words_of(at, length);
        let mut text = [0; TEXT_WORDS];
        let (Ok(bytes), Some(read)) = (u8::try_from(length), text.get_mut(..words)) else {
            return;
        };
        if os.as_caller().read_words(at & !3, read).is_ok() {
            let place = self.place(at);
            self.0[place] = Reference {
                at,
                length: bytes,
                text,
                named: Some(named),
            };
        }
    }
}

/// What one BASIC's text names.
pub(crate) struct References {
    variables: Names<Lvalue>,
    routines: Names<Known>,
}

impl References {
    fn new() -> Option<Self> {
        Some(Self {
            variables: Names::of(VARIABLES)?,
            routines: Names::of(ROUTINES)?,
        })
    }

    /// Everything forgotten.
    fn clear(&mut self) {
        self.variables.clear();
        self.routines.clear();
    }
}

/// What the current context's BASIC remembers, lent for a slice of it, made
/// where it has nothing yet: none where there is no room, and BASIC then runs
/// as it does with it, only slower.
pub(crate) fn lend(os: &mut Os<'_>) -> Option<Lent<References>> {
    if os.extension::<References>().is_none() {
        let references = References::new()?;
        os.hold_context_extension(references, |_, _| ()).ok()?;
    }
    os.lend_extension()
}

/// What the current context's BASIC remembers forgotten, but while it is
/// lent.
pub(crate) fn forget(os: &mut Os<'_>) {
    if let Some(references) = os.extension::<References>() {
        references.clear();
    }
}

impl Machine<'_, '_> {
    /// The variable named at the pointer, which moves past its name and, for
    /// an array, the bracket after it. None, the pointer where it was, where
    /// no name is there or none has made it yet.
    pub(super) fn named_variable(&mut self) -> Step<Option<Lvalue>> {
        let at = self.ptr;
        if let Some(references) = &self.references {
            if let Some((length, lvalue)) = references.variables.find(self.os, at) {
                self.ptr += length;
                return Ok(Some(lvalue));
            }
        }
        let Some(name) = self.read_name()? else {
            return Ok(None);
        };
        let Some(lvalue) = self.variable(&name, false)? else {
            self.ptr = at;
            return Ok(None);
        };
        let length = self.ptr - at;
        if let Some(references) = &mut self.references {
            references.variables.keep(self.os, at, length, lvalue);
        }
        Ok(Some(lvalue))
    }

    /// The routine the text at `at` was last found to name, and its name's
    /// bytes.
    pub(super) fn known_routine(&mut self, at: u32) -> Option<(u32, Known)> {
        self.references.as_ref()?.routines.find(self.os, at)
    }

    /// The routine named by the `length` bytes at `at` remembered as `known`.
    pub(super) fn know_routine(&mut self, at: u32, length: u32, known: Known) {
        if let Some(references) = &mut self.references {
            references.routines.keep(self.os, at, length, known);
        }
    }

    /// What the text names forgotten, its variables cleared.
    pub(super) fn forget_references(&mut self) {
        match &mut self.references {
            Some(references) => references.clear(),
            None => forget(self.os),
        }
    }
}
