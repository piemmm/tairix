//! A register-level SDHCI controller with an SDIO card behind it, for the
//! host tests: the card's state machine, its registers and CIS, its data path
//! through the data port, and its interrupt; and the controller's own ways: a
//! register write lost for following the last too closely, a card interrupt
//! latched behind its status enable, and a command line a failed command holds.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::vec::Vec;

use tairix_abi::{DriverError, RegisterBlock};
use tairix_sdhci::host::{Note, SdhciHost, Woke};
use tairix_sdhci::regs;

/// The card's manufacturer and card codes.
pub const VENDOR: u16 = 0x02d0;
pub const DEVICE: u16 = 0xa9a6;
/// The relative address the card publishes.
pub const RCA: u32 = 0x0001_0000;
/// The clock the controller divides its SD clock from.
pub const BASE_HZ: u32 = 250_000_000;
/// The common CIS's address.
pub const CIS: u32 = 0x1000;
/// Each function's CIS address.
const FUNCTION_CIS: u32 = 0x1100;

/// What an access to a register or a reading of the clock takes: less than a
/// write's crossing at any speed, so neither passes for the wait it needs.
const STEP_NS: u64 = 10;

/// The card's state.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum State {
    Idle,
    Ready,
    Identified,
    Selected,
}

/// A transfer the data port is moving.
#[derive(Clone, Debug)]
struct Moving {
    function: u8,
    address: u32,
    increment: bool,
    write: bool,
    block: usize,
    blocks: usize,
    /// Bytes of the current block moved.
    done: usize,
    /// The words of the block being read out.
    words: Vec<u32>,
}

/// How the card or its controller misbehaves.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Fault {
    /// The card answers no `CMD5` at all.
    Absent,
    /// Function 2 never comes ready.
    StuckFunction,
    /// The command and data line resets never complete.
    HeldLineReset,
}

/// The controller and its card.
#[derive(Debug)]
pub struct CardModel {
    state: State,
    /// `CMD5` polls the card answers not ready before it is.
    pub power_up_polls: u32,
    /// How it misbehaves, if it does.
    pub fault: Option<Fault>,
    /// Rounds a function stays not ready after its enable.
    pub ready_after: u32,
    /// Each function's registers, the common ones as function 0.
    pub memory: BTreeMap<(u8, u32), u8>,
    /// Every command issued: index and argument.
    pub commands: Vec<(u8, u32)>,
    pub interrupt: u32,
    irpt_mask: u32,
    pub irpt_en: u32,
    /// The card's interrupt, latched until its status enable goes off.
    card_latched: bool,
    /// A failed command holds the command line until it is reset.
    line_held: bool,
    now_ns: u64,
    /// When the last register write arrived.
    written_ns: Option<u64>,
    /// The SD clock as it runs, or last ran.
    sd_hz: u32,
    /// Accesses that arrived before the last write had crossed to the SD
    /// clock, the writes among them lost.
    pub early: Vec<usize>,
    control0: u32,
    control1: u32,
    blksizecnt: u32,
    arg: u32,
    response: u32,
    moving: Option<Moving>,
    /// The card asserts its interrupt.
    pub card_asserts: bool,
    /// The next park answers this, once.
    pub next_wake: Option<Woke>,
    /// The command index whose response carries an R5 general error.
    pub error_on_index: Option<u8>,
    /// The next command of this index goes unanswered, once.
    pub miss_index: Option<u8>,
    /// A `CMD52` write of the common registers at this address is refused
    /// with an R5 general error, the register left as it was.
    pub refuse_write_at: Option<u32>,
    enable_rounds: u32,
    pub notes: Vec<Note>,
}

impl CardModel {
    fn new() -> Self {
        let mut card = Self {
            state: State::Idle,
            power_up_polls: 2,
            fault: None,
            ready_after: 1,
            memory: BTreeMap::new(),
            commands: Vec::new(),
            interrupt: 0,
            irpt_mask: 0,
            irpt_en: 0,
            card_latched: false,
            line_held: false,
            now_ns: 0,
            written_ns: None,
            sd_hz: 400_000,
            early: Vec::new(),
            control0: 0,
            control1: 0,
            blksizecnt: 0,
            arg: 0,
            response: 0,
            moving: None,
            card_asserts: false,
            next_wake: None,
            error_on_index: None,
            miss_index: None,
            refuse_write_at: None,
            enable_rounds: 0,
            notes: Vec::new(),
        };
        card.lay_out(true);
        card
    }

    /// The registers and CIS a two-function radio card states, the common
    /// CIS naming its manufacturer when `named`.
    fn lay_out(&mut self, named: bool) {
        // The bus speed register says High Speed is supported.
        self.set(0, 0x13, 0x01);
        self.put(0, 0x09, &CIS.to_le_bytes()[..3]);
        let mut common = Vec::new();
        if named {
            common.extend_from_slice(&[0x20, 0x04]);
            common.extend_from_slice(&VENDOR.to_le_bytes());
            common.extend_from_slice(&DEVICE.to_le_bytes());
        }
        common.extend_from_slice(&[0x22, 0x04, 0x00, 0x40, 0x00, 0x32, 0xFF]);
        self.put(0, CIS, &common);
        for function in 1..=2u8 {
            let cis = FUNCTION_CIS + u32::from(function) * 0x40;
            self.put(
                0,
                0x100 * u32::from(function) + 0x09,
                &cis.to_le_bytes()[..3],
            );
            let mut funce = [0u8; 17];
            funce[0] = 0x22;
            funce[1] = 14;
            funce[2] = 0x01;
            funce[14..16].copy_from_slice(&512u16.to_le_bytes());
            funce[16] = 0xFF;
            self.put(0, cis, &funce);
        }
    }

    /// The controller's host control register.
    pub fn control0(&self) -> u32 {
        self.control0
    }

    /// Lay out a card whose common CIS names no manufacturer.
    pub fn without_identity(&mut self) {
        self.memory.clear();
        self.lay_out(false);
    }

    pub fn set(&mut self, function: u8, address: u32, value: u8) {
        self.memory.insert((function, address), value);
    }

    /// Store `bytes` from `address` on.
    pub fn put(&mut self, function: u8, address: u32, bytes: &[u8]) {
        for (at, &byte) in (address..).zip(bytes) {
            self.set(function, at, byte);
        }
    }

    pub fn get(&self, function: u8, address: u32) -> u8 {
        self.memory.get(&(function, address)).copied().unwrap_or(0)
    }

    fn raise(&mut self, bits: u32) {
        self.interrupt |= bits & self.irpt_mask;
    }

    fn status(&mut self) -> u32 {
        self.card_latched |= self.card_asserts && self.irpt_mask & regs::INT_CARD != 0;
        self.interrupt | if self.card_latched { regs::INT_CARD } else { 0 }
    }

    /// Whether an access of `offset` arrives once the last register write has
    /// crossed: two cycles of the SD clock after it.
    fn arrives(&mut self, offset: usize) -> bool {
        self.now_ns += STEP_NS;
        let crossing = 2_000_000_000 / u64::from(self.sd_hz);
        let early = self
            .written_ns
            .is_some_and(|written| self.now_ns < written + crossing);
        if early {
            self.early.push(offset);
        }
        !early
    }

    /// Follow the SD clock `control1` runs.
    fn follow_clock(&mut self, control1: u32) {
        if control1 & regs::CONTROL1_CLK_EN != 0 {
            let divisor = (control1 >> 8) & 0xFF | (control1 >> 6 & 0b11) << 8;
            self.sd_hz = BASE_HZ / (2 * divisor).max(1);
        }
    }

    fn command(&mut self, cmdtm: u32) {
        let index = (cmdtm >> regs::CMD_INDEX_SHIFT) as u8 & 0x3F;
        let arg = self.arg;
        self.commands.push((index, arg));
        let missed = self.miss_index.take_if(|missed| *missed == index).is_some();
        let answered = match index {
            _ if missed || self.line_held => None,
            0 => {
                self.state = State::Idle;
                Some(0)
            }
            5 if self.fault == Some(Fault::Absent) => None,
            5 => {
                if arg != 0 && self.state == State::Idle {
                    if self.power_up_polls == 0 {
                        self.state = State::Ready;
                    } else {
                        self.power_up_polls -= 1;
                    }
                }
                let ready = if self.state == State::Ready {
                    1 << 31
                } else {
                    0
                };
                Some(ready | 2 << 28 | 0x00FF_8000)
            }
            3 if self.state == State::Ready => {
                self.state = State::Identified;
                Some(RCA)
            }
            7 if self.state == State::Identified && arg == RCA => {
                self.state = State::Selected;
                Some(0x0700)
            }
            52 if self.state == State::Selected => Some(self.direct(arg)),
            53 if self.state == State::Selected => Some(self.extended(arg)),
            _ => None,
        };
        if let Some(response) = answered {
            self.response = if self.error_on_index == Some(index) {
                response | 1 << 11
            } else {
                response
            };
            self.raise(regs::INT_CMD_DONE);
        } else {
            self.line_held = true;
            self.raise(regs::INT_ERROR | regs::INT_CMD_TIMEOUT);
        }
    }

    fn direct(&mut self, arg: u32) -> u32 {
        let function = ((arg >> 28) & 0b111) as u8;
        let address = (arg >> 9) & 0x1_FFFF;
        if arg & 1 << 31 != 0 {
            let value = (arg & 0xFF) as u8;
            if function == 0 && self.refuse_write_at == Some(address) {
                return 0x1000 | 1 << 11;
            }
            if function == 0 && address == 0x06 && value & 0x08 != 0 {
                self.state = State::Idle;
                return 0;
            }
            self.set(function, address, value);
            if function == 0 && address == 0x02 {
                self.enable_rounds = 0;
            }
        }
        let value = if function == 0 && address == 0x03 {
            self.io_ready()
        } else {
            self.get(function, address)
        };
        0x1000 | u32::from(value)
    }

    /// The functions ready: each enabled one once its rounds have passed.
    fn io_ready(&mut self) -> u8 {
        self.enable_rounds += 1;
        let mut enabled = self.get(0, 0x02);
        if self.fault == Some(Fault::StuckFunction) {
            enabled &= !(1 << 2);
        }
        if self.enable_rounds > self.ready_after {
            enabled
        } else {
            0
        }
    }

    fn extended(&mut self, arg: u32) -> u32 {
        let function = ((arg >> 28) & 0b111) as u8;
        let blocks_mode = arg & 1 << 27 != 0;
        let count = (arg & 0x1FF) as usize;
        let block = (self.blksizecnt & 0xFFF) as usize;
        let moving = Moving {
            function,
            address: (arg >> 9) & 0x1_FFFF,
            increment: arg & 1 << 26 != 0,
            write: arg & 1 << 31 != 0,
            block,
            blocks: if blocks_mode { count } else { 1 },
            done: 0,
            words: Vec::new(),
        };
        self.moving = Some(moving);
        self.next_block();
        0x1000
    }

    fn store(&mut self, moving: &mut Moving, byte: u8) {
        self.set(moving.function, moving.address, byte);
        if moving.increment {
            moving.address += 1;
        }
    }

    fn load(&mut self, moving: &mut Moving) -> u8 {
        let byte = self.get(moving.function, moving.address);
        if moving.increment {
            moving.address += 1;
        }
        byte
    }

    /// Ready the data port for the next block, or finish.
    fn next_block(&mut self) {
        let Some(mut moving) = self.moving.take() else {
            return;
        };
        if moving.blocks == 0 {
            self.raise(regs::INT_DATA_DONE);
            return;
        }
        moving.blocks -= 1;
        moving.done = 0;
        if moving.write {
            self.raise(regs::INT_WRITE_RDY);
        } else {
            let mut bytes = Vec::with_capacity(moving.block);
            for _ in 0..moving.block {
                bytes.push(self.load(&mut moving));
            }
            moving.words = bytes
                .chunks(4)
                .map(|chunk| {
                    let mut word = [0u8; 4];
                    word[..chunk.len()].copy_from_slice(chunk);
                    u32::from_le_bytes(word)
                })
                .rev()
                .collect();
            self.raise(regs::INT_READ_RDY);
        }
        self.moving = Some(moving);
    }

    fn read_data(&mut self) -> u32 {
        let Some(moving) = self.moving.as_mut() else {
            return 0;
        };
        let word = moving.words.pop().unwrap_or(0);
        if moving.words.is_empty() {
            self.next_block();
        }
        word
    }

    fn write_data(&mut self, word: u32) {
        let Some(mut moving) = self.moving.take() else {
            return;
        };
        for byte in word.to_le_bytes() {
            if moving.done < moving.block {
                self.store(&mut moving, byte);
                moving.done += 1;
            }
        }
        let finished = moving.done == moving.block;
        self.moving = Some(moving);
        if finished {
            self.next_block();
        }
    }
}

/// The host the card is driven over in the tests.
pub struct ModelHost {
    card: RefCell<CardModel>,
}

impl ModelHost {
    /// The controller with its card.
    pub fn new() -> Self {
        Self {
            card: RefCell::new(CardModel::new()),
        }
    }

    pub fn card(&self) -> std::cell::Ref<'_, CardModel> {
        self.card.borrow()
    }

    pub fn card_mut(&self) -> std::cell::RefMut<'_, CardModel> {
        self.card.borrow_mut()
    }
}

impl RegisterBlock for ModelHost {
    fn read32(&self, offset: usize) -> Result<u32, DriverError> {
        let mut card = self.card.borrow_mut();
        card.arrives(offset);
        Ok(match offset {
            regs::REG_INTERRUPT => card.status(),
            regs::REG_STATUS if card.line_held => regs::STATUS_CMD_INHIBIT,
            regs::REG_IRPT_MASK => card.irpt_mask,
            regs::REG_IRPT_EN => card.irpt_en,
            regs::REG_CONTROL0 => card.control0,
            regs::REG_CONTROL1 => card.control1,
            regs::REG_RESP0 => card.response,
            regs::REG_DATA => card.read_data(),
            // SDHCI 3.00.
            regs::REG_SLOTISR_VER => 0x0002_0000,
            _ => 0,
        })
    }

    fn write32(&self, offset: usize, value: u32) -> Result<(), DriverError> {
        let mut card = self.card.borrow_mut();
        if !card.arrives(offset) {
            return Ok(());
        }
        if offset != regs::REG_DATA {
            card.written_ns = Some(card.now_ns);
        }
        match offset {
            regs::REG_INTERRUPT => card.interrupt &= !value,
            regs::REG_IRPT_MASK => {
                card.irpt_mask = value;
                card.card_latched &= value & regs::INT_CARD != 0;
            }
            regs::REG_IRPT_EN => card.irpt_en = value,
            regs::REG_CONTROL0 => card.control0 = value,
            regs::REG_CONTROL1 => {
                let lines = regs::CONTROL1_SRST_CMD | regs::CONTROL1_SRST_DATA;
                let completing = if card.fault == Some(Fault::HeldLineReset) {
                    regs::CONTROL1_SRST_HC
                } else {
                    regs::CONTROL1_SRST_HC | lines
                };
                if value & completing & (regs::CONTROL1_SRST_CMD | regs::CONTROL1_SRST_HC) != 0 {
                    card.line_held = false;
                }
                let mut value = value & !completing;
                if value & regs::CONTROL1_CLK_INTLEN != 0 {
                    value |= regs::CONTROL1_CLK_STABLE;
                }
                card.follow_clock(value);
                card.control1 = value;
            }
            regs::REG_BLKSIZECNT => card.blksizecnt = value,
            regs::REG_ARG1 => card.arg = value,
            regs::REG_CMDTM => card.command(value),
            regs::REG_DATA => card.write_data(value),
            _ => {}
        }
        Ok(())
    }

    fn block_len(&self) -> usize {
        regs::REGS_LEN_BYTES
    }
}

impl SdhciHost for ModelHost {
    type Record = Note;

    fn await_irq(&mut self, _budget_ns: u64) -> Woke {
        let mut card = self.card.borrow_mut();
        card.now_ns += 1_000;
        match card.next_wake.take() {
            Some(Woke::Silenced) => {
                card.irpt_en = 0;
                Woke::Silenced
            }
            Some(other) => other,
            None => Woke::Fired,
        }
    }

    fn serviced(&mut self) {}

    fn now_us(&mut self) -> u64 {
        let mut card = self.card.borrow_mut();
        card.now_ns += STEP_NS;
        card.now_ns / 1_000
    }

    fn delay_us(&mut self, us: u32) {
        self.card.borrow_mut().now_ns += u64::from(us) * 1_000;
    }

    fn trace(&mut self, record: Note) {
        self.card.borrow_mut().notes.push(record);
    }
}
