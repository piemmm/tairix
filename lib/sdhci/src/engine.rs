//! The controller engine every card protocol drives: reset, power and clock,
//! commands and their completion, the data port, ADMA2 staging, the signal
//! enables, and the step a failed exchange ended on.

use tairix_abi::time::{NANOS_PER_MICRO, NANOS_PER_SEC_U64};
use tairix_abi::DriverError;
use tairix_dma_barrier::{dma_rmb, dma_wmb};

use crate::adma;
use crate::caps::{self, HostCaps, Quirks};
use crate::command::{Command, ResponseKind};
use crate::host::{DmaArea, DmaRegion, Note, SdhciHost, WaitEnd, Woke};
use crate::regs;

/// The SD clock during identification: the SD specifications' 400 kHz
/// ceiling for it, memory and I/O cards alike.
pub const IDENT_CLOCK_HZ: u32 = 400_000;

/// The SD clock of Default Speed, which every card takes once selected,
/// memory and I/O cards alike.
pub const DEFAULT_SPEED_HZ: u32 = 25_000_000;

/// The SD clock of High Speed, memory and I/O cards alike.
pub const HIGH_SPEED_HZ: u32 = 50_000_000;

/// Upper bound on register polls while waiting for a controller's handshake:
/// a defence against an unresponsive controller, orders of magnitude past any
/// honest completion, not a capacity.
pub const DEFAULT_POLL_BUDGET: u32 = 1_000_000;

/// Data-timeout-counter value (`CONTROL1[19:16]`): the controller's longest.
/// The completion wait's own bound fails a silent transfer long before.
const DATA_TIMEOUT_VALUE: u32 = 0x0E;

/// How long the SD clock runs before the first command, or after a
/// signalling switch: the SD specification's 1 ms, which covers its 74-clock
/// minimum at 400 kHz.
pub const CLOCK_SETTLE_US: u32 = 1_000;

/// SD clock cycles a register write takes to cross into the SD clock's domain,
/// on a controller that loses one arriving sooner
/// ([`Quirks::spaced_writes`]).
const CROSSING_CYCLES: u64 = 2;

/// How long a register write takes to cross to an SD clock of `hz`, in whole
/// microseconds, rounded up.
const fn crossing_us(hz: u32) -> u64 {
    // A clock that divides to under one hertz reads as zero.
    let hz = if hz == 0 { 1 } else { hz as u64 };
    (CROSSING_CYCLES * NANOS_PER_SEC_U64).div_ceil(hz * NANOS_PER_MICRO)
}

/// The clock the SD clock is divided from.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BaseClock {
    /// Its rate, in Hz.
    pub hz: u32,
    /// The controller divides it by the v3.00 10-bit divider and has the
    /// v3.00 UHS mode select ([`HostCaps::divided_clock`]).
    pub divided: bool,
}

/// What reported a step's failure.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FaultReport {
    /// A wait on a controller register ended without what it wanted.
    Wait {
        /// The register's offset.
        register: usize,
        /// The register's last value: for `INTERRUPT`, its error bits say
        /// what the controller saw.
        value: u32,
        /// Why it ended.
        end: WaitEnd,
    },
    /// The card's own status word, as its protocol encodes it, reported the
    /// failure, or put the card in no state the exchange could go on from.
    Card(u32),
    /// The staging is held back from a controller that may still master it.
    StagingWithheld,
}

/// The step an exchange failed at, as the controller or the card reported it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Fault {
    /// The command the step ran, `CMDn`.
    pub command: u8,
    /// What reported the failure.
    pub report: FaultReport,
}

/// The class of a step the controller ended on the error bits of `status`: a
/// card that did not answer in time, an exchange the bus corrupted, or a fault.
#[must_use]
pub const fn error_class(status: u32) -> DriverError {
    if status & regs::INT_TIMEOUT_ERRORS != 0 {
        DriverError::TimedOut
    } else if status & regs::INT_BUS_ERRORS != 0 {
        DriverError::TransferCorrupted
    } else {
        DriverError::DeviceFault
    }
}

/// A controller and the host it is driven over.
pub struct Engine<H: SdhciHost> {
    host: H,
    poll_budget: u32,
    /// How long one wait on the interrupt status may take, in microseconds.
    wait_us: u64,
    /// The command issued last, which a failing step ran.
    command: u8,
    /// The step the exchange under way failed at.
    fault: Option<Fault>,
    /// The signal enables last written, which a silence is undone with.
    signals: u32,
    /// The card's interrupt fired while armed and has not been taken.
    card_raised: bool,
    /// A DMA transfer may still be moving the staging: it was started, and
    /// has neither completed nor been stopped by a reset that confirmed.
    dma_in_flight: bool,
    /// What the controller's registers misstate.
    quirks: Quirks,
    /// How long a register write takes to cross to the SD clock as it runs;
    /// zero for a controller that needs no such time.
    crossing_us: u64,
    /// The clock reading by which the last register write has crossed.
    crossed_at: Option<u64>,
}

impl<H: SdhciHost> Engine<H> {
    /// Drive the controller behind `host`, bounding every register poll by
    /// `poll_budget` and every wait on the interrupt status by `wait_us`
    /// microseconds — and by `poll_budget` wakes, should the host's clock
    /// stand still — minding the `quirks` its driver states.
    #[must_use]
    pub const fn new(host: H, poll_budget: u32, wait_us: u64, quirks: Quirks) -> Self {
        Self {
            host,
            poll_budget,
            wait_us,
            command: 0,
            fault: None,
            signals: 0,
            card_raised: false,
            dma_in_flight: false,
            quirks,
            crossing_us: Self::crossing(quirks, IDENT_CLOCK_HZ),
            crossed_at: None,
        }
    }

    /// The time an `hz` SD clock makes each register write take, for a
    /// controller of these `quirks`.
    const fn crossing(quirks: Quirks, hz: u32) -> u64 {
        if quirks.spaced_writes {
            crossing_us(hz)
        } else {
            0
        }
    }

    /// The host.
    #[must_use]
    pub const fn host(&self) -> &H {
        &self.host
    }

    /// The host, to record or stage through.
    pub fn host_mut(&mut self) -> &mut H {
        &mut self.host
    }

    /// Read `register`, once the last write has reached the controller.
    ///
    /// # Errors
    ///
    /// The register's refusal.
    pub fn read(&mut self, register: usize) -> Result<u32, DriverError> {
        self.await_crossing();
        self.host.read32(register)
    }

    /// Write `value` to `register`, once the last write has reached the
    /// controller.
    ///
    /// # Errors
    ///
    /// The register's refusal.
    pub fn write(&mut self, register: usize, value: u32) -> Result<(), DriverError> {
        self.await_crossing();
        self.host.write32(register, value)?;
        if self.crossing_us != 0 {
            // The reading is floored to the microsecond, so one that has moved
            // by the crossing's length alone may come short of it.
            let crossed = self.host.now_us().saturating_add(self.crossing_us + 1);
            self.crossed_at = Some(crossed);
        }
        Ok(())
    }

    /// Wait out what is left of the last write's crossing. A few microseconds
    /// at most, which is no time to park for; the poll budget bounds a clock
    /// that stands still.
    fn await_crossing(&mut self) {
        let Some(crossed) = self.crossed_at.take() else {
            return;
        };
        for _ in 0..self.poll_budget {
            if self.host.now_us() >= crossed {
                return;
            }
            core::hint::spin_loop();
        }
    }

    /// The step the exchange under way failed at, if it has.
    #[must_use]
    pub const fn fault(&self) -> Option<Fault> {
        self.fault
    }

    /// Set the step an exchange failed at: [`None`] as one begins, or the
    /// fault a recovery's own failures must not replace.
    pub fn set_fault(&mut self, fault: Option<Fault>) {
        self.fault = fault;
    }

    /// Take the step the exchange failed at, leaving none.
    pub fn take_fault(&mut self) -> Option<Fault> {
        self.fault.take()
    }

    /// Record `report` as the step the exchange failed at, the command issued
    /// last being the one it ran, and fail it with `error`.
    ///
    /// # Errors
    ///
    /// Always `error`.
    pub fn fail<T>(&mut self, report: FaultReport, error: DriverError) -> Result<T, DriverError> {
        self.fault = Some(Fault {
            command: self.command,
            report,
        });
        Err(error)
    }

    /// Poll `register` until every bit in `mask` clears: a bounded handshake
    /// with the controller's own reset and clock logic.
    ///
    /// # Errors
    ///
    /// The register's refusal, or [`DriverError::DeviceFault`] when the bits
    /// never clear within the budget.
    pub fn wait_clear(&mut self, register: usize, mask: u32) -> Result<(), DriverError> {
        self.wait_register(register, mask, 0)
    }

    /// Poll `register` until every bit in `mask` is set, within the budget.
    ///
    /// # Errors
    ///
    /// As [`Self::wait_clear`].
    pub fn wait_set(&mut self, register: usize, mask: u32) -> Result<(), DriverError> {
        self.wait_register(register, mask, mask)
    }

    fn wait_register(
        &mut self,
        register: usize,
        mask: u32,
        expected: u32,
    ) -> Result<(), DriverError> {
        let mut value = 0;
        for _ in 0..self.poll_budget {
            value = self.read(register)?;
            if value & mask == expected {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        self.host.trace(
            Note::WaitFailed {
                register,
                wanted: mask,
                value,
                waits: 0,
                end: WaitEnd::Budget,
            }
            .into(),
        );
        self.fail(
            FaultReport::Wait {
                register,
                value,
                end: WaitEnd::Budget,
            },
            DriverError::DeviceFault,
        )
    }

    /// Wait for `INTERRUPT` to assert `wanted`, parking on the controller's
    /// interrupt between reads and failing on any error bit, classed by what
    /// the controller saw ([`error_class`]).
    ///
    /// The wanted bits are cleared before returning, which also lowers the
    /// level-sensitive line for the next wait. A wait that elapses with no
    /// interrupt fails at once: the controller signals every started
    /// operation, so a silent one never answered. A silence the kernel
    /// imposed is undone and the wait goes on. The whole wait is bounded by
    /// the engine's wait time, however often a line it shares wakes it.
    ///
    /// # Errors
    ///
    /// The register's refusal, [`error_class`] of an error status,
    /// [`DriverError::TimedOut`] for a silent controller, or
    /// [`DriverError::DeviceFault`] when the wait time runs out.
    pub fn wait_interrupt(&mut self, wanted: u32) -> Result<(), DriverError> {
        let outcome = self.await_interrupt(wanted);
        // However the wait ended, the controller is done with what it raised,
        // so a line it shares delivers another device's interrupt meanwhile.
        self.host.serviced();
        outcome
    }

    fn await_interrupt(&mut self, wanted: u32) -> Result<(), DriverError> {
        let mut status = 0;
        let mut waits = 0;
        let deadline = self.host.now_us().saturating_add(self.wait_us);
        let end = loop {
            // The poll budget's worth of wakes bounds a wait whose clock
            // stands still.
            if waits == self.poll_budget {
                break WaitEnd::Budget;
            }
            status = self.read(regs::REG_INTERRUPT)?;
            self.latch_card_interrupt(status)?;
            if status & regs::INT_ERROR_MASK != 0 {
                self.write(regs::REG_INTERRUPT, status)?;
                break WaitEnd::Error;
            }
            if status & wanted == wanted {
                self.write(regs::REG_INTERRUPT, wanted)?;
                return Ok(());
            }
            let now = self.host.now_us();
            if now >= deadline {
                break WaitEnd::Budget;
            }
            waits += 1;
            match self
                .host
                .await_irq((deadline - now).saturating_mul(NANOS_PER_MICRO))
            {
                Woke::Fired => {}
                Woke::TimedOut => break WaitEnd::Silent,
                Woke::Silenced => self.restore_signal_enables()?,
            }
        };
        self.host.trace(
            Note::WaitFailed {
                register: regs::REG_INTERRUPT,
                wanted,
                value: status,
                waits,
                end,
            }
            .into(),
        );
        let error = match end {
            WaitEnd::Error => error_class(status),
            WaitEnd::Silent => DriverError::TimedOut,
            WaitEnd::Budget => DriverError::DeviceFault,
        };
        self.fail(
            FaultReport::Wait {
                register: regs::REG_INTERRUPT,
                value: status,
                end,
            },
            error,
        )
    }

    /// Issue `cmd` with `arg` and `transfer_mode`, returning the response
    /// words (only `RESP0` is meaningful for a short response).
    ///
    /// # Errors
    ///
    /// As [`Self::wait_interrupt`], or the inhibit that never cleared.
    pub fn issue(
        &mut self,
        cmd: Command,
        arg: u32,
        transfer_mode: u32,
    ) -> Result<[u32; 4], DriverError> {
        self.command = cmd.index;
        let mut inhibit = regs::STATUS_CMD_INHIBIT;
        if cmd.transfers_data || cmd.response == ResponseKind::ShortBusy {
            inhibit |= regs::STATUS_DAT_INHIBIT;
        }
        self.wait_clear(regs::REG_STATUS, inhibit)?;
        self.write(regs::REG_INTERRUPT, regs::INT_ALL)?;
        self.write(regs::REG_ARG1, arg)?;
        self.host.trace(
            Note::Command {
                index: cmd.index,
                arg,
            }
            .into(),
        );
        if transfer_mode & regs::TM_DMA_EN != 0 {
            self.dma_in_flight = true;
        }
        // One 32-bit write carries the transfer mode with the command: a
        // controller taking no narrower access would issue the command on a
        // write of the transfer-mode half alone.
        self.write(regs::REG_CMDTM, transfer_mode | cmd.cmd_word())?;
        self.wait_interrupt(regs::INT_CMD_DONE)?;

        let r0 = self.read(regs::REG_RESP0)?;
        self.host.trace(
            Note::Response {
                index: cmd.index,
                response: r0,
            }
            .into(),
        );
        if cmd.response == ResponseKind::Long {
            Ok([
                r0,
                self.read(regs::REG_RESP1)?,
                self.read(regs::REG_RESP2)?,
                self.read(regs::REG_RESP3)?,
            ])
        } else {
            Ok([r0, 0, 0, 0])
        }
    }

    /// Move one data-port block into `block`. The port is a word wide: a
    /// final partial word carries the block's last bytes in its low bytes.
    ///
    /// # Errors
    ///
    /// As [`Self::wait_interrupt`].
    pub fn read_block_pio(&mut self, block: &mut [u8]) -> Result<(), DriverError> {
        self.wait_interrupt(regs::INT_READ_RDY)?;
        self.await_crossing();
        let (words, tail) = block.as_chunks_mut::<4>();
        for word in words {
            *word = self.host.read32(regs::REG_DATA)?.to_le_bytes();
        }
        if !tail.is_empty() {
            let last = self.host.read32(regs::REG_DATA)?.to_le_bytes();
            tail.copy_from_slice(&last[..tail.len()]);
        }
        Ok(())
    }

    /// Move one block from `block` into the data port, a final partial word
    /// padded with zeroes the controller does not send.
    ///
    /// # Errors
    ///
    /// As [`Self::wait_interrupt`].
    pub fn write_block_pio(&mut self, block: &[u8]) -> Result<(), DriverError> {
        self.wait_interrupt(regs::INT_WRITE_RDY)?;
        self.await_crossing();
        let (words, tail) = block.as_chunks::<4>();
        for word in words {
            self.host
                .write32(regs::REG_DATA, u32::from_le_bytes(*word))?;
        }
        if !tail.is_empty() {
            let mut last = [0u8; 4];
            last[..tail.len()].copy_from_slice(tail);
            self.host
                .write32(regs::REG_DATA, u32::from_le_bytes(last))?;
        }
        Ok(())
    }

    /// Reset the whole controller and read what it can do.
    ///
    /// # Errors
    ///
    /// The register's refusal, or the reset that never completed.
    pub fn reset_controller(&mut self) -> Result<HostCaps, DriverError> {
        self.write(regs::REG_CONTROL1, regs::CONTROL1_SRST_HC)?;
        self.wait_clear(regs::REG_CONTROL1, regs::CONTROL1_SRST_HC)?;
        // The SD clock stands until it is started for identification.
        self.crossing_us = Self::crossing(self.quirks, IDENT_CLOCK_HZ);
        self.signals = 0;
        self.dma_in_flight = false;
        let version = self.read(regs::REG_SLOTISR_VER)?;
        let (caps, caps1, max_current) = match self.quirks.capabilities {
            Some(stated) => (stated.word(), 0, 0),
            None => (
                self.read(regs::REG_CAPABILITIES)?,
                self.read(regs::REG_CAPABILITIES_1)?,
                self.read(regs::REG_MAX_CURRENT)?,
            ),
        };
        self.host.trace(
            Note::Controller {
                version,
                caps,
                caps1,
                max_current,
            }
            .into(),
        );
        Ok(HostCaps::decode(version, caps, caps1, max_current))
    }

    /// Power the bus at 3.3 V, start the identification clock, arm the
    /// interrupt sources the engine parks on, and let the clock run before
    /// the first command.
    ///
    /// The controller reset clears SD Bus Power, and the register block gates
    /// every command on it, so it is set before anything is issued.
    ///
    /// # Errors
    ///
    /// As [`Self::set_sd_clock`].
    pub fn power_up(&mut self, clock: BaseClock) -> Result<(), DriverError> {
        self.write(
            regs::REG_CONTROL0,
            regs::CONTROL0_BUS_VOLTAGE_3V3 | regs::CONTROL0_BUS_POWER,
        )?;
        self.set_sd_clock(clock, IDENT_CLOCK_HZ)?;
        self.write(regs::REG_IRPT_MASK, regs::INT_STATUS_ENABLE)?;
        self.set_signal_enables(regs::INT_SIGNAL_ENABLE)?;
        self.host.delay_us(CLOCK_SETTLE_US);
        Ok(())
    }

    /// Stop or start the SD clock, leaving the divider as it is.
    ///
    /// # Errors
    ///
    /// The register's refusal.
    pub fn sd_clock_enable(&mut self, on: bool) -> Result<(), DriverError> {
        let control1 = self.read(regs::REG_CONTROL1)?;
        let control1 = if on {
            control1 | regs::CONTROL1_CLK_EN
        } else {
            control1 & !regs::CONTROL1_CLK_EN
        };
        self.write(regs::REG_CONTROL1, control1)
    }

    /// Run the SD clock at the fastest rate not above `target_hz` divided from
    /// `clock`, by the clock-change sequence: stop the clock, program the
    /// divider, wait for the internal clock to settle, start it again.
    ///
    /// # Errors
    ///
    /// [`DriverError::Unsupported`] when no divider reaches the rate, the
    /// register's refusal, or a clock that never settles.
    pub fn set_sd_clock(&mut self, clock: BaseClock, target_hz: u32) -> Result<u32, DriverError> {
        let divided =
            caps::sd_clock(clock.hz, target_hz, clock.divided).ok_or(DriverError::Unsupported)?;
        self.stop_clocks()?;
        self.run_sd_clock(divided, target_hz)
    }

    /// Stop the SD clock and the internal clock, as a change of divider or
    /// timing begins.
    fn stop_clocks(&mut self) -> Result<(), DriverError> {
        self.write(regs::REG_CONTROL1, 0)
    }

    /// Program `divided`, wait for the internal clock to settle on it, and
    /// start the SD clock, returning its rate.
    fn run_sd_clock(&mut self, divided: caps::SdClock, target_hz: u32) -> Result<u32, DriverError> {
        let control1 = divided.select
            | (DATA_TIMEOUT_VALUE << regs::CONTROL1_TIMEOUT_SHIFT)
            | regs::CONTROL1_CLK_INTLEN;
        // Until the new clock runs, a write crosses at the slower of the two.
        let crossing = Self::crossing(self.quirks, divided.hz);
        self.crossing_us = self.crossing_us.max(crossing);
        self.write(regs::REG_CONTROL1, control1)?;
        self.wait_set(regs::REG_CONTROL1, regs::CONTROL1_CLK_STABLE)?;
        self.write(regs::REG_CONTROL1, control1 | regs::CONTROL1_CLK_EN)?;
        self.crossing_us = crossing;
        self.host.trace(
            Note::Clock {
                target_hz,
                select: divided.select,
                hz: divided.hz,
            }
            .into(),
        );
        Ok(divided.hz)
    }

    /// Give the controller its High Speed output timing or not, and the UHS
    /// mode `uhs_select` where it has the v3.00 select, then run the SD clock
    /// at `target_hz`, returning the rate. A controller whose quirks keep the
    /// High Speed enable clear runs the timing without it.
    ///
    /// The mode select changes only with the clocks stopped, which then
    /// restart on the new divider.
    ///
    /// # Errors
    ///
    /// As [`Self::set_sd_clock`].
    pub fn set_timing(
        &mut self,
        clock: BaseClock,
        high_speed: bool,
        uhs_select: u32,
        target_hz: u32,
    ) -> Result<u32, DriverError> {
        let divided =
            caps::sd_clock(clock.hz, target_hz, clock.divided).ok_or(DriverError::Unsupported)?;
        self.stop_clocks()?;
        let control0 = self.read(regs::REG_CONTROL0)? & !regs::CONTROL0_HIGH_SPEED;
        let timing = if high_speed && !self.quirks.clear_high_speed_enable {
            regs::CONTROL0_HIGH_SPEED
        } else {
            0
        };
        self.write(regs::REG_CONTROL0, control0 | timing)?;
        if clock.divided {
            let control2 = self.read(regs::REG_CONTROL2)? & !regs::CONTROL2_UHS_MODE_MASK;
            self.write(
                regs::REG_CONTROL2,
                control2 | (uhs_select << regs::CONTROL2_UHS_MODE_SHIFT),
            )?;
        }
        self.run_sd_clock(divided, target_hz)
    }

    /// Put the controller's side of the bus on four data lines; the card is
    /// told by its own protocol.
    ///
    /// # Errors
    ///
    /// The register's refusal.
    pub fn set_bus_width_4bit(&mut self) -> Result<(), DriverError> {
        let control0 = self.read(regs::REG_CONTROL0)?;
        self.write(
            regs::REG_CONTROL0,
            control0 | regs::CONTROL0_DATA_WIDTH_4BIT,
        )
    }

    /// Select ADMA2, or no DMA.
    ///
    /// # Errors
    ///
    /// The register's refusal.
    pub fn select_adma2(&mut self, adma2: bool) -> Result<(), DriverError> {
        let control0 = self.read(regs::REG_CONTROL0)? & !regs::CONTROL0_DMA_SELECT_MASK;
        let select = if adma2 {
            regs::CONTROL0_DMA_SELECT_ADMA2
        } else {
            0
        };
        self.write(regs::REG_CONTROL0, control0 | select)
    }

    /// The DMA staging, to fill before a transfer or read after one.
    ///
    /// # Errors
    ///
    /// [`DriverError::DeviceFault`] for a host with no staging, or staging a
    /// transfer the controller may still be moving holds
    /// ([`FaultReport::StagingWithheld`]).
    pub fn staging(&mut self) -> Result<DmaRegion<'_>, DriverError> {
        if self.dma_in_flight {
            return self.fail(FaultReport::StagingWithheld, DriverError::DeviceFault);
        }
        self.host.dma_region().ok_or(DriverError::DeviceFault)
    }

    /// Describe the first `len` bytes of the staging to the controller and
    /// publish them, before the command that starts their transfer by ADMA2;
    /// [`Self::finish_dma`] completes it.
    ///
    /// # Errors
    ///
    /// As [`Self::staging`]; [`DriverError::DeviceFault`] for staging shorter
    /// than `len` or that the 32-bit descriptors cannot describe; the
    /// register's refusal.
    pub fn start_dma(&mut self, len: usize) -> Result<(), DriverError> {
        let region = self.staging()?;
        if len > region.data.len() {
            return Err(DriverError::DeviceFault);
        }
        let data = u32::try_from(region.data_device).map_err(|_| DriverError::DeviceFault)?;
        let table = u32::try_from(region.table_device).map_err(|_| DriverError::DeviceFault)?;
        let used = adma::encode_table(data, len, region.table).ok_or(DriverError::DeviceFault)?;
        self.host.sync_dma(DmaArea::Table, 0, used);
        self.host.sync_dma(DmaArea::Data, 0, len);
        // The staged descriptors and data are published before the doorbell.
        dma_wmb();
        self.write(regs::REG_ADMA_ADDR, table)
    }

    /// Wait for the ADMA2 transfer of `len` bytes under way to complete,
    /// then, for a `read`, order the CPU's reads of what the controller
    /// wrote after it.
    ///
    /// # Errors
    ///
    /// As [`Self::wait_interrupt`]: the transfer is then taken to be under
    /// way until [`Self::reset_lines`] confirms the controller has stopped.
    pub fn finish_dma(&mut self, len: usize, read: bool) -> Result<(), DriverError> {
        self.wait_interrupt(regs::INT_DATA_DONE)?;
        self.dma_in_flight = false;
        if read {
            dma_rmb();
            self.host.sync_dma(DmaArea::Data, 0, len);
        }
        Ok(())
    }

    /// Reset the command and data lines; the data-line reset also halts the
    /// DMA engine, so until one confirms, the staging of a DMA transfer that
    /// did not complete is withheld.
    ///
    /// # Errors
    ///
    /// The register's refusal, or a reset that never completed.
    pub fn reset_lines(&mut self) -> Result<(), DriverError> {
        let reset = self.reset_command_and_data();
        if reset.is_ok() {
            self.dma_in_flight = false;
        }
        reset
    }

    fn reset_command_and_data(&mut self) -> Result<(), DriverError> {
        let lines = regs::CONTROL1_SRST_CMD | regs::CONTROL1_SRST_DATA;
        let control1 = self.read(regs::REG_CONTROL1)?;
        self.write(regs::REG_CONTROL1, control1 | lines)?;
        self.wait_clear(regs::REG_CONTROL1, lines)
    }

    /// The interrupt sources signalled on the controller's line.
    #[must_use]
    pub const fn signal_enables(&self) -> u32 {
        self.signals
    }

    /// Signal `enables` on the controller's line.
    ///
    /// # Errors
    ///
    /// The register's refusal.
    pub fn set_signal_enables(&mut self, enables: u32) -> Result<(), DriverError> {
        self.write(regs::REG_IRPT_EN, enables)?;
        self.signals = enables;
        Ok(())
    }

    /// Signal the card's interrupt on the controller's line until it next
    /// fires.
    ///
    /// # Errors
    ///
    /// The register's refusal.
    pub fn arm_card_interrupt(&mut self) -> Result<(), DriverError> {
        self.write(
            regs::REG_IRPT_MASK,
            regs::INT_STATUS_ENABLE | regs::INT_CARD,
        )?;
        self.set_signal_enables(self.signals | regs::INT_CARD)
    }

    /// Stop signalling the card's interrupt, and clear the status the
    /// controller latched of it: it would fire again as soon as it was armed,
    /// serviced or not.
    fn mask_card_interrupt(&mut self) -> Result<(), DriverError> {
        self.set_signal_enables(self.signals & !regs::INT_CARD)?;
        self.write(regs::REG_IRPT_MASK, regs::INT_STATUS_ENABLE)
    }

    /// Stop signalling the card's interrupt and forget one latched but not
    /// taken, as a card is left for the next driver.
    ///
    /// # Errors
    ///
    /// The register's refusal.
    pub fn disarm_card_interrupt(&mut self) -> Result<(), DriverError> {
        self.card_raised = false;
        self.mask_card_interrupt()
    }

    /// Whether the card's interrupt has fired since it was armed, reading the
    /// controller's status for it; taken, it stays masked until armed again.
    ///
    /// Called with no exchange in flight, when the controller's line fires
    /// between them: any other status it holds then is stale, and is cleared
    /// so it cannot hold the line.
    ///
    /// # Errors
    ///
    /// The register's refusal.
    pub fn take_card_interrupt(&mut self) -> Result<bool, DriverError> {
        let status = self.read(regs::REG_INTERRUPT)?;
        self.latch_card_interrupt(status)?;
        let stale = status & !regs::INT_CARD;
        if stale != 0 {
            self.write(regs::REG_INTERRUPT, stale)?;
        }
        Ok(core::mem::take(&mut self.card_raised))
    }

    /// Mask the card's interrupt and note it when `status` shows it asserted
    /// while armed: the card asserts it until it is serviced, so left signalled
    /// it would hold the line.
    fn latch_card_interrupt(&mut self, status: u32) -> Result<(), DriverError> {
        if status & regs::INT_CARD == 0 || self.signals & regs::INT_CARD == 0 {
            return Ok(());
        }
        self.mask_card_interrupt()?;
        self.card_raised = true;
        Ok(())
    }

    /// No request is outstanding: turn the controller's interrupt sources off,
    /// so it raises nothing, then tell the host, whose shared line holds up no
    /// other device's interrupt meanwhile.
    ///
    /// # Errors
    ///
    /// The register's refusal, with the host told nothing.
    pub fn idle(&mut self) -> Result<(), DriverError> {
        self.write(regs::REG_IRPT_EN, 0)?;
        self.host.idle();
        Ok(())
    }

    /// A request is about to start: tell the host, clear what latched while
    /// the sources were off, and turn them back on.
    ///
    /// # Errors
    ///
    /// The register's refusal.
    pub fn active(&mut self) -> Result<(), DriverError> {
        self.host.active();
        self.write(regs::REG_INTERRUPT, regs::INT_ALL)?;
        self.write(regs::REG_IRPT_EN, self.signals)
    }

    /// Write back the signal enables the kernel silenced.
    ///
    /// # Errors
    ///
    /// The register's refusal.
    pub fn restore_signal_enables(&mut self) -> Result<(), DriverError> {
        self.write(regs::REG_IRPT_EN, self.signals)?;
        self.host.trace(
            Note::Restored {
                enables: self.signals,
            }
            .into(),
        );
        Ok(())
    }
}

impl<H: SdhciHost> Drop for Engine<H> {
    /// Staging the controller may still be moving is never handed back.
    fn drop(&mut self) {
        if self.dma_in_flight {
            self.host.withhold_dma();
        }
    }
}
