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

`compile` turns a compute shader lowered by `lib/shaderir` into a `program`
of those instructions and its uniform stream: values as the software device
computes them, divergent branches predicated, registers allocated over the
accumulators and the register file a thread count leaves, spilling to
scratch at two threads, and each straight run scheduled for the two ALUs.
`admit` checks a program whole before the driver runs it — every word one the
V3D defines and the compiler emits, every branch within it, every TMU access
issued by every lane, and every register read written first on every path —
so admission, not the compiler, is the trust boundary. `service` is the compile sandbox: the compiler runs in
a worker, and its answer is believed only once admitted. `model` (feature
`test-support`) runs programs in the driver's tests, held there to the
software device.

## Supported hardware

The V3D 4.2 of the BCM2711. The Pi 5's V3D 7.1 encodes its instructions and
its register file differently and is not supported.

## Limitations

The crate compiles and admits compute programs but binds no device and ships
no bundle: the driver that does is `plans/GPU.md` GP9.5. Images, drawing,
16-bit arithmetic and subgroup operations are refused by name until GP9.7–
GP9.10 bring them.

## Required capabilities

None: it binds no device.
