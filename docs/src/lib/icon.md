# tairix-icon

The shared desktop-icon library (`lib/icon`, `AGENTS.md` §6 / §10 — `PLAN.md`
Stage 7). It lives in `lib/*` so the taskbar, the desktop session, and the
file manager all draw icons without depending on one another (`AGENTS.md`
§17.4). The crate is `no_std`, `#![forbid(unsafe_code)]`, and owns no scan
converter, colour arithmetic, or glyph rasteriser of its own — it draws
through `lib/raster`'s one `Surface::draw_artwork` path and its one
`Surface::layered` composition, exactly like `lib/cursor`, and marks an
account's disc through `lib/font`.

The built-in glyph representation (`VectorIcon`, `IconLayer`, `IconKind`,
`builtin_icon`, the SVG-first `IconSet`/`IconAssetSource` loader) and an
account's circular identity disc (`monogram_of`, `monogram_disc`) are described
under [Desktop icons](../desktop/icons.md). This page covers the crate's
**asset model** and the `artwork` layer that resolves it.

## The asset model

Every request resolves to drawable pixels through on-disk asset tiers over an
always-present built-in floor, tried in order, so resolution is **total** — a
draw site always gets something:

0. **The thing's own icon (preferred, where it has one).** An application
   bundle names an icon inside its own `Resources/` in its signed `AppInfo`
   manifest, so `ls.app` draws `ls`'s picture and not the generic
   every-application picture. Every app ships one — a raster master by
   preference, an SVG where its author chooses (`plans/APPS.md` §14) — and the
   format is decided from the bytes, never from the file name. This tier is
   asked for by naming the thing in the request (see below); everything
   without an icon of its own starts at tier 1.
1. **Raster artwork (next).** A pre-rasterised master shipped by the OS
   at `/System/Graphics/Icons/<asset-id>.png` (`icon_artwork_path(kind)`).
   Raster masters are a canonical icon source: they carry richer detail than a
   monochrome silhouette can.
2. **Vector SVG (next).** The scalable `<asset-id>.svg` source under the same
   directory (`icon_vector_path(kind)`), decoded into a `VectorIcon` through
   the SVG-first loader. A kind ships **one** class master, in whichever of
   the two formats suits its artwork — the folders are vector, the
   illustrative file-class and disk pictures are raster. Shipping one id in
   both formats is a packaging defect the image build refuses, because the
   raster tier would always win and the vector could never be selected.
3. **Built-in picture (always last).** `builtin_picture(kind, side)` — vector
   art compiled into the crate. For most kinds it is the glyph's coverage
   mask: `glyph_mask(kind, side)` rasterises the kind's monochrome
   silhouette in opaque white so the mask's alpha *is* its coverage, and the
   drawing control supplies the colour (`Surface::blit_tinted`). The mask is
   **fitted to the pixel grid of its side** (`fit::GridFit`): a symbol's
   strokes are a whole number of pixels wide, at least one, and every
   axis-aligned edge and contour extreme lands on its grid — a stroke's centre
   on a pixel's centre or boundary as its width is odd or even, a fill's edge on
   a boundary — with every other point moved by interpolation between them, so
   curves stay smooth and the drawing keeps its order. A drawing symmetric
   about the slot's centre stays symmetric; where its middle stroke cannot lie
   on the centre and stay crisp (a one-pixel stroke on an even side), the axis
   moves half a pixel aside. `builtin_icon(kind, colour)` is the same art
   unfitted, for a caller that scales it. A settings category's or pane's is its
   ready-coloured badge instead ([Desktop icons](../desktop/icons.md));
   `IconPicture::builtin` says which. This tier can never be absent, so the desktop always shows a
   meaningful icon even with no on-disk assets at all (a headless or
   freshly-installed system), which is why it is the **required** fail-closed
   fallback for every kind (`AGENTS.md` §2.9). It is retained like the asset
   tiers, once per `(kind, side)`: a mask serves every colour and control
   state, and rasterising vector art (its layers painted enlarged and averaged
   back down to remove their seams) is expensive enough that paying it per
   icon per frame is what a caching tier exists to prevent.

A fine-grained file-class kind (`TextHtml`, `TextRust`, `ImagePng`,
`ImageSvg`, `DiskHard`, `DiskUsb`, …) names its own distinct raster/vector
asset id but deliberately shares its broad family's built-in glyph — text
kinds fall back to the text glyph, image kinds to the image glyph, every disk
medium to the one disk glyph. So a system that ships the artwork shows the
precise icon, and one that does not still shows a meaningful family glyph
rather than a bare placeholder.

The disk family is one kind per medium a volume can report
(`tairix_icon::disk_icon(Option<BlkMedium>)`): `DiskHard` (a disk reported
rotating, on an ATA bus or behind a USB bridge), `DiskSolidState`,
`DiskNvme`, `DiskUsb` (a flash drive), `DiskExternal` (a USB unit that reported
no rotation), `DiskSdCard`, `DiskOptical` (a disc, whatever drive holds it),
`DiskFloppy` (a floppy, or a disk image laid out as one), and `Disk` for a
virtual or unreported medium.
Each ships a raster master in
`assets/` (`disk-hard`, `disk-solid-state`, `disk-nvme`, `disk-usb`,
`disk-external`, `disk-sd`, `disk-optical`, `disk-floppy`, `disk`), held to
the same square, trimmed and bounded contract as every master. A disk-image
file takes its medium's picture too: a disc image the disc, a floppy image the
floppy, a hard-disk image the hard disk.

## The `artwork` layer

The `artwork` module turns those on-disk tiers into drawable pixels for the
two processes that need it — the desktop session and the file manager —
through injected seams, so the crate stays `no_std` and the untrusted decode
never runs in this library or in the renderer that consumes it
(`AGENTS.md` §19.5):

- `ArtworkCache::artwork` is **total**: it answers every request, with shipped
  artwork or with the built-in picture that always resolves, tagged as an
  `IconPicture` so the drawing control knows whether to composite the pixels as
  they are or to tint them. A draw site therefore never rasterises vector art
  itself; the one exception is a caller holding `NoArtwork` (a headless build,
  a test), which draws the *same* `builtin_picture` so a cached icon and an
  uncached one are the same pixels. A caller that *stores* a
  picture rather than drawing it now — a taskbar slot keeping its
  application's icon — takes `IconPicture::artwork()` and stores nothing for a
  mask, because a mask is not finished pixels.
- `ArtworkReader` reads an asset's bytes (a capability-gated filesystem read
  in production); a missing or refused asset is `None`, never fatal.
- `ArtworkRasteriser` turns encoded bytes into `side`×`side` straight-alpha
  RGBA8 (the parser sandbox in production).
- `MAX_ARTWORK_BYTES` (256 KiB) is the single fixed validation bound on an
  artwork file — a defence against hostile input, not a growable capacity
  (`AGENTS.md` §24.4). The sandboxed rasteriser (`lib/sandbox`) refuses
  over-long input against this same one definition, so the bound cannot
  diverge between the two crates (`AGENTS.md` §2.2).
- `MAX_ARTWORK_SIDE` (2048) is the source side an icon is ever decoded at,
  and `MIN_ARTWORK_SIDE` (256) the side a *shipped raster* master is authored
  at so a slot only ever downscales it — a vector master has no pixel side,
  being rasterised at the side it is drawn. Both are one definition: the
  sandboxed rasteriser bounds its decode by the first, and the image build
  refuses a first-party raster master that fails either or carries a
  transparent margin, an icon of either format that will not decode, and one
  that decodes but draws nothing.
- `artwork_kind_for_file(name)` accepts exactly `<asset-id>.png` or
  `<asset-id>.svg` for a known kind — both, because both class tiers read the
  one directory — and refuses anything else (an unknown id, a format no tier
  reads, an empty name, or a directory-bearing path-traversal attempt), so the
  image build can reject an asset the desktop could never resolve.

## Asking for a picture

A draw site states what it wants as one `IconRequest`, and the artwork layer
owns the order the tiers are tried in — so a taskbar button, a launcher row,
a desktop icon and a file-manager tile cannot resolve the same thing three
different ways:

- `IconRequest::kind(kind)` — the class picture alone.
- `IconRequest::asset(kind, path)` — an icon whose path the caller already
  knows (the program-library catalog stores one per listed application),
  falling back to the class picture.
- `IconRequest::bundle(kind, dir)` — the application bundle at `dir`, whose
  own manifest names its icon. The artwork layer reads that manifest itself,
  so a draw site holding only a directory entry needs no manifest knowledge.
- `IconRequest::program(kind, name, home)` — the bundle the program of that
  *name* resolves to, through the program-store order, with the asking
  session's own home root. What a surface listing *processes* asks for (see
  below).
- `IconRequest::thumbnail(kind, path, stamp)` — a picture file drawn as its
  own content, its format the one its signature names, keyed by the path and by the `DocumentStamp` its listing
  reported (identity, size, modification time, content generation), so a
  changed or replaced file is decoded afresh. The reader opens it without following a
  link (`ArtworkReader::open`, the production `RtDocument` under the `rt`
  feature); a key naming no identity, a file past `MAX_THUMBNAIL_BYTES`, or an
  open handle whose `DocumentStamp` differs from the key is refused before a
  byte is read, and the rasteriser streams it to the sandbox
  (`ArtworkRasteriser::thumbnail`), which answers the picture centred in the
  square with the rectangle it was fitted to (`Fitted`). The host refuses a
  rectangle outside the square or empty, and the cache keeps it beside the
  pixels (`Artwork::framed`), so a draw outlines the picture's own bounds in
  the theme's `frame` role rather than the square it sits in. Both seams decline by default, and the
  inline resolver declines a thumbnail outright: a whole file's read and
  decode is not work for a thread that owes a frame. The desk queues
  thumbnails apart and hands them out with `next_thumbnail`, after every icon,
  and shows each as it lands. After a pass over every surface drawing
  thumbnails the embedder calls `sweep_thumbnails`, which withdraws each one
  nothing asked for since the last sweep and wipes any drawn and never
  collected; `MAX_WANTED_THUMBNAILS` bounds what queues between sweeps.
- `IconRequest::riscos_application(kind, dir, stamp)` — a RISC OS application
  (`!Name`) drawn as RISC OS's Filer draws it, by the sprite of its own name.
  `riscos::application_picture` has the application's `!Boot` read in the
  parser sandbox (`ArtworkRasteriser::boot_sprite_files`), and never run. It
  is read as data through `lib/obey`'s read-only mode
  (`docs/src/lib/obey.md`). Of its commands only `Set`, `SetMacro`, `Unset`,
  `If` and `IconSprites` are read. `<Obey$Dir>` stands for the application's
  directory, a path variable is read as its `$Path` says
  (`boot_sprite_files`), and the file as a whole expands a bounded number of
  variable references however its macros nest. Each sprite file it loads is tried in
  turn, then `!Sprites`, each first as its `11` and `22` copies for finer
  screens. A file is believed only as a path inside the application
  (`is_application_path`: plain names at most `MAX_DEPTH` deep), at most
  `MAX_SPRITE_FILES` of them, alike names but for case being one, and every
  file is opened inside the application through no link
  (`ArtworkReader::open_inside`), each name found as HostFS finds it — as
  spelt, else the one entry listed as it ignoring case and a filetype suffix,
  among at most `acorn::LISTING_MOST` of a folder's entries
  (`acorn::host_name_in`); a `!Boot` past `MAX_BOOT_BYTES` or holding a
  byte no command line can is not read, a sprite file past
  `MAX_APPLICATION_SPRITES_BYTES` is passed over, and one picture streams no
  more than `MAX_APPLICATION_PICTURE_BYTES` to the sandbox. The sprite
  is sought by the two names the Filer uses (`SpriteNames`: the application's
  name as RISC OS spells it, a space its hard space and an accented letter its
  own byte, and `sm` before it, cut to a sprite name's twelve characters and
  matched without regard to case) and drawn in the sandbox
  (`ArtworkRasteriser::application_sprite`). It reads files, so it is
  thumbnail-class work the inline resolver declines; `or_folder(sample)` puts
  the folder's picture of what it holds beneath it, then the plain folder.
- `IconRequest::folder(sample)` — a folder drawn as a picture of what it
  holds: the `FolderBack` artwork, up to three cards from its `FolderSample`
  fanned out of the mouth — each turned a few degrees about its foot and drawn
  through `Surface::blit_transformed` — and the `FolderFront` over them,
  composed once per (sample, side) and cached under `ArtworkKey::Folder`. A
  `SampleCard::Picture` is a member's thumbnail, decoded at the folder's own
  side through the embedder's `ArtworkRasteriser::thumbnail` (the file
  manager's, backed by its thumbnail store, shares the member's own tile
  thumbnail and its persistent copy) and printed on a white card with a fixed-ink edge; a `SampleCard::Kind` is its
  kind's artwork, or its glyph on a fixed-ink paper card, so the picture does
  not change with the theme. A picture that will not decode draws its kind's
  card, and a member past `FolderSample::MAX_CARD_BYTES` — a third of
  `MAX_THUMBNAIL_BYTES` — is its kind outright, so a folder's one worker job
  reads no more than one thumbnail may. The cards are one shared slice, so
  every key naming a folder costs a reference count rather than a copy, and
  a sample's equality is over its cards as drawn (`FolderSample::cards`). A
  sample holding a picture reads member files, so it is thumbnail-class
  work, and its request carries the same sample with every picture as its kind
  as the tier below, drawn until the pictures land. An empty sample, a side
  under `MIN_COMPOSITE_SIDE`, or a back or front that will not draw resolves
  the plain `FolderFilled` picture instead.

A drag carries a request across to the desktop as itself:
`IconRequest::carried` gives the `DragOwnIcon` a bundle's or a RISC OS
application's request names — `None` for any other request, or for a path past
`ICON_PATH_MAX` — and `IconRequest::from_carried(kind, own)` rebuilds that very
request in the session, so a dragged item's own picture resolves by this one
order. The version a listing names is `tairix_abi::fs::DocumentStamp`, the one
type the cache key and the drag's wire share. A request may name a
**stand-in** (`IconRequest::standing_in`): an own picture drawn while its own
is still produced — what a dropped bundle is drawn by while it is written and
read, the picture its drag carried — and never in place of an own icon that
was refused.

A bundle's manifest is authored by whoever built the bundle, so it is treated
as untrusted input at that boundary: it is read under the ABI's own wire
bound, decoded by the shared fail-closed header decoder, and the asset name is
accepted only as a plain file name (`tairix_path::validate_file_name`) and
then resolved *inside* the directory it came from. A bundle therefore cannot
aim the desktop at a file outside its own `Resources/`, and one that tries
simply draws its class picture.

`ArtworkCache` retains each decode — success **or** refusal — keyed by what
was resolved (an asset path, or a bundle directory) and the pixel side, over
the one shared reclaimable-memory cache
(`lib/reclaim`, `plans/SMARTRAM.md`), so a crowded or crafted bundle store can
never grow a session without bound and a bad asset is not re-read every frame.
A cache miss reads the bytes, refuses **before** rasterising when they exceed
`MAX_ARTWORK_BYTES`, rasterises, verifies the reply is exactly `side`×`side`
straight-alpha RGBA8 with checked arithmetic (never a panic), and builds the
`Surface`; a zero side, an unreadable path, an over-long asset, a refused
decode, or a wrong-length reply all yield a cached `None`. Lookups return a
**borrow** into the cache, never a clone, so a grid drawing many icons a frame
reads each surface in place. `artwork_cache(label, seat, (fb_bytes,
memory_bytes), pressure, sink)` builds the cache identically for every consumer,
and
`IconArtworkSource` binds a cache to its resolver so a renderer receives a
plain `IconArtwork` lookup that knows nothing about I/O. `NoArtwork` is the
all-built-in lookup a headless build or a test uses — it never resolves any
artwork, so every draw site falls back to its built-in picture.

A picture's soft shadow is its own entry: `IconArtwork::shadowed(request,
side, cast)` resolves the picture and then the shadow `cast` throws from its
coverage (`tairix_raster::cast_shadow`), retained in a slot of its own — the
picture's key and side with the cast — beside the picture it was cast from, so
a frame blits a mask and never blurs.
A shadow is cast in this process from pixels already retained, so no resolver
is handed one. Only a cast mask is kept, and never in its picture's place: it
is admitted beside the picture (`ReclaimCache::retain_beside`), and one the
band leaves no room for beside it is not cast at all, so a tight cache never
trades a tile's picture for its shadow and decodes the picture again next
frame. One that cannot be cast or kept is withheld for that draw
(`IconPicture::shadow_withheld`) — the tile then draws none rather than
blurring itself — and asked for again next time. Every key a miss retains is
built fallibly, so a heap that refuses its text falls the draw a tier.

A bundle is keyed by its *directory*, not by the asset its manifest names, so
the manifest read is paid once per bundle and a bundle that declares no icon
(or names one that will not decode) remembers that refusal too rather than
re-reading it every frame. A bundle drawn from a directory listing is also
keyed by its version (`IconRequest::listed_bundle`, `BundleVersion`): the
directory's `DocumentStamp` as the listing named it until its producer reads
the files it is pictured from, then the stamps of its manifest and icon file
(`BundleFiles`), which the resolver answers (`ArtworkResolver::bundle_version`).
A bundle replaced at its path, or one whose files changed, is a new key, one
whose files stand keeps its picture, and an old answer ages out of the cache by
least-recent use. Nothing invalidates an entry. A bundle found in a program
store has no listing and is named with no version (`IconRequest::bundle`). A kind's shipped masters are keyed by the kind
(`ArtworkKey::Raster`, `ArtworkKey::Vector`), not by a formatted path.

A lookup compares the slot it wants in a borrowed form taken from the request,
so a retained picture is served without building a key: only a miss builds the
key the resolver is handed and the slot is retained under.

## What pressure may take, and what it may not

The cache is built through `tairix_reclaim::working_set_ui_cache`, so its whole
budget is declared the owner's live **working set** and its first
`UI_CACHE_RESERVE_BYTES` **irreducible**: mild and moderate memory pressure
take none of it, and severe and critical take everything above the reserve.
Re-deriving an entry here is not local work the owner can repeat at will — it
is a capability-gated read plus a parser-sandbox round trip — so giving it back
before memory is genuinely short frees a figure the machine barely notices and
immediately costs both again, per icon, on the next repaint
(`plans/SMARTRAM.md` section 6.4).

The ceiling is the machine's standard share of its memory
(`CacheBudget::from_backing`), never below **one screenful** — what a machine
that cannot report its memory keeps. What was decoded therefore stays: a folder
left and browsed back to, the scroll-back of a long one, the icons of every
window a file manager has open. Below the ceiling only least-recent use takes
an entry. The screenful floor is what one frame can draw: a grid of icons is
nowhere near a fraction of it — a 480×480 file-manager window draws some 117 KiB
of icon where a sixteenth of its frame is 57 KiB — and a cache that cannot hold
what one frame draws evicts an entry the very next paint asks for again, which
is either a wrong picture on screen or a read and a round trip per icon per
frame. A display that changes size re-holds the cache to it
(`ArtworkCache::rescale`) against the same memory figure.

An entry is charged its key's heap bytes beside its pixels
(`ArtworkKey::heap_bytes`) — a folder key names its members' paths, a program
key its name and home — so the keys of a large listing count against the
budget rather than growing beside it.

Where retention genuinely is refused — an entry larger than what the budget can
hold, or an output whose budget is smaller than one decode — the decode cannot
be kept and the draw site falls back to its built-in picture, which is the
tier that exists for it. What must not follow is asking again on every frame, so the
cache reports the refusal to the resolver that produced it
(`ArtworkResolver::declined`) and a deferring resolver holds that key back until
the band moves.

## Who does the decode, and when

A read plus a sandbox round trip is far too much to spend inside a paint that
has to stay responsive, so `ArtworkResolver` is the seam between *deciding what
a draw needs* and *producing it*:

- `InlineArtwork::new(reader, rasteriser)` reads and decodes on the calling
  thread. It is the whole of what a program with nothing to defer to needs, and
  the path a process the kernel granted no thread falls back to.
- `ArtworkDesk` is the deferring resolver: it answers `Resolved::Pending` for a
  key it has just recorded, and `Resolved::Done` once a producer has delivered
  it. Nothing is retained meanwhile, the draw falls to the tier below — for the
  last tier, the built-in picture — and the same lookup serves the artwork once
  the pixels land. `collect` and `want` say too whether the call recorded the
  decode, the one ask a producer is owed a wake for, so a screenful of tiles
  still pending wakes nobody on every paint.
- Both produce the decode through `render_artwork`, so where it ran cannot
  change what it produced.
- **A process is pictured from the name the kernel attested it.**
  `IconRequest::program(kind, name, home)` resolves that name to the first
  bundle of that name in the program-store order and then through that bundle's
  own manifest, falling back to the class artwork and the built-in picture as any
  other request does. It exists because a surface listing *processes* has
  nothing else to work from: the kernel attests a task's name from the store
  path it loaded the image from and carries no image path, so the name is the
  identity there is, and it is not caller-supplied — a task cannot choose the
  picture it wears.

  The order is the identity order, `tairix_appstore::identity_roots`
  ([`lib/appstore`](appstore.md)) — **not** the command-search order
  (`lib/cmdres`), which carries `PATH` and omits the service store,
  while a running image can come from any store that holds a bundle and never
  from a `PATH` entry. Every read-only, system-signed store is tried before the
  asking session's own two, so planting a bundle of a system program's name
  cannot change the picture that program wears; the user's stores supply icons
  only for names no system store holds. Only the *asking* session's home is
  searched, so no account chooses the picture another's task wears, and a home
  `lib/appstore` refuses contributes no store rather than a guess.

  The cache is keyed by the name *and* that home — two sessions asking about
  the same name may legitimately resolve different bundles — so a listing of a
  hundred tasks costs one resolution per distinct program rather than a
  directory walk per row per frame.
- **When a wake falls due is the desk's rule, not each producer's.**
  `ArtworkDesk::deliver` answers a `Delivered` carrying two independent facts:
  `kept()`, whether the answer was recorded, and `wake()`, whether the
  embedder's loop is owed a nudge now. A wake falls due once something has
  landed *and* the queue has drained of icons still wanted, so a surface wanting
  thirty icons costs one repaint rather than thirty and they appear together; a
  lone icon empties the queue at once and still lands immediately. A producer
  serving one share of the work — the file manager's reader of one volume —
  takes and delivers through `next_job_where`, `next_thumbnail_where` and
  `deliver_where`, and its batch drains when its own share does, so a share
  whose producer is held up on a slow device holds no other share's wake back.
  The decodes waiting are kept apart by share, each given its share by the
  embedder's `route` the first time a producer looks and again only after
  `reroute`, so a take or a delivery looks at its own share's decodes alone,
  and across the shares a producer admits the first asked goes first. The debt outlives the delivery
  that incurred it, which is why the two facts cannot be one flag: a job the
  desk had already answered, handed back after its batch drained, keeps nothing
  yet still owes the wake that would show the earlier answers. Holding the rule
  here is what stops the three producers that drive a desk — the desktop
  session, the file manager and the Switchboard — from each keeping their own
  count and drifting apart.
- **A landing names what came back, not merely that something did.**
  `ArtworkDesk::take_landed` answers a `Landed`: `is_empty()` for the loop
  that only needs to know whether the wake carried anything, and
  `resolves(request, side)` for a surface asking whether *this* item's picture
  moved. Every tier of the request is asked, not only the one that answers
  today — a request whose own icon is still being produced draws its class
  artwork, so the class artwork landing is what moved its pixels — which makes
  the answer an over-approximation in the safe direction: at worst one item
  repaints and looks the same, where a missed latch would leave it stale. A
  refusal lands like a picture, because the item that asked now draws the tier
  below. Without the names, every surface drawing any artwork has to repaint
  whole for a batch that moved one slot.
- **A surface repainted in part says what else it shows.** Withdrawing the
  thumbnails no surface asks about (`ArtworkDesk::sweep_thumbnails`) needs an
  ask from every surface, and a pass that repainted only the items a landing
  moved asked about only those. `ArtworkCache::still_shown(resolver, request,
  side)` names the rest — the tiers `prefetch` would — and the desk marks what it
  already holds as asked (`ArtworkDesk::keep`) but queues nothing: a picture the
  cache evicted is already on screen, and asking for it again would let a
  working set larger than the budget decode itself in a loop.
- **Nothing is read from a tree still being written.** A copy creates a bundle
  before it writes the manifest and icon inside, so a decode run meanwhile
  would picture or refuse the half-written bundle, and that answer would stand.
  `ArtworkDesk::hold_under(tree)` produces nothing asked for at or under
  `tree` — an asset, a bundle, a picture file, named by its path — and records
  none of it, so it draws the tier below and holding a tree costs one path
  however much of it is shown; `release_under(tree)` names the tree in the next
  `Landed`, each item drawn from inside it asks again against the finished
  tree, and each bundle under it whose files were read before is read again.
- **A listed bundle is read again when its files move.** The desk remembers,
  per bundle and version listed, the files its producer last read it from
  (`ArtworkDesk::version_of`, at most `MAX_LISTED_BUNDLE_DIRS` directories of at
  most `MAX_LISTED_VERSIONS` versions each, the directory asked about least
  recently forgotten first with every version of it, through an `LruMap` keyed
  under the embedder's key, `ArtworkDesk::new`, since a user names the paths), keys
  its picture by them once read (`deliver_listed`), and follows those of the
  bundles asked about since the last sweep (`sweep_follows`, which walks the
  followed alone, at most `MAX_FOLLOWED_BUNDLES`) where its embedder follows
  bundles (`follow_bundles`). One let go while off screen or past the bound is
  followed again once asked about with room, its files read anew, and the
  embedder learns a reader is owed the read through `recorded`; one whose wait
  was refused is not followed again until its listing moves. The embedder arms a
  change wait on each file before reading it and reports a change (`moved`);
  a read finding the files as they were decodes nothing (`unchanged`), and one
  under way when they moved is made again after it. Every producer makes a
  decode the one way: `ArtworkJob::produce` reads a listed bundle's files
  through the embedder's seam first and decodes only where they differ from
  those its picture was last read from, and `ArtworkDesk::deliver_produced`
  records what it made (`Produced`). The waits, the read they guard and the
  thread that parks on them are `tairix_browse::follow`'s, which the desktop
  session and the file manager share.
- **An exhausted heap answers rather than aborts.** Nothing an ask, a collect
  or a delivery records grows infallibly: what the heap refuses goes unrecorded
  and is asked for again by the next paint, and a landing it has no room to
  name lands as everything (`Landed::resolves` answers every request), so no
  item waits on it unrepainted.
- **A turn asks each bundle's version once.** `ByTurn` wraps an embedder's
  resolver and answers every ask for a listed bundle's version after the
  turn's first, so a tile's paint, prefetch and still-shown note take the
  readers' lock once. The file manager's pipeline and the desktop shell each
  begin a turn at the head of their loop's turn.

The desk holds no lock, thread, or syscall, so its whole policy is host-tested.
Two embedders drive it over the same rules, and both do it the same way: each
parks a worker thread on the desk behind the runtime's futex mutex and is woken
back through the wait-set it already parks in — the desktop session and the
file manager each on the reader serving the volume each decode reads from
(`plans/FIX-DESKTOP.md` DESK-8/DESK-11/DESK-12, `plans/NEW-FILEMANAGER.md`).
The lock carries only the desk: the decode cache stays on the paint side,
because a picture is handed out as a borrow into it and a borrow cannot outlive
a guard. So the read and the sandbox round trip run with nothing held.

### What the desk remembers

An answer handed over is *forgotten*: the cache that collected it owns it, and
if the cache later drops it the next paint's miss is a genuine one that must be
produced again. Remembering "already answered" instead left an evicted icon
drawing its glyph until unrelated input arrived, because nothing else would ever
ask for it — the file-manager defect that made a scrolled grid of
`/System/Commands` fall back to the generic bundle picture.

The decode cache is budgeted, though, so it can be asked to hold more than it
will, and a decode it *refuses* must not be offered again: the repaint its
landing drove would ask, the answer would be refused again, and every icon on
screen would be read and decoded every frame, precisely when the machine is
short of the memory that would have held them. The cache says so, with the
bytes it could not keep (`ArtworkResolver::declined`), and the key is held as
declined until `ArtworkDesk::retry_declined` re-offers it — on the pressure
band's own wake or an output's change of size, and only where the cache now
`holds` that many bytes (`ArtworkCache::holds`), since a band that did not
widen the room would only refuse it again after a whole read and decode. A
re-offered key is named in the next `Landed`: what an item draws without it is
already on screen, so nothing else would make that item ask again.

A pending tier **stops** the walk rather than falling through, because whether
a later tier is reached at all depends on what this one turns out to be. A
deferred request therefore costs exactly the reads a synchronous walk would,
spread over as many answers as it has tiers to try. The exception is a
thumbnail-class tier — a thumbnail, or a folder whose sample holds a picture
(`ArtworkKey::is_thumbnail_class`): it is queued behind every icon and always
replaces the tier below once it lands, so the walk goes on and draws that tier
meanwhile, and `prefetch` asks for both.

`ArtworkCache::prefetch` is what keeps that spreading invisible. A caller that
knows what it is *about* to draw asks for it there, and the cache asks the
resolver for the one tier it does not already hold — so the decode is finished
before the frame that needs it. Without it, a surface showing a screenful of
icons paints every one as its built-in picture and replaces them a round trip per
icon after the user is already looking at it. `InlineArtwork` prefetches
nothing, which is right: it has nothing to prepare, and "preparing" would be
the very stall the caller is avoiding.

`artwork` hands out a borrow, which is right for a surface that paints from
the cache and asks again next frame whatever the answer was. A caller that
*stores* the picture instead — a window's title-bar identity, resolved once
when the window opens — asks `owned_artwork` and receives an `ArtworkOutcome`:
`Ready(surface)`, `Refused` (asking again would only repeat it), or `Pending`
(ask again when the producer says the decode has landed). `owned_artwork` also
hands back a decode the cache was too tight to retain, rather than throwing
those pixels away.

## Thumbnails that persist

`ThumbnailStore` keeps decoded thumbnails across runs in one blob of an
application's own bulk store (`plans/FILES-INTERACTION.md` FI25; the file
manager is its consumer, through its `ArtworkRasteriser::thumbnail`).
`serve_thumbnail(store, document, decode)` answers the stored picture
of the open document's version, or decodes and keeps it, reaching the store
through `StoreAccess` for one lookup before the decode and one insert after it,
never across it: a store several decoders share is held by none of them while
it reads a document.

- **Exact or not at all.** A `StoreKey` is (volume, inode, content
  generation), built only from a stamp naming an identity and a non-zero
  generation (`StoreKey::of`), so a changed file is another key and a file on a
  volume that keeps no generation is decoded and never stored.
- **A hit is still re-proven.** The store is consulted only after
  `render_thumbnail` has opened the file without following a link and matched
  its stamp to the listing's, so a file the user can no longer open is never
  pictured; a hit reads no content.
- **Only a decode of one version is kept.** After the decode the document is
  stamped again through its open handle (`ArtworkDocument::restamp`); a decode
  that raced a write is drawn and not stored.
- **The blob** is a checksummed header naming the version, side, decoder
  revision and sets, a table of
  64-byte slot headers, and page-aligned payloads of `side`×`side` RGBA8. A key
  hashes, with a fixed seed, to one four-way set: a lookup reads the set's four
  headers and one payload, and an insert takes the key's own way, an empty one,
  or the set's oldest by insertion, so a hit writes nothing. The blob is sized
  to the extent ceiling it is given, written sparsely, and needs no scan to
  open; a header for another version, side, revision, set count or way count,
  or a blob shorter than the layout, formats it afresh. The revision is the
  thumbnail decoder's (`tairix_sandbox::imagerender::THUMBNAIL_REVISION`),
  raised when a decoder or the fitting changes its pixels, so a fix to either
  is never hidden behind pictures drawn before it. A lookup reads into a
  fallible buffer, so a store short of memory misses rather than aborting.
- **Torn writes read as empty.** A slot header carries a CRC-32C over itself
  and its payload and is written after the payload, so a crash mid-slot — or
  two instances writing one way at once, since a delegated blob takes no
  advisory lock — leaves a slot that does not check out, never the wrong
  picture.

`StoreFile` is the positioned I/O it runs over: `tairix_rt::File` under the
`rt` feature, an in-memory blob in its tests.

## Stability

Tier: `experimental`.
