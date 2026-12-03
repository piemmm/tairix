//! The A32 instruction set. One table holds every encoding; decoding,
//! encoding, the assembler's text and the interpreter's dispatch are all
//! derived from it.

mod check;
mod simdfp;
mod table;

pub(crate) use table::unconditional;

use crate::cond::Condition;
use crate::encoding::form::Kind;
use crate::encoding::layout::Field;
use crate::encoding::simdfp::SimdFpKind;
use crate::instruction::listing::{Listing, Phrase, SwiNames, LISTED};
use crate::instruction::{EncodeError, Instruction};
use crate::isa::{Feature, Isa};
use crate::profile::{Profile, Unpredictable};

/// A decoded word and whether its encoding is UNPREDICTABLE.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Decoded {
    /// The instruction.
    pub instruction: Instruction,
    /// Whether the architecture leaves its effect UNPREDICTABLE as it is
    /// encoded: its should-be bits or its operands. What depends on the mode
    /// or the data is judged as it executes.
    pub unpredictable: bool,
}

/// The instruction `word` encodes on a core with `isa`, or `None` when it
/// is undefined there.
#[must_use]
pub fn decode(word: u32, isa: Isa) -> Option<Instruction> {
    first_decoding(table::rows_matching(word), word, isa).map(|(_, instruction, _)| instruction)
}

/// [`decode`], with whether its encoding is UNPREDICTABLE.
pub(crate) fn decode_detail(word: u32, isa: Isa) -> Option<Decoded> {
    first_decoding(table::rows_matching(word), word, isa).map(|(_, instruction, canonical)| {
        Decoded {
            unpredictable: !canonical || unpredictable(&instruction, isa),
            instruction,
        }
    })
}

/// The coprocessor operation `word` is on a core with `isa` but no FPA, and
/// what its row needs: how an FPA form its syntax cannot spell is listed.
pub(crate) fn generic(word: u32, isa: Isa) -> Option<(Feature, Instruction)> {
    first_decoding(table::rows_matching(word), word, isa.without(Feature::Fpa))
        .map(|(row, instruction, _)| (row.since, instruction))
}

/// What `word` executes as on `profile`, or the condition under which it
/// takes the undefined instruction exception: where the profile has no such
/// instruction, where no unit serves it, and where the architecture leaves
/// its encoding UNPREDICTABLE and the profile takes those as undefined.
///
/// # Errors
///
/// The condition under which it takes the exception.
pub fn executed(word: u32, profile: &Profile) -> Result<Decoded, Condition> {
    let undefined = Condition::field(word >> 28);
    let decoded = decode_detail(word, profile.isa).ok_or(undefined)?;
    let refused = profile.unpredictable == Unpredictable::Undefined && decoded.unpredictable;
    if refused || !decoded.instruction.op.served(profile) {
        return Err(undefined);
    }
    Ok(decoded)
}

/// The generic coprocessor instruction `word` is, by A32's rows for them
/// alone: the encodings T32's coprocessor space shares, and whether its
/// should-be bits held their values, for T32's own rules to judge.
pub(crate) fn decode_coprocessor(word: u32, isa: Isa) -> Option<(Instruction, bool)> {
    let rows = table::rows_matching(word).filter(|row| row.kind.generic_coprocessor());
    first_decoding(rows, word, isa).map(|(_, instruction, canonical)| (instruction, canonical))
}

/// The first of `rows` a core with `isa` decodes `word` by: the row, what it
/// built and whether the word's should-be bits held their values.
fn first_decoding(
    rows: impl Iterator<Item = &'static table::Row>,
    word: u32,
    isa: Isa,
) -> Option<(&'static table::Row, Instruction, bool)> {
    rows.filter(|row| reads(row, word, isa)).find_map(|row| {
        let op = row.kind.build(&row.layout, &row.layout.extract(word))?;
        let instruction = Instruction {
            cond: Condition::field(word >> 28),
            op,
        };
        Some((row, instruction, row.layout.canonical(word)))
    })
}

/// Whether a core with `isa` reads `word`, whose fixed bits are `row`'s, by
/// `row`.
fn reads(row: &table::Row, word: u32, isa: Isa) -> bool {
    let unconditional_space = word >> 28 == 0xF && !isa.has(Feature::ConditionNever);
    isa.has(row.since)
        && (row.unconditional() || !unconditional_space)
        && !(row.kind.generic_coprocessor() && isa.claims_coprocessor(word >> 8))
}

/// The line the A32 `word` lists as at `address` as Debugger 2.08 reads
/// it, a SWI named by `names`.
#[must_use]
pub fn listing(word: u32, address: u32, names: &mut dyn SwiNames) -> Listing {
    // Debugger 2.08 reads as a coprocessor's generic instruction what the
    // FPA or VFP has no spelling for: an FPA word whose should-be bits are
    // not, a transfer of a scalar to the PC.
    let generic = |isa: Isa| first_decoding(table::rows_matching(word), word, isa);
    let no_vfp = LISTED.without(Feature::Vfp).without(Feature::Simd);
    // A unit's word is the unit's only where its every bit is the
    // operation's: what encodes back to it.
    let exact = |instruction: &Instruction| encode(instruction) == Ok(word);
    let decoded = match generic(LISTED) {
        Some((row, instruction, _)) if row.since == Feature::Fpa && !exact(&instruction) => {
            generic(LISTED.without(Feature::Fpa))
        }
        Some((_, instruction, _)) if scalar_to_pc(&instruction) => generic(no_vfp),
        Some((_, instruction, _)) if claimed(word, LISTED) && !exact(&instruction) => {
            generic(no_vfp)
        }
        None if claimed(word, LISTED) => {
            if let Some(listing) = unknown_system(word) {
                return listing;
            }
            generic(no_vfp)
        }
        other => other,
    };
    match decoded {
        Some((row, instruction, canonical)) => instruction
            .word_text(word, address)
            .listing(row.since, canonical, names),
        None => Listing::Phrase(Phrase::Undefined),
    }
}

/// The line `word` is listed as at `address` read as `profile`'s processor
/// executes it: undefined where [`executed`] finds no instruction, otherwise
/// spelt whatever its should-be bits hold and warned of where the
/// architecture leaves its effect unpredictable; a SWI named by `names`.
#[must_use]
pub fn processor_listing(
    word: u32,
    address: u32,
    profile: &Profile,
    names: &mut dyn SwiNames,
) -> Listing {
    match executed(word, profile) {
        Ok(decoded) => decoded.instruction.word_text(word, address).executed(
            profile.isa,
            !decoded.unpredictable,
            names,
        ),
        Err(_) => Listing::Phrase(Phrase::Undefined),
    }
}

/// Whether `word` is a coprocessor instruction on a coprocessor a unit of
/// `isa` claims.
fn claimed(word: u32, isa: Isa) -> bool {
    isa.claims_coprocessor(word >> 8)
        && table::rows_matching(word).any(|row| row.kind.generic_coprocessor())
}

/// The line Debugger 2.08 lists `word` as if it is a `VMRS` or `VMSR` that
/// builds no instruction: one of a special register neither unit has, or a
/// write to one that may not be written.
fn unknown_system(word: u32) -> Option<Listing> {
    let row = table::simdfp_matching(word)
        .find(|row| row.kind == Kind::SimdFp(SimdFpKind::System) && reads(row, word, LISTED))?;
    if !row.layout.canonical(word) {
        return None;
    }
    let fields = row.layout.extract(word);
    crate::instruction::unknown_system(
        Condition::field(word >> 28),
        fields.bit(Field::L),
        fields.byte(Field::CRn),
        fields.reg(Field::Rt),
    )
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
        decode_coprocessor(word, isa).map(|(instruction, _)| instruction)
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
    fields.set(Field::Cond, instruction.cond.bits());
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
