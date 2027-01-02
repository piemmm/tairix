# `tairix-shaderir` — the shader IR

`lib/shaderir` holds the IR every GPU back end lowers a pipeline's entry point
from, and the one front end that lowers an admitted SPIR-V entry point into it
(`plans/GPU.md` GP9.2). What a module means is read once — its types, layouts
and specialized constants are `lib/spirv`'s lowering view (`plans/SHADER.md`
SH8) — and every back end starts from the same `Shader`: the software device
sequences its edges, allocates its registers and runs it ([`tairix-gpu`](gpu.md)),
and the V3D compiles it to QPU code (GP9.3).

## The front end

`lower(admitted, entry, specialized, workgroup, lanes)` answers the entry
point's `Shader`, with:

- its calls inlined, each call site a construct whose merge is the code after
  the call;
- its blocks laid out so every construct comes before its merge and a loop's
  construct before its continue construct and that before its merge, and each
  block after every block that branches to it but round a loop: every edge but
  a loop's back edge leads forward, a join and a case fallen into follow all
  their way in, and lanes run block by block in that order meet again at each
  merge. The loops are listed by header and last block. The blocks no branch
  from the entry reaches are left out, since they never run, and so are the
  variables only another entry point reaches;
- each instruction read once into the IR's operation families — component-wise
  maps of one, two and three operands, shifts, comparisons, conversions,
  selections, vector and matrix operations, packings, the wide operations,
  bit fields, `Ldexp`, dynamic extraction and insertion, access chains, loads,
  stores, atomics, image operations, subgroup operations, derivatives and
  fences — over virtual registers;
- values the same in every lane a back end runs together put in the uniform
  class: a pure operation of uniform operands, and a load through a uniform
  pointer from memory no invocation of the dispatch writes — push constants, a
  uniform buffer, a built-in held once for the lanes. A phi, a derivative, a
  subgroup operation and an atomic are varying. Whether the workgroup's id is
  uniform is the back end's to state: `Lanes::OneWorkgroup` where each group
  of lanes it runs holds one workgroup's invocations alone,
  `Lanes::ManyWorkgroups` where it may hold several;
- every pointer rooted — in each lane's private words, in words the lanes
  share, in workgroup memory, in a binding or in the push constants — and each
  access chain walked into steps: constant byte steps added together, and
  folded into a constant pointer where the chain's base is one; an index scaled
  by its level's stride and bounded by its level's count, but for an array as
  long as its buffer, which its binding's range alone bounds;
- each load's and store's plan: a run of words for memory laid out as
  registers hold values, and a list of scalars for a buffer's explicit layout —
  its offsets, array and matrix strides and majorness — made once for each type
  and layout however often either is used;
- the built-ins: what a compute invocation is given written into its memory
  before its lanes run, and a vertex or fragment stage's located inputs and
  outputs and the built-ins its fixed function feeds and takes carried by ports
  onto the private words they are loaded from and stored to;
- each phi a copy on every edge into its block, an edge's copies one parallel
  move, which each back end sequences in its own places;
- a switch's cases sorted by their literals, as its selector holds them, and
  one edge for each block it reaches however many labels name it.

A vector's component, a part of a constant, a shuffle's run of one source, and
a composite of one register's own words in order are read where they lie
rather than copied; a part of a larger composite is copied out, so the whole is
not kept live as long as the part. Zero values share runs of zeros that
together hold under twice the longest, and each structure's member offsets are
found once.

## The IR

A value of *n* words is a run of *n* consecutive words of one class: varying,
a word for each lane, or uniform, one word the lanes share. A lane holds a
scalar in a word, a 64-bit one in two, the low word first; a 16-bit one in its
word's low half, the high half clear; a Boolean as one or zero. A pointer is
two words, its descriptor element and its byte offset; an image or a sampler
handle is one, a sampled image two. An image operation and a texel pointer
carry the image's declared shape (`ir::ImageShape`) — its dimension,
arrayedness, samples and storage format — which a back end may choose a
lookup's registers and a store's packing by, since a view bound to it is of
that shape and, where it names one, that format. Before a back end allocates
them, each value's register is virtual (`ir::Virtual`, from `ir::VIRTUAL` on),
and the uniform words below `VIRTUAL` hold the constants, where they stay.
`Inst::visit` and `Term::visit` walk every register an instruction or a
terminator names, what is read before what is written, each told its words and
whether it is written, and `Inst::names` the same of an instruction without
changing it, so every back end reads what an instruction names through one
definition.

Every operation means what the SPIR-V instruction it was read from means, and
**every value is defined**, so nothing a module computes depends on the
machine, the run or another context's work:

- arithmetic wraps; division and remainder by zero give zero, and `MIN / -1`
  gives `MIN`; a shift by the width or more gives zero;
- a float is computed as a double and rounded once to its width; minimum,
  maximum and clamp take GLSL's formulas, never a choice of zero's sign the
  target makes;
- a float converted to an integer saturates, and a `NaN` gives zero;
- a packing to normalised codes holds each component to its range, a `NaN` as
  zero, and rounds it to the nearest code, a half away from zero, as a stored
  texel's channel is;
- `OpUndef`, an undefined shuffle component, an unwritten variable and
  workgroup memory read zero, as does a component past its vector; a point its
  module says is never reached returns zero from its function;
- a subgroup operation folds its active lanes in lane order, and a lane it
  names that is not running gives zero; a ballot is read only in the bits of
  its subgroup's invocations;
- a narrow switch selector reaches the cases its literals name as the
  selector's own width holds them;
- an access past what a pointer reaches — a binding's range, a view's extent,
  levels or layers, a variable — reads zero, one for an alpha the format
  lacks, and writes nothing, scalar by scalar; a texel written with fewer
  components than its view has writes zero to the rest; an image's size at a
  level its view has not is zero;
- a border colour fills only the channels a view's format holds, in what they
  read as, the rest as a texel lacking them; a depth reference is held to
  `[0, 1]` only for a normalized format;
- a gather's computed offset is held to the offsets every device takes
  (`tairix_spirv::TEXEL_OFFSETS`), which the validator holds a constant one
  to.

An image operation also says what is asked of its result: which of its words
anything reads (`Image::wanted`, which keeping a pipeline's outputs narrows), and
whether every one it gives may be had as a half (`Image::halves`, where the module
decorates the result `RelaxedPrecision`). A back end whose texture unit returns
only some words, or two to a register, asks for no more.

## Settling what the constants decide

One module serves several pipelines, told apart by specialization constants: a
shadow taken or not, a material's tile read or not. Once the constants are known
`lower` settles what they decide, so no back end is given the rest:

- a choice by a constant is a copy of what it chooses, and a product by one or a
  sum with nought a copy of what it is of, each component by itself;
- a branch or switch on a constant goes one way, what nothing then reaches is
  dropped, and a loop nothing goes round any more is no loop;
- blocks only ever run one after another are made one, a function's among its
  caller's as well, which leaves a back end's scheduler the whole of them to order.

A way gone may settle a value only it set, so this is gone over again until no
way goes, and at most four times. What is known is known of a shader's first
2<sup>20</sup> virtual words; what a constant decides past them is left to be
decided as the shader runs.

## Keeping what a pipeline takes

A pipeline often takes less than an entry point gives: a target with no
attachment or an unwritten channel, or a varying the next stage never reads.
`Shader::keep_outputs` keeps the outputs a back end asks for — a located one
component by component, a built-in whole — and drops the others with every
instruction, input and private word only they needed. Copies, and a lane's own
memory through a constant pointer, carry what is live word for word, so one
member of a structure kept keeps no other; an effect is kept whatever outputs
are not; and the blocks and their branches stay as they were.

What only moves words is cut to those that are live, a run of them at a time, and
any other instruction kept is kept whole with every word it reads. So nothing
that is kept reads a word nothing is left writing, which a back end that writes
only what an image is asked for would have nothing to read.

## Bounds

Lowering trusts the validator's verdict but never its own reading of it: a
guarantee it finds broken refuses the module as `Fault::Malformed`. Everything
it builds is bounded, a security bound like the validator's own, refused past
it as `Fault::Budget`:

| Bound | Of |
|---|---|
| 2<sup>20</sup> | instructions, calls inlined; edge copies; switch cases |
| 2<sup>19</sup> | blocks |
| 2<sup>18</sup> | inlined instances |
| 2<sup>23</sup> | operands walked |
| 2<sup>22</sup> | words of constants |
| 2<sup>24</sup> | parts of constants visited, structure members read, type levels of explicit-layout plans |
| 2<sup>22</sup> | scalars of explicit-layout plans |
| 2<sup>16</sup> | words of a value |
| 2<sup>28</sup> | words of every value together |

Its time grows with what it walks — every inlined instance's operands and the
tables it spans, however little a walk builds — and the budget bounds each.
Memory it cannot have is `Fault::OutOfMemory`, never an abort: `bounded`'s
`push`, `filled` and `next_index` are how it and a back end build.

## Tests

The front-end tests make one edge for a switch's many labels of one target and
sort its cases; share runs of zeros, whatever a zero value's type; refuse
constants past their words and their parts past their budget, and lay out a
structure of the most members in one walk and constants sharing parts of no
words without walking them; build nothing for values of no words however often
they are inlined, and treat a call's result of no words as any other value;
hold the operands each inlined instance walks to their budget; leave another
entry point's variables alone; share a callee's private words between calls
one after another; give a vertex and a fragment stage their ports and
built-ins and read a level-of-detail query's coordinate; carry an image's
declared shape on its operations and its texel pointers; plan a type's
explicit layout once however often it is loaded, and share one plan between
loads of one type laid out alike; take no step of no bytes and one for bytes
in a row, and share the constant of chains folding to one pointer; read
components and runs of them where they lie and copy a large composite's part
out; round a narrowing as its rounding mode says; leave an edge's swap of two
phis one parallel move; and put the workgroup's id in the uniform class only
where the back end's lanes hold one workgroup. Outputs kept keep only what
they need: component by component, through a structure's one member, through
every variable a value passes and round a loop that still turns as its count
says, with every store a computed pointer may reach and every effect; an image
is told which of its words are read and where halves hold them. What a constant
settles is settled and no more: the way it chooses is the only one left and one
no constant chooses stays, a word written over is not known by what it held, only
the components a constant chooses or does nothing to are copied, a switch goes to
its case or its default, a loop keeps its place as blocks before it go, and
blocks run only one after another are one. The software device's tests and its
`fuzz_shader` harness lower every module they run through it.

The crate carries no `unsafe`, keeps no state between calls and takes no lock,
so neither the miri nor the loom oracle has anything of its own to look at.
