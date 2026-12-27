//! The card over the controller: its bring-up, its registers and transfers,
//! its functions and its interrupt.
//!
//! The bring-up follows the SDIO initialization (`CMD5` until the card is
//! powered up, `CMD3`, `CMD7`), reads the common registers and every
//! function's CIS, and puts the bus on four lines and High Speed where both
//! ends have them. Transfers move through the data port: the controller has
//! no SDHCI DMA engine ([`crate::HOST_QUIRKS`]).

use tairix_abi::driver::sdio::{
    CardFacts, Direct, Extended, Extent, SDIO_ADDRESS_MAX, SDIO_BLOCK_COUNT_MAX,
    SDIO_BLOCK_SIZE_MAX, SDIO_BYTE_MODE_MAX, SDIO_IO_FUNCTIONS,
};
use tairix_abi::DriverError;
use tairix_sdhci::caps::HostCaps;
use tairix_sdhci::command::Command;
use tairix_sdhci::engine::{BaseClock, Engine, DEFAULT_SPEED_HZ, HIGH_SPEED_HZ};
use tairix_sdhci::host::SdhciHost;
use tairix_sdhci::regs;

use crate::card::{
    self, direct_arg, extended_arg, r4_functions, r5_status, r6_address, walk_cis, ABORT_RESET,
    CCCR_ABORT, CCCR_BUS_INTERFACE, CCCR_BUS_SPEED, CCCR_CARD_CAPABILITY, CCCR_CIS_POINTER,
    CCCR_IO_ENABLE, CCCR_IO_READY, FBR_BLOCK_SIZE, FBR_CIS_POINTER, OCR_3V3, R4_OCR, R4_READY,
    SPEED_ENABLE_HIGH,
};

/// The SD clock a low-speed card is held to.
const LOW_SPEED_CLOCK_HZ: u32 = 400_000;

/// `CMD5` rounds, one [`OP_COND_INTERVAL_US`] apart: the specification's one
/// second for a card to power up.
const OP_COND_ROUNDS: u32 = 100;
/// The pause between `CMD5` rounds.
const OP_COND_INTERVAL_US: u32 = 10_000;

/// Rounds an enabled function is given to come ready, one
/// [`READY_INTERVAL_US`] apart: three seconds, since a function whose
/// firmware must boot first comes ready only once it has.
const READY_ROUNDS: u32 = 300;
/// The pause between readiness checks.
const READY_INTERVAL_US: u32 = 10_000;

/// `CMD3` asks: a card that answers zero is asked again, once.
const ADDRESS_ASKS: u32 = 2;

/// How long the card may take to answer one wait, in microseconds: it answers
/// every command in microseconds, and its busiest transfer in milliseconds.
const WAIT_US: u64 = 100_000;

/// The block size a function's CIS leaves undeclared is taken to have.
const UNDECLARED_MAX_BLOCK: u16 = 512;

/// The step of the bring-up that failed.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Stage {
    /// The controller's reset, power and identification clock.
    Controller,
    /// `CMD5`: the card's operating conditions and power-up.
    OpCond,
    /// `CMD3`: the card's relative address.
    Address,
    /// `CMD7`: selecting the card.
    Select,
    /// The common registers and CIS.
    Common,
    /// A function's CIS.
    Function,
    /// The 4-bit bus.
    BusWidth,
    /// High Speed and the bus clock.
    Speed,
}

impl Stage {
    /// What its failure is called, as the driver's exit states it.
    #[must_use]
    pub const fn step(self) -> &'static str {
        match self {
            Self::Controller => "sdio: the controller did not come up",
            Self::OpCond => "sdio: the card did not power up",
            Self::Address => "sdio: the card published no address",
            Self::Select => "sdio: the card could not be selected",
            Self::Common => "sdio: the card's common registers could not be read",
            Self::Function => "sdio: a function's registers could not be read",
            Self::BusWidth => "sdio: the 4-bit bus could not be set",
            Self::Speed => "sdio: the bus clock could not be set",
        }
    }
}

/// A bring-up step's failure.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BringUpFault {
    /// The step.
    pub stage: Stage,
    /// Why.
    pub error: DriverError,
}

/// A card brought up over its controller.
pub struct Card<H: SdhciHost> {
    engine: Engine<H>,
    caps: HostCaps,
    rca: u32,
    facts: CardFacts,
    /// Each function's block size as set, zero until it is.
    block_size: [u16; SDIO_IO_FUNCTIONS as usize],
    /// Function 0's largest block, from the common CIS; zero until read.
    common_max_block: u16,
}

impl<H: SdhciHost> Card<H> {
    /// Bring the card up over `host`, dividing the SD clock from `base_hz`,
    /// the clock its link names, or the capabilities' figure where it names
    /// none; every controller wait bounded by `poll_budget`.
    ///
    /// # Errors
    ///
    /// The step that failed: [`DriverError::Unsupported`] for a card with no
    /// I/O function, none at 3.3 V, no manufacturer codes, or a controller
    /// with no base clock; [`DriverError::TimedOut`] for a card that never
    /// powers up; or the controller's failure.
    pub fn open(host: H, base_hz: Option<u32>, poll_budget: u32) -> Result<Self, BringUpFault> {
        let mut engine = Engine::new(host, poll_budget, WAIT_US, crate::HOST_QUIRKS);
        let at = |stage| move |error| BringUpFault { stage, error };
        let caps = engine.reset_controller().map_err(at(Stage::Controller))?;
        let clock = BaseClock {
            hz: base_hz.or(caps.base_clock_hz()).ok_or(BringUpFault {
                stage: Stage::Controller,
                error: DriverError::Unsupported,
            })?,
            divided: caps.divided_clock(),
        };
        engine.power_up(clock).map_err(at(Stage::Controller))?;
        let mut card = Self {
            engine,
            caps,
            rca: 0,
            facts: CardFacts {
                vendor: 0,
                device: 0,
                functions: 0,
                wide_bus: false,
                clock_hz: 0,
                max_block: [0; SDIO_IO_FUNCTIONS as usize],
            },
            block_size: [0; SDIO_IO_FUNCTIONS as usize],
            common_max_block: 0,
        };
        card.reset_io().map_err(at(Stage::Controller))?;
        card.identify().map_err(at(Stage::OpCond))?;
        card.address().map_err(at(Stage::Address))?;
        card.command(card::SELECT_CARD, card.rca)
            .map_err(at(Stage::Select))?;
        let capability = card.common(clock).map_err(at(Stage::Common))?;
        card.functions().map_err(at(Stage::Function))?;
        if card::has_4bit(capability) {
            card.four_bit().map_err(at(Stage::BusWidth))?;
        }
        card.speed(clock, capability).map_err(at(Stage::Speed))?;
        Ok(card)
    }

    /// What the card is, as its node and channel state it.
    #[must_use]
    pub const fn facts(&self) -> CardFacts {
        self.facts
    }

    /// The engine, for the host behind it.
    #[must_use]
    pub const fn engine(&self) -> &Engine<H> {
        &self.engine
    }

    /// Issue `command` with `arg`, answering its response's first word. A
    /// failed command holds the command line until it is reset, so the next
    /// would never go out.
    fn command(&mut self, command: Command, arg: u32) -> Result<u32, DriverError> {
        let answered = self.engine.issue(command, arg, 0);
        if answered.is_err() {
            let _ = self.engine.reset_lines();
        }
        answered.map(|response| response[0])
    }

    /// Reset the card's I/O, which a card a previous driver left selected
    /// answers; a card fresh from power-up answers neither command, but the
    /// lines must come out of reset for the next.
    ///
    /// # Errors
    ///
    /// A line reset that never completed.
    fn reset_io(&mut self) -> Result<(), DriverError> {
        let _ = self.engine.issue(
            card::IO_RW_DIRECT,
            direct_arg(0, CCCR_ABORT, Some(ABORT_RESET), false),
            0,
        );
        self.engine.reset_lines()?;
        let _ = self.command(card::GO_IDLE_STATE, 0);
        Ok(())
    }

    /// `CMD5` until the card powers up at 3.3 V.
    fn identify(&mut self) -> Result<(), DriverError> {
        let inquiry = self.command(card::IO_SEND_OP_COND, 0)?;
        let functions = r4_functions(inquiry);
        let window = inquiry & R4_OCR & OCR_3V3;
        if functions == 0 || window == 0 {
            return Err(DriverError::Unsupported);
        }
        for _ in 0..OP_COND_ROUNDS {
            let r4 = self.command(card::IO_SEND_OP_COND, window)?;
            if r4 & R4_READY != 0 {
                self.facts.functions = functions.min(SDIO_IO_FUNCTIONS);
                return Ok(());
            }
            self.engine.host_mut().delay_us(OP_COND_INTERVAL_US);
        }
        Err(DriverError::TimedOut)
    }

    /// `CMD3`, asked again when the card answers zero.
    fn address(&mut self) -> Result<(), DriverError> {
        for _ in 0..ADDRESS_ASKS {
            let rca = r6_address(self.command(card::SEND_RELATIVE_ADDR, 0)?);
            if rca != 0 {
                self.rca = rca;
                return Ok(());
            }
        }
        Err(DriverError::DeviceFault)
    }

    /// Read the card capability and the common CIS at the clock the card
    /// takes, returning the capability.
    fn common(&mut self, clock: BaseClock) -> Result<u8, DriverError> {
        let capability = self.read(0, CCCR_CARD_CAPABILITY)?;
        let target = if card::low_speed(capability) {
            LOW_SPEED_CLOCK_HZ
        } else {
            DEFAULT_SPEED_HZ
        };
        self.facts.clock_hz = self.engine.set_sd_clock(clock, target)?;
        let pointer = self.cis_pointer(0)?;
        let cis = walk_cis(pointer, 0, |address| self.read(0, address))?;
        let (vendor, device) = cis.identity.ok_or(DriverError::Unsupported)?;
        self.facts.vendor = vendor;
        self.facts.device = device;
        self.common_max_block = cis
            .max_block
            .unwrap_or(UNDECLARED_MAX_BLOCK)
            .min(SDIO_BLOCK_SIZE_MAX);
        if let Some(rate) = cis.max_rate {
            if rate < self.facts.clock_hz {
                self.facts.clock_hz = self.engine.set_sd_clock(clock, rate)?;
            }
        }
        Ok(capability)
    }

    /// Read each function's largest block size from its CIS.
    fn functions(&mut self) -> Result<(), DriverError> {
        for function in 1..=self.facts.functions {
            let pointer = self.cis_pointer(function)?;
            let cis = walk_cis(pointer, function, |address| self.read(0, address))?;
            self.facts.max_block[usize::from(function - 1)] = cis
                .max_block
                .unwrap_or(UNDECLARED_MAX_BLOCK)
                .min(SDIO_BLOCK_SIZE_MAX);
        }
        Ok(())
    }

    /// The CIS pointer of `function`, or the common one for function 0.
    fn cis_pointer(&mut self, function: u8) -> Result<u32, DriverError> {
        let base = if function == 0 {
            CCCR_CIS_POINTER
        } else {
            card::fbr(function) + FBR_CIS_POINTER
        };
        let mut pointer = [0u8; 4];
        for (address, byte) in (base..).zip(&mut pointer[..3]) {
            *byte = self.read(0, address)?;
        }
        Ok(u32::from_le_bytes(pointer))
    }

    /// The card's and the controller's bus on four lines.
    fn four_bit(&mut self) -> Result<(), DriverError> {
        let control = self.read(0, CCCR_BUS_INTERFACE)?;
        self.write(0, CCCR_BUS_INTERFACE, card::four_bit(control))?;
        self.engine.set_bus_width_4bit()?;
        self.facts.wide_bus = true;
        Ok(())
    }

    /// High Speed where the card, the controller and the clock all have it.
    fn speed(&mut self, clock: BaseClock, capability: u8) -> Result<(), DriverError> {
        if card::low_speed(capability) || !self.caps.high_speed() {
            return Ok(());
        }
        let speed = self.read(0, CCCR_BUS_SPEED)?;
        if !card::supports_high_speed(speed) {
            return Ok(());
        }
        self.write(0, CCCR_BUS_SPEED, speed | SPEED_ENABLE_HIGH)?;
        self.facts.clock_hz = self.engine.set_timing(clock, true, 0, HIGH_SPEED_HZ)?;
        Ok(())
    }

    /// Read function `function`'s register at `address`.
    fn read(&mut self, function: u8, address: u32) -> Result<u8, DriverError> {
        self.direct(&Direct {
            function,
            address,
            write: None,
            read_back: false,
        })
    }

    /// Write `value` to function `function`'s register at `address`.
    fn write(&mut self, function: u8, address: u32, value: u8) -> Result<(), DriverError> {
        self.direct(&Direct {
            function,
            address,
            write: Some(value),
            read_back: false,
        })
        .map(drop)
    }

    /// One `CMD52`, answering the byte the card returns.
    ///
    /// # Errors
    ///
    /// [`DriverError::OutOfRange`] for a function the card lacks or an
    /// address past the register space, or the controller's failure or the
    /// R5 flags' ([`card::r5_status`]).
    pub fn direct(&mut self, op: &Direct) -> Result<u8, DriverError> {
        self.reaches(op.function, op.address)?;
        let arg = direct_arg(op.function, op.address, op.write, op.read_back);
        r5_status(self.command(card::IO_RW_DIRECT, arg)?)
    }

    /// The bytes `op` moves.
    ///
    /// # Errors
    ///
    /// [`DriverError::Unsupported`] for a block-mode transfer on a function
    /// whose block size is not yet set.
    pub fn extent_len(&self, op: &Extended) -> Result<usize, DriverError> {
        match op.extent {
            Extent::Bytes(bytes) => Ok(usize::from(bytes)),
            Extent::Blocks(blocks) => {
                let size = self.block_size_of(op.function)?;
                Ok(usize::from(blocks) * usize::from(size))
            }
        }
    }

    /// Refuse what the commands cannot carry, rather than let their fields
    /// cut it to another function or register: a function the card lacks, an
    /// address past the register space.
    fn reaches(&self, function: u8, address: u32) -> Result<(), DriverError> {
        if function > self.facts.functions || address > SDIO_ADDRESS_MAX {
            return Err(DriverError::OutOfRange);
        }
        Ok(())
    }

    /// The most bytes one byte-mode `CMD53` to `function` moves: what the
    /// function's blocks hold, what the controller takes, and what the
    /// command counts to.
    fn max_bytes(&self, function: u8) -> u16 {
        let block = match function {
            0 => self.common_max_block,
            _ => self.facts.max_block[usize::from(function - 1)],
        };
        block.min(self.caps.max_block_len()).min(SDIO_BYTE_MODE_MAX)
    }

    /// The block size a block-mode transfer on `function` moves in.
    fn block_size_of(&self, function: u8) -> Result<u16, DriverError> {
        let size = match function {
            0 => 0,
            _ => self.block_size[usize::from(function - 1)],
        };
        if size == 0 {
            Err(DriverError::Unsupported)
        } else {
            Ok(size)
        }
    }

    /// One `CMD53` between the card and `data`, which holds exactly the bytes
    /// it moves ([`Self::extent_len`]). A failed transfer resets the lines
    /// and aborts the function's transfer on the card.
    ///
    /// # Errors
    ///
    /// [`DriverError::OutOfRange`] for a function the card lacks, an address
    /// past the register space, or a count the function or the command does
    /// not take; [`DriverError::LengthOutOfRange`] for `data` of the wrong
    /// length; [`DriverError::Unsupported`] for a block-mode transfer before
    /// its block size is set; or the controller's failure or the R5 flags'.
    pub fn extended(&mut self, op: &Extended, data: &mut [u8]) -> Result<(), DriverError> {
        self.reaches(op.function, op.address)?;
        let (block, count, blocks) = match op.extent {
            Extent::Bytes(bytes) if (1..=self.max_bytes(op.function)).contains(&bytes) => {
                (bytes, 1u16, false)
            }
            Extent::Blocks(count) if (1..=SDIO_BLOCK_COUNT_MAX).contains(&count) => {
                (self.block_size_of(op.function)?, count, true)
            }
            Extent::Bytes(_) | Extent::Blocks(_) => return Err(DriverError::OutOfRange),
        };
        let len = self.extent_len(op)?;
        if data.len() != len {
            return Err(DriverError::LengthOutOfRange);
        }
        let wire_count = if blocks { count } else { block };
        let arg = extended_arg(
            op.function,
            op.address,
            op.write,
            blocks,
            op.increment,
            wire_count,
        );
        let mut mode = if op.write { 0 } else { regs::TM_DAT_DIR_READ };
        if blocks && count > 1 {
            mode |= regs::TM_BLKCNT_EN | regs::TM_MULTI_BLOCK;
        }
        let moved = self.extended_pio(op, data, arg, mode, block, count);
        if moved.is_err() {
            let _ = self.engine.reset_lines();
            if op.function != 0 {
                let _ = self.command(
                    card::IO_RW_DIRECT,
                    direct_arg(0, CCCR_ABORT, Some(op.function), false),
                );
            }
        }
        moved
    }

    fn extended_pio(
        &mut self,
        op: &Extended,
        data: &mut [u8],
        arg: u32,
        mode: u32,
        block: u16,
        count: u16,
    ) -> Result<(), DriverError> {
        self.engine.write(
            regs::REG_BLKSIZECNT,
            u32::from(count) << 16 | u32::from(block),
        )?;
        r5_status(self.engine.issue(card::IO_RW_EXTENDED, arg, mode)?[0])?;
        for chunk in data.chunks_mut(usize::from(block)) {
            if op.write {
                self.engine.write_block_pio(chunk)?;
            } else {
                self.engine.read_block_pio(chunk)?;
            }
        }
        self.engine.wait_interrupt(regs::INT_DATA_DONE)
    }

    /// Enable `function`, waiting for it to come ready, or disable it.
    ///
    /// # Errors
    ///
    /// [`DriverError::OutOfRange`] for a function the card lacks,
    /// [`DriverError::TimedOut`] for one that never comes ready, or the
    /// card's failure.
    pub fn enable_function(&mut self, function: u8, enable: bool) -> Result<(), DriverError> {
        if !(1..=self.facts.functions).contains(&function) {
            return Err(DriverError::OutOfRange);
        }
        let bit = 1u8 << function;
        let enabled = self.read(0, CCCR_IO_ENABLE)?;
        let enabled = if enable {
            enabled | bit
        } else {
            enabled & !bit
        };
        self.write(0, CCCR_IO_ENABLE, enabled)?;
        if !enable {
            return Ok(());
        }
        for _ in 0..READY_ROUNDS {
            if self.read(0, CCCR_IO_READY)? & bit != 0 {
                return Ok(());
            }
            self.engine.host_mut().delay_us(READY_INTERVAL_US);
        }
        Err(DriverError::TimedOut)
    }

    /// Set `function`'s block size.
    ///
    /// # Errors
    ///
    /// [`DriverError::OutOfRange`] for a function the card lacks or a size
    /// past what the function or the controller takes, or the card's failure.
    pub fn set_block_size(&mut self, function: u8, size: u16) -> Result<(), DriverError> {
        if !(1..=self.facts.functions).contains(&function) {
            return Err(DriverError::OutOfRange);
        }
        let at = usize::from(function - 1);
        if size == 0 || size > self.facts.max_block[at] || size > self.caps.max_block_len() {
            return Err(DriverError::OutOfRange);
        }
        let register = card::fbr(function) + FBR_BLOCK_SIZE;
        let [low, high] = card::block_size_bytes(size);
        // A register left half-written moves blocks of neither size.
        self.block_size[at] = 0;
        self.write(0, register, low)?;
        self.write(0, register + 1, high)?;
        self.block_size[at] = size;
        Ok(())
    }

    /// Arm the card's interrupt until it next fires.
    ///
    /// # Errors
    ///
    /// The controller's refusal.
    pub fn arm_interrupt(&mut self) -> Result<(), DriverError> {
        self.engine.arm_card_interrupt()
    }

    /// Whether the card's interrupt has fired since it was armed.
    ///
    /// # Errors
    ///
    /// The controller's refusal.
    pub fn take_interrupt(&mut self) -> Result<bool, DriverError> {
        self.engine.take_card_interrupt()
    }

    /// Write back the signal enables the kernel silenced.
    ///
    /// # Errors
    ///
    /// The controller's refusal.
    pub fn restore(&mut self) -> Result<(), DriverError> {
        self.engine.restore_signal_enables()
    }

    /// Leave the card as a new driver should find it: every function and its
    /// interrupt disabled, the card's interrupt masked, every block size
    /// forgotten. Best-effort: a card that refuses is no worse off.
    pub fn release(&mut self) {
        let _ = self.engine.disarm_card_interrupt();
        for register in [tairix_abi::driver::sdio::CCCR_INT_ENABLE, CCCR_IO_ENABLE] {
            let _ = self.write(0, register, 0);
        }
        self.block_size = [0; SDIO_IO_FUNCTIONS as usize];
    }
}
