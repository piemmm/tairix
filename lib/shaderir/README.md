# tairix-shaderir

Stability tier: **experimental**

The shader IR every GPU back end lowers from, and the one front end that
lowers an admitted SPIR-V entry point into it (`plans/GPU.md` GP9.2).

## What it provides

- `lower`: an entry point's `Shader` under a module's specialized constants —
  its calls inlined, its blocks laid out in structured order with the loops
  among them, each instruction read into the IR's operation families over
  virtual registers of a varying or a uniform class, every pointer rooted and
  each access chain walked into steps, each load and store planned for its
  layout, its built-ins given or carried by ports, and each edge's phi copies
  one parallel move — and what the constants decide settled: a choice, a
  product by one or a sum with nought made a copy, a way never taken dropped,
  and blocks only ever run one after another made one. `Lanes` is the back end's
  word on whether the lanes it runs together hold one workgroup's invocations.
- `Shader::keep_outputs`: the outputs a pipeline takes kept, component by
  component, and every other dropped with whatever only it needed, each image
  operation left told which words of its result are read.
- `ir`: the IR — registers, scalars, the operation families, instructions,
  blocks and edges, memory roots, steps, plans, ports and the `Shader`.
- `bounded`: building refused past a bound and refused where memory runs out,
  as every lowering stage builds, and `Fault`, why a module was not lowered.

The software device (`lib/gpu`) allocates the shader's registers and runs
it; the V3D driver compiles it to QPU code. Each sequences an edge's copies
through `lib/codegen`.

## Limits

Every step is bounded by a fixed budget, refused past it as `Fault::Budget`
(`docs/src/lib/shaderir.md`), and a guarantee of the validator's found broken
is refused as `Fault::Malformed`. `no_std` + `alloc`; forbids `unsafe`.
