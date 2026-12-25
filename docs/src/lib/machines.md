# `tairix-machines`

The machine library the emulators keep, `PCEmulator.app`, `OpenMicro.app`
and, for its debugger, `TAIRiXBridge.app`: the record of every machine, each
machine's last screen and snapshot, the library window of machine cards, how
a machine stands, the suspends that hold a window open until they are kept,
the new-machine assistant, a card's menu, and the debugger and its window.
An application implements `record::Kept` for its own machine and gives its
models, its blob names and its bounds; everything else is this crate's, so
the two emulators keep their machines alike, and a debugger implements
`debugger::Machine` for its machine.

The model is host-tested and `no_std`. The `rt` feature adds the runtime
halves a freestanding application links: `store`, over the application's own
store, and `paint` and `window`, over the window channel.

| Item | What it is |
|---|---|
| `record::Kept` | An application's machine as the library keeps it: its number and name, its own fields' encoding, and the blobs it owns beside its state. |
| `record::Library` | The machines: numbers minted once and never reused, a fresh name for a new machine or a copy, at most `Kept::MAX_MACHINES`. |
| `record::Record`, `Loaded`, `Found` | The record written to `library-a` and `library-b` in turn, each closed by a CRC and a generation; the newer whole copy is read, so no write can leave the library torn, and when neither reads it reads as empty and sweeps nothing. |
| `record::Writes`, `Landed` | One record write at a time: a change made while one is under way is written once it lands, and a deleted machine's blobs go only once a record without it is kept. |
| `state` | A machine's state blob: its last screen, compressed, and its snapshot while it is suspended, each checked on its own and bounded by the application's largest frame and snapshot (`Bounds`). |
| `title` | A machine window's title held to the title bound (`fitted`), cut at a character and ended with an ellipsis; the title while the machine holds the pointer, its hint after the name (`held_title`, `HELD_HINT`); and its debugger window's, the name shortened so *— Debugger* fits after it (`debugger_title`). |
| `view::ViewRefusal` | What keeps a machine's window from having its picture scaled by the desktop, as a view: the size a view was refused at, not asked for again until the window has another, and whether the user has been told the window goes without one. |
| `standing::Standing` | Off, running, being kept as it suspends, or suspended: what may be started, copied, deleted or refitted. |
| `keeping::Suspends` | The machines suspended whose state is not yet kept, each holding its window open until it is, so closing a window never loses a machine. |
| `shelf::Shelf` | The library window's model: a card of each machine's last screen and name, the commands *New*, *Start*, *Settings*, *Duplicate* and *Delete* above them, the band beneath saying what the chosen machine is; double-click and Return start, Delete deletes, the arrows choose, a secondary press asks for the card's menu. One layout serves the paint and the hit test. |
| `shelf::LibraryLook` | The library window's title and the size it opens at. |
| `shelf::Pictures` | Each machine's last screen drawn once at the cards' size. |
| `assistant::Assistant` | The *New Machine* dialog over an application's models: a model, a name, and the further choices a machine of that model is made with, a row each. |
| `menu::card_menu`, `card_command` | A card's menu — Start (Resume, Show Window), Settings, Duplicate, Delete — and, while the machine runs, its own rows. |
| `menu::bar_rows`, `LIBRARY_ROW`, `BAR_CLICK` | The icon-bar menu's own row, *Machine Library*, between the information row and *Quit*, and the slot's click that opens the library. |
| `menu::Followed` | A menu kept up, restated only when what it shows changes. |
| `menu::Effect` | The tube's effects a machine window's *Display* submenu turns on and off. |
| `input` | Input held past a worker's credit, which TAIRiX Bridge's session holds its input in too: `INPUT_WINDOW`; an `InputQueue` of at most `QUEUE_MOST` of an application's own events (`Queued`), motion run together; a press taken only below the `RELEASES_KEPT` places a release may take and, refused, dropped with its release (`Dropped`); a release of every key that makes room in a full queue. |
| `debugger::Debugger` | One emulator's debugger window, the same for every emulator: Continue, Break, Step, Step Over, Step Out and *Add Breakpoint…*, the status line and a notice in it until the next key or press, the address fields over the listing and memory, the panes laid out once for each size and look (`Shape`; the lower panes keep a few lines each, the registers giving up their own in a short window), F5, F9, F10, F11 and Shift+F11, the wheel — a turn short of a line carried while it stays over a pane, a turn past the lines shown carried on through the listings read after it until nothing further can be read, and turns made while a look is out adding up rather than lost — and the breakpoint list scrolled within its entries, a long entry cut short of its remove mark, which is pressed where it is drawn; a press below the last line drawn toggles nothing. It asks what the panes show one look at a time, the latest winning (`Ask`), keeps the listing's lines in the address their look read, moves the listing and memory with the wheel only while stopped and memory to a typed address whenever, and undoes what its machine refuses and says why, a refused Break among them — a breakpoint taken back or put back, a refused look reading again from what is shown. Only a change made repaints: the breakpoints and the status naming them when one is held or let go, the registers on an answer only where it brings them anything (`Read`). It paints once a frame, each part the damage meets painted whole once over its own ground, so no rounded edge blends over itself (`paint`). |
| `debugger::Machine` | What an emulator's machine is to its debugger: its addresses, listing lines, breakpoints, registers and looks, how an address is read and written, the breakpoint its dialog's fields name, the stack pane's rows, and the registers and other lower panes only it can write (`Pane`, `Span`). |
| `debugger::adding::Adding` | The dialog a breakpoint is added through over an emulator's `Kind`s: the kind, then where and what narrows it, a field kept as typed where another kind keeps its label, Enter adding; answered as `Asked` for the emulator to read and refused under its fields until they are edited (`refuse`). |
| `store` (`rt`) | The library read, swept and drawn (`load`), a record or a state kept, a machine's blobs removed or copied, and a resume's snapshot read (`resumable`), all over the application's own store and off the loop. |
| `paint` (`rt`) | A window's paint and what it owes the screen, which the library's windows, the debugger's and each emulator's machine window fold their turns through: `repaint`, once under each rect of the damage, so a shelf's cards meeting none are withheld; `repaint_once`, once under the damage's bounds, for a dialog, which lays its ground and composes all it holds under any clip; `owe_painted`, owing what a paint moved and nothing for a turn that moved nothing, so a quiet turn presents nothing. |
| `window` (`rt`) | `LibraryWindow` and `SheetWindow`, the library window and an owner-modal dialog over it (the assistant, or a debugger's `Adding`), each noting what an event changed and painted into a surface of its own once a turn as it presents (`paint`), never as an event is taken, a dialog redrawn whole when the desktop's look changes; `DebugWindow`, an emulator's debugger window titled after its machine, hosting its `Debugger` and the breakpoint dialog over it — the dialog's fields read through the `Machine` and refused in it, or added — what changed painted once a turn and what it asks handed to its owner as a `DebugEvent`; a dialog the desktop refuses, or whose present fails, let go and said in the status line while the debugger stays, the window's own create refused answered as a `Refusal` for its owner; frames the desktop released let go, nothing drawn until it asks for a redraw; `declare_bar` and `bar_ask`, the icon-bar presence; `delete_question`, the question a deletion asks first. |

## Bounds

An application's store holds at most `APPDATA_BLOB_MAX_COUNT` blobs: the
record's two copies, then a state blob per machine and the parts each machine
owns beside it, so an application's `MAX_MACHINES` must fit what
`record::store_holds` answers for its parts, and what it keeps of its own
besides. A name is at
most a window title's bound. A state blob is refused past the bounds its
application gives, before anything is decoded.

## Testing

Each module has its own tests; `tests/fuzz_library.rs` feeds the record and
state decoders hostile bytes under `cargo xtask fuzz`.
