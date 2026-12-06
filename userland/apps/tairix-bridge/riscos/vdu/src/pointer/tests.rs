use tairix_riscos_filing::session::{session, Session, Setup, SLOT_BYTES};
use tairix_riscos_kernel::os::Regs;

use super::{select, word_21, UNLINKED};
use crate::state::with;

/// A session with the drivers and their modules.
fn drivers() -> Session {
    session(&Setup {
        vdu: Some(crate::DRIVERS),
        modules: &crate::MODULES,
        bytes: SLOT_BYTES,
        keys: &[],
        disc: None,
    })
}

#[test]
fn a_shape_block_ending_the_address_space_reads_on_from_its_start() {
    let mut s = drivers();
    let mut os = s.kernel.os();
    let before = with(&mut os, |vdu, _| Ok(vdu.pointer.clone())).expect("the pointer");
    assert_eq!(
        word_21(&mut os, 0, u32::MAX),
        Ok(()),
        "the header past the block's last byte is the null page's, as the processor wraps"
    );
    let after = with(&mut os, |vdu, _| Ok(vdu.pointer.clone())).expect("the pointer");
    assert_eq!(after, before, "the null page names no shape");
}

#[test]
fn os_byte_106_s_top_bit_leaves_the_pointer_where_it_was_set() {
    let mut s = drivers();
    let mut os = s.kernel.os();
    let set = u32::from(UNLINKED | 3);
    let mut regs = Regs::new([106, set, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(select(&mut os, &mut regs), Ok(()));
    let pointer = with(&mut os, |vdu, _| Ok(vdu.pointer.clone())).expect("the pointer");
    assert_eq!(
        (pointer.selected, pointer.unlinked),
        (3, true),
        "shape 3, left where it was set"
    );
    regs.r[1] = 0;
    assert_eq!(select(&mut os, &mut regs), Ok(()));
    assert_eq!(regs.r[1], set, "read back as it was set");
}

/// Genuine RISC OS 5 left the setting as it was for each shape past the
/// fourth, the unlinked bit with it, and read it back: what `OS_Confirm`
/// reads the pointer by.
#[test]
fn os_byte_106_with_a_shape_past_the_fourth_changes_nothing_and_reads_the_setting() {
    let mut s = drivers();
    let mut os = s.kernel.os();
    let setting = u32::from(UNLINKED);
    let mut regs = Regs::new([106, setting, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(select(&mut os, &mut regs), Ok(()));
    let before = with(&mut os, |vdu, _| Ok(vdu.pointer.clone())).expect("the pointer");
    for ignored in [5, 0x7F, 0x85, 0xFF, 0x105] {
        regs.r[1] = ignored;
        assert_eq!(select(&mut os, &mut regs), Ok(()));
        assert_eq!(regs.r[1], setting, "{ignored:#X} reads the setting");
        let after = with(&mut os, |vdu, _| Ok(vdu.pointer.clone())).expect("the pointer");
        assert_eq!(after, before, "{ignored:#X} changes nothing");
    }
}
