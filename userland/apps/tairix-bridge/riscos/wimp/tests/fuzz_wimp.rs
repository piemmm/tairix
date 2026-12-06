//! Deterministic fuzz harness for the Window Manager: every SWI of its chunk
//! and those past it with hostile registers, `*WimpSlot`, `*Pointer` and
//! `*IconSprites` on hostile tails, the last over sprite files whole, salted,
//! noise and of no sprite, and mode changes between them, so the arrow is set
//! into screens of every eigen factor.
//!
//! The invariants, checked after every call:
//!
//! * nothing panics, and every refusal is a value, a pointer off memory
//!   aborting as it does on RISC OS;
//! * `Wimp_SlotSize` still answers: the current slot the space below the
//!   memory limit, the next a whole number of pages;
//! * the module, re-initialised after a run, holds none of the RMA it took,
//!   its RAM pool's included, however often merges moved it.

use std::sync::LazyLock;

use tairix_fscopy::fixture::Tree;
use tairix_fuzzseed::Prng;
use tairix_riscos_filing::session::{
    command, modules_with, session, Session, Setup, DISC, SLOT_BYTES,
};
use tairix_riscos_kernel::memory::layout::APPLICATION;
use tairix_riscos_kernel::module::Builtin;
use tairix_riscos_kernel::os::{Fail, Regs, Unwind};
use tairix_riscos_kernel::swi::os::{GET_ENV, MODULE, READ_DYNAMIC_AREA, WRITE_C};
use tairix_riscos_kernel::swi::{chunk, wimp, X};

/// FileSwitch's modules, the VDU drivers' and the Window Manager.
static MODULES: LazyLock<Vec<&'static Builtin>> =
    LazyLock::new(|| modules_with(&[&tairix_riscos_vdu::MODULES, &tairix_riscos_wimp::MODULES]));

const SMOKE_RUNS: u64 = 4;
const CALLS: usize = 200;
/// The chunk's SWIs, and a few past them.
const SWIS: u32 = 0x40;
/// A page, which the next slot is kept in.
const PAGE: u32 = 0x1000;
/// The words a hostile tail is made of.
const WORDS: [&str; 14] = [
    "-min", "-max", "-next", "-n", "-mi", "-fred", "-", "0", "1", "2", "x", "\"\"", "1K2", "-MIN",
];
/// The mode numbers a change picks from: square pixels, tall ones and wide
/// ones, in every depth.
const MODES: [u32; 8] = [0, 1, 9, 12, 13, 19, 27, 28];

/// The sprite files `*IconSprites` is given, each with and without the suffix
/// it tries first.
const FILES: [&str; 6] = ["Spr", "Spr22", "Salt22", "Noise", "None", "Missing"];

/// A sprite file of `sprites` four-by-four sprites in mode 12, named from
/// `first`: an area without its first word.
fn sprite_file(first: u8, sprites: u8) -> Vec<u8> {
    let next: u32 = 44 + 4 * 4;
    let mut file = Vec::new();
    for word in [u32::from(sprites), 16, 16 + next * u32::from(sprites)] {
        file.extend_from_slice(&word.to_le_bytes());
    }
    for k in 0..sprites {
        file.extend_from_slice(&next.to_le_bytes());
        let mut name = [0u8; 12];
        name[..2].copy_from_slice(&[first, b'a' + k]);
        file.extend_from_slice(&name);
        for word in [0u32, 3, 0, 31, 44, 44, 12] {
            file.extend_from_slice(&word.to_le_bytes());
        }
        file.extend((0..16u8).map(|n| n.wrapping_mul(k + 7)));
    }
    file
}

/// The disc: sprite files whole, one with bytes changed, noise, and one of
/// no sprite.
fn disc(rng: &mut Prng) -> Tree {
    let mut salted = sprite_file(b's', 3);
    for _ in 0..=rng.below(8) {
        let at = rng.below(salted.len());
        salted[at] = u8::try_from(rng.below(256)).unwrap_or(0);
    }
    let mut noise = vec![0u8; rng.below(200)];
    rng.fill(&mut noise);
    let none: Vec<u8> = [0u32, 16, 16]
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect();
    Tree::new()
        .dir(DISC)
        .file(&format!("{DISC}/Spr,ff9"), &sprite_file(b'p', 2))
        .file(&format!("{DISC}/Spr22,ff9"), &sprite_file(b'q', 40))
        .file(&format!("{DISC}/Salt22,ff9"), &salted)
        .file(&format!("{DISC}/Noise,ff9"), &noise)
        .file(&format!("{DISC}/None,ff9"), &none)
}

fn fresh(rng: &mut Prng) -> Session {
    session(&Setup {
        vdu: Some(tairix_riscos_vdu::DRIVERS),
        modules: MODULES.as_slice(),
        bytes: SLOT_BYTES,
        keys: &[],
        disc: Some(&disc(rng)),
    })
}

fn call(session: &mut Session, swi: u32, r: &[u32]) -> Result<Regs, Fail> {
    let mut regs = Regs::default();
    regs.r[..r.len()].copy_from_slice(r);
    session.kernel.os().perform(X | swi, &mut regs)?;
    Ok(regs)
}

/// The RMA in use, the message files MessageTrans keeps aside.
fn rma_used(session: &mut Session) -> u32 {
    let free = call(session, MODULE, &[5]).expect("described").r[3];
    let used = call(session, READ_DYNAMIC_AREA, &[1]).expect("the RMA").r[1] - free;
    let files = session.kernel.os().message_files().expect("the files");
    used - files.iter().map(|&(_, bytes)| bytes).sum::<u32>()
}

/// A hostile register: small, a size near a page or the top, an address in
/// the slot, or anything.
fn hostile(rng: &mut Prng) -> u32 {
    match rng.below(6) {
        0 => rng.next_u32() % 64,
        1 => (rng.next_u32() % 0x100) * PAGE + rng.next_u32() % 3,
        2 => APPLICATION + rng.next_u32() % SLOT_BYTES,
        3 => u32::MAX - rng.next_u32() % 4,
        4 => u32::MAX,
        _ => rng.next_u32(),
    }
}

/// A command tail of hostile words and sizes.
fn tail(rng: &mut Prng) -> String {
    (0..rng.below(8))
        .map(|_| match rng.below(4) {
            0 => String::from(WORDS[rng.below(WORDS.len())]),
            1 => format!(
                "{}{}",
                rng.next_u32() % 5000,
                ["", "K", "M", "G", "k"][rng.below(5)]
            ),
            2 => format!("&{:X}", rng.next_u32()),
            _ => format!("{}", rng.next_u32()),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `Wimp_SlotSize` answers as it must after any call.
fn answering(session: &mut Session) {
    let limit = call(session, GET_ENV, &[]).expect("the environment").r[1];
    let slots = call(session, wimp::SLOT_SIZE, &[u32::MAX, u32::MAX]).expect("the slots read");
    assert_eq!(
        slots.r[0],
        limit.wrapping_sub(APPLICATION),
        "the current slot"
    );
    assert_eq!(
        slots.r[1] % PAGE,
        0,
        "the next slot in pages: {:#X}",
        slots.r[1]
    );
}

/// `*IconSprites`'s tail: one of [`FILES`], quoted or not, or hostile words.
fn sprite_file_tail(rng: &mut Prng) -> String {
    match rng.below(4) {
        0 => tail(rng),
        1 => format!("\"HostFS:$.{}\"", FILES[rng.below(FILES.len())]),
        _ => format!("HostFS:$.{}", FILES[rng.below(FILES.len())]),
    }
}

fn run(rng: &mut Prng) {
    let mut session = fresh(rng);
    let held = rma_used(&mut session);
    for _ in 0..CALLS {
        // A command one call in four, a mode change one in sixteen, a SWI
        // otherwise.
        let draw = rng.below(16);
        if draw < 4 {
            let line = match rng.below(3) {
                0 => format!("WimpSlot {}", tail(rng)),
                1 => format!("Pointer {}", tail(rng)),
                _ => format!("IconSprites {}", sprite_file_tail(rng)),
            };
            let _ = command(&mut session.kernel.os(), &line);
        } else if draw < 5 {
            for byte in [22, MODES[rng.below(MODES.len())]] {
                call(&mut session, WRITE_C, &[byte]).expect("a mode");
            }
        } else {
            let swi = chunk::WIMP + rng.next_u32() % SWIS;
            let registers: Vec<u32> = (0..8).map(|_| hostile(rng)).collect();
            // A pointer off memory aborts, as it does on RISC OS.
            match call(&mut session, swi, &registers) {
                Ok(_) | Err(Fail::Error(_) | Fail::Unwind(Unwind::Transfer)) => {}
                Err(Fail::Unwind(unwind)) => panic!("{swi:#X} {registers:X?} unwound: {unwind:?}"),
            }
        }
        answering(&mut session);
    }
    command(&mut session.kernel.os(), "RMReInit WindowManager").expect("re-initialised");
    answering(&mut session);
    assert_eq!(rma_used(&mut session), held, "the RMA it took given back");
}

#[test]
fn hostile_window_manager_calls_are_answered_as_values_and_give_their_rma_back() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "hostile_window_manager_calls_are_answered_as_values_and_give_their_rma_back",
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
