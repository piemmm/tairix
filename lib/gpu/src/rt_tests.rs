//! The serve loop held to its turns: one source a turn however many calls
//! queue, and a call whose caller the kernel cannot attest refused rather
//! than left waiting.

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;

use tairix_abi::gpu::GpuOp;
use tairix_abi::reply::encode_status_reply;
use tairix_abi::{Errno, ProcId};
use tairix_rt::ServedCall;

use super::{run, Kernel, ENDPOINT_TOKEN, PEER_EXIT_TOKEN, STATS_TOKEN, WAKE_TOKEN};
use crate::serve::tests::{frame, MEMORY};
use crate::testing::{process, Loopback};
use crate::wire::ops;

/// The sources in the order the loop joins them to its wait set.
const SOURCES: [u64; 4] = [ENDPOINT_TOKEN, STATS_TOKEN, PEER_EXIT_TOKEN, WAKE_TOKEN];

/// What the loop asked of the kernel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Asked {
    Wait,
    Receive,
    Exit,
    Wake,
    Question,
}

/// A kernel scripted for one loop: the calls queued, the questions asked of
/// the device's statistics, the exits noticed and the wake rung, handed out in
/// turn as the kernel's wait set hands its ready sources, and the channel lost
/// once the turns the test allows are spent.
struct Scripted {
    calls: VecDeque<(Result<ProcId, Errno>, Vec<u8>)>,
    exits: VecDeque<ProcId>,
    questions: VecDeque<u64>,
    rung: bool,
    last: Option<u64>,
    in_service: Option<(u64, Result<ProcId, Errno>)>,
    tickets: u64,
    turns: usize,
    asked: Vec<Asked>,
}

impl Scripted {
    fn new(turns: usize) -> Self {
        Self {
            calls: VecDeque::new(),
            exits: VecDeque::new(),
            questions: VecDeque::new(),
            rung: false,
            last: None,
            in_service: None,
            tickets: 0,
            turns,
            asked: Vec::new(),
        }
    }

    fn ready(&self, token: u64) -> bool {
        match token {
            ENDPOINT_TOKEN => !self.calls.is_empty(),
            PEER_EXIT_TOKEN => !self.exits.is_empty(),
            STATS_TOKEN => !self.questions.is_empty(),
            _ => self.rung,
        }
    }
}

impl Kernel for Scripted {
    fn wait(&mut self, _: u64) -> Result<Option<u64>, Errno> {
        self.asked.push(Asked::Wait);
        self.turns = self.turns.checked_sub(1).ok_or(Errno::NotFound)?;
        let after = self
            .last
            .and_then(|last| SOURCES.iter().position(|&token| token == last))
            .map_or(0, |at| at + 1);
        let next = (0..SOURCES.len())
            .map(|step| SOURCES[(after + step) % SOURCES.len()])
            .find(|&token| self.ready(token));
        self.last = next.or(self.last);
        Ok(next)
    }

    fn receive(&mut self, request: &mut [u8]) -> Result<Option<ServedCall>, Errno> {
        let Some((caller, frame)) = self.calls.pop_front() else {
            return Ok(None);
        };
        self.asked.push(Asked::Receive);
        self.tickets += 1;
        request[..frame.len()].copy_from_slice(&frame);
        self.in_service = Some((self.tickets, caller));
        Ok(Some(ServedCall {
            ticket: self.tickets,
            len: frame.len(),
        }))
    }

    fn caller(&mut self, ticket: u64) -> Result<ProcId, Errno> {
        match self.in_service {
            Some((served, caller)) if served == ticket => caller,
            _ => Err(Errno::NotFound),
        }
    }

    fn exited(&mut self) -> Option<ProcId> {
        let exited = self.exits.pop_front()?;
        self.asked.push(Asked::Exit);
        Some(exited)
    }

    fn woken(&mut self) {
        self.rung = false;
        self.asked.push(Asked::Wake);
    }

    fn asked(&mut self) -> Result<Option<u64>, Errno> {
        self.asked.push(Asked::Question);
        Ok(self.questions.pop_front())
    }
}

fn served() -> Arc<Loopback> {
    Loopback::new(MEMORY, Arc::new(tairix_parallel::Serial), None).expect("served")
}

#[test]
fn a_stream_of_calls_leaves_every_other_source_its_turn() {
    const CALLS: usize = 8;
    const QUESTION: u64 = 90;
    let loopback = served();
    let mut kernel = Scripted::new(4 * CALLS);
    kernel
        .calls
        .extend((0..CALLS).map(|_| (Ok(process(1)), Vec::new())));
    kernel.exits.push_back(process(2));
    kernel.questions.push_back(QUESTION);
    kernel.rung = true;

    assert_eq!(run(loopback.server(), &mut kernel, 0), Errno::NotFound);

    let received: Vec<usize> = (0..kernel.asked.len())
        .filter(|&at| kernel.asked[at] == Asked::Receive)
        .collect();
    assert_eq!(received.len(), CALLS, "every call is taken");
    assert!(
        received
            .windows(2)
            .all(|pair| kernel.asked[pair[0]..pair[1]].contains(&Asked::Wait)),
        "the loop waits between one call and the next"
    );
    for other in [Asked::Exit, Asked::Wake, Asked::Question] {
        assert!(
            kernel.asked[..received[1]].contains(&other),
            "{other:?} has its turn before a second call is taken"
        );
    }
    assert_eq!(
        loopback.take_replies().len(),
        CALLS,
        "every call is answered"
    );
    assert_eq!(
        loopback.take_told(),
        [(QUESTION, Err(Errno::NotSupported))],
        "and the question, of a device that is this process's own CPU"
    );
}

#[test]
fn a_call_whose_caller_cannot_be_attested_is_refused() {
    let loopback = served();
    let mut kernel = Scripted::new(1);
    kernel.calls.push_back((
        Err(Errno::NotFound),
        frame(GpuOp::Open, &ops::Open { grant: 1 }),
    ));

    assert_eq!(run(loopback.server(), &mut kernel, 0), Errno::NotFound);

    assert_eq!(
        loopback.take_replies(),
        [(1, encode_status_reply(Err(Errno::NotFound)).to_vec())],
        "refused in the shared status frame, the request never read"
    );
}
