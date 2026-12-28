//! The command window (`plans/RISCOS-EMULATOR.md` §9.1) a program the
//! desktop starts is given over the desktop's screen, as RISC OS 5.30 was
//! probed giving one: its text window the cells wholly within the box from
//! an eighth to seven eighths of the screen across and from nine to
//! twenty-three thirty-seconds of it up, the graphics window left whole.
//! It is out of sight until its program's first output, which clears it and
//! homes the cursor in the colours the Wimp asked for, or the nearest the
//! screen has, drawn with as `OS_SetColour` sets them so the VDU variables
//! still report the mode's.
//! What it shows is what the display gives for its context, the whole
//! screen once its program's text window reaches past the box, as a program
//! taking the screen with `VDU 26` does; while the context is set aside it
//! is kept, since every context showing the desktop draws on the one screen
//! memory.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_colour::Rgb;
use tairix_riscos_kernel::os::{Fail, Os};
use tairix_riscos_kernel::output::CommandColours;

use crate::colourtrans::matching::{Loadings, Look};
use crate::mode::Format;
use crate::screen::AREA;
use crate::state::{read, with, Vdu};
use crate::text::Window;

/// A command window.
pub(crate) struct Command {
    /// The cells it shows, and their pixels.
    cells: Window,
    pub(crate) area: Area,
    /// The colours its program's first output opens it in; none once open.
    opening: Option<CommandColours>,
    /// What it shows, row by row, while its context is set aside: reserved
    /// as it opens, so setting the context aside needs no memory.
    kept: Vec<u8>,
    /// `kept` holds what it showed as its context was last set aside.
    holding: bool,
}

/// Pixels of the screen, from its top left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Area {
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

impl Command {
    /// What it shows, where its program has written to it.
    pub(crate) fn shown(&self) -> Option<Area> {
        self.opening.is_none().then_some(self.area)
    }

    /// The colours it is to open in, where its program has not written to it.
    pub(crate) const fn unopened(&self) -> Option<CommandColours> {
        self.opening
    }
}

/// The cells of `format`'s screen a command window holds: none on a screen
/// too small for one.
pub(crate) fn cells(format: &Format) -> Option<Window> {
    let cell = format.cell();
    let (x_eig, y_eig) = (format.x_eig(), format.y_eig());
    let (across, up) = (
        u64::from(format.width()) << x_eig,
        u64::from(format.height()) << y_eig,
    );
    let (left, right) = ((across / 8) >> x_eig, (across * 7 / 8) >> x_eig);
    let (top, bottom) = ((up - up * 23 / 32) >> y_eig, (up - up * 9 / 32) >> y_eig);
    let (size_x, space_y) = (u64::from(cell.size_x), u64::from(cell.space_y));
    let (first_column, end_column) = (left.div_ceil(size_x), right / size_x);
    let (first_row, end_row) = (top.div_ceil(space_y), bottom / space_y);
    let cell = |n: u64| u32::try_from(n).ok();
    (first_column < end_column && first_row < end_row).then_some(Window {
        left: cell(first_column)?,
        bottom: cell(end_row - 1)?,
        right: cell(end_column - 1)?,
        top: cell(first_row)?,
    })
}

/// The current context given a command window opening in `colours` over
/// the desktop's screen, its text window and cursor in it; given none, its
/// window closed: [`tairix_riscos_kernel::output::VduDrivers::command_window`].
pub(crate) fn command_window(os: &mut Os<'_>, colours: Option<CommandColours>) -> Result<(), Fail> {
    close(os)?;
    let Some(colours) = colours else {
        return Ok(());
    };
    os.show_desktop()?;
    place(os, colours)
}

/// A command window opening in `colours` placed on the desktop's screen, its
/// text window and cursor in it: none on a screen too small for one.
pub(crate) fn place(os: &mut Os<'_>, colours: CommandColours) -> Result<(), Fail> {
    with(os, |vdu, _| {
        let format = vdu.screen.format;
        let Some(cells) = cells(&format) else {
            return Ok(());
        };
        vdu.text.window = cells;
        vdu.text.windowed = true;
        vdu.text.vdu5 = false;
        vdu.text.editing = None;
        vdu.home();
        vdu.command = Some(Command {
            cells,
            area: area_of(&format, cells),
            opening: Some(colours),
            kept: Vec::new(),
            holding: false,
        });
        Ok(())
    })
}

/// The pixels of `format`'s cells `cells`.
pub(crate) fn area_of(format: &Format, cells: Window) -> Area {
    let cell = format.cell();
    Area {
        x: cells.left * cell.size_x,
        y: cells.top * cell.space_y,
        width: (cells.right - cells.left + 1) * cell.size_x,
        height: (cells.bottom - cells.top + 1) * cell.space_y,
    }
}

/// The current context's open command window shown whole where its
/// program's text window now reaches past the cells it shows, room made to
/// keep the whole screen.
pub(crate) fn follow_text_window(os: &mut Os<'_>) -> Result<(), Fail> {
    let grown = with(os, |vdu, os| {
        let (format, window) = (vdu.screen.format, vdu.text.window);
        let Some(command) = vdu.command.as_mut().filter(|c| c.opening.is_none()) else {
            return Ok(false);
        };
        let shown = command.cells;
        let within = window.left >= shown.left
            && window.right <= shown.right
            && window.top >= shown.top
            && window.bottom <= shown.bottom;
        if within {
            return Ok(false);
        }
        let (columns, rows) = format.cells();
        let whole = Window {
            left: 0,
            bottom: rows - 1,
            right: columns - 1,
            top: 0,
        };
        let row_bytes = (format.width() << format.log2_bpp()) / 8;
        let bytes = row_bytes as usize * format.height() as usize;
        let more = bytes.saturating_sub(command.kept.len());
        if command.kept.try_reserve_exact(more).is_err() {
            return Err(os.no_memory());
        }
        command.cells = whole;
        command.area = Area {
            x: 0,
            y: 0,
            width: format.width(),
            height: format.height(),
        };
        Ok(true)
    })?;
    if grown {
        watch(os)?;
    }
    Ok(())
}

/// The current context's command window closed, the display no longer
/// watching what it showed.
fn close(os: &mut Os<'_>) -> Result<(), Fail> {
    let span = with(os, |vdu, _| {
        Ok(vdu.command.take().and_then(|command| span(vdu, &command)))
    })?;
    match span {
        Some(span) => os.unwatch_area_for_display(AREA, span),
        None => Ok(()),
    }
}

/// The current context's command window opened by its program's first
/// output: cleared, the cursor home, in the colours it was given, and room
/// made to keep what it shows.
pub(crate) fn open(os: &mut Os<'_>) -> Result<(), Fail> {
    if read(os, |vdu, _| {
        vdu.command.as_ref().is_some_and(|c| c.opening.is_some())
    }) != Some(true)
    {
        return Ok(());
    }
    let shown = crate::colourtrans::palettes::current(os)?;
    let pixel = |word| {
        let wanted = Rgb::from_riscos_word(word);
        shown.colour_number(wanted, Loadings::DEFAULT, Look::Nearest)
    };
    with(os, |vdu, os| {
        let row_bytes = row_bytes(vdu);
        let Some(command) = vdu.command.as_mut() else {
            return Ok(());
        };
        let Some(colours) = command.opening.take() else {
            return Ok(());
        };
        let bytes = row_bytes as usize * command.area.height as usize;
        if command.kept.try_reserve_exact(bytes).is_err() {
            command.opening = Some(colours);
            return Err(os.no_memory());
        }
        vdu.colours.text_fore.set = Some(pixel(colours.text));
        vdu.colours.text_back.set = Some(pixel(colours.background));
        vdu.clear_text_window(os)
    })?;
    watch(os)
}

/// The display watching what the current context's open command window
/// shows.
pub(crate) fn watch(os: &mut Os<'_>) -> Result<(), Fail> {
    match read(os, |vdu, _| open_span(vdu)).flatten() {
        Some(span) => os.watch_area_for_display(AREA, span),
        None => Ok(()),
    }
}

/// Whether the current context's screen shows, as
/// [`tairix_riscos_kernel::output::VduDrivers::shown`] asks: a screen of its
/// own, or a command window its program has written to.
pub(crate) fn shown(os: &mut Os<'_>) -> bool {
    read(os, |vdu, _| {
        vdu.screen.desktop.is_none() || vdu.command.as_ref().is_some_and(|c| c.shown().is_some())
    })
    .unwrap_or(false)
}

/// What the current context's open command window shows kept, row by row,
/// as [`tairix_riscos_kernel::output::VduDrivers::set_aside`] asks.
pub(crate) fn set_aside(os: &mut Os<'_>) {
    let _ = with(os, |vdu, os| {
        let (line, row_bytes) = (line_bytes(vdu), row_bytes(vdu));
        let base = vdu.screen.base;
        let Some(span) = open_span(vdu).filter(|_| row_bytes > 0) else {
            return Ok(());
        };
        let Some(command) = vdu.command.as_mut() else {
            return Ok(());
        };
        let (first, area) = (base + span.start, command.area);
        command.kept.clear();
        command
            .kept
            .resize(row_bytes as usize * area.height as usize, 0);
        for (row, kept) in (0..).zip(command.kept.chunks_exact_mut(row_bytes as usize)) {
            if os.read_bytes(first + row * line, kept).is_err() {
                kept.fill(0);
            }
        }
        command.holding = true;
        Ok(())
    });
}

/// What the current context's command window showed put back, unseen by
/// the display since the front end has it already, as
/// [`tairix_riscos_kernel::output::VduDrivers::resumed`] asks.
pub(crate) fn resumed(os: &mut Os<'_>) {
    let Some(span) = read(os, |vdu, _| {
        let held = vdu
            .command
            .as_ref()
            .filter(|c| c.holding && row_bytes(vdu) > 0);
        held.and_then(|c| span(vdu, c))
    })
    .flatten() else {
        return;
    };
    let _ = os.unwatch_area_for_display(AREA, span.clone());
    let _ = with(os, |vdu, os| {
        let (line, row_bytes) = (line_bytes(vdu), row_bytes(vdu));
        let first = vdu.screen.base + span.start;
        let Some(command) = vdu.command.as_mut() else {
            return Ok(());
        };
        for (row, kept) in (0..).zip(command.kept.chunks_exact(row_bytes as usize)) {
            let _ = os.write_bytes(first + row * line, kept);
        }
        command.holding = false;
        Ok(())
    });
    let _ = os.watch_area_for_display(AREA, span);
}

/// The bottom left of what the current context's command window shows, in
/// OS units from the screen's, the screen's own corner for a screen of its
/// own: [`tairix_riscos_kernel::output::VduDrivers::view_origin`].
pub(crate) fn view_origin(os: &mut Os<'_>) -> (i32, i32) {
    read(os, |vdu, _| {
        let format = vdu.screen.format;
        let area = vdu.command.as_ref().and_then(Command::shown)?;
        let below = format.height().checked_sub(area.y + area.height)?;
        Some((
            (area.x << format.x_eig()).cast_signed(),
            (below << format.y_eig()).cast_signed(),
        ))
    })
    .flatten()
    .unwrap_or((0, 0))
}

/// The bytes of a row of what `vdu`'s command window shows.
fn row_bytes(vdu: &Vdu) -> u32 {
    let width = vdu.command.as_ref().map_or(0, |c| c.area.width);
    (width << vdu.screen.format.log2_bpp()) / 8
}

/// The bytes from a line of `vdu`'s screen to the next.
fn line_bytes(vdu: &Vdu) -> u32 {
    vdu.screen.format.line_length()
}

/// What `vdu`'s open command window shows, as offsets into the screen's
/// area.
fn open_span(vdu: &Vdu) -> Option<Range<u32>> {
    vdu.command
        .as_ref()
        .filter(|c| c.opening.is_none())
        .and_then(|c| span(vdu, c))
}

/// What `command` on `vdu`'s screen covers, as offsets into the screen's
/// area: none for one its program never opened.
fn span(vdu: &Vdu, command: &Command) -> Option<Range<u32>> {
    let area = command.shown()?;
    let line = line_bytes(vdu);
    let first = vdu.screen.vdu_start + area.y * line + (area.x << vdu.screen.format.log2_bpp()) / 8;
    let end = vdu.screen.vdu_start
        + (area.y + area.height - 1) * line
        + ((area.x + area.width) << vdu.screen.format.log2_bpp()) / 8;
    Some(first..end)
}

#[cfg(test)]
mod tests {
    use tairix_vdu::mode::var;

    use super::cells;
    use crate::mode::Format;
    use crate::text::Window;

    /// A desktop's width, height and eigen factors, and the text window's
    /// left, bottom, right and top a program started on it had.
    type Recorded = ((u32, u32, u32, u32), [u32; 4]);

    /// Recorded on RISC OS 5.30 at 32 bits a pixel, before the program's
    /// first output.
    const RECORDED: [Recorded; 7] = [
        ((640, 480, 1, 1), [10, 42, 69, 17]),
        ((640, 256, 1, 2), [10, 22, 69, 9]),
        ((320, 256, 1, 1), [5, 22, 34, 9]),
        ((640, 352, 1, 1), [10, 30, 69, 13]),
        ((320, 240, 1, 1), [5, 20, 34, 9]),
        ((640, 200, 1, 2), [10, 16, 69, 7]),
        ((320, 480, 1, 1), [5, 42, 34, 17]),
    ];

    fn format(width: u32, height: u32, x_eig: u32, y_eig: u32) -> Format {
        Format::selector(width, height, 5, [(var::X_EIG, x_eig), (var::Y_EIG, y_eig)])
            .expect("a mode")
    }

    #[test]
    fn a_command_window_holds_the_cells_risc_os_5_30_gives_one_at_every_recorded_size() {
        for ((width, height, x_eig, y_eig), [left, bottom, right, top]) in RECORDED {
            assert_eq!(
                cells(&format(width, height, x_eig, y_eig)),
                Some(Window {
                    left,
                    bottom,
                    right,
                    top
                }),
                "{width} by {height}"
            );
        }
    }

    #[test]
    fn a_desktop_whose_edges_fall_within_cells_holds_only_whole_ones() {
        // 1080 lines at eig 1: the box's edges 304 and 776 lines down.
        assert_eq!(
            cells(&format(1920, 1080, 1, 1)),
            Some(Window {
                left: 30,
                bottom: 96,
                right: 209,
                top: 38
            })
        );
    }

    #[test]
    fn a_screen_too_small_for_a_cell_between_its_edges_holds_none() {
        assert_eq!(cells(&format(16, 32, 1, 1)), None);
    }
}
