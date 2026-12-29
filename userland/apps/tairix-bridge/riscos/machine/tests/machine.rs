//! Machine mode end to end: 26-bit programs in an Archimedes's layout
//! driving its chips from supervisor mode, what they change shown from the
//! next frame and what tier 1 does not model stopping them by name; and a
//! session outside machine mode stopping a program that reaches for them
//! where the tables map nothing.

mod common;

use common::{
    archimedes, call, run, run_in, screen_base, screen_size, shared, show_from, unframed, vdu,
    AWAIT_FRAME, CODE, ENTER_OS, EXIT, MODES, QUESTIONS, RESULTS, USER_MODE,
};
use tairix_riscos_arm::cpu::Unmodelled;
use tairix_riscos_arm::mmu::{GRANULE_SIZE, PAGE_SIZE};
use tairix_riscos_filing::session::{application_slot_of, Session};
use tairix_riscos_kernel::error::exception::DATA_ABORT;
use tairix_riscos_kernel::machine::Machine;
use tairix_riscos_kernel::memory::layout::{APPLICATION, MEMC_SCREEN_MOST, SHARED};
use tairix_riscos_kernel::memory::{Bits, FREE_POOL};
use tairix_riscos_kernel::os::{Ended, Outcome};
use tairix_riscos_kernel::release::Era;
use tairix_riscos_kernel::swi::chunk::HOURGLASS;
use tairix_riscos_kernel::swi::os::{
    BYTE, CHANGE_DYNAMIC_AREA, MEMORY, READ_DYNAMIC_AREA, READ_PALETTE, READ_VDU_VARIABLES,
    SCREEN_MODE, WORD,
};
use tairix_riscos_kernel::swi::WRITE_I;
use tairix_riscos_machine::boundary::{place, Kind, Refusal, Why};
use tairix_riscos_vdu::display::PointerView;
use tairix_vdu::palette::vidc1_channel;

/// VIDC1, written.
const VIDC: u32 = place::VIDC.start;
/// MEMC's `Vinit`, `Vstart`, `Vend` and `Cinit`, as A19 to A17 select them.
const VINIT: u32 = 0;
const VSTART: u32 = 1;
const VEND: u32 = 2;
const CINIT: u32 = 3;
/// Mode 12's line: 640 pixels at four bits each.
const LINE: u32 = 320;
/// `STR R1, [R0]` and `STR R2, [R0]`.
const STORE_R1: u32 = 0xE580_1000;
const STORE_R2: u32 = 0xE580_2000;
/// `SWI OS_Word`.
const WORD_SWI: u32 = 0xEF00_0000 | WORD;
/// `B .`: a program still running when its turn ends.
const SPIN: u32 = 0xEAFF_FFFE;

/// VIDC1's word setting the register in slot `slot` to `colour`.
const fn vidc_word(slot: u32, colour: u32) -> u32 {
    (slot << 26) | colour
}

/// The lines a host's store at screen offset `stored` damages, MEMC showing
/// the frame from offset `init`: those its granule shows on, from `init` on
/// where `init` lies inside it.
fn granule_lines(stored: u32, init: u32) -> (u32, u32) {
    let granule = stored - stored % GRANULE_SIZE;
    let first = granule.max(init) - init;
    (first / LINE, (granule + GRANULE_SIZE - 1 - init) / LINE)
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
fn refused(session: &mut Session, address: u32, write: bool) -> Refusal {
    tairix_riscos_machine::refusal(&mut session.kernel.os(), address, write)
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

/// A program that stores R0 at R1 and at each register after it up to
/// R`last` in supervisor mode, then waits for the frame.
fn stores_then_frame(last: u32) -> Vec<u32> {
    let mut code = vec![ENTER_OS];
    code.extend((1..=last).map(|n| 0xE580_0000 | (n << 16))); // STR R0, [Rn]
    code.extend(USER_MODE);
    code.extend(AWAIT_FRAME);
    code.push(EXIT);
    code
}

/// A program that waits for the frame.
fn a_frame() -> Vec<u32> {
    let mut code = AWAIT_FRAME.to_vec();
    code.push(EXIT);
    code
}

/// The colours of line `row` of the frame shown.
fn shown(session: &mut Session, row: u32) -> Vec<u32> {
    let mut line = Vec::new();
    tairix_riscos_machine::display::line(&mut session.kernel.os(), row, &mut line).expect("read");
    line
}

/// The pointer shown, its pixels in `pixels`.
fn pointer(session: &mut Session, pixels: &mut Vec<u8>) -> PointerView {
    tairix_riscos_machine::display::pointer(&mut session.kernel.os(), pixels)
        .expect("read")
        .expect("shown")
}

/// The drivers' pointer shape 1, eight pixels across and two down of colour
/// 3, defined and shown.
fn define_pointer(session: &mut Session) {
    let shape = QUESTIONS + 0x100;
    let mut block = [0u8; 10];
    block[..6].copy_from_slice(&[0, 1, 2, 2, 0, 0]);
    block[6..].copy_from_slice(&shape.to_le_bytes());
    store(session, QUESTIONS, &block);
    store(session, shape, &[0xFF; 4]);
    call(session, WORD, &[21, QUESTIONS]);
    call(session, BYTE, &[106, 1]);
}

#[test]
fn a_colour_a_program_writes_to_vidc1_shows_from_the_next_frame() {
    let mut session = archimedes();
    let read_colour_1 = [
        0xE3A0_0001, // MOV R0, #1
        0xE3A0_1010, // MOV R1, #16
        0xEF00_002F, // SWI OS_ReadPalette
    ];
    let mut code = vec![ENTER_OS, STORE_R1];
    code.extend(USER_MODE);
    code.extend(read_colour_1);
    code.push(0xE58C_2000); // STR R2, [R12]
    code.extend(AWAIT_FRAME);
    code.extend(read_colour_1);
    code.extend([0xE58C_2004, EXIT]); // STR R2, [R12, #4]
    assert_eq!(
        run(&mut session, &code, &[VIDC, vidc_word(1, 0x0F0)]),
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
    let code = [ENTER_OS, STORE_R1, STORE_R2, EXIT];
    assert_eq!(
        run(
            &mut session,
            &code,
            &[VIDC, vidc_word(1, 0x0F0), vidc_word(1, 0xF00)]
        ),
        Outcome::Unmodelled(Unmodelled::Access {
            address: VIDC,
            write: true
        })
    );
    let refusal = refused(&mut session, VIDC, true);
    assert_eq!(
        (
            refusal.register.kind(),
            refusal.register.number(),
            refusal.why
        ),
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
fn a_misaligned_store_stops_naming_the_register_its_word_reached() {
    let at = VIDC + 2;
    let horizontal_cycle: u32 = 32 << 26;
    let mut session = archimedes();
    let stopped = Outcome::Unmodelled(Unmodelled::Access {
        address: at,
        write: true,
    });
    assert_eq!(
        run(
            &mut session,
            &[ENTER_OS, STORE_R1, EXIT],
            &[at, horizontal_cycle]
        ),
        stopped
    );
    let refusal = refused(&mut session, at, true);
    assert_eq!(
        (
            refusal.register.kind(),
            refusal.register.number(),
            refusal.why,
            refusal.address
        ),
        (Kind::Timing, 0, Why::NotModelled, at),
        "the register its value names, at the address the program gave"
    );
    let mut session = archimedes();
    let twice = [ENTER_OS, STORE_R1, STORE_R2, EXIT];
    let colours = [at, vidc_word(1, 0x0F0), vidc_word(1, 0xF00)];
    assert_eq!(run(&mut session, &twice, &colours), stopped);
    let refusal = refused(&mut session, at, true);
    assert_eq!(
        (
            refusal.register.kind(),
            refusal.register.number(),
            refusal.why
        ),
        (Kind::Palette, 1, Why::RasterEffect)
    );
}

#[test]
fn a_register_tier_1_does_not_model_stops_the_program_naming_its_tier() {
    let mut session = archimedes();
    let code = [ENTER_OS, 0xE5D0_1000, EXIT]; // LDRB R1, [R0]
    let request = 0x0320_0014;
    assert_eq!(
        run(&mut session, &code, &[request]),
        Outcome::Unmodelled(Unmodelled::Access {
            address: request,
            write: false
        })
    );
    let refusal = refused(&mut session, request, false);
    assert_eq!(
        (refusal.register.kind(), refusal.why),
        (Kind::IocRequest, Why::NotModelled)
    );
    assert!(
        refusal
            .to_string()
            .ends_with("which tier 2 of machine mode models"),
        "{refusal}"
    );
}

/// What software looking for hardware finds: a network's interface not
/// there to answer, no I/O extension block, and nothing on the printer port
/// a joystick's adapter would drive.
#[test]
fn a_program_looking_for_hardware_the_machine_does_not_fit_finds_none() {
    let mut session = archimedes();
    let code = [
        ENTER_OS,
        0xE5C0_1000, // STRB R1, [R0]
        0xE5D0_3000, // LDRB R3, [R0]
        0xE58C_3000, // STR R3, [R12]
        0xE5C2_1010, // STRB R1, [R2, #&10]
        0xE5D2_3050, // LDRB R3, [R2, #&50]
        0xE58C_3004, // STR R3, [R12, #4]
        EXIT,
    ];
    assert_eq!(
        run(&mut session, &code, &[0x033A_0000, 0x82, 0x0325_0000]),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    assert_eq!(result(&mut session, 0), 0xFF, "no ADLC's status");
    assert_eq!(result(&mut session, 1), 0xFF, "not an IOEB's 5");
}

/// IOC's own registers.
const IOC: u32 = 0x0320_0000;

/// `LDRB R1, [R0, #offset]`, `STR R1, [R12], #4`.
const fn ioc_read(offset: u32) -> [u32; 2] {
    [0xE5D0_1000 | offset, 0xE48C_1004]
}

#[test]
fn irq_a_s_status_shows_the_interrupts_a_program_holds_and_none_it_has_taken() {
    const STATUS: u32 = 0x10;
    let mut session = archimedes();
    let mut code = vec![
        ENTER_OS,
        0xEF00_0014, // SWI OS_IntOff
    ];
    code.extend(ioc_read(STATUS));
    code.extend([
        0xE592_3000, // LDR R3, [R2]: until the test says
        0xE333_0000, // TEQ R3, #0
        0x0AFF_FFFC, // BEQ back to the LDR
    ]);
    code.extend(ioc_read(STATUS));
    code.push(0xEF00_0013); // SWI OS_IntOn
    code.extend(ioc_read(STATUS));
    code.push(EXIT);
    let told = RESULTS + 0x100;
    assert_eq!(
        run(&mut session, &code, &[IOC, 0, told]),
        Outcome::Budget,
        "waiting to be told"
    );
    session.pass_time(4);
    session.kernel.os().write_words(told, &[1]).expect("told");
    assert_eq!(session.run(1000), Outcome::Ended(Ended::Exit { code: 0 }));
    assert_eq!(result(&mut session, 0), 0xC0, "nothing waits");
    assert_eq!(result(&mut session, 1), 0xE8, "the clock's and the sync's");
    assert_eq!(result(&mut session, 2), 0xC0, "both taken");
}

/// Timer 1 counts the session's time, two thousand to the millisecond, for a
/// program that times itself by it, in machine mode and out of it.
#[test]
fn timer_1_measures_the_time_a_program_takes() {
    for (what, session) in [("machine mode", archimedes()), ("outside it", shared())] {
        let mut session = session;
        let code = [
            ENTER_OS,
            0xE3A0_10EA, // MOV R1, #&EA
            0xE5C0_1054, // STRB R1, [R0, #&54]: the latch's high byte
            0xE3A0_1060, // MOV R1, #&60
            0xE5C0_1050, // STRB R1, [R0, #&50]: and its low
            0xE5C0_1058, // STRB R1, [R0, #&58]: go
            0xE592_3000, // LDR R3, [R2]: until the test says
            0xE333_0000, // TEQ R3, #0
            0x0AFF_FFFC, // BEQ back to the LDR
            0xE5C0_105C, // STRB R1, [R0, #&5C]: latch
            0xE5D0_1050, // LDRB R1, [R0, #&50]
            0xE48C_1004, // STR R1, [R12], #4
            0xE5D0_1054, // LDRB R1, [R0, #&54]
            0xE48C_1004, // STR R1, [R12], #4
            EXIT,
        ];
        let told = RESULTS + 0x100;
        store(&mut session, told, &[0; 4]);
        assert_eq!(
            run(&mut session, &code, &[IOC, 0, told]),
            Outcome::Budget,
            "{what}: waiting to be told"
        );
        session.pass_time(2);
        session.kernel.os().write_words(told, &[1]).expect("told");
        assert_eq!(
            session.run(1 << 20),
            Outcome::Ended(Ended::Exit { code: 0 }),
            "{what}"
        );
        let count = result(&mut session, 0) | result(&mut session, 1) << 8;
        assert_eq!(count, 60_000 - 2 * 20_000, "{what}: two centiseconds gone");
    }
}

/// A program that waits on IOC's flyback pin alone, as one that knows
/// nothing of the vertical sync event does: held until a frame comes, once
/// for each.
#[test]
fn a_program_paces_itself_by_the_flyback_pin() {
    let mut session = archimedes();
    let code = [
        ENTER_OS,
        // Until low, then until high, then one more frame counted.
        0xE5D0_1000, // LDRB R1, [R0]
        0xE311_0080, // TST R1, #&80
        0x1AFF_FFFC, // BNE back to the LDRB
        0xE5D0_1000, // LDRB R1, [R0]
        0xE311_0080, // TST R1, #&80
        0x0AFF_FFFC, // BEQ back to the LDRB
        0xE282_2001, // ADD R2, R2, #1
        0xE58C_2000, // STR R2, [R12]
        0xEAFF_FFF6, // B back to the first LDRB
    ];
    store(&mut session, RESULTS, &[0; 4]);
    assert_eq!(run(&mut session, &code, &[IOC, 0, 0]), Outcome::Budget);
    let mut counted = result(&mut session, 0);
    for frame in 0..3 {
        assert_eq!(session.run(1 << 20), Outcome::Budget);
        assert_eq!(result(&mut session, 0), counted, "{frame}: none passed");
        session.pass_time(2);
        assert_eq!(session.run(1 << 20), Outcome::Budget);
        counted += 1;
        assert_eq!(result(&mut session, 0), counted, "{frame}: one passed");
    }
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
        refused(&mut session, fiq, true).register.kind(),
        Kind::Vectors
    );
}

/// A 26-bit program's User mode writes zero page past the vectors, as
/// RISC OS 3.1 let the programs written for it, in machine mode and out.
#[test]
fn a_26bit_program_s_user_mode_writes_zero_page_past_the_vectors() {
    let code = [
        0xE3A0_1003, // MOV R1, #3
        0xE5C0_1000, // STRB R1, [R0]
        0xE5D0_2000, // LDRB R2, [R0]
        0xE58C_2000, // STR R2, [R12]
        EXIT,
    ];
    for mut session in [archimedes(), shared()] {
        assert_eq!(
            run(&mut session, &code, &[0x9B2]),
            Outcome::Ended(Ended::Exit { code: 0 })
        );
        assert_eq!(result(&mut session, 0), 3);
    }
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
    let physical = place::PHYSICAL.start;
    let unheld = physical + (Machine::Archimedes.ram_pages() - 1) * PAGE_SIZE;
    let code = [
        ENTER_OS,
        0xE590_2000, // LDR R2, [R0]
        0xE58C_2000, // STR R2, [R12]
        0xE591_3000, // LDR R3, [R1]
        EXIT,
    ];
    assert_eq!(
        run(&mut session, &code, &[physical, unheld]),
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
    let refusal = refused(&mut session, unheld, false);
    assert_eq!(
        (refusal.register.kind(), refusal.why),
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
            &stores_then_frame(1),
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
        [granule_lines(init, init)],
        "line 10, shown at the top"
    );
}

#[test]
fn an_unaligned_display_start_shows_from_the_sixteen_bytes_it_lies_in() {
    let mut session = archimedes();
    let held = screen_size(&mut session);
    call(
        &mut session,
        CHANGE_DYNAMIC_AREA,
        &[2, MEMC_SCREEN_MOST - held],
    );
    let size = screen_size(&mut session);
    assert_eq!(
        size, MEMC_SCREEN_MOST,
        "the most a MEMC machine's screen has"
    );
    let base = screen_base(&mut session);
    let start = size - 8;
    store(&mut session, base + start - 8, &[0x11; 8]);
    store(&mut session, base + start, &[0x22; 8]);
    show_from(&mut session, start);
    assert_eq!(
        run(&mut session, &a_frame(), &[]),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    assert_eq!(
        &shown(&mut session, 0)[..32],
        [[0xFF_0000; 16], [0x00_FF00; 16]].concat(),
        "red from the sixteen bytes the start lies in, then green"
    );
    for row in 0..256 {
        assert_eq!(shown(&mut session, row).len(), 640, "row {row}");
    }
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
        [granule_lines(line_20 - base, start - base)]
    );
}

/// A real monitor shows a frame as its video DMA reads it: what a program
/// stores after that is the next one's, however long it draws for.
#[test]
fn the_picture_moves_as_a_frame_is_latched_and_not_as_it_is_drawn_into() {
    let mut session = archimedes();
    let moved =
        |session: &mut Session| tairix_riscos_machine::display::moved(&mut session.kernel.os());
    assert!(moved(&mut session), "the first frame");
    assert!(!moved(&mut session), "once");
    let start = display_start(&mut session);
    store(&mut session, start, &[0x11; 8]);
    assert!(!moved(&mut session), "drawn into");
    assert_eq!(
        run(&mut session, &a_frame(), &[]),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    assert!(moved(&mut session), "latched");
    assert_ne!(damaged(&mut session), [], "with what was drawn");
}

#[test]
fn pointing_cinit_damages_no_more_than_a_frame_that_changes_nothing() {
    let mut session = archimedes();
    let mut point = |at: u32| {
        assert_eq!(
            run(&mut session, &stores_then_frame(1), &[0, memc(CINIT, at)]),
            Outcome::Ended(Ended::Exit { code: 0 })
        );
        damaged(&mut session)
    };
    point(0x1000);
    let unchanged = point(0x1000);
    assert_eq!(point(0x2000), unchanged, "the pointer is drawn apart");
}

#[test]
fn a_buffer_a_program_sets_repeats_down_the_display() {
    let mut session = archimedes();
    let base = screen_base(&mut session);
    let at = 0x1000;
    store(&mut session, base + at, &[0x11; LINE as usize]);
    store(&mut session, base + at + LINE, &[0x22; LINE as usize]);
    let two_lines = [
        0,
        memc(VSTART, at),
        memc(VEND, at + 2 * LINE - 16),
        memc(VINIT, at),
    ];
    assert_eq!(
        run(&mut session, &stores_then_frame(3), &two_lines),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    for (row, colour) in [
        (0, 0xFF_0000),
        (1, 0x00_FF00),
        (2, 0xFF_0000),
        (255, 0x00_FF00),
    ] {
        assert!(
            shown(&mut session, row)
                .iter()
                .all(|&pixel| pixel == colour),
            "row {row}"
        );
    }
}

#[test]
fn a_buffer_shorter_than_a_line_is_damaged_only_where_it_is_stored_into() {
    let mut session = archimedes();
    let base = screen_base(&mut session);
    let at = 0x1000;
    let sixteen = [0, memc(VSTART, at), memc(VEND, at), memc(VINIT, at)];
    assert_eq!(
        run(&mut session, &stores_then_frame(3), &sixteen),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    assert_eq!(damaged(&mut session), [(0, 255)], "a new latch");
    assert_eq!(damaged(&mut session), [], "nothing stored");
    store(&mut session, base + 3 * PAGE_SIZE, &[0x33; 4]);
    assert_eq!(damaged(&mut session), [], "a page the buffer does not read");
    store(&mut session, base + at, &[0x33; 4]);
    assert_eq!(damaged(&mut session), [(0, 255)], "every line shows it");
}

#[test]
fn lines_showing_memory_past_screen_memory_are_damaged_at_every_asking() {
    let mut session = archimedes();
    let (base, size) = (screen_base(&mut session), screen_size(&mut session));
    let init = size - 0x4000;
    let past = [
        0,
        memc(VSTART, 0),
        memc(VEND, size + 0x4000 - 16),
        memc(VINIT, init),
    ];
    assert_eq!(
        run(&mut session, &stores_then_frame(3), &past),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    assert_eq!(damaged(&mut session), [(0, 255)], "a new latch");
    // The frame's bytes from 0x4000 to 0x8000 lie past screen memory.
    let unwatched = (0x4000 / LINE, (0x8000 - 1) / LINE);
    assert_eq!(damaged(&mut session), [unwatched], "nothing stored");
    store(&mut session, base + init, &[0x33; 4]);
    assert_eq!(
        damaged(&mut session),
        [granule_lines(init, init), unwatched],
        "the granule it starts in"
    );
    store(&mut session, base + 2 * PAGE_SIZE, &[0x33; 4]);
    let round = 0x8000 + 2 * PAGE_SIZE;
    assert_eq!(
        damaged(&mut session),
        [unwatched, (round / LINE, (round + GRANULE_SIZE - 1) / LINE)],
        "read again from Vstart"
    );
}

#[test]
fn the_first_frame_begins_from_what_the_drivers_set() {
    let mut session = unframed();
    let end = screen_size(&mut session) - 16;
    let code = [
        ENTER_OS,
        STORE_R1,
        STORE_R2,
        0xE583_0000, // STR R0, [R3]
        0xE584_0000, // STR R0, [R4]
        EXIT,
    ];
    let registers = [
        VIDC,
        vidc_word(1, 0x00F),
        vidc_word(1, 0x0F0),
        memc(VEND, end),
        memc(VEND, end - 0x100),
    ];
    assert_eq!(
        run(&mut session, &code, &registers),
        Outcome::Ended(Ended::Exit { code: 0 }),
        "colour 1's red and Vend as the drivers set them, so each changed once"
    );
}

#[test]
fn vend_the_drivers_set_anew_mid_frame_is_what_a_program_s_change_of_it_is_from() {
    let mut session = archimedes();
    let end = screen_size(&mut session) + PAGE_SIZE - 16;
    let code = [
        ENTER_OS,
        0xE3A0_0002, // MOV R0, #2
        0xE3A0_1A01, // MOV R1, #&1000
        0xEF00_002A, // SWI OS_ChangeDynamicArea: screen memory a page longer
        0xE583_0000, // STR R0, [R3]
        0xE584_0000, // STR R0, [R4]
        EXIT,
    ];
    assert_eq!(
        run(
            &mut session,
            &code,
            &[0, 0, 0, memc(VEND, end), memc(VEND, end - 16)]
        ),
        Outcome::Ended(Ended::Exit { code: 0 }),
        "Vend as the drivers set it for the longer screen, then changed once"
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
fn every_depth_shows_the_drivers_colours_at_vidc1_s_four_bits_a_channel() {
    let four_bits = |colour: u32| {
        let [_, r, g, b] = colour.to_be_bytes();
        u32::from_be_bytes([0, vidc1_channel(r), vidc1_channel(g), vidc1_channel(b)])
    };
    for mode in MODES {
        let mut session = archimedes();
        vdu(&mut session, &[22, mode]);
        assert_eq!(
            run(&mut session, &a_frame(), &[]),
            Outcome::Ended(Ended::Exit { code: 0 })
        );
        let start = display_start(&mut session);
        store(&mut session, start, &(0..=u8::MAX).collect::<Vec<_>>());
        for row in 0..2 {
            let mut drivers = Vec::new();
            tairix_riscos_vdu::display::line(&mut session.kernel.os(), row, &mut drivers)
                .expect("read");
            let drivers: Vec<u32> = drivers.into_iter().map(four_bits).collect();
            assert_eq!(shown(&mut session, row), drivers, "mode {mode}, row {row}");
        }
    }
}

#[test]
fn a_program_s_border_and_cursor_colours_reach_the_view_and_the_pointer() {
    let mut session = archimedes();
    define_pointer(&mut session);
    let mut code = vec![ENTER_OS, STORE_R1, STORE_R2, 0xE580_3000]; // STR R3, [R0]
    code.extend(USER_MODE);
    code.extend(AWAIT_FRAME);
    code.push(EXIT);
    let colours = [
        VIDC,
        vidc_word(16, 0x0F0),
        vidc_word(17, 0xF00),
        vidc_word(19, 0x00F),
    ];
    assert_eq!(
        run(&mut session, &code, &colours),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    let view = tairix_riscos_machine::display::view(&mut session.kernel.os()).expect("a screen");
    assert_eq!(view.border, 0x00_FF00, "the border green");
    let drawn = pointer(&mut session, &mut Vec::new());
    assert_eq!(
        (drawn.colours[0], drawn.colours[2]),
        (0x00_00FF, 0xFF_0000),
        "cursor colours 1 and 3 blue and red"
    );
}

#[test]
fn the_drivers_setting_of_a_colour_stands_over_a_program_s_write_waiting_for_the_frame() {
    let mut session = archimedes();
    // VDU 19, 1, 16, 0, 0, 255: colour 1 blue.
    let blue = [19, 1, 16, 0, 0, 0xFF].map(|byte| 0xEF00_0000 | (WRITE_I + byte));
    let mut code = vec![ENTER_OS, STORE_R1];
    code.extend(blue);
    code.extend(USER_MODE);
    code.extend(AWAIT_FRAME);
    code.extend([
        0xE3A0_0001, // MOV R0, #1
        0xE3A0_1010, // MOV R1, #16
        0xEF00_002F, // SWI OS_ReadPalette
        0xE58C_2000, // STR R2, [R12]
        EXIT,
    ]);
    assert_eq!(
        run(&mut session, &code, &[VIDC, vidc_word(1, 0x0F0)]),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    assert_eq!(
        result(&mut session, 0) & !0xFF,
        0xFF00_0000,
        "blue, not the green the program wrote before"
    );
}

#[test]
fn the_pointer_is_cinit_s_data_once_a_program_points_it_there() {
    let mut session = archimedes();
    define_pointer(&mut session);
    let mut pixels = Vec::new();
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
            &stores_then_frame(1),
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
fn the_hourglass_takes_the_cursor_until_a_program_points_cinit_again() {
    let mut session = archimedes();
    define_pointer(&mut session);
    let point_cinit = [0, memc(CINIT, 0x1000)];
    let width = |session: &mut Session| pointer(session, &mut Vec::new()).width;
    assert_eq!(
        run(&mut session, &stores_then_frame(1), &point_cinit),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    assert_eq!(width(&mut session), 32, "Cinit's");
    call(&mut session, HOURGLASS, &[]);
    let mut waiting = [AWAIT_FRAME; 30].concat();
    waiting.push(SPIN);
    assert_eq!(run(&mut session, &waiting, &[]), Outcome::Budget);
    assert!(
        tairix_riscos_vdu::display::hourglass(&mut session.kernel.os()),
        "its delay passed"
    );
    assert_eq!(width(&mut session), 16, "the hourglass's");
    call(&mut session, HOURGLASS + 1, &[]);
    assert_eq!(width(&mut session), 8, "the drivers' shape, not Cinit's");
    assert_eq!(
        run(&mut session, &stores_then_frame(1), &point_cinit),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    assert_eq!(width(&mut session), 32, "Cinit's again");
}

/// `EventV`'s number.
const EVENT_V: u32 = 0x10;
/// The colours [`CYCLE_COLOUR`] gives palette register 1 in turn.
const GREEN: u32 = 0x0F0;
const BLUE: u32 = 0xF00;
/// An `EventV` claimant changing palette register 1 at each vertical sync
/// event, as a program cycling a colour does: the events counted at R12, the
/// colour words at R12 + 4 and R12 + 8 written in turn.
const CYCLE_COLOUR: [u32; 13] = [
    0xE330_0004, // TEQ R0, #4
    0x11A0_F00E, // MOVNE PC, R14
    0xE92D_0007, // STMFD R13!, {R0-R2}
    0xE59C_1000, // LDR R1, [R12]
    0xE281_1001, // ADD R1, R1, #1
    0xE58C_1000, // STR R1, [R12]
    0xE311_0001, // TST R1, #1
    0x159C_2004, // LDRNE R2, [R12, #4]
    0x059C_2008, // LDREQ R2, [R12, #8]
    0xE3A0_0634, // MOV R0, #&3400000
    0xE580_2000, // STR R2, [R0]
    0xE8BD_0007, // LDMFD R13!, {R0-R2}
    0xE1A0_F00E, // MOV PC, R14
];

/// A program claiming `EventV` with [`CYCLE_COLOUR`] and enabling the
/// vertical sync event, then going on as `then` does, run to the end of its
/// turn: no event yet, as no frame has passed.
fn cycling_colour(session: &mut Session, then: &[u32]) {
    let words = [0, vidc_word(1, GREEN), vidc_word(1, BLUE), 0];
    session
        .kernel
        .os()
        .write_words(RESULTS, &words)
        .expect("its words");
    let mut code = vec![
        0xEF00_001F, // SWI OS_Claim
        0xE3A0_000E, // MOV R0, #14
        0xE3A0_1004, // MOV R1, #4
        0xEF00_0006, // SWI OS_Byte
    ];
    code.extend(then);
    let claimant = CODE + 4 * u32::try_from(code.len()).expect("short");
    code.extend(CYCLE_COLOUR);
    assert_eq!(
        run(session, &code, &[EVENT_V, claimant, RESULTS]),
        Outcome::Budget
    );
    assert_eq!(result(session, 0), 0, "no frame yet");
}

/// The colour palette register 1 shows, as `OS_ReadPalette` gives it.
fn colour_1(session: &mut Session) -> u32 {
    call(session, READ_PALETTE, &[1, 16]).r[2] & !0xFF
}

#[test]
fn a_colour_cycled_on_the_vertical_sync_changes_once_for_frames_its_interrupt_came_late_for() {
    let mut session = archimedes();
    cycling_colour(&mut session, &[SPIN]);
    session.pass_time(10);
    assert_eq!(session.run(1000), Outcome::Budget, "no raster effect");
    assert_eq!(
        result(&mut session, 0),
        1,
        "one event for the frames passed before the interrupt was taken"
    );
    session.pass_time(2);
    assert_eq!(session.run(1000), Outcome::Budget);
    assert_eq!(result(&mut session, 0), 2, "the next frame's");
    assert_eq!(
        colour_1(&mut session),
        0x00FF_0000,
        "green from the frame after its event"
    );
}

#[test]
fn a_colour_cycled_on_the_vertical_sync_changes_once_when_a_program_held_its_interrupt() {
    let mut session = archimedes();
    cycling_colour(
        &mut session,
        &[
            ENTER_OS,
            0xEF00_0014, // SWI OS_IntOff
            0xE59C_000C, // LDR R0, [R12, #12]: until the test says
            0xE330_0000, // TEQ R0, #0
            0x0AFF_FFFC, // BEQ back to the LDR
            0xEF00_0013, // SWI OS_IntOn
            SPIN,
        ],
    );
    session.pass_time(10);
    session
        .kernel
        .os()
        .write_words(RESULTS + 12, &[1])
        .expect("told");
    assert_eq!(session.run(1000), Outcome::Budget, "no raster effect");
    assert_eq!(
        result(&mut session, 0),
        1,
        "one event for the interrupt held over the frames"
    );
    session.pass_time(2);
    assert_eq!(session.run(1000), Outcome::Budget);
    assert_eq!(result(&mut session, 0), 2, "the next frame's");
}

#[test]
fn user_mode_reaching_for_the_chips_aborts_as_memc_answers_it() {
    let mut session = archimedes();
    let code = [STORE_R1, EXIT];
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
fn outside_machine_mode_a_program_reaching_for_the_chips_where_nothing_is_mapped_stops() {
    let mut session = shared();
    assert_eq!(
        run(
            &mut session,
            &[ENTER_OS, STORE_R1, EXIT],
            &[VIDC, vidc_word(1, 0x0F0)]
        ),
        Outcome::Unmodelled(Unmodelled::Access {
            address: VIDC,
            write: true
        })
    );
    let refusal = refused(&mut session, VIDC, true);
    assert_eq!(
        (refusal.register.kind(), refusal.why),
        (Kind::Palette, Why::NotMachineMode),
        "machine mode answers it"
    );
    assert_eq!(
        refusal.to_string(),
        "it wrote palette register 1 of VIDC1 at &3400000, which only machine mode models"
    );
    let mut session = shared();
    let econet = 0x033A_0000;
    assert_eq!(
        run(&mut session, &[ENTER_OS, STORE_R1, EXIT], &[econet, 0]),
        Outcome::Unmodelled(Unmodelled::Access {
            address: econet,
            write: true
        })
    );
    let refusal = refused(&mut session, econet, true);
    assert_eq!(
        (refusal.register.kind(), refusal.why),
        (Kind::Bank, Why::NotMachineMode),
        "a probe machine mode answers as finding nothing"
    );
    let mut session = shared();
    let unlaid = SHARED.stacks.undefined.end;
    assert_eq!(
        run(&mut session, &[ENTER_OS, STORE_R1, EXIT], &[unlaid, 0]),
        Outcome::Unmodelled(Unmodelled::Access {
            address: unlaid,
            write: true
        })
    );
    let refusal = refused(&mut session, unlaid, true);
    assert_eq!(
        (refusal.register.kind(), refusal.why),
        (Kind::Translator, Why::NotModelled),
        "machine mode refuses it too, so none is offered"
    );
    assert_eq!(
        refusal.to_string(),
        "it wrote the logical-to-physical address translator of MEMC at &3E40000, which tier 2 of machine mode models"
    );
}

/// A 26-bit program from before RISC OS 3.5 that has the drivers place the
/// screen shown while it is the desktop's still, before any mode of its own,
/// takes it for an Archimedes's, and is stopped to be given one; any other
/// is served.
#[test]
fn outside_machine_mode_an_old_program_taking_the_desktop_s_screen_for_its_machine_s_stops() {
    type Settling<'a> = &'a dyn Fn(&mut Session);
    const SHOWN: u8 = 2;
    const WRITTEN: u8 = 1;
    let place = |settle: Settling<'_>, bits: Bits, which: u8| {
        let mut session = shared();
        session.kernel.os().show_desktop().expect("the desktop");
        settle(&mut session);
        store(&mut session, QUESTIONS, &[which, 0x40, 0x06, 0, 0]);
        let outcome = run_in(&mut session, bits, &[WORD_SWI, EXIT], &[22, QUESTIONS]);
        (session, outcome)
    };
    let of = |era| move |session: &mut Session| session.kernel.os().settle_era(era).expect("made");
    let old = of(Era::Archimedes);
    let address = memc(VINIT, 0x640);
    for which in [SHOWN, SHOWN | WRITTEN] {
        let (mut session, outcome) = place(&old, Bits::Bit26, which);
        assert_eq!(
            outcome,
            Outcome::Unmodelled(Unmodelled::Access {
                address,
                write: true
            })
        );
        let refusal = refused(&mut session, address, true);
        assert_eq!(
            (refusal.register.kind(), refusal.why),
            (Kind::Vinit, Why::DesktopPlaced)
        );
        assert!(refusal.why.answered_in_machine_mode());
        assert_eq!(
            refusal.to_string(),
            "it placed the desktop's screen in memory, which only machine mode models"
        );
    }
    let task = |session: &mut Session| {
        old(session);
        session.kernel.os().became_task();
    };
    let own_mode = |session: &mut Session| {
        old(session);
        vdu(session, &[22, 12]);
    };
    let own_mode_and_back = |session: &mut Session| {
        own_mode(session);
        session.kernel.os().show_desktop().expect("the desktop");
    };
    let cases: [(Settling<'_>, u8, &str); 6] = [
        (
            &old,
            WRITTEN,
            "the screen written alone, which is not shown",
        ),
        (&of(Era::Later), SHOWN, "one made since RISC OS 3.5"),
        (&|_| {}, SHOWN, "one of no known age"),
        (&task, SHOWN, "a task, whose screen is the desktop's"),
        (&own_mode, SHOWN, "a mode of its own"),
        (&own_mode_and_back, SHOWN, "back from a mode of its own"),
    ];
    for (settle, which, what) in cases {
        assert_eq!(
            place(settle, Bits::Bit26, which).1,
            Outcome::Ended(Ended::Exit { code: 0 }),
            "{what}"
        );
    }
    assert_eq!(
        place(&old, Bits::Bit32, SHOWN).1,
        Outcome::Ended(Ended::Exit { code: 0 }),
        "32-bit code, which no Archimedes ran"
    );
}

#[test]
fn outside_machine_mode_a_guard_page_and_a_read_only_page_abort_as_memory_does() {
    let overflow = SHARED.stacks.supervisor.start - 4;
    for (address, what) in [
        (overflow, "the supervisor stack's guard page"),
        (SHARED.host.start, "a host page, which only reads"),
    ] {
        let mut session = shared();
        let outcome = run(&mut session, &[ENTER_OS, STORE_R1, EXIT], &[address, 0]);
        assert!(
            matches!(
                outcome,
                Outcome::Ended(Ended::Error {
                    number: DATA_ABORT,
                    ..
                })
            ),
            "{what}: {outcome:?}"
        );
    }
}

/// `OS_Memory`'s count of the machine's pages of `kind`.
fn pages(session: &mut Session, kind: u32) -> u32 {
    call(session, MEMORY, &[8 | kind << 8]).r[1]
}

/// How many pages `OS_Memory` 7 tables as `kind`, and what it tables the
/// screen's first page as.
fn tabled(session: &mut Session, kind: u8) -> (usize, u8) {
    let table = CODE + 0x8000;
    let bytes = call(session, MEMORY, &[6]).r[1];
    call(session, MEMORY, &[7, table]);
    let mut kinds = vec![0; bytes as usize];
    session
        .kernel
        .os()
        .read_bytes(table, &mut kinds)
        .expect("the table");
    let nibble = |page: usize| kinds[page / 2] >> (4 * (page % 2)) & 0xF;
    let base = screen_base(session);
    let frame = (call(session, MEMORY, &[65, base]).r[0] / PAGE_SIZE) as usize;
    let count = (0..2 * kinds.len())
        .filter(|&page| nibble(page) == kind)
        .count();
    (count, nibble(frame))
}

/// The software of RISC OS 3.5 to 4 has a machine's video memory for its
/// screen, all of it, unasked, and is told how much there is.
#[test]
fn a_26bit_program_s_own_screen_has_all_the_video_memory() {
    const VIDEO: u32 = 2 * 1024 * 1024;
    /// Video memory, not available for allocation.
    const KIND: u8 = 0xA;
    let mut session = shared();
    vdu(&mut session, &[22, 13]);
    assert_eq!(screen_size(&mut session), VIDEO);
    assert_eq!(pages(&mut session, 2) * PAGE_SIZE, VIDEO);
    assert_eq!(
        tabled(&mut session, KIND),
        ((VIDEO / PAGE_SIZE) as usize, KIND)
    );
    // The last byte of it, as a program counting on it writes it.
    let last = screen_base(&mut session) + VIDEO - 4;
    let code = [0xE580_1000, 0xE590_2000, 0xE58C_2000, EXIT]; // STR, LDR, STR
    assert_eq!(
        run(&mut session, &code, &[last, 0x1234_5678]),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    assert_eq!(result(&mut session, 0), 0x1234_5678);
    let mut session = archimedes();
    assert_eq!(pages(&mut session, 2), 0, "MEMC's screen is in its RAM");
    assert!(screen_size(&mut session) < VIDEO);
}

/// Where the memory is short of it, a mode's own is enough.
#[test]
fn a_26bit_program_s_screen_has_what_its_mode_needs_where_there_is_no_more() {
    const LEFT: u32 = 0x5_0000;
    let mut session = shared();
    let free = |session: &mut Session| call(session, READ_DYNAMIC_AREA, &[FREE_POOL]).r[1];
    while free(&mut session) > 2 * LEFT {
        session.kernel.os().launch_context().expect("launched");
        let slot = (free(&mut session) - LEFT).min(SHARED.top_26bit - APPLICATION);
        application_slot_of(&mut session.kernel, slot, Bits::Bit26);
    }
    // 800 by 600 in 256 colours: more than the screen it was made with, less
    // than that and all that is left.
    let selector = [1, 800, 600, 3, u32::MAX, u32::MAX];
    session
        .kernel
        .os()
        .write_words(QUESTIONS, &selector)
        .expect("the selector");
    let before = screen_size(&mut session);
    call(&mut session, SCREEN_MODE, &[0, QUESTIONS]);
    let held = screen_size(&mut session);
    assert!(before < 480_000, "{before}");
    assert!((480_000..before + 2 * LEFT).contains(&held), "{held}");
}
