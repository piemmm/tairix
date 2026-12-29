# ICONS.md — the desktop's icon artwork, end to end

Binding under `AGENTS.md`. This plan owns one cross-cutting concern: **how a
thing on screen acquires the picture that represents it** — the shipped
artwork, the vocabulary that names it, the content-type registry that chooses
it, the build step that plants it, the runtime path that decodes it safely,
and every surface that draws it.

It exists because the answer spans crates that no single other plan owns: the
taskbar (`plans/NEW-TASKBAR.md`), the file manager
(`plans/NEW-FILEMANAGER.md`), the desktop session (`plans/DISPLAY.md`), and
the shared controls (`plans/GUI-CONTROLS-DESIGN.md`). Those plans own their
*surfaces*; this one owns the artwork pipeline they all draw through, so the
rule is stated once and cannot drift.

Read first: `AGENTS.md` §10 (the three-tier asset rule), §16.2
(`/System/Graphics`), §19.5 (parser sandboxing), §24.4 (fixed validation
bounds), and `plans/GUI-CONTROLS-DESIGN.md`.

## Ledger

| Id | Item | Status |
|---|---|---|
| I1 | The icon vocabulary and the artwork layer (`lib/icon`) | done |
| I2 | The content-type registry (`lib/browse`) | done |
| I3 | Build-time discovery and planting | done |
| I4 | The taskbar and the program library | done |
| I5 | The file manager | done |
| I6 | Storage media are real, not guessed | done |
| I7 | Every app carries its own icon | done |
| I8 | The pressure vertical photographs the band it asserts over | done |
| I9 | No surface rasterises its glyphs per frame | planned |
| I10 | One decode path owns the SVG class assets | blocked: which path owns them is undecided |
| I11 | An SVG element the decoder cannot honour falls back rather than being skipped | blocked: refusing per element class or globally is undecided |
| I12 | Raster masters exceed every slot the desktop can draw them in | blocked: the master side against decode cost and the byte bound is undecided |
| I13 | A settings category's or disclosed pane's built-in picture is a colour badge | done |
| I14 | Every drive medium has its own picture | done |
| I15 | Every menu row's function has a picture: the `AppMenuSymbol` → `IconKind` map, and the command glyphs drawn as symbols | done |
| I16 | A program, a driver image and a manifest are pictured by what they are | done |
| I17 | A RISC OS application is pictured by its own sprite | done |
| I18 | A file typed by the filetype its volume records is pictured and opened as that type | done |
| I19 | The file-type masters are drawn by code and held to their drawings | done |
| I20 | More RISC OS file types pictured in the family's style: Data, Command, Desktop, Squash, the archive formats, sound, video, pictures, tables and makefiles | done |
| I21 | A dragged bundle or RISC OS application is carried as its own picture, by the one tier order | done |
| I22 | A listed bundle is pictured from its own files, read per volume and read again when they change | done |

Each item's section below records what it guarantees or what remains.

## 0. The binding decisions

- **Tiers, always total.** A *thing* resolves to its own icon first — an
  application bundle's `Resources/` master, named by its signed manifest —
  and then to its *class*: raster artwork
  (`/System/Graphics/Icons/<asset-id>.png`), else the on-disk vector asset
  (`<asset-id>.svg`), else the first-party built-in glyph. The glyph tier is
  mandatory: no icon may exist as an asset alone, so a missing, oversize,
  corrupt, or refused file degrades to a meaningful picture and can never
  blank a surface. The charter carries this rule; this plan implements it.
- **The order is decided in exactly one place.** `ArtworkCache::artwork`
  takes one `IconRequest` (a kind alone, a kind plus an already-resolved
  asset path, or a kind plus a bundle directory) and owns the tier order, so
  a taskbar button, a launcher row, a desktop icon and a file-manager tile
  cannot resolve the same thing three different ways. The last tier is the
  kind's built-in picture (`builtin_picture`): its glyph's coverage mask, or
  for a settings category or pane its colour badge (I13).
- **Every tier is retained, the glyph included, so no frame resolves coverage
  twice.** A glyph is cached as an *untinted coverage mask* keyed
  `(kind, side)` — the shape does not depend on the colour it is drawn in, so
  one mask serves every tint and control state, and the drawing control
  composites it with `Surface::blit_tinted`. A settings badge is retained
  the same way, ready-coloured. Resolving a multi-layer glyph
  means painting its layers enlarged and averaging them back down to remove
  the seams between them, which measured 20–38 µs per icon: paid per icon per
  frame that is what made a long listing crawl, and paid once it is free
  thereafter. The mask is resolved *in this process*, not through the
  `ArtworkResolver`, because first-party vector art compiled into the binary
  needs neither a read nor a sandbox — and that also keeps it synchronous, so a
  glyph is on screen in the first frame that asks for it.
- **The draw path blits and never rasterises.** `IconArtwork::artwork` is
  total: it always answers, with shipped artwork or a glyph mask, tagged as
  `IconPicture` so the control knows which to tint. The one uncached path — a
  caller holding `NoArtwork`, a headless build or a test — draws through the
  same mask-and-tint arithmetic, so a cached icon and an uncached one are the
  same pixels.
- **A bundle's own icon is its identity, not a launcher detail.** The
  manifest's `library-icon` is independent of its `library` listing: every
  command app declares an icon and none of them is listed in the program
  library. The two were coupled once; the coupling is gone. Declaring one is
  **mandatory** for every launchable app, a raster master by preference — that
  rule is `plans/APPS.md` §14 and this plan does not restate it.
- **One vocabulary.** `IconKind` (`lib/icon`) is the single closed icon
  vocabulary. A file-class kind and a chrome glyph are the same kind of
  thing to every draw site; the difference is only which tier resolves.
- **Two independent facts, never conflated.** `MediaType` (`lib/browse`)
  names *what a file is*; `MediaType::icon()` names *which picture
  represents it*. The first is one-to-one and must never shrink (it is the
  application-association vocabulary); the second is deliberately
  many-to-one. A subclass chain (`MediaType::parent`) keeps a generic
  declaration matching a specific file, exactly as shared-mime-info models
  it.
- **Every decode is sandboxed and bounded.** A system asset is treated
  exactly like a third-party bundle's own icon: read under a fixed byte
  bound (`MAX_ARTWORK_BYTES`), refused *before* decode when over it, decoded
  in a minimum-capability sandbox process, and accepted only when the reply
  is exactly the pixels requested. The desktop trusts validated pixels,
  never a file.
- **Decode once, per (thing, pixel side).** One reclaim-governed cache
  (`lib/icon::ArtworkCache`), shared by every consumer process, keyed by what
  was resolved (an asset path, or a bundle directory) and the pixel side,
  returning borrows so a hundred-tile grid never copies a hundred images per
  frame. Negative results are cached too, so a bad asset — or a bundle with
  no icon at all — is not re-read every frame.
- **Decoded once means once, not once per band.** The cache is the *working
  set* of the surfaces drawing from it, not speculation around one: re-deriving
  an entry costs a capability-gated read plus a sandbox round trip. So mild and
  moderate memory pressure take none of it (`tairix_reclaim::working_set_ui_cache`,
  `plans/SMARTRAM.md` section 6.4); severe and critical take it down to the
  shared reserve, and the glyph tier is then the honest answer. A refusal the
  cache cannot avoid is reported to the resolver (`ArtworkResolver::declined`)
  and not re-offered until the band moves, so giving the pixels up is never a
  storm of reads that cannot be kept; when the band moves, the items drawn
  without it are repainted to ask again.
- **Nothing invalidates a decoded icon.** The ceiling is the machine's share of
  its memory, never below one screenful, and below it only least-recent use
  takes an entry, so a folder browsed and left is drawn again without a read.
  A screenful is the floor because a *fraction* of one frame cannot hold what it
  draws — a 480×480 file-manager window draws some 117 KiB of icon where a
  sixteenth of its frame is 57 KiB. A changed source is a new key instead: a
  picture file is keyed by the version its listing reports and a listed bundle
  by the stamps of the manifest and icon file it is drawn from (I22), and a
  tree a copy is still writing is held (`ArtworkDesk::hold_under`), so no
  answer read from a half-written bundle stands.
- **Rendered exactly, at the size it is drawn.** A vector asset is rasterised
  straight onto the requested `side`×`side` surface — never at a nominal size
  and rescaled — and every pixel takes the *exact* fraction of its own area
  the artwork covers (`lib/raster`'s scan converter). The layer stack is
  composed through `Surface::layered`, which paints a multi-layer icon larger
  and averages it down, because two anti-aliased edges that abut otherwise
  blend as if they overlapped and leave a shape's outline short of opaque.
  Both matter most exactly where icons live: a 256-unit drawing in twenty-odd
  pixels, with strokes a fraction of a pixel wide. Sampling a handful of
  points per pixel instead cost up to a third of full alpha on an edge and
  rendered a symmetric shape asymmetrically.
- **Artwork is data, discovered at build time.** The shipped set is whatever
  is in `lib/icon/assets/` and in each bundle's own `Resources/`; adding an
  icon is dropping a file there. No hand-maintained list exists in the
  kernel, the image builder, or a test fixture, and the build refuses a file
  the desktop could not resolve.

## 1. The shipped set

Two families of master, one contract.

**The class artwork** — `lib/icon/assets/<asset-id>.png` or
`<asset-id>.svg`, planted at `/System/Graphics/Icons/`. The file name *is*
the asset id, and the id *is* an `IconKind::asset_id()`, so a typo cannot
ship: `tools/syshelp`'s build script fails the build on an unrecognised name,
an oversize file, or a duplicate id. A kind ships **one** master, in whichever
format suits its artwork — the folders are vector (`folder.svg`,
`folder-filled.svg`, `folder-back.svg`, `folder-front.svg`, and the Home
folder's `home.svg`), the illustrative file-class and disk pictures are
raster. Two files claiming one
id is a duplicate the build refuses: the raster tier would always win, so the
vector could never be selected.

**Each bundle's own icon** — `<crate>/Resources/<name>.png` (the preferred
form) or `<name>.svg`, declared as `library-icon` in that bundle's
`AppInfo.toml` and planted inside the bundle. Every command app and every GUI
app under the three app roots the resource walk covers (`userland/apps`,
`userland/shell`, `userland/gui`) carries one, so browsing the system program
stores shows fifty distinct pictures rather than fifty copies of the generic
bundle icon.
Services outside those roots keep the service-bundle class artwork, which is
the honest picture for them.

A **raster** master is square, straight-alpha
and at least `MIN_ARTWORK_SIDE` (256×256), so a slot only ever downscales it.
It also carries **no transparent margin**: a master is trimmed to its artwork
— rows and columns whose every pixel is below a perceptible alpha are padding,
not drawing — and then padded back to a square only as far as the artwork's
own aspect requires, centred. A slot reserves its own clearance
(`icon_content_side`), so margin baked into the master is spent twice and the
icon reads smaller than every other one beside it. The image build refuses an
untrimmed master: its drawn content must reach within a pixel of both edges on
its longer axis and sit centred, to a pixel, on the shorter one.
A **vector** master has no pixel side at all: the decoder requires its design
box to be square and the desktop rasterises it at the side it is about to
draw. Either form stays within `MAX_ARTWORK_BYTES` (256 KiB). A file-type
master is drawn by `cargo xtask icons` (I19); every other one is *authored
artwork*, and adding or replacing it is dropping the file on disk, never
editing a list. The image build proves every one of them is artwork the desktop
will really draw (below), so "the icon is broken" is a build failure rather
than a silent glyph on someone's desktop.

Masters that no live consumer can select are **not** shipped. They live in
`artwork/` (reference art, not shipped) and return to `lib/icon/assets/` in
the change that gives them a consumer, as `disk-floppy.png` did once a floppy
image's volume and its file could choose it (`plans/DISK-IMAGES.md` DI4).

## 2. I1 — the vocabulary and the artwork layer (`lib/icon`)

- `IconKind` covers chrome, application/service bundles, the file classes,
  and the drive media. A fine-grained kind (`text-x-rust`, `image-png`)
  deliberately shares its family's built-in glyph, so the glyph tier stays
  meaningful without hand-authoring an outline per file type.
- `artwork.rs` owns the whole runtime path: `GRAPHICS_DIR` / `ICONS_DIR`,
  `icon_artwork_path` / `icon_vector_path`, `artwork_kind_for_file` (the
  build's fail-closed name check), the `MAX_ARTWORK_BYTES` bound (one
  definition, `lib/sandbox` consumes it), the `ArtworkReader` /
  `ArtworkRasteriser` seams, the `IconArtwork` draw-site lookup with its
  all-glyph `NoArtwork` implementation, `ArtworkCache`, and
  `IconArtworkSource` which binds a cache to its seams.
- `disk_icon(Option<BlkMedium>)` maps a mounted volume's declared medium to
  its icon (I14), its form deciding before its transport, with a paravirtual
  device of no stated form and an unknown medium both resolving to the
  generic drive — the honest answer, not a guess.

## 3. I2 — the content-type registry (`lib/browse`)

One closed `MediaType` registry replaces the two overlapping
extension-keyed tables that used to exist (a four-class icon classifier and
a separate association table). It provides the media-type spelling, the
reverse lookup, the icon, the subclass parent, and the entry classifier
(which distinguishes an application bundle from a service bundle by the
store it was listed from). A file is typed by the layout it stands in before
its name (`Site`, I16). Association matching walks the subclass chain and
ranks a specific declaration ahead of a generic one. Every byte-stream type
descends from `application/octet-stream`, and a name the registry does not know
is that type, so a claim on it covers every file (`plans/TEXTEDIT.md` TE14).

## 4. I3 — build-time discovery and planting

`tools/syshelp` walks `lib/icon/assets/` and emits `ASSET_FILES`
alongside the existing per-bundle `Help/` and `Resources/` tables. The
image builder and the QEMU encrypted-root fixture both author `/System`
through `tairix_syshelp::build_system_volume`, which counts and plants the
one file set. A read-back test mounts the built `/System` read-only and
proves the bytes arrive intact.

The same stage closed a live defect: a bundle could declare a
`library-icon` larger than the desktop will ever decode, and would then
silently render as a glyph forever with nothing telling the author. The
image build now refuses it, naming the bundle, the file, its size, and the
bound — and, since I7, refuses any icon that is not artwork the desktop could
draw at all: the format is decided from the bytes as the runtime decides it, a
raster master must be square, at least the master side, and trimmed, and
either form must actually draw something.

## 5. I4 — the taskbar and the program library

The bar's two permanent launchers draw their shipped artwork; a pin and a
running-task item use the application's own icon, then its kind's artwork, then
the glyph — one rule, expressed once. The trailing account capsule takes the
first rung of that same rule with the account's own circular identity disc
(`tairix_icon::monogram_disc`, shared with the login screen), so no shipped
class picture ever stands in for a person.
The program-library popup shows
each application's own icon, resolved only for the rows actually on screen
and re-resolved on scroll. The session owns the one `ArtworkCache` and its
seams; the taskbar renders and never reads a file.

A latent bring-up defect was fixed here: the shared cache admits nothing
while the reported memory-pressure band is the fail-closed unknown, and the
session refreshed its band only *after* building its caches — so artwork and
glyph caches would have stayed cold through bring-up.

## 6. I5 — the file manager

The grid (icon) view draws file-class artwork through the same shared cache,
decoding in a sandbox the app hosts itself under the spawn authority it
already held — no new capability, and no in-process decode. Decoding is
strictly demand-driven: only visible tiles, only newly visible kinds on
scroll, released on teardown and trimmed when pressure deepens (driven by
the same kernel pressure wake the session uses, never a timer).

Every other icon the window draws resolves through that same cache too: the
**list** view's row icons, the toolbar's tools, and the places rail's rows. A
row asks for exactly what a tile asks for (`entry_icon`): an application's own
icon, a folder's picture of what it holds and a picture file's thumbnail, at
the row's side, so an entry is pictured alike in every view. A bundle's
manifest is read where every artwork read is, on the resolver behind the
cache, never on the loop. Only the rows and tools on screen are asked for.

## 7. I6 — storage media are real, not guessed

A volume's medium is threaded from the block device's own declaration
through the kernel mount table onto the ungated `MOUNT_LIST` record, so the
places sidebar's drive icons reflect what is actually attached. An
unrecognised class word stays an explicit *unknown* the whole way rather
than being rewritten into a fabricated "paravirtual" identity; the
cautious I/O budget for an unknown device is unchanged.

One residual gap this stage surfaced rather than buried is tracked in
`plans/OPEN-DEFECTS.md`: a composition can still fold an unreadable member
class into a concrete class, so a composed volume may publish a medium
nobody declared. Its only user-visible consumer today is the drive icon,
where the generic glyph is already the right picture.

## 8. I7 — every app carries its own icon

The last stage closed the gap the tiers implied but nothing supplied: the
system shipped one picture for *all* applications. Now:

- Every command and GUI bundle ships its own icon in its `Resources/` and
  declares it in its manifest — mandatory for any new app (`plans/APPS.md`
  §14). The shipped set is one family of 256×256 illustrative raster masters,
  each a picture of what its program works on — the page a text tool reads,
  the folder a directory tool makes, the drive a storage tool inspects — in
  one material vocabulary (brushed aluminium, charcoal glass, paper, varnished
  wood, blue folders) lit from the upper left, with one orange accent and a
  round emblem for the action a tool performs (add, remove, edit, eject,
  information). A strip of them reads as one system and each tool's function
  reads at a glance. Cinder's is the deliberate exception: the mascot is an
  anime-style character portrait.
- `AppInfoHeader` no longer refuses an icon on an unlisted bundle. That rule
  made sense when the program library was the only consumer; the file manager
  and the desktop are consumers too, and neither has anything to do with the
  launcher's folders.
- The file manager's grid and the desktop's icons name the bundle in their
  request, so a `.app` tile draws the application's own picture. Resolution
  stays demand-driven (only the tiles on screen), and a bundle is keyed in
  the cache by its *directory*, so its manifest is read once and a bundle
  with no icon of its own remembers that too.
- The image build proves every icon it is about to plant — class artwork and
  bundle icon alike — is artwork the desktop will draw, deciding the format
  from the bytes exactly as the runtime does: a PNG through `lib/image` under
  the same limits the sandboxed rasteriser applies, else the supported SVG
  subset through `lib/svg`. A raster master must be square, at least
  `MIN_ARTWORK_SIDE`, and trimmed (§1), and either form must draw something —
  an empty document or a wholly transparent master would ship as an invisible
  icon.
- A bundle's manifest is untrusted at that boundary: the icon name is
  accepted only as a plain file name and resolved *inside* the bundle's own
  directory, so a hostile `library-icon` cannot aim the desktop at a file
  elsewhere. It draws its class picture instead.
- **Artwork must read against the ground it is drawn on, and only the author
  can decide that.** The build proves an icon decodes and draws something; it
  says nothing about whether the result is *visible*, and `sapper`'s first
  palette was navy throughout — its tile 1.33:1 against the dark theme's raised
  surface, which is what the icon bar draws a slot on — so the icon vanished
  into the bar while passing every check. The minefield and the winter scene
  are the two masters whose natural palettes sink into a dark bar, so tests
  beside the build's own icon sweep measure the shipped PNGs: most of each
  one's solidly drawn area stands WCAG 2.1's non-text 3:1 clear of the dark
  raised surface, so re-darkening either is no longer a quiet edit.

  Deliberately **not** a build-time contrast gate over the whole set. The
  paper-white document masters read on the light ground by their outline and
  shadow rather than by area: any whole-area threshold strong enough to catch a
  navy tile refuses them. A heuristic that refuses good icons to catch a bad
  one is worse than the author's eye (§2.3).

## 9. I8 — the pressure vertical photographs the band it asserts over

`tairix-test-desktop-pressure-qemu-aarch64` requires the icon bar's untouched
slot to be **byte-identical** between its two frames, reading any drift as "the
desktop stopped drawing its decoded artwork". Section 0's policy keeps the
cache through mild and moderate and **does** take it at severe and critical,
where the glyph tier is the honest answer — so the assertion is a true
statement about the shallower bands alone.

It used to be a fixed spend (thirty-two windows) at a relative target, which
overshot: measured runs reached severe some seventeen seconds *before* the
photograph, and the assertion was scoped out of exactly the runs whose pixels
were interesting. Under eight concurrent QEMU guests it had measured 22.6% slot
drift against 0% alone.

The frame is now taken in the band it is judged against. The guest reports the
moment the published band first *leaves* normal
(`PRESSURE_LEFT_NORMAL_MARKER`, written straight to the serial sink because it
is emitted inside an audit callback where a log event would re-enter the sink
that called it), the host photographs there, and two further windows finish the
run. A window costs some 2.6 MiB against watermarks a tenth of the board apart,
so the first reading above normal is mild — and the zero-drift bound therefore
applies on **every** run rather than being relaxed on the deep ones. There is
no scope-out left to read a transcript for.

**Both frames are photographed in the state the bound is about.** A
byte-identity claim over a slot needs the slot's *settled* picture in the
baseline too, and the desktop's reveal witness supplies neither half of that:
the slot's application is a separate process whose bring-up is unordered
against the fade, and the bundle's icon is decoded off the serve loop and
lands a frame or two behind the slot that asked for it. So the baseline is
gated on the bar's own `APP_BAR_SETTLED` — a revealed frame carrying the strip
with no slot still waiting on a decode — which the session can state because
it holds all three facts. `AppBarService::slots` learns the last of them from
`ArtworkOutcome`, so a bundle shipping no drawable icon settles on its glyph
instead of holding the witness back for ever. The vertical's launch gesture
waits on the same witness, so the runner's unverified-dump hold puts the
baseline on disk before any click can change the screen it read
(`plans/OPEN-DEFECTS.md` D138).

## 10. I9 — two surfaces still rasterise their glyphs per frame

The glyph tier is cached and the draw path blits, but a control only benefits
where its owner holds a cache to resolve through. Two surfaces hold none, so
their glyphs are still resolved on every paint:

- **The widgets gallery** (`userland/apps/widgets`) is a demo of the control
  family; it draws each control once per frame with `NoArtwork` deliberately,
  and is not a surface a user scrolls. It needs a cache only if the gallery is
  ever meant to demonstrate the cached path.
- **The music player** (`userland/apps/music`) paints its transport buttons
  with no picture, and its volume and empty-cover glyphs through `glyph_mask`,
  on every paint. It needs an `ArtworkCache` held by its window, as the
  Switchboard holds one, threaded to `paint_transport` and `paint_art`.

The Switchboard now holds one (`userland/gui/switchboard/src/run.rs`), built
through the shared `artwork_cache` constructor with its own label, the primary
seat, its window's frame bytes, the machine's memory,
`tairix_rt::pressure::gauge()` and the crate's own log sink, trimmed on the
memory-pressure wake like every other cache on the desktop. That closes the per-frame rasterisation for this surface: the glyph
tier is resolved *in this process* and retained like any other entry, so the
20–38 µs of coverage work is paid once per (kind, side) rather than per icon
per frame.

**Its resolver serves, and the narrow spawn capability is what makes that
safe.** Reading a bundle's own icon needs `CAP_FS_ACCESS`; decoding those
untrusted bytes needs a sandbox child, and the capability for *that* is
`CAP_SANDBOX_SPAWN`, not `CAP_PROC_SPAWN`. The narrow one admits exactly one
shape of child — the kernel-branded, capability-empty parser worker
(`SpawnMode::ParserSandbox`) — so a process may decode a hostile file without
gaining the authority to start anything else. That distinction is the whole
answer to the objection this plan used to record: the Switchboard holds the
system-wide process scope, task control and the machine's power authority, and
a malformed PNG must never be decoded beside them — but it never is, because
the decode does not happen in this process at all. Real reach stays per-inode,
so the service reads only what the launching user could read, and an account
whose ceiling withholds `CAP_FS_ACCESS` falls back to the glyphs.

Granting it needed one thing beyond the manifest: the effective set is
`ceiling ∩ manifest`, and `SESSION_BASELINE` held `CAP_PROC_SPAWN` but not
`CAP_SANDBOX_SPAWN`, so a manifest asking for the narrow authority intersected
to nothing. The baseline now lists it — which grants an interactive account
nothing new, since the spawn gate already accepts `CAP_PROC_SPAWN` for a parser
child, and is what lets a program of that account ask for the narrow authority
instead of general spawn.

The read and the sandbox round trip run on a worker thread over the shared
`ArtworkDesk`, never on the loop that owes the window a frame: a paint records
what it missed and draws the glyph, and the worker's wake — a permanent member
of the loop's wait-set — brings the pixels. One wake per drained batch, so a
table of fifty rows costs one repaint rather than fifty; the desk owns that
rule, so the file manager and the Switchboard cannot diverge on it. The batch
*names* the decodes that came back (`Landed`), so a surface that stores its
pictures repaints the items the batch moved and a whole table does not
recompose because one row's icon arrived.

The *request* names the bundle, so the resolution order is correct end to end:
the desktop session reports which bundle it launched each window owner from
(`SwitchboardCommand::OwnerBundle`) and each row asks for that bundle's own
icon first. Only a window owner has a bundle, so a process nothing attests —
PID 1, a time service, a kernel thread — draws the executable glyph, which is
the distinction `01-tasks.png` shows between them. Matching a process *name*
against a bundle would be guessing and is not done.

**The lookup is passed to the render methods, not carried on `SectionCtx`.**
This plan said "through `SectionCtx`", which turned out not to fit: that
context is `Copy` and is passed *by value* to `render`, `on_pointer`, `adopt`
and the keyboard paths, and only the render paths need artwork. A
`&mut dyn IconArtwork` field would make it non-`Copy` and mutably borrowing
across every one of those call sites. It is therefore a parameter of `render`,
`render_band` and `render_overlay` — the pattern `lib/browse/src/render.rs` and
`lib/controls/src/toolbar.rs` already use.

Two controls also draw their glyph outside the shared icon slot, so they
resolve coverage per frame even when their owner *does* hold a cache: a
`Button`'s leading icon (`ButtonContent::Icon`/`IconLabel`) and the greeter's
continue mark. Both draw through the one `glyph_mask` + `Surface::blit_tinted`
arithmetic every other icon uses — so no two surfaces disagree about a glyph's
pixels — but neither takes a picture, so neither is cached. Giving them one
means an artwork parameter on `Button::render` and the greeter's row painter,
which their callers would have to thread. A `MenuItem` keeps the coverage mask
its owner resolved (`Menu::resolve_glyphs`, I15), so a menu row rasterises its
symbol once per chain rather than per paint.

None of this is a correctness defect — the pixels are identical either way,
which is the point of routing every path through the same arithmetic — and
none is on the file manager's hot path, which is what the caching tier was
added for. They are the remainder of "no surface rasterises on the draw
path".

## 11. I10 — two SVG class-asset decode paths

The crate now decodes a vector class asset in two places. `lib/icon/src/load.rs`
builds a whole `IconSet` up front, one slot per `IconKind`, from an injected
`IconAssetSource`; `ArtworkCache`'s vector tier decodes one asset per (asset,
pixel side) on demand, bounded and reclaim-governed. The single-decode-path
intent above wants one of them to own the class assets: the preloaded set is
the right shape for the always-resident chrome glyphs, the bounded cache for
artwork drawn at a slot's pixel side. Deciding which owns what is a design
question this plan has not settled.

## 12. I11 — an undrawable element is skipped, not refused

`lib/svg` decodes the shape, paint and compositing surface of SVG 1.1
(`plans/SVG.md`), so an authored master's artwork ships as its designer drew
it. What it does not draw **yet** — text, embedded images, filters, animation
— it **skips**, rendering the rest of the document rather than refusing it.
Those are staged items in that plan, not declined ones.

That is deliberate: one unsupported decoration should not lose a whole asset,
and it is the behaviour every surface has today. But it cuts against failing
closed, because a master carrying an element the decoder cannot honour
renders without it — a wrong picture — instead of falling back to the tier
below. The alternative is to refuse the document when it carries a drawable
element the decoder cannot honour, so a wrong picture becomes a clean
fallback. Which of the two the desktop wants is a decision this plan has not
taken; the build gate already refuses a master that draws nothing, so only
the *partially* drawable case is at stake.

The set at stake keeps shrinking as `plans/SVG.md` advances. Clipping,
masking, group opacity, `<pattern>` fills, `<marker>` decorations and
non-scaling strokes are all honoured — including a tile whose content spills
into the neighbouring repeats, which used to take the reference's fallback
colour and so was itself a wrong picture; a `clip-path` or `mask` naming
something the document does not define makes the element **not rendered**
rather than rendered unclipped, and a paint server that is defined but paints
nothing is `none` rather than the fallback colour written beside the
reference — which is this question already answered, for the cases where the
decoder can tell what the author meant.

What remains at stake is a master carrying text, an embedded image, a filter
or an animation, and **text is the case that matters most**: a decoration
skipped is a master drawn slightly plainer, where lettering skipped can leave
a master meaningless while still passing the build gate's "draws something"
check. That asymmetry is the strongest argument for answering per element
class rather than globally, and it resolves as those items land.

## 13. I12 — masters stop at 256 px while a slot can ask for 512

Every raster master is authored at `MIN_ARTWORK_SIDE` (256 px), but the
sandboxed rasteriser serves a slot up to `MAX_ICON_SIDE` (512 px), and at the
highest UI scales a large tile asks for more than 256 — the file manager's grid
passes it only beyond about 600%. There, and only there, a slot upscales, which
the charter's raster rule forbids. Authoring at 512 closes it, but costs about
four times the decode work per (asset, side) and brings the richest masters
near `MAX_ARTWORK_BYTES`, a fixed bound a master may not raise. Which to trade
is a decision this plan has not taken. High-resolution sources for the
terminal, Switchboard and program-library masters are in `plans/icons/`; the
other masters would be re-rendered or re-authored at the larger side.

## 14. I13 — a settings category or pane is a colour badge

A settings category is found by colour before its name is read, so its
built-in picture is a badge: its symbol in white on a rounded plate of the
category's hue (`lib/icon`'s `badge` module). Every row of the Settings
sidebar is one, so a pane a category discloses as a row of its own — About,
Login & startup, Caching, Date & Time, Ethernet, Wi-Fi, DNS, TCP/IP — has a
badge kind of its own too, never its category's borrowed.

- **A badge is chrome, and built in.** It is a silhouette in a fixed ink on a
  plate whose colour is data — a closed `BadgeHue` set, one hue per kin group
  — not a rendered picture, so it is vector art with no raster master. It is
  the kind's built-in tier, compiled in, which is also what lets Settings show
  it holding no read or decode authority.
- **A pane wears its subject's kin, not its category's.** Login & startup
  stands on the power group's green and Date & Time on the indigo of night and
  the hours, while the wired link and the protocol options keep the
  connections' blue — so the hue says what a row is about wherever it is
  listed. `Orange` joined the set for the one subject with no kin, the desktop
  theme.
- **Drawn at the exact side, never resampled.** The plate spans the slot, so
  its flat edges fall on pixel boundaries; a centred symmetric symbol renders
  mirror-symmetric at every side. The artefact this closed — the old 24-unit
  glyphs drawn at a fractional scale, one edge of a stroke solid and its mirror
  grey — is a host test over every side from 12 to 66 pixels.
- **One geometry path.** Symbols are SVG path data on a 24-unit grid, built
  through `lib/svg`'s one flattener and stroker and its `place` onto the
  design grid; nothing in `lib/icon` flattens a curve.
- **Legible on its own plate.** Every hue's midpoint stands the white symbol
  at least 3:1 clear, the non-text contrast floor, and a test holds each ramp
  to it.
- **The symbol is also the glyph.** `glyph_mask` of a category or pane — what
  a button or menu row draws in its own colour — is the symbol alone, never a
  tinted plate.
- **A glyph is fitted to the pixel grid of its side; a badge is not.**
  `glyph_mask` strokes a symbol a whole number of pixels wide and moves every
  axis-aligned edge and contour extreme of a symbol or a polygon glyph onto its
  grid, the points between following by interpolation (`fit::GridFit`), so a
  menu row's glyph is as crisp as its label. A symmetric glyph stays symmetric,
  half a pixel aside where a one-pixel middle stroke meets an even side. A
  badge keeps its exact-side unfitted symbol, since only that keeps it
  centred on its plate at every side. A category never draws the tray reading it stands beside
  (`Network`, `Volume`, `Bell`) or the single thing it gathers (`User`,
  `Disk`), and the About pane's `i` in a ring is its own kind rather than the
  viewer's `Info` command.
- **A symbol need not be a badge.** A kind drawn only as a tinted glyph may be
  authored as a symbol too, for the same exact-side rendering: the network
  map's device kinds (`Computer`, `Laptop`, `Server`, `Router`,
  `NetworkSwitch`, `Phone`, `Nas`, `IotDevice`, `DeviceUnknown`, `Subnet`) and
  its operating-system emblems (`OsLinux`, `OsWindows`, `OsApple`,
  `OsAndroid`, `plans/NETMAP.md` NM-ICONS) are symbols whose built-in picture
  has no plate. Only a badge kind's built-in picture is ready-coloured.
- **A caller may stand a symbol on a plate of its own choosing.** `badge(kind,
  hue, shape, side)` is the one renderer for every plate, square or round, so a
  surface that colours by its own meaning — the network map, a node in the hue
  of what it is — draws through the same ramp, sheen, ink and contrast floor a
  settings category does, never a second plate path. A kind with no symbol
  stands on its plate alone, so the colour is never lost.

## 15. I14 — every drive medium has its own picture

`tairix_icon::disk_icon` draws only what a device's `BlkMedium` reported: a
medium reported rotating is `disk-hard` on an ATA bus or behind a USB bridge
alike, a non-rotating ATA one `disk-solid-state`, an NVMe namespace
`disk-nvme`, an SD or eMMC card `disk-sd`, a USB unit `disk-usb` (the flash
stick) once it reported a non-rotating medium and `disk-external`, which shows
no medium, while it reported neither, an optical disc (`BlkForm::OpticalDisc`:
a disc in a multimedia drive, or a disc image) `disk-optical` and a floppy
image (`BlkForm::FloppyDisk`) `disk-floppy` whatever the transport, and an
undeclared medium, a paravirtual device of no stated form, or an unreported
ATA medium the generic `disk`. Each
is a raster master in the existing drive style over the drive family's built-in
glyph, so the rule stays total.

## 16. I15 — every menu row's function has a picture

A menu row names its function (`AppMenuSymbol`, `plans/NEW-MENUS.md` M10) and
`tairix_icon::menu_symbol_icon` is the one map from a function to the
`IconKind` that pictures it. Several functions may share a picture — every
"copy" row of the network map is the copy glyph — but a function has exactly
one, so no two applications draw the same command differently.

- **Command pictures are symbols.** A command kind is authored as `symbol.rs`
  marks — SVG path data on the 24-unit grid, stroked about 2 units wide with
  round caps and joins, the settings categories' own drawing — never as an
  integer polygon table, so it reads cleanly from a 16 px menu row to a 48 px
  toolbar. The polygon command glyphs that predate the menu set (Refresh,
  Sort, New Folder, Trash, Info, the zoom, rotation and mirror commands, the
  transport controls) are redrawn as symbols, so a toolbar and a menu row
  draw one picture.
- **Monochrome by construction.** A command kind has no raster or vector
  asset and no badge: it is chrome, tinted by whatever draws it.
- **Proven at the size it is drawn.** `menu_symbol_icon` is total over the
  vocabulary, every kind it answers rasterises non-blank at a menu row's side,
  and no two distinct pictures rasterise to the same mask there.

## 17. I16 — a program is pictured by what it is

A bundle's parts are named by the bundle layout, not by an extension, so the
registry types a file by where it stands (`Site`) before its name, comparing
every store and layout against its one `lib/abi` spelling:

- a bundle's `Run` and every file in its `Code/` are programs, pictured by the
  kind of bundle the store filing it holds — `executable-application`,
  `executable-command`, else the generic `executable`;
- a bundle's `AppInfo` is its signed manifest (`manifest`);
- the driver store's `Run` is a driver's image (`driver`);
- an ELF file and a wasm module have their own badges (`executable-elf`,
  `executable-wasm`).

The site decides what a file is called and pictured, never what opens it:
association matching reads the name alone. The Info window takes the picture
the listing drew, so the two cannot disagree. Each kind is a raster master over
the program family's built-in glyph — the driver over a chip, the manifest over
the page — so the rule stays total.

## 18. I17 — a RISC OS application is pictured by its own sprite

A RISC OS application directory (`!Name`) asks for
`IconRequest::riscos_application`, so on every file surface it is drawn as
RISC OS's Filer draws it. Its `!Boot` is **read, never run**, and read in the
parser sandbox, through `lib/obey`'s read-only mode: of its commands only
`Set`, `SetMacro`, `Unset`, `If` and `IconSprites` are read (`lib/icon`'s
`riscos::boot_sprite_files`, `OP_BOOT_SPRITES`), the scan is bounded in bytes,
lines, variables, references expanded and files, and the caller
believes a path it answers only inside the application
(`is_application_path`), opening every file there through no link
(`open_inside`). Each sprite file it names is tried,
then `!Sprites`, each first as its `11` and `22` copies; the two sprites of the
application's name as RISC OS spells it (`SpriteNames`,
`acorn::leaf_to_riscos`) are sought, found and drawn in the parser
sandbox (`OP_APPLICATION_SPRITE`), the small one kept only where the slot is
nearer its size. It reads files, so it is thumbnail-class; below it lie the
folder's picture of what it holds, then the folder.

## 19. I18 — a file is the type its volume records where its name says nothing

A RISC OS file carries its type as `acorn.filetype` (`plans/ARXFS-METADATA.md`,
`tairix_abi::fs::Filetype`), and a copy to a volume that keeps attributes keeps
it. Every file surface — the file manager, the pinboard, the picker — reads it
for a file its name does not type (`RtEntryReader`, one probe a directory of
whether its volume keeps attributes), and `media_for_document(name, recorded)`
is the one rule: the name first, then the recorded filetype through
`FILETYPE_TABLE`. The same rule chooses what opens a file ("Open With…", a
drop on an icon-bar slot — a drag carries the filetype), and view, TextEdit
and Paint read the filetype through the document's descriptor
(`recorded_filetype_of`), so a sprite area typed and not named opens and is
written back. Programs that name no file — the shell, `ls`, the taskbar — type
by name alone.

## 20. I19 — the file-type masters are drawn by code

The file-type masters are drawn by `cargo xtask icons`, and its bare form, a
`ci` static gate, fails on a committed master that differs from its drawing
(`docs/src/desktop/icons.md`). The family shares the sheet, the light, the
emblem shadow and the bevel scale; a new file type's master is a drawing added
to `MASTERS`, never a picture composed by hand, and every drawing is held to
the build's own check of an icon master. The executable, bundle, disk, folder
and launcher masters are authored artwork outside it.

## 21. I20 — more file types pictured

A RISC OS type that RISC OS draws with an icon of its own has a content type
of its own and a master, drawn in the family's style rather than copied:
Data (&FFD, `application/x-riscos-data`, a page of byte pairs), Command (&FFE
and TaskExec &FD6, a command prompt), Desktop (&FEA,
`application/x-riscos-desktop`, a small desktop) and Squash (&FCA, a page
pressed flat). Only the Acorn programs and Obey carry the Acorn mark. The
archives share one drawing, a sheet held by a zip, labelled by format — zip,
tar, gzip, bzip2, xz, zstd, 7z, RAR, JAR, Spark, ArcFS — and unlabelled for
the RISC OS Archive type (&DDC), whose format only its contents say. Sound,
video and pictures without a master of their own draw a waveform, a film frame
and a photograph; CSV draws a table and a makefile its text with a badge. A
new kind falls back to its family's glyph, and joins `ALL_KINDS` at its end.

## 22. I21 — a dragged item is carried as its own picture

A drag carries each item shown as its class picture and, where a path names
one the desktop reads, its own: an application bundle's icon or a RISC OS
application's sprite, a shortcut's by the path it resolves to
(`DragPicture.own`, a `DragOwnIcon`). The request crosses as itself —
`IconRequest::carried` at the source, `IconRequest::from_carried` in the
session — so the session resolves it by the one tier order, under its own
identity, drawing only what a signed manifest declares and returning nothing
to the source. The path is an `IconPath`, the menu row's bound, absolute and
named as its source says; one past the bound crosses as the class picture.
Thumbnails and folder fans are not carried: a whole file's decode for a
picture shown a second, and one no path names. The carried stack's cards are
asked for before every thumbnail sweep, so a sprite still being produced is
kept. A shortcut's tile is asked for where its activation reaches what it
names (`Entry::reached_by`), so one whose target names another root — an
application shortcut's `System:/Applications/X.app` — draws its target's
picture on every surface, spelled into the caller's scratch.

## 23. I22 — a listed bundle is pictured from its own files

A bundle's picture is read from its manifest and the icon the manifest names,
so once its producer has read them a listed bundle's picture is keyed by
those two files' stamps (`BundleFiles`, `BundleVersion::Files`); until then
by the version listed. A bundle whose files change is a new key and is
decoded again; one whose files stand is read again with no decode. The
resolver answers the version (`ArtworkResolver::bundle_version`), so the
cache keeps the one tier order; a resolver reading no files keeps the version
listed.

- **Read for the bundles in view.** Each surface's desk — the desktop
  session's and the file manager's — remembers, per bundle and version listed,
  the files last read (`ArtworkDesk::version_of`, at most
  `MAX_LISTED_BUNDLE_DIRS` directories, the least recent forgotten first with
  every version of it through an `LruMap` keyed under the process's key), and
  follows those of the bundles asked about since
  the last sweep (at most `MAX_FOLLOWED_BUNDLES`, all a sweep walks); a bundle
  let go while off screen or past the bound is followed again once shown with
  room, its files read anew. A reader arms change waits
  on the manifest, `Resources/` and the icon before it reads them, a thread of
  the readers' own parks on them, and a change has the bundle read again
  (`ArtworkDesk::moved`), decoded only where its files differ
  (`ArtworkJob::produce`). The waits and that thread are one definition,
  `tairix_browse::follow`. A plain `cp` of a bundle onto the desktop or into a
  folder a window shows therefore shows its own icon once its files are
  complete, and a refusal read while it was half-written never stands.
- **Every surface asks before a sweep.** A sweep lets go of the follows and
  withdraws the thumbnails nothing asked about since the last, so every surface
  showing either asks for what it shows first: in the session the desktop, a
  carried drag and every open pick (`SessionPicker::want_shown_artwork`,
  through the listing's own `render::manager_art` walk), in the file manager
  each window.
- **Per volume.** The session's artwork readers take their work by volume
  through `tairix_browse::lanes`, so a stuck volume stalls only its own
  pictures: a carried own picture or a menu row's bundle may name any volume.
- **A follow stands only while it is wanted.** One armed while its bundle
  stopped being followed — swept, forgotten, or through a wait since lost — is
  let go as it is kept (`BundleFollows::keep`), and an eject lets go of every
  follow on its volume, ended on the volume's lane before the eject
  (`BundleFollows::release_within`): the file manager's let go on its loop,
  the desktop's by the reader carrying its eject out, which first lets go of
  each listing's watch there.
- **Once a turn.** Each surface asks a listed bundle's version of its readers
  once a turn of its loop (`ByTurn`), however many tiles draw it.
- **Drops.** A tree a drop writes is held until its item is made, a bundle
  under it read before is read again on release, and the item is drawn
  meanwhile by its drag's own picture (`IconRequest::standing_in`), never by
  a stand-in where its own icon was refused.

## 24. What this plan deliberately does not cover

- **Cursors and window chrome stay vector.** They are tintable silhouettes
  resolved from the theme; a raster master would be the wrong source format
  for them and the charter says so.
- **Animated formats (GIF playback), JPEG, and ICO decoding.** A shipped
  raster master is PNG; the file-class artwork for a JPEG or GIF *file* is a
  static icon, which needs no decoder for that format. A decoder is added
  when something actually needs to display such a file's contents, in the
  plan that owns that viewer — never speculatively here.
