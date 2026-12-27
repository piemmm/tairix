//! TAIRiX kernel IRQ table and per-handle wait queue.
//!
//! The kernel side of the `CAP_IRQ_BIND`-gated `irq_bind`, `irq_wait` and
//! `irq_rearm` syscalls. The contract — the wake-up ordering invariant and the
//! failure-mode table — is
//! [`docs/src/security/irq.md`](../../../docs/src/security/irq.md).
//!
//! * **Mask-before-wake.** [`IrqTable::fire`] masks the line at the
//!   controller before it advances the fire count a waiter is woken by.
//! * **Shared lines.** Several owners may bind one line — a wired PCI INTx
//!   pin. Every fire wakes each of them, and the line is re-armed only once
//!   every sharer has let it go: by coming back to wait, or by saying its
//!   device is serviced ([`IrqTable::serviced`]).
//! * **Lines a kernel service shares.** Only the drivers of nodes whose
//!   devices the kernel can read and silence may join its line
//!   ([`IrqTable::bind_kernel`]). A fire is held for the device raising it
//!   alone ([`IrqTable::deliver`]): a driver is neither woken nor waited for
//!   on another's. A device left unserviced past [`SHARE_HOLD_NS`], or
//!   storming the line, is silenced and its driver told once; one charged
//!   [`STRIKES`] storms within [`STRIKE_WINDOW_NS`] has its driver ended,
//!   whether or not it bound the line ([`SharerKeeper`]). A service with no
//!   request outstanding holds the line for none ([`IrqTable::idle`]).
//! * **Forgery defence in the table.** Every handle-keyed operation checks
//!   the handle was minted for the calling process before it acts.
//! * **Lock-free interrupt path.** Bindings sit behind one
//!   `lib/sync::RwLock`; `fire` touches only per-line atomics and the
//!   set-once [`IrqDispatchObserver`] and [`MonotonicClock`] hooks.
//! * **One wait loop.** [`block_until_ready`] is the poll-and-park loop
//!   every waiter runs, parameterised over the caller's clock and park.

#![no_std]
#![forbid(unsafe_op_in_unsafe_fn)]
#![deny(missing_docs)]

extern crate alloc;

mod error;
mod loom_compat;
mod table;
mod wait;

pub use error::{ActivationError, IrqError, MaskError};
pub use table::{
    BindOutcome, FireOutcome, Gate, IrqController, IrqDispatchObserver, IrqEntry, IrqTable,
    LineState, MemberState, MonotonicClock, ObserverAlreadyInstalled, ReleaseOutcome, Settled,
    Sharer, SharerKeeper, Silence, SilenceCause, Trigger, UnsupportedController, WaitStep,
    SHARE_HOLD_NS, STRIKES, STRIKE_WINDOW_NS, UNSUPPORTED_CONTROLLER,
};
pub use wait::{block_until_ready, IrqWaitAbort, IrqWaiter, LineWait, WaitOutcome};
