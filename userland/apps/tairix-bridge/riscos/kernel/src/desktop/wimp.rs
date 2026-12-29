//! The Window Manager's interface as its tasks see it: the reasons
//! `Wimp_Poll` returns, and the flags of window and icon blocks — the one
//! definition the Wimp and the session's own tasks share.

/// `Wimp_Poll`'s reasons.
pub mod reason {
    /// Nothing else to give.
    pub const NULL: u32 = 0;
    /// A window's work area wants redrawing.
    pub const REDRAW_WINDOW_REQUEST: u32 = 1;
    /// A window is asked to open where the block says.
    pub const OPEN_WINDOW_REQUEST: u32 = 2;
    /// A window is asked to close.
    pub const CLOSE_WINDOW_REQUEST: u32 = 3;
    /// The pointer left a window.
    pub const POINTER_LEAVING: u32 = 4;
    /// The pointer entered a window.
    pub const POINTER_ENTERING: u32 = 5;
    /// A button changed over a window or icon.
    pub const MOUSE_CLICK: u32 = 6;
    /// A drag the task began has ended.
    pub const USER_DRAG_BOX: u32 = 7;
    /// A key went to the window with the caret.
    pub const KEY_PRESSED: u32 = 8;
    /// A menu entry was chosen.
    pub const MENU_SELECTION: u32 = 9;
    /// A window is asked to scroll.
    pub const SCROLL_REQUEST: u32 = 10;
    /// The caret left one of the task's windows.
    pub const LOSE_CARET: u32 = 11;
    /// The caret came to one of the task's windows.
    pub const GAIN_CARET: u32 = 12;
    /// The task's poll word is no longer nought.
    pub const POLL_WORD_NON_ZERO: u32 = 13;
    /// A message needing no answer.
    pub const USER_MESSAGE: u32 = 17;
    /// A message to be answered or acknowledged.
    pub const USER_MESSAGE_RECORDED: u32 = 18;
    /// A recorded message come back unanswered.
    pub const USER_MESSAGE_ACKNOWLEDGE: u32 = 19;
}

/// The height of the icon bar along the foot of the screen, in OS units,
/// which RISC OS programs keep clear of.
pub const BAR_HEIGHT: i32 = 134;

/// The word `Wimp_Initialise`, `Wimp_CloseDown` and the nested forms take in
/// R1 or R2 from a task of RISC OS 2 or later: "TASK".
pub const TASK: u32 = u32::from_le_bytes(*b"TASK");

/// The handles a block names where it names no window.
pub mod handle {
    /// No window: a top-level window's parent, nothing in front of a window,
    /// and, as the window to open behind, in front of every window.
    pub const NONE: u32 = u32::MAX;
    /// As the window to open behind, behind every window but those at the
    /// back ([`BACKDROP`](super::window::BACKDROP)).
    pub const BACKMOST: u32 = u32::MAX - 1;
    /// As the window to open behind, behind those too.
    pub const BENEATH: u32 = u32::MAX - 2;
    /// The icon bar's right side in a window's place, where an icon is put.
    pub const BAR_RIGHT: u32 = u32::MAX;
    /// Its left side: where an icon is put, and the window a click on any
    /// of its icons names.
    pub const BAR_LEFT: u32 = u32::MAX - 1;
}

/// A window block's flags, and the state the Wimp keeps in them.
pub mod window {
    /// A title bar, in the old format.
    pub const TITLE_OLD: u32 = 1 << 0;
    /// The user may move it.
    pub const MOVEABLE: u32 = 1 << 1;
    /// A vertical scroll bar, in the old format.
    pub const VSCROLL_OLD: u32 = 1 << 2;
    /// A horizontal scroll bar, in the old format.
    pub const HSCROLL_OLD: u32 = 1 << 3;
    /// The Wimp redraws it, its work area icons alone.
    pub const AUTO_REDRAW: u32 = 1 << 4;
    /// A pane of the window behind it.
    pub const PANE: u32 = 1 << 5;
    /// It may open beyond the screen.
    pub const NO_BOUNDS: u32 = 1 << 6;
    /// No back or close icon, in the old format.
    pub const NO_BACK_CLOSE_OLD: u32 = 1 << 7;
    /// Its task is told `Scroll_Request` for its scroll bars' arrows and
    /// wells, again and again while one is held.
    pub const SCROLL_REPEAT: u32 = 1 << 8;
    /// Its task is told `Scroll_Request` once a press.
    pub const SCROLL_DEBOUNCED: u32 = 1 << 9;
    /// It stands at the back. Told the desktop, it is a backdrop: what is
    /// drawn on it is all that shows of it.
    pub const BACKDROP: u32 = 1 << 11;
    /// It stays wholly on the screen, however far others may go off it.
    pub const ON_SCREEN: u32 = 1 << 13;
    /// Open (the Wimp's).
    pub const OPEN: u32 = 1 << 16;
    /// Uncovered (the Wimp's).
    pub const FULLY_VISIBLE: u32 = 1 << 17;
    /// At its full size (the Wimp's).
    pub const FULL_SIZE: u32 = 1 << 18;
    /// Toggled to full size (the Wimp's).
    pub const TOGGLED: u32 = 1 << 19;
    /// It has the input focus (the Wimp's).
    pub const FOCUS: u32 = 1 << 20;
    /// Kept on the screen at its next open.
    pub const FORCE_ONCE: u32 = 1 << 21;
    /// Toggled to fill the screen but the icon bar.
    pub const SEMI_FULL_SIZE: u32 = 1 << 22;
    /// Nested, it may show over its parent's furniture.
    pub const FURNITURE_WINDOW: u32 = 1 << 23;
    /// The state the Wimp keeps, which no block sets.
    pub const STATE: u32 = 0x7F << 16;
    /// A back icon.
    pub const BACK: u32 = 1 << 24;
    /// A close icon.
    pub const CLOSE: u32 = 1 << 25;
    /// A title bar.
    pub const TITLE: u32 = 1 << 26;
    /// A toggle-size icon.
    pub const TOGGLE: u32 = 1 << 27;
    /// A vertical scroll bar.
    pub const VSCROLL: u32 = 1 << 28;
    /// An adjust-size icon.
    pub const ADJUST: u32 = 1 << 29;
    /// A horizontal scroll bar.
    pub const HSCROLL: u32 = 1 << 30;
    /// The bits from 24 give its furniture.
    pub const NEW_FORMAT: u32 = 1 << 31;

    /// Whether a window of `flags` is a pane the window behind it carries:
    /// one with no title bar of its own to be dragged by.
    #[must_use]
    pub const fn is_carried(flags: u32) -> bool {
        flags & (PANE | TITLE) == PANE
    }

    /// Whether a window told the desktop with `flags` is a backdrop, shown as
    /// what is drawn on it.
    #[must_use]
    pub const fn is_backdrop(flags: u32) -> bool {
        flags & BACKDROP != 0
    }
}

/// An icon block's flags.
pub mod icon {
    /// It holds text.
    pub const TEXT: u32 = 1 << 0;
    /// It holds a sprite.
    pub const SPRITE: u32 = 1 << 1;
    /// It has a border.
    pub const BORDER: u32 = 1 << 2;
    /// Its contents centred across it.
    pub const HCENTRE: u32 = 1 << 3;
    /// Its contents centred down it.
    pub const VCENTRE: u32 = 1 << 4;
    /// Its background filled.
    pub const FILLED: u32 = 1 << 5;
    /// Its text in an outline font.
    pub const FONT: u32 = 1 << 6;
    /// Its task redraws it.
    pub const NEEDS_HELP: u32 = 1 << 7;
    /// Its data held elsewhere.
    pub const INDIRECTED: u32 = 1 << 8;
    /// Its text to its right.
    pub const RIGHT: u32 = 1 << 9;
    /// Adjust keeps the rest of its group selected.
    pub const KEEP_ESG: u32 = 1 << 10;
    /// Its sprite at half size.
    pub const HALF_SIZE: u32 = 1 << 11;
    /// Where its button type lies.
    pub const BUTTON_SHIFT: u32 = 12;
    /// Its button type.
    pub const BUTTON: u32 = 0xF << BUTTON_SHIFT;
    /// Where its exclusive selection group lies.
    pub const ESG_SHIFT: u32 = 16;
    /// Its exclusive selection group.
    pub const ESG: u32 = 0x1F << ESG_SHIFT;
    /// Selected.
    pub const SELECTED: u32 = 1 << 21;
    /// Shaded: it takes no clicks.
    pub const SHADED: u32 = 1 << 22;
    /// Deleted.
    pub const DELETED: u32 = 1 << 23;
    /// Where its foreground colour lies.
    pub const FOREGROUND_SHIFT: u32 = 24;
    /// Where an outline-font icon's font handle lies, in its colours' place.
    pub const FONT_HANDLE_SHIFT: u32 = 24;
    /// Where its background colour lies.
    pub const BACKGROUND_SHIFT: u32 = 28;
}
