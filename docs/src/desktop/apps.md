# Default desktop apps

The default graphical applications live under `userland/apps/`. They are
ordinary `.app` bundles (`AGENTS.md` §16.5) that consume the shared desktop
`lib/*` crates — `tairix-geometry`, `tairix-theme`, `tairix-raster`,
`tairix-font` — exactly as the taskbar does, and never depend on the window
manager (`AGENTS.md` §17.4).

## Every app asks the desktop first

An application cannot draw honestly without knowing three things the session
owns: how large the screen is, what UI density the desktop runs at, and
whether the theme is light or dark. Guessing any of them is a defect — a
window that opens larger than the display, a layout at the wrong density, or
a window still dark after the user switched the desktop to light.

So every graphical app starts the same way, before it sizes or paints
anything: `WindowClient::connect` returns the seat's
`tairix_abi::desktop::DesktopInfo`, and `tairix_window::Desktop` holds it.
From that, uniformly:

- `Desktop::window_size(logical_w, logical_h)` gives the size to open at —
  the app's preferred size, authored in logical pixels as every desktop
  length is, resolved at the live density and capped to the screen. There is
  one such call per app; none computes it itself (`AGENTS.md` §2.2).
- `Desktop::scale()` replaces what used to be a hard-coded 100%, and feeds
  every `BitmapFont::for_role` and every control's layout.
- `Desktop::appearance()` is applied to the app's `ThemeRegistry` *before*
  the first frame, so a window opened into a light desktop opens light.
- `Desktop::refresh()` is the rate the desktop composes at, which every
  animation the app runs paces its frames by — never a period of its own. (A
  game's frame *budget*, what a frame may cost, is a different number: WinterSun
  states its at a 60 Hz baseline and still paces by the display.)
- `app::adopt_desktop` answers a `Wake::DesktopChanged`: the app holds a
  `Desktop` system notice member (the shared shell arms it), reads the state
  the session published, and adopts it into both its `Desktop` and its theme
  registry. Only a real change costs a re-theme, a re-layout and a repaint; a
  wake carrying nothing new costs none. An app with no window open is told
  too, so its next window opens in the appearance in force.

Both failure paths state their reason and neither invents a value: a refused
query, or a density this client cannot draw at, exits fail-loud with the
app's no-window code (`AGENTS.md` §2.24); a refused *change* is reported on
`stderr` and the app carries on at the last desktop it accepted, rather than
drawing at something it could not validate (`AGENTS.md` §5.4).

The query is read-only and carries no capability: it describes the caller's
own seat, names no other principal's data, and grants no authority. See
[Variable DPI and UI scale](./dpi.md) and
[Desktop session glue](./session.md).

## One instance per user, unless the manifest says otherwise

Launching an application that the user already has running does **not** start
a second process: the desktop asks the running one to open. That is what a
user means by clicking a program they already have open, so it is the
*default* — a bundle whose instances are genuinely independent declares
`instances = "multiple"` in its manifest, which the signed
`AppInfoHeader` carries as `APPINFO_FLAG_MULTI_INSTANCE`. The claim is in the
signed manifest rather than on the window channel for the same reason the
icon-bar opt-out is: a running process must not be able to change how many of
itself may exist. Only the desktop's launch gate reads it, so a command app
declares nothing.

The desktop resolves every launch through **one funnel**
(`tairix_desktop_session::resolve_launch`), which in order:

1. looks the bundle's entry path up in the launch table. **No live instance
   means spawn** — and the manifest is not even read, because there is
   nothing to reach, so the answer cannot depend on what it says;
2. reads whether the bundle runs one instance, from the same
   one-read-per-bundle cache the icon-bar identity comes from. It is
   cache-only, deliberately: a launch is a click, and a click may not wait on
   the filesystem (`AGENTS.md` §28). A bundle the session has not resolved is
   treated as a singleton, the conservative answer;
3. hands the request to the live instance. A launch that **names a target** has
   exactly one route — the target itself — and is all-or-nothing: an instance
   that will not take it spawns instead, which still shows what the user asked
   for, whereas asking for a bare window would raise an empty one and lose the
   target. A launch that names **nothing** asks the instance's **icon-bar
   default** action (a new window), then **raises** its most recent window;
4. **fails closed to spawning.** An instance that cannot be reached at all —
   no window, no icon-bar presence, a mailbox that has gone — is spawned as
   before, so a launch never silently does nothing.

The funnel is reachable by a launcher that is **not** the desktop, through
`WindowRequest::HandOverLaunch`: without it a file manager that spawns a viewer
per document bypasses the funnel entirely and a bundle declaring one instance
gets several. The reply is `Reached`, `Started` — the desktop started the
instance and holds what it was handed for it — or `NotRunning` — "not running" is an
answer rather than a refusal, and is what tells the caller to launch the bundle
itself. The live instance is resolved from the **resident** icon-bar slot (the
bundle each slot-holder was launched from, which the strip already records for
its icons), so an application that declared no icon-bar presence is not
resident and is not found — the same reason a bare launch cannot ask it for its
default action.

## Handing a document to a running instance

A relaunch that names a folder or a file reaches the running instance through
a **wake plus a pull**, because a `WindowEvent` is a fixed 40-byte frame and
every event pays the widest event's width — a path is far wider than one.

- `WindowEvent::OpenRequested` is the wake. It says only *you have at least one
  target waiting*, and it is **application**-scoped, like the icon-bar events:
  the instance a hand-over most needs to reach is the one with nothing open, so
  a window-scoped wake would leave a resident application unreachable. It
  travels to the application's declared icon-bar route, or failing that to the
  event endpoint of its most recent window.
- `WindowRequest::TakeOpenTarget` is the pull, and names nothing — the queue is
  the calling application's, whose identity the kernel attests. The reply is
  the oldest queued target, or the empty answer once the queue is drained.
  Popping is what makes a target one-shot, so no id is minted or validated and
  the ordering is the protocol. An application drains in a loop: one event may
  cover several targets, and another may arrive mid-drain.
- A queued target names a place or carries a file. A `Path` names a file or
  folder, and an `Image` a disk image or archive to attach; a `Pane` names a
  place inside the application; none confers anything. A `Document` is a file
  *already opened* by whoever handed it over, reachable through a one-shot
  delegation the kernel minted to this application — the only form an
  application that requests no filesystem capability can act on — and a
  `Placed` file is one dropped on one of the application's windows at a point
  that window answered places it, read-only, which the application reads into
  that window's document. An `Application` is a RISC OS application folder
  delegated confined beneath itself (`GRANT_SUBTREE`) to the bundle claiming
  RISC OS applications, marked by its `RiscOsRole` — a resource, a
  document's claimant, or the application run — and carrying its registry
  key and the user's choices for it.
- The queue lives in the window engine beside the pending pick and the
  unanswered menu open, bounded per application by `WINDOW_MAX_OPEN_TARGETS` —
  a containment bound, not a capacity (`AGENTS.md` §24.4). Reaching it refuses
  the newest target with the refusal stated rather than dropping an older one
  silently. It dies with the client, and so does any delegation queued for it.
  One delegation handle is queued once however often it is handed over,
  whichever entry carries it: a handle is one-shot and the kernel returns the
  *same* one for the same authority twice, so a second entry would promise a
  file the first pull consumes.
- Queueing and waking are **one** operation (`hand_over_open_target`),
  because they are one invariant: a queued target the owner was never woken
  for would sit unreachable. The engine confirms the instance is reachable and
  has room, wakes it, and only then asks the caller for the entry — so a
  document's delegation, which the kernel cannot take back, is minted only for
  an instance that takes it, and a refusal at any step leaves nothing queued
  and nothing delegated. The caller may therefore read the answer as "the
  instance has it".
- A RISC OS launch queues as one group (`hand_over_open_targets`): its room
  declared and checked before anything is minted, every entry admitted or
  none, so the folders a launch boots arrive with the target they boot for
  and a drain ends only between groups. A group goes only into an empty
  queue, and only once the instance has said it took the last
  (`OpenTargetsTaken`, sent once every grant it pulled is redeemed or let
  go), answered `Busy` until then: the kernel hands back the handle still
  pending when the same authority is granted again, so a group sharing a
  folder with one not yet redeemed would carry that handle, and one of the
  two could not be taken. Said while a target is still queued it lets no
  group through, and what an instance left untaken ends with it.
  `HandOverTarget::Application` hands
  an application folder over, and `HandOverTarget::RegisteredDocument` a
  document with the registry key of the claimant to boot first; the desktop
  opens what each boots off its loop, starts the handler where none runs —
  with `OPEN_TARGETS_ROLE_ARG`, so one that knows it opens no window of its own
  over what the user ran — answers `Started`, and holds the group until the
  handler can take it.
- A **path** confers no access. The application opens it under its own
  authority, exactly as it would a path in its own argument list — which is
  why `files.app` puts every open target through the very same
  `location_components` rule its command line's starting location goes
  through.
- A **document**'s authority is relayed, never lent. The grant arrives minted
  by the *asking* process to the session, from a descriptor that process opened
  under its own `CAP_FS_ACCESS`; the session redeems it and hands the same
  authority on to the instance, and the kernel copies the **first** grantor's
  captured identity onto the onward delegation rather than re-capturing it. So
  the document is read under the authority of whoever opened it, never the
  session's own larger reach, and there is deliberately no way to ask the
  session to open a *path* on an application's behalf. A refused relay
  delegates nothing and answers `NotRunning`, so the caller spawns — which
  still shows the document.
- The one document the session opens itself is one the **user** opens from
  the desktop: a double-click on a file icon is the user's own gesture on a
  listing the session shows, exactly as a pick in the trusted picker is. The
  session opens it through the same rule the file manager uses
  (`tairix_browse::document::open_for`) and hands the descriptor on — to a
  running instance as a `Document` target, or to a fresh process on its
  standard input — never the path, which an application that requests no
  filesystem capability could do nothing with.
- A document is handed over **read-write** only when the application's signed
  manifest claims to edit what it opens (`document-access = "read-write"`,
  `docs/src/abi/appinfo.md`) *and* the user may write it; otherwise, and on a
  read-only volume, it is opened read-only. A writable delegation carries the
  reach its opener held (`GRANT_EXTENT_INHERIT`), which the kernel keeps or
  shrinks but never widens. A fresh launch is told which it got by
  `DOCUMENT_WRITABLE_ROLE_ARG` in place of `DOCUMENT_ROLE_ARG`, a running
  instance by its `Document` target's `writable`, and a pick by
  `FilePicked`'s. The trusted picker opens a chosen document by this rule
  too, but for a file chosen to import into a document
  (`PickPurpose::Import`), which it always hands over read-only.

## Bringing an open window forward

Restacking is the session's: an application cannot raise a window on its own
say-so, or anything could jump over the user's work. What it may do is answer
a request the user made by showing a window it already has.
`WindowRequest::ActivateWindow` raises one of the caller's own windows and gives
it the keyboard, and the window engine honours it only while the caller holds
an **activation**:

- the engine hands one to an application when it delivers it a user-driven
  application event — `AppBarDefault`, `AppBarMenu`, `AppBarEntered` or
  `OpenRequested` — recording the window that held the keyboard then
  (`Activation::Granted`), and the first activation request spends it;
- an activation is void once the keyboard is anywhere else, however it moved,
  so a gesture long past cannot be cashed in over the user's work;
- a hand-over lends one while nothing holds the seat and either the user is
  working in one of the caller's windows or the caller holds an activation of
  its own, which the hand-over spends — so a row chosen on the caller's
  icon-bar menu brings forward what it hands over to; otherwise its target
  still arrives but is `Activation::Withheld` and brings nothing forward;
- a caller one of whose windows already holds the keyboard may restack its own
  windows without one, since the user is working in it.

Anything else is `PermissionDenied`, a window the caller does not own is
`NotFound`, and the session refuses a raise while the seat is held — by the
lock, the picker while it has the keyboard, the elevation prompt or a
confirmation (`seat_held`) — or a drag is carried, and a raise of a window an
alert, an owner-modal dialog or its own pick holds. While the seat is held no popup or pick opens and a window's
first frame shows it beneath the surface holding the keyboard, so nothing can
take the keys typed at a prompt. Granted raises (`WINDOW_RAISED`), refused
ones (`RAISE_REFUSED`) and withheld hand-overs (`HAND_OVER_WITHHELD`) are on
the audit trail. The policy is the engine's (`WindowServer`); the session
answers which window has the keyboard and performs the raise.

This is how the file manager keeps one window per folder: asked to show a
folder a window of its own already shows — from its slot, its slot's menu, or
a folder opened on the desktop — it activates that window rather than opening
a second. The comparison is made again when a window's first listing lands,
so a window that fell back from a folder it could not list to one already
shown raises that window instead, stating why there. A refused activation
still shows the folder, in a new window in front, and the one it could not
raise closes. Windows that come to one place however they got there — a
navigation, or a climb out of a volume that left — leave one window there:
the one holding the keyboard, else the one the user last came there in, else,
of windows that only climbed there, the one there longest. A window holding a
gesture, a question, an operation, a clipboard or a navigation under way is
never closed for it; its set converges once it is idle.

When a volume leaves — ejected, disconnected, or still listed but unavailable
— every window within it goes to the place above it at once. A volume the
kernel says was disconnected without being ejected (`VOLUME_REMOVALS`) is
stated once, in one alert naming every volume that went together and what
became of what was being written to them, however many windows showed it; a
volume ejected first is stated by nobody. A window's re-read of its own folder
that the folder's absence refuses climbs, as a folder the watch reports gone
does; one its device refuses waits for a mount-table read asked for after it,
so a volume that went is never also stated as a device that failed, one being
ridden out is read again once it is back, and one still attached whose device
failed is stated once for all its windows.

A path that names a file rather than a folder — from the command line, or the
desktop showing where a document lives
([session](session.md#showing-where-a-document-lives)) — is shown in the folder
holding it, the file selected and brought into view (`Ladder::show_instead`),
and that is no move to state. A window already listing the folder with the file
in it is brought forward and selects it there without listing anything; one
whose listing does not show the file yet selects it once a listing does
(`Browser::follow`).

## An overlay is a popup surface, never pixels in the app's own window

A menu, a settings sheet, a tooltip, or any other transient overlay drawn
*inside* an app's window surface is clipped the moment the user shrinks that
window, and cannot be larger than its owner. So an app opens each overlay as
its own **popup surface** — undecorated, positioned by the app, stacked
directly above the window that owns it (`plans/APPWIN.md` AW6; the protocol
side is [Window manager](./wm.md#app-owned-popup-surfaces)).

Uniformly, for every app:

- `WindowClient::create_popup(&PopupSpec { .. })` names the app's own parent
  window, the popup's granted frame region and event endpoint, its geometry,
  and an offset in physical pixels **from the parent's client origin** — an
  app is never told its own window's screen position, so it never computes a
  screen point. The session resolves the parent's live origin and clamps the
  whole popup onto the screen, which is why an overlay *larger* than its
  owner's window (a settings sheet over a tiny window) opens whole: the app
  asks for the offset that would centre it and lets the clamp do the rest.
- The popup is sized from the **overlay's** own preferred extent, measured
  against the screen rather than the window — so shrinking the window can no
  longer shrink the menu or the sheet.
- The overlay's events arrive under the popup's own window id with
  **popup-local** coordinates, so one event mailbox serves both windows and
  the app demultiplexes on `WindowEvent::window_id`, hit-testing the overlay
  against the popup's own viewport. The app's own window keeps drawing
  nothing of the overlay.
- Dismissing the overlay closes the popup and unmaps its region; closing the
  app's window takes any popup with it, and a popup counts against the same
  per-client window budget as an ordinary window.
- Showing an overlay is an incidental, refusable action: a refused popup is
  stated on `stderr` and simply not shown — never a crash, and never a
  fallback to a clipped in-window draw (`AGENTS.md` §2.24, §5.4).

The file manager's *Open With* chooser is a popup. A window menu is not —
that is the desktop's one menu chain ([Menus](menus.md)) — and nor is the
terminal's Settings, a modeless dialog (`plans/GUI-TERMINAL.md` §9).

### Tool windows

A palette an app lets the user tear out of its window opens as a **tool
window** (`plans/APPWIN.md` AW7; the protocol side is
[Window manager](./wm.md#tool-windows)): framed and moved by the window
manager's mini title band, above its owner, off the taskbar.

- `WindowClient::create_tool(&ToolSpec { .. })`, or
  `WindowPane::open_tool`, names the owner, the client's geometry, its offset
  from the owner's client origin, its title, its `sizing` — fixed, or the
  range of clients a user may resize it within by its edges, never maximized,
  each size it settles at told as `WindowEvent::Resized` on its own id — and
  optionally a `carry`: the
  place along the band at which the press the owner still holds carries the
  new window on, so a palette dragged out of its window keeps following the
  pointer without the button being let go. The owner then hears no release
  for that press.
- While the user moves it, `WindowEvent::ToolMoved` says where the pointer is
  over the owner's client area, or that it is elsewhere, and whether the move
  has ended — enough to dock the palette again where it is let go.
- A document application gets all of this from the document host
  (`tairix_window::docapp`): its view declares the tool windows it wants
  (`DocumentView::tool_window`), each a rectangle of the window's own drawing
  laid out beside the window, and the host opens, resizes, retitles, closes,
  routes and paints them to match — restating the range a resizable one may be
  sized within as the view asks, handing each size the user gives one to
  `DocumentView::tool_resized`, then repainting that tool window alone — so
  the view draws and hit-tests a floating
  palette with the code that drew it docked; a menu the view anchors on a tool
  window's part of the drawing opens over that tool window. Paint's panes are
  the first consumer ([Paint](paint.md)).

An overlay's picture is **retained between frames**, exactly as the terminal's
grid picture is, and its paint is scoped to what the round reported. The
sheet's `Slider`s, `Toggle`s and rows report the rectangles they change into
the shared damage sink ([Controls](../lib/controls.md)); the terminal's
`SheetScreen` is what those reports are worth something to — it clips the
render to them and presents only that rectangle. Without it a slider drag cost
the whole sheet per pointer sample: a screen-sized surface allocated afresh,
every tab, row, label and swatch re-rendered, and the whole popup presented,
several dozen times a second, so the knob lagged the pointer. A change no
control could have reported — a re-theme, a new scale, a frame region the
session took back — covers the sheet instead, which is that change's true scope
(`AGENTS.md` §28). A profile adopted from the store, or edited in another
window, is reported row by row by the sheet itself, and leaves a drag, the
selected well and the focus where they were.

**A control's own report is never the whole scope.** An overlay composes state
*above* its controls, and every such change is the overlay's to report or the
retained picture keeps showing the old one. Four kinds are the host's, and the
sheet resolves its geometry once per routing pass so each report names the very
rectangle the control was hit-tested and drawn in: switching a tab replaces
every row of the body and re-clamps the bar beside it, so both bands are the
scope; a value written back into a control is also spelled out in the label
next to it, so the whole row is; a scroll moves every row, so the body is; and
a mark of the host's own — keyboard focus, the scheme dot, the colour picker
the selected colour well points at another well — costs the elements it moves
between. A host that scopes its paint to its controls' reports alone leaves the
tab it came from on screen (`plans/GUI-TERMINAL.md` §9).

The sheet's body scrolls in pixels through the shared `ScrollView`: its rows
are laid out whole and a row the body's edge crosses is drawn cut by it, with
only the part that shows taking the pointer. The wheel over the body or its bar
scrolls it and moves no keyboard focus; a key on a row scrolls the least that
shows that row.

## Filesystem browser (`tairix-files` over `lib/browse`)

The filesystem browser navigates the §16 filesystem layout and renders the
current directory through the active theme. It is split into a navigation
**model** and a **renderer**, both driven by an injected directory-read seam,
so the security-relevant logic is testable without a kernel (`AGENTS.md` §7).
The engine — the model, the renderer and its row hit-test, and the validated
path spelling described below — lives in the shared `lib/browse` crate
(`tairix-browse`), because the desktop session's trusted file picker
(`plans/APPWIN.md` AW5) drives exactly the same engine; the `tairix-files`
package is only the `Run` binary that composes it over the live syscalls.

### The directory-read seam

`DirectorySource::list(components)` returns the children of an absolute path
(root-first components; the empty slice is `/`). On a running system the seam
is a capability-checked VFS directory read, so the §5.3 permission decision and
the §16 path policy live in the VFS, not in the app. The browser shows exactly
the entries the source returns — it never fabricates a `/proc`/`/sys`-style
synthetic entry (`AGENTS.md` §16.1). Each entry is an `Entry` carrying a name,
an `EntryKind`, and the display metadata a file manager needs (see below).

The answer is a `Listing`, and it has two normal forms. A source that reads the
directory on the calling thread answers `Listing::Ready` and is the simple case.
One that reads it *elsewhere* — every interactive surface in the tree, whose
loop must not stall on a directory a slow disk is still walking — answers
`Listing::Pending`, and the embedder asks again when its own wake says the
answer has landed. Both the desktop session (its icon column and its trusted
picker) and the file manager's own browser read that way, through the shared
`ListingDesk` policy. A
refusal is the `Err` half and is a third thing entirely: pending is never an
error, and an error is never retried by waiting. Nothing in the engine polls or
sleeps; the party that owns the wake decides when to ask again.

A reload — the browser's own refresh, and the re-read after a rename, a new
folder, a delete or a paste — asks `DirectorySource::refresh` rather than `list`: it is asked
because the directory may just have changed, so it is answered only by a read
that begins after it, never by one already under way. A source that reads on
the calling thread is fresh by construction and answers exactly as `list` does.
A reload keeps the focus, the selection and each folder's occupancy cue on the
entries they named.

Between reads, every listing follows its folder through a
[directory watch](../filesystem/watch.md), armed on the descriptor the listing
is read through. A change any program makes arrives as the changed entries
alone, merged in place by `Browser::apply_changes` and repainted only where a
row moved (`render::listing_damage`); a rescan the watch asks for is a reload,
and a folder gone from its path is read again or, failing that, left for the
nearest ancestor that can still be read (`Browser::climb`). Where the app is
granted no reader, it lists and drains on its event loop instead, so a window
still follows its folder.

While a navigation is pending the browser has moved **nothing** — not the
location, not the entries, not either history. `Browser::resume` asks the source
again and commits the move (with exactly the history change the original gesture
owed) only once the listing is there, so the transactional, fail-closed guarantee
a synchronous listing had is unchanged: a refusal leaves the view precisely where
it was. `Browser::is_listing` is what the shared renderer draws its cue from.

### A slow device holds up only its own work

Everything the file manager reads or writes off its loop runs on the lane of
the volume it touches (`tairix_browse::lanes::Lane`), routed by the binding covering its place
in the namespace's view list (`lanes::Routes`, through the
`tairix_procinfo::covering` rule `mount` and `df` resolve a path by). The view
list is read with the places rail and again whenever the kernel says the mount
table moved, so routing touches no device. Work on no place a listing named —
the System Information and discovery services, the program stores, the system's
own artwork — has a lane of its own, and a place no published volume answers
for, such as the `/Storage` catalog, another. The policy, its reader loop
included (`lanes::serve`), is `lib/browse`'s, the one the desktop session's
readers run too.

One reader serves a lane at a time, so a volume's work keeps the order
`deferred::READ_ORDER` states and an eject waits for the read under way on its
own volume alone, the follows of the bundles shown there ended first
(`BundleFollows::release_within`). Whenever every reader is busy a spare is
started, so work for a free volume is taken at once however long another is
held up, and a reader finding two already waiting leaves (`lanes::Crew`), so
work arriving now and then is taken by a waiting reader rather than costing a
thread. A reader that
finishes takes its own lane's next job of each kind first, waking no other for
it, but a kind the order puts first on another volume before it
(`deferred::first_in_order`), and a reader moving on wakes another for what its
last lane still holds. A listing of a local folder therefore never waits behind
a hung read of a dying stick, not even in the window whose read it is: the
listing desk keeps a window's reads under way by what each was taken for, and
a window asking again each turn for a read queued or under way wakes no reader:
only a read the desk newly records, on a lane no reader holds, does
(`ListingDesk::recorded`). Each
shared desk hands a reader only its lane's share (`next_job_where`,
`next_drain_where`, `next_batch_by`); the artwork desk keeps the decodes waiting
apart by lane, each routed once, and owes the loop a wake once the delivering
volume's share drains, whatever another's still holds. A spare the kernel
refuses is said once and tried again once a busy reader rests, never on every
take, and the work waits for a busy reader: slower, never wrong.

As many artwork decodes run at once as fit in what one document decoder may
map, and one where none fits (`lanes::Decodes`, `WorkerMemory::pooled`), each
decoder held to one document and a thumbnail's decode on any machine, so
however many volumes the windows show, a pool of more than one leaves the
machine what one document decoder would; below 512 MiB of RAM the one decoder
may map more. A decode finding none free stays queued: that delays
decoration, never a listing. While the pressure band is not normal, a reader
with nothing to do ends every idle decoder (`lanes::Crew::adopt_band`), so a
decoder outlives only the run of work it was made for.

### Entries, kinds, and the shared sort

An `Entry` carries its name, its `EntryKind`, its apparent `size`, its
last-modification `Time64`, its node identity and its content generation — all
mapped straight from the one `fs_readdir` stream the source already produced
(each `tairix_abi::fs::DirEntry` reports them, alongside the name count a
hard-link-aware walk such as `du` keys on), so the browser never opens and
`fs_stat`s every child to fill a listing (`AGENTS.md` §2.16). `Entry::stamp`
gathers the version of the file the listing named — length, time, identity and
generation — as the `DocumentStamp` a thumbnail's open must report before a
byte of it is drawn, and a new version of a file is a changed listing. `EntryKind`
refines the VFS's file/directory/link split with the one distinction a
manager must make structurally: a `<Name>.app` directory is a `Bundle` — a
sealed unit the user launches, not a folder to descend into
(`AGENTS.md` §16.5). The engine only *models* the distinction
(`Entry::is_bundle`, and `is_directory` is `false` for a bundle so
`open_index` refuses to descend); deciding what a bundle activation *does*
is the launching layer's job.

A **symbolic link** is two facts about one entry, and a file manager needs
both: it must *show* the link and *act* on the target. So
`EntryKind::Link(LinkTarget)` carries the resolution beside the link rather
than being flattened into it, and `Entry::target()` carries the spelling the
link stores (verbatim — possibly relative, possibly naming nothing), which
the properties sheet shows and a launch resolves. Three readings follow, and
they are deliberately different questions:

- `is_directory()` / `is_bundle()` follow the **target**, so a shortcut to a
  folder is descended and a shortcut to an application launches.
- `is_directory_backed()` is `false` for *every* link however it resolves —
  the **structural** reading a management verb takes. A link is a leaf on
  disk: removing one unlinks the link (never `UnlinkFlags::DIRECTORY`), and
  recursing into one would walk a tree the name only points at.
- `resolved()` is the **content** reading a sort key, an icon, or an
  application association takes; a link that names nothing resolves to
  `None` rather than to a guessed kind.

Bundle-ness is decided from the **target's** leaf name, not the link's: a
desktop shortcut is named for the application (`Editor`) while its target is
the bundle (`/System/Applications/Editor.app`), so classifying on the link's own name would
show a shortcut to an application as a plain folder. A `fs_readdir` stream
reports only *that* a child is a link, so the resolution comes from the
injected `EntryReader` (`readlink` plus one resolving `fs_stat`, paid only for
the link entries; the shipped `RtLinkReader` and `RtEntryReader` describe links
by the one implementation every surface shares). A link the reader cannot describe classifies as
`LinkTarget::Dangling` — the honest answer, never a silent downgrade to a
plain file. Activation descends or opens *through* the link, but launches a
bundle by its **resolved** path, because the spawn gate parses an entry point
as `…/<Name>.app/Run` and a link named after the program is not that shape.

`SortMode` (a `SortKey` — name, type, size or modified, and a drive's free
space, filesystem and health — a `SortDirection`, and where `Folders` stand)
is the one listing order the file manager, the trusted picker and the desktop
share (`AGENTS.md` §2.2): directories first, unless the mode puts them among the
files, then the chosen key, names compared as they are shown, with a
case-insensitive tiebreak — the name shown, then the name held — so the
result never depends on the source's incidental order. `sort_entries` over an
`Order` (the mode, and the endings names are shown without) is the pure
definition a watch's merge shares; the `Browser` applies it to every listing,
and `set_sort_mode` and a change of the endings re-order in place, keeping the
selection on the same entry. The default is
name-ascending with folders first — a general-purpose directory order. The
window menu's Display ▸ offers every key a listing's columns show, both
directions and whether folders come first, beside the three views.

### The production source (`vfs`)

`VfsDirectorySource` is the shipping `DirectorySource` (`plans/APPWIN.md`
AW1). It composes three pieces, each host-proven:

- `spell_absolute_path` — the app's one path spelling, shared by the
  browser's displayed path, the tests' tree keys, and the VFS fetch, so the
  three can never disagree (`AGENTS.md` §2.2).
- `absolute_path` — validation before spelling: a component that is empty,
  `.`, `..`, or carries `/`/NUL is refused (`OutOfRange`) *before* any
  syscall, and the spelled path is bounded by the kernel's `FS_PATH_MAX`
  (`LengthOutOfRange`) — validate every input, fail closed (`AGENTS.md`
  §5.4).
- `entries_from_dir_stream` — the packed `fs_readdir` stream mapped onto
  `Entry` values through the shared `tairix_abi::fs::DirEntries` walker (the
  same walker `ls` lists through); one malformed record or non-UTF-8 name
  refuses the whole listing, never a partial one. What a listing needs beyond
  the stream it reads through one `EntryReader`: a link's target and, for a
  file its name does not type, its recorded filetype. The production
  `RtEntryReader` asks the listed directory's volume once whether it keeps
  attributes at all, then reads each such file's `acorn.filetype` through a
  resolve-only handle under the app's own identity, so a file whose
  attributes it may not read simply has none; `recorded_filetype_of` is the
  same read through a descriptor, for a program handed a document. A store
  walk reads links alone (`RtLinkReader`), and the Trash's emptying neither
  (`ListingOnly`).

The directory fetch itself is injected (`fetch(path) -> stream`): the
shipping program passes `tairix_rt::read_dir_all` — the kernel-authorised
`fs_open` and batched `fs_readdir` listing under the app's own attested
identity — while tests pass an in-memory tree of encoded streams and
drive a `Browser` over it end to end. The engine adds no authority and makes
no permission decision of its own.

### The navigation model

`Browser` holds the `Location` it shows — a directory's path and entries, or
the network's items (below) — plus a selection cursor. `folder()` is the
directory's components, or `None` at the network, which has no path:

- `open_root` opens at `/` and lists it; `open_at(source, components)` opens
  *at* a given directory (root-first `components`, empty being `/`, so
  `open_root` is exactly `open_at(source, [])`). The window title carries that
  path and `go_up` climbs from there, with a fresh (empty) history — the one
  way a consumer starts somewhere other than `/` without a second navigation
  model. The desktop session's trusted picker opens at the user's
  `Home` folder this way (below).
- `open_index` / `open_selected` descend into a directory entry; `go_up`
  climbs to the parent and returns `Ok(false)` at the root and at the network
  (no parent is not an error); `can_go_up` says whether there is one.
- `refresh` re-reads the current directory, clamping the selection into the
  new listing.
- `select`, `select_next`, and `select_previous` move the selection, clamping
  at both ends.

`Browser` also keeps a bounded **navigation history**, which the toolbar's
Back / Forward tools drive:

- `go_back` / `go_forward` walk a back / forward stack; `can_go_back` /
  `can_go_forward` report whether each move is available, which is exactly
  the enable state of the Back / Forward toolbar controls. Any fresh
  navigation (descend, climb, or a jump to a location) records the directory
  it left on the back stack and clears the forward branch, as a web
  browser's forward history is discarded on a new turn.

The history is a bounded ring: once it reaches its cap it drops the
*oldest* location rather than growing without bound. It is a UX
convenience, not a hardware-scaled resource, so the bound is a deliberate
defensive cap (§24), and reaching it never fails a navigation — it simply
forgets the least-recent step.

Every directory-listing move is **transactional and fails closed**
(`AGENTS.md` §5.4): the target is listed *before* any state changes, so a
refused or failing read leaves the browser on the directory it was already
showing — a `go_back` / `go_forward` / location jump to a directory that
has become unreadable leaves the browser *and its history* exactly as they
were. The fail-closed outcomes are the `BrowseError` variants: `Source`
(the wrapped boundary `Errno`, e.g. `PermissionDenied`), `NoSuchEntry`,
`NotADirectory`, `OutOfMemory`, and `Unreachable` (a network endpoint no
address is known for).

### The network location

The network is a location with no path (`plans/ZEROCONF.md` Z9, §6.1): a
`Browser` reaches it through `navigate_to_network` or `open_network`, and
its history holds it like any folder, so Back and Forward cross between the
two. What it lists are `NetworkItem`s built once per catalogue answer by
`network::items` from the `lib/discovery` storage catalogue (Z8): each
endpoint, then a row counting what one source offered past its quota, then
a row saying the catalogue is short of what the segment offers. Every name
a peer chose is shown through `tairix_util::utf8::shown`; an endpoint whose
name `mixes_scripts` draws `IconKind::AlertWarning` in place of its own
picture and says so in the type column; one with no known address reads
disabled. Its picture comes from what found it — a computer, or a server
its file service names — never from anything the peer supplied, so a
stranger cannot draw itself as one of the user's drives.

A navigation to the network waits, as a folder's waits on its listing, for
the embedder's next catalogue answer (`show_network`), which commits it;
`stop_network` refuses it in place when the catalogue cannot be read, and
empties a network already shown, which then says it stopped. While it is
shown, a later answer replaces the items with the selection kept on what it
named (`NetworkItem`'s identity: an advertised endpoint is its instance at
its host, a computer nothing advertised is the one at its address), and
`listing_damage` repaints only the slots it altered. `wants_network` is
what the embedder browses for: while any browser shows the network or is
on its way there, and only then; `awaits_network` is whether an answer is
waited on, which a network shown while a folder is on its way is not.

Nothing that names a node reaches the network: `plan_delete`, `clipboard`,
`listed_selection` and `chosen_entry` find nothing there,
`prepare_entry` is refused, no item takes a drop, and the New Folder tool is
disabled (`ManagerToolModel::for_browser`). The list shows Name, Address,
Workgroup and Type, ordered by `SortKey::Name`, `Address`, `Workgroup` and
`Kind`, and the right-click menu is `network_context_menu`: Display ▸ and
Open, numbered as the folder menu is so one decoder reads both.

### The frame model — the toolbar

The drawn window chrome — the `lib/controls` toolbar
(`plans/NEW-FILEMANAGER.md` FM4b) — is painted from a pure
`chrome` model, host-proven ahead of the widgets it drives, exactly as the
`Activation` and `open_with` decisions are:

- `ToolbarModel::for_browser(browser)` snapshots which `ToolbarCommand` is
  currently actionable. **Back / Forward / Up** reflect the navigation
  history and depth (`can_go_back` / `can_go_forward` / `can_go_up`);
  **Refresh**, the **view toggle**, and **Sort** are always available.
  `is_enabled(command)` gives the drawn button its enabled state — an
  unavailable tool renders *disabled*, never hidden, so the toolbar's shape
  stays stable — and `view_mode()` / `sort_mode()` give the view toggle and
  sort control their current (pressed) state. `TOOLBAR_COMMANDS` is the one
  left-to-right command order the chrome iterates.
- `ContextMenuModel::for_browser(browser, has_clipboard)` snapshots which
  `ContextCommand` the right-click menu offers is actionable. **Open**,
  **Open as Folder**, **Open With…**, **Mount Read-Only**, **Eject**,
  **Get Info…**, **Rename**, **Cut**, **Copy** and **Delete** act on the
  selection
  (`ContextCommand::acts_on_selection`), so they need one;
  the single-entry verbs need exactly one. **Open as Folder** is offered only
  for an application that is also a folder — a bundle, or a RISC OS
  application — and browses it as the folder it is. **Open With…** is offered only for a
  regular file — a directory descends and a bundle launches itself, so neither
  has an application to choose. **Mount Read-Only** is offered for a disk
  image, and **Eject** for a volume the user attached (a disk image's or a
  share's), each disabled with its reason otherwise. **Select All**, **Clear Selection** and
  **Paste** act on the folder. Paste needs only a held clipboard, not a
  selection; because the clipboard lives in the app rather than the browser
  (`Browser::clipboard` *captures* a fresh one from the selection), whether a
  paste is possible is the app's own state, threaded in as `has_clipboard`.
  `is_enabled(command)` gives each declared row its enabled state (an
  inapplicable command renders *disabled*, never hidden), and
  `CONTEXT_COMMANDS` is the one order the rows are declared in: the
  selection's plate top to bottom, then the root plate's.

The model decides *what is offered*; it performs
no navigation or I/O itself, so composing it grants nothing (the read-only
picker builds the same model). Only commands the file manager can actually
carry out today are modelled, so none is speculative surface (`AGENTS.md`
§2.4): **Open With…** joined the set with its FM6b chooser verb (below), and
**Delete** joined it with FM9-c's confirm-and-remove verb (its `begin_delete`
action, below). **Display ▸** and **New ▸** are submenus rather than commands.
New ▸ always opens, onto **Folder** and then one row per document type an
installed application writes and declares by name whose empty file is already
a complete document (`blank_documents`; today *Text Document*). The read-only
picker opens no write menu.

**The context menu is the desktop's, and the file manager draws no menu
pixel.** A secondary-button (right-click) press selects the item under the
pointer — or clears the selection on empty space — and asks the desktop's one
menu service to bring a chain up ([menus](./menus.md)). `chrome::context_menu`
declares the root plate as *Display ▸*, then the selection's own submenu and
*New ▸*, then *Select All* and *Clear Selection*, then *Paste*. *Cut*, *Copy*,
*Select All*, *Clear Selection* and Display's views and orders may be chosen
with the menu kept up ([menus](./menus.md#choosing-with-the-menu-kept-up)),
the menu restated over the same candidates and documents it opened with. The selection's
submenu holds the verbs that act on it and is labelled with what it acts on:
the one chosen item's kind and name — `File ‘notes.txt’`, `Folder ‘Docs’` —
the name spelled as a reader is shown it (`vfs::push_shown_name`: shown as
`tairix_util::utf8::shown` shows a name, and cut in the middle with its
extension kept when too long for the label), or `Selection` for several items. With nothing selected that
submenu is declared disabled with its reason and holds no row. Every command
row carries its `label()` and keyboard `shortcut()`, and the `Run` binary sends
the menu as a `WindowRequest::OpenMenu`
anchored at the window-local point the press was reported at — the only space
the application can speak truthfully, since it is never told where its window
sits. The desktop titles the plate (the application's own name), places it,
draws it, holds the grab, traverses it by keyboard, and dismisses it.

A command the model reports inapplicable is declared **disabled with its
reason** rather than left out, so the menu's shape does not move with the
selection and a row says *why* it cannot be chosen — `ContextMenuModel::reason`
is the one rule, and `is_enabled` is derived from it, so a row can never grey
out with nothing to say. The desktop shows that reason as a tooltip when the
pointer rests on the row; it is never drawn beside the label, which is what
made this plate as wide as "only a file opens with an application". Removal declares the destructive emphasis. A row's id
is its command's position in `CONTEXT_COMMANDS`, so `context_choice_from_item`
reads a chosen row back through the exact inverse of numbering it. A name the
Rename row's quick-entry field cannot hold leaves the row opening the in-place
editor instead, so a hostile name never takes the whole menu away.

The answer is exactly one `WindowEvent::MenuClosed` naming the open id the
window minted, so an answer to a gesture already settled cannot run a stale
command, and a row chosen with the menu kept up is a `WindowEvent::MenuChosen`
carried out the same way; the `Run` binary routes the chosen command through
`dispatch_context_command` to the **exact same** app verbs the toolbar and
keyboard already drive — Open (`activate`), Open With… (the chooser below),
Get Info…, Rename, Cut, Copy, Paste, and Delete (the same alert-confirmed
`begin_delete` the `Delete` key opens, below) — so the menu can never diverge
from them (`AGENTS.md` §2.2) and adds no authority (every verb is the user's own
§5.3-checked action). A refused open is an answer: it is stated on `stderr` and
the window carries on with no menu, never drawing one of its own.

**Display ▸** sets how the window lays its items out: *Large icons*, the
opening display; *Small icons*, a row-sized picture with one line of name
beside it, many to a row as the RISC OS Filer's small icons are; or *List*, one
row an item under a column header. The display in force is the group's marked
choice, disabled with its reason. A list's columns are the name with its
picture, the size, the modification to the minute and the content type's name;
a drive's row states its free space, its filesystem and its health in those
columns instead, and a listing of drives alone titles them so. A press on a
title orders the listing by that column, a second reverses it
(`SortMode::pressed`); the toolbar's view tool steps through the three
displays.

**Two of those rows carry a child as well as a command**, which is what a
chevron on them means (`plans/NEW-MENUS.md` M6). **Rename** opens the in-place
editor when clicked, and arriving on it opens a desktop-drawn quick-entry field
pre-filled with the current name: type, press `Enter`, and the name is
committed exactly as `F2` commits it — prepared by `Browser::prepare_rename`
and carried out by the same permission-checked `fs_rename` under the user's
own identity, off the event loop.
The two answers are distinct ids, so neither can be read as the other, and the
typed text is pulled from the desktop rather than delivered, because an event
frame is far narrower than a name. **Open With…** opens the chooser when
clicked and a submenu of the applications that claim the file when arrived on
(below). Both children are offered only where the row itself can act, so a
field can never commit a rename the model says cannot happen.

**A desktop shortcut, not a taskbar pin, is how an application gets a second
place to launch from.** Taskbar pinning was removed from the design
(`plans/NEW-TASKBAR.md`), so the file manager offers no pin command and the
window channel carries no pin or drag-offer request. The program library's own
row menu creates a desktop shortcut instead — a symbolic link to the bundle,
resolved by the desktop session under its own authority
(`plans/SYMLINKS.md` S5).

The **toolbar is now drawn and clickable**. `render` paints the
`TOOLBAR_COMMANDS` as a `lib/controls` `Toolbar` of themed `IconButton`s in
the top strip, each glyph from `ToolbarCommand::icon()` and each rendered
enabled or disabled from the `ToolbarModel` (a disabled tool reads muted, not
hidden). A primary-button press resolves through `render::toolbar_command_at` —
which mirrors the drawn toolbar's own layout across the whole window and returns
**only an enabled command** (a click on a disabled tool or a group gutter
resolves to nothing, failing closed) — and runs through the one shared
`apply_command(browser, command)`. `apply_command` is a **read-only** dispatch
(history / climb / refresh / view toggle / sort cycle), so the picker drives the
same toolbar; Back/Forward/Up/Refresh are the browser's transactional, fail-closed
navigation, and the view toggle and sort each step to the next mode
(`ViewMode::toggled`, `SortMode::next` — a fixed six-mode cycle). The
keyboard drives the same dispatch through accelerators: **Alt+←/→** (Back /
Forward), **Alt+↑** (Up), and **F5** (Refresh), so a shortcut and a toolbar
click can never diverge (`AGENTS.md` §2.2). The view toggle and sort are
toolbar (pointer) commands; a conventional single-key accelerator for them
awaits the later toolbar keyboard-focus pass.

**The manager-only write tools.** The read-only picker composes the
exact same toolbar (`render`, `apply_command`), so a *write* action can never
live in the shared `ToolbarCommand` / `apply_command` surface — that would hand
the picker write authority. The manager tools are therefore a distinct
`chrome::ManagerTool` vocabulary (`MANAGER_TOOLS`, `ManagerTool::icon()`) —
New Folder, the **Go to Trash** location, and **Empty Trash**
(`plans/NEW-FILEMANAGER.md` FM11b) — that
**only a write-capable consumer hands to `render`**: the file manager passes
`MANAGER_TOOLS` (with a `chrome::ManagerToolModel` enable snapshot), the picker
passes an empty slice and `ManagerToolModel::none()`, so the picker cannot draw
or resolve a write tool (the separation is by type, not a runtime flag).
`render` draws the write tools in their own toolbar group after the read-only
commands — each muted (never hidden) when the model reports it inactive, so
Empty Trash reads disabled outside a non-empty Trash — and
`render::manager_tool_at` is their mirror hit-test, resolving **only an enabled
tool** (a read-only command's position is unchanged whether or not write tools
follow). The `files.app` `Run`
binary routes a click on the tool — and the **Ctrl+Shift+N** keyboard
equivalent — to a new folder: `NewEntry::suggest_name` names a
non-clashing placeholder, `Browser::prepare_entry` spells it, and the reader
thread makes it with `fs_mkdir` under the user's own identity (**no new
capability** — the per-inode owner/mode/ACL model gates it); once it has, the
inline rename opens on the new folder so the user names it at once. A refused
create states its reason in the window and leaves the listing put — an answer,
not a crash (`AGENTS.md` §2.24, §5.4). **Empty Trash** asks the reader to read
what the Trash holds now, so the confirmation names exactly what a confirmed
empty removes, never a listing on show that lags behind the Trash; it opens
only if the window still shows the Trash with nothing else open over it.
The Trash's own window offers **Empty Trash** on its background menu as
well (`ContextCommand::EmptyTrash`, declared only where
`ContextMenuModel::showing_trash` says the window shows the user's Trash, and
greyed with its reason in an empty one), and the app spells the Trash once —
`Library/Trash` in the home `HOME` names, or why a session with no home has
none (`trash_location`) — wherever it reaches it.

### Activating an entry

Opening an entry — a double-click, or `Enter` on the selection — is one
dispatch-by-kind decision, `Browser::activate_selected` / `activate_index`,
returning an `Activation` (`plans/NEW-FILEMANAGER.md` FM6). It lives in the
engine, not the app, so the file manager and the trusted picker act
identically (`AGENTS.md` §2.2). It is exhaustive over the entry kinds, a link
activated as what it names:

- a **directory** is *descended into* by the engine itself (its own
  transactional, fail-closed navigation) and returns `Descended` — there is
  nothing for the caller to launch;
- an **application bundle** (`<Name>.app`) returns `LaunchBundle { path }`,
  naming the bundle for the caller to launch through the ordinary signed
  app-load gate;
- a **RISC OS application** (`!Name`, anywhere but the catalog of attached
  volumes, whose entries are volumes whatever their titles) returns
  `LaunchRiscOsApplication { path }`: the caller checks off its loop that it
  holds `!Run`, found as HostFS finds a name — its own spelling, else the one
  name RISC OS reads as it, ignoring case and a `,xxx` filetype suffix, among
  at most `acorn::LISTING_MOST` of the folder's entries
  (`document::open_application`) — hands the folder to the bundle that runs RISC
  OS applications as a subtree, read-write where the user may write it
  (`HandOverTarget::Application`, recorded under `APPLICATION_HANDED`), and
  shows as the folder it is one holding none, or any while no installed bundle
  runs RISC OS applications;
- a **regular file** returns `OpenFile { path }`, naming the file for the
  caller to open in the associated viewer — unless it **holds a volume**
  (`MediaType::holds_a_volume`): a disk image (`.iso`, `.adf`, `.img`, …), an
  archive the system serves as one (`.zip`, `.tar`, `.rar`, …), or an Acorn
  DFS disc image (`.ssd`, `.dsd`), which returns `MountImage { path }` for
  the caller to mount on its mount worker and show
  ([disk images](../filesystem/images.md), [archives](../filesystem/archive.md)),
  whatever application claims the type;
- at the network, an **endpoint** that can be reached returns
  `MountEndpoint`, naming it as it was displayed for the caller to mount
  (`plans/ZEROCONF.md` §6.3); one with no known address is `Unreachable`,
  and a row standing for what is not listed names nothing.

A bundle, like a RISC OS application, is both a program and a directory, so
activating one is genuinely ambiguous and the caller passes a `BundleIntent`
saying which the *gesture*
meant: `Launch` runs it, `Browse` descends into it and returns `Descended`
like any other directory (through the link, when the entry is one). The
caller names the intent, never the kind — dispatch-by-kind stays in the
engine.

The target's absolute path is spelled through the one shared `absolute_path`,
so a launch or open can never name a different node than the browser shows;
a name that cannot be spelled as a valid, bounded absolute path fails closed
as `BrowseError::Source`, exactly as descending into it already does. The
engine holds **no** launch or open authority of its own: it decides *what* the
target is and *what should happen*, never performing the spawn or the
`fs_open` — those stay in the app's own capability-checked tail under the
launching user's identity (so the read-only picker composes the same
`Browser` and simply never launches).

The `files.app` `Run` binary acts on this decision when the user presses
`Enter`, **double-clicks an item**, and chooses **Open** from the right-click
menu — all three route through the one shared `activate`, so a pointer
double-click can never open something a keyboard `Enter` would not
(`AGENTS.md` §2.2). Three gestures and one menu row reach it, and which one a
press is comes from the app's own pure, host-tested `gesture` module:

| gesture | what it does |
|---|---|
| double-click / `Enter` | activate: descend, run a bundle, or open a file; a double-click leaves what it handed elsewhere deselected once that went ahead |
| shift-double-click / `Shift+Enter` | list a bundle's contents instead of running it |
| right-click | ask the desktop for the context menu on the item |

There is no right-*double*-click. The menu the first press opens is the
desktop's chain and holds the seat's grab, so the second press is consumed there
and never reaches the application — which is a property of the design, not a
gap: an application never sees a press inside chrome it does not own
(`plans/NEW-MENUS.md` D20).

The pairing is the shared, pure `click::DoubleClickTracker`
(`plans/NEW-FILEMANAGER.md` FM12), keyed on the **button** as well as the item:
a press selects the item under the pointer, and a second press *of the same
button* on that *same* item within the desktop's double-click interval (the one
the session publishes in `DesktopInfo::double_click`, timed by when the device
reported each press, the `at_ns` every `WindowEvent::Pointer` carries)
completes the gesture. Two single clicks the window was slow to read are
therefore never one double-click, and a rename armed by a click waits its
interval from that click's release on the same clock. One
press of each button is therefore two gestures begun, never one completed. The
tracker is reset whenever a press lands on chrome (a toolbar tool) rather than
an item, and by a right-click, so neither a click *through* the chrome and back
nor a click either side of a menu is mistaken for a double-click; a
non-monotonic clock reading fails closed to a single click.

The modifier a shift-double-click carries reaches the app on the pointer event
itself (`WindowEvent::Pointer`'s `modifiers`, stamped by the seat): a modifier
key reaches no surface as a key, so an app could not otherwise know one is
held. `Shift+Enter` is the same intent from the keyboard, resolved through the
one `gesture::bundle_intent` spelling so the two cannot diverge. A
double-click whose activation hands the item elsewhere — a document to its
application, an application started or reached, a disk image mounted —
carries a `handoff::Handoff` (its window, and the entry as listed) with the
open; the success that comes back deselects the item
(`Browser::deselect_handed`) while it is still, by path and node, the one
chosen and nothing holds the listing, repainting only its mark. A refusal,
descending, browsing a bundle, `Enter`, `Shift+Enter` and the menu's Open
leave the selection alone. The pair's first press may have selected more
than the item, so the repaint covers the marks that changed since before the
second press, whatever the pair did.

On any activation, a refusal — a link that names nothing, a folder that cannot
be listed — is stated in an alert over the window, the listing as it was;
nothing being chosen is no refusal. A `Descended` reveals the selection and
repaints, and a
`LaunchBundle { path }` **launches the bundle** — its own `Launcher` spawns the
bundle's own `Run` (`<path>/Run`) through the ordinary signed app-load gate
(`CAP_PROC_SPAWN`, added to the manifest in the stage that first uses it),
under the launching user's identity and with no ambient authority. The launch
is **asynchronous and non-blocking** (`plans/FIX-DESKTOP.md`): `spawn` admits
the child and returns its PID before the image loads, so the event loop never
freezes behind a load; a synchronous refusal is stated fail-loud on `stderr` at
once, and a load refusal that only shows once the image is read surfaces later
as the child's reserved `LOAD_*` exit status, named by the reap (the shared
`load_failure_reason` wording). The manager **reaps** every launched child on a
new any-child wait-set member, drained in the event source's park branch the
instant it fires, so a launched app is never left a zombie and the wake never
degrades into a busy-poll (`AGENTS.md` §2.23). An `OpenFile { path }`
decision **opens the file in its associated viewer** — the inherited-document
hand-off, the TAIRiX spelling of `viewer < file`: the manager resolves the
associated application from the installed bundles' declared file-type
associations (the reader's warm scan + `applications_for`, keyed off the file's
leaf name — never a hard-coded viewer path; a document opened before the first
scan has landed waits for it). The scan walks the program stores, the system's
and then the account's own under `HOME`, through the desktop's own rule for
which bundles open documents (`tairix_browse::association_of`), so the manager
and the desktop offer one table in one precedence. A document no application
claims is recorded under `DOCUMENT_UNCLAIMED` with the type it was taken for,
and one handed over under `DOCUMENT_HANDED` with the bundle and whether it may
write — never the document's name; a RISC OS application folder, delegated
with all it holds, is recorded under `APPLICATION_HANDED` the same way. The manager opens the file **in its own table** on its
reader serving its volume, so a slow disk never stalls the window — read-only, or
read-write for an application whose signed manifest claims to edit its
documents — and spawns that bundle's `Run` with the descriptor wired
onto the child's `STDIN` slot (`FdWire::Handle`) plus the reserved
`DOCUMENT_ROLE_ARG` (or `DOCUMENT_WRITABLE_ROLE_ARG`) token and the leaf name
for the window title. The kernel clones the open description into the child
owner-checked and **confers** it — the child's
descriptor carries the manager's captured identity, exactly as a `fd_grant`
delegation carries its grantor's — so the viewer reads its document with **no
filesystem capability of its own** (least privilege) and there is no
post-spawn channel or ordering race; the manager closes its own descriptor
immediately and reaps the child on the same any-child member as a launched
bundle. Launching is asynchronous and fail-loud: a file no installed
application claims leaves the listing unchanged and states the refusal on
`stderr`, never a fabricated open (`AGENTS.md` §2.24). The viewer detects
`DOCUMENT_ROLE_ARG` at start-up and displays the handed-over document instead
of prompting the session's trusted picker (its standalone launch is
unchanged).

**Items are dragged between windows, onto the desktop, and onto an
application's icon-bar slot** (`plans/FILES-INTERACTION.md` FI9). A primary
press on a selected entry arms a drag of the whole selection, and travelling
past `DRAG_SLOP` logical pixels hands it to the desktop
(`WindowClient::begin_drag`, naming the entry pressed, the count, and whether
it is one openable file); a drag the desktop will not carry stays the press it
was. The entry pressed leads, then the rest of the selection in listing order
(`gesture::drag_order`), and each of the first four is described as a drag
carries it (`media::drag_picture`) — its class picture and, for an
application, a command or a RISC OS application, its own picture by its path
and listed version (a shortcut's by the path it resolves to), a thumbnail or a
folder's fan crossing as its class — and where that picture stood from the
press (`render::entry_target`), with the ending the window hides of the lead,
so the desktop shows one item as its tile and several as a stack gathering
from where they stood, each by its own picture where it carries one.

- **Every folder drop is the manager's to decide.** Each report of where the
  drag is (`DragOver`) resolves the folder there — a folder under the point
  (`render::drop_folder_at`), the window's own folder elsewhere on its listing,
  or the desktop folder the session names — and answers with the one drop
  policy (`drop_operation`): copy, or move with `Shift` — or, for volumes
  dragged from `/Storage` alone, a link: one shortcut per volume to its
  identity (`id::<identity>/`), made through the one-shot writer and refused as
  *Shortcut not made* — refusing a drop back into the items' own folder or a
  folder into itself. The folder under the
  pointer is lit (`Browser::set_drop_mark`, drawn as the shared drop-target
  look) while the answer accepts it.
- **The drop runs as a paste.** Dropped on one of its windows, the manager
  pastes into the folder at the point, in that window; dropped on the desktop,
  into the desktop folder, in the window the drag began in — through the same
  cancellable transfer Paste uses on the operations workers, after asking the
  policy again. A drop that cannot begin — the folder no longer takes it, the
  window is running an operation or still making a change — is stated in the
  window, as a refused paste is.
- **One file dropped on an application** is opened for it through the very
  `launch_viewer` path "Open With" uses, so the application receives the same
  authority whichever gesture chose it.
- **One file placed in another application's window** (`DropSite::Placed`) is
  opened read-only on the reader (`OpenFor::Placed`) and handed over with
  `PlaceDropped`, a delegation minted to the session that it relays on
  read-only; a refusal is stated in a notice of the manager's own.

**Icons dragged off the desktop are dropped as the manager's own items are**
(`plans/FILES-INTERACTION.md` FI43). Offered them over a window
(`ItemsOffered`), the manager reads them from the session once while the offer
stands over that window, a page a round trip, each with the node the desktop
listed — a drive by its volume's place in the storage catalog — and answers by
the one drop policy over the folder at the point, lighting its tile: copy,
move with `Shift`, or for volumes alone a shortcut to each
(`volume::catalog_shortcuts`). Dropped (`ItemsOfferEnded`), it runs the paste
the pointer showed in the window dropped on, a name since bound to another
node refused as changed; items it could not read, or a point nothing takes,
are refused in the window.

**A document being saved is taken into a folder** (`plans/SAVE-DIALOG.md`
SD5). The save panel's picture dragged over a window is offered to it
(`SaveOffered`): the manager answers through the same `drop_folder_at` the
item drags use, lighting the folder tile under the pointer, and declines the
network view, the root view and the storage catalog
(`tairix_browse::vfs::stores_files`). Dropped, the folder is opened on the
reader serving its volume (`ReadKind::Save`), its location minted to the
desktop (`fd_grant_location`) and handed over with `SaveInto`; the desktop
saves there itself, so no authority crosses, and a folder that will not open
declines.

**"Open With…" is two things, and the row is both.** Arriving on it opens a
**submenu** of the applications that claim the file — the highest-ranked few
(`OPEN_WITH_QUICK_MAX`), each drawing its own application icon, so the common
case is one gesture inside the menu with the right picture to aim at. Clicking
the row itself opens the **chooser**, which is the complete list.

The split is forced by what a plate is. A plate does not scroll, and the
candidate set is as long as the applications a user has installed, so no plate
can promise to hold all of it — the quick list is deliberately the top of the
ranked order and the chooser remains the whole of it. And the desktop's menu
model crosses the wire *complete* — every row of every plate in the one open —
so the candidates must exist before the menu does. The file manager therefore
keeps its bundle scan **warm** on the worker it already uses: a
right-click reads the answer that has already landed and performs no I/O at
all, and asks again so the next gesture is current. Before the first scan lands
the row simply carries no chevron and its click opens the chooser
(`plans/NEW-MENUS.md` §6, decision 2).

Choosing **Open With…** resolves the file's absolute path (the one shared
`chosen_target_path` spelling), enumerates the full `applications_for`
candidate list over that scan, and — when at least one application claims
the type — opens an `OpenWithChooser` in **its own popup window** above the
manager's, sized to the candidates it actually holds (never a fixed eight rows'
worth of empty plate).

The popup opens with the same `render::Identity` band the Info window
does, naming and picturing the file being opened — so the question the chooser
is asking is on the surface rather than in a title. Below it sits one `ListRow`
per candidate in ranked order, each drawing **that application's own icon**
through the shared artwork cache (the chooser previously resolved through
`NoArtwork`, so every candidate wore the same generic bundle glyph and the user
chose between names). The candidate a plain *Open* would have used carries a
trailing **Default** mark, because the chooser exists to override exactly that
choice. **Open** and **Cancel** sit on a control-height band at the foot, so
the way out is drawn rather than guessed.

The list is reached in full however long it is: by wheel
(`open_with_scroll_wheel`), by the drawn scrollbar's drag (which routes through
the very `ScrollColumn` rule the listing's bar does, so the two cannot behave
differently), and by Up/Down/Home/End with the selection revealed whole
(`open_with_reveal`). It rests at any pixel, and a row its edge crosses is
drawn cut and pressed where it shows. A **single** primary press on a row resolved through
`render::open_with_row_at` (which mirrors the draw's placement, so paint and
click cannot disagree, `AGENTS.md` §2.2) *picks* that candidate; a
**double-click**, `Enter`, or the **Open** button launches it through the
**same** `DOCUMENT_ROLE_ARG` + `STDIN` hand-off the default open uses. The
pairing is the shared `DoubleClickTracker` the listing behind it uses, so a
double-click means one thing on both surfaces. Picking and opening are separate
acts deliberately: a press that launched at once left the Open button with
nothing to do and spawned an application on a mis-click, with no chance to look
at the choice. `Escape`, the **Cancel** button, or the window manager asking
the popup to close dismisses it and launches nothing; a press on the panel's
own plate picks nothing and leaves the chooser standing.

**The popup is a window, so its events are addressed to its own id.** The
session focuses a popup when it opens, so every key and click for the chooser
arrives naming the popup rather than the manager window that holds it.
`files.app` resolves an event's window through the shared, host-tested
`route::addressee`, which reports both *which* window an id belongs to and
*which of its two surfaces* was named — matching a window's own id before any
popup's, so a live window's events can never be diverted. Getting either half
wrong is silent: an id matched against the window list alone resolves to
nothing, so every event for the chooser was dropped and the popup sat on screen
inert; matching it to its owner without distinguishing the two would resize,
release, or close the manager window on an event the popup was sent. The
chooser's events never reach the listing behind it either — routing this
window's coordinates against the popup's own viewport could land on the Open
button and launch something the user never picked.

A file no installed application claims is stated fail-loud on `stderr` and opens
nothing — an honest "no application" answer, never an empty chooser
(`AGENTS.md` §2.24). The default open still picks the first association; the
chooser lets the user pick any of them.

### File-type classification — the one content-type registry

`lib/browse::media` is the single closed registry that both the icon a tile
draws and the "Open With…" association vocabulary read, so the two can never
drift apart (`AGENTS.md` §2.2):

- `MediaType` names each content type by its IANA (or TAIRiX vendor)
  media-type spelling; `MediaType::as_str` and `MediaType::from_media_str`
  round-trip it, case-insensitively. The enum is **closed** — an unrecognised
  spelling is simply not one the registry knows (`None`, never a free-form
  string at a draw or association site).
- `Ending::of(name)` is what ends a name: a RISC OS file type after its last
  comma (`,ff9`, three hex digits) and an extension after the last dot before
  it, each only after a stem, so `.png` and `,b60` alone end in nothing; its
  `stem` is what they follow. The Trash numbers a clashing name before its
  ending (`Logo (2),b60`), the kind sort clusters by its extension, and Paint
  names a sprite after a file's stem, all by this one rule.
  `media_for_name(name)` maps that ending to its type — a file type the
  registry knows first, else the extension — ASCII-case-insensitively and
  without allocating, and `name_endings(media)` lists the endings a type is
  known by; `save_format(media)` is the format a save offers a type in — its
  RISC OS file type and its extensions, but none for a type RISC OS is home to
  that other systems also name by an extension (a sprite file is named by its
  type alone) — and `named_extension(media)` the extension a new document of
  it is named with, none for those; `media_for_named(name, kind,
  site)` classifies a node known by its name, its kind and the layout it
  stands in (`Site`) — `inode/directory` for a directory whatever its name,
  `application/x-tairix-service` for a `<Name>.app` in a store of programs the
  system starts and `application/x-tairix-app` elsewhere, and for a regular
  file what the layout names it before its extension's type, falling closed to
  `application/octet-stream`; a link classifies as what it *names*, and a
  dangling one as the generic type. The layouts are the bundle's own: a
  bundle's `Run` and every file in its `Code/` are programs
  (`application/x-tairix-rxe`, pictured by the kind of bundle its store holds —
  an application's, a command's, else the generic program), its `AppInfo` is
  its signed manifest (`application/x-tairix-appinfo`), and the driver store's
  `Run` is a driver's image (`application/x-tairix-driver`); every store and
  layout is compared against its one `lib/abi` spelling. The site decides what
  a file is called and pictured, never what opens it: association reads the
  name alone. `media_for_entry(entry, parent)` is that same rule for a listed
  entry, whose parent directory is its site. The Info window takes the
  picture the listing drew, so the two cannot disagree.
- A RISC OS file is typed by the filetype its volume records where its name
  says nothing (`acorn.filetype`, read into `Entry::filetype`).
  `media_for_filetype` maps the twelve bits through `FILETYPE_TABLE` — one row
  per type with the filetypes it is known by, indexed for a single lookup —
  and `media_for_document(name, recorded)` is the one rule every surface
  applies: the name first, since RISC OS gives every file a filetype (Data
  where it was told nothing), then the recorded filetype. `media_for_named`
  takes the recorded filetype too, so a tile, its Info window, the folder
  sample and "Open With…" agree.
- `MediaType::icon` is the glyph the type draws. That mapping is deliberately
  many-to-one and is the *only* part of the registry allowed to be: several
  distinct types share `IconKind::Text`. Two types are never merged because
  they draw alike — an application whose manifest declared the vanished type
  would silently stop matching its own files.
- `MediaType::parent` is the **subclass relation**, the same one the
  freedesktop.org shared-mime-info database models (`text/x-csrc` is a
  subclass of `text/plain`). Every readable-text type names `text/plain` as its
  broader type — `image/svg+xml` reaches it through `application/xml` — and
  everything binary names none. The chain is finite and acyclic, and
  association matching walks it, so naming a format precisely (`.rs` is
  `text/x-rust`) never narrows what can open it.

### "Open With…" — the type→bundle association

Offering a file to a chosen application is a second pure engine model, the
`open_with` module (`plans/NEW-FILEMANAGER.md` FM6b), host-proven ahead of the
app-side spawn exactly as the `Activation` decision was:

- `media_for_name(name)` derives a file's content type from the ending of its
  name through the shared content-type registry above — the one bridge
  from a name (all a VFS listing gives) to the MIME vocabulary a bundle's
  signed `AppInfo` declares its associations in. An unknown or absent extension
  yields `None`, never a guess.
- `applications_for(name, recorded, bundles)` returns the `AppAssociation`s
  whose declared MIME set handles the file's type — by its name, else the
  filetype its volume records — **or any broader type it is a
  subclass of** (`MediaType::parent`), so an editor declaring `text/plain` is
  offered for a `.rs` file. Candidates are ordered by how specifically they
  claim the file — an application declaring `text/x-rust` comes before one
  declaring `text/plain` — and bundles claiming at the same level keep the
  source's enumeration order. No match is an **honest empty answer** — the
  caller shows a "no application" notice (`AGENTS.md` §2.24), never a crash and
  never a fabricated default.

Below every signed claim the file manager lists the RISC OS applications the
desktop's registry knows to claim the file's filetype, each with its sprite
(`QueryRiscOsApplications`, posted without waiting and the menu restated when
its answer lands); choosing one hands the document to the emulator with that
application as its claimant (`HandOverTarget::RegisteredDocument`), as
opening a RISC OS document does with the most recently seen, and a choice the
desktop refuses is stated rather than run without the application chosen. At
most `DOCUMENT_OPENS_MAX` documents wait on the registry at once, those held to
be asked again after a `Busy` among them, and one past it is refused with its
reason.

Each RISC OS application a listing shows is told the registry by a location
minted to the session on a reader of its own volume (`RiscOsApplicationSeen`,
kept by `files.app`'s `riscos::Sightings`): a reload tells only what the
registry has not answered, a listing opened or navigated to tells it again so
the registry knows each as recently seen as it is, and at most a quarter of
the grants the file manager may have pending to the session are sightings,
so what it hands over keeps the rest. The context menu of a RISC OS
application's own folder asks the registry what it keeps for the application
as the menu opens, the same way, and once it answers holds what the user
chose for it: *Machine Mode* ▸ *Automatic*, *On* or *Off*, *Processor* ▸
*As the Program Declares*, *26-bit* or *32-bit*, and *Colours* ▸ *Automatic*,
*16*, *256* or *Millions*, the colours it sees RISC OS's desktop in. Each
change asked of the registry
(`RememberRiscOsChoices`) names only the choices made in the menu since the
registry last answered, so one made elsewhere meanwhile — machine mode
remembered by the emulator — stands, and the rows are restated from the answer.
An application the registry keeps nothing for has no such rows, and a change
it refuses is stated. Any of these requests, and a
RISC OS hand-over, that the desktop answers `Busy` — it has not yet read the
installed programs, or for a hand-over what the user chose for RISC OS
applications — is made again on a one-shot timer whose wait grows to two
seconds (`riscos::BusyDesktop`), and given up with its reason stated once the
desktop has been busy thirty seconds. What a menu asked to show is asked again
only while that menu is up, ahead of every listing's sighting; a menu whose
sighting cannot be made or is given up shows no choice rows and says so on
`stderr`; and a choice whose menu has closed by the time `Busy` arrives is
stated as refused.

The type decision is a **display hint only**, like the icon classifier: it
decides which applications are *offered*, and the ordinary signed load gate
still verifies and capability-checks whichever bundle the user picks. The
engine holds no launch authority and never opens the file — spawning the chosen
bundle and the spawn-time `FdWire::Handle` file hand-off stay in the
`files.app` `Run` binary's own capability-checked tail under the user's
identity (both the default open and the explicit chooser above), so the
read-only picker composes the same engine and never launches.

### Rendering

`render_into(surface, browser, theme, font, viewport, tools, tool_model,
artwork)` paints a command toolbar strip
and the current directory into a caller-owned `tairix-raster` `Surface` the
size of the viewport, in whichever of the three displays the browser holds
(`ViewMode::LargeIcons`, `ViewMode::SmallIcons` or `ViewMode::List`). The caller holds that surface for the
life of its window, which is what makes a repaint clipped to reported
rectangles sound: every pixel outside the clip is the one already on screen.
The file manager applies every queued event before it paints, folding each
round's damage into its window's `tairix_window::Owed` account, and paints
each owed rectangle once a turn under its own clip; the views skip, before
composing it, every entry whose cell the clip excludes, so a growing band
costs its moving edges rather than its area (`plans/FILES-INTERACTION.md`
FI19). The **file manager opens on large
icons** (`MANAGER_VIEW_MODE`, with `MANAGER_TOOLBAR_BAND` saying no chrome band
is drawn), and its toolbar's view tool and the *Display* submenu move between
the three displays; the engine's own default and the trusted file picker stay
`List`, since a chooser wants names, sizes and dates rather than tiles. Those two are engine constants rather than app
literals because where an item is *drawn* depends on them, and the QEMU
vertical that drives a gesture into a manager window reconstructs that
rectangle host-side from the same two values. `tools` is the manager-only
`ManagerTool` set drawn after the read-only commands — the file manager passes
`MANAGER_TOOLS`, the read-only picker an empty slice. The toolbar strip is drawn at the top
(see the frame model above); the item area sits below it
(`chrome_height` = the toolbar strip when it is shown, and zero when it is
not); a list's column header lies under it (`listing_top` is where any display's
first item begins), the one offset the item views, the scrollbar gutter, and
every hit-test share so paint and hit-test can never disagree
(`AGENTS.md` §2.2). The window title carries the
current path, so no band of the window is spent restating it. In the **list**
view each entry is a
shared `lib/controls` `TableRow` under a `TableHeader`, with aligned **name /
size / modified / type** columns (`ListColumns::Files`), or **name / free /
filesystem / health** for a listing of drives alone (`ListColumns::Drives`) —
the same collection control (and the same one column-width definition) the
trusted picker uses, so the file manager and the picker are
one coherent themed surface rather than a browser-private row painter
(`AGENTS.md` §2.2). A name is spelled bare, whatever the entry is, and the row's
name cell carries the entry's icon at the row's side, asked for exactly as a
tile asks (`entry_icon`): an application's own icon, a folder's picture of what
it holds, a picture file's thumbnail, else the class artwork — so a folder is
told from a file by that icon rather than by a name suffix, and an entry is
pictured alike in every display. The size column
is blank for a directory or bundle and otherwise the binary-unit `format_size`
(`1.5 MiB`); the modified column is `format_minute` (an ISO `YYYY-MM-DD HH:MM`,
blank at the epoch so a stampless file is never given a fabricated date, §21);
the type column is the content type's name (`MediaType::name`), which is also
what the Kind order sorts files by. A drive's row states its free space (said
to be free under a Size title), its filesystem and its health in the words its
Info window uses. In the **large icons** display each entry is a shared
`lib/controls` `IconTile` — its file-type icon over that same label, with no plate of its own, so a folder reads as a field
of icons rather than a grid of boxes and only a hovered, selected, or focused
entry paints anything, behind its name, a selected entry's icon washed with the
selection tint — wrapped into as many columns as fit the width. A press lands on
an entry's icon or its name, never the ground between them. A tile's name is whole, over two lines when it needs them, and a name
too long for those is cut in its middle (`render::name_cut`) so its extension
always shows; every picture casts a small soft shadow, and a thumbnail is
outlined one pixel around its own bounds. **Small icons** sets a row-sized
picture beside one line of name (`TileLayout::beside`), without the shadow.
`render::Tiles` is the one place the two tile displays differ, so the paint,
the hit-test, the marquee, the rename field and a drop all read the same tile.
The displays share one selection model, so switching never moves the selection
or re-reads the directory. The icon is `icon_for_entry(entry,
parent)`: one classification both views and both consumers draw from
(`AGENTS.md` §2.2) and a
**display hint only** — it decides a glyph, never an operation; authority stays
in the VFS and the launcher. It is the shared registry's glyph
(`media_for_entry(..).icon()`, above), except that a plain directory *known* to
hold something takes the filled-folder icon instead — see *Folder occupancy*
below. `render` takes a
trailing `artwork: &mut dyn tairix_icon::IconArtwork` lookup and asks it for
each tile's icon at the exact side its `Tiles::layout` reserves, blitting
the real icon artwork when the system ships and can decode it and drawing the
built-in vector glyph when it cannot — so a missing or refused asset degrades
to a meaningful icon and can never blank the tile (`AGENTS.md` §10). A tile
for an application bundle names the bundle itself in that request
(`entry_icon`, shared with the desktop's own icons), so `ls.app` draws
the icon `ls` carries in its own `Resources/` rather than the one generic
every-application picture. The file manager binds a real cache to that lookup
(*Grid-view icon artwork*, below); the read-only trusted picker still passes
`NoArtwork`, so it draws glyphs only.
A list row's name cell carries the same classified kind, drawn as the row
control's built-in glyph rather than through the artwork lookup. The selected
item carries the shared selection state — the raised surface plus the accent
selection rail every collection view shares — not a bespoke accent fill.

Where each item is laid out, which items show for the current scroll offset,
and the point-to-index pointer hit-test (`entry_index_at`) all come from the
one shared `layout` geometry — `ListView` and `GridView` behind the
`ViewLayout` dispatch — which clamps its scroll window through the
`lib/controls` `scroll::ScrollRange` rather than a re-derived anchor, so the
paint and the hit-test can never disagree (`AGENTS.md` §2.2). The offset is in
pixels: the items are laid out unscrolled at their natural size and painted
through the view's `ScrollView`, so the listing rests at any pixel and an item
its edge crosses is drawn whole and cut there — never squeezed into what shows,
never skipped — and a press lands on whatever part of it shows. `GridView` is
**flow-parameterised** (`GridFlow`) rather than hard-wired to one direction:
`RowsFromLeading` fills a row left-to-right from the leading edge and wraps
downward, scrolling vertically — the file manager's grid — while
`ColumnsFromTrailing` fills a column downward and starts each new column one
pitch inward from the trailing edge — the
[desktop icon surface](session.md#the-desktop-icon-surface), which never
scrolls. Both flows share one cell geometry (`cell_rect` laid out,
`shown_rect` on screen), one hit-test (`entry_index_at`), and one set of counts
(`cells_per_line`, `lines_total`, and the `visible_range(offset)` the painter
iterates), so the two surfaces cannot drift apart. The tile itself is shared the same way: the
`render::Tiles::Large` metrics and tile and `entry_label` are public, so the
desktop paints the *same* `IconTile` — same icon side, same wrapped and elided
label, same selection state — as the file manager's large icons rather than a
lookalike.

A line holds only whole tiles — a tile cut across its line could never be
scrolled whole — and the two surfaces differ in one deliberate parameter: the
`GridFill` policy for the space a line has left over once it has fitted as many
whole tiles as it can. The file
manager's window is **resizable**, so its grid takes `Spread`: the leftover width
is shared out along the row, so the gaps between the tiles widen by equal amounts
and the margins at the two ends match, and widening the window past one more tile
re-flows the listing into an extra column. Only the space between the tiles
moves; a tile never stretches, so its icon slot, label field, and hit target read
the same at every window size. The pitch is the floor, so a row that fits its
tiles exactly is laid out identically under either policy, and the pixels that
will not divide into one per gap are left as the two matching end margins rather
than making one gap wider than another. The axis the grid *scrolls* along is
never spread: rows keep the fixed pitch below the header, and the space past
the last whole row shows the next one cut, one scroll from whole. The desktop's icon
field takes `FixedPitch` instead — it is a fixed field, not resizable content, so
keeping the pitch anchored to the edge its icons hug means an icon stays where
the user last saw it whatever the work area's exact extent is. A vertical
`lib/controls` `ScrollBar` is drawn in a reserved right-edge gutter over that
same `ScrollRange` — always: with nothing to scroll, or beside the "Listing…"
cue while a folder is read, it rests its thumb the length of the track, and
the cue lays out no entry an undrawn press or scroll could reach. The wheel
arrives in the seat's scroll units, already accelerated, and `scroll_wheel`
moves the listing through that bar a fixed distance a detent, carrying what is
short of a pixel to the next turn and reporting the bar and the items it slid; a
selection-moving key reveals the selection the least it can
(`reveal_selection`) — the browser owns the one `ScrollColumn` both consume. The in-place rename editor is drawn at the name's
laid-out place (`draw_rename_field`), so it scrolls with its item: one field
line centred on the name's first line, with the tile drawing no name of its own
while the field is open, so nothing of the old name shows around the editor.
`render::visible_range` is the one definition of which entry indices are on
screen, dispatching on the view mode over the same geometry both painters use,
so the folder-occupancy probe the app resolves before a frame asks about
exactly the rows it is about to draw.
The surface is rectangular; the compositor places and rounds it through its
single anti-aliased rounded-corner path, so there is no rounding in the app.
Every length saturates so a degenerate viewport paints what it can rather than
panicking (`AGENTS.md` §2.9).

#### A repaint costs what changed, not a window

The window holds one surface for its whole life, so a round that can say what
it moved is redrawn and copied only inside that rectangle: every pixel outside
it is the one already on screen, and the shared frame region holds the same.

Nothing in the view is a retained control — every row, tile, and rail row is
built afresh from the browser's own state each frame — so what a round moved is
the difference between two readings of that state. `sidebar::RailMark` is the
rail's (its hover, its cursor, and whether it holds the keyboard) and
`listing::ViewMark` the listing's (which shown entries are selected, and the
scroll offset — only the shown entries are held, so a mark costs what the window
shows however large the selection);
each resolves back to rectangles through the renderer's own geometry
(`render::entry_rect`, `SidebarView::shown_row_rect`, `render::item_area`), so
the reported rectangle and the painted one are the same fact. Sliding the
pointer down the rail costs the row it left and the row it entered; a second
sample inside one row costs nothing at all. A scroll draws every entry
somewhere new and moves the bar's thumb with them, so it marks the item area
and the gutter, and a scroll of the rail marks its rows and its bar. A focus
flip on the rail marks the whole rail, because a rail that holds the keyboard
draws every row as a member of the focus field.

Every other round presents the **whole** window, and that is the correct
answer rather than a deferral: replacing the listing, opening or dismissing an
overlay, running a toolbar command, a resize onto a fresh surface, and a
desktop re-theme each move more than any report could describe. A round that
reported *some* rectangles and also did one of those covers the window too —
the two conclusions are merged, never traded — and a round that changed
something and reported nothing at all still covers the window, so an
under-report can only ever cost pixels, never leave a stale frame.

### Folder occupancy

A folder that holds something is drawn as a picture of what it holds: the
folder's back, up to three cards fanned out of its mouth — a photo inside as
its own thumbnail on a white print, any other file as its kind's card — and its
front (`IconRequest::folder(sample)`). An empty, unknown or unprobed folder
draws the plain `IconKind::Folder`. A directory's `size` is `0` and no VFS
surface reports a child count, so occupancy is a separate read, and the engine
only ever draws an answer it has:

- `Entry::occupancy()` is one of four honest states — `Unprobed`, `Empty`,
  `NonEmpty(sample)`, and `Indeterminate` (a probe that was refused or failed).
  Only `NonEmpty` changes the picture; every other state, and every file or
  bundle, draws exactly what it drew before.
- `DirectorySource::has_children(components)` is the probe, answering
  `Probe::Holds(sample)`, `Probe::Empty` or `Probe::Pending`.
  `VfsDirectorySource` answers it with the cheapest honest call sequence —
  open the directory, read **one** `PROBE_BUF_LEN` (4 KiB) batch, close —
  never a listing and never a walk. A batch costs the kernel what its buffer
  holds, so the cost does not grow with the child count. No bytes means empty;
  otherwise `folder_sample` chooses up to three cards from the batch's records,
  variety first — one for each of the most frequent families in turn — then
  filling from those families in the same order. A regular file with an
  identity whose type has a reading is a picture card, keyed by the stamp its
  record carries exactly as its own tile's thumbnail is, so choosing reads
  nothing past the batch. A sample holding a picture is thumbnail-class
  artwork: the folder draws its kinds until the photos land.
- **A source that probes elsewhere answers `Pending`, and that is what lets the
  cue be resolved from inside a paint.** The source records the ask and
  returns `Pending`; a worker probes and the answer is drawn a frame later. So
  the paint performs no I/O at all — it asks, which costs a recorded request,
  and draws what has already arrived (`AGENTS.md` §28.5). A pending entry
  stays `Unprobed` and is asked again on the next resolve.
- **One probe desk, shared.** The file manager and the desktop both record
  asks on `Probes`, and their workers read each recorded set as one batch
  through `vfs::probe_batch`: a screenful of folders answered one wake at a
  time would be a screenful of repaints. The file manager takes one batch per
  volume (`Probes::next_batch_by`), each settling only its own folders as it
  lands, and no folder is in two batches at once. A refusal is an answer like any
  other, so a locked folder is asked once. A held answer survives one resolve
  pass; what a whole pass was offered and did not take is for a folder
  scrolled out of view and is dropped, which bounds the desk by the screen. A
  folder reported changed, or a directory listed afresh, drops whatever is
  held or in flight for its folders, so a stale answer is never drawn.
- `resolve_occupancy` — behind both `Browser::resolve_occupancy(range)` and
  the desktop's own — answers only the indices its caller passes, and only for
  an entry that still needs one. The callers pass what is on screen, so a
  hundred-thousand-entry directory probes what is drawn rather than what is
  listed. A refusal is recorded as `Indeterminate` and never re-asked; a fresh
  listing resets every answer, so a refresh re-probes. It reports an entry
  only when its *picture* moved, so an answer that leaves a folder plain costs
  no repaint.
- The probe is a directory read on a child the caller is only *displaying*, so
  a source may decline it: the trait's default answers `NotImplemented`, which
  reads as `Indeterminate`. The trusted picker takes that default deliberately
  — the cue adds nothing to choosing a file — so it exercises no authority it
  does not need and its folders stay plain. A desk with no worker answers the
  same, so a program refused a thread draws plain folders rather than reading
  on its loop.

### Icon artwork

Every display draws each application's own icon, and the OS's shipped class
masters for everything else. The `Run` binary binds the renderer's `IconArtwork` lookup
to the shared artwork layer (`lib/icon::artwork`), so a tile shows the real
picture where one exists and the built-in vector glyph where it does not.
Resolution is therefore **total**: an absent, over-long, undecodable, or
disbelieved asset degrades to a glyph and never to a blank tile (`AGENTS.md`
§10, §2.9).

- **Where the assets come from.** For an application bundle, the icon its own
  signed `AppInfo` names inside its own `Resources/`; for everything else —
  and for a bundle that declares none, or whose icon will not serve — one
  `<asset-id>.png` or `<asset-id>.svg` per icon kind under
  `/System/Graphics/Icons` (`tairix_icon::icon_artwork_path`,
  `icon_vector_path`), the same store and the same spelling the
  desktop session resolves, not a file manager copy (`AGENTS.md` §2.2). The
  kind and the request come from the one content-type registry
  (`entry_icon`), so the artwork a name gets and the applications offered for
  it can never drift apart. A bundle's manifest is
  read at that boundary as untrusted input: bounded, decoded fail-closed, and
  its icon name accepted only as a plain file name resolved inside the
  bundle's own directory.
- **How the bytes are read.** Through the app's own capability-checked VFS read
  under the launching user's identity — no new authority — bounded to one byte
  past `tairix_icon::MAX_ARTWORK_BYTES`, so an over-long asset is *detected* as
  over-long rather than silently truncated into something that looks decodable.
  It is the same bounded open/read/close the bundle-manifest scan uses, with a
  different ceiling; there is no second copy of that loop.
- **How the pixels are produced — in a sandbox, never in the app.** Icon
  artwork is a file on a volume, i.e. untrusted input, so it is decoded by the
  shared `lib/sandbox` `imagerender` service running in a minimum-capability
  worker (`AGENTS.md` §19.5). The `Run` binary re-enters **itself** in the
  reserved worker role over a fresh pipe pair — the same production launcher
  pattern the desktop session uses (`ParserSandbox` over `RtLauncher`), not a
  second mechanism — and the kernel brands that child capability-empty and
  confines it to the sandbox syscall allow-list. Nothing is decoded in the file
  manager's own address space.
- **The reply is not trusted.** The worker's echoed side and exact pixel length
  are validated by the transport, and the shared cache re-checks the block is
  exactly `side`×`side` straight-alpha RGBA8 before a surface is built from it.
  A short, long, or refusing reply resolves to `None`, which draws the glyph.
- **The fallback chain, in order.** Shipped raster artwork → the shipped vector
  asset → the built-in vector
  glyph. Every failure along the way (asset missing, asset over-long, decode
  refused, worker crashed and was replaced, reply disbelieved) falls to the
  glyph, and the refusal itself is cached so a broken asset is not re-read every
  frame.
- **Only what is drawn is decoded.** The renderer asks the lookup for the
  visible tiles alone, at the exact side `render::Tiles::layout` reserves, so a
  hundred-entry directory costs one read and one decode per *visible kind* — not
  per entry — and scrolling decodes only the kinds that just came into view.
  Nothing pre-warms an icon for an entry that is scrolled out of sight.
- **And nothing is decoded on the event loop at all.** A tile that misses
  records the decode on the shared deferred-decode desk
  (`tairix_icon::ArtworkDesk` — the same policy the desktop session's worker
  thread drives) and draws its built-in glyph; the decode itself runs on the
  reader serving the volume the artwork is read from, through a decoder — a
  sandbox child of the app's own — taken from those no reader is using and put
  back after, so a decode held up on a slow device holds up its own decoder
  alone. So the first frame of a folder of picture-bearing
  bundles does not block on a sandbox round trip per tile, a scroll step does
  not block on the newly revealed row, and a key or a click waits on nothing.
  A paint wakes a reader only for a decode it recorded on a volume no reader
  serves, so a screenful of tiles still pending wakes nobody. A reader nudges
  the loop once its volume's artwork queue drains, whatever another volume's
  reader still has queued, rather than after
  each icon, and the desk names what landed: each window repaints only the
  slots drawn through it, found by `render::manager_art`, which walks the
  rail, the toolbar and the listing exactly as the paint draws them. An
  application copied into one window repaints its own tile there and no other
  window repaints at all. Every other picture a window shows is reported as
  still shown, starting nothing, so the thumbnail sweep after the pass
  withdraws only what no window shows. A fresh round opens on every delivered
  event, which is what stops a decode the cache evicted from being answered
  "not yet" for ever. The lock carries only the desk: the cache
  stays on the paint side, because a picture is handed out as a borrow into it.
  The paint side is `userland/apps/files/src/icons.rs`, host-tested there —
  including the assertion that a paint performs no read and no sandbox call at
  all, and that a decode in flight is neither re-offered nor re-recorded.
  Where the kernel grants no reader thread the read and the round trip happen
  in the paint instead, exactly as they used to: slower under load, never
  wrong, and stated once.
- **A copy is pictured once it is whole.** A copy creates a bundle before it
  writes the manifest and icon inside, so a decode run meanwhile would picture
  or refuse the half-written bundle and that answer would stand. While a paste
  writes an item the desk produces nothing pictured from inside it
  (`ArtworkDesk::hold_under`), so its tile draws the built-in glyph; once the
  item is copied whole, what was asked for meanwhile lands and is decoded from
  the finished tree. A listed bundle is keyed by the files its picture is read
  from — its manifest and the icon the manifest names, read before the decode
  (`ArtworkJob::produce`) — and until they are read by the stamp its listing
  reports (`IconRequest::listed_bundle`). While a window shows it those files
  are followed, through the desktop's own `tairix_browse::follow`: a thread of
  the readers' parks on their change waits, and a change has the bundle read
  again, decoded only where its files differ, so a bundle a plain `cp` was
  still writing shows its own icon once it is whole; one shown again after it
  was let go is followed again, its files read anew. A turn of the loop asks
  each bundle's version of the readers' desk once, however often the turn walks
  its tile (`IconPipeline::begin_turn`). A replaced bundle is a new key and the
  old answer ages out of the cache; nothing invalidates it.
- **A picture file is drawn as its own content.** A file of one picture whose
  type the shared raster decoders read asks for its thumbnail ahead of its
  class artwork — a sprite file, holding many, draws the sprite file icon
  (`IconRequest::thumbnail`, keyed by the path and the `DocumentStamp` its
  listing reports — identity, size, modification time and content generation —
  so a changed file is decoded afresh and a refusal is cached under the same
  key). The reader opens it under the user's own identity,
  refuses one past `tairix_icon::MAX_THUMBNAIL_BYTES` or no longer what its
  listing described, and streams it to the sandbox, which decodes it fitted to
  the tile within `MAX_THUMBNAIL_PEAK_BYTES` and centres it, never enlarged.
  Thumbnails are served after the listing, the icon artwork and the folder
  cues, and each is shown as it lands. Where there is no reader thread no
  thumbnail is drawn: a whole file's read and decode is not worth a frame. The
  desktop draws its picture files the same way.
- **A thumbnail is decoded once per version.** The decoders keep what they
  decode in one `tairix_icon::ThumbnailStore` they share, over the blob
  `thumbnails` of the app's own bulk store, opened through the app-data service
  on the first thumbnail and laid out for the thumbnail decoder's revision
  (`plans/FILES-INTERACTION.md` FI25). Only a file whose
  listing reports a content generation is kept, under (volume, inode,
  generation), so a stale picture cannot be served; a hit is served
  only after the open has matched the listing's stamp, and a decode is kept
  only when the open handle still reports that version afterwards. A decoder
  holds the store for one lookup and one insert (`tairix_icon::serve_thumbnail`
  over `StoreAccess`), never across its read of the document, so a thumbnail
  read from a slow device keeps no other decoder from the store. The blob holds
  the grid tile's side, the side of the run's first thumbnail. A store the
  service refuses is said once on stderr and the app decodes as before; a
  second instance shares the blob, which its self-checking slots survive.
- **The memory is governed and given back.** Every window draws through one
  cache, built through the shared `tairix_icon::artwork_cache` constructor with
  the app's real seat, the screen's frame size, the machine's memory, the live
  pressure gauge, and the audit sink, so it is classified and budgeted by the
  same reclaimable-memory policy the session's caches obey — no hand-picked
  numbers. It keeps what it decoded up to the machine's share of its memory,
  never less than a screenful, and only least-recent use takes an entry below
  that; it is held to the new screen when the display changes. The app adds the
  memory-pressure system notice to the wait-set it already parks on: it reads
  the band once before the first present (the member reports only *changes*,
  and the process gauge starts at the fail-closed unknown band, which admits
  nothing) and, on each pressure wake, re-reads the band and trims the cache at
  the wake itself — mild and moderate take nothing, severe and critical down to
  the shared reserve — and offers again the decodes the old band refused, the
  windows that drew without them repainting. There is no timer and no poll. Dropping the pipeline tears the cache down, overwriting the
  artwork first, so the pixels are released on every way out of the app — a
  window close and a fail-loud exit alike.
- **No new capability.** Hosting the sandbox worker is an ordinary restricted
  spawn, and `files.app` already requests `CAP_PROC_SPAWN` for launching an
  activated bundle; the sandbox launch reuses that same authority and asks for
  nothing more. Decoding in-process to avoid the spawn would be the wrong trade
  and is not done.

The safety properties are host-proven in `lib/browse`'s tests with fakes for
both seams (no live sandbox): artwork reaching a tile, a missing asset and an
over-long asset each reproducing the glyph frame exactly with the decoder never
reached, a wrong-length reply refused without touching the frame, one decode
across a hundred tiles, a scroll decoding only the newly visible kind, and
`teardown` dropping the charged bytes to zero.

A RISC OS application directory (`!Name`) is drawn by its own sprite
(`IconRequest::riscos_application`), found as RISC OS's Filer finds it — by its
`!Boot`'s `IconSprites`, read in the sandbox and never run, else its
`!Sprites` — and decoded in the sandbox; until it lands, or where there is
none, the folder is drawn as any other.

### The places / devices sidebar

The file manager draws a vertical shortcut rail down the leading edge of its
window. The model is `lib/browse`'s `places` module and it is **pure**: it is
handed the user's home path components and a list of volumes, and returns an
ordered, validated list. It never opens, stats, or lists anything, so it is
host-testable and cannot smuggle a read past the app's own capability-checked
seam.

**Order.** One deterministic order, so the rail never reshuffles between two
paints of the same state:

1. `Home` — the user's own files, the `Home` folder in their home directory —
   and `Desktop`, derived from their home components. They are always listed,
   whether or not the directories exist (the model does no I/O and cannot
   know); a shortcut that turns out to be missing fails closed on activation
   and says so.
2. a separation, then the attached storage — the `/Storage` catalog and each
   volume directly beneath it — sorted by label.

With no home components the home-derived rows are dropped rather than spelled
as rows that navigate nowhere. The system's own tree is no place: `/System`,
its writable mounts and the root volume are not the user's storage, and are
reached by navigating as any folder is.

**Volumes come from the live mount table, and the medium is real data.** The
app reads the ungated `MOUNT_LIST` query through `lib/procinfo`'s
`for_each_mount`, offers every mount still serving its data — a degraded,
recovering or read-only conflicted volume stays; one whose device vanished,
and another user's private volume withheld from this one, are no row but stay
drives where `/Storage` lists them — and passes each one's label, target, and
`MountRecord::medium()` to the model. The serving driver declares the medium (`Block::medium`), a layered
device composes its members' (`BlkMedium::of_members`), and the icon is
`tairix_icon::disk_icon(medium)`, which draws only what the device reported: a
disk reported rotating is the hard disk whether it sits on an ATA bus or
behind a USB bridge, a non-rotating ATA disk, an NVMe namespace and an SD card
each get their own artwork, a USB unit is a flash stick once it reported a
non-rotating medium and the external drive, which shows no medium, while it
reported neither, an optical disc — in a multimedia drive, or a disc image —
and a floppy image are drawn by their form whatever the transport, and an
undeclared medium, a paravirtual device of no stated form, or an ATA disk that
reported no rotation, is the generic drive — never a guessed classification.

**A volume's root is drawn as its drive wherever it is listed.**
`Browser::mark_volume_roots` marks each directory entry that is the mount point
of one of the rail's volumes with that volume's drive picture, so `/Storage`
lists its volumes as drives rather than as folders. It runs when a listing lands,
when a watch merges changes, and when the mount table moves, and a listing
holding no mount point costs it one comparison per place.

**Malformed input is dropped, not repaired.** A volume whose label is empty,
longer than `MAX_PLACE_LABEL`, or carries a control character; whose target is
not an absolute path, or is neither the storage catalog nor directly beneath
it; or whose target duplicates a row already accepted (a fixed place included)
is left out. What a volume states — its filesystem, its free space and its
availability (`VolumeFacts`) — travels with its row, and onto the directory
entry its root is listed as. The mount table reports what the machine has
mounted, including text this process did not author, so it is validated rather
than trusted.

**Layout and paint go through the shared machinery.** `SidebarView`
(`lib/browse::layout`) is the one definition of the rail's geometry: its width
derived from the row's icon column plus the widest fixed label measured in the
active font plus the theme's padding (never a fixed pixel count, and clamped to
a third of the window), its per-row rectangles, the separator band, and the
`index_at` hit-test that inverts them exactly.

**A rail longer than the window scrolls.** The rows are laid out unscrolled at
their natural size (`row_rect`) and shown through a `ScrollView` (`view`), so a
machine with more volumes than the window has room for reaches every one of
them rather than losing the rows past its end. While `content_height` exceeds
the rail, a bar is carved from the rail's trailing edge (`bar_rect`) and the
rows take what is left (`rows_area`). `shown_row_rect` is the part of a row the
window shows, and `index_at` resolves a window point through the view, so a
row the edge cuts is hit on whatever part of it shows and a point on the bar is
no row. The paint draws only the rows `visible_range` names, found from the
offset rather than by walking the rows, so it costs what it draws however many
volumes are mounted. The offset lives on the rail's own `ScrollColumn`
(`Places::scroll`) —
the column the listing's bar is — so the two bars behave alike, and it is
clamped wherever it is read, so a rebuild onto a shorter rail cannot leave it
past the end.

**The command toolbar is window chrome, and the rail starts below it.**
`render::sidebar_view` lays the rail out in the window inset at the top by the
toolbar band and no taller than what is left, so the rail's first row top *is*
the first listing row's top and every rail row sits on the same `row_height`
grid as the
listing rows beside it. `render::toolbar_bounds` — and the three hit-tests that
invert it, `toolbar_command_at`, `manager_tool_at`, and `manager_tool_rect` —
take the **whole window**, because the band spans it edge to edge like the rest
of the desktop's chrome. `render::content_area` is what the
list/grid, the scrollbar, and every overlay drawn over the view occupy — the
window less the rail on the leading edge, full height — and is the rectangle
those entry points are hit-tested against, so a click resolves to the control
the user saw. With no rail it returns the window unchanged, so the trusted
picker's pixels and hit-tests are exactly as they were.

**Both bands are off when a window opens, unless the file manager's settings
name them.** A file manager window is the listing: every window starts on
`chrome::Chrome::of` those settings, which name neither band by default, so
neither the rail nor the command strip reserves any of it.
`chrome::ToolbarBand` (`Shown` / `Hidden`) travels beside the
`Option<&Places>` that already said whether a rail is drawn, through every
measurement of the listing and every hit-test that inverts one — so
`chrome_height` is zero, `sidebar_view` starts the rail at the top of the
window, and `toolbar_bounds` yields **no** rectangle rather than a flat one.
That last point is the fail-closed one: the shared `Toolbar` lays its buttons
out from whatever origin it is given, so a zero-height band would have
resolved a press on the window's top row against a strip nothing painted
(`AGENTS.md` §5.4). A window showing no rail likewise routes nothing to one.

`F9` shows or hides the rail; `Ctrl+F9` the toolbar. They are what keeps every
command the strip carries reachable while it is hidden — the view toggle, the
sort cycle, and the Trash tools have no keyboard equivalent of their own — and
a new window opens with the bands the file manager's settings name. The picker is unaffected: `ManagerChrome::none()`
still carries `ToolbarBand::Shown`, and `picker::PICKER_CHROME` names that
once so the painted band and the hit-tests cannot disagree.

Rows are drawn with the shared `ListRow` control, which already carries the
artwork seam, so a volume shows its medium's artwork and falls back to the
built-in glyph. Every state the control offers is reachable: the pointer's row
hovers, the keyboard cursor's row is focused while the rail holds focus, the row
matching the browser's current location is *selected* through the control's own
selection state (an exact component match — standing inside a place is not
standing on it), and a row whose navigation was refused reads *disabled*.

**Input.** A primary press on a row focuses the rail, moves its cursor there,
and navigates. A secondary press on a row asks the desktop for that row's own
menu, **Open** and **Eject** (`chrome::place_menu`), Eject disabled with its
reason unless the row shows a volume the user attached. A press on the rail's bar, the drag that follows it, and a wheel
turn while the pointer is over the rail scroll the rail and never the listing
(`render::sidebar_scroll_pointer`, `sidebar_scroll_wheel`). The window records
where every pointer event puts the pointer, whether or not it draws a rail,
because a wheel turn carries no position of its own. `Tab` moves focus between
the rail and the file view from either side; while the rail holds focus the
up/down arrows move its cursor and scroll the least that shows it whole
(`sidebar_reveal`), `Enter` activates, and `Escape` hands focus back. Every
other key is swallowed rather than navigating the listing behind the rail —
except the window's accelerators (`chrome::Accelerator`: `Alt+←/→/↑`, `F5`,
`Ctrl+Shift+N`), which act on the window whichever field holds the keyboard
and run through the same dispatch as their toolbar controls. A place that
cannot be listed leaves the browser exactly where it was, states the reason on
`stderr`, and marks the row unavailable so it reads disabled from then on — it
never wedges or blanks the window.

**The lit row follows the rows.** Every round that moves the rows under a
still pointer — a wheel turn, a drag, an arrow that scrolls — lights the row
now under the pointer. A change no round describes — a rebuilt rail, a toggled
band, a resize, a re-theme — is presented whole, and the whole repaint finds
the row again (`sidebar::follow_pointer`); a window drawing no rail lights
none.

**Attach and removal.** The volume rows converge on the kernel's mount-change
notice: the manager holds a `Mounts` wait-set member, and an attach, a
re-backing, or a removal wakes it. The rebuild happens off the event loop —
what is mounted comes from the System Information service, so reading it on the
loop would stall a frame — and every window's rail is redrawn when the answer
lands. There is no polling loop and nothing spins waiting for a mount; the
keyboard focus, the cursor and the scroll survive the rebuild.

**Refresh.** `F5`, or the toolbar's Refresh command, re-reads the rail in the
same gesture that re-lists the directory. The rail is asked of the same reader
and lands through the same path as a mount notice's read, in every window, so
the gesture never stalls a frame on the System Information service. An attach
or a removal needs no gesture.

**The trusted picker draws no rail.** `render` takes the manager chrome —
write tools plus the optional rail — as one `ManagerChrome` value, and the
picker passes `ManagerChrome::none()`. That is deliberate: the picker is a
read-only chooser bounded to the tree the requesting application was authorised
to be shown, and one-click jumps to arbitrary mounted volumes would widen the
pick beyond what was asked for.

### Settings

The file manager's settings are the user's desktop settings:
`tairix_browse::FilerPreferences`, a closed `tairix_appconf` registry of
`files.*` keys the desktop session keeps in its own document beside its
others and publishes with them ([desktop session](session.md)). They say where
a window asked for no folder opens — the user's `Home`, their `Desktop`, or the
attached storage — the view, order, places rail and toolbar a new window opens
with, whether folders stand first in every window, which endings a name is
shown without (an application's `.app` by default, a known type's extension
when asked), whether items whose names begin with a dot are listed (not by
default, as `ls`), whether a picture is drawn as its content and a folder as
what it holds, whether a move to the Trash asks first, and whether a disk
image or archive the user opened is unmounted once its windows close (on by
default, [disk images](../filesystem/images.md)).

The Settings application's *Files* pane edits them
([Settings](settings.md)); `Ctrl+,` in a window hands that pane to the
running Settings or starts it on it (`tairix_browse::SETTINGS_PANE`), and the
icon-bar menu offers no way there, since the settings are that application's. The file manager reads the published
document before its first window and again, on a reader rather than the
loop, each time `DesktopInfo::settings_generation` moves — one read a
publication. A refused one is stated, the settings in force stand, and it is
read again after a wait that doubles from a second to five minutes; until a
read has succeeded nothing is unmounted for its window closing, since the
defaults standing in are not the user's choice.

A change applies to every window at once, but for where a new window opens and
whether it shows the places rail and the toolbar, which the next window opened
takes. A window takes the view and the order unless the user chose one in it — through *Display* ▸, the toolbar or a
column's title — and where folders stand always; a change arriving while its
listing is held by a menu, a rename or a drag waits for the hold to end, and a
window still opening takes it too. The presentation is the browser's
(`Browser::set_presentation`, `tairix_browse::Presentation`): a hidden ending
is display only — an entry keeps its exact name, which every operation acts
on — is never one whose hiding would leave another type's or application's
name, and the listing orders by the names shown, re-sorted with the selection
kept when the endings change; a hidden item is left out of the listing, so
nothing in the window reaches it. The desktop names and leaves out its icons
as a window does ([the pinboard](./pinboard.md)); the trusted picker shows
every entry by its exact name whatever the manager's settings say, since it is
where an application is granted a file.

### The `Run` bundle

`files.app`'s entry point (`plans/APPWIN.md` AW3) wires `VfsDirectorySource`
over `tairix_rt::read_dir_all`, creates and grants the zero-copy window
frame region, parks on its window-event mailbox, and drives the browser
with the keyboard (`Down`/`Up` select, `Enter` activates the selection —
descending into a directory or launching a selected `<Name>.app` bundle
(spawning its own `Run` through the signed load gate, async, the launched
child reaped on the wait-set's any-child member; see *Activating an entry*),
`Backspace` climbs, `F2` renames the selected item, `Ctrl+Shift+N` makes a new
folder, and the toolbar accelerators `Alt+←/→/↑` and `F5`) and the pointer: a
primary-button press first checks the manager-only write tools
(`render::manager_tool_at` → New Folder), then the read-only command toolbar
(`render::toolbar_command_at` → the shared `apply_command`, so a click on a
disabled tool does nothing), and a press on an item selects
it (`Browser::select`) — the GUI is a spelling of the user's
intent, never an escalation, so a refused re-listing leaves the browser exactly
where it was. A `CloseRequested` from the desktop ends it cleanly, and every
bring-up refusal exits fail-loud with its reason on `stderr`. It opens at the
directory named as its first argument, the operand validated fail-closed
before any syscall, or at the launching user's `Home` folder when none is
named. A refused location is stated on `stderr` and degrades through `Home`,
the home directory and the root view in turn, so a bad argument never leaves the
user without a window. An open the hand-over to an application refuses — the
file cannot be read, no installed application opens it, or the application
cannot be started — is stated in an alert holding no window, since the window
that asked may have moved on, and on `stderr` where the desktop draws none. The autostarted file manager takes the first slot on the taskbar's
application strip and opens a window on demand (`plans/NEW-TASKBAR.md` T4).

The slot menu's **Network** row (`AppMenuSymbol::Network`, directly above
*Trash*) brings forward the window showing the network,
or opens one. The browse is a reader's: a `netbrowse::Browse` on the
loop decides each turn whether a window wants the network, submits a collect
or a close to the readers' latest-wins `network` desk, and takes the answer
into every such window once (by its generation); the reader holds the
`lib/discovery` session and `Catalogue` under a lock of their own, so the
calls to `discoveryd` hold no other desk up. Where the kernel grants no reader
thread the calls are made where they are asked, slower but never wrong. The
session opens with the first
window that wants the network and closes as the last one leaves, its
doorbell a member of the loop's wait-set: the service rings when what it
holds moves, the loop asks for one collect at a time, and a pass that left
work is asked again at `netbrowse::PACE_NS` on a one-shot deadline. A
catalogue that cannot be read is stated and asked again only when the user
refreshes. Opening an endpoint states that connecting to network shares is
not available on this system (`plans/ZEROCONF.md` Z11 awaits the `smbfs`
service, `plans/SMB.md` SMB9a–SMB9e). The trusted picker composes no network
view.

The slot menu's last row, **Trash** (`AppMenuSymbol::Trash`, beneath a rule
of its own), brings forward the window showing the user's Trash — spending
the slot's activation before any disk is touched — or has the reader make
sure the Trash exists, the slot's one such ask in flight, and opens it once
that lands; one it cannot show is stated in an alert holding no window. With
no home the row is greyed with the reason Go to Trash states.

A volume's row on the slot menu opens a plate of what the user may do to it
(`appbar::push_plate`): **Eject** where `VolumeFacts::ejector` admits them,
and **Title** wherever the one rule lets them retitle it
(`VolumeFacts::retitling_by`: a disk image of theirs, or any device's volume,
whose format takes a title), greyed with the reason for one of theirs not to
be retitled as it is mounted. Its field opens on the title; a commit is checked
by `MountAct::retitle` — an empty title clears it — and carried out on the
mount worker, and one the kernel refuses a device's volume for want of the
authority asks an administrator through the desktop's prompt
(`SystemTask::Retitle`), as a refused eject of a removable volume does
(`SystemTask::Eject`).

### In-place rename

`F2` renames the selected item in place. The *edit* is modelled in
`lib/browse` (`plans/NEW-FILEMANAGER.md` FM5) so it is host-tested without a
kernel; the `Run` binary supplies only the text editor and the `fs_rename`
seam. Pressing `F2` opens the one shared `lib/controls` `TextField`
(`AGENTS.md` §2.2 — never a browser-private text box) directly over the
selected item's **name** — the list row's name cell, past its icon and well
short of the size and date columns, or the tile's label band under its
picture — pre-filled with the current name and bounded by the kernel's
`FS_NAME_MAX`. That rectangle is `render::selection_name_rect`, read from the
drawn controls' own geometry (`TableRow::cell_text_rect`,
`TileLayout::label_rect`), so the field lands on the text it is editing and
cannot drift from where the renderer put it. Typing edits the name and live-validates it: a name that
breaks a rule or clashes with an existing sibling shows the reason in the
field as you type. `Enter` commits and `Escape` abandons the edit.

However the field opens — `F2`, the menu's **Rename**, New ▸, or a click — it
holds the name as the window shows it (`tairix_browse::rename_text`) and
selects its **stem**: everything before the extension, so typing replaces the
name and keeps the extension; a folder, and a name with no extension, are
selected whole, and a bundle keeps `.app`. A name shown without an ending the
settings hide is edited without it, and the commit puts the ending back
(`tairix_browse::renamed`), the field remembering the endings it opened with
so a settings change meanwhile cannot drop one. A press inside the field places the caret and a drag from it selects;
a press outside commits the name as `Enter` does. An unchanged name closes
the field and the press acts as it would have with none open; a rename that
took closes it and spends the press, since the folder may have re-sorted
under the pointer; a refused name keeps the field open with its reason and
spends the press (`gesture::RenameCommit`).

A click on the **name** of the one selected item renames it too
(`plans/FILES-INTERACTION.md` FI17). The press arms a `gesture::RenameArm`
only when it lands on the drawn name (`render::entry_name_target`) of the
item already chosen alone, in a window that held the keyboard before it —
the session reports a window coming forward and then delivers the press that
brought it, so that press never arms (`gesture::Keyboard`), and it reports
every other move of the keyboard — a raise from the icon bar, a popup, a
closed window — before the next input. The field opens
the desktop's double-click interval after the release, the first moment the
click can no longer pair into an activation; the deadline is folded into the
loop's one parked wait beside the marquee's step, so nothing polls, and is
checked on the turns that serve a running copy or delete too; opening it
repaints the item and its field. A drag, a
second press, a key, a scroll, another button, or the window losing the
keyboard lets the arm go; a listing change carries it with its item, and a
replaced listing drops it.

The typed name is spelled through the one shared `tairix_path::validate_file_name`
rule (the same rule the browser's path components go through, `AGENTS.md`
§2.2): non-empty, not `.`/`..`, no `/`, no control character or `:`, within
the name bound. A rename to the current name is a no-op that touches neither
the VFS nor the view. A commit that survives validation is prepared by
`Browser::prepare_rename`, which builds the two absolute paths, and the move
itself — an `fs_rename` **under the launching user's own identity, no new
capability**, gated by the per-inode owner/mode/ACL model exactly as from the
shell — runs on the reader serving its volume, never on the event loop that owes
the user a frame: the editor stays open until the answer lands, taking no
input and letting no other rename open meanwhile, and `Browser::finish_rename`
applies it. With no reader thread the move runs where it is asked, slower but
never wrong. The whole operation is transactional and fail-closed — the name
is validated before any syscall, and a VFS refusal (a permission denial, a
read-only mount, a lost race) leaves the listing untouched and states the
kernel's reason in the field (`AGENTS.md` §2.24, §5.4), never a silent or
fabricated success. The move asks the kernel to refuse, not replace, an
occupied name (`RenameFlags::NO_REPLACE`): the listing the name was checked
against may be stale, and only the volume knows its own matching rule — on
a FAT or FileCore volume `B.TXT` is the sibling `b.txt` — so the kernel's
refusal is reported as the same clash the field shows for an exact match,
while a change of letter case alone renames the item itself. On success the directory is re-listed and the selection
follows the entry to its new name. The trusted file picker composes the same
`Browser` and simply never calls the write path, so it stays read-only
(`plans/CAPABILITY_USE.md` CU6).

### The trusted picker opens among the user's files

The desktop session's trusted file picker (the CU6 delegation UI,
`plans/APPWIN.md` AW5) opens where a bare file-manager window does, at the
logged-in user's `Home` folder: the session parses its `HOME` (exported by
login) through the shared `vfs::components_from_absolute_path` and starts at
the first of `bare_open_places`. A start that is refused, at once or when its
pending listing lands, climbs to the nearest folder above it that lists; an
unset or malformed `HOME` starts at `/`, and only a refused root refuses the
pick. The read-only picker composes the same `Browser`, starting elsewhere.

Opening a file into a viewer through this picker works as follows
(`plans/NEW-FILEMANAGER.md` FM9-b): the session launches `view`, which (handed
no document) asks the picker, the picker opens at `/Users/root/Home`, a click on the
planted document row concludes the pick, and the session delegates the chosen
file to `view` through the CU6 one-shot `fd_grant` / `fd_redeem` — `view` then
reads exactly that one file with no filesystem capability of its own.

**Coverage: host-proven and guest-proven.** The kernel delegation path (mint,
the instance gate, one-shot redemption, the grantor-identity re-check) and the
picker's own model are unit-tested on the host, and the
`filepick-qemu-aarch64` vertical drives the whole click-through on a running
kernel: it launches `view` from the program library, waits for the session's
own `PICKER_SHOWN` record, clicks the planted document's row, and passes only
on a `SyscallInvoked` `sc=fd_grant` from `comm=desktop` followed by
`sc=fd_redeem` from `comm=view`. The planted document is a text file, which a
picture viewer states it cannot draw — the claim the run makes is which
principal delegated to which, and a refusal reads it just as a render would.
The `filepicks-qemu-aarch64` vertical holds two such pickers up at once, one
for each of two viewer windows, and concludes each on its own.

Its sibling, the `handover-qemu-aarch64` vertical, drives the **three**-principal
route the file manager uses (`plans/VIEW.md`): with `view` already running and
holding no window, activating a planted picture in a file-manager window makes
the *manager* open the file under the user's identity and mint a delegation for
it *to the session*, the session redeem that delegation and grant the same
authority on to the live instance, and the viewer redeem what arrives and open
a window for it. Its PASS is two complete relays of `comm=files sc=fd_grant`,
`comm=desktop sc=fd_redeem`, `comm=desktop sc=fd_grant`, `comm=view
sc=fd_redeem` in that order, the viewer's two redeems required to come from the
same kernel-attested task — so one process took both documents and opened a
window for each, which is the single-instance funnel doing its job rather than
a second viewer being started. Each latched step prints its own marker, so a
failing run names the hop that was missing.

The activation is the item's own context-menu *Open* row, which runs the
manager's same `activate`: two single presses, each gated on a witness the
emitting side states for itself, where the drawn plate is the only statement
anywhere that the press reached an entry — no audit record names a pointer
action. The viewer's window opens over the manager's, so each later activation
first presses the manager's slot, which asks for the folder that window shows
and so raises it, and the item press waits on `WINDOW_RAISED`. The
*double-click* path to `activate` is host-tested where it is decided rather
than stated by this run (`plans/OPEN-DEFECTS.md` D132).

Attributing each half to the principal the kernel says made the call is what
makes the run a statement about a hand-off *between* two processes rather than
about one process touching its own descriptor, and requiring that order rules
out a redemption that could not have come from this pick. Removing the
pick-click makes the run fail with the Viewer launched and the picker on screen
but no delegation at all, so the witness is caused by the gesture rather than by
the launch.

The pick-click waits on `PICKER_SHOWN` because nothing earlier is honest: the
picker is a window the session owns, so the window channel says nothing about
its pixels; the requesting application learns only that its `PickFile` was
*accepted*; and the listing is read on a worker, so acceptance is not yet a row
to click.

### Multi-selection and the clipboard model

The management verbs — cut, copy, move, delete — act on a *set* of entries,
not just the focus cursor. That set and the cut/copy clipboard are modelled
purely in `lib/browse` (`plans/NEW-FILEMANAGER.md` FM7), host-tested without a
kernel exactly as the rename and activation models are; the app carries a plan
out through the shared engine (`lib/fscopy`).

`select::Selection` is the per-listing set of marked entries plus the anchor a
range extension grows from. A listing opens with **nothing selected**: the
focus cursor rests on the first entry without choosing it, and the first arrow
key selects the entry it rests on. `Browser` drives the set with the familiar
gestures: a plain click or unmodified keyboard move selects one entry
(`select`), a `Ctrl`-click toggles one (`toggle_selection`), a `Shift`-click
selects the contiguous range from the anchor (`extend_selection_to`), Select
All (`select_all`, `Ctrl+A` or the menu's **Select All**) marks everything,
Clear Selection (`Ctrl+Shift+A` or the menu) empties it, and a press on the
listing's own ground clears it unless `Ctrl` or `Shift` is held. The ground is
everything outside the tiles' **bodies** (`render::entry_body`, a tile's
picture and its name's drawn lines), so there is always room between items to
start a band. A plain press on an entry already
among several selected keeps them all, so a drag carries the whole selection,
and selects that entry alone only when released without dragging; a
right-click inside the selection keeps it too. Each operation bounds-checks its
index against the live listing and fails closed (`BrowseError::NoSuchEntry`)
rather than marking a phantom row. Every selected entry is drawn selected, in
both views. Because the members are indices into the current listing, a
navigation clears the selection, while a refresh, a re-sort or a reported
change carries it with the entries it named, so it can never point at a stale
row.

A drag that starts on the listing's ground draws a **band**
(`lib/browse::marquee`, `plans/FILES-INTERACTION.md` FI8) once it passes the
drag slop: every entry any part of which the band covers is selected as it
grows, and released as it shrinks unless the band began with it (a press with
`Ctrl` or `Shift` keeps the selection, so the band adds to it). The band's
anchor is held in layout coordinates, so the listing scrolling under it grows
it. Which entries it covers is arithmetic over the view's lines and slots, and
a sweep visits only the entries entering or leaving the band, so it costs what
changes rather than what it covers; a tile along its edge has its name laid out
once while it stays there, not on every pointer sample. Held in the strip at either end of the item
area, the band scrolls the listing — faster the deeper it is, by the elapsed
time at that speed so a late wake loses no travel — paced by a one-shot
deadline on the loop's park that is armed only while a step is due; there is no
periodic timer. Release ends the band; `Escape` takes back what it selected.
While it is live the listing is held, so a reported change waits for it.

The verbs that act on one entry — Open, Rename, Get Info…, Open With… — act on
the **chosen** entry, `Browser::chosen_index`: the one entry selected, or none
when nothing or several are, so the context menu states "several items
selected" rather than picking one. Cut, copy and delete act on the whole set.

`Browser::clipboard(op)` captures the selected entries' absolute component
paths onto a `clipboard::Clipboard` for a `Copy` or a `Cut` (`None` when
nothing is selected, so "paste" is simply unavailable rather than a silent
no-op). Because it holds absolute paths, the clipboard stays valid after the
user navigates to the directory they want to paste into. `plan_paste(clipboard,
target)` then resolves each source to a destination under the target directory
and is **fail closed** (`AGENTS.md` §5.4): a target that is one of the moved
items or lies inside it is refused as `PasteError::WouldRecurse` — an exact
root-first component-prefix test, so `/a/b` is inside `/a` but `/ab` is not —
and a paste back into an item's own directory is not silently applied but
flagged (`PasteItem::overwrites_source`) for the app to confirm or to give the
copy a new name (`AGENTS.md` §2.24). The engine only names *what* would move
where and *why a paste is refused*; the app carries each item out as an
operation of the shared engine under the launching user's own identity, so
composing the model grants no authority and the trusted picker never builds a
clipboard. Each item is captured as `Listed` — its path and the node the
listing showed there — so a name that has come to hold another node by the
time the item is carried out is refused, not carried.

Given a `plan_paste` result, `execute::paste_strategy(op, source, dest)` states
*how* each item will be carried out from the clipboard operation and the two
items' `execute::VolumeId`s (the 16-byte `fs_stat` volume identity): a `Copy`
always streams, a `Cut` within one volume is a single `Rename`, and a `Cut`
across volumes is a `CopyThenDelete` — the same `st_dev` decision `mv` makes,
which a paste's count reads to tell an item a move renames, carrying nothing,
from one it copies. Each item is then one operation of the shared engine
([`tairix-fscopy`](../lib/fscopy.md)), carried out a bounded unit at a time — one
entry acted on or one chunk of a file's bytes — so a large copy holds no
unbounded buffer, never spins and stays cancellable between units. Every entry
is reached by name from a folder the operation holds, never by a joined path,
so a folder swapped for a link mid-paste leads it nowhere. A file is copied with
its holes, then its extended attributes and its times, as nearly as the
destination holds them; a folder takes its times once its entries are in. What a paste makes takes its source's
mode as `cp` gives it — a file its permission bits, a folder its permission and
sticky bits, each less the umask — and a folder is filled holding its owner's
read, write and search, then given its own mode, through the handle the
operation holds on it, once the item is copied whole, fails or is cancelled. A
move keeps its source's mode and owner as `mv` does; across volumes the engine
puts the copy on the medium, then removes only what it copied while unchanged,
so a failed copy loses no data and an entry added or changed meanwhile is kept
and named. A name already taken where an item lands is asked about rather than
replaced (*Replace, skip or stop* below). The model does no I/O; the app's operations run
under the launching user's own identity, so the read-only picker never runs one.

### The delete model

Deleting the selection (`plans/NEW-FILEMANAGER.md` FM7b) is modelled purely in
`lib/browse::delete` plus `Browser::plan_delete`, host-proven ahead of the app's
Delete verb exactly as the clipboard and paste-execution models are.
`Browser::plan_delete()` captures the current multi-selection into a
`delete::DeletePlan` (`None` when nothing is selected), one `delete::DeleteTarget`
per marked entry in listing order. Each target carries the entry as `Listed` —
its absolute component path and the node the listing showed there, so a
removal finding another node under the name leaves it alone — and whether it
was listed as directory-backed: a directory *or* a sealed `<Name>.app` bundle,
removed with everything in it, which is what the confirmation warns of. `DeletePlan::new` is
fail closed: an empty selection, or any target naming the filesystem root (an
empty component list), yields no plan rather than one that could remove nothing
or the root itself (`AGENTS.md` §5.4). `DeletePlan::len` and
`DeletePlan::has_directories` are the honest figures a delete confirmation
reports — the count, and whether folders (and their contents) are among the
removals — so the app's `lib/controls` `Dialog` warns truthfully rather than
treating every deletion as a single file (`AGENTS.md` §2.24). The model names
*what* would be removed; the app carries each target out under the launching
user's own identity — ordinary permission-checked VFS calls, no new
capability — so composing the model grants nothing and the read-only picker
never builds a delete plan.

Where the `DeletePlan` names *what* would be removed, the shared engine carries
it out: each target is one removal operation of `tairix-fscopy`, which removes a
folder's entries before the folder, each reached by name from a folder it holds,
a link as the link it is, and each only while it is the node its listing read —
an entry put in its place meanwhile is kept, and the removal says so. It
holds its place between units, so the app may cancel or be preempted between any
two and resume without repeating or skipping work; what it has removed is
counted in its report, which the progress window shows against the whole a
preparing pass counted (`Survey`). `cp`, `mv` and `rm` reach a tree through the
same tree seam, so there is no second removal walk. The model does no I/O; the
app's operations run under the launching user's own identity, so the read-only
picker never runs one.

The Delete verb is wired in the `files.app` `Run` binary. Pressing `Delete` on
a selection asks first, in an alert of its own window that the desktop draws
(the session's alert service): the question is the shared
`render::delete_alert`, built from the captured `DeletePlan`, so the headline
names a single target or reports the honest count, and the detail warns that
folders (and their contents) are removed when the plan includes a directory.
The default answer is the recoverable **Move to Trash** where Trash serves the
selection; an irreversible **Delete Permanently** is never the answer `Enter`
gives. The alert holds the window it was asked about until it is answered:
`Escape` cancels, and the answer reaches the window as `AlertClosed`. On
confirm a *recoverable* removal is a move to Trash (the
move-to-Trash section below); this paragraph describes the *permanent* removal
the app falls back to when Trash is unavailable or cross-volume. Each target is
removed by the shared engine, each node unlinked depth-first by name from the
folder holding it, under the launching user's own identity, no new capability. The removal is bounded and fail closed:
the first refused read or unlink stops it, states the reason in the window
naming the item and the volume's own answer (fail loud, `AGENTS.md` §2.24), and
leaves whatever was already removed removed rather than a fabricated success;
the view is then re-listed so a partial removal is shown honestly (`AGENTS.md`
§5.4). Only the file manager builds and drives this
— the read-only picker never deletes.

A long removal — and a long copy/paste — shows **progress** and can be
**cancelled**, and none of it runs on the window's loop. The confirmed operation
is handed to an **operations worker**, a thread of its own beside the readers
so a long copy never holds a listing up, which carries it out one bounded unit
at a time — one directory read, one unlink, one `fs_mkdir`, one copy chunk, or
one rename. Each operation has a **progress window of its own**: a modeless
dialog of the folder window that asked for it, so the folder goes on being
browsed, and a window may have several running at once. Operations touching one
volume run one after another in the order they were asked
(`operations::OperationDesk`, a host-tested desk holding a fixed number waiting
and keyed by each operation's progress window): two copies over one disk finish
no sooner side by side, so one waits behind any asked before it that touches
one of its volumes — the source's, or where it lands — and its window says it
waits. One touching none of theirs starts at once on a worker of its own, so a
copy onto a failing stick holds up no delete on the local disk; an operation
never overtakes an earlier one on a volume they share, so a stream of later ones
cannot keep it waiting. Before a delete or a paste begins, the worker **counts its whole**
(`lib/browse::Survey`): one look at a source or one directory listing a unit,
totalling every item and the bytes of every file a copy streams, so the bar is
a share of a counted whole and reaches the end as the work does; a tree it
cannot count in full leaves the window stating what is done and no share. The
worker posts its reading — what is done, the whole, and the item in hand — after
each unit and checks for a cancel between units; the loop parks as usual, wakes
on the worker's answer, and shows a new reading at most once a desktop frame,
holding the next until then rather than waking per unit (`AGENTS.md` §2.23,
§28). An answer reaches only the
operation it belongs to: closing a folder window closes its progress windows
and cancels their operations, and their answers are dropped. A
machine that refuses the thread carries an operation out on the loop to its
end — slower, but cancelled at a unit's end and never wrong. A single `Job` carries a
`Removal` (a delete), a `TrashRun` (a move to Trash) or a `Paste` (a copy/move),
the first and last an engine operation per item, so all three run through one
path (`AGENTS.md` §2.2). The
progress window shows the shared `lib/browse::progress` model (`ProgressModel`
— the operation, what it acts on and where to, what is done of what whole, the
item in hand, a smoothed rate, whether it waits, and a *latched* cancel) drawn
across its client by `render::draw_progress_window` at
`render::progress_window_extent`: the headline ("Copying “Photos” to
“Backup”"), the item in hand, the window's own `Progress` bar — busy while it
prepares, a share of the whole once counted, still while it waits — and the
figures ("12.3 MiB of 45.6 MiB · 2.1 MiB/s · about 15 seconds left", the rate
and time left once its readings have held for two seconds; "Removing the
originals…" while a move across volumes removes what it carried, which the
bar, measuring what is carried, does not count) beside a Cancel `Button`. A
completed operation's window stays until its bar has filled and been seen,
then closes, while its folder is read again at once. The bar moves on the window's clock only while the window is on show,
and each frame of it repaints the bar alone. Its band names the operation
after the application's attested name. `render::progress_cancel_at` mirrors the
button geometry so a click resolves to exactly the drawn Cancel (fail closed
off it, `AGENTS.md` §2.2, §5.4); what each event to the window asks of its
operation is the host-testable `userland/apps/files/src/operation.rs`
`progress_control`. Nothing filters the folder window's own input for an
operation. One whose progress window the desktop will not open is not begun,
since it would have no Cancel, and the refusal is stated in the folder's
window. A cancel is latched and stops the walk at the next unit boundary —
never mid-node, and never mid-chunk — and a completed or cancelled/refused run
alike re-lists so what actually remains is shown honestly. A copy cancelled or
stopped part-way through a file removes that destination file, which it created
exclusively, rather than leaving it half-written — but only while its name
still names that file, so a file another program has put there since is left
alone — and gives the folders it made their modes. A run a refusal stopped states
why in the window, in a notice naming the item and the volume's own answer —
"its volume is read-only" is told apart from "it may not be moved". A
cross-volume move removes its originals within its own operation, by the
engine's one removal, so a move's cleanup and an interactive delete share one
removal definition (`AGENTS.md` §2.2).

### The move-to-Trash model

A delete should be reversible when that costs nothing (`AGENTS.md` §2.24). The
`lib/browse::trash` model (`plans/NEW-FILEMANAGER.md` FM10) is the pure decision
behind that recoverable delete, host-proven ahead of the app wiring exactly as
the delete and paste-execution models landed ahead of their verbs.
`trash_strategy` decides, from the item's and the user's Trash directory's
`execute::VolumeId`s, whether the removal can be a cheap `TrashStrategy::Move` —
a single same-volume rename that carries the item into Trash intact,
recoverable until the user empties it — or must fall back to the irreversible
`TrashStrategy::Unlink`, the permanent delete's removal, when the item lives on
a different volume from Trash (a rename cannot span a volume boundary, exactly
as `mv` decides from `st_dev`). It is the same volume identity
`execute::paste_strategy` compares, so the two decisions share one definition
(`AGENTS.md` §2.2). `trash_dest_path` resolves a collision-free home *inside*
the Trash directory: the original leaf name when it is free, otherwise the
smallest ` (n)` disambiguation inserted before the extension (`notes (2).txt`),
reusing the one shared `icon` extension split so a disambiguation lands before
the same extension the icon and "Open With…" classifiers recognise. It never
overwrites an existing trashed item (`AGENTS.md` §2.24) and is fail closed: it
refuses a Trash directory that names the root (`RootTrash`), an invalid original
name (`InvalidName`), a disambiguation past the per-name length limit
(`TooLong`), and a search that exhausts the fixed `MAX_TRASH_NAME_ATTEMPTS`
bound (`NoFreeName`, `AGENTS.md` §5.4, §24.4). The model touches no filesystem
and holds no authority — the app performs the stat and the rename under the
launching user's own identity, no new capability — so composing it grants
nothing and the read-only picker never runs it.

The **move-to-Trash verb** (`plans/NEW-FILEMANAGER.md` FM10b) is wired into the
confirmed-delete path in the `files.app` `Run` binary. Because a selection lives
in one directory — hence on one volume — a whole delete plan is uniform, so the
app decides one disposition for it *before* asking, and the question's wording
matches exactly what a confirmed delete will do. `begin_delete` resolves the user's home from the `HOME` the session
exported (the same source the trusted picker starts at), spells the fixed
`Library/Trash` subtree with the shared `trash::trash_dir` (one definition, so
the app and its QEMU witness agree on where a trashed item lands, `AGENTS.md`
§2.2), ensures that directory exists (`fs_mkdir` of `Library` then `Trash` under
the user's own identity), and — when the Trash and every target share a volume —
resolves each target's collision-free `trash_dest_path`. If all of that holds
the removal is a recoverable **move to Trash**: the question
`render::delete_alert` builds for `trash::DeleteDisposition::Trash` is a desktop
alert whose default answer is *Move to Trash* and which says the items can be
restored, and on that answer the app hands a `Job::Trash` to the operations
worker, which moves each target to its captured Trash destination as one move
of the shared engine — a single rename on the Trash's volume, made only while
the name holds the node the listing showed — as a delete or paste is carried
out (`ProgressOp::Trash`), so even a large selection stays responsive and
cancellable (`AGENTS.md` §2.23). Whether the removal can be a
move to Trash is asked of the reader when Delete is pressed, and the
confirmation opens worded for what its answer found. Anything
that makes the move impossible — an unset or root `HOME`, a Trash directory that
cannot be created or stat'd, or a cross-volume target (a mounted volume under
the current directory) — falls back, fail closed, to the irreversible
removal, and the question is asked with
`DeleteDisposition::Permanent` (a warning whose destructive *Delete
Permanently* is never the `Enter` answer, and "cannot be undone"), so the user is never promised a recovery the removal will not honour.
Every step is the launching user's own §5.3-checked call — **no new
capability**, no ambient authority.

The **empty-Trash model** (`plans/NEW-FILEMANAGER.md` FM11a) is the irreversible
counterpart of the move above — now that the move fills the Trash, permanently
emptying it is no longer speculative surface (`AGENTS.md` §2.4).
`trash::empty_trash_plan` turns an `fs_readdir` of the Trash directory into a
`delete::DeletePlan` over its *contents* — never the Trash directory itself, so
emptying leaves the now-empty folder in place — carried out by the same
recursive removal a permanent delete already uses, so there is no second
removal engine (`AGENTS.md` §2.2). Emptying is always permanent, so the app
confirms it with `DeleteDisposition::Permanent`. It returns nothing to do for an
already-empty Trash (a no-op the app simply does not offer, not an error) and is
fail closed: a root Trash directory (`RootTrash`) or an invalid child leaf
(`InvalidName`) refuses the whole empty rather than remove outside Trash or
silently skip an item (`AGENTS.md` §5.4). Like the move, it touches no
filesystem and holds no authority — the app drives the plan with its own
`fs_readdir`/`fs_unlink` under the launching user's identity — so composing it
grants nothing and the read-only picker never builds one.

The **empty-Trash verb and the Trash view** (`plans/NEW-FILEMANAGER.md` FM11b)
are wired into the `files.app` `Run` binary through two manager-only toolbar
tools (see the frame model above), which the file manager hands to `render` and
the read-only picker never draws. **Go to Trash** (`ManagerTool::Trash`) is the
navigable Trash location: it resolves the user's home from `HOME`, ensures the
`Library/Trash` subtree exists (the shared `trash::trash_dir`, one definition,
`AGENTS.md` §2.2), and navigates the browser there with `Browser::navigate_to`
so the Trash's contents are shown like any other directory. **Empty Trash**
(`ManagerTool::EmptyTrash`) renders disabled — muted, never hidden — unless the
current directory *is* the user's Trash and it is non-empty (a `ManagerToolModel`
the app computes from `HOME`, since the engine does not know it); when it is
enabled, clicking it builds `trash::empty_trash_plan` from the listing the
window shows, asks the `DeleteDisposition::Permanent` question, and — on its
destructive answer — hands the plan to the operations worker an ordinary
delete uses (`ProgressOp::Delete`), under the launching user's own identity (no
new capability). A stale click recomputes
the Trash location and refuses to empty anything else (fail closed, `AGENTS.md`
§5.4).

The flow is host-tested: `lib/browse` proves the plan empties every child and
never the Trash itself, refuses a root Trash, and asks the question with the
honest count and folder warning; `files.app` proves the question opens only over
the Trash listing it read. The autoload QEMU vertical does not drive the file
manager's stages.

For the file manager to find the user's Trash, the desktop session hands its
launched apps the **user environment** login exported. Plain `spawn` gives a
child an empty environment; the session's `spawn_app` helper instead launches
the file manager, terminal, and viewer with `spawn_with`, forwarding its own
environment (so `HOME`, `LANG`, … are inherited exactly as a login shell's
children inherit them) under the session's attested credential and console —
the environment is data and carries no authority (`AGENTS.md` §4, §5.4).

### The cut / copy / paste verbs

The clipboard verbs (`plans/NEW-FILEMANAGER.md` FM7b) are wired in the
`files.app` `Run` binary on top of the FM7a/FM7b engine models above. The app
holds one `clipboard::Clipboard` in its overlay state, captured by
**`Ctrl+X`** (a move clipboard) or **`Ctrl+C`** (a copy clipboard) from the
current selection (`Browser::clipboard(op)`); with nothing selected the verb is
simply unavailable (fail closed). Because the clipboard holds absolute paths it
survives navigating to the paste target. **`Ctrl+V`** pastes it into the
current directory: `plan_paste` validates the plan (a paste of a folder into
itself is refused outright and nothing is enqueued), and the plan is handed to
the operations worker as a `Paste` (see the progress + cancel description
above), whose count reads the destination directory's `execute::VolumeId` first,
so a large copy never freezes the window. Every item runs under the launching
user's own identity — **no new capability**, every operation an ordinary
§5.3-checked VFS call the user could perform themselves — as one operation of
the shared engine: a same-volume move is one `fs_rename`, a cross-volume move a
copy whose originals the same operation removes once the copy is whole and on
the medium, and a copy streams, a file or a directory (or sealed `.app` bundle)
alike, through one reused buffer of at most a chunk, so a copy of any size holds
no unbounded buffer and never spins (`AGENTS.md` §2.23, §26.6). Every file and
directory the paste makes carries its source's extended attributes, and its
times as nearly as the destination holds them; attributes a destination cannot
keep are gathered across the paste and, once it ends,
stated in one warning alert over the folder window ("Not every attribute was
kept") and on `stderr`, the paste itself still complete. It is bounded and
fail closed: the first refused operation stops the paste, states the reason in
the window naming the item (fail loud, `AGENTS.md` §2.24), and leaves whatever
already landed in place rather than a fabricated success (`AGENTS.md` §5.4); the
view is then re-listed so a partial paste is shown honestly. Initiating a `Cut`
paste clears the clipboard (its sources are being moved, so re-pasting the same
cut would name items that are gone); a `Copy` keeps it for another paste. An
item of the same name already there is never clobbered unasked — the operation
asks (*Replace, skip or stop* below) — and a `Copy` back into an item's own
directory is refused rather than silently duplicating a file onto itself
(`AGENTS.md` §2.24). Only the file manager builds and drives this; the
read-only picker never pastes.

### Replace, skip or stop

A paste or a drop meeting a name already taken — in a folder window or on the
desktop, a copy or a move — asks, in the operation's own progress window rather
than a second one: **Replace** (**Merge** where a folder meets a folder),
**Skip** and **Stop**, and **Do the same for every file that already exists**
(**…every folder…** where a folder meets a folder).
They are `lib/controls` controls (`render::ClashPanel`), which the window grows
to show (`render::progress_window_extent`) and shrinks back from once answered.
A question brings its window forward where the app holds the front; where it
does not, the session refuses the raise and the question waits in place without
taking the keyboard from the user's work. The keyboard rests on **Skip**, the
default: `Tab` and `Shift+Tab` move it
between the box and the choices, `Enter` takes the choice it rests on (**Skip**
from the box), `Space` ticks the box, and `Escape` is **Stop**, which cancels as
**Cancel** does; a click takes a choice once it is released over it. What each
event to the window asks is the host-tested `progress_control`.

Each item is one operation of the shared engine under `Taken::Ask`
(`userland/apps/files/src/paste.rs`): a file or link meeting one pauses on the
engine's question, and so does the item's own folder meeting a folder; merged
into, a folder beneath meeting one merges as its parent did, and each taken
file inside is asked about in turn. A move merges as well — by renames on one
volume, and across two by the copy whose originals then go. An answer for the
rest answers every later question of its own kind unasked — a folder's every
later folder, a file's every later file (`turns::Rest`) — so a merge for the
rest still asks about each taken file inside.

A job that asks holds no worker (`AGENTS.md` §2.23, §28): its unit answers
`Step::Asks`, and the worker parks the job on the operation desk, where it
keeps its volume lanes, so nothing overtakes it on them. The answer reaches the
parked job under the desk's lock, in memory alone, and the job resumes before
any waiting. A cancel, a closed window or the app's teardown hands a parked job
to a worker to stop, which settles what it made; one carried out on the loop is
not stepped while it asks, so the loop parks.

What a transfer left under its target's name — `Report::root`: created,
replaced, merged or skipped — is what the drop onto the desktop is told of the
item (`landing::outcome_of`), so a replaced item stands where it was dropped
and a skipped or merged one moves nothing; an item that stopped is failed.

### The New ▸ model

Creating a folder or a blank document (`plans/FILES-INTERACTION.md` FI10) is
modelled purely in `lib/browse::create` plus `Browser::prepare_entry` and
`Browser::finish_entry`. `validate_new_entry_name` spells the name through the
one shared `tairix_path::validate_file_name` rule and refuses one a sibling
holds (`CreateError::Clash`), both *before* any syscall. `prepare_entry` spells
the absolute path through the same `spell_child` the launch/open targets use,
making nothing; the app has a reader make it under the launching
user's own identity — `fs_mkdir` for a folder, and for a document an `fs_open`
with `CREATE | EXCLUSIVE`, so an existing file is never truncated — and hands
the answer to `finish_entry`. A refusal (a read-only mount, an unwritable
parent, a lost race) leaves the listing as it was and is surfaced as
`CreateError::Refused`. On success, if the view is still where the entry was
made, the directory is re-listed and the selection follows onto the new entry,
ready for its inline rename. The model reads nothing and holds no authority, so the
trusted picker composes the same `Browser` and never calls the write path.

`NewEntry::suggest_name` names the new entry: `New Folder` or
`New <noun>.<extension>` (`New Text Document.txt`), then the first free number
before any extension (`New Folder 2`), in one pass over the listing. A
document type is creatable when its empty file is already a complete document
(`MediaType::blank_noun`: plain text, Markdown, CSV, YAML, TOML, style sheets,
and JavaScript, Rust, Java, Python and shell source — not JSON, XML, HTML or
C, whose empty file is not valid, nor any binary format) and an extension names
it (`BlankDocument`).

New Folder is reachable by the manager-only toolbar tool, `Ctrl+Shift+N`, and
New ▸ Folder; every New ▸ row runs the same `begin_new_entry` in the `Run`
binary, which opens the inline rename on what it made.

The whole New-Folder + inline-rename flow is proven end to end on the
production desktop by the autoload QEMU vertical
(`plans/NEW-FILEMANAGER.md` FM9-a, appended after the AW4 terminal round
trip): the runner refocuses the served files window, descends into
`/Users/root` by coordinate-computed pointer clicks — reconstructing the
browser's own row layout through `render::entry_rect` over the real
listings and the New Folder tool through `render::manager_tool_rect` over the
whole window (the band the toolbar is drawn across), the same layout code the
guest paints with, offset by the window manager's client inset
(`WindowFrame::insets`) so a click lands on the client, not the decoration
(`AGENTS.md` §2.2) — and seat-keyboard `Enter`s, clicks the New Folder tool,
and types a distinct name. The guest's PASS gate latches on the kernel's own
`FsNodeMutated` audit records — `op=mkdir` then `op=rename`, observed after the
terminal round trip so no boot- or login-time directory creation can satisfy
them — so the mkdir and the rename are kernel-attested, under the logged-in
user's own identity, and a refused mutation (`FsMutationDenied`) can never
count (fail closed).

The **confirm-and-remove** flow (`plans/NEW-FILEMANAGER.md` FM9-c) is reached
by right-clicking the selection and choosing **Delete**, which runs the same
`begin_delete` → confirm-dialog → removal path the `Delete` key drives.
Making the right-click reach the app required a compositor fix that makes the
*whole* context menu usable in the desktop: secondary (right) button presses
were being dropped, so `tairix_wm`'s input router now raises+focuses and
delivers a client-area right-press as `InputResponse::SecondaryActivated`, the
desktop session's router forwards it to the window manager, and the session
delivers `WindowEvent::Pointer` `Pressed(Secondary)` to the app — host-tested
in `tairix-wm` and `tairix-desktop-session`.

The earlier note that a scripted right-click "never arrives in the guest" was a
test-harness bug, not an emulator limit, and is now fixed and proven. QEMU's
HMP `mouse_button` help string ("1=L, 2=M, 4=R") is wrong: `hmp_mouse_button`
maps state bit `0x2` to the right button and `0x4` to the middle (the legacy
`MOUSE_EVENT_*` `bmap`). The QEMU test harness (`tools/qemu`) had trusted the
help string and sent a secondary press as bit `0x4`, so QEMU delivered a
*middle*-button event and no OS layer ever saw a right-click.
`MouseButton::mask_bit` now sends `0x2` for the secondary button, and a
dedicated aarch64 vertical
(`tairix-test-pointer-button-virtio-mmio-qemu-aarch64`) proves it: it attaches
a `virtio-mouse-device`, injects a secondary press+release, and asserts the
driver decodes `BTN_RIGHT` (`0x111`), never the middle button (`0x112`) — it
times out with the old mask and passes with the fix.

**No QEMU vertical clicks the file manager's context menu.** The plates are the
desktop's now, so a script that aimed at one would reconstruct the *session's*
chain rather than the app's layout — and the session's chain is already driven
end to end by `tests/integration/menu_qemu_aarch64`, which opens a menu, waits
for the `MENU_SHOWN` record that says a plate actually reached the display,
photographs the plate at the rectangle the production chain reports, and clicks
one of its rows. What is left unproven by a host test in the file manager's own
case is the glue that sends the open and matches the answer's id, which is the
same shape that vertical already exercises for the terminal.

### The properties model

The Properties panel (`plans/NEW-FILEMANAGER.md` FM8) shows one selected node's
metadata. That view is modelled purely in `lib/browse::properties`, host-tested
without a kernel exactly as the rename, activation, and clipboard models are;
the drawn panel that paints it is described below.

`Properties::from_stat(name, kind, stat)` turns an entry's name, its browser
`EntryKind`, and the `fs_stat` `FileStat` the app read for it into the
display-ready fields the panel renders: a human kind label (`Folder` / `File` /
`Application` — the `EntryKind` distinguishes a sealed `<Name>.app` bundle from
an ordinary directory — or, for a symbolic link, `Alias to folder` / `Alias to
file` / `Alias to application`, and `Broken alias` when it names nothing
reachable, with `with_target` attaching the spelling the link stores so the
panel can show where it points), the apparent `size` and on-disk `allocated` bytes (both
via the shared `format_size`, never one derived from the other), the raw mode
and its four-digit octal spelling, the ten-character permission string
(`drwxr-xr-x`), the owning uid/gid, and the four `Time64` stamps rendered as
`YYYY-MM-DD HH:MM:SS` through `format_datetime`. Every field comes straight
from `fs_stat`; a stamp the backing does not keep is `Time64::UNIX_EPOCH`,
which renders blank rather than as a fabricated `1970-01-01` wall time
(`AGENTS.md` §21). The permission string is the one shared
`tairix_abi::fs::mode_string` spelling — the same definition `ls -l` renders —
so the two can never disagree on what a mode means (`AGENTS.md` §2.2); the
permission string's leading type indicator reads from the structural
`FileStat::kind`, so a bundle is *labelled* "Application" yet honestly shows a
directory's `d`, and a link labelled "Alias to folder" still shows `l`. The model reads nothing and holds no authority: the app
performs the one capability-checked `fs_stat` under the user's own identity and
hands the result here, so the trusted picker composes the same view.

### The Info window

The closed `render::Field` vocabulary is the one definition of *which* facts
the General section states and how each reads — Kind, a link's stored target,
Size (apparent plus on-disk), and the four timestamps — so the display order,
each label, each value, and which facts a given node shows can never drift
apart. The alias row appears only for a node that stores a target and carries
the spelling the link holds verbatim, which is what explains a broken one. The
facts are a `lib/controls` `FactList` — muted label, right-aligned value,
separated rows. The trusted picker shows no Info window: choosing a file needs
none.

The **file manager's Info window is a window of its own**, titled with the
node's name and `Info`
(`render::draw_properties_window`, opened at `render::properties_window_extent`
and resizable thereafter). Several are open at once, each pinned to its node by
*path*, so the listing behind them may be reloaded or navigated away from
without any of them describing or writing to something else — and the listing
stays usable while they are open, which an in-window modal could not offer.

The client is three bands: an **identity band** naming the subject, a **section
strip**, and the selected section's **body**. There is no second panel header
inside a window that already has a title bar.

- The identity band (`render::Identity`, `render::draw_identity`) draws the
  node's own artwork at 48 logical pixels beside its name in the
  `TextRole::ItemTitle` face, with a muted line stating what it is and how big.
  The artwork resolves through the shared icon cache and the same
  `media_for_named` classifier the listing types its rows with, so a node is
  pictured identically in both places, and it is resolved from the *name*
  alone, so the picture does not change under the reader when the read lands.
  The band is shared with the "Open With…" chooser rather than written twice
  (§2.2).
- The section strip is a `lib/controls` `Tabs` over the closed
  `render::PropertiesTab` vocabulary: **General** (the metadata facts),
  **Permissions** (the mode bits and the owning ids), **Attributes** (the
  extended-attribute store). Which section a field belongs to is the one
  `render::Field::tab` definition, so the strip, the body and the hit-test
  cannot disagree. While the strip holds the keyboard, `Left`/`Right` walk it
  without wrapping past either end, so every section is reachable with no
  pointer.

The three-band frame is resolved from the **client alone**, never from the
node, so which fields a node happens to show can no longer move a control
under the pointer: the single-column layout this replaced pushed every band
below an alias row down a line, so the same click meant different things on a
link and on a plain file. Each section gets the whole body, which is what
removes the crowding that made nine permission checkboxes sit a glyph apart.

`files.app` opens one with **`Alt+Enter`** on the selection or *Get Info…* on
the context menu's item submenu. The node is resolved from the listing that named it —
its path through the shared `Browser::chosen_target_path` spelling — and then
**read off the event loop**: describing a node is one `fs_stat` plus one
`fs_attr_get` per attribute key, both through the one handle that describes it
— a link's own, opened `NO_FOLLOW` — which on a contended volume is a visible stall
rather than a frame (`AGENTS.md` §28.1). The window states that it is reading
until the answer lands, and states a refusal's reason if the node can no longer
be named or described — an answer, not a crash, and never a fabricated summary
(`AGENTS.md` §2.24, §5.4). `render::properties_hit` is the one hit-test over
the whole client, so the precedence between its controls is stated once: the
capability-free permission toggles resolve before the privileged ownership
control, and a press on nothing resolves to nothing. It resolves the strip
before the body it selects, and then only the controls the **selected** section
actually drew — so a press can never reach a toggle on a section the user is
not looking at. It takes the same `PropertiesControls` the draw took — the
ownership gate and any open id editor among them — so a session that may not
reassign an owner resolves nothing on an ownership cell rather than opening an
editor whose commit could only be refused, and a press lands on exactly the
control that was painted.

The keyboard is scoped the same way, through the host-tested
`route::properties_key`. The strip holds the keyboard to begin with: there
`Left`/`Right` walk it and `Escape` closes the window. The **Permissions**
section takes the keyboard on `Down` or `Tab` and hands it back on `Tab` or
`Escape`; while it holds it, the arrows and `Space`/`Enter` are its own (below).
On the **Attributes** section everything but the strip's arrows belongs to its
list and editor. So no key reaches a control the selected section does not
draw.

### A drive's Info window

Get Info… on an entry drawn as a drive opens a window whose strip leads with a
**Drive** section (`render::PropertiesStrip::Drive`), opened on it; the node's
own General, Permissions and Attributes follow, since a mount point is a
directory with an owner and a mode too. The section is drawn from the pure
`tairix_browse::Drive` model, which the window adopts a `DriveSample` into:

- **Title** as a `TextField` holding the volume's title (`Drive::title`),
  editable where the reader may retitle the volume and saying why not
  otherwise. A press, or `Down` or `Tab` from the strip, gives it the keyboard
  (`route::PropertiesKey::Title`); `Return` commits through
  `MountAct::retitle` on the mount worker, as the slot's field does, and
  `Escape` or `Tab` puts the title as read back. What was committed shows until
  a reading says what the volume records; a title is a fact the section
  states, so a retitle lays the section out again.
- **Capacity** as a `lib/controls` `CompositionRing` of used and free with the
  share used in its middle, and the whole and what is available beneath it. A
  format that tracks no fixed capacity says so instead.
- **Activity** as a duplex `Chart`: reads above the axis and writes below, from
  a `DuplexRates` history scaled to the least power of two seating its peak,
  with the latest rates beside the caption. A rate is only ever one device's
  delta over one measured interval, so a first reading, a gap, or another
  device behind the volume adds no point.
- **Facts**: health first, toned by the volume's banded health; then medium,
  filesystem, mount point, source, device name, options, block size, files free,
  a warning when the volume is down to its reserve, and the volume identity.

Every reading rides the reader: the mount table and the ungated per-volume
service counters (`for_each_volume_service`), joined by volume identity, read
once a second while the Drive section shows and never while it does not. A
reading repaints only what it moved — the ring, the trace, or, when the facts
changed, the body — through `render::properties_drive_damage`. When no reader
was granted, each read is made where it is asked and collected exactly as a
worker's would be, so the window never waits for ever.

### Editing permissions

The permission-edit *model* (`plans/NEW-FILEMANAGER.md` FM8b) is
`lib/browse::mode_edit`, host-proven ahead of the drawn permission control
exactly as the properties view model landed ahead of the drawn panel.
`validate_mode` fails closed on any bit above `tairix_abi::fs::FS_MODE_MASK` —
the settable `rwx`/setuid/setgid/sticky word — refusing it rather than masking
it into a lesser mode, so the mode committed is always exactly the one asked
for and never silently a different one (`AGENTS.md` §2.24, §5.4). The file
manager validates the mode *before* it asks the reader to set it, under the
user's own identity — an ordinary permission-checked VFS call, no new
capability (`AGENTS.md` §4, §5.3). Every change the window makes — a mode, an
owner, an attribute — reaches the name itself through a handle that follows no
link, and only while the name holds the node the window described
(`change::make`): a link's own mode is changed, never its target's, and a name
that holds another node now is refused as no longer what the window showed,
which the window then reads afresh. A VFS
refusal (the user does not own the node, a read-only mount, a lost race) leaves
the node's mode exactly as it was, and the app words the kernel's own answer for
an honest in-UI one (`AGENTS.md` §2.24). The model reads nothing and holds
no authority, so the trusted picker never calls the write path.

### The drawn permission control

The Permissions section is composed of the shared form family
([`lib/controls`](../lib/controls.md), `FieldGroup`/`FieldRow`) and carries no
layout of its own: two groups stacked down the body by the shared plate column
(`tairix_controls::stack`). **ACCESS** holds the node's symbolic and octal mode
as a read-only `Reading` row, then one row per class — `Owner`, `Group`,
`Other` — whose slot is a `FlagSet` of three labelled `Checkbox`es, `Read`,
`Write` and `Execute`, reflecting the current mode. **OWNERSHIP** holds the two
owning ids (below). Every control in the section lines up in one column, the
width a class's flags need, so neither a node's reading nor an open id editor
can move one. `render::PERMISSION_BITS` and `permission_cells` are the one
definition of which of the nine owner/group/other bits each flag carries, and
the `Permission` arm of `render::properties_hit` returns the bit a click flips
(and nothing off a flag, fail closed). The paint, the hit-test and the keyboard
all read the one placement (`render::PermsSection`), so a click always lands
on the box it depicts (§2.2). Only the file manager's window draws it.

The window keeps its composed section (`render::PermsPanel`, reached through
`SectionsShown`) and composes it again only when what it shows changes: the
node's type, mode and owning ids, the ownership gate, the open id editor and
the keyboard cursor. A pointer moving over the window, a press and a repaint
therefore read the kept section rather than building one each; a key, which
moves the section's own focus, drops it to be composed afresh.

The window opens wide enough to seat every flag whole: its width is the larger
of its own floor and the access group's `natural_width`, so a wider type ladder
is seated rather than cut. A window dragged narrower keeps every box and elides
the labels through the checkbox's own mark. One dragged shorter than a section
keeps the section at its natural height and scrolls it through the body, a bar
beside it: the wheel (`properties_scroll_wheel`) and the bar
(`properties_scroll_pointer`) move it, a key that moves a cursor reveals the row
it lands on (`properties_reveal`), and a press lands only on what the scroll
shows. The General facts and the attribute list scroll the same way; each
window holds one `ScrollColumn`, and a section switch starts the new section at
its top.

The keyboard reaches every control the pointer does. Once the section holds
it, `Up`/`Down` walk the rows and carry from one group into the next,
`Left`/`Right` walk an access row's flags — keeping the column as the cursor
moves between classes — and `Space`/`Enter` toggle the flag, or open the
ownership cell, the cursor rests on. `render::properties_permissions_key`
resolves that key to the same `PropertiesTarget` a press on the control is, so
the window acts on both through one path; the cursor itself is
`render::PermsCursor`, carried in `PropertiesView` beside the section's scroll.

A primary-button press on a toggle flips only that `rwx` bit — preserving the
current setuid/setgid/sticky bits (the settable word masked by `FS_MODE_MASK`,
dropping the non-settable file-type bits `fs_stat` also reports) — and commits
the new mode to the node described, under the user's own identity. On success the
node is re-read, so what the window shows is what the kernel applied rather
than what was asked for, and no further flip is computed until it has been: a
flip of the mode still shown would quietly undo the one before it. A refusal —
the volume's, or a flip asked while the last is still landing — is stated in a
notice over the window, naming why, and leaves both the node's mode and the
shown value exactly as they were (`AGENTS.md` §2.24, §5.4). The setuid/setgid/sticky bits stay visible in the octal and symbolic
spelling and are edited through the `chmod` command — a deliberate scope
boundary for a bloat-free surface, not an omission.

### Editing ownership

The ownership-edit *model* (`plans/NEW-FILEMANAGER.md` FM8b) is
`lib/browse::owner_edit`, host-proven ahead of the drawn ownership control
exactly as the permission-edit model landed ahead of its control. It is
deliberately unlike the other write verbs (rename, mode, mkdir), which are the
user's own per-inode-checked writes needing no new capability: reassigning a
file's **owner** is a privileged operation, so it is gated by a dedicated
capability, `CAP_FS_CHOWN` — the Unix `CAP_CHOWN` analogue, carried by the
administrator ceiling and by nothing an ordinary session holds (`AGENTS.md`
§5.2). The whole authority rule lives kernel-side in the secured VFS behind the
`fs_set_owner` syscall: reassigning the uid, or setting a group the caller is
not a member of, requires `CAP_FS_CHOWN`; otherwise only the node's owner may
change the group, and only to a group they already belong to (the unprivileged
`chgrp`). Any successful change clears the set-user-ID bit (and the
set-group-ID bit of a group-executable node — a set-group-ID directory keeps
it), so a reassigned file can never carry a stale set-*id* escalation, the
standard `chown(2)` safety behaviour.

The engine models none of that policy. `OwnerChange` names *what* to change —
each of `uid`/`gid` is either `None` (leave unchanged) or `Some(id)` (set) —
and `validate_owner` fails closed on a field set to the reserved
`FS_OWNER_UNCHANGED` sentinel as an explicit target, refusing it before any
syscall rather than misreading it as "unchanged". `owner_ids` validates and
maps `None` onto the sentinel, giving the ids the file manager asks the reader
to give the node described under the user's own identity; a VFS refusal — including
the `PermissionDenied` a caller without `CAP_FS_CHOWN` receives — leaves the
ownership exactly as it was and is surfaced as `OwnerError::Refused` for an
honest in-UI answer (`AGENTS.md` §2.24, §5.4). The model holds no authority, so
the trusted picker never calls the write path.

### The drawn ownership control

The section's **OWNERSHIP** group holds an **Owner** row and a **Group** row,
each carrying its id in its slot. Where the launching user holds `CAP_FS_CHOWN`
— read once from the kernel-attested `self_origin` at start-up — the id is a
pressable plate, so it reads as "press to change this". Where they do not, the
same plates are shown refused: the rows' state is `NeedsCapability`, so they
wear the Authority Mark, the group's footnote says why, and a press or a key on
them resolves to nothing (`AGENTS.md` §2.24). While one is being edited, the
row's slot holds the shared `lib/controls` `TextField` itself, published as
`render::properties_owner_editor_rect` for the host that feeds it keys, and a
press on it leaves the typing alone rather than reopening the editor. The plate
matters: an *idle text field* draws like the live one, so a reader could not
tell whether their keys were landing.

`render::OwnerField` and the `Owner` arm of `render::properties_hit` resolve a
click to exactly the uid or gid cell it edits — one placement serving the drawn
cell and the hit-test (§2.2) — and a click off a cell resolves nothing (fail
closed, §5.4). Like the permission control the write surface is separated by
call site, *and* additionally gated on the runtime capability, since owner
reassignment is privileged. Switching section abandons a half-typed id and hands
the keyboard back to the strip: both belong to the section they are drawn in,
and either left live behind a section the user cannot see would take their
next keystroke.

The editor opens on a click, or on `Space`/`Enter` from the section's keyboard
cursor, pre-filled with the current id and bounded to a
`u32`'s ten digits, live-validates the typed value, and on `Enter` commits to
the node described under the user's own identity (the kernel enforces
`CAP_FS_CHOWN` and the group-membership rule); `Escape` cancels. A non-numeric
or out-of-range id, or a VFS refusal, states its reason in the field and keeps
the editor open, an honest answer rather than a silent or fabricated result
(`AGENTS.md` §2.24, §5.4). On success the node is re-read so the window
reflects the new owner.

### Extended attributes

The Attributes section lists the node's visible extended attributes (the ARXFS
`namespace.name` store, `plans/ARXFS-METADATA.md`) and can set and remove them.
The section is named by its own tab, so it carries no heading of its own; its
`key = value` editor and the *Set* / *Remove* buttons beside it sit on a
control-height band at the foot. The kernel omits keys whose namespace the
caller may not read, so the window only ever sees what it may show: there is no
privileged-namespace surface to build, and `system.*` / `trusted.*` are
invisible rather than refused. Four states are distinguished rather than shown
as one empty list — a volume that stores no attributes says so, a listing that
was refused states its reason, a node that carries none says *none*, and the
`Visible` set is drawn as selectable rows scrolling in the band above the
editor, which stays put; the cursor over them is the shared `RowList`.

Values are opaque bytes, so every one is shown through the shared
`tairix_fsmeta::attr::display_value` escaping (`\xNN` for each character
`tairix_visible::Faithful` escapes — a hidden character, or a mark past its
combining sequence's limits — and each byte of a value that is not UTF-8):
nothing a volume stored reaches a surface raw, and no two values look alike. Clicking a
row loads it into the `key = value` editor for editing in place — and a value
whose bytes a typed line could not reproduce is offered back by key alone, with
the reason stated, rather than lossily rewritten. *Set* applies the line and
*Remove* deletes the cursor row's attribute, both through
`fs_attr_set`/`fs_attr_remove` on a handle opened on the name itself, never
through a link put there since, needing only the `CAP_FS_ACCESS` the app already
holds — the real gate is the node's own write permission. The key is validated
through the shared `tairix_fsmeta::attr::parse_assignment` grammar *before* the
call, so a malformed or unknown-namespace key is refused in the app rather than
travelling to the kernel to be refused there; the kernel still owns every
authorisation (write permission, a writable mount, the fixed size bounds, the
privileged namespaces). A refusal states its reason and leaves the shown value
alone (`AGENTS.md` §2.24), and every applied change re-reads the node, so the
window shows what the kernel stored rather than what was typed (`AGENTS.md`
§28.4).

The on-disk `AttrFlags` (`SYSTEM`, `NO_BACKUP`) are a deliberate, stated
omission: no syscall surfaces them, so the window cannot show them and does not
invent them. Named streams (a `mac.resourcefork`'s content) are likewise staged
future work.

### Resizable window

The file manager opens its window `resizable`, so the window manager presents
it with a live maximize/restore size toggle and a resize grabber (a fixed-size
app is offered neither). On a `WindowEvent::Resized` the `Run` binary re-maps
its zero-copy frame region at the new client size and re-presents; the shared
`lib/browse` renderer lays the toolbar, listing, and scrollbar out to
whatever viewport it is handed, so the content fills the new size with no
per-size layout code. The re-map is fail-closed (`AGENTS.md` §5.4): a fresh
region is allocated and granted and adopted only once the session accepts
`WindowClient::resize`; the old region is released only after adoption, and a
refused or unallocatable resize leaves the current window intact rather than
blanking or crashing. The floor is *declared* on the window create
(`WindowSizing`) and enforced by the window manager, so a drag simply stops
there. It is **derived**, not hand-picked. Its width,
`tairix_browse::win_floor_width(scale, theme)`, is the larger of what a listing
still reads at and what the command toolbar's own tools need across
(`Toolbar::natural_length`), resolved at the desktop's density — the ABI field
is *physical* pixels while every desktop length is authored in logical ones.
That is what keeps the strip from ever being handed a band too narrow for its
tools: the shared `Toolbar` would then scroll, and a browser view rebuilds its
strip per frame so it holds no offset to scroll with. Its height,
`tairix_browse::browser_floor`, is one whole row of the listing beneath the
bands the window draws (`render::listing_floor_height`) — a line of tiles in
the grid, a row in the list — so a window can be made exactly one row tall,
and the window restates it as the view or its bands change. A Properties
window declares its own (`properties_sizing`). The app must not clamp a
granted size itself: resizing its own window back up while a drag keeps
shrinking makes the two fight once per pointer sample, so an app never answers
a resize with a larger size of its own.

**The window is never taller than its listing.** Its height ceiling is what
the listing, and the places rail beside it, fill at the window's width
(`render::fitted_height`), declared through `tairix_browse::fitted_sizing`:
a drag stops there, a maximize grows no further, and a listing that shrinks —
a file deleted, a wider grid folded into fewer lines — restates it, and the
window manager brings the window down to it. A drag in flight follows the
ceiling as it is restated: narrowing a window folds its grid into more lines
and raises the ceiling, and the same drag can take the window that much
taller. A window opens at the height its
listing fills, up to the ordinary browser height (`manager_opening`, the one
rule a host reconstruction of the window shares), so an empty folder opens a
short window rather than one with a blank band beneath it; the first listing
is read before the window exists, so it opens at that height rather than
shrinking to it. Moving to another folder fits the window afresh as a new one
there would open, never taller than its user made it. A listing still being
read changes nothing until it lands.

**The window is glass.** It is drawn on `MANAGER_WINDOW_GROUND`, the frosted
window ground the Settings and Switchboard windows use: the listing's ground
lets the blurred desktop through, and it asks the compositor for that blur
before its first frame and on every desktop change. What it lays over its
own content — the rename field — and the windows it opens of its own — the
"Open With…" chooser, a progress window, an Info window — keep the opaque
theme (`tairix_theme::Grounds`).

Icon-only buttons size their glyph from the plate itself — the smaller plate
dimension inside its frame, less a small margin proportional to the plate
(`lib/controls` `icon_content_side`) — rather than from the text inset
(`control_inset`, tuned to keep a *line of type* clear of the frame). On the
default 28px control plate the text inset left only a ~6px glyph adrift in the
button (the "tiny icon" defect); the proportional margin instead fills roughly
three-quarters of the plate. This is the one `lib/controls` icon-button paint
path, so every icon-only button across the desktop (the file manager's
navigation and manager-write tools, window controls, the taskbar) benefits
(`AGENTS.md` §2.2).

## Terminal emulator (`tairix-terminal`)

The terminal emulator hosts the system shell and shows its output on a
character-cell screen rendered through the active theme. Like the browser it is
split into a screen **model** and a **renderer**, both driven by an injected
shell I/O seam, so the parsing and rendering logic is testable without a kernel
(`AGENTS.md` §7).

### The shell seam

`ShellSource::read()` returns the bytes the shell has produced since the last
call (an empty read is not an error) and `ShellSource::write(bytes)` forwards
the user's keystrokes. On a running system the seam is
`spawned::StreamShellSource` over the master end of one kernel
pseudo-terminal (`plans/PTY.md`): its slave end is the stdin, stdout *and*
stderr of a shell child the terminal spawned under its own `CAP_PROC_SPAWN`
into a session of its own, wired at spawn through `spawned::shell_wires`
(fd 3 is closed; advisory records are best-effort by contract).
Reads drain one bounded chunk per wait-set wake and surface end-of-stream as
the typed "shell has exited" refusal; writes loop over short writes and fail
closed on a wedged channel. The process-spawn authority lives in the `Run`
binary, behind the seam, not in the screen model.

### The screen model

`Grid` is a `cols`×`rows` rectangle of `lib/vt` `Cell`s — a glyph plus its
folded `Attributes` — with a cursor and a rendition pen. It exposes the
cursor-relative operations a terminal needs: writing a glyph with the pen
(wrapping and scrolling at the edges), the C0 moves, absolute/relative cursor
positioning, the ANSI erase operations, the scroll region and explicit
scrolling, the alternate screen, cursor visibility, the saved cursor, the
window title, and clear.

Above the main screen it keeps a **scrollback**: the lines that scroll off its
top and the rows `ED 2` erases, until `CSI 3 J` forgets them. Each window's
keeps the last lines of output up to the user's limit — the profile's
`scrollback.lines`, 500 unless the Settings window's *Scrollback* slider sets
another, from none to 10,000 — a line wrapped across rows counting once, and
the cells the lines cover held to a widest screen's worth for each line of the
limit so an endless line cannot take more. Neither count moves with the width
a line is laid out at, so narrowing a window never costs history. The limit is
all working set to the reclaim model, read through `shrink_target` at the
pressure band, so memory pressure takes none of it short of severe and all of
it at severe or critical, and every line pushed while a band stands is held to
it; the oldest give way first. The alternate screen keeps none. Each row records
whether its line continues on the next, and an erase or a scroll that takes a
row's start ends the line that continued into it, so a resize **reflows** the
main screen with its scrollback: lines are rejoined and split again at the new
width, a wide glyph wrapping whole, the cursor keeps its place in its line, and
the screen ends at the last row in use — an erased screen counting whole —
taking rows back from the scrollback as the window grows. A resize is asked for
when the window is re-mapped and given when it is next painted, so a burst of
sizes costs one reflow and only a new width lays the scrollback out again;
everything a reflow needs is had first, so one that memory refuses changes
nothing. A **view** scrolls back over the scrollback; output arriving meanwhile
leaves it on the lines it shows, and the renderer paints through it, drawing
the cursor only where the view shows its row (`plans/GUI-TERMINAL.md` §16).

`Parser` is a thin **consumer** of the shared `lib/vt` ANSI/VT/xterm
vocabulary (`plans/CURSES.md` C2): it lets `lib/vt`'s streaming parser turn
shell output bytes into the shared `Op` vocabulary and applies each `Op` to
the grid, so there is exactly one escape-sequence definition in the tree, not
a second divergent one (`AGENTS.md` §2.2). The emulator is xterm-class —
printable text and Unicode, the C0 controls, SGR rendition with the
16/256/truecolour colour models, cursor addressing, the erase operations, the
scroll region (`DECSTBM`), the alternate screen (`?1049`), cursor visibility
(`?25`), the saved cursor (`ESC 7`/`ESC 8`), and the OSC window title — and it
honestly advertises `xterm-256color` because every capability that name
implies is really parsed (the compiled-in capability database is the next
`plans/CURSES.md` stage, `lib/termcap`). Because `lib/vt`'s parser is total, an
unrecognised, oversized, or malformed sequence is consumed without disturbing
the screen, so an unfamiliar stream degrades to dropped control rather than a
corrupted display or a panic (`AGENTS.md` §2.9).

`Terminal` ties the grid, the parser, and the seam together: `pump` reads the
shell's output and applies it to the screen, and `send` / `send_str` forward
input. The terminal never echoes input itself — echo, line editing, and job
control are the shell's responsibility, exactly as on a real tty — and a
failing seam call surfaces the boundary `Errno` while leaving the screen
unchanged (`AGENTS.md` §5.4).

The bell (`^G`) is a sound, never a flash: the parser records that it rang
(`Terminal::take_bell`), and once a batch of the shell's output is applied the
app cues `Bell` through [`soundd`](../userland/soundd.md), so a burst of bells
is one sound. The cue is posted and its answer collected from the window
loop's own wait-set; the loop never waits on it.

Because "echo, line editing, and job control are the shell's responsibility"
presumes a real tty *between* the emulator and the shell, the correct shell
channel is a **pseudo-terminal** whose slave carries the kernel's tty line
discipline (local echo, cooked line editing, `CR`/`LF`→`CR LF` on both
directions, `Ctrl-C`/`Ctrl-Z` job control), reusing the same discipline the
hardware console runs — never a second copy (`AGENTS.md` §2.2). That pty is
staged in `plans/PTY.md`; the environment-forwarding half (below) has landed.

### The size it opens at

A terminal's natural size is a character count, not a pixel count, so the
window is whatever the conventional 80×25 screen (`layout::COLS` ×
`layout::ROWS`) measures in the face actually being drawn with — the face's
own advance and line height, resolved from the font service at runtime, never
a compile-time constant. The window furniture is allowed for through the one
shared `WindowFrame::insets` definition the compositor decorates with
(`layout::chrome_insets`), so the app and the window manager cannot disagree
about how much room a decorated window needs.

When a display cannot hold that grid, the **text size** gives, never the grid:
`layout::fit_font_size` steps the profile's size down a logical pixel at a
time until the 80×25 screen plus its furniture fits, stopping at
`MIN_FONT_SIZE_PX`. A terminal that quietly dropped to 60 columns would break
every program that lays itself out for 80. The default 14-logical-pixel size
puts the framed window inside a 640×480 display with room left for the
taskbar, and a denser display multiplies it through the desktop scale. The
staged design is `plans/GUI-TERMINAL.md`.

### Rendering

`Screen` owns a `tairix-raster` `Surface` the size of the window's client
area and **keeps it between frames**, using the shared `tairix-font`
monospace family (Inconsolata EX plus the M PLUS 1 Code Japanese, D2Coding
Korean, and Noto Sans Hebrew companions). Hebrew and Yiddish letters,
final forms, punctuation, and marks occupy individual terminal cells;
Japanese and precomposed Hangul full-width bitmaps paint their lead and
continuation cells as one unit, so a continuation-cell background cannot erase
half a glyph.
Each cell is drawn with its own rendition: its
`lib/vt` `Attributes` select the foreground and background, resolved one way
through the user's colour scheme — a `Default` colour takes the scheme's own
foreground / background, the 16 basic colours and the low 16 palette entries
take the scheme's ANSI slots, the 6×6×6 cube and greyscale ramp above them are
the fixed xterm arithmetic no scheme reinterprets, truecolour is used
directly, `reverse` swaps the pair, and `bold` brightens a basic colour. The
visible cursor cell is drawn as the scheme's cursor block. The surface is
rectangular; the compositor places and rounds it through its single
anti-aliased rounded-corner path, so there is no rounding in the app. Every
length saturates so a viewport smaller than the grid paints what fits rather
than panicking.

#### A repaint costs what changed, not a window

`Screen::paint` holds the cells the surface was last painted from and
compares the grid against them, so a frame redraws only the block that
differs and returns it as the rectangle to present. A keystroke costs the
cell it wrote and the two the cursor moved between — a couple of glyph
blits, a couple of cells copied into the shared frame, and a two-cell
damage rectangle for the session to recomposite — rather than re-rendering,
re-converting, and re-presenting the whole window for one character. A wake
that changed nothing presents nothing at all. Two equal cells paint
identically only under the same colours and the same face, so a change that
moves either calls `Screen::invalidate` and the next paint covers the window.
A desktop change can move only the face — a new scale, or a screen the face
no longer fits — since no terminal colour is the desktop's, so a light/dark
switch repaints nothing and keeps the effect stages it had drawn.
A *profile* change calls it only when it moved one of those two: a backdrop
blur the compositor draws behind the window, or a post-processing pass over
the finished frame, leaves every retained cell still true, so a drag of
either of those sliders keeps the diff rather than throwing a screenful away
per sample. A resize needs no such call: the present step reconciles the
picture to the display mode describing the shared frame region, so the two
can never disagree, and reshaping invalidates implicitly.
A damaged block is widened to whole glyphs before it is drawn, so
overwriting the continuation half of a wide glyph repaints its lead cell
too. The equivalence that makes this safe is a unit test: an incremental
repaint must land pixels byte-identical to a fresh whole-window paint of the
same grid, across typing, cursor moves, scrolling, rendition changes,
erases, and wide-glyph clobbering.

### Colour schemes, the profile, and screen effects

`scheme.rs` is the one place a terminal colour comes from: a `ColorScheme` is
the sixteen ANSI slots plus background, foreground, cursor, and cursor text,
and `Painted` resolves the scheme in force once per repaint rather than once
per cell. **System** is the default: the dark theme's own page, text, and
accent (`Palette::DARK`, the palette `Theme::dark` wears) whatever appearance
the desktop is in. Its ground is the *document* role rather than the window
surface: a terminal's grid is a page, and the full-screen editors that draw on
it (`edit`, `vim`) are editing text on it, so it belongs on the same ground an
editable field does. It, **Midnight**, **Phosphor**, **Amber**, **Ember**,
**Contrast**, and **Paper** carry fixed palettes; **Custom** is the user's own,
editable in the settings sheet. No scheme reads the desktop's theme, so a
light/dark switch changes no terminal colour; the Settings window is drawn in
the desktop's theme and follows it.

Everything a user can change is one `Profile`, held in the OS app-data store
and reached through [`tairix-appdata`](../lib/appdata.md). It is private to
this application: the store is gated on the bundle identity the kernel attests,
so no other app the user launches can read or rewrite it — see
[the app-data service](../userland/confd.md).

A save writes only the keys whose value differs from what the store's layers
already imply, so the user's own document holds what they changed rather than a
copy of every default; *Restore defaults* removes those opinions instead of
freezing today's values, so a machine-wide policy or a later shipped default
then applies. A key no layer sets means its documented default; a stored value
the registry refuses leaves that one field at its default and names the key on
`stderr`; and a store the service cannot serve leaves the bundle's shipped
defaults standing, also said on `stderr`. Colours are written as bare `rrggbb`
because the format's comment marker would cut a `#`-prefixed value away.

The settings sheet writes nothing while a control is still moving: a drag is
shown live and saved once it settles, on a worker, one write at a time. The
store's answer applies to every setting the user has not touched since that
write was asked for, so a machine-wide policy still wins where the user is not
editing and an answer landing mid-drag never moves the slider under the
pointer. A *Restore defaults* asked for behind an outstanding write waits for
it rather than being displaced, and a refused write says why on `stderr` and
puts the settings it carried back to what the store holds.

The screen effects are an ordered, typed pipeline (`tairix_crt::Pass`, the
picture tube the PC emulator shares, [`lib/crt`](../lib/crt.md)) rather
than code inlined into the renderer. Translucency is not a pass at all: the default background is filled at the profile's alpha, so the
compositor's own premultiplied blend shows the desktop through while a glyph
stays opaque. Backdrop blur is the compositor's (`set_backdrop_blur`), since
only it can see behind a window. Scan lines, glow, fuzz, phosphor persistence,
and wobble run over the finished frame. **Glow** is halation, the spatial half
of a tube's light to phosphor's temporal half: the light of brightly-driven
pixels spread into their neighbourhood and added back, so bright text carries a
soft halo. Its drive is a pixel's peak channel rather than a luma weighting —
a phosphor driven to full emits as much light whatever its colour, and weighted
red would carry no halo at all — and the spread is the desktop's one separable
box blur (`tairix_raster::box_blur`) run twice, so the falloff is a tent rather
than a box with a visible edge. A knee at half scale is what makes it read as
light off the text rather than a flat wash, and the intensity is a *gain*: at
full strength the halo is brighter than the light it was spread from, which is
what makes a lit glyph bloom rather than merely soften. It is still capped for
the reason the opacity floor exists: a slider must not be able to make text
unreadable. An animated effect is a pure function of a
monotonically increasing `Phase` that the program advances on a one-shot frame
deadline in its wait-set park — whole frames of the desktop's rate, at most
twenty a second — so there is no poll loop, and a terminal with the effects
off never wakes for them at all. Phosphor persistence decays on that clock and
settles: once its trail has faded it asks for no further frame.

A new terminal opens at **80% opacity with the backdrop blurred at half
strength** (`Effects::default`), the five pass effects off. Translucency is
free — it is the alpha the background is filled at, so the compositor's own
blend does the work — and the blur is what makes the window read as frosted
glass rather than as a hole. A screenful of them is affordable because
retention is rationed front to back: what the frost cache's budget reaches is
retained, and a terminal beneath that recomputes only what each frame needs of
its frost (`docs/src/desktop/wm.md`, *Retention is rationed, front to back; a
blur never is*).

The passes run in three retained stages (`tairix_crt::Pipeline`): the displaced
and dimmed picture (wobble, phosphor, scan lines), its glow, and its fuzz. A
frame redraws only what changed — the cells the text diff reports, widened by
the glow's reach, and what a moving pass moves — and presents exactly that, so
a keystroke under glow costs its cell and its halo rather than the window, and
a wake that changed nothing presents nothing (`Look::frame`).
Fuzz moves every pixel at every step and so redraws the window; wobble redraws
the rows whose displacement changed, and phosphor its fading trail until it
settles. The retained screen itself stays clean, so
the next frame's cell diff still describes the text rather than the effect's
own churn. The stages exist only while an effect is on, and their rows are
spread across a worker pool started on first use. Translucency and backdrop
blur are not passes, so a see-through, frosted terminal still types at
cell-diff cost.

### The menu and the settings sheet

A secondary (right) press asks the **desktop** for this window's menu:
*Settings…*, *Larger text*, *Smaller text*, *Actual size*, *Clear screen*, and
*Close*, each with a keyboard shortcut that really works whether or not the
menu is open. The terminal sends a row model and the window-local point it was
handed, and receives one outcome ([Menus](menus.md)); it draws no plate pixel,
never learns where the pointer is inside one, and cannot hold one open. A
refused menu is reported on `stderr` and the terminal carries on with none —
never a fallback to drawing its own.

The settings sheet reports what it changes. The shared controls report the
fields they redraw into a damage sink and report **nothing** for a sample that
leaves a control where it already was, so resting the pointer on one costs no
frame — and a round that *did* report keeps its whole-plate repaint, because a
change the sheet composes above its controls (a switched tab's body) is wider
than the rectangle the control that caused it reports.

*Settings…* opens the one modeless Settings window, built from the shared
Reactive Alloy controls: an **Appearance** tab (the scheme chooser, the text-size
slider, and the custom scheme's twenty colour wells with the shared colour
picker editing the selected one, which shows the well's colour as it was when
it was selected beside it) and an **Effects** tab (one slider per effect). The
picker walks its own parts on Tab before the sheet moves on, takes Escape back
from a drag or typing before the sheet is dismissed, and settles a field it
leaves; a drag or a typed spelling is live, and only its settle is written.
Editing the custom scheme while another is in force repaints no terminal,
since nothing it shows has changed. Every edit clamps
through `Profile::clamp`, re-derives the colours and the face, reshapes the
grid — the pty window size follows, so the shell re-lays-out — and writes the
document.

### The `Run` bundle

`terminal.app`'s entry point reads the user's profile, creates the pty, spawns the user's default
shell (`tairix_users::policy::DEFAULT_SHELL`) forwarding its own **inherited
environment** to the shell (`USER`, `HOME`, `LOGNAME`, `PATH`, `LANG`, …, with
the emulator's own `TERM` replacing any inherited one — the shared,
host-tested `spawned::shell_env` rule), so the shell's prompt and its children
run under the logged-in user's identity and locale instead of the anonymous
`user@host` fallback, exactly as the desktop session forwards the environment
to every app it launches. The child-side pipe ends are closed after the spawn
(so each side observes the other's end-of-file honestly). It then creates and
grants the zero-copy window frame
region, and **parks** on one wait-set with three members — its window-event
mailbox (`Port`), the shell-output pipe's read end (`Stream`, the AW4 kernel
addition: ready on buffered bytes or end-of-stream), and the shell child
(`Child`) — dispatching on the woken member's token, never a poll loop. The
park carries a one-shot frame deadline only while an animated screen effect is
in force. A key press is claimed by an open menu or settings sheet, else by a
terminal accelerator, else encoded through the one shared `lib/keymap` rule
and written to the shell (releases send nothing); shell output is pumped into
the grid as fast as it parses, and a window is presented once the desktop has
answered its last frame (`WindowClient::present_state`) — owed its paint until
`Answer::FrameReturned`, given before the next park — so a stream costs a frame
a desktop frame and never waits on the desktop. The shell exiting closes its
window. The user choosing *Close*, or a `CloseRequested` from the desktop,
closes the window and ends its shell with `Terminate`; the window's child
member stays on the wait-set until the shell is reaped. Each shell anchors a
session of its own inside the terminal's, so the jobs started in a window end
with its shell, and every window's shell ends with the terminal
(`docs/src/architecture/sessions.md`). Every bring-up refusal exits
fail-loud with a reserved code and its reason on `stderr`. The desktop's
program-library popup lists the terminal's catalog entry, which spawns the
bundle (`plans/NEW-TASKBAR.md` T5), and
the autoload QEMU vertical types a real command into the served window at
the seat keyboard, PASSing only on the kernel-attested keyboard → session →
terminal → pipe → shell → spawn round trip.

## Date & Time (`tairix-datetime`)

The `datetime.app` bundle is the machine's Date & Time dialog
(`plans/TIMEZONES.md` TZ6). It is reached from the [taskbar clock's own
menu](taskbar.md#the-clocks-menu) rather than from the program library — its
manifest carries no `library` key, because it is useful only to somebody who
can authenticate an account that may change these settings — and it ends when
its window closes, so the authority it was started with is never left
resident. It has no icon-bar slot (`icon-bar = false`): choosing *Set Date &
Time…* while the dialog is open raises it rather than asking for an account
again.

**It is *given* the authority; it never assumes it.** Stepping the clock and
setting the clock chip need `CAP_TIME_SET`; turning network time on or off and
changing the machine's zone need `CAP_SETTINGS_WRITE`, through the settings
service ([`settingsd`](../userland/settingsd.md)). The manifest requests both,
and the kernel grants them as `manifest ∩ the launching account's ceiling`: the
desktop asks for an account that may in its own authorisation prompt (see [the
desktop session](session.md#asking-for-an-account-that-may)) and starts the
program as that account. A refused change is an ordinary outcome: an alert held
by the window says why, the window shows what is really in force, and the
dialog keeps running.

**What the window holds.** A dialog window's client (`Dialog::in_window`),
sized to its content and resized when that changes:

- *Now* — the time to the second, ticking on the clock's own second through a
  one-shot deadline; the full date; the zone with its abbreviation and offset.
  An unreadable clock says so, and an unset one says it is not set rather than
  showing the epoch placeholder.
- *Date and time* — the network-time switch, with where the clock's time came
  from beneath it (the wall clock's provenance and the time service's record of
  its last sync: *set automatically from the network today at 13:58*, *set by
  hand*, *from the clock chip*, *not set*; the record is read again whenever
  the provenance changes, so a resync that leaves it unchanged — the daily
  refresh — shows on the next change or the next opening), and in the group's
  band a calendar month and a time entry on the region's 12- or 24-hour clock.
  The hand-set controls follow the running clock until the user makes them
  their own; while network time is on they are disabled and the group says
  why.
- *Time zone* — the machine's zone, its next change (*Clocks go back an hour on
  Sunday 25 October at 02:00*) and what the machine zone is for, with
  **Change…** opening the time-zone dialog (`tairix_controls::zone`) in an
  owner-modal dialog window.

**A local time names one instant, or it is refused in words.** The hand-set
date and time are composed through `Zone::instant_from_local` in the machine's
zone: a time the clocks skip is refused with the change that skips it; one they
pass twice is put to the user as a question naming both offsets; one outside
the plausible window (`is_plausible_wall_time`) is confirmed first. A step is
`WallTimeState::Adjusted` — what a person at the keyboard is — and the clock
chip is then given the clock's own reading over the RTC endpoint; a machine
with no chip is told its time will not survive a restart unless network time is
on.

**Nothing waits on the loop.** Every read and write — the machine
configuration through the System Information API, the time service's record,
the zone store, the settings service, the wall clock and the clock chip — is
carried out by one worker on a queued desk, each job answered in turn. The
first read is waited for before the window opens, so it opens on the machine's
own settings rather than a guess; after that the loop submits and draws. Network
time and the zone apply as each settles and are adopted from the document the
settings service answers it wrote; a refusal reverts the switch. Closing the
window sees what it was asked out before the program ends, so a change or a
clock step asked for just before is never dropped with the worker.

The host-tested engine (`lib.rs`) holds the readout, the zone's changes, the
composition and every outcome's words; `calendar.rs` and `time_entry.rs` are
the two app-local controls; `view.rs` is the window's layout, focus walk and
input routing; `run.rs` is the loop. The zone chooser is the shared
`tairix_controls::zone` dialog Settings opens too, its readings rewritten as
each minute turns on the window's own tick.

## Picture and document viewer (`tairix-view`)

The `view.app` bundle is the desktop's viewer for pictures and documents
(`plans/VIEW.md`): the app the file manager hands a picture to, and a resident
application that asks the session's trusted picker when the user clicks its
icon-bar slot. It claims JPEG, PNG, SVG, GIF, TIFF, WEBP, BMP, ICO and
RISC OS Sprite — every format the decoder supports *completely* — and plays
WebM movies. PDF is
deliberately absent from its `associations` until `lib/pdf` lands behind the
same page source: claiming a format with no decoder behind it would offer the
viewer for a file it must always refuse.

**It is a viewer.** It holds no write capability and has no editing, saving,
export, annotation, or printing — which is why it needs no filesystem
authority of its own.

### One instance, a window per document, resident on the bar

The viewer is a **single** instance with a window per document: a second
document opens a second window in the one process, which is the rule for every
application with an icon-bar slot. Containment is not lost by it — each
window's document is decoded in its **own** sandbox, so a malformed file
crashes its own decoder and disturbs no other window, and each `Job` and answer
carries its window's key so one window's decode can never land in another.

Launched by the user it opens **no window at all** and simply takes its slot:
with nothing to display there is nothing to show, and the session shows a
served window on its first present, so opening one would put an empty frame on
the desktop. A primary click on the slot opens a window and asks the picker;
that window's present stays withheld until there is something in it. A pick the
user *cancels* closes that window rather than leaving it stating a refusal they
already know about, while a pick the session *refuses* and a document that will
not decode both state their reason in the window — a refusal is something to
show.

Closing a window keeps the process and the slot; only the slot's **Quit** row
ends it. The decoder of a closed window is ended by a job on the worker (the
sandboxes are the worker's and the loop may not reach them), so a window's
child process goes with its window.

One job is outstanding at a time and the window it is asked *for* rotates: the
desk is latest-wins, so submitting while one is in flight would displace a job
a window is waiting for, and a fixed scan order would let an animating window
starve another's open. An `Open` additionally carries a monotonic **open id**,
echoed back and dropped on mismatch — the same rule a render's echoed shape
has — so closing a window with a read in flight cannot land a stale document in
a later one.

### Two capabilities the viewer does not have, and one it does

Its manifest requests `CAP_CONSOLE_WRITE`, `CAP_SHM`, `CAP_SANDBOX_SPAWN` and
`CAP_LOG_EMIT`, and deliberately **no filesystem capability**. A document reaches it only as
the user's own act: a read-only descriptor the file manager had the kernel
clone in at spawn (`DOCUMENT_ROLE_ARG` plus `STDIN`, the inherited-document
hand-off), the one-shot `fd_grant` a `FilePicked` carries after the user chose a
file in the *session's* UI under the *session's* authority, or a `Document`
open target the session **relayed** from a launcher that opened the file
itself — all three installed by the unprivileged `fd_redeem`. A `Path` open
target it cannot act on at all, and says so on `stderr` rather than pretending
to: it holds no authority to open a name with.

`CAP_SANDBOX_SPAWN` is what lets the viewer re-enter its own binary as a
capability-empty decoder: the capability starts no child but one holding
nothing beyond its two wired pipes, whatever binary it runs. A document is
untrusted input and is **never**
decoded in the viewer's address space: `Run` measures the descriptor, streams
it to the worker in `MAX_DOCUMENT_CHUNK` pieces under a fixed input-byte
ceiling, and drives `open_view` / `select_page` / `render_page` against it.
The worker inherits nothing but its two wired pipes, so it holds strictly
less authority than the viewer, and a malformed or hostile file crashes it and
nothing else — the seam replaces it and the viewer states the refusal.

### Three spaces, and the request that keeps them exact

A page has a natural pixel size; the user may turn or mirror it, giving the
**displayed** size; the zoom scales that; and the canvas shows a window of the
result. The engine is careful about which space a value is in, because the
worker holds the page and knows nothing of the user's turn:

* the render request names an extent and a window **in page space**, so it is
  the same shape whichever backing answers it — a raster page resampled, or a
  drawing rasterised afresh at that extent;
* setting that page-space extent down through the user's turn gives back
  exactly the extent the viewer believes it is displaying, which is the
  property that makes panning exact to the screen pixel at any magnification;
* the window rectangle is mapped between the two spaces through
  `Reorient`'s own position map rather than a second piece of orientation
  arithmetic, so the rectangle asked for and the pixels the turn produces
  cannot disagree.

The turn itself is applied in the app, not the worker: it is a permutation of
pixels the app already holds and has validated, and the app holds
*premultiplied* pixels where the wire is straight alpha, so turning in the
worker would be a lossy round trip for no gain. `Surface::reorient_into`
re-fills a destination the app already holds, so panning a rotated picture
allocates nothing per pointer sample.

### Nothing waits on the loop that owes a frame

Reading the file and driving the sandbox both wait on something, so both run
on the shared worker desk (`tairix_rt::work::Worker`), whose state *is* the
sandbox session — open once, then draw from the page it holds. The loop
submits and carries on drawing; the answer arrives as a wake on the wait-set
it already parks in. The pixel buffer travels with the job and comes back in
the answer, so an interactive re-render allocates nothing once the geometry
has settled.

Input never paints. Each event, worker answer and animation step folds what it
changed into its window's account (`Owed`), and once the turn has drained what
is queued each window presents once, so a burst of pointer motion costs one
frame rather than one each.

An answer is adopted only if it still describes what the state calls for. A
rectangle the user has panned or zoomed away from is a real picture of the
wrong place, and drawing it at the current placement would put those pixels
somewhere they do not belong — so it is dropped, and the render the state now
wants is asked for instead. A page container's first render is the ordinary
case of that: the container declares its *largest* page, so a smaller page's
own geometry only becomes known when the entry is decoded, and the viewer
refits to the page and asks again.

Animation is one-shot and tickless: playback arms a single deadline from the
frame's own declared delay and the park wakes on the next window event **or**
that deadline, whichever is first. A paused viewer arms no timer at all.

### The window

`Layout::for_window` is the one definition of where every band sits, read
unchanged by the painter and by every hit-test. The toolbar is claimed from
the top edge and the status line from the bottom before the body, so however
small the window becomes the tools stay reachable and only the canvas gives up
room; an information panel too narrow to say anything is not drawn at all
rather than drawn as a useless strip. A thumbnail sidebar is not part of the
app yet and is deliberately absent rather than reserved — the worker holds one
decoded page, so a thumbnail render would displace the page on screen
(`plans/VIEW.md`).

The toolbar's tools are one ordered list — glyph, command, and tooltip at the
same position — so the picture a tool draws and the action it runs cannot be
wired up apart. Every surface that can ask for something resolves to that same
`Command` set: the toolbar, the keyboard, and the app-declared menu the
session draws (the app draws no menu pixel). The zoom slider is a *view* of
the viewport rather than a second copy of it, and its value is tied to no
write at all — a viewer persists nothing, so a drag is smooth by construction.

The wheel pans the desktop's one fixed distance a detent
(`tairix_controls::WHEEL_STEP`, already accelerated by the seat), and it turns
the canvas's own scrollbars: a detent over the picture pans exactly as far as
one over its bar, and what a turn leaves short of a pixel is carried between
them. The arrow keys and the bars' end buttons step one line, the same fixed
share of the canvas. A pan repaints only the bars: the picture held is drawn
where it was until the render the pan asks for lands, and that answer repaints
the canvas.

A pinch begun over the picture zooms it smoothly by the fingers' spread,
holding the point it began on under the fingers and carrying it with their
centre as they move — both measured from where the pinch began, so a long
pinch accumulates no rounding — and a cancelled pinch puts the view back.

Transparency is drawn against a checkerboard, so a transparent picture reads
as transparent rather than as the colour behind it.

### A picked document's name

`WindowEvent::FilePicked` carries the authority; the viewer then pulls the
chosen file's leaf name once with `TakePickedName`, so the title and the
information panel name a picked document, and a RISC OS sprite area — which
carries no signature, and is recognised from its content only where its
header states the file's own length, else by its name or the filetype its
volume records — opens from the picker as it does from the file manager. A name the session no longer holds leaves
the document unnamed rather than refusing it.

### Movies

A WebM file is *played* rather than drawn. The open job knows it by its EBML
signature, ends the window's picture decoder, and hands the descriptor to a
thread of the window's own, which runs `tairix_view::movie::Player`: a
supervised `moviedecode` session of the viewer's own binary — the same
capability-empty child, in the session role — that pages the file through the
shared page cache and walks its pictures and its sound apart, and one
`audio-v1` stream the sound plays into through `lib/player`'s `Speaker` seam.
The thread parks on the decoder's pipes, the stream's mailbox, the window's
orders and one deadline; the window loop never waits on it.

Pictures cross in shared memory. Each decoder is handed, at spawn, a ring of
three slots the size of the screen (`RtSessionLauncher::sharing`), mapped in
the viewer too; it draws each picture into a slot the viewer does not hold, at
the stream's own size, and names it over the pipe by a head the client checks
before it reads a pixel. The window copies the picture out of its slot, hands
the slot back — the playback's next picture request says so — and scales its
copy to the canvas through the viewer's own fit, zoom and turn, so a pan or a
zoom of a paused movie draws again from what the window already holds. A
replaced decoder is handed a ring of its own.

The window tells the thread what its state calls for — play or pause, a seek
let go of — one batch at a time, the next folded in the view's state until the
thread takes the last, and adopts what the thread posts on the one wake every
playback shares: where the movie is, what became of its decoder and its sound,
and the picture due. A position from before the latest seek told is not
adopted, so the seek bar stays where the user put it.

The sound is the clock: each report of how far the audio service has read
re-anchors it, and the monotonic clock runs between, so the pictures follow a
device whose clock drifts; a silent movie runs on the monotonic clock alone.
A picture overtaken before it is shown is dropped and counted, and the decoder
is told not to draw one already 100 ms late unless the window has gone 250 ms
without one.

The transport band beneath the canvas holds the seek bar and the clock — the
position, or where a drag points, and the length the file states. The seek
lands on the latest keyframe at or before the target. A recording that states
no length has nothing to seek by: it plays from its start with its seek bar
disabled. A file cut short plays as far as it holds; a refused frame, a
decoder that failed twice at one place, or sound that could not be played is
stated in the status line. A movie that will not open closes its window with
an alert saying why.
