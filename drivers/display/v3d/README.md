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

## Supported hardware

The V3D 4.2 of the BCM2711. The Pi 5's V3D 7.1 encodes its instructions and
its register file differently and is not supported.

## Limitations

The crate holds the instruction set alone: it binds no device and ships no
bundle. The driver that does is `plans/GPU.md` GP9.5.

## Required capabilities

None: it binds no device.
