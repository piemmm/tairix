use super::*;
use crate::cpu::Regs;
use crate::debug::{Activity, Coprocessor};
use crate::link::debug::Listing;
use tairix_geometry::{Region, Scale};
use tairix_input::{InputEvent, Key, Modifiers, NamedKey};
use tairix_machines::debugger::{Ask, Go, Reply, MEMORY_ROW_BYTES};
use tairix_theme::Theme;

type Debugger = tairix_machines::debugger::Debugger<Pc, LOWER>;

const SIZE: (u32, u32) = (1100, 800);

fn theme() -> Theme {
    tairix_font::install_test_transport();
    Theme::light()
}

fn registers(cs: u16, ip: u16) -> Registers {
    let mut regs = Regs::default();
    regs.set_sreg(Seg::Cs, cs);
    regs.set_sreg(Seg::Ds, 0x0040);
    regs.set_sreg(Seg::Ss, 0x0030);
    regs.ip = ip;
    Registers {
        regs,
        cycles: 0,
        activity: Activity::Executing,
        emulating: false,
        coprocessor: None,
    }
}

fn debugger(fitted: bool, looks: (Scale, &Theme)) -> Debugger {
    Debugger::new(Pc::default(), shape(fitted), SIZE, looks)
}

/// What function key `number`, Shift held where `shift`, asks.
fn function(
    debugger: &mut Debugger,
    number: u8,
    shift: bool,
    looks: (Scale, &Theme),
) -> Option<Ask<Pc>> {
    let event = InputEvent::KeyPressed {
        key: Key::Named(NamedKey::Function { number }),
        modifiers: Modifiers {
            shift,
            ..Modifiers::default()
        },
    };
    match debugger.on_input(&event, 0, looks, &mut Region::new()) {
        Some(Reply::Ask(ask)) => Some(ask),
        _ => None,
    }
}

/// The look out answered with lines at each of `ips`, the first `before`
/// of them ahead of the code address.
fn answer(debugger: &mut Debugger, ips: &[u16], before: u8) -> Option<Ask<Pc>> {
    let lines: Vec<crate::debug::disasm::Line> = ips
        .iter()
        .map(|&ip| crate::debug::disasm::Line {
            ip,
            bytes: alloc::vec![0x90],
            text: String::from("NOP"),
        })
        .collect();
    let (before, after, encoded) = Listing::encode(&lines, usize::from(before));
    let seen = Seen {
        number: 0,
        listing: Listing::new(before, after, &encoded),
        memory: &[0; 32],
        stack: &[0x34, 0x12, 0x78, 0x56],
    };
    debugger.seen(&seen, &mut Region::new())
}

fn look(ask: Option<Ask<Pc>>) -> Look {
    match ask {
        Some(Ask::Look(look)) => look,
        other => panic!("not a look: {other:?}"),
    }
}

#[test]
fn a_stop_asks_for_its_code_from_cs_ip_and_memory_first_from_ds_0000() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = debugger(false, looks);
    let stopped = debugger.stopped(Reason::Break, registers(0xF000, 0xE05B), &mut Region::new());
    let asked = look(stopped);
    assert_eq!(asked.code, (0xF000, 0xE05B));
    assert_eq!(asked.memory, (0x0040, 0));
    assert!(
        asked.lines.0 > 0 && asked.lines.1 > asked.lines.0,
        "most lines after"
    );
    assert!(asked.bytes > 0 && asked.bytes.is_multiple_of(MEMORY_ROW_BYTES) && asked.stack > 0);
    assert_eq!(answer(&mut debugger, &[0xE05B], 0), None);
    assert_eq!(
        debugger.machine().stack_at,
        (0x0030, 0),
        "the stack read from SS:SP"
    );
    assert_eq!(debugger.machine().stack, [0x34, 0x12, 0x78, 0x56]);
}

#[test]
fn a_line_lies_in_the_segment_its_listing_was_read_in() {
    let line = Shown {
        ip: 0x0101,
        bytes: alloc::vec![0x90],
        text: String::from("NOP"),
    };
    assert_eq!(Pc::line_at(&line, (0x1000, 0x0100)), (0x1000, 0x0101));
    assert_eq!(
        Pc::code_entry((0x1000, 0x0101)),
        Entry {
            breakpoint: Breakpoint::Code(0x1_0101),
            at: String::from("1000:0101"),
        }
    );
    assert_eq!(
        Pc::code_row(&line, (0x1000, 0x0100)),
        shown::code_row(0x1000, 0x0101, &[0x90], "NOP")
    );
}

#[test]
fn memory_steps_wrap_within_its_segment() {
    assert_eq!(Pc::step((0xB800, 0xFFF0), 32), (0xB800, 0x0010));
    assert_eq!(Pc::step((0xB800, 0x0010), -32), (0xB800, 0xFFF0));
    assert_eq!(Pc::step((0xB800, 0x8000), i32::MAX), (0xB800, 0x7FFF));
}

#[test]
fn an_address_named_in_part_is_read_in_the_segment_shown() {
    let at = registers(0x1000, 0x0100);
    assert_eq!(Pc::parse("b800:20", Some(&at), None), Ok((0xB800, 0x0020)));
    assert_eq!(
        Pc::parse("20", Some(&at), Some((0x2000, 0))),
        Ok((0x2000, 0x0020))
    );
    assert_eq!(
        Pc::parse("IP", Some(&at), Some((0x1000, 0))),
        Ok((0x1000, 0x0100))
    );
    assert_eq!(Pc::parse("B8000", None, None), Ok((0xB800, 0)));
    assert!(
        Pc::parse("SI", None, None).is_err(),
        "a register needs a stop"
    );
    assert!(Pc::parse("nowhere", Some(&at), None).is_err());
    assert_eq!(Pc::spell((0xB800, 0x0020)), "B800:0020");
}

#[test]
fn a_physical_address_is_written_in_the_segment_a_watch_named() {
    let entries = [
        Entry {
            breakpoint: Breakpoint::Code(0x1_FF00),
            at: String::from("1FF0:0000"),
        },
        Entry {
            breakpoint: Breakpoint::Memory {
                first: 0x2_0000,
                len: 16,
                access: crate::debug::probe::Access::Write,
            },
            at: String::from("2000:0000"),
        },
    ];
    assert_eq!(
        place(&entries, 0x2_0004),
        "2000:0004",
        "the watch's segment, not the code breakpoint's that reaches it"
    );
    assert_eq!(
        place(&entries, 0x2_0010),
        "20010h",
        "past the watch: no segment named it"
    );
    assert_eq!(place(&entries[..1], 0x1_FF04), "1FF04h", "no watch");
    assert_eq!(place(&[], 0xB_8000), "B8000h");
}

#[test]
fn what_the_machine_refuses_is_undone_and_said_its_entry_named_as_it_was() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = debugger(false, looks);
    debugger.stopped(Reason::Break, registers(0xF000, 0xE05B), &mut Region::new());
    answer(&mut debugger, &[0xE05A, 0xE05B, 0xE05C], 1);
    let add = function(&mut debugger, 9, false, looks).expect("an add");
    debugger.refused(add, &mut Region::new());
    assert!(debugger.entries().is_empty(), "the add undone");
    function(&mut debugger, 9, false, looks);
    let remove = function(&mut debugger, 9, false, looks).expect("a removal");
    assert!(debugger.entries().is_empty());
    debugger.refused(remove, &mut Region::new());
    assert_eq!(debugger.entries().len(), 1, "the removal undone");
    assert_eq!(debugger.entries()[0].at, "F000:E05B", "named as it was");
    let go = function(&mut debugger, 10, false, looks).expect("a go");
    assert!(debugger.running());
    debugger.refused(go, &mut Region::new());
    assert!(!debugger.running(), "still stopped");
    assert_eq!(
        function(&mut debugger, 10, false, looks),
        Some(Ask::Go(Go::StepOver)),
        "and offered again"
    );
}

#[test]
fn a_stop_with_an_8087_paints_its_registers() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = debugger(true, looks);
    let mut stopped = registers(0x1000, 0x0100);
    stopped.coprocessor = Some(Coprocessor {
        control: 0x037F,
        status: 0,
        tags: 0xFFFF,
        ip: 0,
        opcode: 0,
        dp: 0,
        stack: [tairix_inline::ArrayString::from_str_truncating("Empty"); 8],
    });
    debugger.stopped(Reason::Break, stopped, &mut Region::new());
    answer(&mut debugger, &[0x100, 0x101], 0);
    let mut surface = Surface::new(SIZE.0, SIZE.1).expect("a surface");
    let mut damage = Region::new();
    damage.add(debugger.whole());
    debugger.paint(&mut surface, &mut damage, looks);
    let plate = theme.palette().surface_raised;
    let painted = surface.get(SIZE.0 - 12, SIZE.1 - 12).expect("within");
    assert_eq!(
        (painted.r, painted.g, painted.b),
        (plate.r, plate.g, plate.b),
        "the lower panes' plates painted"
    );
}

#[test]
fn a_reset_lets_go_of_the_look_out_at_the_stop() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = debugger(false, looks);
    let first = debugger.stopped(Reason::Break, registers(0xF000, 0xE05B), &mut Region::new());
    assert!(matches!(first, Some(Ask::Look(_))));
    debugger.runs(&mut Region::new());
    assert!(debugger.running());
    let again = debugger.stopped(Reason::Break, registers(0xFFFF, 0), &mut Region::new());
    assert!(
        matches!(again, Some(Ask::Look(_))),
        "asked at once: the first goes unanswered"
    );
}
