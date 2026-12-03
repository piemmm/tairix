//! The instruction vocabulary both instruction sets decode to: an [`Op`] for
//! each form, carrying the operation its encodings select and the operands
//! their fields hold, and the assembler's text for it.

/// An operation enum: each variant's mnemonic, and every variant in order.
macro_rules! operations {
    (all $(#[$meta:meta])* $name:ident { $($variant:ident = $text:literal,)* }) => {
        operations! { $(#[$meta])* $name { $($variant = $text,)* } }

        impl $name {
            /// Every operation of the form.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)*];
        }
    };
    ($(#[$meta:meta])* $name:ident { $($variant:ident = $text:literal,)* }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        pub enum $name {
            $(#[doc = concat!("`", $text, "`.")] $variant,)*
        }

        impl $name {
            /// The mnemonic.
            #[must_use]
            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)*
                }
            }
        }
    };
}

pub mod listing;
mod op;
mod simdfp;
mod text;

pub(crate) use listing::Reading;
pub use op::*;
pub use simdfp::*;
pub use text::Text;
pub(crate) use text::{columned, need_of, two_registers, unknown_system, Narrow};

/// An instruction set.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Set {
    /// ARM.
    A32,
    /// Thumb and Thumb-2.
    T32,
}

/// Why an instruction has no encoding.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EncodeError {
    /// An operand is too large for its field.
    Range,
    /// No encoding holds the operands as given: a branch offset misaligned
    /// for the instruction, a value only another instruction's encoding
    /// spells, or a combination the instruction does not have.
    Unencodable,
}

impl Instruction {
    /// The assembler's text for the instruction at `address` in `set`, which
    /// places a branch's target.
    #[must_use]
    pub const fn text(&self, set: Set, address: u32) -> Text {
        Text {
            instruction: *self,
            address,
            set,
            narrow: None,
            reading: Reading::Debugger,
            word: None,
        }
    }

    /// [`Instruction::text`] for the A32 instruction `word` decodes as.
    #[must_use]
    pub(crate) const fn word_text(&self, word: u32, address: u32) -> Text {
        Text {
            word: Some(word),
            ..self.text(Set::A32, address)
        }
    }

    /// [`Instruction::text`] for a 16-bit Thumb instruction, spelt as Thumb
    /// was before unified syntax where its row's ARMv5T format, `form`,
    /// differs from the unified one.
    #[must_use]
    pub(crate) const fn narrow_text(&self, address: u32, form: Option<Narrow>) -> Text {
        Text {
            narrow: form,
            ..self.text(Set::T32, address)
        }
    }
}
