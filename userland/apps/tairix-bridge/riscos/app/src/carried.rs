//! A drag a session's guest began, as the desktop carries it
//! (`plans/RISCOS-EMULATOR.md` §9.6): what the desktop is asked to show of
//! it, and what its guest is given of where the pointer takes it.

use tairix_abi::window_ipc::{
    DragArea, DragFollow, DragSpot, HostedDrag, HostedDragLook, HostedDragOver, HostedPicture,
};
use tairix_riscos_kernel::desktop::drag::{DragLook, DragView};
use tairix_riscos_kernel::desktop::Under;
use tairix_riscos_kernel::input::InputEvent;

use crate::guestbar;
use crate::kept::SessionId;

/// The drag the desktop was asked to carry last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Carried {
    /// The Wimp window its press is held in.
    window: u32,
    /// Where the pointer last was.
    at: DragSpot,
}

impl Carried {
    /// Drag `view`, begun in the desktop's window `window_id`: it, what the
    /// desktop is asked to carry, and the pixels of its picture. None for a
    /// picture no region holds.
    #[must_use]
    pub fn of<'a>(view: &DragView<'a>, window_id: u64) -> Option<(Self, HostedDrag, &'a [u8])> {
        let (look, pixels) = match view.look {
            DragLook::Unseen => (HostedDragLook::Unseen, &[][..]),
            DragLook::Band { within } => {
                let within = within.map(area);
                (HostedDragLook::Band { within }, &[][..])
            }
            DragLook::Picture { size, pixels } => {
                let [width, height] = size;
                let picture = HostedPicture::packed(width, height)?;
                (HostedDragLook::Picture(picture), pixels)
            }
        };
        let from = spot(view.from);
        let drag = HostedDrag {
            window_id,
            from,
            corners: view.corners.map(spot),
            follow: if view.pulled {
                DragFollow::Second
            } else {
                DragFollow::Both
            },
            bounds: area(view.bounds),
            look,
        };
        let carried = Self {
            window: view.window,
            at: from,
        };
        Some((carried, drag, pixels))
    }

    /// The Wimp window its press is held in.
    #[must_use]
    pub const fn window(&self) -> u32 {
        self.window
    }

    /// The pointer now at `at`.
    pub const fn moved(&mut self, at: DragSpot) {
        self.at = at;
    }

    /// The desktop took its press for something of its own: what its guest is
    /// given, every button let go where the pointer last was, over nothing.
    #[must_use]
    pub const fn taken(&self) -> InputEvent {
        pointer(self.at, Under::Nothing, 0)
    }
}

/// The pointer of a drag at `at` over `over`, `buttons` held, as its guest is
/// given it: after the drag is over too, for what the desktop sent before it
/// heard.
#[must_use]
pub const fn pointer(at: DragSpot, over: Under, buttons: u32) -> InputEvent {
    InputEvent::Dragged {
        x: at.x,
        y: at.y,
        over,
        buttons,
    }
}

/// What of session `session`'s the pointer is over, `window_of` naming the
/// Wimp window that is shown as one of the desktop's.
#[must_use]
pub fn under(
    over: HostedDragOver,
    session: SessionId,
    window_of: impl FnOnce(u64) -> Option<u32>,
) -> Under {
    let found = match over {
        HostedDragOver::Elsewhere => None,
        HostedDragOver::Window(window) => window_of(window).map(Under::Window),
        HostedDragOver::Slot(slot) => guestbar::icon_in(session, slot).map(Under::BarIcon),
    };
    found.unwrap_or(Under::Nothing)
}

const fn spot([x, y]: [i32; 2]) -> DragSpot {
    DragSpot { x, y }
}

const fn area([left, top, right, bottom]: [i32; 4]) -> DragArea {
    DragArea {
        left,
        top,
        right,
        bottom,
    }
}

#[cfg(test)]
mod tests;
