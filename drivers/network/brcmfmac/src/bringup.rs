//! Bringing the radio up: its bus and clocks, its chip held while its
//! firmware is written and checked, the processor started, and the
//! firmware's own settings made — its regulatory blob, the events the
//! driver takes, its abilities and its channel list.
//!
//! Reference: the ISC-licensed Linux brcmfmac `sdio.c` and `common.c`.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::driver::net::MacAddress;
use tairix_abi::driver::timing::Delay;
use tairix_abi::{BootFacts, Errno};

use crate::backplane::{Backplane, F1, F1_BLOCK, F2, F2_BLOCK};
use crate::card::Card;
use crate::chip::{core_id, Chip, ChipError};
use crate::device::{optional, Asked, Device, DeviceError, Sink};
use crate::nvram::{self, NvramError};
use crate::proto::{cmd, event, event_mask, pm, Event};
use crate::radio::{regulatory, Brcmf, Facts};
use crate::sdpcm::{BusError, Sdpcm};
use crate::station::{country, decode_country, has_capability, takes_scan_v2, IoType, WORLD};

/// Function 1's clock and power registers, and function 0's vendor ones.
mod reg {
    pub const WATERMARK: u32 = 0x10008;
    pub const DEVICE_CTL: u32 = 0x10009;
    pub const CHIPCLKCSR: u32 = 0x1000E;
    pub const SDIOPULLUP: u32 = 0x1000F;
    pub const MESBUSYCTRL: u32 = 0x1001D;
    pub const WAKEUPCTRL: u32 = 0x1001E;
    pub const SLEEPCSR: u32 = 0x1001F;
    pub const CCCR_INT_ENABLE: u32 = 0x04;
    pub const CCCR_BRCM_CARDCAP: u32 = 0xF0;
    pub const CCCR_BRCM_CARDCTRL: u32 = 0xF1;
    pub const PMU_CONTROL: u32 = 0x600;
}

/// The clock register's bits.
mod clk {
    pub const FORCE_ALP: u8 = 0x01;
    pub const FORCE_HT: u8 = 0x02;
    pub const ALP_REQ: u8 = 0x08;
    pub const HT_REQ: u8 = 0x10;
    pub const HW_CLKREQ_OFF: u8 = 0x20;
    /// Both clocks' availability bits: ALP's alone, or with HT's.
    pub const AVAIL: u8 = 0xC0;
}

/// How long a clock is given to come.
const CLOCK_BUDGET_US: u64 = 1_000_000;
/// The pause between its checks.
const CLOCK_POLL_US: u32 = 1_000;

/// A firmware reads its CLM blob in pieces of this.
const CLM_CHUNK: usize = 1400;
const DL_BEGIN: u16 = 0x0002;
const DL_END: u16 = 0x0004;
const DL_HANDLER_VERSION: u16 = 0x1000;
const DL_TYPE_CLM: u16 = 2;

/// The address a firmware reports where the board programmed none.
const TEMPLATE_ADDRESS: [u8; 6] = [0x00, 0x90, 0x4c, 0xc5, 0x12, 0x38];

/// How much of the processor's RAM one check reads back.
const VERIFY_CHUNK: usize = 16 * 1024;

/// The events the driver takes.
const EVENTS: [u32; 12] = [
    event::SET_SSID,
    event::AUTH,
    event::DEAUTH,
    event::DEAUTH_IND,
    event::ASSOC,
    event::REASSOC,
    event::DISASSOC_IND,
    event::LINK,
    event::RSSI,
    event::ESCAN_RESULT,
    event::EXT_AUTH_REQ,
    event::EXT_AUTH_FRAME_RX,
];

/// The firmware the radio runs, read from its bundle.
pub struct Loaded {
    /// The processor's image.
    pub image: Vec<u8>,
    /// The board's NVRAM text.
    pub nvram: Vec<u8>,
    /// The regulatory blob.
    pub clm: Vec<u8>,
}

/// Where a bring-up failed.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Step {
    /// Setting up the card's functions.
    Card,
    /// The backplane clock.
    Clock,
    /// Recognising the chip.
    Chip,
    /// Reading its firmware.
    Load,
    /// Writing and checking it.
    Download,
    /// Starting the processor and its bus.
    Start,
    /// The firmware's own settings.
    Settings,
    /// An address of its own, for a board that programmed none.
    Address,
}

/// Why a bring-up failed.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Cause {
    /// The card refused or faulted.
    Card(Errno),
    /// The chip.
    Chip(ChipError),
    /// A clock that did not come.
    ClockTimeout,
    /// What was written to RAM did not read back.
    Verify,
    /// The board's NVRAM.
    Nvram(NvramError),
    /// The firmware refused or did not answer.
    Firmware(DeviceError),
    /// The kernel had no randomness to give.
    Randomness(Errno),
}

impl Cause {
    /// What it is called in the record of the failure.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Card(_) | Self::Chip(ChipError::Bus(_)) => "card",
            Self::Chip(ChipError::Absent) => "no chip",
            Self::Chip(ChipError::Unsupported { .. }) => "another chip",
            Self::Chip(ChipError::Enumeration) => "chip enumeration",
            Self::Chip(ChipError::MissingCore(_)) => "missing core",
            Self::Chip(ChipError::RamSize) => "chip memory",
            Self::ClockTimeout => "clock timeout",
            Self::Verify => "read-back",
            Self::Nvram(_) => "board file",
            Self::Firmware(DeviceError::Firmware(_)) => "firmware refused",
            Self::Firmware(DeviceError::TimedOut) => "firmware silent",
            Self::Firmware(DeviceError::Malformed) => "malformed answer",
            Self::Firmware(DeviceError::TooLong) => "command too long",
            Self::Firmware(DeviceError::Bus(BusError::Card(_))) => "bus",
            Self::Firmware(DeviceError::Bus(BusError::Halted)) => "firmware halted",
            Self::Firmware(DeviceError::Bus(BusError::Version(_))) => "bus version",
            Self::Randomness(_) => "randomness",
        }
    }
}

/// A bring-up's failure: the step, why, and what the firmware was last asked.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BringUpError {
    /// The step that failed.
    pub step: Step,
    /// Why.
    pub cause: Cause,
    /// The firmware's last command, once it runs.
    pub asked: Option<Asked>,
}

impl BringUpError {
    /// The failure of `step` for `cause`, before the firmware runs.
    const fn new(step: Step, cause: Cause) -> Self {
        Self {
            step,
            cause,
            asked: None,
        }
    }
}

trait At<T> {
    fn at(self, step: Step) -> Result<T, BringUpError>;
}

impl<T> At<T> for Result<T, Errno> {
    fn at(self, step: Step) -> Result<T, BringUpError> {
        self.map_err(|errno| BringUpError::new(step, Cause::Card(errno)))
    }
}

impl<T> At<T> for Result<T, ChipError> {
    fn at(self, step: Step) -> Result<T, BringUpError> {
        self.map_err(|error| BringUpError::new(step, Cause::Chip(error)))
    }
}

impl<T> At<T> for Result<T, DeviceError> {
    fn at(self, step: Step) -> Result<T, BringUpError> {
        self.map_err(|error| BringUpError::new(step, Cause::Firmware(error)))
    }
}

/// A brought-up radio, and the firmware's version string.
pub struct Up<C, D> {
    /// The radio.
    pub radio: Brcmf<C, D>,
    /// What the firmware says of itself.
    pub version: String,
    /// What it refused that the radio does without.
    pub refused: Vec<Refusal>,
}

/// Bring the radio on `card` up, timed by `delay`: `load` reads the firmware
/// for the chip's revision, `fallback` draws the address it runs at if its
/// board programmed none, called only then, and `machine` sizes what it holds
/// for the stack.
///
/// # Errors
///
/// The step that failed, and why.
pub fn bring_up<C: Card, D: Delay>(
    mut card: C,
    delay: D,
    fallback: impl FnOnce() -> Result<MacAddress, Errno>,
    machine: Option<&BootFacts>,
    load: impl FnOnce(u8) -> Result<Loaded, Errno>,
) -> Result<Up<C, D>, BringUpError> {
    card.set_block_size(F1, F1_BLOCK).at(Step::Card)?;
    card.set_block_size(F2, F2_BLOCK).at(Step::Card)?;
    card.enable_function(F1, true).at(Step::Card)?;
    let mut bp = Backplane::new(card);
    alp(&mut bp, &delay)?;
    let chip = Chip::recognise(&mut bp, &delay).at(Step::Chip)?;
    let sdio = chip
        .core(core_id::SDIO_DEV)
        .ok_or(ChipError::MissingCore(core_id::SDIO_DEV))
        .at(Step::Chip)?;
    if sdio.revision >= 12 {
        let sleep = bp.read8(F1, reg::SLEEPCSR).at(Step::Chip)?;
        if sleep & 0x01 == 0 {
            bp.write8(F1, reg::SLEEPCSR, sleep | 0x01).at(Step::Chip)?;
        }
    }
    let control = bp.read8(0, reg::CCCR_BRCM_CARDCTRL).at(Step::Chip)?;
    bp.write8(0, reg::CCCR_BRCM_CARDCTRL, control | 0x02)
        .at(Step::Chip)?;
    let pmu = bp.read32(chip.pmu + reg::PMU_CONTROL).at(Step::Chip)?;
    bp.write32(chip.pmu + reg::PMU_CONTROL, pmu | 0x4000)
        .at(Step::Chip)?;

    let loaded =
        load(chip.revision).map_err(|errno| BringUpError::new(Step::Load, Cause::Card(errno)))?;
    let nvram = nvram::image(&loaded.nvram)
        .map_err(|error| BringUpError::new(Step::Load, Cause::Nvram(error)))?;
    download(&mut bp, &delay, &chip, &loaded.image, &nvram)?;
    let bus = Sdpcm::new(sdio.base);
    start(&mut bp, &delay, &chip, &bus)?;

    let mut device = Device::new(bp, bus, delay);
    let mut firmware = Settling {
        device: &mut device,
        refused: Vec::new(),
    };
    let settled = settings(&mut firmware, sdio.revision, &loaded.clm, fallback);
    let refused = firmware.refused;
    let (facts, version) = settled.map_err(|failure| BringUpError {
        asked: device.asked(),
        ..failure
    })?;
    Ok(Up {
        radio: Brcmf::new(device, facts, machine),
        version,
        refused,
    })
}

/// Bring the backplane's ALP clock up and hold it.
fn alp<C: Card, D: Delay>(bp: &mut Backplane<C>, delay: &D) -> Result<(), BringUpError> {
    let asked = clk::HW_CLKREQ_OFF | clk::ALP_REQ;
    bp.write8(F1, reg::CHIPCLKCSR, asked).at(Step::Clock)?;
    let read = bp.read8(F1, reg::CHIPCLKCSR).at(Step::Clock)?;
    if read & !clk::AVAIL != asked {
        return Err(BringUpError::new(
            Step::Clock,
            Cause::Card(Errno::DeviceFault),
        ));
    }
    wait_clock(bp, delay, |csr| csr & clk::AVAIL != 0)?;
    bp.write8(F1, reg::CHIPCLKCSR, clk::HW_CLKREQ_OFF | clk::FORCE_ALP)
        .at(Step::Clock)?;
    delay.delay_us(65);
    bp.write8(F1, reg::SDIOPULLUP, 0).at(Step::Clock)
}

/// Wait, within the clock's budget, for the clock register to satisfy
/// `ready`: a hardware handshake with no interrupt to say so.
fn wait_clock<C: Card, D: Delay>(
    bp: &mut Backplane<C>,
    delay: &D,
    ready: impl Fn(u8) -> bool,
) -> Result<u8, BringUpError> {
    let deadline = delay.now_us().saturating_add(CLOCK_BUDGET_US);
    loop {
        let csr = bp.read8(F1, reg::CHIPCLKCSR).at(Step::Clock)?;
        if ready(csr) {
            return Ok(csr);
        }
        if delay.now_us() >= deadline {
            return Err(BringUpError::new(Step::Clock, Cause::ClockTimeout));
        }
        delay.delay_us(CLOCK_POLL_US);
    }
}

/// Write `bytes` to RAM at `at` and read them back: the image must be the
/// one the bundle pinned when the processor runs it.
fn write_checked<C: Card>(
    bp: &mut Backplane<C>,
    at: u32,
    bytes: &[u8],
) -> Result<(), BringUpError> {
    bp.write_ram(at, bytes).at(Step::Download)?;
    let mut back = vec![0u8; VERIFY_CHUNK.min(bytes.len())];
    for (index, chunk) in bytes.chunks(VERIFY_CHUNK).enumerate() {
        let offset = u32::try_from(index * VERIFY_CHUNK)
            .map_err(|_| Errno::OutOfRange)
            .at(Step::Download)?;
        let read = &mut back[..chunk.len()];
        bp.read_ram(at + offset, read).at(Step::Download)?;
        if read != chunk {
            return Err(BringUpError::new(Step::Download, Cause::Verify));
        }
    }
    Ok(())
}

/// Write the image and the NVRAM, each checked, then start the processor.
fn download<C: Card, D: Delay>(
    bp: &mut Backplane<C>,
    delay: &D,
    chip: &Chip,
    image: &[u8],
    nvram: &[u8],
) -> Result<(), BringUpError> {
    bp.write8(F1, reg::CHIPCLKCSR, clk::ALP_REQ)
        .at(Step::Download)?;
    wait_clock(bp, delay, |csr| csr & clk::AVAIL != 0)?;
    let image_end = u32::try_from(image.len())
        .map_err(|_| Errno::LengthOutOfRange)
        .at(Step::Download)?;
    let nvram_len = u32::try_from(nvram.len())
        .map_err(|_| Errno::LengthOutOfRange)
        .at(Step::Download)?;
    if image.len() < 4 || image_end.saturating_add(nvram_len) > chip.ramsize {
        return Err(BringUpError::new(
            Step::Download,
            Cause::Card(Errno::LengthOutOfRange),
        ));
    }
    write_checked(bp, chip.rambase, image)?;
    write_checked(bp, chip.rambase + chip.ramsize - nvram_len, nvram)?;
    let vector = u32::from_le_bytes([image[0], image[1], image[2], image[3]]);
    chip.start(bp, delay, vector).at(Step::Start)?;
    bp.write8(F1, reg::CHIPCLKCSR, 0).at(Step::Start)
}

/// Bring the HT clock up and the frame function and its interrupts on.
fn start<C: Card, D: Delay>(
    bp: &mut Backplane<C>,
    delay: &D,
    chip: &Chip,
    bus: &Sdpcm,
) -> Result<(), BringUpError> {
    bp.write8(F1, reg::CHIPCLKCSR, clk::HT_REQ)
        .at(Step::Start)?;
    let held = wait_clock(bp, delay, |csr| csr & clk::AVAIL == clk::AVAIL)?;
    bp.write8(F1, reg::CHIPCLKCSR, held | clk::FORCE_HT)
        .at(Step::Start)?;
    bus.announce(bp).at(Step::Start)?;
    bp.card().enable_function(F2, true).at(Step::Start)?;
    bus.unmask(bp).at(Step::Start)?;
    // The vendor's levels for this chip's function 2 FIFO.
    bp.write8(F1, reg::WATERMARK, 0x60).at(Step::Start)?;
    let control = bp.read8(F1, reg::DEVICE_CTL).at(Step::Start)?;
    bp.write8(F1, reg::DEVICE_CTL, control | 0x10)
        .at(Step::Start)?;
    bp.write8(F1, reg::MESBUSYCTRL, 0xD0).at(Step::Start)?;
    // The bus stays clocked while the radio runs: a chip that keeps its
    // state across sleep holds the HT clock forced, any other requests it.
    if chip.save_restore(bp).at(Step::Start)? {
        let wake = bp.read8(F1, reg::WAKEUPCTRL).at(Step::Start)?;
        bp.write8(F1, reg::WAKEUPCTRL, wake | 0x02)
            .at(Step::Start)?;
        bp.write8(0, reg::CCCR_BRCM_CARDCAP, 0x06).at(Step::Start)?;
        bp.write8(F1, reg::CHIPCLKCSR, clk::FORCE_HT)
            .at(Step::Start)?;
    } else {
        bp.write8(F1, reg::CHIPCLKCSR, held).at(Step::Start)?;
    }
    bp.write8(0, reg::CCCR_INT_ENABLE, 0x07).at(Step::Start)
}

/// A sink for what arrives while the firmware is set up: nothing is
/// attached yet to hear it.
struct Discard;

impl Sink for Discard {
    fn event(&mut self, _event: &Event<'_>) {}
    fn data(&mut self, _frame: &[u8]) {}
}

/// Something the firmware refused that the radio does without, and the code it
/// gave.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Refusal {
    /// What was asked.
    pub asked: Asked,
    /// The firmware's code.
    pub code: i32,
}

/// The firmware being set up, and what it has refused.
struct Settling<'d, C, D> {
    device: &'d mut Device<C, D>,
    refused: Vec<Refusal>,
}

impl<C: Card, D: Delay> Settling<'_, C, D> {
    /// Ask what the radio cannot run without.
    fn need<T>(
        &mut self,
        ask: impl FnOnce(&mut Device<C, D>, &mut dyn Sink) -> Result<T, DeviceError>,
    ) -> Result<T, BringUpError> {
        ask(self.device, &mut Discard).at(Step::Settings)
    }

    /// Ask what it can do without, noting a refusal.
    fn want<T: Default>(
        &mut self,
        ask: impl FnOnce(&mut Device<C, D>, &mut dyn Sink) -> Result<T, DeviceError>,
    ) -> Result<T, BringUpError> {
        let answer = ask(self.device, &mut Discard);
        if let (Err(DeviceError::Firmware(code)), Some(asked)) = (&answer, self.device.asked()) {
            self.refused.push(Refusal { asked, code: *code });
        }
        optional(answer).at(Step::Settings)
    }
}

/// Make the firmware's settings and read what it reports, what it refused of
/// them left in `firmware`.
fn settings<C: Card, D: Delay>(
    firmware: &mut Settling<'_, C, D>,
    sdio_revision: u8,
    clm: &[u8],
    fallback: impl FnOnce() -> Result<MacAddress, Errno>,
) -> Result<(Facts, String), BringUpError> {
    if sdio_revision >= 12 {
        firmware.want(|device, sink| device.set_int(sink, "bus:txglomalign", 4))?;
    } else {
        firmware.want(|device, sink| device.set_int(sink, "bus:txglom", 0))?;
    }
    let address = firmware.need(|device, sink| device.get_var(sink, "cur_etheraddr", &[], 6))?;
    let reported = address
        .first_chunk::<6>()
        .map(|&octets| MacAddress::new(octets));
    let permanent = match reported {
        Some(address) if address.is_individual() && *address.as_octets() != TEMPLATE_ADDRESS => {
            address
        }
        _ => {
            let fallback = fallback()
                .map_err(|errno| BringUpError::new(Step::Address, Cause::Randomness(errno)))?;
            firmware.need(|device, sink| {
                device.set_var(sink, "cur_etheraddr", fallback.as_octets(), false)
            })?;
            fallback
        }
    };
    firmware.need(|device, sink| load_clm(device, sink, clm))?;
    let version = firmware.need(|device, sink| device.get_var(sink, "ver", &[], 256))?;
    let version = String::from_utf8_lossy(
        version
            .split(|&b| b == 0 || b == b'\n')
            .next()
            .unwrap_or_default(),
    )
    .into_owned();
    firmware.need(events)?;
    for (command, ms) in [
        (cmd::SET_SCAN_CHANNEL_TIME, 40),
        (cmd::SET_SCAN_UNASSOC_TIME, 40),
        (cmd::SET_SCAN_PASSIVE_TIME, 120),
    ] {
        firmware.want(|device, sink| device.command_int(sink, command, ms))?;
    }
    firmware.need(|device, sink| device.set_int(sink, "mpc", 1))?;
    firmware.want(|device, sink| device.set_int(sink, "txbf", 1))?;
    // The stack answers for its own addresses and sums its own packets.
    for offload in ["arp_ol", "arpoe", "ndoe", "toe"] {
        firmware.want(|device, sink| device.set_int(sink, offload, 0))?;
    }
    let io_version = firmware
        .need(|device, sink| device.command(sink, cmd::GET_VERSION, false, &[], 4, false))?;
    let io = IoType::from_version(
        io_version
            .first_chunk::<4>()
            .map_or(2, |w| u32::from_le_bytes(*w)),
    );
    let cap = firmware.want(|device, sink| device.get_var(sink, "cap", &[], 768))?;
    let scan_ver = firmware.want(|device, sink| device.get_var(sink, "scan_ver", &[], 6))?;
    firmware.want(|device, sink| device.command_int(sink, cmd::UP, 0))?;
    firmware.need(|device, sink| device.command_int(sink, cmd::SET_PM, pm::FAST))?;
    firmware.want(|device, sink| device.set_int(sink, "bcn_timeout", 4))?;
    // The host roams; the firmware must not move the station under it.
    firmware.want(|device, sink| device.set_int(sink, "roam_off", 1))?;
    firmware.need(|device, sink| device.command_int(sink, cmd::SET_INFRA, 1))?;
    firmware.want(|device, sink| device.command_int(sink, cmd::SET_FAKEFRAG, 1))?;
    let boot_country = firmware
        .want(|device, sink| device.get_var(sink, "country", &[], 12))?
        .first_chunk()
        .copied()
        .unwrap_or_else(|| country(WORLD));
    let channels = firmware.need(|device, sink| regulatory(device, sink, io))?;
    let facts = Facts {
        permanent,
        io,
        sae_host: has_capability(&cap, "sae_ext"),
        mfp: has_capability(&cap, "mfp"),
        scan_v2: takes_scan_v2(&scan_ver),
        country: decode_country(&boot_country).unwrap_or(WORLD),
        boot_country,
        channels,
    };
    Ok((facts, version))
}

/// Load the regulatory blob in the pieces the firmware reads.
fn load_clm<C: Card, D: Delay>(
    device: &mut Device<C, D>,
    sink: &mut dyn Sink,
    clm: &[u8],
) -> Result<(), DeviceError> {
    let count = clm.len().div_ceil(CLM_CHUNK);
    for (index, chunk) in clm.chunks(CLM_CHUNK).enumerate() {
        let mut flag = DL_HANDLER_VERSION;
        if index == 0 {
            flag |= DL_BEGIN;
        }
        if index + 1 == count {
            flag |= DL_END;
        }
        let mut value = Vec::with_capacity(12 + chunk.len());
        value.extend_from_slice(&flag.to_le_bytes());
        value.extend_from_slice(&DL_TYPE_CLM.to_le_bytes());
        value.extend_from_slice(&u32::try_from(chunk.len()).unwrap_or(0).to_le_bytes());
        value.extend_from_slice(&0u32.to_le_bytes());
        value.extend_from_slice(chunk);
        device.set_var(sink, "clmload", &value, false)?;
    }
    Ok(())
}

/// Turn on the events the driver takes: through the extended mask where
/// the firmware has one, which reaches the external-authentication events,
/// else the classic.
fn events<C: Card, D: Delay>(
    device: &mut Device<C, D>,
    sink: &mut dyn Sink,
) -> Result<(), DeviceError> {
    let mask = event_mask(&EVENTS);
    let mut extended = vec![1u8, 3, u8::try_from(mask.len()).unwrap_or(0), 0];
    extended.extend_from_slice(&mask);
    match device.set_var(sink, "event_msgs_ext", &extended, false) {
        Err(DeviceError::Firmware(_)) => device.set_var(sink, "event_msgs", &mask[..16], false),
        other => other,
    }
}

#[cfg(test)]
#[path = "bringup_tests.rs"]
pub(crate) mod tests;
