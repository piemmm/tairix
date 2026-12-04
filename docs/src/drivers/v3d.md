# V3D GPU driver

`tairix-drv-display-v3d` (`drivers/display/v3d`) is the Raspberry Pi 4's GPU,
the V3D 4.2, driven natively: its compiler, command builder and memory model
are TAIRiX's own (`plans/GPU.md` GP9). It holds the shader processors'
instruction set; binding the device and serving it are GP9.5's.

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

The crate carries no `unsafe`, has no dependencies and shares no state, so
neither the miri nor the loom oracle has anything here to look at.
