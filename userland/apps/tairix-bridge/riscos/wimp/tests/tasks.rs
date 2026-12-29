//! The Window Manager's tasks, polling and messages, held to what genuine
//! RISC OS 5.30 was probed doing: a task for each context, the processor
//! shared among them in the Wimp's order, the messages each list takes,
//! recorded messages bounced and acknowledged, poll words, and null events
//! paced to the screen's frames for a task that polls for nothing.
//!
//! The ordering tests run BASIC programs as their tasks, each in a context of
//! its own, as the probes of genuine RISC OS ran them, and expect what
//! genuine RISC OS 5.30 gave the same programs.

mod common;

use std::fmt::Write as _;

use common::{
    answering, block, drained_with, initialise, logged, logger, memory_limit, poll, refusal,
    session_of, slot_size, slots, swi, swi_number, wimp_session, BLOCK, FIRST_NEXT, LIST, MODULES,
    NAME, NOT_HERE, NULLS_MASKED, SENDS_MOST, TASK, VERSION,
};
use tairix_fscopy::fixture::Tree;
use tairix_riscos_filing::session::{application_slot_of, command, Session, DISC, SLOT_BYTES};
use tairix_riscos_kernel::clock::Moment;
use tairix_riscos_kernel::context::{ContextError, ContextId};
use tairix_riscos_kernel::desktop::error_box::Category;
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_kernel::memory::layout::APPLICATION;
use tairix_riscos_kernel::memory::Bits;
use tairix_riscos_kernel::os::{Ended, Fail, Outcome, Regs, Unwind, Wait};
use tairix_riscos_kernel::swi::{task_manager, wimp};

const USER_MESSAGE: u32 = 17;
const RECORDED: u32 = 18;
const ACKNOWLEDGE: u32 = 19;
const QUIT: u32 = 0;
const TASK_INITIALISE: u32 = 0x400C2;
const TASK_CLOSE_DOWN: u32 = 0x400C3;
const SLOT_SIZE: u32 = 0x400C4;
const OURS: u32 = 0x4A0F0;
const POLL_WORD: u32 = 1 << 22;
const POLL_WORD_FIRST: u32 = 1 << 23;

/// The actions of every message a task polling for no null events is given
/// before it would have to wait.
fn drained(s: &mut Session) -> Vec<u32> {
    drained_with(s, NULLS_MASKED)
        .into_iter()
        .map(|(_, words)| words[4])
        .collect()
}

/// A message of `size` bytes and `action`, answering `your_ref`, sent with
/// `reason` to `to`: the registers the send leaves, or its error's number.
fn send(
    s: &mut Session,
    reason: u32,
    size: u32,
    your_ref: u32,
    action: u32,
    to: u32,
) -> Result<Regs, u32> {
    s.kernel
        .os()
        .write_words(BLOCK, &[size, 0, 0, your_ref, action, 0x1234_5678])
        .expect("the message");
    swi_number(s, wimp::SEND_MESSAGE, &[reason, BLOCK, to])
}

fn sys_info(s: &mut Session, reason: u32) -> Result<(u32, u32), u32> {
    swi_number(s, wimp::READ_SYS_INFO, &[reason]).map(|regs| (regs.r[0], regs.r[1]))
}

#[test]
fn initialise_answers_the_wimp_s_version_and_a_task_each_sys_info_reason_tells() {
    let mut s = wimp_session();
    assert_eq!(sys_info(&mut s, 0), Ok((0, 0)), "no task yet");
    assert_eq!(
        sys_info(&mut s, 3).map(|(r0, _)| r0),
        Ok(0),
        "outside the desktop"
    );
    assert_eq!(sys_info(&mut s, 5), Ok((0, 0)), "no task of the caller's");
    let task = initialise(&mut s, "Probe", Some(&[]));
    assert_ne!(task, 0);
    assert_eq!(task & 3, 0, "word-aligned, as RISC OS 5's are");
    assert_eq!(sys_info(&mut s, 0).map(|(r0, _)| r0), Ok(1));
    assert_eq!(sys_info(&mut s, 3).map(|(r0, _)| r0), Ok(1));
    assert_eq!(
        sys_info(&mut s, 4).map(|(r0, _)| r0),
        Ok(0),
        "left to right"
    );
    assert_eq!(
        sys_info(&mut s, 5),
        Ok((task, 310)),
        "its handle and version"
    );
    assert_eq!(sys_info(&mut s, 7).map(|(r0, _)| r0), Ok(VERSION));
    let (suffix, _) = sys_info(&mut s, 2).expect("the suffix");
    let (text, _) = s
        .kernel
        .os()
        .read_until(suffix, 8, |b| b == 0)
        .expect("its text");
    assert_eq!(text, b"22");
    assert_eq!(
        sys_info(&mut s, 6),
        Err(0x29E),
        "a reason RISC OS 5 refuses"
    );
}

#[test]
fn risc_os_1_s_form_is_answered_with_no_task() {
    let mut s = wimp_session();
    let regs = swi_number(&mut s, wimp::INITIALISE, &[200, 0, NAME, 0]).expect("answered");
    assert_eq!((regs.r[0], regs.r[1]), (VERSION, 0));
    assert_eq!(sys_info(&mut s, 0).map(|(r0, _)| r0), Ok(0));
}

/// `END=` changes a task's slot to whole pages, `HIMEM` its top, as
/// recorded on RISC OS 5: shrunk, BASIC's stack is moved below the new end
/// before the memory above it goes; grown, it moves up once the memory is
/// there. Either way the program runs on from within the routine that
/// changed it.
#[test]
fn end_changes_a_task_s_slot_to_whole_pages_with_its_stack_moved_first() {
    for (end, top) in [
        (0x1_39EA, 0x1_4000),
        (0x2_0001, 0x2_1000),
        (0x3_0003, 0x3_1000),
        (0x5_0000, 0x5_0000),
    ] {
        let mut s = wimp_session();
        let program = format!(
            "SYS \"Wimp_Initialise\",200,&4B534154,\"Slot\"\n\
             PROCend(&{end:X})\nQUIT HIMEM DIV &1000\n\
             DEF PROCend(e%):LOCAL a$:a$=STRING$(200,\"y\"):END=e%:PROCdeep(40):ENDPROC\n\
             DEF PROCdeep(n%):LOCAL a,b$:b$=STRING$(20,\"x\"):IF n%>0 THEN PROCdeep(n%-1)\n\
             ENDPROC"
        );
        assert_eq!(
            common::basic(&mut s, &program, 1 << 24),
            Outcome::Ended(Ended::Exit { code: top >> 12 }),
            "END=&{end:X}"
        );
        let slot = swi_number(&mut s, wimp::SLOT_SIZE, &[u32::MAX, u32::MAX])
            .expect("its slot")
            .r[0];
        assert_eq!(slot, top - 0x8000, "END=&{end:X}");
    }
}

/// What pointed into the stack `END=` moves goes on naming what it named: a
/// local array, one another of its name hides, the argument one is, an
/// element being assigned or returned to, and the place an error handler takes
/// the stack back to. RISC OS 5 moves a lone array and the handler alike,
/// refuses some of the rest and loses what others are given.
#[test]
fn what_points_into_the_stack_follows_it_as_end_moves_it() {
    let programs = [
        (
            "a local array",
            "PROCa(D%):QUIT 7+E%\n\
             DEF PROCa(d%):LOCAL z(),z$():DIM z(3),z$(2):z(2)=6:z$(1)=\"abc\":END=HIMEM+d%:z(1)=5\n\
             IF z(1)<>5 OR z(2)<>6 OR z$(1)<>\"abc\" THEN E%=1\nENDPROC",
        ),
        (
            "arrays hidden by others of their name",
            "PROCn(3):QUIT 7+E%\n\
             DEF PROCn(n%):LOCAL z():DIM z(n%):z(n%)=n%*10:IF n%>1 THEN PROCn(n%-1) ELSE END=HIMEM+D%\n\
             IF z(n%)<>n%*10 THEN E%=1\nENDPROC",
        ),
        (
            "arrays passed to routines",
            "PROCo:QUIT 7+E%\n\
             DEF PROCo:LOCAL z():DIM z(4):z(4)=44:PROCy(z()):PROCz(z()):IF z(1)<>7 OR z(2)<>8 THEN E%=1\nENDPROC\n\
             DEF PROCy(y()):END=HIMEM+D%:y(1)=7:IF y(4)<>44 THEN E%=2\nENDPROC\n\
             DEF PROCz(z()):END=HIMEM-D%:z(2)=8:IF z(4)<>44 THEN E%=3\nENDPROC",
        ),
        (
            "an element assigned a function's result",
            "PROCe:QUIT 7+E%\n\
             DEF PROCe:LOCAL z():DIM z(8):z(2)=6:z(8)=1:z(1)=FNg(8):z(0)=z(FNg(2)):IF z(1)<>8 OR z(0)<>6 THEN E%=1\n\
             z()=FNg(3):IF z(0)<>3 OR z(8)<>3 THEN E%=2\nENDPROC\n\
             DEF FNg(n%):END=HIMEM+D%:=n%",
        ),
        (
            "an element a parameter returns to",
            "PROCr:QUIT 7+E%\n\
             DEF PROCr:LOCAL z():DIM z(3):z(2)=6:PROCi(z(2)):IF z(2)<>7 THEN E%=1\nENDPROC\n\
             DEF PROCi(RETURN v):END=HIMEM+D%:v=v+1:ENDPROC",
        ),
        (
            "an error handler and the loops it is in",
            "N%=0:REPEAT N%+=1:PROCh:UNTIL N%>1:IF N%<>2 THEN E%=1\n\
             QUIT 7+E%\n\
             DEF PROCh:LOCAL y:y=3:LOCAL ERROR:ON ERROR LOCAL IF y=3 AND ERR=5 THEN ENDPROC ELSE QUIT 1\n\
             END=HIMEM+D%:FOR I%=1 TO 9:ERROR 5,\"five\"",
        ),
    ];
    for (what, program) in programs {
        for by in [0x4000, -0x2000] {
            let mut s = wimp_session();
            let program =
                format!("SYS \"Wimp_Initialise\",200,&4B534154,\"Slot\"\nE%=0:D%={by}\n{program}");
            assert_eq!(
                common::basic(&mut s, &program, 1 << 24),
                Outcome::Ended(Ended::Exit { code: 7 }),
                "{what}, END=HIMEM{by:+}"
            );
        }
    }
}

/// `END=` is refused, the slot left as it was, where something on the stack
/// could not follow it, as on RISC OS 5: a block of bytes, which the program
/// itself holds the address of, an array its own variable no longer names, and
/// one a statement is part way through.
#[test]
fn end_is_refused_where_the_stack_holds_what_cannot_be_moved() {
    for (error, body) in [
        (54, "LOCAL b%:DIM b% LOCAL 20:END=HIMEM+&4000"),
        (11, "LOCAL z():DIM z(3),g(2):SWAP z(),g():END=HIMEM+&4000"),
        (11, "LOCAL z():DIM z(3):SWAP z(1),z(FNg)"),
        (54, "LOCAL x:x=EVAL(\"FNg\")"),
    ] {
        let mut s = wimp_session();
        let program = format!(
            "SYS \"Wimp_Initialise\",200,&4B534154,\"Slot\"\nH%=HIMEM\n\
             SYS \"Wimp_SlotSize\",-1,-1 TO S%\n\
             ON ERROR SYS \"Wimp_SlotSize\",-1,-1 TO T%:IF HIMEM=H% AND S%=T% THEN QUIT ERR ELSE QUIT 1\n\
             PROCa:QUIT 2\n\
             DEF PROCa:{body}\nENDPROC\nDEF FNg:END=HIMEM+&4000:=1"
        );
        assert_eq!(
            common::basic(&mut s, &program, 1 << 24),
            Outcome::Ended(Ended::Exit { code: error }),
            "{body}"
        );
    }
}

/// `END=` below the variables is refused with error 11; and outside the
/// desktop, for a program that is no task, the Wimp leaves the slot, so
/// `HIMEM` stays where it was, as recorded on RISC OS 5.
#[test]
fn end_below_the_variables_is_refused_and_outside_the_desktop_a_program_keeps_its_slot() {
    let mut s = wimp_session();
    let program = "A%=HIMEM:END=&139EA:IF HIMEM<>A% THEN QUIT 1\n\
                   FOR I%=1 TO 2:PROCe:NEXT\nON ERROR QUIT ERR\nEND=&8001\nQUIT 0\n\
                   DEF PROCe:LOCAL z():DIM z(2):z(2)=6:END=END+8192:IF z(2)<>6 THEN QUIT 2\nENDPROC";
    assert_eq!(
        common::basic(&mut s, program, 1 << 24),
        Outcome::Ended(Ended::Exit { code: 11 })
    );
}

/// In the desktop `END=` grows the slot of a program that is no task yet,
/// as a program raises the memory it needs before it starts its task.
#[test]
fn in_the_desktop_end_grows_the_slot_of_a_program_that_is_no_task() {
    let mut s = wimp_session();
    s.kernel.os().launch_context().expect("a context");
    application_slot_of(&mut s.kernel, FIRST_NEXT, Bits::Bit32);
    let program = "A%=HIMEM:END=A%+&1000:IF HIMEM<>A%+&1000 THEN QUIT 1\nQUIT 0";
    assert_eq!(
        common::basic(&mut s, program, 1 << 24),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    assert_eq!(slots(&mut s)[0], FIRST_NEXT + 0x1000);
}

/// A task's code in User mode storing a pixel straight into the screen's
/// memory at the corner of the rectangle `Wimp_UpdateWindow` gave it, as
/// games written for the desktop draw: the pixel shows in its window.
#[test]
fn a_task_drawing_straight_on_the_screen_draws_in_its_window() {
    let mut s = wimp_session();
    let program = "DIM B% 100,W% 100,V% 20,C% 8\n\
                   P%=C%:[OPT 0:STR R3,[R0]:MOV PC,R14:]\n\
                   SYS \"Wimp_Initialise\",200,&4B534154,\"Screen\"\n\
                   W%!0=200:W%!4=200:W%!8=600:W%!12=500:W%!16=0:W%!20=0:W%!24=-1\n\
                   W%!28=&FF000002:W%!32=&01070207:W%!36=&000C0103\n\
                   W%!40=0:W%!44=-300:W%!48=400:W%!52=0:W%!56=&19:W%!60=0\n\
                   W%!64=1:W%!68=0:$(W%+72)=\"Screen\":W%!84=0\n\
                   SYS \"Wimp_CreateWindow\",,W% TO H%\n\
                   !B%=H%:B%!4=200:B%!8=200:B%!12=600:B%!16=500:B%!20=0:B%!24=0\n\
                   B%!28=-1:SYS \"Wimp_OpenWindow\",,B%\n\
                   REPEAT:SYS \"Wimp_Poll\",1,B% TO R%:UNTIL R%=1\n\
                   SYS \"Wimp_RedrawWindow\",,B% TO M%\n\
                   WHILE M%:SYS \"Wimp_GetRectangle\",,B% TO M%:ENDWHILE\n\
                   V%!0=148:V%!4=6:V%!8=12:V%!12=-1:SYS \"OS_ReadVduVariables\",V%,V%\n\
                   !B%=H%:B%!4=0:B%!8=-300:B%!12=400:B%!16=0\n\
                   SYS \"Wimp_UpdateWindow\",,B% TO M%\n\
                   WHILE M%:A%=V%!0+(V%!8-(B%!32>>1))*V%!4+(B%!28>>1)*4:D%=&FF:CALL C%\n\
                   SYS \"Wimp_GetRectangle\",,B% TO M%:ENDWHILE\n\
                   REPEAT:SYS \"Wimp_Poll\",1,B%:UNTIL FALSE";
    assert!(
        matches!(common::basic(&mut s, program, 1 << 24), Outcome::Waiting(_)),
        "waiting in its poll"
    );
    let (_, _, rows) = common::surface(&mut s);
    assert_eq!(
        common::pixel(&mut s, 0, rows - 1),
        0xFF,
        "the pixel it wrote"
    );
    assert_eq!(
        common::pixel(&mut s, 1, rows - 1),
        0x00DD_DDDD,
        "its work area's beside it"
    );
}

/// A task that shrinks its own slot from under BASIC's stack leaves BASIC
/// unable to deal with the error that follows, its `ON ERROR` handler's
/// frame among what went: BASIC ends with that error raised to its parent,
/// rather than meeting it again for ever.
#[test]
fn basic_ends_with_an_error_it_cannot_deal_with() {
    let mut s = wimp_session();
    let program = "SYS \"Wimp_Initialise\",200,&4B534154,\"Slot\"\n\
                   ON ERROR QUIT 9\nPROCshrink:QUIT 3\n\
                   DEF PROCshrink:LOCAL a$:a$=STRING$(200,\"y\")\n\
                   SYS \"Wimp_SlotSize\",&10000,-1:PRINT a$:ENDPROC";
    let outcome = common::basic(&mut s, program, 1 << 24);
    assert!(
        matches!(
            outcome,
            Outcome::Ended(Ended::Error {
                number: 0x8000_0002,
                ..
            })
        ),
        "{outcome:?}"
    );
}

#[test]
fn a_new_task_is_told_of_itself_then_of_its_slot() {
    let mut s = wimp_session();
    let task = initialise(&mut s, "Probe", Some(&[]));
    let slot = swi_number(&mut s, wimp::SLOT_SIZE, &[u32::MAX, u32::MAX])
        .expect("its slot")
        .r[0];
    let (reason, words) = poll(&mut s, 0).expect("its first message");
    assert_eq!(reason, USER_MESSAGE);
    assert_eq!(
        [words[0], words[1], words[3], words[4], words[6]],
        [36, task, 0, TASK_INITIALISE, slot],
        "28 bytes and the name"
    );
    let (name, _) = s
        .kernel
        .os()
        .read_until(BLOCK + 28, 8, |b| b == 0)
        .expect("the name");
    assert_eq!(name, b"Probe");
    let (reason, words) = poll(&mut s, 0).expect("its second");
    assert_eq!(reason, USER_MESSAGE);
    assert_eq!(
        [words[0], words[1], words[4], words[5], words[6]],
        [28, task, SLOT_SIZE, slot, FIRST_NEXT],
        "the current and next slots"
    );
    assert_ne!(words[2], 0, "a reference");
    assert_eq!(drained(&mut s), Vec::<u32>::new(), "then nothing");
}

/// In the desktop a program that is no task changes its own slot, and
/// `Wimp_SlotSize` gives the free pool as it stood before the call, as
/// RISC OS 5.30 answered a program `*Desktop` started.
#[test]
fn in_the_desktop_a_program_that_is_no_task_changes_its_own_slot() {
    let mut s = wimp_session();
    s.kernel.os().launch_context().expect("a context");
    application_slot_of(&mut s.kernel, FIRST_NEXT, Bits::Bit32);
    let [current, next, free] = slots(&mut s);
    assert_eq!(current, FIRST_NEXT);
    assert_eq!(
        slot_size(&mut s, FIRST_NEXT + 0x1000, u32::MAX),
        [FIRST_NEXT + 0x1000, next, free],
        "the pool as it was"
    );
    assert_eq!(slots(&mut s)[2], free - 0x1000);
    assert_eq!(memory_limit(&mut s), APPLICATION + FIRST_NEXT + 0x1000);
    assert_eq!(
        slot_size(&mut s, FIRST_NEXT, u32::MAX),
        [FIRST_NEXT, next, free - 0x1000]
    );
    assert_eq!(slots(&mut s)[2], free);
    assert_eq!(
        slot_size(&mut s, FIRST_NEXT + 0x3000, 0x2000),
        [FIRST_NEXT + 0x3000, 0x2000, free]
    );
    assert_eq!(slots(&mut s)[2], free - 0x3000);
}

/// A task's own change gives the pool as it stood before it too.
#[test]
fn a_task_s_slot_size_gives_the_free_pool_as_it_was_before_the_change() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    let [current, next, free] = slots(&mut s);
    assert_eq!(
        slot_size(&mut s, current + 0x1000, u32::MAX),
        [current + 0x1000, next, free]
    );
    assert_eq!(slots(&mut s)[2], free - 0x1000);
}

/// What a program that is no task does to its slot is told to no task, as
/// RISC OS 5.30 told none to a task polling throughout.
#[test]
fn a_change_a_program_that_is_no_task_makes_to_its_slot_is_told_to_no_task() {
    let mut s = wimp_session();
    let watching = s.kernel.os().context();
    initialise(&mut s, "Watch", Some(&[SLOT_SIZE]));
    drained(&mut s);
    s.kernel.os().launch_context().expect("a context");
    application_slot_of(&mut s.kernel, FIRST_NEXT, Bits::Bit32);
    assert_eq!(
        slot_size(&mut s, FIRST_NEXT + 0x1000, u32::MAX)[0],
        FIRST_NEXT + 0x1000
    );
    command(&mut s.kernel.os(), "WimpSlot -min 2M").expect("grown");
    assert_eq!(slots(&mut s)[0], 0x20_0000);
    s.kernel
        .os()
        .end_context(watching)
        .expect("the watcher again");
    assert_eq!(drained(&mut s), Vec::<u32>::new(), "nothing told");
}

/// In the desktop `*WimpSlot` grows the slot to `-min` and shrinks it to
/// `-max`, as RISC OS 5.30 did for an application's `!Run` file.
#[test]
fn in_the_desktop_wimp_slot_grows_the_slot_to_min_and_shrinks_it_to_max() {
    let mut s = wimp_session();
    s.kernel.os().launch_context().expect("a context");
    application_slot_of(&mut s.kernel, FIRST_NEXT, Bits::Bit32);
    command(&mut s.kernel.os(), "WimpSlot -min 64K -max 64K").expect("shrunk");
    assert_eq!(slots(&mut s)[0], 0x1_0000);
    assert_eq!(memory_limit(&mut s), APPLICATION + 0x1_0000);
    command(&mut s.kernel.os(), "WimpSlot -min 2M").expect("grown");
    assert_eq!(slots(&mut s)[0], 0x20_0000);
    assert_eq!(memory_limit(&mut s), APPLICATION + 0x20_0000);
}

/// A `-min` the free pool cannot meet is refused, the slot left as it was.
#[test]
fn in_the_desktop_wimp_slot_refuses_a_min_the_free_pool_cannot_meet() {
    let mut s = wimp_session();
    s.kernel.os().launch_context().expect("a context");
    application_slot_of(&mut s.kernel, FIRST_NEXT, Bits::Bit32);
    let mut os = s.kernel.os();
    let Err(Fail::Error(block)) = command(&mut os, "WimpSlot -min 1G") else {
        panic!("refused");
    };
    assert_eq!(os.read_word(block).expect("its number"), 0x1C1);
    assert_eq!(slots(&mut s)[0], FIRST_NEXT);
}

#[test]
fn a_task_giving_no_list_is_given_quit_alone() {
    let mut s = wimp_session();
    let task = initialise(&mut s, "Probe", None);
    assert_eq!(drained(&mut s), Vec::<u32>::new(), "not even of itself");
    send(&mut s, USER_MESSAGE, 24, 0, OURS, task).expect("sent");
    send(&mut s, RECORDED, 24, 0, OURS, task).expect("sent");
    assert_eq!(drained(&mut s), Vec::<u32>::new(), "nor its bounce");
    send(&mut s, USER_MESSAGE, 20, 0, QUIT, task).expect("sent");
    assert_eq!(drained(&mut s), [QUIT]);
}

#[test]
fn a_listed_task_takes_quit_and_what_it_lists() {
    let mut s = wimp_session();
    let task = initialise(&mut s, "Probe", Some(&[OURS]));
    assert_eq!(drained(&mut s), Vec::<u32>::new());
    send(&mut s, USER_MESSAGE, 24, 0, OURS + 1, task).expect("sent");
    send(&mut s, USER_MESSAGE, 24, 0, OURS, task).expect("sent");
    send(&mut s, USER_MESSAGE, 20, 0, QUIT, task).expect("sent");
    assert_eq!(drained(&mut s), [OURS, QUIT]);
}

#[test]
fn a_recorded_message_comes_back_unanswered_and_an_answer_stops_it() {
    let mut s = wimp_session();
    let task = initialise(&mut s, "Probe", Some(&[]));
    drained(&mut s);
    let sent = send(&mut s, RECORDED, 24, 0, OURS, task).expect("sent");
    assert_eq!(sent.r[2], task);
    let [_, sender, my_ref, ..] = block(&mut s);
    assert_eq!(sender, task, "its sender filled in");
    let (reason, words) = poll(&mut s, NULLS_MASKED).expect("given");
    assert_eq!((reason, words[2], words[4]), (RECORDED, my_ref, OURS));
    let (reason, words) = poll(&mut s, NULLS_MASKED).expect("bounced");
    assert_eq!((reason, words[1], words[2]), (ACKNOWLEDGE, task, my_ref));
    assert_eq!(drained(&mut s), Vec::<u32>::new());

    send(&mut s, RECORDED, 24, 0, OURS, task).expect("sent");
    let my_ref = block(&mut s)[2];
    assert_eq!(
        poll(&mut s, NULLS_MASKED).map(|(reason, _)| reason),
        Ok(RECORDED)
    );
    send(&mut s, ACKNOWLEDGE, 24, my_ref, OURS, task).expect("acknowledged");
    assert_eq!(
        drained(&mut s),
        Vec::<u32>::new(),
        "an acknowledgement goes no further"
    );

    send(&mut s, RECORDED, 24, 0, OURS, task).expect("sent");
    let my_ref = block(&mut s)[2];
    assert_eq!(
        poll(&mut s, NULLS_MASKED).map(|(reason, _)| reason),
        Ok(RECORDED)
    );
    send(&mut s, USER_MESSAGE, 24, my_ref, OURS + 1, task).expect("answered");
    assert_eq!(drained(&mut s), [OURS + 1], "the answer, and no bounce");
}

#[test]
fn sizes_and_destinations_are_refused_as_recorded() {
    let mut s = wimp_session();
    let task = initialise(&mut s, "Probe", Some(&[]));
    for size in [16, 22, 260] {
        assert_eq!(
            send(&mut s, USER_MESSAGE, size, 0, OURS, task).map(drop),
            Err(0x296),
            "{size}"
        );
    }
    assert_eq!(
        send(&mut s, USER_MESSAGE, 24, 0, OURS, 0x1234_5678).map(drop),
        Err(0x298)
    );
    assert!(
        send(&mut s, USER_MESSAGE, 24, 0, OURS, u32::MAX).is_ok(),
        "-1 goes nowhere"
    );
    assert_eq!(
        send(&mut s, USER_MESSAGE, 24, 0, OURS, 0).map(|r| r.r[2]),
        Ok(0),
        "everyone"
    );
    assert_eq!(
        swi_number(&mut s, wimp::SEND_MESSAGE, &[14, BLOCK, task]).map(drop),
        Err(0x29E)
    );
}

#[test]
fn an_event_sent_is_given_as_that_event() {
    let mut s = wimp_session();
    let task = initialise(&mut s, "Probe", Some(&[]));
    drained(&mut s);
    s.kernel
        .os()
        .write_words(BLOCK, &[0x1111_1111, 0x2222_2222])
        .expect("the event");
    assert_eq!(
        swi_number(&mut s, wimp::SEND_MESSAGE, &[5, BLOCK, task]).map(|r| r.r[2]),
        Ok(task)
    );
    s.kernel.os().write_words(BLOCK, &[0, 0]).expect("cleared");
    let (reason, words) = poll(&mut s, NULLS_MASKED).expect("given");
    assert_eq!(
        (reason, words[0]),
        (5, 0x1111_1111),
        "Pointer_Entering_Window's window"
    );
}

#[test]
fn a_poll_word_lies_outside_application_space_and_is_read_where_it_is_asked_first() {
    let mut s = wimp_session();
    let task = initialise(&mut s, "Probe", Some(&[]));
    drained(&mut s);
    let application = tairix_riscos_kernel::memory::layout::APPLICATION;
    for (at, why) in [
        (BLOCK + 0x100, "in its own slot"),
        (
            application + 0x10_0000,
            "above its slot, where another task's lies",
        ),
        (application - 2, "straddling application space's start"),
    ] {
        let refused = swi_number(&mut s, wimp::POLL, &[POLL_WORD, BLOCK, 0, at]);
        assert_eq!(refused.map(drop), Err(0x2A2), "{why}");
    }
    let word = s.kernel.os().rma_claim(4).expect("a word in the RMA");
    s.kernel.os().write_word(word, 7).expect("set");
    send(&mut s, USER_MESSAGE, 24, 0, OURS, task).expect("sent");
    let first = swi_number(
        &mut s,
        wimp::POLL,
        &[NULLS_MASKED | POLL_WORD | POLL_WORD_FIRST, BLOCK, 0, word],
    );
    assert_eq!(first.map(|regs| regs.r[0]), Ok(13), "ahead of the message");
    assert_eq!(block(&mut s)[..2], [word, 7]);
    let after = swi_number(
        &mut s,
        wimp::POLL,
        &[NULLS_MASKED | POLL_WORD, BLOCK, 0, word],
    )
    .expect("polled");
    assert_eq!(
        (after.r[0], block(&mut s)[4]),
        (USER_MESSAGE, OURS),
        "behind it"
    );
    let again = swi_number(
        &mut s,
        wimp::POLL,
        &[NULLS_MASKED | POLL_WORD, BLOCK, 0, word],
    );
    assert_eq!(again.map(|regs| regs.r[0]), Ok(13), "then the word");
    s.kernel.os().write_word(word, 0).expect("cleared");
    let cleared = swi_number(
        &mut s,
        wimp::POLL,
        &[NULLS_MASKED | POLL_WORD, BLOCK, 0, word],
    );
    assert_eq!(
        cleared.map(drop),
        Err(NOT_HERE),
        "nothing: the task would wait"
    );
}

/// The mask's bits for a poll word meant nothing to RISC OS 2's Wimp, whose
/// tasks set them: genuine RISC OS 5.30 reads one for those of RISC OS 3 on
/// alone, and for none at nought.
#[test]
fn a_poll_word_is_read_for_a_task_that_knows_of_them_and_says_where() {
    // What the desktop toy !DeskDuck polls with.
    const ANYTHING: u32 = 0xFFF9_FFB0;
    for (version, knows) in [(200, false), (299, false), (300, true), (310, true)] {
        let mut s = wimp_session();
        let mut os = s.kernel.os();
        os.write_terminated(NAME, b"Probe", 0, 64)
            .expect("its name");
        let word = os.rma_claim(4).expect("a word in the RMA");
        os.write_word(word, 7).expect("set");
        swi(&mut s, wimp::INITIALISE, &[version, TASK, NAME, 0]).expect("a task");
        drained(&mut s);
        for mask in [POLL_WORD, POLL_WORD | POLL_WORD_FIRST, ANYTHING] {
            for (at, reads) in [(word, knows), (0, false), (BLOCK, false)] {
                if (at, knows) == (BLOCK, true) {
                    continue;
                }
                let polled = swi_number(&mut s, wimp::POLL, &[mask | NULLS_MASKED, BLOCK, 0, at]);
                assert_eq!(
                    polled.map(|regs| regs.r[0]),
                    if reads { Ok(13) } else { Err(NOT_HERE) },
                    "version {version}, mask {mask:X}, word at {at:X}"
                );
            }
        }
    }
}

#[test]
fn a_program_initialising_again_replaces_its_task() {
    let mut s = wimp_session();
    let first = initialise(&mut s, "Probe", Some(&[]));
    let second = initialise(&mut s, "Again", Some(&[]));
    assert_ne!(first, second);
    assert_eq!(sys_info(&mut s, 0).map(|(r0, _)| r0), Ok(1));
    assert_eq!(
        swi_number(&mut s, wimp::CLOSE_DOWN, &[first, TASK]).map(drop),
        Ok(()),
        "a dead handle"
    );
    assert_eq!(
        sys_info(&mut s, 5).map(|(r0, _)| r0),
        Ok(second),
        "still the second"
    );
    assert_eq!(
        drained(&mut s),
        [TASK_INITIALISE, SLOT_SIZE, TASK_CLOSE_DOWN, TASK_INITIALISE, SLOT_SIZE],
        "broadcasts reach the tasks alive when they are given: the first's coming and going, then its own"
    );
    swi_number(&mut s, wimp::CLOSE_DOWN, &[second, TASK]).expect("closed");
    assert_eq!(sys_info(&mut s, 0).map(|(r0, _)| r0), Ok(0));
}

/// The log a test's BASIC tasks keep, in the RMA: each entry a tag word —
/// the task's number in the top byte, then what it noted — and two words.
const LOG_PROCS: &str = "\
DEF PROClog(t%,r%,a%,s%):LOCAL P%:IF !L%>=600 THEN ENDPROC
P%=L%+4+12*!L%:P%!0=t%*&1000000+r%:P%!4=a%:P%!8=s%:!L%=!L%+1:ENDPROC
DEF PROCev(t%):IF E%>=17 AND E%<=19 THEN PROClog(t%,E%,B%!16,B%!4) ELSE PROClog(t%,E%,B%!0,B%!4)
ENDPROC
";
const LOG_BYTES: u32 = 8192;
/// Where in the log's block the tasks keep a poll word.
const LOG_WORD: u32 = 8000;
/// A task's turn, in instructions, as the session's worker gives them.
const TURN: u64 = 1 << 18;
const TURNS_MOST: usize = 20_000;

/// How a test's task stands between turns.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Standing {
    Ready,
    /// Waiting for a wake or the clock.
    Wake(Option<u64>),
    Over,
}

struct Live {
    context: ContextId,
    standing: Standing,
    /// Made for a start the guest asked, and ended, as the session's worker
    /// ends one, when its program ends.
    started: bool,
}

/// A test's tasks, each a BASIC program in a context of its own, run as the
/// session's worker runs its contexts: in turn, each for a turn or until it
/// waits, the clock moved on to the soonest deadline when every one waits.
struct Desk {
    s: Session,
    log: u32,
    lives: Vec<Live>,
    next: usize,
    /// The numbers of the errors started programs ended with, in turn.
    failures: Vec<u32>,
}

impl Desk {
    fn new() -> Self {
        Self::of(wimp_session())
    }

    /// A desk whose session serves `disc` as its HostFS disc.
    fn on(disc: &Tree) -> Self {
        Self::of(session_of(&MODULES, Some(disc)))
    }

    fn of(mut s: Session) -> Self {
        let log = s.kernel.os().rma_claim(LOG_BYTES).expect("a log");
        s.kernel.os().write_word(log, 0).expect("emptied");
        Self {
            s,
            log,
            lives: Vec::new(),
            next: 0,
            failures: Vec::new(),
        }
    }

    /// The command that runs `program` in BASIC, `L%` its log and `W%` the
    /// log's poll word, the program held in the RMA.
    fn command_for(&mut self, program: &str) -> String {
        let text = format!("L%=&{:X}:W%=L%+{LOG_WORD}\n{program}{LOG_PROCS}", self.log);
        let length = u32::try_from(text.len()).expect("short");
        let mut os = self.s.kernel.os();
        let at = os.rma_claim(length).expect("room for the program");
        os.write_bytes(at, text.as_bytes()).expect("written");
        format!("BASIC -quit @{at:08X},{:08X}", at + length)
    }

    /// `program` started in BASIC as an application in a context of its
    /// own, the session's first for the first; run until it waits.
    fn start(&mut self, program: &str) {
        if !self.lives.is_empty() {
            self.s.kernel.os().launch_context().expect("a context");
            application_slot_of(&mut self.s.kernel, SLOT_BYTES, Bits::Bit32);
        }
        let line = self.command_for(program);
        let mut os = self.s.kernel.os();
        let context = os.context();
        let entered = command(&mut os, &line);
        assert!(
            matches!(entered, Err(Fail::Unwind(Unwind::Transfer))),
            "{entered:?}"
        );
        let outcome = self.s.run(TURN);
        self.lives.push(Live {
            context,
            standing: standing(outcome),
            started: false,
        });
    }

    /// Each start the guest asked made as the session's worker makes one: a
    /// context with a slot of the size asked, its command run there.
    fn make_starts(&mut self) {
        loop {
            let mut os = self.s.kernel.os();
            let Some(start) = os.take_start() else {
                return;
            };
            let context = os.launch_context().expect("a context");
            application_slot_of(&mut self.s.kernel, start.slot, Bits::Bit32);
            let mut os = self.s.kernel.os();
            os.start_made(start.id, context);
            let line = String::from_utf8(start.line).expect("a line");
            let standing = match command(&mut os, &line) {
                Err(Fail::Unwind(Unwind::Transfer)) => {
                    let outcome = self.s.run(TURN);
                    self.started_turn(context, outcome)
                }
                Ok(()) => self.end_started(context, Ended::Exit { code: 0 }),
                Err(Fail::Error(block)) => {
                    let number = self.s.kernel.os().read_word(block).expect("its number");
                    self.end_started(context, Ended::Error { number, block })
                }
                Err(other) => panic!("starting {line}: {other:?}"),
            };
            self.lives.push(Live {
                context,
                standing,
                started: true,
            });
        }
    }

    /// How the started `context` stands after a turn with `outcome`: ended
    /// where its program did.
    fn started_turn(&mut self, context: ContextId, outcome: Outcome) -> Standing {
        match outcome {
            Outcome::Ended(ended) => self.end_started(context, ended),
            other => standing(other),
        }
    }

    /// The started `context`, current, ended as its program `ended`, an
    /// error kept for the start's asker, a context still there made current:
    /// one not started, which is never ended, or a started one still
    /// standing.
    fn end_started(&mut self, context: ContextId, ended: Ended) -> Standing {
        let mut os = self.s.kernel.os();
        if let Ended::Error { number, block } = ended {
            let text = os.read_zstring(block + 4, 252).expect("its text");
            os.start_failed(context, number, &text);
            self.failures.push(number);
        }
        let next = self
            .lives
            .iter()
            .find(|live| {
                live.context != context && (!live.started || live.standing != Standing::Over)
            })
            .map(|live| live.context)
            .expect("a context to go on with");
        os.end_context(next).expect("ended");
        Standing::Over
    }

    /// The tasks run until each is over, or every one waits for what nothing
    /// will give.
    fn run(&mut self) {
        assert!(self.turns(TURNS_MOST), "the tasks never finished");
    }

    /// At most `most` turns run: whether the tasks finished first.
    fn turns(&mut self, most: usize) -> bool {
        for _ in 0..most {
            if self.turn() {
                continue;
            }
            let soonest = self
                .lives
                .iter()
                .filter_map(|live| match live.standing {
                    Standing::Wake(until) => until,
                    _ => None,
                })
                .min();
            let Some(due) = soonest else {
                return true;
            };
            let now = self.s.kernel.os().now();
            self.s.pass_time(due - now);
        }
        false
    }

    /// The tasks run until every one waits, the clock left where it is.
    fn until_all_wait(&mut self) {
        while self.turn() {}
    }

    /// The next task that can run given a turn: false where none can.
    fn turn(&mut self) -> bool {
        self.make_starts();
        let now = self.s.kernel.os().now();
        let mut os = self.s.kernel.os();
        os.check_wakes();
        for live in &mut self.lives {
            if let Standing::Wake(until) = live.standing {
                if os.take_wake(live.context) || until.is_some_and(|until| until <= now) {
                    live.standing = Standing::Ready;
                }
            }
        }
        let count = self.lives.len();
        let Some(index) = (0..count)
            .map(|n| (self.next + n) % count)
            .find(|&index| self.lives[index].standing == Standing::Ready)
        else {
            return false;
        };
        let index = match self.s.kernel.os().switch_context(self.lives[index].context) {
            Ok(()) | Err(ContextError::Current) => index,
            // The current context cannot be set aside yet: it runs on.
            Err(ContextError::Busy) => {
                let current = self.s.kernel.os().context();
                self.lives
                    .iter()
                    .position(|live| live.context == current)
                    .expect("a task's context")
            }
            Err(other) => panic!("switching: {other:?}"),
        };
        let outcome = self.s.run(TURN);
        self.lives[index].standing = if self.lives[index].started {
            let context = self.lives[index].context;
            self.started_turn(context, outcome)
        } else {
            standing(outcome)
        };
        self.next = index + 1;
        true
    }

    /// Task `index`'s context ended, as the session ends one it quits, the
    /// context of task `next` made current.
    fn end(&mut self, index: usize, next: usize) {
        let mut os = self.s.kernel.os();
        let ending = self.lives[index].context;
        if os.context() != ending {
            os.switch_context(ending).expect("set aside");
        }
        os.end_context(self.lives[next].context).expect("ended");
        self.lives[index].standing = Standing::Over;
    }

    fn all_over(&self) -> bool {
        self.lives
            .iter()
            .all(|live| live.standing == Standing::Over)
    }

    /// The log's entries: the task, what it noted and the two words.
    fn log(&mut self) -> Vec<(u32, u32, u32, u32)> {
        let mut os = self.s.kernel.os();
        let count = os.read_word(self.log).expect("the count");
        (0..count)
            .map(|n| {
                let at = self.log + 4 + 12 * n;
                let tag = os.read_word(at).expect("the tag");
                let a = os.read_word(at + 4).expect("a word");
                let b = os.read_word(at + 8).expect("a word");
                (tag >> 24, tag & 0xFF_FFFF, a, b)
            })
            .collect()
    }
}

fn standing(outcome: Outcome) -> Standing {
    match outcome {
        Outcome::Budget => Standing::Ready,
        Outcome::Waiting(Wait::Wake { until }) => Standing::Wake(until.map(Moment::tick_from)),
        Outcome::Ended(Ended::Exit { code: 0 }) => Standing::Over,
        other => panic!("a task's turn: {other:?}"),
    }
}

/// Probe A of genuine RISC OS: it learns B's handle from B's
/// `TaskInitialise`, then sends its script, a step for each poll after.
const SENDER: &str = "\
ON ERROR PROClog(1,&EE,ERR,ERL):END
DIM B% 256,M% 16:M%!0=0:G%=0:!W%=0
SYS\"Wimp_Initialise\",310,&4B534154,\"A\",M% TO V%,T%
H%=0:K%=0:I%=0
REPEAT:I%+=1
SYS\"Wimp_Poll\",0,B% TO E%:IF G% THEN PROCev(1)
IF H%=0 AND E%=17 AND B%!16=&400C2 AND B%?28=66 AND B%?29=0 THEN H%=B%!4:G%=1:PROClog(1,&FE,H%,T%)
IF H% THEN K%+=1
IF K%=2 THEN PROCsend(17,&4A101,T%):PROCsend(17,&4A102,H%)
IF K%=4 THEN PROCsend(17,&4A103,H%):PROCsend(17,&4A104,0)
IF K%=6 THEN PROCctl(0)
IF K%=12 THEN PROCctl(1 OR 1<<17)
IF K%=13 THEN PROCsend(17,&4A105,H%)
IF K%=15 THEN PROCctl(1)
IF K%=18 THEN PROCctl(1 OR 1<<22 OR 1<<23)
IF K%=19 THEN !W%=7:PROCsend(17,&4A106,H%)
IF K%=21 THEN PROCctl(1 OR 1<<22)
IF K%=22 THEN !W%=9:PROCsend(17,&4A107,H%)
IF K%=24 THEN PROCctl(1)
IF K%=25 THEN B%!0=&5555:SYS\"Wimp_SendMessage\",5,B%,H%:PROClog(1,&105,&5555,H%):PROCsend(17,&4A108,H%)
IF K%=27 THEN PROCsend(17,&4A109,H%):B%!0=1:B%!4=2:B%!8=4:B%!12=&6666:B%!16=-1:SYS\"Wimp_SendMessage\",6,B%,H%:PROClog(1,&106,&6666,H%)
IF K%=29 THEN PROCsend(17,&4A10A,H%):PROCsend(17,&4A10B,T%):PROCsend(17,&4A10C,H%)
IF K%=31 THEN PROCsend(17,0,H%)
UNTIL K%>=36 OR I%>=600
SYS\"Wimp_CloseDown\",T%,&4B534154
END
DEF PROCsend(r%,a%,d%):B%!0=24:B%!12=0:B%!16=a%:B%!20=0:SYS\"Wimp_SendMessage\",r%,B%,d%:PROClog(1,&100+r%,a%,d%):ENDPROC
DEF PROCctl(m%):B%!0=24:B%!12=0:B%!16=&4A1FF:B%!20=m%:SYS\"Wimp_SendMessage\",18,B%,H%:PROClog(1,&1FF,m%,H%):ENDPROC
";

/// Probe B of genuine RISC OS: it tries to send before it is a task, then
/// polls with the mask and poll word A's control messages set.
const RECEIVER: &str = "\
ON ERROR PROClog(2,&EE,ERR,ERL):SYS\"Wimp_CloseDown\":END
DIM B% 256,M% 16:M%!0=0:Q%=1:G%=0
B%!0=24:B%!12=0:B%!16=&4A1EE:SYS\"XWimp_SendMessage\",17,B%,0 TO A%;F%:IF F% AND 1 THEN PROClog(2,&E0,!A%,0)
SYS\"Wimp_Initialise\",310,&4B534154,\"B\",M% TO ,U%
REPEAT
SYS\"Wimp_Poll\",Q%,B%,,W% TO E%
IF G%=0 AND E%>=17 AND E%<=19 AND B%!16>=&4A100 AND B%!16<=&4A1FF THEN G%=1:PROClog(2,&FF,U%,B%!4)
IF G% THEN PROCev(2)
IF E%=13 THEN !W%=0
IF (E%=17 OR E%=18) AND B%!16=&4A1FF THEN Q%=B%!20
UNTIL E%=17 AND B%!16=0
SYS\"Wimp_CloseDown\",U%,&4B534154
END
";

/// A log entry's second word as the expectations name it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Word {
    A,
    B,
    Nobody,
    Value(u32),
    /// Whatever the block held: no part of what is compared.
    Any,
}

#[test]
fn tasks_are_given_what_is_sent_in_the_order_genuine_risc_os_gives_it() {
    use Word::{Any, Nobody, Value, A, B};
    let mut desk = Desk::new();
    desk.start(SENDER);
    desk.start(RECEIVER);
    desk.run();
    assert!(desk.all_over(), "both tasks end");
    let log = desk.log();
    assert!(
        !log.iter().any(|&(_, noted, ..)| noted == 0xEE),
        "no error: {log:x?}"
    );
    let (b, a) = log
        .iter()
        .find(|&&(task, noted, ..)| task == 1 && noted == 0xFE)
        .map(|&(.., b, a)| (b, a))
        .expect("A learned B's handle");
    let word = desk.log + LOG_WORD;
    let named = |second: u32| match second {
        _ if second == a => A,
        _ if second == b => B,
        0 => Nobody,
        other => Value(other),
    };
    // Genuine RISC OS 5.30's log for these programs, less its null events,
    // the messages of the desktop's own tasks and the tasks' own starting.
    let expected = [
        (2, 0xE0, NOT_HERE, Nobody),
        (1, 0xFE, b, A),
        (1, 0x111, 0x4A101, A),
        (1, 0x111, 0x4A102, B),
        (1, 17, 0x4A101, A),
        (2, 0xFF, b, A),
        (2, 17, 0x4A102, A),
        (1, 0x111, 0x4A103, B),
        (1, 0x111, 0x4A104, Nobody),
        (2, 17, 0x4A103, A),
        (1, 17, 0x4A104, A),
        (2, 17, 0x4A104, A),
        (1, 0x1FF, 0, B),
        (2, 18, 0x4A1FF, A),
        (1, 19, 0x4A1FF, A),
        (1, 0x1FF, 0x2_0001, B),
        (2, 18, 0x4A1FF, A),
        (1, 19, 0x4A1FF, A),
        (1, 0x111, 0x4A105, B),
        (1, 0x1FF, 1, B),
        (2, 18, 0x4A1FF, A),
        (1, 19, 0x4A1FF, A),
        (1, 0x1FF, 0xC0_0001, B),
        (2, 18, 0x4A1FF, A),
        (1, 19, 0x4A1FF, A),
        (1, 0x111, 0x4A106, B),
        (2, 13, word, Value(7)),
        (2, 17, 0x4A106, A),
        (1, 0x1FF, 0x40_0001, B),
        (2, 18, 0x4A1FF, A),
        (1, 19, 0x4A1FF, A),
        (1, 0x111, 0x4A107, B),
        (2, 17, 0x4A107, A),
        (2, 13, word, Value(9)),
        (1, 0x1FF, 1, B),
        (2, 18, 0x4A1FF, A),
        (1, 19, 0x4A1FF, A),
        (1, 0x105, 0x5555, B),
        (1, 0x111, 0x4A108, B),
        (2, 5, 0x5555, Any),
        (2, 17, 0x4A108, A),
        (1, 0x111, 0x4A109, B),
        (1, 0x106, 0x6666, B),
        (2, 17, 0x4A109, A),
        (2, 6, 1, Value(2)),
        (1, 0x111, 0x4A10A, B),
        (1, 0x111, 0x4A10B, A),
        (1, 0x111, 0x4A10C, B),
        (2, 17, 0x4A10A, A),
        (1, 17, 0x4A10B, A),
        (2, 17, 0x4A10C, A),
        (1, 0x111, 0, B),
        (2, 17, 0, A),
        (1, 17, TASK_CLOSE_DOWN, B),
    ];
    let observed: Vec<_> = log
        .iter()
        .filter(|&&(_, noted, first, _)| {
            noted != 0 && !(noted == 17 && [TASK_INITIALISE, SLOT_SIZE].contains(&first))
        })
        .map(|&(task, noted, first, second)| (task, noted, first, named(second)))
        .collect();
    assert_eq!(observed.len(), expected.len(), "{observed:x?}");
    for (n, (want, seen)) in expected.into_iter().zip(&observed).enumerate() {
        let alike = (want.0, want.1, want.2) == (seen.0, seen.1, seen.2)
            && (want.3 == Any || want.3 == seen.3);
        assert!(
            alike,
            "entry {n}: {want:x?} wanted, {seen:x?} seen\n{observed:x?}"
        );
    }
}

/// A task that takes null events, noting the monotonic time of each it is
/// given until it has had twelve, `PROCwork` done after each.
const NULL_TAKER: &str = "\
ON ERROR PROClog(T%,&EE,ERR,ERL):END
DIM B% 256,M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"N\",M% TO ,H%
SYS\"Wimp_ReadSysInfo\",0 TO T%
N%=0
REPEAT
SYS\"Wimp_Poll\",&1830,B% TO E%
IF E%=0 THEN N%+=1:SYS\"OS_ReadMonotonicTime\" TO C%:PROClog(T%,0,C%,0):PROCwork
UNTIL N%>=12
SYS\"Wimp_CloseDown\",H%,&4B534154
END
";

#[test]
fn idle_tasks_take_null_events_in_turn_a_frame_apart() {
    let mut desk = Desk::new();
    let idle = format!("{NULL_TAKER}DEF PROCwork\nENDPROC\n");
    desk.start(&idle);
    desk.start(&idle);
    desk.run();
    assert!(desk.all_over());
    let nulls: Vec<_> = desk
        .log()
        .into_iter()
        .filter(|&(_, noted, ..)| noted == 0)
        .collect();
    assert_eq!(nulls.len(), 24, "{nulls:x?}");
    let order: Vec<_> = nulls.iter().map(|&(task, ..)| task).collect();
    assert!(
        order.windows(2).all(|pair| pair[0] != pair[1]),
        "in turn: {order:?}"
    );
    let mut tasks = order.clone();
    tasks.sort_unstable();
    tasks.dedup();
    assert_eq!(tasks.len(), 2, "each task counted its own: {order:?}");
    for task in tasks {
        let times: Vec<_> = nulls
            .iter()
            .filter(|&&(t, ..)| t == task)
            .map(|&(_, _, time, _)| time)
            .collect();
        assert!(
            times.windows(2).all(|pair| pair[1] > pair[0]),
            "task {task}: a frame apart: {times:?}"
        );
    }
}

/// A program the desktop launched counting the tasks before it becomes one,
/// then as one, then the program it starts counting before it does.
const COUNTING: &str = "\
SYS\"Wimp_ReadSysInfo\",0 TO A%:SYS\"Wimp_ReadSysInfo\",3 TO D%:PROClog(1,1,A%,D%)
DIM M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Counting\",M% TO ,H%
SYS\"Wimp_ReadSysInfo\",0 TO A%:PROClog(1,2,A%,0)
SYS\"Wimp_StartTask\",\"CHILD\"
SYS\"Wimp_CloseDown\",H%,&4B534154
END
";

/// The program [`COUNTING`] starts.
const COUNTED: &str = "\
SYS\"Wimp_ReadSysInfo\",0 TO A%:SYS\"Wimp_ReadSysInfo\",3 TO D%:PROClog(2,1,A%,D%)
END
";

/// In the desktop the tasks counted include the desktop's own: RISC OS
/// 5.30's twelve, booted from its ROM, which the TAIRiX desktop stands in
/// for. A program the desktop launched counted twelve, then thirteen as a
/// task; one that task started counted thirteen before it was one.
#[test]
fn in_the_desktop_the_tasks_counted_include_the_desktop_s_own() {
    let mut desk = Desk::new();
    desk.start("END\n");
    let child = desk.command_for(COUNTED);
    desk.start(&COUNTING.replace("CHILD", &child));
    desk.run();
    assert!(desk.all_over());
    assert_eq!(
        desk.log(),
        [(1, 1, 12, 1), (1, 2, 13, 0), (2, 1, 13, 1)],
        "the desktop's own twelve, then the task's own"
    );
}

/// A post-filter that claims null events is asked once for each the task
/// could have been given, a frame apart, rather than again and again within
/// one poll: three asked, the first two claimed, take more than two frames
/// where one unfiltered, from a frame's start, takes one.
#[test]
fn a_post_filter_claiming_null_events_is_asked_once_a_frame() {
    let mut desk = Desk::new();
    desk.start(
        "\
ON ERROR PROClog(1,&EE,ERR,ERL):END
DIM B% 256,M% 16,F% 48:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Claimed\",M% TO ,H%
F%!0=&E3500000:F%!4=&11A0F00E:F%!8=&E59C1000:F%!12=&E2811001
F%!16=&E58C1000:F%!20=&E3510003:F%!24=&B3E00000:F%!28=&E1A0F00E:F%!32=0
SYS\"Wimp_RegisterFilter\",1,F%,F%+32
SYS\"OS_ReadMonotonicTime\" TO S%
REPEAT:SYS\"Wimp_Poll\",&1830,B% TO E%:UNTIL E%=0
SYS\"OS_ReadMonotonicTime\" TO T%
PROClog(1,1,F%!32,T%-S%)
SYS\"Wimp_RegisterFilter\",1,0
SYS\"OS_ReadMonotonicTime\" TO S%
REPEAT:SYS\"Wimp_Poll\",&1830,B% TO E%:UNTIL E%=0
SYS\"OS_ReadMonotonicTime\" TO T%
PROClog(1,2,T%-S%,0)
SYS\"Wimp_CloseDown\",H%,&4B534154
END
",
    );
    desk.run();
    assert!(desk.all_over());
    let log = desk.log();
    let [(1, 1, asked, claimed), (1, 2, plain, 0)] = log[..] else {
        panic!("{log:x?}");
    };
    assert_eq!(asked, 3, "two nulls claimed, the third given");
    assert!(
        plain > 0 && claimed > 2 * plain,
        "{claimed} for three frames, {plain} for one"
    );
}

#[test]
fn a_task_that_works_between_its_polls_is_given_its_null_events_at_once() {
    let mut desk = Desk::new();
    desk.start(&format!(
        "{NULL_TAKER}DEF PROCwork\nFOR J%=1 TO 2000:NEXT\nENDPROC\n"
    ));
    desk.run();
    assert!(desk.all_over());
    let times: Vec<_> = desk
        .log()
        .into_iter()
        .filter(|&(_, noted, ..)| noted == 0)
        .map(|(_, _, time, _)| time)
        .collect();
    assert_eq!(times.len(), 12);
    assert!(
        times.windows(2).all(|pair| pair[0] == pair[1]),
        "no frame waited for: {times:?}"
    );
}

/// A task that waits in its poll, ten centiseconds at a time, until another
/// closes down.
const WAITER: &str = "\
DIM B% 256,M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Waiter\",M% TO ,H%
REPEAT
SYS\"OS_ReadMonotonicTime\" TO C%:SYS\"Wimp_PollIdle\",0,B%,C%+10 TO E%
UNTIL (E%=17 OR E%=18) AND B%!16=&400C3
SYS\"Wimp_CloseDown\",H%,&4B534154
END
";

/// A task that notes its window, then the click it is given there, then
/// reads the mouse itself until Adjust is pressed.
const WATCHER: &str = "\
DIM B% 256,M% 16,V% 100:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Watcher\",M% TO ,H%
V%!0=100:V%!4=100:V%!8=500:V%!12=300:V%!16=0:V%!20=0:V%!24=-1:V%!28=&FF000002
V%!32=&01070207:V%!36=&000C0103:V%!40=0:V%!44=-200:V%!48=400:V%!52=0
V%!56=&19:V%!60=3<<12:V%!64=1:V%!68=0:V%!72=0:V%!84=0
SYS\"Wimp_CreateWindow\",,V% TO A%:!B%=A%:SYS\"Wimp_GetWindowState\",,B%:B%!28=-1:SYS\"Wimp_OpenWindow\",,B%
PROClog(2,1,A%,0)
REPEAT
SYS\"Wimp_Poll\",1,B% TO E%
IF E%=1 THEN SYS\"Wimp_RedrawWindow\",,B% TO F%:WHILE F%:SYS\"Wimp_GetRectangle\",,B% TO F%:ENDWHILE
UNTIL E%=6
PROClog(2,2,B%!8,0)
REPEAT:SYS\"OS_Mouse\" TO X%,Y%,Z%:UNTIL Z%=1
PROClog(2,3,X%,Y%)
SYS\"Wimp_CloseDown\",H%,&4B534154
END
";

/// What the user does while a task runs is that task's to read, though
/// another's wait for a null event ends meanwhile and its poll looks for one.
#[test]
fn another_task_s_poll_takes_nothing_the_running_one_may_read() {
    let mut desk = Desk::new();
    desk.start(WAITER);
    desk.start(WATCHER);
    desk.turns(40);
    desk.until_all_wait();
    let noted = desk.log();
    let [(2, 1, window, 0)] = noted[..] else {
        panic!("its window alone: {noted:x?}");
    };
    let point = |desk: &mut Desk, buttons| {
        let mut os = desk.s.kernel.os();
        let desktop = os.wimp_desktop().expect("the Window Manager");
        let over = InputEvent::Over {
            window,
            x: 20,
            y: 20,
            buttons,
        };
        (desktop.input)(&mut os, over).expect("taken");
    };
    point(&mut desk, 4);
    desk.turns(10);
    assert_eq!(desk.log().last(), Some(&(2, 2, 4, 0)), "given the click");
    desk.s.pass_time(20);
    for buttons in [0, 1, 0] {
        point(&mut desk, buttons);
    }
    desk.run();
    assert!(desk.all_over());
    assert_eq!(
        desk.log().last(),
        Some(&(2, 3, 140, 258)),
        "Adjust, pressed and let go between two of its turns"
    );
}

#[test]
fn a_program_initialising_while_a_task_runs_waits_for_its_poll() {
    let mut desk = Desk::new();
    desk.start(
        "\
DIM B% 256,M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"First\",M% TO ,H%:PROClog(1,1,0,0)
FOR J%=1 TO 200000:NEXT:PROClog(1,2,0,0)
SYS\"Wimp_Poll\",1,B% TO E%:PROClog(1,3,0,0)
SYS\"Wimp_CloseDown\",H%,&4B534154
END
",
    );
    desk.start(
        "\
DIM M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Second\",M% TO ,H%:PROClog(2,1,0,0)
SYS\"Wimp_CloseDown\",H%,&4B534154
END
",
    );
    desk.run();
    assert!(desk.all_over());
    let order: Vec<_> = desk
        .log()
        .into_iter()
        .map(|(task, noted, ..)| (task, noted))
        .collect();
    assert_eq!(
        order,
        [(1, 1), (1, 2), (2, 1), (1, 3)],
        "the second let in at the first's poll"
    );
}

#[test]
fn a_program_that_is_no_task_is_refused_a_send_and_ended_by_a_poll() {
    let mut desk = Desk::new();
    desk.start(
        "\
DIM B% 256:B%!0=24:B%!12=0:B%!16=&4A0F0
SYS\"XWimp_SendMessage\",17,B%,0 TO A%;F%:PROClog(1,1,!A%,F% AND 1)
SYS\"Wimp_Poll\",0,B%:PROClog(1,2,0,0)
END
",
    );
    desk.run();
    assert!(
        desk.all_over(),
        "ended where it polled, as RISC OS 5 ends it"
    );
    assert_eq!(desk.log(), [(1, 1, NOT_HERE, 1)]);
}

#[test]
fn a_context_s_end_closes_its_task_and_the_next_task_runs() {
    let mut desk = Desk::new();
    desk.start(
        "\
DIM B% 256,M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Stays\",M% TO ,H%
REPEAT
SYS\"Wimp_Poll\",1,B% TO E%:IF E%=17 THEN PROClog(1,17,B%!16,B%!4)
UNTIL E%=17 AND B%!16=&400C3
SYS\"Wimp_CloseDown\",H%,&4B534154
END
",
    );
    desk.start(
        "\
DIM M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Goes\",M% TO ,H%:PROClog(2,1,H%,0)
REPEAT:UNTIL FALSE
",
    );
    assert!(!desk.turns(64), "the second never polls");
    desk.end(1, 0);
    desk.run();
    assert!(desk.all_over());
    let log = desk.log();
    let goes = handle_logged(&log, 2);
    assert_eq!(
        log.last(),
        Some(&(1, 17, TASK_CLOSE_DOWN, goes)),
        "the first told, and run: {log:x?}"
    );
}

#[test]
fn a_context_s_end_closes_no_task_a_later_window_manager_gave_its_handle() {
    let mut desk = Desk::new();
    desk.start(
        "\
DIM M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Old\",M% TO ,H%:PROClog(1,1,H%,0)
REPEAT:UNTIL FALSE
",
    );
    assert!(!desk.turns(8), "it never polls");
    command(&mut desk.s.kernel.os(), "RMReInit WindowManager").expect("re-initialised");
    desk.start(
        "\
DIM B% 256,M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"New\",M% TO ,H%:PROClog(2,1,H%,0)
REPEAT:SYS\"Wimp_Poll\",1,B%:UNTIL FALSE
",
    );
    let log = desk.log();
    assert_eq!(
        handle_logged(&log, 1),
        handle_logged(&log, 2),
        "the handle given again"
    );
    desk.end(0, 1);
    let (listed, _) = enumerated(&mut desk.s, 0, 160);
    let names: Vec<_> = listed.iter().map(|(_, name, ..)| name.as_str()).collect();
    assert_eq!(
        names,
        ["New", "Task Manager"],
        "the new task alone left beside the Wimp's own"
    );
}

#[test]
fn a_task_waiting_in_its_poll_as_the_window_manager_goes_is_woken_and_ends_there() {
    let mut desk = Desk::new();
    desk.start(
        "\
DIM B% 256,M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Waits\",M% TO ,H%
REPEAT:SYS\"Wimp_Poll\",1,B%:UNTIL FALSE
",
    );
    assert!(desk.turns(8), "it waits in its poll");
    command(&mut desk.s.kernel.os(), "RMReInit WindowManager").expect("re-initialised");
    desk.run();
    assert!(
        desk.all_over(),
        "a program that is no task ends where it polls"
    );
}

/// The handle task `task` logged as noted 1.
fn handle_logged(log: &[(u32, u32, u32, u32)], task: u32) -> u32 {
    log.iter()
        .find(|&&(logged, noted, ..)| (logged, noted) == (task, 1))
        .map(|&(_, _, handle, _)| handle)
        .expect("a task")
}

#[test]
fn a_task_s_going_is_told_though_the_queue_is_full() {
    let mut desk = Desk::new();
    desk.start(
        "\
DIM B% 256,M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Stays\",M% TO ,H%:PROClog(1,1,H%,0)
REPEAT
SYS\"Wimp_Poll\",1,B% TO E%:IF E%=17 AND B%!16=&400C3 THEN PROClog(1,17,B%!16,B%!4)
UNTIL E%=17 AND B%!16=&400C3
SYS\"Wimp_CloseDown\",H%,&4B534154
END
",
    );
    desk.start(
        "\
DIM M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Goes\",M% TO ,H%:PROClog(2,1,H%,0)
REPEAT:UNTIL FALSE
",
    );
    assert!(!desk.turns(64), "the second never polls");
    let log = desk.log();
    let (stays, goes) = (handle_logged(&log, 1), handle_logged(&log, 2));
    let message = desk.s.kernel.os().rma_claim(24).expect("room");
    desk.s
        .kernel
        .os()
        .write_words(message, &[24, 0, 0, 0, OURS, 0])
        .expect("the message");
    let filled = (0..SENDS_MOST).any(|_| {
        swi_number(
            &mut desk.s,
            wimp::SEND_MESSAGE,
            &[USER_MESSAGE, message, stays],
        )
        .is_err()
    });
    assert!(filled, "the second fills the queue");
    desk.end(1, 0);
    desk.run();
    assert!(desk.all_over(), "the first told: {:x?}", desk.log());
    assert_eq!(desk.log().last(), Some(&(1, 17, TASK_CLOSE_DOWN, goes)));
}

#[test]
fn a_recorded_message_granted_to_a_task_that_goes_comes_back_once() {
    let mut desk = Desk::new();
    desk.start(
        "\
DIM B% 256,M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Goes\",M% TO ,H%:PROClog(2,1,H%,0)
REPEAT:SYS\"Wimp_Poll\",1,B% TO E%:UNTIL FALSE
",
    );
    desk.start(
        "\
DIM B% 256,M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Sends\",M% TO ,H%
REPEAT:SYS\"Wimp_Poll\",0,B% TO E%:UNTIL E%=0
B%!0=24:B%!12=0:B%!16=&4A0F0:SYS\"Wimp_SendMessage\",18,B%,L%!8:PROClog(1,2,0,0)
REPEAT
SYS\"Wimp_Poll\",1,B% TO E%:IF E%=19 THEN PROClog(1,19,B%!16,0)
UNTIL E%=17 AND B%!16=&400C3
SYS\"Wimp_CloseDown\",H%,&4B534154
END
",
    );
    // The turn that sends it ends granting it to the first, which has not
    // yet run.
    for _ in 0..TURNS_MOST {
        if desk.log().contains(&(1, 2, 0, 0)) {
            break;
        }
        assert!(!desk.turns(1), "the tasks ended unsent");
    }
    assert!(desk.log().contains(&(1, 2, 0, 0)), "sent");
    desk.end(0, 1);
    desk.run();
    assert!(desk.all_over());
    let acknowledged = desk
        .log()
        .iter()
        .filter(|&&(task, noted, ..)| (task, noted) == (1, 19))
        .count();
    assert_eq!(acknowledged, 1, "{:x?}", desk.log());
}

/// A task that logs its handle as initialised, as 2 noted 1, then the reason
/// its first poll gives, as noted 2, and closes down.
const CHILD: &str = "\
DIM B% 256,M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Child\",M% TO ,H%:PROClog(2,1,H%,0)
SYS\"Wimp_Poll\",1,B% TO E%:PROClog(2,2,E%,0)
SYS\"Wimp_CloseDown\",H%,&4B534154
END
";

/// A task that starts `command` with `Wimp_StartTask`, logging its own
/// handle as 1 noted 1, what the start gives as noted 2 and `then` as
/// noted 3, then closes down.
fn starter(command: &str, then: &str) -> String {
    format!(
        "\
DIM B% 256,M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Starter\",M% TO ,H%:PROClog(1,1,H%,0)
SYS\"Wimp_StartTask\",\"{command}\" TO C%:PROClog(1,2,C%,0)
{then}
SYS\"Wimp_CloseDown\",H%,&4B534154
END
"
    )
}

#[test]
fn a_task_started_runs_until_it_polls_and_its_starter_is_given_its_handle() {
    let mut desk = Desk::new();
    let child = desk.command_for(CHILD);
    desk.start(&starter(&child, ""));
    desk.run();
    assert!(desk.all_over());
    let log = desk.log();
    let (starter, child) = (handle_logged(&log, 1), handle_logged(&log, 2));
    assert_eq!(
        log,
        [
            (1, 1, starter, 0),
            (2, 1, child, 0),
            (1, 2, child, 0),
            (2, 2, USER_MESSAGE, 0)
        ],
        "the child's poll returns only once its starter has gone on: {log:x?}"
    );
}

/// A program that is no task, started by a task, starts a task of its own:
/// that task's first poll gives the processor back to the program, which
/// runs on under its starter's loan, no other task running beside it.
#[test]
fn a_task_started_by_a_program_that_is_no_task_hands_the_processor_back_to_it() {
    let mut desk = Desk::new();
    let child = desk.command_for(CHILD);
    let program = desk.command_for(&format!(
        "OSCLI \"WimpTask {child}\":PROClog(3,1,0,0)\nEND\n"
    ));
    desk.start(&starter(&program, ""));
    desk.run();
    assert!(desk.all_over());
    let log = desk.log();
    let (starter, child) = (handle_logged(&log, 1), handle_logged(&log, 2));
    assert_eq!(
        log,
        [
            (1, 1, starter, 0),
            (2, 1, child, 0),
            (3, 1, 0, 0),
            (1, 2, 0, 0),
            (2, 2, USER_MESSAGE, 0)
        ],
        "the child's poll returns only once the program and its starter have gone on: {log:x?}"
    );
}

/// A started program that initialises again replaces its task, and the
/// replacement is what its starter is given once it polls.
#[test]
fn a_started_program_s_replacement_task_is_what_its_starter_is_given() {
    let mut desk = Desk::new();
    let again = desk.command_for(
        "\
DIM B% 256,M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"First\",M% TO ,H%:PROClog(2,1,H%,0)
SYS\"Wimp_Initialise\",310,&4B534154,\"Again\",M% TO ,H%:PROClog(2,3,H%,0)
SYS\"Wimp_Poll\",1,B% TO E%:PROClog(2,2,E%,0)
SYS\"Wimp_CloseDown\",H%,&4B534154
END
",
    );
    desk.start(&starter(&again, ""));
    desk.run();
    assert!(desk.all_over());
    let log = desk.log();
    let starter = handle_logged(&log, 1);
    let first = log[1].2;
    let replacement = log[2].2;
    assert_eq!(
        log,
        [
            (1, 1, starter, 0),
            (2, 1, first, 0),
            (2, 3, replacement, 0),
            (1, 2, replacement, 0),
            (2, 2, USER_MESSAGE, 0)
        ],
        "{log:x?}"
    );
}

#[test]
fn wimp_task_starts_its_command_as_wimp_start_task_does() {
    let mut desk = Desk::new();
    let child = desk.command_for(CHILD);
    desk.start(&format!(
        "\
DIM B% 256,M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Starter\",M% TO ,H%:PROClog(1,1,H%,0)
OSCLI \"WimpTask {child}\":PROClog(1,2,0,0)
SYS\"Wimp_CloseDown\",H%,&4B534154
END
"
    ));
    desk.run();
    assert!(desk.all_over());
    let log = desk.log();
    let (starter, child) = (handle_logged(&log, 1), handle_logged(&log, 2));
    assert_eq!(
        log,
        [
            (1, 1, starter, 0),
            (2, 1, child, 0),
            (1, 2, 0, 0),
            (2, 2, USER_MESSAGE, 0)
        ],
        "the child runs to its first poll before the command returns: {log:x?}"
    );
}

#[test]
fn a_start_that_is_no_task_or_a_task_that_ends_unpolled_gives_nought() {
    let mut desk = Desk::new();
    let reads = "SYS\"XOS_ReadVarVal\",\"Started$Var\",B%,64,0,0 TO ,,N%:PROClog(1,3,N%,0)";
    desk.start(&starter("Set Started$Var yes", reads));
    desk.run();
    assert_eq!(
        desk.log()[1..],
        [(1, 2, 0, 0), (1, 3, 3, 0)],
        "the command run first"
    );
    let mut desk = Desk::new();
    let ends = desk.command_for(
        "\
DIM M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Ends\",M% TO ,H%:PROClog(2,1,H%,0)
END
",
    );
    desk.start(&starter(&ends, ""));
    desk.run();
    assert!(desk.all_over());
    let log = desk.log();
    assert_eq!(log[1..], [(2, 1, handle_logged(&log, 2), 0), (1, 2, 0, 0)]);
}

#[test]
fn a_start_whose_command_fails_has_its_error_shown_as_genuine_risc_os_shows_it() {
    let mut desk = Desk::new();
    let asked = answering(&desk.s, 0);
    desk.start(&starter("NoSuchCommandHere", ""));
    desk.run();
    assert!(desk.all_over());
    assert_eq!(desk.log()[1..], [(1, 2, 0, 0)], "nought, and no error");
    let shown = asked.borrow();
    assert_eq!(shown.len(), 1);
    assert_eq!(
        (
            shown[0].category,
            shown[0].task.as_slice(),
            shown[0].buttons.as_slice()
        ),
        (Category::Error, &b""[..], &[b"Cancel".to_vec()][..]),
        "titled Error alone, with Cancel"
    );
    assert_eq!((shown[0].default, shown[0].cancel), (None, Some(0)));
    assert!(
        String::from_utf8_lossy(&shown[0].message).contains("NoSuchCommandHere"),
        "{shown:?}"
    );
}

/// The Task Manager's error for a handle that names no task.
const TASK_NOT_KNOWN: u32 = 0x81_F402;
const PRE_QUIT: u32 = 8;
const KEY_PRESSED: u32 = 8;

/// A task as `TaskManager_EnumerateTasks` lists it: its handle, name, slot
/// and flags.
type Listed = (u32, String, u32, u32);

/// Each task `TaskManager_EnumerateTasks` gives from `place` in a block of
/// `bytes`; and the R0 to R2 it leaves.
fn enumerated(s: &mut Session, place: u32, bytes: u32) -> (Vec<Listed>, [u32; 3]) {
    let regs =
        swi_number(s, task_manager::ENUMERATE_TASKS, &[place, BLOCK, bytes]).expect("listed");
    let mut os = s.kernel.os();
    let entries = (BLOCK..regs.r[1])
        .step_by(16)
        .map(|at| {
            let mut entry = [0; 4];
            os.read_words(at, &mut entry).expect("an entry");
            let (name, _) = os.read_until(entry[1], 64, |b| b == 0).expect("its name");
            (
                entry[0],
                String::from_utf8(name).expect("a name"),
                entry[2],
                entry[3],
            )
        })
        .collect();
    (entries, [regs.r[0], regs.r[1], regs.r[2]])
}

#[test]
fn the_task_manager_names_and_lists_tasks_as_genuine_risc_os_does() {
    let mut s = wimp_session();
    let task = initialise(&mut s, "Probe", None);
    let named = swi_number(&mut s, task_manager::TASK_NAME_FROM_HANDLE, &[task])
        .expect("named")
        .r[0];
    let (name, _) = s
        .kernel
        .os()
        .read_until(named, 64, |b| b == 0)
        .expect("its name");
    assert_eq!(name, b"Probe");
    for handle in [0, task + 4, 0x1234_5678] {
        assert_eq!(
            swi_number(&mut s, task_manager::TASK_NAME_FROM_HANDLE, &[handle]).map(drop),
            Err(TASK_NOT_KNOWN),
            "{handle:#X}"
        );
    }
    let (first, [place, end, left]) = enumerated(&mut s, 0, 16);
    assert_eq!(
        first,
        [(task, String::from("Probe"), SLOT_BYTES, 0)],
        "the application first"
    );
    assert_eq!((place, end, left), (1, BLOCK + 16, 0));
    let (rest, [done, _, left]) = enumerated(&mut s, place, 64);
    assert_eq!(rest.len(), 1);
    let (manager, name, slot, flags) = rest[0].clone();
    assert_eq!(
        (name.as_str(), slot, flags),
        ("Task Manager", 0, 1),
        "a module's task"
    );
    assert_eq!((done, left), (u32::MAX, 48));
    let named = swi_number(&mut s, task_manager::TASK_NAME_FROM_HANDLE, &[manager])
        .expect("named")
        .r[0];
    assert_eq!(
        s.kernel
            .os()
            .read_until(named, 64, |b| b == 0)
            .expect("its name")
            .0,
        b"Task Manager"
    );
    let (none, regs) = enumerated(&mut s, 0, 15);
    assert!(none.is_empty());
    assert_eq!(
        regs,
        [0, BLOCK, 15],
        "too small for one: nothing written, nothing passed"
    );
}

#[test]
fn a_shutdown_asks_every_task_first_and_one_that_answers_stops_it() {
    let mut s = wimp_session();
    let task = initialise(&mut s, "Probe", Some(&[]));
    drained(&mut s);
    swi_number(&mut s, task_manager::SHUTDOWN, &[0]).expect("shut down");
    let (reason, words) = poll(&mut s, NULLS_MASKED).expect("a message");
    assert_eq!(
        (reason, words[0], words[4], words[5]),
        (RECORDED, 24, PRE_QUIT, 0),
        "a PreQuit for the desktop"
    );
    let manager = words[1];
    assert_ne!(manager, task);
    let (reason, words) = poll(&mut s, NULLS_MASKED).expect("a message");
    assert_eq!(
        (reason, words[0], words[1], words[4]),
        (RECORDED, 20, manager, QUIT),
        "unanswered: the Quit"
    );
    swi_number(&mut s, task_manager::SHUTDOWN, &[0]).expect("shut down");
    let (_, pre_quit) = poll(&mut s, NULLS_MASKED).expect("a message");
    assert_eq!(pre_quit[4], PRE_QUIT);
    send(&mut s, ACKNOWLEDGE, 24, pre_quit[2], PRE_QUIT, manager).expect("answered");
    assert_eq!(drained(&mut s), [], "an answer stops the quit");
    s.kernel
        .os()
        .write_words(BLOCK, &[0, 0, 0, 0, 0, 0, 0x1FC])
        .expect("a key");
    swi_number(&mut s, wimp::SEND_MESSAGE, &[KEY_PRESSED, BLOCK, manager]).expect("sent");
    assert_eq!(
        drained(&mut s),
        [PRE_QUIT, QUIT],
        "Ctrl-Shift-F12 restarts it"
    );
}

#[test]
fn the_task_manager_starts_its_command_once_its_caller_polls() {
    let mut desk = Desk::new();
    let child = desk.command_for(CHILD);
    desk.start(&format!(
        "\
DIM B% 256,M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Starter\",M% TO ,H%:PROClog(1,1,H%,0)
SYS\"TaskManager_StartTask\",\"{child}\" TO C%:PROClog(1,2,0,0)
SYS\"Wimp_Poll\",1,B% TO E%:PROClog(1,3,0,0)
SYS\"Wimp_CloseDown\",H%,&4B534154
END
"
    ));
    desk.run();
    assert!(desk.all_over());
    let log = desk.log();
    let child_at = log
        .iter()
        .position(|&(task, noted, ..)| (task, noted) == (2, 1))
        .expect("the child ran");
    let starter_went_on = log
        .iter()
        .position(|&entry| entry == (1, 2, 0, 0))
        .expect("the starter went on");
    assert!(starter_went_on < child_at, "{log:x?}");
}

/// A task that broadcasts the Filer's messages, and one the Filer does not
/// act on, then logs each message it is given: its reason, action and
/// reference.
const FILER_SENDER: &str = "\
DIM B% 256,M% 16,S% 256:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Opener\",M% TO ,H%
PROCsend(17,&400,28,\"HostFS:$.Shown\")
PROCsend(17,&402,45,\"HostFS:$.Shown.Deeper\")
PROCsend(18,&400,28,\"HostFS:$.Missing\")
PROCsend(17,&401,28,\"HostFS:$.Shown\")
PROCsend(17,&400,28,\"HostFS:$.a\"\"b c\")
FOR I%=1 TO 12:SYS\"Wimp_Poll\",0,B% TO E%
IF E%>=17 AND E%<=19 THEN PROClog(1,E%,B%!16,B%!8)
NEXT
SYS\"Wimp_CloseDown\",H%,&4B534154
END
DEF PROCsend(r%,a%,n%,n$):$(S%+n%)=n$:!S%=(n%+LEN n$+1+3) AND NOT 3
S%!12=0:S%!16=a%:SYS\"Wimp_SendMessage\",r%,S%,0:PROClog(1,&50,a%,S%!8):ENDPROC
";

#[test]
fn the_filer_shows_what_its_messages_broadcast_name_and_acknowledges_none() {
    let tree = Tree::new()
        .dir(DISC)
        .dir(&format!("{DISC}/Shown"))
        .dir(&format!("{DISC}/Shown/Deeper"));
    let mut desk = Desk::on(&tree);
    let asked = answering(&desk.s, 0);
    desk.start(FILER_SENDER);
    desk.run();
    assert!(desk.all_over());
    let refs: Vec<u32> = desk.log()[..5].iter().map(|&(.., my_ref)| my_ref).collect();
    let given: Vec<(u32, u32, u32)> = desk.log()[5..]
        .iter()
        .filter(|&&(_, _, action, _)| action & !3 == 0x400)
        .map(|&(_, reason, action, my_ref)| (reason, action, my_ref))
        .collect();
    assert_eq!(
        given,
        [
            (USER_MESSAGE, 0x400, refs[0]),
            (USER_MESSAGE, 0x402, refs[1]),
            (RECORDED, 0x400, refs[2]),
            (ACKNOWLEDGE, 0x400, refs[2]),
            (USER_MESSAGE, 0x401, refs[3]),
            (USER_MESSAGE, 0x400, refs[4]),
        ],
        "every task given each, its sender too, the recorded one bounced"
    );
    assert_eq!(
        desk.s.revealed(),
        [(0, b"Shown".to_vec()), (0, b"Shown.Deeper".to_vec())],
        "each shown as Filer_OpenDir shows it, Message_FilerCloseDir closing nothing"
    );
    let boxes = asked.borrow();
    let said: Vec<&[u8]> = boxes.iter().map(|shown| shown.message.as_slice()).collect();
    assert_eq!(
        said,
        [
            &b"File 'HostFS::Disc.$.Missing' not found"[..],
            b"File name 'HostFS:$.a\"b' not recognised"
        ],
        "FileSwitch's refusal of each name, as the message gave it"
    );
    assert!(boxes.iter().all(|shown| shown.task == b"Filer"));
}

#[test]
fn a_filer_message_the_queue_has_no_room_for_asks_the_filer_for_nothing() {
    let mut s = wimp_session();
    initialise(&mut s, "Fills", Some(&[]));
    s.kernel
        .os()
        .write_bytes(BLOCK + 28, b"$\0")
        .expect("its name");
    assert!(send(&mut s, USER_MESSAGE, 32, 0, 0x400, 0).is_ok());
    let start = s.kernel.os().take_start().map(|start| start.line);
    assert_eq!(start.as_deref(), Some(&b"%Filer_OpenDir \"$\""[..]));
    let filled = (0..SENDS_MOST).any(|_| send(&mut s, USER_MESSAGE, 24, 0, OURS, 0).is_err());
    assert!(filled);
    assert!(send(&mut s, USER_MESSAGE, 32, 0, 0x400, 0).is_err());
    assert!(
        s.kernel.os().take_start().is_none(),
        "the start let go with the message"
    );
}

/// A task that has `Filer_Action` do `operation` with `options` and
/// `given` to `leaves` of `Src`, then waits, polling for no null events,
/// for it to close down.
fn action_client(leaves: &[&str], operation: u32, options: u32, given: &str) -> String {
    let mut sends = String::new();
    for leaf in leaves {
        writeln!(
            sends,
            "PROCstr(\"{leaf}\"):SYS\"FilerAction_SendSelectedFile\",F%,S%"
        )
        .expect("written");
    }
    format!(
        "\
DIM B% 256,M% 16,S% 256:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Client\",M% TO ,H%
SYS\"Wimp_StartTask\",\"Filer_Action\" TO F%:PROClog(1,1,F%,0)
PROCstr(\"HostFS:$.Src\"):SYS\"FilerAction_SendSelectedDirectory\",F%,S%
{sends}PROCstr(\"{given}\"):SYS\"FilerAction_SendStartOperation\",F%,{operation},{options},S%,LEN\"{given}\"+1
REPEAT:SYS\"Wimp_Poll\",1,B% TO E%:UNTIL E%=17 AND B%!16=&400C3 AND B%!4=F%
PROClog(1,2,0,0)
SYS\"Wimp_CloseDown\",H%,&4B534154
END
DEF PROCstr(s$):$S%=s$:?(S%+LEN s$)=0:ENDPROC
"
    )
}

/// `Filer_Action`'s open window: its handle and title.
fn action_window(desk: &mut Desk) -> Option<(u32, String)> {
    let mut os = desk.s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Window Manager");
    let mut found = None;
    (desktop.windows)(&mut os, &mut |view| {
        found = Some((
            view.handle,
            String::from_utf8_lossy(view.title).into_owned(),
        ));
    });
    found
}

/// Select pressed on button `place` of the window's row of `count`.
fn press_button(desk: &mut Desk, window: u32, place: i32, count: i32) {
    let x = 800 * (2 * place + 1) / (2 * count) / 2;
    for buttons in [4, 0] {
        desk.input(tairix_riscos_kernel::input::InputEvent::Over {
            window,
            x,
            y: 112,
            buttons,
        });
    }
}

fn action_disc() -> Tree {
    Tree::new()
        .dir(DISC)
        .dir(&format!("{DISC}/Src"))
        .dir(&format!("{DISC}/Src/Sub"))
        .dir(&format!("{DISC}/Dst"))
        .file(&format!("{DISC}/Src/A,fff"), b"first file")
        .file(&format!("{DISC}/Src/Sub/C,ffd"), &vec![7; 70_000])
}

/// What FileSwitch says of `name` in `desk`'s session: its kind, type,
/// length and attributes.
fn object(desk: &mut Desk, name: &str) -> (u32, Option<u32>, u32, u32) {
    let mut os = desk.s.kernel.os();
    os.with_text(name.as_bytes(), 0, |os, at| {
        let mut regs = Regs::default();
        regs.r[..2].copy_from_slice(&[17, at]);
        os.perform(
            tairix_riscos_kernel::swi::X | tairix_riscos_kernel::swi::os::FILE,
            &mut regs,
        )?;
        Ok((
            regs.r[0],
            tairix_riscos_kernel::filing::fs::stamp::type_of(regs.r[2]),
            regs.r[4],
            regs.r[5],
        ))
    })
    .expect("read")
}

#[test]
fn filer_action_copies_what_filer_swis_hand_it_and_closes_down() {
    let tree = action_disc();
    let mut desk = Desk::on(&tree);
    desk.start(&action_client(&["A", "Sub"], 0, 0, "HostFS:$.Dst"));
    desk.run();
    assert!(desk.all_over(), "{:x?}", desk.log());
    assert_eq!(
        desk.log().last(),
        Some(&(1, 2, 0, 0)),
        "the client saw it close down"
    );
    assert_eq!(
        object(&mut desk, "HostFS:$.Dst.A"),
        object(&mut desk, "HostFS:$.Src.A")
    );
    assert_eq!(
        object(&mut desk, "HostFS:$.Dst.A").1,
        Some(0xFFF),
        "its type kept"
    );
    assert_eq!(
        object(&mut desk, "HostFS:$.Dst.Sub.C"),
        (
            1,
            Some(0xFFD),
            70_000,
            object(&mut desk, "HostFS:$.Src.Sub.C").3
        ),
        "a file larger than a chunk, copied a chunk a poll"
    );
    assert_eq!(
        tree.bytes(&format!("{DISC}/Dst/A")).as_deref(),
        Some(&b"first file"[..])
    );
    assert_eq!(
        object(&mut desk, "HostFS:$.Src.A").0,
        1,
        "a copy keeps its source"
    );
}

#[test]
fn filer_action_moves_by_copying_and_deletes() {
    let tree = action_disc();
    let mut desk = Desk::on(&tree);
    desk.start(&action_client(&["A", "Sub"], 6, 0, "HostFS:$.Dst"));
    desk.run();
    assert_eq!(object(&mut desk, "HostFS:$.Dst.Sub.C").2, 70_000);
    assert_eq!(
        (
            object(&mut desk, "HostFS:$.Src.Sub").0,
            object(&mut desk, "HostFS:$.Src.A").0
        ),
        (0, 0),
        "the sources gone"
    );
    let tree = action_disc();
    let mut desk = Desk::on(&tree);
    desk.start(&action_client(&["A", "Sub"], 2, 0, ""));
    desk.run();
    assert_eq!(
        tree.names(&format!("{DISC}/Src")),
        Vec::<String>::new(),
        "both deleted"
    );
}

#[test]
fn filer_action_renames_what_it_is_handed_into_another_directory() {
    let tree = action_disc();
    let mut desk = Desk::on(&tree);
    desk.start(&action_client(&["A", "Sub"], 1, 0, "HostFS:$.Dst"));
    desk.run();
    assert_eq!(object(&mut desk, "HostFS:$.Dst.A").2, 10);
    assert_eq!(object(&mut desk, "HostFS:$.Dst.Sub.C").2, 70_000);
    assert_eq!(
        tree.names(&format!("{DISC}/Src")),
        Vec::<String>::new(),
        "both gone from where they were"
    );
}

/// A task that sends itself the selection `FilerSWIs` makes: a directory,
/// leaves that fill a message and one more, an operation, one too long, and
/// a directory to every task; then logs what it is given.
const SELECTION_SENDER: &str = "\
DIM B% 256,M% 16,S% 256:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Sender\",M% TO ,H%
PROCstr(\"HostFS:$.Dir\"):SYS\"FilerAction_SendSelectedDirectory\",H%,S%
FOR I%=1 TO 24:PROCstr(\"Leaf\"+RIGHT$(\"0000\"+STR$I%,5)):SYS\"FilerAction_SendSelectedFile\",H%,S%:NEXT
!S%=&1234:SYS\"FilerAction_SendStartOperation\",H%,5,3,S%,4
SYS\"XFilerAction_SendStartOperation\",H%,5,3,S%,229 TO R%;V%:PROClog(1,&EE,V% AND 1,!R%)
PROCstr(\"X\"):SYS\"FilerAction_SendSelectedDirectory\",0,S%
REPEAT:SYS\"Wimp_Poll\",1,B% TO E%:IF E%=17 AND (B%!16 AND &FF00)=&400 THEN PROClog(1,B%!16,!B%,B%!20)
UNTIL E%=17 AND B%!16=&403 AND B%?20=ASC\"X\"
SYS\"Wimp_CloseDown\",H%,&4B534154
END
DEF PROCstr(s$):$S%=s$:?(S%+LEN s$)=0:ENDPROC
";

#[test]
fn filer_swis_send_the_selection_as_risc_os_5_30_lays_it_out() {
    let mut desk = Desk::new();
    desk.start(SELECTION_SENDER);
    desk.run();
    assert!(desk.all_over(), "{:x?}", desk.log());
    let word = |text: &[u8]| u32::from_le_bytes(text[..4].try_into().expect("a word"));
    assert_eq!(
        desk.log(),
        [
            (1, 0xEE, 1, tairix_riscos_kernel::error::BUFFER_OVERFLOW.number),
            (1, 0x403, 36, word(b"Host")),
            (1, 0x404, 252, word(b"Leaf")),
            (1, 0x404, 32, word(b"Leaf")),
            (1, 0x405, 32, 5),
            (1, 0x403, 24, u32::from(b'X')),
        ],
        "the directory at once; the leaves that fill a message when the next would not fit, the rest \
         before the operation; nothing for information no message holds; R0 nought to every task"
    );
}

#[test]
fn filer_action_counts_and_stays_until_its_ok_is_pressed() {
    let mut desk = Desk::on(&action_disc());
    desk.start(&action_client(&["A", "Sub"], 5, 0, ""));
    desk.run();
    let (window, title) = action_window(&mut desk).expect("a count's window stays");
    assert_eq!(title, "Counting - Finished");
    assert_ne!(desk.log().last(), Some(&(1, 2, 0, 0)), "still there");
    press_button(&mut desk, window, 0, 1);
    desk.run();
    assert!(desk.all_over());
    assert_eq!(action_window(&mut desk), None);
}

#[test]
fn filer_action_asks_before_each_object_where_it_confirms() {
    let tree = action_disc();
    let mut desk = Desk::on(&tree);
    desk.start(&action_client(&["A", "Sub"], 0, 2, "HostFS:$.Dst"));
    desk.run();
    let (window, title) = action_window(&mut desk).expect("asking");
    assert_eq!(title, "Copying - Confirm");
    press_button(&mut desk, window, 1, 4);
    desk.run();
    assert_eq!(
        action_window(&mut desk).map(|(_, title)| title).as_deref(),
        Some("Copying - Confirm")
    );
    press_button(&mut desk, window, 3, 4);
    desk.run();
    assert!(
        desk.all_over(),
        "All asked no more: {:?}",
        action_window(&mut desk)
    );
    assert_eq!(
        (
            object(&mut desk, "HostFS:$.Dst.A").0,
            object(&mut desk, "HostFS:$.Dst.Sub.C").0
        ),
        (0, 1),
        "A passed over, then Sub and what it holds copied unasked"
    );
}

/// The leaves each of [`OVERFILLING_CLIENT`]'s selections carries.
const SELECTED_LEAVES: u32 = 116;
/// A task that sends `Filer_Action` selections of [`SELECTED_LEAVES`]
/// leaves until a send fails, logging how many it sent.
const OVERFILLING_CLIENT: &str = "\
DIM B% 256,M% 256,S% 4:S%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Client\",S% TO ,H%
SYS\"Wimp_StartTask\",\"Filer_Action\" TO F%:PROClog(1,1,F%,0)
M%!0=256:M%!12=0:M%!16=&404
FOR I%=20 TO 250 STEP 2:M%?I%=97:M%?(I%+1)=32:NEXT:M%!252=0
N%=0
REPEAT:SYS\"XWimp_SendMessage\",17,M%,F% TO ;V%:N%+=1
IF (V% AND 1)=0 THEN SYS\"Wimp_Poll\",0,B%
UNTIL (V% AND 1)<>0 OR N%>1000
PROClog(1,2,N%,0)
SYS\"Wimp_CloseDown\",H%,&4B534154
END
";

/// Told more leaves than it keeps, `Filer_Action` fails with no memory for
/// them and ends with that error, nothing having called the routine it met
/// it in.
#[test]
fn filer_action_told_more_leaves_than_it_keeps_ends_with_its_error() {
    let mut desk = Desk::new();
    desk.start(OVERFILLING_CLIENT);
    desk.run();
    assert!(desk.all_over());
    let log = desk.log();
    assert_eq!(log.len(), 2, "{log:?}");
    let sent = log[1].2;
    assert_eq!(
        sent,
        ((1 << 16) + 1_u32).div_ceil(SELECTED_LEAVES) + 1,
        "the sends it took, its bound passed in the last, then the one to a task gone"
    );
    let expected = {
        let mut os = desk.s.kernel.os();
        let Fail::Error(block) = os.no_memory() else {
            panic!("an error");
        };
        refusal(&mut os, block).0
    };
    assert_eq!(desk.failures, [expected]);
}

#[test]
fn filer_action_stops_at_an_error_to_be_skipped() {
    let tree = action_disc();
    let mut desk = Desk::on(&tree);
    desk.start(&action_client(&["Nowhere", "A"], 2, 0, ""));
    desk.run();
    let (window, title) = action_window(&mut desk).expect("stopped");
    assert_eq!(title, "Deleting - Stopped");
    press_button(&mut desk, window, 1, 3);
    desk.run();
    assert!(desk.all_over());
    assert_eq!(object(&mut desk, "HostFS:$.Src.A").0, 0, "the rest deleted");
}

#[test]
fn filer_action_leaves_a_locked_object_and_says_so_at_its_end() {
    let tree = action_disc();
    let mut desk = Desk::on(&tree);
    let mut os = desk.s.kernel.os();
    os.with_text(b"HostFS:$.Src.A", 0, |os, at| {
        let mut regs = Regs::default();
        regs.r[..6].copy_from_slice(&[4, at, 0, 0, 0, 8]);
        os.perform(tairix_riscos_kernel::swi::os::FILE, &mut regs)
    })
    .expect("locked");
    desk.start(&action_client(&["A", "Sub"], 2, 0, ""));
    desk.run();
    let (window, title) = action_window(&mut desk).expect("a locked object kept is said");
    assert_eq!(title, "Deleting - Finished");
    assert_eq!(
        (
            object(&mut desk, "HostFS:$.Src.A").0,
            object(&mut desk, "HostFS:$.Src.Sub").0
        ),
        (1, 0)
    );
    press_button(&mut desk, window, 0, 1);
    desk.run();
    assert!(desk.all_over());
}

#[test]
fn filer_action_finds_an_object_and_goes_on_when_asked() {
    let mut desk = Desk::on(&action_disc());
    desk.start(&action_client(&["A", "Sub"], 9, 0, "c"));
    desk.run();
    let (window, title) = action_window(&mut desk).expect("found");
    assert_eq!(title, "Searching - Found", "a name matched in either case");
    press_button(&mut desk, window, 3, 4);
    desk.run();
    assert!(desk.all_over(), "nothing more found, the task ends unseen");
}

#[test]
fn filer_action_refuses_to_copy_a_directory_into_itself() {
    let tree = action_disc();
    let mut desk = Desk::on(&tree);
    desk.start(&action_client(&["Sub"], 0, 0, "HostFS:$.src.SUB"));
    desk.run();
    let (window, title) = action_window(&mut desk).expect("stopped");
    assert_eq!(title, "Copying - Stopped");
    press_button(&mut desk, window, 0, 3);
    desk.run();
    assert!(desk.all_over());
    assert_eq!(
        tree.names(&format!("{DISC}/Src/Sub")),
        ["C,ffd"],
        "nothing copied"
    );
}

#[test]
fn filer_action_refuses_a_copy_into_itself_whatever_the_case_of_its_latin_letters() {
    let tree = action_disc().dir(&format!("{DISC}/Src/Café"));
    let mut desk = Desk::on(&tree);
    // Copy (0) of `Café` into `src.CAFÉ.Sub`, the names in Latin-1.
    let client = "\
DIM B% 256,M% 16,S% 256:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Client\",M% TO ,H%
SYS\"Wimp_StartTask\",\"Filer_Action\" TO F%:PROClog(1,1,F%,0)
PROCstr(\"HostFS:$.Src\"):SYS\"FilerAction_SendSelectedDirectory\",F%,S%
PROCstr(\"Caf\"+CHR$233):SYS\"FilerAction_SendSelectedFile\",F%,S%
G$=\"HostFS:$.src.CAF\"+CHR$201+\".Sub\":PROCstr(G$):SYS\"FilerAction_SendStartOperation\",F%,0,0,S%,LEN G$+1
REPEAT:SYS\"Wimp_Poll\",1,B% TO E%:UNTIL E%=17 AND B%!16=&400C3 AND B%!4=F%
SYS\"Wimp_CloseDown\",H%,&4B534154
END
DEF PROCstr(s$):$S%=s$:?(S%+LEN s$)=0:ENDPROC
";
    desk.start(client);
    desk.run();
    let (_, title) = action_window(&mut desk).expect("stopped");
    assert_eq!(
        title, "Copying - Stopped",
        "refused before any of it is done"
    );
    assert!(
        tree.names(&format!("{DISC}/Src/Café")).is_empty(),
        "nothing copied into it"
    );
}

#[test]
fn filer_action_sets_access_and_type_and_stamps() {
    let tree = action_disc();
    let mut desk = Desk::on(&tree);
    desk.start(&action_client(&["A"], 4, 0, "\x01\x02"));
    desk.run();
    assert_eq!(
        object(&mut desk, "HostFS:$.Src.A").1,
        Some(0x201),
        "the word the information gives"
    );
    let tree = action_disc();
    let mut desk = Desk::on(&tree);
    desk.start(&action_client(&["Sub"], 3, 16, "!"));
    desk.run();
    assert_eq!(
        object(&mut desk, "HostFS:$.Src.Sub.C").3,
        0x21,
        "recursing into the directory"
    );
}

#[test]
fn a_broadcast_reaches_the_tasks_alive_when_it_is_given() {
    let mut desk = Desk::new();
    desk.start(
        "\
DIM B% 256,M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"A\",M% TO ,H%
B%!0=24:B%!12=0:B%!16=&4A301:SYS\"Wimp_SendMessage\",17,B%,0
FOR J%=1 TO 200000:NEXT
REPEAT:SYS\"Wimp_Poll\",1,B% TO E%:IF B%!16=&4A301 THEN PROClog(1,17,B%!16,0)
UNTIL B%!16=&400C3
SYS\"Wimp_CloseDown\",H%,&4B534154
END
",
    );
    desk.start(
        "\
DIM B% 256,M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"B\",M% TO ,H%
REPEAT:SYS\"Wimp_Poll\",1,B% TO E%:IF B%!16=&4A301 THEN PROClog(2,17,B%!16,0)
UNTIL B%!16=&4A301
SYS\"Wimp_CloseDown\",H%,&4B534154
END
",
    );
    desk.run();
    assert!(desk.all_over());
    assert_eq!(
        desk.log(),
        [(1, 17, 0x4A301, 0), (2, 17, 0x4A301, 0)],
        "the second task came after the broadcast was sent, before it was given"
    );
}

#[test]
fn a_task_adds_and_removes_the_messages_it_takes() {
    let mut s = wimp_session();
    let task = initialise(&mut s, "Probe", None);
    s.kernel.os().write_words(LIST, &[OURS, 0]).expect("a list");
    swi_number(&mut s, wimp::ADD_MESSAGES, &[LIST]).expect("added");
    send(&mut s, USER_MESSAGE, 24, 0, OURS, task).expect("sent");
    send(&mut s, USER_MESSAGE, 24, 0, OURS + 1, task).expect("sent");
    assert_eq!(drained(&mut s), [OURS], "to a task that gave no list");
    swi_number(&mut s, wimp::REMOVE_MESSAGES, &[LIST]).expect("removed");
    send(&mut s, USER_MESSAGE, 24, 0, OURS, task).expect("sent");
    send(&mut s, USER_MESSAGE, 20, 0, QUIT, task).expect("sent");
    assert_eq!(drained(&mut s), [QUIT]);
    s.kernel.os().launch_context().expect("another context");
    application_slot_of(&mut s.kernel, SLOT_BYTES, Bits::Bit32);
    assert_eq!(
        swi_number(&mut s, wimp::ADD_MESSAGES, &[LIST]).map(drop),
        Err(NOT_HERE),
        "no task's"
    );
    assert_eq!(
        swi_number(&mut s, wimp::REMOVE_MESSAGES, &[LIST]).map(drop),
        Err(NOT_HERE)
    );
}

#[test]
fn a_task_s_slot_grows_and_shrinks_in_whole_pages_and_every_task_is_told() {
    let mut s = wimp_session();
    let task = initialise(&mut s, "Probe", Some(&[]));
    drained(&mut s);
    let slot = swi_number(&mut s, wimp::SLOT_SIZE, &[u32::MAX, u32::MAX])
        .expect("read")
        .r[0];
    // An active object in application space, as a C program's is: the Wimp
    // changes the slot as its own, as RISC OS 5's does.
    swi_number(&mut s, 0x40, &[15, 0x9000]).expect("the active object set");
    let grown = swi_number(&mut s, wimp::SLOT_SIZE, &[slot + 0x1_0001, u32::MAX]).expect("grown");
    assert_eq!(grown.r[0], slot + 0x1_1000, "whole pages");
    assert_eq!(
        swi_number(&mut s, 0x40, &[15]).map(|r| r.r[1]),
        Ok(0x9000),
        "the active object put back"
    );
    assert_eq!(
        memory_limit(&mut s),
        0x8000 + slot + 0x1_1000,
        "the limit follows it"
    );
    let (reason, words) = poll(&mut s, NULLS_MASKED).expect("told");
    assert_eq!(
        (reason, words[1], words[4], words[5], words[6]),
        (USER_MESSAGE, task, SLOT_SIZE, slot + 0x1_1000, FIRST_NEXT)
    );
    swi_number(&mut s, wimp::SLOT_SIZE, &[u32::MAX, 0x9_0000]).expect("next set");
    assert_eq!(
        drained(&mut s),
        Vec::<u32>::new(),
        "the next slot's change is told to no one"
    );
    let shrunk = swi_number(&mut s, wimp::SLOT_SIZE, &[slot, u32::MAX]).expect("shrunk");
    assert_eq!(shrunk.r[0], slot);
    assert_eq!(drained(&mut s), [SLOT_SIZE]);
    let refused = swi_number(&mut s, wimp::SLOT_SIZE, &[0x7FFF_F000, u32::MAX]).expect("asked");
    assert_eq!(refused.r[0], slot, "what the machine cannot give leaves it");
    assert_eq!(drained(&mut s), Vec::<u32>::new());
}

#[test]
fn a_task_whose_memory_limit_is_not_its_slot_s_end_keeps_its_slot() {
    let mut s = wimp_session();
    initialise(&mut s, "Probe", Some(&[]));
    drained(&mut s);
    let slot = swi_number(&mut s, wimp::SLOT_SIZE, &[u32::MAX, u32::MAX])
        .expect("read")
        .r[0];
    swi_number(&mut s, 0x40, &[0, 0x8000 + slot - 0x1_0000]).expect("the limit lowered");
    let asked = swi_number(&mut s, wimp::SLOT_SIZE, &[slot + 0x1_0000, u32::MAX]).expect("asked");
    assert_eq!(
        asked.r[0],
        slot - 0x1_0000,
        "the limit's extent, as RISC OS 5 answers"
    );
    assert_eq!(
        memory_limit(&mut s),
        0x8000 + slot - 0x1_0000,
        "left as it was"
    );
    assert_eq!(drained(&mut s), Vec::<u32>::new());
}

/// A task registering a pre-filter that counts its calls and notes their
/// mask and task, and a post-filter that counts its own and claims message
/// &4A0FE, then sending itself three messages.
const FILTERED: &str = "\
DIM B% 256,M% 16:M%!0=0
SYS\"OS_Module\",6,,,512 TO ,,C%:FOR J%=0 TO 508 STEP 4:C%!J%=0:NEXT:C%!36=&4A0FE
FOR pass%=0 TO 2 STEP 2:P%=C%+64:[OPT pass%
.pre LDR R3,[R12]:ADD R3,R3,#1:STR R3,[R12]:STR R0,[R12,#4]:STR R2,[R12,#8]:MOV PC,R14
.post LDR R3,[R12,#16]:ADD R3,R3,#1:STR R3,[R12,#16]:STR R0,[R12,#20]
CMP R0,#17:LDREQ R3,[R1,#16]:LDREQ R4,[R12,#36]:CMPEQ R3,R4:MVNEQ R0,#0:MOV PC,R14
]:NEXT
SYS\"Wimp_Initialise\",310,&4B534154,\"A\",M% TO ,H%
REPEAT:SYS\"Wimp_Poll\",0,B% TO E%:UNTIL E%=0
SYS\"Wimp_RegisterFilter\",0,pre,C%
SYS\"Wimp_RegisterFilter\",1,post,C%
FOR J%=0 TO 2:B%!0=24:B%!12=0:B%!16=(&4A0FD)+J%:SYS\"Wimp_SendMessage\",17,B%,H%:NEXT
REPEAT:SYS\"Wimp_Poll\",0,B% TO E%:IF E%=17 THEN PROClog(1,17,B%!16,0)
UNTIL E%=0
PROClog(1,1,C%!0,C%!4):PROClog(1,2,C%!8,H% AND &FFFF):PROClog(1,3,C%!16,C%!20)
SYS\"Wimp_RegisterFilter\",0,0,C%:SYS\"Wimp_RegisterFilter\",1,0,C%
B%!0=24:B%!12=0:B%!16=&4A0FE:SYS\"Wimp_SendMessage\",17,B%,H%
REPEAT:SYS\"Wimp_Poll\",0,B% TO E%:IF E%=17 THEN PROClog(1,17,B%!16,0)
UNTIL E%=0
PROClog(1,4,C%!0,C%!16)
SYS\"XWimp_RegisterFilter\",6,0,0 TO A%;F%:PROClog(1,5,!A%,F% AND 1)
SYS\"Wimp_CloseDown\",H%,&4B534154
END
";

/// A task that registers six Filter Manager filters of its own, each a few
/// words that log their number, R0 and R2, steps through probe 69 of genuine
/// RISC OS, and logs, after each step's poll, its reason and how many were
/// called as step noted 0, then each filter called, its number and R0.
const FILTER_MANAGED: &str = "\
ON ERROR PROClog(9,ERL,ERR,0):END
DIM B% 256,M% 16:M%!0=0
SYS\"OS_Module\",6,,,2048 TO ,,F%:!F%=0
FOR K%=1 TO 6:C%=F%+1024+K%*64:N%=F%+1600+K%*8:$N%=\"F\"+STR$K%
C%!0=&E92D4018:C%!4=&E59C3000:C%!8=&E28C4004:C%!12=&E0844203:C%!16=&E3A0E000+K%
C%!20=&E8844005:C%!24=&E2833001:C%!28=&E58C3000:C%!32=&E1A00000:C%!36=&E8BD8018
IF K%=5 THEN C%!32=&E3E00000
IF K%=6 THEN C%!32=&E3800802
NEXT:SYS\"OS_SynchroniseCodeAreas\",0
SYS\"Wimp_Initialise\",310,&4B534154,\"A\",M% TO ,H%
REPEAT:SYS\"Wimp_Poll\",0,B% TO E%:UNTIL E%=0
SYS\"Filter_RegisterPreFilter\",FNn(1),FNc(1),F%,H%
SYS\"Filter_RegisterPreFilter\",FNn(2),FNc(2),F%,H%
SYS\"Filter_RegisterPostFilter\",FNn(3),FNc(3),F%,H%,0
SYS\"Filter_RegisterPostFilter\",FNn(4),FNc(4),F%,H%,1
PROCpolled(1)
PROCsend:PROCpolled(2)
SYS\"Filter_RegisterPostFilter\",FNn(5),FNc(5),F%,H%,NOT (1<<17)
PROCsend:PROCpolled(3)
$(F%+1700)=\"F1\":SYS\"XFilter_DeRegisterPreFilter\",F%+1700,FNc(1),F%,H% TO A%;V%:PROClog(4,1,!A%,V% AND 1)
SYS\"Filter_DeRegisterPreFilter\",FNn(1),FNc(1),F%,H%
SYS\"Filter_DeRegisterPreFilter\",FNn(2),FNc(2),F%,H%
SYS\"Filter_DeRegisterPostFilter\",FNn(3),FNc(3),F%,H%,0
SYS\"Filter_DeRegisterPostFilter\",FNn(4),FNc(4),F%,H%,1
SYS\"Filter_DeRegisterPostFilter\",FNn(5),FNc(5),F%,H%,NOT (1<<17)
SYS\"Filter_RegisterPreFilter\",FNn(6),FNc(6),F%,0
PROCsend:PROCpolled(5)
SYS\"Filter_DeRegisterPreFilter\",FNn(6),FNc(6),F%,0
PROCpolled(6)
SYS\"Wimp_CloseDown\",H%,&4B534154
END
DEF FNc(k%)=F%+1024+k%*64
DEF FNn(k%)=F%+1600+k%*8
DEF PROCsend:B%!0=24:B%!12=0:B%!16=&4A0F0:SYS\"Wimp_SendMessage\",17,B%,H%:ENDPROC
DEF PROCpolled(n%):LOCAL i%:!F%=0:SYS\"Wimp_Poll\",0,B% TO E%
PROClog(n%,0,E%,!F%):IF !F%=0 THEN ENDPROC
FOR i%=0 TO !F%-1:PROClog(n%,1+i%,F%!(12+i%*16),F%!(4+i%*16)):NEXT:ENDPROC
";

#[test]
fn the_filter_manager_calls_its_filters_as_genuine_risc_os_calls_them() {
    let mut desk = Desk::new();
    desk.start(FILTER_MANAGED);
    desk.run();
    assert!(desk.all_over());
    let log = desk.log();
    let step = |n: u32| -> Vec<(u32, u32)> {
        log.iter()
            .filter(|&&(task, ..)| task == n)
            .map(|&(_, _, a, b)| (a, b))
            .collect()
    };
    let null = 0;
    let message = USER_MESSAGE;
    assert_eq!(
        step(1),
        [(null, 3), (2, 0), (1, 0), (3, 0)],
        "the newest first; 4 leaves nulls out"
    );
    assert_eq!(
        step(2),
        [(message, 4), (2, 0), (1, 0), (4, message), (3, message)]
    );
    assert_eq!(
        step(3),
        [
            (null, 6),
            (2, 0),
            (1, 0),
            (5, message),
            (4, message),
            (3, message),
            (3, null)
        ],
        "a claim stops none, and the poll goes on to the next event"
    );
    assert_eq!(
        step(4),
        [(0x605, 1)],
        "only the name pointer registered lets one go"
    );
    assert_eq!(
        step(5),
        [(null, 1), (6, 0)],
        "every task's: the message masked, and lost"
    );
    assert_eq!(step(6), [(null, 0)], "every one let go");
}

/// A window at (200, 200) to (600, 500) on the screen, its work area from
/// (0, -400) to (400, 0) light grey, with a filled icon at (20, -120) and an
/// unfilled one at (20, -260), each 100 by 40: made and opened as `V%`.
const FILTERED_WINDOW: &str = "\
D%!0=200:D%!4=200:D%!8=600:D%!12=500:D%!16=0:D%!20=0:D%!24=-1:D%!28=&84000002
D%!32=&01070207:D%!36=&000C0103:D%!40=0:D%!44=-400:D%!48=400:D%!52=0
D%!56=&19:D%!60=0:D%!64=1:D%!68=0:$(D%+72)=\"A\":D%!84=2
D%!88=20:D%!92=-120:D%!96=120:D%!100=-80:D%!104=&07000039:$(D%+108)=\"Icon\"
D%!120=20:D%!124=-260:D%!128=120:D%!132=-220:D%!136=&07000019:$(D%+140)=\"Text\"
SYS\"Wimp_CreateWindow\",,D% TO V%
B%!0=V%:SYS\"Wimp_GetWindowState\",,B%:B%!28=-1:SYS\"Wimp_OpenWindow\",,B%
";

/// A task that registers the Wimp's copy, rectangle, post-rectangle and
/// post-icon filters itself, then redraws, updates, sets two icons' state
/// and copies a block, logging after each how many calls were logged.
const RECTANGLE_FILTERED: &str = "\
DIM B% 256,M% 16,D% 200:M%!0=0
{logger}SYS\"Wimp_Initialise\",310,&4B534154,\"A\",M% TO ,H%
REPEAT:SYS\"Wimp_Poll\",0,B% TO E%:UNTIL E%=0
PROClog(1,1,C%,H%)
SYS\"Wimp_RegisterFilter\",2,f2,C%:SYS\"Wimp_RegisterFilter\",3,f3,C%
SYS\"Wimp_RegisterFilter\",4,f4,C%:SYS\"Wimp_RegisterFilter\",5,f5,C%
{window}PROCpolled:PROClog(1,2,!C%,V%)
B%!0=V%:B%!4=0:B%!8=-400:B%!12=400:B%!16=0:SYS\"Wimp_UpdateWindow\",,B% TO R%
WHILE R%:SYS\"Wimp_GetRectangle\",,B% TO R%:ENDWHILE:PROClog(1,3,!C%,0)
B%!0=V%:B%!4=0:B%!8=0:B%!12=0:SYS\"Wimp_SetIconState\",,B%:PROClog(1,4,!C%,0)
B%!4=1:SYS\"Wimp_SetIconState\",,B%:PROClog(1,5,!C%,0)
SYS\"Wimp_BlockCopy\",V%,0,-300,100,-200,200,-300:PROClog(1,6,!C%,0)
FOR K%=2 TO 5:SYS\"Wimp_RegisterFilter\",K%,0,0:NEXT
PROCpolled:PROClog(1,7,!C%,0)
SYS\"Wimp_CloseDown\",H%,&4B534154
END
DEF PROCpolled:REPEAT:SYS\"Wimp_Poll\",0,B% TO E%:IF E%=1 THEN PROCredraw
UNTIL E%=0:ENDPROC
DEF PROCredraw:SYS\"Wimp_RedrawWindow\",,B% TO R%:WHILE R%:SYS\"Wimp_GetRectangle\",,B% TO R%:ENDWHILE:ENDPROC
";

/// A call's number, R0, R2 and the rectangle in R6 to R9.
fn told(call: &[u32; 12]) -> (u32, u32, u32, [i32; 4]) {
    let rect = [call[7], call[8], call[9], call[10]].map(u32::cast_signed);
    (call[0], call[1], call[3], rect)
}

#[test]
fn the_rectangle_filters_are_told_of_each_rectangle_as_risc_os_5_30_tells_them() {
    let mut desk = Desk::new();
    desk.start(
        &RECTANGLE_FILTERED
            .replace("{logger}", &logger(5))
            .replace("{window}", FILTERED_WINDOW),
    );
    desk.run();
    assert!(desk.all_over(), "{:x?}", desk.log());
    let log = desk.log();
    let mark = |n: u32| {
        log.iter()
            .find(|&&(_, noted, ..)| noted == n)
            .map(|&(_, _, a, b)| (a, b))
            .expect("marked")
    };
    let (logger, task) = mark(1);
    let (opened, window) = mark(2);
    let marks = [
        opened,
        mark(3).0,
        mark(4).0,
        mark(5).0,
        mark(6).0,
        mark(7).0,
    ];
    let calls = logged(&mut desk.s, logger);
    let low = task & 0xFFFF;
    let definition = window - 1;
    assert!(
        calls.iter().all(|call| call[11] == definition),
        "R10 the window's handle less one: {calls:x?}"
    );
    let stage = |from: u32, to: u32| -> Vec<(u32, u32, [i32; 4])> {
        calls[from as usize..to as usize]
            .iter()
            .map(|call| {
                let (kind, _, r2, rect) = told(call);
                (kind, r2, rect)
            })
            .collect()
    };
    let shown = [200, 200, 600, 500];
    assert_eq!(
        stage(0, marks[0]),
        [(3, low, shown), (4, low, shown), (5, low, shown)],
        "the opening's redraw: begun, its background, its icons"
    );
    assert_eq!(
        stage(marks[0], marks[1]),
        [(3, low, shown), (4, low, shown), (5, low, shown)],
        "an update, as RISC OS 5.30 tells of it"
    );
    let icon = [220, 380, 320, 420];
    assert_eq!(
        stage(marks[1], marks[2]),
        [(3, low, icon), (4, low, icon), (5, low, icon)],
        "a filled icon drawn at once"
    );
    assert_eq!(
        marks[3], marks[2],
        "an unfilled one left to its task, its filters let go before it drew"
    );
    let copy = &calls[marks[3] as usize..marks[4] as usize];
    assert_eq!(copy.len(), 1);
    assert_eq!(copy[0][0], 2, "the copy filter");
    assert_eq!(
        copy[0][3..11],
        [400, 200, 500, 300, 200, 200, 298, 298],
        "the destination, and the source to its last pixel"
    );
    assert_eq!(marks[5], marks[4], "nothing told once they are let go");
}

/// A task that registers the Wimp's copy filter, then scrolls, moves,
/// resizes and scrolls its window, logging after each how many calls were
/// logged.
const COPY_FILTERED: &str = "\
DIM B% 256,M% 16,D% 200:M%!0=0
{logger}SYS\"Wimp_Initialise\",310,&4B534154,\"A\",M% TO ,H%
REPEAT:SYS\"Wimp_Poll\",0,B% TO E%:UNTIL E%=0
PROClog(1,1,C%,H%)
SYS\"Wimp_RegisterFilter\",2,f1,C%
{window}PROCpolled:PROClog(1,2,!C%,V%)
PROCopen(200,200,600,500,0,-100):PROClog(1,3,!C%,0)
PROCopen(250,250,650,550,0,-100):PROClog(1,4,!C%,0)
PROCopen(250,250,550,500,0,-100):PROClog(1,5,!C%,0)
PROCopen(250,250,550,500,40,-150):PROClog(1,6,!C%,0)
SYS\"Wimp_RegisterFilter\",2,0,0
SYS\"Wimp_CloseDown\",H%,&4B534154
END
DEF PROCopen(a%,b%,c%,d%,x%,y%):B%!0=V%:B%!4=a%:B%!8=b%:B%!12=c%:B%!16=d%:B%!20=x%:B%!24=y%:B%!28=-1
SYS\"Wimp_OpenWindow\",,B%:PROCpolled:ENDPROC
DEF PROCpolled:REPEAT:SYS\"Wimp_Poll\",0,B% TO E%:IF E%=1 THEN PROCredraw
UNTIL E%=0:ENDPROC
DEF PROCredraw:SYS\"Wimp_RedrawWindow\",,B% TO R%:WHILE R%:SYS\"Wimp_GetRectangle\",,B% TO R%:ENDWHILE:ENDPROC
";

#[test]
fn the_copy_filter_is_told_of_each_copy_a_window_s_scroll_move_or_resize_makes() {
    let mut desk = Desk::new();
    desk.start(
        &COPY_FILTERED
            .replace("{logger}", &logger(1))
            .replace("{window}", FILTERED_WINDOW),
    );
    desk.run();
    assert!(desk.all_over(), "{:x?}", desk.log());
    let log = desk.log();
    let mark = |n: u32| {
        log.iter()
            .find(|&&(_, noted, ..)| noted == n)
            .map(|&(_, _, a, b)| (a, b))
            .expect("marked")
    };
    let (logger, _) = mark(1);
    let (opened, window) = mark(2);
    let calls = logged(&mut desk.s, logger);
    let marks = [opened, mark(3).0, mark(4).0, mark(5).0, mark(6).0];
    assert_eq!(marks[0], 0, "its opening copies nothing");
    let copies: Vec<[u32; 8]> = calls
        .iter()
        .map(|call| {
            assert_eq!((call[0], call[11]), (1, window - 1));
            call[3..11].try_into().expect("eight words")
        })
        .collect();
    let told = |from: u32, to: u32| copies[from as usize..to as usize].to_vec();
    assert_eq!(
        told(marks[0], marks[1]),
        [[200, 300, 600, 500, 200, 200, 598, 398]],
        "a scroll: what stays in view, moved up as the work area is"
    );
    assert_eq!(
        told(marks[1], marks[2]),
        [[248, 248, 652, 590, 198, 198, 600, 538]],
        "a move alone: the whole outline, its title bar and border with it"
    );
    assert_eq!(
        told(marks[2], marks[3]),
        [[250, 250, 550, 500, 250, 300, 548, 548]],
        "a resize: what of the work area stays, moved down with the top edge"
    );
    assert_eq!(
        told(marks[3], marks[4]),
        [[250, 300, 510, 500, 290, 250, 548, 448]],
        "a scroll each way"
    );
}

/// A task that registers Filter Manager rectangle filters: 1 its own, 2 every
/// task's, 3 another task's, a post-icon filter 4 and a copy filter 5 naming
/// a task it cannot choose; then redraws and copies, lets them go and draws
/// again.
const RECTANGLES_MANAGED: &str = "\
DIM B% 256,M% 16,D% 200:M%!0=0
{logger}FOR K%=1 TO 5:$(C%+2900+K%*8)=\"F\"+STR$K%:NEXT
SYS\"Wimp_Initialise\",310,&4B534154,\"A\",M% TO ,H%
REPEAT:SYS\"Wimp_Poll\",0,B% TO E%:UNTIL E%=0
PROClog(1,1,C%,H%)
SYS\"Filter_RegisterRectFilter\",FNn(1),f1,C%,H%
SYS\"Filter_RegisterRectFilter\",FNn(2),f2,C%,0
SYS\"Filter_RegisterPostRectFilter\",FNn(3),f3,C%,H% EOR 1
SYS\"Filter_RegisterPostIconFilter\",FNn(4),f4,C%,0
SYS\"Filter_RegisterCopyFilter\",FNn(5),f5,C%,H% EOR 1
{window}PROCpolled:PROClog(1,2,!C%,V%)
SYS\"Wimp_BlockCopy\",V%,0,-300,100,-200,200,-300:PROClog(1,3,!C%,0)
SYS\"Filter_DeRegisterRectFilter\",FNn(1),f1,C%,H%
SYS\"Filter_DeRegisterRectFilter\",FNn(2),f2,C%,0
SYS\"Filter_DeRegisterPostRectFilter\",FNn(3),f3,C%,H% EOR 1
SYS\"Filter_DeRegisterPostIconFilter\",FNn(4),f4,C%,0
SYS\"Filter_DeRegisterCopyFilter\",FNn(5),f5,C%,0
SYS\"Wimp_ForceRedraw\",V%,0,-400,400,0:PROCpolled
SYS\"Wimp_BlockCopy\",V%,0,-300,100,-200,200,-300:PROClog(1,4,!C%,0)
SYS\"Wimp_CloseDown\",H%,&4B534154
END
DEF FNn(k%)=C%+2900+k%*8
DEF PROCpolled:REPEAT:SYS\"Wimp_Poll\",0,B% TO E%:IF E%=1 THEN PROCredraw
UNTIL E%=0:ENDPROC
DEF PROCredraw:SYS\"Wimp_RedrawWindow\",,B% TO R%:WHILE R%:SYS\"Wimp_GetRectangle\",,B% TO R%:ENDWHILE:ENDPROC
";

#[test]
fn the_filter_manager_tells_its_rectangle_filters_the_window_and_its_copy_filters_every_copy() {
    let mut desk = Desk::new();
    desk.start(
        &RECTANGLES_MANAGED
            .replace("{logger}", &logger(5))
            .replace("{window}", FILTERED_WINDOW),
    );
    desk.run();
    assert!(desk.all_over(), "{:x?}", desk.log());
    let log = desk.log();
    let mark = |n: u32| {
        log.iter()
            .find(|&&(_, noted, ..)| noted == n)
            .map(|&(_, _, a, b)| (a, b))
            .expect("marked")
    };
    let (logger, task) = mark(1);
    let (drawn, window) = mark(2);
    let (copied, ended) = (mark(3).0, mark(4).0);
    let calls = logged(&mut desk.s, logger);
    let shown = [200, 200, 600, 500];
    let low = task & 0xFFFF;
    assert_eq!(
        calls[..drawn as usize].iter().map(told).collect::<Vec<_>>(),
        [
            (2, window, low, shown),
            (1, window, low, shown),
            (4, window, low, shown)
        ],
        "the newest first, R0 the window; another task's filter never told"
    );
    let copy = &calls[drawn as usize..copied as usize];
    assert_eq!(
        copy.iter()
            .map(|call| (call[0], call[1]))
            .collect::<Vec<_>>(),
        [(5, window)],
        "every copy, whatever task it named"
    );
    assert_eq!(copy[0][3..7], [400, 200, 500, 300]);
    assert_eq!(ended, copied, "every one let go, the Wimp's taken back");
}

/// Task A: a window titled from its own memory, "Alpha" at the same place
/// in its slot that task B holds "Bravo" in, its handle and the title's
/// place logged; it then draws as asked until told to stop.
const TITLED: &str = "\
HIMEM=HIMEM-256:T%=HIMEM:$T%=\"Alpha\"
DIM B% 256,M% 16,D% 200:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"A\",M% TO ,H%
D%!0=200:D%!4=200:D%!8=600:D%!12=500:D%!16=0:D%!20=0:D%!24=-1:D%!28=&84000002
D%!32=&01070207:D%!36=&000C0103:D%!40=0:D%!44=-400:D%!48=400:D%!52=0
D%!56=&119:D%!60=0:D%!64=1:D%!68=0:D%!72=T%:D%!76=-1:D%!80=16:D%!84=0
SYS\"Wimp_CreateWindow\",,D% TO V%
B%!0=V%:SYS\"Wimp_GetWindowState\",,B%:B%!28=-1:SYS\"Wimp_OpenWindow\",,B%
PROClog(1,1,V%,T%)
REPEAT:SYS\"Wimp_Poll\",1,B% TO E%
IF E%=1 THEN SYS\"Wimp_RedrawWindow\",,B% TO R%:WHILE R%:SYS\"Wimp_GetRectangle\",,B% TO R%:ENDWHILE
UNTIL FALSE
";

/// Task B: "Bravo" where A holds its title, then, once A has been told of
/// B's start and waits again, A's title bar redrawn; B then waits, so A is
/// told nothing that has it poll and read its title again.
const RETITLING: &str = "\
HIMEM=HIMEM-256:T%=HIMEM:$T%=\"Bravo\"
DIM B% 256,M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"B\",M% TO ,H%
REPEAT:SYS\"Wimp_Poll\",0,B% TO E%:UNTIL E%=0
IF L%!12<>T% THEN PROClog(2,9,L%!12,T%)
SYS\"Wimp_ForceRedraw\",L%!8,&4B534154,3:PROClog(2,1,0,0)
REPEAT:SYS\"Wimp_Poll\",1,B%:UNTIL FALSE
";

#[test]
fn another_task_s_title_bar_redraw_never_reads_the_title_in_its_own_memory() {
    let mut desk = Desk::new();
    desk.start(TITLED);
    desk.start(RETITLING);
    desk.run();
    let log = desk.log();
    assert!(
        log.iter().any(|&(task, noted, ..)| (task, noted) == (2, 1)),
        "{log:x?}"
    );
    assert!(
        !log.iter().any(|&(task, noted, ..)| (task, noted) == (2, 9)),
        "the title's place the same in both: {log:x?}"
    );
    let mut os = desk.s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Window Manager");
    let mut titles = Vec::new();
    (desktop.windows)(&mut os, &mut |view| {
        titles.push(String::from_utf8_lossy(view.title).into_owned());
    });
    assert_eq!(titles, ["Alpha"], "read in A's memory, not B's");
}

#[test]
fn filters_are_called_around_each_poll_and_a_post_filter_claims_an_event() {
    let mut desk = Desk::new();
    desk.start(FILTERED);
    desk.run();
    assert!(desk.all_over());
    let log = desk.log();
    let low = log
        .iter()
        .find(|&&(_, noted, ..)| noted == 2)
        .map(|&(.., low)| low)
        .expect("noted");
    assert_eq!(
        log,
        [
            (1, 17, 0x4A0FD, 0),
            (1, 17, 0x4A0FF, 0),
            (1, 1, 3, 0),
            (1, 2, low, low),
            (1, 3, 4, 0),
            (1, 17, 0x4A0FE, 0),
            (1, 4, 3, 4),
            (1, 5, 0x29E, 1),
        ],
        "three polls: the pre-filter once each with their mask and the task's low half, the \
         post-filter for each of four events, the one it claimed never given"
    );
}

/// A task with one writable icon, its text `abc` at `T%` in its own memory,
/// its window across from `X%`: it notes its window, and at Return its text
/// and its end.
const TYPIST: &str = "\
ON ERROR PROClog(N%,&EE,ERR,ERL):SYS\"Wimp_CloseDown\":END
DIM B% 512,T% 20,M% 16:M%!0=0:$T%=\"abc\"
SYS\"Wimp_Initialise\",310,&4B534154,\"Typist\",M% TO ,H%
B%!0=X%:B%!4=200:B%!8=X%+600:B%!12=500:B%!16=0:B%!20=0:B%!24=-1:B%!28=&FF000002
B%!32=&01070207:B%!36=&000C0103:B%!40=0:B%!44=-300:B%!48=600:B%!52=0
B%!56=&19:B%!60=3<<12:B%!64=1:B%!68=0:B%!72=0:B%!76=0:B%!80=0:B%!84=1
B%!88=0:B%!92=-60:B%!96=300:B%!100=-20:B%!104=&0700F119:B%!108=T%:B%!112=-1:B%!116=20
SYS\"Wimp_CreateWindow\",,B% TO W%:PROClog(N%,1,W%,0)
B%!0=W%:B%!4=X%:B%!8=200:B%!12=X%+600:B%!16=500:B%!20=0:B%!24=0:B%!28=-1
SYS\"Wimp_OpenWindow\",,B%
REPEAT
SYS\"Wimp_Poll\",1,B% TO E%
IF E%=1 THEN SYS\"Wimp_RedrawWindow\",,B% TO R%:WHILE R%:SYS\"Wimp_GetRectangle\",,B% TO R%:ENDWHILE
UNTIL E%=8 AND B%!24=13
PROClog(N%,9,!T%,T%!4)
SYS\"Wimp_CloseDown\",H%,&4B534154
END
";

impl Desk {
    fn input(&mut self, event: tairix_riscos_kernel::input::InputEvent) {
        let mut os = self.s.kernel.os();
        let desktop = os.wimp_desktop().expect("the Window Manager");
        (desktop.input)(&mut os, event).expect("taken");
    }

    /// Select pressed and let go in window `window`'s writable icon, past
    /// its text's end.
    fn click_after_text(&mut self, window: u32) {
        for buttons in [4, 0] {
            self.input(tairix_riscos_kernel::input::InputEvent::Over {
                window,
                x: 145,
                y: 20,
                buttons,
            });
        }
    }

    fn typed(&mut self, text: &[u8]) {
        for &code in text {
            self.input(tairix_riscos_kernel::input::InputEvent::Typed {
                code: u32::from(code),
            });
        }
    }

    fn settle(&mut self) {
        assert!(self.turns(TURNS_MOST), "the tasks never settled");
    }
}

#[test]
fn keys_go_in_their_turn_to_the_task_the_caret_is_with_then() {
    let mut desk = Desk::new();
    desk.start(&format!("N%=1:X%=200\n{TYPIST}"));
    desk.start(&format!("N%=2:X%=1000\n{TYPIST}"));
    desk.settle();
    let window = |desk: &mut Desk, task: u32| {
        desk.log()
            .into_iter()
            .find(|&(t, noted, ..)| (t, noted) == (task, 1))
            .map(|(_, _, window, _)| window)
            .expect("its window")
    };
    let (first, second) = (window(&mut desk, 1), window(&mut desk, 2));
    // Each key goes behind the click before it, across the two tasks.
    desk.click_after_text(first);
    desk.typed(b"1");
    desk.click_after_text(second);
    desk.typed(b"2");
    desk.settle();
    desk.click_after_text(first);
    desk.settle();
    // Handed to the first task as typed, then the caret moved to the
    // second before the first ran: it goes to where the caret is.
    desk.typed(b"x");
    let mut regs = Regs::default();
    regs.r[..6].copy_from_slice(&[second, 0, 174, (-56i32).cast_unsigned(), 36, 4]);
    desk.s
        .kernel
        .os()
        .perform(
            tairix_riscos_kernel::swi::X | wimp::SET_CARET_POSITION,
            &mut regs,
        )
        .expect("the caret moved");
    desk.typed(b"\r");
    desk.click_after_text(first);
    desk.typed(b"\r");
    desk.run();
    assert!(desk.all_over());
    let texts: Vec<_> = desk
        .log()
        .into_iter()
        .filter(|&(_, noted, ..)| noted == 9)
        .map(|(task, _, low, high)| {
            let mut text = [low.to_le_bytes(), high.to_le_bytes()].concat();
            text.truncate(text.iter().position(|&b| b == 13).unwrap_or(text.len()));
            (task, text)
        })
        .collect();
    assert_eq!(
        texts,
        [(2, b"abc2x".to_vec()), (1, b"abc1".to_vec())],
        "each key in the icon the caret was in when its turn came"
    );
}

#[test]
fn an_icon_always_reported_is_reported_in_place_of_null_events_while_the_pointer_rests_on_it() {
    let mut desk = Desk::new();
    desk.start(
        "\
ON ERROR PROClog(1,&EE,ERR,ERL):SYS\"Wimp_CloseDown\":END
DIM B% 512,M% 16:M%!0=0
SYS\"Wimp_Initialise\",310,&4B534154,\"Always\",M% TO ,H%
B%!0=200:B%!4=200:B%!8=800:B%!12=500:B%!16=0:B%!20=0:B%!24=-1:B%!28=&FF000002
B%!32=&01070207:B%!36=&000C0103:B%!40=0:B%!44=-300:B%!48=600:B%!52=0
B%!56=&19:B%!60=0:B%!64=1:B%!68=0:B%!72=0:B%!76=0:B%!80=0:B%!84=1
B%!88=0:B%!92=-60:B%!96=300:B%!100=-20:B%!104=&07001019:B%!108=&41:B%!112=0:B%!116=0
SYS\"Wimp_CreateWindow\",,B% TO W%:PROClog(1,1,W%,0)
B%!0=W%:B%!4=200:B%!8=200:B%!12=800:B%!16=500:B%!20=0:B%!24=0:B%!28=-1
SYS\"Wimp_OpenWindow\",,B%
C%=0:Z%=0
REPEAT
SYS\"Wimp_Poll\",0,B% TO E%
IF E%=1 THEN SYS\"Wimp_RedrawWindow\",,B% TO R%:WHILE R%:SYS\"Wimp_GetRectangle\",,B% TO R%:ENDWHILE
IF E%=6 AND B%!8=0 AND B%!16=0 THEN C%+=1
IF E%=0 THEN Z%+=1
UNTIL C%>=5 OR Z%>=200
PROClog(1,9,C%,Z%)
SYS\"Wimp_CloseDown\",H%,&4B534154
END
",
    );
    let window = desk
        .log()
        .into_iter()
        .find(|&(_, noted, ..)| noted == 1)
        .map(|(_, _, window, _)| window)
        .expect("its window");
    desk.input(tairix_riscos_kernel::input::InputEvent::Over {
        window,
        x: 50,
        y: 20,
        buttons: 0,
    });
    desk.run();
    assert!(desk.all_over());
    let (reports, nulls) = desk
        .log()
        .into_iter()
        .find(|&(_, noted, ..)| noted == 9)
        .map(|(_, _, reports, nulls)| (reports, nulls))
        .expect("its count");
    assert_eq!(
        reports, 5,
        "a report with no buttons each poll, {nulls} nulls given"
    );
    assert!(nulls < 5, "in place of the null events");
}

/// A task opening a window and, in front of it, a pane of it with no
/// furniture and a title colour of 255: no border.
const PANED: &str = "\
ON ERROR PROClog(1,&EE,ERR,ERL):SYS\"Wimp_CloseDown\":END
DIM B% 512
SYS\"Wimp_Initialise\",310,&4B534154,\"Paned\",0 TO ,H%
B%!0=100:B%!4=200:B%!8=700:B%!12=500:B%!16=0:B%!20=0:B%!24=-1:B%!28=&FF000002
B%!32=&01070207:B%!36=&000C0103:B%!40=0:B%!44=-300:B%!48=600:B%!52=0
B%!56=&19:B%!60=3<<12:B%!64=1:B%!68=0:B%!72=0:B%!76=0:B%!80=0:B%!84=0
SYS\"Wimp_CreateWindow\",,B% TO W%:PROClog(1,1,W%,0)
B%!28=&80000020:B%!32=&010702FF
SYS\"Wimp_CreateWindow\",,B% TO P%:PROClog(1,2,P%,0)
B%!0=W%:B%!4=100:B%!8=200:B%!12=700:B%!16=500:B%!20=0:B%!24=0:B%!28=-1
SYS\"Wimp_OpenWindow\",,B%
B%!0=P%:B%!8=500:B%!16=540
SYS\"Wimp_OpenWindow\",,B%
REPEAT
SYS\"Wimp_Poll\",1,B% TO E%
IF E%=1 THEN SYS\"Wimp_RedrawWindow\",,B% TO R%:WHILE R%:SYS\"Wimp_GetRectangle\",,B% TO R%:ENDWHILE
UNTIL FALSE
";

#[test]
fn a_pane_is_told_the_desktop_as_one_and_as_borderless_where_its_title_colour_is_255() {
    let mut desk = Desk::new();
    desk.start(PANED);
    desk.settle();
    let log = desk.log();
    let noted = |what: u32| {
        log.iter()
            .find(|&&(task, noted, ..)| (task, noted) == (1, what))
            .map(|&(.., window, _)| window)
            .expect("noted")
    };
    let (window, pane) = (noted(1), noted(2));
    let mut os = desk.s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Window Manager");
    let mut views = Vec::new();
    (desktop.windows)(&mut os, &mut |view| {
        views.push((view.handle, view.furniture & (1 << 5) != 0, view.bordered));
    });
    assert_eq!(
        views,
        [(pane, true, false), (window, false, true)],
        "the pane in front of its window: {log:x?}"
    );
}

/// A task that opens a window and leaves every `Open_Window_Request` for it
/// unanswered but for noting it.
const IGNORING: &str = "\
ON ERROR PROClog(N%,&EE,ERR,ERL):SYS\"Wimp_CloseDown\":END
DIM B% 512
SYS\"Wimp_Initialise\",310,&4B534154,\"Ignoring\",0 TO ,H%
B%!0=100:B%!4=200:B%!8=700:B%!12=500:B%!16=0:B%!20=0:B%!24=-1:B%!28=&FF000002
B%!32=&01070207:B%!36=&000C0103:B%!40=0:B%!44=-3000:B%!48=600:B%!52=0
B%!56=&19:B%!60=3<<12:B%!64=1:B%!68=0:B%!72=0:B%!76=0:B%!80=0:B%!84=0
SYS\"Wimp_CreateWindow\",,B% TO W%:PROClog(N%,1,W%,0)
B%!0=W%:B%!4=100:B%!8=200:B%!12=700:B%!16=500:B%!20=0:B%!24=0:B%!28=-1
SYS\"Wimp_OpenWindow\",,B%
REPEAT
SYS\"Wimp_Poll\",1,B% TO E%
IF E%=1 THEN SYS\"Wimp_RedrawWindow\",,B% TO R%:WHILE R%:SYS\"Wimp_GetRectangle\",,B% TO R%:ENDWHILE
IF E%=2 THEN PROClog(N%,2,B%!0,0)
UNTIL FALSE
";

#[test]
fn a_task_answering_an_open_asked_is_told_though_it_left_its_window_where_it_was() {
    let mut desk = Desk::new();
    desk.start(&format!("N%=1\n{IGNORING}"));
    desk.settle();
    let window = desk
        .log()
        .into_iter()
        .find(|&(task, noted, ..)| (task, noted) == (1, 1))
        .map(|(_, _, window, _)| window)
        .expect("its window");
    let read = |desk: &mut Desk| {
        let mut os = desk.s.kernel.os();
        let desktop = os.wimp_desktop().expect("the Window Manager");
        let mut answered = None;
        (desktop.windows)(&mut os, &mut |view| {
            if view.handle == window {
                answered = Some(view.answered);
            }
        });
        ((desktop.generation)(&mut os), answered)
    };
    {
        let mut os = desk.s.kernel.os();
        let desktop = os.wimp_desktop().expect("the Window Manager");
        (desktop.ask)(
            &mut os,
            tairix_riscos_kernel::desktop::Asked::Open {
                window,
                visible: [100, 200, 700, 500],
                scroll: [0, 0],
                behind: u32::MAX,
                serial: 9,
            },
        )
        .expect("asked");
    }
    let (before, _) = read(&mut desk);
    desk.run();
    assert!(
        desk.log()
            .iter()
            .any(|&(task, noted, of, _)| (task, noted, of) == (1, 2, window)),
        "the request given"
    );
    let (after, answered) = read(&mut desk);
    assert_eq!(answered, Some(9), "its answer");
    assert_ne!(after, before, "told to whoever follows the desktop");
}

/// A task whose window asks for `Scroll_Request`s (bit 8), scrolled 40 OS
/// units down its work area: it notes its window, and at the first
/// `Scroll_Request` the directions and where the window stood.
const SCROLLED: &str = "\
ON ERROR PROClog(N%,&EE,ERR,ERL):SYS\"Wimp_CloseDown\":END
DIM B% 512
SYS\"Wimp_Initialise\",310,&4B534154,\"Scrolled\",0 TO ,H%
B%!0=100:B%!4=200:B%!8=700:B%!12=500:B%!16=0:B%!20=0:B%!24=-1:B%!28=&FF000102
B%!32=&01070207:B%!36=&000C0103:B%!40=0:B%!44=-3000:B%!48=600:B%!52=0
B%!56=&19:B%!60=3<<12:B%!64=1:B%!68=0:B%!72=0:B%!76=0:B%!80=0:B%!84=0
SYS\"Wimp_CreateWindow\",,B% TO W%:PROClog(N%,1,W%,0)
B%!0=W%:B%!4=100:B%!8=200:B%!12=700:B%!16=500:B%!20=0:B%!24=-40:B%!28=-1
SYS\"Wimp_OpenWindow\",,B%
REPEAT
SYS\"Wimp_Poll\",1,B% TO E%
IF E%=1 THEN SYS\"Wimp_RedrawWindow\",,B% TO R%:WHILE R%:SYS\"Wimp_GetRectangle\",,B% TO R%:ENDWHILE
UNTIL E%=10
PROClog(N%,10,B%!32,B%!36):PROClog(N%,11,B%!24,B%!28):PROClog(N%,12,B%!0,B%!4)
SYS\"Wimp_CloseDown\",H%,&4B534154
END
";

#[test]
fn a_scroll_asked_is_the_task_s_scroll_request_naming_where_its_window_stands() {
    let mut desk = Desk::new();
    desk.start(&format!("N%=1\n{SCROLLED}"));
    desk.settle();
    let window = desk
        .log()
        .into_iter()
        .find(|&(task, noted, ..)| (task, noted) == (1, 1))
        .map(|(_, _, window, _)| window)
        .expect("its window");
    {
        let mut os = desk.s.kernel.os();
        let desktop = os.wimp_desktop().expect("the Window Manager");
        (desktop.ask)(
            &mut os,
            tairix_riscos_kernel::desktop::Asked::Scroll {
                window,
                x: 0,
                y: -1,
            },
        )
        .expect("asked");
    }
    desk.run();
    let log = desk.log();
    let noted = |what: u32| {
        log.iter()
            .find(|&&(task, noted, ..)| (task, noted) == (1, what))
            .map(|&(.., a, b)| (a, b))
    };
    assert_eq!(noted(10), Some((0, u32::MAX)), "a line down: {log:x?}");
    assert_eq!(
        noted(11),
        Some(((-40i32).cast_unsigned(), window)),
        "scrolled as it stands, and behind itself to stay where it is"
    );
    assert_eq!(noted(12), Some((window, 100)));
}

/// A task with a white window at one place on the screen, which draws a
/// point in it by `GCOL ink` at each of its first `count` null events,
/// straight onto the screen, then waits for ever.
fn drawing_between_redraws(ink: &str, count: u32) -> String {
    format!(
        "\
DIM B% 256,W% 256:FOR I%=0 TO 84 STEP 4:W%!I%=0:NEXT:N%=0:K%=0
SYS \"Wimp_Initialise\",310,&4B534154,\"Draws\",0
W%!0=200:W%!4=200:W%!8=600:W%!12=500:W%!24=-1:W%!28=&FF000002:W%!32=&00070207:W%!36=&000C0103
W%!44=-1000:W%!48=1000:SYS \"Wimp_CreateWindow\",,W% TO H%
!B%=H%:B%!4=200:B%!8=200:B%!12=600:B%!16=500:B%!20=0:B%!24=0:B%!28=-1:SYS \"Wimp_OpenWindow\",,B%
REPEAT:SYS \"Wimp_Poll\",K%,B% TO E%
IF E%=1 THEN SYS \"Wimp_RedrawWindow\",,B% TO M%:WHILE M%:SYS \"Wimp_GetRectangle\",,B% TO M%:ENDWHILE
IF E%=0 THEN N%=N%+1:GCOL {ink}:PLOT 69,300,398:IF N%={count} THEN K%=1
UNTIL FALSE
"
    )
}

/// Each task that draws straight onto the screen finds its own window there,
/// whatever another drew at the same place since its last turn, and draws in
/// no other's.
#[test]
fn tasks_drawing_at_one_place_on_the_screen_each_draw_in_their_own_window() {
    const WHITE: u32 = 0xFF_FFFF;
    for count in [5, 6] {
        let mut desk = Desk::new();
        desk.start(&drawing_between_redraws("3,63", count));
        desk.start(&drawing_between_redraws("0,0", count));
        desk.run();
        let mut os = desk.s.kernel.os();
        let desktop = os.wimp_desktop().expect("the Wimp's");
        let mut windows = Vec::new();
        (desktop.windows)(&mut os, &mut |window| {
            windows.push((window.task, window.handle));
        });
        let mut shown = |task: usize| {
            let context = desk.lives[task].context;
            let &(_, handle) = windows
                .iter()
                .find(|(owner, _)| *owner == context)
                .expect("its window");
            let mut line = Vec::new();
            (desktop.line)(&mut os, handle, 50, &mut line).expect("the row");
            [line[50], line[51]]
        };
        let [inverted, beside] = shown(0);
        assert_eq!(beside, WHITE);
        assert_eq!(inverted == WHITE, count % 2 == 0, "{count}: {inverted:06X}");
        let [stored, beside] = shown(1);
        assert_eq!(beside, WHITE);
        assert_ne!(stored, WHITE);
    }
}
