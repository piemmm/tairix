# tairix-flowgraph

Stability tier: **experimental**

Control-flow graphs, and which of their nodes run before which: a directed
graph with its lists packed, and its dominator tree. `no_std` with `alloc`, no
dependencies, and `#![forbid(unsafe_code)]`.

## What it provides

- `Graph`: nodes `0..n` and the edges between them, its successor lists packed;
  and the same reversed.
- `Dominators`: the tree of a graph from a root, each node's immediate
  dominator, whether one node dominates another in two comparisons, and the
  nodes each after its dominator.
- `Work`: the tables a tree is computed in, kept from one to the next.
- `Fault`: an edge naming no node, or no memory.

A graph reversed and rooted at its exit gives post-dominators.

## Tests

`cargo test -p tairix-flowgraph`: on random graphs of every sort one node
dominates another exactly where no way from the root reaches that without it; a
graph as long as a program may be, and a loop left from everywhere, are walked
once; and a stray edge is refused.

The design is in `docs/src/lib/flowgraph.md`.
