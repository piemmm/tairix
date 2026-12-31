# Memory subsystem (`kernel/mem`)

Architecture-neutral, host-testable physical and virtual memory
management. Delivered by Stage 2.2 of `PLAN.md`. The architecture
crates (`kernel/arch/*`) supply the only piece this crate
does not implement: the real page-table writer behind the Arch HAL
page-table surface
([`PageTable`](#3-virtual-memory--page-table-operations)).

## Layered design

```text
                ┌──────────────────────────────────────────────┐
                │   sensitive — zero-on-free for credentials   │
                │   (`alloc_sensitive` / `free_sensitive`)     │
                ├──────────────────────────────────────────────┤
                │   slab — fixed-size objects + guard pages    │
                ├──────────────────────────────────────────────┤
                │   vmm — `AddressSpace<P: PageTable>`         │
                ├──────────────────────────────────────────────┤
                │   frame — buddy + bitmap physical allocator  │
                └──────────────────────────────────────────────┘
                          │
                  `BootMemoryMap` from `kernel/arch/*`
```

Every layer above depends only on the layer immediately below it; the
trait that crosses the architecture boundary lives in
[vmm](#3-virtual-memory--page-table-operations).

## 1. Physical frame allocator (`frame`)

Hybrid **buddy + bitmap**:

- A single bitmap covers the usable span, from the lowest to the highest
  usable frame the [`BootMemoryMap`] describes, and is read and written a
  word at a time. `0 = free`, `1 = allocated, reserved, or
  non-existent`. The bitmap is the source of truth for ownership, so
  every double-free or stray-free is detected and reported as
  `AllocError::InvariantViolation`.
- The usable span is cut into **zones**, and in each zone a
  [`tairix_inline::IntrusiveList`](../lib/inline.md) per buddy order holds
  the free blocks of that order, threaded through one link array indexed by
  starting frame. Splits push two half-blocks down
  one order; merges pop a buddy at the same order and push the parent up
  one order — and a merge unlinks its buddy from the *middle* of a list in
  constant time, which is why the lists are intrusive rather than ordered
  sets. Merging consults the bitmap so it never reaches across a reserved
  region. The links are the allocator's own array, so the allocate and
  free paths reach no other allocator and the kernel heap can grow by
  drawing frames from here without re-entering itself.
- The bitmap, links and tags cost about 17 bytes a frame, so they scale with
  RAM. On a port with a direct physical map they are carved from the top of
  the highest usable run the map reaches, frames the allocator never hands
  out (`FrameAllocator::with_dma_reaches_carved`), rather than drawn from a
  bootstrap heap sized before any RAM was discovered.

A **run** of any length up to the largest block (`alloc_run`) is cut off the
start of the smallest free block that holds it and the rest goes straight back
to the lists, so it costs exactly its frames. `free_run` returns one, whole or
in parts, merging it as blocks are; a run that is not all allocated to one
class is refused with nothing changed.

The allocator never panics on OOM: `alloc`, `alloc_order` and `alloc_run`
return `AllocError::OutOfMemory`. The constructor refuses overlapping or
malformed boot maps.

**Zones keep the memory a device that reaches less needs for it.** The
boundaries are the limits of the DMA windows the boot hardware tree
describes, and 4 GiB, each kept only where usable RAM lies both inside the
window below the limit and above it, and each aligned down to the largest
block so no block straddles two zones and buddies merge within one. 4 GiB is a
boundary wherever RAM spans it because a PCI function a bus driver finds after
boot may reach only 32 bits without the boot tree saying so. An ordinary request is served from the highest zone first, and
from a lower one only while that zone keeps its **reserve**: a 256th of the
usable RAM above it, at most a
quarter of the zone. So ordinary allocations on a busy machine fill high
memory before low, and never the last of the low.

**A carve for a device that reaches only part of RAM draws below its
ceiling.** The zone the ceiling falls in is the highest the carve can use, so
its reserve is the carve's own. A ceiling at that zone's end — and every
discovered device reach is a zone boundary — leaves the whole zone eligible,
so `alloc_order_under_user` takes the block from the zone's own lists in
constant time, as an ordinary request falling to the zone would. A ceiling
cutting through a zone instead walks that zone's bitmap downward from the
ceiling a word at a time and takes the highest aligned block below it, so a
device reaching less keeps the memory beneath, because the lists are LIFO and
address-blind; that search costs a step per bitmap word and per free run it
passes. A zone lower still gives a block only while it keeps its own
reserve. The carve fails only when no such block is free (`OutOfMemory`), or
when no usable RAM lies below the ceiling at all (`OutOfRange`), and a
ceiling above every usable frame is an ordinary `alloc_order`. The claimed block is
split out of the one free block enclosing it: population and eager merging
keep every aligned all-free run inside one free block, so a run none encloses
is refused as an invariant violation.

**Every frame is charged to exactly one memory class.** A draw names its
[`MemoryClass`](../abi/sysinfo.md) — `UserAnon`, `UserFile`, `PageTable`,
`Kernel`, `Dma`, `Compressed` — and the allocator keeps a frame count per
class, so `usable_frames == free_frames + Σ class` holds at every instant and
`FrameAllocator::snapshot` reads the whole and its parts under **one** lock
acquisition. That is what makes the reported memory composition a genuine
partition rather than several independently-sampled numbers that need not add
up. Sharing costs nothing: a shared frame is allocated once, so it is charged
once, and an MMIO mapping draws no frame and is charged nothing.

The class is *not* a second per-frame array. Each frame already carries one
bookkeeping byte, whose low nibble holds the free-list order a free block's
head is registered at; the high nibble holds the owning class while the frame
is handed out, and the two never coexist on one frame. So the accounting costs
no extra memory and no extra memory traffic — the byte is already loaded and
stored on every allocate and free — plus one `usize` add inside the lock the
allocator already holds. The class is stamped on *every* frame of an allocated
block rather than on its head alone, because that is the granularity a free
happens at: the kernel window releases a multi-page region one page at a time
as its page tables give the frames back. A free therefore names no class — it
reads the charge back from the frames it is returning, so no caller can
mis-attribute one, and an untagged or mixed-class range is refused as an
invariant violation with nothing mutated.

**Memory is cleared once on its way from one program to the next**
(`kernel/mem::zeroed`). No CPU TAIRiX runs on can map a page its holder may
write but not read, so what one program left in memory must be gone before
another is given it. It is cleared as it is given back, so no secret outlives
its holder, and the allocator keeps one bit a frame saying so: a frame given
back `Zeroed`, which only clearing it makes, reads as zeros; one given back
plain — by the kernel's heap, or as a page table — holds anything, as all RAM
does at boot. A draw for a program, a device or a page table is `Pooled`: the
frames with what is known of them. Its drawer makes them `Zeroed`, which clears only those
that may hold something (`FrameAllocator::zeroed`, a run at a time outside the
allocator's lock, its caller told every 2 MiB so a long draw can give the CPU
up), or writes them whole (`Pooled::filled`): a program's image and its mapped
files are copied straight in, with zeros only past where they end. A draw for
the kernel's own use is a plain frame, cleared for no one. What an untranslated
device could reach is cleared too but goes back plain, because only its
driver's word says that the device will not write it again (§5). Host tests
hold the allocator to what it says: their RAM starts out dirty, and memory said
to read as zeros is read.

**Bootloader handoff.** The arch crates synthesise a
[`BootMemoryMap`] from whatever protocol the platform uses (multiboot2,
PVH, UEFI, DTB, WASM) and hand it to `FrameAllocator::new`. Reserved
regions are merged into the bitmap as "used" so they can never be
handed out; usable regions are rounded *inward* to whole-frame
boundaries, and adjacent ones populate as one run, so the buddies at their
seam merge like any others.

**The zero page is never enrolled**, even when firmware reports it
usable (the PC low-BIOS region starts at physical 0): under a direct map
based at physical zero its translation is the map's own base, and under an
*identity* window it is the null pointer, which no `NonNull`-based consumer
([`FrameTableSource`], the DMA pool, an MMIO window) can represent. The
reservation is unconditional rather than per-port, because a frame the
allocator must never hand out is cheaper to exclude once than to reason
about per consumer. Because a returned block goes to the front of its
list, a frame 0 that a consumer draws, cannot use, and returns would be
re-issued to every later request of its order — wedging allocation
permanently while `free_frames` still reports plenty. It stays marked
reserved, exactly like firmware-reserved RAM, and is excluded from
`usable_frames`.

## 1a. RAM self-test (`ramtest`)

The kernel proves that the installed RAM stores what is written to it before it
keeps anything there. `kernel/mem`'s architecture-neutral [`ramtest`] engine writes
and reads back **usable** RAM of the [`BootMemoryMap`] through the port's direct
[`PhysMap`] (§3b), and a mismatch is a `RamFault` naming the physical address. It
is used in two steps:

- **All of RAM is told apart** in the `Phase::Mem` boot step, before the frame
  allocator exists (`ramtest::prove_apart`, driven by `tairix_kernel_core::memtest`):
  a stamp in the first word of every 2 MiB, read back once the last is written, so
  memory that answers at two addresses — a machine that reports more than it has, or
  an address line broken above 2 MiB — shows one stamp in another's place. It costs a
  word per 2 MiB, and the `TAIRiX <version> <RAM>MiB` line is drawn once it passes.
- **Each 2 MiB section is proven before a frame of it is first handed out**, whatever
  has it proven first (`frame::proof`): a draw proves the sections it takes from, and
  a CPU with nothing to run asks for the next before it waits
  (`FrameAllocator::prove_next`), returning to the scheduler after each. So a boot
  does not wait for the whole of RAM to be read, which on a large machine takes
  minutes, and nothing is ever kept in memory that was not.

A section owed its proof has never had a frame handed out, so every usable frame of it
is free and may be written. An idle CPU takes a whole section out of the free lists
while it proves it, so the pool serves others meanwhile; its frames still count as
free, and a draw that finds no memory while one is out waits for it rather than be
refused. A section only partly usable, and one a draw meets, is proven under the
pool's lock, a tenth of a millisecond on a small machine. What the pool's own metadata
lies in is proven before that is laid. Once nothing is left the totals are recorded
(`4005`), with RAM the direct map does not reach counted as `unreachable_bytes`: left
untested, never called proven.

A fault, however late it is met, ends the machine: the failing MiB is drawn in red
with the address and the mismatch, on the screen whoever had it, and every CPU is
stopped.

It is a **sanity check, not an exhaustive march test** — a draw waits for it — so it
does not touch every byte and does not scrub whole regions. The few cells it does
write are restored to zero, and the allocator takes nothing about RAM it has
never handed out for granted: a frame's first drawer clears it (§1).

For that invariant to hold, everything the kernel keeps reading *after* the
hand-off must be reserved out of the usable window — the flattened device
tree above all. Firmware on both the aarch64 (`virt`/Pi) and riscv64 (`virt`)
boards lands the DTB blob in the RAM window the map would otherwise call
usable, so each boot path reserves its whole frames through the one shared
`reserve_blob_frames` routine (`tairix-kernel::mem_map`). Without it the
self-test would write into the live tree and the later root-storage bind and device
discovery would find it unreadable — the concrete failure this reservation
prevents.

Two passes (after Michael Barr, *"Software-Based Memory Testing"*, 2000) prove a
section:

- an **address-line** test of its first page, which stamps offset 0 and every
  power-of-two offset with its own marker and reads them all back, catching
  an address bit that is stuck or shorted (a write that lands in the wrong
  cell), and
- a sampling **device** test that proves **one word per 4 KiB** holds both a
  `1` and a `0` (writing a marker then its complement and reading each
  back), catching a stuck data bit, row, column, or bank. No two pages' markers
  are alike and all of a section's are written before any is read, so two pages
  that share a cell are caught as well.

The device test deliberately does **not** touch every cell — that is the
`O(all bytes)` write-back-and-verify cost this check exists to avoid.
The faults that occur in practice — a stuck cell, row, column, or bank — span
far more than 4 KiB and are hit by the sample many times over; the coverage
traded away is a lone single-cell fault that falls between two samples, which
is `memtest86`'s job. So the whole test costs
`O(usable_bytes / sample_interval)` cache-line accesses rather than
`O(usable_bytes)`. A draw may wait for it, so its inner loops are the window's
own (`WordWindow`'s operations on a run of cells): one bounds check a run, then
nothing for a cell but the store, the eviction or the load it is there for, and
the time goes to the memory's own round trips.

**Defeating the cache.** Reads and writes go through the *cacheable* direct
map, so a naive write-then-read could be served from the CPU cache and never
reach the DRAM cell under test. Before reading cells back the engine has just
their cache lines written back and dropped (`PhysMap::evict_strided`: `dc civac`
on aarch64, `clflush` on x86_64), so each read
observes what the DRAM actually holds. That is asked apart from the clean a
device needs, which on an I/O-coherent port is rightly nothing. The
cells are evicted 128 at a time under one barrier: a
barrier waits out every write-back before it, so one per sampled page
would serialise a DRAM round trip per page, where a run overlaps them. A port
with no instruction for it — riscv64, whose cache-block extension the port does
not yet use — reads back no more than its caches hold, and the boot record says
so (`read_from`). The engine is fully
host-testable over a window whose cache hides what is written until it is
evicted (healthy RAM, a stuck-low or stuck-high bit, a shorted address line and
memory there twice over are all exercised on the host).

**What it could not reach.** The two totals are recorded as
`KERNEL_RAM_SELF_TEST`, at `Warn` when anything was unreachable, because a kernel
that cannot address some of its own RAM by pointer will fail closed on every
consumer that draws such a frame. Frame zero is left out, exactly as the frame
allocator never enrols it.

**On the console.** The `TAIRiX <version> <RAM>MiB` identity line is drawn as soon
as all of RAM has been told apart, its figure the installed total in **light
green**. It is drawn on *every* boot console — the framebuffer screen and the
serial line alike — so a headless boot shows the same line a graphical one
does; when a port makes the framebuffer its sole console and keeps the UART
for the debug log alone (the aarch64 `VIDEO_ONLY_CONSOLES` case), the line
lands on that one console, i.e. the screen. Userland `init` adds only the
processor line beneath it and never repeats the version or RAM figure. A port with
no direct physical map (the host / `wasm32` environment) cannot reach
physical RAM and skips the test rather than faking a pass.

## 2. Slab allocator with guard pages

`AGENTS.md` §4 mandates guard pages around kernel slabs. The slab's
backing buffer is laid out as

```
[ GUARD | data: object_size × slot_count | GUARD ]
```

with each guard region being exactly one architectural page.

- **On hardware:** the guards are unmapped virtual pages. An overrun
  faults loudly.
- **On the host (`cargo test`):** the guards are filled with `0xCC`
  and validated on every alloc/free and on demand via
  `Slab::check_guards`. A pattern mismatch surfaces as
  `SlabError::GuardViolation` — the same error channel as the
  hardware fault, so callers and tests are written once.

Each slab also zero-fills a slot on free, preventing leftover bytes
from leaking into the next caller. This is a cheap defence-in-depth
measure; for **credentials, keys, and capability tokens** the caller
must use the sensitive-region API below.

Zero-on-free is an *enforced* invariant, not an incidental one
(`AGENTS.md` §3.3, CWE-908/200): because `free` wipes every byte and a
fresh slab starts zeroed, a free slot is always all-zero. `Slab::alloc`
verifies this before reusing a slot and refuses one whose contents are
non-zero with `SlabError::DirtySlot`, so a skipped or corrupted wipe
fails closed rather than leaking the previous occupant's bytes to the
next caller.

## 3. Virtual memory & page-table operations

[`AddressSpace<P: PageTable>`] is the per-process virtual address
space. It owns a page-table object and serialises `map` / `unmap` /
`translate` through it.

The architecture boundary is the Arch HAL page-table surface, not a
`kernel/mem`-local trait: [`PageTable`] is merely the bound alias
`tairix_arch_api::mmu::AddressSpace + tairix_arch_api::tlb::TlbShootdown`,
so `kernel/mem` names only the HAL vocabulary (`AGENTS.md` §2.2,
`plans/WIRING.md` Stage W5b-2). The HAL surface the façade drives:

| Method | Description |
| --- | --- |
| `map_page(vaddr, paddr, flags)` | Install a 4 KiB translation. |
| `unmap(vaddr)` | Tear it down, return the physical page. |
| `translate(vaddr)` | Read-only walk. Returns `Option`, never errors. |
| `root_phys()` | Physical address of the root translation table. |
| `flush_page(vaddr)` | Per-CPU TLB invalidation (no-op on host). |
| `flush_range(vaddr, pages)` | Contiguous-range invalidation; zero pages is a no-op. |
| `publish_mappings(vaddr, pages)` | Make fresh leaves reachable, invalidating nothing where the port caches no absent entry. |

`flush_page` and `flush_range` invalidate only the *calling* CPU unless a port's
architecture makes a broadcast operation cheaper and equally sound (aarch64
uses one inner-shareable all-translation invalidation for a range). Only an
`unmap` flushes. A `map` puts a leaf where there was none, so it publishes it: on
aarch64 a barrier, where a flush is a broadcast every CPU has to answer, once for each
page a program first touches. The
`AddressSpace::map_contiguous` façade validates a complete virtual/physical
extent before editing it, rolls every leaf back on a backend refusal, and then
publishes the range once. Shared-memory windows use this operation per
physically contiguous buddy chunk, so a display frame containing hundreds of
4 KiB pages does not pay hundreds of serial TLB barrier sequences.

The system-wide
counterpart — invalidating a stale translation on every other online CPU
after a shared mapping is torn down — is a sibling Arch HAL slice,
`tairix_arch_api::xtlb::CrossCpuTlbShootdown`, implemented on each port's
`SchedulerArch` handle rather than on the page-table object (see
[the modularity page](./modularity.md) and `plans/WIRING.md` Stage W13).

**Releasing what an unmap cleared** (`kernel/mem::retire`). Clearing a user
page's entry does not end every route to its frame: each CPU the space is
active on may still cache the translation, and the kernel copy path
translates through the process's registry snapshot. A frame released while
either still names it can be written after it has gone to its next owner.
Every path that gives a user frame up — anonymous and file unmaps, a DMA
free, a thread stack's release, compress-out, a map undone part-way, and the
space's teardown — therefore clears the entries (flushing this CPU), shuts
both views, and only then clears the frame and frees it as one that reads as
zeros (§1). What another owner frees, a shared region's pages or a run of them
the page table refused part-way, leaves both views first likewise:

- **The CPUs.** A space's `TlbContext` names the CPUs it is the active root
  of, the generation its translations are at, and an id no other space of
  the boot bears. The dispatcher enters a CPU before choosing the tag the
  root is loaded under (fenced, so an unmap that advances the generation and
  then reads the set either reaches that CPU or that CPU reads the advance)
  and removes it once the park has left the root. A CPU that left may keep
  the space's entries under the tag it gave it (see
  [Address-space tags](#address-space-tags)), so every unmap advances the
  generation, and a CPU discards the tag before it next runs the space if the
  generation moved: only the CPUs running the space now are interrupted, and
  a single-threaded process's unmaps interrupt no other CPU at all. The
  remote half is `CrossCpuTlbShootdown::shootdown_user_range` over that set —
  x86_64 raises the shootdown IPI at those CPUs alone, riscv64 issues one SBI
  RFENCE call per 64-hart window, and aarch64 owes nothing because its local
  flush is already the broadcast `tlbi vaae1is`, which reaches every ASID. A range is invalidated
  page by page only up to a ceiling — 33 pages on x86_64, 512 on aarch64, 64
  on riscv64, tuning values any of which is correct — and whole past it, so the span a batch below
  shoots down costs no invalidation per page of its gaps.
- **The snapshot.** The caller passes the `Retire` view the pages must leave
  (`SnapshotRetire` in `kernel/core`), which drops them under the registry's
  write lock; a copy holds the read lock for its whole length, so none is
  part-way through a released frame. A snapshot that cannot take the removal
  in place is suspended — it resolves nothing — until it is re-frozen.
- **Batching.** `Retiring` holds up to 64 frames per step, so one remote
  shootdown and one snapshot write-lock cover the batch.
- **Compress-out** takes its pages out of both views *before* it reads one,
  so no sibling write can land after the seal; a seal the tier refuses maps
  the page back and restores it to the snapshot. It works a batch of up to
  64 cold pages at a time (`Ramzip::compress_out_batch`): each admitted page
  is unmapped, then one remote shootdown over the batch's span and one
  snapshot write-lock cover them all before any is sealed. Admission counts a
  page of cap and of task share for every page admitted ahead in the batch
  and not yet charged, so a batch admits no more than a page at a time would.
- **Teardown** of a space active on no CPU issues no TLB maintenance at all
  (`AddressSpace::clear_lowest`): a CPU that ran it keeps its entries only
  under a tag it discards before giving the tag to another space, and the
  dead space never runs again.

### Address-space tags

A port tags each TLB entry with the space it belongs to — an aarch64 or
riscv64 ASID, an x86_64 PCID (`tairix_arch_api::AddressTags`) — so a switch
between spaces keeps the outgoing space's entries rather than discarding
them. Each CPU keeps its own table of up to `tairix_arch_api::MAX_USER_TAGS`
(eight) user tags (`tairix_kernel_mem::TagSlots`), tag `0` being the park
root's: a switch into
a space loads it under the tag it holds there, discarding the tag first only
when it was another space's (the one loaded longest ago is reused) or has
gone stale. A tag goes stale when its space's generation advanced past the
one the CPU last caught up with, on a port whose invalidations reach only the
CPUs running the space (riscv64, x86_64), or when the kernel epoch moved, on
a port whose kernel invalidations reach only the tag in use (x86_64's
`invlpg`). A CPU catches up when it discards the tag, and when it invalidates
the space whose root it has loaded: that discard was under the space's own
tag (`SpaceTlb::crediting`), so a process that unmaps keeps its entries on its
own CPU. An invalidation made between entering the space's set and loading
its root, or after the park, earns nothing. The choice is read after the CPU
entered the space's set, and read again once the root is loaded, so an
invalidation that raced the switch and reached the CPU only under the tag it
left is caught there. A CPU that tags nothing discards each root's entries as
it loads it and as it parks. A CPU's tag `0` is owed a discard when it boots:
what ran under it before the table existed is not known.

The façade bridges its own `Page` / `Frame` / `MapFlags` currency to the
HAL's `u64` / `PageFlags` at the boundary. Each arch crate's `paging`
`AddressSpace` implements the HAL traits directly. To keep `kernel/mem`
fully host-testable the crate ships a `HostPageTable` test double behind
`#[cfg(test)]`: an ordered-map-backed implementation of the same HAL
traits that, additionally, enforces W^X (rejects `WRITE | EXEC`
mappings) so the security default is exercised in tests.

`MapFlags` is a small `bitflags`-style set:
`READ | WRITE | EXEC | USER | NO_CACHE`. Architecture code translates
these into native page-table bits during Stage 3.

**Backing a port's page tables with the frame allocator
(`FrameTableSource`).** A port's `AddressSpace` is built from 4 KiB
page-table frames it draws through the Arch HAL `PageTableFrames` seam
(`tairix_arch_api::frames`). The boot/bootstrap source is the static
`PageTablePool` each port ships; the production source is
[`FrameTableSource`], which draws a physical frame from the
`FrameAllocator`, reading as zeros (§1), and hands the port a `TableFrame`
(physical address + `'static` entry view through the direct [`PhysMap`],
§3b). Hardware that walks memory
itself — a DMA translation unit, the GIC's redistributors and ITS — names
less than the CPU, so its tables and blocks are placed draws
(`PageTableFrames::alloc_table_under`, and the ceiling every
`alloc_block` takes), each lying wholly below the ceiling it names, found by
`FrameAllocator::alloc_order_under` as a carve below its ceiling is. A frame
outside the direct map is returned to the allocator and the request fails
closed
(`AGENTS.md` §2.9), never synthesising a pointer. The seam owns the
*recovery* as well: a walk turns a parent entry's output address back
into a table through `PageTableFrames::table_at`, never by
dereferencing the address itself, so the port holds no
physical/virtual relationship of its own and a descriptor naming an
address the source never handed out ends the walk as `NotMapped`
rather than being followed. This keeps the §17.4
one-way edge intact — `kernel/arch/*` names only the HAL trait, never
`kernel/mem` — while a real per-process address space's tables come from
ordinary reclaimable RAM rather than a fixed `.bss` pool
(`plans/WIRING.md` Stage W5b-3). Host tests run the HAL
`frames::conformance` suite over `FrameTableSource` and assert each
table is drawn from the allocator, zeroed, and distinct.

The runtime `spawn` producers are the first production consumers: each
builds a spawned child's page tables over a
boot-cached `FrameTableSource` rather than a fixed `.bss` `PageTablePool`
reserve, so the number of processes that can be spawned scales with
discovered RAM and grows on demand instead of being a hard `const`
ceiling (`AGENTS.md` §24.1; see
[the resource-limits page](./resource-limits.md)). The source is shared
across CPUs, so its direct-map handle is `Sync`.

**Reclaiming a dead process's whole footprint (`plans/APPS.md` I2).**
The seam is symmetric: `PageTableFrames::free_table` is the teardown
half, and a task's exit returns everything it owned. The retained
per-task `LiveSpace` (the object the `mem_map` / `mmio_map` / `dma_alloc`
syscalls mutate) is owned by the task's kernel-thread control block and
dropped when the scheduler reaps the exited task; its `Drop` (1) zeroes,
unmaps and surrenders every live DMA carve to its node's DMA quarantine
(§5, never straight back to the allocator: the device may still master it),
(2) walks every remaining tracked mapping — a page inside the
DMA, device or shared-memory window is only *unmapped* (its frames
belong to a device or to the shared-region registry), while every other
page (image segments, user stack, startup block, anonymous heap) is
unmapped, its frame **zeroed** through the direct map so a dead
process's bytes are never recycled readable, and freed — and (3) hands
the page-table hierarchy itself back post-order (children before
parents, the root last) through the one shared
`tairix_arch_api::frames::reclaim_hierarchy` walk each port's
`reclaim_table_frames` drives, so every stage-1 table frame returns to
the `FrameTableSource` for reuse. Teardown is SMP-safe by an invariant
the dispatcher maintains: after every switch-back from a user task the
CPU re-parks its translation on the permanent boot root under tag `0`
(published set-once at boot; the port's `park_kernel_root`), so a user root
is active on a CPU only while its task runs there and a dead root can never
be freed under a live walk (the port's reclaim additionally re-parks
defensively if the calling CPU still holds the dying root, and retires
the frames unreclaimed rather than dismantling an active translation —
fail closed). Host tests pin the whole discipline: the `LiveSpace` drop
test and the `spawn_image` spawn/exit-cycle test assert
`free_frames` returns exactly to its pre-spawn value (registry-owned
shared frames excluded), and the aarch64/riscv64 paging tests assert the
walk returns every drawn table exactly once, root last, leaves never.

## 3a. User-memory copy (`uaccess`)

A syscall handler is handed a raw user pointer (`ptr`, `len`) and must
move bytes to or from that buffer without ever trusting it — the
`copy_from_user` / `copy_to_user` boundary (`AGENTS.md` §5.4,
`tests/SECURITY.md` §5). The [`uaccess`] module is the
architecture-neutral half of that boundary: [`copy_in`] reads from the
caller's address space into a kernel slice, [`copy_out`] writes a kernel
slice into it. Both take the address space as a `&dyn UserAddressSpace`
(the read-only `translate` view, §3b) and compose the two layers above —
that one `translate` operation and the `PhysMap` direct map — so the
copy path walks any task's page-table backend behind a single
non-generic call site, with one validated traversal and never a second
pointer-walk implementation (`AGENTS.md` §2.2).

The copy walks the user range **one page at a time** (user memory is
contiguous in the virtual address space but its frames need not be
contiguous in physical RAM): for each `[page_start, page_start +
PAGE_SIZE)` window the range touches it `translate`s the page to its
`(Frame, MapFlags)`, turns the in-page physical span into a CPU pointer
through the `PhysMap`, and moves only the bytes of the caller's buffer
that fall inside that page. The first page may begin at a non-zero
offset and the last may end before the page boundary.

Every page is checked, fail-closed, before a byte moves:

| Reason | `UaccessError` |
| --- | --- |
| Null base on a non-empty copy | `Null` |
| `ptr + len` overflows the address space | `LengthOverflow` |
| A page in range is unmapped | `NotMapped` (with the page, the range's end and the direction) |
| A page in range is not user-accessible (kernel-pointer confusion) | `NotUser` |
| `copy_in` page lacks `READ` | `NotReadable` |
| `copy_out` page lacks `WRITE` (read-only / executable — the §19.2 W^X guard) | `NotWritable` |
| A page in range is mapped uncached, device, or write-combined: the copy's cacheable alias would lose coherence with the device | `NotCacheable` |
| Backing frame outside the direct map | `PhysUnmapped` |
| A hardware fault interrupted the byte move (window fix-up) | `Faulted` |

A page missing `USER` is rejected **before** a missing data permission,
so a kernel-pointer-confusion attempt is never downgraded to a mere "not
readable". A zero-length copy touches no memory and succeeds for any
base. The two entry points carry one encapsulated `unsafe` block each
(the in-page span move), with a `// SAFETY:` rationale and full
host-test coverage (`AGENTS.md` §2.10): cross-page, mid-page-offset,
round-trip, and every fail-closed branch are exercised with
`HostPageTable` + `SimPhysMap`.

**The byte move itself runs under the architecture port's hardware
fault window** (`tairix_arch_api::uaccess`, the `copy_from_user`
page-fault fix-up of `tests/SECURITY.md` §5). Each MMU port publishes a
fault-windowed span-copy routine into an Arch HAL slot at its
trap-vector install chokepoint (riscv64 `trap::install_trap_vector`,
aarch64 `exceptions::init_vectors`, x86_64 the production boot beside
its dedicated `#PF`-entry install). Publication is unconditional and
infallible: an image holds exactly one such routine (the sole installer
is the port compiled into it), and aarch64 arms the window per CPU, so
every secondary republishes the identical pointer. A set-once slot would
have to judge whether an occupant *is* the routine offered, which no
sound test can answer — two coercions of one `fn` item need not share an
address, so it would refuse the right routine while staying blind to a
wrong one (`plans/OPEN-DEFECTS.md` D120). The copy's
loads/stores sit inside
an exported `[window_begin, window_end)` instruction range, and the
port's trap handler, on a **kernel-mode** data fault whose saved PC lies
inside that range, rewrites the frame's saved PC (`sepc` / the frame
ELR slot / the interrupt frame `RIP`) to the window's fix-up — which
returns "faulted" to the caller, surfaced as `UaccessError::Faulted`
and collapsed onto the same `BadAddress` every other copy fault maps
to. The validated walk makes an in-window fault unreachable under
correct operation; the window is the backstop for a violated proof (a
kernel defect, a corrupted table), turning it into a failed syscall
instead of a halted machine. With no routine installed (the host test
build, `wasm32` — no synchronous-fault source) the seam is a plain
copy. The copy shape is per-port: `rep movsb` on x86_64, a 16-byte
`ldp`/`stp` loop on aarch64, and an alignment-safe doubleword loop on
riscv64 (a misaligned `ld`/`sd` may trap on real silicon, so the window
only ever absorbs page faults). Three QEMU verticals
(`tests/integration/uaccess_fault_qemu_{riscv64,aarch64,x86_64}`, the
shells of `tests/integration/uaccess_vertical`) take, over the production
boot that armed the copy, real in-window faults on both the read and write
side through the one shared `tairix_arch_api::uaccess::conformance` checks
and PASS only when each surfaces as an error with the CPU still running.

This module is the foundational primitive of the staged user-memory
work: the per-task address-space registry, the syscall wiring of
`ipc_send` / `ipc_recv` / `cap_delegate` / `random_get`, and the
per-architecture page-fault fix-up above all build on it (see
`PLAN.md`).

[`uaccess`]: ../../tairix_kernel_mem/uaccess/index.html
[`copy_in`]: ../../tairix_kernel_mem/uaccess/fn.copy_in.html
[`copy_out`]: ../../tairix_kernel_mem/uaccess/fn.copy_out.html

## 3b. Per-task address-space registry

`copy_in` / `copy_out` take a `&dyn UserAddressSpace` (so the call site
names no concrete page-table backend), but a syscall handler only knows
the caller's `TaskId`. The bridge is the **address-space
registry** (`kernel/core`, `aspace` module): a hash map from each
process to the pair the copy walk consumes (address space, `PhysMap`),
which the syscall path reads to resolve the caller. Every record the
registry keeps is inserted fallibly: one the heap cannot hold is refused
as `OutOfMemory` and leaves the registry as it was. It is
composed into `KernelState` next to the capability and IPC registries,
wrapped in the same reader-preferring `RwLock`, so the hot path takes
only a shared lock (`AGENTS.md` §2.1).

`AddressSpace<P>` is generic over its page-table backend `P`, so the
kernel cannot key one map on a single concrete `AddressSpace<P>` —
different tasks may run on different architecture page tables. The
registry therefore stores each entry behind [`UserAddressSpace`], an
object-safe, **read-only** view that exposes only `translate` (a blanket
impl forwards it to `AddressSpace::translate`, so there is one
translation definition, not two — `AGENTS.md` §2.2). Exposing only
`translate` keeps the copy path from ever mutating a caller's mappings;
map / unmap stay behind `AddressSpace`'s own accounted API (`AGENTS.md`
§2.4). The physical map is erased the same way the rest of the kernel
already erases it (`&dyn PhysMap`), so the registry is one concrete,
non-generic type.

Lifecycle is fail-closed: an entry is registered when a task's image is
mapped and withdrawn when it exits. Registering an id that is already
present is **refused** (`AspaceError::AlreadyPresent`) rather than
silently replacing a live mapping, one the heap has no room for is refused
(`AspaceError::OutOfMemory`), withdrawal is idempotent, and
resolving an unknown id yields `None`. The registry is a pure data
structure with no audit sink of its own — the spawner and the `exit`
handler that drive the lifecycle own the security-relevant logging,
exactly as the syscall dispatcher (not the IPC `PortRegistry`) audits
endpoint lookups.

The registry is reached from a syscall handler through
`KernelSyscallHandlers::with_caller_aspace(caller, f)` (increment C of
the staged copy path): it is threaded into the
`KernelDispatchHook` / `KernelSyscallHandlers` borrows next to `caps`
and `ipc`, takes a read guard, resolves `caller.task_id`, and runs `f`
with the borrowed `(&dyn UserAddressSpace, &dyn PhysMap)` pair — the
guard living exactly as long as the borrowed references — failing
closed to `None` when the caller has no registered space. Keeping the
accessor in `kernel/core` is deliberate: the decoupled dispatcher
(`kernel/syscall`) reaches user memory without ever depending on
`kernel/mem` (`AGENTS.md` §17.4). The handler-side copies that consume
it (`ipc_send` / `ipc_recv` / `cap_delegate` / `random_get` through
`copy_in` / `copy_out`) are increment D, now **fully landed** (D.1–D.4;
`random_get` draws from the `tairix_rng::OutputReserve` composed into
`KernelState` and copies it out, see `PLAN.md`). Because the
copy entry points already accept `&dyn UserAddressSpace`, the pair that
`with_caller_aspace` yields drives them directly, with no concrete
`AddressSpace<P>` re-erasure at the boundary.

[`UserAddressSpace`]: ../../tairix_kernel_mem/vmm/trait.UserAddressSpace.html

## 4. Sensitive-region API

`alloc_sensitive(len) -> Result<SensitiveBuffer, AllocError>` hands
back a fixed-size byte buffer that **zeroes itself on drop**, using
the audited [`zeroize`](https://crates.io/crates/zeroize) crate (no
hand-rolled crypto per `AGENTS.md` §6). `free_sensitive(buf)` is a
named drop equivalent provided for documentation symmetry.
`SensitiveBuffer::copy_from_slice(src)` is the same buffer holding a copy of
existing bytes — the one place a borrowed slice becomes an owned sensitive
region, used by every kernel IPC payload
([IPC payload confidentiality](./ipc.md#payload-confidentiality)).
`SensitiveRoom::with_capacity(n)` reserves `n` bytes written in place — a
call's room, which holds its request and then its answer. Only the bytes
written are initialised: a fill touches them, `wipe_to(len)` clears the first
`len` of them before the room holds the next secret, and its drop wipes up to
the high-water mark, so a room costs writes in proportion to what it carried,
never to its capacity.

Both constructors accept a zero length, yielding an empty buffer that
allocates nothing. A caller whose length is *data* — an IPC payload, a read
of unknown size — would otherwise have to special-case empty, and that
special case is where a missed wipe hides; a caller that genuinely requires
a non-empty region rejects zero itself with its own diagnostic, as
`SharedMemory::create` does.

`SensitiveBuffer` is fixed-size (`Box<[u8]>`, not `Vec<u8>`) to avoid
silent reallocations that would leak a secret into the old
allocation, and the copy constructor reserves exactly `src.len()` for the
same reason; a `SensitiveRoom` reserves its storage whole and never moves it.
Their `Debug` impls deliberately redact the contents, and neither is `Clone`,
`PartialEq`, or `Eq` — a secret is read, never duplicated implicitly or
compared with `==`.

`AllocError::as_errno()` is the one mapping from an allocation failure to
the stable `Errno` a syscall returns, so two subsystems cannot report
different error classes for the same exhaustion.

## 5. DMA buffers

User-space drivers (`drivers/storage/virtio_blk`, `drivers/network/virtio_net`,
future NVMe / GPU bus-master devices) need page-aligned, contiguous-by-physical
buffers that a device can address directly. The
[`DmaPool<P>`][DmaPool] ships that facility,
composing the layers above:

- **Physical contiguity** — frames are taken from the buddy allocator at a
  single buddy order; the buffer is therefore physically contiguous up to
  `MAX_ORDER` pages.
- **Per-process virtual window** — the pool owns a slice of one process's
  `AddressSpace<P>`. Each allocation maps `data_pages` consecutive pages
  with `READ | WRITE | USER`; no `EXEC`, no global sharing.
- **Guard pages** — every allocation is bracketed by one *unmapped* virtual
  page on each side, so an overrun faults on the MMU rather than reaching a
  neighbouring allocation.
- **CPU access via the direct map** — the bytes the driver reads/writes are
  the buffer's *physical frames*, reached through the kernel direct physical
  map (`PhysMap`): `bytes` / `bytes_mut` / `slot_base` translate the buffer's
  `phys` into a pointer. The CPU therefore sees exactly the frames the device
  DMAs to — there is no disconnected copy. Production wires the port's own
  direct map — a window at `PHYSMAP_VMA_BASE` outside the port's user
  region, sized from the discovered RAM, on all three (`aarch64`'s lies in
  its `TTBR1_EL1` regime); host
  tests wire a `SimPhysMap` standing in for physical RAM.
- **Zero-on-free** — every byte of the data region is cleared before the
  frames return to the buddy allocator, so a forensic read of free physical
  memory cannot recover the credentials, keys, or capability tokens the buffer
  once held (`AGENTS.md` §4). What a translation unit confirmed its device lost
  goes back known to read as zeros (§1). What an untranslated device may yet
  reach goes back as holding anything, so what it writes late is cleared before
  anyone is given it, and is cleaned to memory for a device that does not snoop,
  so the device fetches zeros.
- **Cleaned as it is drawn** — a carve's zeros may lie in a CPU's cache, where
  a device that does not snoop never sees them and whence they would be written
  back over what it wrote since, so a carve for such a device is cleaned to
  memory before it is mapped, whether or not it had to be cleared for it. One
  for a device that snoops is not: it sees the zeros where they lie.
- **Bounded failure** — `alloc` / `free` return `Result<_, DmaError>`. No
  panic on resource exhaustion, no `expect` on hot paths, no `unsafe` leaks
  across the crate boundary. Allocation requests larger than `MAX_ORDER`
  return `DmaError::SizeUnsupported`; exhaustion of either the virtual
  window or the frame allocator returns `DmaError::Alloc(OutOfMemory)`.

```text
[ guard | data_0 | data_1 | … | data_{n-1} | guard ]
   |       └────────── mapped (R/W/U) ──────────┘   |
   └──────────────── unmapped (fault) ──────────────┘
```

The data frames are reached by the CPU through the direct physical map
(`phys`), keyed on each buffer's `phys` address, so the driver's view
and the device's view are the same memory.

The pool itself is **capability-agnostic**: it does not consult the calling
task's capability set. The capability gate is the companion module
`kernel/sec::dma`, whose `alloc_dma` / `free_dma` entry points verify
[`CapabilityId::MEM_DMA`][CapabilityId::MEM_DMA]
before dispatching to the pool, and emit
[`AuditEvent::DmaAllocated`] / [`AuditEvent::DmaAllocDenied`] records on
every decision (IDs 1030 / 1031, see [Security audit catalogue](./security.md)).
An in-kernel driver host reports a refusal to its driver through
`DmaGateError::as_driver_error`:

| Gate error | `DriverError` |
| --- | --- |
| `CapabilityMissing` | `PermissionDenied` |
| `Pool(Alloc(OutOfMemory))` | `OutOfMemory` |
| `Pool(ZeroSize)` / `Pool(Alloc(ZeroSize))` | `BufferTooSmall` |
| `Pool(SizeUnsupported)` / `Pool(Alloc(SizeUnsupported))` | `LengthOutOfRange` |
| Any other pool failure | `OutOfRange` |

[`AuditEvent::DmaAllocated`]: ../../tairix_kernel_sec/enum.AuditEvent.html#variant.DmaAllocated
[`AuditEvent::DmaAllocDenied`]: ../../tairix_kernel_sec/enum.AuditEvent.html#variant.DmaAllocDenied
[DmaPool]: ../../tairix_kernel_mem/dma/struct.DmaPool.html
[DmaWindowMap]: ../../tairix_kernel_mem/dma/struct.DmaWindowMap.html
[CapabilityId::MEM_DMA]: ../../tairix_abi/capability/struct.CapabilityId.html#associatedconstant.MEM_DMA

The guarded carve itself lives in the borrowed-space
[`DmaWindowMap`][DmaWindowMap] (its virtual-window base, slot bitmap, and
live-allocation records); [`DmaPool`][DmaPool] is the thin owning adapter
over a space it owns outright, exactly as `MmioMap` wraps `MmioWindowMap`
(§5.2) — there is one carve definition (`AGENTS.md` §2.2). The retained
per-task live address space (`LiveSpace`, §7e, the `dma_alloc` syscall
path) drives the *same* `DmaWindowMap` against the
space it owns and lends, adding an `addr_limit` bound (the granted device
DMA constraint, §18.3, narrowed to the reach the driver states for its
device): the block is carved below it
(`FrameAllocator::alloc_order_under_user`, §1), and a limit no free block
satisfies refuses the carve with the allocator's own error. A device a
translation unit confines is handed its pages instead, wherever frames are
free: `FrameAllocator::alloc_chunks_user` draws them as the largest free
blocks first, no block larger than the one before, and the unit maps them end
to end below the limit in the device's domain
([DMA translation](../security/iommu.md)), so a translated carve is bounded
by RAM and the window rather than by `MAX_ORDER`. Both draws are a process's,
so neither may take the kernel reserve or a committed page's frame: the
contiguous one is refused under the allocator's lock, and the chunked one is
admitted as a commitment that each block then draws down as it is taken, so
a concurrent commit counts the request once.

**A region several processes map can be DMA memory too.** `shm_create_dma`
carves one contiguous, power-of-two block below a `Dma` grant's limit through
the same `alloc_order_under_user`, the region holding only the request's pages
of it, so a consumer bounding its map by what it asked for maps the region and
the rest of the block is mapped nowhere — or, translated, the region's pages through
the same `alloc_chunks_user`, mapped end to end — once the creator's window is
seen to have room for it, clears what of it is not known to read as zeros (§1),
cleans it to memory for a device that does not snoop — drawing none for one where
the port cannot — and records
it in the shared-region registry (`kernel/core::sharedreg`) like any other
region — except that every mapping of it, the creator's and each grantee's,
is as its device snoops (`SharedMemory::dma`): ordinary memory for one that
does (`SharedMemory::DmaSnooped`); and for one that does not, as its driver asked,
`DMA_COHERENT` (`SharedMemory::DmaCoherent`), so no mapping can hold a line the
device never sees, or ordinary memory whose bytes each side settles
(`SharedMemory::DmaSettled`, `shm_sync`). All are
marked `MapFlags::DMA`. The region reserves room in the creator's node
quarantine at creation, and returns it when freed. The creator's own unmap is its word
that its device is done with the region, exactly as `dma_free` is for a
carve, so a driver keeps its mapping while its device may master the
region. Should the creator end — however it ends — still mapping it, the
region is orphaned: the last unmap anywhere scrubs its frames and hands them
to that quarantine rather than to the allocator, because the device the
driver programmed may still be mastering them. The registry files what each
running process carved and parts it from them as it ends, so a later process given
the same number is never taken for the device's driver. A region outlives its
creator's own mapping while anyone else holds it, and `shm_lives` tells the creator
when nobody does. The syscall contract is in [the syscall reference](syscalls.md);
the design is `plans/SOUND.md` SND5b.

**A region a process made can be lent to a driver's device.** The other way
about, `dma_region_map` maps a region the driver was delegated, on terms that let a
device have it (`ShareTerms`), into its translated device, beside every mapping the region has and into none of the
driver's own (`sharedreg::map_device`). The registry counts the device as it
counts a process: the frames are freed when the last of both has let go, a
device having let go once its unit confirms it. The region's mappings stay as
they were made, cached, so one lent to a device that snoops no cache is cleaned
through the direct map before the device is given it — refused where the port's
map can clean nothing (`PhysMap::cleans_caches`) — and each side sees what the
other wrote once `shm_sync` has cleaned and dropped those lines, then or after
the device is gone. A region carved for DMA was cleaned as it was made, and one
mapped `DMA_COHERENT` is settled by nobody.

One lock guards the registry, and what each process has there, a driver by its
clients' asking, is found by where it lies and by which region it is, never by a
walk past the rest. A region's block list is shared, so a call reads as much of
it as it needs once the lock is free.

**A dead driver's DMA memory is quarantined, not freed.** A driver can end
with its device still mastering a carve — a crash, a kill, an exit that
skipped the reset — and a frame returned to the allocator then could be
written by that device after another process owns it. So each carve names a
[`DmaCustodian`][DmaCustodian] — the driver's hardware-tree node, its
admission generation, and the custody (`kernel/core::dmaquarantine`) the
kernel keeps per node — and the space keeps its first carve's custodian for
its life. Every carve reserves room in that custody for its own surrender, so
when the space drops, [`DmaWindowMap::surrender_into`][DmaWindowMap] unmaps
each block, zeroes it, in memory too for a device that does not snoop, and hands
the frames over without allocating; a `dma_free` returns the reservation, even one
that fails part-way, since its block can no longer be surrendered. The custody
holds the frames until a later driver for the node declares its device reset
(`dma_quiesced`): only blocks of an earlier generation than the declaring
driver's are freed, and a block that arrives after its node was already
released at a higher generation is freed on arrival. A surprise hot-removal
retires the node for good, freeing everything held for it now and on arrival;
an orderly removal proves nothing about a device that may still run, so what
its drivers left stays held until a reset by a driver of that node frees it.

**A translated node needs no quarantine.** When a DMA translation unit
confines the node ([DMA translation](../security/iommu.md)), the custodian
also names the kernel's translation, which maps each carve into the driver
instance's domain at an IOVA the device is handed instead of the frame's
address, and takes the device's reach away before a frame is freed. The
driver's end revokes the whole domain with one confirmed invalidation, so
every carve frees at once; the translation is also the custody, and keeps for
good only a block whose unmap the unit could not confirm.

Three facts the kernel enforces make those proofs sound. A node has at most
one driver whose threads may still run — the address-space registry refuses a
second admission (`AdmitError::NodeBusy`) and frees the node once its driver's
last thread is down, before the exit can be observed — so a reset by the live
one postdates every transfer an earlier one programmed. A node id is never
reissued within a boot: the hardware-tree store is seeded once with the boot
discovery ids, issues every later id from a high-water mark, and refuses a
publish once they are spent, so a reset or a removal speaks only for the
device the memory was handed to. And no carve is taken for a node the tree
has dropped: both kinds of removal are reported to the quarantine, which
refuses the node from then on, and it opens a record only for a node the tree
still holds, checked under the lock that report takes (`DmaError::DeviceGone`),
so a carve between a removal and its report is one made just before it. A
node's record lives while the node is in the tree, so a driver cycling one
buffer never rebuilds it, and goes once the node has left and nothing is held
or reserved for it.

What keeps a driver of a removed node from holding its authority is
admission itself: it claims the node, mints the node's grants, then checks the
live tree and refuses the whole admission (`DeviceOffline`) if the node has
gone, and a removal landing after that check finds the grants and revokes
them. Such a driver can therefore carve nothing and publish no child. A block
no reservation stands behind keeps its frames allocated for good. The syscall contract and
the audit records are in [the syscall reference](syscalls.md); the design is
`plans/OPEN-DEFECTS.md` D167 and D225.

[DmaCustodian]: ../../tairix_kernel_mem/dma/struct.DmaCustodian.html

### 5.1 Slab hand-off to user-space drivers

The user-space virtio driver crates carry an owned
`DmaSlab { phys, ptr: NonNull<u8>, len, pool_id, slot, /* erased
free shim */ }` rather than borrowing the pool on every accessor
(Stage 4.D Item 0a). The pool exposes a single companion accessor,
`slot_base`, which takes a `&DmaBuffer` and returns
`Result<NonNull<u8>, DmaError>`, handing out the base pointer of the
buffer's data slots. The disjointness witness is the pool's slot
bitmap (one slot ↔ one
allocation); the slab carries `(pool_id, slot, len)` so its drop
can invoke a type-erased free shim that returns the slot to the
pool. See [Virtio transport — DMA ownership model](../drivers/virtio.md#dma-ownership-model)
for the consumer-side view. The kernel-side wiring of a
`KernelVirtioHost` that builds slabs from `alloc_dma` is the
subject of Stage 4.D Item 0.

### 5.2 MMIO register-window mapper

Device drivers also need their *register block* mapped — a PCI memory
BAR or a virtio-MMIO transport slot. The guarded-mapping mechanism is
`kernel/mem::mmio::MmioWindowMap`: the per-task bookkeeping (a bounded
virtual window, one record per mapped run of slots — the gaps between runs
are the free slots — and the per-region guard/data accounting) that maps a
device window into a **borrowed** `&mut AddressSpace<P>`.
Unlike [`DmaPool`][DmaPool] it allocates **no** frames — the physical
address is fixed by the hardware, so it maps the *device's own* frames —
a register block with caching disabled (`MapFlags::NO_CACHE`) — never
executable (W^X,
`AGENTS.md` §19.2), and the same unmapped guard-page bracketing the DMA
pool uses; a part-way page-table failure unwinds every page it added
(all-or-nothing, `AGENTS.md` §2.9), and a run whose record the heap cannot
hold is refused as `MmioError::OutOfMemory` before any page is mapped.
`MmioWindowMap::map_into(space,
phys_base, len)` returns an `MmioRegion`; `region_base(region, phys)`
resolves the region's device physical base through the direct physical
map (`PhysMap`) into a base pointer. It is the device-window analogue of
[`map_anonymous`](#7c-anonymous-user-memory-mem_map--mem_unmap):
an architecture-neutral mechanism over a borrowed live address space,
shared without duplication (`AGENTS.md` §2.2) by two consumers — the
owning adapter `MmioMap`, which bundles `MmioWindowMap` with an
`AddressSpace<P>` it owns so the kernel-side mapper (`KernelMmioMapper`,
in `kernel/virtio`) turns an `MmioRegion` into an
[ABI `RegisterWindow`](../drivers/bus.md#register-window-hand-off) for
the in-kernel driver host, and the `mmio_map` syscall facility (`plans/PI.md`
P10 chunk 5d-0), which maps a granted device window into the caller's
*own running* address space (§7e). A window lives only as long as its grant:
when the device's node leaves the tree, `MmioWindowMap::retain` unmaps every
window no remaining grant covers from the holder's space, and the kernel shoots
each one down on every CPU before the removal returns. A driver gives one back
itself with `mmio_unmap` (`MmioWindowMap::unmap_at`, the same shootdown), which
is how a device's memory region larger than the window is used a part at a
time. Registers are mapped caching disabled; a scan-out surface,
write-combining or write-back as its grant says; and a part of a device's
memory region with the caching its device states for that part.

The mapper is **capability-agnostic**; the gate is
`kernel/sec::mmio`, whose `map_mmio` / `unmap_mmio` verify
[`CapabilityId::MMIO_MAP`][CapabilityId::MMIO_MAP] and emit
`MmioMapped` / `MmioMapDenied` audit records (IDs 1040 / 1041, see
[Security audit catalogue](./security.md)). `MmioGateError::as_errno`
maps refusals to `Errno` exactly as the DMA gate does.

[CapabilityId::MMIO_MAP]: ../../tairix_abi/capability/struct.CapabilityId.html#associatedconstant.MMIO_MAP

## 6. Result-returning OOM contract

Every fallible operation in this crate returns
`Result<_, AllocError>`. No path panics on out-of-memory
(`AGENTS.md` §4). The error variants:

| Variant | Meaning |
| --- | --- |
| `OutOfMemory` | No free block of the requested size. |
| `SizeUnsupported` | Request exceeds the allocator's capacity / `MAX_ORDER`. |
| `ZeroSize` | Zero-byte / zero-slot requests are rejected. |
| `OutOfRange` | Frame / address outside the allocator's window. |
| `MetadataAllocFailed` | Allocator could not bootstrap itself. |
| `InvariantViolation` | Double-free, free of a reserved frame, malformed boot map. |

## 7. Unsafe & pointer arithmetic discipline

Per `AGENTS.md` §4, raw pointer arithmetic is confined to the
crate-private `ptr` module's bounds-checked helpers (`offset_within`,
`slice_within`). Every other module routes pointer math through them. Every `unsafe` block carries a `// SAFETY:`
rationale per `AGENTS.md` §2.10, encapsulated behind a safe public
API; no `unsafe` leaks across crate boundaries.

## 7a. Platform memory-map sources

The `BootMemoryMap` is *fed* by the architecture port, not constructed
by `kernel/mem`. On x86_64 (Stage 3a (a)) the discovery surface lives
in `kernel/arch/x86_64`:

- `multiboot2` parses the BIOS-derived memory-map tag (Multiboot2
  type 6) and the EFI memory-map tag (type 17) a loader started from
  UEFI firmware hands in; `pvh` parses the E820-style `hvm_start_info` memory-map table a
  QEMU PVH direct boot hands in. All three parsers are zero-copy and
  `no_alloc`.
- `bootmemory` bridges those typed entries into
  `MemoryRegionDescriptor`s with a `RegionKind` mirror that is locked
  to `tairix_kernel_mem::RegionKind` by a host-side dev-dep
  round-trip test (`AGENTS.md` §2.2 — no duplication).

The kernel binary (which links against `kernel/mem`) is responsible
for draining the descriptor stream into a `BootMemoryMap` via
`BootMemoryMap::push`. This split keeps `kernel/arch/x86_64` free of
`alloc` so it can be linked into the freestanding Stage-2 QEMU test
binaries that do not yet provide a `#[global_allocator]`.

## 7b. Encrypted swap (`swap`)

When a pager writes a page of anonymous, stack, or capability-bearing
memory out to a backing store, that page leaves RAM — and the
zero-on-free guarantees of [§4](#4-sensitive-region-api) and
[§5](#5-dma-buffers) would be void if the bytes could be read back off
an unencrypted swap device. The `swap` module closes that gap: every
page is sealed with `lib/crypto`'s ChaCha20-Poly1305 AEAD before it
reaches the device (`AGENTS.md` §4).

**Fail-closed by construction.** `AGENTS.md` §4 requires that the kernel
"refuses to activate a swap device that is not wrapped by the
encrypted-swap layer". TAIRiX enforces this in the type system rather
than with a runtime flag: a [`SwapBackend`] (the raw, slot-addressed
device) exposes only opaque [`SWAP_RECORD_LEN`]-byte records and makes
no cryptographic decision, and the **only** way to read or write a page
through it is [`EncryptedSwap`], whose sole constructor
[`EncryptedSwap::activate`] takes a [`SealKey`]. There is no plaintext
code path to fall back to, so plaintext swap is unrepresentable
(`AGENTS.md` §2.11).

**Shared sealing primitives (`seal`).** The ephemeral per-boot key
([`SealKey`]), the injected platform-RNG seam ([`EntropySource`]), and
the never-repeating nonce sequence ([`NonceSequence`]) have exactly one
definition, in the `seal` module, shared by this layer and the
compressed anonymous-memory tier ([§7n](#7n-the-encrypted-compressed-anonymous-memory-tier-ramzip)).
Each tier holds its **own** key and sequence — neither depends on the
other's key or metadata format — but the key-hygiene and
nonce-uniqueness logic is never duplicated. The key is drawn from the
platform RNG, zeroed on drop, and never persisted: a power cycle
destroys it, so paged-out secrets cannot be recovered at rest.

**Record layout & nonce discipline.** Each on-device record is
`nonce(12) ‖ tag(16) ‖ ciphertext(4096)`. ChaCha20-Poly1305 fails
catastrophically on `(key, nonce)` reuse, so each [`NonceSequence`]
draws a random 32-bit salt at construction and appends a 64-bit
monotonic counter; counter exhaustion fails closed
([`SwapError::NonceExhausted`]) rather than wrapping. The slot index is
bound as associated data, so a record relocated to a different slot
fails authentication. On any failure — bad slot, backend fault, or a
forged/tampered record — `load` zeroes the caller's buffer before
returning the error, so a caller can never observe stale or forged
plaintext (`AGENTS.md` §5.4).

The pager that calls `store` / `load`, and the capability gate on
*activating* a swap device, are Stage 8 work; this module is the
cryptographic layer they are required to route through.

[`SwapBackend`]: ../../tairix_kernel_mem/swap/trait.SwapBackend.html
[`EncryptedSwap`]: ../../tairix_kernel_mem/swap/struct.EncryptedSwap.html
[`EncryptedSwap::activate`]: ../../tairix_kernel_mem/swap/struct.EncryptedSwap.html#method.activate
[`SealKey`]: ../../tairix_kernel_mem/seal/struct.SealKey.html
[`EntropySource`]: ../../tairix_kernel_mem/seal/trait.EntropySource.html
[`NonceSequence`]: ../../tairix_kernel_mem/seal/struct.NonceSequence.html
[`SwapError::NonceExhausted`]: ../../tairix_kernel_mem/swap/enum.SwapError.html#variant.NonceExhausted
[`SWAP_RECORD_LEN`]: ../../tairix_kernel_mem/swap/constant.SWAP_RECORD_LEN.html

## 7c. Anonymous user memory (`mem_map` / `mem_unmap`)

A spawned process boots with exactly its spawn-time image: code/data/bss
plus a user stack and the startup-vector block, placed above the image's
mapped top with an unmapped guard page between each region
(`tairix_kernel_mem::derive_user_layout`, bound to the shared policy in
`spawn_layout::user_layout` — the placement scales with the image instead
of capping it at a fixed slot; `plans/SPAWN.md` SP2/SP3). The stack is a
*reserved span* (`USER_STACK_RESERVE_PAGES`, 8 MiB — derived from the one
default stack policy value, `tairix_kernel_core::DEFAULT_STACK_LIMIT_BYTES`,
which `LimitSet::DEFAULT` also carries as the `StackBytes` bound, so the
settable default and the structural span can never silently diverge)
whose top `USER_STACK_COMMIT_PAGES` (128 KiB) are eagerly mapped: a
process pays only the stack it actually touches, and the uncommitted
remainder below the committed bottom is growth room the demand-grown
stack path (`plans/SPAWN.md` SP11) backs on fault, bounded by the
settable `StackBytes` resource limit, while the guard page below the
span stays unmapped so a true overrun still faults deterministically.
Every admission path
(`SpawnCtx::admit_process` / `InitSpawnCtx::admit_init`) records the
producer-derived span (`spawn_layout::stack_span`, one derivation across
the ports) in the address-space registry beside the task's limits, and a
user fault inside the span below the committed base — read or write, and
offered *before* the write-fatal file rule (§7o) — backs **every page
from the committed base down to the faulting page** with fresh zeroed
`RW` pages through the installed `mem_map` producer, lowers the recorded
committed base per page (the live usage `sysinfo limits` reports for
`stack-bytes`), and publishes exactly the pages it backed into the registry
snapshot. Growth is contiguous by construction: a large frame whose first
touch lands several
pages below the committed base (the compiler owes no page-by-page probe
order) can never strand an unmapped hole above the low-water mark, so
"every span page at/above the committed base is resident" is an
invariant. Growth stops fail-closed at the effective `StackBytes` soft
bound (checked before any page is mapped), a fault below the span or on
frame exhaustion stays fatal, and the audited kill names the class
(`stack_limit` / `stack`). The QEMU verticals
(`tests/integration/stack_grow_qemu_aarch64` / `…_riscv64` / `…_x86_64`,
over the one `stack_grow_program` fixture) prove growth, the
`ulimit`-lowered bound kill, and the below-span guard kill end to end on
all three MMU ports — the x86_64 twin composes the shared production
board bring-up (`tairix_kernel::x86_64::boot::bring_up_bsp`) with the
production hook in the production `DISPATCH_SLOT` — and wasm32's
linear-memory model is an honest n/a. The
`mem_map` (`abi-v1` no. 14) / `mem_unmap` (no. 15) syscalls are the one
mechanism by which a process obtains and releases *additional* memory at
runtime — the foundation the `lib/rt` userland heap allocator (§7d) layers its
`malloc` / `free` over. The ABI shape is fixed in `tairix_abi::memory`
(`MapFlags`) and `tairix_abi::syscall`; the syscall-layer contract is the
`mem_map` / `mem_unmap` rows of [the syscall page](./syscalls.md).

**Anonymous memory is demand-paged, exactly like the user stack above.**
`mem_map` **reserves** address space only — it commits no frame and writes
no page-table entry — and records the reservation `(base, page_count)` in
the address-space registry (`AddressSpaceRegistry::record_anon_region`).
Each page then faults in lazily on first touch: a user data abort inside a
reserved region — read or write, offered *after* stack growth and *before*
the write-fatal file rule (§7o) — is resolved by
`resolve_anon_fault`, which backs the covering page, and the few after it a
program working up through the region looks to want next, each with a fresh
zeroed `RW|USER` frame through the `mem_map` producer
— asking the registry how many pages from it a region still holds while it holds
the live space's lock (`MemMap::map_held`), so a sibling's `mem_unmap` cannot
take one between the check and the mapping — and publishes them into the
registry snapshot as in-place
deltas (`AddressSpaceRegistry::note_region_pages`). Per-fault kernel work is
therefore **a few pages**, so a task touching a large mapping is preemptible
between faults; this is what replaced the earlier eager commit, whose single
`mem_map` syscall zeroed and mapped the whole region in one
non-preemptible pass and, under a memory-stress workload (`stress --vm`),
monopolised the CPU for the entire loop and starved every interrupt (the
serial console stuttered and the machine appeared to lock up).

**A walk up through fresh memory is backed in runs.** Most of what a fault for one
page costs is not the page: the exception, the lookups that decide what the address
is, and the registry's lock are the same for one page as for several, and a
program filling a buffer takes a fault for every page of it. So
`LiveUserSpace::back_anonymous` backs with the touched page as many in all as are
resident of the eight just below it: 1, 1, 2, 4, 8 and then 8 at a time. They are
counted, gaps and all, so a walk that passes over pages, as one down the columns of
a picture does, is backed in runs as well: 7 at a time where it uses every other
page, 5 where it uses every fourth. The space's own record of its pages says how far
a program has come, so there is nothing more to keep, and any number of buffers are
filled side by side. A page touched with nothing resident below it is backed alone,
so memory used here and there is not multiplied. A run never passes what the caller
holds, a page already resident, or one the compressed tier keeps, whose contents a
fresh page would lose; and away from the `Normal` pressure band the touched page is
backed alone.
Every page of a run was promised a frame when the region was reserved, so
backing it early spends nothing that was not already set aside; what a program
stops short of using is at most seven pages a walk, which the cold-page scan takes
back as it does any page left alone.

**A space's pages are indexed by number.** What an `AddressSpace` has mapped,
and what its snapshot answers, are each a radix tree by page number
(`tairix_collections::RadixTree`), so finding, adding or removing a page costs
the tree's height — five or six nodes — whether the program holds a hundred
pages or a million. Sixty-four pages share a node: a byte each in the space's
record, and one word each in the snapshot, the frame's address over its flags as
a page-table entry holds them. A removal keeps the nodes it empties, so a
compression the tier refuses puts its page back with nothing allocated.

**Publishing to the snapshot costs the pages that changed, never the whole
address space.** The registry holds a frozen, `Send + Sync` snapshot of the
task's mappings for the user-copy path to walk, so every change to the live
space must reach it. Rebuilding it wholesale (`AddressSpace::freeze`) walks
the page table *and* rebuilds a node arena holding **every resident page of
the task** — a page-table walk and a whole-map build inside one
non-preemptible syscall. That is tens of seconds under emulation,
during which the CPU's dispatch loop makes no progress at all and the session
appears frozen (observed as a ten-second in-kernel stall inside `mem_unmap`
while the desktop was live).

Every path that knows *which* pages changed therefore publishes exactly those:
a mapping through `publish_region_mapping`, and an unmap through the `Retire`
view it is handed (*Releasing what an unmap cleared*), while the space is still
its own: taken out once it had let the space go, they would take with them
whatever a sibling had since mapped at the same base. A mapping its call undoes
before it returns leaves by that view as well: a sibling's re-freeze may have
put it in the snapshot meanwhile:

| Path | What it publishes |
|---|---|
| `mem_map` | nothing — a reservation commits no frame and writes no page-table entry, so the snapshot is already correct |
| `mem_unmap`, `file_unmap`, `dma_free`, a thread stack's release | the resident pages of the region it released, retired before any of their frames is freed |
| `shm_create`, `shm_create_dma`, `shm_map`, `mmio_map`, `dma_alloc` | the pages of the region it mapped |
| `shm_unmap`, `mmio_unmap` | the pages of what it unmapped, a region's before the reference holding their frames is dropped |
| anonymous fault | the run of pages it backed |
| file / compressed-page fault | the one page it backed |
| stack growth | the pages the walk backed |
| a direct-reclaim sweep | each page it compresses out, retired before the page is read |
| a compressed-tier restore (warm or cluster) | several pages at once with no list reported, so these — and only these — re-freeze |

The mapping half matters most where the address space is largest: the desktop
session maps a frame region for every window an app opens, so a context menu's
few pages used to rebuild a snapshot holding the wallpaper, the back buffer and
every window's pixels — four times per menu, counting the app's own side and
the close. Likewise a file-backed fault publishing one page is what keeps
reading an N-page mapping O(N) rather than O(N²).

Publishing by delta is also what makes a *removal* unconditional: the wholesale
re-freeze is a no-op for a task with no live space published on the current
CPU, which would leave freed pages still translating in the snapshot the copy
path walks. A snapshot that cannot absorb a mapping's delta falls back to the
wholesale re-freeze, and one that cannot absorb a release's is suspended until
it is re-frozen, so the delta is a cost reduction, never a correctness
dependency. A suspended snapshot answers every later delta as unabsorbed, so
each publisher re-freezes it until one succeeds, and a copy that finds its
caller's snapshot suspended re-freezes it once before it gives up — with
`OutOfMemory`, never a `BadAddress` that would blame the caller's buffer.

**A re-freeze publishes before it lets the live space go.**
`AddressSpaceRegistry::refreeze_held` freezes the live space and publishes the
result while its caller still holds that space's lock, so a sibling's unmap
that takes the space next is published after the snapshot, never undone by a
view frozen before it. The snapshot it replaces is dropped once both locks are
released.

**Reservation is commit-accounted — TAIRiX does not overcommit anonymous
memory.** `mem_map` reserves *physical headroom* for every page of the
region up front, against a global no-overcommit budget
(`FrameAllocator::commit`, admitted only while `free_frames >=
reserve_frames + committed_frames + request`). The budget is the usable RAM
below the kernel reserve, so a reservation the machine cannot actually back
is refused **here**, deterministically, as `Errno::OutOfMemory` — a `Result`
the `lib/rt` heap turns into a null `alloc` and `Vec::try_reserve` turns into
`Err`, so a program that checks its allocations (like `stress --vm`) degrades
gracefully instead of being killed. A committed page's first touch is then
**guaranteed** a frame (`FrameAllocator::alloc_user_committed`, which converts
one reserved page to residency); an *eager* user draw
(`FrameAllocator::alloc_user`) may never dip below `reserve_frames +
committed_frames`, so it can never steal a committed page's reserved frame.
A kernel-path draw (`FrameAllocator::alloc_order`) may go below the reserve
but never takes a frame a commitment is owed, and memory drawn on a process's
demand — a restored compressed page, a file page, the compressed store itself
— stops at the reserve's upper half, so a machine whose processes have used
all they may still leaves the kernel half a reserve to grow its own heap and
page tables in.

**A refusal means nothing reclaimable could have met it.** A draw for a process
that the machine cannot spare — a reservation, stack growth, the page a fault
backs, an eager or a shared region, a device's carve, a thread's stack, a page
brought back from the compressed tier, a new program's image — takes back what
it is short of from the kernel's own caches and is tried again
(`MemStats::relieved`, §7h). `OutOfMemory` is answered once they hold too
little to make it up.

This replaces the earlier overcommit-and-fault-time-kill behaviour, whose
`stress --vm 4 --vm-bytes 76M` on a ~175 MiB machine surfaced out-of-memory
only as a fault-time task kill mislabelled a "wild" fault. A growing stack takes
the same commitment for the pages it is about to back, then maps them highest
first, and gives back what no page used (`MemMap::grow_down`, one step for a
stack fault and for a new thread's first page). A page spends its headroom when
it is first touched, so releasing a region returns that of the pages never
touched and of no other: not one the compressed tier holds, which was touched
before it was compressed, nor one of a stack, whose untouched pages took none.
What a process still holds goes back as it is torn down, so a task that
dies holding untouched reservations leaks no headroom. `mem_unmap` takes
every page of the caller-named `(base, page_count)` out of what the caller
holds before it releases any (fail closed with `NotFound` when one is not
held, and with `OutOfMemory`, releasing nothing, when the cut through a held
range cannot be recorded), then **sparsely** tears down the range —
reclaiming and zeroing only the pages that actually faulted in and skipping
the untouched reservation pages. A teardown that fails puts the pages back;
until the release ends, a fault on one of them waits for it — backed once the
release fails, refused as wild once it succeeds — and no second release
takes one. Containment, not a match
against one `mem_map`: the release unit is the page, so a growable arena
mapped a piece at a time hands back whatever came free at its top. Demanding
a whole reservation left the userland heap unable to shrink at all, and —
because a refusal changed nothing — asking again on every free (D114). The reservation's page-rounded size is what the
`AddressSpaceBytes` ceiling and the pinned-memory budget are charged at map
time, so those bounds are enforced up front and the fault path re-checks no
limit. The copy path stays fault-aware: a kernel copy in either direction
backs its miss through the same resolver chain the hardware fault path uses,
`resolve_anon_fault` among them.

This is staged (`plans/SPAWN.md` SP5):

- **SP5a (landed).** The `abi-v1` surface (`MapFlags`, the two syscall
  numbers, the `Errno::OutOfMemory` variant), the C-callable stubs
  (`tairix_sys_mem_map` / `tairix_sys_mem_unmap`) and generated header
  (`include/tairix/tairix_memory.h`), the dispatcher arms, and an
  arch-neutral fail-closed seam in `kernel/core` (`MemMap`, defaulting to
  `NULL_MEM_MAP` → `Errno::NotImplemented`, installed through
  `KernelSyscallHandlers::with_mem_map`, mirroring the console and spawn
  seams). The handler rejects a zero `len` with `LengthOutOfRange` and a
  reserved flag bit with `OutOfRange` before reaching the producer.
- **SP5b-1 (landed).** The reusable, architecture-neutral `kernel/mem`
  producer (`map_anonymous` / `unmap_anonymous` in the `anon` module) that
  mutates a *live* user address space: it maps fresh frames into the
  caller's own [`AddressSpace<P: PageTable>`] as `RW|USER` (the single
  `ANON_FLAGS` set, never executable), each reading as zeros *before* the
  mapping is visible (§1), and on unmap **sparsely**
  tears the region down — clearing and releasing every frame that is
  resident and skipping the pages the demand-paging fault path never backed
  (the caller validates the reservation before it reaches here). A frame
  exhaustion part-way through a map unwinds every page it already added, so
  a failed map leaves the space unchanged (`AGENTS.md` §2.9). Each released
  frame is zeroed and freed only once no other CPU and no snapshot can reach
  it (see *Releasing what an unmap cleared* above). Host-proven over
  `HostPageTable` + `SimPhysMap`.
- **SP5b-2 (landed).** The memory vertical (`tests/integration/mem_vertical`)
  drives a process's `mem_map` / `mem_unmap` through the production
  live-space producer on every port: its program
  (`tests/integration/mem_map_program`) maps a placed region, gives it back
  with a pattern in it, and maps a `FIXED` one in the gap below the device
  window; each must read as zeros as it is mapped and give back a pattern
  written to it (proving the pages are real `RW` memory), and the program must
  be killed by its read of the released range, audited as a read fault. wasm32's
  linear-memory model is an honest n/a.

The binding invariants the producer must honour (settled here as the SP5
design note, `AGENTS.md` §15.2):

- **W^X, `RW` only (`AGENTS.md` §19.2).** A region is always readable and
  writable and **never** executable; `mem_map` never produces an `RWX`
  mapping. An executable (JIT) mapping is a separate, later
  `CAP_JIT_MAP_EXEC`-gated `RW`→`RX` flip and is explicitly **not** part of
  SP5 — `mem_map` does not add an `mprotect`-equivalent.
- **Per-process, never global (`AGENTS.md` §4).** A region is mapped only
  into the **caller's own** hardware-isolated address space. There is no
  global user heap and no cross-process mapping; shared memory stays the
  capability-checked IPC object. Because it only ever grows the caller's
  own space, the pair is unprivileged (no capability, `AGENTS.md` §16.6).
- **No stale bytes (`AGENTS.md` §4 — secret hygiene).** A page reads as zeros
  before the mapping is visible — no stale kernel or other-process
  bytes — and the frames `mem_unmap` reclaims are cleared as they are freed, the
  same guarantee [§4](#4-sensitive-region-api) and [§5](#5-dma-buffers) give
  the rest of the crate, each frame cleared once between two holders (§1).
- **Deterministic, no-overcommit OOM (`AGENTS.md` §4 / §2.9 / §26.3).** A
  reservation the machine cannot back surfaces as `Errno::OutOfMemory` at
  `mem_map`/commit time, never as a fault-time kill and never a panic — the
  user-facing projection of the
  [§6 result-returning OOM contract](#6-result-returning-oom-contract).
  Anonymous (and stack-growth) memory is commit-accounted against the usable
  RAM below the kernel reserve, so a successful reservation is a *promise* the
  pages can be touched; there is no per-process quota, but the system as a
  whole does not overcommit, so a first touch of committed memory is
  guaranteed a frame rather than gambling on availability.

The immutable-`FrozenAddressSpace` snapshot the post-spawn registry stores
(§3b) is read-only; the production `mem_map` / `mmio_map` producers instead
mutate the caller's **process address space**, the single live-space
mutation path (§7e) rather than a second parallel address-space model
(`AGENTS.md` §2.2).

## 7c-i. Installed code (`code_install`)

`code_install` (`docs/src/architecture/syscalls.md`) moves pages a compiler
sandbox wrote into another sandbox read-execute; no page is ever writable and
executable at once. Its memory half is three `LiveUserSpace` operations, each
under one hold of one space, never two at once:

- **`detach_anonymous`** takes resident anonymous pages out of the compiler's
  space with what they hold: placed or caller-placed, cut out of the window or
  the extent record as an unmap cuts them, each frame handed over only once no
  CPU and no snapshot can reach it (a `Retiring` that keeps rather than
  scrubs). Room for the frames is made in the caller's vector first, and a
  refusal part-way — only a page-table defect makes one — scrubs and frees
  what had left, so nothing is handed over unless everything is.
- **`reserve_code`** places the pages in the target's **code window**, a
  window of its own (§7f) that no anonymous, file or caller-placed
  call reaches, so the installer can refuse a full window before anything
  leaves the compiler.
- **`map_code`** maps the frames over exactly that empty placement with
  `CODE_FLAGS` (`R|X|USER`). Every frame is cleaned to the point of
  unification through the direct map (`PhysMap::sync_instruction_cache`) and
  every CPU's instruction fetch fenced past them once
  (`PhysMap::fence_instruction_fetch`: `fence.i` and the SBI remote `fence.i`
  on riscv64, the line-or-whole I-cache invalidation each aarch64 core's cache
  type calls for in the sync, nothing on x86_64) *before* any page is mapped,
  and the new mappings are published to the other CPUs on a port that may
  cache an absent entry. A refused fence, or a page-table refusal, scrubs and
  frees the frames and gives the placement back.

`release_code` tears installed code down page by page as an unmap does,
scrubbing each frame, and answers how many pages held code so `mem_unmap`
credits exactly what was charged; teardown of the space scrubs and frees what
remains. The loader uses the same sync-then-fence pair for every executable
segment it writes, and refuses an image no fence covered.

## 7d. Userland heap allocator (`tairix-rt`)

The `mem_map` / `mem_unmap` pair is a page-granularity primitive; ordinary
`alloc` types (`Box`, `Vec`, `String`) need a byte-granularity `malloc` /
`free`. `lib/rt` supplies it as a `#[global_allocator]` (`lib/rt/src/heap.rs`),
so a first-party Rust program (the shell, `init`) can use `alloc`. It is a
userland allocator — outside `kernel/mem` — but is documented here because it
is the consumer the `mem_map` ABI exists for (§7c).

- **Free-span allocator over a growable arena in the heap region.** The heap
  owns one contiguous virtual arena that grows upward, one or more whole pages
  at a time, by `mem_map`ping with `MapFlags::FIXED` at the arena's current
  top, inside the heap region the kernel names in the program's startup vector
  (`ProcessStart::heap`, laid out by `user_windows`, §7f). The region is in no
  window, which a `FIXED` map may not claim; `_start` places the heap there
  before `main`, the free-span table taking its first sixteenth and the arena
  the rest, and an allocation before then, or past the region, is refused.
  Freed regions are tracked as a coalesced,
  address-sorted free list held *inside the allocator* (a grow-on-demand span
  table), not as intrusive links in user memory, so the bookkeeping never
  dereferences freed memory and every returned pointer is range-checked before
  it is handed out (`AGENTS.md` §4 — no `unsafe` allocator doing raw pointer
  arithmetic without a checked wrapper).
- **Real free, with shrink.** Allocation is first-fit honouring the requested
  alignment, returning alignment padding to the free list; free coalesces with
  neighbours, and when whole trailing pages become free at the arena top they
  are returned to the kernel with `mem_unmap` — both syscalls are genuinely
  exercised, no dead path (`AGENTS.md` §2.14).
- **The arena moves at a retention and in granules (`AGENTS.md` §25).** Two
  separate figures, and conflating them cost the desktop a second of drag
  latency. The **retention** — the reclaim model's own `RuntimeCache` figure
  over a `CacheBudget::from_backing(arena)` — is how much free top the process
  may keep, so an allocation high-water oscillating across a page boundary
  costs nothing; it also floors arena *growth*, so a run of small allocations
  pays no `mem_map` per page, and it shrinks to zero with the band because
  mapping ahead is speculation. The **granule**
  (`ARENA_RESIZE_BYTES`) is how much arena one `mem_unmap` is worth, which is a
  cost ratio rather than a capacity and so answers to neither the machine nor
  the band: without it a teardown handed pages back one at a time, 3840 calls
  for a 16 MiB arena, each taking the global `AddressSpaceRegistry` write lock
  and shooting down every other CPU's TLB. The band keeps the last word,
  because the trim `pressure::report` drives ignores the granule and releases
  everything above the retention at once (`lib/rt/README.md`,
  `plans/OPEN-DEFECTS.md` D104).
- **A pinned process's heap holds what it has mapped.** Pinning asked for
  resident memory, so its heap gives no page back at any band, the trim
  included, until it is unpinned; a page given back would need a fresh
  commitment exactly when the machine may have none. The pinned-memory budget
  bounds it, and PID 1 pins, so it serves any allocation within what it has
  held however short the machine is.
- **A refused release is asked once per arena extent.** The release the arena
  wants is decided by its top and its retention, so a kernel that refuses one
  will refuse the identical question every subsequent free asks — thousands of
  refused syscalls inside one frame, which is how the same switchboard report
  survived the granule. The refusal is remembered against the `mapped_end` it
  happened at and the pages stay the heap's own free arena, so nothing is lost
  and the next ask waits for the only thing that can change the answer: the
  arena's extent moving (`plans/OPEN-DEFECTS.md` D114).
- **Deterministic OOM (`AGENTS.md` §4 / §2.9).** A failed `mem_map` or an
  overflowed span table returns a null pointer per the `GlobalAlloc` contract,
  never a panic.
- **No re-zero on free (`AGENTS.md` §2.16).** A page the kernel maps reads as
  zeros and one it takes back is cleared (§7c), so memory entering or leaving
  the process is clean;
  a process reusing its own freed bytes within its own heap is not a security
  boundary, so the heap does not re-zero on the hot path.
- **A zeroed allocation writes only what was handed out before.** The heap
  keeps a mark above which no arena byte has been handed out since its page was
  mapped, and `alloc_zeroed` clears only the part of a block below it; releasing
  the top lowers the mark, since those pages come back mapped afresh. The kernel
  backs an anonymous page on first touch (§7c), so a large zeroed buffer — a
  decoder's dictionary or model, sized by what a stranger's stream declares —
  holds the pages its writer reaches and no more.
- **Guarded by a futex mutex, never a spin lock.** A process has threads
  (`plans/THREADS.md`), so two of them can be inside the allocator at once, and
  the thread that loses waits for a critical section it cannot shorten: a page
  mapped through `mem_map`, a metadata page grown, a free-span table walked.
  Spinning through that burns the waiter's whole slice on a machine with more
  threads than cores, and on one core it cannot make progress at all until the
  holder is preempted — a multi-threaded program allocating on several threads
  will wedge outright where preemption is absent. The heap therefore takes
  `tairix_rt::sync::Mutex`, which parks; the uncontended acquire is the same pair
  of atomics either way, so the common case pays nothing for it.

The pure free-span bookkeeping is host-unit-tested over a fake pager, and
interpreted under miri: the pager names every arena pointer it hands out — the
syscall pager with exposed provenance, since the kernel maps the arena outside
the abstract machine, the fake with none, since its addresses are never
dereferenced. The heap vertical (`tests/integration/mem_vertical`, every
port) proves it end to end — its program (`tests/integration/heap_program`)
boxes, grows a `Vec` across several pages, reallocates after freeing,
verifies every value, and exits 0, with the allocator's `mem_map` /
`mem_unmap` served by the production live `MemMap` producer (`plans/PI.md`
P6e-3b prerequisite). The vertical's watch fails the run if a release the
heap asked for was *refused* as well as if none arrived: a refusal is a
silently unshrinking arena, and the program's own values cannot see it.

## 7e. The process address space (`ProcessSpace`) and the production producers

The post-spawn registry holds a read-only `FrozenAddressSpace` snapshot (§3b)
for the user-memory copy path, but `mem_map` / `mmio_map` must mutate the
*running* space — grow a process's heap, or map a driver's granted device
window into its own space. A live arch `AddressSpace<P>` cannot sit behind
the registry's `Send + Sync` shared lock (the production page-table backend
is `!Send`/`!Sync`), so the live space is held **per process, behind its own
spin lock**, and reached only through the CPU currently running one of that
process's threads (`plans/PI.md` 5d-0-ii (b′); `plans/THREADS.md` decision 4).

- **`kernel/mem::live` — the object-safe boundary.** `LiveUserSpace` is a
  `Send` object-safe trait (`map_anonymous` / `unmap_anonymous` /
  `map_device_window`); the generic `LiveSpace<P, M>` implements it by
  composing the audited `map_anonymous` / `unmap_anonymous` (§7c) and the
  `MmioWindowMap` device-window allocator (§5.2) — there is exactly one
  mapping path for each (`AGENTS.md` §2.2). Erasing the space behind the
  trait keeps `kernel/core` free of any concrete page-table backend `P`
  (`AGENTS.md` §17.4). `LiveSpaceError` unions the two mechanisms' errors.
- **Per-process ownership + per-CPU publication.**
  `kernel/core::procspace::ProcessSpace` wraps the boxed live space in a
  `SpinLock`; every thread of the process holds an `Arc` clone in its
  `ThreadControl`, so the space — and its page-table frames — is reclaimed
  when the last thread exits. The per-CPU live-space slot publishes a
  borrowed `*const ProcessSpace` immediately before a thread is switched in
  and clears it the instant that thread switches back — the same lifecycle
  as the reschedule handle — so no refcount traffic lands on the
  context-switch path. `with_current_live_space(cpu, f)` reborrows the
  pointer (kept alive by the running thread's own clone) and takes the
  space's lock for the call, so two threads of one process mutating it from
  two cores are serialised rather than racing (`AGENTS.md` §4). `f` must not
  park while it holds the lock. The
  `spawn_user_kthread_with_stack_live` admission entry carries the handle.
- **The publication's `Arc` provenance is a type invariant.** The slot holds a
  `LiveSpacePtr`, whose only constructor borrows from a live
  `Arc<ProcessSpace>` — because `thread_create` reconstructs an owning handle
  from the publication (`current_process_space`), which takes a share of that
  allocation's own strong count. A pointer to a `ProcessSpace` that was never
  inside an `Arc` would turn that increment into an out-of-bounds write to the
  bytes preceding the value, so the type refuses to be built from one. A
  dispatch step that finds a foreign suspension point returns before the
  switch-in hook or any publication, so the corrupt-stack report that follows
  finds nothing on the CPU naming the task and walks the dispatcher's own
  stack.
- **The production producers.** `kernel/core::live_producer` provides
  `LiveMemMap<A>` (`MemMap`) and `LiveMmioMap<A>` (`MmioMapFacility`); each
  holds a `&'static A` (mirroring `KernelProcessWait`), reads
  `arch.current_cpu()`, routes through `with_current_live_space`, folds
  `LiveSpaceError` onto a stable `Errno`, and **fails closed**
  (`NotImplemented`) when the running task has no published space
  (`AGENTS.md` §2.9 / §5.4 — it never touches another task's memory).
  `mmio_map` is fully served (the guarded `MmioWindowMap` chooses the user
  virtual window); anonymous `mem_map` is fully served for both `FIXED`
  placement (the caller names `addr_hint`) and **non-`FIXED`** placement
  (the kernel chooses the base out of the per-task heap window via
  `LiveSpace::map_anonymous_placed`, §7f) — never a guessed base. A `FIXED`
  reservation lies in the user address space, from `tairix_abi::MAP_FLOOR`
  (64 KiB, so no null-pointer dereference in the kernel reaches memory a
  program chose) up to the port's user-VA ceiling, refused with `OutOfRange`
  anywhere else; every window the live space is given obeys the same bounds.
  It claims only address space nothing else holds — no mapped
  page, no window, no other reservation, refused with `AlreadyExists` — and
  the live space records it, so a release outside the heap window tears down
  only a recorded reservation held whole: it can never reach a frame a shared
  region, a device window, a DMA buffer or the image owns. The registry
  refuses one over the first thread's stack span as well (`AlreadyExists`):
  the spawn layout leaves that span's growth room unmapped, so the live space
  knows nothing of it.

Every bare-metal port wires the retention (`plans/PI.md` 5d-0-ii (b′)-2): the
handle threads through the `admit_init` / `BuiltImage` seam as
`Option<Arc<ProcessSpace>>`, each port's `init_spawn` / `spawn_producer`
freezes a snapshot for the copy path **and** wraps a `LiveSpace` built from
the same arch space, admitting through `spawn_user_kthread_with_stack_live`,
and `kernel_main` installs `LiveMemMap` / `LiveMmioMap` for every port. Every
refusal a spawn can take before its space exists — the `rxe` parse, the
layout, the space's CPU set, PID 1's kernel stack — is taken first, and from
the moment the space exists it reaches its live space on every path
(`spawn::build_retained`): a refused build, live space, snapshot, switch-in
hook or process handle returns the image's frames and page tables, is
audited (`ProcessSpawnFailed` with its `cause` and the allocator's free
frames), and refuses the spawn, so no process is admitted without its live
space. `LiveSpace::new` tears down the space it is handed when it refuses a
window. A device window a user-space driver maps through
`mmio_map` is given the EL0-accessible device leaf
(`kernel/arch/aarch64::el0_device_leaf_attrs`, `AP_RW_EL0`) so the driver can
read its own register without a permission fault (§5.2). The mmio vertical
(`tests/integration/mmio_vertical`, on the aarch64 and riscv64 `virt` boards)
proves the chain end to end through the production grants: a driver admitted
for a seeded node maps its virtio-MMIO window and reads the `MagicValue`
register, carves a zeroed DMA buffer through `dma_alloc` and the DMA
quarantine, and is refused a sub-window escaping its grant and a handle it was
never minted.

## 7e-t. A thread's user stack

`thread_create` reserves each new thread's stack out of the process's **own**
anonymous window, with one unbacked guard page below it, and releases the whole
region at thread teardown. The span it records covers only the stack half, so a
fault in the guard page resolves through neither the growth handler (§7c) nor the
anonymous handler and stays fatal — the structural overrun defence, not a canary.
One page at the top is backed eagerly, because a span must name a committed page
and the thread's first instruction may push; everything below faults in through
the same `resolve_stack_fault` growth path a process's first thread uses, bounded
by the same `stack-bytes` limit.

The reservation is address space only (`reserve_anonymous_growable`), not the
up-front no-overcommit charge a `mem_map` reservation takes: a stack's depth is
unknown and mostly untouched, so headroom is taken per growth step and the release
credits back nothing it never charged. A thread refused its first page gives back
the headroom taken for it with the reservation. Why the kernel owns the stack rather than
accepting a caller-supplied base is the [threads page](./threads.md).

## 7f. Non-`FIXED` `mem_map` placement allocator (`anon_window`)

A non-`FIXED` `mem_map` asks the kernel to choose the base. That placement
decision is `kernel/mem::AnonWindowMap`: a per-task user-virtual-address
allocator over one configured heap window, driven against a borrowed live
`AddressSpace<P>` by `LiveSpace::map_anonymous_placed` (`plans/PI.md`
5d-0-ii (c)).

- **Placement only.** It allocates and releases page-aligned virtual ranges;
  the actual mapping is the audited `map_anonymous` (§7c) — one mapping path
  (`AGENTS.md` §2.2). `LiveSpace::map_anonymous_placed` reserves a base, maps
  it, and releases the reservation on a mapping failure (so a failed call
  consumes no address space); `unmap_anonymous` checks the pages it names are
  placed and makes room to cut them out before any teardown, so a wrong
  base/extent fails closed (§5.4) and the release that follows needs no memory.
- **Gaps are the free space, §24.1-scalable.** The live placements are one
  range map and the gaps between them are the free space, so a released range
  is available again at once and placement is first-fit; the allocator's own
  memory is bounded by the live region count, never the page count of the
  window, and a placement whose record the heap cannot hold is refused as
  `AnonError::OutOfMemory` with nothing placed. The
  window is *address space*, not a physical resource, and its size is
  **derived from the port's paging mode, never a hard-wired constant**
  (`AGENTS.md` §24.1): each port places it as the topmost *fixed-anchor* user
  region (4 GiB above the image bias, `spawn_layout::ANON_WINDOW_OFFSET`,
  above the device, DMA, and shared-memory windows) and splits the address
  space above it through `user_windows::user_windows(base, USER_VA_TOP)` —
  the anonymous window takes a sixth of the addressable user VA above the
  base, floored at `ANON_WINDOW_MIN_PAGES` (16 MiB) where a sixth is less;
  the **heap region** the runtime's heap grows in sits directly above it at
  the same size, outside every window, and is named in the startup vector;
  the **code window** installed code lands in (§7c-i) sits above that at the
  same size; and the demand-paged **file-mapping window** (§7o) takes every
  remaining page up to the per-port user-VA ceiling, at least half of it. One
  split per spawn (`spawn_layout::dynamic_windows`) feeds both the live space
  and the startup vector, so the two cannot disagree. No window is sized by
  RAM, because RAM is bounded where it is spent: a `mem_map` commits its
  whole extent against the no-overcommit budget when it is placed, so a 20 GiB
  request on a 1 GiB machine is refused there, never over-committed, while a
  thread's stack reserves its whole `stack-bytes` bound and commits a page
  per growth step. A RAM-sized window would bound only that address — capping
  a process at RAM over the stack bound in threads.
- **Tested.** `AnonWindowMap` host-unit tests (bump/no-overlap, exhaustion,
  release+reuse, fail-closed release), `LiveSpace` placement tests (real
  `HostPageTable` map + zero-on-map + reuse + fail-closed wrong-extent
  unmap), the `LiveMemMap` routing test, the `user_windows` split tests
  (the sixth split, thread stacks on the smallest span, the floor, degenerate
  spans), and the mem vertical's placed `mem_map` round-trip
  (`tests/integration/mem_vertical`, every port).

## 7g. Reclaimable-memory model (`tairix_reclaim`) and the filesystem cache

`lib/reclaim` (`tairix_reclaim`) is the one definition of how a
reclaimable cache — memory holding *derived* state that can always be
rebuilt from its canonical source — is classed, bounded, and accounted
(`plans/SMARTRAM.md`).

It is a shared crate rather than a kernel module because memory pressure
is a property of the machine, not of privilege level: the desktop
session holds megabytes of rasterised glyphs, cursors and icons, and it
must give them back in the same order, at the same bands, as the
kernel's own caches. `userland/*` may not depend on `kernel/*`, so the
one definition sits in `lib/` and both sides import it. Only what
genuinely needs the kernel's anonymous-memory tier stayed behind in
`kernel/mem::pressure`: the `ramzip` handoff gate, the escalation
ladder, and the frame allocator's `FreeMemorySource` binding.

- **Classes.** Each entry belongs to one `ReclaimClass` with a
  deterministic `reclaim_priority` following the `plans/SMARTRAM.md`
  section 7 pressure order (first reclaimed first): `DisposableUi`,
  `PredictivePrefetch`, `BackgroundValidation`, `SemanticAppCache`,
  `RuntimeCache`, `CleanFileData` (page chunks of clean file bytes,
  one bounded device read to rebuild), `TransformCache`, `FsMetadata`
  (stat/security/lookup/directory-entry records — small, hot, rebuilt
  by a tree walk, so they outlive file data under pressure), and
  `ReliabilityAssist`. The taxonomy is the complete SMARTRAM class
  set; consumers beyond the filesystem cache arrive with the stages
  that build them.
- **Classification and admission (fail closed).** Before a cache
  admits anything it declares a `CacheCandidate` — class, a
  `ReclaimOwner` to charge (a kernel subsystem, a filesystem volume by
  its stable per-boot mount handle, or a task; session/service owners
  arrive with their identities), a `RebuildCost`, a `Sensitivity`, an
  `InvalidationSource`, a `ReclaimRule`, and its worst-case per-entry
  bookkeeping bytes — and passes `CacheCandidate::classify`, a pure
  (deterministic) gate producing a `CachePolicy` or a typed
  `AdmissionRefusal`. An unknown class or owner, unruled-out sensitive
  material (credentials, keys, capability tokens — and an undeclared
  sensitivity is treated as the most sensitive), per-entry metadata
  over the fixed `MAX_ENTRY_METADATA` validation bound, a missing
  reclaim rule (non-reclaimable), or a missing invalidation source is
  refused, and the producer serves uncached: no unowned,
  unclassifiable, or uninvalidatable memory exists in the model.
- **Budgets with hysteresis.** A `CacheBudget` is derived from the
  backing resource's size (`CacheBudget::from_backing` — 1/16 of it per
  cache; the kernel's caches draw on discovered RAM,
  `memstats::cache_backing_bytes`). The ceiling bounds one cache; what
  keeps the caches together from exhausting memory is the pressure
  gauge, which admits growth only above the reserve floor and drains the
  caches as pressure rises. A volume mounted more than once shares one
  transform cache between its mounts (`SharedClusterCache`: `/System`
  and the driver-store server's window onto it), so a second mount adds
  no budget. Growth runs to the *hard* limit; a forced shrink
  evicts down to the *low* watermark (3/4 of hard), never both on one
  threshold. A value no eviction could make room for is refused before
  any is made, so one oversized build never empties the cache.
- **Fail-closed accounting.** `CacheAccounting` keeps per-class byte
  ledgers with checked arithmetic (typed `AccountingError` on
  overflow/underflow, never wrapping), split into the entry *payloads*
  and the per-entry bookkeeping *metadata* charged on top of them
  (`class_payload_bytes` / `class_metadata_bytes`; the budget and
  shrink targets bound their sum, and `resize_room` charges an index's
  own room to the metadata apart from any entry), plus saturating
  hit/miss/insertion/invalidation/eviction/refusal counters and the SMART9
  event counters:
  pressure-forced shrink passes, whole-cache teardown drains, and
  detected internal failures (§7k).

The first consumer is the **clean, rebuildable filesystem cache**
(`kernel/core::fs::CachedFs`, `plans/SMARTRAM.md` section 6.1): a
wrapper around each mounted volume's filesystem driver, *below* the VFS
policy layer, applied at driver registration (`system_mount`). Key
properties:

- **Never bypasses authorisation.** Every permission check still runs
  in the secured VFS per operation; the cache only spares the driver a
  repeated structural read. A `security` record is cached but
  invalidated by `set_security`, so a tightened mode is seen by the
  very next check.
- **One volume, one writer.** Every mutation flows through the wrapper:
  the `fs_*` syscalls and the `CAP_USER_ADMIN` account-administration
  engine share the single registered driver behind one `SleepLock`
  (`LateFilesystem::register` returns the leaked lock precisely so a
  second, coherence-breaking window over the same device cannot exist).
  The entries lie behind a lock of their own, let go before the driver is
  called, so reclaim takes them back while the driver waits on its device
  (§7h); nothing but reclaim takes one away unseen by the operation that
  holds the driver.
- **Precise, fail-closed invalidation.** A cached listing entry embeds
  its child's metadata, and an index records which entries embed each
  node, so any change to a node — a write or truncate, a link or unlink, a
  permission or attribute change — drops exactly the entries naming it, in
  whichever directories hold them, and leaves the rest of each listing
  cached, so a later read fills only the hole and charges no entry twice; a
  directory's own entry in its parent goes whenever entries are added to or
  removed from it. Writes/truncates also drop the file's chunks
  and stat; on a format whose ids follow contents (ADFS renumbers an
  object whose data moves) no lookup or listing is kept at all, so the
  next access learns the id a write gave it, and everything kept under the
  id a write left goes with it; create/remove/rename drop the affected
  directory's *entire* lookup set (driver name matching may fold case),
  its directory entries, and its stat, and remove/rename everything kept
  for the removed, replaced or moved node, whose id a later node may take
  (a FAT file's id is where its entry lies); an unpin that frees a node drops
  everything kept under its id, as does any pin or unpin on a format that
  reports a held node under a token (FAT32, ADFS), and releasing every pin
  purges the cache; an unidentifiable mutation
  target purges the whole cache; a detected ledger imbalance poisons
  the cache (purge + admit nothing) while the driver keeps serving.
- **Bounded and zeroing.** Payload copies are fallibly allocated
  (`try_reserve`), and every index an entry is filed in makes its room
  before anything is evicted for the entry or it is charged, so an
  exhausted heap is a miss served from the driver with the cache exactly
  as it was. A directory's name index is charged the room it holds; the
  room the other indexes keep beyond their entries goes back to the heap
  at the first operation above normal pressure, and a forced shrink fits
  them all. Oversized names are refused; and every cached buffer (file
  bytes, names) erases itself as it is let go, on whichever path lets it
  go — cached bytes are user data, decrypted when the volume is
  encrypted, that must not linger in reusable heap memory.
- **Read size is a cost, never an admission rule.** Every read is
  cached whatever its length: a read's size decides how its miss is
  *fetched*, never whether the bytes are retained. A miss issues **one**
  driver call for the whole run of consecutive chunks the read still
  needs and the cache does not hold (staged in one fallibly reserved,
  wiped-on-drop buffer bounded by the request the syscall layer already
  bounds), so a whole-document read pays one call per absent run instead
  of one per page, hits and fetches stitch together, and a repeat is
  served from RAM. Residency is bounded by the budget and its LRU, not
  by a hand-picked read length: a stream larger than the budget evicts
  its own head as it goes, and the class drains first under pressure.
  A refused staging reservation serves that slice straight from the
  driver, uncached, rather than failing the read.

## 7h. VM pressure bands and reclaim ordering (`pressure`)

`tairix_reclaim::pressure` is the one definition of the system's
memory-pressure state and of the order reclaimable caches shrink in as
pressure rises (`plans/SMARTRAM.md` SMART2). The band vocabulary —
normal, mild, moderate, severe, critical — is shared with
`plans/SWAPSWAPSWAP.md`; there is no parallel model.

- **The gauge.** `MemoryPressure` samples a `FreeMemorySource` — in
  production the physical `FrameAllocator`, whose reading is the frames
  free and promised to no one: a machine that has promised all it can
  refuses every request, so it reads as short of memory whatever is still
  untouched. The boot path builds one gauge over the leaked
  allocator and every cache shares it. It folds
  each reading into a banded state machine with **hysteresis**: a band
  is entered below one watermark and left above a strictly higher one
  (initial targets: mild 20%/25% free, moderate 10%/14%, severe
  6.25%/8%, critical 3.125%/5% — implementation constants in the
  `plans/SWAPSWAPSWAP.md` section 6 shape, backed by the §7l benchmark
  evidence, never ABI). Deepening applies immediately; relaxing steps
  one band at a time past each exit watermark. Sampling happens as memory is
  spent — by a cache as it works, and by a draw the machine could not
  spare — and never on a tick. Every
  *stored* band change counts one entry into the new band
  (`MemoryPressure::band_entries`, one atomic per band; the starting
  band and hysteresis holds count nothing), so pressure-state
  transitions stay observable through the internal diagnostics (§7k).
- **Reserves, fail closed.** The thresholds carry a reserve floor
  (1/64 of the backing). A reading at or below it is critical
  regardless of history; a zero-size (unknown) backing reports critical
  for every reading and admits nothing. `growth_permitted(class, budget,
  cost)` never lets growth take the free reading into the reserve — cache
  expansion can never be the cause of reserve exhaustion — and never past
  the band's own ceiling for that class.
- **One reading per request, not per entry.** `growth_allowance` takes
  the reading once and returns a `GrowthAllowance` carrying the folded
  band and the headroom above the reserve; a consumer admitting a whole
  *run* of entries (the block cache retaining each page of one
  coalesced read, the write journal recording each block of one write)
  draws each entry's cost down from that one allowance.
  `growth_permitted` is a run of one over the same definition, so the
  two cannot diverge. This is the stricter bound as well as the cheaper
  one: an entry may come out of room the heap already has, which leaves the
  free reading where it was, so re-asking per entry could admit many
  multiples of the headroom its first answer covered. It is also the
  difference between
  one and 2N acquisitions of the global frame-allocator lock per
  request, since in the kernel the reading *is* that allocator.
- **Reclaim ordering, and admission with it.** `shrink_target(band,
  class, budget)` is the pure per-band ceiling each `ReclaimClass` must
  shrink to: at mild pressure the disposable/speculative classes drop and
  semantic, runtime, and clean-file classes shrink to the low watermark; at
  moderate, clean file and transform cache drain fully while metadata and
  recovery assist are capped at the low watermark; at severe and critical
  every class shrinks to zero. Targets are monotonically non-increasing with
  depth.

  **Growth reads the same figure.** An admission is bounded by
  `shrink_target` for its own class, so a class the band preserves keeps
  admitting and one the band empties admits nothing — a costless entry
  included. A separate "no growth above normal" rule would contradict the
  ceilings this table states: a metadata cache told it may keep everything
  while being refused every new entry decays to uselessness under sustained
  mild pressure, and reports a healthy ledger while doing it.

  **Two declared floors are the exceptions to a class's target.** A cache
  whose entries cannot be rebuilt without the filesystem or another process
  declares part of its budget as live working set
  (`CacheBudget::with_working_set_floor`); mild and moderate leave that many
  bytes alone. Two caches declare it — the desktop's decoded icon artwork and
  the client side of the glyph cache — for the reason §7g gives.

  Beneath it, a rasterised-UI cache declares an **irreducible reserve**
  (`CacheBudget::with_reserved_floor`, `tairix_reclaim::UI_CACHE_RESERVE_BYTES`)
  that *no* band takes, severe and critical included. Growth reads it too, so
  the reserve is fillable rather than merely keepable: a cache that may hold a
  mebibyte but never re-admit after a theme change would decay to uselessness.
  It is one mebibyte, clamped by each cache's own display- or RAM-derived
  ceiling, so it does not scale with the machine and cannot describe bytes a
  cache could not hold — the ceiling is what scales; the reserve only says how
  little is too little. Every desktop UI cache declares it; no kernel cache
  does, because those are speculation all the way down.
- **`ramzip` handoff and escalation.** `ramzip_handoff` fixes the
  `plans/SWAPSWAPSWAP.md` ordering: no compression at normal/mild; at
  moderate, compression of cold anonymous pages may start only once
  clean and transform cache are drained (reconstructable clean cache is
  cheaper than encrypted compressed anonymous storage); at severe
  `ramzip` owns cold-anonymous policy; at critical speculative work
  stops and `escalation` owns the next step. `escalation` is the
  deterministic answer when reclaim cannot help: reclaim caches while
  any remain, then hand off to `ramzip` (moderate/severe), then the VM
  pressure policy (critical). These are the seams the SWAP3 stage binds
  to when the `ramzip` store lands.
- **The consumers.** Every kernel cache samples the gauge at the head of
  each operation that touches it: the band's targets are applied (data
  before metadata, every evicted buffer zeroed) before the cache is read,
  and admission is bounded by the same figures — the volume is always still
  served straight from the driver.
- **Reclaim reaches a cache in use or not** (`tairix_kernel_core::reclaim`).
  Each cache registers its pools with `MemStats::register_cache`: the books,
  the budget the targets are cut from, and the `CacheCell` its entries lie
  behind. Two things take entries back through it:
  - *A deeper band.* The gauge's observer flags the reclaimer's queue
    (`MemStats::reclaim_waitq`, the system's `RECLAIM_WAITQ`) whenever the
    band moves anywhere but to normal, and the reclaimer kthread
    (`tairix_kernel::reclaim_service`) brings every listed cache down to its
    target, in the reclaim order. It goes round again while the band it
    finds at the end is deeper than any it shrank for, so a wake spent on a
    wait inside the pass is not lost. If it cannot be started it says so
    (event 4222), and a cache is still shrunk as it is next used and as draws
    want its memory.
  - *A draw for a process that the machine could not spare* (§7c). It takes
    back what it was short of, or 256 KiB where that is less so that a run of
    small draws makes one pass for many, and is tried again.
- **What asking for memory may cost the others is bounded.** Any program can
  ask, so nothing is taken unless the machine is short of frames, nor unless
  the caches hold enough to make up the difference: a request nothing could
  meet is refused having cost no one anything. What is taken goes in the
  reclaim order, every pool of a class giving the same share of what it holds,
  its least recently used first, so no volume's cache is emptied to spare
  another's.
- **A cell is a leaf lock, held only while entries are looked up, kept or
  dropped.** No driver or device is called under one, so reclaim waits for
  neither a slow disk nor one that has stopped answering, and no memory is
  drawn for a process under one. Reclaim takes a mebibyte at most per hold and
  may be preempted between two.

## 7i. The ARXFS transform cache (SMART3)

The transformation cache (`plans/SMARTRAM.md` SMART3, section 6.2)
retains the expensive intermediate form ARXFS produces on every read of
a compressed cluster: the verified, decrypted, decompressed cluster
plaintext. Without it, each read that touches a compressed cluster pays
the full pipeline — a device read, an AEAD decrypt, and integrity checks
per stored block, then a whole-frame decompression — once per *call*;
with it, once per *cluster*.

- **A driver seam, a kernel implementation.** The ARXFS driver stays
  kernel-independent: it exposes the `ClusterCache` trait
  (`tairix_drv_fs_arxfs::ClusterCache`) and consults an injected
  implementation only in its serving read path. The production
  implementation is `tairix_kernel::transform_cache::TransformClusterCache`,
  installed by the boot path on both mounted volumes (`system_mount`
  for the read-only `/System` volume, the unlock path for the writable
  root) via `ARXFS::set_cluster_cache`, behind the cell reclaim reaches it
  through (`SharedClusterCache`, §7h). The driver-store server's own
  read-only window on `/System` shares the `/System` mount's, so a bundle
  devmgr's scan or a driver load
  decompressed is served to the other from the one copy. A hit lends the
  plaintext to the driver (`ClusterCache::lend`) rather than returning it,
  which is what lets it stay behind its lock.
  A volume without a cache
  behaves exactly as before, and the integrity passes (scrub, check,
  rescue) never consult it — they exist to verify the on-disk bytes.
- **Complementary to `CachedFs`, not duplicate.** `CachedFs` (§7g)
  retains page chunks of *served* plaintext, keyed by file and offset;
  the transform cache sits below the driver's read path, keyed by the
  cluster's stored physical run, and covers what `CachedFs` cannot: a
  `CachedFs` miss, a read of a file too large to stay resident, and
  the same cluster reached through a second path — each of which
  otherwise re-runs the whole transform per call.
- **Classified, budgeted, pressure-governed.** The cache declares a
  `CacheCandidate` (class `TransformCache`, owned by the volume's
  stable per-boot mount handle, expensive to rebuild, decrypted user
  data, source-mutation invalidated, droppable) through the §7g
  admission gate — a refusal poisons it from birth and the driver keeps
  serving. Entries are LRU-evicted against a `CacheBudget`, admission
  obeys `growth_permitted`, and every operation first applies the
  band's `shrink_target`: the class is preserved at mild pressure and
  drained to zero from moderate on, before `ramzip` is handed anything
  (§7h). A cluster the heap cannot index is not retained — its copy and
  index room are had before anything is evicted for it or charged — and
  room the indexes keep beyond their entries goes back to the heap at the
  first operation above normal pressure. A cache the heap cannot build at
  all — its ledger, or the cell it lies in — refuses the
  mount it was for rather than aborting the kernel.
- **Coherent by construction.** Entries are keyed by the cluster's
  first stored physical block and carry the run length. Every block
  free in the driver funnels through one choke point, which invalidates
  the covering entry *before* the block can be recycled; a transaction
  rollback (whose frees bypass that choke point) purges the whole cache;
  a defective entry that would stall the read loop fails the read closed
  (`DeviceFault`) instead. Reflink-shared clusters are only invalidated
  when their stored run is actually freed — a surviving referrer keeps
  the (still identical) plaintext.
- **Secret hygiene.** The plaintext is user data, decrypted when the
  volume is encrypted: every buffer is volatilely wiped
  (`zeroize`) when its entry is invalidated, evicted, replaced, purged,
  or torn down, and the driver wipes its own transient frame and
  plaintext scratch on every path of the cluster read, clone, and
  decompose routines.

## 7j. The semantic application-launch cache (SMART4)

The semantic app/runtime cache (`plans/SMARTRAM.md` SMART4, section 6.3)
retains the result of the one shared application load gate
(`lib/appload`) for bundles on the immutable read-only system stores
(`/System/Commands`, `/System/Applications`, `/System/Services`): the
parsed signed `AppInfo` manifest, the content-hash and
syscall-interface-hash verdicts, the
dynamic-loader library policy decisions, and the validated `rxe`
entry-point image — one `LoadedApp` per bundle. Without it, every launch
of a system command re-reads and re-hashes the whole bundle tree and
re-verifies its Ed25519 signature; with it, once per boot.

- **The cache is `tairix_kernel_core::launch_cache::LaunchCache`,**
  held by the `AppStore` behind the `/System`-mount readiness latch. The
  boot path that publishes the mount installs the cache's budget and the
  system pressure gauge (`AppStore::install_reclaim`, called by
  `install_system_mount` just before it resolves the latch); until then
  — and on any classification refusal — every launch is served uncached
  through the full load gate (fail closed).
- **Only immutable bundles are cacheable.** A bundle on a writable
  volume, in a user's own store, can change between launches and
  is re-verified through the full gate every time
  (`AppStore::cacheable_bundle`). The read-only stores cannot change
  within a boot, so the boot *is* the entry's generation
  (`InvalidationSource::GenerationToken`): an app or system update is a
  new volume image and a new boot, and there is no stale-entry window to
  invalidate across.
- **A launch fills it, and so does a program asked for ahead of its launch**
  (`spawn_prepare`), so that the launch waits for no disk. Nobody is waiting for
  such a load, so it begins only once the boot has found what it goes on from
  ([the key source its Supervisor window opens with](kernel.md)), reads 256 KiB at a
  time, and only once the disk has been left
  alone for 2 ms, looking at a busy one ever less often
  (`BlkIoStatsAtomic::await_quiet`). It takes the place of what was started before
  it, the services a boot starts once say, and never of another still waiting for
  its own start, which is wanted sooner; a program there is no such room for is not
  read at all.
- **A bundle is read once for everybody who wants it at the same time**
  (`launch_load::Loads`): each of many people logging in, or a launch of a program
  that is being read ahead of it. The first loads it, and the others wait for what
  that one loads and take it as they would a hit, each re-authorised for itself. A
  load that stood aside does so no longer once somebody waits for it. One that
  fails may have failed for a reason of its loader's own, so each that waited for it
  then loads the bundle for itself.
- **Those somebody waits for read one at a time**, in the order they were asked for
  (`Loading::stand_in_line`), which at a boot is the order PID 1 starts its services
  in, asked for before there is a store to read: were a step of each read in turn, the
  first would be ready no sooner than the last. A load reads at most 1 MiB before
  those behind it do. What a boot or a new device goes on from, a driver's image and
  the first folders of the driver store, is read before them all
  (`AppStore::read_first`), and the rest of that store behind the one reading then
  (`AppStore::read_next`).
- **A hit carries no caller authority.** The cached ceiling is the
  manifest request itself (the spawn path loads under the full-word
  intersection identity before inserting, making the result
  caller-independent); the per-caller capability intersection happens on
  every admit, and the spawn path re-authorises the *caller's* read of
  the entry point through the secured VFS before serving a hit — so a
  policy or grant change can never be replayed from the cache, and a
  hit and a miss produce identical load decisions.
- **Classified, budgeted, pressure-governed.** The cache declares a
  `CacheCandidate` (class `SemanticAppCache`, owned by the kernel
  app-store subsystem, expensive to rebuild, system data,
  generation-invalidated, droppable) through the §7g admission gate — a
  refusal poisons it from birth. Entries are LRU-evicted against a
  `CacheBudget` (the same kernel-heap-derived policy as §7g/§7i),
  admission obeys `growth_permitted`, and every operation first applies
  the band's `shrink_target`: shrunk to the low watermark at mild
  pressure and drained to zero from moderate on, before `ramzip` is
  handed anything (§7h). Reclaim can never make an app unlaunchable — a
  miss re-runs the gate over the intact on-disk bundle.
- **No secret content.** Entries are shared `Arc`s to signed, public
  system code (`Sensitivity::SystemData`) — never credentials, keys, or
  user plaintext — so eviction drops the cache's reference without
  wiping: a launched process legitimately holds the same image.

Two SMART4 families are deliberately **not** cached, and are recorded as
scope decisions in `plans/SMARTRAM.md`: command-resolution output
(`lib/cmdres` is a pure spelling function with no I/O — recomputing it
is cheaper than any cache, and the expensive verification behind the
winning candidate is exactly what this cache retains), and a separate
RXE relocation-preparation cache (the loader model has no separate
relocation stage; the validated image in the `LoadedApp` *is* the
cached RXE state).

## 7k. Reclaimable-cache observability (SMART9 + STRESSTEST ST1)

The reclaimable-cache subsystem is observable through its internal
counters, the existing structured logging, and — since
`plans/STRESSTEST.md` ST1 — the capability-gated System Information
queries `MEMORY_PRESSURE`, `RECLAIM_STATS`, `CACHE_LEDGERS`, and
`RAMZIP_STATS` (`CAP_SYSINFO_KERNEL`, audited): no `/proc`, no `/sys`,
and no text-scrape file. The kernel's half of the export is the one
arch-neutral memory-statistics registry
(`kernel/core::memstats::MEM_STATS`): the boot path publishes the single
system pressure gauge through it, every production cache registers each of
its pools at construction — the `CacheLedger` the exports read (lock-free
reads of saturating diagnostics) and the budget and cell reclaim takes its
entries back through (§7h) — and is refused construction when the registry
cannot list it, so no cache spends memory the reclaim decision cannot see,
and the process-global `ramzip` tier's stats
feed is installed there by the boot path
(`memstats::install_global_ramzip_stats`, reading
`ramzip::global_stats`, §7p) — reporting a truthful idle all-zero tier
until one is installed and populated.

The reclaim model has two halves (§7g), and so does the export. Only the
kernel's caches can be *measured* from outside the process holding them;
a desktop process's glyph atlases and decoded icon artwork are its own
heap, invisible to anything else. Left there the class totals would lie
— `disposable-ui`, the class reclaim starts with, would read zero on a
desktop holding megabytes of exactly that — so the userland half
**reports** what it holds, and the two sets are folded into one.

- **Counters.** Every cache instance's `CacheAccounting` (§7g) is the
  per-owner counter surface — each cache is charged to exactly one
  `ReclaimOwner`, so its ledger *is* that owner's contribution. The
  `hits` and `misses` counters are kept **per reclaim class** (each
  lookup is attributed to the class it served), so the `RECLAIM_STATS`
  export carries a genuine per-class hit ratio — the direct measure of a
  cache's effectiveness, which `sysmon`'s `caches` panel renders as its
  `hit%` column. Beside those and the split payload/metadata byte
  ledgers and the insertion/invalidation/eviction/refusal counters it
  counts: `pressure_shrinks` (forced-shrink passes that actually
  reclaimed), `teardowns` (whole-cache drains — a rollback purge, a
  poison drain), and `failures` (detected ledger/index defects). The
  pressure gauge counts entries into each band (`band_entries`, §7h).
  Counters saturate: they are diagnostics, never control flow.
- **Stable audit events.** Security-relevant failures emit one
  structured record through the boot audit sink using `kernel/mem`'s
  reserved `EventId` range (`2_000..3_000`, `reclaim_audit`):
  `RECLAIM_CACHE_REFUSED` (2000, Error) when a candidate fails the §7g
  classification gate at construction (the cache starts poisoned, its
  consumer serves uncached), and `RECLAIM_CACHE_POISONED` (2001, Error)
  when a live cache detects a ledger or index defect — a corruption-like
  event — drains itself, and disables admission. A cache reports its
  poisoning exactly once; normal operation emits nothing.
- **Closed field shape, no secrets.** Every record carries exactly
  `cache` (the fixed label `clean_fs` / `transform` / `launch`),
  `owner` (a kernel subsystem name or the owner kind `volume` /
  `task`), `owner_id` (the numeric mount handle or task id), and
  `cause` (a fixed label such as `ledger_imbalance`,
  `orphan_index_slot`, or an `AdmissionRefusal::cause`). No file name,
  cached plaintext, key, or capability token can enter a diagnostic
  record (`plans/SMARTRAM.md` section 9).
- **The wiring.** The boot paths that build the caches thread the
  `'static` audit sink through their constructors: `system_mount`'s
  `cached` helper and `install_system_mount` (the `/System` volume's
  clean and transform caches, the launch cache via
  `AppStore::install_reclaim`), and the unlock path's
  `register_writable_state` / `WritableStateSink` (the writable root's
  pair).
- **Per cache, not only per class.** A cache describes itself with one
  shared `tairix_reclaim::CacheLedger` — its label, its `ReclaimOwner`,
  its class, and a shared handle to the ledger above — and one shared
  conversion into the `CacheLedgerRecord` wire row, so a kernel row and a
  reported row cannot be spelled differently. `MemStats` exports its rows
  through the `CacheLedgers` introspection domain; `sysinfod` folds every
  row into the per-class `RECLAIM_STATS` totals with the single
  `fold_cache_ledgers` and serves the breakdown itself as
  `CACHE_LEDGERS`, so the class total is by construction the sum of its
  rows. `sysmon`'s `caches` panel renders both.
- **A process reports its own caches, event-driven.**
  `tairix_rt::cachereport` holds the process-wide set of caches and
  submits them through the ungated, self-scoped `CACHE_REPORT` operation
  — ungated for the same reason `SELF_PROCESS_LIST` is, since a process
  describes only itself, grants nothing, and reads nothing. It samples on
  each turn of the owning program's event loop, sends only when the
  sample differs from the last one sent, and offers a one-shot deadline
  for a change the rate limit suppressed. An idle process arms nothing:
  its last report is still true, because a process that is not running is
  not changing what it holds. There is no timer and no poll loop
  anywhere on the path.
- **A reported figure is contained as a claim.** The registry of reported
  rows lives in `sysinfod`, never the kernel, so it cannot reach
  `reclaim_class_stats` and therefore cannot steer the `ramzip` handoff
  (§7h) — structurally, not by convention. A submitted row must leave its
  origin unset and its pid zero; the service stamps both from the
  caller's kernel-attested `Origin`, keys each entry by the unforgeable
  process-instance id so a recycled pid inherits nothing, replaces rather
  than accumulates, expires an instance that is gone, derives its
  reporter capacity from the machine's RAM, and emits no audit record on
  that ungated path (which would otherwise hand every process a way to
  write the hash-chained journal). Every row carries its origin and
  `ReclaimClassRecord::self_reported_bytes` carries the claimed share of
  each class total, so a reader always sees what is attested and what is
  claimed.

## 7l. Cross-cache integration and benchmark evidence (SMART10)

The per-cache suites (§7g–§7j) each prove one cache against its own
gauge; the SMART10 integration suites prove the *system* behaviour the
plan binds, over **one** shared gauge:

- **`kernel/core/src/reclaim_integration_tests.rs`** drives the
  production `CachedFs` and `LaunchCache` from a single simulated
  free-memory source through the full band order: mild refuses growth
  while clean data survives, moderate drains the semantic and clean
  classes while hot metadata is preserved, severe forces every class
  to zero, and both caches keep serving correctly from their backings
  throughout. The `ramzip` handoff is computed over the caches'
  *combined* clean+transform residue (held while any remains, open
  once their own next operations drain it, never at critical — where
  `escalation` yields the VM policy), the reserve floor is shared and
  admits nothing, and a file mutated while the caches were drained is
  never served stale after recovery.
- **The thrash scenario** flaps the free reading inside the mild
  band's hysteresis window: the band holds (`band_entries` does not
  grow), neither cache oscillates between rebuild and reclaim (the
  insertion counters stay flat and the refused re-admissions are
  counted), and one genuine recovery above the exit watermark rebuilds
  once — churn is detected through the §7k counters and reduced to
  zero rebuilds by the hysteresis plus outside-normal admission
  refusal, with no new mechanism.
- **The layered stack** is proven in
  `kernel/tairix-kernel/src/transform_cache_tests.rs`: `CachedFs`
  wrapping a real ARXFS volume whose read path consults the installed
  `TransformClusterCache`, both on one gauge — a filesystem-cache hit
  never reaches the transform layer, and moderate pressure drains both
  layers on their own next operations while the volume still serves
  correct bytes through the full decrypt/decompress pipeline.
- **Benchmark evidence** (`plans/SMARTRAM.md` section 14) is the
  work-avoided form: the integration suite's bench test asserts
  deterministically that a warm pass performs zero driver reads and
  zero load-gate runs (the retention policy's entire benefit), and
  prints wall-clock estimates for the warm and cold passes —
  explicitly estimates for threshold tuning, never guarantees or
  assertions. The shared test fixtures live once:
  `kernel/core/src/test_pressure.rs` (the controllable gauge source)
  and the bundle-verification helpers in
  `kernel/core/src/test_bundle.rs`.

On the live system, the memory soak (`tests/integration/memsoak_qemu_aarch64`)
ends by filling the kernel's caches and reserving more than is free: what they
can make up must be met, and a request past all there is must be refused and
leave them standing. A dedicated in-guest pressure-band vertical is deliberately
not built: the band arithmetic is pure and host-proven.

## 7m. The whole-disk block cache (SMART11)

`kernel/tairix-kernel/src/block_cache.rs` is the block-level LRU cache
under the entire mounted storage stack (`plans/SMARTRAM.md` SMART11):
each disk is wrapped in a `BlockCache` of its own **before**
the block-sharing layer (`shared_block::SharedBlock`), the boot disk by the
boot path and a removable one by the volume service as it connects it. So every
window onto the disk — on the boot disk the `/System` driver-store window, the
encrypted-root unlock window, and the writable-root window, on a removable one
each volume's — reads through one
coherent cache of recently used device blocks. They are kept in **pages** of
the disk, each a page of memory and one index entry with a note of which of its
blocks have been read: what is let go is memory the machine has again, and a
4 KiB request on a disk of 512-byte blocks is one look-up. It complements the
layers above rather than duplicating them: `CachedFs` (§7g) retains
served plaintext per volume and the transform cache (§7i) retains
decompressed cluster plaintext; the block cache retains the raw device
blocks underneath both, so their misses — and every consumer with no
higher cache (partition-table walks, driver-store scans, ARXFS
metadata block reads) — avoid a device round-trip that parks the
calling task across a completion interrupt.

- **Classification and budget.** Classified through the §7g gate as
  `CleanFileData` (clean, rebuildable, one bounded device read),
  owned by its disk's kernel subsystem (`boot_block_device` or
  `removable_block_device`), treated as user
  data (the disk carries the user volume), droppable, and
  precisely invalidated by the device's single serialised writer. A
  refusal — or a block size no device may present —
  poisons the cache from birth: every operation passes straight
  through to the device (fail closed). Bounded by the same RAM-derived
  `CacheBudget` as the volume caches, each page costing it whole however few
  of its blocks are cached.
- **Pressure.** Every operation first applies the band's forced-shrink
  target for the clean-file class (§7h): shrunk to the low watermark
  at mild pressure and drained to zero from moderate on, before any
  `ramzip` handoff; growth is bounded by the same target and never reaches
  the reserve. The blocks lie in a cell apart from the device, so they are
  taken back while it is slow or has stopped answering, and a removed disk's
  go at once. What a read may keep is asked for again where the band
  deepened while its device was waited on.
  Inserts over the hard limit evict least-recently-used
  pages down to the low watermark (hysteresis). A page the heap cannot
  index is not retained — the read is served all the same, and nothing is
  evicted for it — and room the indexes keep beyond their entries goes
  back to the heap at the first operation above normal pressure.
- **Coherence.** The cache sits on the device side of the sharing
  lock, so it observes every operation any window issues, serialised:
  a successful write brings the cached pages it covers up to date
  (admitting no new one), a failed write invalidates the
  range (the device state is unknown — fail closed), and a discard
  invalidates its range.
- **Request size is not an admission rule.** A filesystem that
  coalesces its reads into whole contiguous runs (`ARXFS`'s 64 KiB run
  window) is exactly the caller whose repeats must be served from RAM,
  so a wide read is retained like any other. Only a request the cache
  could not hold without evicting itself — wider than the low watermark
  it evicts down to — streams through uncached, a bound that scales with
  the machine rather than a hand-picked length.
- **Sequential readahead.** A cold load — a program image, a bundle, the users
  database — would otherwise cost one device round-trip, one submit/park/wake
  on virtio or EMMC2, for every run the filesystem asks for. A miss that reads
  on from where a stream had got to is read with a bounded window ahead of it,
  in one device request, and what follows is a hit. The window ramps from
  32 KiB to 256 KiB, doubling at each such miss — bytes, not blocks, so a
  512-byte-sector SD card is streamed in the same 256 KiB commands as a
  4 KiB-sector disk — and is clamped to the budget's low watermark, so a
  window never evicts its own head, and to the device end. The ceiling
  bounds what the cache *guesses*, not what it keeps.

  *Many streams at once.* A filesystem reads its own maps between two runs of a
  file, and several files are loaded at a time, so a stream is known by how far
  the disk had been asked for it, never by being the request before. The cache
  follows as many as its budget holds widest windows of, eight at the least and
  1024 at the most, letting go of the one read longest ago.

  *Whole pages.* A miss of 32 KiB or less is widened to the pages it lies in: what
  is kept is kept by the page, and a filesystem's map nodes lie several to one.
- **Reading about a miss.** A filesystem's own maps lie together and are read a node
  at a time in no order to follow, ARXFS's downward from the volume's end, so each
  would cost a command. A miss of a page or less that no stream leads to is therefore
  read with the 64 KiB stretch of the disk it lies in, where it is within 128 KiB of
  one of the latest 32 asks. A command to an SD card takes about as long for one block
  as for the stretch. The first read about a place still brings its page alone, so
  reads scattered over a large volume are not multiplied, and a cache too small to hold
  eight stretches reads nothing about any miss.

  Neither changes what a read answers, only how often the disk is asked. A wider
  read that faults, or that the heap has no room for, is read again exactly as
  asked, so a bad block nobody asked for is nobody's error; one that finds the
  disk gone is not, so its patience is waited out once. No later read is widened
  over the blocks a wider one failed over until a stream has read past
  them, and the latest sixteen such failures are remembered, so each bad place is met
  ahead of time once, not once per request.
  Prefetched blocks still pass the pressure/budget admission gate.
- **Secret hygiene.** `BufferClass::Sensitive` reads and writes (key
  slots, credentials) bypass the cache entirely *and* erase any cached
  copy of their range, the blocks beside it in its page still served, and no
  read is widened over those blocks again, so no
  credential-bearing block is ever retained, not even for lying beside one that
  was asked for. Sixteen such spans are told apart, and past that the two nearest
  are taken as one, blocks between them included: none is ever forgotten. Every
  released page is volatilely wiped (invalidation,
  eviction, pressure shrink, poisoning, teardown).
- **Observability.** The §7k ledger/counters and audit events apply
  unchanged: the cache label is `block`, a classification refusal
  emits `RECLAIM_CACHE_REFUSED` (2000), and a detected ledger/index
  defect emits `RECLAIM_CACHE_POISONED` (2001) exactly once.

The host suite (`kernel/tairix-kernel/src/block_cache_tests.rs`)
proves classification, hit/miss/insertion accounting (a hit is shown
never to reach the device by corrupting the backing store),
write-through coherence, failed-write and discard invalidation,
sensitive-class scrubbing, the budget-bounded admission of a wide read
(a 64 KiB run retained and its repeat served without a device request,
against a request the budget cannot hold streaming through),
sequential readahead (a streaming read collapsing to a handful of device
round-trips at 512-byte and 4 KiB sectors alike, a file still read ahead of with
its filesystem's maps read between its runs and with other files read beside it,
a small read widened to its pages, maps read a node at a time costing a command a
stretch, only the latest asks looked near, nothing read about a lone miss nor by a
small cache, byte-correctness,
prefetch-served-from-cache, no window ahead of random access, no read widened
over a block handled as sensitive,
a window clamped to what the budget retains,
coalesced-fault fallback, and each of several bad blocks read once ahead of
time rather than once per request), LRU eviction with
hysteresis, per-band growth/shrink/drain enforcement with recovery,
zero-backing refusal, a page the heap cannot index served from the device
and not kept, uncacheable-geometry poisoning with the device still
serving, the closed audit field shape, wipe-in-place, a page held in part
served only where it was read, and, against a model of the disk at every block
size, that every read answers what the disk holds and every block kept is its
own.

## 7n. The encrypted compressed anonymous-memory tier (`ramzip`)

`plans/SWAPSWAPSWAP.md` — a near-zero-idle-cost, encrypted, compressed,
RAM-resident tier for cold anonymous pages, sitting *before* any
optional block swap in the pressure order:

```text
active RAM → ramzip → optional encrypted block swap → VM policy
```

It is a compressed memory tier, not magic extra RAM and not persistent
swap; the §7b block-swap layer is independent and shares neither key
nor metadata format with it.

- **Eligibility fails closed** (`ramzip::eligibility`). Only cold,
  unpinned, CPU-only anonymous user pages qualify; kernel stacks,
  interrupt stacks, page tables, DMA buffers, device memory, driver
  rings, crypto-key storage, credential metadata, sensitive or
  latency-critical pages, and pages of *unknown* role are refused with
  a typed reason. A mapping-flag defence (`NO_CACHE`, `DMA_COHERENT`, and
  the `DMA` mark every DMA buffer's mapping carries in a page-table bit the
  port leaves to software) backs the classifier in depth for device memory
  and every DMA buffer, a snooping device's ordinary cacheable one included.
- **Process pinning is the "pinned" attribute's source**
  (`mem_pin`/`mem_unpin`, `plans/STRESSTEST.md` ST2). A process holding
  `CAP_MEM_PIN` may mark its entire anonymous memory — current and
  future — as pinned, and the per-task registry's `is_pinned` mark is
  the one pin decision a candidate's owner is judged by, so a pinned
  process's pages carry the refusing `pinned` attribute above, and its
  `lib/rt` heap gives back no page it has mapped. The
  exemption is bounded by the `pinned-memory-bytes` limit (see
  [resource limits](resource-limits.md)) — the derived per-boot default
  grants one eighth of discovered RAM per process — never inherited
  across spawn, cleared on exit, and observable as the `pinned_bytes`
  aggregate in `RAMZIP_STATS` / `stats:mem/pinned`.
- **Derived capacity, no eager reservation** (`RamzipCaps`). Minimum
  guarantee `max(1% RAM, 64 MiB)` (clamped to the hard cap), soft cap
  10%, hard cap 25% — all fractions of discovered RAM, enforced per
  band (soft at moderate pressure, hard at severe, zero elsewhere).
  Construction allocates nothing: idle cost is one empty struct.
- **Compress, then seal.** A page is compressed through `lib/compress`
  first and only then sealed with `lib/crypto` AEAD under the tier's
  own per-boot [`SealKey`]/[`NonceSequence`] (§7b's shared `seal`
  primitives). The associated data binds the entry's identity (space
  id, page number, mapping flags), so replay against any other page,
  space, or permission set fails authentication. A page that does not
  compress below the acceptance bound (`PAGE_SIZE` minus sealing
  overhead minus the fixed per-entry metadata bound) is refused, never
  stored raw. Every plaintext temporary is zeroed on all paths, and
  the freed frame is scrubbed before it returns to the allocator.
- **Pressure integration.** Compression runs only where the §7h
  `ramzip_handoff` gate opens (moderate band with clean+transform
  caches drained, or severe), and never pushes free memory to the
  *decompression floor* (the §7h reserve plus fixed fault-in headroom):
  the tier can always restore what it holds. Refusals are typed
  (`CompressRefusal`) and feed the deterministic `escalate_refusal`
  policy (reclaim caches first; at moderate-or-deeper with caches
  drained, the VM policy owns the next step).
- **Move-only restore.** `fault_in` authenticates, decrypts,
  decompresses into a fresh frame, remaps with the original flags, and
  deletes the blob. Authentication or decode failure returns **no
  plaintext**: the (zeroed) frame is returned and the loss audit-logged
  once (events 2002/2003). The entry stays, charged and marked lost,
  until its range is released, and every later restore of the page —
  demand, cluster or warm — reports `FaultError::Lost`: with the entry
  gone the page would read as never written, and its next touch would be
  handed a zeroed frame in place of the data. A lost entry is never a
  cluster or warm candidate. The kernel ends the process the page
  belongs to, as its own touch of the page would.
- **Accounting is checked and tamper-independent** (`RamzipLedger`).
  Global and per-task books (logical/compressed/stored/metadata bytes,
  entries) with all-or-nothing checked arithmetic; releases use the
  figures charged at compression time, never a length recomputed from
  the (corruptible) blob — a regression the fuzz harness found and
  pinned. One task's share is bounded to half the active band cap.
  A ledger imbalance poisons admission (restores continue).
- **Clustering and warm-up are strictly budgeted.** After a demand
  fault, up to 8 neighbouring entries (same space, ±8 pages, sealed
  within 32 events) may be restored — only at normal pressure with
  free memory above the warm-up start watermark (§7h `warmup_start` /
  `warmup_stop` hysteresis) and the decompression floor protected;
  cluster failure never fails the original fault. A `warm_step`
  restores up to 8 entries near recent demand faults, re-checks the
  gate before every page, stops instantly on any pressure transition,
  and reports `NothingToDo` when no fault-locality evidence exists —
  cold pages stay compressed by design. Both are driven from the live
  fault path (§7r), foreground-only, so there is no warm-up daemon.
- **Thrash detection** is event-clock based and deterministic: restores
  of recently sealed entries score the owning task; over the threshold
  the tier refuses that task's pages until the score decays (halving on
  a fixed event cadence). No wall clock, no retry loop.
- **Enablement.** The tier is switched on for running tasks on every
  MMU-bearing Tier-1 port. The restartable user page-fault path exists
  (trap → restore → resume) and the referenced-bit facility (§7o) is
  live — x86_64 reads the hardware Accessed bit, aarch64/riscv64 manage
  it in software — so cold-page identification, compress-out (§7q), and
  the move-only fault-in, fault clustering, and warm-up restores (§7r)
  all run end to end. wasm32 keeps the fail-closed `Unsupported` default
  (no per-page referenced bit), so the sweep stays inert there.

Audit events (continuing the §7k catalogue, `kernel/mem` range
`2000..3000`): `RAMZIP_AUTH_FAILURE` (2002, Error) when a sealed entry
fails authentication on restore, and `RAMZIP_ENTRY_CORRUPT` (2003,
Error) when it fails metadata validation or decompression after
authenticating. Both carry numeric handles only (`space`, `page`,
`task`) — never page contents, keys, or nonces.

## 7o. Demand-paged file mappings (`file_map` / `file_unmap`)

`file_map` (`abi-v1` no. 75) maps a byte range of an open, readable,
filesystem-backed descriptor into the caller's own address space as a
**demand-paged, read-only private mapping** — the `mmap(2)` shape. It is how
a program views a file far larger than RAM (a 20 TB file on a 1 GiB machine
costs only the pages actually touched, `AGENTS.md` §26.7):

- **Reserve, don't read.** The handler validates the shape (page-aligned
  offset, non-zero length, no overflow), resolves the descriptor
  owner-checked against the kernel-trusted caller id (open for reading,
  `OpenBacking::Node` only — a resource/pipe has no positional bytes), and
  charges the extent to the caller's shared `AddressSpaceBytes` accounting
  (one budget with `mem_map` and the stacks) in the step that checks it. It then
  *reserves address space only* out of the task's file-mapping window
  (`LiveSpace`'s file `AnonWindowMap`, sized by `user_windows` §7f) and
  records a `FileRegion` — base, page-rounded length, the descriptor's pinned
  node with its authority, and page-aligned file offset. The
  mapping survives a later `fs_close`, and a rename or unlink of the file:
  it pages the node it mapped, never whatever stands at its path.
- **Fault-driven backing.** A user-mode **read** data fault is offered to
  the resident `DispatchHook::resolve_user_fault` before the fatal path
  (each port's `fault::set_user_fault_resolver`, installed beside the
  dispatch callback: the aarch64 lower-EL data-abort branch, the riscv64
  U-mode load-page-fault branch, and the x86_64 resumable `#PF` entry —
  which saves the interrupted GPRs, offers a user/not-present/read/data
  fault to the resolver, and on success restores and `iretq`s into a
  retry). The resolver attributes
  the fault to the scheduler's current task, looks up the covering
  `FileRegion`, reads the single covering page of its node as a read through
  the descriptor would — as the process's **live** identity for a descriptor
  it opened, as the captured identity of one conferred or granted, with the
  filesystem capability and the node's mode and ACL checked on every fault —
  and maps it read-only, never executable
  (`filemap::FILE_FLAGS`; a short tail page is zero-filled past
  end-of-file). That one page is
  published into the registry snapshot so the copy path sees it — one page,
  not a whole-space rebuild, which is what keeps reading an N-page mapping
  O(N) — and the task retries the faulting instruction. A **write** fault is offered through
  the same seam with the port-attested `write` verdict (aarch64
  `ESR.WnR`, riscv64 store/AMO `scause`, x86_64 `#PF` `W/R`) but is never
  *resolved*: file mappings are read-only, so it can never be made valid
  — resolving one against a resident page would retry the store into an
  endless fault storm — and the one shared hook policy sends every write
  (like every unresolvable read) down the task-kill path, so a store to a
  read-only mapping or any wild user write costs the task, never the
  CPU. The demand-grown **stack** resolver (§7c) is offered *before* this
  write-fatal file rule, for reads and writes alike — a stack push is a
  write — so a legitimate growth fault inside the task's recorded stack
  span is backed, never killed. An instruction fetch, and any other
  synchronous EL0 exception the specific handlers do not resolve — an
  illegal/unallocated instruction, an alignment fault — is never offered
  to the demand-paging resolver (retrying it would re-take the exception
  forever); the port instead routes it to a resolution-free terminate path
  (`DispatchHook::terminate_user_fault`) that kills the offending task and
  keeps the CPU alive. Only a genuinely unrecoverable *kernel* (same-EL)
  exception, or one with no running task to attribute, halts the CPU — a
  user task's own bad instruction never parks the core.
- **Fail closed, kill the task not the machine.** An address outside every
  region, a page wholly at/past end-of-file (the `SIGBUS` analogue), a
  filesystem error, a page the heap has no room to stage, a compressed page
  whose contents were lost, or frame exhaustion terminates the faulting
  *process*: the hook records exit code 139
  (`128 + SIGSEGV`), reclaims exactly what
  `exit`/signal-kill reclaim, and the port suspends it with an `Exit`
  action. The kill is audited with the stable `TaskFaultKilled` event
  (kernel/core id 4034): task id plus a coarse `fault_class`
  (`stack_limit` / `stack` / `file_region` / `anon` / `wild`), the `cause`
  the page could not be backed for (`invalid` for the program's own access,
  `no_memory`, `unreadable`, `lost`), and a
  non-leaking `fault_offset` locality bucket (`null_page` /
  `below_stack_guard` / `region` / `in_region` / `wild`), never the raw
  address — so a crashing program
  is visible on the system log, not only via its `wait` status, and a kill
  for want of memory never reads as a bug in the program. A thread a death
  was owed to while its fault was being resolved — a kill landing while it
  waited on a release or a slow disk — dies of that death at the fault's
  boundary, with that death's status, and is not recorded as a crash. A miss
  *inside* memory the task legitimately reserved (the deterministic
  out-of-memory case — with commit accounting this should not arise for
  anonymous memory, since `mem_map` fails first, but the kernel still
  reports it honestly) is `fault_class=anon`/`file_region`/`stack` with
  `fault_offset=in_region`, **never** the misleading `wild`, which is
  reserved for an address outside every mapping. A fault
  with no attributable task falls back to the fatal halt. A page already
  resident (a concurrent resolution) is a benign race and simply resumes.
- **Release is sparse.** `file_unmap` (no. 76) releases only the exact whole
  `(base, len)` region the caller mapped (validated against the per-task
  region table before any teardown): resident pages are unmapped and their
  frames zeroed on free, never-touched holes cost nothing, the accounting
  is credited, and the region's own pages dropped from the snapshot so freed
  pages leave it. Task
  exit reclaims resident pages through the live space's drop and the region
  records through the registry withdraw.
- **The kernel copy path resolves misses too.** A syscall buffer inside an
  untouched mapping works without pre-touching, in either direction
  (`write(fd, mapped, n)`, an answer into a fresh heap page): the copy walk
  stops at the first missing page (`UaccessError::NotMapped`, naming the
  page, the range's end and the direction), and the one fault-aware copy
  (`KernelSyscallHandlers::copy_user`, under `copy_in_user` and
  `copy_out_user`, which every handler that reaches user memory uses)
  backs it and every later page the copy needs (`uaccess::next_unmapped_page`
  finds them, stopping where the copy would refuse a page anyway) before
  running the copy again, so a buffer of any length costs two runs rather
  than one per page. Every page goes through `back_user_page`, the one
  resolver chain the hardware fault path also uses: stack growth (§7c), the
  compressed tier before plain anonymous memory (which would zero-fill over
  a parked page), then file backing for a read only, since file mappings
  are read-only. The registry guard is released around each resolution, and
  the copy may back every page it spans twice before it gives up, which
  rides out one round of reclaim. Only the hardware path runs direct
  reclaim first: a copy reaches the pages it has passed through the
  kernel's own map, which marks none of them used, so reclaim there would
  take back the buffer being filled.
  A page that cannot be backed answers what kept it unbacked, so a caller
  can tell its own mistake from the machine's state: `BadAddress` for a
  page no mapping of the caller's covers (and for a write into a file
  mapping), `OutOfMemory` for one the machine had no memory for or that
  left again before the copy could use it, `DeviceFault` for a file page
  the storage could not supply, and `MediumError` for a compressed page
  whose contents were lost — which also ends the process as its own touch
  of the page would: the fault is recorded and the death lands as the call
  returns. aarch64, riscv64, and x86_64
  all resolve faults today and pass their `user_windows` file window at
  spawn; wasm32 has no user-fault source and reserves nothing.
- **Tested.** `kernel/mem` `filemap` engine tests (fill/zero-tail/W^X/
  scrub-on-error, sparse release), `LiveSpace` file-region tests
  (reserve/fault/read-back/release, fail-closed coverage checks, drop
  reclaim), `kernel/core` handler + resolver tests (shape/fd/limit
  refusals, exact-match unmap, page read at the right file offset, EOF and
  foreign-task refusal, benign-race fold), the `copy_in_user` and
  `copy_out_user` resolve-retry tests (miss offered + bounded, outside-region and
  resident-page behaviour, every untouched page backed before one more run,
  the errno each cause answers, a write into a file mapping reading
  nothing, a lost page ending the process), the fault-kill audit test
  (`cause` included, and no crash recorded for a death that overtook the
  fault), per-port fault
  classification tests (aarch64 `is_write_data_abort`, riscv64
  `is_load_page_fault` / `is_store_page_fault`, x86_64
  `is_user_data_fault` / `is_resolvable_user_fault` + resolver-slot
  round-trip), dispatch-core fault-forwarding tests (including the
  write-fault-is-terminated regression), and the `lib/rt` wrapper
  marshalling tests. The QEMU end-to-end verticals
  (`tests/integration/file_map_qemu_aarch64` / `…_riscv64`, over the
  shared four-role fixture program `tests/integration/file_map_program`)
  prove the whole path live on both boards through the production
  `KernelDispatchHook`: demand-fault of the first/interior/EOF-straddle
  pages with byte and zero-fill verification, the mapping surviving
  `fs_close`, an untouched mapped page handed to `fs_open` as its path
  buffer (the copy-path proof), sparse `file_unmap`, a wild read after
  unmap fault-killed with exit 139, and a store to the resident read-only
  mapping fault-killed with exit 139 — each observed by a parent through
  the production `spawn` + `wait`.

## 7o. Cold-page identification (referenced bit + `coldscan`)

Switching the §7n `ramzip` tier on for arbitrary *running* tasks needs a
way to tell a page the task still uses from one it has abandoned, so
compression relieves pressure instead of evicting a hot page straight
back into a fault. That is a page-replacement referenced-bit facility,
and its architecture-neutral core lands here (staged in
`plans/SWAPSWAPSWAP.md`).

- **The HAL primitive.** `tairix_arch_api::mmu::AddressSpace` gains
  `test_and_clear_accessed(vaddr)` — read *and clear* the leaf's
  per-page referenced (accessed) bit, returning whether it had been set,
  and invalidate the page's TLB entry so the next access re-sets it — plus
  an honest `access_tracking()` declaration (`AccessTracking::Supported`
  / `Unsupported(reason)` / `Pending(reason)`, the same honesty discipline
  as memory tagging and side-channel mitigation). The
  default is fail-closed: a port that does not maintain a referenced bit
  declares it non-`Supported` and `test_and_clear_accessed` returns
  `MapError::Unsupported`. The MMU conformance vertical
  (`mmu::conformance::run_all`) checks the declaration is honest — a
  non-supported port must carry a non-empty justification and must fail
  the primitive closed rather than fabricate an access verdict.
- **The scanner.** `kernel/mem::coldscan::ColdPageScanner` is the classic
  **second-chance (clock)** page-replacement scan built on that primitive
  (Corbató, 1968). It keeps one clock hand per space, and each `Sweep`
  moves it on over the live pages of a window from where the last sweep
  stopped, reading and clearing each page's referenced bit: a page found
  *set* was touched since the hand last passed and gets a second chance; a
  page found *clear* went untouched for a whole revolution and is cold. A
  sweep visits at most its budget of pages and none twice — a second visit
  would read the bit the first cleared — so its cost follows what the
  caller asks for, never the size of the space. It walks the space's
  ordered page map from the hand, allocates nothing, and hands its cold
  pages over in caller-sized batches. On a port whose `access_tracking`
  is not `Supported` a sweep is refused with `ColdScanError::Unsupported`
  and the tier reclaims nothing there: a false-cold classification would
  cause the very thrash the tier avoids.
- **Per-port state.** Three of the four Tier-1 ports are live and declare
  `Supported`; wasm32 stays fail-closed by construction.
  - **x86_64**: the hardware always sets the Accessed bit (PTE bit 5) and
    never clears it (Intel SDM Vol 3A §4.8), so `test_and_clear_accessed`
    walks to the 4 KiB leaf, clears bit 5 atomically (so a Dirty bit
    another CPU's walk sets meanwhile is kept), and `INVLPG`s the page — no
    software fault path. `flags::ACCESSED` is the single definition of
    bit 5.
  - **aarch64**: the Access Flag (AF, descriptor bit 10) is
    software-managed — the port leaves `TCR_EL1.HA` clear, so on every
    part an access to a valid leaf whose AF is clear raises an Access-Flag
    fault. `test_and_clear_accessed` clears AF (+ TLBI); the
    synchronous-exception path (`is_access_flag_fault` →
    `paging::set_accessed_flag_in_active`) sets AF back on the faulting
    leaf with no TLBI — an entry that faults on its Access flag is never
    cached — ordered by `dsb ishst`, and retries. A leaf another CPU's
    fix-up set first is retried as it stands, not sent to the fault
    resolver. Both data and instruction aborts, from either EL, are
    handled; an address no valid leaf covers falls through unchanged (fail
    closed).
  - **riscv64**: the Accessed bit (A, PTE bit 6) is likewise
    software-managed — RISC-V leaves A/D *update* implementation-defined
    (a Svade part faults, a Svadu part updates in the walk).
    `test_and_clear_accessed` clears A atomically (+ `sfence.vma`), so a
    Dirty bit a Svadu walk sets meanwhile is kept; the trap path
    (load/store/instruction page fault → `paging::retry_granted_fault`
    with the `AccessKind`) sets A (and D for a store) back **only** on a
    valid leaf that permits the access from the faulting mode — a genuine
    permission fault (same `scause`) is never masked, and with `SUM` clear
    no user page permits an S-mode access — and retries. On a Svadu part
    the A/D fault never fires.
  - **The fix-up takes no lock** on either software-managed port: `unmap`
    or the scanner may be changing the same leaf on another CPU. Every
    software access to a live table is therefore atomic
    (`tairix_arch_api::frames::descriptors`), and the bit is set only by an
    exchange from the descriptor the walk read (`frames::Leaf::set_while`):
    a leaf unmapped, remapped or re-permissioned meanwhile is judged afresh
    and never written back, which would restore a mapping to a frame its
    space no longer owns. A table is linked with `frames::LINK_ORDERING`
    and followed with `frames::WALK_ORDERING`, so a walk sees a fresh
    table's zeroed entries. `kernel/arch/api/tests/loom.rs` checks both
    halves over every interleaving (`cargo xtask loom`).
  - **wasm32** keeps the fail-closed default permanently: the browser
    sandbox exposes no per-page referenced bit.
  The `HostPageTable` double models the bit in software, so the scanner is
  fully host-tested on every target.
- **Tested.** `kernel/arch/api` mmu conformance (honest declaration,
  fail-open rejection), `kernel/mem::coldscan` host tests (untouched
  pages are cold up to the limit, a referenced page gets a second chance
  and the cleared bit makes a still-idle page cold next revolution, the
  hand keeps its place across sweeps and wraps back to where a sweep
  began, a sweep over an all-hot space visits only its budget, no page is
  visited twice even across batches, an ineligible page keeps its bit,
  pages outside the window are never visited, and a backend without a
  referenced bit fails closed), the
  per-port paging host tests (the clock round-trip and the AF/A
  fault-fix-up + permission gating on aarch64 and riscv64), and a QEMU
  vertical run on every live port — the referenced-bit vertical
  (`tests/integration/accessed_vertical`). It drives the full clock
  transition on real (emulated) hardware — a fresh mapping's bit, a clear
  making the page read cold, a genuine access re-setting it (through the software fault path on aarch64/riscv64,
  proven because the aarch64 run is pinned to cortex-a72, without HAFDBS, and the
  riscv64 run pins `svade=true,svadu=false`), and a re-access after the
  next clear — plus the misaligned / unmapped fail-closed rejects and the
  `Supported` declaration.

## 7p. Live tier wiring (global pool, fault-in, boot install)

The §7n mechanism is wired into the running system as a single
**process-global** pool (`kernel/mem::ramzip::global`, an
`OnceCell<SpinLock<Ramzip>>`): one instance, keyed by `(space_id, page)`
with a per-task ledger and total-RAM-derived caps, matching how the tier
was designed (per-task fairness across one shared pool, not a tier per
process). The global free-memory decompression-floor check on every
`compress_out` upholds the reserve invariant, so the per-space band caps
are a fairness bound rather than the safety bound.

- **Ownership.** `kernel/mem::LiveSpace<P, M>` (the retained per-task live
  address space) carries a `space_id` (a monotonic id, PID-style) and its
  own `ColdPageScanner`, and exposes two object-safe `LiveUserSpace`
  operations that take the tier lock explicitly: `ramzip_fault_in`
  (move-only restore; `Fatal` on authentication/decode/OOM — fail closed,
  audited, no plaintext) and `ramzip_reclaim` (candidate set = resident
  *placed-anonymous* pages the heap-window allocator proves anonymous;
  `ColdPageScanner` decides cold, failing closed on a non-`Supported`
  backend; the tier's own gates admit). Releasing an anonymous range purges
  the tier's copies of its pages (`Ramzip::purge_range`), so none is restored
  into whatever is mapped there next and none keeps its charge, and
  `LiveSpace::drop` purges the global tier of the dead space's entries (no
  leak of RAM or ledger charge).
- **Fault path.** `kernel/core::resolve_user_fault` offers
  `resolve_ramzip_fault` **before** the anonymous handler — a compressed
  page is reserved anonymous memory the anon handler would otherwise
  re-zero — and republishes the restored page to the registry snapshot as
  the anon path does. `Fatal` terminates only the faulting task; `NoEntry`
  (or no installed tier) falls through.
- **Boot install.** `init.rs::install_ramzip_tier` brings the tier online
  in the CSPRNG-reserve-seed success branch: caps from discovered RAM, the
  per-boot key drawn from the seeded reserve through a
  `RandomReserve → seal::EntropySource` adapter, fail closed (a failed draw
  leaves no tier, and the compressed path stays inert). The `RAMZIP_STATS`
  feed is registered by `memstats::install_global_ramzip_stats`.
- **Tested.** `kernel/mem::ramzip::global` stats projection tests and the
  `LiveSpace` live-wiring tests over `HostPageTable` (which is
  `Supported`): compress→fault round-trip restoring exact bytes,
  placed-anonymous-only candidate selection, Normal-pressure refusal,
  `NoEntry` fall-through, `want`-budget honouring, and a frame-neutral
  reclaim+fault cycle.

## 7q. Compress-out trigger (foreground direct reclaim)

The compress-out half is driven by **foreground direct reclaim**: TAIRiX
compresses cold pages out at demand-fault time, in the faulting task's own
context, exactly as a general-purpose kernel reclaims on the page-allocator
slow path. There is no separate reclaim daemon to schedule or wake — the
moment a task is about to commit another frame is precisely the moment to
free some, and making the *faulting* task reclaim its *own* cold pages
charges the cost to whoever is driving pressure (per-task fairness,
`plans/SWAPSWAPSWAP.md` sections 6, 10).

- **The trigger.** `kernel/core::resolve_user_fault` calls
  `KernelSyscallHandlers::ramzip_direct_reclaim` once, before it resolves
  the fault (so freed frames are available to back it). The step samples
  the shared pressure gauge (`memstats::MEM_STATS.current_pressure`) and
  asks `pressure::ramzip_reclaim_batch(band)` for a bounded page budget:
  **zero at normal/mild** (cheaper cache reclaim owns those bands) and
  **zero at critical** (escalation hands off to the VM policy, not more
  compression), **32 pages at moderate** and **128 at severe**. A zero
  budget returns after a single gauge read, so the fault path pays almost
  nothing off the compression bands.
- **The template.** The task's compression template is built from facts
  the kernel owns: a **pinned** task (`aspaces.is_pinned`) yields nothing
  (its pages must stay resident) and a **real-time** task
  (`sched.sched_class(..).is_realtime()`) is latency-critical and never
  compressed. Ordinary anonymous-heap sensitivity is covered by the tier's
  eligibility gate — kernel secrets never live in a task's placed-anonymous
  window.
- **Bounded, fail-closed, never a spin.** The sweep compresses at most the
  band's batch of the faulting task's cold placed-anonymous pages through
  `LiveSpace::ramzip_reclaim`, and visits at most
  `pressure::ramzip_scan_budget(batch)` pages (four per page asked for)
  to find them: the space's clock hand moves that far per triggering
  fault and the next fault carries on from there, so a working set that
  is all hot costs a bounded step, not a walk of every resident page. A
  port with no referenced bit is refused before any page is visited. The
  tier's own gates (handoff ordering against
  the clean+transform `reclaimable_residue`, caps, per-task share,
  decompression floor, eligibility) decide what is actually admitted; a
  refused page stays resident. Nothing loops or retries — one bounded pass
  per fault.
- **Snapshot republish.** A sweep that compressed any page freed its frame
  and dropped its PTE, so the registry snapshot is re-frozen once
  afterwards (several pages changed at once), the batched analogue of the
  per-page republish `resolve_ramzip_fault` does on restore, keeping the
  copy path from ever reading a freed frame.
- **Live on every MMU-bearing port (§7o).** x86_64, aarch64, and
  riscv64 all declare `AccessTracking::Supported`, so the cold-page
  scanner sees genuinely idle pages and direct reclaim compresses cold
  anonymous pages out end to end on hardware; wasm32 keeps the
  fail-closed `Unsupported` default, so the sweep stays inert there. The
  trigger, policy, template, residue gate, and snapshot republish are
  port-agnostic — a port needs no per-port change once its referenced
  bit is live. `HostPageTable` (also `Supported`) exercises the whole
  path in host tests.
- **Tested.** `pressure::ramzip_reclaim_batch` band mapping (zero off the
  compression bands, severe reclaims harder than moderate, non-zero only
  where the handoff opens), `memstats::current_pressure` (none until the
  gauge is created, then the one shared gauge) and
  `memstats::ramzip_reclaimable_residue` (only clean-file + transform bytes,
  payload and metadata), `pressure::ramzip_scan_budget`, the
  `LiveSpace::ramzip_reclaim` bounded step that resumes where it stopped,
  and the `KernelSyscallHandlers::ramzip_direct_reclaim`
  fail-closed no-op before the tier is installed. The end-to-end
  compress→fault behaviour the trigger drives is the §7p `LiveSpace`
  live-wiring suite.

## 7r. Fault clustering and opportunistic warm-up (live)

The §7n clustering and warm-up mechanisms are driven from the live
fault path, so a task resuming from the tier gets its working set back
without a fault per page — the read half's analogue of the §7q
compress-out trigger, and, like it, foreground-only: there is no
warm-up daemon to schedule, wake, or busy-poll. The cost is charged to
the resuming task, at the one moment it is provably using formerly
compressed memory.

- **The trigger.** After `resolve_ramzip_fault` restores the faulting
  page (§7p), and only then, it samples the shared pressure gauge once
  and — through the object-safe `LiveUserSpace::ramzip_cluster` and
  `ramzip_warm` seams — runs fault clustering around the faulted page
  and one bounded warm step over entries near recent faults. A task not
  resuming from the tier (`NoEntry`) never reaches this code, so it
  pays nothing.
- **Comfort-gated, reserve-safe.** Both restore only at normal pressure
  with free memory above the warm-up start watermark (`warmup_start` /
  `warmup_stop` hysteresis, §7h) and re-check the decompression floor
  before every page, so they never run under pressure and can never be
  the cause of renewed pressure — the §7n / `plans/SWAPSWAPSWAP.md` §11,
  §12 invariant. Clustering is bounded to ±8 pages sealed within 32
  events of the faulted entry; a warm step to 8 pages within ±64.
- **Best-effort, never fatal.** A cluster/warm restore failure never
  propagates: the original fault already succeeded. An authentication
  or decode failure is audit-logged and yields no plaintext, exactly as
  on the demand path.
- **Snapshot republish.** A warm restore remaps several pages at once,
  so the registry snapshot is re-frozen once when any page was brought
  back; the demand page's single-page delta covers the common case.
- **Tested.** The `LiveSpace` live-wiring suite over `HostPageTable`
  (`Supported`): a demand fault plus clustering restores exactly the
  contemporaneous neighbours when comfortable and nothing under
  pressure; a warm step restores near recent faults only with locality
  evidence and comfort, and stops immediately under pressure; both are
  fail-closed no-ops on an empty tier.

## 7s. Performance evidence (`ramzip`)

`plans/SWAPSWAPSWAP.md` §19 requires the tier to ship with performance
evidence, reported as estimates rather than guarantees. The evidence
lives beside the tier as host benchmark tests
(`kernel/mem::ramzip::tier::tests::bench_evidence_*`), following the
repository's established style (`kernel/core`'s `bench_evidence_*`): the
*deterministic assertions* prove the work the tier is meant to do, and
the *printed wall-clock figures* are estimates for threshold tuning. They
run over the same production shapes as every other tier test — a real
`FrameAllocator`, `SimPhysMap`, and `HostPageTable` — so the numbers
reflect the actual compress → seal → store → fault → restore pipeline,
not a stub.

- **Memory saved (deterministic).** Compressing 48 cold, compressible
  anonymous pages represents their full logical size (196 608 B) while the
  tier's accounted footprint (stored ciphertext + metadata) stays far
  below it; the test asserts *over half* is saved and observes ≈ 94 %
  (≈ 12.5 KiB stored for 192 KiB logical) on the developer host. This is
  the reason the tier exists, and it is checked, not merely timed.
- **Move-only, leak-free round trip (deterministic).** After faulting
  every page back in, no compressed entry is retained, the ledger balances
  to zero, and the frame allocator returns to its pre-compression free
  count — the write half never leaves a duplicate copy or a leaked frame.
- **Latency estimates.** Compress-out and fault-in are timed on a Pi-class
  2 MiB profile and a desktop-scaled 4 MiB profile (both from the one
  harness via `Env::with_total_frames`), and the fault-clustering restore,
  severe-band compression, and worst-case incompressible-page refusal are
  timed separately, so a future threshold change can be judged against
  real figures. On the developer host the 48-page compress-out and
  fault-in each run in the sub-millisecond range and a single
  incompressible-page refusal in tens of microseconds; these are
  estimates, and the band watermarks and caps (§7h, `ramzip::caps`) stay
  implementation constants, never ABI.
- **Worst-case and both pressure bands.** The incompressible workload is
  refused (`CompressRefusal::Incompressible`, never stored raw), and
  compression is exercised under both the moderate (ordinary relief) and
  severe (emergency growth) bands the handoff opens.

## 7t. The desktop UI cache and cooperative reclaim (SMART5)

The desktop rasterises vector assets — pointer cursors, notification
glyphs, icons — at the active scale and theme. Each rasterisation is
expensive and the result is pure derived state, so it is exactly the
`DisposableUi` class of §7g. The problem is that the desktop runs in
*userland*: it cannot see free frames, watermarks, or the reserve floor,
and it must not be able to. This section is how it obeys the same
reclaim policy anyway (`plans/SMARTRAM.md` SMART5, section 6.4).

- **One model, two vantage points.** `PressureGauge` has exactly two
  implementations. `MemoryPressure` *measures*: it samples the frame
  allocator and folds the reading into a band with hysteresis (§7h).
  `ReportedPressure` *receives*: it holds the band the kernel reported
  and answers from that. Both drive the same `shrink_target`, so a
  desktop cache and a kernel cache shrink identically. A
  `ReportedPressure` that has not been told anything answers
  `critical` — an unwired process admits nothing to its caches and
  renders everything on demand, rather than assuming the machine is
  comfortable.
- **One cache implementation.** `tairix_reclaim::ReclaimCache<K, V, E>`
  is the single bounded, generation-invalidated, pressure-governed LRU
  cache both sides use. It charges the §7g ledger, wipes non-public
  entries before release, evicts oldest-first through an O(log n)
  recency index, and poisons itself — draining and serving uncached
  for the rest of its life — if a charge or discharge ever fails to
  balance. When it cannot admit a value it still returns a usable one
  (`Served::Uncached`), so a caller never has to handle "caching was
  unavailable" and no path rasterises twice. A value derived from a
  retained one and drawn with it is admitted `retain_beside` its source,
  which evicts no further than leaves the source standing and refuses
  rather than displace it.
- **Notification, not polling.** The band is the `MemoryPressure` topic of
  the system-notice mechanism (`plans/NOTICE.md`, `abi/notice.md`),
  observed through a `WaitSourceKind::SystemNotice` wait-set member. The
  gauge's band-change hook fires only on a *stored* change and only
  flags `waitq::NOTICE_WAITQ` lock-free: it can be reached from inside
  the frame allocator or a demand fault, so taking a lock there could
  re-enter one the interrupted allocator already holds. The real unpark
  runs at the next dispatcher-context `drain_pending_wakes`, exactly
  like a device IRQ's wake, and `has_pending_deferred_wake` includes it
  so a fired tick on a lone-task CPU still reschedules to deliver it.

  The topic's *generation* is the published band depth itself, so
  readiness compares the published band against the band the member last
  observed and reporting the member advances it. A band that deepens and
  relaxes again before the waiter runs therefore correctly reports
  nothing to do — the waiter's view is already right. A member added
  while the machine is already tight baselines on the band in force, so
  it stays quiet until something actually moves. No capability is
  required, and a userland publish to this kernel-owned topic is
  refused.
- **The read that drains the edge is a syscall, not a service call.**
  `notice_read(MemoryPressure)` answers the published depth and nothing
  else, taking no reading — an unprivileged caller must not be able to
  drive a free-memory sample on demand, and the wake lands on a loop
  that may owe the user a frame, where an IPC round trip would be the
  blocking I/O an interactive surface may not perform. The ungated
  `SysinfoQueryId::MEMORY_PRESSURE_BAND` query remains what a *monitor*
  reads to display the band; the privileged, audited `MEMORY_PRESSURE`
  view (free and total bytes, every watermark, the per-band transition
  history) is unchanged.
- **The process gauge.** `tairix_rt::pressure::gauge()` is the one
  `ReportedPressure` per process, so every cache in a program shrinks
  together. The runtime deliberately does not fetch the band itself:
  what to *do* about a band is not the runtime's business. The owning
  program arms the notice and re-reads the band through
  `tairix_procinfo::pressure::{watch, refresh}`, which publishes it with
  `tairix_rt::pressure::report`.
- **The desktop's caches.** The window manager's cursor cache, the
  taskbar's notification-glyph cache, and the session's pinned-artwork
  cache are built from one policy,
  `tairix_reclaim::desktop::disposable_ui_cache`: class `DisposableUi`,
  owner `ReclaimOwner::DesktopSession { seat }`, sensitivity `UserData`
  (so every released entry is overwritten), invalidation by a
  `(scale, theme)` generation token, `Drop` on reclaim. The budget is
  derived from the discovered framebuffer byte size, so a 4K output gets
  a proportionately larger cache than a 640×480 one and no hand-picked
  ceiling exists. The policy lives in `lib/reclaim` because the window
  manager and the taskbar may not depend on each other or on the
  session, and that is the only crate all three already share. The window
  manager's rendered window furniture and its frosted backdrops are two
  further caches of the same class and owner, differing only in their
  ceiling. Furniture takes one screenful of pixels rather than the small
  fraction a cursor or a glyph is allowed
  (`tairix_reclaim::desktop::screenful_ui_cache`), because no more of it than
  fills the screen can be visible at once. Frosts take the machine's share of
  its memory, never below a screenful
  (`tairix_reclaim::desktop::stacked_ui_cache`), because a window beneath
  translucent glass still shows through it, so overlapping windows want a frost
  each over the same pixels; mild and moderate pressure keep one screenful of
  them, a single layer of glass. Each constructor's budget is a function of
  the output — with the machine's memory for the two that take its share
  (`disposable_ui_budget`, `screenful_ui_budget`, `working_set_ui_budget`,
  `stacked_ui_budget`) — and an output that changes
  size re-holds every one of these caches to it through
  `ReclaimCache::rebudget`, which gives back at once, oldest first, what the
  new budget no longer admits (`plans/DISPLAY.md` D12).
- **Every one of them keeps an irreducible reserve.** A desktop holding none
  of its rasterised pixels does not draw a cheaper frame — it draws the same
  frame, re-deriving every element through a rasterisation, a blur, a
  filesystem read, a sandbox round trip, or an IPC call, on every repaint.
  Past a point, reclaiming a UI cache costs the machine more of what it is
  short of than it returns, and the user sees a desktop that has stopped
  responding rather than one that is saving memory. So each of these caches
  declares `UI_CACHE_RESERVE_BYTES` (one mebibyte, clamped by its own
  ceiling) irreducible, and no band — severe and critical included — takes it.
  On the 1024×768 boot console that is the whole of the cursor and notification
  budgets and a mebibyte of the three-mebibyte chrome, frost, and artwork
  ceilings.
- **What the desktop cannot rebuild by itself keeps a working-set floor too.**
  Every cache above is rebuilt from data the process already holds: a
  rasterise, a blur. Two are not. A decoded icon costs a capability-gated
  read *plus* a parser-sandbox round trip, and a glyph on the client side of
  the font endpoint costs an IPC round trip — so those two are built through
  `tairix_reclaim::desktop::working_set_ui_cache` and
  `tairix_font::client_glyph_cache_budget`, which declare their whole budget a
  working-set floor mild and moderate may not take. Severe and critical take
  everything above the reserve.

  The icon cache's ceiling is the machine's share of its memory, never below
  one screenful, so what was decoded — a folder browsed and left, every open
  file-manager window's icons — stays until least-recent use takes it. A
  *fraction* of a screen cannot hold even what a single frame draws: a 480×480
  file-manager window draws some 117 KiB of icon where a sixteenth of its frame
  is 57 KiB. Releasing what is held frees a figure the machine barely notices
  and immediately costs a read and a round trip per icon and a round trip per
  glyph, while the machine is short. On a 256 MiB board
  a screenful of terminal windows takes the machine into mild pressure, and
  before the floor existed each further window took 10 to 120 seconds instead
  of a fifth of one — the bar and the desktop drawing built-in glyphs in
  place of every icon, and every glyph re-fetched over the font endpoint on
  every repaint.
- **A refusal is reported, not retried per frame.** For an entry larger than
  what the budget can hold — a whole screenful of artwork already retained, or
  an output whose budget is smaller than one decode — the cache genuinely
  cannot keep it. `ArtworkResolver::declined` is how it says so, with the bytes
  it could not keep, and the session's icon desk holds that key back until the
  cache would keep that many (`ArtworkDesk::decline` / `retry_declined`,
  `ArtworkCache::holds`). The draw falls to its built-in
  glyph — the tier that exists for exactly this — rather than to a storm of
  reads that cannot be kept.
- **Proved end to end on a real desktop.**
  `tests/integration/desktop_pressure_qemu_aarch64` boots the production
  aarch64 graphical session on the `virt` board and opens terminal windows,
  one per primary click on the application's own icon-bar slot, **until the
  published pressure band leaves normal**. The guest passes only when all
  three of its witnesses are in: the bundle loaded, that band really left
  normal — read through `MEM_STATS`, so the vertical observes the production
  gauge rather than steering it, and a run that never left normal cannot pass
  — and the desktop served two further windows after it did. The host
  photographs the screen at that moment and compares the icon bar's untouched
  application slot against the frame taken before any of the memory was spent,
  requiring the pixels to be identical: a desktop that answered pressure by
  dropping its decoded icons draws built-in glyphs there instead.

  The band, not a window count, is what ends the run. The target is a
  *fraction* of free memory, so a fixed spend either never reaches it or drives
  the machine past it — thirty-two windows sat on that boundary, and the frame
  landed in bands where dropping the artwork is the correct answer, so the
  assertion had to be scoped out of the very runs worth judging. Stopping at
  the first reading above normal keeps the frame in mild, where the artwork is
  promised, and leaves some nine windows of headroom before an allocation
  would be refused.

  There is exactly one constructor and it demands the real backing size,
  the real gauge, and the real audit sink; each consumer takes its cache
  as a constructor argument and the session assembles it. A convenience
  constructor that defaulted the gauge would produce a cache that
  classifies and serves correctly while retaining nothing — software
  that looks like it works and silently rasterises every frame.
- **Window content is a release policy, not a cache.** A window's content
  surface is the desktop's largest single allocation, so it too is given
  back under pressure — over the *same* gauge and the *same*
  `shrink_target` ordering. It is deliberately not keyed and not
  recency-driven: evicting a visible window's pixels is a visual defect
  rather than a slowdown, so the ladder follows what the user can see —
  hidden and minimised windows at mild and deeper, never a visible window,
  whose present would establish the same buffer again at once. The ladder's
  two inputs are the band and each window's visibility, so it runs on either
  edge — the band's wake, and the minimise itself, since a machine whose
  pressure has already settled produces no further wake. The buffer is wiped
  before it is dropped and, once the window is shown again, the owning app is
  asked to present through the window protocol's redraw handshake, which its
  client library answers for it.
  One memory model, two mechanisms for two different kinds of memory
  (see [Releasable window content](../desktop/wm.md#releasable-window-content)).
- **Teardown wipes.** Logout or seat revocation tears the caches down and
  wipes every window's content, overwriting every retained entry, so one
  session's rendered user data cannot outlive its seat in reusable heap.
- **Headless is unaffected.** The caches live in `userland/gui/*`; a
  headless image contains none of them, and the kernel carries no
  desktop-specific pressure policy.

`lib/raster`'s former `RasterCache` is deleted rather than kept
alongside: it was unbounded, scanned linearly, never shrank under
pressure, was invisible to the reclaim ledger, and never wiped rendered
user data.

## 7u. Kernel remap window and heap growth (`kvmap`, `kvslots`)

The kernel heap grows in runs of whole pages, each *virtually contiguous*. A
run is contiguous frames wherever the pool has them, addressed through the
direct map (`FramePages`, §7v): no page-table work and no invalidation on either
side, so it goes back for the price of a free. `FrameAllocator::alloc_run` draws
exactly the frames asked for, the rest of the block that holds them going
straight back. Contiguous frames alone would not do (`plans/FIX-KHEAP.md`):

- growth would fail on a fragmented pool even with tens of gigabytes free,
  because no large *contiguous* block exists;
- the largest serviceable single allocation would be welded to `MAX_ORDER`
  rather than to installed RAM.

So a run no contiguous block holds is **assembled**: the exact page count, from
as many `<= MAX_ORDER` chunks as the pool can offer, mapped into one run of a
kernel **remap window** (`kernel/mem::kvmap`).

- **The window is shared by every root.** Kernel code runs with the current
  task's translation root active, so a kernel address must resolve
  identically under all of them. Each port therefore points the covering
  top-level entry at one shared sub-hierarchy (`reserve_kernel_window`), and
  installs leaves through a root that maps *only* the window. A leaf added
  once is visible everywhere; the handle can reach nothing outside the
  window. Placement comes from each port's VA layout — the top eighth of
  Sv39's range, the highest free canonical PML4 slot on x86_64, and the top
  of `aarch64`'s `TTBR1_EL1` regime, where one global kernel root carries it
  and no process root needs a copy — and costs no RAM until something is
  backed into it.
- **The window is described by a pointer, not an address.** Its pages are not
  a Rust allocation — they exist because the port wrote page tables for them —
  so `reserve_kernel_window` mints the pointer once and every in-window
  address is derived from it (`KernelWindow::page_ptr`). The heap and the
  kthread stack tier each used to rebuild a pointer from the integer base in
  its own spelling: two copies of one int-to-pointer step, each handing the
  compiler a pointer it believes aliases nothing — licensing it to reorder or
  elide the in-band header writes the free-list algebra depends on — and
  leaving both paths beyond any interpreter's reach. The address a consumer
  hands the page tables is now read back off that pointer, so the mapped run
  and the run written through cannot drift apart, and the
  pointer-representability check that sat in each consumer sits in the
  constructor, refusing a window no pointer could address when it is declared
  rather than at first use.
- **Leaves are `RW`, never executable** (`AGENTS.md` §19.2), kernel-only,
  and their intermediate tables come from the allocator-backed page-table
  frame source, so no fixed `.bss` pool bounds how far the heap can grow.
- **Teardown synchronises before it frees.** `unmap_run` unmaps a batch,
  issues **one** system-wide invalidation for the batch's range
  (`CrossCpuTlbShootdown::shootdown_range`), and only then hands the
  recovered frames back — so no stale translation can alias reallocated
  memory, and a large region does not pay one inter-processor round-trip per
  4 KiB leaf. A batch that tore down no leaf skips it.
- **Installing a leaf synchronises nothing.** A not-present entry is never
  cached, so a fresh mapping owes the walker *ordering*, not invalidation:
  `TlbShootdown::publish_mappings` is a store barrier on aarch64, a no-op on
  x86_64, and the fence Sv39 requires on riscv64. Using the range *flush*
  here instead issued a whole-domain `tlbi vmalle1is` broadcast per chunk,
  so growth got more expensive the more fragmented the pool became — the
  opposite of the point.
- **Placement bookkeeping is heap-free** (`kernel/mem::kvslots`). Growth runs
  *inside* the global heap's own non-reentrant lock, so it must allocate
  nothing from that heap: `AnonWindowMap` (§7f) keeps its state in
  `BTreeMap`s and would deadlock here. `SlotWindow` is its counterpart — one
  address-sorted boundary-tag list covering everything below a bump cursor,
  first-fit with splitting, coalescing on release, retracting the cursor when
  a freed run reaches it — with its entry records drawn a frame at a time
  from the physical frame allocator. Record storage is bounded by the number
  of live plus freed runs, never by the window's page count (§24.1), and a
  heap that grows and fully drains leaves the window pristine.
- **The bootstrap arena holds only what boot allocates before growth, and the
  machine has the rest.** A
  kernel that installs the source reserves `tairix_kalloc::BOOT_HEAP_BYTES`
  (16 MiB) in its image; a test kernel that never grows lives on `HEAP_BYTES`
  (64 MiB). Boot peaks under 1 MiB of it on every port, plus the aarch64
  boot console's text grids and that port's 64 KiB secondary-CPU stacks,
  which must lie in the kernel image (`plans/OPEN-DEFECTS.md` D974). Phase
  `Mem` therefore gives its unused end back before anything else, all but a
  1 MiB margin for the frame allocator's own lists: a usable region of the
  memory map, which the self-test proves and the allocator zones and hands out
  like any other. A port names where the arena lies in physical memory
  (`BootInfo::with_heap_phys`) once it has made its last allocation the image
  must hold. The phase records what was given back beside the peak (`4006`
  `KERNEL_HEAP_GROWTH`).
- **Fail closed, leak nothing.** A refused reservation, a refused leaf, or
  genuine frame exhaustion returns every chunk already drawn and releases the
  address space; a window run is given back only as exactly the live run it
  was, so a mismatched one frees nothing. Growth draws through the *kernel*
  commit path, so it may use the kernel reserve and keeps making progress
  under user memory pressure.
- **Tested.** `kvslots` host-unit tests (cursor growth, first-fit reuse and
  split, two-sided coalescing, cursor retraction, exact-match release,
  record recycling, arena growth past one frame, fail-closed record
  exhaustion); `kvmap` host-unit tests (chunk mapping, W^X and kernel-only
  leaves, out-of-window refusal, whole-chunk rollback, multi-chunk frame
  recovery, batched invalidation before every free); and `kernel/core::kheap`
  host-unit tests over a non-allocating page-table double — a run costing
  exactly its frames and no window space where contiguous ones hold it, one
  assembled across a
  deliberately fragmented pool with no four-frame contiguous block *and* longer
  than one `MAX_ORDER` block, one spanning several such
  blocks, fail-closed exhaustion and window exhaustion, a mismatched release
  refused, address-space reuse, a run of each kind written and
  read back through the very pointer it was handed out as, and a
  counting-allocator proof that neither a draw nor a release performs a single
  global-heap allocation. The harness roots its window in memory the test owns,
  so those run under the undefined-behaviour oracle
  (`MIRIFLAGS=-Zmiri-strict-provenance`) with every fixture accountable to its
  leak checker. What a host test cannot exercise is the *page-table* half, so
  the on-the-metal proof is the
  `tests/integration/kheap_growth` exercise the three boot-completed
  verticals drive on each port after `BootCompleted`: it takes a run contiguous
  frames hold and one longer than the largest contiguous block, which only the
  window can hold, checks the capacity rose for each, writes and reads back a
  marker on **every page** of each, frees them, and repeats — a teardown that
  stranded window address space or left a stale leaf cannot serve the same
  request twice. The same verticals check that a booted kernel's heap is far
  under the arena boot reserved for it.

## 7v. The kernel heap's three tiers (`lib/kalloc`, `framepages`)

The kernel `#[global_allocator]` is one allocator with **three tiers behind one
`GlobalAlloc`**, under one interrupt-safe lock (`lib/kalloc`). That lock is the
shared `tairix_sync::IrqSafeSpinLock` over an `InterruptControl` bound to
kalloc's installed mask hooks, not a spin gate of its own, so it appears on the
lockup watchdog's per-CPU lock-site record like any other lock — it is the one
lock every subsystem descends into, and a core wedged inside it must be named
rather than attributed to whichever outer lock it was holding.

- **Up to the page granule: a slab.** Per-size-class pages, the free list
  threaded through the free objects themselves, and each page's own
  bookkeeping (free head, live count, virgin-slot cursor, partial-list links)
  in its first object slot — so an object finds its page by stepping its own
  pointer back to the granule boundary and no side table is ever searched. There is no
  per-object header and no rounding to a block boundary, so a page-sized
  allocation — the kernel's dominant traffic, the filesystem cache's chunk
  being exactly `PAGE_SIZE` — occupies **exactly one frame** where a
  byte-granular heap spilled a header into a second one.
- **Past a page: whole pages of its own**, drawn from the source (§7u) and
  given back the moment it is freed. It shares them with nothing. A large
  buffer that lay in a region among small ones kept the whole region while any
  of those lived, so a cache could give up tens of megabytes and leave the
  machine hardly richer; now what it gives up is what the machine has again. It
  costs under a page in rounding, and no header.
- **What is left: the byte-granular tier** — the widths between the slab's
  classes and the granule, and alignments past it: coalescing
  segregated fit over in-band boundary tags, O(1) throughout, in regions of
  sixteen pages, or of the fewest that hold the request where the machine has
  not that many left.

**Routing is a pure function of the `Layout`, and nothing else.** `dealloc`
receives the allocating layout, so both ends decide the same way with no side
table and no header to consult. This is a correctness requirement, not a
simplification: were routing to depend on whether a page supply were
installed, an object allocated before the install would be freed down the
other tier and corrupt the heap.

**Classes are powers of two**, so an object placed at a multiple of its own
size inside a page-aligned page is aligned to that size and alignment needs
no padding and no header. They run from the smallest width that holds a page
descriptor up to a **derived ceiling**, plus the granule class. The ceiling
is derived, not picked: a sub-granule page spends one slot on its descriptor,
so a class of width `c` costs `PAGE_SIZE / (PAGE_SIZE / c - 1)` bytes per
object, and past a point that exceeds what a byte-tier block of the same
width would cost — at half the granule a page would hold one object and
charge double. Those widths go to the byte tier, which has no per-page
overhead to amortise. The granule class is exempt and always present: with no
descriptor at all it both undercuts the byte tier and is the one shape that
fits a single frame. Four classes result on a 64-bit target with 4 KiB pages,
so the one page each keeps back is a bounded retention (§24.1), not a cache.

**Page supply, and provenance.** The boot path installs the heap source into
the binary's `#[global_allocator]`, which reaches it as a required
`BootInfo` field: `#[global_allocator]` can only be declared by the final
binary, so every kernel bin hands its allocator to `boot` and the compiler
refuses a bin that does not. It used to publish it through a registry call
instead, which every QEMU test kernel omitted — so the install silently
no-op'd and the growth and slab-page paths were inert in the whole matrix
(`plans/OPEN-DEFECTS.md` D69). After the install every tier draws its pages
from that one source, `HeapSource::alloc_pages` — the
kernel commit path, so it may use the reserve — and contiguous ones are
addressed through the direct physical map by `kernel/mem::FramePages`. No
remap-window slot is consumed, which is the point: `kvslots` allocates
first-fit, so a slot per single-page slab would reintroduce a walk one layer
down. `FramePages` proves
the direct map inverts its own translation *before* handing pages out, so a
map that could not return them refuses them rather than stranding them.
Before the source exists pages are carved out of the bootstrap
region through the byte-granular tier, so the kernel has a working heap from
its first allocation; which supply they came from is recovered in O(1) by a
range test against the bootstrap region, and pages are never carved from a
grown region, so the test is total.

**Reclaim.** A drained page or region goes back to its supply rather than
being cached, so an idle system does not hold memory it has freed; one page per
class and one region, never larger than sixteen pages, are kept as the
hysteresis that stops an allocate/free
cycle at a boundary thrashing the frame allocator. Those are also the heap's one
reclaim step before it refuses an allocation: they go back to where they came
from and the request is tried once more, so the heap reclaims before it fails
closed.

**Tested.** `lib/kalloc` host-unit tests (routing purity across every size
and alignment; every class round-tripping with its object reusable; objects
disjoint and never overlapping the descriptor; a page-sized allocation
costing exactly one page with no header; a larger one exactly the pages that
hold it, all back at once however many small allocations made between them live
on; a drained page or region returning with
exactly one kept, never a larger region, and that one given back before a
refusal; a small request served from the source's last page; routing and
provenance surviving the source install; pages the source cannot supply never
carved from a grown region; the bootstrap region's unused end given up for good
and never served from again; the source set-once; and the per-operation
node reach staying constant as pages accumulate); `kernel/mem::framepages`
host-unit tests over a dereferenceable simulated map (a run costing exactly its
frames, disjointness, fail-closed exhaustion, a non-invertible map refused
rather than leaked); the `kernel/core::kheap` tests of §7u; and the
`kslab_qemu_aarch64` vertical, which enables the MMU, installs the
production supply, and proves the same page accounting — including writing
and reading back a whole page through the live direct map — on the metal.

## 8. Testing strategy

- **Unit tests** — alongside each module under `#[cfg(all(test, not(loom)))]`:
  buddy split/merge, bitmap correctness, slab guard-page detection,
  zero-on-free, OOM paths, the encrypted-swap round-trip /
  tamper-rejection / fail-closed cases, and the `uaccess` user-memory
  copy (cross-page, mid-page-offset, round-trip, and every fail-closed
  branch over `HostPageTable` + `SimPhysMap`).
- **Property tests** — `kernel/mem/tests/proptest_frame.rs` runs
  randomised alloc/free sequences and asserts the no-double-allocation
  and no-leak invariants, plus the reserved-frame untouchability
  invariant.
- **Fuzzing** — `kernel/mem/tests/fuzz_swap.rs` drives the encrypted-swap
  restore path with arbitrary device contents (`AGENTS.md` §19.6),
  asserting that tampering is always rejected and the output buffer is
  zeroed on failure. `kernel/mem/tests/fuzz_ramzip.rs` does the same
  for the §7n tier: random compress → tamper/truncate → fault cycles
  over the host doubles, asserting fail-closed restores, faithful
  untampered round-trips, and books that balance to zero after every
  cycle.
- **Loom tests** — `kernel/mem/tests/loom.rs` models concurrent
  allocation over every interleaving (`cargo xtask loom`).

[`BootMemoryMap`]: ../../tairix_kernel_mem/struct.BootMemoryMap.html
[`AddressSpace<P: PageTable>`]: ../../tairix_kernel_mem/struct.AddressSpace.html
[`PageTable`]: ../../tairix_kernel_mem/trait.PageTable.html
