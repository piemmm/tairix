//! Deterministic fuzz harness for the driver's admission of compiled
//! programs, the trust boundary past the compile sandbox.
//!
//! Each round takes a compiled program — one of the pinned set's — and
//! changes it as a subverted compiler might: words flipped, replaced,
//! swapped or dropped, uniform entries changed, its thread count and
//! segmenting flipped. The invariants are:
//!
//! 1. Admission is total: nothing panics, every program admitted or refused.
//! 2. What admission accepts the QPU model runs without reading a register,
//!    accumulator or flag no path wrote, a register past the thread's part
//!    of the file, a uniform past the stream, the TMU's queues past their
//!    depth or empty, or leaving the program: what admission exists to rule
//!    out. A memory fault or a runaway it does not rule out — the context's
//!    own MMU and the reset contain those.
//!
//! Random words alone are held to the first.
//!
//! The compile sandbox's reply is mutated the same way as bytes — bits
//! flipped, bytes set, inserted and dropped, words set to bounds, the reply
//! cut short or spliced from another's — and decoded as the driver decodes
//! it: totally, every program it believes admitted for the module's layout
//! and of the module's workgroup, held to the model as above, and its worker
//! retired exactly when what it answered cannot be believed.
//!
//! Runs a fixed sweep under plain `cargo test`; keeps drawing from the logged
//! seed until `TAIRIX_FUZZ_BUDGET_SECS` elapses under `cargo xtask fuzz`.

use std::cell::RefCell;
use std::rc::Rc;

use tairix_drv_display_v3d::admit::{admit, Layout};
use tairix_drv_display_v3d::compile::{compile, lanes};
use tairix_drv_display_v3d::model::{listing, run, Fault, Memory, Supply};
use tairix_drv_display_v3d::program::{Axis, Binding, Program, Threads, Uniform};
use tairix_drv_display_v3d::service::{self, CompileService, Request};
use tairix_fuzzseed::Prng;
use tairix_log::DiscardSink;
use tairix_sandbox::loopback::LoopbackLauncher;
use tairix_sandbox::{ParserSandbox, Service, Unbelieved};
use tairix_spirv::{Admitted, Module};

/// Rounds run once by a plain `cargo test` (no budget set).
const SMOKE_ROUNDS: u64 = 600;

/// The instructions a mutant's thread runs before it is held to have run
/// away: enough for every pinned pass, few enough to keep rounds short.
const STEPS: u64 = 200_000;

/// The pinned set, each module admitted.
fn modules() -> Vec<Admitted> {
    tairix_shaders::SET
        .iter()
        .map(|pinned| {
            Admitted::new(Module::decode(pinned.spirv).expect("decoded")).expect("admitted")
        })
        .collect()
}

/// The pinned set compiled: the programs mutated.
fn corpus() -> Vec<Program> {
    modules()
        .iter()
        .map(|admitted| {
            let entry = admitted.entry_points().first().expect("an entry point");
            let specialized = admitted.specialize(&[]).expect("specialized");
            let size = specialized.workgroup_size(0).expect("a size");
            let shader = tairix_shaderir::lower(admitted, entry, &specialized, size, lanes(size))
                .expect("lowered");
            compile(shader).unwrap_or_else(|refusal| panic!("{}: {refusal:?}", entry.name()))
        })
        .collect()
}

fn below(rng: &mut Prng, n: usize) -> usize {
    rng.below(n.max(1))
}

/// A uniform entry of any kind.
fn uniform(rng: &mut Prng) -> Uniform {
    let small = |rng: &mut Prng| u32::try_from(rng.below(4)).expect("small");
    match rng.below(11) {
        0 => Uniform::Constant(rng.next_u32()),
        1 => Uniform::Push(small(rng) * 4),
        2 => Uniform::PushAddress,
        3 => Uniform::PushRange,
        4 => Uniform::Address {
            binding: small(rng),
            element: small(rng),
        },
        5 => Uniform::Range {
            binding: small(rng),
            element: small(rng),
        },
        6 => Uniform::Workgroups([Axis::X, Axis::Y, Axis::Z][rng.below(3)]),
        7 => Uniform::WorkgroupMemory,
        8 => Uniform::Scratch,
        9 => Uniform::ScratchStride,
        _ => Uniform::Discard,
    }
}

/// `program` changed a few ways at once.
fn mutate(rng: &mut Prng, program: &Program) -> Program {
    let mut out = program.clone();
    for _ in 0..=rng.below(4) {
        let len = out.code.len();
        match rng.below(8) {
            0 | 1 => {
                let at = below(rng, len);
                if let Some(word) = out.code.get_mut(at) {
                    *word ^= 1 << rng.below(64);
                }
            }
            2 => {
                let at = below(rng, len);
                if let Some(word) = out.code.get_mut(at) {
                    *word = rng.next_u64();
                }
            }
            3 => {
                let (a, b) = (below(rng, len), below(rng, len));
                if a < len && b < len {
                    out.code.swap(a, b);
                }
            }
            4 => {
                if len > 1 {
                    let at = below(rng, len);
                    out.code.remove(at);
                }
            }
            5 => {
                let at = below(rng, out.uniforms.len());
                if let Some(entry) = out.uniforms.get_mut(at) {
                    *entry = uniform(rng);
                }
            }
            6 => {
                out.threads = if out.threads == Threads::Two {
                    Threads::Four
                } else {
                    Threads::Two
                };
            }
            _ => out.single_segment = !out.single_segment,
        }
    }
    out
}

/// What the model holds a dispatch of `program` to: each binding's
/// descriptors a buffer apart, and room for workgroup memory and scratch.
fn supply(program: &Program) -> (Memory, Supply) {
    let memory = Memory {
        words: vec![0; 1 << 20],
    };
    let descriptors = (0u32..)
        .zip(&program.bindings)
        .map(|(b, binding)| {
            (0..binding.count)
                .map(|e| (0x1_0000 + (b * 8 + e) * 0x1000, 0x400))
                .collect()
        })
        .collect();
    let supply = Supply {
        push: vec![7; 16],
        push_address: 0x8000,
        descriptors,
        views: Vec::new(),
        unnormalized: Vec::new(),
        records: 0,
        workgroups: [1, 1, 1],
        job_batches: 0,
        workgroup_memory: 0x20_0000,
        scratch: 0x30_0000,
        discard: 0x38_0000,
        steps: STEPS,
        sfu_skew: 0,
    };
    (memory, supply)
}

/// `program`, if admitted, run on the model, which must find nothing
/// admission rules out.
fn check(program: &Program) -> bool {
    let bindings = program.bindings.clone();
    let layout = Layout {
        bindings: &bindings,
        max_workgroup_bytes: 1 << 16,
        max_scratch_bytes: 1 << 16,
        push_bytes: 256,
    };
    if admit(program, &layout).is_err() {
        return false;
    }
    let (mut memory, supply) = supply(program);
    match run(program, &mut memory, &supply) {
        Ok(()) | Err(Fault::Memory(_) | Fault::Runaway) => {}
        Err(fault) => panic!(
            "admitted, then {fault:?}:\n{}",
            listing(program, fault.at().unwrap_or(0), 12)
        ),
    }
    true
}

#[test]
fn admission_is_total_and_what_it_admits_reads_nothing_unwritten() {
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "admission_is_total_and_what_it_admits_reads_nothing_unwritten",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let corpus = corpus();
    for program in &corpus {
        assert!(check(program), "every compiled program is admitted");
    }
    let (mut admitted, mut rounds) = (0u64, 0u64);
    loop {
        for _ in 0..SMOKE_ROUNDS {
            let base = &corpus[rng.below(corpus.len())];
            let program = if rng.below(8) == 0 {
                let mut random = base.clone();
                for word in &mut random.code {
                    *word = rng.next_u64();
                }
                random
            } else {
                mutate(&mut rng, base)
            };
            admitted += u64::from(check(&program));
            rounds += 1;
        }
        if !tairix_fuzzseed::within_budget(deadline) {
            break;
        }
    }
    assert!(rounds > 0);
    let _ = admitted;
}

/// Answers what the worker it stands for is set to answer.
struct Scripted(Rc<RefCell<Vec<u8>>>);

impl Service for Scripted {
    fn handle(&mut self, _request: &[u8]) -> Vec<u8> {
        self.0.borrow().clone()
    }
}

/// Answers as the compile worker does, keeping each reply.
struct Recording(Rc<RefCell<Vec<u8>>>);

impl Service for Recording {
    fn handle(&mut self, request: &[u8]) -> Vec<u8> {
        let reply = CompileService.handle(request);
        self.0.borrow_mut().clone_from(&reply);
        reply
    }
}

/// A module's first entry point as a pipeline asks for it, the bindings of
/// a layout holding exactly what it uses, and the honest worker's reply.
struct Asked {
    module: Admitted,
    workgroup: [u32; 3],
    bindings: Vec<Binding>,
    reply: Vec<u8>,
}

impl Asked {
    fn request(&self) -> Request<'_> {
        Request {
            module: &self.module,
            entry: self.module.entry_points()[0].name(),
            values: &[],
            workgroup: self.workgroup,
        }
    }

    fn layout(&self) -> Layout<'_> {
        Layout {
            bindings: &self.bindings,
            max_workgroup_bytes: 1 << 16,
            max_scratch_bytes: 1 << 16,
            push_bytes: 256,
        }
    }
}

/// Every pinned module asked for, with the reply the compile worker gives.
fn asked() -> Vec<Asked> {
    let kept = Rc::new(RefCell::new(Vec::new()));
    let recorder = Rc::clone(&kept);
    let mut sandbox = ParserSandbox::new(
        LoopbackLauncher::new(move || Recording(Rc::clone(&recorder))),
        DiscardSink,
    );
    modules()
        .into_iter()
        .map(|module| {
            let point = &module.entry_points()[0];
            let bindings = point
                .bindings()
                .iter()
                .map(|b| Binding {
                    set: b.set,
                    number: b.binding,
                    count: b.count,
                })
                .collect();
            let workgroup = module
                .specialize(&[])
                .expect("specialized")
                .workgroup_size(0)
                .expect("a size");
            let mut asked = Asked {
                module,
                workgroup,
                bindings,
                reply: Vec::new(),
            };
            service::compile(&mut sandbox, &asked.request(), &asked.layout())
                .expect("compiled in the worker");
            asked.reply.clone_from(&kept.borrow());
            asked
        })
        .collect()
}

/// `reply` changed as bytes a few ways at once, `other` a reply to splice.
fn mutate_reply(rng: &mut Prng, reply: &[u8], other: &[u8]) -> Vec<u8> {
    let mut out = reply.to_vec();
    for _ in 0..=rng.below(3) {
        let len = out.len();
        match rng.below(7) {
            0 | 1 => {
                let at = below(rng, len);
                if let Some(byte) = out.get_mut(at) {
                    *byte ^= 1 << rng.below(8);
                }
            }
            2 => {
                let at = below(rng, len);
                if let Some(byte) = out.get_mut(at) {
                    *byte = rng.next_u32().to_le_bytes()[0];
                }
            }
            3 => {
                let at = below(rng, len + 1);
                if rng.below(2) == 0 {
                    out.insert(at, rng.next_u32().to_le_bytes()[0]);
                } else if at < len {
                    out.remove(at);
                }
            }
            4 => {
                let bounds = [0, 1, 2, 4, 16, u32::MAX, u32::MAX - 1, 0x8000_0000];
                let at = below(rng, len.saturating_sub(3));
                if at + 4 <= len {
                    let value = bounds[rng.below(bounds.len())];
                    out[at..at + 4].copy_from_slice(&value.to_le_bytes());
                }
            }
            5 => out.truncate(below(rng, len)),
            _ => {
                let at = below(rng, len);
                let from = below(rng, other.len());
                let take = below(rng, 64).min(other.len() - from.min(other.len()));
                out.truncate(at);
                out.extend_from_slice(&other[from..from + take]);
                out.extend_from_slice(&reply[at.min(reply.len())..]);
            }
        }
    }
    out
}

#[test]
fn reply_decoding_is_total_and_believes_only_what_admission_passes() {
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "reply_decoding_is_total_and_believes_only_what_admission_passes",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let asked = asked();
    let answering = Rc::new(RefCell::new(Vec::new()));
    let scripted = Rc::clone(&answering);
    let mut sandbox = ParserSandbox::new(
        LoopbackLauncher::new(move || Scripted(Rc::clone(&scripted))),
        DiscardSink,
    );
    let (mut believed, mut rounds) = (0u64, 0u64);
    loop {
        for _ in 0..SMOKE_ROUNDS {
            let one = &asked[rng.below(asked.len())];
            let other = &asked[rng.below(asked.len())].reply;
            *answering.borrow_mut() = mutate_reply(&mut rng, &one.reply, other);
            match service::compile(&mut sandbox, &one.request(), &one.layout()) {
                Ok(program) => {
                    assert_eq!(program.workgroup_size, one.workgroup);
                    assert!(admit(&program, &one.layout()).is_ok());
                    assert!(check(&program), "what was believed is admitted");
                    assert!(sandbox.is_live(), "a believed worker is kept");
                    believed += 1;
                }
                Err(failure) => assert_eq!(
                    sandbox.is_live(),
                    !failure.unbelieved(),
                    "{failure:?} keeps its worker exactly when it is believed"
                ),
            }
            rounds += 1;
        }
        if !tairix_fuzzseed::within_budget(deadline) {
            break;
        }
    }
    assert!(rounds > 0);
    let _ = believed;
}
