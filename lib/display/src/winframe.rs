//! Turning an application's pixels into the bytes a **window** frame holds,
//! and back.
//!
//! A window channel carries an app's pixels in one `shm`-granted frame laid out
//! by a [`DisplayMode`], exactly as the display service's scan-out frame is:
//! **premultiplied**, in the channel order the mode names, so the frame holds
//! the very pixels the app composed and neither side divides. Both directions
//! live here, once, over the same [`ChannelOrder`] the scan-out path resolves,
//! so nothing anywhere holds a second opinion about which byte is red.
//!
//! * [`encode`] — the app's side: a [`Surface`] out into the frame it granted
//!   the session, a byte-order copy.
//! * [`ClientFrame`] — the desktop's side: a presented frame read where it lies,
//!   a row at a time as the desktop is composed, every colour channel clamped to
//!   its alpha because the bytes are the client's, or every pixel opaque where the
//!   display shows the frame so.
//! * [`decode`] — a picture handed over once, copied in on the same terms.
//! * [`lay_opaque`] — the desktop's side for a picture that may not show what
//!   it covers, a screensaver's: every pixel laid opaque, at copy speed.
//!
//! Both directions are row-independent by construction — a row reads and writes
//! only its own pixels — so both are expressed over a [`JobRunner`]. An app
//! passes [`tairix_parallel::SERIAL`], deciding how much it presents; the
//! desktop, which must take whatever it is given, a real pool.
//!
//! # Fail closed
//!
//! Every index either direction will use is validated **before** the first
//! write, so a malformed or hostile geometry refuses the whole conversion
//! rather than leaving half a window converted. A format with no channel order
//! here is refused, never guessed: guessing renders the window in false colour.
//!
//! A conversion covers the surface's full extent; an active clip
//! ([`Surface::with_clip`]) narrows which pixels it reaches, which is the
//! caller's own choice rather than something this module second-guesses.

use core::ops::Range;

use tairix_abi::driver::display::{DamageRect, DisplayMode};
use tairix_abi::Errno;
use tairix_geometry::{Rect, Region};
use tairix_parallel::JobRunner;
use tairix_raster::{Pixel, RowBand, Surface};

use crate::region::SharedFrame;
use crate::scanout::ChannelOrder;

/// Bytes one pixel occupies in a window frame. The two orders this crate knows
/// are both four-byte, and a mode claiming otherwise is refused.
const PIXEL_BYTES: usize = 4;

/// Pixels below which a conversion is not worth splitting across cores.
///
/// A band carrying fewer than this pays more in dispatch than it saves, so a
/// small repaint — the common case once an app clips its damage — runs on the
/// calling thread with no atomics and no syscall. Four times the compositor's
/// grain, because a pixel here is a copy and a clamp where a composited pixel
/// is a blend.
const MIN_PARALLEL_BAND_PX: usize = 64 * 1024;

/// The validated shape of one conversion: the resolved channel order, the row
/// stride, and the damage rectangle's own bounds.
///
/// Resolved once per call so neither direction repeats the arithmetic per row,
/// and so the whole request is refused before a pixel moves.
struct Shape {
    order: ChannelOrder,
    stride: usize,
    /// First surface row of the rectangle.
    top: u32,
    /// One past the last surface row.
    bottom: u32,
    /// First surface column of the rectangle.
    left: u32,
    /// Columns the rectangle spans.
    columns: usize,
    /// Byte offset of the rectangle's first column within a frame row.
    first_byte: usize,
    /// Bytes the rectangle spans within a frame row.
    row_bytes: usize,
}

impl Shape {
    /// Validate `damage` against `mode` and a surface of `size`, and against
    /// `frame_len` bytes of frame.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for a format with no channel order, a pixel size
    /// other than four bytes, a rectangle reaching outside the surface, a row
    /// span wider than the stride, a frame too short for the rows the rectangle
    /// names, or any arithmetic that would overflow.
    fn resolve(
        mode: &DisplayMode,
        size: (u32, u32),
        damage: DamageRect,
        frame_len: usize,
    ) -> Result<Self, Errno> {
        let order = ChannelOrder::for_format(mode.format).ok_or(Errno::OutOfRange)?;
        if mode.format.bytes_per_pixel() as usize != PIXEL_BYTES {
            return Err(Errno::OutOfRange);
        }
        let right = damage
            .x
            .checked_add(damage.width_px)
            .ok_or(Errno::OutOfRange)?;
        let bottom = damage
            .y
            .checked_add(damage.height_px)
            .ok_or(Errno::OutOfRange)?;
        if right > size.0 || bottom > size.1 {
            return Err(Errno::OutOfRange);
        }
        let stride = mode.stride_bytes as usize;
        let columns = damage.width_px as usize;
        let first_byte = (damage.x as usize)
            .checked_mul(PIXEL_BYTES)
            .ok_or(Errno::OutOfRange)?;
        let row_bytes = columns.checked_mul(PIXEL_BYTES).ok_or(Errno::OutOfRange)?;
        if first_byte.checked_add(row_bytes).ok_or(Errno::OutOfRange)? > stride {
            return Err(Errno::OutOfRange);
        }
        // The band split chunks whole frame rows, so every row the rectangle
        // names has to be there. A window frame is `stride × height` and the
        // rectangle is inside the surface's height, so this holds for every
        // well-formed present and refuses every other.
        if (bottom as usize)
            .checked_mul(stride)
            .ok_or(Errno::OutOfRange)?
            > frame_len
        {
            return Err(Errno::OutOfRange);
        }
        Ok(Self {
            order,
            stride,
            top: damage.y,
            bottom,
            left: damage.x,
            columns,
            first_byte,
            row_bytes,
        })
    }

    /// Rows the rectangle spans.
    fn rows(&self) -> usize {
        usize::try_from(self.bottom.saturating_sub(self.top)).unwrap_or(0)
    }

    /// Columns as the extent a row borrow is asked for.
    fn width(&self) -> u32 {
        u32::try_from(self.columns).unwrap_or(u32::MAX)
    }

    /// How many rows each band carries.
    ///
    /// The grain is a pixel budget expressed in this rectangle's own rows, so a
    /// narrow rectangle needs many rows to reach it and a wide one needs few —
    /// the rule the compositor splits a composite by.
    fn rows_per_band(&self, runner: &dyn JobRunner) -> u32 {
        let rows = self.rows();
        let count = tairix_parallel::bands(
            runner,
            rows,
            MIN_PARALLEL_BAND_PX.div_ceil(self.columns.max(1)),
        );
        tairix_raster::band_rows(rows, count)
    }

    /// Byte range of surface row `y`'s span, within a frame slice whose first
    /// row is `base_row`.
    fn frame_span(&self, base_row: u32, y: u32) -> Option<Range<usize>> {
        let local = usize::try_from(y.checked_sub(base_row)?).ok()?;
        let start = local
            .checked_mul(self.stride)?
            .checked_add(self.first_byte)?;
        Some(start..start.checked_add(self.row_bytes)?)
    }

    /// The frame bytes of the rows the rectangle names.
    fn region<'a>(&self, frame: &'a mut [u8]) -> Option<&'a mut [u8]> {
        let start = (self.top as usize).checked_mul(self.stride)?;
        let end = (self.bottom as usize).checked_mul(self.stride)?;
        frame.get_mut(start..end)
    }
}

/// The damage rectangle a client-space `rect` names, clipped to `mode`'s
/// surface, or `None` when nothing of it survives the clip.
///
/// An app that presents what it repainted holds that as a [`Rect`] in its own
/// coordinates — the very rectangles its controls reported — while the protocol
/// carries a [`DamageRect`] the session refuses outside the surface. Clipping is
/// therefore the app's own fail-closed step, with one definition here, beneath
/// every presenter, rather than a copy per app, and `None` says there is nothing to present at all.
#[must_use]
pub fn damage_in(mode: &DisplayMode, rect: Rect) -> Option<DamageRect> {
    let clipped = rect.intersection(&Rect::new(0, 0, mode.width_px, mode.height_px));
    let (x, y) = clipped.surface_origin()?;
    Some(DamageRect {
        x,
        y,
        width_px: clipped.width,
        height_px: clipped.height,
    })
}

/// Write `damage`'s pixels of `surface` into `frame` (laid out per `mode`) as
/// the premultiplied bytes a window frame holds.
///
/// This is what an app calls before it presents: it converts exactly the
/// rectangle it is about to declare, because that is the only rectangle the
/// session copies — everything outside it stays as the last frame left it.
///
/// # Errors
///
/// Any [`Errno`] the shape validation reports. Nothing is written on a refusal.
pub fn encode(
    surface: &Surface,
    frame: &mut [u8],
    mode: &DisplayMode,
    damage: DamageRect,
    runner: &dyn JobRunner,
) -> Result<(), Errno> {
    let shape = Shape::resolve(
        mode,
        (surface.width(), surface.height()),
        damage,
        frame.len(),
    )?;
    if shape.rows() == 0 || shape.columns == 0 {
        return Ok(());
    }
    let per_band = shape.rows_per_band(runner);
    let band_bytes = usize::try_from(per_band)
        .ok()
        .and_then(|rows| rows.checked_mul(shape.stride))
        .ok_or(Errno::OutOfRange)?;
    let top = shape.top;
    let region = shape.region(frame).ok_or(Errno::OutOfRange)?;
    let bands = region
        .chunks_mut(band_bytes)
        .enumerate()
        .map(|(index, bytes)| EncodeBand {
            base_row: top.saturating_add(
                u32::try_from(index)
                    .unwrap_or(u32::MAX)
                    .saturating_mul(per_band),
            ),
            bytes,
        });
    tairix_parallel::for_each_drawn(runner, bands, &|mut band| {
        encode_band(&shape, surface, &mut band);
    });
    Ok(())
}

/// One band of an [`encode`]: the frame bytes of a contiguous run of rows, and
/// the first surface row they belong to.
struct EncodeBand<'a> {
    base_row: u32,
    bytes: &'a mut [u8],
}

/// Encode every row of one band.
fn encode_band(shape: &Shape, surface: &Surface, band: &mut EncodeBand<'_>) {
    let held = u32::try_from(band.bytes.len() / shape.stride.max(1)).unwrap_or(u32::MAX);
    let last = shape.bottom.min(band.base_row.saturating_add(held));
    for y in band.base_row..last {
        let (Some(span), Some((_, source))) = (
            shape.frame_span(band.base_row, y),
            surface.row_span(y, shape.left, shape.width()),
        ) else {
            continue;
        };
        let Some(target) = band.bytes.get_mut(span) else {
            continue;
        };
        let _ = shape.order.encode_run(source, target);
    }
}

/// Convert `damage`'s pixels of `frame` (laid out per `mode`) into `surface`,
/// each colour channel clamped to its alpha.
///
/// # Errors
///
/// Any [`Errno`] the shape validation reports. Nothing is written on a refusal.
pub fn decode(
    frame: &[u8],
    surface: &mut Surface,
    mode: &DisplayMode,
    damage: DamageRect,
    runner: &dyn JobRunner,
) -> Result<(), Errno> {
    convert(
        frame,
        surface,
        (mode, damage),
        runner,
        &|order, from, into| {
            let _ = order.decode_run(from.as_chunks().0, into);
        },
    )
}

/// How one row of a frame is converted into a surface's.
type ConvertRow<'a> = dyn Fn(ChannelOrder, &[u8], &mut [Pixel]) + Sync + 'a;

/// Convert the pixels `damage` names of `frame`, laid out per `mode`, into
/// `surface` through `convert_row`, in bands across `runner`.
fn convert(
    frame: &[u8],
    surface: &mut Surface,
    (mode, damage): (&DisplayMode, DamageRect),
    runner: &dyn JobRunner,
    convert_row: &ConvertRow<'_>,
) -> Result<(), Errno> {
    let size = (surface.width(), surface.height());
    let shape = Shape::resolve(mode, size, damage, frame.len())?;
    if shape.rows() == 0 || shape.columns == 0 {
        return Ok(());
    }
    let per_band = shape.rows_per_band(runner);
    tairix_parallel::for_each_drawn(
        runner,
        surface.row_bands_mut(shape.top..shape.bottom, per_band),
        &|mut band| convert_band(&shape, frame, &mut band, convert_row),
    );
    Ok(())
}

/// Lay `damage`'s pixels of `frame` (laid out per `mode`) into `surface`, every
/// one opaque whatever alpha it carries, across `runner`.
///
/// For a picture that may not show what it covers. Its damage is the frame's
/// own and bounds the change, so nothing is compared: the conversion is a
/// byte-order copy of every pixel named.
///
/// # Errors
///
/// Any [`Errno`] the shape validation reports. Nothing is written on a refusal.
pub fn lay_opaque(
    frame: &[u8],
    surface: &mut Surface,
    mode: &DisplayMode,
    damage: DamageRect,
    runner: &dyn JobRunner,
) -> Result<(), Errno> {
    convert(frame, surface, (mode, damage), runner, &lay_row_opaque)
}

/// Convert one row, every pixel opaque.
fn lay_row_opaque(order: ChannelOrder, from: &[u8], into: &mut [Pixel]) {
    let _ = order.decode_opaque_run(from, into);
}

/// [`lay_opaque`] for every pixel of `damage` inside `mode`'s surface, each
/// rectangle checked before a pixel is written, so a refusal writes nothing.
/// The rows the region spans are laid in one pass of bands across `runner`,
/// each band laying its own rows of every rectangle that reaches it.
///
/// # Errors
///
/// Any [`Errno`] the shape validation reports for any of the rectangles.
pub fn lay_opaque_region(
    frame: &[u8],
    surface: &mut Surface,
    mode: &DisplayMode,
    damage: &Region,
    runner: &dyn JobRunner,
) -> Result<(), Errno> {
    let size = (surface.width(), surface.height());
    let Some(lay) = RegionLay::plan((mode, size, frame.len()), damage, runner, |_| Ok(()))? else {
        return Ok(());
    };
    tairix_parallel::for_each_drawn(
        runner,
        surface.row_bands_mut(lay.rows.clone(), lay.per_band),
        &|mut band| {
            for shape in lay.reaching(&band.rows()) {
                convert_band(&shape, frame, &mut band, &lay_row_opaque);
            }
        },
    );
    Ok(())
}

/// [`lay_opaque_region`] into `target` rather than a surface: a display's own
/// frame, `stride` bytes a row in `order`, so a picture covering the output
/// reaches the memory the display shows with no copy between. Every pixel is
/// opaque whatever alpha it carries, and the region's rows are laid in bands
/// across `runner`.
///
/// # Errors
///
/// Any [`Errno`] the shape validation reports for any of the rectangles, and
/// [`Errno::OutOfRange`] for one `target` cannot hold. Nothing is written on a
/// refusal.
pub fn lay_opaque_into(
    frame: &[u8],
    mode: &DisplayMode,
    (target, stride, order): (&mut [u8], usize, ChannelOrder),
    damage: &Region,
    runner: &dyn JobRunner,
) -> Result<(), Errno> {
    lay_rows_into(frame, mode, (target, stride, order), damage, runner).map(|_| ())
}

/// Lay `damage`'s rows of `frame` into `target`, `stride` bytes a row in
/// `order`, every pixel opaque, in bands across `runner`, every rectangle
/// checked before a pixel is written: answering whether each was opaque as it
/// was read.
fn lay_rows_into(
    frame: &[u8],
    mode: &DisplayMode,
    (target, stride, order): (&mut [u8], usize, ChannelOrder),
    damage: &Region,
    runner: &dyn JobRunner,
) -> Result<bool, Errno> {
    let size = (mode.width_px, mode.height_px);
    let held = target.len();
    let fits = |shape: &Shape| {
        let last_row = usize::try_from(shape.bottom.saturating_sub(1)).ok();
        let reach = last_row
            .and_then(|row| row.checked_mul(stride))
            .and_then(|start| start.checked_add(shape.first_byte))
            .and_then(|start| start.checked_add(shape.row_bytes));
        if shape.first_byte + shape.row_bytes > stride || reach.is_none_or(|reach| reach > held) {
            return Err(Errno::OutOfRange);
        }
        Ok(())
    };
    let Some(lay) = RegionLay::plan((mode, size, frame.len()), damage, runner, fits)? else {
        return Ok(true);
    };
    let band_bytes = usize::try_from(lay.per_band)
        .ok()
        .and_then(|rows| rows.checked_mul(stride))
        .ok_or(Errno::OutOfRange)?;
    let from = usize::try_from(lay.rows.start)
        .ok()
        .and_then(|top| top.checked_mul(stride));
    let Some(region) = from.and_then(|from| target.get_mut(from..)) else {
        return Err(Errno::OutOfRange);
    };
    let bands = region.chunks_mut(band_bytes).zip(
        lay.rows
            .clone()
            .step_by(usize::try_from(lay.per_band).unwrap_or(usize::MAX)),
    );
    let passed = tairix_parallel::fold_drawn(
        runner,
        bands,
        true,
        &|(bytes, first)| {
            let mut passed = true;
            let within = first..first.saturating_add(lay.per_band).min(lay.rows.end);
            for shape in lay.reaching(&within) {
                for y in shape.top.max(within.start)..shape.bottom.min(within.end) {
                    let local = usize::try_from(y - first).unwrap_or(usize::MAX);
                    let at = local
                        .saturating_mul(stride)
                        .saturating_add(shape.first_byte);
                    let (Some(source), Some(row)) = (
                        shape.frame_span(0, y).and_then(|span| frame.get(span)),
                        bytes.get_mut(at..at.saturating_add(shape.row_bytes)),
                    ) else {
                        continue;
                    };
                    passed &= order.transcode_opaque_run(shape.order, source, row).1;
                }
            }
            passed
        },
        &|joined, band| joined && band,
    );
    Ok(passed)
}

/// A region's rectangles validated for one lay before any pixel is written:
/// the rows they span inside the surface, and how many of them a band takes.
struct RegionLay<'a> {
    damage: &'a Region,
    mode: &'a DisplayMode,
    size: (u32, u32),
    frame_len: usize,
    rows: Range<u32>,
    per_band: u32,
}

impl<'a> RegionLay<'a> {
    /// Resolve every rectangle of `damage` inside `mode`'s surface of `size`
    /// against `frame_len` bytes of frame, each also passing `fits`, and size
    /// the bands across `runner` by the pixels a row averages; `None` for a
    /// region naming no pixel.
    fn plan(
        (mode, size, frame_len): (&'a DisplayMode, (u32, u32), usize),
        damage: &'a Region,
        runner: &dyn JobRunner,
        fits: impl Fn(&Shape) -> Result<(), Errno>,
    ) -> Result<Option<Self>, Errno> {
        let (mut top, mut bottom, mut pixels) = (u32::MAX, 0, 0_usize);
        for rect in damage
            .rects()
            .iter()
            .filter_map(|rect| damage_in(mode, *rect))
        {
            let shape = Shape::resolve(mode, size, rect, frame_len)?;
            fits(&shape)?;
            top = top.min(shape.top);
            bottom = bottom.max(shape.bottom);
            pixels = pixels.saturating_add(shape.rows().saturating_mul(shape.columns));
        }
        let Some(span) = bottom.checked_sub(top).filter(|span| *span != 0) else {
            return Ok(None);
        };
        let rows = usize::try_from(span).unwrap_or(usize::MAX);
        let per_row = (pixels / rows).max(1);
        let count = tairix_parallel::bands(runner, rows, MIN_PARALLEL_BAND_PX.div_ceil(per_row));
        Ok(Some(Self {
            damage,
            mode,
            size,
            frame_len,
            rows: top..bottom,
            per_band: tairix_raster::band_rows(rows, count).max(1),
        }))
    }

    /// The shapes of the rectangles reaching `rows`: one run of them, the
    /// region being band-ordered.
    fn reaching(&self, rows: &Range<u32>) -> impl Iterator<Item = Shape> + '_ {
        let (start, end) = (i64::from(rows.start), i64::from(rows.end));
        let rects = self.damage.rects();
        let first = rects.partition_point(|rect| i64::from(rect.bottom()) <= start);
        let last = rects.partition_point(|rect| i64::from(rect.top()) < end);
        rects
            .get(first..last)
            .unwrap_or_default()
            .iter()
            .filter_map(|rect| damage_in(self.mode, *rect))
            .filter_map(|rect| Shape::resolve(self.mode, self.size, rect, self.frame_len).ok())
    }
}

/// Convert every row of one band through `convert_row`.
fn convert_band(shape: &Shape, frame: &[u8], band: &mut RowBand<'_>, convert_row: &ConvertRow<'_>) {
    let rows = band.rows();
    for y in rows.start.max(shape.top)..rows.end.min(shape.bottom) {
        let (Some(span), Some((_, target))) = (
            shape.frame_span(0, y),
            band.row_span_mut(y, shape.left, shape.width()),
        ) else {
            continue;
        };
        if let Some(source) = frame.get(span) {
            convert_row(shape.order, source, target);
        }
    }
}

/// The frame a client last presented, read where it lies by the process that
/// shows it.
///
/// The memory is the client's, which may rewrite it at any moment, so its
/// pixels are only ever taken by value, through [`FrameRow`]: a client changing
/// a frame it handed over tears its own picture and nothing else.
#[derive(Clone, Debug)]
pub struct ClientFrame {
    frame: SharedFrame,
    mode: DisplayMode,
    order: ChannelOrder,
}

impl ClientFrame {
    /// `frame`, laid out per `mode`.
    ///
    /// # Errors
    ///
    /// What [`decode`] refuses the whole of `mode`'s surface for, so no row is
    /// ever missing.
    pub fn new(frame: SharedFrame, mode: &DisplayMode) -> Result<Self, Errno> {
        let size = (mode.width_px, mode.height_px);
        let shape = Shape::resolve(mode, size, DamageRect::full(mode), frame.len())?;
        Ok(Self {
            frame,
            mode: *mode,
            order: shape.order,
        })
    }

    /// The width and height of the surface it holds.
    #[must_use]
    pub const fn size(&self) -> (u32, u32) {
        (self.mode.width_px, self.mode.height_px)
    }

    /// Bytes of the client's memory it is.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.frame.len()
    }

    /// The frame, as its client shared it.
    #[must_use]
    pub const fn frame(&self) -> &SharedFrame {
        &self.frame
    }

    /// The display may show it as it lies no more
    /// ([`SharedFrame::take_back`]).
    pub const fn take_back(&mut self) {
        self.frame.take_back();
    }

    /// The same picture from `frame`, its bytes held elsewhere, laid out as this
    /// one is.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for one of another length.
    pub fn moved_to(&self, frame: SharedFrame) -> Result<Self, Errno> {
        if frame.len() != self.len() {
            return Err(Errno::OutOfRange);
        }
        Ok(Self { frame, ..*self })
    }

    /// Whether it holds no pixel.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.mode.width_px == 0 || self.mode.height_px == 0
    }

    /// Row `y`, empty where the surface has none.
    #[must_use]
    pub fn row(&self, y: u32) -> FrameRow<'_> {
        let span = usize::try_from(y)
            .ok()
            .filter(|_| y < self.mode.height_px)
            .and_then(|y| {
                let start = y.checked_mul(self.mode.stride_bytes as usize)?;
                let len = (self.mode.width_px as usize).checked_mul(PIXEL_BYTES)?;
                Some(start..start.checked_add(len)?)
            });
        let bytes = span
            .and_then(|span| self.frame.bytes().get(span))
            .unwrap_or_default();
        FrameRow {
            pixels: bytes.as_chunks().0,
            order: self.order,
            opaque: self.frame.is_opaque(),
        }
    }

    /// Lay `region` into `target`, a display's own frame of `stride` bytes a row
    /// in `order`, every pixel opaque, answering whether each was opaque as it
    /// was read: for a picture the display shows alone, which is composed over
    /// what lies beneath instead where it is not.
    ///
    /// # Errors
    ///
    /// As [`lay_opaque_into`].
    pub fn lay_judged_into(
        &self,
        target: (&mut [u8], usize, ChannelOrder),
        region: &Region,
        runner: &dyn JobRunner,
    ) -> Result<bool, Errno> {
        let judged = lay_rows_into(self.frame.bytes(), &self.mode, target, region, runner)?;
        Ok(judged || self.frame.is_opaque())
    }
}

/// Part of a row of a [`ClientFrame`], whose pixels may change as they are read:
/// each is read where it is used, and used as it was read, its colour clamped to
/// its alpha or its alpha taken as full.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FrameRow<'a> {
    pixels: &'a [[u8; PIXEL_BYTES]],
    order: ChannelOrder,
    /// Every pixel is opaque, whatever alpha it carries.
    opaque: bool,
}

impl FrameRow<'_> {
    /// How many pixels it is.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.pixels.len()
    }

    /// Whether it is none.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.pixels.is_empty()
    }

    /// The pixels `range` names of it, as many as it has.
    #[must_use]
    pub fn within(self, range: Range<usize>) -> Self {
        let end = range.end.min(self.pixels.len());
        Self {
            pixels: self.pixels.get(range.start..end).unwrap_or_default(),
            ..self
        }
    }

    /// Pixel `at`.
    #[must_use]
    pub fn pixel(&self, at: usize) -> Option<Pixel> {
        self.pixels.get(at).map(|&bytes| {
            if self.opaque {
                self.order.decode_opaque(bytes)
            } else {
                self.order.decode(bytes)
            }
        })
    }

    /// Read its leading pixels into `out`, answering how many.
    pub fn read(&self, out: &mut [Pixel]) -> usize {
        if self.opaque {
            return self.read_opaque(out);
        }
        self.order.decode_run(self.pixels, out)
    }

    /// [`read`](Self::read) with every pixel opaque.
    pub fn read_opaque(&self, out: &mut [Pixel]) -> usize {
        self.order
            .decode_opaque_run(self.pixels.as_flattened(), out)
    }

    /// Lay its leading pixels, every one opaque, into the bytes `out` in
    /// `order`, answering how many.
    pub fn relay_opaque(&self, order: ChannelOrder, out: &mut [u8]) -> usize {
        let bytes = self.pixels.as_flattened();
        order.transcode_opaque_run(self.order, bytes, out).0
    }

    /// How many pixels lead it whose alpha is full.
    #[must_use]
    pub fn leading_opaque(&self) -> usize {
        if self.opaque {
            return self.pixels.len();
        }
        tairix_raster::leading_opaque_quads(self.pixels)
    }

    /// How many pixels lead it whose alpha is not full.
    #[must_use]
    pub fn leading_translucent(&self) -> usize {
        if self.opaque {
            return 0;
        }
        tairix_raster::leading_translucent_quads(self.pixels)
    }

    /// The first and last pixel short of opaque, where one is.
    #[must_use]
    pub fn translucent_ends(&self) -> Option<(usize, usize)> {
        let first = self.leading_opaque();
        let short = |&[_, _, _, alpha]: &[u8; PIXEL_BYTES]| alpha != u8::MAX;
        let last = self.pixels.get(first..)?.iter().rposition(short)?;
        Some((first, first + last))
    }
}

#[cfg(test)]
#[path = "winframe_tests.rs"]
mod tests;
