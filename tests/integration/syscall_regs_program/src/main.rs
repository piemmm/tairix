//! The syscall-register vertical's (`tests/integration/syscall_regs_vertical`)
//! probe: a sentinel in every general register it may set, across one
//! syscall, which the vertical's watch answers. The trap convention
//! (`lib/abi-trap`) promises every register but the result's back as it went
//! in, and every compiled wrapper relies on it; the probe exits 0 only if each
//! came back whole and the answer arrived in the result register. On the host
//! it is an inert stub so the host tooling still covers the crate.

#![cfg_attr(regs, no_std)]
#![cfg_attr(regs, no_main)]
#![deny(missing_docs)]

#[cfg(regs)]
mod program {
    #[cfg(regs_x86_64)]
    use tairix_test_syscall_regs_wire::SAVED_SENTINELS;
    use tairix_test_syscall_regs_wire::{ARG_SENTINELS, PROBE_NUMBER, PROBE_RETURN_SENTINEL};

    /// The xor-difference of every probed register from what it must hold, or
    /// zero when all came back whole.
    ///
    /// Naked because the subject is the raw register state around the trap,
    /// which compiled code cannot pin. The callee-saved registers are saved
    /// and restored around the round trip, so the C ABI holds for the caller;
    /// `r11` accumulates and `rcx` is scratch, both architecturally clobbered
    /// by `syscall` itself.
    #[cfg(regs_x86_64)]
    #[unsafe(naked)]
    extern "C" fn probe() -> u64 {
        core::arch::naked_asm!(
            "pushq %rbx",
            "pushq %rbp",
            "pushq %r12",
            "pushq %r13",
            "pushq %r14",
            "pushq %r15",
            "movabsq ${a0}, %rdi",
            "movabsq ${a1}, %rsi",
            "movabsq ${a2}, %rdx",
            "movabsq ${a3}, %r10",
            "movabsq ${a4}, %r8",
            "movabsq ${a5}, %r9",
            "movabsq ${s0}, %rbx",
            "movabsq ${s1}, %rbp",
            "movabsq ${s2}, %r12",
            "movabsq ${s3}, %r13",
            "movabsq ${s4}, %r14",
            "movabsq ${s5}, %r15",
            "movq ${probe}, %rax",
            "syscall",
            "xorq %r11, %r11",
            "movabsq ${a0}, %rcx",
            "xorq %rdi, %rcx",
            "orq %rcx, %r11",
            "movabsq ${a1}, %rcx",
            "xorq %rsi, %rcx",
            "orq %rcx, %r11",
            "movabsq ${a2}, %rcx",
            "xorq %rdx, %rcx",
            "orq %rcx, %r11",
            "movabsq ${a3}, %rcx",
            "xorq %r10, %rcx",
            "orq %rcx, %r11",
            "movabsq ${a4}, %rcx",
            "xorq %r8, %rcx",
            "orq %rcx, %r11",
            "movabsq ${a5}, %rcx",
            "xorq %r9, %rcx",
            "orq %rcx, %r11",
            "movabsq ${s0}, %rcx",
            "xorq %rbx, %rcx",
            "orq %rcx, %r11",
            "movabsq ${s1}, %rcx",
            "xorq %rbp, %rcx",
            "orq %rcx, %r11",
            "movabsq ${s2}, %rcx",
            "xorq %r12, %rcx",
            "orq %rcx, %r11",
            "movabsq ${s3}, %rcx",
            "xorq %r13, %rcx",
            "orq %rcx, %r11",
            "movabsq ${s4}, %rcx",
            "xorq %r14, %rcx",
            "orq %rcx, %r11",
            "movabsq ${s5}, %rcx",
            "xorq %r15, %rcx",
            "orq %rcx, %r11",
            "movabsq ${ret}, %rcx",
            "xorq %rax, %rcx",
            "orq %rcx, %r11",
            "movq %r11, %rax",
            "popq %r15",
            "popq %r14",
            "popq %r13",
            "popq %r12",
            "popq %rbp",
            "popq %rbx",
            "retq",
            a0 = const ARG_SENTINELS[0],
            a1 = const ARG_SENTINELS[1],
            a2 = const ARG_SENTINELS[2],
            a3 = const ARG_SENTINELS[3],
            a4 = const ARG_SENTINELS[4],
            a5 = const ARG_SENTINELS[5],
            s0 = const SAVED_SENTINELS[0],
            s1 = const SAVED_SENTINELS[1],
            s2 = const SAVED_SENTINELS[2],
            s3 = const SAVED_SENTINELS[3],
            s4 = const SAVED_SENTINELS[4],
            s5 = const SAVED_SENTINELS[5],
            probe = const PROBE_NUMBER,
            ret = const PROBE_RETURN_SENTINEL,
            options(att_syntax),
        )
    }

    /// A sentinel of register `reg`'s own, unlike every other register's and
    /// the arguments'.
    #[cfg(any(regs_aarch64, regs_riscv64))]
    const fn sentinel(reg: usize) -> u64 {
        0x5EED_0000_0000_0000 | ((reg as u64) << 32) | reg as u64
    }

    /// What each register numbered `0..N` holds as the probe traps: the
    /// arguments from `first_arg` on, the probe's number in `number`, and a
    /// sentinel of its own in every other.
    #[cfg(any(regs_aarch64, regs_riscv64))]
    const fn into<const N: usize>(first_arg: usize, number: usize) -> [u64; N] {
        let mut regs = [0; N];
        let mut reg = 0;
        while reg < N {
            regs[reg] = sentinel(reg);
            reg += 1;
        }
        let mut arg = 0;
        while arg < ARG_SENTINELS.len() {
            regs[first_arg + arg] = ARG_SENTINELS[arg];
            arg += 1;
        }
        regs[number] = PROBE_NUMBER;
        regs
    }

    /// What each register must hold once the trap returns: what went in, but
    /// the answer in the first argument's register.
    #[cfg(any(regs_aarch64, regs_riscv64))]
    const fn back<const N: usize>(first_arg: usize, number: usize) -> [u64; N] {
        let mut regs = into::<N>(first_arg, number);
        regs[first_arg] = PROBE_RETURN_SENTINEL;
        regs
    }

    /// `x0`–`x30`, the registers the aarch64 probe sets and reads back.
    #[cfg(regs_aarch64)]
    const REGISTERS: usize = 31;

    /// The arguments start at `x0`; the number is `x8`.
    #[cfg(regs_aarch64)]
    static INTO: [u64; REGISTERS] = into(0, 8);

    /// Sets every `x` register from [`INTO`], its base register `x30` last,
    /// traps, and spills them all to `out`.
    ///
    /// Naked because the subject is the raw register state around the trap,
    /// which compiled code cannot pin. The callee-saved registers and `x18` are
    /// saved and restored around the round trip, so the C ABI holds for the
    /// caller.
    #[cfg(regs_aarch64)]
    #[unsafe(naked)]
    extern "C" fn probe(out: &mut [u64; REGISTERS]) {
        core::arch::naked_asm!(
            "stp x29, x30, [sp, #-16]!",
            "stp x27, x28, [sp, #-16]!",
            "stp x25, x26, [sp, #-16]!",
            "stp x23, x24, [sp, #-16]!",
            "stp x21, x22, [sp, #-16]!",
            "stp x19, x20, [sp, #-16]!",
            "stp x0, x18, [sp, #-16]!",
            "adrp x30, {into}",
            "add x30, x30, :lo12:{into}",
            "ldp x0, x1, [x30, #0]",
            "ldp x2, x3, [x30, #16]",
            "ldp x4, x5, [x30, #32]",
            "ldp x6, x7, [x30, #48]",
            "ldp x8, x9, [x30, #64]",
            "ldp x10, x11, [x30, #80]",
            "ldp x12, x13, [x30, #96]",
            "ldp x14, x15, [x30, #112]",
            "ldp x16, x17, [x30, #128]",
            "ldp x18, x19, [x30, #144]",
            "ldp x20, x21, [x30, #160]",
            "ldp x22, x23, [x30, #176]",
            "ldp x24, x25, [x30, #192]",
            "ldp x26, x27, [x30, #208]",
            "ldp x28, x29, [x30, #224]",
            "ldr x30, [x30, #240]",
            "svc #0",
            "sub sp, sp, #256",
            "stp x0, x1, [sp, #0]",
            "stp x2, x3, [sp, #16]",
            "stp x4, x5, [sp, #32]",
            "stp x6, x7, [sp, #48]",
            "stp x8, x9, [sp, #64]",
            "stp x10, x11, [sp, #80]",
            "stp x12, x13, [sp, #96]",
            "stp x14, x15, [sp, #112]",
            "stp x16, x17, [sp, #128]",
            "stp x18, x19, [sp, #144]",
            "stp x20, x21, [sp, #160]",
            "stp x22, x23, [sp, #176]",
            "stp x24, x25, [sp, #192]",
            "stp x26, x27, [sp, #208]",
            "stp x28, x29, [sp, #224]",
            "str x30, [sp, #240]",
            "ldr x0, [sp, #256]",
            "ldp x1, x2, [sp, #0]",
            "stp x1, x2, [x0, #0]",
            "ldp x1, x2, [sp, #16]",
            "stp x1, x2, [x0, #16]",
            "ldp x1, x2, [sp, #32]",
            "stp x1, x2, [x0, #32]",
            "ldp x1, x2, [sp, #48]",
            "stp x1, x2, [x0, #48]",
            "ldp x1, x2, [sp, #64]",
            "stp x1, x2, [x0, #64]",
            "ldp x1, x2, [sp, #80]",
            "stp x1, x2, [x0, #80]",
            "ldp x1, x2, [sp, #96]",
            "stp x1, x2, [x0, #96]",
            "ldp x1, x2, [sp, #112]",
            "stp x1, x2, [x0, #112]",
            "ldp x1, x2, [sp, #128]",
            "stp x1, x2, [x0, #128]",
            "ldp x1, x2, [sp, #144]",
            "stp x1, x2, [x0, #144]",
            "ldp x1, x2, [sp, #160]",
            "stp x1, x2, [x0, #160]",
            "ldp x1, x2, [sp, #176]",
            "stp x1, x2, [x0, #176]",
            "ldp x1, x2, [sp, #192]",
            "stp x1, x2, [x0, #192]",
            "ldp x1, x2, [sp, #208]",
            "stp x1, x2, [x0, #208]",
            "ldp x1, x2, [sp, #224]",
            "stp x1, x2, [x0, #224]",
            "ldr x1, [sp, #240]",
            "str x1, [x0, #240]",
            "add sp, sp, #256",
            "ldp x0, x18, [sp], #16",
            "ldp x19, x20, [sp], #16",
            "ldp x21, x22, [sp], #16",
            "ldp x23, x24, [sp], #16",
            "ldp x25, x26, [sp], #16",
            "ldp x27, x28, [sp], #16",
            "ldp x29, x30, [sp], #16",
            "ret",
            into = sym INTO,
        )
    }

    /// Whether every `x` register came back as it went in, the answer in `x0`.
    #[cfg(regs_aarch64)]
    fn intact() -> bool {
        let mut out = [0; REGISTERS];
        probe(&mut out);
        out == back::<REGISTERS>(0, 8)
    }

    /// `x0`–`x31`; the riscv64 probe sets and reads back all but `zero` and
    /// `sp`.
    #[cfg(regs_riscv64)]
    const REGISTERS: usize = 32;

    /// The arguments start at `a0`, `x10`; the number is `a7`, `x17`.
    #[cfg(regs_riscv64)]
    static INTO: [u64; REGISTERS] = into(10, 17);

    /// Sets every register but `zero` and `sp` from [`INTO`], its base
    /// register `ra` last, traps, and stores them all to `out`, holding `ra`'s
    /// on the stack while it reaches `out` through it.
    ///
    /// Naked because the subject is the raw register state around the trap,
    /// which compiled code cannot pin. `ra`, `gp`, `tp` and the callee-saved
    /// registers are saved and restored around the round trip, so the C ABI
    /// holds for the caller.
    #[cfg(regs_riscv64)]
    #[unsafe(naked)]
    // One instruction per register each way: its length is the register file's.
    #[allow(clippy::too_many_lines)]
    extern "C" fn probe(out: &mut [u64; REGISTERS]) {
        core::arch::naked_asm!(
            "addi sp, sp, -144",
            "sd ra, 0(sp)",
            "sd gp, 8(sp)",
            "sd tp, 16(sp)",
            "sd s0, 24(sp)",
            "sd s1, 32(sp)",
            "sd s2, 40(sp)",
            "sd s3, 48(sp)",
            "sd s4, 56(sp)",
            "sd s5, 64(sp)",
            "sd s6, 72(sp)",
            "sd s7, 80(sp)",
            "sd s8, 88(sp)",
            "sd s9, 96(sp)",
            "sd s10, 104(sp)",
            "sd s11, 112(sp)",
            "sd a0, 120(sp)",
            "lla ra, {into}",
            "ld x3, 24(ra)",
            "ld x4, 32(ra)",
            "ld x5, 40(ra)",
            "ld x6, 48(ra)",
            "ld x7, 56(ra)",
            "ld x8, 64(ra)",
            "ld x9, 72(ra)",
            "ld x10, 80(ra)",
            "ld x11, 88(ra)",
            "ld x12, 96(ra)",
            "ld x13, 104(ra)",
            "ld x14, 112(ra)",
            "ld x15, 120(ra)",
            "ld x16, 128(ra)",
            "ld x17, 136(ra)",
            "ld x18, 144(ra)",
            "ld x19, 152(ra)",
            "ld x20, 160(ra)",
            "ld x21, 168(ra)",
            "ld x22, 176(ra)",
            "ld x23, 184(ra)",
            "ld x24, 192(ra)",
            "ld x25, 200(ra)",
            "ld x26, 208(ra)",
            "ld x27, 216(ra)",
            "ld x28, 224(ra)",
            "ld x29, 232(ra)",
            "ld x30, 240(ra)",
            "ld x31, 248(ra)",
            "ld x1, 8(ra)",
            "ecall",
            "sd x1, 128(sp)",
            "ld x1, 120(sp)",
            "sd x3, 24(x1)",
            "sd x4, 32(x1)",
            "sd x5, 40(x1)",
            "sd x6, 48(x1)",
            "sd x7, 56(x1)",
            "sd x8, 64(x1)",
            "sd x9, 72(x1)",
            "sd x10, 80(x1)",
            "sd x11, 88(x1)",
            "sd x12, 96(x1)",
            "sd x13, 104(x1)",
            "sd x14, 112(x1)",
            "sd x15, 120(x1)",
            "sd x16, 128(x1)",
            "sd x17, 136(x1)",
            "sd x18, 144(x1)",
            "sd x19, 152(x1)",
            "sd x20, 160(x1)",
            "sd x21, 168(x1)",
            "sd x22, 176(x1)",
            "sd x23, 184(x1)",
            "sd x24, 192(x1)",
            "sd x25, 200(x1)",
            "sd x26, 208(x1)",
            "sd x27, 216(x1)",
            "sd x28, 224(x1)",
            "sd x29, 232(x1)",
            "sd x30, 240(x1)",
            "sd x31, 248(x1)",
            "ld t0, 128(sp)",
            "sd t0, 8(x1)",
            "ld ra, 0(sp)",
            "ld gp, 8(sp)",
            "ld tp, 16(sp)",
            "ld s0, 24(sp)",
            "ld s1, 32(sp)",
            "ld s2, 40(sp)",
            "ld s3, 48(sp)",
            "ld s4, 56(sp)",
            "ld s5, 64(sp)",
            "ld s6, 72(sp)",
            "ld s7, 80(sp)",
            "ld s8, 88(sp)",
            "ld s9, 96(sp)",
            "ld s10, 104(sp)",
            "ld s11, 112(sp)",
            "addi sp, sp, 144",
            "ret",
            into = sym INTO,
        )
    }

    /// Whether every register the probe set came back as it went in, the
    /// answer in `a0`; `zero` and `sp` it leaves alone.
    #[cfg(regs_riscv64)]
    fn intact() -> bool {
        let mut out = [0; REGISTERS];
        probe(&mut out);
        let back = back::<REGISTERS>(10, 17);
        (1..REGISTERS)
            .filter(|&reg| reg != 2)
            .all(|reg| out.get(reg) == back.get(reg))
    }

    /// Whether every register the x86_64 probe set came back as it went in.
    #[cfg(regs_x86_64)]
    fn intact() -> bool {
        probe() == 0
    }

    fn main() -> i32 {
        i32::from(!intact())
    }

    tairix_rt::entry!(main);
}

#[cfg(not(regs))]
fn main() {}
