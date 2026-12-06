# tairix-riscos-wimp

TAIRiX Bridge's Window Manager (`plans/RISCOS-EMULATOR.md` §9.1, RO39): the
`WindowManager` module's half a program uses outside the desktop, as
RISC OS 5.30 answers it, as a built-in module over guest memory.

- **`Wimp_SlotSize`.** The current slot is the application space below the
  memory limit, which a request for a current slot leaves alone: that is a
  task's to change. The next slot starts at a megabyte and is kept in whole
  pages, a size within a page of the top wrapping to nought. R2 is the free
  pool's size.
- **`*WimpSlot`.** `-min` is refused past the current slot, `-max` read, and
  `-next` set, in that order, so a refusal sets nothing after it; each size in
  bytes or with K, M or G. A line begun by a name it does not know is refused.
- **The sprite pools.** The ROM pool of the module's own sprites, and the RAM
  pool `*IconSprites` and `Wimp_SpriteOp` 11 merge sprite files into, grown
  by a file's length first and cut back to its sprites after; a name is looked
  for in the RAM pool, then the ROM pool. `*IconSprites` tries the name with
  22 after it first. `Wimp_SpriteOp` passes on the `OS_SpriteOp` reasons
  RISC OS 5 passes on and refuses the rest; `Wimp_BaseOfSprites` gives both
  pools. The RAM pool is in the RMA, where RISC OS 5 keeps a dynamic area.
- **`*Pointer`.** The pointer on in the pools' arrow, `ptr_default` — the
  module's own in RISC OS 5's pointer colours unless a sprite file put one in
  the RAM pool — set as `OS_SpriteOp` 36 sets a sprite, or off with 0. Only
  the parameter's first character counts.
- **The desktop's calls** are refused, each naming itself.

The crate's tests replay the corpus RISC OS 5.30 was recorded answering, hold
the module to the facts its probes found and its pools to every kind of
session, and fuzz every SWI and its three commands over sprite files whole,
salted and noise; `docs/src/desktop/tairix-bridge.md` describes it.

`no_std`, with no `unsafe`.

## Stability

Tier: `experimental`.
