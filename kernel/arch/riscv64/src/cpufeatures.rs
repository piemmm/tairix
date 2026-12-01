//! riscv64 CPU feature detection and cycle counter.
//!
//! Implements the Arch HAL
//! [`CpuFeatures`](tairix_arch_api::CpuFeatures) and
//! [`CpuCycles`](tairix_arch_api::CpuCycles) surfaces for riscv64.
//!
//! RISC-V advertises its extensions to a kernel running in **S-mode**
//! through the device-tree `riscv,isa` string only: the base ISA and the
//! single-letter standard extensions (including the `V` vector extension)
//! and the multi-letter extensions (`Zbb`, `Zbc`, `Zbkc`, …) all appear
//! there. The `misa` CSR reports the same base/single-letter set, but it
//! is a **Machine-mode** CSR (address `0x301`): a `csrr misa` executed in
//! S-mode raises an illegal-instruction exception, so this port never
//! reads it (the extensions come from the device tree's `riscv,isa`, as
//! OpenSBI reads them, not from `misa`). The handle carries each CPU's
//! set, parsed from its own hart's ISA string ([`crate::fdt::each_hart`]),
//! so harts of different makes each report their own.
//!
//! The cycle counter is the architectural `time` CSR (`rdtime`) — a
//! fixed-rate, monotonically-increasing counter always available to
//! S-mode on the QEMU `virt` platform. Like the aarch64 `CNTVCT_EL0`
//! choice it is a wall-time proxy the `lib/cpuops` harness measures
//! deltas over, which is sufficient to rank two equally-correct
//! routines and needs no `rdcycle` counter-enable wiring.
//!
//! Only the architecture port parses the ISA string, so detection lives
//! here. The decoder (`features_from_isa_string`) is pure and host-tested.

use tairix_arch_api::{
    CoreType, CpuCycles, CpuFeature, CpuFeatureSet, CpuFeatures, CpuId, FeatureProfile,
    FeatureSupport,
};

/// Whether an ISA string is RV64, and the extensions it names, each single
/// letter a name of its own: `"rv64imafdc_zbb"` names `i`, `m`, `a`, `f`, `d`,
/// `c` and `zbb`. The RISC-V grammar starts the multi-letter part at an
/// underscore, or at the first `s`, `z` or `x` of a string that omits one.
fn isa_string_names(isa: &str) -> (bool, impl Iterator<Item = &str>) {
    let (rv64, rest) = match isa.strip_prefix("rv64") {
        Some(rest) => (true, rest),
        None => (false, isa.strip_prefix("rv32").unwrap_or(isa)),
    };
    let (single, multi) = rest.split_at(rest.find(['_', 's', 'z', 'x']).unwrap_or(rest.len()));
    let letters = single
        .char_indices()
        .map(move |(at, letter)| &single[at..at + letter.len_utf8()]);
    let words = multi.split('_').filter(|name| !name.is_empty());
    (rv64, letters.chain(words))
}

/// The standard extensions this port tracks among those `names` names. An
/// unrecognised name is ignored (an honest "not one we gate on"), never
/// guessed.
fn features_named<'a>(names: impl Iterator<Item = &'a str>) -> CpuFeatureSet {
    names.fold(CpuFeatureSet::EMPTY, |set, name| match name {
        "v" => set.with(CpuFeature::VectorV),
        "zbb" => set.with(CpuFeature::Zbb),
        "zbc" => set.with(CpuFeature::Zbc),
        "zbkc" => set.with(CpuFeature::Zbkc),
        _ => set,
    })
}

/// Whether `names` names every base extension this kernel image is built
/// for (`rv64gc`, `g` standing for `imafd`).
fn names_image_base<'a>(names: impl Iterator<Item = &'a str>) -> bool {
    const IMAGE_BASE: [&str; 6] = ["i", "m", "a", "f", "d", "c"];
    const G: u8 = 0b01_1111;
    let seen = names.fold(0u8, |seen, name| match name {
        "g" => seen | G,
        _ => IMAGE_BASE
            .iter()
            .position(|&base| base == name)
            .map_or(seen, |at| seen | 1 << at),
    });
    seen == (1 << IMAGE_BASE.len()) - 1
}

/// Decode the standard extensions this port tracks from a device-tree
/// `riscv,isa` string (e.g. `"rv64imafdc_zba_zbb_zbc"`).
#[must_use]
pub fn features_from_isa_string(isa: &str) -> CpuFeatureSet {
    features_named(isa_string_names(isa).1)
}

/// Whether a device-tree `riscv,isa` string names a hart that runs this
/// kernel image: RV64 with every base extension the image is built for.
#[must_use]
pub fn runs_image(isa: &str) -> bool {
    let (rv64, names) = isa_string_names(isa);
    rv64 && names_image_base(names)
}

/// Decode the standard extensions this port tracks from a device tree's
/// `riscv,isa-extensions` list.
#[must_use]
pub fn features_from_isa_extensions<'a>(
    extensions: impl Iterator<Item = &'a str>,
) -> CpuFeatureSet {
    features_named(extensions)
}

/// Whether a device tree's `riscv,isa-base` and `riscv,isa-extensions` name
/// a hart that runs this kernel image: RV64 with every base extension the
/// image is built for.
#[must_use]
pub fn runs_image_listed<'a>(base: &str, extensions: impl Iterator<Item = &'a str>) -> bool {
    base.starts_with("rv64") && names_image_base(extensions)
}

/// riscv64 implementation of the Arch HAL CPU-feature surface.
///
/// Carries each dense CPU's extensions, parsed from its hart's device-tree
/// `riscv,isa` string — the only place a kernel running in S-mode can read
/// them (the `misa` CSR is Machine-mode-only, so `csrr misa` would raise an
/// illegal instruction at S-mode). A CPU it carries no set for reports none:
/// the honest state before the device tree is read.
#[derive(Debug, Default, Clone, Copy)]
pub struct CpuFeatureDetect {
    per_cpu: &'static [CpuFeatureSet],
}

impl CpuFeatureDetect {
    /// A handle reporting no extensions for any CPU.
    #[must_use]
    pub const fn new() -> Self {
        Self { per_cpu: &[] }
    }

    /// A handle reporting `per_cpu[cpu]` for each dense CPU id, the
    /// extensions its hart's `riscv,isa` names.
    #[must_use]
    pub const fn per_cpu(per_cpu: &'static [CpuFeatureSet]) -> Self {
        Self { per_cpu }
    }

    /// The honest declaration for riscv64: the device-tree `riscv,isa`
    /// string covers the extensions this port gates on.
    #[must_use]
    pub const fn declared_profile() -> FeatureProfile {
        FeatureProfile {
            isa_features: FeatureSupport::Supported,
            core_identity: FeatureSupport::Supported,
        }
    }
}

impl CpuFeatures for CpuFeatureDetect {
    fn detect(&self, cpu: CpuId) -> CpuFeatureSet {
        // The vector unit is present but unusable: this port switches no
        // vector state, so every task runs with `sstatus.VS` off.
        usize::try_from(cpu)
            .ok()
            .and_then(|cpu| self.per_cpu.get(cpu))
            .copied()
            .unwrap_or(CpuFeatureSet::EMPTY)
            .without(CpuFeature::VectorV)
    }

    fn core_type(&self, _cpu: CpuId) -> CoreType {
        // riscv64 has no compact single-register model identity like MIDR
        // or the CPUID signature; `mvendorid`/`marchid`/`mimpid` are
        // often zero on virtual platforms. Report the honest unknown —
        // the ops-table key falls back to the (homogeneous) default,
        // which is correct for the single-core-type targets today.
        CoreType::UNKNOWN
    }

    fn profile(&self) -> FeatureProfile {
        Self::declared_profile()
    }
}

/// riscv64 implementation of the Arch HAL cycle-counter surface (the
/// architectural `time` CSR read via `rdtime`).
#[derive(Debug, Default, Clone, Copy)]
pub struct CpuCycleCounter;

impl CpuCycleCounter {
    /// Construct the riscv64 cycle-counter handle.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl CpuCycles for CpuCycleCounter {
    fn cpu_cycles(&self) -> u64 {
        // Reuse the one `time`-CSR reader the monotonic clock uses, so the
        // benchmark and the clock can never disagree on the counter (the
        // host substitute is a strictly-increasing stub).
        crate::kernel_arch::read_time()
    }

    fn cycles_monotonic_hint(&self) -> bool {
        // The `time` CSR is the architectural fixed-frequency monotonic
        // counter: a reliable constant-rate time base by definition.
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tairix_arch_api::{cpucycles, cpufeatures};

    #[test]
    fn a_hart_runs_the_image_only_with_its_whole_base() {
        assert!(runs_image("rv64imafdc"));
        assert!(runs_image("rv64gc"));
        assert!(runs_image("rv64imafdch_zicsr_zifencei_zba_zbb"));
        assert!(runs_image("rv64gcsu"));
        assert!(runs_image("rv64imafdczicsr"));
        // An FPU-less monitor core, as a SiFive board's hart 0 is.
        assert!(!runs_image("rv64imac"));
        assert!(!runs_image("rv64g"));
        assert!(!runs_image("rv32imafdc"));
        assert!(!runs_image("RV64IMAFDC"));
        assert!(!runs_image(""));
        // A `c` met only past the single letters is no `C`.
        assert!(!runs_image("rv64imafd_zca"));
    }

    #[test]
    fn isa_string_multi_letter_extensions_decode() {
        let set = features_from_isa_string("rv64imafdc_zba_zbb_zbc_zbkc");
        assert!(set.contains(CpuFeature::Zbb));
        assert!(set.contains(CpuFeature::Zbc));
        assert!(set.contains(CpuFeature::Zbkc));
        // `zba` is not one we gate on, so it is silently ignored.
        assert!(!set.contains(CpuFeature::VectorV));
    }

    #[test]
    fn isa_string_single_letter_vector_decodes() {
        // The single-letter `v` in the base cluster is recognised.
        let set = features_from_isa_string("rv64imafdcv_zbb");
        assert!(set.contains(CpuFeature::VectorV));
        assert!(set.contains(CpuFeature::Zbb));
    }

    /// The image check and the decode read one string the same way: a
    /// multi-letter extension a string runs on without an underscore is
    /// still one.
    #[test]
    fn an_isa_string_is_split_alike_for_the_image_and_its_extensions() {
        assert!(runs_image("rv64imafdczbb"));
        assert!(features_from_isa_string("rv64imafdczbb").contains(CpuFeature::Zbb));
        assert!(!features_from_isa_string("rv64imafdczbb_zbc").contains(CpuFeature::VectorV));
        assert!(features_from_isa_string("rv64imafdczbb_zbc").contains(CpuFeature::Zbc));
        // `s`-prefixed extensions end the single letters too.
        assert!(!features_from_isa_string("rv64imafdcsvnapot").contains(CpuFeature::VectorV));
    }

    #[test]
    fn a_listed_isa_runs_the_image_only_with_its_whole_base() {
        let names = |list: &'static [&'static str]| list.iter().copied();
        let rv64gc = &["i", "m", "a", "f", "d", "c", "zicsr"];
        assert!(runs_image_listed("rv64i", names(rv64gc)));
        assert!(!runs_image_listed("rv32i", names(rv64gc)));
        assert!(!runs_image_listed("rv64i", names(&["i", "m", "a", "c"])));
        let set = features_from_isa_extensions(names(&["i", "v", "zbb", "zbkc", "zba"]));
        assert!(set.contains(CpuFeature::VectorV) && set.contains(CpuFeature::Zbb));
        assert!(set.contains(CpuFeature::Zbkc) && !set.contains(CpuFeature::Zbc));
    }

    #[test]
    fn isa_string_without_gated_extensions_is_empty() {
        assert_eq!(features_from_isa_string("rv64imafdc"), CpuFeatureSet::EMPTY);
        assert_eq!(features_from_isa_string("rv64gc"), CpuFeatureSet::EMPTY);
    }

    #[test]
    fn each_cpu_reports_its_own_harts_extensions() {
        static SETS: [CpuFeatureSet; 2] = [
            CpuFeatureSet::EMPTY,
            CpuFeatureSet::EMPTY
                .with(CpuFeature::Zbb)
                .with(CpuFeature::Zbc),
        ];
        let handle = CpuFeatureDetect::per_cpu(&SETS);
        assert_eq!(handle.detect(0), CpuFeatureSet::EMPTY);
        assert!(handle.detect(1).contains(CpuFeature::Zbb));
        assert!(handle.detect(1).contains(CpuFeature::Zbc));
        assert_eq!(
            handle.detect(2),
            CpuFeatureSet::EMPTY,
            "a CPU it has no set for"
        );
        assert_eq!(CpuFeatureDetect::new().detect(0), CpuFeatureSet::EMPTY);
    }

    /// A hart's vector unit is decoded but never offered: no task can use it,
    /// so a routine dispatched on it would trap.
    #[test]
    fn the_vector_unit_is_decoded_but_not_offered() {
        static SETS: [CpuFeatureSet; 1] = [CpuFeatureSet::EMPTY
            .with(CpuFeature::VectorV)
            .with(CpuFeature::Zbb)];
        let handle = CpuFeatureDetect::per_cpu(&SETS);
        assert!(!handle.detect(0).contains(CpuFeature::VectorV));
        assert!(handle.detect(0).contains(CpuFeature::Zbb));
        assert!(features_from_isa_string("rv64imafdcv_zbb").contains(CpuFeature::VectorV));
    }

    #[test]
    fn declared_profile_is_honest_and_release_ready() {
        let profile = CpuFeatureDetect::new().profile();
        assert_eq!(profile.validate(), Ok(()));
        assert!(profile.is_release_ready());
    }

    #[test]
    fn passes_cpufeatures_conformance() {
        static SETS: [CpuFeatureSet; 1] = [CpuFeatureSet::EMPTY.with(CpuFeature::Zbb)];
        cpufeatures::conformance::run_all(&CpuFeatureDetect::new());
        // A handle carrying extensions is conformant too.
        cpufeatures::conformance::run_all(&CpuFeatureDetect::per_cpu(&SETS));
        let dynamic: &dyn CpuFeatures = &CpuFeatureDetect::new();
        cpufeatures::conformance::run_all(dynamic);
    }

    #[test]
    fn passes_cpucycles_conformance() {
        cpucycles::conformance::run_all(&CpuCycleCounter::new());
        assert!(CpuCycleCounter::new().cycles_monotonic_hint());
    }
}
