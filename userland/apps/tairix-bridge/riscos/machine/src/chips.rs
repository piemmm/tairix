//! The Archimedes's chips as the built tiers model them, answering in the
//! guest MMU's device range, and their absence from a session not in machine
//! mode, which stops a program reaching for them. An access no tier models
//! stops the processor at its instruction, the refusal kept for the session
//! to say why.

use tairix_collections::BitVec;
use tairix_riscos_arm::bus::{Abort, Watch, Watching, Width};
use tairix_riscos_arm::mmu::Device;
use tairix_riscos_kernel::machine::{Chips, Machine};
use tairix_riscos_kernel::os::Os;
use tairix_riscos_vdu::hardware::{self, Colour, Counts, COLOUR_REGISTERS};

use crate::boundary::{dma_address, place, register_at, Kind, Refusal, Why};
use crate::memc::{self, Memc};
use crate::vidc::{palette_word, Vidc1};

/// Where the session answers for absent chips: physically mapped RAM and
/// the chips' space.
const ABSENT: core::ops::Range<u32> = place::PHYSICAL.start..place::CHIPS.end;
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
    /// The drivers' counts as guest code last began to run, which a write
    /// the guest makes follows.
    drivers: Counts,
    /// The last access refused.
    refused: Option<Refusal>,
    /// What the display was last told it shows, for a change of latch to
    /// damage every line.
    pub(crate) reported: Option<memc::Video>,
    /// Cinit's writes as they stood when the hourglass last showed, which
    /// took the cursor from them.
    pub(crate) hourglass_took: Option<u32>,
    /// The display's lines damaged, kept between askings.
    pub(crate) lines: BitVec,
}

impl Archimedes {
    const fn new() -> Self {
        Self {
            vidc: Vidc1::new(),
            memc: Memc::new(),
            drivers: NO_COUNTS,
            refused: None,
            reported: None,
            hourglass_took: None,
            lines: BitVec::new(),
        }
    }

    /// Refuses the access to `register_at` names, kept for the session.
    fn refuse(&mut self, address: u32, write: bool, value: u32, why: Why) -> Abort {
        self.refused = register_at(address, write, value).map(|register| Refusal {
            register,
            address,
            write,
            why,
        });
        Abort::Unmodelled
    }

    /// A write of `word` to `address`, by a privileged mode.
    fn write_privileged(&mut self, address: u32, word: u32) -> Result<(), Abort> {
        let Some(register) = register_at(address, true, word) else {
            return Err(self.refuse(address, true, word, Why::NotModelled));
        };
        let accepted = match register.kind {
            Kind::Palette | Kind::Border | Kind::CursorColour => {
                let colour = match register.kind {
                    Kind::Palette => Colour::Logical(register.number),
                    Kind::Border => Colour::Border,
                    _ => Colour::Pointer(register.number),
                };
                let drivers = self.drivers.colours[colour.index()];
                self.vidc.write(colour, word, drivers)
            }
            Kind::Vinit | Kind::Vstart | Kind::Vend | Kind::Cinit => {
                let generator = match register.kind {
                    Kind::Vinit => memc::Register::Vinit,
                    Kind::Vstart => memc::Register::Vstart,
                    Kind::Vend => memc::Register::Vend,
                    _ => memc::Register::Cinit,
                };
                self.memc
                    .write(generator, dma_address(address), &self.drivers)
            }
            _ => return Err(self.refuse(address, true, word, Why::NotModelled)),
        };
        if accepted {
            Ok(())
        } else {
            Err(self.refuse(address, true, word, Why::RasterEffect))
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

impl Device for Archimedes {
    fn read(
        &mut self,
        address: u32,
        _width: Width,
        privileged: bool,
        refused: Abort,
    ) -> Result<u32, Abort> {
        if !reachable(address, false, privileged) {
            return Err(refused);
        }
        Err(self.refuse(address, false, 0, Why::NotModelled))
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
        self.refuse(address, false, 0, Why::NotModelled)
    }
}

/// The chips' absence, from a session not in machine mode: a privileged
/// access to an Archimedes's hardware where the layout maps nothing stops
/// the program, as one written for the machine would reach it.
#[derive(Default)]
pub struct Absent {
    refused: Option<Refusal>,
}

impl Absent {
    fn refuse(
        &mut self,
        address: u32,
        write: bool,
        value: u32,
        privileged: bool,
        refused: Abort,
    ) -> Abort {
        let Some(register) = register_at(address, write, value).filter(|_| privileged) else {
            return refused;
        };
        self.refused = Some(Refusal {
            register,
            address,
            write,
            why: Why::NotMachineMode,
        });
        Abort::Unmodelled
    }
}

impl Device for Absent {
    fn read(
        &mut self,
        address: u32,
        _width: Width,
        privileged: bool,
        refused: Abort,
    ) -> Result<u32, Abort> {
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
        Err(self.refuse(address, true, on_the_bus(value, width), privileged, refused))
    }

    fn fetch(&mut self, address: u32, privileged: bool, refused: Abort) -> Abort {
        self.refuse(address, false, 0, privileged, refused)
    }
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
            })
        }
        None => {
            let device = tairix_collections::try_box(Absent::default()).ok()?;
            Some(Chips {
                device,
                range: ABSENT,
                guards: &[],
                frame: None,
                waiting: None,
                sync: None,
            })
        }
    }
}

/// A vertical sync: MEMC's pointers latched for the frame, and each colour
/// register VIDC1 was written with since the last taking effect, unless the
/// drivers have set it since, as their later write to it would.
fn frame(os: &mut Os<'_>) {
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
    if let Some(chips) = os.chips::<Archimedes>() {
        chips.vidc.begin(&shown, &held);
    }
}

/// Whether the next vertical sync changes what is shown: a colour register
/// written, or MEMC's pointers to latch anew.
fn waiting(os: &mut Os<'_>) -> bool {
    let (Some(counts), Some(placed)) = (hardware::counts(os), hardware::placed(os)) else {
        return false;
    };
    os.chips::<Archimedes>().is_some_and(|chips| {
        chips.vidc.waiting() || chips.memc.shown() != Some(chips.memc.next(&counts, placed))
    })
}

/// The drivers' counts taken before guest code runs.
fn sync(os: &mut Os<'_>) {
    let Some(counts) = hardware::counts(os) else {
        return;
    };
    if let Some(chips) = os.chips::<Archimedes>() {
        chips.drivers = counts;
    }
}

/// Why the processor stopped at `address` for a read, or a write where
/// `write`: what the chips refused there, else what the boundary names
/// there, the session being in machine mode where `machine`.
#[must_use]
pub fn refusal(os: &mut Os<'_>, address: u32, write: bool, machine: bool) -> Option<Refusal> {
    let kept = if machine {
        os.chips::<Archimedes>()
            .and_then(|chips| chips.refused.take())
    } else {
        os.chips::<Absent>().and_then(|chips| chips.refused.take())
    };
    let why = if machine {
        Why::NotModelled
    } else {
        Why::NotMachineMode
    };
    kept.filter(|kept| kept.address == address && kept.write == write)
        .or_else(|| {
            register_at(address, write, 0).map(|register| Refusal {
                register,
                address,
                write,
                why,
            })
        })
}

#[cfg(test)]
mod tests;
