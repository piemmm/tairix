# `tairix-drv-display-v3d`

The Raspberry Pi 4's GPU, the V3D 4.2 (`plans/GPU.md` GP9).

Stability: **experimental**.

## What it holds

`qpu` is the instruction set of the V3D 4.2's shader processors. Every
instruction — an ALU instruction issuing an add and a multiply operation with
their operands, packs, unpacks, conditions and signals, or a branch — is
modelled as the hardware holds it, decoded totally (a word decodes to the one
instruction it encodes or is refused) and encoded canonically, and shown in
the notation of Mesa's V3D disassembler.

The encoding is held to Mesa's disassembler vectors, which no reading of
TAIRiX's wrote. `tests/fuzz_qpu.rs` holds random words, and words a few bits
from ones that decoded, to the round trip, and every model mutated from a
decoded one as well.

`compile` turns a compute, vertex or fragment shader lowered by `lib/shaderir`
into a `program` of those instructions and its uniform stream: values as the
software device computes them, 16-bit ones rounded where they are computed,
image operations as TMU lookups reading state records beside the stream,
divergent branches predicated, a draw's attributes, varyings and tile writes as
its pipeline has them, registers allocated over the accumulators and the
register file a thread count leaves, spilling to scratch at two threads, and
each straight run scheduled for the two ALUs. `admit` checks a program whole
before the driver runs it — every word one the V3D defines and the compiler
emits for its stage, every branch within it, every TMU access issued by every
lane but a texel's write, each lookup configured from its records — a reference
given exactly where its record's state compares — and issued whole, every
register read written first on every path, and what a draw's program gives
written whole and as its pipeline states it — so admission, not the compiler, is
the trust boundary. `service` is the compile sandbox: each pipeline is compiled
by a worker of its own, the driver's own binary holding no capability, and its
answer is believed only once admitted. `model` (feature `test-support`) runs
programs in the driver's tests, held there to the software device, its TMU's
lookups as Mesa reads them. `layout` lays images out as the TMU derives them
from their first level, held to vectors Mesa's own layout code computed, and
`texture` packs the texture and sampler states the TMU reads them through, held
to Mesa's own packer; `image` is the images, views, texel buffers and samplers
`lib/gpu` makes of them, and `target` how the tile buffer holds each format
rendered to, held to Mesa's own tables.

The driver binds the V3D's node and serves the GPU through `lib/gpu`: each
context a DMA context of its own, the kernel's, its memory carved into it;
buffer copies, fills and updates run as frames through the tile buffer, and so
do a picture's copies and clears where tiles hold it whole (`pictures`); other
copies of images and their clears run as texel moves — `lib/shaders`' pinned `texels`
programs, compiled as the driver opens and carved into each context (`moves`,
`own`), each region planned by `texels` — compute dispatches, direct and
indirect, as jobs of
the compute shader dispatcher; and render passes as frames binned and rendered
from the lists their draws are written as (`pass`, `render`, `cl`), in memory
each context keeps from one to the next (`kept`), one to a pass but where what a
fragment stores must wait for depths another program writes. An engine thread
alone drives the GPU, woken by its interrupt: a frame is written and binned while
those before it of its context are rendered, wherever its vertices are read from
nothing they write (`engine::lane`). Its caches are kept between jobs and
contexts, a hung or faulting GPU reset, what a context lets go given back only
while none of its work runs, and its clock and the core clock its way to memory runs at held at
their most only while it works. `gpu_model`
(feature `test-support`) stands in for the GPU and the kernel in the driver's
tests, binning, covering and blending as the hardware does and running programs
on the QPU model; `tests/fuzz_transfer.rs` and `tests/fuzz_pass.rs` hold random
transfers and scenes on it to the software device's.

## Supported hardware

The V3D 4.2 of the BCM2711, one core, enabled by the image's `tairix-gpu`
overlay. The Pi 5's V3D 7.1 encodes its instructions and its register file
differently and is not supported: the driver refuses any GPU not a V3D 4.2 of
one core.

## Limitations

The GPU serves transfers, compute and drawing: copies, fills and updates of
memory; copies between buffers and images and between images, and clears;
compute pipelines over buffers, images, texel buffers, samplers
and push constants; and render passes of one sample a pixel or four, up to
four colour targets with a depth and stencil. It draws no lines wider than 32
pixels and no depth clamped, takes no second colour or logic operation, runs
no fragment stage once a sample, stores nothing from a vertex stage, and
blends no 32-bit float. It refuses 64-bit arithmetic by name. QEMU has no V3D,
so the driver runs only on the Pi; its tests run it against the model.

## Required capabilities

- `CAP_MMIO_MAP` — the hub's and the core's register windows.
- `CAP_MEM_DMA` — its DMA contexts, the memory carved into them, the switch
  between them and the GPU's reset.
- `CAP_SHM` — the carves, each a region mapped into the driver, and the clients'
  own regions mapped into their contexts.
- `CAP_IRQ_BIND` — the GPU's interrupt, which answers each binning and
  rendering job.
- `CAP_IPC_ENDPOINT` — the calls to its clocks.
- `CAP_IPC_BIND_PRIVILEGED` — the GPU channel's endpoint, and the one its
  statistics are told on.
- `CAP_HW_EMIT` — publishing the GPU's channel as a child of its node.
- `CAP_SANDBOX_SPAWN` — its compile workers, each its own binary holding no
  capability.
- `CAP_LOG_EMIT` — the decisions it records.

It runs in user space and never requests `CAP_DRV_KERNEL`.

## Events

| Event | Id |
|---|---|
| The GPU was reset, and why | 24950 |
| A reset failed: the GPU is touched no more until one answers | 24951 |
| A context's end waits for the next reset | 24952 |
| The GPU is served | 24953 |
| A clock of the GPU's would not say its rate or change | 24954 |
| What the GPU's registers read as a reset stops its work | 24955 |
| What its counters counted of that work | 24956 |
| The rates the GPU's clocks run at as it works, first and whenever they change | 24957 |

A compile worker that crashes or cannot be started is recorded under
`lib/sandbox`'s events.
