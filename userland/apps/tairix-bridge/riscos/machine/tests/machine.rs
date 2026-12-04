//! Machine mode end to end: 26-bit programs in an Archimedes's layout
//! driving its chips from supervisor mode, what they change shown from the
//! next frame and what tier 1 does not model stopping them by name; and a
//! session outside machine mode stopping a program that reaches for them.

mod common;

use common::{
    archimedes, call, run, screen_base, setup, vdu, AWAIT_FRAME, ENTER_OS, EXIT, RESULTS, USER_MODE,
};
use tairix_riscos_arm::cpu::Unmodelled;
use tairix_riscos_arm::mmu::PAGE_SIZE;
use tairix_riscos_filing::session::{shared_session, Session};
use tairix_riscos_kernel::error::exception::DATA_ABORT;
use tairix_riscos_kernel::machine::Machine;
use tairix_riscos_kernel::os::{Ended, Outcome};
use tairix_riscos_kernel::swi::os::{BYTE, READ_VDU_VARIABLES, WORD};
use tairix_riscos_machine::boundary::{Kind, Refusal, Why};

/// Where a test asks the VDU drivers its questions.
const QUESTIONS: u32 = 0xA000;
/// VIDC1, written.
const VIDC: u32 = 0x0340_0000;
/// MEMC's `Vinit` and `Cinit`, as A19 to A17 select them.
const VINIT: u32 = 0;
const CINIT: u32 = 3;
/// Physically mapped RAM.
const PHYSICAL: u32 = 0x0200_0000;
/// Mode 12's line: 640 pixels at four bits each.
const LINE: u32 = 320;

/// VIDC1's word setting palette register `register` to `colour`.
const fn palette(register: u32, colour: u32) -> u32 {
    (register << 26) | colour
}

/// The lines a host's store at screen offset `stored` damages, MEMC showing
/// the frame from offset `init`: its page's, which a host store reports
/// whole, from `init` on where `init` lies inside it.
fn page_lines(stored: u32, init: u32) -> (u32, u32) {
    let page = stored - stored % PAGE_SIZE;
    let first = page.max(init) - init;
    (first / LINE, (page + PAGE_SIZE - 1 - init) / LINE)
}

/// Word `n` of what the program wrote at [`RESULTS`].
fn result(session: &mut Session, n: u32) -> u32 {
    session
        .kernel
        .os()
        .read_word(RESULTS + 4 * n)
        .expect("its results")
}

/// The refusal a stop at `address` comes to.
fn refused(session: &mut Session, address: u32, write: bool, machine: bool) -> Refusal {
    tairix_riscos_machine::refusal(&mut session.kernel.os(), address, write, machine)
        .unwrap_or_else(|| panic!("a refusal at &{address:X}"))
}

/// Where the screen shown starts, as `OS_ReadVduVariables` gives it.
fn display_start(session: &mut Session) -> u32 {
    session
        .kernel
        .os()
        .write_words(QUESTIONS, &[149, u32::MAX])
        .expect("asked");
    call(session, READ_VDU_VARIABLES, &[QUESTIONS, QUESTIONS + 8]);
    session
        .kernel
        .os()
        .read_word(QUESTIONS + 8)
        .expect("its answer")
}

/// `bytes` stored at `at`.
fn store(session: &mut Session, at: u32, bytes: &[u8]) {
    session.kernel.os().write_bytes(at, bytes).expect("stored");
}

/// The runs of lines the frame shown has been stored into since last asked.
fn damaged(session: &mut Session) -> Vec<(u32, u32)> {
    let mut runs = Vec::new();
    tairix_riscos_machine::display::damage(&mut session.kernel.os(), &mut |first, last| {
        runs.push((first, last));
    });
    runs
}

/// The MEMC address that writes `register`'s DMA address `value`.
const fn memc(register: u32, value: u32) -> u32 {
    0x0360_0000 + (register << 17) + ((value / 16) << 2)
}

/// A program that stores R0 at R1 in supervisor mode, then waits for the
/// frame.
fn store_then_frame() -> Vec<u32> {
    let mut code = vec![ENTER_OS, 0xE581_0000]; // STR R0, [R1]
    code.extend(USER_MODE);
    code.extend(AWAIT_FRAME);
    code.push(EXIT);
    code
}

/// The colours of line `row` of the frame shown.
fn shown(session: &mut Session, row: u32) -> Vec<u32> {
    let mut line = Vec::new();
    tairix_riscos_machine::display::line(&mut session.kernel.os(), row, &mut line).expect("read");
    line
}

#[test]
fn a_colour_a_program_writes_to_vidc1_shows_from_the_next_frame() {
    let mut session = archimedes();
    let read_colour_1 = [
        0xE3A0_0001, // MOV R0, #1
        0xE3A0_1010, // MOV R1, #16
        0xEF00_002F, // SWI OS_ReadPalette
    ];
    let mut code = vec![ENTER_OS, 0xE580_1000]; // STR R1, [R0]
    code.extend(USER_MODE);
    code.extend(read_colour_1);
    code.push(0xE58C_2000); // STR R2, [R12]
    code.extend(AWAIT_FRAME);
    code.extend(read_colour_1);
    code.extend([0xE58C_2004, EXIT]); // STR R2, [R12, #4]
    assert_eq!(
        run(&mut session, &code, &[VIDC, palette(1, 0x0F0)]),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    // OS_ReadPalette's low byte is the colour's type.
    let colour = |word: u32| word & !0xFF;
    assert_eq!(
        colour(result(&mut session, 0)),
        0x0000_FF00,
        "red until the frame"
    );
    assert_eq!(
        colour(result(&mut session, 1)),
        0x00FF_0000,
        "green from it"
    );
}

#[test]
fn a_colour_changed_twice_in_one_frame_stops_the_program_at_the_second_change() {
    let mut session = archimedes();
    let code = [
        ENTER_OS,
        0xE580_1000, // STR R1, [R0]
        0xE580_2000, // STR R2, [R0]
        EXIT,
    ];
    assert_eq!(
        run(
            &mut session,
            &code,
            &[VIDC, palette(1, 0x0F0), palette(1, 0xF00)]
        ),
        Outcome::Unmodelled(Unmodelled::Access {
            address: VIDC,
            write: true
        })
    );
    let refusal = refused(&mut session, VIDC, true, true);
    assert_eq!(
        (refusal.register.kind, refusal.register.number, refusal.why),
        (Kind::Palette, 1, Why::RasterEffect)
    );
    assert!(
        refusal
            .to_string()
            .starts_with("it wrote palette register 1 of VIDC1 at &3400000, changing it twice"),
        "{refusal}"
    );
}

#[test]
fn a_register_tier_1_does_not_model_stops_the_program_naming_its_tier() {
    let mut session = archimedes();
    let code = [ENTER_OS, 0xE5D0_1000, EXIT]; // LDRB R1, [R0]
    let status = 0x0320_0010;
    assert_eq!(
        run(&mut session, &code, &[status]),
        Outcome::Unmodelled(Unmodelled::Access {
            address: status,
            write: false
        })
    );
    let refusal = refused(&mut session, status, false, true);
    assert_eq!(
        (refusal.register.kind, refusal.why),
        (Kind::IocStatus, Why::NotModelled)
    );
    assert!(
        refusal
            .to_string()
            .ends_with("which tier 2 of machine mode models"),
        "{refusal}"
    );
}

#[test]
fn a_write_to_the_processor_vectors_stops_the_program_and_a_read_is_memory() {
    let mut session = archimedes();
    let code = [
        ENTER_OS,
        0xE590_1000, // LDR R1, [R0]
        0xE58C_1000, // STR R1, [R12]
        0xE580_1000, // STR R1, [R0]
        EXIT,
    ];
    let fiq = 0x1C;
    assert_eq!(
        run(&mut session, &code, &[fiq]),
        Outcome::Unmodelled(Unmodelled::Access {
            address: fiq,
            write: true
        })
    );
    let vector = session.kernel.os().read_word(fiq).expect("the vector");
    assert_eq!(result(&mut session, 0), vector, "read as memory");
    assert_eq!(
        refused(&mut session, fiq, true, true).register.kind,
        Kind::Vectors
    );
}

#[test]
fn physically_mapped_ram_reads_the_screen_s_frames_and_stops_at_a_frame_nothing_holds() {
    let mut session = archimedes();
    assert!(
        session.kernel.memory().free_pages() > 0,
        "a frame left free"
    );
    let base = screen_base(&mut session);
    store(&mut session, base, &0x1234_5678u32.to_le_bytes());
    let unheld = PHYSICAL + (Machine::Archimedes.ram_pages() - 1) * PAGE_SIZE;
    let code = [
        ENTER_OS,
        0xE590_2000, // LDR R2, [R0]
        0xE58C_2000, // STR R2, [R12]
        0xE591_3000, // LDR R3, [R1]
        EXIT,
    ];
    assert_eq!(
        run(&mut session, &code, &[PHYSICAL, unheld]),
        Outcome::Unmodelled(Unmodelled::Access {
            address: unheld,
            write: false
        })
    );
    assert_eq!(
        result(&mut session, 0),
        0x1234_5678,
        "frame zero, the screen's first"
    );
    let refusal = refused(&mut session, unheld, false, true);
    assert_eq!(
        (refusal.register.kind, refusal.why),
        (Kind::PhysicalRam, Why::NotModelled)
    );
}

#[test]
fn vinit_written_starts_the_next_frame_where_it_points_and_damages_it_whole() {
    let mut session = archimedes();
    let base = screen_base(&mut session);
    let line_10 = display_start(&mut session) + 10 * LINE;
    store(&mut session, line_10, &[0x11; LINE as usize]);
    assert_eq!(shown(&mut session, 0), [0; 640], "black");
    damaged(&mut session);
    assert_eq!(
        run(
            &mut session,
            &store_then_frame(),
            &[0, memc(VINIT, line_10 - base)]
        ),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    let top = shown(&mut session, 0);
    assert_eq!(top.len(), 640);
    assert!(
        top.iter().all(|&colour| colour == 0xFF_0000),
        "line 10's red at the top"
    );
    assert_eq!(damaged(&mut session), [(0, 255)], "a new latch, every line");
    store(&mut session, line_10, &[0x22; 4]);
    let init = line_10 - base;
    assert_eq!(
        damaged(&mut session),
        [page_lines(init, init)],
        "line 10, shown at the top"
    );
}

#[test]
fn a_store_into_the_frame_damages_the_lines_it_shows_on() {
    let mut session = archimedes();
    damaged(&mut session);
    assert_eq!(damaged(&mut session), [], "taken once");
    let base = screen_base(&mut session);
    let start = display_start(&mut session);
    let line_20 = start + 20 * LINE;
    store(&mut session, line_20, &[0x11; 8]);
    assert_eq!(
        damaged(&mut session),
        [page_lines(line_20 - base, start - base)]
    );
}

#[test]
fn the_screen_is_shown_in_vidc1_s_four_bits_a_channel_and_its_border_colour() {
    let mut session = archimedes();
    vdu(
        &mut session,
        &[19, 1, 16, 0x12, 0x34, 0x56, 19, 0, 24, 0x9A, 0xBC, 0xDE],
    );
    let start = display_start(&mut session);
    store(&mut session, start, &[0x11; 4]);
    assert_eq!(&shown(&mut session, 0)[..8], [0x11_3355; 8]);
    let view = tairix_riscos_machine::display::view(&mut session.kernel.os()).expect("a screen");
    assert_eq!(view.border, 0x99_BBDD);
}

#[test]
fn the_pointer_is_cinit_s_data_once_a_program_points_it_there() {
    let mut session = archimedes();
    let shape = QUESTIONS + 0x100;
    let mut block = [0u8; 10];
    block[..6].copy_from_slice(&[0, 1, 2, 2, 0, 0]);
    block[6..].copy_from_slice(&shape.to_le_bytes());
    store(&mut session, QUESTIONS, &block);
    store(&mut session, shape, &[0xFF; 4]);
    call(&mut session, WORD, &[21, QUESTIONS]);
    call(&mut session, BYTE, &[106, 1]);
    let mut pixels = Vec::new();
    let pointer = |session: &mut Session, pixels: &mut Vec<u8>| {
        tairix_riscos_machine::display::pointer(&mut session.kernel.os(), pixels)
            .expect("read")
            .expect("shown")
    };
    let drawn = pointer(&mut session, &mut pixels);
    assert_eq!((drawn.width, drawn.height), (8, 2), "the drivers' shape");
    assert!(pixels.iter().all(|&pixel| pixel == 3));

    let base = screen_base(&mut session);
    let cursor = base + 0x1000;
    store(
        &mut session,
        cursor,
        &[0b00_01_10_11, 0, 0, 0, 0, 0, 0, 0x40],
    );
    assert_eq!(
        run(
            &mut session,
            &store_then_frame(),
            &[0, memc(CINIT, cursor - base)]
        ),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    let shown = pointer(&mut session, &mut pixels);
    assert_eq!(
        (shown.width, shown.height),
        (32, 2),
        "VIDC1's 32 pixels across"
    );
    assert_eq!(
        &pixels[..4],
        [3, 2, 1, 0],
        "the first pixel in bits 0 and 1"
    );
    assert_eq!(pixels[31], 1, "the last in bits 6 and 7 of byte 7");
}

#[test]
fn user_mode_reaching_for_the_chips_aborts_as_memc_answers_it() {
    let mut session = archimedes();
    let code = [0xE580_1000, EXIT]; // STR R1, [R0]
    let outcome = run(&mut session, &code, &[VIDC, 0]);
    assert!(
        matches!(
            outcome,
            Outcome::Ended(Ended::Error {
                number: DATA_ABORT,
                ..
            })
        ),
        "{outcome:?}"
    );
}

#[test]
fn outside_machine_mode_a_program_reaching_for_the_chips_stops_with_the_reason() {
    let absent = tairix_riscos_machine::chips(None).expect("room for their absence");
    let mut session = shared_session(&setup(), absent);
    let memc = 0x0364_0000;
    let code = [ENTER_OS, 0xE580_1000, EXIT]; // STR R1, [R0]
    assert_eq!(
        run(&mut session, &code, &[memc, 0]),
        Outcome::Unmodelled(Unmodelled::Access {
            address: memc,
            write: true
        })
    );
    let refusal = refused(&mut session, memc, true, false);
    assert_eq!(
        (refusal.register.kind, refusal.why),
        (Kind::Vend, Why::NotMachineMode)
    );
    assert!(
        refusal
            .to_string()
            .ends_with("which only machine mode models"),
        "{refusal}"
    );
}
