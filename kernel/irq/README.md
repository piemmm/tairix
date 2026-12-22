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
| `Quiesce`, `Sharer` | The write that silences a device sharing a kernel service's line, and the node it belongs to. |
| `block_until_ready`, `IrqWaiter`, `LineWait` | The one poll-and-park loop every waiter runs. |
| `IrqError`, `MaskError`, `ActivationError` | Failures, mapped to `Errno` at the syscall boundary. |

## Invariants

1. **Mask-before-wake.** `IrqTable::fire` masks the line before it advances
   the fire count a waiter takes.
2. **Forgery defence.** Every handle-keyed operation checks the handle was
   minted for the calling process.
3. **Shared lines re-arm together.** A line is unmasked only once every sharer
   has taken the fire and come back to wait; a device the kernel silenced, and
   a kernel service with no request outstanding, hold it for none.
4. **A kernel service's line is bounded.** Only a node whose device the
   service can silence may join it, and a driver holding it past
   `SHARE_HOLD_NS`, or storming it, is silenced and told once. The silence is
   applied again on every fire until the driver is told, and a driver charged
   `STRIKES` storms within `STRIKE_WINDOW_NS` loses its binding and is
   ended.
5. **Lock-free interrupt path.** `fire` touches only per-line atomics.

## Tests

`cargo test -p tairix-kernel-irq` covers the table and the wait loop;
`cargo xtask loom --package tairix-kernel-irq` model-checks the sharing
protocol (`tests/loom.rs`); the QEMU IRQ verticals cover the ports.
