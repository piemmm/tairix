# tairix-riscos-wimp

TAIRiX Bridge's Window Manager (`plans/RISCOS-EMULATOR.md` §9.1, RO39): the
`WindowManager` module's half a program uses outside the desktop, as RISC OS
5.30 answers it, as a built-in module over guest memory.

- **`Wimp_SlotSize`.** The current slot is the application space below the
  memory limit, which a request for a current slot leaves alone: that is a
  task's to change. The next slot starts at a megabyte and is kept in whole
  pages, a size within a page of the top wrapping to nought. R2 is the free
  pool's size.
- **`*WimpSlot`.** `-min` is refused past the current slot, `-max` read, and
  `-next` set, in that order, so a refusal sets nothing after it; each size in
  bytes or with K, M or G. A line begun by a name it does not know is refused.
- **`*Pointer`.** The pointer on in the Window Manager's own arrow and RISC OS
  5's pointer colours, set as `OS_SpriteOp` 36 sets a sprite, or off with 0.
  Only the parameter's first character counts.
- **The desktop's calls** are refused, each naming itself.

The crate's tests replay the corpus RISC OS 5.30 was recorded answering, hold
the module to the facts its probes found, and fuzz every SWI and both
commands; `docs/src/desktop/tairix-bridge.md` describes it.

`no_std`, with no `unsafe`.

## Stability

Tier: `experimental`.
