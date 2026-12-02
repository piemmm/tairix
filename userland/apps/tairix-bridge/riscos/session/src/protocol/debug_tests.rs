use alloc::vec;
use alloc::vec::Vec;

use tairix_riscos_arm::bus::{Watch, Watched, Watching};
use tairix_riscos_kernel::probe::session::{
    Breakpoint, Fpa, Go, Line as SeenLine, Look, Reason, Registers, Request, Seen, Traced, Vfp,
    MOST_MEMORY, MOST_STACK,
};
use tairix_sandbox::wire::{WireError, Writer};

use crate::protocol::{Command, Encoded, Event, Said};

fn command_bytes(request: Request) -> Vec<u8> {
    let mut w = Writer::new();
    Command::Debug(request).encode(&mut w);
    w.finish()
}

fn event_bytes(said: &Said<'_>) -> Vec<u8> {
    let mut w = Writer::new();
    Event::Debug(*said).encode(&mut w);
    w.finish()
}

const LOOK: Look = Look {
    number: 9,
    code: 0x8000,
    thumb: false,
    lines: (2, 3),
    memory: 0x9000,
    bytes: 16,
    stack: 4,
};

#[test]
fn every_request_crosses_as_itself() {
    let watch = Watch {
        start: 0x9000,
        length: 4,
        watching: Watching::Accesses,
    };
    for request in [
        Request::Attach,
        Request::Detach,
        Request::Add(Breakpoint::Code(0x8002)),
        Request::Remove(Breakpoint::Memory(watch)),
        Request::Add(Breakpoint::Swi {
            number: 0x10,
            either: true,
        }),
        Request::Add(Breakpoint::Service(0x27)),
        Request::Break,
        Request::Go(Go::Over),
        Request::Go(Go::Out),
        Request::Look(LOOK),
    ] {
        let bytes = command_bytes(request);
        assert_eq!(
            Command::decode(&bytes),
            Ok(Command::Debug(request)),
            "{request:?}"
        );
        assert!(bytes.len() <= 22, "a few bytes: {request:?}");
    }
}

#[test]
fn a_request_the_probe_would_refuse_does_not_decode() {
    let odd = command_bytes(Request::Add(Breakpoint::Code(0x8001)));
    assert_eq!(Command::decode(&odd), Err(WireError::Malformed));
    let mut big = LOOK;
    big.stack = 65;
    assert_eq!(
        Command::decode(&command_bytes(Request::Look(big))),
        Err(WireError::Malformed)
    );
    let mut go = command_bytes(Request::Go(Go::Step));
    *go.last_mut().expect("a byte") = 4;
    assert_eq!(Command::decode(&go), Err(WireError::Malformed));
}

fn seen() -> Seen {
    Seen {
        number: 9,
        before: 1,
        lines: vec![
            SeenLine {
                address: 0x7FFC,
                length: 4,
                encoding: 0xE3A0_0001,
                text: b"MOV     R0,#1".to_vec(),
            },
            SeenLine {
                address: 0x8000,
                length: 4,
                encoding: 0xEF00_0011,
                text: b"SWI     OS_Exit".to_vec(),
            },
        ],
        memory: vec![1, 2, 3],
        stack: vec![0xDEAD_BEEF],
        trace: vec![Traced {
            service: true,
            number: 0x27,
            caller: 0x8000,
            r: [1, 0x27, 3, 4],
        }],
        fpa: Some(Fpa {
            fpsr: 0x0107_0000,
            f: [[0x3FFF, 0x8000_0000, 0]; 8],
        }),
        vfp: Some(Vfp {
            fpscr: 0x0300_0000,
            d: core::array::from_fn(|n| n as u64 * 0x1_0000_0001),
        }),
    }
}

#[test]
fn an_answer_crosses_whole() {
    let seen = seen();
    let encoded = Encoded::of(&seen).expect("room");
    let said = Said::Seen(encoded.answer(&seen));
    let bytes = event_bytes(&said);
    let Ok(Event::Debug(Said::Seen(answer))) = Event::decode(&bytes) else {
        panic!("decodes");
    };
    assert_eq!((answer.number, answer.before, answer.count), (9, 1, 2));
    let lines: Vec<_> = answer
        .lines()
        .map(|line| (line.address, line.encoding, line.text))
        .collect();
    assert_eq!(
        lines,
        [
            (0x7FFC, 0xE3A0_0001, "MOV     R0,#1"),
            (0x8000, 0xEF00_0011, "SWI     OS_Exit")
        ]
    );
    assert_eq!(answer.memory, [1, 2, 3]);
    assert_eq!(answer.stack().collect::<Vec<_>>(), [0xDEAD_BEEF]);
    assert_eq!(answer.trace().collect::<Vec<_>>(), seen.trace);
    assert_eq!(answer.fpa(), seen.fpa);
    assert_eq!(answer.vfp(), seen.vfp);
}

#[test]
fn a_count_of_requests_taken_crosses_whole() {
    for taken in [0, 1, 64, u32::MAX] {
        let said = Said::Taken(taken);
        assert_eq!(Event::decode(&event_bytes(&said)), Ok(Event::Debug(said)));
    }
}

#[test]
fn a_stop_and_a_detach_cross() {
    let registers = Registers {
        r: [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
        cpsr: 0x6000_0010,
        spsr: None,
    };
    for reason in [
        Reason::Breakpoint(Breakpoint::Code(0x8000)),
        Reason::Watched(Watched {
            address: 0x9000,
            length: 4,
            write: true,
        }),
        Reason::Stepped,
        Reason::Requested,
    ] {
        let said = Said::Stopped { reason, registers };
        assert_eq!(Event::decode(&event_bytes(&said)), Ok(Event::Debug(said)));
    }
    assert_eq!(
        Event::decode(&event_bytes(&Said::Detached)),
        Ok(Event::Debug(Said::Detached))
    );
}

#[test]
fn a_stop_s_spsr_crosses_only_where_there_is_one() {
    let mut registers = Registers {
        r: [7; 16],
        cpsr: 0x6000_0013,
        spsr: Some(0x2000_0010),
    };
    let held = event_bytes(&Said::Stopped {
        reason: Reason::Stepped,
        registers,
    });
    registers.spsr = None;
    let said = Said::Stopped {
        reason: Reason::Stepped,
        registers,
    };
    let none = event_bytes(&said);
    assert_eq!(none.len() + 4, held.len(), "no word where there is none");
    assert_eq!(Event::decode(&none), Ok(Event::Debug(said)));
    let mut padded = none;
    padded.extend_from_slice(&[0, 0, 0xFF, 0]);
    assert_eq!(
        Event::decode(&padded),
        Err(WireError::Malformed),
        "one way to say it"
    );
}

/// `seen` changed by `change`, encoded and decoded.
fn decoded_after(change: impl FnOnce(&mut Seen)) -> Result<(), WireError> {
    let mut seen = seen();
    change(&mut seen);
    let encoded = Encoded::of(&seen).expect("room");
    Event::decode(&event_bytes(&Said::Seen(encoded.answer(&seen)))).map(drop)
}

#[test]
fn an_answer_outside_its_bounds_does_not_decode() {
    assert_eq!(decoded_after(|_| {}), Ok(()));
    assert_eq!(
        decoded_after(|s| s.lines[1].address = 0x8004),
        Err(WireError::Malformed),
        "a gap"
    );
    assert_eq!(
        decoded_after(|s| s.lines[0].text.push(7)),
        Err(WireError::Malformed),
        "unprintable"
    );
    assert_eq!(
        decoded_after(|s| s.lines[0].length = 3),
        Err(WireError::Malformed)
    );
    assert_eq!(
        decoded_after(|s| s.before = 3),
        Err(WireError::Malformed),
        "more before than lines"
    );
    assert_eq!(
        decoded_after(|s| s.memory = vec![0; usize::from(MOST_MEMORY) + 1]),
        Err(WireError::Malformed)
    );
    assert_eq!(
        decoded_after(|s| s.stack = vec![0; usize::from(MOST_STACK) + 1]),
        Err(WireError::Malformed)
    );
}
