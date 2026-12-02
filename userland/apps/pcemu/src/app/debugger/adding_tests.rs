use super::*;
use crate::cpu::gpr;

fn regs() -> Regs {
    let mut regs = Regs::default();
    regs.set_sreg(Seg::Cs, 0xF000);
    regs.set_sreg(Seg::Ds, 0x1234);
    regs.gpr[gpr::SI] = 0x0080;
    regs
}

/// What the dialog makes of kind `kind`, the `kind`th it offers, with `at`
/// and `detail` typed.
fn typed(kind: usize, at: &str, detail: &str) -> Result<Entry, &'static str> {
    entry(<Kind as FormKind>::ALL[kind].0, at, detail, Some(&regs()))
}

#[test]
fn each_kind_makes_its_breakpoint_from_what_was_typed() {
    let entry = |kind, at, detail| typed(kind, at, detail).unwrap();
    assert_eq!(
        entry(0, "E05B", ""),
        Entry {
            breakpoint: Breakpoint::Code(0xF_E05B),
            at: String::from("F000:E05B"),
        },
        "an offset alone is in CS"
    );
    assert_eq!(
        entry(1, "SI", "2"),
        Entry {
            breakpoint: Breakpoint::Memory {
                first: 0x1_23C0,
                len: 2,
                access: Access::Write,
            },
            at: String::from("1234:0080"),
        },
        "memory's in DS"
    );
    assert_eq!(
        entry(2, "B800:0000", "").breakpoint,
        Breakpoint::Memory {
            first: 0xB_8000,
            len: 1,
            access: Access::Any,
        },
        "a byte unless more are asked"
    );
    assert_eq!(
        entry(5, "3F8h", "3FF").breakpoint,
        Breakpoint::Port {
            first: 0x3F8,
            last: 0x3FF,
            direction: Direction::Both,
        }
    );
    assert_eq!(
        entry(3, "60", "").breakpoint,
        Breakpoint::Port {
            first: 0x60,
            last: 0x60,
            direction: Direction::In,
        }
    );
    assert_eq!(
        entry(6, "21", "4C").breakpoint,
        Breakpoint::Interrupt {
            vector: 0x21,
            ah: Some(0x4C),
        }
    );
    assert_eq!(
        entry(6, "8", "").breakpoint,
        Breakpoint::Interrupt {
            vector: 0x08,
            ah: None,
        }
    );
}

#[test]
fn what_names_no_breakpoint_is_said_and_nothing_is_added() {
    for (kind, at, detail) in [
        (0, "nowhere", ""),
        (1, "0", "0"),
        (1, "0", "65537"),
        (2, "FFFFF", "2"),
        (3, "10000", ""),
        (5, "64", "60"),
        (6, "100", ""),
        (6, "21", "100"),
    ] {
        assert!(typed(kind, at, detail).is_err(), "{kind} {at:?} {detail:?}");
    }
}

#[test]
fn before_the_machine_stops_only_what_names_no_register_or_lone_offset_is_held() {
    let kinds = <Kind as FormKind>::ALL;
    assert_eq!(
        entry(kinds[0].0, "F000:E05B", "", None).map(|entry| entry.breakpoint),
        Ok(Breakpoint::Code(0xF_E05B))
    );
    assert_eq!(
        entry(kinds[2].0, "B8000", "", None).map(|entry| entry.at),
        Ok(String::from("B800:0000")),
        "a physical address"
    );
    assert!(entry(kinds[0].0, "IP", "", None).is_err(), "a register");
    assert!(
        entry(kinds[1].0, "80", "", None).is_err(),
        "an offset alone"
    );
    assert!(
        entry(kinds[3].0, "60", "", None).is_ok(),
        "a port needs neither"
    );
}
