# tairix-machines

The machine library the emulators share (`plans/BEEB.md` §6): `record` (every
machine's record, written to `library-a` and `library-b` in turn, numbers
minted once, names kept apart, the orphan sweep), `state` (a machine's last
screen and snapshot, each checked on its own, bounded by the application's
largest frame and snapshot), `shelf` (the library window's model), `standing`,
`keeping` (the suspends whose windows stay open until kept), `assistant` (the
new-machine dialog over an application's models), `menu` (a card's menu,
the icon-bar row and a menu kept up), `input` (input held past a worker's
credit, with places kept for releases), `title` (a machine window's title
held to the title bound, and the hint a window holding the pointer carries),
`view` (what keeps a machine's window from the view it asks of the desktop)
and `debugger` (one debugger window for every emulator over its
`Machine` — the controls, fields, panes and keys, the breakpoint list and
what a refusal undoes, one look out at a time with turns of the wheel adding
up — and the dialog a breakpoint is added through, over an emulator's
kinds).
An application implements
`record::Kept` for its own machine and gives its models and bounds.

The `rt` feature adds the freestanding halves: `store` (the library and each
machine's state read and written over the application's own store), `paint`
(a window's paint, owing the screen what it moved and nothing for a turn that
moved nothing) and `window` (the library window and its dialogs, and an
emulator's debugger window and the dialog it adds a breakpoint through, over
the window channel, and the icon-bar presence).

Stability: `experimental`. Consumers: `PCEmulator.app`, `OpenMicro.app`, and TAIRiX
Bridge's session (`input`) and front end (`debugger`, `view`, `window`).
Documentation: `docs/src/lib/machines.md`.
