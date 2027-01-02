# Compositing window manager

`userland/gui/wm` (`tairix-wm`) is the user-space compositor for the
TAIRiX desktop (`AGENTS.md` §10). All compositing happens in user space;
the kernel only ships framebuffer access through a capability, and no
non-GUI crate depends on it (`AGENTS.md` §17.3). This page documents the
**compositor core** and the **input router** delivered in the first
Stage 7 increments, plus the optional **hardware layer path**;
theming and the taskbar build on them in later increments.

## Pipeline

The compositor turns a stack of windows into one scan-out frame:

1. Each window owns its content `Surface`: a dense, row-major buffer of
   **premultiplied-alpha** `Pixel`s. The buffer is *releasable* under
   memory pressure (see [Releasable window content](#releasable-window-content));
   a window whose pixels have gone keeps every other property and shows its
   own plate (see [The client plate](#the-client-plate)) until its app
   presents again. A **solid** window (`add_solid_window`, `make_solid`)
   holds no buffer at all: its client area shows one colour, so covering the
   screen in it costs nothing to hold and one fill a row to compose.
2. `Compositor::composite` walks the damaged screen regions and, for
   every dirty pixel, blends each covering window *over* the opaque
   background, bottom-to-top in z-order, using the Porter–Duff *over*
   operator (`Pixel::over`). It returns the `Region` it actually
   recomposited (screen-clipped), which is what the present step moves.
   Each blend rounds at that pixel's own share of the shared ordered
   dither (see [Dithered blending](#dithered-blending)); an opaque run is
   copied rather than blended and pays nothing for it, and an opaque solid
   colour or plate past a client's pixels is laid as a fill, where none of the
   window's furniture reaches into it.
3. Each composited pixel is scaled by the screen reveal (see
   [Screen reveal](#screen-reveal)) and encoded into a byte frame laid out
   for the active `DisplayMode` (`Rgba8888` or `Bgra8888`): the display's own
   back frame, drawn in place, or the compositor's own for a display holding
   none (see [Presenting only what changed](#presenting-only-what-changed)).
4. `Compositor::present` shows it, naming the part that changed.

A row, not a pixel, is the unit of work: for each dirty row the
compositor resolves every covering layer's source row (`Window::row`, and a
caster's shadow as a layer of its own beneath it, `Window::shadow_row`),
the back-buffer row, and the frame row once, so a column is a slice index
and a blend rather than a coordinate conversion, a layer decision, and a
`y * stride + x * 4` offset recomputed per pixel. Only windows whose
footprint — their bounds and any shadow they cast (see [Drop
shadows](#drop-shadows)) — overlaps the dirty rectangle are considered at all.

## A desktop smaller than its output

`Compositor::set_desktop_size` draws the desktop at a size at or below the
output's own, which is how a user's desktop resolution is put on screen
(`plans/DISPLAY.md` D11). The back buffer and the frost plane take the
desktop's size; the scan-out frame keeps the output's mode, so the display
service and its driver never learn of it. A zero size, one larger than the
output, or one whose buffers cannot be allocated is refused, and a refusal
changes nothing.

`screen_rect` is the desktop's rectangle: every layout, hit test, refit and
pointer position is in desktop pixels. While the two sizes differ, compose
writes the back buffer only. Each composed rectangle is then widened to its
`output_reach` — every output pixel whose filter reads it — resampled onto an
output-sized picture by `lib/raster`'s one resampler, banded across the job
runner, and encoded from that picture. The picture is kept between frames, so
a reveal step re-encodes it without resampling. `composite` answers the output
pixels it moved. The layer engine is not used while scaled: its layers are
placed in output pixels the desktop does not draw in.

`refit_windows(work_area)` fits every top-level window to the desktop after a
size change: a fullscreen window covers it, a maximised one fills the work
area, and a restored one is brought inside the work area, shrunk only on an
axis where it does not fit, its held restore geometry with it. It answers each
window whose client size changed, for the session to tell its application. Only a
window with a frame, or whose pixels a client presents, is fitted: the bar, a
popover and a cover are the session's own to place, and the bar stands outside the
work area, so fitting it there would lift it off its edge.

## Spread across the machine's cores

A composited row writes one row of the back buffer and the scan-out bytes of that
row, and reads only immutable window content — so the rows of a dirty rectangle are
independent by construction, and bands of them can be composed at the same time on
different cores. `Compositor::set_job_runner` is where an embedder hands over the
worker pool that runs them (`lib/parallel`); the default runs every band on the
calling thread, which is what a single-CPU machine, a headless build, and a process
the kernel would grant no thread all keep. A window's own pixels are baked into the
layer it rides in the same bands, each row blended on the stack, so a bake asks the
heap for nothing.

Splitting changes wall-clock cost and nothing else. The composed pixels are
bit-for-bit what one thread produces whatever order the bands run in, which the
compositor's own tests assert by composing each scene twice — once whole, once split
into bands that run backwards — and comparing the scan-out frame, the back buffer,
and every counted pixel of `FrameStats`.

Two things decide whether a rectangle is split at all:

- **A band must be worth its hand-off.** A dispatch costs a wake syscall and the
  workers' park syscalls, so a rectangle below one band's pixel budget is composed
  on the calling thread with no atomics. That is why a pointer-motion repaint of a
  few rows costs what it always did, while a full-screen recomposite goes wide.
- **The backdrop blur splits differently.** A frost's pieces are column divisions
  of the window's rectangle, because the vertical pass slides a window down each
  column; the mix back over the surface is split by *rows* instead, since that is
  what it writes. Each piece re-primes its sliding window at its own first column,
  which costs `radius` samples per row the undivided pass paid once — so a frost
  asks for exactly one piece per participant rather than several.

Measured on a development host (`cargo xtask bench`), dividing a pass eight ways
while still running the pieces on one thread — which isolates what dividing costs
from what running elsewhere saves — leaves an opaque or translucent full-screen
composite within 1% of undivided, and a full-screen backdrop blur 2.6% behind. That
is the price the other seven participants are bought with.

### A window's pixels are its client's frame

An application's `Present` hands the session a frame of premultiplied pixels in
the mode's channel order, in memory the application owns, and names the
rectangles it changed. The compositor makes no copy of it: the frame a client
last presented *is* the window's content (`Compositor::show_client_frame`), read
a row at a time wherever the window is composed, baked or captured, until a
later one is shown in its place. A changed pixel of a window on a layer of its
own so crosses memory twice on the desktop's side, out of the client's frame and
into the layer.

The client may rewrite that memory at any moment, so nothing is decided by a
value other than the one used (`tairix_display::winframe::FrameRow`). A pixel to
be blended is read once into memory of the compositor's own, each colour channel
clamped to its alpha, since a channel above it would break the invariant every
blend relies on; one in a run found opaque is copied with its alpha taken as
full, whatever the copy reads. A client rewriting a frame it handed over tears
its own picture and nothing else. A geometry the frame does not hold is refused
as it is shown (`ClientFrame::new`), so no row is ever missing.

The damage a client names is believed. One naming more than it changed costs the
pixels it names, and one naming less shows the rest once something else has it
composed.

A window that catches the pointer by its own pixels (`PointerCatch::Shape`) is
the exception: it takes a copy of what each frame changed, so what it catches is
what it shows, whatever its client writes after. One read in place would let a
client widen where a click lands without changing what is seen.

Both directions are one definition, `tairix_display::winframe`, beside the
channel-order decision the scan-out path already owns: `encode` is what an app
writes its surface out through, on its own thread, since an app decides how much
it presents and should present only what it changed.

Within a row, the columns between two copied opaque runs are one **segment**,
and a segment is composed a *layer* at a time across its whole width — the
base fill, the desktop row, each window row back to front, then the pointer
overlay (its trail, its halo, the cursor) — not a column at a time through the
whole stack. Each layer is a straight run
of source pixels at a screen column and a constant opacity, laid through
`lib/raster`'s one span composite (`blend_span`), which is the same walk
`Surface::blit` takes: one blended pixel is the same arithmetic wherever it
comes from. The order a pixel sees its layers in is unchanged and the frames
are byte-identical; what the segment saves is the per-column dispatch around
the arithmetic, which measurement showed was the larger half of a translucent
composite. Full-screen opaque composition fell from 2.98 ns/px to 0.61 and the
translucent case from 10.04 to 5.99; inlining the per-pixel operators and
hoisting the span's column counter out of that walk took them on to 0.52 and
5.69. Rows where coverage genuinely varies per column — a rounded corner's
arc and a shadow's ramps and corners — keep the column-by-column walk inside
their own contribution; each sprite of the pointer overlay is a run like any
other layer's, at its own opacity. A window that reaches an opaque run only by
its shadow leaves the run a copy: the run is copied and that shadow blended over
it, so casting onto an opaque window costs the shadow's own pixels and never the
stack beneath.

Because the root background is forced opaque, the final screen is always
fully opaque and its premultiplied channels equal their straight-alpha
form on scan-out.

The background is set at construction and changeable at runtime:
`Compositor::set_background` (a runtime theme switch is one call here)
forces the new colour opaque exactly as `new` does, marks the whole screen
dirty so the next composite repaints every pixel over it — windows and the
cursor re-blend on top unchanged — and returns `false` without damaging
anything when the colour is already in effect, so a caller can skip a
redundant present.

## Dithered blending

A blend into the 8-bit back buffer cannot hold what it was given: a source
of alpha `a` admits only `256 - a` of the 256 levels the picture beneath it
held. Round every pixel the same way and a smoothly shaded wallpaper under a
translucent window — or under a frosted panel — collapses into wide flat
stripes with a hard step between them. It is invisible on a small test
display and unmistakable on a 1080-row screen.

Every blended pixel therefore rounds at its own bias from
`tairix_raster::DitherRow`: values between two levels land on the lower one
in some pixels and the higher one in others, and the area mean carries the
fraction. The row is resolved once per **screen** row, and a span composite
resolves the eight biases of its own first column once more (the pattern's
period is eight) rather than deriving a screen column per pixel;
a window row's per-column path (`WindowRow::body`, resolved into
`tairix_raster::Body`) scales window opacity and rounded-corner coverage at
the same bias, through the same `Pixel::laid_over` the runs lay with, so a
translucent window's own gradients survive too and a source whose alpha is
nought lays nothing on a corner row exactly as on any other. This is one shared definition with the rest of the
rasteriser — the login screen's entry veil, a translucent plate, and
`frost_region`'s mix-back all round the same way — not a compositor-local
trick.

Three properties make it safe on the frame path:

- The bias is a pure function of the screen position, so a recomposited
  rectangle matches the frame it replaces exactly, two damage rectangles
  that meet cannot seam, and a still frame never shimmers.
- The tile's mean bias is plain nearest rounding, so nothing lightens or
  darkens and no pixel is ever more than one level from the undithered
  answer.
- Opaque runs are copied whole, so the cost falls only where a blend was
  already being paid: one mask and one load per blended pixel.

## Screen reveal

`Compositor::set_reveal(strength)` scales the whole screen toward black:
`u8::MAX` is the normal picture, `0` is black. It is what the desktop
session fades in over on start-up (see [the session](session.md)), and
nothing else in the compositor reads it.

It is applied at exactly one point — the step in `compose_span` where a
composited pixel becomes a scan-out byte — so every present path
(`composite`, `present`) dims each pixel exactly once, or, on an engine that
lays a layer at an opacity of its own, not at all (below). The back buffer
deliberately keeps
the **true** composed colour: a frosted window samples the backdrop out of
it, and a blur-split rectangle re-reads it for its second segment, so
dimming the buffer instead would dim those pixels twice.

The scaling reuses `div255`, multiplies only `r`/`g`/`b` and leaves alpha
untouched, so the premultiplied invariant (`channel <= a`) holds at every
strength and the screen fades to black rather than to transparent. A full
reveal short-circuits to the pixel itself, so a screen nobody is fading
costs one comparison per encoded pixel and is byte-identical to one that
never heard of the reveal. Setting the strength already in force damages
nothing. A mode change carries the strength over, so a session that
re-modes mid-fade keeps fading.

**A fade step re-encodes; it does not recomposite.** Changing the strength
changes every presented pixel, but it changes no *composed* pixel — the back
buffer is bit-identical between two fade steps. So a change of strength goes
into a channel of its own (`mark_scanout`), and `composite` encodes those
rectangles from the back buffer as it stands: no root fill, no desktop layer,
no window, no cursor and no frost. Everything the composite pass touched it
already encoded at the current strength, so those rectangles are subtracted
first and no pixel is encoded twice; the frame reports both as one region, and
`has_damage` answers for both.

That is what makes a screen fade cost what it changes. Measured over a
1 024 000-pixel screen (`cargo xtask bench --filter composite`, `fade step`),
one step falls from 997 µs to 490 µs over an opaque stack and from 2.81 ms to
490 µs over a translucent one or one with a backdrop blur — and the cost stops
depending on the scene at all, because a fade no longer composes it.

**On an engine with per-layer opacity, a fade step is an opacity.** The stack
is one layer shown at the reveal's opacity over the engine's black — the base,
holding every window and the pointer; a promoted window the pointer draws
nothing over; or a desktop the engine scales — and its frames are encoded at
full strength. The fade's first step flattens any layers into the base; every
step after it hands the engine a new opacity and moves no pixel. The frames are
encoded again, whole, only where the strength they hold changes, so a fade the
engine stops taking is finished in software at its strength. An engine without
per-layer opacity fades in software as above.

## The desktop layer

`Compositor::set_desktop` installs an optional `Surface` — the session's own
wallpaper-and-icons layer — anchored at the screen origin and composited
directly over the opaque background fill but beneath every window
(`clear_desktop` takes it down again; `desktop_bounds` reports the footprint
either answers, or `None` when none is installed). It deliberately carries
no `WindowId`: that is exactly why it can never be raised, focused, moved,
or restacked through the ordinary window z-order, and why nothing in that
z-order can ever end up beneath it by accident either. A surface smaller
than the screen simply leaves the root fill showing where it does not
reach, and one larger is clipped — the layer is never a reason to fail a
frame. Installing, replacing, or clearing it damages exactly its old and
new footprints, precisely as any other surface replacement does.

`Compositor::repaint_desktop(area, paint)` repaints it in place: the owner
keeps the screen-sized buffer it already has (a repaint costs a paint, not a
multi-megabyte allocation) and `paint` receives the surface together with the
rectangles of `area` clipped to the layer, painting inside them and nowhere
else. Only those rectangles are marked, and that matters far more than the
paint itself: the desktop is the **bottom** layer, so marking all of it
recomposites every window above it and throws away every frosted backdrop over
it. An icon taking the hover must cost that icon, not a screenful of blur. A
layer that is absent or sized for a screen this output no longer has is
allocated fresh and painted whole, since it holds no pixels a partial paint
could preserve; a heap that will not give one back leaves the desktop exactly
as it was rather than blanking it.

`Compositor::dissolve_desktop(arriving)` brings another layer, already drawn, in over
the one on screen, and `arrive_desktop(arrived)` says
how much of it shows; each row of the desktop is then the two layers mixed at
that weight as it is composed, beneath every shadow, window and frost, so a step
paints nothing. The layer being left is let go once the other has wholly arrived;
until then `repaint_left_desktop` repaints it as `repaint_desktop` repaints the
one arriving. A screen that changes size cuts the dissolve to its end, and where either
layer is not the screen's size the arriving one is simply put up.

Pointer and keyboard input that resolves to no window is reported to the
desktop layer's owner rather than swallowed: see *Input routing*, below.

## Hardware acceleration

The compositor presents through `tairix_display::Presenter`, never a driver
trait. Where the display reports a layer engine (`Presenter::layers`, at least
two layers, and hardware scaling if the desktop is scaled; any engine at all
for the black below), and while a screen reveal runs one that lays a layer at
an opacity of its own (see [Screen reveal](#screen-reveal)),
`Compositor::present` takes the layered path; otherwise, and whenever no stack is taken, it composites the frame in
software and presents its damage, so a hardware frame is never partial.

A layered present shows a **base** — the output frame, holding the desktop
and every window below the lowest layer, composited in software as ever —
and above it the windows' layers, each in two buffers the display allocated:

- **Free** — a window baked alone over nothing — content, furniture, corner
  coverage and shadow. The engine blends whatever of it is not opaque,
  without the desktop's dither unless its caps state `band_free_blend`
  (`plans/GPU.md` decision 10), and moving it is a new destination, not a
  composite.
- **Frost** — beneath a frosted window's free layer, opaque, what the window's
  own pixels are blended over, by the engine: its retained field — the blur
  over a rectangle a margin larger than the window — with the window's shape
  mixed at its corners, of which the engine shows the window's rectangle as a
  crop. It is baked from the field rather than the frame, so a move inside the
  field writes only the corners it left and arrived at, and a shift of the
  field past its margin rewrites the buffer the engine is not showing. A
  frosted window given a single layer, one whose blur the ration does not
  retain, and one whose frost the display could not give buffers are flattened
  instead; a window's layers are had together or not at all.
- **Flattened** — a window translucent as a whole, baked as the software
  composite of its footprint over everything beneath it, the window
  included, opaque. It is re-baked wherever anything beneath it changes.
- **View** — above an opaque window's free layer, the picture the window's
  view carries (see [Window views](#window-views)), at the picture's own size,
  shown enlarged over its placement: the engine does the enlarging.

A flattened footprint and a frost's rectangle are *composite zones*: they
never overlap, and never cross a frosted window of the base, so no composite
is cut through a frost. A zone that would joins the base with its whole
window, so a frosted window's pixels are never shown without their frost.

The back buffer holds at each pixel the composite the frame or layer showing
it needs — within a frost's rectangle, only its corners. The base presents only
what it shows: its damage less every composite zone, which is opaque and hides
it, so a dragged frosted window draws into the display's frame the strip it
uncovered rather than its whole footprint, and nothing of a zone is drawn into
the base at all. The base is drawn straight into the display's own back frame
(`BaseFrame::Drawn`), and a flattened footprint into the buffer its layer shows
next, by the pass that composes them; each then takes from the back buffer
only what it missed while the other buffer was shown. What a zone left stale
beneath it is composed again before it can show, because a zone that moves, a
window that joins the base and layers given back each mark where they lay. A
layer's buffers alternate: the engine shows one while what changed is baked
into the other, so it never reads a buffer being written, and
`Presenter::ready` holds a frame while a present is queued. What was baked is
settled (`LayerPresenter::settle`) before the present that names it, since the CPUs
may cache what they draw where the engine reads memory; a settling refused presents
nothing, and the frame is owed. Each buffer
catches up on what changed while the other was shown, including what no client
reports: a shadow easing between its levels, a frame's activation, and a new
theme or scale. A frame with nothing new presents nothing.

A **fullscreen window that covers the output** is promoted to the one layer
the scene is: no base is presented, and the base's damage is kept for when it
shows again. `Compositor::fullscreen_cover` reads every condition from the
compositor's own state — visible, fullscreen, exactly the output, wholly
opaque, unshaped, and holding presented pixels for all of it — since a window
is resized before its app presents at the new extent. Promotion further needs
every content pixel opaque: with nothing laid beneath, a fully transparent
pixel would show the engine's black where the frame shows the desktop, so a
frame at a new size is held back until what the client presented covers it.
Only a fullscreen window's content is read for that, as it changes. A
desktop composed smaller than its output is presented as one desktop-sized
layer the engine scales onto it.

A display drawing its own frames promotes the same window too: the frame it
draws in place is that window alone, unscaled, unfaded and uncaptured, with the
pointer on the cursor plane or hidden. **A promoted window's presents are laid
straight from its client's frame** into the buffer the display scans — its one
layer, or the display's frame — rather than composed (`plans/GPU.md` GP6.4).
Each pixel is judged as it is laid, so a promoted window's presents are read for
their opacity no sooner: one short of opaque ends the promotion that frame, and
the frame is composed instead. Whatever is laid is opaque, and a frame that was
never laid is searched as soon as its window is not the one promoted, so none is
taken for opaque unread. A window whose view has no layer of its own is composed
with it rather than laid. What a frame laid into the display's own frame showed
is owed to the back buffer and recomposed once anything else can be seen.

A **solid black window over the whole screen**, with nothing of the pointer
drawn over it, is what the engine shows with **no layer at all**: its own
background, opaque black, so the screen goes black without a pixel written,
baked or held, at any scale or reveal (`Presentation::Blanked`). Every layer
is given back, the base's damage is kept as for a promoted window, and the
pointer's plane, which needs no layer, stays where it is. While a promoted
window or the black stands unchanged, a change beneath it presents nothing; a
sink that has seen none of it — a new one, or a display another presenter
drew into (`owe_output`) — is shown it again.

A refusal shrinks the stack rather than failing the frame. A window the
display cannot give buffers, or the lowest window on a layer of a stack the
engine cannot composite at once (`DriverError::OutOfRange`: scaled layers
outrunning a mirrored output's line buffer, say), joins the base with every
window beneath it. The layers above keep their buffers, the frame is planned
again within the same present, and the window stays in the base until its size
changes or another window's refusal is remembered in its place. A stack the
engine can never take (`LengthOutOfRange`, `Unsupported`, or `OutOfRange` for
the scaled desktop's one layer) keeps the output on the software path until its
mode changes, and a desktop layer the display cannot give buffers is not asked
for again at that size. A frame whose new layer has a buffer the display will
not open is carried by the software path, and the layers are tried again on the
next.

**The pointer** takes one of three routes: composited into the frame; on the
display's cursor plane (`Presenter::cursor`), which only a single sprite with
no trail or halo, unscaled, is given, so moving it presents nothing; or a
layer of its own above every window. Routing a pointer records where it is
due — a new shape is shown where the old one stood — and `place_pointer` or the
next `present` moves it there: `present` once the frame is handed over, so a
pointer carrying a window reaches the scan-out with it rather than ahead of it.
The session moves the plane between frames except while the pointer carries
what an owed frame moves at any point of the input batch it drained
(`SeatWake::Served`'s `carried`, from `DesktopShell::pointer_carries`), so the
batch whose release ends a drag still takes its last move with the frame. The
compositor also holds the rate the output scans at (`set_refresh_rate`), which
every animation on it is paced by. A presenter that was replaced — the
driver restarted under the session — is noticed by its buffers and plane no
longer being held, and the layers are rebuilt.

### Frames the display lends

A promoted window whose client draws in memory of the display's own
([display drivers](../drivers/display.md#frames-lent-to-a-window)) needs no copy
laid: its layer names the frame its client presented, `opaque`, and the engine
scans it where it lies (`Role::AsItLies`, `plans/GPU.md` GP9.18). It goes on
doing so as a layer beneath others, and the buffers the window's presents were laid
in are given back meanwhile.

Whatever else shows the window — a composite, a frost or a flattened window over it,
a recording, the frame where the engine refuses it a layer — reads the frame there,
as it would one in the client's own memory. The client's device drew it past the
CPUs' caches, so the first CPU to ask for the bytes of a present settles them
(`SharedFrame::bytes`); one nobody reads costs nothing. `take_lent_back` has a window
whose frames were taken back shown where it lies no more, so nothing drawn in them
since is ever shown as its picture, and owes the display a frame naming none of them;
`replace_lent` shows its newest from a copy, so that memory can go; and
`alone_on_layer` names the one window a lent frame could be shown for.

## Window views

A client whose window shows a small picture enlarged — an emulator's screen —
hands the compositor the picture rather than enlarging it itself: a `Resize`
carrying a `WindowView` names the picture's size, a placement rectangle of the
window, and a filter, and each frame then carries the picture's rows after the
window's own. The session takes the view's damage apart from the window's
(`FrameHost::view_presented`) and the compositor keeps the picture as
presented, opaque, refusing a present shaped as any other picture.

It is shown one of two ways, chosen each frame. Where the engine scales
(`AccelCaps::hw_scaling`), the window is opaque and on a free layer of its own
or promoted, the placement is clear of its rounded corners, no fade runs, and
nothing composited reads the placement — no frost or flattened layer above it,
no armed capture over it — it rides a **view layer** of its own directly above
its window's, holding the picture at its own size and shown enlarged over the
placement; the window's own pixels there are hidden and never enlarged into.
Everywhere else it is enlarged at the placement's size through the one frame
scaler (`tairix_crt::screen::Screen`, sharp or smooth as the filter says) and
composed in place of the window's own pixels there, so the frame, captures,
frosts, flattened layers and the taskbar's thumbnails
(`Compositor::window_thumbnail`) all read it as part of the window. The
enlargement is held only while software shows it: a view leaving its layer is
enlarged before the frame composites, one joining a layer gives it back, and one
nothing shows — a hidden window's, or any while no frame is composed — is not
enlarged until something does. A capture or a thumbnail enlarges what it reads.
A stack whose line buffer the engine cannot fill gives up its view first; the
view stays in software until the picture's size or its placement's changes. The
HVS enlarges through its one Mitchell–Netravali kernel, so its `Sharp` and
`Smooth` look alike. A view's picture, and every row enlarged from it, is
overwritten before its memory is let go, as a window's content is.

## Screen capture

Nothing reads scan-out back. No memory holds the screen as it is seen —
windows on layers are blended during scan-out, and the pointer rides the cursor
plane — so a capture is the scene composed afresh, through the one composite
path, into a surface the session owns (`plans/CAPTURE.md` CP5).

- **The tap.** `Compositor::arm_capture` takes a `CaptureTap`: the desktop
  rectangle captured, the one window shown where only it is (with its
  transients, every other left out, so the tap is armed once however the
  windows around it change), the windows left out (the capture's own chrome),
  the windows blanked (the lock and the authorisation sheet), and whether the
  pointer is shown. A listed window's transients go with it, and a window both
  left out and blanked is blanked. An area that is empty or off the desktop is
  refused, and a tap lasts until `disarm_capture` or the desktop changes size.
  No window, display or protocol request reaches one.
- **What it is owed.** Every change to the scene reaches the tap through the
  funnels the frame's damage takes, a window's own change on a free layer
  included, and where the tap shows the pointer the overlay's footprint is
  diffed whatever carries it, the cursor plane included. What the frame owes
  only for how it was shown — a layer given back, a promoted window's base,
  the screen reveal — owes the tap nothing. `take_capture_changes` swaps the
  region with the caller's, so a recording's ring allocates nothing once both
  have grown.
- **What it composes.** `compose_capture` composes a region into a surface the
  size of the area, in bands across the job runner: at full strength whatever
  the reveal, at desktop resolution, a left-out window as though absent, a
  blanked one as opaque black over its bounds with no shadow, and the pointer
  overlay from its own images. A frost is blurred afresh from what the capture
  shows beneath it rather than laid from a retained field, which holds what the
  capture leaves out, and the furniture cache is read but never filled. Every
  pixel is opaque, so the premultiplied surface is already the straight-alpha
  RGBA a PNG encoder reads.
- **The live frame is untouched.** A capture marks and clears no damage, owes
  the display nothing, counts nothing in `FrameStats` or `frame_totals`, and
  refreshes no field and settles no pointer footprint. Memory the heap or the
  reserved blur scratch refuses is reported as `CaptureError::OutOfMemory`,
  never left as a silent hole.
- **One picture.** The tests hold a capture to the software composite of the
  same scene whether the frame was composited, layered, promoted or scaled, to
  a twin that never had the windows the tap leaves out, and to a twin that
  composed no capture, frame for frame.

## Premultiplied alpha

Working in premultiplied alpha makes the *over* operator a single
multiply-add per channel and keeps per-surface, per-region, and
rounded-corner coverage correct:

- `Color::premultiply` converts an authored straight-alpha colour into a
  stored `Pixel`.
- `Pixel::scale_alpha` applies an opacity factor (per-window opacity ×
  corner coverage) by scaling every channel — colour and alpha — at once.
- `Pixel::over` composites a premultiplied source over a premultiplied
  destination as `src + dst * (1 - src.a)`.

`Color`, `Pixel`, and `Surface` (and the `From<Rgba> for Color` theme edge)
are defined once in the shared rasteriser `lib/raster` and re-exported by the
window manager. The taskbar paints into the same `Surface` type and reuses the
same colour algebra without depending on the window manager (`AGENTS.md`
§17.4) and without a second implementation (`AGENTS.md` §2.2).

## Rounded corners

`Corners::Rounded { radius }` rounds a window's corners; `Corners::Square`
is the opt-out. The shape is a `tairix_raster::RoundRect` of the radius the
style names. Coverage in `0..=255` is computed by deterministic
supersampling on a fixed grid (no `sqrt`, which `core` lacks), so a pixel
on a corner arc receives anti-aliased partial coverage and the
anti-aliasing is exactly reproducible in tests. The radius is clamped to
half the shorter side (`round_rect_radius`, the same clamp the coverage
applies). The taskbar's rounded edges reuse this same path rather than a
second implementation (`AGENTS.md` §2.2) — and because the bar floats clear
of the screen edges it faces (`Metrics::taskbar_margin`), all four of its
corners now round against wallpaper rather than two of them against the
screen edge.

`Corners::Painted { radius }` is the style of a surface that rounds *itself* —
a menu plate, the icon bar and its popovers, a tooltip, an application popup.
Its own pixels already anti-alias the arc, so the compositor takes them as they
are and uses the radius only as the silhouette its frost is weighted by and its
shadow is cut to. Cutting such a surface again would weaken its edge twice — the
arc pixel's own coverage multiplied by the compositor's — and leave a rim
lighter than the one it drew. The obligation that buys is the surface's: nothing
it draws may reach past its own arc, which the shared plate recipes guarantee
(`paint_titled_surface_plate`, `paint_framed_surface_plate`; see [the control
library](../lib/controls.md)) and the session's and the icon bar's tests assert
over every surface they present.

`Window::shape` is the one silhouette a window is cut to, whichever kind it
is: a **decorated** window takes its frame's rim radius (`WindowFrame::rim`)
and a plain one its own corner style, and either way the extent is the outer
rectangle. The frosted backdrop confined to its rectangle and the shadow it
casts weight themselves by it, and so do its own pixels unless they are
`Painted`.

A rounded silhouette leaves a curve where a rectangle would have a corner, and
an application's rows are square, so the window manager keeps content out of
that curve two ways:

- **The client is clipped to the frame's plate.** A decorated window's client
  pixels are cut to the rounded plate the frame fills inside its rim
  (`FrameRim::plate` — the concentric inset and radius the frame itself draws
  from). A pixel the plate does not fully cover belongs to the frame, whose own
  arc — the rim and the plate behind it — is what the curve is made of, so
  content can neither draw over the rim nor square off the corner. A plain
  window has no rim and no furniture to give way to, so its coverage
  anti-aliases its own edge exactly as before.
- **A corner row is furniture over its whole width.** The top and bottom
  furniture strips reach at least the rim's radius even where the reserved band
  is thinner than that, and the side strips take only the rows between them, so
  the frame's own render supplies every pixel of a corner row. A window whose
  content has been released still draws its curve.

The title bar draws no ground of its own: the frame has already laid its plate
under the whole window, rounded, so filling the band again would square off the
very corners the rim curves around — in the colour that is already there. That
plate is the **title band's** ground (`Palette::title_band`), not the window
surface the client draws its own content on, because the band is all of it the
compositor leaves visible: the client covers the rest.

## The client plate

**A decorated window's client rectangle is always fully covered.** The
client's own pixels cover as much of it as they extend to; every remaining
column and row is the window's body colour (`Palette::surface`) — the ground a
client draws its own content on, rather than the title band's ground the frame
lays beneath its band — resolved once per window with its band
(`Window::refresh_band`) and laid a run at a time on the composite's fast path
(`blend_solid_span`). An *undecorated* window is nothing but its client, so it
has no plate and draws nothing where it has no pixels.

This is what keeps a window one object while its client is behind:

- **A live resize-grab.** The window manager reaches the new outer rectangle
  on the sample the pointer moved; the client learns its new size, re-renders,
  and presents a round trip later. Without a plate the strip between the two
  was the desktop, showing through the middle of a window — the frame visibly
  running ahead of its own interior.
- **A client that presents short of its frame.** An app that rounds its own
  size down — a terminal snapping to whole character cells — presents a
  surface narrower and shorter than the reserved client area. The residue is
  plate, so the content still meets the decoration with no gap.
- **Released or unanswered pixels.** A window whose content went back under
  memory pressure, or whose app ignores the redraw request, reads as an empty
  window rather than a hole onto the desktop.

## Backdrop blur

A window may ask for the already-composited content *behind* its
rectangle to be blurred before its own — typically translucent — pixels
are blended over it, so a terminal or panel reads like frosted glass.
`Compositor::set_backdrop_blur(id, radius_px)` sets the radius in
**logical** pixels; `0` disables the effect. An app asks for its own
window's radius over the window channel
(`WindowClient::set_backdrop_blur`, below), which the protocol bounds at
`WINDOW_BACKDROP_BLUR_MAX_PX` — a validation limit on the compositor's
per-frame work, not a capacity that grows.

The desktop's own chrome is the standing consumer: the session places the
taskbar, every popup it opens — the program-library launcher, the hover window
picker, the notification popover, the Switchboard capsule's readout — and every
surface of an open menu chain with the theme's `chrome_backdrop_blur`, because
each is drawn on a translucent ground that only reads as frosted glass over a
blurred backdrop (`plans/GUI-CONTROLS-DESIGN.md`, "Surface ground"). It is asked
for as the surface is placed, so a chrome window is never shown for a frame
wearing the frosting of whatever was placed before it. A display engine cannot
blur, so on a layered present a frosted window's frost is composed in software
onto a layer of its own beneath its pixels (see
[Hardware acceleration](#hardware-acceleration)).

The radius is a desktop length, so it is authored once and converted to
physical pixels through the output's own `Scale::scale_length`, exactly as
every other desktop length is (see [Variable DPI](dpi.md)). The frosting
looks the same at every display density.

A frost is defined by what lies beneath its window, never by where the window
lies: the windows beneath composed as though none of them were frosted — a
frosted window beneath contributes its pixels over what lies under it,
unblurred — blurred at half resolution with samples taken past the window's
edges and replicated only at the screen's, and mixed back at the window's
rounded-corner coverage, the single `Window::shape` its pixels are weighted
by, so a rounded window's frosting fades across exactly the arc its own pixels
fade across. The
blur at a screen pixel is then a function of the windows beneath and the radius
alone, which is what lets it be kept and laid again wherever the window moves
(see [Retained backdrops](#retained-backdrops)), and no frost depends on
another. Treating a frosted window beneath as unblurred differs from blurring
its blur by that blur's residue seen through two panes and blurred again: a few
levels, where any is visible.

Composition is back to front. At a frosted window the compositor composes the
windows below only where the frost does not cover fully — its corners, and
what lies past its edges — and lays the frost over the rest: copied from the
window's retained field, blurring first whatever of the field is stale, or, for
a window the ration leaves without one, blurred where it is drawn. Either way a
blur reads its backdrop from the **frost plane**, a screen of pixels reserved
with the back buffer, into which the windows beneath are composed, unfrosted,
over the frost's reach of what it blurs. The window itself and everything above
it are composed after, and only the final segment encodes the scan-out frame.

The effect is `lib/raster`'s shared frost — the one frosted glass the desktop
has, whose box blur the login screen frosting a selected account tile draws
through too (`Surface::frost_region`, in place, at full resolution). The
compositor blurs bands of the screen from the plane, either into a retained
field (`Surface::blur_halved_from`), mixed back later at the shape's coverage
(`Surface::mix_from`), or mixed straight into the back buffer
(`Surface::frost_halved_from`); `lib/raster` holds the two routes to the same
pixels.

The blur is taken at **half resolution**. The backdrop is averaged two by two
into cells on a grid anchored at the screen's top-left, the cells are blurred
by half the radius, and each pixel is spread back from the two cells nearest
its centre along each axis, weighted three to one. A quarter of the area is
blurred: on the host, with a screen-sized plane, a Switchboard-sized field at
the window radius costs 1.32 ms where the full-resolution blur cost 3.30 ms, and
the slab a drag's margin crossing blurs costs a third to a half as much. On
photographs it keeps 98% of pixels within a level of the full-resolution blur at
the window radius, and two thirds at the chrome radius, 7, whose hardest edges
are up to 26 levels off. A frost reads its backdrop, and a change
beneath reaches into it, within `halved_reach(radius)` = `2 × ⌊radius / 2⌋ + 2`
of what it writes; a radius that scales to nothing is the backdrop itself.

The cells are blurred by a **separable box blur**: a horizontal pass then a
vertical one, each carrying a running sum so the window slides by one add and
one subtract per output. The cost is proportional to the rectangle's *area*
whatever the radius, never to area × radius. The horizontal pass is written into
a plane of cells, and the vertical one runs a strip of rows at a time, each
column piece carrying its running sums from strip to strip, so nothing a frost
works in grows with its area: the frost plane and a `tairix_raster::BlurScratch`
of the cell plane, lines, sums, a strip and the spread's lines are **reserved**
with the back buffer for the output and the installed runner. A frost never
allocates on the frame path, so a machine short of memory can never refuse one,
and a mode the compositor cannot reserve them for is refused like one it cannot
allocate a back buffer for.

A band is written exactly as the whole screen's blur writes it, so bands side
by side never seam. Every band's horizontal pass is taken before any band is
laid, because a band's neighbourhood reaches into the bands beside it and what
it must read there is the backdrop, not the blur of it. A band costs its lines'
priming as well as its area — `2 × ⌊radius / 2⌋ + 1` cells a line whatever its
width — which is why a field is blurred a whole slab at a time.

Every channel is averaged, alpha included: on premultiplied data that is
the same convex combination of the contributing colours that compositing
them would give, so the `colour <= alpha` invariant survives and no halo
appears at a translucent edge. Samples past the screen's edge replicate it,
which keeps the divisor constant, so a uniform backdrop comes out exactly
unchanged.

## Drop shadows

A floating surface casts a soft shadow onto whatever lies beneath it, so the
desktop reads in depth. `Window::casts_shadow` is the one rule: a *restored*
window casts one if it is decorated, or if it was asked to
(`Compositor::set_casts_shadow`) — which the session does for every menu plate,
every popover the icon bar opens, every tooltip and every application popup,
though not for the bar itself, which sits on the desktop rather than over it. A
maximized or fullscreen window casts none: it fills the area it was given, so a
shadow could only darken the bar beside it.

The light is overhead. A shadow is the surface's own silhouette —
`Window::shape`, corners and all — dropped by the theme's reach ρ
(`Metrics::drop_shadow_reach` through the output's scale) and softened by a
smooth, compactly supported biweight kernel over the same reach, in
`Palette::drop_shadow`. So nothing shows above the top edge, the shadow reaches
ρ beside each side and 2ρ below, and it fades to exactly nothing at the edge of
that. It is scaled by the window's opacity and only darkens what lies *outside*
the silhouette — its weight is multiplied by the share of the pixel the
silhouette leaves uncovered — so a translucent or frosted surface never shows
its own shadow through itself.

**Exact, and cheap, by linearity** (`tairix_raster::drop_shadow`, the one
definition the pinned `shadow` pass is held to as well; `shadow.rs` holds the
theme's levels and the ease). Blurring is linear, and a
rounded silhouette is its rectangle less four corner notches. The rectangle's
blur is separable, a horizontal and a vertical running sum of the kernel
(`H(x)·V(y)`), and each notch's blur is one small tile per corner radius,
computed once and mirrored to all four corners. A shadow pixel is therefore two
table lookups, a multiply and at most four tile reads, and nothing per window is
retained. Below a window the span between its corners is the vertical term
alone, laid as one solid blend, so per-pixel work is confined to the columns a
ramp or a corner reaches. The kit (`ShadowKit`) is rebuilt with the scale or
the theme and prebuilds the tiles for the theme's window and popup radii; a
surface too small for its corners rounds by less, and its tile is built before
the composite that needs it and dropped once nothing on screen rounds by that
radius. An allocation refused anywhere costs a shadow its corner notches, or the
desktop its shadows — never a frame.

**Two levels, and the change between them is eased.** The family the user is
working in — the window holding the focus with its transients — stands
*lifted*, and every other decorated window *rests*: its shadow is lighter
(`Palette::inactive_drop_shadow`) and shorter (`Metrics::inactive_drop_shadow_reach`),
so it reads as standing lower. Every other floating surface stays lifted
whatever holds the focus. The kit (`ShadowKit`) holds an exact `DropShadow` for each,
and a window whose height changes eases between them over the theme's
window-activation timing (`MotionInteraction::WindowActivate`), casting both
shadows at once weighted by how far it has risen — a crossfade between two
exact shadows rather than a guess at one between them. Under *reduce motion*
the timing is zero and the change lands in one frame. The ease is stepped from
the session's frame pacer (`Compositor::step_elevations`, its next frame asked
through `next_elevation_frame_in`), so a desktop with nothing easing arms no
timer, and a step marks a shadow only when it moves it.

**The footprint.** A caster's footprint is its bounds grown by what its shadow
darkens — at the larger of its two levels, so a window easing between them
never darkens a pixel its footprint does not cover — and
`tairix_wm::shadow_footprint(bounds, scale, theme)` is the one definition. It replaces the bounds wherever the question is *which pixels can
this window change*: the damage a move, restack, restyle, hide or close marks,
the windows a dirty rectangle considers, and the rectangle a hardware layer
spans. The bounds stay for everything about the window itself — hit-testing,
layout, its furniture, its frost, its content, and fullscreen promotion. A
caller that must keep clear of every pixel a window changes reads the footprint
rather than guessing a margin; the QEMU desktop verticals sample the wallpaper
outside it.

**Frost.** A frosted window's frost covers its own bounds, so a dirty rectangle
that reaches such a window only through its shadow composes it as a plain layer
there, rather than splitting the stack to blur a rectangle it does not frost.
The shadow is part of its caster's layer: a frosted surface above it blurs it
into its backdrop, and a change to it stales exactly the frosts above, within
their blur's reach of it.

## Input routing

`InputRouter` is the desktop's input-policy layer over the compositor's
scene graph. It tracks the pointer position and the focused window and
turns device-level pointer events (`InputEvent`) into window-manager
actions, reporting each through `InputResponse`:

- **Hit-testing** — `Compositor::window_at` returns the top-most visible
  window whose bounds contain a point, walking the z-order from the top
  down. Rounded corners are cosmetic and do not carve holes out of a
  window's input region (`AGENTS.md` §2.2).
- **Input-transparent overlays** — a window marked
  `Compositor::set_input_transparent` is composited exactly as before but is
  never resolved to by `window_at` or `pointer_target`, so it neither takes
  the pointer nor shadows the window beneath it. That is what a
  *non-interactive* overlay is: a tooltip plate appears under the pointer by
  construction, and one that became the target would fight the hover it
  exists to explain (`plans/TOOLTIPS.md`). Its pixels do not change, so the
  change marks no damage.
- **Double-clicking a title bar toggles the window's size** — two primary
  presses on the same window's title bar within the seat's double-click
  interval (`Compositor::double_click`, the one the session publishes to every
  application), timed by when their device reported them, report
  `WindowControl { control: SizeToggle }` and start **no** move-grab, so the
  window cannot drift under the gesture. The first press is the move gesture
  it has always been, and a press anywhere but a title bar in between breaks
  the pair. The pairing rule is the shared one every other surface uses
  (`tairix_input`'s `DoubleClickTracker`, keyed on the window id), so a
  title-bar double-click and a file-manager double-click cannot diverge. A
  window that cannot be maximized — a fixed one, or a tool window, which is
  resized by its edges alone — fails the size request closed, so the gesture
  changes nothing there.
- **Click-to-activate** — a primary-button press over a window raises it
  to the top of the z-order and gives it focus, returning
  `Activated { window, local }` with the press position in the window's
  surface coordinates. A press on the desktop background clears focus
  (`DesktopPressed`). The look follows the focus through one pass,
  `Compositor::follow_focus`: the focused window's frame is active (and a
  palette's while its family is in front), every other frame inactive, and the
  focused family lifted while every other window's shadow rests — so a window
  opened behind another never wears the look of the one being worked in.
- **Input that lands on nothing is reported, not swallowed** — the desktop
  layer beneath the window stack is a real surface with a real owner, so
  pointer motion that resolves to no window and starts no grab comes back
  as `DesktopPointerMoved`, and a key event while focus rests on the
  desktop (rather than a window) comes back as
  `DesktopKey { key, modifiers, pressed }`. `DesktopPointerMoved` carries
  **no position of its own**: the seat owns the pointer position, which is
  where the desktop layer's owner reads it from, so the response need not
  duplicate it. The router takes
  no action of its own for either — it only names where the input landed,
  leaving the desktop layer's owner to interpret it (moving a selection, a
  drag a press of its own started; a hover over an icon changes nothing).
- **Move-grabs** — dragging a window is an explicit grab started by
  `InputRouter::begin_move` (which decorations call when a press lands on
  a window's move handle, e.g. a title bar), not a behaviour armed on
  every press. Nothing moves until the pointer travels past the shared drag
  slop (`tairix_input::DRAG_SLOP`), so a click — the first of a double-click
  above all — never nudges the window; past it, holding the grab offset
  constant, motion drags the window (`Moved`). Releasing the button, or the
  window vanishing mid-drag, ends a move that moved (`MoveEnded`); a press
  that never travelled was a click and ends no move. Separating content
  clicks from window dragging avoids a "drag anywhere" hack
  (`AGENTS.md` §2.1).
- **A drag out of maximization keeps the window's size.** The first step past
  the slop of a move or a resize on a maximized window takes it out of
  maximization where it stands (`Compositor::unmaximize_in_place`, reported as
  `Unmaximized`), so the drag carries on at the size the window has and nothing
  snaps back when it ends. `Escape` during a resize puts back exactly the
  placement it began from (`Compositor::reinstate_placement`), maximized
  included.
- **A press holds the pointer until its own button comes up.** While any grab
  is in flight — a move, a resize, a window command, a scrollbar thumb or a
  client's press — a secondary press changes nothing, so a client holding a
  press is never left holding it without being told it ended.
- **A gesture the desktop takes away ends where it stands.** A screen lock, a
  modal prompt, a menu or a drag the desktop carries drains the seat's stream
  into itself, so the router never sees the release.
  `InputRouter::abandon_gesture` ends every grab in place and answers what is
  owed (`Abandoned`): the client whose press was taken is sent
  `PointerAction::Cancelled` at the place it last saw the pointer, a window a
  resize was dragging is told the size it settled at, and a tool window's owner
  is told its move ended over nothing. A pressed window command is released
  without firing.
- **A window the pointer leaves is told.** The router keeps the window whose
  content the pointer is over; motion onto another window, the window's own
  frame or the desktop, a release with the pointer outside the window that
  held the press, and the pointer passing to another router all leave a note
  (`InputRouter::take_client_left`), and the window's owner is sent
  `PointerAction::Cancelled` where it last saw the pointer, so nothing in it
  stays lit for a pointer elsewhere.
- **A dragged window keeps a grabbable patch of its title bar on screen.**
  The grab captures the bar's move surface — `TitleBarLayout::drag`, the
  span between the two command clusters — in window-local coordinates, and
  `clamp_move_origin` keeps that span inside `screen_rect`: the whole band
  vertically, and sideways at least a patch as wide as the band is tall. A
  window may still hang off any edge, which is normal on a desktop; it
  cannot be pushed somewhere with nothing left to drag it back by. The
  region is the whole framebuffer, so a single big desktop spanning several
  monitors is one region and a window may straddle two of them. An
  undecorated window has no move surface and is not clamped.
- **Furniture hover** — pointer motion that lands on a window's decorations
  is handed to that window's frame (and the frame the pointer just left is
  told too, so its highlight goes out). Only the window manager ever sees a
  pointer over its own decorations, so without this a command button could
  never light up under the pointer. The response is still `Ignored` — no
  client owns the motion — and the frame reports its own repainted
  rectangles, so a sample crossing the drag region costs nothing and one
  entering a command repaints that command alone. A hover that ends because
  the *seat* took the pointer away, rather than because it moved, ends through
  `set_pointer_focus(Left)` → `Compositor::frame_pointer_left`, which is
  position-independent for the reason above.

The router models *which* window owns the keyboard (`focused`); the key
encoding itself is a separate ABI concern and is not invented in the
compositor (`AGENTS.md` §2.4). The router never panics and fails closed:
`begin_move` without a focused (or still-known) window starts no grab
(`AGENTS.md` §2.9).

## Damage tracking

`tairix_geometry::Region` records the screen rectangles that changed since
the last frame (a window was added, moved, restyled, hidden, raised, or
removed). `Compositor::composite` recomputes only those pixels, returns the
region it recomposited, and clears the damage, so an idle desktop costs
nothing to recomposite.

The region's rectangles are pairwise **disjoint**: the same pixel is never
listed twice, however many updates marked it, so it is composited once and
presented once. Two far-apart updates stay two small rectangles rather than
collapsing into the bounding box between them. The type is shared
(`lib/geometry`) because controls report their own repaint rectangles with
it too.

What a present or a repaint changed reaches the damage as a whole region, not
one rectangle at a time: one merge walk over both (`Region::add_region`), the
frosts above staled where it reaches them, and a window on a free
layer stales that layer's buffers by the same region made the layer's own. A
saver's 128 rectangles into damage already holding hundreds so cost their
count, not their product.

A window with a backdrop blur widens what a change recomposes, but only by its
frost's reach: a frost at a pixel reads the backdrop within that reach of it, so
a change beneath marks the frost within that reach of the change — no more,
because the blur reads its whole neighbourhood from the frost plane, so a strip
of it is exactly what the whole frost writes there and cannot seam. Overlapping
frosts each mark their own reach and read nothing of each other. See
[Retained backdrops](#retained-backdrops).

**An update that changes nothing marks nothing.** `move_window` to the
origin a window already has, and `set_corners` / `set_visible` /
`set_opacity` / `set_backdrop_blur` to the value already in effect,
repaint no pixel; they still return `true`, because `false` means only
"unknown window". This matters because a presenter re-issues exactly
those calls every frame, and each spurious mark would recomposite a whole
window for nothing. A replaced *surface* (`set_surface`) is always
assumed changed: comparing two whole buffers costs more than
recompositing the window — which is why a surface that is repainted rather
than replaced goes through `repaint_window` below and marks only what it
painted.

**A present marks what its client named.** `show_client_frame` takes the
frame and what of it changed, in the client's own pixels; the compositor
translates that by the window's content origin and clips it to the client
rectangle, so nothing marks nothing and an over-large region never reaches a
neighbouring window.

**An embedder-painted window declares its own damage.**
`Compositor::repaint_window(id, size, area, paint)` is the window-content
mirror of `repaint_desktop`, for the surfaces the session paints itself — a
menu plate, and every surface of the desktop's icon bar (the strip, its
program-library popup, its window picker, its notification popover, and the
Switchboard readout). The window keeps the buffer it already has and
`paint` receives it with the rectangles of `area` clipped to it, in the
surface's own local pixels; only those are marked. A window whose content is
absent or is not `size` is given a fresh buffer and painted whole, and its
geometry follows that size; an unknown window, or a heap that will not give a
buffer back, changes and damages nothing.

The painter's obligation is the same as the desktop layer's: it must lay its own
background over each rectangle. Its one extra edge is handled for it — the
shared clip walk (`tairix_controls::damage::paint_parts`, which both
`MenuChain::render_surface` and the icon bar's painters go through) *clears*
each rectangle first, so a repaint starts from the state a fresh buffer would
be in. That matters where the background is translucent and rounded: a laid
colour replaces a pixel the shape fully covers but mixes an arc pixel toward it
by that pixel's coverage, so a corner repainted twice would otherwise opacify.
Both are asserted by painting the same recipe both ways and comparing every
pixel.

**A window is dragged within a range, not down from nothing.**
`Compositor::window_resize_bounds` answers that range as one value, and an
interactive resize reads it afresh on every sample, so the range a drag obeys
is always the one the window declares now.

Its floor is the greater of two real floors:

- the *furniture's* floor, `WindowFrame::min_outer_size` — a band wide
  enough to seat all four commands with one command's worth of drag surface
  left between them (`TitleBar::min_band_width`), and the bands plus one
  standard control of client in height. It holds for every decorated
  window, including one whose application declared nothing.
- the *application's* declared minimum client extent, adopted through
  `Compositor::set_window_client_size_range` from what the app stated when it
  created its window. Without it an app that cannot lay out below some size
  resizes itself back up while the drag keeps shrinking, and the two fight
  once per pointer sample — the window and its content visibly bouncing.

Its ceiling is the application's alone, and absent unless it declared one.
An application whose content stops growing — a board of square cells, a
fixed-column instrument panel — gains only dead margin past a certain size,
so a drag stops there and the size toggle maximizes to that extent instead
of filling the work area with margin. A maximized window takes the work
area's origin either way, so where it appears does not depend on whether it
has a ceiling. The furniture has no ceiling of its own, and a declared one
never falls below the floor: a window that cannot be laid out smaller is not
made smaller to honour it.

The range bounds a *user* resize. An application sizing its own window is
choosing that size, so `resize_window_client` is not clamped and a window
created outside its range is not resized under its owner.

**The range is restatable, because content constraints move.** An app whose
smallest and largest useful client change — a board switching to a larger
board, a layout remeasured at a new desktop density, a listing that shrank —
restates them with `WindowRequest::SetSizing`, and the session adopts them
through the same `set_window_client_size_range`. Left unstated the window
manager would go on enforcing the range of content the app has stopped
showing. What may not change is whether the window is *resizable* at all,
since that decided the furniture it was decorated with: a sizing whose kind
differs from the window's is refused (`Errno::NotSupported`) rather than
half-applied.

**A restated range binds the window as it stands.** A window the new range
no longer holds is brought inside it (`Compositor::hold_window_in_size_range`)
and its app told with a `Resized`, so an app states what its content needs
and never resizes itself to match. A restored window keeps its top-left
corner, and a floor grows it no further than the work area or its own extent,
whichever is larger: the range is not a way to spread a window past the
screen unasked. A maximized window is maximized afresh, exactly as a new
maximize would take it. A fullscreen or fixed window is not bound, and
restoring — from maximized or fullscreen alike — lands inside the range the
window has by then. A drag in flight is held to a restated range at once,
from where the pointer rests (`InputRouter::restate_resize`), and its app told
as for any sample: content that grows taller as its window is narrowed raises
the ceiling, and the same drag can then take the window as tall as the pointer
asks. Only the axis a drag is moving is held while it runs, so its release
settles the other inside the range (`resize_drag_event`). An app that wants one
particular size within its new range asks for it first and then restates, and
so is already inside.

**The frame is the window manager's; the pixels are the client's.** A
window's content is the size the *client* presented, never the window
manager's own resize: `resize_window` and `resize_window_client` move the
geometry the compositor draws and lays the furniture out from
(`Window::client_size`) and do not touch the content. This is what makes a
live resize correct.
A resize-grab moves the frame on every pointer motion and tells the app its
new size on every one too, so its content is resized with the frame rather
than stretched until the button comes up. The compositor simply draws the part
of the content that lands inside the client area (`Window::row`) and fills the
rest of that area with the window's own plate (see [The client
plate](#the-client-plate)), so an app a sample behind is a sample behind — and
never a gap between its content and the decoration around it. A frame of
another size carries nothing over, so the whole client area is marked dirty
rather than what the client named.

**The drag owns the geometry for its whole duration.** It recomputes the
outer rectangle from the captured start and the live pointer on every sample,
so `WindowHost::window_resized` accepts the app's re-map *without* moving the
window while a grab is live (`InputRouter::resizing` names the grabbed
window): adopting the size the app re-mapped at — necessarily a sample stale —
would set the window back to wherever the app had got to, and the two would
fight once per pointer sample. The settled size goes out when the grab ends,
and the app's `Resize` moves the geometry again from there. An app that takes
longer than a sample to make a size's frames may show those of one it was told
before, grab or none: such a `Resize` says it is `interim`, and its frames are
taken as they are during a grab (`WindowHost::window_reframed`), the window
keeping its size until those of its own come. A window a GPU draws follows a
drag so (`tairix_window::swapchain`).

**A resize to the geometry already in force costs nothing.** `resize_window`
and `resize_window_client` accept it — the drag has to be told its window is
alive, and a refusal ends the grab — but mark no damage and keep the window's
rendered furniture, exactly as a move to the current origin does. Most samples
of a drag do not move the grabbed edge: the pointer wanders along the axis the
edge does not follow, and a drag held at the window's minimum recomputes the
same rectangle for as long as it is held. Repainting on the *request* rather
than on the *change* re-rendered a whole window's furniture and recomposited
it, per sample, for a geometry nobody could see change.

**A run of resize reports folds to its newest, three times over.** A client
extent is a value the window converges on, not an occurrence it must witness.
The session's input drain keeps only the last `Resized` of an unbroken run
over one window (`DesktopShell::pump`) — it forwards the window's *current*
extent, and the whole batch is applied before any outcome is forwarded, so
every earlier sample of the run would carry the size the last one settled on.
Behind that, the hold-back overwrites a held `Resized` where it stands (see
[the desktop session](./session.md)) and the shared client reader
(`tairix_window::WindowEvents`) drops the stale ones it has already been
sent. An app slower than the pointer therefore lags a frame, never a queue of
re-maps for sizes the window has already left.

That last fold is the one an app can *lose* by not reading through the shared
stream, and losing it is visible: the mailbox holds
`EVENT_MAILBOX_CAPACITY` samples, the session leaves the geometry to the
grab while it is live (`window_resized` defers to
`InputRouter::resizing`), and the moment the button comes up it starts
honouring the app's re-maps again. An app that then applies each queued
sample walks its own window back through the tail of the drag before
settling. So every windowed app reads through `WindowEvents` — including the two
whose loops own their park (the terminal emulator and Switchboard), which
take the drain alone rather than spelling a mailbox drain of their own.

**Cursor damage is the rectangle it left plus the one it reached.** The
pointer overlay is not damaged as it moves; `composite` diffs the
cursor's current footprint against the one the *previous* composite drew.
A desktop that pumps a whole batch of pointer samples before repainting
therefore recomposites two rectangles, not one per sample: no
intermediate position was ever drawn, so those pixels are already
correct, and the composited frame is byte-for-byte the one a single move
to the same place produces. A move that lands on the identical rectangle
repaints nothing. Replacement artwork (`set_cursor`) always repaints,
even on an identical rectangle, because the pointer picking up a text or
resize shape without moving changes the pixels there.

**Whether the cursor is shown is kept apart from its artwork.**
`set_cursor_hidden` takes the pointer off the screen — a screensaver covers
every window, and the cursor would otherwise be the one thing drawn over it
— while the artwork and the hotspot go on following the seat. A cursor
refresh therefore cannot bring a hidden pointer back, and showing it again
draws it where the pointer is now, in the shape it has now. Hiding and
showing damage the footprint like a move.

`Compositor::has_damage` answers exactly what the next present would
send: `true` if and only if at least one pixel would be recomposited or is
still owed by a frame the display refused, counting a pending cursor move
or artwork change and discounting damage marked wholly off screen. A
session driving a wake loop can therefore skip a frame outright when it is
`false` without ever missing a repaint.

## Presenting only what changed

`Compositor::present` composites and then moves the smallest sensible
number of bytes:

- **No damage presents nothing.** The display is not called at all, so a
  wake that changed nothing costs neither a copy into a frame nor the
  driver's own. The first frame still shows: a new compositor marks the
  whole screen dirty.
- **A frame is drawn where the display reads it.** It is planned first —
  every output pixel it encodes — and the display hands over its own back
  frame with what that frame lacks (`Presenter::present_drawn`): the plan
  and what the frame missed while the other was shown, which is encoded from
  the back buffer. Nothing is copied into the display afterwards. A display
  holding no frame of its own is remembered as one until a new sink
  arrives, and is sent the compositor's own frame (`Presenter::present`)
  instead, brought level first wherever frames drawn elsewhere left it
  behind. A frame no display drew is composed into the back buffer alone
  and owed.
- **A frame is presented once, naming everything it changed.** One present
  carries the frame's disjoint dirty rectangles, or the whole frame where
  damage covers the screen, and the driver moves only the damage on. The
  bytes moved are proportional to what changed rather than to the box around
  it — a dirty taskbar strip along the bottom edge plus a cursor near the top
  is two small copies, not a near-full-screen one — and a scattered frame
  costs one round trip, not one per rectangle.
- **Covering the screen and spanning it are different questions.** Two
  far-apart corners have a bounding box the size of the screen while
  changing a few dozen pixels, so the whole-frame path is reserved for
  damage that really is the surface. `tairix_display::damage_list` is the
  one place that decides, and the client's frame ring honours the same
  distinction: a buffer catching up copies the rectangles it missed, not
  the box around them.
- **Past `MAX_DAMAGE_RECTS` rectangles the list degrades to its bounding
  box** — over-covering costs pixels, dropping a rectangle would leave
  stale ones on screen. It is still one present: the bound is what one
  message carries, not how often a frame may publish.
- **A frame the display refused is still owed.** Its region is kept and
  sent again with the next present, even when nothing changed in between,
  and only that region — not the whole screen.

## Retained backdrops

A frosted window's frost is laid from a **field** (`FrostField`): the blur over
a screen rectangle holding the window's, unmixed, and the part of it that is
stale. The blur is a function of the windows beneath alone, so the field stays
right however the window moves, resizes or changes shape inside it, and the
dominant interactions blur nothing: the pointer moving inside a frosted
terminal, a window dragged across one, the frosted window's own repaint, and
the frosted window dragged inside its field. Laying the frost copies the field
wherever the shape covers fully and mixes it at the corners over what was
composed beneath them; nothing else beneath the glass is composed.

- **A change beneath stales only its reach.** A change to a window beneath a
  frost — its content, position or shadow, or a restack that puts it there —
  stales the field, and marks the frost on screen, within the frost's reach of
  the change, and nothing of any other window's frost, since no frost reads
  another. A change confined to one window's own layer reaches only the frosts
  above it; a change not confined to a layer (the root fill, the desktop layer,
  the density or theme, a restack) reaches every frost; and a change no frost
  reads — the cursor overlay, composed after every window — reaches none. The
  screen reveal composes nothing at all (see [Screen reveal](#screen-reveal)).
- **A drag blurs a slab per margin, not a border per sample.** A window's first
  move gives its field a margin of the blur's radius about its rectangle —
  about the border every sample re-blurred before — and a move past it shifts
  the field in place, keeping what it holds, and blurs only the slab entered.
  The Switchboard-shaped drag of `plans/GPU.md` §7.1 blurs on 7 of 60 samples,
  5 356 px a sample on average, where every sample blurred 125 924 before. A
  narrower margin costs the same priming per line for less travel, and one held
  only ahead of the motion thrashes on a pointer's jitter.
- **Fields live in a bounded, pressure-governed cache**, ceilinged at the
  machine's share of its memory and never below one screenful, given back to a
  screenful at mild and moderate pressure and to the reserve when it is severe,
  and **wiped** on release, because a field is a blurred image of whatever the
  user had on screen. A field is fitted before the pass — shifted in place
  across its margin, regrown around a resized window keeping what it held, or
  made — so the pass only writes into fields in place and no admission can
  evict one it is using. That fitting is a frost's one counted lookup a frame
  (`ReclaimCache::find`), so a frost every frame shows is the last a pressured
  cache gives back; one the frame does not show — untouched, or touched only
  beneath the interiors of frosts above — is neither looked up nor given a
  field.
- **A density or mode change empties the cache** through its epoch, and a
  window whose blur is set to zero releases its field at once.
- **A window translucent as a whole with no blur retains nothing.** A blur of
  radius zero is the backdrop as composed, which a frost's backdrop no longer
  is, so such a window composes through the blend path. Nothing in the desktop
  draws one: the library popup that fades is frosted too.

### Retention is rationed, front to back; a blur never is

A field is a *whole window's* rectangle or more, and stacked frosted windows all
read the same pixels, so `n` of them want `n` screenfuls of retention against a
budget that may hold far fewer. Asking "does one more fit?" of each in turn
answers *yes* for every window in such a stack, so each frame would blur one,
evict another and re-blur it the next, and the cache would serve nobody.

`Compositor::grant_backdrops` therefore spends the cache's live ceiling from the
**front** of the stack and stops (`ReclaimCache::holds`, which weighs a whole
set against the ceiling rather than one entry against what is charged). What
the budget reaches is **retained** (`Window::is_retained`). The ration is
settled before the band is enforced — every frame, and when the session trims
at a deepened band (`trim_frost`) — so pressure takes the frosts the ration
withdraws, never the one it keeps because it happened to be looked at least
recently.

What the budget decides is retention, and only retention. **Every visible
blurred window is frosted, every frame it shows** (`Window::is_frosted`): the
cache is an accelerator, never a condition of drawing the blur, so no budget,
pressure band or refused allocation can take a window's glass away. Neither
answer changes a pixel, so the ration changing its mind — and it turns
on the live pressure band as well as the scene — marks no damage; a window that
loses its retention gives its entry back at once, so the windows still retained
are weighed against a budget it has returned.

### Desktop chrome is served first

The ceiling is spent a **tier** at a time (`FrostTier`), front to back within
each: blurred desktop chrome, then blurred application windows. A tier is the
only thing that can put a window ahead of the ones in front of it, which being
nearer the front does not by itself make a frost worth.

Chrome is `!Window::is_app_presented()` — the existing, exact distinction: a
window the embedder paints itself, which is the taskbar, a session dialog, or
the lock screen. It is permanently on screen and its frost is a band-sized
slice of the budget, yet it is an ordinary compositor window and deliberately
*not* pinned topmost, so it sits at the **back** of the stack. Weighed there in
one front-to-back sweep, a default terminal took the ceiling ahead of it, and
the bar kept its retention only while the applications' frosts happened to
leave a bar-sized slice over.

Depth is bounded by the one fact that matters — what can be retained — rather
than by a window count that a large screen would waste and a small one could not
afford. One screenful is not that bound: a window beneath translucent glass
still shows through it, so two overlapping frosted windows want two frosts of
the same pixels, and on a 1024×768 output a Settings window under the
Switchboard already wants more than a screenful. The ceiling is therefore the
machine's share of its memory, never below one screenful
(`tairix_reclaim::stacked_ui_cache`), so an ordinary stack of windows is never
rationed. Mild and moderate pressure take it back to one screenful, giving up
the retention of what is stacked beneath first, and severe pressure to the
shared reserve. Because the frame never over-commits the budget, nothing is
admitted only to be evicted.

### An unretained frost is blurred where it is drawn

A window the ration leaves without a field is frosted where the frame
recomposes it and the frosts above leave it seen: its backdrop is composed into
the frost plane over the blur's reach of what it draws, blurred, and mixed into
the back buffer. Its frost on screen stays right wherever the frame leaves it
alone, because a change beneath marks exactly what it stales.

So what pressure costs is work, never the look, and the work is bounded by
what the frame changes: with the Switchboard dragged over a Settings window
whose frost pressure would not retain, every frame is the frame a machine
retaining both draws and recomposes exactly as many pixels, and a cursor sample
over the unretained glass blurs at most 64 pixels — all asserted against a
compositor that retains both. On the sixteen-terminal cascade, a cell repainted
in the front window blurs **0** pixels and recomposes under 4 000. A change
beneath a deep stack of unretained glass is the costly case: every pane above
it that it reaches is blurred again over that reach.

Losing a frost costs blur work and never a wrong pixel, which is what makes the
cache an accelerator rather than a correctness requirement. That is asserted,
not asserted-about: the compositor's tests compose one scene three ways —
reusing retained frosts, blurring afresh every frame, and with no frost budget
at all — through some thirty mutations (content presents above, below and
inside the frost, cursor motion, a fade, restacking, geometry, radius, corner,
scale, theme and mode changes, overlapping frosts, a frost clipped by the screen
edge, and window removal) and require the scan-out frame *and* the back buffer
to be byte-identical after every one, and a frost is held pixel for pixel to a
naive reference of its definition before and after a drag. `lib/raster` proves
separately that blurring any set of disjoint bands is bit-for-bit the whole
blur there, reading its backdrop only within reach of the bands, and that a
blur kept in a field and mixed back is the frost written in one pass.

## What one frame cost (`FrameStats`)

"The desktop feels slow" is not a defect report. `Compositor::frame_stats`
returns the counts the composite pass that just ran actually paid, so the
complaint becomes a measurement: *we blended 4.2 M pixels to change 3 200.*
The accumulator is reset at the start of every composite, so a snapshot
describes that frame and nothing else.

Every field is a **count of work, never a duration**. Counts are exactly
reproducible for a given scene, so a test may assert them and stay green under
any machine load, which a wall-clock figure cannot. The compositor is `no_std`
and holds no clock: an embedder that wants a duration owns the clock and pairs
its own measurement with these counts. Counters saturate rather than wrap — a
wrapped one would read as a suspiciously small frame.

| Count | What it says |
|---|---|
| `damaged_px` | Screen pixels inside the frame's dirty rectangles, after screen clipping and after any blurred window whose frost had to be recomputed widened the damage it touched. The size of the job — the denominator for everything else. |
| `blended_px` | Layer contributions blended through *over*. Contributions, not screen positions: a pixel two windows both draw at is one damaged pixel and two blends, so this may legitimately exceed the damage — and that ratio is what says whether the frame paid for depth nobody can see. |
| `opaque_px` | Pixels resolved by copying a fully opaque run of the front window's own pixels, or by filling one of its solid colour or plate. Each cost no blend, and everything beneath it was skipped, which is why `blended_px` falls as this rises. |
| `blur_px` | Pixels rewritten by a *recomputed* backdrop frost. A frost served from the retained one is copied rather than blurred and counts nothing here, so this is exactly the blur work the frame could not avoid — and zero is what a repaint inside a frosted window should read. |
| `encoded_px` | Damaged pixels converted to scan-out bytes. What a frame the display drew in missed while another was shown, caught up from the back buffer, is upkeep rather than the frame's work and is not counted, so this never exceeds the damage. |
| `dirty_rects` | Dirty rectangles the frame redrew, whether by recomposing them or by encoding them afresh from the back buffer (a fade step). |
| `present_calls` | Calls the frame made into the display driver to publish itself — the round trips of the section above. |
| `chrome_hits` / `chrome_misses` | Window-furniture lookups served from the retained cache versus rendered again, whether the cache then kept them or refused. |

The counts are independent of how the frame was divided: each band tallies its own
work and folds it in once it is done, so a band never touches shared state while it
runs and a split frame reports exactly what a whole one does.

The reading that matters is **damaged vs blended vs screen pixels**: damage
far below the screen means the damage tracking is working, and blends far
above the damage means the frame is compositing depth the user cannot see.
`FrameStats::is_idle()` distinguishes a frame that changed nothing from one
that changed a little, so a wake that did no work reports *idle* rather
than a row of zeros pretending to be a frame. A fade step is the honest
extreme of that reading: it damages and encodes the whole screen and blends
none of it, because the composed pixels it presents are the ones already
there.

### And what every frame cost (`frame_totals`)

One frame's counts are a live gauge; a *gesture* needs the run of them.
`Compositor::frame_totals` returns the same accumulator's since-epoch
`DesktopFrameTotals`: the counts above summed over every frame composed
against the current screen, plus the worst single frame's damage and blends.
The peaks are why the aggregate is not simply an average — a hover that
repaints one control and one that repaints the screen have similar means and
very different worst frames, and the worst frame is the regression the damage
tracking exists to prevent.

Each frame is folded exactly once, when the next one opens, and the frame
still in progress is added to a *copy* on read — so reading the totals twice
gives the same answer, which a reader on a frame path relies on. A
display-mode change starts a fresh epoch: every pixel figure is read against
`screen_px` as its denominator, and counts taken against a different screen
answer a different question.

**A wake is not a frame.** `Compositor::present` opens one only when there is
damage pending, so a run loop calling it on every wake — which the session's
does — leaves the totals untouched while the screen is idle. That is what lets
a reader use them as a change signal: the session's own publisher (below)
republishes exactly while they move, and counting idle wakes as frames would
have left it doing so for ever on a desktop nobody was touching.

`DesktopFrameTotals` is an ABI record because it leaves the process: the
session publishes it to the System Information API, where a monitor, a shell
(`sysinfo frames`), or a regression gate reads it under
`CAP_SYSINFO_GLOBAL` (`docs/src/abi/sysinfo.md`). The decoder there refuses
counts no composite pass could produce, and the compositor's own tests
round-trip its fold through that decoder — a producer the receiver would
reject is a defect on this side.

**A gesture is judged on a bracketed window, never on the epoch.** The peaks
are the right reading of *a gesture's* frames, but the published epoch begins
at the session's first frame and bring-up legitimately composes full-screen
ones — the wallpaper and the reveal fade — so the epoch's peak is bring-up's
and its mean is too. A gate therefore samples the record either side of the
gesture and judges the difference, whose counters are all work rather than
time and so are load-independent.
`tests/integration/desktop_hover_qemu_aarch64` is that gate: it boots the
production aarch64 graphical session and launches the `framestats` fixture from
the program library; once the launch has settled, it takes a sample at each
click on the fixture's slot on the icon bar and sweeps the pointer the length of
the bar between two of them. The fixture is what makes the reading
reachable at all — the query is userland IPC, which a freestanding test kernel
cannot issue, so the fixture asks and re-emits the counters through the system
log, where the guest decodes them. The window is then held to its total damage
as a count of screens, overdraw per damaged pixel, no more recomputed frost than
the damage it serves, no re-rendered furniture, and no more driver calls than
rectangles and frames. It must also have composed a frame, and one is all it is
asked for: the desktop drains the sweep's waiting moves into as few frames as
its speed allows, so a frame count measures the host rather than the gesture.

## Server-side window decorations

Window decorations — a title bar carrying the command controls its window
supports in two corner clusters (put-to-back and close at the leading edge,
minimize and size-toggle at the trailing one) with the identity and title
left-justified in the span between them, and the frame rim — are drawn by the
**window manager**,
never by an app (`AGENTS.md` §10, `plans/GUI-CONTROLS-DESIGN.md` §1,
§11.17–§11.23; `plans/COMPOSITOR-WORK.md`). An app supplies only its content
surface and typed window metadata; it can neither paint over nor receive input
from the chrome. The furniture family itself lives once in
`lib/controls::window` (`WindowFrame`, `TitleBar`, `WindowControl`,
`ResizeGrabber`) and is composed here, so there is no second visual recipe
(`AGENTS.md` §2.2). A command is *bar-seated*: it wears no perimeter of its own
in any state and no plate at all while it rests, so it states hover and press on
its plate alone and the row reads as part of the bar
(`plans/GUI-CONTROLS-DESIGN.md` §6). Each of the four lights up in its **own**
hue — red to close, yellow to minimize, green to the size toggle, blue to
put-to-back — so the pointer landing on one says which command it is about to
fire before the glyph is read. The wash is authored at half opacity and resolved
against the window body, so the title bar tints rather than being covered; a
press deepens it, keyboard focus still states itself on the ring inside the
plate. See [theming](./theming.md) for the four roles.

- **A command cell is a square that carries no margin.** The cell *is* the
  button: it fills the band's height, it is as wide as it is tall, it touches
  the cell beside it, and the outermost one in each cluster is hard against the
  band's end. So a hover lights every pixel between one command and the next
  and a press lands anywhere in the cell — where the older layout centred a
  narrow upright slot in the band with gaps around it, leaving strips where the
  highlight dropped out and a click did nothing. A cell's width is the band's
  own height rather than a metric of its own: two numbers that have to be equal
  for the cell to be square are one number too many, so `title_bar_height` is
  the only thing that sets it.
  The two spacings that remain are not button margins: one holds the identity
  group off the commands, the other its title off its icon. Where a cell meets
  the band's end the window's rim curves through it, so that one corner curves
  with it (`BandCorner`) while the other three stay square — a cell rounded on
  every corner would read as a floating tab rather than part of the bar. The
  plate is drawn larger than its cell in the directions whose corners must stay
  square and clipped back to the cell, so one rounded-rectangle fill yields
  exactly one rounded corner and the window's silhouette is never squared off.

- **The band carries its application's hue.** A decorated window whose identity
  icon has a discernible colour washes its title band with it: strongest at the
  icon and fading out in both directions over `Metrics::title_hue_reach` (500
  logical pixels), across the full band so it runs *behind* the commands on a
  short bar, at `Palette::title_hue_alpha` (a little under a third) so it reads
  as a tint on the chrome rather than a second, blurrier copy of the icon. A
  reach rather than a width: a wide bar keeps its far reaches plain instead of
  stretching one ramp ever thinner, and a narrow one is tinted end to end. An
  unfocused window's icon greys out but its hue only *partly* desaturates — it
  is the last thing still saying which application owns that window, and a
  desktop of identically grey bars reads worse, not calmer. Greyscale or absent
  artwork lends no hue and the band stays plain. The dominant colour is resolved
  once, by `Surface::dominant_color` where the artwork is installed, never
  re-read per repaint; the wash itself is `Surface::wash_region` under a mask
  that multiplies the fade by the rim's own arc, so a band drawn corner to
  corner cannot square off the window either.

- **The rim is bevelled, and the band stands proud on its foot.** The furniture
  is lit by the desktop's one key light, from the upper left: a ring as wide as
  the frame border runs round the rim, washed with `Palette::bevel_light` where
  its outward normal faces the light and `Palette::bevel_shade` where it faces
  away, turning through each corner with the normal's own direction
  (`Surface::wash_ring` with `RingInk::Bevel`). The rim already lights and
  shades the title band's top and sides, so the band adds only its foot — one
  border deep in `bevel_shade` where it meets the client — and every bevel line
  is one border wide rather than two side by side. The foot is laid after the
  bar's own marks, so it runs unbroken under a lit command. Both are washes, so
  they lift and deepen the rim's neutral tone and a hue-washed band alike. The
  heavy contrast inner rim line is a solid ring on the same primitive, which is
  what keeps it on the plate's own corners.

- **Reserved band (geometry).** `Compositor::set_window_frame` attaches a
  `WindowFrame` and reserves a furniture band *around* the client from the
  frame's `FrameInsets` at the active `Scale` and `Theme`: the window's
  outer `bounds` grow to hold the decoration and the content surface is
  presented inset at `window_client_rect`, so the client never receives frame
  input. That band is the border plus the title bar above and the **thin
  frame rim** on the other three edges — the same for a resizable window as
  for a fixed one, because a band wide enough to grab would show as dead
  space around every app's content. A resizable window's extra grab room
  lives in the hit map instead (below), never in this geometry.
  `clear_window_frame` collapses the band back to the bare surface. A DPI
  (`set_scale`) or theme (`set_theme`) change re-resolves the band for every
  decorated window.
- **Rendering.** A decorated window's furniture is a `WindowChrome`: the
  four strips the frame actually draws into — the top (title) band, the
  bottom band, and the two side borders — painted through
  `WindowFrame::render` / `TitleBar::render` (rim, body, the owning
  application's identity icon, the sanitised title text via `lib/font`, and
  the four command controls), using the one
  `lib/raster` fill and the shared rounded-corner path — so the rim's
  rounded corners stay transparent and the desktop shows through. Only the
  strips are kept: the region between them is never sampled (the compositor
  draws the window's own content there), so retained bytes follow the band
  thickness and not the window area — a 1920×1080 window's furniture costs
  roughly a thirty-fifth of what one outer-sized surface did.
  **Nothing outer-sized is allocated on the way there either.** Each strip is
  a `Surface` the size of its own band that the whole frame paints *into*,
  standing in for that band's rectangle of the window
  (`Surface::with_origin`): the frame draws across the outer rectangle in the
  window's own coordinates and every write outside the band is off the
  surface and dropped. So the largest buffer a chrome render asks the
  allocator for is one band, not one window — which matters because the
  render is per *cache miss*, and the cache is ceilinged at a screenful and
  reclaimed under pressure, so a cold screenful of decorated windows used to
  re-pay a window-sized transient each. A strip is pixel-identical to the
  same rectangle of a whole-window render, because a stated origin places
  every shape, ramp and ordered dither where the drawing says rather than
  where the buffer begins. The band is composed only where the surface
  admits some of it (`Surface::admits`), so a strip the title does not reach
  neither elides its text nor rasterises its identity glyph. The compositor
  samples those strips in the reserved band and the client content inside
  them (`Window::row`), for both the software and the
  hardware-accelerated present paths; a screen row needs at most two of
  them, since a row is either in the top/bottom strip or crosses the client
  between the two side borders. Those two strips are as deep as the rim's
  corner radius wherever the reserved band is thinner (above), so on a corner
  row the frame draws the curve and the client is clipped out of it — which is
  the only way furniture and client share a row, and it reaches no further in
  than the radius. The furniture is animation-free, so it is reduced-motion
  correct by construction — the one eased change a window makes, its shadow's
  height, honours *reduce motion* itself ([Drop shadows](#drop-shadows)) — and
  high contrast thickens the command-glyph strokes.
- **Retention (bounded and reclaimable).** The strips are *derived* pixels,
  so the compositor holds them in one shared, pressure-governed
  `ReclaimCache` keyed by `WindowId` rather than each window pinning its own
  copy for as long as it exists. The cache is ceilinged at one screenful —
  no more furniture than fills the screen can be visible at once, so
  anything above that belongs to minimised, off-screen, or stacked-under
  windows, and those are exactly the entries eviction takes first. It is
  charged to the owning seat, and because furniture carries the window's
  title it is *wiped*, not merely dropped, on release. The embedder builds
  it (`tairix_wm::chrome_cache`) from the real output size, seat, pressure
  gauge, and audit sink and hands it to `Compositor::new`, exactly as it
  does the cursor and taskbar-icon caches; the session trims all three when
  the kernel reports a deeper memory-pressure band and tears them down at
  logout or seat loss. A single window's change (title, focus, resize,
  size-state, decorating, closing) releases just that window's entry; only a
  DPI or theme change moves the cache generation and drops every entry at
  once. The cache is an accelerator and never a correctness requirement:
  furniture the cache refuses — an exhausted budget, a pressure band that
  forbids growth — is rendered for that frame alone, and the composited
  output is byte-identical whether the cache is warm, has just been emptied,
  or can retain nothing at all.
- **One funnel decides the repaint and the retention.** Every mutation that
  can change how a frame is drawn runs through one internal helper that hands
  the mutation a damage sink, marks exactly the rectangles it reported over
  that window's layer, and releases the window's retained furniture *only when
  something was reported*. So a mutation that changes no drawn pixel — a title
  set to the label already there, an activation re-asserted, a pointer sample
  crossing the drag region — marks nothing and keeps its rendered strips, and
  a hover that reaches one command control costs that control's rectangle
  rather than the band it sits in. Neither the marking nor the invalidation is
  a caller's to remember.
- **Activation and title.** `Compositor::follow_focus` repaints a window's
  title and controls for the focused/unfocused state the `InputRouter` tracks. The *rim* is not part of that: every window wears the
  one quiet `frame` neutral at every activation, because the rim is the line
  the eye reads a window's shape by — brightening it on focus made the
  boundary the loudest mark on the desktop and left every other window looking
  switched off. Focus is the title bar's to carry (its text sits at
  `on_surface` while active and `on_surface_muted` while not), joined under
  heavy contrast by a doubled inner rim line so the distinction is a
  difference in shape too. `Compositor::set_window_title` repaints the title
  bar with the (untrusted, sanitised) `WindowTitle` the channel already
  carries. An activation change repaints the four furniture bands (the rim
  contrast is a band-wide change under heavy contrast); a title edit repaints
  the title band alone. Neither recomposites the client.

- **Furniture hit map.** `Compositor::frame_hit` classifies a screen point
  against a decorated window's `WindowFrame::hit`, returning a typed
  `FurniturePart` (title bar, a command control, a resize edge, the inert
  rim, or the client). The `InputRouter` consults it *before* the client and
  before the root-viewport scrollbar hit map, so a press on the frame is never
  reported to the app as `Activated` and an app look-alike inside the client
  can never impersonate a real frame control (`plans/GUI-CONTROLS-DESIGN.md`
  §1, §11.17–§11.18). A wheel over a window with scroll bars asks its owner
  to scroll `WHEEL_STEP` logical pixels a detent, carrying what is short of a
  whole pixel into the next turn; one over the client area of a window that
  scrolls its own content is forwarded to it unconverted, in scroll units, as
  `AppScroll` with the client-local place and the modifiers held, and one
  over a window's frame reaches no application. A vertical-only turn made
  with Shift held arrives sideways, so a mouse with no tilt wheel scrolls
  horizontally the one way it can. A pinch that begins over a window's client
  area is that window's until it ends, as a drag is: every step reaches it as
  `AppPinch` with the place clamped into the client, a second surface's pinch
  beginning meanwhile joins it rather than taking it, and a pinch that begins
  over a frame, the desktop or nothing reaches no application. A
  non-resizable window classifies its border as inert
  `Frame`, never a resize edge, so a fixed-size window cannot be dragged
  larger and every pixel of its client reaches it. The client-press position
  the app receives is reported relative to the inset **client** rectangle, so
  decorating a window never shifts its content coordinates.
- **The resize band is invisible, and it straddles the window edge.** Because
  the drawn band is only the thin rim, a resizable window's resize zones are a
  hit region with no pixels of their own — the invisible resize border macOS,
  GNOME, and Windows use. `GrabReach` resolves the theme's `resize_edge_grab`
  for all four edges and the wider `resize_corner_grab` for all four corners,
  whose square would otherwise narrow to the edge width at its very tip and be
  the hardest thing on the frame to hit. The corner wins over the two edges
  that form it and is clamped never to fall below the edge band. A dragged top
  edge rises no higher than the screen's top, so the title bar it carries stays
  where the pointer can reach it, and the bottom edge holds still.
  - **Centred, not inward-only.** Each band is that thickness measured *across*
    the outer edge: `GrabReach::outward` is half of it (rounding down) and
    `GrabReach::inward` the rest, so the odd pixel goes inward and a one-pixel
    band sits exactly on the window's own outermost pixel. The band stays as
    easy to hit while costing the client half what an inward-only reach would,
    which is what leaves a scrollbar hard against the window edge usable
    instead of mostly swallowed.
  - **A press on the inner half is `ResizeEdge`, not `Client`:** the app still
    draws those pixels but does not receive presses on them, the accepted trade
    for a border that costs no visible space. Since the router consults the
    frame first, that inner strip also wins over a window's root-viewport
    scrollbar furniture. Drawing stays strictly separated even so — the frame
    paints no furniture mark inside the client.
  - **The outer half is resolved against the stack it is in.**
    `WindowFrame::hit` classifies a point outside `bounds` too, but *which*
    window owns such a point is the window manager's call, and
    `Compositor::pointer_target` makes it in **one** pass from the topmost
    window down: each window in turn is asked both "do your pixels cover
    this?" and "does your band reach it?", and the first to claim wins
    (`PointerTarget::Window` / `PointerTarget::ResizeBand`). Stacking order
    therefore decides between the two — a front window's band beats a window
    *behind* it, and no window's band can take a press from pixels drawn in
    front of it. Asking the two questions in separate passes gets the first
    half wrong: it left a window's edge dead wherever its outward half
    overlapped another window, which is what made resizing look broken on
    every window after the first. Only the primary press and the cursor
    consult it; a secondary press, a wheel, and pointer-move still belong to
    the desktop there, so the backdrop menu stays reachable everywhere it was.
  - **The title bar keeps its whole band** — it is resolved first, and the side
    bands are explicitly bounded to start at its foot on *both* sides of the
    edge, so the outward half never claims a column beside a band it does not
    reach on the inside. The top bands straddle the top edge like the others,
    so inside the window they reach only the rim above the bar, and a window
    command seated in a corner of the bar is never a resize corner.
  - **The gesture is armed against the frame's grab region, not the window.**
    `WindowFrame::grab_region` (via `Compositor::window_grab_region`) is the
    outer rectangle grown by the widest band's outward reach on all four
    sides, and it is what the shared `ResizeGrabber` is handed
    as its hit region. Handing it the window rectangle instead refused
    precisely the outward half the hit map had just accepted: the grab
    latched, the pointer kept its double arrow, and no motion moved an edge —
    an affordance that advertised itself and then did nothing, on half the
    area of every band. `hit` remains the gate that decides *which* edge a
    point grabs; the region only has to contain every point it accepts.
  - What makes the invisible border discoverable is the **pointer**: the same
    hit map drives cursor selection, so crossing into the band — inside or
    outside the window — swaps the arrow for the double arrow of the axis that
    edge moves along, and a grab keeps that shape for the whole gesture (see
    [Pointer cursors](./cursors.md)).
- **A secondary title-bar drag moves the window without restacking it.** A
  right-press on the title-bar drag region begins the *same* move-grab a
  primary press does — one clamp, one motion path, one `Moved` response — but
  skips the raise, so the window can be repositioned while it stays where it is
  in the stack. Every other secondary press still raises and focuses. A
  move-grab records the button that began it, so only that button's release
  ends it and a stray click of the other one mid-drag is consumed rather than
  dropping the window.
- **The seat's held modifiers live here.** A modifier key, a lock or a key the
  layout names no value for types nothing and is no `NamedKey`; its record
  decodes to `InputEvent::ModifiersChanged`, and the router keeps the current
  set from it (`InputRouter::modifiers`). The session stamps it onto every
  `WindowEvent::Pointer` it delivers, which is what lets an app qualify a click
  by a modifier (a shift-click) without shadowing state it could never see.
- **A window can be told the keys that type nothing.** A window whose
  `KeyboardMode` asks for them (`Compositor::set_window_keyboard`, from the
  application's `SetKeyboardMode`) is handed a key that typed nothing as well,
  as `InputResponse::UntypedKey { window }`, while it holds the keyboard and
  its own content rather than its frame's controls takes the keys. The keys
  that type reach it as for any window, repeated while held unless it reads
  the keyboard raw (`InputRouter::raw_key_window`).
- **A press on a client holds every button of its gesture.** The client grab a
  primary or a secondary press on content takes holds the set of buttons down
  in it: another button pressed meanwhile joins it
  (`InputResponse::ClientPointerPressed`), wherever the pointer is, and each
  release comes back to the window (`ClientPointerReleased`, naming its
  button); the grab ends with the last. A press of a button the grab already
  holds — one whose release never came — starts afresh.
- **The pointer can be locked to a window.** `InputRouter::lock_pointer`
  grants a lock only to the window holding the keyboard, while the pointer is
  over its content and no gesture holds the pointer. While it holds, every
  pointer event is that window's: motion is the device's own displacement
  (`InputEvent::PointerMotion` → `LockedMotion`), a button is delivered at the
  place the pointer was locked at (`LockedButton`), a wheel turn and a pinch as
  the window's own (`AppScroll`, `AppPinch`), and the pointer moves nowhere.
  The lock ends with `unlock_pointer`, or by itself when the keyboard leaves
  the window or the window goes (`take_lock_ended`).
- **Pointer and keyboard routing.** A title-bar press begins the cooperative
  move-grab; a command-control press captures the frame, feeds the click to
  `TitleBar::on_pointer`, and emits `WindowControl { window, control }` on the
  completed release; a resize-edge press (resizable windows only) drives the
  shared `ResizeGrabber`. When the frame furniture holds the keyboard, arrows
  move focus between the controls and Space/Enter activate one
  (`Compositor::frame_key` → `TitleBar::on_key`); a client press returns the
  keyboard to the app, and the next window to hold it has it in its content.
  The furniture controls report their own repainted
  rectangles into the sink the compositor hands them, so a hover, a press, and
  a keyboard focus move each cost only the control that changed — a focus move
  reports the control the ring left and the one it reached, never the strip
  between them. The router itself carries no damage: repainting belongs to the
  compositor, which owns the sink at the point the frame is mutated.
- **Typed lifecycle (no new syscall).** Each command control maps to a window
  lifecycle action in one shared place
  (`tairix_desktop_session::window_control_event`), so the live serve loop and
  the tests drive the same rule: **Close** returns
  `WindowEvent::CloseRequested` (the app tears down cooperatively — the window
  manager never destroys a window behind the app's back); a **secondary**
  press on Close is a distinct gesture, `WindowEvent::AlternateCloseRequested`
  (`window_control_alternate_event`), which closes nothing itself — the file
  manager reads it as "go up a folder", a document window closes and shows its
  file in the file manager, an app with no such notion ignores it, and a
  session-owned window with no channel drops it. A press on Close, either
  button, is the user working in that window, as a press inside it is; **Minimize** hides
  the window and the transients it owns, marks its taskbar entry minimised, drops
  focus, and returns `WindowEvent::Minimized`, and each of them is told as it is
  shown again ([the session](./session.md)); **PutToBack** restacks to the bottom of the
  z-order with no app-ward event; **SizeToggle** maximizes to the session work
  area (the screen minus the band the taskbar holds, which runs from that
  screen edge to the bar's inner side and so includes the wallpaper margin the
  bar floats above) or restores, returning `WindowEvent::Resized`
  with the new client size (nothing for a non-resizable window). These ride the
  existing window path, owner-validated by the engine; there is no ambient
  authority and no privileged force-quit button (`AGENTS.md` §4, §5.4).

## The three size states

A window is `Restored`, `Maximized`, or `Fullscreen`
(`tairix_abi::window_ipc::WindowSizeState`). The three are mutually
exclusive, so they travel as one value rather than as a flag beside a
state that could contradict it.

The **size-toggle control is a two-way toggle and never reaches
fullscreen**: only the owning application asks, with
`WindowRequest::SetSizeState`, and only a decorated, resizable window may
take a state at all. The window manager decides and reports what it
actually applied as a `WindowEvent::Resized` carrying the state alongside
the new client extent — one event, because the two are one fact about the
window's geometry and two events could disagree. A run of them still folds
to the newest, exactly as a drag's extents do.

* **Maximized** fills the session work area and honours the app's
  declared content ceiling.
* **Fullscreen** takes the whole scan-out and does **not** honour that
  ceiling: the app asked for this state by name rather than for "as large
  as useful", and a surface short of the scan-out would leave the desktop
  showing around it and could not be promoted. The window is
  raised, so nothing — the taskbar included — is over it.

A fullscreen window's **decoration is withdrawn, not removed**. It keeps
its `WindowFrame` value, so the title, identity and activation are exact
when it comes back, but `Window::is_decorated` reports false and
everything follows from that one predicate: no band is reserved (the
client *is* the window), no rim, no plate, no silhouette — a rounded
corner at the scan-out's own corner would notch the display onto the
desktop behind it — and `Window::frame` yields nothing, so there is no
title bar to hit-test, no resize edge to grab and no identity slot to
fill. An invisible title bar can never still be pressed. What outlives
the furniture is the *declaration*: `window_declared_resizable` still
answers, so an app may restate its resize range while fullscreen and be
held to it when it returns.

Leaving fullscreen goes to the state asked for, and the pre-maximize
geometry survives the round trip: a window that maximized, went
fullscreen, and came back maximized still restores to where it began.

## Moving a top-level window

An application never learns where its windows are, but for one hosting a
foreign desktop, whose programs lay their windows out on one screen of their
own: the work area. `WindowRequest::PlaceWindow { window_id, x, y }` opens such
a window with its client's top left corner there, in physical pixels from the
work area's. It is taken before the window is first shown (`Busy` after), for a
top-level window alone (`NotSupported` for a transient), from a bundle whose
signed manifest declares it hosts a foreign desktop; anyone else is refused
`PermissionDenied` and recorded (`PLACEMENT_REFUSED`, event 20058).

`WindowRequest::MoveWindow { window_id, dx, dy }` then moves it a distance, and
is refused `PermissionDenied` for a window its owner never placed. A window the
user is carrying, or while the seat is held, is refused `SeatBusy`; a maximized
or fullscreen one `Busy`.

Placed or moved, a window is kept as reachable as one the user drags
(`tairix_wm::reachable_origin`): its title bar on screen, with enough of it to
take hold of. What of its owner's asking that leaves undone is told as a move,
so the owner knows where the window is, and an owner's move and the user's may
be made at once and add up either way round.

Every move the user or the window manager makes is told the window's owner as
`WindowEvent::Moved { window_id, dx, dy, held }`. The session keeps where each
top-level window's client area stood when its owner last moved it or was told
of a move, and compares it before each delivery of owed events
(`SessionWindows::owe_moves`), so a drag, a window kept on a work area that
shrank, a refit and a restoration all reach the owner the same way, and its
own move only as far as it fell short. `held` says the user has hold of the
window yet, moving or resizing it; once they let go of one told so, or of one
whose owner's move they were refused for, it is told a last time, however far
it went. A layer surface is placed by depth, so neither its moves nor its place
among its owner's windows are told. The hold-back adds a window's moves into
the one it holds wherever that stands, `held` as last told, and never sheds it.
A refused move names its distance (`PostedRequest::Move(dx, dy)`), so an owner
keeping its own record of where a window stands can take the distance back.

## Restacking among one's own windows

`WindowRequest::RestackWindow { window_id, anchor, place }` puts one of the
caller's top-level windows directly behind or in front of another of its own
(`StackPlace::Behind`, `StackPlace::InFront`, the latter over the anchor's
transients too). Bringing a window over another application's is the
desktop's decision, never the application's: a restack that would lift it
over a visible window of any other owner, or one the session draws, is
refused `PermissionDenied` and logged (`RESTACK_REFUSED`, event 20049), so
an application may lower a window under another's but never raise one over
it. A transient stands with its parent and is refused `NotSupported`, an
anchor the caller does not own `NotFound`, and a restack while the seat is
held, a drag is carried or either window is held `SeatBusy`. The compositor
answers what a restack would cross (`Compositor::lifted_over`) before it is
made (`Compositor::stack_against`).

Where each of an owner's top-level windows stands among its own is told it as
`WindowEvent::Restacked { window_id, depth, moved }`: how many of its own
top-level windows stand in front of it, and whether it was itself put
somewhere — by the user, the window manager or its owner — rather than its
other windows moving around it. Every change is told, its owner's own
restacks too, so the latest report of each window is where it stands, and
another application's windows are never counted. The compositor's stack
generation moves on whenever a window joins or leaves the stack or its order
changes, and each family carries the generation it was last put somewhere at,
so the session walks the stack only when it changed
(`SessionWindows::owe_restacks`) and tells which windows moved. The hold-back
keeps one report per window, the newest depth, still saying it moved if any
report did, and never sheds it.

## What a window's frame offers

`WindowRequest::SetFurniture { window_id, furniture }` says what of its
frame a top-level window's application supports (`WindowFurniture`), all of
it until it says otherwise. A command it does not support — Close or
Minimize — is not in its title band, and neither is the size toggle of a
window that cannot be resized (`WindowFurnitureState::supports`): those left
close up into their corners and the title takes the room. Put-to-back is in
every window's band. A window declared without a title band has a frame of
its rim and inset alone on every side (`WindowFrame::set_titled`): nothing
to drag it by and no commands to press. A restored window's client keeps its
size as its frame changes around it, and a maximized one keeps the place it
fills, its client resized and told with `Resized`; the declaration is held
through fullscreen and applies again on its return.

## Root-viewport scroll bars

A decorated top-level window may declare scroll bars over its client area:
`WindowRequest::SetScrollBars { window_id, bars }`, each axis's content
extent, offset and line step in physical pixels, where they stand
(`ScrollBarPlace::Beside` or `Over`), and whether a held step repeats. The
window manager draws and works them with the shared `ScrollBar` control
(`RootViewport`); nothing scrolls by itself. Each scroll the user asks for —
a line or a page from an end control or the track, an offset from a drag or
the wheel — is told the owner as `WindowEvent::ScrollRequested`, and the
bars follow only when the owner restates them. Declaring neither axis takes
them away; a framed attached window declares them as a top-level window does,
and an undecorated window is refused `NotSupported`, as are every other
transient and a layer surface.

- **Beside** the client the frame grows by the bars' breadth on the barred
  edges, so a restored window's client keeps its size and covers nothing;
  a maximized window keeps the place it fills instead, its client narrowed
  and told with `Resized`. **Over** the client the bars cover its trailing
  and bottom edges and the frame is unchanged. The place never changes under
  a press; a restatement waits for its end.
- **Drawn** once into a surface per bar and the junction, again only when a
  bar's look or the window's size changes, and laid over the window's row as
  its top layer (`WindowRow`'s bars), so an opaque run of the client stops
  where a bar begins. The junction of two bars is a `ResizeGrabber` that
  resizes a resizable window from its corner, and an inert `ScrollCorner` on
  any other. The frame's invisible resize zone takes a bar's outermost
  pixels, as it takes the client's.
- **Held** end controls and wells step again on the control's own cadence:
  `Compositor::scroll_bar_deadline` is the one deadline the session folds
  into its wait, and `scroll_bar_repeat` steps it. A window that declares
  `repeats: false` steps once a press.
- **Owed** like any input: a window an alert or an owner-modal dialog holds
  is told no scroll, and the hold-back keeps the newest scroll to an offset
  of a run on an axis and sheds steps first on overflow.

## Releasable window content

A window's frames are its app's memory, and the desktop's mapping of them holds
them as firmly as the app's own: on a full-screen window they are the largest
single thing either has. A minimised window that nobody can see would otherwise
pin megabytes indefinitely, so content is **releasable**: under memory pressure
the compositor lets a hidden window's frame go and asks the owning app to
present again when the window is next shown.

This is deliberately **not** a keyed cache like the furniture, cursor,
and icon caches. Evicting a visible window's pixels is a *visual defect*,
not a slowdown, so eviction cannot be driven by recency — it has to be
driven by what the user can currently see. Content is therefore a
pressure-driven release **policy** over the same shared `PressureGauge`
and the same `tairix_reclaim::shrink_target` ordering the caches use: one
memory model, two mechanisms suited to two different kinds of memory.

- **Both sides let go, or nothing is freed.** The pages behind a window's
  region go only when the app and the session have both unmapped it, so a
  release the session keeps to itself frees nothing. It therefore unmaps its
  side (`WindowServer::release_frames`) and tells the client
  (`WindowEvent::ContentReleased`), which releases its own and re-attaches
  a fresh region on the present that follows the next redraw request
  (`WindowPane::present_list`), presenting nothing before it. A present
  against a released window is refused `NotAttached` rather than reading a
  mapping neither side has.
- **A region outlives the request that hands it over.** The kernel tears a
  region down once its creator lets it go, and a grant the session has not
  yet mapped then maps nothing, so the request naming it is refused. The
  client therefore makes no new region for a window while its create or a
  resize is unanswered (`WindowClient::region_in_flight`): the change waits
  (`Fitted::Deferred`), and the window's size, or else its paint, is
  delivered again once that request is answered.
- **A covered window is not released.** A screensaver, the lock or a dark
  display leaves every window visible to the compositor, so no release takes
  its pixels; the session tells its client instead (`WindowEvent::Shown`, in
  [the session](./session.md)), and uncovering shows the pixels it kept at once.
- **A window nobody can see is not asked to present.** Asking one would have
  its client establish the buffer the release just freed, for pixels nobody can
  see: the release would free nothing and cost a repaint per hidden window,
  under pressure. The request is made by `set_visible` when the window is next
  shown.
- **What survives a release.** Only the pixels go. The window keeps its
  client size (`Window::client_size`, retained independently of the
  buffer), origin, z-order, visibility, furniture, cursor, viewport, and
  size state, so a released window still hit-tests, still draws its title
  bar and borders, still takes focus, and still resizes. Its client area
  composites as its own plate (see [The client plate](#the-client-plate)),
  and everything else on screen is unchanged.
- **Releasing wipes.** The buffer holds user data, so
  `Window::release_content` overwrites every pixel before dropping the
  allocation rather than trusting the allocator to have cleared it.
- **The redraw handshake.** A present carries only *damage rectangles*,
  so a re-established surface starts transparent — the plate showing
  through it on a decorated window — and is correct only once a
  full-window present arrives. Showing a window with no content therefore
  queues a `WindowEvent::RedrawRequested` for it, drained by the embedder
  through `Compositor::pending_redraws`. The compositor never reaches for
  the window protocol itself — the wm crate has no dependency on the
  window-server side. `lib/window` answers the event on the
  app's behalf by re-presenting its last frame with full-window damage,
  so an app that does nothing still gets its pixels back; an app that
  ignores the event simply leaves an empty plate inside its frame while
  the desktop keeps running.
- **Two triggers, one decision.** The ladder reads the band *and* each
  window's visibility, so it runs when either moves: on the band's wake
  (`Compositor::release_content_under_pressure`) and on the hide
  (`Compositor::set_visible`, which applies the same per-window decision to
  the window it just hid). The band's wake alone is not enough, because it is
  edge-triggered: a user minimising a window on a machine whose pressure has
  already settled produces no edge, so the largest block the desktop could
  give back would be released only if the band happened to move again. A
  minimise-then-restore inside one wake withdraws its own undrained notice
  instead, since neither side has let go yet and telling the client would cost
  an unmap and a re-attach that change nothing.
- **The session records the release.** Handing a window's frames back emits
  `CONTENT_RELEASED` naming the window and the bytes
  ([session](session.md#and-its-own-release-witness)); every other reclaim
  decision on the machine is logged, and this is the largest of them.
- **The pressure ladder** (the per-window decision both triggers share):
  - **Normal** — nothing is released. There is no reason to make an app
    repaint while memory is plentiful.
  - **Mild and deeper** — every **hidden or minimised** window's content
    goes, whether it was already hidden when the band moved or is hidden
    afterwards. Nobody is looking at it, so the release is invisible and the
    win is the whole surface.
  - A **visible** window is never released at any band. The screen is
    composited from its pixels, so its app would have to present at once,
    and the present establishes the same buffer again: the memory comes
    straight back and the repaint is spent for nothing.
- **Only windows an app presents.** A window the session paints itself —
  the taskbar, the lock screen, the file picker, a confirmation prompt —
  has no client to answer a redraw request, so releasing it would blank
  it permanently. `Compositor::set_app_presented` declares a window
  app-presented and the release policy skips every window that has not;
  the default is `false`, so a window is spared unless the embedder
  explicitly says an app owns its pixels.

## Decorated windows in the live session

The desktop session (`userland/gui/session`) turns decorations on for every
**served application window**. When a window opens over the channel,
`ShellWindowHost::window_opened` opens the bare window through the shell and
then calls `DesktopShell::decorate_window`, which attaches a `WindowFrame`
(always movable by its title bar) and labels its title bar with the channel's
`WindowTitle`.

The title bar also carries the **owning application's identity icon**, leading
the group that is left-justified in the span the two command clusters leave
between them, with the title text after it. The icon is inert: it drags the
window like the rest of the band and is never a control. A window with no
identity reserves no slot and its title takes that leading edge on its own.

- **Attested, never claimed.** `WindowServer` hands
  `WindowHost::window_opened` the caller's kernel-attested `ProcId`, which
  `ShellWindowHost` records against the compositor window it just opened.
  The session's `resolve_window_identities` then drains those records — the
  step immediately after the serve pass, because the attested-caller table
  is borrowed while a request is served — takes the application the kernel
  attests each process runs, finds the one installed bundle whose manifest
  declares it (`BundleIndex::path_of`), and resolves that bundle's own icon
  through the session's single `ArtworkCache` and sandboxed rasteriser. No string
  an app supplies can choose the icon, and one app's process cannot yield another
  app's artwork. A window opened before the walk of the installed bundles has
  ended, or whose icon is still being decoded, is asked about again when that lands.
- **The same bundle dresses both surfaces.** The icon bar's slot takes its
  picture from the same index and the same cache (`AppBarService::slots`), so a
  running application is recognised on the bar by its own icon and the two
  surfaces can never name different applications. The icon is rasterised per
  slot, because the slots differ only in pixel side.
- **Total resolution, and a window always opens.** An unidentified caller (a
  shell-spawned app, a child process) gets no icon at all rather than a
  fabricated badge. An identified bundle whose artwork is missing, refused,
  or undecodable gets `IconKind::AppBundle` with no artwork — the built-in
  glyph — so a slot is never blank. Every failure is a missing icon, never a
  failed window open.
- **Rasterised once, at the size drawn.** `Compositor::window_title_icon_side`
  reports the slot side for that window's laid-out title band at the active
  scale, and `Compositor::set_window_identity` takes the identity plus the
  artwork already rasterised at it, dirtying only the title band and dropping
  only that window's chrome-cache entry; `Taskbar::app_icon_side` reports the
  bar's own slot side the same way. A second window of the same application
  costs a cache lookup for each: the shared `ArtworkCache` serves both without
  re-reading or re-decoding the asset.
- **Greyed while the window is not focused.** The icon is drawn desaturated by
  activation — nearly all of its colour on the active frame, none of it on an
  inactive one — so an unfocused window's icon reads as quiet as its muted
  title. The reduction happens as the artwork lands
  (`Surface::blit_desaturated`, the one saturation definition in `lib/raster`),
  so the session still caches one full-colour icon per (bundle, pixel side) and
  an activation change re-draws it rather than re-rasterising it.

The title text elides with the shared `ELLIPSIS` mark rather than being cut,
because a title may be a path. The group keeps that leading edge at every
width, so the icon and the start of the title stay put as the window narrows
and only the tail is marked.

An app retitles its own window over the channel with
`WindowRequest::SetTitle`, which the server admits only from the window's
owner; `ShellWindowHost::window_retitled` moves the title bar and the taskbar
entry label from that one call, so the two cannot diverge.

Files, the terminal, and any future windowed app are decorated
this way with **no per-app decoration code** — the one place a served window is
dressed is the window manager.

Whether the frame is **resizable** is the opening app's own choice, carried on
its window `Create` as the `WindowSizing` it asks for (`WindowRequest::Create {
sizing, .. }` → `WindowClient::create`'s `sizing` argument →
`WindowHost::window_opened`). `WindowSizing::Resizable` gets a live
maximize/restore size toggle and the invisible resize edges above; the app
re-lays-out to each new client size the window manager reports
(`WindowEvent::Resized`), re-mapping its frame region with
`WindowRequest::Resize` so the resize keeps the window identity. A fixed-size
app asks for `WindowSizing::Fixed` — every client pixel reaches it and its title
bar has no size toggle — so an app that renders at one size is never handed a
size it did not ask to handle. The two travel as one value, so "fixed" cannot
arrive carrying a minimum it would never be measured against. The picture and
document **viewer** (`userland/apps/view`) is a resizable app: it refits the
page to the new client size, keeps the zoom and placement the user set across
the resize, and fails closed (keeping the current surface and geometry) if a new
frame region cannot be allocated or the session refuses the re-map. Files and
the terminal open resizable too.

`DesktopShell::follow_focus` brings every window's look in step with the window
manager's focus on every focus change — a click-to-activate press, a taskbar
activation, an open, a close, a minimize: the focused window's frame is active
(a palette's too, while its family is in front), every other frame inactive,
and the focused family lifted while every other window's shadow rests. A
window opened without the focus is inactive from its first frame. The session's
own **trusted file picker** — session chrome dismissed by its own keys, not an
app the window manager dresses — opens undecorated and never gains an inert
title bar, while still correctly deactivating whatever app window it drew focus
away from.

## App-owned popup surfaces

A context menu or a settings sheet drawn *inside* its app's own window is
clipped the moment the user shrinks that window. The fix is a **popup
surface**: an undecorated, app-positioned window stacked directly above its
parent, which any app can open for any transient overlay
(`plans/APPWIN.md` AW6).

- **One new request.** `WindowRequest::CreatePopup { parent_window_id,
  shm_handle, event_endpoint, frame_count, width_px, height_px,
  stride_bytes, format, offset_x, offset_y }`, reached from
  `WindowClient::create_popup` with one `tairix_window::PopupSpec`. It
  carries no title (a popup is not a taskbar entry) and no `resizable`
  flag (the app sizes it, the user does not drag it). A popup's semantics
  differ from a top-level window's, so it is its own variant rather than
  extra `Create` fields.
- **The offset is parent-relative, and the session clamps it.** An app is
  never told its own window's screen position, so it asks in physical
  pixels from its **parent's client origin**; the session resolves the
  parent's current origin, adds the offset, and clamps the whole popup onto
  the screen with the one shared `tairix_geometry::Rect::clamped_onto`
  rule the taskbar's menus already use (`AGENTS.md` §2.2). A negative or
  over-large offset is therefore a legitimate request — an overlay bigger
  than its owner's window (the file manager's *Open With* chooser over a
  narrow window) still opens whole and on screen.
- **Owner-validated, and on the same budget.** The engine refuses a kernel
  caller, requires that `parent_window_id` is a live window the
  **kernel-attested** caller owns (a foreign or unknown parent answers
  `NotFound` — no existence oracle), and validates the geometry exactly as
  a `Create` does. A popup's frames are charged against the same
  per-client budget as a top-level window's
  (`tairix_window::client_frame_budget_bytes`), so "popup" cannot be used to
  pin more shared memory than `Create` may (`AGENTS.md` §5.4).
- **Undecorated by construction, not by a flag.**
  `ShellWindowHost::popup_opened` opens it through
  `DesktopShell::open_popup_window`, which adds the window to the
  compositor as its parent's transient but never calls `decorate_window`
  and never opens a taskbar entry — the same path the session's own trusted
  file picker already takes. No protocol "undecorated" bit exists to be
  forged.
- **Stacked directly above its parent, by the restack itself.** A popup is
  its parent's **transient**: `Compositor::add_transient_window` records
  the link and inserts the popup directly above its owner (and any
  transient already there), and every restack from then on moves the family
  as a unit, owner immediately below — `raise` and `lower` alike, whichever
  member is named. So nothing raised anywhere can land between a parent and
  its popup, and no caller re-asserts the arrangement per frame. That
  matters for more than tidiness: a re-assert *drops* the parent's retained
  frosted backdrop, and re-deriving an arrangement that already held cost a
  frosted, translucent terminal a full-window blur on every pointer sample
  its open menu saw. A family already at the end it is being moved to is
  left completely alone — no restack, no damage, not even an allocation.
  Raising an unrelated window puts it in front of *both*, as a desktop
  should: a window with a menu open is not pinned above its neighbours (nor
  above the taskbar) for as long as the menu lives.
- **A restack marks only where the family and the windows it crossed
  overlap.** Reordering two windows that do not overlap changes no pixel —
  nothing is drawn differently and no frost sees a different backdrop — so
  the move damages nothing. This is what makes opening a menu cheap in the
  arrangement that actually ships: the taskbar is a window above every
  application window, so an app is essentially never frontmost, and the
  raise that brings a family up crosses the bar. Marking the family's whole
  footprint instead threw away the owner's frosted backdrop every time,
  costing a 1000×700 translucent, blurred terminal a full-window blur
  (`blur_px 700000`) to open a 220×180 menu on it; it now costs the menu
  (`damaged_px 39600`, `blur_px 0`).
- **Parent death takes the popup with it.** Closing the parent — over the
  channel, from the frame's close control, or by the owning client dying
  (`client_exited`) — tears down every popup keyed to it; a `Close` naming
  the popup's own id tears down only the popup. The session drops the
  parent→popup link on either path, and `Compositor::remove` clears the
  transient link of anything the removed window owned, so no stale link can
  outlive a window on either side.
- **Presenting is unchanged.** `Present`, `SetBackdropBlur`, and `Close`
  act on a popup's id exactly as on a top-level id, and the popup's own
  events (pointer, key) arrive under its own window id with
  **popup-local** coordinates, so an app hit-tests its overlay against the
  popup's own viewport. One event mailbox serves both windows; the app
  demultiplexes on `WindowEvent::window_id`.

The file manager's *Open With* chooser is a popup. A window menu is not: a
menu is the desktop's one chain, opened through `OpenMenu` rather than drawn
by the application ([Menus](menus.md)), and a settings window is a dialog
(the terminal's, `plans/GUI-TERMINAL.md` §9).

- **One level only.** A transient hangs from a top-level window of the
  caller's own: a popup or a tool window named as a parent, or a layer
  surface, is refused `NotSupported`, because the stacking that keeps a family
  together is one level deep.
- **A family hides and shows with its owner.** Hiding a window — minimising
  it, or any other path through `Compositor::set_visible` — hides those of
  its transients that were showing, and showing it again shows exactly those
  (`Window::hidden_with_owner`); one opened on a hidden owner waits with it.

## Tool windows

A floating palette — a pane torn out of a document window — is a **tool
window**: the decorated sibling of a popup (`plans/APPWIN.md` AW7).

- **Its own request.** `WindowRequest::CreateTool { parent_window_id,
  shm_handle, event_endpoint, frame_count, width_px, height_px, stride_bytes,
  format, offset_x, offset_y, carry, title, sizing }`, reached from
  `WindowClient::create_tool` with a `tairix_window::ToolSpec` — a
  `TransientSpec` plus the offset, the carry, the title and the sizing. It is
  validated, owned and budgeted exactly as a popup is, its sizing decoded and
  refused as a window's is, and its offset places its *client* from the
  parent's client origin.
- **Framed by the window manager.** `ShellWindowHost::tool_opened` opens it
  through `DesktopShell::open_tool_window` as a *floating* transient
  (`Compositor::add_floating_window`) wearing `WindowFrame::tool` — the
  window's rim, plate and hit map around a mini band on
  `tool_title_bar_height`, its title in the caption face, Close alone — kept
  wholly on screen, off the taskbar and the window picker.
  `SetTitle` retitles its band.
- **Resized only by its edges, and only where it asks.** A `sizing` with a
  range gives the frame the window's resize edges; the session bounds a drag
  to that range (`Compositor::set_window_client_size_range`) and tells the
  owner each size it settles at as `WindowEvent::Resized` on the tool window's
  own id. None is maximized (`WindowFrame::maximizes`): a double-click on its
  band or a fullscreen request leaves it as it is. `SetSizing` restates its
  range and pulls it inside at once; one changing its kind is refused
  (`NotSupported`).
- **The keyboard only when pressed.** It opens without focus, and
  `Compositor::family_front` passes floating transients over, so raising its
  owner — from the bar or the window picker — gives the keyboard to the
  owner, not to a palette above it. A press on one raises it above its
  floating siblings and focuses it like any press.
- **Carried open.** `carry` is a place along the band, from the client's left
  edge. When the parent still holds the seat's primary press
  (`SessionInputRouter::pressed_in`), `DesktopShell::carry_tool_window`
  hands that press to `InputRouter::carry`: the parent's client grab ends with
  no release reaching it, the tool window is placed with that place of its
  band, halfway down, under the pointer, and the press goes on as the window
  manager's move of it. With no such press the offset places it; a carry
  never moves a window the user is not holding.
- **Its moves are reported to its owner, relative to the owner.** Each
  `Moved` sample and the `MoveEnded` of a tool window becomes
  `WindowEvent::ToolMoved { window_id, over, ended }`
  (`windows::tool_move_event`): `ToolOver::Parent { x, y }` while the pointer
  is over the parent's client area with nothing but the palette itself above
  it there (`Compositor::window_at_except`), `ToolOver::Elsewhere` otherwise —
  nothing about the screen. The hold-back folds a run of samples to the
  newest and sheds them as input; a move's end withdraws the window's earlier
  move reports and is never shed.

## Hosted slots

An application hosting a foreign desktop presents a slot on the icon bar for
each application it hosts, beside its own (`plans/RISCOS-EMULATOR.md` RO36).

- **`WindowRequest::SetHostedSlot(HostedSlot)`**, from
  `WindowClient::set_hosted_slot`, presents or replaces one: the host's own
  nonzero number for it, the endpoint its presses reach, the guest's label,
  its place among the host's slots, a revision, and its picture — at most
  `HOSTED_SLOT_PICTURE_MAX_SIDE` pixels each way, in a region granted for that
  declaration alone. It is admitted as `CreateAttached` is, against the
  application the kernel attests for the call
  (`WindowHost::foreign_desktop_admitted`, a refusal logged as
  `HOSTED_SLOT_REFUSED`, event 20051); the engine then copies each of the
  picture's rows out of the region once, never more than the picture's own
  size whatever the stride, lets the region go, and hands the copy to
  `WindowHost::hosted_slot_declared`, where the session decodes it through the
  one window-frame decode, premultiplied. A host presents at most
  `HOSTED_SLOTS_MAX`, and the bar shows at most `MAX_BAR_APPS` in all.
- **`RemoveHostedSlot { slot_id }`** withdraws one; a host's going withdraws
  every one it presented.
- **`SetWindowSlot { window_id, slot_id }`** shows one of the caller's own
  windows under one of its hosted slots, or under its own for zero, refusing a
  window or a slot it does not own.
- **`WindowEvent::HostedSlotPressed { slot_id, press, revision }`** carries a
  press on the slot to its host, which says what it means
  (`WindowServer::deliver_slot_press`).

## Carried drags

A drag a hosted desktop's application begins is shown by the desktop, so it
crosses every window (`plans/RISCOS-EMULATOR.md` RO37.1).

- **`WindowRequest::CarryHostedDrag(HostedDrag)`**, from
  `WindowClient::carry_hosted_drag`, takes one up from the press still held in
  the caller's own window it names: its box, which of the box's corners follow
  the pointer, where the pointer is taken to stay, and what is shown — nothing,
  the band the desktop marks out its own selections with, or a picture of at
  most `HOSTED_DRAG_PICTURE_MAX_SIDE` pixels each way, copied out of its region
  and decoded as a hosted slot's is. It is admitted as `SetHostedSlot` is, a
  refusal logged as `HOSTED_DRAG_REFUSED` (event 20059), and refused
  `PermissionDenied` where no press is held in that window. Asked again, it
  replaces the one carried.
- **Above every window, and no longer than the press.** What it shows follows
  the pointer in overlays that take no press (`drag::guest::GuestDrag`). The
  press let go, or taken by the desktop, ends it, as `DropHostedDrag
  { window_id }` does.
- **`WindowEvent::HostedDrag { window_id, at, over, action, modifiers }`** is
  told in place of the press's `Pointer` while it lasts: where the pointer is
  though it is past the window's edges, and which of the host's *own* windows
  or slots is under it. What of another application's is there is never told.

## Attached windows

A window kept at an offset from another — a pane of a hosted desktop, such as
a RISC OS window's toolbar — or from the desktop itself is an **attached
window**.

- **Its own request, and only for a hosted desktop.**
  `WindowRequest::CreateAttached { window_id, on, shm_handle,
  event_endpoint, frame_count, width_px, height_px, stride_bytes, format,
  offset_x, offset_y, framed }`, reached from `WindowClient::create_attached`
  with a `tairix_window::AttachedSpec`. Before anything is recorded the engine
  asks `WindowHost::foreign_desktop_admitted` with the application the kernel
  attests for the call; the session admits only one whose installed, signed
  manifest declares it hosts a foreign desktop (`APPINFO_FLAG_HOSTS_DESKTOP`,
  `hosts = "foreign-desktop"` in `AppInfo.toml`, which only an `application`
  may declare, read through `BundleIndex::hosts_foreign_desktop`). Any other, one whose manifest is not
  known, one with no attested application and one whose attestation fails
  are refused `PermissionDenied` and logged (`ATTACHED_REFUSED`, event
  20050), naming the caller's process and attested bundle.
- **Hung from a window or another attached window.** Its parent is one of
  the caller's own top-level or attached windows — never a popup, a tool
  window, a dialog or a layer surface (`NotSupported`), and never another
  application's (`NotFound`). Closing a window closes every window attached
  to it, theirs with them; the client forgets the whole chain at once.
- **Kept at its offset.** Its *client* stands `offset_x` across and
  `offset_y` down from the parent's client origin, exactly, whatever the
  parent does: a move, a resize from any edge, a maximize and its restore, a
  frame gaining or losing its band, a new scale or theme. Every change the
  compositor makes to a window's place goes through `mutate_as`,
  `mutate_frame`, `reframe` or the band refresh a scale or theme change runs,
  and each puts every attached window back where its attachment says
  (`Compositor::follow_attachments`). No clamp holds
  it on screen: it goes wherever its parent goes. The owner re-places it with
  `WindowRequest::PlaceAttached { window_id, offset_x, offset_y }`
  (`WindowClient::place_attached`); neither the user nor the window manager
  moves or resizes it, and it is told no `Moved`, `Restacked` or `Resized`.
- **In its family.** It stands directly in front of its parent and whatever
  was attached to that before it, below what the family opens later; it
  opens where its family stands rather than raising it, and a press on it
  raises its family with it keeping its place. It is hidden, shown and closed
  with its family, off the taskbar and the window picker.
- **The keyboard only when pressed**, as a tool window. While it holds the
  keyboard its family's own window shows as the one in use
  (`Compositor::follow_focus`), as a hosted desktop shows a pane's parent.
  Whatever holds its parent — an alert, an owner-modal dialog — holds it.
- **Borderless or framed.** `framed` gives it `WindowFrame::attached`: the
  rim and plate alone, no title band and nothing to press, around which it may
  declare scroll bars. It casts no shadow either way: it is part of its
  parent's picture. `SetTitle` and `SetFurniture` are refused
  (`NotSupported`).
- **On the desktop.** `AttachedOn::Desktop` hangs it from no window: what a
  foreign desktop's programs draw on the wallpaper itself. It stands behind
  every window, at its offset from the work area's corner and moving with it,
  always borderless; it takes the pointer only where its content is opaque, so
  the desktop beneath is pressed everywhere else, and never the keyboard.
  `PlaceAttached` moves it as its next frame is presented, so its picture and
  its place change together.

## Dialog windows

A form, a question, or the progress of an operation is a **dialog window**: a
transient its application draws and the desktop frames, places and names
(`plans/APPWIN.md`). No application draws a dialog inside its own window.

- **Its own request.** `WindowRequest::CreateDialog { owner_window_id,
  shm_handle, event_endpoint, frame_count, width_px, height_px, stride_bytes,
  format, modality, title }`, from `WindowClient::create_dialog` or
  `WindowPane::open_dialog` with a `tairix_window::DialogSpec`: a
  `TransientSpec`, the `DialogModality` and the title. It is validated, owned
  and budgeted as a popup is. Its owner is one of the caller's own top-level
  windows, never a transient, and it closes with it. It names no place.
- **Placed and named by the session.** `ShellWindowHost::dialog_opened` opens
  it through `DesktopShell::open_dialog_window` in `WindowFrame::dialog()`,
  centred over its owner, held within the work area, and off the taskbar and
  the window picker. A client larger than the work area holds is fitted to it
  and told so with `WindowEvent::Resized`, and its content scrolls inside. The
  band reads the bundle's attested name and then the application's title
  ("TextEdit — Go to line"), and `SetTitle` keeps the name first. The name
  leads so that a title too long for the band elides itself, not the name.
- **Modality is the window manager's.** An `OwnerModal` dialog holds its owner
  through the hold rule alerts use (`hold::Holds`, `SessionWindows::holder_of`):
  only a release reaches the owner or a popup or tool window of it — both act
  on its content — a press on any of them raises the dialog with the keyboard,
  and the owner takes no drop. It is its family's front, so raising the family focuses it. A
  `Modeless` dialog holds nothing: it floats with its family and takes the
  keyboard only when pressed. An alert may hold a dialog, so a question about
  one copy holds that copy's window, not its folder.
- **Earned focus, armed presses.** It takes the keyboard on opening only when
  its application has earned the front, as an alert does, and spends the
  activation that earned it. Otherwise it waits where its family stands, and
  while the seat is held it opens beneath the window holding the keyboard. No
  press reaches it until `ALERT_ARM_NS` after the frame that first shows its
  content. As it closes it hands the keyboard to the front of its owner: the
  holder behind it, else the owner.
- **An application's dialog never passes for the system's.** The desktop's
  own authorisation and confirmation prompts are undecorated, centred on the
  screen, and hold the whole seat: nothing an application opens comes over one
  or takes the keyboard while it is up. An application's dialog is always a
  framed window whose band begins with that application's attested name, sits
  over the application's own window, and never holds the seat. An application titled as the desktop, or whose
  title carries a character that draws nothing yet can hide or reorder the
  text beside it, is named by its bundle path; every title a band shows has
  such characters drawn as the gap they are.

## Desktop layer surfaces (`CAP_DESKTOP_LAYER`)

A popup is undecorated but *anchored*: it hangs off a window its app owns and
is offset from that window's client origin, so its app is never told a screen
position and can reach nowhere its own window is not. A **layer surface** is
what that withholds — a surface placed in screen coordinates, in the desktop's
own stacking layers rather than in a window of the caller's. It is what a
desktop companion needs to be (`plans/CINDER.md`), and it is the one operation
on the window channel that requires a capability.

Three requests ride the existing channel, because a layer surface *is* a window
in the one registry — it has a region, frames, damage, an owner, a budget, and a
teardown, and `Present` and `Close` act on it unchanged:

- `WindowRequest::OpenLayer { window_id, shm_handle, event_endpoint,
  frame_count, width_px, height_px, stride_bytes, format, x, y, depth }`,
  named and answered as a create is.
- `WindowRequest::PlaceLayer { window_id, x, y, depth }` — move and re-stack
  together, because a companion changes both in one step and splitting them
  would let a frame land at the old depth.
- `WindowRequest::TakeTerrain { window_id }` — the visible windows'
  rectangles, back-to-front.

`LayerDepth` is a closed two-value set: `Below` (above the wallpaper, under
every application window) and `Above` (over application windows, still under
the session's own chrome). There is no numeric layer index and no "topmost";
both would be ways to climb above surfaces the session owns.

### The three compositor mechanisms it needed

- **`PointerCatch`** replaced the window's `input_transparent` flag with a
  closed set — `Bounds`, `Shape`, `None`. `Shape` hit-tests the window's **own
  content alpha** at the point against a midpoint threshold, so the silhouette
  *is* what is drawn: no mask, no second geometry, no extra memory, and no way
  for the shape to disagree with the pixels. A window whose content has been
  released catches nothing, because it draws nothing.
- **Focus refusal.** `Compositor::set_focusable(false)` makes a press neither
  raise nor focus a window, and `InputRouter::focus` refuses it outright, so
  there is no second route into the focus rotation. The press still reaches the
  owner, so the surface stays clickable — which is what lets a companion be
  petted while remaining structurally unable to receive a keystroke.
- **`Compositor::stack_below(id, anchor)`** places a family immediately below
  another's, which neither `raise` nor `lower` can express. It shares one
  generalised restack with both: the destination is an index and the damage is
  "everything that crossed the family", of which the two ends are special
  cases.
- **`Compositor::terrain(exclude)`** enumerates visible windows' bounds
  back-to-front — rectangles and order only, never identity, title, owner, or
  pixels.

## Failing closed

Every fallible entry point returns a `Result`/`Option` rather than
panicking (`AGENTS.md` §2.9): `Compositor::new` and `Surface::new` return
`None` for a surface whose extent is unrepresentable or a stride too small
for one scanline, and an unsupported pixel format is refused at
construction rather than guessed (`AGENTS.md` §2.1). There is no `unsafe`
in the crate.

**An allocation the machine refuses is one of those refusals, not a
crash.** Every buffer here is sized by the screen or by a window: the
scan-out frame and back buffer are megabytes, a baked layer or a frosted
backdrop is a whole window's rectangle, and a decorated window's furniture
is rendered through an outer-sized transient. Userland's heap answers
exhaustion with a null pointer, which an infallible `Vec` growth turns into
a process abort — so each of these reserves its pixels through
`tairix_util::fallible` and hands the refusal back. That is what makes the
degradations documented above reachable rather than theoretical: a window
whose content cannot be reallocated keeps showing what it was showing, a
window whose furniture cannot be rendered draws its content over the
background band, a frost that cannot be captured retains nothing, and a
`Create` the session cannot back is declined with `Errno::OutOfMemory` —
the true reason, since the engine has already mapped the client's own frame
region of that same geometry, so the extent is proven representable and
only the allocator can still refuse.

## Graphical assets (SVG-first)

Every WM/desktop graphical asset — cursors, icons, notification glyphs,
window-chrome artwork, and theme decorations — is authored as **SVG**
(`AGENTS.md` §10). One scalable source keeps the asset crisp at any DPI or
UI `Scale`, the same reasoning that makes the cursors vector artwork
(see [Pointer cursors](./cursors.md)).

SVG is a *source* format, not a hot-path format. An asset is decoded and
rasterised/converted **once** at the active `Scale` into the fast-draw form
the compositor blits — a `lib/raster` `Surface`, or an intermediate vector
form such as `lib/cursor`'s — and that form is cached, re-rendered only when
the scale or theme changes, so compositing never touches an SVG parser and
the desktop stays quick. There is exactly one rasterisation/blend path
(`lib/raster`); the asset pipeline does not add a second (`AGENTS.md` §2.2).

SVG is untrusted input, so decoding runs through the curated §16.4
image-decoding shared library inside a minimum-capability parser sandbox
(`AGENTS.md` §19.5); a malformed or unrenderable asset fails closed to a
fallback rather than crashing the compositor (`AGENTS.md` §2.9).
Pre-rasterised bitmaps may exist as a cache or fallback, never as the only
path.

## The window channel (`tairix_abi::window_ipc` + `lib/window`)

Application windows reach the compositor over the **window channel**
(`plans/APPWIN.md` AW2): a versioned IPC protocol on the
reserved `WINDOW_ENDPOINT` (squat-protected — binding it requires
`CAP_IPC_BIND_PRIVILEGED`, exactly like the display service's endpoint).
The desktop session serves it; an app's `Run` binary calls it.

The transport is zero-copy, the display protocol's shape one layer up: an
app `shm_create`s a region holding its window frames, `shm_grant`s it to
the session once (`Create`), and thereafter presents by **frame index**
plus a damage list — one to `MAX_DAMAGE_RECTS` pairwise-disjoint
rectangles, the display protocol's own `DamageList` — (`Present`); pixels
never cross the IPC, two far-apart edits are recomposed as two rectangles
rather than the box between them, and a list naming overlapping rectangles is
refused at decode. A window holds three frames: the session shows its newest
once a desktop frame and reads that one until it shows a later, so the app draws
its next present into the one presented longest ago, brought up to date from its
own picture first (`plans/FIX-DESKTOP.md` DESK-19). Told `FramesOffered`, a
window's app may take three more of the display's own (`TakeFrames`), which its
presents name after the window's own until it hears `FramesTaken` or gives them
back (`ReturnFrames`): one is handed to it again only once the display reads it no
more, and a present naming one it has lost is refused (`plans/GPU.md` GP9.18). A
`Create` also carries the frame geometry, a bounded, validated
`WindowTitle` (UTF-8, no control characters — it crosses into the taskbar
renderer), the app's own **event endpoint**, and the window's id, which the
app names from the range its `Connect` was given (`ObjectIds`,
`plans/FIX-DESKTOP.md` DESK-28); the reply is only the acceptance. Input travels the other way as
fixed-width `WindowEvent`s — focus changes (every move of the keyboard,
whatever moved it — a press, a raise from the icon bar, a popup opening, a
window closing — reported lost before gained and before the next input, so
an app can tell a press that brought it forward from one it already had the
keyboard for), key events (embedding the one
desktop `KeyInput` codec), window-local pointer events, `CloseRequested`
(the app owns the close decision), and `RedrawRequested` (the session
released this window's retained content to reclaim memory and needs it
presented again) — delivered to that endpoint, where the app **parks**
until one arrives; it never polls.

Two requests change how a window reads the seat. `SetKeyboardMode` has it
told, while it holds the keyboard, each key that types nothing as it goes down
and comes up, Shift, Ctrl and Alt among them, beside the text it is typed
(`KeyboardMode::TextAndHeld`); or read the keyboard raw
(`KeyboardMode::Raw`): every key going down and coming up and no repeat. The
secure attention key, the capture chords and a lone tap of Meta stay the
desktop's either way. `LockPointer` asks for the pointer to be locked to it, its motion
then arriving as `WindowEvent::PointerMotion` in the device's own counts and
every start and end of the lock as `WindowEvent::PointerLock`
([locking the pointer](./session.md)).

Each request is framed to **its own** operation's length
(`WindowRequest::wire_len`), and a decode requires exactly that: a shorter
frame is truncation, a longer one is a field smuggled past the operation's
end, and both are refused. So the hot `Present` — one per composited frame
per window — sends the 36 bytes it carries rather than padding out to the
widest operation's block, and the bounded icon-bar declaration
(`SetAppBar`) can grow without the present path paying for it.
`WINDOW_MAX_REQUEST` is the endpoint's receive ceiling, not the shape of a
request — the client and the session each hold one buffer of it for the life
of the connection rather than taking one per call, so the ceiling's width
costs a present nothing. Events keep their one fixed `WindowEvent` frame.

A declaration's own length follows the menu it carries in two dimensions: one
fixed-width record per declared row, then the rows' text in one trailing
block. A menu holds every row's label, accelerator caption and disabled-row
reason in that one block rather than a widest-case buffer per row, so both
the frame and the model in memory cost what the rows actually say. The bounds
are format bounds a hostile client cannot widen: `APP_MENU_MAX_ROWS` (32)
rows per plate, `APP_MENU_MAX_TOTAL_ROWS` (128) across the whole menu,
`APP_MENU_MAX_DEPTH` (4) plates in a chain, and `APP_MENU_TEXT_BYTES` (1536)
of row text in total. Each row's text is taken from the block strictly in row
order and the block must be consumed exactly, so there is no offset to point
anywhere, no two rows can share bytes, and no text can ride along unread.

### Menus: the declaration, and the per-gesture open

Two operations carry a menu, and they differ in kind. `SetAppBar` is a
standing, **application**-scoped declaration the caller re-issues to replace
its whole icon-bar presence. `OpenMenu` is **per gesture** and owner-scoped:
it asks the desktop to bring a chain up now, once, for a window the caller
owns or for one of the hosted slots it presents (`MenuAnchor::Slot`), whose
chain is answered as the application's events where the slot's presses go
(`plans/NEW-MENUS.md`). Both share one menu block, so a row record cannot be
laid out one way by a declaration and another by an open.

The **anchor** is window-local — physical pixels from the requesting window's
own client origin, exactly the space `WindowEvent::Pointer` reports in, so an
app anchoring a context menu at the press it just received passes back the
numbers it was given. It is never seat-global: an app is not told where its
window sits on screen, and never learns a pointer position inside a menu. It
is a *region* rather than a point, because that is what the placement rule
reads — a plate hangs clear of the control that opened it and flips to the
region's other side at a screen edge — and a zero extent is the point case,
so a context gesture and a menu-bar button share one rule. Any origin is
legitimate (the session clamps); only the far edge must be a representable
coordinate.

A **title** crosses the wire on an open and structurally cannot on a
declaration: the icon-bar menu is titled from the bundle's signed manifest,
so an application cannot title system chrome as something it is not, and a
titled declaration is refused at encode. An open's title is the app's own,
bounded and content-checked by the very validator a row label goes through.
An open carrying no rows is refused at both ends — there would be nothing to
open — where a declaration legitimately offers no menu at all.

The app names the open with an **open id** from its own range, and the reply
is only the **acceptance**. The whole answer arrives later as exactly one
`WindowEvent::MenuClosed` naming that id: `Chosen(item)`, `Dismissed`, or
`Refused(reason)` over a closed reason vocabulary (`NoDisplay`, `SeatBusy`,
`NoResources`) whose unknown discriminant fails closed. It fits the existing
fixed `WindowEvent` frame, so an outcome costs every other event nothing.

The id is what makes the answer unmistakable. The engine keys the open to the
attested owner of its window or slot, allows one unanswered open per owner (a
second is
`AlreadyExists`, which a well-behaved app cannot reach — its chain holds the
seat's grab, so the press that would open another is consumed there), and
requires an outcome to name that window's own unanswered open before it is
delivered, clearing it once the sink accepts. A second outcome for one open
is therefore refused rather than delivered, and an app that asked again while
a previous answer was still in its mailbox can tell the two apart instead of
reading one gesture's dismissal as the next one's. `WindowHost::menu_open_requested`
defaults to refusing, so a desktop that composes no menu service says so
rather than accepting a chain nothing will answer — and a refused menu is an
answer the app reports and carries on from, never a reason to draw one
itself.

### The one child that is not a plate: the information panel

A menu row is one of four kinds, and `Info` is the one whose child is a
surface rather than more rows: the session's own `FactList` of the owning
bundle's signed `AppInfo`, hanging where a submenu's plate would hang
(`plans/NEW-MENUS.md` §1.4). The app declares only that the row exists and
supplies none of the panel's text, so it cannot state an identity that is not
its own inside desktop chrome — and it states no accelerator, reason, mark or
emphasis, for the reason a submenu states none: it opens rather than acts. At
most one such row per menu, always at the top level, and it carries no id,
because there is no command for choosing it to answer with.

There is **no app-drawn child surface**. One was built — a `Panel` row whose
surface the application presented, detaching when its row was chosen — and
deleted for want of any client (`plans/NEW-MENUS.md` D19): a presentation
surface cannot conclude a gesture, and a chain the *desktop* opened for itself
has no application to ask in the first place. `CreatePopup` remains the way an
app opens a surface of its own beside a window.

### A hosted environment's chain

A bundle whose signed manifest declares it hosts a foreign desktop is
admitted three things more (`plans/NEW-MENUS.md` M13), each refused
`PermissionDenied` to any other application and logged as
`HOSTED_MENU_REFUSED` (event 20052):

- rows that state no function;
- a row's child given as the pointer reaches it: `MenuChildWanted` asks the
  owner for it, `GiveMenuChild` carries a plate of rows or one of the
  owner's own top-level windows — not the one the chain hangs from, and
  never a popup — taken only while the row still wants it and refused
  `NotFound` otherwise, and `MenuChildLeft` says it is shown no longer;
- a window given so is lent rather than drawn: the chain places it where a
  plate would hang and routes the pointer and keys to it, and it is out of
  sight once let go.

Any owner may end its own chain with `EndMenu` — a hosted environment's when
its program closed the menu — answered by the open's one `MenuClosed` as
`Dismissed`; an open already answered ends nothing.

### The service that answers it

The desktop session implements the host seam. `menu_open_requested` resolves
the window-local anchor against the owner's live client origin, builds the
chain's model from the wire menu, and brings the chain up. It reads no file and
waits on no client: the information row's attested facts come from the identity
the icon-bar service has already resolved, and a process with none gets no
information row rather than a fabricated panel.

The chain itself — placement, bands and their drag, arrival-driven children,
the grab, traversal, dismissal and lifetime — is
`userland/gui/session/src/menu.rs`, and is described in
[Menus](./menus.md). It touches no compositor: the session presents the
surfaces it lists and takes down what it no longer has, so a plate cannot
outlive the state that placed it.

The same service answers the desktop's *own* menus, which hand it a model built
in process rather than one decoded from the wire; both resolve through one seat
rule, so a menu cannot take the grab from the lock screen or a system-modal
prompt by arriving from either direction, nor an application's from the trusted
picker while it has the keyboard. The picker holds only its own requester, so
the desktop's menus open over it. Nothing on this channel says a plate has been
*drawn* — the reply is only the acceptance — so the session announces that
itself, once per open, after the frame carrying the chain reached the display.

The renderer, the chain's placement, the grab and the dismissal rules are the
session's menu service; the contract above is what an app sees of them.

An app also sets its own window's **backdrop-blur** radius over the
channel: `WindowClient::set_backdrop_blur(window_id, radius_px)` sends
`WindowRequest::SetBackdropBlur`, whose decode refuses a radius above
`WINDOW_BACKDROP_BLUR_MAX_PX` and a frame longer than the operation needs.
The engine
keys it to the attested window owner exactly as it does a present — a
radius set on another client's window answers `NotFound` — and hands the
validated pair to `WindowHost::backdrop_blur_set`, which the session
forwards to `Compositor::set_backdrop_blur` for that window and no other
(see [Backdrop blur](#backdrop-blur)).

`lib/window` hosts both halves of the behaviour so they cannot drift:

- `WindowServer` — the engine the session composes. Every request is
  attributed to the kernel-attested `ProcId` of the in-flight caller
  (`call_peer_origin` behind the `CallerIdentity` seam), and every window
  is keyed to its creator: a `Present` or `Close` naming another client's
  window answers `NotFound`, indistinguishable from a window that never
  existed. Each `Connect` is given a fresh id range, and an object's id is
  admitted only in a range its caller holds and above the last admitted
  there, so ids never collide across processes and are never reused; a
  process holds at most `OBJECT_RANGES_MAX` ranges, all gone with
  `client_exited`. The granted region is mapped **once** at create (the shared
  `tairix_display::ShmMapper` seam) and validated to hold every frame;
  each present hands the session's compositor bridge (`FrameHost`) a
  bounds-checked frame — a `SharedFrame`, whose holders keep the region mapped —
  and a damage list, every rectangle validated
  inside the window's surface and none overlapping another. A per-client byte
budget bounds the frames each client pins (`client_frame_budget_bytes`), those a
resize replaced among them for as long as the session shows one, and a
per-client count bounds the windows of every kind it holds
(`CLIENT_WINDOWS_MAX`, `LimitExceeded`), since every window is a record here,
in the compositor and in the session however small its frame; a dead
  client's windows are torn down via `client_exited`, and app-ward events
  are validated against the live window before delivery. A request naming
  an event mailbox (a create, a popup, a tool window, a layer, an alert)
  must name the caller's own — `event_endpoint_for` its attested pid
  (`CallerIdentity::caller_mailbox`) — so no application's events are
  aimed at another's mailbox; any other is refused `PermissionDenied`.
- `WindowClient` / `WindowEvents` — the app half over the `WindowTransport`
  (`ipc_call` for the connect and what only a context owing no frame asks,
  and `call_post`/`call_reap` for every request an interactive loop makes:
  posted, at most one of a kind per object in flight where a newer one
  supersedes it, the newest held behind it, and answered through the event
  drain — a refusal as `EventError::Refused`, a refused resize followed by
  the size the session kept, and a reply that is data landing as one
  `Answer` the loop takes, `plans/FIX-DESKTOP.md` DESK-29) and the mailbox
  seam (the app's own event endpoint). The endpoint serves a client's
  requests in the order asked, so a create reaches the session before the
  present of what it created and a resize before the present at its size. A
  window has one present in flight; a paint asked meanwhile is deferred and
  owed back as `Answer::FrameReturned`, so a window paints at most once per
  present the desktop serves. The
  client remembers each window's last presented frame index and extent, so
  `WindowEvents::wait` answers a `RedrawRequested` by re-presenting that
  frame with full-window damage before returning the event to the app —
  no app has to implement the handshake, and an app that wants to render
  genuinely fresh pixels still sees the event. The seam is two traits:
  `EventDrain` (`try_next`, never waits) and `EventSource: EventDrain`
  (`park`). `WindowEvents::wait` alternates them and takes in every answer
  to a posted request before each park, since the wait-set's reply member
  stays ready until the answer is taken and a park reporting it again would
  return at once, ahead of any deadline the loop gave it. An app
  with work of its own — decoding a folder's icon artwork, rendering a
  gallery of wallpapers — drains with `WindowEvents::try_wait` so input is
  served ahead of that work and the loop parks only when neither has
  anything left; an app whose own loop dispatches several wake sources and
  a deadline of its own keeps that park and takes the drain alone, noting
  each wake with `WindowEvents::woke` before it drains. The drain after one is
  how a session that has gone is noticed: the reply member of an endpoint
  that ended stays ready, so a wake that brings neither an event nor an
  answer while nothing posted is owed one asks whether the session is still
  there — a reap of `CALL_TICKET_NONE`, which takes nothing — and once a reap
  answers `BrokenPipe` the channel ends with `EventError::Mailbox`, and the
  application exits saying so rather than spinning on the ready member.
  An app that drains every queued event before painting folds each round
  into its window's `Owed` account — the strongest conclusion the rounds
  reached and the rectangles they reported, clipped to the window and merged
  by least growth to what one present carries — and paints and presents each
  rectangle once a turn, so a burst of pointer samples costs one frame.
  `EventMailbox` is the production drain: it accepts only frames of the
  right length from the kernel-attested session identity the connect
  answered, so that authentication has one definition rather than one per
  app.
  Both paths decode and answer the redraw through one definition, and a
  failed read names which half failed (`EventError`): a frame that will not
  decode is consumed and the app reads on, a dead mailbox ends the channel.
  The distinction is a type rather than a set of `Errno` values because the
  two share one (`ipc_recv` can answer `LengthOutOfRange`), and reading on
  past a dead mailbox would spin.

Every decode fails closed (`tairix_abi::window_ipc`, enrolled in the
`fuzz_decode` harness), and the loopback suite in `lib/window/src/tests.rs`
proves both halves against one real server: ownership isolation,
create/present bounds, the client cap, refused-open rollback, teardown,
and event routing. The desktop session serves the endpoint live (`plans/APPWIN.md` AW3): it
binds `WINDOW_ENDPOINT` under the authority of its kernel-attested seat
lease, dispatches its wait-set loop on the woken member's token (a
`call_recv` with nothing pending blocks, so only a window-endpoint wake
recvs), bridges served windows into the shell (composited window +
taskbar task per client window), and routes input app-ward over the
event sink — a dead client's kernel-reclaimed port tears its windows
down. The first windowed app is the files browser
(`userland/apps/files`), autostarted by the session and
proven end to end by the autoload QEMU vertical's
click-through (two verified screendumps: desktop, served window); the
terminal landed with AW4, spawned through the program-library popup's
catalog entry (`plans/NEW-TASKBAR.md` T5).

The channel also carries the desktop's **trusted file picker**
(`plans/APPWIN.md` AW5, `plans/CAPABILITY_USE.md` CU6):
`WindowRequest::PickFile` asks the session to browse on the app's
behalf, and the engine keys the pick to the attested window owner,
enforces one pending pick per window, at most `PICK_MAX_OPEN` per
application and one folder pick per application at a time — each refusal
recording nothing and audited — and requires exactly one
conclusion — a `WindowEvent::FilePicked` carrying the kernel's one-shot
`fd_grant` delegation handle, bound to the owner's attested process
*instance* so a pick that concludes after the app exited can never be
redeemed by a later holder of its task id, or a
`WindowEvent::PickCancelled` — per accepted request. Each pick's UI is a
session-owned window, several up at once, driving the same shared
`lib/browse` engine as the files app; the requesting app receives only the
redeemable handle, never a path or any browsing authority of its own.

The channel also carries an application's **documents folder**
(`WindowRequest::RequestDocumentsFolder`, `plans/BEEB.md` §6): the folder
beneath the user's `Home/Documents/` its signed manifest names, delegated
without a picker. It names no window: the engine keys the request to the
attested application, refusing one with neither a slot nor a window for the
answer to reach, keeps at most `DOCUMENTS_FOLDER_MAX_OPEN` owed it — holding
its place until the host concludes it — and requires exactly one conclusion per accepted request: `WindowEvent::DocumentsFolder`,
carrying the directory's one-shot `fd_grant` handle, or
`WindowEvent::DocumentsFolderRefused` with its `DocumentsRefusal`. How the
session finds, makes and vouches for the folder is in the session page.

A pick has a purpose. `PickPurpose::Open` chooses an existing file,
delegated as the requester is handed any document: read-write where its
signed manifest edits documents and the user may write the file, read-only
otherwise, and `FilePicked` says which. `PickPurpose::Import` chooses an
existing file to read into a document — a picture placed in a drawing — and
delegates it read-only whatever the manifest says, since what is read in is
the document's to keep and never the file's to change. `PickPurpose::Folder`
delegates a chosen folder's files the requester opens, and
`PickPurpose::Subtree` the folder itself, as a directory capability confined
beneath it, under the same rule of writing as an open, concluding with
`SubtreePicked`. `PickPurpose::FolderPath` names a folder and hands nothing
over: it concludes with `PathPicked`, and the requester takes the folder's
absolute path once with `TakePickedPath` (`decode_path_reply`, the frame
`QueryDragSpot` answers in too) — for a requester that writes the path into a
document another program acts on under its own authority, as Settings writes
a shared folder into the shares document.
`PickPurpose::Save { suggested,
formats }` chooses where a document goes, in the **Save panel**
(`plans/SAVE-DIALOG.md`): a dialog of the requesting window holding the
document's picture on a plate, its name — `suggested`, the stem selected so
typing keeps the ending — *Where* (the folder it goes in) and, when the
requester writes in formats, *Format*, labelled down one edge, a
status line under them for progress and refusals, and *Show Folders*, *Cancel*
and *Save* in the band along the foot. *Where* and *Format* open session menus
(`ChainOwner::Picker`, taken down with the pick when the window it is for
goes): *Where* the folder shown, the user's own places and the last save's
folder; *Format* each format by its type's name. *Show Folders* opens the
shared `lib/browse` listing above the panel — half an open's height, or what
the work area leaves — growing the dialog upward so the panel stays where it
was, and adds *New Folder*, which names a folder in the name field (*Save*
reading *Create*), makes it on the file worker and goes into it; `Escape` or
*Cancel* goes back to the document's name, while the folder is being made too.
The panel's picture and the listing's draw through the session's artwork, as
the file manager's do, and the plate and the buttons light under the pointer.
`Tab` and `Shift+Tab` walk every control, the listing wearing the Focus Ring
while it holds the keyboard; `Enter` or `Space` presses the button or opens
the menu the keyboard is on; in the listing `Up` and `Down` move the
selection, `Enter` goes into a folder or takes a file's name, and `Backspace`
climbs; and `Ctrl+Shift+N` names a new folder while the folders show.
`formats` (`SaveFormats`: at most eight, each a RISC OS file type or none and
at most four extensions of a `.` and up to eight ASCII letters or digits,
matched without regard to case, no two sharing a type or an extension, and the
one the document is in) are what the requester can write, the panel opening on
the current one. A name is held to the chosen format: one ending as it is kept
as typed, one ending as another type is refused in the field, and one with no
ending takes the format's first extension or, for a format named by its file
type alone, is left for its folder to finish — the file is typed by its volume
where that records file types, and its name takes `,xxx` where it does not.
The session types the file on its file worker before any requester holds it,
and a type it cannot record refuses the save, so the requester tells the format
chosen from the file it is handed; no formats hold the name to nothing. A name
no entry shows is created
exclusively, a name that already names a file is replaced only after the user
answers the question the picker puts in an alert of its own, a name naming a
folder goes into it, a name a folder or a link already holds where no listing
showed it is refused rather than replaced, and the chosen file is delegated
write-only with the session's own reach. The session opens the file on its
file worker, never on the loop that owes the user a frame, and the picker stays
up until that open is answered, so a refused save is stated where the user made
it.

The panel's picture is the document itself: a press on it carried past the
drag slop is a **save drag** on the seat's one drag carrier, shown as the
document's large tile, held where the press held the picture. Dropped on the desktop, the document is saved into
the folder there — a folder icon's or the `Desktop` folder — and dropped on an
application's window, into the folder that application names in answer to the
save offer below; anywhere else it saves nothing. Either way the save is the
panel's own, the replace question included. After `FilePicked` the
app may pull the chosen file's name once with `TakePickedName` — a title for
a document its delegation cannot name. A pick concludes only through
`WindowServer::conclude_pick`, which records that name; delivered as a plain
event, a conclusion is refused.

The channel also carries **drag-and-drop** of a file onto an application's
icon-bar slot. `WindowRequest::BeginDrag { window_id, items }` hands the
session the drag the user began on a file, and is honoured only while the
press that began it is still held in that window — a drag is that press
carried on, so it cannot begin anywhere else. Only what the drag shows and
what a slot matches cross (`DragItems`): the pressed item's *name*, how many
bytes of its ending the listing hides, the filetype its volume records, the
count, and for each of the first `DRAG_SHOWN_MAX` (4) items its class picture
(an `IconAsset`, the asset id a menu row also names a picture by), where that
picture's centre stood in the window from the press, or nowhere, and, for an
application bundle or a RISC OS application, its own picture (`DragOwnIcon`):
its source, an absolute `IconPath` — the bound and type a menu row's bundle
has — and the `DocumentStamp` its listing named. The
session matches the name and filetype against each slot's declared types as
the pointer passes, lighting a slot that takes it, shows the items as their
listing does — one as its tile, several as a stack gathering from where they
stood (`docs/src/desktop/session.md`) — and the dragging application keeps the
file. The decoder takes exactly one picture for each item shown, a place only
where its flag says there is one, an own picture only where its flags say so
and only at an absolute path whose last component names what its source says,
and a hidden ending only as a whole tail of the name, never all of it. The drag concludes with one `WindowEvent::DragEnded { window_id, site }`;
dropped on a taker (`DropSite::Application`), `TakeDropTarget` yields that
application's entry binary
and whether it edits its documents, and the dragging application opens the
file for it exactly as its own "Open With" would. So no authority reaches the
session — an own picture's path names only what the session draws under its
own identity — and nothing is opened on an application's word. Like a
pick, a drag concludes only through `WindowServer::conclude_drag`.

A drop on the desktop (`DropSite::Desktop`) is **landed** by its application:
`WindowRequest::DropLanding { window_id, serial, step }` steps it, `Making {
item, name }` before an item's first write — items numbered in drag order,
the lead 0 — then `Made { item, outcome }` (`Created`, `Replaced`, `Merged`,
`Skipped` or `Failed`), and `Ended` on every way the drop ends. The engine
takes a step only from the attested owner of the drag's window, for a serial
`conclude_drag` recorded as a desktop drop, items below the count `BeginDrag`
stated and strictly in order, each `Made` naming the last `Making`, the name a
file name (`tairix_path::validate_file_name`), and nothing after `Ended`. A
window lands at most `DROP_LANDINGS_MAX` (4) drops: a fifth ends the oldest,
and the window going ends every one it had. The file manager makes each step
a call from the thread writing the items, so the desktop knows a name before
its first byte, and an end a job could not send is posted from its loop.
A desktop report holds its folder for every report of the one place — one
that follows the last and names its folder goes on with it — so a report a
later one superseded there is still read (`QueryDragSpot`).

A save drag is **offered** to the window under the pointer:
`WindowEvent::SaveOffered { window_id, serial, x, y }`, numbered, at a
window-local point inside the window, which its owner answers with
`SaveOfferAnswer { window_id, serial, accepts }` — shown on the pointer only
while that offer still stands there. `WindowEvent::SaveOfferEnded { window_id,
serial, dropped }` says the offer left the window or, with `dropped` the
window-local point, was dropped on it — the point carried so the answer
depends on no offer the owner missed; dropped, the owner answers once with
`SaveInto { window_id, serial, location }`, a
`fd_grant_location` handle of a folder it opened itself minted to the session,
or zero to decline. The session creates the file under its own authority, so it
redeems the location bound to the window's attested owner — one any other
process minted is refused — and consumes every location whatever it answers;
each folder taken or refused is on the audit trail (`SAVE_INTO_TAKEN` 20034,
`SAVE_INTO_REFUSED` 20033, the caller and the reason but never the path).
Offers are numbered across the seat's drags, so a late answer to a save the
user gave up on is never taken for the next one's. A drop waits for its answer
with the panel saying so and *Cancel* still heard, so nothing is timed; the
window closing ends the wait, and a drop the window could not be told of — the
name refused, the window gone or held by an alert — ends it at once. A save
the user cancels after its file was made takes the file back, removing the
name only while it still names that file. The file manager answers for its
folder tiles and its listings, lighting the tile under the pointer, and
declines what stores nothing or may not be written: the root view, the storage
catalog and a folder on a read-only volume.

Icons carried **off the desktop** are offered the same way:
`WindowEvent::ItemsOffered { window_id, drag, serial, x, y, shift }`, numbered
across the seat's drags, which the owner answers with `ItemsOfferAnswer {
window_id, serial, verdict }` — refuse, copy, move or link — shown on the
pointer only while that offer still stands there. Only the window offered them
reads the drag's items, by its number: `OfferedItems { window_id, drag, from }`
answers a page of them, as many as fit, each its absolute path and the node
the desktop listed there (`decode_offered_items_reply`), and how many the drag
carries; it is refused once the offer has left that window, but for the window
they were dropped on, which reads them until the desktop's next such drag or
until it closes. `ItemsOfferEnded { window_id, serial, dropped }` says the
offer left or, with the window-local point and the operation the pointer
showed (`OfferDrop`), that they were dropped there; the owner performs that
operation under its own authority, so no authority crosses.

A **window of another application** is offered one dragged file where the
pointer is: `WindowEvent::FileOffered { window_id, drag, serial, x, y }`,
numbered with the seat's other offers, answered with `FileOfferAnswer {
window_id, serial, places }` — whether a drop there places the file in the
window's document, as a picture dropped on Draw's canvas is placed — and ended
with `ItemsOfferEnded`, which carries the point when the file was placed
there. Only the answer to the offer standing where the file is let go places
it: one let go before its window answered for that point is not placed.
`OfferedFile { window_id, serial }` reads the file's media type for the
offer standing, never its name (`decode_offered_file_reply`), the same for
every offer of the drag numbered `drag`. The client posts it
(`WindowClient::ask_offered_file`): its answer lands as
`Answer::OfferedFile`, the newest of several asked over one window going once
the first is answered, so an application never waits on the read. One file carried off the desktop is
offered both ways under one number, as an item and as a file: an answer for it
as an item outranks one for it as a file, and placed, the session opens it
read-only under its own authority and hands it over itself, saying why in a
notice of its own where it cannot. A drop the window
answered it places concludes `DropSite::Placed` for the dragging application,
which opens the file read-only and hands it over with `PlaceDropped {
window_id, name, grant }`:
one-shot, honoured only for the drag's attested owner, and relayed only as a
read-only regular file: the session mints the window's delegation with
`GRANT_FILE_ONLY`, so the kernel refuses a grant holding anything but a file
from the descriptor alone — a pipe end could be written through, or fed
through and never closed — and one that can write, never narrowing it. The
session queues it for the window's owner as `OpenTarget::Placed { window_id,
x, y, name, grant }`, which a document application reads in as it would a
picture it chose to place.

Any other drop on a window of another application is taken exactly as that
application's slot takes it: the session finds the window's attested owner
among the strip's groups and answers by the same rule, so a document dropped
on an open editor is handed to the editor. A slot or window whose application
does not claim the file — or is dragged several items, or a folder — is
**answered** rather than left silent: the drop concludes on nothing, and the
desktop puts up an error alert titled in that application's name ("Error from
Paint") saying it cannot open the file and naming the endings it does open
(`DropRefusal`). An application that takes the file and then finds it damaged,
unreadable or refused by its sandbox states that in its own alert.

## Alerts

An **alert** — a refusal, a warning, a notice or a question — is a window of
its own that the desktop draws, never drawn inside, clipped to or placed
against the window that raised it, so a message is never cut to fit a window
and an application cannot draw the chrome that names who is speaking.

`WindowRequest::OpenAlert { event_endpoint, owner_window_id, alert }` carries an
`AlertSpec` — a severity, a headline, an optional detail, and one to
`ALERT_MAX_BUTTONS` buttons each with a role — and its reply mints the alert's
id. The answer is one `WindowEvent::AlertClosed { alert_id, outcome }`: the
button chosen, or `Dismissed` when it was withdrawn (`CloseAlert`), its owner
closed, or the session took it down. The request needs no capability — its
scope is the caller's attested identity — and an owner, when named, must be
one of the caller's own top-level windows or dialogs. Text, buttons and the alerts one client may have up
(`ALERT_MAX_OPEN`) are bounded, and a spec breaking any rule is refused whole;
`AlertSpec::fitted` shortens a quoted name rather than refusing it.

The window is sized to its content: as wide as its text needs up to a
readable measure — about sixty characters, set from the body face at the
current density — never narrower than `ALERT_MIN_WIDTH` or its row of buttons,
and exactly as tall as the severity mark, the wrapped headline and detail and
the buttons along its foot need, the default one warm. Each axis stays within
the screen's share; past it the whole text, headline included, scrolls a line
at a time and the buttons stay at the foot, by the wheel, the paging keys or
the bar beside the text — a live `ScrollBar` whose arrows step, whose track
pages and whose held press repeats on the session's timed wake. Nothing is
elided. Its frame is the dialog frame: a title band holding
only put-to-back, no close, minimise or size control, and no resize edge. The
title is the session's — "Error from *App*", "Warning from *App*", "Message
from *App*", the bundle's attested name, or its bundle path for one titled as
the desktop or with a character that could hide or reorder its name. An alert with an owner holds it modal and rises with it: nothing
but a release reaches the owner or its popups and tool windows, and it takes no
drop. One without is a window
of its own. It takes the keyboard only when its owner or application holds it,
or when it answers the user's own gesture — otherwise it opens beneath the
window holding the keyboard — and its buttons arm `ALERT_ARM_NS` after it is
first on screen, so a click meant for what was there cannot answer it: what
counts is when a click *began*, so one pressed before the arm answers nothing
however late it is let go. The session hands an alert the raw press, motion,
release and cancel, so a button lights under the pointer and a press carried
off it chooses nothing. As it
comes down it hands the keyboard to the holder behind it — an alert, an
owner-modal dialog or a pick holding the same window — else that window, else
the window it took it from. Buttons that do not
fit across wrap to a row above; every spec offers one button that destroys
nothing. The keyboard
starts on the default button, else the cancel one, else the first that destroys
nothing, so a stray `Enter` never destroys; `Enter` and `Space` press the
focused button, `Escape` the cancel one or the only one, and `Tab`,
`Shift+Tab` and the arrows walk the row.

An application states a refusal through `lib/window`: `app::refuse` writes it
to `stderr` and raises an error alert holding the window it concerns, or none
when the refusal is that a window could not be opened, and a window's refusals
and warnings from several sources wait one alert at a time behind each other
(`notices::Notices`, whose `refuse` raises an error alert and `warn` a warning
one — the file manager's, for a paste whose destination could not keep every
attribute). All build the alert with one `notice_alert`, which states the
reason as a sentence.

The desktop states refusals of its own the same way: a gesture it refuses —
a dropped file no application claims, a shortcut naming nothing — is a notice
in the one alert list (`Alerts::notify`), answered by its one button and
relayed to no application; at most `DESKTOP_NOTICES_MAX` stand at once, the
oldest giving way.

## Tests

`cargo test -p tairix-wm` runs the headless suite against a virtual
framebuffer: premultiplied-alpha correctness (fully-opaque and
fully-transparent edge cases), per-region alpha blending, rounded-corner
masking, z-order and raise, window move/hide/remove with damage repaint,
channel-order encoding, the `Display` present seam, the desktop layer
(drawing over the background and under every window, a smaller-than-screen
layer leaving the background showing, and installing/replacing/clearing
each damaging exactly its footprint), the screen reveal (a full reveal's
frame byte-identical to one the reveal never touched, a half reveal
scaling every composed pixel by the crate's own rounding while the back
buffer keeps the true colour, a zero reveal presenting black, the
premultiplied invariant at every strength, whole-screen damage on a change
and none on a repeat, the layer path declining mid-fade and resuming after
it, and a mode change keeping a fade in flight), the accelerated
layer-encoding present path (background + desktop + window layers,
hidden-window omission, and the over-budget / over-size / backdrop-blur
software fallbacks), the composited backdrop blur (a spread backdrop, a
no-op at radius 0 and for an unknown or hidden window, confinement to the
window rectangle, the logical radius following the output scale, rounded
corners left alone, and a change behind a frosted window repainting it to
exactly the pixels a whole-screen composite gives — the frost's own
identities are pinned in `lib/raster`), drop shadows (nothing above a caster
and a ramp beside and below it, none seen through a translucent caster, only a
restored floating surface casting, rounded corners casting less beneath
themselves than square ones, every change to a caster damaging its whole
footprint, a restack of windows that meet only by shadow repainting where they
meet, frost split only where a frosted window's bounds reach, the banded,
run-copy and layer paths producing the software composite's pixels, and the
`Painted` style never cutting what a surface rounded itself), and input routing (hit-testing,
click-to-activate focus and raise, desktop-clears-focus,
`DesktopPointerMoved` carrying no position of its own and `DesktopKey`
reporting focus-on-desktop, move-grab drag, and the fail-closed grab edge
cases).
