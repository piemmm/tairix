//! What machine mode's integration tests share: an Archimedes's session in
//! mode 12, before its first frame or with one shown, a session outside
//! machine mode, a 26-bit program run in either, VIDC1's depths, and the
//! screen shown started anywhere.

#![allow(
    dead_code,
    reason = "each test crate including this uses the helpers its own tests need"
)]

use tairix_riscos_filing::session::{machine_session, shared_session, Session, Setup, SLOT_BYTES};
use tairix_riscos_kernel::machine::Machine;
use tairix_riscos_kernel::memory::Bits;
use tairix_riscos_kernel::os::{Ended, Fail, Outcome, Regs, Unwind};
use tairix_riscos_kernel::swi::os::{READ_DYNAMIC_AREA, WORD, WRITE_C};
use tairix_riscos_kernel::swi::X;

/// Where a test's program runs from, and what it is given at R12.
pub const CODE: u32 = 0x8000;
pub const RESULTS: u32 = 0x9000;
/// Where a test asks the VDU drivers its questions.
pub const QUESTIONS: u32 = 0xA000;
/// Modes of each depth VIDC1 shows, one showing each pixel twice.
pub const MODES: [u8; 7] = [0, 1, 2, 9, 12, 13, 15];

/// `SWI OS_EnterOS`.
pub const ENTER_OS: u32 = 0xEF00_0016;
/// `TEQP PC, #0`, then the `MOV R0, R0` that lets the change of mode settle.
pub const USER_MODE: [u32; 2] = [0xE33F_F000, 0xE1A0_0000];
/// `MOV R0, #19`, `SWI OS_Byte`: a wait for the vertical sync.
pub const AWAIT_FRAME: [u32; 2] = [0xE3A0_0013, 0xEF00_0006];
/// `SWI OS_Exit`.
pub const EXIT: u32 = 0xEF00_0011;

/// What a test's session is made with: the VDU drivers and their modules.
pub fn setup() -> Setup<'static> {
    Setup {
        vdu: Some(tairix_riscos_vdu::DRIVERS),
        modules: &tairix_riscos_vdu::MODULES,
        bytes: SLOT_BYTES,
        keys: &[],
        disc: None,
    }
}

/// An Archimedes's session in mode 12, no frame yet shown.
pub fn unframed() -> Session {
    let chips =
        tairix_riscos_machine::chips(Some(Machine::Archimedes)).expect("room for the chips");
    let mut session = machine_session(&setup(), Machine::Archimedes, chips);
    vdu(&mut session, &[22, 12]);
    session
}

/// An Archimedes's session in mode 12, a frame shown.
pub fn archimedes() -> Session {
    let mut session = unframed();
    let mut code = AWAIT_FRAME.to_vec();
    code.push(EXIT);
    assert_eq!(
        run(&mut session, &code, &[]),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    session
}

/// A session outside machine mode, as the front end makes one for a 26-bit
/// program.
pub fn shared() -> Session {
    let absent = tairix_riscos_machine::chips(None).expect("room for their absence");
    shared_session(&setup(), absent)
}

/// `bytes` written to the VDU drivers.
pub fn vdu(session: &mut Session, bytes: &[u8]) {
    for &byte in bytes {
        call(session, WRITE_C, &[u32::from(byte)]);
    }
}

/// SWI `swi` called with R0 onwards `r`: its registers on exit.
pub fn call(session: &mut Session, swi: u32, r: &[u32]) -> Regs {
    let mut regs = Regs::default();
    regs.r[..r.len()].copy_from_slice(r);
    session
        .kernel
        .os()
        .perform(X | swi, &mut regs)
        .expect("called");
    regs
}

/// `code` run from [`CODE`] in 26-bit user mode, R0 onwards
/// `registers` and R12 [`RESULTS`]: how its run ended.
pub fn run(session: &mut Session, code: &[u32], registers: &[u32]) -> Outcome {
    run_in(session, Bits::Bit26, code, registers)
}

/// As [`run`], in a processor mode of `bits`.
pub fn run_in(session: &mut Session, bits: Bits, code: &[u32], registers: &[u32]) -> Outcome {
    {
        let mut os = session.kernel.os();
        os.write_words(CODE, code).expect("loaded");
        let entered = os.enter_application(bits, CODE, |r| {
            r[..registers.len()].copy_from_slice(registers);
            r[12] = RESULTS;
        });
        assert!(
            matches!(entered, Fail::Unwind(Unwind::Transfer)),
            "{entered:?}"
        );
    }
    session.run(1 << 20)
}

/// Where screen memory begins.
pub fn screen_base(session: &mut Session) -> u32 {
    call(session, READ_DYNAMIC_AREA, &[2]).r[0]
}

/// The bytes screen memory holds.
pub fn screen_size(session: &mut Session) -> u32 {
    call(session, READ_DYNAMIC_AREA, &[2]).r[1]
}

/// The screen shown started `offset` into screen memory, as `OS_Word` 22
/// starts it.
pub fn show_from(session: &mut Session, offset: u32) {
    let mut block = [2; 5];
    block[1..].copy_from_slice(&offset.to_le_bytes());
    session
        .kernel
        .os()
        .write_bytes(QUESTIONS, &block)
        .expect("the block");
    call(session, WORD, &[22, QUESTIONS]);
}
