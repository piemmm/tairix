//! Hosted icon-bar slots (`plans/RISCOS-EMULATOR.md` RO36): the slot an
//! application hosting a foreign desktop presents beside its own for each
//! guest application, its picture copied once from a region granted for its
//! declaration alone, and the presses on it answered by its host.

use crate::driver::display::DisplayFormat;
use crate::le::{put_u16, put_u32, put_u64, read_u32, read_u64};
use crate::Errno;

use super::{
    decode_title, encode_title, event_reserved_zero, exact_len, nonzero_id, read_surface_operands,
    FrameLayout, SurfaceOperands, WindowEvent, WindowRequest, WindowTitle, REQUEST_HEADER_LEN,
    SURFACE_PROLOGUE_END, WINDOW_TITLE_MAX,
};

/// The most pixels across or down a hosted slot's picture.
pub const HOSTED_SLOT_PICTURE_MAX_SIDE: u32 = 256;

/// The most hosted slots one application presents at once.
pub const HOSTED_SLOTS_MAX: usize = 64;

/// A picture a host hands the desktop of its guest's — a hosted slot's, or a
/// carried drag's — within its use's own bound: the one frame of a region
/// granted for that alone, which the session copies as it is handed over.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HostedPicture {
    /// The `shm_grant` handle minted to the session's serving task, naming
    /// the region.
    pub shm_handle: u64,
    /// Pixels across, at least one.
    pub width_px: u32,
    /// Pixels down, at least one.
    pub height_px: u32,
    /// Bytes between consecutive scanlines; at least one scanline.
    pub stride_bytes: u32,
    /// Pixel encoding, each colour premultiplied by its alpha.
    pub format: DisplayFormat,
}

impl HostedPicture {
    /// One `width_px` by `height_px`, its [`DisplayFormat::Bgra8888`]
    /// scanlines end to end, whose region is yet to be granted: none where a
    /// scanline's bytes pass what the wire holds.
    #[must_use]
    pub const fn packed(width_px: u32, height_px: u32) -> Option<Self> {
        let Some(stride_bytes) = width_px.checked_mul(DisplayFormat::Bgra8888.bytes_per_pixel())
        else {
            return None;
        };
        Some(Self {
            shm_handle: 0,
            width_px,
            height_px,
            stride_bytes,
            format: DisplayFormat::Bgra8888,
        })
    }
}

/// A guest application's slot on the desktop's icon bar, which its host
/// presents beside its own.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HostedSlot {
    /// The host's own number for the slot, never zero: scoped to the host,
    /// so no other application's slot shares it.
    pub slot_id: u64,
    /// The host's own endpoint the session delivers
    /// [`WindowEvent::HostedSlotPressed`] to. Never a reserved endpoint.
    pub event_endpoint: u64,
    /// The guest application's name for itself, which its information
    /// panel names as hosted.
    pub label: WindowTitle,
    /// Its picture, at most [`HOSTED_SLOT_PICTURE_MAX_SIDE`] pixels each
    /// way.
    pub picture: HostedPicture,
    /// Where it stands among its host's hosted slots: lower first.
    pub place: u32,
    /// The host's own number for this declaration, handed back with every
    /// press on it.
    pub revision: u32,
}

/// The button that pressed a hosted slot.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SlotPress {
    /// The primary button, clicked.
    Primary,
    /// The secondary button, pressed: the slot's menu is its host's to open.
    Secondary,
    /// The middle button, clicked.
    Middle,
}

impl SlotPress {
    /// Decode the wire byte, or `None` for a value no press carries (fail
    /// closed).
    #[must_use]
    pub const fn from_wire(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Primary),
            2 => Some(Self::Secondary),
            3 => Some(Self::Middle),
            _ => None,
        }
    }

    /// The wire byte for this press.
    #[must_use]
    pub const fn to_wire(self) -> u8 {
        match self {
            Self::Primary => 1,
            Self::Secondary => 2,
            Self::Middle => 3,
        }
    }
}

/// Wire operations of [`WindowRequest::SetHostedSlot`],
/// [`WindowRequest::RemoveHostedSlot`] and [`WindowRequest::SetWindowSlot`].
pub(super) const OP_SET_HOSTED_SLOT: u16 = 69;
pub(super) const OP_REMOVE_HOSTED_SLOT: u16 = 70;
pub(super) const OP_SET_WINDOW_SLOT: u16 = 71;

/// Wire event discriminant of [`WindowEvent::HostedSlotPressed`].
pub(super) const EV_HOSTED_SLOT_PRESSED: u16 = 44;

/// Byte offsets of a [`WindowRequest::SetHostedSlot`]'s own operands, after
/// the surface prologue its picture shares, and its encoded size.
const PLACE_OFFSET: usize = SURFACE_PROLOGUE_END;
const REVISION_OFFSET: usize = PLACE_OFFSET + 4;
const LABEL_LEN_OFFSET: usize = REVISION_OFFSET + 4;
const SET_HOSTED_SLOT_WIRE_LEN: usize = LABEL_LEN_OFFSET + 1 + WINDOW_TITLE_MAX;

/// Encoded size of a [`WindowRequest::RemoveHostedSlot`]: the header and the
/// slot.
const REMOVE_HOSTED_SLOT_WIRE_LEN: usize = REQUEST_HEADER_LEN + 8;

/// Encoded size of a [`WindowRequest::SetWindowSlot`]: the header, the
/// window and the slot.
const SET_WINDOW_SLOT_WIRE_LEN: usize = REQUEST_HEADER_LEN + 16;

const _: () = assert!(SET_HOSTED_SLOT_WIRE_LEN <= WindowRequest::MAX_WIRE_LEN);

/// The encoded size of `request`, one of the hosted-slot requests: zero
/// for any other, which never asks.
pub(super) const fn wire_len(request: &WindowRequest) -> usize {
    match *request {
        WindowRequest::SetHostedSlot(_) => SET_HOSTED_SLOT_WIRE_LEN,
        WindowRequest::RemoveHostedSlot { .. } => REMOVE_HOSTED_SLOT_WIRE_LEN,
        WindowRequest::SetWindowSlot { .. } => SET_WINDOW_SLOT_WIRE_LEN,
        _ => 0,
    }
}

/// Write `request`'s operands, where it is one of the hosted-slot requests.
pub(super) fn write_operands(request: &WindowRequest, out: &mut [u8]) {
    match *request {
        WindowRequest::SetHostedSlot(ref slot) => write_hosted_slot(out, slot),
        WindowRequest::RemoveHostedSlot { slot_id } => put_u64(out, 8, slot_id),
        WindowRequest::SetWindowSlot { window_id, slot_id } => {
            put_u64(out, 8, window_id);
            put_u64(out, 16, slot_id);
        }
        _ => {}
    }
}

/// Whether `op` is a hosted-slot request's.
pub(super) const fn is_op(op: u16) -> bool {
    matches!(
        op,
        OP_SET_HOSTED_SLOT | OP_REMOVE_HOSTED_SLOT | OP_SET_WINDOW_SLOT
    )
}

/// Decode the hosted-slot request of operation `op`.
pub(super) fn read(op: u16, bytes: &[u8]) -> Result<WindowRequest, Errno> {
    match op {
        OP_SET_HOSTED_SLOT => read_hosted_slot(bytes),
        OP_REMOVE_HOSTED_SLOT => read_remove_hosted_slot(bytes),
        OP_SET_WINDOW_SLOT => read_set_window_slot(bytes),
        _ => Err(Errno::NotSupported),
    }
}

/// Write a [`WindowRequest::SetHostedSlot`]'s operands.
fn write_hosted_slot(out: &mut [u8], slot: &HostedSlot) {
    let picture = slot.picture;
    SurfaceOperands {
        window_id: slot.slot_id,
        shm_handle: picture.shm_handle,
        event_endpoint: slot.event_endpoint,
        layout: FrameLayout {
            frame_count: 1,
            width_px: picture.width_px,
            height_px: picture.height_px,
            stride_bytes: picture.stride_bytes,
            format: picture.format,
        },
    }
    .write_to(out);
    put_u32(out, PLACE_OFFSET, slot.place);
    put_u32(out, REVISION_OFFSET, slot.revision);
    encode_title(out, LABEL_LEN_OFFSET, &slot.label);
}

/// Decode a [`WindowRequest::SetHostedSlot`]: the surface prologue as every
/// surface-opening request has it, one frame within the picture's bound,
/// then its place, revision and label.
fn read_hosted_slot(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, SET_HOSTED_SLOT_WIRE_LEN)?;
    let SurfaceOperands {
        window_id: slot_id,
        shm_handle,
        event_endpoint,
        layout,
    } = read_surface_operands(bytes)?;
    let pictured = |side: u32| side <= HOSTED_SLOT_PICTURE_MAX_SIDE;
    if layout.frame_count != 1 || !pictured(layout.width_px) || !pictured(layout.height_px) {
        return Err(Errno::LengthOutOfRange);
    }
    Ok(WindowRequest::SetHostedSlot(HostedSlot {
        slot_id,
        event_endpoint,
        label: decode_title(bytes, LABEL_LEN_OFFSET)?,
        picture: HostedPicture {
            shm_handle,
            width_px: layout.width_px,
            height_px: layout.height_px,
            stride_bytes: layout.stride_bytes,
            format: layout.format,
        },
        place: read_u32(bytes, PLACE_OFFSET),
        revision: read_u32(bytes, REVISION_OFFSET),
    }))
}

/// Decode a [`WindowRequest::RemoveHostedSlot`]: a slot is never zero.
fn read_remove_hosted_slot(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, REMOVE_HOSTED_SLOT_WIRE_LEN)?;
    Ok(WindowRequest::RemoveHostedSlot {
        slot_id: nonzero_id(read_u64(bytes, 8))?,
    })
}

/// Decode a [`WindowRequest::SetWindowSlot`]: the window is never zero; the
/// slot is zero for the caller's own.
fn read_set_window_slot(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, SET_WINDOW_SLOT_WIRE_LEN)?;
    Ok(WindowRequest::SetWindowSlot {
        window_id: nonzero_id(read_u64(bytes, 8))?,
        slot_id: read_u64(bytes, 16),
    })
}

/// Byte offsets of a [`WindowEvent::HostedSlotPressed`]'s slot, press and
/// revision, and one past them.
const PRESSED_SLOT_OFFSET: usize = 16;
const PRESSED_PRESS_OFFSET: usize = 24;
const PRESSED_REVISION_OFFSET: usize = 28;
const PRESSED_END: usize = PRESSED_REVISION_OFFSET + 4;

/// Write `event`, a [`WindowEvent::HostedSlotPressed`], into its already
/// headed frame. A no-op for any other event.
pub(super) fn write_pressed(event: &WindowEvent, out: &mut [u8; WindowEvent::WIRE_LEN]) {
    if let WindowEvent::HostedSlotPressed {
        slot_id,
        press,
        revision,
    } = *event
    {
        put_u16(out, 6, EV_HOSTED_SLOT_PRESSED);
        put_u64(out, PRESSED_SLOT_OFFSET, slot_id);
        out[PRESSED_PRESS_OFFSET] = press.to_wire();
        put_u32(out, PRESSED_REVISION_OFFSET, revision);
    }
}

/// Decode a [`WindowEvent::HostedSlotPressed`]: a slot never zero, a press
/// in the closed set, and nothing past them.
pub(super) fn read_pressed(bytes: &[u8]) -> Result<WindowEvent, Errno> {
    event_reserved_zero(bytes, PRESSED_END)?;
    if bytes[PRESSED_PRESS_OFFSET + 1..PRESSED_REVISION_OFFSET]
        .iter()
        .any(|&b| b != 0)
    {
        return Err(Errno::BadMagic);
    }
    Ok(WindowEvent::HostedSlotPressed {
        slot_id: nonzero_id(read_u64(bytes, PRESSED_SLOT_OFFSET))?,
        press: SlotPress::from_wire(bytes[PRESSED_PRESS_OFFSET]).ok_or(Errno::OutOfRange)?,
        revision: read_u32(bytes, PRESSED_REVISION_OFFSET),
    })
}

#[cfg(test)]
#[path = "hosted_tests.rs"]
mod tests;
