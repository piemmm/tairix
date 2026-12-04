//! Deterministic fuzz harness for machine mode's chips: 26-bit programs in
//! an Archimedes's session making runs of loads and stores of every width
//! from supervisor mode across the chips' space — VIDC1's every register
//! slot, MEMC's address generators, IOC's banks, the ROMs and the address
//! translator — the processor vectors and physically mapped RAM, frames
//! waited for between them; and what the screen window shows read after.
//!
//! The invariants:
//!
//! * nothing panics, and a program ends, or stops at one of its own
//!   accesses;
//! * a stop names the register its access reached, by the boundary's
//!   table, reading or writing as the access did, its text saying so;
//! * the screen window's lines, damage and pointer answer after every run.
//!
//! Inputs are drawn from a per-run-seeded `Prng`; the smoke sweep runs on a
//! plain `cargo test` and `cargo xtask fuzz` extends it to a wall-clock
//! budget.

mod common;

use common::{archimedes, run, screen_base, AWAIT_FRAME, ENTER_OS, EXIT, RESULTS};
use tairix_fuzzseed::Prng;
use tairix_riscos_arm::cpu::Unmodelled;
use tairix_riscos_filing::session::Session;
use tairix_riscos_kernel::os::{Ended, Outcome};
use tairix_riscos_machine::boundary::{register_at, Register};

/// Runs a plain `cargo test` makes of the sweep.
const SMOKE_RUNS: u64 = 24;
/// The most accesses one program makes.
const ACCESSES_MOST: usize = 12;

/// `LDMIA R12!, {R0, R1}`: the next access's address and value.
const NEXT: u32 = 0xE8BC_0003;
/// `STR`, `STRB`, `LDR` and `LDRB` of R1 at R0.
const STORES: [u32; 2] = [0xE580_1000, 0xE5C0_1000];
const LOADS: [u32; 2] = [0xE590_1000, 0xE5D0_1000];

/// The chips' space, the processor vectors and physically mapped RAM.
const CHIPS: core::ops::Range<u32> = 0x0300_0000..0x0400_0000;
const VECTORS: u32 = 0x20;
const PHYSICAL: u32 = 0x0200_0000;
/// Where VIDC1 is written, and MEMC's address generators.
const VIDC: core::ops::Range<u32> = 0x0340_0000..0x0360_0000;
const GENERATORS: u32 = 0x0360_0000;

/// One access a program makes.
#[derive(Clone, Copy, Debug)]
struct Access {
    address: u32,
    value: u32,
    write: bool,
    byte: bool,
}

/// An address and value a program reaches: anywhere in the chips' space,
/// VIDC1 and MEMC's generators most of all; the vectors; physically mapped
/// RAM, read anywhere and written only over the screen's own frames, as
/// writing a frame the kernel holds would change the kernel's memory.
fn access(rng: &mut Prng, screen: u32) -> Access {
    let write = rng.below(3) != 0;
    let address = match rng.below(8) {
        0 | 1 => VIDC.start + rng.next_u32() % (VIDC.end - VIDC.start),
        2 | 3 => GENERATORS + rng.next_u32() % 0x10_0000 / 4 * 4,
        4 => rng.next_u32() % VECTORS,
        5 if write => PHYSICAL + rng.next_u32() % screen,
        5 => PHYSICAL + rng.next_u32() % 0x0100_0000,
        _ => CHIPS.start + rng.next_u32() % (CHIPS.end - CHIPS.start),
    };
    let value = match rng.below(3) {
        0 => (u32::from(rng.next_u8() & 0x3F) << 26) | (rng.next_u32() & 0x1FFF),
        _ => rng.next_u32(),
    };
    Access {
        address,
        value,
        write,
        byte: rng.below(4) == 0,
    }
}

/// The program making `accesses` in supervisor mode, a frame waited for
/// after each where `frames` says, its table at R12.
fn program(accesses: &[Access], frames: &[bool]) -> Vec<u32> {
    let mut code = vec![ENTER_OS];
    for (access, &frame) in accesses.iter().zip(frames) {
        code.push(NEXT);
        let ops = if access.write { STORES } else { LOADS };
        code.push(ops[usize::from(access.byte)]);
        if frame {
            code.extend(AWAIT_FRAME);
        }
    }
    code.push(EXIT);
    code
}

/// That a stop at `address` came from one of `accesses`, and names the
/// register the boundary's table names there.
fn check_stop(session: &mut Session, accesses: &[Access], address: u32, write: bool) {
    let Some(made) = accesses
        .iter()
        .find(|access| access.address == address && access.write == write)
    else {
        panic!("a stop at &{address:X} no access made: {accesses:?}");
    };
    let refusal = tairix_riscos_machine::refusal(&mut session.kernel.os(), address, write, true)
        .unwrap_or_else(|| panic!("no refusal for {made:?}"));
    assert_eq!(
        (refusal.address, refusal.write),
        (address, write),
        "{made:?}"
    );
    let register = refusal.register;
    assert_eq!(
        Register::checked(register.kind, register.number),
        Some(register),
        "{made:?}"
    );
    let named = register_at(address, write, 0).unwrap_or_else(|| panic!("{made:?} names nothing"));
    assert_eq!(register.kind.chip(), named.kind.chip(), "{made:?}");
    let text = refusal.to_string();
    let verb = if write { "it wrote " } else { "it read " };
    assert!(text.starts_with(verb), "{made:?}: {text}");
}

/// That the screen window's every part answers.
fn check_display(session: &mut Session) {
    let mut os = session.kernel.os();
    let view = tairix_riscos_machine::display::view(&mut os).expect("a screen");
    let mut line = Vec::new();
    for row in [0, view.height / 2, view.height - 1] {
        tairix_riscos_machine::display::line(&mut os, row, &mut line).expect("a line");
        assert_eq!(line.len(), view.width as usize, "row {row}");
    }
    tairix_riscos_machine::display::line(&mut os, view.height, &mut line).expect("no line");
    assert!(line.is_empty(), "none past the last");
    tairix_riscos_machine::display::damage(&mut os, &mut |first, last| {
        assert!(first <= last && last < view.height, "{first}..{last}");
    });
    let mut pixels = Vec::new();
    if let Some(pointer) =
        tairix_riscos_machine::display::pointer(&mut os, &mut pixels).expect("the pointer")
    {
        assert_eq!(pixels.len(), (pointer.width * pointer.height) as usize);
    }
}

#[test]
fn hostile_accesses_to_the_chips_are_answered_or_stop_naming_the_register() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "hostile_accesses_to_the_chips_are_answered_or_stop_naming_the_register",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut runs = 0u64;
    loop {
        match deadline {
            Some(_) if !tairix_fuzzseed::within_budget(deadline) => break,
            None if runs >= SMOKE_RUNS => break,
            _ => {}
        }
        let mut session = archimedes();
        let screen = 0x1_4000;
        assert!(
            screen_base(&mut session) + screen <= PHYSICAL,
            "mode 12's frames"
        );
        let count = 1 + rng.below(ACCESSES_MOST);
        let accesses: Vec<Access> = (0..count).map(|_| access(&mut rng, screen)).collect();
        let frames: Vec<bool> = (0..count).map(|_| rng.below(4) == 0).collect();
        let table: Vec<u32> = accesses
            .iter()
            .flat_map(|access| [access.address, access.value])
            .collect();
        session
            .kernel
            .os()
            .write_words(RESULTS, &table)
            .expect("the table");
        match run(&mut session, &program(&accesses, &frames), &[]) {
            Outcome::Ended(Ended::Exit { .. }) => {}
            Outcome::Unmodelled(Unmodelled::Access { address, write }) => {
                check_stop(&mut session, &accesses, address, write);
            }
            other => panic!("{other:?} after {accesses:?}"),
        }
        check_display(&mut session);
        runs += 1;
    }
}
