//! Dynamic areas through their SWIs, with a handler in guest code, and the
//! areas the bridge's own modules keep.

use tairix_riscos_arm::psr;

use crate::memory::layout::{RISC_OS_5, SHARED};
use crate::memory::Bits;
use crate::swi::os::{CHANGE_DYNAMIC_AREA, DYNAMIC_AREA};
use crate::swi::X;
use crate::testkit::asm::{self, Condition};
use crate::testkit::{with_application, CODE, DATA};

#[test]
fn a_shrink_handler_s_message_is_the_refusal_s_text() {
    let mut s = with_application(&RISC_OS_5, Bits::Bit32);
    let message = DATA + 0x600;
    s.write(message, b"Busy\0");
    s.write(DATA + 0x700, b"Refuser\0");
    s.poke(
        CODE,
        &[
            asm::cmp_imm(0, 2),
            asm::when(Condition::Ne, asm::mov_pc_lr()),
            asm::mov(0, message),
            asm::set_flags(psr::V),
            asm::mov_pc_lr(),
        ],
    );
    let (made, _) = s.user_swi(
        X | DYNAMIC_AREA,
        [
            0,
            u32::MAX,
            0x2000,
            u32::MAX,
            0,
            0x10_0000,
            CODE,
            0,
            DATA + 0x700,
            0,
            0,
            0,
            0,
        ],
    );
    assert!(!made.flag(psr::V), "made");
    let (shrunk, _) = s.user_swi(
        X | CHANGE_DYNAMIC_AREA,
        [
            made.r[1],
            (-0x1000i32).cast_unsigned(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ],
    );
    assert!(shrunk.flag(psr::V), "refused");
    assert_eq!(s.peek(shrunk.r[0]), 0x1C1);
    assert_eq!(s.error_text(shrunk.r[0]), b"Busy");
}

#[test]
fn a_module_of_the_bridges_own_takes_none_of_26_bit_programs_room() {
    const BYTES: u32 = 0x3000;
    let mut s = with_application(&SHARED, Bits::Bit26);
    s.write(DATA, b"Program\0");
    let (made, _) = s.user_swi(
        X | DYNAMIC_AREA,
        [
            0,
            u32::MAX,
            0x1000,
            u32::MAX,
            0x80,
            0x1000,
            0,
            0,
            DATA,
            0,
            0,
            0,
            0,
        ],
    );
    assert!(!made.flag(psr::V), "made");
    let room = SHARED
        .window
        .as_ref()
        .expect("room for its programs' areas");
    assert!(room.contains(&made.r[3]), "{:#X}", made.r[3]);

    let mut os = s.kernel.os();
    let (number, base) = os
        .claim_own_area(b"Bridge", BYTES, 0x80)
        .unwrap_or_else(|_| panic!("claimed"));
    assert!(SHARED.areas.contains(&base), "{base:#X}");
    let (info, _) = s.user_swi(
        X | DYNAMIC_AREA,
        [2, number, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    );
    assert!(!info.flag(psr::V), "described");
    assert_eq!(
        (info.r[2], info.r[3], info.r[5]),
        (BYTES, base, BYTES),
        "it reserves no more than it holds"
    );
    assert_eq!(s.read(info.r[8], 7), b"Bridge\0");
}
