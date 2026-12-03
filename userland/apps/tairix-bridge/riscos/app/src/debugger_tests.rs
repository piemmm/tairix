use alloc::vec;

use tairix_geometry::{Region, Scale};
use tairix_machines::debugger::Ask;
use tairix_raster::Color;
use tairix_riscos_kernel::probe::session::{Line, Seen};
use tairix_riscos_session::protocol::Encoded;
use tairix_theme::Theme;

use super::*;

type Debugger = tairix_machines::debugger::Debugger<Riscos, LOWER>;

const SIZE: (u32, u32) = (1100, 800);

fn theme() -> Theme {
    tairix_font::install_test_transport();
    Theme::light()
}

fn registers(pc: u32) -> Registers {
    let mut r = [0; 16];
    r[13] = 0x9002;
    r[15] = pc;
    Registers {
        r,
        cpsr: 0x6000_0010,
        spsr: None,
    }
}

fn debugger(looks: (Scale, &Theme)) -> Debugger {
    Debugger::new(Riscos::default(), SHAPE, SIZE, looks)
}

/// The look `ask` is.
fn look_of(ask: Option<Ask<Riscos>>) -> Look {
    match ask {
        Some(Ask::Look(look)) => look,
        other => panic!("not a look: {other:?}"),
    }
}

/// `look` answered with a line at each of `addresses`, the first `before`
/// ahead of the code address, and the FPA standing as `fpa`.
fn answer(
    debugger: &mut Debugger,
    look: &Look,
    (addresses, before): (&[u32], u8),
    fpa: Option<Fpa>,
) -> Option<Ask<Riscos>> {
    let seen = Seen {
        number: look.number,
        before,
        lines: addresses
            .iter()
            .map(|&address| Line {
                address,
                length: 4,
                encoding: 0xE1A0_0000,
                text: b"MOV     R0,R0".to_vec(),
            })
            .collect(),
        memory: vec![0x41; 16],
        stack: vec![0x8010],
        trace: vec![Traced {
            service: false,
            number: 0x20000,
            caller: 0x8004,
            r: [0x41, 0, 0, 0],
        }],
        fpa,
        vfp: None,
    };
    let encoded = Encoded::of(&seen).expect("room");
    debugger.seen(&encoded.answer(&seen), &mut Region::new())
}

fn fpa(f2: u32) -> Fpa {
    let mut fpa = Fpa {
        fpsr: 0x0007_0000,
        f: [[0; 3]; 8],
    };
    fpa.f[2] = [f2, 0x8000_0000, 0];
    fpa
}

#[test]
fn a_stop_asks_for_its_code_in_the_instruction_set_it_stopped_in() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    let first = look_of(debugger.stopped(Reason::Requested, registers(0x8000), &mut Region::new()));
    assert_eq!(
        (first.code, first.memory, first.thumb),
        (0x8000, 0x9002, false)
    );
    assert!(first.lines.0 <= MOST_BEFORE && first.lines.1 >= 1 && first.bytes <= MOST_MEMORY);
    answer(&mut debugger, &first, (&[0x8000], 0), None);
    let mut thumb = registers(0x8002);
    thumb.cpsr |= tairix_riscos_arm::psr::T;
    let second = look_of(debugger.stopped(Reason::Stepped, thumb, &mut Region::new()));
    assert!(second.thumb, "read as Thumb");
    assert_ne!(second.number, first.number, "each look numbered afresh");
}

#[test]
fn an_answer_brings_the_session_s_own_panes() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    let look = look_of(debugger.stopped(Reason::Requested, registers(0x8000), &mut Region::new()));
    answer(&mut debugger, &look, (&[0x7FFC, 0x8000], 1), Some(fpa(0)));
    let session = debugger.machine();
    assert_eq!(session.stack_at, 0x9000, "read from R13's word");
    assert_eq!(session.stack, [0x8010]);
    assert_eq!(
        trace_row(&session.trace[0]),
        "SWI &20000 at &00008004  00000041 00000000 00000000 00000000"
    );
    assert_eq!(session.shown().and_then(|units| units.fpa), Some(fpa(0)));
}

#[test]
fn the_units_marks_hold_through_every_look_at_a_stop() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = debugger(looks);
    let first = look_of(debugger.stopped(Reason::Requested, registers(0x8000), &mut Region::new()));
    answer(&mut debugger, &first, (&[0x8000], 0), Some(fpa(1)));
    let second = look_of(debugger.stopped(Reason::Stepped, registers(0x8004), &mut Region::new()));
    answer(&mut debugger, &second, (&[0x8004], 0), Some(fpa(2)));
    let third = look_of(debugger.resize((SIZE.0, SIZE.1 + 160), looks));
    answer(&mut debugger, &third, (&[0x8004], 0), Some(fpa(2)));
    assert_eq!(
        debugger.machine().before.and_then(|units| units.fpa),
        Some(fpa(1)),
        "against the stop before, not the look before"
    );
}

#[test]
fn a_stop_s_units_wait_for_its_look_and_are_marked_against_the_stop_before_alone() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    let first = look_of(debugger.stopped(Reason::Requested, registers(0x8000), &mut Region::new()));
    answer(&mut debugger, &first, (&[0x8000], 0), Some(fpa(1)));
    let second = look_of(debugger.stopped(Reason::Stepped, registers(0x8004), &mut Region::new()));
    let session = debugger.machine();
    assert!(
        session.shown().is_none(),
        "the last stop's are not this one's"
    );
    let rows = register_rows(
        &registers(0x8004),
        None,
        session.shown(),
        session.before.as_ref(),
    );
    assert_eq!(
        rows.len(),
        CORE_ROWS as usize,
        "none shown before the look reads them"
    );
    debugger.refused(Ask::Look(second), &mut Region::new());
    let third = look_of(debugger.stopped(Reason::Stepped, registers(0x8008), &mut Region::new()));
    assert!(
        debugger.machine().before.is_none(),
        "the stop before was never read: nothing to mark against"
    );
    answer(&mut debugger, &third, (&[0x8008], 0), Some(fpa(3)));
    assert_eq!(
        debugger.machine().shown().and_then(|units| units.fpa),
        Some(fpa(3))
    );
}

#[test]
fn an_address_is_a_number_or_a_register_of_the_stop() {
    let at = registers(0x8000);
    assert_eq!(address("&9000", Some(&at)), Ok(0x9000));
    assert_eq!(address(" fc000000 ", Some(&at)), Ok(0xFC00_0000));
    assert_eq!(address("pc", Some(&at)), Ok(0x8000));
    assert_eq!(address("R15", Some(&at)), Ok(0x8000));
    assert_eq!(address("R13", Some(&at)), Ok(0x9002));
    assert_eq!(address("sp", Some(&at)), Ok(0x9002));
    assert!(address("123456789", Some(&at)).is_err());
    assert!(address("xyz", Some(&at)).is_err());
    assert!(address("", Some(&at)).is_err());
    assert_eq!(address("8000", None), Ok(0x8000), "a number needs no stop");
    assert!(address("pc", None).is_err(), "a register does");
}

#[test]
fn the_dialog_s_fields_make_each_kind_of_breakpoint() {
    let at = Some(registers(0x8000));
    let at = at.as_ref();
    assert_eq!(
        breakpoint(Kind::Code, "PC", "", at),
        Ok(Breakpoint::Code(0x8000))
    );
    assert_eq!(
        breakpoint(Kind::Writes, "&9000", "4", at),
        Ok(Breakpoint::Memory(Watch {
            start: 0x9000,
            length: 4,
            watching: Watching::Writes
        }))
    );
    assert_eq!(
        breakpoint(Kind::Accesses, "9000", "", at),
        Ok(Breakpoint::Memory(Watch {
            start: 0x9000,
            length: 1,
            watching: Watching::Accesses
        }))
    );
    assert_eq!(
        breakpoint(Kind::Swi, "20010", "", at),
        Ok(Breakpoint::Swi {
            number: 0x10,
            either: true
        }),
        "the X form stops too"
    );
    assert_eq!(
        breakpoint(Kind::Service, "27", "", at),
        Ok(Breakpoint::Service(0x27))
    );
    assert!(breakpoint(Kind::Code, "8001", "", at).is_err(), "odd");
    assert!(breakpoint(Kind::Writes, "9000", "0", at).is_err());
    assert!(
        breakpoint(Kind::Writes, "FFFFFFFF", "2", at).is_err(),
        "past the top"
    );
    assert!(breakpoint(Kind::Swi, "1000000", "", at).is_err());
    assert!(
        breakpoint(Kind::Swi, "R0", "", at).is_err(),
        "a number, not a register"
    );
    assert_eq!(
        breakpoint(Kind::Code, "8000", "", None),
        Ok(Breakpoint::Code(0x8000)),
        "before the session first stops"
    );
    assert!(breakpoint(Kind::Code, "PC", "", None).is_err());
}

#[test]
fn the_registers_mark_what_changed_since_the_stop_before() {
    let before = registers(0x8000);
    let mut now = registers(0x8004);
    now.r[1] = 5;
    let rows = register_rows(&now, Some(&before), None, None);
    assert_eq!(rows[0][1].text, "R1  00000005");
    assert!(rows[0][1].changed && !rows[0][0].changed);
    assert!(rows[3][3].changed, "the PC moved");
    assert!(
        rows[4][0].text.starts_with("CPSR 60000010 USR32 nZCv"),
        "{}",
        rows[4][0].text
    );
    assert_eq!(rows.len(), CORE_ROWS as usize, "no unit's rows with none");
}

#[test]
fn the_fpa_s_registers_follow_the_core_s_marked_where_they_changed() {
    let now = registers(0x8000);
    let fpa = Fpa {
        fpsr: 0x0007_0000,
        f: [[0; 3]; 8],
    };
    let mut was = fpa;
    was.f[2] = [0x3FFF, 0x8000_0000, 0];
    let vfp = Vfp {
        fpscr: 0,
        d: [0; 32],
    };
    let units = Units {
        fpa: Some(fpa),
        vfp: Some(vfp),
    };
    let before = Units {
        fpa: Some(was),
        vfp: None,
    };
    let rows = register_rows(&now, None, Some(&units), Some(&before));
    assert_eq!(
        rows.len(),
        CORE_ROWS as usize + 1 + 8,
        "the FPA's, not VFP's"
    );
    let fpsr = &rows[CORE_ROWS as usize][0];
    assert!(fpsr.text.starts_with("FPSR 00070000") && !fpsr.changed);
    let f = |n: usize| &rows[CORE_ROWS as usize + 1 + n][0];
    assert!(f(2).text.starts_with("F2") && f(2).changed);
    assert!(!f(1).changed && !f(3).changed);
}

#[test]
fn vfp_s_registers_show_two_doublewords_a_row() {
    let now = registers(0x8000);
    let was = Vfp {
        fpscr: 0x0300_0000,
        d: [0; 32],
    };
    let mut vfp = was;
    vfp.d[31] = 0x3FF0_0000_0000_0000;
    let units = Units {
        fpa: None,
        vfp: Some(vfp),
    };
    let before = Units {
        fpa: None,
        vfp: Some(was),
    };
    let rows = register_rows(&now, None, Some(&units), Some(&before));
    assert_eq!(rows.len(), REGISTER_LINES as usize, "the most a unit shows");
    assert_eq!(rows[CORE_ROWS as usize][0].text, "FPSCR 03000000");
    assert_eq!(rows[CORE_ROWS as usize + 1][0].text, "D0  0000000000000000");
    let last = &rows[rows.len() - 1];
    assert_eq!(last[0].text, "D30 0000000000000000");
    assert_eq!(last[1].text, "D31 3FF0000000000000");
    assert!(last[1].changed && !last[0].changed);
}

#[test]
fn a_stop_is_said_and_the_window_paints_the_session_s_panes() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = debugger(looks);
    let reason = Reason::Breakpoint(Breakpoint::Code(0x8000));
    let look = look_of(debugger.stopped(reason, registers(0x8000), &mut Region::new()));
    answer(&mut debugger, &look, (&[0x8000], 0), None);
    assert_eq!(
        debugger.machine().status(&reason, &registers(0x8000), &[]),
        "Stopped at the breakpoint on code at &00008000"
    );
    let mut surface = Surface::new(SIZE.0, SIZE.1).expect("a surface");
    let mut damage = Region::new();
    damage.add(debugger.whole());
    debugger.paint(&mut surface, &mut damage, looks);
    let corner = surface.get(SIZE.0 - 12, SIZE.1 - 12);
    let corner = corner.expect("the trace pane lies on the surface");
    let plate = Color::from(theme.palette().surface_raised);
    assert_eq!(Color::rgb(corner.r, corner.g, corner.b), plate);
}
