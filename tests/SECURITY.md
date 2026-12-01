# TAIRiX Security Tests

This document is the adversarial-test charter for TAIRiX's memory subsystem
and CPU privilege boundary. It records (a) the deliberate
**memory-corruption / fault-injection** tests that exercise our *detectors*,
and (b) the **memory and CPU/ring-boundary** adversarial tests modelled on
named CVE classes.

It is binding under `AGENTS.md`. Every test described here obeys §2.5
(all tests pass, none deferred), §2.9 (no `panic!`/`unwrap`/`expect` in
production paths), §5.4 (identify caller, check capability, validate input,
log, fail closed), §7 (tests live next to code; whole-project Definition of
Done), §17.2 (no `cfg(target_arch …)` outside `kernel/arch/<target>/`),
§19.6 (fuzzing), §19.7 (verified capability core), and §19.10 (memory
tagging). Nothing here may be landed as an `#[ignore]`, `todo!()`, or
"tests to be added later" stub (§2.5, §15.1, §15.3).

## 1. Scope and ground truth

### 1.1 Surfaces under test

- **Memory:** `kernel/mem/{slab.rs, ptr.rs, sensitive.rs, uaccess.rs, vmm.rs,
  frame.rs, phys.rs, swap, dma, mmio}`.
- **CPU / ring boundary (x86_64):**
  `kernel/arch/x86_64/{syscall_entry.rs, gdt.rs, idt.rs, paging.rs,
  sidechannel.rs, memtag.rs}`.
- **Audit log integrity (§19.4):** the hash-chained log under `/System/Logs`.
- **DMA / virtio:** `kernel/mem/dma`, `kernel/sec/dma`, `lib/virtio/queue.rs`.

### 1.2 Existing coverage we extend, never duplicate (§2.2)

- `slab.rs` already tests: use-after-free → realloc tag mismatch, double-free,
  guard-page violations at check/alloc/free, and zero-on-free, plus the
  `poke_for_test` single-byte corruption trapdoor (`#[cfg(test)] pub(crate)`).
- `ptr.rs` already tests: one-past-the-end rejection, `usize` overflow, and
  out-of-bounds slice windows.
- Integration tests `memory_isolation_qemu_aarch64` (plus its `riscv64`
  sibling and the host-level `memory_isolation`), `syscall_dispatch_qemu`, and
  the user chassis's round-trips on every port — the syscall-register,
  C-ABI and scheduling verticals among them — exist under
  `tests/integration/`.
- `lib/caps`, `kernel/{sec, ipc, syscall}` already carry proptest models and
  fuzz harnesses.

New work targets the CVE classes these do **not** yet hit.

### 1.3 Honest reach (§2.1, §2.6)

x86_64 holds every CPU to SMEP, SMAP and UMIP where the CPU offers them,
aarch64 to PAN where it offers it, and riscv64 runs with `sstatus.SUM` clear,
so where the hardware offers the protection the kernel cannot reach a user
page but through its validated copy (§5). On a CPU that offers none — the
Raspberry Pi 4's Cortex-A72, an x86 part without SMAP — only the discipline
of reaching user memory through the direct map holds, and the boot records
the absence at Warn (`KERNEL_BOOT_PROTECTIONS`, 4115); a software PAN for
those parts is staged (`PLAN.md` SW-PAN, `plans/OPEN-DEFECTS.md` D1626). KPTI/IBPB are `Pending`
and tied to **Stage 6** (`sidechannel.rs` states this). A live ring-3 entry path exists —
the Arch HAL `EnterUser` `iretq` primitive
(`kernel/arch/x86_64/src/userentry.rs`), exercised end-to-end by every
user-chassis vertical — as does the per-access `copy_from_user` hardware
fault trap (§5). Today we land:

1. host-level invariant tests against code that already exists,
2. QEMU CPU-control-register / entry-path tests that **gate** Stage 6, and
3. negative tests asserting the boundary is correctly absent / fail-closed.

A Stage-6-gated test is written **now as a real conformance target the feature
must pass**, never as an `#[ignore]` stub (§2.5).

## 2. Test forms (where each test lives, §7)

- **Host unit tests** — next to the code under `#[cfg(test)] mod tests`, or a
  `_tests.rs` sibling if the file would exceed 500 lines (§7).
- **QEMU integration tests** — under `tests/integration/<name>/`, mirroring
  `memory_isolation_qemu_aarch64` and `syscall_dispatch_qemu`. Used for
  anything needing real hardware semantics (control registers, `swapgs`,
  `sysret`, page faults).
- **Property tests** — `proptest`-style, folded into `cargo xtask proptest`
  (`--quick` per PR, `--soak` nightly, §19.7).
- **Fuzz harnesses** — `cargo-fuzz`/in-tree, folded into `cargo xtask fuzz`
  (`--quick` per PR, `--soak` nightly, §19.6). Crashing inputs join the
  regression corpus with an accompanying unit test (§19.6, §7).

## 3. Deliberate corruption / fault-injection tests

These exercise the **detector**, not the preventer: assume prevention already
failed, scribble over a sensitive structure through a sanctioned `#[cfg(test)]`
trapdoor, and assert the OS notices and **fails closed** (`Result::Err`, never
UB, never `panic!`).

### 3.1 The sanctioned mechanism

`slab.rs::poke_for_test(&mut self, offset, byte)` is the model: a
`#[cfg(test)] pub(crate)` one-byte trapdoor into raw storage, documented as
test-only. **Every** deliberate-corruption capability follows this pattern:

- gated behind `#[cfg(test)]`, never present in a release build,
- never leaks `unsafe` across a crate boundary (§2.10),
- never a production code path.

### 3.2 Slab metadata corruption (CWE-787 / CWE-416 / CWE-415)

- **Tag tamper.** Add a `#[cfg(test)]` trapdoor over `tags[]`; flip the tag of
  an in-use slot, then call `slot_mut`/`free` with the original handle and
  assert `SlabError::TagMismatch`. (Today `slab.rs` only tests the *rotation*
  path; this tests metadata tampering directly.)
- **`in_use[]` bitmap tamper.** Flip a freed slot's `in_use` bit to `true`
  (simulated freelist-corruption primitive); assert `alloc`/`free`/guard-check
  stays consistent and never hands out an aliased live slot.
- **Inter-slot / off-by-one guard scribble.** Extend the guard tests to poke at
  `object_size`, `object_size - 1`, `slot_stride ± 1`, the inter-slot guard, and
  the trailing guard; assert `GuardViolation` at the next `check_guards` /
  `alloc` / `free`.
- **Double-free / cross-cache confusion.** Free a handle, reallocate the slot,
  then free the *old* handle: must be `TagMismatch`/`UnknownHandle`, never a
  real free. Extend to interleaved multi-slab scenarios.

### 3.3 Stale-data / info-leak after corruption (CWE-908 / CWE-200)

- In `sensitive.rs`: write a recognisable credential pattern, free, then **poke
  the freed region back to non-zero** (simulate "zero-on-free skipped/
  corrupted"), realloc the same slot, and assert the reuse path returns
  all-zero (or detects the dirty slot). Proves zero-on-free is an *enforced*
  invariant, not incidental (§4).
- In `swap.rs`: the zero-on-free guarantee is void if paged-out secrets can be
  read back from a plaintext swap device (`AGENTS.md` §4), so the encrypted
  swap layer is in scope here. Host tests assert the only read/write path is
  `EncryptedSwap` (plaintext swap is unrepresentable), that a ciphertext record
  tampered in place fails authentication closed, and that the ephemeral
  per-boot `SwapKey` decrypts only its own boot's records.

### 3.4 Audit-log tampering (§19.4, CWE-345 / CWE-347)

Highest-value "corrupt a sensitive location and catch the fallout" target:

- Build a short hash-chained log under `/System/Logs` semantics; **mutate one
  entry's bytes in place** and assert chain verification reports a discontinuity
  (itself a security event, §19.4) and identifies the broken link.
- **Truncate the chain** without `CAP_LOG_ROTATE` and assert it is
  detected/rejected (fail-closed). Pure host tests; directly model log-forging
  CVEs.

### 3.5 CFI / descriptor-table corruption (§19.2, §10)

- Corrupt a CFI type-tag (derived from the §9 syscall-interface hash) and assert
  indirect-call dispatch refuses the target at the boundary — a load/dispatch-
  time refusal, not a runtime crash.
- For `gdt.rs`/`idt.rs`: corrupt a descriptor field in the in-memory table
  (kernel-CS DPL, an IST pointer) and assert the validator / `Idt::load` rejects
  the malformed table before it is installed.

### 3.6 DMA descriptor corruption (CWE-1257, Thunderclap-class)

- In `kernel/mem/dma` / `lib/virtio/queue.rs`: corrupt a device-supplied
  descriptor so its address/length escapes the granted region; assert it is
  rejected (fail-closed, §5.4). Fold malicious ring indices/lengths into a
  `cargo-fuzz` harness (§19.6) — the natural home for randomized corruption.

### 3.7 Property invariant over single-byte corruption

`proptest`: for any single-byte corruption at any offset in
`{guards, tags, in_use, log entry}`, the next operation either rejects or
repairs, and **never** returns a live aliased object or a verified-but-forged
log. Folds into `cargo xtask proptest --quick`/`--soak` (§19.7).

## 4. Memory-corruption CVE classes → tests

- **Heap/slab overflow & guard bypass (CWE-787; SLUB OOB writes).** Adversarial
  writes at slot/guard boundaries (see §3.2) plus a property test over random
  `(object_size, slot_count, offset, len)`: any write escaping `[offset,
  offset+len)` of a slot is detected and never silently corrupts a neighbour.
- **UAF under tag exhaustion (CWE-416, §19.10).** Allocate/free longer than
  `tag_count`; assert a stale handle's tag *collides* (document software tagging
  is probabilistic, §19.10) and that the deterministic **double-free** and
  **unknown-handle** backstops still catch it.
- **Integer-overflow → undersized allocation (CWE-190; `kmalloc(n*size)`).**
  Fuzz/property coverage on every size-computing path in `frame.rs`, `dma`,
  `vmm.rs`: `checked_*` everywhere, `OutOfRange`/`Result` never panic (§4).
- **Uninitialised-memory leak on reuse (CWE-908/200).** See §3.3; pair with a
  `kernel/mem` test that any allocation that ever held credentials/keys/
  capability tokens routes through the zero-on-free path (§4).
- **DMA/IOMMU escape (CWE-1257; Thunderclap).** See §3.6.

## 5. Privilege-boundary / ring-break CVE classes → tests

- **RFLAGS not sanitised on `syscall` entry (CWE-696; AC/DF/TF class).** Host
  test against `syscall_entry.rs::fmask_value()`: `IA32_FMASK` clears at minimum
  TF, DF, IF, AC, NT and the IOPL bits — a malicious user RFLAGS cannot carry
  `AC=1` (SMAP bypass) or `DF=1` (string direction) into the kernel. *Landable
  today; pure host test.* Interrupt, exception and trap-gate delivery clear no
  `DF`, so each such stub clears it before Rust, as the boot entry does: host
  tests `every_asynchronous_entry_stub_clears_the_direction_flag_before_rust`,
  `the_boot_entries_clear_the_direction_flag_before_rust`, and
  `every_entry_point_is_classified`, which keeps a new naked or assembly entry
  point from escaping them; an assembly stub a gate reaches only pushes
  immediates and jumps to a checked one
  (`every_gate_entered_assembly_stub_only_forwards`).
- **Stack-pivot / missing GS swap (CVE-2019-1125, `swapgs`).** *Landed:*
  every user-chassis vertical drops to ring 3 through the HAL `iretq`
  primitive and issues genuine ring-3 → ring-0 `syscall`s, exercising the
  entry stub's `swapgs` and kernel-stack switch end-to-end. Extend the
  syscall-register vertical's watch (it runs in the trap's kernel context) to
  assert the kernel ran on `rsp0`, not the user stack, and `gs` was
  kernel-side during dispatch. Host tests: `validate_kernel_rsp0` rejects a
  non-canonical / user-range `rsp0` before either entry stack is written
  (fail-closed); `every_gs_swap_sits_at_a_ring_boundary` pins every `swapgs`
  to a ring transition, and the side-channel tests pin the `lfence` that
  fences each conditional one.
- **`sysret` non-canonical RIP → #GP in ring 0 (CVE-2012-0217).** *Landed,
  structurally:* user space ends a page below the canonical hole
  (`syscall_entry::USER_VA_TOP`), so no `syscall` user code makes returns
  through `sysretq` to a non-canonical address, and the one other return
  address the kernel takes from a program — a new thread's entry — must name
  mapped memory in its own space. Host test:
  `no_user_syscall_returns_through_sysret_to_a_non_canonical_address`.
- **GDT/TSS/IDT integrity (call-gate / IST CVEs).** Host tests in
  `gdt.rs`/`idt.rs`: kernel CS is DPL0; user CS/SS are DPL3; TSS `rsp0`/IST
  point at guard-paged kernel stacks; `Idt::load` rejects a malformed table;
  double-fault, NMI and machine-check each use a separate IST stack (a
  kernel-stack overflow cannot recurse, and an NMI or machine check taken
  while the `syscall` entry or exit runs on the user's stack never pushes
  its frame there).
- **Kernel W^X and `CR0.WP` (CWE-123 / CWE-787; write-what-where into kernel
  text).** *Landed on x86_64* (`plans/OPEN-DEFECTS.md` D1571): every CPU runs
  on the kernel root, which maps nothing physical as itself, maps the image per
  section (text RX, read-only data and the boot stack's guard R+NX, data
  RW+NX), keeps the direct map
  non-executable with its alias of the text and read-only data read only, and
  sets `CR0.WP` on joining, so a read-only leaf holds against the kernel.
  Host tests in `paging::kernel_root` cover the table builders over adversarial
  section layouts and the bound on the tables they draw. aarch64 and riscv64
  still run on read/write/executable identity mappings (open rows in
  `plans/OPEN-DEFECTS.md`).
- **SMEP/SMAP/UMIP control bits (CWE-862; ret2usr / SMAP-bypass).** *Landed on
  x86_64* (`plans/OPEN-DEFECTS.md` D1579): joining the kernel root holds every
  CPU to `CR0.WP` and, where the CPU offers them, `CR4.SMEP`, `CR4.SMAP` and
  `CR4.UMIP` (`kernel/arch/x86_64/src/protection.rs`); the boot CPU settles the
  set and a CPU that cannot hold it does not join, but answers what it lacks
  and is stopped (`smp_cpu_lacks_protection`, D1592). The kernel reaches user
  memory only through the direct map, so it never sets `AC`, and every entry
  clears the `AC` user code may set. Host tests: `protection::tests` (the
  CPUID decode, the `CR4` bits, the join rule),
  `every_asynchronous_entry_stub_clears_the_alignment_check_flag_under_smap`,
  `every_shared_template_operand_is_bound_to_its_definition` (the `clac`
  test's `{smap}`/`{in_force}` bound to the SMAP bit and the set in force),
  `the_boot_entry_writes_rflags_whole`, and the `IA32_FMASK` tests above.
  QEMU: every x86_64 vertical runs on a model offering all three (`tools/qemu`
  `CPU`); `uaccess_fault_qemu_x86_64` asserts the `CR4` bits and the boot's
  record of them, and that a guarded copy reading a mapped user page through
  its user address faults while the same bytes copy through the direct map;
  the scheduling vertical's x86_64 twin (`sched_qemu_x86_64`) runs a model
  offering SMEP and UMIP without SMAP, so its entries are taken where `clac`
  does not exist while a protection is in force, and one `cross_cpu_tlb_shootdown_qemu_x86_64`
  enrolment runs plain `qemu64`, so an application processor joins under an
  empty set;
  `tairix-test-ap-lacking-smap-qemu-x86-64` cold-plugs an AP with SMAP off
  beside a boot CPU holding it and requires the start refused for exactly
  that, the AP dropped from the map and never run. A kernel instruction fetch from a user
  page is not provoked on the metal: `CR4.SMEP` is asserted set instead.
- **Firmware that hides the protections (CWE-693; D1591).** *Landed on
  x86_64*: an Intel part's *Limit CPUID Maxval* hides every basic leaf past 2,
  and with it SMEP, SMAP and UMIP, so each CPU lifts it before its offer is
  read, the lift's proof gating the read (`kernel/arch/x86_64/src/cpuid.rs`);
  every leaf goes through one max-leaf rule, and an XSAVE layout CPUID cannot
  vouch for refuses the CPU rather than sizing a save past its stack. *XD Bit
  Disable* would make `EFER.NXE` reserved: both trampolines clear it and arm
  NXE only where execute-disable is offered, and the boot refuses a CPU
  without it. Host tests: `cpuid::tests` (the lift touches only a limited
  Intel part's register, clears the limit alone and reads it back),
  `xstate::tests::an_xsave_image_too_small_for_a_save_or_too_large_to_publish_is_refused`,
  `xstate::tests::an_image_holds_each_enabled_component_whole`,
  `every_boot_entry_arms_execute_disable_only_where_it_is_offered`, and the
  boot record's level. QEMU: `tairix-test-fp-isolation-capped-cpuid-qemu-x86-64`
  runs an Intel model whose leaves stop at 2 and requires FXSAVE64. Neither
  QEMU nor KVM models the two firmware controls, so their writes are proven
  on the host alone.
- **PAN and `SUM` (CWE-862; the SMAP-bypass class on aarch64 and riscv64).**
  *Landed* (`plans/OPEN-DEFECTS.md` D1584, D1585). aarch64: the boot CPU
  settles whether PAN is in force from `ID_AA64MMFR1_EL1`, each CPU sets
  `PSTATE.PAN` as it starts and one that cannot does not join, but answers so
  and fails its start `smp_cpu_lacks_protection` (D1592); a core runs only on
  the boot CPU's verdict taking its join, each answer and verdict alone in a
  writeback granule of the core's own slot, and translation
  comes on with `SCTLR_EL1.SPAN` clear, so every exception taken to EL1 sets it
  again (`kernel/arch/aarch64/src/protection.rs`); a kernel-only Normal
  Non-Cacheable leaf is EL1's alone, and the watchdog's stack-link probe
  refuses an EL0 page. riscv64: every hart clears `sstatus.SUM` as it arms its
  trap vector and nothing sets it again, so the first-use floating-point trap
  retries without reading the instruction. Host tests: `protection::tests`,
  `non_cacheable_leaves_reach_el0_only_when_asked`, `sum_tests` (the clear,
  and every `sstatus` write in every S-mode source, the port's and the kernel
  binary's, by name or CSR number),
  `only_hold_writes_pan_and_every_sctlr_write_is_a_known_value` (aarch64) and
  `no_source_opens_user_pages_to_the_kernel` (x86_64, no `stac`), and
  `a_fault_is_retried_only_where_the_leaf_grants_the_access`. QEMU:
  `uaccess_fault_qemu_aarch64` and
  `uaccess_fault_qemu_riscv64` prove, through the check
  `uaccess_fault_qemu_x86_64` shares (`uaccess::conformance::reach_into`), a
  guarded copy reading a mapped user page through its user address faults
  while the same bytes copy through the kernel's own mapping, and the aarch64
  run that the stack-link probe refuses
  an EL0 page; `cross_cpu_tlb_shootdown_qemu_aarch64` requires a secondary
  core to hold PAN, and the probe to admit the core's own stack with
  translation off; `fp_isolation_qemu_riscv64` ends a task on an
  illegal instruction exactly once; and the boot's record
  (`KERNEL_BOOT_PROTECTIONS`) names `pan`: every aarch64 vertical but two
  runs under PAN on the default `cortex-a76`. `kernel_arch_boot_aarch64`'s
  GICv2 run boots on `cortex-a72` and requires the Warn record, and
  `accessed_bit_qemu_aarch64` boots there for its lack of hardware
  Access-flag updates.
- **Lock-free page-table updates (CWE-362 / CWE-416; a race restoring a freed
  frame's mapping).** *Landed* (`plans/OPEN-DEFECTS.md` D1586): the aarch64
  and riscv64 fault-time access-bit fix-ups take no lock, so they set the bit
  only by an exchange from the leaf their walk read
  (`tairix_arch_api::frames::Leaf::set_while`), and every software access to a
  live table is atomic: an unmap or permission change on another CPU is
  judged afresh, never written back over. Host tests: `frames::tests`, the
  per-port `*_never_restores_a_leaf_unmapped_after_its_walk`; loom:
  `kernel/arch/api/tests/loom.rs` (the update racing an unmap, two fix-ups
  of one leaf, and a table linked under a walk that follows it).
- **`copy_from_user` TOCTOU & non-canonical user pointers (CWE-367 / CWE-822).**
  *Host validator landed:* `syscall_entry.rs::validate_user_buffer` rejects a
  null, non-canonical, kernel-range, or wrapping user `(ptr, len)` buffer
  (`UserBufferError`), with host unit tests covering each case;
  `kernel/syscall/tests/fuzz_args.rs::pointer_shaped_user_ptr_inputs_are_handled_deterministically`
  drives every `UserPtr`-bearing syscall with pointer-shaped adversarial bases
  (null / kernel-half / non-canonical hole / top-of-space) and pins the
  null-rejection + no-panic invariant. *Arch-neutral copy landed:*
  `kernel/mem/src/uaccess.rs` (`copy_in`/`copy_out`) walks the caller's address
  space one page at a time, rejecting any page missing `USER` or the required
  read/write permission fail-closed (host-tested via `HostPageTable` /
  `SimPhysMap`). *Hardware fault fix-up landed:* the per-access byte move runs
  inside each MMU port's exported fault window (`tairix_arch_api::uaccess` +
  the per-port `uaccess` modules); a kernel-mode data fault whose saved PC
  lies in the window is redirected by the port's trap handler to the window's
  fix-up and surfaces as `UaccessError::Faulted` (collapsed onto the same
  `BadAddress` oracle-free errno), never a halt. Proven live by the
  `tests/integration/uaccess_fault_qemu_{riscv64,aarch64,x86_64}` verticals,
  which take real in-window read- and write-side faults through the shared
  `uaccess::conformance` checks.
- **Side-channel transition barriers (§19.1; Spectre/MDS/L1TF).** Conformance
  assertions the charter already mandates: syscall-entry barrier present
  (`lfence`), context-switch buffer flush present (`verw`), and
  `MitigationProfile::is_release_ready()` stays **false** while KPTI/IBPB are
  `Pending` (a negative honesty test that the port reports itself
  non-shippable). These guard against regression; they do not "find" a
  microarchitectural leak in a unit test.

## 6. Effectiveness — honest assessment (§2.6)

- **Highest yield, landable today (host + QEMU):** RFLAGS/FMASK sanitisation,
  `swapgs`/stack-pivot, `sysret` non-canonical RIP, GDT/TSS/IST invariants,
  slab overflow/guard adversarial writes, integer-overflow allocation fuzzing,
  zero-on-free info-leak, DMA descriptor fuzzing, slab metadata fault-injection,
  audit-log chain-tamper. All map to named CVE classes against already-landed
  code.
- **Highest yield but Stage-6-gated:** KPTI. Write the conformance/spec tests
  now as the gate; implement in Stage 6. (The `copy_from_user` hardware fault
  trap has landed — §5 — with per-port QEMU verticals, and so have x86_64's
  `CR0.WP` with its kernel W^X and its SMEP, SMAP and UMIP, aarch64's PAN, and
  riscv64's clear `SUM`.)
- **Regression-guard, not bug-finding:** the side-channel barrier /
  `is_release_ready` honesty tests.
- **What these tests cannot prove:** they validate the *detector*, not that
  corruption is impossible; software tagging is probabilistic (tag wrap,
  §19.10). State this in the test. Hardware-enforced detection (MTE faults) is
  Arch-HAL/Stage-6-gated.

## 7. Definition of Done (§7)

Every test here must go green under the **whole-project** gate, never a `-p`
subset:

1. `cargo fmt --all` (verify with `cargo fmt --all --check`).
2. `cargo xtask ci` — clippy `-D warnings`, deps-check, cfg-check, the QEMU
   test matrix, docs-check, `cargo deny`, the `--quick` fuzz/proptest gates,
   model-check, spec-review, crypto constant-time, abi-check.
3. `cargo xtask fuzz --secs 5` (on top of the `--quick` gate).
4. Anything else `.github/workflows/ci.yml` runs (e.g. `tools/ci/soak.sh`).
   On a developer machine (that's us) `tools/ci/soak.sh` runs for a **maximum
   of 20 seconds** (`tools/ci/soak.sh both --secs 20`); the unbounded 24 h
   soak is for the CI/soak host only, never a developer machine.

New fuzz/proptest harnesses fold automatically into the `--quick` PR gate and
the nightly `--soak`. Any failure found — yours or pre-existing — is fixed or
reverted before the task is done (§2.5, §7).

## 8. Suggested landing order

1. **Adversarial memory tests** (already-landed code, no Stage-6 deps): slab
   guard/UAF-wrap/overflow adversarial writes, zero-on-free info-leak, DMA
   descriptor fuzz, integer-overflow allocation fuzz.
2. **Metadata fault-injection** (extends `poke_for_test`): `tags[]`/`in_use[]`
   corruption trapdoors, tag-tamper and dirty-slot-reuse tests, single-byte
   corruption `proptest`.
3. **Audit-log chain-tamper** tests (§19.4).
4. **Ring-boundary QEMU tests:** `fmask`/RFLAGS, `swapgs`/stack-pivot, `sysret`
   non-canonical RIP, GDT/TSS/IST invariants.
5. **Stage-6-gated conformance specs:** `copy_from_user` TOCTOU, KPTI —
   written now as the gate the feature must pass.
