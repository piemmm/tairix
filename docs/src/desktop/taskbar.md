# Traditional desktop taskbar

The taskbar (`userland/gui/taskbar`, crate `tairix-taskbar`) is the
GNOME/Windows-style bar at a configured screen edge (`AGENTS.md` §10,
`PLAN.md` Stage 7, `plans/NEW-TASKBAR.md`). It floats clear of the three
screen-facing sides by the theme's `Metrics::taskbar_margin` and keeps its
normal thickness on the work-area side. This page describes the **layout,
model, and rendering**: the geometry of every region, pointer hit-testing for
input routing, the program-library popup / application-strip /
notification-area / Switchboard-tray state machines, the four **menus** it asks
the desktop to open, and painting those regions — including the clock label's **text** — into a
themed pixel surface, plus **routing** pointer, scroll, and key events into
taskbar actions and drawing **notification-icon
artwork** (scalable, themeable vector glyphs) and the desktop's **icon
artwork** (the shipped class masters and each application's own bundle
icon, read and decoded by the session and blitted here).

## Where it sits

As a `userland/gui/*` crate the taskbar depends only on `lib/*`: the shared
[`tairix-geometry`](../lib/overview.md) coordinate types, the shared
`tairix-raster` rasteriser (the premultiplied-alpha `Color`/`Surface` the
window manager also paints with), the shared `tairix-font` text rasteriser
(the built-in bitmap face and glyph blitter, `AGENTS.md` §16.4), the shared
`tairix-input` event vocabulary (the same `PointerButton`/`InputEvent`/`Key`
the window manager routes), the shared Reactive Alloy control vocabulary
(`tairix-controls`, `plans/GUI-CONTROLS-DESIGN.md` — the leading launcher
buttons and the launcher's panel, search field, sidebar tabs, icon tiles,
list rows, and scrollbar; the
[widget gallery](widgets.md) is its worked reference), the
program-library catalog engine ([`tairix-proglib`](../lib/proglib.md) — the
typed `Catalog` the popup lists), and the shared
[`tairix-theme`](theming.md) definition. It never depends on the window
manager or on any sibling userland crate, and nothing depends on it in turn
(`AGENTS.md` §17.4, §17.3) — the desktop is an optional, one-way-dependent
frontend, so a headless image simply omits it.

The taskbar holds no authority and performs no I/O: pressing a launcher or
choosing a library entry only *reports* a typed `TaskbarResponse`, and the
[session glue](session.md) — which reads the catalog stores and holds the
spawn capability — resolves and performs the action.

## Layout

A `TaskbarConfig` fixes the screen `Edge`, the bar `thickness`, and the
per-region extents. The edge fixes the bar's `Orientation`: a top/bottom bar
runs horizontally (its long *main axis* is `x`), a left/right bar runs
vertically (main axis `y`). Regions are laid out along the main axis and the
code is otherwise orientation-agnostic.

`TaskbarConfig::bottom_bar` is the house style: a **48** logical-pixel
thickness, 24 notification icons, an 80 clock, and the one `ICON_SLOT_EXTENT`
of 48 for every slot that holds a single picture — the leading launcher, each
application slot, and the trailing account capsule. That extent is named once
rather than per region, so the two ends of the bar carry the same-sized icon by
construction. Nothing sizes an icon from the thickness itself — every slot
spans the bar's content strip and each control sizes its own icon off the plate
it is given (`icon_side`), so a change to the thickness moves the icons with it
and nothing needs re-tuning.

`BarLayout::compute` insets the bar by the theme's `taskbar_margin` on the
three sides facing a screen edge: left, right, and bottom for a bottom bar;
top, bottom, and left for a left bar; and the corresponding sides for the
other edges. The margin is `5` logical pixels in both built-in themes and is
scaled through `Scale::scale_length`. The fourth side faces the work area, so
the bar keeps its thickness there. If the screen is too small for the margin,
the layout clamps it and still produces a bar.

The bar's own rim is spent before anything is placed on it: `compute` lays out
the bar's rectangle, then places every region through a placer pulled in by one
`plate_border` on both axes, so a hovered or pressed slot's plate cannot wash
over the surface's edge. `BarLayout::bar` stays the whole rectangle, rim
included, and hit-testing reads it — a press on the rim reaches the bare bar.
A bar too thin to spare two rims keeps its content rather than the inset.

From the leading end to the trailing end:

- **Library button** — the permanent leading launcher: the nine-tile-glyph
  invoker that opens the program-library popup.
- **Separator** — a one-pixel rule immediately after the Library button,
  dividing it from the application strip (see *The separator rule*).
- **Application strip** — the flexible region holding one fixed-width
  icon-only slot per *running application* in the order the session first saw
  each of them. The **leading slot** (`bar.apps[0]`) is the autostarted
  **file manager**, which runs windowless at start and opens a window on demand
  (see *The application strip*).
- **Notification area** — status/notification icons, packed immediately
  before the clock. The transient notifications behind its popover are keyed on
  the producer's attested process instance and bounded — at most
  `NOTIFICATIONS_MAX` in all and `SOURCE_NOTIFICATIONS_MAX` from one source,
  a raise past either refused — and the session holds them to the user's
  notification policy ([session](session.md#the-notification-intake)). They
  leave by themselves (see *How a notification leaves*).
- **Clock** — immediately before the account capsule. A `Clock` model holds
  two lines the caller has already written, the time and the date
  (`ClockLines`), and the heading its menu states; reading an instant in a
  zone and a region's conventions is the session's (`lib/tz`'s `CivilClock`),
  so the bar carries no time ABI. The time is set in the body face and the
  date in the caption face, following the chosen text size. Where the region
  is deep enough for both the date stands beneath the time, else beside it
  (`ClockFaces::stacks`, the one rule the room and the drawing share). The
  region keeps room for the widest each line can be in its conventions —
  samples the caller states with `Clock::set_widest`, measured with every digit
  as wide as the widest — so the clock holds still as minutes and days turn: on
  a horizontal bar at least `clock_extent` and as wide as the lines need, on a
  vertical one at least as tall as both lines. A line the region cannot hold
  whole is not drawn, because a time or date cut short reads as another; the
  time comes first, and the date is drawn only with it.
- **Account capsule** — anchored to the very trailing end, immovable
  (`plans/NEW-TASKBAR.md` T9). The `SwitchboardTray` model derives the shared
  `tairix-controls` `TraySignal` capsule from the Switchboard service's
  tray-signal summary plus the session's unresponsive count — one pure
  derive, dominant state hung > pressure > jobs > recovery > calm, with the
  working seam / pressure rail / recovery posture composed orthogonally, and
  an absent service deriving the calm capsule (fail closed). It wears the
  signed-in account rather than a system glyph (see *The account's identity
  disc*). Its slot is
  computed **first** among the trailing regions, so the clock, the icons, and
  the applications can never displace it — only the permanent leading launchers
  outrank it on a degenerate screen. Hover expands the capsule's instrument
  readout, presented like the other popovers
  (`Taskbar::tray_readout_layout`), and a press resolves as a tap or a hold
  (see *The Switchboard capsule's tap-or-hold gesture*).

`BarLayout::compute` turns the config plus the current application and icon
counts into the screen `Rect` of every region. All arithmetic saturates, so a
pathological screen size or extent fails closed *inside* the bar rather than
wrapping (`AGENTS.md` §2.9); a launcher, application, or icon slot that does
not fit its region is `Rect::EMPTY` and therefore never hit, and the trailing
regions clip against the permanent leading launchers (never the reverse), so
a degenerate screen shrinks the clock and icons to nothing — and, last of
all, the Switchboard capsule — rather than overlaying them on a launcher.
`BarLayout::hit_test`
maps a pointer to the `Hit` element under it (the Library button, the Files
button, an application index, a notification index, the clock, or the
Switchboard capsule), which
is what input routing dispatches (see *Input routing*).

## The separator rule

The program library is the bar's one *system* launcher; the file manager is
an application. `BarLayout::separator` states that grouping
with a single rule immediately after the Library button, so the leading end
of a horizontal bar reads

```text
[ library ] | [ files ][ app ][ app ] ...
```

and a vertical bar reads the same way top-to-bottom, the rule crossing the
bar instead of standing along it. It is one region among the others, laid out
once and read by both the painter and the tests:

- **Thickness** — one `border_thickness` along the main axis, scaled like
  every other length and floored at one physical pixel, so the rule is still
  drawn at a sub-unity scale.
- **Length** — the bar's thickness less one `control_inset` at each end, so
  the rule stops short of both long edges and never runs into the bar's
  rounded ends.
- **Gutter** — the rule plus one `control_gap` on each side. Files, the
  application strip, and every trailing region begin one whole gutter past
  the Library button; the trailing clip floor moves with them, so a
  degenerate screen still collapses the clock and icons before the launchers.
- **Colour** — the theme palette's `border`, the same role every other
  separator on the desktop uses.

The rule is decoration, not a control: `hit_test` has no case for it, so a
press on the rule or in the gutter around it reaches the bare bar and is
`Ignored`. A bar too short to reach the rule, or too thin to inset it, lays
out `Rect::EMPTY` and simply draws nothing — the launchers keep their places
either way.

## The account's identity disc

The trailing capsule draws the account the session is signed in as. The
embedder names it (`DesktopShell::set_account`) and the bar keeps only the one
character it draws: a name is not an identity the bar could act on, and
holding just the mark means a live update cannot put a name on a surface that
never shows one.

The name it is given is the account's **shown** name — the human-readable name
from its record, or its login name when the record carries none
(`tairix_users::UserRecord::shown_name`) — which login exports beside `USER` as
`tairix_abi::ENV_SHOWN_NAME`. It is deliberately *not* `USER`: the login name
is what a broker is offered, and marking the capsule from it left the same
account reading `R` on the desktop and `S` on the screen the person logged in
on. The login screen's tile, the screen lock's prompt, and this capsule all
take the same string, so one account has one mark.

The picture is the account's **circular identity disc** — the shared
`tairix_icon::monogram_disc`, the same generator the login screen's account
tiles and prompt draw through, so the mark a person signed in as is the mark
they then live with. It is drawn in the theme's accent over `on_accent`, at
exactly the side it is produced for, so nothing scales or crops it. Nothing
sets a picture on an account yet; when something does, it resolves through this
same disc and stays a circle.

It is produced a `DISC_CLEARANCE` *inside* the icon square, and centred there
by the shared icon slot. Shipped artwork is authored with a little room inside
its own square — the program-library master's mark reaches about 93% of its
side — while a generated disc fills whatever square it is given, edge to edge,
so a disc at the full side reads a size larger than the launcher opposite it.
The clearance is a logical length, and the square scales too, so the two ends
of the bar keep the same proportion at every density rather than the disc
swelling as the desktop grows.

The disc is built by the paint that draws it rather than cached, so it is right
by construction at every theme, scale, and account: one round-rect fill and one
cached glyph over a few hundred pixels, against a repaint that already fills
the whole bar. A cache would be a fourth invalidation surface for a picture
that costs a fortieth of the frame it appears in, and one a theme switch could
leave stale.

Resolution is total and the disc always exists: an account name that yields no
character still marks the disc (`?`), so the capsule can never be blank. Only
where a picture of that side cannot exist at all does the capsule fall through
to `IconKind::User`'s built-in bust glyph. The disc outranks the shipped
class-artwork tier: no generic picture stands in for a person, so the capsule
asks the artwork lookup for nothing while it has a disc. Both the capsule and a
running application's slot resolve their own-picture-then-class order through
one helper, so the two cannot diverge.

## Semicircular ends

The bar is a **stadium**: its two ends are semicircles, not rounded corners.
`BarLayout::corner_radius` is therefore half the bar's own thickness — derived,
not themed, because a themed number could only ever coincide with the shape.
The bar rounds itself at that radius: its rim is laid last, as the plate's
edge, so the end slots — ordinary plates hard against the ends — end at the
bar's own arc, and the window manager takes the surface as already shaped
(`Corners::Painted`), reading the radius only as the silhouette its frost
follows. The shared coverage path clamps a radius to half the shorter side, so
the derived radius *is* the stadium and the two agree by construction.
Because the bar floats clear of the screen edges it faces, both ends curve
against the wallpaper. Both round through `lib/raster`'s one coverage path;
there is no second rounded-corner implementation (`AGENTS.md` §2.2). A side bar
is the same rule across its own thickness: its top and bottom are the
semicircles.

## The owned theme

The bar owns a copy of the active `Theme` (`Taskbar::theme`), adopted at
construction and swapped by `Taskbar::apply_theme`. Layout, hit-testing, and
painting all read that one copy, so the metrics a hit-test assumes and the
metrics the painter draws can never come from two different themes.

Both take `Theme::floating`, so the ground for floating chrome is adopted once
and every surface the bar paints — and every control on them — is translucent by
construction, with no control told separately and none left an opaque patch (see
*Floating chrome*).

## The per-surface repaint latch

Pixel-only state changes (a launcher hover, a popup scroll or edit, a theme
switch) set a **repaint latch**, and the embedder drains it with
`Taskbar::take_repaint` to re-present exactly when something changed — one
present per visual change, no per-frame busy repainting (`AGENTS.md` §2.16).

The latch is a `TaskbarRepaint`, and it names **each rendered surface
separately** rather than carrying one "something changed" bit — and for each it
carries *what of it* is owed, as the shared `tairix_controls::damage::Repaint`
account:

| Surface         | What it is                                            |
| --------------- | ----------------------------------------------------- |
| `bar`           | the bar strip itself                                   |
| `library`       | the program-library popup                              |
| `picker`        | the hover window picker                                 |
| `notifications` | the notification popover                               |
| `readout`       | the Switchboard capsule's expanded instrument readout  |
| `sound`         | the volume panel                                       |
| `network`       | the network signal's readout                           |
| `wifi`          | the Wi-Fi panel                                        |

Each account is either `Whole` — every pixel, which is what a change to the
*model* owes when it has no rectangle smaller than the surface, such as a new
clock label — or `Parts(region)`, the rectangles a *control* reported it
repainted, in that surface's own pixels. An empty `Parts` is a surface whose
pixels on screen are already current.

`TaskbarRepaint::NONE` and `::ALL` are the two extremes, one constant names
each single surface whole, `any()` asks whether anything is pending, and `|` /
`|=` compose latches, so a mutator touching two surfaces latches both in one
expression.

**Where a `Parts` account comes from.** A control reports its own repainted
bounds into the shared damage sink (`tairix_controls::damage`), in the *screen*
coordinates its layout put it at. The bar's input sites then route what came
back onto the surfaces those controls draw on, restated in each surface's own
pixels: `track_hover` routes to the bar and to the capsule's readout, the capsule's
click path to the same two, the picker's cell hover to the picker's panel.
Which surface a report belongs to is answered by the code that laid the control
out, never guessed from geometry — and a reported rectangle that lands outside
the surface names none of its pixels, so a collapsed readout (`Rect::EMPTY`)
owes nothing.

**A model change owes a `Parts` account too, wherever the model knows which
item moved.** The session re-derives the application strip on every wake that
*could* have changed it, and resolves every shown launcher program before every
paint, so a model change is far more often a no-op than not: `set_apps` and
`set_library_artwork` compare what they are handed against what is there and
owe only the slots and tiles whose drawn state actually moved — nothing at all
for a push that changed nothing. A changed slot *count* re-lays every rectangle
inside the strip, so that owes `app_strip`, which is the region that changed
rather than one slot's damage. The launcher reports its own rectangles for every
event it routes ([below](#repaints)).

**Why per surface.** The surfaces are unequal in cost: measured on the host in
release at 1920 × 1080, painting the launcher whole over forty programs takes
about 525 µs and the bar about 100 µs. With a single boolean the embedder
could not tell which had changed, so it re-rendered and re-pushed all of them
every time, and a pointer moving over one small popover paid for every surface
and a recomposite of every window rectangle. Naming the surface lets the
presenter repaint the one that changed and leave the others exactly as the
compositor already has them; naming the *rectangles* on it lets a hover cost
the control it moved rather than the strip that control sits on.

A menu is **not** among them: every menu is the desktop's own chain, so the bar
has no menu pixels to latch.

**The contract.** Every change that alters what a surface draws latches the
parts of that surface it moved — the whole surface only when it re-lays it —
and a change touching several surfaces latches each:

- a hover moving between bar buttons or application slots → those controls'
  rectangles on `bar`;
- a highlight moving inside the open hover window picker → `picker`;
- opening or closing the launcher → `library`, and the Library button's own
  rectangle on `bar` (it reads as held open while the launcher shows);
- a notification raised or withdrawn, and each frame of a card moving into its
  place or out of it → `notifications`; the bar draws no notification, only
  the status signals;
- a status signal changing → its own slot on `bar`, and the whole `bar` when a
  signal appears or goes, since the bar lays a slot for each;
- the clock turning → its own rectangle on `bar`: it keeps room for its widest
  reading, so nothing beside it moves; a change to that room
  (`Taskbar::set_clock_widest`) re-lays the whole `bar`;
- a Switchboard tray summary, unresponsive count or account change → the
  capsule's own slot on `bar` when it moves the capsule's glyph, state, badge
  or disc, plus `readout` while the readout is expanded and the reading moves
  anything it draws;
- a theme swap, or an edge or resize through `Taskbar::set_config` → `ALL`,
  since every surface draws from the palette and anchors off the bar's
  geometry — though a theme that differs only in its motion latches nothing
  (`Theme::draws_like`), since no resting pixel moves with it.

A missed part leaves stale pixels on screen, and a part the change did not
move costs a repaint of pixels nobody can tell apart, so every latch site names
exactly what moved; scoped repaints are proven to land the pixels a whole paint
lands. Because the contract holds at every mutator, the embedder may present
*strictly* from the drained latch — and present nothing at all when it is
empty.

The tray is the one place that latch is drawn *tight* rather than generous,
and only because the tightness is proven rather than assumed. The Switchboard
service publishes a reading every couple of seconds whether or not anything
visible moved, and on a calm desktop the only thing that does move is the
readout's value line — so a generous latch repainted the full-width bar, on a
cadence, for pixels indistinguishable from the ones already there. The capsule
is gated on `TraySignal::draws_same_capsule` instead, which is exact by
construction and drift-guarded byte for byte (see
[the controls library](../lib/controls.md)); the bar is not repainted for a
figure only the expanded readout draws.

Every input a surface draws is handed over by value and compared, so no borrow
has to assume a change: the clock's reading and room, the tray's facts, the
status signals, and the launcher's catalog, facts, shelf and running set
(`set_library_catalog` and its siblings), which the session re-reads on every
open, so the same values handed again must cost no repaint. The one `&mut`
accessor, `tasks_mut`, latches nothing, because no surface draws from the task
list: the capsule's task cycling and which slots open a picker read it, and a
slot's look comes from `set_apps`. The
crate-internal routing seams the input router borrows the launcher and the
volume panel through (`library_routing_mut`, `sound_routing_mut`) do not latch
either, because the router latches from the outcome the sub-model reports,
which is what keeps a pointer sample over the open launcher from repainting
it.

`Taskbar::report_library_shown` is that same opposite, for the one thing an
embedder does on **every** published frame: firing the launcher's one-shot
"shown whole" witness. Recording that a frame was seen changes no pixel, so it
has its own non-latching route; one that latched would dirty the launcher on
every frame, so the next frame recomposed it, published, and dirtied it again —
a desktop that never settled.

That leaves exactly one thing the embedder still owns: the desktop `Scale`,
which the compositor passes per layout and render call rather than being bar
state, so a scale change is the caller's own and it knows it dirtied
everything.

## Rendering

`TaskbarRenderer::paint` paints the taskbar into a `tairix-raster` `Surface`
sized to the bar using the taskbar's own theme, filling each region with a
colour role from the `Palette`. Its last argument is the caller's
`tairix_icon::IconArtwork` lookup — the session's decoded artwork, or
`NoArtwork` on a system that has none (see *Icon artwork*, below):

- the bar background is the shared floating-surface plate laid frame-last
  (`tairix_controls::paint_framed_surface_plate`): the `surface_raised` ground,
  then everything the bar seats, then a rim one `plate_border` thick in the
  palette's `rim` as its edge — the rim and ground every popup it opens wears.
  Both are laid down through `ground_fill` at the palette's `chrome_alpha`, so
  the blurred backdrop reads through the edge as well as the middle, and the rim
  rounds by `BarLayout::corner_radius`, so nothing seated at either end reaches
  past the stadium;
- every icon on the bar is **bar-seated** (`PlateSeating::Bar`): it wears no
  perimeter in any state, and no plate at all while it has nothing of its own to
  state, so the strip reads as one bar rather than a row of boxed buttons. A
  hover raises the shared pointer wash (`surface_hover`, one clear step from the
  bar's own fill), a press compresses it (`surface_pressed`), and keyboard focus
  keeps the resting fill and draws its ring inside the slot. The rule itself
  lives in `tairix-controls` (`plans/GUI-CONTROLS-DESIGN.md` §10), not here — the
  bar chooses the seating and nothing else;
- the **Library button** is the shared `tairix-controls` `IconButton` in the
  quiet `Neutral` role, carrying the shipped `Library` artwork over its
  nine-tile glyph — compressed while its popup is open, washed under the
  pointer;
- the **separator** is filled in the palette's `border` colour,
  through a plain `Surface` fill — the renderer draws the laid-out
  `BarLayout::separator` rectangle and knows nothing of the gutter
  arithmetic behind it (`AGENTS.md` §2.2);
- each **application slot** is one shared `tairix-controls` `TaskbarItem` —
  the bar's application buttons have exactly one visual recipe
  (`AGENTS.md` §2.2), and that recipe is icon-only: a centred icon sized off
  the plate, no label, in a slot the same extent as a launcher's, so a run of
  applications reads as one strip of equal icons. The application's label is
  model data (`AppSlot::label`) a context surface reads, never ink on the bar,
  and a slot carries **no** presence, focus, or minimised mark: it rests as a
  bare glyph on the bar and washes lighter under the pointer, and nothing
  else;
- each slot's per-application **artwork** (the owning bundle's icon, read and
  rasterised by the session through the sandboxed icon pipeline — see
  [the session](session.md)) is blitted through the control in place of the
  built-in glyph. It comes from the bundle the kernel attested owns the
  process, so an application is recognised by its own picture;
- each **picker cell** is one shared `tairix-controls` `WindowPreview`: a
  captioned thumbnail of that window's last presented frame, scaled by the
  session to the cell's own thumbnail rectangle, falling back to the
  application's class glyph when a window has no frame yet, and leading its
  caption with the desktop's own **minimise mark** when the window it stands
  for is minimised (the one definition of that mark, shared with the title
  bar's minimise command);
- each notification icon slot draws a **scalable vector glyph** (see
  *Notification icons* below), tinted in the **muted** foreground colour;
- the **Switchboard capsule** is the shared `tairix-controls` `TraySignal`
  drawn in its slot — its shipped `switchboard` artwork (the built-in mixer
  glyph where the system ships none) with its live badge, seam, rail, and
  beads, bar-seated like every other icon on the strip, so it carries no
  outline of its own — and `TaskbarRenderer::paint_tray_readout` paints the
  expanded instrument readout as its own popover surface, rounding itself at
  `ReadoutLayout::corner_radius`.

On top of those plates, the renderer draws **text** with the shared `tairix-font`
`BitmapFont` (the built-in Inconsolata EX + M PLUS 1 Code + D2Coding + Noto Sans
Hebrew family): the clock's lines, centred in the clock region, are the only text
on the bar — an application slot draws its icon alone, so nothing can spill into
a neighbouring slot. Glyphs are composited through `tairix-raster`'s one
premultiplied-alpha `over` path — no blitter or colour
algebra is duplicated here (`AGENTS.md` §2.2).

The window manager presents the surface as already rounded, at
`BarLayout::corner_radius`: the bar's rim is its edge, anti-aliased once by the
recipe that laid it, where a compositor cut over it would have weakened that
edge a second time. Region rectangles are screen-space; each is translated
into the bar's
local surface space, the translation saturates, and `fill_rect` clips, so a
degenerate layout paints nothing rather than panicking (`AGENTS.md` §2.9).
Switching themes simply re-renders with the new palette.

`TaskbarRenderer` is a small stateful object — the region fills and the clock
are cheap to repaint every frame, but the vector notification glyphs are not,
so it holds a `tairix_reclaim::ReclaimCache` of rasterised
glyphs across frames, built by `icon_cache` from the shared
`tairix_reclaim::desktop::disposable_ui_cache` policy: owned by the seat,
bounded by a budget derived from the real framebuffer byte size, dropped
under memory pressure, and wiped on release. The renderer is the right home
for that state: the `Taskbar` model stays pure data. `paint_library` (the
launcher's painter) holds one more piece of it — the content layer a cascade
blends from, painted once per content change and drawn over again in place
while it fits — and drops it when the entrance ends.

## Floating chrome

The bar and every popup it opens — the program-library panel, the hover window
picker, the notification popover, and the Switchboard readout — are drawn with
the floating theme the session derived once for all of its chrome
(`DesktopSession::floating_theme`, which also grounds every menu plate), and the
session asks the compositor for the theme's `chrome_backdrop_blur` — `7` logical
pixels in both built-in themes — behind each surface. Along-bar popup placement is clamped to the bar's own span, so
no popup enters the wallpaper gap.

Every *background* on those surfaces therefore lets the backdrop through: the
hover and press wash under a bar icon, the launcher's tiles, rows and search field,
the readout's *Open Switchboard* button, a notification card, and the scrollbar
channel. Each keeps the colour role it wears when solid — the bar, its context
menu and the readout ground in `surface_raised`, a `Panel` in `surface` — so a
resting row still matches its panel and a hover wash still steps away from it.
What a surface is there to *show* stays solid: icons, labels, a control's rim,
focus rings, role fills, a menu's highlighted command, and the pressure rails
and beads, because each has to read against whatever wallpaper is behind it. A
*surface's* own rim is not one of those marks but its edge, so it takes the
ground's weight — a step lighter than the ground on the dark theme, a step
darker on the light one. Each surface draws one translucent layer, so a floating
panel has no separate header band.

## Icon artwork

Every application icon the bar draws resolves through **one** rule, written
once in `render` rather than restated per slot (`AGENTS.md` §2.2):

1. the artwork the slot carries of its *own* (a running application's own
   bundle icon, a launcher program's own icon, a picker cell's window thumbnail, the
   trailing capsule's account disc), else
2. the artwork the `IconArtwork` lookup holds for the slot's `IconKind` — the
   shipped class master under `/System/Graphics/Icons`, else
3. the control's built-in vector glyph.

The bar reads no file and decodes no image: it *asks* the lookup the session
owns, at exactly the pixel side the slot will be drawn at (`app_icon_side`,
`picker_thumbnail_size`, and the controls' own `icon_side`), so nothing is
ever rescaled at draw time. Because the third rung always exists, resolution is
**total**: a lookup that
answers nothing — `tairix_icon::NoArtwork`, a machine with no
`/System/Graphics`, or a cache that is giving memory back under pressure —
still renders every element, so a headless-graphics or freshly-installed
system stays fully usable rather than showing blank slots (`AGENTS.md` §10,
§2.9).

## How a notification leaves

A notification is there to be read, so it stays as long as reading it takes:
four seconds to be noticed, and 60 ms for each character it shows. A critical
one stays until it is dismissed. An update under its key is read from the
start again.

Only what can be read is counted. A card is read while it is one of the four
in the popover; the ones behind wait their turn. Nothing is read while the
desktop is not on screen — locked, under a screensaver, or behind another
user's session (`Taskbar::set_notifications_seen`) — and the pointer resting
on the popover holds every card until it leaves.

One read long enough, or dismissed by a press, slides out toward the nearer
side of the screen as it fades, and the others then close up; one raised
beside others has them make room and slides in the same way back. Each takes
`NoticePass`. The popover itself rises with the first and sinks away with the
last, as the launcher does (`surfacing`), and catches no pointer on its way
out. A producer's clear, a policy that no longer admits it and a producer
reaped withdraw a notification at once: what it said no longer holds.

The bar reads no clock. The session steps it (`Taskbar::advance_notifications`)
and asks when the next step is due (`notifications_next_step_in`): the next
frame while something moves, the moment the first of the cards has been read
while nothing does, and never while nothing is being read, so a notification
costs one wake to have it leave. `notifications_tests` drives the bar exactly
so.

## Notification icons

The notification area holds an ordered list of status icons, each with a
stable `IconId` and a theme **asset id**. Raising one answers what it did
(`Raised`): shown where nothing was, replaced the content under its key, or
left byte-identical content as it was. Only `Shown` is an arrival, and
`arrival_sound` names the sound its severity makes. When the bar renders, every
notification slot resolves its asset id to a `tairix-icon` `IconKind`
(`IconKind::for_asset`, falling back to a generic glyph for an unknown id,
`AGENTS.md` §2.9), builds the matching scalable `VectorIcon` in the **muted**
foreground colour, rasterises it to the slot size at the active scale, and
composites it onto the bar through `tairix-raster`'s `Surface::blit`. The
glyph is artwork, not a flood fill, so the raised bar background shows through
around it. The icons rasterise through the *same* polygon path
(`Surface::fill_polygon`) the cursors use — there is no second scan converter
(`AGENTS.md` §2.2) — and a slot too small to hold a glyph paints nothing
rather than panicking (`AGENTS.md` §2.9).

Rasterising a glyph is the expensive step, so the `TaskbarRenderer` does it
only once per tint and size: its `ReclaimCache` is keyed by `IconKind` within a
`(tint, pixel-size, set-generation)` epoch (`IconEpoch`), so repeated frames
reuse the cached glyph and only a theme change (new tint), a scale change (new
size), or an installed icon set (new generation) re-rasterises — the
SVG-first "convert once, re-render only on a scale or theme change" rule
(`AGENTS.md` §10), sharing the same disposable-UI-cache policy the window
manager uses for cursors (`AGENTS.md` §2.2).
See [SVG asset decoding](svg-assets.md) for the caching layer and
[Desktop icons](icons.md) for the vector representation and the glyph set.

## The volume signal, its panel, and the recording indicator

The session hands the bar what the audio service reports (`Taskbar::set_sound`):
the default sink — its name, level and mute, and whether this session may
change them — and whether anything on the machine is recording. The bar draws
a `Volume` signal (`VolumeMuted` when muted) while there is a default sink,
and a `Microphone` signal while any capture stream moves frames, from the
`AudioCapture` notice. Both are the session's own pixels, so no program can
hide that it is recording.

A primary press on the volume signal opens `SoundPanel`, a modal popup beside
it holding the sink's name, its level `Slider` and its mute `Checkbox`; a press
on the signal again, a press outside, or `Escape` closes it — though an
`Escape` during a drag first settles the level where it stands. The level moves
live as it is dragged (`SoundAction::Level { settled: false }`) and settles
where it is released, the session asking the audio service for each over one
coalescing queue. Where a change settles — a release, a key step, an unmute —
the session plays the volume's feedback once the service lists it applied, so
the new level is heard ([the cue authority](../userland/soundd.md)). Muting marks the box and drops the level to the bottom of its
travel, disabled, at once; unmuting restores the level the sink was left at
(`tairix_audio::volume::control_permille`). A sink whose room another session
holds is drawn under an Authority Mark and asks for nothing. A report arriving
mid-drag cannot pull the slider from under the pointer, and an output that goes
away takes the panel with it. The panel has its own repaint account
(`TaskbarRepaint::SOUND`) and window, and owes only what its controls report:
a drag repaints the slider, and muting the box and the slider it empties.

## The network signal, its readout, and its menu

The session hands the bar the network report the Switchboard publishes
(`Taskbar::set_network`; see [the Switchboard](switchboard.md#channel)) and
what the wireless service says of the radio the bar speaks for
(`Taskbar::set_wifi`, a `WifiState`; see [the session](session.md#wi-fi)). The
bar draws one signal for the machine's network, ahead of every other status
signal:

- `Network` while an interface that is not wireless has link and a preferred
  address beyond the link and the machine (a link-local, loopback or
  still-tentative address does not connect anything);
- otherwise, while there is a radio, the radio's own: its strength in four
  steps once joined (`IconKind::wifi_signal` over `signal_bars`),
  `WifiJoining` while joining, `WifiDisconnected` while on and joined to
  nothing, `WifiOff` while off;
- otherwise `Network` while any interface is connected, `NetworkOffline` while
  interfaces are reported and none is;
- no signal at all with neither a measured interface nor a radio. A
  Switchboard that may not read the interfaces is not a machine that is
  offline.

Only what the bar draws of the radio moves the signal: a scan finishing or a
join's number moving repaints nothing.

**Hovering** the signal opens its readout (`Taskbar::network_readout_layout`),
a popover window of its own: each interface by name with its condition
(*Connected*, *No address*, *No link*); beneath the radio's interface the
network it is joined to, its signal (`Excellent (90%)`), security and channel,
or a word for where it stands (*Off*, *Not connected*, *Joining home*); then
each of the interface's addresses with its prefix and any state other than
preferred, then how many interfaces the report could not name. A radio the
report does not name is stated after the interfaces. The fact list is built
once per change, so neither a pointer sample nor a paint formats an address.
The readout follows the same
hover rule as the capsule's (`tairix_controls::readout_hover`): it stays open
while the pointer is on the signal, on the readout, or on the bar's rim
between them, and closes once the pointer is anywhere else or leaves the bar's
surfaces. Its plate is sized from the facts plus the rim and padding on every
side (`tairix_controls::plate_content_inset`), so nothing it states is elided,
and held to the room between the bar and the screen edge across from it, so a
long report never runs back over the bar. A signal arriving or leaving beside
the network signal moves its slot; the readout then closes rather than hang
from where the signal was, and the pointer's next motion opens it again.

What the pointer's rest opens never stands beside what a press opens. The two
readouts and the window picker hang from the bar over the place its popups
take, so they go as the library, the volume panel or the Wi-Fi panel opens, and
no motion brings one back until it has closed. A menu takes the pointer from
the bar altogether ([the grab](./menus.md#the-grab)), with the same result.

A **secondary** press opens the network menu, one table
(`network_menu::ROWS`):

| Row | What it is |
|---|---|
| Network Settings… | opens Settings at the pane that configures the interfaces (`tairix_netconfig::SETTINGS_PANE`); disabled *Not installed* until the session attests the Settings component |
| Network Activity… | opens the Switchboard on its Resources section |

A **primary** press opens the Wi-Fi panel while there is a radio, and is
claimed and inert while there is none. The readout has its own repaint account
(`TaskbarRepaint::NETWORK`) and window.

## The Wi-Fi panel

`WifiPanel` is a modal popup beside the network signal (`Taskbar::wifi_layout`,
its own window and repaint account `TaskbarRepaint::WIFI`), built again only
when a `WifiState` changes what it draws (`tairix_wlanclient::drawn_status`,
`networks_draw_alike`) and only while it is open: a scan finishing, a join's
number moving or a signal staying within its bar builds nothing, and a closed
panel builds from the latest reading as it opens.

- the radio's `Toggle`, then a line stating what it is doing in the wording
  every surface shares (`tairix_wlanclient::Standing`: *Connected to
  “home”*, *Joining “office”…*, *Not connected*, *Off*) with
  *Disconnect* beside it while it is joined, *Stop Joining* while it joins
  (`Standing::leave_label`);
- the nearby networks, at most `PANEL_NETWORKS_MAX`, in the order every
  surface lists them (`tairix_wlanclient::listing_order`): the one joined,
  then those remembered, then the rest this system can join, then those it
  cannot, each by strength and then by name. A row carries the network's strength,
  its name as `ssid_shown` spells it, the secured mark (`ListRow::with_mark`,
  `IconKind::Secured`) where it asks for a passphrase, and *Connected*,
  *Joining*, *Name mixes scripts* (a name that may pass for another's,
  `ssid_mixes_scripts`), *Not supported* or *Known*. A network hiding its name
  is not listed: it is joined by name;
- *Other Network…* and *Wi-Fi Settings…*, the second disabled until the
  session attests the Settings component.

Opening the panel asks for a scan (`WifiAction::Scan`) when the radio is on
and the session may change it. Each control asks the session for one
`WifiAction` — `SetRadio`, `Disconnect`, `Join` (a row; the network joined
asks nothing), `JoinOther`, `OpenSettings` — and the bar changes nothing
itself. A join or Settings carries the user on, so the panel closes; turning
the radio or leaving a network is watched in place. A session the wireless
service leaves reading only sees every control that would ask it for a change
denied (`AuthorityState::Denied`) and the service's own sentence why, and asks
nothing; *Wi-Fi Settings…* still opens the Settings pane, which denies the same. The arrows and Tab move
the keyboard between the parts it may rest on, Space or Enter act, and Escape,
a press outside or on a status signal, or the radio going away closes it.

A reading that would reorder the networks while the pointer rests on them
keeps each row where it stands, and the reading's own order shows as the
pointer leaves them. A control's change repaints that control alone: a hover
crossing the list repaints the two rows, never the frosted plate. Each row asks
the shared artwork cache for its strength and its padlock as it paints, so no
paint rasterises a glyph, and a picture landing for one repaints the rows that
draw it (`Taskbar::adopt_icon_artwork`).

## The program-library launcher

`LibraryPopup` is the launcher the Library button — or a lone tap of the Meta
key — opens (`plans/NEW-TASKBAR.md` T5, T22–T24). It is a pure model over
what the session hands it: the **resolved** program-library `Catalog`
(`set_catalog`; the machine store merged with the user's overlay, see
[the program library](../lib/proglib.md)), each entry's manifest facts
(`set_facts`: purpose, version, author), the account's `Shelf` of favourites
and frequently used programs (`set_shelf`), and the bundle directories
running now (`set_running`), which it matches against the catalog it holds,
so a catalog handed after a program started still marks it. It never touches
the VFS and holds no authority: every choice
leaves as a typed `TaskbarResponse` — `LibraryLaunch`, `LibraryLaunchElevated`,
`LibraryEdit`, `CreateDesktopShortcut`, `OpenMenu` — that the session carries
out under its own authority.

Opening is deterministic: the query cleared, *Home* shown from its top, and
the keyboard on the search field, so the same catalog and shelf always present
the same way.

### Layout

A `SearchField` across the top; a vertical `Tabs` sidebar — *Home*, then a
*Folders* group with one tab per non-empty folder and its count; a scrolled
content pane; and a one-line details strip at the foot naming what the
highlighted program is for, its folder, and whether it is running. The panel
is a fixed 720 × 560 logical pixels capped by the room beside the bar, so
typing never makes it jump, and it opens outward from the Library button on
every edge. A panel that cannot hold the sidebar beside a usable pane, or the
sidebar's whole strip, drops it, and *Home* still lists everything.
`LibraryLayout` is computed once and read by painting and hit-testing alike;
the chrome overhead is probed from the shared `Panel`, every length goes
through `Scale::scale_length`, and all arithmetic saturates, so a degenerate
screen draws chrome over an empty pane rather than panicking.

### Pages

*Home* lists the favourites in the account's order, one row of the frequently
used — as many as the pane is wide — then *All Programs* by name; a folder tab
lists that folder by name. A section with nothing in it is left out, and an
empty library says "No programs are catalogued". Programs are `IconTile`s on
the shared grid: a picture over a two-line name, the tile's live mark beneath a
running program, and a hit on the picture or the drawn name only, never the
ground beside them. A folder page depends on the catalog alone, which is what
`Taskbar::library_route_to` reads: the two clicks — folder tab, then picture —
that reach an entry whatever the account's history, the route the QEMU pointer
scripts take.

### Search

Typing anywhere searches. A query is folded into at most eight terms of at
most 64 characters, every one of which must match the program's name, its
manifest's purpose, or its folder's name. A name match outranks a purpose
match, and within the name a whole match, a prefix, a word's start (`Edit` in
`TextEdit`), the words' initials (`fm` for *File Manager*), a run inside, and
the characters in order rank in that order. Ties go to the more used program
and then the name, so the list never reorders between identical keystrokes.
Each program is folded once, when the catalog or its facts arrive, so a
keystroke builds nothing.

Results are two-line `ListRow`s — the name with the characters that matched in
the heavier face, the purpose (or the folder) beneath it, and *Running*
trailing — and the best match is the selection, so `Enter` opens it. While
searching the sidebar reads *All* and each folder with its match count, and
choosing one narrows the results; a narrowed search that finds nothing says so
by the folder's name.

### Keyboard

The keyboard is in the search field, the sidebar, or the content, and
`Tab`/`Shift+Tab` cycle through the ones with something in them. In the content
the arrows move in two dimensions, crossing into the section above or below at
the nearest column, and `Up` from the top row returns to the search;
`Home`/`End`/`PageUp`/`PageDown` move as they say, scrolling what they reach
into view. In the sidebar the arrows choose a page, or narrow a search. Typing
from either carries on in the search. `Enter` opens the selection,
`Ctrl+Shift+Enter` asks to run it as an administrator, `Shift+F10` opens its
menu, and `Escape` clears a query — handing the keyboard back to the search —
and then dismisses. The selection is the program drawn as the keyboard's: a
search's current result wherever the keyboard is, or the cursor while the
keyboard is in the content, so nothing the user cannot see is ever opened.

### Pointer

A press on a program arms it and a release on the same program opens it, so a
press slid away opens nothing. The press is held on its program rather than its
place, so a catalogue, facts or shelf refresh landing mid-click still opens it
when the release falls on it, and nothing when the refresh moved it from under
the pointer; a secondary press asks for its menu. A press on
the panel's own ground is claimed and one beyond the panel dismisses. The wheel
scrolls the content, and whatever moves the programs beneath a resting pointer
re-derives what it lights.

### The entry menu

`menu::EntryRow` lists every row once: *Open*; *Run as Administrator…* where
the console can authorise an account and the program's manifest, which names what
that account is asked to run, has been read; *Add to Favourites* or *Remove from
Favourites*, with *Move Earlier* and *Move Later* on a favourite that has a
neighbour that way; *Remove from Frequently Used* and *Clear Frequently Used*
on a program with a record of use; and *Create Desktop Shortcut*. A row's id is
its place in that one list, so a chosen id reads back through the list it was
built from. The menu then closes with its information row, *Info* — the
signed-manifest sheet, where the manifest was read — which is no `EntryRow`.
Only the rows that act where the launcher would stand in front of the result —
opening it either way, and the shortcut — close the launcher. A favourite's
own rows may be chosen with the menu kept up ([menus](./menus.md)): once the
launcher's record reaches the bar the session restates the menu from
`Taskbar::entry_model`, so *Move Earlier* can be chosen again until there is
nowhere earlier to go.

### Motion

Every movement is a state change over one of the theme's durations, so reduced
motion lands each at its end and asks for no frame. The window rises from the
bar and fades in over `PanelOpen` while the first page cascades in, each
program a beat after the one before; it sinks and fades away over `PanelClose`,
catching no pointer, and reopening part-way resumes from what is on screen. A
window arriving — the program a launch opened — ends a departure at once
(`Taskbar::finish_library_departure`), so the two never draw together. A page
chosen from the sidebar slides in from the side of the list it lies on, and
turning to results arrives once; a refined query holds still. The keyboard's
mark cross-fades between tiles over `SelectionChange`.

The window's own motion is the compositor's: the presenter moves and fades the
window it painted once. An entrance paints the content once into a layer the
renderer holds only while it runs and blends that layer each frame, so a frame
costs a blend rather than a repaint, and any interaction with the content
settles it.

### Repaints

Every routed event reports exactly the rectangles it changed: a hover the
programs it moved between and the details strip, a keystroke the content, the
sidebar's counts and the strip, a step of the mark the two tiles it moves
between. `Taskbar::advance_library` steps the motion and owes what that frame
redraws.

### Each application's own icon

A program shows the icon its bundle ships, and the launcher carries that
artwork the way the application strip does: the session resolves it and the bar
only draws it.

- `LibraryPopup::visible_icon_requests(layout, scale, theme)` reports one
  `LibraryIconRequest { entry, side }` per program **the viewport shows** —
  once however many sections show it — at the pixel side it is drawn at. A
  large library therefore costs a read and a decode per *visible* program, and
  scrolling asks only for what just came into view.
- `Taskbar::set_library_artwork(entry, side, layout, artwork)` files the
  answer, owing only the rectangles that program is shown at when the picture
  changed and nothing when it did not. The comparison is what makes resolving
  before *every* paint free.
- `LibraryPopup::artwork(entry)` is what the paint blits.

A side other than the one held retires every picture made for the old one, and
a new catalog clears them all. A program with no artwork draws the app-bundle
glyph, which is why a library still lists legibly on a system with no artwork
at all.

## The window registry

`TaskList` holds one `TaskEntry` per top-level window: its id, its title, and
whether it is minimised. At most one window is *focused*, and the list also
remembers the *previous* window — the one focused immediately before the last
handover to a different one, the MRU-of-two behind the Switchboard capsule's
middle-click switch.

The bar draws none of it. A slot on the bar is an **application**, and a
window is reached through the hover picker; this is the one registry those two
read, together with the capsule's scroll-to-cycle and previous-task gestures.
Focusing a window restores it, which is what choosing its picker cell does;
minimising is the title bar's own control and the only way a window leaves the
screen without closing. Adding a window with a duplicate id, or
removing/retitling/minimising an unknown one, changes nothing and is reported
as such — the window manager assigns unique ids, so a clash signals a bug
rather than a benign retry.

## The application strip

`AppStrip` holds the session's resolved view of each running application
(`plans/NEW-TASKBAR.md`). The session hands the bar one `AppSlot` per
application — its display label and class glyph, its rasterised bundle
artwork, the windows it owns (by id, never a second copy of their state), the
menu it declared over the window channel, and whether it handles the slot's
primary click — through `Taskbar::set_apps`. `Taskbar::app_icon_side` exposes
the exact pixel side a slot's icon paints at, through the same control
geometry the renderer uses, so the session rasterises artwork at exactly the
drawn size.

**A slot carries no presence or focus mark.** The bar shows which
applications are running by showing them at all; there is no running bar
under a slot, no focus seam, and no recessed minimised plate. Only the
pointer's own wash distinguishes one slot from another.

**Which applications hold a slot, and which application each slot is**, are
the session's answers, not the bar's (see
[the session's icon bar](session.md#the-icon-bar)). One slot stands for one
kernel-attested process, and the bundle whose name and icon it wears is the
one the *kernel* attested that process runs — not one the desktop happens to
have launched, so a program a shell or another application started is the same
application on the bar as one the desktop started, and gets one slot rather
than a fresh unattributed one per launch. An application that
declared a presence keeps its slot for the life of its process, windows or
not, and one that declared nothing but owns a window still gets a slot — with
no menu and a click the session answers by raising — so no window is ever
unreachable. A bundle whose *signed* manifest sets `APPINFO_FLAG_NO_ICON_BAR`
has no slot either way: it is one the desktop already reaches another way, so
a slot would be a second route to the same window.

Because those two cases differ, an application declares its presence
**before** it opens its first window. A declared presence belongs to the
process, so declaring it first is what makes the slot carry the
application's menu and click behaviour from the moment it appears. Declared
after a window, the session meanwhile derives a slot from that window alone,
and for as long as the gap lasts the bar shows a slot that opens no menu.

**An application on the bar outlives its windows.** Closing the last one puts
it away rather than ending it: the slot stays, and *Quit* on that slot's menu
is what ends the process. Every application with a slot is written so
(`plans/APPS.md` §10.2). So a slot must be able to produce a window, which is
what the declaration's `AppBarClick` says:

- `AppBarClick::Open` — every click is the application's. The session relays
  an `AppBarDefault` event and does nothing else, one click one actor. (The
  terminal opens a fresh window; the file-manager component opens one at the
  user's home.)
- `AppBarClick::RaiseOrOpen` — the session raises and focuses the most
  recently used window, and with none relays the click so the application can
  bring one back. This is what an ordinary single-window application declares.
- `AppBarClick::Raise` — raise the most recently used window and, with none,
  nothing. Only for an application that ends with its window and so can never
  be clicked windowless, such as the WinterSun client.

A press reports `AppDefault { app }`, `AppRaise { app }`, or `Ignored`
accordingly.

**A guest application's slot stands beside its host's.** An application
whose signed manifest declares it hosts a foreign desktop presents a slot for
each application it hosts (`plans/RISCOS-EMULATOR.md` RO36): TAIRiX Bridge one
for each RISC OS icon-bar icon. The slot is labelled as the guest *in* its
host ("SciCalc in TAIRiX Bridge") and carries its host's attested identity, so
it never passes for an application of its own; its picture is the host's,
copied and validated once as it is declared and fitted to the slot's icon
side, shrunk where larger and never enlarged. It stands after its host's own
slot, in the place the host gives it. Its windows are the ones the host shows
under it, and leave the host's own slot's picker for its. Every press on it —
primary, secondary or middle — is its host's to answer: the bar reports
`HostedPress { app, press }`, opens no menu of its own and raises nothing.

The old click-to-minimise toggle is deliberately gone: a slot is an
application, not a window. Minimising lives on the title bar, and a minimised
window comes back by being chosen in the hover picker — or, for an application
with no slot at all, by cycling the task list from the Switchboard capsule.

## The hover window picker

`WindowPicker` is the surface that chooses between one application's windows —
and the way back to a window that is hidden. Resting the pointer on a slot
that *has* a picker reports `ShowWindowPicker { app }`; the session — which
owns the windows' pixels — answers with one `PickerEntry` per window through
`Taskbar::show_window_picker`, and the bar lays out a grid of captioned
thumbnail cells opening outward from the slot, clamped onto the screen.

**A slot has a picker when it has something to choose between, or something to
recover.** That is one predicate, `has_picker` — at least
`PICKER_MIN_WINDOWS` (two) windows, *or* any window minimised — read by every
consult there is: the dwell that arms a picker, the bar that closes a stale
one, the cells the session builds, and `WindowPicker::open` itself. A second
copy of the rule anywhere would be a defect.

With a single *visible* window there is nothing to choose and the slot's own
click already reaches it, so sweeping the pointer along a bar of ordinary
single-window applications pops nothing up. With a single *minimised* one
there is something to recover: the window is hidden, and an application whose
declared click opens a new window rather than raising one would otherwise
leave it unreachable. Restoring it removes the only reason the picker existed,
so the next time the session hands the bar its slots the picker closes.

### Both edges are timed, and the clock resolves them

- It opens once the pointer has **rested** on the slot for
  `PICKER_OPEN_DELAY_NS` (one second). A pointer crossing the bar on its way
  somewhere else has asked for nothing, so the dwell is what separates a hover
  from a passing pointer.
- It closes `PICKER_CLOSE_GRACE_NS` (a fifth of a second) after the pointer
  comes to rest on **neither** the slot nor the panel. The panel hangs a gap
  away from the bar, so a pointer travelling from the slot to a cell
  necessarily leaves the bar's surfaces on the way; closing on that crossing
  would make choosing a window impossible. Reaching the panel — or coming back
  to the slot, which is what happens when a window merely passes over the bar
  — cancels the grace outright.

Neither edge is polled or slept on. `TaskbarInput::park_deadline_ns` folds the
pending transition into the wait the desktop was going to make anyway, and
`TaskbarInput::tick` resolves it when that wait expires; an idle bar arms no
timer at all. A dwell whose slot moved under it (the strip was re-pushed while
it ran) opens nothing rather than showing the windows of whichever application
now holds that index, and neither does one a popup of the bar's opened over.
A surface of the desktop's own taking the pointer — a menu, a carried drag, the
lock — closes the picker at once (`TaskbarInput::drop_picker`): the grace is
for a pointer on its way there, and that one is not.

### The grid, and why no cell is unreachable

Cells wrap into as many columns as the space beside the bar holds and as many
rows as follow, and a grid with more rows than that space shows **scrolls**,
by pixels: `PickerLayout` carries the shared `tairix-controls` `ScrollBar`'s
gutter, the wheel over the panel moves the grid the desktop's one wheel step a
detent, and pressing or dragging the bar moves it like any other scrollbar.
Cells are laid out unscrolled and shown through the grid's `ScrollView`: a cell
its edge crosses is drawn cut and still chosen where it shows, and a cell the
viewport shows no part of is `Rect::EMPTY` and can never be hit — scrolling
brings it into view, so an application with far more windows than fit across
the screen still has every one of them selectable. The offset is clamped to the
grid at layout time, so a density change under a scrolled panel cannot leave it
showing no cells at all. A wheel turn moves the cells under a pointer that did
not move, so the lit cell is re-derived where the pointer rests; a pointer that
leaves the panel, for the bar or off the bar's surfaces, lights none.

### Thumbnails are prepared, never scaled in one go

Scaling a window's frame reads every one of its pixels, so building a whole
picker at once would stop the desktop's serve loop for as long as that took.
The session instead scales **one window per turn of its loop** while the dwell
runs (`DesktopShell::advance_window_thumbnails`, reported as owed by
`window_thumbnails_owed`), so the picker opens already drawn and the loop stays
free to serve input, presents, and IPC between the slices. A cell whose
thumbnail has not landed draws that *application's* glyph rather than a hole,
and `Taskbar::set_picker_thumbnail` fills it in when a later slice arrives.
Nothing is retained past the hover: the pointer leaving drops the prepared
pixels.

Otherwise it is a pointer surface and nothing else. A press on a cell reports
`WindowChosen { id }` (the session raises and focuses that window, which also
restores it if it was minimised); a press on the plate's own chrome is claimed
and does nothing; it takes no keyboard, so the focused window keeps its keys;
and it closes when the slot is clicked, or when the application stops having a
choice to offer.

## The bar's menus

The bar draws **no menu**. Every menu on the desktop is the seat's one chain,
drawn by the session ([menus](./menus.md)), so a secondary press on the bar
answers `TaskbarResponse::OpenMenu(MenuRequest)` — which menu it is, the rows to
draw, and where the plate hangs — and the desktop opens it. The bar keeps no
menu state at all: while a chain is up the seat's grab means no event reaches
the bar, so there is nothing for it to be modal about.

Four subjects ask for one:

- **A running application's slot**, offering the menu that *application*
  declared over the window channel — and nothing at all when it declared none,
  so the bar never invents one on an application's behalf. Every declared row
  is stated in declaration order with the enablement, mark, accelerator
  caption and role it asked for, and its refusal reason as the seat's tip on
  dwell rather than a caption beside the label; a declared separator opens
  the group its next row begins rather than becoming a choosable row; a declared
  `Submenu` row's own rows become its child plate. Choosing a row answers
  `AppMenuChosen { owner, item, revision }`, which the session relays back to
  the declaring process — the bar never interprets an id. The revision is the
  one the slot's declaration carried when the plate was built, so a row chosen
  after a re-declaration still names the declaration it was chosen from. The plate is titled from the
  bundle's **signed** manifest, so a menu cannot be titled as an application it
  is not.

  The one row inside such a menu that is the desktop's own is the
  **information** row (`AppMenuRow::Info`, drawn as *Info*): its child is the
  application's information panel, a `FactList` of the bundle's *signed*
  manifest — name, version, and its purpose and author when the manifest states
  them. An application declares only that the row exists, so it cannot state an
  identity that is not its own inside system-drawn chrome, and an omitted field
  is absent rather than a blank row.
- **A program in the open launcher**: what the launcher can do to a program
  that its own click cannot ([the entry menu](#the-entry-menu)). *Open* answers
  `LibraryLaunch`, *Run as Administrator…* `LibraryLaunchElevated`, the
  favourite and frequent-use rows `LibraryEdit`, and *Create Desktop Shortcut*
  `CreateDesktopShortcut`, which the session turns into a symbolic link in the
  user's own `Desktop` folder — named after the entry, pointing at its bundle
  directory (`plans/SYMLINKS.md`). Every row comes from one `EntryRow` list that
  the model is built from and the answer is read back through, so a reordering
  cannot silently re-map what a row does; `EntryRow::label` is the one
  definition an embedder's test or a QEMU pointer script aims by. Only the rows
  that act where the launcher would stand in front of the result close it.
- **The Switchboard capsule**: the desktop's system quick actions (see *The
  system quick-actions menu*).
- **The clock**: the reading the bar is drawing, and setting the machine's time
  (see *The clock's menu*).

A menu opens outward from the bar's own edge, anchored at the slot or row it is
about; the chain bounds and flips it to stay on screen. The bar performs nothing
(`AGENTS.md` §5.4): a chosen row is read back through the same table the plate
was built from into the typed response the session carries out, and a row's id
is its *command's* own position in that table rather than its position on the
plate — so a menu that leaves a row out (the system menu without *Switch
User…*) shifts no other row's meaning.

## Input routing

### The bar acts on the pointer only while it holds it

The bar knows where its own regions are. It cannot know whether anything is
*drawn over* them: a window dragged across the bar leaves the clock at the
clock's coordinates, and a router that hit-tested that position alone would
light up, open popovers, and act under a window the user is working in.
Stacking belongs to the desktop's input seat
([the session](session.md#routing-one-seats-input-to-the-taskbar-and-the-window-manager)),
which resolves which surface the pointer rests on and hands the pointer events
to that one router. Every event this router is handed is therefore its own to
act on.

`TaskbarInput::set_pointer_focus` is the other half of the contract, and it
takes a `tairix_input::PointerFocus`:

- **`Left`** drops every hover the bar is drawing — the open picker's lit cell
  and the popup's lit row among them — and starts the hover window picker's
  closing grace. It cannot be inferred from a position, because the
  pointer usually has not moved — a window was raised over the bar, or a drag
  took the pointer — and testing that unchanged position would answer "still on
  the clock", leaving a highlighted slot lit over someone else's window. The
  panel goes on the grace rather than at once because leaving the bar's
  surfaces is also what a pointer travelling *to* a cell does; the clock ends
  it, so nothing is left stranded.
- **`Entered { at }`** adopts the position the pointer arrived at and refreshes
  the hover there. The pointer can arrive without moving (the window above the
  bar closed), and no motion event exists for that. An arrival back onto the
  surfaces an open picker lives on **cancels** its closing grace: a window
  passing over the bar is not the pointer leaving, so the panel must not go
  down behind it. An arrival deliberately opens **no** hover surface and arms
  no dwell: a window closing is not a gesture, and the next real motion,
  rested out, opens the picker if the pointer is still on the slot.

A delivered `PointerMoved` says the same thing as an `Entered` and carries the
same position, so a router handed one is already entered.

### What each press does

`TaskbarInput` is the taskbar's input router, the counterpart of the window
manager's `InputRouter`. It consumes the **same** shared `tairix-input`
`InputEvent` stream the compositor routes (`AGENTS.md` §17.4, §2.2), tracking
the pointer position from motion events (which also drives the leading
buttons' and application slots' hover feedback through the repaint latch,
and arms or drops the hover window picker's timed edges). With the popup and
menu closed
it acts only on a primary or secondary press, hit-tested against the current
`BarLayout` and reported as a `TaskbarResponse`:

- a primary press on the **Library button** opens the program-library popup
  (`OpenLibrary`);
- a primary press on an **application slot** performs that application's
  declared click behaviour, or raises its most recently used window (see *The
  application strip*). The leading slot — the autostarted **file manager** —
  resolves idempotently: a press raises its window forward rather than
  launching a second copy;
- a **secondary** press on an application slot opens the menu that
  application declared;
- a primary press on an open **picker cell** chooses that window
  (`WindowChosen { id }`); one on its grid's scrollbar belongs to the
  scrollbar (a thumb grab reports no offset of its own until the drag moves,
  so the panel stays up under the hand that grabbed it); one on the picker's
  own plate is claimed and closes it;
- a primary press on a **status signal** opens the volume panel from the
  volume signal and the Wi-Fi panel from the network signal while there is a
  radio, and stops the recording from the screen-recording indicator; on any
  other it is claimed and inert;
- a primary press on the **clock** is claimed and inert — the clock is a
  reading, not a control — while a **secondary** press opens the clock's own
  menu (see *The clock's menu*), which asks for nothing by itself;
- a primary press on the **Switchboard capsule** resolves as a tap or a
  hold (see *The Switchboard capsule's tap-or-hold gesture*), a press
  inside the open readout drives its one safe action or is claimed inert
  like the notification popover's chrome, **scrolling** over the capsule or
  its readout cycles the running tasks (wrapping both ways), and a
  **middle** press over the capsule switches to the previous task (the task
  list's MRU-of-two) — each failing closed when there is nothing to cycle
  or return to.

Any other button, a release, a key, or a press that misses every region
changes nothing and is reported as `Ignored` (fail closed, `AGENTS.md` §2.9).

While a **menu** is up the bar sees no input at all: the chain holds the seat's
pointer and keyboard, so motion, presses and keys all route into it and none
reaches the bar ([menus](./menus.md#the-grab)). The hover picker is *not* modal:
it claims a press over its own plate and nothing else.

While the popup is **open** the router treats it as modal and consumes the
whole event stream — presses, releases, scroll, and keys all route into the
popup, so a click lands on exactly one thing (`AGENTS.md` §2.1):

- a primary press on a **program** arms the click, and the release that ends
  the press launches it (`LibraryLaunch { entry }`, closing the popup) —
  unless the pointer left the program it pressed, in which case nothing is
  launched, so a press-and-move-away never launches the wrong thing; a press
  on a **sidebar tab** turns the page on its release;
- a primary press on the **Library button** toggles the popup shut
  (`LibraryDismissed`);
- a press on the panel's own ground is claimed; a press **anywhere else** —
  any button — dismisses the popup without acting on what it landed on
  (`LibraryDismissed`), the standard click-away behaviour;
- scroll wheels the content; keys drive the keyboard model above.

Whatever moves the programs under a pointer that did not move — a wheel turn,
a key that scrolls the cursor into view, a page turned or a query that rebuilds
the content — re-derives the lit program from where the pointer rests, and a
pointer the seat said has left lights nothing.

Changes inside the launcher (a hover, a scroll, an edit, a page) are reported
as `Ignored` with the repaint latch set, so the embedder re-presents without
mistaking them for actions.

## The Switchboard capsule's tap-or-hold gesture

The capsule is the desktop's way into the Switchboard overview window
(`plans/NEW-TASKBAR.md` T11), and one primary press resolves into exactly
one of two destinations, reported as
`OpenSwitchboard { section }`:

- **tap** — a press and quick release opens the running-task section
  (`CommandSection::Tasks`, the wire section the bar names directly), the
  panel's NOW column;
- **hold** — a press held past `LONG_PRESS_AFTER_NS` (half a second) opens
  the **Recovery** section instead, where a hung application's recovery
  actions live;
- the open readout's one safe action, **"Open Switchboard"**, reports the
  same response as a tap, so the pointer and the readout reach one
  destination through one route (`AGENTS.md` §2.2).

The session performs it: it asks the Switchboard service to open — or,
when the service has died, revive and open — its window at that section.
The press *is* the demand, so there is no respawn loop
(`plans/NEW-TASKBAR.md` T10).

The threshold is resolved against the monotonic time the caller passes to
`TaskbarInput::handle`, on whichever event the router next handles once it
has elapsed — ordinarily a motion sample taken while the press is still
held, or the release when none arrives sooner. Nothing polls and nothing
sleeps (`AGENTS.md` §2.23). One gesture reports exactly one response: a
hold that has already opened Recovery never also opens Tasks on release,
and a press dragged off the capsule before release opens nothing at all
(fail closed, `AGENTS.md` §5.4).

## The system quick-actions menu

A **secondary** press on the Switchboard capsule asks the desktop for the
system menu, drawn by the seat's one chain like every other
(`plans/NEW-TASKBAR.md` T13). Its rows are one table, `system::ROWS`, from
which both the stated rows and the row → command mapping are derived, so the
two can never disagree (`AGENTS.md` §2.2):

| Row | What the session does |
|---|---|
| About This System | opens the About window: the system's version, processors and memory |
| System Monitor | opens the Switchboard's resource panes |
| Task Shell | launches the terminal bundle |
| Settings… | opens the Settings component |
| Lock Screen | secures the screen behind this user's password |
| Log Out | ends the session; the login supervisor re-prompts |
| Restart / Shut Down | confirmed, then relayed to the one holder of the power capability |

*Settings…* stands in a group of its own, between inspecting the machine and
leaving it. The desktop's appearance is configured there and nowhere else
([Settings](settings.md)), so the menu offers no second way to change it.
Settings is a component, never a library entry, so the row reports its own
response and the session starts the component by its one path; the row is
actionable only once the session attests the component is installed.

The bar holds none of this authority. Each row reports a typed response and
the session resolves it, and every row whose backing is missing renders
**non-actionable with its reason stated** rather than being hidden or
silently offered: an uninstalled terminal or settings bundle, a Switchboard
that has not attested it can power the machine, or a session that has
attested it cannot prompt for a password. Every such attestation defaults to refusing, so a bar
that was never told offers nothing it cannot deliver (`AGENTS.md` §5.4).

Locking heads the last group because it is the one way out of the session
that *keeps* the session; everything below it ends work in progress. The row
is offered only where the session runs on a console whose login supervisor
can re-verify the signed-in user (`DesktopShell::set_elevation_available`) — a
lock that could never be undone is a trap, not a security measure. What the
lock then guarantees is described in [the desktop
session](session.md#the-screen-lock).

## The clock's menu

A **secondary** press on the clock asks the desktop for the clock's menu
(`plans/NEW-TASKBAR.md` T17) — the button that asks for a menu everywhere else on
the desktop, here too. A
primary press is claimed and inert, like a status signal's: the clock is a
live reading rather than a control, and a left click that pops a menu up is a
menu nobody asked for. Its rows are one table, `clock_menu::ROWS`, from which
both the rendered menu and the row → command mapping are derived:

| Row | What it is |
|---|---|
| the reading the bar is drawing | a statement, not a command: it cannot be chosen |
| Set Date & Time… | asks the session for an account that may set the clock |

The heading is the one the caller wrote with the lines the bar is *already*
drawing — the date, the time and the zone's abbreviation, `18/10/2026 14:05
BST` — rather than a time of the bar's own, so the menu and the bar beside it
can never disagree. When no wall-clock time has been established this boot the
bar draws `clock::UNSET_LABEL` (`--:--`) and no date — the clock's menu is where
a time is set, so it must stay visible and keep its width — and the heading
states *Time not set* rather than repeating dashes or a fabricated `00:00`.

Setting a clock needs `CAP_TIME_SET`, which the bar does not hold and a
desktop session must never hold. The row therefore reports a typed response
and the session asks for an account that does hold it (see [the desktop
session](session.md#asking-for-an-account-that-may)). Whether the row can act
at all is the same attestation the *Lock Screen* row reads — one console
fact, `set_elevation_available`, since both need a re-authentication broker —
and while it is absent the row renders non-actionable with its reason stated
and emits nothing.

## Theming

The taskbar owns the active theme (see *The owned theme*) and adopts a new
one with `Taskbar::apply_theme`; the rest of its state is untouched, so a
runtime dark/light switch needs no model relayout (`AGENTS.md` §10). The
region **colours**, the control plates, and the text **foreground** roles are
wired through that theme by the renderer. The interactive light/dark switch
is the Settings application's Appearance pane, not a row of this bar; the
session also switches programmatically (`DesktopSession::set_theme`).

## Tests

The crate's headless unit tests cover edge/orientation, the task-list
focus/minimise rule, notification add/remove deduplication, the region layout
and hit-testing for a bottom bar (both permanent launchers included),
vertical-bar layout, all four edges, overflow clipping, degenerate
(tiny-screen) fail-closed clipping of the launcher buttons, DPI scaling of
layout and hit-testing, and the theme-driven corner radius. The repaint tests
pin the per-surface attribution itself: a hover that changes only a bar button
latches `bar` alone, a highlight moving inside the open menu latches `menu`
alone, a pointer move that changes no hover state latches nothing at all,
opening and closing the popup latches `library` and `bar`, raising and
withdrawing a notification latches `notifications` alone, typing in the
popup's filter latches `library` and not `menu`, a theme swap and a
`set_config` edge move each latch every surface, and draining clears the
latch. Further tests pin the borrow rule: each `&mut` sub-model accessor
latches its surfaces even when the caller changes nothing, reading through the
immutable accessors latches nothing, a repeated pointer sample over the open
popup latches nothing, and `NONE` / `ALL` / `any()` / `|` compose as
documented.
The application-strip tests cover the strip's span from the launchers to the
trailing group, slot hit-testing on every edge, a slot's square matching a
launcher's at more than one scale, degenerate fail-closed clipping, the
accessors the session pushes through, a stale hover clamped away by a fresh
strip, and the absence of any presence or focus mark. The declared-menu tests
cover the exact rows an application's declaration draws (order, marks,
accelerator captions, disabled rows and the reason each states, a destructive
row's role, the separator folded into the next row's group break, the
submenu's own child excluded from the top level, the bar's own *Info* row),
a menu at the format row cap, a disabled row that cannot be chosen, the
relayed row ids (including from inside a one-level submenu), `Escape` stepping
out of an open child before dismissing, an application that declared no menu
opening nothing at all, and the information panel: the manifest-attested facts
in order, an omitted purpose or author absent rather than blank, a pointer over
the panel claimed and inert, and the panel disappearing with the menu that
carried it. The click tests cover the whole matrix — each of the
three declared `AppBarClick` behaviours with and without a window, so the
resident-application case cannot drift from the two that were always there —
and that a second click never minimises. The picker tests cover the refusal below two windows, the
open at two, the cell layout on every edge with a clipped cell that can never
be hit, the highlight latching the picker alone, a cell choice raising (and
restoring) that window, a press on the plate's own chrome, the absence of a
keyboard path, closing on pointer departure and on a slot click, the close
that comes with losing the second window, survival of a strip update that
keeps the choice, the refusal to open under a modal surface, and the rendered
cells (a window's own frame, and the application's glyph where a window has
none).
The launcher's model tests cover Home's sections and the folder pages, the
sidebar's tabs and counts, the calm empty and no-match placeholders, the
deterministic reopen state, search ranking and emphasis, Enter opening only a
selection in view (and bringing one scrolled away back first), Escape's
clear-then-dismiss, the keyboard's walk across tiles and sections, focus
cycling with type-to-filter, the cursor kept on its program when the shelf
reorders it, and every edit the entry menu makes. The input tests cover both
buttons' presses, click-away dismissal that activates nothing beneath, wheel
scrolling of an overflowing launcher, and what each change owes — the tiles a
hover or a mark moves between, the viewport a key cuts a cascade short in, the
scrollbar the keyboard lights. The click tests cover the whole gesture: a
release on the picture pressed opens it, a release away from it opens nothing,
and a refresh under a held press keeps it on its program — opening it where it
still lies under the pointer, nothing where the refresh moved it away.
The rendering tests probe painted pixels for the bar regions; the bar's own rim
(the theme's rim tone at the chrome weight on both built-in themes, the ground
one `plate_border` further in, lighter than that ground on the dark theme and
darker on the light one, still see-through, one scaled border thick at 100% and
200%, and cut away at the rounded corner); both launchers
resting bare on the bar (glyph ink on the bar's own fill, with no role fill,
no rim of their own, and no reactive edge); a hovered or pressed slot inking
inside itself and never over the bar's rim, on both themes; the hover wash
appearing under the pointer in that slot alone and never as an edge; the
Library button compressed while
its popup is open; notification
glyphs (including the unknown-asset fallback and cache retint on theme
switch); the clock's text; an application slot's centred icon with no label
ink anywhere beside it; and
the launcher's panel, tiles and rows, hover/selection states, the running
mark, placeholder ink, scrollbar, a part repainted alone matching a whole
paint, and dark / light / high-contrast rendering.
The icon-artwork tests drive `render` with a recording lookup: the
Library launcher button asks for its kind at its drawn side
and blits what comes back, an application slot with no artwork of its own
falls back to its kind's artwork before the glyph, two running applications
each draw their own picture and only their own (one the session could not
attribute keeping the shared glyph), the launcher asks only for the programs
the viewport shows, once each however many sections show them, and owes only
where a picture changed, a new side retires every picture made for the old
one, and a bar rendered through `NoArtwork` still
draws every element from its built-in glyphs — the property that keeps a
machine with no `/System/Graphics` fully usable.
The Switchboard tray tests cover the slot's trailing-most placement on every
edge (and its survival order on degenerate screens), the summary→state derive
matrix (absent service, calm top-task preview, jobs, every pressure kind,
recovery, hung, and compositions), repaint latching, hover readout geometry
on every edge and its survival across a live update, the tap-or-hold gesture
(tap → Tasks, hold → Recovery on the first sample past the threshold and on a
still-fingered release, never twice for one press, nothing at all once the
press drags off, and no gesture armed by a press elsewhere on the bar), the
readout's "Open Switchboard" action and its inert press claim away from it,
scroll cycling and the middle-click previous-task switch with their
fail-closed cases, and pixel probes of the capsule, rail, seam, and badge
tones across themes.

Those tests all run the model headless. What only a real machine can show
is that the bar is wired to the running applications around it, and
`tests/integration/appbar_qemu_aarch64` proves that on the aarch64 `virt`
board: it boots the graphical session, opens the program library, launches
the terminal from its row, right-clicks the slot the session gave that
process, and chooses *New window* from the menu the **application itself**
declared. Its coordinates are not hand-copied — the host script drives this
very crate's `TaskbarInput` with the events the guest will receive, reads the
bar's own rectangles back out of `Taskbar::layout`, and drives the production
menu chain over the model the press asked for to find the row's rectangle —
and it passes only when the terminal's bundle is loaded, its first window is
created and painted, and a *second* create follows: nothing else the script
injects opens a window, and the desktop's own surfaces are session-painted
compositor windows that never call the window channel, so that second window
can only be the chosen row reaching the application. Three scan-out readbacks
check the screen: the bar before anything runs, the slot carrying the
application's glyph with its window up, and both windows with the one
application still holding exactly one slot.
