use super::*;

/// The next slots genuine RISC OS 5's `Wimp_SlotSize` left for each R1, in
/// its four-kilobyte pages.
#[test]
fn a_next_slot_rounds_up_to_whole_pages_and_wraps_as_recorded() {
    for (asked, kept) in [
        (0, 0),
        (1, 0x1000),
        (0x1000, 0x1000),
        (0x1001, 0x2000),
        (0x10_0000, 0x10_0000),
        (0x7FFF_FFFF, 0x8000_0000),
        (0xFFFF_F001, 0),
        (0xFFFF_FFFE, 0),
    ] {
        assert_eq!(round_to_pages(asked, 0x1000), kept, "{asked:#X}");
    }
}

#[test]
fn a_larger_page_rounds_to_its_own_multiple() {
    assert_eq!(round_to_pages(0x8001, 0x8000), 0x1_0000);
    assert_eq!(round_to_pages(0x8000, 0x8000), 0x8000);
}
