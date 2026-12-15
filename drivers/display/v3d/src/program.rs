//! A compiled program: the words a QPU runs, the uniform stream it reads and
//! what a dispatch of it needs.

use alloc::vec::Vec;

pub use tairix_shaderir::ir::Binding;

/// The most instructions a program holds: with [`MAX_UNIFORMS`], what one
/// compile sandbox's answer carries.
pub const MAX_INSTRUCTIONS: usize = 1 << 19;

/// The most uniform-stream entries a program holds.
pub const MAX_UNIFORMS: usize = 1 << 18;

/// The lanes a QPU thread runs together: a batch.
pub const LANES: u32 = 16;

/// The most invocations a workgroup holds: the payload's index bits.
pub const MAX_WORKGROUP_INVOCATIONS: u32 = 256;

/// The invocations a workgroup of `size` holds, where they are from one to
/// [`MAX_WORKGROUP_INVOCATIONS`].
#[must_use]
pub fn invocations(size: [u32; 3]) -> Option<u32> {
    size.iter()
        .try_fold(1u32, |all, &n| all.checked_mul(n))
        .filter(|n| (1..=MAX_WORKGROUP_INVOCATIONS).contains(n))
}

/// The bits of a compute payload's last word holding an invocation's index in
/// its workgroup of `invocations`, at least six: the workgroup's place in its
/// supergroup lies in the bits from sixteen up to them.
#[must_use]
pub const fn index_bits(invocations: u32) -> u32 {
    let least = if invocations < 64 { 64 } else { invocations };
    least.next_power_of_two().trailing_zeros()
}

/// The bytes one word of every lane of a batch takes in scratch: a slot.
pub const SLOT_BYTES: u32 = LANES * 4;

/// The most workgroup memory a workgroup takes.
pub const MAX_WORKGROUP_BYTES: u32 = 16 << 10;

/// The most bytes of registers and scratch one invocation holds.
pub const MAX_INVOCATION_BYTES: u32 = 16 << 10;

/// The most scratch a thread takes: its lanes', each what an invocation holds
/// beside its lane of every register a thread of the fewest threads reaches.
pub const MAX_SCRATCH_BYTES: u32 =
    LANES * (MAX_INVOCATION_BYTES - Threads::Two.registers() as u32 * 4);

/// The bytes of a context's discard region: the widest TMU access.
pub const DISCARD_BYTES: u32 = 16;

/// The bytes past a program's last instruction the QPU may fetch ahead.
pub const PREFETCH_BYTES: u32 = 8;

/// The register-file registers at entry holding a compute dispatch's payload:
/// the workgroup's x and y in the job's slab, and its z there, its place in
/// its supergroup and the invocation's index.
pub const PAYLOAD: [u8; 2] = [0, 2];

/// The threads a QPU's thread index counts, the most it runs, whatever the
/// program runs as: scratch holds a thread's for each of them on every QPU.
pub const THREAD_SLOTS: u32 = Threads::Four.count();

/// How many threads share a QPU while the program runs.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum Threads {
    /// Two, each with 64 register-file registers.
    Two,
    /// Four, each with 32.
    Four,
}

impl Threads {
    /// How many.
    #[must_use]
    pub const fn count(self) -> u32 {
        match self {
            Self::Two => 2,
            Self::Four => 4,
        }
    }

    /// The register-file registers each thread reaches.
    #[must_use]
    pub const fn registers(self) -> u8 {
        match self {
            Self::Two => 64,
            Self::Four => 32,
        }
    }

    /// The words a thread's TMU output queue holds: sixteen shared by the
    /// threads.
    #[must_use]
    pub const fn queue_words(self) -> u32 {
        16 / self.count()
    }
}

/// An axis of a dispatch's grid of workgroups.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum Axis {
    /// x.
    X,
    /// y.
    Y,
    /// z.
    Z,
}

/// One entry of the uniform stream: a word the program reads, a constant or a
/// value the driver supplies when it dispatches the program.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum Uniform {
    /// The word itself.
    Constant(u32),
    /// The push constants' word at this byte offset.
    Push(u32),
    /// The address of the push constants' copy in memory.
    PushAddress,
    /// The bytes of push constants the dispatch gives.
    PushRange,
    /// The address of a binding's descriptor: the binding by its place in
    /// [`Program::bindings`], then the descriptor.
    Address {
        /// The binding.
        binding: u32,
        /// The descriptor.
        element: u32,
    },
    /// The bytes of a binding's descriptor's range.
    Range {
        /// The binding.
        binding: u32,
        /// The descriptor.
        element: u32,
    },
    /// The dispatch's workgroups along an axis.
    Workgroups(Axis),
    /// The id along an axis of the first workgroup of the job running: a
    /// dispatch too large for one job runs as several, each a slab of its
    /// grid whose ids the payload counts from zero.
    WorkgroupBase(Axis),
    /// The address of workgroup memory: each workgroup of the job running
    /// takes [`Program::workgroup_bytes`] of it, in the order of its place in
    /// the job's slab, x fastest.
    WorkgroupMemory,
    /// The address of thread 0's scratch; each further thread's is
    /// [`Program::scratch_bytes`] on.
    Scratch,
    /// [`Program::scratch_bytes`].
    ScratchStride,
    /// The address of the context's [`DISCARD_BYTES`] of discard region,
    /// where a lane that must not access memory sends its access: every lane
    /// issues one, so each reads back a word of its own context.
    Discard,
}

/// A compiled compute program.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Program {
    /// Its instructions.
    pub code: Vec<u64>,
    /// The uniform stream, in the order the program reads it.
    pub uniforms: Vec<Uniform>,
    /// The threads it runs as.
    pub threads: Threads,
    /// Whether it runs to its end with no thread switch before the last: its
    /// first thread switch ends it.
    pub single_segment: bool,
    /// The bindings its uniforms name, by set and number.
    pub bindings: Vec<Binding>,
    /// Its workgroup's size.
    pub workgroup_size: [u32; 3],
    /// The workgroup memory each workgroup takes, in bytes.
    pub workgroup_bytes: u32,
    /// The scratch each thread takes, in bytes: a whole number of slots.
    pub scratch_bytes: u32,
}
