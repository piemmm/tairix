//! Each context's screen: its own mode, palette and memory, ColourTrans
//! matching against the screen of the context current, and an ended
//! context's screen given back.

mod common;

use common::{call, drivers, launched, rma_used, vdu};
use tairix_riscos_arm::psr;
use tairix_riscos_filing::session::Session;
use tairix_riscos_kernel::memory::{FREE_POOL, SCREEN};
use tairix_riscos_kernel::swi::colour_trans as ct;
use tairix_riscos_kernel::swi::os::{
    BYTE, CHANGE_DYNAMIC_AREA, CHECK_MODE_VALID, DYNAMIC_AREA, READ_DYNAMIC_AREA,
    READ_VDU_VARIABLES,
};

/// The screen mode, as `OS_Byte` 135 reads it.
fn mode(session: &mut Session) -> u32 {
    call(session, BYTE, &[135]).expect("read").r[2]
}

/// Where the current context's screen area is.
fn screen_base(session: &mut Session) -> u32 {
    call(session, READ_DYNAMIC_AREA, &[SCREEN])
        .expect("a screen area")
        .r[0]
}

fn colour_number(session: &mut Session, colour: u32) -> u32 {
    call(session, ct::RETURN_COLOUR_NUMBER, &[colour])
        .expect("matched")
        .r[0]
}

/// Where the current context's screen area is, and its bytes.
fn screen_area(session: &mut Session) -> (u32, u32) {
    let regs = call(session, READ_DYNAMIC_AREA, &[SCREEN]).expect("a screen area");
    (regs.r[0], regs.r[1])
}

/// The bytes of the desktop's screen: its work area at 32 bits a pixel.
fn desktop_bytes(session: &mut Session) -> u32 {
    let desktop = session.kernel.os().desktop_screen();
    desktop.width * desktop.height * 4
}

#[test]
fn a_wimp_task_s_screen_is_the_desktop_s_and_a_mode_its_own_could_hold_is_valid() {
    let mut session = drivers(b"");
    session
        .kernel
        .os()
        .show_desktop()
        .expect("the desktop's mode");
    let (_, held) = screen_area(&mut session);
    assert_eq!(
        held,
        desktop_bytes(&mut session),
        "the virtual screen's memory"
    );
    // Recorded on RISC OS 5 with a smaller screen than its largest mode.
    let checked = call(&mut session, CHECK_MODE_VALID, &[13]).expect("checked");
    assert_eq!(checked.r[0], 13, "valid as it is");
    assert!(!checked.flag(psr::C));
}

/// The bytes of screen memory the current context's program is told it has.
fn told(session: &mut Session) -> [u32; 3] {
    const LIST: u32 = 0x9000;
    /// `TotalScreenSize`.
    const TOTAL: u32 = 150;
    let read = screen_area(session).1;
    let info = call(session, DYNAMIC_AREA, &[2, SCREEN]).expect("read").r[2];
    common::write_words(session, LIST, &[TOTAL, u32::MAX]);
    call(session, READ_VDU_VARIABLES, &[LIST, LIST + 16]).expect("read");
    [read, info, common::read_words(session, LIST + 16, 1)[0]]
}

/// A program that takes the screen for its own asks for the memory it wants
/// while it still shows the desktop, whose memory is not its to change: it is
/// told it has it, and has it once its screen is its own.
#[test]
fn screen_memory_asked_for_on_the_desktop_is_the_program_s_own_screen_s() {
    const WANTED: u32 = 160 * 1024;
    let mut session = drivers(b"");
    session.kernel.os().show_desktop().expect("shown");
    let (desktop, bytes) = screen_area(&mut session);
    let moved = call(
        &mut session,
        CHANGE_DYNAMIC_AREA,
        &[SCREEN, WANTED.wrapping_sub(bytes)],
    )
    .expect("moved");
    assert_eq!(moved.r[1], bytes - WANTED, "all it asked");
    assert_eq!(told(&mut session), [WANTED; 3]);
    let (base, held) = session.kernel.os().area_extent(SCREEN).expect("held");
    assert_eq!((base, held), (desktop, bytes), "the desktop's as it was");
    // Mode 13's eighty kibibytes twice over.
    vdu(&mut session, &[22, 13]).expect("its own");
    assert_eq!(told(&mut session), [WANTED; 3]);
    assert_eq!(
        session.kernel.os().area_extent(SCREEN).expect("held").1,
        WANTED
    );
    for bank in [2, 1] {
        let shown = call(&mut session, BYTE, &[113, bank]).expect("asked");
        assert!(!shown.flag(psr::C), "bank {bank}");
    }
    session.kernel.os().show_desktop().expect("shown again");
    assert_eq!(screen_area(&mut session).1, bytes, "nothing asked since");
}

#[test]
fn a_request_past_what_a_screen_may_have_moves_what_it_can_and_says_so() {
    let mut session = drivers(b"");
    session.kernel.os().show_desktop().expect("shown");
    let ask = |session: &mut Session, change: i32| {
        let refused = call(
            session,
            CHANGE_DYNAMIC_AREA,
            &[SCREEN, change.cast_unsigned()],
        )
        .expect_err("not all of it");
        assert_eq!(common::error_number(session, refused), 0x1C1);
        screen_area(session).1
    };
    let least = 80 * 1024;
    assert_eq!(ask(&mut session, i32::MIN), least, "mode 12's screen");
    let most = session.kernel.os().layout().screen.most();
    assert_eq!(ask(&mut session, i32::MAX), most, "a screen's place");
    // A page at a time, as an area moves.
    let moved = call(&mut session, CHANGE_DYNAMIC_AREA, &[SCREEN, u32::MAX]);
    assert_eq!(moved.expect("moved").r[1], 4096);
    assert_eq!(screen_area(&mut session).1, most - 4096);
}

/// A desktop larger than the guest's memory holds is refused, and the
/// context keeps a screen of its own in the mode it had, as one its task has
/// gone from is given again.
#[test]
fn a_desktop_the_memory_cannot_hold_leaves_the_context_its_own_screen() {
    let mut session = drivers(b"");
    let configured = mode(&mut session);
    let (place, own) = screen_area(&mut session);
    let huge = tairix_riscos_kernel::desktop::DesktopScreen {
        width: 8192,
        height: 8192,
        ..session.kernel.os().desktop_screen()
    };
    session.kernel.os().set_desktop_screen(huge);
    assert!(session.kernel.os().show_desktop().is_err(), "refused");
    assert_eq!(mode(&mut session), configured, "its own mode");
    assert_eq!(screen_area(&mut session), (place, own), "its own memory");
    vdu(&mut session, b"A").expect("written");
}

#[test]
fn each_context_has_a_screen_of_its_own_at_the_one_place_screens_lie() {
    let mut session = drivers(b"");
    let configured = mode(&mut session);
    vdu(&mut session, &[22, 1, b'A']).expect("mode 1");
    let first = session.kernel.os().context();
    let base = screen_base(&mut session);
    common::write_words(&mut session, base, &[0x1111_1111]);
    let second = launched(&mut session);
    assert_eq!(
        mode(&mut session),
        configured,
        "a new screen in the configured mode"
    );
    assert_eq!(screen_base(&mut session), base, "at the same place");
    assert_ne!(
        session.kernel.os().read_word(base),
        Ok(0x1111_1111),
        "its own memory"
    );
    vdu(&mut session, &[22, 9]).expect("mode 9");
    common::write_words(&mut session, base, &[0x2222_2222]);
    session.kernel.os().switch_context(first).expect("switched");
    assert_eq!(mode(&mut session), 1);
    assert_eq!(screen_base(&mut session), base);
    assert_eq!(
        session.kernel.os().read_word(base),
        Ok(0x1111_1111),
        "put back as it was left"
    );
    session
        .kernel
        .os()
        .switch_context(second)
        .expect("switched");
    assert_eq!(mode(&mut session), 9);
    assert_eq!(session.kernel.os().read_word(base), Ok(0x2222_2222));
}

#[test]
fn as_many_contexts_as_a_session_holds_each_have_a_screen() {
    let mut session = drivers(b"");
    let base = screen_base(&mut session);
    for _ in 0..8 {
        launched(&mut session);
        assert_eq!(screen_base(&mut session), base);
    }
}

#[test]
fn wimp_tasks_contexts_share_the_desktop_s_screen_which_the_last_to_go_gives_back() {
    let mut session = drivers(b"");
    let first = session.kernel.os().context();
    session.kernel.os().show_desktop().expect("shown");
    let (desktop, bytes) = screen_area(&mut session);
    assert_eq!(bytes, desktop_bytes(&mut session));
    common::write_words(&mut session, desktop, &[0x3333_3333]);
    let second = launched(&mut session);
    session.kernel.os().show_desktop().expect("shown");
    assert_eq!(
        screen_area(&mut session),
        (desktop, bytes),
        "the same memory"
    );
    assert_eq!(session.kernel.os().read_word(desktop), Ok(0x3333_3333));
    session.kernel.os().end_context(first).expect("ended");
    assert_eq!(
        screen_area(&mut session),
        (desktop, bytes),
        "kept for the first"
    );
    let free = free_pool(&mut session);
    vdu(&mut session, &[22, 12]).expect("mode 12, its own");
    assert_ne!(screen_base(&mut session), desktop, "a screen of its own");
    let own = screen_area(&mut session).1;
    assert_eq!(
        free_pool(&mut session),
        free + bytes - own,
        "the desktop's given back as the last task's context left it"
    );
    assert!(session.kernel.os().switch_context(second).is_err());
}

#[test]
fn colourtrans_matches_against_the_current_context_s_screen() {
    let green = 0x00FF_0000;
    let mut session = drivers(b"");
    vdu(&mut session, &[22, 12]).expect("mode 12");
    vdu(&mut session, &[19, 9, 16, 0, 0xFF, 0]).expect("colour 9 green");
    vdu(&mut session, &[19, 2, 16, 0, 0, 0]).expect("colour 2 black");
    assert_eq!(colour_number(&mut session, green), 9);
    let first = session.kernel.os().context();
    let second = launched(&mut session);
    vdu(&mut session, &[22, 12]).expect("mode 12");
    assert_eq!(colour_number(&mut session, green), 2, "its own palette's");
    session.kernel.os().switch_context(first).expect("switched");
    assert_eq!(colour_number(&mut session, green), 9);
    session
        .kernel
        .os()
        .switch_context(second)
        .expect("switched");
    assert_eq!(colour_number(&mut session, green), 2);
}

/// The free pool's bytes.
fn free_pool(session: &mut Session) -> u32 {
    call(session, READ_DYNAMIC_AREA, &[FREE_POOL])
        .expect("the free pool")
        .r[1]
}

#[test]
fn an_ended_context_s_screen_slot_and_copies_are_given_back() {
    let mut session = drivers(b"");
    let first = session.kernel.os().context();
    let first_base = screen_base(&mut session);
    let used = rma_used(&mut session);
    let free = free_pool(&mut session);
    let second = launched(&mut session);
    assert!(rma_used(&mut session) > used, "its mode selector's copies");
    assert!(
        free_pool(&mut session) < free,
        "its screen's and slot's pages"
    );
    session.kernel.os().end_context(first).expect("ended");
    assert_eq!(rma_used(&mut session), used, "the copies given back");
    assert_eq!(free_pool(&mut session), free, "the pages given back");
    assert_eq!(screen_base(&mut session), first_base);
    assert!(session.kernel.os().switch_context(second).is_err());
}

/// Where the current context's drivers write: `ScreenStart`, and the bytes
/// the screen of its mode takes.
fn drawn_at(session: &mut Session) -> (u32, u32) {
    const ASKED: u32 = 0xA300;
    session
        .kernel
        .os()
        .write_words(ASKED, &[148, 7, u32::MAX])
        .expect("the list");
    call(session, READ_VDU_VARIABLES, &[ASKED, ASKED + 64]).expect("read");
    let mut read = [0u32; 2];
    session
        .kernel
        .os()
        .read_words(ASKED + 64, &mut read)
        .expect("the values");
    (read[0], read[1])
}

/// The desktop given `width` and `height` pixels.
fn desktop_of(session: &mut Session, width: u32, height: u32) {
    let screen = tairix_riscos_kernel::desktop::DesktopScreen {
        width,
        height,
        ..session.kernel.os().desktop_screen()
    };
    session.kernel.os().set_desktop_screen(screen);
}

/// Whether the current context's drivers write within its screen area, and
/// the area holds the whole of its mode's screen.
fn drawn_within_its_area(session: &mut Session) -> bool {
    let (start, bytes) = drawn_at(session);
    let (base, size) = screen_area(session);
    start.wrapping_sub(base) < size && start - base + bytes <= size
}

/// A desktop made larger is held again on memory made larger, wherever
/// that lies: every context sharing it draws there when it next runs.
#[test]
fn a_desktop_screen_one_context_makes_again_is_where_every_other_draws() {
    let mut session = drivers(b"");
    desktop_of(&mut session, 640, 480);
    let first = session.kernel.os().context();
    session.kernel.os().show_desktop().expect("shown");
    let second = launched(&mut session);
    session.kernel.os().show_desktop().expect("shown");
    let (small, _) = screen_area(&mut session);
    // An area past it, so it cannot grow where it lies.
    call(
        &mut session,
        DYNAMIC_AREA,
        &[0, u32::MAX, 0, u32::MAX, 0, 0x1000, 0, 0, 0],
    )
    .expect("an area past it");
    desktop_of(&mut session, 1600, 1200);
    session
        .kernel
        .os()
        .show_desktop()
        .expect("held again larger");
    assert_ne!(screen_area(&mut session).0, small, "made again elsewhere");
    session.kernel.os().switch_context(first).expect("switched");
    assert!(
        drawn_within_its_area(&mut session),
        "the first draws there too"
    );
    vdu(&mut session, b"A").expect("written");
    let _ = second;
}

/// A context that shrinks the desktop's screen to its own mode leaves what
/// another context sharing it needs.
#[test]
fn a_desktop_screen_is_never_shrunk_below_what_a_context_sharing_it_needs() {
    let mut session = drivers(b"");
    desktop_of(&mut session, 1600, 1200);
    let first = session.kernel.os().context();
    session.kernel.os().show_desktop().expect("shown");
    launched(&mut session);
    session.kernel.os().show_desktop().expect("shown");
    desktop_of(&mut session, 640, 480);
    session
        .kernel
        .os()
        .show_desktop()
        .expect("the smaller desktop");
    session.kernel.os().switch_context(first).expect("switched");
    assert!(
        drawn_within_its_area(&mut session),
        "the first's larger desktop still held"
    );
}

/// A desktop too large to hold again leaves the memory every context
/// sharing it draws on as it was.
#[test]
fn a_desktop_screen_that_cannot_be_made_larger_stays_as_it_was() {
    let mut session = drivers(b"");
    desktop_of(&mut session, 640, 480);
    let first = session.kernel.os().context();
    session.kernel.os().show_desktop().expect("shown");
    launched(&mut session);
    session.kernel.os().show_desktop().expect("shown");
    let held = screen_area(&mut session);
    desktop_of(&mut session, 8192, 8192);
    assert!(session.kernel.os().show_desktop().is_err(), "refused");
    assert_eq!(screen_area(&mut session), held, "its memory as it was");
    assert!(drawn_within_its_area(&mut session));
    session.kernel.os().switch_context(first).expect("switched");
    assert_eq!(screen_area(&mut session), held, "and the first's");
    assert!(drawn_within_its_area(&mut session));
    vdu(&mut session, b"A").expect("written");
}

/// A mode of its own a context sharing the desktop's screen has no memory
/// for leaves it drawing on the desktop's, as it was.
#[test]
fn a_mode_of_its_own_with_no_memory_for_its_screen_leaves_the_desktop_s() {
    let mut session = drivers(b"");
    session.kernel.os().show_desktop().expect("shown");
    launched(&mut session);
    session.kernel.os().show_desktop().expect("shown");
    let held = screen_area(&mut session);
    // Mode 28's 300 KiB of screen more than is left.
    let left = 0x1_0000;
    let taken = free_pool(&mut session) - left;
    call(
        &mut session,
        DYNAMIC_AREA,
        &[0, u32::MAX, taken, u32::MAX, 0, taken, 0, 0, 0],
    )
    .expect("the free memory taken");
    assert!(vdu(&mut session, &[22, 28]).is_err(), "refused");
    assert_eq!(screen_area(&mut session), held, "the desktop's still");
    assert!(drawn_within_its_area(&mut session));
    vdu(&mut session, b"A").expect("written");
}
