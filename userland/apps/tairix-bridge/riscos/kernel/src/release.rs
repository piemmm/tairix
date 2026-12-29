//! The RISC OS release whose interface the emulator implements
//! (`plans/RISCOS-EMULATOR.md` decision 2): its version answers are RISC OS
//! 5's but in machine mode, where they are the modelled machine's RISC OS's,
//! and its descriptive strings name TAIRiX Bridge, so the guest is told
//! where it is.

use tairix_inline::ArrayVec;

use crate::desktop::Depth;

/// What a session's software is told of the RISC OS it runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Release {
    /// `OS_Byte` 129's identifier.
    pub identifier: u32,
    /// The release's number.
    pub number: &'static [u8],
    /// What `OS_Byte` 0's message brackets after the number.
    pub made: &'static [u8],
    /// `OS_ReadSysInfo` 9's build date, none for a release with no build of
    /// its own to date.
    pub built: Option<&'static [u8]>,
    /// `OS_ReadSysInfo` 2's first word: the special functions chip and the
    /// I/O, memory and video controllers, a byte each.
    pub chips: u32,
    /// The numbered modes it has, from nought.
    pub numbered_modes: u32,
    /// Whether its software may select a mode beyond those: by selector or
    /// mode string, or a module's extension.
    pub extended_modes: bool,
    /// The mode, monitor type and sync an automatic setting comes to when no
    /// driver describes the display: a VGA-class monitor's, with separate
    /// syncs.
    pub auto_display: [u32; 3],
}

/// The monitor type of a VGA-class monitor.
const VGA: u32 = 3;
/// Separate horizontal and vertical syncs.
const SEPARATE_SYNCS: u32 = 0;

impl Release {
    /// `OS_ReadSysInfo` 9's operating system name: `RISC OS` and the number.
    #[must_use]
    pub fn name(&self) -> ArrayVec<u8, 40> {
        let mut text = ArrayVec::new();
        for part in [&b"RISC OS "[..], self.number] {
            // The parts are fixed, and fit.
            let _ = text.try_extend_from_slice(part);
        }
        text
    }

    /// `OS_Byte` 0's message: the name, then the bracketed part.
    #[must_use]
    pub fn os_byte_0(&self) -> ArrayVec<u8, 40> {
        let mut text = self.name();
        for part in [&b" ("[..], self.made, b")"] {
            // The parts are fixed, and fit.
            let _ = text.try_extend_from_slice(part);
        }
        text
    }
}

/// RISC OS 5.30's: the date it was made, and its controllers each
/// unspecified, there being none.
pub const RISC_OS_5: Release = Release {
    identifier: 0xAA,
    number: RELEASE,
    made: BUILT_ON,
    built: Some(BUILD_DATE),
    chips: 0xFFFF_FF00,
    numbered_modes: tairix_vdu::mode::MODE_COUNT,
    extended_modes: true,
    auto_display: [tairix_vdu::mode::DEFAULT_MODE, VGA, SEPARATE_SYNCS],
};

/// RISC OS 3.10's, as an Archimedes in machine mode answers: its message
/// names the emulator and it gives no build date, its controllers are IOC,
/// `MEMC1a` and `VIDC1a` with no special functions chip, each numbered
/// nought, and its modes are numbered nought to 28. Another mode would
/// program VIDC1's timing registers, which tier 1 does not model. A VGA
/// monitor starts it in mode 27, 640 by 480 in 16 colours, as the PRM's
/// `Service_MonitorLeadTranslation` gives its table.
pub const RISC_OS_3_10: Release = Release {
    identifier: 0xA4,
    number: b"3.10",
    made: PLATFORM,
    built: None,
    chips: 0,
    numbered_modes: 29,
    extended_modes: false,
    auto_display: [27, VGA, SEPARATE_SYNCS],
};

/// The release.
pub const RELEASE: &[u8] = b"5.30";
/// `OS_ReadSysInfo` 9's platform name.
pub const PLATFORM: &[u8] = b"TAIRiX Bridge";
/// The five-byte time the ROM was made: its files' stamp, 24 Apr 2024 at
/// 16:29:06.62, as genuine RISC OS 5.30's are stamped.
pub const ROM_STAMP: u64 = 0x5B_56B1_7646;
/// That time as `OS_ReadSysInfo` 9 gives the build date, in the PRM's
/// standard date format.
pub const BUILD_DATE: &[u8] = b"Wed,24 Apr 2024.16:29:06";
/// That time's day as a message gives it: `24 Apr 2024`.
pub const BUILT_ON: &[u8] = BUILD_DATE.split_at(4).1.split_at(11).0;
/// The five-byte time RISC OS 3.5 came out, with the Risc PC on 15 April
/// 1994: the first RISC OS to show more than 256 colours at once, and to run
/// on anything but the Archimedes and its kin.
pub const RISC_PC: u64 = 0x45_4682_2E00;

/// What software was made for, by when it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Era {
    /// The Archimedes and its kin, before RISC OS 3.5.
    Archimedes,
    /// The Risc PC or anything since, or what no date says.
    Later,
}

impl Era {
    /// That of software made at five-byte time `made`, none for one with no
    /// date.
    #[must_use]
    pub const fn of(made: Option<u64>) -> Self {
        match made {
            Some(made) if made < RISC_PC => Self::Archimedes,
            _ => Self::Later,
        }
    }

    /// The depth its software expects the desktop at: the Wimp's sixteen
    /// colours, which it was made on, or all there are.
    #[must_use]
    pub const fn desktop_depth(self) -> Depth {
        match self {
            Self::Archimedes => Depth::Bits4,
            Self::Later => Depth::Bits32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_release_names_itself_as_os_byte_0_gives_it() {
        assert_eq!(&RISC_OS_5.os_byte_0()[..], b"RISC OS 5.30 (24 Apr 2024)");
        assert_eq!(
            &RISC_OS_3_10.os_byte_0()[..],
            b"RISC OS 3.10 (TAIRiX Bridge)"
        );
        assert_eq!(RISC_OS_3_10.identifier, 0xA4, "RISC OS 3.10 and 3.11");
    }

    #[test]
    fn os_read_sys_info_9_names_each_release_and_its_build_where_it_has_one() {
        assert_eq!(&RISC_OS_5.name()[..], b"RISC OS 5.30");
        assert_eq!(RISC_OS_5.built, Some(BUILD_DATE));
        assert_eq!(&RISC_OS_3_10.name()[..], b"RISC OS 3.10");
        assert_eq!(RISC_OS_3_10.built, None);
    }

    #[test]
    fn the_dates_are_the_rom_stamp_s() {
        let midnight = |year, month, day| {
            let days = tairix_abi::time::days_from_civil(year, month, day)
                .and_then(|days| u64::try_from(days).ok())
                .expect("a day after 1970");
            crate::os::UNIX_EPOCH + days * crate::clock::CENTISECONDS_PER_DAY
        };
        let into_day = ROM_STAMP - midnight(2024, 4, 24);
        assert!(
            into_day < crate::clock::CENTISECONDS_PER_DAY,
            "the stamp's own day"
        );
        let seconds = into_day / 100;
        let time = [seconds / 3600, seconds / 60 % 60, seconds % 60];
        assert_eq!(time, [16, 29, 6]);
        assert_eq!(BUILT_ON, b"24 Apr 2024", "the day the build date names");
        assert_eq!(RISC_PC, midnight(1994, 4, 15));
        assert_eq!(&BUILD_DATE[16..], b"16:29:06");
    }
}
