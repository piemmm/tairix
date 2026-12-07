//! What a front end shows of a session's screen: the bank on display and
//! its geometry, its pixels as colours through the palette in its flash
//! state now and what that palette is, the lines written since last asked,
//! the text cursor and pointer to draw over it and whether the hourglass
//! shows, and the bounds of what it is given. The cursor is drawn over the
//! screen rather than into its memory, so a program reading its screen never
//! finds it there.

use alloc::vec::Vec;

use tairix_collections::BitVec;
use tairix_colour::Rgb;
use tairix_riscos_arm::mmu::GRANULE_SIZE;
use tairix_riscos_kernel::os::{len32, Fail, Os};

use crate::colour::Direct;
use crate::palette::EIGHT_BIT_COLOURS;
use crate::pointer::{MOST_HEIGHT, MOST_WIDTH, PIXELS_PER_BYTE};
use crate::screen::AREA;
use crate::state::read;

/// The most pixels across a pointer is.
pub const POINTER_WIDTH_MOST: u32 = MOST_WIDTH as u32 * PIXELS_PER_BYTE;
/// The most lines down it is.
pub const POINTER_HEIGHT_MOST: u32 = MOST_HEIGHT as u32;
/// The colours its pixels may be past nought, which is clear.
pub const POINTER_COLOURS: u8 = 3;
/// The largest eigen factor a screen on display has, across or up.
pub const EIG_MOST: u32 = crate::mode::MOST_EIG;

/// The screen on display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    /// Pixels across.
    pub width: u32,
    /// Pixels down.
    pub height: u32,
    /// A pixel is `1 << x_eig` OS units across: with `y_eig`, the aspect
    /// the front end scales it to.
    pub x_eig: u32,
    /// And `1 << y_eig` up.
    pub y_eig: u32,
    /// The border's colour, as `&RRGGBB`.
    pub border: u32,
    /// The screen is blanked: show it black.
    pub blanked: bool,
}

/// The text cursor to draw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    /// Its cell's left pixel, from the screen's left.
    pub x: u32,
    /// Its cell's top line, from the screen's top.
    pub y: u32,
    /// The pixels across it covers.
    pub width: u32,
    /// The lines of the cell it covers.
    pub lines: core::ops::RangeInclusive<u32>,
    /// How it flashes.
    pub flash: Flash,
}

/// How the text cursor flashes, as `VDU 23,0,10` sets it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flash {
    /// It stands steady.
    Steady,
    /// Fast.
    Fast,
    /// Slowly.
    Slow,
}

impl Flash {
    /// How long it stands lit, then unlit, in centiseconds: a sixteenth and a
    /// thirty-second of a 50 Hz field rate, as the 6845 flashed it.
    #[must_use]
    pub const fn half_period_cs(self) -> Option<u32> {
        match self {
            Self::Steady => None,
            Self::Fast => Some(16),
            Self::Slow => Some(32),
        }
    }
}

/// The pointer to draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PointerView {
    /// Its pixels across.
    pub width: u32,
    /// Its pixels down.
    pub height: u32,
    /// Its colours 1 to 3, as `&RRGGBB`.
    pub colours: [u32; POINTER_COLOURS as usize],
    /// The screen pixel its active point is at, from the screen's top left.
    pub at: (i32, i32),
    /// Its active point within it.
    pub active: (u32, u32),
}

/// What turns the screen's pixels into colours: the palette in both flash
/// states, and which is showing. Where it changes, every line looks
/// different though none was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    entries: [[u32; 2]; EIGHT_BIT_COLOURS],
    second: bool,
}

/// The screen's [`Shown`] as it stands.
pub fn shown(os: &mut Os<'_>) -> Option<Shown> {
    read(os, |vdu, _| Shown {
        entries: vdu.palette.entries,
        second: vdu.palette.second,
    })
}

/// The screen on display; none for a Wimp task's, which shows nothing, or
/// one out of sight until it is written to.
pub fn view(os: &mut Os<'_>) -> Option<View> {
    read(os, |vdu, _| {
        if vdu.screen.desktop.is_some() || vdu.screen.hidden {
            return None;
        }
        let f = &vdu.screen.format;
        Some(View {
            width: f.shown_width(),
            height: f.height(),
            x_eig: f.x_eig(),
            y_eig: f.y_eig(),
            border: rgb(Rgb::from_riscos_word(
                vdu.palette.border[usize::from(vdu.palette.second)],
            )),
            blanked: vdu.palette.blanked,
        })
    })
    .flatten()
}

/// `colour` as `&RRGGBB`.
pub(crate) const fn rgb(colour: Rgb) -> u32 {
    let [r, g, b] = colour.to_array();
    u32::from_be_bytes([0, r, g, b])
}

/// Line `row` from the top of the screen on display, a colour as `&RRGGBB`
/// for each of its pixels.
///
/// # Errors
///
/// The abort reading the screen's memory gives.
pub fn line(os: &mut Os<'_>, row: u32, out: &mut Vec<u32>) -> Result<(), Fail> {
    out.clear();
    read(os, |vdu, os| {
        let format = vdu.screen.format;
        if row >= format.height() {
            return Ok(());
        }
        let stored = format.width() as usize;
        let doubled = format.doubling() as usize;
        if out.try_reserve_exact(stored * doubled).is_err() {
            return Err(os.no_memory());
        }
        let Some(shown) = vdu.screen.shown() else {
            return Ok(());
        };
        shown.pixels(os, row, 0, format.width() - 1, out)?;
        out.resize(stored * doubled, 0);
        let bits = 1u32 << format.log2_bpp();
        let mask = format.pixel_mask();
        let direct = format.direct().then(|| Direct::of(&format));
        let palette = &vdu.palette;
        let shown = |pixel: u32| {
            direct.map_or_else(
                || rgb(palette.shown(pixel)),
                |direct| direct_rgb(direct, palette, pixel),
            )
        };
        for i in (0..stored).rev() {
            let unit = out[i];
            for (k, shift) in (0..doubled).zip((0u32..).step_by(bits as usize)) {
                out[i * doubled + k] = shown((unit >> shift) & mask);
            }
        }
        Ok(())
    })
    .unwrap_or(Ok(()))
}

/// Direct-colour `pixel`'s colour, as `&RRGGBB` through the gamma ramp.
fn direct_rgb(direct: Direct, palette: &crate::palette::Palette, pixel: u32) -> u32 {
    let [r, g, b] = direct.unpack(pixel);
    let ramp = |v: u32| Rgb::from_riscos_word(palette.entries[(v & 0xFF) as usize][0]);
    rgb(Rgb::new(
        ramp(r).to_array()[0],
        ramp(g).to_array()[1],
        ramp(b).to_array()[2],
    ))
}

/// Hands `each` the first and last lines of the screen on display stored
/// into since last asked, a run at a time, from the top. Where there is no
/// room to sort the stores into lines, every line is given.
pub fn damage(os: &mut Os<'_>, mut each: impl FnMut(u32, u32)) {
    let Some((start, size, line, height)) = read(os, |vdu, _| {
        let s = &vdu.screen;
        (
            s.display_start,
            s.size,
            s.format.line_length(),
            s.format.height(),
        )
    }) else {
        return;
    };
    let mut lines = BitVec::try_with_len(height as usize, false).ok();
    os.take_display_damage(AREA, |offset| {
        let Some(lines) = lines.as_mut() else {
            return;
        };
        if size == 0 || line == 0 {
            return;
        }
        let from_start = (offset % size + size - start % size) % size;
        let first = from_start / line;
        let last = ((from_start + GRANULE_SIZE - 1) / line).min(height.saturating_sub(1));
        if first <= last {
            lines.set_range(first as usize..last as usize + 1, true);
        }
    });
    let Some(lines) = lines else {
        if height > 0 {
            each(0, height - 1);
        }
        return;
    };
    let mut from = 0;
    while let Some(first) = lines.next_one(from) {
        let end = lines.next_zero(first).unwrap_or(lines.len());
        each(len32(first), len32(end - 1));
        from = end;
    }
}

/// The text cursor, where one is to be drawn: shown, not removed, not in
/// VDU 5, its shape covering a line of its cell, and output on the screen
/// whose text it marks.
pub fn cursor(os: &mut Os<'_>) -> Option<Cursor> {
    read(os, |vdu, _| {
        let t = &vdu.text;
        let hidden = !t.cursor.shown || t.cursor.appearance == 1 || t.vdu5;
        let elsewhere = vdu.cursors_removed > 0 || vdu.output != crate::output::Output::Screen;
        if hidden || elsewhere {
            return None;
        }
        let cell = vdu.screen.format.cell();
        let (column, row) = match t.editing {
            Some((x, y)) => t.cell(x, y),
            None => t.cursor_cell(),
        };
        let start = u32::from(t.cursor.start).min(cell.space_y - 1);
        let end = u32::from(t.cursor.end).min(cell.space_y - 1);
        (start <= end).then_some(Cursor {
            x: column * cell.size_x,
            y: row * cell.space_y,
            width: cell.size_x,
            lines: start..=end,
            flash: match t.cursor.appearance {
                2 => Flash::Fast,
                3 => Flash::Slow,
                _ => Flash::Steady,
            },
        })
    })
    .flatten()
}

/// The pointer, where a shape is selected and has been given pixels, its
/// pixels in `pixels` a row at a time, each a colour 0 to 3, nought clear: a
/// showing hourglass's frame where it is the hourglass's shape that is
/// selected. A shape no program has defined is no pointer, as RISC OS draws
/// none for it.
///
/// # Errors
///
/// "Not enough memory" where `pixels` cannot hold the shape.
pub fn pointer(os: &mut Os<'_>, pixels: &mut Vec<u8>) -> Result<Option<PointerView>, Fail> {
    pixels.clear();
    read(os, |vdu, os| {
        let p = &vdu.pointer;
        let (width, height, active) = if let Some(frame) = crate::hourglass::showing(vdu, os) {
            crate::hourglass::paint(os, frame, pixels)?;
            (
                crate::hourglass::WIDTH,
                crate::hourglass::HEIGHT,
                crate::hourglass::ACTIVE,
            )
        } else {
            let Some(shape) = p
                .selected
                .checked_sub(1)
                .and_then(|n| p.shapes.get(usize::from(n)))
                .filter(|shape| shape.width > 0 && shape.height > 0)
            else {
                return Ok(None);
            };
            if pixels.try_reserve_exact(4 * shape.data.len()).is_err() {
                return Err(os.no_memory());
            }
            pixels.extend(
                shape
                    .data
                    .iter()
                    .flat_map(|byte| (0..4).map(move |p| (byte >> (2 * p)) & 3)),
            );
            (
                u32::from(shape.width) * 4,
                u32::from(shape.height),
                (u32::from(shape.active.0), u32::from(shape.active.1)),
            )
        };
        let (x, y) = p.at(os);
        let f = &vdu.screen.format;
        let at = (
            x >> f.x_eig(),
            f.height().cast_signed() - 1 - (y >> f.y_eig()),
        );
        Ok(Some(PointerView {
            width,
            height,
            colours: vdu
                .palette
                .pointer
                .map(|[first, _]| rgb(Rgb::from_riscos_word(first))),
            at,
            active,
        }))
    })
    .unwrap_or(Ok(None))
}

/// Whether the current context's hourglass shows: its program says it is
/// busy.
#[must_use]
pub fn hourglass(os: &mut Os<'_>) -> bool {
    read(os, |vdu, os| crate::hourglass::shows(vdu, os)).unwrap_or(false)
}
