# tairix-flowgraph

`lib/flowgraph` answers which parts of a program run before which, however it
goes. The SPIR-V validator (`docs/src/lib/spirv.md`) checks by it that a value is
made before it is used and that control flow nests; the V3D's shader compiler
(`docs/src/drivers/v3d.md`) tells by it which lanes meet where, what a skip
passes over and what may be worked out once; and the code generator's checker
(`docs/src/lib/codegen.md`) holds its own IR to it. It is `no_std`, depends on
nothing, and forbids `unsafe`.

- **Near linear on any graph.** Dominators are found by Lengauer and Tarjan's
  algorithm with path compression. The usual iterative method walks up the tree
  once for each way into a block, so a loop a program leaves from fifty thousand
  places takes it billions of steps, and a shader is its author's to shape.
- **No recursion.** Every walk keeps its own list, so a graph as deep as a
  program may make costs no stack.
- **Two comparisons a question.** A tree's nodes are numbered as a walk of it
  enters and leaves them, and one dominates another where its numbers hold the
  other's.
- **Rebuilt in place.** A graph, a tree and the tables it is worked out in keep
  their memory, so a module's many functions share it. Each allocation may be
  refused, which is an answer and not an abort.
