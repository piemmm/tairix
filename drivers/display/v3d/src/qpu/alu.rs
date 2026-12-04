//! ALU instructions: each slot's operation, operands and destination placed
//! in its fields, and the instruction around them.

use super::field::{
    Field, ADD_A, ADD_B, COND, MA, MM, MUL_A, MUL_B, OP_ADD, OP_MUL, RADDR_A, RADDR_B, SIG,
    WADDR_A, WADDR_M,
};
use super::op::{Form, Operation, Order, Writes};
use super::{
    AddOp, CondField, Dest, Input, Magic, MulOp, Mux, Pack, ReadB, Refusal, Reg, Signals, SmallImm,
    Unit, Unpack,
};

/// One ALU's operation, its destination and its operands.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Slot<Op> {
    /// The operation.
    pub op: Op,
    /// Where its result goes, for an operation with one.
    pub dest: Option<Dest>,
    /// How a float result is written, for an operation that packs.
    pub pack: Pack,
    /// The first operand, for an operation reading one.
    pub a: Option<Input>,
    /// The second operand, for an operation reading two.
    pub b: Option<Input>,
}

impl Slot<AddOp> {
    /// The add ALU doing nothing.
    pub const NOP: Self = Self {
        op: AddOp::Nop,
        dest: None,
        pack: Pack::None,
        a: None,
        b: None,
    };
}

impl Slot<MulOp> {
    /// The multiply ALU doing nothing.
    pub const NOP: Self = Self {
        op: MulOp::Nop,
        dest: None,
        pack: Pack::None,
        a: None,
        b: None,
    };
}

impl<Op> Slot<Op> {
    /// Whether an operand is read through `mux`.
    fn reads(&self, mux: Mux) -> bool {
        [self.a, self.b]
            .iter()
            .flatten()
            .any(|input| input.mux == mux)
    }
}

/// An ALU instruction: an add and a multiply operation issued together.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Alu {
    /// The add ALU's operation.
    pub add: Slot<AddOp>,
    /// The multiply ALU's operation.
    pub mul: Slot<MulOp>,
    /// The register an operand of mux A reads; register 0 where none does.
    pub raddr_a: Reg,
    /// What an operand of mux B reads; register 0 where none does.
    pub raddr_b: ReadB,
    /// The signals raised.
    pub signals: Signals,
    /// The conditions, or the destination of a loading signal.
    pub cond: CondField,
}

/// One slot's fields in the instruction.
#[derive(Clone, Copy, Debug)]
pub(super) struct Fields {
    pub(super) opcode: u8,
    pub(super) a: u8,
    pub(super) b: u8,
    pub(super) waddr: u8,
    pub(super) magic: bool,
}

/// Where each ALU's fields sit.
struct Layout {
    opcode: Field,
    a: Field,
    b: Field,
    waddr: Field,
    magic: Field,
}

const ADD_LAYOUT: Layout = Layout {
    opcode: OP_ADD,
    a: ADD_A,
    b: ADD_B,
    waddr: WADDR_A,
    magic: MA,
};

const MUL_LAYOUT: Layout = Layout {
    opcode: OP_MUL,
    a: MUL_A,
    b: MUL_B,
    waddr: WADDR_M,
    magic: MM,
};

impl Layout {
    fn get(&self, word: u64) -> Fields {
        Fields {
            opcode: self.opcode.byte(word),
            a: self.a.byte(word),
            b: self.b.byte(word),
            waddr: self.waddr.byte(word),
            magic: self.magic.get(word) != 0,
        }
    }

    fn put(&self, fields: Fields) -> u64 {
        self.opcode.put(fields.opcode.into())
            | self.a.put(fields.a.into())
            | self.b.put(fields.b.into())
            | self.waddr.put(fields.waddr.into())
            | self.magic.put(fields.magic.into())
    }
}

/// The ordering key of a float pair's operand.
const fn key(unpack: u8, mux: u8) -> u8 {
    unpack * 8 + mux
}

impl Alu {
    pub(super) fn encode(&self) -> Result<u64, Refusal> {
        let add = encode_slot(&self.add)?;
        let mul = encode_slot(&self.mul)?;
        let reads_a = self.add.reads(Mux::A) || self.mul.reads(Mux::A);
        let reads_b = self.add.reads(Mux::B) || self.mul.reads(Mux::B);
        if !reads_a && self.raddr_a != Reg::default() {
            return Err(Refusal::Unread);
        }
        let (raddr_b, imm) = match self.raddr_b {
            ReadB::Imm(imm) if reads_b => (imm.index(), true),
            ReadB::Reg(reg) if reads_b || reg == Reg::default() => (reg.index(), false),
            ReadB::Imm(_) | ReadB::Reg(_) => return Err(Refusal::Unread),
        };
        let sig = self.signals.code(imm)?;
        let cond = self.cond.code(self.signals)?;
        Ok(ADD_LAYOUT.put(add)
            | MUL_LAYOUT.put(mul)
            | SIG.put(sig)
            | COND.put(cond)
            | RADDR_A.put(self.raddr_a.index().into())
            | RADDR_B.put(raddr_b.into()))
    }

    pub(super) fn decode(word: u64) -> Result<Self, Refusal> {
        let (signals, imm) = Signals::of(SIG.get(word))?;
        let cond = CondField::of(COND.get(word), signals)?;
        let add = decode_slot::<AddOp>(ADD_LAYOUT.get(word))?;
        let mul = decode_slot::<MulOp>(MUL_LAYOUT.get(word))?;
        let reads_a = add.reads(Mux::A) || mul.reads(Mux::A);
        let reads_b = add.reads(Mux::B) || mul.reads(Mux::B);
        let raddr_a = Reg::new(RADDR_A.byte(word)).ok_or(Refusal::Unread)?;
        if !reads_a && raddr_a != Reg::default() {
            return Err(Refusal::Unread);
        }
        let b = RADDR_B.byte(word);
        let raddr_b = if imm {
            let imm = SmallImm::new(b).ok_or(Refusal::SmallImmediate)?;
            if !reads_b {
                return Err(Refusal::Unread);
            }
            ReadB::Imm(imm)
        } else {
            let reg = Reg::new(b).ok_or(Refusal::Unread)?;
            if !reads_b && reg != Reg::default() {
                return Err(Refusal::Unread);
            }
            ReadB::Reg(reg)
        };
        Ok(Self {
            add,
            mul,
            raddr_a,
            raddr_b,
            signals,
            cond,
        })
    }
}

/// The write address and magic bit an operation's destination takes.
fn write_fields<Op: Operation>(op: Op, dest: Option<Dest>) -> Result<(u8, bool), Refusal> {
    match (op.writes(), dest) {
        (Writes::Dest, Some(dest)) => Ok(dest.code()),
        (Writes::Segment(out), Some(Dest::Reg(reg))) => Ok((reg.index(), out)),
        (Writes::Store(store), None) => Ok((store, false)),
        (Writes::Nothing, None) => Ok((Magic::Nop.code(), true)),
        _ => Err(Refusal::Destination(Op::UNIT)),
    }
}

/// The destination fields hold for an operation, if the fields are its.
pub(super) fn dest_of<Op: Operation>(
    op: Op,
    fields: Fields,
) -> Option<Result<Option<Dest>, Refusal>> {
    match op.writes() {
        Writes::Dest => Some(
            Dest::of(fields.waddr, fields.magic)
                .map(Some)
                .ok_or(Refusal::Destination(Op::UNIT)),
        ),
        Writes::Segment(out) => (fields.magic == out).then(|| {
            Reg::new(fields.waddr)
                .map(|reg| Some(Dest::Reg(reg)))
                .ok_or(Refusal::Destination(Op::UNIT))
        }),
        Writes::Store(store) => (fields.waddr == store && !fields.magic).then_some(Ok(None)),
        Writes::Nothing => (fields.waddr == Magic::Nop.code() && fields.magic).then_some(Ok(None)),
    }
}

fn encode_slot<Op: Operation>(slot: &Slot<Op>) -> Result<Fields, Refusal> {
    let form = slot.op.form();
    let sources = form.sources();
    if slot.a.is_some() != (sources >= 1) || slot.b.is_some() != (sources >= 2) {
        return Err(Refusal::Operands(Op::UNIT));
    }
    let (waddr, magic) = write_fields(slot.op, slot.dest)?;
    let absent = Input::from(Mux::R0);
    let operands = (slot.a.unwrap_or(absent), slot.b.unwrap_or(absent));
    let (opcode, a, b) = place(form, slot.pack, operands, Op::UNIT)?;
    Ok(Fields {
        opcode,
        a,
        b,
        waddr,
        magic,
    })
}

/// The opcode and the two mux fields `form` gives these operands and pack.
fn place(
    form: Form,
    pack: Pack,
    (a, b): (Input, Input),
    unit: Unit,
) -> Result<(u8, u8, u8), Refusal> {
    let code = pack.code();
    let packless = || {
        if code == 0 {
            Ok(())
        } else {
            Err(Refusal::Pack(unit))
        }
    };
    let plain = |inputs: &[Input]| {
        if inputs.iter().all(|input| input.unpack == Unpack::None) {
            Ok(())
        } else {
            Err(Refusal::Unpack(unit))
        }
    };
    let float = |input: Input| input.unpack.float_code().ok_or(Refusal::Unpack(unit));
    let no_abs = |input: Input| {
        float(input).and_then(|code| match code {
            0 => Err(Refusal::Unpack(unit)),
            code => Ok(code),
        })
    };
    Ok(match form {
        Form::FloatPair { base, order } => {
            let (first, second) = ordered(order, a, b, unit)?;
            let (ua, ub) = (float(first)?, float(second)?);
            (
                base + (code << 4) + (ua << 2) + ub,
                first.mux.code(),
                second.mux.code(),
            )
        }
        Form::PackHalves => {
            packless()?;
            (
                0b0011_0000 | (no_abs(a)? << 2) | no_abs(b)?,
                a.mux.code(),
                b.mux.code(),
            )
        }
        Form::Pair(opcode) => {
            packless()?;
            plain(&[a, b])?;
            (opcode, a.mux.code(), b.mux.code())
        }
        Form::Unary { opcode, b: select } => {
            packless()?;
            plain(&[a])?;
            (opcode, a.mux.code(), select)
        }
        Form::VpmSetup => {
            packless()?;
            plain(&[a])?;
            if a.mux == Mux::R0 {
                return Err(Refusal::Operands(unit));
            }
            (187, a.mux.code(), 3)
        }
        Form::Nullary {
            opcode,
            b: select,
            a: fixed,
        } => {
            packless()?;
            (opcode, fixed, select)
        }
        Form::Round { group, select } => (
            0b1111_0000 | (no_abs(a)? << 2) | group,
            a.mux.code(),
            select + code,
        ),
        Form::Convert { group, select } => {
            packless()?;
            (
                0b1111_0000 | (no_abs(a)? << 2) | group,
                a.mux.code(),
                select,
            )
        }
        Form::FromInt { select } => {
            plain(&[a])?;
            (252, a.mux.code(), select + code)
        }
        Form::HalfPair(base) => {
            packless()?;
            plain(&[b])?;
            let unpack = a.unpack.half_code().ok_or(Refusal::Unpack(unit))?;
            (base + unpack, a.mux.code(), b.mux.code())
        }
        Form::FloatMove => match pack {
            Pack::None | Pack::L => (14, a.mux.code(), (code << 2) | float(a)?),
            Pack::H => (15, a.mux.code(), float(a)?),
        },
    })
}

/// A float pair's operands in the order `order` encodes, the forms no order
/// encodes refused.
fn ordered(order: Order, a: Input, b: Input, unit: Unit) -> Result<(Input, Input), Refusal> {
    let rank = |input: Input| {
        input
            .unpack
            .float_code()
            .map(|code| key(code, input.mux.code()))
            .ok_or(Refusal::Unpack(unit))
    };
    let (first, second) = (rank(a)?, rank(b)?);
    match order {
        Order::Free => Ok((a, b)),
        Order::Ascending if first <= second => Ok((a, b)),
        Order::Ascending => Ok((b, a)),
        Order::Descending if first > second => Ok((a, b)),
        Order::Descending if first < second => Ok((b, a)),
        Order::Descending => Err(Refusal::OperandOrder),
    }
}

fn decode_slot<Op: Operation>(fields: Fields) -> Result<Slot<Op>, Refusal> {
    let mut form_matched = false;
    for &op in Op::OPS {
        let Some(matched) = match_form(op.form(), fields) else {
            continue;
        };
        form_matched = true;
        let Some(dest) = dest_of(op, fields) else {
            continue;
        };
        let (pack, a, b) = matched;
        return Ok(Slot {
            op,
            dest: dest?,
            pack,
            a,
            b,
        });
    }
    Err(if form_matched {
        Refusal::Destination(Op::UNIT)
    } else {
        Refusal::Operation(Op::UNIT)
    })
}

/// The pack and operands `fields` hold under `form`, if they are the form's.
pub(super) fn match_form(
    form: Form,
    fields: Fields,
) -> Option<(Pack, Option<Input>, Option<Input>)> {
    let Fields {
        opcode,
        a: mux_a,
        b: mux_b,
        ..
    } = fields;
    let input = |mux, unpack| {
        Some(Input {
            mux: Mux::of(mux),
            unpack,
        })
    };
    let plain = |mux| input(mux, Unpack::None);
    match form {
        Form::FloatPair { base, order } => {
            let offset = opcode.checked_sub(base).filter(|offset| *offset < 48)?;
            let pack = Pack::of(offset >> 4)?;
            let (ua, ub) = ((offset >> 2) & 3, offset & 3);
            let in_order = match order {
                Order::Free => true,
                Order::Ascending => key(ua, mux_a) <= key(ub, mux_b),
                Order::Descending => key(ua, mux_a) > key(ub, mux_b),
            };
            in_order.then(|| {
                (
                    pack,
                    input(mux_a, Unpack::of_float(ua)),
                    input(mux_b, Unpack::of_float(ub)),
                )
            })
        }
        Form::PackHalves => {
            let (ua, ub) = ((opcode >> 2) & 3, opcode & 3);
            (opcode >> 4 == 0b0011 && ua != 0 && ub != 0).then(|| {
                (
                    Pack::None,
                    input(mux_a, Unpack::of_float(ua)),
                    input(mux_b, Unpack::of_float(ub)),
                )
            })
        }
        Form::Pair(code) => (opcode == code).then(|| (Pack::None, plain(mux_a), plain(mux_b))),
        Form::Unary { opcode: code, b } => {
            (opcode == code && mux_b == b).then(|| (Pack::None, plain(mux_a), None))
        }
        Form::VpmSetup => (opcode == 187 && mux_b == 3 && mux_a != Mux::R0.code())
            .then(|| (Pack::None, plain(mux_a), None)),
        Form::Nullary { opcode: code, b, a } => {
            (opcode == code && mux_b == b && mux_a == a).then_some((Pack::None, None, None))
        }
        Form::Round { group, select } => {
            let unpack = round_unpack(opcode, group)?;
            let pack = Pack::of(mux_b.checked_sub(select)?)?;
            Some((pack, input(mux_a, unpack), None))
        }
        Form::Convert { group, select } => {
            let unpack = round_unpack(opcode, group)?;
            (mux_b == select).then(|| (Pack::None, input(mux_a, unpack), None))
        }
        Form::FromInt { select } => {
            let pack = Pack::of(mux_b.checked_sub(select)?)?;
            (opcode == 252).then(|| (pack, plain(mux_a), None))
        }
        Form::HalfPair(base) => {
            let unpack = Unpack::of_half(opcode.checked_sub(base)?)?;
            Some((Pack::None, input(mux_a, unpack), plain(mux_b)))
        }
        Form::FloatMove => {
            let pack = match (opcode, mux_b >> 2) {
                (14, 0) => Pack::None,
                (14, _) => Pack::L,
                (15, 0) => Pack::H,
                _ => return None,
            };
            Some((pack, input(mux_a, Unpack::of_float(mux_b)), None))
        }
    }
}

/// The unpack of a round or convert opcode of `group`, if it is one.
fn round_unpack(opcode: u8, group: u8) -> Option<Unpack> {
    let code = (opcode >> 2) & 3;
    (opcode & 0b1111_0011 == 0b1111_0000 | group && code != 0).then(|| Unpack::of_float(code))
}
