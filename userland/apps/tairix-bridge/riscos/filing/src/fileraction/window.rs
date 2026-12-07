//! `Filer_Action`'s window, and where the task lays its blocks out in its
//! application space: a box naming where the work is, with a bar of how far
//! it has got, two lines of counts, and a row of the buttons where the work
//! stands. The Wimp redraws it; what changes is told it a part at a time.

use alloc::vec::Vec;

use tairix_riscos_kernel::desktop::wimp::{icon, window};
use tairix_riscos_kernel::memory::layout::APPLICATION;
use tairix_riscos_kernel::os::{len32, Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::{self as swi};
use tairix_riscos_kernel::swi::{wimp, X};

/// Where each block lies in the task's application space.
pub(super) const POLL: u32 = APPLICATION;
pub(super) const NAME: u32 = APPLICATION + 0x100;
pub(super) const LIST: u32 = APPLICATION + 0x120;
const DEFINITION: u32 = APPLICATION + 0x140;
const SCRATCH: u32 = APPLICATION + 0x300;
const TITLE: u32 = APPLICATION + 0x340;
const PATH: u32 = APPLICATION + 0x380;
const LINES: [u32; 2] = [APPLICATION + 0x480, APPLICATION + 0x4C0];
const LABELS: u32 = APPLICATION + 0x500;
const ACTION_VALIDATION: u32 = APPLICATION + 0x580;
const BOX_VALIDATION: u32 = APPLICATION + 0x588;
const EMPTY: u32 = APPLICATION + 0x58C;
/// Where a number is converted: its value, then its text.
pub(super) const NUMBER: u32 = APPLICATION + 0x590;
pub(super) const NUMBER_ROOM: u32 = 32;
/// The buffer a copy reads through and a directory is read into.
pub(super) const BUFFER: u32 = APPLICATION + 0x600;
pub(super) const BUFFER_BYTES: u32 = 32 * 1024;
/// The slot the task needs.
pub(super) const SLOT_BYTES: u32 = BUFFER - APPLICATION + BUFFER_BYTES;

const TITLE_ROOM: usize = 64;
const PATH_ROOM: usize = 256;
const LINE_ROOM: usize = 64;
const LABEL_ROOM: usize = 32;
/// Its work area, in OS units.
const WIDTH: i32 = 800;
const HEIGHT: i32 = 272;
const BAR_LEFT: i32 = 24;
const BAR_RIGHT: i32 = WIDTH - 24;
const BAR_ROW: [i32; 2] = [-92, -76];
const BUTTON_ROW: [i32; 2] = [-252, -196];
const BUTTON_WIDTH: i32 = 160;
/// Its icons, by number: the box, the name within it, the bar's track and
/// the bar, the two lines, and the buttons after them.
const PATH_ICON: u32 = 1;
const BAR: u32 = 3;
const LINE_ICONS: [u32; 2] = [4, 5];
const FIRST_BUTTON: u32 = 6;
/// The most buttons a state has.
pub(super) const BUTTONS_MOST: usize = 4;

/// Wimp colours.
const WHITE: u8 = 0;
const LIGHT_GREY: u8 = 1;
const GREY: u8 = 2;
const MID_GREY: u8 = 3;
const BLACK: u8 = 7;
const DARK_BLUE: u8 = 8;
const CREAM: u8 = 12;
/// The click button type.
const CLICK: u32 = 3;
const INDIRECTED_TEXT: u32 = icon::TEXT | icon::INDIRECTED;

/// What the window is to show.
pub(super) struct View<'a> {
    pub(super) title: &'a [u8],
    pub(super) path: &'a [u8],
    pub(super) lines: [&'a [u8]; 2],
    /// How far the work has got: the part done of the whole.
    pub(super) progress: (u64, u64),
    pub(super) buttons: &'a [&'a [u8]],
}

/// What the window shows, so that only what changes is redrawn.
#[derive(Default)]
pub(super) struct Shown {
    title: Vec<u8>,
    path: Vec<u8>,
    lines: [Vec<u8>; 2],
    bar: i32,
    buttons: Vec<Vec<u8>>,
}

impl Shown {
    /// The button clicked on `icon`, by its place in the row.
    pub(super) fn button(&self, icon: u32) -> Option<usize> {
        let place = icon.checked_sub(FIRST_BUTTON)? as usize;
        (place < self.buttons.len()).then_some(place)
    }
}

/// The task's name, the messages it takes and the texts that never change
/// laid down.
pub(super) fn lay_out(os: &mut Os<'_>, name: &[u8], actions: &[u32]) -> Result<(), Fail> {
    os.write_terminated(NAME, name, 0, (LIST - NAME) as usize)?;
    let mut at = LIST;
    for &action in actions.iter().chain(&[0]) {
        os.write_word(at, action)?;
        at += 4;
    }
    os.write_bytes(ACTION_VALIDATION, b"R5,3\0")?;
    os.write_bytes(BOX_VALIDATION, b"R2\0")?;
    os.write_bytes(EMPTY, b"\0")?;
    for text in [TITLE, PATH, LINES[0], LINES[1]] {
        os.write_bytes(text, b"\0")?;
    }
    Ok(())
}

/// The window made, its fixed icons in it: its handle.
pub(super) fn create(os: &mut Os<'_>) -> Result<u32, Fail> {
    let flags =
        window::MOVEABLE | window::AUTO_REDRAW | window::BACK | window::TITLE | window::NEW_FORMAT;
    let colours = u32::from_le_bytes([BLACK, GREY, BLACK, LIGHT_GREY]);
    let scroll_colours = u32::from_le_bytes([MID_GREY, LIGHT_GREY, CREAM, WHITE]);
    let title_flags = INDIRECTED_TEXT | icon::BORDER | icon::HCENTRE | icon::VCENTRE | icon::FILLED;
    let mut words = Vec::new();
    words
        .try_reserve_exact(22 + 6 * 8)
        .map_err(|_| os.no_memory())?;
    words.extend_from_slice(&[
        0,
        0,
        WIDTH.cast_unsigned(),
        HEIGHT.cast_unsigned(),
        0,
        0,
        u32::MAX,
        flags,
        colours,
        scroll_colours,
        0,
        (-HEIGHT).cast_unsigned(),
        WIDTH.cast_unsigned(),
        0,
        title_flags,
        0,
        1,
        0,
        TITLE,
        u32::MAX,
        len32(TITLE_ROOM),
        6,
    ]);
    let filled = |colour: u8| icon::FILLED | (u32::from(colour) << icon::BACKGROUND_SHIFT);
    let text = |colour: u8| INDIRECTED_TEXT | (u32::from(colour) << icon::FOREGROUND_SHIFT);
    let icons: [([i32; 4], u32, [u32; 3]); 6] = [
        (
            [16, -104, WIDTH - 16, -16],
            text(BLACK) | icon::BORDER | filled(LIGHT_GREY),
            [EMPTY, BOX_VALIDATION, 1],
        ),
        (
            [BAR_LEFT, -68, BAR_RIGHT, -24],
            text(BLACK) | icon::RIGHT | icon::VCENTRE | filled(LIGHT_GREY),
            [PATH, u32::MAX, len32(PATH_ROOM)],
        ),
        (
            [BAR_LEFT, BAR_ROW[0], BAR_RIGHT, BAR_ROW[1]],
            filled(WHITE),
            [0; 3],
        ),
        (
            [BAR_LEFT, BAR_ROW[0], BAR_LEFT, BAR_ROW[1]],
            filled(DARK_BLUE),
            [0; 3],
        ),
        (
            [16, -144, WIDTH - 16, -108],
            text(BLACK) | icon::HCENTRE | icon::VCENTRE,
            [LINES[0], u32::MAX, len32(LINE_ROOM)],
        ),
        (
            [16, -184, WIDTH - 16, -148],
            text(BLACK) | icon::HCENTRE | icon::VCENTRE,
            [LINES[1], u32::MAX, len32(LINE_ROOM)],
        ),
    ];
    for (bbox, flags, data) in icons {
        words.extend(bbox.map(i32::cast_unsigned));
        words.push(flags);
        words.extend_from_slice(&data);
    }
    os.write_words(DEFINITION, &words)?;
    let mut regs = Regs::default();
    regs.r[1] = DEFINITION;
    os.perform(X | wimp::CREATE_WINDOW, &mut regs)?;
    Ok(regs.r[0])
}

/// The window opened at the middle of the screen, on top.
pub(super) fn open(os: &mut Os<'_>, handle: u32) -> Result<(), Fail> {
    let [x_eig, y_eig, x_limit, y_limit] = [4, 5, 11, 12].map(|variable| {
        let mut regs = Regs::default();
        regs.r[..2].copy_from_slice(&[u32::MAX, variable]);
        os.perform(X | swi::READ_MODE_VARIABLE, &mut regs)
            .map(|()| regs.r[2])
    });
    let (width, height) = ((x_limit? + 1) << x_eig?, (y_limit? + 1) << y_eig?);
    let x0 = (width.cast_signed() - WIDTH) / 2;
    let y0 = (height.cast_signed() - HEIGHT) / 2;
    os.write_words(
        SCRATCH,
        &[
            handle,
            x0.cast_unsigned(),
            y0.cast_unsigned(),
            (x0 + WIDTH).cast_unsigned(),
            (y0 + HEIGHT).cast_unsigned(),
            0,
            0,
            u32::MAX,
        ],
    )?;
    let mut regs = Regs::default();
    regs.r[1] = SCRATCH;
    os.perform(X | wimp::OPEN_WINDOW, &mut regs)
}

/// The window's open state, as a request to open it holds it, opened.
pub(super) fn reopen(os: &mut Os<'_>) -> Result<(), Fail> {
    let mut regs = Regs::default();
    regs.r[1] = POLL;
    os.perform(X | wimp::OPEN_WINDOW, &mut regs)
}

/// `view` shown, only what differs from what `shown` holds redrawn.
pub(super) fn show(
    os: &mut Os<'_>,
    handle: u32,
    view: &View<'_>,
    shown: &mut Shown,
) -> Result<(), Fail> {
    if replaced(os, &mut shown.title, view.title, TITLE, TITLE_ROOM)? {
        redraw_title(os, handle)?;
    }
    if replaced(os, &mut shown.path, view.path, PATH, PATH_ROOM)? {
        redraw_icon(os, handle, PATH_ICON)?;
    }
    for (place, line) in view.lines.iter().enumerate() {
        if replaced(os, &mut shown.lines[place], line, LINES[place], LINE_ROOM)? {
            redraw_icon(os, handle, LINE_ICONS[place])?;
        }
    }
    let (done, whole) = view.progress;
    let span = i64::from(BAR_RIGHT - BAR_LEFT);
    let reach = match whole {
        0 => 0,
        whole => i64::try_from(u64::min(done, whole).saturating_mul(span.cast_unsigned()) / whole)
            .unwrap_or(span),
    };
    let bar = BAR_LEFT + i32::try_from(reach).unwrap_or(0);
    if bar != shown.bar {
        let mut regs = Regs::default();
        regs.r[..6].copy_from_slice(&[
            handle,
            BAR,
            BAR_LEFT.cast_unsigned(),
            BAR_ROW[0].cast_unsigned(),
            bar.cast_unsigned(),
            BAR_ROW[1].cast_unsigned(),
        ]);
        os.perform(X | wimp::RESIZE_ICON, &mut regs)?;
        force_redraw(os, handle, [BAR_LEFT, BAR_ROW[0], BAR_RIGHT, BAR_ROW[1]])?;
        shown.bar = bar;
    }
    if !view.buttons.iter().eq(shown.buttons.iter()) {
        buttons(os, handle, view.buttons, shown)?;
    }
    Ok(())
}

/// `text`, cut to `room`, laid at `at` where it differs from `held`:
/// whether it did.
fn replaced(
    os: &mut Os<'_>,
    held: &mut Vec<u8>,
    text: &[u8],
    at: u32,
    room: usize,
) -> Result<bool, Fail> {
    let text = &text[..text.len().min(room - 1)];
    if held.as_slice() == text {
        return Ok(false);
    }
    os.write_terminated(at, text, 0, room)?;
    held.clear();
    held.try_reserve(text.len()).map_err(|_| os.no_memory())?;
    held.extend_from_slice(text);
    Ok(true)
}

/// The row of buttons made `labels`, spread across the window.
fn buttons(os: &mut Os<'_>, handle: u32, labels: &[&[u8]], shown: &mut Shown) -> Result<(), Fail> {
    for place in (0..shown.buttons.len()).rev() {
        os.write_words(SCRATCH, &[handle, FIRST_BUTTON + len32(place)])?;
        let mut regs = Regs::default();
        regs.r[1] = SCRATCH;
        os.perform(X | wimp::DELETE_ICON, &mut regs)?;
    }
    shown.buttons.clear();
    let count = labels.len().min(BUTTONS_MOST);
    shown
        .buttons
        .try_reserve(count)
        .map_err(|_| os.no_memory())?;
    let flags = INDIRECTED_TEXT
        | icon::BORDER
        | icon::HCENTRE
        | icon::VCENTRE
        | icon::FILLED
        | (CLICK << icon::BUTTON_SHIFT)
        | (u32::from(BLACK) << icon::FOREGROUND_SHIFT)
        | (u32::from(LIGHT_GREY) << icon::BACKGROUND_SHIFT);
    let slots = i32::try_from(count).unwrap_or(1).max(1);
    for (place, label) in labels.iter().take(count).enumerate() {
        let label = &label[..label.len().min(LABEL_ROOM - 1)];
        let text = LABELS + len32(place * LABEL_ROOM);
        os.write_terminated(text, label, 0, LABEL_ROOM)?;
        let centre = WIDTH * (2 * i32::try_from(place).unwrap_or(0) + 1) / (2 * slots);
        let x0 = centre - BUTTON_WIDTH / 2;
        os.write_words(
            SCRATCH,
            &[
                handle,
                x0.cast_unsigned(),
                BUTTON_ROW[0].cast_unsigned(),
                (x0 + BUTTON_WIDTH).cast_unsigned(),
                BUTTON_ROW[1].cast_unsigned(),
                flags,
                text,
                ACTION_VALIDATION,
                len32(LABEL_ROOM),
            ],
        )?;
        let mut regs = Regs::default();
        regs.r[1] = SCRATCH;
        os.perform(X | wimp::CREATE_ICON, &mut regs)?;
        let copy = tairix_util::fallible::copied(label).ok_or_else(|| os.no_memory())?;
        shown.buttons.push(copy);
    }
    force_redraw(os, handle, [0, BUTTON_ROW[0] - 8, WIDTH, BUTTON_ROW[1] + 8])
}

/// The icon `number` of window `handle` drawn again.
fn redraw_icon(os: &mut Os<'_>, handle: u32, number: u32) -> Result<(), Fail> {
    os.write_words(SCRATCH, &[handle, number])?;
    let mut regs = Regs::default();
    regs.r[1] = SCRATCH;
    os.perform(X | wimp::GET_ICON_STATE, &mut regs)?;
    let mut bbox = [0; 4];
    os.read_words(SCRATCH + 8, &mut bbox)?;
    force_redraw(os, handle, bbox.map(u32::cast_signed))
}

/// The window's title bar drawn again.
fn redraw_title(os: &mut Os<'_>, handle: u32) -> Result<(), Fail> {
    let mut regs = Regs::default();
    regs.r[..3].copy_from_slice(&[handle, tairix_riscos_kernel::desktop::wimp::TASK, 3]);
    os.perform(X | wimp::FORCE_REDRAW, &mut regs)
}

/// `bbox` of window `handle`'s work area drawn again.
fn force_redraw(os: &mut Os<'_>, handle: u32, bbox: [i32; 4]) -> Result<(), Fail> {
    let mut regs = Regs::default();
    regs.r[0] = handle;
    for (n, edge) in bbox.into_iter().enumerate() {
        regs.r[1 + n] = edge.cast_unsigned();
    }
    os.perform(X | wimp::FORCE_REDRAW, &mut regs)
}
