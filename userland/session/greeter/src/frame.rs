//! Drawing the painted surface, over the scene beneath it, straight into the
//! frame the display scans next.
//!
//! The shared half of this — which byte order a format wants, and which part
//! of a frame is behind what is on screen — lives in `lib/display`, and
//! blending one layer over another is `lib/raster`'s one span composite. What
//! is here is only the loop that walks one surface and the scene under it into
//! one frame, which is genuinely different work from a compositor blending
//! many windows.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_abi::driver::display::DisplayMode;
use tairix_abi::DriverError;
use tairix_cursor::PlacedCursor;
use tairix_display::{scanout_len, ChannelOrder};
use tairix_geometry::{Rect, Region};
use tairix_parallel::JobRunner;
use tairix_raster::{blend_span, Color, DitherRow, Pixel, Surface};
use tairix_util::fallible;

/// Bytes the channel encoder writes per pixel.
const PIXEL_BYTES: usize = 4;

/// Pixels a band of a compose must carry to be worth handing to another
/// participant: below it the hand-off costs more than the encode it spreads.
const COMPOSE_GRAIN: usize = 16_384;

/// How many pixels the test for a clear surface takes at a time.
const INK_RUN: usize = 16;

/// What a compose lays into the frame, from the top down.
#[derive(Copy, Clone)]
pub struct Layers<'a> {
    /// The pointer.
    pub cursor: Option<&'a PlacedCursor>,
    /// The painted surface.
    pub surface: &'a Surface,
    /// The scene under the surface, left out unless it is the surface's size.
    pub ground: Option<&'a Surface>,
    /// How much of all of them shows: `u8::MAX` undimmed, `0` black.
    pub reveal: u8,
}

/// What draws the screen into the display's frames: the mode they are laid out
/// in, the order their pixels go out in, and the scanlines it works in.
pub struct Composer {
    mode: DisplayMode,
    order: ChannelOrder,
    /// A scanline for each band a compose is split into, in which the surface
    /// is laid over its scene a row at a time.
    rows: Vec<Pixel>,
    /// How many scanlines `rows` holds.
    rooms: usize,
}

impl Composer {
    /// A composer for `mode`, or `None` when the mode cannot be scanned out or
    /// the allocator refuses it a scanline.
    ///
    /// A zero extent, an impossible stride, or a pixel format with no
    /// software encoding here are all refused rather than guessed: a wrong
    /// guess renders the whole screen in false colour.
    #[must_use]
    pub fn new(mode: DisplayMode) -> Option<Self> {
        let order = ChannelOrder::for_format(mode.format)?;
        if usize::try_from(mode.format.bytes_per_pixel()).ok() != Some(PIXEL_BYTES) {
            return None;
        }
        scanout_len(&mode)?;
        Some(Self {
            mode,
            order,
            rows: fallible::filled(index(mode.width_px), Pixel::TRANSPARENT)?,
            rooms: 1,
        })
    }

    /// Hold a scanline for each of `runner`'s participants, so a compose can
    /// be spread across all of them. A refusal keeps the scanlines held
    /// before, which costs parallelism and never the frame.
    pub fn spread_over(&mut self, runner: &dyn JobRunner) {
        let rooms = runner.width().min(index(self.mode.height_px));
        let Some(len) = index(self.mode.width_px).checked_mul(rooms) else {
            return;
        };
        if rooms > self.rooms && fallible::grow_to(&mut self.rows, len, Pixel::TRANSPARENT) {
            self.rooms = rooms;
        }
    }

    /// The mode the frames are laid out in.
    #[must_use]
    pub const fn mode(&self) -> &DisplayMode {
        &self.mode
    }

    /// The rectangle a frame covers, in the surface's own coordinates.
    #[must_use]
    pub const fn screen(&self) -> Rect {
        Rect::new(0, 0, self.mode.width_px, self.mode.height_px)
    }

    /// Draw `area` of `layers` into `frame`, whose rows lie `stride` bytes
    /// apart, in bands of rows spread across `runner`; nothing outside `area`
    /// is written, nor any of it that lies off the screen.
    ///
    /// The scene and the surface over it are separate layers so that either
    /// can change without the other being painted again: a frame of the scene
    /// re-composes the pixels it moved, and a keystroke the ones the surface
    /// repainted.
    ///
    /// The cursor is laid here rather than drawn into the surface, so the
    /// pixels behind it are never overwritten and one painted surface serves
    /// every position the pointer takes over it. The dimming is applied here
    /// for the same reason.
    ///
    /// # Errors
    ///
    /// [`DriverError::BufferTooSmall`] for a frame that does not hold the rows
    /// of `area`, which is then left as it was.
    pub fn compose(
        &mut self,
        (frame, stride): (&mut [u8], u32),
        layers: Layers<'_>,
        area: &Region,
        runner: &dyn JobRunner,
    ) -> Result<(), DriverError> {
        let screen = self.screen();
        let bounds = area.bounds().intersection(&screen);
        let Some((_, top)) = bounds.surface_origin().filter(|_| !bounds.is_empty()) else {
            return Ok(());
        };
        let (first, count, stride) = (index(top), index(bounds.height), index(stride));
        let lines = first
            .checked_mul(stride)
            .zip(first.saturating_add(count).checked_mul(stride))
            .and_then(|(from, to)| frame.get_mut(from..to))
            .filter(|_| stride >= index(screen.width).saturating_mul(PIXEL_BYTES))
            .ok_or(DriverError::BufferTooSmall)?;
        let surface = layers.surface;
        let layers = Layers {
            ground: layers.ground.filter(|ground| {
                ground.width() == surface.width() && ground.height() == surface.height()
            }),
            ..layers
        };
        let pass = Pass {
            layers,
            order: self.order,
            screen,
            stride,
        };
        let pixels = area.rects().iter().fold(0usize, |sum, rect| {
            sum.saturating_add(index(rect.width).saturating_mul(index(rect.height)))
        });
        let pieces = tairix_parallel::bands(runner, pixels, COMPOSE_GRAIN)
            .min(self.rooms)
            .min(count);
        let per = tairix_parallel::piece_len(count, pieces);
        let bands = lines
            .chunks_mut(per.saturating_mul(stride))
            .zip(self.rows.chunks_mut(index(screen.width)))
            .zip((top..top.saturating_add(bounds.height)).step_by(per));
        tairix_parallel::for_each_drawn(runner, bands, &|((lines, laid), top)| {
            pass.band(top, lines, laid, area.rects());
        });
        Ok(())
    }
}

/// What every band of one compose shares.
struct Pass<'a> {
    layers: Layers<'a>,
    order: ChannelOrder,
    screen: Rect,
    stride: usize,
}

impl Pass<'_> {
    /// Draw every rectangle of `area` within the rows `lines` holds, the
    /// first of them row `top`, laying the surface over its scene in `laid`.
    fn band(&self, top: u32, lines: &mut [u8], laid: &mut [Pixel], area: &[Rect]) {
        let (Ok(y), Ok(height)) = (i32::try_from(top), u32::try_from(lines.len() / self.stride))
        else {
            return;
        };
        let band = Rect::new(0, y, self.screen.width, height);
        for rect in area {
            self.rect(rect.intersection(&band), top, lines, laid);
        }
    }

    /// Draw `clip`, inside the band whose first row is `top`, into `lines`.
    fn rect(&self, clip: Rect, top: u32, lines: &mut [u8], laid: &mut [Pixel]) {
        let Some((left, y)) = clip.surface_origin().filter(|_| !clip.is_empty()) else {
            return;
        };
        let Some(skipped) = y.checked_sub(top) else {
            return;
        };
        let columns = index(left)..index(left).saturating_add(index(clip.width));
        let rows = lines
            .chunks_exact_mut(self.stride)
            .skip(index(skipped))
            .take(index(clip.height));
        for (line, y) in rows.zip(index(y)..) {
            self.span(y, columns.clone(), line, laid);
        }
    }

    /// Encode `columns` of row `y` into `line`.
    ///
    /// A pixel the surface does not have is skipped rather than faulted: a
    /// surface smaller than the screen leaves those bytes as they were.
    ///
    /// A row over a scene, or under the pointer, is laid in `laid`, so the
    /// layers are never merged anywhere that outlives the row.
    fn span(&self, y: usize, columns: Range<usize>, line: &mut [u8], laid: &mut [Pixel]) {
        let Layers {
            cursor,
            surface,
            ground,
            reveal,
        } = self.layers;
        let surface_width = index(surface.width());
        let columns = columns.start..columns.end.min(surface_width);
        if columns.is_empty() || y >= index(surface.height()) {
            return;
        }
        let Some(start) = y.checked_mul(surface_width) else {
            return;
        };
        let span = start + columns.start..start + columns.end;
        let (Some(painted), Some(laid), Some(target)) = (
            surface.pixels().get(span.clone()),
            laid.get_mut(..columns.len()),
            line.get_mut(columns.start * PIXEL_BYTES..columns.end * PIXEL_BYTES),
        ) else {
            return;
        };
        if reveal == 0 {
            let black = Color::BLACK.premultiply();
            let _ = self.order.encode_fill(black, columns.len(), target);
            return;
        }
        let dither = u32::try_from(y).map_or(DitherRow::NEAREST, DitherRow::at);
        let first = u32::try_from(columns.start).unwrap_or(0);
        // A clear pixel laid over another is the identity, and most of a
        // ribbon's strips lie wholly outside the column.
        let (base, ink) = match ground.and_then(|ground| ground.pixels().get(span)) {
            Some(under) => (under, inked(painted)),
            None => (painted, None),
        };
        let pointer = cursor.and_then(|cursor| {
            let columns = i32::try_from(columns.start).ok()?..i32::try_from(columns.end).ok()?;
            let (at, pixels) = cursor.row_within(i32::try_from(y).ok()?, columns.clone())?;
            Some((usize::try_from(at - columns.start).ok()?, pixels))
        });
        let source = if ink.is_none() && pointer.is_none() {
            base
        } else {
            laid.copy_from_slice(base);
            if let Some(ink) = ink {
                let at = first.saturating_add(u32::try_from(ink.start).unwrap_or(0));
                if let (Some(laid), Some(painted)) = (laid.get_mut(ink.clone()), painted.get(ink)) {
                    blend_span(laid, painted, u8::MAX, dither, at);
                }
            }
            if let Some((at, pixels)) = pointer {
                if let Some(under) = laid.get_mut(at..) {
                    blend_span(under, pixels, u8::MAX, DitherRow::NEAREST, 0);
                }
            }
            &*laid
        };
        let order = self.order;
        if reveal == u8::MAX {
            let _ = order.encode_run(source, target);
            return;
        }
        // Dimming a picture rounds away most of its levels, so its rounding
        // error is spread across the pixels it covers rather than contouring a
        // gradient.
        let (slots, _) = target.as_chunks_mut::<PIXEL_BYTES>();
        for ((slot, pixel), column) in slots.iter_mut().zip(source).zip(first..) {
            *slot = order.encode(pixel.dimmed_biased(reveal, dither.bias(column)));
        }
    }
}

/// The part of `span` from the first run of [`INK_RUN`] pixels holding one
/// that is not wholly clear to the last such run, or `None` when every pixel
/// is clear.
///
/// A run is tested whole, with no early exit inside it, so the test is a
/// reduction the compiler vectorises: a clear row costs a fraction of
/// blending it.
fn inked(span: &[Pixel]) -> Option<Range<usize>> {
    let holds_ink = |run: &[Pixel]| {
        run.iter().fold(0, |any, pixel| {
            any | u32::from_ne_bytes([pixel.r, pixel.g, pixel.b, pixel.a])
        }) != 0
    };
    let first = span.chunks(INK_RUN).position(holds_ink)?;
    let last = span.rchunks(INK_RUN).position(holds_ink).unwrap_or(0);
    Some(first * INK_RUN..span.len() - last * INK_RUN)
}

/// A screen extent as an index, which every supported target's address
/// space holds.
fn index(extent: u32) -> usize {
    usize::try_from(extent).unwrap_or(usize::MAX)
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
