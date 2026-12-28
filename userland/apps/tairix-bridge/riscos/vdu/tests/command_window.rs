//! The command window over the desktop's screen, held to what RISC OS 5.30
//! was probed giving a program the desktop starts on a 640 by 480 desktop:
//! the desktop's mode, the graphics window whole and the text window the
//! box, out of sight until the first output, which opens it black on white
//! with the VDU variables still reporting the mode's colours; the whole
//! screen shown once the text window reaches past the box; what it shows
//! kept while another context draws on the one screen.

mod common;

use common::{call, drivers, launched, read_words, vdu, write_words};
use tairix_riscos_filing::session::Session;
use tairix_riscos_kernel::desktop::DesktopScreen;
use tairix_riscos_kernel::output::CommandColours;
use tairix_riscos_kernel::swi::os::{BYTE, READ_MODE_VARIABLE, READ_VDU_VARIABLES};
use tairix_riscos_vdu::display;

const BLACK_ON_WHITE: CommandColours = CommandColours {
    text: 0,
    background: 0xFFFF_FF00,
};
/// Where VDU variables are asked for and answered.
const ASKED: u32 = 0x9800;
const ANSWERED: u32 = 0x9900;
/// The graphics window's left, bottom, right and top, then the text
/// window's.
const WINDOWS: [u32; 8] = [128, 129, 130, 131, 132, 133, 134, 135];
/// The text colours, foreground then background.
const TEXT_COLOURS: [u32; 2] = [155, 156];
/// The box on a 640 by 480 desktop, as RISC OS 5.30 gave it: its first
/// pixel across and line down, and its size.
const BOX: (u32, u32, u32, u32) = (80, 136, 480, 208);
const WHITE: u32 = 0xFF_FFFF;

/// A session whose desktop is 640 by 480 at eig 1, a command window given.
fn given() -> Session {
    let mut session = drivers(b"");
    let screen = DesktopScreen {
        width: 640,
        height: 480,
        eig: 1,
        ..session.kernel.os().desktop_screen()
    };
    session.kernel.os().set_desktop_screen(screen);
    session
        .kernel
        .os()
        .give_command_window(Some(BLACK_ON_WHITE))
        .expect("given");
    session
}

/// VDU variables `numbers`, read.
fn variables(session: &mut Session, numbers: &[u32]) -> Vec<u32> {
    let mut asked = numbers.to_vec();
    asked.push(u32::MAX);
    write_words(session, ASKED, &asked);
    call(session, READ_VDU_VARIABLES, &[ASKED, ANSWERED]).expect("read");
    read_words(
        session,
        ANSWERED,
        u32::try_from(numbers.len()).expect("few"),
    )
}

/// The current mode's variable `number`.
fn mode_variable(session: &mut Session, number: u32) -> u32 {
    call(session, READ_MODE_VARIABLE, &[u32::MAX, number])
        .expect("read")
        .r[2]
}

/// Every line on display.
fn lines(session: &mut Session) -> Vec<Vec<u32>> {
    let height = display::view(&mut session.kernel.os()).map_or(0, |view| view.height);
    (0..height)
        .map(|row| {
            let mut line = Vec::new();
            display::line(&mut session.kernel.os(), row, &mut line).expect("read");
            line
        })
        .collect()
}

/// The runs of lines on display `damage` gives.
fn damaged(session: &mut Session) -> Vec<(u32, u32)> {
    let mut runs = Vec::new();
    display::damage(&mut session.kernel.os(), |first, last| {
        runs.push((first, last));
    });
    runs
}

#[test]
fn a_command_window_is_the_desktop_s_mode_with_its_text_window_the_box_out_of_sight() {
    let mut session = given();
    assert_eq!(
        [9, 11, 12].map(|number| mode_variable(&mut session, number)),
        [5, 639, 479],
        "the desktop's mode"
    );
    assert_eq!(
        variables(&mut session, &WINDOWS),
        [0, 0, 639, 479, 10, 42, 69, 17],
        "the graphics window whole, the text window the box"
    );
    let cursor = call(&mut session, BYTE, &[134]).expect("read");
    assert_eq!((cursor.r[1], cursor.r[2]), (0, 0), "home in the box");
    assert!(!session.kernel.os().screen_shown());
    assert!(display::view(&mut session.kernel.os()).is_none());
    call(&mut session, BYTE, &[117]).expect("a read");
    assert!(
        display::view(&mut session.kernel.os()).is_none(),
        "a read writes nothing"
    );
}

#[test]
fn its_first_output_opens_it_black_on_white_the_variables_keeping_the_mode_s_colours() {
    let mut session = given();
    let colours = variables(&mut session, &TEXT_COLOURS);
    vdu(&mut session, b"x").expect("written");
    assert!(session.kernel.os().screen_shown());
    let view = display::view(&mut session.kernel.os()).expect("the box");
    let (_, _, width, height) = BOX;
    assert_eq!(
        (view.width, view.height, view.x_eig, view.y_eig),
        (width, height, 1, 1)
    );
    let screen = session.kernel.os().desktop_screen();
    assert_eq!(
        tairix_riscos_vdu::desktop::command_window(screen),
        Some((width, height)),
        "as big as its desktop has it"
    );
    assert_eq!(
        variables(&mut session, &TEXT_COLOURS),
        colours,
        "the mode's colours, as OS_SetColour leaves them"
    );
    let shown = lines(&mut session);
    let (mut first_cell, mut rest) = (Vec::new(), Vec::new());
    for line in &shown[..8] {
        let (cell, beyond) = line.split_at(8);
        first_cell.extend_from_slice(cell);
        rest.extend_from_slice(beyond);
    }
    assert!(
        first_cell.contains(&0) && first_cell.contains(&WHITE),
        "the x black on white"
    );
    assert!(rest.iter().all(|&colour| colour == WHITE), "white past it");
    assert!(
        shown[8..].iter().flatten().all(|&colour| colour == WHITE),
        "the box cleared"
    );
    let cursor = display::cursor(&mut session.kernel.os()).expect("drawn");
    assert_eq!(
        (cursor.x, cursor.y),
        (8, 0),
        "past the x, from the box's corner"
    );
}

#[test]
fn what_it_shows_is_kept_while_another_context_draws_where_it_lies() {
    let mut session = given();
    let first = session.kernel.os().context();
    vdu(&mut session, b"x").expect("written");
    let shown = lines(&mut session);
    damaged(&mut session);
    launched(&mut session);
    session.kernel.os().show_desktop().expect("the desktop's");
    session
        .kernel
        .os()
        .switch_context(first)
        .expect("switched back");
    assert_eq!(damaged(&mut session), [], "putting it back is not drawing");
    launched(&mut session);
    session.kernel.os().show_desktop().expect("the desktop's");
    // Text cells 15 to 20 of row 18 cleared in colour 1: lines 144 to 151,
    // the box's eighth to fifteenth.
    vdu(&mut session, &[28, 15, 18, 20, 18, 17, 129, 12]).expect("drawn over the box");
    session
        .kernel
        .os()
        .switch_context(first)
        .expect("switched back");
    assert_eq!(lines(&mut session), shown, "what it showed put back");
    assert_eq!(
        damaged(&mut session),
        [(8, 15)],
        "only the lines drawn over"
    );
}

#[test]
fn a_closed_command_window_shows_nothing_and_leaves_its_text_window() {
    let mut session = given();
    vdu(&mut session, b"x").expect("written");
    session
        .kernel
        .os()
        .give_command_window(None)
        .expect("closed");
    assert!(!session.kernel.os().screen_shown());
    assert!(display::view(&mut session.kernel.os()).is_none());
    assert_eq!(
        variables(&mut session, &WINDOWS[4..]),
        [10, 42, 69, 17],
        "the box still its text window"
    );
    vdu(&mut session, b"y").expect("written");
    assert!(
        display::view(&mut session.kernel.os()).is_none(),
        "written over the desktop's screen, shown nowhere"
    );
}

#[test]
fn a_place_on_a_command_window_is_from_its_bottom_left_in_os_units() {
    let mut session = given();
    let origin = tairix_riscos_vdu::DRIVERS.view_origin;
    assert_eq!(origin(&mut session.kernel.os()), (0, 0), "nothing shown");
    vdu(&mut session, b"x").expect("written");
    let (x, y, _, height) = BOX;
    assert_eq!(
        origin(&mut session.kernel.os()),
        (2 * x.cast_signed(), 2 * (480 - y - height).cast_signed())
    );
}

#[test]
fn a_program_that_takes_the_whole_screen_is_shown_it_whole() {
    let mut session = given();
    vdu(&mut session, &[28, 12, 40, 60, 20]).expect("a window within the box");
    assert_eq!(
        display::view(&mut session.kernel.os()).map(|view| (view.width, view.height)),
        Some((480, 208)),
        "the box while its text window lies within it"
    );
    vdu(&mut session, &[26, 12]).expect("the whole screen, cleared");
    vdu(&mut session, b"x").expect("written at its corner");
    let view = display::view(&mut session.kernel.os()).expect("shown");
    assert_eq!((view.width, view.height), (640, 480), "the whole screen");
    let shown = lines(&mut session);
    assert!(
        shown[..8].iter().any(|line| line[..8].contains(&0)),
        "the x at the screen's corner"
    );
    let origin = tairix_riscos_vdu::DRIVERS.view_origin;
    assert_eq!(origin(&mut session.kernel.os()), (0, 0));
}
