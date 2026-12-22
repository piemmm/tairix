//! The firmware the radios this driver binds run: each file pinned to the
//! bytes of a fixed upstream commit, which the image build fetches against
//! and the driver holds every read to.
//!
//! The CYW43455 and CYW43456 are revisions of one chip (id `0x4345`) and run
//! different images; the chip's revision chooses, as the vendor's own driver
//! chooses (revision 9 the 43456, revisions 6 to 8 and from 10 the 43455).

use tairix_abi::driver::firmware::FirmwarePin;

/// The pinned upstream commit's firmware tree.
macro_rules! upstream {
    ($path:literal) => {
        concat!(
            "https://raw.githubusercontent.com/RPi-Distro/firmware-nonfree/",
            "c91cd2804cf7463aab913e7247c176049f16bbd6/debian/config/brcm80211/",
            $path
        )
    };
}

/// One radio's firmware: the image its processor runs, the board's NVRAM
/// text and the regulatory database the image loads.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FirmwareSet {
    /// The processor's image.
    pub image: FirmwarePin,
    /// The board's NVRAM, as text.
    pub nvram: FirmwarePin,
    /// The country-locale-matrix blob.
    pub clm: FirmwarePin,
}

/// The CYW43455's firmware.
pub const CYW43455: FirmwareSet = FirmwareSet {
    image: FirmwarePin {
        name: "cyfmac43455-sdio-standard.bin",
        size: 609_309,
        sha256: [
            0xd6, 0x08, 0xf8, 0x66, 0x58, 0x25, 0x19, 0xc0, 0xa2, 0x8d, 0x86, 0xdb, 0x43, 0x04,
            0x0f, 0x4f, 0x1b, 0x98, 0xdd, 0x1d, 0x15, 0x3e, 0x72, 0xe9, 0x75, 0x25, 0x86, 0x54,
            0x6b, 0x4a, 0x36, 0xc3,
        ],
        source: upstream!("cypress/cyfmac43455-sdio-standard.bin"),
    },
    nvram: FirmwarePin {
        name: "brcmfmac43455-sdio.txt",
        size: 2_074,
        sha256: [
            0xca, 0x70, 0x9b, 0xe8, 0x1a, 0x78, 0xbd, 0xb6, 0x93, 0x29, 0x36, 0x37, 0x4f, 0x39,
            0x94, 0x3a, 0xcb, 0xd7, 0xaf, 0x07, 0xfa, 0xe6, 0x15, 0x10, 0x11, 0x12, 0x75, 0x99,
            0xa3, 0xce, 0x9e, 0x3d,
        ],
        source: upstream!("brcm/brcmfmac43455-sdio.txt"),
    },
    clm: FirmwarePin {
        name: "cyfmac43455-sdio.clm_blob",
        size: 2_676,
        sha256: [
            0x98, 0x23, 0x84, 0x2c, 0xae, 0x9f, 0xb9, 0xa5, 0xdd, 0x1e, 0x5f, 0xb3, 0x1f, 0x59,
            0x55, 0x16, 0xec, 0x7d, 0xee, 0xe3, 0x41, 0x35, 0x4b, 0xef, 0x30, 0xbb, 0x30, 0x26,
            0xee, 0xe2, 0x9c, 0xc1,
        ],
        source: upstream!("cypress/cyfmac43455-sdio.clm_blob"),
    },
};

/// The CYW43456's firmware.
pub const CYW43456: FirmwareSet = FirmwareSet {
    image: FirmwarePin {
        name: "brcmfmac43456-sdio.bin",
        size: 495_898,
        sha256: [
            0xdd, 0xf8, 0x3f, 0x21, 0x00, 0x88, 0x5b, 0x16, 0x6b, 0xe5, 0x2d, 0x21, 0xc8, 0x96,
            0x6d, 0xb1, 0x64, 0xfd, 0xd4, 0xe1, 0xd8, 0x16, 0xac, 0xa2, 0xac, 0xc6, 0x7e, 0xe9,
            0xcc, 0x28, 0xd7, 0x26,
        ],
        source: upstream!("brcm/brcmfmac43456-sdio.bin"),
    },
    nvram: FirmwarePin {
        name: "brcmfmac43456-sdio.txt",
        size: 2_053,
        sha256: [
            0x44, 0xe0, 0xbb, 0x32, 0x2d, 0xc1, 0xf3, 0x9a, 0x4b, 0x0a, 0x89, 0xf3, 0x0f, 0xfd,
            0xd2, 0x8b, 0xc9, 0x3f, 0x7d, 0x7a, 0xaf, 0x53, 0x4d, 0x06, 0xd2, 0x29, 0xfe, 0x56,
            0xf6, 0x19, 0x81, 0x94,
        ],
        source: upstream!("brcm/brcmfmac43456-sdio.txt"),
    },
    clm: FirmwarePin {
        name: "brcmfmac43456-sdio.clm_blob",
        size: 7_163,
        sha256: [
            0x2d, 0xbd, 0x7d, 0x22, 0xfc, 0x9a, 0xf0, 0xeb, 0x56, 0x0c, 0xea, 0xb4, 0x5b, 0x19,
            0x64, 0x6d, 0x21, 0x1b, 0xc7, 0xb3, 0x4a, 0x1d, 0xd0, 0x0c, 0x6b, 0xfa, 0xc5, 0xdd,
            0x6b, 0xa2, 0x5e, 0x8a,
        ],
        source: upstream!("brcm/brcmfmac43456-sdio.clm_blob"),
    },
};

/// The licence the CYW43455's files are redistributed under.
const LICENCE_CYPRESS: FirmwarePin = FirmwarePin {
    name: "LICENCE.cypress",
    size: 8_914,
    sha256: [
        0xae, 0x0d, 0xb6, 0xcc, 0x4d, 0xb3, 0x39, 0x41, 0x14, 0x8d, 0xf0, 0xf6, 0x7d, 0xe5, 0x3e,
        0x76, 0xa7, 0x7b, 0x1b, 0x5a, 0x46, 0xb3, 0x16, 0x5e, 0xdb, 0x70, 0x40, 0xaa, 0x27, 0x50,
        0x01, 0x5f,
    ],
    source: "https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git/plain/LICENCE.cypress?h=20251011",
};

/// The licence the CYW43456's files are redistributed under.
const LICENCE_BROADCOM: FirmwarePin = FirmwarePin {
    name: "LICENCE.broadcom_bcm43xx",
    size: 4_178,
    sha256: [
        0xb1, 0x60, 0x56, 0xfc, 0x91, 0xb8, 0x2a, 0x0e, 0x3e, 0x8d, 0xe8, 0xf8, 0x6c, 0x2d, 0xac,
        0x98, 0x20, 0x1a, 0xa9, 0xdc, 0x3c, 0xbd, 0x33, 0xe8, 0xd3, 0x8f, 0x1b, 0x08, 0x7f, 0xce,
        0xc3, 0x0d,
    ],
    source: "https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git/plain/LICENCE.broadcom_bcm43xx?h=20251011",
};

/// Every file the driver's bundle carries in its firmware directory, the
/// licences beside the files they cover.
pub const FIRMWARE: &[FirmwarePin] = &[
    CYW43455.image,
    CYW43455.nvram,
    CYW43455.clm,
    LICENCE_CYPRESS,
    CYW43456.image,
    CYW43456.nvram,
    CYW43456.clm,
    LICENCE_BROADCOM,
];

/// The firmware a 4345 of revision `revision` runs, or [`None`] for the
/// revisions before 6, a part no pinned image runs.
#[must_use]
pub const fn for_revision(revision: u8) -> Option<&'static FirmwareSet> {
    match revision {
        9 => Some(&CYW43456),
        0..=5 => None,
        _ => Some(&CYW43455),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_revision_chooses_the_image() {
        assert_eq!(for_revision(6), Some(&CYW43455));
        assert_eq!(for_revision(7), Some(&CYW43455));
        assert_eq!(for_revision(9), Some(&CYW43456));
        assert_eq!(for_revision(10), Some(&CYW43455));
        assert_eq!(for_revision(5), None);
    }

    #[test]
    fn every_set_is_in_the_bundle() {
        for set in [CYW43455, CYW43456] {
            for pin in [set.image, set.nvram, set.clm] {
                assert!(FIRMWARE.contains(&pin), "{}", pin.name);
            }
        }
    }
}
