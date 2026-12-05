# V3D GPU driver

`tairix-drv-display-v3d` (`drivers/display/v3d`) is the Raspberry Pi 4's GPU,
the V3D 4.2, driven natively: its compiler, command builder and memory model
are TAIRiX's own (`plans/GPU.md` GP9). It holds the shader processors'
instruction set, the compiler from the shared IR to it, the admission of what
the compiler answers, and the compile sandbox's service; binding the device
and serving it are GP9.5's. The GPU's own MMU, and the reset that turns it
off, are the kernel's (`kernel/iommu/v3d`, GP9.4): the driver is granted the
hub window but the MMU's page, and reaches what the kernel mapped for it
([DMA translation](../security/iommu.md#a-unit-inside-its-master)). The
kernel holds the GPU in reset from the driver's load, so the driver's first
call is `device_reset`, with no window mapped; it maps its windows once that
answers. The MMU raises no interrupt: the kernel records its faults at each
`dma_context_select`, each removal, each reset and the driver's end, and a
stream that storms is left with no context current, `dma_context_select`
refused with `DeviceFault`, until the driver resets the device.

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
reads back what it asked for; every register,
accumulator, flag and the multiplier's rtop written on every path before it
is read — the payload alone written at entry, a thread switch losing the
accumulators, flags and rtop — so no context reads another's leftovers; the uniform stream read at one
position on every path and never past its end, each entry one the dispatch
supplies; the TMU's queues within their depth; every path reaching the
program's end; and the bindings, workgroup size, workgroup memory and scratch
within the layout. A refusal names the first instruction found wrong, where
it is one instruction's.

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
access past its memory, a runaway and a deadlock. Its reading of the 4.2 is Mesa's (MIT), so
the Pi, not the model, is the oracle (`plans/GPU.md` GP9.6).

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

The crate carries no `unsafe` and shares no state. The `unsafe` its
dependencies hold — `lib/util`, `lib/collections`, `lib/sync`, and `lib/rt`
through the software device — is interpreted by each one's own miri
enrolment, so neither the miri nor the loom oracle has anything of the
driver's to look at.
