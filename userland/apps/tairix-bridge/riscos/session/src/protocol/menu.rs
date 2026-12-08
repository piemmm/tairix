//! A Wimp menu between the worker and the front end
//! (`plans/RISCOS-EMULATOR.md` §9.5): the tree open, told whenever it
//! changes, and what the user does with it, told back.

use alloc::vec::Vec;

pub use tairix_riscos_kernel::desktop::menu::MenuPath;
use tairix_riscos_kernel::desktop::menu::{
    MenuAnswer, MenuPlateView, MenuRowMarks, MenuTree, MENU_DEPTH_MOST, MENU_ROWS_MOST,
    MENU_TEXT_MOST,
};
use tairix_sandbox::wire::{bytes_prefix, Reader, Room, WireError, Writer, BYTES_PREFIX};

use super::{coords, flag, printable, put_flag};

const ROWS: u8 = 1;
const WINDOW: u8 = 2;

/// A row's bytes but its text's: its marks, and whether it is writable and
/// with how much room.
const ROW_FIXED: usize = 1 + 1 + 4 + BYTES_PREFIX;
/// The most bytes a plate's rows take.
const ROWS_MOST: usize = MENU_ROWS_MOST * (ROW_FIXED + MENU_TEXT_MOST);
/// The most bytes a plate takes: its kind, title, row reached, its rows'
/// count and its rows.
const PLATE_MOST: usize = 1 + BYTES_PREFIX + MENU_TEXT_MOST + 1 + 4 + 2 + BYTES_PREFIX + ROWS_MOST;
/// The most bytes a [`MenuShown`] takes: its opening, its top left, the
/// click it answers, whether it is closing, and its plates.
pub(super) const MENU_BYTES_MOST: usize =
    4 + 2 * 4 + 1 + 2 * 4 + 1 + 1 + MENU_DEPTH_MOST * PLATE_MOST;

const _: () = assert!(MENU_DEPTH_MOST <= u8::MAX as usize);
const _: () = assert!(MENU_ROWS_MOST <= u16::MAX as usize);

/// The menu tree open as the Wimp shows it, checked whole: each plate but
/// the last a plate of rows with a row reached, whose child the plate after
/// it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MenuShown<'a>(&'a [u8]);

/// One plate of a [`MenuShown`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShownPlate<'a> {
    /// A menu block's.
    Rows {
        /// Its title, at most [`MENU_TEXT_MOST`] bytes, none below a space.
        title: &'a [u8],
        /// The row reached on it, one of its rows.
        reached: Option<u32>,
        /// Its rows.
        rows: ShownRows<'a>,
    },
    /// A dialogue box: the Wimp window shown as the plate, always the last.
    Window(u32),
}

/// A plate's rows, at least one and at most [`MENU_ROWS_MOST`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ShownRows<'a> {
    count: u16,
    bytes: &'a [u8],
}

/// One row of a plate.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ShownRow<'a> {
    /// Its text, at most [`MENU_TEXT_MOST`] bytes, none below a space.
    pub text: &'a [u8],
    /// What it shows and does beside its text.
    pub marks: MenuRowMarks,
    /// The most bytes of text the user may give it, at most
    /// [`MENU_TEXT_MOST`], where it is writable.
    pub writable: Option<u32>,
}

impl<'a> MenuShown<'a> {
    /// `tree` encoded in `out`, which keeps its capacity: none where it is
    /// not a tree [`Self::of`] takes.
    pub fn encode(tree: &MenuTree<'_>, out: &'a mut Vec<u8>) -> Option<Self> {
        let mut w = Writer::reusing(core::mem::take(out));
        put(&mut w, tree);
        *out = w.finish();
        let out: &'a Vec<u8> = out;
        Self::of(out).ok()
    }

    /// The tree `bytes` encode, checked whole.
    ///
    /// # Errors
    ///
    /// [`WireError`] for anything but exactly one tree within its bounds.
    pub fn of(bytes: &'a [u8]) -> Result<Self, WireError> {
        Reader::new(bytes).whole(|r| {
            header(r)?;
            let count = usize::from(r.u8()?);
            if count == 0 || count > MENU_DEPTH_MOST {
                return Err(WireError::Malformed);
            }
            for n in 1..=count {
                let hangs_another = match plate(r)? {
                    ShownPlate::Rows { reached, .. } => reached.is_some(),
                    ShownPlate::Window(_) => false,
                };
                if n < count && !hangs_another {
                    return Err(WireError::Malformed);
                }
            }
            Ok(())
        })?;
        Ok(Self(bytes))
    }

    /// The tree [`Self::encode`] gave as `bytes`, which need no check.
    pub(crate) const fn encoded(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    /// The bytes it is encoded in.
    #[must_use]
    pub const fn bytes(self) -> &'a [u8] {
        self.0
    }

    /// The number of its opening, which an answer made of it names.
    #[must_use]
    pub fn serial(self) -> u32 {
        self.fields().0
    }

    /// Its top left as its task asked, in OS units on the screen.
    #[must_use]
    pub fn at(self) -> [i32; 2] {
        self.fields().1
    }

    /// The window and icon of the `Menu` click its task answered with it,
    /// window -2 for the icon bar.
    #[must_use]
    pub fn from(self) -> Option<(u32, u32)> {
        self.fields().2
    }

    /// Whether it was chosen from and closes at its task's next poll unless
    /// the task makes it again.
    #[must_use]
    pub fn closing(self) -> bool {
        self.fields().3
    }

    fn fields(self) -> Header {
        header(&mut Reader::new(self.0)).unwrap_or_default()
    }

    /// Its plates, the root first.
    pub fn plates(self) -> impl Iterator<Item = ShownPlate<'a>> {
        let mut r = Reader::new(self.0);
        let count = header(&mut r).and_then(|_| r.u8()).unwrap_or(0);
        (0..count).map_while(move |_| plate(&mut r).ok())
    }
}

impl<'a> ShownRows<'a> {
    /// How many there are.
    #[must_use]
    pub const fn len(self) -> usize {
        self.count as usize
    }

    /// Whether there are none, as there never are.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.count == 0
    }

    /// The bytes they are encoded in: two plates' rows are alike exactly
    /// where these are.
    #[must_use]
    pub const fn bytes(self) -> &'a [u8] {
        self.bytes
    }

    /// Each row, the first first.
    pub fn iter(self) -> impl Iterator<Item = ShownRow<'a>> {
        let mut r = Reader::new(self.bytes);
        (0..self.count).map_while(move |_| row(&mut r).ok())
    }
}

/// A tree's opening, top left, the click it answers, and whether it closes.
type Header = (u32, [i32; 2], Option<(u32, u32)>, bool);

fn header(r: &mut Reader<'_>) -> Result<Header, WireError> {
    let serial = r.u32()?;
    let at = coords(r)?;
    let from = flag(r)?;
    let click = (r.u32()?, r.u32()?);
    if !from && click != (0, 0) {
        return Err(WireError::Malformed);
    }
    let closing = flag(r)?;
    Ok((serial, at, from.then_some(click), closing))
}

fn plate<'a>(r: &mut Reader<'a>) -> Result<ShownPlate<'a>, WireError> {
    match r.u8()? {
        ROWS => {
            let title = printable(r, MENU_TEXT_MOST)?;
            let reached = flag(r)?;
            let on = r.u32()?;
            let count = r.u16()?;
            let bytes = r.bytes(ROWS_MOST)?;
            if count == 0
                || usize::from(count) > MENU_ROWS_MOST
                || (!reached && on != 0)
                || (reached && on >= u32::from(count))
            {
                return Err(WireError::Malformed);
            }
            Reader::new(bytes).whole(|rows| {
                for _ in 0..count {
                    row(rows)?;
                }
                Ok(())
            })?;
            Ok(ShownPlate::Rows {
                title,
                reached: reached.then_some(on),
                rows: ShownRows { count, bytes },
            })
        }
        WINDOW => Ok(ShownPlate::Window(r.u32()?)),
        _ => Err(WireError::Malformed),
    }
}

fn row<'a>(r: &mut Reader<'a>) -> Result<ShownRow<'a>, WireError> {
    let marks = MenuRowMarks::from_bits(r.u8()?).ok_or(WireError::Malformed)?;
    let writable = flag(r)?;
    let room = r.u32()?;
    if (!writable && room != 0) || room as usize > MENU_TEXT_MOST {
        return Err(WireError::Malformed);
    }
    Ok(ShownRow {
        marks,
        writable: writable.then_some(room),
        text: printable(r, MENU_TEXT_MOST)?,
    })
}

/// `tree` appended to `w` as it is, a count past what its field holds
/// saturating so that [`MenuShown::of`] refuses it.
fn put<R: Room>(w: &mut Writer<R>, tree: &MenuTree<'_>) {
    w.u32(tree.serial);
    w.i32(tree.at[0]);
    w.i32(tree.at[1]);
    put_flag(w, tree.from.is_some());
    let (window, icon) = tree.from.unwrap_or((0, 0));
    w.u32(window);
    w.u32(icon);
    put_flag(w, tree.closing);
    w.u8(u8::try_from(tree.plates.len()).unwrap_or(u8::MAX));
    for plate in tree.plates {
        match *plate {
            MenuPlateView::Rows {
                title,
                rows,
                reached,
            } => {
                w.u8(ROWS);
                w.bytes(title);
                put_flag(w, reached.is_some());
                w.u32(reached.unwrap_or(0));
                w.u16(u16::try_from(rows.len()).unwrap_or(u16::MAX));
                let len = rows.iter().map(|row| ROW_FIXED + row.text.len()).sum();
                w.raw(&bytes_prefix(len));
                for row in rows {
                    w.u8(row.marks.bits());
                    put_flag(w, row.writable.is_some());
                    w.u32(row.writable.unwrap_or(0));
                    w.bytes(row.text);
                }
            }
            MenuPlateView::Window(handle) => {
                w.u8(WINDOW);
                w.u32(handle);
            }
        }
    }
}

/// `path` appended to `w`.
fn put_path<R: Room>(w: &mut Writer<R>, path: &MenuPath) {
    w.u8(u8::try_from(path.depth()).unwrap_or(u8::MAX));
    for &row in path.rows() {
        w.u32(row);
    }
}

/// The path `r` holds, held to its bounds.
fn read_path(r: &mut Reader<'_>) -> Result<MenuPath, WireError> {
    let depth = usize::from(r.u8()?);
    let mut rows = [0; MENU_DEPTH_MOST];
    let Some(read) = rows.get_mut(..depth) else {
        return Err(WireError::Malformed);
    };
    for row in &mut *read {
        *row = r.u32()?;
    }
    MenuPath::of(read).ok_or(WireError::Malformed)
}

/// A writable row's text as the user left it: at most [`MENU_TEXT_MOST`]
/// bytes, none below a space.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MenuText {
    bytes: [u8; MENU_TEXT_MOST],
    len: u8,
}

const _: () = assert!(MENU_TEXT_MOST <= u8::MAX as usize);

impl MenuText {
    /// `text` held: none past its bounds.
    #[must_use]
    pub fn of(text: &[u8]) -> Option<Self> {
        if text.len() > MENU_TEXT_MOST || text.iter().any(|&byte| byte < b' ') {
            return None;
        }
        let mut held = Self {
            bytes: [0; MENU_TEXT_MOST],
            len: u8::try_from(text.len()).ok()?,
        };
        held.bytes.get_mut(..text.len())?.copy_from_slice(text);
        Some(held)
    }

    /// Its bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

/// What the user did with the tree open, as the front end tells it: desktop
/// input, within its credit and in order with the rest of it.
// A choice carries the most text a writable row holds inline, as a menu's
// rows are carried in a window request, so an answer stays a `Copy` value
// the credited queues on both sides hold without a heap of their own.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MenuAnswered {
    /// The row at the end of `path` chosen: with Adjust where `adjust`; a
    /// writable row with the text the user left in it.
    Chosen {
        /// The opening.
        serial: u32,
        /// The row.
        path: MenuPath,
        /// Chosen with Adjust.
        adjust: bool,
        /// A writable row's text.
        text: Option<MenuText>,
    },
    /// The row at the end of `path` reached: its child wanted.
    Reached {
        /// The opening.
        serial: u32,
        /// The row.
        path: MenuPath,
    },
    /// The child of the row at the end of `path` shown no longer.
    Left {
        /// The opening.
        serial: u32,
        /// The row.
        path: MenuPath,
    },
    /// The tree closed with nothing chosen.
    Dismissed {
        /// The opening.
        serial: u32,
    },
}

const CHOSEN: u8 = 1;
const REACHED: u8 = 2;
const LEFT: u8 = 3;
const DISMISSED: u8 = 4;

impl MenuAnswered {
    /// It as the Wimp is given it.
    #[must_use]
    pub fn answer(&self) -> MenuAnswer<'_> {
        match self {
            Self::Chosen {
                serial,
                path,
                adjust,
                text,
            } => MenuAnswer::Chosen {
                serial: *serial,
                path: *path,
                adjust: *adjust,
                text: text.as_ref().map(MenuText::as_bytes),
            },
            Self::Reached { serial, path } => MenuAnswer::Reached {
                serial: *serial,
                path: *path,
            },
            Self::Left { serial, path } => MenuAnswer::Left {
                serial: *serial,
                path: *path,
            },
            Self::Dismissed { serial } => MenuAnswer::Dismissed { serial: *serial },
        }
    }

    /// Whether it ends the tree for its task, as a release ends a press: a
    /// choice with Select, or nothing chosen.
    #[must_use]
    pub const fn ends(&self) -> bool {
        matches!(
            self,
            Self::Chosen { adjust: false, .. } | Self::Dismissed { .. }
        )
    }

    pub(super) fn put<R: Room>(&self, w: &mut Writer<R>) {
        match self {
            Self::Chosen {
                serial,
                path,
                adjust,
                text,
            } => {
                w.u8(CHOSEN);
                w.u32(*serial);
                put_path(w, path);
                put_flag(w, *adjust);
                put_flag(w, text.is_some());
                if let Some(text) = text {
                    w.bytes(text.as_bytes());
                }
            }
            Self::Reached { serial, path } => {
                w.u8(REACHED);
                w.u32(*serial);
                put_path(w, path);
            }
            Self::Left { serial, path } => {
                w.u8(LEFT);
                w.u32(*serial);
                put_path(w, path);
            }
            Self::Dismissed { serial } => {
                w.u8(DISMISSED);
                w.u32(*serial);
            }
        }
    }

    pub(super) fn read(r: &mut Reader<'_>) -> Result<Self, WireError> {
        let kind = r.u8()?;
        let serial = r.u32()?;
        Ok(match kind {
            CHOSEN => Self::Chosen {
                serial,
                path: read_path(r)?,
                adjust: flag(r)?,
                text: if flag(r)? {
                    Some(MenuText::of(printable(r, MENU_TEXT_MOST)?).ok_or(WireError::Malformed)?)
                } else {
                    None
                },
            },
            REACHED => Self::Reached {
                serial,
                path: read_path(r)?,
            },
            LEFT => Self::Left {
                serial,
                path: read_path(r)?,
            },
            DISMISSED => Self::Dismissed { serial },
            _ => return Err(WireError::Malformed),
        })
    }
}

#[cfg(test)]
#[path = "menu_tests.rs"]
mod tests;
