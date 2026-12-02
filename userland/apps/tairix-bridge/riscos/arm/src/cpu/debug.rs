//! The processor's debug unit: code breakpoints and stepping, which stop a
//! run at an instruction boundary as an in-circuit emulator stops a core,
//! and the stop a watched access the bus saw makes there. A processor
//! without one pays a test of an empty slot per instruction.

use alloc::vec::Vec;

use crate::bus::Watched;
use crate::psr::Bank;

/// Why the unit stopped a run, with the instruction at the PC not begun.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Halt {
    /// A code breakpoint at the PC.
    Breakpoint,
    /// The end of a step.
    Stepped,
    /// A watched access since the boundary before, which the bus saw.
    Watched(Watched),
    /// A stop was asked for.
    Requested,
}

/// How a run goes on until something stops it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Stepping {
    /// Until a breakpoint, a watch or a request.
    Run,
    /// One instruction.
    Step,
    /// Until the PC is `pc` in a mode of `bank` with R13 at or above `sp`.
    Until {
        /// The address.
        pc: u32,
        /// The register bank.
        bank: Bank,
        /// The lowest R13.
        sp: u32,
    },
    /// Until the instruction after a return in a mode of `bank` with R13 at
    /// or above `sp`: R14 moved to the PC, or the PC loaded from a stack R13
    /// addresses or together with R13, as an APCS frame returns.
    Out {
        /// The register bank.
        bank: Bank,
        /// The lowest R13.
        sp: u32,
    },
}

/// How the run goes on, with what each way keeps from one boundary to the
/// next.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Going {
    Run,
    /// One instruction, `begun` once it has.
    Step {
        begun: bool,
    },
    Until {
        pc: u32,
        bank: Bank,
        sp: u32,
    },
    /// `returned` where the instruction before returned.
    Out {
        bank: Bank,
        sp: u32,
        returned: bool,
    },
}

impl Going {
    const fn new(stepping: Stepping) -> Self {
        match stepping {
            Stepping::Run => Self::Run,
            Stepping::Step => Self::Step { begun: false },
            Stepping::Until { pc, bank, sp } => Self::Until { pc, bank, sp },
            Stepping::Out { bank, sp } => Self::Out {
                bank,
                sp,
                returned: false,
            },
        }
    }

    const fn stepping(self) -> Stepping {
        match self {
            Self::Run => Stepping::Run,
            Self::Step { .. } => Stepping::Step,
            Self::Until { pc, bank, sp } => Stepping::Until { pc, bank, sp },
            Self::Out { bank, sp, .. } => Stepping::Out { bank, sp },
        }
    }
}

/// What the unit keeps for the code it runs rather than for the debugger:
/// how that code goes on, and the breakpoint it is passing. It is set aside
/// with the code while other code runs in its place.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Thread {
    going: Going,
    /// The PC a resume begins at, whose breakpoint the first boundary
    /// passes.
    resume: Option<u32>,
}

impl Thread {
    /// Code nothing steps.
    pub const RUNNING: Self = Self {
        going: Going::Run,
        resume: None,
    };

    /// The stepping a debugger set let go; a breakpoint being passed is
    /// still passed.
    #[must_use]
    pub const fn released(self) -> Self {
        Self {
            going: Going::Run,
            resume: self.resume,
        }
    }
}

/// A debug unit.
#[derive(Debug)]
pub struct DebugUnit {
    /// The breakpoints' addresses, ascending, none twice.
    breakpoints: Vec<u32>,
    thread: Thread,
    requested: bool,
    /// Whether the boundary last judged was a resume's, its breakpoint
    /// passed.
    passed: bool,
}

impl Default for DebugUnit {
    fn default() -> Self {
        Self::new()
    }
}

impl DebugUnit {
    /// A unit with nothing set, running.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            breakpoints: Vec::new(),
            thread: Thread::RUNNING,
            requested: false,
            passed: false,
        }
    }

    /// Breaks at each of `addresses` and nowhere else, holding them in the
    /// room they came in.
    pub fn set_breakpoints(&mut self, mut addresses: Vec<u32>) {
        addresses.sort_unstable();
        addresses.dedup();
        self.breakpoints = addresses;
    }

    /// Whether a breakpoint is set at `address`.
    #[must_use]
    pub fn breaks_at(&self, address: u32) -> bool {
        self.breakpoints.binary_search(&address).is_ok()
    }

    /// How the run goes on.
    #[must_use]
    pub const fn stepping(&self) -> Stepping {
        self.thread.going.stepping()
    }

    /// Whether the boundary the unit last judged was the one a resume began
    /// at, where its breakpoint was passed: the instruction there was
    /// stopped at already.
    #[must_use]
    pub const fn passing(&self) -> bool {
        self.passed
    }

    /// The run goes on from `pc` as `stepping` says, the breakpoint at `pc`
    /// passed once.
    pub const fn resume(&mut self, pc: u32, stepping: Stepping) {
        self.thread = Thread {
            going: Going::new(stepping),
            resume: Some(pc),
        };
        self.requested = false;
    }

    /// The run goes on as `stepping` says from where the processor stands,
    /// no breakpoint passed: for a stop within an instruction, so a step
    /// ends at the next boundary.
    pub const fn go_on(&mut self, stepping: Stepping) {
        let going = match Going::new(stepping) {
            Going::Step { .. } => Going::Step { begun: true },
            going => going,
        };
        self.thread = Thread {
            going,
            resume: None,
        };
    }

    /// The running code's part taken off, the unit left running other code
    /// unstepped.
    pub const fn park(&mut self) -> Thread {
        core::mem::replace(&mut self.thread, Thread::RUNNING)
    }

    /// `thread` put back as the code it was taken from runs again.
    pub const fn unpark(&mut self, thread: Thread) {
        self.thread = thread;
    }

    /// The run stops at the next boundary.
    pub const fn request(&mut self) {
        self.requested = true;
    }

    /// A debugger's hold let go: no step under way and no stop asked, so the
    /// run stops at breakpoints only. A breakpoint being passed is still
    /// passed.
    pub const fn release(&mut self) {
        self.thread = self.thread.released();
        self.requested = false;
    }

    /// Whether the processor need report its returns.
    pub(crate) const fn wants_returns(&self) -> bool {
        matches!(self.thread.going, Going::Out { .. })
    }

    /// Whether an interrupt due at this boundary waits for the next: the
    /// unit has something to judge here — a pass, a step, a stop asked, a
    /// return or a `watched` access — which an interrupt's entry would take
    /// in the program's place.
    pub(crate) const fn holds_interrupts(&self, watched: bool) -> bool {
        watched
            || self.requested
            || self.thread.resume.is_some()
            || matches!(
                self.thread.going,
                Going::Step { .. } | Going::Out { returned: true, .. }
            )
    }

    /// The instruction just executed returned, or did not.
    pub(crate) const fn retired(&mut self, returned: bool) {
        if let Going::Out { returned: was, .. } = &mut self.thread.going {
            *was = returned;
        }
    }

    /// Whether the run stops before the instruction at `pc` begins, the
    /// processor in a mode of `bank` with R13 `sp`, and `watched` the
    /// watched access the bus saw since the boundary before.
    pub(crate) fn begins(
        &mut self,
        pc: u32,
        bank: Bank,
        sp: u32,
        watched: Option<Watched>,
    ) -> Option<Halt> {
        let resuming = self.thread.resume.take() == Some(pc);
        self.passed = resuming;
        let returned = match &mut self.thread.going {
            Going::Out { returned, .. } => core::mem::take(returned),
            _ => false,
        };
        if core::mem::take(&mut self.requested) {
            return Some(Halt::Requested);
        }
        if let Some(access) = watched {
            return Some(Halt::Watched(access));
        }
        let stepped = match &mut self.thread.going {
            Going::Run => false,
            Going::Step { begun } => core::mem::replace(begun, true),
            Going::Until {
                pc: target,
                bank: wanted,
                sp: floor,
            } => pc == *target && bank == *wanted && sp >= *floor && !resuming,
            Going::Out {
                bank: wanted,
                sp: floor,
                ..
            } => returned && bank == *wanted && sp >= *floor,
        };
        if stepped {
            self.thread.going = Going::Run;
            return Some(Halt::Stepped);
        }
        (!resuming && self.breaks_at(pc)).then_some(Halt::Breakpoint)
    }
}

/// Whether `instruction` calls what returns to the instruction after it: a
/// `BL`, a `BLX` or a `SWI`.
#[must_use]
pub const fn calls(instruction: &crate::instruction::Instruction) -> bool {
    use crate::instruction::{BranchOp, CallOp, ExchangeOp, Op};
    matches!(
        instruction.op,
        Op::Branch {
            op: BranchOp::Bl | BranchOp::Blx,
            ..
        } | Op::Exchange {
            op: ExchangeOp::Blx,
            ..
        } | Op::Call {
            op: CallOp::Swi,
            ..
        }
    )
}

/// Whether `instruction` returns: moves R14 to the PC, or loads the PC from
/// a stack R13 addresses or together with R13, as an APCS frame's
/// `LDMDB R11,{R11,R13,PC}` does.
pub(crate) fn returns(instruction: &crate::instruction::Instruction) -> bool {
    use crate::instruction::{BlockOp, ExchangeOp, MoveOp, Op, Operand, Shift, TransferOp};
    use crate::reg::Reg;
    match instruction.op {
        Op::Move {
            op: MoveOp::Mov,
            rd,
            operand:
                Operand::Register {
                    rm,
                    shift: Shift::Lsl(0),
                },
            ..
        } => rd == Reg::PC && rm == Reg::LR,
        Op::Exchange {
            op: ExchangeOp::Bx,
            rm,
        } => rm == Reg::LR,
        Op::Block {
            op: BlockOp::Ldm,
            rn,
            list,
            ..
        } => list.contains(Reg::PC) && (rn == Reg::SP || list.contains(Reg::SP)),
        Op::Transfer {
            op: TransferOp::Ldr,
            rt,
            rn,
            ..
        } => rt == Reg::PC && rn == Reg::SP,
        _ => false,
    }
}

#[cfg(test)]
#[path = "debug_tests.rs"]
mod tests;
