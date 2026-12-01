# tairix-abi-trap

The raw `abi-v1` user→kernel syscall trap primitive: the single
per-architecture `syscall` (x86_64) / `svc` (AArch64) / `ecall` (RISC-V)
instruction plus the register marshalling the kernel's per-arch entry path
reads. It exposes `raw_syscall(number, args) -> result`, and the futex calls
over a borrowed word, `futex::wait` and `futex::wake`.

This crate exists so the trap assembly lives in **exactly one place**
(`AGENTS.md` §2.2). Two userland runtimes build on it:

- `tairix-abi-sys` — the C-callable `tairix_sys_<name>` stub runtime that a
  program **not** written in Rust links (the curated *System runtime / C ABI*
  class, `AGENTS.md` §9, §16.4).
- `tairix-rt` — the pure-Rust userland runtime that first-party TAIRiX
  programs link. TAIRiX code is Rust-only and never routes through the C ABI
  meant for third parties (`AGENTS.md` §1).

## Security

`raw_syscall` adds **no** authority (`AGENTS.md` §5.4). Every capability check
and input validation happens kernel-side, on the far side of the trap; a
caller reaches no syscall it could not reach otherwise. The kernel
re-validates every argument and fails closed.

## Targets

The trap instruction is compiled in only for the three native Tier-1 targets
(`x86_64-tairix-none`, `aarch64-unknown-none`, `riscv64gc-unknown-none-elf`),
selected by a build-script-emitted cfg (`abi_trap_<arch>`) rather than
`cfg(target_arch)` so the instruction-set choice stays out of the source the
§17.2 `cfg-check` guards. `wasm32` has no trap instruction and is out of scope
(`plans/CCOMPAT.md` §1). On the host there is no kernel: `raw_syscall` fails
closed with `HOST_NO_TRAP`, optionally routed through the `host-seam` test
scaffolding (a thread-local seam, enabled only through a `dev-dependencies`
edge so a shipping build stays `no_std`). The futex calls are the exception: a
host whose threads can block (`abi_trap_host_futex`, every hosted target but
WebAssembly) serves them from a process-wide wait table keyed by the word's
address — a host test process is one TAIRiX process, so that is the kernel's
key space. Each waiter is a node on its own thread's stack, so the table takes
nothing from the heap yet holds any number of waiters, and a wake rouses only
the waiters it takes; its loom models (`tests/loom.rs`) check that no wake is
lost. A thread a test armed answers its own futex calls from the seam, and a
wake it records still reaches the table. The seam also carries the helpers
wrapper tests use — `capture` (arm, call, read the one trap), `no_trap`,
`refusal` (the `-errno` register), and `arm_script` (answer a call's several
traps in order) — so no consumer keeps its own copy.

## Stability tier

`experimental` — `abi-v1` is **not** frozen yet (`plans/CCOMPAT.md` §0). The
register calling convention becomes part of the frozen ABI at the first
release (`AGENTS.md` §9).
