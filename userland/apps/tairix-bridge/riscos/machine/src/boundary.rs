//! The boundary (`plans/RISCOS-EMULATOR.md` §12): every register of an
//! Archimedes's I/O space, and every other place a program reaches its
//! hardware, by the tier that models it or by none. The chips answer by it,
//! a refusal is named by it, and a test walks the whole space against it.
//!
//! The decoding is the VLSI ARM family data manual's: MEMC passes an access
//! from &3000000 to the I/O controllers, where IOC answers with A21 set, A20
//! and A19 its cycle type and A18 to A16 its bank, bank nought its own
//! registers by A6 to A2; a write from &3400000 to &35FFFFF is VIDC's, the
//! register in the word's top six bits; one from &3600000 to &37FFFFF is
//! MEMC's DMA address generators and control register, A19 to A17 choosing
//! and A16 to A2 the value; one from &3800000 MEMC's address translator; and
//! a read from &3400000 the ROMs.

use core::fmt;
use core::ops::Range;

/// A tier of machine mode.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Tier {
    /// Exact without cycle timing.
    One,
    /// The timed machine.
    Two,
    /// The rest of the machines.
    Three,
}

impl fmt::Display for Tier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let number = match self {
            Self::One => 1,
            Self::Two => 2,
            Self::Three => 3,
        };
        write!(f, "tier {number}")
    }
}

/// What a register belongs to.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Chip {
    /// The I/O controller.
    Ioc,
    /// The video controller.
    Vidc1,
    /// The memory controller.
    Memc,
    /// The devices on IOC's peripheral banks and below IOC.
    Peripherals,
    /// The ROMs.
    Rom,
    /// The processor's memory: physically mapped RAM, the vectors.
    Memory,
}

impl fmt::Display for Chip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ioc => "IOC",
            Self::Vidc1 => "VIDC1",
            Self::Memc => "MEMC",
            Self::Peripherals => "the peripherals",
            Self::Rom => "the ROMs",
            Self::Memory => "memory",
        })
    }
}

/// What a register is, those of a kind told apart by number.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(u8)]
pub enum Kind {
    /// IOC's control register.
    IocControl,
    /// IOC's serial data, the keyboard's link.
    IocSerial,
    /// An interrupt status: IRQ A, IRQ B, FIQ.
    IocStatus,
    /// An interrupt request: IRQ A, IRQ B, FIQ.
    IocRequest,
    /// The IRQ clear register.
    IocClear,
    /// An interrupt mask: IRQ A, IRQ B, FIQ.
    IocMask,
    /// A timer's low byte: its count read, its latch written.
    TimerLow,
    /// A timer's high byte.
    TimerHigh,
    /// A timer's go command.
    TimerGo,
    /// A timer's latch command.
    TimerLatch,
    /// An address among IOC's own that holds no register.
    IocUnused,
    /// One of IOC's peripheral banks, 1 to 7.
    Bank,
    /// The latch holding the printer port's data lines, on bank 5.
    PrinterData,
    /// The identity an I/O extension block gives, on bank 5 of the later
    /// machines that have one.
    ExtensionId,
    /// The I/O space below IOC's.
    LowerIo,
    /// A palette register, 0 to 15.
    Palette,
    /// The border colour.
    Border,
    /// A cursor colour, 1 to 3.
    CursorColour,
    /// A stereo image register, by channel.
    Stereo,
    /// A timing register, from the horizontal cycle to the vertical cursor
    /// end.
    Timing,
    /// The sound frequency register.
    SoundFrequency,
    /// VIDC1's control register.
    VidcControl,
    /// A register address VIDC1 reserves, numbered in its slots' order.
    VidcReserved,
    /// The initial video address.
    Vinit,
    /// The video buffer's start.
    Vstart,
    /// The video buffer's end.
    Vend,
    /// The cursor's address.
    Cinit,
    /// The next sound buffer's start.
    Sstart,
    /// The next sound buffer's end.
    SendN,
    /// The sound pointer.
    Sptr,
    /// MEMC's control register.
    MemcControl,
    /// MEMC's logical-to-physical address translator.
    Translator,
    /// Low ROM, which the machine does not fit.
    LowRom,
    /// High ROM beyond what the session holds there.
    HighRom,
    /// Physically mapped RAM no part of RISC OS holds.
    PhysicalRam,
    /// The processor vectors.
    Vectors,
}

/// Every kind, in the order the protocol numbers them.
pub const KINDS: [Kind; 36] = [
    Kind::IocControl,
    Kind::IocSerial,
    Kind::IocStatus,
    Kind::IocRequest,
    Kind::IocClear,
    Kind::IocMask,
    Kind::TimerLow,
    Kind::TimerHigh,
    Kind::TimerGo,
    Kind::TimerLatch,
    Kind::IocUnused,
    Kind::Bank,
    Kind::PrinterData,
    Kind::ExtensionId,
    Kind::LowerIo,
    Kind::Palette,
    Kind::Border,
    Kind::CursorColour,
    Kind::Stereo,
    Kind::Timing,
    Kind::SoundFrequency,
    Kind::VidcControl,
    Kind::VidcReserved,
    Kind::Vinit,
    Kind::Vstart,
    Kind::Vend,
    Kind::Cinit,
    Kind::Sstart,
    Kind::SendN,
    Kind::Sptr,
    Kind::MemcControl,
    Kind::Translator,
    Kind::LowRom,
    Kind::HighRom,
    Kind::PhysicalRam,
    Kind::Vectors,
];

/// VIDC1's timing registers, by number from the horizontal cycle.
const TIMING: [&str; 16] = [
    "horizontal cycle",
    "horizontal sync width",
    "horizontal border start",
    "horizontal display start",
    "horizontal display end",
    "horizontal border end",
    "horizontal cursor start",
    "horizontal interlace",
    "vertical cycle",
    "vertical sync width",
    "vertical border start",
    "vertical display start",
    "vertical display end",
    "vertical border end",
    "vertical cursor start",
    "vertical cursor end",
];

/// The bank the floppy disc controller is on.
const FLOPPY: u8 = 1;
/// The bank Econet's interface is on, in a machine fitted with one.
const ECONET: u8 = 2;
/// The bank the machine's own latches are on.
const LATCHES: u8 = 5;

/// The interrupt controllers, by number.
const CONTROLLERS: [&str; 3] = ["IRQ A", "IRQ B", "FIQ"];

/// How many register slots VIDC1 reserves.
const RESERVED_SLOTS: u8 = 18;
/// Those slots, in order: a reserved register's number is its slot's place.
const RESERVED: [u8; RESERVED_SLOTS as usize] = [
    20, 21, 22, 23, 49, 50, 51, 52, 53, 54, 55, 57, 58, 59, 60, 61, 62, 63,
];

/// The bits of IOC's control register the I²C bus's data and clock lines
/// are, which tier 3 models; tier 2 the rest.
pub const I2C_LINES: u32 = 0b11;

impl Kind {
    /// Its number in the protocol, its place in [`KINDS`].
    #[must_use]
    pub const fn index(self) -> u8 {
        self as u8
    }

    /// The kind numbered `index`.
    #[must_use]
    pub fn from_index(index: u8) -> Option<Self> {
        KINDS.get(usize::from(index)).copied()
    }

    /// What it belongs to.
    #[must_use]
    pub const fn chip(self) -> Chip {
        match self {
            Self::IocControl
            | Self::IocSerial
            | Self::IocStatus
            | Self::IocRequest
            | Self::IocClear
            | Self::IocMask
            | Self::TimerLow
            | Self::TimerHigh
            | Self::TimerGo
            | Self::TimerLatch
            | Self::IocUnused => Chip::Ioc,
            Self::Bank | Self::PrinterData | Self::ExtensionId | Self::LowerIo => Chip::Peripherals,
            Self::Palette
            | Self::Border
            | Self::CursorColour
            | Self::Stereo
            | Self::Timing
            | Self::SoundFrequency
            | Self::VidcControl
            | Self::VidcReserved => Chip::Vidc1,
            Self::Vinit
            | Self::Vstart
            | Self::Vend
            | Self::Cinit
            | Self::Sstart
            | Self::SendN
            | Self::Sptr
            | Self::MemcControl
            | Self::Translator => Chip::Memc,
            Self::LowRom | Self::HighRom => Chip::Rom,
            Self::PhysicalRam | Self::Vectors => Chip::Memory,
        }
    }

    /// The numbers its registers take.
    #[must_use]
    pub const fn numbers(self) -> Range<u8> {
        match self {
            Self::IocStatus | Self::IocRequest | Self::IocMask => 0..3,
            Self::TimerLow | Self::TimerHigh | Self::TimerGo | Self::TimerLatch => 0..4,
            Self::Bank => 1..8,
            Self::Palette | Self::Timing => 0..16,
            Self::CursorColour => 1..4,
            Self::Stereo => 0..8,
            Self::VidcReserved => 0..RESERVED_SLOTS,
            _ => 0..1,
        }
    }
}

/// A register: its kind, and its number among those of the kind.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Register {
    kind: Kind,
    number: u8,
}

impl Register {
    const fn of(kind: Kind) -> Self {
        Self { kind, number: 0 }
    }

    /// `kind`'s register `number`, which the decoding keeps among the
    /// kind's numbers.
    const fn numbered(kind: Kind, number: u8) -> Self {
        Self { kind, number }
    }

    /// The register numbered `number` of `kind`, if the kind has one.
    #[must_use]
    pub const fn checked(kind: Kind, number: u8) -> Option<Self> {
        let range = kind.numbers();
        if range.start <= number && number < range.end {
            Some(Self::numbered(kind, number))
        } else {
            None
        }
    }

    /// Its kind.
    #[must_use]
    pub const fn kind(self) -> Kind {
        self.kind
    }

    /// Its number, within [`Kind::numbers`].
    #[must_use]
    pub const fn number(self) -> u8 {
        self.number
    }

    /// The tier that models a read of it, or a write where `write`, if one
    /// does; a register some of whose bits another tier models names the
    /// tier of the bits the rest are.
    #[must_use]
    pub const fn tier(self, write: bool) -> Option<Tier> {
        match self.kind {
            Kind::Palette
            | Kind::Border
            | Kind::CursorColour
            | Kind::Vinit
            | Kind::Vstart
            | Kind::Vend
            | Kind::Cinit => Some(Tier::One),
            Kind::PrinterData if write => Some(Tier::One),
            Kind::IocControl | Kind::ExtensionId if !write => Some(Tier::One),
            Kind::IocStatus if !write && self.number == 0 => Some(Tier::One),
            // The one RISC OS leaves to programs.
            Kind::TimerLow | Kind::TimerHigh | Kind::TimerGo | Kind::TimerLatch
                if self.number == 1 =>
            {
                Some(Tier::One)
            }
            Kind::Bank if self.number == ECONET => Some(Tier::One),
            Kind::IocControl
            | Kind::IocSerial
            | Kind::IocStatus
            | Kind::IocRequest
            | Kind::IocClear
            | Kind::IocMask
            | Kind::TimerLow
            | Kind::TimerHigh
            | Kind::TimerGo
            | Kind::TimerLatch
            | Kind::Stereo
            | Kind::Timing
            | Kind::SoundFrequency
            | Kind::VidcControl
            | Kind::Sstart
            | Kind::SendN
            | Kind::Sptr
            | Kind::MemcControl
            | Kind::Translator
            | Kind::PhysicalRam
            | Kind::Vectors => Some(Tier::Two),
            Kind::Bank if self.number == FLOPPY => Some(Tier::Three),
            Kind::Bank
            | Kind::PrinterData
            | Kind::ExtensionId
            | Kind::LowerIo
            | Kind::IocUnused
            | Kind::VidcReserved
            | Kind::LowRom
            | Kind::HighRom => None,
        }
    }

    /// The bits of a write a tier other than [`Register::tier`] models, and
    /// that tier.
    #[must_use]
    pub const fn split(self) -> Option<(u32, Tier)> {
        match self.kind {
            Kind::IocControl => Some((I2C_LINES, Tier::Three)),
            _ => None,
        }
    }

    /// Why no tier models it, told in place of the tier that would.
    const fn note(self) -> Option<&'static str> {
        match self.kind {
            Kind::LowRom => Some("which this machine does not fit"),
            Kind::HighRom => Some("which TAIRiX Bridge does not provide"),
            _ => None,
        }
    }
}

impl fmt::Display for Register {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let n = self.number;
        let controller = |n: u8| CONTROLLERS.get(usize::from(n)).copied().unwrap_or("?");
        match self.kind {
            Kind::IocControl | Kind::VidcControl | Kind::MemcControl => {
                f.write_str("the control register")
            }
            Kind::IocSerial => f.write_str("the keyboard's serial data"),
            Kind::IocStatus => write!(f, "{} status", controller(n)),
            Kind::IocRequest => write!(f, "{} request", controller(n)),
            Kind::IocClear => f.write_str("the IRQ clear register"),
            Kind::IocMask => write!(f, "{} mask", controller(n)),
            Kind::TimerLow => write!(f, "timer {n}'s low byte"),
            Kind::TimerHigh => write!(f, "timer {n}'s high byte"),
            Kind::TimerGo => write!(f, "timer {n}'s go command"),
            Kind::TimerLatch => write!(f, "timer {n}'s latch command"),
            Kind::IocUnused => f.write_str("an address holding no register"),
            Kind::Bank => match n {
                FLOPPY => f.write_str("the floppy disc controller, on IOC's bank 1"),
                ECONET => f.write_str("Econet, on IOC's bank 2"),
                4 => f.write_str("the expansion cards, on IOC's bank 4"),
                _ => write!(f, "IOC's peripheral bank {n}"),
            },
            Kind::PrinterData => f.write_str("the printer's data latch, on IOC's bank 5"),
            Kind::ExtensionId => f.write_str("the I/O extension block's identity, on IOC's bank 5"),
            Kind::LowerIo => f.write_str("the I/O space below IOC's"),
            Kind::Palette => write!(f, "palette register {n}"),
            Kind::Border => f.write_str("the border colour register"),
            Kind::CursorColour => write!(f, "cursor colour register {n}"),
            Kind::Stereo => write!(f, "channel {n}'s stereo image register"),
            Kind::Timing => {
                let name = TIMING.get(usize::from(n)).copied().unwrap_or("?");
                write!(f, "the {name} register")
            }
            Kind::SoundFrequency => f.write_str("the sound frequency register"),
            Kind::VidcReserved => match RESERVED.get(usize::from(n)) {
                Some(&slot) => write!(
                    f,
                    "the reserved register address &{:02X}",
                    4 * u32::from(slot)
                ),
                None => f.write_str("a reserved register address"),
            },
            Kind::Vinit => f.write_str("Vinit, the initial video address"),
            Kind::Vstart => f.write_str("Vstart, the video buffer's start"),
            Kind::Vend => f.write_str("Vend, the video buffer's end"),
            Kind::Cinit => f.write_str("Cinit, the cursor's address"),
            Kind::Sstart => f.write_str("Sstart, the next sound buffer's start"),
            Kind::SendN => f.write_str("SendN, the next sound buffer's end"),
            Kind::Sptr => f.write_str("Sptr, the sound pointer"),
            Kind::Translator => f.write_str("the logical-to-physical address translator"),
            Kind::LowRom => f.write_str("low ROM"),
            Kind::HighRom => f.write_str("RISC OS 3.1's ROM"),
            Kind::PhysicalRam => {
                f.write_str("a page of physically mapped RAM no part of RISC OS holds")
            }
            Kind::Vectors => f.write_str("the processor vectors"),
        }
    }
}

/// Where the Archimedes's hardware lies: the vectors, physically mapped
/// RAM, and the I/O space and ROMs.
pub mod place {
    use core::ops::Range;

    /// The processor vectors.
    pub const VECTORS: Range<u32> = 0..0x20;
    /// Physically mapped RAM.
    pub const PHYSICAL: Range<u32> = tairix_riscos_kernel::memory::layout::ARCHIMEDES_PHYSICAL;
    /// The I/O controllers MEMC passes accesses to.
    pub const IO: Range<u32> = 0x0300_0000..0x0340_0000;
    /// IOC's part of it: A21 set.
    pub const IOC: Range<u32> = 0x0320_0000..0x0340_0000;
    /// VIDC1 written, low ROM read.
    pub const VIDC: Range<u32> = 0x0340_0000..0x0360_0000;
    /// MEMC's DMA address generators and control register written, low ROM
    /// read.
    pub const MEMC: Range<u32> = 0x0360_0000..0x0380_0000;
    /// MEMC's address translator written, high ROM read.
    pub const HIGH_ROM: Range<u32> = 0x0380_0000..0x0400_0000;
    /// Every place the chips answer in.
    pub const CHIPS: Range<u32> = IO.start..HIGH_ROM.end;
}

/// What a read, or a write of `value`, at `address` reaches: none outside the
/// machine's hardware. A VIDC1 write's register is in its value.
#[must_use]
pub fn register_at(address: u32, write: bool, value: u32) -> Option<Register> {
    Some(match address {
        a if place::VECTORS.contains(&a) && write => Register::of(Kind::Vectors),
        a if place::PHYSICAL.contains(&a) => Register::of(Kind::PhysicalRam),
        a if place::IOC.contains(&a) => ioc(a, write),
        a if place::IO.contains(&a) => Register::of(Kind::LowerIo),
        a if place::VIDC.contains(&a) && write => vidc(value),
        a if place::MEMC.contains(&a) && write => memc(a),
        a if place::VIDC.contains(&a) || place::MEMC.contains(&a) => Register::of(Kind::LowRom),
        a if place::HIGH_ROM.contains(&a) && write => Register::of(Kind::Translator),
        a if place::HIGH_ROM.contains(&a) => Register::of(Kind::HighRom),
        _ => return None,
    })
}

/// The bits of `value` from `shift` up that `mask` keeps, as a byte.
const fn field(value: u32, shift: u32, mask: u32) -> u8 {
    ((value >> shift) & mask & 0xFF).to_le_bytes()[0]
}

/// IOC's register or bank at `address`.
fn ioc(address: u32, write: bool) -> Register {
    let bank = field(address, 16, 7);
    match (bank, address & 0xFC) {
        (0, _) => {}
        (LATCHES, 0x10) if write => return Register::of(Kind::PrinterData),
        (LATCHES, 0x50) if !write => return Register::of(Kind::ExtensionId),
        _ => return Register::numbered(Kind::Bank, bank),
    }
    let offset = address & 0x7C;
    let controller = field(offset, 4, 3);
    match offset {
        0x00 => Register::of(Kind::IocControl),
        0x04 => Register::of(Kind::IocSerial),
        0x14 if write => Register::of(Kind::IocClear),
        0x10 | 0x20 | 0x30 => Register::numbered(Kind::IocStatus, controller - 1),
        0x14 | 0x24 | 0x34 => Register::numbered(Kind::IocRequest, controller - 1),
        0x18 | 0x28 | 0x38 => Register::numbered(Kind::IocMask, controller - 1),
        0x40..=0x7C => {
            let timer = field(offset - 0x40, 4, 3);
            let kind = match offset & 0xC {
                0x0 => Kind::TimerLow,
                0x4 => Kind::TimerHigh,
                0x8 => Kind::TimerGo,
                _ => Kind::TimerLatch,
            };
            Register::numbered(kind, timer)
        }
        _ => Register::of(Kind::IocUnused),
    }
}

/// The VIDC1 register a written word names in its top six bits.
pub(crate) fn vidc(value: u32) -> Register {
    let slot = field(value, 26, 0x3F);
    match slot {
        0..=15 => Register::numbered(Kind::Palette, slot),
        16 => Register::of(Kind::Border),
        17..=19 => Register::numbered(Kind::CursorColour, slot - 16),
        24..=31 => Register::numbered(Kind::Stereo, (slot + 7) % 8),
        32..=47 => Register::numbered(Kind::Timing, slot - 32),
        48 => Register::of(Kind::SoundFrequency),
        56 => Register::of(Kind::VidcControl),
        _ => Register::numbered(Kind::VidcReserved, reserved_number(slot)),
    }
}

/// Reserved slot `slot`'s number: how many of the slots VIDC1 reserves lie
/// below it.
fn reserved_number(slot: u8) -> u8 {
    RESERVED
        .iter()
        .filter(|&&reserved| reserved < slot)
        .fold(0, |below, _| below + 1)
}

/// The MEMC register a write to `address` names with A19 to A17.
fn memc(address: u32) -> Register {
    Register::of(match (address >> 17) & 7 {
        0 => Kind::Vinit,
        1 => Kind::Vstart,
        2 => Kind::Vend,
        3 => Kind::Cinit,
        4 => Kind::Sstart,
        5 => Kind::SendN,
        6 => Kind::Sptr,
        _ => Kind::MemcControl,
    })
}

/// The physical address a write to `address` sets a MEMC DMA address
/// register to: A16 to A2 hold it in sixteen-byte units.
#[must_use]
pub const fn dma_address(address: u32) -> u32 {
    ((address >> 2) & 0x7FFF) << 4
}

/// The bits of an address whose write sets a MEMC DMA address register to
/// physical address `to`, as [`dma_address`] reads them.
const fn dma_register(to: u32) -> u32 {
    ((to >> 4) & 0x7FFF) << 2
}

/// Why the session stopped a program at the machine's hardware.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Why {
    /// No built tier models the register.
    NotModelled,
    /// A colour or video buffer register was changed twice in one frame: a
    /// raster effect, which tier 1 does not model.
    RasterEffect,
    /// The session is not in machine mode, whose built tiers answer the
    /// access.
    NotMachineMode,
    /// Nor when the program had the drivers place the desktop's screen, in
    /// what it took for the machine's screen memory.
    DesktopPlaced,
}

impl Why {
    /// Whether the program would have been answered in machine mode.
    #[must_use]
    pub const fn answered_in_machine_mode(self) -> bool {
        matches!(self, Self::NotMachineMode | Self::DesktopPlaced)
    }
}

/// A program stopped at the machine's hardware: where, what it reached, and
/// why.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Refusal {
    /// The register.
    pub register: Register,
    /// The address the access was to.
    pub address: u32,
    /// Whether it was a write.
    pub write: bool,
    /// Why it stopped.
    pub why: Why,
}

impl Refusal {
    /// The refusal of a read at `address`, or of a write of `value` there
    /// where `write`, for `why`: none outside the machine's hardware.
    pub(crate) fn at(address: u32, write: bool, value: u32, why: Why) -> Option<Self> {
        register_at(address, write, value).map(|register| Self {
            register,
            address,
            write,
            why,
        })
    }

    /// The refusal of the desktop's screen placed `start` bytes into its
    /// memory, which the machine's own drivers do by MEMC's `Vinit`.
    pub(crate) fn desktop_placed(start: u32) -> Option<Self> {
        let address = place::MEMC.start | dma_register(start);
        Self::at(address, true, 0, Why::DesktopPlaced)
    }

    /// As [`Refusal::at`], from a session not in machine mode: for not being
    /// in it where machine mode's built tiers answer the access, a register
    /// tier 1 models or physically mapped RAM, which it maps where RISC OS
    /// holds the frame; elsewhere as machine mode refuses it.
    pub(crate) fn outside_machine_mode(address: u32, write: bool, value: u32) -> Option<Self> {
        let register = register_at(address, write, value)?;
        let answered =
            register.tier(write) == Some(Tier::One) || register.kind == Kind::PhysicalRam;
        let why = if answered {
            Why::NotMachineMode
        } else {
            Why::NotModelled
        };
        Some(Self {
            register,
            address,
            write,
            why,
        })
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const MODELS: &str = "which only machine mode models";
        if self.why == Why::DesktopPlaced {
            return write!(f, "it placed the desktop's screen in memory, {MODELS}");
        }
        let verb = if self.write { "wrote" } else { "read" };
        write!(f, "it {verb} {}", self.register)?;
        match self.register.kind.chip() {
            chip @ (Chip::Ioc | Chip::Vidc1 | Chip::Memc) => write!(f, " of {chip}")?,
            // Their names say what they are.
            Chip::Peripherals | Chip::Rom | Chip::Memory => {}
        }
        write!(f, " at &{:X}", self.address)?;
        if let Some(note) = self.register.note() {
            return write!(f, ", {note}");
        }
        match (self.why, self.register.tier(self.write)) {
            (Why::RasterEffect, _) => {
                f.write_str(", changing it twice in one frame: a raster effect, which tier 1 does not model, and tier 2 will")
            }
            (_, None) => f.write_str(", which no tier of machine mode models"),
            (Why::NotMachineMode | Why::DesktopPlaced, Some(_)) => write!(f, ", {MODELS}"),
            (Why::NotModelled, Some(tier)) => match self.register.split() {
                Some((_, other)) => write!(f, ", which {tier} models, its I²C lines {other}"),
                None => write!(f, ", which {tier} of machine mode models"),
            },
        }
    }
}

#[cfg(test)]
mod tests;
