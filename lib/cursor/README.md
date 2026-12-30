# tairix-cursor

Shared pointer-cursor library for the TAIRiX desktop (`lib/cursor`, `AGENTS.md`
§6 / §10 — `PLAN.md` Stage 7).

Cursors here are **richer than a one-bit fill mask**: each is a small ordered
stack of filled, coloured polygons over a resolution-independent design grid,
with a hotspot and an optional outline, so the same definition is

- **vectorised** — authored once as geometry, not a fixed bitmap;
- **scalable** — rasterised at whatever pixel side is asked for
  (`rasterise(side)`), fitted to that side's pixel grid so its straight edges
  stay sharp at every size, and ringed by an outline a whole number of pixels
  wide on every edge;
- **colourful** — every layer carries a straight-alpha colour and blends
  through `lib/raster`'s single premultiplied-alpha path (`AGENTS.md` §2.2);
- **replaceable** — a whole cursor set is plain data, swapped at runtime.

## Layout

- `vector` — `Shape` (the shared `tairix_raster` artwork layer), `Outline`
  (the contrasting rim a cursor declares rather than draws), and
  `VectorCursor`: the vector representation.
- `fit` (private) — the artwork mapped onto one side's pixel grid: every
  upright and level edge moved to the nearest pixel boundary, measured out from
  the hotspot so the hotspot is a pixel corner and symmetric artwork stays
  symmetric, everything between carried along, and each edge split where it
  crosses a moved edge's line so overlapping pieces still overlap.
- `raster` — `VectorCursor::rasterise` → `CursorImage`: the fitted artwork
  over its outline band, the silhouette stroked a whole number of pixels wide
  with square corners at right angles and round ones at sharper corners.
- `image` — `CursorImage` (a `lib/raster` `Surface` plus the hotspot in pixel
  coordinates) and what may be done to one once drawn: `shadowed`, over the
  soft shadow it casts, and `resampled_to`, at another size into a recycled
  buffer and a held resample scratch, each keeping the hotspot where the
  artwork puts it.
- `placed` — `PlacedCursor`: a `CursorImage` put somewhere. It stores the
  image's top-left corner as the pointer minus the hotspot, reports its
  `bounds()` for damage — and `bounds_at` another pointer position, for a copy
  of it drawn where the pointer has been — and hands out the run of its pixels on
  a screen row (`row_within`), or its `image` whole, for a screen blending it over
  whatever is behind it. Every screen that shows a pointer places it through this, so "the
  hotspot lands on the pointer" has one definition (`AGENTS.md` §2.2).
- `theme` — `CursorTheme`: one `VectorCursor` per `tairix_theme::CursorKind`,
  built by kind (`from_cursors`) so a set can neither omit a cursor nor
  mis-order two, plus the built-in default set: a light body inside a
  one-pixel dark outline for every kind, a busy ring carrying a coloured arc,
  a crosshair whose arms stop short of its clear centre so the pixel under
  the hotspot shows, one double arrow at four angles for the window resize
  edges, and the arrow wearing a copy or move badge for a carried drag.
- `registry` — `CursorRegistry`: the available cursor sets and the active one,
  with fail-closed `register` / `set_active` (`AGENTS.md` §5.4 / §2.9).
- `svg` — `VectorCursor::from_svg` and `decode_svg(bytes)`: build a cursor
  (hotspot and outline included) from a decoded `lib/svg` `SvgImage` (the
  SVG-first asset
  rule, `AGENTS.md` §10). A malformed or undecodable asset fails closed, so
  the caller keeps the built-in cursor rather than crashing (`AGENTS.md` §2.9).
- `load` — `CursorAssetSource` and `CursorTheme::from_assets(source)`: build a
  whole cursor *set* from on-disk SVG assets (one per `CursorKind`, served
  through the injected seam so the `/System/Graphics` read and its capability
  stay in userland, `AGENTS.md` §17.4 / §19.5). Total and fail-closed per
  kind: a kind whose asset is missing, malformed, or undecodable keeps its
  built-in cursor, so an empty source yields the built-in set and a partial
  set mixes loaded cursors with built-in fallbacks (`AGENTS.md` §2.9). The
  result is a `CursorTheme` registered through `CursorRegistry`, so the
  compositor is unchanged. The closed kind list a loader iterates is
  `tairix_theme::CURSOR_KINDS`, beside the enum it enumerates.

## Where it sits

Like `lib/geometry`, `lib/theme`, `lib/raster`, and `lib/font`, this crate
lives in `lib/*` so the window manager and the default apps consume it without
depending on one another (`AGENTS.md` §17.4). It is `no_std`,
`#![forbid(unsafe_code)]`, and owns no colour arithmetic of its own.

The window manager resolves a `CursorKind` to a `VectorCursor`, rasterises it
at the display scale, and composites the resulting `PlacedCursor` over the
desktop so the hotspot tracks the pointer. The graphical login screen
(`userland/session/greeter`) draws its pointer through the same `PlacedCursor`
without depending on the window manager — which is exactly why the placement
lives here and not in the compositor (`AGENTS.md` §17.3). Both sample it over
what is behind rather than painting it in, so neither has to rebuild what the
pointer passed over.

## Stability

Tier: `experimental`.
