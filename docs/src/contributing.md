# Contributing

All contributors — human or AI — must read the [`AGENTS.md`][agents] charter
before opening a pull request. It is binding; this page does not restate its
rules, it points to them.

## Workflow

0. Create the build's signing key set once per machine with
   `cargo xtask keys init`. Every build signs the kernel's drivers and the
   system's programs with it, the kernel trusts only what it signed, and a
   build without one fails: there is no shared fallback key. It is written
   outside the tree, readable by its owner alone, at
   `$XDG_DATA_HOME/tairix/signing-keys` (else
   `~/.local/share/tairix/signing-keys`); `TAIRIX_SIGNING_KEYS` names another,
   by absolute path. Images are reproducible given their key set.
1. Pick a stage from [`PLAN.md`][plan]. Do not begin a stage before its
   listed dependencies are complete.
2. Discuss non-trivial design changes in an issue first. Inventing public
   interfaces is forbidden; extend versioned ones instead.
3. Run `cargo xtask ci` locally before pushing. The same command runs in
   CI and must be green. It runs each test exactly once, on a developer
   machine and a CI runner alike ([§7][test]); the flake-hunting
   repetition lives in the time-limited GitHub soaks, not in `ci`. Every
   cargo xtask runs compiles without incremental state, as CI does, so a
   local run tests the machine code CI tests: incremental compilation
   inlines differently, and how much guest time a loop takes depends on
   what was inlined into it.
4. Update documentation in the same commit as the code it describes —
   rustdoc on every public item and the relevant page in `docs/src/`.
5. A workflow names each action by its release's full commit SHA, the
   release in a trailing comment (`actions/checkout@<sha> # v7.0.1`): whoever
   controls a tag can move it, and the self-hosted runner executes whatever it
   names. Bump the SHA and the comment together.

## How long `cargo xtask ci` takes, and how to run it under a tool cap

Budget **about two hours** on a two-dozen-core host from a cold `target/` —
the sum of the stage costs below — which is where the gate and CI both start,
each cleaning first: `-Z build-std` recompiles `core`/`alloc` per target and
every image profile links from scratch. The CI runner takes about twice as
long, which the `ci` job's cap in `.github/workflows/ci.yml` is sized to.

Every stage reports its own wall clock. `grep 'stage:' ci.log` gives the
per-stage totals the pipeline is ordered by; `grep 'done in' ci.log` gives the
finer per-command lines inside them — sequential steps and concurrent jobs
alike, so a job running at most of its budget is visible before a slower host
turns it into a kill. A job that is killed still prints the output it had
produced, which names the test it was in, and a command or check that fails
says why on the line before its closing `FAILED in`. A step a terminating
signal cut off, which the run passes on to every child as it ends, closes with
`INTERRUPTED by SIGTERM in` (or the signal taken) instead, so a stopped run's
log never reads as a test that failed. A measured cold run:

| Stage | Cost | Shape |
| --- | --- | --- |
| `deny` | 1 s | sequential; reads `Cargo.lock`, compiles nothing |
| static gates (`deps-check`, `cfg-check`, `board-check`, `event-ids`, `driver-exits`, `charter-cite`, `source-text`, `spec-review`, `ignore-check`, `static-mut-check`, `nanos-check`, `help-lint`, `devids`, `unicode`, `spirv`, `shaders`, `surfaces`, `c-header`, `font-atlas`, `icons`, `abi-check`, `model-check`, …) | 5 s makespan | concurrent group |
| `fmt --check` | 17 s | sequential, streams live |
| `crypto-constant-time` | 17 s | `lib/crypto` re-run under release |
| `proptest --once` | 49 s | one iteration, logged seed |
| `loom` (the interleaving oracle over the protocols `commands/loom.rs` enrols) | 133 s | one process per crate, concurrent |
| `fuzz --once` | 304 s | one iteration per harness, logged seed |
| `docs-check` (rustdoc for the host and each target stratum + mdBook + link check) | 427 s | sequential |
| `clippy` host + 2 feature-lane + 26 target passes | 527 s | sequential |
| `image` gate | 1066 s | sequential |
| `test --qemu --wasm` (host matrix + doctests + the QEMU guests + the wasm32 verticals + the fixture cross-compiles) | 2889 s, its host test targets and guests built first | guests concurrent, `nproc/3` weighted budget |
| `miri` (the UB oracle over the hand-written `unsafe` cores, the userland runtime, its C stubs and the driver host, the three paging ports and the wasm32 port's syscall entry, the device-tree reader, `kernel/mem`, `kernel/core`, the kernel binary's library, the MLFQ run queue, the DMA translation unit families, `lib/virtio` with the drivers that drive its rings, and the GENET frame carve) | 2386 s | one process per crate, concurrent; `lib/collections`'s, `kernel/core`'s, the kernel binary's, `lib/spirv`'s, `lib/wgsl`'s and `lib/gpu`'s libraries and `lib/wgsl`'s run tests, `kernel/mem`, `lib/abi`, `lib/rt`, the aarch64 and x86_64 ports, the DMA translation API and its RISC-V, AMD-Vi and virtio-iommu families, the virtio-gpu driver's library and GENET dealt across the host's cores, at most 64 tests a shard |

Miri runs one interpreted thread at a time and reports a single CPU to the
program, so libtest takes a crate's tests one after another whatever the host
has. `kernel/mem`'s five hundred and more therefore came to twenty minutes in a single
single-core process — most of the stage, against a forty-five-minute per-job
budget it eventually overran on a slower runner, while the rest of the machine
idled. Such a target is `Spread::Sharded`: the stage enumerates it through the
test binary's own `--list` and deals the names round-robin across one process
per core, or more where that would put over 64 tests in one, so the makespan is
the heaviest shard rather than the sum. The partition comes from the binary
rather than a hand-kept list, so a test added later cannot fall outside every
shard and go uninterpreted.

A shard's libtest summary counts every test dealt to the other shards as
filtered out, so its exit status says nothing about what it ran. The runner
reads each binary's summary instead and holds the job to its account
(`commands/libtest.rs`): a shard to passing exactly the tests it was dealt,
and every other test job to running every test it was given, none ignored.

Dealt one per core alone, a shard's share grew with the suite and with every
core the host lacked while its budget stayed fixed: `kernel/core`'s library,
dealt 24 ways on a developer machine, went 16 ways on the runner, and four of
its shards overran there (`plans/OPEN-DEFECTS.md` D1054). The bound gives a
large suite the same shards on every host with fewer cores than it has shards,
so the shard a runner overruns is the one a developer replays. The deal is still
blind to cost, so a test is kept
cheap to interpret. One that reaches its state through tens of thousands of
operations where a few dozen reach the same state is restructured — the frame
allocator's zone tests drain a zone a block at a time, not a frame at a time —
and a fixture is carried rather than made where making it is the cost: one
PBKDF2 derivation at the minimum accepted cost takes minutes interpreted, so
the account suites decode precomputed password records and derive only where a
login is the assertion, and those few leave the interpreter. A slower runner
found the cost again: `lib/collections` still ran whole in one process and
overran, and single tests took up to ten minutes interpreted, a shard holding
one spending four fifths of its job budget there (`plans/OPEN-DEFECTS.md`
D1154).

The cost that remains is the aliasing model, not the code: a `dma` test clearing
its blocks a byte at a time cost 716 s under Stacked Borrows, 208 s under Tree
Borrows and 44 s with the model off. Stacked Borrows
stands — it is the stricter of the two, and the one intrusive pointer code is
likeliest to violate — so where the interpreted extent is a sample rather than
the assertion it is scaled under `cfg(miri)`. Where the extent is the assertion
and the `unsafe` it reaches is reached elsewhere, the test is excluded by name
instead — a capacity, a whole one-mebibyte transfer, a poll budget spun out, a
batch of samples, a login's derivation, an AMD-Vi device table rewritten for
interrupt remapping — and so is a test that reaches no `unsafe` at all, such as
a port's scan of its own assembly sources. The heaviest are `lib/abi`'s
single-byte sweep of the 2.8 KiB machine report and the aarch64 port's
redistributor that never wakes, half an hour each through safe code. What is
done a byte at a time, free natively but minutes interpreted, is done in bulk
instead, a fixture's building and a clear alike: `kernel/mem`'s test streaming
thirteen 32-page device regions through a full-gigabyte window took four hours
while each was cleared so, and takes 22 s cleared whole. The
registry names every exclusion and carries its reason, and the stage checks
each against the test binary's own listing: an exclusion that names no listed
test — the old name of a test renamed since, which would otherwise run
interpreted unskipped, or a deleted one's — fails the stage, as does a module
filter naming none, whose module a rename would otherwise drop from the stage
without a word, and exclusions that leave a target nothing to run. A target
run in one process lists its tests for that as its own job starts, so the
check overlaps the rest of the stage; it reports as a step of its own, and its
time comes out of the job's budget.

The stage builds for the host, so what it interprets follows the host's
architecture. A crate that compiles its vector kernels by architecture —
`lib/raster`'s compositor kernels, `lib/collections`' group scan — is
interpreted as SSE2 on an x86_64 host and as NEON on an AArch64 one, so a green
stage vouches only for its own host's kernels. What the interpreter refuses on
a host is skipped there alone (`HOST_REFUSALS`, with its reason): on an AArch64
host the NEON blur, whose per-lane shift count the interpreter cannot execute,
so no host interprets that kernel. Only SHA-2 is made the same everywhere:
every interpreted build takes `sha2`'s portable backend (`SHA2_PORTABLE`, after
the caller's own flags, as cargo reads them), since an AArch64 host's
interpreter executes no SHA-2 instruction and the hardware backends' constant
loads, SHA-256's and SHA-512's alike, break Stacked Borrows
(`plans/OPEN-DEFECTS.md` D1588). A targeted run outside the stage — `cargo miri
test -p <crate>` for a crate that reaches `sha2` — needs the same
`--cfg sha2_backend="soft"` on an AArch64 host.

Figures in this table are wall clock, taken from outside. Miri's own clock is
virtual: the `finished in …` line a test binary prints under the interpreter is
**not** wall time and can exceed it severalfold, so the runner's own per-job
line is the figure to read, never libtest's.

The order is that table, cheapest first, and it is maintained against
*measured* cost rather than a guess about which gate usually trips. A cheap
stage placed behind an expensive one makes every one of its failures pay the
expensive stage first for nothing: `deny` at one second once sat behind the
417-second test phase. Where two stages' costs overlap from run to run —
`fmt --check` and `crypto-constant-time`, and the matrix and `miri` — the
likelier to fail runs first, so one run's figures can read out of order there.
Re-measure before reordering; that is what the `stage:` lines are for.

The `image` gate's position is the one that looks like an exception and is
not. It reads like terminal assembly — the thing you do once what it packages
holds — but it ships nothing: it proves that each image builds and that its
card boots, a few seconds each, so an image-breaking change need not pay 28
minutes of QEMU first.

The pipeline **cannot** be squeezed under ten minutes: the QEMU phase's
theoretical floor alone is around five minutes, and the stages above it are
serialised by cargo's build-directory lock, which makes concurrent `cargo`
invocations against one target directory wait rather than overlap.

That matters when an AI agent runs the gate, because an agent harness caps a
single tool call — ten minutes in Claude Code. A foreground call is **killed
mid-pipeline** at the cap and writes no exit status at all, so it is strictly
worse than useless: it burns the ten minutes and tells you nothing. Run it so
the process is tracked to exit and its status is recorded:

```sh
{ cargo xtask ci > ci.log 2>&1; echo "CI-RC=$?" >> ci.log; }
```

Then read `CI-RC=` from the log. That value is written only after the process
exits, so it is the real status — a wrapper's or a shell's exit code may be the
`echo`'s, and partial log output is not evidence of anything. Confirm the run
reached the end (the stage list finishes at `[miri]`, and the enrolled
and completed QEMU counts match) rather than judging by elapsed time.

This is the case [§7][test] names in "watch the gate to completion and report
only its real exit status". It is not licence to start the gate and move on:
finish every source and documentation edit first, so the run covers the tree you
will report on, do no other work while it runs, and stop the run if an edit
becomes necessary — its result would no longer describe the tree you report on.

## Flaky tests are defects — fix them, never re-run them

A test that fails intermittently is a **bug**, and it is fixed like any other
bug ([§7][test], [§2.5][agents], [§2.18][agents]). This is binding and has no
exceptions:

- **"Machine load" is never an excuse.** Do **not** dismiss a failure as
  "flaky because the machine was busy", "CPU contention", "an oversubscribed
  host", "a slow CI runner", or "it passes when I run it on its own".
  Re-running a failed test in isolation until it goes green is **not** an
  investigation and **not** a fix — it is the exact get-out the charter forbids.
- **Load exposes real bugs; it does not cause false failures.** Every time a
  failure in this project has been blamed on machine load, it has turned out to
  be a genuine defect — a race, an unsynchronised wait, an unbounded queue, a
  budget sized to an idle host, a missing completion signal — that the load
  merely revealed. Treat a failure that appears under load as a confirmed
  defect and find its root cause.
- **A green re-run is not evidence the defect is gone.** It proves only that
  the failure is intermittent, which is precisely the bug. Diagnose the *why*,
  fix the code or the test so it cannot recur under any load, and add a
  regression test ([§7][test]).
- **A load-dependent timeout is fixed structurally**, not retried: size the
  budget to the actual work, bound concurrency so guests do not oversubscribe
  the host, or add a completion signal ([§7][test]). See the CI soak notes in
  `tools/ci/README.md`.

Do not report work as done while any test has failed even once during the
change. If the real fix is genuinely too large for the current change, stop and
ask — never wave the failure through as transient, load, or environment.

## What `cargo xtask ci` runs

The steps run in this order, the gates from `deps-check` to `model-check`
concurrently as the one `static gates` stage:

| Step | What it does |
| --- | --- |
| `deny`        | `cargo deny --all-features check` (license + advisory)      |
| `deps-check`  | Enforces the [§17.4 modularity graph][modularity]           |
| `cfg-check`   | Rejects target-conditional `cfg` outside the arch ports, inside a freestanding port one that omits `target_os`, and anywhere but `tools/xtask/` an attribute `cfg` naming `miri` |
| `board-check` | Rejects a board, SoC or board part named in generic code: the Rust sources and crate READMEs under `lib/`, `kernel/`, `drivers/` and `userland/`, outside the ports, each device's own crate and the Settings application's Raspberry Pi category |
| `event-ids`   | Rejects an event id outside its crate's range in `tairix_log::registry`, a crate defining ids with no range, one id defined by two crates, and an id a removed event carried (`registry::RETIRED`) |
| `driver-exits`| Rejects an exit code or `exit` module declared by a crate built on the driver runtime: every driver ends through `tairix_drvrt::exit` |
| `help-lint` | Lints every command app's discovered `Help/` tree: the canonical `en-US/` documents, locale completeness, structure, option drift and the content policy |
| `spec-review` | Rejects an unreviewed AI-drafted-artefact marker that reached the tree |
| `ignore-check` | Rejects an ignored test in any spelling — `#[ignore]`, a `cfg_attr` that ignores, a doc example fenced `ignore` — since libtest reports one as skipped under a green gate |
| `static-mut-check` | Rejects a `static mut` declaration, state with no owner and no synchronisation: storage reached by address is a plain `static` over interior mutability (`tairix_kalloc::Arena`) |
| `nanos-check` | Rejects, wherever they stand, a power of ten worth a billion, the `u64` twin `tairix_abi::time::NANOS_PER_SEC_U64` derived again from the `u32` `NANOS_PER_SEC`, and either name declared anew; and a billion literal, integer or float, as an operand of arithmetic, read through brackets, conversions, casts, `?` and a wrapped line, and for an integer as the whole value of a binding, an assignment or a field or an element of a one-line tuple, array or match arm. A call's argument, a comparison, a negated or bitwise operand and a table across lines are not examined. A billion refused that is no conversion, a gigahertz rate or an instant in seconds, is listed with its reason in the check's exemptions; each entry keeps one line, and one no line reads any more fails the check |
| `charter-cite`| Rejects a comment or package description citing a charter section instead of the reason ([§2.11][cite]) |
| `source-text` | Rejects a control byte other than tab and newline in source and documents, outside the planning and charter files |
| `supply-chain`| Source-hash allow-list + RUSTSEC advisory SLA ([§19.3][sc]) |
| `abi-check`   | Cross-checks the kernel syscall table against `lib/abi`     |
| `c-header` | Verifies the generated C header in `include/` against `lib/abi` |
| `font-atlas` | Verifies the system glyph atlas against the committed faces, regenerated in-process |
| `devids` | Verifies the PCI, USB and IEEE OUI tables against their vetted snapshots, regenerated in-process |
| `unicode` | Verifies the Unicode property tables against the pinned UCD snapshot, regenerated in-process |
| `spirv` | Verifies the SPIR-V grammar tables against the pinned Khronos grammar, regenerated in-process |
| `shaders` | Builds the pinned shader sets from their Rust sources and compares each module with its committed file |
| `surfaces` | Learns the surfaces Daymark's scene is made of from the wallpaper again and compares each with its committed file |
| `artsheet` | Measures the shipped figure art against its bounds and the committed ledger |
| `icons` | Redraws the file-type icon masters in-process and compares each with its committed file |
| `openmicro-roms` | Rebuilds each clean-room ROM image `OpenMicro.app` carries and compares it with its committed file in the crate's `firmware/`, refusing any other image there |
| `riscos-sprites` | Redraws TAIRiX Bridge's file-type sprites from the icon masters and compares them with the committed `Wimp/Sprites22` |
| `model-check` | Exhaustively model-checks the capability + IPC state machine and the hand-on of freed room, failing on any invariant counterexample |
| `fmt --check` | `cargo fmt --all -- --check` |
| `crypto-constant-time` | Re-runs `lib/crypto`'s tests under release optimisation, where the optimiser can break constant time |
| `proptest --once` | Runs one iteration of each stateful capability model, fresh logged seed |
| `loom` | Model-checks every protocol `commands/loom.rs`'s `TARGETS` enrols over every thread interleaving, building the code only it compiles with warnings denied |
| `fuzz --once` | Runs each fuzz harness once, fresh+logged seed ([§19.6][fz]) |
| `docs-check`  | `cargo doc` (deny warnings) for the host and, for every freestanding Tier-1 target, each stratum the `clippy` passes select, the `lib/*` crates with their `program` features on and the kernel with the debug image's diagnostics on, and the browser target's backend, so docs only a freestanding build compiles are checked too + `mdbook build` (link checked) |
| `clippy`      | `-D warnings` for the host **and once per Tier-1 target** (see below) |
| `image`       | Builds every delivered image profile end-to-end (`debug` and `installer` for each image platform) and boots each, as it is written to a card, on QEMU's model of its board ([a card booted on the board's own model](platform/aarch64.md#a-card-booted-on-the-boards-own-model)), so a change that breaks an image cannot land green |
| `test --qemu --wasm` | the host test targets and the QEMU guests built first, under the two-hour build budget, so a run's own budget goes on running; then `cargo test --workspace --all-targets`, then the workspace's doctests, then the packages the debug image's kernel diagnostics turn a feature on in, with those features (read from the manifests), then the QEMU matrix and the wasm32 verticals, run once ([§7][test]); each host pass starts in a randomised order, seed logged (see below), and is held to having run every test, none ignored (`commands/libtest.rs`); the device-tree tests read the pinned Raspberry Pi firmware, which the stage verifies against `tools/mkimage/firmware.lock` once, fetching what the cache lacks unless `TAIRIX_PI_FIRMWARE` names a directory, and names to every host pass; the scene tier is left to `ci-long` (see below) |
| `miri` | Interprets every crate `commands/miri.rs`'s `TARGETS` enrols under the undefined-behaviour oracle |

The tree scans (`cfg-check`, `board-check`, `charter-cite`, `source-text`, `spec-review`, `ignore-check`, `static-mut-check`, `nanos-check`)
walk what a change can carry: `target/`, `.git` and every untracked path git
ignores (fetched tooling, the generated book, built images) are passed over,
and a tracked file is scanned even where an ignore pattern names it.

## The host tests run in a randomised order

A test suite is a set, not a sequence. The harness's default is alphabetical,
so a test that reads process-global state another test writes stays green for
as long as the two happen to start the right way round — and then fails when an
unrelated change renames or adds a test and reshuffles them. `kernel/core`'s
suite had accumulated more than a dozen such tests, four of which *hung*
rather than failed (`plans/OPEN-DEFECTS.md` D90).

The `test` step therefore starts each host pass in a fresh random order
(`cargo xtask test --shuffle`, which `ci` passes), so an order-dependent suite
fails the gate that introduces it. The seed is in the step's label:

```text
xtask: [test (order seed 1788601047185464875)] ...
```

Feed it back to replay exactly that order:

```sh
cargo xtask test --shuffle-seed 1788601047185464875
```

`cargo xtask ci-long`'s flake hunt gives each of its replicas an order of its
own too, so ordering is hunted alongside timing.

A test that depends on start order is a defect, not a configuration: fix the
test so it owns what it reads, exercise the whole lifecycle in one test, or
sequence the dependency explicitly — never by hoping for an order.

## The scene tier runs in `ci-long`, not `ci`

The ray tracer's long tests that compose or prepare a whole scene, its
screensaver bundle's that prepare or trace one, and `WinterSun`'s that survey whole
realms cost more with every detail the scenes and the land gain. They build
only with their package's `scene-tests` feature, so neither the workspace pass
nor `ci` runs them. `ci-long` does, its concurrent
replicas one at a time since one run fills the machine, and so does:

```sh
cargo xtask test --scenes                             # the host matrix, then the tier
cargo test -p tairix-raytrace --features scene-tests  # one package's tier
```

The tier's packages are whichever declare the feature. `ci` still lints them
with it on, so the tier keeps compiling. A whole-scene test taking more than a
few seconds carries `#[cfg(feature = "scene-tests")]`, as does a survey of a
whole realm and the helpers only it uses; a quick one, and a test of one piece
built by hand, stays in `ci`.

## A test owns the ids it keys process-global state on

Shuffling finds an order dependence; it cannot find a *parallel* one. Several
registries the reclaim path scrubs are process-global and keyed on a task id —
the call-endpoint registry by endpoint owner and by call poster, the wait-set
table, the shared-region table — and `exit` reaches all of them, from tests
that hold no registry guard and need none. A test that hand-picks an id a
sibling reclaims therefore loses its own in-flight state mid-assert, at an
interleaving far too rare for a re-run to reproduce
(`plans/OPEN-DEFECTS.md` D147).

A `kernel/core` test therefore draws every id it keys such state on from its
own claim: `test_boot::claim_task` for the first principal and
`test_boot::claim_peer_task` for each further one. The claim issues a block of
ids from a range reserved far above every hand-written one, so the collision is
unrepresentable rather than a note each new test has to remember — and the
`registry_guard` helpers, which serialise a registry's *residents*, do not and
cannot cover it.

Per-CPU state is the same hazard keyed on a CPU: the preempt latch, the
published live space, running stack and resume handle, and the watchdog stamps
share one table, and every unpinned `TestArch` reports CPU 0. A test that pins
a CPU takes it from `test_boot::claim_cpu`, which never hands a slot out twice,
and runs on it through `TestArch::on_cpu`. The test publication helpers refuse
a CPU no test claimed, so a hand-picked one fails every run rather than one in
thousands.

## A host test's waits block on its boot

A host test has no dispatch loop. A thread that only claims the scheduler
(`test_boot::claim_scheduler`) runs on a CPU with no per-CPU slot, so it can
never block on a peer: a syscall or kernel-client wait it starts fails closed
with `NotImplemented`, withdrawing any call it posted, as one no scheduler can
park does on a booted system. A test whose threads wait on one another
runs them as the tasks of a `test_boot::HostBoot` instead: one test's kernel
instance, holding a claimed CPU slot, a virtual clock and a record per task.

- `HostBoot::claim` makes the calling thread its first task, and
  `HostBoot::current` names the boot of the task calling it. `spawn` runs a
  closure as a further task, whose value `HostTask::join` waits for; `enter`
  admits a thread started some other way until its guard drops, and
  `enter_unparkable` admits one whose parks fail closed. Admit a thread
  before another task blocks waiting on it.
- A park reaches the boot's resume handle through `reschedule_current`, as on
  a booted system, and runs the scheduler's own `park::settle`: a wake already
  owed returns at once, and otherwise the thread blocks until a wake readies
  it. A wake runs `park::unpark_task`, so a handoff costs a wakeup. A syscall
  handler reads its CPU from its architecture, so a handler under test runs
  on `TestArch::on_cpu(boot.cpu())`.
- Every thread that waits or wakes is a task of the boot. A wake reaches only
  the waking thread's boot: another test's task on a shared queue is answered
  as landed and left alone, and a retired task answers that it can never run.
- `advance_clock` is the boot's timer interrupt: every other task is woken to
  re-check its deadline.
- A task about to block while every other live task waits on another —
  parked, or joining a live task — fails the test and wakes the rest to fail
  too, so a lost wake fails rather than hangs.
- `until_blocked` sequences a test on a task's park, and `waits` counts the
  parks that blocked, so a test can assert that a round trip blocked exactly
  once.
- A fixture server is a task, never a loop polling a stop flag.
  `spawn_until_stopped` hands its body the question whether it has been
  asked to stop, which it asks after each park, and `StoppableTask::stop`
  asks, ends the park the task is in and waits for it to retire.
  `test_boot::serve` answers an endpoint so: each `serve_next` receives
  through `callreg::receive_call`, the blocking receive `call_recv` runs,
  parked on `SERVE_WAITQ`, then replies and wakes whom `call_reply` wakes. A
  stand-in for `devmgr` parks on `HW_TREE_WAITQ`, which every change to the
  hardware tree wakes.

`kernel/core`'s own tests reach it as `crate::test_boot`; the kernel binary's
tests reach it through the `test-arch` feature.

## How a QEMU vertical is built

A QEMU vertical is a family's one judgement, run on every port that can run
it. What the ports share lives once, in `tests/integration`; a per-port crate
holds only what its board makes different — usually a single macro call.

| Layer | Crate | What it gives a kernel |
|---|---|---|
| The port | `port_kernel` | `kernel_main` with the board's entry ABI, the panic handler, the heap, the console, and the finisher: `pass`, and `fail` at a failure-table point |
| The production composition | `user_chassis` | the board brought up and the boot path's scheduler, dispatch hook, producers and spawn services composed as `init` composes them; a `Vertical` runs programs through the production spawn seam and is reaped by the production dispatch loop |
| The production boot | `boot_chassis` | the board's own boot pipeline, with the device tree, hardware-tree source or PID 1 seam swapped only where a vertical names one; every log and audit record handed to the vertical's `Witness` with the stream it came on and then replayed to the console (only the kernel writes the audit stream, so a kernel record is judged only there); `boot_tree` is the tree the boot read |
| The judgement | `<family>_vertical` | the family's run, witness or `Port` trait, written once and host-tested where it is pure |
| The contract | `<family>_wire` | the values a kernel and its program, or the runner and a guest, must agree on, defined once |

A failure point is a `tests/integration/finisher` `failure_table!` variant: each
site its own code, checked distinct at compile time, and a description the run
logs beside it. A wait for an interrupt is a masked check-then-halt
(`tairix_sync::irq::wait_until`), never a flag test followed by a halt an
interrupt in between would leave asleep.

A guest's kernel is built in the dev profile. An installer image carries the
release build, whose generated code a dev guest says nothing of, so each port's
boot to its first process (`spawn_init_vertical`) and its start of a second CPU
(`smp_vertical`'s shootdown) run over that build too, named `(as shipped)` in
the log. So does a whole aarch64 system, the one an image ships for: the kernel,
its drivers and its programs, from the root's unlock to the desktop. The
`image` stage boots the installer image itself, and the debug one.

A check one port runs belongs on every port that can run it: a property only
one port was ever asked to show is one the others may silently lack.

## `clippy` lints every target, not just the host

A host-only `cargo clippy --workspace --all-targets` lints almost none of the
code that actually ships. A kernel subsystem, an architecture backend, a
driver, a system service and an application body are compiled only when their
crate is built for a bare-metal triple — most of them behind the `freestanding`
cfg each crate's `build.rs` sets when the target OS is `none`, whose host arm is
an inert stub. The image and QEMU stages then compile those bodies but never
lint them, so a lint in shipped code could not fail CI.

`clippy` therefore runs the same `-D warnings` pass once per target:

| Pass | What it covers |
| ---- | -------------- |
| host | `--workspace --all-targets`, including every unit-test target |
| host, **each feature lane** | `--all-targets` over the packages the debug image's kernel diagnostics reach, then over the scene tier, each with its lane's features on: configurations no other host pass builds |
| each of the three freestanding Tier-1 triples, **once per stratum** | `kernel/*`, then `lib/*`, then `drivers/*` + `userland/*` — every workspace member the image pipeline cross-compiles, less host-only `tools/*`, less `tests/*`, and less a foreign `kernel/arch/<other>` |
| each freestanding triple, **the libraries' `program` features** | every `lib/*` crate declaring a `program` feature, with it on: its runtime half is otherwise linted only inside a program that turns it on, so a library no program uses yet would ship a path nothing compiles |
| each freestanding triple, **the kernel with the debug image's diagnostics** | the kernel stratum again with `KERNEL_DIAGNOSTICS_FEATURES` on, the only configuration those bodies are built in |
| each freestanding triple, **its backend alone** | `kernel/arch/<target>` with its default features, as a QEMU guest built by itself links it — without the `sched-arch` the kernel pass unifies in, so its always-compiled core must stand on its own |
| each freestanding triple, **its QEMU guests** | every kernel the QEMU stage enrols for the triple, in the one invocation that stage builds them in |
| each freestanding triple, **its guest programs** | every image a build script in those kernels' dependency closure names to the harness, so an image is linted exactly where a kernel carries it, and every fixture bundle the stage composes into a disk's stores |
| `wasm32-unknown-unknown` | `kernel/arch/wasm32` + `kernel/arch/api` (the only product code the browser target builds), and the browser verticals |

Every selection is *derived* — from the workspace member list, the manifests'
features, the QEMU and wasm vertical tables and the fixtures' build scripts —
so a new crate or vertical is linted without being added to a second list. `--all-targets` is absent from the target
passes because a bare-metal target has no test harness to link one against; the
host passes cover those.

The stratum split is load-bearing, not cosmetic. Cargo unifies features across
every package named in one invocation, so naming the kernel binary alongside
the userland programs turns on the `program` features of their shared
dependencies and links `lib/rt`'s `#[global_allocator]` and `#[panic_handler]`
into the kernel — a duplicate `panic_impl` lang item. The image pipeline builds
the kernel and the programs separately for the same reason.

## Every step is time-limited

No pipeline step can run forever. Every external command a pipeline step
spawns but a QEMU guest, down to a `--version` probe, is given a wall-clock
budget; when a step overruns it, or exits leaving something it started holding
its output open past it, its whole process group is signalled — `SIGTERM`,
then `SIGKILL` once the step has exited or a short grace period has passed,
for whatever it left — and the step fails, naming itself, its budget, and any
process the kill could not reap. The step is not reaped until the
group has been signalled for the last time, so its pid, which is the group's
id, cannot be taken over by another process the kill would then reach.

Killing the *group* rather than the direct child is the point: a `cargo` step
is really the rustc, test-binary and QEMU processes it spawns, and killing only
the child would leave those running, holding the build lock and the terminal.
A Ctrl-C, a hang-up or a `kill` of xtask goes on to every step still running,
each its whole group, QEMU guests and steps still starting included, and xtask
ends with that signal once they have all gone; a second one kills them all, and
xtask then waits only a few seconds for them to be reaped, and a moment more to
name any it leaves, however full its stderr. A signal xtask was started with
ignored, as `nohup` leaves a hang-up, stays ignored. A terminal that has hung
up, or a pipe whose reader has gone, loses xtask's messages but never ends a
run before its steps have; one that is only full is waited out.

An overrun is a hard failure. It is never retried and never folds into a
passing result, because a step that hangs is a defect in exactly the way the
previous section describes — an unbounded wait, a missing completion signal, a
budget sized to an idle host — not a nuisance to paper over.

Ordinary steps share one default budget; a step known in advance to need
longer (the image gate, the QEMU matrix build) asks for a larger one
explicitly. A slow machine can raise every budget at once with
`TAIRIX_XTASK_TIMEOUT_SECS=<seconds>`; the override only ever *raises* a
budget, so it cannot silently shorten one, and a malformed value stops xtask
as it starts rather than being quietly ignored. It raises a soaking child's
allowance past its soak budget too. A QEMU guest runs under no step
budget, and the override does not reach it: its own silence deadline and
runtime ceiling bound it, and a guest that reaches either is sent `SIGKILL`
once the interrogation below has read it.

A guest killed for falling silent, for reaching its runtime ceiling, or because
its kernel wrote a fatal record, is stopped and interrogated over its QEMU
monitor first. Every vCPU's registers and 32 KiB of its stack are read — and,
for a fatal record, the stack it names, through the CPU it names — along with
the cause the kernel's fatal latch kept, which survives a report that never
reached the console. The addresses are named against the kernel ELF's symbol
table; the registers, the kept cause and the names are reported inline, and
everything is kept beside the transcript as `<binary>.cpu.txt`. Each reply is
read to the prompt that ends it, so a slow one is neither cut short nor taken
for the next command's, and the whole interrogation has one deadline, so a
wedged QEMU cannot hang the run. The stack's
return addresses say how each core reached where it stopped — for a fatal
stop, through the report and whatever it was reporting, which the record alone
cannot. That is what separates a machine whose cores are all halted in a
wait-for-interrupt — nothing runnable, so a wake-up was lost — from one still
executing inside an interrupt-masked section. Without it a hang can only be diagnosed by re-running it, which
[§7][test] forbids as a diagnosis. The transcript then ends with a
`tairix-qemu:` line naming where each scripted exchange stopped: the step each
cursor was on and how often that step's marker had appeared. A choreography
that waited on a witness that never came names it in the report itself.

Other subcommands (`build`, `clean`, `coverage`) exist for development and
release flows; they are documented by `cargo xtask --help`.

`cargo xtask clean` reclaims the `target/` directory, which grows into
tens of gigabytes per target because `-Z build-std` rebuilds the whole
standard library for each of the four bare-metal Tier-1 targets. It
delegates to `cargo clean` (honouring `$CARGO_TARGET_DIR`), forwards the
usual cargo selectors (`--release`, `--doc`, `--target <triple>`,
`-p <crate>`) to scope the clean, and reports how much space was freed.

Every build unit — a package at one feature set, profile and target — keeps
its own outputs, so the tens of gigabytes `target/` holds are live: no rule
over the directory names can tell an orphan from a variant another build still
reads. The programs cross-compiled position-independent — the kernel's
embedded ones, each QEMU vertical's guests and the image pipeline's bundles —
build in `target/guest/<configuration>/`, one directory each configuration
shares however many builds ask for it, so the sysroot and the runtime's
closure are compiled once per configuration. `clean` is how the space is
reclaimed.

[agents]: https://github.com/tairix-project/tairix/blob/main/AGENTS.md
[plan]: https://github.com/tairix-project/tairix/blob/main/PLAN.md
[modularity]: ./architecture/modularity.md
[sc]: ./security/supply_chain.md
[fz]: ./security/fuzzing.md
[cite]: https://github.com/tairix-project/tairix/blob/main/AGENTS.md
[test]: https://github.com/tairix-project/tairix/blob/main/AGENTS.md
