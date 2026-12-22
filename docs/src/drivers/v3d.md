# V3D GPU driver

`tairix-drv-display-v3d` (`drivers/display/v3d`) is the Raspberry Pi 4's GPU,
the V3D 4.2, driven natively: its compiler, command builder and memory model
are TAIRiX's own (`plans/GPU.md` GP9). It holds the shader processors'
instruction set, the compiler from the shared IR to it, the admission of what
the compiler answers and the compile sandbox's service, and it binds the GPU
and serves its transfers and compute dispatches through
[`lib/gpu`](../lib/gpu.md). The GPU's own MMU, and the reset that turns it
off, are the kernel's (`kernel/iommu/v3d`, GP9.4): the driver is granted the
hub window but the MMU's page, and reaches what the kernel mapped for it
([DMA translation](../security/iommu.md#a-unit-inside-its-master)). The
kernel holds the GPU in reset from the driver's load, so the driver's first
call is `device_reset`, with no window mapped; it maps its windows once that
answers. The MMU raises no interrupt: the kernel records its faults at each
`dma_context_select`, each removal, each reset and the driver's end, and a
stream that storms is left with no context current, `dma_context_select`
refused with `DeviceFault`, until the driver resets the device. An access a
context's domain does not map reaches that domain's fault page alone; every
address a transfer uses is a carve of its own context, so a fault is the
driver's or the GPU's defect, surfaced in the kernel's record, and a job is
answered by the interrupts that end it.

## Binding

The pinned firmware tree leaves the V3D's node disabled; the image's
`tairix-gpu` overlay enables it ([boot configuration](../platform/aarch64.md)).
`devmgr` loads the driver's signed bundle,
`/System/Drivers/display_gpu/v3d/Run`, against the node's `compatible`
(`tairix_partids::bcm2711::V3D_COMPATIBLE`, the identity the platform's
discovery and the kernel's unit name too) once the firmware's clocks serve,
with the capabilities `REQUIRED_CAPABILITIES` names — `CAP_SANDBOX_SPAWN`
among them, for its [compile workers](#the-compile-sandbox). Of the node's
grants it takes:

- the first page of its `hub` and `core0` windows, where every register it
  drives lies — the hub's second page is the MMU's, and the kernel's;
- the GPU's one interrupt, which the hub and the core share;
- its `Dma` grant, whose domain holds no memory and from which every context
  is made — the port grants it only where the V3D's bus passes the MMU's
  physical addresses through unchanged;
- the `Clock` link to the firmware's V3D clock.

A node lacking one ends the driver (`NoResources`), and an interrupt that
cannot be bound ends it at bring-up, each with its reason. The GPU then comes
out of the reset the kernel holds it in; one
that is not a V3D 4.2 of one core ends the driver there, refused as
unsupported. The
device is published as an `Accelerator` node (`GPU_NODE_COMPATIBLE`) on its
[`gpu-v1`](../abi/gpu.md) channel, gated on `CAP_GPU`, a client holding at
most eight calls at once, and served by `lib/gpu`'s host.

The device states one heap, half the machine's memory
(`shared_memory_heap_bytes`), of one type that is device-local, host-visible
and host-coherent — the CPU maps the GPU's memory uncached, so neither cache
owes the other anything — and one family of one queue that transfers, depth
and stencil planes among them, and computes, each job running at most 10 s
(`info::MAX_JOB_SECS`). An allocation
is at most `info::MAX_ALLOCATION_BYTES`, 1 GiB: a context reaches three blocks
of its largest (below), and three of the next power of two pass the 4 GiB the
GPU addresses. A buffer lies at a multiple of a cache line, 64 bytes
(`info::BUFFER_ALIGNMENT`), so no line the GPU writes back holds another
buffer's bytes. A workgroup holds as many invocations as the core's QPUs run
at once at two threads, at most 256 (`info::max_workgroup_invocations`), so a
barrier never waits on one that cannot start; a dispatch runs up to 65535
along each axis (`csd::MAX_WORKGROUP_COUNT`); a workgroup has 16 KiB of
workgroup memory and an invocation 16 KiB of registers and scratch; a layout
holds four bind sets and 256 bytes of push constants; and a subgroup is a
batch of 16 lanes. It states images, views, texel buffers and samplers as
the compiler and the TMU serve them (`plans/GPU.md` GP9.7 decision 20):
every format the TMU reads is sampled; filtered where Mesa's `v3dv` table
filters its type, never an integer, a 32-bit float or a depth; read and
written by texel and through storage texel buffers, naming its format or
none, where the compiler writes its storage format; and read through uniform
texel buffers but for sRGB and a shared exponent. Images take 4096 texels an
axis and 2048 layers, texel buffers 2<sup>28</sup> − 1 texels and a storage
image an allocation; samplers are isotropic, biased up to 14 levels, their
weights taken to eight bits of a texel and of a level, as Mesa's `v3dv`
states. It states no drawing, so
`lib/gpu` refuses a render pipeline or a four-sample image before the driver
sees one.

## Contexts

A context is a DMA context of its own (`dma_context_create`), so no context's
job reaches another's memory: the GPU reaches only what the context current
maps. It asks to reach three blocks of the largest carve within what its
limit leaves past its arena and moves, or of their two blocks together where
that is larger (`backend::kept_bytes`): each carve takes a naturally aligned
power of two above the block holding address 0, so two of the three are
whole and the largest allocation the limit allows always has one beside
them. The kernel's domain reaches all the table that
reach needs holds, which is at least as far, so the driver states only what
it needs. The table is not taken from the limit first, as the reach shapes
it: near a power of two the block may be one too large. It never passes the
GPU's 32-bit addresses. The table the
kernel holds for it, the arena carved into it (`transfer::ARENA_BYTES`,
176 KiB) and its texel moves ([below](#copies-and-clears-of-images), about
68 KiB) are answered as the bytes the device keeps for the context, which
`lib/gpu` charges to the context's limit: a limit short of the arena and the
moves is refused before the kernel makes anything, and one short of all
three before either is carved. Memory is
carved into the context's domain (`shm_create_dma`), each carve's CPU view a
region of the driver's process; a carve takes whole pages, and the rest of its
last page is charged with it. Memory or a pipeline let go is given back by the
engine only while the GPU runs nothing — no job, and none a refused reset may
have left running: the kernel confirms a carve gone from the domain current
only once the GPU falls idle, and stops the traffic of one still busy, which
would stop a job mid-flight
([DMA translation](../security/iommu.md#a-unit-inside-its-master)). Its charge
stays until then, and room for each is had as it is made, so letting go never
allocates.

A context gone is retired by the engine: if its domain is current the caches
are cleaned and the `Dma` grant's domain made current in its place, then its
arena and moves go and its domain ends. A domain the kernel will not end yet — one a
switch that went unconfirmed may still walk, or one its unit could not let go
— ends at the next reset. The
charge for the context's table, arena and moves stays with its domain until
the domain ends, and a carve's until the engine gives it back. Room for every
live context's retirement is reserved as the context is made, so a context's
drop never allocates.

## Transfers through the tile buffer

A copy, fill or update runs as frames through the tile buffer, each a
rectangle of 32-bit texels raster in memory: as wide as a frame is, up to
4096, and as many whole rows as 256 tiles of 64 by 64 reach, so at most a
transfer's last frame is a row of its own. Texels move as `rgba8ui`, so every
word lands bit for bit. A frame is a binning job and a rendering job:

- the **binning list** bins nothing, which writes every tile's list empty;
- the **rendering list** configures one target, clears it to a fill's word,
  stores nothing from its first two tiles (Broadcom's GFXH-1742, as Mesa's
  driver opens every frame), and runs one generic tile list per tile — a
  copy's source loaded, the tile's binned list branched to, and the tile
  stored — over every supertile.

An update's bytes, at most 64 KiB, are staged in the context's arena and
landed as a copy. The arena holds, at offsets fixed at compile time, the
frame's lists, the line a compute lane that must not reach memory sends its
access to (`transfer::DISCARD_OFFSET`), and, page-aligned, the binner's tile
allocation memory and tile state for 256 tiles, a 4 KiB overflow pool, and
the staging.

## Compute

A compute pipeline (`pipeline::create`) is compiled by a sandbox worker of its
own ([below](#the-compile-sandbox)) and admitted for its layout's bindings
and push constants. Its memory is charged to its context's limit
before any is carved, then carved into the context's domain in two:

- what the GPU only reads (`DmaAccess::Read`): the program and the bytes the
  QPU fetches past it, the uniform stream, a copy of the push constants
  where the program reads them through an address, and a 32-byte slot for
  each state record its lookups read. The kernel's table maps it read-only,
  so a write the GPU issues there faults and no program rewrites its code,
  its stream or its states;
- what it writes, where the program takes any: workgroup memory for each
  of a job's workgroups, then a thread's scratch for each thread index of
  every QPU.

Each part starts a cache line of its own. The stream's entries the pipeline
knows are written as it is made, a part it does not take named by the
context's discard line.

A dispatch writes its push constants, each binding's address and range, each
view's words, each sampler's configuration word and its workgroup counts into
the stream, and each record's state as its descriptor packs it, under one
lock; a descriptor holding no state, sampler or view a program reads of it
loses the context, the dispatch running no job. It then runs as compute shader dispatch
(CSD) jobs. Workgroups are packed into batches of 16 lanes a supergroup at a
time: those smaller than a batch share one, larger ones take whole batches.
A job holds no more workgroups than its pipeline's workgroup memory has slots
— enough to fill 1 MiB, never fewer than the 16 supergroups the core holds at
once (`csd::Packing::slots`) — nor more than its batches allow. A grid past
that is cut into slabs — whole planes along z, else whole rows along y, else
runs of a row along x — each job writing its first workgroup's x, y and z into
the stream, so the program numbers its workgroups as one job would. A
workgroup's memory is the slot of its place in its job's slab, x fastest,
which the program finds once at entry: the payload numbers a workgroup only by
its place in its supergroup, which supergroups the core holds at once share.
A job starts only once the last is answered, so no two share a slot. Buffers
are reached through the TMU, every access held to its binding's range: one
past it reads zero and writes nothing. An indirect dispatch's counts are read
from memory as its first job is made, once the jobs before it are cleaned; a
count of none runs no job, and one past 65535 loses the context as a fault.
Float operations propagate NaNs.

## Copies and clears of images

A copy between a buffer and an image or between two images, and a clear, runs
as texel moves (`texels`, `plans/GPU.md` GP9.7 decisions 2, 17–19): compute
dispatches of `lib/shaders`' pinned `texels` programs, each reading a row, a
2D level's layers or a 3D level's slices and writing one, its texels as the
unsigned integer format of their size, so a move carries their bits whatever
format they hold and the TMU reads and writes every layout itself. A row is a
texel buffer's raster texels: a buffer's region, a 1D image's level, laid out
as a texel buffer is, or a clear's one texel, staged in the arena and
repeated. Each region of a copy, and each level of a clear's range, is a
move: each side seen through a state of its texels' format, its sizes in the
view's words, so the compiled program bounds every access to the view; a
stencil beside a depth is read with it and written into a buffer as the byte
its format holds, and into an image as its whole texel, the depth's bits
kept, as a depth written alone keeps the stencil's (`texels::kept`). A clear's texel is `lib/gpu`'s
(`ClearValue::texel`), the V3D's own depth-stencil texel holding its depth
above its stencil's byte (`texture::depth24`). A region whose buffer rows lie
further apart than a texel buffer's state holds, 2<sup>28</sup> − 1 texels
from a base on 64 bytes, moves in pieces — whole slices, else rows of a
slice — each from a base of its own, so no state reaches past the region. No
four-sample image is moved until GP9.8 states them.

The 45 moves are compiled as the driver starts, through one sandbox worker,
and admitted as any program is (`moves::Moves`); a driver whose moves do not
compile does not open. Each is laid out once, from its own line of a carve
no address is held of, so each context only writes them into one carve the
GPU reads alone, beside its arena. A move's stream, push constants and
records are written into that carve as its first job is made, and a clear's
texel staged, the last move answered first.

## Image layouts

The TMU finds every level of an image from its first level's address and
size, so `layout::ImageLayout` lays an image out as the TMU derives it
(`plans/GPU.md` GP9.7 decision 1). A 1D image is raster, each row whole
64-byte lines. Any other image keeps each layer's mip chain smallest level
first, its first level on a 4 KiB page of the memory's banks, each layer a
whole chain 64-byte aligned after the one before, and a 3D level's slices
back to back. A level is tiled by its size: a line of 64-byte utiles where it
is no wider or taller than one, UB-linear one or two UIF blocks wide where it
fits, and otherwise UIF, in columns four blocks wide, padded down each column
so pages of one bank lie half a page apart, and swizzled on odd columns where
a column is a whole page cache tall. Levels past the second take
power-of-two padded sizes from the first's; the second starts a page where
it may be swizzled; a four-sample image holds each level at twice its width
and height, its first level UIF. `ImageLayout::texel_offset` is a texel's
byte in the image.

## Texture state

The TMU reads a texture through two 24-byte records a lookup's configuration
words name: a texture state and a sampler state (`plans/GPU.md` GP9.7
decision 5). `texture` packs both as the 4.2 holds them. A texture state
names the first level of the first layer a view sees, 64-byte aligned, from
which the TMU finds every other level; the stride from layer to layer, or for
a 3D image from slice to slice of its first level; the first level's size; the
levels seen; the texture type and swizzle of the view's format and aspect;
sRGB; and where the first level is UIF, its column padding and whether its odd
columns are swizzled. A 1D image's height field holds only what its width
overflows, and a texel buffer is a raster row whose texels, fewer than
2<sup>28</sup>, the width and height fields share (decision 12). A sampler state holds
the three filters, the wraps, the border, the comparison — none never
passing — the levels of detail held to 0–15 and the bias in 8.8 fixed point,
rounded as Mesa's packer rounds.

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
depth, which `Depth24X8` reads both ways. The TMU compares a reference with
a depth as the depth type reads it too, so `texture::Reference` is what a
reference becomes first. It is multiplied by what all ones reads as, 1 −
2<sup>-16</sup> or 1 − 2<sup>-24</sup>, then held to nought and that. A float
depth's reference is given as it is. A reference equal to any code's depth
then meets that code exactly, and a reference past either end of a
normalised depth is held to it.

`image` is what `lib/gpu` makes of them. An image is laid out as `layout`
derives it, its requirements its size, its alignment and the one memory type;
placing it zeroes every byte it spans and records its address, once. A view
packs its texture state as it is made: a cube array's twice, its cubes for a
sample and its layers for a texel access. A texel buffer packs its state, and
a sampler its state and whether its coordinates count texels, which a
lookup's configuration word carries. A view and a texel buffer hold what they
give a program's stream (`image::ViewWords`): their first level's sizes,
layers, levels and samples, the fourth channel a texel of zeros reads as,
where their first level's first texel lies, its slice and layer strides, and
the six steps of a texel's utile index (`layout::UtileStep`) its tiling
takes.

## The engine

One thread alone drives the GPU (`engine::Engine`, run by `rt::drive`). It
parks on a wait set (`rt::Watch`), made before the device is served, holding
a nudge that `run`, a context's loss and a context's drop send, and the GPU's
interrupt while its windows are mapped — the kernel unmasks a watched line
before each wait, and a GPU whose windows went back for a reset that failed
clears nothing it raises — and steps on each wake. An engine that can wait no
more ends the driver (`ServeFailed`), since without it every job would only
wait out its deadline. It runs one job at a time — `lib/gpu` hands one at a time, so a job's deadline starts
about when the GPU does — first making its context's domain current, then
each frame's binning job and rendering job, each started by writing its
list's end address, and each compute job, started by writing its
configuration's first word last; each is answered by its interrupt.

- **Caches.** The V3D's caches sit ahead of its MMU, indexed by device
  address. Every job begins with the L2T and every slice cache invalidated,
  so none reads what another job or context left. What a compute job wrote
  is written back — the TMU's write combiner, then the L2T's dirty lines —
  before anything runs after it or its job is answered, so the next
  invalidation drops none of it; and a context is switched away from only
  once the same is done, so nothing it dirtied lands through another's
  table. Each clean is bounded by 100 ms (`engine::CLEAN_BUDGET_NS`).
- **Ordering.** The lists, an update's staged bytes and a dispatch's stream
  reach memory before the doorbell (`dma_wmb`), and what a frame stored or a
  compute job wrote is read only after its answer and its clean (`dma_rmb`).
- **The binner's memory.** A binning job asking for more than its tile
  memory is given the arena's overflow pool once; a frame binning nothing
  never asks, so a second ask is a fault. The pool is taken back before every
  binning starts, so none writes into a pool another frame was given.
- **Loss and reset.** A job past its deadline is answered by `lib/gpu`'s
  watchdog; the engine then resets the GPU, which stops it, before the job
  and the memory it holds go, and answers the context's queued jobs lost. A
  job lost between its frames goes with no reset, as the GPU then runs
  nothing. An interrupt the running job does not ask for, a register that
  cannot be reached, a switch the kernel refuses twice, or a list that cannot
  be written loses the job's context as a fault, the GPU reset wherever it
  may still be running it; one raised while no job runs is cleared, so the
  line cannot storm. A switch the kernel refuses with the GPU's traffic
  stopped, or overtaken, resets the GPU and is made once more; one it cannot
  record loses the job's context as out of memory, the GPU untouched, and one
  to a domain it has let go with the GPU's grant loses it as a fault, nothing
  reset. A switch away from a context gone that the kernel will not make
  resets the GPU, which leaves no domain current. A cache that will not clean
  resets the GPU before the switch.
  A job the GPU may still be running when it fails is answered at once, so
  the jobs behind it are not held to its deadline, but it and the memory it
  reaches are kept until a reset has stopped the GPU. A reset the kernel
  refuses leaves the GPU as it was, its domain current: each later job asks
  for the reset again and is answered lost while it is refused — never
  answered done unrun.
- **The hang report.** Before a reset stops work the GPU runs, the engine
  records what its status registers read (`hang::PROBES`) and then what its
  activity counters counted of that work (`hang::COUNTERS`), each field null
  where its read was refused, ahead of the reset's own record. The registers
  are the hub's AXI configuration and interrupts, the core's interrupts and
  L2T control, each control list executor thread's state and next address,
  the binner's pool, the memory protection unit's state, configuration and
  refused address, the CSD's state, its running job's configuration and the
  workgroup it hands out next, and the front end's debug and error state.
  The counters are pointed at their sources at each settle and zeroed as each
  frame or compute job starts, so they count that work alone: the cycles, the
  CSD's active cycles, the QPUs' idle, shading, valid-instruction and TMU-wait
  cycles, the instruction and uniform caches, the TMU, the L2T's TMU traffic
  and memory traffic, the core's memory reads and writes, and the executor's
  binning and rendering cycles. `wrapped` holds a bit for each count, in that
  order, that passed 32 bits, as a cycle count does within a deadline. On the
  4.2 `l2t_tmu_write_misses` advances by cycles, not misses: thousands for one
  write, and every cycle of a write that never lands.

Each reset, failed reset, deferred end, clock refusal and hang report is
recorded through `lib/log`, as is the GPU being served (events 24950–24956,
listed in the crate's README). A domain the kernel refuses to end until a reset is kept and
asked again after the next one; one it has let go with the GPU's grant is
asked no more.

## The clock

The GPU's clock is held at its most (`ClockClient::floor` at the rate the
link describes as its most, asked at the first raise and at each one after
until the clock says) when a job starts with the clock at rest, and released
once the GPU has idled 1 s (`engine::REST_AFTER_NS`), longer than any
display's frame interval, so work arriving at a frame's cadence never waits
on a raise. The engine's wait is bounded by that moment. A clock that will
not say its rate or change is recorded and leaves the GPU running at the rate
it has; the GPU runs at any rate, so neither the jobs nor the reset wait on
it.

## The QPU instruction set

`qpu` models a V3D 4.2 instruction as the hardware holds one, in 64 bits:

- an **ALU instruction** (`Alu`) issues an add and a multiply operation
  together. Each `Slot` holds its operation, its destination — a register of
  the QPU's register file or a magic address, an accumulator or a unit a
  write starts — its output pack and its operands. An operand is read from
  an accumulator or from the register file through the instruction's two
  read addresses, the second of which a signal may turn into one of 48 small
  immediates, through an input unpack. The condition field holds each ALU's
  write condition and flag updates, or the destination of the signal that
  loads a value. The signals, with whether the second read address holds a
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
- a magic address, signal combination, flag combination or small immediate
  the V3D does not define;
- a branch condition, multisample-flag selection or uniform-stream
  destination the V3D does not define;
- a field the instruction does not read holding other than zero.

Mesa's table also names `fxcd` with mux A 1 or 2 and `fycd` with 5 or 6, but
its packer never emits them and nothing tells them from mux A 0 and 4, so no
canonical model can hold them: they are refused until the Pi shows what they
change. `Instruction::encode` refuses a model no word encodes. Models are
canonical, so every word that decodes encodes back to itself and every model
that encodes decodes back to itself — but for the operations
`AddOp::reorders_operands` names, the pairs the encoding tells apart only by
their operands' order, `fadd` and `faddnf`, `fmin` and `fmax`, whose operands
encoding puts in the order that names the operation. The forms no order
gives, `faddnf` and `fmax` of two operands of equal order, are refused.

One table places every operation in the encoding — its opcode, the mux
fields that name it or carry its operands, where its pack and unpacks sit,
and what its write address holds — and both directions read it, so encoding
and decoding cannot disagree. An instruction displays in the notation of
Mesa's V3D disassembler, but that every signal shows, where Mesa's omits
`ucb` and `rot`; opcode 187 with both muxes 2 is `iid`, which Mesa's compiler
emits and its decoder shows as V3D 3.3's `vdwwt`; and magic address 44 is
`tmuhscm`, which Mesa misspells.

## The compiler

`compile::compile` turns an entry point's `ir::Shader`, lowered by
`lib/shaderir` with `compile::lanes`' answer for its workgroup's size, into a
`program::Program`: its instruction words, its uniform stream — one entry per
read, in the order the program reads, each a constant or a value the driver
supplies at dispatch — its thread count, and the workgroup memory and scratch
it needs. A batch is sixteen lanes, and a workgroup shares batches with no
other only where its size is a multiple of sixteen. It refuses a broken
front-end guarantee (`Refusal::Malformed`), a bound passed (`Budget`) — a
workgroup past `program::MAX_WORKGROUP_INVOCATIONS`, a program past
`MAX_INSTRUCTIONS`, `MAX_UNIFORMS` or `MAX_RECORDS` among them — memory it
could not have, and by name an operation the V3D does not run yet
(`Unsupported`): a level of detail from a quad's derivatives, a write of an
image declaring no format, subgroup operations, 16-bit and 64-bit scalars,
and the vertex and fragment stages' operations.

- **Values are the IR's.** Arithmetic wraps, division by zero gives zero, a
  shift past the width gives zero, GLSL's minimum, maximum and clamp are a
  comparison and a selection, a float converted to an integer saturates with
  `NaN` as zero, and an access past what its pointer reaches reads zero and
  writes nothing, checked scalar by scalar. Integer and bit operations,
  conversions, comparisons, rounding, sign, minimum, maximum and clamp agree
  with the software device to the bit, every `NaN` alike, as does a float
  sum, difference or product. A float operation reads a subnormal operand as
  a zero of its sign and may flush a subnormal result, as the V3D's
  arithmetic does: a minimum, maximum or clamp answers its selection flushed
  as its comparison read it, and `ldexp`, `frexp` and the square root of a
  subnormal answer as of that zero. A quotient, a square root, an inverse
  square root, an exponential, a logarithm, a sine, a cosine and an
  arctangent agree within the precision Vulkan states for each, a reciprocal
  and an inverse square root refined by a Newton step from the SFU's
  estimate; every function whose precision Vulkan inherits from a formula is
  built on that formula. Where GLSL or Vulkan leaves a value open — a root of
  a negative, the sign of a zero — the V3D's need not be the software
  device's. A comparison's answer is a `Sense` every user must take, so no
  selection reads a flag in the wrong polarity.
- **Divergence.** Each lane's execute register holds the block it waits for;
  blocks run in structured order, each enabling its waiting lanes, a block no
  lane waits for is skipped where enough work follows, and a loop repeats
  while any lane waits for its header. Stores, atomics and an edge's copies
  are predicated on the lanes taking them. Every lane issues each TMU
  access: one that must not — out of bounds, or not running the block —
  sends it to its context's discard region (`program::Uniform::Discard`,
  `program::DISCARD_BYTES`), so no lane reads back what the TMU last held for
  another. A skip never passes a loop's latch or crosses a barrier; one
  stopped at a latch lands in blocks the skipped block still dominates, so
  every value they read that the skip passed is zeroed first, at the entry of
  the first block skipping there, but for a phi made whole before the loop,
  which lanes that left it still hold. Every machine block is numbered before
  any is selected, so a branch aims at its block, and a block selected into
  other than the blocks numbered for it is refused.
- **Memory.** Loads queue until something needs their words, the TMU's
  queues would overflow, or the block ends; one thread switch then collects
  them all. A queued word is collected before anything computes on it, and an
  instruction reading or writing a word still queued is refused rather than
  emitted, since allocation could hide that read from admission behind an
  earlier occupant's write.
- **Images** (`compile::image`, `plans/GPU.md` GP9.7). Each image operation
  is a TMU lookup — its configuration words read from the stream by
  `wrtmuc`, its data and coordinates, then the write issuing it, in one run
  no thread switch breaks — or words of the stream: a query of a view's
  sizes, levels or samples. A record's texture state, a sampler's state and
  the view's words (`program::ViewField`) are named in the stream and written
  by each dispatch (`program::Record`); a sample or gather comparing a
  reference names its view's comparing state (`RecordKind::Compared`) and
  gives the TMU the reference carried by the view's three reference words
  (`ViewField::ReferenceScale`, `ReferenceFloor`, `ReferenceCeiling`), so one
  program compares through every depth format. A texel's fetch, read or write is held
  to its view: a lane past it looks up the view's first texel and reads zeros
  but the view's alpha word, and its write is not issued. A sample takes its
  level given or from its derivatives in the shader; a gather's texels come
  back in the TMU's raster order and are answered in the software device's;
  a computed gather offset is held to -8 to 7. A texel pointer is the byte of
  its texel in its image, a row's for a 1D image and otherwise one index of
  its utiles the view's steps spell out, each product with its own `multop`
  since a thread switch loses rtop, which an atomic reaches as a buffer's. A write is packed in the shader as the declared format, as the
  software device encodes it. A descriptor element that varies issues the
  operation for each descriptor of its binding, each lane keeping its own. A
  lookup queuing more writes than a thread's share of the TMU's input queue
  runs the program on two threads.
- **Registers** are allocated by linear scan over the program's order, each
  interval widened over the loops it crosses. Accumulators hold intervals no
  thread switch crosses; the register file is 32 registers at four threads
  and 64 at two. Four threads are tried without spilling, then two, which
  spill to scratch through the TMU, also where four run out with nothing they
  may spill; a uniform is read again rather than spilled. A value is spilled
  only where its spill code — a fill before each use or the TMU window
  holding it, a store after each definition or its window — lands outside
  every window and its thread switch, which loses flag A and rtop, loses
  nothing read later that spill code cannot make again: flag A holding each
  lane's activity is pushed again after it from the execute register, which
  is never spilled. A store writes its data before its guard, whose flag
  lives to the address. A round spills every value its scan runs out of
  registers for, in one rewrite.
- **Multiplication** pairs every `umul24` with the `multop` that sets the
  rtop it adds, even for operands narrow enough to need no cross terms, so no
  product reads an rtop the program did not set.
- **Scheduling** lists each straight run after allocation, pairing an add
  and a multiply operation and merging the signals the 4.2 combines, under
  its sequence rules: two register-file reads or one beside a small
  immediate, one peripheral access and one uniform read an instruction, the
  SFU's latency, a thread switch's and a branch's delay slots, the last
  thread switch and the program's end. Its dependences are linear in the
  run, each instruction's on the last that orders it — the last writer of
  each place it reads or writes, the readers since of each place it writes,
  the last flag writer, peripheral access and uniform read — and an SFU's
  result is neither read nor overwritten before it lands. A word tries a
  bounded number of the candidates it refuses before it is closed.

## Admission

`admit::admit` holds a program to the pipeline layout it is made for
(`admit::Layout`) before the driver runs it: every word an instruction the
V3D defines and one the compiler emits; every branch landing within the
program and outside every delay slot; the sequence rules; the TMU's data and
addresses and a sync written whole, so every lane issues each access and
reads back what it asked for; a lookup's configuration words its record's
texture state, its sampler's or flags alone, and a third of only a lookup's
fields, a reference given exactly where its record's state compares, its
parameters written after them and whole, its issue predicated
only for a write, its writes within a thread's share of the input queue, and
nothing of it left across a switch or beside a general access; every register, accumulator, flag and the
multiplier's rtop written on every path before it is read — the payload alone
written at entry, a thread switch losing the accumulators, flags and rtop — so
no context reads another's leftovers; the uniform stream read at one position
on every path and never past its end, each entry one the dispatch supplies;
the TMU's queues within their depth; every path reaching the program's end;
and the bindings, workgroup size, workgroup memory and scratch within the
layout. A refusal names the first instruction found wrong, where it is one
instruction's.

## The compile sandbox

The compiler runs in a sandbox worker (`lib/sandbox`), the driver's own
binary in a worker role, as `service::SERVICE`, under
`service::WORKER_MEMORY`: a compile's working set follows its module. Each
pipeline has a worker of its own, started with its request and retired after
it, so no client's module reaches a worker that compiled another's. The
driver starts it by spawning `@self`, which the kernel runs from the verified
image it keeps for a driver whose authority admits a spawn: no program store
resolves a driver's path, and the worker is the bytes the load gate verified.
The spawn takes `CAP_SANDBOX_SPAWN`, which the driver's manifest requests
and the autoload ceiling admits; the worker holds no capability and none of
the driver's grants. The
caller-side `service::compile` sends the module's bytes as the driver
admitted them, its compute entry point's place, the values its
specialization constants take, and nothing it has not checked: a name no
compute entry point has, or a request past a frame, is refused unsent. The
worker decodes, validates, specializes, lowers and compiles the module
itself and answers the program or the compiler's refusal
(`service::CompileService`, total). The program is believed only once it is
of the workgroup the request's values give and admission passes it; a reply
that breaks its grammar, answers another workgroup or is refused admission
retires the worker as a crash does. Every program within the compiler's
bounds is answered in one frame. The texel moves, the driver's own pinned
modules, are compiled through one worker as the driver starts. A compile answering no program is told to
`lib/gpu` as out of memory where the compiler or its worker ran out, too
large where a bound was passed or the worker was killed, malformed, a missing
entry point, and otherwise unsupported.

## The QPU model

`model` (feature `test-support`) runs a program over a dispatch: batches of
sixteen lanes with their payload, the register file divided among threads,
accumulators and flags, the uniform stream, the TMU's general memory
operations and their queue, the SFU's latency, a thread switch losing what
it loses and a barrier across a workgroup's batches. Its QPUs run one after
another, each its threads in turn at their thread switches, so a batch
reading what a later QPU's batch writes, with no barrier between, reads it
unwritten. Its SFU is correctly rounded, or as coarse as `Supply::sfu_skew` sets for the reciprocal and the
inverse square root; its other float operations flush subnormals, as the
V3D's arithmetic does. It faults on what admission rules out — a read of
what nothing wrote, a register past the thread's part, a uniform past the
stream, the TMU's queue overflowed or read empty, a workgroup of no
invocations or past `program::MAX_WORKGROUP_INVOCATIONS` — and on a memory
access past its memory and a runaway. Its reading of the 4.2 is
Mesa's (MIT), so the Pi, not the model, is the oracle (`plans/GPU.md` GP9.6).

Its TMU (`model::tmu`) runs a texture lookup as Mesa reads one (GP9.7
decision 13). Up to three configuration words come by `wrtmuc` — the texture
state's address and the channels returned, the sampler state's and the 32-bit
return, offsets and a gather — and the coordinate registers in any order
before the write that issues it: `tmusf` a fetch, or a texel written of its
own words of data; `tmuslod` a sample at the level `tmub` holds, a level of
zero where its coordinates count texels of a one-level texture; `tmuscm` a
cube's; `tmus` a gather. It reads both states from memory and finds each level
where `layout::Chain` lays it from the state's first. Texels decode as their
type holds them, sRGB made linear, a depth type's as a 4.2 reads it; a border
replaces their channels before the swizzle; a comparison compares the
reference with the depth as its type reads it, as a 4.2 compares a 16-bit
59102 as 59102 / 65536, and filters the results. A fixed-point depth's
reference outside 0–1, which no run has measured, faults, since a program
holds it there itself. A gather returns its footprint's channel in raster
order. It
filters exactly, picking texels by `tairix_gpu::addressing` as the software
device does. A texel narrower than a word is read and written through its
own bytes alone, as the TMU writes through a byte mask and reads whole lines
of mapped pages, so a texel buffer ending mid-word is reached to its last
texel and no neighbour is rewritten. It faults where Mesa's reading is
silent — an implicit level, a
16-bit return, a sampler for a fetch, a coordinate written twice or not by
every issuing lane, a fetch or write past its texture, a state whose levels lie
elsewhere — and on writes toward one access past a thread's share of the TMU's
input queue or left unissued at a thread switch.

## The GPU model

`gpu_model` (feature `test-support`) stands in for the GPU and the kernel
behind the `platform::Platform` seam: domains, carves, the switch and the
reset; the registers the engine drives; the control list executor running a
transfer's frames — the binner writing every tile's list, the renderer
loading, clearing and storing raster tiles through a tile buffer — and the
CSD running a compute job's program on the QPU model over its workgroups, the
interrupts each raises. Its counters are zeroed and their wraps cleared as the
hardware's are, and a test sets what a register reads as the GPU's own state
(`Model::set_register`). An engine stepped on a thread of its own, as its
`Run` steps it, parks on the nudge the backend gives the model
(`Model::await_nudge`) while the GPU has neither work nor an answer for it.
It holds the driver to the rules the hardware and the
kernel set, recording a `Breach` rather than hanging: the caches invalidated
before every job and cleaned before a switch away, a rendering list only over
the frame its binning wrote, the binner given the tile memory its frame needs
and holding no overflow pool an earlier binning was given,
a compute job configured as the driver configures one, no job queued over one
its queue has not yet run, no access outside the
current domain's carves, no TMU store to memory the GPU only reads, no L2T
dropped while it holds what the TMU wrote and no such memory reached before
it is cleaned, no register touched while the GPU is held, no domain ended
while current or holding memory, no carve of the current domain let go while
the GPU runs, and no job started without a domain current or the clock asked
to work; a program the QPU model faults on is a breach
too. Its `Knobs` make it misbehave as a healthy GPU never does: a job that
never ends, a binner asking for its pool, carves, switches and resets refused, a
cache that never cleans, a clock that will not change and a core stating no
QPUs; one, `late`, runs a healthy GPU's jobs in their own time, a binning's
resumption with its pool among them, each reading memory and raising its
interrupt only once delivered. Its reading of the 4.2 is Mesa's and the GPL-2.0+ `v3d` driver's, so the
Pi, not the model, is the oracle.

## Verification

- Every V3D 4.2 vector of Mesa's disassembler tests (MIT) decodes to Mesa's
  text and encodes back to its word, including with the operands of each
  `fadd`, `faddnf` and `fmax` swapped. These vectors are the one check no
  reading of TAIRiX's wrote.
- Every combination of each ALU's opcode, muxes, magic bit and a spread of
  write addresses, every signal and condition field, and every branch
  condition, multisample-flag selection, destination and uniform destination
  with a spread of offsets and read addresses either decodes and encodes back
  to its word or is refused; no combination names two operations.
- Every slot model of every operation encodes and decodes back to itself or
  is refused.
- Each refusal is named by a test in each direction it can arise in.
- `tests/fuzz_qpu.rs`, enrolled in `cargo xtask fuzz`, holds random words,
  and words a few bits from ones that decoded, ALU instructions and branches
  alike, to the round trip, and every model mutated in any one field from a
  decoded one to it as well.
- Every pinned pass, compiled and run on the model, leaves its buffers as the
  software device does to the bit; so does every integer operation over
  operands at its edges, and programs of divergent choices, per-lane loops,
  breaks, switches, atomics, workgroup memory across a barrier, private
  arrays in scratch, push-constant loops, small workgroups, early returns,
  spills, and a loop whose latch reads what a skip passed. Each divergence
  defect found has a test of its own: a lane leaving a loop for the next
  block, a value a lane leaves a loop with, a return in one arm of a uniform
  choice and before a barrier, lanes never dispatched keeping a loop going,
  an inner loop's latch, a switch of one edge, a latch's phis when no lane
  enters the body, and a swap on a divergent back edge.
- A workgroup of 256, its batches on several QPUs whatever threads it runs
  as, shares its workgroup memory across a barrier as the software device
  does; with a memory barrier alone, its first invocation reads its mirror
  unwritten.
- Every selection the tests compile reads no temporary that is not written
  whole on every path to it, checked before allocation, where a register's
  earlier occupant could hide such a read from admission.
- Every float operation lies within its bound of the software device over
  operands drawn for its domain and the special values, subnormals among
  them, on an exact SFU and on one whose estimates are 2<sup>-13</sup> out:
  on its operands, or on them with each subnormal flushed. An integer or
  truth result agrees to the bit.
- The allocator's spill code never splits a flag from its reader, even two
  blocks on, and a value defined inside a TMU window is stored past it; where
  flag A holds each lane's activity, inside a block or carried in from one
  that pushed it, the spill code pushes it again after its thread switch, and
  nowhere the execute register changed since or a way in held another flag.
  Four threads with nothing they may spill leave two to try. A divergent
  block's values, held at two threads or spilled under its lanes' activity,
  stored or carried out through phis, leave its buffers as the software
  device does. The range maximum an interval's widening over its loops looks
  up agrees with a scan over every run.
- The scheduler keeps an SFU's result from being read or overwritten before
  it lands, lets an overwrite join its reader in a word, and never lets a
  read join the write it reads.
- The compile sandbox answers every pinned pass as the compiler does here,
  reaches its entry point by name and its specialization by value, keeps its
  worker over a refusal and retires it over every reply it cannot believe,
  and its worker answers every request it cannot read as malformed.
- `tests/fuzz_qpu_admit.rs` holds admission to be total over mutated compiled
  programs and random words, and everything it admits to run on the model
  reading nothing unwritten; and the sandbox's replies, mutated as bytes, to
  be decoded totally, believed only where admitted, and to retire their
  worker exactly when they cannot be believed.
- `tests/fuzz_qpu_compile.rs` compiles random compute modules
  (`tairix_fuzzseed::compute`, the part the V3D runs — selections, switches,
  loops with breaks and continues, bottom-tested loops, early returns,
  uniform choices on push constants, every atomic on each invocation's own
  words, a private array only ever indexed by constants, and operands loaded
  just before their use)
  and their admitted mutants: compiling is total, everything compiled is
  admitted, and it runs on the model, given the scratch it declares, writing
  nothing but its buffers, workgroup memory, scratch and discard region; a
  module of neither floats nor shared writes, whose output every device
  computes alike, leaves it as the software device does, to the bit.

- 130 images of every texel size, every tiling, mip chains, layers, 3D
  slices and four samples are laid out level for level as Mesa's own slice
  setup and tiling functions (MIT, compiled outside the tree) lay them out,
  and each level's texel offsets agree with Mesa's over every texel of grids
  up to 2<sup>20</sup>. No two texels of an image share a byte, every texel
  lies within its level and image, and a shape the TMU lays out no image of
  is refused.
- 256 texture states and 256 sampler states of seeded random fields pack as
  Mesa's own generated 4.2 packers (MIT, compiled outside the tree) pack them,
  the fixed-point levels of detail and bias rounded as they round, about half
  of them exactly between two codes; each reads back from Mesa's bytes as what
  was packed. A field past its width, an address off its alignment, a stray
  bit and a code no field holds are refused. A view's state names its first
  layer's first level where its image was placed, a cube array's its cubes or
  its layers, and placing an image zeroes what it spans and no other byte.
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
- Compiled image operations on the QPU model answer as the software device
  does: storage reads and writes, fetches at a level and offset, samples
  through every filter and address mode, cubes, arrays and volumes,
  a depth's samples and fetches keeping its code, comparisons through each
  depth type, a depth compared with its own fetch answering as equal,
  sampled and gathered, from code nought to all ones, a reference a whole
  one past either end of a normalised depth held to it, gathers at
  constant, computed and four offsets, queries,
  texel-pointer atomics in every tiling, texel buffers, and a texel written
  in each storage format the software device writes — a level from
  derivatives to within the SFU's estimates. A descriptor each lane names,
  which only the IR yields, answers each lane's own, and a four-sample
  image's samples are fetched from its doubled level. Admission refuses a
  lookup out of order, partly issued, past its queues or left waiting, or
  giving a reference to a state that does not compare or none to one that
  does; a
  texel's utile index, as a level's steps spell it, finds it where its level
  lays it in every tiling and texel size; and each view's words and record's
  state land where a dispatch writes them. A storage image or texel buffer
  whose binding names no format reads every storage format as the software
  device reads it.
- Copies and clears of images run as texel moves on the GPU model and land
  as on the software device, each image read back whole: every format the
  V3D makes filled, uploaded at offsets off a line through padded rows,
  cleared and copied into another of its size; every tiling, in full chains
  of 2D layers, 1D layers and 3D slices of a texel of each size, taking
  random uploads, clears and copies within it over twenty seeds; 2D layers
  and 3D slices copied between them, and 1D rows between two formats; depth
  and stencil moved a plane at a time, the V3D's own texels holding the
  other plane as it was; and an 8-bit image filled and read back through
  buffers ending mid-word, reached to its last byte alone. A region whose
  rows lie past a texel buffer's state moves in pieces that find each texel
  once, each state within a texel buffer's texels from an aligned base.
  Every move compiles through one worker onto lines of its own, and a
  context's reach keeps a block of its largest allocation whole beside its
  arena and moves. The device's statement is held format by format.
  `gpucheck`'s whole work, its image work held, runs on the V3D over the GPU
  model with no breach and nothing recorded (`tests/integration/v3d_check`):
  its images through every tiling `layout` lays out, every format the V3D
  samples fetched — the depth of its own bits cleared into place — every
  depth compared just either side of its reads, both filtered formats sampled
  within the precision it states, and the corpus's images among the families
  held. A texel pointer
  after a thread switch is admitted and reaches its texel in every tiling.
- Every control-list packet the driver writes encodes as Mesa's
  `v3d_packet.xml` (MIT) places its fields — vectors packed from the XML by a
  script reading nothing of the crate's — and decodes back; a bit no packet
  here models, bytes no packet has and a value past its field are refused.
- A transfer's frames move each texel once, a frame's tiling covers every
  tile once within the executor's supertile count, and the binner is given
  each tile's first block and its first chunks; the largest frame's lists fit
  their part of the arena, a copy's frame bins nothing and loads and stores
  each tile, and a fill's stores tiles its first tile cleared to its word.
- Against the model, an update, a fill and copies of sizes a frame, a row and
  a run of frames cut land every byte where the software device's would and
  nowhere else; contexts take turns, cleaned between; a context gone has its
  domain ended, never while current; the binner's pool is given once and a
  second ask is a fault; a hung job's lost context resets the GPU before the
  job goes and the next runs; a switch refused with the GPU stopped resets it
  and is made again, one the kernel cannot record or one to a domain let go
  resets nothing, and one away from a context gone that the kernel will not
  make resets the GPU; a stuck cache resets it before a switch; a refused
  reset fails jobs
  until one answers, and a job the held GPU never ran is never answered done;
  memory let go while a job runs, or while a refused reset may leave one
  running, is given back once the GPU runs nothing, and charged until then;
  the clock works from a job and rests once the GPU idles, and one that will
  not change leaves the GPU running. Each runs with no `Breach` recorded, and
  the model records a carve of the current domain let go while the GPU runs.
- `tests/fuzz_transfer.rs` runs the model beside the software device, giving
  both the same contexts, memory and work: copies, fills and updates sized
  about where frames are cut, fitting their buffers or drawn within, at and
  past their ends, from contexts in turn, some dropped with work queued, on a
  GPU now and then running its jobs late, asking for its pool, refusing a
  switch, refusing its clock, sticking a cache, faulting a binning, hanging a
  job or refusing a reset. Every submission is recorded and answered alike
  and every byte is alike; a fault, hang or refused reset loses its own
  context alone; no `Breach` is recorded; and once a round's contexts are
  gone, every domain and carve is given back.
- A context asks to reach two whole blocks of its largest carve, or of the
  arena where that is larger, and places the largest allocation its limit
  allows at limits on and either side of a power of two past the arena and
  below the arena's own block, in a model domain reaching only what it asked;
  a limit short of what the device keeps for it is refused before the kernel
  makes what it cannot hold; a job lost between its frames goes with no
  reset; a domain whose end faulted is ended at the next reset; each refusal
  of the kernel's is answered as `lib/gpu` names it; and memory is reached
  only within its carve.
- Against the model, every pinned pass is compiled by a worker of its own
  and dispatched, leaving its buffers as the software device does; a grid
  run as one job and as slabs of planes, rows and runs of a row numbers every
  workgroup as one job would, its jobs run at once or late; workgroups the
  core holds at once each keep workgroup memory of their own, the model
  numbering each by its place in its supergroup as the payload does; a
  dispatch past its workgroup memory's slots runs as jobs that each fit; an
  indirect dispatch reads the counts the
  dispatch before it wrote, and a copy after a dispatch lands what it wrote;
  a dispatch of no workgroups runs no job and one past the counts loses its
  context with none run; a pipeline's program and stream lie in memory the
  GPU only reads, given back with it, and one refused its memory gives its
  charge back at once; and a pipeline its context's limit
  cannot hold is refused before anything is carved. Each runs with no
  `Breach` recorded, and the model's rules each record theirs: a compute job
  configured otherwise or queued over one not yet run, a store to read-only
  memory, an L2T dropped holding the TMU's writes, and those writes reached
  before a clean.
- `tests/integration/v3d_check` runs `gpucheck`'s whole work on the driver
  over the GPU model, its engine stepped on a thread of its own and parked on
  the model's nudge while idle, and holds it to the software device: every
  family whose capabilities, formats, features and limits the V3D states is
  held, with no `Breach` and no engine record. A nudge wakes an engine
  parked on the model, and one given a nudge it has not seen answers at once.
- A workgroup holds what the core's QPUs run at once, and the compiler
  refuses workgroup memory a word past what the V3D holds and scratch past
  what an invocation holds.
- `gpucheck` holds a device to what it states: the V3D to its transfers, its
  dispatches, the pinned set, its image work and the corpus on the Pi,
  confirming what the model reads of the 4.2 — the CSD's configuration, each
  workgroup's memory its own in the slot of its place in its job's slab, a
  supergroup's batches resident together across a barrier and
  compare-exchange's comparand written first (`plans/GPU.md` GP9.6.4); each
  level of every tiling sized and placed where `layout` lays it out, each
  sampled format's texture type and swizzle, a depth read as its code —
  `Depth24PlusStencil8`'s within a step — and compared through its depth
  type with the reference carried into that type's reading, and filtered
  samples within the eight bits of a texel and a level the V3D states
  (GP9.7.6). QEMU has no V3D, so the Pi run is the driver's acceptance
  (`plans/GPU.md` MG4).

The crate carries no `unsafe`. Its engine and backend share their work under
`lib/rt`'s lock, and a context's loss is a flag the engine reads on the wake
the nudge after its store sends through the kernel's wait set: no ordering of
the driver's own for the loom oracle to check. The `unsafe` its dependencies
hold — `lib/abi`, `lib/inline`, `lib/collections`, `lib/sync`, `lib/util`,
`lib/drvrt` and `lib/rt` — is interpreted by each one's own miri enrolment,
and `lib/dma-barrier`'s barriers are the silicon's instructions, compiled out
on the host.
