# `kernel/irq` — kernel IRQ table and wait loop

The kernel side of the `irq_bind`, `irq_wait` and `irq_rearm` syscalls, gated by
`CAP_IRQ_BIND`. The user/kernel contract is
[`docs/src/security/irq.md`](../../docs/src/security/irq.md).

## Stability tier

**experimental** — neither this crate's Rust API nor the `abi-v1` surface it
backs is frozen.

## Surface

| Item | Role |
| ---- | ---- |
| `IrqTable` | The bindings, one per process and line: shared lines, the lock-free fire path, quarantine, and the lines a kernel service shares. |
| `IrqController` | The port's controller seam: mask, re-arm, trigger, activation and read-back. |
| `Gate`, `Sharer` | A device's hold on a kernel service's line, which the kernel reads and shuts, and the node it belongs to. |
| `block_until_ready`, `IrqWaiter`, `LineWait` | The one poll-and-park loop every waiter runs. |
| `IrqError`, `MaskError`, `ActivationError` | Failures, mapped to `Errno` at the syscall boundary. |

## Invariants

1. **Mask-before-wake.** `IrqTable::fire` masks the line before it advances
   the fire count a waiter takes.
2. **Forgery defence.** Every handle-keyed operation checks the handle was
   minted for the calling process.
3. **Shared lines re-arm together.** A line is unmasked only once every sharer
   has let it go: by coming back to wait, or by saying its device is serviced.
   A device the kernel silenced, and a kernel service with no request
   outstanding, hold it for no fire.
4. **A kernel service's line waits for the device raising it alone.** Only a
   node whose device the kernel can read and silence may join it, and each fire
   is put to the devices themselves before anyone is woken: a driver is neither
   woken nor waited for on another's.
5. **And is bounded.** A device left raising it past `SHARE_HOLD_NS`, or
   storming it, is silenced and its driver told once. One raising it again
   before its driver is told is silenced again, and one charged `STRIKES`
   storms within `STRIKE_WINDOW_NS` has the process driving it ended, whether
   or not that bound the line. The line is quarantined only when it storms with
   every such device silenced and nobody who could have turned one back on.
6. **Lock-free interrupt path.** `fire` touches only per-line atomics.

## Tests

`cargo test -p tairix-kernel-irq` covers the table and the wait loop;
`cargo xtask loom --package tairix-kernel-irq` model-checks the sharing
protocol (`tests/loom.rs`); the QEMU IRQ verticals cover the ports.
