//! Voice generators (PRM 4, the Sound system): the header `SoundChannels`
//! calls a voice through, and its entries called as the channel handler
//! calls them — a built-in voice's as its Rust, a guest's through the
//! processor with the return address on its stack.
//!
//! A built-in voice's header is guest code too: each entry branches to a
//! stub that takes the header's address in R5, calls the voice module's
//! routine for the entry, and returns as a generator returns, so code that
//! reaches a header however it can is served as RISC OS would serve it.

use alloc::vec::Vec;

use tairix_riscos_arm::instruction::{
    BlockMode, BlockOp, BranchOp, DataOp, Immediate, Index, Offset, Op, Operand, TransferOp,
};
use tairix_riscos_arm::reg::{Reg, RegList};
use tairix_riscos_kernel::memory::{Bits, MemoryError};
use tairix_riscos_kernel::module::{instruction, Builtin};
use tairix_riscos_kernel::os::{len32, Entry, Fail, Os, Regs, Target};

/// The entries' offsets in a header.
pub(crate) mod entry {
    /// A sound carrying on.
    pub(crate) const FILL: u32 = 0;
    /// A sound changed smoothly.
    pub(crate) const UPDATE: u32 = 4;
    /// A sound started.
    pub(crate) const GATE_ON: u32 = 8;
    /// A sound stopped.
    pub(crate) const GATE_OFF: u32 = 12;
    /// A channel attached.
    pub(crate) const INSTANTIATE: u32 = 16;
    /// A channel detached.
    pub(crate) const FREE: u32 = 20;
    /// The word giving the name's offset from the header.
    pub(crate) const NAME: u32 = 28;
}

/// The flag byte's bits a generator returns and `SoundChannels` keeps.
pub(crate) mod flag {
    /// A gate off pending.
    pub(crate) const QUIET: u8 = 1 << 7;
    /// A gate on pending.
    pub(crate) const KILL: u8 = 1 << 6;
    /// A smooth change pending.
    pub(crate) const INITIALISE: u8 = 1 << 5;
    /// A fill pending.
    pub(crate) const FILL: u8 = 1 << 4;
    /// Sounding.
    pub(crate) const ACTIVE: u8 = 1 << 3;
    /// The buffers left to flush.
    pub(crate) const FLUSH: u8 = 3;
    /// What a buffer's flag byte is once a voice stops: two buffers of
    /// silence before the channel rests.
    pub(crate) const STOPPED: u8 = 2;
}

/// What a buffer fill hands a generator: R6 to R12.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Fill {
    /// The entry, one of [`entry`]'s fill entries.
    pub(crate) entry: u32,
    /// R6: the configuration word, its top bit set where it changed.
    pub(crate) config: u32,
    /// R7: the channel, from 0.
    pub(crate) channel: u32,
    /// R8: the sample period in microseconds.
    pub(crate) period: u32,
    /// R9: the channel's control block.
    pub(crate) sccb: u32,
    /// R10: the buffer's end.
    pub(crate) end: u32,
    /// R11: the step between the channel's samples, the channels.
    pub(crate) step: u32,
    /// R12: the channel's first sample.
    pub(crate) start: u32,
}

impl Fill {
    /// The registers a generator is entered with.
    fn regs(&self) -> Regs {
        let mut regs = Regs::default();
        regs.r[6..13].copy_from_slice(&[
            self.config,
            self.channel,
            self.period,
            self.sccb,
            self.end,
            self.step,
            self.start,
        ]);
        regs
    }

    /// A fill as the registers `regs` give it, at `entry`.
    pub(crate) const fn from_regs(entry: u32, regs: &Regs) -> Self {
        Self {
            entry,
            config: regs.r[6],
            channel: regs.r[7],
            period: regs.r[8],
            sccb: regs.r[9],
            end: regs.r[10],
            step: regs.r[11],
            start: regs.r[12],
        }
    }
}

/// A built-in voice: its name, and its fill entries in Rust, each giving the
/// flag byte.
pub(crate) struct BuiltinVoice {
    /// Its name.
    pub(crate) name: &'static str,
    /// Its fill entries.
    pub(crate) fill: fn(&mut Os<'_>, &Fill) -> Result<u8, Fail>,
}

/// A generator `SoundChannels` calls.
#[derive(Clone, Copy)]
pub(crate) enum Generator {
    /// A built-in voice.
    Builtin(&'static BuiltinVoice),
    /// A guest's, under the profile its installer ran under.
    Guest {
        /// Its header's address.
        address: u32,
        /// The profile.
        bits: Bits,
    },
}

impl Generator {
    /// The flag byte `fill`'s entry returns.
    ///
    /// # Errors
    ///
    /// What the generator's code meets.
    pub(crate) fn fill(self, os: &mut Os<'_>, fill: &Fill) -> Result<u8, Fail> {
        match self {
            Self::Builtin(voice) => (voice.fill)(os, fill),
            Self::Guest { address, bits } => {
                let mut regs = fill.regs();
                let target = Target {
                    address: address.wrapping_add(fill.entry),
                    bits,
                };
                os.call_stacked(target, &mut regs, Entry::Irq)?;
                Ok(regs.r[0].to_le_bytes()[0])
            }
        }
    }

    /// Whether the generator takes `channel`, from 0.
    ///
    /// # Errors
    ///
    /// What the generator's code meets.
    pub(crate) fn instantiate(self, os: &mut Os<'_>, channel: u32) -> Result<bool, Fail> {
        match self {
            Self::Builtin(_) => Ok(true),
            Self::Guest { address, bits } => {
                let regs = attach(os, address, bits, entry::INSTANTIATE, channel)?;
                Ok(regs.r[0] == channel)
            }
        }
    }

    /// `channel`, from 0, let go of.
    ///
    /// # Errors
    ///
    /// What the generator's code meets.
    pub(crate) fn free(self, os: &mut Os<'_>, channel: u32) -> Result<(), Fail> {
        if let Self::Guest { address, bits } = self {
            attach(os, address, bits, entry::FREE, channel)?;
        }
        Ok(())
    }
}

/// A guest generator's `entry`, an attachment's, called for `channel` in
/// Supervisor mode with the generator in R5: the registers it left.
fn attach(
    os: &mut Os<'_>,
    address: u32,
    bits: Bits,
    entry: u32,
    channel: u32,
) -> Result<Regs, Fail> {
    let mut regs = Regs::default();
    regs.r[0] = channel;
    regs.r[5] = address;
    let target = Target {
        address: address.wrapping_add(entry),
        bits,
    };
    os.call_stacked(target, &mut regs, Entry::Supervisor)?;
    Ok(regs)
}

/// A voice module's six routines, one for each entry, in [`entry`]'s order.
pub(crate) const ROUTINES: usize = 6;
/// A header's words.
const HEADER_WORDS: usize = 8;
/// A stub's words: the header's address, the call, the return.
const STUB_WORDS: usize = 3;
/// A voice's words before its name.
const BEFORE_NAME: usize = HEADER_WORDS + ROUTINES * STUB_WORDS;

/// The words of a voice's header, stubs and name, `name` as it ends.
fn voice_words(name: &str) -> usize {
    BEFORE_NAME + name.len() / 4 + 1
}

/// Where voice `index` of `voices` begins in its module's code, in words.
fn voice_start(voices: &[&BuiltinVoice], index: usize) -> usize {
    voices[..index]
        .iter()
        .map(|voice| voice_words(voice.name))
        .sum()
}

/// The guest code of a module whose voices are `voices`: for each, its
/// header, its stubs and its name, the routines' first entry `first` bytes
/// from the code's start.
///
/// # Errors
///
/// `HostFull` where an entry lies beyond a branch's reach.
pub(crate) fn emit(voices: &[&BuiltinVoice], first: i32) -> Result<Vec<u32>, MemoryError> {
    let total = voice_start(voices, voices.len());
    let mut words = Vec::new();
    words.try_reserve_exact(total)?;
    for (index, voice) in voices.iter().enumerate() {
        let header = voice_start(voices, index);
        for routine in 0..ROUTINES {
            let stub = header + HEADER_WORDS + routine * STUB_WORDS;
            words.push(branch(BranchOp::B, header + routine, byte_offset(stub)?)?);
        }
        words.push(pop_pc()?);
        words.push(len32(BEFORE_NAME * 4));
        for routine in 0..ROUTINES {
            let stub = header + HEADER_WORDS + routine * STUB_WORDS;
            words.push(header_address(stub, header)?);
            let entry = first
                .checked_add(byte_offset(routine * 2)?)
                .ok_or(MemoryError::HostFull)?;
            words.push(branch(BranchOp::Bl, stub + 1, entry)?);
            words.push(if routine < 4 {
                pop_pc()?
            } else {
                load_pc_popping()?
            });
        }
        let mut name = Vec::new();
        name.try_reserve_exact(voice_words(voice.name) * 4 - BEFORE_NAME * 4)?;
        name.extend_from_slice(voice.name.as_bytes());
        name.resize(voice_words(voice.name) * 4 - BEFORE_NAME * 4, 0);
        words.extend(
            name.as_chunks::<4>()
                .0
                .iter()
                .map(|&bytes| u32::from_le_bytes(bytes)),
        );
    }
    Ok(words)
}

/// A byte offset from the code's start as an `i32`.
fn byte_offset(word: usize) -> Result<i32, MemoryError> {
    word.checked_mul(4)
        .and_then(|bytes| i32::try_from(bytes).ok())
        .ok_or(MemoryError::HostFull)
}

/// A branch from word `from` to `target` bytes from the code's start.
fn branch(op: BranchOp, from: usize, target: i32) -> Result<u32, MemoryError> {
    let offset = target - (byte_offset(from)? + 8);
    instruction(Op::Branch { op, offset })
}

/// `SUB R5, PC, #…` at word `at`: the address of the header at word
/// `header`.
fn header_address(at: usize, header: usize) -> Result<u32, MemoryError> {
    let back = (at - header) * 4 + 8;
    let value = u8::try_from(back).map_err(|_| MemoryError::HostFull)?;
    instruction(Op::Data {
        op: DataOp::Sub,
        s: false,
        rd: Reg::field(5),
        rn: Reg::PC,
        operand: Operand::Immediate(Immediate { value, rotation: 0 }),
    })
}

/// `LDMFD R13!, {PC}`: a fill entry's return.
fn pop_pc() -> Result<u32, MemoryError> {
    instruction(Op::Block {
        op: BlockOp::Ldm,
        rn: Reg::SP,
        mode: BlockMode::IncrementAfter,
        writeback: true,
        user: false,
        list: RegList(1 << 15),
    })
}

/// `LDR PC, [R13], #4`: an attachment entry's return.
fn load_pc_popping() -> Result<u32, MemoryError> {
    instruction(Op::Transfer {
        op: TransferOp::Ldr,
        rt: Reg::PC,
        rn: Reg::SP,
        up: true,
        offset: Offset::Immediate(4),
        index: Index::PostIndexed,
    })
}

/// The voice of `voices` whose header R5 holds in a routine of `module`'s,
/// or none: a stub of no voice of the module's reached it.
fn reached(
    os: &mut Os<'_>,
    module: &'static Builtin,
    voices: &[&'static BuiltinVoice],
    regs: &Regs,
) -> Option<&'static BuiltinVoice> {
    let code = os.guest_code_of(module)?;
    let offset = usize::try_from(regs.r[5].wrapping_sub(code)).ok()?;
    (0..voices.len())
        .find(|&index| voice_start(voices, index) * 4 == offset)
        .map(|index| voices[index])
}

/// A voice module's routine for fill entry `entry`, reached through a stub
/// with the voice's header in R5: the voice's flag byte in R0.
///
/// # Errors
///
/// What the voice meets.
pub(crate) fn routine(
    os: &mut Os<'_>,
    regs: &mut Regs,
    module: &'static Builtin,
    voices: &[&'static BuiltinVoice],
    entry: u32,
) -> Result<(), Fail> {
    match entry {
        entry::INSTANTIATE | entry::FREE => Ok(()),
        _ => {
            if let Some(voice) = reached(os, module, voices, regs) {
                regs.r[0] = u32::from((voice.fill)(os, &Fill::from_regs(entry, regs))?);
            }
            Ok(())
        }
    }
}

/// The address of voice `index`'s header in `module`'s code, while the
/// module is active.
pub(crate) fn header_of(
    os: &Os<'_>,
    module: &'static Builtin,
    voices: &[&BuiltinVoice],
    index: usize,
) -> Option<u32> {
    Some(
        os.guest_code_of(module)?
            .wrapping_add(len32(voice_start(voices, index) * 4)),
    )
}
