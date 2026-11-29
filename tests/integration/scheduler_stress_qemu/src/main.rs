//! Stage 3a QEMU integration test: one MLFQ scheduler stepped by every CPU of
//! a four-CPU x86_64 machine, the APs started through the Arch HAL by the SMP
//! vertical's board (`tests/integration/smp_vertical`). Every task runs once,
//! more than one CPU runs them, and every CPU takes its own LAPIC one-shot
//! ticks. The host-side `tairix-test-scheduler-stress` drives the workload's
//! full scale on `TestArch`.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
extern crate alloc;

#[cfg(itest_x86_64)]
mod kernel;

#[cfg(not(itest_x86_64))]
fn main() {}
