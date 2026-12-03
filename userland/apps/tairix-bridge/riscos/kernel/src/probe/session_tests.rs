use alloc::vec::Vec;

use tairix_riscos_arm::bus::{Watch, Watched, Watching};

use super::{Breakpoint, Go, Look, Reason, Request, Seen, MOST_BREAKPOINTS};
use crate::cli::tests::session;
use crate::memory::layout::{APPLICATION, HIGH_ZERO_PAGE, SHARED};
use crate::memory::Bits;
use crate::os::{Outcome, Regs};
use crate::swi::os::{CALL_A_SWI, CLAIM_PROCESSOR_VECTOR, GET_ENV, WRITE_C};
use crate::swi::X;
use crate::testkit::asm;
use crate::testkit::{Session, Told, CODE, DATA, SLOT_BYTES};

const STACK: u32 = 0xC800;
const CALL: u32 = CODE + 8;
const ROUTINE: u32 = CODE + 20;
const LOOP: u32 = CODE + 16;

/// A call from `CALL` to a routine that stacks R14, then a loop.
fn program(s: &mut Session) {
    s.poke(
        CODE,
        &[
            asm::mov(13, STACK),
            asm::mov(0, 1),
            0xEB00_0001,
            asm::mov(2, 3),
            asm::b(LOOP, LOOP),
            0xE92D_4000,
            asm::mov(1, 2),
            0xE8BD_8000,
        ],
    );
}

fn attached() -> Session {
    let mut s = session();
    program(&mut s);
    s.kernel.os().debug(Request::Attach).expect("attached");
    s
}

fn add(s: &mut Session, set: Breakpoint) {
    s.kernel.os().debug(Request::Add(set)).expect("held");
}

/// The program run with `requests` answering its stops: how the run ended,
/// and what the debugger was told.
fn run(s: &mut Session, requests: &[Request]) -> (Outcome, Vec<Told>) {
    s.debugging
        .borrow_mut()
        .requests
        .extend(requests.iter().copied());
    s.enter(Bits::Bit32, CODE, [0; 13]);
    let outcome = s.run(2000);
    (outcome, core::mem::take(&mut s.debugging.borrow_mut().told))
}

fn stopped_at(told: &Told) -> (Reason, u32) {
    match told {
        Told::Stopped(reason, registers) => (*reason, registers.r[15]),
        other => panic!("not a stop: {other:?}"),
    }
}

const fn look(number: u32, code: u32) -> Look {
    Look {
        number,
        code,
        thumb: false,
        lines: (2, 3),
        memory: STACK - 8,
        bytes: 8,
        stack: 2,
    }
}

fn seen(told: &Told) -> &Seen {
    match told {
        Told::Seen(seen) => seen,
        other => panic!("not an answer: {other:?}"),
    }
}

#[test]
fn a_code_breakpoint_stops_the_session_where_looks_are_answered_until_it_goes_on() {
    let mut s = attached();
    add(&mut s, Breakpoint::Code(ROUTINE + 4));
    let (outcome, told) = run(
        &mut s,
        &[
            Request::Look(look(7, ROUTINE + 4)),
            Request::Go(Go::Continue),
        ],
    );
    assert_eq!(outcome, Outcome::Budget, "it went on into its loop");
    assert_eq!(
        stopped_at(&told[0]),
        (
            Reason::Breakpoint(Breakpoint::Code(ROUTINE + 4)),
            ROUTINE + 4
        )
    );
    let Told::Stopped(_, registers) = &told[0] else {
        unreachable!()
    };
    assert_eq!(
        (registers.r[0], registers.r[1], registers.r[13]),
        (1, 0, STACK - 4)
    );
    assert_eq!(registers.cpsr & 0x1F, 0x10, "user mode");
    let answer = seen(&told[1]);
    assert_eq!(answer.number, 7);
    assert_eq!(answer.before, 2);
    let addresses: Vec<u32> = answer.lines.iter().map(|line| line.address).collect();
    assert_eq!(
        addresses,
        [ROUTINE - 4, ROUTINE, ROUTINE + 4, ROUTINE + 8, ROUTINE + 12]
    );
    assert_eq!(answer.lines[2].text, b"MOV     R1,#2");
    assert_eq!(answer.lines[2].encoding, asm::mov(1, 2));
    assert_eq!(answer.memory.len(), 8);
    assert_eq!(
        answer.stack,
        [CALL + 4, 0],
        "R14 stacked, then what lies above"
    );
    assert_eq!(told.len(), 2);
    assert_eq!(s.regs().r[2], 3);
}

#[test]
fn a_step_runs_one_instruction_into_a_call_and_step_over_runs_it_whole() {
    let mut s = attached();
    add(&mut s, Breakpoint::Code(CALL));
    let (_, told) = run(&mut s, &[Request::Go(Go::Step), Request::Go(Go::Continue)]);
    assert_eq!(stopped_at(&told[0]).1, CALL);
    assert_eq!(
        stopped_at(&told[1]),
        (Reason::Stepped, ROUTINE),
        "into the call"
    );

    let mut s = attached();
    add(&mut s, Breakpoint::Code(CALL));
    let (_, told) = run(&mut s, &[Request::Go(Go::Over), Request::Go(Go::Continue)]);
    assert_eq!(
        stopped_at(&told[1]),
        (Reason::Stepped, CALL + 4),
        "past the call"
    );
    let Told::Stopped(_, registers) = &told[1] else {
        unreachable!()
    };
    assert_eq!(registers.r[1], 2, "the routine ran");
}

#[test]
fn a_step_out_stops_after_the_routine_returns() {
    let mut s = attached();
    add(&mut s, Breakpoint::Code(ROUTINE + 4));
    let (_, told) = run(&mut s, &[Request::Go(Go::Out), Request::Go(Go::Continue)]);
    assert_eq!(stopped_at(&told[1]), (Reason::Stepped, CALL + 4));
}

#[test]
fn a_break_stops_the_next_boundary() {
    let mut s = attached();
    s.kernel.os().debug(Request::Break).expect("asked");
    let (_, told) = run(&mut s, &[Request::Go(Go::Continue)]);
    assert_eq!(stopped_at(&told[0]), (Reason::Requested, CODE));
}

#[test]
fn a_watch_stops_after_the_access_it_sees() {
    let mut s = attached();
    let watch = Watch {
        start: STACK - 4,
        length: 4,
        watching: Watching::Writes,
    };
    add(&mut s, Breakpoint::Memory(watch));
    let (_, told) = run(
        &mut s,
        &[Request::Look(look(1, ROUTINE)), Request::Go(Go::Continue)],
    );
    let access = Watched {
        address: STACK - 4,
        length: 4,
        write: true,
    };
    assert_eq!(stopped_at(&told[0]), (Reason::Watched(access), ROUTINE + 4));
    assert_eq!(
        seen(&told[1]).stack.len(),
        2,
        "a look reads the watched word"
    );
    assert_eq!(told.len(), 2, "and its read stops nothing");
}

#[test]
fn a_host_call_s_access_is_watched_too() {
    let mut s = attached();
    s.poke(
        CODE,
        &[
            asm::mov(1, DATA),
            asm::mov(2, 16),
            asm::swi(0xD4),
            asm::b(CODE + 12, CODE + 12),
        ],
    );
    let watch = Watch {
        start: DATA + 2,
        length: 1,
        watching: Watching::Writes,
    };
    add(&mut s, Breakpoint::Memory(watch));
    let (_, told) = run(&mut s, &[Request::Go(Go::Continue)]);
    let (reason, pc) = stopped_at(&told[0]);
    assert!(
        matches!(reason, Reason::Watched(Watched { write: true, .. })),
        "{reason:?}"
    );
    assert_eq!(pc, CODE + 12, "at the boundary after the SWI");
}

#[test]
fn a_look_or_another_breakpoint_keeps_a_watched_access_not_yet_reported() {
    let mut s = attached();
    let watch = Watch {
        start: DATA,
        length: 4,
        watching: Watching::Writes,
    };
    add(&mut s, Breakpoint::Memory(watch));
    s.kernel.os().memory.tell_watches(DATA, 4, true);
    s.kernel
        .os()
        .debug(Request::Look(look(1, CODE)))
        .expect("answered");
    add(&mut s, Breakpoint::Code(ROUTINE));
    let (_, told) = run(&mut s, &[Request::Go(Go::Continue)]);
    let access = Watched {
        address: DATA,
        length: 4,
        write: true,
    };
    assert_eq!(stopped_at(&told[1]), (Reason::Watched(access), CODE));
}

#[test]
fn a_swi_breakpoint_stops_before_the_swi_is_performed_and_the_trace_keeps_it() {
    let mut s = attached();
    s.poke(
        CODE,
        &[
            asm::mov(0, 0x41),
            asm::swi(0x2_0000),
            asm::b(CODE + 8, CODE + 8),
        ],
    );
    add(
        &mut s,
        Breakpoint::Swi {
            number: 0,
            either: true,
        },
    );
    let (_, told) = run(
        &mut s,
        &[Request::Look(look(2, CODE)), Request::Go(Go::Continue)],
    );
    assert_eq!(
        stopped_at(&told[0]),
        (
            Reason::Breakpoint(Breakpoint::Swi {
                number: 0,
                either: true
            }),
            CODE + 8
        )
    );
    let trace = &seen(&told[1]).trace;
    let last = trace.last().expect("traced");
    assert_eq!(
        (last.service, last.number, last.caller, last.r[0]),
        (false, 0x2_0000, CODE + 4, 0x41)
    );
}

/// The SWIs numbered `number` the stopped context's trace keeps, by a look.
fn traced(s: &mut Session, number: u32) -> usize {
    s.kernel
        .os()
        .debug(Request::Look(look(9, CODE)))
        .expect("looked");
    let told = core::mem::take(&mut s.debugging.borrow_mut().told);
    let trace = &seen(told.last().expect("answered")).trace;
    trace
        .iter()
        .filter(|traced| !traced.service && traced.number == number)
        .count()
}

const WRITE_C_EITHER: Breakpoint = Breakpoint::Swi {
    number: WRITE_C,
    either: true,
};

#[test]
fn a_swi_a_claimant_of_the_vector_passes_on_is_traced_and_stops_once() {
    let mut s = attached();
    let handler = CODE + 0x100;
    let (claimed, _) = s.user_swi(
        X | CLAIM_PROCESSOR_VECTOR,
        [2 | 1 << 8, handler, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    );
    // `LDR PC, [PC, #-4]`: on to the entry it replaced.
    s.poke(handler, &[0xE51F_F004, claimed.r[1]]);
    s.poke(
        CODE,
        &[
            asm::mov(0, 0x41),
            asm::swi(X | WRITE_C),
            asm::b(CODE + 8, CODE + 8),
        ],
    );
    add(&mut s, WRITE_C_EITHER);
    let (_, told) = run(&mut s, &[Request::Go(Go::Continue)]);
    let stops = told
        .iter()
        .filter(|told| matches!(told, Told::Stopped(..)))
        .count();
    assert_eq!(stops, 1, "{told:?}");
    assert_eq!(traced(&mut s, X | WRITE_C), 1);
}

#[test]
fn a_swi_called_through_call_a_swi_is_probed_as_the_swi_it_calls() {
    let mut s = attached();
    s.poke(
        CODE,
        &[
            asm::mov(0, 0x41),
            asm::mov(10, WRITE_C),
            asm::swi(X | CALL_A_SWI),
            asm::b(CODE + 12, CODE + 12),
        ],
    );
    add(&mut s, WRITE_C_EITHER);
    let (_, told) = run(&mut s, &[Request::Go(Go::Continue)]);
    assert_eq!(stopped_at(&told[0]).0, Reason::Breakpoint(WRITE_C_EITHER));
    assert_eq!(traced(&mut s, WRITE_C), 1);
}

#[test]
fn a_swi_a_library_performs_for_the_program_is_its_own() {
    let mut s = attached();
    let get_env = Breakpoint::Swi {
        number: GET_ENV,
        either: true,
    };
    add(&mut s, get_env);
    s.debugging
        .borrow_mut()
        .requests
        .push_back(Request::Go(Go::Continue));
    let mut regs = Regs::default();
    s.kernel
        .os()
        .perform_called(X | GET_ENV, &mut regs)
        .expect("performed");
    let told = core::mem::take(&mut s.debugging.borrow_mut().told);
    assert_eq!(stopped_at(&told[0]).0, Reason::Breakpoint(get_env));
    assert_eq!(traced(&mut s, X | GET_ENV), 1);
}

#[test]
fn a_service_breakpoint_stops_in_its_dispatch() {
    let mut s = attached();
    s.poke(
        CODE,
        &[
            asm::mov(1, 0x55),
            asm::swi(0x30),
            asm::b(CODE + 8, CODE + 8),
        ],
    );
    add(&mut s, Breakpoint::Service(0x55));
    let (_, told) = run(&mut s, &[Request::Go(Go::Continue)]);
    assert_eq!(
        stopped_at(&told[0]).0,
        Reason::Breakpoint(Breakpoint::Service(0x55))
    );
}

#[test]
fn a_detach_at_a_stop_lets_the_session_go_on() {
    let mut s = attached();
    add(&mut s, Breakpoint::Code(ROUTINE));
    let (outcome, told) = run(&mut s, &[Request::Detach]);
    assert_eq!(told[1], Told::Detached);
    assert_eq!(outcome, Outcome::Budget);
    assert!(
        s.kernel.os().world.processor.cpu().debug().is_none(),
        "the unit is off"
    );
}

#[test]
fn a_look_reads_memory_on_across_a_page_and_as_far_as_it_is_mapped() {
    let mut s = attached();
    let page = APPLICATION + 0x1000;
    let top = APPLICATION + SLOT_BYTES;
    s.write(page - 4, &[1, 2, 3, 4, 5, 6, 7, 8]);
    s.write(top - 4, &[9, 10, 11, 12]);
    let mut read = |memory, bytes| {
        let asked = Look {
            memory,
            bytes,
            ..look(1, CODE)
        };
        s.kernel.os().debug(Request::Look(asked)).expect("answered");
        let told = core::mem::take(&mut s.debugging.borrow_mut().told);
        seen(&told[0]).memory.clone()
    };
    assert_eq!(
        read(page - 4, 8),
        [1, 2, 3, 4, 5, 6, 7, 8],
        "across the page"
    );
    assert_eq!(read(top - 4, 16), [9, 10, 11, 12], "to the slot's end");
}

#[test]
fn a_step_or_a_stop_asked_ends_with_the_attachment_that_asked_it() {
    let mut s = attached();
    let kept_on = s.kernel.os().set_guest_breakpoint(DATA);
    assert_eq!(kept_on, Ok(Ok(())), "the unit stays on through a detach");
    add(&mut s, Breakpoint::Code(CALL));
    s.debugging
        .borrow_mut()
        .requests
        .push_back(Request::Go(Go::Over));
    s.enter(Bits::Bit32, CODE, [0; 13]);
    assert_eq!(s.run(3), Outcome::Budget, "stepped into the call over");
    for request in [Request::Break, Request::Detach, Request::Attach] {
        s.kernel.os().debug(request).expect("taken");
    }
    s.debugging.borrow_mut().told.clear();
    assert_eq!(s.run(2000), Outcome::Budget);
    assert_eq!(
        s.debugging.borrow().told,
        [],
        "nothing the new attachment asked"
    );
}

#[test]
fn a_request_the_debugger_could_not_make_is_refused() {
    let mut s = session();
    let ask = |s: &mut Session, request| s.kernel.os().debug(request);
    assert!(ask(&mut s, Request::Detach).is_err(), "nothing to detach");
    assert!(ask(&mut s, Request::Break).is_err(), "no probe");
    assert!(ask(&mut s, Request::Attach).is_ok());
    assert!(ask(&mut s, Request::Attach).is_err(), "twice");
    assert!(
        ask(&mut s, Request::Go(Go::Continue)).is_err(),
        "not stopped"
    );
    assert!(
        ask(&mut s, Request::Add(Breakpoint::Code(CODE + 1))).is_err(),
        "odd"
    );
    let empty = Watch {
        start: 0,
        length: 0,
        watching: Watching::Writes,
    };
    assert!(
        ask(&mut s, Request::Add(Breakpoint::Memory(empty))).is_err(),
        "empty"
    );
    let past = Watch {
        start: u32::MAX,
        length: 2,
        watching: Watching::Writes,
    };
    assert!(
        ask(&mut s, Request::Add(Breakpoint::Memory(past))).is_err(),
        "past the top"
    );
    assert!(ask(
        &mut s,
        Request::Add(Breakpoint::Swi {
            number: 1 << 24,
            either: false
        })
    )
    .is_err());
    assert!(ask(
        &mut s,
        Request::Add(Breakpoint::Swi {
            number: 0x2_0000,
            either: true
        })
    )
    .is_err());
    assert!(
        ask(&mut s, Request::Remove(Breakpoint::Code(CODE))).is_err(),
        "not held"
    );
    for n in 0..u32::try_from(MOST_BREAKPOINTS).expect("a count") {
        assert!(ask(&mut s, Request::Add(Breakpoint::Code(CODE + 4 * n))).is_ok());
    }
    assert!(
        ask(&mut s, Request::Add(Breakpoint::Code(CODE))).is_err(),
        "twice"
    );
    assert!(
        ask(&mut s, Request::Add(Breakpoint::Service(1))).is_err(),
        "full"
    );
    let mut big = look(0, CODE);
    big.bytes = 2049;
    assert!(ask(&mut s, Request::Look(big)).is_err());
    assert!(ask(&mut s, Request::Detach).is_ok());
}

#[test]
fn the_session_s_debugger_stops_before_the_debugger_module_s_prompt() {
    let mut s = attached();
    crate::cli::tests::cli(&mut s, &alloc::format!("BreakSet {ROUTINE:X}")).expect("set");
    add(&mut s, Breakpoint::Code(ROUTINE));
    for (n, &key) in b"Continue\r".iter().enumerate() {
        s.arrive(10 * (n as u64 + 1), crate::input::InputEvent::Key(key));
    }
    let (outcome, told) = run(&mut s, &[Request::Go(Go::Continue)]);
    assert_eq!(stopped_at(&told[0]).1, ROUTINE);
    assert_eq!(outcome, Outcome::Budget);
    let shown = alloc::string::String::from_utf8_lossy(&s.output()).into_owned();
    assert!(
        shown.contains("Stopped at the breakpoint"),
        "then the module's: {shown}"
    );
}

#[test]
fn a_breakpoint_stops_code_on_either_profile_of_the_processor() {
    let mut s = crate::testkit::with_application(&SHARED, Bits::Bit32);
    s.kernel.os().debug(Request::Attach).expect("attached");
    add(&mut s, Breakpoint::Code(ROUTINE));
    s.kernel.os().launch_context().expect("launched");
    s.application(Bits::Bit26, SLOT_BYTES);
    program(&mut s);
    s.debugging
        .borrow_mut()
        .requests
        .push_back(Request::Go(Go::Continue));
    s.enter(Bits::Bit26, CODE, [0; 13]);
    s.run(2000);
    let told = core::mem::take(&mut s.debugging.borrow_mut().told);
    assert_eq!(
        stopped_at(&told[0]),
        (Reason::Breakpoint(Breakpoint::Code(ROUTINE)), ROUTINE)
    );
}

#[test]
fn a_step_over_stops_only_in_the_context_that_asked_it() {
    let mut s = attached();
    add(&mut s, Breakpoint::Code(CALL));
    s.debugging
        .borrow_mut()
        .requests
        .push_back(Request::Go(Go::Over));
    s.enter(Bits::Bit32, CODE, [0; 13]);
    assert_eq!(s.run(3), Outcome::Budget, "into the call stepped over");
    s.kernel
        .os()
        .debug(Request::Remove(Breakpoint::Code(CALL)))
        .expect("removed");
    s.debugging.borrow_mut().told.clear();
    let asked = s.kernel.os().context();
    s.kernel.os().launch_context().expect("launched");
    s.application(Bits::Bit32, SLOT_BYTES);
    program(&mut s);
    s.enter(Bits::Bit32, CODE, [0; 13]);
    assert_eq!(s.run(2000), Outcome::Budget);
    assert_eq!(s.debugging.borrow().told, [], "another context goes on");
    s.kernel.os().switch_context(asked).expect("switched");
    s.run(2000);
    let told = core::mem::take(&mut s.debugging.borrow_mut().told);
    assert_eq!(stopped_at(&told[0]), (Reason::Stepped, CALL + 4));
}

/// A second context, current, its slot holding only a loop at `CODE`.
fn another_context(s: &mut Session) {
    s.kernel.os().launch_context().expect("launched");
    s.application(Bits::Bit32, SLOT_BYTES);
    s.poke(CODE, &[asm::b(CODE, CODE)]);
    s.enter(Bits::Bit32, CODE, [0; 13]);
}

#[test]
fn a_return_judged_after_a_context_switch_ends_the_step_out_in_its_own_context() {
    let mut s = attached();
    add(&mut s, Breakpoint::Code(ROUTINE + 4));
    s.debugging
        .borrow_mut()
        .requests
        .push_back(Request::Go(Go::Out));
    s.enter(Bits::Bit32, CODE, [0; 13]);
    assert_eq!(s.run(6), Outcome::Budget, "ended just after the return");
    s.debugging.borrow_mut().told.clear();
    let asked = s.kernel.os().context();
    another_context(&mut s);
    assert_eq!(s.run(100), Outcome::Budget);
    assert_eq!(s.debugging.borrow().told, [], "nothing stops the other");
    s.kernel.os().switch_context(asked).expect("switched");
    s.run(100);
    let told = core::mem::take(&mut s.debugging.borrow_mut().told);
    assert_eq!(stopped_at(&told[0]), (Reason::Stepped, CALL + 4));
}

#[test]
fn a_watched_access_before_a_context_switch_stops_the_context_that_made_it() {
    let mut s = attached();
    let watch = Watch {
        start: STACK - 4,
        length: 4,
        watching: Watching::Writes,
    };
    add(&mut s, Breakpoint::Memory(watch));
    s.enter(Bits::Bit32, CODE, [0; 13]);
    assert_eq!(s.run(4), Outcome::Budget, "ended just after the store");
    let made = s.kernel.os().context();
    another_context(&mut s);
    assert_eq!(s.run(100), Outcome::Budget);
    assert_eq!(s.debugging.borrow().told, [], "nothing stops the other");
    s.kernel.os().switch_context(made).expect("switched");
    s.run(100);
    let told = core::mem::take(&mut s.debugging.borrow_mut().told);
    let (reason, pc) = stopped_at(&told[0]);
    assert!(matches!(reason, Reason::Watched(_)), "{reason:?}");
    assert_eq!(pc, ROUTINE + 4);
}

#[test]
fn a_context_switch_s_own_copying_is_no_watched_access() {
    let mut s = attached();
    let watch = Watch {
        start: HIGH_ZERO_PAGE + crate::zeropage::ESC_STATUS,
        length: 1,
        watching: Watching::Accesses,
    };
    add(&mut s, Breakpoint::Memory(watch));
    let first = s.kernel.os().context();
    s.kernel.os().launch_context().expect("launched");
    let _ = s.kernel.memory().take_watched();
    s.kernel.os().switch_context(first).expect("switched");
    assert_eq!(s.kernel.memory().take_watched(), None);
}

#[test]
fn a_detach_lets_go_of_a_step_a_context_set_aside() {
    let mut s = attached();
    add(&mut s, Breakpoint::Code(CALL));
    s.debugging
        .borrow_mut()
        .requests
        .push_back(Request::Go(Go::Over));
    s.enter(Bits::Bit32, CODE, [0; 13]);
    assert_eq!(s.run(3), Outcome::Budget, "into the call stepped over");
    let asked = s.kernel.os().context();
    another_context(&mut s);
    for request in [Request::Detach, Request::Attach] {
        s.kernel.os().debug(request).expect("taken");
    }
    s.kernel.os().switch_context(asked).expect("switched");
    s.debugging.borrow_mut().told.clear();
    assert_eq!(s.run(2000), Outcome::Budget);
    assert_eq!(
        s.debugging.borrow().told,
        [],
        "nothing the new attachment asked"
    );
}

#[test]
fn a_breakpoint_passed_in_another_task_s_memory_leaves_a_step_under_way() {
    let mut s = attached();
    let first = s.kernel.os().context();
    s.kernel.os().launch_context().expect("launched");
    s.application(Bits::Bit32, SLOT_BYTES);
    let other = s.kernel.os().set_guest_breakpoint(ROUTINE + 4);
    assert_eq!(other, Ok(Ok(())));
    s.kernel.os().switch_context(first).expect("switched");
    add(&mut s, Breakpoint::Code(CALL));
    let (_, told) = run(&mut s, &[Request::Go(Go::Over)]);
    assert_eq!(stopped_at(&told[1]), (Reason::Stepped, CALL + 4));
}

#[test]
fn the_debugger_module_s_breakpoint_where_a_step_stops_still_gives_its_prompt() {
    let mut s = attached();
    let at = CALL + 4;
    crate::cli::tests::cli(&mut s, &alloc::format!("BreakSet {at:X}")).expect("set");
    add(&mut s, Breakpoint::Code(CALL));
    for (n, &key) in b"Continue\r".iter().enumerate() {
        s.arrive(10 * (n as u64 + 1), crate::input::InputEvent::Key(key));
    }
    let (outcome, told) = run(&mut s, &[Request::Go(Go::Over), Request::Go(Go::Continue)]);
    assert_eq!(stopped_at(&told[1]), (Reason::Stepped, at));
    assert_eq!(outcome, Outcome::Budget);
    let shown = alloc::string::String::from_utf8_lossy(&s.output()).into_owned();
    assert!(
        shown.contains("Stopped at the breakpoint"),
        "then the module's: {shown}"
    );
}

#[test]
fn a_thumb_instruction_running_on_past_mapped_memory_is_not_listed() {
    let mut s = attached();
    let top = APPLICATION + SLOT_BYTES;
    // MOVS R0,#1, then a BL whose second halfword would lie past the slot.
    s.poke(top - 4, &[0xF000_2001]);
    let mut asked = look(4, top - 4);
    asked.thumb = true;
    asked.lines = (0, 3);
    s.kernel.os().debug(Request::Look(asked)).expect("answered");
    let told = core::mem::take(&mut s.debugging.borrow_mut().told);
    let lines: Vec<u32> = seen(&told[0])
        .lines
        .iter()
        .map(|line| line.address)
        .collect();
    assert_eq!(lines, [top - 4], "the BL's second halfword cannot be read");
}

#[test]
fn a_thumb_listing_finds_its_lines_before_the_code_address() {
    let mut s = attached();
    // MOVS R0,#1; a 32-bit MOV.W R1,#2; MOVS R2,#3; B .
    s.poke(CODE, &[0xF04F_2001, 0x2203_0102, 0x0000_E7FE]);
    let mut asked = look(3, CODE + 6);
    asked.thumb = true;
    s.kernel.os().debug(Request::Look(asked)).expect("answered");
    let told = core::mem::take(&mut s.debugging.borrow_mut().told);
    let answer = seen(&told[0]);
    let lengths: Vec<(u32, u8)> = answer
        .lines
        .iter()
        .map(|line| (line.address, line.length))
        .collect();
    assert_eq!(answer.before, 2, "two lines lead to it, one of them wide");
    assert_eq!(
        lengths,
        [
            (CODE, 2),
            (CODE + 2, 4),
            (CODE + 6, 2),
            (CODE + 8, 2),
            (CODE + 10, 2)
        ]
    );
    assert_eq!(answer.lines[1].encoding, 0xF04F_0102);
    assert!(
        answer.lines[1].text.starts_with(b"MOV"),
        "{}",
        alloc::string::String::from_utf8_lossy(&answer.lines[1].text)
    );
}

#[test]
fn a_thumb_listing_reads_the_stopped_instruction_at_the_processor_s_own_it_state() {
    use tairix_riscos_arm::psr;
    let mut s = attached();
    // MOVS R0,#5, #1, #2, #3: no IT before them, the processor stopped at
    // the second, which an exception returned into as the first of an ITE EQ
    // block.
    s.poke(CODE, &[0x2001_2005, 0x2003_2002]);
    s.enter(Bits::Bit32, CODE, [0; 13]);
    let os = s.kernel.os();
    let cpu = os.world.processor.cpu();
    let cpsr = psr::with_itstate(cpu.cpsr() | psr::T, 0x0C);
    cpu.set_cpsr(cpsr).expect("Thumb, in a block");
    cpu.set_reg(tairix_riscos_arm::reg::Reg::PC, CODE + 2);
    assert_eq!((cpu.pc(), psr::itstate(cpu.cpsr())), (CODE + 2, 0x0C));
    let mut texts = |code: u32, lines: (u8, u8)| {
        let mut asked = look(1, code);
        asked.thumb = true;
        asked.lines = lines;
        s.kernel.os().debug(Request::Look(asked)).expect("answered");
        let told = core::mem::take(&mut s.debugging.borrow_mut().told);
        seen(&told[0])
            .lines
            .iter()
            .map(|line| alloc::string::String::from_utf8_lossy(&line.text).into_owned())
            .collect::<Vec<_>>()
    };
    let block = ["MOVEQ   R0,#1", "MOVNE   R0,#2"];
    assert_eq!(texts(CODE + 2, (0, 2)), block, "read from the PC");
    assert_eq!(
        texts(CODE, (0, 4)),
        ["MOVS    R0,#5", block[0], block[1], "MOVS    R0,#3"],
        "read from before it"
    );
    assert_eq!(
        texts(CODE + 4, (1, 2)),
        [block[0], block[1], "MOVS    R0,#3"],
        "the PC's line among those before"
    );
}

#[test]
fn a_look_lists_code_as_the_stopped_context_s_processor_reads_it() {
    let never = 0xF1A0_0000;
    let mut asked = look(3, CODE + 32);
    asked.lines = (0, 1);
    let requests = [Request::Look(asked), Request::Go(Go::Continue)];
    let mut s = attached();
    s.poke(CODE + 32, &[never]);
    add(&mut s, Breakpoint::Code(ROUTINE));
    let (_, told) = run(&mut s, &requests);
    assert_eq!(seen(&told[1]).lines[0].text, b"undefined", "ARMv5's space");
    let mut s = crate::testkit::with_application(&SHARED, Bits::Bit32);
    s.kernel.os().debug(Request::Attach).expect("attached");
    add(&mut s, Breakpoint::Code(ROUTINE));
    s.kernel.os().launch_context().expect("launched");
    s.application(Bits::Bit26, SLOT_BYTES);
    program(&mut s);
    s.poke(CODE + 32, &[never]);
    s.debugging.borrow_mut().requests.extend(requests);
    s.enter(Bits::Bit26, CODE, [0; 13]);
    s.run(2000);
    let told = core::mem::take(&mut s.debugging.borrow_mut().told);
    assert_eq!(
        seen(&told[1]).lines[0].text,
        b"MOVNV   R0,R0",
        "never, on the 26-bit core"
    );
}
