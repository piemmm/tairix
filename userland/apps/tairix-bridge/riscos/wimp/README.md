# tairix-riscos-wimp

TAIRiX Bridge's Window Manager (`plans/RISCOS-EMULATOR.md` §9, RO39–RO40):
the `WindowManager` module as RISC OS 5.30 answers it, as a built-in module
over guest memory, with the Task Manager, the Filter Manager and the Desktop
beside it.

- **Tasks.** `Wimp_Initialise` at every version with its message list,
  `Wimp_CloseDown`, `Wimp_ReadSysInfo`, a task for each context. One task
  holds the processor at a time, from its poll's return to its next poll, as
  on RISC OS; a program initialising while another runs waits to be let in.
- **Polling.** `Wimp_Poll` and `Wimp_PollIdle` in the Wimp's order across
  tasks, as genuine RISC OS 5.30 was probed giving it, poll words at both
  priorities, null events in turn and paced to the frame for a task that did
  nothing; the filters `Wimp_RegisterFilter` sets.
- **Messages.** One queue in the order sent, broadcasts given to the tasks
  alive when they are given, recorded messages bounced or passed on at the
  front, message lists with `Wimp_AddMessages` and `Wimp_RemoveMessages`.
- **Memory.** `Wimp_SlotSize`, `*WimpSlot`, the next slot, and the area
  `Wimp_ClaimFreeMemory` lends.
- **The sprite pools.** The ROM pool of the module's own sprites, and the RAM
  pool `*IconSprites` and `Wimp_SpriteOp` merge sprite files into;
  `Wimp_BaseOfSprites`; `*Pointer`.
- **Windows.** Every window flag, opening, closing and deleting, the stack,
  extents and scroll offsets, nested windows and the window tree, each
  window's work area held in a surface the redraw loops draw into, and the
  filters they tell; what a task draws straight onto the screen between its
  redraws, taken into its windows.
- **The desktop's depth.** Each program sees the desktop in sixteen colours, in
  256 or at 32 bits a pixel, and one with more colours to show is shown more.
- **Icons**, drawn as genuine RISC OS 5.30 draws them on a deep desktop, each
  colour the nearest there is on a lesser one:
  every kind and border, the `S`, `R`, `F`, `D`, `A`, `K`, `L` and `P`
  validation commands, selected, shaded and their sprites highlighted
  through the Wimp's transfer function, the caret and the editing of
  writable icons, and the pointer's shape over them; `Wimp_ReadPixTrans`.
- **Templates, error boxes and the command window.**

The crate's tests replay the corpus RISC OS 5.30 was recorded answering, hold
the module to the facts its probes found and its pools to every kind of
session, run BASIC tasks side by side as the probes of genuine RISC OS ran
them, and fuzz every SWI and its three commands over sprite files whole,
salted and noise; `docs/src/desktop/tairix-bridge.md` describes it.

`no_std`, with no `unsafe`.

## Stability

Tier: `experimental`.
