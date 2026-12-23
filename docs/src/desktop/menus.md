# Menus

Every menu on a TAIRiX desktop is the desktop's. There is one chain per seat,
one renderer, and one place a submenu's rules live. An application describes
its menu and receives one answer, told along the way of any row the user chose
with the menu kept up; it never draws a plate pixel, never learns where the
pointer is inside one, and cannot hold one open.

## What a menu is

A menu is a **chain of session-owned plates**.

- A **plate** is one column of rows under a **title band**: a centred title and
  nothing else — no window commands, no resize edge. The band is the plate's
  drag handle, and it reads as a *heading* over the rows: it shades its own
  strip one step off the plate ground and sets its title **bold**, so a plate
  is a titled block rather than a column of rows with an odd centred one on
  top. The heading rung carries its hierarchy on weight at the *interface
  size* — the same size as the rows it caps — because a band set smaller than
  its own rows reads as a caption instead. The band measures its title box in
  that same bold face: a variable face advances wider at a heavier weight, so a
  box measured in the lighter titling face elides a title the band had room for
  (a plate titled "System" read "Syst…"). A plate is also **at least as wide as
  its own title**, not merely as its widest row — it is chrome the desktop
  sizes to its content, so a title it has the freedom to show is never
  truncated to fit rows that happen to be shorter.
- A **chain** is a root plate and the descendants open beneath it. A child is
  placed edge-adjacent to its parent with its body level with the row that
  opened it — a submenu's first row beside that row, its title band above —
  flipped to the parent's other side when the screen edge leaves no room, and
  slid to stay on screen.
- A **child** is a **submenu** — more rows from the same model — or one of the
  two surfaces the session draws itself: the **information panel** and the
  **quick-entry field**. All three hang where a submenu's plate would.
- A row that has a child **may still be chooseable**. Clicking it answers its
  id; arriving on it opens its child. Carrying a command and opening a child
  are independent, so one row can offer both the direct action and the longer
  way round to it.
- The chain is the **seat's singleton**. Opening a menu closes whatever was up
  and answers its requester `Dismissed`.

## Titles

A plate's title is derived, never a new field on the wire:

- a submenu's title is its parent row's label;
- the icon-bar menu's root title is the application's title from its **signed**
  manifest (`AppInfoHeader::bundle_title` — the human-readable name, not the
  command word), so a menu cannot be titled as an application it is not;
- a per-window menu's root title is the application's, bounded and sanitised
  exactly as its row labels are.

A plate is **one** ground: the chain lays it once for the band and the rows
together (`paint_titled_surface_plate`), and the rows are painted into it
(`Menu::render_rows`) rather than laying a second plate of their own, which
would rim the plate twice and notch its ground where the rows' own corners
rounded. The band's ground is part of that one plate, in `Palette::title_band`
— the same role a window's furniture bar takes — rounded by the plate's own top
corners, so the band draws only its title. A row's highlight, rail and focus
ring at the plate's first or last row follow the plate's corners too, so
nothing a plate draws reaches past its silhouette: the compositor takes each
surface of the chain as already rounded (`Corners::Painted`) and never cuts its
arc a second time, and every one of them casts a shadow. A menu drawn on its own
still lays its plate and its rows in the one call.

## A plate is floating chrome

A plate is the desktop's own chrome, like the taskbar and the popups it opens,
so it is drawn on the *floating* theme: its `surface_raised` ground takes the
palette's `chrome_alpha` (four fifths) and the compositor frosts what is behind
it by `chrome_backdrop_blur`. Opacity and blur are one decision, not two — blur
behind an opaque surface is per-frame work nothing shows through, and
translucency without it leaves sharp detail competing with the rows on top — so
a plate takes both, from the shared theme values every other floating surface
takes. Rows read as *part* of the plate and take the same alpha, which is what
keeps a resting row exactly its ground.

The floating form is derived **once** per desktop
(`DesktopSession::floating_theme`) and handed to every surface that grounds
itself in it, so a runtime theme switch cannot leave one behind, and a plate's
pixels and the row rectangles it is hit-tested against cannot come from two
themes. Grounding a theme floating flips nothing but the ground, so no
rectangle moves.

The band is `lib/controls`' `TitleBar` seating no commands
(`TitleBarCommands::Empty`), never a second title-bar control. Two properties
follow from that emptiness rather than from knobs of their own: with no command
clusters the drag span is the whole band, and with no leading cluster to
justify against the title centres. The heading treatment follows from the same
emptiness rather than from a field of its own, so a window's bar reading as a
heading — or a plate's band not — is unrepresentable.

## Placement

One rule places every plate and everything that hangs where one would:
`tairix_controls::plate_rect`. It takes the plate's size, an **anchor region**,
a preferred side, a clearance, and the viewport. The plate is bounded to the
viewport, opens on the preferred side, flips to the opposite one when that side
has no room (and the roomier one wins when neither does), then slides along the
cross axis and clamps.

A zero-extent anchor is the point case, so a context menu at a press point and
a slot-anchored icon-bar menu resolve through the same arithmetic. A clearance
of zero is the edge-adjacency a chain needs: travelling from a parent row into
its own child crosses only the parent's rim.

## Opening on arrival, and crossings aimed at a child

A submenu opens when the pointer **arrives on** its parent row — no click and
no hover delay. An open child closes only when the pointer has chosen a
different row of the same parent plate:

- a point on the plate but on no row — the rim, a group break, the strip under
  the band — chooses nothing, so crossing the parent's edge keeps the child
  open and the parent row highlighted;
- a step onto a sibling row that heads into the child waits, so a diagonal
  path to the child's lower rows may cross the row beneath the parent row.
  The heading is measured from an apex — where the pointer last stood on the
  open row, or where it was when the child opened — that stays put while the
  path crosses the siblings, so a slow or stepped path is judged by where it
  is going rather than by its last step: the step waits while it lies in the
  triangle from the apex to the child's near edge, or is still within a few
  pixels of the apex (`AIM_SLACK`). Reaching the child ends the wait and
  turning away chooses the sibling at once;
- a move onto the plate's band, or onto no row, ends a wait without choosing;
- a wait still standing 300 ms (`SUBMENU_SETTLE_NS`) after its last sample
  chooses the row under the pointer. It is a deadline in the session's park,
  resolved by `MenuChain::tick` on whatever wake finds it due, never a poll.

A disabled row opens nothing and closes nothing. The pointer resting on one
while a sibling's child is open borrows the open row's highlight, so the
disabled row's Authority Mark can be read; the open row takes it back once the
pointer is anywhere else.

## Why a row cannot be chosen is a tip, not a caption

A row that cannot be chosen states *why* — but never on the row. The
explanation is the seat's own tooltip
([the controls' tooltip section](./widgets.md)), declared over the row's screen
rectangle as the chain presents and shown after the usual dwell.

It was drawn beside the label once, and that made every plate as wide as its
longest excuse: a file manager's context menu on a directory carried "only a
file opens with an application", so the plate was sized to that sentence
rather than to its commands. The row control therefore has no way to carry
help text at all — `MenuItem` has no reason field and measures none — and the
text lives on `ChainRow::explained`, which nothing draws.

`AppMenuItem::reason` still crosses the wire, unchanged, and a submenu row
(`AppMenuRow::Submenu`) carries one too, so a submenu that cannot open says why
as a chooseable row does: an application cannot declare a tooltip region on a
plate the desktop owns, so the desktop takes the declared reason as the tip's
content. The chain answers the row under the
pointer through `MenuChain::hovered_tip`, and it answers for the **deepest**
plate only — an ancestor keeps its highlight to show the path travelled, not
to say where the pointer is.

## The information panel

The first child of a chain that is not a plate of rows. It hangs where a submenu's
plate would and lives and dies with the chain: it closes when the pointer
settles on another row of its parent, when the chain dismisses, or when the
chain's owner dies. A press on it is claimed and acts on nothing — it states
facts and offers no command, so its row names no id and choosing it answers
nothing.

It is **session-drawn from the signed manifest**: the application declares only
that the row exists and supplies none of the panel's text, so it cannot state an
identity that is not its own inside desktop chrome. A process with nothing
attesting an identity gets no information row rather than a fabricated panel.

There is deliberately no *application*-drawn child. One was built and deleted
for want of a client: a presentation surface cannot conclude a gesture (below),
and a chain the desktop opened for itself — the icon bar's, the backdrop's — has
no application to ask in the first place.

## The quick-entry field

The second, and the one that takes an answer rather than stating one: a single
line of session-drawn text field under the plate band, pre-filled with text the
declaring row supplied. It is how a menu asks for a short answer — a new name —
without the application drawing anything or seeing a keystroke.

It opens with the part of its text the row declared selected — the file
manager selects a name's stem, so typing replaces the name and keeps its
ending. While it is up it **owns the keyboard**. Every key is text, so a name
containing `h` is typed rather than moving a highlight; Shift extends the
selection and cut, copy and paste go through the desktop's clipboard, as in any
field; its own `Escape` closes the field before the chain's would dismiss the
chain; and `Enter` **commits**,
ending the chain and answering with the *field's own id*, which is not the
row's. That distinction is what lets one row mean two things: the file
manager's Rename row opens the in-place editor when clicked and commits a typed
name when its field is used, and the two answers are told apart by id rather
than by the application guessing which the user did. A row whose whole purpose
is its field says so (`AppMenuEntry::opened_by_choosing`): choosing it opens the
field rather than answering, as the file manager's *Title* row on a disk image
does.

The committed text does not ride in the answer — an event is one fixed frame
and a name is far wider — so the desktop holds it for the window that owns the
gesture and hands it over once, when that application asks. It is owner-bound,
taken once, and cleared by that window's next menu, so a commit nobody
collected can never answer a later gesture.

A commit on an application's icon-bar menu, which no window owns, is held for
the application and the row instead (`WindowServer::record_app_bar_text`),
announced with `WindowEvent::AppBarEntered` and taken once with
`WindowRequest::TakeAppBarText`: a row holds one text with the revision of the
declaration whose menu committed it, answered only to a take naming that
revision, replaced by its next commit and dropped when the application exits.

Its band titles the surface and does not drag it: a plate is placed by the
user, a child of a row is placed by the chain against the row it hangs off.
And the field **cannot be masked** — the model has no way to say so — so a menu
row is structurally incapable of being a password prompt.

## Every row states its function

Every chooseable row and every submenu row names what it does from one closed
vocabulary, `AppMenuSymbol` (`lib/abi/src/window_ipc/symbol.rs`), and the
desktop chooses the picture drawn to the left of its label
(`tairix_icon::menu_symbol_icon`). An application names a function, never a
picture, so Delete looks the same in every menu and a redrawn picture lands in
every menu at once. The symbol is mandatory — `AppMenuItem::new` and
`AppMenuRow::Submenu` take one, as do the desktop's own `ChainRow`s — and costs
two bytes of the row record, none of the text block; a decoder refuses an item
or submenu whose symbol is zero or unknown, and any other row whose symbol is
not zero.

The one exception is a hosted environment's rows: a RISC OS application's menu
says nothing of what its rows do, so its host cannot state it. An item built
with `AppMenuItem::unstated` carries no symbol and draws no picture, and the
desktop admits a menu holding one — or a row whose child is given as it is
reached — only from an application whose signed manifest declares it hosts a
foreign desktop ([A hosted environment's chain](#a-hosted-environments-chain)).

The picture is chrome: a monochrome glyph drawn in the row's foreground, dark on
a light theme and light on a dark one. A **destructive** row's picture is the
theme's danger hue — on the solid danger highlight it takes the highlight's own
foreground, and a disabled row's is muted — while its label keeps the plate's
foreground and its danger rail stays. A plate holding a ticked or bulleted row
keeps a gutter for the mark before the picture column, so a toggle or a choice
still shows its function and every label on the plate lines up; a plate with no
mark reserves none. The tick is drawn on whole pixels as the submenu chevron
is, and the bullet is a disc half the column across. A glyph is fitted to the
pixel grid of the side it is drawn at — its strokes whole pixels wide, its
edges on pixel boundaries or centres — so it is as crisp as the label beside it
([lib/icon](../lib/icon.md)). It is rasterised once per chain
(`ChainModel::resolve_glyphs`, at the side every plate draws it at, which a
change of scale or theme ends the chain over), so a highlight move tints two
retained masks and a submenu reopened rasterises nothing.

## A row may carry its own icon

A row may name the application bundle its icon comes from, and the desktop
resolves the picture through the one artwork cache every other slot draws
through — the same request a taskbar slot makes, so a candidate row and that
application's slot show the same picture. The artwork layer reads the bundle's
own *signed* manifest and draws only the icon that manifest declares, so a row
naming something that is not a bundle resolves to nothing and falls back to its
built-in glyph, then to its symbol's picture. A row may instead name a class
picture by its asset id, or a RISC OS application folder, whose sprite the
desktop finds as RISC OS's Filer does (`IconRequest::riscos_application`) —
one of the three, never two, which the row's flags say. Resolution happens
before the paint; the paint itself reads nothing. A row that cannot act draws
its icon grey and faded as its label is, so a full-colour picture never
invites a choice the row refuses.

## The grab

While a chain is up the seat's pointer and keyboard route to it:

- the grab starts **at the event that opens the chain** — the press itself for
  the desktop's own menus, the served request for an application's — so an
  event already queued behind it (a busy desktop drains several at once) goes
  to the chain, drawn or not, never to what its plates cover;
- nothing behind the chain is told of the pointer: the shell gives it up as the
  chain is first drawn (`DesktopShell::yield_pointer`), so what the pointer's
  rest had opened — a readout, the window picker, an application's tooltip —
  goes with no event to follow, and nothing lights under the menu until it has
  gone and the pointer next moves;
- a press **inside** the chain acts there;
- a press **outside** dismisses the chain and is **consumed** — a dismissal
  never doubles as a click on whatever was behind the menu;
- **Escape** closes the deepest open child; with only the root open it
  dismisses the chain, so repeated Escape always gets the user out;
- **traversal** is the service's: Up/Down within a plate, Home/End to its ends,
  Right into the highlighted row's child, Left back out, Enter/Space to
  activate;
- a **mode change** under the gesture — the seat's output resized, the UI scale
  or theme switched — dismisses the chain rather than re-placing it. A plate
  the user has dragged has a position that is theirs, and no rule can carry it
  onto a different screen.

## Choosing with the menu kept up

A **secondary click** on a row whose work is done where the menu is — a switch,
one of a group's alternatives, a command such as *Undo* or *Zoom In* that opens
nothing — chooses it and keeps the chain up. The row is drawn in the accent for
a moment (`MENU_ACKNOWLEDGE_NS`, 160 ms) so the choice is seen to have been
taken, and the chain then shows what the choice changed. A primary click on the
same row still chooses it and closes the chain.

Where the chain cannot sensibly stay up the secondary click does what the
primary one does: a row that opens a window, a picker, an alert or a field,
that closes or quits, or that ends or destroys what the menu acts on (*Delete*,
*Remove Layer*, *Force Quit*) closes the chain as it is chosen. A row with no
command of its own, a submenu's parent, opens its child.

Whether a row stays up is the row's to say, never the gesture's:

- on the wire, `AppMenuItem::repeatable`; the decode refuses the flag on any
  row that is not a chooseable item, and on a row whose choice is its
  quick-entry field;
- through `tairix_window::menu::MenuBuilder`, every `mark` and `radio` row, any
  row built with `repeating`, and a `command`, `command_mark` or
  `command_radio` row whose command says so through
  `MenuCommand::acts_in_place` — the editors classify their whole command set
  once, beside the enum, so even a switch that opens a window (Paint's *Float
  palette*) closes the chain;
- in the desktop's own models, `ChainRow::repeatable`.

A kept choice is **not an answer**. The application is told with
`WindowEvent::MenuChosen` naming the open and the row, does what the row says,
and restates whatever the choice changed with `WindowRequest::RestateMenu`. The
open's one `MenuClosed` is still owed. A restate keeps the chain where it is:
each plate whose opener the new rows still have keeps its place, its open row
and its highlight, each on the row it stood on — the row naming the same id, or
for a row naming none, the one of its label opening the same kind of child — so
a row put above them moves nothing the user is on. A plate the user dragged is
measured for its new rows where they put it, kept on the screen, and a drag
under way carries on. A plate whose opener has gone closes with everything
beneath it, and rows identical to those shown cost nothing to show again.

**Every answer names the rows it was chosen from.** A restate carries the
application's own number for its rows, which the session hands back as the
`revision` of every `MenuChosen` and `MenuClosed` chosen from them; the open's
own rows answer with `MENU_OPEN_REVISION`. A row chosen in the instant before a
restate landed is so read against the rows the user saw. A menu each of whose
row ids means one thing in every statement restates under `MENU_OPEN_REVISION`
and reads any answer alike. A menu whose ids are places in a list that can move
— the network map's node menu, the music player's output devices — numbers its
statements through `tairix_window::menu::MenuStatements`, which keeps the one
before the rows shown for a row chosen as their restate crossed it, and refuses
a row chosen from any older statement rather than act on whatever now stands
at that place.

The desktop's own menus keep themselves current the same way, in process: the
backdrop's sort and arrangement rows, the capture bar's options, a program's
favourites rows in the launcher, and an application's declared icon-bar menu,
which is restated when the application re-declares its bar.

## Dragging

A press on any plate's band moves **that plate and its descendants**; ancestors
stay put. Dragging pins the plate — its placement stops being derived from the
anchor — and its children re-place relative to their parent row as usual.

A dragged chain is still the seat's one chain, still holds the grab, and still
closes on an outside press. Nothing an application sends can pin a menu open;
the only thing that moves a plate is the user's own drag.

## What a repaint costs

A plate is **retained chrome**, not a picture re-rendered per pointer sample.
Each surface of the chain — every plate and the information panel — owns a
compositor window whose pixels persist between presents, and the chain records
what of each still has to be painted: all of it for a surface that is new or
whose rows were rebuilt at a depth another plate held, and otherwise the
rectangles its own controls reported changing.

Moving the highlight therefore costs the row the mark left and the row it
arrived on, in that plate's own pixels, and nothing else: the parent plate, the
open submenu, and the information panel beside it are not touched at all, and a
pointer travelling *within* one row reports nothing and presents nothing.
Dragging a plate costs a move rather than a repaint, since the same pixels are
simply somewhere else. On a frosted, translucent surface that is the whole
difference between re-blending two rows and re-blending all of a plate against
what it stands over, once per sample that crosses a row boundary.

The session paints those rectangles into the buffer the window already holds
(`Compositor::repaint_window`), clipping the surface to each and running the
**one** paint — `MenuChain::render_surface` — under the clip. There is no
second "paint just this row" recipe to disagree with the first: only the writes
are withheld, so a partial repaint lands exactly the pixels a whole one would.
That holds because the paint begins by clearing what it is about to lay: a
plate's ground is translucent and its corners anti-aliased, so an arc pixel's
laid colour mixes with what is under it, and a corner would otherwise keep a
tint of the highlight that last passed over it.

A surface the heap refuses keeps what it owed and is painted on the next pass,
so a refusal can never leave stale pixels reported as current — and a chain the
session cannot give a surface at all is refused `NoResources` rather than left
half on the screen.

## The model, and what an application may say

The service renders one model. The wire model an application sends
(`AppMenu`, `lib/abi/src/window_ipc.rs`) decodes **into** it and is a **bounded
subset** — bounded structurally, not by a check.

The desktop's own rows may state that *the system* lacks the authority for a
command, and draw the Authority Mark that says so. The wire model has no field
for an authority state, so a decoded application row always carries the default
one: an application cannot paint the system's refusal on its own row, because
there is nothing for it to send. Rows an application legitimately marks — a
tick for an independent setting, a bullet for the chosen member of a group —
cross the wire as they always did.

A declared separator becomes the next row's group break rather than a row of
its own, so a separator inside a submenu draws the divider it draws on the root
plate and no index the chain reports names a rule. A group break costs its rule
and half a control gap either side; a row is the text-plate height, never
shorter than the minimum target.

A **submenu is a relationship, not a row kind**: any chooseable row that other
rows name as their parent draws the chevron and opens their plate, while still
answering its own id when it is clicked. The separate submenu row kind is what
a parent with no command of its own uses. The shared row control does not
guess at this — it reports every click as an activation, and the model, which
alone knows which rows carry a command, decides whether that is an answer or a
child. The keyboard keeps the two apart by gesture: `Enter` activates, `Right`
walks in.

## What a menu is not

A menu is a column of **commands** the desktop draws in full, and a plate does
not scroll. So a surface over a data set whose size is a property of the
*machine* — everything a user has installed — is not a menu, however menu-like
it looks, because no bound on a plate's rows can promise to hold it.

That bites on the **whole** of such a set, not on a useful part of it. The
file manager's "Open With…" is the worked example: the applications that claim
a file's type are as many as the user installed, so the complete list is a
scrolling chooser in its own window — but the *few* most specific claims fit a
plate easily, so the row carries them as a submenu and its own click opens the
chooser. One row, both answers.

A native application's rows all exist **before it opens**, because its model
crosses the wire complete in the one request; only a hosted environment's row
is given its child as the pointer reaches it, because the guest itself builds
it then. A native submenu therefore cannot be filled in lazily, and gathering
candidates is filesystem work over the program stores.
That does not make the submenu impossible; it decides *where the work goes*.
The file manager keeps that scan warm on the worker it already has, so opening
the menu reads an answer that has already landed and performs no I/O at all.
Before the first scan lands the row simply carries no chevron. What a menu must
never do is make the user wait for a disk to draw a plate.

A **presentation surface still cannot conclude the gesture**. A row of the
chain ends it, or its owner does with `EndMenu` once its own program has closed
the menu; a list drawn inside a child surface would leave the chain standing
after the user had chosen. A submenu is not that surface — its rows are rows of
the chain, so choosing one ends the chain exactly as any other row does.

The scroll alone settles the desktop's own launcher. The program library is a
searchable, scrolled surface of pages over as many programs as a user has
installed, so it is not a menu and keeps its own surface. A plate now *does*
take text (the quick-entry field above), but a field is one line the desktop
commits, not a live filter over rows that were fixed when the menu opened — so
that is not what rescues the launcher either. The genuine menu *inside* it —
the context menu on one of its programs — is the desktop's chain like every
other (`plans/NEW-MENUS.md` §6, decision 3).

## A hosted environment's chain

An application hosting a foreign desktop — TAIRiX Bridge, for RISC OS
(`plans/RISCOS-EMULATOR.md` RO35, RO41) — shows that desktop's menus as the
desktop's chains, with four things a native menu never needs:

- **A chain hung from a hosted slot.** `OpenMenu` with `MenuAnchor::Slot`
  hangs the root where the bar places the slot's menu, and the chain belongs to
  the slot (`MenuOwner::Slot`): its answers are the application's, delivered
  where the slot's presses are. Its last row is the slot's *Info* panel: the
  host's attested manifest, naming the guest as hosted, so a guest's menu never
  passes for an application of its own.
- **A child given on demand.** A row built `giving_its_child` draws its chevron
  and, as the pointer reaches it, asks its owner for its child with
  `MenuChildWanted`; the owner answers `GiveMenuChild` with a plate of rows or
  one of its own top-level windows, and `MenuChildLeft` says the child is shown
  no longer. A gift is taken only while its row still wants it — a late one is
  refused `NotFound` — a gift to a row whose child is shown replaces it in
  place, and given plates grow a chain to eight at most. A restate keeps the
  gifts whose rows still give a child.
- **The owner's own window as a child.** A window given as a row's child — a
  RISC OS Save or Info box — is placed where a plate would hang and raised and
  focused there; the pointer and keys over it are the window's, a press held
  there until it comes up wherever it is dragged, Escape lets it go, and it is
  out of sight once its row's child is let go. The menu holds the seat, so a
  desktop drag cannot start from that press: `BeginDrag` answers `SeatBusy`.
- **The owner's end.** `EndMenu` ends a chain whose environment closed its menu
  itself; its one `MenuClosed` follows as `Dismissed`. Any owner may end its
  own chain; the rest are a host's alone.

## The desktop's own menus

The desktop's own surfaces are clients of the service exactly as an application
is; the only difference is that their model is built in process rather than
decoded from the wire, and that difference is what lets their rows say things an
application structurally cannot — the Authority Mark that says *the system*
refused a command. Both open through one call (`menu::open_desktop_menu`), which
refuses while the lock screen or a system-modal prompt holds the seat
(`seat_modal`), so a menu never takes the grab from one whichever direction it
arrives from. The trusted picker holds only the window that asked for its pick:
a desktop menu opens over it, takes the keyboard while it is up and leaves it
with the picker as it closes, where an application's open is refused while the
picker has the keyboard (`seat_held`).

- **The backdrop menu** — a secondary press on the pinboard hands
  `pinboard::model`'s rows to the chain. See
  [the pinboard](./pinboard.md#the-backdrop-menu).
- **The icon bar's four menus** — an application slot's declared menu, a
  launcher program's context menu, the system quick actions, and the clock. A
  secondary press answers `TaskbarResponse::OpenMenu`, carrying which menu it
  is, its rows, and where the plate hangs; the bar holds no menu state at all,
  because while a chain is up the grab means no event reaches it. See
  [the taskbar](./taskbar.md#the-bars-menus).

Both are answered in process rather than by a `MenuClosed`, and the address an
answer goes to is the chain's owner: `Window` for an application's, `Backdrop`,
or `Bar` carrying which of the bar's menus it was. A chosen row of a bar chain
is read back by the bar itself, over the same table the plate was built from,
into the very typed response a click on the bar produces — so a *Log Out* row
and a *Log Out* click are honoured in one place. The one exception that is not
an exception: a chosen row of an application's **declared** menu is relayed to
that application as `WindowEvent::AppBarMenu { item, revision }`, because the
row is the application's and the desktop never interprets one. The revision is
the application's own number for the declaration the plate was built from
(`AppBar::revision`), carried in the chain's `MenuSubject::App`, so a row
chosen after a re-declaration is resolved against the menu the user saw.

## The applications that are clients

- **The terminal** (`userland/apps/terminal`) — a secondary press on its client
  opens its window menu; `menu.rs` is the row model alone.
- **The file manager** (`userland/apps/files`) — a secondary press on a listing
  opens its context menu, declared by `lib/browse::chrome::context_menu` over
  the same `ContextMenuModel` the trusted picker composes, so the two cannot
  diverge. The verbs that act on the selection sit on a submenu named for it
  (`File ‘notes.txt’`, or `Selection`), three plates deep under *Open With…*.
  An inapplicable command is declared *disabled with its reason* rather than
  left out, so the menu's shape does not move with the selection; the reason
  is shown as a tip on dwell, never drawn on the row.
  See [the file manager](./apps.md).
- **The Switchboard** (`userland/gui/switchboard`) — a secondary press on a
  Tasks row, or Enter on the row the keyboard is on, opens that task's menu,
  titled with the task's name and declared by `task_menu.rs`. A command the
  task cannot take is disabled with its reason, which is also how a refusal
  for want of authority is told from one the task's state makes, since only
  the desktop may draw the Authority Mark. The chosen row acts on the task by
  identity and is checked again against the latest sample.
  See [the Switchboard](./switchboard.md#the-tasks-table).
- **TextEdit** (`userland/apps/textedit`) — it has no menu bar: a secondary
  press anywhere in a window opens its one menu, the clipboard rows over
  File, Edit, Find and View as submenus, three plates deep under View's
  choices. See [TextEdit](./textedit.md).
- **Paint** (`userland/apps/paint`) — the same shape: a secondary press
  anywhere opens its one menu, the clipboard and selection rows over File,
  Edit, Image, Layers, Colours, Adjust, Sprites, View and Tools as submenus,
  past a hundred rows in all. It is why a whole menu may hold four plates'
  worth of rows (`APP_MENU_MAX_TOTAL_ROWS`). Its Layers and Sprites menus
  carry entry fields — the layer or sprite to go to, a sprite's new name —
  answered as `MenuOutcome::Entered` and the text asked for with
  `ask_menu_text`, landing as `Answer::MenuText`.
  See [Paint](./paint.md).
- **Draw** (`userland/apps/draw`) — the same shape again: File, Page, Edit,
  Object, Path, Layer, View and Tools as submenus, each command's row drawn
  from the one statement of it the keyboard's chords are found in.
  See [Draw](./draw.md).

The editors build their menus with `tairix_window::menu::MenuBuilder`.

None keeps a menu shell, and none draws a menu pixel.

## Saying that a plate is on screen

Nothing on the window channel says a word about a plate's pixels: an application
learns that its open was *accepted*, never that anything was drawn, and the
desktop's own menus cross no channel at all. So the session announces it —
`MENU_SHOWN`, "menu chain on screen", once per open and only after a frame
carrying the chain reached the display, naming the owner it belongs to: an
application's window, or the desktop itself.

That record is the sibling of the per-window `WINDOW_SHOWN`, and for the same
reason: it is the only honest gate for anything outside the session that needs
to know a menu is visible — a user diagnosing a menu that never appeared, or the
QEMU vertical deciding when a plate is worth photographing and clicking. A chain
the session could not give a surface is refused rather than announced.

## Where it lives

- `userland/gui/session/src/menu.rs` — the chain: the model, the plates, the
  placement, the grab, traversal, dismissal, lifetime, and what of each surface
  is still owed a paint. It touches no compositor; the session presents what it
  lists and takes down what it no longer has.
- `userland/gui/session/src/shell.rs` — `present_menu_chain`, which reconciles
  the compositor against that list and repaints only what is owed.
- `lib/controls` — `ChainModel` (the one model every menu is built as, which
  the wire model decodes into), `Menu` and `MenuItem` for rows, `TitleBar` for
  bands, `plate_rect` and `PlatePlacement` for placement.
- `lib/abi/src/window_ipc.rs` — the wire model, the per-gesture open, and the
  one `MenuClosed` outcome.
- `lib/window` — the engine that keys an open to its attested owner and holds
  one unanswered open per window, so exactly one answer reaches it.

The staged design is `plans/NEW-MENUS.md`.
