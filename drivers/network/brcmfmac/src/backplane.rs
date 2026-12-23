//! The chip's backplane as function 1 reaches it: a 32 KiB window the
//! address registers place, 32-bit accesses through it, and bulk RAM
//! transfers split at the window's edges.

use tairix_abi::driver::sdio::{
    Direct, Extended, Extent, IoOp, ReadBytes, SDIO_BLOCK_COUNT_MAX, SDIO_BYTE_MODE_MAX,
    SDIO_MAX_OPS,
};
use tairix_abi::Errno;

use crate::card::Card;

/// The backplane function.
pub const F1: u8 = 1;

/// The window's three address registers, bits 15–8, 23–16 and 31–24.
const SBADDR: [u32; 3] = [0x1000A, 0x1000B, 0x1000C];

/// The window's size, and the mask of the address bits it places.
const WINDOW: u32 = 0x8000;
const WINDOW_MASK: u32 = !(WINDOW - 1);

/// Set in a function-1 address inside the window: a 32-bit backplane
/// access, which moves whole words.
const ACCESS_32: u32 = 0x8000;

/// Function 1's block size, set at bring-up.
pub const F1_BLOCK: u16 = 64;

/// The frame function.
pub const F2: u8 = 2;

/// Function 2's block size, set at bring-up.
pub const F2_BLOCK: u16 = 512;

/// Where the window sits for frame transfers: `ChipCommon`, whose address in
/// the window is function 2's FIFO.
const F2_WINDOW: u32 = crate::chip::ENUM_BASE;

/// A batch of operations, sent as one call.
pub struct Batch {
    ops: [IoOp; SDIO_MAX_OPS],
    len: usize,
    /// The window the batch places: where it sits once the batch has run.
    window: Option<u32>,
}

impl Default for Batch {
    fn default() -> Self {
        Self {
            ops: [IoOp::Direct(Direct {
                function: 0,
                address: 0,
                write: None,
                read_back: false,
            }); SDIO_MAX_OPS],
            len: 0,
            window: None,
        }
    }
}

impl Batch {
    /// Append `op`.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] once the batch holds [`SDIO_MAX_OPS`].
    pub fn push(&mut self, op: IoOp) -> Result<(), Errno> {
        let slot = self.ops.get_mut(self.len).ok_or(Errno::LengthOutOfRange)?;
        *slot = op;
        self.len += 1;
        Ok(())
    }

    /// Room for `count` more operations.
    #[must_use]
    pub const fn has_room(&self, count: usize) -> bool {
        self.len + count <= SDIO_MAX_OPS
    }

    /// Its operations.
    #[must_use]
    pub fn ops(&self) -> &[IoOp] {
        &self.ops[..self.len]
    }
}

/// How function 2 moves `len` bytes, rounded to a word: whole blocks, then
/// the rest in one byte transfer, each with the offset it starts at.
fn frame_extents(len: usize) -> impl Iterator<Item = (Extent, usize)> {
    let len = len.next_multiple_of(4);
    let block = usize::from(F2_BLOCK);
    let mut moved = 0;
    core::iter::from_fn(move || {
        let left = len.checked_sub(moved).filter(|&left| left > 0)?;
        let (extent, count) = if left >= block {
            let blocks = (left / block).min(usize::from(SDIO_BLOCK_COUNT_MAX));
            (Extent::Blocks(u16::try_from(blocks).ok()?), blocks * block)
        } else {
            (Extent::Bytes(u16::try_from(left).ok()?), left)
        };
        let at = moved;
        moved += count;
        Some((extent, at))
    })
}

/// The operations a frame transfer of `len` bytes takes.
#[must_use]
pub fn frame_ops(len: usize) -> usize {
    frame_extents(len).count()
}

/// The most operations a frame transfer of at most `len` bytes takes: the
/// block transfers its whole blocks need, and one for a remainder, which a
/// shorter frame may have where `len` itself has none.
#[must_use]
pub fn frame_ops_at_most(len: usize) -> usize {
    let blocks = len.next_multiple_of(4) / usize::from(F2_BLOCK);
    blocks.div_ceil(usize::from(SDIO_BLOCK_COUNT_MAX)) + 1
}

/// A direct read of `function`'s register `address`.
#[must_use]
pub const fn read_op(function: u8, address: u32) -> IoOp {
    IoOp::Direct(Direct {
        function,
        address,
        write: None,
        read_back: false,
    })
}

/// A direct write of `value` to `function`'s register `address`.
#[must_use]
pub const fn write_op(function: u8, address: u32, value: u8) -> IoOp {
    IoOp::Direct(Direct {
        function,
        address,
        write: Some(value),
        read_back: false,
    })
}

/// The chip's backplane over its card.
pub struct Backplane<C> {
    card: C,
    /// The window's base, while it is known.
    window: Option<u32>,
}

impl<C: Card> Backplane<C> {
    /// The backplane of `card`, its window not yet placed.
    pub const fn new(card: C) -> Self {
        Self { card, window: None }
    }

    /// The card.
    pub fn card(&mut self) -> &mut C {
        &mut self.card
    }

    /// Run `batch`: the window is where it placed it once it has run, and
    /// unknown if it failed.
    ///
    /// # Errors
    ///
    /// The card's refusal or fault.
    pub fn run(&mut self, batch: &Batch) -> Result<ReadBytes, Errno> {
        let ran = self.card.transfer(batch.ops());
        self.window = if ran.is_ok() {
            self.window_after(batch)
        } else {
            None
        };
        ran
    }

    /// Where the window sits once `batch` has run.
    fn window_after(&self, batch: &Batch) -> Option<u32> {
        batch.window.or(self.window)
    }

    /// Read `function`'s register `address`.
    ///
    /// # Errors
    ///
    /// The card's refusal or fault.
    pub fn read8(&mut self, function: u8, address: u32) -> Result<u8, Errno> {
        let mut batch = Batch::default();
        batch.push(read_op(function, address))?;
        Ok(self.run(&batch)?[0])
    }

    /// Write `value` to `function`'s register `address`.
    ///
    /// # Errors
    ///
    /// The card's refusal or fault.
    pub fn write8(&mut self, function: u8, address: u32, value: u8) -> Result<(), Errno> {
        let mut batch = Batch::default();
        batch.push(write_op(function, address, value))?;
        self.run(&batch).map(drop)
    }

    /// Place the window over `address` in `batch`, unless it is there.
    fn place(&self, batch: &mut Batch, address: u32) -> Result<(), Errno> {
        let base = address & WINDOW_MASK;
        if self.window_after(batch) == Some(base) {
            return Ok(());
        }
        for (register, &byte) in SBADDR.into_iter().zip(&base.to_le_bytes()[1..]) {
            batch.push(write_op(F1, register, byte))?;
        }
        batch.window = Some(base);
        Ok(())
    }

    /// A transfer of `len` bytes at backplane `address` through the window,
    /// from region `offset`.
    fn access(address: u32, write: bool, extent: Extent, offset: u32) -> IoOp {
        IoOp::Extended(Extended {
            function: F1,
            address: (address & !WINDOW_MASK) | ACCESS_32,
            write,
            increment: true,
            extent,
            offset,
        })
    }

    /// Move `len` bytes of a frame between function 2 and the region from
    /// `at` in one call, as [`Self::push_frame`] moves them.
    ///
    /// # Errors
    ///
    /// The card's refusal or fault; [`Errno::LengthOutOfRange`] for more
    /// than the region holds.
    pub fn frame(&mut self, write: bool, at: usize, len: usize) -> Result<(), Errno> {
        let mut batch = self.frame_batch()?;
        self.push_frame(&mut batch, write, at, len)?;
        self.run(&batch).map(drop)
    }

    /// A batch with the window placed for frame transfers.
    ///
    /// # Errors
    ///
    /// None in practice: placing the window fits an empty batch.
    pub fn frame_batch(&self) -> Result<Batch, Errno> {
        let mut batch = Batch::default();
        self.place(&mut batch, F2_WINDOW)?;
        Ok(batch)
    }

    /// Add to `batch`, which [`Self::frame_batch`] began, the move of `len`
    /// bytes of a frame between function 2 and the region from `at`: whole
    /// blocks, then the rest in a byte transfer, each rounded to a word as
    /// the function moves them.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for more than the region holds, or more
    /// than the batch has room for.
    pub fn push_frame(
        &mut self,
        batch: &mut Batch,
        write: bool,
        at: usize,
        len: usize,
    ) -> Result<(), Errno> {
        let len = len.next_multiple_of(4);
        if len == 0 || at + len > self.card.region().len() {
            return Err(Errno::LengthOutOfRange);
        }
        if !batch.has_room(frame_ops(len)) {
            return Err(Errno::LengthOutOfRange);
        }
        for (extent, moved) in frame_extents(len) {
            batch.push(IoOp::Extended(Extended {
                function: F2,
                address: (F2_WINDOW & !WINDOW_MASK) | ACCESS_32,
                write,
                // The FIFO takes a write at incrementing addresses and gives a
                // read at one, as the vendor's driver moves them.
                increment: write,
                extent,
                offset: u32::try_from(at + moved).map_err(|_| Errno::OutOfRange)?,
            }))?;
        }
        Ok(())
    }

    /// Read the 32-bit word at backplane `address`.
    ///
    /// # Errors
    ///
    /// The card's refusal or fault.
    pub fn read32(&mut self, address: u32) -> Result<u32, Errno> {
        let mut batch = Batch::default();
        self.place(&mut batch, address)?;
        batch.push(Self::access(address, false, Extent::Bytes(4), 0))?;
        self.run(&batch)?;
        let region = self.card.region();
        Ok(u32::from_le_bytes([
            region[0], region[1], region[2], region[3],
        ]))
    }

    /// Write `value` to the 32-bit word at backplane `address`.
    ///
    /// # Errors
    ///
    /// The card's refusal or fault.
    pub fn write32(&mut self, address: u32, value: u32) -> Result<(), Errno> {
        self.card.region()[..4].copy_from_slice(&value.to_le_bytes());
        let mut batch = Batch::default();
        self.place(&mut batch, address)?;
        batch.push(Self::access(address, true, Extent::Bytes(4), 0))?;
        self.run(&batch).map(drop)
    }

    /// Write `bytes` to backplane RAM at the word `address`, a last partial
    /// word padded with zeroes.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for an address between words, or the card's
    /// refusal or fault.
    pub fn write_ram(&mut self, address: u32, bytes: &[u8]) -> Result<(), Errno> {
        let mut done = 0;
        while done < bytes.len() {
            let room = self.card.region().len();
            let (batch, moved) = self.plan_bulk(address, done, bytes.len(), room, true)?;
            let held = moved.min(bytes.len() - done);
            let staged = &mut self.card.region()[..moved];
            staged[..held].copy_from_slice(&bytes[done..done + held]);
            staged[held..].fill(0);
            self.run(&batch)?;
            done += moved;
        }
        Ok(())
    }

    /// Read backplane RAM at the word `address` into `out`.
    ///
    /// # Errors
    ///
    /// As [`Self::write_ram`].
    pub fn read_ram(&mut self, address: u32, out: &mut [u8]) -> Result<(), Errno> {
        let mut done = 0;
        while done < out.len() {
            let room = self.card.region().len();
            let (batch, moved) = self.plan_bulk(address, done, out.len(), room, false)?;
            self.run(&batch)?;
            let wanted = moved.min(out.len() - done);
            out[done..done + wanted].copy_from_slice(&self.card.region()[..wanted]);
            done += moved;
        }
        Ok(())
    }

    /// The batch moving the next part of a `total`-byte transfer at
    /// `address`, `done` bytes in, through at most `room` bytes of the
    /// region, and how many bytes it moves: whole words, so up to three past
    /// the transfer's end.
    fn plan_bulk(
        &mut self,
        address: u32,
        done: usize,
        total: usize,
        room: usize,
        write: bool,
    ) -> Result<(Batch, usize), Errno> {
        if !address.is_multiple_of(4) {
            return Err(Errno::OutOfRange);
        }
        let total = total.next_multiple_of(4);
        let block = usize::from(F1_BLOCK);
        let most_blocks = usize::from(SDIO_BLOCK_COUNT_MAX) * block;
        let mut batch = Batch::default();
        let mut moved = 0;
        while done + moved < total && moved < room {
            let at = address
                .checked_add(u32::try_from(done + moved).map_err(|_| Errno::OutOfRange)?)
                .ok_or(Errno::OutOfRange)?;
            let to_edge = (WINDOW - (at & !WINDOW_MASK)) as usize;
            let left = (total - done - moved).min(room - moved).min(to_edge);
            let (extent, len) = if left >= block {
                let len = (left / block * block).min(most_blocks);
                (
                    Extent::Blocks(u16::try_from(len / block).map_err(|_| Errno::OutOfRange)?),
                    len,
                )
            } else {
                let len = left.min(usize::from(SDIO_BYTE_MODE_MAX));
                (
                    Extent::Bytes(u16::try_from(len).map_err(|_| Errno::OutOfRange)?),
                    len,
                )
            };
            let placing = self.window_after(&batch) != Some(at & WINDOW_MASK);
            if !batch.has_room(1 + 3 * usize::from(placing)) {
                break;
            }
            self.place(&mut batch, at)?;
            let offset = u32::try_from(moved).map_err(|_| Errno::OutOfRange)?;
            batch.push(Self::access(at, write, extent, offset))?;
            moved += len;
        }
        Ok((batch, moved))
    }
}
