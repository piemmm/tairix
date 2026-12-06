//! `OS_Word` (`plans/RISCOS-EMULATOR.md` §4.5): every reason RISC OS 5
//! implements, through `WordV`; the VDU drivers' own reasons go to them, and a
//! reason no one implements is offered as `Service_UKWord`, unclaimed
//! leaving every register as it was.

use tairix_riscos_arm::psr;

use crate::os::{len32, Entry, Fail, Os, Regs};
use crate::territory::{
    CONVERT_DATE_AND_TIME, CURRENT, ORDINALS_TO_TIME, READ_CALENDAR_INFORMATION,
    STRING_TO_ORDINALS, TIME_TO_ORDINALS,
};
use crate::vectors::{self, Carry};

/// `OS_Word` 1: the system clock's centiseconds read, as five bytes.
pub const READ_SYSTEM_CLOCK: u32 = 1;
/// `OS_Word` 2: the system clock set, from five bytes.
pub const WRITE_SYSTEM_CLOCK: u32 = 2;
/// `OS_Word` 14: the real-time clock read, by one of [`read`]'s reasons.
pub const READ_CLOCK: u32 = 14;
/// `OS_Word` 15: the real-time clock set, by one of [`set`]'s reasons.
pub const SET_CLOCK: u32 = 15;

/// `OS_Word` 21: the pointer and the mouse, by one of [`mod@pointer`]'s
/// reasons.
pub const POINTER: u32 = 21;

/// `OS_Word` 21's reasons, in its block's first byte.
pub mod pointer {
    /// A pointer shape defined.
    pub const DEFINE: u8 = 0;
    /// The mouse's bounding box set.
    pub const BOUNDS: u8 = 1;
    /// The mouse's multipliers set.
    pub const STEP: u8 = 2;
    /// The mouse's position set.
    pub const MOUSE_TO: u8 = 3;
    /// The mouse's position read.
    pub const MOUSE_AT: u8 = 4;
    /// The pointer's position set.
    pub const POINTER_TO: u8 = 5;
    /// The pointer's position read.
    pub const POINTER_AT: u8 = 6;
}

/// `OS_Word` 14's reasons, in its block's first byte.
pub mod read {
    /// The time as a string.
    pub const STRING: u8 = 0;
    /// The time as five bytes of UTC.
    pub const UTC: u8 = 3;
}

/// `OS_Word` 15's reasons, in its block's first byte: a string's is its
/// length.
pub mod set {
    /// From five bytes of UTC.
    pub const UTC: u8 = 5;
    /// From a local time.
    pub const TIME: u8 = 8;
    /// From a local date.
    pub const DATE: u8 = 15;
    /// From a local date and time.
    pub const DATE_AND_TIME: u8 = 24;
}

/// `OS_Word` 14's string form.
pub(crate) const LONG_FORMAT: &[u8] = b"%w3,%dy %m3 %ce%yr.%24:%mi:%se\0";

impl Os<'_> {
    /// `OS_Word`, through `WordV` with interrupts disabled; C and V as the
    /// vector leaves them.
    pub(crate) fn word(&mut self, regs: &mut Regs) -> Result<(), Fail> {
        self.vectored(vectors::WORD, regs, Entry::SupervisorNoIrq, Carry::Vector)
    }

    /// `WordV`'s default.
    pub(crate) fn default_word(&mut self, regs: &mut Regs) -> Result<(), Fail> {
        if let Some(handled) = self
            .world
            .vdu
            .and_then(|vdu| vdu.word)
            .and_then(|word| word(self, regs))
        {
            return handled;
        }
        let reason = regs.r[0];
        let block = regs.r[1];
        let handled = match reason {
            0 => {
                self.word_read_line(regs)?;
                true
            }
            READ_SYSTEM_CLOCK => {
                let time = self.time();
                self.write_five(block, time)?;
                true
            }
            WRITE_SYSTEM_CLOCK => {
                let time = self.read_five(block)?;
                self.set_time(time);
                true
            }
            3 => {
                let value = self.interval_timer();
                self.write_five(block, value)?;
                true
            }
            4 => {
                let value = self.read_five(block)?;
                self.set_interval_timer(value);
                true
            }
            7 => {
                let channel = self.read_word(block)?;
                let pitch = self.read_word(block.wrapping_add(4))?;
                let mut sound = Regs::new([channel, pitch, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
                self.perform_quietly(
                    crate::swi::X | crate::swi::sound::CONTROL_PACKED,
                    &mut sound,
                )?;
                true
            }
            READ_CLOCK => self.read_clock(block)?,
            SET_CLOCK => self.write_clock(block)?,
            POINTER => {
                let reason = self.read_byte(block)?;
                self.mouse_word(reason, block)?
            }
            _ => false,
        };
        if handled {
            return Ok(());
        }
        let mut service = Regs::new([
            0,
            crate::service::UK_WORD,
            regs.r[0],
            regs.r[1],
            regs.r[2],
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ]);
        self.service(&mut service)?;
        if service.r[1] == 0 {
            regs.r[0] = service.r[2];
            regs.r[1] = service.r[3];
            regs.r[2] = service.r[4];
        }
        Ok(())
    }

    /// The five-byte value at `at`.
    pub(crate) fn read_five(&mut self, at: u32) -> Result<u64, Fail> {
        let mut bytes = [0; 8];
        self.read_bytes(at, &mut bytes[..5])?;
        Ok(u64::from_le_bytes(bytes))
    }

    /// Writes the five-byte `value` at `at`.
    pub(crate) fn write_five(&mut self, at: u32, value: u64) -> Result<(), Fail> {
        self.write_bytes(at, &value.to_le_bytes()[..5])
    }

    /// `OS_Word` 0: a line read as `OS_ReadLine32` reads one, into the
    /// buffer the block's sixteen-bit address names.
    fn word_read_line(&mut self, regs: &mut Regs) -> Result<(), Fail> {
        let block = regs.r[1];
        let mut address = [0; 2];
        self.read_bytes(block, &mut address)?;
        let mut limits = [0; 3];
        self.read_bytes(block.wrapping_add(2), &mut limits)?;
        let mut line = Regs::new([
            u32::from(u16::from_le_bytes(address)),
            u32::from(limits[0]),
            u32::from(limits[1]),
            u32::from(limits[2]),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ]);
        line.flags = regs.flags;
        self.read_line32(&mut line)?;
        regs.r[2] = line.r[1];
        regs.set_flag(psr::C, line.flag(psr::C));
        Ok(())
    }

    /// `OS_Word` 14: the real-time clock read as a string, as BCD, a BCD
    /// time turned into a string, or the five-byte UTC time. A sub-reason
    /// past those is not the kernel's.
    fn read_clock(&mut self, block: u32) -> Result<bool, Fail> {
        let sub = self.read_byte(block)?;
        match sub {
            read::STRING => {
                let now = self.real_time();
                self.clock_string(block, now)?;
            }
            1 => {
                let now = self.real_time();
                let ordinals = self.ordinals(now)?;
                let [_, second, minute, hour, day, month, year, weekday, _] = ordinals;
                let bcd = |n: u32| {
                    u8::try_from(n % 100)
                        .ok()
                        .and_then(tairix_abi::driver::rtc::bin_to_bcd)
                        .unwrap_or(0)
                };
                let bytes = [
                    bcd(year),
                    bcd(month),
                    bcd(day),
                    bcd(weekday),
                    bcd(hour),
                    bcd(minute),
                    bcd(second),
                ];
                self.write_bytes(block, &bytes)?;
            }
            2 => {
                let mut bcd = [0; 8];
                self.read_bytes(block.wrapping_add(1), &mut bcd[..7])?;
                let decimal = |b: u8| u32::from(b >> 4) * 10 + u32::from(b & 0xF);
                let ordinals = [
                    0,
                    decimal(bcd[6]),
                    decimal(bcd[5]),
                    decimal(bcd[4]),
                    decimal(bcd[2]),
                    decimal(bcd[1]),
                    1900 + decimal(bcd[0]),
                ];
                let time = self.time_of_ordinals(&ordinals)?;
                self.clock_string(block, time)?;
            }
            read::UTC => {
                let now = self.real_time();
                self.write_five(block, now)?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Writes `time` as `OS_Word` 14's 25-byte string at `block`, ending in
    /// a carriage return.
    fn clock_string(&mut self, block: u32, time: u64) -> Result<(), Fail> {
        let scratch = self.world.scratch;
        self.write_five(scratch, time)?;
        let format = scratch + 8;
        self.write_bytes(format, LONG_FORMAT)?;
        let out = format + len32(LONG_FORMAT.len());
        let mut convert = Regs::new([CURRENT, scratch, out, 32, format, 0, 0, 0, 0, 0, 0, 0, 0]);
        self.perform(crate::swi::X | CONVERT_DATE_AND_TIME, &mut convert)?;
        let mut text = [0; 24];
        self.read_bytes(out, &mut text)?;
        self.write_bytes(block, &text)?;
        self.write_byte(block.wrapping_add(24), b'\r')
    }

    /// `time`'s ordinals in the current territory: centiseconds, seconds,
    /// minutes, hours, day, month, year, day of week and day of year.
    fn ordinals(&mut self, time: u64) -> Result<[u32; 9], Fail> {
        let scratch = self.world.scratch;
        self.write_five(scratch, time)?;
        let out = scratch + 8;
        let mut convert = Regs::new([CURRENT, scratch, out, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        self.perform(crate::swi::X | TIME_TO_ORDINALS, &mut convert)?;
        let mut ordinals = [0; 9];
        self.read_words(out, &mut ordinals)?;
        Ok(ordinals)
    }

    /// The five-byte time of local ordinals (centiseconds to year).
    fn time_of_ordinals(&mut self, ordinals: &[u32; 7]) -> Result<u64, Fail> {
        let scratch = self.world.scratch;
        self.write_words(scratch + 8, ordinals)?;
        let mut convert = Regs::new([CURRENT, scratch, scratch + 8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        self.perform(crate::swi::X | ORDINALS_TO_TIME, &mut convert)?;
        self.read_five(scratch)
    }

    /// `OS_Word` 15: the real-time clock set from five bytes of UTC, or from
    /// a local time, date or both as a string. A string the territory cannot
    /// read changes nothing.
    fn write_clock(&mut self, block: u32) -> Result<bool, Fail> {
        let sub = self.read_byte(block)?;
        let time = match sub {
            set::UTC => self.read_five(block.wrapping_add(1))?,
            set::TIME | set::DATE | set::DATE_AND_TIME => {
                let length = self.clock_string_length(sub)?;
                let (text, _) = self.read_until(block.wrapping_add(1), length, |_| false)?;
                match self.time_from_string(sub, &text) {
                    Ok(time) => time,
                    Err(Fail::Error(_)) => return Ok(true),
                    Err(unwind) => return Err(unwind),
                }
            }
            _ => return Ok(false),
        };
        self.set_real_time(time);
        Ok(true)
    }

    /// How long `OS_Word` 15's string of reason `sub` is: eight for a time;
    /// for a date, seven and the longest weekday, day and month the territory
    /// writes, and nine more with a time.
    fn clock_string_length(&mut self, sub: u8) -> Result<usize, Fail> {
        if sub == set::TIME {
            return Ok(usize::from(set::TIME));
        }
        let scratch = self.world.scratch;
        let now = self.real_time();
        self.write_five(scratch, now)?;
        let info = scratch + 8;
        let mut calendar = Regs::new([CURRENT, scratch, info, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        self.perform(crate::swi::X | READ_CALENDAR_INFORMATION, &mut calendar)?;
        let mut longest = 0;
        for word in [24, 28, 40] {
            longest += self.read_word(info + word)? as usize;
        }
        Ok(if sub == set::DATE { 7 } else { 16 } + longest)
    }

    /// The time a local time, date or date and time string names, the
    /// missing half the current time's.
    fn time_from_string(&mut self, sub: u8, text: &[u8]) -> Result<u64, Fail> {
        let scratch = self.world.scratch;
        let string = scratch + 40;
        self.write_terminated(string, text, 0, text.len() + 1)?;
        let which = match sub {
            set::TIME => 1,
            set::DATE => 2,
            _ => 3,
        };
        let mut parse = Regs::new([
            CURRENT,
            which,
            string,
            scratch + 8,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ]);
        self.perform(crate::swi::X | STRING_TO_ORDINALS, &mut parse)?;
        let mut parsed = [0; 7];
        self.read_words(scratch + 8, &mut parsed)?;
        if sub != 24 {
            let now = self.real_time();
            let current = self.ordinals(now)?;
            let (keep, from) = if sub == 8 { (4..7, 4..7) } else { (0..4, 0..4) };
            for (slot, value) in parsed[keep].iter_mut().zip(&current[from]) {
                *slot = *value;
            }
        }
        self.time_of_ordinals(&parsed)
    }
}
