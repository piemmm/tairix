# KSTACK — Kernel stacks sized by measurement, and frames that fit them

| Item | What it is | Status |
|---|---|---|
| KS1 | One kernel-stack size for every build, a whole system run by the gate as it ships, and the program loader and the boot's mounts off the stack | done |
| KS2 | A gate check on every kernel function's frame, over the release kernels the gate builds, with a closed list of today's larger ones that only shrinks | planned |
| KS3 | ARXFS's block buffers off the stack, from a pool each mount holds, so a commit never waits on the heap | planned |
| KS4 | The filesystem service's, the spawn producers', the resource registries', the discovery walks' and the crash report's frames under the bound | planned |
| KS5 | The stack halved for every build, once the deepest measured use and a crash report on top of it fit the half with room | planned |

Binding under `AGENTS.md`. Every thread holds a kernel stack for its life, so
its size is a cost per thread on a machine of thousands, and running off it
stops the machine. The size is therefore what a kernel was measured to need,
and the frames are held down so that it can be small.

## What holds now

- **One size, `KTHREAD_STACK_BYTES`, 64 KiB, in every build.** An optimised
  build's frames are no smaller on the deepest paths, since inlining merges
  them, and a size only the shipped build had would be one no test ran: at
  32 KiB a release kernel could neither load a program nor mount its root.
- **An overrun stops the kernel with a report**: the unmapped guard slot below
  a window stack faults, and a heap stack's canary is checked each time its
  task hands the CPU back (`tests/integration/stack_overrun_vertical`).
- **The gate runs a whole system as it ships**:
  `tairix-test-autoload-input-qemu-aarch64` boots, unlocks its root, logs in
  and uses the desktop over the release build of the kernel, its drivers and
  its programs, beside the per-port boots over the release kernel; and each
  Raspberry Pi image it builds is booted off its own card (`plans/PI.md`).
- **What the kernel parses is viewed or on the heap, not copied down the
  stack**: a `LoadImage` is a view of the bytes it validated, a
  `PartitionTable` is on the heap, a boot volume is boxed as it is opened and
  set up in place, and a step that runs once on the way into a loop that never
  returns is kept out of line, its frame gone before the loop.

*Measured* over every aarch64 vertical and a whole system on each other port, by
marking each stack and reading how far the mark was disturbed, in bytes:

| Port | Build | Deepest | On it |
|---|---|---|---|
| aarch64 | development | 38 240 | the unlock mounting an encrypted root |
| aarch64 | as shipped | 30 856 | the unlock loading the root's databases |
| riscv64 | development | 35 680 | the driver store being served |
| x86_64 | development | 34 720 | the driver store being served |

A disk image mounted from user space reaches 37 520, and loading a program 27 000
to 30 000. A crash report takes at most 12 KiB more of the stack it is raised on
(`tairix_arch_api::fatal::REPORT_STACK_BYTES`), which a host test holds it to
and the emergency stacks of each port are checked to hold.

## KS2 — the frame check

The frames are LLVM's own figures, the `.stack_sizes` section
`-Z emit-stack-sizes` writes, read out of the release kernel the gate already
builds for each port. A function past 2 KiB is refused unless the check's list
names it, by its path without type arguments, with the size it had: growing
past that fails, and one that came under the bound must leave the list, so the
list only shrinks. A frame with no fixed size has no figure and is refused.

2 KiB is the bound Linux builds with. A chain of thirty calls holding a few
such frames fits 32 KiB.

## KS3 — ARXFS

The driver declares a block buffer on the stack at some forty sites
(`[0u8; MAX_BLOCK_LEN]`), up to four of them live under one operation, and
`open_inner` holds the volume itself beside one. They come from a pool the
mount fills when it opens, as many blocks as one operation nests, taken and
wiped through a guard: the write path is where memory is short, so a commit
draws only on what the mount already holds. The crash-replay, corruption and
fuzz suites hold it, and one that refuses the heap throughout a commit shows
the commit never asks.

It comes before the record and inline-data design of
`plans/IMPLEMENT-OUTSTANDING-ARXFS.md`, whose wider block multiplies every
buffer left on the stack.

## KS4 — the rest

By where they are, largest first, each under the bound by viewing instead of
copying, building in place, or splitting off the step that owns the buffer:

- the crash report's list of fields, which is what is left of it;
- the spawn producers and the bundle loader above `LoadImage`;
- `AddressSpaceRegistry`'s revocations and the ordered map's node moves they
  inline;
- the filesystem service's path operations and the walk beneath them;
- the IOMMU, PCI and device-tree discovery walks, which run once at boot.

## KS5 — the size

Halved for every build at once, when the deepest measured use over the whole
matrix, with a crash report on top, leaves a quarter of the half free.
