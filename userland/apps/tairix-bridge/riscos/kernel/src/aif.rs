//! The ARM Image Format header an Absolute may begin with, read only to
//! classify the image (`plans/RISCOS-EMULATOR.md` §2.1, §4.3), as the Acorn
//! C/C++ manual lays it out: the profile it declares it runs on.

use crate::memory::Bits;

/// The bytes of an image's start the classification reads.
pub const HEADER_BYTES: u32 = 0x34;

/// Where an executable AIF header's entry sequence ends with [`MARKER`].
pub const EXIT_AT: u32 = 0x10;

/// `SWI OS_Exit`, the word at [`EXIT_AT`] that marks an AIF header.
pub const MARKER: u32 = 0xEF00_0011;

/// Where the address-mode word lies: its low byte 26 or 32, or zero in an
/// image made before the field was.
pub const ADDRESS_MODE_AT: u32 = 0x30;

/// What an image whose words at [`EXIT_AT`] and [`ADDRESS_MODE_AT`] are
/// `exit` and `mode` declares it runs on: 32-bit only where an AIF header's
/// address mode says so. Anything else, and an image with no header,
/// declares nothing, which predates the declaration and runs 26-bit.
#[must_use]
pub const fn declared(exit: u32, mode: u32) -> Bits {
    if exit == MARKER && mode & 0xFF == 32 {
        Bits::Bit32
    } else {
        Bits::Bit26
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_aif_header_s_address_mode_declares_32_bit() {
        assert_eq!(MARKER, 0xEF00_0011, "SWI OS_Exit");
        assert_eq!(declared(MARKER, 32), Bits::Bit32);
        assert_eq!(
            declared(MARKER, 0x0000_0120),
            Bits::Bit32,
            "the flags above the mode's byte leave it"
        );
        for mode in [0, 26, 0x2000, 33, 0xFF] {
            assert_eq!(declared(MARKER, mode), Bits::Bit26, "{mode:#x}");
        }
        assert_eq!(
            declared(0xE1A0_0000, 32),
            Bits::Bit26,
            "no header: the mode word is the image's code"
        );
    }
}
