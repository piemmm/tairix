# PINBOARD — the desktop wallpaper, the Desktop folder, and its settings

This document is the normative specification for the TAIRiX **pinboard**: the
desktop backdrop the user sees behind every window — its wallpaper, the icons
for their own `Desktop` folder, the backdrop's menu, and the per-user
settings all three read.

`AGENTS.md` is binding and wins over this document wherever they disagree.
This spec defers to its companions and MUST stay consistent with them:

- **Desktop icons** — `plans/NEW-TASKBAR.md` T16 owns the desktop icon
  surface and its grid. This document sets where each icon stands on it
  (§4): one the user put somewhere stands there, the others take the grid's
  free cells, and the flow is a user setting instead of a fixed trailing
  column.
  A desktop icon is a **shortcut** — a symlink to a bundle — not a taskbar
  pin: taskbar pinning does not exist, and applications reach the bar by
  running (`plans/NEW-TASKBAR.md` T6/T7).
- **Compositor** — `plans/COMPOSITOR-WORK.md` and `userland/gui/wm` own the
  desktop layer (`Compositor::set_desktop`). The pinboard paints into that
  one layer; it never becomes a window and never gains a second layer. It is
  repainted **per changed icon cell** (`repaint_desktop(area, …)`), never
  wholesale for a selection or a focus change: the desktop is the
  bottom layer, so marking all of it recomposites every window above it and
  re-blurs every frosted backdrop over it
  (`plans/FIX-DESKTOP-SPEEDUP.md` D.11).
- **Icons / artwork** — `plans/ICONS.md` owns the icon asset tiers, the
  sandboxed decode, and the artwork cache. Wallpapers reuse that decode
  posture; they are *not* icons and do not enter the icon vocabulary.
- **Controls** — `plans/GUI-CONTROLS-DESIGN.md` owns every control the menu
  and the Wallpaper pane are built from. No new control family is defined
  here.
- **Menus** — `plans/NEW-MENUS.md` owns the menu chain the backdrop menu is
  one client of (M3.2). This document states the menu's *rows and commands*
  (§7); the plate, the band, the placement, the grab and the dismissal are
  that document's, and no menu shell is defined here.
- **Settings** — `plans/NEW-DESKTOP-SETTINGS.md` owns the application the
  picture is chosen in, and DS4 owns the pane and the two served requests
  §8 describes.
- **Settings stores** — the shared per-user store pattern the settings
  document follows: a bounded, fail-closed, line-grammar text document under
  the user's own `Settings/` tree, exactly as `lib/proglib`'s user overlay
  does.

## Terminology

**MUST**, **MUST NOT**, **SHOULD**, and **MAY** are implementation
requirements.

- **Pinboard** — the whole desktop backdrop: wallpaper, `Desktop` folder
  icons, and the backdrop's own gestures. It is a *layer*, never a window.
- **Wallpaper** — one raster image drawn to fill the screen behind
  everything, according to a **fit**.
- **Fit** — how a wallpaper's pixels are mapped onto the screen
  (`fill`, `fit`, `stretch`, `centre`, `tile`).
- **Backdrop** — the flat colour shown wherever the wallpaper does not
  reach, and the whole backdrop when no wallpaper is set.
- **Picture chooser** — the categorised 16:9 pictures in the Settings
  application's Wallpaper pane, beneath the pinboard's own rows, which is
  where the pinboard settings are edited.

## Status

| id | deliverable | status |
|----|-------------|--------|
| P1 | `lib/image`: baseline + progressive JPEG, reduced-scale decode | done |
| P2 | `lib/raster`: the one RGBA8 resampler, consumed by the icon and wallpaper paths | done |
| P3 | `lib/wallpaper`: settings document, catalog, fit geometry, shipped masters | done |
| P4 | `tools/syshelp`: the wallpaper graphics family | done |
| P5 | `lib/sandbox`: wallpaper render ops | done |
| P6 | `lib/abi`: `pinboard_ipc` | done |
| P7 | `lib/browse`: `GridFlow::ColumnsFromLeading` | done |
| P8 | `userland/gui/session`: the pinboard | done (its menu is the shared chain, `plans/NEW-MENUS.md` M3.2) |
| P9 | the Wallpaper pane in `userland/apps/settings`, over the session's two served requests | done, except the picked-directory listing (§8) |
| P10 | docs, `AGENTS.md` §3, the `plans/` jump-sheet | done |
| P11 | a `Desktop` folder no watch can follow: said once, read again after a save the desktop makes there and as the mount table moves | done |
| P12 | a drop lands as its source steps it (`WindowRequest::DropLanding`): each name it announces stands where it was let go, and a `Desktop` folder no watch follows is read when the drop ends (§4) | done |
| P13 | resting desktop names legible on every ground: near-white over a dark halo on a picture, the luminance-picked ink on a flat backdrop | done |
| P14 | free placement: an icon stands where it is put — carried across the desktop, dropped or saved onto it — its place kept per user in the session's private scope (§4) | done |
| P15 | *Align to grid*: the `grid` key and the Wallpaper pane's row (§2, §4) | done |
| P16 | the backdrop menu's *Tidy Up ▸ By Name / By Date / By Size* (§7) | done |
| P17 | names as a file-manager window shows them: less the endings the file manager's settings hide, ordered by the names shown, hidden items left out unless its settings list them (§4) | done |
| P18 | a pointer over an icon changes nothing about it (§4) | done |
| P19 | volume shortcuts: a `/Storage` volume dropped on the desktop is a link to its identity, opened as Storage opens it and drawn faded while absent (§4) | done |
| P20 | drive icons for the classes the `files.desktop.*` settings tick, `/` as the system drive, each kept under its volume, with *Eject*, *Title* and a refused *Move to Trash* (§4, §7) | done |
| P21 | selecting several icons as a file-manager window does: a band dragged over the backdrop, Control and Shift presses, the selection carried together, and the one-icon verbs saying several are selected (§4) | done |
| P22 | RISC OS applications on the desktop: one runs on a double-click through the bundle claiming them and opens as a folder by *Open as Folder*, and each the listing shows is registered with the desktop's registry (`plans/RISCOS-EMULATOR.md` RO32) | done |

§8 records the capability that is absent.

---

## 1. Shape of the system

```
lib/image      JPEG + PNG decode, reduced-scale decode          (P1)
lib/raster     the one image resampler                          (P2)
lib/wallpaper  settings document + catalog + fit geometry
               + the shipped default wallpaper masters          (P3)
tools/syshelp  plants /System/Graphics/Wallpapers/<Category>/    (P4)
lib/sandbox    wallpaper render ops in the desktop image service (P5)
lib/abi        pinboard_ipc: the apply rendezvous                (P6)
lib/browse     GridFlow::ColumnsFromLeading                      (P7)
userland/gui/session
               the pinboard: layer, menu, settings, service      (P8)
               where each icon stands, and its record       (P14, P16)
userland/apps/settings
               the Wallpaper pane and its served pictures   (P9, P15)
docs           the pinboard page and every touched page          (P10)
```

Nothing about the pinboard lives in the kernel, in a driver, or in
`lib/*` that is not listed above.

---

## 2. The settings document

One document, one engine, one writer.

- **Where** — the desktop session's **published** app-data scope
  (`plans/APPDATA.md` §3.11, landed by AD10). No program spells a path to it;
  the service derives the store from the session's kernel-attested bundle
  identity, so the session is the only principal that can write it and any
  application may read what it says about its own desktop. The
  `<home>/Settings/Pinboard/pinboard.conf` path this stage originally
  specified is **deleted**, with `tairix_wallpaper::user_settings_path`.
- **Grammar** — the one `lib/appconf` `key = value` document engine.
  `lib/wallpaper` defines the closed *registry* over it and no grammar of its
  own. The registry has two readings: a **tolerant** one for the stored
  document (a value it refuses leaves that one setting at its default and is
  named, so a stale value never blanks a desktop) and a **strict** one for a
  document that arrived over the channel (a line outside the grammar, a key
  outside the registry, or a value outside a key's closed set refuses the
  whole document, because a *sender* emitting one is a defect).
- **Keys**

  | key        | value                                             | default        |
  |------------|---------------------------------------------------|----------------|
  | `wallpaper`| absolute path of the image, or `none`             | the shipped default |
  | `fit`      | `fill` \| `fit` \| `stretch` \| `centre` \| `tile`| `fill`         |
  | `backdrop` | `theme`, or bare `rrggbb`                         | `theme`        |
  | `icons`    | `leading` \| `trailing`                           | `leading`      |
  | `sort`     | `name` \| `kind` \| `size` \| `date`              | `name`         |
  | `grid`     | `true` \| `false`                                 | `false`        |

- **Absent is not broken.** Publishing nothing is the ordinary fresh-account
  state: the defaults above apply, silently. A store the service could not
  serve, or a value this build's registry does not accept, yields the default
  for the affected setting *plus* a ready-to-print warning line — the desktop
  comes up calm and says why, rather than guessing at a half-parsed intent or
  dying over a settings document.
- **The session is the document's only writer, by construction rather than by
  convention.** An application publishes only its own scope, so no other
  program the user launches can write this one at all. The session loads at
  bring-up and publishes on every change; the in-memory settings adopt an
  edit **only after the publish succeeded**, so memory and the store never
  diverge. Settings and the backdrop menu do not write it — they ask the
  session to (§6).

## 3. The wallpaper

- **Default set.** The masters ship read-only under
  `/System/Graphics/Wallpapers/`, filed one directory level deep in the
  **categories** `Abstract`, `City`, `Nature`, `Space`, and `TAIRiX`, and
  discovered at build time from `lib/wallpaper/assets/<Category>/` by
  `tools/syshelp` — never a hand-maintained list. A category's directory
  name *is* the label a gallery draws, so adding a category is authoring a
  directory and there is no name → label table to drift out of step.
  Discovery walks exactly one category level and fails the build closed on a
  stray file at the store root or a category name no gallery could offer
  (`tairix_wallpaper::is_wallpaper_category_name`). The default is
  `TAIRiX/tairix-daymark.jpg`, named once by
  `tairix_wallpaper::{DEFAULT_WALLPAPER_CATEGORY, DEFAULT_WALLPAPER}` and
  spelled by `default_wallpaper_path()`.
- **A shipped master is authored no larger than the renderer's own maximum
  destination** (`lib/sandbox`'s `MAX_DESTINATION_WIDTH`×`MAX_DESTINATION_HEIGHT`,
  3840×2160). JPEG entropy decoding cannot skip blocks: every block of the
  *source* image is Huffman-decoded regardless of the requested output
  scale, so a master far larger than any destination costs decode time no
  screen can ever use. This binds the masters this crate ships — the
  shipped-master check refuses a larger one, so it fails the gate rather
  than every boot — not a user-picked wallpaper, which `decode_fitted`'s
  reduced-scale decode and `MAX_WALLPAPER_DECODE_PIXELS` (§5) still bound
  and degrade gracefully.
- **A wallpaper is untrusted input**, whether it is a shipped master or a
  file the user picked. It is read under the session's own identity, bounded
  by `MAX_WALLPAPER_BYTES`, and decoded **only** inside the parser sandbox
  (§5). A wallpaper that will not decode falls back to the backdrop colour,
  reports why on `stderr`, and is remembered as refused so a bad file costs
  one attempt, not one per frame.
- **The read is a streamed whole-file read, not a per-kilobyte one.** The
  session stages every wallpaper — its own backdrop and every gallery
  preview — through `tairix_rt`'s one
  whole-file policy (`read_fd_to_end`, reserved once from the stated size and
  read in `FS_IO_MAX` pieces), so a multi-megabyte master costs a handful of
  syscalls rather than thousands. This is the load path's dominant cost on real storage, not the
  decode: a 3840×2160 JPEG decodes in tens of milliseconds, while reading it a
  kilobyte at a time cost one trap per kilobyte and, behind an SD or USB
  volume, seconds. No consumer may keep a chunk size of its own.
  - ARXFS fetches each contiguous run of such a request in **one** device
    request (`docs/src/filesystem/arxfs.md`). Both halves are needed:
    without the coalescing a 64 KiB syscall still cost ~35 device
    round-trips, which is what made the gallery take seconds behind an SD
    card.
  - **A repeat is served from RAM, and the read size must never change
    that.** Both cache layers admit by memory budget, never by request
    length (`docs/src/architecture/memory.md` §7g/§7m): a size-based
    bypass in either one silently made every run re-read the card and
    re-run the AEAD, which is what left a warm re-open of the gallery
    costing hundreds of milliseconds per master. A whole-file read of a
    hot wallpaper now costs one memory copy per 64 KiB and no device I/O
    at all.
  - **Which half is slow is measured, never inferred.** The two halves have
    unrelated causes when a gallery crawls — a cold cache or a store behind
    an SD card on one side, the sandbox pipe transfer and the decode on the
    other — and the decode is the one thing already known: a shipped master
    decodes in about 15 ms at thumbnail scale and ~90 ms full-screen, so a
    placement costing seconds is never the decoder.
- **Prepared once, per (path, fit, screen).** The sandbox returns the image
  already placed at exactly the screen size; the session holds that one
  prepared surface and composites it as the desktop layer's base, over the
  backdrop colour, which is laid down first — a letterboxed or centred
  placement leaves its margins transparent on purpose, and that is what the
  backdrop is for. It is re-prepared only when the wallpaper, the fit, or the
  screen geometry changes. Nothing decodes, resamples, or parses on a frame
  path.
- **Memory.** The prepared surface is held in the shared reclaimable-memory
  model (`lib/reclaim`), so a machine under pressure drops it and re-prepares
  on demand rather than holding a screenful of pixels the user cannot see.
- **The picture is never cut to.** It arrives whenever the worker finishes, so
  installing it begins a crossfade over the theme's own `BackdropChange` span:
  the arriving picture rises over the backdrop colour at login, and over the
  picture it replaces when the choice changes, margins and all. The desktop is
  painted over the arriving ground once and the compositor mixes that layer with
  the one on screen as it composes (`plans/FIX-DESKTOP-SPEEDUP.md` Stage P). One
  `Fade` and the session's own park
  deadline, so an arrived backdrop arms no timer
  (`docs/src/desktop/session.md`).
- **Fit geometry** is one pure function in `lib/wallpaper`, shared by the
  renderer and every preview, so a preview can never disagree with the
  desktop about what a fit does.

## 4. The icons

The desktop keeps listing the user's `Desktop` folder exactly as it does
today — the same `DirectorySource` seam, the same shared sort, the same
content-type classifier, the same `GridView` cells, the same double-click
engine. What it decides is where each icon stands.

- **An icon stands where it is put.** One the user carries across the
  desktop, drops or saves onto it, or tidies stands exactly there — no
  snapping unless asked for, and over another if that is where it was put.
  Each icon is drawn, hit and repainted as a rectangle of its own, the one
  put down last on top whatever the sort, and the topmost met first; a hit or
  a paint walks the icons the field shows and no more. Every other icon takes
  the next free cell of the grid in listing order and keeps it while the
  field stands; another resolution, scale, density or text size, or another
  order or arrangement, flows them again. The grid is every whole cell the
  work area holds; an icon with no free cell is left off it, as a cell the
  edge would cut always was.
- **Places are the user's own, kept in the session's private scope**: one
  `pinboard.<fingerprint>` key per icon placed — the XXH64 of its name,
  since the key grammar spells no file name — holding where it stands, in
  `PLACE_UNITS` of the grid's pitch so the arrangement keeps its shape through
  a new scale or density and measured across from the edge the icons were
  arranged from when it was put there, its turn in the order icons were put
  down, and the file it was. Only what the user placed is
  kept, at most `MAX_PLACED`. The record is read and written behind the loop
  through the launcher's `RecordMemory` (the durable, live and unconfirmed
  copies, the latest edit winning), so a carry is one write when it is put
  down and a tidy one write for every icon.
- **The record follows the files.** A rename the watch reports — a name going
  and another coming for the same file in one batch — keeps the place; a
  delete forgets it. Once both the record and the folder have been read, a
  place kept for a file renamed while the session was not running follows
  its file, and one kept for a file gone is forgotten. A place the field no
  longer holds whole — a narrower screen, a larger scale — is shown on the
  free cell nearest it, so none piles onto another at the edge, and kept as it
  was.
- **A drop or a save lands where it is let go.** A drag over the desktop
  offers what it carries; let go there, once the dragging application has been
  told the drop landed there, the drop lands as that application steps it
  (`WindowRequest::DropLanding`): `Making` names each item before its first
  write, `Made` says what became of it, and `Ended` closes the drop on every
  way out. An item stands where it was let go from the moment it is listed —
  each the drag showed as far from the drop as its picture was held from the
  press, every other on the free cell nearest the drop — one that replaced
  what had its name moves there, and one skipped, merged into a folder or
  failed moves nothing. A name the application did not announce is none of
  the drop's, however like one it is, and takes the next free cell. Every
  offset a drag states is held to the field before it is used. There is no
  deadline: a landing waits for its steps, and ends with its application's
  end, a fifth drop from one window displacing its oldest, or that window
  going. While an item is written the artwork pictured from inside it is held
  (`ArtworkDesk::hold_under`), so a half-copied bundle is never decoded and
  kept refused, and the item is drawn meanwhile by the picture its drag carried
  (`IconRequest::standing_in`) until its own is read. A save dropped there
  stands under the pointer under the exact name the session's own open made.
- **Carrying an icon is the desktop's own drag.** A press on an icon that
  travels past the shared drag slop carries it, in memory alone, for as long
  as the primary button is held (`SessionInputRouter::holds_primary`); the
  release puts it down where it was let go, following first any motion routed
  with it (`Desktop::follow_press`). Nothing under a carried icon lights. Held
  over an application's window, the press is handed to the seat's drag
  carrier, which carries the icons above the window and offers them to it
  (`plans/FILES-INTERACTION.md` FI43).
- **Several icons are selected as a file-manager window selects them.** A
  press on the backdrop drags out a band (`tairix_browse::marquee`'s look),
  live once past the drag slop: every icon whose picture or name it touches is
  selected as it grows, beside what a press with Control or Shift kept, and one
  it leaves is released unless the press kept it. Escape takes back what it
  selected; letting go keeps it. Control toggles a pressed icon and Shift adds
  one, since a placed desktop has no order to run a range along. A press inside
  a selection of several keeps it, so a carry moves them all by one distance,
  each settling on its own free cell where icons keep to the grid, and a
  release that did not travel collapses it to the icon pressed; a secondary
  press inside it keeps it. *Open* and the keyboard's `Enter`, which act on one
  icon, say several are selected. The selection is a `tairix_browse::Selection`,
  the file manager's own, kept by name across a reorder. The band costs its
  edges: icons whose picture it covers are taken by arithmetic over the grid
  (`GridView::band_cells_within`), only those along its edges are tested part
  by part, and a step repaints the icons whose mark changed and the band's own
  edges (`marquee::report_band`), the band drawn confined to the area repainted.
- **A pointer over an icon changes nothing about it.** An icon shows its
  selection plate and tint, the keyboard focus ring, the lit drop target while
  an accepted drag is over it, and the lift of those carried; there is no
  hover look and no tooltip, and the cursor stays the arrow. Motion over the
  desktop follows a carry and does nothing else, so it repaints no cell.
- **Align to grid** (`grid = true`) settles an icon put down — carried,
  dropped or saved — onto the free cell nearest where it was let go, and onto
  the nearest cell of all when none is free.
- **Flow is a setting.** `icons = leading` numbers the cells from the
  top-left, filling downward and growing a new column to the right (the
  arrangement Windows and KDE use, and the default); `icons = trailing` from
  the trailing edge. This needs one `tairix_browse::GridFlow` variant,
  `ColumnsFromLeading` — the missing fourth corner of an enum that already
  spells its mirror image.
- **Sort is a setting** drawn from the shared `SortMode`, so the desktop and
  the file manager still agree on what "by name" means; it orders the icons
  no one placed.
- **Names are the file manager's.** An icon is named less the endings the file
  manager's settings hide (`files.hide_app_endings`, on by default, and
  `files.hide_known_endings`), and the icons are ordered by the names shown,
  the exact name breaking a tie, as a file-manager window orders them. Each
  landing of those settings hands the desktop their endings
  (`Desktop::hide_endings`); a change of them flows again every icon no one
  placed and repaints the layer whole, since any name may read differently.
  The trusted picker alone keeps exact names, since it is where an application
  is granted a file.
- **Hidden items are the file manager's too.** An item whose name marks it
  hidden (`tairix_path::is_hidden_name`) has an icon only while
  `files.hidden_items` lists them, off by default, so a capture's `.keeping`
  scratch file is never drawn while it is written
  (`Desktop::show_hidden_items`). What is left out is set aside rather than
  dropped: its place is followed through a rename and forgotten when its file
  goes, exactly as an icon's, and showing hidden items puts each back where it
  was put without reading the folder again.
- **A volume shortcut is a link to an identity.** A `/Storage` volume dragged
  onto the desktop or into a folder is never copied or moved: the drop
  answers `DropOperation::Link`, and files.app makes one link per volume whose
  target is `id::<identity>/`, the volume's content identity, so it reaches the
  volume under whatever name it is next attached, and a twin's own key is
  never recorded. The kernel never walks such a target (`plans/SYMLINKS.md`
  decision 10); every surface resolves it through
  `tairix_browse::volume::locate`, which answers Present, Absent or Withheld
  over the mount table it was handed (`LinkTarget::Volume`). A present volume
  opens a window on it, as its `/Storage` icon does; an absent one is drawn
  faded (`IconTile::with_faded`) and opening it states "“X” is not present";
  one attached for someone else is "not available".
- **Drives are drawn, never written.** Each attached volume of a class the
  file manager's `files.desktop.{system,fixed,removable,network,images}` keys
  tick — removable alone by default, the view's root `/` as the system drive —
  is an icon of the desktop's own, named by its volume root so no listed name
  can collide with it, labelled by the volume's title else its catalog name,
  and kept under `PlaceKey::of_volume` (`pinboard.volume.<identity>`), a key a
  listing never forgets, so a drive stands where it was put each time it
  returns. A volume a shortcut already shows is not drawn again, and of twins
  the one `locate` would open is drawn.
- **Presence follows the mount table.** The session reads the mount list
  behind the loop on each mount-table notice, with one read in flight and one
  owed; a read refused before it ran is asked again after the next answer,
  and one that failed waits for the next notice. Only icons whose presence or
  drive changed repaint.
- **The arrows move on the screen**: an arrow selects the nearest icon that
  way, one off to the side counting its sideways distance twice, and meets
  icons stacked exactly on one another in the order they are drawn; with
  nothing selected, or the selection not shown, the first arrow selects the
  first icon shown.

A resting icon wears no plate, so its name sits straight on the backdrop and
is drawn to read on whatever ground is there (P13). Over a picture, whose light
under any one name the desktop cannot know, it is near-white over a dark halo;
over a flat backdrop it takes whichever of near-white or near-black contrasts
more with that colour, with no halo. The shell hands the paint the ground it
actually lays down, so the ink changes when the picture arrives rather than
when the setting does. A name on a state's plate keeps the theme's ink, and the
halo is clipped to the icon's cell, so a cell's repaint still covers
everything it drew. Each resting name's halo is blurred once and kept until
the name shown, the scale or the theme changes, so a repaint
lays it down again rather than blurring it.

A folder on a volume that records no changes — a network share, the stand-in
of a volume that has gone away — is listed without a watch (P11). The desktop
says so once until a watch joins again, on `stderr` and as
`PINBOARD_UNFOLLOWED` (20036) on the system log, and reads the folder again
after a save it made there, when a drop onto it ends (P12) and whenever the
mount table moves, which arms a watch once the volume records changes again.

## 5. Decoding, in the sandbox

Wallpaper decoding joins the desktop's existing sandboxed image service
(`lib/sandbox`'s `imagerender`), rather than standing up a second worker
role: one capability-empty worker, one op space, one audit surface.

- `OP_WALLPAPER_PREPARE { screen_w, screen_h, dest_w, dest_h, fit, bytes }` —
  read the header (`tairix_image::probe`), work out what the composition can
  actually show (`tairix_wallpaper::decode_request`), decode at the smallest
  scale that covers *that* within `MAX_WALLPAPER_DECODE_PIXELS`, resolve the
  placement, hold the source with its sampled rectangle already expressed in
  the decoded image's own coordinates, and answer with the number of
  destination rows one reply frame can carry.
- `OP_WALLPAPER_BAND { first_row, rows }` — resample and place exactly those
  destination rows, and answer with their straight-alpha RGBA8 bytes.
- `OP_WALLPAPER_RELEASE` — drop the held source.

**The file's pixels reach the screen through exactly one resample.** The
placement is computed in nominal screen-model coordinates but the sampled
rectangle is mapped into the held image's own coordinates at prepare time, so
a band resamples the decoded source straight onto the destination. Resampling
twice — once to a nominal size and again into the destination — would cost a
whole intermediate image and soften the result for nothing, since the second
resample can sample the first's input directly. `Tile` is the one exception:
it repeats the source at 1:1 rather than scaling it, so the repeat is only the
right size at the nominal scale, and a decode that landed elsewhere is scaled
to it once at prepare time.

**What is decoded is what can be shown.** `decode_request` asks for the scale
at which the sampled rectangle still carries as many pixels as the rectangle
it fills — no more and no less. Asking for less would leave the resampler
enlarging pixels the file could have supplied; asking for the whole screen
when only a gallery thumbnail is being drawn would decode sixteen times the
blocks for a picture the size of a postage stamp.

Banding exists because a screenful of RGBA exceeds the sandbox's fixed
8 MiB frame bound at anything above 1080p. The bound is a defence and is
**not** raised; the transfer is chunked to respect it. Every op validates its
geometry against what `PREPARE` established, and every failure is a typed
refusal — a worker that crashes mid-band is contained, replaced, and logged
exactly as the icon path already is, and the desktop falls back to the
backdrop colour.

`MAX_WALLPAPER_DECODE_PIXELS` bounds the decoded source a wallpaper render
may hold. A screen so large that no covering scale fits the bound is served
from the largest scale that does, which costs a little sharpness and never
costs correctness or memory safety.

## 6. Applying a change

Settings and the backdrop menu both **ask**; the session **decides,
applies, and persists**.

- **Rendezvous** — `PINBOARD_ENDPOINT`, a reserved, seat-scoped call
  endpoint in `lib/abi/src/pinboard_ipc.rs`. Its bind is authorised by
  `CAP_IPC_BIND_PRIVILEGED` or by the caller's live seat lease, exactly as
  the notification and window rendezvous are: the session that owns the seat
  serves the pinboard shown on it, and nothing else may. The session binds
  it at bring-up and serves it from the one wait-set it already parks on, so
  the pinboard costs no extra thread and no polling.
- **Request** — `PinboardRequest::Apply { document }`, where `document` is
  the *rendered settings document* (§2), bounded and validated on the wire
  and parsed by the one engine on arrival. The wire deliberately carries no
  second encoding of the settings model: a struct of fit/flow/sort
  discriminants beside the document's own grammar would be two definitions of
  one thing.
  - **The session merges it over what it holds.** More than one surface asks
    the desktop to change and none shows every setting: the backdrop menu
    and Settings' Wallpaper pane edit the pinboard keys, its Appearance and
    Accessibility panes edit the appearance keys
    (`plans/NEW-DESKTOP-SETTINGS.md` DS3). Each renders only the keys it
    edits (`DesktopSettings::document_of`) and a key the sender did not name
    keeps the value the desktop has, so one surface cannot undo the other's
    change by staying silent about it — which taking the absent keys as their
    *defaults* would do on every apply. The merge runs on a copy, so a
    document the registry refuses leaves the desktop exactly as it was.
- **Authority** — the session serves a request only from a caller whose
  kernel-attested `Origin` carries the session's own uid; anything else is
  refused and logged. The document is display/config data, never a
  credential: it names a path, and the session then reads that path **under
  its own identity**, so an asking surface cannot use the pinboard to read
  a file it could not read itself.
- **Reply** — the shared status frame: applied, or a typed refusal. The
  identity check happens *before* the document is decoded, so an
  unattested caller cannot even reach the parser. The reply waits for the
  *store*, not for the serve loop: it is sent when the publish lands, so the
  asking surface still learns whether its document was actually written.
- **One adopt path, and it is off the loop** (`AGENTS.md` §28). A request
  adopted over IPC and a change made from the backdrop menu run through the
  very same persist-then-adopt code, so the two routes cannot diverge in what
  they write or what they redraw — and neither of them writes on the serve
  loop. The gesture *submits*; the session's settings worker publishes and
  answers with what the store then holds; the loop adopts that on the wake it
  nudges and does exactly the work the resulting change names. Persist-then-
  adopt is intact — the adopted state is always what the store said — and the
  compositor never stops for a disk. A refused publish is stated on `stderr`
  and adopts nothing.
  - A ticketed request the user's next gesture overtakes before any worker
    took it is answered right there, so no caller is left parked on an answer
    nobody will produce.
- **Reading** is not brokered: a surface reads the published document
  itself, since it is the user's own and a reader needs no coordination.

## 7. The backdrop menu

Button 2 anywhere on the backdrop opens the pinboard menu at the pointer. It is
**the seat's one menu chain** (`plans/NEW-MENUS.md`), not a surface of the
pinboard's own: the pinboard hands over a row model and the desktop's menu
service places, draws, grabs, traverses and dismisses it, exactly as it does an
application's. Its item set is closed:

| item | effect |
|------|--------|
| `Open` | activate the icon under the pointer — offered only over one |
| `Open as Folder` | open the application under the pointer as the folder it is — offered only over an application, a bundle or a RISC OS one |
| `Eject` | eject the drive under the pointer — offered only over a drive, and disabled with its reason where this user may not eject it |
| `Title` | retitle the drive under the pointer — offered only over a drive, its field opening on the volume's title, and disabled with its reason where this user may not retitle it (`VolumeFacts::retitling_by`) |
| `Move to Trash` | offered only over a drive and always disabled: a drive stands for its volume and stores no file, so the row says why |
| `New Folder` | create a uniquely-named folder in `Desktop/` and re-list |
| `Sort by …` | set `sort` (four marked items) |
| `Arrange …` | set `icons` (two marked items) |
| `Tidy Up ▸ By Name / By Date / By Size` | lay every icon out on the grid in that order from the arrangement's corner, and keep each there in one write; one past the cells flows onto a cell left free, never onto one the tidy gave another |
| `Refresh` | re-list `Desktop/` now |
| `Open Desktop Folder` | open the file manager on `Desktop/` |
| `Change Background…` | open Settings at its Wallpaper pane |

`Open` resolves through the very same activation the double-click path uses,
so the two can never disagree. Managing an entry — rename, copy, delete,
properties — is deliberately absent: those verbs live in the file manager,
which owns them whole, and `Open Desktop Folder` is one row away. Offering a
half-implemented copy of them here would be the duplication the charter
forbids. A drive is no file, so none of those verbs reaches it: *Eject* and
*Title* are its own, carried out on the session's file worker through the
file manager's one mount act (`MountAct::eject`, `MountAct::retitle`), and
*Move to Trash* is drawn only to say why it does not apply. An eject first
holds the volume off every session worker that reads it — the icon readers'
lane (`lanes::hold`) and the wallpaper preparers
(`WallpaperDesk::hold_within`) — once the read under way there ends, then
lets go of the watches and follows the session holds there, so nothing of the
desktop's own refuses it as busy.

A press on empty backdrop with button 2 does not disturb the selection; a
press over an icon selects it first, so the menu always acts on what the
user pointed at. Each row's id is its command's own position in the closed set
above, so the gesture that leaves `Open` out shifts no other row's meaning; the
three tidying orders sit on a plate of their own under *Tidy Up*, a row that
only opens it. The
sort order and the arrangement in force are shown as their group's chosen
member — a bullet, disabled, with its reason stated — because choosing what
already holds is a statement of where the desktop is rather than a command.

Escape, a click elsewhere, or an activated item closes it, and the chain
clamps it wholly onto the screen, so one opened at the bottom-right corner
opens inward rather than off the edge. It obeys the service's seat rule: a
menu never appears over the lock screen or the trusted picker.
Every item the session cannot carry out (a refused `fs_mkdir`, a Settings
window that will not launch) reports why on `stderr` and leaves the desktop
unchanged — the menu never fails silently and never dies over a refusal.

## 8. Choosing a picture

The desktop picture is a **section of Settings**
(`plans/NEW-DESKTOP-SETTINGS.md` DS4), not an application beside it. There
is no wallpaper application: `userland/apps/wallpaper` is deleted, and the
backdrop menu's *Change Background…* launches `settings.app` with the
Wallpaper pane as its target.

**Settings holds no authority over the store, and gains none for this.**
Listing the shipped store needs `CAP_FS_ACCESS` and decoding an untrusted
picture needs a `CAP_PROC_SPAWN` sandbox worker. Granting either to the
application that will later carry Networking, Users and Storage is the
ambient-authority god-app that plan's §0 exists to prevent, so the gallery
is **served** rather than hosted:

- the session walks the store once at its own bring-up — `/System` is
  read-only, so the catalog is fixed for the life of the boot — through
  `catalog_categories`, `catalog_entries` and `desktop_catalog`, and answers
  `WindowRequest::QueryWallpapers` from memory, so no directory walk is ever
  on the compositing loop;
- `WindowRequest::RenderPreview` names a **subject** — a catalog position,
  or a screensaver's place in the catalogue `QueryScreensaver` answers, whose
  preview the session reads from `/System` for Black and Dim and from the
  saver's own bundle otherwise — and a size
  within `WINDOW_PREVIEW_MAX_SIDE`, and the session renders it through its own
  sandboxed wallpaper path into a shared-memory region Settings created and
  granted — the one thing its existing `CAP_SHM` already allows — concluding
  with `WindowEvent::PreviewRendered`. Naming a subject rather than a path is
  what stops the request being used to make the session read a file the
  caller chose.

Both are of the same posture as `Connect`: seat-scoped,
capability-free, describing the caller's own desktop and granting nothing.
Both are *reads*: the only write is still the §6 apply.

The desktop renders previews on its preparers — one per online CPU, each
owning its own sandbox — **within a memory budget**: the speculative share of
the machine's memory while it is plentiful, nothing beyond one render
otherwise, and no render at all at critical pressure. A render reserves what
it is known to need before its picture is read (the largest source and its
upload run, `WALLPAPER_PREPARATION_BYTES`), then acquires what its worker's
header-only plan reports (`plan_wallpaper`, priced by
`tairix_image::decode_peak_bytes`). A plan that does not fit beside the
renders under way sends its render back to the head of the queue with its cost
known, to start once that cost fits; a render with nothing else running always
goes on, whatever it costs, with nothing started beside it. A render that runs
out of memory beside others runs again alone; one that runs out alone
concludes `PreviewOutcome::Unavailable`, which Settings asks for again once
memory may have been freed. A decode that outgrows its worker's memory bound
concludes `PreviewOutcome::Refused` at once: a worker under the same bound
would fail it the same way. A window may have no more pending than there are
preparers, so a chooser of pictures uses the machine's cores without being
able to flood them. The desktop always prepares its own backdrop first, so the
picture the user is looking at never waits behind a thumbnail, and the
backdrop and the screensaver's slides hold what their plans report without
waiting. The pane asks for the pictures
on screen first and keeps every one it is handed while memory is plentiful,
only those on screen once it is short (`plans/NEW-DESKTOP-SETTINGS.md` DS19).
What a closed window still has waiting is withdrawn with it and its regions
let go; a render a preparer has already taken for it is refused its memory,
never queued again, and answers into nothing, freeing its slot, so a closed
window costs at most the renders already under way.

A picture in effect that the catalog does not hold — one set before it was
removed from the store — is still offered and still selectable; it has no
catalog position, so its tile draws its built-in glyph and its name.

**Outstanding — offering a picture from outside the shipped store.** The
seam does not exist, so the capability is absent rather than half-built, and
both blockers are decisions for the ABI owners:

- the trusted picker's conclusion (`WindowEvent::FilePicked`) carries only a
  one-shot, owner-bound `fd_redeem` handle and **no path**, so the asking
  surface cannot learn what to write into the settings document; and
- the document names a path the session re-reads under its own identity at
  every login (§6), while the picked handle is owner-bound to the asking
  task and cannot be forwarded — so even a known path would only be readable
  by the session if it can reach it itself.

`WallpaperPath` itself already accepts any absolute session-view path, so
nothing in the settings model needs to change.

## 9. Tests

- **`lib/image`** — hand-built baseline and progressive streams, every
  refusal path, reduced-scale selection, and a fuzz harness over both
  formats.
- **`lib/wallpaper`** — document round-trip, every parse refusal, path
  spelling, catalog filtering, and the fit geometry for every mode at
  landscape, portrait, square, and degenerate sizes. An integration test
  decodes every shipped master, so a master that the OS could not draw, or
  one larger than the renderer's largest destination, fails the build rather
  than the desktop.
- **`lib/raster`** — a 1:1 resample is an exact copy; a reduction weights a
  partly-covered source sample by its real coverage; an enlargement rises
  strictly rather than holding a source sample across destination pixels; an
  enlarged flat region stays exactly flat; a crop enlarges from its own edge
  samples alone; bands reassemble byte-for-byte into the whole image at every
  band height; transparent padding never bleeds its colour and an enlarged
  alpha edge keeps its colour across the ramp; single-pixel, extreme-aspect,
  and degenerate sources; and every fail-closed refusal.
- **`lib/sandbox`** — the three ops against a loopback worker: banding
  arithmetic, out-of-range bands, a band before a prepare, an oversize
  destination, and a malformed image.
- **`lib/abi`** — wire round-trip and every decode refusal.
- **`userland/gui/session`** — the preview desk's policy (the backdrop
  taken before a thumbnail, previews rendered no more at once than there
  are slots and in the order asked, one window's pending bounded by the
  slots, a duplicate refused, an answer freeing its slot, an answer to
  nothing dropped; renders admitted within the memory budget, a plan that
  does not fit waiting first in the queue, one render always going on, an
  out-of-memory render retried alone and then concluded unavailable, and a
  forgotten slide holding its share until it is done), and the pinboard's
  gestures against
  the existing
  fakes: the backdrop menu's row model (its closed row set, the marks on the
  settings in force, the id↔command inverse, the group breaks, and the rows a
  gesture leaves out shifting no id), each item's action, flow and sort changes
  re-laying the grid, an apply from a foreign uid refused, a wallpaper that
  will not decode degrading to the backdrop. Where an icon stands: a carried
  icon lands exactly where it is put and the next session shows it there, and
  so does one let go with motion still to route or carried and let go within
  one batch, a press that never travels moves nothing, the grid's nearest free
  cell taken where it is asked for and a held one passed over, an icon put
  over another met first and the one put down last staying on top through a
  new sort, a new file taking the next free cell and none moving for it, a
  freed cell taken next, a rename keeping its place and a delete forgetting
  it, a place off the screen shown on the free cell nearest it and kept as it
  was, icons kept past a narrower field or at a larger scale each on a cell of
  their own, a trailing arrangement's places kept against its edge, a tidy
  laying every icon out in order in one change and one of more icons than
  cells standing none on another, a new order flowing only the icons no one
  placed, a save landing where it was let go under the exact name its open
  made, a band selecting what it touches and nothing short of the drag slop,
  adding to what Control kept and giving up only what it took, Escape taking
  it back and a step repainting only what it changed, Control toggling and
  Shift adding, a still press collapsing several to one, one of several
  carrying them all, *Open* over several saying why, the band drawn only in
  the area repainted, and a drop landing as its source steps it — an announced name standing
  where it was let go from the moment it is listed, one listed long after its
  drop still standing there, a name it did not announce not taken for it, a
  replaced item moving and a skipped, merged or failed one not, an item past
  those shown on the free cell nearest the drop, offsets at the ends of the
  coordinate space held to the field, the artwork of what is written held
  until it is done, an unfollowed folder read as the drop ends, and nothing
  taken after the end, the window engine taking a step only from the drag
  window's owner, for its serial and in turn, ending a window's oldest landing
  past the bound and every one with the window or its owner, and the file
  manager stepping each item around its transfer and ending once — a record
  read late moving only what it places, an icon put
  down as the record arrives staying where it was put, a place kept for a
  file renamed or gone while away followed or forgotten only once the store is
  read, a place past the record's bound refused and the icon put back, the
  arrows moving to the nearest icon that way, reaching every icon of a stack
  and starting from the first shown where the selection is not, a burst of
  desktop motion routed as one, and a name's halo blurred again only for a new
  name, scale or theme. The record itself: a place round-tripped exactly with
  its edge and turn, an unknown edge left out, a key the same in every
  session and inside the key grammar, an unreadable place left out and named,
  the bound refusing a set whole, a rename, a forget masked over machine
  policy, and nothing stored over a record not read. The menu's *behaviour* — opening,
  clamping, choosing, dismissing — is the chain's and is tested there. The crossfade: a picture is
  invisible at the instant it is installed and stands alone once arrived, a
  frame part-way through is the mix of the two grounds (including in the
  outgoing picture's margins), a step paints nothing, a cell repainted mid-way
  is repainted over both, the ground being left is released on
  arrival, and reduced motion arrives before it draws.
- **The icons** — a resting name light over a halo on a picture and in the ink
  its luminance favours on a flat backdrop, a selected one in the theme's ink;
  a pointer over an icon drawing the same pixels and owing no repaint; the
  names shown and pressed following the endings a files apply hides, each over
  a halo blurred for it, and a change of them flowing again the icons no one
  placed;
  a name the session made shown by reading an unfollowed folder again, and
  nothing read for one made elsewhere or in a followed folder
  (`userland/gui/session`); a label ink taking the theme foreground's place,
  a shadowed name never drawing outside its tile, and a halo kept for it
  drawing exactly what its shadow blurred in place draws (`lib/controls`,
  `lib/font`); a
  folder no volume records changes for reported unwatched like any other
  refused watch (`lib/browse`).
- **Drives and volume shortcuts** — `locate` across present, absent and
  withheld, a twin preferring the attachment keyed by the identity, and a drop
  of `/Storage` volumes linking each by identity and never copying or moving
  it (`lib/browse`); a link spelled from another root never walked and read
  back verbatim (`kernel/core`); a shortcut opening its present volume and
  refused absent or withheld, only the icons whose presence moved repainting,
  the drives each class shows with `/` opening the root, a volume drawn once
  whether by shortcut or twin, *Eject* and *Title* offered where their rules
  allow, a title's field opening on the volume's title and its commit checked
  by the one check, *Move to Trash* refused with the reason, a drive's place
  kept while it is
  away, and the mount read owed rather than polled (`userland/gui/session`); a
  faded tile drawing its picture at part strength and its name whole
  (`lib/controls`); each class a box of its own in Settings ▸ Files, posting
  the `files.desktop.*` keys (`userland/apps/settings`).
- **`userland/apps/settings`** — the gallery on the host: the candidate
  model (the "no picture" entry, a picture in effect from outside the
  catalog, which is offered but never asked for), one picture asked for at a
  time, a refusal remembered so a scale change does not retry it, a
  malformed answer refused rather than drawn, a pending tile drawing its
  placeholder, a press released away from its tile choosing nothing, and a
  choice reporting the picture without disturbing any other pinboard value.
  The pane name a launch target carries is unique, resolvable, and unknown
  names resolve to nothing. *Align to grid* is off by default and posts the
  pinboard keys, `grid` turned on and the rest as they were.
- **QEMU** — the desktop vertical comes up with the default wallpaper drawn
  and the `Desktop` folder's icons over it.
