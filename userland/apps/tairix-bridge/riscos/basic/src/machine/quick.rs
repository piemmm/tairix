//! Expressions worked out in place: with nothing put on the BASIC stack, one
//! pass over the text. An expression something in has to leave BASIC for — a
//! `FN`, a key read, code entered — or that raises an error is the machine's to
//! evaluate, from its start: nothing read in place changes anything a program
//! can see, so the machine meets it as though it had never been begun.

use super::eval::{compared, truth_word, Op, RELATION};
use super::functions::{Bracketed, Unary, SUBSCRIPTS_MOST};
use super::lvalue::{Element, Lvalue, Place};
use super::vars::starts_name;
use super::Machine;
use crate::token;
use crate::value::{Number, Text, Value};

/// How deep brackets, subscripts, arguments and unary operators may nest
/// before the machine, which keeps them on the BASIC stack, takes over.
const DEPTH_MOST: u32 = 12;

/// The most operators waiting for their right operands at once: each binds
/// tighter than the one before it, so one of each priority.
const WAITING_MOST: usize = 6;

/// A value worked out in place.
#[expect(
    clippy::large_enum_variant,
    reason = "a string is carried inline, so evaluating one never allocates"
)]
pub(super) enum Quick {
    Number(Number),
    Text(Text),
}

impl From<Quick> for Value {
    fn from(quick: Quick) -> Self {
        match quick {
            Quick::Number(n) => n.into(),
            Quick::Text(text) => Self::Str(text),
        }
    }
}

impl From<Value> for Quick {
    fn from(value: Value) -> Self {
        match value {
            Value::Int(n) => Self::Number(Number::Int(n)),
            Value::Real(r) => Self::Number(Number::Real(r)),
            Value::Str(text) => Self::Text(text),
        }
    }
}

impl Quick {
    const fn number(&self) -> Option<Number> {
        match *self {
            Self::Number(n) => Some(n),
            Self::Text(_) => None,
        }
    }
}

/// The operators waiting, each with its left operand, the operand read last
/// after them.
struct Waiting {
    values: [Number; WAITING_MOST + 1],
    ops: [Op; WAITING_MOST],
    count: usize,
}

impl Waiting {
    const fn new() -> Self {
        Self {
            values: [Number::Int(0); WAITING_MOST + 1],
            ops: [Op::Add; WAITING_MOST],
            count: 0,
        }
    }

    fn ops(&self) -> &[Op] {
        &self.ops[..self.count]
    }
}

impl Machine<'_, '_> {
    /// The value of the expression at the pointer, which moves past it: none,
    /// the pointer where it was, where it is the machine's to evaluate.
    pub(super) fn value_in_place(&mut self) -> Option<Value> {
        self.in_place(|m| m.quick_expression(0)).map(Value::from)
    }

    /// The value of the factor at the pointer, as [`Self::value_in_place`]
    /// gives an expression's.
    pub(super) fn factor_in_place(&mut self) -> Option<Value> {
        self.in_place(|m| m.quick_operand(0)).map(Value::from)
    }

    /// The subscripts at the pointer, with the bracket that closes them, as
    /// the l-value of the element they pick of the array of `element`s whose
    /// block is at `pointer`: none, the pointer where it was, where they are
    /// the machine's to evaluate.
    pub(super) fn element_in_place(&mut self, pointer: u32, element: Element) -> Option<Lvalue> {
        self.in_place(|m| m.quick_element(pointer, element, 0))
    }

    fn in_place<T>(&mut self, read: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        let start = self.ptr;
        let value = read(self);
        if value.is_none() {
            self.ptr = start;
        }
        value
    }

    fn quick_expression(&mut self, depth: u32) -> Option<Quick> {
        if depth > DEPTH_MOST {
            return None;
        }
        let mut waiting = Waiting::new();
        // Whether a comparison of strings, applied at once, stands where one
        // of numbers would still wait.
        let mut compared = false;
        loop {
            let mut of_text = false;
            match self.quick_operand(depth)? {
                Quick::Number(n) => waiting.values[waiting.count] = n,
                Quick::Text(text) => {
                    let truth = match self.quick_comparison(text, depth)? {
                        Quick::Text(text) if waiting.count == 0 => return Some(Quick::Text(text)),
                        Quick::Text(_) => return None,
                        Quick::Number(truth) => truth,
                    };
                    if waiting
                        .ops()
                        .last()
                        .is_some_and(|op| op.priority() <= RELATION)
                    {
                        return None;
                    }
                    waiting.values[waiting.count] = truth;
                    compared = true;
                    of_text = true;
                }
            }
            let at = self.ptr;
            let Some(op) = self.read_operator().ok()? else {
                break;
            };
            let priority = op.priority();
            if of_text && priority < RELATION {
                return None;
            }
            let related = |ops: &[Op]| ops.iter().any(|op| op.priority() == RELATION);
            if priority == RELATION && (compared || related(waiting.ops())) {
                self.ptr = at;
                break;
            }
            self.quick_reduce(&mut waiting, priority)?;
            compared &= priority <= RELATION;
            waiting.ops[waiting.count] = op;
            waiting.count += 1;
        }
        self.quick_reduce(&mut waiting, u8::MAX)?;
        Some(Quick::Number(waiting.values[0]))
    }

    /// The operators waiting applied, innermost first, while none binds
    /// looser than `priority`.
    fn quick_reduce(&mut self, waiting: &mut Waiting, priority: u8) -> Option<()> {
        while let Some(&op) = waiting.ops().last().filter(|op| op.priority() <= priority) {
            waiting.count -= 1;
            let (left, right) = (
                waiting.values[waiting.count],
                waiting.values[waiting.count + 1],
            );
            waiting.values[waiting.count] = self.numeric(op, left, right).ok()?;
        }
        Some(())
    }

    /// The string expression `left` begins: every `+` joined to it, then the
    /// truth of the comparison after it where there is one.
    fn quick_comparison(&mut self, mut left: Text, depth: u32) -> Option<Quick> {
        self.quick_join(&mut left, depth)?;
        let Some(op) = self.read_operator().ok()? else {
            return Some(Quick::Text(left));
        };
        let Quick::Text(mut right) = self.quick_operand(depth)? else {
            return None;
        };
        self.quick_join(&mut right, depth)?;
        let truth = compared(op, &left, &right)?;
        Some(Quick::Number(Number::Int(truth_word(truth))))
    }

    /// Each string after a `+` joined to `text`, up to what follows the last.
    fn quick_join(&mut self, text: &mut Text, depth: u32) -> Option<()> {
        loop {
            let at = self.ptr;
            if self.read_operator().ok()? != Some(Op::Add) {
                self.ptr = at;
                return Some(());
            }
            let Quick::Text(more) = self.quick_operand(depth)? else {
                return None;
            };
            text.push_bytes(more.as_bytes())?;
        }
    }

    /// A factor: a unary operator's or function's own factor read first.
    fn quick_operand(&mut self, depth: u32) -> Option<Quick> {
        if depth > DEPTH_MOST {
            return None;
        }
        let b = self.skip_spaces().ok()?;
        let number = match b {
            b'0'..=b'9' | b'.' => self.number_literal().ok()?,
            b'"' => {
                self.ptr += 1;
                return self.string_literal().ok().map(Quick::Text);
            }
            b'&' => {
                self.ptr += 1;
                Number::Int(self.hex_literal().ok()?)
            }
            b'%' => {
                self.ptr += 1;
                Number::Int(self.binary_literal().ok()?)
            }
            b'(' => {
                self.ptr += 1;
                let value = self.quick_expression(depth + 1)?;
                return self.take(b')').ok()?.then_some(value);
            }
            b if starts_name(b) || b == b'@' => return self.quick_variable(depth),
            b => {
                self.ptr += 1;
                if let Some(op) = Unary::of_operator(b) {
                    return self.quick_unary(op, depth);
                }
                return self.quick_keyword(b, depth);
            }
        };
        Some(Quick::Number(number))
    }

    /// `op` of the factor at the pointer.
    fn quick_unary(&mut self, op: Unary, depth: u32) -> Option<Quick> {
        let operand = self.quick_operand(depth + 1)?;
        if op.of_number() {
            let n = self.number_function(op, operand.number()?).ok()?;
            return Some(Quick::Number(n));
        }
        if let Some(place) = op.reads() {
            let at = self.int_of(operand.number()?).ok()?;
            return self.read_at(op, place, 0, at).ok().map(Quick::from);
        }
        Some(match (op, operand) {
            (Unary::Asc, Quick::Text(text)) => {
                let first = text.as_bytes().first();
                Quick::Number(Number::Int(first.map_or(-1, |&b| i32::from(b))))
            }
            (Unary::Len, Quick::Text(text)) => Quick::Number(Number::Int(i32::from(text.len()))),
            (Unary::Val, Quick::Text(text)) => Quick::Number(self.val(&text).ok()?),
            (Unary::Chr, Quick::Number(n)) => {
                let n = self.int_of(n).ok()?;
                Quick::Text(Text::of(&n.to_le_bytes()[..1])?)
            }
            (Unary::Str, Quick::Number(n)) => Quick::Text(self.str_of(&n.into()).ok()?),
            (Unary::StrHex, Quick::Number(n)) => {
                let n = self.int_of(n).ok()?;
                Quick::Text(super::functions::hex_text(n.cast_unsigned()))
            }
            _ => return None,
        })
    }

    /// The operand keyword `b`, taken already, begins.
    fn quick_keyword(&mut self, b: u8, depth: u32) -> Option<Quick> {
        if let Some(n) = self.reading(b).ok()? {
            return Some(Quick::Number(n));
        }
        if b == token::STR && self.peek().ok()? == b'~' {
            self.ptr += 1;
            return self.quick_unary(Unary::StrHex, depth);
        }
        if let Some(function) = Unary::of_keyword(b) {
            return self.quick_unary(function, depth);
        }
        self.quick_function(Bracketed::of_keyword(b)?, depth)
    }

    /// The bracketed function `function`, its arguments at the pointer.
    fn quick_function(&mut self, function: Bracketed, depth: u32) -> Option<Quick> {
        let mut args = [Value::Int(0); 3];
        let mut count = 0;
        loop {
            *args.get_mut(count)? = self.quick_expression(depth + 1)?.into();
            count += 1;
            if self.take(b',').ok()? {
                continue;
            }
            if !self.take(b')').ok()? {
                return None;
            }
            break;
        }
        let given = super::len32(count);
        if given < function.least() || given > function.most() {
            return None;
        }
        let value = self.function_of(function, &args[..count]).ok()?;
        Some(value.into())
    }

    /// A variable's or an element's value: that at its offset from it, where
    /// a binary indirection follows.
    fn quick_variable(&mut self, depth: u32) -> Option<Quick> {
        let mut lvalue = self.named_variable().ok()??;
        if let Place::Array(element) = lvalue.place {
            let pointer = self.os.as_caller().read_word(lvalue.address).ok()?;
            lvalue = self.quick_element(pointer, element, depth)?;
        }
        let value = self.read(lvalue).ok()?;
        let op = match self.peek().ok()? {
            b'?' => Unary::BaseByte,
            b'!' => Unary::BaseWord,
            _ => return Some(value.into()),
        };
        self.ptr += 1;
        let base = self.int_value(&value).ok()?;
        let offset = self.quick_operand(depth + 1)?.number()?;
        let offset = self.int_of(offset).ok()?;
        let value = self.read_at(op, op.reads()?, base.cast_unsigned(), offset);
        value.ok().map(Quick::from)
    }

    /// The subscripts at the pointer, to the bracket that closes them, as the
    /// element they pick of the array whose block is at `pointer`.
    fn quick_element(&mut self, pointer: u32, element: Element, depth: u32) -> Option<Lvalue> {
        let mut subscripts = [0; SUBSCRIPTS_IN_PLACE];
        let mut count = 0;
        loop {
            let subscript = self.quick_expression(depth + 1)?.number()?;
            *subscripts.get_mut(count)? = self.int_of(subscript).ok()?;
            count += 1;
            if self.take(b',').ok()? {
                continue;
            }
            if !self.take(b')').ok()? {
                return None;
            }
            return self
                .element_lvalue(pointer, element, &subscripts[..count])
                .ok();
        }
    }
}

/// The most subscripts read in place.
const SUBSCRIPTS_IN_PLACE: usize = 4;
const _: () = assert!(SUBSCRIPTS_IN_PLACE <= SUBSCRIPTS_MOST);
