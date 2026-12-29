//! A drag as the desktop shows it (`plans/RISCOS-EMULATOR.md` §9.6): what of
//! it follows the pointer, and how far. Every place is in pixels right and
//! down of the top left of the visible area of the window whose press it is,
//! as that stood when the drag began, wherever the window goes after.

use crate::os::Os;

/// The most pixels across or down a drag's picture holds: a bound on what one
/// drag may have the session draw and send, and the most the desktop shows.
pub const DRAG_PICTURE_MOST: u32 = tairix_abi::window_ipc::HOSTED_DRAG_PICTURE_MAX_SIDE;

/// A drag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DragView<'a> {
    /// The top-level window its press is held in.
    pub window: u32,
    /// Where the pointer was as its box stood at `corners`.
    pub from: [i32; 2],
    /// Two opposite corners of its box, in either order.
    pub corners: [[i32; 2]; 2],
    /// Whether the second corner alone follows the pointer, the box pulled out
    /// from the first, rather than both.
    pub pulled: bool,
    /// Where the pointer is taken to stay: its left, top, right and bottom,
    /// each its own pixel within it.
    pub bounds: [i32; 4],
    /// What of it is shown.
    pub look: DragLook<'a>,
}

/// What of a drag the desktop shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragLook<'a> {
    /// Nothing: its task shows it.
    Unseen,
    /// Its box marked out.
    Band {
        /// Where alone it shows, as [`DragView::bounds`] is given; everywhere
        /// for none.
        within: Option<[i32; 4]>,
    },
    /// A picture whose top left is the box's.
    Picture {
        /// Its pixels across and down, each at most [`DRAG_PICTURE_MOST`].
        size: [u32; 2],
        /// The pixels, `&AARRGGBB` words, little-endian, each colour
        /// premultiplied by its alpha, the top row first.
        pixels: &'a [u8],
    },
}

/// The drag to be shown, handed to what is given: nothing for none.
pub type EachDrag = for<'a, 'b, 'c> fn(&'a mut Os<'b>, &'c mut dyn FnMut(&DragView<'_>));
