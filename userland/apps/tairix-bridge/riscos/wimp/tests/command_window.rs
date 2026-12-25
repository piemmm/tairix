//! The command window, held to what genuine RISC OS 5.30 was probed doing: a
//! program the desktop starts is in the desktop's mode from its first
//! instruction, its text window the box, out of sight until it writes to its
//! screen, and ends holding a used window until any key; `Wimp_CommandWindow`
//! opens one with a title, marks one used, closes one with its prompt or
//! without; `Wimp_Initialise` closes it unseen, its windows the whole screen
//! again where it was written to and otherwise from the task's first poll,
//! and `Wimp_CloseDown` gives the program one again, untitled.

mod common;

use common::{initialise, poll, swi, wimp_session, TASK};
use tairix_riscos_filing::session::Session;
use tairix_riscos_kernel::desktop::DesktopScreen;
use tairix_riscos_kernel::os::{Ended, Outcome, Regs, Wait};
use tairix_riscos_kernel::swi::os::{READ_MODE_VARIABLE, READ_VDU_VARIABLES};
use tairix_riscos_kernel::swi::{wimp, X};

/// A turn, in instructions, as the session's worker gives one.
const TURN: u64 = 1 << 20;
const TITLE: u32 = 0x9600;
/// What the prompt leaves on its line: the cursor past its text.
const PROMPT: &str = "Press SPACE or click to continue";
/// Where VDU variables are asked for and answered.
const ASKED: u32 = 0x9800;
const ANSWERED: u32 = 0x9900;
/// The text window's left, bottom, right and top, as RISC OS 5.30 gave a
/// program started on a 640 by 480 desktop at eig 1: the command window's
/// box, then the whole screen.
const BOX: [u32; 4] = [10, 42, 69, 17];
const WHOLE: [u32; 4] = [0, 59, 79, 0];

/// The current context's command window's own title and the number it took,
/// empty where its line titles it: none for a context that never had one.
fn title(s: &mut Session) -> Option<(u32, Vec<u8>)> {
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Wimp's desktop");
    let mut told = None;
    (desktop.command_title)(&mut os, &mut |generation, title| {
        told = Some((generation, title.to_vec()));
    });
    told
}

fn shown(s: &mut Session) -> bool {
    s.kernel.os().screen_shown()
}

/// `program` run in BASIC in the current context for a turn.
fn basic(s: &mut Session, program: &str) -> Outcome {
    common::basic(s, program, TURN)
}

/// The current context's text window: left, bottom, right and top.
fn text_window(s: &mut Session) -> [u32; 4] {
    let mut os = s.kernel.os();
    os.write_words(ASKED, &[132, 133, 134, 135, u32::MAX])
        .expect("asked");
    let mut regs = Regs::default();
    regs.r[..2].copy_from_slice(&[ASKED, ANSWERED]);
    os.perform(X | READ_VDU_VARIABLES, &mut regs).expect("read");
    let mut words = [0; 4];
    os.read_words(ANSWERED, &mut words).expect("answered");
    words
}

/// The current mode's depth, last column and last row.
fn mode(s: &mut Session) -> [u32; 3] {
    [9, 11, 12].map(|number| {
        swi(s, READ_MODE_VARIABLE, &[u32::MAX, number])
            .expect("read")
            .r[2]
    })
}

/// A program the desktop starts, on the desktop RISC OS 5.30 was probed
/// with.
fn started() -> Session {
    let mut s = wimp_session();
    s.kernel.os().set_desktop_screen(DesktopScreen {
        width: 640,
        height: 480,
        eig: 1,
        ..DesktopScreen::REFERENCE
    });
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Wimp's desktop");
    (desktop.command_window)(&mut os, true).expect("given one");
    s
}

/// The text cursor's column and row.
fn cursor(s: &mut Session) -> (u32, u32) {
    let regs = swi(s, tairix_riscos_kernel::swi::os::BYTE, &[134]).expect("read");
    (regs.r[1], regs.r[2])
}

#[test]
fn a_titled_window_shows_once_written_and_a_used_one_waits_for_a_key_to_close() {
    let mut s = wimp_session();
    s.kernel
        .os()
        .write_terminated(TITLE, b"Catalogue", 0, 16)
        .expect("the title");
    swi(&mut s, wimp::COMMAND_WINDOW, &[TITLE]).expect("opened");
    assert!(!shown(&mut s), "out of sight until written to");
    let (generation, own) = title(&mut s).expect("open");
    assert_eq!(own, b"Catalogue");
    let outcome = basic(
        &mut s,
        "PRINT \"one\";:SYS \"Wimp_CommandWindow\",0:PRINT \"after\"",
    );
    assert_eq!(
        outcome,
        Outcome::Waiting(Wait::Input { until: None }),
        "the prompt waits as the program's own SWI"
    );
    assert!(shown(&mut s), "shown once written to");
    assert_eq!(
        cursor(&mut s),
        (u32::try_from(PROMPT.len()).expect("short"), 1),
        "the prompt on a line of its own"
    );
    s.type_keys(b"a");
    assert_eq!(s.run(TURN), Outcome::Ended(Ended::Exit { code: 0 }));
    let (closed, own) = title(&mut s).expect("had one");
    assert!(
        own.is_empty() && closed != generation,
        "its title given up as the key closed it"
    );
    assert!(
        !shown(&mut s),
        "written to after its close, over the desktop's screen, shown nowhere"
    );
    swi(&mut s, wimp::COMMAND_WINDOW, &[TITLE]).expect("opened again");
    assert!(
        title(&mut s).is_some_and(|(again, _)| again != closed),
        "a title the front end can tell from the last"
    );
}

#[test]
fn an_unused_window_closes_at_once_unless_marked_and_a_quiet_close_never_prompts() {
    let mut s = wimp_session();
    s.kernel
        .os()
        .write_terminated(TITLE, b"Quiet", 0, 16)
        .expect("the title");
    swi(&mut s, wimp::COMMAND_WINDOW, &[TITLE]).expect("opened");
    swi(&mut s, wimp::COMMAND_WINDOW, &[0]).expect("closed at once: nothing was written");
    assert_eq!(title(&mut s).map(|(_, own)| own), Some(Vec::new()));
    assert!(!shown(&mut s), "left out of sight");
    swi(&mut s, wimp::COMMAND_WINDOW, &[TITLE]).expect("opened");
    swi(&mut s, wimp::COMMAND_WINDOW, &[1]).expect("marked");
    assert!(!shown(&mut s), "a mark draws nothing");
    assert_eq!(
        basic(&mut s, "SYS \"Wimp_CommandWindow\",0"),
        Outcome::Waiting(Wait::Input { until: None }),
        "a marked window prompts"
    );
    s.type_keys(b"\r");
    assert_eq!(s.run(TURN), Outcome::Ended(Ended::Exit { code: 0 }));
    swi(&mut s, wimp::COMMAND_WINDOW, &[TITLE]).expect("opened");
    s.kernel.os().write_text(b"used").expect("written");
    swi(&mut s, wimp::COMMAND_WINDOW, &[u32::MAX]).expect("closed without its prompt");
    assert_eq!(title(&mut s).map(|(_, own)| own), Some(Vec::new()));
    assert!(!shown(&mut s), "out of sight again");
}

#[test]
fn a_started_program_ends_holding_a_used_window_until_a_key_and_its_end_is_kept() {
    let mut s = wimp_session();
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Wimp's desktop");
    (desktop.command_window)(&mut os, true).expect("given one");
    assert_eq!(
        title(&mut s).map(|(_, own)| own),
        Some(Vec::new()),
        "titled by its line"
    );
    assert!(!shown(&mut s));
    assert_eq!(
        basic(&mut s, "PRINT \"done\""),
        Outcome::Waiting(Wait::Input { until: None }),
        "held at its end"
    );
    s.type_keys(b" ");
    assert_eq!(
        s.run(TURN),
        Outcome::Ended(Ended::Exit { code: 0 }),
        "the program's own end"
    );
    assert!(!shown(&mut s), "out of sight once answered");

    let mut s = wimp_session();
    let mut os = s.kernel.os();
    (desktop.command_window)(&mut os, true).expect("given one");
    assert_eq!(
        basic(&mut s, "X%=1"),
        Outcome::Ended(Ended::Exit { code: 0 }),
        "a program that wrote nothing ends at once"
    );
}

#[test]
fn a_task_closes_its_window_unseen_and_closing_down_gives_one_again_untitled() {
    let mut s = wimp_session();
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Wimp's desktop");
    (desktop.command_window)(&mut os, true).expect("given one");
    s.kernel.os().write_text(b"before").expect("written");
    assert!(shown(&mut s));
    let task = initialise(&mut s, "Task", Some(&[]));
    assert!(!shown(&mut s), "the desktop's screen");
    swi(&mut s, wimp::COMMAND_WINDOW, &[1]).expect("none to mark");
    let mut close = Regs::default();
    let closed = s.kernel.os().perform(X | wimp::COMMAND_WINDOW, &mut close);
    assert!(
        closed.is_ok(),
        "closed unseen, so none to prompt: {closed:?}"
    );

    s.kernel
        .os()
        .write_terminated(TITLE, b"Own", 0, 16)
        .expect("the title");
    swi(&mut s, wimp::COMMAND_WINDOW, &[TITLE]).expect("opened by the task");
    assert!(!shown(&mut s));
    s.kernel.os().write_text(b"its own").expect("written");
    assert!(shown(&mut s), "its box shown while it is open");
    swi(&mut s, wimp::COMMAND_WINDOW, &[u32::MAX]).expect("closed");
    assert!(!shown(&mut s), "the desktop's again");

    let (closed, _) = title(&mut s).expect("its own, closed");
    swi(&mut s, wimp::CLOSE_DOWN, &[task, TASK]).expect("closed down");
    let (given, own) = title(&mut s).expect("one again");
    assert!(given != closed && own.is_empty(), "one again, untitled");
    assert!(!shown(&mut s), "out of sight until written to");
    s.kernel.os().write_text(b"after").expect("written");
    assert!(shown(&mut s));
}

#[test]
fn a_started_program_has_the_desktop_s_mode_and_the_box_until_its_task_s_first_poll() {
    let mut s = started();
    assert_eq!(mode(&mut s), [5, 639, 479], "the desktop's from its start");
    assert_eq!(text_window(&mut s), BOX);
    initialise(&mut s, "Task", Some(&[]));
    assert_eq!(mode(&mut s), [5, 639, 479], "the same mode as a task");
    assert_eq!(text_window(&mut s), BOX, "nothing written, the box kept");
    let _ = poll(&mut s, 0);
    assert_eq!(
        text_window(&mut s),
        WHOLE,
        "the whole screen from its first poll"
    );
    s.kernel
        .os()
        .write_text(&[28, 5, 20, 30, 5])
        .expect("a window of its own");
    let _ = poll(&mut s, 0);
    assert_eq!(text_window(&mut s), [5, 20, 30, 5], "kept across its next");
}

#[test]
fn a_program_that_wrote_has_the_whole_screen_as_a_task_and_the_box_again_once_closed_down() {
    let mut s = started();
    s.kernel.os().write_text(b"A").expect("written");
    let task = initialise(&mut s, "Task", Some(&[]));
    assert_eq!(text_window(&mut s), WHOLE);
    assert_eq!(cursor(&mut s), (0, 0));
    s.kernel.os().write_text(b"B").expect("written");
    swi(&mut s, wimp::CLOSE_DOWN, &[task, TASK]).expect("closed down");
    assert_eq!(text_window(&mut s), BOX, "a command window again");
    assert_eq!(cursor(&mut s), (0, 0), "its cursor home");
}
