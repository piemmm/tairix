use super::*;
use crate::machine::{Machine, Template};

/// A program's segment, and where its caller's registers are saved.
const OWN: u16 = 0x2000;
const FRAME: Far = Far {
    segment: 0x3000,
    offset: 0x0100,
};

fn machine() -> Machine {
    Machine::new(&Template::IbmPc.config()).unwrap()
}

/// The caller's registers saved at [`FRAME`] as a handler's entry saves
/// them, each register its own number, then the interrupt's return.
fn saved_frame(g: &mut Guest<'_>, ax: u16, di: u16) {
    let mut p = Program { g, own: OWN };
    for (n, reg) in (0x1110u16..).step_by(0x1111).zip([
        Saved::Bx,
        Saved::Cx,
        Saved::Dx,
        Saved::Si,
        Saved::Bp,
        Saved::Ds,
        Saved::Es,
        Saved::Ip,
        Saved::Cs,
        Saved::Flags,
    ]) {
        p.set_saved(FRAME, reg, n);
    }
    p.set_saved(FRAME, Saved::Ax, ax);
    p.set_saved(FRAME, Saved::Di, di);
}

#[test]
fn a_refused_critical_error_fails_where_it_may_else_ignores_else_aborts() {
    for (flags, action) in [
        (critical::FAIL | critical::IGNORE, critical::ACTION_FAIL),
        (critical::IGNORE | critical::RETRY, critical::ACTION_IGNORE),
        (critical::RETRY, critical::ACTION_ABORT),
    ] {
        let mut m = machine();
        let mut g = Guest::new(&mut m);
        saved_frame(&mut g, u16::from_le_bytes([1, flags]), 0x0002);
        let mut p = Program {
            g: &mut g,
            own: OWN,
        };
        p.refuse(FRAME, Refused::FailCritical);
        assert_eq!(
            p.saved(FRAME, Saved::Ax),
            u16::from_le_bytes([action, flags]),
            "AH {flags:#04X}"
        );
        assert_eq!(
            p.get8(at::CRITICAL),
            0x15,
            "drive not ready, as DOS numbers it"
        );
        assert_eq!(
            (
                p.g.seg(Seg::Cs),
                p.g.regs().ip,
                p.g.seg(Seg::Ss),
                p.g.r16(Reg16::Sp)
            ),
            (ROM, entry::PROGRAM_EXIT, FRAME.segment, FRAME.offset),
            "back to the caller"
        );
    }
}

#[test]
fn a_refused_hook_passes_the_call_on_as_it_came() {
    let mut m = machine();
    let mut g = Guest::new(&mut m);
    saved_frame(&mut g, 0x0A00, 0x7777);
    let mut p = Program {
        g: &mut g,
        own: OWN,
    };
    let previous = Far::new(0xF000, 0x1234);
    p.set_far(at::STATE, previous);
    p.refuse(FRAME, Refused::PassOn(at::STATE));
    let regs = [
        Reg16::Ax,
        Reg16::Bx,
        Reg16::Cx,
        Reg16::Dx,
        Reg16::Si,
        Reg16::Di,
        Reg16::Bp,
    ]
    .map(|reg| p.g.r16(reg));
    assert_eq!(
        regs,
        [0x0A00, 0x1110, 0x2221, 0x3332, 0x4443, 0x7777, 0x5554]
    );
    assert_eq!((p.g.seg(Seg::Ds), p.g.seg(Seg::Es)), (0x6665, 0x7776));
    assert_eq!(
        (p.g.seg(Seg::Ss), p.g.r16(Reg16::Sp)),
        (FRAME.segment, FRAME.offset + slot(Saved::Ip)),
        "the stack down to the interrupt's return"
    );
    assert_eq!((p.g.seg(Seg::Cs), p.g.regs().ip), (0xF000, 0x1234));
}

#[test]
fn a_refused_hook_with_no_handler_before_and_a_refused_break_return_as_they_came() {
    for refused in [Refused::PassOn(at::STATE), Refused::AsItCame] {
        let mut m = machine();
        let mut g = Guest::new(&mut m);
        saved_frame(&mut g, 0x0A00, 0);
        let mut p = Program {
            g: &mut g,
            own: OWN,
        };
        p.refuse(FRAME, refused);
        assert_eq!(p.saved(FRAME, Saved::Ax), 0x0A00, "{refused:?}");
        assert_eq!(
            (p.g.seg(Seg::Cs), p.g.regs().ip, p.g.r16(Reg16::Sp)),
            (ROM, entry::PROGRAM_EXIT, FRAME.offset),
            "{refused:?}"
        );
    }
}

#[test]
fn a_process_lives_while_it_is_current_or_one_the_current_descends_from() {
    let (top, shell, child, gone) = (0x0100, 0x0400, 0x0800, 0x0C00);
    let mut m = machine();
    let mut g = Guest::new(&mut m);
    g.write16(top, psp::PARENT, top);
    g.write16(shell, psp::PARENT, top);
    g.write16(child, psp::PARENT, shell);
    g.write16(gone, psp::PARENT, shell);
    g.write16(data::SEGMENT, data::SDA + data::sda::PSP, child);
    let mut p = Program {
        g: &mut g,
        own: OWN,
    };
    for (process, lives) in [(child, true), (shell, true), (top, true), (gone, false)] {
        assert_eq!(p.lives(process), lives, "{process:#06X}");
    }
    // A chain that loops is never taken to have lost a process.
    p.g.write16(top, psp::PARENT, child);
    assert!(p.lives(gone));
}
