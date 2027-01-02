# tairix-raster

The single shared **software rasterisation** primitives for the TAIRiX
desktop (`AGENTS.md` §6, §17.4 — `PLAN.md` Stage 7).

Both the compositing window manager (`userland/gui/wm`) and the taskbar
(`userland/gui/taskbar`) draw pixels, but neither may depend on the other
(`AGENTS.md` §17.4). The shared rasteriser therefore lives in `lib/*` (§6),
exactly as `lib/geometry` owns the shared coordinate types and `lib/theme`
owns the shared design tokens.

This crate owns:

- `Color` / `Pixel` — a straight-alpha authored colour and its
  **premultiplied-alpha** pixel, with the `div255` rounded divide, the
  Porter–Duff `over` operator, `luma` (its `LUMA_WEIGHTS` and `LUMA_SHIFT`
  published for a device toning as `desaturate` does), `scale_alpha`,
  `laid_over` — a pixel scaled
  and laid over another as `blend_span` lays each, a source whose alpha is
  nought leaving it as it was — and `premultiply` / `unpremultiply`, with
  `unpremultiply_span` taking a run of pixels to the straight bytes an encoder
  or a clipboard takes. The compositor works
  exclusively in premultiplied alpha,
  which keeps per-region opacity and rounded-corner coverage correct
  (`AGENTS.md` §10).
- `Surface` — a dense row-major premultiplied pixel buffer with bounds-checked
  `get`/`set`, the `row_span_mut` write seam, `fill`, and clipped
  `fill_rect`/`fill_round_rect`. It is the rendered content of a window for the
  compositor and the painted body of the taskbar.
- `Surface::pixels_mut` / `Surface::resample_into` — the whole-surface seam,
  for a consumer that produces a picture itself rather than drawing one: a
  software frame renderer writes its target's pixels where they are going, and
  scales a reduced-resolution frame into a destination it already holds,
  filtering in a `ResampleScratch` it holds too. Both exist to remove a
  screen-sized copy or allocation per frame; a caller writing
  pixels directly takes on the premultiplication invariant the drawing methods
  maintain. `Surface::reshaped` hands a surface's buffer back as a cleared one
  of another size, so a picture redrawn at a changing size every frame — a
  shaken pointer growing — allocates only when it outgrows what it holds.
- `Surface::lent` — a surface drawing into memory it does not own
  (`PixelMemory`): a frame mapped from a region another process reads, kept
  alive by the surface and drawn straight into with no copy between. The lender
  is asked for its bytes once, as the surface is built, so a borrow of a lent
  surface's pixels costs what an owned one's does. Every drawing method works on
  it unchanged; a clone or `reshaped` takes a buffer of its own, and a lent
  surface's pixels are the lender's to clear. The one view of those bytes as
  pixels lives in `lent`.
- `wide` — a colour at 8.8 fixed point, three sixteen-bit lanes of one word,
  while it is worked on: `halve`, and `widen`, which blends a row of such
  samples two pixels apart up to every pixel, dithered, on the `raster-blend`
  kernels.
- `Surface::column_bands_mut` — bands of whole columns of a block of rows, each
  borrowed exclusively: `row_bands_mut` turned on its side, for a paint whose
  work runs down its columns, so several cores each sum their own columns once.
  A `ColumnBand` honours the clip window and the stated origin as the surface
  does; its pixels are not contiguous, so the one view of them lives in
  `columns`.
- `Surface::with_clip` — the scoped clip window every write is confined to, so a
  view bounds what it paints to the area it owns even when it hands the surface
  to code that does not know it is clipped (see below).
- `Surface::fill_contours` — the anti-aliased fill for real vector artwork:
  any number of implicitly-closed contours, resolved under a `FillRule`
  (`NonZero`, SVG's initial value, or `EvenOdd`) and painted with a `Paint` —
  a flat colour, a gradient, or a repeated tile. Nesting is what makes a hole, so a glyph or an
  SVG path fills in one call rather than as a stack of layers, and a gradient
  is sampled once per pixel at that pixel's centre mapped back into the
  contours' own coordinates. A pixel's alpha is the **exact fraction of its
  area** the shape covers, not the fraction of a sample grid that landed
  inside it: each row accumulates every edge's signed vertical extent and
  trapezoid area into per-pixel cells and one left-to-right sweep turns them
  into coverage. That is both exact — a sample count can only quantise the
  answer and the edge's position, which is what leaves small artwork soft and
  lopsided — and cheaper, since a fill costs the edges plus the pixels once
  rather than a sorted pass per sample row: 175 µs for a 4096-edge contour
  over a 128×128 surface, against 0.3 ms sorting four sample rows per pixel
  row and 409 ms probing every edge for every sub-sample.
- `Surface::draw_artwork` — draw a whole `artwork` tree: filled `Coat`s
  bottom first, pictures (`Node::Image`) where they fall among them, and a
  `Group` wherever a clip, a mask, or a group opacity
  composites a subtree as a unit. Those three are one mechanism rather than
  three, because each asks for a subtree to be rendered into its own buffer
  and then weakened by a per-pixel factor — a clip is a `Mask` read as
  `Alpha`, a `<mask>` the same group read as `Luminance`. Isolation is not
  cosmetic: weakening each shape and compositing is a different picture from
  compositing and then weakening. A group that cannot be allocated, or a tree
  nested past `MAX_GROUP_DEPTH`, draws **nothing** and says so, so a caller
  falls back to its own artwork rather than showing half a composite. This is
  the one walk of an artwork tree: the cursor, icon, and document-viewer paths
  all reach the scan converter through it (`AGENTS.md` §2.2).
- `Surface::layered` — paint a stack of filled shapes and resolve the seams
  between them. Anti-aliasing and compositing do not commute: where one
  layer's soft edge meets the next one's, two partial alphas blend as if they
  overlapped, leaving a shape's outline short of opaque and a pale line
  between two abutting parts of a glyph. A multi-layer stack is therefore
  painted several times larger and averaged back down, tapering to no
  enlargement at all once the result is fine enough for the seam not to show.
- `Surface::layered_window` / `Surface::fill_contours_over` — the same, for
  one *rectangle* of a drawing larger than the buffer. Vector artwork has no
  natural pixel size, so a viewer showing it magnified asks for the drawing
  at the extent it is magnified to — routinely larger than the screen, often
  larger than memory — and for the rectangle the window is showing.
  Rasterising the whole and cutting the rectangle out would cost the
  magnification; this costs the rectangle, so zooming in has a flat price.
  The seam-resolution enlargement is chosen from the *drawing*, never the
  window, so every rectangle of one drawing agrees with every other and with
  the whole; a drawing past `MAX_DRAWING_EXTENT` is refused rather than drawn
  with its vertices clamped.
- `Surface::fill_polygon` — the single anti-aliased filled-polygon scan
  converter. Vector artwork (pointer cursors in
  `lib/cursor`, status icons in `lib/icon`) is authored on a design grid and
  drawn through this one path, so the desktop has exactly one polygon
  rasteriser rather than a copy per asset kind (`AGENTS.md` §2.2 / §10). Only
  the polygon's bounding box, clipped to the surface, is scanned, so a small
  shape on a large canvas costs its own area rather than the whole surface;
  and each row works only the cells its edges cross within the columns the
  clip window admits, the winding to their left carried in and the run to
  their right one value, so a long thin diagonal costs the cells it crosses
  rather than its bounding box, and a shape clipped to a few columns costs
  those columns. The row accumulators are left all nought after every row,
  so a fill never clears them.
  It is `fill_contours` with one ring, the even-odd rule and a flat colour:
  both — and `fill_polygon_subpixel` below — are the one converter in `scan`,
  never a second copy.
- `Surface::fill_polygon_subpixel` — that same scan converter over vertices
  already in *device* sub-pixel units (`SUBPIXEL` per pixel) instead of a
  design grid stretched across the surface. This is how chrome that must stay
  sharp at a small pixel size is drawn: a caller grid-fits its shape to whole
  pixels and every axis-aligned edge then lands exactly on a pixel boundary,
  producing no anti-aliased fringe at all, while a diagonal keeps sub-pixel
  placement and stays smooth. The shape is *placed*, not stretched, so a glyph
  needs no square scratch surface and blit to position it.
- `Canvas::fill_polygon_subpixel_occluded` / `shape::fill_occluded` /
  `mesh::Occlusion` / `mesh::DepthPlane` — the same fill hidden wherever a depth buffer holds
  something nearer than the polygon's own plane of reciprocal depth: how a
  figure's shadow is drawn behind the ground a scene drew first. The buffer is read
  and never written.
- `Canvas::fill_pieces_subpixel` / `surface::Piece` — pieces that lie beside one
  another filled as the one shape they make, each in its own colour and each hidden
  as an occluded fill is, so nothing behind them shows through a pixel two share.
- `Canvas::fill_interior_subpixel` — the pixels of a rectangle that lie wholly inside
  several outlines between them, however those overlap, and no part of any other: what
  two shapes that cannot be filled together are laid on where they meet.
- `mesh` — depth-tested triangle meshes, as a GPU draws one without
  multisampling: a pixel belongs to a triangle when its centre does, by the
  converter's own crossings and tie rule, so triangles sharing an edge own
  every centre along it exactly once. `Depth` is a reversed reciprocal —
  larger nearer, `Depth::CLEAR` beyond anything drawn — which is affine across
  the screen, so it interpolates exactly and is the perspective weight a
  fragment's `Weights` are taken from. A `Triangle` is set up once and filled
  into any band of a `DepthBuffer` cut as a surface's rows are, under a
  `DepthTest`, handing each fragment that passes to the caller's shader and
  recording, if asked (`EdgeRecord`), how near its triangle's edge lies — what
  a silhouette pass resolves against. Coverage is integer: one half-plane per
  edge, which `covers` asks of a sample and `block` of a fragment tile of
  samples at the centre or the four-sample `Lattice`, and `quads` deals out to
  the tile's 2 × 2 quads, whose pixels `quad_corner` and `lane_pixel` name.
  The depth and weight planes are `f64` set up once per triangle and evaluated
  in a fixed order, so a mesh draws the same pixels on every target.
- `clip`, `primitive`, `depth`, `stencil`, `blend` — the general pipeline's
  stages: the one cut every clip shares and a `Viewport` mapping clip space
  onto the grid, a triangle's polygon or a segment's two ends, each `Mapped`
  point the square a point is drawn as and each two the rectangle a line is; a
  `Primitive`'s coverage, depth plane, reciprocal `w` and perspective-correct,
  linear or flat weights; the depth formats, the eight-way `CompareOp` and the
  depth bias; the stencil face; the device's blend equations and logic
  operations.
- `view::Perspective` — the view a mesh is seen through: world points into
  view space from an eye and an orthonormalised basis, projected onto the
  converter's sub-unit grid with their reciprocal depth (`vertex`, which
  refuses exactly the corners the clip would cut, so a triangle is drawn whole
  only where the clip would leave it whole); a triangle clipped (`clip`) to the
  near plane and a guard band its corners may project into, each cut from its
  edge's inside end so two triangles sharing the edge cut it at the same point
  and stay watertight, every remaining corner projected and carrying its share
  of the triangle's own; a box tested against the view to a reach (`sees`),
  culling a tall box standing behind the eye too; and the ray through a pixel.
  Set up and evaluated in `f64` with nothing fused, so a point projects to the
  same bits on every target.
- `Surface::row_bands_mut` / `RowBand` / `Canvas` — a surface split into bands
  of whole rows, each borrowed exclusively, so a per-row pass runs on several
  cores at once; every band carries the surface's width and clip window, so it
  admits exactly the pixels the surface would. `Canvas` is what a placed
  polygon fill and a masked wash (`wash_polygon_subpixel`) reach — a whole
  surface or one band — so one paint routine draws a picture band by band
  that is bit-identical to the picture drawn whole. `RowBand::narrowed` confines a fill to fewer rows than its band holds
  (a figure standing in water is drawn only above the surface), with no window
  to set and restore. `Surface::paint_bands` hands a runner those bands, at
  most so many, each worth a grain of pixels and each but the last a whole
  number of a pass's unit of rows counted from the first row the surface
  admits, so a pass that gathers a strip of rows at once never gathers one
  twice, and `BandScratch` holds a
  `ScanScratch` for each band a runner may split a paint into, so a scene's
  fills run on every core with no two bands sharing a converter.
- `wash_polygon_subpixel` — a placed polygon whose colour's alpha is scaled by
  a strength field. The mask answers a row at a time (`mask(y, x, strengths)`),
  so a smoothly varying field — a ramp, a glow — is stepped along the row
  rather than worked out afresh per pixel; coverage, strength and alpha are
  multiplied into one weight a pixel and the row laid by the `raster-blend`
  family's `wash` kernel, which rounds each pixel exactly as laying the colour
  at its weight over it would.
- `ScanScratch` — the scan converter's working memory: its edge table, one row
  of accumulators, that row's alphas and the weights a wash multiplies them
  into. A caller that fills many shapes holds
  one and hands it to `Canvas::fill_polygon_subpixel`, so the fills allocate
  nothing once it has grown to the largest; on a frame that fills thousands of
  strips across several cores, that is thousands of allocations a frame not
  taken on the process's one heap. `shape::Scratch` carries one, so a
  `shape::fill` allocates nothing either. A refused row buffer paints nothing
  rather than aborting.
- `ScanScratch::coverage_rows` / `ScanScratch::design_rows` → `CoverageRows`
  — a shape's coverage a row at a time, its vertices at some units a pixel or
  on a design grid stretched over a rectangle as `fill_polygon` places them.
  `CoverageRows::pieces` hands a device the converter's own pieces of a row —
  each edge clipped to it, a `RowPiece` in `SCAN_UNIT` sub-units — through the
  one clip the converter's own row walk takes, and `rule` its fill rule.
- `FillRule` / `Paint` — what a contour fill resolves and paints with. A
  `Paint` is a flat `Color`, a `Gradient`, or a `Pattern`. A `Gradient` is
  linear or radial (with a focal
  point), a stop list, a `SpreadMethod` (`Pad`/`Reflect`/`Repeat`), and the
  `Affine` mapping a shape's coordinates into *canonical* gradient space,
  where a linear ramp runs along x from 0 to 1 and a radial one is the unit
  circle at the origin. Every ellipse, rotation and units convention a document
  can express is then one matrix rather than a case in the sampler. Sampling is
  total: no stops paints nothing, one stop paints it everywhere, a focal point
  outside the circle is pulled just inside it as SVG requires, and an extreme
  or degenerate transform resolves to an end colour rather than a `NaN`.
- `Pattern` — the paint whose colour at a point is *pixels*: a tile of
  artwork and the `Affine` mapping a shape's coordinates into tile space,
  where one tile is the unit square. It carries the tile as **artwork**
  rather than as an image, because the resolution the tile wants is the one
  the drawing is being rasterised at — which a resolution-independent
  producer such as the SVG decoder does not know. The fill sizes one repeat
  from the density it will read it back at (bounded by `MAX_TILE_EXTENT`, so
  an absurd tile blurs rather than allocating), draws it, and samples it
  bilinearly with a wrap at both edges: the tile grid and the device grid
  share a density but not a phase, so reading the nearest texel would shift
  a tiled feature differently in each repeat. Rendering a tile costs a level
  of the same nesting bound a group does, and a tile that cannot be realised
  paints **nothing** and says so — `fill_contours` answers whether the paint
  was realised, so a caller falls back rather than showing the shape in some
  other colour.
- `TileFold` — the replicas a tile is drawn from when its content spills past
  it (SVG's `overflow: visible`). A pattern is periodic, so the infinitely
  many replicas restricted to one period sum to the finitely many whose
  content reaches into it, folded back by whole periods: the buffer stays one
  period, the wrap sampler and the per-pixel cost are unchanged, and only the
  tile's own render pays. Replicas draw in raster order, which is observable
  where two of them overlap. The overhangs cross over — content past the
  tile's right edge is what the replica to its *left* brings back in — and
  `MAX_TILE_FOLD` bounds how far a spill may reach, so a confined tile is the
  same walk with a zero-sized window and an absurd one is refused.
- `Affine` — SVG's `matrix(a b c d e f)`, the transform vector artwork is
  placed by and a gradient carries: `translate`, `scale`, `rotate_degrees`
  (and about a centre), `skew_x_degrees`/`skew_y_degrees`, `then` composition
  (the receiver applies first), `apply`, an `invert` that answers `None` for a
  transform that collapses area or would invert to infinities, and `max_scale`
  — the exact larger singular value, which is what a curve flattener divides
  its tolerance by. Its trigonometry comes from `tairix_util::mathf`, so no
  external libm enters the trusted computing base and this crate rotates
  identically to the glyph rasteriser and the SVG decoder.
- `stroke_quads` — the quads a stroke fills, one a segment in order: what
  `Surface::stroke_polyline` lays and what a device covers in turn.
- `Surface::stroke_polyline` — the one stroked-line path the desktop shares: a
  window-furniture diagonal and a history graph's trace are the same primitive
  at different scales. Each segment is offset along *its own* perpendicular, so
  every segment keeps its full width whatever its slope, and consecutive
  segments overlap at the vertex they share — which is what joins them, with no
  seam and no darkened joint, since compositing an opaque source twice yields
  the same pixel. That perpendicular is scaled by the segment's length, which
  is `u64::isqrt` over a widened sum of squares: bounded by construction, and
  exact for a segment far longer than any screen. It was once a hand-rolled
  Newton iteration that stopped when two successive estimates agreed — for a
  squared length one below a perfect square the estimates cycle and never
  agree, so an unlucky graph reading spun its process forever.
- `box_blur` / `box_blur_coverage` / `Surface::frost_region` /
  `Surface::blur_halved_from` / `Surface::frost_halved_from` /
  `Surface::mix_from` / `halved_reach` / `BlurScratch` — the single separable
  box blur and the one frosted glass built on it.
  `box_blur_coverage` is the same window over one byte of coverage instead of a
  pixel's four channels, for a soft shape drawn in one colour; it is proved to
  be exactly the alpha the pixel blur computes. `soften_coverage` is the one
  soft-shadow recipe over it — `SOFTEN_PASSES` passes, near-Gaussian — shared
  by a text run's shadow and a pointer's. `box_blur16` is the same window over
  `Pixel16`, a premultiplied pixel at sixteen bits a channel (at most
  `Pixel16::FULL`) that an eight-bit colour goes into (`Color::premultiply16`)
  and comes back out of exactly, so a Gaussian of several passes — Paint's blur
  and unsharp mask — rounds each at sixteen bits rather than eight and a
  translucent pixel keeps its colour; its mean is the same exact reciprocal,
  worked out for sixteen-bit sums (`DeepDivisor`). `soften16` is the
  soft-shadow recipe over it, for a glow gathered on a grid of them. The blur is
  a horizontal
  pass then a vertical one carrying running sums, so the cost is the region's
  area whatever the radius. Every channel including alpha is averaged, which
  on premultiplied data is the convex combination compositing would give, so
  the `colour <= alpha` invariant survives and no halo appears at a
  translucent edge; samples past an edge replicate it, which keeps the
  divisor constant and leaves a uniform field exactly unchanged.
  `frost_region` is the effect in place, at full resolution: it blurs one
  rectangle of a surface and mixes the result back weighted by a
  caller-supplied per-pixel coverage, so a rounded shape fades from frosted to
  untouched across its own arc rather than showing a square edge. Coverage is
  asked at coordinates relative to the rectangle's *own* top-left, so a
  rectangle the surface edge or the active clip window cuts short still reads
  its whole shape while the frost touches only what the bounds and the clip
  admit. A zero radius, an empty or wholly
  off-surface rectangle, and a scratch that cannot be grown each leave the
  surface exactly as it was. It lives here rather than in the window manager
  because the login screen frosts behind a selected account tile, and nothing
  in `lib/*` may depend on the window manager.

  A window's frost is blurred at **half resolution** (`halved`): the backdrop
  in a caller's *plane* is averaged two by two into cells on a grid anchored at
  the blurred rectangle's top-left, the cells are box-blurred by half the
  radius, and each pixel is spread back from the two cells nearest its centre
  along each axis, weighted three to one — laid as a three-slot stencil over
  the cells taken twice, so the spread runs in vector lanes. `blur_halved_from`
  writes that blur over **bands** of the rectangle, unmixed, into a surface
  placed anywhere over the plane, past its edges or not; `frost_halved_from`
  mixes it straight into the destination at a coverage asked at the
  destination's own coordinates; and `mix_from` mixes a retained blur back, so
  the two routes write the same pixels to the bit, which is how the compositor
  keeps a window's blur in a field and lays its frost from it wherever the
  window moves. The blur at a pixel depends on the backdrop and the radius
  alone, never on the bands it is written in: `halved_reference` spells the
  definition out plainly (behind `test-util`), and the tests hold every band
  shape, field placement, rectangle anchor and runner to it. A frost reads its
  backdrop, and a change to the backdrop reaches into it, only within
  `halved_reach(radius)` = `2·⌊radius/2⌋ + 2` of the bands, which is what lets
  the compositor compose just that reach of it and stale no more of a field. A
  radius of `0` is the backdrop itself, on either route. Against the
  full-resolution blur it replaced, on a screen-sized plane on the host, a
  Switchboard-sized field at the window radius costs 1.32 ms rather than 3.30
  and a margin slab a third to a half as much.

  Underneath, the cells are blurred by the full-resolution banded blur, which
  writes each band exactly as the whole blur writes it — samples replicate at
  the *rectangle's* edges, so a band is never a smaller blur of a smaller
  rectangle — and takes bands that overlap, as the cells of bands side by side
  do at their seams: a strip always holds a row of every band. Every band's
  horizontal pass is taken before any is laid, because a band's neighbourhood
  reaches into the bands beside it and what it must read there is the
  backdrop. The horizontal pass is written into the cell plane and the vertical
  pass runs a strip of rows at a time, each column piece carrying its running
  sums from strip to strip and the strips keeping to the rows the bands cover,
  so nothing in `BlurScratch` grows with a frost's area: `reserve_halved` sizes
  it once for an output and a runner — the cell plane, the spread's lines and
  the cell blur's lines, sums and strip — and a scratch reserved for fewer
  participants spreads a frost less widely rather than refusing it. A parallel
  pass draws its pieces from the iterator that splits them off
  (`tairix_parallel::for_each_drawn`), so a frost within the reservation
  allocates nothing at all (`tests/frost_allocations.rs`). `wipe`
  overwrites what its last frosts left in it — a picture of what they
  frosted — and keeps the reservation.

  Each pass costs a load, a running-sum update, a multiply and a store per
  sample. The window is the same size for every output — replicated edges keep
  the divisor at `2·radius + 1` — so the divisor is resolved **once per pass**
  into a fixed-point reciprocal instead of dividing four times per pixel per
  pass, which was the dominant cost of a frosted window. The reciprocal is
  *exactly* the divide, not an approximation: the `Reciprocal` rustdoc carries
  the proof and `blur_tests` checks its condition for every window size the
  blur uses, plus that a size above the cutoff genuinely breaks it. The output slot
  and the two samples the sliding window trades are each monotone along the
  line, so all three are walked as strided iterators and the furthest offset
  any can reach is bounds-checked once per line rather than per sample. Blurred
  output is byte-identical to a naive `O(area·radius)` average, which
  `blur_tests` asserts over a spread of shapes and radii including the
  single-row, single-column and radius-wider-than-the-region cases.
- `blend_span` — composite a run of source pixels over a run of destination
  pixels, each source scaled by a factor on its way in and both roundings
  taken at the row's ordered dither. This is the crate's **one span
  composite**, and every blended run in the desktop goes through it: a blit,
  and the window manager laying a translucent window's row over the picture
  beneath it, are the same walk, so a blended pixel is the same arithmetic
  wherever it comes from. The two slices are paired by position and the
  shorter ends the walk; the dither is read at each pixel's own *surface*
  column, so a run split anywhere writes exactly what the whole run wrote and
  a moving segment boundary can never leave a seam (`color_tests`).
  The walk is whole eight-pixel tiles and then the remainder, because eight is
  the dither's period: the biases are resolved once per span and the loop
  derives no surface column, so the overflow-checked counter that used to carry
  a panic branch through the inner loop is gone.
  `dither_tiles` is the same walk for the paints whose source is one colour
  rather than a second span (a translucent plate, a wash).
- `blend_solid_span` — `blend_span` for a run whose source is one colour, over
  that same tiled walk and the same per-pixel arithmetic. A window's backdrop
  plate is laid beside its client's own run on the same row, so the two must
  round identically at every column or the seam between them would show;
  `color_tests` pins it against the paired blend over a repeated colour.
- `mix_span` — the crate's one mixer, `mix`, a run at a time: a destination
  run takes a weight of the way from one source run to another, over the same
  tiled walk at the same dither. One picture dissolving into another whose
  earlier frames it has overwritten — the ray-traced screensaver fading a
  change in — needs both ends each frame, and mixing them in one pass reads
  two runs and writes one where copying one end and compositing the other
  over it walks the destination twice and rounds twice: measured, it is about
  half the cost. Its two ends are copies, so a dissolve's first and last
  frames are exactly its pictures (`color_tests`).
- `cover_span` — one colour laid over a run through a mask, each pixel's
  coverage its factor: what a scan-converted fill, a glyph and a text shadow
  lay on a row.
- `Surface::blit` — composite one surface over another through `blend_span`,
  clipping a negative origin or an over-large source, so a
  transparent-background sprite (a rasterised cursor or icon) lays onto the
  destination without a rectangular halo.
- `Surface::overwrite` — the same walk, but each source pixel **replaces**
  the pixel it lands on. A snapshot is a copy, not a composite: the window
  manager retains the backdrop beneath a translucent or blurred window with
  this, and at a screenful a frame the difference between a row copy and
  reading and blending every pixel is worth having. Sharing one geometry walk
  with `blit` is what keeps the two clipping identically.
- `Surface::blit_desaturated` — the same walk with each source pixel pulled
  toward its own luminance first (`Pixel::desaturate`: BT.601 luma, `255`
  identity, `0` pure grey). One definition of saturation reduction, applied on
  the way in, so a caller that draws the same sprite hot and greyed — a window
  title bar's identity icon, focused and not — keeps one cached copy of it.
- `Color::luma` — how light a colour reads, as that same BT.601 luma: the one
  definition a pixel is greyed toward and a caller weighs colours by.
- `Surface::blit_tinted` — the same walk taking the source's *alpha* as
  coverage and drawing a caller's colour through it, arithmetically identical
  to filling the shape that mask was rasterised from in that colour. That
  equivalence is the point: coverage is the expensive half of a vector glyph
  and does not depend on the colour, so a monochrome shape is resolved once,
  untinted, and then drawn in any theme colour rather than re-rasterised per
  colour or per frame.
- `Surface::blit_transformed` — a picture drawn through an `Affine`, the one
  transformed blit: each destination pixel it can touch maps its centre back
  and samples the source bilinearly in premultiplied space (`bilinear_weights`,
  the four weights every bilinear sample shares, counted out of
  `BILINEAR_ONE` an axis and brought back by `BILINEAR_SHIFT`), everything
  outside the source transparent, so a turned edge anti-aliases against what lies
  beneath it. A transform that collapses area draws nothing. The source is
  any `Picture`: a `Surface`, or a `Mosaic` of equal power-of-two square tiles,
  some absent, sampled across their seams as the one picture they make — a
  tiled view's cache drawn scaled. A transform that only scales and moves
  works each column's and row's sampling position out once and reads each
  source row a run at a time, the same samples to the bit as the general
  path, about four times faster; both lay their runs with `blend_span`.
- `Surface::blit_framed` — the same walk covering exactly the source's
  rectangle: it samples no further out than the edge pixels, so a picture
  magnified keeps its edge colour, and weighs each destination pixel by how
  far the rectangle's edges lie from its centre along each axis — exactly the
  share of it the rectangle covers where the picture stands upright — so the
  edge is anti-aliased once and never against the picture's own outside. The
  scaled and the general paths stay the same bits. It is how a picture placed
  in a document is drawn.
- `Pyramid` — a picture and each halving of it, rounded up, down to a pixel,
  each reduced from the one above by the shared area-average filter; the
  levels below take a third of the picture's memory again. `level_for` picks
  the smallest level whose pixels are at least half a destination pixel, so
  bilinear samples a destination pixel apart weigh every pixel and a picture
  drawn far smaller is averaged rather than aliased. A `Node::Image` is drawn
  from the level its narrowest scale calls for, through `blit_framed`, its
  opacity the blit's strength; the pyramid is shared behind `Arc`, so a tree
  holding a picture copies it for a pointer.
- `Surface::blit_faded` — the same walk with each source pixel weakened to a
  strength as it lands, so an opaque source mixes the destination toward it in
  exactly that proportion. One picture dissolving into another is this: the
  desktop paints the arriving wallpaper and lays the ground that was on screen
  over it at the inverse strength. Weakening on the way in leaves the source
  untouched, so neither end of a crossfade is copied to be faded, and the two
  ends (`0` and `255`) cost nothing.
- `Surface::blit_rounded` — the same walk confined to the rounded rectangle the
  source spans: a pixel outside it is not drawn and one on a corner arc lands
  at the fraction the arc covers, through the one `round_rect_coverage` every
  rounded fill uses, so a picture's corners match the rim drawn around it. A
  source pixel whose alpha is nought lays nothing on a corner row as on any
  other.
- `Surface::fill_vertical_gradient` — a top-to-bottom colour ramp, one span
  fill per row. Interpolation is in *straight* alpha, so a ramp that fades out
  keeps its hue instead of being dragged toward black. The ramp is evaluated in
  the rectangle's own coordinates, so a clipped gradient shows the band the
  whole rectangle would have had rather than a re-scaled one. This is the
  crate's one *wash*, and washes round differently from every other paint — see
  below.
- `Surface::wash_region` — the masked sibling of the ramp above, for a wash
  whose strength varies in *two* dimensions rather than only down the rows: the
  caller supplies a `Fn(u32, u32) -> u8` coverage over the rectangle's own
  coordinates (the same shape `frost_region` takes) and the colour's alpha is
  scaled by it per pixel. One primitive therefore serves a ramp, a rounded
  silhouette, or the two multiplied together — a title bar's hue fading along
  the band *and* confined to the window's corner arc — and no consumer grows
  coverage arithmetic of its own. Fully uncovered pixels are left bit-identical,
  so a mask that answers `0` over most of its rectangle costs only what it
  paints.
- `Surface::wash_ring` / `Surface::frame_ring` (`ring`) — the band `thickness`
  pixels wide inside a rounded rectangle whose top and bottom corners may
  round differently (`Ring`). Each row is walked only from where the outer
  shape first reaches in to where the inner one covers it wholly, both read
  from the rounded-rectangle coverage itself, so a ring costs the band's area
  rather than the rectangle's — a circle's as much as a plate's — and a
  pixel's tone is worked out only for an ink that shades by it. `wash_ring`
  lays it on the wash path:
  `RingInk::Solid` one colour, `RingInk::Bevel` a light and a shade chosen per
  pixel by how squarely the edge's outward normal faces a key light at the
  upper left — so one primitive is a bevelled window rim, a heavy-contrast
  outline or a focus ring that follows a plate's corners. `frame_ring` lays it
  as a plate's *edge*, last: what was painted survives inside the inner edge,
  becomes the rim across the band and is cleared outside the outer edge, each
  with one anti-aliased edge, so a surface can lay its ground square, seat
  controls that do not know its shape, and still end exactly the plate a
  rounded fill laid first would have made.
- `Surface::dominant_color` — the one hue most of a surface's visible, coloured
  pixels carry, or `None` when it carries none. The mode of a coarse hue
  histogram, each pixel voting for its sextant twelfth weighted by its own alpha
  and chroma, rather than a mean — two complementary halves average to grey and
  an icon's colour is not grey. Chroma is also the test for having a hue at all,
  so greyscale and transparent input answer `None`. What a title bar takes its
  wash from; integer arithmetic over a fixed table, so it allocates nothing.
- `Surface::mask_to_round_rect` — confine content already painted on a surface
  to a rounded shape: everything outside is cleared and corner pixels are
  scaled by the shared coverage. This is what a *fill* cannot do — a rounded
  fill over the corners would leave an opaque frame, not a transparent one —
  so a control that draws its own square plate can be reshaped into a stadium
  after the fact (`lib/greeter`'s secret pill).
- `round_rect_coverage` — the single anti-aliased rounded-rectangle coverage
  definition, supersampled with a fast interior path so its own cost is the
  corner area, not the whole rectangle. The window manager's corner mask,
  `Surface::fill_round_rect`'s Reactive Alloy control plates, and the mask
  above all round through this one function, so they never drift apart
  (`AGENTS.md` §2.2).
- `round_rect_radius` — the radius that coverage actually rounds by: the
  requested one clamped to half the shorter side, and never past
  `MAX_DRAWING_EXTENT`, so the supersampled distances square exactly for any
  rectangle a caller names. A caller reasoning about
  *where* a shape's corners are — which rows carry an arc at all, as the
  compositor asks per window row — reads the clamp rather than restating it.
- `RoundRect` — a rectangle rounded by a radius: its `coverage`, its
  `corner_reach` (the clamped radius) and whether a row `clips_row`. A
  window's silhouette, its client's cut and a shadow caster's shape are each
  one. `ROUND_RECT_SUBSAMPLES` and `ROUND_RECT_SCALE` are the coverage's grid,
  read by the pinned passes that evaluate it on a device.
- `Body` — what a window holds at one pixel of a frame, its client's pixel
  and the cut's coverage there and its furniture's pixel, and what it `laid`
  there at an opacity: a client pixel the cut leaves partly uncovered gives
  way to the furniture, and only where there is none does the coverage
  anti-alias the client's edge. The compositor's per-column path and the
  pinned `body` pass both lay through it.
- `drop_shadow` — the drop shadow beneath a floating surface: its silhouette
  dropped by its reach and softened by a biweight kernel, exact by linearity
  as a separable `H·V` term less four blurred corner notches. A `DropShadow`
  holds one level's kernel, straight-edge profile and notch tiles; `Caster`
  is a surface's bounds, silhouette and opacity; `shadow_row` casts a row at
  one level or crossfades two while a surface eases between them, and
  `ShadowRow::blend_into` lays it, its straight-edge and solid runs bit for
  bit the per-pixel evaluation. `shadow_reach` holds a reach to `MAX_REACH`;
  `DropShadow::ramp` and `notch` hand a device the tables.
- `RowReducer` — the reducing arm of that resampler fed a source a row at a
  time, so a decoder reduces a picture it never holds (see "The resampler").
- `Surface::resample_window_into` / `resample_reach` — one window of a
  surface's whole resample written into a destination the caller holds, in
  bands across a job runner, and the destination samples a change to some
  source samples reaches: the pair a compositor drawing a desktop smaller than
  its output resamples each frame's damage through.
- `ResamplePlan` — the taps that window is filtered through, both axes, as a
  device filtering it is handed them: `AxisTaps` per column and per row, each
  a source pixel and a weight in `RESAMPLE_SHIFT` binary places, and whether
  the plan only copies.
- `resample` / `resample_window` / `Surface::resampled` — the single image
  resampler the whole desktop scales through: the icon pipeline fitting a
  bundle's artwork into a slot, the wallpaper pipeline placing a photograph
  onto a screen, and the taskbar's picker scaling a window's frame into a
  thumbnail are the same arithmetic, so there is one implementation rather
  than one per consumer (`AGENTS.md` §2.2). Separable, integer, and filtered
  in **premultiplied** space so a transparent neighbour can never bleed its
  colour into an opaque pixel. The first two take and return straight-alpha
  bytes (the interchange form a decoder produces); the third takes and returns
  `Surface`s in the premultiplied space they already store, so scaling a
  surface costs no conversion round trip. See "The resampler" below.
- `SharpScaler` / `SharpError` — the frame scaler: an opaque picture that
  changes every frame, an emulated screen, enlarged into a rectangle with its
  pixels kept square, each source pixel a block of whole output pixels and only
  the output pixel at a block's edge blended; a shrink is plain bilinear. Taps
  are kept per pair of sizes, `draw` takes the target rows to draw, and
  `rows_reached` the rows a change to some source rows redraws; a source row
  alike the one beside it is enlarged once. It is not the
  resampler: that is exact and per asset, this is a copy almost everywhere and
  per frame.
- `Surface`'s `tairix_reclaim::CachedBytes` impl — the one measurement of a
  surface's retained heap size (its pixel buffer) and the one wipe that
  clears it to fully transparent black before release. The window manager's
  and the taskbar's rasterisation caches are `tairix_reclaim::ReclaimCache`
  instances (`plans/SMARTRAM.md` section 6.4) built from the shared desktop
  cache policy (`tairix_reclaim::desktop`); a `Surface` plugs into that
  bounded, pressure-governed cache through this one impl rather than each GUI
  crate measuring or wiping it separately (`AGENTS.md` §2.2). Rasterisation
  caching itself — budgeting, generation invalidation, pressure-forced
  shrinking, zero-on-release — lives entirely in `lib/reclaim`; this crate
  only supplies the rendered value the cache holds.

There is exactly one definition of the colour algebra here, so it is never
duplicated into a sibling crate (`AGENTS.md` §2.2). A colour value — a theme's
`Rgba`, or an opaque `Rgb` — meets that algebra at a single edge,
`From<Rgba> for Color` and `From<Rgb> for Color`, which is why this crate
depends on `lib/colour`: the conversion is owned in one place rather than
re-implemented by each consumer.

Every fill and `blit` writes a row at a time: the destination row's starting
index is computed once, then the rest of the row is read or written through
plain slice iteration rather than a per-pixel bounds check and index
recomputation. This keeps the cost of a fill or a blit proportional to the
shape it draws — a clipped rectangle, a polygon's bounding box, or the
overlap between source and destination — never the whole canvas.

`fill_round_rect` is the union of full-coverage spans and the four
`radius`×`radius` corner squares, because only a corner pixel can be partially
covered. An interior row, and the middle span of a corner row, take the same
whole-span path `fill_rect` uses; only a corner pixel evaluates
`round_rect_coverage`. A rounded panel therefore costs a rectangle fill plus
its corners — at a 12-pixel radius that is 576 corner pixels however large the
panel is — rather than a coverage evaluation per pixel.

A fully opaque source keeps none of the destination, so `Pixel::over` returns
it unchanged and a full-coverage opaque span is a single slice fill rather
than a per-pixel blend. A translucent source still takes the general
Porter–Duff path — as a *run* through `blend_span`, so the layer decision,
the coordinate conversion, and the bounds checks around the arithmetic are
paid once per run rather than once per pixel. Measurement is what settled
that shape: in the window manager's composite the arithmetic itself was
under half the cost of a blended pixel, and the dispatch around it the rest.

`row_span_mut` is the row-at-a-time write seam for a consumer that composites
through a mask of its own — `lib/font`'s glyph blitter scales a text colour by
a coverage bitmap through it — so such a consumer also pays one bounds check
and one index computation per row instead of per pixel. It returns the column
the span really starts at, so a caller pairing it with its own mask advances
that mask by whatever leading columns the clip withheld.

## Rounding, and why a translucent paint dithers

Every operator here rounds at a caller-chosen point: `div255_biased(value,
bias)` is the one divide, and `ROUND_NEAREST` (127) *is* nearest rounding,
because a quotient's fractional part is a multiple of 1/255 and can never fall
exactly half way. `div255`, `Pixel::over`, `Pixel::scale_alpha` and the mixer
are that same arithmetic at that same bias, so naming the rounding point added
no second definition and moved no existing pixel.

It matters because compositing into 8 bits *loses* levels: a source of alpha
`a` admits only `256 - a` of the 256 the destination held. Round every pixel
of a large translucent field the same way and a smoothly varying picture under
it resolves into flat plateaus with a hard step between them — banding. No
extra arithmetic precision fixes it; the levels to say it with are gone.

So a **translucent composite into a surface** rounds at a per-pixel bias from
the ordered (Bayer 8×8) `DitherRow`: a value between two levels lands on the
lower one in some pixels and the higher one in others, and the area mean
carries the fraction. A heavy wash over a 64-row ramp keeps 37 of its 64 tones
apart where a fixed rounding kept nine. That covers the gradient wash, a
translucent `fill_rect`/`fill_round_rect` plate and its anti-aliased arc, and
`frost_region`'s mix-back — one rule, no exceptions to remember. The
compositor (`userland/gui/wm`) reads the same `DitherRow` at each pixel's
screen position, so a window blended over the wallpaper rounds exactly as a
wash over it would.

Three properties make it safe to apply everywhere:

- The bias is a pure function of the pixel's **surface** coordinates, so frames
  are reproducible, two spans that meet cannot seam, and a rectangle
  recomposited on its own lands where the whole-surface pass would have put it.
- The tile's mean bias is exactly `ROUND_NEAREST`, so a dithered paint neither
  lightens nor darkens what it covers, and no pixel is ever more than one level
  from the undithered answer.
- A wash of the colour already underneath it is exactly the identity at every
  bias, so a flat backdrop gains no noise from a paint it cannot see.

An *opaque* source keeps none of the destination, so it stays a slice fill with
no dither work at all — which is also why the compositor's opaque-run copy path
is untouched.

## Why the operators are `#[inline]`

The per-pixel operators (`div255_biased`, `Pixel::over_biased`,
`scale_alpha_biased`, `premultiply`/`unpremultiply`, `mix`, `DitherRow::bias`)
carry `#[inline]`, and it is load-bearing rather than decorative. The desktop's
userland crates are built with many codegen units and no link-time optimisation
in the profile the debug image and `cargo xtask bench` both use, so without it
each of these becomes an out-of-line call **per pixel** — two of them per
blended pixel through `blend_span` — and no loop around them can be
specialised, let alone vectorised. Measured on the bench harness, restoring the
inlining and hoisting the span counter took a full-screen opaque blit from 1.96
to 0.90 ns/px and a translucent window stack from 7.69 to 5.69 ns/px.

## The vector kernels (`accel`)

Three per-pixel families have packed candidates, each chosen per process by
`lib/cpuops` on the capability axis (`plans/FIX-DESKTOP-SPEEDUP.md` Stage F):

| Family | Entry points | Candidates |
|---|---|---|
| `raster-blend` | `blend_span`, `blend_solid_span`, `mix_span`, `cover_span`, the masked wash's row, and `wide::widen` | SSE2, NEON |
| `raster-blur` | the box blur's line pass, and the frost's column sums' add, slide and mean | SSE2, NEON |
| `raster-scan` | `leading_opaque`, `leading_translucent` | SSE2, NEON |

- **A candidate never changes a pixel.** A family resolves on first use
  against the feature set the process was delivered (`tairix_cpuops::Resolved`),
  taking a candidate only when its feature is present and it reproduces the
  portable kernel over the family's fixed vectors. With nothing delivered — a
  host test — the portable kernels run; `accel::resolve` takes a set of its own.
- **Exact by construction.** The blend's terms fit sixteen-bit lanes, where
  `div255` is `(x + 1 + (x >> 8)) >> 8`, exact for every such sum — the masked
  wash's weights are multiplied in that same form before its kernel runs; the blur's
  mean multiplies by `LaneDivisor`'s 32-bit reciprocal, exact for every window
  sum; the scan compares whole alpha bytes. A window too wide for that
  reciprocal could hold sums past 32 bits, where only the portable kernels'
  saturating arithmetic is defined, so it takes them (`accel::blur_for`).
- **A short row still takes the packed path.** The coverage-driven kernels
  (`cover`, `wash`) finish a tail shorter than their step by padding it to one
  whole step with nought coverage, which leaves a padding pixel as it was, and
  copying it back: a glyph's or a thin shape's few pixels a row are one vector
  step rather than a pixel at a time.
- **No crate source carries a target cfg.** `build.rs` emits `raster_sse2` or
  `raster_neon` from the vector unit the target itself carries
  (`tairix_buildcfg::vector_unit`), so every candidate is a safe function: its
  extension is part of the target's baseline, whoever calls it. The NEON
  kernels work a channel at a time and reach memory through `LD4`/`ST4`, which
  part a pixel's channels as they load it.
- **`unsafe` lives in the two kernel modules, `lent`'s view of bytes as pixels
  and its one borrow of a lender held until the surface drops, the column
  bands' row spans and their hand-off between threads, and the claim that four
  zero bytes are a pixel, alone.** The crate denies it elsewhere. The
  `accel::` tests miri interprets reach the SSE2 module, its `lent::` tests the
  view and its `columns::` tests the bands, written from several threads at
  once over surfaces made of zeroed memory; the NEON module is never compiled
  on the host, so the aarch64 guest vertical is what holds it to the portable
  kernels.
- **One number on every target.** `accel::conformance_digest` (the
  `conformance` feature) folds a fixed workload through the families in force:
  the host holds the portable and SSE2 kernels to `CONFORMANCE_DIGEST`, and the
  aarch64 guest vertical `raster_kernels_qemu_aarch64` holds the NEON ones to
  it. `tests/fuzz_kernels.rs` holds the resolved public calls — the frost's
  column kernels among them — to an oracle in the per-pixel operators.

riscv64 (no user vector state) and wasm32 (`simd128` is not in its baseline)
run the portable kernels.

## The resampler

`resample(src, region, w, h)` scales a rectangle of a straight-alpha RGBA8
image to a new size; `resample_window` produces any *rectangle* of that same
result, so a caller that cannot hold (or cannot transport, or does not want)
a whole destination builds the part it needs. Windows are computed from the
source and the filter plan alone, never from a previous one, so assembling
them yields byte-for-byte what one call would have produced and two windows
agree exactly where they meet.

`RowReducer` is the reducing arm fed a source a row at a time, in the order
a decoder produces the rows, top down or bottom up: it holds the destination
and two rows of sums, never the source, and produces byte for byte what
`resample` makes of the whole source. It only reduces, since with no axis
enlarged a source row reaches at most two destination rows, which is what
bounds it; `RowReducer::peak_bytes` states what one holds before it is built.

A caller that resamples every frame holds a `ResampleScratch` — the two
axis plans, the filtered-row cache and the accumulator row — and hands it to
`Surface::resample_into`, so each frame refills the buffers an earlier one
grew; every call replaces all of it before reading any, so nothing one
resample filtered reaches another. The one-shot entry points hold a scratch
for the call alone.

A caller that resamples only what changed — the compositor scaling a desktop
drawn smaller than its output, one damaged rectangle at a time — asks
`resample_reach` which destination samples a change to some source samples
reaches. It is answered from the footprints the filter itself reads, so the
window it names is every sample the whole resample would have changed, and
`Surface::resample_window_into` writes that window into the destination the
caller keeps, in bands across a `tairix_parallel::JobRunner` (one
`ResampleScratch` per band) once the window is large enough to pay for the
hand-off.

Both axes are windowed, which is what makes a zoom affordable: one
screen-sized rectangle of a picture scaled a hundredfold costs that
rectangle, and the scaled picture is never allocated. It is also what makes
panning exact — the destination is addressed in its own pixels, so moving by
one costs one, where a caller forced to name an integer *source* rectangle
could only move by the zoom factor.

Resampling is reconstruction followed by prefiltering, and which of the two
dominates is decided by the ratio between the extents — so the kernel is
chosen per axis by the direction that axis is going:

- **Reducing** — a destination sample is the exact area integral of the
  source over the footprint it covers, with *fractional* weights on the two
  partly-covered end samples. Aliasing-free at every ratio. The fractional
  ends are what matter: a filter averaging whole samples takes one source
  sample for some destination pixels and two for the next at a ratio of 1.4,
  and that alternation is visible as hard-edged, blocky texture across a
  photograph.
- **Enlarging (or 1:1)** — the destination samples the Catmull-Rom cubic
  through the source samples. Holding each source sample across the
  destination pixels it lands on — a sample-and-hold — reproduces the source
  grid as visible blocks, exactly the artefact a wallpaper drawn larger than
  its decoded source must not show. The cubic is interpolating, so at 1:1 its
  weights collapse to a single unit tap and the resample is an exact copy:
  no needless blur on the ratio callers hit most.

Both alpha spaces a desktop holds pixels in go through that one filter, each
read and written in its own space. Straight-alpha RGBA8 (`resample`,
`resample_window`) is premultiplied on the way in and divided back out on the
way out; premultiplied `Surface`s (`Surface::resampled`) multiply and divide
nothing, filtering the stored channels as they are — half the multiplies in
the inner loop, and no copy of the source. The two agree exactly on an opaque
image, which is a unit test, because both carry their samples at the same
scale under the fixed-point descale.

A plan whose two axes are both that identity is recognised as the copy it
is and answered by copying the region's rows. That is not a second filter:
it is the observation that premultiplying each channel by its alpha and
dividing it back out reproduces the byte it started from. The case is the
common one on a desktop, because a decode is asked for the size the
composition wants — a full-screen wallpaper decoded at screen size costs
1.2 ms this way against 24 ms filtered on the development host.

Weights are fixed-point and **normalised to sum to exactly one** per
destination sample, which keeps a flat region exactly flat — a rounding
residual spread across a large image would show as banding — and makes two
calls that should agree unable to drift the way floating point would.

Colour is filtered premultiplied and divided back out at the end, the only
correct way to filter an image with an alpha channel: a fully transparent
source pixel contributes its transparency but not its (meaningless) colour,
so artwork with transparent padding cannot drag that padding's colour into
its visible edge. The division rounds to nearest and happens *before* any
clipping, so the cubic's overshoot at an edge lands on the alpha where it
belongs rather than shifting the colour.

Cost is proportional to the source plus the destination, not to the ratio:
each axis is a small run of taps per destination sample, and the horizontal
pass is shared between the destination rows that read it. A plan holds each
tap's *resolved* source sample beside its weight — the edge clamp and the
index arithmetic are done once, when the plan is built, not per pixel — and
drops the tap columns that carry no weight for any destination sample, so a
plan sized for its worst sample does not charge every other sample for it.
A destination row's first contributing tap writes the accumulator and the
rest add to it, so a row never pays to clear a buffer it is about to
overwrite. Scratch memory is a fixed handful of window-width rows
however extreme the ratio, so
reducing a 4K photograph to a thumbnail costs no more working memory than
reducing it to a screen. Every entry point is total — degenerate geometry, a
region outside its image, a mis-sized output buffer, and a window past the
destination are typed refusals, never a panic or a partial write.

## The clip window

`Surface::with_clip(x, y, w, h, paint)` confines every write `paint` makes to
that rectangle and restores the enclosing window when it returns. This is how a
view bounds what it draws to the area it owns: the file manager's icon grid
paints its tiles inside its own item area, so nothing a tile draws can mark the
chrome above it or the scrollbar gutter beside it — the container states the
bound once instead of every drawing routine trimming its own geometry to an
edge. A clipped rounded rectangle keeps the corner arcs of the whole shape, and
a clipped glyph keeps its own metrics, because only the *writes* are withheld —
never the geometry, so a shape that straddles the edge is drawn correctly rather
than distorted.

Two properties make it safe to hand a clipped surface to code that does not know
it is clipped:

- **A nested window can only narrow.** `with_clip` intersects with the window
  already in force, so a control handed a clipped surface cannot paint its way
  back out to the area its host withheld.
- **There is one enforcement point.** Every write — `set`, the fills, the polygon
  scan converter, `blit`, and an external mask blitter — reaches pixels through
  `row_span_mut`, which tests the window and the surface bounds together. No
  primitive can honour the clip while another forgets it.

The clip also *saves* work rather than costing it: the admitted rows and columns
are resolved once per call, outside the row loop, so a sprite or fill mostly
outside a narrow window costs only the sliver that survives it.
`Surface::admitted` answers that for a whole block before anything is written,
so a caller composing through a buffer of its own — a frost, a glyph, a text
shadow — sizes and clips it to exactly what can land.

## The stated origin

`Surface::with_origin(x, y, paint)` paints as if the buffer were the rectangle
of a larger drawing whose top-left is the drawing's `(x, y)`: a window frame's
strip, or a scrolled view painting its content in the content's own
coordinates. A statement made inside another is relative to it — the offsets
add — so a scrolled view inside a strip still lands where both say. Every
primitive, and every external blitter through `admitted` and `row_span_mut`,
places its writes through the origin, so painting under one is pixel-identical
to the same rectangle of the whole drawing.

## Measuring it: `cargo xtask bench`

These primitives are per-pixel loops, so their cost is measured, never
guessed (`plans/FIX-DESKTOP-SPEEDUP.md` A.2):

```
cargo xtask bench                       # every family, the default budget
cargo xtask bench --filter blur         # one family
cargo xtask bench --iters 64 --rounds 9 # a longer, steadier budget
cargo xtask bench --portable            # the portable kernels, for comparison
```

The vector families are resolved against the host's own features first, as a
process resolves them against the set its kernel delivers, so the figures are
the kernels a process on the host would run; `--portable` measures the
baseline beside them.

It reports **ns per pixel** and **ns per frame** for `Surface::blit` (opaque
and translucent sources), `fill_round_rect`, `box_blur` and `frost_region`
over several radii, `resample`, the frame scaler (`sharp`), the scan-out
channel encode, and the window manager's whole-frame composite. The blur family also sweeps *aspect ratio at
constant area*, at two areas either side of L2, because the vertical pass
strides by `width` and that is what separates its memory traffic from its
per-pixel arithmetic — it measures flat, so the pass is not width-sensitive
(`plans/FIX-DESKTOP-SPEEDUP.md` D.6). The per-pixel figure divides by the pixels
the case genuinely touches — for `resample`, the *destination* pixels; for a
composited frame, the damage actually recomposited, which is why a 64×24
change behind a blurred window reports the several hundred thousand pixels
that change really costs.

The measurement is `lib/cpuops`'s existing bounded, median-of-rounds
`BenchHarness` with a host nanosecond clock injected through its
`CycleCounter` seam — there is no second timing loop. Quote numbers from a
`--release` build; a dev-profile figure is not evidence.

Wall-clock timings are load-dependent, so this is **not** a pass/fail gate and
no test asserts an elapsed time. CI may run it only as a smoke check that
every family still produces a number. The regression gates are the
deterministic work counters instead.

## Why it lives in `lib/`

Sibling userland GUI crates may not depend on one another (`AGENTS.md` §17.4),
so the rasteriser they both use belongs in `lib/*`. It depends only on
`lib/colour` (for the `From<Rgba>` edge and the hue `dominant_color` buckets
by), `lib/reclaim` (for the `CachedBytes`
trait `Surface` implements) and `lib/util` (for the bounded `no_std`
trigonometry and square root `Affine` and a radial gradient need), and is
depended on by the GUI crates, never the reverse — `Layer::Lib` in the §17.4
layering.

## Stability tier

`experimental` — the Stage 7 desktop rasterisation seam, consumed by the GUI
crates (`userland/gui/wm`, `userland/gui/taskbar`) and by the `lib/*` crates
that draw through it (text, cursors, icons, controls, the login screen). It is
`no_std` (with `alloc`).
`unsafe` only in the vector kernels, the lent view, the column bands and the
pixel's claim to be made of zeroed memory — miri interprets all but the NEON
kernels, which the aarch64 guest vertical holds to the portable ones — and no
`unwrap`/`expect`/`panic!` in production paths
(`AGENTS.md` §2.9).
