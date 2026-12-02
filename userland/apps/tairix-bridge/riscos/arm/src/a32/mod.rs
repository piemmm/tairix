//! The A32 instruction set. One table holds every encoding; decoding,
//! encoding, the assembler's text and the interpreter's dispatch are all
//! derived from it.

mod check;
mod simdfp;
mod table;

pub(crate) use table::unconditional;

use crate::cond::Condition;
use crate::encoding::layout;
use crate::instruction::listing::{Listing, Phrase, SwiNames};
use crate::instruction::{EncodeError, Instruction, Set};
use crate::isa::{Feature, Isa};

/// A decoded word and whether its should-be bits held their required
/// values; a word whose did not is UNPREDICTABLE.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Decoded {
    pub instruction: Instruction,
    pub canonical: bool,
}

/// The instruction `word` encodes on a core with `isa`, or `None` when it
/// is undefined there.
#[must_use]
pub fn decode(word: u32, isa: Isa) -> Option<Instruction> {
    decode_detail(word, isa).map(|decoded| decoded.instruction)
}

/// [`decode`], with whether the word was canonical.
pub(crate) fn decode_detail(word: u32, isa: Isa) -> Option<Decoded> {
    first_decoding(table::rows_matching(word), word, isa).map(|(_, instruction, canonical)| {
        Decoded {
            instruction,
            canonical,
        }
    })
}

/// The generic coprocessor instruction `word` is, by A32's rows for them
/// alone: the encodings T32's coprocessor space shares.
pub(crate) fn decode_coprocessor(word: u32, isa: Isa) -> Option<Decoded> {
    let rows = table::rows_matching(word).filter(|row| row.kind.generic_coprocessor());
    first_decoding(rows, word, isa).map(|(_, instruction, canonical)| Decoded {
        instruction,
        canonical,
    })
}

/// The first of `rows` a core with `isa` decodes `word` by: the row, what it
/// built and whether the word's should-be bits held their values.
fn first_decoding(
    rows: impl Iterator<Item = &'static table::Row>,
    word: u32,
    isa: Isa,
) -> Option<(&'static table::Row, Instruction, bool)> {
    let unconditional_space = word >> 28 == 0xF && !isa.has(Feature::ConditionNever);
    rows.filter(|row| {
        isa.has(row.since)
            && (row.unconditional() || !unconditional_space)
            && !(row.kind.generic_coprocessor() && isa.claims_coprocessor(word >> 8))
    })
    .find_map(|row| {
        let op = row.kind.build(&row.layout, &row.layout.extract(word))?;
        let instruction = Instruction {
            cond: Condition::field(word >> 28),
            op,
        };
        let canonical = word & row.layout.should_mask == row.layout.should_bits;
        Some((row, instruction, canonical))
    })
}

/// The line the A32 `word` lists as at `address` in Debugger 2.08's
/// spelling, decoded as a core with `isa` reads it —
/// [`LISTED`](crate::instruction::listing::LISTED) for Debugger 2.08's own
/// reading — a SWI named by `names`.
#[must_use]
pub fn listing(word: u32, address: u32, isa: Isa, names: &mut dyn SwiNames) -> Listing {
    listing_in(word, Set::A32, address, isa, names)
}

/// The line `word`, of A32's encodings, lists as in `set` at `address` on a
/// core with `isa`: an A32 instruction, or a T32 floating-point, Advanced
/// SIMD or coprocessor one, whose encodings are A32's.
pub(crate) fn listing_in(
    word: u32,
    set: Set,
    address: u32,
    isa: Isa,
    names: &mut dyn SwiNames,
) -> Listing {
    // Debugger 2.08 reads as a coprocessor's generic instruction what the
    // FPA or VFP has no spelling for: an FPA word whose should-be bits are
    // not, a transfer of a scalar to the PC.
    let generic = |isa: Isa| first_decoding(table::rows_matching(word), word, isa);
    let no_vfp = isa.without(Feature::Vfp).without(Feature::Simd);
    // A unit's word is the unit's only where its every bit is the
    // operation's: what encodes back to it.
    let exact = |instruction: &Instruction| encode(instruction) == Ok(word);
    let decoded = match generic(isa) {
        Some((row, instruction, _))
            if row.since == Feature::Fpa
                && (!exact(&instruction) || !crate::instruction::fpa_spelt(&instruction.op)) =>
        {
            generic(isa.without(Feature::Fpa))
        }
        Some((_, instruction, _)) if scalar_to_pc(&instruction) => generic(no_vfp),
        Some((_, instruction, _)) if vfp_space(word) && !exact(&instruction) => generic(no_vfp),
        None if vfp_space(word) => {
            if let Some(listing) = crate::instruction::unknown_system(word) {
                return listing;
            }
            generic(no_vfp)
        }
        other => other,
    };
    match decoded {
        Some((row, instruction, canonical)) => {
            // T32 gives one a block's condition, a listing's none.
            let instruction = match set {
                Set::A32 => instruction,
                Set::T32 => Instruction {
                    cond: Condition::Al,
                    ..instruction
                },
            };
            instruction
                .text(set, address)
                .listing(row.since, canonical, names)
        }
        None => Listing::Phrase(Phrase::Undefined),
    }
}

/// Whether `word` lies in coprocessors 10 and 11's space, VFP's.
const fn vfp_space(word: u32) -> bool {
    matches!((word >> 24) & 0xF, 0xC..=0xE) && (word >> 9) & 7 == 0b101
}

/// Whether `instruction` moves a word scalar to the PC.
const fn scalar_to_pc(instruction: &Instruction) -> bool {
    matches!(
        instruction.op,
        crate::instruction::Op::SimdFp(crate::instruction::SimdFp::CoreScalar {
            to_core: true,
            size: 2,
            rt: crate::reg::Reg::PC,
            ..
        })
    )
}

/// A floating-point or Advanced SIMD decoding, for T32, whose encodings of
/// them are A32's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct SimdFpDecoded {
    pub instruction: Instruction,
    /// Whether the should-be bits held their values.
    pub canonical: bool,
    /// Whether T32 forbids it in an `IT` block: ARMv8's unconditional
    /// additions.
    pub outside: bool,
}

/// The floating-point or Advanced SIMD instruction the A32 `word` encodes on
/// a core with `isa`; the other rows are not consulted.
pub(crate) fn decode_simdfp(word: u32, isa: Isa) -> Option<SimdFpDecoded> {
    first_decoding(table::simdfp_matching(word), word, isa).map(|(row, instruction, canonical)| {
        SimdFpDecoded {
            instruction,
            canonical,
            outside: row.unconditional() && matches!(row.since, Feature::FpV8 | Feature::Crypto),
        }
    })
}

/// Whether A32 encodes `op` in its unconditional space, where an
/// instruction of it carries [`Condition::Nv`] in place of a condition.
#[must_use]
pub fn unconditional_op(op: &crate::instruction::Op) -> bool {
    table::unconditional(op.kind())
}

/// The encoding of `instruction`, which decodes back to it exactly; an
/// unconditional instruction's condition is [`Condition::Nv`].
pub fn encode(instruction: &Instruction) -> Result<u32, EncodeError> {
    encode_among(instruction, decode)
}

/// The encoding of a generic coprocessor `instruction` that the generic rows
/// alone decode back to it, whichever unit claims its coprocessor's space:
/// T32's, and an assembler's `CDP`, `MCR` or `LDC` naming the FPA's
/// coprocessors.
///
/// # Errors
///
/// As [`encode`].
pub fn encode_coprocessor(instruction: &Instruction) -> Result<u32, EncodeError> {
    encode_among(instruction, |word, isa| {
        decode_coprocessor(word, isa).map(|decoded| decoded.instruction)
    })
}

/// The first encoding of `instruction` its rows give that `decode` reads back
/// to it.
fn encode_among(
    instruction: &Instruction,
    decode: impl Fn(u32, Isa) -> Option<Instruction>,
) -> Result<u32, EncodeError> {
    let kind = instruction.op.kind();
    let mut fields = instruction.op.fields();
    fields.set(layout::Field::Cond, instruction.cond.bits());
    let mut too_large = false;
    for row in table::all().filter(|row| row.kind == kind) {
        let Some(word) = row.layout.deposit(&fields) else {
            too_large = true;
            continue;
        };
        let isa = if instruction.cond == Condition::Nv && !row.unconditional() {
            Isa::ALL.with(Feature::ConditionNever)
        } else {
            Isa::ALL
        };
        if decode(word, isa) == Some(*instruction) {
            return Ok(word);
        }
    }
    Err(if too_large {
        EncodeError::Range
    } else {
        EncodeError::Unencodable
    })
}

/// Whether the architecture leaves the A32 `instruction`'s effect
/// UNPREDICTABLE on a core with `isa`, judged from its encoding alone: a
/// register it may not name, a pair it may not repeat, a list it may not
/// leave empty. What depends on the mode or the data is judged as it
/// executes.
#[must_use]
pub fn unpredictable(instruction: &Instruction, isa: Isa) -> bool {
    check::unpredictable(instruction, isa)
}

#[cfg(test)]
mod tests;
