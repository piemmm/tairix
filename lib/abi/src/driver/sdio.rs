//! `sdio-v1`: an SDIO card's channel, served by the host that enumerated the
//! card to the driver bound to its node (`plans/WIRELESS.md` W17).
//!
//! The host publishes the card's node with the card's identity, an endpoint of
//! [`SDIO_CARD_ENDPOINTS`] and a shared region of [`SDIO_BUFFER_LEN`] bytes; the
//! driver loaded for that node inherits a grant of each, and nobody else can
//! call. A request is a batch of I/O operations run in order — `CMD52` byte
//! accesses and `CMD53` transfers through the region — or a function's enable,
//! its block size, or the wait for the card's interrupt.
//!
//! Function 0, the card's common registers, is the host's: a driver reads it
//! freely but writes only what [`common_write_admitted`] admits, so the bus
//! settings the host keeps never change under it.
//!
//! Reference: SD Specifications Part E1, SDIO Simplified Specification v3.00
//! (`CMD52`, `CMD53`, the CCCR and FBR).

use crate::hwtree::NodeEndpointBlock;
use crate::le::{put_u16, put_u32, read_u16, read_u32};
use crate::reply::{decode_status_reply, encode_status_reply, STATUS_REPLY_LEN};
use crate::Errno;

/// The card channels SDIO hosts serve, indexed by the host's node id: a
/// device channel, served by the host's driver alone.
pub const SDIO_CARD_ENDPOINTS: NodeEndpointBlock = NodeEndpointBlock::tagged(*b"SD");

/// Magic opening every request frame (`"SDIO"`).
pub const SDIO_REQUEST_MAGIC: u32 = u32::from_le_bytes(*b"SDIO");

/// The `sdio-v1` protocol version.
pub const SDIO_VERSION_V1: u16 = 1;

/// The most operations one batch carries: a defence, not a capacity.
pub const SDIO_MAX_OPS: usize = 16;

/// Bytes of the region a card's driver is granted: a firmware chunk or a run
/// of received frames in one transfer.
pub const SDIO_BUFFER_LEN: usize = 64 * 1024;

/// The I/O functions a card may have, numbered from 1; function 0 is its
/// common registers.
pub const SDIO_IO_FUNCTIONS: u8 = 7;

/// The highest register address `CMD52` and `CMD53` reach: their 17-bit
/// field.
pub const SDIO_ADDRESS_MAX: u32 = (1 << 17) - 1;

/// The most bytes one byte-mode `CMD53` moves.
pub const SDIO_BYTE_MODE_MAX: u16 = 512;

/// The most blocks one block-mode `CMD53` moves: its 9-bit count, which a
/// zero would leave open-ended.
pub const SDIO_BLOCK_COUNT_MAX: u16 = 511;

/// The largest block size the protocol carries, the most any function
/// declares.
pub const SDIO_BLOCK_SIZE_MAX: u16 = 2048;

/// Function 0's interrupt-enable register (CCCR `0x04`): the master enable
/// and one bit per function.
pub const CCCR_INT_ENABLE: u32 = 0x04;

/// Function 0's interrupt-pending register (CCCR `0x05`).
pub const CCCR_INT_PENDING: u32 = 0x05;

/// Function 0's I/O abort register (CCCR `0x06`).
pub const CCCR_ABORT: u32 = 0x06;

/// The abort register's function-select bits.
const ABORT_FUNCTION: u8 = 0b111;

/// The first of function 0's vendor-unique registers.
pub const CCCR_VENDOR_FIRST: u32 = 0xF0;

/// The last of function 0's vendor-unique registers.
pub const CCCR_VENDOR_LAST: u32 = 0xFF;

/// Whether a card's driver may write `value` to function 0's register at
/// `address`: the interrupt enables, an abort of one I/O function, and the
/// vendor-unique registers. Never the bus settings, function enables and
/// block sizes the host keeps, nor a reset of the card.
#[must_use]
pub const fn common_write_admitted(address: u32, value: u8) -> bool {
    match address {
        CCCR_INT_ENABLE | CCCR_VENDOR_FIRST..=CCCR_VENDOR_LAST => true,
        CCCR_ABORT => value & !ABORT_FUNCTION == 0 && value != 0,
        _ => false,
    }
}

/// A request's header: magic, version, operation and a reserved byte.
const HEADER_LEN: usize = 8;

/// A reply's header: the status word and a reserved word.
const REPLY_HEADER_LEN: usize = 8;

/// One operation's wire form.
const OP_LEN: usize = 16;

/// A batch's body before its operations: the count.
const BATCH_HEAD_LEN: usize = 4;

/// A function operation's body: the function, its value and padding.
const FUNCTION_BODY_LEN: usize = 4;

/// The longest request frame.
pub const SDIO_MAX_REQUEST: usize = HEADER_LEN + BATCH_HEAD_LEN + SDIO_MAX_OPS * OP_LEN;

/// A facts reply's body.
const FACTS_LEN: usize = 12 + 2 * SDIO_IO_FUNCTIONS as usize;

/// A transfer reply's body: the operations completed, the fault, and the byte
/// each operation read.
const TRANSFER_REPLY_LEN: usize = 8 + SDIO_MAX_OPS;

/// The longest reply frame.
pub const SDIO_MAX_REPLY: usize = REPLY_HEADER_LEN
    + if FACTS_LEN > TRANSFER_REPLY_LEN {
        FACTS_LEN
    } else {
        TRANSFER_REPLY_LEN
    };

/// The operation a request carries.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SdioOp {
    /// The card's facts.
    Facts = 1,
    /// Run a batch of I/O operations.
    Transfer = 2,
    /// Enable or disable an I/O function.
    EnableFunction = 3,
    /// Set an I/O function's block size.
    SetBlockSize = 4,
    /// Wait for the card's interrupt, arming it.
    AwaitInterrupt = 5,
}

impl SdioOp {
    const fn from_u8(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::Facts),
            2 => Some(Self::Transfer),
            3 => Some(Self::EnableFunction),
            4 => Some(Self::SetBlockSize),
            5 => Some(Self::AwaitInterrupt),
            _ => None,
        }
    }
}

/// A `CMD52` access of one register.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Direct {
    /// The function, 0 for the common registers.
    pub function: u8,
    /// The register's address.
    pub address: u32,
    /// The byte written, or [`None`] for a read.
    pub write: Option<u8>,
    /// A write reads the register back in the same command.
    pub read_back: bool,
}

/// How much one `CMD53` moves.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Extent {
    /// This many bytes, 1 to [`SDIO_BYTE_MODE_MAX`].
    Bytes(u16),
    /// This many of the function's blocks, 1 to [`SDIO_BLOCK_COUNT_MAX`].
    Blocks(u16),
}

/// A `CMD53` transfer between a function and the shared region.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Extended {
    /// The function, 0 for the common registers.
    pub function: u8,
    /// The first register's address.
    pub address: u32,
    /// The region's bytes go to the card.
    pub write: bool,
    /// Each byte goes to the next address, rather than all to one FIFO.
    pub increment: bool,
    /// How much it moves.
    pub extent: Extent,
    /// Where in the region the bytes are.
    pub offset: u32,
}

/// One I/O operation of a batch.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum IoOp {
    /// A `CMD52` access.
    Direct(Direct),
    /// A `CMD53` transfer.
    Extended(Extended),
}

impl IoOp {
    /// The function the operation reaches.
    #[must_use]
    pub const fn function(&self) -> u8 {
        match self {
            Self::Direct(direct) => direct.function,
            Self::Extended(extended) => extended.function,
        }
    }

    /// Check the operation's shape: a function the protocol numbers, an
    /// address the commands reach, a count in range, bytes inside the region
    /// (for a block-mode transfer, its first block's least, the block size
    /// being the host's to apply), and a write of function 0 only where it
    /// is admitted.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for a function, address or count out of range,
    /// [`Errno::LengthOutOfRange`] for bytes past the region, and
    /// [`Errno::PermissionDenied`] for a write of function 0 it refuses.
    pub fn validate(&self) -> Result<(), Errno> {
        if self.function() > SDIO_IO_FUNCTIONS {
            return Err(Errno::OutOfRange);
        }
        match self {
            Self::Direct(direct) => {
                if direct.address > SDIO_ADDRESS_MAX || (direct.read_back && direct.write.is_none())
                {
                    return Err(Errno::OutOfRange);
                }
                match direct.write {
                    Some(value)
                        if direct.function == 0
                            && !common_write_admitted(direct.address, value) =>
                    {
                        Err(Errno::PermissionDenied)
                    }
                    _ => Ok(()),
                }
            }
            Self::Extended(extended) => {
                if extended.address > SDIO_ADDRESS_MAX {
                    return Err(Errno::OutOfRange);
                }
                let (counted, least) = match extended.extent {
                    Extent::Bytes(bytes) => (
                        (1..=SDIO_BYTE_MODE_MAX).contains(&bytes),
                        usize::from(bytes),
                    ),
                    Extent::Blocks(blocks) => (
                        (1..=SDIO_BLOCK_COUNT_MAX).contains(&blocks),
                        usize::from(blocks),
                    ),
                };
                if !counted {
                    return Err(Errno::OutOfRange);
                }
                let end = usize::try_from(extended.offset)
                    .ok()
                    .and_then(|offset| offset.checked_add(least));
                if end.is_none_or(|end| end > SDIO_BUFFER_LEN) {
                    return Err(Errno::LengthOutOfRange);
                }
                if extended.function == 0 && extended.write {
                    return Err(Errno::PermissionDenied);
                }
                Ok(())
            }
        }
    }

    fn encode(&self, out: &mut [u8; OP_LEN]) {
        out.fill(0);
        match self {
            Self::Direct(direct) => {
                out[0] = 1;
                out[1] = direct.function;
                out[2] = u8::from(direct.write.is_some()) | u8::from(direct.read_back) << 1;
                out[3] = direct.write.unwrap_or(0);
                put_u32(out, 4, direct.address);
            }
            Self::Extended(extended) => {
                let (blocks, count) = match extended.extent {
                    Extent::Bytes(bytes) => (false, bytes),
                    Extent::Blocks(blocks) => (true, blocks),
                };
                out[0] = 2;
                out[1] = extended.function;
                out[2] = u8::from(extended.write)
                    | u8::from(extended.increment) << 1
                    | u8::from(blocks) << 2;
                put_u32(out, 4, extended.address);
                put_u16(out, 8, count);
                put_u32(out, 12, extended.offset);
            }
        }
    }

    /// The operation `wire` spells; [`IoBatch::new`] checks it.
    fn decode(wire: &[u8; OP_LEN]) -> Result<Self, Errno> {
        Ok(match wire[0] {
            1 => {
                if wire[2] & !0b11 != 0 || wire[8..].iter().any(|&b| b != 0) {
                    return Err(Errno::BadMagic);
                }
                let write = wire[2] & 1 != 0;
                if !write && wire[3] != 0 {
                    return Err(Errno::BadMagic);
                }
                Self::Direct(Direct {
                    function: wire[1],
                    address: read_u32(wire, 4),
                    write: write.then_some(wire[3]),
                    read_back: wire[2] & 0b10 != 0,
                })
            }
            2 => {
                if wire[2] & !0b111 != 0 || wire[3] != 0 || wire[10..12] != [0, 0] {
                    return Err(Errno::BadMagic);
                }
                let count = read_u16(wire, 8);
                let extent = if wire[2] & 0b100 != 0 {
                    Extent::Blocks(count)
                } else {
                    Extent::Bytes(count)
                };
                Self::Extended(Extended {
                    function: wire[1],
                    address: read_u32(wire, 4),
                    write: wire[2] & 1 != 0,
                    increment: wire[2] & 0b10 != 0,
                    extent,
                    offset: read_u32(wire, 12),
                })
            }
            _ => return Err(Errno::OutOfRange),
        })
    }
}

/// A batch of I/O operations, run in order, the first failure ending it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct IoBatch {
    ops: [IoOp; SDIO_MAX_OPS],
    count: u8,
}

impl IoBatch {
    /// A batch of `ops`, each validated.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for no operation or more than
    /// [`SDIO_MAX_OPS`], or the first operation's refusal
    /// ([`IoOp::validate`]).
    pub fn new(ops: &[IoOp]) -> Result<Self, Errno> {
        let count = u8::try_from(ops.len())
            .ok()
            .filter(|&count| (1..=SDIO_MAX_OPS).contains(&usize::from(count)))
            .ok_or(Errno::LengthOutOfRange)?;
        let mut held = [IoOp::Direct(Direct {
            function: 0,
            address: 0,
            write: None,
            read_back: false,
        }); SDIO_MAX_OPS];
        for (slot, op) in held.iter_mut().zip(ops) {
            op.validate()?;
            *slot = *op;
        }
        Ok(Self { ops: held, count })
    }

    /// The batch's operations.
    #[must_use]
    pub fn ops(&self) -> &[IoOp] {
        &self.ops[..usize::from(self.count)]
    }
}

/// A decoded request.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
// A plain value built once per call: `lib/abi` links no allocator to box the
// batch with.
#[allow(clippy::large_enum_variant)]
pub enum SdioRequest {
    /// The card's facts.
    Facts,
    /// Run a batch.
    Transfer(IoBatch),
    /// Enable an I/O function, or disable it.
    EnableFunction {
        /// The function, 1 to [`SDIO_IO_FUNCTIONS`].
        function: u8,
        /// Enable rather than disable.
        enable: bool,
    },
    /// Set an I/O function's block size.
    SetBlockSize {
        /// The function, 1 to [`SDIO_IO_FUNCTIONS`].
        function: u8,
        /// The size, 1 to [`SDIO_BLOCK_SIZE_MAX`].
        size: u16,
    },
    /// Wait for the card's interrupt, arming it; answered when it fires.
    AwaitInterrupt,
}

impl SdioRequest {
    /// The operation the request carries.
    #[must_use]
    pub const fn op(&self) -> SdioOp {
        match self {
            Self::Facts => SdioOp::Facts,
            Self::Transfer(_) => SdioOp::Transfer,
            Self::EnableFunction { .. } => SdioOp::EnableFunction,
            Self::SetBlockSize { .. } => SdioOp::SetBlockSize,
            Self::AwaitInterrupt => SdioOp::AwaitInterrupt,
        }
    }

    /// Encode the request into `out`, answering its length.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for a function or block size out of range, and
    /// [`Errno::BufferTooSmall`] if `out` cannot hold it.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, Errno> {
        match *self {
            Self::EnableFunction { function, .. } => io_function(function)?,
            Self::SetBlockSize { function, size } => {
                io_function(function)?;
                if !(1..=SDIO_BLOCK_SIZE_MAX).contains(&size) {
                    return Err(Errno::OutOfRange);
                }
            }
            Self::Facts | Self::Transfer(_) | Self::AwaitInterrupt => {}
        }
        let len = HEADER_LEN
            + match self {
                Self::Facts | Self::AwaitInterrupt => 0,
                Self::Transfer(batch) => BATCH_HEAD_LEN + batch.ops().len() * OP_LEN,
                Self::EnableFunction { .. } | Self::SetBlockSize { .. } => FUNCTION_BODY_LEN,
            };
        let frame = out.get_mut(..len).ok_or(Errno::BufferTooSmall)?;
        frame.fill(0);
        put_u32(frame, 0, SDIO_REQUEST_MAGIC);
        put_u16(frame, 4, SDIO_VERSION_V1);
        frame[6] = self.op() as u8;
        match self {
            Self::Facts | Self::AwaitInterrupt => {}
            Self::Transfer(batch) => {
                put_u32(frame, HEADER_LEN, u32::from(batch.count));
                let (slots, _) = frame[HEADER_LEN + BATCH_HEAD_LEN..].as_chunks_mut::<OP_LEN>();
                for (slot, op) in slots.iter_mut().zip(batch.ops()) {
                    op.encode(slot);
                }
            }
            Self::EnableFunction { function, enable } => {
                frame[HEADER_LEN] = *function;
                frame[HEADER_LEN + 1] = u8::from(*enable);
            }
            Self::SetBlockSize { function, size } => {
                frame[HEADER_LEN] = *function;
                put_u16(frame, HEADER_LEN + 2, *size);
            }
        }
        Ok(len)
    }

    /// Decode a request frame.
    ///
    /// # Errors
    ///
    /// * [`Errno::LengthOutOfRange`] — not exactly its operation's length, or
    ///   a batch [`IoBatch::new`] refuses for its length.
    /// * [`Errno::BadMagic`] — a wrong magic or a dirty reserved byte.
    /// * [`Errno::AbiVersionUnsupported`] — not [`SDIO_VERSION_V1`].
    /// * [`Errno::OutOfRange`] — an unknown operation, a function or size out
    ///   of range, or an operation [`IoOp::validate`] refuses.
    pub fn decode(bytes: &[u8]) -> Result<Self, Errno> {
        let header = bytes.get(..HEADER_LEN).ok_or(Errno::LengthOutOfRange)?;
        if read_u32(header, 0) != SDIO_REQUEST_MAGIC || header[7] != 0 {
            return Err(Errno::BadMagic);
        }
        if read_u16(header, 4) != SDIO_VERSION_V1 {
            return Err(Errno::AbiVersionUnsupported);
        }
        let op = SdioOp::from_u8(header[6]).ok_or(Errno::OutOfRange)?;
        let body = &bytes[HEADER_LEN..];
        match op {
            SdioOp::Facts | SdioOp::AwaitInterrupt => {
                if !body.is_empty() {
                    return Err(Errno::LengthOutOfRange);
                }
                Ok(if op == SdioOp::Facts {
                    Self::Facts
                } else {
                    Self::AwaitInterrupt
                })
            }
            SdioOp::EnableFunction | SdioOp::SetBlockSize => {
                let body: &[u8; FUNCTION_BODY_LEN] =
                    body.try_into().map_err(|_| Errno::LengthOutOfRange)?;
                let function = body[0];
                io_function(function)?;
                if op == SdioOp::EnableFunction {
                    if body[1] > 1 || body[2..] != [0, 0] {
                        return Err(Errno::BadMagic);
                    }
                    return Ok(Self::EnableFunction {
                        function,
                        enable: body[1] == 1,
                    });
                }
                if body[1] != 0 {
                    return Err(Errno::BadMagic);
                }
                let size = read_u16(body, 2);
                if !(1..=SDIO_BLOCK_SIZE_MAX).contains(&size) {
                    return Err(Errno::OutOfRange);
                }
                Ok(Self::SetBlockSize { function, size })
            }
            SdioOp::Transfer => {
                let count = body
                    .get(..BATCH_HEAD_LEN)
                    .map(|head| read_u32(head, 0))
                    .and_then(|count| usize::try_from(count).ok())
                    .filter(|&count| (1..=SDIO_MAX_OPS).contains(&count))
                    .ok_or(Errno::LengthOutOfRange)?;
                if body.len() != BATCH_HEAD_LEN + count * OP_LEN {
                    return Err(Errno::LengthOutOfRange);
                }
                let mut ops = [IoOp::Direct(Direct {
                    function: 0,
                    address: 0,
                    write: None,
                    read_back: false,
                }); SDIO_MAX_OPS];
                let (wires, _) = body[BATCH_HEAD_LEN..].as_chunks::<OP_LEN>();
                for (slot, wire) in ops.iter_mut().zip(wires) {
                    *slot = IoOp::decode(wire)?;
                }
                IoBatch::new(&ops[..count]).map(Self::Transfer)
            }
        }
    }
}

/// `function`, if it is an I/O function: 1 to [`SDIO_IO_FUNCTIONS`].
fn io_function(function: u8) -> Result<(), Errno> {
    if (1..=SDIO_IO_FUNCTIONS).contains(&function) {
        Ok(())
    } else {
        Err(Errno::OutOfRange)
    }
}

/// What the host knows of the card it published.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CardFacts {
    /// The manufacturer code from the card's CIS.
    pub vendor: u16,
    /// The card's identifier from its CIS.
    pub device: u16,
    /// How many I/O functions it has, 1 to [`SDIO_IO_FUNCTIONS`].
    pub functions: u8,
    /// The bus is four data lines wide rather than one.
    pub wide_bus: bool,
    /// The SD clock the bus runs at, in Hz.
    pub clock_hz: u32,
    /// Each I/O function's largest block size, from its CIS; zero for a
    /// function the card lacks.
    pub max_block: [u16; SDIO_IO_FUNCTIONS as usize],
}

/// How a batch failed: the operation that did, and why.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SdioFault {
    /// The index of the operation that failed; the ones before it completed.
    pub at: u8,
    /// Why it failed.
    pub error: Errno,
}

/// What a batch read: one byte per operation, the register a direct access
/// read, zero for a transfer.
pub type ReadBytes = [u8; SDIO_MAX_OPS];

/// Frame a refusal of a request, or the success of one answered by status
/// alone ([`SdioOp::EnableFunction`], [`SdioOp::SetBlockSize`],
/// [`SdioOp::AwaitInterrupt`]).
///
/// # Errors
///
/// [`Errno::BufferTooSmall`] if `out` cannot hold the status word.
pub fn encode_status(out: &mut [u8], outcome: Result<(), Errno>) -> Result<usize, Errno> {
    let frame = out
        .get_mut(..STATUS_REPLY_LEN)
        .ok_or(Errno::BufferTooSmall)?;
    frame.copy_from_slice(&encode_status_reply(outcome));
    Ok(STATUS_REPLY_LEN)
}

/// Decode a reply answered by status alone.
///
/// # Errors
///
/// The refusal it carries, or [`Errno::BadMagic`] for a frame of another
/// length.
pub fn decode_status(bytes: &[u8]) -> Result<(), Errno> {
    decode_status_reply(bytes)?;
    if bytes.len() == STATUS_REPLY_LEN {
        Ok(())
    } else {
        Err(Errno::BadMagic)
    }
}

/// A success frame with a body of `body_len` zeroed bytes, and its length.
fn success_frame(out: &mut [u8], body_len: usize) -> Result<(&mut [u8], usize), Errno> {
    let len = REPLY_HEADER_LEN + body_len;
    let frame = out.get_mut(..len).ok_or(Errno::BufferTooSmall)?;
    frame.fill(0);
    frame[..STATUS_REPLY_LEN].copy_from_slice(&encode_status_reply(Ok(())));
    Ok((&mut frame[REPLY_HEADER_LEN..], len))
}

/// The body of a success reply of `body_len` bytes, or the refusal it carries.
fn success_body(bytes: &[u8], body_len: usize) -> Result<&[u8], Errno> {
    decode_status_reply(bytes)?;
    if bytes.len() != REPLY_HEADER_LEN + body_len || read_u32(bytes, STATUS_REPLY_LEN) != 0 {
        return Err(Errno::BadMagic);
    }
    Ok(&bytes[REPLY_HEADER_LEN..])
}

/// Frame the reply to [`SdioOp::Facts`].
///
/// # Errors
///
/// [`Errno::OutOfRange`] for a function count out of range, and
/// [`Errno::BufferTooSmall`] if `out` cannot hold it.
pub fn encode_facts_reply(out: &mut [u8], facts: &CardFacts) -> Result<usize, Errno> {
    io_function(facts.functions)?;
    let (body, len) = success_frame(out, FACTS_LEN)?;
    put_u16(body, 0, facts.vendor);
    put_u16(body, 2, facts.device);
    body[4] = facts.functions;
    body[5] = u8::from(facts.wide_bus);
    put_u32(body, 8, facts.clock_hz);
    for (at, &size) in facts.max_block.iter().enumerate() {
        put_u16(body, 12 + 2 * at, size);
    }
    Ok(len)
}

/// Decode the reply to [`SdioOp::Facts`].
///
/// # Errors
///
/// The refusal it carries, or [`Errno::BadMagic`] for a malformed frame.
pub fn decode_facts_reply(bytes: &[u8]) -> Result<CardFacts, Errno> {
    let body = success_body(bytes, FACTS_LEN)?;
    if body[5] > 1 || body[6..8] != [0, 0] {
        return Err(Errno::BadMagic);
    }
    let functions = body[4];
    if !(1..=SDIO_IO_FUNCTIONS).contains(&functions) {
        return Err(Errno::BadMagic);
    }
    let mut max_block = [0u16; SDIO_IO_FUNCTIONS as usize];
    for (at, size) in max_block.iter_mut().enumerate() {
        *size = read_u16(body, 12 + 2 * at);
    }
    Ok(CardFacts {
        vendor: read_u16(body, 0),
        device: read_u16(body, 2),
        functions,
        wide_bus: body[5] == 1,
        clock_hz: read_u32(body, 8),
        max_block,
    })
}

/// Frame the reply to [`SdioOp::Transfer`]: how many operations completed,
/// the fault that ended it, and what each read.
///
/// # Errors
///
/// [`Errno::BufferTooSmall`] if `out` cannot hold it.
pub fn encode_transfer_reply(
    out: &mut [u8],
    outcome: Result<&ReadBytes, (SdioFault, &ReadBytes)>,
) -> Result<usize, Errno> {
    let (body, len) = success_frame(out, TRANSFER_REPLY_LEN)?;
    let read = match outcome {
        Ok(read) => {
            body[0] = u8::MAX;
            read
        }
        Err((fault, read)) => {
            body[0] = fault.at;
            body[4..8].copy_from_slice(&encode_status_reply(Err(fault.error)));
            read
        }
    };
    body[8..].copy_from_slice(read);
    Ok(len)
}

/// Decode the reply to [`SdioOp::Transfer`].
///
/// # Errors
///
/// The refusal the frame carries, or [`Errno::BadMagic`] for a malformed one;
/// a batch that ran and failed answers `Ok(Err(..))`, with what the
/// operations before the failed one read.
pub fn decode_transfer_reply(
    bytes: &[u8],
) -> Result<Result<ReadBytes, (SdioFault, ReadBytes)>, Errno> {
    let body = success_body(bytes, TRANSFER_REPLY_LEN)?;
    if body[1..4] != [0, 0, 0] {
        return Err(Errno::BadMagic);
    }
    let mut read = [0u8; SDIO_MAX_OPS];
    read.copy_from_slice(&body[8..]);
    match body[0] {
        u8::MAX => {
            if body[4..8] != [0; 4] {
                return Err(Errno::BadMagic);
            }
            Ok(Ok(read))
        }
        at if usize::from(at) < SDIO_MAX_OPS => {
            let status = i32::from_le_bytes([body[4], body[5], body[6], body[7]]);
            let error = Errno::try_from_status(status).ok_or(Errno::BadMagic)?;
            Ok(Err((SdioFault { at, error }, read)))
        }
        _ => Err(Errno::BadMagic),
    }
}

#[cfg(test)]
#[path = "sdio_tests.rs"]
mod tests;
