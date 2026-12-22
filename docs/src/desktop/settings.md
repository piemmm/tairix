# Settings

`settings.app` is the desktop component that configures the desktop and the
machine, planted in `/System/Components` and opened from the *Settings…* row
of the Switchboard capsule's system quick-actions menu
([the taskbar](taskbar.md#the-system-quick-actions-menu)) and the panes other
surfaces open it at; it is neither a library entry nor a typed command. The staged build
plan is `plans/NEW-DESKTOP-SETTINGS.md`; this page describes what is on the
tree.

## What it is, and what it deliberately is not

**The Switchboard observes; Settings changes.** The
[Switchboard](switchboard.md) reports what the machine *is doing* — tasks,
pressure, faults, per-core load, each volume's health — and its commands act
on running things. Settings changes what the machine and the desktop *are
configured to be*, and holds no command that acts on a running task. Where
both want the same fact, the fact has one reader; where both would want the
same command, only one has it, which is why the machine's power transitions
stay in the system quick-actions menu and Settings offers no second route to
them.

**Settings holds no domain authority, and never will.** Its manifest requests
`CAP_CONSOLE_WRITE` and `CAP_SHM` and nothing else — the same class as the
[widget gallery](widgets.md). It holds no `CAP_TIME_SET`, no `CAP_NET_ADMIN`,
no `CAP_USER_ADMIN`, no `CAP_SYSTEM_POWER`, no `CAP_STORAGE_ADMIN`, no
`CAP_DISPLAY`, no `CAP_FS_MOUNT`, and no `CAP_FS_ACCESS`. It does not hold
`CAP_USERS_READ` either, which is the sizing decision worth naming: that
capability gates a read of the whole credential database *including every
password record*, so a settings browser that wanted to print a user's full
name would be holding every hash on the machine.

An application holding the union of every domain's authority would be exactly
the ambient-authority god-app the charter forbids (`AGENTS.md` §4, §5.2), and
a settings *browser* need be no such thing: every change is either a request
to the process that already owns that domain, or a re-authenticated run of the
tool that already writes that store. Nothing here can be tricked into an
escalation, because there is no capability in it to escalate with.

**One instance, and no icon-bar slot.** Settings is part of the desktop
rather than an application the user manages. Its signed manifest declares
`icon-bar = false`, so it has no slot of its own and **closing its window
ends the program** — there is no slot left holding a handle on a windowless
process. It is a singleton, which is the manifest's own default: relaunching
it while it is open raises the window that is already there rather than
starting a second view of one machine's configuration, each able to overwrite
the other's applies. The desktop's one launch funnel resolves that, so every
route in — the system menu, the backdrop menu, the network menu — behaves the
same.

**Four write paths, and no fifth.** Every settable reaches one of exactly
four owners: the desktop session, for the user's own desktop and sounds; the
tool that already writes a machine-wide store, run as a re-authenticated
account; the syscall's own tool, likewise; or the audio service, for a sound
device's own controls. A pane whose write path is refused states the refusal and changes
nothing — it never reports a success it did not get.

## The surface

```text
 ┌──────────────────────────────────────────────────────────────────┐
 │ ╭───────────────────╮  Settings › Networking › Ethernet          │  band
 │ │ [search field]    │ ╭──────────────────────────────────────╮   │
 │ │ ⚙ General       ▾ │ │ the pane on show                     │   │
 │ │    ⓘ About        │ ╰──────────────────────────────────────╯   │
 │ │    ▣ Caching      │                                            │
 │ │                   │                                            │
 │ │ ◑ Appearance      │                                            │
 │ │ ▤ Wallpaper       │                                            │
 │ │ ◍ Theme           │                                            │
 │ │ …                 │                                            │
 │ ╰───────────────────╯                                            │
 └──────────────────────────────────────────────────────────────────┘
```

- **The window is glass** (`WINDOW_GROUND`, `SurfaceGround::Frosted`): the
  bare ground and the command band let the blurred desktop through at the icon
  bar's weight, while everything laid on them stays solid — the sidebar's
  plate, every settings group, field, button and picture. What the shell opens
  over its own content — a choice list, the category menu — is drawn on the
  opaque theme (`Grounds`), because laid down translucent it would show the
  desktop through the window instead of the pane it covers. The credential
  question is not drawn in this window at all (below). The window asks the compositor for `Theme::backdrop_blur` as it
  opens and on every desktop change; the window manager's frame and title bar
  stay opaque.
- **A burst of input costs one frame.** Each turn of the window's loop drains
  what is queued, folding what each event concluded into one `Round` and the
  rectangles it reported, then presents the window once and the zone chooser
  once.
- **The sidebar is one plate.** The search field and the strip stand on a
  settings group's own plate (`FieldGroup::paint_plate`), a gap in from the
  window's edges and one gap from the plates beside it, so the navigation
  reads as one object. The strip's rows span the plate's interior, so a row's
  wash reaches its edges, and the strip's scrollbar is carved from the plate,
  never from the pane.
- **The strip** is `tabs::Tabs` in its vertical, sidebar-list form — the
  control the Switchboard's System section already uses, turned on its side,
  not a second selection model. Every row — a category's and a disclosed
  pane's alike — leads with its own colour badge (a white symbol on its hue,
  [Desktop icons](icons.md)) at the theme's sidebar icon size. The badges are
  compiled in and retained in the window's own icon cache, once per side, so
  the strip never rasterises one per frame, and the cache gives its pixels back
  on the memory-pressure wake.
- **Lists open in place, each on its own.** A category holding more than one
  pane carries a disclosure chevron; choosing it opens or closes its panes'
  list and goes nowhere, and each pane is chosen by its own row. Opening a
  second list never closes the first — the rule every list on the desktop
  keeps through `lib/controls`' `DisclosureSet`. Going to a pane opens its
  category's list, and a pane on show whose list is closed is stood for by its
  category's row.
- **The strip is grouped.** The categories fall into runs — what the system
  is, how it looks, the screen, what asks for attention, connections, what
  drives the machine, who uses it, and its power and storage — and each run is
  set apart from the one above by a blank break half a row tall. The run is the
  registry's (`CategoryRow::group`), so the strip and the shed strip's category
  menu group the same categories alike.
- **The search field** heads the sidebar's plate and filters the strip to the
  categories and panes a word reaches — by a category's label, a pane's title,
  or a setting label a pane declares. The index is derived from the one
  registry table, so a searchable setting cannot exist without a row that
  shows it. A search lists a category's matching panes whatever is open, and
  Enter shows the first *pane* it reached; a category's row in the results goes
  to the first match beneath it.
- **The location band** carries a `nav::Breadcrumb` reading
  `Settings › <category> › <pane>`. A category holding one pane shares its
  name, so the trail shows two crumbs rather than saying the same word twice.
- **Region shedding.** One resolver (`resolve_frame`) divides the client once
  per layout, and the paint and the hit test both read it, so a press can
  never land on a control drawn elsewhere. A client too narrow to seat the
  sidebar sheds it — and the search field with it, there being no strip left
  to filter — and the leading crumb then lists the categories as a `Menu`. The
  content column always survives, because the pane is what the reader came
  for.
- **The cursor.** Tab cycles the search field, the trail, the sidebar, and the
  pane column; a region the frame did not seat is not on the ring, so Tab
  never lands somewhere the reader cannot see. Within the sidebar, Up and Down
  walk every row — category and pane alike — and Enter chooses it; Right opens
  a category's list or steps onto its first pane, Left closes it or climbs from
  a pane back to its category, and the cursor stays on a category while its
  list comes and goes. The cursor follows a press, never a hover: the pointer
  crossing the strip leaves a reader typing in the search field typing there,
  and a press on a pane row — an entry, a choice, a reading — puts the cursor
  on that row, off whichever plate held it, so the keys typed next reach the
  entry pressed.
- **Both columns scroll by pixels.** The sidebar and the pane are laid out
  whole and shown through a scrolled view, so a row or a plate the edge
  crosses is drawn cut and still answers where it shows. A wheel detent moves
  either the desktop's one wheel step, whatever its rows are; an end button or
  an arrow key a control's height at the desktop's density; a page the column
  less a line. A scroll repaints its bar, and a wheel over either bar scrolls
  it. The keyboard cursor scrolls into view with its whole group where that
  fits. Content that moves under a still pointer — a wheel turn, a keyboard
  reveal, a relayout that clamps the offset — hands its hover to whatever now
  lies under the pointer.
- **An open choice list stands over the window.** It is drawn above the pane's
  band and the bars it hangs across, and it holds the pointer until it
  resolves, so a press on it never reaches a row beneath it. A dragged slider
  holds the pointer the same way, so a drag let go of over the strip settles
  where it was left.

## The registry is the surface

`Category` and `Pane` are closed sets and one ordered `CATEGORIES` table is
the single definition of the sidebar, the search index, the location trail,
the keyboard cursor and the pane dispatch. A pane cannot exist without a row,
or a row without a pane — the crate's own tests hold both directions — so
adding a category is adding a row and a renderer, never editing the shell.

**The window is titled with the pane on show**, as a file manager's window is
titled with its folder, so the title bar and the icon bar's window list say
where it is. It retitles only after presenting the pane, so the title never
names a frame the screen is not showing yet — which is also what lets the
desktop session's witness for a new title on screen stand for the pane's
frame.

## General

Four panes, two kinds.

- **About** and **Date & Time** are read-only fact columns: one label and
  reading per figure, each from its own ungated query, so one refusal costs
  one row and every reading that did not arrive says so. About states the
  machine's name and id, the OS version, uptime, processors and memory; Date
  & Time states the wall clock — the day written out and the time as the
  user's region writes it — the zone it is read in (its place, abbreviation
  and offset from UTC) and the source it was set from, and its band starts
  `datetime.app` as an authenticated account, leaving it running — the clock
  is that application's to set. The zone is read from the store the session
  delegates (below); with none the clock reads UTC.
- **Login & startup** (whether the machine starts at a text login or a
  graphical one) and **Caching** (how much memory each cache class may keep,
  under one master switch) are **staged** over the machine's `system.conf`,
  read from the kernel (the ungated `system_config_read`) and parsed by the
  `lib/sysconfig` engine `configure` writes through. Apply asks for an
  account once and runs `configure` once with every changed key (see the
  authority map below). The master switch's ceiling is stated on the rows it
  takes away rather than rewriting their values, because what the store holds
  is what would apply if the switch came back on.

## Appearance and Accessibility

Two views of one registry: light/dark and the text are Appearance's alone, and
contrast, density, motion and the interface scale appear in both — from one
definition, because a reader looks for them in either place.

| Setting | What it changes |
|---|---|
| Appearance | Light or dark. |
| Font | The family windows, menus and the icon bar set their text in; *Default* is the theme's own (Appearance's alone). |
| Text size | How large text is set, in points of em; every rung of the type ladder follows it (Appearance's alone). |
| Contrast | Normal, high, or monochrome — monochrome tells every state apart by shape rather than by colour. |
| Density | Compact, normal, or comfortable. It moves the three metrics that decide how much room a control is given and nothing else, so a compact desktop packs the same controls closer rather than drawing different ones. |
| Motion | Full, or reduced — a reduced state change is still visible, it just happens at once. |
| Interface scale | How large every desktop length is drawn. |
| Pointer set | Which cursor artwork the pointer is drawn from (Accessibility's alone). |
| Pointer size | How large the pointer is drawn, on top of the interface scale (Accessibility's alone). |
| Pointer shadow | A soft shadow beneath the pointer (Accessibility's alone). |
| Shake to find | Shaking the pointer grows it for a moment; on by default (Accessibility's alone). |
| Find with Ctrl | A lone press of Ctrl sends rings closing in on the pointer (Accessibility's alone). |
| Pointer trails | Off, short, medium or long: fading copies following the pointer (Accessibility's alone). |

Each row commits on the choice: the change is cheap, reversible, and its
effect is the feedback, so there is no Apply button to go stale. The pane
renders **only the keys it edits** and posts them to the desktop session,
which merges them over what it already holds — a wallpaper change and an
appearance change cannot undo each other.

The round trip runs on a worker, never on the window's event loop: the
session answers only once its own publisher has written the store, so waiting
for it inline would freeze this window for a disk commit. The worker reads
what the store then holds as well, and the rows adopt that *durable* value
when the answer lands, so a refusal states its reason and puts the row back
rather than leaving a value on screen the next login would not restore. So
does every other request only the session answers — *Lock Now*, the
screensaver's *Preview*, which programs have notified, and which screensavers
it offers — on a desk of their own that holds one of each, so the window keeps
drawing however long the session's own loop takes to reach them. A second
*Preview* of other settings
pressed while the first is asked is held and asked once it is answered, and
a refusal is stated on its pane whenever that pane is shown, even after the
reader has moved elsewhere.

Quitting sees every change still owed out before the program ends — the
apply in flight and the one waiting behind it, the sound controls and sound
choices still queued, the Wi-Fi commands still owed, the session requests
already handed over — so a change
made just before *Quit* is never dropped with its worker. A refusal then is
stated on `stderr`, the window being gone. What would ask the reader over the
window (a sound file to pick, a held preview or task) is not started.

Accessibility additionally carries the **pointer pair**, in a POINTER group
of its own. *Pointer size* is a closed ladder over the desktop's
`cursor.size` setting, magnifying the pointer's logical side on top of the
interface scale. *Pointer set* is the cursor artwork, and its choice space
is the one thing on these panes the settings document cannot supply: which
sets exist is what the read-only store holds, and Settings may not read it.
So the session lists the store once at its own bring-up and answers a
capability-free window-channel query (`QueryCursorSets`) — the whole choice
space in one reply, since it is bounded small — exactly as it serves the
wallpaper catalog. The built-in `Standard` set is always offered beside
whatever the store carries, and a set the document names that the store no
longer holds is still offered under its own name, so opening the pane never
quietly changes the pointer someone chose. [The cursors
page](./cursors.md) has the store's layout and the artwork pipeline.

Appearance's **TEXT** group holds the two text rows. Like the pointer set, the
families are a choice space the document cannot supply: Settings lists the font
store's selectable families once before its first frame
(`tairix_font::families()`, capability-free, since `fontd` reads its store once
per boot), and a family the document names that the store no longer lists is
still offered under its key. *Default* names the theme's own family and its
size in points — ten points of Inter on the shipped themes — and a choice
writes `font.family` and `font.size`, which the session resolves into the
text every application draws ([theming](./theming.md#the-users-text)).

Its **FINDING THE POINTER** group holds the three aids that help find and
follow the pointer — shaking it, a lone press of Ctrl, and its trail — beside
the shadow in the POINTER group. Each is an ordinary appearance key the
session adopts at its loop head; what each does, and how the desktop keeps
them from costing a frame while the pointer rests, is on [the cursors
page](./cursors.md#helping-find-the-pointer).

## Wallpaper

The desktop picture's only home: the backdrop
menu's `Change Background…` opens Settings here rather than a second
application. Its five rows — fit, backdrop, icon arrangement, icon sort,
and *Align to grid* — come from the same one registry as Appearance's, and
post the *pinboard*
half of the desktop's document, so a picture change and an appearance change
cannot undo each other.

Beneath them, in the **Desktop Picture** group, the pictures themselves: a
picture choice (`lib/controls::PictureChoice`) with *No picture* first —
drawn in the backdrop's own colour — then the shipped pictures under their
categories, each at the screen's 16:9 shape with rounded corners. A picture
in effect that the catalog does not hold is listed beside its category's, or
under the directory it sits in. Settings holds no authority over any of it:
listing the store needs a filesystem capability and decoding a picture needs
a parser sandbox, and this application requests neither, so the desktop
session serves both — a catalog page from the listing it took at its own
bring-up, and each picture rendered into a shared-memory region Settings
created and granted — as many at once as the desktop renders, each into its
own region, the pane asking again as each concludes. Each request is a round
trip to the session's serve loop, so it is carried on a worker thread of the
pane's own, one at a time and each answered before the next is asked, and the
window never waits on it. A render names what it shows rather than a path, so
it cannot be used to make the session read a file the caller chose.

Every picture is requested and never awaited: a paint draws those that have
come back and a built-in glyph for those that have not, so the pane is usable
from its first frame. The pictures on screen are asked for first, then those
up to a screen's height either side, and none beyond. What is asked for is
kept: a picture is a thumbnail of the desktop's own bounded store, so while
memory is plentiful every one handed over stays for the life of the pane and
scrolling back to it asks the desktop for nothing. Once memory is short, only
what is on screen is kept. A rebuild of the pane carries the pictures it holds
across rather than asking again, and a picture the desktop refuses is not
asked for again. One the desktop had no memory to draw keeps its glyph and is
asked for again once memory may have been freed: when another picture fits,
or when the pressure band moves. A picture that lands
repaints its own tile and nothing else. [The pinboard's page](./pinboard.md)
has the whole arrangement.

The pictures scroll with the rows in the one pane column. The keyboard reaches
every one: Down past the last row steps onto the picture in effect, the arrows
walk the pictures one at a time or a line at a time, crossing from one
category into the next, Home and End go to the ends, Enter or Space chooses,
and Up from the first line steps back onto the rows. The column follows the
cursor's picture into view.

## Displays

One row, **Resolution**: the size the graphical desktop is drawn at. It offers
the output's own size first, marked as the screen's own, then each smaller
standard size of the output's shape (`tairix_geometry::desktop_modes`, from the
output size the desktop record carries). The desktop is resampled onto the
output, so the output's mode, the text console and every driver are
untouched, and a smaller size makes everything on the desktop larger. A size
stored on another monitor that this one does not offer stays listed at the
end rather than being silently replaced.

The row applies at once. The desktop draws the new size immediately and asks,
in a prompt of its own, whether to keep it: *Keep Changes* is focused, and
*Revert*, `Escape`, or fifteen seconds unanswered put the previous size back.
Settings' apply is answered only once that is decided, so a reverted trial
reads as the refusal it is and the row shows what the store holds. The UI
scale is Appearance's ([the DPI page](./dpi.md)).

## Theme

A desktop theme is an appearance, a desktop picture and an accent palette
chosen together under one name. Nothing in the system gathers them — the
light and dark appearances fix the accent colours, and there is no palette to
choose among — so the pane states that absence and names where the two parts
that do exist are set today: the appearance in Appearance, the picture in
Wallpaper. What would have to land is recorded in
`plans/NEW-DESKTOP-SETTINGS.md` §3.

## Files

The file manager's settings (`tairix_browse::FilerPreferences`, its closed
registry of `files.*` keys), which the desktop session keeps in its own
document beside its others: where a new window opens and whether it shows the
places rail and the toolbar, the display and order every window shows its
items in unless the user chose one in that window, where folders stand, the
hidden endings (never one whose hiding would leave another type's or
application's name) and items, the picture and folder previews, whether a move to
the Trash asks, whether a disk image or archive the user opened is unmounted
once its windows close, and which kinds of drive the desktop shows — a box
each under *Show on the desktop*, removable drives alone ticked at first and
`/` counted as the system drive. The rows (`files.rs`, `FilesSetting`) are
immediate, as the desktop's own are, and post only the `files.*` keys through
the file manager's own apply (`PinboardRequest::ApplyFiles`, sent by
`tairix_wallpaper::apply(ApplyTo::Files, ..)`), on a desk of their own so
neither apply evicts the other's answer; the rows then show what the published
document holds. A choice is the newest the rows asked for until its answer
lands, so a pane built again meanwhile shows it, and an answer with a newer
apply behind it is only stated. Until the document has been read the rows say
so and offer nothing to choose, so no apply carries values nobody read; the
pane reads it again whenever it comes on show holding none. The file manager
reaches the pane by the name both sides take from
`tairix_browse::SETTINGS_PANE` — a running Settings shows it and comes
forward under the activation the hand-over lent it — and reads the document
again whenever the desktop's `settings_generation` moves.

## Storage

The one pane that composes no settable at all: there is no table behind it,
just the volumes the machine turns out to have. One card each, in the mount
table's own order:

| What the card shows | Where it comes from |
|---|---|
| the volume's name, as its caption | its backing source, or its mount point where the table gives it no source — the same naming rule the Switchboard's device rail uses |
| a health capsule on that caption line | `MountAvailability`, banded to `VolumeHealth` and toned through the one band→role binding |
| mount point, filesystem, device, medium, availability | the mount record's own fields |
| a capacity card with a track | `VolumeBytes`: how much of the *whole medium* is gone, the byte pair, and what is still available |

Read-only throughout. Mounting and unmounting are the file manager's and
`mount`'s, and a second route to them here would be two ways to do one thing;
the pane composes no settable, so the column's keyboard is its scrollbar's.

**Nothing is derived here.** Every figure comes from the one shared volume
view model in `lib/procinfo`, which `df`, `sysmon` and the
[Switchboard](switchboard.md) read too, so a disk cannot be half full on one
surface and nearly full on another. The two shares stay distinct: the track is
of the whole medium, which is what a capacity bar means, while `df`'s GNU
`Use%` divides by what a caller may actually allocate and so reads higher on a
format that withholds a reserve.

**A volume that reports no capacity gets no bar.** The in-RAM layout mounts
report an all-zero accounting; their card says the format tracks no fixed
capacity rather than drawing a full bar or an invented percentage.

**The pane needs no capability the bundle does not already hold.** `MOUNT_LIST`
is ungated — every volume is listed, another principal's own one withheld,
without what it was attached from or how full it is — and `df` reads it the
same way. A withheld volume gets no card: what it would state as absent is
only another user's to see. The per-device I/O counters that *are* gated
(`CAP_SYSINFO_KERNEL`) stay the Switchboard's alone: a pane reporting how full
each volume is does not need them, and the health a capsule states is already
in the mount record as the live availability overlay a degraded or recovering
device sets.

**The walk never runs on the loop that owes a frame.** It is an IPC round
trip, so it goes to a worker on its own wait-set token: the pane asks when it
comes on show, draws whatever has already arrived, and rebuilds when the
answer lands as an ordinary wake. Coming back to the pane asks afresh, because
unlike the shipped picture store the mount table moves — and while the pane
stays on show the mount table's notice asks again, so a disc taken out or a
network share's server dropping is shown as it happens. Away from a pane
listing volumes the notice costs a flag and no walk.

## Sharing

The Sharing category discloses three panes: **Sharing**, the services this
computer offers other computers; **File Sharing**, the folders it shares and
who reaches each; and **Network Shares**, the shares this user reaches as a
client (`plans/SHARING.md` §6).

### Sharing

One row per service the service manager's `sharing` class holds, read
ungated with `SysinfoQueryId::SERVICE_CLASS` — names and standing, nothing
more — as the pane comes on show and again on the `Services` notice. Each row
is a checkbox and the service's state in words: *On*, *Off*, *Starting*,
*Stopping*, *Stopped by an error*, or *On, waiting for what it needs* for one
enabled and not yet started. The list is the manager's, never this
application's: a service it has a pane for is named by that pane (`smbd` is
*File Sharing*) and offers *Options…*, which opens it; any other is listed by
its own name with its checkbox alone.

A checkbox is the decision, taken at once rather than staged: the desktop is
asked for the `Service` system task, `servicectl -- enable|disable <service>`
behind the authorisation prompt, captured so a refusal is stated in the
tool's own words in the plate's footnote. The box then shows the standing the
manager reports, so a refusal or a declined prompt puts it back. One task at
a time: a click while one is asked is undone.

### File Sharing

Staged, over the shares document (`SystemConfigFile::Sharing`, read through
`lib/shareconfig`), read ungated with `system_config_read` as the pane comes on
show and again when the settings service's `Configuration` notice moves, on
the same widening schedule as the machine's store when a reading goes
unanswered. The pane shows the document with the staged edits applied through
the document's own engine, so a change it would refuse is said before it is
asked for.

- **One plate per share**: its folder; a *Read & Write* / *Read Only* /
  *No Access* list for each account and each group the share names, then
  *Everyone else*; *Add account or group*, offering the people and groups the
  share has no row for — never a system account or group, below the first
  user id; and *Remove share*. A share staged for removal keeps a plate saying
  so, with *Keep share*.
- **SHARE A FOLDER**: *Add folder…* opens the desktop's trusted picker to name
  a folder (`PickPurpose::FolderPath`), which answers the folder's path and
  hands nothing over. The share is given an id and a name drawn from the
  folder's own name that no share holds, and the document's rules decide
  whether the folder may be shared at all: inside `/Users` or `/Storage`, a
  level down. The footnote says each account reaches a share no further than
  both its access here and the folder's own permissions allow.
- **SMB SIGN-IN**: each person's *Allow SMB sign-in* and its state — *Off*,
  *On, waiting for the account's next sign-in*, *On*, or why it cannot be (an
  account that is not active, or a system disk that is not encrypted).
  The states come from the authenticated account listing, so until it is read
  the plate offers *Show Accounts…*, the same `users --list` capture the Users
  pane reads, kept between the two panes and dropped on leaving them. Turning
  an account on offers a *Password*: typed, sign-in turns on now; left empty,
  at the account's next sign-in.
- **THIS COMPUTER** states the address other computers reach it at,
  `smb://<name>`.

**One tool per Apply.** The shares go in as one `configure` run carrying an
`--expect` of the value each changed key was staged against, so a document
another administrator changed meanwhile is refused rather than overwritten;
one account's sign-in goes in as one `usermod --smb-sign-in on|off -- <name>`
run. A change mixing the two is refused with the reason, as the Users pane
applies one account at a time. A run that went in is adopted exactly as it was
asked for: an edit staged while it was on its way stays staged, and the
document is read again.

A password typed for an account being turned on is offered to the elevation
broker's `VerifyAccount` once `usermod` has gone in. It is read once out of its
masked entry into a buffer that erases itself, offered on a worker — the
broker checks it at the interactive cost — and erased when the broker answers,
or as soon as the run turns out not to have gone in. A verified password's NT
hash is kept by the kernel, so the account's sign-in reads *On*; a refusal is
stated, a wrong password told apart from an account cooling down or a broker
that could not check, and sign-in waits for the account's next sign-in.

### Network Shares

The network shares this user has connected and the oldest SMB version any of
them may be reached with: two plates, one row per share and one control per
row, never a plate per share.

- **NETWORK SHARES** lists each share the mount table shows the reader, in
  the order a reader looks names up: its name, its host and where it is
  shown, whether it is read only or *shared by an administrator* — presented
  to others as well — and how its server stands, as a status pill toned by
  the shared volume-health roles (`FieldControl::Status`) — *connected*,
  *reconnecting* while the network-share service makes a dropped connection
  again inside its grace window, *unreachable* past it, *degraded* after a
  stalled or malformed reply, or *unavailable (lost)* once the volume was
  retired, every call failing until it is disconnected. Those come from the mount table itself, which the service
  tells of each change (`docs/src/userland/smbfs.md`), so this pane, the
  Storage pane, `df` and the file manager can never disagree, and the pane
  holds no network authority to learn it; Storage states a network volume in
  the same words (`tairix_procinfo::standing_name`). A share the table names
  only in part is shown with what it keeps, marked `…`, never as a whole.
  The plate's caption wears the worst standing among the shares, by the
  shared severity order (`MountAvailability::worse_of`), and how many stand
  so, in their connection's words (*1 unreachable*), while one is not
  connected. A share moving
  standing restates its own row; the plate is laid out again when shares come
  or go, or when the caption's standing moves, and the resting pointer is
  replayed where the rows moved under it. The shares are held once
  (`sharing::SharesKnown`, an `Rc<[ShareReading]>`) by the shell and the form
  alike, so a walk landing copies none. Until the table is read the row says
  it is looking; a walk refused partway says so in a leading row whose *Try
  Again* asks for the table again, the last whole list kept beneath it; with
  no shares it says none. A share is connected with `mount` and disconnected
  with `unmount`.
- **CONNECTING TO SERVERS** stages the machine's `smb.dialect.floor` — SMB
  3.0 (*most compatible*), 3.0.2 or 3.1.1 (*most secure*) — through the one
  `configure` run every machine setting is applied by. The network-share
  service follows the store and holds every connection to it: one settled
  below a raised floor is dropped and made again under it, and a share whose
  server cannot meet it stays unreachable until it can or the floor comes
  down. The plate's footnote states what
  no setting changes: every connection is encrypted and signs in to an
  account, never as a guest.

## Networking

Four composed panes, and the split between what each reads and who writes it
is the authority line the whole application is built on.

**TCP/IP** is the stack-wide policy: whether the machine speaks IPv4 and IPv6
at all, whether it forms temporary IPv6 source addresses, and the three
behaviours every TCP connection shares — the connection-flood defence, whether
an idle connection is probed, and whether routers may signal congestion
instead of dropping packets. These are the `net.*` keys of the same
`system.conf` store Login & startup and Caching stage, so the pane is a third
composition over the same rows and the same one `configure` run; it adds no
form machinery and no second writer. Applying it takes effect **without a
reboot**: `configure` writes the store and then hands the policy to the
running stack over its `CAP_NET_ADMIN` admin endpoint, and a refusal there
(no stack running, or an account that may not) leaves the saved setting
standing for the next boot and says so rather than claiming it applied.

A row whose effect something above it has taken away says so and keeps its own
value, exactly as a cache class does under the master switch: the temporary-
address row states that IPv6 is off, and the three connection rows state that
a machine with neither family makes no connections at all. The value is still
what the store holds — that is what would apply if the switch above came back
on — but a reader who saw `On` alone would believe it was running.

**Ethernet's live readings stay the Switchboard's; its *configured*
addressing is read, and changed, by an authenticated run.** An interface's
link state, bound addresses and throughput need `CAP_SYSINFO_GLOBAL`, and its
hardware identity needs `CAP_SYSINFO_HW` — the MAC is stable hardware identity
and the address book is system-wide, cross-principal state. Settings holds
neither and never will, so those readings stay the
[Switchboard](switchboard.md)'s, exactly as the per-device I/O counters do for
Storage. `network.conf` cannot be served ungated either: it carries the
`match.mac` identity and the static addressing those two gates exist to
protect, so serving the document would be a way round them rather than an
answer to them.

What the pane *can* do is read the configuration the way an administrator
would — by being one — and then change it the same way. It is a small state
machine. It opens saying nothing has been read and offering **Show
Addressing…**; the reader offers an account, and the supervisor runs
`configure` as it and relays what it printed back through the
elevated-**read** seam (`ElevateRequest::Capture`, see
[login](../userland/login.md)). Every `<interface>.<setting>` line of that
listing is parsed back through the shared `lib/netconfig` engine as the
document it came from — the machine settings in the same listing are dropped,
and a listing the engine will not take whole is no document at all rather than
the part that happened to parse. One plate per interface then, discovered from
that document and labelled in a reader's words. A run that printed more than
the reply carries states that it was too large and shows no part of it; a
refused run states the refusal and leaves the pane saying nothing was read.

With a document in hand the plates are **settable**: the addressing rows
(both method rows, both addresses, both gateways, the MTU and the interface's
own name servers) and *Local network discovery* — the interface's
`discovery.mode`: off, look only (the default), or look and announce this
computer and the services it shares (`plans/ZEROCONF.md` §7) — are controls,
while `kind`, the two `match.*` keys and the `bond.*` keys stay readings — which device an alias stands for and how a bond
is composed are not a settings pane's to change. A method row's choices come
from the key's own `ValueShape`, so the set a reader is offered and the set the
parser admits are one definition; its leading entry is the one thing only the
document can say, that the key is not declared at all. An entry's empty value
is that same removal, which is what lets an interface be moved off a static
address at all.

**The working copy is the reader's edits, not an edited document.** A
document is only ever checked whole, because neither half of "drop the static
address" and "switch the method to DHCP" is a document the parser accepts on
its own. So the pane holds the changed keys, checks each value against its own
key as it is typed — a refused value wears the refusal, keeps exactly what was
typed, and stops Apply rather than being quietly dropped from the change — and
checks the whole document once, before it asks for a password. A document that
would not hold together is refused in the band, naming what is inconsistent,
rather than by a run the reader has just authenticated. Each plate says on its
own caption how many of its rows are staged, so the band's count names a part
of the pane.

Apply is one elevated `configure` run carrying every changed key as a
`<key> <value>` pair, so the document is rendered once and cannot be left
holding half a change. A clean exit is recorded rather than re-read: the tool
applies every named pair or none, and both sides render through the same
engine, so what the pane shows afterwards is what it asked for — for the keys
it named, which are the only ones it claims to know. Leaving the pane drops
the capture, so a reader who wants the document as it now stands asks for it
again, and a privileged reading never sits in this application while the
reader is elsewhere. Moving between Ethernet and DNS keeps it, because both
are discovered from the same document.

A plate whose interface declares neither `match.mac` nor `match.node` says so
beneath its rows: no device can ever be bound to it. `configure` states the
same limit when such an interface is written, onto a console a desktop reader
never sees, so the pane says it first.

**DNS** states the recursive name servers the stack is actually resolving
through: the statically configured and the DHCP-learned servers, aggregated
and deduplicated by the stack into the one answer a userland resolver client
reads too. One row per server, discovered rather than declared, from the
ungated `NET_RESOLVER_SERVERS` query — public host configuration, the TAIRiX
analogue of a world-readable `resolv.conf`. An empty set and a reading that
could not be taken are kept apart: the first says the machine resolves no
names, the second says the reading is not measured. The walk is an IPC round
trip, so it runs on a worker like the mount walk, and returning to the pane
asks afresh because leases come and go. Beneath that live plate the pane
offers each interface's own `dns.servers` over the same capture and the same
one `configure` run the Ethernet pane uses — one definition of what the key
is, composed into two panes, rather than two surfaces that could disagree.

**Wi-Fi** acts on the wireless service directly (`plans/WIRELESS.md` §8), as
the Sound pane acts on the audio service: `wland` owns the radios and the
networks the machine remembers, and admits a change for an administrator or
for whoever is at the machine while the machine's policy leaves Wi-Fi to them.
Settings holds no authority over either. It asks `WlanRequest::Access` what
the window may do, so a control the service would refuse is drawn disabled
under an Authority Mark, and a window that may not even look says so on one
row. Its plates:

- **Wi-Fi**: *Device*, where there is more than one radio — the radio the
  icon bar speaks for unless the reader chose another; *Wi-Fi*, the radio's
  power; and *Status*, what it is doing, with why the last join failed beneath
  it.
- **Connection**, while the radio is joined or joining: the network, its
  security, signal, channel and width, transmit rate, the address joined
  from (private or the device's own) and the access point, then *Disconnect*
  (*Stop Joining* while it joins, `Standing::leave_label`).
- **Networks**, while the radio is on: the networks in range but the one
  joined, in the order every surface lists them
  (`tairix_wlanclient::listing_order`), each with how it is secured, its
  signal and its bands. One remembered or open is joined at once; one that
  asks for a passphrase opens a *Passphrase* row and *Remember this network*
  beneath it, the keyboard in the passphrase, and its *Join* sends it — as
  does `Enter`; `Escape` closes them. *Other Network…* opens a network name,
  its security and a passphrase where it is secured. What is typed is held to
  the rules the session's join window holds it to
  (`tairix_wlanclient::trip::Wanted::check`): a join they refuse is not sent,
  and the reason is said on the row at fault until either row is typed in
  again. The passphrase lives only in its masked entry; it is copied once,
  into the buffer the one request that carries it erases, and the rows go
  with the join, erasing it.
- **Known networks**: one chooser of the networks the machine remembers, by
  name — one remembered both open and secured told apart — and the chosen
  network's *Join automatically*, *Private address* and *Forget This
  Network…*, which asks first in an alert of its own whose destructive answer
  alone forgets it.
- **This computer**: who besides an administrator may change Wi-Fi
  (`wireless.control`), the country whose radio rules Wi-Fi keeps to
  (`wireless.country`, worldwide or one of the zone store's regions — the
  list Language & Region offers), and whether a network new to the machine is
  joined from a private address (`wireless.private-address`). These are the
  machine store's and are staged behind the one elevated `configure` run like
  every other row of it.

The round trips run on a worker over the trip desk the desktop session uses
too (`tairix_wlanclient::trip::Desk`): one in flight, what the reader asked
carried by the next and the latest of each kind for each radio or network
winning meanwhile, then the radios, the shown radio's networks and the
remembered ones read. The pane reads as it comes on show and asks once for a
fresh scan of its radio; the `Wireless` notice reads it again whenever
anything moves, whoever moved it. A change shows at once as the service will
hold it; a reading from a trip that set out before it still shows it
(`Desk::owed`), and the reading the trip carrying it brings confirms or
corrects it. The window and
its pane share one reading rather than copying it. A reading that differs only
in what no row shows (`tairix_wlanclient::drawn_status`: the scans finished,
a join's number) changes nothing; one that moves no row's shape is adopted row
by row in place, so a signal that moves every few seconds repaints its row
alone and never disturbs a field being typed in; one that adds or removes a
row builds the pane again with the keyboard kept on the row it was on. A refused command and a join that fails
are raised as alerts naming why. A reading that lands while a list is open is
held until the reader lets go.

## Users & Groups

The one pane built from three readings of **different authority**, because no
single query is a Users pane and widening one until it was would be a real
loss.

The caller's **own account** — its name, full name, user id, primary group,
memberships, home and shell — is the ungated `SELF_ACCOUNT` query, resolved by
the service against the uid the kernel attested rather than one the request
names, so there is no parameter for whose account to read and no path to
another principal's. It carries no capability ceiling, no lock state and no
password material: a principal reading its own details crosses no boundary,
and none of the rest is needed to render them. A uid no database holds is
stated as exactly that, apart from a reading that could not be taken.

The **roster** is the ungated `USER_DIRECTORY`, walked paged: every account's
name, user id and login group, the `/etc/passwd`-class public fields, and
nothing else.
The plate says so in its own footnote rather than fabricating the rest —
because an ungated lock state is an enumeration of which accounts are live and
so worth attacking, and an ungated shell and home path are reconnaissance any
unprivileged process, a compromised parser sandbox included, learns nothing of
today.

The **groups** plate is the sibling ungated `GROUP_DIRECTORY`: rendering a gid
is the same display need as rendering a uid, and it is what every membership
row above it reads a group's name through. A gid the directory does not carry
renders as its number, which is the honest answer rather than a fabricated
name.

Everything else — another account's fields, any account's lock state, its
capability ceiling — is `CAP_USER_ADMIN`'s, and Settings holds no capability at
all. So the band's command is a **capture**: an authenticated run of
`users --list`, whose relayed output the pane reads back through the one
`:`-delimited listing form `lib/useradmin` defines for both the tool that
prints it and the surface that reads it. A reply larger than the supervisor
carries answers *overran*, so the pane either holds a listing it can draw or
says plainly that it holds none; output that is no listing at all is refused,
while a single line the grammar does not admit is skipped, so one unreadable
record never hides the rest. The listing is dropped the moment the reader
leaves the pane, and a capture that lands for a pane the window has since left
is dropped rather than installed — the desktop can send the window elsewhere
while a run is in flight, and a privileged reading is never adopted by a
surface that did not ask for it.

Once it lands there is one plate per account, captioned by its name and uid,
whose full name, primary group, other groups, home, shell, login state,
capability ceiling and a new password are all settable. A **service identity**
gets readings rather than controls for its home, shell, login and password,
with a footnote saying why: the database refuses a record shaped otherwise, so
offering those rows would be offering a change that can only ever be refused.
The login row offers exactly the two states `usermod` can set, plus the
account's own where it is neither. Group rows are read by name and applied by
number, and a name the machine does not hold is refused on the row.

Apply is **one** elevated run, and the pane refuses anything that is not:

- a change spanning more than one account, because one command changes one
  account and a change split over two runs can leave half of it durable;
- a password together with the fields beside it, because the password is set
  by its own command.

Both are stated before anyone is asked for a password rather than discovered
after. A **password never leaves this window as a password**: the row is the
shared masked entry, which shows the console's `[input active...]` marker
rather than anything typed and whose bounded buffer zeroises what it
discards, the record is
built here from `lib/users`' own PBKDF2 builder under a salt the caller drew
from the kernel CSPRNG, and `passwd --record` receives the record. A draw that
produced no salt refuses the apply rather than reaching for a predictable one,
and a salt is spent once. The plaintext is read from its field by borrow at the
moment it is hashed and is copied nowhere — a plaintext in a second buffer is
one no erasure can reach.

Every write elevates a **named** account and the kernel decides. `users_admin`
is gated whole, so a principal editing its own record still needs that grant;
an unprivileged self-service password change would be a new authority path
rather than a wider gate, and this surface offers none. The pane offers the
action, the kernel refuses it where it must, and the pane states the refusal.
The never-widen grant rule and the last-administrator guard remain the only
arbiters; nothing here pre-approves an escalation.

A run that exits cleanly moves the listing on to hold what was applied rather
than dropping it: `usermod` applied every field it was given or refused the
run, so re-reading would cost a second password for an answer already known,
and the reader is left in place for the next change. The public directories
are free, so they are read again at once.

## Raspberry Pi

The one category shown only on some boards, and the one userland surface that
names a board — a narrow exception the charter records for this pane alone. It
holds no authority: it reads the board's identity, and reaches the hardware
only through the cooling service ([thermald](../userland/thermald.md)) and the
settings writer.

**Whether it is shown** is decided once, before the shell is built, from the
ungated `PLATFORM_COMPATIBLE` reading: the hardware tree root's `compatible`
strings. A board one of whose names begins `raspberrypi,` shows the category.
On any other board it has no strip row, no search hit and no route, so a launch
naming `raspberry-pi` resolves to nothing; a reading that fails hides it.

**The pane** is a STATUS plate above a CPU FAN plate. STATUS states the
processor's temperature to a tenth of a degree and whether the fan is running,
with the cooling service's own sentence on the fan's row when it reports a
fault. CPU FAN holds the `cooling.fan.*` keys of `system.conf`: the mode
(*Off*, *On*, *Automatic*), the control line, the signal's polarity, the
temperature it turns on at (40–85 °C), and how far it must cool before it turns
off again (2–20 °C). They are staged and applied through one `configure` run
like every machine-scope pane, and the service follows the store, so a change
takes effect when it is written. The line row offers the header lines the
service reports as free, or as the fan's already, each labelled with its GPIO
number and header pin, and names the lines something else holds rather than
offering them. The line staged is always among its choices, shown as chosen
even where something else holds it, and a pick draws the choices again around
the line it stages. A row the mode makes moot says so and keeps its value: the line
and polarity under *Off*, the two temperatures unless *Automatic*.

**The reading** is the service's `thermal-v1` status, asked on a worker so the
window never waits on it: once when the pane comes on show, then every two
seconds while it stays there, and never otherwise. An answer the pane already
shows redraws nothing, and nor does one landing once the pane is left. One
that moves only what STATUS states — the temperature, the fan, its fault —
restates those rows in place and redraws them alone; any other rebuilds the
rows, keeping the working copy, and lays the pane out again. One landing while
a slider is dragged or a list is open waits until the reader lets go. A
service that does not answer is stated, never stood in for.

## Notifications, Mouse, Trackpad, Keyboard, Lock Screen, Screensaver and Language & Region

Seven more panes over the desktop's own document, each **immediate** and each
posting only its own keys, so no pane can reimpose a value another pane set.

- **Notifications** is a desktop-wide switch (`notify.enabled`) and one row
  per source — the bundle the kernel attests posted a notice, never a name the
  program gave itself — offering *All notifications*, *Warnings and critical*,
  *Critical only* or *None* (`notify.sources`, one `<bundle>:<level>` entry
  per source that does not show everything). A source is listed once it has
  notified since the desktop started, which Settings asks the session through
  the `QueryNotifySources` window request that the session answers to its own
  Settings application alone, or once the policy holds a level for it, so a
  source quietened in an earlier session stays reachable. With neither the
  plate says *None*, which is the truth. The policy's spelling must fit one
  settings value; a change that would outgrow it is refused, and the row goes
  back to saying what is in force.
- **Mouse** sets which button is primary, the pointer speed from *Slow* to
  *Fast*, and the double-click speed from *Slow* to *Fast*. The interval is the
  one the whole desktop uses: the session publishes it in `DesktopInfo`, and
  the window manager's title bars, the desktop's icons and every application
  pair presses under it.
- **Trackpad** sets whether a tap clicks (`touchpad.tap`), whether two fingers
  move the content or the view (`touchpad.natural_scroll`), and how far a
  finger moves the pointer from *Slow* to *Fast* (`touchpad.speed`), the
  session handing them to the seat's gesture recogniser
  ([`tairix-touch`](../lib/touch.md)). Its footnote says what needs no
  setting: two fingers scroll and pinch, and a clickpad pressed with two
  opens a menu.
- **Keyboard** sets how long a key is held before it repeats, from *Long* to
  *Short*, and how often it then repeats, from *Off* to *Fast*. The session
  repeats the held key itself and drops a device's own repeats, so every
  keyboard behaves alike. It states what it cannot offer: this system has one
  built-in layout and no list of the desktop's shortcuts.
- **Screensaver** sets how long the desktop sits idle before the screensaver
  covers it, and chooses which by its picture from the screensavers the
  session lists (`QueryScreensaver`, [Screensavers](./screensavers.md)):
  black, the desktop's own backdrop dimmed, then every saver bundle that can
  be chosen, the user's own under a title of their own, each shown by its
  preview. The list is asked for each time the pane comes on show and
  whenever the window is focused while it shows — asked again once a listing
  already on its way lands, which may predate the change — so a saver put in
  the user's store is listed; a listing the catalogue moved under starts over,
  and one still moving is refused rather than kept half old. The pane says
  beneath the chooser why any saver it found cannot be chosen, a second claim
  to a saver's identifier among them. Beneath it, a group named for the chosen saver
  (`tairix_settings::SaverRow`) holds a row for each option its manifest
  declares — a switch or a choice as a list, a range as a slider whose row
  says the value it holds — then, for a saver given the slides feed, which
  shipped pictures it is shown, and, for one given the machine feed, whose
  task names it may show, warning that anyone who can see the screen can read
  them, even while it is locked. A range offers no more values than its
  slider has stops (`SAVER_RANGE_VALUES_MAX`), so each can be set. A value
  is written under the saver's own key, so every saver's values are kept
  whichever is chosen; one set back to its default is held no more, and a
  document with no room for another value makes it by forgetting the values
  of savers no longer installed. A chosen saver
  no longer installed is said in its group. The group ends with **Preview**,
  which asks the session to show the screensaver now
  as the pane sets it (`PreviewScreensaver`, answered for this application
  alone), without keeping anything; a refusal is stated on the row that
  asked. Its **Energy Saving** group sets how long after the screensaver
  starts the display is switched off — from *With the screensaver* through
  minutes to hours, or *Never* — and states that a display that cannot be
  switched off goes black and still instead.
- **Lock Screen** sets how long the desktop sits idle before the screen locks,
  and offers **Lock Now**, which asks the session for its own lock through the
  `LockScreen` window request — answered for this application alone, because a
  lock any program could raise would keep the user out of their own desktop.
  It states that unlocking always asks for this account's password; that is not
  a setting. A refused request is stated on the row that asked.
- **Language & Region** sets the region whose conventions every date and time
  on the desktop is written in (`region`) and the zone its clocks read
  (`time.zone`), each this system's own — United Kingdom, and the machine's
  zone — until chosen. The choices are the zone store's, which Settings may not
  open: the session mints it a read-only delegation of the store it holds
  (`TakeZoneStore`, answered for any application the kernel attests), read
  once and kept.
  The Region row lists every region by name and says how the one it holds
  writes a date and a time (*31/12/2026 and 23:30*); an open list scrolls a
  window of whole rows and seeks a choice as its first letters are typed. The
  Time zone row names the zone the account's clocks read — *London, United
  Kingdom (this machine's zone)* while it follows the machine — and its
  **Change…** opens the time-zone dialog (`tairix_controls::zone`) in an
  owner-modal dialog window: *This machine's zone* first, then every place by
  city, each with the local time there — rewritten as each minute turns while
  the dialog is open — narrowed as a city, region or zone name is typed. A chosen
  place posts at once, as any other choice does. A held value the store does
  not carry is stated as itself and opening the pane never changes it; the
  session refuses an apply that changes either key to one the store lacks.

The document spells every span a person edits in whole units — milliseconds
for the pointer and keyboard, minutes for the idle waits — and every in-memory
and wire form of one is a `Duration64`. The four pointer and keyboard rows
measured in a unit no reader thinks in are sliders with stops, named in words
at either end, and the milliseconds stay the document's spelling alone; each
posts once, where its drag or key step settles, never per pointer sample. A
value set off the offered ladder is offered as itself — a stop of its own on a
slider, a choice of its own in a list — so opening a pane never changes it.

## Absence is stated, never mimed

A control that would change nothing is never drawn. Each pane declares what
backs it, and the three answers are different facts to a reader:

| Backing | What the pane says |
|---|---|
| it composes real controls | nothing — the rows are what it says |
| nothing in this system can serve it | what is missing, and what would have to exist |
| the readings and writes exist, and this surface does not yet compose them | what the pane will show, and where the setting is read or set today |

The stated absences draw through one renderer, quiet and on the surface
behind them with no plate — the same shape every other stated absence in the
desktop takes, because a plate would read as something to interact with.

No pane takes the third answer today: every category this system can serve
composes its own controls, and the rest state what is missing. It stays in the
vocabulary because it is the honest thing for a category whose readings exist
before its controls do.

Some of the categories a desktop should offer have no subsystem beneath them
on this tree at all: there is no Bluetooth stack and no print or scan stack,
and a touchscreen has nothing to set while there is one screen for it to
cover. Theme has its parts — an appearance and a
picture are each set on their own panes — but no model that names them
together, and no accent palette to choose. So those categories are present,
reachable, and honest: each states what is missing and what would have to
land.

## Sound

Sound is two panes: **Output & Input**, the sound devices, and **Sound
Effects**, the desktop's own sounds.

### Output & Input

The devices pane is three plates built from what the audio service answers.
**Output** and **Input** are one plate each however many devices there are:
*Device* chooses which one the direction uses — every sink or source by name,
devices that share a name told apart by a count — and *Volume* and *Mute* set
that device. Choosing a device makes it its direction's default, so the plate
then shows that device's own controls. *Mute* is a checkbox: checked, the
volume stands at the bottom of its travel and is disabled, since nothing is
heard; cleared, it is back at the level the device was left at, which the
service kept — the rule the icon bar's volume panel draws by too
(`tairix_audio::volume::control_permille`). **Recording** names the user's own
live captures and counts everyone else's (the machine's `AudioCapture` count
less the user's own), or says that nothing is recording.

Its controls are the one write path that is not a document: each acts on
`audio-v1` directly (`SetDefault`, `SetLevel`, `SetMute`), because the audio
service, not the desktop session, owns a device's controls, and it admits them
for the session holding the room the device serves. Settings holds no
capability for them; a device another session's room holds is drawn disabled
under an Authority Mark.

A change shows at once. A mute or a level brings the rows it touches in line
in place and reports only those, and choosing another device builds the plate
again, since it now shows another device's controls; the reading that follows
confirms or corrects either. A level moves the device live as its slider is
dragged, its figure following the drag, and settles where it rests. The round
trips run on a worker over `tairix_audio::stream::ControlQueue`,
one in flight and the latest control of each kind for each device winning
meanwhile, so a drag costs one request at a time. A change that settles on the
output — where a drag rests, a key step, an unmute — is asked with
`ControlQueue::ask_confirmed`, and once the trip that carried it lists the
default output sounding at that level the window cues `VolumeFeedback`
through its own `PostedCues`, collecting the answer on its loop's wait-set, so
the reader hears the new level and nothing waits for the sound; a refused
change, a mute, an input and a change made anywhere else are not heard. A
reading that lands
mid-drag, or while a list is open, is held until the reader lets go rather
than rebuilding the row under the pointer. The `AudioDevices` and `AudioCapture` notices re-read the
pane whenever anything moves, whoever moved it. Settings remembers nothing:
the desktop session follows the same notices and keeps the user's choices.

### Sound Effects

The effects pane is the user's own sound choices, which their desktop session
keeps and hands the cue authority while it holds the seat (`plans/SOUND.md`
SND23), on two plates. **Sound Effects** holds what applies to every sound
effect — the switch, the theme (the installed themes, and the one in effect
though no store holds it) and one *Volume* — and then *Play feedback when the
volume changes*, the switch of the volume's own feedback, which is no effect
(`tairix_soundtheme::is_effect`); its footnote says the start-up, sign-in and
sign-out sounds are the machine's, since they sound while no one's choices are
in force. While the effects' switch is off every row but the two switches is
disabled. **Event Sounds** is one row per sound effect a user decides, each a
single chooser of what it
plays: *Theme sound*, the file chosen for it by its name alone while there is
one, *None*, or *Choose File…*. Choosing the theme's sound or a file is asking
to hear the event, so it turns the event on. *Choose File…* opens the session's
own picker and is a command rather than a value, so the chooser goes straight
back to what the event plays until the session has the file. A chosen file
that cannot be read is named with the reason the theme's sound plays instead.

Its write path is the desktop session's: each change is a
[pinboard](./pinboard.md) sound request rendering only the settings it
changes, and a file is chosen in the session's own trusted picker, so no path
ever reaches this application. The volume asks once, where it settles. The round
trips run on a worker, one at a time (`EffectsAsks`): every setting changed
meanwhile waits with its newest value and goes in the next request together,
so a volume stepped faster than the session answers costs one store a round
trip and the value asked last is the one that lands, while picks and returns
to the theme's sound keep their order. A change shows at once, as the session
will hold it, in the rows it touches — every row but the feedback's, for the
effects' switch — and once it
is answered the pane reads the choices again, so it shows what the session
holds rather than what was asked; a reading that lands mid-drag or while a list
is open waits for the reader to let go, as the devices pane's does.

## On a running machine

The `settings_qemu_aarch64` vertical opens Settings from the capsule's system
menu and photographs it on General, on Lock Screen, on a stated absence, and
on Storage —
reached past the fold of the strip by the strip's own scrollbar — each dump
gated on the desktop session's witness that the frame carrying that pane's
title is on screen. It then pages the strip back up, chooses the appearance
the desktop did not boot in on Appearance and photographs the desktop redrawn
in it. It shrinks the window by its corner, asks Displays for the largest size
the output offers below its own, keeps the trial with `Enter`, and photographs
the desktop drawn at that size, compared pixel for pixel with that size's own
wallpaper resampled onto the output. It passes only once the desktop's
published settings document has been committed three times: for the
appearance, for the kept resolution, and for Compact density chosen on
Appearance after the last photograph.

## Authority map

One row per pane: what backs its readings, where a change goes, and what a
refusal looks like. `plans/NEW-DESKTOP-SETTINGS.md` §2 is the full table and
the staged source of truth; the shape of it is:

- **read-only panes and plates** (About, Date & Time, Storage, Network
  Shares' NETWORK SHARES, File Sharing's THIS COMPUTER) render a reading, or render
  *unmeasured* when the reading could not be taken — never a fabricated zero.
  About states the machine's name, machine id, OS version, uptime, processor
  and memory, each from its own ungated `sysinfo-v1` query, so one refusal
  costs one row rather than the pane; Date & Time states the wall clock and
  which source it came from. Both are read on a worker as either pane comes
  on show, so the uptime and the clock are as of the reader's looking, and
  every information-service query the window makes is answered or read as
  timed out within the one bound a loop that must not stall waits
  (`tairix_procinfo::ANSWER_WITHIN_NS`): a stalled service costs a reading,
  never the window, which opens on whatever has arrived. Storage draws
  one card per mounted volume not withheld from the user, from the ungated
  `MOUNT_LIST` query, derived by
  the shared volume view model every other surface reads, so it needs no
  capability beyond the two the bundle already requests; the per-device I/O
  counters that do need `CAP_SYSINFO_KERNEL` stay the Switchboard's alone.
  The walk is an IPC round trip, so it runs on a worker and the pane draws
  what has arrived rather than waiting;
- **user-scope panes** (Appearance, Wallpaper, Files, Displays, Lock Screen,
  Screensaver, Notifications, Keyboard, Mouse, Trackpad, Accessibility,
  Language & Region) post a
  document to the desktop session, which validates it, applies it and persists
  it to its own published app-data scope; the desktop adopts a change only
  after the write succeeded, so memory and disk cannot diverge. A resolution is
  persisted only once its trial is kept;
- **machine-scope panes** (Login & startup, Caching, TCP/IP, Ethernet, DNS,
  Raspberry Pi, File Sharing's shares, Network Shares' CONNECTING TO SERVERS,
  Wi-Fi's THIS COMPUTER)
  ask the console's elevation broker to
  re-authenticate an
  account that may, and run the same `configure` program the command line
  uses, so the CLI and the GUI are literally the same writer. They are
  **staged**: a choice edits a working copy, the pane's action band says how
  many rows differ, and **Apply** asks for an account once and runs
  `configure` once, carrying every changed key — so the document is rendered
  a single time and a group of settings can never be left half written —
  each with an `--expect` of the value it was staged against, so a change
  another landed meanwhile is refused rather than overwritten. A
  refusal leaves the working copy intact and states why, and the store is
  read again: a staged change whose setting another moved goes, said on its
  row; nothing is reported applied that was not. The two stores differ only in how they are *read*:
  the boot-time one is read from the kernel (the ungated
  `system_config_read`) on a worker of its own and parsed with `lib/sysconfig` — again whenever the settings service's
  `Configuration` notice says it moved, so a pane follows a change made with
  `configure` or another window as it happens, a change the reader staged
  carried onto the new reading unless the store's own value for that setting
  moved under it. A reading the store could not answer leaves the pane as last
  read and is asked again on the information readers' widening schedule while
  a pane staging it is on show; a document refused as it stands waits for the
  next move — while the network one is not public at all and is answered
  by an authenticated run of the same tool (above). Either way
  the row and the writer read one engine, so what a row shows and what the
  tool would set cannot disagree;
- **kernel-scope panes** (Date & Time, Users & Groups, File Sharing's SMB
  SIGN-IN) ask for the program that owns the change, never acquiring the
  capability here. Date & Time's action band opens `datetime.app` and leaves
  it running. Users & Groups asks for the account tools instead: the listing
  `users -l` prints, to read what no unprivileged caller may, and one
  `usermod` or `passwd` run to write it; File Sharing's sign-in plate reads
  the same listing and writes with one `usermod --smb-sign-in` run. They
  reimplement none of them;
- **the Sharing pane's services** ask for the service manager's own tool,
  `servicectl`, to enable or disable one service, so the enrolment record
  stays the one place a service is turned on or off;
- **device-scope panes** (Output & Input, Wi-Fi's radios and remembered
  networks) act on the service that owns the devices — `audiod`, `wland` —
  which admits each change by the window's kernel-attested origin; Settings
  holds no capability for them, and asks what it may do so a control it may
  not use is drawn denied.

Settings collects no administrator's password and sees none. Every privileged
action is one of a closed set of **system tasks** (`window_ipc::SystemTask`) it
asks the desktop for through its window: changing the machine's configuration
with the pairs it staged, changing one account or its password, showing the
network addressing, showing the accounts, turning a sharing service on or off,
or opening Date & Time. The one password it ever sends anywhere is the one typed
to turn an account's SMB sign-in on now, which goes to the broker's
`VerifyAccount` and authorises nothing. The task is all that crosses —
no program path and no prompt wording — so the desktop decides what runs and
says in the system's own prompt what is being allowed, naming Settings as the
one asking (`docs/src/desktop/session.md`). The answer arrives once, as
`WindowEvent::Authorised`, and a captured listing is fetched whole with
`TakeAuthorisedOutput`. One task is asked at a time; a refusal states its
reason in the action band and leaves the working copy to apply again, and a
prompt the reader cancelled changes and says nothing.

The masked password row of Users & Groups steps its marker's dots on the
window's own clock: the event loop stamps each key as it takes it, parks no
later than `Shell::secret_deadline_ns`, and on that wake presents only the
field `Shell::advance_secrets` repainted.
