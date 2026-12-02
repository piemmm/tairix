//! A line of a listing as Debugger 2.08 lays it out: an instruction's text,
//! then its remarks from column 27, or a phrase standing for an encoding
//! that is no instruction. A remark or phrase is of a kind, named here once;
//! its words are the caller's.

use core::fmt::{self, Write};

use crate::isa::{Feature, Isa};

/// The architecture Debugger 2.08 decodes under: all it knows, which is all
/// but the Cryptographic Extension.
pub const LISTED: Isa = Isa::ALL.without(Feature::Crypto);

/// Whose reading of an instruction a line gives.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Reading {
    /// Debugger 2.08's, as its corpus records it.
    Debugger,
    /// A processor's with these instructions: the instruction it executes,
    /// spelt whatever its should-be bits hold, and warned of where the
    /// architecture leaves its effect unpredictable.
    Processor(Isa),
}

/// The column a line's first remark starts in.
pub const REMARK_COLUMN: usize = 27;
/// The fewest spaces before a core instruction's remark.
pub(crate) const CORE_GAP: u8 = 2;
/// The fewest spaces before a floating-point or Advanced SIMD instruction's
/// remark.
pub(crate) const SIMDFP_GAP: u8 = 1;

/// The names a listing spells SWIs by.
pub trait SwiNames {
    /// Writes SWI `number`'s name, answering whether it has one: one with
    /// none is spelt as its number.
    ///
    /// # Errors
    ///
    /// `out`'s.
    fn write_name(&mut self, number: u32, out: &mut dyn Write) -> Result<bool, fmt::Error>;
}

/// No names: every SWI spelt as its number.
pub struct SwiNumbers;

impl SwiNames for SwiNumbers {
    fn write_name(&mut self, _: u32, _: &mut dyn Write) -> Result<bool, fmt::Error> {
        Ok(false)
    }
}

/// An encoding a listing has no instruction for.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Phrase {
    /// An undefined encoding.
    Undefined,
    /// A Thumb halfword Debugger 2.08 calls unpredictable: one of an
    /// encoding it does not decode.
    Unpredictable,
}

/// What an instruction needs beyond ARMv4T.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Need {
    /// ARMv5T.
    V5,
    /// ARMv5TE.
    V5te,
    /// ARMv6.
    V6,
    /// ARMv6K.
    V6k,
    /// ARMv6T2.
    V6t2,
    /// ARMv7.
    V7,
    /// ARMv7 with the multiprocessing extensions.
    V7mp,
    /// ARMv7 with the virtualization extensions.
    V7ve,
    /// ARMv8.
    V8,
    /// ARMv8.1.
    V8_1,
    /// ARMv8.4.
    V8_4,
    /// VFP.
    Vfp,
    /// `VFPv3`.
    Vfp3,
    /// `VFPv3`'s half-precision conversions.
    Vfp3Half,
    /// VFPv4.
    Vfp4,
    /// Advanced SIMD.
    Asimd,
    /// Advanced SIMD's floating point.
    AsimdFp,
    /// Advanced SIMD version 2's floating point.
    Asimd2Fp,
    /// Advanced SIMD's half-precision conversions.
    AsimdHalf,
    /// Either VFP or Advanced SIMD.
    VfpOrAsimd,
}

/// The CP15 register an access names.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Register {
    /// c0, identification.
    Id,
    /// c1, control.
    Control,
    /// c2, the translation table base.
    TranslationTableBase,
    /// c3, domain access control.
    DomainAccessControl,
    /// c5, fault status.
    FaultStatus,
    /// c6, fault address.
    FaultAddress,
    /// c7, cache operations.
    CacheOperations,
    /// c8, TLB operations.
    TlbOperations,
}

/// A warning about an instruction's operands.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Warning {
    /// The architecture leaves its behaviour unpredictable.
    Unpredictable,
    /// It names R15 where it may not.
    NotR15,
    /// It writes back to R15.
    PcWriteback,
    /// Rd is Rn.
    RdIsRn,
    /// Rd is Rm.
    RdIsRm,
    /// Rm is Rn.
    RmIsRn,
    /// `RdLo` is `RdHi`.
    RdLoIsRdHi,
    /// `RdLo` is `Rm`.
    RdLoIsRm,
    /// A register shift by R15.
    ShiftByR15,
    /// A store of R15, which stores PC+8 or PC+12.
    StoresPc,
    /// A doubleword transfer from an odd register.
    OddPair,
    /// A block transfer writing back to a base in its list.
    RnInList,
    /// A byte transfer of R15.
    BytePc,
    /// A block transfer with both writeback and the user bank.
    WritebackAndUser,
    /// A special register VFP and Advanced SIMD do not have.
    BadSpecialRegister,
}

/// A remark after an instruction.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Remark {
    /// What it needs.
    Needs(Need),
    /// The CP15 register it names.
    Register(Register),
    /// A warning.
    Warning(Warning),
    /// The character an immediate is: `="c"`.
    Character(u8),
    /// The number an immediate is: `=n`.
    Number(u32),
}

/// A remark's or phrase's kind, as the corpus names it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    /// A phrase.
    Phrase(Phrase),
    /// What an instruction needs.
    Needs(Need),
    /// A CP15 register.
    Register(Register),
    /// A warning.
    Warning(Warning),
}

impl Kind {
    /// The kind's name: eleven bytes at most, so that no name can be a run
    /// of a ROM image's bytes the reference harness refuses.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Phrase(Phrase::Undefined) => "undefined",
            Self::Phrase(Phrase::Unpredictable) => "unpred",
            Self::Needs(need) => match need {
                Need::V5 => "v5",
                Need::V5te => "v5te",
                Need::V6 => "v6",
                Need::V6k => "v6k",
                Need::V6t2 => "v6t2",
                Need::V7 => "v7",
                Need::V7mp => "v7mp",
                Need::V7ve => "v7ve",
                Need::V8 => "v8",
                Need::V8_1 => "v8.1",
                Need::V8_4 => "v8.4",
                Need::Vfp => "vfp",
                Need::Vfp3 => "vfp3",
                Need::Vfp3Half => "vfp3-half",
                Need::Vfp4 => "vfp4",
                Need::Asimd => "asimd",
                Need::AsimdFp => "asimd-fp",
                Need::Asimd2Fp => "asimd2-fp",
                Need::AsimdHalf => "asimd-half",
                Need::VfpOrAsimd => "vfp|asimd",
            },
            Self::Register(register) => match register {
                Register::Id => "cp15-id",
                Register::Control => "cp15-ctrl",
                Register::TranslationTableBase => "cp15-ttb",
                Register::DomainAccessControl => "cp15-dac",
                Register::FaultStatus => "cp15-fsr",
                Register::FaultAddress => "cp15-far",
                Register::CacheOperations => "cp15-cache",
                Register::TlbOperations => "cp15-tlb",
            },
            Self::Warning(warning) => match warning {
                Warning::Unpredictable => "!unpred",
                Warning::NotR15 => "!not-r15",
                Warning::PcWriteback => "!pc-wb",
                Warning::RdIsRn => "!rd-rn",
                Warning::RdIsRm => "!rd-rm",
                Warning::RmIsRn => "!rm-rn",
                Warning::RdLoIsRdHi => "!rdlo-rdhi",
                Warning::RdLoIsRm => "!rdlo-rm",
                Warning::ShiftByR15 => "!shift-r15",
                Warning::StoresPc => "!stores-pc",
                Warning::OddPair => "!odd-pair",
                Warning::RnInList => "!rn-in-list",
                Warning::BytePc => "!byte-pc",
                Warning::WritebackAndUser => "!wb-user",
                Warning::BadSpecialRegister => "!bad-sysreg",
            },
        }
    }
}

impl Remark {
    /// The remark's kind, which a constant has none of: it is written as
    /// it is.
    #[must_use]
    pub const fn kind(self) -> Option<Kind> {
        match self {
            Self::Needs(need) => Some(Kind::Needs(need)),
            Self::Register(register) => Some(Kind::Register(register)),
            Self::Warning(warning) => Some(Kind::Warning(warning)),
            Self::Character(_) | Self::Number(_) => None,
        }
    }
}

/// The most remarks a line carries.
pub const MOST_REMARKS: usize = 3;

/// A line of a listing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Listing {
    /// An instruction: its text and its remarks.
    Instruction {
        /// The text, as [`super::Text`] writes it.
        text: Spelt,
        /// The remarks, in order.
        remarks: [Option<Remark>; MOST_REMARKS],
        /// The fewest spaces before each remark: Debugger 2.08 leaves two
        /// after a core instruction and one after a floating-point or
        /// Advanced SIMD one.
        gap: u8,
    },
    /// An encoding that is no instruction.
    Phrase(Phrase),
}

/// An instruction's text, held whole.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Spelt {
    bytes: [u8; Spelt::LONGEST],
    len: u8,
}

impl Spelt {
    /// The longest text an instruction has.
    pub const LONGEST: usize = 64;

    pub(crate) const fn new() -> Self {
        Self {
            bytes: [0; Self::LONGEST],
            len: 0,
        }
    }

    /// The text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or("")
    }
}

impl Write for Spelt {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let start = usize::from(self.len);
        let end = start + s.len();
        let slot = self.bytes.get_mut(start..end).ok_or(fmt::Error)?;
        slot.copy_from_slice(s.as_bytes());
        self.len = u8::try_from(end).map_err(|_| fmt::Error)?;
        Ok(())
    }
}

/// Where a line's bytes go: a character constant is a byte of the
/// guest's alphabet, which no `str` holds.
pub trait Sink {
    /// Takes `bytes`.
    fn put(&mut self, bytes: &[u8]);
}

impl Sink for alloc::vec::Vec<u8> {
    fn put(&mut self, bytes: &[u8]) {
        self.extend_from_slice(bytes);
    }
}

impl Listing {
    /// Writes the line, each phrase and remark of a kind in the words
    /// `words` gives, a constant as `="c"` or `=n`.
    pub fn write(&self, out: &mut dyn Sink, words: &dyn Fn(Kind, &mut dyn Sink)) {
        let (text, remarks, gap) = match self {
            Self::Phrase(phrase) => return words(Kind::Phrase(*phrase), out),
            Self::Instruction { text, remarks, gap } => (text.as_str(), remarks, usize::from(*gap)),
        };
        out.put(text.as_bytes());
        for (index, remark) in remarks.iter().flatten().enumerate() {
            let pad = if index == 0 {
                REMARK_COLUMN.saturating_sub(text.len()).max(gap)
            } else {
                gap
            };
            for _ in 0..pad {
                out.put(b" ");
            }
            out.put(b"; ");
            match (remark.kind(), *remark) {
                (Some(kind), _) => words(kind, out),
                (None, Remark::Character(byte)) => out.put(&[b'=', b'"', byte, b'"']),
                (None, Remark::Number(number)) => {
                    let mut digits = Spelt::new();
                    let _ = write!(digits, "={number}");
                    out.put(digits.as_str().as_bytes());
                }
                (None, _) => {}
            }
        }
    }

    /// The line with each phrase and remark of a kind written as `<name>`,
    /// as the corpus writes them.
    #[cfg(test)]
    pub(crate) fn written(&self) -> alloc::string::String {
        let mut out = alloc::vec::Vec::new();
        self.write(&mut out, &|kind, sink| {
            sink.put(alloc::format!("<{}>", kind.name()).as_bytes());
        });
        alloc::string::String::from_utf8(out).expect("ASCII")
    }
}
