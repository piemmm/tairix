//! The Window Manager's error boxes: `Wimp_ReportError`'s box carried to the
//! desktop with its task's name, its category and its buttons, and the
//! button the user chose given back as RISC OS numbers them.

mod common;

use common::{answering, swi, wimp_session};
use tairix_riscos_filing::session::{command, Session};
use tairix_riscos_kernel::desktop::error_box::{Category, ErrorBox, DISMISSED};
use tairix_riscos_kernel::os::{Ended, Fail, Outcome, Unwind};
use tairix_riscos_kernel::swi::wimp;

const ERROR: u32 = 0x9000;
const NAME: u32 = 0x9200;
const OWN: u32 = 0x9300;
const OK: u32 = 1 << 0;
const CANCEL: u32 = 1 << 1;
const HIGHLIGHT_CANCEL: u32 = 1 << 2;
const NEW_STYLE: u32 = 1 << 8;
const QUESTION: u32 = 4 << 9;

/// `Wimp_ReportError` of "Overflow" from `SciCalc` with `flags` and the
/// task's own buttons `own`: R1 as it returns.
fn report(s: &mut Session, flags: u32, own: Option<&str>) -> u32 {
    {
        let mut os = s.kernel.os();
        os.write_word(ERROR, 0x1234).expect("its number");
        os.write_terminated(ERROR + 4, b"Overflow", 0, 64)
            .expect("its text");
        os.write_terminated(NAME, b"SciCalc", 0, 64)
            .expect("the name");
        if let Some(own) = own {
            os.write_terminated(OWN, own.as_bytes(), 0, 64)
                .expect("the buttons");
        }
    }
    let r5 = if own.is_some() { OWN } else { 0 };
    swi(s, wimp::REPORT_ERROR, &[ERROR, flags, NAME, 0, 0, r5])
        .expect("reported")
        .r[1]
}

#[test]
fn a_box_crosses_with_its_task_and_buttons_and_the_one_chosen_comes_back() {
    let mut s = wimp_session();
    let asked = answering(&s, 1);
    assert_eq!(report(&mut s, OK | CANCEL, None), 2, "Cancel");
    let shown = asked.borrow()[0].clone();
    assert_eq!(
        shown,
        ErrorBox {
            category: Category::Error,
            bare_title: false,
            task: b"SciCalc".to_vec(),
            message: b"Overflow".to_vec(),
            buttons: vec![b"OK".to_vec(), b"Cancel".to_vec()],
            default: Some(0),
            cancel: Some(1),
        }
    );
}

#[test]
fn a_new_style_box_carries_its_category_and_the_task_s_own_buttons_numbered_from_three() {
    let mut s = wimp_session();
    let asked = answering(&s, 2);
    let r1 = report(
        &mut s,
        CANCEL | HIGHLIGHT_CANCEL | NEW_STYLE | QUESTION,
        Some("Save,Discard"),
    );
    assert_eq!(r1, 4, "Discard, the task's second");
    let shown = asked.borrow()[0].clone();
    assert_eq!(shown.category, Category::Question);
    assert_eq!(
        shown.buttons,
        [b"Cancel".to_vec(), b"Save".to_vec(), b"Discard".to_vec()]
    );
    assert_eq!(
        (shown.default, shown.cancel),
        (None, Some(0)),
        "Cancel highlighted"
    );
}

#[test]
fn a_box_taken_down_unanswered_is_cancelled_or_else_acknowledged() {
    let mut s = wimp_session();
    answering(&s, DISMISSED);
    assert_eq!(report(&mut s, OK | CANCEL, None), 2);
    assert_eq!(report(&mut s, OK, None), 1);
    let mut unserved = wimp_session();
    assert_eq!(report(&mut unserved, 0, None), 1, "no desktop: its OK");
}

#[test]
fn a_box_left_pending_parks_its_program_and_its_call_returns_the_answer_once_it_comes() {
    let mut s = wimp_session();
    let asked = answering(&s, 1);
    s.park_relays(true);
    let result = s.kernel.os().rma_claim(4).expect("a word");
    s.kernel.os().write_word(result, 0).expect("cleared");
    let program = format!(
        "DIM E% 64:!E%=&1234:$(E%+4)=\"Overflow\"\n\
         SYS\"Wimp_ReportError\",E%,3,\"SciCalc\" TO ,R%\n\
         !&{result:X}=R%\n"
    );
    let text = s.kernel.os().rma_claim(256).expect("room");
    let length = u32::try_from(program.len()).expect("short");
    s.kernel
        .os()
        .write_bytes(text, program.as_bytes())
        .expect("written");
    let line = format!("BASIC -quit @{text:08X},{:08X}", text + length);
    let entered = command(&mut s.kernel.os(), &line);
    assert!(
        matches!(entered, Err(Fail::Unwind(Unwind::Transfer))),
        "{entered:?}"
    );
    assert_eq!(s.run(1 << 22), Outcome::Ended(Ended::Exit { code: 0 }));
    assert_eq!(s.relays_parked(), 1, "it waited for the desktop's answer");
    assert_eq!(
        asked.borrow().len(),
        1,
        "the box shown once, not again as it was replayed"
    );
    assert_eq!(
        s.kernel.os().read_word(result),
        Ok(2),
        "Cancel, the answer, given back"
    );
}
