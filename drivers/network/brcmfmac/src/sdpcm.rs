//! The framed bus to the radio's processor (SDPCM): frames over function 2,
//! each led by a hardware tag and a header naming its channel, the processor
//! granting transmit credit in every header it sends, and the interrupt and
//! mailbox that say what it raised.
//!
//! Reference: the ISC-licensed Linux brcmfmac `sdio.c`.

use alloc::vec::Vec;

use tairix_abi::Errno;
use tairix_util::secret::wipe;

use crate::backplane::{frame_ops_at_most, read_op, write_op, Backplane, Batch, F1, F2_BLOCK};
use crate::card::Card;
use crate::proto::{DCMD_HEADER_LEN, DCMD_MAXLEN};

/// The SDIO device core's registers.
pub mod regs {
    /// Interrupt status, written 1 to clear.
    pub const INTSTATUS: u32 = 0x20;
    /// The interrupts that reach the host.
    pub const HOSTINTMASK: u32 = 0x24;
    /// The mailbox to the processor.
    pub const TOSBMAILBOX: u32 = 0x40;
    /// The word beside it.
    pub const TOSBMAILBOXDATA: u32 = 0x48;
    /// The word the processor leaves the host.
    pub const TOHOSTMAILBOXDATA: u32 = 0x4C;
}

/// Interrupt status bits.
pub mod int {
    /// The processor holds its flow-control state on.
    pub const FC_STATE: u32 = 0x10;
    /// That state changed.
    pub const FC_CHANGE: u32 = 0x20;
    /// Frames wait for the host.
    pub const FRAME_IND: u32 = 0x40;
    /// The processor left a mailbox word.
    pub const HOST_INT: u32 = 0x80;
    /// The chip came active.
    pub const CHIPACTIVE: u32 = 0x2000_0000;
    /// What the host takes: the mailbox interrupts and chip activity.
    pub const HOST_MASK: u32 = 0x0000_00F0 | CHIPACTIVE;
}

/// Mailbox words.
mod mailbox {
    pub const NAK: u32 = 0x01;
    pub const INT_ACK: u32 = 0x02;
    pub const NAK_HANDLED: u32 = 0x01;
    pub const DEV_READY: u32 = 0x02;
    pub const FLOW: u32 = 0x04;
    pub const FW_READY: u32 = 0x08;
    pub const FW_HALT: u32 = 0x10;
    /// The protocol version this driver speaks.
    pub const VERSION: u32 = 4;
    /// That version, in the word the host leaves the processor.
    pub const HOST_VERSION: u32 = VERSION << 16;
}

/// Function 1's frame-termination registers, and the abort in function 0's.
mod terminate {
    pub const FRAMECTRL: u32 = 0x1000D;
    pub const RF_TERM: u8 = 0x01;
    pub const WF_TERM: u8 = 0x02;
    pub const WFRAMEBC: [u32; 2] = [0x10019, 0x1001A];
    pub const RFRAMEBC: [u32; 2] = [0x1001B, 0x1001C];
    pub const CCCR_ABORT: u32 = 0x06;
    pub const ABORT_F2: u8 = 2;
    /// Checks of the frame-byte counters once a transfer is terminated: it
    /// drains within a few, and the bound only keeps a wedged function from
    /// holding the bus.
    pub const POLLS: usize = 64;
}

/// A frame header's length: the 4-byte tag and the 8-byte software header.
pub const HEADER_LEN: usize = 12;

/// The first read of a frame whose length is not known.
const FIRST_READ: usize = 64;

/// The longest data or event frame.
const MAX_DATA_FRAME: usize = 2048;

/// The longest control frame: the largest response, its header and the
/// bus's margins.
pub const MAX_CONTROL_FRAME: usize =
    DCMD_MAXLEN + DCMD_HEADER_LEN + MAX_DATA_FRAME + F2_BLOCK as usize;

/// The credit a data frame leaves for control frames, so a busy data path
/// never holds a command back.
const CONTROL_RESERVE: u8 = 2;

/// The precedence the processor flow-controls best-effort data under.
const DATA_PRECEDENCE: u8 = 2;

/// Attempts a control frame is given, the transfer terminated between them.
const CONTROL_ATTEMPTS: usize = 3;

/// Transfers that may fail in a row, each ended cleanly, before the bus
/// counts as failed: a CRC error now and then is an SDIO bus at speed, and a
/// bus whose every transfer fails still fails the radio.
const TRANSFER_FAILURES_MAX: u8 = 4;

/// Frames one pass reads before it yields to the radio's other work.
pub const READ_BOUND: usize = 64;

/// A frame's channel.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Channel {
    /// Commands and their responses.
    Control = 0,
    /// The processor's events.
    Event = 1,
    /// Data frames.
    Data = 2,
}

/// The channel superframes and their descriptors arrive on.
const CHANNEL_GLOM: u8 = 3;

/// Why the bus failed.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum BusError {
    /// The card refused or faulted.
    Card(Errno),
    /// The processor halted.
    Halted,
    /// The processor speaks another protocol version.
    Version(u32),
}

impl From<Errno> for BusError {
    fn from(errno: Errno) -> Self {
        Self::Card(errno)
    }
}

/// A frame's header, as received.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Header {
    /// The frame's length, header included.
    pub len: usize,
    /// Its channel.
    pub channel: u8,
    /// It describes a superframe to follow.
    pub glom_descriptor: bool,
    /// The next frame's length, in bytes; 0 when not known.
    pub next_len: usize,
    /// Where its payload begins.
    pub data_offset: usize,
    /// The processor's flow-control bits.
    pub flow: u8,
    /// The highest sequence number the host may send.
    pub window: u8,
}

/// What a frame's first twelve bytes are.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Parsed {
    /// No frame waits.
    Empty,
    /// The tag's check failed.
    Corrupt,
    /// A frame too short to hold its header.
    Runt,
    /// A frame.
    Frame(Header),
}

/// Parse a frame's first twelve bytes.
#[must_use]
pub fn parse(bytes: &[u8; HEADER_LEN]) -> Parsed {
    let len = u16::from_le_bytes([bytes[0], bytes[1]]);
    let check = u16::from_le_bytes([bytes[2], bytes[3]]);
    if len == 0 && check == 0 {
        return Parsed::Empty;
    }
    if len ^ check != 0xFFFF {
        return Parsed::Corrupt;
    }
    let len = usize::from(len);
    if len < HEADER_LEN {
        return Parsed::Runt;
    }
    let next = usize::from(bytes[6]) << 4;
    Parsed::Frame(Header {
        len,
        channel: bytes[5] & 0x0F,
        glom_descriptor: bytes[5] & 0x80 != 0,
        next_len: if next > MAX_DATA_FRAME { 0 } else { next },
        data_offset: usize::from(bytes[7]),
        flow: bytes[8],
        window: bytes[9],
    })
}

/// Write the header of a `len`-byte frame on `channel` with sequence `seq`.
pub fn encode(out: &mut [u8; HEADER_LEN], len: u16, seq: u8, channel: Channel) {
    out[..2].copy_from_slice(&len.to_le_bytes());
    out[2..4].copy_from_slice(&(!len).to_le_bytes());
    out[4] = seq;
    out[5] = channel as u8;
    out[6] = 0;
    out[7] = HEADER_LEN.to_le_bytes()[0];
    out[8..].fill(0);
}

/// Head the frame whose `body_len`-byte body sits after the header's room at
/// `at` in `region` as frame `seq` on `channel`, and clear its padding;
/// answers the length its transfer moves.
fn stage(
    region: &mut [u8],
    at: usize,
    body_len: usize,
    seq: u8,
    channel: Channel,
) -> Result<usize, Errno> {
    let len = HEADER_LEN + body_len;
    let tag = u16::try_from(len).map_err(|_| Errno::LengthOutOfRange)?;
    let moved = padded(len);
    let frame = region
        .get_mut(at..at + moved)
        .ok_or(Errno::LengthOutOfRange)?;
    if let Some(head) = frame.first_chunk_mut::<HEADER_LEN>() {
        encode(head, tag, seq, channel);
    }
    // Padding never carries what an earlier frame left in the region.
    frame[len..].fill(0);
    Ok(moved)
}

/// The length a transfer of `len` bytes moves: whole blocks when it is
/// longer than one and the padding small enough, else whole words.
fn padded(len: usize) -> usize {
    let block = usize::from(F2_BLOCK);
    if len > block {
        let pad = block - len % block;
        if pad < block && len + pad + FIRST_READ < MAX_DATA_FRAME {
            return len + pad;
        }
    }
    len.next_multiple_of(4)
}

/// Read a glom descriptor's subframe lengths into `lengths`, which stays
/// empty for a malformed one: a non-zero count of lengths each at least a
/// header, the first room for the superframe's header too. The superframe
/// is read to the whole block past their sum.
fn descriptor(payload: &[u8], lengths: &mut Vec<u16>) {
    lengths.clear();
    let (pairs, odd) = payload.as_chunks::<2>();
    if pairs.is_empty() || !odd.is_empty() || lengths.try_reserve_exact(pairs.len()).is_err() {
        return;
    }
    lengths.extend(pairs.iter().map(|pair| u16::from_le_bytes(*pair)));
    let shaped = lengths.iter().all(|&len| usize::from(len) >= HEADER_LEN)
        && lengths
            .first()
            .is_some_and(|&first| usize::from(first) >= 2 * HEADER_LEN);
    if !shaped {
        lengths.clear();
    }
}

/// What reading one frame came to.
enum Step {
    /// A frame, its payload at this place in the region.
    Frame(Channel, usize, usize),
    /// Nothing to deliver: a credit update, a descriptor, a skipped frame.
    Skipped,
    /// No frame waits.
    Empty,
}

/// The bus's state.
#[derive(Debug)]
pub struct Sdpcm {
    /// The SDIO device core's registers.
    core: u32,
    tx_seq: u8,
    tx_max: u8,
    flow: u8,
    flow_state: bool,
    /// The processor was refused a frame and has not yet said it handled it.
    nak_pending: bool,
    /// The next frame's length, as the last header announced.
    next_len: usize,
    /// The lengths of a superframe a descriptor announced.
    glom: Vec<u16>,
    /// Frames may wait.
    pending: bool,
    /// Transfers that failed in a row, each ended cleanly.
    failures: u8,
}

impl Sdpcm {
    /// The bus to the processor whose SDIO core's registers are at `core`.
    #[must_use]
    pub const fn new(core: u32) -> Self {
        Self {
            core,
            tx_seq: 0xFF,
            tx_max: 0,
            flow: 0,
            flow_state: false,
            nak_pending: false,
            next_len: 0,
            glom: Vec::new(),
            pending: false,
            failures: 0,
        }
    }

    /// A transfer failed with `errno` and was ended cleanly; answer `errno`
    /// once [`TRANSFER_FAILURES_MAX`] have failed in a row.
    fn failed_transfer(&mut self, errno: Errno) -> Result<(), Errno> {
        self.failures += 1;
        if self.failures >= TRANSFER_FAILURES_MAX {
            return Err(errno);
        }
        Ok(())
    }

    /// Frames may still wait for the host.
    #[must_use]
    pub const fn pending(&self) -> bool {
        self.pending && !self.nak_pending
    }

    /// Whether a frame on `channel` may be sent now.
    #[must_use]
    pub fn may_send(&self, channel: Channel) -> bool {
        self.credit(channel) != 0
    }

    /// How many frames on `channel` may be sent now: the credit, less for
    /// data what is kept for commands, and none for data under flow control.
    fn credit(&self, channel: Channel) -> u8 {
        let reserve = match channel {
            Channel::Control => 0,
            Channel::Event | Channel::Data => {
                if self.flow_state || self.flow & (1 << DATA_PRECEDENCE) != 0 {
                    return 0;
                }
                CONTROL_RESERVE
            }
        };
        let window = self.tx_max.wrapping_sub(self.tx_seq).wrapping_sub(reserve);
        if window & 0x80 == 0 {
            window
        } else {
            0
        }
    }

    /// Tell the processor the protocol version the host speaks, before its
    /// frame function is enabled.
    ///
    /// # Errors
    ///
    /// The card's refusal or fault.
    pub fn announce<C: Card>(&self, bp: &mut Backplane<C>) -> Result<(), Errno> {
        bp.write32(self.core + regs::TOSBMAILBOXDATA, mailbox::HOST_VERSION)
    }

    /// Let the processor raise the interrupts the host takes.
    ///
    /// # Errors
    ///
    /// The card's refusal or fault.
    pub fn unmask<C: Card>(&self, bp: &mut Backplane<C>) -> Result<(), Errno> {
        bp.write32(self.core + regs::HOSTINTMASK, int::HOST_MASK)
    }

    /// Take the interrupt the card raised: acknowledge what the host takes,
    /// follow the processor's flow control and read its mailbox.
    ///
    /// # Errors
    ///
    /// [`BusError::Halted`] for a processor that halted, the version it
    /// speaks if not this driver's, or the card's failure.
    pub fn take_interrupt<C: Card>(&mut self, bp: &mut Backplane<C>) -> Result<(), BusError> {
        let mut status = bp.read32(self.core + regs::INTSTATUS)? & int::HOST_MASK;
        if status == 0 {
            return Ok(());
        }
        bp.write32(self.core + regs::INTSTATUS, status)?;
        self.flow_state = status & int::FC_STATE != 0;
        if status & int::FC_CHANGE != 0 {
            bp.write32(self.core + regs::INTSTATUS, int::FC_CHANGE)?;
            let again = bp.read32(self.core + regs::INTSTATUS)?;
            self.flow_state = again & (int::FC_STATE | int::FC_CHANGE) != 0;
            status |= again & int::HOST_MASK;
        }
        if status & int::HOST_INT != 0 {
            self.mailbox(bp)?;
        }
        if status & int::FRAME_IND != 0 {
            self.pending = true;
        }
        Ok(())
    }

    fn mailbox<C: Card>(&mut self, bp: &mut Backplane<C>) -> Result<(), BusError> {
        let word = bp.read32(self.core + regs::TOHOSTMAILBOXDATA)?;
        bp.write32(self.core + regs::TOSBMAILBOX, mailbox::INT_ACK)?;
        if word & mailbox::FW_HALT != 0 {
            return Err(BusError::Halted);
        }
        if word & mailbox::NAK_HANDLED != 0 {
            self.nak_pending = false;
            self.pending = true;
        }
        if word & (mailbox::DEV_READY | mailbox::FW_READY) != 0 {
            let version = (word >> 16) & 0xFF;
            if version != mailbox::VERSION {
                return Err(BusError::Version(version));
            }
        }
        if word & mailbox::FLOW != 0 {
            self.flow = word.to_le_bytes()[3];
        }
        Ok(())
    }

    /// Follow a valid header's credit and flow control; a window past any
    /// the host could have been granted is taken for two.
    fn follow(&mut self, header: &Header) {
        self.flow = header.flow;
        self.tx_max = if header.window.wrapping_sub(self.tx_seq) > 0x40 {
            self.tx_seq.wrapping_add(2)
        } else {
            header.window
        };
    }

    /// Read at most `bound` frames, a superframe counting as one, giving each
    /// frame's channel and payload to `deliver` as it is read.
    ///
    /// # Errors
    ///
    /// A transfer that could not be ended, or the card's failure once
    /// `TRANSFER_FAILURES_MAX` transfers have failed in a row; one that
    /// failed and ended cleanly is refused, so the processor sends it again.
    /// A malformed frame is skipped: one read whole is dropped, one whose
    /// length cannot be trusted is terminated first.
    pub fn read_frames<C: Card>(
        &mut self,
        bp: &mut Backplane<C>,
        bound: usize,
        deliver: &mut dyn FnMut(Channel, &[u8]),
    ) -> Result<(), BusError> {
        for _ in 0..bound {
            if !self.pending() {
                break;
            }
            if !self.glom.is_empty() {
                self.read_superframe(bp, deliver)?;
                continue;
            }
            match self.read_frame(bp)? {
                Step::Frame(channel, start, end) => {
                    deliver(channel, &bp.card().region()[start..end]);
                }
                Step::Skipped => {}
                Step::Empty => self.pending = false,
            }
        }
        Ok(())
    }

    /// Read one frame, its length announced by the last header or not.
    fn read_frame<C: Card>(&mut self, bp: &mut Backplane<C>) -> Result<Step, BusError> {
        let announced = core::mem::take(&mut self.next_len);
        let first = if announced == 0 {
            FIRST_READ
        } else {
            padded(announced)
        };
        if let Err(errno) = bp.frame(false, 0, first) {
            self.terminate_read(bp, true, true)?;
            self.failed_transfer(errno)?;
            return Ok(Step::Skipped);
        }
        self.failures = 0;
        let mut head = [0u8; HEADER_LEN];
        head.copy_from_slice(&bp.card().region()[..HEADER_LEN]);
        let header = match parse(&head) {
            Parsed::Empty => return Ok(Step::Empty),
            Parsed::Runt => return Ok(Step::Skipped),
            Parsed::Corrupt => {
                self.terminate_read(bp, false, false)?;
                return Ok(Step::Skipped);
            }
            Parsed::Frame(header) => header,
        };
        if announced != 0 && header.len.next_multiple_of(16) != announced {
            self.terminate_read(bp, true, true)?;
            return Ok(Step::Skipped);
        }
        let most = if header.channel == Channel::Control as u8 {
            MAX_CONTROL_FRAME
        } else {
            MAX_DATA_FRAME
        };
        let region_len = bp.card().region().len();
        if header.len > most
            || header.len > region_len
            || header.data_offset < HEADER_LEN
            || header.data_offset > header.len
        {
            self.terminate_read(bp, false, false)?;
            return Ok(Step::Skipped);
        }
        self.follow(&header);
        if announced == 0 && header.len > FIRST_READ {
            let rest = padded(header.len - FIRST_READ);
            if FIRST_READ + rest > region_len {
                self.terminate_read(bp, true, true)?;
                return Ok(Step::Skipped);
            }
            if let Err(errno) = bp.frame(false, FIRST_READ, rest) {
                self.terminate_read(bp, true, true)?;
                self.failed_transfer(errno)?;
                return Ok(Step::Skipped);
            }
        }
        self.next_len = header.next_len;
        let channel = match header.channel {
            0 => Channel::Control,
            1 => Channel::Event,
            2 => Channel::Data,
            CHANNEL_GLOM if header.glom_descriptor => {
                descriptor(&bp.card().region()[HEADER_LEN..header.len], &mut self.glom);
                return Ok(Step::Skipped);
            }
            _ => return Ok(Step::Skipped),
        };
        if header.data_offset == header.len {
            return Ok(Step::Skipped);
        }
        Ok(Step::Frame(channel, header.data_offset, header.len))
    }

    /// Read the superframe a descriptor announced and deliver its frames,
    /// keeping the descriptor's storage for the next.
    fn read_superframe<C: Card>(
        &mut self,
        bp: &mut Backplane<C>,
        deliver: &mut dyn FnMut(Channel, &[u8]),
    ) -> Result<(), BusError> {
        let mut lengths = core::mem::take(&mut self.glom);
        let read = self.superframe(bp, &lengths, deliver);
        lengths.clear();
        self.glom = lengths;
        read
    }

    /// Read the superframe of subframes `lengths` long and deliver them.
    fn superframe<C: Card>(
        &mut self,
        bp: &mut Backplane<C>,
        lengths: &[u16],
        deliver: &mut dyn FnMut(Channel, &[u8]),
    ) -> Result<(), BusError> {
        // The descriptor's announcement is this read's; it says nothing of
        // what follows a superframe that fails.
        self.next_len = 0;
        let Some(&first) = lengths.first() else {
            return Ok(());
        };
        let total: usize = lengths.iter().map(|&len| usize::from(len)).sum();
        let read = total.next_multiple_of(usize::from(F2_BLOCK));
        if read > bp.card().region().len() {
            return self.terminate_read(bp, true, false).map_err(BusError::from);
        }
        if let Err(errno) = bp.frame(false, 0, read) {
            self.terminate_read(bp, true, false)?;
            self.failed_transfer(errno)?;
            return Ok(());
        }
        self.failures = 0;
        let mut head = [0u8; HEADER_LEN];
        head.copy_from_slice(&bp.card().region()[..HEADER_LEN]);
        let Parsed::Frame(header) = parse(&head) else {
            return Ok(());
        };
        let first = usize::from(first);
        if header.channel != CHANNEL_GLOM
            || header.glom_descriptor
            || header.len.next_multiple_of(usize::from(F2_BLOCK)) != read
            || header.data_offset < HEADER_LEN
            || header.data_offset > first
        {
            return Ok(());
        }
        self.follow(&header);
        self.next_len = header.next_len;
        let region = &bp.card().region()[..total];
        let mut start = header.data_offset;
        let mut end = first;
        for (index, &len) in lengths.iter().enumerate() {
            if index > 0 {
                start = end;
                end += usize::from(len);
            }
            let slot = &region[start..end];
            let Some(head) = slot.first_chunk::<HEADER_LEN>() else {
                return Ok(());
            };
            // One malformed subframe ends the superframe: what follows it can
            // no longer be trusted to start where the descriptor said.
            let Parsed::Frame(sub) = parse(head) else {
                return Ok(());
            };
            let channel = match sub.channel {
                1 => Channel::Event,
                2 => Channel::Data,
                _ => return Ok(()),
            };
            if sub.len > slot.len() || sub.data_offset < HEADER_LEN || sub.data_offset > sub.len {
                return Ok(());
            }
            if sub.data_offset < sub.len {
                deliver(channel, &slot[sub.data_offset..sub.len]);
            }
        }
        Ok(())
    }

    /// Terminate the frame being read, aborting function 2's transfer
    /// first when `abort`, and refuse it so the processor sends it again
    /// when `nak`.
    fn terminate_read<C: Card>(
        &mut self,
        bp: &mut Backplane<C>,
        abort: bool,
        nak: bool,
    ) -> Result<(), Errno> {
        end_transfer(bp, abort, terminate::RF_TERM, terminate::RFRAMEBC)?;
        if nak {
            bp.write32(self.core + regs::TOSBMAILBOX, mailbox::NAK)?;
            self.nak_pending = true;
        }
        self.next_len = 0;
        Ok(())
    }

    /// Send a frame of `body_len` bytes on `channel`, `fill` writing the
    /// body into place; a frame carrying a secret is erased from the region
    /// once it has gone, whether or not it went.
    ///
    /// # Errors
    ///
    /// `fill`'s refusal, [`Errno::WouldBlock`] without credit for it,
    /// [`Errno::LengthOutOfRange`] for a frame the region or the header
    /// cannot hold, or the card's failure once the attempts it is given are
    /// spent.
    pub fn send<C: Card>(
        &mut self,
        bp: &mut Backplane<C>,
        channel: Channel,
        body_len: usize,
        secret: bool,
        fill: impl FnOnce(&mut [u8]) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let region = bp.card().region();
        let body = region
            .get_mut(HEADER_LEN..HEADER_LEN + body_len)
            .ok_or(Errno::LengthOutOfRange)?;
        let sent = fill(body).and_then(|()| self.transmit_once(bp, channel, body_len));
        if secret {
            // However the attempt ended, the secret leaves with it.
            let region = bp.card().region();
            let end =
                padded(HEADER_LEN.saturating_add(body_len).min(region.len())).min(region.len());
            wipe(&mut region[..end]);
        }
        sent
    }

    /// Send the frames `next` writes on `channel`, each body at most `most`
    /// bytes, as many to a call as credit and the call's room allow, until it
    /// answers [`None`] or credit runs out; answers how many went.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for a body the region or a header cannot
    /// hold, a transfer that could not be ended, or the card's failure once
    /// `TRANSFER_FAILURES_MAX` transfers have failed in a row. A batch that
    /// failed and ended cleanly is dropped.
    pub fn send_frames<C: Card>(
        &mut self,
        bp: &mut Backplane<C>,
        channel: Channel,
        most: usize,
        mut next: impl FnMut(&mut [u8]) -> Option<usize>,
    ) -> Result<usize, Errno> {
        let most_moved = padded(HEADER_LEN + most);
        let most_ops = frame_ops_at_most(most_moved);
        let mut sent = 0;
        loop {
            let credit = usize::from(self.credit(channel));
            let mut batch: Option<Batch> = None;
            let mut seq = self.tx_seq;
            let mut staged = 0;
            let mut at = 0;
            let mut ended = false;
            while staged < credit
                && at + most_moved <= bp.card().region().len()
                && batch.as_ref().is_none_or(|batch| batch.has_room(most_ops))
            {
                let body = bp
                    .card()
                    .region()
                    .get_mut(at + HEADER_LEN..at + HEADER_LEN + most)
                    .ok_or(Errno::LengthOutOfRange)?;
                let Some(body_len) = next(body) else {
                    ended = true;
                    break;
                };
                if body_len > most {
                    return Err(Errno::LengthOutOfRange);
                }
                let moved = stage(bp.card().region(), at, body_len, seq, channel)?;
                let batch = match &mut batch {
                    Some(batch) => batch,
                    None => batch.insert(bp.frame_batch()?),
                };
                bp.push_frame(batch, true, at, moved)?;
                seq = seq.wrapping_add(1);
                staged += 1;
                at += moved;
            }
            let Some(batch) = batch else {
                return Ok(sent);
            };
            if let Err(errno) = bp.run(&batch) {
                Self::terminate_write(bp)?;
                self.failed_transfer(errno)?;
                // The batch is lost as a frame on the air is, and the
                // sequence stays where the firmware last took one.
                return Ok(sent);
            }
            self.failures = 0;
            self.tx_seq = seq;
            sent += staged;
            if ended {
                return Ok(sent);
            }
        }
    }

    /// Send the frame whose body is in place, as [`Self::send`] does,
    /// leaving the region as the attempt left it.
    fn transmit_once<C: Card>(
        &mut self,
        bp: &mut Backplane<C>,
        channel: Channel,
        body_len: usize,
    ) -> Result<(), Errno> {
        if !self.may_send(channel) {
            return Err(Errno::WouldBlock);
        }
        let moved = stage(bp.card().region(), 0, body_len, self.tx_seq, channel)?;
        let attempts = if channel == Channel::Control {
            CONTROL_ATTEMPTS
        } else {
            1
        };
        let mut sent = Err(Errno::DeviceFault);
        for _ in 0..attempts {
            sent = bp.frame(true, 0, moved);
            if sent.is_ok() {
                break;
            }
            Self::terminate_write(bp)?;
        }
        sent?;
        self.failures = 0;
        self.tx_seq = self.tx_seq.wrapping_add(1);
        Ok(())
    }

    /// Terminate a frame function 2 did not take.
    fn terminate_write<C: Card>(bp: &mut Backplane<C>) -> Result<(), Errno> {
        end_transfer(bp, true, terminate::WF_TERM, terminate::WFRAMEBC)
    }
}

/// End the transfer the frame-control bit `term` names, function 2's
/// transfer aborted first when `abort`, and wait within the bound for its
/// byte `counters` to drain; the writes go with the first check, in one call.
///
/// # Errors
///
/// [`Errno::TimedOut`] for counters that never drain, or the card's failure.
fn end_transfer<C: Card>(
    bp: &mut Backplane<C>,
    abort: bool,
    term: u8,
    counters: [u32; 2],
) -> Result<(), Errno> {
    let mut batch = Batch::default();
    if abort {
        batch.push(write_op(0, terminate::CCCR_ABORT, terminate::ABORT_F2))?;
    }
    batch.push(write_op(F1, terminate::FRAMECTRL, term))?;
    for _ in 0..terminate::POLLS {
        let at = batch.ops().len();
        batch.push(read_op(F1, counters[1]))?;
        batch.push(read_op(F1, counters[0]))?;
        if bp.run(&batch)?.get(at..at + 2) == Some(&[0, 0]) {
            return Ok(());
        }
        batch = Batch::default();
    }
    // A count that never empties is a bus the radio no longer drives.
    Err(Errno::TimedOut)
}

#[cfg(test)]
#[path = "sdpcm_tests.rs"]
mod tests;
