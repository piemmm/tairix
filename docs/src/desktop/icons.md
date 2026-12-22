# Desktop icons

TAIRiX status and notification icons are **vectorised, scalable, and
themeable** — scalable vector artwork rather than fixed-resolution bitmaps
(`AGENTS.md` §6 / §10, `PLAN.md` Stage 7). They live in the shared `lib/icon`
crate (`tairix-icon`) so the taskbar draws them without the taskbar and the
window manager depending on one another (`AGENTS.md` §17.4). The crate is
`no_std`, `#![forbid(unsafe_code)]`, and owns no scan converter or colour
arithmetic of its own — exactly like `lib/cursor`.

## The vector representation

An icon is a `VectorIcon`: filled `IconLayer`s over a square design grid. A
layer is what it is painted with, which points it encloses (its fill rule),
and the contours that bound them — lists of `(x, y)` design-grid coordinates.
It is the shared `lib/raster` artwork layer, so a built-in glyph and one
decoded from SVG are the same thing to the rasteriser. A multi-part glyph — a
battery body plus its terminal, a bell plus its clapper — is built by stacking
layers; a single layer holds several contours because a shape with a hole, and
any stroke outline, are both many rings filled as one through the shared scan
converter. A decoded document may also carry groups, where a clip, a mask, or
a group opacity composites part of the drawing as a unit.

- **Scaling** is exact: `VectorIcon::rasterise(side)` renders the design grid
  across a fresh `side`×`side` `Surface`, transparent everywhere the glyph
  does not draw.
- **Anti-aliasing** and the blend come from one place — `lib/raster`'s
  `Surface::fill_polygon`, the same polygon path the cursor library uses, with
  each pixel taking the true fraction of its own area the artwork covers. The
  icon library hands its layers to that shared path, so the desktop has
  exactly one polygon rasteriser (`AGENTS.md` §2.2 / §10).
- **Layers meet cleanly**: the stack is composed through `Surface::layered`,
  which paints a multi-layer icon larger and averages it down, so a shape's
  stroke over its own fill — and one part of a glyph against the next — shows
  no pale seam. Without it two anti-aliased edges that abut blend as if they
  overlapped and leave the outline short of opaque, which is what reads as a
  soft, washed-out icon.
- **Theming** is a single colour: each built-in glyph is a monochrome
  silhouette tinted by a colour the caller supplies from the active theme, so
  re-theming is data rather than new code.

A zero `side` or an unallocatable buffer fails closed with `None` rather than
panicking (`AGENTS.md` §2.9).

## The glyph set

`IconKind` is the closed set of built-in glyphs: the status kinds (`Network`
— rising signal bars, and `NetworkOffline` — the same bars with a cross in the
corner above the short one — the Wi-Fi fan in four strengths, its source lit
out to as many arcs as `signal_bars` counts (`WifiSignalWeak`,
`WifiSignalFair`, `WifiSignalGood`, then `WiFi` itself, chosen by
`IconKind::wifi_signal`), `WifiOff` — the fan unlit and struck through —
`WifiDisconnected` — the fan unlit, source and all: on and joined to nothing —
`WifiJoining` — its outer arcs in dashes — and `Secured`, the small solid
padlock beside a network that asks for a passphrase, `Volume` and
`VolumeMuted` — the speaker cone, then struck through — `Microphone` for sound
being recorded, `Battery`, `Bell`), the
file-manager kinds
(`Folder`/`FolderFilled`/`FolderOpen` — an empty folder, one that holds
something, and an open one — the `FolderBack`/`FolderFront` halves a folder's
picture of what it holds is composed between, `File`, `AppBundle`, the type
badges `Text`/`Image`/`Archive`/`Executable`/`Audio`/`Video`, the toolbar's
`NavBack`/`NavForward`/`NavUp` — chevrons, since a step between places is
drawn as a chevron where a move that carries something is an arrow —
`Refresh`/`ViewToggle`/`Sort`/`NewFolder`, and `Trash`/`EmptyTrash`), the
taskbar's `Library` (the program-library launcher's three-by-three tile
grid, `plans/NEW-TASKBAR.md` T4) and `User` (a head-and-shoulders bust, the
last-resort mark for the always-trailing account capsule — an account with a
name draws its circular identity disc instead, see below),
the viewer's playback marks `Pause` and `Resume`, the music player's
`SkipPrevious`/`SkipNext`, `Shuffle`, and `Repeat`/`RepeatOne` (a loop of two arrows,
and the same loop with a stroke inside it), the painter's tools
(`ToolSelect`, `ToolPencil`, `ToolBrush`, `ToolSpray`, `ToolEraser`,
`ToolFill`, `ToolGradient`, `ToolEyedropper`, `ToolClone`, `ToolText`,
`ToolLine`, `ToolRectangle`, `ToolEllipse`, `ToolPolygon`, `ToolCrop`,
`ToolHand`, `ToolZoom`) and its `PixelGrid`, the vector editor's (`ToolPen`, a
nib; `Nodes`, a curve between square nodes, for the node tool and for turning
an object into a path; `StrokeOutline`; `Wireframe`; `Magnet`, for snapping;
`Ruler`, for units; `Group` and `Ungroup`; `Unlock`, the padlock opened;
the boolean operations `Union`, `Difference`, `Intersection` and
`Exclusion`, drawn from one pair of overlapping discs; `Divide`, two squares
cut into the pieces their overlap makes; `Outset` and `Inset`, a square
ringed by a larger and holding a smaller; `Simplify`, a jagged run above the
smooth curve it becomes; `ReverseDirection`, a curve with an arrowhead at
each end; and `Clip` and `ReleaseClip`, a disc cropped by a square and set
free of it), the settings categories each sidebar
row of [Settings](settings.md) is found by without reading — `Settings` (a
cog), `Appearance`, `Wallpaper`, `Display`, `LockScreen`, `Screensaver`,
`Power`, `BoardFan` (a board seen from above, its header's pins along one
edge and a fan over its processor), `Networking` (a globe, beside the tray's
`Network` bars), `Bluetooth`,
`Sound`, `Notifications`, `Keyboard`, `Mouse`, `Trackpad`, `Touchscreen`,
`Printer`, `Accessibility`, `Language`, `Sharing`, `Users`, `Storage` and
`Theme` (a painter's palette) — and the panes a category discloses as rows of
their own: `About` (an `i` in a ring, beside the viewer's `Info` command),
`Startup` (an arrow entering a door), `Caching` (a memory chip), `DateTime` (a
clock face), `Ethernet` (a network plug), `WiFi` (the wireless fan), `Dns` (a
signpost) and `TcpIp` (two opposed arrows) — the network map's device kinds
(`Computer`, `Laptop`, `Server`, `Router`, `NetworkSwitch`, `Phone`, `Nas`,
`IotDevice` — a smart bulb — `DeviceUnknown` — a question mark in an empty
outline — and `Subnet`, three hosts tapped onto one line) and its
operating-system emblems (`OsLinux`, a penguin; `OsAndroid`, the Android
robot's head; `OsWindows`, a four-paned window; `OsApple`, the looped square of
a Mac's Command key, for macOS and iOS alike), drawn as symbols with no badge
plate of their own — and a `Generic` fallback diamond. A category never draws the tray reading or the single thing it stands
beside (`Volume`, `Bell`, `Network`, `User`, `Disk`): each is drawn as a
badge, below.
`IconKind::for_asset` resolves a theme asset identifier to a kind and
falls back to `Generic` for an unrecognised id, so an unexpected notification
still draws a placeholder instead of nothing (`AGENTS.md` §2.9).
`builtin_icon(kind, colour)` turns a kind plus a theme colour into a
`VectorIcon`; `ICON_KINDS` is the closed table a loader iterates.

On-disk icon sets follow the desktop's **SVG-first** asset rule (`AGENTS.md`
§10), the same as cursors: a set under `/System/Graphics` is authored as SVG
and decoded — through the curated §16.4 image-decoding library (`lib/svg`) in
a §19.5 parser sandbox — into the in-memory `VectorIcon` form shown here.
`tairix_icon::decode_svg(bytes)` (built on `tairix_svg::decode` and
`VectorIcon::from_svg`) performs that conversion; a malformed or undecodable
asset fails closed, so the caller substitutes a `builtin_icon` glyph rather
than crashing (`AGENTS.md` §2.9). See [SVG asset decoding](./svg-assets.md).
The built-in glyphs remain the always-present fallback, and are cached like
every other tier: a glyph is retained as an untinted coverage mask keyed
`(kind, side)`, so the shape is resolved once and drawn in whatever colour the
control's state calls for rather than re-rasterised per icon per frame.

## Menu pictures

Every menu row's picture is a command glyph (`lib/icon/src/command.rs`): the
function an application names (`AppMenuSymbol`) maps to exactly one kind
(`menu_symbol_icon`), several functions sharing one picture where they mean the
same to the eye — a tool's menu row and its tool-box button draw the same kind,
since `Paint`'s tool box takes its pictures from the same mapping. The command
kinds are authored as stroked SVG path data on the 24-unit grid the badges use,
in the strokes and round caps the toolbar's glyphs use, so they read at the
14 to 40 pixels a row's slot spans and keep the same weight beside the
navigation and file glyphs. They are chrome: one silhouette, tinted in the
row's foreground or, on a destructive row, the danger hue — never a badge and
never a raster master. Each is distinct from every other at a row's side, and
every function draws something at every side a menu row asks for, which the
crate's tests hold.

## Settings badges

A settings category's or disclosed pane's built-in picture is a **badge**: its
symbol in white on a rounded plate of its own hue, the way macOS draws its
settings panes. `IconKind::badge()` names the hue from the closed `BadgeHue`
set — kin share one (the input devices and the machine's parts stand on grey,
connections and people on blue), and a pane wears its *subject's* kin rather
than its category's (Login & startup the power group's green, Wi-Fi the sky of
what travels through the air) — and `builtin_picture(kind, side)` draws it.
The hue is the icon's identity rather than a theme tint, so the same badge
reads on the light and dark desktops, and every ramp is dark enough at its
midpoint that the symbol stands at least 3:1 clear of its plate.

A badge is vector art rasterised at exactly the side its slot asks for: the
plate spans the whole slot, so its flat edges fall on pixel boundaries, and
nothing is ever resampled, so no scale leaves one edge of a stroke solid and
its mirror grey. The symbols are authored as SVG path data on a 24-unit grid
and built through `lib/svg`'s one flattener and stroker, so a symbol and a
decoded SVG asset are the same drawing to the rasteriser. A symbol is drawn in
one colour; a mark may be faint, that colour at a fixed fraction of its
opacity, so an unlit part — a signal's missing arcs — still reads as one hue in
the tinted glyph and in the coverage mask alike. The symbol is also
the kind's tintable glyph: `glyph_mask(kind, side)` — what a button or a
menu row draws in its own colour — is the symbol alone, never a tinted plate,
fitted to the pixel grid of its side ([lib/icon](../lib/icon.md)). The badge
itself is not fitted: a symmetric symbol's middle stroke could be made crisp at
half the sides only by drawing it half a pixel off its plate's centre.

The badge is retained by `ArtworkCache` exactly as a glyph mask is, once per
`(kind, side)`, and handed out as ready-coloured `IconPicture::Artwork`.

`badge(kind, hue, shape, side)` is that same renderer for a caller that
chooses the hue and the plate — a `PlateShape::Square` like a category's, or a
`PlateShape::Round` disc. The network map stands every node on one, in the hue
of what the node is, so its colours come from the one closed set and keep the
same contrast floor; `BadgeHue::middle()` is the shade a line drawn in a hue
takes. A kind with no symbol stands on its plate alone.

The Android robot is reproduced or modified from work created and shared by
Google and used according to terms described in the Creative Commons 3.0
Attribution License.

An **application bundle's own** icon, which every app must ship
(`plans/APPS.md` §14), is authored as a raster master: a lit, shaded picture of
what the program does, trimmed to fill its square. An SVG bundle icon is still
accepted and decodes through this same path. The complete order a request
resolves through — a thing's own icon,
then its class's raster master, then the class vector asset, then the built-in
picture — is described under [tairix-icon](../lib/icon.md).

## An account's identity disc

An account is drawn as a **circle**, never a class glyph: `monogram_of(name)`
takes its mark and `monogram_disc(mark, side, font, colours)` produces the
picture, at exactly the side the slot asked for so nothing scales or crops it.
One definition serves the login screen's account tiles and prompt
(`lib/greeter`) and the desktop's own account capsule at the trailing end of
the icon bar (`plans/NEW-TASKBAR.md` T9), so the mark a person signs in as is
the mark they then live with.

The disc is the tier beneath a picture an account carries of its own. Nothing
sets one yet, so today every account resolves to its monogram; when something
does, it resolves through this same disc and stays circular. Resolution is
total: a name that yields no character still marks the disc with
`FALLBACK_MONOGRAM` (`?`), so an account surface can never be blank
(`AGENTS.md` §2.9), and only where a picture of that side cannot exist at all
does a slot fall through to the `User` glyph.

## The file-type masters

The file-type masters in `lib/icon/assets/` are drawn by code rather than
painted: `cargo xtask icons --write` draws them
(`tools/xtask/src/commands/icons/`), the bare `cargo xtask icons` — one of
`ci`'s static gates — redraws each in memory and fails on any committed master
that differs from its drawing, and `--sheets` renders the set, at full size and
at the sizes a slot draws it, into `images/icon-sheet.png`. A master is never
edited as a picture; a change to one is a change to its drawing.

Every master is drawn the same way, so the family reads as one:

- **The sheet** (`icons/sheet.rs`): a page in a lit rim, its top right corner
  folded down in the type's colour, and at its foot nothing, two lines of text,
  or a plate naming the format (`PNG`, `HTML`, …) in the fold's colour.
- **The emblem**: what the type is, drawn above the foot and clear of the
  fold, raised by the one emblem shadow and lit from the upper left like every
  other surface.
- **A RISC OS program** (an Obey script, an Absolute, a Utility, a Module) is
  a page of text with the Archimedes A in its background — a white-edged
  yellow sail rising from the page's foot to a pole beneath the fold, a red
  pennant at its peak — and its kind at the head: `*`, `APP`, `UTIL`, `MOD`.
  The rest of RISC OS's own types carry no Acorn mark: Data is a page of
  hexadecimal byte pairs, Command a command line's `*` prompt and cursor,
  Desktop a small desktop of windows over an icon bar, and Squash a page of
  text pressed between two jaws.
- **Archives** share one drawing, a sheet held by a zip down its middle, the
  slider part way open, labelled by format (`ZIP`, `TAR`, `GZ`, `BZ2`, `XZ`,
  `ZST`, `7Z`, `RAR`, `JAR`, `SPK`, `ARC`), and unlabelled for RISC OS's
  Archive type (&DDC), whose format only its contents say
  (`icons/families.rs`).
- **Sound, video and pictures** of no format with a master of their own draw a
  waveform, a frame of film with a play mark, and a photograph; CSV draws a
  table under its badge, and a makefile its rules under `$@`.

The drawing works at four times the master's size on a float canvas: every
shape is filled at exact coverage by the one scan converter (`lib/raster`),
lettering is set from the faces the tree ships (Inter, Noto Serif) through
`lib/fontface`, a bevel is read off a blurred copy of its shape, worked only as
far as the blur can reach, and the canvas is area-averaged down to the
256-pixel master. Only IEEE arithmetic and `tairix_util::mathf` are used, so a
master is the same bytes on every host. A new type is an `IconKind`, a drawing
in `icons/masters.rs` or `icons/families.rs` and its row in `MASTERS`; the generator's tests hold
every drawing to the build's own check of an icon master.

## In the taskbar

The taskbar's notification area holds an ordered list of status icons, each
naming a theme asset id. When the bar renders, every notification slot resolves
its asset id to an `IconKind`, builds a `VectorIcon` in the theme's
`on_surface_muted` foreground colour, rasterises it to the slot size at the
active scale, and composites it onto the bar through `lib/raster`'s
`Surface::blit`. The glyph is artwork, not a flood fill: the raised bar
background shows through around it. A slot too small to hold a glyph, or an
unrenderable size, paints nothing rather than panicking (`AGENTS.md` §2.9).
