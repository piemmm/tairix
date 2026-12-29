//! Environment handlers (`plans/RISCOS-EMULATOR.md` §4.5): the seventeen
//! slots `OS_ChangeEnvironment` sets, the kernel's defaults for them, and
//! what enters them — an error, an exit, an exception, a breakpoint.
//!
//! A slot holds an address (or a value), the R12 its code is given and a
//! buffer, as RISC OS 5's table does, and the profile of the code that set
//! it, which its code runs under. A slot is never set to zero: zero asks
//! for it to be left as it is.

use tairix_riscos_arm::cpu::State;
use tairix_riscos_arm::psr::{self, Mode};
use tairix_riscos_arm::reg::Reg;

use crate::desktop::Depth;
use crate::error::{exception, Error};
use crate::memory::{Bits, MemoryError};
use crate::os::{Ended, Entry, Fail, Os, Regs, Transfer, Unwind};
use crate::release::Era;
use crate::swi::os::fs_control::START_APPLICATION;
use crate::vectors;

/// The handlers there are.
pub const HANDLERS: u32 = 17;

/// The memory limit: a value, the top of the current program's memory.
pub const MEMORY_LIMIT: u32 = 0;
/// The undefined instruction handler.
pub const UNDEFINED: u32 = 1;
/// The prefetch abort handler.
pub const PREFETCH_ABORT: u32 = 2;
/// The data abort handler.
pub const DATA_ABORT: u32 = 3;
/// The address exception handler, which no processor here takes.
pub const ADDRESS_EXCEPTION: u32 = 4;
/// The error handler.
pub const ERROR: u32 = 6;
/// The legacy callback handler.
pub const CALLBACK: u32 = 7;
/// The breakpoint handler.
pub const BREAKPOINT: u32 = 8;
/// The escape handler.
pub const ESCAPE: u32 = 9;
/// The event handler.
pub const EVENT: u32 = 10;
/// The exit handler.
pub const EXIT: u32 = 11;
/// The unused SWI handler.
pub const UNUSED_SWI: u32 = 12;
/// The exception dump area: a value.
pub const EXCEPTION_DUMP: u32 = 13;
/// The application space size: a value.
pub const APPLICATION_SPACE: u32 = 14;
/// The current active object: a value.
pub const CURRENT_ACTIVE_OBJECT: u32 = 15;
/// The `UpCall` handler.
pub const UPCALL: u32 = 16;

/// Which of R1, R2 and R3 a handler's slot holds.
const fn fields(handler: u32) -> [bool; 3] {
    match handler {
        ERROR | CALLBACK | BREAKPOINT => [true, true, true],
        ESCAPE | EVENT | EXIT | UNUSED_SWI | UPCALL => [true, true, false],
        5 => [false, false, false],
        _ => [true, false, false],
    }
}

/// "Environment handler number out of range".
const BAD_ENV_NUMBER: Error = Error {
    number: 0x1B0,
    token: "BadHandlerNumber",
};
/// "Return code limit exceeded": a negative code, read unsigned, past any.
pub(crate) const RC_EXCEEDED: Error = Error {
    number: 0x1E2,
    token: "ReturnCodeOverLimit",
};
/// "SWI &%0 returned an invalid error pointer".
const BAD_ERROR_POINTER: Error = Error {
    number: 0x116,
    token: "InvalidErrorPointer",
};
/// "SWI &%0 not known".
pub(crate) const NO_SUCH_SWI: Error = Error {
    number: 0x1E6,
    token: "UnknownSwiNumber",
};

/// The `ABEX` word `OS_Exit` reads a return code beside.
pub const ABEX: u32 = 0x5845_4241;
/// The return code limit `Sys$RCLimit` starts at.
const RC_LIMIT: u32 = 256;
/// The error buffer's size, as the PRM has it: the PC, then the error block.
pub(crate) const ERROR_BUFFER: u32 = 256;
/// The longest text the error buffer holds: what the PC, the error's number
/// and the text's zero leave.
const ERROR_TEXT: usize = ERROR_BUFFER as usize - 9;
/// The register dump's size: R0 to R15 and the PSR, the most it holds.
pub(crate) const DUMP: u32 = 17 * 4;

/// A register dump as a handler of `bits` reads one, and its length in
/// words: R0 to R14, then R15. A 26-bit dump's R15 holds the PSR beside the
/// PC; a 32-bit one's has no room, so the CPSR follows it.
pub(crate) fn dump_words(
    registers: &[u32; 15],
    pc: u32,
    cpsr: u32,
    bits: Bits,
) -> ([u32; 17], usize) {
    let mut words = [0; 17];
    words[..15].copy_from_slice(registers);
    match bits {
        Bits::Bit26 => {
            words[15] = (pc & psr::R15_PC) | psr::r15_psr(cpsr);
            (words, 16)
        }
        Bits::Bit32 => {
            words[15] = pc;
            words[16] = cpsr;
            (words, 17)
        }
    }
}
/// The command line `OS_GetEnv` points at.
pub const COMMAND_LINE: u32 = 1024;

/// The handlers an error the error handler cannot take returns to their
/// defaults.
pub(crate) const ERROR_HANDLERS: [u32; 3] = [ERROR, ESCAPE, UPCALL];
/// The handlers a program's end returns to their defaults.
pub(crate) const EXIT_HANDLERS: [u32; 9] = [
    EVENT,
    CALLBACK,
    EXIT,
    UNDEFINED,
    PREFETCH_ABORT,
    DATA_ABORT,
    ADDRESS_EXCEPTION,
    BREAKPOINT,
    UNUSED_SWI,
];

/// A handler's slot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Slot {
    /// The address, or for a value slot, the value.
    pub(crate) address: u32,
    /// The R12 its code is given.
    pub(crate) workspace: u32,
    /// Its buffer.
    pub(crate) buffer: u32,
    /// The profile its code runs under.
    pub(crate) bits: Bits,
}

/// The kernel's buffers in guest memory the environment hands out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Buffers {
    /// The default error buffer, `ERROR_BUFFER` bytes.
    pub(crate) error: u32,
    /// The default register dump, `DUMP` bytes.
    pub(crate) dump: u32,
    /// `OS_GetEnv`'s command line, `COMMAND_LINE` bytes.
    pub(crate) command: u32,
    /// `OS_GetEnv`'s start time, five bytes.
    pub(crate) start: u32,
}

/// The room the start time is given: its five bytes, a word's multiple.
const START_TIME: u32 = 8;

impl Buffers {
    /// None claimed: an environment's before the boot gives it buffers, or
    /// once its context has given them back.
    pub(crate) const NONE: Self = Self {
        error: 0,
        dump: 0,
        command: 0,
        start: 0,
    };

    const BYTES: u32 = ERROR_BUFFER + DUMP + COMMAND_LINE + START_TIME;

    /// A context's buffers, one after another in a node of the system heap,
    /// the command line empty.
    pub(crate) fn claim(os: &mut Os<'_>) -> Result<Self, Fail> {
        let error = os.system_node(Self::BYTES)?;
        let dump = error + ERROR_BUFFER;
        let command = dump + DUMP;
        let buffers = Self {
            error,
            dump,
            command,
            start: command + COMMAND_LINE,
        };
        if let Err(fail) = os.write_byte(command, 0) {
            buffers.release(os);
            return Err(fail);
        }
        Ok(buffers)
    }

    /// The buffers given back to the system heap.
    pub(crate) fn release(self, os: &mut Os<'_>) {
        if self != Self::NONE {
            os.free_system_node(self.error);
        }
    }
}

impl Os<'_> {
    /// An environment as a reset leaves one, handing out `buffers`.
    pub(crate) fn environment_at_reset(&self, buffers: Buffers) -> Environment {
        let world = &*self.world;
        Environment::new(
            buffers,
            |handler| world.routine_address(crate::host::Routine::Handler(handler)),
            crate::memory::layout::APPLICATION,
        )
    }
}

/// The environment: every handler's slot and the defaults they return to.
pub(crate) struct Environment {
    slots: [Slot; HANDLERS as usize],
    defaults: [Slot; HANDLERS as usize],
    /// The buffers it hands out.
    pub(crate) buffers: Buffers,
    /// `Sys$ReturnCode`.
    pub(crate) return_code: u32,
    /// `Sys$RCLimit`.
    pub(crate) rc_limit: u32,
    /// What the user chose for what the context runs.
    pub(crate) chosen: Choices,
    /// The depth its programs see the desktop at, once the user's choice or
    /// the first of them settled it.
    pub(crate) depth: Option<Depth>,
    /// The depth of the colours one of them has had to show since last asked,
    /// where that is more than it sees.
    depth_wanted: Option<Depth>,
    /// The bytes of screen memory its program asked to have while it showed
    /// the desktop.
    pub(crate) screen_asked: Option<u32>,
    /// What its software was made for, once the first of it says.
    era: Option<Era>,
    /// It has had a screen of its own.
    pub(crate) own_screen: bool,
    /// It has been a task of the desktop.
    task: bool,
    /// How its program has the desktop's screen.
    pub(crate) screen_use: crate::desktop::ScreenUse,
    /// What runs as the program's last act, and how it ended while that runs.
    epilogue: Option<Epilogue>,
    concluding: Option<Ended>,
}

/// What the user chose for what a context runs, in place of what its
/// programs say of themselves; none for what they say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choices {
    /// The profile they run on.
    pub profile: Option<Bits>,
    /// The depth they see the desktop at.
    pub depth: Option<Depth>,
}

impl Choices {
    /// Nothing chosen.
    pub const NONE: Self = Self {
        profile: None,
        depth: None,
    };
}

/// A SWI a module has performed as a context's program's last act, once the
/// program is over and before its end is told, where the module still wants
/// it then (`Os::set_epilogue`).
#[derive(Clone, Copy, Debug)]
pub struct Epilogue {
    /// The SWI, its X bit set, so that an error it gives is ignored.
    pub swi: u32,
    /// The R0 it is given.
    pub r0: u32,
    /// Whether it has anything to do, asked as the program ends: a program
    /// whose epilogue has none ends at once.
    pub wanted: for<'a, 'b> fn(&'a mut Os<'b>) -> bool,
}

impl Environment {
    /// The environment at reset: every slot its default, the defaults'
    /// code at `routine` (each handler's address on the host pages), the
    /// memory limit and application space `limit`.
    pub(crate) fn new(buffers: Buffers, routine: impl Fn(u32) -> u32, limit: u32) -> Self {
        let mut defaults = [Slot {
            address: 0,
            workspace: 0,
            buffer: 0,
            bits: Bits::Bit32,
        }; HANDLERS as usize];
        for (handler, slot) in (0..).zip(defaults.iter_mut()) {
            slot.address = match handler {
                MEMORY_LIMIT | 5 | EXCEPTION_DUMP | APPLICATION_SPACE | CURRENT_ACTIVE_OBJECT => 0,
                _ => routine(handler),
            };
            slot.buffer = match handler {
                ERROR | ESCAPE => buffers.error,
                CALLBACK | BREAKPOINT => buffers.dump,
                _ => 0,
            };
        }
        let mut slots = defaults;
        slots[MEMORY_LIMIT as usize].address = limit;
        slots[APPLICATION_SPACE as usize].address = limit;
        slots[EXCEPTION_DUMP as usize].address = buffers.dump;
        Self {
            slots,
            defaults,
            buffers,
            return_code: 0,
            rc_limit: RC_LIMIT,
            chosen: Choices::NONE,
            depth: None,
            depth_wanted: None,
            screen_asked: None,
            era: None,
            own_screen: false,
            task: false,
            screen_use: crate::desktop::ScreenUse::Free,
            epilogue: None,
            concluding: None,
        }
    }

    /// A handler's slot.
    pub(crate) const fn slot(&self, handler: u32) -> Slot {
        self.slots[handler as usize]
    }

    /// Application space's top made `top`: the memory limit and the
    /// application space handler both.
    pub(crate) const fn set_application_top(&mut self, top: u32) {
        self.slots[MEMORY_LIMIT as usize].address = top;
        self.slots[APPLICATION_SPACE as usize].address = top;
    }

    /// The current active object.
    pub(crate) const fn active_object(&self) -> u32 {
        self.slots[CURRENT_ACTIVE_OBJECT as usize].address
    }

    /// Sets the current active object.
    pub(crate) const fn set_active_object(&mut self, address: u32) {
        self.slots[CURRENT_ACTIVE_OBJECT as usize].address = address;
    }

    /// Sets `handler`'s fields to those of `new` that are not zero, from code
    /// of `bits`; its fields as they were.
    fn change(&mut self, handler: u32, new: [u32; 3], bits: Bits) -> [u32; 3] {
        let slot = &mut self.slots[handler as usize];
        let old = [slot.address, slot.workspace, slot.buffer];
        let held = fields(handler);
        let mut out = new;
        for (i, (field, value)) in [&mut slot.address, &mut slot.workspace, &mut slot.buffer]
            .into_iter()
            .zip(new)
            .enumerate()
        {
            if held[i] {
                out[i] = old[i];
                if value != 0 {
                    *field = value;
                    if i == 0 {
                        slot.bits = bits;
                    }
                }
            }
        }
        out
    }

    /// Returns `handlers` to their defaults.
    pub(crate) fn reinstate(&mut self, handlers: &[u32]) {
        for &handler in handlers {
            self.slots[handler as usize] = self.defaults[handler as usize];
        }
    }

    /// Whether `handler` holds its default code.
    pub(crate) const fn is_default(&self, handler: u32) -> bool {
        self.slots[handler as usize].address == self.defaults[handler as usize].address
    }
}

/// `n` in hex, upper case, its leading noughts dropped: as RISC OS shows a
/// number or an address.
#[must_use]
pub fn hex(n: u32) -> Hex {
    let len = tairix_digits::hex::significant(n.into());
    let mut digits = [0; 8];
    tairix_digits::hex::fill_upper(&mut digits[..len], n.into());
    Hex { digits, len }
}

/// A number's text in hex.
#[derive(Clone, Copy, Debug)]
pub struct Hex {
    digits: [u8; 8],
    len: usize,
}

impl Hex {
    /// Its digits.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.digits[..self.len]
    }
}

/// `n` as eight hex digits, upper case.
#[must_use]
pub fn hex8(n: u32) -> [u8; 8] {
    let mut digits = [0; 8];
    tairix_digits::hex::fill_upper(&mut digits, n.into());
    digits
}

/// The whole register state a built-in routine is entered with and may
/// leave with: R0 to R15 and the flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Registers {
    /// R0 to R15, R15 the address to go on at.
    pub r: [u32; 16],
    /// N, Z, C and V at their CPSR positions.
    pub flags: u32,
}

impl Os<'_> {
    /// The profile of the code running: a SWI's caller's.
    pub fn caller_bits(&mut self) -> Bits {
        self.world.processor.bits()
    }

    /// `work` done with `object` the current active object, the one before
    /// put back after: for a module that changes a program's memory as the
    /// active object itself.
    pub fn as_active_object<T>(&mut self, object: u32, work: impl FnOnce(&mut Self) -> T) -> T {
        let before = self.world.env.active_object();
        self.world.env.set_active_object(object);
        let done = work(self);
        self.world.env.set_active_object(before);
        done
    }

    /// `OS_ChangeEnvironment`, through `ChangeEnvironmentV`.
    pub(crate) fn change_environment(&mut self, regs: &mut Regs) -> Result<(), Fail> {
        self.vectored(
            vectors::CHANGE_ENVIRONMENT,
            regs,
            Entry::Supervisor,
            vectors::Carry::Caller,
        )
    }

    /// `ChangeEnvironmentV`'s default claimant: the slot changed.
    pub(crate) fn adjust_environment(&mut self, regs: &mut Regs) -> Result<(), Fail> {
        let handler = regs.r[0];
        if handler >= HANDLERS {
            return Err(self.error(BAD_ENV_NUMBER));
        }
        let bits = self.caller_bits();
        let old = self
            .world
            .env
            .change(handler, [regs.r[1], regs.r[2], regs.r[3]], bits);
        regs.r[1..4].copy_from_slice(&old);
        Ok(())
    }

    /// `OS_ReadDefaultHandler`.
    #[expect(clippy::unnecessary_wraps, reason = "a SWI handler's signature")]
    pub(crate) fn read_default_handler(&mut self, regs: &mut Regs) -> Result<(), Fail> {
        let handler = regs.r[0];
        if handler >= HANDLERS {
            regs.r[0] = 0;
            return Ok(());
        }
        let default = self.world.env.defaults[handler as usize];
        regs.r[1] = default.address;
        regs.r[2] = 0;
        regs.r[3] = default.buffer;
        Ok(())
    }

    /// Changes `handler`'s fields as `OS_ChangeEnvironment` would, through
    /// its vector, for the older SWIs that set several at once.
    fn change_one(&mut self, handler: u32, new: [u32; 3]) -> Result<[u32; 3], Fail> {
        let mut regs = Regs::new([handler, new[0], new[1], new[2], 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        self.change_environment(&mut regs)?;
        Ok([regs.r[1], regs.r[2], regs.r[3]])
    }

    /// `OS_Control`: the error handler, its buffer, the escape handler and
    /// the event handler.
    pub(crate) fn control(&mut self, regs: &mut Regs) -> Result<(), Fail> {
        let [error, _, buffer] = self.change_one(ERROR, [regs.r[0], 0, regs.r[1]])?;
        let [escape, ..] = self.change_one(ESCAPE, [regs.r[2], 0, 0])?;
        let [event, ..] = self.change_one(EVENT, [regs.r[3], 0, 0])?;
        regs.r[..4].copy_from_slice(&[error, buffer, escape, event]);
        Ok(())
    }

    /// `OS_SetEnv`: the exit handler, the memory limit and the four exception
    /// handlers.
    pub(crate) fn set_env(&mut self, regs: &mut Regs) -> Result<(), Fail> {
        let [exit, ..] = self.change_one(EXIT, [regs.r[0], 0, 0])?;
        let [limit, ..] = self.change_one(MEMORY_LIMIT, [regs.r[1], 0, 0])?;
        let mut exceptions = [0; 4];
        for (slot, (handler, new)) in exceptions.iter_mut().zip(
            [UNDEFINED, PREFETCH_ABORT, DATA_ABORT, ADDRESS_EXCEPTION]
                .into_iter()
                .zip(&regs.r[4..8]),
        ) {
            *slot = self.change_one(handler, [*new, 0, 0])?[0];
        }
        regs.r[0] = exit;
        regs.r[1] = limit;
        regs.r[2] = u32::try_from(self.memory.ram()).unwrap_or(u32::MAX);
        regs.r[3] = 0;
        regs.r[4..8].copy_from_slice(&exceptions);
        Ok(())
    }

    /// `OS_CallBack` and `OS_BreakCtrl`: a handler and its buffer, in R1 and
    /// R0.
    pub(crate) fn handler_and_buffer(&mut self, handler: u32, regs: &mut Regs) -> Result<(), Fail> {
        let [address, _, buffer] = self.change_one(handler, [regs.r[1], 0, regs.r[0]])?;
        regs.r[0] = buffer;
        regs.r[1] = address;
        Ok(())
    }

    /// `OS_UnusedSWI`: the unused SWI handler, and the R12 R2 brings along,
    /// as genuine RISC OS 5 takes it.
    pub(crate) fn unused_swi(&mut self, regs: &mut Regs) -> Result<(), Fail> {
        let [address, workspace, _] = self.change_one(UNUSED_SWI, [regs.r[0], regs.r[2], 0])?;
        regs.r[0] = address;
        regs.r[2] = workspace;
        Ok(())
    }

    /// `OS_GetEnv`.
    #[expect(clippy::unnecessary_wraps, reason = "a SWI handler's signature")]
    pub(crate) fn get_env(&mut self, regs: &mut Regs) -> Result<(), Fail> {
        let buffers = self.world.env.buffers;
        regs.r[0] = buffers.command;
        regs.r[1] = self.world.env.slot(MEMORY_LIMIT).address;
        regs.r[2] = buffers.start;
        Ok(())
    }

    /// `OS_WriteEnv`: the command line (to its first control character, cut
    /// to the buffer) and the start time, each unless zero.
    pub(crate) fn write_env(&mut self, regs: &mut Regs) -> Result<(), Fail> {
        let buffers = self.world.env.buffers;
        if regs.r[0] != 0 {
            let (line, _) = self.read_until(regs.r[0], COMMAND_LINE as usize - 1, |b| b < b' ')?;
            self.write_terminated(buffers.command, &line, 0, line.len() + 1)?;
        }
        if regs.r[1] != 0 {
            let mut time = [0; 5];
            self.read_bytes(regs.r[1], &mut time)?;
            self.write_bytes(buffers.start, &time)?;
        }
        Ok(())
    }

    /// Checks an error block a SWI returned: one below `&4000` or out of
    /// alignment is replaced by "returned an invalid error pointer", naming SWI
    /// `number`.
    pub(crate) fn checked_error(&mut self, number: u32, block: u32) -> Fail {
        if block >= 0x4000 && block.is_multiple_of(4) {
            return Fail::Error(block);
        }
        let name = hex(number & !crate::swi::X);
        self.error_with(BAD_ERROR_POINTER, &[name.as_bytes()])
    }

    /// An error from a SWI without X: `Service_Error`, then `ErrorV`. A claimant
    /// of `ErrorV` may swallow it, and the SWI then returns as though it had
    /// not failed; otherwise the error handler is entered.
    ///
    /// # Errors
    ///
    /// The unwind that enters the error handler, or one a claimant starts.
    pub fn raise(&mut self, block: u32) -> Result<(), Unwind> {
        let mut regs = Regs::new([block, 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        self.service(&mut regs)?;
        let mut regs = Regs::new([block, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        self.call_vector(vectors::ERROR, &mut regs, Entry::Supervisor)
    }

    /// The error at `block` met by code entered as the program rather than
    /// called, which has no caller to give it back to: raised as
    /// [`Self::raise`] raises it, the program exiting with return code 0
    /// where an `ErrorV` claimant swallows it.
    pub fn raise_or_exit(&mut self, block: u32) -> Unwind {
        if let Err(unwind) = self.raise(block) {
            return unwind;
        }
        self.world.env.return_code = 0;
        self.enter_exit_handler(0, 0)
    }

    /// `ErrorV`'s default claimant: the error copied into the error handler's
    /// buffer, redirection ended as RISC OS 5 ends it, so the handler reports
    /// to the screen, the privileged stacks emptied, and the handler entered
    /// in User mode with its R12 in R0 and R1 to R14 as the failing code had
    /// them, as RISC OS 5.30 enters it.
    pub(crate) fn enter_error_handler(&mut self, block: u32) -> Result<(), Fail> {
        if !self.error_handler_sound() {
            self.world.env.reinstate(&ERROR_HANDLERS);
        }
        let state = self.world.processor.state();
        let (pc, upper) = if let Some(frame) = self.world.frame {
            (frame.return_pc, frame.upper)
        } else {
            (state.pc, [state.user[10], state.user[11], state.user[12]])
        };
        let slot = self.world.env.slot(ERROR);
        let number = self.read_word(block)?;
        let (text, _) = self.read_until(block.wrapping_add(4), ERROR_TEXT, |b| b == 0)?;
        self.write_word(slot.buffer, pc)?;
        self.write_word(slot.buffer.wrapping_add(4), number)?;
        self.write_terminated(slot.buffer.wrapping_add(8), &text, 0, text.len() + 1)?;
        // After the copy: closing a file may reuse the buffer the block is in.
        self.end_redirection();
        self.world.env.set_active_object(slot.address);
        let mut registers = [0; 13];
        registers[0] = slot.workspace;
        registers[1..10].copy_from_slice(&state.user[1..10]);
        registers[10..13].copy_from_slice(&upper);
        let transfer = self.user_transfer(slot, registers);
        self.world.callbacks_first = true;
        Err(Fail::Unwind(self.transfer(transfer)))
    }

    /// Whether the error handler's code can be read and its buffer used: a
    /// handler that cannot is replaced by the defaults first.
    fn error_handler_sound(&mut self) -> bool {
        let slot = self.world.env.slot(ERROR);
        let readable = self.peek_word(slot.address & !3).is_some();
        let buffer = slot.buffer;
        readable
            && buffer.is_multiple_of(4)
            && self.writable(buffer, u64::from(buffer) + u64::from(ERROR_BUFFER))
    }

    /// A transfer into `slot`'s code in User mode, under its profile, with
    /// `registers` in R0 to R12 and the privileged stacks empty.
    fn user_transfer(&mut self, slot: Slot, registers: [u32; 13]) -> Transfer {
        self.user_entry(slot.bits, slot.address, |user| {
            user[..13].copy_from_slice(&registers);
        })
    }

    /// A transfer to `entry` in User mode with interrupts enabled, under
    /// `bits`' profile, the privileged stacks empty and the User registers
    /// as `registers` leaves the current ones.
    fn user_entry(
        &mut self,
        bits: Bits,
        entry: u32,
        registers: impl FnOnce(&mut [u32; 15]),
    ) -> Transfer {
        let mode = match bits {
            Bits::Bit26 => Mode::User26,
            Bits::Bit32 => Mode::User,
        };
        let state = self.world.processor.state();
        let mut state = self.emptied_stacks(state);
        registers(&mut state.user);
        state.cpsr = mode.bits();
        state.pc = if bits == Bits::Bit26 {
            entry & psr::R15_PC
        } else {
            entry
        };
        Transfer { bits, state }
    }

    /// `FSControl_StartApplication`: the filing system and the modules told
    /// that an application is starting, any of them able to refuse it, with
    /// `tail` its parameters, `owner` the currently active object and
    /// `name` the command it was started by.
    ///
    /// # Errors
    ///
    /// The refusal, or an access the names fail.
    pub fn start_application(&mut self, tail: u32, owner: u32, name: u32) -> Result<(), Fail> {
        let mut start = Regs::default();
        start.r[..4].copy_from_slice(&[START_APPLICATION, tail, owner, name]);
        self.perform(crate::swi::X | crate::swi::os::FS_CONTROL, &mut start)
    }

    /// What the user `chose` for what the current context runs, before it
    /// runs any of it.
    pub fn choose(&mut self, chosen: Choices) {
        self.world.env.chosen = chosen;
        self.world.env.depth = chosen.depth;
    }

    /// The depth the current context's programs see the desktop at.
    #[must_use]
    pub fn desktop_depth(&self) -> Depth {
        self.world.env.depth.unwrap_or_default()
    }

    /// What the current context's software was made for, none while nothing
    /// it has run has said.
    #[must_use]
    pub const fn era(&self) -> Option<Era> {
        self.world.env.era
    }

    /// The current context's software of `era`, which settles the depth its
    /// programs see the desktop at where the user has not.
    ///
    /// # Errors
    ///
    /// As [`Self::set_desktop_depth`].
    pub fn settle_era(&mut self, era: Era) -> Result<(), Fail> {
        self.world.env.era = Some(era);
        if self.world.env.depth.is_some() {
            return Ok(());
        }
        self.set_desktop_depth(era.desktop_depth())
    }

    /// The current context's program a task of the desktop from now on, whose
    /// screen is the desktop's: nothing asked for of one of its own.
    pub fn became_task(&mut self) {
        let env = &mut self.world.env;
        env.screen_asked = None;
        env.task = true;
    }

    /// Whether the current context's program is one made for the Archimedes
    /// that has the desktop's screen still, no task and never having chosen a
    /// mode: what it does to the screen it takes for its machine's.
    pub(crate) fn takes_desktop_for_machine(&mut self) -> bool {
        let bits = self.caller_bits();
        let env = &self.world.env;
        env.era == Some(Era::Archimedes)
            && !env.task
            && !env.own_screen
            && self.world.desktop.screen_held
            && bits == Bits::Bit26
    }

    /// A program the current context runs has colours of `depth` to show on
    /// the desktop: kept for [`Self::take_wanted_depth`] where that is more
    /// than it sees, and the user has not chosen what it does.
    pub fn want_desktop_depth(&mut self, depth: Depth) {
        let sees = self.desktop_depth();
        let env = &mut self.world.env;
        if env.chosen.depth.is_none() && depth > sees {
            env.depth_wanted = env.depth_wanted.max(Some(depth));
        }
    }

    /// The deepest colours the current context's programs have had to show,
    /// past what they see, since this was last asked.
    pub fn take_wanted_depth(&mut self) -> Option<Depth> {
        self.world.env.depth_wanted.take()
    }

    /// The current context's programs shown the desktop at `depth` from now
    /// on, at once where they are shown it already.
    ///
    /// # Errors
    ///
    /// What the mode change gives; the depth is as it was.
    pub fn set_desktop_depth(&mut self, depth: Depth) -> Result<(), Fail> {
        let was = self.world.env.depth.replace(depth);
        if was.unwrap_or_default() == depth || !self.holds_desktop_screen() {
            return Ok(());
        }
        let shown = self.show_desktop();
        if shown.is_err() {
            self.world.env.depth = was;
        }
        shown
    }

    /// What the AIF header at `at` declares its program runs on.
    ///
    /// # Errors
    ///
    /// An access the header fails.
    pub fn declared_bits(&mut self, at: u32) -> Result<Bits, Fail> {
        let exit = self.read_word(at.wrapping_add(crate::aif::EXIT_AT))?;
        let mode = self.read_word(at.wrapping_add(crate::aif::ADDRESS_MODE_AT))?;
        Ok(crate::aif::declared(exit, mode))
    }

    /// The profile a program the current context starts runs on, its slot
    /// made one for it: machine mode's machine's, or 32-bit where the session
    /// admits no 26-bit code at all; the profile the user chose for the
    /// context; what the program `declares`; and 26-bit for one that declares
    /// nothing, unless its slot is one no 26-bit program could have asked for.
    ///
    /// # Errors
    ///
    /// As [`crate::memory::Memory::set_slot_bits`].
    pub fn hold_program(&mut self, declares: Option<Bits>) -> Result<Bits, MemoryError> {
        let layout = self.memory.layout();
        let settled = if self.world.machine.is_some() || !layout.admits_26bit {
            Some(layout.kernel_bits())
        } else {
            self.world.env.chosen.profile.or(declares)
        };
        let bits = settled.unwrap_or(Bits::Bit26);
        let Some(slot) = self.memory.current_slot() else {
            return Ok(bits);
        };
        match self.memory.set_slot_bits(slot, bits) {
            Err(MemoryError::Not26Bit) if settled.is_none() => {
                self.memory.set_slot_bits(slot, Bits::Bit32)?;
                Ok(Bits::Bit32)
            }
            held => held.map(|()| bits),
        }
    }

    /// The application started at `entry`, as `TaskControl_ResetStacks`
    /// leaves the kernel for one, its registers as `registers` sets them:
    /// the unwind that leaves for it.
    pub fn enter_application(
        &mut self,
        bits: Bits,
        entry: u32,
        registers: impl FnOnce(&mut [u32; 15]),
    ) -> Fail {
        self.reset_semaphores();
        let transfer = self.user_entry(bits, entry, registers);
        Fail::Unwind(self.transfer(transfer))
    }

    /// R0 to R14 as the code running sees them, its mode's R13 and R14
    /// among them: a routine's caller's, which its Rust is given only to R12.
    #[must_use]
    pub fn current_registers(&mut self) -> [u32; 15] {
        let cpu = self.world.processor.cpu();
        let mut registers = [0; 15];
        for (n, slot) in (0..).zip(registers.iter_mut()) {
            *slot = cpu.reg(Reg::field(n));
        }
        registers
    }

    /// Whether the code running was entered from User mode with nothing
    /// nested around it — no call into guest code, SWI or interrupt in
    /// progress — so it can leave for User mode code of its choosing.
    #[must_use]
    pub fn at_outermost(&mut self) -> bool {
        self.nothing_nested() && !self.world.processor.cpu().mode().privileged()
    }

    /// Whether no call into guest code, SWI or interrupt is in progress.
    fn nothing_nested(&self) -> bool {
        self.world.depth == 0
            && self.world.frame.is_none()
            && self.world.kernel_calls == 0
            && !self.world.in_interrupt
    }

    /// Control carried on in User mode at `pc` under `bits`' profile, R0 to
    /// R14 `registers` and the condition flags `flags`: the unwind that leaves
    /// for it, from code [`at_outermost`](Self::at_outermost). Elsewhere a
    /// caller would be abandoned, so it is refused as "Invalid parameters".
    pub fn continue_in_user(
        &mut self,
        bits: Bits,
        pc: u32,
        registers: [u32; 15],
        flags: u32,
    ) -> Fail {
        if !self.at_outermost() {
            return self.error(crate::error::BAD_PARAMETERS);
        }
        self.leave_for_user(bits, pc, registers, flags)
    }

    /// As [`continue_in_user`](Self::continue_in_user), from a handler the
    /// kernel entered in a privileged mode — an exception or callback
    /// handler, whose privileged context nothing else holds — the
    /// privileged stacks emptied. Where a call into guest code, a SWI or an
    /// interrupt is in progress something would be abandoned, so it is
    /// refused as "Invalid parameters".
    pub fn resume_in_user(
        &mut self,
        bits: Bits,
        pc: u32,
        registers: [u32; 15],
        flags: u32,
    ) -> Fail {
        if !self.nothing_nested() {
            return self.error(crate::error::BAD_PARAMETERS);
        }
        self.leave_for_user(bits, pc, registers, flags)
    }

    fn leave_for_user(&mut self, bits: Bits, pc: u32, registers: [u32; 15], flags: u32) -> Fail {
        let mut transfer = self.user_entry(bits, pc, |user| *user = registers);
        transfer.state.cpsr |= flags & psr::NZCV;
        Fail::Unwind(self.transfer(transfer))
    }

    /// `state` with every privileged mode's stack empty, as the kernel
    /// leaves them when it flattens them.
    pub(crate) fn emptied_stacks(&mut self, mut state: State) -> State {
        let stacks = &self.memory.layout().stacks;
        state.banked[0][0] = stacks.irq.end;
        state.banked[1][0] = stacks.supervisor.end;
        state.banked[2][0] = stacks.abort.end;
        state.banked[3][0] = stacks.undefined.end;
        self.world.frame = None;
        state
    }

    /// `OS_GenerateError`: the block in R0 returned as the SWI's error.
    #[expect(clippy::unused_self, reason = "a SWI handler's signature")]
    pub(crate) fn generate_error(&mut self, regs: &mut Regs) -> Result<(), Fail> {
        Err(Fail::Error(regs.r[0]))
    }

    /// `OS_Exit`: the return code `ABEX` gives, checked against
    /// `Sys$RCLimit`; past it, the error R0 names or the kernel's own.
    /// Otherwise the exit handler is entered.
    pub(crate) fn exit(&mut self, regs: &mut Regs) -> Result<(), Fail> {
        let code = if regs.r[1] == ABEX && regs.r[0].is_multiple_of(4) {
            regs.r[2]
        } else {
            0
        };
        self.world.env.return_code = code;
        if code > self.world.env.rc_limit {
            let block = regs.r[0];
            if block >= 0x4000
                && self.peek_word(block).is_some()
                && self.peek_word(block.wrapping_add(4)).is_some()
            {
                return Err(Fail::Error(block));
            }
            return Err(self.error(RC_EXCEEDED));
        }
        Err(Fail::Unwind(self.enter_exit_handler(regs.r[1], code)))
    }

    /// The exit handler entered as `OS_Exit` enters it: R1 `abex`, R2 the
    /// return code `code`.
    fn enter_exit_handler(&mut self, abex: u32, code: u32) -> Unwind {
        let slot = self.world.env.slot(EXIT);
        self.world.env.set_active_object(slot.address);
        let mut registers = [0; 13];
        registers[1] = abex;
        registers[2] = code;
        registers[12] = slot.workspace;
        let transfer = self.user_transfer(slot, registers);
        self.transfer(transfer)
    }

    /// The exit handler's default: the program is over.
    fn default_exit(&mut self) -> Unwind {
        self.world.env.reinstate(&EXIT_HANDLERS);
        let code = self.world.processor.cpu().reg(Reg::field(2));
        self.conclude(Ended::Exit { code })
    }

    /// `epilogue` performed as the current context's program's last act, or,
    /// for none, nothing.
    pub fn set_epilogue(&mut self, epilogue: Option<Epilogue>) {
        self.world.env.epilogue = epilogue;
    }

    /// The current context's program over as `ended` says: its epilogue
    /// entered first, in User mode, `ended` kept for when it is done, where
    /// it has one.
    pub fn conclude(&mut self, ended: Ended) -> Unwind {
        let Some(epilogue) = self
            .world
            .env
            .epilogue
            .take()
            .filter(|epilogue| (epilogue.wanted)(self))
        else {
            return Unwind::Ended(ended);
        };
        self.world.env.concluding = Some(ended);
        let entry = self.world.routine_address(crate::host::Routine::Epilogue);
        let bits = self.world.processor.bits();
        let transfer = self.user_entry(bits, entry, |user| {
            user[0] = epilogue.r0;
            user[12] = epilogue.swi;
        });
        self.transfer(transfer)
    }

    /// The epilogue done: the program ends as it ended before it.
    pub(crate) fn concluded(&mut self) -> Unwind {
        let ended = self.world.env.concluding.take();
        Unwind::Ended(ended.unwrap_or(Ended::Exit { code: 0 }))
    }

    /// The error handler's default: the error printed as RISC OS prints it,
    /// and the program over, its handlers returned as an exit returns them.
    fn default_error(&mut self) -> Unwind {
        self.world.env.reinstate(&EXIT_HANDLERS);
        let buffer = self.world.env.slot(ERROR).buffer;
        let number = self.peek_word(buffer.wrapping_add(4)).unwrap_or(0);
        let text = self
            .read_until(buffer.wrapping_add(8), ERROR_TEXT, |b| b == 0)
            .map(|(text, _)| text)
            .unwrap_or_default();
        let line = self.message_with(b"ErrorReport", &[&text, hex(number).as_bytes()]);
        if let Ok(line) = line {
            if let Err(Fail::Unwind(unwind)) = self.write_line(&line) {
                return unwind;
            }
        }
        self.conclude(Ended::Error {
            number,
            block: buffer.wrapping_add(4),
        })
    }

    /// `OS_BreakPt`: the User registers in the breakpoint buffer, its PC
    /// the break point's own address; the stacks emptied, and the
    /// breakpoint handler entered in Supervisor mode.
    pub(crate) fn break_point(&mut self, regs: &mut Regs) -> Result<(), Fail> {
        let slot = self.world.env.slot(BREAKPOINT);
        let state = self.world.processor.state();
        let mut user = state.user;
        user[..13].copy_from_slice(&regs.r);
        let (words, len) = dump_words(&user, self.world.swi_at, state.cpsr, slot.bits);
        self.write_words(slot.buffer, &words[..len])?;
        let mut state = self.emptied_stacks(state);
        let mode = match slot.bits {
            Bits::Bit26 => Mode::Supervisor26,
            Bits::Bit32 => Mode::Supervisor,
        };
        state.cpsr = mode.bits() | (state.cpsr & psr::NZCV);
        state.banked[1][1] = state.pc;
        state.user[12] = slot.workspace;
        state.pc = slot.address;
        let transfer = Transfer {
            bits: slot.bits,
            state,
        };
        Err(Fail::Unwind(self.transfer(transfer)))
    }

    /// The breakpoint handler's default: where it stopped printed, and an
    /// exit.
    fn default_breakpoint(&mut self) -> Result<(), Unwind> {
        let buffer = self.world.env.slot(BREAKPOINT).buffer;
        let pc = self.peek_word(buffer.wrapping_add(60)).unwrap_or(0);
        if let Ok(line) = self.message_with(b"BreakpointReached", &[&hex8(pc)]) {
            if let Err(Fail::Unwind(unwind)) = self.write_line(&line) {
                return Err(unwind);
            }
        }
        let mut regs = Regs::default();
        match self.exit(&mut regs) {
            Err(Fail::Unwind(unwind)) => Err(unwind),
            Err(Fail::Error(block)) => self.raise(block),
            Ok(()) => Ok(()),
        }
    }

    /// The legacy callback handler's default: the registers it saved are
    /// loaded back, resuming where the callback struck.
    fn default_callback(&mut self) -> Result<(), Unwind> {
        let buffer = self.world.processor.cpu().reg(Reg::LR);
        let dumped = self.world.env.slot(CALLBACK).bits;
        let len = match dumped {
            Bits::Bit26 => 16,
            Bits::Bit32 => 17,
        };
        let mut words = [0; 17];
        for (i, word) in (0..).zip(words[..len].iter_mut()) {
            *word = self
                .peek_word(buffer.wrapping_add(4 * i))
                .ok_or(Unwind::Ended(Ended::Fault))?;
        }
        let mut state = self.world.processor.state();
        state.user.copy_from_slice(&words[..15]);
        (state.pc, state.cpsr) = match dumped {
            Bits::Bit26 => (
                words[15] & psr::R15_PC,
                psr::from_r15(state.cpsr, words[15]),
            ),
            Bits::Bit32 => (words[15], words[16]),
        };
        let bits = if Mode::from_bits(state.cpsr).is_some_and(Mode::is_26bit) {
            Bits::Bit26
        } else {
            self.world.processor.bits()
        };
        Err(self.transfer(Transfer { bits, state }))
    }

    /// A host routine entered as a subroutine: `work` given the caller's R0
    /// to R12 and flags, which it answers in, V set and R0 the block if it
    /// fails, then a return through R14 — or, where it asked to leave with
    /// other registers ([`Os::leave_with`]) and did not fail, those.
    ///
    /// # Errors
    ///
    /// The unwind `work` left with.
    pub fn as_subroutine(
        &mut self,
        work: impl FnOnce(&mut Self, &mut Regs) -> Result<(), Fail>,
    ) -> Result<(), Unwind> {
        let cpu = self.world.processor.cpu();
        let mut regs = Regs::default();
        for (n, slot) in (0..).zip(regs.r.iter_mut()) {
            *slot = cpu.reg(Reg::field(n));
        }
        regs.flags = cpu.cpsr() & psr::NZCV;
        let depth = self.world.depth;
        let result = work(self, &mut regs);
        let leaving = self
            .world
            .leaving
            .take_if(|(at, _)| *at == depth)
            .map(|(_, registers)| registers);
        let mut flags = regs.flags & !psr::V;
        match result {
            Ok(()) => {
                if let Some(registers) = leaving {
                    self.load_registers(&registers);
                    return Ok(());
                }
            }
            Err(Fail::Error(block)) => {
                regs.r[0] = block;
                flags |= psr::V;
            }
            Err(Fail::Unwind(unwind)) => return Err(unwind),
        }
        let cpu = self.world.processor.cpu();
        for (n, &value) in (0..).zip(&regs.r) {
            cpu.set_reg(Reg::field(n), value);
        }
        cpu.set_nzcv(flags);
        self.return_to_lr();
        Ok(())
    }

    /// The registers the routine running now was entered with, R15 the
    /// address it returns to.
    #[must_use]
    pub fn registers(&mut self) -> Registers {
        let mut registers = Registers::default();
        registers.r[..15].copy_from_slice(&self.current_registers());
        registers.r[15] = self.return_address();
        registers.flags = self.world.processor.cpu().cpsr() & psr::NZCV;
        registers
    }

    /// Where the code running returns to through R14: a 26-bit mode's PSR
    /// bits in it stripped.
    fn return_address(&mut self) -> u32 {
        let cpu = self.world.processor.cpu();
        let lr = cpu.reg(Reg::LR);
        if cpu.mode().is_26bit() {
            lr & psr::R15_PC
        } else {
            lr
        }
    }

    /// Has the routine running now leave with `registers` once it returns
    /// without failing, going on at their R15, rather than return through
    /// R14 with its answer in R0 to R12: a routine that moves the stack or
    /// goes on elsewhere. A routine it calls asks for itself.
    pub fn leave_with(&mut self, registers: Registers) {
        self.world.leaving = Some((self.world.depth, registers));
    }

    fn load_registers(&mut self, registers: &Registers) {
        let cpu = self.world.processor.cpu();
        for (n, &value) in (0..15).zip(&registers.r) {
            cpu.set_reg(Reg::field(n), value);
        }
        cpu.set_nzcv(registers.flags & psr::NZCV);
        cpu.set_reg(Reg::PC, registers.r[15]);
    }

    /// Returns from a handler called like a subroutine, as `MOV PC, R14`.
    pub(crate) fn return_to_lr(&mut self) {
        let target = self.return_address();
        self.world.processor.cpu().set_reg(Reg::PC, target);
    }

    /// A default handler's host routine, entered as its slot's code is.
    pub(crate) fn default_handler(&mut self, handler: u32) -> Result<(), Unwind> {
        match handler {
            UNDEFINED | PREFETCH_ABORT | DATA_ABORT | ADDRESS_EXCEPTION => {
                self.default_exception(handler)
            }
            ERROR => Err(self.default_error()),
            CALLBACK => self.default_callback(),
            BREAKPOINT => self.default_breakpoint(),
            ESCAPE | EVENT | UPCALL => {
                self.return_to_lr();
                Ok(())
            }
            EXIT => Err(self.default_exit()),
            UNUSED_SWI => {
                let number = self.world.processor.cpu().reg(Reg::field(11));
                let name = hex(number & !crate::swi::X);
                let block = match self.error_with(NO_SUCH_SWI, &[name.as_bytes()]) {
                    Fail::Error(block) => block,
                    Fail::Unwind(unwind) => return Err(unwind),
                };
                let cpu = self.world.processor.cpu();
                cpu.set_reg(Reg::field(0), block);
                cpu.set_nzcv(cpu.cpsr() | psr::V);
                self.return_to_lr();
                Ok(())
            }
            _ => {
                self.undefined_here();
                Ok(())
            }
        }
    }

    /// The registers of the code the exception being handled interrupted:
    /// R0 to R12 as they are, the interrupted mode's R13 and R14, the flags
    /// of the PSR the exception saved, and R15 the exception's return
    /// address.
    #[must_use]
    pub fn interrupted(&mut self) -> Registers {
        let state = self.world.processor.state();
        let saved = self.world.processor.cpu().spsr().unwrap_or(state.cpsr);
        let mut registers = Registers::default();
        registers.r[..15].copy_from_slice(&interrupted_registers(&state, saved));
        registers.r[15] = self.world.processor.cpu().reg(Reg::LR);
        registers.flags = saved & psr::NZCV;
        registers
    }

    /// The kernel's own error for an exception of `kind` at `pc`, as its
    /// default handlers raise it.
    pub fn exception_error(&mut self, kind: ExceptionKind, pc: u32) -> Fail {
        let error = match kind {
            ExceptionKind::Undefined => UNDEFINED_INSTRUCTION,
            ExceptionKind::PrefetchAbort => INSTRUCTION_ABORT,
            ExceptionKind::DataAbort => DATA_ABORT_ERROR,
            ExceptionKind::AddressException => ADDRESS_EXCEPTION_ERROR,
        };
        self.error_with(error, &[&hex8(pc)])
    }

    /// Whether the code running is privileged.
    #[must_use]
    pub fn caller_privileged(&mut self) -> bool {
        let cpsr = self.world.processor.cpu().cpsr();
        Mode::from_bits(cpsr).is_some_and(Mode::privileged)
    }

    /// Whether the code running has IRQs disabled.
    #[must_use]
    pub fn caller_irqs_disabled(&mut self) -> bool {
        self.world.processor.cpu().cpsr() & psr::I != 0
    }

    /// The code running's IRQs disabled or enabled, where it is privileged:
    /// User mode may change neither, and is left as it was.
    pub fn set_caller_irqs_disabled(&mut self, disabled: bool) {
        if !self.caller_privileged() {
            return;
        }
        let cpu = self.world.processor.cpu();
        let cpsr = if disabled {
            cpu.cpsr() | psr::I
        } else {
            cpu.cpsr() & !psr::I
        };
        let _ = cpu.set_cpsr(cpsr);
    }

    /// `registers`, `pc` and `psr` written to the exception register dump,
    /// the kernel's own where the one set cannot take them: the words.
    pub(crate) fn dump_exception_registers(
        &mut self,
        registers: &[u32; 15],
        pc: u32,
        psr: u32,
    ) -> [u32; 17] {
        let slot = self.world.env.slot(EXCEPTION_DUMP);
        let (words, len) = dump_words(registers, pc, psr, slot.bits);
        let size = 4 * len as u64;
        let dump = if slot.address.is_multiple_of(4)
            && self.writable(slot.address, u64::from(slot.address) + size)
        {
            slot.address
        } else {
            let fallback = self.world.env.buffers.dump;
            self.world.env.slots[EXCEPTION_DUMP as usize].address = fallback;
            fallback
        };
        for (i, &word) in (0..).zip(&words[..len]) {
            let _ = self.poke_word(dump + 4 * i, word);
        }
        words
    }

    /// The exception handlers' default, entered in the exception's mode: the
    /// registers dumped, and the exception's error raised.
    fn default_exception(&mut self, handler: u32) -> Result<(), Unwind> {
        let state = self.world.processor.state();
        let saved = self.world.processor.cpu().spsr().unwrap_or(state.cpsr);
        let return_address = self.world.processor.cpu().reg(Reg::LR);
        let interrupted = Mode::from_bits(saved).unwrap_or(Mode::User);
        let registers = interrupted_registers(&state, saved);
        let words = self.dump_exception_registers(&registers, return_address, saved);
        let thumb = saved & psr::T != 0;
        let (error, rewind) = match handler {
            UNDEFINED => (UNDEFINED_INSTRUCTION, if thumb { 2 } else { 4 }),
            PREFETCH_ABORT => (INSTRUCTION_ABORT, 4),
            DATA_ABORT => (DATA_ABORT_ERROR, 8),
            _ => (ADDRESS_EXCEPTION_ERROR, 0),
        };
        let at = hex8(return_address.wrapping_sub(rewind));
        let block = match self.error_with(error, &[&at]) {
            Fail::Error(block) => block,
            Fail::Unwind(unwind) => return Err(unwind),
        };
        let state = self.emptied_stacks(state);
        self.world.frame = Some(crate::os::Frame {
            swi: None,
            return_pc: return_address,
            upper: [words[10], words[11], words[12]],
        });
        let user = match interrupted {
            Mode::User26 | Mode::Fiq26 | Mode::Irq26 | Mode::Supervisor26 => Mode::Supervisor26,
            _ => Mode::Supervisor,
        };
        let mut state = state;
        state.cpsr = user.bits() | (saved & psr::NZCV);
        let bits = self.world.processor.bits();
        if self.world.processor.load(bits, &state).is_err() {
            return Err(Unwind::Ended(Ended::Fault));
        }
        let raised = self.raise(block);
        self.world.frame = None;
        raised?;
        // ErrorV swallowed it: carry on where the exception struck.
        let mut state = self.world.processor.state();
        state.cpsr = saved;
        state.pc = return_address.wrapping_sub(rewind);
        Err(self.transfer(Transfer {
            bits: self.world.processor.bits(),
            state,
        }))
    }

    /// `work` done for the instruction at `at`: an abort it leaves with is
    /// taken there.
    ///
    /// # Errors
    ///
    /// What `work` fails with.
    pub(crate) fn at_instruction<T>(
        &mut self,
        at: u32,
        work: impl FnOnce(&mut Self) -> Result<T, Fail>,
    ) -> Result<T, Fail> {
        let outer = core::mem::replace(&mut self.world.swi_at, at);
        let result = match work(self) {
            Err(Fail::Unwind(unwind)) => Err(Fail::Unwind(self.settled(unwind))),
            result => result,
        };
        self.world.swi_at = outer;
        result
    }

    /// `unwind` as what met it ends: an abort of an access the kernel made
    /// for the instruction at `world.swi_at` taken as if that instruction had
    /// aborted on its data, a transfer to the data abort's handler; any
    /// other as it is.
    pub fn settled(&mut self, unwind: Unwind) -> Unwind {
        let Unwind::Abort(address) = unwind else {
            return unwind;
        };
        let at = self.world.swi_at;
        let state = self.world.processor.state();
        self.world.last_abort = crate::os::Abort {
            pc: at,
            psr: state.cpsr,
            address,
        };
        let slot = self.world.env.slot(DATA_ABORT);
        let mut entered = state;
        let bits = if self.world.env.is_default(DATA_ABORT) {
            self.world.processor.bits()
        } else {
            slot.bits
        };
        entered.spsr[3] = state.cpsr;
        entered.banked[2][1] = at.wrapping_add(8);
        entered.cpsr = Mode::Abort.bits() | psr::I | (state.cpsr & psr::NZCV);
        entered.pc = slot.address;
        self.transfer(Transfer {
            bits,
            state: entered,
        })
    }

    /// The SWI's call nests past the bound: the supervisor stack overflows,
    /// which aborts at its guard page.
    pub fn overflowed(&self) -> Unwind {
        Unwind::Abort(self.memory.layout().stacks.supervisor.start - 4)
    }
}

impl Os<'_> {
    /// An FPA instruction met an exception its trap is enabled for: the
    /// registers as it left them dumped, the FPA's in FPEmulator's dump, and
    /// its error raised, as FPEmulator does, a routine's FPA work on the
    /// guest's behalf included.
    ///
    /// # Errors
    ///
    /// The unwind the raise leaves with.
    pub fn floating_point(
        &mut self,
        exception: tairix_riscos_arm::fpa::Exception,
    ) -> Result<(), Unwind> {
        let registers = self.current_registers();
        let cpu = self.world.processor.cpu();
        let (pc, psr) = (cpu.pc(), cpu.cpsr());
        self.dump_exception_registers(&registers, pc, psr);
        if let Err(Fail::Unwind(unwind)) = crate::fpemulator::dump(self) {
            return Err(unwind);
        }
        match self.error(crate::error::floating_point(exception)) {
            Fail::Error(block) => self.raise(block),
            Fail::Unwind(unwind) => Err(unwind),
        }
    }

    /// The context's FPA status register, as `RFS` reads it.
    #[must_use]
    pub fn fpsr(&mut self) -> u32 {
        self.world.processor.cpu().fpa().fpsr()
    }

    /// The context's FPA status register made `value`, as `WFS` writes it,
    /// its system ID kept.
    pub fn set_fpsr(&mut self, value: u32) {
        self.world.processor.cpu().fpa_mut().write_fpsr(value);
    }

    /// FPA register `n` as a double, as `STFD` stores it.
    ///
    /// # Errors
    ///
    /// The exception an enabled trap stopped the store with.
    pub fn fpa_double(&mut self, n: u8) -> Result<u64, tairix_riscos_arm::fpa::Exception> {
        let fpa = self.world.processor.cpu().fpa_mut();
        let [high, low, ..] = fpa.store(tairix_riscos_arm::fpa::Format::Double, n)?;
        Ok(u64::from(high) << 32 | u64::from(low))
    }

    /// FPA register `n` as `STFE` stores it.
    ///
    /// # Errors
    ///
    /// The exception an enabled trap stopped the store with.
    pub fn fpa_extended(&mut self, n: u8) -> Result<[u32; 3], tairix_riscos_arm::fpa::Exception> {
        let fpa = self.world.processor.cpu().fpa_mut();
        let [sign_exponent, high, low, _] =
            fpa.store(tairix_riscos_arm::fpa::Format::Extended, n)?;
        Ok([sign_exponent, high, low])
    }

    /// FPA register `n` loaded with `words`, as `LDFE` loads them.
    ///
    /// # Errors
    ///
    /// The exception an enabled trap stopped the load with.
    pub fn set_fpa_extended(
        &mut self,
        n: u8,
        [sign_exponent, high, low]: [u32; 3],
    ) -> Result<(), tairix_riscos_arm::fpa::Exception> {
        let fpa = self.world.processor.cpu().fpa_mut();
        fpa.load(
            tairix_riscos_arm::fpa::Format::Extended,
            n,
            [sign_exponent, high, low, 0],
        )
    }

    /// FPA register `n` as `STFP` stores it: the packed decimal's words, the
    /// fourth nought unless the FPSR's EP bit asks for it.
    ///
    /// # Errors
    ///
    /// The exception an enabled trap stopped the store with.
    pub fn fpa_packed(&mut self, n: u8) -> Result<[u32; 4], tairix_riscos_arm::fpa::Exception> {
        let fpa = self.world.processor.cpu().fpa_mut();
        fpa.store(tairix_riscos_arm::fpa::Format::Packed, n)
    }

    /// FPA register `n` loaded with the packed decimal `words`, as `LDFP`
    /// loads one.
    ///
    /// # Errors
    ///
    /// The exception an enabled trap stopped the load with.
    pub fn set_fpa_packed(
        &mut self,
        n: u8,
        words: [u32; 4],
    ) -> Result<(), tairix_riscos_arm::fpa::Exception> {
        let fpa = self.world.processor.cpu().fpa_mut();
        fpa.load(tairix_riscos_arm::fpa::Format::Packed, n, words)
    }

    /// FPA register `n` loaded with the double `bits`, as `LDFD` loads one.
    pub fn set_fpa_double(&mut self, n: u8, bits: u64) {
        let fpa = self.world.processor.cpu().fpa_mut();
        let [h0, h1, h2, h3, l0, l1, l2, l3] = bits.to_be_bytes();
        let words = [
            u32::from_be_bytes([h0, h1, h2, h3]),
            u32::from_be_bytes([l0, l1, l2, l3]),
            0,
            0,
        ];
        // A double's load raises no exception.
        let _ = fpa.load(tairix_riscos_arm::fpa::Format::Double, n, words);
    }
}

/// The kinds of exception the kernel has an error for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExceptionKind {
    /// An undefined instruction.
    Undefined,
    /// An instruction fetch that aborted.
    PrefetchAbort,
    /// A data transfer that aborted.
    DataAbort,
    /// A 26-bit address past 64 MiB.
    AddressException,
}

/// The user registers as an exception taken from code in `saved`'s mode
/// finds them: that mode's R13 and R14, but where it shares the exception's
/// bank, whose R14 the exception took for its return.
fn interrupted_registers(state: &State, saved: u32) -> [u32; 15] {
    let bank = Mode::from_bits(state.cpsr)
        .unwrap_or(Mode::Undefined)
        .bank();
    let interrupted = Mode::from_bits(saved).unwrap_or(Mode::User);
    let mut registers = state.user;
    [registers[13], registers[14]] = match interrupted.bank() {
        tairix_riscos_arm::psr::Bank::User => [state.user[13], state.user[14]],
        tairix_riscos_arm::psr::Bank::Fiq => [state.fiq[5], state.fiq[6]],
        other if other == bank => [state.banked[other.index() - 2][0], 0],
        other => state.banked[other.index() - 2],
    };
    registers
}

/// "Undefined instruction executed at &%0".
const UNDEFINED_INSTRUCTION: Error = Error {
    number: exception::UNDEFINED_INSTRUCTION,
    token: "UndefinedInstructionAt",
};
/// "Instruction fetch aborted at &%0".
const INSTRUCTION_ABORT: Error = Error {
    number: exception::PREFETCH_ABORT,
    token: "PrefetchAbortAt",
};
/// "Data transfer aborted at &%0".
const DATA_ABORT_ERROR: Error = Error {
    number: exception::DATA_ABORT,
    token: "DataAbortAt",
};
/// "Address exception raised at &%0".
const ADDRESS_EXCEPTION_ERROR: Error = Error {
    number: exception::ADDRESS_EXCEPTION,
    token: "AddressExceptionAt",
};

#[cfg(test)]
mod tests {
    use super::{hex, hex8, Choices};
    use crate::desktop::Depth;
    use crate::machine::Machine;
    use crate::memory::layout::{APPLICATION, RISC_OS_5, SHARED};
    use crate::memory::{Bits, MemoryError};
    use crate::testkit::{boot, boot_machine, Session, SLOT_BYTES};

    #[test]
    fn a_number_in_hex_drops_its_leading_noughts_but_one() {
        assert_eq!(hex(0).as_bytes(), b"0");
        assert_eq!(hex(0xA).as_bytes(), b"A");
        assert_eq!(hex(0x3E8).as_bytes(), b"3E8");
        assert_eq!(hex(0xFFFF_FD45).as_bytes(), b"FFFFFD45");
    }

    #[test]
    fn eight_hex_digits_keep_their_noughts() {
        assert_eq!(&hex8(0x3E8), b"000003E8");
        assert_eq!(&hex8(0xFFFF_FD45), b"FFFFFD45");
    }

    /// What a program that `declares` a profile is held to in `s`'s current
    /// slot, `chosen` chosen for its context, and what that slot then is.
    fn held(
        s: &mut Session,
        chosen: Option<Bits>,
        declares: Option<Bits>,
    ) -> (Result<Bits, MemoryError>, Option<Bits>) {
        s.kernel.os().choose(Choices {
            profile: chosen,
            ..Choices::NONE
        });
        let bits = s.kernel.os().hold_program(declares);
        let memory = s.kernel.memory();
        let slot = memory.current_slot().expect("its slot");
        (bits, memory.slot_bits(slot))
    }

    const BIT26: Option<Bits> = Some(Bits::Bit26);
    const BIT32: Option<Bits> = Some(Bits::Bit32);

    #[test]
    fn a_program_runs_on_what_was_chosen_else_what_it_declares_else_26_bit() {
        let mut s = boot(&SHARED);
        s.application(Bits::Bit32, SLOT_BYTES);
        for (chosen, declares, bits) in [
            (None, None, Bits::Bit26),
            (None, BIT32, Bits::Bit32),
            (None, BIT26, Bits::Bit26),
            (BIT32, None, Bits::Bit32),
            (BIT32, BIT26, Bits::Bit32),
            (BIT26, BIT32, Bits::Bit26),
        ] {
            assert_eq!(
                held(&mut s, chosen, declares),
                (Ok(bits), Some(bits)),
                "chosen {chosen:?}, declaring {declares:?}"
            );
        }
    }

    #[test]
    fn a_context_s_desktop_is_deep_until_the_user_or_the_age_of_its_software_settles_another() {
        use crate::release::Era;
        let mut s = boot(&SHARED);
        let mut os = s.kernel.os();
        assert_eq!(os.desktop_depth(), Depth::Bits32);
        assert_eq!(os.era(), None);
        os.settle_era(Era::Archimedes).expect("settled");
        assert_eq!(os.desktop_depth(), Depth::Bits4);
        assert_eq!(os.era(), Some(Era::Archimedes));
        os.choose(Choices {
            depth: Some(Depth::Bits8),
            ..Choices::NONE
        });
        assert_eq!(os.desktop_depth(), Depth::Bits8);
        os.settle_era(Era::Archimedes).expect("settled");
        assert_eq!(os.desktop_depth(), Depth::Bits8, "the user's choice stands");
    }

    /// Only a program that says nothing, and was given what no 26-bit
    /// program could have asked for, is taken to be the other kind.
    #[test]
    fn a_program_in_a_slot_past_26_bit_space_is_32_bit_unless_it_is_said_not_to_be() {
        let mut s = boot(&SHARED);
        s.application(Bits::Bit32, SHARED.top_26bit - APPLICATION + 0x1000);
        for (chosen, declares) in [(None, BIT26), (BIT26, None)] {
            assert_eq!(
                held(&mut s, chosen, declares),
                (Err(MemoryError::Not26Bit), BIT32),
                "chosen {chosen:?}, declaring {declares:?}"
            );
        }
        assert_eq!(held(&mut s, None, None), (Ok(Bits::Bit32), BIT32));
    }

    #[test]
    fn a_layout_of_one_profile_and_a_machine_run_every_program_on_theirs() {
        let mut s = boot(&RISC_OS_5);
        s.application(Bits::Bit32, SLOT_BYTES);
        for chosen in [None, BIT26, BIT32] {
            assert_eq!(held(&mut s, chosen, BIT26), (Ok(Bits::Bit32), BIT32));
        }
        let mut s = boot_machine(Machine::Archimedes);
        s.application(Bits::Bit26, SLOT_BYTES);
        for chosen in [None, BIT26, BIT32] {
            assert_eq!(held(&mut s, chosen, BIT32), (Ok(Bits::Bit26), BIT26));
        }
    }
}
