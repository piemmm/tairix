//! Stages written as arithmetic: what an invocation holds as Rust values with Rust's
//! operators over them, so a program reads as the sums it does.
//!
//! A [`Shader`] says what a stage is given and gives, and [`Shader::main`] writes its
//! body, every value the answer of an instruction. The first refusal is kept and answered
//! by [`Shader::main`], whatever is written after it going nowhere, so no operation needs
//! an answer of its own.

use alloc::vec::Vec;
use core::any::TypeId;
use core::cell::{Cell, RefCell};
use core::fmt;
use core::marker::PhantomData;
use core::ops::{
    Add, AddAssign, BitAnd, BitOr, BitXor, Div, DivAssign, Mul, MulAssign, Neg, Not, Shl, Shr, Sub,
    SubAssign,
};

use tairix_util::fallible;

use crate::enumerant::{
    BuiltIn, Capability, Decoration, Dim, ExecutionMode, ExecutionModel, ImageFormat,
    ImageOperands, StorageClass,
};
use crate::{Admitted, Arg, BuildError, Builder, Function, GlslStd450, Id, ImageType, Op, Version};

/// The types values have: each kind's scalar.
#[derive(Copy, Clone, Debug)]
struct Types {
    real: Id,
    whole: Id,
    word: Id,
    truth: Id,
}

/// A kind of scalar.
pub trait Kind: Copy + fmt::Debug {
    #[doc(hidden)]
    fn of(types: &Kinds) -> Id;
}

/// The module's scalar types, which only a stage being written knows.
#[doc(hidden)]
#[derive(Copy, Clone, Debug)]
pub struct Kinds(Types);

macro_rules! kinds {
    ($($(#[$doc:meta])* $name:ident: $field:ident),* $(,)?) => {$(
        $(#[$doc])*
        #[derive(Copy, Clone, Debug)]
        pub struct $name;

        impl Kind for $name {
            fn of(types: &Kinds) -> Id {
                types.0.$field
            }
        }
    )*};
}

kinds! {
    /// Singles.
    Real: real,
    /// Signed words.
    Whole: whole,
    /// Unsigned words.
    Word: word,
    /// Truths.
    Truth: truth,
}

/// What writes a stage's body: a run of instructions at a time, or none once one is
/// refused.
trait Body {
    fn write(&self, run: &mut dyn FnMut(&mut Function<'_>, &Kinds) -> Result<Id, BuildError>)
        -> Id;
    /// The structure the stage is pushed, where it is the `block` it is read as.
    fn pushed(&self, block: TypeId) -> Option<Id>;
}

struct Main<'m, 'b> {
    function: RefCell<&'m mut Function<'b>>,
    kinds: Kinds,
    pushed: Option<(TypeId, Id)>,
    refused: Cell<Option<BuildError>>,
}

impl Body for Main<'_, '_> {
    fn write(
        &self,
        run: &mut dyn FnMut(&mut Function<'_>, &Kinds) -> Result<Id, BuildError>,
    ) -> Id {
        // Nothing written past a refusal is ever read, so any id stands for it.
        let nothing = self.kinds.0.real;
        if self.refused.get().is_some() {
            return nothing;
        }
        run(&mut self.function.borrow_mut(), &self.kinds).unwrap_or_else(|refusal| {
            self.refused.set(Some(refusal));
            nothing
        })
    }

    fn pushed(&self, block: TypeId) -> Option<Id> {
        let (declared, held) = self.pushed?;
        (declared == block).then_some(held)
    }
}

/// A stage's body as it is written.
#[derive(Copy, Clone)]
pub struct Code<'c>(&'c dyn Body);

impl fmt::Debug for Code<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Code")
    }
}

/// `N` values of kind `K` an invocation holds side by side.
#[derive(Copy, Clone, Debug)]
#[must_use = "it is worked out for whoever reads it"]
pub struct Value<'c, K, const N: usize> {
    code: Code<'c>,
    id: Id,
    kind: PhantomData<K>,
}

/// One single.
pub type F<'c> = Value<'c, Real, 1>;
/// Two singles.
pub type V2<'c> = Value<'c, Real, 2>;
/// Three singles.
pub type V3<'c> = Value<'c, Real, 3>;
/// Four singles.
pub type V4<'c> = Value<'c, Real, 4>;
/// One signed word.
pub type I<'c> = Value<'c, Whole, 1>;
/// Two signed words.
pub type I2<'c> = Value<'c, Whole, 2>;
/// One unsigned word.
pub type U<'c> = Value<'c, Word, 1>;
/// One truth.
pub type B<'c> = Value<'c, Truth, 1>;

/// The type of `N` of `one` side by side.
fn beside(module: &mut Builder, one: Id, count: usize) -> Result<Id, BuildError> {
    match u32::try_from(count) {
        Ok(1) | Err(_) => Ok(one),
        Ok(count) => module.vector(one, count),
    }
}

impl<'c> Code<'c> {
    fn value<K: Kind, const N: usize>(
        self,
        mut run: impl FnMut(&mut Function<'_>, Id) -> Result<Id, BuildError>,
    ) -> Value<'c, K, N> {
        let id = self.0.write(&mut |f, kinds| {
            let ty = beside(f.module(), K::of(kinds), N)?;
            run(f, ty)
        });
        Value {
            code: self,
            id,
            kind: PhantomData,
        }
    }

    fn op<K: Kind, const N: usize>(self, op: Op, operands: &[Id]) -> Value<'c, K, N> {
        self.value(|f, ty| f.op(op, ty, operands))
    }

    fn args<K: Kind, const N: usize>(self, op: Op, args: &[Arg<'_>]) -> Value<'c, K, N> {
        self.value(|f, ty| f.op_args(op, ty, args))
    }

    fn glsl<K: Kind, const N: usize>(self, op: GlslStd450, operands: &[Id]) -> Value<'c, K, N> {
        self.value(|f, ty| f.glsl(op, ty, operands))
    }

    /// Write what defines nothing.
    fn effect(self, mut run: impl FnMut(&mut Function<'_>) -> Result<(), BuildError>) {
        self.0.write(&mut |f, kinds| {
            run(f)?;
            Ok(kinds.0.real)
        });
    }

    fn label(self) -> Id {
        self.0.write(&mut |f, _| f.label())
    }

    /// The constant `value`.
    pub fn real(self, value: f32) -> F<'c> {
        self.value(|f, _| f.module().real(value))
    }

    /// The constant `value`.
    pub fn whole(self, value: i32) -> I<'c> {
        self.value(|f, _| f.module().sint(value))
    }

    /// The constant `value`.
    pub fn word(self, value: u32) -> U<'c> {
        self.value(|f, _| f.module().uint(value))
    }

    /// Both side by side.
    pub fn vec2(self, x: impl Reals<'c, 1>, y: impl Reals<'c, 1>) -> V2<'c> {
        let parts = [x.reals(self).id, y.reals(self).id];
        self.op(Op::COMPOSITE_CONSTRUCT, &parts)
    }

    /// All three side by side.
    pub fn vec3(self, x: impl Reals<'c, 1>, y: impl Reals<'c, 1>, z: impl Reals<'c, 1>) -> V3<'c> {
        let parts = [x.reals(self).id, y.reals(self).id, z.reals(self).id];
        self.op(Op::COMPOSITE_CONSTRUCT, &parts)
    }

    /// The constants `parts` side by side.
    pub fn reals<const N: usize>(self, parts: [f32; N]) -> Value<'c, Real, N> {
        self.value(|f, ty| {
            let module = f.module();
            let mut ids = [ty; N];
            for (id, part) in ids.iter_mut().zip(parts) {
                *id = module.real(part)?;
            }
            match ids[..] {
                [only] => Ok(only),
                _ => module.constant_composite(ty, &ids),
            }
        })
    }

    /// What `slot` holds.
    pub fn read<K: Kind, const N: usize>(self, slot: Slot<K, N>) -> Value<'c, K, N> {
        self.op(Op::LOAD, &[slot.variable])
    }

    /// Have `slot` hold `value`.
    pub fn write<K: Kind, const N: usize>(self, slot: Slot<K, N>, value: Value<'c, K, N>) {
        self.effect(|f| f.emit(Op::STORE, &[slot.variable, value.id]));
    }

    /// What the stage is pushed, as the `B` its pipeline is.
    ///
    /// Read by a stage that [declared](Shader::pushed) no block, or another, it is refused.
    #[must_use]
    pub fn pushed<B: Block>(self) -> B::View<'c> {
        B::view(Members {
            code: self,
            block: self.0.pushed(TypeId::of::<B>()),
        })
    }

    /// A variable holding `value` until it is [set](Var::set) again.
    #[must_use]
    pub fn var<K: Kind, const N: usize>(self, value: Value<'c, K, N>) -> Var<'c, K, N> {
        let place = self.0.write(&mut |f, kinds| {
            let ty = beside(f.module(), K::of(kinds), N)?;
            let pointer = f.module().pointer(StorageClass::FUNCTION, ty)?;
            f.local(pointer)
        });
        let var = Var {
            code: self,
            place,
            kind: PhantomData,
        };
        var.set(value);
        var
    }

    /// Run `then` where `condition` holds.
    pub fn when(self, condition: B<'c>, then: impl FnOnce()) {
        let (taken, merge) = (self.label(), self.label());
        self.effect(|f| {
            f.select(merge)?;
            f.emit(Op::BRANCH_CONDITIONAL, &[condition.id, taken, merge])?;
            f.begin(taken)
        });
        then();
        self.effect(|f| {
            f.fall_to(merge)?;
            f.begin(merge)
        });
    }

    /// Run `body` for each number below `count` in turn.
    pub fn each(self, count: U<'c>, body: impl FnOnce(U<'c>)) {
        let at = self.var(self.word(0));
        let labels = [(); 5].map(|()| self.label());
        let [header, test, inside, next, merge] = labels;
        self.effect(|f| f.open_loop(header, test, (next, merge)));
        let below = at.get().below(count);
        self.effect(|f| {
            f.emit(Op::BRANCH_CONDITIONAL, &[below.id, inside, merge])?;
            f.begin(inside)
        });
        body(at.get());
        self.effect(|f| {
            f.fall_to(next)?;
            f.begin(next)
        });
        at.set(at.get() + 1);
        self.effect(|f| {
            f.fall_to(header)?;
            f.begin(merge)
        });
    }

    /// What `texture` holds at `place`, at the level its neighbours' places say: a
    /// fragment stage's alone.
    pub fn sample<S: Space>(self, texture: Texture<S>, place: S::Place<'c>) -> V4<'c> {
        self.sampled(Op::IMAGE_SAMPLE_IMPLICIT_LOD, texture, (place, &[]))
    }

    /// The same, `bias` levels coarser.
    pub fn sample_biased<S: Space>(
        self,
        texture: Texture<S>,
        place: S::Place<'c>,
        bias: impl Reals<'c, 1>,
    ) -> V4<'c> {
        let bias = bias.reals(self).id;
        let more = [Arg::Word(ImageOperands::BIAS.0), Arg::Id(bias)];
        self.sampled(Op::IMAGE_SAMPLE_IMPLICIT_LOD, texture, (place, &more))
    }

    /// What `level` of `texture` holds at `place`.
    pub fn sample_level<S: Space>(
        self,
        texture: Texture<S>,
        place: S::Place<'c>,
        level: impl Reals<'c, 1>,
    ) -> V4<'c> {
        let level = level.reals(self).id;
        let more = [Arg::Word(ImageOperands::LOD.0), Arg::Id(level)];
        self.sampled(Op::IMAGE_SAMPLE_EXPLICIT_LOD, texture, (place, &more))
    }

    fn sampled<S: Space>(
        self,
        op: Op,
        texture: Texture<S>,
        (place, more): (S::Place<'c>, &[Arg<'_>]),
    ) -> V4<'c> {
        self.value(|f, ty| {
            let held = f.op(Op::LOAD, texture.ty, &[texture.variable])?;
            let mut args = Vec::new();
            if !fallible::reserve(&mut args, 2 + more.len()) {
                return Err(BuildError::OutOfMemory);
            }
            args.extend([Arg::Id(held), Arg::Id(S::id(place))]);
            args.extend_from_slice(more);
            let sampled = f.op_args(op, ty, &args)?;
            if texture.halves {
                f.module()
                    .decorate(sampled, Decoration::RELAXED_PRECISION, &[])?;
            }
            Ok(sampled)
        })
    }

    /// How much of `depth` passes the comparison of the depths `depths` holds about
    /// `place`: none, all, or a share where its sampler filters.
    pub fn compare(self, depths: Depths, place: V2<'c>, depth: F<'c>) -> F<'c> {
        self.value(|f, ty| {
            let held = f.op(Op::LOAD, depths.ty, &[depths.variable])?;
            let level = f.module().real(0.0)?;
            let args = [
                Arg::Id(held),
                Arg::Id(place.id),
                Arg::Id(depth.id),
                Arg::Word(ImageOperands::LOD.0),
                Arg::Id(level),
            ];
            f.op_args(Op::IMAGE_SAMPLE_DREF_EXPLICIT_LOD, ty, &args)
        })
    }

    /// Which of the four depths about `place` pass the same comparison, each one or nought:
    /// round from that to the left of it and below, by that to its right and below, to that
    /// to its left and above. It is had of a device that compares depths and filters none.
    pub fn compare_four(self, depths: Depths, place: V2<'c>, depth: F<'c>) -> V4<'c> {
        self.value(|f, ty| {
            let held = f.op(Op::LOAD, depths.ty, &[depths.variable])?;
            let args = [Arg::Id(held), Arg::Id(place.id), Arg::Id(depth.id)];
            let passes = f.op_args(Op::IMAGE_DREF_GATHER, ty, &args)?;
            // A half float holds one and nought as they are.
            f.module()
                .decorate(passes, Decoration::RELAXED_PRECISION, &[])?;
            Ok(passes)
        })
    }

    fn element<K: Kind, const N: usize>(self, list: List<K, N>, at: U<'c>) -> Id {
        self.0.write(&mut |f, kinds| {
            let ty = beside(f.module(), K::of(kinds), N)?;
            let pointer = f.module().pointer(StorageClass::STORAGE_BUFFER, ty)?;
            let first = f.module().uint(0)?;
            f.op(Op::ACCESS_CHAIN, pointer, &[list.variable, first, at.id])
        })
    }

    /// The `at`th of `list`.
    pub fn get<K: Kind, const N: usize>(self, list: List<K, N>, at: U<'c>) -> Value<'c, K, N> {
        let place = self.element(list, at);
        self.op(Op::LOAD, &[place])
    }

    /// Have the `at`th of `list` be `value`.
    pub fn set<K: Kind, const N: usize>(self, list: List<K, N>, at: U<'c>, value: Value<'c, K, N>) {
        let place = self.element(list, at);
        self.effect(|f| f.emit(Op::STORE, &[place, value.id]));
    }

    /// Whether the switch `which` is on, which a pipeline is made knowing.
    pub fn on(self, which: Switch) -> B<'c> {
        Value {
            code: self,
            id: which.0,
            kind: PhantomData,
        }
    }
}

/// A variable of an invocation's own.
#[derive(Copy, Clone, Debug)]
pub struct Var<'c, K, const N: usize> {
    code: Code<'c>,
    place: Id,
    kind: PhantomData<K>,
}

impl<'c, K: Kind, const N: usize> Var<'c, K, N> {
    /// What it holds now.
    pub fn get(self) -> Value<'c, K, N> {
        self.code.op(Op::LOAD, &[self.place])
    }

    /// Have it hold `value`.
    pub fn set(self, value: Value<'c, K, N>) {
        self.code
            .effect(|f| f.emit(Op::STORE, &[self.place, value.id]));
    }
}

impl<'c, K: Kind, const N: usize> Value<'c, K, N> {
    fn part(self, at: u32) -> Value<'c, K, 1> {
        self.code
            .args(Op::COMPOSITE_EXTRACT, &[Arg::Id(self.id), Arg::Word(at)])
    }

    fn picked<const M: usize>(self, at: [u32; M]) -> Value<'c, K, M> {
        self.code.value(|f, ty| {
            let mut args = [Arg::Id(self.id); 6];
            let (_, which) = args.split_at_mut(2);
            for (arg, at) in which.iter_mut().zip(at) {
                *arg = Arg::Word(at);
            }
            f.op_args(Op::VECTOR_SHUFFLE, ty, &args[..2 + M.min(4)])
        })
    }

    fn beside<const A: usize, const M: usize>(self, next: Value<'c, K, A>) -> Value<'c, K, M> {
        self.code.op(Op::COMPOSITE_CONSTRUCT, &[self.id, next.id])
    }

    /// `self` where `condition` holds, else `other`.
    pub fn or_where_not(self, condition: B<'c>, other: Self) -> Self {
        self.code.value(|f, ty| {
            let mut holds = condition.id;
            if N > 1 {
                // The oldest version chooses between vectors a component at a time.
                let truth = f.module().boolean()?;
                let truths = beside(f.module(), truth, N)?;
                holds = f.op(
                    Op::COMPOSITE_CONSTRUCT,
                    truths,
                    &[condition.id; 4][..N.min(4)],
                )?;
            }
            f.op(Op::SELECT, ty, &[holds, self.id, other.id])
        })
    }
}

impl<'c> B<'c> {
    /// `yes` where it holds, else `no`.
    pub fn pick<const N: usize>(
        self,
        yes: impl Reals<'c, N>,
        no: impl Reals<'c, N>,
    ) -> Value<'c, Real, N> {
        let (yes, no) = (yes.reals(self.code), no.reals(self.code));
        yes.or_where_not(self, no)
    }

    /// One single: `yes` where it holds, else `no`.
    pub fn either(self, yes: impl Reals<'c, 1>, no: impl Reals<'c, 1>) -> F<'c> {
        self.pick(yes, no)
    }

    /// Whether both hold.
    pub fn and(self, other: Self) -> Self {
        self.code.op(Op::LOGICAL_AND, &[self.id, other.id])
    }

    /// Whether either holds.
    pub fn or(self, other: Self) -> Self {
        self.code.op(Op::LOGICAL_OR, &[self.id, other.id])
    }
}

impl Not for B<'_> {
    type Output = Self;
    fn not(self) -> Self {
        self.code.op(Op::LOGICAL_NOT, &[self.id])
    }
}

macro_rules! parts {
    ($count:literal: $($(#[$doc:meta])* $name:ident = $at:literal),*) => {
        impl<'c, K: Kind> Value<'c, K, $count> {$(
            $(#[$doc])*
            pub fn $name(self) -> Value<'c, K, 1> {
                self.part($at)
            }
        )*}
    };
}

macro_rules! runs {
    ($count:literal: $($(#[$doc:meta])* $name:ident -> $of:literal = [$($at:literal),*]),*) => {
        impl<'c, K: Kind> Value<'c, K, $count> {$(
            $(#[$doc])*
            pub fn $name(self) -> Value<'c, K, $of> {
                self.picked([$($at),*])
            }
        )*}
    };
}

parts! { 2:
    /// The first.
    x = 0,
    /// The second.
    y = 1
}
parts! { 3:
    /// The first.
    x = 0,
    /// The second.
    y = 1,
    /// The third.
    z = 2
}
parts! { 4:
    /// The first.
    x = 0,
    /// The second.
    y = 1,
    /// The third.
    z = 2,
    /// The fourth.
    w = 3
}
runs! { 3:
    /// The first and second.
    xy -> 2 = [0, 1],
    /// The first and third.
    xz -> 2 = [0, 2]
}
runs! { 4:
    /// The first and second.
    xy -> 2 = [0, 1],
    /// The third and fourth.
    zw -> 2 = [2, 3],
    /// All but the fourth.
    xyz -> 3 = [0, 1, 2]
}

/// What an operation on `N` singles takes: as many, or one for each of them.
pub trait Reals<'c, const N: usize>: Copy {
    #[doc(hidden)]
    fn reals(self, code: Code<'c>) -> Value<'c, Real, N>;
}

impl<'c, const N: usize> Reals<'c, N> for Value<'c, Real, N> {
    fn reals(self, _: Code<'c>) -> Self {
        self
    }
}

impl<'c, const N: usize> Reals<'c, N> for f32 {
    fn reals(self, code: Code<'c>) -> Value<'c, Real, N> {
        code.reals([self; N])
    }
}

macro_rules! widened {
    ($($from:literal + $more:literal = $to:literal $name:ident),*) => {$(
        impl<'c> Value<'c, Real, $from> {
            /// It with the next beside it.
            pub fn $name(self, next: impl Reals<'c, $more>) -> Value<'c, Real, $to> {
                self.beside(next.reals(self.code))
            }
        }
    )*};
}

widened!(1 + 1 = 2 with, 2 + 1 = 3 with, 3 + 1 = 4 with, 2 + 2 = 4 with_pair);

/// The same of words.
macro_rules! words_widened {
    ($kind:ident: $($from:literal + $more:literal = $to:literal $name:ident),*) => {$(
        impl<'c> Value<'c, $kind, $from> {
            /// It with the next beside it.
            pub fn $name(self, next: Value<'c, $kind, $more>) -> Value<'c, $kind, $to> {
                self.beside(next)
            }
        }
    )*};
}

words_widened!(Whole: 1 + 1 = 2 with, 2 + 1 = 3 with, 3 + 1 = 4 with, 2 + 2 = 4 with_pair);
words_widened!(Word: 1 + 1 = 2 with, 2 + 1 = 3 with, 3 + 1 = 4 with, 2 + 2 = 4 with_pair);

/// The arithmetic of a kind: over as many, and over one number for each of them.
macro_rules! arithmetic {
    ($kind:ident of $rust:ty, $splat:ident:
        $($trait:ident $method:ident $assign:ident $assigned:ident = $op:ident;)*) => {$(
        impl<const N: usize> $trait for Value<'_, $kind, N> {
            type Output = Self;
            fn $method(self, other: Self) -> Self {
                self.code.op(Op::$op, &[self.id, other.id])
            }
        }

        impl<const N: usize> $trait<$rust> for Value<'_, $kind, N> {
            type Output = Self;
            fn $method(self, other: $rust) -> Self {
                let other: Self = $splat(self.code, other);
                self.code.op(Op::$op, &[self.id, other.id])
            }
        }

        impl<'c, const N: usize> $trait<Value<'c, $kind, N>> for $rust {
            type Output = Value<'c, $kind, N>;
            fn $method(self, other: Value<'c, $kind, N>) -> Value<'c, $kind, N> {
                let this: Value<'c, $kind, N> = $splat(other.code, self);
                other.code.op(Op::$op, &[this.id, other.id])
            }
        }

        impl<T, const N: usize> $assign<T> for Value<'_, $kind, N>
        where
            Self: $trait<T, Output = Self>,
        {
            fn $assigned(&mut self, other: T) {
                *self = self.$method(other);
            }
        }
    )*};
}

fn reals<const N: usize>(code: Code<'_>, value: f32) -> Value<'_, Real, N> {
    code.reals([value; N])
}

/// `value` for each of `N`.
fn each<K: Kind, const N: usize>(one: Value<'_, K, 1>) -> Value<'_, K, N> {
    one.code.value(|f, ty| match N {
        1 => Ok(one.id),
        _ => f.module().constant_composite(ty, &[one.id; 4][..N.min(4)]),
    })
}

fn wholes<const N: usize>(code: Code<'_>, value: i32) -> Value<'_, Whole, N> {
    each(code.whole(value))
}

fn words<const N: usize>(code: Code<'_>, value: u32) -> Value<'_, Word, N> {
    each(code.word(value))
}

arithmetic! { Real of f32, reals:
    Add add AddAssign add_assign = F_ADD;
    Sub sub SubAssign sub_assign = F_SUB;
    Mul mul MulAssign mul_assign = F_MUL;
    Div div DivAssign div_assign = F_DIV;
}
arithmetic! { Whole of i32, wholes:
    Add add AddAssign add_assign = I_ADD;
    Sub sub SubAssign sub_assign = I_SUB;
    Mul mul MulAssign mul_assign = I_MUL;
}
arithmetic! { Word of u32, words:
    Add add AddAssign add_assign = I_ADD;
    Sub sub SubAssign sub_assign = I_SUB;
    Mul mul MulAssign mul_assign = I_MUL;
}

/// The bits of a kind of word, over as many and over one number for each of them.
macro_rules! bits {
    ($kind:ident of $rust:ty, $splat:ident: $($trait:ident $method:ident = $op:ident;)*) => {$(
        impl<const N: usize> $trait for Value<'_, $kind, N> {
            type Output = Self;
            fn $method(self, other: Self) -> Self {
                self.code.op(Op::$op, &[self.id, other.id])
            }
        }

        impl<const N: usize> $trait<$rust> for Value<'_, $kind, N> {
            type Output = Self;
            fn $method(self, other: $rust) -> Self {
                let other: Self = $splat(self.code, other);
                self.code.op(Op::$op, &[self.id, other.id])
            }
        }
    )*};
}

bits! { Whole of i32, wholes:
    BitAnd bitand = BITWISE_AND;
    BitOr bitor = BITWISE_OR;
    BitXor bitxor = BITWISE_XOR;
    Shl shl = SHIFT_LEFT_LOGICAL;
    Shr shr = SHIFT_RIGHT_ARITHMETIC;
}
bits! { Word of u32, words:
    BitAnd bitand = BITWISE_AND;
    BitOr bitor = BITWISE_OR;
    BitXor bitxor = BITWISE_XOR;
    Shl shl = SHIFT_LEFT_LOGICAL;
    Shr shr = SHIFT_RIGHT_LOGICAL;
}

/// Several singles and one, which each of them takes: a quotient is a product by its
/// reciprocal, worked out once.
macro_rules! scaled {
    ($($count:literal),*) => {$(
        impl<'c> Mul<F<'c>> for Value<'c, Real, $count> {
            type Output = Self;
            fn mul(self, by: F<'c>) -> Self {
                self.code.op(Op::VECTOR_TIMES_SCALAR, &[self.id, by.id])
            }
        }

        impl<'c> Mul<Value<'c, Real, $count>> for F<'c> {
            type Output = Value<'c, Real, $count>;
            fn mul(self, scaled: Value<'c, Real, $count>) -> Value<'c, Real, $count> {
                scaled * self
            }
        }

        impl<'c> Div<F<'c>> for Value<'c, Real, $count> {
            type Output = Self;
            fn div(self, by: F<'c>) -> Self {
                self * (1.0 / by)
            }
        }

        impl<'c> Add<F<'c>> for Value<'c, Real, $count> {
            type Output = Self;
            fn add(self, more: F<'c>) -> Self {
                self + more.repeated::<$count>()
            }
        }

        impl<'c> Sub<F<'c>> for Value<'c, Real, $count> {
            type Output = Self;
            fn sub(self, less: F<'c>) -> Self {
                self - less.repeated::<$count>()
            }
        }

        impl<'c> Reals<'c, $count> for F<'c> {
            fn reals(self, _: Code<'c>) -> Value<'c, Real, $count> {
                self.repeated()
            }
        }
    )*};
}

scaled!(2, 3, 4);

impl<const N: usize> Neg for Value<'_, Real, N> {
    type Output = Self;
    fn neg(self) -> Self {
        self.code.op(Op::F_NEGATE, &[self.id])
    }
}

/// Functions of each of several singles, each `GLSL.std.450`'s.
macro_rules! functions {
    ($($(#[$doc:meta])* $name:ident = $op:path;)*) => {
        impl<const N: usize> Value<'_, Real, N> {$(
            $(#[$doc])*
            pub fn $name(self) -> Self {
                self.code.glsl($op, &[self.id])
            }
        )*}
    };
}

functions! {
    /// Each without its sign.
    abs = GlslStd450::F_ABS;
    /// Each rounded down.
    floor = GlslStd450::FLOOR;
    /// How far each is past the whole below it.
    fract = GlslStd450::FRACT;
    /// Each one's square root.
    root = GlslStd450::SQRT;
    /// One over each one's square root.
    inverse_root = GlslStd450::INVERSE_SQRT;
    /// The sine of each, in radians.
    sin = GlslStd450::SIN;
    /// The cosine of each, in radians.
    cos = GlslStd450::COS;
    /// Two to each.
    exp2 = GlslStd450::EXP2;
    /// What two is raised to for each.
    log2 = GlslStd450::LOG2;
}

/// What two is raised to for `e`, by which `exp2` takes the place of `exp`.
const LOG2_E: f32 = core::f32::consts::LOG2_E;

impl<'c, const N: usize> Value<'c, Real, N> {
    fn both(self, op: GlslStd450, other: impl Reals<'c, N>) -> Self {
        let other = other.reals(self.code);
        self.code.glsl(op, &[self.id, other.id])
    }

    /// `e` to each.
    pub fn exp(self) -> Self {
        (self * LOG2_E).exp2()
    }

    /// The lesser of each and `other`'s.
    pub fn min(self, other: impl Reals<'c, N>) -> Self {
        self.both(GlslStd450::F_MIN, other)
    }

    /// The greater of each and `other`'s.
    pub fn max(self, other: impl Reals<'c, N>) -> Self {
        self.both(GlslStd450::F_MAX, other)
    }

    /// Each, above nought, raised to `power`.
    pub fn power(self, power: impl Reals<'c, N>) -> Self {
        let power = power.reals(self.code);
        (self.log2() * power).exp2()
    }

    /// Each held from `least` to `most`.
    pub fn clamp(self, least: impl Reals<'c, N>, most: impl Reals<'c, N>) -> Self {
        let (least, most) = (least.reals(self.code), most.reals(self.code));
        self.code
            .glsl(GlslStd450::F_CLAMP, &[self.id, least.id, most.id])
    }

    /// Each held from nought to one.
    pub fn held(self) -> Self {
        self.clamp(0.0, 1.0)
    }

    /// Each moved the share `t` of the way to `other`'s.
    pub fn mix(self, other: impl Reals<'c, N>, t: impl Reals<'c, N>) -> Self {
        let (other, t) = (other.reals(self.code), t.reals(self.code));
        self.code
            .glsl(GlslStd450::F_MIX, &[self.id, other.id, t.id])
    }

    /// How far each is from `from` to `to`, eased in and out, held from nought to one.
    pub fn eased(self, from: f32, to: f32) -> Self {
        let t = ((self - from) * (1.0 / (to - from))).held();
        t * t * (3.0 - 2.0 * t)
    }

    /// The sum of each times `other`'s.
    pub fn dot(self, other: Self) -> F<'c> {
        match N {
            1 => self.code.op(Op::F_MUL, &[self.id, other.id]),
            _ => self.code.op(Op::DOT, &[self.id, other.id]),
        }
    }

    /// How long they are together.
    pub fn length(self) -> F<'c> {
        self.dot(self).root()
    }

    /// The whole word below each, towards nought.
    pub fn to_whole(self) -> Value<'c, Whole, N> {
        self.code.op(Op::CONVERT_F_TO_S, &[self.id])
    }

    /// The word below each, none of them below nought.
    pub fn to_word(self) -> Value<'c, Word, N> {
        self.code.op(Op::CONVERT_F_TO_U, &[self.id])
    }
}

/// Several singles as a direction.
macro_rules! directions {
    ($($count:literal),*) => {$(
        impl Value<'_, Real, $count> {
            /// It made one long.
            pub fn unit(self) -> Self {
                self * self.dot(self).inverse_root()
            }
        }
    )*};
}

directions!(2, 3);

impl V3<'_> {
    /// What stands square to both, as long as the two make.
    pub fn cross(self, other: Self) -> Self {
        self.code.glsl(GlslStd450::CROSS, &[self.id, other.id])
    }

    /// It thrown back by a surface facing `normal`.
    pub fn reflected(self, normal: Self) -> Self {
        self - normal * (2.0 * self.dot(normal))
    }
}

impl<'c> F<'c> {
    /// `N` of it side by side.
    fn repeated<const N: usize>(self) -> Value<'c, Real, N> {
        self.code
            .op(Op::COMPOSITE_CONSTRUCT, &[self.id; 4][..N.min(4)])
    }

    fn compared(self, op: Op, other: impl Reals<'c, 1>) -> B<'c> {
        let other = other.reals(self.code);
        self.code.op(op, &[self.id, other.id])
    }

    /// Whether it is less.
    pub fn below(self, other: impl Reals<'c, 1>) -> B<'c> {
        self.compared(Op::F_ORD_LESS_THAN, other)
    }

    /// Whether it is more.
    pub fn above(self, other: impl Reals<'c, 1>) -> B<'c> {
        self.compared(Op::F_ORD_GREATER_THAN, other)
    }
}

/// Words told apart and turned from one kind to another.
macro_rules! comparisons {
    ($($kind:ident of $rust:ty, $splat:ident, $less:ident, $real:ident, $other:ident $cast:ident;)*) => {$(
        impl<'c> Value<'c, $kind, 1> {
            /// Whether it is less.
            pub fn below(self, other: Self) -> B<'c> {
                self.code.op(Op::$less, &[self.id, other.id])
            }

            /// Whether it is `other`.
            pub fn is(self, other: $rust) -> B<'c> {
                let other: Self = $splat(self.code, other);
                self.code.op(Op::I_EQUAL, &[self.id, other.id])
            }
        }

        impl<'c, const N: usize> Value<'c, $kind, N> {
            /// Each as a single.
            pub fn to_real(self) -> Value<'c, Real, N> {
                self.code.op(Op::$real, &[self.id])
            }

            /// Each one's bits as the other kind of word.
            pub fn $cast(self) -> Value<'c, $other, N> {
                self.code.op(Op::BITCAST, &[self.id])
            }
        }
    )*};
}

comparisons! {
    Whole of i32, wholes, S_LESS_THAN, CONVERT_S_TO_F, Word as_word;
    Word of u32, words, U_LESS_THAN, CONVERT_U_TO_F, Whole as_whole;
}

impl<'c> U<'c> {
    /// The two halves it holds, the first low.
    pub fn halves(self) -> V2<'c> {
        self.code.glsl(GlslStd450::UNPACK_HALF2X16, &[self.id])
    }

    /// Its bits as a single.
    pub fn as_real(self) -> F<'c> {
        self.code.op(Op::BITCAST, &[self.id])
    }

    /// The `bits` of its bits from `at` on, below nought where the highest of them is set.
    pub fn signed_field(self, (at, bits): (i32, i32)) -> I<'c> {
        let whole = self.as_whole();
        let past = 32 - at - bits;
        let high = if past == 0 { whole } else { whole << past };
        high >> (32 - bits)
    }

    /// The `bits` of its bits from `at` on.
    pub fn field(self, (at, bits): (u32, u32)) -> Self {
        let low = if at == 0 { self } else { self >> at };
        if at + bits >= u32::BITS {
            return low;
        }
        low & ((1 << bits) - 1)
    }
}

impl<'c> V2<'c> {
    /// Both as halves in one word, the first low.
    pub fn as_halves(self) -> U<'c> {
        self.code.glsl(GlslStd450::PACK_HALF2X16, &[self.id])
    }
}

/// A variable of a stage's interface: `N` values of kind `K`.
#[derive(Copy, Clone, Debug)]
pub struct Slot<K, const N: usize> {
    variable: Id,
    kind: PhantomData<K>,
}

/// Where in an image a sample is taken.
pub trait Space: Copy + fmt::Debug {
    /// A place in it.
    type Place<'c>: Copy;
    /// Its image's dimensions.
    #[doc(hidden)]
    const DIM: Dim;
    /// Whether it is of layers.
    #[doc(hidden)]
    const ARRAYED: bool;
    #[doc(hidden)]
    fn id(place: Self::Place<'_>) -> Id;
}

macro_rules! spaces {
    ($($(#[$doc:meta])* $name:ident: $place:ident, $dim:ident, $arrayed:literal;)*) => {$(
        $(#[$doc])*
        #[derive(Copy, Clone, Debug)]
        pub struct $name;

        impl Space for $name {
            type Place<'c> = $place<'c>;
            const DIM: Dim = Dim::$dim;
            const ARRAYED: bool = $arrayed;
            fn id(place: $place<'_>) -> Id {
                place.id
            }
        }
    )*};
}

spaces! {
    /// A flat image: how far across and down, each side one long.
    Flat: V2, DIM_2D, false;
    /// Layers of them: the same, then which.
    Layers: V3, DIM_2D, true;
    /// A box: how far along each of its three sides, each one long.
    Solid: V3, DIM_3D, false;
}

/// An image of singles and the sampler it is read through.
#[derive(Copy, Clone, Debug)]
pub struct Texture<S> {
    variable: Id,
    ty: Id,
    halves: bool,
    space: PhantomData<S>,
}

impl<S> Texture<S> {
    /// The same, what is sampled of it exact to a half float's eleven bits at the least, as
    /// all that bytes, ten bits or halves hold is: a device may bring it the sooner.
    #[must_use]
    pub const fn by_halves(self) -> Self {
        Self {
            halves: true,
            ..self
        }
    }
}

/// An image of depths and the sampler it is compared through.
#[derive(Copy, Clone, Debug)]
pub struct Depths {
    variable: Id,
    ty: Id,
}

/// A buffer of so many `N` values of kind `K`.
#[derive(Copy, Clone, Debug)]
pub struct List<K, const N: usize> {
    variable: Id,
    kind: PhantomData<K>,
}

/// A truth a pipeline is made knowing.
#[derive(Copy, Clone, Debug)]
pub struct Switch(Id);

/// One field of a [`Block`]: a number, a run of them, or runs of runs.
pub trait Field {
    /// What its numbers are.
    type Of: Kind;
    /// It as a stage reads it.
    type View<'c>;
    /// Put its numbers into `bytes`, as a device reads them.
    #[doc(hidden)]
    fn put(&self, bytes: &mut [u8]);
    #[doc(hidden)]
    fn view(members: Members<'_>, at: usize) -> Self::View<'_>;
}

macro_rules! fields {
    ($($number:ty: $kind:ident),*) => {$(
        impl Field for $number {
            type Of = $kind;
            type View<'c> = Value<'c, $kind, 1>;
            fn put(&self, bytes: &mut [u8]) {
                for (byte, value) in bytes.iter_mut().zip(self.to_le_bytes()) {
                    *byte = value;
                }
            }
            fn view(members: Members<'_>, at: usize) -> Value<'_, $kind, 1> {
                members.load(at)
            }
        }

        impl<const N: usize> Field for [$number; N] {
            type Of = $kind;
            type View<'c> = Value<'c, $kind, N>;
            fn put(&self, bytes: &mut [u8]) {
                for (number, bytes) in self.iter().zip(bytes.chunks_mut(4)) {
                    number.put(bytes);
                }
            }
            fn view(members: Members<'_>, at: usize) -> Value<'_, $kind, N> {
                members.load(at)
            }
        }

        impl<const N: usize, const M: usize> Field for [[$number; N]; M] {
            type Of = $kind;
            type View<'c> = [Value<'c, $kind, N>; M];
            fn put(&self, bytes: &mut [u8]) {
                for (run, bytes) in self.iter().zip(bytes.chunks_mut(4 * N)) {
                    run.put(bytes);
                }
            }
            fn view(members: Members<'_>, at: usize) -> [Value<'_, $kind, N>; M] {
                core::array::from_fn(|run| members.load(at + run * N))
            }
        }
    )*};
}

fields!(f32: Real, i32: Whole, u32: Word);

/// What a field's numbers are, and how many it has.
#[doc(hidden)]
pub type Numbers = (fn(&Kinds) -> Id, usize);

/// What a pipeline is pushed, by name: what [`block!`](crate::block) makes.
pub trait Block: Copy + 'static {
    /// It as a stage reads it.
    type View<'c>;
    /// Each of its fields, in order.
    #[doc(hidden)]
    const FIELDS: &'static [Numbers];
    #[doc(hidden)]
    fn view(members: Members<'_>) -> Self::View<'_>;
}

/// The members a block's fields are read from, a number each.
#[doc(hidden)]
#[derive(Copy, Clone, Debug)]
pub struct Members<'c> {
    code: Code<'c>,
    block: Option<Id>,
}

impl<'c> Members<'c> {
    fn load<K: Kind, const N: usize>(self, at: usize) -> Value<'c, K, N> {
        let id = self.code.0.write(&mut |f, kinds| {
            let one = K::of(kinds);
            let ty = beside(f.module(), one, N)?;
            let block = self.block.ok_or(BuildError::Unpushed)?;
            let pointer = f.module().pointer(StorageClass::PUSH_CONSTANT, one)?;
            let mut parts = [ty; N];
            for (at, part) in (at..).zip(&mut parts) {
                let at = u32::try_from(at).map_err(|_| BuildError::OutOfMemory)?;
                let at = f.module().uint(at)?;
                let place = f.op(Op::ACCESS_CHAIN, pointer, &[block, at])?;
                *part = f.op(Op::LOAD, one, &[place])?;
            }
            match parts[..] {
                [only] => Ok(only),
                _ => f.op(Op::COMPOSITE_CONSTRUCT, ty, &parts),
            }
        });
        Value {
            code: self.code,
            id,
            kind: PhantomData,
        }
    }
}

/// A structure of singles and words both a program's Rust and its stages know by name.
///
/// ```
/// tairix_spirv::block! {
///     /// What a pass is told.
///     pub struct Told, ToldView {
///         /// Where the eye is.
///         eye: [f32; 3],
///         /// How many seconds have gone by.
///         time: u32,
///     }
/// }
///
/// let told = Told { eye: [0.0, 1.8, 4.0], time: 2 };
/// assert_eq!(told.bytes()[12..], [2, 0, 0, 0]);
/// ```
///
/// `Told` is laid as its fields are, a number after another, and `ToldView` answers each
/// as a stage reads it.
#[macro_export]
macro_rules! block {
    ($(#[$doc:meta])* $vis:vis struct $name:ident, $view:ident {
        $($(#[$told:meta])* $field:ident: $ty:ty),* $(,)?
    }) => {
        $(#[$doc])*
        #[derive(Copy, Clone, Debug, PartialEq)]
        #[repr(C)]
        $vis struct $name {
            $($(#[$told])* $vis $field: $ty,)*
        }

        impl $crate::write::Block for $name {
            type View<'c> = $view<'c>;
            const FIELDS: &'static [$crate::write::Numbers] = &[$((
                <<$ty as $crate::write::Field>::Of as $crate::write::Kind>::of,
                ::core::mem::size_of::<$ty>() / 4,
            )),*];
            fn view(members: $crate::write::Members<'_>) -> $view<'_> {
                $view(members)
            }
        }

        impl $name {
            /// The bytes a device is given it as.
            $vis const BYTES: usize = ::core::mem::size_of::<$name>();

            /// It as a device is given it.
            #[must_use]
            $vis fn bytes(&self) -> [u8; ::core::mem::size_of::<$name>()] {
                let mut bytes = [0; ::core::mem::size_of::<$name>()];
                $(
                    let at = ::core::mem::offset_of!($name, $field);
                    $crate::write::Field::put(&self.$field, &mut bytes[at..]);
                )*
                bytes
            }
        }

        #[doc = concat!("[`", stringify!($name), "`] as a stage reads it.")]
        #[derive(Copy, Clone, Debug)]
        $vis struct $view<'c>($crate::write::Members<'c>);

        impl<'c> $view<'c> {
            $(
                $(#[$told])*
                #[must_use]
                $vis fn $field(self) -> <$ty as $crate::write::Field>::View<'c> {
                    let at = ::core::mem::offset_of!($name, $field) / 4;
                    <$ty as $crate::write::Field>::view(self.0, at)
                }
            )*
        }
    };
}

/// A stage being written: what it is given and what it gives.
#[derive(Debug)]
pub struct Shader {
    module: Result<Builder, BuildError>,
    kinds: Kinds,
    model: ExecutionModel,
    group: [u32; 3],
    slots: Vec<Id>,
    pushed: Option<(TypeId, Id)>,
}

/// The type a refused declaration answers: nothing is ever made of it.
const NOTHING: Id = Id::FIRST;

impl Shader {
    fn new(model: ExecutionModel, group: [u32; 3]) -> Self {
        // The oldest version, which every device takes.
        let begun = Builder::new(Version::OLDEST, 0).and_then(|mut module| {
            module.capability(Capability::SHADER)?;
            let types = Types {
                real: module.float(32)?,
                whole: module.int(32, true)?,
                word: module.int(32, false)?,
                truth: module.boolean()?,
            };
            Ok((module, types))
        });
        let (module, types) = match begun {
            Ok((module, types)) => (Ok(module), types),
            Err(refusal) => {
                let types = Types {
                    real: NOTHING,
                    whole: NOTHING,
                    word: NOTHING,
                    truth: NOTHING,
                };
                (Err(refusal), types)
            }
        };
        Self {
            module,
            kinds: Kinds(types),
            model,
            group,
            slots: Vec::new(),
            pushed: None,
        }
    }

    /// A vertex stage.
    #[must_use]
    pub fn vertex() -> Self {
        Self::new(ExecutionModel::VERTEX, [0; 3])
    }

    /// A fragment stage.
    #[must_use]
    pub fn fragment() -> Self {
        Self::new(ExecutionModel::FRAGMENT, [0; 3])
    }

    /// A compute stage of workgroups `group` invocations along each side.
    #[must_use]
    pub fn compute(group: [u32; 3]) -> Self {
        Self::new(ExecutionModel::GL_COMPUTE, group)
    }

    /// Declare a thing, keeping the first refusal.
    fn declare(
        &mut self,
        declare: impl FnOnce(&mut Builder, &Kinds) -> Result<Id, BuildError>,
    ) -> Id {
        let Ok(module) = &mut self.module else {
            return NOTHING;
        };
        declare(module, &self.kinds).unwrap_or_else(|refusal| {
            self.module = Err(refusal);
            NOTHING
        })
    }

    fn slot<K: Kind, const N: usize>(
        &mut self,
        class: StorageClass,
        (decoration, words): (Decoration, &[u32]),
    ) -> Slot<K, N> {
        let variable = self.declare(|module, kinds| {
            let ty = beside(module, K::of(kinds), N)?;
            module.decorated((class, ty), decoration, words)
        });
        if fallible::try_push(&mut self.slots, variable).is_err() && self.module.is_ok() {
            self.module = Err(BuildError::OutOfMemory);
        }
        Slot {
            variable,
            kind: PhantomData,
        }
    }

    /// What is given at `location`: a vertex's own, or carried from the stage before in
    /// perspective.
    pub fn input<K: Kind, const N: usize>(&mut self, location: u32) -> Slot<K, N> {
        self.slot(StorageClass::INPUT, (Decoration::LOCATION, &[location]))
    }

    /// What is given at `location`, as a primitive's first vertex left it.
    pub fn flat<K: Kind, const N: usize>(&mut self, location: u32) -> Slot<K, N> {
        let slot = self.input(location);
        self.declare(|module, _| {
            module.decorate(slot.variable, Decoration::FLAT, &[])?;
            Ok(slot.variable)
        });
        slot
    }

    /// What is given at `location`.
    pub fn output<K: Kind, const N: usize>(&mut self, location: u32) -> Slot<K, N> {
        self.slot(StorageClass::OUTPUT, (Decoration::LOCATION, &[location]))
    }

    fn built_in<K: Kind, const N: usize>(
        &mut self,
        class: StorageClass,
        which: BuiltIn,
    ) -> Slot<K, N> {
        self.slot(class, (Decoration::BUILT_IN, &[which.0]))
    }

    /// Which vertex this is.
    pub fn vertex_index(&mut self) -> Slot<Whole, 1> {
        self.built_in(StorageClass::INPUT, BuiltIn::VERTEX_INDEX)
    }

    /// Which instance this is.
    pub fn instance_index(&mut self) -> Slot<Whole, 1> {
        self.built_in(StorageClass::INPUT, BuiltIn::INSTANCE_INDEX)
    }

    /// Where a vertex lies in clip space.
    pub fn position(&mut self) -> Slot<Real, 4> {
        self.built_in(StorageClass::OUTPUT, BuiltIn::POSITION)
    }

    /// Where on its target a fragment is, then its depth and one over its `w`.
    pub fn place(&mut self) -> Slot<Real, 4> {
        self.built_in(StorageClass::INPUT, BuiltIn::FRAG_COORD)
    }

    /// Which invocation of a dispatch this is, along each side.
    pub fn invocation(&mut self) -> Slot<Word, 3> {
        self.built_in(StorageClass::INPUT, BuiltIn::GLOBAL_INVOCATION_ID)
    }

    /// Have it be pushed a `B`.
    #[must_use]
    pub fn pushed<B: Block>(mut self) -> Self {
        let fields = B::FIELDS;
        let pushed = self.declare(|module, kinds| {
            let count = fields.iter().map(|&(_, count)| count).sum();
            let mut members = Vec::new();
            if !fallible::reserve(&mut members, count) {
                return Err(BuildError::OutOfMemory);
            }
            for &(of, count) in fields {
                members.extend(core::iter::repeat_n(of(kinds), count));
            }
            module.pushed(&members)
        });
        self.pushed = Some((TypeId::of::<B>(), pushed));
        self
    }

    fn sampled(&mut self, (dim, arrayed): (Dim, bool), depth: bool, binding: u32) -> [Id; 2] {
        let mut ty = NOTHING;
        let variable = self.declare(|module, kinds| {
            let image = module.image(&ImageType {
                sampled: kinds.0.real,
                dim,
                depth: u32::from(depth),
                arrayed,
                multisampled: false,
                storage: false,
                format: ImageFormat::UNKNOWN,
            })?;
            ty = module.sampled_image(image)?;
            module.resource(ty, binding)
        });
        [variable, ty]
    }

    /// The image and its sampler at `binding`.
    pub fn texture<S: Space>(&mut self, binding: u32) -> Texture<S> {
        let [variable, ty] = self.sampled((S::DIM, S::ARRAYED), false, binding);
        Texture {
            variable,
            ty,
            halves: false,
            space: PhantomData,
        }
    }

    /// The flat image of depths and the sampler comparing them at `binding`.
    pub fn depths(&mut self, binding: u32) -> Depths {
        let [variable, ty] = self.sampled((Dim::DIM_2D, false), true, binding);
        Depths { variable, ty }
    }

    /// The buffer at `binding` of so many `N` values of kind `K`, a power of two of them
    /// to each, `written` where the stage writes any.
    pub fn list<K: Kind, const N: usize>(&mut self, binding: u32, written: bool) -> List<K, N> {
        let variable = self.declare(|module, kinds| {
            let ty = beside(module, K::of(kinds), N)?;
            let stride = u32::try_from(4 * N).map_err(|_| BuildError::OutOfMemory)?;
            module.buffer((ty, stride), (binding, written))
        });
        List {
            variable,
            kind: PhantomData,
        }
    }

    /// The truth numbered `number`, off unless a pipeline is made with it on.
    pub fn switch(&mut self, number: u32) -> Switch {
        Switch(self.declare(|module, kinds| {
            let truth = kinds.0.truth;
            let switch = module.declare(Op::SPEC_CONSTANT_FALSE, Some(truth), &[])?;
            module.decorate(switch, Decoration::SPEC_ID, &[number])?;
            Ok(switch)
        }))
    }

    /// The stage whose body is `body`, its entry point `main`.
    ///
    /// # Errors
    ///
    /// The first refusal met, of what it declared or of its body, and the validator's.
    pub fn main(self, body: impl for<'c> FnOnce(Code<'c>)) -> Result<Admitted, BuildError> {
        let Self {
            module,
            kinds,
            model,
            group,
            slots,
            pushed,
        } = self;
        let mut module = module?;
        let (void, main) = (module.void()?, module.id()?);
        module.define(main, void, &[], |function, _| {
            let writing = Main {
                function: RefCell::new(function),
                kinds,
                pushed,
                refused: Cell::new(None),
            };
            body(Code(&writing));
            if let Some(refusal) = writing.refused.get() {
                return Err(refusal);
            }
            let function = writing.function.into_inner();
            function.emit(Op::RETURN, &[])
        })?;
        module.entry_point(model, main, "main", &slots)?;
        if model == ExecutionModel::FRAGMENT {
            module.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
        }
        if model == ExecutionModel::GL_COMPUTE {
            module.execution_mode(main, ExecutionMode::LOCAL_SIZE, &group)?;
        }
        module.finish()
    }
}
