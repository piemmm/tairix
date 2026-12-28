//! Deterministic fuzz harness for the session's debugger: random runs of its
//! requests — attach and detach, breakpoints of every kind valid or not,
//! breaks, looks of any size, the session sent on every way — made between
//! calls of a guest routine that loops through two SWIs and a subroutine,
//! and at the stops they make, with the Debugger module's breakpoints set
//! and cleared among them.
//!
//! The invariants, checked against a model of what the probe has taken:
//!
//! * nothing panics, and every refusal is a value;
//! * a request is refused exactly where the model says it must be;
//! * a stop is reported only while attached: for a breakpoint held — a code
//!   breakpoint's at its own address — or an access a held watch trips;
//! * a look is answered only as asked and no larger: its lines run on from
//!   one another to the code address, held to their text bound, and its
//!   memory where the routine lies is the routine;
//! * the kernel still answers a SWI.
//!
//! Each run opens with a stop and an answer whatever the draw, so the
//! checks never pass for want of anything to check.
//!
//! Inputs are drawn from a per-run-seeded `Prng`; the smoke sweep runs on a
//! plain `cargo test` and `cargo xtask fuzz --soak` extends it to a
//! wall-clock budget.

#[path = "support/boot.rs"]
mod boot;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;

use tairix_fuzzseed::Prng;
use tairix_riscos_arm::bus::{Watch, Watching};
use tairix_riscos_kernel::clock::Moment;
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_kernel::memory::layout::APPLICATION;
use tairix_riscos_kernel::os::{Ending, Entry, Host, Kernel, Pulse, Regs, Target};
use tairix_riscos_kernel::probe::session::{
    Breakpoint, Go, Look, Reason, Report, Request, Seen, MOST_AFTER, MOST_BEFORE, MOST_BREAKPOINTS,
    MOST_MEMORY, MOST_STACK, MOST_TEXT, MOST_TRACE, SWI_LIMIT,
};
use tairix_riscos_kernel::relay::{Relayed, Side};
use tairix_riscos_kernel::swi::os::{CLI, READ_MONOTONIC_TIME};
use tairix_riscos_kernel::swi::X;

/// Fixed-iteration sweep run once by a plain `cargo test` (no budget set).
const SMOKE_RUNS: u64 = 16;
/// Calls of the routine in one run.
const STEPS: usize = 24;
/// Where the routine lies, the stack it runs on, where a command line is
/// written, and the text the routine writes.
const CODE: u32 = APPLICATION + 0x100;
const STACK: u32 = APPLICATION + 0x8000;
const LINE: u32 = APPLICATION + 0x200;
const TEXT: u32 = APPLICATION + 0x400;
/// The service the routine calls.
const SERVICE: u32 = 0x55;
/// The host's words a call may carry on through before it is stopped.
const PULSES: u32 = 2;

/// Stacks R14, then four times writes [`TEXT`], calls [`SERVICE`] and a
/// subroutine that stacks R14 in turn, then returns.
const ROUTINE: [u32; 13] = [
    0xE92D_4000, // STMDB R13!,{R14}
    0xE3A0_2004, // MOV R2,#4
    0xE3A0_0B21, // MOV R0,#TEXT
    0xEF02_0002, // SWI XOS_Write0
    0xE3A0_1055, // MOV R1,#SERVICE
    0xEF02_0030, // SWI XOS_ServiceCall
    0xEB00_0002, // BL sub
    0xE252_2001, // SUBS R2,R2,#1
    0x1AFF_FFF8, // BNE the MOV R0
    0xE8BD_8000, // LDMIA R13!,{PC}
    0xE92D_4000, // sub: STMDB R13!,{R14}
    0xE3A0_1002, // MOV R1,#2
    0xE8BD_8000, // LDMIA R13!,{PC}
];

/// What the probe has taken, as the requests it was made say it must, and
/// what it told.
#[derive(Default)]
struct Model {
    attached: bool,
    held: Vec<Breakpoint>,
    /// A request made at a stop, not yet known taken: a refusal is told at
    /// once, and the next request shows it was not.
    pending: Option<Request>,
    looks: BTreeMap<u32, Look>,
    stops: usize,
    answers: usize,
}

impl Model {
    /// Whether the probe must take `request` from the running session.
    fn takes(&self, request: Request) -> bool {
        match request {
            Request::Attach => !self.attached,
            Request::Detach => self.attached,
            Request::Go(_) => false,
            _ if !self.attached => false,
            Request::Add(set) => {
                set.valid() && !self.held.contains(&set) && self.held.len() < MOST_BREAKPOINTS
            }
            Request::Remove(set) => self.held.contains(&set),
            Request::Break => true,
            Request::Look(look) => look.valid(),
        }
    }

    fn take(&mut self, request: Request) {
        match request {
            Request::Attach => self.attached = true,
            Request::Detach => {
                self.attached = false;
                self.held.clear();
            }
            Request::Add(set) => self.held.push(set),
            Request::Remove(set) => self.held.retain(|held| *held != set),
            Request::Break | Request::Go(_) | Request::Look(_) => {}
        }
    }

    /// The request made at a stop taken, as no refusal came.
    fn settle(&mut self) {
        if let Some(request) = self.pending.take() {
            assert!(self.takes(request), "{request:?} taken at a stop");
            self.take(request);
        }
    }

    /// A look numbered for its answer to be checked against.
    fn ask(&mut self, look: impl FnOnce(u32) -> Look) -> Request {
        let number = u32::try_from(self.looks.len()).expect("few looks");
        let asked = look(number);
        self.looks.insert(number, asked);
        Request::Look(asked)
    }

    fn check_stop(&mut self, reason: Reason, pc: u32) {
        assert!(self.attached, "{reason:?} with no debugger");
        match reason {
            Reason::Breakpoint(set) => {
                assert!(self.held.contains(&set), "{set:?} stopped, not held");
                if let Breakpoint::Code(address) = set {
                    assert_eq!(address, pc, "a code breakpoint stops at its address");
                }
            }
            Reason::Watched(access) => assert!(
                self.held.iter().any(|set| matches!(
                    set,
                    Breakpoint::Memory(watch) if watch.trips(access)
                )),
                "{access:?} stopped with no watch held tripping it"
            ),
            Reason::Stepped | Reason::Requested => {}
        }
        self.stops += 1;
    }

    fn check_seen(&mut self, seen: &Seen) {
        let asked = self
            .looks
            .get(&seen.number)
            .expect("an answer is to a look asked");
        assert!(asked.valid(), "an answer to {asked:?}");
        let before = usize::from(seen.before);
        assert!(seen.before <= asked.lines.0);
        assert!(seen.lines.len() <= before + usize::from(asked.lines.1));
        for pair in seen.lines.windows(2) {
            let next = pair[0].address.wrapping_add(u32::from(pair[0].length));
            assert_eq!(pair[1].address, next, "lines run on from one another");
        }
        if let Some(line) = seen.lines.get(before) {
            let unit = if asked.thumb { 2 } else { 4 };
            assert_eq!(
                line.address,
                asked.code & !(unit - 1),
                "at the code address"
            );
        }
        for line in &seen.lines {
            assert!(line.text.len() <= MOST_TEXT);
            assert!(line.text.iter().all(|&b| b.is_ascii_graphic() || b == b' '));
        }
        assert!(seen.memory.len() <= usize::from(asked.bytes));
        if asked.memory == CODE {
            assert_eq!(seen.memory.len(), usize::from(asked.bytes), "all readable");
            let routine = ROUTINE.iter().flat_map(|word| word.to_le_bytes());
            assert!(
                seen.memory
                    .iter()
                    .copied()
                    .zip(routine)
                    .all(|(a, b)| a == b),
                "the routine read as it lies"
            );
        }
        assert!(seen.stack.len() <= usize::from(asked.stack));
        assert!(seen.trace.len() <= MOST_TRACE);
        self.answers += 1;
    }
}

/// A host whose debugger is answered from a script at each stop and checks
/// what it is told against the model, and which stops a call that runs on.
struct Scripted {
    clock: Rc<Cell<u64>>,
    pulses: Rc<Cell<u32>>,
    script: Rc<RefCell<VecDeque<Request>>>,
    model: Rc<RefCell<Model>>,
}

impl Host for Scripted {
    fn monotonic(&mut self) -> Moment {
        Moment::of_tick(self.clock.get())
    }

    fn real_time(&mut self) -> u64 {
        self.clock.get()
    }

    fn pulse(&mut self) -> Pulse {
        let left = self.pulses.get();
        if left == 0 {
            return Pulse::Stop;
        }
        self.pulses.set(left - 1);
        Pulse::Continue
    }

    fn input(&mut self) -> Option<InputEvent> {
        None
    }

    fn relay(&mut self, _: Side, _request: &[u8], _reply: &mut Vec<u8>, _: bool) -> Relayed {
        Relayed::Failed
    }

    fn wait(&mut self, until: Option<Moment>, _: Ending) -> Pulse {
        if let Some(until) = until {
            self.clock.set(self.clock.get().max(until.tick_from()));
        }
        Pulse::Stop
    }

    fn debug_request(&mut self) -> Option<Request> {
        let mut model = self.model.borrow_mut();
        model.settle();
        let request = self.script.borrow_mut().pop_front()?;
        if !matches!(request, Request::Go(_) | Request::Break) {
            model.pending = Some(request);
        }
        Some(request)
    }

    fn debug_report(&mut self, report: Report<'_>) {
        let mut model = self.model.borrow_mut();
        match report {
            Report::Stopped { reason, registers } => model.check_stop(reason, registers.r[15]),
            Report::Seen(seen) => model.check_seen(seen),
            Report::Detached => {
                assert!(model.attached, "a detach told with no debugger");
                model.pending = None;
                model.take(Request::Detach);
            }
        }
    }

    fn debug_refused(&mut self, _why: &'static str) {
        let mut model = self.model.borrow_mut();
        let refused = model
            .pending
            .take()
            .expect("a refusal is of a request made");
        assert!(!model.takes(refused), "{refused:?} refused at a stop");
    }
}

/// An address in the routine: every one of them is reached.
fn in_routine(rng: &mut Prng) -> u32 {
    CODE + 4 * u32::try_from(rng.below(ROUTINE.len())).expect("a short routine")
}

/// One of `values`, or any word one time in four.
fn near(rng: &mut Prng, values: &[u32]) -> u32 {
    if rng.below(4) == 0 {
        rng.next_u32()
    } else {
        values[rng.below(values.len())]
    }
}

/// A breakpoint, valid or not: odd code, empty and wrapping ranges, numbers
/// past the comment field and X-bit SWIs that stop either way among them.
fn breakpoint(rng: &mut Prng) -> Breakpoint {
    match rng.below(6) {
        0 | 1 => Breakpoint::Code(if rng.below(4) == 0 {
            rng.next_u32()
        } else {
            in_routine(rng)
        }),
        2 => Breakpoint::Memory(Watch {
            start: near(rng, &[STACK - 8, STACK - 4, TEXT, TEXT + 2]),
            length: rng.next_u32() % 9,
            watching: if rng.below(2) == 0 {
                Watching::Writes
            } else {
                Watching::Accesses
            },
        }),
        3 => Breakpoint::Swi {
            number: match rng.below(3) {
                0 => 2,
                1 => X | 0x30,
                _ => rng.next_u32() % (2 * SWI_LIMIT),
            },
            either: rng.below(2) == 0,
        },
        _ => Breakpoint::Service(near(rng, &[SERVICE]) & 0xFF),
    }
}

/// A look numbered `number` of any size, past the bounds sometimes.
fn look(rng: &mut Prng, number: u32) -> Look {
    Look {
        number,
        code: if rng.below(4) == 0 {
            rng.next_u32()
        } else {
            in_routine(rng)
        },
        thumb: rng.below(4) == 0,
        lines: (
            rng.next_u8() % (MOST_BEFORE + 2),
            rng.next_u8() % (MOST_AFTER + 2),
        ),
        memory: near(rng, &[CODE, STACK - 64]),
        bytes: u16::try_from(rng.below(usize::from(MOST_MEMORY) + 64)).expect("a short look"),
        stack: rng.next_u8() % (MOST_STACK + 2),
    }
}

fn request(rng: &mut Prng, model: &RefCell<Model>) -> Request {
    match rng.below(10) {
        0 => Request::Attach,
        1 => Request::Detach,
        2..=4 => Request::Add(breakpoint(rng)),
        5 => Request::Remove(breakpoint(rng)),
        6 => Request::Break,
        7 => Request::Go([Go::Continue, Go::Step, Go::Over, Go::Out][rng.below(4)]),
        _ => model.borrow_mut().ask(|number| look(rng, number)),
    }
}

/// `request` made of the running session, answered as the model says it
/// must be.
fn make(kernel: &mut Kernel, model: &RefCell<Model>, request: Request) {
    let takes = model.borrow().takes(request);
    let answered = kernel.os().debug(request);
    assert_eq!(answered.is_ok(), takes, "{request:?} answered {answered:?}");
    if answered.is_ok() {
        model.borrow_mut().take(request);
    }
}

/// The Debugger module's breakpoint set or cleared by its command; whether
/// the command was done.
fn guest_breakpoint(kernel: &mut Kernel, set: bool, address: u32) -> bool {
    let verb = if set { "BreakSet" } else { "BreakClr" };
    let line = format!("{verb} {address:X}\r");
    let mut os = kernel.os();
    if os.write_bytes(LINE, line.as_bytes()).is_err() {
        return false;
    }
    let mut regs = Regs::default();
    regs.r[0] = LINE;
    os.perform(X | CLI, &mut regs).is_ok()
}

#[test]
fn any_run_of_debugger_requests_answers_as_a_value() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "any_run_of_debugger_requests_answers_as_a_value",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut runs = 0u64;
    loop {
        match deadline {
            Some(_) if !tairix_fuzzseed::within_budget(deadline) => break,
            None if runs >= SMOKE_RUNS => break,
            _ => {}
        }
        run(&mut rng);
        runs += 1;
    }
}

fn run(rng: &mut Prng) {
    let pulses = Rc::new(Cell::new(PULSES));
    let script = Rc::new(RefCell::new(VecDeque::new()));
    let model = Rc::new(RefCell::new(Model::default()));
    let host = Scripted {
        clock: Rc::new(Cell::new(0)),
        pulses: Rc::clone(&pulses),
        script: Rc::clone(&script),
        model: Rc::clone(&model),
    };
    let mut kernel = boot::boot_with(rng, Box::new(host));
    let mut os = kernel.os();
    os.write_words(CODE, &ROUTINE)
        .expect("the routine laid down");
    os.write_bytes(TEXT, b"Probe\0").expect("its text");
    let target = Target {
        address: CODE,
        bits: kernel.bits(),
    };
    let call = |kernel: &mut Kernel, made: &mut dyn Iterator<Item = Request>| {
        script.borrow_mut().extend(made);
        pulses.set(PULSES);
        let mut regs = Regs::default();
        let _ = kernel.os().call(target, &mut regs, Entry::User(STACK));
        model.borrow_mut().settle();
        script.borrow_mut().clear();
    };

    let first = Breakpoint::Code(in_routine(rng));
    for request in [Request::Attach, Request::Add(first)] {
        make(&mut kernel, &model, request);
    }
    let shown = model.borrow_mut().ask(|number| Look {
        number,
        code: CODE,
        thumb: false,
        lines: (2, 3),
        memory: CODE,
        bytes: 64,
        stack: 2,
    });
    call(
        &mut kernel,
        &mut [shown, Request::Go(Go::Continue)].into_iter(),
    );
    for request in [Request::Remove(first), Request::Detach] {
        make(&mut kernel, &model, request);
    }
    assert!(model.borrow().stops >= 1 && model.borrow().answers >= 1);
    let module_s = in_routine(rng);
    assert!(
        guest_breakpoint(&mut kernel, true, module_s),
        "the Debugger module's commands are there"
    );
    guest_breakpoint(&mut kernel, false, module_s);

    // Each step's own breakpoints of the module's are cleared after its call,
    // as one left set would stop every later call at its prompt.
    let mut set_here = Vec::new();
    for _ in 0..STEPS {
        for _ in 0..=rng.below(3) {
            if rng.below(8) == 0 {
                let address = near(rng, &[CODE, CODE + 24, CODE + 40]);
                let set = rng.below(2) == 0;
                if guest_breakpoint(&mut kernel, set, address) && set {
                    set_here.push(address);
                }
            } else {
                let asked = request(rng, &model);
                make(&mut kernel, &model, asked);
            }
        }
        let made: Vec<_> = (0..rng.below(8)).map(|_| request(rng, &model)).collect();
        call(&mut kernel, &mut made.into_iter());
        for address in set_here.drain(..) {
            guest_breakpoint(&mut kernel, false, address);
        }
        let mut regs = Regs::default();
        let answered = kernel.os().perform(X | READ_MONOTONIC_TIME, &mut regs);
        assert!(answered.is_ok(), "the kernel still answers");
    }
}
