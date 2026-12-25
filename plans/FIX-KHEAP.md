# FIX-KHEAP — Fragmentation-immune kernel-heap growth

| Item | What it is | Status |
|---|---|---|
| K1 | The heap-free allocator of kernel window space (`kernel/mem::kvslots`) | done |
| K2 | Runs assembled from scattered frames in the remap window (`kvmap`, `kernel/core::kheap`) | done |
| K3 | A request's size owing nothing to `MAX_ORDER`, and O(1) allocate, free and reclaim | done |
| K4 | Growth proven on the metal of every port (`tests/integration/kheap_growth`) | done |
| K5 | The heap handed over by the binary, its size read live | done |
| K6 | The slab tier: a page-sized allocation is one frame | done |
| K7 | A request past a page is whole pages of its own, contiguous where they can be; one drained region kept back; the machine given what boot leaves of the bootstrap arena | done |

Binding under `AGENTS.md`. The kernel heap grows in runs of whole pages, and
a run is one *virtually contiguous* piece. It used to be a single
physically contiguous buddy block, which meant three defects at once:
growth refused a large region on a fragmented pool while gigabytes were
free (load-dependent — green on a quiet developer machine, fatal once the
bootstrap arena fragmented); rounding the request up to a power of two
wasted up to 2× per grow; and the largest serviceable single allocation
was welded to `MAX_ORDER` rather than to installed RAM. The last of those
had been "fixed" by *raising the constant* and pinning it with a
compile-time assertion in `appspawn.rs` — mitigation, not the structural
control.

Read first: `kernel/mem/src/kvmap.rs`, `kernel/mem/src/kvslots.rs`,
`kernel/core/src/kheap.rs`, each port's `paging.rs`
`reserve_kernel_window` / `new_kernel_window`, and `lib/kalloc/src/lib.rs`.
The architecture-level description is `docs/src/architecture/memory.md`
§7u (growth) and §7v (the three tiers).

## What it now guarantees

1. **Contiguous frames where there are any, virtual contiguity always.** A run
   is contiguous frames through the direct map wherever the pool has them: no
   page-table work and no invalidation on either side. One no contiguous block
   holds is assembled from as many `≤ MAX_ORDER` chunks as the pool can offer,
   mapped into one run of a kernel remap window, so growth succeeds whenever
   *total* free frames suffice in **any** physical layout and fails closed only
   on genuine exhaustion.
2. **The exact page count**, rounded to a page — never a power of two
   (`FrameAllocator::alloc_run`). Internal waste is under one page.
3. **Zero global-heap allocation on a draw or a release.** Both run under the
   heap's own non-reentrant lock, so a single allocation there would
   deadlock. A counting-allocator host test pins it.
4. **The page tables are the record** of an assembled run: its release recovers
   each frame by walking them; no side table remembers what was drawn.
5. **Kernel commit.** Growth draws as the kernel (never `alloc_order_user`), so
   it may draw the `RESERVE_DIVISOR` kernel reserve and keeps making
   progress under user memory pressure.
6. **W^X.** Window leaves are `RW`, kernel-only, never executable.
7. **`MAX_ORDER` has one meaning** — the largest physically contiguous draw,
   a hardware-shaped bound. `BUNDLE_FILE_MAX` is an untrusted-input bound
   independent of it, and the compile-time assertion tying them is gone.
8. **O(1) allocate, free, and region reclaim.** Intra-region behaviour is
   *not* separable from growth, and the earlier claim that it was out of
   scope was wrong: the more the heap grew, the more the allocator's own
   per-operation cost rose. `lib/kalloc`'s byte-granular tier is a
   segregated-fit allocator over in-band boundary tags — per-size-class free
   lists entered by bitmap scan, a recorded physical predecessor so
   coalescing reaches each neighbour directly, and a doubly-linked region
   list so a drained region is unlinked without a search. No list is walked
   on any path.
9. **A slab tier under the same façade, so a page-sized allocation is one
   frame.** Requests up to the page granule are served by per-size-class
   slab pages with the free list threaded through the free objects
   themselves — no per-object header, no rounding to a block boundary — so
   the filesystem cache's `PAGE_SIZE` chunk occupies exactly one frame
   instead of spilling a header into a second.
10. **A request past a page is whole pages of its own, given back the moment it
    is freed.** It shares them with nothing, so what a cache of large
    buffers gives up is memory the machine has again. In a region shared with
    small allocations it was not: the transform cache, the launch cache and the
    block cache gave up 32 MB on a 256 MiB guest and 9 MB came back, the rest
    held by the few small blocks scattered over the bootstrap arena and 166
    grown regions. Now 99% of what they give up does. The byte-granular tier
    serves only what is left: the widths between the slab's classes and the
    granule, and alignments past it.
11. **One drained region is kept back**, as the slab keeps a page per class, so
    a cycle at a region's edge draws nothing; it is never larger than the
    ordinary sixteen pages, and is given back before the heap refuses anything.
12. **A small request needs no region's worth of free memory.** Where the
    machine has not sixteen pages left, its region is the fewest that hold it.
13. **The machine has what boot leaves of the bootstrap arena**: 15.6 MB of
    the 16 MiB on that guest.

The superseded design walked one address-sorted hole list on both `alloc`
and `dealloc`, plus the whole region list on *every* `dealloc`. Because a
grown region's header separator forbids coalescing across it, the hole count
could never fall below the region count, and regions accumulate with the
heap — so past the bootstrap arena every allocation in the kernel paid a
cost linear in total growth. It surfaced as the desktop wallpaper gallery
degrading from 0.46 s to 20 s per image while the filesystem driver beneath
measured 370 MB/s flat, and it taxed every unrelated subsystem equally.
`per_operation_node_reach_does_not_grow_with_the_heap` pins the bound, and
`slab_per_operation_node_reach_stays_constant_as_pages_accumulate` pins the
slab's.

## The tiers as built

The architecture-level description is `docs/src/architecture/memory.md` §7v;
what a future change must not undo:

- **One allocator, three tiers, one lock.** The slab lives inside
  `tairix_kalloc::FreeListAllocator` behind the same `GlobalAlloc` façade,
  never a second kernel allocator. `GlobalAlloc`'s bodies route to private
  `alloc_bytes`/`dealloc_bytes` (the byte-granular tier),
  `draw_pages`/`release_pages` (whole pages) or
  `slab_alloc`/`slab_dealloc`, so each draws on another without re-entering the
  lock.
- **Routing is a pure function of `layout`.** `slab_class` and `is_run` read nothing but
  the size and alignment, so both ends of an allocation agree with no side
  table and no header. Routing that consulted whether a supply were
  installed would free a pre-install object down the wrong tier.
- **The granule is one shared compile-time constant.** The open question the
  design stopped at is settled the second way it named: `PAGE_SIZE` /
  `PAGE_SHIFT` now live once in `tairix_abi::memory` — the granule is
  user-visible through `mem_map`, so the ABI is its home — and the three
  ports' `paging.rs`, `kernel/mem::frame`, `lib/rt`'s heap, and `lib/kalloc`
  all import that one definition. Routing therefore needs no runtime state
  and cannot be wrong on an allocation made before some install.
- **Classes** are powers of two, so a class placed at a multiple of its own
  size inside a page-aligned page is aligned to that size and alignment needs
  no padding, no header, and no second mechanism. They run from the smallest
  width that holds a page's descriptor up to a **derived** ceiling
  (`SUB_GRANULE_MAX`), plus the granule class. This is the one place the
  built tier refines the design settled above, which said "up to the
  granule": a sub-granule page spends one slot on its descriptor, so a class
  of width `c` costs `PAGE_SIZE / (PAGE_SIZE / c - 1)` per object — at half
  the granule that is a whole page for a 2 KiB object, double what the byte
  tier charges. The ceiling is therefore the widest class that costs no more
  per object than a byte-tier block of the same width (128 bytes on a 64-bit
  target with 4 KiB pages), which is derived arithmetic and not the picked
  ceiling the design forbade. The granule class is exempt and always present:
  with no descriptor it both undercuts the byte tier and is the one shape
  that fits a frame exactly. Four classes result, so one retained page each
  is a bounded retention.
  `the_slab_never_costs_more_per_object_than_the_byte_tier` pins the rule.
- **A sub-granule page's descriptor** (free-object head, live count, a
  virgin-slot cursor so a fresh page costs no threading walk, and the
  doubly-linked partial-list links) lives in the page's own first object
  slot, so an object finds its page by masking to the granule. The granule
  class has no descriptor and needs none: one object per page.
- **Page supply, and provenance.** `HeapSource` supplies every tier through one
  pair, `alloc_pages`/`free_pages`, and is
  **set-once**, because the pages outstanding belong to the
  source that issued them. After the install a run is contiguous frames drawn
  through `kernel/mem::FramePages` (the kernel commit path) and addressed by
  the direct map, with no `kvslots` slot, which is the point, or an assembled
  one where there are none. Before it, pages are carved
  out of the bootstrap region through the byte tier, and never out of a grown
  region, so the O(1) range test that decides how they go home is total.
  `FramePages` proves the direct map inverts its own translation before
  handing pages out, so a map that could not return them refuses them
  rather than stranding them.
- **Reclaim.** A drained page or region goes back to its supply; one page per
  class and one region are kept as the hysteresis that stops an allocate/free
  cycle at a boundary thrashing the frame allocator. Those are also the
  heap's one reclaim step before it refuses: they are released and the request
  is tried once more before `alloc` returns null.

## The per-request read cost above the driver — measured, and it was not the block layer

Both per-operation costs this plan named as suspects were real and are fixed
(below), but measurement puts neither anywhere near the reported gap. What
the gap actually is: **contention from a desktop-side loop**, tracked as its
own defect in `plans/OPEN-DEFECTS.md`.

The instrument is the load record every bundle emits, which now carries the
bytes its load span moved (`read_bytes`) as well as the span, so `load=` is a
throughput and not a bare duration. Over the `autoload-input-qemu-aarch64`
desktop vertical the delivered rate is not a function of size at all — the
largest bundle is the *fastest* (`desktop.app`, 2.15 MB at 6.2 MB/s) and the
smallest is among the slowest (`seatmgr.app`, 35 KB at 0.15 MB/s). Sorting by
*when* each load ran explains all of it: the desktop's second thread issues a
burst of some 2500 audited `fs_open` + `fs_write` pairs between 7.47 s and
12.65 s, and exactly the two loads that fall inside that window are the slow
ones (`switchboard.app` 1.36 s, `files.app` 2.54 s, both ~0.5 MB/s), while
every load outside it completes in 0.08–0.60 s. The reported ~0.9 MB/s is a
*contended* rate, so the per-byte read path was never the term to attack.

Two per-operation costs were fixed regardless, because both were genuine
work-per-block where the answer cannot change within a request:

- `BlockCache::populate` and `RetainedWrites::record` asked the memory-pressure
  gauge once per **device block**. That reading is the physical frame
  allocator's free-frame count, so a 128-block coalesced read took the global
  frame-allocator lock 257 times per request. `tairix_reclaim::GrowthAllowance`
  is now one reading per request that each entry draws its cost down from —
  and it is the *stricter* bound, because an entry that comes out of room the
  heap already has leaves the free reading where it was, so re-asking could
  admit many multiples of the headroom its first answer covered.
- `SleepLock::release` consulted its wait queue — a spin lock and a `BTreeMap`
  probe — on every release just to learn nobody was waiting, and this lock
  serialises every block-device operation on a shared disk. Contention now
  lives in the lock word (a `CONTENDED` bit a contender publishes before it
  parks), so the uncontended release is one compare-exchange and the queue is
  untouched. Flag and lock bit share one location, so no store/load fence is
  needed. A vanished waiter is now passed over for the next-oldest rather than
  unlocking with the queue still occupied, which would have stranded every
  remaining contender.

**Kernel code runs with the current task's translation root active**, so a
kernel address must resolve identically under every root. Each port
therefore reserves the window by pointing the covering top-level entry of
every root it builds at one **shared sub-hierarchy**: `reserve_kernel_window`
draws that sub-hierarchy and publishes the entries, every root constructor
installs them, and the live boot root is patched in place. Leaves are
installed through `new_kernel_window` — a root that maps *only* the window,
so the remap handle can reach nothing else and its intermediate tables come
from the allocator-backed page-table source rather than a fixed `.bss` pool.

Placement is derived from each port's VA layout, not a byte constant: the
top eighth of the Sv39 root table (64 GiB), the top eighth of aarch64's
`TTBR1_EL1` regime, and the highest free canonical PML4 slot on x86_64
(512 GiB). On aarch64 the window needs no refusal against a discovered
mask at all — it lives in a regime no board resource is mapped into — and
the direct physical map takes the slots below it; on riscv64 the window is
the top eighth and the map (`paging::PHYSMAP_SLOTS`) takes the upper half
below it, both derived from the same figure, so no two of the window, the
map, and the identity extent (`paging::IDENTITY_GIGAPAGES`, the canonical
lower half) can overlap.

**The heap reaches the kernel core as a handover value.** `#[global_allocator]`
can only be declared by the final binary, so every kernel bin hands its
allocator to `boot`, which carries it in `BootInfo` to
`install_frame_heap_source`. It is a required field rather than an installable
option deliberately: the first shape of this seam was a registration call, and
every test kernel omitted it (`plans/OPEN-DEFECTS.md` D69). The same handover
is what makes `KernelMemoryStats::kernel_heap_bytes` a live reading of the
heap's capacity rather than a boot-time constant.

**The re-entrancy trap** is why the bookkeeping is new code rather than a
reuse. `FrameAllocator::alloc_chunks_user` returns `Chunks` (a `SmallVec`) — its order-step-down
*algorithm* is reused inline, never its surface. `AnonWindowMap` keeps its
holes in `BTreeMap`s and would deadlock, so `kvslots::SlotWindow` is its
heap-free counterpart: one address-sorted boundary-tag list covering
everything below a bump cursor, first-fit with splitting, coalescing on
release, retracting the cursor when a freed run reaches it, with its entry
records drawn a frame at a time from the frame allocator. Record storage is
bounded by live-plus-freed runs, never by the window's page count.

**Teardown synchronises before it frees; installation does not synchronise
at all.** `unmap_run` unmaps a batch, issues one system-wide invalidation for
the batch's range, and only then hands the recovered frames back — freeing
first would leave a stale translation aliasing reallocated memory. A batch
that tore down no leaf owes nothing and skips it. `CrossCpuTlbShootdown`
gained a range form for this (per-page on the default, one broadcast barrier
on aarch64, one SBI RFENCE on riscv64, one IPI round-trip on x86_64), so a
large run does not pay one cross-CPU round-trip per 4 KiB leaf, and a run of
contiguous frames pays none.

Installing a leaf is the opposite case and must not be confused with it: a
not-present entry is never cached, so what the walker needs is the table
store *ordered*, not an invalidation. `TlbShootdown::publish_mappings` is
that distinct operation — a store barrier on aarch64, nothing at all on
x86_64, the fence riscv64's ISA requires because it permits caching invalid
entries. Reaching for the range *flush* here instead cost a whole-domain
`tlbi vmalle1is` broadcast per chunk on aarch64, so a fragmented pool's
many-chunk growth wiped every TLB on every core once per chunk — the growth
path's cost then rose with fragmentation, which is exactly what the design
exists to stop.

**Ordering.** `slots` is always locked before the remap map, on both paths;
a release gives the address space back *first* (which accepts only an exact
live run, so a mismatched one frees nothing) and tears down under
the same guard, so a released run cannot be re-handed out while still
mapped.

## Deliberate carve-outs

- **`wasm32` gets no window.** It has no MMU and no direct map, so
  `install_kernel_remap` returns `None` and the heap stays on its bootstrap
  region — the pre-existing, fail-closed behaviour.
- **The host has no page tables, so the metal keeps the other half.**
  `kernel/core::kheap`'s tests root the window in memory the test owns
  (`KernelWindow::from_root`), so they drive the growth source's whole
  contract over a non-allocating page-table double — extents, frame
  accounting, fail-closed paths, the no-allocation proof, and a run of each
  kind written and read back through the very pointer it was handed out as — and they
  run under the undefined-behaviour oracle with every fixture accountable to
  its leak checker. What they cannot exercise is the port's own mapping, so
  the on-the-metal half is `tests/integration/kheap_growth`, one arch-neutral
  exercise the three boot-completed verticals drive after `BootCompleted`:
  take a run contiguous frames hold and one longer than the largest contiguous
  block, check the capacity rose for each, marker-check **every page** of both,
  free them, and repeat. Booting alone proves nothing
  here: a test kernel that publishes no allocator never installs the source
  (`plans/OPEN-DEFECTS.md` D69).
- **The bootstrap arena is sized to boot.** A kernel that installs the source
  reserves `tairix_kalloc::BOOT_HEAP_BYTES` (16 MiB); the frame allocator's
  metadata is carved from RAM rather than drawn from it, and phase `Mem`
  records the arena's peak use before growth (`4006`): 41 KiB on x86_64,
  80 KiB on riscv64 and 654 KiB on a four-core aarch64 `virt`, whose
  secondary-CPU stacks and boot-console grids must come from it
  (`plans/OPEN-DEFECTS.md` D974). What boot leaves of it, all but a 1 MiB
  margin for the frame allocator's own lists, joins the memory map as usable RAM
  before the self-test proves it and the allocator is built. The
  `kernel_arch_boot` verticals boot the
  production pipeline in that arena and check that it was given back. The
  hand-rolled test kernels that
  install no source keep `HEAP_BYTES` (64 MiB).
- **The teardown batch is a batching granule**, not a limit on how much may
  be torn down: a longer run is simply processed in more batches.
