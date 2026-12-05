//! Deterministic fuzz harness for machine mode's chips: 26-bit programs in
//! an Archimedes's session making runs of loads and stores of every width
//! from supervisor mode across the chips' space — VIDC1's every register
//! slot, MEMC's address generators, IOC's banks, the ROMs and the address
//! translator — the processor vectors and physically mapped RAM, frames
//! waited for between them; the screen in a mode of each of VIDC1's depths,
//! its memory grown and its display started anywhere in it; and what the
//! screen window shows read after.
//!
//! The invariants:
//!
//! * nothing panics or spins, and a program ends, or stops at one of its own
//!   accesses;
//! * a stop names the register the boundary's table names for the word its
//!   access reached, with the value the bus carried, reading or writing as
//!   the access did, for a reason that register can be refused for, its
//!   text saying so;
//! * the screen window's lines, damage and pointer answer after every run.
//!
//! Inputs are drawn from a per-run-seeded `Prng`; the smoke sweep runs on a
//! plain `cargo test` and `cargo xtask fuzz` extends it to a wall-clock
//! budget.

mod common;

use common::{
    archimedes, call, run, screen_base, screen_size, vdu, AWAIT_FRAME, ENTER_OS, EXIT, RESULTS,
};
use tairix_fuzzseed::Prng;
use tairix_riscos_arm::cpu::Unmodelled;
use tairix_riscos_arm::mmu::PAGE_SIZE;
use tairix_riscos_filing::session::Session;
use tairix_riscos_kernel::memory::layout::MEMC_SCREEN_MOST;
use tairix_riscos_kernel::os::{Ended, Outcome};
use tairix_riscos_kernel::swi::os::{CHANGE_DYNAMIC_AREA, WORD};
use tairix_riscos_machine::boundary::{place, register_at, Kind, Register, Tier, Why};

/// Runs a plain `cargo test` makes of the sweep.
const SMOKE_RUNS: u64 = 24;
/// The most accesses one program makes.
const ACCESSES_MOST: usize = 12;

/// `LDMIA R12!, {R0, R1}`: the next access's address and value.
const NEXT: u32 = 0xE8BC_0003;
/// `STR`, `STRB`, `LDR` and `LDRB` of R1 at R0.
const STORES: [u32; 2] = [0xE580_1000, 0xE5C0_1000];
const LOADS: [u32; 2] = [0xE590_1000, 0xE5D0_1000];

/// Modes of each depth VIDC1 shows, one showing each pixel twice.
const MODES: [u8; 7] = [0, 1, 2, 9, 12, 13, 15];
/// Where a run tells the VDU drivers where to show the screen from.
const BASES: u32 = 0xA000;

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
    let span = |range: &core::ops::Range<u32>| range.end - range.start;
    let address = match rng.below(8) {
        0 | 1 => place::VIDC.start + rng.next_u32() % span(&place::VIDC),
        2 | 3 => place::MEMC.start + rng.next_u32() % 0x10_0000 / 4 * 4,
        4 => rng.next_u32() % place::VECTORS.end,
        5 if write => place::PHYSICAL.start + rng.next_u32() % screen,
        5 => place::PHYSICAL.start + rng.next_u32() % span(&place::PHYSICAL),
        _ => place::CHIPS.start + rng.next_u32() % span(&place::CHIPS),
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

/// What the data bus carries for `access`: a byte store's value in every
/// lane, as the ARM drives it.
const fn on_the_bus(access: &Access) -> u32 {
    if access.byte {
        (access.value & 0xFF) * 0x0101_0101
    } else {
        access.value
    }
}

/// The screen in a mode the run picks, its memory grown by some of what it
/// may yet have, and shown from any byte of it: the bytes it holds.
fn vary_screen(session: &mut Session, rng: &mut Prng) -> u32 {
    vdu(session, &[22, *rng.pick(&MODES)]);
    let room = (MEMC_SCREEN_MOST - screen_size(session)) / PAGE_SIZE;
    let pages = rng.next_u32() % (room + 1);
    if pages > 0 {
        call(session, CHANGE_DYNAMIC_AREA, &[2, pages * PAGE_SIZE]);
    }
    let size = screen_size(session);
    let mut block = [2; 5];
    block[1..].copy_from_slice(&(rng.next_u32() % size).to_le_bytes());
    session
        .kernel
        .os()
        .write_bytes(BASES, &block)
        .expect("the block");
    call(session, WORD, &[22, BASES]);
    size
}

/// The program making `accesses` in supervisor mode once a frame has
/// latched the screen, a frame waited for after each where `frames` says,
/// its table at R12.
fn program(accesses: &[Access], frames: &[bool]) -> Vec<u32> {
    let mut code = AWAIT_FRAME.to_vec();
    code.push(ENTER_OS);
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
/// register the boundary's table names for the word reached, with a reason
/// it can have.
fn check_stop(session: &mut Session, accesses: &[Access], address: u32, write: bool) {
    let made: Vec<&Access> = accesses
        .iter()
        .filter(|access| access.address == address && access.write == write)
        .collect();
    assert!(
        !made.is_empty(),
        "a stop at &{address:X} no access made: {accesses:?}"
    );
    let refusal = tairix_riscos_machine::refusal(&mut session.kernel.os(), address, write)
        .unwrap_or_else(|| panic!("no refusal for {made:?}"));
    assert_eq!(
        (refusal.address, refusal.write),
        (address, write),
        "{made:?}"
    );
    let register = refusal.register;
    assert_eq!(
        Register::checked(register.kind(), register.number()),
        Some(register),
        "{made:?}"
    );
    assert!(
        made.iter()
            .any(|access| register_at(address & !3, write, on_the_bus(access)) == Some(register)),
        "{refusal:?}, for none of {made:?}"
    );
    let tier_1 = write && register.tier() == Some(Tier::One);
    let fits = match refusal.why {
        Why::RasterEffect => tier_1 && !matches!(register.kind(), Kind::Vinit | Kind::Cinit),
        Why::NotModelled => !tier_1,
        Why::NotMachineMode => false,
    };
    assert!(fits, "{refusal:?} for {made:?}");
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
        let screen = vary_screen(&mut session, &mut rng);
        assert!(
            screen_base(&mut session) + screen <= place::PHYSICAL.start,
            "the screen's frames"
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
