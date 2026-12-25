//! A field of a word — an instruction, a control-list packet's payload, a
//! record the hardware reads, a TMU state — and the codes an enum's fields
//! hold.

use core::marker::PhantomData;

/// A field `WIDTH` bits wide, at most 32, of a word `W`.
#[derive(Clone, Copy)]
pub(crate) struct Field<const WIDTH: u32, W = u64> {
    shift: u32,
    word: PhantomData<W>,
}

impl<const WIDTH: u32, W> Field<WIDTH, W> {
    pub(crate) const fn new(shift: u32) -> Self {
        assert!(WIDTH > 0 && WIDTH <= u32::BITS);
        assert!((shift + WIDTH) as usize <= u8::BITS as usize * size_of::<W>());
        Self {
            shift,
            word: PhantomData,
        }
    }

    /// Whether `value` fits the field's width.
    pub(crate) const fn holds(value: u32) -> bool {
        WIDTH >= u32::BITS || value >> WIDTH == 0
    }
}

macro_rules! fields_of {
    ($($word:ty),+ $(,)?) => {$(
        impl<const WIDTH: u32> Field<WIDTH, $word> {
            pub(crate) const fn mask(self) -> $word {
                (<$word>::MAX >> (<$word>::BITS - WIDTH)) << self.shift
            }

            /// `value` in the field's place, bits past its width dropped.
            pub(crate) const fn put(self, value: u32) -> $word {
                ((value as $word) << self.shift) & self.mask()
            }
        }
    )+};
}

macro_rules! read_from {
    ($($word:ty),+ $(,)?) => {$(
        impl<const WIDTH: u32> Field<WIDTH, $word> {
            /// The field's value in `word`.
            #[allow(clippy::cast_possible_truncation)] // masked to a field no wider than 32 bits
            pub(crate) const fn get(self, word: $word) -> u32 {
                ((word & self.mask()) >> self.shift) as u32
            }
        }
    )+};
}

macro_rules! bytes_read_from {
    ($($word:ty),+ $(,)?) => {$(
        impl<const WIDTH: u32> Field<WIDTH, $word> {
            /// The field's value in `word`, for a field no wider than a byte.
            #[allow(clippy::cast_possible_truncation)] // a field no wider than a byte
            pub(crate) const fn byte(self, word: $word) -> u8 {
                const { assert!(WIDTH <= u8::BITS) };
                self.get(word) as u8
            }
        }
    )+};
}

fields_of!(u32, u64, u128);
read_from!(u32, u64);
bytes_read_from!(u64);

// The driver writes its packets and records; only the model reads them back.
#[cfg(any(test, feature = "test-support"))]
read_from!(u128);
#[cfg(any(test, feature = "test-support"))]
bytes_read_from!(u32, u128);

/// An enum whose variants a field holds codes of.
pub(crate) trait Coded: Sized {
    /// Its code.
    fn code(self) -> u32;

    /// The variant of `code`, `None` for one no variant has.
    #[cfg(any(test, feature = "test-support"))]
    fn from_code(code: u32) -> Option<Self>;
}

/// An enum's codes, one table both directions read.
macro_rules! coded {
    ($ty:ty { $($variant:ident = $code:expr),+ $(,)? }) => {
        impl $crate::field::Coded for $ty {
            fn code(self) -> u32 {
                match self {
                    $(Self::$variant => $code,)+
                }
            }

            #[cfg(any(test, feature = "test-support"))]
            fn from_code(code: u32) -> Option<Self> {
                match code {
                    $(c if c == $code => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

pub(crate) use coded;
