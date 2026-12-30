# `gpucheck`

Stability: experimental.

The `gpucheck` command runs the same work on each GPU a driver serves and on
the software device, and states where their answers differ in each part of it
(`plans/GPU.md` GP11.2, GP5.4–GP5.6, GP8). It is the first holder of
`CAP_GPU`.

A device that writes its clients' memory where it lies is first had copy
pictures straight into a region of the program's own, each read back: a stripe
of it, read just before too, ahead of the rest, so a line the caches kept shows.
The work then updates words into host-visible memory, fills beside them, copies
both through memory the device keeps for itself and back, and submits a fill
past its buffer, which every device must refuse; then runs every pass of the
pinned set on its sample; then, on a device stating the uses it makes of its
formats, the image work: copies between buffers and images and between images,
clears, and a dispatch reading and writing images, samplers and texel buffers;
images of every texel size and of shapes a tiled device lays out each its own
way, copied through and read back whole and in part; a texel of each format the
device samples, fetched, and each depth compared just either side of what it may
read as; and samples filtered between texels and levels, held within the
precision the device states of its filter's weights; then, on one that draws,
the render work: strips, a list, a fan, points and a line, depth-tested,
stencilled, culled, blended and masked, into unsigned normalised, integer and
float targets, four samples resolved; pictures many tiles across, whose
thousands of cells are tested both ways, read past their buffers, cleared and
averaged over part, and added into three unlike targets at once; a target of
every format the device states and a depth of each, of one sample and of four,
blended past both ends of what each holds and back; what a fragment stage does
beside writing a colour, a picture to each thing; every level of a chain drawn
into, and a target as wide or tall as every device draws; depths compared,
stencils tested and written, and colours blended every way there is, through
viewports of every kind, and depths drawn with no fragment stage, alone and
under colour; every shape corners make, drawn by indices of either width and
from none, lines of several widths, and triangles cut where they reach behind
the eye or past what is seen; vertices of every format the device reads,
sixty-four numbers passed between stages and programs holding more than their
registers; 16-bit values read, passed on and drawn as they are; textures sampled
by a fragment stage every way a sampler reads one; what fragments store, and
what a stage asking for its tests first stores over everything that may hide it;
what the vertices and the fragments a device shades together compute together,
asked only what is so whichever those are; passes queued one after another with
none waited for, points drawn by what the pass before stored among them, and
programs that spill; and a draw from a record naming its first instance, which a
device stating no first instances must answer by losing its context — each part
of the pictures drawn in a context of its own, so one a device refuses hides
nothing of the others; then dispatches a fill indirectly with counts past the
device's own, which must lose its context; and last runs the differential corpus
(`plans/SHADER.md` SH7): every instruction the validator admits, written with
the builder into kernels — and a draw's fragment stage — whose inputs are words
of their buffer, each word they leave held to the software device's within the
precision Vulkan states for the instruction that computed it. Every value is one
every conforming device defines alike, but what a subgroup answers, which its
width decides: a GPU running subgroup operations is held to a software device
whose subgroups are as wide as its own. The transfers run on every queue family
stating them, a copy engine among them, each held to the software device's;
every other step runs on the first family running each command it records. Two
devices agree when they leave the same bytes and words, refuse that fill for the
same reason, answer those draws and that dispatch alike, and leave every word of
the corpus within what it is held to. A device stating less than a step or a
kernel uses is not held to it, and its agreement names what it was not held to.

`gpucheck --time` times each GPU instead (`tairix_gpucheck::time`), at filling and
copying 8 MiB, at copying a 1920×1080 picture out to memory, in from it and to
another, clearing one, laying the desktop's translucent surface over another,
drawing one over another, and at the least work there is: the middle of five
rounds of each, every round as many as last 50 ms, and what that is a second. It
holds none to a time.

`gpucheck --shader FILE [--words N]` runs a kernel of the caller's own
instead: WGSL, compiled in `lib/sandbox`'s `wgsl` worker, or SPIR-V, told
apart by the file's first word, admitted before any device is given it and
refused by name where it is not. Its one compute entry point runs over one
storage buffer of `N` words, word `i` starting as `i`, beside a neighbour
context's memory holding a random marker; each GPU agrees where its buffer
reads as the software device's, or where both lost the kernel to its
deadline and went on serving. The CPU waits on each submission its deadline
twice over, since the deadline runs only once the device starts the work and
its end is told only after; a submission answered neither way in that time
is a kernel the device never answered.

What it finds of each GPU, and why a check stopped short, it records in the
system log beside printing it, whole: events `44001` to `44006`
(`tairix_gpucheck::record`), a `--present` run's saying whether the GPU wrote
every frame in the window's own memory.

It finds the served GPUs through the System Information API's `GPU_DEVICES`
and reaches each with `Device::connect`.

Capabilities: `CAP_GPU`, `CAP_SHM`, `CAP_CONSOLE_WRITE`, `CAP_FS_ACCESS`,
`CAP_SANDBOX_SPAWN` (the WGSL compile worker) and `CAP_LOG_EMIT`.
