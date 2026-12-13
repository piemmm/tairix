# V3D GPU driver

`tairix-drv-display-v3d` (`drivers/display/v3d`) is the Raspberry Pi 4's GPU,
the V3D 4.2, driven natively: its compiler, command builder and memory model
are TAIRiX's own (`plans/GPU.md` GP9). It holds the shader processors'
instruction set, the compiler from the shared IR to it, the admission of what
the compiler answers and the compile sandbox's service, and it binds the GPU
and serves its transfers through [`lib/gpu`](../lib/gpu.md); the GPU running
programs is GP9.6's. The GPU's own MMU, and the reset that turns it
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
with the capabilities `REQUIRED_CAPABILITIES` names. Of the node's grants it
takes:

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
owes the other anything — and one family of one queue that transfers, each
job running at most 10 s (`info::MAX_JOB_SECS`). An allocation is at most
`info::MAX_ALLOCATION_BYTES`, 1 GiB: a context reaches three blocks of its
largest (below), and three of the next power of two pass the 4 GiB the GPU
addresses. It states no image,
binding, pipeline or capability, so `lib/gpu` refuses those before the driver
sees them.

## Contexts

A context is a DMA context of its own (`dma_context_create`), so no context's
job reaches another's memory: the GPU reaches only what the context current
maps. It asks to reach three blocks of the largest carve within what its
limit leaves past the arena, or of the arena where that is larger: each carve
takes a naturally aligned power of two above the block holding address 0, so
two of the three are whole and the largest allocation the limit allows always
has one beside the arena. The kernel's domain reaches all the table that
reach needs holds, which is at least as far, so the driver states only what
it needs. The table is not taken from the limit first, as the reach shapes
it: near a power of two the block may be one too large. It never passes the
GPU's 32-bit addresses. The table the
kernel holds for it and the arena carved into it (`transfer::ARENA_BYTES`,
176 KiB) are answered as the bytes the device keeps for the context, which
`lib/gpu` charges to the context's limit: a limit short of the arena is
refused before the kernel makes anything, and one short of the table and
the arena before the arena is carved. Memory is
carved into the context's domain (`shm_create_dma`), each carve's CPU view a
region of the driver's process; a carve takes whole pages, and the rest of its
last page is charged with it.

A context gone is retired by the engine: if its domain is current the caches
are cleaned and the `Dma` grant's domain made current in its place, then its
arena goes and its domain ends. A domain the kernel will not end yet — one a
switch that went unconfirmed may still walk, or one its unit could not let go
— ends at the next reset. The
charge for the context's table and arena stays with its domain until the
domain ends, and a carve's goes with the carve. Room for every live context's
retirement is reserved as the context is made, so a context's drop never
allocates.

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
landed as a copy. The arena holds, at offsets fixed and page-aligned at
compile time, the frame's lists, the binner's tile allocation memory and tile
state for 256 tiles, a 4 KiB overflow pool, and the staging.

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
list's end address and answered by its interrupt.

- **Caches.** The V3D's caches sit ahead of its MMU, indexed by device
  address. Every binning and rendering job begins with the L2T and every
  slice cache invalidated, so none reads what another job or context left;
  a context is switched away from only once the TMU's write combiner and the
  L2T's dirty lines are written back, within 100 ms
  (`engine::CLEAN_BUDGET_NS`), so nothing it dirtied lands through another's
  table.
- **Ordering.** The lists and an update's staged bytes reach memory before
  the doorbell (`dma_wmb`), and what a frame stored is read only after its
  answer (`dma_rmb`).
- **The binner's memory.** A binning job asking for more than its tile
  memory is given the arena's overflow pool once; a frame binning nothing
  never asks, so a second ask is a fault.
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

Each reset, failed reset, deferred end and clock refusal is recorded through
`lib/log`, as is the GPU being served (events 24950–24954, listed in the
crate's README). A domain the kernel refuses to end until a reset is kept and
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
`MAX_INSTRUCTIONS` or `MAX_UNIFORMS` among them — memory it could not have,
and by name an operation the V3D does not run yet (`Unsupported`): images,
subgroup operations, 16-bit and 64-bit scalars, and the vertex and fragment
stages' operations.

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
reads back what it asked for; every register, accumulator, flag and the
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
`service::WORKER_MEMORY`: a compile's working set follows its module. The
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
bounds is answered in one frame.

## The QPU model

`model` (feature `test-support`) runs a program over a dispatch: batches of
sixteen lanes with their payload, the register file divided among threads,
accumulators and flags, the uniform stream, the TMU's general memory
operations and their queue, the SFU's latency, a thread switch losing what
it loses and a barrier across a workgroup's batches. Its SFU is correctly
rounded, or as coarse as `Supply::sfu_skew` sets for the reciprocal and the
inverse square root; its other float operations flush subnormals, as the
V3D's arithmetic does. It faults on what admission rules out — a read of
what nothing wrote, a register past the thread's part, a uniform past the
stream, the TMU's queue overflowed or read empty, a workgroup of no
invocations or past `program::MAX_WORKGROUP_INVOCATIONS` — and on a memory
access past its memory, a runaway and a deadlock. Its reading of the 4.2 is
Mesa's (MIT), so the Pi, not the model, is the oracle (`plans/GPU.md` GP9.6).

## The GPU model

`gpu_model` (feature `test-support`) stands in for the GPU and the kernel
behind the `platform::Platform` seam: domains, carves, the switch and the
reset; the registers the engine drives; and the control list executor running
a transfer's frames — the binner writing every tile's list, the renderer
loading, clearing and storing raster tiles through a tile buffer, and the
interrupts each raises. It holds the driver to the rules the hardware and the
kernel set, recording a `Breach` rather than hanging: the caches invalidated
before every job and cleaned before a switch away, a rendering list only over
the frame its binning wrote, the binner given the tile memory its frame needs,
no access outside the current domain's carves, no register touched while the
GPU is held, no domain ended while current or holding memory, and no job
started without a domain current or the clock asked to work. Its `Knobs` make
it misbehave as a healthy GPU never does: a job that never ends, a binner
asking for its pool, switches and resets refused, a cache that never cleans
and a clock that will not change. Its reading of the 4.2 is Mesa's and the
GPL-2.0+ `v3d` driver's, so the Pi, not the model, is the oracle.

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
  uniform choices on push constants, atomics on each invocation's own words)
  and their admitted mutants: compiling is total, everything compiled is
  admitted, and it runs on the model, given the scratch it declares, writing
  nothing but its buffers, workgroup memory, scratch and discard region; a
  module of neither floats nor shared writes, whose output every device
  computes alike, leaves it as the software device does, to the bit.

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
  the clock works from a job and rests once the GPU idles, and one that will
  not change leaves the GPU running. Each runs with no `Breach` recorded.
- `tests/fuzz_transfer.rs` runs the model beside the software device, giving
  both the same contexts, memory and work: copies, fills and updates sized
  about where frames are cut, fitting their buffers or drawn within, at and
  past their ends, from contexts in turn, some dropped with work queued, on a
  GPU now and then asking for its pool, refusing a switch, sticking a cache,
  refusing its clock or faulting a binning. Every submission is recorded and
  answered alike and every byte is alike; a fault loses its own context
  alone; no `Breach` is recorded; and once a round's contexts are gone, every
  domain and carve is given back.
- A context asks to reach two whole blocks of its largest carve, or of the
  arena where that is larger, and places the largest allocation its limit
  allows at limits on and either side of a power of two past the arena and
  below the arena's own block, in a model domain reaching only what it asked;
  a limit short of what the device keeps for it is refused before the kernel
  makes what it cannot hold; a job lost between its frames goes with no
  reset; a domain whose end faulted is ended at the next reset; each refusal
  of the kernel's is answered as `lib/gpu` names it; and memory is reached
  only within its carve.
- `gpucheck` holds a device serving transfers alone to its transfers, as it
  holds the V3D on the Pi. QEMU has no V3D, so the Pi run is the driver's
  acceptance (`plans/GPU.md` GP9.6).

The crate carries no `unsafe`. Its engine and backend share their work under
`lib/rt`'s lock, and a context's loss is a flag the engine reads on the wake
the nudge after its store sends through the kernel's wait set: no ordering of
the driver's own for the loom oracle to check. The `unsafe` its dependencies
hold — `lib/abi`, `lib/inline`, `lib/collections`, `lib/sync`, `lib/util`,
`lib/drvrt` and `lib/rt` — is interpreted by each one's own miri enrolment,
and `lib/dma-barrier`'s barriers are the silicon's instructions, compiled out
on the host.
