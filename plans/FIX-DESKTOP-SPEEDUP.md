# FIX-DESKTOP-SPEEDUP — Software-compositor and GUI redraw performance

| Item | What it is | Status |
|---|---|---|
| A | Measure the right binary: the release build profile, the bench harness, the frame counters, their guest observation channel, the QEMU hover vertical | done |
| B | Blend no pixel nothing can see: opaque runs and occlusion, the dither, the segment composite, `encode_run` | done |
| C | Repaint the control that changed: one region type, the control damage sink, hover routing, per-app damage, text drawn and measured once, one shell present per batch, the bar's per-control hover | done |
| D | Blur costs what it changes: damage funnels, the retained frost, bit-identical blur arithmetic, family restack, desktop cells, rationed retention with every blur still drawn, reserved frost memory | done |
| D.5 | Half-resolution blur: the compositor's frost blurred on cells two pixels square and spread back bilinearly | done |
| E | One present per frame carrying a rectangle list, and one-shot frame pacing | done |
| E.5 | Frames paced at the output's own refresh: the rate travels beside the mode, and the pacer, the session's animation clocks and every desktop application's are driven by it | done |
| E.6 | The cursor plane moves with the frame while a gesture carries a window | done |
| F.0 | Raster families select on the `ByPriority` capability axis | done |
| F.1 | The loops made vectorisable before any intrinsic | done |
| F.2 | Packed `lib/cpuops` candidates — SSE2 on x86_64, NEON on aarch64 — for the span blend, the box blur's sliding window and the row scan | done |
| F.3 | The remaining candidate families, in order | done |
| F.5 | Each family's self-verify vectors, differential fuzz and docs | done |
| G | x86_64 hard-float kernel and user space, with per-task FP/SSE/AVX state | done |
| G.2 | riscv64 vector state | planned |
| G.3 | aarch64 SVE state | planned |
| H | A popup window publishes its region's own pages instead of re-freezing the space | done |
| I | A dirty rectangle's rows composed in bands across a worker pool | done |
| J | One window-frame codec, and the desktop's decode spread across it | done |
| J.2 | Window frames carry premultiplied alpha: an application's present is a byte-order copy, the session's decode a copy and a coverage clamp | done |
| K | Damage merged a region at a time: one walk per region folded into another, through the frosts and the layers alike | done |
| L | The ribbon's light at packed speed: its widening onto pixels on the `raster-blend` kernels, and its gathering summed four columns to a vector | done |
| M | A window's content is the frame its client last presented, read where it lies: no copy of its own and nothing compared | done |
| N | An application draws in the frame it presents next, in place of a surface of its own copied out | planned |
| O | A free layer baked across the worker pool, each opaque run written once, with nothing taken from the heap | done |
| P | A whole-screen fade repaints nothing: the wallpaper's dissolve mixed as the screen is composed, and the login screen drawn in the display's own frame and dimmed by the display | done |

Binding under `AGENTS.md` (§3, §15.18). This plan closes the standing
performance defect that the desktop repaints **orders of magnitude more pixels
than a frame changes**, with a per-pixel scalar loop. It is the software half of
desktop performance; `plans/FIX-DISPLAY-ACCELERATION.md` is the hardware half.
Neither depends on the other, and the software path is the mandatory
always-available fallback on every target (§17.3) — it is what runs when
acceleration is absent, refused, or falls back, which a backdrop-blur frame
always does.

**The order is binding: (0) measure, and check you measured the right binary →
(1) stop doing the work → (2) do the remaining work faster.** Vectorising a loop
that should not be running is forbidden; Stage F may not land before Stages B–C.

---

## Read first (§15.18)

- `AGENTS.md` §2.16 (performance first-class, measure don't guess), §2.2 (one
  definition, one blend path), §2.9/§5.4 (no panic, fail closed), §2.23 (no
  busy-poll), §17.1 (tickless, one-shot timers), §24.1/§24.4 (grown capacities
  vs fixed security bounds), §26.2/§26.3 (contended, memory-pressured operating
  conditions), §27 (foundational primitives are complete).
- `plans/FIX-DISPLAY-ACCELERATION.md` — Stage B's `PresentLayers` request shape
  (Stage E here evolves the *same* wire protocol, never a second one) and Stage
  D's per-layer damage (Stage C here produces it).
- `plans/GUI-CONTROLS-DESIGN.md` — the Reactive Alloy control model Stage C adds
  damage reporting to; the drawing recipes must not change.
- `plans/COMPOSITOR-WORK.md` — server-side window furniture, the chrome cache
  Stage D's frost cache is modelled on.
- `plans/FIX-DESKTOP.md` — non-blocking launch; Stage E's pacing shares its "an
  interactive loop never stalls" rule.
- `plans/SMARTRAM.md` — `lib/reclaim`; every cache this plan adds is a reclaim
  client with a budget, never an unbounded retainer.
- `plans/FONT-SERVICE.md` — font/glyph ownership; Stage C's text-measure memo
  lives in the font layer, not in `lib/controls`.
- `plans/FIX-HARDWARE-FEATURES.md` — `lib/cpuops`, the `lib/pagezero` candidate
  template Stage F copies, and the P3b axis correction Stage F depends on.
- `plans/NEW-SWITCHBOARD.md` — where Stage A's frame counters surface.
- `plans/WIRING.md`, `plans/ARCHSUPPORT.md` — Stage G's per-port work.

---

## Carve-outs and evidence

No per-control damage gap is left: the launcher reports the rectangles each
change moves, as every other bar surface does (C.7).

**Every published number is taken from a `--release`/installer image.** A dev-profile timing is never quoted as evidence.

---

## Goal / invariants (bind every stage)

1. **One blend definition, one raster path (§2.2).** `Pixel::over` / `div255` in
   `lib/raster` stay the single blend, reached through the one span composite
   (`blend_span`). Stages B and F add *specialised loops* over that definition
   (an opaque run is a copy; a vector candidate reproduces the identical
   rounding) — never a second blend, a "fast" approximation, or a forked
   rasteriser.
2. **Bit-identical output, proven.** Every fast path, cache, and CPU candidate
   produces byte-identical frames to the portable reference for the same scene,
   asserted by composing the scene both ways. A change that alters output is a
   *deliberate, documented rendering decision with a bounded, asserted
   difference*, never a silent tweak. One has been made: B.5's per-pixel
   dither on a *blended* pixel, whose bound is stated there; a copied or opaque
   pixel is still byte-identical.
3. **Tests assert work, not wall-clock (§7).** CI gates on deterministic
   counters — pixels blended, rects presented, controls repainted, IPC round
   trips, cache hits — which are load-independent. A wall-clock threshold in CI
   is forbidden; timings are evidence for a completion report, produced by the
   Stage A harness, never a pass/fail gate.
4. **No security or correctness trade (§2.17, §2.9).** `overflow-checks` stays
   `true` in both profiles; the fix for arithmetic cost is hoisting it out of
   the inner loop, never disabling the check. No `unwrap`/`expect`/`panic!` on a
   frame path. A client-supplied damage rect is validated and clipped by the
   receiver (§5.4) — a smaller present must never become a way to smuggle an
   out-of-bounds rect.
5. **Every cache is bounded, reclaimable, and keyed by an epoch (§24.1,
   §26.3).** The frost cache, the text-measure memo, and any run/layer cache are
   `lib/reclaim` clients with a budget derived from discovered memory,
   invalidated by an explicit epoch (scale, theme, backdrop generation), never a
   fixed `const` retainer and never proportional to screen or window count.
6. **No busy-wait, no periodic tick (§2.23, §17.1).** Frame pacing is a
   **one-shot** timer armed for the next deadline; an idle desktop arms nothing
   and parks. Nothing polls for the next frame.
7. **Platform-neutral (§2.20/§2.21).** Everything in Stages A–E, I and J is
   arch-neutral. Stage F's ISA-specific candidates follow the `lib/pagezero`
   shape — a `build.rs`-emitted cfg, never `cfg(target_arch)` in source, so
   `cargo xtask cfg-check` stays green.
8. **Foundational primitives are complete (§27).** The region type (C.0) and the
   control damage sink (C.1) are the whole abstraction, not the slice the first
   caller happens to use.
9. **No speculative surface (§2.3/§2.4).** No ABI field, capability, or public
   method lands before the change that consumes it. This plan introduces no new
   capability; the frame counters ride the existing session→Switchboard feed.

---

## Stage A — Measure, and measure the right binary

- **A.1 Product-speed per-pixel crates in every profile.** `tairix-wm`,
  `-controls`, `-font`, `-window` and `-display` join the existing
  `[profile.dev.package.*]` `opt-level = 3` overrides, because the debug/QEMU
  images build userland `Run` binaries in the dev profile (`tools/xtask`
  `pie_build`). Overflow checks and debug assertions stay on.
- **A.2 `cargo xtask bench`.** The raster, text and whole-frame composite
  families run through `lib/cpuops`'s existing `BenchHarness` with a host time
  source injected through its `CycleCounter` seam — no new dependency (§2.12).
  Text draws through the production entry point with a warm glyph cache, or the
  figure would describe the mock service's reply encoding. Not a CI pass/fail
  gate (invariant 3).
  - **A small case needs a large budget.** The default budget leaves ±15%
    run-to-run spread on a 10 k-pixel case — the same order as a candidate's
    effect — so a single default-budget pair is *not* evidence. Use
    `--iters 400 --rounds 25` there; the megapixel composite cases do not need
    it, which is why the defaults stay low.
- **A.3 Frame work counters.** `Compositor::frame_stats` snapshots a per-frame
  `FrameStats` (damaged, blended, copied, frosted, encoded px, dirty rects,
  present calls, furniture-cache hits/misses), surfaced as the Desktop block of
  the Switchboard's System → Resources page over the port that already carries
  the seat report — no new syscall, sysinfo query, or capability, and a receiver
  that validates every count and fails closed. The load-bearing reading is
  **damaged px vs blended px vs screen px**.
  - **A monitor must not measure its own act of displaying.** The session
    suppresses a `FrameReport` when the only content served since the last
    decision came from the live Switchboard's own window(s); without that gate
    the panel rebuild is itself a frame whose counters differ, which sends
    another report, forever. Rate-limiting or quantising the counters is not a
    fix — the content gate is.
  - `FrameStats` deliberately carries **no** frost hit/miss pair: `blur_px == 0`
    already *is* the per-frame statement that a frost was reused, and a second
    tally would be duplication. Furniture has no equivalent pixel signal, which
    is why it has counters.
  - **The push channel is the monitor's; the pull channel is everything
    else's.** A.3's report is a push to one reader and reaches nothing else, so
    the same counters are also *published* as a cumulative
    `DesktopFrameTotals` to the System Information API (A.4 below). The two
    gates stay separate because their rules differ in kind: the monitor must
    not be told about the frame in which it drew itself, whereas the retained
    accounting is a truthful count of every frame composed, the monitor's own
    included.
  - **A capture is not a frame.** `Compositor::compose_capture`
    (`plans/CAPTURE.md` CP5) counts nothing in `FrameStats` or
    `DesktopFrameTotals`, so recording the screen never reads as the desktop
    repainting it.

**A.4's observation channel.** The counters are published where a guest
can read them: `Compositor::frame_totals` folds each composited frame into a
since-epoch `DesktopFrameTotals` (cumulative work plus the **worst** frame's
damage and blends, on a screen-extent epoch), the session submits it to
`sysinfod` under the ungated `DESKTOP_FRAME_REPORT`, and
`DESKTOP_FRAME_STATS` serves the retained record per publishing session to a
`CAP_SYSINFO_GLOBAL` holder — typed, versioned, audited, decoded through
bounds no composite pass could exceed. `sysinfo frames` is its second
consumer, which is what keeps it from being surface added for a test, and
`lib/procinfo::for_each_desktop_frame_report` is the client every reader uses.
Liveness stays off the submission path: a full table consults the live set only
for a caller that is not already a reporter, and the reads resolve liveness, so
a departed reporter is never served.
The peaks are the load-bearing part: a hover that repaints one control and one
that repaints the screen have similar *means*, so an average cannot express
C.6's acceptance.

**A.4's QEMU hover vertical.**
`tests/integration/desktop_hover_qemu_aarch64` boots the production aarch64
graphical session on its own `FsDisk::HoverRootDisk` image, launches the
`framestats` fixture from the program library, sweeps the icon bar while the
launch settles, then clicks the fixture's slot on the bar, sweeps the bar again
and clicks the slot once more. The guest judges the work between the last two
samples. This is the regression gate every later stage tightens.

- **The reader is a fixture bundle, not the kernel.**
  `tests/integration/framestats_program` is a `command` bundle declaring a
  program-library folder, planted only on this disk. It reads
  `DESKTOP_FRAME_STATS` through `lib/procinfo::for_each_desktop_frame_report`
  under its own `CAP_SYSINFO_GLOBAL` and re-emits the eight counters the gate
  reads as one `log_emit` record, within the `abi-v1`
  `LOG_FIELDS_MAX` bound. It requires **one** publishing session and fails
  closed otherwise. A run that cannot sample emits its own failure record and
  the gate fails the run on sight of it. Once running it holds a slot on the
  icon bar and samples at each click on it, so a sample costs the desktop one
  slot press rather than a launch through a panel half the screen across.
- **The gate listens on the *diagnostic* trail.** `log_emit` reaches the log
  sink, never the audit sink, so this vertical installs its gate there and
  hands the audit trail straight to serial — the reverse of every sibling's
  wiring, because the witness is a userland record rather than a kernel
  decision. Nothing in the audit trail could stand in, for the D10 reason
  above.
- **The gesture is bracketed, and the epoch is not judged.** The published
  record is cumulative from the session's first frame, so bring-up's
  full-screen frames own both its mean *and* its peak: neither says anything
  about the gesture that followed. Two clicks on the fixture's slot bracket
  the sweep, and pointer steps fire strictly in script order, so the sweep
  provably lies between the samples — no marker has to say when a hover ended,
  which is just as well, because nothing observable says it. The publisher's
  250 ms rate limit only moves the window's edges; every counter inside it is
  work rather than time. A settling sweep between the launch and the first of
  those clicks lasts longer than that limit, so the launch's own departure is
  published before the window opens.
- **The sweep aims at the icon bar.** It walks the bar's own centre line from
  the launcher button to the Switchboard capsule in `SWEEP_MOVES` samples,
  crossing every control the bar draws. The bar is a desktop surface and never
  covered by a window, so the gesture needs nothing else on screen reasoned
  about first; the per-control damage under test is the same sink either way.
- **Bounds, all derived from the screen extent** so they hold on any board:
  frames ≥ `MIN_SWEEP_FRAMES`, which is one (an empty difference must not pass
  by measuring nothing, and a contended guest drains the sweep's waiting moves
  into as few frames as its speed allows, so a higher floor measured the host),
  total damage ≤ `MAX_SWEEP_SCREENS` (one) screens, blends ≤ 4 per damaged
  pixel, frost work ≤ one recomputed pixel per damaged pixel, no re-rendered
  furniture, and presents ≤ rectangles + frames. None divides by the frame
  count, so none is met or missed by how many frames the host let through.
- **Measured** (32-move sweep, `virt` board at 1024×768, three runs): delta
  frames 31–41, damaged 170 050 – 207 026 px — 0.22 to 0.26 of a screen
  against a bound of one. The window holds the sweep, the two slot presses,
  the Switchboard's periodic reading on the capsule, and one landing of the
  glyphs the readout's figures need, which redraws the bar, the title bands
  and the desktop's icon cells.
- **`PointerPen::hover`** emits the run of motion samples; the enrolled-script
  invariant test covers the new script unchanged, because it still ends on the
  click its guest exits on.
- **What the gate holds the desktop to.** A bar hover repaints its control,
  not the bar (C.7); a model change on the bar owes the control it moved, the
  whole bar only when it re-lays it (C.7); and a landing of text drawn
  provisionally owes the desktop layer its icon cells, never the ground (D.11).
  Each was found by this window and each fails it: a bar re-damaged every
  frame from 17 frames, a whole-layer landing at once. C.7 carries the
  deterministic host gate the per-control claim is also held to.

---

## Stage B — Stop blending pixels nothing can see

Compositor-local: no ABI change, no app change.

- **B.1/B.2 Opaque runs *are* the occlusion cull, and there is no second
  mechanism.** `WindowRow::opaque_run` yields the longest run of source pixels
  that each replace what is beneath them exactly; `compose_row` copies such a
  run into the back buffer with `copy_from_slice` and encodes it with one
  `encode_run`. A copied run has skipped every layer below it — the windows
  beneath, the desktop layer, the root fill — for exactly those columns. It is a
  loop specialisation, not a second blend: *over* with a fully opaque source
  **is** the source.
  - **Sound without trusting a client:** "fully opaque" is read from the source
    pixels (alpha 255, full window opacity, no rounding coverage on the row), so
    a window whose *content* is translucent can never cull what shows through
    it. A window-level `opacity == 255` test would have been wrong.
  - Runs are sought only **within a blur segment**, so a blurred window stays a
    cull barrier and nothing a frost reads is ever skipped. A fade in flight and
    the rows the cursor draws on take the general path, because both change the
    bytes a copy would have written.
  - The condition set is stated once, in `compose_row`'s rustdoc and
    `WindowRow::opaque_run`.
- **B.3 Run-at-a-time encode.** `ChannelOrder::encode_run` sits beside `encode`
  in `lib/display/src/scanout.rs` — **not** `lib/abi`, which cannot name a pixel
  type without closing the cycle `abi → raster → theme/reclaim → abi`. It is
  defined over `encode`, returns the whole pixels written (so a short `out`
  truncates instead of panicking, and a partial trailing group is never
  written), and is not ABI surface. There is no bulk-`memcpy` case: `Pixel`
  carries no layout guarantee to copy through.
- **B.5 Blended pixels are dithered — the one sanctioned output change.** A
  blend into the 8-bit back buffer admits only `256 - a` of the 256 levels
  beneath it, so one fixed rounding stepped a smooth wallpaper into plateaus
  under a translucent window. Every blended pixel now rounds at its own bias
  from `tairix_raster::DitherRow`, resolved once per screen row and indexed by
  screen column.
  - **The bound, stated rather than assumed:** the dither's tile mean is exactly
    `ROUND_NEAREST`, so nothing lightens or darkens, and no pixel moves more
    than one level from the undithered answer.
  - Not a second blend: `div255` *is* `(value + 127) / 255`, so the biased
    divide is the same arithmetic with its rounding point named, and every
    unbiased operator delegates to it. Cost falls only on pixels that were
    already blending; the B.1 copy path pays nothing.
  - **The guarantee is the software path's.** A window's translucent content
    on a free layer is blended by the display engine, dithered only where its
    driver can dither (`plans/GPU.md` decision 10, GD3), a frosted window's
    over its frost's layer (GD4); a window-wide opacity is flattened into an
    opaque layer composited here. A baked layer (resolved through
    `Window::row`) reads the dither at the pixel's *screen* position
    (`plans/FIX-DISPLAY-ACCELERATION.md` D).
- **B.6 A segment is composed a layer at a time, not a pixel at a time.** The
  columns between two copyable runs are one **segment**, composed across its
  whole width as the base fill, the desktop row, each window row back to front,
  then the cursor — each a straight run at a screen column and a constant
  opacity, laid through `blend_span`, which `Surface::blit` also takes. A
  per-pixel `compose_pixel` no longer exists.
  - **What keeps it exact:** a window row is three straight runs (two furniture
    strips and the client's drawable pixels) *except* where the shape cuts it,
    and there `WindowRow::blend_into` keeps the column walk, as does the cursor.
    The dither is read at each pixel's own surface column, so a run split
    anywhere writes what the whole run wrote and a segment boundary that moves
    with a window cannot seam.

---

## Stage C — Repaint the control that changed, not the window

**[C.0–C.3, C.4b, C.4c, C.5, C.7 done; C.4a withdrawn]**

### C.0 One region type, in one place
`tairix_geometry::Region` (`lib/geometry/src/region.rs`) is the one region type;
the WM-private `DamageRegion` is deleted. It holds a pixel set as
pairwise-**disjoint**, band-ordered rectangles in a canonical form, so equal
sets compare equal, no pixel is composited or presented twice, and two far-apart
updates stay two small rectangles instead of collapsing into the box between
them.

- Surface: `new`, `with_budget`, `budget`, `is_empty`, `rects`, `bounds`,
  `clear`, `add`, `subtract`, `clip`, `translate`, `contains`, `intersects`,
  `From<Rect>`. `add`/`subtract`/`clip` are one linear band-stripe merge walk
  over a shared `combine`, whose two buffers are reused so a frame's edits
  allocate once.
- `translate` collapses to the clamped bounding box rather than wrap or drop a
  rectangle when a coordinate would leave `i32` range — over-cover is safe,
  silent loss is not. `with_budget` degrades to the bounding box past its
  rectangle count; `new` stays exact and grows.
- A `contains_rect` and a by-value `clipped` are deliberately **absent**: no
  consumer needs either (invariant 9).
- The compositor consumes it through a **compose plan** rather than
  damage-widening: damage touching a backdrop-blurred window whose frost must be
  recomputed promotes that window's whole screen-clipped rectangle into one plan
  rectangle (overlapping blurred windows merge, because each reads what the
  other wrote) and *subtracts* it from the disjoint residual. The frost sees a
  whole rectangle and cannot seam, while damage elsewhere stays as tight as it
  was marked.

### C.1 A damage sink in `lib/controls`
`lib/controls/src/damage.rs` is the seam: `sink()` hands out a
`Region::with_budget(8)`, and **two guarded writes** decide when a change is
worth reporting, so no family invents its own rule —
`damage::set(field, value, bounds, damage)` for one drawn field, and
`damage::move_mark` for an index-valued mark a container draws on one child at a
time. `RenderInvariant` fields report nothing, exactly as they fail to trip the
render gate. Both writes are **public**, because a host guards its own fields
with them rather than hand-rolling a comparison beside every setter.

- **The budget is 8** because a host pays twice per reported rectangle (re-render
  clipped to it, then present it) and the compositor refuses more than eight
  present round trips per frame, so a ninth could never buy a separate present.
  One routed pointer event produces at most four (child left, child entered, a
  child holding a press, the container's chrome), so an interactive frame stays
  exact while a whole-model refresh degrades to the one box it may as well have
  been.
- **No per-control `last` rect.** A container owns its children's geometry, so
  given a scale and theme it can always name both the rectangle a mark left and
  the one it arrived on (`TitleBar::move_focus` is the worked example). A
  control's *own* bounds moving is a host layout decision, and only the host
  that moved it knows both rectangles. A `last` field would be a second, staler
  copy of the host's layout with no render path reading it (§2.3).
- **Where a report is the host's.** A value the host commits back into a control
  (`Toggle::set_on`, `Slider::set_value`, …) is reported by the owner, which
  holds that control's rectangle at exactly that moment. A mark of the host's
  own that moves between two controls — keyboard focus — is reported by
  `damage::move_mark` over the host's focus field, after which the per-control
  flags are written unconditionally: if the field did not move, no ring moved.
  Focus landing on the host's own chrome maps to `None` and the chrome reports
  itself.
- **Container-mark setters are closed:** `Tabs::set_current`/`set_selected`,
  `Menu::set_current`, `TableHeader::set_sort`, each with an `adopt_*` sibling
  for a rebuild that shares the one admission rule so a rebuild cannot admit a
  mark the interactive path would refuse. `set_selected` sweeps *every* tab and
  reports each whose selection actually changed, because the owner sets each
  tab's initial selection and nothing may assume only one was ever lit.
  `move_mark` is generic over the mark, because a sort carries its direction.
  `ComboBox` adopts internally: every path that moves its menu's highlight while
  the popup is on screen already reports that whole popup.
- Deliberate shapes worth keeping: `ScrollBar` reports its **whole bar**,
  because its awake look is the whole bar, not the part under the pointer; the
  text fields never compare their buffer, so a secret field's characters are
  never copied into a comparison temporary; `cell_shows` is the one definition of
  which breadcrumb cell shows crumb *i*, read by both the render path and the
  report, so an elided ancestor's ring is reported on the ellipsis.

### C.2 Enter/leave hover routing in containers
`Toolbar`, `Panel`, `Rail`, `Decision` and the collection families track the
hovered and armed child and route through the shared `route_pointer` /
`grab_after` policy in `lib/controls/src/paint.rs` — one hit test per event, then
delivery to at most the child left, the child entered, and any child holding a
press. The grab is deliberately *wider* than the child's own latch, because a
container cannot see whether a disabled or denied child caught the press;
over-grabbing only routes further events to a child that ignores them. A
`#[cfg(test)] fan_pointer` oracle keeps the old delivery as the differential
reference.

### C.3 Apps present the rects they changed

A present carries a list of rectangles (`DamageList`), so an app presents what
moved and never the box around it. The decision is shared, not per-app —
`tairix_window::present_damage_list` over `Repaint::{Nothing, Reported, Whole}`, with
`damage_in` clipping a reported client-space rectangle onto the window (the app's
own fail-closed step, since the session refuses one outside the surface).

**The recipe, in this order per app:**

1. **Retain the surface.** Allocating *and zeroing* a window-sized `Surface` per
   present is a whole-window pass in its own right. The surface lives for the
   life of the window.
2. **Clip the draw to the damage**, which is sound *because* the surface is
   retained: every pixel outside the clip is the one already on screen.
   `Surface::with_clip` confines writes centrally (every primitive reaches
   pixels through `row_span_mut`), so no control needs changing.
3. **Convert and present only those rectangles**, each painted under a clip of
   its own. The conversion itself is not the app's to write — it is
   `tairix_display::winframe::encode` (Stage J).

A round that changed the view but reported nothing presents the **whole window**,
not nothing: over-covering costs pixels, under-covering leaves a stale frame,
because the session copies only what a present declares. That safety net is
reachable (a focus step that finds nowhere to move reports nothing yet answers
"changed") and is **not** a licence to under-report.

**Every app landed with the same two-directional proof.** A host test renders
the app before and after every event of a scripted walk over its own controls
and asserts every changed pixel lies inside what that round reported; further
tests hold the *tight* direction (a hover reports exactly the widget entered, a
second sample inside it reports nothing) or the whole thing would pass by
presenting everything. Each app also carries its host-owned reports (a
committed value, a focus mark — C.1).

A model refresh that is not a control round (a clock tick, an animation, new
service data, a resize, a theme change, a first paint) keeps presenting whole,
which is correct and needs no report.

- **`widgets` is the control-tree recipe**, landed exactly as above.
- **`view` and `wallpaper` follow it.** Both hold one window-sized surface for
  the life of the window, reallocated with the frame region on a resize and
  adopted only once the session accepts the re-map. The viewer's engine paints
  into that retained surface — it allocates no intermediate sub-surface — and
  reports the page area and whichever bars moved together whenever the pan or
  zoom changes, which is the one commit its host makes into a control. The chooser reports its gallery marks through
  `damage::move_mark` over the tile rectangles (`Chooser::candidate_rect`), adds
  the preview model and its caption when the selection moves, reports the status
  line when an apply outcome is committed, and — the win peculiar to this app —
  reports the *one square* a thumbnail arriving from the sandbox fills, so
  filling an N-wallpaper grid costs N tiles rather than N whole windows.
- **The one wire-to-geometry conversion is shared.** `tairix_window::pointer_point`
  widens a wire pointer position into the signed geometry the controls hit-test
  in; the seven private copies (two of them identically named `client_point`)
  are deleted.
- **`terminal` reports from a *cell diff*, not from control rounds**, because a
  character grid has no control tree: `render::Screen` retains the surface *and*
  the cells it was last painted from, and `Screen::paint` returns the block that
  differs (widened to whole glyphs, so clobbering a wide glyph's continuation
  cell repaints its lead cell). Two things a diff cannot see for itself are
  explicit `Screen::invalidate` calls: new colours or a new face, and a session
  redraw request. A resize needs no call site — `present_frame` reconciles the
  picture to the `DisplayMode` describing the frame region, so a surface and a
  region of different shapes cannot arise however a resize half-fails. A screen
  effect *is* inherently whole-frame, so an active pass copies the finished
  screen into a reused buffer, runs there and presents whole, leaving the
  retained screen clean; the buffer exists only while an effect is on.
  - Its settings sheet's strip reports on both paths; the sheet's radios,
    sliders and buttons still need the `move_mark` focus report.
- **Translucency and backdrop blur are not passes**, so a see-through frosted
  window types at cell-diff cost too. An opacity a hair below full is invisible
  on screen yet takes the unpremultiply divide path and the compositor's blend
  path for every pixel; the fix is to remove that cliff, never to snap the
  slider to hide it.
- **`files` reports from *marks*, not control rounds**, for the terminal's
  reason: its rows, tiles and rail rows are built afresh from the browser's own
  state each frame, so there is no control to report itself. `sidebar::RailMark`
  (hover, cursor, keyboard focus) and `listing::ViewMark` (focused entry, scroll
  offset) are read before a round and reported after it, resolving back to
  rectangles through the renderer's own geometry — `render::entry_rect`,
  `SidebarView::row_rect`, `render::item_area` — so the reported rectangle and
  the painted one are one fact. The painter is `render_into`, into a surface the
  window owns for its life; the allocating `render` is **deleted**, and the
  session's picker allocates its own. Every other round is `Repaint::Whole` and
  that is the *correct* answer, not a deferral: a listing change, an overlay, a
  toolbar command, a resize, a re-theme each move more than a report could
  describe. The two conclusions merge (`Whole` wins), so a round that reported a
  rectangle *and* replaced the listing still covers the window.
- **`switchboard` already retained its surface and already had the sink** — its
  sections have reported into `damage::sink()` since C.1 — but the sink was
  built inside `Switchboard::on_pointer` and dropped. C.3 hoists it to the
  `Panel`, which is what owns "what is on screen" (the `Presented` record), so
  the report reaches the present. The composition-wide transitions the controls
  cannot describe report their own rectangles (a scroll marks the content
  column, a section change the whole client via the focus sweep, opening or
  dismissing the section list the popup's rect, and a Tasks selection the two
  rows plus the rail it re-states); everything else calls `Panel::repaint_whole`.
  `Switchboard::view_mut` is **deleted**: input routes through the panel.

**The receiver fails closed:** the window server refuses a `DamageRect` outside
the client's surface, the compositor a frame that does not hold every row of it
(`ClientFrame::new`), and what a present marks is clipped to the window's own
client rectangle, so none can reach a neighbouring window.

### C.4 Draw and measure text once

- **C.4a is withdrawn, and measurement is why.** `BitmapFont::for_role` reads
  the theme's spec for the role, scales its size and fills in three fields — no
  lock, no client call, no cache lookup, no allocation — so `role_font()` per
  control paint is arithmetic and hoisting it into a `Faces` table cannot buy
  measurable time. It would also add surface beside the one resolver every
  caller shares (§2.3). Nothing is left of this item.
- **C.4b Text measurement is memoised in `lib/font`**, beside the glyph-bitmap
  `ReclaimCache` it already owns, so text caching has one home. The memo is the
  string's per-character **cumulative advance array**, the single representation
  all three queries read: `text_width` is its last entry, and
  `truncate_to_width`/`elide_to_width` are a `partition_point` over it (sound
  because saturating sums are non-decreasing).
  - **Key:** the face identity `GlyphKey` already uses (family, pixel height,
    weight) plus the text's length and CRC-32C. The text itself lives in the
    *value* and is compared on every hit, because the cache takes its key by
    value (an owned-string key would allocate per lookup) and wipes values but
    merely drops keys (a `Box<str>` key would leave titles and filenames in
    reused heap). A fingerprint clash costs a re-walk, never a wrong width.
  - **Epoch:** the advance-source generation, bumped when the font transport is
    installed. Face and scale are in the *key*, not the epoch, because an epoch
    change empties the whole cache and one frame measures several roles at
    several sizes. **Budget:** the glyph cache's own RAM-derived policy, reused
    verbatim.
  - The monospace path is untouched and pays **no** memo lookup: its advance is
    arithmetic with nothing to save.
- **C.4c A drawn run pays one glyph lookup per character, not two.** A glyph's
  coverage reply carries its own advance, so `draw_text` reads the pen step from
  the bitmap it is about to composite instead of asking the cache again; and
  whether a face is fixed-pitch is a property of the *face*, resolved once per
  run. `draw_text` is one `with_client` borrow over a `draw_on` seam (the shape
  `width_on`/`elision_on` use), which is also what lets a test count lookups on
  its own client. Correctness is proven by counts against a reference walk that
  draws the old way and must produce identical pixels and an identical final pen
  position.
  - **The fixed-pitch and proportional runs are deliberately two written-out
    loops.** A fixed-pitch run must not pay for an advance it discards, and
    sharing one glyph-blitting call gives both runs a closure that returns one,
    which measures worse on *both* faces; a single loop with a per-character
    branch is worse still and regresses the terminal's own path.

### C.5 One shell present per drained batch
`DesktopShell::handle` is split into `apply` (route the event, mutate state) and
`settle` (taskbar `present()`, then `follow_focus`, then `refresh_cursor`).
`handle` remains both, so a single event is unchanged; `pump` runs `apply` per
drained event **in order** and `settle` **once**, and not at all when nothing was
drained. The keyboard drain and the pinboard backdrop menu fold the same way.

Folding is exact rather than merely cheaper because each settled item is
level-triggered: the taskbar `present()` drains a set-like idempotent
per-surface repaint latch; `follow_focus` reconciles the *current* focus and
marks nothing when it already matches; `refresh_cursor` re-runs the shape policy
against the current pointer. No frame is published between samples, so
intermediate values were never observable. A source that faults mid-drain still
settles what it delivered. `mirror_focus`'s conditional second present is
**deleted**, not moved.

### C.6 Tests + docs
Landed with C.0–C.2, C.4 and C.5 (region disjointness/subtract/budget/property
tests against a naive grid model; hover enter/leave reporting exactly two rects
and motion within one control reporting none; the routing differential against
`fan_pointer`; the shell batch producing one taskbar present and one cursor
refresh with the same final state; the docs in
`plans/GUI-CONTROLS-DESIGN.md`, `lib/controls/README.md`, `lib/geometry`'s
rustdoc and `docs/src/desktop/`).

Per app, the two-directional differential proof above landed with its C.3, plus
a whole present asserted for a resize, a theme change, or a round that reported
nothing (`files`: `sidebar_tests.rs` + `listing_tests.rs`; `switchboard`:
`view/mod_tests.rs` + `panel_tests.rs`).

**Acceptance:** a gesture's damaged-pixel counter drops from window-area to
control-area, asserted on deterministic counters rather than on the guest
bracket's mean (C.7 measures both and says why); every existing control and WM
test still passes unchanged.

### C.7 A bar hover repaints the control, not the bar

A.4's first run found the bar escalating *any* hover change to a whole-surface
repaint — 1014 × 40 = 40 560 screen pixels for a control about 40 × 40 — and it
is why A.4's damage bound sits where it does. Both halves of the mechanism are
gone.

**The account is per control, not per surface.** `TaskbarRepaint` no longer
carries five booleans; it carries five `tairix_controls::damage::Repaint`
accounts, each either `Whole` or `Parts(region)` in that surface's own pixels.
`Repaint` is the same type the menu chain already owed its plates, hoisted out
of `userland/gui/session/src/menu.rs` into `lib/controls`'s damage module beside
the sink the rectangles come from, so the desktop's two host-composed surface
families read one definition (§2.2) and `paint_parts` — the clip-per-rectangle
walk both paint through — lives there too.

`Whole` is what a change that re-lays the bar owes: a slot or signal appearing
or going, or a new room for the clock. Every other change owes the controls it
moved — the clock's rectangle for a new reading, the capsule's slot for a new
tray reading, a status signal's slot, the slots whose `AppSlot` changed — and a
change to what no surface draws (the task list, a notification the bar does not
show) owes nothing. A change a *control* reports owes its own rectangles: `track_hover` reports the library
button through the shared guarded write and the application strip through
`damage::move_mark` (the slot the hover left and the slot it arrived on), the
capsule reports its own slot as it always did, and the picker's cell hover joins
them. The reported rectangles are screen rectangles, so each input site routes
them onto the surfaces its controls draw on and restates them in that surface's
pixels — `track_hover` and the capsule's click path to the bar and the readout,
the picker's to its panel. Which surface a report belongs to is answered by the
code that laid the control out, never guessed from geometry; a rectangle outside
the surface names none of its pixels, so a collapsed readout (`Rect::EMPTY`)
owes nothing. An expansion that *flips* still owes the readout whole: a window
appearing or being taken down is not a rectangle on one.

**The present updates the buffer instead of replacing it.** `TaskbarPresenter`
goes through `Compositor::repaint_window` — the seam `present_menu_chain`
already used for a menu plate — so the compositor marks the rectangles painted
rather than the window's whole bounds, which `set_surface` → `mutate` could
never do (a replaced surface is always assumed changed; comparing two whole
buffers costs more than recompositing). One path for all five surfaces, with the
fresh-window branch the only place a surface is allocated. `TaskbarRenderer`'s
five `render_*` entry points became `paint_*`, taking the destination surface
and the rectangles to paint, and laying the whole recipe under each as a clip:
only the writes are withheld, so a scoped repaint lands exactly the pixels a
whole paint would.

**That exactness needed one thing the review caught.** A plate *lays* its
colour rather than compositing it, so an interior pixel is replaced either way
— but a rounded plate's arc pixels are blended by their coverage, and laying
the colour over a pixel that already carries it only mixes it further toward
it, so a corner repainted twice opacifies (measured: α90 → α140 on the second
paint). `damage::paint_parts` therefore clears each rectangle before running
the recipe, which puts it in the state a fresh buffer would be in and makes
re-deriving it the first paint again. `MenuChain`'s own `lay_plate` had been
clearing for exactly this reason; the clear now lives once, in the walk both
paint through, and its plate-level drift is pinned by a `lib/controls` test
that fails without it. Both are asserted by painting the same recipe both ways
and comparing every pixel.

Stage D's invariants are untouched: `repaint_window` marks through
`mark_layer`, so a scoped chrome repaint stales the frosts of the windows
stacked *above* it exactly as a whole-surface one did, and the bar's own
retained field is laid rather than blurred again, so a repaint inside one costs
its own rectangles.

**A refused present keeps what the surface owes.** The presenter holds the
account and takes it per present, putting back whatever it could not draw, so a
heap that refuses a surface's pixels leaves the screen alone *and* is asked
again — where before the latch had already been drained and the surface stayed
stale until something else moved. A window whose extent no longer matches the
layout is repainted whole into a buffer of the new size, since a buffer of the
wrong size has nothing for a partial paint to keep.

#### The measurement

**The gesture, host-side and deterministic** — the same sweep A.4 injects
(launcher to capsule along the bar's centre line, 32 moves), run against a real
`Compositor` at 1920 × 1080 where the bar is 1910 × 48 = 91 680 px, measured
either side of this change on one tree:

| | before | after |
|---|---|---|
| frames composed | 33 | 33 |
| damaged px | 436 822 | 83 268 |
| mean px/frame | 13 237 | **2 523** |
| a sample that moves a hover | 91 840 / 92 000 / 92 000 | **2 584 / 5 007 / 3 351** |
| a sample that moves nothing | 1 856 | 1 856 |
| worst frame (the capsule's readout appearing) | 107 158 | 18 502 |

A sample that changes a control costs 18–35× less, which is the 25× the
arithmetic predicted; a sample that changes nothing costs the cursor's two
rectangles either way, unchanged. This is the gate: a host test asserts no
frame of the gesture recomposes a whole bar's worth of pixels and that the mean
stays under an eighth of one. It fails on the tree before this change with
`sample 0 recomposed 91840 px, a whole bar being 91680`.

**A.4's guest bracket, same board, `virt` at 1024 × 768** (bar 48 672 px),
measured over three runs of the settled gesture: delta frames 31–41, damaged
170 050 – 207 026 px, blur 18 093 – 32 798, dirty rects 59–74, chrome misses 0.
A sample that moves no control costs the cursor's two rectangles, 1 860 px,
and one that crosses a slot a few thousand more — the shape the host sweep
below measures, which is what says the guest and the host agree about what a
hover costs.

**A.4's bound is a ceiling on the window's *total* damage, one screen, and
never a per-frame mean.** Two presses of the fixture's own slot bracket the
sweep, so the window holds the hover and what the desktop's services answer
meanwhile, not a launch. Averaged over a frame count the host chooses, a fixed
cost reads as a small mean on a machine that composed many frames and a large
one on a machine that coalesced them — the same load dependence the frost
bound was reshaped away from. A total has no denominator: holding frames only
coalesces damage, so a loaded host measures less, never more — which is also
why a guest that coalesces the sweep below 17 frames can hide a per-frame cost
from it, and why the per-control claim is gated where it is deterministic,
host-side, too.

**What eroded it.** The embedder fires the launcher's one-shot "shown"
witness after every published frame, and fired it through a mutable borrow of
the popup that latched the whole bar and the whole popup, because the bar
cannot see into a borrow. So every frame dirtied a full-width strip, the next
frame recomposed it, published, and dirtied it again: a desktop that never
settled, spending 48 672 px a frame for as long as the session was up, and
turning a 1 798-px hover sample into 48 982. `Taskbar::report_library_shown` is
the witness's own non-latching route, mirroring `library_routing_mut`; the
launcher's inputs are now handed over by value and compared
(`set_library_catalog` and its siblings), so no borrow of it latches. Landing
with it: arriving icon artwork repainted the desktop layer **whole**, a screen
per delivered batch, where a decode can only change the picture inside the
tiles that draw through it — `Desktop::mark_artwork` scopes it to those cells,
walking the column through the same visitor the paint does, and a batch that
pictures nothing shown costs no frame at all.

**Arriving artwork is adopted per item, not per surface.** The desk answers
which decodes came back (`tairix_icon::Landed`) rather than a bare bool, so
each surface repaints what the batch moved. The two that *store* a picture
compare before they latch: `Taskbar::set_apps` owes the slots whose
`AppSlot` actually changed — nothing at all for the re-derived strip that
matched, which is most of them — and the strip's whole region only when the
slot *count* re-lays every rectangle in it; `set_library_artwork` owes the
tiles whose picture changed, which is what makes resolving every shown program
before every paint free. The pictures with no model change behind them are the
class artwork a bar control with none of its own resolves *as it paints*
(the Library button, a slot with no bundle icon, the account capsule):
`Taskbar::adopt_icon_artwork` asks the batch whether each of those requests
resolves through it and latches that control's rectangle alone. The paint is
the other reader of that set, so a host test renders the bar with and without
the class tier and fails if a pixel moves outside what the adopt named.

#### Tests

- `lib/controls`: `Repaint`'s clean/whole/add/merge/`area` semantics;
  `paint_parts` writing inside its rectangles and nowhere else, skipping a
  rectangle whose corner is not addressable, and a part repainted over an
  earlier paint — a corner among them — landing the pixel a whole paint laid.
  The menu chain's own partial-repaint equivalence test now drives the shared
  walk rather than a hand-rolled copy of it.
- `userland/gui/taskbar`: a hover crossing two slots owing exactly those two;
  a capsule hover owing its own slot on the bar and the readout whole; a bar
  repaint scoped to a hovered control — one over the bar's rounded corner and
  one clear of it — compared pixel for pixel against a whole paint; and the
  seven existing hover assertions rewritten from `TaskbarRepaint::BAR` to the
  controls they name.
- `userland/gui/session`: an account owing one control repainting in place
  (same window id) and marking only that control; a refused present keeping
  what its surface owed; resolving the launcher's programs before a paint
  owing the programs whose picture changed and nothing on the next resolution;
  and the host sweep above.
- `lib/icon`: a landing naming only the decode it answered, at only the side
  it answered; a refusal naming its request like a picture; a landed class
  master naming the request that falls back to it; and a teardown dropping the
  batch it wiped.

#### The launcher

The launcher reports what each change moves, never its whole panel: a hover or
the keyboard's mark the tiles it moves between, a scroll the content column, a
query or a page the content, the sidebar's tabs it moves and the details strip
where what it says changed. It lays itself out once per paint and visits, under
each rectangle, only what reaches it, so a part repainted alone lays exactly
what a whole paint laid there
(`a_part_repainted_alone_lays_exactly_what_the_whole_paint_laid_there`, and its
cascade twin). Its layout stores no rectangle per program: a section is a run of
rows on the shared grid, so a pointer sample visits only the rows in view.

The one repaint that fired on a cadence rather than on a gesture — the
Switchboard tray republishing a reading every couple of seconds, of which a
calm desktop's only moving part is a value line the bar does not draw — was
already gone before this change: the capsule is gated on
`TraySignal::draws_same_capsule` (`docs/src/desktop/taskbar.md`).

---

## Stage D — Make blur cost what it changes

### D.1 Four damage funnels, because the kind of change decides what a frame owes
There is no bare `damage.add` in the compositor. A mutation uses the **narrowest
funnel whose reasoning is exact** — losing a frost costs a re-blur and never a
wrong pixel, so marking too widely is the safe direction, but *needlessly*
widely is the defect this closes:

- `mark(rect)` — a change not confined to a single layer: the root fill, the
  desktop layer, the density or theme every window is drawn with, and
  restacking. Stales every frost it reaches, within the frost's reach of it.
- `mark_layer(id, rect)` — a change confined to one window's own layer (content,
  position, size, shape, furniture). Stales the frosts of windows stacked
  *above* that one only: a frosted window is blended over a blur of the layers
  **below** it, so nothing at or above its own layer is part of its frost.
- `mark_overlay(rect)` — a change no frost can read: the cursor, composed after
  every window. Stales nothing, and is still a composite: the cursor is blended
  into the back buffer like any other layer.
- `mark_scanout(rect)` — the composed pixels are current and only the scan-out
  bytes encoded from them are stale. The screen reveal is the whole of this
  channel: it is applied as a composed pixel is encoded, and the back buffer
  keeps the true composed colour, so a fade step changes what every pixel
  *presents* without changing any pixel. `recompose_damage` encodes these
  rectangles from the back buffer as it stands — no layer, no cursor, no
  frost — after subtracting whatever the composite pass already encoded, so no
  pixel is encoded twice.

A frost reads the windows beneath it composed without their frosts
(`plans/GPU.md` GD8), so no frost recomputed reaches another, and what a change
marks of a frost is the blur's reach of it, never the window's whole rectangle.

### D.2 The blur is retained as a field
`userland/gui/wm/src/frost.rs`: `FrostField` — the blur over a screen rectangle
holding the window's, unmixed, the part of it that is stale, and the physical
radius — in a `ReclaimCache` keyed by `WindowId`, built by `frost_cache` from
`lib/reclaim`'s shared `stacked_ui_cache` policy. A field is a *whole window's*
rectangle or more, so unlike furniture a stack of overlapping ones can want
more than the ceiling holds; the ceiling is a bound on what the desktop may
retain, not a claim that no more can be wanted, and D.13 is how a frame chooses
which of them to retain.

- **What it is a function of.** The windows beneath, composed without their
  frosts, and the radius: not where the window lies, its shape, or any other
  frost (`plans/GPU.md` GD8). The frost is laid from it — copied where the shape
  covers fully, mixed at the corners — so a move, a resize or a shape change
  inside the field blurs nothing.
- **Epoch: `(scale, screen extent)`, deliberately not the theme.** A palette
  change repaints the layers below and marks them, which stales the fields that
  read them. The epoch is what stops a superseded field staying *charged*.
  `set_backdrop_blur(_, 0)` releases the entry outright.
- **Fitted once per frame, before the pass, for every frost the frame shows.**
  `prepare_fields` shifts a field in place across its margin, regrows one around
  a resized window keeping what it held, or makes one, so the pass writes fields
  only in place (`ReclaimCache::renew`) and no admission mid-pass can evict a
  field the pass is using. That fitting is the frost's one counted lookup a
  frame (`ReclaimCache::find`), so a field every frame shows records a hit and
  stays recent; `find` never enforces the pressure band — the frame enforces it
  once, before the pass. A frost the frame does not show — untouched, or
  touched only beneath the interiors of frosts above — is neither looked up nor
  given a field. The session registers this ledger with the process cache
  report, so the hit ratio is what `sysmon`'s reclaim page renders.
- **The stale region is held to a budget** (`FROST_BANDS` rectangles): past it
  it grows to its bounding box, which costs a blur and never a wrong pixel. Its
  heap is charged as a fixed allowance in every field's payload, so the charge
  stays fixed while the region changes and `renew` can hold it to that.

### D.3 Cheaper, bit-identical blur arithmetic
The divisor is constant for a whole pass (replicated edges keep it at
`2·radius + 1`), so it is resolved once into a fixed-point `Reciprocal` instead
of four integer divides per pixel per pass. It is *exactly* the divide, not an
approximation: the rustdoc carries the proof, and the cutoff (`count <= 65536`)
is where the proof stops holding rather than a comfortable guess — above it the
divide stays. The output slot and the two samples the sliding window trades are
each monotone along the line, so all three are strided iterators bounds-checked
**once per line**. No indexing, no `unwrap`, no panic path.

### D.4 Tests + docs
The blur is asserted byte-identical to a **naive `O(area·radius)` reference** in
the test file over a spread of shapes and radii (1×N, N×1, radius 0, radius
wider than the region); the reciprocal's exactness condition is checked for every
count in range, that the cutoff is where it breaks, and against a written-out
divide oracle over every reachable sum at desktop radii; a blur written into a
field and mixed back is the one-pass frost to the bit. The frost cache is proven
by composing one scene three ways — reusing fields, blurring afresh, and
retaining nothing — byte-identical in the scan-out frame *and* the back buffer
across ~30 mutations, a frost is held pixel for pixel to a naive reference of
its definition before and after a drag, and the counter assertions cover each
funnel, the ceiling and mild-pressure trim, and teardown. Docs: `lib/raster/README.md`, the `Reciprocal`
and `blur_span` rustdoc, `userland/gui/wm/README.md`, `frost.rs`'s module docs,
`docs/src/desktop/wm.md` (*Retained backdrops*), and `plans/SMARTRAM.md`.

### D.5 The frost is blurred at half resolution
A window's frost — retained in its field or drawn where it lies — is blurred on
**cells**: the backdrop averaged two by two on a grid anchored at the screen's
top-left, box-blurred by `⌊radius/2⌋`, and each pixel spread back from the two
cells nearest its centre along each axis, weighted three to one
(`Surface::blur_halved_from`, `Surface::frost_halved_from`). The User approved
the change of output on a visual comparison at the window radius. A control's
in-place frost (`Surface::frost_region`) stays at full resolution: it is drawn
once a repaint, not once a frame.

- **The spread is a stencil.** Each cell is taken between its two rows and laid
  into a slot for each pixel it covers, so every pixel is a quarter of the slot
  before, half its own and a quarter of the slot after — the three-to-one
  bilinear, bit for bit — over plain `u16` lanes stencilled into bytes. Built
  as pixels the same arithmetic would not vectorise, and cost four times as
  much.
- **The reach is `2·⌊radius/2⌋ + 2`** (`halved_reach`): what a frost reads past
  what it writes, and so what a change beneath stales of a field and marks of a
  frost. A radius that scales to nothing is the backdrop itself, retained or
  not.
- **The cells of bands side by side overlap** by a cell or two at a seam, so
  the banded blur beneath takes overlapping bands, its strip holding a row of
  every band: a strip row it could not fit was left unwritten.
- **What it costs.** On the host (Core Ultra 7 165H, one thread, a screen-sized
  plane), against the full-resolution field blur it replaced: a
  Switchboard-sized field at the window radius 3.30 ms → 1.32 ms, at the chrome
  radius 2.99 → 1.24, the whole screen 12.3 → 4.8, and a margin slab
  1014×43 0.575 → 0.195 and 43×560 0.218 → 0.113. A window-sized mixed frost
  (`blur` bench, which fits in cache) is 2.9 ns/px against `frost_region`'s 3.2,
  most of it the coverage mix both share.
- **What it changes.** On photographs, the window radius keeps 98% of pixels
  within a level of the full-resolution blur and is at most 12 off at the
  hardest edges; the chrome radius, 7, keeps two thirds within a level and is
  at most 26 off.

Tests: `halved_tests` holds every shape, radius, band split, field placement,
rectangle anchor and runner to `halved_reference`, the definition spelled
plainly (behind `test-util`); bounds what a frost reads and what a change
reaches by the reach; proves a frost mixed back is its field mixed back, a
radius of zero the backdrop, and a reserved scratch never grown. The window
manager's frost tests hold every way of reaching a frost to the same
reference.

### D.6 The vertical pass is not width-sensitive — measured, refuted, closed
The vertical pass walks columns with `stride = width`, which suggested a wide
region re-streams its whole buffer once per column and would want a cache-blocked
column pass. **Measurement says it does not.** The equal-area aspect sweep in
`cargo xtask bench --filter blur` is what settles it: at a constant area,
flipping the aspect ratio 25:1 changes nothing outside run-to-run noise, and at
screen size the *widest* shape is consistently the *fastest* of the three.

| shape | px | ns/px |
|---|---|---|
| 2400x96 | 230 400 | 11.66 |
| 640x360 | 230 400 | 11.31 |
| 96x2400 | 230 400 | 11.62 |
| 7680x270 | 2 073 600 | 12.82 |
| 1920x1080 | 2 073 600 | 13.02 |
| 270x7680 | 2 073 600 | 12.15 |

(`--iters 32 --rounds 9`, `tairix-raster` at `opt-level = 3` per A.1, Core Ultra
7 165H, ~2 MiB L2 per core and 24 MiB L3. The ordering held over four runs.)

Sixteen pixels share a 64-byte cache line, so the pass traverses the buffer
`width / 16` times in address order rather than once per column, and a hardware
prefetcher absorbs that; the ~13% step from the small area to the large one is
the working set outgrowing L2 and falls on all three shapes alike. A
cache-blocked column variant is therefore **not** Stage F work — it would be
complexity for no measurable gain (§2.3). Reopen only against a contrary
measurement on a target with materially less cache.

### D.7 A mutation that changes nothing marks nothing
`mutate_frame` — which all nine frame mutations run through — hands the mutation
a `damage::sink()`, marks exactly the rectangles it reported over that window's
layer, and releases the window's retained chrome **only when something was
reported**. So a refused mutation (an undecorated or non-resizable
`toggle_window_size`, a failed reallocation, a retitle to the label already
there) costs no furniture re-render, and `frame_pointer`/`frame_key` mark what
the furniture reported rather than all four bands. No caller computes a band or
invalidates a cache entry of its own.

- `raise`/`lower` on a family already at the end it is being moved to, and
  `follow_focus`/`set_window_title` re-asserting what is already shown, each
  early-out. The activation rule has a single definition
  (`window::activation_for`) shared by the setter and the
  `frame_activation_changes` query, so the guard and the mutation cannot drift.
- The `InputRouter` consequently carries no damage region at all — repainting is
  the compositor's, at the point the frame is mutated — and the resize grabber it
  drives as a gesture engine reports into a sink behind `ResizeGrab::gesture`.

### D.8 A frosted window that moves blurs only what its field lacks
A moved window's backdrop does not move, and its field is a function of that
backdrop alone, so wherever the window lies inside the field its frost is laid
without a blur. A window's first move gives its field a margin of the blur's
radius about its rectangle (`FrostField::wanted`); a move past it shifts the
field in place (`FrostField::shift_to`), keeping what it holds, and only the
slab entered is blurred — at most what a sample's border blur cost before the
field existed, once per margin crossed. A field far larger than its window is
regrown around it, keeping what it held (`FrostField::regrown`). The ring is
blurred a slab at a time, because a band costs its lines' priming as well as
its area. Measured against the border-per-sample design on the Switchboard drag,
`plans/GPU.md` §7.1.

`Surface::blur_halved_from` is the raster half: the blur of bands of the
screen, unmixed, into a surface placed anywhere over the plane, and
`Surface::mix_from` the shape-weighted mix of it back; together they write
exactly what `Surface::frost_halved_from` writes in one pass. Two invariants a
future change must keep:

- **Every band's horizontal pass is taken before any band is laid.** A band's
  neighbourhood reaches into the bands beside it, and what it must read there
  is the backdrop, not the blur of it.
- **`blur_span` confines its source to the line before walking it.** The walk
  reads a clamped edge by letting a strided iterator run out, which breaks the
  moment several bands share one max-sized scratch — a band then reads a
  neighbour's pixels as its replicated edge.

**The layers a frost covers are not composed.** A frost writes its interior —
where the shape covers fully — over whatever is beneath it, so a frame composes
below a frosted window only at its corners and past its edges, as the disjoint
rectangles `Region::subtract` gives. Where a blur is needed its backdrop is
composed into the frost plane, unfrosted, over the blur's reach.

### D.9 A window translucent as a whole with no blur retains nothing
A blur of radius zero is the backdrop as composed, which a frost's backdrop no
longer is (GD8), so a window with a whole-window opacity and no blur composes
through the blend path every frame. Nothing in the desktop draws one: the
library popup that fades is frosted too, and an application cannot set a
window-wide opacity. On a layer engine such a window is flattened.

### D.10 A window and the menu it owns are one thing to restack
`Window` carries `parent: Option<WindowId>` — the window it is a *transient* of.
`Compositor::add_transient_window(parent, origin, surface)` records it and
inserts the popup directly above its owner and any transient already there,
refusing an unknown owner (fail closed). `raise` and `lower` move the **family**
— owner immediately below its transients — whichever member is named, through
one private `restack_family`, so nothing can be raised between the two: the
invariant a per-frame re-assert used to protect is now held by construction. A
family already at the end it is being moved to is left completely alone (the
settled check is a count and two slice reads, and allocates nothing).
`SessionWindows::keep_popups_stacked` is **deleted**;
`DesktopShell::open_popup_window` takes the owner and returns `Option`; and
`Compositor::remove` clears the transient link of anything the removed window
owned, so no stale link outlives a window.

A deliberate behaviour change comes with it, and is an improvement: the old
two-`raise` idiom pinned an owner topmost for as long as its menu lived. The
family restack keeps the pair glued without pinning it.

**The app half.** `ContextMenu::outcome` reads the region `lib/controls`' `Menu`
fills, answering `Ignored` when nothing was reported, so a sample inside the
highlighted row costs no render, no frame copy and no present, while crossing
into another row still repaints. `Settings::on_pointer` has the same boundary
fixed the same way. A round that reported *something* still repaints the whole
plate, deliberately: a change the sheet composes above its controls (a switched
tab's body) is wider than the rectangle the control that caused it reports.
Per-rectangle *presenting* of a plate needs a retained overlay surface and
belongs with E.2's rect-list present.

### D.11 The desktop layer repaints the icons that changed, not the screen
The desktop layer is the **bottom** of the stack, so marking all of it
recomposites every window above it and drops every frosted backdrop over it.
`set_focused`, `press`, `context_press` and `key` each take a
`tairix_geometry::Region` sink rather than answering a redraw flag, and add the
*rectangle* of every icon whose appearance changed — old selection and new, the
selected icon whose focus ring appeared or disappeared. A pointer over an icon
changes nothing about it (`plans/PINBOARD.md` §4), so motion adds nothing. One
private
`Desktop::mark_icon` spells that rule once, and `IconTile::render` draws strictly
inside the icon's rectangle, so it is the whole of repainting the icon. A gesture that
changes nothing visible adds nothing and composes **no frame**.

`Compositor::repaint_desktop(area, paint)` hands the painter the rectangles of
`area` clipped to the layer and marks exactly those; a freshly allocated layer is
still painted whole, holding no pixels a partial paint could preserve.
`DesktopShell::present_desktop_area` paints each rectangle under a narrowed
surface clip, and `present_desktop` is now the whole-screen case of the same call
— kept for the changes that genuinely alter the whole layer: bring-up, a new
wallpaper, a theme switch and adopted settings. A re-list reports icons like any
other change (`Desktop::relist_into`): an icon still listed stands where it
stood, so the icons are compared by name. So does text drawn provisionally landing
(`DesktopShell::present_desktop_text`): the names are the layer's only text and
each is drawn inside its own tile, so a landing owes the shown icons — repainting
the layer whole for it recomposed the screen and every frost above it each time
the font service answered.

**A latent rendering defect closed with it:** the painter used to skip the
backdrop fill when the wallpaper surface was screen-sized, but `lib/sandbox`
leaves a letterboxed or centred placement's margins *fully transparent* on
purpose, so those margins showed the root fill on the first paint and stale
pixels afterwards. The backdrop colour is now laid down first and the wallpaper
composited over it, which is also what makes a partial repaint total.

### D.12 A restack marks where it crossed, not what it moved
**Reordering two windows that do not overlap changes no pixel** — nothing is
drawn differently and no frost sees a different backdrop, so there is nothing to
mark. `restack_family` asks `crossed_footprints` for the windows the family actually
swaps sides with (those above it when moving to the front, below it when moving
to the back, visible only) and marks each moved member's bounds **intersected**
with each of them. Windows on the far side keep their relative order with the
family and so see exactly the stack they always did.

This matters because the taskbar sits above every application window, so an app
is essentially never frontmost: the raise that brings a family forward always
crosses the bar, and the bar's own `keep_topmost` re-assert crosses back. Both
crossings used to mark a large translucent window in full and drop its frost.

---

### D.13 Retention is rationed, front to back; a blur never is
A field is a whole window's rectangle or more and stacked frosted windows all
read the same pixels, so `n` of them want `n` screenfuls of retention against a budget
that may hold far fewer. Granting retention one window at a time — "does one
more fit?" — answers *yes* for every window in such a stack, so each frame
would blur one, evict another and re-blur it the next.

**The bound.** `Compositor::grant_backdrops` spends the cache's live ceiling from
the **front** of the stack, once per frame, before the frame takes its damage
and before the band is enforced, and what it reaches is **retained**
(`Window::is_retained`). Enforcing first would evict the least recently looked
at, which can be the one frost the ration then keeps; the session's
`trim_frost` settles the ration first for the same reason.

- `ReclaimCache::holds(entries, payload)` weighs the whole set being chosen
  against the live band's ceiling, rather than one entry against what is charged.
- **The ceiling is spent a tier at a time** (`FrostTier`), front to back within
  each: blurred desktop chrome (`!Window::is_app_presented` — the taskbar, a
  session dialog, the lock screen), then blurred application windows. Chrome is
  permanently on screen, yet deliberately not pinned topmost, so weighed in one
  sweep it kept its retention only while the applications left a bar-sized
  slice over.
- The ceiling is the machine's share of its memory, never below one screenful
  (`tairix_reclaim::stacked_ui_cache`, fed the session's `memory_total`); mild
  and moderate pressure take it back to one screenful, severe to the shared
  reserve. Because the frame never over-commits, nothing is admitted only to be
  evicted (asserted).

**Frosting is not rationed.** Every visible blurred window is frosted
(`Window::is_frosted`) every frame it shows: the cache is an accelerator, never
a condition of drawing the blur. Neither answer changes a pixel, so a change of
the ration's mind marks nothing; a window that loses retention gives its entry
back at once.

**An unretained frost is blurred where it is drawn.** Its frost on screen is
right wherever the frame leaves it alone, because a change beneath marks
exactly what it stales, so only the part of the damage the frosts above leave
seen (`seen_through`) is blurred: its backdrop composed into the frost plane,
unfrosted, over the blur's reach, then mixed into the back buffer. A frost
hidden beneath the interiors of frosts above is left out — they read nothing
beneath them — and the frame asks nothing of it.

**What it costs, asserted.** With nothing retained at all, the D.4 sweep composes
every one of its mutations to the same bytes as the retaining compositor. On
the cascade, a cell repainted in the front window blurs **0** px and recomposes
under 4 000. With the Switchboard dragged over a Settings window pressure would
not retain, every frame equals the one a machine retaining both draws and
recomposes exactly as many pixels, and a cursor sample over the unretained glass
blurs at most 64 px. A change beneath a deep stack of unretained glass blurs
every pane above it again over the reach of the change.

### D.14 A frost's working memory is reserved
A frost grown on demand is one a machine short of memory refuses, so nothing a
frost needs is allocated on the frame path. `Compositor::frost_plane` — a
screenful — and the `BlurScratch` (`reserve`, for the output, `FROST_BANDS`
bands and the installed runner) are allocated with the back buffer, and a mode
the compositor cannot reserve them for is refused like one it cannot allocate a
back buffer for. A runner the scratch could not be reserved for spreads a frost
across fewer participants; it never fails one.

A frost reads its backdrop from the plane, averages it into the scratch's
plane of cells, writes the cells' horizontal pass there, and runs their vertical
pass in strips of a quarter of the reserved height, each column piece carrying
its running sums from strip to strip; the spread takes a line of lanes per
participant. Nothing it holds grows with a frost's area, whether it is mixed
into the destination (`Surface::frost_halved_from`) or written into a field
(`Surface::blur_halved_from`), and `reserve_halved` sizes all of it once for the
output and the runner.

## Stage E — One present per frame, and a frame deadline

Touches the display wire protocol, so it must be one evolution with
`plans/FIX-DISPLAY-ACCELERATION.md` Stage B, not a second shape (§2.2, §2.13).

### E.1 Keep the damage region disjoint
The damage region is `tairix_geometry::Region`, whose rectangles are disjoint and
band-canonical, so a scattered frame stays scattered rather than coalescing to
unions. E.2 carries that to the driver.

### E.2 One present per frame, carrying a list of rects
A frame is presented **once**, naming every disjoint rectangle it changed.
`Display::present(id, &[DamageRect])` is the one damage-aware present — there
is no per-rectangle entry point beside it — and the `DISPLAY_ENDPOINT` `Present`
request carries a fixed-width, self-validating `DamageList` of up to
`MAX_DAMAGE_RECTS` rectangles, the one wire shape
`plans/FIX-DISPLAY-ACCELERATION.md` Stage B extends. The invariants later work
must keep:

- **The ring rotates once per frame.** `RemoteDisplay` holds each frame's
  outstanding damage as a disjoint `Region`, so a buffer catching up copies the
  rectangles it missed rather than one box spanning them. The region's budget is
  *derived* — ring depth × `MAX_DAMAGE_RECTS` — so a double-buffered desktop's
  scattered catch-up never degrades to that box. A buffer is still wholly
  current after its present, which is what lets a driver scan it out in full.
- **Covering the screen and spanning it are different questions.**
  `tairix_display::damage_list` is the single place that chooses between the
  rectangle list, its bounding box (past the bound) and the whole-frame present.
  Two far-apart corners span the screen while changing a few dozen pixels.
- **The whole list is validated before any pixel is blitted**
  (`DamageRect::validate_list`), so a bad rectangle refuses the present rather
  than leaving the ones before it on screen.
- **`MAX_DAMAGE_RECTS` is a format bound (§24.4), not a capacity**: it is what
  one fixed-width request carries, and a producer holding more rectangles
  presents their bounding box. There is no *per-call* rectangle limit to
  reintroduce — a frame publishes once, so no cost model trades rectangles
  against round trips.

### E.3 One-shot frame pacing in the session
The session composites at most once per frame period however many wakes fed it.
`FramePacer` (`userland/gui/session/src/pace.rs`) is the whole policy: the run
loop asks `admit(now_ns, Compositor::has_damage())` at each of its two present
sites, damage accumulates in the compositor between deadlines, and a held frame
shortens the park through the same `park_within` fold the clock, the reveal, the
lock and the frame report use — so a desktop with nothing held arms nothing
(§17.1, §2.23). The invariants later work must keep:

- **Latency is paid only where a frame would have been wasted.** A frame whose
  period has elapsed is admitted on the wake that produced it, so a click, a
  keystroke, and every interaction slower than the display cost nothing. Only a
  producer outrunning the screen is held.
- **The period is the output's own.** One frame of the rate the display
  service states for the output (`RefreshRate`, E.5), held by the compositor
  and handed to the pacer and every animated surface alike, so there is no
  second frame-period constant and an animated surface is never woken for a
  frame the pacer would refuse. A display that flips paces by its latch.
- **`admit` holds only what is not yet due**, so the deadline it arms is never
  zero-length and the loop cannot spin between a refusal and its frame.
- **An undamaged frame is never held and never starts the period.** Presenting
  one moves nothing and is what re-reads the counters as idle for A.3's report;
  holding it would suppress that reading and starting the period would put the
  next real frame behind a frame that changed no pixels.
- **The compositor owns the damage, the pacer only the clock**
  (`Compositor::has_damage` is the one answer to whether a composite would
  recompose a pixel), and a clock that jumped backwards admits rather than
  freezing the screen for the length of the jump.
- **The clock reads the wall clock only when its minute is due**
  (`SessionClock::is_due`, the deadline its park is shortened to), so a wake for
  anything else costs no read; a wall-clock step reaches the bar at the next
  minute.
- **The departure fade is deliberately unpaced**: it runs on its own timed park
  with the seat still held, because it is the last thing the session draws and
  must complete before the screen is handed on.

### E.4 Tests + docs
The present-side tests and docs landed with E.2 (one transport call per frame
however scattered; a rectangle-sized catch-up copy; the existing double-buffer
tests unchanged). E.3's are `userland/gui/session/src/pace_tests.rs`: a flood
inside one period costing one composite and a sustained flood no more than one
per period; an idle session and every undamaged frame arming nothing; a held
frame arming exactly the time left and never a zero-length deadline (asserted on
the park value, not on timing); an animation's cadence frames never deferred;
and the clock-jump and long-background paths admitting rather than stalling.
Beside the frame-cost tests, sixteen pointer samples pumped through the real
shell and compositor inside one period — each moving the cursor, so each really
does damage the screen — composite nothing until that deadline.

**Acceptance:** CPU at idle unchanged from parked — the pacer folds
`NO_TIMEOUT_NS` through untouched whenever nothing is held.

### E.5 Frames paced at the output's own refresh

A fixed sixtieth of a second is wrong for every output that is not exactly
60 Hz: content paced at 60 on a 75 or 144 Hz scan-out repeats a frame every few
refreshes, which is judder exactly where it shows — a drag. The period is the
output's, and the invariants later work must keep:

- **The rate is the driver's to state, with the mode, and only it can.**
  `Display::refresh` answers the rate the output scans at
  (`tairix_abi::driver::display::RefreshRate`, millihertz), or none when the
  device states none; it moves across `service_events` exactly as `output` does.
  The display protocol's `Query` reply carries it beside the mode, and a change
  of either is a `DisplayOutput` notice. A refresh is **not** part of
  `DisplayMode`: that type is a frame layout (and a window's), and a rate change
  must not read as a mode move that rebuilds every buffer.
- **Where it comes from.** `gpu_virtio` reads the EDID timing that matches the
  scan-out's size, preferring the preferred timing, on bring-up and on every
  display-change event (QEMU writes the host display's rate there).
  `bcm2711_hvs` states the timing of the output its surface is shaped for. The
  firmware framebuffer and VESA state none: firmware hands over no timing.
- **One assumed rate, defined once.** Where the output states none the period
  is `RefreshRate::ASSUMED` (60 Hz), the one definition every consumer falls
  back to; nothing else spells a frame period to pace by. A frame *budget* —
  what one may cost, such as WinterSun's 60 Hz baseline — is not a cadence.
- **A rate is validated, not trusted.** The wire refuses a rate outside
  `RefreshRate::MIN_MHZ..=RefreshRate::MAX_MHZ` (a fixed format bound, not a
  capacity), so a hostile or broken driver cannot set the desktop spinning at a
  nanosecond period or stalling at a minute.
- **One holder, handed to every clock.** The compositor holds the output's
  rate (`Compositor::refresh_rate`); the pacer and every animated surface are
  handed it per call (`Timeline::next_frame_in`, `Fade`, the pointer aids, the
  lock and credential sheets), so a rate that changes is followed at the next
  frame and no second copy can drift. A flipping display (E,
  `FIX-DISPLAY-ACCELERATION` E) is still paced by its latch; the rate then
  governs only the animation cadence.
- **A cadence capped below the refresh stands whole frames.** A scene draws at
  most thirty frames a second and a terminal effect twenty, each on the fewest
  whole display frames that hold it there (`tairix_theme::motion::whole_frames_ns`,
  `SceneClock::frame_on`), so it lands on the display's cadence instead of
  beating against it. A serve loop's slice of inline work is half a frame
  (`work_slice_ns`), the ray tracer's and the file manager's alike.
- **Applications are told it.** `DesktopInfo` carries the rate the desktop
  composes at, `tairix_window::Desktop::refresh` is what an application
  animates by, and a rate that changes alone republishes the desktop.
- **WinterSun paces by the output and budgets by its baseline.** Its frames
  fall due one display frame apart (`pacing::Cadence`), while the budget its
  governor sheds detail against stays the 60 Hz baseline `plans/WINTERSUN.md`
  states, so a faster output is given more frames, never less detail.
- **Rate, not phase.** A device with no vertical-blank event (virtio-gpu, the
  framebuffers) is paced at the right rate with no knowledge of the phase.

### E.6 The cursor moves with the frame while a gesture carries a window

The cursor plane is moved on every drained input batch, ahead of any frame,
which is right for a plain pointer move — it presents nothing — and wrong while
the pointer *carries* something: the plane then runs ahead of the window it is
dragging by however long the frame takes, which reads as the window lagging the
hand.

- While a move or resize gesture holds a window, or a drag carries a plate, the
  plane is moved by the frame's present, **after** the frame is handed to the
  display, so both show from the same scan-out. `Compositor::present` routes the
  pointer (shape and plane-versus-frame) before composing, as ever, and moves
  the plane after the frame is sent.
- A batch that leaves nothing to draw still moves the plane at once, so a
  gesture pinned against the screen edge never freezes the pointer.
- Outside a gesture nothing changes: the plane follows the hand between frames.
- The session decides per batch: it moves the plane between frames unless the
  pointer carried something at any point of the batch the seat drain served
  (`SeatWake::Served`'s `carried`, so a batch whose release ends the gesture
  still takes its last move with the frame) and a frame is owed. Routing
  records where the plane is due, a new shape shown where the old one stood,
  and `move_plane` takes it there; a move the plane refuses hands the pointer
  back to the frame.
- A display engine that latches presents (the Pi 4 HVS) rewrites a pointer
  moved while a present waits in the list that present latches alone, so the
  move reaches the screen with that frame.

---

## Stage F — CPU-dispatched raster kernels (`lib/cpuops`)

This is the honest answer to "can CPU feature detection help?": yes, and it is
the *last* 20%. It may not land before B–C.

### F.0 The axis is the capability one
The raster families select on the **capability** axis (`ByPriority`), never by
measurement, and are therefore not waiting on the userland-measurement design
that blocks `ByBenchmark`. The reasoning and the per-target state live in
`plans/FIX-HARDWARE-FEATURES.md` P3c, which is where that plan now records them;
a packed-SIMD premultiplied `over` is unconditionally faster and bit-identical
when the vector form rounds identically, so nothing varies by microarchitecture
for a benchmark to decide.

`lib/rt`'s startup already delivers the kernel-folded common `CpuFeatureSet`
(`cpu_features()`) and `lib/cpuops` is a plain `lib/*` crate with no kernel edge,
so selection works with no kernel mechanism and no ABI change.

### F.1 Make the loops vectorisable before reaching for intrinsics

It was most of the win, and **not** because anything vectorised. Two things
stood between the per-pixel arithmetic and the optimiser, and both were in the
source rather than in the ISA:

- **A per-pixel operator that is an out-of-line call is not an operator.**
  `lib/raster`'s leaf arithmetic (`div255_biased`, `Pixel::over_biased`,
  `scale_alpha_biased`, `premultiply`/`unpremultiply`, `mix`,
  `DitherRow::bias`) carried no `#[inline]`, and the desktop's userland crates
  are built with many codegen units and no LTO in the profile the debug image
  and `cargo xtask bench` both use. Every blended pixel therefore paid **two
  indirect calls** — `scale_alpha_biased` then `over_biased` — with nothing
  around them the optimiser could touch. A1's per-package `opt-level = 3` could
  not buy this; only the attribute can.
- **A `RangeFrom` counter in the inner loop is a panic branch.**
  `zip(first_x..)` is an *unbounded* range, so its `Step::forward` is checked
  and carries a panic edge through every iteration, which stops the loop being
  vectorised or unrolled at all. The fix is invariant 4's: hoist it.
  A crate-private `DitherRow::tile_at` resolves the eight biases of a span's
  own first column once — eight is the pattern's period — and `blend_span`
  walks whole eight-pixel tiles and then the remainder, deriving no surface
  column. A
  bounded `Range` alone would have removed the panic edge; the tile is worth a
  further 1.28× on top of it, measured, which is why it is the shape that
  landed. `dither_tiles` is the same walk for the paints whose source is one
  colour rather than a second span (a translucent plate, a wash).

Splitting cannot seam: a pixel takes the bias of its own surface column either
way, and a remainder begins a whole number of periods along. The existing
per-pixel differential oracles (`color_tests`' `pixel_by_pixel`, `tests.rs`'
`reference_round_rect`) hold, plus every length across the tile boundary at
every phase and `tile_at` against `bias`.

**Measured** — one whole-suite `cargo xtask bench` run at the defaults either
side of the change (Core Ultra 7 165H), because a single-family run and a
whole-suite run do not sit at the same thermal or cache state and only like may
be compared with like. The small cases are omitted: their spread swamps the
effect at the default budget (A.2). The families this change does not touch are
the **control** on that spread — `box_blur` moved −5%, `resample` −4% and
`text_width` −5% between the two runs, so a figure below is meaningful only
because every one of them is far outside that band.

| case (ns/px) | before | after | ratio |
|---|---|---|---|
| `blit` opaque 1280x800 | 1.96 | **0.90** | 2.17× |
| `blit` translucent 1280x800 | 3.87 | **3.20** | 1.21× |
| `round-rect` 400x240 r16 | 3.66 | **2.19** | 1.67× |
| `round-rect` 1280x64 r24 | 3.89 | **2.42** | 1.61× |
| `text` draw proportional row | 3.11 | **2.35** | 1.32× |
| `text` draw monospace row | 2.84 | **2.16** | 1.31× |
| `blur` frost_region 640x360 r12 | 15.06 | **12.70** | 1.19× |
| `composite` full screen, opaque | 0.81 | **0.52** | 1.56× |
| `composite` full screen, translucent | 7.69 | **5.69** | 1.35× |
| `composite` full screen, backdrop blur | 22.24 | **19.07** | 1.17× |
| `composite` drag, translucent | 8.95 | **6.80** | 1.32× |
| `composite` drag, backdrop blur | 12.19 | **9.76** | 1.25× |

The 1.28× the tile is worth over a merely-bounded range, and the two refutations
below, were each measured as a single-family pair against its own baseline in
that same form, so they are self-consistent even though their absolute figures
are a per-family run's.

Two follow-on facts the measurement settled, both **measured and refuted**, so
a later change does not re-derive them:

- **The blur's window arithmetic does not vectorise, and restructuring it for
  lanes buys nothing.** `Sum`'s four channels were rewritten as a `[u32; 4]`
  with the divisor decision hoisted off the per-channel path — the shape a
  packed `uqadd`/`uqsub` would need. `box_blur` did not move (11.29 → 11.28
  ns/px at r12), and the emitted code carries **no** vector register on either
  the host *or* aarch64: the `u32`→`u64` reciprocal multiply per
  channel is what neither NEON nor SSE2 has an instruction for. Reverted rather
  than kept as complexity a measurement does not support. A packed blur is F.2
  intrinsics work, not an F.1 source shape.
- **`resample`'s cost is the `i64` multiply-accumulate, not its divisions.**
  An opaque fast path naming the constant divisor (the `factor == 255` idiom)
  moved `1920x1080 -> 1280x800` from 19.45 to 18.96 ns/px — inside the noise
  for a megapixel case — so the three variable divides are not the bottleneck.
  The accumulators genuinely need 64 bits (four cubic taps of `weight × alpha ×
  channel` overflow `i32`), and neither NEON nor SSE2 has a 64-bit multiply, so
  no source shape makes this pass vectorise. Narrowing the weight scale would
  change the output and is therefore a rendering decision (invariant 2), not an
  optimisation. Reverted.

`lib/display`'s per-pixel channel-order codecs (`ChannelOrder::encode`,
`ChannelOrder::decode`) are `#[inline]` for the same reason, so the
window-frame codec every application present takes makes no out-of-line call
per pixel across its crate's module boundary.

Also, and separately: the `encode` bench family
re-implemented the encode loop inside the harness instead of calling
`ChannelOrder::encode_run`, against A.2's own rule that a family measures the
production entry point. It now calls `encode_run`, which reports **0.031**
ns/px for the matching channel order (LLVM lowers it to a bulk copy on its own,
exactly as B.3's rustdoc predicted "would buy nothing") and 0.132 for the
shuffled one — against the 0.92 the harness was attributing to it. F.3's item 5
is therefore **closed with nothing to do**.

### F.2 Candidates, following `lib/pagezero` exactly
Same shape, because it has passed review once: a `build.rs`-emitted per-ISA cfg
(never `cfg(target_arch)` in source, so `cargo xtask cfg-check` stays green), a
portable baseline registered **last** that is always feature-legal, the mandatory
self-verify against that baseline over a fixed size/alignment/alpha vector,
`ByPriority` selection and host fuzzing. No pin is taken: a priority choice over
the delivered set is already the same on every run.

- **The two families measured to matter.** A translucent window's drag frame
  is the scalar span blend's (~5 ns per blended pixel); a frosted one is ~57%
  that and ~43% re-blurring the frost's border. So the candidates are the span
  blend (`blend_span` and `blend_solid_span`, a `factor`/tile-bias
  composite of one span over another) and the box blur's two passes.
- **Exactness by construction.** The blend's every term is a product of two
  bytes plus a bias below one level, so it lives in 16-bit lanes, and
  `div255` is `(x + 1 + (x >> 8)) >> 8`, exact for every such sum (proved
  exhaustively in the tests). The blur's mean is `floor((sum + d/2) / d)`
  through `LaneDivisor`, a reciprocal below 2^32 exact for every sum a window
  of up to 65 536 samples holds, where the scalar path multiplies by its own
  64-bit one. A wider window could hold sums past 32 bits, where only the
  baseline's saturating arithmetic is defined, so it takes the baseline
  (`accel::blur_for`). Neither candidate rounds differently from the baseline
  anywhere.
- **Structure loads and stores, on NEON.** The candidates work a channel at a
  time, so they reach memory through `LD4`/`ST4`, which part a pixel's channels as
  they load it and need no more than their element's alignment; `Pixel` and
  `PixelSum` are `#[repr(C)]`, so a span's bytes are its pixels and a run of
  sums its lanes.
- **AVX2 is not taken.** SSE2 is measured first; a 256-bit candidate is added
  only if the 128-bit one leaves the loop compute-bound rather than
  memory-bound, and then with its own miri coverage.
- **Every process resolves its families**, lazily, from the feature set the
  kernel delivered (`plans/FIX-HARDWARE-FEATURES.md` P2d).

### F.3 Families, in order
1. `raster-blend` — `blend_span` and `blend_solid_span`, one source over a
   span (the one span composite B.6 routed every blended pixel through);
   `mix_span`, a run dissolving between two (the ray tracer's crossfade);
   `cover_span`, one colour through a coverage mask (every flat
   scan-converted fill, glyph and text shadow); and the masked wash's row, one straight
   colour at a weight a pixel. The two coverage-driven entries finish a tail
   shorter than a step as one padded step.
2. `Surface::blit` — src-over-dst row zip. Reaches `blend_span`, so the blend
   family covers it.
3. `raster-scan` — `leading_opaque` / `leading_translucent`, the alpha scan
   `WindowRow::opaque_run`/`blend_len` split a row into copied and blended runs
   by: measured at 0.225 ns/px scalar against the run's 0.50 ns/px copy and
   encode.
4. `raster-blur` — the box blur's line pass and its column sums' add, slide
   and mean, after the D.3 reciprocal (no source shape vectorises the
   reciprocal multiply, so the lanes take `LaneDivisor`'s exact 32-bit form).
5. `encode_run` is not a family: F.1 measured its byte-order shuffle at
   0.132 ns/px against 0.031 for the matching order, leaving a candidate
   nothing to win.
6. `resample` `filter_row`/`write_row` — icon and wallpaper scaling — is not a
   family. F.1 established the `i64` accumulator forbids vectorisation on both
   ISAs, and a narrower one would change the output; the resample runs once
   per asset and pixel size, never on a frame, so its exact accumulator stays
   (User-delegated ruling, 2026-11-10).

All are secret-free and bit-identical, so all are legal on the capability axis
(`plans/FIX-HARDWARE-FEATURES.md` invariant 8). None may be benchmark-selected.

### F.4 What is actually available per target

| Target | User-space vector state | Verdict |
|---|---|---|
| `aarch64` | full `q0`–`q31` + `FPCR`/`FPSR` saved on user trap entry/exit; `d8`–`d15` in the kernel switch | **Green today.** NEON candidates are a pure userland change. |
| `x86_64` | `xmm0`–`xmm15` + `MXCSR` framed on every entry; x87, the YMM/ZMM upper halves and the AVX-512 opmask saved per task at park | **Green.** SSE2 candidates are a pure userland change; AVX/AVX2 ones run in user space only, as the kernel's own dispatch is never offered them. |
| `riscv64` | scalar `f0`–`f31`/`fcsr` switched per task (D37); no vector state, so every task runs with `VS` off and `V` is not offered (D364) | **Green for scalar float.** Vector candidates need G.2. |
| `wasm32` | `simd128` not in the baseline | Baseline only. |

### F.5 Tests + docs
- Self-verify vectors per family (sizes, alignments, alpha extremes,
  overlapping/short spans), run at every resolution.
- Differential fuzz: `lib/raster/tests/fuzz_kernels.rs` resolves the public
  calls to the build's candidates and holds them to an oracle in the public
  per-pixel operators (`cargo xtask fuzz`).
- miri interprets the SSE2 kernels (`tairix-raster`, `accel::`); the crate
  denies `unsafe` outside its two kernel modules. The NEON module is never
  compiled on the host, so the aarch64 guest vertical
  `raster_kernels_qemu_aarch64` is what holds the NEON candidates — through
  their self-verify and `CONFORMANCE_DIGEST`, which the host holds portable and
  SSE2 to.
- `cargo xtask bench` measures what a process on the host runs; `--portable`
  measures the baseline beside it.
- `accel::resolve` answers what it installed — `None` for a family already
  resolved — which the bench prints and the guest vertical asserts.
- Docs: `lib/raster/README.md` (families and their gates),
  `plans/FIX-HARDWARE-FEATURES.md` P3b, README support matrix.

**Acceptance:** bit-identical output on every candidate, baseline chosen when
features are masked off, measured improvement quoted from the A.2 harness.

**Measured** (`cargo xtask bench --iters 64 --rounds 9`, x86_64 host, SSE2
against `--portable`, ns/px): a translucent window stack composites at 2.04
against 6.10, a frosted one at 7.47 against 16.6 (5.65 against 14.1 for a drag
frame), a translucent blit at 0.72 against 3.05, `frost_region` at 4.9 against
9.7, `box_blur` at 7.7 against 10.6, and an opaque stack at 0.45 against 0.55.
The NEON candidates are held by their disassembly rather than a figure: the
bench runs on the host, and on aarch64 every load and store of
theirs is a single `LD4`/`ST4`.

---

## Stage G — User-space vector/float enablement

x86_64 kernel and user space build for the first-party hard-float
`x86_64-tairix-none` (`.cargo/`), with the SSE2 baseline. The kernel writes only
`xmm0`–`xmm15`'s low halves and `MXCSR`, which every entry stub frames and
replaces with the kernel's own; the rest of the state — x87/MMX, the YMM and
ZMM upper halves, the AVX-512 opmask — is saved per task at park and loaded on
the way back to ring 3, so a switch to a kernel thread costs nothing. `XCR0`
enables AVX, and AVX-512 when present, so user space may dispatch on them
(`docs/src/architecture/multitasking.md`, `plans/OPEN-DEFECTS.md` D359).
riscv64 scalar state is D37's, and the kernel computes in floating point on
every port.

### G.2 riscv64 vector state
Taken (User-delegated ruling, 2026-11-10): a Tier-1 target whose vector unit no
task can reach leaves the raster kernels on their scalar form there. The port
switches no `V` state, so every task runs with `VS` off
and `V` is not offered (D364). Enabling it means per-task lazy `VS` state
beside `FS` — the register file sized by `vlenb`, `vtype`/`vl`/`vstart`/`vcsr`
— with a QEMU witness under a `v=true` CPU, before any vector candidate.

### G.3 aarch64 SVE state
Taken (User-delegated ruling, 2026-11-10): the generic ARMv8 servers the
aarch64 target covers implement SVE, as Linux supports. The port switches the
NEON file only, and leaves SVE trapped (`CPACR_EL1.ZEN`),
so no task is offered it. Enabling it means per-task lazy `Z0`–`Z31`,
`P0`–`P15` and `FFR`, sized by the vector length `ZCR_EL1` grants, with the
NEON halves they alias kept coherent — and a QEMU witness under an SVE-capable
`-cpu max` — before any SVE candidate.

---

## Stage H — The kernel cost of a popup window

Not a compositor stage, and recorded here because this is where a reader chasing
"opening a menu is slow" arrives: the cost was **below** every stage above it,
which is why a menu drawn inside a window was instant while the same menu in its
own window was not.

`terminal.app` is the only app whose menus are separate **popup windows**
(`files.app`, the pinboard and the switchboard draw theirs into their own
surface), so it alone pays `shm_create` + `shm_grant` in the app and `shm_map` in
the session per open, and an unmap on each side per close. **Every one of those
syscalls re-froze the caller's entire address-space snapshot** — a page-table
walk plus a fresh heap node per resident page (`plans/FIX-KHEAP.md`) — over the
largest address space on the machine, inside non-preemptible syscalls. It is
invisible at QEMU screen sizes because the session's resident set is a fraction
of a 1080p one.

Every path that knows *which* pages it changed now publishes exactly those: a
mapping through `publish_region_mapping` (reads each page's resolved mapping from
the live space), and an unmap through the `Retire` view it is handed (removes
them unconditionally — a re-freeze is a no-op on a CPU with no published live
space, which would leave freed pages
translating). Both fall back to the wholesale re-freeze only when a snapshot
cannot absorb a delta, so the delta is a cost reduction and never a correctness
dependency. `sharedreg::unmap`, `DmaPool::free_at`, `LiveUserSpace::free_dma` and
`DmaAllocFacility::free` report the byte extent they released. The same defect on
the **file-backed fault** path (a whole re-freeze per faulted page, making an
N-page mapping O(N²) to read) and on the stack-growth walk is fixed with it. Only
two callers re-freeze now, both compressed-tier batches that move several pages
at once and report no list: the ramzip warm/cluster restore and the
direct-reclaim compress-out sweep. Detail: `docs/src/architecture/memory.md`.

**What this does not close:** an app-owned popup window still costs the app's
own repaint and the session's decode of it. C.3 makes both cost the rectangle a
round reported rather than the window, but a *newly opened* popup has no prior
frame to differ from and so always costs its whole surface. Moving menus out of
apps altogether is `plans/NEW-MENUS.md`, an architectural change rather than a
performance one now that this is fixed.

---

## Stage I — Compose on every core the machine has

The rows of a dirty rectangle are independent by construction — each writes one
back-buffer row and the scan-out bytes of that row, and reads only immutable
window content — so they are composed in bands across a worker pool, and a
frost's column pieces with them. `lib/parallel` is the engine: the `JobRunner`
contract a pass expresses its independent work through, the one
index-to-element erasure, the one split policy, and the fork-join pool over
`lib/rt` threads whose workers park on a futex and never spin. Detail:
`docs/src/lib/parallel.md`.

- **Where it is installed.** `Compositor::set_job_runner`; the default composes
  on the calling thread, which is what a single-CPU machine, a headless build,
  and a process the kernel would grant no thread all keep. The session sizes the
  pool from the online CPU count it reads through the System Information API —
  never a constant — and states on `stderr` when it was granted fewer threads
  than the machine has cores.
- **A dispatch costs its work, never the scheduler's queue.** The pool's
  fork-join barrier is over the pieces of a dispatch still *in flight*, and a
  worker's hold on the dispatch is taken by the same atomic that hands it a
  piece — so a worker with no work holds nothing and is never waited for. This
  took two attempts, and the first is worth recording because the report that
  caught it looked identical both times. Waiting for every worker to be
  scheduled at least once, even when the dispatching thread had already claimed
  every piece, cost a measured 429 ms of compositing on a four-core Pi 4B,
  reported against the `desktop` surface as `blocked_in=futex_wait` with four
  syscalls in the span. Narrowing the barrier to the workers that had
  *registered* did not fix it — a worker is woken by every dispatch, so it does
  reach a CPU, take its hold, and then risk preemption with or without work —
  and the same report came back at 992 ms. Only taking the hold with the piece
  removes the case. It is why a *drag* paused while a hover did not: a hover's
  rectangle is under `MIN_PARALLEL_BAND_PX` so `bands` answers one and
  `compose_span` never dispatches, while a drag promotes the whole moved frosted
  window and does.
- **A teardown must not storm the machine either.** The same drag pause had a
  second contributor in the same log: a switchboard frame making 4254
  `mem_unmap` calls as a closing panel's ~18 MiB of live heap went away, each
  one taking the *global* address-space registry's write lock and shooting down
  the TLB on every other CPU. The userland heap's retention could not prevent
  it — a retention is a level, and a level slides down with the free span it
  bounds — so the arena moves in a granule (`lib/rt/README.md`). That bounded a
  *successful* teardown; the calls in that log were being **refused** and
  re-asked on every free, which is `plans/OPEN-DEFECTS.md` D114. With both
  closed, a process's own teardown can no longer serialise every other
  process's frame.
- **Bit-identity, not near-identity.** Each scene is composed twice — once
  whole, once split into bands that run backwards — comparing the scan-out
  frame, the back buffer, and every counted pixel of `FrameStats`; the frost
  does the same over rectangles, radii, coverages and random kept blocks. Each
  band tallies its own work and folds it in once, so a split frame reports
  exactly what a whole one does.
- **What splitting costs.** A rectangle below one band's pixel budget is composed
  on the calling thread with no atomics, so a pointer-motion repaint pays what it
  always did. A frost asks for exactly one piece per participant rather than
  several, because each piece re-primes its sliding window at its own first
  column.
- **Verticals.** The `parallel` role of `threads_qemu_{aarch64,riscv64,x86_64}`
  runs a divided pass through a real multi-worker pool many times over, compares
  every round against the same pass on one thread, dispatches before the workers
  can have reached their loop, allocates on workers inside a nested dispatch, and
  drops the pool to join them.
- **Two related invariants this established** (§2.18): the `lib/rt` global
  allocator takes the runtime's futex `Mutex`, never a spin lock — two threads
  allocating at once would otherwise burn a slice spinning through a critical
  section that maps pages, and on one core without preemption could not progress
  at all. And `Pool::with_workers` waits for every worker to read its starting
  epoch before returning, without which a worker that had not run yet would read
  an already-bumped epoch and park without acknowledging the dispatch.

`lib/controls`' selection frost stays on the calling thread, which is right for a
small rounded plate. Stage F's per-pixel kernels are orthogonal and compose with
the pool.

---

## Stage J — The one whole-window pass above the compositor

Converting an application's presented frame into the compositor's
own window surface, and reporting the pixels that genuinely changed, is not the
app's to shrink: the **app** declares the damage, so a client that repaints
everything makes the desktop convert everything. C.3 is the answer for the two
passes inside the app; it cannot be the answer for this one.

- **One definition, not seven.** The conversion is `tairix_display::winframe`,
  beside the `ChannelOrder` the scan-out path owns: `encode` writes a surface out
  as the bytes a window frame holds, `decode` reads a frame in and answers the
  changed sub-rectangle.
- **J.2: a window frame is premultiplied.** It holds exactly the pixels the
  application composed, in the channel order the mode names, so `encode` is the
  scan-out's own byte-order copy and nothing divides or loses precision at low
  alpha. `decode` copies, and **clamps each colour channel to the pixel's
  alpha**: a frame is a client's, and a channel above its alpha breaks the
  invariant every blend relies on, so the session restores it rather than
  trusting the client.
- **Spread, because it cannot be bounded.** Both directions are row-independent
  and expressed over `lib/parallel`'s `JobRunner`. The session hands the decode
  the compositor's own runner, read back through `Compositor::job_runner`, so the
  conversion and the composite cannot disagree about how wide the machine is. An
  app passes the calling-thread runner: it decides how much it presents, and a
  pool per app would be threads and stacks spent on a pass C.3 removes.
- **Bit-identity under splitting** is proven against `tairix_parallel::Reversed`,
  the one shared order-shuffling runner, so the `unsafe impl` lives once beside
  the trait whose obligations it discharges.
- **Fail closed.** Every index either direction uses is validated before the
  first write — more strictly than the hand-rolled loops were, since a row span
  wider than the stride is refused rather than relied on — so a hostile geometry
  refuses the whole conversion rather than leaving a window half-converted.

---

## Stage K — Merge damage a region at a time

A region folded into another costs one merge walk over both
(`Region::add_region`, `Region::subtract_region`), where folding it in one
rectangle at a time walked the destination once a rectangle — the product of
their sizes, which a saver's 128 rectangles into hundreds of held ones made
milliseconds. Every place the compositor takes a whole region's change does so
as a region: a present or a kept repaint (`mark_layer_region`), the desktop
layer's repaint, the scan-out rescan and its scaled form, the frame's owed and
hidden damage, and a layer's staleness (`Change::Region`, `dirty_region`), with
a frost above invalidated once per window the region reaches. Canonical
rectangles added one by one stay linear too: a band that joined the one above
is cut again in place when a span lands on its lower rows alone. Per-rectangle
loops remain only where each rectangle is transformed on its own (an output
scale's outward rounding, a reach grown around each, a pixel scan of partial
transparency) or where the destination is a control's eight-rectangle repaint.

## Stage L — The ribbon's light at packed speed

The ribbon (`lib/ribbon`) is the login screen's and its saver's whole cost.
Its samples are toned into wide pixels (`tairix_raster::wide`) and blended up
to every pixel, dithered, by `wide::widen`, a `raster-blend` member with SSE2
and NEON candidates held to the portable form by the family's verify cases and
digest; a chunk row that tones to nothing is one fill. Its light is gathered a
gang of four neighbouring sample columns at a time, one column to a vector
lane, in portable code the compiler vectorises: each lane keeps its own
column's terms, rows and order of operations under its own row mask, and
lanes it does not reach add nought, which leaves a sum exactly as it was since
none is ever negative zero. Each falloff's chain of multiplies, the
latency-bound part, so steps four columns at once. A column therefore sums the
same light to the bit in any gang over any run of its rows
(`a_column_sums_the_same_light_in_any_gang`), and every layout's frames are
pinned (`every_layout_paints_its_pinned_pixels`).

**Measured** (one x86_64 core, 1920 × 1080, a release build, best of six
1 200-frame runs): a frame paints in 1.37 ms, against 1.56 ms gathering a
column at a time. What remains is spread: the widening, about a tenth, and
the strands' profile and the toning's table lookups, a load a lane.

## Stage M — A window's content is its client's frame

A changed pixel of a window on a layer of its own crosses memory four times
before the display reads it — out of the application's surface into the shared
frame, and from there into the layer — and one of a window in the base five, the
composite being written to the back buffer and the display's frame. Stage N makes
them two and three.

1. **A window's content is one of two things** (`wm::window::Content`): pixels
   the embedder painted, or the frame its client last presented, a
   `SharedFrame` held until a later one is latched. A window has three frames —
   the one shown, the newest presented and one to draw — so its application
   draws on while the session reads: a present's answer hands it the frame after
   the one it named, and is held only while that one is shown or where the
   present replaced a frame nobody had seen. The session's copy is gone, so a
   window takes the memory it did. Frames a resize replaced count against their
   client for as long as one is shown, so no run of resizes pins more. The one
   window copied is one that catches the pointer by its own pixels, which must
   catch what it shows whatever its client writes after.
2. **A pixel is taken by value and made sound as it is taken**
   (`winframe::FrameRow`): each colour clamped to its alpha where it is blended,
   its alpha taken as full where it is laid as opaque. A client rewriting a frame
   it handed over tears its own picture and nothing else.
3. **The client's damage is believed.** Every first-party application presents
   what it changed (C.3), and one that declares more costs the pixels it
   declares.
4. **The session copies nothing.** With the screen dark the newest frames are
   latched all the same, once an output period, which costs no composite, so no
   frame on show is ever handed back. A view software enlarges is composed over
   the content from an enlargement of its own (`wm::view::View::enlarge`), and a
   thumbnail is resampled from the frame a row at a time
   (`Surface::resampled_from`).
5. **Opacity is read from the damage's alpha** while a fullscreen window waits to
   be promoted, and judged as it is laid once it is. What was presented and never
   laid is searched before anything takes it for opaque.
6. **Letting the frame go is the release** under memory pressure: the session
   holds no pixels of an application's window but the mapping, so a hidden
   window's pages go once its client lets go of them too.

## Stage N — An application draws in the frame it presents

1. **`AppWindow`'s paint is handed the frame itself**, a surface lent over it
   (`Surface::lent`) and clipped to the damage, once what the frame lacks
   outside the damage is brought over from the one presented last. An
   application holding panes of its own draws the same way, and the
   window-sized surface each window was drawn in beforehand goes.
2. **A paint with no frame free waits for one**: the damage is kept and the
   paint asked for once the session answers, so what a burst of input leaves is
   drawn once.
3. **Frames hold `Pixel`'s own order**, so nothing is reordered until the
   display's frame or layer is written, which is where its order matters.

## Stage O — Free layers baked across the pool

A layer's rows are as independent as the base's (stage I), so a window's own
pixels and the pointer's are baked in bands by the same runner, split where the
base's would be. A row is blended on the stack a thousand columns at a time and
is no back buffer, so an opaque run goes to the layer alone and a bake cannot be
refused for want of memory. Held byte for byte to a bake in one band and to the
software composite (`a_free_layer_baked_in_bands_holds_what_a_whole_bake_does`),
and to a heap refusing everything (`a_bake_takes_nothing_from_the_heap`).

---

## Stage P — A whole-screen fade repaints nothing

A fade over the whole screen changes every pixel for as long as it runs, and it
must not be paid for by drawing the screen again at each step.

**The wallpaper's dissolve** (`userland/gui/wm/src/desktop.rs`). The arriving layer is
the picture, copied where it was decoded, with the icons drawn on it by the session
(`Paper`); one with margins is laid by the session whole. `Compositor::dissolve_desktop`
keeps the layer on screen beside it, and a row of the desktop is then the two
mixed (`DesktopRow::Dissolving`, `lib/raster`'s `mix_span`), inside the banded
composite and beneath the frosts and shadows that read it. A step so paints
nothing and runs on every core, and lands the pixels a layer mixed beforehand
would. What changes on the desktop meanwhile is repainted on both layers. The
second layer is a screen of pixels held only while the dissolve runs, and where
the heap gives none the desktop is repainted over the new ground at once. A
1080p step on four cores of the reference PC takes 0.93 ms where repainting took
2.75 over a colour, and 1.0 where it took 4.4 over a picture.

**The login screen** (`userland/session/greeter`). It draws straight into the
frame the display scans next, as the desktop's compositor does, and keeps none
of its own. Its fade is the strength that frame is shown at: a display whose
layers take an opacity is told a new one and no pixel moves, and any other is
drawn the screen dimmed.

---

## What this plan refuses

Stated so a later change cannot quietly take a shortcut:

- **No SIMD before the algorithm.** Stage F may not land before B and C.
- **No performance claim without a number** from Stage A, and never a number
  taken from a dev-profile image — nor from a small case at the harness's default
  budget (A.2).
- **No second blend, raster, or region implementation** "for speed" (§2.2). One
  path, specialised loops.
- **No raising a constant instead of fixing the algorithm** (§2.17) — a bigger
  cache, more frame buffers, or a larger present limit is not a fix.
- **No disabling `overflow-checks`** (§2.9, §2.17). Hoist the arithmetic.
- **No output change without a decision** (invariant 2): approximate blends,
  half-resolution blur, or altered rounding are User decisions with visual
  evidence.
- **No wall-clock threshold as a CI gate** (§7): counters only.
- **No unbounded cache** (§24.1, §26.3): every cache is a reclaim client.

---

## Stage dependencies

| Stage | Content | Depends on | Touches ABI? | Touches kernel? |
|---|---|---|---|---|
| A | build profile, bench harness, frame counters | — | no | no |
| B | opaque runs (occlusion is the same mechanism), dither, segment composite, `encode_run` | A | no | no |
| C | region hoist, control damage, hover routing, per-app damage, text memo, batch shell work | A | no | no |
| D | damage funnels, frost cache/reuse, blur reciprocal, family restack, desktop cells | A, B | no | no |
| E | disjoint region, one present per frame, one-shot pacing; E.5 the output's rate | B, C, D | `Present` rect list (with FIX-DISPLAY-ACCELERATION Stage B); E.5 the `Query` reply's rate, `DesktopInfo`'s rate | no |
| F | `lib/cpuops` `ByPriority` raster candidates (aarch64 and x86_64) | B, C, (D, E) | no | no |
| G | x86_64 hard-float and per-task FP/SSE/AVX state; G.2 riscv64 vector state | — | target spec | yes |
| H | publish a region's own pages instead of re-freezing the space | — | no | yes |
| I | compose a dirty rectangle's rows in bands across a worker pool | A, B, D | no | no |
| J | one window-frame codec, and the desktop's decode spread across it; J.2 premultiplied frames | A, I | J.2 the window frame's alpha | no |
| M | the client's frame read where it lies | J, `plans/GPU.md` GP6 | the frames a window's region holds, and which one a present's answer hands back | no |
| N | the frame drawn in place | M | the frames' channel order | no |
| O | free layers baked across the pool | I | no | no |
| P | the dissolve mixed as composed; the login screen in the display's frame | F, I | no | no |

A–E are expected to dominate F entirely.

---

## Definition of done (whole plan)

- Every stage's code, tests, and docs land together (§7, §13); no stage ships a
  stub, a no-op, or a "later" (§2.19).
- Output is byte-identical to the pre-change reference for every scene
  (invariant 2), proven by the golden-frame tests, except where a User decision
  above explicitly approved a rendering change.
- The QEMU desktop verticals assert work counters, not timings, and the counters
  for hover, drag, blur, and idle are at or below the bounds each stage set.
- Every cache added is a bounded `lib/reclaim` client with an epoch and a
  pressure path (§24.1, §26.3).
- §23 self-review applied: security (client damage rects validated and clipped,
  no ambient authority, no new capability), correctness and multi-arch (no
  `cfg(target_arch)` outside the allow-list, no arch-only copy of shared logic),
  no-compat/no-dead-code (the WM's private `DamageRegion`, `compose_pixel`,
  `DesktopOutcome::redraw` and `keep_popups_stacked` are **deleted**, not left
  beside their replacements), tests/docs.
- Whole-project gate green: `cargo fmt --all`, `cargo xtask ci` (once),
  `cargo xtask fuzz --secs 5` (the run/encode/region/candidate decoders get
  harnesses, §19.6), and `tools/ci/soak.sh both --secs 20`.
