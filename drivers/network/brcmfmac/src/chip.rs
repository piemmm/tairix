//! The chip: its identity, its cores as the AXI enumeration ROM lists them,
//! and the core resets that halt and start its processor.
//!
//! Reference: the ISC-licensed Linux brcmfmac `chip.c`, the AXI (BCMA) wrapper
//! and enumeration-ROM layout.

use alloc::vec::Vec;

use tairix_abi::driver::timing::Delay;
use tairix_abi::Errno;

use crate::backplane::Backplane;
use crate::card::Card;

/// Where the chip's enumeration space, `ChipCommon` first, begins.
pub const ENUM_BASE: u32 = 0x1800_0000;

/// The chip id the CYW43455 and CYW43456 report.
pub const CHIP_4345: u16 = 0x4345;

/// The 4345's RAM base, which its processor does not report.
const RAMBASE_4345: u32 = 0x0019_8000;

/// The most RAM a chip of this family has: a bound on what its banks may
/// claim.
const RAM_MAX: u32 = 4 * 1024 * 1024;

/// Core ids.
pub mod core_id {
    /// `ChipCommon`.
    pub const CHIPCOMMON: u16 = 0x800;
    /// The 802.11 MAC.
    pub const D11: u16 = 0x812;
    /// The power management unit, when it is a core of its own.
    pub const PMU: u16 = 0x827;
    /// The SDIO device core.
    pub const SDIO_DEV: u16 = 0x829;
    /// The ARM Cortex-R4 processor.
    pub const ARM_CR4: u16 = 0x83E;
    /// The global coexistence interface.
    pub const GCI: u16 = 0x840;
}

/// `ChipCommon`'s registers.
mod cc {
    pub const CHIPID: u32 = 0x000;
    pub const CAPABILITIES: u32 = 0x004;
    pub const CAPABILITIES_EXT: u32 = 0x0AC;
    pub const EROMPTR: u32 = 0x0FC;
    pub const PMU_CAPABILITIES: u32 = 0x604;
    pub const CHIPCONTROL_ADDR: u32 = 0x650;
    pub const CHIPCONTROL_DATA: u32 = 0x654;
    pub const CAP_PMU: u32 = 0x1000_0000;
    pub const CAP_EXT_AOB: u32 = 0x40;
}

/// An AXI wrapper's registers and bits.
mod wrapper {
    pub const IOCTL: u32 = 0x408;
    pub const RESET_CTL: u32 = 0x800;
    pub const CLK: u32 = 0x1;
    pub const FGC: u32 = 0x2;
    pub const RESET: u32 = 0x1;
    pub const CPUHALT: u32 = 0x20;
    pub const D11_PHYCLOCKEN: u32 = 0x4;
    pub const D11_PHYRESET: u32 = 0x8;
}

/// The Cortex-R4's own registers.
mod cr4 {
    pub const CAP: u32 = 0x04;
    pub const BANKIDX: u32 = 0x40;
    pub const BANKINFO: u32 = 0x44;
}

/// Enumeration-ROM descriptor fields.
mod erom {
    pub const TYPE: u32 = 0xF;
    pub const VALID: u32 = 0x1;
    pub const COMPONENT: u32 = 0x1;
    pub const MASTER_PORT: u32 = 0x3;
    pub const ADDRESS: u32 = 0x5;
    pub const ADDRESS_WIDE: u32 = 0x8;
    pub const END: u32 = 0xF;
    pub const SLAVE: u32 = 0;
    pub const SWRAP: u32 = 2;
    pub const MWRAP: u32 = 3;
    pub const SIZE_4K: u32 = 0;
    pub const SIZE_8K: u32 = 1;
    pub const SIZE_DESCRIBED: u32 = 3;
    /// The ROM's span, a bound on the walk rather than its length.
    pub const WORDS_MAX: u32 = 1024;
}

/// The most cores a chip of this family lists: a bound, not a capacity.
const CORES_MAX: usize = 32;

/// Why the chip could not be brought up.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ChipError {
    /// The card refused or faulted.
    Bus(Errno),
    /// The chip read back nothing.
    Absent,
    /// A chip this driver does not run.
    Unsupported {
        /// Its id.
        id: u16,
        /// Its revision.
        revision: u8,
    },
    /// Its enumeration ROM did not describe its cores.
    Enumeration,
    /// It lacks a core the driver needs.
    MissingCore(u16),
    /// Its RAM banks describe no RAM, or more than the family has.
    RamSize,
}

impl From<Errno> for ChipError {
    fn from(errno: Errno) -> Self {
        Self::Bus(errno)
    }
}

/// A core: its id and revision, its registers and its wrapper's.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Core {
    /// Its id.
    pub id: u16,
    /// Its revision.
    pub revision: u8,
    /// Its registers.
    pub base: u32,
    /// Its AXI wrapper's registers; [`None`] for a core without one, as the
    /// power-management unit may be.
    pub wrap: Option<u32>,
}

impl Core {
    /// Its wrapper, which a reset needs.
    fn wrapper(&self) -> Result<u32, ChipError> {
        self.wrap.ok_or(ChipError::MissingCore(self.id))
    }
}

/// The chip, as recognised.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Chip {
    /// Its id.
    pub id: u16,
    /// Its revision.
    pub revision: u8,
    cores: Vec<Core>,
    /// Where its processor's RAM begins.
    pub rambase: u32,
    /// How much RAM its processor has.
    pub ramsize: u32,
    /// Where its power-management registers are.
    pub pmu: u32,
    /// Its power-management unit's revision; 0 without one.
    pub pmu_revision: u8,
}

impl Chip {
    /// Recognise the chip behind `bp`: its identity, its cores and its RAM.
    ///
    /// # Errors
    ///
    /// The [`ChipError`] that stopped it.
    pub fn recognise<C: Card>(bp: &mut Backplane<C>) -> Result<Self, ChipError> {
        let chipid = bp.read32(ENUM_BASE + cc::CHIPID)?;
        if chipid == u32::MAX {
            return Err(ChipError::Absent);
        }
        let [id_low, id_high, revision, kind] = chipid.to_le_bytes();
        let id = u16::from_le_bytes([id_low, id_high]);
        let revision = revision & 0xF;
        let axi = kind >> 4 == 1;
        if id != CHIP_4345 || !axi {
            return Err(ChipError::Unsupported { id, revision });
        }
        let cores = enumerate(bp)?;
        let find = |id| {
            cores
                .iter()
                .copied()
                .find(|core| core.id == id)
                .ok_or(ChipError::MissingCore(id))
        };
        let chipcommon = find(core_id::CHIPCOMMON)?;
        find(core_id::SDIO_DEV)?;
        let arm = find(core_id::ARM_CR4)?;
        let caps = bp.read32(chipcommon.base + cc::CAPABILITIES)?;
        let caps_ext = bp.read32(chipcommon.base + cc::CAPABILITIES_EXT)?;
        let pmu = match find(core_id::PMU) {
            Ok(pmu) if chipcommon.revision >= 35 && caps_ext & cc::CAP_EXT_AOB != 0 => pmu.base,
            _ => chipcommon.base,
        };
        let pmu_revision = if caps & cc::CAP_PMU == 0 {
            0
        } else {
            bp.read32(pmu + cc::PMU_CAPABILITIES)?.to_le_bytes()[0]
        };
        let ramsize = ram_size(bp, &arm)?;
        Ok(Self {
            id,
            revision,
            cores,
            rambase: RAMBASE_4345,
            ramsize,
            pmu,
            pmu_revision,
        })
    }

    /// The first core of id `id`.
    #[must_use]
    pub fn core(&self, id: u16) -> Option<Core> {
        self.cores.iter().copied().find(|core| core.id == id)
    }

    fn cores_of(&self, id: u16) -> impl Iterator<Item = Core> + '_ {
        self.cores.iter().copied().filter(move |core| core.id == id)
    }

    /// Whether the chip keeps its state across sleep, which changes how the
    /// bus wakes it.
    ///
    /// # Errors
    ///
    /// The card's refusal or fault.
    pub fn save_restore<C: Card>(&self, bp: &mut Backplane<C>) -> Result<bool, Errno> {
        if self.pmu_revision < 17 {
            return Ok(false);
        }
        bp.write32(self.pmu + cc::CHIPCONTROL_ADDR, 3)?;
        Ok(bp.read32(self.pmu + cc::CHIPCONTROL_DATA)? & 0x4 != 0)
    }

    /// Halt the processor and hold the MAC in reset, ready for its image.
    ///
    /// # Errors
    ///
    /// The [`ChipError`] that stopped it.
    pub fn halt<C: Card, D: Delay>(
        &self,
        bp: &mut Backplane<C>,
        delay: &D,
    ) -> Result<(), ChipError> {
        let arm = self
            .core(core_id::ARM_CR4)
            .ok_or(ChipError::MissingCore(core_id::ARM_CR4))?;
        let halted = bp.read32(arm.wrapper()? + wrapper::IOCTL)? & wrapper::CPUHALT;
        reset_core(bp, delay, &arm, halted, wrapper::CPUHALT, wrapper::CPUHALT)?;
        for d11 in self.cores_of(core_id::D11) {
            disable_core(
                bp,
                delay,
                &d11,
                wrapper::D11_PHYRESET | wrapper::D11_PHYCLOCKEN,
                wrapper::D11_PHYCLOCKEN,
            )?;
        }
        Ok(())
    }

    /// Start the processor at the reset vector `vector`, the image's first
    /// word, written to address 0 where the processor fetches it.
    ///
    /// # Errors
    ///
    /// The [`ChipError`] that stopped it.
    pub fn start<C: Card, D: Delay>(
        &self,
        bp: &mut Backplane<C>,
        delay: &D,
        vector: u32,
    ) -> Result<(), ChipError> {
        let arm = self
            .core(core_id::ARM_CR4)
            .ok_or(ChipError::MissingCore(core_id::ARM_CR4))?;
        let sdio = self
            .core(core_id::SDIO_DEV)
            .ok_or(ChipError::MissingCore(core_id::SDIO_DEV))?;
        bp.write32(sdio.base + crate::sdpcm::regs::INTSTATUS, u32::MAX)?;
        if vector != 0 {
            bp.write32(0, vector)?;
        }
        reset_core(bp, delay, &arm, wrapper::CPUHALT, 0, 0)
    }
}

/// Read the next descriptor word, or refuse a walk that has run past the
/// ROM's span.
fn next_word<C: Card>(bp: &mut Backplane<C>, at: &mut u32, end: u32) -> Result<u32, ChipError> {
    if *at >= end {
        return Err(ChipError::Enumeration);
    }
    let word = bp.read32(*at)?;
    *at = at.checked_add(4).ok_or(ChipError::Enumeration)?;
    Ok(word)
}

/// The chip's cores, as its enumeration ROM lists them.
fn enumerate<C: Card>(bp: &mut Backplane<C>) -> Result<Vec<Core>, ChipError> {
    let start = bp.read32(ENUM_BASE + cc::EROMPTR)?;
    // A ROM whose span would run off the address space, or that starts
    // between words, is no ROM.
    let end = start
        .checked_add(erom::WORDS_MAX * 4)
        .filter(|_| start % 4 == 0)
        .ok_or(ChipError::Enumeration)?;
    let mut at = start;
    let mut cores = Vec::new();
    loop {
        let word = next_word(bp, &mut at, end)?;
        let kind = word & erom::TYPE;
        if kind == erom::END {
            break;
        }
        if word & erom::VALID == 0 || kind != erom::COMPONENT {
            continue;
        }
        let [_, id_low, id_high, _] = word.to_le_bytes();
        let id = u16::from_le_bytes([id_low, id_high & 0xF]);
        let second = next_word(bp, &mut at, end)?;
        if second & erom::TYPE != erom::COMPONENT {
            return Err(ChipError::Enumeration);
        }
        let revision = second.to_le_bytes()[3];
        let slave_wrappers = (second >> 19) & 0x1F;
        let master_wrappers = (second >> 14) & 0x1F;
        if slave_wrappers + master_wrappers == 0 && id != core_id::PMU && id != core_id::GCI {
            continue;
        }
        let Some((base, wrap)) = addresses(bp, &mut at, end)? else {
            continue;
        };
        if cores.len() == CORES_MAX {
            return Err(ChipError::Enumeration);
        }
        cores.push(Core {
            id,
            revision,
            base,
            wrap,
        });
    }
    Ok(cores)
}

/// A component's register and wrapper addresses, or [`None`] for one that
/// describes no registers.
fn addresses<C: Card>(
    bp: &mut Backplane<C>,
    at: &mut u32,
    end: u32,
) -> Result<Option<(u32, Option<u32>)>, ChipError> {
    let first = next_word(bp, at, end)?;
    let wanted = match first & erom::TYPE {
        erom::MASTER_PORT => erom::MWRAP,
        kind if kind & !erom::ADDRESS_WIDE == erom::ADDRESS => {
            *at -= 4;
            erom::SWRAP
        }
        _ => {
            *at -= 4;
            return Ok(None);
        }
    };
    let (mut base, mut wrap) = (0, 0);
    while base == 0 || wrap == 0 {
        let word = next_word(bp, at, end)?;
        let kind = word & erom::TYPE;
        if kind == erom::END || kind == erom::COMPONENT {
            *at -= 4;
            break;
        }
        if kind & !erom::ADDRESS_WIDE != erom::ADDRESS {
            continue;
        }
        if word & erom::ADDRESS_WIDE != 0 {
            next_word(bp, at, end)?;
        }
        let size = (word >> 4) & 0x3;
        if size == erom::SIZE_DESCRIBED && next_word(bp, at, end)? & erom::ADDRESS_WIDE != 0 {
            next_word(bp, at, end)?;
        }
        if size != erom::SIZE_4K && size != erom::SIZE_8K {
            continue;
        }
        let slave = (word >> 6) & 0x3;
        let region = word & 0xFFFF_F000;
        if base == 0 && slave == erom::SLAVE {
            base = region;
        }
        if wrap == 0 && slave == wanted {
            wrap = region;
        }
    }
    Ok((base != 0).then_some((base, (wrap != 0).then_some(wrap))))
}

/// The processor's RAM, from its banks.
fn ram_size<C: Card>(bp: &mut Backplane<C>, arm: &Core) -> Result<u32, ChipError> {
    let cap = bp.read32(arm.base + cr4::CAP)?;
    let banks = (cap & 0xF) + ((cap >> 4) & 0xF);
    let mut total: u32 = 0;
    for bank in 0..banks {
        bp.write32(arm.base + cr4::BANKIDX, bank)?;
        let info = bp.read32(arm.base + cr4::BANKINFO)?;
        let block = if info & 0x200 == 0 { 8192 } else { 1024 };
        total = ((info & 0x7F) + 1)
            .checked_mul(block)
            .and_then(|bytes| total.checked_add(bytes))
            .ok_or(ChipError::RamSize)?;
    }
    if total == 0 || total > RAM_MAX {
        return Err(ChipError::RamSize);
    }
    Ok(total)
}

/// Hold `core` in reset with `reset` among its control bits, `prereset`
/// set while it goes in.
fn disable_core<C: Card, D: Delay>(
    bp: &mut Backplane<C>,
    delay: &D,
    core: &Core,
    prereset: u32,
    reset: u32,
) -> Result<(), ChipError> {
    let wrap = core.wrapper()?;
    if bp.read32(wrap + wrapper::RESET_CTL)? & wrapper::RESET == 0 {
        bp.write32(
            wrap + wrapper::IOCTL,
            prereset | wrapper::FGC | wrapper::CLK,
        )?;
        bp.read32(wrap + wrapper::IOCTL)?;
        bp.write32(wrap + wrapper::RESET_CTL, wrapper::RESET)?;
        delay.delay_us(20);
        // The reset takes hold within microseconds; the bound only keeps a
        // wedged core from stalling bring-up, which then fails on its own.
        for _ in 0..30 {
            if bp.read32(wrap + wrapper::RESET_CTL)? == wrapper::RESET {
                break;
            }
            delay.delay_us(10);
        }
    }
    bp.write32(wrap + wrapper::IOCTL, reset | wrapper::FGC | wrapper::CLK)?;
    bp.read32(wrap + wrapper::IOCTL)?;
    Ok(())
}

/// Reset `core`: in with `prereset` then `reset`, out with `postreset`.
fn reset_core<C: Card, D: Delay>(
    bp: &mut Backplane<C>,
    delay: &D,
    core: &Core,
    prereset: u32,
    reset: u32,
    postreset: u32,
) -> Result<(), ChipError> {
    disable_core(bp, delay, core, prereset, reset)?;
    let wrap = core.wrapper()?;
    let mut attempts = 0;
    while bp.read32(wrap + wrapper::RESET_CTL)? & wrapper::RESET != 0 {
        // Release takes one write on a healthy core; the bound fails a
        // wedged one closed.
        if attempts == 50 {
            return Err(ChipError::Bus(Errno::TimedOut));
        }
        bp.write32(wrap + wrapper::RESET_CTL, 0)?;
        delay.delay_us(50);
        attempts += 1;
    }
    bp.write32(wrap + wrapper::IOCTL, postreset | wrapper::CLK)?;
    bp.read32(wrap + wrapper::IOCTL)?;
    Ok(())
}

#[cfg(test)]
#[path = "chip_tests.rs"]
mod tests;
