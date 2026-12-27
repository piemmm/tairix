//! Known EL2→EL1 hand-off register values.
//!
//! Every EL2 control register is architecturally **UNKNOWN** when the
//! boot trampoline first runs at EL2 on real silicon: the Pi 4 firmware
//! stub establishes only `SCTLR_EL2` and `CPUECTLR_EL1.SMPEN` before
//! entering the kernel, and QEMU's benign all-zero resets mask any
//! residue under emulation. An UNKNOWN `HCR_EL2.TVM` bit traps EL1's
//! first `MAIR_EL1`/`TCR_EL1`/`TTBR0_EL1`/`SCTLR_EL1` write into
//! vector-less EL2 — on the Pi 4B this hung the boot silently at the
//! exact instant the boot turned translation on, while QEMU stayed green.
//! The same reasoning that fixed the UNKNOWN
//! `SCTLR_EL1` reset state ([`crate::paging::SCTLR_MMU_OFF`]) therefore
//! applies one level up: `boot.s`'s EL2 path writes each register
//! **whole** with the values pinned here, never OR-ing into the live
//! register (fail closed, not "trust the reset
//! state").
//!
//! `boot.s` takes these as operands, so the trampoline and the unit tests,
//! which pin the absence of every trap bit, read one definition.
//! `MDCR_EL2` has no constant: the trampoline gives EL1 every event counter
//! the core implements, which only the core can say.

/// `HCR_EL2` hand-off value: `RW` (bit 31) only — EL1 executes AArch64;
/// stage-2 translation (`VM`), the EL1 trap controls (`TVM`, `TRVM`,
/// `TSC`, `TWI`, `TWE`, …), `TGE`, and the default-cacheability override
/// (`DC`) are all zero, so EL1 owns its virtual-memory controls and
/// never traps to (vector-less) EL2.
pub const HCR_EL2_HANDOFF: u64 = 1 << 31;

/// `CNTHCTL_EL2` hand-off value: `EL1PCTEN | EL1PCEN` (bits 0–1) — EL1
/// and EL0 read the physical counter and program the physical timer
/// without trapping to EL2; every other (event-stream/trap) field is
/// zero.
pub const CNTHCTL_EL2_HANDOFF: u64 = 0b11;

/// `CPTR_EL2` hand-off value: exactly the ARMv8.0 RES1 bits (`[13:12]`
/// and `[9:0]`) — `TFP` (bit 10, FP/SIMD trap) and `TCPAC` (bit 31,
/// `CPACR_EL1` trap) are clear, so EL1's enabling of FP/SIMD and every NEON
/// instruction the compiler emits run untrapped.
pub const CPTR_EL2_HANDOFF: u64 = 0x33FF;

/// `ICC_SRE_EL2` hand-off value on a core with the GICv3 system-register
/// interface: `SRE` (bit 0) so the interface is used at all, `DFB` and
/// `DIB` (bits 1–2) so only it signals FIQ and IRQ, and `Enable` (bit 3) so
/// EL1's `ICC_SRE_EL1` accesses do not trap to EL2. `ICH_HCR_EL2` is zeroed
/// beside it: no virtual CPU interface.
pub const ICC_SRE_EL2_HANDOFF: u64 = 0xF;

/// The `ID_AA64PFR0_EL1.GIC` field (bits `[27:24]`): non-zero where the core
/// implements the GICv3 system-register interface, whose EL2 registers are
/// otherwise undefined.
pub const ID_AA64PFR0_GIC_SHIFT: u32 = 24;

/// The `PMCR_EL0.N` field (bits `[15:11]`): how many event counters the core
/// implements, which the hand-off's `MDCR_EL2.HPMN` leaves to EL1.
pub const PMCR_EL0_N_SHIFT: u32 = 11;

#[cfg(test)]
mod tests {
    use super::*;

    /// The hand-off's instructions, comments and labels aside.
    fn hand_off() -> std::vec::Vec<std::string::String> {
        let lines = crate::exceptions::eret_tests::instruction_lines(include_str!("boot.s"));
        let start = lines
            .iter()
            .position(|line| line == "_el2_establish_and_drop:")
            .expect("the hand-off");
        let end = start
            + lines[start..]
                .iter()
                .position(|line| line == "eret")
                .expect("it returns to EL1");
        lines[start + 1..=end]
            .iter()
            .filter(|line| !line.is_empty() && !line.starts_with("//") && !line.ends_with(':'))
            .cloned()
            .collect()
    }

    /// EL1's TLB entries carry the VMID with stage 2 off, and a broadcast
    /// invalidation reaches only the entries of the issuer's, so every CPU is
    /// handed the same one; `HCR_EL2` is in force before the registers whose
    /// layout it decides; and EL1's first fetch runs untranslated.
    #[test]
    fn the_hand_off_gives_every_cpu_one_vmid_and_el1_a_known_start() {
        let body = hand_off();
        assert!(body.iter().any(|line| line == "msr vttbr_el2, xzr"));
        let hcr = body
            .iter()
            .position(|line| line == "msr hcr_el2, x0")
            .expect("HCR_EL2 is written");
        assert_eq!(body[hcr + 1], "isb");
        let sctlr = body
            .iter()
            .position(|line| line == "msr sctlr_el1, x0")
            .expect("SCTLR_EL1 is written");
        assert_eq!(
            body[sctlr - 2..sctlr],
            [
                "mov x0, #({SCTLR_MMU_OFF} & 0xffff)",
                "movk x0, #({SCTLR_MMU_OFF} >> 16), lsl #16"
            ]
        );
        assert!(sctlr < body.len() - 1, "before the return to EL1");
    }

    /// The `HCR_EL2` booby-trap bits whose UNKNOWN reset state hangs or
    /// corrupts EL1 must all be clear, and `RW` must be set.
    #[test]
    fn hcr_handoff_clears_every_el1_trap_and_enables_aarch64() {
        const VM: u64 = 1 << 0; // stage-2 translation
        const FMO_IMO_AMO: u64 = (1 << 3) | (1 << 4) | (1 << 5);
        const DC: u64 = 1 << 12; // default-cacheability override
        const TWI_TWE: u64 = (1 << 13) | (1 << 14);
        const TSC: u64 = 1 << 19; // trap SMC
        const TVM: u64 = 1 << 26; // trap EL1 virtual-memory controls
        const TGE: u64 = 1 << 27; // trap general exceptions
        const TRVM: u64 = 1 << 30; // trap EL1 VM-control *reads*
        const RW: u64 = 1 << 31; // EL1 is AArch64

        let traps = VM | FMO_IMO_AMO | DC | TWI_TWE | TSC | TVM | TGE | TRVM;
        assert_eq!(HCR_EL2_HANDOFF & traps, 0);
        assert_eq!(HCR_EL2_HANDOFF & RW, RW);
    }

    /// `CNTHCTL_EL2` must grant EL1/EL0 the physical counter and timer.
    #[test]
    fn cnthctl_handoff_grants_counter_and_timer() {
        const EL1PCTEN: u64 = 1 << 0;
        const EL1PCEN: u64 = 1 << 1;
        assert_eq!(
            CNTHCTL_EL2_HANDOFF & (EL1PCTEN | EL1PCEN),
            EL1PCTEN | EL1PCEN
        );
    }

    /// `CPTR_EL2` must be the RES1 pattern with both trap bits clear.
    #[test]
    fn cptr_handoff_is_res1_with_no_traps() {
        const RES1: u64 = (0b11 << 12) | 0x3FF;
        const TFP: u64 = 1 << 10;
        const TCPAC: u64 = 1 << 31;
        assert_eq!(CPTR_EL2_HANDOFF, RES1);
        assert_eq!(CPTR_EL2_HANDOFF & (TFP | TCPAC), 0);
    }
}
