//! The assembler's text for an instruction, as BBC BASIC's assembler and
//! RISC OS's Debugger spell it: the condition before an older mnemonic's
//! suffix (`LDREQB`, `ADDEQS`), a block transfer by its IA, IB, DA or DB
//! form, and `&` for hexadecimal.

use core::fmt::{self, Display, Formatter, Write};

use super::listing::{
    Listing, Need, Phrase, Reading, Register, Remark, Spelt, SwiNames, SwiNumbers, Warning,
    CORE_GAP, LISTED, MOST_REMARKS, SIMDFP_GAP,
};
use super::op::{
    ArithmeticOp, BarrierOp, BitfieldOp, BlockMode, BlockOp, BranchOp, CallOp, CoIndex,
    CoRegisterOp, DataOp, ExclusiveOp, FpaOperand, FpaRegisterOp, HintOp, Index, Instruction,
    LongOp, MoveOp, MultiplyOp, Offset, Op, Operand, SaturateOp, Shift, Source, SwapOp,
};
use super::Set;

mod simdfp;
mod warning;
use crate::a32;
use crate::cond::Condition;
use crate::fpa::{Format, Precision, Rounding};
use crate::isa::{Feature, Isa};
use crate::reg::Reg;

/// An instruction's text, placed at an address so a branch shows its target.
#[derive(Clone, Copy, Debug)]
pub struct Text {
    pub(super) instruction: Instruction,
    pub(super) address: u32,
    pub(super) set: Set,
    /// A 16-bit Thumb instruction's ARMv5T format, where it is spelt as
    /// Thumb was before unified syntax.
    pub(super) narrow: Option<Narrow>,
    /// Whose reading of the instruction the text gives.
    pub(super) reading: Reading,
    /// The A32 word the instruction was read from: an FPA form with no
    /// spelling of its own is read from it again as a coprocessor operation,
    /// the bits the FPA ignores included.
    pub(super) word: Option<u32>,
}

/// An ARMv5T Thumb format, as the T32 table names its 16-bit rows', whose
/// syntax before unified syntax is not the unified one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Narrow {
    /// A shift by an immediate: `LSL Rd,Rm,#n`.
    ShiftImmediate,
    /// An add or subtract of a register or a three-bit immediate:
    /// `ADD Rd,Rn,Rm`.
    Three,
    /// A move, compare, add or subtract of an immediate to one register:
    /// `ADD Rd,#n`, `SUB R13,#n`.
    Immediate8,
    /// An operation on two low registers: `AND Rd,Rm`, `LSL Rd,Rs`,
    /// `NEG Rd,Rm`, `MUL Rd,Rm`.
    Alu,
    /// An add, compare or move that may name a high register: `ADD Rd,Rm`.
    High,
    /// A block transfer writing back: `LDMIA Rn!,{list}`.
    Multiple,
    /// `PUSH` and `POP`.
    Stack,
}

/// The column the operands start in after a mnemonic shorter than it.
const MNEMONIC_WIDTH: usize = 8;

/// Writes `mnemonic`, then `operands` from the operand column, a space at
/// least after however long a mnemonic.
pub(crate) fn columned(
    f: &mut dyn Write,
    mnemonic: &str,
    operands: fmt::Arguments<'_>,
) -> fmt::Result {
    let width = MNEMONIC_WIDTH.max(mnemonic.len() + 1);
    write!(f, "{mnemonic:<width$}{operands}")
}

/// A number as an immediate: small ones in decimal, others in hexadecimal.
struct Number(u32);

impl Display for Number {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if self.0 < 10 {
            write!(f, "{}", self.0)
        } else {
            write!(f, "&{:X}", self.0)
        }
    }
}

/// An offset with its sign, in decimal.
struct Signed {
    up: bool,
    value: u32,
}

impl Display for Signed {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if !self.up {
            f.write_char('-')?;
        }
        write!(f, "{}", self.value)
    }
}

/// A data-processing immediate: below ten in decimal, otherwise in two,
/// four or eight hexadecimal digits.
struct Immediate(u32);

impl Display for Immediate {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let value = self.0;
        let digits = match value {
            0..=9 => return write!(f, "{value}"),
            10..=0xFF => 2,
            0x100..=0xFFFF => 4,
            _ => 8,
        };
        write!(f, "&{value:0digits$X}")
    }
}

/// The remark an immediate has: the character it is, if printable, or its
/// value in decimal from ten to `most`.
const fn constant(value: u32, most: u32) -> Option<Remark> {
    match value {
        0x20..=0x7E | 0x80..=0xFF => Some(Remark::Character(value.to_le_bytes()[0])),
        10.. if value <= most => Some(Remark::Number(value)),
        _ => None,
    }
}

/// The most a data-processing immediate is told in decimal.
const MOST_TOLD: u32 = 0x1FFF;
/// The most a comparison's immediate is told in decimal.
const MOST_COMPARED: u32 = 0xFF;

/// An FPA operand: a register, or a constant as `#0.5` spells one.
struct FpaOperandText(FpaOperand);

impl Display for FpaOperandText {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self.0 {
            FpaOperand::Register(n) => write!(f, "F{n}"),
            FpaOperand::Constant(6) => f.write_str("#0.5"),
            FpaOperand::Constant(7) => f.write_str("#10"),
            FpaOperand::Constant(n) => write!(f, "#{n}"),
        }
    }
}

const fn precision_suffix(precision: Precision) -> &'static str {
    match precision {
        Precision::Single => "S",
        Precision::Double => "D",
        Precision::Extended => "E",
    }
}

const fn rounding_suffix(rounding: Rounding) -> &'static str {
    match rounding {
        Rounding::Nearest => "",
        Rounding::PlusInfinity => "P",
        Rounding::MinusInfinity => "M",
        Rounding::Zero => "Z",
    }
}

const fn format_suffix(format: Format) -> &'static str {
    match format {
        Format::Single => "S",
        Format::Double => "D",
        Format::Extended => "E",
        Format::Packed => "P",
    }
}

/// A coprocessor transfer's address: its offset in words written as bytes,
/// an unindexed transfer's option, or for an offset from the PC the address
/// it reaches, the PC being `pc`.
fn address(
    out: &mut Buffer,
    pc: u32,
    rn: Reg,
    up: bool,
    index: CoIndex,
    offset: u8,
) -> fmt::Result {
    let value = 4 * u32::from(offset);
    let bytes = Signed { up, value };
    match index {
        CoIndex::Offset if rn == Reg::PC => write!(out, "&{:08X}", reached(pc, up, value)),
        CoIndex::Offset => write!(out, "[{rn},#{bytes}]"),
        CoIndex::PreIndexed => write!(out, "[{rn},#{bytes}]!"),
        CoIndex::PostIndexed => write!(out, "[{rn}],#{bytes}"),
        CoIndex::Unindexed => write!(out, "[{rn}],{{{offset}}}"),
    }
}

/// The address an offset of `value`, up or down, reaches from `base`.
const fn reached(base: u32, up: bool, value: u32) -> u32 {
    if up {
        base.wrapping_add(value)
    } else {
        base.wrapping_sub(value)
    }
}

struct ShiftText(Shift);

impl Display for ShiftText {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self.0 {
            Shift::Lsl(0) => Ok(()),
            Shift::Lsl(n) => write!(f, ",LSL #{n}"),
            Shift::Lsr(n) => write!(f, ",LSR #{n}"),
            Shift::Asr(n) => write!(f, ",ASR #{n}"),
            Shift::Ror(n) => write!(f, ",ROR #{n}"),
            Shift::Rrx => f.write_str(",RRX"),
        }
    }
}

struct OperandText(Operand);

impl Display for OperandText {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self.0 {
            // A rotation other than the least is written as the encoding
            // gives it, its byte and its rotation.
            Operand::Immediate(immediate)
                if crate::instruction::Immediate::encode(immediate.value()) != Some(immediate) =>
            {
                write!(
                    f,
                    "#&{:02X},{}",
                    immediate.value,
                    2 * u32::from(immediate.rotation)
                )
            }
            Operand::Immediate(immediate) => write!(f, "#{}", Immediate(immediate.value())),
            Operand::Expanded(expanded) => write!(f, "#{}", Immediate(expanded.value())),
            Operand::Literal(value) => write!(f, "#{}", Immediate(u32::from(value))),
            Operand::Register { rm, shift } => write!(f, "{rm}{}", ShiftText(shift)),
            Operand::Shifted { rm, kind, rs } => write!(f, "{rm},{} {rs}", kind.name()),
        }
    }
}

impl OperandText {
    /// The remark the operand has: an immediate's constant, told in
    /// decimal up to `most`.
    fn remark(&self, most: u32) -> Option<Remark> {
        match self.0 {
            Operand::Immediate(immediate)
                if crate::instruction::Immediate::encode(immediate.value()) == Some(immediate) =>
            {
                constant(immediate.value(), most)
            }
            Operand::Expanded(expanded) => constant(expanded.value(), most),
            Operand::Literal(value) => constant(u32::from(value), most),
            _ => None,
        }
    }
}

/// A single transfer's address: `[Rn,#4]`, `[Rn,#4]!` or `[Rn],#4`, or for
/// an offset from the PC the address it reaches, the PC being `pc`.
struct Address {
    rn: Reg,
    up: bool,
    offset: Offset,
    index: Index,
    pc: u32,
}

impl Display for Address {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let offset = OffsetText {
            up: self.up,
            offset: self.offset,
        };
        match (self.index, self.offset) {
            (Index::Offset, Offset::Immediate(value)) if self.rn == Reg::PC => {
                write!(f, "&{:08X}", reached(self.pc, self.up, u32::from(value)))
            }
            (Index::Offset, _) => write!(f, "[{},{offset}]", self.rn),
            (Index::PreIndexed, _) => write!(f, "[{},{offset}]!", self.rn),
            (Index::PostIndexed, _) => write!(f, "[{}],{offset}", self.rn),
        }
    }
}

struct OffsetText {
    up: bool,
    offset: Offset,
}

impl Display for OffsetText {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self.offset {
            Offset::Immediate(value) => write!(
                f,
                "#{}",
                Signed {
                    up: self.up,
                    value: u32::from(value),
                }
            ),
            Offset::Register { rm, shift } => {
                let sign = if self.up { "" } else { "-" };
                write!(f, "{sign}{rm}{}", ShiftText(shift))
            }
        }
    }
}

fn half(top: bool) -> char {
    if top {
        'T'
    } else {
        'B'
    }
}

/// Splits a transfer's mnemonic at its suffix, which the condition precedes:
/// `LDR` and `B` for `LDRB`.
fn transfer_parts(name: &'static str) -> (&'static str, &'static str) {
    name.split_at_checked(3).unwrap_or((name, ""))
}

/// The CP15 register an access to `crn` names, as far as ARMv4 names them.
const fn cp15_register(crn: u8) -> Option<Register> {
    Some(match crn {
        0 => Register::Id,
        1 => Register::Control,
        2 => Register::TranslationTableBase,
        3 => Register::DomainAccessControl,
        5 => Register::FaultStatus,
        6 => Register::FaultAddress,
        7 => Register::CacheOperations,
        8 => Register::TlbOperations,
        _ => return None,
    })
}

/// A block transfer's suffix: always its addressing mode, never a stack
/// form, as Debugger 2.08 writes it whatever the base.
const fn block_suffix(mode: BlockMode) -> &'static str {
    match mode {
        BlockMode::IncrementAfter => "IA",
        BlockMode::IncrementBefore => "IB",
        BlockMode::DecrementAfter => "DA",
        BlockMode::DecrementBefore => "DB",
    }
}

fn barrier_option(option: u8) -> Option<&'static str> {
    Some(match option {
        15 => "SY",
        14 => "ST",
        13 => "LD",
        11 => "ISH",
        10 => "ISHST",
        9 => "ISHLD",
        7 => "NSH",
        6 => "NSHST",
        5 => "NSHLD",
        3 => "OSH",
        2 => "OSHST",
        1 => "OSHLD",
        _ => return None,
    })
}

/// Text built up in place: a mnemonic or its operands, neither of which is
/// ever longer than this.
struct Buffer {
    bytes: [u8; 64],
    len: usize,
    /// Whether a write ran past the bytes: only an instruction built with
    /// fields no encoding holds is that long.
    overflowed: bool,
}

impl Buffer {
    const fn new() -> Self {
        Self {
            bytes: [0; 64],
            len: 0,
            overflowed: false,
        }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }

    fn push(&mut self, part: &str) -> fmt::Result {
        self.write_str(part)
    }
}

impl fmt::Write for Buffer {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let end = self.len + s.len();
        match self.bytes.get_mut(self.len..end) {
            Some(slot) => {
                slot.copy_from_slice(s.as_bytes());
                self.len = end;
            }
            None => self.overflowed = true,
        }
        Ok(())
    }
}

/// The remarks an instruction's spelling makes, each of its own kind, in the
/// order Debugger 2.08 writes them.
#[derive(Default)]
pub(super) struct Remarks {
    pub(super) register: Option<Register>,
    pub(super) constant: Option<Remark>,
    pub(super) need: Option<Need>,
    pub(super) warning: Option<Warning>,
    /// The instruction spelt in the text's place, which its warnings are of.
    pub(super) spelt: Option<Instruction>,
}

impl Remarks {
    fn listed(&self) -> [Option<Remark>; MOST_REMARKS] {
        let mut listed = [None; MOST_REMARKS];
        let all = [
            self.register.map(Remark::Register),
            self.constant,
            self.need.map(Remark::Needs),
            self.warning.map(Remark::Warning),
        ];
        for (slot, remark) in listed.iter_mut().zip(all.into_iter().flatten()) {
            *slot = Some(remark);
        }
        listed
    }
}

/// What a row of `since` needs, as Debugger 2.08 says it: nothing for what
/// ARMv4T and the FPA have, and nothing for what it judges per form.
pub(crate) const fn need_of(since: Feature) -> Option<Need> {
    match since {
        Feature::V5 => Some(Need::V5),
        Feature::V5TE => Some(Need::V5te),
        Feature::V6 => Some(Need::V6),
        Feature::V6K | Feature::Security => Some(Need::V6k),
        Feature::V6T2 => Some(Need::V6t2),
        Feature::V7 | Feature::Divide => Some(Need::V7),
        Feature::Mp => Some(Need::V7mp),
        Feature::Virtualization => Some(Need::V7ve),
        Feature::V8 | Feature::Crc32 | Feature::FpV8 => Some(Need::V8),
        Feature::Pan => Some(Need::V8_1),
        _ => None,
    }
}

impl Text {
    /// The line Debugger 2.08 lists the instruction as: decoded by a row of
    /// `since`, its should-be bits as they should be where `canonical`, a
    /// SWI named by `names`. A core instruction whose should-be bits are not
    /// is undefined.
    #[must_use]
    pub(crate) fn listing(
        &self,
        since: Feature,
        canonical: bool,
        names: &mut dyn SwiNames,
    ) -> Listing {
        let text = Self {
            reading: Reading::Debugger,
            ..*self
        };
        text.line(need_of(since), canonical, names)
    }

    /// The line the instruction is listed as read as a processor with `isa`
    /// executes it, a SWI named by `names`: spelt whatever its should-be
    /// bits hold, warned of exactly where the architecture leaves its effect
    /// unpredictable, which is where it is not `defined`, and what it needs
    /// unsaid, as the processor has it.
    #[must_use]
    pub(crate) fn executed(&self, isa: Isa, defined: bool, names: &mut dyn SwiNames) -> Listing {
        let text = Self {
            reading: Reading::Processor(isa),
            ..*self
        };
        text.line(None, defined, names)
    }

    /// The line read as the text's reading reads it, needing `need`.
    fn line(&self, need: Option<Need>, canonical: bool, names: &mut dyn SwiNames) -> Listing {
        let op = self.instruction.op;
        let processor = matches!(self.reading, Reading::Processor(_));
        // Debugger 2.08 calls a permanently undefined encoding undefined, and
        // a core instruction whose should-be bits are not.
        let undefined = matches!(
            op,
            Op::Call {
                op: CallOp::Udf,
                ..
            }
        ) || (!canonical && !matches!(op, Op::SimdFp(_)));
        if undefined && !processor {
            return Listing::Phrase(Phrase::Undefined);
        }
        let mut text = Spelt::new();
        let mut remarks = Remarks {
            need,
            ..Remarks::default()
        };
        if let Err(fmt::Error) = self.spell(&mut text, names, &mut remarks) {
            return Listing::Phrase(Phrase::Undefined);
        }
        if processor {
            // Debugger 2.08's warnings are its own era's rules; the
            // processor's decode decided whether the effect is defined.
            remarks.need = None;
            remarks.warning = (!canonical).then_some(Warning::Unpredictable);
        } else {
            let spelt = remarks.spelt.unwrap_or(self.instruction);
            if self.set == Set::A32 {
                remarks.warning = warning::warning(&spelt, self.address);
            }
            if let (Op::SimdFp(op), None) = (spelt.op, remarks.need) {
                remarks.need = Some(simdfp::need(&op));
            }
            // A warning stands in for what an integer instruction needs.
            if remarks.warning.is_some() && !matches!(spelt.op, Op::SimdFp(_)) {
                remarks.need = None;
            }
        }
        Listing::Instruction {
            text,
            remarks: remarks.listed(),
            gap: if matches!(op, Op::SimdFp(_)) {
                SIMDFP_GAP
            } else {
                CORE_GAP
            },
        }
    }

    /// Writes an FPA form its syntax cannot spell as the coprocessor
    /// operation its word is on the reading's core, as Debugger 2.08 lists
    /// it, read as the text's reading reads that operation; none where the
    /// word is no such operation.
    fn generic(
        &self,
        c: &str,
        written: (&mut Buffer, &mut Buffer),
        names: &mut dyn SwiNames,
        remarks: &mut Remarks,
    ) -> Option<fmt::Result> {
        let isa = match self.reading {
            Reading::Debugger => LISTED,
            Reading::Processor(isa) => isa,
        };
        let word = match self.word {
            Some(word) => word,
            None => a32::encode(&self.instruction).ok()?,
        };
        let (since, generic) = a32::generic(word, isa)?;
        if self.reading == Reading::Debugger {
            remarks.need = need_of(since);
        }
        remarks.spelt = Some(generic);
        let text = Self {
            instruction: generic,
            ..*self
        };
        Some(text.form(generic.op, c, written, names, remarks))
    }

    /// The PC as the instruction reads it.
    const fn pc(&self) -> u32 {
        self.address.wrapping_add(match self.set {
            Set::A32 => 8,
            Set::T32 => 4,
        })
    }

    /// The PC a load from it reads relative to: in Thumb, word-aligned.
    const fn literal_pc(&self) -> u32 {
        match self.set {
            Set::A32 => self.pc(),
            Set::T32 => self.pc() & !3,
        }
    }
}

/// The instruction's own text, as a processor executes it.
impl Display for Text {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut text = Spelt::new();
        let executed = Self {
            reading: Reading::Processor(Isa::ALL),
            ..*self
        };
        match executed.spell(&mut text, &mut SwiNumbers, &mut Remarks::default()) {
            Ok(()) => f.write_str(text.as_str()),
            Err(fmt::Error) => f.write_str("(unrepresentable)"),
        }
    }
}

impl Text {
    /// Writes the instruction's text to `f`, a SWI named by `names`, its
    /// remarks to `remarks`; an error where no text spells it.
    #[allow(clippy::too_many_lines)] // One arm per form, each its own syntax.
    fn spell(
        &self,
        f: &mut dyn Write,
        names: &mut dyn SwiNames,
        remarks: &mut Remarks,
    ) -> fmt::Result {
        let Instruction { cond, op } = self.instruction;
        let c = cond.suffix();
        let c = if self.set == Set::A32 && cond == Condition::Nv && a32::unconditional(op.kind()) {
            ""
        } else {
            c
        };
        let mut m = Buffer::new();
        let mut operands = Buffer::new();
        let thumb_form = match self.narrow {
            Some(form) => self.thumb_form(form, &mut m, &mut operands, remarks)?,
            None => false,
        };
        if !thumb_form {
            self.form(op, c, (&mut m, &mut operands), names, remarks)?;
        }
        if m.overflowed || operands.overflowed {
            return Err(fmt::Error);
        }
        let mnemonic = m.as_str();
        let text = operands.as_str();
        if text.is_empty() {
            f.write_str(mnemonic)
        } else {
            columned(f, mnemonic, format_args!("{text}"))
        }
    }

    /// Writes `op`'s mnemonic, under the condition suffix `c`, and its
    /// operands, as Debugger 2.08 spells every form.
    #[allow(clippy::too_many_lines)] // One arm per form, each its own syntax.
    fn form(
        &self,
        op: Op,
        c: &str,
        (m, operands): (&mut Buffer, &mut Buffer),
        names: &mut dyn SwiNames,
        remarks: &mut Remarks,
    ) -> fmt::Result {
        let coprocessor = match op {
            Op::Coprocessor { cp, .. }
            | Op::CoprocessorRegister { cp, .. }
            | Op::CoprocessorRegisters { cp, .. }
            | Op::CoprocessorTransfer { cp, .. } => Some(cp),
            _ => None,
        };
        let debugger = self.reading == Reading::Debugger;
        // Debugger 2.08 leaves coprocessor 0's conditional space undefined.
        if debugger
            && self.set == Set::A32
            && coprocessor == Some(0)
            && self.instruction.cond != Condition::Nv
        {
            return Err(fmt::Error);
        }
        if !fpa_spelt(&op) {
            if let Some(spelt) = self.generic(c, (m, operands), names, remarks) {
                return spelt;
            }
            if debugger {
                return Err(fmt::Error);
            }
        }
        match op {
            Op::SimdFp(op) => simdfp::write(&op, c, self.literal_pc(), m, operands)?,
            Op::Data {
                op,
                s,
                rd,
                rn,
                operand,
            } => {
                let offset = match (op, operand) {
                    (DataOp::Add | DataOp::Sub, Operand::Immediate(immediate))
                        if rn == Reg::PC
                            && !s
                            && crate::instruction::Immediate::encode(immediate.value())
                                == Some(immediate) =>
                    {
                        Some((op == DataOp::Add, immediate.value()))
                    }
                    (DataOp::Add | DataOp::Sub, Operand::Literal(value)) if rn == Reg::PC && !s => {
                        Some((op == DataOp::Add, u32::from(value)))
                    }
                    _ => None,
                };
                if let Some((up, value)) = offset {
                    m.push("ADR")?;
                    m.push(c)?;
                    write!(
                        operands,
                        "{rd},&{:08X}",
                        reached(self.literal_pc(), up, value)
                    )?;
                } else {
                    m.push(op.name())?;
                    m.push(c)?;
                    m.push(if s { "S" } else { "" })?;
                    write!(operands, "{rd},{rn},{}", OperandText(operand))?;
                    remarks.constant = OperandText(operand).remark(MOST_TOLD);
                }
            }
            Op::Compare {
                op,
                rd,
                rn,
                operand,
            } => {
                // Rd should be nought, or R15 for a 26-bit flags write:
                // Debugger 2.08 calls any other undefined.
                if debugger && self.set == Set::A32 && rd.number() != 0 && rd != Reg::PC {
                    return Err(fmt::Error);
                }
                m.push(op.name())?;
                m.push(c)?;
                m.push(if rd == Reg::PC { "P" } else { "" })?;
                write!(operands, "{rn},{}", OperandText(operand))?;
                remarks.constant = OperandText(operand).remark(MOST_COMPARED);
            }
            Op::Move { op, s, rd, operand } => {
                m.push(op.name())?;
                m.push(c)?;
                m.push(if s { "S" } else { "" })?;
                write!(operands, "{rd},{}", OperandText(operand))?;
                remarks.constant = OperandText(operand).remark(MOST_TOLD);
            }
            Op::Wide { op, rd, value } => {
                m.push(op.name())?;
                m.push(c)?;
                write!(operands, "{rd},#&{value:04X}")?;
            }
            Op::Multiply {
                op,
                s,
                x,
                y,
                rd,
                rn,
                rm,
                ra,
            } => {
                // SMMLS has no accumulator-less form for R15 to stand for.
                if debugger && op == MultiplyOp::Smmls && ra == Some(Reg::PC) {
                    return Err(fmt::Error);
                }
                m.push(op.name())?;
                match op {
                    MultiplyOp::Smla | MultiplyOp::Smul => write!(m, "{}{}", half(x), half(y))?,
                    MultiplyOp::Smlaw | MultiplyOp::Smulw => {
                        m.push(if y { "T" } else { "B" })?;
                    }
                    MultiplyOp::Smlad
                    | MultiplyOp::Smuad
                    | MultiplyOp::Smlsd
                    | MultiplyOp::Smusd => {
                        m.push(if x { "X" } else { "" })?;
                    }
                    MultiplyOp::Smmla | MultiplyOp::Smmul | MultiplyOp::Smmls => {
                        m.push(if x { "R" } else { "" })?;
                    }
                    _ => {}
                }
                m.push(c)?;
                m.push(if s { "S" } else { "" })?;
                write!(operands, "{rd},{rn},{rm}")?;
                if let Some(ra) = ra {
                    write!(operands, ",{ra}")?;
                }
            }
            Op::MultiplyLong {
                op,
                s,
                x,
                y,
                lo,
                hi,
                rn,
                rm,
            } => {
                m.push(op.name())?;
                match op {
                    LongOp::SmlalHalves => write!(m, "{}{}", half(x), half(y))?,
                    LongOp::Smlald | LongOp::Smlsld => m.push(if x { "X" } else { "" })?,
                    _ => {}
                }
                m.push(c)?;
                m.push(if s { "S" } else { "" })?;
                write!(operands, "{lo},{hi},{rn},{rm}")?;
            }
            Op::Parallel {
                prefix,
                lanes,
                rd,
                rn,
                rm,
            } => {
                m.push(prefix.name())?;
                m.push(lanes.name())?;
                m.push(c)?;
                write!(operands, "{rd},{rn},{rm}")?;
            }
            Op::Arithmetic { op, rd, rn, rm } => {
                m.push(op.name())?;
                // A checksum's condition goes unsaid: it is warned of.
                if !op.checksum() {
                    m.push(c)?;
                }
                match op {
                    ArithmeticOp::Qadd
                    | ArithmeticOp::Qsub
                    | ArithmeticOp::Qdadd
                    | ArithmeticOp::Qdsub => write!(operands, "{rd},{rm},{rn}")?,
                    _ => write!(operands, "{rd},{rn},{rm}")?,
                }
            }
            Op::Unary { op, rd, rm } => {
                m.push(op.name())?;
                m.push(c)?;
                write!(operands, "{rd},{rm}")?;
            }
            Op::Saturate {
                op,
                rd,
                saturate,
                rn,
                shift,
            } => {
                m.push(op.name())?;
                m.push(c)?;
                let position = match op {
                    SaturateOp::Ssat | SaturateOp::Ssat16 => u32::from(saturate) + 1,
                    SaturateOp::Usat | SaturateOp::Usat16 => u32::from(saturate),
                };
                write!(operands, "{rd},#{position},{rn}{}", ShiftText(shift))?;
            }
            Op::Extend {
                op,
                rd,
                rn,
                rm,
                rotation,
            } => {
                m.push(op.name())?;
                m.push(c)?;
                write!(operands, "{rd},")?;
                if let Some(rn) = rn {
                    write!(operands, "{rn},")?;
                }
                write!(operands, "{rm}")?;
                if rotation != 0 {
                    write!(operands, ",ROR #{}", 8 * u32::from(rotation))?;
                }
            }
            Op::Pack {
                op,
                rd,
                rn,
                rm,
                shift,
            } => {
                m.push(op.name())?;
                m.push(c)?;
                write!(operands, "{rd},{rn},{rm}{}", ShiftText(shift))?;
            }
            Op::Bitfield {
                op,
                rd,
                rn,
                lsb,
                top,
            } => {
                m.push(op.name())?;
                m.push(c)?;
                let width = match op {
                    BitfieldOp::Sbfx | BitfieldOp::Ubfx => i32::from(top) + 1,
                    BitfieldOp::Bfi | BitfieldOp::Bfc => i32::from(top) - i32::from(lsb) + 1,
                };
                write!(operands, "{rd},")?;
                if let Some(rn) = rn {
                    write!(operands, "{rn},")?;
                }
                write!(operands, "#{lsb},#{width}")?;
            }
            Op::Status { spsr, rd } => {
                m.push("MRS")?;
                m.push(c)?;
                write!(operands, "{rd},{}", if spsr { "SPSR" } else { "CPSR" })?;
            }
            Op::StatusWrite {
                spsr,
                fields,
                source,
            } => {
                m.push("MSR")?;
                m.push(c)?;
                write!(operands, "{}_", if spsr { "SPSR" } else { "CPSR" })?;
                for (bit, name) in [(1, 'c'), (2, 'x'), (4, 's'), (8, 'f')] {
                    if fields & bit != 0 {
                        operands.write_char(name)?;
                    }
                }
                match source {
                    Source::Immediate(immediate) => {
                        write!(operands, ",#{}", Immediate(immediate.value()))?;
                        remarks.constant = constant(immediate.value(), MOST_TOLD);
                    }
                    Source::Register(rm) => write!(operands, ",{rm}")?,
                }
            }
            Op::Branch { op, offset } => {
                m.push(op.name())?;
                m.push(c)?;
                let pc = if self.set == Set::T32 && op == BranchOp::Blx {
                    self.pc() & !3
                } else {
                    self.pc()
                };
                write!(operands, "&{:08X}", pc.wrapping_add_signed(offset))?;
            }
            Op::CompareBranch {
                nonzero,
                rn,
                offset,
            } => {
                m.push(if nonzero { "CBNZ" } else { "CBZ" })?;
                write!(operands, "{rn},&{:08X}", self.pc().wrapping_add(offset))?;
            }
            Op::IfThen { firstcond, mask } => {
                m.push("IT")?;
                // Each instruction after the first takes the next mask bit
                // down: then when it matches the condition's low bit.
                let length = 4 - u32::from(mask & 15).trailing_zeros().min(3);
                for bit in (4 - length..3).rev() {
                    let then = u32::from(mask >> (bit + 1)) & 1 == firstcond.bits() & 1;
                    m.push(if then { "T" } else { "E" })?;
                }
                operands.write_str(match firstcond {
                    Condition::Al => "AL",
                    other => other.suffix(),
                })?;
            }
            Op::TableBranch { half, rn, rm } => {
                m.push(if half { "TBH" } else { "TBB" })?;
                write!(operands, "[{rn},{rm}{}]", if half { ",LSL #1" } else { "" })?;
            }
            Op::Exchange { op, rm } => {
                m.push(op.name())?;
                m.push(c)?;
                write!(operands, "{rm}")?;
            }
            Op::Call { op, value } => {
                // SMC under the name the Security Extensions first gave it.
                m.push(if op == CallOp::Smc { "SMI" } else { op.name() })?;
                m.push(c)?;
                let narrow = self.set == Set::T32;
                match op {
                    CallOp::Swi => match swi_name(names, value) {
                        Some(name) => operands.push(name.as_str())?,
                        None if narrow => write!(operands, "&{value:02X}")?,
                        None => write!(operands, "&{value:06X}")?,
                    },
                    CallOp::Bkpt if narrow => write!(operands, "&{value:02X}")?,
                    CallOp::Bkpt | CallOp::Hvc => write!(operands, "&{value:04X}")?,
                    CallOp::Smc => write!(operands, "{value}")?,
                    // Only in a processor's listing: Debugger 2.08 calls it
                    // undefined.
                    CallOp::Udf => write!(operands, "#{}", Immediate(value))?,
                }
            }
            // A hint ARMv8 does not define is listed as the NOP it executes as.
            Op::Hint { op, .. } if !hint_known(op) => {
                m.push("NOP")?;
                m.push(c)?;
            }
            Op::Hint { op, value } => {
                m.push(op.name())?;
                m.push(c)?;
                match op {
                    HintOp::Dbg => write!(operands, "{value}")?,
                    // CSDB is laid out as one with operands that has none,
                    // and needs nothing Debugger 2.08 says.
                    HintOp::Csdb => {
                        remarks.need = None;
                        let shown = m.as_str().len();
                        for _ in shown..MNEMONIC_WIDTH {
                            m.push(" ")?;
                        }
                    }
                    _ => {}
                }
            }
            Op::Barrier { op, option } => {
                m.push(op.name())?;
                remarks.need = Some(match op {
                    BarrierOp::Ssbb | BarrierOp::Pssbb => Need::V8_4,
                    _ if option & 3 == 1 => Need::V8,
                    _ => Need::V7,
                });
                if !matches!(op, BarrierOp::Ssbb | BarrierOp::Pssbb) {
                    // A reserved option is named as the one it is taken for.
                    let taken = if option.trailing_zeros() >= 2 {
                        option | 3
                    } else {
                        option
                    };
                    match barrier_option(taken) {
                        Some(name) => operands.write_str(name)?,
                        None => write!(operands, "#{option}")?,
                    }
                }
            }
            Op::ClearExclusive => m.push("CLREX")?,
            Op::ExceptionReturn => {
                m.push("ERET")?;
                m.push(c)?;
            }
            Op::Transfer {
                op,
                rt,
                rn,
                up,
                offset,
                index,
            } => {
                let (base, suffix) = transfer_parts(op.name());
                m.push(base)?;
                m.push(c)?;
                m.push(suffix)?;
                let pc = self.literal_pc();
                write!(
                    operands,
                    "{rt},{}",
                    Address {
                        rn,
                        up,
                        offset,
                        index,
                        pc,
                    }
                )?;
            }
            Op::Dual {
                op,
                rt,
                rt2,
                rn,
                up,
                offset,
                index,
            } => {
                // In A32 the second register is the first's pair, which
                // Debugger 2.08 leaves unsaid; an odd first register, or an
                // offset from the PC's register, it calls undefined. T32's
                // second register is any.
                let pc_offset = matches!(offset, Offset::Register { rm, .. } if rm == Reg::PC);
                if debugger && self.set == Set::A32 && (rt.number() & 1 != 0 || pc_offset) {
                    return Err(fmt::Error);
                }
                let (base, suffix) = transfer_parts(op.name());
                m.push(base)?;
                m.push(c)?;
                m.push(suffix)?;
                write!(operands, "{rt},")?;
                if self.set == Set::T32 {
                    write!(operands, "{rt2},")?;
                }
                let pc = self.literal_pc();
                write!(
                    operands,
                    "{}",
                    Address {
                        rn,
                        up,
                        offset,
                        index,
                        pc,
                    }
                )?;
            }
            Op::Preload { op, rn, up, offset } => {
                m.push(op.name())?;
                let pc = self.literal_pc();
                write!(
                    operands,
                    "{}",
                    Address {
                        rn,
                        up,
                        offset,
                        index: Index::Offset,
                        pc,
                    }
                )?;
            }
            Op::Block {
                op,
                rn,
                mode,
                writeback,
                user,
                list,
            } => {
                m.push(op.name())?;
                m.push(c)?;
                m.push(block_suffix(mode))?;
                write!(
                    operands,
                    "{rn}{},{list}{}",
                    if writeback { "!" } else { "" },
                    if user { "^" } else { "" }
                )?;
            }
            Op::Swap { op, rt, rt2, rn } => {
                m.push("SWP")?;
                m.push(c)?;
                m.push(if op == SwapOp::Swpb { "B" } else { "" })?;
                write!(operands, "{rt},{rt2},[{rn}]")?;
            }
            Op::Exclusive {
                op,
                rd,
                rt,
                rt2,
                rn,
                offset,
            } => {
                // An acquire or release of a byte or halfword puts its
                // condition before its size, as older transfers do.
                match op {
                    ExclusiveOp::Ldab
                    | ExclusiveOp::Ldah
                    | ExclusiveOp::Stlb
                    | ExclusiveOp::Stlh => {
                        let (base, size) = op.name().split_at(3);
                        m.push(base)?;
                        m.push(c)?;
                        m.push(size)?;
                    }
                    _ => {
                        m.push(op.name())?;
                        m.push(c)?;
                    }
                }
                if let Some(rd) = rd {
                    write!(operands, "{rd},")?;
                }
                write!(operands, "{rt},")?;
                if let Some(rt2) = rt2 {
                    write!(operands, "{rt2},")?;
                }
                if offset == 0 {
                    write!(operands, "[{rn}]")?;
                } else {
                    write!(operands, "[{rn},#{}]", Number(u32::from(offset)))?;
                }
            }
            Op::ChangeState {
                imod,
                change_mode,
                interrupts,
                mode,
            } => {
                m.push(match imod {
                    2 => "CPSIE",
                    3 => "CPSID",
                    _ => "CPS",
                })?;
                if imod & 2 != 0 {
                    for (bit, name) in [(4, 'a'), (2, 'i'), (1, 'f')] {
                        if interrupts & bit != 0 {
                            operands.write_char(name)?;
                        }
                    }
                    if change_mode {
                        operands.write_char(',')?;
                    }
                }
                // Without flags the mode is written alone, whatever M says;
                // after flags it follows a `#`.
                if imod & 2 == 0 {
                    write!(operands, "{mode}")?;
                } else if change_mode {
                    write!(operands, "#{mode}")?;
                }
            }
            Op::SetEndian { big } => {
                m.push("SETEND")?;
                operands.write_str(if big { "BE" } else { "LE" })?;
            }
            Op::SetPan { on } => {
                m.push("SETPAN")?;
                write!(operands, "#{}", u8::from(on))?;
            }
            Op::SaveState {
                mode,
                writeback,
                bank,
            } => {
                m.push("SRS")?;
                m.push(block_suffix(mode))?;
                let back = if writeback { "!" } else { "" };
                write!(operands, "R13{back},#{bank}")?;
            }
            Op::ReturnFromException {
                rn,
                mode,
                writeback,
            } => {
                m.push("RFE")?;
                m.push(block_suffix(mode))?;
                write!(operands, "{rn}{}", if writeback { "!" } else { "" })?;
            }
            Op::Coprocessor {
                op,
                cp,
                opc1,
                crd,
                crn,
                crm,
                opc2,
            } => {
                m.push(op.name())?;
                m.push(c)?;
                write!(operands, "CP{cp},{opc1},C{crd},C{crn},C{crm}")?;
                if opc2 != 0 {
                    write!(operands, ",{opc2}")?;
                }
            }
            Op::CoprocessorRegister {
                op,
                cp,
                opc1,
                rt,
                crn,
                crm,
                opc2,
            } => {
                // The FPA's control register, which only FPA hardware has;
                // MCR2 and MRC2 are no FPA instructions.
                let fpa = match op {
                    CoRegisterOp::Mcr => Some("WFC"),
                    CoRegisterOp::Mrc => Some("RFC"),
                    CoRegisterOp::Mcr2 | CoRegisterOp::Mrc2 => None,
                };
                if let Some(name) =
                    fpa.filter(|_| cp == 1 && opc1 == 2 && crn == 0 && crm == 0 && opc2 == 0)
                {
                    m.push(name)?;
                    m.push(c)?;
                    write!(operands, "{rt}")?;
                    return Ok(());
                }
                m.push(op.name())?;
                m.push(c)?;
                write!(operands, "CP{cp},{opc1},{rt},C{crn},C{crm}")?;
                if opc2 != 0 {
                    write!(operands, ",{opc2}")?;
                }
                if cp == 15 {
                    remarks.register = cp15_register(crn);
                }
            }
            Op::CoprocessorRegisters {
                op,
                cp,
                opc1,
                rt,
                rt2,
                crm,
            } => {
                m.push(op.name())?;
                m.push(c)?;
                write!(operands, "CP{cp},{opc1},{rt},{rt2},C{crm}")?;
            }
            Op::FpaDyadic {
                op,
                precision,
                rounding,
                fd,
                fn_,
                fm,
            } => {
                m.push(op.name())?;
                m.push(c)?;
                m.push(precision_suffix(precision))?;
                m.push(rounding_suffix(rounding))?;
                write!(operands, "F{fd},F{fn_},{}", FpaOperandText(fm))?;
            }
            Op::FpaMonadic {
                op,
                precision,
                rounding,
                fd,
                fm,
            } => {
                m.push(op.name())?;
                m.push(c)?;
                m.push(precision_suffix(precision))?;
                m.push(rounding_suffix(rounding))?;
                write!(operands, "F{fd},{}", FpaOperandText(fm))?;
            }
            Op::FpaRegister {
                op,
                precision,
                rounding,
                fn_,
                fm,
                rd,
            } => {
                m.push(op.name())?;
                m.push(c)?;
                match op {
                    FpaRegisterOp::Flt => {
                        m.push(precision_suffix(precision))?;
                        m.push(rounding_suffix(rounding))?;
                        write!(operands, "F{fn_},{rd}")?;
                    }
                    FpaRegisterOp::Fix => {
                        m.push(rounding_suffix(rounding))?;
                        write!(operands, "{rd},{}", FpaOperandText(fm))?;
                    }
                    FpaRegisterOp::Wfs | FpaRegisterOp::Rfs => write!(operands, "{rd}")?,
                }
            }
            Op::FpaCompare { op, fn_, fm, .. } => {
                m.push(op.name())?;
                m.push(c)?;
                write!(operands, "F{fn_},{}", FpaOperandText(fm))?;
            }
            Op::FpaTransfer {
                op,
                format,
                fd,
                rn,
                up,
                index,
                offset,
            } => {
                m.push(op.name())?;
                m.push(c)?;
                m.push(format_suffix(format))?;
                write!(operands, "F{fd},")?;
                address(operands, self.literal_pc(), rn, up, index, offset)?;
            }
            Op::FpaMultiple {
                op,
                fd,
                count,
                rn,
                up,
                index,
                offset,
            } => {
                m.push(op.name())?;
                m.push(c)?;
                write!(operands, "F{fd},{count},")?;
                address(operands, self.literal_pc(), rn, up, index, offset)?;
            }
            Op::CoprocessorTransfer {
                op,
                cp,
                crd,
                rn,
                long,
                up,
                index,
                offset,
            } => {
                m.push(op.name())?;
                m.push(c)?;
                m.push(if long { "L" } else { "" })?;
                write!(operands, "CP{cp},C{crd},")?;
                address(operands, self.literal_pc(), rn, up, index, offset)?;
            }
        }
        Ok(())
    }
}

/// SWI `number`'s name as `names` spells it, where it leaves the line room;
/// none otherwise, so that its number stands in its place.
fn swi_name(names: &mut dyn SwiNames, number: u32) -> Option<Buffer> {
    let mut name = Buffer::new();
    let spelt = names.write_name(number, &mut name).unwrap_or(false);
    (spelt && !name.overflowed && MNEMONIC_WIDTH + name.len <= Spelt::LONGEST).then_some(name)
}

/// Whether a hint is one the architecture allocates: an unallocated one
/// executes as a `NOP`.
pub(super) const fn hint_known(op: HintOp) -> bool {
    !matches!(op, HintOp::Hint)
}

impl Text {
    /// Writes the 16-bit Thumb instruction, of ARMv5T's format `form`, as
    /// that format's syntax spells what it decoded to, answering whether it
    /// spelt it.
    fn thumb_form(
        &self,
        form: Narrow,
        m: &mut Buffer,
        operands: &mut Buffer,
        remarks: &mut Remarks,
    ) -> Result<bool, fmt::Error> {
        match (form, self.instruction.op) {
            (
                Narrow::ShiftImmediate,
                Op::Move {
                    rd,
                    operand: Operand::Register { rm, shift },
                    ..
                },
            ) => {
                let (name, amount) = match shift {
                    Shift::Lsl(amount) => ("LSL", amount),
                    Shift::Lsr(amount) => ("LSR", amount),
                    Shift::Asr(amount) => ("ASR", amount),
                    Shift::Ror(_) | Shift::Rrx => return Ok(false),
                };
                m.push(name)?;
                write!(operands, "{rd},{rm},#{amount}")?;
            }
            (
                Narrow::Three,
                Op::Data {
                    op,
                    rd,
                    rn,
                    operand,
                    ..
                },
            ) => {
                m.push(op.name())?;
                match operand {
                    Operand::Register { rm, .. } => write!(operands, "{rd},{rn},{rm}")?,
                    Operand::Literal(value) => write!(operands, "{rd},{rn},#{value}")?,
                    _ => return Ok(false),
                }
            }
            (Narrow::Immediate8, op) => {
                let Some((name, rd, value)) = immediate8(op) else {
                    return Ok(false);
                };
                m.push(name)?;
                write!(operands, "{rd},#{}", Immediate(u32::from(value)))?;
                remarks.constant = constant(u32::from(value), MOST_TOLD);
            }
            (Narrow::Alu | Narrow::High, op) => {
                let Some((name, rd, rm)) = two_registers(op) else {
                    return Ok(false);
                };
                m.push(name)?;
                write!(operands, "{rd},{rm}")?;
            }
            (Narrow::Multiple, Op::Block { op, rn, list, .. }) => {
                m.push(op.name())?;
                m.push(block_suffix(BlockMode::IncrementAfter))?;
                write!(operands, "{rn}!,{list}")?;
            }
            (Narrow::Stack, Op::Block { op, list, .. }) => {
                m.push(match op {
                    BlockOp::Stm => "PUSH",
                    BlockOp::Ldm => "POP",
                })?;
                write!(operands, "{list}")?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

/// The mnemonic, register and value a one-register immediate format spells
/// `op` by: `ADD Rd,#n`.
fn immediate8(op: Op) -> Option<(&'static str, Reg, u16)> {
    match op {
        Op::Move {
            op,
            rd,
            operand: Operand::Literal(value),
            ..
        } => Some((op.name(), rd, value)),
        Op::Compare {
            op,
            rn,
            operand: Operand::Literal(value),
            ..
        } => Some((op.name(), rn, value)),
        Op::Data {
            op,
            rd,
            operand: Operand::Literal(value),
            ..
        } => Some((op.name(), rd, value)),
        _ => None,
    }
}

/// The mnemonic and the two registers ARMv5T's two-register formats spell
/// `op` by: `AND Rd,Rm`, `LSL Rd,Rs`, `NEG Rd,Rm`, `MUL Rd,Rm`, `CMP Rn,Rm`.
pub(crate) fn two_registers(op: Op) -> Option<(&'static str, Reg, Reg)> {
    match op {
        Op::Data {
            op: DataOp::Rsb,
            rd,
            rn,
            ..
        } => Some(("NEG", rd, rn)),
        Op::Data {
            op,
            rd,
            operand: Operand::Register { rm, .. },
            ..
        } => Some((op.name(), rd, rm)),
        Op::Move {
            op: MoveOp::Mov,
            rd,
            operand: Operand::Shifted { kind, rs, .. },
            ..
        } => Some((kind.name(), rd, rs)),
        Op::Move {
            op,
            rd,
            operand: Operand::Register { rm, .. },
            ..
        } => Some((op.name(), rd, rm)),
        Op::Compare {
            op,
            rn,
            operand: Operand::Register { rm, .. },
            ..
        } => Some((op.name(), rn, rm)),
        Op::Multiply { op, rd, rn, .. } => Some((op.name(), rd, rn)),
        _ => None,
    }
}

/// Whether an FPA form has a spelling of its own: a comparison writing a
/// register other than R15's flags, or naming a precision it does not
/// read, has none, nor has an unindexed transfer.
pub(crate) const fn fpa_spelt(op: &Op) -> bool {
    match *op {
        Op::FpaCompare { rd, precision, .. } => {
            rd.number() == 15 && matches!(precision, Precision::Single)
        }
        Op::FpaTransfer { index, .. } | Op::FpaMultiple { index, .. } => {
            !matches!(index, CoIndex::Unindexed)
        }
        _ => true,
    }
}

/// The line Debugger 2.08 lists a `VMRS` (`read`) or `VMSR` under `cond`
/// of special register `register`, which no unit has or may write, to or
/// from `rt` as.
pub(crate) fn unknown_system(
    cond: Condition,
    read: bool,
    register: u8,
    rt: Reg,
) -> Option<Listing> {
    let mut mnemonic = Buffer::new();
    let mut text = Spelt::new();
    let suffix = cond.suffix();
    if read {
        write!(mnemonic, "VMRS{suffix}").ok()?;
        columned(
            &mut text,
            mnemonic.as_str(),
            format_args!("{rt},c{register}"),
        )
        .ok()?;
    } else {
        write!(mnemonic, "VMSR{suffix}").ok()?;
        columned(
            &mut text,
            mnemonic.as_str(),
            format_args!("c{register},{rt}"),
        )
        .ok()?;
    }
    Some(Listing::Instruction {
        text,
        remarks: [
            Some(Remark::Needs(Need::VfpOrAsimd)),
            Some(Remark::Warning(Warning::BadSpecialRegister)),
            None,
        ],
        gap: SIMDFP_GAP,
    })
}
