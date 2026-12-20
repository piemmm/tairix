//! A field of a 64-bit word — an instruction, a control-list packet's
//! payload, a TMU state — and the codes an enum's fields hold.

/// A field `WIDTH` bits wide.
#[derive(Clone, Copy)]
pub(crate) struct Field<const WIDTH: u32> {
    shift: u32,
}

impl<const WIDTH: u32> Field<WIDTH> {
    pub(crate) const fn new(shift: u32) -> Self {
        assert!(WIDTH > 0 && shift + WIDTH <= u64::BITS);
        Self { shift }
    }

    pub(crate) const fn mask(self) -> u64 {
        ((1 << WIDTH) - 1) << self.shift
    }

    /// The field's value in `word`.
    #[allow(clippy::cast_possible_truncation)] // masked to a field no wider than 32 bits
    pub(crate) const fn get(self, word: u64) -> u32 {
        const { assert!(WIDTH <= u32::BITS) };
        ((word & self.mask()) >> self.shift) as u32
    }

    /// The field's value in `word`, for a field no wider than a byte.
    #[allow(clippy::cast_possible_truncation)] // a field no wider than a byte
    pub(crate) const fn byte(self, word: u64) -> u8 {
        const { assert!(WIDTH <= u8::BITS) };
        self.get(word) as u8
    }

    /// `value` in the field's place, bits past its width dropped.
    pub(crate) const fn put(self, value: u32) -> u64 {
        ((value as u64) << self.shift) & self.mask()
    }

    /// Whether `value` fits the field's width.
    pub(crate) const fn holds(value: u32) -> bool {
        WIDTH >= u32::BITS || value >> WIDTH == 0
    }
}

/// An enum's field codes, one table both directions read.
macro_rules! coded {
    ($ty:ty { $($variant:ident = $code:expr),+ $(,)? }) => {
        impl $ty {
            const fn code(self) -> u32 {
                match self {
                    $(Self::$variant => $code,)+
                }
            }

            #[cfg(any(test, feature = "test-support"))]
            pub(crate) const fn from_code(code: u32) -> Option<Self> {
                match code {
                    $(c if c == $code => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

pub(crate) use coded;
