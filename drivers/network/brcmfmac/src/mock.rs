//! A model of the radio at its card: function 0's and function 1's
//! registers, the backplane behind the window — `ChipCommon`, the enumeration
//! ROM, the cores' wrappers and the processor's RAM, which answers nothing
//! while the processor is held in reset, as power-up leaves it — and a delay
//! that only counts.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::Cell;

use tairix_abi::driver::sdio::{Extent, IoOp, ReadBytes, SDIO_BUFFER_LEN, SDIO_MAX_OPS};
use tairix_abi::driver::timing::Delay;
use tairix_abi::Errno;

use crate::backplane::{F1_BLOCK, F2_BLOCK};
use crate::card::Card;
use crate::chip::{core_id, ENUM_BASE};

/// Where the model's enumeration ROM is.
pub const EROM_BASE: u32 = 0x1810_9000;

/// The model's processor RAM: ten banks of 80 KiB.
pub const RAMBASE: u32 = 0x0019_8000;
/// Its size.
pub const RAMSIZE: u32 = 10 * 80 * 1024;

/// A core the model lists: its id, revision, registers and wrapper, and
/// whether its wrapper is a master's.
#[derive(Copy, Clone)]
pub struct ModelCore {
    /// Its id.
    pub id: u16,
    /// Its revision.
    pub revision: u8,
    /// Its registers.
    pub base: u32,
    /// Its wrapper.
    pub wrap: u32,
    /// Its wrapper is a master port's.
    pub master: bool,
}

/// The cores of a 4345, as the model places them.
pub const CORES: [ModelCore; 5] = [
    ModelCore {
        id: core_id::CHIPCOMMON,
        revision: 50,
        base: 0x1800_0000,
        wrap: 0x1810_0000,
        master: false,
    },
    ModelCore {
        id: core_id::D11,
        revision: 42,
        base: 0x1800_1000,
        wrap: 0x1810_1000,
        master: true,
    },
    ModelCore {
        id: core_id::ARM_CR4,
        revision: 7,
        base: 0x1800_2000,
        wrap: 0x1810_2000,
        master: true,
    },
    ModelCore {
        id: core_id::SDIO_DEV,
        revision: 21,
        base: 0x1800_4000,
        wrap: 0x1810_4000,
        master: true,
    },
    ModelCore {
        id: core_id::PMU,
        revision: 28,
        base: 0x1801_2000,
        wrap: 0,
        master: false,
    },
];

/// The model's enumeration ROM for `cores`.
#[must_use]
pub fn erom(cores: &[ModelCore]) -> Vec<u32> {
    let mut words = Vec::new();
    for core in cores {
        let wrappers = u32::from(core.wrap != 0);
        let (slaves, masters) = if core.master {
            (0, wrappers)
        } else {
            (wrappers, 0)
        };
        words.push(0x4BF0_0001 | u32::from(core.id) << 8);
        words.push(u32::from(core.revision) << 24 | slaves << 19 | masters << 14 | 0x1);
        if core.master {
            words.push(0x0000_0003);
        }
        words.push(core.base | 0x5);
        if core.wrap != 0 {
            let kind = if core.master { 3 } else { 2 };
            words.push(core.wrap | kind << 6 | 0x5);
        }
    }
    words.push(0xF);
    words
}

/// One backplane write the model saw.
pub type Write = (u32, u32);

/// The model.
pub struct Dongle {
    cccr: BTreeMap<u32, u8>,
    f1: BTreeMap<u32, u8>,
    words: BTreeMap<u32, u32>,
    ram: Vec<u8>,
    region: Vec<u8>,
    /// Every 32-bit backplane write, in order.
    pub writes: Vec<Write>,
    /// How many batches the model ran.
    pub batches: usize,
    /// The functions enabled.
    pub enabled: [bool; 8],
    /// The block sizes set.
    pub block_sizes: [u16; 8],
    /// A batch that fails at this index, once.
    pub fail_at: Option<usize>,
    /// How many batches from now fail whole.
    pub failing: u32,
    /// RAM keeps a flipped bit for every write, as a failing bus would.
    pub corrupt_ram: bool,
    /// Frames waiting for the host, each served whole before the next.
    pub to_host: VecDeque<Vec<u8>>,
    /// The frame being read, and how far.
    reading: Option<(Vec<u8>, usize)>,
    /// The sequence number of the host's last frame.
    last_seq: u8,
    /// Frames the host wrote, one per call.
    pub from_host: Vec<Vec<u8>>,
    /// The interrupt the card raises next.
    pub interrupt: bool,
    /// Whether the host waits for the interrupt: it is reported only then,
    /// and disarms as it is.
    pub armed: bool,
    /// Runt frames served once nothing else waits, as a card gone wrong
    /// keeps saying frames wait.
    pub runts: usize,
    /// The firmware answering what the host sends.
    pub firmware: Firmware,
}

/// A command the host sent, decoded.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Command {
    /// Its number.
    pub cmd: u32,
    /// A set rather than a get.
    pub set: bool,
    /// For a variable, its name.
    pub name: Option<String>,
    /// What it carried after the name.
    pub value: Vec<u8>,
}

/// What a hook adds to the firmware's answer: frames to queue for the host,
/// each a channel and its payload.
pub type Hook = Box<dyn FnMut(&Command) -> Vec<(u8, Vec<u8>)>>;

/// A scripted firmware: variables and command answers it holds, refusals it
/// gives, what the host set and sent, and a hook for events in answer.
#[derive(Default)]
pub struct Firmware {
    /// Variables, as a get answers them.
    pub vars: BTreeMap<String, Vec<u8>>,
    /// Variables whose answer depends on the parameters asked with.
    pub var_params: BTreeMap<(String, Vec<u8>), Vec<u8>>,
    /// Command answers for gets, by number.
    pub answers: BTreeMap<u32, Vec<u8>>,
    /// Variables it refuses, with the code.
    pub refuse_vars: BTreeMap<String, i32>,
    /// Commands it refuses, with the code.
    pub refuse_cmds: BTreeMap<u32, i32>,
    /// Commands it answers nothing to.
    pub silent: bool,
    /// Every command the host sent, in order.
    pub commands: Vec<Command>,
    /// Every data frame the host sent, behind its header.
    pub data: Vec<Vec<u8>>,
    /// What answers a command beyond its response.
    pub hook: Option<Hook>,
}

impl Firmware {
    /// The commands that set variable `name`, their values in order.
    #[must_use]
    pub fn sets_of(&self, name: &str) -> Vec<Vec<u8>> {
        self.commands
            .iter()
            .filter(|c| c.set && c.name.as_deref() == Some(name))
            .map(|c| c.value.clone())
            .collect()
    }

    /// The last value variable `name` was set to.
    #[must_use]
    pub fn last_set(&self, name: &str) -> Option<Vec<u8>> {
        self.sets_of(name).pop()
    }

    /// The commands `cmd` ran with, their inputs in order.
    #[must_use]
    pub fn runs_of(&self, cmd: u32) -> Vec<Vec<u8>> {
        self.commands
            .iter()
            .filter(|c| c.cmd == cmd && c.name.is_none())
            .map(|c| c.value.clone())
            .collect()
    }
}

impl Dongle {
    /// A 4345 of `revision`, its cores as [`CORES`] places them.
    #[must_use]
    pub fn new(revision: u8) -> Self {
        let mut words = BTreeMap::new();
        words.insert(ENUM_BASE, 0x1000_4345 | u32::from(revision) << 16);
        words.insert(ENUM_BASE + 0xFC, EROM_BASE);
        words.insert(ENUM_BASE + 0x04, 0x1000_0000);
        words.insert(ENUM_BASE + 0x604, 24);
        for (index, word) in erom(&CORES).into_iter().enumerate() {
            words.insert(EROM_BASE + 4 * u32::try_from(index).unwrap_or(0), word);
        }
        let arm = CORES[2];
        words.insert(arm.base + 0x04, 10);
        for core in [CORES[1], CORES[2]] {
            words.insert(core.wrap + 0x800, 1);
        }
        Self {
            cccr: BTreeMap::new(),
            f1: BTreeMap::new(),
            words,
            ram: vec![0; RAMSIZE as usize],
            region: vec![0; SDIO_BUFFER_LEN],
            writes: Vec::new(),
            batches: 0,
            enabled: [false; 8],
            block_sizes: [0; 8],
            fail_at: None,
            failing: 0,
            corrupt_ram: false,
            to_host: VecDeque::new(),
            reading: None,
            last_seq: 0xFF,
            from_host: Vec::new(),
            interrupt: false,
            armed: false,
            runts: 0,
            firmware: Firmware::default(),
        }
    }

    /// Queue `payload` on `channel` for the host and raise the interrupt
    /// saying frames wait.
    pub fn queue(&mut self, channel: u8, payload: &[u8]) {
        self.to_host
            .push_back(frame(channel, payload, self.grant(), 0));
        self.interrupt = true;
        let at = CORES[3].base + crate::sdpcm::regs::INTSTATUS;
        let held = self.word(at);
        self.words.insert(at, held | crate::sdpcm::int::FRAME_IND);
    }

    /// The credit the firmware grants: eight frames past the host's last.
    fn grant(&self) -> u8 {
        self.last_seq.wrapping_add(8)
    }

    /// Answer the frame the host wrote.
    fn received(&mut self, written: &[u8]) {
        let Some(head) = written.first_chunk::<12>() else {
            return;
        };
        let len = usize::from(u16::from_le_bytes([head[0], head[1]]));
        self.last_seq = head[4];
        let body = &written[12..len.min(written.len())];
        match head[5] {
            0 => self.command(body),
            2 => self
                .firmware
                .data
                .push(body.get(4..).unwrap_or_default().to_vec()),
            _ => {}
        }
    }

    fn command(&mut self, body: &[u8]) {
        let Some(head) = body.first_chunk::<16>() else {
            return;
        };
        let word =
            |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        let (cmd, flags) = (word(0), word(8));
        let set = flags & 0x02 != 0;
        let input = &body[16..];
        let (name, value) = if cmd == crate::proto::GET_VAR || cmd == crate::proto::SET_VAR {
            let end = input.iter().position(|&b| b == 0).unwrap_or(input.len());
            let name = String::from_utf8_lossy(&input[..end]).into_owned();
            (
                Some(name),
                input.get(end + 1..).unwrap_or_default().to_vec(),
            )
        } else {
            (None, input.to_vec())
        };
        let command = Command {
            cmd,
            set,
            name: name.clone(),
            value,
        };
        self.firmware.commands.push(command.clone());
        if self.firmware.silent {
            return;
        }
        let refusal = match &name {
            Some(name) => self.firmware.refuse_vars.get(name).copied(),
            None => self.firmware.refuse_cmds.get(&cmd).copied(),
        };
        // A set's answer echoes the buffer it carried, as the firmware's does.
        let mut answer = if set { input.to_vec() } else { Vec::new() };
        if !set && refusal.is_none() {
            answer = match &name {
                // A get's parameters arrive in a buffer as long as its
                // answer may be, zero beyond them.
                Some(name) => self
                    .firmware
                    .var_params
                    .iter()
                    .find(|((held, params), _)| held == name && command.value.starts_with(params))
                    .map(|(_, answer)| answer)
                    .or_else(|| self.firmware.vars.get(name))
                    .cloned()
                    .unwrap_or_default(),
                None => self.firmware.answers.get(&cmd).cloned().unwrap_or_default(),
            };
        }
        if set && refusal.is_none() {
            if let Some(name) = &name {
                self.firmware
                    .vars
                    .insert(name.clone(), command.value.clone());
            }
        }
        let mut response = head.to_vec();
        if let Some(code) = refusal {
            response[8] |= 0x01;
            response[12..16].copy_from_slice(&code.to_le_bytes());
        }
        response.extend_from_slice(&answer);
        self.queue(0, &response);
        let extra = self
            .firmware
            .hook
            .as_mut()
            .map(|hook| hook(&command))
            .unwrap_or_default();
        for (channel, payload) in extra {
            self.queue(channel, &payload);
        }
    }

    /// Serve `len` bytes of the frame being read into the region at
    /// `offset`, taking the next frame when none is; bytes past a frame's
    /// end read as zero, as the function pads an over-read.
    fn read_f2(&mut self, offset: usize, len: usize) {
        if self.reading.is_none() {
            self.reading = self.to_host.pop_front().map(|frame| (frame, 0));
        }
        if self.reading.is_none() && self.runts > 0 {
            self.runts -= 1;
            let len: u16 = 4;
            let mut runt = len.to_le_bytes().to_vec();
            runt.extend_from_slice(&(!len).to_le_bytes());
            self.reading = Some((runt, 0));
        }
        let out = &mut self.region[offset..offset + len];
        out.fill(0);
        if let Some((frame, at)) = self.reading.as_mut() {
            let n = (frame.len() - *at).min(len);
            out[..n].copy_from_slice(&frame[*at..*at + n]);
            *at += n;
            if *at == frame.len() {
                self.reading = None;
            }
        }
    }

    /// The 32-bit word at backplane `address`.
    #[must_use]
    pub fn word(&self, address: u32) -> u32 {
        if let Some(offset) = self.ram_offset(address, 4) {
            let b = &self.ram[offset..offset + 4];
            return u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        }
        self.words.get(&address).copied().unwrap_or(0)
    }

    /// Set the word at backplane `address`.
    pub fn set_word(&mut self, address: u32, value: u32) {
        self.words.insert(address, value);
    }

    /// The processor's RAM.
    #[must_use]
    pub fn ram(&self) -> &[u8] {
        &self.ram
    }

    /// Function 1's register `address`.
    #[must_use]
    pub fn f1(&self, address: u32) -> u8 {
        self.f1.get(&address).copied().unwrap_or(0)
    }

    /// Set function 1's register `address` to `value`.
    pub fn set_f1(&mut self, address: u32, value: u8) {
        self.f1.insert(address, value);
    }

    /// Function 0's register `address`.
    #[must_use]
    pub fn cccr(&self, address: u32) -> u8 {
        self.cccr.get(&address).copied().unwrap_or(0)
    }

    fn ram_offset(&self, address: u32, len: usize) -> Option<usize> {
        let offset = usize::try_from(address.checked_sub(RAMBASE)?).ok()?;
        (offset + len <= self.ram.len()).then_some(offset)
    }

    /// Whether `address` is the processor's, registers or RAM, while it is
    /// held in reset.
    fn asleep(&self, address: u32) -> bool {
        let arm = CORES[2];
        let its_own = self.ram_offset(address, 0).is_some() || (address & !0xFFF) == arm.base;
        its_own && self.word(arm.wrap + 0x800) & 1 != 0
    }

    fn window(&self) -> u32 {
        u32::from(self.f1(0x1000A)) << 8
            | u32::from(self.f1(0x1000B)) << 16
            | u32::from(self.f1(0x1000C)) << 24
    }

    fn read_f1(&self, address: u32) -> u8 {
        match address {
            // The clock is granted as soon as it is asked for.
            0x1000E => {
                let csr = self.f1(address);
                let ht = csr & 0x12 != 0;
                let alp = ht || csr & 0x09 != 0;
                csr | if alp { 0x40 } else { 0 } | if ht { 0x80 } else { 0 }
            }
            _ => self.f1(address),
        }
    }

    fn write_word(&mut self, address: u32, value: u32) {
        self.writes.push((address, value));
        if let Some(offset) = self.ram_offset(address, 4) {
            self.ram[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            return;
        }
        if address == 0 {
            self.words.insert(0, value);
            return;
        }
        if address == CORES[3].base + crate::sdpcm::regs::INTSTATUS {
            let held = self.word(address);
            self.words.insert(address, held & !value);
            return;
        }
        self.words.insert(address, value);
        let banked = CORES[2].base + 0x40;
        if address == banked {
            self.words.insert(CORES[2].base + 0x44, 9);
        }
    }

    fn extended(
        &mut self,
        address: u32,
        write: bool,
        len: usize,
        offset: usize,
    ) -> Result<(), Errno> {
        let at = self.window() | (address & 0x7FFF);
        // A 32-bit access moves whole words.
        if !len.is_multiple_of(4) || !at.is_multiple_of(4) || self.asleep(at) {
            return Err(Errno::DeviceFault);
        }
        if let Some(ram) = self.ram_offset(at, len) {
            if write {
                for (index, chunk) in self.region[offset..offset + len].chunks(4).enumerate() {
                    let word_at = at + 4 * u32::try_from(index).unwrap_or(0);
                    if chunk.len() == 4 {
                        self.writes.push((
                            word_at,
                            u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]),
                        ));
                    }
                }
                self.ram[ram..ram + len].copy_from_slice(&self.region[offset..offset + len]);
                if self.corrupt_ram {
                    self.ram[ram] ^= 1;
                }
            } else {
                self.region[offset..offset + len].copy_from_slice(&self.ram[ram..ram + len]);
            }
            return Ok(());
        }
        if len != 4 {
            return Err(Errno::OutOfRange);
        }
        if write {
            let b = &self.region[offset..offset + 4];
            let value = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            self.write_word(at, value);
        } else {
            let value = self.word(at);
            self.region[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        Ok(())
    }
}

impl Card for Dongle {
    fn transfer(&mut self, ops: &[IoOp]) -> Result<ReadBytes, Errno> {
        self.batches += 1;
        if self.failing > 0 {
            self.failing -= 1;
            return Err(Errno::DeviceFault);
        }
        let mut read = [0u8; SDIO_MAX_OPS];
        // A batch may carry several frames, each one or more transfers: a
        // frame ends with the transfer that reaches the length its tag gives.
        let mut written = Vec::new();
        for (index, op) in ops.iter().enumerate() {
            if self.fail_at == Some(index) {
                self.fail_at = None;
                return Err(Errno::DeviceFault);
            }
            match *op {
                IoOp::Direct(direct) => {
                    let map = if direct.function == 0 {
                        &mut self.cccr
                    } else {
                        &mut self.f1
                    };
                    match direct.write {
                        Some(value) => {
                            map.insert(direct.address, value);
                        }
                        None if direct.function == 1 => read[index] = self.read_f1(direct.address),
                        None => read[index] = map.get(&direct.address).copied().unwrap_or(0),
                    }
                }
                IoOp::Extended(extended) => {
                    let block = if extended.function == 2 {
                        F2_BLOCK
                    } else {
                        F1_BLOCK
                    };
                    let len = match extended.extent {
                        Extent::Bytes(bytes) => usize::from(bytes),
                        Extent::Blocks(blocks) => usize::from(blocks) * usize::from(block),
                    };
                    let offset = extended.offset as usize;
                    if offset + len > self.region.len() {
                        return Err(Errno::LengthOutOfRange);
                    }
                    match (extended.function, extended.write) {
                        (1, write) => self.extended(extended.address, write, len, offset)?,
                        (2, true) => {
                            written.extend_from_slice(&self.region[offset..offset + len]);
                            let tag = usize::from(u16::from_le_bytes([written[0], written[1]]));
                            if written.len() >= tag {
                                let frame = core::mem::take(&mut written);
                                self.received(&frame);
                                self.from_host.push(frame);
                            }
                        }
                        (2, false) => self.read_f2(offset, len),
                        _ => return Err(Errno::OutOfRange),
                    }
                }
            }
        }
        if !written.is_empty() {
            self.received(&written);
            self.from_host.push(written);
        }
        Ok(read)
    }

    fn enable_function(&mut self, function: u8, enable: bool) -> Result<(), Errno> {
        self.enabled[usize::from(function)] = enable;
        Ok(())
    }

    fn set_block_size(&mut self, function: u8, size: u16) -> Result<(), Errno> {
        self.block_sizes[usize::from(function)] = size;
        Ok(())
    }

    fn region(&mut self) -> &mut [u8] {
        &mut self.region
    }

    fn await_interrupt(&mut self, _timeout_us: u32) -> Result<bool, Errno> {
        self.armed = true;
        self.take_interrupt()
    }

    fn arm_interrupt(&mut self) -> Result<(), Errno> {
        self.armed = true;
        Ok(())
    }

    fn take_interrupt(&mut self) -> Result<bool, Errno> {
        let fired = self.armed && self.interrupt;
        if fired {
            self.armed = false;
            self.interrupt = false;
        }
        Ok(fired)
    }
}

/// A delay that counts what it was asked to wait.
#[derive(Default)]
pub struct CountingDelay {
    now: Cell<u64>,
}

impl Delay for CountingDelay {
    fn delay_us(&self, us: u32) {
        self.now.set(self.now.get() + u64::from(us));
    }

    fn now_us(&self) -> u64 {
        self.now.get()
    }
}

/// A frame of `payload` on `channel`, granting credit up to `window` and
/// announcing a next frame of `next_len` bytes, as the processor sends it.
#[must_use]
pub fn frame(channel: u8, payload: &[u8], window: u8, next_len: usize) -> Vec<u8> {
    let len = crate::sdpcm::HEADER_LEN + payload.len();
    let len16 = u16::try_from(len).unwrap_or(u16::MAX);
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(&len16.to_le_bytes());
    out.extend_from_slice(&(!len16).to_le_bytes());
    out.extend_from_slice(&[
        0,
        channel,
        u8::try_from(next_len >> 4).unwrap_or(0),
        12,
        0,
        window,
        0,
        0,
    ]);
    out.extend_from_slice(payload);
    out
}

/// An event frame as the firmware sends it on the event channel: its BDC
/// header, then the event of `code` carrying `data`.
#[must_use]
pub fn event(
    code: u32,
    status: u32,
    reason: u32,
    flags: u16,
    addr: [u8; 6],
    data: &[u8],
) -> Vec<u8> {
    let mut out = vec![0x20, 0, 0, 0];
    let mut frame = vec![0u8; crate::proto::EVENT_HEADER_LEN];
    frame[12..14].copy_from_slice(&0x886Cu16.to_be_bytes());
    frame[14..16].copy_from_slice(&0x8001u16.to_be_bytes());
    frame[19..22].copy_from_slice(&[0x00, 0x10, 0x18]);
    frame[22..24].copy_from_slice(&1u16.to_be_bytes());
    frame[26..28].copy_from_slice(&flags.to_be_bytes());
    frame[28..32].copy_from_slice(&code.to_be_bytes());
    frame[32..36].copy_from_slice(&status.to_be_bytes());
    frame[36..40].copy_from_slice(&reason.to_be_bytes());
    frame[44..48].copy_from_slice(&u32::try_from(data.len()).unwrap_or(0).to_be_bytes());
    frame[48..54].copy_from_slice(&addr);
    frame.extend_from_slice(data);
    out.extend_from_slice(&frame);
    out
}

/// A data frame as the firmware sends it: its BDC header, then `ethernet`.
#[must_use]
pub fn data(ethernet: &[u8]) -> Vec<u8> {
    let mut out = vec![0x20, 0, 0, 0];
    out.extend_from_slice(ethernet);
    out
}
