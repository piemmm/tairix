//! The Archimedes's chips as the built tiers model them, answering in the
//! guest MMU's device range, and their absence from a session not in machine
//! mode, which has timer 1 alone and stops any other privileged access to
//! their addresses where the tables map nothing, a stack's guard page aside.
//! An access no built tier models stops the processor at its instruction, the
//! refusal kept for the session to say why; one timer 1 needs the moment for
//! stops it to be made again.

use core::ops::Range;

use tairix_collections::BitVec;
use tairix_riscos_arm::bus::{Abort, Watch, Watching, Width};
use tairix_riscos_arm::cpu::Unmodelled;
use tairix_riscos_arm::mmu::{Device, PAGE_SIZE};
use tairix_riscos_kernel::machine::{Chips, Machine};
use tairix_riscos_kernel::memory::layout::Layout;
use tairix_riscos_kernel::os::Os;
use tairix_riscos_vdu::hardware::{self, Colour, Counts, COLOUR_REGISTERS};

use crate::boundary::{dma_address, place, register_at, Kind, Refusal, Register, Tier, Why};
use crate::ioc::{timer_read, Ioc};
use crate::memc::{self, Buffer, Memc};
use crate::timer::{AsksMoment, Timer};
use crate::vidc::{palette_word, Vidc1};

/// Where the session answers for absent chips: physically mapped RAM and
/// the chips' space.
const ABSENT: Range<u32> = place::PHYSICAL.start..place::CHIPS.end;
/// The processor vectors' writes, refused while IOC's interrupts, which a
/// program writes them to claim, are not modelled.
static VECTOR_GUARD: [Watch; 1] = [Watch {
    start: place::VECTORS.start,
    length: place::VECTORS.end - place::VECTORS.start,
    watching: Watching::Writes,
}];

/// The drivers' counts before any are taken.
const NO_COUNTS: Counts = Counts {
    placed: 0,
    laid_out: 0,
    pointer: 0,
    colours: [0; COLOUR_REGISTERS],
};

/// An Archimedes's chips, as tier 1 models them.
pub struct Archimedes {
    pub(crate) vidc: Vidc1,
    pub(crate) memc: Memc,
    ioc: Ioc,
    /// The drivers' counts as guest code last began to run, which a write
    /// the guest makes follows.
    drivers: Counts,
    /// The last access refused.
    refused: Option<Refusal>,
    /// A frame has been latched since the display was last asked for.
    pub(crate) latched: bool,
    /// The buffer the display was last told it shows, for a new one to
    /// damage every line.
    pub(crate) reported: Option<Buffer>,
    /// Cinit's writes as they stood when the hourglass last showed, which
    /// took the cursor from them.
    pub(crate) hourglass_took: Option<u32>,
    /// The display's lines damaged, kept between askings.
    pub(crate) lines: BitVec,
}

impl Archimedes {
    fn new() -> Self {
        Self {
            vidc: Vidc1::new(),
            memc: Memc::new(),
            ioc: Ioc::new(),
            drivers: NO_COUNTS,
            refused: None,
            latched: false,
            reported: None,
            hourglass_took: None,
            lines: BitVec::new(),
        }
    }

    /// Stops the processor's access, `refusal` kept for the session.
    fn refuse(&mut self, refusal: Option<Refusal>) -> Abort {
        self.refused = refusal;
        Abort::Unmodelled
    }

    /// A write of `word` to `address`, by a privileged mode.
    fn write_privileged(&mut self, address: u32, word: u32) -> Result<(), Abort> {
        let Some(register) = register_at(address, true, word) else {
            return Err(self.refuse(None));
        };
        let refusal = |why| {
            Some(Refusal {
                register,
                address,
                write: true,
                why,
            })
        };
        let accepted = match register.kind() {
            Kind::Palette | Kind::Border | Kind::CursorColour => {
                let colour = match register.kind() {
                    Kind::Palette => Colour::logical(register.number()),
                    Kind::Border => Some(Colour::BORDER),
                    _ => Colour::pointer(register.number()),
                };
                let Some(colour) = colour else {
                    return Err(self.refuse(refusal(Why::NotModelled)));
                };
                let drivers = self.drivers.colours[colour.index()];
                self.vidc.write(colour, word, drivers)
            }
            Kind::Vinit | Kind::Vstart | Kind::Vend | Kind::Cinit => {
                let generator = match register.kind() {
                    Kind::Vinit => memc::Register::Vinit,
                    Kind::Vstart => memc::Register::Vstart,
                    Kind::Vend => memc::Register::Vend,
                    _ => memc::Register::Cinit,
                };
                self.memc
                    .write(generator, dma_address(address), &self.drivers)
            }
            _ if Timer::owns(register) => {
                let [byte, ..] = word.to_le_bytes();
                return self
                    .ioc
                    .timer
                    .write(register, byte)
                    .map_err(|AsksMoment| self.refuse(None));
            }
            // Nothing the machine fits hears it.
            Kind::PrinterData | Kind::Bank if register.tier(true) == Some(Tier::One) => true,
            _ => return Err(self.refuse(refusal(Why::NotModelled))),
        };
        if accepted {
            Ok(())
        } else {
            Err(self.refuse(refusal(Why::RasterEffect)))
        }
    }
}

/// Whether a mode of `privileged` reaches `address` for a read, or a write
/// where `write`: the I/O space and every write past it are the privileged
/// modes' alone, and any mode reads the ROMs, as MEMC decides.
fn reachable(address: u32, write: bool, privileged: bool) -> bool {
    privileged || (!write && !place::IO.contains(&address))
}

/// What the data bus carries for a store of `width`: a narrow one's value in
/// every lane, as the ARM drives it.
const fn on_the_bus(value: u32, width: Width) -> u32 {
    match width {
        Width::Byte => (value & 0xFF) * 0x0101_0101,
        Width::Half => (value & 0xFFFF) * 0x0001_0001,
        Width::Word => value,
    }
}

/// The lanes of `bus` a load of `width` at `address` takes.
const fn lanes(bus: u32, address: u32, width: Width) -> u32 {
    bus >> (8 * (address & 3)) & width.mask()
}

impl Device for Archimedes {
    fn read(
        &mut self,
        address: u32,
        width: Width,
        privileged: bool,
        refused: Abort,
    ) -> Result<u32, Abort> {
        if !reachable(address, false, privileged) {
            return Err(refused);
        }
        let bus = register_at(address, false, 0).and_then(|register| self.ioc.read(register));
        if let Some(bus) = bus {
            return Ok(lanes(bus, address, width));
        }
        Err(self.refuse(Refusal::at(address, false, 0, Why::NotModelled)))
    }

    fn write(
        &mut self,
        address: u32,
        width: Width,
        value: u32,
        privileged: bool,
        refused: Abort,
    ) -> Result<(), Abort> {
        if !reachable(address, true, privileged) {
            return Err(refused);
        }
        self.write_privileged(address, on_the_bus(value, width))
    }

    fn fetch(&mut self, address: u32, privileged: bool, refused: Abort) -> Abort {
        if !reachable(address, false, privileged) {
            return refused;
        }
        self.refuse(Refusal::at(address, false, 0, Why::NotModelled))
    }
}

/// The chips' absence, from a session not in machine mode: timer 1, which
/// RISC OS leaves to programs on every machine, and nothing more. Another
/// privileged access the tables find nothing mapped at stops the program, as
/// one written for the machine would reach the chips there. A mapped page is
/// memory, and a stack's guard page is there to abort an overflow, so both
/// abort as the tables say.
pub struct Absent {
    /// The session's layout, learnt before guest code runs.
    layout: Option<&'static Layout>,
    timer: Timer,
    refused: Option<Refusal>,
}

impl Absent {
    const fn new() -> Self {
        Self {
            layout: None,
            timer: Timer::new(),
            refused: None,
        }
    }

    /// The register of timer 1 a privileged access to `address` reaches,
    /// `refused` what the tables say of it.
    fn timer_at(&self, address: u32, privileged: bool, refused: Abort) -> Option<Register> {
        if !self.reaches(address, privileged, refused) {
            return None;
        }
        register_at(address, false, 0).filter(|&register| Timer::owns(register))
    }

    /// Whether an access to `address`, `refused` by the tables, is one that
    /// would reach the machine's chips.
    fn reaches(&self, address: u32, privileged: bool, refused: Abort) -> bool {
        privileged
            && refused == Abort::Translation
            && self
                .layout
                .is_some_and(|layout| reaches_chips(layout, address))
    }

    fn refuse(
        &mut self,
        address: u32,
        write: bool,
        value: u32,
        privileged: bool,
        refused: Abort,
    ) -> Abort {
        if !self.reaches(address, privileged, refused) {
            return refused;
        }
        let Some(refusal) = Refusal::outside_machine_mode(address, write, value) else {
            return refused;
        };
        self.refused = Some(refusal);
        Abort::Unmodelled
    }
}

impl Device for Absent {
    fn read(
        &mut self,
        address: u32,
        width: Width,
        privileged: bool,
        refused: Abort,
    ) -> Result<u32, Abort> {
        if let Some(register) = self.timer_at(address, privileged, refused) {
            return Ok(lanes(timer_read(&self.timer, register), address, width));
        }
        Err(self.refuse(address, false, 0, privileged, refused))
    }

    fn write(
        &mut self,
        address: u32,
        width: Width,
        value: u32,
        privileged: bool,
        refused: Abort,
    ) -> Result<(), Abort> {
        let word = on_the_bus(value, width);
        if let Some(register) = self.timer_at(address, privileged, refused) {
            let [byte, ..] = word.to_le_bytes();
            return self.timer.write(register, byte).map_err(|AsksMoment| {
                self.refused = None;
                Abort::Unmodelled
            });
        }
        Err(self.refuse(address, true, word, privileged, refused))
    }

    fn fetch(&mut self, address: u32, privileged: bool, refused: Abort) -> Abort {
        self.refuse(address, false, 0, privileged, refused)
    }
}

/// Whether an unmapped `address` of `layout` is where a program written for
/// the machine reaches its chips: anywhere but the page below a stack, which
/// catches its overflow.
fn reaches_chips(layout: &Layout, address: u32) -> bool {
    let guard = |stack: &Range<u32>| stack.start.saturating_sub(PAGE_SIZE)..stack.start;
    !layout
        .stacks
        .all()
        .into_iter()
        .any(|stack| guard(stack).contains(&address))
}

/// The chips' absence told the session's layout before guest code runs, and
/// its timer the moment where an access asked it.
fn sync_absent(os: &mut Os<'_>) {
    let layout = os.layout();
    let asks = asks_absent(os);
    let now = if asks { Some(os.moment()) } else { None };
    if let Some(absent) = os.chips::<Absent>() {
        absent.layout = Some(layout);
        absent.timer.learn(now);
    }
}

/// Whether the chips' absence stopped the processor for the moment it is.
fn asks_absent(os: &mut Os<'_>) -> bool {
    os.chips::<Absent>()
        .is_some_and(|absent| absent.timer.asks())
}

/// The desktop's screen placed `start` bytes into its memory, as the machine
/// the program was made for has MEMC show it from there: what it reached.
fn placing(os: &mut Os<'_>, start: u32) -> Option<Unmodelled> {
    let refusal = Refusal::desktop_placed(start)?;
    os.chips::<Absent>()?.refused = Some(refusal);
    Some(Unmodelled::Access {
        address: refusal.address,
        write: refusal.write,
    })
}

/// Whether the Archimedes's chips did.
fn asks(os: &mut Os<'_>) -> bool {
    os.chips::<Archimedes>()
        .is_some_and(|chips| chips.ioc.timer.asks())
}

/// The chips a session modelling `machine` in machine mode answers through,
/// or their absence for a session outside it; none where the host has no
/// room for them.
#[must_use]
pub fn chips(machine: Option<Machine>) -> Option<Chips> {
    match machine {
        Some(Machine::Archimedes) => {
            let device = tairix_collections::try_box(Archimedes::new()).ok()?;
            Some(Chips {
                device,
                range: place::CHIPS,
                guards: &VECTOR_GUARD,
                frame: Some(frame),
                waiting: Some(waiting),
                sync: Some(sync),
                asks: Some(asks),
                placing: None,
            })
        }
        None => {
            let device = tairix_collections::try_box(Absent::new()).ok()?;
            Some(Chips {
                device,
                range: ABSENT,
                guards: &[],
                frame: None,
                waiting: None,
                sync: Some(sync_absent),
                asks: Some(asks_absent),
                placing: Some(placing),
            })
        }
    }
}

/// A vertical sync: what the chips hold latched, and the picture theirs to
/// show from here.
fn frame(os: &mut Os<'_>) {
    latch(os);
    if let Some(chips) = os.chips::<Archimedes>() {
        chips.latched = true;
    }
}

/// MEMC's pointers latched for a frame, and each colour register VIDC1 was
/// written with since the last taking effect, unless the drivers have set it
/// since, as their later write to it would.
fn latch(os: &mut Os<'_>) {
    let (Some(counts), Some(placed)) = (hardware::counts(os), hardware::placed(os)) else {
        return;
    };
    let Some(chips) = os.chips::<Archimedes>() else {
        return;
    };
    let video = chips.memc.next(&counts, placed);
    chips.memc.frame(video);
    let written = chips.vidc.take();
    let mut held = [None; COLOUR_REGISTERS];
    for (index, pending) in written.iter().enumerate() {
        let Some(pending) = pending.filter(|pending| pending.drivers == counts.colours[index])
        else {
            continue;
        };
        held[index] = Some(pending.value);
        if let Some(colour) = Colour::at(index) {
            hardware::set_colour(os, colour, palette_word(pending.value));
        }
    }
    let Some(shown) = hardware::colour_words(os) else {
        return;
    };
    let work = os.work_done();
    if let Some(chips) = os.chips::<Archimedes>() {
        chips.vidc.begin(&shown, &held);
        chips.ioc.frame(work);
    }
}

/// Whether the next vertical sync changes what is shown: the screen stored
/// into, a colour register written, or MEMC's pointers to latch anew.
fn waiting(os: &mut Os<'_>) -> bool {
    if os.display_damaged() {
        return true;
    }
    let (Some(counts), Some(placed)) = (hardware::counts(os), hardware::placed(os)) else {
        return false;
    };
    os.chips::<Archimedes>().is_some_and(|chips| {
        chips.vidc.waiting() || chips.memc.shown() != Some(chips.memc.next(&counts, placed))
    })
}

/// The drivers' counts, the interrupts waiting, and the moment where timer 1
/// asked it, taken before guest code runs, the drivers' state latched first
/// where nothing yet is, so the first frame begins from it; a colour, `Vstart`
/// or `Vend` they have set since, which the program has not written this frame,
/// changes from what they set.
fn sync(os: &mut Os<'_>) {
    if os
        .chips::<Archimedes>()
        .is_some_and(|chips| chips.memc.shown().is_none())
    {
        latch(os);
    }
    let Some(counts) = hardware::counts(os) else {
        return;
    };
    let (coloured, laid_out) = os.chips::<Archimedes>().map_or((false, false), |chips| {
        (
            chips.drivers.colours != counts.colours,
            chips.drivers.laid_out != counts.laid_out,
        )
    });
    let shown = if coloured {
        hardware::colour_words(os)
    } else {
        None
    };
    let placed = if laid_out { hardware::placed(os) } else { None };
    let (work, tick) = (os.work_done(), os.tick_waiting());
    let synced = hardware::sync_waiting(os);
    let now = if asks(os) { Some(os.moment()) } else { None };
    if let Some(chips) = os.chips::<Archimedes>() {
        chips.ioc.follow(work, tick, synced);
        chips.ioc.timer.learn(now);
        if let Some(shown) = shown {
            chips
                .vidc
                .follow(&shown, (&chips.drivers.colours, &counts.colours));
        }
        if let Some(placed) = placed {
            let video = chips.memc.next(&counts, placed);
            chips.memc.follow(video);
        }
        chips.drivers = counts;
    }
}

/// Why the processor stopped at `address` for a read, or a write where
/// `write`: what the chips refused at the word the access reached; else, in
/// machine mode, what the boundary names there, as for a stop the memory
/// system makes before the chips are asked.
#[must_use]
pub fn refusal(os: &mut Os<'_>, address: u32, write: bool) -> Option<Refusal> {
    let reached = |kept: &Refusal| (kept.address & !3) == (address & !3) && kept.write == write;
    if let Some(chips) = os.chips::<Archimedes>() {
        return chips
            .refused
            .take()
            .filter(reached)
            .map(|kept| Refusal { address, ..kept })
            .or_else(|| Refusal::at(address, write, 0, Why::NotModelled));
    }
    os.chips::<Absent>()
        .and_then(|absent| absent.refused.take())
        .filter(reached)
        .map(|kept| Refusal { address, ..kept })
}

#[cfg(test)]
mod tests;
