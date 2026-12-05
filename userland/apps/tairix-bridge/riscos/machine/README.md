# tairix-riscos-machine

TAIRiX Bridge's machine mode (`plans/RISCOS-EMULATOR.md` §12, RO31): an
Archimedes running RISC OS 3.1, its chips modelled in tiers for a
single-tasking program that drives them.

- **The boundary.** One table names every register of the I/O space and the
  other places a program reaches the hardware — the processor vectors and
  physically mapped RAM — by the tier that models it or by none. The chips
  answer by it, a refusal is told by it, and a test walks the whole space
  against it.
- **Tier 1.** VIDC1's sixteen palette registers, its border and its three
  cursor colours, and MEMC's `Vinit`, `Vstart`, `Vend` and `Cinit`, on the
  frame clock, latched at each frame whether or not the processor takes the
  interrupt: a change shows from the next frame, and a colour, `Vstart` or
  `Vend` changed twice in a frame is refused as a raster effect.
- **The display.** The picture MEMC's video DMA reads, from physical memory,
  in VIDC1's colours at four bits a channel; the cursor from `Cinit` or the
  drivers' shape. A line is damaged where it is stored into, and at every
  asking where it shows memory past screen memory, which is not watched.
- **Outside machine mode,** the chips' absence stops a privileged access
  where the session's layout lays nothing out, so the front end can offer
  machine mode; what the layout lays out is memory, and aborts as memory.

`no_std`, with no `unsafe`.

## Stability

`experimental`: built item by item with `plans/RISCOS-EMULATOR.md`.
