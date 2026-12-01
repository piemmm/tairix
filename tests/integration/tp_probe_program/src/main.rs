//! Adversarial riscv64 U-mode fixture: write a hostile value into the psABI
//! thread pointer (`tp`, x4) before every syscall, and check the program's own
//! value survives each trap.
//!
//! `tp` is simultaneously the RISC-V thread pointer U-mode code may write
//! freely and the riscv64 kernel port's per-hart identity anchor, the dense
//! CPU id (`tairix_arch_riscv64::smp::current_cpu`). A trap vector that let the
//! U-mode value survive into the handler would let this program name a
//! *different* CPU and steer the kernel onto that core's per-CPU state. The
//! vertical (`tests/integration/tp_vertical`) checks at every trap that the
//! kernel still reads its own CPU identity while this program writes a
//! hostile one; the program checks it gets its own value back, which is what
//! makes the register usable as a per-thread pointer at all.
//!
//! One round per sentinel, each distinct, so a vector that merely *zeroed*
//! `tp` on entry, or that restored a stale value, fails too.
//!
//! On the host, and on any target that is not freestanding riscv64, it is an
//! inert stub.

#![cfg_attr(tp_probe_riscv64, no_std)]
#![cfg_attr(tp_probe_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(tp_probe_riscv64)]
mod program {
    use tairix_test_tp_wire::SENTINELS;

    /// Exit code for a `tp` value the kernel failed to give back.
    const EXIT_TP_CLOBBERED: i32 = 71;

    /// Overwrite the thread pointer with `value`.
    ///
    /// The one instruction with no architecture-neutral spelling: `tp` is a
    /// fixed psABI register, not something Rust can name. This is exactly the
    /// hostile act the vertical exists to defend against, so the fixture must
    /// be able to perform it.
    fn set_tp(value: u64) {
        // SAFETY: writing `tp` sets a plain unprivileged integer register.
        // Nothing in this program (nor in `tairix-rt`, which uses no
        // thread-local storage) reads `tp`, so clobbering it cannot corrupt the
        // program's own state; it only makes the register hostile from the
        // kernel's point of view. The write has no memory effects and cannot
        // fault.
        unsafe {
            core::arch::asm!("mv tp, {}", in(reg) value, options(nomem, nostack, preserves_flags));
        }
    }

    /// Read the thread pointer back.
    fn tp() -> u64 {
        let value: u64;
        // SAFETY: reading `tp` has no side effects and cannot fault.
        unsafe {
            core::arch::asm!("mv {}, tp", out(reg) value, options(nomem, nostack, preserves_flags));
        }
        value
    }

    /// Poison `tp` with `sentinel`, trap into the kernel, and report whether
    /// the program's own value came back intact.
    fn round(sentinel: u64) -> bool {
        set_tp(sentinel);
        // Any syscall will do; `yield_now` is unprivileged, takes no pointer
        // argument, and returns to the next instruction, so the whole round
        // trip is one clean U->S->U transition.
        tairix_rt::yield_now();
        tp() == sentinel
    }

    /// Program entry point. `tairix-rt`'s `_start` calls it once the runtime is
    /// set up and routes its return value through the `exit` syscall.
    fn main() -> i32 {
        if SENTINELS.into_iter().all(round) {
            0
        } else {
            EXIT_TP_CLOBBERED
        }
    }

    tairix_rt::entry!(main);
}

#[cfg(not(tp_probe_riscv64))]
fn main() {}
