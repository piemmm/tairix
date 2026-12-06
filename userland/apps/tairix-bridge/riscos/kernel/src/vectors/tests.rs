//! Software vectors from guest code: claims and releases, claimants passing
//! the call on and claiming it in either profile, `OS_CallAVector`, a chain
//! changed while it is called, and a call from an interrupt on its own
//! stack.

use tairix_riscos_arm::psr;

use crate::host::Routine;
use crate::memory::layout::{RISC_OS_5, SHARED};
use crate::memory::Bits;
use crate::os::{Entry, Regs};
use crate::swi::os::{ADD_TO_VECTOR, BYTE, CALL_A_VECTOR, CLAIM, RELEASE};
use crate::swi::X;
use crate::testkit::{asm, with_application, Session, CODE, DATA};
use crate::vectors::Vector;

const BYTE_V: u32 = crate::vectors::BYTE.0;
/// A vector no kernel default claims, for `OS_CallAVector`.
const SPARE_V: u32 = 0x40;

fn registers(low: &[u32]) -> [u32; 13] {
    let mut r = [0; 13];
    r[..low.len()].copy_from_slice(low);
    r
}

/// A claimant counting its calls in the word its R12 names, then passing
/// the call on.
fn counter() -> [u32; 4] {
    [
        asm::ldr(11, 12, 0),
        asm::add(11, 11, 1),
        asm::str(11, 12, 0),
        asm::mov_pc_lr(),
    ]
}

/// Makes `code` a claimant at `at` of `vector` with workspace `workspace`,
/// by `swi`.
fn install(s: &mut Session, swi: u32, vector: u32, at: u32, workspace: u32) -> bool {
    let (regs, _) = s.user_swi(X | swi, registers(&[vector, at, workspace]));
    !regs.flag(psr::V)
}

#[test]
fn claim_removes_its_duplicates_add_to_vector_keeps_them_and_release_takes_the_newest() {
    let mut s = with_application(&RISC_OS_5, Bits::Bit32);
    s.poke(CODE, &counter());
    assert!(install(&mut s, CLAIM, BYTE_V, CODE, DATA));
    assert!(install(&mut s, CLAIM, BYTE_V, CODE, DATA));
    s.user_swi(X | BYTE, registers(&[4, 0]));
    assert_eq!(s.peek(DATA), 1, "one claim after two identical ones");
    assert!(install(&mut s, ADD_TO_VECTOR, BYTE_V, CODE, DATA));
    s.user_swi(X | BYTE, registers(&[4, 0]));
    assert_eq!(s.peek(DATA), 3, "added beside it");
    assert!(install(&mut s, RELEASE, BYTE_V, CODE, DATA));
    s.user_swi(X | BYTE, registers(&[4, 0]));
    assert_eq!(s.peek(DATA), 4);
    assert!(install(&mut s, RELEASE, BYTE_V, CODE, DATA));
    s.user_swi(X | BYTE, registers(&[4, 0]));
    assert_eq!(s.peek(DATA), 4, "both released");
    let (regs, _) = s.user_swi(X | RELEASE, registers(&[BYTE_V, CODE, DATA]));
    assert!(regs.flag(psr::V));
    assert_eq!(s.peek(regs.r[0]), 0x1A1);
    let (regs, _) = s.user_swi(X | CLAIM, registers(&[96, CODE, DATA]));
    assert!(regs.flag(psr::V));
    assert_eq!(s.peek(regs.r[0]), 0x1A0);
}

#[test]
fn a_claimant_passes_on_what_it_changed_and_one_that_claims_answers_alone() {
    let mut s = with_application(&RISC_OS_5, Bits::Bit32);
    // OS_Byte 4 sets the cursor editing state, returning the old one.
    s.poke(CODE, &[asm::mov(1, 2), asm::mov_pc_lr()]);
    assert!(install(&mut s, CLAIM, BYTE_V, CODE, 0));
    let (regs, _) = s.user_swi(X | BYTE, registers(&[4, 1]));
    assert_eq!(regs.r[1], 0, "the default ran, with the claimant's R1");
    assert!(install(&mut s, RELEASE, BYTE_V, CODE, 0));
    let (regs, _) = s.user_swi(X | BYTE, registers(&[4, 0]));
    assert_eq!(regs.r[1], 2, "the default stored what it was passed");
    s.poke(CODE + 0x40, &[asm::mov(1, 0x99), asm::claim()]);
    assert!(install(&mut s, CLAIM, BYTE_V, CODE + 0x40, 0));
    let (regs, _) = s.user_swi(X | BYTE, registers(&[4, 1]));
    assert_eq!(regs.r[1], 0x99);
    assert!(install(&mut s, RELEASE, BYTE_V, CODE + 0x40, 0));
    let (regs, _) = s.user_swi(X | BYTE, registers(&[4, 0]));
    assert_eq!(regs.r[1], 0, "the claim kept the default from storing 1");
}

#[test]
fn a_26_bit_claimant_passes_on_and_claims_as_its_profile_does() {
    let mut s = with_application(&SHARED, Bits::Bit26);
    s.poke(CODE, &counter());
    s.poke(CODE + 0x40, &[asm::mov(1, 0x42), asm::claim_26()]);
    assert!(install(&mut s, CLAIM, BYTE_V, CODE, DATA));
    let (regs, _) = s.user_swi(X | BYTE, registers(&[4, 3]));
    assert!(!regs.flag(psr::V));
    assert_eq!(s.peek(DATA), 1);
    assert_eq!(regs.r[1], 0, "passed on to the default");
    assert!(install(&mut s, CLAIM, BYTE_V, CODE + 0x40, 0));
    let (regs, state) = s.user_swi(X | BYTE, registers(&[4, 0]));
    assert_eq!(regs.r[1], 0x42);
    assert_eq!(s.peek(DATA), 1, "the older claimant not called");
    assert_eq!(state.pc, crate::testkit::SWI_AT + 4);
}

#[test]
fn call_a_vector_hands_back_every_flag_the_claimant_left() {
    let mut s = with_application(&RISC_OS_5, Bits::Bit32);
    let (regs, _) = s.user_swi(
        X | CALL_A_VECTOR,
        registers(&[1, 2, 3, 4, 5, 6, 7, 8, 9, SPARE_V]),
    );
    assert!(
        !regs.flag(psr::V),
        "a vector with no default claims and clears V"
    );
    assert_eq!(regs.r[0], 1);
    // CMP R0, R1 with R0 = R1 sets Z and C.
    s.poke(
        CODE,
        &[asm::mov(0, 5), asm::mov(1, 5), asm::cmp(0, 1), asm::claim()],
    );
    assert!(install(&mut s, CLAIM, SPARE_V, CODE, 0));
    let mut r = [0; 13];
    r[9] = SPARE_V;
    let (regs, _) = s.user_swi(X | CALL_A_VECTOR, r);
    assert!(regs.flag(psr::Z) && regs.flag(psr::C));
    assert!(!regs.flag(psr::N) && !regs.flag(psr::V));
    assert_eq!(regs.r[0], 5);
}

#[test]
fn a_claimant_releasing_itself_mid_call_leaves_the_older_ones_called() {
    let mut s = with_application(&RISC_OS_5, Bits::Bit32);
    s.poke(CODE, &counter());
    // The newer claimant releases itself, then passes on.
    let releasing = CODE + 0x40;
    s.poke(
        releasing,
        &[
            asm::push(1 << 14),
            asm::mov(0, BYTE_V),
            asm::mov(1, releasing & 0xFF),
            asm::add(1, 1, releasing & !0xFF),
            asm::mov(2, 0),
            asm::swi(X | RELEASE),
            asm::pull(1 << 14),
            asm::mov(0, 4),
            asm::mov(1, 0),
            asm::mov_pc_lr(),
        ],
    );
    assert!(install(&mut s, CLAIM, BYTE_V, CODE, DATA));
    assert!(install(&mut s, CLAIM, BYTE_V, releasing, 0));
    s.user_swi(X | BYTE, registers(&[4, 0]));
    assert_eq!(s.peek(DATA), 1, "the older claimant still called");
    s.user_swi(X | BYTE, registers(&[4, 0]));
    assert_eq!(s.peek(DATA), 2, "and the released one gone");
}

#[test]
fn a_device_vector_is_claimed_and_released_by_its_registers() {
    use crate::swi::os::{CLAIM_DEVICE_VECTOR, RELEASE_DEVICE_VECTOR};
    let mut s = with_application(&RISC_OS_5, Bits::Bit32);
    let call = |s: &mut Session, swi: u32, r: [u32; 5]| {
        let (regs, _) = s.user_swi(
            X | swi,
            [r[0], r[1], r[2], r[3], r[4], 0, 0, 0, 0, 0, 0, 0, 0],
        );
        if regs.flag(psr::V) {
            Err(s.peek(regs.r[0]))
        } else {
            Ok(())
        }
    };
    assert_eq!(
        call(&mut s, CLAIM_DEVICE_VECTOR, [3, 0x9000, 1, 0, 0]),
        Ok(())
    );
    assert_eq!(
        call(&mut s, CLAIM_DEVICE_VECTOR, [3, 0x9000, 1, 0, 0]),
        Ok(()),
        "the same again"
    );
    assert_eq!(
        call(&mut s, RELEASE_DEVICE_VECTOR, [3, 0x9000, 1, 0, 0]),
        Ok(())
    );
    assert_eq!(
        call(&mut s, RELEASE_DEVICE_VECTOR, [3, 0x9000, 1, 0, 0]),
        Err(0x1A3),
        "it was there once"
    );
    assert_eq!(
        call(&mut s, CLAIM_DEVICE_VECTOR, [13, 0x9000, 1, 0x3000, 4]),
        Ok(())
    );
    assert_eq!(
        call(&mut s, RELEASE_DEVICE_VECTOR, [13, 0x9000, 1, 0x3000, 8]),
        Err(0x1A3),
        "an expansion card's mask counts"
    );
    assert_eq!(
        call(&mut s, RELEASE_DEVICE_VECTOR, [13, 0x9000, 1, 0x3000, 4]),
        Ok(())
    );
    assert_eq!(
        call(&mut s, CLAIM_DEVICE_VECTOR, [27, 0x9000, 1, 0, 0]),
        Err(0x1A2),
        "no such device"
    );
}

/// What a call from an interrupt saw.
struct FromInterrupt {
    came_back: bool,
    /// The IRQ and supervisor stack pointers before it.
    irq: u32,
    supervisor: u32,
    /// The supervisor stack pointer after it.
    supervisor_after: u32,
    /// The claim address's routine, and the one passing the call on.
    claimed: u32,
    passed_on: u32,
}

/// `regs` called through the spare vector from an interrupt, as the clock
/// and a frame's events call theirs.
fn called_from_an_interrupt(s: &mut Session, regs: &mut Regs) -> FromInterrupt {
    let mut os = s.kernel.os();
    let before = os.world.processor.state().banked;
    let came_back = os.call_vector(Vector(SPARE_V), regs, Entry::Irq).is_ok();
    FromInterrupt {
        came_back,
        irq: before[0][0],
        supervisor: before[1][0],
        supervisor_after: os.world.processor.state().banked[1][0],
        claimed: os.world.routine_address(Routine::Claimed),
        passed_on: os.world.routine_address(Routine::PassOn),
    }
}

#[test]
fn a_claimant_called_from_an_interrupt_runs_on_the_irq_stack_apart_from_the_supervisor_one() {
    let mut s = with_application(&RISC_OS_5, Bits::Bit32);
    // Its R12 and link kept on the stack it came with while it pushes on the
    // supervisor stack in Supervisor mode, as event handlers doing lengthy
    // work do.
    s.poke(
        CODE,
        &[
            asm::str(13, 12, 0),
            asm::push(1 << 12 | 1 << 14),
            asm::mrs(9),
            asm::add(8, 9, 1),
            asm::set_control(8),
            asm::push(0xF),
            asm::pull(0xF),
            asm::set_control(9),
            asm::pull(1 << 12 | 1 << 14),
            asm::str(14, 12, 4),
            asm::mov_pc_lr(),
        ],
    );
    assert!(install(&mut s, CLAIM, SPARE_V, CODE, DATA));
    let mut regs = Regs::new(registers(&[0x11, 0x22, 0x33, 0x44]));
    let seen = called_from_an_interrupt(&mut s, &mut regs);
    assert!(seen.came_back);
    assert_ne!(seen.irq, seen.supervisor);
    assert_eq!(s.peek(DATA), seen.irq - 4, "entered on the IRQ stack");
    assert_eq!(
        s.peek(seen.irq - 4),
        seen.claimed,
        "the claim address stacked there"
    );
    assert_eq!(
        s.peek(DATA + 4),
        seen.passed_on,
        "its R12 and link kept through the push on the supervisor stack"
    );
    assert_eq!(seen.supervisor_after, seen.supervisor);
}

#[test]
fn a_26_bit_claimant_called_from_an_interrupt_finds_its_claim_address_in_irq_mode() {
    let mut s = with_application(&SHARED, Bits::Bit26);
    s.poke(
        CODE,
        &[
            asm::str(13, 12, 0),
            asm::ldr(11, 13, 0),
            asm::str(11, 12, 4),
            asm::mov_pc_lr(),
        ],
    );
    assert!(install(&mut s, CLAIM, SPARE_V, CODE, DATA));
    let seen = called_from_an_interrupt(&mut s, &mut Regs::default());
    assert!(seen.came_back);
    assert_eq!(s.peek(DATA), seen.irq - 4);
    let irq_26 = psr::r15_psr(psr::Mode::Irq26.bits() | psr::I);
    assert_eq!(s.peek(DATA + 4), (seen.claimed & psr::R15_PC) | irq_26);
}
