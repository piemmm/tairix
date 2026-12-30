//! Frames of the display's own, lent to the window that has the whole screen
//! (`plans/GPU.md` GP9.18): its client's device draws in them and the display shows
//! them where they lie, until the desktop takes them back.

use crate::driver::display::LENT_FRAMES;
use crate::le::{put_u16, put_u32, put_u64, read_u32, read_u64};
use crate::reply::{decode_status_reply, encode_status_reply};
use crate::Errno;

use super::{event_reserved_zero, exact_len, nonzero_id, WindowEvent, WindowRequest};

/// The frames a [`WindowRequest::TakeFrames`] answered: each the window's size, in
/// its encoding.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct LentRegions {
    /// The set's number, which its end names.
    pub set: u64,
    /// Bytes from one row to the next of every frame.
    pub stride_bytes: u32,
    /// The shared region each is the whole of, granted to the caller to pass on to
    /// a device alone ([`ShareTerms::Lent`](crate::ShareTerms::Lent)).
    pub regions: [u64; LENT_FRAMES],
}

/// Wire operations of [`WindowRequest::TakeFrames`] and
/// [`WindowRequest::ReturnFrames`].
pub(super) const OP_TAKE_FRAMES: u16 = 83;
pub(super) const OP_RETURN_FRAMES: u16 = 84;

/// Wire event discriminants of [`WindowEvent::FramesOffered`] and
/// [`WindowEvent::FramesTaken`].
pub(super) const EV_FRAMES_OFFERED: u16 = 53;
pub(super) const EV_FRAMES_TAKEN: u16 = 54;

/// Encoded size of a [`WindowRequest::TakeFrames`]: the header and the window.
const TAKE_FRAMES_WIRE_LEN: usize = super::REQUEST_HEADER_LEN + 8;
/// Encoded size of a [`WindowRequest::ReturnFrames`]: the header, the window and the
/// set.
const RETURN_FRAMES_WIRE_LEN: usize = TAKE_FRAMES_WIRE_LEN + 8;

/// Bytes the longer of the lent-frame requests takes.
pub const WINDOW_LENT_REQUEST_MAX: usize = RETURN_FRAMES_WIRE_LEN;

/// The encoded size of `request`, one of the lent-frame requests: zero for any
/// other, which never asks.
pub(super) const fn wire_len(request: &WindowRequest) -> usize {
    match *request {
        WindowRequest::TakeFrames { .. } => TAKE_FRAMES_WIRE_LEN,
        WindowRequest::ReturnFrames { .. } => RETURN_FRAMES_WIRE_LEN,
        _ => 0,
    }
}

/// Write `request`'s operands, where it is one of the lent-frame requests.
pub(super) fn write_operands(request: &WindowRequest, out: &mut [u8]) {
    match *request {
        WindowRequest::TakeFrames { window_id } => put_u64(out, 8, window_id),
        WindowRequest::ReturnFrames { window_id, set } => {
            put_u64(out, 8, window_id);
            put_u64(out, 16, set);
        }
        _ => {}
    }
}

/// Whether `op` is a lent-frame request's.
pub(super) const fn is_op(op: u16) -> bool {
    matches!(op, OP_TAKE_FRAMES | OP_RETURN_FRAMES)
}

/// Decode the lent-frame request of operation `op`: no window and no set is zero.
pub(super) fn read(op: u16, bytes: &[u8]) -> Result<WindowRequest, Errno> {
    match op {
        OP_TAKE_FRAMES => {
            exact_len(bytes, TAKE_FRAMES_WIRE_LEN)?;
            Ok(WindowRequest::TakeFrames {
                window_id: nonzero_id(read_u64(bytes, 8))?,
            })
        }
        OP_RETURN_FRAMES => {
            exact_len(bytes, RETURN_FRAMES_WIRE_LEN)?;
            Ok(WindowRequest::ReturnFrames {
                window_id: nonzero_id(read_u64(bytes, 8))?,
                set: nonzero_id(read_u64(bytes, 16))?,
            })
        }
        _ => Err(Errno::NotSupported),
    }
}

/// Byte offset of a [`WindowEvent::FramesTaken`]'s set, and one past it.
const TAKEN_SET_OFFSET: usize = 16;
const TAKEN_END: usize = TAKEN_SET_OFFSET + 8;

/// Write `event`, one of the lent-frame events, into its already headed frame. A
/// no-op for any other event.
pub(super) fn write_event(event: &WindowEvent, out: &mut [u8; WindowEvent::WIRE_LEN]) {
    match *event {
        WindowEvent::FramesOffered { .. } => put_u16(out, 6, EV_FRAMES_OFFERED),
        WindowEvent::FramesTaken { set, .. } => {
            put_u16(out, 6, EV_FRAMES_TAKEN);
            put_u64(out, TAKEN_SET_OFFSET, set);
        }
        _ => {}
    }
}

/// Decode window `window_id`'s lent-frame event of kind `kind`: a set is never
/// zero.
pub(super) fn read_event(kind: u16, window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    match kind {
        EV_FRAMES_OFFERED => {
            event_reserved_zero(bytes, TAKEN_SET_OFFSET)?;
            Ok(WindowEvent::FramesOffered { window_id })
        }
        EV_FRAMES_TAKEN => {
            event_reserved_zero(bytes, TAKEN_END)?;
            Ok(WindowEvent::FramesTaken {
                window_id,
                set: nonzero_id(read_u64(bytes, TAKEN_SET_OFFSET))?,
            })
        }
        _ => Err(Errno::OutOfRange),
    }
}

/// Byte offsets of a [`WindowRequest::TakeFrames`] reply's set and regions, after
/// its status word and its stride.
const REPLY_SET_OFFSET: usize = 8;
const REPLY_REGIONS_OFFSET: usize = REPLY_SET_OFFSET + 8;

/// Reply length, in bytes, of a [`WindowRequest::TakeFrames`]: the status word, the
/// stride (4), the set (8) and each frame's region (8).
pub const WINDOW_LENT_REPLY_LEN: usize = REPLY_REGIONS_OFFSET + 8 * LENT_FRAMES;

/// Encode a [`WindowRequest::TakeFrames`] outcome; a refusal is the zero-padded
/// status word.
#[must_use]
pub fn encode_lent_regions_reply(
    result: Result<LentRegions, Errno>,
) -> [u8; WINDOW_LENT_REPLY_LEN] {
    let mut out = [0u8; WINDOW_LENT_REPLY_LEN];
    match result {
        Ok(lent) => {
            put_u32(&mut out, 4, lent.stride_bytes);
            put_u64(&mut out, REPLY_SET_OFFSET, lent.set);
            for (index, region) in lent.regions.into_iter().enumerate() {
                put_u64(&mut out, REPLY_REGIONS_OFFSET + index * 8, region);
            }
        }
        Err(err) => {
            let status = encode_status_reply(Err(err));
            out[..status.len()].copy_from_slice(&status);
        }
    }
    out
}

/// Decode a [`WindowRequest::TakeFrames`] reply frame.
///
/// # Errors
///
/// * [`Errno::BufferTooSmall`] — `bytes` cannot hold a whole reply.
/// * [`Errno::LengthOutOfRange`] — no stride.
/// * [`Errno::OutOfRange`] — a zero set or region, or a corrupt status word.
/// * The decoded [`Errno`] itself, when the desktop refused.
pub fn decode_lent_regions_reply(bytes: &[u8]) -> Result<LentRegions, Errno> {
    decode_status_reply(bytes)?;
    if bytes.len() < WINDOW_LENT_REPLY_LEN {
        return Err(Errno::BufferTooSmall);
    }
    let stride_bytes = read_u32(bytes, 4);
    if stride_bytes == 0 {
        return Err(Errno::LengthOutOfRange);
    }
    let mut regions = [0; LENT_FRAMES];
    for (index, region) in regions.iter_mut().enumerate() {
        *region = nonzero_id(read_u64(bytes, REPLY_REGIONS_OFFSET + index * 8))?;
    }
    Ok(LentRegions {
        set: nonzero_id(read_u64(bytes, REPLY_SET_OFFSET))?,
        stride_bytes,
        regions,
    })
}

#[cfg(test)]
#[path = "lent_tests.rs"]
mod tests;
