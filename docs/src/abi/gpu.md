# GPU channel (`gpu-v1`)

`gpu-v1` is how a GPU's driver serves its device to every process that may
use it (`lib/abi/src/gpu.rs`, `plans/GPU.md` GP11.2). The driver runs
[`lib/gpu`](../lib/gpu.md)'s `serve` on the channel; a program reaches it with
`Device::connect` and gets the same `Device` the software one is, so nothing
but what the device states tells the two apart. The frame lives in `lib/abi`;
the bodies are `lib/gpu`'s encoding of the seam's own descriptions, and both
ends link that one encoding, so they cannot drift. A program speaks `gpu-v1`
through `lib/gpu`, as an application speaks Vulkan through its loader rather
than to its driver.

## The channel

Each served GPU has one device channel in the per-node block
`GPU_CHANNEL_ENDPOINTS`, which only the driver bound to that node may bind,
and only where a DMA translation unit translates the node or the platform's
firmware declares none (`plans/GPU.md` GP11.3). The kernel decides it from
the path it recorded for the node's DMA when it loaded the driver, so a
platform declaring a unit — through a malformed table too, whatever the
administrator chose for the functions it would have described — refuses the
bind for a node no unit translates, audited (`DEVICE_CHANNEL_UNCONFINED`,
4270), and the driver drives the device without serving it. The driver never
learns how its node is translated. The driver binds the channel
restricted-sender on `CAP_GPU`, so the kernel refuses a caller without it at
dispatch, and publishes it as a child node carrying `tairix,gpu`. The System Information query
[`GPU_DEVICES`](sysinfo.md) lists every such channel with the node it serves.
Every session holds `CAP_GPU`: a context reaches only what it was given and is
charged for what it makes.

A driver whose device is kept by a thread other than the ones serving it binds
the port `desk_endpoint_for(pid)` — its own `pid` under a fixed tag no pid
reaches — for its serving threads to rouse that thread, and admits only its own
process to it.

## Frames

| Frame   | Header                                                              |
|---------|---------------------------------------------------------------------|
| Request | magic `GPU1` (4), version `1` (2), op (2)                           |
| Reply   | status (4), op (2), reserved `0` (2)                                |

A body is at most `GPU_MAX_BODY` (256) bytes. A reply names the op it
answers, so no reply reads as another's. Its status is `0` for success, a
negated `Errno` for a frame refused before the device was asked (malformed, no
region open, past a bound), or a positive `GpuError` for a device's refusal,
whose detail — a loss, a refused command's index, a disagreement, the sets
and bindings of the image and sampler a refused sampling names — is the body.
A frame naming no op at all is answered with the shared status reply.
`ImageRequirements`, like every request that makes an object, names its
context, whose device answers.

The ops are one for each method of the seam, numbered from 1 in this order:
`Open`, `Close`, `Info`, `CreateContext`, `DestroyContext`, `Status`,
`MemoryUsed`, `Release`, `Allocate`, `Write`, `Read`, `Export`, `Import`,
`DropExport`, `CreateBuffer`, `CreateTimeline`, `TimelineValue`, `Signal`,
`Wait`, `Reached`, `Upload`, `Submit`, `Discard`, `CreateBindSetLayout`,
`CreateBindSet`, `CreatePipelineLayout`, `CreateShaderModule`,
`ImageRequirements`, `CreateImage`, `CreateView`, `CreateBufferView`,
`CreateSampler`, `CreateComputePipeline`, `CreateRenderPipeline`, `Attach`,
`Detach`, `ReadInto`, `WriteFrom` and `MapClient`.

## The region

Anything longer than a body — the device's description, a module's words,
bytes written to or read from host-visible memory, commands, a submission's
waits and signals — crosses in one region the client creates and grants to
the channel, between `GPU_REGION_MIN` (128 KiB) and `GPU_REGION_MAX`
(16 MiB and 128 KiB), named at `Open` and refused unmapped outside them. A body
names its bytes there by a `RegionSpan`, so a client may have requests of several
threads' in service at once, each in a span of its own. `lib/gpu`'s gives a short one a
span to itself, so it waits for no other's answer, and longer ones the rest of the region
in turn, each until it is answered.
The client may change the region at any time, so the server copies a span out
before it decodes it, and checks every span against the region's length. Bytes
written to or read from host-visible memory are no description, so `Write` and
`Read` lend the span to the copy itself: one copy in the server, not one into
a buffer of its own and another out of it. Either side copies the region a piece at a
time, every other copy having its turn between two.

One request copies, or carries of a command buffer, at most `GPU_COPY_MAX` (1 MiB), and a
longer is refused `TooLarge`: what is longer is several, so a worker is on none for long,
however slowly the device's memory reads. Nor is a layout, a bind set or a submission
described by more bytes than it can take, which are refused unread.

- **Commands** cross in `Upload`s staged for their context, the
  last of a command buffer marked; `Submit` checks and queues them, and
  `Discard` lets them go. Each names the submission it is of by a number of the
  client's, and a context stages one at a time: the first of another lets go what
  an earlier one left, so nothing of a submission refused on its way runs with the
  next, whether or not its `Discard` was heard. A client's threads submit to one
  context in turn.
  A pass longer than one `Upload` crosses as its first draws and then the rest. Staged
  commands are charged to the context, so a submission is bounded by the
  seam's bounds and the context's limit, never by the region.
- **A module** crosses whole and is admitted again on arrival, so the region
  must hold the largest module the client makes a pipeline of.
- **What the client derived** while recording — an overlap, a push range — the
  server derives again as the commands arrive; a copy out of an image the
  context does not hold then is refused `Stale` there, since the bytes its
  regions write are the image's to decide.

## Clients, contexts and bounds

A client is the kernel-attested process calling. `Open` maps its region and
watches its exit; `Close`, or the exit, ends its session. Its calls are refused
`NotFound` from then on, those no worker has begun with them, and an `Open` or a
second `Close` `Busy`; the requests a worker is on are served, and once the last
is answered every context it holds is destroyed, its waits answered `Destroyed`
and every export token it made dropped. `Close` is answered once all of it, what those requests
made among it, is gone. A context is named by the id the server
answered and is found among the caller's own before anything else is read, so
another client's id reads as one that never was (`Stale`). Each client holds:

- at most `MAX_CLIENT_CONTEXTS` (64) contexts and `MAX_CLIENT_EXPORTS` (4096)
  export tokens;
- contexts limited to at most half the device's memory each, the limit a
  context that asks for none is given, so no context holds the device's
  memory from every other;
- at most `GPU_CLIENT_CALLS` (8) calls in service, waits among them: the depth
  per sender its channel is bound with.

## Waits

A `Wait` is held by the serve loop, not a worker, and answered when its
timeline reaches its value, when its context is lost or destroyed, when its
timeline goes — released, and held by no queued work — (`Stale`), or when its
timeout passes. The loop's own wait is bounded by the soonest timeout and the
device's soonest job deadline.

## Attachments

`Attach` maps a further region of the client's own, which the client granted
to the channel, for transfers straight into and out of it: the frames of a window
drawn on a device that [writes none of its clients'
memory](#memory-of-the-clients-own), among them, which a frame then reaches with
one copy, made here. It answers the attachment's id; `ReadInto` copies host-visible memory
into an attachment and `WriteFrom` an attachment's bytes into host-visible
memory, each range checked against the allocation and the attachment and
refused past either, never clamped. A client holds at most
`MAX_CLIENT_ATTACHMENTS` (8) attachments and `GPU_ATTACHED_MAX` (1 GiB) of
them in all, each a containment bound on what it makes its server map; the
server maps no more of a grant than the whole pages the attachment names, and
is charged those pages. A grant that is not there is refused `Stale`, another
process's `Foreign`, and one shorter or longer than what is attached
`OutOfRange`, unmapped. `Detach`, `Close` and the client's
exit let them go, a mapping going once no copy holds it.

## Memory of the client's own

`MapClient` maps a further region of the client's own, or one it was only lent,
granted to the channel's driver for its device alone (`ShareTerms::Device`), into
one of its contexts, as memory the device itself reads and writes: a device whose description states a memory type for it alone.
It answers an allocation's id, over which the client makes buffers that
transfer, so a frame is copied from an image straight into the window that shows
it, and the server neither copies it nor maps it. It is charged to the context,
whole pages of it, and let go as an allocation is — released, or with its
context — once no work holds it, so it needs no bound of its own beside the
context's limit. `Allocate` makes none of that type (`NoSuchMemoryType`). A grant
the client did not make is refused `Stale`, one that spans other than the pages
asked for `TooLarge`, and one the device cannot reach `Unsupported`, each
leaving the client its region to use as it would on any device. A device may go
past the CPU's caches to it, so a client settles the bytes each side wrote
(`shm_sync`, [syscalls](../architecture/syscalls.md)); the channel carries
nothing for that, the memory being the client's.

## Exports

`Export` answers a random 16-byte token naming an allocation's memory.
`Import` spends it, whatever its answer, filing that memory in a context of
whichever client presents it; `DropExport` lets it go unspent. The token is
the authority, so a client shares memory only by handing the token to whom it
chooses, and it cannot be guessed.

## Statistics

A GPU's driver tells what the device does on a second endpoint, in the
per-node block `GPU_STATS_ENDPOINTS`, restricted-sender on `CAP_SYSINFO_HW`:
reading a GPU's statistics takes no authority to do work on it, and doing work
on it none to read them. It takes one request, the eight bytes
`GPU_STATS_REQUEST`, and answers a status word and a `GpuUsage`:

| Field | What it is |
|---|---|
| `busy_ns`, `idle_ns` | the time since the device was served that work was on it and that none was: any engine's work, two jobs at once counted once |
| `clock` | the rate the device runs at and the most it runs at, in Hz, or none its driver knows |
| `memory_clock` | the same of its way to memory, where that is another clock |
| `mem_used_bytes`, `mem_total_bytes` | what its clients hold, and the most they may between them |
| `contexts` | the contexts live on it |

Both times are cumulative and never reset, so a reader takes a two-sample delta
over an interval of its own. The device is busy from when a job starts on it
idle until none is on it nor ready to be; that costs one reading of the clock
as it goes idle, the start's being the one its deadline is counted from. The
System Information query [`GPU_DEVICE_STATS`](sysinfo.md) lists every served
GPU's.

## The serve loop

Requests run on up to `MAX_SERVE_WORKERS` (8) workers, and clients have their turns at
them. A worker begins the oldest request it may of the client whose last turn was longest
ago, so however many one client has waiting, and however long those begun for another take,
its next waits for no more than a turn of each. No client is on more than three quarters of
the workers at once, whatever it asks for; nor is what a client can make take long — memory
or an image zeroed, which a device may do behind the work that client has running, a module
checked, a pipeline compiled, and on a device whose host makes a context's things one at a
time all else it makes, which may wait behind those — and each client on no more than half
of those, so that neither its other requests nor another client's wait for it.
A question of the statistics is a worker's too, since the clocks may be another
driver's to tell. Waits, completions and the watchdog stay on the loop, and so does noting a
client's exit or `Close`, whose contexts a worker destroys. The loop takes
one call a turn, so no stream of calls holds back an exit, a completion or
the watchdog, and refuses a call whose caller the kernel cannot attest in the
shared status frame, unread. A job past its deadline is answered as overran,
though its client has gone: its context is lost and its driver told, on every
device that does not time its own work.
