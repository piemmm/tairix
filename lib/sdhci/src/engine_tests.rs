//! The engine against a register-level model of a controller.

extern crate std;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::vec::Vec;

use tairix_abi::{DriverError, RegisterBlock};

use crate::caps::{Quirks, StatedCaps};
use crate::command::{Command, ResponseKind};
use crate::engine::{BaseClock, Engine, FaultReport};
use crate::host::{DmaRegion, Note, SdhciHost, WaitEnd, Woke};
use crate::regs;

const BUDGET: u32 = 16;

/// The longest one interrupt wait may take, in microseconds.
const WAIT_US: u64 = 1_000;

/// A controller whose interrupt status each park raises from a script, which
/// completes a command at once when told to, and whose resets clear at once
/// unless one is held.
#[derive(Default)]
struct Model {
    regs: RefCell<Vec<u32>>,
    writes: RefCell<Vec<(usize, u32)>>,
    parks: RefCell<Vec<(Woke, u32)>>,
    data: RefCell<Vec<u32>>,
    notes: RefCell<Vec<Note>>,
    complete_at_once: bool,
    response: u32,
    hold_reset: bool,
    serviced: RefCell<u32>,
    /// DMA staging, when the host grants it.
    staging: Option<(Vec<u8>, Vec<u8>)>,
    withheld: Rc<Cell<u32>>,
    /// The clock, in microseconds, and how far each park and each reading of
    /// it move it.
    clock_us: Cell<u64>,
    park_us: u64,
    read_us: u64,
    /// When each register but the data port was reached, and whether to write.
    reached: RefCell<Vec<(u64, bool)>>,
    /// The budget each park was given.
    budgets: RefCell<Vec<u64>>,
}

impl Model {
    fn new() -> Self {
        Self {
            regs: RefCell::new(std::vec![0; regs::REGS_LEN_BYTES / 4]),
            complete_at_once: true,
            response: 0x1234_5678,
            ..Self::default()
        }
    }

    fn reg(&self, offset: usize) -> u32 {
        self.regs.borrow()[offset / 4]
    }

    fn raise(&self, bits: u32) {
        self.regs.borrow_mut()[regs::REG_INTERRUPT / 4] |= bits;
    }

    fn reach(&self, offset: usize, write: bool) {
        if offset != regs::REG_DATA {
            self.reached.borrow_mut().push((self.clock_us.get(), write));
        }
    }

    /// The least time any register was reached after a write of one, since
    /// last asked.
    fn closest_us(&self) -> Option<u64> {
        let reached = self.reached.take();
        reached
            .windows(2)
            .filter(|pair| pair[0].1)
            .map(|pair| pair[1].0 - pair[0].0)
            .min()
    }
}

impl RegisterBlock for Model {
    fn read32(&self, offset: usize) -> Result<u32, DriverError> {
        self.reach(offset, false);
        Ok(match offset {
            regs::REG_RESP0 => self.response,
            regs::REG_DATA => self.data.borrow_mut().remove(0),
            _ => self.reg(offset),
        })
    }

    fn write32(&self, offset: usize, value: u32) -> Result<(), DriverError> {
        self.reach(offset, true);
        self.writes.borrow_mut().push((offset, value));
        let mut regs = self.regs.borrow_mut();
        match offset {
            // Write-one-to-clear, but for the card's bit, which only the card clears.
            regs::REG_INTERRUPT => regs[offset / 4] &= !(value & !regs::INT_CARD),
            regs::REG_CMDTM => {
                regs[offset / 4] = value;
                if self.complete_at_once {
                    regs[regs::REG_INTERRUPT / 4] |= regs::INT_CMD_DONE;
                }
            }
            regs::REG_CONTROL1 => {
                let resets =
                    regs::CONTROL1_SRST_HC | regs::CONTROL1_SRST_CMD | regs::CONTROL1_SRST_DATA;
                let mut value = if self.hold_reset {
                    value
                } else {
                    value & !resets
                };
                if value & regs::CONTROL1_CLK_INTLEN != 0 {
                    value |= regs::CONTROL1_CLK_STABLE;
                }
                regs[offset / 4] = value;
            }
            _ => regs[offset / 4] = value,
        }
        Ok(())
    }

    fn block_len(&self) -> usize {
        regs::REGS_LEN_BYTES
    }
}

impl SdhciHost for Model {
    type Record = Note;

    fn await_irq(&mut self, budget_ns: u64) -> Woke {
        self.budgets.borrow_mut().push(budget_ns);
        self.clock_us.set(self.clock_us.get() + self.park_us);
        let mut parks = self.parks.borrow_mut();
        if parks.is_empty() {
            return Woke::TimedOut;
        }
        let (woke, raised) = parks.remove(0);
        drop(parks);
        self.raise(raised);
        woke
    }

    fn serviced(&mut self) {
        *self.serviced.borrow_mut() += 1;
    }

    fn now_us(&mut self) -> u64 {
        let now = self.clock_us.get();
        self.clock_us.set(now + self.read_us);
        now
    }

    fn delay_us(&mut self, _us: u32) {}

    fn dma_region(&mut self) -> Option<DmaRegion<'_>> {
        let (data, table) = self.staging.as_mut()?;
        Some(DmaRegion {
            data,
            data_device: 0x1000_0000,
            table,
            table_device: 0x2000_0000,
        })
    }

    fn withhold_dma(&mut self) {
        self.withheld.set(self.withheld.get() + 1);
    }

    fn trace(&mut self, record: Note) {
        self.notes.borrow_mut().push(record);
    }
}

const IO_RW_DIRECT: Command = Command::new(52, ResponseKind::Short);

#[test]
fn a_command_goes_out_whole_and_is_answered_with_its_response() {
    let mut engine = Engine::new(Model::new(), BUDGET, WAIT_US, Quirks::default());
    let response = engine.issue(IO_RW_DIRECT, 0x8000_0000, 0).unwrap();
    assert_eq!(response, [0x1234_5678, 0, 0, 0]);
    let host = engine.host();
    let writes = host.writes.borrow();
    let cmdtm: Vec<_> = writes
        .iter()
        .filter(|(o, _)| *o == regs::REG_CMDTM)
        .collect();
    assert_eq!(cmdtm, [&(regs::REG_CMDTM, IO_RW_DIRECT.cmd_word())]);
    assert!(writes.contains(&(regs::REG_ARG1, 0x8000_0000)));
    assert_eq!(
        *host.notes.borrow(),
        [
            Note::Command {
                index: 52,
                arg: 0x8000_0000
            },
            Note::Response {
                index: 52,
                response: 0x1234_5678
            }
        ]
    );
    assert_eq!(
        host.reg(regs::REG_INTERRUPT) & regs::INT_CMD_DONE,
        0,
        "taken"
    );
    assert_eq!(*host.serviced.borrow(), 1);
}

#[test]
fn an_error_status_fails_the_step_by_its_class_and_says_where() {
    let mut model = Model::new();
    model.complete_at_once = false;
    model.parks = RefCell::new(std::vec![(
        Woke::Fired,
        regs::INT_ERROR | regs::INT_CMD_TIMEOUT
    )]);
    let mut engine = Engine::new(model, BUDGET, WAIT_US, Quirks::default());
    assert_eq!(engine.issue(IO_RW_DIRECT, 0, 0), Err(DriverError::TimedOut));
    let fault = engine.take_fault().unwrap();
    assert_eq!(fault.command, 52);
    assert!(matches!(
        fault.report,
        FaultReport::Wait {
            register: regs::REG_INTERRUPT,
            end: WaitEnd::Error,
            ..
        }
    ));
    assert_eq!(
        crate::engine::error_class(regs::INT_DATA_CRC),
        DriverError::TransferCorrupted
    );
}

#[test]
fn a_controller_that_never_answers_fails_silent_and_one_that_chatters_at_its_time() {
    let mut model = Model::new();
    model.complete_at_once = false;
    let mut engine = Engine::new(model, BUDGET, WAIT_US, Quirks::default());
    assert_eq!(engine.issue(IO_RW_DIRECT, 0, 0), Err(DriverError::TimedOut));
    assert!(matches!(
        engine.take_fault().unwrap().report,
        FaultReport::Wait {
            end: WaitEnd::Silent,
            ..
        }
    ));

    // Regression: a line woken again and again for another device was waited
    // on wake after wake, each wait a full park, bounded only by the poll
    // budget; the wait now ends at its time.
    let mut model = Model::new();
    model.complete_at_once = false;
    model.park_us = WAIT_US / 4;
    model.parks = RefCell::new((0..BUDGET).map(|_| (Woke::Fired, 0)).collect());
    let mut engine = Engine::new(model, BUDGET, WAIT_US, Quirks::default());
    assert_eq!(
        engine.issue(IO_RW_DIRECT, 0, 0),
        Err(DriverError::DeviceFault)
    );
    assert!(matches!(
        engine.take_fault().unwrap().report,
        FaultReport::Wait {
            end: WaitEnd::Budget,
            ..
        }
    ));
    let budgets = engine.host().budgets.borrow().clone();
    assert_eq!(budgets.len(), 4, "four parks fill the wait's time");
    assert_eq!(budgets[0], WAIT_US * 1_000);
    assert!(
        budgets.windows(2).all(|pair| pair[1] < pair[0]),
        "each park waits only what is left: {budgets:?}"
    );
}

#[test]
fn a_silence_is_undone_and_the_wait_goes_on() {
    let mut model = Model::new();
    model.complete_at_once = false;
    model.parks = RefCell::new(std::vec![
        (Woke::Silenced, 0),
        (Woke::Fired, regs::INT_CMD_DONE)
    ]);
    let mut engine = Engine::new(model, BUDGET, WAIT_US, Quirks::default());
    engine.set_signal_enables(regs::INT_SIGNAL_ENABLE).unwrap();
    // What the kernel's quiesce wrote.
    engine.host().write32(regs::REG_IRPT_EN, 0).unwrap();
    assert!(engine.issue(IO_RW_DIRECT, 0, 0).is_ok());
    let host = engine.host();
    assert_eq!(host.reg(regs::REG_IRPT_EN), regs::INT_SIGNAL_ENABLE);
    assert!(host.notes.borrow().contains(&Note::Restored {
        enables: regs::INT_SIGNAL_ENABLE
    }));
}

#[test]
fn the_data_port_moves_whole_words_little_endian() {
    let model = Model::new();
    model.raise(regs::INT_READ_RDY);
    *model.data.borrow_mut() = std::vec![0x0403_0201, 0x0807_0605];
    let mut engine = Engine::new(model, BUDGET, WAIT_US, Quirks::default());
    let mut block = [0u8; 8];
    engine.read_block_pio(&mut block).unwrap();
    assert_eq!(block, [1, 2, 3, 4, 5, 6, 7, 8]);

    engine.host().raise(regs::INT_WRITE_RDY);
    engine.write_block_pio(&[8, 7, 6, 5]).unwrap();
    assert!(engine
        .host()
        .writes
        .borrow()
        .contains(&(regs::REG_DATA, 0x0506_0708)));
}

#[test]
fn a_final_partial_word_carries_the_last_bytes() {
    let model = Model::new();
    model.raise(regs::INT_READ_RDY);
    *model.data.borrow_mut() = std::vec![0x0403_0201, 0xFFFF_0605];
    let mut engine = Engine::new(model, BUDGET, WAIT_US, Quirks::default());
    let mut block = [0u8; 6];
    engine.read_block_pio(&mut block).unwrap();
    assert_eq!(block, [1, 2, 3, 4, 5, 6]);
    assert!(engine.host().data.borrow().is_empty(), "two words read");

    engine.host().raise(regs::INT_WRITE_RDY);
    engine.write_block_pio(&[1, 2, 3, 4, 5]).unwrap();
    let writes = engine.host().writes.borrow();
    let data: Vec<u32> = writes
        .iter()
        .filter(|(offset, _)| *offset == regs::REG_DATA)
        .map(|(_, value)| *value)
        .collect();
    assert_eq!(data, [0x0403_0201, 0x0000_0005], "zero-padded");
}

#[test]
fn a_reset_that_never_completes_fails_on_its_budget() {
    let mut model = Model::new();
    model.hold_reset = true;
    let mut engine = Engine::new(model, BUDGET, WAIT_US, Quirks::default());
    assert_eq!(engine.reset_lines(), Err(DriverError::DeviceFault));
    assert!(matches!(
        engine.take_fault().unwrap().report,
        FaultReport::Wait {
            register: regs::REG_CONTROL1,
            end: WaitEnd::Budget,
            ..
        }
    ));
}

#[test]
fn the_clock_is_stopped_divided_settled_and_started() {
    let mut engine = Engine::new(Model::new(), BUDGET, WAIT_US, Quirks::default());
    let base = BaseClock {
        hz: 100_000_000,
        divided: true,
    };
    let hz = engine.set_sd_clock(base, 400_000).unwrap();
    assert!(hz <= 400_000 && hz > 0);
    let control1 = engine.host().reg(regs::REG_CONTROL1);
    assert_eq!(control1 & regs::CONTROL1_CLK_EN, regs::CONTROL1_CLK_EN);
    assert_eq!(
        control1 & regs::CONTROL1_CLK_STABLE,
        regs::CONTROL1_CLK_STABLE
    );
    assert_eq!(
        engine.set_sd_clock(
            BaseClock {
                hz: 0,
                divided: true
            },
            400_000
        ),
        Err(DriverError::Unsupported)
    );
}

/// The capability word a controller with every capability this crate reads
/// would claim.
const CLAIMS_EVERYTHING: u32 = 1 << 21 | 1 << 19 | 2 << 16 | 50 << 8;

#[test]
fn stated_capabilities_stand_in_for_registers_that_misstate_them() {
    let model = Model::new();
    model.regs.borrow_mut()[regs::REG_CAPABILITIES / 4] = CLAIMS_EVERYTHING;
    let quirks = Quirks {
        capabilities: Some(StatedCaps {
            max_block_len: 1024,
            high_speed: true,
            adma2: false,
        }),
        ..Quirks::default()
    };
    let caps = Engine::new(model, BUDGET, WAIT_US, quirks)
        .reset_controller()
        .unwrap();
    assert!(caps.high_speed());
    assert!(!caps.adma2(), "the register's claim is not taken");
    assert_eq!(caps.max_block_len(), 1024);
    assert_eq!(caps.base_clock_hz(), None, "the clock comes from the link");

    let model = Model::new();
    model.regs.borrow_mut()[regs::REG_CAPABILITIES / 4] = CLAIMS_EVERYTHING;
    let caps = Engine::new(model, BUDGET, WAIT_US, Quirks::default())
        .reset_controller()
        .unwrap();
    assert!(caps.adma2() && caps.max_block_len() == 2048);
}

/// Regression: a timing change stopped the SD clock, then stopped it again
/// to program the divider, each time reading the register back.
#[test]
fn a_timing_change_stops_the_clocks_once_and_minds_the_high_speed_quirk() {
    let base = BaseClock {
        hz: 100_000_000,
        divided: true,
    };
    for (quirks, enabled) in [
        (Quirks::default(), regs::CONTROL0_HIGH_SPEED),
        (
            Quirks {
                clear_high_speed_enable: true,
                ..Quirks::default()
            },
            0,
        ),
    ] {
        let mut engine = Engine::new(Model::new(), BUDGET, WAIT_US, quirks);
        engine.host().writes.borrow_mut().clear();
        let hz = engine.set_timing(base, true, 0, 50_000_000).unwrap();
        assert_eq!(hz, 50_000_000);
        assert_eq!(
            engine.host().reg(regs::REG_CONTROL0) & regs::CONTROL0_HIGH_SPEED,
            enabled
        );
        let control1: Vec<u32> = engine
            .host()
            .writes
            .borrow()
            .iter()
            .filter(|(offset, _)| *offset == regs::REG_CONTROL1)
            .map(|(_, value)| *value)
            .collect();
        assert_eq!(control1.len(), 3, "stop, divide, start: {control1:x?}");
        assert_eq!(control1[0], 0);
        assert_eq!(control1[2] & regs::CONTROL1_CLK_EN, regs::CONTROL1_CLK_EN);
    }
}

const SPACED: Quirks = Quirks {
    capabilities: None,
    clear_high_speed_enable: false,
    spaced_writes: true,
};

/// Regression: a controller that loses a write reaching it within two SD
/// clock cycles of the last was written back to back.
#[test]
fn a_spaced_controller_is_reached_only_once_the_last_write_has_crossed() {
    let base = BaseClock {
        hz: 100_000_000,
        divided: true,
    };
    let model = || Model {
        read_us: 1,
        ..Model::new()
    };
    // A reading may be a whole microsecond old, and each moves this clock by
    // one, so a crossing of so many takes two more.
    let crossing = |us: u64| Some(us + 2);
    let mut engine = Engine::new(model(), BUDGET, WAIT_US, SPACED);
    engine.reset_controller().unwrap();
    engine.power_up(base).unwrap();
    engine.issue(IO_RW_DIRECT, 0, 0).unwrap();
    assert_eq!(engine.host().closest_us(), crossing(5), "at 400 kHz");

    engine.set_sd_clock(base, 25_000_000).unwrap();
    assert_eq!(
        engine.host().closest_us(),
        crossing(5),
        "as slow until the new clock runs"
    );
    engine.issue(IO_RW_DIRECT, 0, 0).unwrap();
    assert_eq!(engine.host().closest_us(), crossing(1), "80 ns, rounded up");

    engine.set_sd_clock(base, 400_000).unwrap();
    engine.host().reached.take();
    engine.issue(IO_RW_DIRECT, 0, 0).unwrap();
    assert_eq!(engine.host().closest_us(), crossing(5), "slow again");

    let mut engine = Engine::new(model(), BUDGET, WAIT_US, Quirks::default());
    engine.set_sd_clock(base, 25_000_000).unwrap();
    assert_eq!(
        engine.host().clock_us.get(),
        0,
        "no other controller waits, or reads the clock to"
    );
}

#[test]
fn a_crossing_is_bounded_when_the_clock_stands_still() {
    let mut engine = Engine::new(Model::new(), BUDGET, WAIT_US, SPACED);
    assert!(engine.issue(IO_RW_DIRECT, 0, 0).is_ok());
}

#[test]
fn powering_up_arms_the_interrupts_it_parks_on() {
    let mut engine = Engine::new(Model::new(), BUDGET, WAIT_US, Quirks::default());
    let base = BaseClock {
        hz: 100_000_000,
        divided: true,
    };
    engine.power_up(base).unwrap();
    let host = engine.host();
    assert_eq!(host.reg(regs::REG_IRPT_EN), regs::INT_SIGNAL_ENABLE);
    assert_eq!(engine.signal_enables(), regs::INT_SIGNAL_ENABLE);
    assert_eq!(
        host.reg(regs::REG_IRPT_MASK),
        !regs::INT_CARD,
        "every status but the card's, which nothing has armed"
    );
    assert_eq!(
        host.reg(regs::REG_CONTROL0) & regs::CONTROL0_BUS_POWER,
        regs::CONTROL0_BUS_POWER
    );
}

/// Regression: only the signal of the card's interrupt was turned off, so the
/// status the controller had latched fired again as soon as it was armed.
#[test]
fn masking_the_card_interrupt_clears_what_the_controller_latched() {
    let mut engine = Engine::new(Model::new(), BUDGET, WAIT_US, Quirks::default());
    engine.set_signal_enables(regs::INT_SIGNAL_ENABLE).unwrap();
    let latches =
        |engine: &Engine<Model>| engine.host().reg(regs::REG_IRPT_MASK) & regs::INT_CARD != 0;
    engine.arm_card_interrupt().unwrap();
    assert!(latches(&engine));
    engine.host().raise(regs::INT_CARD);
    assert!(engine.take_card_interrupt().unwrap());
    assert!(!latches(&engine), "taken");
    engine.arm_card_interrupt().unwrap();
    assert!(latches(&engine));
    engine.disarm_card_interrupt().unwrap();
    assert!(!latches(&engine), "disarmed");
}

#[test]
fn a_card_interrupt_is_masked_and_held_until_armed_again() {
    let mut engine = Engine::new(Model::new(), BUDGET, WAIT_US, Quirks::default());
    engine.set_signal_enables(regs::INT_SIGNAL_ENABLE).unwrap();
    engine.host().raise(regs::INT_CARD);
    assert!(
        !engine.take_card_interrupt().unwrap(),
        "not armed, not taken"
    );
    engine.arm_card_interrupt().unwrap();
    assert_eq!(
        engine.host().reg(regs::REG_IRPT_EN),
        regs::INT_SIGNAL_ENABLE | regs::INT_CARD
    );
    // Seen during a command's wait, it is masked so it cannot hold the line.
    assert!(engine.issue(IO_RW_DIRECT, 0, 0).is_ok());
    assert_eq!(
        engine.host().reg(regs::REG_IRPT_EN),
        regs::INT_SIGNAL_ENABLE
    );
    assert!(engine.take_card_interrupt().unwrap());
    assert!(!engine.take_card_interrupt().unwrap(), "taken once");
}

const IO_RW_EXTENDED: Command = Command::data(53, ResponseKind::Short);

/// A model granting `len` bytes of staging, its withholdings counted in
/// `withheld`.
fn staged(len: usize, withheld: &Rc<Cell<u32>>) -> Model {
    let mut model = Model::new();
    model.staging = Some((std::vec![0; len], std::vec![0; 64]));
    model.withheld = withheld.clone();
    model
}

#[test]
fn a_dma_transfer_the_reset_never_stops_withholds_the_staging() {
    let withheld = Rc::new(Cell::new(0));
    let mut engine = Engine::new(staged(512, &withheld), BUDGET, WAIT_US, Quirks::default());
    engine.start_dma(512).unwrap();
    engine.issue(IO_RW_EXTENDED, 0, regs::TM_DMA_EN).unwrap();
    assert_eq!(engine.finish_dma(512, true), Err(DriverError::TimedOut));
    engine.host_mut().hold_reset = true;
    assert!(engine.reset_lines().is_err());
    let _ = engine.take_fault();
    assert_eq!(engine.staging().err(), Some(DriverError::DeviceFault));
    assert_eq!(
        engine.take_fault().map(|fault| fault.report),
        Some(FaultReport::StagingWithheld)
    );
    assert_eq!(engine.start_dma(512), Err(DriverError::DeviceFault));
    drop(engine);
    assert_eq!(withheld.get(), 1, "never handed back to its pool");
}

#[test]
fn a_reset_that_confirms_returns_the_staging() {
    let withheld = Rc::new(Cell::new(0));
    let mut engine = Engine::new(staged(512, &withheld), BUDGET, WAIT_US, Quirks::default());
    engine.start_dma(512).unwrap();
    engine.issue(IO_RW_EXTENDED, 0, regs::TM_DMA_EN).unwrap();
    assert!(engine.finish_dma(512, true).is_err());
    engine.reset_lines().unwrap();
    assert!(engine.staging().is_ok());
    engine.start_dma(512).unwrap();
    engine.issue(IO_RW_EXTENDED, 0, regs::TM_DMA_EN).unwrap();
    engine.host_mut().raise(regs::INT_DATA_DONE);
    engine.finish_dma(512, true).unwrap();
    assert!(engine.staging().is_ok(), "a completed transfer frees it");
    drop(engine);
    assert_eq!(withheld.get(), 0);
}

#[test]
fn a_pio_failure_withholds_nothing() {
    let withheld = Rc::new(Cell::new(0));
    let mut engine = Engine::new(staged(512, &withheld), BUDGET, WAIT_US, Quirks::default());
    engine.issue(IO_RW_EXTENDED, 0, 0).unwrap();
    engine.host_mut().hold_reset = true;
    assert!(engine.reset_lines().is_err());
    assert!(engine.staging().is_ok());
    drop(engine);
    assert_eq!(withheld.get(), 0);
}

#[test]
fn a_transfer_longer_than_the_staging_is_refused() {
    let withheld = Rc::new(Cell::new(0));
    let mut engine = Engine::new(staged(512, &withheld), BUDGET, WAIT_US, Quirks::default());
    assert_eq!(engine.start_dma(513), Err(DriverError::DeviceFault));
    assert!(
        !engine
            .host()
            .writes
            .borrow()
            .iter()
            .any(|(offset, _)| *offset == regs::REG_ADMA_ADDR),
        "the controller is never pointed past the staging"
    );
}

#[test]
fn a_disarmed_card_interrupt_is_neither_signalled_nor_remembered() {
    let mut engine = Engine::new(Model::new(), BUDGET, WAIT_US, Quirks::default());
    engine.set_signal_enables(regs::INT_SIGNAL_ENABLE).unwrap();
    engine.arm_card_interrupt().unwrap();
    engine.host_mut().raise(regs::INT_CARD);
    let _ = engine.issue(IO_RW_DIRECT, 0, 0);
    engine.disarm_card_interrupt().unwrap();
    assert_eq!(engine.signal_enables() & regs::INT_CARD, 0);
    assert!(
        !engine.take_card_interrupt().unwrap(),
        "the latched one is forgotten"
    );
    engine.arm_card_interrupt().unwrap();
    engine.disarm_card_interrupt().unwrap();
    assert_eq!(
        engine.host().reg(regs::REG_IRPT_EN) & regs::INT_CARD,
        0,
        "nor left signalled when it never fired"
    );
}
