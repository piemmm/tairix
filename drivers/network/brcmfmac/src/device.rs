//! The radio as one device: its bus pumped into a [`Sink`] the radio's state
//! answers, and its firmware's commands, each waited for on the card's
//! interrupt within a bound, whatever else arrives meanwhile.
//!
//! Every operation returns with the card's interrupt armed: the serve loop
//! wakes on nothing else, so an operation that took it and left it unarmed
//! would leave the radio unheard until some other call arrived.

use alloc::vec::Vec;

use tairix_abi::driver::timing::Delay;
use tairix_abi::Errno;
use tairix_util::secret::wipe;

use crate::backplane::Backplane;
use crate::card::Card;
use crate::proto::{
    decode_bdc, decode_event, decode_response, encode_bdc, encode_dcmd, encode_iovar,
    firmware_errno, Event, Response, BDC_HEADER_LEN, CONTROL_FRAME_MAX, DCMD_HEADER_LEN,
    DCMD_MAXLEN, GET_VAR, SET_VAR,
};
use crate::sdpcm::{BusError, Channel, Sdpcm, READ_BOUND};

/// How long a command's response is waited for.
pub const COMMAND_TIMEOUT_US: u64 = 2_500_000;

/// How long a frame waits for the credit to send it.
const CREDIT_TIMEOUT_US: u64 = 1_000_000;

/// What the radio's state does with what arrives.
pub trait Sink {
    /// The firmware raised `event`.
    fn event(&mut self, event: &Event<'_>);
    /// A data frame arrived: the Ethernet frame.
    fn data(&mut self, frame: &[u8]);
}

/// Why the device failed an operation.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DeviceError {
    /// The bus failed.
    Bus(BusError),
    /// The firmware refused, with this code.
    Firmware(i32),
    /// No answer within the bound.
    TimedOut,
    /// The firmware answered something malformed.
    Malformed,
    /// The operation's input cannot be sent.
    TooLong,
}

impl DeviceError {
    /// The errno it is reported as.
    #[must_use]
    pub const fn errno(self) -> Errno {
        match self {
            Self::Bus(BusError::Card(errno)) => errno,
            Self::Bus(BusError::Halted | BusError::Version(_)) | Self::Malformed => {
                Errno::DeviceFault
            }
            Self::Firmware(code) => firmware_errno(code),
            Self::TimedOut => Errno::TimedOut,
            Self::TooLong => Errno::LengthOutOfRange,
        }
    }
}

impl From<BusError> for DeviceError {
    fn from(error: BusError) -> Self {
        Self::Bus(error)
    }
}

impl From<Errno> for DeviceError {
    fn from(errno: Errno) -> Self {
        Self::Bus(BusError::Card(errno))
    }
}

/// What the radio can do without: the firmware's refusal of it, whatever the
/// code, leaves it as it was and is no failure.
///
/// # Errors
///
/// Any other failure of `result`.
pub fn optional<T: Default>(result: Result<T, DeviceError>) -> Result<T, DeviceError> {
    match result {
        Err(DeviceError::Firmware(_)) => Ok(T::default()),
        other => other,
    }
}

/// A command awaiting its response, and what the response answered.
struct Awaited {
    id: u16,
    cmd: u32,
    capacity: usize,
    answer: Option<Result<Vec<u8>, DeviceError>>,
}

/// What `response` to command `cmd` answers: at most `capacity` bytes of it.
fn answer_of(response: &Response<'_>, cmd: u32, capacity: usize) -> Result<Vec<u8>, DeviceError> {
    if response.cmd != cmd {
        return Err(DeviceError::Malformed);
    }
    if let Some(code) = response.refusal {
        return Err(DeviceError::Firmware(code));
    }
    let len = response.payload.len().min(capacity);
    Ok(response.payload[..len].to_vec())
}

/// What a command carries.
#[derive(Copy, Clone)]
enum Input<'a> {
    /// These bytes.
    Bytes(&'a [u8]),
    /// A variable's name, its NUL, then its value or parameters.
    Iovar { name: &'static str, value: &'a [u8] },
}

/// What the firmware was asked, as a failure names it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Asked {
    /// The command of this number.
    Command(u32),
    /// The variable of this name.
    Variable(&'static str),
}

impl Input<'_> {
    fn len(self) -> usize {
        match self {
            Self::Bytes(bytes) => bytes.len(),
            Self::Iovar { name, value } => name.len() + 1 + value.len(),
        }
    }

    fn write(self, out: &mut [u8]) -> Result<(), Errno> {
        match self {
            Self::Bytes(bytes) => out
                .get_mut(..bytes.len())
                .ok_or(Errno::BufferTooSmall)?
                .copy_from_slice(bytes),
            Self::Iovar { name, value } => {
                encode_iovar(out, name, value)?;
            }
        }
        Ok(())
    }
}

/// The radio's bus and the commands over it.
pub struct Device<C, D> {
    bp: Backplane<C>,
    bus: Sdpcm,
    delay: D,
    next_id: u16,
    asked: Option<Asked>,
}

impl<C: Card, D: Delay> Device<C, D> {
    /// The device over `bp`'s bus `bus`, timed by `delay`.
    pub const fn new(bp: Backplane<C>, bus: Sdpcm, delay: D) -> Self {
        Self {
            bp,
            bus,
            delay,
            next_id: 1,
            asked: None,
        }
    }

    /// The last command the firmware was asked.
    #[must_use]
    pub const fn asked(&self) -> Option<Asked> {
        self.asked
    }

    /// The backplane, for the bring-up's register work.
    pub fn backplane(&mut self) -> &mut Backplane<C> {
        &mut self.bp
    }

    /// Frames may still wait on the bus.
    #[must_use]
    pub const fn busy(&self) -> bool {
        self.bus.pending()
    }

    /// Take the card's interrupt if it fired, noting what it raised on the
    /// bus, and arm it again; what waits is read by [`Self::drain`].
    ///
    /// # Errors
    ///
    /// The bus's failure.
    pub fn take_interrupt(&mut self) -> Result<(), DeviceError> {
        if self.bp.card().take_interrupt()? {
            self.bus.take_interrupt(&mut self.bp)?;
        }
        self.bp.card().arm_interrupt()?;
        Ok(())
    }

    /// Read a bound of what waits on the bus, giving it to `sink`.
    ///
    /// # Errors
    ///
    /// The bus's failure.
    pub fn drain(&mut self, sink: &mut dyn Sink) -> Result<(), DeviceError> {
        if self.bus.pending() {
            self.pump(sink, None)?;
        }
        Ok(())
    }

    /// Read at most a bound of frames, giving events and data to `sink` and
    /// the response `awaited` waits for to it.
    fn pump(
        &mut self,
        sink: &mut dyn Sink,
        mut awaited: Option<&mut Awaited>,
    ) -> Result<(), DeviceError> {
        let Self { bp, bus, .. } = self;
        bus.read_frames(bp, READ_BOUND, &mut |channel, payload| match channel {
            Channel::Control => {
                if let (Some(awaited), Some(response)) =
                    (awaited.as_deref_mut(), decode_response(payload))
                {
                    if response.id == awaited.id && awaited.answer.is_none() {
                        awaited.answer = Some(answer_of(&response, awaited.cmd, awaited.capacity));
                    }
                }
            }
            Channel::Event => {
                if let Some(event) = decode_bdc(payload).and_then(decode_event) {
                    sink.event(&event);
                }
            }
            Channel::Data => {
                if let Some(frame) = decode_bdc(payload) {
                    sink.data(frame);
                }
            }
        })?;
        Ok(())
    }

    /// Wait for the card's interrupt until `deadline_us`, reading what it
    /// raised; what already waits is read without waiting. The deadline
    /// holds however much keeps arriving.
    fn wait(
        &mut self,
        sink: &mut dyn Sink,
        awaited: Option<&mut Awaited>,
        deadline_us: u64,
    ) -> Result<(), DeviceError> {
        let now = self.delay.now_us();
        let Some(remaining) = deadline_us.checked_sub(now).filter(|&left| left > 0) else {
            return Err(DeviceError::TimedOut);
        };
        if !self.bus.pending() {
            let timeout = u32::try_from(remaining).unwrap_or(u32::MAX);
            if !self.bp.card().await_interrupt(timeout)? {
                return Err(DeviceError::TimedOut);
            }
            self.bus.take_interrupt(&mut self.bp)?;
        }
        let pumped = self.pump(sink, awaited);
        self.bp.card().arm_interrupt()?;
        pumped
    }

    /// Wait, within the bound, for credit to send a frame on `channel`.
    fn credit(&mut self, sink: &mut dyn Sink, channel: Channel) -> Result<(), DeviceError> {
        let deadline = self.delay.now_us().saturating_add(CREDIT_TIMEOUT_US);
        while !self.bus.may_send(channel) {
            self.wait(sink, None, deadline)?;
        }
        Ok(())
    }

    /// Run firmware command `cmd`, a set or a get, with `input`, answering
    /// at most `capacity` bytes of its response; a command carrying a
    /// secret is erased from the region once sent.
    ///
    /// # Errors
    ///
    /// The firmware's refusal, a malformed or missing answer, input longer
    /// than one control frame carries, or the bus's failure.
    pub fn command(
        &mut self,
        sink: &mut dyn Sink,
        cmd: u32,
        set: bool,
        input: &[u8],
        capacity: usize,
        secret: bool,
    ) -> Result<Vec<u8>, DeviceError> {
        self.run(sink, cmd, set, Input::Bytes(input), capacity, secret)
    }

    /// Run a command as [`Self::command`] does, its input written straight
    /// into the frame that carries it.
    fn run(
        &mut self,
        sink: &mut dyn Sink,
        cmd: u32,
        set: bool,
        input: Input<'_>,
        capacity: usize,
        secret: bool,
    ) -> Result<Vec<u8>, DeviceError> {
        self.asked = Some(match input {
            Input::Bytes(_) => Asked::Command(cmd),
            Input::Iovar { name, .. } => Asked::Variable(name),
        });
        let room = CONTROL_FRAME_MAX - DCMD_HEADER_LEN;
        let capacity = capacity.min(DCMD_MAXLEN);
        let input_len = input.len();
        let declared = if set {
            input_len
        } else {
            input_len.max(capacity)
        };
        if input_len > room {
            return Err(DeviceError::TooLong);
        }
        let carried = declared.min(room);
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        self.credit(sink, Channel::Control)?;
        let declared = u32::try_from(declared).map_err(|_| DeviceError::TooLong)?;
        self.bus.send(
            &mut self.bp,
            Channel::Control,
            DCMD_HEADER_LEN + carried,
            secret,
            |body| {
                let (head, payload) = body
                    .split_first_chunk_mut::<DCMD_HEADER_LEN>()
                    .ok_or(Errno::LengthOutOfRange)?;
                encode_dcmd(head, cmd, declared, set, id);
                input.write(payload)?;
                if let Some(rest) = payload.get_mut(input_len..) {
                    rest.fill(0);
                }
                Ok(())
            },
        )?;
        let mut awaited = Awaited {
            id,
            cmd,
            capacity,
            answer: None,
        };
        let deadline = self.delay.now_us().saturating_add(COMMAND_TIMEOUT_US);
        let mut waited = Ok(());
        while awaited.answer.is_none() && waited.is_ok() {
            waited = self.wait(sink, Some(&mut awaited), deadline);
        }
        if secret {
            // A set's answer echoes the buffer it carried: the secret again.
            wipe(self.bp.card().region());
        }
        waited?;
        awaited.answer.unwrap_or(Err(DeviceError::Malformed))
    }

    /// Set firmware variable `name` to `value`.
    ///
    /// # Errors
    ///
    /// As [`Self::command`].
    pub fn set_var(
        &mut self,
        sink: &mut dyn Sink,
        name: &'static str,
        value: &[u8],
        secret: bool,
    ) -> Result<(), DeviceError> {
        self.run(sink, SET_VAR, true, Input::Iovar { name, value }, 0, secret)
            .map(drop)
    }

    /// Get firmware variable `name`, with `params`, at most `capacity` bytes
    /// of it.
    ///
    /// # Errors
    ///
    /// As [`Self::command`].
    pub fn get_var(
        &mut self,
        sink: &mut dyn Sink,
        name: &'static str,
        params: &[u8],
        capacity: usize,
    ) -> Result<Vec<u8>, DeviceError> {
        let input = Input::Iovar {
            name,
            value: params,
        };
        self.run(
            sink,
            GET_VAR,
            false,
            input,
            capacity.max(input.len()),
            false,
        )
    }

    /// Set firmware variable `name` to the integer `value`.
    ///
    /// # Errors
    ///
    /// As [`Self::command`].
    pub fn set_int(
        &mut self,
        sink: &mut dyn Sink,
        name: &'static str,
        value: u32,
    ) -> Result<(), DeviceError> {
        self.set_var(sink, name, &value.to_le_bytes(), false)
    }

    /// Run command `cmd` setting the integer `value`.
    ///
    /// # Errors
    ///
    /// As [`Self::command`].
    pub fn command_int(
        &mut self,
        sink: &mut dyn Sink,
        cmd: u32,
        value: u32,
    ) -> Result<(), DeviceError> {
        self.command(sink, cmd, true, &value.to_le_bytes(), 0, false)
            .map(drop)
    }

    /// Send the Ethernet frames `next` writes, each at most `most` bytes, at
    /// 802.1D priority `priority`, as many to a call as credit allows, until
    /// `next` answers [`None`] or credit runs out; answers how many went.
    ///
    /// # Errors
    ///
    /// The bus's failure.
    pub fn send_data(
        &mut self,
        priority: u8,
        most: usize,
        mut next: impl FnMut(&mut [u8]) -> Option<usize>,
    ) -> Result<usize, Errno> {
        self.bus
            .send_frames(&mut self.bp, Channel::Data, BDC_HEADER_LEN + most, |body| {
                let (head, frame) = body.split_at_mut(BDC_HEADER_LEN);
                let len = next(frame)?;
                if let Some(head) = head.first_chunk_mut::<BDC_HEADER_LEN>() {
                    encode_bdc(head, priority);
                }
                Some(BDC_HEADER_LEN + len)
            })
    }

    /// Send the Ethernet frame `frame`, waiting within the bound for the
    /// credit to: a handshake frame must go, and in order.
    ///
    /// # Errors
    ///
    /// No credit within the bound, or the bus's failure.
    pub fn send_data_waiting(
        &mut self,
        sink: &mut dyn Sink,
        priority: u8,
        frame: &[u8],
    ) -> Result<(), DeviceError> {
        self.credit(sink, Channel::Data)?;
        let mut unsent = Some(frame);
        let sent = self.send_data(priority, frame.len(), |out| {
            let frame = unsent.take()?;
            out[..frame.len()].copy_from_slice(frame);
            Some(frame.len())
        })?;
        if sent == 1 {
            Ok(())
        } else {
            Err(DeviceError::Malformed)
        }
    }
}

#[cfg(test)]
#[path = "device_tests.rs"]
mod tests;
