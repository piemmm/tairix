//! Deterministic fuzz harness for an Absolute's AIF header: images with the
//! header's marker there or not, any address mode, or too short to hold a
//! header, run by `*Run` in the shared session's layout, under any profile
//! chosen for the context, in slots of either profile and any size the
//! profile allows.
//!
//! The invariants:
//!
//! * nothing panics, and every refusal is a value;
//! * a run that leaves for its program left on the profile the choice, else
//!   the header, says, its slot made that profile's;
//! * a 26-bit program in a slot no 26-bit slot can be is refused, the slot as
//!   it was.
//!
//! Inputs are drawn from a per-run-seeded `Prng`; the smoke sweep runs on a
//! plain `cargo test` and `cargo xtask fuzz` extends it to a wall-clock
//! budget.

mod common;

use common::{save, session_of, text};
use tairix_fuzzseed::Prng;
use tairix_riscos_kernel::aif;
use tairix_riscos_kernel::memory::layout::{APPLICATION, SHARED};
use tairix_riscos_kernel::memory::Bits;
use tairix_riscos_kernel::os::{Fail, Regs, Unwind};
use tairix_riscos_kernel::swi::os::{fs_control, FS_CONTROL};
use tairix_riscos_kernel::swi::X;
use tairix_riscos_kernel::Choices;

/// Runs a plain `cargo test` makes of the sweep.
const SMOKE_RUNS: u64 = 48;

/// The address modes a header may give: those RISC OS names, flags above
/// the mode's byte, and anything.
fn mode(rng: &mut Prng) -> u32 {
    match rng.below(6) {
        0 => 0,
        1 => 26,
        2 => 32,
        3 => 0x0000_0120,
        4 => 0x0000_011A,
        _ => rng.next_u32(),
    }
}

/// A hostile image, and the profile its header declares: none for an image
/// too short to hold one.
fn image(rng: &mut Prng) -> (Vec<u8>, Bits) {
    let length = match rng.below(4) {
        0 => rng.below(aif::HEADER_BYTES as usize),
        _ => aif::HEADER_BYTES as usize + rng.below(64),
    };
    let mut bytes = rng.noise(length);
    let mut put = |at: u32, word: u32| {
        let at = at as usize;
        if let Some(slot) = bytes.get_mut(at..at + 4) {
            slot.copy_from_slice(&word.to_le_bytes());
        }
    };
    if rng.below(4) != 0 {
        put(aif::EXIT_AT, aif::MARKER);
    }
    put(aif::ADDRESS_MODE_AT, mode(rng));
    let word = |at: u32| {
        let at = at as usize;
        bytes
            .get(at..at + 4)
            .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
    };
    let declared = match (word(aif::EXIT_AT), word(aif::ADDRESS_MODE_AT)) {
        (Some(exit), Some(mode)) => aif::declared(exit, mode),
        _ => Bits::Bit26,
    };
    (bytes, declared)
}

#[test]
fn any_absolute_runs_on_the_profile_its_header_and_its_context_say() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "any_absolute_runs_on_the_profile_its_header_and_its_context_say",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let most_26bit = SHARED.top_26bit - APPLICATION;
    let mut runs = 0u64;
    loop {
        match deadline {
            Some(_) if !tairix_fuzzseed::within_budget(deadline) => break,
            None if runs >= SMOKE_RUNS => break,
            _ => {}
        }
        let made = if rng.below(2) == 0 {
            Bits::Bit26
        } else {
            Bits::Bit32
        };
        let bytes = match (made, rng.below(3)) {
            (Bits::Bit32, 0) => most_26bit + 0x1000,
            _ => 0x1_0000,
        };
        let chosen = *rng.pick(&[None, Some(Bits::Bit26), Some(Bits::Bit32)]);
        let (image, declared) = image(&mut rng);
        let runs_on = chosen.unwrap_or(declared);

        let mut kernel = common::kernel_shared();
        session_of(&mut kernel, bytes, made);
        let mut os = kernel.os();
        os.choose(Choices {
            profile: chosen,
            ..Choices::NONE
        });
        save(&mut os, b"RAM:$.App", 0xFF8, &image).expect("saved");
        let name = text(&mut os, b"RAM:$.App");
        let mut regs = Regs::default();
        regs.r[..2].copy_from_slice(&[fs_control::RUN, name]);
        let outcome = os.perform(X | FS_CONTROL, &mut regs);
        let refused = runs_on == Bits::Bit26 && bytes > most_26bit;
        match outcome {
            Err(Fail::Unwind(Unwind::Transfer)) => {
                assert!(!refused, "a 26-bit program left for in a slot too large");
            }
            Err(Fail::Error(block)) => {
                assert!(refused, "refused for nothing");
                assert_eq!(os.read_word(block), Ok(0x400), "no room to run it");
            }
            other => panic!("neither left for nor refused: {other:?}"),
        }
        let memory = kernel.memory();
        let slot = memory.current_slot().expect("its slot");
        let held = if refused { made } else { runs_on };
        assert_eq!(memory.slot_bits(slot), Some(held), "its slot's profile");
        runs += 1;
    }
}
