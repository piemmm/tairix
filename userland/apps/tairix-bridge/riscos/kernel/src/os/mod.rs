//! The kernel's core (`plans/RISCOS-EMULATOR.md` §4): the session's
//! processors, the calls the kernel makes into guest code and the run that
//! drives them, and [`Os`], the view every SWI and built-in module works
//! through.
//!
//! The kernel is Rust entered at a trap: a `SWI`, or a `UDF` fetched from
//! the host pages. Guest code the kernel calls — a vector claimant, a
//! module's entry, a handler — runs nested inside the Rust that called it,
//! to a bounded depth. Control that leaves for somewhere that never returns
//! (an error handler, an exit, a new program) unwinds every nested call
//! first, as RISC OS flattens its supervisor stack.

mod access;
mod call;
mod processor;

use alloc::boxed::Box;
use alloc::vec::Vec;

use tairix_fsmeta::preset::acorn::RISC_OS_EPOCH_TO_UNIX_SECS;
use tairix_riscos_arm::cpu::State;
use tairix_riscos_arm::profile::{Profile, BIT26};
use tairix_riscos_arm::psr;

pub use crate::clock::Deadlines;
pub use access::Reach;
#[cfg(test)]
pub(crate) use call::SLICE;
pub use call::{Ended, Entry, Returned, Target, Transfer, Unwind, Wait};
pub(crate) use processor::{Parked, Processor, PROFILES};

use crate::clock::Moment;
use crate::memory::layout::Layout;
use crate::memory::policy::Ceiling;
use crate::memory::{Bits, Memory, MemoryError};

/// The registers a SWI, a vector claimant or a handler is called with, and
/// answers in: R0 to R12 and the condition flags.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Regs {
    /// R0 to R12.
    pub r: [u32; 13],
    /// N, Z, C and V at their CPSR positions; nothing else.
    pub flags: u32,
}

impl Regs {
    /// R0 to R12 as given, every flag clear.
    #[must_use]
    pub const fn new(r: [u32; 13]) -> Self {
        Self { r, flags: 0 }
    }

    /// Whether `flag` (one of [`psr::N`], [`psr::Z`], [`psr::C`] and
    /// [`psr::V`]) is set.
    #[must_use]
    pub const fn flag(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }

    /// Sets or clears `flag`.
    pub const fn set_flag(&mut self, flag: u32, on: bool) {
        if on {
            self.flags |= flag;
        } else {
            self.flags &= !flag;
        }
        self.flags &= psr::NZCV;
    }

    /// R`n`'s low byte: all a byte-wide parameter reads.
    #[must_use]
    pub const fn byte(&self, n: usize) -> u8 {
        self.r[n].to_le_bytes()[0]
    }
}

/// A length, count or index the kernel holds, as a guest word: what the
/// kernel builds or reads is bounded far below 4 GiB, and saturating keeps
/// the conversion total. A constant's offsets are made with it too.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a length past what a word holds is made the most it holds first"
)]
#[must_use]
pub const fn len32(len: usize) -> u32 {
    if len >= u32::MAX as usize {
        u32::MAX
    } else {
        len as u32
    }
}

/// What the host says between slices of a long run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pulse {
    /// Carry on.
    Continue,
    /// Carry on to where the run can end, and end it there: another context
    /// is to have its turn.
    Turn,
    /// Stop the run: the context is to be stopped.
    Stop,
}

/// What can end a guest's wait, beside the host having something for it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ending {
    /// The clock, in time: the wait has a deadline, or the processor idles
    /// until the next interrupt.
    Clock,
    /// Input alone: the clock reaching the host's deadline only runs the
    /// timed work due then.
    Input,
}

/// 00:00:00 UTC on 1 January 2000 as [`Host::real_time`] reads it.
pub const MILLENNIUM: u64 = 36_524 * crate::clock::CENTISECONDS_PER_DAY;
/// 00:00:00 UTC on 1 January 1970, Unix time's start, as
/// [`Host::real_time`] reads it.
pub const UNIX_EPOCH: u64 = RISC_OS_EPOCH_TO_UNIX_SECS.unsigned_abs() * 100;

/// What the kernel asks of the session hosting it. The kernel is a pure
/// function of the bytes it is given, its input and these readings, so a
/// session replays exactly.
pub trait Host {
    /// The session's clock, which only moves on.
    fn monotonic(&mut self) -> Moment;

    /// The host's real time: centiseconds since 00:00:00 on 1 January 1900,
    /// UTC, the base of RISC OS's five-byte time.
    fn real_time(&mut self) -> u64;

    /// Said between slices of a run that goes on; [`Pulse::Stop`] ends it.
    fn pulse(&mut self) -> Pulse;

    /// Whether the slice is to end now rather than once its work is done:
    /// asked often, so a host whose clock tells how long the work took is
    /// heard on time however slow it is. One that does not say is heard once
    /// a slice.
    fn wants_word(&mut self) -> bool {
        false
    }

    /// The guest has nothing to do before the session's clock reaches
    /// `until`, or ever if none: the host waits until then or until it has
    /// something for the guest. `ending` says whether time alone can end
    /// the guest's wait. [`Pulse::Stop`] ends the run.
    fn wait(&mut self, until: Option<Moment>, ending: Ending) -> Pulse;

    /// The next input event the host holds for the guest, if any.
    fn input(&mut self) -> Option<crate::input::InputEvent>;

    /// `request` carried to `side`, its reply appended to `reply`. Where
    /// `parking`, the host may leave it [`Relayed::Pending`](crate::relay::Relayed::Pending)
    /// and give the reply later; otherwise it answers before returning. A
    /// relay [`Relayed::Failed`](crate::relay::Relayed::Failed) is seen as a
    /// filing system with no discs, or RISC OS's own fonts with no glyphs.
    fn relay(
        &mut self,
        side: crate::relay::Side,
        request: &[u8],
        reply: &mut Vec<u8>,
        parking: bool,
    ) -> crate::relay::Relayed;

    /// The speaker the session's sound plays through, if it has one; a host
    /// with none hears nothing, and the session's sound runs to the clock.
    fn speaker(&mut self) -> Option<crate::audio::Speaker> {
        None
    }

    /// `frames`, signed 16-bit little-endian samples at the speaker's rate,
    /// left then right, played after those before. A host with no speaker
    /// drops them.
    fn play(&mut self, _frames: &[u8]) {}

    /// The session's sound has fallen silent until the next
    /// [`Self::play`].
    fn hush(&mut self) {}

    /// The session's debugger's next request, waited for while the guest
    /// stands stopped; none where the session ends first. A host with no
    /// debugger has none.
    fn debug_request(&mut self) -> Option<crate::probe::session::Request> {
        None
    }

    /// Tells the session's debugger `report`.
    fn debug_report(&mut self, _report: crate::probe::session::Report<'_>) {}

    /// The session's debugger asked what it could not have: `why`. The
    /// session ends.
    fn debug_refused(&mut self, _why: &'static str) {}
}

/// What a session models: RISC OS 5 in a layout of its own, its guest given
/// a ceiling's RAM, or a machine in machine mode, whose layout, RAM and
/// release are its own.
#[derive(Clone, Copy, Debug)]
pub enum Model {
    /// RISC OS 5.
    RiscOs5 {
        /// The address space's layout.
        layout: &'static Layout,
        /// The RAM the guest has.
        ceiling: Ceiling,
    },
    /// Machine mode, modelling this machine.
    Machine(crate::machine::Machine),
}

impl Model {
    /// The layout its address space is made in.
    #[must_use]
    pub const fn layout(self) -> &'static Layout {
        match self {
            Self::RiscOs5 { layout, .. } => layout,
            Self::Machine(machine) => machine.layout(),
        }
    }

    /// The RAM its guest has, none where no ceiling holds it.
    fn ceiling(self) -> Option<Ceiling> {
        match self {
            Self::RiscOs5 { ceiling, .. } => Some(ceiling),
            Self::Machine(machine) => Ceiling::of_pages(machine.ram_pages()),
        }
    }

    /// The processor its 26-bit code runs on.
    const fn classic(self) -> &'static Profile {
        match self {
            Self::RiscOs5 { .. } => &BIT26,
            Self::Machine(machine) => machine.processor(),
        }
    }

    /// The machine machine mode models, none for RISC OS 5.
    const fn machine(self) -> Option<crate::machine::Machine> {
        match self {
            Self::RiscOs5 { .. } => None,
            Self::Machine(machine) => Some(machine),
        }
    }
}

/// What a session is made with.
pub struct Config {
    /// What it models.
    pub model: Model,
    /// Decoded pages each processor keeps: the memory policy's share for
    /// them.
    pub memo_pages: usize,
    /// The host.
    pub host: Box<dyn Host>,
    /// The VDU drivers, if the session has them.
    pub vdu: Option<crate::output::VduDrivers>,
    /// The built-in modules the session's other crates provide, besides the
    /// kernel's own.
    pub modules: &'static [&'static crate::module::Builtin],
    /// The TAIRiX locale's time zone, which the territory's zone is.
    pub zone: tairix_tz::Zone<'static>,
    /// The TAIRiX desktop's interface text, which the desktop font is.
    pub desktop_font: crate::desktop::DesktopFont,
    /// The desktop a session's Wimp sees: the TAIRiX work area, as decision
    /// 13 of `plans/RISCOS-EMULATOR.md` has it.
    pub desktop_screen: crate::desktop::DesktopScreen,
    /// The machine's memory pressure, which the session's caches give way
    /// to.
    pub pressure: &'static (dyn tairix_reclaim::PressureGauge + 'static),
    /// Where the session's caches record what they decide.
    pub log: &'static (dyn tairix_log::Sink + Sync),
    /// The key a session's cache hashes the keys a guest chooses under,
    /// drawn afresh for the session by the process that starts it.
    pub cache_key: tairix_hash::HashSeed,
    /// What the session does before its host waits in place for input or
    /// the clock, the guest drawing nothing more until it is woken: shows
    /// what it has drawn.
    pub show: Option<Show>,
    /// The chips that answer where the layout maps nothing.
    pub chips: Option<crate::machine::Chips>,
}

/// What a session does before its host waits in place for input or the
/// clock.
pub type Show = for<'a, 'b> fn(&'a mut Os<'b>);

/// The control register's soft copy at reset: the MMU, caches and write
/// buffer on.
const MMU_CONTROL: u32 = 0x00C5_387F;
/// MEMC's soft copy at reset: video on.
const MEMC: u32 = 0x0360_0400;
/// The system heap's size at reset.
const SYSTEM_HEAP_START: u32 = 32 * 1024;
/// The RMA's size at reset.
const RMA_START: u32 = 4 * 1024;
/// The FPA status programs run under from reset, as recorded on RISC OS 5:
/// invalid operation, division by zero and overflow trapped.
pub const APPLICATION_FPSR: u32 = tairix_riscos_arm::fpa::Exception::InvalidOperation.enable()
    | tairix_riscos_arm::fpa::Exception::DivisionByZero.enable()
    | tairix_riscos_arm::fpa::Exception::Overflow.enable();

/// A SWI's or a call's failure.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fail {
    /// An error: the address of its block in guest memory.
    Error(u32),
    /// Control leaves for somewhere that does not return here.
    Unwind(Unwind),
}

impl Fail {
    /// The abort of an access at `address`.
    #[must_use]
    pub const fn aborted(address: u32) -> Self {
        Self::Unwind(Unwind::Abort(address))
    }
}

impl From<Unwind> for Fail {
    fn from(unwind: Unwind) -> Self {
        Self::Unwind(unwind)
    }
}

/// What came of something whose refusal changes nothing: only control
/// leaving goes on.
///
/// # Errors
///
/// The unwind `outcome` met.
pub fn quietly(outcome: Result<(), Fail>) -> Result<(), Unwind> {
    match outcome {
        Err(Fail::Unwind(unwind)) => Err(unwind),
        Ok(()) | Err(Fail::Error(_)) => Ok(()),
    }
}

/// Why a run returned to the session.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    /// The instruction budget is spent; the context may run again.
    Budget,
    /// The context waits for what is named; it runs again when that comes.
    Waiting(Wait),
    /// The host stopped it.
    Stopped,
    /// Its program ended.
    Ended(Ended),
    /// It reached something the processor does not model, which the front
    /// end names.
    Unmodelled(tairix_riscos_arm::cpu::Unmodelled),
}

/// The outermost SWI from guest code being performed, or the exception
/// whose error is raised: the SWI's number, where its caller resumes and its
/// R10 to R12, which an error handler is given.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Frame {
    pub(crate) swi: Option<u32>,
    pub(crate) return_pc: u32,
    pub(crate) upper: [u32; 3],
}

/// The last abort the kernel did not expect, for `OS_ReadSysInfo` 7.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Abort {
    pub(crate) pc: u32,
    pub(crate) psr: u32,
    pub(crate) address: u32,
}

/// The kernel's fixed strings in guest memory, for `OS_ReadSysInfo` 9.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Strings {
    pub(crate) os_name: u32,
    pub(crate) build_date: u32,
    pub(crate) platform: u32,
}

/// The string `OS_GSInit` began, held for `OS_GSRead`.
pub(crate) struct GsState {
    pub(crate) base: u32,
    pub(crate) text: alloc::vec::Vec<u8>,
    pub(crate) flags: tairix_obey::gstrans::Flags,
    pub(crate) progress: tairix_obey::gstrans::Progress,
    pub(crate) generation: u32,
}

/// The kernel's scratch buffer in guest memory: room for the strings and
/// blocks it hands the SWIs it calls.
pub(crate) const SCRATCH: usize = 256;

/// The kernel's message file.
const KERNEL_MESSAGES: crate::msgtrans::OwnFile =
    crate::msgtrans::OwnFile::named(b"Resources:$.Resources.Kernel.Messages\0");

/// How the run stands with the host: when it is due its word, and whether it
/// has ended the turn.
#[derive(Default)]
pub(crate) struct Pace {
    /// The processor's work since the host last had its word.
    pub(crate) since_word: u64,
    /// The work, a SWI's own counted, since it was last asked whether it
    /// wants one.
    pub(crate) since_asked: u64,
    /// The host has said the context's turn is over.
    pub(crate) turn_over: bool,
}

/// Everything the kernel holds but the address space: the processors and
/// the kernel's own state. Kept apart from [`Memory`] so the address space
/// can hand itself to the code a change of it calls.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches of the run"
)]
pub struct World {
    pub(crate) processor: Processor,
    pub(crate) host: Box<dyn Host>,
    /// Where the kernel's host routines start.
    pub(crate) routines: u32,
    /// Guest calls in progress, each nested inside the Rust that made it.
    pub(crate) depth: u32,
    /// Built-in routines in progress that the host's own Rust called, each
    /// nested inside the Rust that called it.
    pub(crate) routines_nested: u32,
    /// The registers a built-in routine asked to leave with, and the depth
    /// of the call it asked in.
    pub(crate) leaving: Option<(u32, crate::env::Registers)>,
    /// SWIs the kernel's own Rust is performing within the program's: an
    /// input wait inside one cannot have the program's SWI performed again,
    /// which has run past its start.
    pub(crate) kernel_calls: u32,
    /// The address of the `SWI` being performed, or of the host routine
    /// running, where an access it makes that aborts is reported.
    pub(crate) swi_at: u32,
    /// Whether the host routine running was called from user mode, so that
    /// what it reaches for its caller it reaches with user mode's rights: a
    /// SWI's work is privileged however it was called.
    pub(crate) user_caller: bool,
    /// The OS SWI being performed.
    pub(crate) performing: u32,
    /// The outermost SWI from guest code being performed.
    pub(crate) frame: Option<Frame>,
    /// Where an unwinding transfer goes.
    pub(crate) transfer: Option<Transfer>,
    /// An unwind a call through the address space began, for after it.
    pub(crate) unwinding: Option<Unwind>,
    /// The error handler's transfer runs the callbacks due first.
    pub(crate) callbacks_first: bool,
    /// A `SWI` passed on by guest code that claimed the SWI vector is being
    /// performed.
    pub(crate) swi_passing: bool,
    pub(crate) in_interrupt: bool,
    pub(crate) env: crate::env::Environment,
    pub(crate) vectors: crate::vectors::Vectors,
    pub(crate) callbacks: crate::callbacks::Callbacks,
    pub(crate) clock: crate::clock::Clock,
    pub(crate) events: crate::events::Events,
    pub(crate) modules: crate::module::Modules,
    pub(crate) cli: crate::cli::State,
    pub(crate) vars: crate::vars::Index,
    pub(crate) input: crate::input::Input,
    pub(crate) cmos: crate::cmos::Cmos,
    pub(crate) errors: crate::error::Ring,
    pub(crate) titles: crate::dynamic::Titles,
    pub(crate) traps: alloc::vec::Vec<crate::traps::Trap>,
    pub(crate) devices: alloc::vec::Vec<u32>,
    pub(crate) last_abort: Abort,
    pub(crate) strings: Strings,
    pub(crate) scratch: u32,
    pub(crate) mmu_control: u32,
    pub(crate) memc: u32,
    pub(crate) gs: Option<GsState>,
    pub(crate) gs_generation: u32,
    /// What the SWI a wait unwound out of had done, for its performance
    /// again.
    pub(crate) continuation: Option<crate::input::Continuation>,
    /// That SWI's address and number, which the context performs again.
    pub(crate) resume: Option<(u32, u32)>,
    /// Whether guest code has run during the outermost SWI, which may then
    /// not be performed again from its start.
    pub(crate) guest_called: bool,
    pub(crate) pace: Pace,
    /// Host work not yet taken from the outermost run's instructions.
    pub(crate) charged: u64,
    pub(crate) vdu: Option<crate::output::VduDrivers>,
    /// The serial output stream's handle, and the printer stream's.
    pub(crate) serial_out: u32,
    pub(crate) printer: u32,
    pub(crate) resource_fs: crate::resourcefs::State,
    pub(crate) message_trans: crate::msgtrans::State,
    /// The ROM's resource files' block in the host pages.
    pub(crate) rom_resources: u32,
    /// The kernel's dictionary and MessageTrans's in the host pages.
    pub(crate) dictionaries: crate::dictionary::Dictionaries,
    /// The kernel's own message file, which its errors are looked up in.
    pub(crate) kernel_messages: crate::msgtrans::Own,
    /// An error is being looked up: one it raises takes the kernel's own
    /// text.
    pub(crate) translating: bool,
    pub(crate) territory: crate::territory::Manager,
    pub(crate) international: crate::international::State,
    pub(crate) fp_emulator: crate::fpemulator::State,
    pub(crate) vfp_support: crate::vfpsupport::State,
    pub(crate) buffers: crate::buffers::State,
    pub(crate) intkey: crate::intkey::State,
    pub(crate) country: crate::byte::Country,
    pub(crate) keyboard: crate::keyboard::Keyboard,
    pub(crate) uk: crate::territory::uk::State,
    pub(crate) zone: tairix_tz::Zone<'static>,
    pub(crate) desktop: crate::desktop::Desktop,
    pub(crate) pressure: &'static (dyn tairix_reclaim::PressureGauge + 'static),
    pub(crate) log: &'static (dyn tairix_log::Sink + Sync),
    pub(crate) cache_key: tairix_hash::HashSeed,
    pub(crate) extensions: crate::extension::Extensions,
    /// The session's contexts: the current one's own are the rest of the
    /// world's, every other's set aside here.
    pub(crate) contexts: crate::context::Contexts,
    /// The current context runs a program: from a transfer's load to the
    /// program's end.
    pub(crate) running: bool,
    /// The current context's relays for the SWI it performs.
    pub(crate) relays: crate::relay::Relays,
    pub(crate) show: Option<Show>,
    /// The sound device `SoundDMA` attached while it is live.
    pub(crate) sound: Option<&'static crate::audio::SoundDevice>,
    pub(crate) probe: crate::probe::Probe,
    pub(crate) machine: Option<crate::machine::Machine>,
    pub(crate) chips: crate::machine::Hooks,
}

impl World {
    /// A kernel routine's address on the host pages.
    pub(crate) const fn routine_address(&self, routine: crate::host::Routine) -> u32 {
        self.routines + 4 * routine.number()
    }
}

/// The kernel and the address space it runs in, for one session.
pub struct Kernel {
    memory: Memory,
    world: World,
}

/// The kernel as a SWI or a built-in module sees it: the address space and
/// everything else, apart, so either can be handed to code the other calls.
pub struct Os<'a> {
    pub(crate) memory: &'a mut Memory,
    pub(crate) world: &'a mut World,
}

/// Why a session could not be made.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BootError {
    /// The address space refused.
    Memory(MemoryError),
    /// Guest memory the kernel needs for itself was refused.
    NoMemory,
    /// A built-in module of this title is no provided module of the
    /// inventory, is given twice, or would not start.
    Module(&'static str),
    /// The processor refused the state a reset leaves it in.
    Processor,
    /// The VDU drivers hand out more routines than the host pages hold for
    /// them.
    VduRoutines,
    /// The VDU drivers would not start: the error's number, or none for an
    /// unwind.
    Vdu(Option<u32>),
}

impl From<MemoryError> for BootError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}

impl Kernel {
    /// A session's kernel: its address space laid out, its heaps made, its
    /// state as RISC OS 5's is at reset, with no task yet.
    pub fn new(config: Config) -> Result<Self, BootError> {
        let layout = config.model.layout();
        let mut memory = Memory::new(layout, config.model.ceiling().ok_or(BootError::NoMemory)?)?;
        let chips = crate::machine::attach(&mut memory, config.chips)?;
        let builtins = crate::module::arranged(config.modules)?;
        let routines = crate::host::install(&mut memory, crate::module::entry_count(&builtins))?;
        let address = |routine: crate::host::Routine| routines + 4 * routine.number();
        let installed = crate::module::install(&mut memory, &builtins, |entry| {
            address(crate::host::Routine::Builtin(entry))
        })?;
        let rom_resources = crate::resources::install(&mut memory, &builtins)?;
        let dictionaries = crate::dictionary::install(&mut memory)?;
        let bits = layout.kernel_bits();
        let mut host = config.host;
        let locale = crate::territory::uk::locale(config.zone, host.real_time());
        let world = World {
            processor: Processor::new(bits, config.model.classic(), config.memo_pages),
            host,
            routines,
            depth: 0,
            routines_nested: 0,
            leaving: None,
            kernel_calls: 0,
            swi_at: 0,
            user_caller: false,
            performing: 0,
            frame: None,
            transfer: None,
            unwinding: None,
            callbacks_first: false,
            swi_passing: false,
            in_interrupt: false,
            env: crate::env::Environment::new(
                crate::env::Buffers::NONE,
                |handler| address(crate::host::Routine::Handler(handler)),
                crate::memory::layout::APPLICATION,
            ),
            vectors: crate::vectors::Vectors::new(|vector| {
                address(crate::host::Routine::Vector(vector))
            })?,
            callbacks: crate::callbacks::Callbacks::new(),
            clock: crate::clock::Clock::new(),
            events: crate::events::Events::new(),
            modules: crate::module::Modules::new(),
            cli: crate::cli::State::new(),
            vars: crate::vars::Index::new(),
            input: crate::input::Input::new()?,
            cmos: crate::cmos::Cmos::new(locale, config.model.machine()),
            errors: crate::error::Ring::at(0),
            titles: crate::dynamic::Titles::new(),
            traps: alloc::vec::Vec::new(),
            devices: alloc::vec::Vec::new(),
            last_abort: Abort::default(),
            strings: Strings::default(),
            scratch: 0,
            mmu_control: MMU_CONTROL,
            memc: MEMC,
            gs: None,
            gs_generation: 0,
            continuation: None,
            resume: None,
            guest_called: false,
            pace: Pace::default(),
            charged: 0,
            vdu: config.vdu,
            serial_out: 0,
            printer: 0,
            resource_fs: crate::resourcefs::State::new(),
            message_trans: crate::msgtrans::State::new(),
            rom_resources,
            dictionaries,
            kernel_messages: crate::msgtrans::Own::new(),
            translating: false,
            territory: crate::territory::Manager::new(),
            international: crate::international::State::new(),
            fp_emulator: crate::fpemulator::State::new(),
            vfp_support: crate::vfpsupport::State::new(),
            buffers: crate::buffers::State::new(),
            intkey: crate::intkey::State::new(),
            country: crate::byte::Country::new(),
            keyboard: crate::keyboard::Keyboard::new(),
            uk: crate::territory::uk::State::new(),
            zone: config.zone,
            desktop: crate::desktop::Desktop::new(config.desktop_font, config.desktop_screen)?,
            pressure: config.pressure,
            log: config.log,
            cache_key: config.cache_key,
            extensions: crate::extension::Extensions::new(),
            contexts: crate::context::Contexts::new().ok_or(BootError::NoMemory)?,
            running: false,
            relays: crate::relay::Relays::new(),
            show: config.show,
            sound: None,
            probe: crate::probe::Probe::new(),
            machine: config.model.machine(),
            chips,
        };
        let mut kernel = Self { memory, world };
        kernel.world.modules.install(installed)?;
        kernel.boot()?;
        Ok(kernel)
    }

    /// The rest of a reset: the heaps, the kernel's buffers in them, the
    /// environment, the vectors' defaults, zero page and the variables.
    fn boot(&mut self) -> Result<(), BootError> {
        let layout = self.memory.layout();
        let heap_handler = self.world.routine_address(crate::host::Routine::HeapArea);
        for (heap, range, title, size) in [
            (
                crate::kheap::KernelHeap::System,
                layout.system_heap.clone(),
                &b"System heap"[..],
                SYSTEM_HEAP_START,
            ),
            (
                crate::kheap::KernelHeap::Rma,
                layout.rma.clone(),
                &b"Module area"[..],
                RMA_START,
            ),
        ] {
            let handler = crate::memory::Handler {
                code: heap_handler,
                workspace: heap.area(),
                bits: Bits::Bit32,
            };
            self.memory
                .create_system_area(heap.area(), range, title, handler, size, &mut self.world)
                .map_err(|_| BootError::NoMemory)?;
            let mut os = self.os();
            os.initialise_heap(heap, size)
                .map_err(|_| BootError::NoMemory)?;
        }
        let mut os = self.os();
        let claim =
            |os: &mut Os<'_>, bytes: u32| os.system_node(bytes).map_err(|_| BootError::NoMemory);
        let ring = claim(&mut os, crate::error::BUFFERS * crate::error::BUFFER_SIZE)?;
        os.world.errors = crate::error::Ring::at(ring);
        let buffers = crate::env::Buffers::claim(&mut os).map_err(|_| BootError::NoMemory)?;
        os.world.scratch = claim(&mut os, len32(SCRATCH))?;
        let ring = claim(&mut os, crate::cli::State::size())?;
        let expansion = claim(&mut os, len32(crate::cli::LONGEST))?;
        os.world.cli = crate::cli::State::at(ring, expansion);
        os.world.env = os.environment_at_reset(buffers);
        let release = os.release_answers();
        let name = release.name();
        for (slot, text) in [
            (0, Some(&name[..])),
            (1, release.built),
            (2, Some(crate::release::PLATFORM)),
        ] {
            // A string the release does not give is left nought.
            let Some(text) = text else {
                continue;
            };
            let at = claim(&mut os, len32(text.len()) + 1)?;
            os.write_terminated(at, text, 0, text.len() + 1)
                .map_err(|_| BootError::NoMemory)?;
            match slot {
                0 => os.world.strings.os_name = at,
                1 => os.world.strings.build_date = at,
                _ => os.world.strings.platform = at,
            }
        }
        os.reset_byte_vars();
        os.reset_mouse();
        os.world.vars.buffer = claim(&mut os, crate::vars::preset::BUFFER)?;
        os.set_presets().map_err(|_| BootError::NoMemory)?;
        let messages = claim(&mut os, KERNEL_MESSAGES.room())?;
        os.world.kernel_messages = KERNEL_MESSAGES
            .place(&mut os, messages)
            .map_err(|_| BootError::NoMemory)?;
        let keyboard = claim(&mut os, crate::keyboard::HANDLER_WORKSPACE + 4)?;
        os.write_word(keyboard + crate::keyboard::HANDLER_WORKSPACE, 0)
            .map_err(|_| BootError::NoMemory)?;
        os.world.keyboard.workspace = keyboard;
        os.world.keyboard.empty = keyboard + crate::keyboard::HANDLER_WORKSPACE;
        os.world.keyboard.exits = os.world.routine_address(crate::host::Routine::KeyExit(0));
        os.set_fpsr(APPLICATION_FPSR);
        // Before any module's code can run on them.
        let state = os.world.processor.state();
        let state = os.emptied_stacks(state);
        let bits = os.world.processor.bits();
        os.world
            .processor
            .load(bits, &state)
            .map_err(|_| BootError::Processor)?;
        os.create_ram_disc().map_err(|_| BootError::NoMemory)?;
        os.start_vdu()?;
        os.start_roms()?;
        os.start_country().map_err(|_| BootError::NoMemory)?;
        os.keyboard_arrives().map_err(|_| BootError::NoMemory)?;
        // The modules' callbacks run before the kernel's own message file is
        // opened.
        os.run_callbacks().map_err(|_| BootError::NoMemory)?;
        os.open_kernel_messages().map_err(|_| BootError::NoMemory)
    }

    /// The view SWIs work through.
    pub fn os(&mut self) -> Os<'_> {
        Os {
            memory: &mut self.memory,
            world: &mut self.world,
        }
    }

    /// Runs the current context for at most `budget` instructions, from the
    /// program a host call left it to where one did.
    pub fn run(&mut self, budget: u64) -> Outcome {
        self.os().run(budget)
    }

    /// The current processor's registers.
    pub fn state(&mut self) -> State {
        self.world.processor.state()
    }

    /// The profile the current code runs under.
    #[must_use]
    pub const fn bits(&self) -> Bits {
        self.world.processor.bits()
    }

    /// The address space.
    pub const fn memory(&mut self) -> &mut Memory {
        &mut self.memory
    }
}

#[cfg(test)]
mod tests;
