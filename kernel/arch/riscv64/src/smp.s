# TAIRiX riscv64 secondary-hart entry trampoline.
#
# A secondary hart waits in the SBI firmware (M-mode) until the boot hart
# starts it with HSM `hart_start` (`smp::start_secondary`), which enters this
# S-mode label with translation off and:
#
#   a0 = the hart's id (unused here: the kernel names CPUs by dense id)
#   a1 = the opaque value: this hart's `smp::SecondaryStack` slot
#
# SAFETY-INVARIANTs:
#   1. Entered in S-mode with translation off, once per started hart, after
#      the boot hart wrote the slot's dense id and fenced.
#   2. `a1` is the slot's address, inside the identity window, so it stays
#      mapped at it once the hart turns translation on; `start_secondary`
#      refuses a slot outside it.
#   3. `tairix_arch_riscv64_secondary_main` never returns; the trailing
#      `wfi` park is defensive.

.section .text, "ax"
.global _start_secondary
_start_secondary:
    # tp = the dense id `smp::current_cpu` reads back.
    lwu     tp, {SLOT_CPU}(a1)

    # sp = the slot's end, where its stack begins (16-byte aligned: the
    # slot's size is a multiple of its alignment).
    li      t0, {SLOT_TOP}
    add     sp, a1, t0

    # The compiler may emit floating point in any Rust function, the first
    # included. The routine clobbers only `t0`.
    call    tairix_arch_riscv64_fp_enable

    mv      a0, a1
    call    tairix_arch_riscv64_secondary_main

1:
    wfi
    j       1b
