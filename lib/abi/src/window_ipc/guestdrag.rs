//! A guest application's drag carried by the desktop
//! (`plans/RISCOS-EMULATOR.md` RO37.1): what a host has shown under the
//! pointer, above every window, while the press its guest's drag began with is
//! held, and where that takes the pointer once it is past the host's window.

use crate::input::Modifiers;
use crate::le::{put_i32, put_u16, put_u64, read_i32, read_u16, read_u64};
use crate::Errno;

use super::{
    exact_len, nonzero_id, read_frame_layout, read_pointer_action, write_pointer_action,
    FrameLayout, HostedPicture, PointerAction, WindowEvent, WindowRequest, REQUEST_HEADER_LEN,
    SURFACE_ID_OFFSET, SURFACE_PROLOGUE_END,
};

/// The most pixels across or down a carried drag's picture.
pub const HOSTED_DRAG_PICTURE_MAX_SIDE: u32 = 512;

/// A place a carried drag is measured by: pixels right and down of the top
/// left of the client of the window it began in, as that stood when the
/// desktop took the drag up, wherever the window goes after.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DragSpot {
    /// Pixels right.
    pub x: i32,
    /// Pixels down.
    pub y: i32,
}

impl DragSpot {
    /// Moved as far as from `from` to `to`.
    const fn moved(self, from: Self, to: Self) -> Self {
        Self {
            x: self.x.saturating_add(to.x.saturating_sub(from.x)),
            y: self.y.saturating_add(to.y.saturating_sub(from.y)),
        }
    }
}

/// An area by such places, its edges' own pixels within it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DragArea {
    /// Its leftmost column.
    pub left: i32,
    /// Its top row.
    pub top: i32,
    /// Its rightmost column, never left of its leftmost.
    pub right: i32,
    /// Its bottom row, never above its top.
    pub bottom: i32,
}

impl DragArea {
    /// Every place there is.
    pub const EVERYWHERE: Self = Self {
        left: i32::MIN,
        top: i32::MIN,
        right: i32::MAX,
        bottom: i32::MAX,
    };

    /// The place in it nearest `spot`.
    #[must_use]
    pub fn nearest(&self, spot: DragSpot) -> DragSpot {
        DragSpot {
            x: spot.x.max(self.left).min(self.right),
            y: spot.y.max(self.top).min(self.bottom),
        }
    }

    const fn is_ordered(&self) -> bool {
        self.left <= self.right && self.top <= self.bottom
    }
}

/// Which corners of a carried drag's box follow the pointer.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DragFollow {
    /// Both: the box keeps its size.
    Both,
    /// The second alone: the box is pulled out from the first.
    Second,
}

/// What of a carried drag the desktop shows.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum HostedDragLook {
    /// Nothing: the guest shows it itself.
    Unseen,
    /// Its box, as the desktop marks out what the user drags over.
    Band {
        /// Where alone it shows, everywhere for none.
        within: Option<DragArea>,
    },
    /// A picture whose top left is the box's, at most
    /// [`HOSTED_DRAG_PICTURE_MAX_SIDE`] pixels each way.
    Picture(HostedPicture),
}

/// A guest application's drag, as its host has the desktop carry it
/// ([`WindowRequest::CarryHostedDrag`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HostedDrag {
    /// The host's own window whose press it is.
    pub window_id: u64,
    /// Where the pointer was as `corners` stood.
    pub from: DragSpot,
    /// Two opposite corners of its box, in either order.
    pub corners: [DragSpot; 2],
    /// Which of them follow the pointer.
    pub follow: DragFollow,
    /// Where the pointer is taken to stay.
    pub bounds: DragArea,
    /// What of it is shown.
    pub look: HostedDragLook,
}

impl HostedDrag {
    /// Its box's corners with the pointer at `pointer`.
    #[must_use]
    pub fn corners_at(&self, pointer: DragSpot) -> [DragSpot; 2] {
        let at = self.bounds.nearest(pointer);
        let [first, second] = self.corners;
        let second = second.moved(self.from, at);
        match self.follow {
            DragFollow::Both => [first.moved(self.from, at), second],
            DragFollow::Second => [first, second],
        }
    }
}

/// What of the host's own the pointer is over while its guest's drag is
/// carried.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum HostedDragOver {
    /// Nothing of the host's: another application's, or the desktop's.
    Elsewhere,
    /// The client of this window of its own.
    Window(u64),
    /// Its hosted slot of this number.
    Slot(u64),
}

/// Wire operations of [`WindowRequest::CarryHostedDrag`] and
/// [`WindowRequest::DropHostedDrag`].
pub(super) const OP_CARRY_HOSTED_DRAG: u16 = 81;
pub(super) const OP_DROP_HOSTED_DRAG: u16 = 82;

/// Wire event discriminant of [`WindowEvent::HostedDrag`].
pub(super) const EV_HOSTED_DRAG: u16 = 52;

/// Byte offset of the word the surface prologue names an event route by,
/// which a carried drag has none of.
const ROUTE_OFFSET: usize = 16;

/// Byte offsets of a [`WindowRequest::CarryHostedDrag`]'s own operands, after
/// the surface prologue its picture shares, and its encoded size.
const FROM_OFFSET: usize = SURFACE_PROLOGUE_END;
const CORNERS_OFFSET: usize = FROM_OFFSET + SPOT_LEN;
const BOUNDS_OFFSET: usize = CORNERS_OFFSET + 2 * SPOT_LEN;
const WITHIN_OFFSET: usize = BOUNDS_OFFSET + 2 * SPOT_LEN;
const FOLLOW_OFFSET: usize = WITHIN_OFFSET + 2 * SPOT_LEN;
const LOOK_OFFSET: usize = FOLLOW_OFFSET + 1;
const CARRY_WIRE_LEN: usize = LOOK_OFFSET + 1;
const SPOT_LEN: usize = 8;

const FOLLOW_BOTH: u8 = 0;
const FOLLOW_SECOND: u8 = 1;

const LOOK_UNSEEN: u8 = 0;
const LOOK_BAND: u8 = 1;
const LOOK_BAND_WITHIN: u8 = 2;
const LOOK_PICTURE: u8 = 3;

/// Encoded size of a [`WindowRequest::DropHostedDrag`]: the header and the
/// window.
const DROP_WIRE_LEN: usize = REQUEST_HEADER_LEN + 8;

const _: () = assert!(CARRY_WIRE_LEN <= WindowRequest::MAX_WIRE_LEN);

/// The encoded size of `request`, one of the carried-drag requests: zero for
/// any other, which never asks.
pub(super) const fn wire_len(request: &WindowRequest) -> usize {
    match *request {
        WindowRequest::CarryHostedDrag(_) => CARRY_WIRE_LEN,
        WindowRequest::DropHostedDrag { .. } => DROP_WIRE_LEN,
        _ => 0,
    }
}

/// Write `request`'s operands, where it is one of the carried-drag requests.
pub(super) fn write_operands(request: &WindowRequest, out: &mut [u8]) {
    match *request {
        WindowRequest::CarryHostedDrag(ref drag) => write_carry(out, drag),
        WindowRequest::DropHostedDrag { window_id } => put_u64(out, REQUEST_HEADER_LEN, window_id),
        _ => {}
    }
}

/// Whether `op` is a carried-drag request's.
pub(super) const fn is_op(op: u16) -> bool {
    matches!(op, OP_CARRY_HOSTED_DRAG | OP_DROP_HOSTED_DRAG)
}

/// Decode the carried-drag request of operation `op`.
pub(super) fn read(op: u16, bytes: &[u8]) -> Result<WindowRequest, Errno> {
    match op {
        OP_CARRY_HOSTED_DRAG => read_carry(bytes),
        OP_DROP_HOSTED_DRAG => {
            exact_len(bytes, DROP_WIRE_LEN)?;
            Ok(WindowRequest::DropHostedDrag {
                window_id: nonzero_id(read_u64(bytes, REQUEST_HEADER_LEN))?,
            })
        }
        _ => Err(Errno::NotSupported),
    }
}

fn put_spot(out: &mut [u8], at: usize, spot: DragSpot) {
    put_i32(out, at, spot.x);
    put_i32(out, at + 4, spot.y);
}

fn spot(bytes: &[u8], at: usize) -> DragSpot {
    DragSpot {
        x: read_i32(bytes, at),
        y: read_i32(bytes, at + 4),
    }
}

fn put_area(out: &mut [u8], at: usize, area: DragArea) {
    for (at, edge) in (at..)
        .step_by(4)
        .zip([area.left, area.top, area.right, area.bottom])
    {
        put_i32(out, at, edge);
    }
}

/// An area, refused where its edges are out of order.
fn area(bytes: &[u8], at: usize) -> Result<DragArea, Errno> {
    let area = DragArea {
        left: read_i32(bytes, at),
        top: read_i32(bytes, at + 4),
        right: read_i32(bytes, at + 8),
        bottom: read_i32(bytes, at + 12),
    };
    if area.is_ordered() {
        Ok(area)
    } else {
        Err(Errno::OutOfRange)
    }
}

/// Write a [`WindowRequest::CarryHostedDrag`]'s operands.
fn write_carry(out: &mut [u8], drag: &HostedDrag) {
    put_u64(out, SURFACE_ID_OFFSET, drag.window_id);
    put_spot(out, FROM_OFFSET, drag.from);
    let [first, second] = drag.corners;
    put_spot(out, CORNERS_OFFSET, first);
    put_spot(out, CORNERS_OFFSET + SPOT_LEN, second);
    put_area(out, BOUNDS_OFFSET, drag.bounds);
    out[FOLLOW_OFFSET] = match drag.follow {
        DragFollow::Both => FOLLOW_BOTH,
        DragFollow::Second => FOLLOW_SECOND,
    };
    out[LOOK_OFFSET] = match drag.look {
        HostedDragLook::Unseen => LOOK_UNSEEN,
        HostedDragLook::Band { within: None } => LOOK_BAND,
        HostedDragLook::Band {
            within: Some(within),
        } => {
            put_area(out, WITHIN_OFFSET, within);
            LOOK_BAND_WITHIN
        }
        HostedDragLook::Picture(picture) => {
            put_u64(out, REQUEST_HEADER_LEN, picture.shm_handle);
            FrameLayout {
                frame_count: 1,
                width_px: picture.width_px,
                height_px: picture.height_px,
                stride_bytes: picture.stride_bytes,
                format: picture.format,
            }
            .write_to(out);
            LOOK_PICTURE
        }
    };
}

/// Decode a [`WindowRequest::CarryHostedDrag`]: a picture's one frame within
/// its bound, every other look carrying no picture and only a band kept
/// within an area carrying one.
fn read_carry(bytes: &[u8]) -> Result<WindowRequest, Errno> {
    exact_len(bytes, CARRY_WIRE_LEN)?;
    let empty = |from: usize, to: usize| bytes[from..to].iter().all(|&byte| byte == 0);
    if !empty(ROUTE_OFFSET, ROUTE_OFFSET + 8) {
        return Err(Errno::BadMagic);
    }
    let look = bytes[LOOK_OFFSET];
    let pictured = !empty(REQUEST_HEADER_LEN, SURFACE_ID_OFFSET);
    if (look != LOOK_PICTURE && pictured)
        || (look != LOOK_BAND_WITHIN && !empty(WITHIN_OFFSET, FOLLOW_OFFSET))
    {
        return Err(Errno::BadMagic);
    }
    let look = match look {
        LOOK_UNSEEN => HostedDragLook::Unseen,
        LOOK_BAND => HostedDragLook::Band { within: None },
        LOOK_BAND_WITHIN => HostedDragLook::Band {
            within: Some(area(bytes, WITHIN_OFFSET)?),
        },
        LOOK_PICTURE => HostedDragLook::Picture(picture(bytes)?),
        _ => return Err(Errno::OutOfRange),
    };
    Ok(WindowRequest::CarryHostedDrag(HostedDrag {
        window_id: nonzero_id(read_u64(bytes, SURFACE_ID_OFFSET))?,
        from: spot(bytes, FROM_OFFSET),
        corners: [
            spot(bytes, CORNERS_OFFSET),
            spot(bytes, CORNERS_OFFSET + SPOT_LEN),
        ],
        follow: match bytes[FOLLOW_OFFSET] {
            FOLLOW_BOTH => DragFollow::Both,
            FOLLOW_SECOND => DragFollow::Second,
            _ => return Err(Errno::OutOfRange),
        },
        bounds: area(bytes, BOUNDS_OFFSET)?,
        look,
    }))
}

/// The picture a carried drag shows.
fn picture(bytes: &[u8]) -> Result<HostedPicture, Errno> {
    let layout = read_frame_layout(bytes)?;
    let within = |side: u32| side <= HOSTED_DRAG_PICTURE_MAX_SIDE;
    if layout.frame_count != 1 || !within(layout.width_px) || !within(layout.height_px) {
        return Err(Errno::LengthOutOfRange);
    }
    Ok(HostedPicture {
        shm_handle: read_u64(bytes, REQUEST_HEADER_LEN),
        width_px: layout.width_px,
        height_px: layout.height_px,
        stride_bytes: layout.stride_bytes,
        format: layout.format,
    })
}

/// Byte offsets of a [`WindowEvent::HostedDrag`]'s place, action, modifiers,
/// and what it is over: its kind, then its number.
const AT_OFFSET: usize = 16;
const ACTION_OFFSET: usize = 24;
const MODIFIERS_OFFSET: usize = 28;
const OVER_OFFSET: usize = 30;
const OVER_ID_OFFSET: usize = 32;

const OVER_ELSEWHERE: u16 = 0;
const OVER_WINDOW: u16 = 1;
const OVER_SLOT: u16 = 2;

/// Write `event`, a [`WindowEvent::HostedDrag`], into its already headed
/// frame. A no-op for any other event.
pub(super) fn write_event(event: &WindowEvent, out: &mut [u8; WindowEvent::WIRE_LEN]) {
    if let WindowEvent::HostedDrag {
        at,
        over,
        action,
        modifiers,
        ..
    } = *event
    {
        put_u16(out, 6, EV_HOSTED_DRAG);
        put_spot(out, AT_OFFSET, at);
        write_pointer_action(out, ACTION_OFFSET, action);
        put_u16(out, MODIFIERS_OFFSET, modifiers.to_bits());
        let (kind, id) = match over {
            HostedDragOver::Elsewhere => (OVER_ELSEWHERE, 0),
            HostedDragOver::Window(id) => (OVER_WINDOW, id),
            HostedDragOver::Slot(id) => (OVER_SLOT, id),
        };
        put_u16(out, OVER_OFFSET, kind);
        put_u64(out, OVER_ID_OFFSET, id);
    }
}

/// Decode window `window_id`'s [`WindowEvent::HostedDrag`]: the pointer taken
/// from it is told as any press's is, so it never says one was cancelled.
pub(super) fn read_event(window_id: u64, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    let action = read_pointer_action(bytes, ACTION_OFFSET)?;
    if action == PointerAction::Cancelled {
        return Err(Errno::OutOfRange);
    }
    let id = read_u64(bytes, OVER_ID_OFFSET);
    let over = match (read_u16(bytes, OVER_OFFSET), id) {
        (OVER_ELSEWHERE, 0) => HostedDragOver::Elsewhere,
        (OVER_ELSEWHERE, _) => return Err(Errno::BadMagic),
        (OVER_WINDOW, id) => HostedDragOver::Window(nonzero_id(id)?),
        (OVER_SLOT, id) => HostedDragOver::Slot(nonzero_id(id)?),
        _ => return Err(Errno::OutOfRange),
    };
    Ok(WindowEvent::HostedDrag {
        window_id,
        at: spot(bytes, AT_OFFSET),
        over,
        action,
        modifiers: Modifiers::from_bits(read_u16(bytes, MODIFIERS_OFFSET))?,
    })
}

#[cfg(test)]
#[path = "guestdrag_tests.rs"]
mod tests;
