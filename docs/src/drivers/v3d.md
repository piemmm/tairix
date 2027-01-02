# V3D GPU driver

`tairix-drv-display-v3d` (`drivers/display/v3d`) is the Raspberry Pi 4's GPU,
the V3D 4.2, driven natively: its compiler, command builder and memory model
are TAIRiX's own (`plans/GPU.md` GP9). It holds the shader processors'
instruction set, the compiler from the shared IR to it, the admission of what
the compiler answers and the compile sandbox's service, and it binds the GPU
and serves its transfers, compute dispatches and render passes through
[`lib/gpu`](../lib/gpu.md). The GPU's own MMU, and the reset that turns it
off, are the kernel's (`kernel/iommu/v3d`, GP9.4): the driver is granted the
hub window but the MMU's page, and reaches what the kernel mapped for it ([DMA
translation](../security/iommu.md#a-unit-inside-its-master)). The kernel holds
the GPU in reset from the driver's load, so the driver's first call is
`device_reset`, with no window mapped; it maps its windows once that answers.
The MMU raises no interrupt: the kernel records its faults at each
`dma_context_select`, each removal, each reset and the driver's end, and a
stream that storms is left with no context current, `dma_context_select`
refused with `DeviceFault`, until the driver resets the device. An access a
context's domain does not map reaches that domain's fault page alone; every
address a transfer uses is a carve of its own context, so a fault is the
driver's or the GPU's defect, surfaced in the kernel's record, and a job is
answered by the interrupts that end it.

## Binding

The pinned firmware tree leaves the V3D's node disabled and links it to its own
clock alone; the image's `tairix-gpu` overlay enables it and links it to the
core clock too ([boot configuration](../platform/aarch64.md)). `devmgr` loads
the driver's signed bundle, `/System/Drivers/display_gpu/v3d/Run`, against the
node's `compatible` (`tairix_partids::bcm2711::V3D_COMPATIBLE`, the identity the
platform's discovery and the kernel's unit name too) once the firmware's clocks
serve, with the capabilities `REQUIRED_CAPABILITIES` names — `CAP_SANDBOX_SPAWN`
among them, for its [compile workers](#the-compile-sandbox). Of the node's
grants it takes:

- the first page of its `hub` and `core0` windows, where every register it
  drives lies — the hub's second page is the MMU's, and the kernel's;
- the GPU's one interrupt, which the hub and the core share;
- its `Dma` grant, whose domain holds no memory and from which every context
  is made — the port grants it only where the V3D's bus passes the MMU's
  physical addresses through unchanged;
- its `Clock` links: the first to the firmware's V3D clock, and a second, where
  the node has one, to the core clock its way to memory runs at.

A node lacking one ends the driver (`NoResources`), and an interrupt that
cannot be bound ends it at bring-up, each with its reason. The GPU then comes
out of the reset the kernel holds it in; one that is not a V3D 4.2 of one core
ends the driver there, refused as unsupported. The device is published as an
`Accelerator` node (`GPU_NODE_COMPATIBLE`) on its [`gpu-v1`](../abi/gpu.md)
channel, gated on `CAP_GPU`, a client holding at most eight calls at once, and
served by `lib/gpu`'s host.

The device states one heap, half the machine's memory
(`shared_memory_heap_bytes`), of two types — one that is device-local,
host-visible and host-coherent, the CPU mapping the GPU's memory uncached, so
neither cache owes the other anything, and one of its clients' own regions
(`MemoryProperties::CLIENT`, [below](#contexts)) — and one family of one queue
that transfers, depth
and stencil planes among them, computes and draws, each job running at most 10
s (`info::MAX_JOB_SECS`). An allocation is at most
`info::MAX_ALLOCATION_BYTES`, 1 GiB: a context reaches three blocks of its
largest (below), and three of the next power of two pass the 4 GiB the GPU
addresses. A buffer lies at a multiple of a cache line, 64 bytes
(`info::BUFFER_ALIGNMENT`), so no line the GPU writes back holds another
buffer's bytes. A workgroup holds as many invocations as the core's QPUs run
at once at two threads, at most 256 (`info::max_workgroup_invocations`), so a
barrier never waits on one that cannot start; a dispatch runs up to 65535
along each axis (`csd::MAX_WORKGROUP_COUNT`); a workgroup has 16 KiB of
workgroup memory and an invocation 16 KiB of registers and scratch; a layout
holds four bind sets and 256 bytes of push constants; and a subgroup is a
batch of 16 lanes. It states images, views, texel buffers and samplers as the
compiler and the TMU serve them (`plans/GPU.md` GP9.7 decision 20): every
format the TMU reads is sampled; filtered where Mesa's `v3dv` table filters
its type, never an integer, a 32-bit float or a depth; read and written by
texel and through storage texel buffers, naming its format or none, where the
compiler writes its storage format; and read through uniform texel buffers but
for sRGB and a shared exponent. Images take 4096 texels an axis and 2048
layers, texel buffers 2<sup>28</sup> − 1 texels and a storage image an
allocation; samplers wrap every way the seam names, average up to 16 places
anisotropically and are biased up to 14 levels, their weights taken to eight
bits of a texel and of a level, as Mesa's `v3dv` states.

It renders to the formats a tile holds (`target`), of one sample or four: a
colour of 8-bit normalised, sRGB, ten-bit, eleven-bit float, half-float,
single-float, or 8-, 16- or 32-bit integer channels, up to four of them
together, and a depth of 16 bits, of a single float, or of 24 with a stencil.
Those of normalised channels, half floats and eleven-bit ones it blends and
averages. A vertex reads up to 16 attributes from 16 buffers, each in any
format the compiler reads a storage image of, and gives up to 64 components; a
viewport spans up to 4096 pixels, a point 512 and a line 32; a fragment stage
may store to memory; and an indirect draw reads up to 65535 records, which may
name a first instance. A draw of no indices makes at most 2<sup>24</sup>
vertices, and an index past the last of those names some other vertex
(`plans/GPU.md` GP9.8 decisions 3 and 18). It states no store from a vertex
stage, no second colour, logic operation or depth clamp, and refuses a
pipeline whose fragment stage runs once a sample.

## Contexts

A context is a DMA context of its own (`dma_context_create`), so no context's
job reaches another's memory: the GPU reaches only what the context current
maps. It asks to reach three blocks of the largest carve within what its limit
leaves past its arena and programs, or of their two blocks together where that
is larger (`backend::kept_bytes`): each carve takes a naturally aligned power of
two above the block holding address 0, so two of the three are whole and the
largest allocation the limit allows always has one beside them. The kernel's
domain reaches all the table that reach needs holds, which is at least as far,
so the driver states only what it needs. The table is not taken from the limit
first, as the reach shapes it: near a power of two the block may be one too
large. It never passes the GPU's 32-bit addresses. The table the kernel holds
for it, the arena carved into it (`transfer::ARENA_BYTES`, 176 KiB) and the
driver's own programs — the [texel moves](#copies-and-clears-of-images) and the
draw that averages samples (`own::OwnPrograms`, about 41 KiB) — are answered as
the bytes the device keeps for the context, which `lib/gpu` charges to the
context's limit: a limit short of the arena and the programs is refused before
the kernel makes anything, and one short of all three before either is carved.
What its passes need is made as they first need it and kept with it
([below](#the-memory-of-a-pass)). Memory is carved into the context's domain
(`shm_create_dma`), each carve's CPU view a region of the driver's process; a
carve takes whole pages, and the rest of its last page is charged with it.

A client's own region is mapped into its context instead of carved
(`dma_region_map`, `Platform::map_client`): the GPU copies into and out of the
memory the client's processes map, and this process maps none of it. A frame in
the GPU's own memory would be read out of it by a CPU that maps it uncached: a
Pi 4 shows whole 1080p frames so only every 48 ms. The GPU snoops no CPU cache,
so the client settles what it wrote before asking for work that reads it, and
what the GPU wrote once that work is done ([`tairix-gpu`](../lib/gpu.md)). A
region the GPU does not reach, frames past what its MMU names among them, is
refused `Unsupported`, and the client copies instead.

Memory or a pipeline let go in the context whose domain is current is given back
by the engine only while the GPU runs nothing — nothing of a job on it, nor any
a refused reset may have left running: the kernel confirms a carve gone from
that domain only once the GPU falls idle, and stops the traffic of one still
busy, which would stop a job mid-flight ([DMA
translation](../security/iommu.md#a-unit-inside-its-master)). Any other domain
is in none of the GPU's caches, so what is let go there is given back whatever
runs. Its charge stays until then, and room for each is had as it is made, so
letting go never allocates.

No program holds another up without end by how much it asks. A step of the
engine (`Engine::step`) begins one job at most and gives back one thing of each
kind — what was let go, a context gone, what one can do without — each context's
in turn, and the next looks at the GPU before it does the same again. A job
waits for what its own context had let go as it came to be the next on an idle
GPU, and a frame of its refused memory for what any had let go by then; those
behind it wait with it, and what comes meanwhile waits its turn.

A context gone is retired by the engine: if its domain is current the caches
are cleaned and the `Dma` grant's domain made current in its place, then its
arena, its programs and its passes' memory go and its domain ends. A domain
the kernel will not end yet — one a switch that went unconfirmed may still
walk, or one its unit could not let go — ends at the next reset. The charge
for the context's table, arena and programs stays with its domain until the
domain ends, and a carve's until the engine gives it back. Room for every live
context's retirement is reserved as the context is made, so a context's drop
never allocates.

## Transfers through the tile buffer

A copy, fill or update runs as frames through the tile buffer (`transfer`),
each a rectangle of 32-bit texels raster in memory: as wide as a frame is, up
to 4096, and as many whole rows as 256 tiles of 64 by 64 reach, so at most a
transfer's last frame is a row of its own. Texels move as `rgba8ui`, so every
word lands bit for bit. A frame, a transfer's or a pass's, is a binning job
and a rendering job, each running a list `lists` writes:

- the **binning list** opens the frame, holds its draws — a transfer's holds
  none, which writes every tile's list empty — and flushes them;
- the **rendering list** configures the targets and what each is cleared to,
  stores nothing from its first two tiles (Broadcom's GFXH-1742, as Mesa's
  driver opens every frame), and runs one generic tile list per tile — each
  target kept loaded, the tile's binned list branched to, and each target a
  later pass or frame reads stored — over the supertiles the frame's area meets.

An update's bytes, at most 64 KiB, are staged in the context's arena and
landed as a copy. The arena holds, at offsets fixed at compile time, the
frame's lists, the line a compute lane that must not reach memory sends its
access to (`transfer::DISCARD_OFFSET`), and, page-aligned, the binner's tile
allocation memory and tile state for 256 tiles, a 4 KiB overflow pool, and the
staging.

## Compute

A compute pipeline (`pipeline::create`) is compiled by a sandbox worker of its
own ([below](#the-compile-sandbox)) and admitted for its layout's bindings and
push constants. Its memory is charged to its context's limit before any is
carved, then carved into the context's domain in two:

- what the GPU only reads (`DmaAccess::Read`): the program and the instruction
  the QPU fetches past it, the uniform stream and the word it fetches past
  that, a copy of the push constants where the program reads them through an
  address, a 32-byte slot for each state record its lookups read, and a block of
  zeros where it asks for bytes a buffer may not hold. The kernel's table maps it
  read-only, so a write the GPU issues there faults and no program rewrites its
  code, its stream or its states;
- what it writes, where the program takes any: workgroup memory for each of a
  job's workgroups, then a thread's scratch for each thread index of every
  QPU.

Each part starts a cache line of its own. The stream's entries the pipeline
knows are written as it is made, a part it does not take named by the
context's discard line.

A dispatch writes its push constants, each binding's address and range, the place
in one of each access the compiler could name, each view's words, each sampler's
configuration word and its workgroup counts into the stream, and each record's
state as its descriptor packs it, under one
lock; a descriptor holding no state, sampler or view a program reads of it
loses the context, the dispatch running no job. It then runs as compute shader
dispatch (CSD) jobs. Workgroups are packed into batches of 16 lanes a
supergroup at a time: those smaller than a batch share one, larger ones take
whole batches. A job holds no more workgroups than its pipeline's workgroup
memory has slots — enough to fill 1 MiB, never fewer than the 16 supergroups
the core holds at once (`csd::Packing::slots`) — nor more than its batches
allow. A grid past that is cut into slabs — whole planes along z, else whole
rows along y, else runs of a row along x — each job writing its first
workgroup's x, y and z into the stream, so the program numbers its workgroups
as one job would. A workgroup's memory is the slot of its place in its job's
slab, x fastest, which the program finds once at entry: the payload numbers a
workgroup only by its place in its supergroup, which supergroups the core
holds at once share. A job starts only once the last is answered, so no two
share a slot. Buffers are reached through the TMU, every access held to its
binding's range: one past it reads zero and writes nothing. A uniform buffer is
held to it by the block of sixteen bytes, which its size is a multiple of
(`Limits::uniform_buffer_size_alignment`). An indirect
dispatch's counts are read from memory as its first job is made, once the jobs
before it are cleaned; a count of none runs no job, and one past 65535 loses
the context as a fault. Float operations propagate NaNs.

## Copies and clears of images

A copy between a buffer and an image or between two images, and a clear, runs
as texel moves (`texels`, `plans/GPU.md` GP9.7 decisions 2, 17–19): compute
dispatches of `lib/shaders`' pinned `texels` programs, each reading a row, a
2D level's layers or a 3D level's slices and writing one, its texels as the
unsigned integer format of their size, so a move carries their bits whatever
format they hold and the TMU reads and writes every layout itself. A row is a
texel buffer's raster texels: a buffer's region, a 1D image's level, laid out
as a texel buffer is, or a clear's one texel, staged in the arena and
repeated. Each region of a copy, and each level of a clear's range, is a move:
each side seen through a state of its texels' format, its sizes in the view's
words, so the compiled program bounds every access to the view; a stencil
beside a depth is read with it and written into a buffer as the byte its
format holds, and into an image as its whole texel, the depth's bits kept, as
a depth written alone keeps the stencil's (`texels::kept`). A clear's texel is
`lib/gpu`'s (`ClearValue::texel`), the V3D's own depth-stencil texel holding
its depth above its stencil's byte (`texture::depth24`). A region whose buffer
rows lie further apart than a texel buffer's state holds, 2<sup>28</sup> − 1
texels from a base on 64 bytes, moves in pieces — whole slices, else rows of a
slice — each from a base of its own, so no state reaches past the region. A
four-sample image moves as the one of twice its sides it is laid out as, each
pixel's samples a square of two texels. A pass's clear of part of a target is
a move of that part.

Where tiles hold what is copied or cleared of a 2D image whole, a frame for each
of its layers does it instead (`pictures`, `plans/GPU.md` GP9.15, GP9.16), which
takes a Pi 4 a fifteenth of the time to copy a picture out: a frame of no draws,
each of its tiles loaded from an image as it is tiled or from a buffer's rows,
or cleared, and stored to an image or in a buffer's rows, its texels as the
unsigned integers of their size, which the tile buffer keeps bit for bit. Tiles
hold a region whole where it starts at a supertile's corner and ends at one or
at the edge of the level it lands in — into a buffer it may end anywhere, as the
frame ends there too — and what is moved is all its texels hold, so not one
plane of a depth beside a stencil. A region copied between images must lie at
one place in both, and a buffer's rows as near as a load or a store states,
below 2<sup>20</sup> bytes, its frame's first at an address. The frame lies in
the memory the context keeps for its passes, so it runs [beside](#the-engine)
what comes after it. Everything else is a move, in the order the command names
it.

The 45 moves are compiled as the driver starts, through one sandbox worker,
with the draw that averages a pass's samples (`own::OwnPrograms`), and
admitted as any program is; a driver whose own programs do not compile does
not open. Each is laid out once, from its own line of a carve no address is
held of, so each context only writes them into one carve the GPU reads alone,
beside its arena. A move's stream, push constants and records are written into
that carve as its first job is made, and a clear's texel staged, the last move
answered first.

## Drawing

A render pipeline (`render::create`) is three programs, compiled in turn by
one sandbox worker and admitted for its layout (`plans/GPU.md` GP9.8 decisions
5 and 16): its fragment stage's, which names the components of its inputs it
reads; its vertex stage's, which gives those alone; and its coordinate
stage's, the vertex stage again giving only where a vertex lies and its
point's size, which the binner runs. A pipeline given no fragment stage runs
`lib/shaders`' pinned one that writes nothing. The three lie in memory the GPU
only reads, with a thread's scratch for each thread index of every QPU beside
them where any takes one, charged to the context's limit before either is
carved, and the fixed-function state they draw through is packed once, as the
packets of the binning list (`render::DrawState`).

A pass (`pass::Pass`) runs as steps, each to its end before the next:

1. a [texel move](#copies-and-clears-of-images) clearing what its area holds
   of a target the tile buffer cannot clear alone — the tile buffer clears and
   stores whole tiles, and the depth and stencil of a pair together or not at
   all (Broadcom's GFXH-1461);
2. the frames of its draws, nearly always one, over the supertiles its area
   meets, each target loaded where it is kept, was cleared by a move or was
   stored by the frame before, else cleared in the tile;
3. where its area is less than the supertiles it meets, a frame averaging each
   resolved target's samples within the area: the driver's own draw, which
   fetches a pixel's four. Elsewhere the tile buffer averages them as the last
   frame stores.

**When a fragment is tested** is its program's (`program::Tests`, decision 8).
One that leaves the same whichever comes first leaves its depth to the hardware,
which tests first. One that writes a depth of its own, stores, drops samples its
tests would write or reads its coverage of four samples gives the tile its depth
itself once its coverage is final, and is tested then. One whose stage declares
`EarlyFragmentTests` and stores or drops samples is tested first
(`Tests::First`), and what it stores must land for no fragment the tests drop. A
Pi 4 does not always wait for them: while depths a program wrote are on their
way, it runs a draw's first five quads in a tile before it tests them. So such a
draw shares no frame with one whose program writes its depth, before it or after
(`Pass::part`): the pass begins another frame, which loads what the last stored.

A fragment must write something of the tile. One that leaves its depth to the
hardware and has no colour to write gives the first target a pixel the hardware
masks whole (`TileAccess::Masked`), its value whatever takes no instruction of
its own to make. So a depth pass's draws are tested as any other's are.

A frame's data — a line of zeros, then each draw's state records, push
constants, uniform streams and shader record — and its two lists are written
through a kilobyte of the writer's own at a time, since the GPU's memory is
mapped uncached. A draw states only what differs from the one before it. Each
stream is written for its draw, so a pipeline drawn by many passes at once holds
nothing of any. An indirect draw's records are read by the CPU as the pass is
written, once whatever wrote them has ended and been cleaned, many at a read
(`Counting`), since a word of memory mapped uncached costs as much to reach as a
line of it; one of more vertices than the V3D draws at once loses its context
(`Loss::Fault`). A shader record draws every primitive after it until another is
named, so records numbering their vertices and instances alike share one, with its
vertex and coordinate streams, and each but the first of them is its primitive's
packet alone.

A program fetches its own attributes, through the TMU as a buffer's words are,
from the element its lane names, held to the last its buffer holds whole: one
past it reads the zeros. Each draw tells it whether its buffers are bound so that
an element's words lie in their blocks as the pipeline's strides and offsets say
(`Attribute::on_blocks_at`). The hardware is given one attribute no program reads,
as it must have one (Broadcom's GFXH-930). An indexed draw's indices are the
hardware's to fetch, and none of them lies past its buffer, where a Pi 4 reads
no nought. A record running past it is drawn from a list of its own, which the
CPU copies as the pass is written: the indices the buffer holds of it, then
noughts. A draw of points is given every nought it lacks, and any other only
the first, since a primitive reading two has two corners alike and covers
nothing.

**The early depth buffer** drops a quad whose depths all lie past a bound it
keeps, before it is shaded (`pass::Early`, decision 9). A frame uses it going
one way, the way of its first draw whose comparison goes one, for draws tested
before their program runs that a hidden sample would leave nothing of —
neither depth nor stencil — and only while no draw has moved depths the other
way. A draw comparing for equality may be hidden by it but gives it no depths.
It is off for a frame without depth and for one loading depths it would load
wrong (Broadcom's GFXH-1918). A depth pass fills it, so what those depths hide of
the colour drawn over them is dropped by it too.

### The memory of a pass

A context keeps its passes' memory in pools of blocks (`kept::Kept`), each block
a carve: what frames are written in and what their index lists are, both of
which the GPU only reads, and what the binner writes every tile's list and state
in. A frame takes a block of the first and of the last as it is written
(`Kept::place`), more of the last each time its binner runs out of room
(`Kept::more`), and one for index lists where records run past their buffers
(`kept::Lists`). Each is its own until it is rendered and free after: a block is
taken again once every frame in hand is a later one than the last to have it,
the free one nearest what is wanted first. Where none will do one is made, its
need rounded up to a quarter of the largest power of two within it, so a need
growing a little at a time is met few times. A block more than four times what
is wanted will not do while one nearer can be made, so it is there for the next
frame as large.

What the most one frame has taken comes to is *assured*: it is charged to the
context as memory its work needs. A submission is charged what its largest
frame's own blocks need past that (`Hardware::run_bytes`), so one past the
context's limit is refused before anything runs, and the engine takes what it
makes of them out of that charge (`Job::keep`), which has back what is not made
after all. What a frame's index lists and its binner ask past its own blocks no
submission was charged for, so it is of the limit first (`Job::keep_beyond`),
and lists are assured only the frames in hand that have them
(`Pool::unpromise`). Everything held beyond what is assured only lets frames lie
beside each other. It is charged as memory the context can do without
(`Job::spare`), which refuses its program nothing.

A frame refused memory waits while any before it is in hand, and is written once
the oldest of them is rendered; a refused block that a frame could wait for or
do without is not asked for again until the next look back. With none before it,
what can go makes way for it and it is tried again (`Engine::make_way`): first
what its context keeps, what that is assured past what the job needs and a
binner in hand has been given, where no other job waits on it, what programs
have let go and the contexts gone; then, each time the kernel refuses it again,
what one more of the other contexts can do without. Only then does its context
lose its work for memory. A binner refused it waits in the same way. Once its
frame is the oldest in hand, those written behind it are taken out of hand
(`Lane::recall`), so what they had serves it, and are written again after; and
then the same makes way for it, but for what lies in its own context's domain,
which the GPU reaches. So what a context draws one frame at a time it draws with
others beside, whatever its limit or the machine's memory, but for the few pages
that blocks of other sizes waste, and but that a binner the kernel has no more
for cannot have what the frames behind it took that the GPU only reads.

A context's blocks are given back only while the GPU runs nothing of its. Those
past what is assured go then once the context's limit has come to need the room,
the GPU to rest or memory to be short. The machine is short of it from the
pressure band a runtime's caches all go at (`Platform::scarce`), of which the
engine is woken, and none is made for as long. A context the kernel has refused
memory, for a frame or for its program (`Own::carve`), gives back its own, and
makes none again until its frames are next looked back over; what others can do
without goes only for a frame or a binner that would lose its context else. A
frame that finds any of its context's to go waits for those in hand first.

Each 128 frames are looked back over as the last of them is written
(`Kept::wrote`), all it takes among what is seen. A block none of them took
goes, which that frame waits for those in hand for. What is assured is cut to
what they needed where that is a quarter of it or less, but only while no other
job of the context is charged against it (`Job::alone`), and to no less than the
frames of the job that runs may need yet. What is cut is held from then on as
what the context can do without.

A binner is given as much again as all it has been given, or as near that as
there is memory for, so it asks few times. An index list lies in the last block
taken for its frame's, or in one as large as all those before it, so a pass of
many has few. Once the watchdog loses a job, its pass is written and its lists
are copied no further.

## Image layouts

The TMU finds every level of an image from its first level's address and size,
so `layout::ImageLayout` lays an image out as the TMU derives it
(`plans/GPU.md` GP9.7 decision 1). A 1D image is raster, each row whole
64-byte lines. Any other image keeps each layer's mip chain smallest level
first, its first level on a 4 KiB page of the memory's banks, each layer a
whole chain 64-byte aligned after the one before, and a 3D level's slices back
to back. A level is tiled by its size: a line of 64-byte utiles where it is no
wider or taller than one, UB-linear one or two UIF blocks wide where it fits,
and otherwise UIF, in columns four blocks wide, padded down each column so
pages of one bank lie half a page apart, and swizzled on odd columns where a
column is a whole page cache tall. Levels past the second take power-of-two
padded sizes from the first's; the second starts a page where it may be
swizzled; a four-sample image holds each level at twice its width and height,
its first level UIF. `ImageLayout::texel_offset` is a texel's byte in the
image.

## Texture state

The TMU reads a texture through two 24-byte records a lookup's configuration
words name: a texture state and a sampler state (`plans/GPU.md` GP9.7 decision
5). `texture` packs both as the 4.2 holds them. A texture state names the
first level of the first layer a view sees, 64-byte aligned, from which the
TMU finds every other level; the stride from layer to layer, or for a 3D image
from slice to slice of its first level; the first level's size; the levels
seen; the texture type and swizzle of the view's format and aspect; sRGB; and
where the first level is UIF, its column padding and whether its odd columns
are swizzled. A 1D image's height field holds only what its width overflows,
and a texel buffer is a raster row whose texels, fewer than 2<sup>28</sup>,
the width and height fields share (decision 12). A sampler state holds the
three filters, how many places an anisotropic one averages, the wraps, the
border, the comparison — none never passing — the levels of detail held to
0–15 and the bias in 8.8 fixed point, rounded as Mesa's packer rounds.

`Texture::of` is each format's texture type and swizzle, its missing channels
zero and its alpha one; a depth-stencil image's stencil is each texel's low
byte, read as an unsigned integer. The TMU holds no stencil apart from a
depth, and no 32-bit depth beside one, so `Stencil8` and
`Depth32FloatStencil8` have no texture. A depth is read through the colour
type holding its bits — `Depth16Unorm` as `R16`, `Depth32Float` as `R32F` —
because the depth types read a depth as its bits at the top of 24 over
2<sup>24</sup>: a 4.2 reads a 16-bit 59102 as 59102 / 65536, nearer the code
below. `Texture::compared` is the depth type a comparison reads, so a depth
view holds a third state for its comparisons. No colour type holds a 24-bit
depth, which `Depth24X8` reads both ways. The TMU compares a reference with a
depth as the depth type reads it too, so `texture::Reference` is what a
reference becomes first. It is multiplied by what all ones reads as, 1 −
2<sup>-16</sup> or 1 − 2<sup>-24</sup>, then held to nought and that. A float
depth's reference is given as it is. A reference equal to any code's depth
then meets that code exactly, and a reference past either end of a normalised
depth is held to it.

`image` is what `lib/gpu` makes of them. An image is laid out as `layout`
derives it, its requirements its size, its alignment and the one memory type;
placing it records its address, once, and zeroes every byte it spans, but for one
no pass keeps, which nothing reads uncleared. A view
packs its texture state as it is made: a cube array's twice, its cubes for a
sample and its layers for a texel access. A texel buffer packs its state, and
a sampler its state and whether its coordinates count texels, which a lookup's
configuration word carries. A view and a texel buffer hold what they give a
program's stream (`image::ViewWords`): their first level's sizes, layers,
levels and samples, the fourth channel a texel of zeros reads as, where their
first level's first texel lies, its slice and layer strides, and the six steps
of a texel's utile index (`layout::UtileStep`) its tiling takes. A view a pass
renders to also says how the tile buffer moves its level and layer
(`V3dView::moved`): where they start, how they are tiled and padded, and
whether a store moves every sample or averages them.

## The engine

One thread alone drives the GPU (`engine::Engine`, run by `rt::drive`). It parks
on a wait set (`rt::Watch`), made before the device is served, holding a nudge
that `run`, a context's loss or drop, memory or a pipeline let go and a refusal
of memory send, the machine's memory-pressure notice, and the GPU's interrupt
while its windows are mapped — the kernel unmasks a watched line before each
wait, and a GPU whose windows went back for a reset that failed clears nothing
it raises — and steps on each wake. An engine that can wait no more ends the
driver (`ServeFailed`), since without it every job would only wait out its
deadline. It makes a context's domain current, then puts each frame on the
binner and then the renderer, each started by writing its list's end address,
and each compute job on the dispatcher, started by writing its configuration's
first word last; each is answered by its interrupt.

- **Side by side** (`engine::lane`, `plans/GPU.md` GP9.11). The binner and the
  renderer are queues of their own, so a frame is written and binned while
  those before it are drawn, and the renderer has its next as it ends one. Up
  to three jobs of the one context current are in hand at once
  (`engine::MAX_JOBS`, which `lib/gpu` hands over: `Depth::of_one_context`)
  and up to eight frames of theirs, their memory bounding them first. A frame
  is begun early only where nothing its vertices are shaded from — its
  records, indices, attributes and what its vertex stages' bindings reach — is
  written by any frame in hand: `lib/gpu` judges it (`Commands::shades_beside`).
  What its fragments read is no bar, as frames are rendered in turn. The frame
  of a [picture copied or cleared](#copies-and-clears-of-images) is one of these:
  it shades nothing itself, and what is read from the buffer or image it lands in
  waits for it. Everything else — a transfer's frame, which lies in the context's one
  arena, and a compute job, which may read anything — runs with nothing beside
  it. A job is answered as its own last frame is rendered, whatever is in hand
  behind it.
- **While it writes.** The one thread writes the lists and answers the GPU, and
  a frame of 1,800 draws takes it milliseconds, so it looks at the GPU every
  eight records (`engine::ATTEND_EVERY`), and at each kibibyte of an index list
  it copies, which takes as long: a queue that ends meanwhile is given its next
  work then, not once the frame is written. A client copying into or out of the
  same memory holds it a piece at a time, each caller in turn
  (`carved::Carved`), so the engine never waits for a client's whole copy.
- **Caches.** The V3D's caches sit ahead of its MMU, indexed by device address.
  The L2T is flushed and every slice cache dropped before every start, once for
  what starts together, so nothing reads what another job or context left. A
  flush writes every dirty line back before it
  drops it, but for what the TMU's write combiner still holds, so one queue
  starts while another's programs write and nothing of theirs is lost. What a
  compute job or a draw's programs wrote through the TMU is cleaned back — the
  combiner first, then the L2T's dirty lines — once the work that wrote it has
  ended, before a frame is rendered, before the CPU reads or writes for the
  next, and before its job is answered; and a context is switched away from only
  once the same is done, so nothing it dirtied lands through another's table.
  Each clean is bounded by 100 ms (`engine::CLEAN_BUDGET_NS`).
- **Ordering.** The lists, an update's staged bytes and a dispatch's or draw's
  streams reach memory before the doorbell (`dma_wmb`), and what a frame
  stored or a compute job wrote is read only after its answer and its clean
  (`dma_rmb`).
- **The binner's memory.** A pass's binning starts with every tile's first
  block; each time it asks for more it is given a block of what its context
  keeps, or one made, or waits for one
  ([above](#the-memory-of-a-pass)): it asks once, and stands still until it is
  given some. A transfer's frame bins nothing, so never
  asks: it is given the arena's overflow pool once, and a second ask is a
  fault. What a binner was given is taken back before every binning starts, so
  none writes into another frame's.
- **Loss and reset.** A job past its deadline is answered by `lib/gpu`'s
  watchdog; the engine then resets the GPU, which stops it, before the job and
  the memory it holds go, and answers the context's other jobs lost, in hand and
  queued. A frame that cannot be written loses its context only once what is in
  hand has ended, with no reset. What the running context lets go wants an idle
  GPU, so while any waits nothing begins beside what runs, and what was let go
  by the time that ends goes before its next job; any other's goes, and a
  context gone ends, whatever runs. An interrupt nothing in hand asks for, a
  register that cannot be reached, a switch the kernel refuses twice, or a list
  that cannot be written loses the job's context as a fault, the GPU reset
  wherever it may still be running it; one raised while no job runs is cleared,
  so the line cannot storm. A switch the kernel refuses with the GPU's traffic
  stopped, or overtaken, resets the GPU and is made once more; one it cannot
  record loses the job's context as out of memory, the GPU untouched, and one to
  a domain it has let go with the GPU's grant loses it as a fault, nothing
  reset. A switch away from a context gone that the kernel will not make resets
  the GPU, which leaves no domain current. A cache that will not clean resets
  the GPU before the switch. A binner refused memory once its frame is the
  oldest in hand and nothing is left to make way would stand still for good, so
  the GPU is reset and the context lost as out of memory
  (`ResetCause::Starved`). Any job the GPU may still be running when it fails is
  answered at once, so the jobs behind it are not held to its deadline, but it
  and the memory it reaches are kept until a reset has stopped the GPU. A reset
  the kernel refuses leaves the GPU as it was, its domain current: each later
  job asks for the reset again and is answered lost while it is refused — never
  answered done unrun.
- **The hang report.** Before a reset stops work the GPU has in hand, the engine
  records which queues ran (`engine::Phase`, null between two pieces) and what
  the GPU's status registers read (`hang::PROBES`), and then what its activity
  counters counted of that work (`hang::COUNTERS`), each field null where its
  read was refused, ahead of the reset's own record. The registers are the hub's
  AXI configuration and interrupts, the core's interrupts and L2T control, each
  control list executor thread's state and next address, the binner's pool, the
  memory protection unit's state, configuration and refused address, the CSD's
  state, its running job's configuration and the workgroup it hands out next,
  and the front end's debug and error state. The counters are pointed at their
  sources at each settle and zeroed as work starts on a GPU that rests, so they
  count what has run without a pause since: the cycles, the CSD's active cycles,
  the QPUs' idle, shading, valid-instruction and TMU-wait cycles, the
  instruction and uniform caches, the TMU, the L2T's TMU traffic and memory
  traffic, the core's memory reads and writes, and the executor's binning and
  rendering cycles. `wrapped` holds a bit for each count, in that order, that
  passed 32 bits, as a cycle count does within a deadline. On the 4.2
  `l2t_tmu_write_misses` advances by cycles, not misses: thousands for one
  write, and every cycle of a write that never lands.

Each reset, failed reset, deferred end, clock refusal and hang report is
recorded through `lib/log`, as are the GPU being served and the rates its clocks
run at while it works, first and whenever they change (events 24950–24957,
listed in the crate's README). A domain the kernel refuses to end until a
reset is kept and asked again after the next one; one it has let go with the
GPU's grant is asked no more.

## The clocks

The GPU's own clock and the core clock are each held at their most
(`ClockClient::floor` at the rate the link describes as its most, asked at the
first raise and at each one after until the clock says) when a job starts with
the clocks at rest, and released once the GPU has idled 1 s
(`engine::REST_AFTER_NS`), longer than any display's frame interval, so work
arriving at a frame's cadence never waits on a raise. Both run at 500 MHz on a
Pi 4 as it ships. The display engine's driver keeps the core clock at what the
screen takes, 200 MHz at 1080p, and the clock's controller runs it at the
highest any holder asks, so an idle desktop's power is as it was. What contexts
keep only for frames to lie beside each other goes from that moment on, one
context's a step, so a job that comes meanwhile begins before the rest has gone,
which then stays. A clock that will not say its rate or change is recorded and
leaves the GPU running at the rate it has; the GPU runs at any rate, so neither
the jobs nor the reset wait on it.

## The QPU instruction set

`qpu` models a V3D 4.2 instruction as the hardware holds one, in 64 bits:

- an **ALU instruction** (`Alu`) issues an add and a multiply operation
  together. Each `Slot` holds its operation, its destination — a register of
  the QPU's register file or a magic address, an accumulator or a unit a write
  starts — its output pack and its operands. An operand is read from an
  accumulator or from the register file through the instruction's two read
  addresses, the second of which a signal may turn into one of 48 small
  immediates, or `rot` into how far across the lanes the multiply ALU's operand
  is rotated (`Rotation`), through an input unpack. The condition field holds
  each ALU's write condition and flag updates, or the destination of the signal
  that loads a value. The signals, with whether the second read address holds a
  small immediate, are one of the 27 combinations the V3D 4.2 defines.
- a **branch** (`Branch`) holds its condition over the lanes' flag A, which
  lanes' conditions it ignores by their multisample flags, where execution
  goes and where the uniform stream goes. An address or offset it carries is
  in bytes, a multiple of `INSTRUCTION_BYTES`.

`Instruction::decode` is total: a word decodes to the one instruction it
encodes, or is refused with a `Refusal` naming what the V3D 4.2 does not
define —

- an opcode and mux selection naming no operation;
- a destination an operation does not take, an operation lacking one, or a
  destination of a kind its encoding does not hold: the VPM loads write only
  the register file, `ldvpmp` among them as Mesa's packer requires, the magic
  bit naming the output segment for the loads that have one;
- a magic address, signal combination, flag combination or small immediate the
  V3D does not define;
- a rotation by a distance no reference shows, none and sixteen lanes among
  them, or with an operand read through the address that holds its distance;
- a branch condition, multisample-flag selection or uniform-stream destination
  the V3D does not define;
- a field the instruction does not read holding other than zero.

Mesa's table also names `fxcd` with mux A 1 or 2 and `fycd` with 5 or 6, but
its packer never emits them and nothing tells them from mux A 0 and 4, so no
canonical model can hold them: they are refused until the Pi shows what they
change. `Instruction::encode` refuses a model no word encodes. Models are
canonical, so every word that decodes encodes back to itself and every model
that encodes decodes back to itself — but for the operations
`AddOp::reorders_operands` names, the pairs the encoding tells apart only by
their operands' order, `fadd` and `faddnf`, `fmin` and `fmax`, whose operands
encoding puts in the order that names the operation. The forms no order gives,
`faddnf` and `fmax` of two operands of equal order, are refused.

One table places every operation in the encoding — its opcode, the mux fields
that name it or carry its operands, where its pack and unpacks sit, and what its
write address holds — and both directions read it, so encoding and decoding
cannot disagree. An instruction displays in the notation of Mesa's V3D
disassembler, but that every signal shows, where Mesa's omits `ucb` and `rot`,
the latter with its distance; opcode 187 with both muxes 2 is `iid`, which
Mesa's compiler emits and its decoder shows as V3D 3.3's `vdwwt`; and magic
address 44 is `tmuhscm`, which Mesa misspells.

## The compiler

`compile::compile` turns an entry point's `ir::Shader`, lowered by
`lib/shaderir` with `compile::lanes`' answer for what its pipeline fixes of
the stage (`program::Setting`), into a `program::Program`: its instruction
words, its uniform stream — one entry per read, in the order the program
reads, each a constant or a value the driver supplies at the dispatch or draw
— its thread count, its scratch, and what it runs as (`program::Form`): a
dispatch's workgroups, a draw's vertices or its fragments, and what the
hardware starting it is told. A batch is sixteen lanes, and a workgroup shares
batches with no other only where its size is a multiple of sixteen. It refuses
a broken front-end guarantee (`Refusal::Malformed`), a bound passed (`Budget`)
— a workgroup past `program::MAX_WORKGROUP_INVOCATIONS`, a program past
`MAX_INSTRUCTIONS`, `MAX_UNIFORMS` or `MAX_RECORDS` among them — memory it
could not have, and by name an operation the V3D does not run (`Unsupported`):
a write of an image declaring no format, 64-bit scalars, and a fragment stage
run once a sample.

A pipeline takes of a stage only what it needs, so what its outputs do not
carry is dropped before selection (`Shader::keep_outputs`): a coordinate stage
is its vertex stage cut to a vertex's place, and a fragment stage computes no
channel its targets have none of.

- **Values are the IR's.** Arithmetic wraps, division by zero gives zero, a
  shift past the width gives zero, a float converted to an integer saturates with
  `NaN` as zero, and an access past what its pointer reaches reads zero and
  writes nothing, each scalar by itself. Integer and bit operations,
  conversions, comparisons, rounding, sign, minimum, maximum and clamp agree
  with the software device to the bit, every `NaN` alike but beside a float's
  minimum, maximum or clamp (below), as does a float sum,
  difference or product, but where a constant settles it: a product with nought
  is nought and a sum with nought what it is added to, whatever `NaN`, infinity
  or sign of a nought the other is, none of which a shader may ask to be kept.
  A float operation reads a subnormal operand as a zero
  of its sign and may flush a subnormal result, as the V3D's arithmetic does:
  `ldexp`, `frexp` and the square root of a subnormal answer as of that zero. A
  minimum, maximum or clamp of singles is the hardware's own `fmin` and `fmax`,
  which nothing states the answer of beside a `NaN`; one of halves, and GLSL's
  numeric ones, are a comparison and a selection, flushed as the comparison read
  it. A quotient, a square root, an inverse square root, an
  exponential, a logarithm, a sine, a cosine and an arctangent agree within
  the precision Vulkan states for each, a reciprocal and an inverse square
  root being the SFU's as it answers them, which Mesa's compiler for the same
  hardware takes them to be good enough for and `gpucheck`'s corpus holds them
  to; every function whose precision Vulkan inherits from a formula is built on
  that formula. Where
  GLSL or Vulkan leaves a value open — a root of a negative, the sign of a
  zero, which operand a minimum, maximum or clamp answers where one is a `NaN` —
  the V3D's need not be the software device's. A fragment's place converted to an
  integer is the column or row the hardware counts (`xcd`, `ycd`), whatever copied
  it. A comparison's answer is
  a `Sense` every user must take, so no selection reads a flag in the wrong
  polarity.
- **16-bit scalars** (`compile::{narrow, halves}`, `plans/GPU.md` GP9.9) lie in
  their word's low half, its high half clear. A half is computed as the single
  it is and rounded once, to the nearest and a tie to even. What adds, compares,
  multiplies or converts one reads it where it lies, through its operand's
  unpack, and a sum, a difference, a product or an integer made a half is
  rounded by the ALU that computes it, over a word whose high half is clear; the
  SFU's functions read and leave singles, so a half is unpacked for them and
  rounded after. A 16-bit integer is computed in its whole word, whose high half
  is cleared only for what reads the word whole; two signed ones are ordered at
  their words' tops; and a product is `smul24`'s, which reads no rtop. A half
  goes from a vertex to a fragment stage as its single, rounded once it is
  interpolated, and a 16-bit integer as its word; a colour target takes a half's
  single and an integer's word, a signed one's sign carried up it.
- **Divergence.** Each lane's execute register holds the block it waits for;
  blocks run in structured order, each falling into the next and enabling its
  waiting lanes. Every block laid between one whose lanes part, or that runs
  predicated, and the farthest it leads on to is predicated too, so a lane that
  left early — by a `break`, a `return` or a case of its own — runs none of what
  it is carried past, and a block that is not predicated is only ever come to by
  lanes that all wait for it. A block no
  lane waits for is skipped where enough work follows — an `if` of one block
  among them, and not where that way the batch may have ended already — and a
  loop repeats while any lane waits for its header. A block every lane comes to
  from the one before it enables none. A choice that only discards fragments, the
  rest going on past that, parts nobody (`Flow::drops`): those discarded run on beside
  them and cover nothing, as a lane beside a primitive does, which every access, every
  operation across the lanes and every vote leaves out, so what follows is predicated
  no more than without it. It parts them where a loop its lanes go round together comes
  after, since a batch discarded whole has no vote to leave one by. Stores, atomics and
  an edge's copies
  are predicated on the lanes taking them. Every lane issues each TMU access:
  one that must not — out of bounds, or not running the block — sends it to
  its context's discard region (`program::Uniform::Discard`,
  `program::DISCARD_BYTES`), so no lane reads back what the TMU last held for
  another. No skip crosses a barrier, and none but one to the program's end,
  where every lane has ended, passes a loop's latch; one
  stopped at a latch lands in blocks the skipped block still dominates, so
  every value they read that the skip passed is zeroed first, at the entry of
  the first block skipping there, but for a phi made whole before the loop,
  which lanes that left it still hold. What is read past a loop its lanes leave
  apart is kept for each as it goes, on the ways out that lead where the value
  has been made, since the turns that follow write over it. Every machine block
  is numbered before any is selected, so a branch aims at its block, and a block
  selected into other than the blocks numbered for it is refused.
- **Subgroups** (`compile::group`, `plans/GPU.md` GP9.10). A subgroup is a
  batch. The 4.2 computes across its lanes by nothing but a rotation of one
  accumulator, so every operation is made of those: a fold no order changes
  takes in, at rotations of one, two, four and eight lanes, as many as it has
  already, or, of one word alone, three times as many at each of two steps; a
  scan is the first but for the lanes a rotation brings past the last, which
  keep what they have; a sum or product of floats takes each lane in its turn,
  as the IR has it, and a scan of one shows every lane each in turn, of which it
  takes those up to its own; a broadcast rotates its lane to the first, whose
  value `r5rep` gives them all; and a ballot is the fold of a bit from each. A
  lane takes part where it runs and has multisample flags, which one a primitive
  leaves uncovered has none of, nor one the hardware never started: what that
  holds may be another context's, so it is given what changes no answer before
  any other lane reads it. A lane beside a primitive its quad reads answers
  nought. A dispatch's program asking for one keeps its workgroups apart
  (`ComputeForm::apart`), a batch or more to each; one asking for none shares
  its batches as it would. What crosses the lanes lives in accumulators from
  where it is written to where it is last read (`select::Kept`), given them
  before anything else is placed.
- **Vertices** (`compile::vertex`). The program reads the numbers the hardware
  counts from the VPM and adds what the draw numbers them from; fetches each
  attribute it reads through the TMU, held to the last element its buffer
  holds whole, as whole words where its pipeline proves them aligned and else
  as the words holding its first and last byte, shifted; and decodes each
  channel as the software device does. Whole words lying in one block are fetched
  at once, in a block of code of their own beside one fetching each alone, for a
  draw whose buffers are bound elsewhere. At its end it writes the VPM: for the
  renderer, a vertex's place on screen, its depth, one over its W and its
  components; for the binner, its clip-space position and place; for either, a
  point's size, held to 1–512.
- **Fragments** (`compile::fragment`). The program loads its varyings as it
  starts, one a word, in the order its vertex stage is told to give them, each
  interpolated by the W at its pixel's centre or centroid, without one, or
  flat. A point's place on its square comes ahead of them, its row counted up
  from the lower edge, so the program takes that from one. Where it takes a
  derivative, a sample's own level or a level's query
  (`FragmentForm::quads`), its quads' helper lanes load, sample and branch
  with the covered ones, and store nothing; elsewhere nothing is loaded for
  them. Its samples are tested before it runs where nothing it does could
  change what the tests write, or where it asks for that; else it writes its
  depth to the tile buffer once its mask, its alpha and its discards have
  narrowed what it covers, and the tile buffer tests them then. Its colours
  follow after its last thread switch, half floats where the target blends and
  words elsewhere.
- **Blends** (`compile::blend`). The hardware clamps what a fragment writes to
  the range a finer-held target's texels have, before its blend and not after,
  so a target is blended by the tile buffer only where a blend cannot leave
  that range (`ColourForm::blends_by_tile`): a normalised one's by what shares
  one whole between its terms, an eleven-bit float's by what takes nothing away.
  Elsewhere the program blends: all its equations need of the fragment, its
  alpha and the blend's constant is computed first, a factor of an alpha once
  for every channel; then, after the last thread switch, it reads back every
  sample of each such target, before it writes any depth or colour, and writes
  what the equations leave for the hardware to clamp. From its first read a
  thread holds up others sharing its pixels: a premultiplied blend for
  nine instructions. The draw's record asks for one primitive to a batch
  (`Asked::ONE_PRIMITIVE`), so no batch holds two fragments of one pixel.
- **Memory.** Loads queue until something needs their words, the TMU's queues
  would overflow, or the block ends; one thread switch then collects them all. So
  that several do, each run of a block that writes no memory but a lane's own goes
  by how deep its instructions lie in lookups (`compile::lookups`): what the first
  lookups are worked out of, then they, then what the next are. A
  queued word is collected before anything computes on it, and an instruction
  reading or writing a word still queued is refused rather than emitted, since
  allocation could hide that read from admission behind an earlier occupant's
  write. A 16-bit scalar is loaded and stored by an access of two bytes, which
  reaches no other. A scalar lies in its buffer where its offset is below how
  many places one of its size may start at, worked out once in a block; and an
  index into a run-time array is held to what a pointer reaches by one
  comparison, where the compiler knows the offset it is taken from.
- **Words moved together** (`compile::runs`, `plans/GPU.md` GP9.13). One access
  moves up to four words of a lane, wrapping at the end of the block of sixteen
  bytes it starts in, so a value's words are joined only where its pointer's
  steps say, for every lane, that one block holds them; two 16-bit scalars are
  joined into a word where they are one. A load is held to its buffer by its first
  word, and each other it brings is cleared in a lane whose buffer ends before it.
  A store joined so writes nothing in a lane its buffer's end cuts, whose words are
  then stored one by one: a buffer ending where a block does cuts none, and every
  lane branches past that. An access at a place the compiler knows carries no
  check: its address comes from the stream, which whoever writes it points at zeros
  where the buffer does not hold the bytes (`Uniform::Within`).
- **Images** (`compile::image`, `plans/GPU.md` GP9.7). Each image operation is
  a TMU lookup — its configuration words read from the stream by `wrtmuc`, its
  data and coordinates, then the write issuing it, in one run no thread switch
  breaks — or words of the stream: a query of a view's sizes, levels or
  samples. A record's texture state, a sampler's state and the view's words
  (`program::ViewField`) are named in the stream and written by each dispatch
  (`program::Record`); a sample or gather comparing a reference names its
  view's comparing state (`RecordKind::Compared`) and gives the TMU the
  reference carried by the view's three reference words
  (`ViewField::ReferenceScale`, `ReferenceFloor`, `ReferenceCeiling`), so one
  program compares through every depth format. A texel's fetch, read or write
  is held to its view: a lane past it looks up the view's first texel and
  reads zeros but the view's alpha word, and its write is not issued. A
  sample's level is given, taken from derivatives in the shader, or found by
  the TMU from its quad's coordinates, moved by a bias and averaged
  anisotropically as its sampler says; a level's query is the TMU's answer; a
  gather's texels come back in the TMU's raster order and are answered in the
  software device's; a computed gather offset is held to -8 to 7. A texel
  pointer is the byte of its texel in its image, a row's for a 1D image and
  otherwise one index of its utiles the view's steps spell out, each product
  with its own `multop` since a thread switch loses rtop, which an atomic
  reaches as a buffer's. A write is packed in the shader as the declared
  format, as the software device encodes it. A descriptor element that varies
  issues the operation for each descriptor of its binding, each lane keeping
  its own. A lookup queuing more writes than a thread's share of the TMU's
  input queue runs the program on two threads. A lookup is asked for the words
  something reads and no others, and where the module asks no more of them than a
  half holds it returns halves, two to a word (`Uniform::Sampler`), which admission
  holds to the words the program collects.
- **What is left twice, or for nothing, is not run.** Blocks a structured
  construct alone kept apart are joined, a write every path makes another over
  before anything reads it is dropped, a copy of one value is read where it
  was copied from, a variable as what it was last given, and an
  unpacked half where it lies, and what then has no
  reader goes (`compile::{join, dead, copies}`). A variable's is known in the
  block that gives it and those only fallen into from there; given to the running
  lanes alone, it is known for them until which those are may change
  (`compile::turns`). Read so, an operation is made
  what it comes to where that is known (`folds`): a product by one what it is of,
  a sum of constants or the reciprocal of one a constant, a sum reading a negation the difference, a
  negation carried through a product to what reads it, and a magnitude a
  multiplication's own operand form.
- **What is worked out twice is worked out once** (`compile::again`). Two
  instructions doing the same to the same values leave the same, so where one runs
  before the other however the program goes, what reads the second reads the
  first.
- **Flags are pushed no more often than they change** (`compile::flags`). Where
  all that reads a Boolean tests it, the comparison it was made of is made where
  the test was, and a push of what flag A has held for a few instructions is
  dropped: one held longer would keep back the switch of threads that all its
  readers must run before. Of the two a
  choice is between, one that nothing else reads is made where the choice goes, so
  only the other is copied (`compile::picks`).
- **Each straight run is ordered before registers are given**
  (`compile::{graph, order}`): what most waits on first, each instruction beside
  one for the other ALU, and sooner where it is the last to read what it does; and
  past as many values as the threads share registers for, by what lets go of them.
  A run goes on past the thread switches that wait for the TMU, so what has nothing
  to do with a lookup fills the words it is issued and collected in. What waits on
  other threads, a read of the pixel, comes after all that does without it, and so
  after all that crosses the lanes: one covering nothing then holds another's pixel.
- **Registers** are allocated by linear scan over the program's order, each
  interval widened over the loops it crosses. A copy takes what it copies and a
  result what its operand leaves, where they are free. Accumulators hold
  intervals no thread switch or varying's load crosses; the register file is 32
  registers at four threads and 64 at two. Where it runs out, a uniform is read
  again where it is next wanted, uses close together sharing a read, before any
  other value has to give way. A program is tried up to five ways
  (`compile::ATTEMPTS`). At four threads with all of the above it is taken as it
  is. Else it is tried at four with its lookups asked for as they are come to,
  which holds fewer places and answers at once, and at two threads with all of
  it; and the one of four threads is taken where it is no more than a sixteenth
  the longer, since two threads all but fill what each waits for of the TMU
  (`plans/GPU.md` GP9.20 decision 4). Past those it runs at two threads without
  what may hold more values at once — lookups gathered, what is worked out again,
  flags and choices settled, runs ordered — spilling to scratch through the TMU,
  since what is spilled comes back only to the lanes that ask for it; and last so
  with its stores waited for before anything but another access, since nothing
  computed while one is under way may be spilled. What a shader has worked out of
  it, whichever way it is then tried, is worked out once (`compile::survey`).
  One selected into more than four programs' worth of instructions, or whose own
  values take as many temporaries, is refused as it passes them; and one way
  coming to more than a program may be is only that way the less. A value's spill code — a fill before each use, a store after each
  definition — goes round every window it would fall in: an access of the TMU,
  what crosses the lanes, and a write of flag A or rtop with what reads it,
  since its thread switch loses both. A value read or written inside that last
  is held over it all the same, so is spilled once nothing else may be. A flag A
  pushed from registers or immediates, with what updates it, needs no window: it is
  pushed again after the switch, what it is made of filled first, and the execute
  register, which most of them are of, is never spilled. A word the next instruction
  completes — one a flag chooses between two values, or a half rounded over
  another — is stored once, after both. A store writes its data before its
  guard, whose flag lives to the address. A round spills every value its scan
  runs out of registers for, in one rewrite, and what stands in for one lies
  where it had to: an SFU's result in the register file, and what the program's
  last instructions read past the registers the next thread is started with.
  Where each lane's scratch lies is worked out once, as the program starts, for
  its spills and the variables it holds there alike.
- **Multiplication** pairs every `umul24` with the `multop` that sets the rtop
  it adds, even for operands narrow enough to need no cross terms, so no product
  reads an rtop the program did not set. A product by a power of two is a shift.
- **Division** is by way of singles (`compile::math`). A word's quotient is two,
  of the dividend and of what the first leaves, by one reciprocal taken a little
  short so that neither passes the truth, and one correction; a 16-bit integer's
  is one, by a reciprocal taken a little over, whose whole part is the quotient.
  Each refines the SFU's estimate once, and is exact wherever that lies within
  2<sup>-12</sup> of the truth. A divisor known to be a power of two takes a
  shift and a mask.
- **Scheduling** lists each straight run after allocation, pairing an add and a
  multiply operation and merging the signals the 4.2 combines, under its
  sequence rules: two register-file reads or one beside a small immediate, one
  peripheral access — a lookup's configuration word may ride beside a coordinate
  — and one uniform read an instruction, the SFU's latency, a thread switch's
  and a branch's delay slots, the last thread switch and the program's end, each
  of whose slots the words before it fill where they may. Its dependences are
  linear in the run, each instruction's on the last that orders it — the last
  writer of each place it reads or writes, the readers since of each place it
  writes, the last flag writer, and the last of those that keep their turns: what
  a peripheral is given or gives back in order, a thread switch, and what sets or
  reads rtop or the lanes' coverage. A uniform's place in the stream is where the
  schedule puts its read. An SFU's
  result is neither read nor overwritten before it lands, and what is written,
  in the run or just before it, is rotated no sooner than two words on: an
  instruction writes its lanes four a clock, and the next would rotate some of
  them as they were. A word tries a bounded number of the candidates it refuses
  before it is closed.

## Admission

`admit::admit` holds a program to what its pipeline fixes of its stage
(`program::Setting`) and to its layout (`admit::Layout`) before the driver
runs it, each instruction by itself and then along every path:

- every word is an instruction the V3D defines and one the compiler emits for
  the program's stage; every branch lands within the program and outside every
  delay slot; the sequence rules hold; and every path reaches the program's
  end;
- every register, accumulator, flag and the multiplier's rtop is written on
  every path before it is read — the payload alone written at entry, a thread
  switch losing the accumulators, flags and rtop, a half written into a word
  nothing else wrote leaving it unwritten — so no context reads another's
  leftovers; and no place is written twice at once, nor where an SFU's result is
  yet to land, as nothing says which of the two is left there. Every lane runs an
  SFU's operation, a `multop`, a wait and a read of the VPM;
- the TMU's data and addresses and a sync are written whole, so every lane
  that computes issues each access and reads back what it asked for — each
  covered lane, or each of its quad where a fragment stage's lanes read their
  quads' others — and the TMU's queues stay within a thread's share of them, a
  store's data and its address among what it has waiting;
- a lookup is one the TMU is known to run (`lookup::Lookup::shape`): its first
  configuration word its record's texture state, its second, which none goes
  without, its sampler's for a sample and flags alone for a texel's access, and a
  third of only a lookup's fields, its parameters written after them, whole and
  once each. A reference is given exactly where its record's state compares, a
  level found from a quad only where lanes read quads, a texel written as the
  words its format takes, its issue predicated only for a write, its writes
  within a thread's share of the input queue, and nothing of it left across a
  switch or beside a general access: what the TMU answers of any other is not
  known, and of one that never says whom it is for it is known to leave a quad's
  uncovered lanes what another context did;
- the uniform stream is read at one position on every path and never past its
  end, nor moved past it by a branch, as the QPU fetches ahead, each entry one a
  dispatch or draw of its stage supplies;
- a vertex stage reads of the VPM the rows the hardware fills for it alone,
  and none once it has written one, and writes every row it gives, waited for,
  on every path, since the VPM holds what another context's vertices left;
- a fragment stage reads the payload its record asks for alone, loads exactly
  its varyings on every path, covers no sample the walk does not prove its
  lane's own — one would show what another context's fragments left — and
  writes the tile buffer after a last thread switch of its own alone, whole,
  each target once in order, as its pipeline states: that switch waits for the
  fragments before it to be done with its pixels, which a program started past
  it never does;
- it reads the tile buffer only where its pipeline has it blend, as stated and
  before it writes any, and once it has takes nothing from one lane to
  another, branches on nothing and hands the TMU nothing: a lane beside no
  fragment may have read what another context left there;
- from the instruction that first reaches the tile buffer on, to read or to write,
  nothing goes by the lanes' coverage: none of it is read, narrowed or voted over, and the TMU, which
  answers the covered lanes, is given nothing. A depth written there takes from
  it the samples it hides;
- nothing crosses the lanes — a rotation, a spread through `r5rep`, the first
  lane of a flag — but what the program is proved to have made in every one of
  them, or to have written over in each its coverage says was given nothing: a
  lane never started holds whatever its slot's last thread did, which may be
  another context's. What the coverage says is so until it is narrowed, as a lane
  narrowed to nothing is given none of what the TMU is asked after. None does where
  workgroups share a batch; an accumulator is
  never rotated by the instruction after one that writes it, which would take
  some lanes of it as they were, another context's among them; and an ALU writes
  no `r5`, which gives each quad's others what its first lane holds;
- and the bindings, workgroup size, workgroup memory and scratch are within
  the layout.

A refusal names the first instruction found wrong, where it is one
instruction's.

## The compile sandbox

The compiler runs in a sandbox worker (`lib/sandbox`), the driver's own binary
in a worker role, as `service::SERVICE`, under `service::WORKER_MEMORY`: a
compile's working set follows its module. Each pipeline has a worker of its
own, started with its first request and retired after its last — a render
pipeline's three programs are compiled in turn by one — so no client's module
reaches a worker that compiled another's. The driver starts it by spawning
`@self`, which the kernel runs from the verified image it keeps for a driver
whose authority admits a spawn: no program store resolves a driver's path, and
the worker is the bytes the load gate verified. The spawn takes
`CAP_SANDBOX_SPAWN`, which the driver's manifest requests and the autoload
ceiling admits; the worker holds no capability and none of the driver's
grants. The caller-side `service::compile` sends the module's bytes as the
driver admitted them, its entry point's place, what the pipeline fixes of the
entry point's stage, the values its specialization constants take, and nothing
it has not checked: a name no entry point of the stage has, or a request past
a frame, is refused unsent. The worker decodes, validates, specializes, lowers
and compiles the module itself and answers the program or the compiler's
refusal (`service::CompileService`, total). The program is believed only once
admission passes it for the setting asked for; a reply that breaks its grammar
or is refused admission retires the worker as a crash does. Every program
within the compiler's bounds is answered in one frame. The driver's own
programs, pinned modules, are compiled through one worker as the driver
starts. A compile answering no program is told to `lib/gpu` as out of memory
where the compiler or its worker ran out, too large where a bound was passed
or the worker was killed, malformed, a missing entry point, and otherwise
unsupported.

## The QPU model

`model` (feature `test-support`) runs a program over a dispatch: batches of
sixteen lanes with their payload, the register file divided among threads,
accumulators and flags, the uniform stream, the TMU's general memory operations
and their queue, an SFU's result landing as the next instruction runs, a thread
switch losing what it loses and a
barrier across a workgroup's batches. Its QPUs run one after another, each its
threads in turn at their thread switches, so a batch reading what a later QPU's
batch writes, with no barrier between, reads it unwritten. It runs a draw's
stages a batch at a time: vertices given the rows of the VPM the hardware fills
and answering those they wrote (`run_vertices`), and four quads of fragments
given their payload, coverage and varyings and answering what they wrote of the
tile buffer (`run_fragments`). Every lane of a thread runs each instruction,
started or not, and one given nothing — never started, or passed over by a load
— holds what `Supply::leftover` names. Its SFU is correctly rounded, or as
coarse as `Supply::sfu_skew` sets for the reciprocal and the inverse square
root; its other float operations flush subnormals, as the V3D's arithmetic does.
A half is rounded to the nearest, a tie to even, and leaves its word's other
half as it was; an access of two bytes reads them into a word's low half, the
high half clear, and writes a word's low half alone. It faults on what admission
rules out — a read of what nothing wrote, a register past the thread's part, a
uniform past the stream or a branch to past it, the TMU's queue overflowed, read
empty or left holding words, a row of the VPM, a varying, a coverage or a tile
write out of turn, the coverage gone by once the tile is reached or voted over as
it is narrowed, a place written twice at once or as an SFU's result lands there,
an accumulator rotated the instruction after it was written, and, of the three
instructions a thread ends in, a register written, one its successor is given read
or work begun; a workgroup of no invocations or past
`program::MAX_WORKGROUP_INVOCATIONS` — on a program or stream with nothing past
it for the QPU to fetch, and on a memory access past its memory and a runaway.
Its reading of the 4.2 is Mesa's (MIT) and, of what crosses the lanes, that of
the tests Idein runs on the board (`py-videocore6`, MIT, and `qmkl6`,
BSD-3-Clause), but for how soon a rotation may follow a write, which a Pi 4
showed; so the Pi, not the model, is the oracle (`plans/GPU.md` GP9.6).

Its TMU (`model::tmu`) runs a texture lookup as Mesa reads one (GP9.7 decision
13). Up to three configuration words come by `wrtmuc` — the texture state's
address and the words returned, the sampler state's and whether each word is a
channel's or two halves, offsets and a gather — and the coordinate registers in any order before the
write that issues it: `tmusf` a fetch, or a texel written of its own words of
data; `tmuslod` a sample at the level `tmub` holds, a level of zero where its
coordinates count texels of a one-level texture; `tmus` a sample at the level
its quad's coordinates give it, `tmub` its bias, that level's query, or a
gather; and `tmuscm` a cube's of any of them. It reads both states from memory
and finds each level where `layout::Chain` lays it from the state's first.
Texels decode as their type holds them, sRGB made linear, a depth type's as a
4.2 reads it; a border replaces their channels before the swizzle; a
comparison compares the reference with the depth as its type reads it, as a
4.2 compares a 16-bit 59102 as 59102 / 65536, and filters the results. A
fixed-point depth's reference outside 0–1, which no run has measured, faults,
since a program holds it there itself. A gather returns its footprint's
channel in raster order. It filters exactly, picking texels and averaging an
anisotropic footprint by `tairix_gpu::addressing` as the software device does.
A texel narrower than a word is read and written through its own bytes alone,
as the TMU writes through a byte mask and reads whole lines of mapped pages,
so a texel buffer ending mid-word is reached to its last texel and no
neighbour is rewritten. It faults where Mesa's reading is silent — a level
found from a quad by covered lanes alone, a third word of halves, a sampler for a
fetch, a coordinate written twice or not by every issuing lane
(`lookup::Lookup::shape`) — on what its texture does not hold — a fetch or
write past it, a state whose levels lie elsewhere — and on writes
toward one access past a thread's share of the TMU's input queue or left
unissued at a thread switch.

## The GPU model

`gpu_model` (feature `test-support`) stands in for the GPU and the kernel behind
the `platform::Platform` seam: domains, carves, the clients' regions mapped into
them, the switch and the reset; the registers the engine drives; the control
list executor running a frame's lists, read from memory; and the CSD running a
compute job's program on the QPU model over its workgroups, the interrupts each
raises. Its binner (`gpu_model::bin`) runs each draw's coordinate stage, writes
its primitives into the lists of the tiles they may reach, and asks for memory
once those outgrow what it was given; its renderer (`gpu_model::frame`) runs the
vertex and fragment stages, covers, interpolates, tests and blends with
`lib/raster` as the software device does (`gpu_model::draw`), and moves each
tile between memory and a tile buffer holding it as its target's format is held
(`gpu_model::tile`), so a picture is the software device's wherever both hold it
exactly. Its counters are zeroed and their wraps cleared as the hardware's are,
and a test sets what a register reads as the GPU's own state
(`Model::set_register`). An engine stepped on a thread of its own, as its `Run`
steps it, parks on the nudge the backend gives the model (`Model::await_nudge`)
while the GPU has neither work nor an answer for it.

It holds the driver to the rules the hardware and the kernel set, recording a
`Breach` rather than hanging: the caches flushed since the CPU last wrote a line
the work started reads, and since work whose answer was taken wrote any, and
cleaned before a switch away; every packet in its place, everything a draw reads
stated for it, no index read past its buffer, and what the executor fetches past
a list reached; a rendering list only over the frame its binning wrote; the
binner given the tile memory its frame needs and holding no overflow pool an
earlier binning was given; a vertex put where its position and viewport put it,
by both of its stages alike; a fragment's samples tested where its record says,
and something written of the tile by its program; no tile stored, tested, read
or blended against while it holds what a tile before left there, and none left
past its clamp's range by a blend of its own; no early depth hiding what the
tests would pass; a compute job configured as the driver configures one; no job
queued over one its queue has not yet run; no access outside what the current
domain holds; no store to memory the GPU only reads; no L2T cleared while it
holds what the TMU wrote and no such memory reached before it is cleaned; no
register touched while the GPU is held; no domain ended while current or holding
memory; none of the current domain's memory let go while the GPU runs; no
client's bytes settled while work in hand writes them, or while the caches hold
what the GPU wrote there; and no job started without a domain current or the
clock asked to work. A program the QPU
model faults on is a breach too.

Work may be beside other work only where neither writes a line the other
reaches (`gpu_model::beside`). The model records the lines every piece of work
reads and writes, and those the CPU does while any is in hand: given to the GPU
and its answer not yet taken by the driver, so perhaps running, whether or not
the model has run it. Two that meet are a breach whichever ran first, so one
order finds what another would have got wrong. A flush leaves dirty the last
256 bytes the TMU wrote, as a Pi 4's combiner does. The lanes sent to their
context's discard region use nothing they read there, so it alone is anyone's.

Where a Pi 4 may run fragments before the tests their draw asks for first, it
always does: once a program of a frame has written depths itself, whatever the
frame draws after it, in that tile and every later one, is tested only when its
program has run.

Its `Knobs` make it misbehave as a healthy GPU never does: a job that never
ends, a binner asking for memory it does not take or its lists taking more than
they need, a machine short of memory, carves, clients' regions, switches and
resets refused, a
cache that never cleans, a clock that will not change and a core
stating no QPUs; one, `late`, runs a healthy GPU's jobs in their own time, a
binning's resumption with its pool among them, each reading memory and raising
its interrupt only once delivered, of whichever queues a test picks; and one,
`order`, runs one queue at a time in an order drawn from a seed, as it is
delivered and now and then as the driver looks at it. Its reading of the 4.2 is
Mesa's and the GPL-2.0+ `v3d` driver's, so the Pi, not the model, is the oracle.

## Verification

### The instruction set

- Every V3D 4.2 vector of Mesa's disassembler tests (MIT) decodes to Mesa's
  text and encodes back to its word, including with the operands of each
  `fadd`, `faddnf` and `fmax` swapped. These vectors are the one check of the
  instruction set no reading of TAIRiX's wrote.
- Every combination of each ALU's opcode, muxes, magic bit and a spread of
  write addresses, every signal and condition field, and every branch
  condition, multisample-flag selection, destination and uniform destination
  with a spread of offsets and read addresses either decodes and encodes back
  to its word or is refused; no combination names two operations.
- Every slot model of every operation encodes and decodes back to itself or is
  refused.
- Each refusal is named by a test in each direction it can arise in.
- `tests/fuzz_qpu.rs`, enrolled in `cargo xtask fuzz` as every harness below
  is, holds random words, and words a few bits from ones that decoded, ALU
  instructions and branches alike, to the round trip, and every model mutated
  in any one field from a decoded one to it as well.

### Compiled programs

- Every pinned pass, compiled and run on the model, leaves its buffers as the
  software device does to the bit; so does every integer operation over
  operands at its edges, an index past a buffer's list however its bytes come
  round, and programs of divergent choices, per-lane loops,
  breaks, switches, atomics, workgroup memory across a barrier, private arrays
  in scratch, push-constant loops, small workgroups, early returns, spills,
  and a loop whose latch reads what a skip passed. Each divergence defect
  found has a test of its own: a lane leaving a loop for the next block, a
  value a lane leaves a loop with, one that other lanes left before it was made,
  a return in one arm of a uniform choice and before a barrier, lanes never
  dispatched keeping a loop going, an inner loop's latch, a switch of one edge, a
  latch's phis when no lane enters the body, a swap on a divergent back edge, and lanes leaving a switch, a loop or
  the stage from within other blocks while the rest stay, which are to run none
  of what lies between.
- A workgroup of 256, its batches on several QPUs whatever threads it runs as,
  shares its workgroup memory across a barrier as the software device does;
  with a memory barrier alone, its first invocation reads its mirror
  unwritten. A workgroup holds what the core's QPUs run at once, and the
  compiler refuses workgroup memory a word past what the V3D holds and scratch
  past what an invocation holds.
- Every selection the tests compile reads no temporary that is not written
  whole on every path to it, checked before allocation, where a register's
  earlier occupant could hide such a read from admission.
- A word's quotient and remainder are exact on either side of the multiples of
  divisors of every width, given and known to the compiler, and a 16-bit
  integer's beside a multiple of every divisor, on an exact SFU and on one whose
  estimates are 2<sup>-13</sup> out.
- Every half makes to the bit what the software device makes of it, by each
  operation of one whose result Vulkan defines so, and every single beside a tie
  of two halves rounds as its mode names; pairs of any bits agree by each such
  operation of two; and a function answers the software device's half or the one
  beside it. Every operation of 16-bit integers agrees at its edges, by
  constants too, and what a word holds past its low half never shows: past a
  branch, in a loop, as an index or a selector, or widened. A 16-bit scalar of a
  buffer, a structure or the push constants is reached alone, either half of its
  word. No half is unpacked for an operation that reads one where it lies, and
  each is rounded by the ALU that computes it, but for a product neither of
  whose operands ends there.
- Every float operation lies within its bound of the software device over
  operands drawn for its domain and the special values, subnormals among them,
  on an exact SFU and on one whose reciprocal and root are a step of a single
  out: on its operands, or on them with each subnormal flushed. An integer or
  truth result
  agrees to the bit, a packing's among them.
- A copy is read through only while what it copied still holds, and only where
  an instruction can name it; what nothing reads goes with what only it read,
  but nothing with an effect does, nor a first value some path still reads;
  and blocks a straight run makes one are joined, every branch following what
  it lands on.
- Random straight runs of every kind of instruction — sums, products, halves,
  flags, lookups, magnitudes and negations — give away after each pass what they
  gave before it, and each pass does what it is for: work done twice is done once
  and work on one way alone is not, a comparison is made where its Boolean is
  tested and a flag held is not pushed again, a choice is made where one of its two
  is, loads that want nothing of one another share a wait and keep their side of a
  write, and an order holds no more at once than there are registers.
- The allocator's spill code never splits a flag from its reader, even two
  blocks on, and a value defined inside a TMU window is stored past it; where
  flag A was pushed from registers or immediates, inside a block or carried in
  from one that pushed it, the spill code pushes it again after its thread switch,
  with what updated it, and nowhere what it was made of changed since or a way in
  held another flag. What stands
  in for a spilled value lies where that value had to: an SFU's result in the
  register file, and what a thread's end reads off the registers its successor
  is given. A uniform is read again before any value gives way to it, and where
  four threads hold no more nothing is spilled at two that fits there. Loads past
  what the registers hold together are asked for apart, and every way a program
  is tried in leaves the same. More values than two threads hold come back from scratch as they were, whole words, halves,
  functions' results and values a flag chose, which no spill code parts from
  their flag. A divergent block's values, held at two threads or spilled under
  its lanes' activity, stored or carried out through phis, leave its buffers as
  the software device does. The range maximum an interval's widening over its
  loops looks up agrees with a scan over every run.
- The scheduler keeps an SFU's result from being read or overwritten before it
  lands, lets an overwrite join its reader in a word, never lets a read join
  the write it reads, interpolates one varying a word, and ends a thread among
  words its successor does not meet, whichever of the SFU's results it ends on.
- Compiled image operations on the QPU model answer as the software device
  does: storage reads and writes, fetches at a level and offset, samples
  through every filter and address mode, cubes, arrays and volumes, a depth's
  samples and fetches keeping its code, comparisons through each depth type, a
  depth compared with its own fetch answering as equal, sampled and gathered,
  from code nought to all ones, a reference a whole one past either end of a
  normalised depth held to it, gathers at constant, computed and four offsets,
  queries, texel-pointer atomics in every tiling, texel buffers, and a texel
  written in each storage format the software device writes — a level from
  derivatives to within the SFU's estimates. A descriptor each lane names,
  which only the IR yields, answers each lane's own, and a four-sample image's
  samples are fetched from its doubled level. A storage image or texel buffer
  whose binding names no format reads every storage format as the software
  device reads it. Each view's words and record's state land where a dispatch
  writes them.
- A vertex stage's every attribute format is fetched as the software device
  fetches it, from whole words and wherever its channels' alignment lets an
  element start, stepped by vertex, by instance or not at all, past its buffer's
  end and in as many as a draw binds, given to its stage as words and as 16-bit
  values. A vertex gives the binner and the renderer one place, a point's size
  held to what a point may be and a stage placing nothing noughts.
- A fragment stage's varyings are interpolated as declared, halves and 16-bit
  integers among them, the most of them spilled and still loaded in turn; its
  derivatives are its quad's, and made before it reads a pixel back; a lane beside a
  covered one reads what its quad needs and writes nothing; and its discards,
  what it looked up deciding them or not, coverage, depth and each target's texel
  are written as its shader and pipeline have them. A discard takes its test and its
  narrowing and parts no lanes, and a batch discarded whole still leaves the loops past
  it. A sample of every
  view's shape, a comparison and a query given no level read the one their quad
  gives, in a branch or not, as the software device drawing the same fragments
  does. What the V3D shades no fragment by is refused.
- Admission refuses each rule of the driver's broken by one instruction or one
  uniform of a program otherwise admitted: of any program's registers, flags,
  stream, TMU and branches; a lookup out of order, partly issued, past its
  queues or left waiting, or giving a reference to a state that does not
  compare or none to one that does; and of a draw's, a row of the VPM read
  unasked for or left ungiven on a path, a varying loaded twice, out of turn,
  past a switch or on one path, a coverage not proved the lane's own or voted
  over as it narrows, the tile buffer written early, short, out of order or
  otherwise than the pipeline states, and an end reading what its successor is
  given.
- The compile sandbox answers every pinned pass as the compiler does here,
  reaches its entry point by name and its specialization by value, carries
  every setting, form, uniform and record as it is, keeps its worker over a
  refusal and retires it over every reply it cannot believe, and its worker
  answers every request it cannot read as malformed.
- `tests/fuzz_qpu_admit.rs` holds admission to be total over mutated compiled
  programs — pinned passes, and generated modules of every stage — and random
  words, and everything it admits to run on the model reading nothing unwritten,
  a draw's within the rules its record and its pipeline set, and showing nothing
  of what a lane given nothing holds; and the sandbox's replies, mutated as
  bytes, to be decoded totally, believed only where admitted, and to retire
  their worker exactly when they cannot be believed.
- `tests/fuzz_qpu_compile.rs` compiles random modules of every stage
  (`tairix_fuzzseed::shader`, the part the V3D runs — selections, switches,
  loops with breaks and continues, bottom-tested loops, early returns, switches
  and loops left from within other blocks, uniform choices on push constants, every atomic on each invocation's own words, a
  private array only ever indexed by constants, operands loaded just before
  their use, every subgroup operation wherever lanes are, and 16-bit numbers
  computed, kept in memory and passed between stages) and their admitted
  mutants: compiling is total, everything compiled is admitted, and it runs on
  the model, given the scratch it declares, writing nothing but its buffers,
  workgroup memory, scratch and discard region; a module of neither floats nor
  shared writes, whose output every device computes alike, leaves it as the
  software device does, and gives of each vertex or writes of each pixel what
  the software device draws, to the bit. Half of a draw's stages end on what they
  give alone, worked out last. A fragment stage is compiled too giving its colour
  as floats, for a pipeline of any kind of pixel, blended by the program over what
  the tile holds or not, of one sample or four, and is admitted and contained as
  the rest.

### Images

- 130 images of every texel size, every tiling, mip chains, layers, 3D slices
  and four samples are laid out level for level as Mesa's own slice setup and
  tiling functions (MIT, compiled outside the tree) lay them out, and each
  level's texel offsets agree with Mesa's over every texel of grids up to
  2<sup>20</sup>. No two texels of an image share a byte, every texel lies
  within its level and image, and a shape the TMU lays out no image of is
  refused. A texel's utile index, as a level's steps spell it, finds it where
  its level lays it in every tiling and texel size.
- 256 texture states and 256 sampler states of seeded random fields pack as
  Mesa's own generated 4.2 packers (MIT, compiled outside the tree) pack them,
  the fixed-point levels of detail and bias rounded as they round, about half
  of them exactly between two codes; each reads back from Mesa's bytes as what
  was packed. A field past its width, an address off its alignment, a stray
  bit and a code no field holds are refused. A view's state names its first
  layer's first level where its image was placed, a cube array's its cubes or
  its layers, and placing an image zeroes what it spans and no other byte, or
  none of one no pass keeps.
  Every 16- and 24-bit code's depth, carried as a reference, meets the code
  exactly as the depth type reads it, and a depth view gives its reference's
  three words where a colour or stencil view gives zeros.
- The model's TMU decodes each format's texel as its channels hold it, the
  depth types a depth as its bits over 2<sup>24</sup>, and compares the depth
  so too: a 16-bit 59102 compared with `0x3f66de66` answers 0. It fetches
  seeded texels of views of every texel size, tiling, level, layer, slice and
  four samples where `layout` lays them, and a texel buffer's row past its
  width field; writes a texel's own bytes and no others; wraps, filters,
  blends levels, compares and gathers as hand-derived tables say; holds a
  sample at a texel's centre and a gather at a texel's corner, over seeded
  images and samplers, to the fetches they read; and faults on each lookup
  Mesa's reading does not describe, a state misplacing its levels, and a
  program overfilling the TMU's queues or leaving a lookup unissued.
- Copies and clears of images run as texel moves and as frames on the GPU model
  and land as on the software device, each image read back whole and every byte
  of a buffer copied into compared: every format the V3D makes filled, uploaded
  at offsets off a line through padded rows, cleared and copied into another of
  its size; every tiling, in full chains of 2D layers, 1D layers and 3D slices
  of a texel of each size, taking random uploads, clears, copies within it and
  copies out over twenty seeds; 2D layers and 3D slices copied between them, and
  1D rows between two formats; depth and stencil moved a plane at a time, the
  V3D's own texels holding the other plane as it was; and an 8-bit image filled
  and read back through buffers ending mid-word, reached to its last byte alone.
  A region whose rows lie past a texel buffer's state moves in pieces that find
  each texel once, each state within a texel buffer's texels from an aligned
  base, and an area a pass clears is one move over every sample of its pixels. A
  copy or a clear is a frame for each layer of what tiles hold whole and compute
  jobs for the rest, whichever it names first, each loaded from where one side
  holds it and stored where the other lays it, every sample of an image of four
  among them. Every move compiles through one
  worker onto lines of its own, and a context's reach keeps a block of its
  largest allocation whole beside its arena and the driver's own programs. The
  device's statement is held format by format.

### Jobs

- Every control-list packet the driver writes encodes as Mesa's
  `v3d_packet.xml` (MIT) places its fields — vectors packed from the XML by a
  script reading nothing of the crate's — and decodes back, as does the shader
  record a draw names; a bit no packet here models, bytes no packet has, a
  record no draw of the driver's has and a value past its field are refused.
- A transfer's frames move each texel once, a frame's tiling covers every tile
  once within the executor's supertile count, and the binner is given each
  tile's first block and its first chunks; the largest frame's lists fit their
  part of the arena, and the largest a pass draws in, its every target
  cleared, loaded, averaged and stored, the room its lists are given; a copy's
  frame bins nothing and loads and stores each tile, and a fill's stores tiles
  its first tile cleared to its word.
- Against the model, an update, a fill and copies of sizes a frame, a row and a
  run of frames cut land every byte where the software device's would and
  nowhere else; contexts take turns, cleaned between; a context gone has its
  domain ended, never while current; the binner's pool is given once and a
  second ask is a fault; a hung job's lost context resets the GPU before the job
  goes and the next runs; a switch refused with the GPU stopped resets it and is
  made again, one the kernel cannot record or one to a domain let go resets
  nothing, and one away from a context gone that the kernel will not make resets
  the GPU; a stuck cache resets it before a switch; a refused reset fails jobs
  until one answers, and a job the held GPU never ran is never answered done;
  memory let go while a job runs, or while a refused reset may leave one
  running, is given back once the GPU runs nothing, and charged until then;
  however much one program lets go or queues, another's work begins and what
  another lets go goes meanwhile, and a job waits for no more than its context
  had let go before it was the next; the clock works from a job and rests once
  the GPU idles, and one that will not change leaves the GPU running; a picture
  is copied, whole and by rows, straight into the region of a client served as
  another process is and read straight out of it, each side seeing only what the
  other settled, a region is let go as a carve is, one refused for want of
  memory has what its context can do without go as a carve refused does, and one
  the GPU does not reach is handed back. Each runs with no `Breach` recorded,
  and the model records a carve of the current domain let go while the GPU runs.
- `tests/fuzz_transfer.rs` runs the model beside the software device, giving
  both the same contexts, memory and work: copies, fills and updates sized
  about where frames are cut, fitting their buffers or drawn within, at and
  past their ends, from contexts in turn, some dropped with work queued, on a
  GPU now and then running its jobs late, asking for its pool, refusing a
  switch, refusing its clock, sticking a cache, faulting a binning, hanging a
  job or refusing a reset. Every submission is recorded and answered alike and
  every byte is alike; a fault, hang or refused reset loses its own context
  alone; no `Breach` is recorded; and once a round's contexts are gone, every
  domain and carve is given back.
- A context asks to reach two whole blocks of its largest carve, or of the
  arena and the driver's own programs where they are larger, and places the
  largest allocation its limit allows at limits on and either side of a power
  of two past what it keeps and below that, in a model domain reaching only
  what it asked; a limit short of what the device keeps for it is refused
  before the kernel makes what it cannot hold; a job lost between its frames
  goes with no reset; a domain whose end faulted is ended at the next reset;
  each refusal of the kernel's is answered as `lib/gpu` names it; and memory
  is reached only within its carve.
- Against the model, every pinned pass is compiled by a worker of its own and
  dispatched, leaving its buffers as the software device does; a grid run as
  one job and as slabs of planes, rows and runs of a row numbers every
  workgroup as one job would, its jobs run at once or late; workgroups the
  core holds at once each keep workgroup memory of their own, the model
  numbering each by its place in its supergroup as the payload does; a
  dispatch past its workgroup memory's slots runs as jobs that each fit; an
  indirect dispatch reads the counts the dispatch before it wrote, and a copy
  after a dispatch lands what it wrote; a dispatch of no workgroups runs no
  job and one past the counts loses its context with none run; a pipeline's
  program and stream lie in memory the GPU only reads, given back with it, and
  one refused its memory gives its charge back at once; and a pipeline its
  context's limit cannot hold is refused before anything is carved. Each runs
  with no `Breach` recorded, and the model's rules each record theirs: a
  compute job configured otherwise or queued over one not yet run, a store to
  read-only memory, an L2T cleared holding the TMU's writes, those writes
  reached before a clean, a job reading what the CPU wrote after the caches it
  started on were invalidated, and work reaching what other work in hand, or the
  CPU beside it, writes. What a client writes of another job's memory as this one
  starts is none of them.

### Drawing

- Each colour format is held in the tile buffer as Mesa's `v3dv` renders it —
  read out of its tables (MIT) by a script reading nothing of the crate's — or
  packed by its shader where that renders none, and is clamped to what its
  texels hold. The blends the tile buffer makes of a normalised format held as
  halves are exactly those that, over a grid of every value a factor reads,
  never leave nought to one, and of an eleven-bit float those that never leave
  a channel below nought but by terms that cancel. A blend a program makes
  leaves what the software
  device's does, by every factor of either term under every operation, over one
  sample and four, over texels keeping no alpha, and of four targets at once. A
  pipeline's blends, varying flags, depth bias, faces, vertex
  cache and what its record asks for are stated as its draws need them, a
  comparison or stencil that hiding a sample would change is kept from the
  early depth buffer, and a draw states only what the one before it did not.
- Pictures drawn through `lib/gpu` on the GPU model are the software device's,
  with no `Breach` recorded: a pass over part of its target; stages reading
  buffers, push constants and a texture at the level their quads give; stores
  and atomics landing once for each pixel covered, and by a stage tested first,
  beside a colour or none, only where nothing hides it, whichever draw does;
  stages past their registers, spilling to scratch; a depth or a stencil cleared
  alone; part of a four-sample target cleared and averaged beside samples left
  unaveraged; draws failing their depth test leaving the early depth buffer
  hiding nothing; a depth pass, every quad it hides of the draws over it dropped
  before it is shaded, as the model counts them; depths laid alone while a
  program's are on their way; and records running past their indices, of every
  topology, at
  either width and restarting or not, each drawn as noughts there would be. The
  list such a record is given holds its indices and then noughts, and for every
  short list of every topology leaves undrawn only primitives of two corners
  past the end.
- A pass's memory is charged as it is submitted, made larger where one needs
  more, cut once enough have needed far less but never under work charged
  against it, and given back with its context; a context the machine has room
  for one frame of draws in that. A binner past its first memory is given more,
  which the next to ask takes again, and one asking for what it does not take
  leaves its context a few times what its passes need and no more. A pass's
  index lists, however many, take a few blocks, taken again by the next and
  given back once none has been made for long, and one refused loses its context
  with no reset. However frames are placed, binned, rendered and taken back,
  their program taking memory of its own and the machine short of it now and
  then, no block is of two in hand nor let go under one, everything held is paid
  for and nothing else is, no more is assured than one frame has had, and a
  frame alone is refused only what there is no memory for with everything else
  gone. What a context draws one frame at a time it draws with others beside, at
  any limit and any memory of the machine's; a job's largest frame has what it
  was charged for it whatever those before it take; what a binner has been given
  stays assured it as memory makes way; others give up what they can do without
  one at a time, as much as it takes, and only where the kernel refuses what is
  asked; and what one context lets go or can do without goes while another's
  jobs run beside each other. A pass its context's limit does not leave room for
  is refused as it is submitted; one the kernel refuses its memory, or a record
  making more than the V3D draws at once, loses its own context with no reset;
  and a binner starved as it runs loses its own with one.
- Scenes queued together, their passes placing vertices by what earlier ones
  stored, by buffers of their own, or painting from either, leave the software
  device's pictures in whatever order the GPU's queues run, frames binned beside
  others' rendering among them. A frame waits for the one before it only where
  its vertices are read from what that stores, a picture's copy or clear among them;
  a compute job runs alone; a job is answered as its own last frame ends; no
  more jobs or frames are in hand than the engine and their memory hold; none
  begins beside another while memory of its context waits to be given back,
  beside another context's, or behind one that is to lose its context; a frame
  that cannot be written lets those before it end, and a reset loses every job
  in hand; and what ends while a frame is written waits for a few of its
  records, however many it has.
- A pass's draws share a frame but where one tested first and one whose program
  writes its depth would, in either order; only the first of its frames clears,
  and only the last averages. A program of any setting writes the tile, and one
  with nothing else to do is two thread switches and that write.
- A render pipeline's three programs are compiled by one worker and charged
  with their scratch, both given back if either is refused.
- The models hold a draw to what the hardware does: each rule of the VPM, the
  varyings, the coverage and the tile buffer, broken by one instruction, is a
  fault of the QPU model; and each of a frame's — a packet left out that its
  draw reads, a record asking for what no draw has, a vertex put otherwise
  than its viewport does, samples tested otherwise than the record says, a
  tile read or stored stale, an early depth buffer hiding what passes, and a
  list with nothing past it to fetch — broken by one edit of a frame the
  driver wrote, is a `Breach` of the GPU model's.
- `tests/fuzz_pass.rs` draws random scenes on the model beside the software
  device: a few passes over targets of any format the V3D renders, at one sample
  or four, each loaded, cleared over any rectangle and resolved or not; every
  topology, counted, indexed and restarted, based, instanced or read from
  records, attributes and indices reaching past their buffers; fragments counted
  in a buffer, tested first or not; depths laid by no fragment stage, beside
  targets or none; through any viewport, scissor, cull, depth, stencil, blend,
  mask and coverage state. Scenes of whole colours, from below nought to past
  one, blend targets of every format past their range and over again, an
  eleven-bit float's given none below nought. Both leave the same bytes, but for
  a channel a code apart where a colour is interpolated and another where it is
  averaged, and for the sign of a nought in halves. Scenes are queued one after
  another or several at once, draws moved by what earlier passes counted among
  them, on a GPU answering at once, late, or in an order of its own; the engine
  records nothing and the model no `Breach`; and a sweep reaches every topology,
  a record running past its indices, the early depth buffer, a frame resolved
  past its tiles, a blend the fragment stage makes, the binner's asking for
  memory, depths laid alone beside a colour and over depths a program wrote, a
  stage tested first over either, fragments run before they are tested, a frame
  binned beside another's rendering and a draw moved by an earlier's counts.
- `tests/fuzz_qpu_admit.rs` splices into compiled programs of every stage what
  one showing another context's would do with what a register holds — take it
  from the lane beside, rotate, spread or elect it across the batch, store it
  for one, branch by it — and holds every program still admitted to the same
  memory, the same rows of the vertices it was given and the same pixels it is
  left covering, whatever lies in a lane given nothing and in the pixels beside.

### Whole devices

- `tests/integration/v3d_check` runs `gpucheck`'s whole work on the driver
  over the GPU model, its engine stepped on a thread of its own and parked on
  the model's nudge while idle, and holds it to the software device: every
  family whose capabilities, formats, features and limits the V3D states is
  held, with no `Breach` and no engine record. Its images go through every
  tiling `layout` lays out, every format the V3D samples is fetched — the
  depth of its own bits cleared into place — every depth compared just either
  side of its reads, and both filtered formats sampled within the precision it
  states; its pictures leave the binner short of memory and use the early
  depth buffer. What the V3D states nothing of, 64-bit numbers, is all it goes
  unasked. It runs all `gpucheck --time` times too, none of it refused. A nudge wakes an engine parked on the model, and one given a nudge it
  has not seen answers at once.
- `gpucheck` holds a device to what it states: the V3D to its transfers, its
  dispatches, the pinned set, its image work, the corpus and its drawing on the
  Pi, confirming what the model reads of the 4.2 — the CSD's configuration, each
  workgroup's memory its own in the slot of its place in its job's slab, a
  supergroup's batches resident together across a barrier and compare-exchange's
  comparand written first (`plans/GPU.md` GP9.6.4); each level of every tiling
  sized and placed where `layout` lays it out, each sampled format's texture
  type and swizzle, a depth read as its code — `Depth24PlusStencil8`'s within a
  step — and compared through its depth type with the reference carried into
  that type's reading, and filtered samples within the eight bits of a texel and
  a level the V3D states (GP9.7.6); and what is drawn: pictures many tiles wide,
  a target and a depth of every format and every level of a chain, each test,
  stencil rule, blend factor, viewport, shape and line width, triangles cut
  behind the eye, vertices of every format, 64 numbers between stages, programs
  that spill, fragments that store, whatever hides them, every way a draw
  samples, and what else a fragment stage does (GP9.8.6); and depths laid by
  draws of no colour — beside a target of each width of pixel, in one sample and
  some of four, among depths a program wrote — and what is drawn and stored over
  them (GP9.12); and 16-bit numbers: a half rounded by the ALU that computes it
  and read from either half of a word, integers multiplied and divided at their
  edges, scalars loaded and stored two bytes at a time, and both passed between
  stages and into every wide target (GP9.9); and what a batch's lanes compute
  together: which of them have multisample flags in each stage, how far and
  which way a rotation moves them and what an operation beside it reads, what
  `r5rep` spreads, and the first lane of a flag (GP9.10); and passes queued back
  to back, vertices placed by what the pass before stored and stages that spill
  beside each other among them (GP9.11). QEMU has no V3D, so the Pi run is the
  driver's acceptance (`plans/GPU.md` MG4).

The crate carries no `unsafe`. Its engine and backend share their work under
`lib/rt`'s lock, and a context's loss, as a refusal of memory, is a flag the
engine reads on the wake the nudge after its store sends through the kernel's
wait set: no ordering of the driver's own for the loom oracle to check. The
`unsafe` its dependencies hold — `lib/abi`, `lib/inline`, `lib/collections`,
`lib/sync`, `lib/util`, `lib/drvrt` and `lib/rt` — is interpreted by each one's
own miri enrolment, and `lib/dma-barrier`'s barriers are the silicon's
instructions, compiled out on the host.
