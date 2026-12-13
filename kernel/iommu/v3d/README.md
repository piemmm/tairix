# `kernel/iommu/v3d` — the V3D 4.x MMU

The Raspberry Pi 4's GPU reaches memory only through an MMU of its own, inside
its hub window, which its reset turns off. The kernel drives it as a
translation unit whose one master is that GPU (`plans/GPU.md` GP9.4):

- a domain is a flat table of 32-bit entries, one per 4 KiB page, under the
  MMU's address cap — the cap filling a power-of-two table short of a MiB, so
  a cap read either way reaches no entry past it — with a page of its own that
  an access it does not map is sent to, scrubbed before it is freed; the page
  of no domain current is scrubbed at every reset;
- a run aligned to 1 MiB or 64 KiB in both spaces is marked as a superpage or
  big page, each entry still naming its own page;
- the GPU's one stream is translated through one domain at a time, made
  current with the GPU's memory traffic drained through its AXI bridge, the
  MMU's cache and then the TLB, which refills through it, cleaned, and the
  traffic opened again — once per switch from one domain to the next
  (`IntegratedUnit::switch`); none current is a table mapping nothing;
- a map into the current domain, of however many runs, cleans the caches
  once; one whose clean fails, or whose entries cannot be written back, is
  refused and takes back what it wrote;
- a drain, clean or restart that fails stops the GPU's memory traffic alone,
  its register bridge running, until its owner resets it; a drain that never
  completed confirms nothing until a later one does;
- the GPU is held in reset only from take-over until its owner's request
  (`IntegratedUnit::reset_master`), within that reset, and at its owner's
  end — when no driver maps its registers. A reset releases its register
  bridge first, sets the MMU up, then opens its memory bridge; a GPU that
  does not answer, or whose MMU reads back narrower than 32 bits, is held;
- the MMU raises no interrupt, the GPU's line being its driver's: its sticky
  fault state is read at every switch, sync, hold and drain, a write
  violation alone saying which way the access went, eight kept between drains
  and any past them counted lost; a stream the kernel silences stays so, no
  domain made current, until the GPU is next held.

Bound to the master keyed `compatible "brcm,2711-v3d"` (`COMPATIBLE`, the
identity `lib/partids` defines for the port and the driver too), its registers
the page at `0x1000` of the window named `hub`. The register and entry facts
are read from the GPL-2.0+ `v3d` driver; the Pi verifies them with GP9.6's
run.

## Stability tier

**experimental**.

## Tests

Host tests against a register-level model of the MMU, the reset line and the
GPU's accesses, its TLB refilling through its MMU cache and each clean taking
effect only once waited for: the unit contract's conformance suite on its one
stream, switches, resets and holds included; no register touched while the
GPU is held, none repointed while its traffic flows, and no table walked once
freed; a reset refused without a clock or with too narrow an MMU; the cap read
either way, the per-domain fault pages and their scrubbing, superpage and
big-page runs, a carve cleaned once, the clean after a map under live traffic
and one whose wait lost the CPU; one drain per switch; a fault sink silencing
the GPU from inside the drain, the silence kept until a hold, the faults kept
or counted lost; and a drain, a clean, a restart or a write-back that fails
stopping the GPU or refusing the map, each confirming only what it can.
