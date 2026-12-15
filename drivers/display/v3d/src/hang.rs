//! The hang report: what the GPU's status registers and activity counters
//! read as a reset stops the work it runs, so work stalled on the hardware
//! states where it stalled. The counters run from each reset, zeroed as each
//! frame or compute job starts, so what they count is that work's alone.
//! Sources are the 4.2's, read from the MIT counter table of the Mesa
//! `broadcom` driver.

use tairix_abi::{DriverError, LOG_FIELDS_MAX};

use crate::platform::Windows;
use crate::regs::{self, Reg};

/// Each register the report reads, with the key it is logged under.
pub const PROBES: &[(&str, Reg)] = &[
    ("axicfg", regs::HUB_AXICFG),
    ("hub_int_sts", regs::HUB_INT_STS),
    ("int_sts", regs::CTL_INT_STS),
    ("l2tcactl", regs::CTL_L2TCACTL),
    ("ct0cs", regs::CLE_CT0CS),
    ("ct0ca", regs::CLE_CT0CA),
    ("ct1cs", regs::CLE_CT1CS),
    ("ct1ca", regs::CLE_CT1CA),
    ("bpca", regs::PTB_BPCA),
    ("bpcs", regs::PTB_BPCS),
    ("gmp_status", regs::GMP_STATUS),
    ("gmp_cfg", regs::GMP_CFG),
    ("gmp_vio_addr", regs::GMP_VIO_ADDR),
    ("csd_status", regs::CSD_STATUS),
    ("csd_cfg0", regs::CSD_CURRENT_CFG[0]),
    ("csd_cfg1", regs::CSD_CURRENT_CFG[1]),
    ("csd_cfg2", regs::CSD_CURRENT_CFG[2]),
    ("csd_cfg3", regs::CSD_CURRENT_CFG[3]),
    ("csd_cfg4", regs::CSD_CURRENT_CFG[4]),
    ("csd_cfg5", regs::CSD_CURRENT_CFG[5]),
    ("csd_cfg6", regs::CSD_CURRENT_CFG[6]),
    ("csd_id0", regs::CSD_CURRENT_ID0),
    ("csd_id1", regs::CSD_CURRENT_ID1),
    ("fdbgo", regs::ERR_FDBGO),
    ("fdbgb", regs::ERR_FDBGB),
    ("fdbgs", regs::ERR_FDBGS),
    ("err_stat", regs::ERR_STAT),
];

/// Each counter the report reads, with the key it is logged under and the
/// source it counts: the QPUs and their caches, the TMU, each way into the
/// L2T and its stalls, and the reads and writes leaving the L2T and the core
/// for memory. The GMP's own reads are not counted: they load a protection
/// table the driver never gives it.
pub const COUNTERS: &[(&str, u32)] = &[
    ("cycles", 32),
    ("compute_active", 86),
    ("cle_active", 55),
    ("qpu_idle", 13),
    // Vertex, coordinate or user shading, which compute is.
    ("qpu_user_active", 14),
    ("qpu_frag_active", 15),
    ("qpu_user_stalled", 33),
    ("qpu_valid", 16),
    ("qpu_tmu_wait", 17),
    ("icache_hits", 20),
    ("icache_misses", 21),
    ("ucache_hits", 22),
    ("ucache_misses", 23),
    ("tmu_quads", 24),
    ("tmu_misses", 25),
    ("tmu_stalled", 54),
    ("l2t_hits", 30),
    ("l2t_misses", 31),
    ("l2t_no_id_stalls", 50),
    ("l2t_queue_stalls", 51),
    ("l2t_slc0_reads", 60),
    ("l2t_slc1_reads", 61),
    ("l2t_cle_reads", 57),
    ("l2t_tmu_reads", 56),
    ("l2t_tmu_writes", 52),
    ("l2t_tmu_write_misses", 63),
    ("l2t_mem_reads", 76),
    ("l2t_mem_writes", 72),
    ("mem_reads", 75),
    ("mem_writes", 71),
];

/// [`COUNTERS`]' sources as [`regs::PCTR_SRC`] holds them.
const SOURCES: [u32; COUNTERS.len().div_ceil(4)] = sources();

/// The counters [`COUNTERS`] runs, one bit each.
const COUNTING: u32 = counting();

const _: () = assert!(
    PROBES.len() < LOG_FIELDS_MAX && COUNTERS.len() < LOG_FIELDS_MAX,
    "each half of the report fits one record beside the field it adds"
);

const _: () = assert!(
    !COUNTERS.is_empty() && COUNTERS.len() <= regs::PCTR.len(),
    "a hardware counter for each counted source"
);

const fn sources() -> [u32; COUNTERS.len().div_ceil(4)] {
    let mut words = [0; COUNTERS.len().div_ceil(4)];
    let mut at = 0;
    while at < COUNTERS.len() {
        let source = COUNTERS[at].1;
        assert!(source < 0x80, "a 4.2 source is seven bits");
        words[at / 4] |= source << (8 * (at % 4));
        at += 1;
    }
    words
}

const fn counting() -> u32 {
    let mut mask = 0;
    let mut at = 0;
    while at < COUNTERS.len() {
        mask |= 1 << at;
        at += 1;
    }
    mask
}

/// What each of [`PROBES`] reads, `None` where its read is refused.
pub(crate) fn probe<W: Windows>(windows: &W) -> [Option<u32>; PROBES.len()] {
    core::array::from_fn(|at| PROBES.get(at).and_then(|&(_, reg)| windows.read(reg).ok()))
}

/// What each of [`COUNTERS`] counted since the work began, and the counters
/// that wrapped, a bit each in [`COUNTERS`]' order: `None` where a read is
/// refused.
pub(crate) fn count<W: Windows>(windows: &W) -> ([Option<u32>; COUNTERS.len()], Option<u32>) {
    let counts =
        core::array::from_fn(|at| regs::PCTR.get(at).and_then(|&reg| windows.read(reg).ok()));
    (counts, windows.read(regs::PCTR_OVERFLOW).ok())
}

/// Point the counters at their sources and start them: each start of work
/// zeroes them.
pub(crate) fn arm<W: Windows>(windows: &mut W) -> Result<(), DriverError> {
    for (&reg, &word) in regs::PCTR_SRC.iter().zip(&SOURCES) {
        windows.write(reg, word)?;
    }
    windows.write(regs::PCTR_EN, COUNTING)
}

/// Zero the counters and what they wrapped, ahead of starting work.
pub(crate) fn zero<W: Windows>(windows: &mut W) -> Result<(), DriverError> {
    windows.write(regs::PCTR_CLR, COUNTING)?;
    windows.write(regs::PCTR_OVERFLOW, COUNTING)
}

#[cfg(test)]
mod tests {
    use alloc::collections::BTreeSet;
    use alloc::vec::Vec;

    use tairix_abi::FieldName;

    use super::{COUNTERS, COUNTING, PROBES, SOURCES};
    use crate::regs::{self, Window, WINDOW_BYTES};

    #[test]
    fn every_key_is_a_field_name_of_its_own() {
        let keys: Vec<&str> = PROBES
            .iter()
            .map(|&(key, _)| key)
            .chain(COUNTERS.iter().map(|&(key, _)| key))
            .chain(["work", "wrapped"])
            .collect();
        for key in &keys {
            assert!(FieldName::new(key).is_ok(), "{key}");
        }
        assert_eq!(keys.iter().collect::<BTreeSet<_>>().len(), keys.len());
    }

    #[test]
    fn every_probe_is_a_word_of_the_page_mapped() {
        for &(key, reg) in PROBES {
            assert!(reg.offset % 4 == 0 && reg.offset < WINDOW_BYTES, "{key}");
        }
        assert!(regs::PCTR_SRC
            .iter()
            .chain(&regs::PCTR)
            .all(|reg| reg.window == Window::Core && reg.offset < WINDOW_BYTES));
    }

    /// Each counter's source lands in its own byte of the source registers,
    /// counter 0 lowest, and only the counters given a source count.
    #[test]
    fn each_counter_is_given_its_source_and_only_those_count() {
        for (at, &(key, source)) in COUNTERS.iter().enumerate() {
            let word = SOURCES[at / 4];
            assert_eq!((word >> (8 * (at % 4))) & 0x7f, source, "{key}");
        }
        let counted = u32::try_from(COUNTERS.len()).expect("a count");
        assert_eq!(COUNTING.count_ones(), counted);
        assert_eq!(COUNTING.trailing_ones(), counted);
    }
}
