//! The scalars of a value one TMU access moves together (`plans/GPU.md` GP9.13):
//! the words that lie in one block of memory, and the halves that are a word's.
//!
//! An access of several words stays in the block it starts in, coming round to its
//! start past its end, so words are joined only where a pointer's steps tell, for
//! every lane, that one block holds them.

use alloc::vec::Vec;

use tairix_inline::ArrayVec;
use tairix_shaderir::ir::{Inst, Plan, Reg, Root, Shader, Step, VIRTUAL};

use super::{filled, push, Refusal, Unsupported};
use crate::program::Threads;
use crate::texture::{block_step, AccessType, ACCESS_BLOCK_BYTES};

/// The bytes of a 16-bit scalar and of a 32-bit one.
pub(super) const HALF_BYTES: u32 = 2;
pub(super) const WORD_BYTES: u32 = 4;

/// The most words an access moves.
pub(super) const MOST_WORDS: usize = 4;

/// What is known of how far into its block a byte lies: what is left of it over
/// a power of two, a block's bytes at most.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) struct Place {
    over: u32,
    left: u32,
}

impl Place {
    /// Nothing.
    pub(super) const ANYWHERE: Self = Self { over: 1, left: 0 };

    /// `byte` from a block's start.
    pub(super) const fn at(byte: u32) -> Self {
        Self {
            over: ACCESS_BLOCK_BYTES,
            left: byte % ACCESS_BLOCK_BYTES,
        }
    }

    /// `bytes` on.
    pub(super) const fn ahead(self, bytes: u32) -> Self {
        Self {
            over: self.over,
            left: (self.left + bytes % self.over) % self.over,
        }
    }

    /// Any number of steps of `stride` bytes on, or back.
    pub(super) const fn stepped(self, stride: u32) -> Self {
        let step = block_step(stride);
        let over = if step < self.over { step } else { self.over };
        Self {
            over,
            left: self.left % over,
        }
    }

    /// Whether a scalar of `bytes` bytes, a power of two, is known to lie a whole
    /// number of its bytes in.
    pub(super) const fn aligns(self, bytes: u32) -> bool {
        self.over >= bytes && self.left.is_multiple_of(bytes)
    }

    /// How many bytes from here on are known to lie in the block it does.
    const fn room(self) -> u32 {
        self.over - self.left
    }
}

/// One scalar of a value a buffer's access moves: the value's word holding it,
/// and its first byte past the pointer and its bytes there.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) struct Part {
    pub word: u32,
    pub byte: u32,
    pub bytes: u32,
}

/// What a word of memory holds of a value.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum Holds {
    /// This word of it.
    Word(u32),
    /// The 16-bit scalar this word of it is, in one half alone.
    Half(u32),
    /// The 16-bit scalars these two words of it are, in its low half and its high.
    Halves([u32; 2]),
}

/// What one access moves: words lying together in one block, or a scalar alone.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Access {
    /// Its first byte past the pointer.
    pub byte: u32,
    /// What each word of memory it moves holds.
    pub holds: ArrayVec<Holds, MOST_WORDS>,
}

impl Access {
    /// That of `holds` alone, at `byte`.
    fn new(byte: u32, holds: Holds) -> Result<Self, Refusal> {
        let mut words = ArrayVec::new();
        words.try_push(holds).map_err(|_| Refusal::Malformed)?;
        Ok(Self { byte, holds: words })
    }

    /// The words of memory it moves, the last in part where it moves a half alone.
    pub(super) fn words(&self) -> u32 {
        self.ty().words().into()
    }

    /// The bytes the end of a buffer never parts: a word, or a half alone.
    pub(super) fn unit(&self) -> u32 {
        match *self.holds {
            [Holds::Half(_)] => HALF_BYTES,
            _ => WORD_BYTES,
        }
    }

    /// The bytes it moves.
    pub(super) fn bytes(&self) -> u32 {
        self.words() * self.unit()
    }

    /// What the TMU is told it moves.
    pub(super) fn ty(&self) -> AccessType {
        match *self.holds {
            [Holds::Half(_)] => AccessType::Half,
            [] | [_] => AccessType::Word,
            [_, _] => AccessType::Pair,
            [_, _, _] => AccessType::Three,
            [_, _, _, _, ..] => AccessType::Four,
        }
    }
}

/// The accesses that move `parts` of a value through a pointer known to lie at
/// `place`, each of `most` words at most.
pub(super) fn accesses(
    mut parts: Vec<Part>,
    place: Place,
    most: usize,
) -> Result<Vec<Access>, Refusal> {
    parts.sort_unstable_by_key(|part| part.byte);
    let mut out: Vec<Access> = Vec::new();
    let mut rest = parts.as_slice();
    while let [part, after @ ..] = rest {
        let aligned = place.ahead(part.byte).aligns(WORD_BYTES);
        let beside = |next: &Part| {
            next.bytes == HALF_BYTES && part.byte.checked_add(HALF_BYTES) == Some(next.byte)
        };
        let (holds, after) = match after {
            _ if part.bytes == WORD_BYTES => (Holds::Word(part.word), after),
            [next, after @ ..] if aligned && beside(next) => {
                (Holds::Halves([part.word, next.word]), after)
            }
            _ => (Holds::Half(part.word), after),
        };
        rest = after;
        let whole = aligned && !matches!(holds, Holds::Half(_));
        if let Some(last) = out.last_mut().filter(|_| whole) {
            let end = last.byte.checked_add(last.bytes());
            let follows = last.unit() == WORD_BYTES && end == Some(part.byte);
            let room = place.ahead(last.byte).room();
            if follows && last.bytes() < room && last.holds.len() < most {
                last.holds.try_push(holds).map_err(|_| Refusal::Malformed)?;
                continue;
            }
        }
        push(&mut out, Access::new(part.byte, holds)?)?;
    }
    Ok(out)
}

/// The most words a store's access moves of a program running as `threads`: their
/// writes and the one that issues it are no more than a thread's share of the
/// TMU's input queue.
pub(super) fn most_stored(threads: Threads) -> usize {
    let writes = usize::try_from(threads.access_writes()).unwrap_or(usize::MAX);
    MOST_WORDS.min(writes.saturating_sub(1))
}

/// How many scalars `plan` moves.
const fn scalars(plan: &Plan) -> usize {
    match *plan {
        Plan::Words(words) => words as usize,
        Plan::Scalars {
            scalars: (from, to),
            ..
        } => to.saturating_sub(from) as usize,
    }
}

/// Each scalar `plan` moves.
pub(super) fn parts(shader: &Shader, plan: &Plan) -> Result<Vec<Part>, Refusal> {
    let mut out = Vec::new();
    match *plan {
        Plan::Words(n) => {
            for word in 0..n {
                let part = Part {
                    word,
                    byte: word * WORD_BYTES,
                    bytes: WORD_BYTES,
                };
                push(&mut out, part)?;
            }
        }
        Plan::Scalars { scalars, .. } => {
            let laid = shader
                .scalars
                .get(scalars.0 as usize..scalars.1 as usize)
                .ok_or(Refusal::Malformed)?;
            for scalar in laid {
                let bytes = match scalar.bits {
                    16 => HALF_BYTES,
                    32 => WORD_BYTES,
                    _ => return Err(Refusal::Unsupported(Unsupported::Wide)),
                };
                let part = Part {
                    word: scalar.word,
                    byte: scalar.byte,
                    bytes,
                };
                push(&mut out, part)?;
            }
        }
    }
    Ok(out)
}

/// What is known of the byte each of a shader's virtual words names, where it is a
/// pointer's offset.
pub(super) struct Places(Vec<Place>);

impl Places {
    /// Those of `shader`, whose virtuals take `words` words.
    pub(super) fn of(shader: &Shader, words: u32) -> Result<Self, Refusal> {
        let mut places = Self(filled(words as usize, Place::ANYWHERE)?);
        for inst in shader.blocks.iter().flat_map(|block| &block.insts) {
            let Inst::Chain { dst, base, steps } = *inst else {
                continue;
            };
            let steps = shader
                .steps
                .get(steps.0 as usize..steps.1 as usize)
                .ok_or(Refusal::Malformed)?;
            let from = places.pointer(shader, base);
            let to = steps.iter().fold(from, |place, step| match *step {
                Step::Bytes(bytes) => place.ahead(bytes),
                Step::Index { stride, .. } => place.stepped(stride),
                Step::Element { .. } => place,
            });
            let slot = Self::offset(dst).and_then(|at| at.checked_sub(VIRTUAL));
            *slot
                .and_then(|at| places.0.get_mut(at as usize))
                .ok_or(Refusal::Malformed)? = to;
        }
        Ok(places)
    }

    /// The slot holding the offset of the pointer `ptr`, past its element's.
    fn offset(ptr: Reg) -> Option<u32> {
        ptr.slot().checked_add(1)
    }

    /// Of the byte the pointer `ptr` names: nothing of one no chain has made yet.
    pub(super) fn pointer(&self, shader: &Shader, ptr: Reg) -> Place {
        let known = Self::offset(ptr).and_then(|slot| {
            if ptr.is_constant() {
                return shader.constants.get(slot as usize).copied().map(Place::at);
            }
            let at = slot.checked_sub(VIRTUAL)?;
            self.0.get(at as usize).copied()
        });
        known.unwrap_or(Place::ANYWHERE)
    }

    /// Whether storing through `inst` joins words, each access moving `most` at
    /// most: what it does where a lane's end past its buffer is then apart. Every
    /// scalar looked at is one fewer of `room`.
    pub(super) fn joins(
        &self,
        shader: &Shader,
        inst: &Inst,
        (most, room): (usize, &mut usize),
    ) -> Result<bool, Refusal> {
        let Inst::Store {
            root: Root::Binding(_),
            ptr,
            plan,
            ..
        } = *inst
        else {
            return Ok(false);
        };
        let plan = shader.plans.get(plan as usize).ok_or(Refusal::Malformed)?;
        *room = room.checked_sub(scalars(plan)).ok_or(Refusal::Budget)?;
        let accesses = accesses(parts(shader, plan)?, self.pointer(shader, ptr), most)?;
        Ok(accesses.iter().any(|access| access.words() > 1))
    }
}

#[cfg(test)]
#[path = "runs_tests.rs"]
mod tests;
