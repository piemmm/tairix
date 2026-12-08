//! A Wimp menu as the desktop shows it (`plans/RISCOS-EMULATOR.md` §9.5):
//! its plates as its task's blocks held them when each was shown, and what
//! the user does with it, given back to the Wimp.

use crate::context::ContextId;
use crate::os::{Fail, Os};

/// The most bytes of a menu row's or title's text the desktop is told.
pub const MENU_TEXT_MOST: usize = 255;

/// The most rows of one plate the desktop is told: past them a plate is cut.
pub const MENU_ROWS_MOST: usize = 256;

/// The most plates shown at once, the root among them: a row past them has
/// no child shown. The deepest a desktop chain grows.
pub const MENU_DEPTH_MOST: usize = 8;

/// The row an answer names: its index on each plate from the root's, at
/// least one and at most [`MENU_DEPTH_MOST`], each below
/// [`MENU_ROWS_MOST`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MenuPath {
    rows: [u32; MENU_DEPTH_MOST],
    depth: u8,
}

impl MenuPath {
    /// The row `rows` names: none past the bounds a path is held to.
    #[must_use]
    pub fn of(rows: &[u32]) -> Option<Self> {
        if rows.is_empty() || rows.iter().any(|&row| row as usize >= MENU_ROWS_MOST) {
            return None;
        }
        let mut path = Self {
            rows: [0; MENU_DEPTH_MOST],
            depth: u8::try_from(rows.len()).ok()?,
        };
        path.rows.get_mut(..rows.len())?.copy_from_slice(rows);
        Some(path)
    }

    /// Its rows, the root's first.
    #[must_use]
    pub fn rows(&self) -> &[u32] {
        &self.rows[..usize::from(self.depth)]
    }

    /// How many plates it runs through.
    #[must_use]
    pub const fn depth(&self) -> usize {
        self.depth as usize
    }
}

/// A menu open: its task's, and its tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuView<'a> {
    /// The context of the task whose menu it is.
    pub task: ContextId,
    /// Its tree.
    pub tree: MenuTree<'a>,
}

/// A menu tree as the desktop shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuTree<'a> {
    /// The number of its opening, which an answer made of it names: a menu
    /// its task makes again stays the same opening.
    pub serial: u32,
    /// Its top left as its task asked, held within [`super::COORD_MOST`] of
    /// the origin, in OS units on the screen.
    pub at: [i32; 2],
    /// The window and icon of the `Menu` click its task answered with it,
    /// window -2 for the icon bar: none where it was given none.
    pub from: Option<(u32, u32)>,
    /// Whether it was chosen from and closes at its task's next poll unless
    /// the task makes it again: a desktop whose own menu has already closed
    /// on the choice does not open it again.
    pub closing: bool,
    /// Its plates shown, the root first, each the child of the row reached
    /// on the plate before it.
    pub plates: &'a [MenuPlateView<'a>],
}

/// One plate of a menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuPlateView<'a> {
    /// A menu block's.
    Rows {
        /// Its title, at most [`MENU_TEXT_MOST`] bytes, none of them below a
        /// space.
        title: &'a [u8],
        /// Its rows, at most [`MENU_ROWS_MOST`].
        rows: &'a [MenuRowView<'a>],
        /// The row last reached on it, whose child the plate after it is.
        reached: Option<u32>,
    },
    /// A dialogue box: the Wimp window shown as the plate.
    Window(u32),
}

/// One row of a plate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuRowView<'a> {
    /// Its text, at most [`MENU_TEXT_MOST`] bytes, none of them below a
    /// space.
    pub text: &'a [u8],
    /// What it shows and does beside its text.
    pub marks: MenuRowMarks,
    /// The most bytes of text the user may give it, where it is writable: at
    /// most [`MENU_TEXT_MOST`].
    pub writable: Option<u32>,
}

/// What a menu row shows and does beside its text: a set of its constants.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MenuRowMarks(u8);

impl MenuRowMarks {
    /// It shows a tick.
    pub const TICKED: Self = Self(1);
    /// A dotted line follows it.
    pub const DOTTED: Self = Self(1 << 1);
    /// It is shaded, and cannot be chosen.
    pub const SHADED: Self = Self(1 << 2);
    /// It has a child the user may reach, which its task gives as it is
    /// reached.
    pub const CHILD: Self = Self(1 << 3);
    const KNOWN: u8 = 0xF;

    /// The marks `bits` holds: none where it holds a bit that is no mark.
    #[must_use]
    pub const fn from_bits(bits: u8) -> Option<Self> {
        if bits & !Self::KNOWN != 0 {
            return None;
        }
        Some(Self(bits))
    }

    /// Its marks as bits, as [`Self::from_bits`] takes them.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Whether it holds `mark`.
    #[must_use]
    pub const fn has(self, mark: Self) -> bool {
        self.0 & mark.0 == mark.0
    }

    /// It with `mark` too, where `on`.
    #[must_use]
    pub const fn with(self, mark: Self, on: bool) -> Self {
        if on {
            Self(self.0 | mark.0)
        } else {
            self
        }
    }
}

/// What the user did with the menu open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAnswer<'a> {
    /// The row at the end of `path`, a row index on each plate from the
    /// root's, chosen: with Adjust where `adjust`, so the menu may stay; a
    /// writable row with the `text` the user left in it.
    Chosen {
        /// The opening it was chosen of.
        serial: u32,
        /// The row.
        path: MenuPath,
        /// Chosen with Adjust.
        adjust: bool,
        /// A writable row's text, at most what it holds.
        text: Option<&'a [u8]>,
    },
    /// The row at the end of `path` reached: its child wanted, which stands
    /// beside it.
    Reached {
        /// The opening it was reached in.
        serial: u32,
        /// The row.
        path: MenuPath,
    },
    /// The child of the row at the end of `path` shown no longer: the user
    /// went elsewhere.
    Left {
        /// The opening it was shown in.
        serial: u32,
        /// The row.
        path: MenuPath,
    },
    /// The menu closed with nothing chosen.
    Dismissed {
        /// The opening that closed.
        serial: u32,
    },
}

/// The menu open, handed to what is given: nothing where none is.
pub type EachMenu = for<'a, 'b, 'c> fn(&'a mut Os<'b>, &'c mut dyn FnMut(&MenuView<'_>));

/// What the user did with the menu, given the Wimp.
pub type AnswerMenu = for<'a, 'b, 'c> fn(&'a mut Os<'b>, MenuAnswer<'c>) -> Result<(), Fail>;
