# Desktop session glue

`userland/gui/session` (`tairix-desktop-session`) is the desktop's **session
glue** (`AGENTS.md` §10, `PLAN.md` Stage 7): the component that owns the shared
theme registry and the taskbar model, loads and merges the program-library
catalog the taskbar's popup lists, and applies or surfaces the taskbar's typed
responses — the work the bar itself deliberately cannot do.

## Why a separate component

The taskbar deliberately owns no theme registry, no filesystem reach, and no
spawn capability. Its buttons and its program-library popup only *report*
typed `TaskbarResponse`s — open the library, open the file manager, launch
this catalog entry, this task was activated. Acting on those belongs to the
session layer, which holds the shared `tairix_theme::ThemeRegistry`, reads
the catalog stores under its own kernel-attested identity, and (in the `Run`
binary) holds the window-manager and process capabilities.

It composes the other GUI crates and `lib/*` only — `tairix-taskbar`,
`tairix-proglib`, and the shared `tairix-theme` definition — which is the
permitted `userland/gui/*` edge (`AGENTS.md` §17.4). Nothing outside
`userland/gui/*` depends on it (§17.3), so a headless image omits it cleanly.

## The program library

The popup lists the **resolved** program library (`plans/NEW-TASKBAR.md` T5):
the machine-wide store (`/System/Settings/ProgramLibrary/library.conf`)
merged with the logged-in user's overlay
(`<home>/Settings/ProgramLibrary/library.conf`) through the one
`tairix_proglib::merge` (see [the program library](../lib/proglib.md)).
Reading those documents needs a filesystem capability, so it is the
session's job — the `library` module's `load_library` reads both stores
through the `SessionFileReader` seam, parses them with the one fail-closed
catalog engine, and merges them:

- an **absent** store is the ordinary fresh-installation state — an empty
  catalog, no complaint;
- an unreadable, oversized, non-UTF-8, or malformed store contributes an
  **empty catalog plus a ready-to-print warning line** — the desktop
  degrades to a calm empty library and says why on `stderr`, rather than
  guessing at a half-parsed store or dying over a settings file
  (`AGENTS.md` §2.24, §5.4).

The `Run` binary reads the library with the account's settings, **before the
desktop's first frame**, so a launcher opened however soon lists its programs, and
**re-reads the stores each time the popup opens**, so an edit made through `applib`
shows without restarting the session. The merged catalog is handed to the popup
with `Taskbar::set_library_catalog`, and an open popup shows it in the same
frame. A `LibraryLaunch { entry }` response is resolved back through
that same catalog — the entry's bundle names its `Run` binary — and spawned
asynchronously under the session's own identity, with a refusal reported
loudly and non-fatally (see *Launch bookkeeping*). What a program may ask of the
desktop is judged by its manifest, so one opened before the installed bundles are
known is started once they are (`Programs::open`).

All three things a program can ask for — to run, to run as an administrator,
and a desktop shortcut — resolve through the **one** lookup,
`library::catalogued`, so a program can never launch one bundle and link
another, and a catalog that changed under the click is refused once, in one
wording.

The walk of the installed stores (`library::load_installed`) reads each bundle's
signed manifest, so the launcher is handed every entry's facts — what it is for,
its version, who made it — with no read of its own
(`Taskbar::set_library_facts`); the search reads the purpose and the entry
menu's *Info* states it. It is far longer than the library's two documents, so the
two are read apart and neither waits for the other.

What runs reaches the launcher as bundle directories
(`DesktopShell::set_library_running`, built by `launcher::running_bundles`):
each one a slot on the strip is attested to, and each one a child the desktop
launched still runs from. The popup matches them against the catalog it holds,
so a catalog handed later still marks what already runs. The set is handed
only when the strip is re-resolved or a child is recorded or reaped — each of
those latches once — never recomputed on a wake that changed neither.

*Run as Administrator…* asks the console's broker to start the entry's own
`Run` binary (`launcher::elevated_launch`); the prompt names the program and
shows its picture, and says it *wants to run as an administrator*. What it names is
the manifest's, so the row is offered once the walk has read it.

### The launcher's memory

The account's favourites and how it uses each program (`plans/NEW-TASKBAR.md`
T22) are kept in the session's own **private** app-data scope, one
`library.<entry-id>` record per program in `lib/proglib`'s `personal`
grammar, never in the published scope every application can read.
`launcher::LauncherMemory` holds what the store last answered and the edits
not yet confirmed, and the launcher draws that record with every unconfirmed
edit replayed over it — so a favourite added shows at once.

- **Off the loop.** Reads and writes are jobs on the one worker every
  private-scope round trip of the session goes through (the sound choices'
  among them), because the app-data service stages per process and two
  writers would commit each other's keys. A write carries every edit made so
  far; edits made while one is in flight gather into the next, so a burst of
  launches costs one commit. The pinboard calls a pane makes hold at most
  `effects::MAX_HELD_CALLS` places on that worker, and its room is sized for
  them and the session's own round trips besides, so no caller can crowd the
  record's writes out; a write the worker cannot take is asked again with the
  next, never dropped.
- **Nothing is stored before the record is read.** Edits made before the
  first read are held, shown, and replayed onto the record once it arrives; a
  read that fails is tried again after a wait that doubles to its bound, and
  the loop wakes for it rather than polling. A stored value the record could
  not read is replaced by the next edit of its program.
- **What the store answers is what is kept.** A write's answer is the value
  the store then holds for each key — the machine policy's record included,
  where a removal uncovers one — and two sessions of one account editing one
  program keep whichever wrote last. A removal a machine-policy record would
  undo is written as the `none` tombstone. A refused write is stated on
  `stderr`, withdrawn from the service (`Settings::abandon`) so no later commit
  of the process publishes it, and its edits are dropped, so what is shown is
  what the next start restores.
- **Every launch counts.** Each launch the desktop makes of a catalogued
  program — from the launcher, a desktop shortcut, or a document's
  application — is recorded against the wall-clock second, for every entry
  naming its bundle. While the clock is unset a launch still adds to a program
  already recorded but starts no new record, since one dated by the epoch
  would decay to nothing once the clock is set. The session sees its last
  writes out before it exits, waiting at most a bounded moment and saying so
  on `stderr` when one is not kept.

### Desktop shortcuts

`CreateDesktopShortcut { entry }` — the entry menu's *Create Desktop Shortcut* row
(`plans/SYMLINKS.md` S5) — is a symbolic link the session creates in the
user's own `Desktop` folder under its own identity. The desktop owns the
naming, because it owns the folder: `Desktop::shortcut_to` takes the entry's
**display name** as the link name and its `BundlePath` as the target, spelled
from the root it names (`System:/Applications/chess.app`): the `Desktop` folder
is on the root volume, whose links may not cross into `/System`, so the kernel
answers such a target `CrossVolume` and the desktop resolves it itself.

- The target is the bundle **directory**, which is what makes the shortcut
  read as an application: `lib/browse` decides bundle-ness from the target's
  own leaf name, never from the link's.
- A display name is not automatically a file name — the library permits a `/`
  and a `:` in one — so it is validated through the one shared
  `tairix_path::validate_file_name`, and a refusal carries that rule's own
  reason.
- **A name already taken is the kernel's answer.** `fs_symlink` replaces
  nothing, so a collision is `AlreadyExists` at create time, reported as the
  refusal it is. Picking a free name instead would silently make a second,
  differently-named shortcut for a user who already has one, off a listing
  that may already be stale.
- The create runs target-first on the session's reader for the volume it
  reaches, like the new-folder create and a document opened from the desktop,
  so a slow or
  failing disk never stalls the compositing loop; its answer settles through
  the same `settle_desktop_create` tail the new-folder create uses, so both
  state a refusal identically and both show the fresh name the same way:
  through the folder's watch when its listing follows it, by re-listing
  otherwise. A desktop never dies over a shortcut it could not make
  (`AGENTS.md` §2.24).

## The icon bar

The bar's middle is one slot per *running application*
(`plans/NEW-TASKBAR.md`), and deciding which applications hold a slot — and
what each one's slot offers — is the session's job. The `apps` module's
`AppBarService` is that job.

An application here is one **kernel-attested process**, and two facts put one
on the bar, either alone being enough:

- it **declared** an icon-bar presence over the window channel
  (`WindowRequest::SetAppBar`, relayed to the service through the
  `AppBarBridge` seam the window host borrows). A declaration keeps the slot
  for the life of the process, windows or not — so *Quit* stays meaningful
  and "open a fresh window" stays reachable. Re-declaring replaces the
  previous declaration whole, which is how an application changes a row's
  enablement or its mark.
- it **owns a window**, which gives it a slot even with no declaration, so no
  window is ever unreachable. Such a slot has no menu, and its click is one
  the session answers by raising: it invents neither on an application's
  behalf.

Slots keep the order the session first saw each process in, so the strip never
reshuffles under the pointer. A process leaves the bar when it has neither a
declaration nor a window left — which, for a declaring application, is when
the window engine proved the process gone and withdrew its declaration.
`MAX_BAR_APPS` bounds the strip, so a process that declares from every fork it
makes is refused rather than admitted to a slot nothing will draw.

### A bundle may present no slot at all

A bundle whose **signed** manifest sets `APPINFO_FLAG_NO_ICON_BAR`
(`icon-bar = false` in its `AppInfo.toml`) is dropped from the strip whichever
of the two facts above put it there. Two ship that way, both because the
desktop already reaches them another route, so a slot would be a duplicate:
the **Switchboard**, which the bar's own permanent trailing capsule stands
for, and **Settings**, which the system menu and the backdrop menu's
*Change Background* row both open.

The claim lives in the manifest rather than on the window channel because a
*running process* must not be able to hide itself from the bar: the manifest
is signed, so a bundle opts out and a program cannot. `AppBarService::strip`
reads it from the same per-bundle record it already reads the slot's identity
from, so it costs no extra manifest read, and it keeps that record for a
dropped bundle too — evicting it would re-read the manifest on every wake.
`AppBarService::is_iconless` tells the embedder which processes were dropped,
so a window absent from the strip by design does not read as a strip gone
stale.

Such a window is still an ordinary entry in the task list, so a minimised one
is reached by cycling that list from the Switchboard capsule.

### An application on the bar outlives its windows

Closing the last window puts a declaring application away rather than ending
it; *Quit* on its slot is what ends the process. A slot must therefore be able
to produce a window, which is what the declaration's `AppBarClick` states —
`Open` for every click, `RaiseOrOpen` to be asked only when there is nothing
to raise, or `Raise` for an application that ends with its window and so can
never be clicked windowless. The bar resolves that into `AppDefault` /
`AppRaise` / nothing; the session only relays.

### Identity is the kernel's answer, never the process's

A slot stands for one process, and the bundle it belongs to is the
`AppIdentity` the **kernel** attested for that process from the manifest the
load gate verified — so it is the same answer whoever started the process: the
desktop, a shell, or another application. `apps::BundleIndex` turns that
identity into a bundle *directory* by walking every store a bundle is admitted
from (`lib/appstore`'s `identity_roots`: the program stores and the service
store, since a service can own a window) and accepting a path only where the
manifest there declares
**both** the attested identifier and the attested publisher; a slot's label,
icon, and information-panel facts are then read from that bundle's **signed**
`AppInfo`, never from anything an application sent.

Both halves must match because a publisher key is public — it sits in every
copy of a bundle — so a manifest is copyable text, and matching the identifier
alone would let a bundle planted in a user-writable store supply the name,
purpose, author, and icon drawn in system chrome for a shipped application.
Two further rules close the rest: store roots are walked with the read-only
system stores first, the service store among them, so a writable store can
never claim an identifier a shipped bundle already declares; and two bundles in
the *same* root
claiming one identifier leave it unattributed rather than letting whichever
sorts first wear the other's identity.

The label is the manifest's
human-readable `title` (`AppInfoHeader::bundle_title`), not its `name`: `name`
is the command word the shell resolves and the stem of the `<Name>.app`
directory, so it cannot be capitalised, which is how the bar's menu came to be
headed `sapper`. A bundle declaring no title is titled by its command word, so
nothing a surface draws is ever blank. So an application cannot state an
identity that is not its own inside system-drawn chrome
(`AGENTS.md` §23.1). The identity is what the installed-store walk decoded on
the catalogue worker, kept while an application from the bundle is on the
bar: the serve loop reads no manifest to draw a slot. The walk covers the
service store too, so a service's window wears its bundle's identity and its
`icon-bar = false` keeps it off the strip.

A process with **no attested identity** — one not admitted through the signed
bundle gate — carries a neutral label and no version, purpose, or author at
all, and so does one whose bundle the index cannot resolve: the panel states
what it read and never what it did not. A slot resolves its identity when the
first store walk lands and keeps the neutral label until then, so a frame is
never owed a filesystem read.

The same resolution names a window: `resolve_window_identities` draws the
title band's badge from the very bundle the slot's picture comes from, so the
two surfaces cannot show different applications. Until this was the kernel's
answer, opening two pictures from the file manager produced two unattributed
icon-bar slots and started a second viewer per document — the manager, not the
desktop, spawns the viewer, so the desktop's own launch bookkeeping had never
heard of it.

`Taskbar::app_icon_side` exposes the exact pixel side a slot's icon paints at,
so the session rasterises artwork at the drawn size.

### Relaying the bar's outcomes

Four taskbar responses reach the declaring process or its windows:

- `AppDefault { app }` → the session delivers `WindowEvent::AppBarDefault`
  through `WindowServer::deliver_app_event`, addressed to the route the
  *declaration* recorded — never to anything the event carries — so a bar
  event can only reach a process that asked to be on the bar.
- `AppMenuChosen { owner, item, revision }` → the same path, carrying
  `WindowEvent::AppBarMenu { item, revision }`. The id is the application's
  own and the session never interprets one; `revision` is the application's
  number for the declaration the open menu's rows were copied from
  (`AppBar::revision`, recorded with the declaration and carried by the slot
  into the chain's `MenuSubject::App`) — the one it opened from, or the
  re-declaration that last restated it — so a row is resolved against the
  declaration it was chosen from.
- `AppMenuEntered { owner, item, revision, text }` → a quick-entry field
  committed on that menu: the session holds `text` for the application's row
  with its revision (`WindowServer::record_app_bar_text`) and relays
  `WindowEvent::AppBarEntered { item, revision }` on the same path, and the
  application takes the text once with `WindowRequest::TakeAppBarText` naming
  both, since a name is far wider than an event. The row holds one text,
  replaced by its next commit, answered only for its own revision and dropped
  when the application exits.
- `AppRaise { app }` → no application is told anything: the session raises and
  focuses that application's most recently used window (the window registry's
  own answer — the focused window when this application owns it, else the one
  it handed focus to last, else the newest it opened).

A refused delivery tears the owner's windows down exactly as a refused
window-scoped send does.

### The hover picker's thumbnails

A `ShowWindowPicker { app }` response is answered with one cell per window,
built by `picker_cells`: each carries that window's **last presented frame** —
the compositor's own copy of pixels the session already holds, so no new
authority is involved — scaled to the cell through `Surface::resampled`, the
one resampler on the desktop (`AGENTS.md` §2.2). Both surfaces are
premultiplied, so the scale is one allocation and one filter pass: no
straight-alpha round trip, and no copy of the whole frame.

**Scaling is sliced, because a frame's every pixel is read.** Building a
screenful of thumbnails in one turn of the serve loop would stop the desktop
for as long as it took, so `DesktopShell::advance_window_thumbnails` scales
**one** window per turn while the pointer rests out the picker's opening dwell,
and `window_thumbnails_owed` shortens the loop's park to nothing while a slice
remains (the wait still reports a ready member first, so slicing never starves
input). The picker therefore opens already drawn, and a slice that lands after
it opened fills its cell in place. A window whose pixels were released under
memory pressure, or that has not presented yet, simply has no thumbnail and its
cell draws the application's glyph. Nothing is retained past the hover: the
pointer leaving drops the prepared pixels, so thumbnails cost memory only while
there is a picker to show them in.

### Icon artwork

Bundle icon bytes (SVG or PNG) are **untrusted third-party input**, so the
session never decodes them in its own address space. Instead, they go to the
**parser-sandbox icon-rasterisation service**: the session's own binary
re-entered as a capability-empty worker ([the sandbox
page](../security/sandbox.md)). The rasterised RGBA pixels are verified and
cached per `(asset path, pixel side)`, including refusals; a missing or bad
icon falls back to the shipped application-bundle artwork and then to the
shared application-class glyph.

### One artwork store for the whole desktop

The application slots are not the only thing on the bar with an icon, so the
read, the sandboxed decode, and the cache are **not** the icon bar's private
machinery: they are the shared two-tier artwork layer (`lib/icon`'s
`ArtworkCache` plus its `ArtworkReader` / `ArtworkRasteriser` seams), and the
`DesktopShell` owns exactly one of each for the seat (`AGENTS.md` §2.2).

- `DesktopShell::set_artwork_resolver(resolver)` installs the live
  `ArtworkResolver` — on a running system the desktop's icon readers
  (below), or `InlineArtwork` over the VFS reader and the sandbox worker where
  the kernel granted no thread; in tests an inline pair of fakes. A shell that
  is never given one starts with a resolver that finds and decodes nothing, so
  a bare shell draws built-in glyphs rather than failing.
- `DesktopShell::artwork_parts` hands out the cache and the resolver together,
  which is how the embedder resolves the strip's slots without borrowing the
  shell twice.
- The same cache answers the bar's `IconArtwork` lookup (through
  `IconArtworkSource`) for the shipped class masters under
  `/System/Graphics/Icons`, so the launcher buttons, an application slot, a
  picker cell, and a launcher program all draw out of one store and one budget.

Every lookup is keyed by (what was resolved, pixel side), and a refusal is cached
like a success, so an application whose icon will not decode costs one read
and one sandbox round trip — not one per frame.

### The decode happens on a worker thread

A read plus a sandbox round trip is far too much to spend inside a paint: a
launcher opening on thirty applications used to pay it thirty times, on the
serve loop, before its first pixel reached the screen. The decode therefore
runs on the session's **icon readers**, and the paint that misses draws the
built-in glyph for that frame.

- The policy is `tairix_icon::ArtworkDesk`: what has been asked for, what the
  worker is producing, what has come back, and what has already been answered.
  It holds no lock, no thread, and no syscall, so every rule it carries is a
  host test. It lives in `lib/icon` beside the `ArtworkResolver` contract it
  implements, because the file manager drives the same desk from its own
  reader thread (`plans/NEW-FILEMANAGER.md`) and `userland/apps/*` may not
  depend on `userland/gui/*`. The `Run` binary adds the runtime's futex mutex, a
  condition variable the worker parks on (never a spin), and the shared wake
  pipe the session's wait-set already watches.
- Each reader owns its **own** sandbox child, made on its first decode, as each
  wallpaper preparer does, so no sandbox handle ever crosses a thread. Once the
  pressure band leaves normal a reader with nothing to do ends its child
  (`lanes::Crew::adopt_band`), so idle readers hold no worker's memory when the
  machine is short of it. It decodes through
  `tairix_icon::render_artwork` — the same function `InlineArtwork` calls — so
  which thread ran it cannot change what it produced.
- It nudges the session when its queue drains rather than after each icon, so a
  bring-up wanting thirty of them costs one repaint and they appear together.
- **A reader per volume.** Each decode is routed by the file it reads through
  `tairix_browse::lanes`, the policy the listings route by: one reader serves
  a lane at a time and a spare starts whenever every reader is busy, so a
  stuck volume stalls only its own pictures — a carried own picture or a menu
  row's bundle may name any volume — and as many decodes run at once as the
  machine's memory leaves room for (`Decodes`).
- **A listed bundle is pictured from its own files.** Its picture is keyed by
  the stamps of its manifest and icon file (`BundleVersion::Files`), read
  before its decode. While it is shown those files are followed: a reader arms
  a change wait on the manifest, `Resources/` and the icon before reading
  them, a thread of its own parks on those waits, and a change has the bundle
  read again (`ArtworkDesk::moved`), decoded only where its files differ — the
  one definition the file manager follows its windows' bundles through
  (`tairix_browse::follow`). A bundle a `cp` in a shell was still writing
  therefore shows its own icon once its files are complete, and a refusal read
  from it half-written never stands. Before each sweep the desktop, a carried
  drag and every open pick ask for what they show, so a sweep lets go only of
  the bundles, and withdraws only the thumbnails, nothing shows.
- A **declined** answer stops a landing chasing its own tail. The artwork cache
  is budgeted, so it can be asked to hold more than it will; without a rule, a
  decode it refused to retain would be asked for again by the very repaint the
  landing drove. The cache reports the refusal and the desk holds that key until
  the pressure band moves, when it is named as landed and the loop woken, so
  the item drawn without it asks again. An answer the cache *took* is simply
  forgotten by the desk, so an icon it later evicts is decoded again rather than
  drawing its glyph for ever.
- **A landing is adopted per item, never per surface.** The desk answers a
  `Landed` naming which decodes came back, and each surface repaints the items
  that batch moved: the bar's application strip and the launcher's programs
  *store* their pictures, so they are offered the artwork again on the wake and
  latch only the slots and tiles whose stored picture actually changed; a
  window's title-bar identity is offered it the same way. The remaining
  pictures — the class artwork a bar control with none of its own falls back to
  as it paints — have no model change behind them at all, so
  `Taskbar::adopt_icon_artwork` asks the batch whether each of *those* requests
  resolves through it and latches that control's rectangle alone. Latching the
  whole bar and the whole popup for every delivered batch cost 48 672 px a
  batch on a 1024×768 board where the items that changed were an icon square
  each.
- **Asked for early, not on the frame that needs it.** A decode off the loop
  still costs a round trip, so a surface that first asks as it *paints* shows a
  screenful of glyphs and fills in one icon at a time afterwards. The desktop
  therefore warms what it knows it will draw, the moment it knows it:
  `DesktopShell::warm_icon_artwork` on every catalog read and strip re-resolve
  (the launcher's first screenful of programs, named by
  `Taskbar::catalog_icon_wants` from the same layout the paint uses),
  and `DesktopShell::warm_launched_artwork` for every application in the launch
  table at the two sides a window of it wears — a spawn, a load, and the app's
  own bring-up before there is a window to put it on. Both go through
  `ArtworkCache::prefetch`, so an icon already held asks for nothing and a
  session with no decoder thread pays a lookup per icon and no more.
- A kernel that grants no thread, or a wake pipe it refuses, leaves the decode
  on the serve loop through `InlineArtwork`: slower under load, never wrong,
  and stated once on `stderr`.

### The launcher's per-program icons

A program in the launcher shows its own application's icon through exactly
the resolution above, driven off what the launcher says it is showing:
`resolve_library_icons` asks it for its
[visible icon requests](taskbar.md#each-applications-own-icon), resolves each
program's bundle icon at the side it is drawn at, and files the answer back.
A program whose entry declares no icon — or whose asset is absent, over the
read bound, or undecodable — falls back to the shipped `AppBundle` artwork,
and then to the tile's built-in glyph, so a program is never blank.

It runs at the top of `DesktopShell::present`, before the paint, so a program
that has just scrolled into view is drawn with its icon in the same frame; one
that already holds right-sized artwork is skipped, and a closed launcher
resolves nothing. Filing artwork owes only the rectangles whose picture
changed, which that same present paints, so a launcher whose icons have all
arrived asks for nothing more.

## The desktop icon surface

`Desktop<S: DirectorySource>` (`userland/gui/session::desktop`) is the user's
own `Desktop` folder shown as icons standing where the user put them, the rest
on the grid's next free cells from the edge their own settings name, drawn into the window manager's own [desktop layer](wm.md#the-desktop-layer)
— beneath every window and reachable through no window id. It is a
*directory view*, not a new kind of surface: it lists the folder through the
same `DirectorySource` seam the trusted file picker uses, orders the listing
with the shared `sort_entries`, classifies each child with the shared
content-type registry (see [File-type classification](apps.md#file-type-classification--the-one-content-type-registry)),
and lays its tiles out with the shared `GridView` under
`GridFlow::ColumnsFromLeading` or `ColumnsFromTrailing` — the file manager's
own large icons flow rows from the leading edge; the desktop's column hugs one
vertical edge and grows a new column inward as it fills, but both share one
cell geometry and one hit-test (`lib/browse::layout`). It paints through the
same public `render::Tiles::Large` tile and metrics and the shell's own
icon-artwork lookup, so a folder
shows the shipped folder artwork — the picture of what it holds once its probe
has answered ([Folder occupancy](apps.md#folder-occupancy)) — a file its
content-class artwork, and an application bundle the icon it carries in its own
`Resources/`, falling back to built-in glyphs exactly as the file manager's grid
does. Each icon is a
shared `lib/controls` `IconTile` — the picture over its name with no plate of
its own, so the icons sit on the wallpaper rather than in a row of boxes, and
only a selected icon, or a folder lit as where a drag would drop, paints
anything behind itself. A selected icon is filled with the theme's accent at
half opacity, its edge softened, so the wallpaper still reads through the mark.
Its name is the one a file-manager window shows — less the endings the file
manager's settings hide, an application's `.app` by default — whole, over two
lines when it needs them, and cut in its middle when even those are too few, so
its end always shows; its picture casts a small soft shadow,
and a thumbnail is outlined one pixel around its own bounds — the file
manager's tile, exactly.

The one place the desktop's geometry deliberately differs from the file
manager's is what it does with the space a column has left over: the field
takes `GridFill::FixedPitch`, keeping one tile-plus-gap pitch from the edge its
icons hug. It is a fixed field rather than resizable content, so an icon stays
where the user last saw it whatever the work area's exact extent is — it does
not drift when the taskbar's band or the display mode changes by a few pixels.
The file manager's resizable grid takes `Spread` instead and shares a row's
leftover width out between its tiles (see [Rendering](apps.md#rendering)).
Neither cuts a tile across its column. The desktop never scrolls: its grid is
every whole cell the work area holds, and an icon the grid has no free cell for
is left off it — neither drawn nor hit — rather than cut or piled up.

**Where an icon stands** (`plans/PINBOARD.md` §4). Each icon is a rectangle of
its own, drawn, hit and repainted from the topmost down, the one put down last
on top; a hit or a paint walks only the icons the field shows — the one on
each cell and each placed one — so it costs the screen, not the folder. One
the user put somewhere — carried, dropped or saved there, or tidied — stands
exactly there; the others take the next free cell in listing order and keep it
while the field stands. The places live in the session's private scope as a
`pinboard::Arrangement`, read and written on the private-store worker through
the same `launcher::RecordMemory` the launcher's record uses. Once a turn the
desktop hands the memory its own changes and then takes the record the memory
shows whenever it moved (`Desktop::keep_record`), so a store answer arriving
meanwhile cannot undo a change just made. A drag over the desktop offers what
it carries (`Desktop::offer_landing`). Let go there — once the dragging
application has been told the drop landed there (`Desktop::expect_drop`) — the
drop lands as that application steps it (`WindowRequest::DropLanding`,
`Desktop::step_landing`): each item announced under the name it is written as
stands where it was let go from the moment it is listed, those the drag showed
as they were carried and every other on the free cell nearest the drop; one
that replaced what had its name moves there, and one skipped, merged into a
folder or failed moves nothing. A name the application did not announce is
none of the drop's, however like one it is. While an item is written the
artwork pictured from inside it is held (`ArtworkDesk::hold_under`), so a
half-copied bundle is never decoded and kept refused, and the item is drawn
meanwhile by the picture its drag carried (`IconRequest::standing_in`) until
its own is read; the drop's end releases what it still held and reads again a
folder no watch follows. There is no
deadline: a landing ends only with its application's end, a fifth drop from
one window displacing its oldest, or that window going. A save dropped on the
bare desktop stands under the pointer under the exact name the session's own
open made (`Desktop::expect_save`, `Desktop::saved`).

**Pointer and keyboard.** A press hits an icon's **body** — its picture and
its name's drawn lines (`render::entry_body`) — and the rest of its tile is
wallpaper. A primary press selects the topmost icon under it (or
clears the selection on an empty desktop) and arms the shared
`DoubleClickTracker` under the double-click interval the user chose, so a
second press within it, by when the device reported each, activates the icon
— the desktop can never disagree with the file manager about what a gesture
means. A press held on an icon past the drag slop carries it with the pointer
for as long as the seat holds the primary button
(`SessionInputRouter::holds_primary`), in memory alone, and the release puts
it down where it was let go (`Desktop::follow_press`, which first follows the
motion a batch routes with the release) — onto the nearest free cell when
*Align to grid* is on — with one change to the record. A pointer over an icon
changes nothing about it — no hover look, no tooltip, the arrow cursor
throughout — so motion drives only a carry, a burst of it over the bare desktop
routed as one outcome, and nothing under a carried icon lights. A secondary
press opens the [pinboard's
context menu](#the-pinboards-context-menu). While the desktop holds the
keyboard, an arrow moves the selection to the nearest icon that way on the
screen — icons stacked on one another met in the order they are drawn, and the
first icon shown when the selection is not — `Enter` activates it, and
`Escape` clears it.

**Activation** resolves by entry kind: a directory is handed to the desktop's
file manager to show (`LaunchTarget::Path`, or, should it have stopped, the
path as the operand of `files --desktop` starting it again); an application
bundle launches directly; a disk image or archive is handed to the file manager
to mount and show (`LaunchTarget::Image`, or `files --desktop --mount IMAGE`),
which is then the one to unmount it once its windows close. Unlike any other
launch, the file manager's is never answered with a second process beside one
still starting or one that turned the target away (`hand_file_manager`): that
is stated instead
([disk images](../filesystem/images.md)); a plain file resolves its
association through the table the session holds and launches that
application with the file as its argument; and a file nothing is associated
with is refused, stating the reason on the error stream rather than failing
silently. The table is the file manager's: the same rule for which bundles open
documents (`tairix_browse::association_of` — a command or application in a place
its signed kind may run from) over the same stores in the same precedence, the
system's before the account's own however deeply either is filed. A document
handed to an application is recorded under `DOCUMENT_HANDED`, with the bundle
and whether it may write, and one nothing claims under `DOCUMENT_UNCLAIMED`,
with the type it was taken for — never the document's name. Every launch rides
the session's existing
[asynchronous launch path](#launch-bookkeeping), so the compositor never
blocks on one.

**The column follows its folder.** The pinboard's listing arms a
[directory watch](../filesystem/watch.md), so a file any program saves to,
removes from or renames in the `Desktop` folder appears there on its own. The
listing worker drains each report and `Desktop::apply_changes` merges it in
place, keeping the selection on its icon, ending a half-made double-click, and
repainting only the cells the merge moved. The folder is read whole only at
bring-up, on a rescan or a gone the watch reports, after an action of the
session's own, as the mount table moves while no watch follows it, and on the
menu's Refresh, which also re-reads the library
catalog and the file associations so an application installed since bring-up
opens documents without a restart. The file picker follows the folder it shows
the same way, and moves to its parent when that folder goes.

### The pinboard settings live on the desktop model

`Desktop<S>` owns the user's `tairix_wallpaper::DesktopSettings` — the
wallpaper and its fit, the backdrop colour, the icon arrangement, and the sort
order (`plans/PINBOARD.md` §2) — as the **single** copy inside the session:
`DesktopShell` reads them back out of the desktop (`Desktop::settings`) rather
than holding a second set that could drift from the one the icons are actually
laid out by. A desktop starts on the defaults an absent store document implies,
so it is fully specified before the embedder has read anything.

An edit arrives through `Desktop::apply_settings`, which reports what the edit
asks for instead of making the caller guess: `None` means the settings were
already in force and there is nothing to do at all, and otherwise the returned
`PinboardChange` names the work. `layer` says the desktop layer is drawn
differently — its backdrop colour, the icons' arrangement or order, or the
theme or scale they are drawn at — and must be repainted whole; most of the
document moves no pixel of it (the seat's input, the pointer aids and the idle
policy are adopted elsewhere), and a new wallpaper repaints the layer when it
lands. The rest has two halves, because they are two different embedders'
jobs. `BackdropWork` is the desktop layer's own
(`relayout` when the arrangement moved, `wallpaper` when the image or its fit
changed), and `AppearanceWork` reaches past it: `theme` when the appearance,
contrast, density or motion moved, and `scale` when the interface scale did. A
new sort order is neither: the desktop re-sorts the icons it shows as it adopts
the settings, keeping the selection on its icon. Changing the sort order
therefore reads nothing and decodes no wallpaper, changing the wallpaper never
re-reads the folder or re-themes, and a new backdrop colour costs one
repaint. `clock` says the region or the zone moved: the clocks are read again
in the new ones at once, rather than at the next minute.

The file manager's settings are the shell's (`DesktopShell::files`), but the
endings they hide name the desktop's icons too, so the session hands them to
`Desktop::hide_endings` at bring-up and with every publication that lands — a
files apply from Settings among them. A change answers that the layer must be
repainted whole, since any name may read differently; the icons are ordered
again by the names shown, the selection staying on its icon, and every icon no
one placed flows again.

### The clock and the zone store

The session reads the zone store (`/System/Zoneinfo/zones.tzx`, `lib/tz`) once
at bring-up, before its serve loop, and holds it — and the descriptor it read it
through — for the life of the session; a store that cannot be read is stated
once and the clocks read UTC with ISO 8601 dates. An application that may open
no file — Settings, listing the store's regions and places, or TAIRiX Bridge,
starting a session in the clocks' zone — reads it from a read-only delegation
of that descriptor (`WindowRequest::TakeZoneStore`), answered to any
application the kernel attests, since the store is public and read-only, and
refused and recorded (`UNATTESTED_REQUEST_REFUSED`, naming the process that
asked) to a caller none is attested as; handing it over costs no filesystem
operation on the serve loop.
`DesktopShell` holds the icon bar clock (`SessionClock`) and resolves it
with `civil_clock`: the `time.zone` and `region` keys where the store holds
them; for the zone, else the machine's own; else the store's own zone and
region (Europe/London and the United Kingdom as shipped). A stored choice the
store does not hold is passed over and said so once. An apply that *changes*
either key to one the store does not hold is refused
(`PinboardRefusal::NotInStore`), so a mistyped choice is rejected while the
person making it is looking at it.

The machine's own zone is the machine configuration's `time.zone`
(`lib/sysconfig`), read from the first of the configuration's layers that
exists — the administrator's, else the image's. The session arms a watch on
the administrator's configuration directory before it reads the zone at
bring-up, so no change falls between; when the watch reports, a worker drains
it and re-reads the configuration only where a change named it, and the
session adopts what it read — the clock moves at once, and the desktop's
description (`DesktopInfo::machine_zone`) is published again, so Settings,
which may open no file, labels *Default* with the machine's zone and reads its
clock in it. A configuration that cannot be read or understood is stated and
the zone held before it is kept. The zone the clocks read, as the shell
resolved it, is published beside it (`DesktopInfo::zone`), none while the
session holds no store. The login screen reads no file either: login
hands it the machine's zone as `TZ`, which it reads before the store's
default.

The clock is read in its own zone and written in its region's conventions
(`CivilClock`): the time, the numeric date, and a heading for the clock's menu
— `18/10/2026 14:05 BST`. Its one deadline is the instant its zone next turns
the minute (`Zone::next_minute`: the next *local* minute, or a change of offset
before it), folded into the park; on adopting a new zone or region it is due
at once. With each change of conventions the shell hands the bar the widest
lines those conventions can write (`tairix_tz::WIDEST`: every field at its most
digits, before noon and after), so the bar's clock keeps the room it needs and
never shifts; a change that moves that room presents the bar once.

`adopt_appearance` is the one place the appearance half is put into effect —
the theme registry, the output's density, and the republish every open
application converges on. Bring-up drives it too, from the very same
function, so the desktop a user logs in to and the desktop they get from
changing a setting are drawn by one piece of code: a stored `appearance =
light` that nothing read at start-up would be a desktop coming up in a
setting the user did not choose.

The settings' own vocabulary is deliberately *not* the file browser's:
`IconSort` is bridged to `lib/browse`'s `SortMode` by one small function in
`desktop.rs`, and `IconFlow` to `GridFlow` by another, so the listing still runs
through the single shared `sort_entries` and the single shared `GridView` while
the settings store stays free of the browser engine's dependency weight.

### The desktop layer: wallpaper or backdrop, then icons

`DesktopShell::present_desktop_area` repaints the layer **in place**, through
`Compositor::repaint_desktop`, into the screen-sized buffer the compositor
already holds: a moved selection, a carried icon, or a re-list repaints the
desktop often, and a whole screen of pixels is not something to re-allocate per
frame.
The layer is opaque and covers the screen. Its base is the wallpaper the
embedder prepares and installs with `DesktopShell::set_wallpaper` (it holds the
capability to read the user's chosen image and the sandbox that decodes it, and
it fits the pixels through the one shared placement in `lib/wallpaper`); the
shell blits what it is handed and parses nothing. The backdrop colour the
settings name — the active theme's own desktop colour for `Backdrop::Theme`, the
chosen flat colour for `Backdrop::Colour` — is laid down **first**, under the
wallpaper, so a letterboxed or centred picture shows the user's own backdrop in
the margins it does not cover (the sandbox leaves those pixels transparent on
purpose) rather than whatever the previous frame left there. The icons are then
drawn over that base, in the work area, so nothing is ever drawn under the
taskbar. A layer the heap will not give back leaves the desktop exactly as it
was rather than blanking it.

#### The backdrop dissolves; it is never cut to

The whole screen changing between two frames is the one change on a desktop
nobody can miss, so every ground change crossfades over the theme's own
`MotionInteraction::BackdropChange` span (`600` ms): the wallpaper appearing at
login once the worker has read and fitted it, one wallpaper giving way to
another when the choice changes, and a wallpaper giving way back to the plain
colour. `BackdropFade` (the `fade` module, beside the session's screen fade)
holds it, `set_wallpaper` begins it, and the loop steps it in `animate` — so it
shares the screen fade's timing, its park deadline, and its reduced-motion
answer, where a zero duration means the ground is simply there.

The desktop is painted over the arriving ground **once**, as the dissolve
begins. The compositor keeps the layer already on screen beside it and mixes the
two, row by row on every core, at the strength each step has reached
([the desktop layer](wm.md#the-desktop-layer)), so a step paints nothing and no
frame part-way through shows a colour neither ground has. A picture that does
not cover the screen dissolves in its margins too, since both layers are whole.

A gesture during a dissolve — a moved selection, a re-list — repaints its cells
on both layers, each over its own ground, which is the one thing the ground
being left is kept for. Both it and its layer are let go the moment the dissolve
arrives. Where the heap gives no second layer the desktop is repainted over the
new ground at once.

#### Only what changed is repainted

The desktop is the **bottom** layer, so marking all of it is never just a screen
repaint: every window above it recomposites, and every frosted backdrop over the
marked pixels is thrown away and blurred again. Repainting the whole layer to
move one highlight therefore costs, on a 1080p screen, most of a megapixel of
blur — felt as the pointer freezing for the best part of a second on a
Raspberry Pi 4B.

So the desktop's gestures report *where* they changed something instead of a
"redraw" flag. `Desktop::set_focused`, `press`, `follow_press`,
`context_press`, `set_drop_target` and `key` each take a
`tairix_geometry::Region` damage sink and add the **rectangle** of every icon
whose appearance changed — the old selection and the new, the selected icon
whose Focus Ring appeared or disappeared, the folder lit for a drop and the one
it left, and the ground a carried icon left and the ground it covers. An
`IconTile` draws strictly inside the rectangle its icon stands in, so that
rectangle is the whole of repainting the icon; a gesture that changed nothing
visible (a focus flip with nothing selected, any motion that carries no icon)
adds nothing and composes no frame at all.

`present_desktop_area` paints each of those rectangles under a narrowed surface
clip and hands the same rectangle to `Desktop::render`, which skips every icon
it does not reach and draws the rest bottom first, so an icon put over another
stays over it, and `Compositor::repaint_desktop` marks exactly the
rectangles it painted. `present_desktop` is the whole-screen case of the same
call, for the changes that genuinely alter the whole layer: bring-up, a new
wallpaper, a theme switch, and adopted settings that restyle or re-lay it
(`PinboardChange::layer`). Arriving icon artwork is not one either: it repaints
only the icons whose pictures the batch moved (`DesktopShell::mark_desktop_artwork`,
walking the icons through the same visitor the paint does). A re-list is not
one: an icon still listed stands where it stood, so adopting one reports the
icons whose place or look it changed, found again by name
(`Desktop::relist_into`, `Desktop::resume_into`), exactly as a merged report
does.
A freshly allocated layer is likewise painted whole, since it holds no pixels a
partial paint could preserve.

### The backdrop menu

A secondary press on the backdrop is the desktop's context-menu gesture:
`Desktop::context_press` selects the icon it landed on (so the menu acts on what
the user pointed at) or, on empty backdrop, leaves the selection exactly as it
was, and answers whether an icon was under it. It claims no keyboard focus,
because the window manager does not move focus for a secondary backdrop press
(`InputResponse::DesktopSecondaryPressed`) and the desktop does not pretend
otherwise. It names no `DesktopAction`: the menu is the seat's one chain, and
the embedder that owns the chain opens it.

**The desktop's own menu is a client of the [menu service](./menus.md) like any
application's**, and keeps no shell of its own. `pinboard::model` builds the
`ChainModel` the chain renders and `PinboardCommand::from_item` reads a chosen
row back; the plate, its title band, the placement, the grab, traversal and the
dismissal are all the chain's. The only difference from an application's menu is
where the model came from — built in process rather than decoded from the wire —
which is also what lets its rows say things an application structurally cannot
(that the *system* lacks the authority for a command).

Its command set is closed (`plans/PINBOARD.md` §7) — *Open* (only when the press
landed on an icon), *New Folder*, the four *Sort by* rows, the two *Arrange
from* rows, the three *Tidy Up* orders on a plate of their own, *Refresh*,
*Open Desktop Folder*, and *Change Background…* — and
each row's id is its command's own position in `PinboardCommand::ALL`, so
leaving *Open* out shifts no other row's meaning and a reordering cannot re-map
what a row does. The sort order and the arrangement already in force are each a
group of alternatives, so the one that holds is drawn as that group's chosen
member (a bullet), non-actionable, with its reason stated: choosing what already
holds is a statement of where the desktop is rather than a command.

It opens through the same seat rule an application's `OpenMenu` resolves
through (`seat_menu_refusal`), so a backdrop press cannot take the grab from the
lock screen or the trusted picker by arriving from the other direction; a
refusal is stated on `stderr` and opens nothing.

The menu holds no authority: `Desktop::command` is the **one** place a command
becomes a `DesktopAction`, and *Open* resolves through the very same activation
the double-click and `Enter` paths use, so the three can never disagree about
what opening an icon means. A sort or arrangement row names
`DesktopAction::EditSettings` for the embedder to persist and hand back through
`apply_settings` (the model never adopts settings behind its back); *Tidy Up*
lays every icon out on the grid there and then; *New Folder*
names `DesktopAction::CreateFolder` with the name already chosen through
`lib/browse`'s shared new-directory naming over the listing on screen;
*Refresh* re-lists there and then; *Open Desktop Folder* is an ordinary
`OpenFolder` activation; and *Change Background…* names
`DesktopAction::ChangeBackground`, which the embedder resolves to the
installed Settings application at its Wallpaper pane (the model knows no
bundle paths).

The answer arrives at the chain's **one** delivery point, alongside every
application's, and is put through that same action path — so a chosen row and
the equivalent gesture on the icon column cannot diverge.

## The notification intake

Every notice reaches the desktop through `serve_notify`, the one intake. The
producer is the kernel-attested `call_peer_origin` of the call, and the notice
is attributed to the bundle the kernel attests it runs — the one name a policy
can be keyed on that the sender cannot choose. A producer running no verified
bundle has no such name, so it is refused. The user's notification policy is
applied there and nowhere else: a raise it refuses is never delivered, drawn
or recorded as shown, withdraws whatever the same key showed before, and is
answered as accepted, because the producer did nothing wrong. A clear always
applies. When the policy changes, what is already showing is held to it.

A notice is keyed on the producer's process instance, so a recycled pid can
neither replace nor clear what an earlier holder raised; a reaped child's
notices are dropped by its pid. The area holds at most
`NOTIFICATIONS_MAX` notices and `SOURCE_NOTIFICATIONS_MAX` from any one
source, so no program can grow the session without limit or crowd every other
source out; a raise past either is refused `LimitExceeded`.

A notice leaves by itself once it has been read
([taskbar](taskbar.md#how-a-notification-leaves)); the producer is not told,
and its clear of one already gone does nothing. The loop steps the notices with
its other animations and parks until the next of them has been read, and
records when the last on screen has gone (`NOTICES_LEFT`, event 20057).

A notice newly shown makes its severity's sound
(`tairix_taskbar::arrival_sound`, through [`soundd`](../userland/soundd.md)):
`Notification` for information and success, `Warning`, and `Error` for a
critical one. A notice that replaces one already shown, one raised again
unchanged, a refused raise and a clear are all silent. The cue is posted and
its answer collected on the serve loop's own wait-set, so the producer is
answered without waiting for the sound.

The session remembers which sources have notified since it started, at most
`NOTIFY_SOURCES_MAX` of them, and answers them through `QueryNotifySources` to
its own Settings application alone: which programs a user runs is theirs to
see, not any application's to learn.

## Writes a returned disk holds

A disk put back while it still held writes the system could not give it is
served read-only, those writes kept, when nothing proves it the disk they were
made on ([Storage namespaces](../filesystem/drives.md) §8). For a removable
disk the session asks its user — the one at the seat — whether to write them
or discard them, in a question of the desktop's own
(`userland/gui/session::held`); any other volume's are the mount authority's
to answer for (`mount --replay-held`, `--discard-held`). One question per such
volume, named by its catalog name, at most `HELD_QUESTIONS_MAX` at once
counting the answers under way, and taking neither the keyboard nor the front.
*Write* is the default; *Discard* destroys, so no stray key gives it. A
question whose volume no longer awaits an answer comes down unanswered, and
with no answer the volume stays read-only with its writes kept.

One worker reads which volumes await an answer — at bring-up and as the mount
table moves — and carries each answer to the kernel (`volume_replay`), which
takes it from the process holding the seat only, and for a removable disk
only. Both stay off the serve loop,
since writing held writes is the medium's own I/O, and run in the order asked,
so the read asked behind an answer sees what it did, and a volume is not asked
about again until that read lands. An answer the kernel did not carry out is
stated in a notice where the question's own fate does not say it — a disk that
no longer matched, one gone first, a session no longer at the seat — and one
still awaited, its volume busy, is simply asked again.

## Wi-Fi

The session follows the wireless service (`plans/WIRELESS.md` §8) through the
`Wireless` notice, which moves with every radio, network, remembered network
and policy change, and with the display lease — who is at the machine, and so
what each caller may do. Each edge reads afresh on the session's Wi-Fi worker
(`wifi::WifiSession` over the trip desk Settings uses too,
`tairix_wlanclient::trip`: one round trip in flight, `trip::run` on the
worker): what this session may do (`WlanRequest::Access`), the radios and
their status, and the networks around the one the bar speaks for
(`trip::primary`: joined, else joining, else the first on, else the first).
The answer feeds `Taskbar::set_wifi`; a session that may not read Wi-Fi shows
no radio.

What the panel asks is queued as a `trip::Command`, the latest of each kind
for each radio winning while a trip is out, and sent in order ahead of the
next read. A network remembered, or an open one, is joined at once
(`JoinAsk::needing_nothing`); a secured one not remembered, or *Other
Network…*, opens the **join window** (`wifijoin::JoinWindow`, held in
`SessionWindows::wifi_join`): a desktop window of its own, titled in the
desktop's name and armed like an alert, never a scrim, so the passphrase can
be looked up elsewhere while it stands. It is the shared `FormDialog` — the
name and security for another network, the passphrase in a `SecretField`,
*Remember this network* — and refuses what the network cannot be joined with
under its fields, by the rule Settings' inline join keeps too
(`trip::Wanted::check`: a name that spells no network, a passphrase its
security cannot use). On *Join* the passphrase is copied
into a `WipedBuf` for the one exchange that carries it and the window goes,
erasing its field. A refused command, or a join that fails once the service
reports its end, is raised as a desktop alert in the service's own words;
a refused scan is not, and nothing a later join replaced is followed.
*Wi-Fi Settings…* opens Settings at `WIFI_SETTINGS_PANE`.

## Sound

The session follows the audio service through two notices: `AudioCapture`,
whose count draws the recording indicator, and `AudioDevices`, which moves
whenever a device or one of its controls does, whoever moved it. Each
`AudioDevices` edge re-lists the devices on the session's sound worker
(`sound::SoundSession` over `tairix_audio::stream::ControlQueue`, one round
trip in flight), and the listing feeds the bar's volume signal and panel. A
change settled on the panel — a drag released, a key step, an unmute — is
asked with `ControlQueue::ask_confirmed`; once the trip that carried it lists
the default output sounding at that level, the session cues `VolumeFeedback`
from its own `PostedCues`, so the user hears the new level without the loop
waiting for the sound. The controls it puts back as it claims the room, and a
change made anywhere else, are not heard.

**The session remembers its user's controls**, in the `audio.*` keys of its
published settings document (`tairix_wallpaper::SoundControls`): each
endpoint's level and mute and the preferred sink and source, by location.
It learns only from a listing that shows the room as its own
(`ControlAccess::Own`), and only what the user's tenancy set — a level that is
the machine's baseline (`own_level` false) or a default inherited rather than
preferred is nobody's choice and is never written down. The listing that
first shows the room as its own puts the remembered controls back instead of
learning from it, because a room just claimed shows the baseline or another
session's leftovers. A level dragged on the bar's panel is remembered where
it settles; one changed elsewhere is remembered when the change is seen,
through the latest-wins publisher. An application's apply may not name the
`audio.*` keys (`merge_applied`): what the user set is the session's own
reading of the service, never a program's to plant.

**The session keeps its user's sound choices** — whether the desktop makes
sounds, the theme, how loud they are, and each event's switch and file — in its own *private*
app-data scope (`tairix_soundtheme::UserChoices`), which no other program reads: a file
is stored there by its path, and a path the user chose is theirs. Only what the
user set is kept, so the machine's sound document decides the rest. A store
that cannot be read leaves the machine's choices in force and is read again on
a growing one-shot deadline; no change is made over choices it was not read
for. The choices are handed to the cue authority while this session holds the
seat (`effects::Effects`), at bring-up, on taking the seat back after a switch,
whenever they change, and whenever a new authority announces itself through the
`CueAuthority` notice. Each chosen file is opened as the user, checked to be a
regular file within `MAX_SOUND_BYTES`, delegated read-only to the authority's
instance and closed on the session's sound-choices worker; the delegation names
the path, so a push the authority never took leaves nothing to leak when it is
made again. A file that cannot be handed over is stated and its theme's sound
plays meanwhile. The push itself is posted from the serve loop with a deadline
(`POLICY_ANSWER_DEADLINE_NS`) and collected with the session's cues on the one
wake their answers share, so nothing waits on the authority. A push the
authority had no room for, or did not answer in time, is tried again on a
growing one-shot deadline, from a quarter of a second up to eight; any other
refusal waits for the next change. An answer to a push made before the
authority last forgot this session's choices — a new instance, the seat lost
and taken again — is not taken for one made since, and a retry stands only
while a push is owed, so no deadline outlives its work.

The Settings application's Sound Effects pane reads and changes the choices
through the [pinboard rendezvous](./pinboard.md)'s sound requests. A file is
chosen in the session's own trusted picker, for the session itself
(`picker::Requester::Sound`): the picker concludes the pick on its own and the
session records the path, so the path never reaches the pane or the cue
authority, and the pane's call is answered once the picker closes.

## Resolving taskbar responses

A `tairix_taskbar::TaskbarResponse` flows out of `DesktopShell::handle` as a
`ShellOutcome::Taskbar` value. The shell applies what its own state suffices
for — a `WindowChosen` outcome raises that window through the `TaskBridge`,
popup-internal changes just re-present — and the embedder (the `Run` binary)
performs what needs capabilities the shell does not hold
(`AGENTS.md` §10, §16.5):

- a press on the leading strip slot (the autostarted **file manager**) is the
  file manager's own: its declaration asks for every click
  (`AppBarClick::Open`), so the press reaches it as its icon-bar default and
  it opens a window among the user's own files. The file manager never quits — its menu has no *Quit* row, and it refuses to run
  without the `--desktop` switch the session passes — and one that ends is
  started again on the reap (`FileManagerKeeper`), unless more than
  `FILE_MANAGER_RETRIES` of its runs in a row each ended within
  `FILE_MANAGER_STEADY_NS` of starting, judged from each run's own start
  however it was started, when it waits for the next folder or image opened
  on the desktop rather than repeat a start that fails. A folder or image
  opened while it is still starting is held, up to
  `MAX_HELD_FOR_FILE_MANAGER`, and handed to it once it can take it, never to a
  second. A session leaving starts none.
- `AppDefault { app }` and `AppMenuChosen { owner, item, revision }` —
  relayed to the declaring process through the route its declaration recorded
  (see *The icon bar*).
- `AppRaise { app }` — the session raises that application's most recently
  used window; an application with none reported nothing in the first place.
- `ShowWindowPicker { app }` — the session builds one thumbnail cell per
  window and hands them back to the bar.
- `LibraryLaunch { entry }` — a chosen library entry, resolved through the
  catalog and spawned (see *The program library*).
- `LibraryLaunchElevated { entry }` — the same entry, to run as an account
  that may do more: the session asks the console's authorisation broker for
  that account's password (see *Asking for an account that may*), naming the
  entry's `Run` binary, and the broker launches it once it is given (see *The
  program library*).
- `LibraryEdit(edit)` — a change the entry menu made to the account's own
  record of its library (see *The launcher's memory*).
- `CreateDesktopShortcut { entry }` — a link to that entry's bundle in the
  user's own `Desktop` folder (see *Desktop shortcuts*).
- `OpenLibrary` — the launcher opened, from its button or a lone tap of the
  Meta key; the embedder re-reads the stores so the listing is current and
  hands it the shelf.
- `LibraryDismissed` — surfaced for the embedder; the bar's own state is
  already up to date.
- `Wifi(action)` — what the Wi-Fi panel asked (see *Wi-Fi*).
- `SetDateTime` — the clock menu's set-time row was chosen; the session
  raises the Date & Time dialog when one is open, and otherwise asks for an
  account that may set the clock (see *Asking for an account that may*),
  because it holds no such capability itself.

The bar's **context menu** is presented by the presenter as its own small
rounded window (a third window beside the bar and popup).

The capsule's system quick actions (`plans/NEW-TASKBAR.md` T13) arrive as
the same kind of typed outcome — the bar decides nothing and holds no
authority for any of them:

- `OpenSwitchboard { section }` — both the capsule's own press *and* the
  menu's *System Monitor* row (→ `Resources`). Relayed to the live monitor;
  with none live the press is itself the demand for one, so an instance is
  brought up and the section held until its first publish proves it is
  listening.
- `AboutSystem` — the *About This System* row. The session puts up its one
  About window, an alert of its own carrying the About picture, which states
  the system's name and version and the machine's processors and memory. The
  three readings are taken once before the serve loop starts, so opening it
  reads nothing; asking again brings the open window forward with the
  keyboard rather than opening a second, and a reading the service refused
  reads *not measured*.
- `LibraryLaunch { entry }` — the *Task Shell* row, which reuses the bar's
  one launch path rather than inventing a second. The row is actionable only
  while the terminal bundle resolves in the catalog the session handed the
  bar, so choosing it can never ask for a program that is not installed.
- `LockSession` — raise the [screen lock](#the-screen-lock). Any unanswered
  prompt is taken down first: a question must not sit behind a lock where
  the user cannot see what they would be agreeing to. A lock that could not
  be raised says so rather than leaving the user believing the screen is
  secured.
- `LogOut` — abandon any prompt and any lock, then unwind through the one
  owner-checked session release.
- `ConfirmSystemPower { action }` — never acted on directly; it opens the
  confirmation prompt below.

### Confirming a power transition

Restarting or powering the machine off ends every task of every principal on
it, so neither may follow from a single click. The requirement is carried in
the *type* of the outcome — the bar can only ask for a **confirmation**,
never for the transition — so the session cannot apply one without asking
first.

`confirm::ConfirmPrompt` puts the choice in a window the **session** owns,
drawn with the shared `lib/controls` dialog and modelled on the trusted file
picker: one slot (a second request while one is showing is refused rather
than stacking a second prompt), a session-owned compositor window at one
deterministic spot clear of the window-cascade slots, and a typed conclusion
the embedder acts on once the window is already closed. The safe button
leads the action band and holds keyboard focus when the prompt opens, so the
answer a stray `Enter` gives is "no"; the confirming button carries the
danger role. Every path that is not an explicit confirmation — the safe
button, `Escape`, or a request the session had to abandon for a lock or a
log-out — concludes as a cancellation, so nothing irreversible can follow
from a prompt the user did not answer. A prompt that cannot be shown asks
nothing and relays nothing, and says so.

Only a confirmed answer is relayed, and it is relayed rather than performed:
`switchboard::relay_power` sends one `SwitchboardCommand::Power` to the
monitor service's authenticated command mailbox, which performs the
capability-gated `system_power` syscall under its own identity. The desktop
session deliberately holds no power authority of its own — it is the
largest, most exposed process on the seat — and a relay that could not be
made states why on `stderr` instead of leaving the user thinking the machine
is going down. See [Switchboard monitor service](./switchboard.md#power-transitions).

## Switching the theme

`set_theme(ThemeId)` and `register_theme(Theme)` are the session's
programmatic theme controls; the interactive light/dark switch is the Settings
Appearance pane, whose choice is adopted through the settings path and so
reaches the registry through `adopt_appearance`.
`set_theme` switches the registry and re-themes the taskbar in place; it
fails closed with `ThemeError::UnknownTheme` on an unregistered id, and
`register_theme` with `ThemeError::DuplicateId`, each leaving the active
theme and the taskbar untouched (`AGENTS.md` §5.4 / §2.9). An embedder that
switches the theme (through `DesktopShell::session_mut`) then calls
`DesktopShell::sync_background` and `present` to relay the switch to the
screen.

## Telling applications about their desktop

An application draws into its own frames, so it needs the facts the session
owns before it can draw them honestly: how large the screen is, what density
the desktop is at, which way round the theme's colours run, and what text it is
set in. All of them belong to the compositor — it owns the output it scans out
to, that output's `Scale`, and the active `Theme`, the user's text laid over it
— and `windows::desktop_info` reads them straight from it into one
`tairix_abi::desktop::DesktopInfo`. That single
definition serves both directions, so an answer and an announcement can never
disagree:

- `ShellWindowHost`'s `WindowHost::desktop` answers an application's
  `Connect`, which it makes before creating its first window. The record is
  read-only and carries no capability: the reply describes the caller's own
  seat, names no other principal's data, and grants no authority (`AGENTS.md`
  §5.2). A compositor whose output the record cannot describe — a zero-sized
  screen, a density outside the percentage the wire carries — refuses rather
  than answering with a guess (`AGENTS.md` §5.4).
- `publish_desktop` publishes the record on the `Desktop` system notice when
  any of it changes, so one publish reaches every subscriber whether or not it
  holds a window — an app closed to its icon-bar slot re-opens in the
  appearance in force rather than the one it last saw. Publishing the value
  already in force wakes nobody, so any path that *might* have moved it may
  call it. The interactive light/dark switch does: the session can re-theme its
  own surfaces, but an app's window is the app's pixels, so without the publish
  the desktop would
  switch and every open window would stay in the appearance just left behind.
  So does an adopted settings change, which is the other way the desktop's
  appearance moves — see below.

A desktop the record cannot describe is reported on `stderr` and nothing is
sent; each application keeps the last state it was given. See
[Variable DPI and UI scale](./dpi.md) and [Theming](./theming.md).

## The desktop's resolution

The desktop is drawn at the size the user's `resolution` setting names on the
output — the output's own by default — and the compositor resamples it onto
the output's unchanged mode (`plans/DISPLAY.md` D11). Outside a trial the size
converges on that setting: at bring-up, whenever an adopted settings change
moves it, and on resume, which then publishes the desktop record (one already
in force wakes nobody). Convergence waits while a settings publish is still on
its way to the store, and while the screen is locked or a screensaver is up:
their surfaces cover the size they were drawn at, so nothing is resized under
them. A resize re-lays the bar, the backdrop and its icons; refits every
window — fullscreen covers the desktop, maximised fills the work area,
restored is held inside the work area, shrunk only where it does not fit, and
a transient is moved back within reach at its own size, each application owed
the size it was given; takes down any menu chain or tooltip; holds the pointer
on the desktop; and publishes the desktop record, which carries the output's
size beside the desktop's.

A pinboard apply asking for a size other than the one the setting in force
draws is a **trial**; behind a lock or a screensaver, where the user could not
see it to keep it, it is answered `Busy` instead.
The session holds the call, draws the new size at once, and asks in a prompt
of its own, *Keep this resolution?*, counting fifteen seconds down on a park
deadline from the moment it is first on screen, with *Keep Changes* focused.
Its buttons, like the confirmation prompt's, arm `ALERT_ARM_NS` after that
moment, so a key or click aimed at what was there before answers nothing.
`Enter` keeps, and `Escape`, *Revert*,
the countdown, or a trial the session must abandon — switching user, logging
out, locking — revert. Keep merges the held request over the settings in force
by then and persists it under the held call, and the size stays drawn until
the store answers. A reverted trial answers the call `Errno::Declined`, and
convergence draws the settings' size again, then puts back every window the
trial's refit moved and nothing has moved since. While a trial or its kept
write is open, every other pinboard apply is answered `Busy` rather than
queued behind a question the user has not answered.

A key held when the keyboard moves to another window stops repeating there,
so the `Enter` that chose a resolution cannot answer its prompt.

Every change the session writes to the settings — an apply, a kept trial, the
backdrop menu's sort and arrangement, the remembered sound controls — is made
over the newest settings it has asked to publish, not the last ones adopted,
so one change never undoes another still on its way to the store.

Every session prompt — this one, the confirmation and the authorisation
sheet — opens at `shell::prompt_origin`: centred across the screen, a third of
the way down, and wholly on any screen it fits. The two-button prompts, this
one and the confirmation, are one `choice::ChoicePrompt`, drawn no wider than
the screen with their message wrapped to fit, so a small desktop at a large
scale strands neither button. The authorisation sheet is as tall as what it
asks.

## The clipboard

The session holds the desktop's one clipboard (`clipboard::SessionClipboard`):
one payload of at most `CLIPBOARD_MAX_BYTES`, either UTF-8 text or octets.

- **Only the window the user is working in may set it or read it.**
  `SetClipboard` and `GetClipboard` name the caller's own window, and the
  host refuses both (`PermissionDenied`) unless that window holds keyboard
  focus *and* is the window the seat last carried a key or a button press to.
  A window takes the keyboard just by opening, so focus alone would let a
  program the user has not touched read what was copied; a press is the
  user's own act.
- **The payload travels by shared memory the application grants.** To copy,
  the application writes the payload into a region it created and names the
  region and the length; the session maps it — as a region *that caller*
  delegated, so a handle naming another client's region finds nothing — copies
  it out once, and checks the copy (text that is not UTF-8 is refused), so the
  region changing under the check cannot pass anything unchecked. To paste, the application grants an
  empty region; the session copies the payload in when it fits and always
  answers the payload's kind and length, so a region too short is offered
  again at the stated length. The region's length is the kernel's record, never
  the application's claim.
- **A replaced payload is wiped**, and so is the last one when the session
  ends.

`tairix_window::clipboard::{put, take}` is the application's side of the
exchange, so every program copies and pastes through one implementation.

## Launch bookkeeping

The `launch` module owns the desktop's launched children. `LaunchTable`
remembers every child still running — its PID, the display label
diagnostics report it by, and the `Run` path it was spawned from (its
**attested bundle identity**: the desktop spawned the child itself, so no
window title or other app-controlled data is ever trusted for it,
`AGENTS.md` §23.1). `running_from` answers whether the desktop has a child of its own running
from a bundle (the monitor's relaunch check), and `bundles` names the launches
whose icon artwork is worth starting before a window exists; `window_of_pid`
(in the `Run` binary) finds the running app's served window through the window
engine's kernel-attested ownership records. It is **not** what names an
application on the icon bar: that is the kernel's attestation, above, because
a process another application spawned is the same application either way.
Asynchronous launch admits a child and returns its PID before the image
loads, so a load refusal surfaces as the child's reserved `LOAD_*` exit
status: the shared `reap_launched` drains every exited child in one wake,
reports each refusal on `stderr` named by its label (`launch_failure_report`
— fail loud, never fatal, `AGENTS.md` §2.24), tears down the child's
windows, and forgets the table entry.

### The launch argument vector

Every desktop launch is spelled through `launch_argv`, which names the
program's own path first and the caller's arguments after it. A program
reads its arguments from index 1 — index 0 is the program name its spawner
chose — so a launch that passed only its arguments would have its *leading*
one read as the program's name and never seen: the file manager's
`--desktop` role switch, the folder a desktop icon opens, the document an
icon launch names. One rule, in one place, for every launch site
(`AGENTS.md` §2.2).

## The RISC OS application registry

The `riscos` module is the per-user registry of RISC OS applications
(`plans/RISCOS-EMULATOR.md` §14 RO32): each application's folder, whether it
lies on the user's own storage — strictly beneath their home, by a path naming
no `.` or `..` — the filetypes it claims, whether it provides resources, and
what the user chose for it. `Registry` holds at most `REGISTRY_MAX` entries:
those this session saw, the most recently seen first, then those kept from an
earlier start, in no order the record keeps. Past the bound the least
recently seen holding no choice goes, and a sighting is refused only when
every entry holds one. Its record is kept in the session's private scope
through the launcher's own `RecordMemory`: the choices, and the user's own
applications, outlive the session; another's entry is kept only while it
holds a choice. One whose place is longer than a stored value holds is kept,
choices and all, for the session alone, so it never spoils a write of the
record.

- **Sightings.** A file surface that shows an application folder tells the
  session by the folder's location handle (`RiscOsApplicationSeen`), whose
  path the session learns from the kernel, never from the surface; the
  desktop pinboard sees its own listing's. An application elsewhere than the
  user's own storage is registered only when it is launched from the file
  surface or the desktop: a folder any other caller hands over
  (`HandOverTarget::Application`) runs as handed and registers nothing, so it
  is never seen and never becomes a document's claimant, and the refusal to
  register it is audited.
- **Its `!Boot`, as data.** Each entry's `!Boot` — the file RISC OS's HostFS
  answers to the name, exactly or else ignoring case and a filetype suffix,
  among at most `acorn::LISTING_MOST` of its folder's entries
  (`acorn::host_name_in`, the lookup the file surface and TAIRiX Bridge make)
  — is read on the file worker, a batch on the lane of each volume, and parsed
  through `lib/obey`'s read-only mode in a parser sandbox made for each batch
  and let go with it, never run. An application is forgotten when its folder
  has gone from a folder that is there; one whose volume is not attached is
  kept, claiming nothing, and read again when the mount table moves, as is
  one whose read was under way as it moved and finds the folder away.
- **Answers.** The file surface alone may ask which applications claim a
  filetype (`QueryRiscOsApplications`), answered by token to its own process;
  it and the handler alone may change the choices kept
  (`RememberRiscOsChoices`), a change naming only the choices it makes, the
  rest kept as the registry holds them, and a change made before the record
  is read is made again to what it holds once it is. Until the installed
  programs are known neither can be told, so a query, a sighting, a choice and
  a RISC OS launch are answered `Busy`, to be made again; a launch is answered
  so too until the record is read, so it runs with what the user chose rather
  than the defaults. A request refused for who asked — a caller that is not
  the file surface or the handler, a registered document or a registration
  from any other caller — and a folder handed as an application it is not, or
  to a bundle running none, are logged with the application the kernel
  attests and what it asked (`RISCOS_REQUEST_REFUSED`, event 20048); one the
  registry cannot answer — a sighting of a folder that is no application's,
  an unknown key, no room — is refused unlogged.
- **The handler.** The bundle that runs RISC OS applications is one whose
  manifest claims them and which is installed in a system store
  (`AppAssociation::runs_riscos_applications`): it is handed the folders a
  launch boots, so a claim a user's own bundle makes is a display hint only.
  A registered document (`HandOverTarget::RegisteredDocument`) is taken from
  the file surface alone, the one caller the registry's keys are told, since
  its claimant's folder goes on with the session's own authority.
- **Launches.** A launch of an application or a registered document
  (`HandOverTarget::Application`, `HandOverTarget::RegisteredDocument`)
  becomes a `LaunchAsk`: what it boots — the resources on the user's own
  storage outside the handler's documents folder, read-only, then a
  document's claimant, which is never also a resource — and what it runs. A
  folder is taken only where the place the kernel tells it is at bears the
  name handed and is an application's. `Launches` holds at most
  `LAUNCHES_HELD_MAX`, those whose folders are still being opened among them:
  the file worker opens what each boots, a part on the lane of each volume,
  the handler is started once they are open where none runs, and the launch
  is held until the handler can take it — it has pulled the last group and
  said it took it (`OpenTargetsTaken`) — then queued as one group of open
  targets, room for it made before anything is delegated. A launch not run is
  stated as the desktop's own refusal, wherever it was asked for.
- **From the desktop.** A RISC OS application the user runs from the desktop
  is first opened off the loop where it holds `!Run`
  (`document::open_application`): one holding none, or one nothing installed
  runs, is shown as the folder it is and registers nothing. One that holds
  `!Run` is registered by where the kernel tells it is and launched as a
  hand-over is. One that is not run — one run before the installed programs
  are known, or before what the user chose for RISC OS applications is read,
  among them — is stated as the desktop's own refusal, naming the
  application.

## Showing where a document lives

An application holding no filesystem capability — a document editor handed one
file — may ask the desktop to show the user where that file is
(`WindowRequest::RevealDocument`) without ever learning the path. It mints the
session a **location grant** on the document's own descriptor
(`fd_grant_location`, [system calls](../architecture/syscalls.md)), which opens
nothing, and names it with the window the request is about.
`ShellWindowHost::reveal_requested` decides, in this order:

- the window must be the caller's and the one the user is working in — it holds
  the keyboard and took the user's last key or button, a press on its close
  control included — or the request is refused, since it brings another
  window forward;
- the location is redeemed bound to the caller (`DocumentRelay::locate`,
  `fd_redeem_location`), whatever the answer, so a refusal leaves nothing
  pending; the kernel tells the path only to a reader of the user the
  descriptor reaches its file as;
- the path goes to the desktop's file manager as an ordinary path target,
  through the same launch funnel the desktop's own launches take, lent the raise
  a hand-over lends. The file manager shows a file named that way selected in
  its folder, bringing forward a window already showing it. With no file manager
  running the request is refused: the desktop spawns nothing on an
  application's behalf.

Every refusal is on the audit trail as `REVEAL_REFUSED` (20027), with the
caller and why. The editors' secondary press on a window's close button is the
first consumer ([TextEdit](textedit.md)).

## Ending the session

Every application the desktop starts is spawned `Anchored` (`APP_ATTACH`): it
joins the session anchored at the desktop, so the kernel ends it when the
desktop ends, however the desktop ends and however it was started
(`docs/src/architecture/sessions.md`).

A logout (`LogOut`, the seat's `EndSession`) or the session authority's `End`
does not exit at once. The loop enters a departure (`depart::Departure`):
every top-level window is sent `CloseRequested`, exactly as its close button
would, and the loop keeps serving, so an application can finish through the
window server it still has; a window opened meanwhile is asked in turn. The
session leaves once no top-level window is open or `SESSION_CLOSE_GRACE`
(5 s) has passed — the grace tightens the loop's park, so it is a deadline,
not a poll — and no screen recording is still being finished, which the
recording's own deadlines bound, so its recorder is never ended midway
through its file. It then fades out and exits, and the kernel ends whatever
did not close. A fault exit stays immediate.

## The Switchboard tray feed and hang detection

The taskbar's right-most capsule wears the signed-in account — the session
names it once at bring-up (`DesktopShell::set_account`) and the bar draws that
account's circular identity disc, the same one the login screen drew. The name
comes from `tairix_abi::ENV_SHOWN_NAME`, which login exports beside `USER`: it
is the account's *shown* name, so the desktop marks the person exactly as the
screen they logged in on did rather than deriving a mark from the login name.
The screen lock is headed by the same string for the same reason — it is the
login screen's own surface asking the same person. Behind the picture the
capsule is the Switchboard tray, rendering live state from two independent,
honest feeds (`plans/NEW-TASKBAR.md` T9/T10):

- **The published summary.** The `Run` binary spawns the Switchboard monitor
  service (`/System/Services/switchboard.app`, `SWITCHBOARD_RUN_PATH`) at
  bring-up as the logged-in user and binds the seat-scoped
  `SWITCHBOARD_ENDPOINT` beside the window and notification rendezvous. Each
  publish is attested against the caller's **own** launch record: the
  kernel-provided `call_peer_origin` pid must have an entry in the launch
  table, and that entry must name the service's bundle path — a foreign
  process, an orphan of an earlier session, or a hand-launched copy has no
  record of its own and is a typed refusal, stated on `stderr` and recorded
  in the system log, never rendered (`AGENTS.md` §5.4). The caller's *own*
  record is the authority, never the table's first entry for that bundle
  path: a session can hold more than one at once — an instance that exited
  but has not been reaped, or a replacement started over it — and a live
  instance must not be locked out by one of them. One monitor per session is
  instead enforced where it belongs, at the spawn: bring-up answers with the
  instance already recorded rather than starting a second.
  The decoded `TraySummary` reaches the capsule through
  `DesktopShell::set_tray_summary`, and a `NetworkReport` reaches the bar's
  network signal through `DesktopShell::set_network_report` under the same
  attestation. When the service exits, the reap path clears both feeds so the
  capsule falls back to calm and the network signal goes, rather than freezing
  a dead service's last reading.
- **The session's own delivery evidence.** The desktop is the one component
  that observes whether an app drains its window events: every app-ward
  event is a non-blocking mailbox send. To avoid flooding an app with a dense
  gesture it must then drain one sample at a time from a bounded mailbox,
  `pump` folds an adjacent run of one gesture over one window — motion and
  interactive resize by latest-wins (a position and a geometry are both
  level-triggered, and a resize outcome is forwarded by reading the window's
  *current* extent after the whole batch has been applied, so every earlier
  sample of a run would carry the size the last one settled on) and wheel
  scroll by summing a run in one direction (a delta is additive, and a
  reversal ends the run) — while ensuring every sample still drives the window
  manager's own hover and drag state. A `ResizeEnded` is the settle the app
  must witness, so it ends a run rather than joining it. The production event
  sink folds each outcome into the `vigil::HangTracker` — an owner whose sends
  come back refused as the kernel's transient `WouldBlock` back-pressure
  signal continuously for `UNRESPONSIVE_AFTER_NS` (4 s) is flagged *not
  responding*, one accepted delivery clears it, and a reap forgets it (a dead
  app is not a hung app,
  and a recycled task id starts clean). No heartbeat is fabricated and no
  kernel query pretends to know. The loop drains the sink's change latch
  once per wake into `DesktopShell::set_tray_unresponsive`, which drives the
  capsule's danger state.

Both shell feeds re-present only when the capsule actually changed (the
bar's drained repaint latch), so an unchanged keepalive republish costs no
frame.

### Attesting the session to its monitor

A successful publish is answered with `encode_publish_reply`, carrying this
session's own `ProcId` — the identity the kernel attests to the process
itself (`tairix_rt::self_origin`), read once at bring-up and reused, never
re-derived a second way. It is the very reading the window server is
constructed with, so the identity a client learns from its `Create` reply
and the one the monitor learns here are the same one. That reply is how the
service learns the one identity whose commands it will accept, so the
reverse direction is authenticated too rather than trusted. A **refusal**
stays the plain status frame: an unattested caller learns nothing about the
session it failed to reach.

### The two owner-directed requests

Beyond publishing, the monitor's panel acts on *other* processes' windows,
and the session is the only component that may. Both requests are attested
exactly like a publish (the kernel-attested `call_peer_origin` pid against
that caller's own launch record) and then validated against what this
session can actually see (`AGENTS.md` §5.4):

| Request | Authorised against | Effect |
|---|---|---|
| `ActivateOwner { owner }` | the live window registry — the owner must hold a served window on this seat *now*, resolved through the window engine's attested ownership records | raises that owner's front window through the session's one focus/raise path |
| `RestartOwner { owner }` | the launch table — the owner must be a child this session itself spawned, so its bundle is the *attested* one it was launched from | re-launches that bundle through the session's one attested spawn-and-record path |

An owner this session cannot act on — an unknown or stale task id, a window
it does not serve, a process it did not launch — is `Errno::NotFound`,
stated on `stderr` and never guessed at. No refusal mutates the model, and
neither request adds a second raise or launch route: both re-enter the ones
the taskbar and launcher already use (`AGENTS.md` §2.2).

### The command mailbox the session sends on

The session sends to the instance's own mailbox,
`command_endpoint_for(<the service pid the launch table holds>)`, as a
**non-blocking** send — the desktop loop never blocks or spins on a panel
that is slow to drain (`AGENTS.md` §2.23). The send makes exactly one
attempt and answers whether the instance took it, and a refusal is reported
on `stderr` with the kernel's own reason: `WouldBlock` is back-pressure
from a mailbox the monitor has not drained, while `NotFound` is an instance
that has exited or has not bound its mailbox yet, and the two must not be
confused for one another. Three commands travel it, beside the `Power` relay
above:

- **`OpenPanel { section }`** — the capsule gesture. The bar decides the
  section (a quick press its running-task list, a press held past the bar's
  long-press threshold its recovery list) and emits it as
  `TaskbarResponse::OpenSwitchboard { section }` already spelled in the wire
  vocabulary (`switchboard_ipc::CommandSection`); the session relays that
  choice unchanged, so the section a user asked for is never re-decided a
  second time and there is no second section vocabulary to keep in step.
  A press is **never lost**, whatever state the
  service is in. With no instance live the press is itself the demand for
  one: the session revives the service through the same bring-up path and
  holds the section as *one* pending open — replaced, never queued — which
  is delivered on that instance's first publish (the proof it is up and
  listening) and cleared, so it is never re-sent on a later publish. An
  instance that is live but has not yet *bound* its mailbox refuses the
  send, and the press is held exactly the same way rather than dropped:
  this gap is real and wide, because the launch table names the service
  from the moment it is spawned while the process binds its mailbox only
  once its bundle has loaded — whole seconds on a cold boot, precisely when
  a user is most likely to reach for the capsule. Holding the gesture costs
  no retry loop: the instance's own publish, which it can only make once it
  is up, carries it through. A pending open the mailbox refuses through
  back-pressure is put back for the next publish rather than dropped.
- **`SeatReport { report }`** — the unresponsive-owner view of this seat,
  from the session's own delivery evidence above. It is sent **only when
  the tracked set actually changes** (the vigil's change latch, drained
  once per wake), never per frame and never polled. The report carries the
  truthful `total` count even when more owners are hung than a frame can
  name: the id list is bounded by `SEAT_REPORT_OWNERS_MAX`, so the monitor
  sees an honest count alongside the ids it can act on rather than a
  silently truncated one.
- **`OwnerBundle { owner, bundle }`** — which application bundle one window
  owner was launched from. Only the session knows it: the kernel's process
  record carries a name and no image path, and the launch that produced the
  process is the session's own. The monitor draws the named application's own
  icon against that process's rows instead of one generic executable glyph for
  every row.
  - **Reported per owner as the application strip changes**, not as a whole
    roster per frame: the strip is re-resolved whenever a window opens or
    closes or an application declares, so `OwnerBundleGate` tells the live
    instance only what is new, forgets an owner that leaves the strip, and
    tells a *different* instance everything again (a monitor that has just
    started holds no roster and nothing else would ever tell it).
  - **Nothing is told until the instance has published.** An instance exists
    from the moment it is spawned but ignores every command until its own
    first publish has attested the session, so a roster sent into that gap is
    taken by the mailbox and dropped unread. The publish is therefore what
    both attests the instance and sends it the roster it needs, rather than
    the roster waiting for the next window to open or close.
  - **Keyed by the owner's kernel-attested `ProcId`, never its numeric pid**,
    which the kernel reuses — a recycled pid would hand a stranger's process
    the icon of the application that held the number before it. A refused send
    leaves the owner untold, so the next strip change carries it: no retry
    loop, and no lost fact. A directory the fixed-width frame cannot carry
    (`OWNER_BUNDLE_MAX`) is not sent at all, because a truncated path would
    resolve to somebody else's bundle; that row then draws its class icon.
- **`FrameReport { report }`** — what the last composited frame cost, read
  straight from the compositor's own per-frame counters
  (`Compositor::frame_stats`). The session is the only party that can count
  it: the monitor samples the kernel, which knows nothing about pixels. It is
  sent on the same discipline as the report above — only with a live consumer
  and only when the counts changed — and a refused report is simply dropped
  rather than owed, because the next frame carries a fresher one. Nothing
  about it blocks or retries on a frame path. See [the Desktop
  block](./switchboard.md#the-desktop-block).
  - **Rate-limited, because this is the one report whose content churns at
    frame rate.** A change gate alone cannot quieten it: a pointer crossing
    bare wallpaper redamages the rectangle the cursor leaves and the one it
    arrives in, and those overlap by a different amount each frame, so the
    counts differ from the previous frame even though the desktop did nothing
    new. `FrameReportGate` therefore holds the send to at most one per
    `MIN_FRAME_REPORT_INTERVAL_NS` (250 ms) — the Resources page is read at
    human speed, and without the limit simply moving the pointer cost the
    monitor half a core rebuilding its model per frame.
  - **Still not polled, and nothing is lost.** A change the limit holds back
    tightens the session's own park to the moment it may go out
    (`FrameReportGate::park_deadline_ns`, folded through the same
    `park_within` as every animated surface), so a desktop that goes quiet
    mid-motion still reports its idle frame once and then arms nothing. A
    held-back report is always **re-read** rather than replayed: what goes out
    is the frame on screen at that moment, never the stale one it was
    holding.

## Publishing frame accounting to the System Information API

The report above is a **push to one reader** — the desktop's own monitor —
and reaches nothing else. Anything else that wants to know what the desktop
is repainting (a system monitor, `sysinfo frames`, a QEMU regression gate
asserting that a hover repaints a control rather than the screen) has no way
in, because the counters live in this process and the kernel every other
`sysinfo` query reads knows nothing about pixels.

So the session also publishes the compositor's cumulative
`DesktopFrameTotals` to `sysinfod`, which retains it against this process's
kernel-attested identity and serves it under `CAP_SYSINFO_GLOBAL`
(`docs/src/abi/sysinfo.md`, `plans/FIX-DESKTOP-SPEEDUP.md` A.4). The
submission is a process describing itself: it grants nothing, reads nothing,
and needs no capability.

`FrameStatsPublisher` is a separate gate from `FrameReportGate` because their
rules differ in kind. The monitor must not be told about the frame in which
it drew itself — measuring its own act of displaying would re-excite another
report for ever — whereas the retained accounting is a truthful count of
every frame the desktop composed, the monitor's own included. Nor does the
publisher read the monitor's liveness: a reader may arrive at any time, so
the figures are worth retaining whether or not one exists yet.

What the two gates share is the shape that keeps them off the frame path's
critical work: change detection by comparison, one attempt per
`MIN_FRAME_PUBLISH_INTERVAL_NS` (250 ms), a refusal dropped rather than
retried in place, and a held-back change tightening the session's own park
(`FrameStatsPublisher::park_deadline_ns`, through the same `park_within`) so
a desktop that goes quiet mid-gesture still publishes its final figures once
and then arms nothing. A desktop that has composed no frame publishes
nothing at all: the empty epoch is what the service reads as a withdrawal,
so sending it before there is an entry to withdraw would spend a hand-off
to say nothing.

**Neither gate ever waits for the service.** This runs at the end of the
compositor's own wake, and `ipc_call` parks the calling task off the run queue
until the far side replies, so a report here was a stall the user saw: the two
publishers together made up to eight cross-process round trips a second
through a gesture — measured at 5–39 ms each in the aarch64 hover vertical,
several whole frames apiece — and every application blocked in a window call
waited behind them. Both now hand the submission over
(`tairix_rt::submit::Submission`, `call_post`) and collect its verdict on a
later pass (`call_reap`), so the figure the service holds is still only ever
one it accepted, and the wake that collects it is the same one the rate
limiter already armed. A submission still outstanding when the next is due is
refused rather than queued, and its deadline retires it, so a wedged
`sysinfod` costs a restated figure and never a frame.

## When a served window is shown

A served window's pixels are its application's, so between the create and the
application's first present there is nothing of the application's to put on
screen. The window therefore opens **off screen and holding no pixels**
(`Compositor::add_unpresented_window`, reached through
`DesktopShell::open_unpresented_window`), and `FrameShow::window_presented`
maps it — show, raise, focus — on the never-presented → painted transition,
*before* the frame is composed, so the `WINDOW_SHOWN` witness still follows
pixels the display actually took. While the seat is held it is shown beneath
the window holding the keyboard instead (`DesktopShell::map_window_behind`),
which keeps it. Its taskbar entry is added at open, so an
application slow to render is listed, retitleable and reachable while it gets
ready; what it is not is visible.

Every app presents immediately after it creates its window, so for them
nothing about the timing changes. What it fixes is the application that
deliberately does not: `view` launched on its own asks the session's trusted
picker for a document first, and mapped at create it flashed an empty window
and left it sitting behind the chooser for as long as the user took to choose.

The never-presented state is tracked distinctly from "awaiting pixels again"
(`FirstFrame::Unpresented` versus `Awaited`), because they are different
situations: `Awaited` is an *already-mapped* window whose pixels memory
pressure took back, and it may well be one the user minimised while its
application carries on painting a clock or a progress bar. A blanket "show on
present" would un-minimise it. There is no opening fill for a top-level window
any more; an app-owned *popup* keeps one, because it is placed on its parent's
client and shown at once by the user's own gesture.

## Where a served window opens

An application never chooses its own position. `windows::placed_outer` is the
one placement rule: it takes the next slot of the diagonal cascade
(`windows::cascade_origin_for` — `CASCADE_ORIGIN` stepping by `CASCADE_STEP`,
wrapping after `CASCADE_WRAP` so late windows never walk off screen) and pulls
the whole decorated rectangle onto the **work area** — `work_area_excluding`,
the screen less the taskbar's band, the same rectangle a maximize fills, so
the two agree on what is reachable. `ShellWindowHost::window_opened` calls it,
and so does the QEMU verticals' host-side reconstruction of where a window
sits, so a scripted click and the guest can never disagree.

The cascade slot is a preference, not a placement. A window big enough to
overhang it from that slot would otherwise open with its right and bottom
edges off screen or behind the bar, where the pointer cannot reach them — the
invisible resize edges among them, which is what made resizing look broken on
every window after the first on a small display. The clamp runs once the
decoration band is on and the outer rectangle is therefore known, so it
measures the real window rather than re-deriving the frame's insets
(`AGENTS.md` §2.2); a slot that already fits moves nothing and marks no
damage. A window larger than the work area in an axis is pinned to its start,
so the title bar and the leading edge stay reachable whatever else is not.

## The app-ward hold-back

A refused send is **owed**, not lost. Back-pressure says the app is behind,
not gone, so the session keeps the event and delivers it when the app
catches up (`holdback::HoldBack`). Dropping it would cost the app something
it cannot re-derive: a `Resized` it never sees leaves it laying out and
hit-testing at a size the compositor no longer uses, and a lost
`FilePicked`/`PickCancelled` strands that window's one pending pick for the
rest of its life, because the engine clears the pick only once the
conclusion is *accepted*.

- **Parked, never polled.** The first debt to a destination arms a
  `WaitSourceKind::PortRoom` member on the app's own event port — the
  send-side twin of the `Port` member, admitted by the send authority
  `ipc_send` itself checks. The app's own drain frees a slot and the kernel
  wakes the session, which sends what it owes; the member is dropped the
  moment the destination owes nothing. The desktop never spins on capacity
  and never blocks on an app (`AGENTS.md` §2.23, §4).
- **The session's own budget is back-pressure too.** A send refused
  `LimitExceeded` — the session's IPC budget spent on what other apps have
  yet to take — is held the same way, on the same room wake, and counts
  nothing against the app: the kernel wakes a `PortRoom` member short of
  budget when any app takes one of the session's messages. A send the kernel
  had no memory for is held too, with no room wake, which would fire at once,
  and nothing against the app; a flush one `IPC_MEMORY_RETRY_NS` pause later
  offers it again, since nothing wakes for kernel memory.
- **Order is the app's, not the mailbox's.** A destination already owed
  something takes the next event unsent, so nothing overtakes what is
  queued. Queues are per `(destination, window)` and a flush serves an
  owner's windows round-robin, so one window's backlog cannot starve a
  sibling's resize.
- **Folding by what the quantity means.** A state edge (`Resized`,
  `CloseRequested`, `FramePresented`, `FramesOffered`, `FramesTaken`) is a value
  the app converges on, so a later one replaces the held one where it stands and
  a window owes at most one of each. The keyboard's going (`Focus`) lets go of
  every key held, so it is read behind each pressed before it: it withdraws what
  of `Focus` is held and joins the back, and its coming again, which does not
  unsay it, only the coming before it. Whether the window is on show is one value two
  kinds of event tell (`Minimized`, `Shown`), and its pixels' release
  (`ContentReleased`) and the redraw asked for after it (`RedrawRequested`) are
  read in turn, so each of those withdraws what it supersedes and joins the back:
  what was told last is read last, and a release takes with it the redraw asked
  for before it, which there is nothing left to draw in. A position is
  level-triggered (newest wins) and a wheel run is additive (a reversal ends
  it) — the same rule `pump` applies live, from the one shared predicate. A
  carried drag's report and a save's offer are numbered, so the newest of a
  run wins too; a save offer's end, which carries where it was dropped,
  withdraws the offers still held and an earlier end that only left, a drop's
  end an earlier drop's too. Desktop items and the file among them are offered
  as a pair, so a run of offers folds each kind to its newest; an items
  offer's end takes the ends held before it as a save offer's does, and one
  that only left every offer held since the last drop, so items carried back
  and forth over a window that has stopped reading cost it one end. A drop
  takes every offer before it but the one it is of, numbered as it is, which
  the window may answer as late as it reads it and reads the drop by. A locked
  pointer's motion sums, as a wheel run does, and a pointer lock's start or
  end takes the one held before it, joining the back so it follows the motion
  of the lock it ends: a window that toggles its lock without draining owes one.
  Everything else — keys, buttons, the pick conclusion — is owed in full.
- **Bounded, and shedding only what can be shed.** `HOLD_BACK_CAPACITY` (64
  per window) is what stops an app that never drains from making the desktop
  hold memory on its behalf: a security bound, not a capacity to scale
  (`AGENTS.md` §24.4). Overflow evicts the oldest *input* event, never the
  end of a press a window holds (a key's or a button's release, or the cancel
  that took the pointer's): a held press is shed together with its own
  release, so an app learns of neither rather than holding a press for ever,
  and alone where a cancel follows it, since the cancel also ends every press
  the window was told of before. Folding leaves at most five state edges, the
  keyboard's going and its coming again, one word of its being on show, one
  release and one redraw, one
  pick conclusion (a window has one pick at a time), one authorisation's, one
  tool-window move's end, one pointer lock's start or end, the ends of presses
  already delivered, and of a save offer's ends and an items offer's each one
  that only left, a later one superseding it, and one drop's with the one
  offer it is of, never shed ahead of it, which only a later drop takes, since
  a window has every event held before a drag's offer by the time it can
  answer it. A key or a button is down at most once, so those ends are at most
  one per key and button: where they alone fill a queue, each further one is
  held beyond the bound rather than leave a key down, and the keys and buttons
  a seat has bound that in turn.
- **A dead owner owes nothing.** A send that answers `NotFound` discards
  everything held for that owner and tears its windows down, exactly as a
  refused direct send does; a reap does the same. Any other refusal no wait
  lifts gives that one event up, and says so on `stderr`.

## Presenting the taskbar through the window manager

The taskbar paints a *rectangular* `tairix_raster::Surface` and the window
manager composites and rounds windows; neither depends on the other
(`AGENTS.md` §17.4). `TaskbarPresenter` is the session's glue between them.
Given a `&mut tairix_wm::Compositor` and the taskbar's own
`tairix_taskbar::TaskbarRenderer` (which holds the across-frame glyph cache),
`present` paints the bar and, while the program-library popup is open, its
panel, and presents each as a compositor window:

- the bar is placed at `BarLayout::bar`'s origin as a surface that rounds
  itself, `Corners::painted(BarLayout::corner_radius)`: the radius is the
  silhouette its frost follows, and the compositor never cuts the arc the bar
  already drew. It casts no shadow — it sits on the desktop rather than over it;
- while the launcher is open its panel is placed above the bar where its
  motion stands (`LibraryLayout::placed_at`), rounding itself at its
  `corner_radius` and casting a shadow; once closed it is moved and faded with
  the pixels it has, catching no pointer, until its departure ends — or a
  window taking the screen ends it — and is then removed. A present that owes it
  nothing while its motion stands where it was last placed lays nothing out;
- the notification popover (`NotificationsLayout`) is presented exactly so,
  rising with its first card and sinking away with its last;
- the hover window picker, the Switchboard capsule's instrument readout, the
  volume panel and the network readout are placed at rest while each is open
  (`PickerLayout` / `ReadoutLayout` / `SoundPanelLayout`), and each window is
  removed the moment its surface closes.

Every one of them is placed asking for the theme's `chrome_backdrop_blur`,
because each is drawn on the session's floating ground — as is every surface of
an open menu chain, which `DesktopShell::present_menu_chain` reconciles rather
than the presenter ([menus](menus.md)).

`present` repaints **only what the taskbar owes**. It takes the
`tairix_taskbar::TaskbarRepaint` that `DesktopShell::present` drains from the
model, which carries one `Repaint` account per surface, and brings each surface
up to date with what its account names. Two things override an empty account —
a surface that has no window yet is always painted, so the first frame puts
everything on screen, and a change of desktop density repaints everything,
because every rectangle owed was measured at the old density and the scale
belongs to the output rather than to the taskbar model.

**A surface already on screen keeps its pixels and is repainted only where it
owes them.** The presenter hands the compositor a *paint* over the window's
retained buffer (`Compositor::repaint_window`) rather than a freshly rendered
surface, so the compositor marks the rectangles that were painted instead of
the window's whole bounds — the same treatment `present_menu_chain` gives a
menu plate. That is the difference between a 40 × 40 slot taking the pointer's
wash costing its own 1600 pixels and costing the bar's 40 560, each composed
over its frost again. The renderer re-derives its whole recipe
under each rectangle as a clip (`tairix_controls::damage::paint_parts`), so a
scoped repaint lands exactly the pixels a whole paint would have laid there and
there is no second "paint just this control" recipe to disagree with the first;
a window whose extent no longer matches the layout is repainted whole into a
buffer of the new size, since a buffer of the wrong size has nothing for a
partial paint to keep.

The presenter owns only the compositor `WindowId` tokens it minted — the
taskbar model, the renderer, and the compositor are the embedder's, so the
session composes the GUI crates without owning the window-manager handle. It is
total and fails closed (`AGENTS.md` §2.9): a paint whose pixels cannot be
allocated leaves the on-screen window untouched rather than blanking the bar
*and keeps what that surface owed*, so a refusal can never report a stale
surface as current; a window the compositor no longer knows is re-created on
the next present; and `teardown` removes every window so a session shutdown
leaves nothing orphaned.

## Fading the desktop in and out

The login screen fades to black and exits, so the screen a session inherits
is already dark. `ScreenFade` fades the desktop up out of that black rather
than snapping it on: it starts the compositor's [screen
reveal](wm.md#screen-reveal) at `0` and walks it to `u8::MAX`. Logging out
and stepping aside for another account run the same fade the other way, so
the desktop dissolves into the black the login screen appears out of — the
seat is handed on cleared, and the two ends of the switch meet on the same
colour rather than one of them cutting.

The span is the active theme's own `SessionFade` duration, read off the
compositor's theme, so no timing is spelled in the session. Motion state is
the shared `tairix_theme::Fade` and nothing else, which is what makes the
degenerate cases free of any branch here:

- **Reduced motion** answers a zero duration, which starts settled. The
  desktop is simply fully revealed — or simply black — on its first frame:
  no extra present, no timer.
- **A clock that jumped backwards** settles rather than stalling.
- **A fade turned around** picks up the strength that is actually on
  screen, so a log-out chosen while the desktop is still revealing dims
  from where it had got to rather than flashing bright first.

The screen is held at black through what is left of bring-up once it is the
session's (`ScreenFade::dark`), and the reveal begins as the serve loop does: the
span is wall-clock, and a fade begun over the rest of bring-up would spend its
first steps on frames nobody drew. That dark is what a login waits for, so little
is left for it (*Ready before its screen*, below).

It is driven by the run loop's existing park, never by a frame timer. Each
wake steps the fade to the current instant, and the park the loop was
already going to use is shortened to its next frame — `park_within` is the
one fold both this and the lock screen use, so the two cannot round a
deadline differently. **With nothing animating the park is byte-for-byte
the value the loop already carried**, so an idle desktop arms no timer at
all.

Time alone drives it: reaching the end of the span puts the screen at that
end and settles, whatever became of any frame presented on the way. A
display that refuses a present mid-fade therefore cannot strand the desktop
part-lit, and nothing retries.

### Departing, and coming back

The departure cannot ride the serve loop, because it has to *finish* before
the seat is given up. Nor may it park on the session wait-set: the sources
it is no longer serving would report ready on every re-park and spin a core
through the whole fade. `fade::fade_to_black` drives it instead — take the
ring's latches, present a frame, sleep to the next one on
`tairix_rt::park_ns` (the runtime's off-CPU timed park), step, repeat —
bounded by the fade's own span. A latch taken during the fade still finishes
the window presents it put on screen (`SessionWindows::take_latches`), since
the ring goes with the seat. A refused present stops the dim where it got to;
the seat is handed on cleared regardless, so the screen still ends black.

`SeatDeparture` and `SeatReturn` fix where the two fades sit in a user
switch. Going out: `fade_out`, then `suspend`, then `release_seat` — the dim
runs only after the authority *accepted* the step-aside (a refusal must leave
the screen exactly as the user left it) and while the seat and frame ring are
still up, so nothing is cut off mid-frame. Coming back: `acquire_seat`,
`query_output`, `reconfigure`, `publish_desktop`, `fade_in` — the serve loop
draws from there, its first frame the first of the fade, so a resumed session
appears out of black exactly as a fresh one does, and a frame the display will
not take yet is owed like any other. With no
output connected, or one that moves before frames reach it, the session comes
back foreground and dormant, its desktop record published, and follows the
next announcement of the output.

### Ready before its screen

A desktop the login service starts while its login screen still fades
([The graphical round](../userland/login.md#the-graphical-round)) takes the seat
last (`Seating`). Given the seat but not yet holding it, it may ask the display
service what the output runs, and so has everything its first frame is drawn from
made before it is called: the wallpaper asked for, the stores read, its workers
started, the shell and the
compositor laid out for that screen, the user's settings in force, and the text it
drew provisionally asked for. The stores and the settings are each read on a thread
of their own (`ReadAhead`), so their disk is waited for beside the rest. Only what the
seat's holder alone
may do is left for the dark: taking the lease and the display's frames, presenting,
and binding the seat's rendezvous.

- **The wallpaper first.** Reading and decoding it takes longer than all the rest
  together, so it is asked for as soon as the screen's size and the settings that name
  it are known, before there is a desktop to draw it on (`Wallpapers::foresee`). The
  desktop then asks for what it wants as ever, which is that unless something moved.

- **The output is read again once the seat is held.** One that moved since — a
  monitor plugged in meanwhile — goes through the one re-lay a resume and a change
  of mode use.
- **Whatever landed meanwhile is on the first frame.** A wallpaper ready before the
  screen shows anything is simply there: nobody has seen the plain ground it would
  dissolve from.
- **Any other start takes the seat first**: a desktop run by hand from a text login,
  one the display service will not answer yet, or one with no output connected.
- **Let go uncalled, it leaves** having held no seat and shown nothing.

### The visible witness

Reaching full strength is announced as `DESKTOP_REVEALED`
("desktop fully revealed on screen"), once each time the desktop arrives — at a
login, and when a session is brought back to the screen — after a present that reached
the display. It carries how the desktop came up: `frames`, the steps of
the reveal and the backdrop's dissolve that reached the display,
`longest_us`, the longest any of them was waited for, `longest_from_us`, how far
into the arrival that wait began, `dark_us`, how long the screen was the
session's and black before the reveal began, and `papered_us`, how far into the
arrival the wallpaper came, zero where it was there from the first frame. It marks the
desktop
*visible*, which "a frame was presented"
no longer does: every frame before it is black to a degree, so an observer
keyed on the first present cannot tell a revealing desktop from a blank
screen. Under reduced motion the first frame is already at full strength
and the witness lands there, so a consumer waiting on it never waits for a
fade that will not happen. It is said once an arrival, and a fade
heading for black never says it at all: it reaches black, not visibility.

It also waits for the desktop's **first backdrop**. The wallpaper is read and
decoded on a worker thread, so the frames before it lands carry the fallback
colour where the user's picture belongs — which is no more "the desktop" than a
half-faded frame is. `ScreenFade::set_awaiting_backdrop` holds the witness until
that first preparation resolves (installed, refused, or never wanted) **and**
until the picture it installed has finished dissolving in, and the frame that
carries that is the one the witness follows.

Its id and message are defined once beside the reveal and imported by the
desktop QEMU verticals, which gate their screendump on the rendered text,
so emitter and consumer cannot drift.

Emitting it needs `CAP_LOG_EMIT`, which the bundle's manifest requests and
the interactive-account ceiling carries, so the intersection keeps it. The
same grant is what finally lets the session's cache ledgers reach the log:
they were wired to it long before any account could hold it, and were
silently discarded until now.

### Each icon-bar action the session relays

`APP_BAR_RELAYED` ("icon-bar action relayed to its application") is emitted
once per relay, naming the target's opaque `ProcId` and whether the action was
the slot's `default` or a `menu` row. It exists because the count of relays a
*single* gesture produces is a fact the bar's own state cannot answer: the
router reports one action per press, so whether a press arrived twice shows up
only here. It names no pointer position and no key, so it carries no input
content.

### Each served window's own visible witness

`DESKTOP_REVEALED` says the desktop is visible; `WINDOW_SHOWN` ("served
window first frame on screen") says one *application's* window is, naming it
in a `window` field. It is emitted from the same place and
for the same reason: after a present that reached the display, because until
that frame lands nobody has seen the window.

The session is the only component that can say this. An application learns
that its present was *accepted* and the compositor that a frame was
*composed*, but neither sees a composed frame reach the display. Nor can an
observer of the window channel work it out: a present, a backdrop-blur
change, a retitle and an icon-bar declaration all answer with the same
four-byte status reply, so "the reply after the create is the first present"
is a guess about how many requests an application happens to make — and, on
a shared rendezvous, about the other clients too.

A window is announced only once its own first present has landed. Before that
it is not on screen at all — the session has no pixels of the application's to
show, so it does not map the window — and `SessionWindows` tracks each window
as unpresented, then painted, then shown, with only the painted → shown step
announcing. A refused present maps nothing and announces nothing.

And only for a frame the desktop's own drawing has settled in. A window's first
frame is often the first to draw its title, whose glyphs may still be fetched
from the font service (the desktop draws them provisionally rather than wait),
and the first with it in front, which starts its shadow and the shadow of the
window it displaced easing between their levels. A frame drawn mid-way through
either is a transition, not the window as it stays, so `WINDOW_SHOWN`,
`WINDOW_RETITLED` and `WINDOW_SIZED` are all held while any text the desktop
drew is waiting to be fetched, a fetch is out, or what one brought has yet to
be laid out again, and while any shadow is part-way between its levels. The
glyphs landing and the shadow's last step each repaint, so the first settled
frame always follows and carries what was held.

Once, and once again after a release. Releasing a hidden window's content makes
the record's claim false — the window composites as an empty plate, so nothing
of the application's is on screen — so `SessionWindows::content_released` puts it back
to awaited and the frame that brings its re-attached pixels back announces it
afresh. Without that, a window released and never re-presented (an application
that ignores its redraw) would still read as shown.

Two readers depend on it. A user diagnosing an application that launched but
showed nothing can tell "never drawn" from "never launched". And the icon-bar
QEMU vertical gates both its screendumps and its bar gestures on it: a create
reply would say only that the window exists, which is too early to photograph
and too early to click.

Counting its occurrences also fixes the **order** windows opened in, which is
what lets a vertical reconstruct where a later one was placed: the cascade slot
a window lands in is a function of how many opened before it, so a gesture into
the third window is aimed from a slot only a script that waited for the first
two can name. The three-principal hand-over vertical
([apps](apps.md#rendering)) counts it to know the viewer's window, cascaded
over the manager's, is on screen before it raises the manager's again.

### And a later frame's: the window's new title on screen

`WINDOW_SHOWN` speaks for a first frame only. `WINDOW_RETITLED` ("served
window title on screen") is emitted, naming the window, after a frame carrying
a new title the application gave a window already on screen reached the
display. The title bar is the session's own furniture, so the session alone
knows when a retitle is drawn. A retitle before the first frame, or before the
frame that shows a released window afresh, is covered by that frame's own
witness; a burst of retitles between two frames is one announcement; and a
hidden window's retitle is announced by the frame that shows it again.

Because an application's requests are served in order, a frame carrying its
new title also carries everything it presented before asking for it. That is
what makes the witness a later frame's: Settings retitles to the pane on show
only after presenting that pane, so the Settings QEMU vertical gates each
per-pane dump on it.

### And a size state's: the window on screen at the state it was given

`WINDOW_SIZED` ("served window on screen at its new size") is emitted after a
frame reached the display showing a served window at the size it was last
given, whether the application asked for the state, the user chose it from the
title bar, the user settled a drag of its edge, or a desktop resize refitted it.
It names the `window`, the `state` (`restored`, `maximized`,
`fullscreen`), the client `width` and `height` the state gave, and the `path`
the frame reached the display by: `composited` in software, `layered` as a
stack of hardware layers, or `promoted`, the fullscreen window alone — the
layer engine's one layer, or the whole of a frame the display draws in place.
The path is the compositor's own record
of what it did with that frame (`Compositor::presentation`), never an
assumption.

The window manager applies a state at once, but the pixels at the new extent
are the application's, so the witness waits for the frame the application drew
at that extent: until then the display still shows the frame drawn at the old
size, and a record claiming fullscreen over it would be false. A burst of
changes between two frames is one announcement, of the state it ends in, and
nothing is announced for a window the displayed frame does not carry, such as
one beneath a promoted fullscreen surface. The `WinterSun` client QEMU vertical
gates each size-state dump on it and holds the pixels to the path it names.

### And its leaving: the window let go

`WINDOW_CLOSED` ("served window closed") is emitted once the window manager
has let a served window go — closed by its application, torn down with its
parent, or ended with its process — naming the `window` and, where the
session has read it, the `caller` its manifest attests. From then on the
window takes no input and no frame composed draws it.

An application forgets a window as it asks for the close, but the session
serves the close in turn, and until then the window is still on the stack: a
press where it lies lands on it, and the application drops the press as one
for a window it no longer has. The Open Micro QEMU vertical presses a card its
machine's window covered until it closed, so it gates that press on this
record rather than on the application's word that it asked.

### And the desktop's new look: the restyle on screen

`DESKTOP_RESTYLED` ("desktop restyled on screen") is emitted, naming the
appearance, after the first frame drawn in a changed look — appearance,
contrast, density, motion or scale — reached the display. The session
re-themes its own chrome in the frame it adopts the change in, so the witness
speaks for the bar, the furniture and the backdrop and never for a served
window, which its application redraws on its own time. A change made before
the reveal is part of the desktop `DESKTOP_REVEALED` announced, so it is
absorbed rather than announced twice.

The look is also a generation the shell keeps (`style_generation`), which is
how a surface that retains its pixels follows a change: the serve loop
repaints a standing confirmation or authorisation prompt once per change, before
the frame is presented, whichever path the change came in by.

### And a resolution trial's three

A trial of a new desktop resolution (below) has a witness at each step a host
must wait on rather than race:

- `TRIAL_SHOWN` ("resolution trial shown") once a presented frame has carried
  the prompt, holding the keyboard, and its buttons have armed, so a key
  answering it is taken rather than racing the arm — the countdown is the
  user's;
- `DESKTOP_RESIZED` ("desktop on screen at its new size"), with the desktop's
  `width` and `height` (`ResizedRecord`), after the first frame showing the
  desktop whole at a new size reached the display: the wallpaper fitted to it
  has arrived and finished dissolving in, where until then the old picture is
  still on screen, cropped or uncovered. A resize before the reveal is
  absorbed, as a restyle is;
- `TRIAL_CONCLUDED` ("resolution trial concluded") once the trial's call is
  answered, naming its `outcome` (`TrialOutcome`): `reverted` at once,
  `kept` once the store holds the new size, or `refused` when the store would
  not. From then on the desktop takes settings calls again.

### And the icon bar's two: a slot on screen, and the strip settled

`WINDOW_SHOWN` cannot speak for an application that owns no window, and the
resident single-instance application — launched, sitting on the bar, opening a
window only when told to — is exactly that shape. `APP_BAR_SLOT_SHOWN`
("icon-bar slot on screen") is its witness, naming the application's opaque
`ProcId` in an `app` field: emitted after a present that reached the display,
once per application while it lives, and afresh if its process leaves the bar
and comes back. It is the session's to state for the same reason its siblings
are — the bar is the session's own pixels, and an application's own
declaration reply says only that the declaration was *accepted*, not that a
slot was drawn to press.

`APP_BAR_SETTLED` ("icon-bar slots drawn on the revealed desktop") is the
stronger, one-shot statement a reader of the bar's *pixels* needs, and the
distance between the two is the point. A slot's own witness fires on the first
frame that carries it, which is enough to click but not to photograph:

* the screen may still be dark. `DESKTOP_REVEALED` and an application's
  bring-up are unordered — the leading slot belongs to the file manager the
  session autostarts, a separate process — and either may win. A reader keyed
  on the reveal has been seen to photograph the strip 24 ms before the slot
  reached it.
* the slot may still hold its built-in glyph. The walk of the installed bundles
  that says whose it is may land after the reveal, and a bundle's icon is read and
  decoded through the sandboxed pipeline off the serve loop, so the artwork
  lands a frame or two behind the slot that asked for it
  ([icons](../lib/icon.md)).

So the settled witness waits for all four facts at once: the reveal witness
has been given, the strip seats at least one slot, no slot is one the walk may
yet name, and none is still waiting on a decode that is coming. The last is read
from the artwork cache's
own answer, which distinguishes a decode in flight from a final refusal — so a
bundle that ships no drawable icon settles on its glyph instead of holding the
witness back for ever, and a bar that never seats a slot stays silent rather
than claiming a desktop that has not finished coming up.

Two readers depend on them, as with the siblings. A user diagnosing an
application that launched but showed nothing can tell "no slot" from "slot
drawn, no window". And the desktop QEMU verticals gate on whichever is honest
for what they do: a *click* on a resident slot on `APP_BAR_SLOT_SHOWN`, and a
*screendump* whose pixels a later frame is compared against on
`APP_BAR_SETTLED`.

`PINBOARD_SETTLED` ("desktop icons drawn as they will stay") is the same
statement for the desktop's icons, given again for each arrangement of them,
since a file arriving in the folder brings a new icon whose picture lands a
frame or more behind it — a thumbnail later still. It is given on a present
of a revealed desktop whose folder has been read with no listing on its way,
once every icon it shows is drawn from the tier it will keep or from the
glyph every tier refused (`ArtworkCache::settled`), and the walk over the
icons runs only while a report is owed. The capture vertical keys its
screendumps and chords on it, so no capture is compared against a frame an
icon's picture would still change.

### The chooser is a dialog

The trusted picker wears the window manager's frame like anything else on
screen, so the user can see whose window it is and move it by its title bar,
and its title names the application it asks for, as the window channel
attests it, before what it asks. An open or a folder pick is a fixed-size
window, because the shared browser view renders at one geometry, which the
user may close; a save is a dialog of the requester's window, sized to what it
shows, which *Cancel* or `Escape` dismisses.
`PICKER_TITLE`'s contract always said the title showed "in the window chrome";
it now does.

Picks are concurrent, as on macOS. Each is named by a `PickId` minted from a
counter and never reused, and every message about it names it — the open
carried out for it, the menu its panel opens, the drag its icon starts, the
watch on its folder — so an answer for a pick that has closed reaches no later
one, and a file made for it is taken back. A window has one pick at a time, an
application at most `PICK_MAX_OPEN` and one folder pick until that pick's files
are taken (`LimitExceeded`), and the desktop shows at most `PICKS_MAX` together
(`Busy`); each is a containment bound that fails closed, records nothing and is
audited (`PICK_REFUSED`). An open or a folder pick stands in the lowest
cascade slot free from `PICKER_ORIGIN` (`picker_origin`), kept on the work
area. A pick takes the keyboard as it opens only when its application holds
the front — the rule an alert follows, the activation spent — and otherwise
opens beneath the window the user is in; its clicks arm `ALERT_ARM_NS` after it
is first on screen, so a click aimed at what was there before chooses nothing.

A pick is modal to the window that asked and nothing else. It holds that
window as an owner-modal dialog does (`SessionWindows::hold_for_pick`, one hold
per pick), and a picker holds the seat only while it has the keyboard
(`seat_held`), so another application's windows, menus and drags work while it
is up — and that application may ask for a pick of its own, which only the lock
or a system prompt refuses (`SeatBusy`) — and the desktop's own menus and
program library open over it even then (`seat_modal`), taking the keyboard
while they are up and leaving it with the picker. When a pick ends the keyboard
goes back to the window that asked only if its picker had it. While any pick is
on screen it is a trusted surface (`trusted_up`), so the desktop layer surface
stays hidden until the last one closes. A picker the user cannot see gives its
pixels back under memory pressure and is painted whole from its state when it
shows again.

That makes the session the first owner of a *decorated* window it paints
itself, so `windows::window_control_event` has two halves. The
window-manager-local one — minimise, put-to-back, size toggle — is performed
for **any** decorated window, because the window manager owns those and a
dialog whose three of four controls did nothing would be a defect. The app-ward
`WindowEvent` is produced only for a *served* window, which is the only kind
with a client to tell. Close performs nothing in either case: a served window's
client tears itself down cooperatively, and what closing means for a
session-owned window is the owner's — the serve loop routes the picker's to
`SessionPicker::cancel`, the same conclusion `Escape` reaches.

Its listing scrolls in-process, like everything else it draws: the session
forwards no wheel turn or pointer over the picker to an app, so a turn over it
scrolls the listing through its own bar (`SessionPicker::scroll`), and that
bar's presses, drags and release are routed to it
(`SessionPicker::handle_pointer`) before a press is read as a row. Only what
moved — the bar and the items it slid — is repainted, into the buffer the
picker's window already holds. A navigation step repaints the whole window into
that same buffer, since a step never changes the window's size.

Its pictures are the desktop's own artwork. A decode that lands repaints only
the rows or tiles drawn through it, found by the walk the listing's paint draws
by (`render::manager_art`), and before the session withdraws the thumbnails and
lets go of the follows nothing asked about, each pick asks for every picture it
shows through that same walk (`SessionPicker::want_shown_artwork`): a thumbnail
a picker still waits for is not withdrawn to be decoded again, and a bundle it
lists stays followed.

### A folder pick

A `PickPurpose::Folder` pick is titled `FOLDER_TITLE` and carries a band of two
answers under the listing: *Open* chooses the folder shown, and `Enter` goes
into a selected folder or, with a file or nothing selected, chooses the one
shown. A file row chooses nothing. The application never holds the folder: the
session's reader for its volume lists it and keeps the regular files the
bundle the requester runs opens, by the one matching rule *Open With* applies —
a file's own type or any broader one it is a subclass of
(`picker::folder_selection`, in the order the picker lists them, never
following a link) — opens each read-only without following a link, and the
serve loop delegates each to the requester before concluding with
`FolderPicked` — how many were delegated and how many were left out, the bound
(`WINDOW_FOLDER_PICK_MAX`, the most delegations one grantor may hold pending to
one recipient less one for each other pick the application may have open)
reached or a file refused. The requester takes them one at a time
(`TakePickedFile`), each with its name; the window engine holds the untaken
ones and refuses a further pick on that window, and another folder pick of
that application, until they are taken, since a delegation cannot be
withdrawn. A folder that cannot be read keeps the picker up stating why.

### A subtree pick

A `PickPurpose::Subtree` pick hands a folder over whole. It is titled
`SUBTREE_TITLE` and carries the folder band, its committing answer *Share*,
choosing as a folder pick does but never the top level, which the band says is
not a folder to share. The session's reader opens the folder shown to be
listed, never through a final link, and finds it writable where the
requester's signed manifest edits documents and the user may write it
(`fs_access`); the serve loop then grants it with `fd_grant` under
`GRANT_SUBTREE` — a ceiling of the session's own reach where writable, none
otherwise — and concludes with `SubtreePicked`, the application redeeming a
directory capability (`tairix_rt::Dir::from_delegation`) whose every path stays
beneath the folder and acts as the user. Its name is the application's to take
(`TakePickedName`). A folder that cannot be opened keeps the picker up stating
why; a refused grant concludes `PickCancelled`.

### A folder-path pick

A `PickPurpose::FolderPath` pick names a folder and opens nothing. It is
titled `FOLDER_TITLE` and carries the folder band, its committing answer
*Choose*, choosing as a subtree pick does and never the top level. The picker
closes with `PickStep::Path` and the serve loop concludes it with
`conclude_path_pick`: the window engine delivers `PathPicked` and holds the
folder's absolute path for its owner's one `TakePickedPath`. No reader opens
the folder and no grant is made, so the requester learns a path the user chose
and holds no authority over it.

### An application's documents folder

`RequestDocumentsFolder` hands an application the one folder its signed
manifest names (`documents-folder`) beneath the user's `Home/Documents/`,
without a picker — the one place outside its own store an application reaches
without the user choosing it. The window host reads the name from the
installed manifest of the bundle the kernel attests the caller runs, never from
the request, and refuses with `PermissionDenied` a caller running no verified
bundle, a manifest naming none, or a name that is not one visible folder name.
The folder is the application's and no window's, so it is asked for with none
open and answered where the application's own events go: its icon-bar slot's
mailbox, or its newest window's. An application with neither is refused
`NotFound`, as no answer could reach it. The window engine keeps at most
`DOCUMENTS_FOLDER_MAX_OPEN` requests owed an application, counted until each is
concluded, so the file work an application sets off without the user is
bounded.

The file worker follows the path to `Home/Documents/` as the user laid it out,
making each folder that is missing, then opens the application's folder
without following a link. A missing one is made exclusively and marked with
the application's publisher and bundle id in the `tairix.documents-owner`
attribute (`OWNER_MARK`), which takes `CAP_FS_ACCESS` to set; one that cannot
be marked is taken away again. Only a folder carrying the requester's own mark
is granted: the user's own folder or another application's is refused
`NotTheirs`, a file or a link at the name `NotAFolder`, and documents out of
reach, a folder that cannot be made, or a desktop with too many filesystem
calls waiting `Unavailable`. The serve loop grants the folder with `fd_grant`
under `GRANT_SUBTREE` and the session's own reach to the application and
concludes with `DocumentsFolder`; the application redeems a directory
capability (`tairix_rt::Dir::from_delegation`) confined beneath the folder.

Each decision is on the audit trail, naming the application by bundle id and
never the folder: `DOCUMENTS_FOLDER_GRANTED` (20044), or
`DOCUMENTS_FOLDER_REFUSED` (20045) with why — a refusal before any folder is
looked at, a refused folder, or a grant that could not be minted. A request of
an application no longer reachable concludes telling nobody, and its folder
closes.

### And the trusted picker's own witness

`PICKER_SHOWN` ("file picker on screen") is the same announcement for the one
surface the session puts up on an *application's* behalf. It is needed for the
same reason `MENU_SHOWN` is, and for one more of its own.

The picker is a window the session owns, so the window channel says nothing
about its pixels, and the application that asked learns only that its
`PickFile` was *accepted*. But acceptance is not readiness here: the picker
lists its directory through the session's deferred listing desk, so it can be on
screen showing its "listing…" cue with no row to choose yet. So the
announcement waits for both — a frame carried the picker *and* its listing has
landed — and until then says nothing.

One announcement per pick, not per session: the next pick is a picker the user
has not seen, so it is announced in its own right. A waiter that keyed on the
first announcement alone would otherwise act on a stale one.

Two readers depend on it, as with its siblings. A user diagnosing a pick that
never appeared can tell "never drawn" from "never asked". And the
picker-delegation QEMU vertical gates its pick-click on it, and the
concurrent-pickers vertical its first choice on the second announcement, so
both pickers are on screen before either concludes: any earlier gate races the
frame the rows are in.

### And the launcher's own witness

`LIBRARY_SHOWN` ("program-library popup on screen") is the same announcement
for the bar's launcher, and it needs its own because neither sibling covers
it: the popup is not a served window, so `WINDOW_SHOWN` never speaks for it,
and it is not a menu chain, so `MENU_SHOWN` does not either. Its programs were
the one clickable surface on the desktop whose arrival was announced nowhere.

Opening the launcher and clicking one of its programs are two gestures, and a
waiter keyed on whatever let the *button* be pressed is keyed on a fact that
was already true before the launcher existed. That does not misplace the
click — the popup takes the pointer grab the moment it opens, from the model
rather than from any frame, so a press arriving before the first present is
still hit-tested against the open popup. What it does is send the press into
the busiest instant of the gesture: the popup is laid out, its visible
programs' artwork resolved, and its labels rasterised through the font service
between the two clicks, which is exactly the "busy desktop re-rendering while
a click arrives" the input path names as when a press can be dropped
outright. Keying on this record instead puts the press after that work, and
lets a script state that the launcher was on screen rather than assume it.

One announcement per open, not per session, made by the first presented frame
carrying the popup risen into place. A dismissed and reopened popup is one the
user has not seen since, so it is announced again in its own right, and a
waiter on the second showing is not released by the first's record.

### And its own release witness

`CONTENT_RELEASED` ("window content released under memory pressure") is the
other end of the same story: the session emits it, naming the `window` and the
`bytes` given back, when it unmaps a hidden window's frame region and tells the
owning application it may let go of its own copies
([memory](../architecture/memory.md#window-content-is-a-policy-not-a-cache)).

Every other reclaim decision on the machine is already recorded — a cache's
evictions and refusals through `lib/reclaim`'s audit sink, the band itself by
the kernel — and window content is by far the largest block the desktop gives
back, so a silent release would leave the one that matters most the only one
nobody can see. It is also the only reclaim a *user* can perceive, because the
application is asked to re-establish its pixels afterwards.

## The screen lock

Choosing *Lock Screen* in the taskbar's [system quick-actions
menu](taskbar.md#the-system-quick-actions-menu) secures the display behind
the signed-in user's password (`lock::ScreenLock`,
`plans/NEW-TASKBAR.md` T13). Locking is the one way out of a session that
*keeps* the session: every application carries on running — a build
finishes, an editor keeps its unsaved buffer — but nothing on screen is
legible and no input reaches any of it.

A modal window would not be a lock, because a window can be moved, lowered,
or clicked past. Three properties carry it instead, and all three are
load-bearing:

- **It covers the screen.** The surface is the compositor's full extent and
  fully opaque, so a passer-by learns nothing about what is on the machine.
- **It takes every event.** While `ScreenLock::is_locked`, the session drains
  the seat's pointer and keyboard *straight into the lock* rather than
  through `DesktopShell::pump`/`handle`, so no motion, click, or keystroke
  reaches the window manager, the taskbar, a served application, or the
  confirmation prompt. Before the broker's answer is adopted the seat is
  drained into the lock once more (`adopt_unlocks`): whatever is queued at
  that instant — the release of the submitting Enter, a keystroke behind it —
  was typed at the locked screen, so it is spent on the lock, which takes
  nothing while it checks, rather than spilt into whatever holds focus on the
  desktop the unlock uncovers.
- **It stays on top.** `keep_topmost` raises it immediately before every
  composite — beneath only the screensaver, when one is up — so an
  application that opens or raises a window behind the lock cannot surface
  over it.
- **It covers the screen drawn now.** The screen can change size under a
  locked session — a resume onto another account's mode, an output arriving
  or leaving — so `keep_topmost` first redraws the lock over a screen that is
  not the one it covers. While a lock is `uncovered` (it could not be
  redrawn) the session presents nothing at all.

The lock holds no authority to authenticate anybody. It offers the typed
password to the per-console **elevation broker** — the login supervisor that
started this session — through the one shared client, `tairix_rt::elevate`,
as an `ElevateRequest::Verify`. The broker attests the caller's identity from
the kernel, checks the password against *that* uid, audits the decision, and
answers; the lock believes only `Verified`. The broker derives a key from the
password on purpose, and the serve loop that would wait for it composites
every window, so the offer is never awaited: the lock's `Asking` copies the
password into an `UnlockAsk` — a buffer sized to it, erased once the broker
has answered and again when dropped — and hands it to the session's unlock
worker. The lock says it is checking and takes no keystroke until the answer
wakes the loop (`ScreenLock::answer`); only the answer to the offer it is
waiting on is adopted. A kernel that grants no thread leaves the exchange on
the serve loop, stated once on `stderr`: slower, never wrong. A refusal, a transport failure, a
broker that is not there, and a reply it cannot parse are all one answer:
still locked (`AGENTS.md` §5.4). It keeps no attempt policy of its own — the
broker meters every attempt, with the budget the login screen charges, and
audits each — but it does show the broker's answer: a lockout the broker
reports (`UnlockAnswer::retry_after`, from its `Cooling` reply) is counted
down with `tairix_greeter::Cooldown`, stated under the field, and refuses to
submit until it has run out, so a correct password typed during it is never
mistaken for a wrong one.

Until it is offered, the password lives in exactly one place, the masked
field's own bounded, pre-reserved buffer, which is erased the moment the
password is handed to the worker, and on every other path out of the prompt. The field is
`tairix_controls::SecretField` — the one shared masked entry, never a second
one — which shows the console's `[input active...]` marker in place of
anything typed, reserves its buffer once so typing can never reallocate and
strand a copy of the secret in a freed block, and redacts itself in `Debug`. The erase is the workspace's single volatile
`tairix_util::secret::wipe`, which an optimiser cannot delete as a store
nobody reads back.

The lock screen is the login screen's own surface, so it animates like it:
the session hands it the real monotonic clock on every event and steps it
with `ScreenLock::advance` once a frame, and `ScreenLock::park_deadline_ns`
folds whatever the surface asks for, and the moment a lockout's shown second
turns over, into the loop's park through the same `park_within` the
desktop's reveal uses. A refused unlock therefore shakes
the question as it does at login. An idle lock screen asks for nothing and
arms no timer.

An event only owes the frame what it changed. `advance` draws everything
owed once, into the lock's kept frame, re-deriving each owed rectangle
under its own clip and marking only those, so a key-repeat burst costs one
paint of the field rather than a new screen-sized frame and a whole-screen
composite per key. A change of look, or of screen, redraws the frame whole.
A frame the heap refuses at a new size leaves the lock `uncovered` and arms
no wake of its own, so the unpresented frame cannot spin the loop; the
loop's next wake draws it.

Whether the row is offered at all is the session's attestation: it tells the
bar through `DesktopShell::set_elevation_available` whether it runs on a
console that has an elevation endpoint to unlock with. The bar refuses the
row until told otherwise, because a lock that could never be undone would
strand the user rather than protect them. The same one attestation governs
the clock menu's set-time row below, which needs the same broker.

The lock is put up three ways, all through one `lock_screen` routine that
takes the trusted prompts down first: the Lock row, the idle policy below, and
the Settings application's *Lock Now*, which reaches the session as the
`LockScreen` window request. That request is honoured only for the desktop's
own Settings bundle — its attested identifier, signed by the publisher the
session itself runs under — because a lock any program could raise would be a
way to keep the user out of their own desktop; it is refused
`NotSupported` where there is no broker to unlock with.

## Idleness: the screensaver, the display, and the idle lock

The session keeps one idle deadline (`idle::IdleClock`): the last seat input
and the three waits the user's settings name — `screensaver.after_min`,
`screensaver.display_off_min` and `lock.after_min`. The display-off wait counts
from the screensaver's start, so it is part of the screensaver: a desktop whose
screensaver never starts never switches its display off. A repeat the session
makes up for a held key is not input, so a stuck key cannot hold the lock off,
and a deadline is acted on at whichever wake finds it passed, so a client
keeping the loop busy cannot either. A directory watch or a system notice
that woke the loop on the turn a deadline took is served on the next turn
without waiting, since the wait consumed its report as it delivered it, so no
change is lost to the deadline. A lock that fails to engage is asked for
again on a paced retry — a second, doubling to a minute, never abandoned —
rather than left open until the user returns. A deadline is folded into the
serve loop's park only while its action is still pending, so a desktop whose
screensaver is up, whose display is off and whose screen is locked arms no
timer, and one whose policy names none of them never wakes for idleness. A
session that cannot verify a password never locks on its own, and a session
another user's desktop has in the background neither covers nor sleeps a
screen that is not its own.

**A window nobody can see draws nothing.** Before each park the session reads
whether anyone can see the served windows at all — a display output held, no
screensaver up or display asleep behind it, no lock, the session not in the
background — and which of them the compositor shows, and tells each one that
went off show or came back since it was last told (`WindowEvent::Shown`,
`SessionWindows::follow_shown`). One minimised is told by `Minimized`, and one
yet to present its first frame counts as shown, since that frame is what maps it.
What hid a window never matters to what brings it back: a minimised one, the
dialogs its owner took with it, and one minimised while the desktop was covered
are each told as they are seen again. Nothing else brings one back: a window
under a screensaver may be given the keyboard or asked for its pixels while
nobody can see it. A release of its pixels is told before the word that it is off
show, and a redraw asked of it after the word that it is back, whatever turn of
the loop hid it or showed it again.
The compositor counts the changes to what it shows
(`Compositor::shown_generation`), so a turn nothing was hidden or shown in walks
no window.
The window keeps its pixels and its place, so an application that stops
drawing meanwhile presents only what moved once shown again.

The screensaver (`saver::Screensaver`) is one full-screen window, raised over
everything before each composite, with the lock kept directly beneath it; an
order that already stands restacks and repaints nothing. Black is a solid
window (`Compositor::add_solid_window`) that holds no pixels, so covering a
screen of any size allocates nothing: the software composite lays it as one
fill a row, and a display with a layer engine is handed no layer at all and
shows its own black ([the window manager](./wm.md)). The dimmed backdrop and a
saver's frames are what give it a surface, and a saver that ends leaves it
black again, holding none. It hides the pointer:
the compositor keeps whether the cursor is shown apart from its artwork, so a
cursor refresh cannot put the pointer back over the screensaver.

The desktop draws two screensavers itself: **Black**, and **the desktop's own
backdrop dimmed**, the only one the session builds the backdrop's full-screen
ground for. Every other is a saver bundle ([Screensavers](./screensavers.md))
the session hosts (`saver::Hosted`), spawned into the drawing sandbox with a
region of its own, so none of a saver's code runs in the session:

- **The catalogue** (`saver::SaverCatalog`) is read off the loop, on the saver
  file worker, from the system store and then the user's own
  (`tairix_appstore::saver_roots`, the user's only under a home in `/Users`),
  each walked alone so the system's savers claim their identifiers first and a
  user's store that cannot be read leaves them standing: at bring-up, when a
  watch on the user's store reports a change, and when Settings reads the list
  to its end, so the stores move under its next listing rather than this one;
  a read the worker's queue cannot take yet is asked again once it drains.
  Each saver is listed with whether it can be chosen — a user's own declaring
  a privileged feed cannot, nor a damaged, unkeyable or duplicate one — and
  each newly refused is said on standard error and recorded (`SAVER_REFUSED`,
  naming it and why) when the catalogue changes. Only Settings reads the list
  (`QueryScreensaver`) or asks for a saver's picture, one entry at a time; any
  other caller is refused and recorded. The first screensaver picture Settings
  asks for once a listing reached its end is recorded too
  (`SAVER_CATALOGUE_SHOWN`): a chooser can ask for none before it holds the
  list.
- **Starting** a saver gives it a fresh region the size of the screen and the
  `Start` its manifest and the desktop make: every option at the user's value
  or its default, the look, a CSPRNG seed, the account and machine names, the
  machine's installed memory (which its font caches are sized from), the
  pressure band, and its ceilings — its region and 128 MiB of address space
  (2 GiB more for the large ceiling), never more than half the machine,
  and one thread, or one per core for a saver that asks. A saver the desktop
  does not offer, or one that cannot be started, leaves the screen black, and
  why is said on standard error; a saver that could not be started, or that
  said it cannot start (`Unstarted`, recorded as "could not start" with its
  reason), is recorded as ended (`SAVER_ENDED`). A start while a screensaver
  is up — the idle deadline over a preview — leaves it as it is.
- **The conversation** (`saver/talk.rs`, `lib/abi` `saver_ipc`) is checked
  turn by turn. A saver says `Ready` within `SAVER_START_DEADLINE_NS` and
  presents each frame within `SAVER_FRAME_DEADLINE_NS`, naming damage on the
  screen alone, the time a font call spends being relayed not counted against
  it; it makes at most `SAVER_FONT_CALLS_MAX` font calls while starting or
  from one frame asked for to the next. Frames are pipelined: the next is
  asked for once the last is laid in the screensaver's surface, at the time
  the saver asked for and never sooner than a display frame after the last
  ask, so the saver draws one frame while the session composites the one
  before, and after each feed message too. One presented before the laid
  frame reaches the screen waits in the region, which the saver may not touch
  until it is asked for another. A message out of turn or that does not decode, a
  missed deadline, a closed pipe or a pipe the session cannot watch ends the
  saver and the screen goes black, with why on standard error and in the
  record of its end (`SAVER_ENDED`). An ended saver still running is killed
  and reaped when the kernel reports its exit, a child member of the serve
  loop's wait set (`WaitSetReaper`), waited for on the loop only where the set
  cannot watch it. Its pipes are watched in the
  directions it wants (`SessionMembers`), on the same wait set.
- **Presenting** lays the rectangles a frame names from the region, held
  first to band form within `SAVER_DAMAGE_RECTS` however the saver scattered
  them, so no saver's geometry can fragment the compositor's own damage; one
  row copy across the composite pool with every pixel's alpha forced opaque,
  so no saver can show what it covers. Where the saver covers the output,
  once the screen has settled from the session's arrival, the copy goes
  straight into the display's own back frame in its byte order
  (`Presenter::present_drawn`, `winframe::lay_opaque_into`) — the whole frame
  the first time, then what changed and whatever that frame missed — and the
  compositor presents nothing until the saver is gone; a frame arriving while
  the display has not latched the last waits in the region, with no frame
  asked, until it has. Elsewhere, or once the display refuses one, the copy
  goes into the screensaver's surface (`winframe::lay_opaque_region`), and a
  surface the compositor has let go is laid whole. A
  saver's first frame laid on the
  screen is recorded (`SAVER_SHOWN`, saying whether it is a preview), and a
  saver taken down on purpose — dismissed on input, an output change or the
  session going to the background, or its display switched off — is recorded
  too (`SAVER_DISMISSED`).
- **Feeds** are served off the loop and answered as they land, each answer
  carrying which saver asked, so none reaches a saver started after it: font
  calls relayed to the font service on a thread of their own; a picture to
  keep written by the saver file worker into `Home/Pictures/<saver's title>/`
  (`keep::keep_picture`), to a hidden scratch file first and then renamed onto
  a name no picture holds, a scratch file an earlier keep left there named for
  its saver first, named in the user's own zone, at most one every
  `SAVER_KEEP_SPACING_NS` and `SAVER_KEEPS_MAX` a run, any more answered as
  not kept; a slide prepared by the
  wallpaper preparers at the screen's size; and the machine's readings from
  the Switchboard watch, each task's name kept only where
  `screensaver.machine.tasks` allows. The readings and the pressure band are
  held while anything is queued for a saver, so one slow to read is told the
  latest rather than a backlog.

A saver's next frame is asked for at the time it asked, at most one display
frame after the last ask, rather than on the session's own animation step, so
a saver's frame never waits out a frame of the session's pacer: it draws the
next while the last awaits the display, and one presented before the last
reached the screen waits in the region until it has, with no further frame
asked meanwhile. When each asks for its next is folded into the park, and
nothing at all is owed while the display is off.

The wake that takes the screensaver down is drained into nothing: the gesture
that wakes the screen reaches nothing behind it, and the next one goes where
input goes — to a lock, when one came up beneath. The drain follows the
pointer, so it comes back where the device put it, in the shape of whatever it
is over.

Settings' **Preview** shows a screensaver now (`PreviewScreensaver`,
`docs/src/desktop/settings.md`). Only the desktop's own Settings may ask — the
attested bundle signed by the session's own publisher — as only it may ask for
the lock or the sources that have notified, and any other caller's request is
refused and recorded (`COMPONENT_REQUEST_REFUSED`, naming the request, the
component and the caller). It is served only while nothing holds the seat; the request carries the screensaver keys as the pane shows
them, read strictly as those keys over what the desktop holds (a key from any
other group, or a value the registry refuses, refuses the request), and keeps
none of it. The preview goes up through the same start as the idle deadline's.
Because the hand that pressed Preview is still on the mouse, pointer motion in a
preview's first `PREVIEW_STEADY_NS` leaves it up; a key, a press or a scroll
ends it at once, and so does motion after that.

When the display-off wait runs out the session ends the saver drawing, since
nothing it drew could be seen, and asks the display service to switch the
display off (`SetPower`, `docs/src/drivers/display.md`), through
`lib/display`'s `DisplaySleep`, the one state machine the login screen's own
energy saving sleeps its display through too. A display
that is off is presented nothing and arms no frame deadline: its damage waits
for it to wake. One whose device is late to answer its wake is asked again
before long (`Retry`), though no more input comes. A display that cannot switch itself off keeps the screensaver
black and still instead, so the desktop spends nothing on it either way, and
says so once a session; a refusal is stated each time it happens. With no
screensaver up the display is switched off all the same. A saver that drew
straight into the display leaves the compositor owing the whole output when it
ends, since the display shows a frame the compositor never presented. The
first input switches it back on before the screensaver goes; a display
that will not light keeps the screensaver up and dark, and the next input asks
again. The power switch is a display-protocol request served by the same
service, in turn, as the presents are, so it adds no wait of a new kind to the
loop. Whatever becomes of the session, the display service switches a display
it left dark back on when its lease ends.

## Helping find the pointer

The shell owns the pointer aids (`PointerAids`, `aids`): shaking the pointer to
grow it, its trail, and the rings a lone press of Ctrl sends to it. The loop
head brings them to the settings document (`AidPolicy::of`) as it does the
input policy. Every wake lets them take in where the seat put the pointer, so
a shake and a trail follow its path more finely than a frame, and `animate`
draws them once a frame, before the frame is presented; their next frame is
folded into the park like every other animated surface's, so at rest they arm
nothing. A lone Ctrl is recognised by the keyboard source and taken after
every seat wake, where the pointer source answers whether a button went with
it; the one that wakes the screensaver is dropped with the rest of that
gesture. Under the screensaver the aids draw nothing and forget what they had
in flight. [The cursors page](./cursors.md#helping-find-the-pointer) has what
each one does.

## Asking for an account that may

Some programs need authority the signed-in account may not hold. Setting the
machine's date and time needs `CAP_TIME_SET`, which is not in a session's
manifest and must never be. So the session does not perform it: it asks the
per-console elevation broker — the login supervisor that started it — and
shows the **system authorisation prompt** (`elevate::AuthorisePrompt`, drawn
by `tairix_greeter::AuthoriseSheet`).

### What it asks

Choosing *Set Date & Time…* in the [clock's
menu](taskbar.md#the-clocks-menu) while no Date & Time dialog is open makes a
request: the program, how it runs
(started and left running, or run and waited for, or run with its output
handed back), who is asking and what it does, in words. The session first asks
the broker which accounts may allow the program (`ElevateRequest::Authorisers`,
on the elevation worker), with the sheet saying it is finding them; nothing is
typed until it has answered. Then the sheet asks only what it must:

- the **signed-in account may**: its disc, its name, and a field for its
  password — with *Use another account…* when others may too;
- it **may not**: the accounts that may, each a row with its disc, chosen by
  click or arrow keys and Enter; choosing one asks for that account's password,
  and *Back* (or Escape) returns to the list;
- **none may**: it says so, and offers only *Close*.

The broker lists the signed-in account first when it may, and the session
takes that first entry as the signed-in account's only when its login name is
the session's own, so a listing that left it out can never show someone else
as you.

### Why it is the system's, and only the system's

- **The live desktop is seen dimmed behind it.** A scrim covers everything the
  session shows, the icon bar included, and the sheet stands on it. No
  application can reproduce the live desktop behind a fake: none may read
  another's pixels.
- **The seat is the prompt's.** While it is up the session drains every
  pointer and keyboard event into it (`drain_authorising`) and routes none to
  the window manager, the icon bar or an application; it is raised above every
  window but the screensaver before each composite.
- **Ctrl+Alt+Delete always reaches the system.** No holder of the seat routes
  it to an application. Pressed at the prompt, the sheet's band answers and the
  keyboard goes to the password; pressed anywhere else, the system's own notice
  comes up — *Nothing from the system is waiting for a password* — so an
  application's imitation is exposed by the one key the sheet tells the user
  always reaches the system.
- **The requester is the one attested**, named and pictured from its bundle,
  resolved through the session's artwork cache off the paint path.

### What becomes of a password

What the prompt does with a password is post it, and nothing more: the
password is copied into an `ElevateAsk`, erased from the field, and carried to
the broker on the worker, which re-authenticates the account, checks its
authority over the program, audits the attempt, and runs the program **as that
account**; the sheet says it is checking and takes nothing — not even a cancel,
which could not recall what may already be under way — until the answer wakes
the loop (`AuthorisePrompt::answer`). Every answer states itself:

- **Allowed**: the prompt is down, and the outcome (started, ran, or printed)
  goes back to whoever asked.
- **Refused**: the question shakes, says the password was not accepted, and
  asks again over an empty field.
- **Cooling down**: the broker's lockout is counted down under the field with
  `tairix_greeter::Cooldown` and nothing is offered until it runs out; the loop
  wakes when the shown second turns over.
- **Accepted but not done**, and **not reachable**, read differently, so a
  user whose password was right is never told to check it.
- **Cancelled** or **abandoned** — on lock, on stepping aside, on the session
  ending — offers nothing, and the field zeroises its buffer as it is dropped.

The password is held in exactly one place, the shared masked field, until the
erased hand-over carries it off the loop: there is no second text entry
anywhere in the session.

### Asked for by Settings and the file manager

No application collects a password. Each of a closed set of system tasks
(`window_ipc::SystemTask`, `WindowRequest::Authorise`) belongs to one of the
desktop's own components (`systask::Component`) — Settings, or the file
manager — and only that component, its bundle under the desktop's publisher,
may ask for it; any other caller is refused and recorded
(`COMPONENT_REQUEST_REFUSED`, naming the request, the component and the caller).
The session maps each task to what it runs (`systask::request_for`), and the
prompt names the component asking:

| Task | Runs | The prompt says… |
|---|---|---|
| `Configure` | `configure` with the pairs staged | wants to change the settings of this computer, or its network settings when every key is the network's |
| `ChangeAccount` | `usermod`, its words ending `--` and one account | wants to change the account “*name*” |
| `SetPassword` | `passwd --record RECORD -- ACCOUNT` | wants to set a new password for the account “*name*” |
| `ShowAddressing` | `configure`'s listing, captured | wants to read the network addressing of this computer |
| `ShowAccounts` | `users -l`, captured | wants to read the accounts and groups on this computer |
| `SetClock` | `datetime.app`, started and left running | wants to change the date, time and time zone of this computer |
| `Eject` (the file manager's) | `unmount -- ROOT`, the volume's durable root `id::<volume-id>/` | wants to eject “*name*”, the catalog name asked with it |
| `Retitle` (the file manager's) | `label -- ROOT TITLE`, the durable root and the title, empty to clear it | wants to rename “*name*” to “*title*”, the title shown as a stranger's text, or to clear the title of “*name*” |

Words not in the program's form are refused before the prompt comes up: an
account change names one well-formed account — the account its program acts
on — so the prompt never says one thing while the task does another. An eject
names one volume's root, in its canonical spelling, and one well-formed catalog
name: `unmount` is handed only the root, so a volume put under that catalog
name meanwhile is never the one ejected, and the name, which only the file
manager may supply, tells the prompt's reader which volume it is. A retitle is
checked the same way, its title as a `VolumeTitle`, and `label` is handed the
root and the title alone. The request
names a window of the asker's, or — for an application with no window to hold
the question, as the file manager's icon-bar slot often is — its icon-bar slot
(`AuthoriseFor`): the window engine holds one authorisation per window and one
per slot and concludes each exactly once with `WindowEvent::Authorised` (ran,
launched, captured, overran, or declined), a slot's answered on its bar route
with no window named, queued by the prompt as it ends and delivered before the
loop next parks; a captured listing is held for the asker's
`TakeAuthorisedOutput`. A window that closes, or an application that exits,
takes its question down unanswered.

### Asked for a recording's sound

A recording that hears the microphone or the desktop's sound needs
`CAP_AUDIO_CAPTURE`, which is in no session's baseline and in every
administrator's administrative set. The session first asks
the broker, on the elevation worker, whether the signed-in account may allow
the recorder (`ElevateRequest::Authorisers` for `RECORDER_RUN_PATH`); one that
may records with a recorder of its own. One that may not is put to this
prompt, the desktop asking as *Screen Recording* for the sound it would hear
(`capture::administrator_request`), and what an allowed request runs is the
wired launch (`Elevation::Wired`, `ElevateRequest::LaunchWired`): the broker
starts the recorder as the administrator in this session and hands the
session its ends of the recorder's pipes, which the recording speaks its
protocol over (`Recording::authorised`). The end is owed to the recording
(`Asker::Recording`) with the recorder the broker started; a cancel starts
nothing and is said. An answer the prompt no longer waits on — its question
taken down while the broker started the recorder — is let go: its pipes are
redeemed only to be closed, which ends the recorder.

## Routing one seat's input to the taskbar and the window manager

The desktop has two input routers — the window manager's
`tairix_wm::InputRouter` (focus, click-to-activate, interactive move- and
resize-grabs, every application window and the desktop layer behind them) and
the taskbar's `tairix_taskbar::TaskbarInput` (the bar, its program-library
popup, the hover window picker, the notification popover,
and the Switchboard capsule's readout) — and both consume the **same** shared
`tairix_input` event vocabulary (`AGENTS.md` §17.4, §2.2). A real input source
produces one stream, so `SessionInputRouter` is the glue that fans it to the
right router: the session's **input seat**, routing the pointer and keyboard of
the seat the session owns ([seat ownership](seat.md)).

### Why a seat, and not two routers guessing

Each router knows its own geometry. Neither can see the *stack*, and without
the stack geometry is not an answer: the bar's clock stays at the bar's
coordinates when a window is dragged across it, so a router that hit-tested
only its own rectangles would act on gestures the user aimed at the window in
front of it — a click doing something on a control that is not even visible,
hover feedback lighting up beneath someone else's window, a popover opening
over it. Nothing pins the bar topmost; it is an ordinary compositor window, and
every application window is raised above it the moment it is opened or clicked
(`Compositor::raise`).

So the seat owns the two facts neither router can: **where the pointer is**,
and **which surface it rests on**. It resolves the second before it delivers
anything, hands the event to that one router, and tells the other that the
pointer has left — `tairix_input::PointerFocus`, the enter/leave pair every
window system needs, for exactly the reason every window system needs it.

### The policy

`handle(event, &mut Compositor, &mut Taskbar, &TaskbarPresenter, now_ns)`.
The presenter is read, never driven: it is the only thing that knows which
compositor window each taskbar surface *is* (`TaskbarPresenter::owns_window`),
which is what tells "the bar is under the pointer" from "a window covering the
bar is". The monotonic `now_ns` is threaded down because one taskbar gesture is
decided by *time*: the Switchboard capsule distinguishes a tap from a hold by
how long its press has been down when the next event arrives, so the bar is
given the embedder's clock reading rather than reading a clock of its own.

Every pointer event takes the same three steps, in this order, and there is no
fourth — **resolve** who holds the pointer, **move the focus** there, then
**deliver** to that one router:

1. **A modal surface of the bar's holds the pointer.** While the bar's
   program-library popup or one of its panels is open, every pointer event and
   every key routes to the taskbar, wherever the pointer is. That is an *active grab* in
   the ordinary window-system sense, and it is what lets a press anywhere
   dismiss the surface (the click-away) without also acting on what it landed
   on. Nothing leaks to the windows beneath.
2. **A held button holds the pointer.** The first press takes an implicit grab
   for whichever surface it landed on, and every event up to the release of the
   *last* button goes there — so a window drag that runs under the bar keeps
   dragging, a capsule press that slides off the capsule still resolves on the
   capsule's own terms, and a release can never be claimed by a surface that
   did not see the press. There is no "offer it to one and then the other".
3. **Otherwise the stack decides.** The surface `Compositor::window_at` finds
   drawn under the pointer gets the event: the taskbar when that window is one
   the presenter placed, the window manager for anything else — an application
   window, a session dialog, the lock screen, or the desktop layer when there
   is no window at all. The test is per event position, never per surface: a
   window covering the bar's trailing end leaves every button it does not cover
   still the bar's.

Two consequences worth stating on their own:

- **Motion is delivered, not fanned.** Only the surface holding the pointer is
  told the pointer moved, so only it updates hover feedback and resolves
  pointer gestures. The other is told the pointer *left*, which is the only way
  a hover can end: when a window rises over a hovered control the pointer has
  not moved at all, and re-testing its unchanged position would answer "still
  hovered" and strand the highlight — and any popover it opened — over the
  window now in front of it. The taskbar's `set_pointer_focus` drops every
  hover and starts the window picker's closing grace (a window passing over the
  bar and moving on cancels it again, so the panel does not go down behind it);
  the window manager's puts out the title bar command the pointer was on.
- **Keys follow the keyboard, not the pointer.** They go to the window manager,
  which delivers them to the focused window; the taskbar takes them only while
  one of its modal surfaces is open. A pointer resting on the bar never diverts
  a keystroke from the window the user is typing in.

A press or motion that the holding surface did not act on is
`SessionInputResponse::Ignored`.

### Re-resolving when the stack changes

Which surface the pointer rests on depends on the window stack, so it goes
stale whenever the stack does — a window opened, closed, raised, moved or
hidden, a popover of the bar's placed or removed — and none of those is a
pointer event. `refresh_pointer_focus` re-resolves and moves the focus if the
answer changed, and `DesktopShell::present` calls it: every change to what is
on screen ends in a present, so that is the one place the answer can be
refreshed without a caller having to remember to. It runs *before* the paint,
because the stack it resolves against is the one currently on screen, and
because a hover it drops or takes up latches a repaint that this very present
then draws. An in-flight grab pins the answer, so it can never take the pointer
away from a drag mid-gesture, and while the pointer is given up (below) it
resolves nothing. The present asks the same stack whether a shown tooltip's
window is still what the pointer rests on, and takes the tip down if not.

An *arrival* deliberately does less than a motion: it refreshes the hover under
the pointer but opens no hover surface. A window closing is not a gesture, and
a popover that appeared because something else vanished is one nobody asked
for; the next real motion opens it.

### Giving the pointer up

The seat's implicit grab is a function of the presses and releases it *sees*,
and the desktop has surfaces the seat does **not** route: a menu, a carried
drag, the screen capture, the authorisation prompt, the screensaver and the
lock. Each drains the seat's channels straight into itself, so that nothing
behind it can be reached — which means a gesture in flight when one opens ends
with a release the seat is never given.

`DesktopShell::yield_pointer` is how the embedder's drain says so: the gesture
ends and both routers are told the pointer has left. Without it the seat would
hold a grab for a button that can never come up, and the pointer could never be
resolved against the stack again — the bar would be unreachable for the rest of
the session. Dropping the focus at the same time is what stops the bar sitting
there with a lit control behind a lock screen, or a readout open beside a menu.
It is idempotent, so a drain says it on every pass rather than working out which
pass was the first, and the stream coming back needs no announcement: the next
pointer event resolves the pointer afresh and the next press starts a new
gesture. Until that event nothing re-resolves it, so a present under a menu
cannot hand the bar its hover back.

A menu's drain does not say it on every pass. The shell says it as the menu is
first drawn, and from then on for every event the menu keeps, since a window
[lent to it](./menus.md) is routed its own and holds a press from one wake to
the next.

A gesture ended this way is still owed its ending. A press the bar held is
ended on the bar (`TaskbarInput::cancel_press`): the capsule's gesture fires
nothing and a popup's held scrollbar or slider stops where it stands, with the
bar's clock left where the last real event put it, since a cancel carries no
time. What the window manager abandoned (`InputRouter::abandon_gesture`) is
kept for the serve loop to deliver once the drain is done: the client whose
press was taken is sent `PointerAction::Cancelled` — an alert or the trusted
picker is handed it directly — and so, once, is a window the pointer has left
since (`InputRouter::take_client_left`), a window a resize was dragging is told the
size it settled at, and a tool window's owner that its move ended over
nothing, so a dock it marked clears and nothing docks.

### What this is worth beyond correctness

The bar is *trusted* desktop chrome: its menus can offer to lock the screen, to
log out, to re-authenticate for a privileged application. An unprivileged
window that could drive that chrome's state — provoke a popover to appear over
itself at a moment it chose, or have a click it received acted on by a control
the user could not see — would have a user-interface redressing primitive.
Resolving every pointer event against the stack, in one place, is what denies
it: chrome reacts only to input the user actually directed at chrome. It is the
same reason the lock screen is safe here — its window is not one the presenter
placed, so while it is up the bar cannot be reached by the pointer at all.


### Locking the pointer to a window

An application whose content reads the mouse itself — a guest machine, a game
— asks for the pointer with `LockPointer` (`WindowClient::lock_pointer`). The
session grants it only to the window holding the keyboard, while the pointer
is over its content, no gesture holds the pointer, and no surface of the
desktop's holds the seat (the screen lock, a system prompt, a picker with the
keyboard, a menu chain); anything else is `PermissionDenied`.
`DesktopShell::lock_pointer` records the lock in the window manager's router,
and every pump reads the device the way the lock asks
(`InputSource::set_pointer_locked`): while it holds, `DeviceInputSource` turns
motion into the device's own displacement — unscaled by the user's speed and
unbounded by the screen — a touchscreen places no pointer, and the pointer
stays where it was locked, drawn nowhere. The window receives
`WindowEvent::PointerMotion`, summed across a batch and in the hold-back, and
its buttons and wheel at the place the pointer was locked at, every button the
mouse has among them.

The release is the session's, not the application's to withhold. A lone tap of
Meta ends the lock before it opens the program library, and so does the window
losing the keyboard, the window closing, and every drain of a holder of its
own — the screen lock, the authorisation prompt the secure attention key brings
up, a menu chain, the capture, the screensaver, a carried drag — which take the
pointer back through the same step that yields it. Every start and end reaches
the window as `WindowEvent::PointerLock`, in order; a lock the session ended is
asked for again, never resumed, and the buttons it held are the window's to let
go of when it is told.
## What an application's presented frame costs

An application's frame is not converted: the compositor reads it where it lies
([a window's pixels are its client's
frame](./wm.md#a-windows-pixels-are-its-clients-frame)), so showing one costs
the pixels its client says it changed, each read once as the desktop is
composed.

A frame is shown once a desktop frame, never once a present. The window
engine records a `Present` as the window's newest frame, with every change
since the last one shown, and `WindowServer::latch` hands each window's newest
frame to the compositor through `FrameShow` immediately before it composes,
inside the frame pacer's own admission; a pending frame counts as damage there,
so the pacer admits or holds a frame for it exactly as for the session's own
changes. The frame reaches the bridge as a `SharedFrame`, a holder of which
keeps the frame's region mapped, and the compositor holds it until it is shown
a later one.

A present's answer hands the client the frame after the one it named, so it is
given at once unless the session still shows that one. A window holds three
frames, so its first present of a desktop frame is answered as it is served and
its application draws on; one replacing a frame not yet shown is held
(`Served::Withheld`) until its own is shown or refused, or a resize, a release
or a close supersedes it. A window so draws at most two frames a desktop frame,
however fast its application, the newest is what is shown, and the desktop's
frame work never waits on a present. A window holds at most one such answer — a
present replacing a held one answers the older at once. Answers queue in an
outbox the engine reserves at window create, so a latch never allocates, and the
loop sends them (`WindowServer::send_answers`) after each latch, before the
composite, after each served request and before every park. Each lands in the
room its call was posted with, so none waits for kernel memory, and an exited
client's are dropped unsent. A frame the compositor cannot show is recorded
(`FRAME_REFUSED`, 20035) once until the window next shows one, its present
finished unseen, and is tried again with the next frame the desktop composes,
never with one of its own: the window keeps showing the frame before meanwhile,
which its client may draw into, and a later present carries the refused frame's
change with its own. While no frame can reach the screen, frames are shown at
the screen's pace all the same, for what composes next to read (see [one
composite per frame deadline](#one-composite-per-frame-deadline)).

**Every present is finished with its frame's fate.** A present names a serial
the client chose, above every one the window presented before; another is
refused, changing nothing. The latch tells the session which serial each window
shows (`FrameHost::frame_latched`), and once the display takes the desktop
frame the session owes each of those windows a
`WindowEvent::FramePresented { serial, at_ns, shown }`: at the reply's moment
for a frame the display showed, at its latch's for one it queued
(`SessionWindows::take_latches`, keyed by the configuration's event port),
for a frame that changed nothing on screen at once or, behind a present queued
on the same configuration, at that one's latch, and unseen at once for one
that could reach no display, `shown` saying whether the window's pixels are in
the frame handed (`Compositor::on_display`, read when it is handed, so a queued
frame answers for what it showed). A frame the display could not take yet
finishes nothing: what it carried goes with the next one handed. Every frame the session
presents, on a deadline or after serving a request, takes the one path that
finishes them (`show_frame`). A
present a resize or a released region drops, or the latch refuses, is
finished unseen (`WindowHost::frames_dropped`, `ReleasedFrames::dropped`,
`FrameHost::frame_refused`), stamped when the loop
delivers it, since a bridge reads no clock; a frame handed to another
configuration, or to none, while presents wait on a latch finishes those
unseen, the display they wait on having been replaced. A window closed first is
told nothing. The serials live on the session's own window records, so
tracking a frame's fate allocates nothing; each window is told its fates in
serial order, and a later serial answers for every one before it.

### Lending a window the display's frames

A window promoted to the whole screen is offered frames the display's driver
allocated, where the display lends any, shows the window on a layer and they fit
it, so its client's GPU draws what the display scans (`lend::FrameLender`,
`plans/GPU.md` GP9.18). The lender runs once a turn of the loop, after the turn's
frame went:

- **Offered, then asked for.** The session tells the window `FramesOffered`, and
  asks the display for nothing until its client answers `TakeFrames`: a client that
  never does, or whose device cannot draw in them and gives them back, is not
  offered them again, and one that asked and could be lent none is, a second later
  at the soonest. No more than one set is made in a second, however often a client
  gives one back and asks for another.
- **Granted for a device.** Each region is granted to the window's process on
  `Lent` terms, so it reaches them with its GPU alone. The session holds its own
  mapping, which it reads as it reads the client's own frames.
- **Kept while the window is on the display.** Others over it, a blur or a recording
  take nothing from it: the desktop composes from the frames where they lie
  ([the window manager](wm.md#frames-the-display-lends)). The loan ends once the
  window is hidden or another has the display to itself, as the display goes dark or
  is lost, and at the client's own resize. A dark display lets go of nothing it
  reads, so a client left drawing in its frames would wait on it until the screen is
  lit. The client is told `FramesTaken`, a present naming one of them is refused
  from then on, one not yet shown is owed its fate unseen, and each buffer is freed
  once the display reads it no more.
- **Its picture is copied out for that memory to be lent again**, off the loop: a
  thread copies the window's newest frame into the session's memory, and the window
  shows the copy from then on. Nothing waits for it. A window that presents a frame
  of its own first needs none. Where no memory is to be had the picture stays where
  it lies and the copy is tried again a second later, no other set being lent
  meanwhile.
- **A frame is the client's again once the display is done with it.** The answer to
  a present is held while the display may read the frame it hands over, and sent
  as the flip that let go of it is reported.

## One composite per frame deadline

The loop wakes as fast as its sources produce work, and a hand on a mouse
produces pointer samples several times faster than any screen shows a frame.
Compositing once per *wake* therefore spends whole frames' worth of blending on
pixels the next sample overwrites before a scan-out ever reads them.
`FramePacer` (`src/pace.rs`) is the frame deadline that stops it: damage
accumulates in the compositor between deadlines, and `FramePacer::admit` lets
the loop composite and present once a deadline arrives.

- **Latency is paid only where a frame would have been wasted.** A frame whose
  period has already elapsed — the first after an idle desktop, a click, a
  keystroke, any interaction slower than the screen — is admitted on the very
  wake that produced it. Only a producer outrunning the display is held, and
  only until the frame it is racing.
- **One shot, never a tick.** A held frame shortens the loop's park to the
  moment it comes due, through the same `park_within` fold the clock, the
  reveal, the lock and the frame report use. Nothing held arms nothing: an
  idle desktop parks on exactly the deadline it would have had, and the pacer
  costs it not one wake. `admit` holds only a frame that is *not* yet due, so
  the deadline it arms is never zero-length and the loop cannot spin between a
  refusal and its frame.
- **The period is the output's own.** One frame of the rate the output scans
  at, as the display service states it (`RefreshRate`, assumed 60 Hz for a
  firmware framebuffer that states none), held by the compositor and handed to
  the pacer and to every animated surface alike — the same fact whether a frame
  carries an animation step or a drag, so no surface is woken for a frame the
  pacer would then refuse. The session publishes the rate to applications in
  the desktop record, and a rate that changes alone republishes it.
- **An undamaged frame is never held, and never starts the period.**
  Presenting one moves nothing, and it is what re-reads the frame counters as
  idle for the monitor's Resources page — so holding it would suppress that
  reading, and starting the period would put the next real frame behind a
  frame that changed no pixels.
- **What the session animates is stepped only on a frame that is due.**
  `animate` steps the screen fade, the pointer aids, the lock screen, a
  authorisation prompt, the screensaver and a dissolving backdrop only when
  `FramePacer::due`, so a burst of input between frames costs no animation
  step at all. What each owes next is folded through
  `FramePacer::step_deadline_ns`, which never parks to before that frame, so
  an animation left overdue between frames waits for it rather than spinning
  the loop.
- **The compositor owns the damage; the pacer owns only the clock.**
  `Compositor::has_damage` answers whether the next present would send a
  pixel, so the two cannot disagree about whether a frame is owed. A clock
  that jumped behind the last frame admits rather than freezing the screen for
  the length of the jump.
- **A dark screen still paces the applications.** A present is answered once
  the latch shows its frame, and a frame is latched as one is composed, so
  while none can reach the screen — the saver dark or drawing on the display
  itself, the lock not yet covering, no display held — none would be. The
  pacer's dark half has the latch run once a period instead
  (`FramePacer::answers_due`), which costs no composite; its one shot is armed
  only while an answer is held, and folded past the background override, so an
  application is held to the same pace with the screen off as on and never
  stalls behind it.

The fade out taken on the way to a log-out or a user switch is *not* paced: it
runs on its own timed park with the seat still held, because it is the last
thing the session draws and must complete before the screen is handed on
(see [fading the desktop in and out](#fading-the-desktop-in-and-out)).

The period is one frame of the rate the output states (`OutputMode::refresh`),
or of `RefreshRate::ASSUMED` where it states none. A display that shows each
frame from its next flip paces the frames itself: until it posts the latch a
frame is held with no deadline, and the latch is what wakes the session.

## Carrying a drag

A drag is the fourth thing that can hold the seat, after the menu chain, the
lock and the prompts: the seat drain feeds it every pointer and key event
while it is carried (`drain_drag`), and nothing behind it is reachable. It
begins only from the window that holds the press — `DesktopShell::begin_drag`
checks the router's own record of that press (`pressed_in`) — and takes the
pointer from that window, which therefore never sees the release it lent.

- **Only what the drag shows and what a slot matches cross** (`DragItems`):
  the pressed item's name, the ending its listing hides of it and the filetype
  its volume records, the count, and the class picture of each of the first
  four items with where its picture stood in the window, from the press — an
  asset id the desktop looks up. An application bundle or a RISC OS
  application also carries its own picture (`DragOwnIcon`), a shortcut to one
  by the path it resolves to: its absolute path, at most `ICON_PATH_MAX` bytes
  and refused unless its last component names what it says, and the version
  its listing named. The session reads that picture under its own identity —
  the icon the bundle's signed manifest declares, the application's own
  sprite — and nothing of it returns to the application, as for an *Open With*
  row's bundle. Thumbnails and folder content cards stay the class picture: a
  whole file's decode for a picture shown a second, and one no path names.
  Each motion asks the
  session router which place the pointer is over (`drag_place`, which
  allocates nothing): an icon-bar slot, one of the dragging application's
  *own* windows (the window engine's attested ownership decides, so another
  application's window is never described to it), the desktop — the folder
  icon under the pointer, at the desktop listing's revision, or the Desktop
  folder itself — or nothing. What is there — what a slot's application does
  with the file, the folder a desktop drop lands in — is resolved
  (`drag_surface`) only as the pointer arrives somewhere new.
- **A slot takes one openable file.** Its application takes the file when the
  bundle the desktop launched it from declares a type the name, else the
  recorded filetype, resolves to, by the one matching rule "Open With" uses; the slot is lit with its hover look
  while it would take the drop. A drag of several items, or of a folder, is
  never offered to a slot.
- **Another application's window may place the one file.** Over such a window
  the place carries the window and the point (`DragPlace::AppWindow`), and its
  slot's answer is asked once as the pointer arrives and carried as it moves
  there (`take_window_answer`). One openable file is offered to the window at
  each point, a numbered `FileOffered` per input batch, apart from the reports
  the dragging application is owed (`OwedReport::File`, so a batch may owe
  both); the window that is left is told with `ItemsOfferEnded`. The window
  reads the file's media type for the offer standing (`OfferedFile`, posted)
  and answers whether a drop places it (`FileOfferAnswer`), which the pointer
  shows as a copy; only a drop at the point of the offer the window answered
  places it — one let go before it answered there is its slot's — concluding
  `DragConclusion::Placed`, and the source hands the file over read-only with
  `PlaceDropped`, which the session
  relays to the window's owner as an `OpenEntry::Placed`, consuming the grant
  whatever it answers. A drop the window does not place is its slot's.
- **The application decides every folder drop.** Over its own windows or the
  desktop the session sends one numbered report per input batch
  (`WindowServer::report_drag`, `WindowEvent::DragOver`, with `Shift`) and
  shows the application's answer (`DragVerdict`) on the pointer: the
  `DragCopy` or `DragMove` cursor, or the plain arrow. Arriving somewhere new
  shows the arrow until that place is answered, as does a change of `Shift`,
  and an answer to a report made before either is not shown. Over the desktop the folder's path
  is held for every report of the place the pointer is on (`QueryDragSpot`),
  so a report a later one superseded there still reads it and the application
  answers it rather than refusing; the folder resolved again from the
  desktop's listing — re-sorted, or settled in a layout a settings change
  made — owes no report, since the application is told the same folder. It is
  the only path that crosses, and it is the session's own, which confers
  nothing. The folder icon a drop would land in is lit while the answer
  accepts it.
- **The drop does what the pointer showed.** The press coming up concludes
  with a `DropSite` — the application slot, a window and a point in it, or the
  desktop folder, with the operation shown — and the application performs it
  under its own authority. A place with no answer yet, or one refused, drops
  nothing.
- **What is carried is shown as its listing shows it** (`drag::stack`). One
  item is the large tile a listing draws — its picture through the artwork
  tier with its soft shadow, above its name less the ending the listing hides,
  cut in its middle so its extension stays — in the selected state for an
  application's drag, held so the pointer stays on the point of the picture
  the press held. A save is the document's tile, held where the press held
  the panel's picture. Several items are a stack of their pictures at two
  thirds of a tile's, fanned up and to the left, the pressed one in front
  wearing the count: each flies from where it stood in the window to the
  stack, one after another, over `MotionInteraction::DragGather`. Once
  gathered the front card moves with each input batch, and each card behind
  replays the pointer's path a sixth of that span after the one in front of
  it, so the stack trails the pointer while it moves and closes up when it
  rests. Each card is a window of its own that nothing can be dropped on,
  raised above everything, painted once and then only moved; it is painted
  again only when its artwork lands, and laid out afresh when the fonts, the
  theme or the scale change. A card asks for the item's own picture where it
  carries one (`IconRequest::from_carried`), and before the session withdraws
  the thumbnails nothing asked for, the stack asks for every card's
  (`want_drag_artwork`), so a sprite still being produced is kept. Reduced
  motion places the stack at once, and a stack at rest asks for no frame.
- **Every way out is an answer.** Another button or `Escape` ends it on
  nothing; the source window closing ends it with no one to tell; the screen
  locking ends it on nothing rather than leaving it to resume past the
  unlock; a window dropped on that closed meanwhile is a drop on nothing.
- **The desktop's own icons are carried on over a window.** A press carrying
  icons in the desktop's layer would draw them beneath any window it crosses,
  so the moment it holds them over an application's window the desktop lends
  the press to the carrier (`Desktop::carried_cargo`, `lend_carry`,
  `begin_desktop_drag`): they leave the desktop's layer, drawn nowhere there,
  until the drag ends; let go over a window in the batch that reached it, they
  stand where they stood, since it was never offered them. Each window
  under them is offered them at once and then once per input batch
  (`ItemsOffered`); its answer shows on the pointer, and only its owner reads
  them (`DesktopShell::offered_items`) — each icon's absolute path and the node
  its listing showed, a drive by its volume's place in the storage catalog.
  Dropped on a window whose answer stands, its application performs the drop
  under its own authority. One file is offered as a file too, under the same
  number (`DesktopReport::file`, the icon a regular file alone): a window that
  answers it places it at the point it is let go, and gave no answer for it
  as an item, has it placed (`DesktopDrop::Placed`) — the session opens it
  read-only on its file worker (`DesktopCall::Place`) and queues it for the
  window's owner as an `OpenEntry::Placed`, its icon staying where it stood;
  a file that cannot be opened or handed over is said in the desktop's own
  notice. Let go before the window answered for that point, the icons stand
  where they stood. Brought back over the
  desktop the pointer shows a
  move, and let go there the press is put down where it was released
  (`Desktop::put_down_lent`); ended any other way, a lock among them, they
  stand where they stood again (`Desktop::restore_lent`).

## Nothing the desktop reads or writes happens on the serve loop

The serve loop owes the user a frame, so it performs no blocking I/O at all: not
in response to input, not while painting, and never because a control's value
changed. Six things it needs are I/O of arbitrary length on arbitrary
hardware — listing a directory (`fs_open` + `fs_readdir`), preparing the
wallpaper (a bounded read, then a sandbox round trip), decoding an icon,
publishing the user's desktop settings (a store round trip through the app-data
service), reading which programs there are (the library's two documents, and one
`AppInfo` per installed bundle), and the filesystem calls the user asks the desktop
for (opening what a pick chose or a document opened from the desktop, making a
folder or a shortcut). Run on the session's own task any one of them stalls the
compositor, the seat drain, and every application blocked in a window call for
as long as the disk takes. All six therefore run on `lib/rt` worker threads.

The arrangement is the same shape six times, and the shape is a **desk**: a
host-tested state machine (`tairix_browse::ListingDesk`, `WallpaperDesk`,
`tairix_icon::ArtworkDesk`, `tairix_util::defer::JobDesk` for the settings
publish, and `tairix_util::defer::JobQueue` for the program reads and the file
calls, each of which is its own and answered in turn) holding what each consumer
asked for, what has come back, and the staleness rule that discards an answer
for somewhere the desktop has since left. A file call too many for the queue's
bound is refused with its reason rather than queued without limit. The `Run` binary adds the three
things a real program brings — the runtime's futex mutex for exclusion, a
condition variable the worker parks on with nothing to do, and one byte on a
pipe whose read end is a wait-set member. So the session learns an answer landed
through the very loop it already parks in: no new ABI, no second wake mechanism,
and nothing anywhere spins.

**A desk hands a job out by taking it, never by copying it.** The request and
the answer are one thing: storing an answer clears the request it answers, so a
worker that has just delivered finds no work and parks. Leaving the request
standing is what turns a desk into a busy-poll — the slot becomes workable
again the instant it is answered and the serve loop runs the same job again for
ever. Two desks did exactly that, and the desktop's listing worker read one
folder about 150 times a second, waking the compositor on every completion
(`plans/FIX-DESKTOP.md` DESK-17).

**Collecting an answer never asks for one.** The wake is shared by every worker,
so it says nothing about the folder: the icon column asks for a listing only when
it must be read whole (`Desktop::relist`), and on a wake it only collects the
one it is owed (`Desktop::resume`) and the changes its folder's watch reported. Asking on the wake instead costs a directory
read and a second wake for every unrelated completion — every icon, every
wallpaper thumbnail.

**A re-list is answered only by a read that began after it.** A re-list is asked
because the folder may just have changed, so a read already under way — which
may have started before the change — cannot answer it. `DirectorySource::refresh`
carries that to the desk, where `ListingDesk::refresh` stamps the request and a
read that began before the latest stamp is dropped and the folder read anew;
asking again for a folder whose read is merely under way (`take`) joins it.

- **Listing consumers, named rather than counted.** The icon column and each
  pick (`ListingClient::Picker(PickId)`) have a slot of their own, and the
  readers serve them round-robin, so a picker walking a deep tree can never
  hold the icon column's re-list, or another pick's, behind it. A pick's
  folder watch reports under a wait-set token of its own (`PICKER_WATCH_BASE`
  plus its number, clear of every fixed token by a compile-time assertion), so
  a drain is asked for the pick it names.
- **A reader per volume.** The listings, watch drains, folder probes and file
  calls are routed by the volume they reach through `lib/browse`'s lane policy
  (`tairix_browse::lanes`, the file manager's own): one reader serves a lane at
  a time and a spare starts whenever every reader is busy, so a hung volume
  stalls only the picks and the icon column's reads on it. The icon artwork's
  readers route the same way, by the file each decode reads, and an eject holds
  its volume's lane off them (`lanes::hold`): from the moment the hold waits no
  icon reader takes work there, and the eject is made once the decode under way
  there has ended. The routes are read from the namespace's view bindings, and
  again whenever the mount table moves.
- **The icon column's folder cues ride the same worker.** Its folders are
  probed through the shared `Probes` desk, after the listings and watch drains
  a user is waiting on. The serve loop resolves the shown cues
  (`Desktop::resolve_occupancy`) when a listing, a reported change, a settings
  change or a probe batch lands, so each lands as the cells whose picture
  moved. A reported change to a folder, or a re-list, drops what was probed of
  it. The picker does not probe, and with no worker no folder is probed: the
  column draws plain folders rather than reading on the loop.
- **The picker gains a real pending state.** `Browser` records the navigation
  and *moves nothing* — not the location, not the entries, not either history —
  until the listing arrives; `Browser::resume` commits it. A listing that is
  refused when it does arrive drops the pending navigation and leaves the view
  exactly where it was, so a refusal is reported in place rather than stranding
  the user in a directory the session could not read. While a read of somewhere
  *else* is in flight the listing area says so (`Listing…`), because the items on
  screen belong to a directory the user has already asked to leave; a re-read of
  what is already shown keeps its items, so a re-list cannot flicker.
- **One lock, every desk.** The listing desk, the `Watches` desk the listings'
  watches are held in, the probes and the file calls share the readers' one
  lock. A consumer taking a listing
  is what commits the watch armed with it, joining its `DirWatch` member to the
  session's wait-set as it does (`Took::commit`); a consumer dropped — a closed
  pick — lets its watch go, and the watch withdraws its member before its
  descriptor closes. With no reader the session reads and drains on its own
  task instead, so the desktop still follows its folders.
- **Each wallpaper preparer owns its own sandbox.** The icon rasteriser keeps
  the loop's own sandbox handle, untouched and deliberately not `Send`; the
  session runs one preparer thread per online CPU, and each creates its own
  capability-empty worker inside itself — spawned only when it first has work —
  so no sandbox handle ever crosses a thread boundary. Previews render on as
  many preparers at once as the memory band allows: all of them while memory is
  plentiful, one otherwise.
- **A wallpaper brings the layer it lays (`Paper`).** The desktop's layer over a picture
  that hides all beneath it is that picture and the icons, so the preparer copies the
  picture for it and the serve loop draws the icons alone. Laying a screenful there held
  one frame of the arrival up for five frames' time. A picture with margins, or one the
  heap had no room to copy, is laid by the loop as any whole repaint is.
- **A closed window's previews go with it.** Every close is recorded in the
  session's window table, whichever path closed it, and before its next park
  the serve loop withdraws that window's waiting previews from the desk and
  lets go of the regions it granted. Only renders already under way finish,
  into nothing, so reopening windows cannot queue decodes ahead of another
  client's or pin regions in the desktop.
- **A refusal travels with the answer.** `stderr` is one descriptor and a
  formatted line reaches it in several writes, so a worker stating a reason where
  it noticed it could interleave with anything else writing at the same moment.
  The worker answers *why* instead; the serve loop states it, once, on its own
  thread.
- **A refused thread is not a failure.** A kernel that grants no thread, or a
  pipe it refuses, is stated once and that work happens on the serve loop —
  exactly where it used to be. Slower under load, never wrong.
- **A settings change is published off the loop, and adopted only once it
  landed.** Every route into the desktop's settings — a row chosen from the
  backdrop menu, and an `Apply` or an `ApplyFiles` from the Settings
  application — submits to the settings worker and adopts nothing. The worker
  publishes to the desktop's own app-data scope and answers with what the store
  then holds; the serve loop adopts *that* on the wake it nudges, and
  re-lays-out, re-lists, and re-prepares the wallpaper only for the change the
  answer actually names. So the adopted state and the published document can
  never diverge, and neither can freeze the desktop. A refused publish is
  stated on `stderr` and adopts nothing, leaving the desktop showing the
  settings the next login would restore.
  - A store that could not be read at login leaves the desktop on the
    defaults, and nothing is published over them: a publish replaces the whole
    document, so it would wipe every setting the store still holds, the file
    manager's among them. Until a read succeeds the worker reads the store in
    place of each publish asked for, and the change is answered
    `Errno::Stale`; once one does, the desktop adopts what it read and the
    next change is published over it.
  - The `Desktop` notice carries a settings generation that moves only when a
    landed publish changes the file manager's settings, so the file manager
    reads them again exactly then. Each session starts its count at a value it
    draws, since every session on the machine publishes the one notice in
    turn.
  - The chooser's `PINBOARD_ENDPOINT` call is answered when the *store* has
    spoken, not when the request was decoded, so the chooser still reports
    whether its document was actually published. A request the user's next
    gesture overtakes before any worker took it is answered there and then, so
    no caller is left parked on an answer nobody will produce.
- **The programs are read off the loop too**, by one worker
  (`ProgramWorker`) with two jobs: the library, which is two configuration
  documents, and the walk of the installed stores, one `AppInfo` per bundle and
  far more than a frame's worth of reads. Opening the launcher asks for both, the
  library first; the popup opens on what is already in hand and adopts each as it
  lands. The file-type associations and the bundle identities arrive as *one*
  snapshot, because one walk finds both — so a click can never open a file with a
  bundle the identities no longer name. The first walk is the longest read the
  session makes, so it is asked for before anything else and nothing waits on it:
  until it lands a slot wears its neutral label, a program states no facts and is
  not offered to an administrator, and a document opened is answered that the
  applications are still being read. When it lands, the programs opened from the
  library meanwhile are started (`Programs::take_opened`) and the windows opened
  meanwhile are given their title icons. The library itself, and whether Settings is
  installed, are read with what the first frame is drawn from, so the launcher and
  the system menu are whole as soon as there is a desktop to open them on.

### Text never waits on the font service

The font service is another process, and every glyph or line metric the
desktop has not drawn before is a round trip to it, as slow as the reads that
answer it. So the session draws without waiting
(`tairix_font::defer_fetches`): a miss draws a provisional answer — no ink, on
the console's own advance — and is recorded, and one font worker, the only
thread that waits on the service, fetches what each frame recorded once the
frame is presented. When a fetch lands, the end of that turn lays out and draws
again everything drawn from a provisional answer (`refit_text`): the icon bar,
every window title band and nothing else of the window, the desktop's icon
cells and nothing of the ground between them, an open menu chain (a plate the user dragged keeps its place), the tooltip, a
carried drag's tiles, the lock, the trusted picker,
and the prompts and alerts, which are measured again and keep their centre if
their size changed. That redraw of all the text the session shows is also the
contract the font client's held glyphs rest on: what the glyph cache let go of
while it was on screen is kept until the fetch after such a redraw, and only
what the redraw did not draw goes then. With no thread to fetch on, the serve
loop fetches text as it draws it.

## Running-task list ↔ window stack

The taskbar models a running-task list — one entry per top-level window, with
the click-to-activate / minimise rule — but owns no window manager, and the
window manager owns no task list (`AGENTS.md` §17.4). `TaskBridge` is the glue
between them. A task is named by a `tairix_taskbar::TaskId` and a window by an
opaque `tairix_wm::WindowId`, so the bridge owns the correspondence: it mints a
stable task id per window it tracks and never reuses one, then translates
between the two whenever the bar acts on a window or the window manager moves
focus. Each operation is total and fails closed (`AGENTS.md` §2.9):

- `open` adds a window to the compositor, lists it as a running task, and shows,
  raises, and focuses it (a freshly opened window takes focus); it opens nothing
  only if the task-id space is exhausted;
- `close` removes the window from the compositor and its task from the bar,
  dropping focus if the closed window held it; an untracked window is a no-op;
- `raise` shows, raises, and focuses a window — what choosing a cell in the
  bar's hover picker asks for, and what a click on the slot of an application
  with a window to raise asks for — and is a no-op for an unknown window;
- `minimize` is the title bar's own control's counterpart: it marks the entry
  minimised, hides the window, and drops focus if it held it;
- `sync_focus` mirrors a window-manager focus change (the user clicked a window
  directly, or pressed the desktop) back into the bar's highlight, returning
  whether the highlight moved so a click on a window that owns no task neither
  blanks the highlight nor forces a needless repaint.

`DesktopShell` drives the bridge: `open_window` / `close_window` manage the
lifecycle, `handle` applies a `WindowChosen` outcome to the compositor and
mirrors a window-manager focus change into the bar, and the focus move uses the
window manager's new `InputRouter::focus` / `unfocus` (validated against the
compositor, fail-closed) so focusing a task by id keeps the keyboard owner in
step. The bridge holds no pixels and grants itself no authority — the
compositor, the router, and the taskbar are the embedder's, passed in per call.

## Driving the desktop from a live input stream

`DesktopShell` composes the four pieces above — the `DesktopSession`, the
`SessionInputRouter`, the `TaskbarPresenter`, and the `TaskbarRenderer` — into
one event-driven frontend, closing the long-open "feed the router and presenter
from live device events" thread. A real desktop runs a loop: read the pending
pointer events, route each, perform the session-level effect of a taskbar
action, and bring the on-screen bar back in step. `DesktopShell` runs exactly
that loop over an injected `InputSource` seam (a real pointer/keyboard channel
on a running system, an in-memory queue in tests, `AGENTS.md` §7):

- `pump(source, &mut Compositor, now_ns, &mut outcomes)` drains one batch into
  a caller-owned buffer, applying each event in order, and stops at the next
  **edge** — any event but a motion or scroll sample — saying where it stopped
  (`Stopped`). Routing an edge can hand the seat to another holder (a menu
  chain, the lock), so the embedder routes the batch before draining the rest
  into whoever holds the seat then; samples never move the seat, so a burst
  of them drains as one batch. To avoid flooding an app with a dense gesture,
  an adjacent run of one gesture over one window is folded in the batch:
  pointer motions collapse to the latest position, and wheel scroll in one
  direction sums into a single delta (a reversal ends the run, because a turn
  that clamps at a range end is not recovered by the turn back). Every sample
  still drives the window manager's own hover and drag state, so the folding
  is safe. Outcomes are `Ignored`, a `WindowManager` action the embedder may
  observe, or a `Taskbar` response, each `Timed` by the input it came from (a
  folded run by its newest sample). Each event is applied at the time the
  source states with it — a pointer record's from the seat, a touch gesture's
  from its frame or the deadline that ended it — so a click's length, a
  double-click's gap and a hover's dwell are the user's, however a wake or a
  stall split them: two single clicks a stalled desktop drains together stay
  two clicks;
- a taskbar response is applied where the shell's own state suffices (a task
  activate/minimise outcome drives the compositor) and the bar is
  re-presented straight from the taskbar's drained per-surface repaint latch.
  Every model change that alters what a surface draws latches that surface, so
  an opened/closed popup, a fold, or a changed task highlight reaches the
  screen without double-painting, while a motion that crosses no control —
  over the desktop, over a window, or over dead space on the bar — repaints
  nothing at all;
- the frame is settled **once per batch, at one site**: one taskbar present,
  one active-frame sync, one cursor refresh, whether the batch held one event
  or sixteen. All three read *current* state rather than the event that
  changed it — the present repaints the union of the surfaces the batch
  latched, the sync compares the current focus against the shown active
  frame, and the cursor follows the pointer's latest position — so settling
  once leaves the desktop N settles would have left. Each batch settles
  before the next is taken because the next batch's owner lookup hit-tests
  the windows the taskbar presenter placed: a surface an edge opened must be
  on the compositor before the rest is resolved. A batch that found no event
  settles nothing, so an idle wake is free. `handle` is the single-event form
  of the same thing: apply, then settle;
- a faulting `InputSource` ends the `pump` with its `Errno`; the events drained
  before the fault stay applied and are settled, so the screen never shows a
  state the model has left, and the embedder replaces or re-polls the source.

One wake's whole drain is library code, host-tested, rather than part of the
freestanding serve loop. `SeatDrain::wake` drains the pointer batch by batch
into whoever holds the seat — the menu chain while it is open, otherwise the
shell — then the keys, each only while the shell still holds the seat; what
the lock is handed stays queued for `drain_locked`, and the screensaver's
waking gesture drains through `drain_away`. Every keyboard drain takes its
keys through `DesktopShell::poll_key`, which keeps the seat's modifier state
current whoever holds the seat, so a click after a grab is not stamped with a
modifier released during it. A chain is settled — presented, then answered —
once per drain phase that changed it, and before input is handed on, so the
next holder never hit-tests a plate that has gone. What only the program can
act on (the window channel, launches, the session authority) leaves through
`SeatRouter`, each outcome timed by its input beside the wake's own `now_ns`:
the desktop's icons pair their clicks, and every `WindowEvent::Pointer` an
application is sent carries (`at_ns`), the time the input happened, while the
clock and every deadline read the wake's. A channel fault comes back as its
own `Errno`, so a seat lost in any drain ends the session with the seat-lost
exit.

The shell holds no framebuffer and grants itself no authority: the `Compositor`
is the embedder's and is passed in on each call. A loaded notification-icon set
is installed with `set_icons`, a running app's window raised with
`raise_window`, a title-bar drag armed with `begin_move`, and the desktop torn
down with `teardown`. A
response the shell cannot perform with its own state — launching an app,
opening the file manager — is surfaced as a `ShellOutcome` for the embedder,
which holds those capabilities (`AGENTS.md` §16.5).

## Live device input source

The `InputSource` the shell `pump`s is now backed by a live device channel.
`DeviceInputSource` (the `device` module) wraps an injected
`PointerInputChannel` seam — a capability-checked kernel input channel on a
running system, an in-memory queue in tests (`AGENTS.md` §7) — that hands the
desktop one framed `tairix_abi::input::PointerInput` record at a time. Each
`poll` reads one record and decodes it through `PointerInput::from_bytes` into
the `lib/input` `InputEvent` the window manager and taskbar route: a `MovedBy`
record's relative displacement is accumulated — saturating, clamped to the
screen rectangle the source is constructed with (an empty screen is refused
at construction), starting at the screen centre, where the session places the
seat and draws the cursor from the first frame — into an absolute
`PointerMoved`, and a `Pressed` / `Released` record becomes a
`PointerPressed` / `PointerReleased` carrying the resolved `PointerButton`.
The user's pointer policy is applied here too, so nothing above sees the
unmapped form: the button order (a new order waits until no button is held,
so a press and its release always map through the same one) and the speed, a
percentage each displacement is scaled by with its sub-count remainder carried,
so slow motion is never lost. Each event leaves timed by the record or touch
frame it came from, or by the deadline that ended a gesture; what the source
keeps for itself — the gesture the lone-modifier rule judges against
keys, the wheel's rate — is timed by the wake, as the keys it is compared with
are.
A `Scrolled` record arrives in scroll units — `SCROLL_UNITS_PER_DETENT` a
detent, a fine wheel's fraction of one as it is — and is accelerated by how
fast the wheel is turning. The rate is measured in scroll units between
separate drains over the last 200 ms: up to eight detents' worth a second is a
deliberate turn and moves as far as it turned, and a faster one is multiplied
in proportion, up to six times, so a fine wheel's small steps accelerate
exactly as a detent wheel's detents would. Turns read in one drain count as
one sample, so a busy session that reads several at once never takes them for
a fast spin, and a reversal or a pause longer than the window starts the turn
afresh. A turn is a gesture as a click is: Ctrl held across one is not the
lone Ctrl that shows where the pointer is.
The accumulation lives here deliberately: the seat channel is
screen-independent, and only this seat-owning session knows the compositor's
pixel extent, so a driver never needs display-geometry authority and a
hostile injector can pin the pointer to an edge but never move it off-screen
or wrap it. The crate holds no input capability of its own — the channel
delivers the bytes and the decode runs above the device (`AGENTS.md` §17.4 /
§19.5) — and a malformed record fails closed with its `Errno` rather than being
misinterpreted, ending the shell's `pump` without disturbing the events already
applied (`AGENTS.md` §5.4 / §2.9). The ABI record itself is the seat-channel
pointer record documented in [Input events](../abi/input.md); it is a
distinct layer from the device-level driver input ABI, not a duplicate of it
(`AGENTS.md` §2.2).

The same source drains the seat's touch channel through a second seam,
`TouchInputChannel`, feeding each frame to the seat's gesture recogniser
([`tairix-touch`](../lib/touch.md)) and handing on what it answers: a
touchpad's motion moves the same pointer a mouse does, already at the user's
touchpad speed and so not scaled again; a touchscreen's place puts the pointer
there; a click the fingers made is the button it names, and a touchpad's own
button maps through the button order as a mouse's does; a two-finger scroll
arrives in scroll units unaccelerated, its rate already in proportion to the
fingers' travel; and a pinch arrives as `InputEvent::Pinch` at the pointer, or
on a touchscreen at the fingers' centre. Every frame queued is fed before a
deadline acts, and the recogniser's next deadline — a held tap's release, a
touchscreen's waiting press — is folded into the park, a wait that times out
for it being served as seat input exactly as a key repeat is. Each source's
press and release reaches the desktop as it happens, so a press whose driver
died before releasing it (D508) is undone by the next release of that button
from any device rather than holding it down for every other one. The touch
settings — tap to click, natural scrolling, the touchpad speed — and the
density a touchscreen stating no size of its own is measured by are applied
with the rest of the input policy, on the loop head and after a resumed mode
rebuilds the source.

## Live keyboard input source

The keyboard's live backing is `KeyboardInputSource` (the `keyboard` module),
the counterpart of `DeviceInputSource`. It wraps an injected `KeyInputChannel`
seam — a capability-checked kernel keyboard channel on a running system, an
in-memory queue in tests (`AGENTS.md` §7) — that hands the desktop one framed
`tairix_abi::input::KeyInput` record at a time. Each `poll` decodes one record
through `KeyInput::from_bytes` into the same `lib/input` `InputEvent` stream the
shell pumps: a `Pressed` / `Released` record becomes a `KeyPressed` /
`KeyReleased` carrying the resolved `Key` (a produced `Char`, or a `NamedKey` —
the wire ABI's twelve function-key codes fold into one `NamedKey::Function`)
and the held `Modifiers`. The `SessionInputRouter` routes a key to the window
manager, which delivers it to the focused window; the taskbar takes no keyboard
input.

It is also the one place a held key repeats. The kernel seat reads every key
down once, whatever its keyboard does, and the source repeats the key held
last — the same physical key, so the keypad's `1` and the main row's are two
keys — under the user's policy: after the repeat delay, then at the repeat
rate, one repeat per drain so a late loop never catches up in a burst. Only a
key that typed repeats, and none pressed while a window reading the keyboard
raw holds it, which repeats what it holds itself. A release of that key,
another key going down or a change of modifiers stops it, and the repeat's
next deadline is folded into the park only while a key is repeating. A key
held across the edge into a lock or into another user's session stops
repeating there. A lone tap of Ctrl or Meta is recognised from the modifier
keys' own records: any other key, a lock included, between the press and the
release spoils it. As with the pointer the crate holds no input capability of its own, and
a malformed record fails closed with its `Errno` rather than being
misinterpreted (`AGENTS.md` §5.4 / §2.9). The ABI record is documented in
[Input events](../abi/input.md).

## Seat-backed input channels

The `PointerInputChannel`, `TouchInputChannel` and `KeyInputChannel` seams
above are backed by the kernel **seat registry**, not by IPC ports: `SeatInputChannel` (the `seat`
module) drains each fixed-width input record from the per-seat, owner-gated
channel the kernel routed the desktop's input to
([the seat page](./seat.md)). The records arrive through an injected
`SeatEventReader` seam — the seat-addressed
[`pointer_read` / `touch_read` / `keyboard_read`](../architecture/syscalls.md)
syscalls (`tairix_rt::pointer_read` / `tairix_rt::touch_read` /
`tairix_rt::keyboard_read`) on a running system,
an in-memory queue in tests (`AGENTS.md` §7) — so the crate holds no seat
lease of its own and stays host-testable (`AGENTS.md` §17.4).

The security property lives kernel-side: each drain is gated on
`CAP_INPUT_READ` **and** owner-gated against the seat's live lease, so only
the session that acquired the seat ever receives the stream — a named IPC
port was deliberately rejected for input, because a port's receive gate is
capability-only and cannot express "only the live seat-lease holder may
drain". The channel's own validation is narrow and fail-closed (`AGENTS.md`
§5.4 / §2.9): an empty drain is `None`, and a drain of anything other than
exactly one whole record (`WIRE_LEN` bytes) surfaces `LengthOutOfRange`
rather than handing truncated bytes to the decoder.

A pointer record, a touch frame and a key record are each a fixed-width drain
from the caller's own seat, so `SeatInputChannel` implements **all three** seam
traits through one shared validation path (`AGENTS.md` §2.2); which records
flow is decided by the reader it wraps — a pointer and a touch reader wrapped
in `DeviceInputSource`, a keyboard reader in `KeyboardInputSource`. Every
wake drains all three, because the seat's readiness includes them all.

Relaying a theme switch to the apps over IPC remains a later increment; the
desktop now reads a live pointer **and** keyboard event stream end to end,
each channel drained from the kernel's owner-gated seat channels.

## Desktop layer surfaces, and what bounds them

The window engine checks a layer caller's kernel-attested `CAP_DESKTOP_LAYER`,
the geometry against the wire bound, and the per-client and per-seat counts.
Everything only the session knows lives in `layer.rs`: the live UI scale the
extent is re-checked against, the work area the surface is clamped onto, which
stacking anchor each depth resolves to, and when both feeds must stop. The
extent is held to its bound for as long as the surface lives
(`fits_layer_bound`): a resize past it is refused as an open is, and a surface a
smaller scale leaves past it is hidden and unfed until its holder resizes it
within.

**The gate is session-side, and that is not a weakening.** A restricted-sender
bind unconditionally requires `CAP_IPC_BIND_PRIVILEGED`, and the seat lease
substitutes only for the reserved-id half of that gate — a session is an
ordinary user process and cannot bind one. So the check is made against the
caller's kernel-attested `Origin::capabilities()` summary, the same unforgeable
fact the kernel would have used, before dispatch touches any state. It is
re-checked on **every** layer operation rather than only at open, so a revoked
grant stops the surface at its next request.

**A layer surface is a user-interface spoofing primitive**, so it is bounded
structurally rather than by trusting its holder:

| Attack | What stops it |
|---|---|
| Reproduce a trusted prompt | The side bound is below the narrowest surface the session draws for a trusted decision. `layer::LAYER_FITS_UNDER_TRUSTED_SURFACES` asserts that at compile time against each, so shrinking a prompt below the bound fails the build rather than quietly opening the hole. |
| Capture a keystroke | Never in the focus rotation, never routed a key. |
| Clickjack | Catches the pointer only on its own opaque pixels. |
| Cover what the user acts through | `Above` is `stack_below(surface, icon bar)`, never the front; a menu raises over it. |
| Watch a credential | Hidden with both feeds stopped whenever the lock screen, the trusted picker, or the authorisation prompt is up. A suppressed sample is dropped, never queued for replay. |

**Every surface the seat admits is fed on its own account.** The session holds
as many surfaces as the engine's per-seat count, each with its own terrain
snapshot, generation and last-delivered pointer, so a second holder never takes
the first one's feeds, and a trusted surface hides every one of them. A layer
surface's window record says it is one, so its own placement is never told back
as a move or a restack of an ordinary window.

**The two feeds** are resolved once a frame. Terrain is *pulled*: the event
carries a generation, so a burst of window movement costs one small event and
the holder asks when it is ready; change is detected by comparing the desktop's
actual shape against a bounded snapshot, which cannot miss a change the way a
hook on each mutation site eventually would. The pointer is sampled from the
tracked pointer and delivered only when it moved — position only, no buttons, no
modifiers, no timestamp, nothing about the window underneath.

Every open, refusal and retirement is a security decision on the log
(`LAYER_OPENED`, `LAYER_REFUSED`, `LAYER_RETIRED`), naming that the holder
receives pointer position; the feeds starting and stopping is `LAYER_FEEDS`. The
decision queue is bounded, and beyond it the count still rises, so a flood is
visible as a flood rather than silently dropped.

## Giving memory back under pressure

The desktop holds the largest reclaimable allocations on a graphical system:
rasterised cursors and notification glyphs, decoded icon artwork, rendered
window furniture, and every window's content pixels. The kernel's
memory-pressure band is one more member of the session's wait set, so a
deepened band **wakes** the loop rather than being discovered by polling
(`AGENTS.md` §2.23); the woken branch runs one `DesktopShell::trim_caches`,
which is the single place the desktop's whole answer lives:

- the cursor, notification-glyph, icon-artwork, and window-furniture
  `ReclaimCache`s each shrink to their pressure-derived target, wiping what
  they release, and
- `Compositor::release_content_under_pressure` runs the content ladder, which
  takes only what nobody can see (see [Releasable window
  content](./wm.md#releasable-window-content)).

Releasing content is only half of the handshake: the session then drains
`Compositor::take_released_notices`, unmaps its side of each released window's
frames and tells the owning app over the window channel, mapping the
compositor's `WindowId` back to the client's window through the same served-
window table every other app-ward event uses — there is no second mapping.
When a window that lost its pixels is shown again, the session drains
`Compositor::pending_redraws` and delivers a `WindowEvent::RedrawRequested`, so
a restored window is asked for them immediately. Only windows the embedder
declared app-presented are ever released, so the bar, the lock screen, the
picker, and a confirmation prompt — which the session paints itself and no
client would redraw — keep their pixels at every band.

Logout or seat loss runs `teardown`, which tears every cache down and wipes
each window's content: a session's retained pixels never outlive the session.

### Read the band before building the caches

A reclaimable cache admits **nothing** while the reported band is the
fail-closed *unknown* it starts in — refusing to charge memory it has not
been told the machine can spare is the right default, and it is why the live
session asks for the band once *before* it constructs its caches rather than
only on the first pressure wake. Skip that first read and the desktop is
correct but permanently cold: every cursor, glyph, and icon lookup misses, so
the bar draws built-in glyphs for the whole life of a session on a machine
with memory to spare. The later read, after the wait-set member is
registered, is a different job — it closes the race with a band that changed
while the session was still coming up, because the kernel reports *changes*.

## Tests

`cargo test -p tairix-desktop-session` covers: the default light start with an
empty library and a closed popup; `set_theme` relaying the new metrics to the
taskbar (observed through a custom theme with a distinctive corner radius);
the fail-closed `UnknownTheme`/`DuplicateId` paths leaving the taskbar
untouched; and `TaskbarPresenter` placing and rounding the bar, reusing its
window across presents, showing the popup and menu while they are open,
re-creating a window an embedder removed, and `teardown` clearing every window.
It also covers `SessionInputRouter` against a **presented** bar, because that
is what the seat resolves against: presses on the bar's buttons and slots
routing to the taskbar while a press over a window or the empty desktop routes
to the window manager; a press (either button) where a window covers the bar
reaching that window rather than the control beneath it, with the buttons that
window does not cover still claimed by the bar, and the bar still winning over
a window stacked beneath it; a scroll over a covered capsule reaching that
window; modal surface modality (claiming off-panel presses and keys); a window
drag continuing while the pointer is over the bar, and a refresh never
interrupting it; the implicit grab keeping a gesture where it started —
including across a chord, where it ends at the *last* button — and handing the
pointer back to whatever is under it afterwards; a pointer resting on the bar
not diverting a keystroke from the focused window; a capsule tap and hold each
asking the session to open the Switchboard at their own section; and a release
the bar does not claim ending the grab.

It covers the pointer's focus, which is what makes hover honest: a window
raised over a hovered application slot taking the hover with it and closing the
window picker (with the pointer never moving), the pointer moving off the bar
onto a window doing the same, a covering window closing handing the hover back
without a motion *and* deliberately not re-opening the picker, a window raised
over the Switchboard capsule collapsing its readout, and the pointer crossing
onto the bar putting out a window's title-bar command.

It covers the desktop's reveal from black: the fade walking the theme's own
session-fade span frame by frame to a fully revealed screen and then asking
for nothing; an idle desktop — and an unengaged lock — leaving the park
exactly the value it was handed; reduced motion revealing at once with no
repaint and no timer; a display refusing a present mid-fade still reaching a
fully revealed desktop; and a refused unlock animating on the session's
clock, shortening the park while it runs and returning it untouched once it
settles.

It covers the library loader (`load_library`): absent stores silent and empty,
parsed stores, the user overlay's per-field override winning, and malformed /
oversized / non-UTF-8 stores each yielding an empty catalog plus one warning
line. It covers the icon bar's service: windows grouped under the process that
owns them rather than one slot per window, a declaration holding a slot with
no windows and leaving on withdrawal, a window alone holding a slot with no
menu and a raising click, a slot keeping its place while it lives, the
strip's bound refusing a further declaration, the manifest-attested identity
(and a bundle with no readable manifest stating only a name, and a process the
desktop did not launch stating not even a version), one manifest read per
bundle with the identity forgotten when nothing runs from it, each slot
carrying only its own process's declaration, and a bundle whose manifest
presents no slot being off the strip by either route — while a manifest that
is absent or will not decode never gives a slot up. It covers the picker's cells (one
per window, captioned, a window with no frame yet carrying no thumbnail, and
the refusal below a choice) and the thumbnail scaler itself. It covers the
shared artwork store (rasterised artwork reaching a slot, refusals cached,
verified pixel shape, one read and one decode per asset and side, the budget
honoured, and a trim then a teardown giving the pixels back). It covers the
library
popup's per-row icons: a row drawing its own bundle's icon, an absent /
over-long / undecodable asset and an entry declaring no icon all falling back
to the shipped app-bundle artwork rather than blanking, only the rows the
viewport shows being resolved at all, and — with a reader that serves nothing
whatsoever — the bar and popup drawing pixel-for-pixel what the glyph-only
desktop draws.

It covers `DesktopShell`: `pump` opening the popup from a press on the Library
button and presenting it, an open launcher showing the library and the facts that
land under it, `set_apps` handing the strip over, the full launch flow, `raise_window`
restoring and focusing a minimised window, hover latching a present of the
bar, fault propagation, `begin_move` arming a grab, `set_icons` installing a
loaded set, and `teardown`. It covers the window host relaying a declaration
and its withdrawal, a secondary press over a slot opening the declared menu as
its own window (and a click away taking only that down), and the hover picker
becoming its own window and its cell choice raising the window it names. And
it covers `TaskBridge` end to end through the shell: `open_window` listing,
focusing, and presenting a new window; `close_window` removing it and dropping
focus; the title bar's minimise hiding it and a raise bringing it back; and
syncing focus to an untracked window.

It covers the Switchboard channel through `serve_switchboard_request` and its
fake seams: a successful publish answering with the session's own `ProcId`
while every refusal stays the plain status frame; an unattested caller refused
on all three requests with the model untouched; `ActivateOwner` raising the
right window and an unknown owner refused `NotFound`; `RestartOwner`
re-launching the recorded bundle and an unknown owner refused `NotFound`; a
malformed frame refused; a capsule gesture sending exactly one `OpenPanel` at
the section the bar chose; a press refused by a still-starting instance held
and opened on its first publish; a pending open the mailbox refuses put back
for the next one; a confirmed power transition the holder refuses reported
rather than passing for success; a pending open delivered on the next successful
publish and never re-sent; a seat report sent only when the unresponsive set
changes, carrying the truthful total when more owners are hung than the frame
can name; and a refused mailbox send attempted exactly once. The `vigil`
tests cover the flagging threshold, the clearing delivery, reap forgetting,
and the bounded `unresponsive_owners` enumeration.

The `launch` module's own tests cover the reserved-status reporting table, the
run-path-keyed `LaunchTable`, and the shared reap flow. It also covers
`DeviceInputSource`: accumulating `MovedBy` displacements into absolute,
screen-clamped `PointerMoved` positions, each pointer button for press and
release, a malformed record surfacing `BadMagic`, a channel fault propagating,
and `into_channel`. It covers `KeyboardInputSource` likewise: decoding a
character press with its modifiers, a named release, a malformed record
surfacing `BadMagic`, a channel fault propagating, and `into_channel`. Finally
it covers `SeatInputChannel`: draining a pointer move, a pointer press, and a
key press from the in-memory seat reader; a drained channel yielding `None`;
a one-shot reader fault propagating then recovering; and the fail-closed
paths — a partial record refused as `LengthOutOfRange` and a whole-length but
structurally invalid record surfacing `BadMagic`.

`pace_tests.rs` covers the frame deadline: the first damaged frame admitted at
once and a whole flood inside one period costing that one frame; a sustained
flood costing no more than one composite per period while still getting its
frames; a held frame arming exactly the time left of its period, never a
zero-length deadline, and folding the park back to indefinite once it is
admitted; a park already shorter left alone; an idle session and every
undamaged frame arming nothing and not starting the period; an interaction
slower than the period never held; an animation's cadence frames never
deferred; a flood of samples stepping the animations once a period, and an
animation overdue between frames parked until its frame; and a clock jumped
backwards — or a long background spell —
admitting rather than stalling. Beside the frame-cost tests, the pacer is
driven as the serve loop drives it: sixteen pointer samples pumped through the
real shell and compositor inside one period, each moving the cursor and so
really damaging the screen, composite *nothing* until the deadline it armed.

`desktop_tests.rs` covers the `Desktop` model: motion over an icon drawing the
same pixels and owing no repaint, and click-on-empty-desktop clearing the
selection; the names shown and pressed following the endings a files apply
hides, a change of them flowing the unplaced icons again; the shared double-click
tracker activating an icon on its second press; keyboard arrows moving the
selection by one icon and by one whole column, wrapping at the ends, `Enter`
activating, and `Escape` clearing; every activation branch (a directory
opening the file manager at its path, a bundle launching, a plain file
resolving its association and launching with the file as its argument, and
an unassociated file refused with a stated reason); a re-list the source
refuses leaving the column empty; a reported change merged in place with only
the cells it moved repainted and the selection kept or dropped by name; and
the selection following a renamed-or-reordered entry by name across a re-list
rather than by index.

`saver_tests.rs` and the `saver/` tests cover the screensaver and its host
over pipes held in memory: the catalogue's order, standing and refusals; a
start's options and ceilings; the conversation's turns, pacing and deadlines,
a relayed font call holding no deadline against the saver; a frame laid on the
window where it changed and opaque; each feed answered to the saver that
asked and to no other; readings and the pressure band held behind a queue; a
kept picture written aside and renamed onto a free name in the user's own
zone; and each way a saver is ended leaving the screen black.
