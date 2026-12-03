use alloc::vec::Vec;

use tairix_riscos_kernel::probe::session::{
    Breakpoint, Go, Line, Look, Reason, Registers, Request, Seen, MOST_BREAKPOINTS,
};

use super::Debugger;
use crate::protocol::{Encoded, Said, DEBUG_MOST};

const REGISTERS: Registers = Registers {
    r: [0; 16],
    cpsr: 0x10,
    spsr: None,
};

const STOPPED: Said<'static> = Said::Stopped {
    reason: Reason::Requested,
    registers: REGISTERS,
};

const LOOK: Look = Look {
    number: 3,
    code: 0x8000,
    thumb: false,
    lines: (1, 1),
    memory: 0x9000,
    bytes: 2,
    stack: 1,
};

#[test]
fn what_the_probe_would_refuse_is_never_sent() {
    let mut debugger = Debugger::default();
    assert!(!debugger.ask(Request::Break), "no probe");
    assert!(!debugger.ask(Request::Detach));
    assert!(debugger.ask(Request::Attach));
    assert!(!debugger.ask(Request::Attach), "twice");
    assert!(!debugger.ask(Request::Go(Go::Continue)), "not stopped");
    assert!(!debugger.ask(Request::Add(Breakpoint::Code(1))), "odd");
    assert!(
        !debugger.ask(Request::Remove(Breakpoint::Code(0))),
        "not held"
    );
    for n in 0..u32::try_from(MOST_BREAKPOINTS).expect("a count") {
        assert!(debugger.ask(Request::Add(Breakpoint::Code(4 * n))));
    }
    assert!(!debugger.ask(Request::Add(Breakpoint::Service(1))), "full");
    assert!(!debugger.ask(Request::Add(Breakpoint::Code(0))), "twice");
    assert!(debugger.ask(Request::Remove(Breakpoint::Code(0))));
    assert!(debugger.ask(Request::Look(LOOK)));
    assert!(!debugger.ask(Request::Look(LOOK)), "one look out at a time");
    assert_eq!(debugger.breakpoints().len(), MOST_BREAKPOINTS - 1);
}

#[test]
fn a_stop_is_believed_only_while_attached_and_running() {
    let mut debugger = Debugger::default();
    assert!(debugger.believe(&STOPPED).is_err(), "no debugger");
    debugger.ask(Request::Attach);
    assert_eq!(debugger.believe(&STOPPED), Ok(()));
    assert!(debugger.stopped());
    assert!(debugger.believe(&STOPPED).is_err(), "already stopped");
    assert!(debugger.ask(Request::Go(Go::Step)));
    assert!(!debugger.stopped());
    assert_eq!(debugger.believe(&STOPPED), Ok(()));
}

#[test]
fn what_was_said_of_a_probe_taken_off_is_dropped_until_its_detach_is_told() {
    let mut debugger = Debugger::default();
    debugger.ask(Request::Attach);
    debugger.ask(Request::Detach);
    assert!(debugger.ask(Request::Attach), "attached again at once");
    assert!(!debugger.attached(), "but nothing is shown of it yet");
    assert_eq!(
        debugger.believe(&STOPPED),
        Ok(()),
        "a stop of the old probe"
    );
    assert!(!debugger.stopped(), "dropped");
    assert_eq!(debugger.believe(&Said::Detached), Ok(()));
    assert!(debugger.attached());
    assert!(
        debugger.believe(&Said::Detached).is_err(),
        "a detach not asked"
    );
}

fn answer_of(seen: &Seen, check: impl FnOnce(Said<'_>)) {
    let encoded = Encoded::of(seen).expect("room");
    check(Said::Seen(encoded.answer(seen)));
}

#[test]
fn an_answer_is_believed_only_to_the_look_out_and_no_larger() {
    let mut debugger = Debugger::default();
    debugger.ask(Request::Attach);
    let line = |address| Line {
        address,
        length: 4,
        encoding: 0,
        text: b"NOP".to_vec(),
    };
    let fits = Seen {
        number: 3,
        before: 1,
        lines: [line(0x7FFC), line(0x8000)].to_vec(),
        memory: [1, 2].to_vec(),
        stack: [5].to_vec(),
        trace: Vec::new(),
        fpa: None,
        vfp: None,
    };
    answer_of(&fits, |said| {
        assert!(debugger.believe(&said).is_err(), "no look out");
    });
    debugger.ask(Request::Look(LOOK));
    let mut larger = fits.clone();
    larger.memory.push(3);
    answer_of(&larger, |said| {
        assert!(debugger.believe(&said).is_err(), "more memory than asked");
    });
    let mut other = fits.clone();
    other.number = 4;
    answer_of(&other, |said| {
        assert!(debugger.believe(&said).is_err(), "another look's");
    });
    answer_of(&fits, |said| assert_eq!(debugger.believe(&said), Ok(())));
    answer_of(&fits, |said| {
        assert!(debugger.believe(&said).is_err(), "answered once");
    });
}

#[test]
fn overlapping_detaches_are_each_told_and_believed() {
    let mut debugger = Debugger::default();
    debugger.ask(Request::Attach);
    assert!(debugger.ask(Request::Detach));
    assert!(debugger.ask(Request::Attach));
    assert!(debugger.ask(Request::Detach));
    assert_eq!(debugger.believe(&Said::Detached), Ok(()));
    assert_eq!(
        debugger.believe(&STOPPED),
        Ok(()),
        "of the second attachment, since taken off"
    );
    assert!(!debugger.stopped(), "dropped");
    assert_eq!(debugger.believe(&Said::Detached), Ok(()), "the second");
    assert!(
        debugger.believe(&Said::Detached).is_err(),
        "a third never asked"
    );
}

#[test]
fn no_more_requests_are_sent_than_the_worker_keeps_until_it_tells_them_taken() {
    let mut debugger = Debugger::default();
    assert!(debugger.ask(Request::Attach));
    let set = Breakpoint::Code(0);
    for n in 1..DEBUG_MOST - 1 {
        let toggle = if n % 2 == 1 {
            Request::Add(set)
        } else {
            Request::Remove(set)
        };
        assert!(debugger.ask(toggle), "request {n} within the room");
    }
    let next = Request::Add(Breakpoint::Code(8));
    assert!(!debugger.ask(next), "the last of the room is kept");
    assert!(
        debugger.ask(Request::Detach),
        "for a detach, so the probe can always be taken off"
    );
    let past = u32::try_from(DEBUG_MOST + 1).expect("a count");
    assert!(
        debugger.believe(&Said::Taken(past)).is_err(),
        "more taken than sent"
    );
    assert_eq!(debugger.believe(&Said::Taken(2)), Ok(()));
    assert!(debugger.ask(Request::Attach), "room again");
    assert!(
        debugger.believe(&Said::Taken(0)).is_err(),
        "fewer than told before"
    );
}

#[test]
fn a_break_is_sent_once_until_a_stop_is_told() {
    let mut debugger = Debugger::default();
    debugger.ask(Request::Attach);
    assert!(!debugger.in_hand(Request::Break));
    assert!(debugger.ask(Request::Break));
    assert!(debugger.in_hand(Request::Break), "one out: in hand");
    assert!(!debugger.ask(Request::Break), "one out at a time");
    assert_eq!(debugger.believe(&STOPPED), Ok(()));
    assert!(debugger.in_hand(Request::Break), "stopped: in hand");
    assert!(!debugger.ask(Request::Break), "stopped already");
    assert!(!debugger.in_hand(Request::Go(Go::Continue)));
    assert!(debugger.ask(Request::Go(Go::Continue)));
    assert!(!debugger.in_hand(Request::Break), "running again");
    assert!(debugger.ask(Request::Break), "running again");
}
