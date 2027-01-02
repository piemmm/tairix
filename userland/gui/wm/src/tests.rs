//! Headless unit tests for the compositor core.

extern crate alloc;

use tairix_abi::driver::display::{
    DamageRect, DisplayFormat, DisplayMode, DisplayPower, RefreshRate, MAX_DAMAGE_RECTS,
};
use tairix_abi::driver::input::SCROLL_UNITS_PER_DETENT;
use tairix_abi::time::NANOS_PER_SEC_U64;
use tairix_abi::window_ipc::{KeyboardMode, StackPlace};
use tairix_abi::DriverError;
use tairix_display::{winframe, DrawInPlace, FrameRegion, Presenter, SharedFrame};

use crate::color::{div255, Color, Pixel};
use crate::corner::Corners;
use crate::geometry::{Point, Rect, Region};
use crate::surface::Surface;
use crate::{CaptureTap, Compositor, PointerCatch, Presentation, WindowId};
use tairix_raster::RoundRect;

use tairix_cursor::CursorImage;
use tairix_hash::BuildFastHash;
use tairix_log::{Event, Sink};
use tairix_reclaim::{CachedBytes, PressureBand, PressureGauge, ReclaimCache, ReportedPressure};
use tairix_theme::{Contrast, Theme, ThemeId, ThemeRegistry};

use crate::chrome::{chrome_cache, ChromeEpoch, WindowChrome};
use crate::frost::{frost_cache, FrostEpoch, FrostField};
use crate::select::{cursor_cache, CursorEpoch};

use crate::{
    IconKind, WindowActivationState, WindowControlKind, WindowFrame, WindowFurnitureState,
    WindowSizeState,
};

pub(crate) fn mode(w: u32, h: u32) -> DisplayMode {
    DisplayMode {
        width_px: w,
        height_px: h,
        stride_bytes: w * 4,
        format: DisplayFormat::Rgba8888,
    }
}

pub(crate) fn opaque(w: u32, h: u32, color: Color) -> Surface {
    Surface::filled(w, h, color.premultiply()).expect("surface allocates")
}

/// A compositor for `mode` over `background`, holding a window-furniture and a
/// frosted-backdrop cache at normal pressure sized from a 1080p output — the
/// one place these tests assemble the caches the embedder would otherwise
/// inject, so a test that cares about a budget or the band builds its own
/// instead.
pub(crate) fn new_compositor(mode: DisplayMode, background: Color) -> Option<Compositor> {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let mut compositor = Compositor::new(
        mode,
        Theme::dark(),
        test_chrome_cache(),
        test_frost_cache(),
        &NORMAL_PRESSURE,
    )?;
    // The theme owns the desktop colour, so a test that composites against
    // one of its own sets it after construction rather than having a theme
    // invented to carry it.
    compositor.set_background(background);
    Some(compositor)
}

/// A decorated red window whose surface is the screen's size, windowed, over
/// a blue desktop.
pub(crate) fn fullscreenable(output: DisplayMode) -> (Compositor, WindowId) {
    let mut c = new_compositor(output, BLUE).expect("compositor");
    let id = c.add_window(
        Point::new(20, 20),
        opaque(output.width_px, output.height_px, RED),
    );
    let state = crate::WindowFurnitureState {
        activation: crate::WindowActivationState::Active,
        size: WindowSizeState::Restored,
        movable: true,
        resizable: true,
        closes: true,
        minimizes: true,
    };
    assert!(c.set_window_frame(id, WindowFrame::new(state)));
    assert!(c.resize_window_client(id, 40, 30));
    (c, id)
}

/// A client's mapped frame region.
pub(crate) struct FrameBytes(alloc::vec::Vec<u8>);

impl FrameBytes {
    pub(crate) const fn of(bytes: alloc::vec::Vec<u8>) -> Self {
        Self(bytes)
    }
}

impl FrameRegion for FrameBytes {
    fn bytes(&self) -> &[u8] {
        &self.0
    }
}

/// A client frame holding `picture`, shaped as `shape`, and the region it
/// lies in.
pub(crate) fn client_frame(
    picture: &Surface,
    shape: &DisplayMode,
) -> (SharedFrame, alloc::sync::Arc<FrameBytes>) {
    let mut bytes = alloc::vec![0; (shape.stride_bytes * shape.height_px) as usize];
    winframe::encode(
        picture,
        &mut bytes,
        shape,
        DamageRect::full(shape),
        &tairix_parallel::SERIAL,
    )
    .expect("encoded");
    let len = bytes.len();
    let region = alloc::sync::Arc::new(FrameBytes(bytes));
    let held: alloc::sync::Arc<dyn FrameRegion> = region.clone();
    (SharedFrame::new(held, 0, len).expect("one frame"), region)
}

/// A window at `origin` its client has presented `picture` to, as every window
/// an application draws is.
pub(crate) fn add_client_window(c: &mut Compositor, origin: Point, picture: &Surface) -> WindowId {
    let shape = mode(picture.width(), picture.height());
    let id = c.add_unpresented_window(origin, shape.width_px, shape.height_px);
    assert!(c.set_visible(id, true));
    let (frame, _) = client_frame(picture, &shape);
    c.show_client_frame(id, frame, &shape, &Region::new())
        .expect("shown");
    id
}

/// A capture tap over the whole of `c`'s desktop, showing the pointer where
/// `pointer`.
pub(crate) fn whole_tap(c: &Compositor, pointer: bool) -> CaptureTap {
    CaptureTap {
        area: c.screen_rect(),
        pointer,
        ..CaptureTap::default()
    }
}

/// `tap` left armed on `c`, and its whole area composed into a picture of its
/// own.
pub(crate) fn captured(c: &mut Compositor, tap: CaptureTap) -> Surface {
    let area = tap.area;
    c.arm_capture(tap).expect("the tap lies on the desktop");
    let mut picture = Surface::new(area.width, area.height).expect("a picture");
    c.compose_capture(&mut picture, &Region::from(area))
        .expect("composed");
    picture
}

/// Present window `id`'s picture at its *current* client size as its client
/// would, painted by `paint`, which answers what it changed.
///
/// A test that presents at a size the window is not laid out for asks for
/// that size explicitly instead ([`present_sized`]), so a stale-geometry
/// present is always visible at the call site rather than hidden in a helper.
fn present_content<T>(
    comp: &mut Compositor,
    id: WindowId,
    paint: impl FnOnce(&mut Surface) -> (T, Rect),
) -> Option<T> {
    let size = comp.window(id)?.client_size();
    present_sized(comp, id, size, |surface, changed| {
        let (out, rect) = paint(surface);
        changed.add(rect);
        out
    })
}

/// Present window `id`'s picture at `size` as its client would: a frame of what
/// the window shows where it is that size already, and of nothing otherwise,
/// painted by `paint`, which adds what it changed to the region it is handed.
pub(crate) fn present_sized<T>(
    comp: &mut Compositor,
    id: WindowId,
    size: (u32, u32),
    paint: impl FnOnce(&mut Surface, &mut Region) -> T,
) -> Option<T> {
    let window = comp.window(id)?;
    let mut picture = Surface::new(size.0, size.1)?;
    if window.content_size() == Some(size) {
        for y in 0..size.1 {
            for x in 0..size.0 {
                picture.set(x, y, window.content_pixel(x, y)?);
            }
        }
    }
    let mut changed = Region::new();
    let out = paint(&mut picture, &mut changed);
    let shape = mode(size.0, size.1);
    let (frame, _) = client_frame(&picture, &shape);
    comp.show_client_frame(id, frame, &shape, &changed).ok()?;
    Some(out)
}

/// Window `id`'s pixel at `(x, y)` of its client area as software shows it, its
/// view over its content.
pub(crate) fn shown_pixel(comp: &Compositor, id: WindowId, x: u32, y: u32) -> Option<Pixel> {
    let window = comp.window(id)?;
    let (width, height) = window.content_size()?;
    let mut row = alloc::vec![Pixel::TRANSPARENT; usize::try_from(width).ok()?];
    let picture = crate::window::WindowPicture(window);
    (y < height).then(|| tairix_raster::PixelRows::read_row(&picture, y, &mut row))?;
    row.get(usize::try_from(x).ok()?).copied()
}

/// Fill `colour` over exactly the rectangles a layer or window repaint handed
/// out, which is the contract every real painter keeps: nothing outside them
/// is marked, so nothing outside them may be written.
fn paint_marked_rects(surface: &mut Surface, rects: &[Rect], colour: Color) {
    for rect in rects {
        surface.with_clip(
            rect.left().unsigned_abs(),
            rect.top().unsigned_abs(),
            rect.width,
            rect.height,
            |surface| surface.fill(colour),
        );
    }
}

/// The scan-out bytes a decorated window's own plate composites to — what
/// its client area shows wherever the client's pixels do not reach.
fn window_plate(comp: &Compositor) -> [u8; 4] {
    let plate = comp.theme().palette().surface;
    [plate.r, plate.g, plate.b, 255]
}

/// Read the RGBA scan-out bytes of frame pixel `(x, y)`.
fn frame_pixel(comp: &Compositor, x: u32, y: u32) -> [u8; 4] {
    let info = comp.mode();
    let off = (y * info.stride_bytes + x * 4) as usize;
    let frame = comp.frame();
    [frame[off], frame[off + 1], frame[off + 2], frame[off + 3]]
}

/// A presenter that records the last presented frame and, separately, how
/// many presents covered the whole output and how many named the exact
/// rectangles they changed, or always fails when `fail` is set.
pub(crate) struct MockDisplay {
    mode: DisplayMode,
    last: alloc::vec::Vec<u8>,
    pub(crate) fail: bool,
    full_presents: usize,
    /// Every rectangle presented, in order.
    regions: alloc::vec::Vec<DamageRect>,
    /// Calls that named rectangles. A frame publishes itself once however
    /// scattered it is, so this is what separates one call naming two
    /// rectangles from a call per rectangle.
    rect_presents: usize,
    /// The display's own frames, where it holds frames to draw into.
    drawn: Option<DrawnFrames>,
    /// Times it was asked to draw a frame in place, whether it could or not.
    drawn_asks: usize,
}

impl MockDisplay {
    pub(crate) fn new(mode: DisplayMode) -> Self {
        Self {
            mode,
            last: alloc::vec::Vec::new(),
            fail: false,
            full_presents: 0,
            regions: alloc::vec::Vec::new(),
            rect_presents: 0,
            drawn: None,
            drawn_asks: 0,
        }
    }

    /// A display holding frames of its own, which a compositor draws into.
    pub(crate) fn drawn(mode: DisplayMode) -> Self {
        Self {
            drawn: Some(DrawnFrames::new(mode)),
            ..Self::new(mode)
        }
    }

    /// The frame the display last showed, laid out as its mode is.
    pub(crate) fn shown(&self) -> &[u8] {
        &self.last
    }
}

/// A display's own two frames, drawn in place as a remote display's are: the
/// back frame is handed over with what it missed while the other was shown,
/// at a stride padded past the mode's, so a frame drawn at the mode's stride
/// shows.
pub(crate) struct DrawnFrames {
    mode: DisplayMode,
    stride: u32,
    frames: [alloc::vec::Vec<u8>; 2],
    stale: [Region; 2],
    back: usize,
    shown: Option<usize>,
    /// Whether the display refuses a frame once it is drawn.
    pub(crate) refuse: bool,
    /// Frames drawn, shown or refused.
    pub(crate) draws: usize,
}

impl DrawnFrames {
    pub(crate) fn new(mode: DisplayMode) -> Self {
        let stride = mode.stride_bytes + 12;
        let len = (stride * mode.height_px) as usize;
        let whole = Region::from(Rect::new(0, 0, mode.width_px, mode.height_px));
        Self {
            mode,
            stride,
            frames: [alloc::vec![0x5A; len], alloc::vec![0x5A; len]],
            stale: [whole.clone(), whole],
            back: 0,
            shown: None,
            refuse: false,
            draws: 0,
        }
    }

    /// Draw the back frame for a present of which `damage` changed and show
    /// it, as a remote display presents a frame drawn in place: nothing new is
    /// nothing drawn.
    pub(crate) fn present(
        &mut self,
        damage: &Region,
        draw: &mut DrawInPlace<'_>,
    ) -> Result<(), DriverError> {
        if self.changed(damage).is_empty() {
            return Ok(());
        }
        self.show(damage, draw)
    }

    /// Draw the back frame for a layered present's base of which `damage`
    /// changed and show it, as a remote display does: nothing new names the
    /// frame on screen again, and the first is drawn whole.
    pub(crate) fn base(
        &mut self,
        damage: &Region,
        draw: &mut DrawInPlace<'_>,
    ) -> Result<(), DriverError> {
        if self.changed(damage).is_empty() && self.shown.is_some() {
            return Ok(());
        }
        self.show(damage, draw)
    }

    fn changed(&self, damage: &Region) -> Region {
        let mut changed = damage.clone();
        changed.clip(Rect::new(0, 0, self.mode.width_px, self.mode.height_px));
        changed
    }

    fn show(&mut self, damage: &Region, draw: &mut DrawInPlace<'_>) -> Result<(), DriverError> {
        let changed = self.changed(damage);
        let mut refresh = core::mem::take(&mut self.stale[self.back]);
        refresh.add_region(&changed);
        refresh.clip(Rect::new(0, 0, self.mode.width_px, self.mode.height_px));
        self.draws += 1;
        if let Err(refused) = draw(&mut self.frames[self.back], self.stride, &refresh) {
            self.stale[self.back] = refresh;
            return Err(refused);
        }
        let other = 1 - self.back;
        self.stale[other].add_region(&changed);
        if self.refuse {
            return Err(DriverError::DeviceFault);
        }
        self.shown = Some(self.back);
        self.back = other;
        Ok(())
    }

    /// The frame on screen, laid out as the mode is.
    pub(crate) fn screen(&self) -> alloc::vec::Vec<u8> {
        let (row, stride) = (
            (self.mode.width_px * 4) as usize,
            self.mode.stride_bytes as usize,
        );
        let mut screen = alloc::vec![0; stride * self.mode.height_px as usize];
        if let Some(shown) = self.shown {
            for (y, line) in screen.chunks_exact_mut(stride).enumerate() {
                let from = y * self.stride as usize;
                line[..row].copy_from_slice(&self.frames[shown][from..from + row]);
            }
        }
        screen
    }
}

impl Presenter for MockDisplay {
    fn mode(&self) -> DisplayMode {
        self.mode
    }

    fn ready(&self) -> bool {
        true
    }

    fn present(&mut self, frame: &[u8], damage: &[DamageRect]) -> Result<(), DriverError> {
        DamageRect::validate_list(damage, &self.mode)?;
        if self.fail {
            return Err(DriverError::DeviceFault);
        }
        self.last = frame.to_vec();
        if damage == [DamageRect::full(&self.mode)] {
            self.full_presents += 1;
        } else {
            self.regions.extend_from_slice(damage);
            self.rect_presents += 1;
        }
        Ok(())
    }

    fn present_drawn(
        &mut self,
        damage: &Region,
        draw: &mut DrawInPlace<'_>,
    ) -> Result<(), DriverError> {
        self.drawn_asks += 1;
        let Some(frames) = self.drawn.as_mut() else {
            return Err(DriverError::Unsupported);
        };
        frames.refuse = self.fail;
        frames.present(damage, draw)?;
        self.last = frames.screen();
        Ok(())
    }

    fn set_power(&mut self, _power: DisplayPower) -> Result<(), DriverError> {
        Ok(())
    }
}

const BLUE: Color = Color::rgb(0, 0, 255);
const RED: Color = Color::rgb(255, 0, 0);
const GREEN: Color = Color::rgb(0, 255, 0);
const WHITE: Color = Color::rgb(255, 255, 255);

// The colour algebra (`Color`/`Pixel`, premultiply, `over`, `scale_alpha`)
// and the `Surface` pixel buffer are unit-tested in their own crate
// (`lib/raster`); likewise the `Point`/`Rect` primitives in `lib/geometry`.
// The compositor tests below exercise how the window manager *uses* them
// (rounded corners, damage, z-order, blending, hit-testing).

// ---- rounded corners -------------------------------------------------

/// A client pixel whose alpha is nought lays nothing, whatever colour it
/// carries, on a row its corners cut as on any other: the column-by-column
/// path a cut row takes skips it exactly as the run path does.
#[test]
fn a_transparent_client_pixel_lays_nothing_on_a_cut_row_as_on_any_other() {
    let ghost = Pixel {
        r: 90,
        g: 60,
        b: 30,
        a: 0,
    };
    let mut content = opaque(20, 20, GREEN);
    let (column, rows) = (10, [0u32, 10]);
    for y in rows {
        content.set(column, y, ghost);
    }
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    let id = c.add_window(Point::new(5, 5), content);
    assert!(c.set_corners(id, Corners::Rounded { radius: 8 }));
    c.composite();
    for y in rows {
        assert_eq!(
            c.back_buffer().get(5 + column, 5 + y),
            Some(BLUE.premultiply()),
            "row {y} of the window"
        );
    }
}

/// A window's corner style is the silhouette it is cut to: none for square
/// corners, and its outer rectangle rounded by the style's radius otherwise,
/// whether the compositor cuts it or the surface painted it.
#[test]
fn a_windows_corner_style_is_the_silhouette_it_is_cut_to() {
    let cut = |corners| {
        let surface = Surface::new(20, 10).expect("a surface");
        let mut window = crate::window::Window::new(WindowId(1), Point::new(3, 4), surface);
        window.set_corners(corners);
        window.shape()
    };
    assert_eq!(cut(Corners::Square), None);
    assert_eq!(cut(Corners::from_radius(0)), None);
    for corners in [Corners::Rounded { radius: 8 }, Corners::painted(8)] {
        assert_eq!(
            cut(corners),
            Some(RoundRect {
                width: 20,
                height: 10,
                radius: 8,
            }),
            "{corners:?}"
        );
    }
}

// ---- damage ----------------------------------------------------------
//
// The region type itself is `tairix_geometry::Region` and is tested there;
// what belongs here is how the compositor uses it.

#[test]
fn duplicate_damage_composites_a_window_once_and_correctly() {
    // Marking a window's rectangle dirty repeatedly must not change the
    // composited result (and, with coalescing, composites it once): the
    // frame is identical to a single clean composite.
    let mut once = new_compositor(mode(4, 4), BLUE).expect("compositor");
    once.add_window(Point::new(1, 1), opaque(2, 2, RED));
    once.composite();

    let mut many = new_compositor(mode(4, 4), BLUE).expect("compositor");
    let id = many.add_window(Point::new(1, 1), opaque(2, 2, RED));
    // Extra identical damage on top of the add's own damage: each
    // surface replacement re-dirties the same window rectangle.
    for _ in 0..5 {
        assert!(many.set_surface(id, opaque(2, 2, RED)));
    }
    many.composite();

    for y in 0..4 {
        for x in 0..4 {
            assert_eq!(
                frame_pixel(&once, x, y),
                frame_pixel(&many, x, y),
                "pixel ({x},{y}) differs after duplicated damage"
            );
        }
    }
}

// ---- compositor ------------------------------------------------------

#[test]
fn new_rejects_zero_size() {
    assert!(new_compositor(mode(0, 4), BLUE).is_none());
    assert!(new_compositor(mode(4, 0), BLUE).is_none());
}

#[test]
fn new_rejects_short_stride() {
    let bad = DisplayMode {
        stride_bytes: 4,
        ..mode(4, 4)
    };
    assert!(new_compositor(bad, BLUE).is_none());
}

#[test]
fn background_fills_screen() {
    let mut c = new_compositor(mode(2, 2), BLUE).expect("compositor");
    c.composite();
    assert_eq!(frame_pixel(&c, 0, 0), [0, 0, 255, 255]);
    assert_eq!(frame_pixel(&c, 1, 1), [0, 0, 255, 255]);
}

#[test]
fn set_background_repaints_the_whole_screen() {
    let mut c = new_compositor(mode(2, 2), BLUE).expect("compositor");
    c.composite();

    assert!(c.set_background(RED));
    assert_eq!(c.background(), RED);
    assert!(c.has_damage(), "a changed background dirties the screen");
    assert_eq!(c.composite().bounds(), Rect::new(0, 0, 2, 2));
    assert_eq!(frame_pixel(&c, 0, 0), [255, 0, 0, 255]);
    assert_eq!(frame_pixel(&c, 1, 1), [255, 0, 0, 255]);
}

#[test]
fn set_background_same_colour_is_a_no_op() {
    let mut c = new_compositor(mode(2, 2), BLUE).expect("compositor");
    c.composite();

    assert!(!c.set_background(BLUE));
    assert!(!c.has_damage(), "an unchanged background dirties nothing");
}

#[test]
fn set_background_forces_opaque() {
    let mut c = new_compositor(mode(2, 2), BLUE).expect("compositor");
    c.composite();

    // A translucent spelling of the current colour is the same opaque
    // background, so nothing changes; a translucent new colour lands opaque.
    assert!(!c.set_background(Color { a: 9, ..BLUE }));
    assert!(c.set_background(Color { a: 0, ..RED }));
    assert_eq!(c.background(), RED);
}

#[test]
fn set_background_keeps_windows_on_top() {
    let mut c = new_compositor(mode(4, 4), BLUE).expect("compositor");
    c.add_window(Point::new(0, 0), opaque(2, 2, RED));
    c.composite();

    assert!(c.set_background(Color::rgb(0, 255, 0)));
    c.composite();
    assert_eq!(frame_pixel(&c, 0, 0), [255, 0, 0, 255]);
    assert_eq!(frame_pixel(&c, 3, 3), [0, 255, 0, 255]);
}

#[test]
fn bgra_channel_order_is_honoured() {
    let m = DisplayMode {
        format: DisplayFormat::Bgra8888,
        ..mode(2, 2)
    };
    let mut c = new_compositor(m, BLUE).expect("compositor");
    c.composite();
    // Blue in BGRA is byte order B,G,R,A.
    assert_eq!(frame_pixel(&c, 0, 0), [255, 0, 0, 255]);
}

#[test]
fn opaque_window_overwrites_background() {
    let mut c = new_compositor(mode(4, 4), BLUE).expect("compositor");
    c.add_window(Point::new(1, 1), opaque(2, 2, RED));
    c.composite();
    assert_eq!(frame_pixel(&c, 0, 0), [0, 0, 255, 255]); // background
    assert_eq!(frame_pixel(&c, 1, 1), [255, 0, 0, 255]); // window
    assert_eq!(frame_pixel(&c, 2, 2), [255, 0, 0, 255]);
    assert_eq!(frame_pixel(&c, 3, 3), [0, 0, 255, 255]); // background again
}

/// A picture that ramps *slowly* down the screen — one level per row, the
/// tonal shape of a wallpaper's sky and the one a translucent field over it
/// can flatten into bands. A steep ramp cannot band: it outruns the levels
/// the blend takes away.
fn ramp_surface(side: u32) -> Surface {
    let mut surface = Surface::new(side, side).expect("surface allocates");
    for y in 0..side {
        let level = u8::try_from(y).unwrap_or(u8::MAX);
        surface.fill_rect(0, y, side, 1, Color::rgb(level, level, level));
    }
    surface
}

/// The longest run of consecutive frame rows carrying the same tone across
/// `columns`, and how many distinct tones those rows hold.
///
/// A row's tone is the sum of its green scan-out bytes, so it resolves the row
/// to a fraction of a level rather than to the one level a single pixel can
/// hold. The scene below ramps in one direction and a blend is monotone in
/// what it covers, so a tone that changes is a tone not seen before.
fn frame_bands(comp: &Compositor, rows: core::ops::Range<u32>, columns: u32) -> (u32, u32) {
    let tone = |y: u32| -> u32 {
        (0..columns)
            .map(|x| u32::from(frame_pixel(comp, x, y)[1]))
            .sum()
    };
    let mut previous = tone(rows.start);
    let (mut longest, mut run, mut tones) = (1, 1, 1);
    for y in rows.skip(1) {
        let here = tone(y);
        if here == previous {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 1;
            tones += 1;
            previous = here;
        }
    }
    (longest, tones)
}

/// A translucent window over a smoothly shaded desktop must not band it.
///
/// The blend has only `256 - alpha` output levels for the 256 the picture
/// beneath it held, so rounding every pixel alike answers a whole ramp with a
/// handful of tones: at alpha 224 this scene came out as eight plateaus eight
/// rows deep. The composite spreads that rounding over the area instead, and
/// the ramp survives.
#[test]
fn a_translucent_window_does_not_band_the_desktop_beneath_it() {
    const SIDE: u32 = 64;
    let mut c = new_compositor(mode(SIDE, SIDE), BLUE).expect("compositor");
    c.set_desktop(ramp_surface(SIDE));
    let veil = Surface::filled(SIDE, SIDE, Color::rgba(11, 14, 16, 224).premultiply())
        .expect("surface allocates");
    c.add_window(Point::ORIGIN, veil);

    c.composite();

    let (band, tones) = frame_bands(&c, 0..SIDE, SIDE);
    assert!(band <= 3, "the window flattened {band} rows into one tone");
    assert!(
        tones >= 32,
        "only {tones} of {SIDE} tones survived the window"
    );
}

/// The same guarantee for the desktop layer's own blend: a translucent
/// wallpaper over the root fill is the same shape of composite.
#[test]
fn a_translucent_desktop_layer_does_not_band_over_the_background() {
    const SIDE: u32 = 64;
    let mut c = new_compositor(mode(SIDE, SIDE), BLUE).expect("compositor");
    let mut ramp = ramp_surface(SIDE);
    ramp.fill_round_rect(0, 0, SIDE, SIDE, 0, Color::rgba(11, 14, 16, 224));
    c.set_desktop(ramp);

    c.composite();

    let (band, tones) = frame_bands(&c, 0..SIDE, SIDE);
    assert!(band <= 3, "the desktop layer flattened {band} rows");
    assert!(tones >= 32, "only {tones} of {SIDE} tones survived");
}

#[test]
fn top_window_wins_z_order() {
    let mut c = new_compositor(mode(2, 2), BLUE).expect("compositor");
    c.add_window(Point::ORIGIN, opaque(2, 2, RED));
    c.add_window(Point::ORIGIN, opaque(2, 2, Color::rgb(0, 255, 0)));
    c.composite();
    assert_eq!(frame_pixel(&c, 0, 0), [0, 255, 0, 255]); // green on top
}

#[test]
fn raise_changes_z_order() {
    let mut c = new_compositor(mode(2, 2), BLUE).expect("compositor");
    let bottom = c.add_window(Point::ORIGIN, opaque(2, 2, RED));
    c.add_window(Point::ORIGIN, opaque(2, 2, Color::rgb(0, 255, 0)));
    assert!(c.raise(bottom));
    c.composite();
    assert_eq!(frame_pixel(&c, 0, 0), [255, 0, 0, 255]); // red raised to top
}

#[test]
fn raising_the_topmost_window_repaints_nothing() {
    // The session re-asserts a popup's stacking before every composite, so a
    // raise of a window already at the front is the common case, not a rare
    // one: it must cost nothing at all.
    let mut c = new_compositor(mode(8, 8), BLUE).expect("compositor");
    let under = c.add_window(Point::ORIGIN, opaque(8, 8, RED));
    let top = c.add_window(Point::ORIGIN, opaque(4, 4, GREEN));
    composite_checked(&mut c);

    assert!(c.raise(top), "a topmost window is raised");
    assert!(!c.has_damage());
    assert!(composite_checked(&mut c).is_empty());
    assert!(c.frame_stats().is_idle());
    // The stack is exactly as it was: a raise from the front passes nobody.
    assert_eq!(c.window_at(Point::ORIGIN), Some(top));
    assert_eq!(c.window_at(Point::new(6, 6)), Some(under));
}

/// Raising a partly covered window repaints exactly the part that was
/// covered. The rest of it was already the front-most thing at those pixels,
/// so the move cannot have changed them, and claiming otherwise would drop
/// every frost over them for nothing.
#[test]
fn raising_a_covered_window_repaints_only_where_it_was_covered() {
    let mut c = new_compositor(mode(8, 8), BLUE).expect("compositor");
    let under = c.add_window(Point::ORIGIN, opaque(6, 6, RED));
    c.add_window(Point::ORIGIN, opaque(4, 4, GREEN));
    composite_checked(&mut c);

    assert!(c.raise(under));
    assert_eq!(c.window_at(Point::ORIGIN), Some(under));
    assert_eq!(composite_checked(&mut c).rects(), &[Rect::new(0, 0, 4, 4)]);
    // Tighter damage is only right if the frame is: red now shows where green
    // covered it, and the pixels outside the overlap never moved.
    assert_eq!(frame_pixel(&c, 0, 0), [255, 0, 0, 255]);
    assert_eq!(frame_pixel(&c, 5, 5), [255, 0, 0, 255]);
    assert_eq!(frame_pixel(&c, 7, 7), [0, 0, 255, 255]);
}

/// A pointer moving over an open menu is the hover the desktop redraws most
/// often, and every one of those frames re-derives where the menu sits. A
/// window whose family is already arranged must therefore restack nothing and
/// damage nothing — a frosted owner asked to prove its own arrangement pays a
/// window's worth of blur to be told what it already knew.
#[test]
fn re_asserting_a_transients_stacking_over_a_frosted_owner_costs_nothing() {
    let mut c = new_compositor(mode(64, 64), BLUE).expect("compositor");
    let owner = c.add_window(Point::ORIGIN, opaque(48, 48, RED));
    assert!(c.set_opacity(owner, 128));
    assert!(c.set_backdrop_blur(owner, 4));
    let menu = c
        .add_transient_window(owner, Point::new(8, 8), opaque(12, 12, GREEN))
        .expect("the owner is a window");
    composite_checked(&mut c);

    assert!(c.raise(owner), "the owner is known");
    assert!(c.raise(menu), "the menu is known");

    assert!(
        !c.has_damage(),
        "re-asserting the arrangement already in force damaged the screen"
    );
    assert!(composite_checked(&mut c).is_empty());
    assert!(c.frame_stats().is_idle(), "{:?}", c.frame_stats());
}

/// Opening a menu on the window that already holds the front costs the menu's
/// own rectangle, not its owner's whole frosted frame: the owner has not
/// moved in the stack, so its retained backdrop is still exactly right.
#[test]
fn opening_a_transient_on_the_front_window_repaints_only_the_transient() {
    let mut c = new_compositor(mode(64, 64), BLUE).expect("compositor");
    let owner = c.add_window(Point::ORIGIN, opaque(48, 48, RED));
    assert!(c.set_opacity(owner, 128));
    assert!(c.set_backdrop_blur(owner, 4));
    composite_checked(&mut c);

    let menu = c
        .add_transient_window(owner, Point::new(8, 8), opaque(12, 12, GREEN))
        .expect("the owner is a window");

    assert_eq!(
        composite_checked(&mut c).rects(),
        &[Rect::new(8, 8, 12, 12)]
    );
    assert_eq!(c.frame_stats().blur_px, 0, "the owner was re-blurred");
    assert_eq!(c.window_at(Point::new(10, 10)), Some(menu));
}

/// Opening a menu on a frosted window that is *not* the front one costs the
/// menu's rectangle too. This is the production arrangement, not an unusual
/// one: the taskbar is a window and it sits above every application window, so
/// an app is essentially never frontmost. The raise that brings the family up
/// therefore crosses the bar — and crossing a window it does not overlap
/// changes no pixel, so the owner keeps the frost it already had.
#[test]
fn opening_a_transient_on_a_window_under_the_bar_keeps_its_frost() {
    let mut c = new_compositor(mode(64, 64), BLUE).expect("compositor");
    let owner = c.add_window(Point::ORIGIN, opaque(48, 48, RED));
    assert!(c.set_opacity(owner, 128));
    assert!(c.set_backdrop_blur(owner, 4));
    // A bar along the bottom edge, above the window and clear of it.
    let bar = c.add_window(Point::new(0, 56), opaque(64, 8, GREEN));
    composite_checked(&mut c);
    assert_eq!(c.frost_cache_len(), 1, "the owner's backdrop was retained");

    let menu = c
        .add_transient_window(owner, Point::new(8, 8), opaque(12, 12, GREEN))
        .expect("the owner is a window");

    assert_eq!(
        composite_checked(&mut c).rects(),
        &[Rect::new(8, 8, 12, 12)],
        "opening the menu repainted more than the menu"
    );
    let stats = c.frame_stats();
    assert_eq!(
        stats.blur_px, 0,
        "the owner was re-blurred to open a menu on it"
    );
    assert_eq!(stats.damaged_px, 12 * 12, "{stats:?}");
    // The raise really happened, and the bar really was crossed.
    assert_eq!(c.window_at(Point::new(10, 10)), Some(menu));
    assert_eq!(c.window_at(Point::new(2, 58)), Some(bar));
    assert!(c.raise(bar), "the bar is known");
    assert_eq!(c.window_at(Point::new(2, 58)), Some(bar));
}

/// The reported defect, end to end: right-click a frosted, translucent
/// terminal under the taskbar, then click back in the terminal to dismiss the
/// menu. Both gestures used to re-blur and re-present the whole window,
/// because the bar re-asserts itself topmost between them and every restack
/// marked the family's own footprint.
#[test]
fn opening_and_dismissing_a_menu_under_the_bar_never_reblurs_the_window() {
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let term = c.add_window(Point::new(20, 20), opaque(200, 140, RED));
    assert!(c.set_opacity(term, 128));
    assert!(c.set_backdrop_blur(term, 6));
    let bar = c.add_window(Point::new(0, 232), opaque(320, 8, GREEN));
    composite_checked(&mut c);
    assert_eq!(c.frost_cache_len(), 1, "the terminal retained a backdrop");

    // Right-click: the app opens a popup, which brings the family forward
    // over the bar.
    let menu = c
        .add_transient_window(term, Point::new(60, 50), opaque(44, 36, GREEN))
        .expect("the owner is a window");
    assert_eq!(
        composite_checked(&mut c).rects(),
        &[Rect::new(60, 50, 44, 36)],
        "opening the menu repainted more than the menu"
    );
    assert_eq!(c.frame_stats().blur_px, 0, "the window was re-blurred");

    // The session puts the bar back on top on its next wake.
    assert!(c.raise(bar));
    assert!(
        composite_checked(&mut c).is_empty(),
        "the bar's move repainted"
    );

    // The dismissing click lands in the terminal, so click-to-activate raises
    // it — back over the bar it does not overlap.
    assert!(c.raise(term));
    assert!(
        composite_checked(&mut c).is_empty(),
        "the dismissing click repainted the window"
    );
    assert_eq!(c.frame_stats().blur_px, 0, "the window was re-blurred");

    // …and the popup goes, costing its own rectangle and nothing more.
    c.remove(menu);
    assert_eq!(
        composite_checked(&mut c).rects(),
        &[Rect::new(60, 50, 44, 36)]
    );
    assert_eq!(c.frame_stats().blur_px, 0, "the window was re-blurred");
    assert_eq!(
        c.frost_cache_len(),
        1,
        "the backdrop was thrown away and blurred again"
    );
}

/// Compose `c` from scratch and return the frame, without changing what it
/// shows: a reveal strength it does not already hold marks the whole screen,
/// and a full reveal is byte-identical to never having heard of the fade.
///
/// This is the oracle for "did the damage a restack marked miss a pixel?" — a
/// frame composed incrementally must equal the same screen composed whole.
fn frame_recomposed(c: &mut Compositor) -> alloc::vec::Vec<u8> {
    assert!(c.set_reveal(200), "the fade is settable");
    c.composite();
    assert!(c.set_reveal(u8::MAX), "the fade is settable");
    c.composite();
    c.frame().to_vec()
}

/// Marking only what a restack crossed must lose no pixel. Each arrangement is
/// composed incrementally across a raise and a lower, and every step is
/// compared with the same screen composed whole.
#[test]
fn a_restacks_tight_damage_composes_what_a_whole_recomposite_would() {
    // Overlaps of every kind against the window that moves: none, partial,
    // total, and a shape that surrounds it.
    let others: &[&[(i32, i32, u32, u32)]] = &[
        &[(48, 0, 16, 16)],
        &[(12, 12, 20, 20)],
        &[(0, 0, 40, 40)],
        &[(0, 0, 64, 6), (0, 58, 64, 6), (44, 0, 20, 64)],
        &[(8, 8, 12, 12), (30, 4, 24, 40), (0, 40, 30, 24)],
    ];
    for (case, rects) in others.iter().enumerate() {
        for translucent in [false, true] {
            for blur in [0, 5] {
                let mut c = new_compositor(mode(64, 64), BLUE).expect("compositor");
                let moving = c.add_window(Point::new(4, 4), opaque(36, 36, RED));
                if translucent {
                    assert!(c.set_opacity(moving, 144));
                }
                if blur > 0 {
                    assert!(c.set_backdrop_blur(moving, blur));
                }
                let menu = c
                    .add_transient_window(moving, Point::new(10, 10), opaque(10, 8, GREEN))
                    .expect("the owner is a window");
                for (i, (x, y, w, h)) in rects.iter().enumerate() {
                    let colour = if i % 2 == 0 { GREEN } else { RED };
                    c.add_window(Point::new(*x, *y), opaque(*w, *h, colour));
                }
                composite_checked(&mut c);
                let what = alloc::format!("case {case}, translucent {translucent}, blur {blur}");

                // The family goes down, then comes back up. Either move that
                // marks too little shows here as a stale pixel.
                for step in [
                    StepUnder::Lower,
                    StepUnder::RaiseOwner,
                    StepUnder::RaiseMenu,
                ] {
                    let moved = match step {
                        StepUnder::Lower => c.lower(moving),
                        StepUnder::RaiseOwner => c.raise(moving),
                        StepUnder::RaiseMenu => c.raise(menu),
                    };
                    composite_checked(&mut c);
                    let incremental = c.frame().to_vec();
                    let whole = frame_recomposed(&mut c);
                    assert_eq!(
                        incremental, whole,
                        "{what}, {step:?} (moved {moved}) left a stale pixel"
                    );
                }
            }
        }
    }
}

/// The restacks the sweep above drives, named so a failure says which one.
#[derive(Clone, Copy, Debug)]
enum StepUnder {
    Lower,
    RaiseOwner,
    RaiseMenu,
}

/// Reordering windows that do not overlap changes no pixel, so it costs
/// nothing: the same fact from the other direction, and the one that keeps a
/// click on a frosted window from re-blurring it just to bring it forward.
#[test]
fn raising_a_window_past_windows_it_does_not_overlap_costs_nothing() {
    let mut c = new_compositor(mode(64, 64), BLUE).expect("compositor");
    let left = c.add_window(Point::ORIGIN, opaque(20, 20, RED));
    assert!(c.set_opacity(left, 128));
    assert!(c.set_backdrop_blur(left, 4));
    c.add_window(Point::new(40, 0), opaque(20, 20, GREEN));
    c.add_window(Point::new(40, 40), opaque(20, 20, RED));
    composite_checked(&mut c);
    let before = c.frame().to_vec();

    assert!(c.raise(left), "the window moves to the front");

    assert!(
        !c.has_damage(),
        "passing windows it never touches damaged the screen"
    );
    assert!(composite_checked(&mut c).is_empty());
    assert_eq!(c.frame_stats().blur_px, 0);
    // Nothing moved because nothing could: the frame is the one it was.
    assert_eq!(c.frame(), before.as_slice());
}

/// The invariant the old per-frame re-assert existed to protect, now held by
/// the restack itself: whatever else is raised, a menu stays directly above
/// the window that owns it.
#[test]
fn nothing_can_be_raised_between_a_window_and_its_transient() {
    let mut c = new_compositor(mode(32, 32), BLUE).expect("compositor");
    let owner = c.add_window(Point::ORIGIN, opaque(32, 32, RED));
    let intruder = c.add_window(Point::ORIGIN, opaque(32, 32, GREEN));
    let menu = c
        .add_transient_window(owner, Point::new(4, 4), opaque(8, 8, BLUE))
        .expect("the owner is a window");
    // Opening the menu brought its owner with it, over the intruder.
    assert_eq!(c.window_at(Point::new(6, 6)), Some(menu));
    assert_eq!(c.window_at(Point::new(20, 20)), Some(owner));

    // An intruder raised over the pair goes over *both* of them, never
    // between: it is the front window, and the menu is still on its owner.
    assert!(c.raise(intruder));
    assert_eq!(c.window_at(Point::new(6, 6)), Some(intruder));
    assert!(c.raise(owner), "a click on the owner brings its menu back");
    assert_eq!(c.window_at(Point::new(6, 6)), Some(menu));
    assert_eq!(c.window_at(Point::new(20, 20)), Some(owner));

    // And a raise of the menu itself arranges the pair the same way round.
    assert!(c.raise(intruder));
    assert!(c.raise(menu));
    assert_eq!(c.window_at(Point::new(6, 6)), Some(menu));
    assert_eq!(c.window_at(Point::new(20, 20)), Some(owner));
}

/// A window sent to the back takes the menu it owns with it: a transient left
/// behind would float over windows it does not belong to.
#[test]
fn lowering_a_window_takes_its_transient_with_it() {
    let mut c = new_compositor(mode(32, 32), BLUE).expect("compositor");
    let owner = c.add_window(Point::ORIGIN, opaque(32, 32, RED));
    let menu = c
        .add_transient_window(owner, Point::new(4, 4), opaque(8, 8, BLUE))
        .expect("the owner is a window");
    let other = c.add_window(Point::ORIGIN, opaque(32, 32, GREEN));
    assert!(c.lower(owner));

    assert_eq!(c.window_at(Point::new(6, 6)), Some(other));
    assert!(c.remove(other));
    // Beneath it the pair kept its order, owner below its menu.
    assert_eq!(c.window_at(Point::new(6, 6)), Some(menu));
    assert_eq!(c.window_at(Point::new(20, 20)), Some(owner));
    // Lowering the menu lowers the family it belongs to, not just itself.
    assert!(c.lower(menu));
    assert_eq!(c.window_at(Point::new(6, 6)), Some(menu));
}

/// A raise brings a window's transients up with it, so whoever chooses a
/// window to *focus* after one must be told which window ended up on top.
#[test]
fn the_family_front_is_the_transient_a_raise_leaves_on_top() {
    let mut c = new_compositor(mode(32, 32), BLUE).expect("compositor");
    let alone = c.add_window(Point::ORIGIN, opaque(8, 8, RED));
    assert_eq!(
        c.family_front(alone),
        Some(alone),
        "a window with no transient is its own family front"
    );

    let owner = c.add_window(Point::ORIGIN, opaque(32, 32, RED));
    let sheet = c
        .add_transient_window(owner, Point::new(4, 4), opaque(8, 8, BLUE))
        .expect("the owner is a window");

    assert!(c.raise(owner), "the owner is known");
    assert_eq!(c.family_front(owner), Some(sheet));
    assert_eq!(
        c.family_front(sheet),
        Some(sheet),
        "asking from either end of a family answers the same window"
    );
    assert_eq!(
        c.window_at(Point::new(6, 6)),
        Some(sheet),
        "the front of the family is the window the pointer meets"
    );
}

/// A floating transient — a tool window — stacks with its family but never
/// takes the keyboard because the family rose, and a raise of it brings it
/// above its floating siblings.
#[test]
fn a_floating_transient_is_passed_over_for_the_keyboard_and_raised_within_its_family() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    let owner = c.add_window(Point::ORIGIN, opaque(40, 40, RED));
    let first = c
        .add_floating_window(owner, Point::new(4, 4), opaque(10, 10, GREEN))
        .expect("the owner is a window");
    let second = c
        .add_floating_window(owner, Point::new(8, 8), opaque(10, 10, BLUE))
        .expect("the owner is a window");
    assert!(c
        .window(first)
        .is_some_and(crate::window::Window::is_floating));
    assert_eq!(
        c.family_front(owner),
        Some(owner),
        "no palette takes the keyboard"
    );
    let sheet = c
        .add_transient_window(owner, Point::new(30, 30), opaque(4, 4, RED))
        .expect("the owner is a window");
    assert_eq!(c.family_front(first), Some(sheet), "a sheet still does");
    assert!(c.remove(sheet));

    assert_eq!(c.window_at(Point::new(9, 9)), Some(second));
    assert!(c.raise(first));
    assert_eq!(
        c.window_at(Point::new(9, 9)),
        Some(first),
        "the pressed palette rises"
    );
    assert_eq!(c.window_at(Point::new(16, 16)), Some(second));
    assert_eq!(
        c.window_at_except(Point::new(9, 9), first),
        Some(second),
        "looking past the window being moved"
    );
    assert_eq!(c.window_at_except(Point::new(30, 30), first), Some(owner));
}

/// A transient opened in place waits with its family where the family stands,
/// floating or not, and rises with it later.
#[test]
fn a_transient_opened_in_place_waits_with_its_family() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    let owner = c.add_window(Point::ORIGIN, opaque(40, 40, RED));
    let front = c.add_window(Point::ORIGIN, opaque(40, 40, GREEN));
    let held = c
        .add_transient_window_in_place(owner, Point::new(4, 4), opaque(10, 10, BLUE))
        .expect("the owner is a window");
    let floating = c
        .add_floating_window_in_place(owner, Point::new(20, 20), opaque(10, 10, BLUE))
        .expect("the owner is a window");
    assert!(c
        .window(floating)
        .is_some_and(crate::window::Window::is_floating));
    assert_eq!(c.window_at(Point::new(6, 6)), Some(front));
    assert_eq!(
        c.window_at(Point::new(22, 22)),
        Some(front),
        "neither lifts its family over the window in front"
    );
    assert!(c.raise(owner));
    assert_eq!(c.window_at(Point::new(6, 6)), Some(held));
    assert_eq!(c.window_at(Point::new(22, 22)), Some(floating));
    assert_eq!(
        c.family_front(owner),
        Some(held),
        "the floating one is passed over for the keyboard"
    );
}

/// A tip or a menu over a tool window joins its owner's family, so raising
/// the family brings it too.
#[test]
fn a_transient_of_a_transient_joins_its_owners_family() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    let owner = c.add_window(Point::ORIGIN, opaque(20, 20, RED));
    let palette = c
        .add_floating_window(owner, Point::new(22, 0), opaque(10, 10, GREEN))
        .expect("the owner is a window");
    let tip = c
        .add_transient_window(palette, Point::new(24, 12), opaque(6, 4, BLUE))
        .expect("the palette is a window");
    assert_eq!(
        c.window(tip).and_then(crate::window::Window::parent),
        Some(owner)
    );
    let intruder = c.add_window(Point::ORIGIN, opaque(40, 40, GREEN));
    assert_eq!(c.window_at(Point::new(25, 13)), Some(intruder));
    assert!(c.raise(owner));
    assert_eq!(
        c.window_at(Point::new(25, 13)),
        Some(tip),
        "it rose with the family"
    );
}

/// Hiding an owner hides the transients that were showing and showing it
/// shows just those; one opened on a hidden owner waits with it.
#[test]
fn a_family_hides_and_shows_with_its_owner() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    let owner = c.add_window(Point::ORIGIN, opaque(40, 40, RED));
    let shown = c
        .add_floating_window(owner, Point::new(4, 4), opaque(10, 10, GREEN))
        .expect("the owner is a window");
    let kept_hidden = c
        .add_transient_window(owner, Point::new(20, 20), opaque(10, 10, BLUE))
        .expect("the owner is a window");
    assert!(c.set_visible(kept_hidden, false));
    let visible = |c: &Compositor, id| c.window(id).is_some_and(crate::window::Window::is_visible);

    assert!(c.set_visible(owner, false));
    assert!(!visible(&c, shown) && !visible(&c, kept_hidden));
    let late = c
        .add_floating_window(owner, Point::new(2, 2), opaque(4, 4, GREEN))
        .expect("the owner is a window");
    assert!(!visible(&c, late), "opened on a hidden owner, it waits");

    assert!(c.set_visible(owner, true));
    assert!(visible(&c, shown) && visible(&c, late));
    assert!(
        !visible(&c, kept_hidden),
        "hidden for its own reasons, it stays hidden"
    );
}

#[test]
fn the_family_front_of_a_window_that_is_not_here_is_nothing() {
    let mut c = new_compositor(mode(8, 8), BLUE).expect("compositor");
    let gone = c.add_window(Point::ORIGIN, opaque(8, 8, RED));
    assert!(c.remove(gone));
    assert!(
        c.family_front(gone).is_none(),
        "a window that is not here has no family to be the front of"
    );
}

#[test]
fn a_transient_needs_a_window_to_belong_to() {
    let mut c = new_compositor(mode(8, 8), BLUE).expect("compositor");
    let gone = c.add_window(Point::ORIGIN, opaque(8, 8, RED));
    assert!(c.remove(gone));

    assert!(
        c.add_transient_window(gone, Point::ORIGIN, opaque(4, 4, GREEN))
            .is_none(),
        "a transient of a window that is not there has no place to hold"
    );
    assert_eq!(c.window_count(), 0);
}

/// A menu outliving the window that owned it stands on its own rather than
/// naming a window that has gone — so a later raise cannot try to bring a
/// dead owner along.
#[test]
fn a_transient_whose_owner_closes_stands_on_its_own() {
    let mut c = new_compositor(mode(32, 32), BLUE).expect("compositor");
    let owner = c.add_window(Point::ORIGIN, opaque(32, 32, RED));
    let menu = c
        .add_transient_window(owner, Point::new(4, 4), opaque(8, 8, BLUE))
        .expect("the owner is a window");
    let other = c.add_window(Point::ORIGIN, opaque(32, 32, GREEN));

    assert!(c.remove(owner));
    assert_eq!(c.window(menu).and_then(crate::window::Window::parent), None);
    assert!(c.raise(menu));
    assert_eq!(c.window_at(Point::new(6, 6)), Some(menu));
    assert_eq!(c.window_at(Point::new(20, 20)), Some(other));
}

/// A window is answered once for each time its client moves, whether the
/// window moved or its band grew, and not at all while it stands still.
#[test]
fn client_moves_are_answered_once_and_only_for_windows_that_moved() {
    let mut c = new_compositor(mode(400, 300), BLUE).expect("compositor");
    let still = c.add_window(Point::new(10, 10), opaque(40, 40, RED));
    let moving = c.add_window(Point::new(100, 50), opaque(40, 40, GREEN));
    let moves = |c: &mut Compositor| c.take_client_moves().collect::<alloc::vec::Vec<_>>();
    assert_eq!(
        moves(&mut c),
        [(still, Point::new(10, 10)), (moving, Point::new(100, 50))],
        "a new window has been told to nobody"
    );
    assert_eq!(moves(&mut c), []);

    assert!(c.move_window(moving, Point::new(120, 60)));
    assert_eq!(moves(&mut c), [(moving, Point::new(120, 60))]);
    assert_eq!(moves(&mut c), []);

    assert!(c.set_window_frame(still, WindowFrame::new(decorated())));
    assert_eq!(
        moves(&mut c),
        [(still, client_at(&c, still))],
        "its band pushed its client down"
    );
}

/// Where window `id`'s client stands, from `c`.
fn client_at(c: &Compositor, id: WindowId) -> Point {
    c.window_client_rect(id).expect("a window").origin
}

/// An attached window keeps its client at its offset from its parent's client
/// origin whatever moves the parent: a move, a resize from the top left
/// corner, a maximize and its restore, its frame losing its band, and a new
/// scale.
#[test]
fn an_attached_window_follows_its_parent_s_client_wherever_it_goes() {
    let mut c = new_compositor(mode(400, 300), BLUE).expect("compositor");
    let parent = c.add_window(Point::new(40, 50), opaque(120, 80, RED));
    assert!(c.set_window_frame(parent, WindowFrame::new(decorated())));
    let pane = c
        .add_attached_window(parent, Point::new(-10, -24), opaque(60, 20, GREEN))
        .expect("attached to a window");
    let follows = |c: &Compositor, what: &str| {
        let client = client_at(c, parent);
        assert_eq!(
            client_at(c, pane),
            Point::new(client.x - 10, client.y - 24),
            "after {what}"
        );
    };
    follows(&c, "opening");
    assert!(c.move_window(parent, Point::new(100, 120)));
    follows(&c, "a move");
    let outer = c.window(parent).expect("a window").bounds();
    assert!(c.resize_window(
        parent,
        Rect::new(
            outer.left() - 30,
            outer.top() - 20,
            outer.width + 30,
            outer.height + 20
        )
    ));
    follows(&c, "a resize from the top left");
    let work = c.screen_rect();
    assert!(c
        .set_window_size_state(parent, tairix_controls::WindowSizeState::Maximized, work)
        .is_some());
    follows(&c, "a maximize");
    assert!(c
        .set_window_size_state(parent, tairix_controls::WindowSizeState::Restored, work)
        .is_some());
    follows(&c, "a restore");
    let bare = tairix_abi::window_ipc::WindowFurniture {
        titled: false,
        ..tairix_abi::window_ipc::WindowFurniture::ALL
    };
    assert!(c.declare_furniture(parent, bare).is_some());
    follows(&c, "its band going");
    c.set_scale(Scale::from_percent(200).expect("a scale"));
    follows(&c, "a new scale");
}

/// A framed attached window keeps its *client* at the offset, its rim around
/// it; one attached to it follows both; and its owner re-places it exactly,
/// the screen's edge notwithstanding.
#[test]
fn a_framed_attached_window_places_its_client_and_carries_what_hangs_from_it() {
    let mut c = new_compositor(mode(400, 300), BLUE).expect("compositor");
    let parent = c.add_window(Point::new(40, 50), opaque(120, 80, RED));
    let pane = c
        .add_attached_window(parent, Point::new(0, 90), opaque(60, 20, GREEN))
        .expect("attached");
    assert!(c.set_window_frame(pane, WindowFrame::attached()));
    let inner = c
        .add_attached_window(pane, Point::new(5, 3), opaque(10, 10, BLUE))
        .expect("attached to the attached window");
    assert_eq!(client_at(&c, pane), Point::new(40, 140));
    assert_eq!(client_at(&c, inner), Point::new(45, 143));
    assert!(
        !c.window(pane).expect("a window").casts_shadow(),
        "part of its parent's picture"
    );
    assert!(c.move_window(parent, Point::new(-30, 10)));
    assert_eq!(client_at(&c, inner), Point::new(-25, 103));
    assert!(c.place_attached(pane, Point::new(-500, 0)));
    assert_eq!(
        client_at(&c, pane),
        Point::new(-530, 10),
        "never held on screen"
    );
    assert_eq!(client_at(&c, inner), Point::new(-525, 13));
    assert!(
        !c.place_attached(parent, Point::ORIGIN),
        "a window of its own"
    );
}

/// What is attached to a window stands in one run directly in front of it,
/// in the order it was attached, below what the family opens later; it opens
/// where its family stands, and pressing it reorders nothing.
#[test]
fn attached_windows_stand_in_front_of_their_parent_in_the_order_they_came() {
    let mut c = new_compositor(mode(100, 100), BLUE).expect("compositor");
    let parent = c.add_window(Point::ORIGIN, opaque(60, 60, RED));
    let front = c.add_window(Point::new(70, 70), opaque(10, 10, GREEN));
    let first = c
        .add_attached_window(parent, Point::new(0, 0), opaque(20, 20, GREEN))
        .expect("attached");
    let menu = c
        .add_transient_window_in_place(parent, Point::new(30, 30), opaque(10, 10, BLUE))
        .expect("a menu");
    let second = c
        .add_attached_window(parent, Point::new(10, 10), opaque(20, 20, BLUE))
        .expect("attached");
    let inner = c
        .add_attached_window(first, Point::new(2, 2), opaque(4, 4, RED))
        .expect("attached to the first");
    let order = |c: &Compositor| {
        c.stacking()
            .map(|(id, _)| id)
            .collect::<alloc::vec::Vec<_>>()
    };
    assert_eq!(order(&c), [parent, first, inner, second, menu, front]);
    assert!(c.raise(first));
    assert_eq!(
        order(&c),
        [front, parent, first, inner, second, menu],
        "pressed, it rises with its family and keeps its place in it"
    );
    assert_eq!(c.family_front(first), Some(menu));
}

/// An attached window is hidden and shown with its family, takes the
/// keyboard only when pressed, shows its family's own window as the one in
/// use while it holds the keyboard, and stands where it is if the window it
/// is attached to goes first.
#[test]
fn an_attached_window_lives_with_its_family_and_outlasts_its_parent_in_place() {
    let mut c = new_compositor(mode(100, 100), BLUE).expect("compositor");
    let parent = c.add_window(Point::new(10, 10), opaque(60, 60, RED));
    assert!(c.set_window_frame(parent, WindowFrame::new(decorated())));
    let pane = c
        .add_attached_window(parent, Point::new(0, 0), opaque(20, 20, GREEN))
        .expect("attached");
    let inner = c
        .add_attached_window(pane, Point::new(2, 2), opaque(4, 4, BLUE))
        .expect("attached to the pane");
    let visible = |c: &Compositor, id| c.window(id).is_some_and(crate::window::Window::is_visible);
    assert!(c.set_visible(parent, false));
    assert!(!visible(&c, pane) && !visible(&c, inner));
    assert!(c.set_visible(parent, true));
    assert!(visible(&c, pane) && visible(&c, inner));
    assert_eq!(
        c.family_front(parent),
        Some(parent),
        "passed over for the keyboard"
    );

    let active = |c: &Compositor, id| {
        c.window_frame(id)
            .map(|frame| frame.furniture().activation == WindowActivationState::Active)
    };
    c.follow_focus(Some(pane));
    assert_eq!(active(&c, parent), Some(true), "its parent shows in use");
    c.follow_focus(None);
    assert_eq!(active(&c, parent), Some(false));

    let stood = client_at(&c, inner);
    assert!(c.remove(pane));
    assert!(!c
        .window(inner)
        .is_some_and(crate::window::Window::is_attached));
    assert!(c.move_window(parent, Point::new(50, 50)));
    assert_eq!(client_at(&c, inner), stood, "attached to nothing now");
}

/// Only a window of its own or an attached window takes an attached window:
/// a menu, a palette or a window that has gone does not.
#[test]
fn an_attached_window_needs_a_window_or_an_attached_one_to_hang_from() {
    let mut c = new_compositor(mode(100, 100), BLUE).expect("compositor");
    let parent = c.add_window(Point::ORIGIN, opaque(60, 60, RED));
    let menu = c
        .add_transient_window(parent, Point::new(4, 4), opaque(10, 10, BLUE))
        .expect("a menu");
    let palette = c
        .add_floating_window(parent, Point::new(20, 20), opaque(10, 10, GREEN))
        .expect("a palette");
    for host in [menu, palette] {
        assert!(c
            .add_attached_window(host, Point::ORIGIN, opaque(4, 4, RED))
            .is_none());
    }
    let gone = c.add_window(Point::ORIGIN, opaque(8, 8, RED));
    assert!(c.remove(gone));
    assert!(c
        .add_attached_window(gone, Point::ORIGIN, opaque(4, 4, RED))
        .is_none());
    assert_eq!(c.window_count(), 3);
}

#[test]
fn semi_transparent_window_blends_with_background() {
    let mut c = new_compositor(mode(1, 1), BLUE).expect("compositor");
    let surface =
        Surface::filled(1, 1, Color::rgba(255, 0, 0, 128).premultiply()).expect("allocates");
    c.add_window(Point::ORIGIN, surface);
    c.composite();
    assert_eq!(frame_pixel(&c, 0, 0), [128, 0, 127, 255]);
}

#[test]
fn per_region_alpha_blends_each_pixel() {
    // A 1x2 surface: opaque red on top, half-alpha red below.
    let mut surface = Surface::new(1, 2).expect("allocates");
    surface.set(0, 0, RED.premultiply());
    surface.set(0, 1, Color::rgba(255, 0, 0, 128).premultiply());
    let mut c = new_compositor(mode(1, 2), BLUE).expect("compositor");
    c.add_window(Point::ORIGIN, surface);
    c.composite();
    assert_eq!(frame_pixel(&c, 0, 0), [255, 0, 0, 255]); // opaque row
    assert_eq!(frame_pixel(&c, 0, 1), [128, 0, 127, 255]); // blended row
}

#[test]
fn set_opacity_makes_window_translucent() {
    let mut c = new_compositor(mode(1, 1), BLUE).expect("compositor");
    let id = c.add_window(Point::ORIGIN, opaque(1, 1, RED));
    assert!(c.set_opacity(id, 128));
    c.composite();
    assert_eq!(frame_pixel(&c, 0, 0), [128, 0, 127, 255]);
}

#[test]
fn rounded_window_shows_background_at_corner() {
    let mut c = new_compositor(mode(20, 20), BLUE).expect("compositor");
    let id = c.add_window(Point::ORIGIN, opaque(20, 20, RED));
    assert!(c.set_corners(id, Corners::Rounded { radius: 8 }));
    c.composite();
    assert_eq!(frame_pixel(&c, 0, 0), [0, 0, 255, 255]); // corner clipped to bg
    assert_eq!(frame_pixel(&c, 10, 10), [255, 0, 0, 255]); // centre opaque
}

#[test]
fn hidden_window_is_not_composited() {
    let mut c = new_compositor(mode(1, 1), BLUE).expect("compositor");
    let id = c.add_window(Point::ORIGIN, opaque(1, 1, RED));
    assert!(c.set_visible(id, false));
    c.composite();
    assert_eq!(frame_pixel(&c, 0, 0), [0, 0, 255, 255]);
}

#[test]
fn removed_window_disappears() {
    let mut c = new_compositor(mode(1, 1), BLUE).expect("compositor");
    let id = c.add_window(Point::ORIGIN, opaque(1, 1, RED));
    assert!(c.remove(id));
    assert_eq!(c.window_count(), 0);
    c.composite();
    assert_eq!(frame_pixel(&c, 0, 0), [0, 0, 255, 255]);
}

#[test]
fn move_window_repaints_old_and_new() {
    let mut c = new_compositor(mode(4, 1), BLUE).expect("compositor");
    let id = c.add_window(Point::ORIGIN, opaque(1, 1, RED));
    c.composite();
    assert_eq!(frame_pixel(&c, 0, 0), [255, 0, 0, 255]);
    assert!(c.move_window(id, Point::new(3, 0)));
    c.composite();
    assert_eq!(frame_pixel(&c, 0, 0), [0, 0, 255, 255]); // vacated: background
    assert_eq!(frame_pixel(&c, 3, 0), [255, 0, 0, 255]); // new location
}

#[test]
fn composite_clears_damage_and_is_idempotent() {
    let mut c = new_compositor(mode(2, 2), BLUE).expect("compositor");
    c.add_window(Point::ORIGIN, opaque(1, 1, RED));
    assert!(c.has_damage());
    c.composite();
    assert!(!c.has_damage());
    let before = c.frame().to_vec();
    c.composite(); // no damage: a no-op
    assert_eq!(c.frame(), before.as_slice());
}

#[test]
fn unknown_window_operations_return_false() {
    let mut c = new_compositor(mode(2, 2), BLUE).expect("compositor");
    let ghost = c.add_window(Point::ORIGIN, opaque(1, 1, RED));
    c.remove(ghost);
    assert!(!c.move_window(ghost, Point::new(1, 1)));
    assert!(!c.set_opacity(ghost, 0));
    assert!(!c.raise(ghost));
}

#[test]
fn back_buffer_holds_premultiplied_pixels() {
    let mut c = new_compositor(mode(1, 1), BLUE).expect("compositor");
    c.composite();
    assert_eq!(c.back_buffer().get(0, 0), Some(BLUE.premultiply()));
}

// ---- pending work: has_damage agrees with composite ------------------

/// Composite `c`, first asserting [`Compositor::has_damage`] answered
/// exactly what that composite produces, as it does while no refused frame
/// is owed, and return the region.
///
/// A caller skips a frame entirely when `has_damage` is `false`, so a
/// disagreement either drops a repaint the user is waiting for or burns a
/// wake compositing nothing.
fn composite_checked(c: &mut Compositor) -> Region {
    let claimed = c.has_damage();
    let region = c.composite();
    assert_eq!(
        claimed,
        !region.is_empty(),
        "has_damage promised {claimed}, composite produced {region:?}"
    );
    region
}

#[test]
fn has_damage_answers_exactly_what_the_next_composite_produces() {
    let mut c = new_compositor(mode(24, 24), BLUE).expect("compositor");
    // The very first frame: a new compositor marks the whole screen.
    assert!(!composite_checked(&mut c).is_empty());
    assert!(composite_checked(&mut c).is_empty());

    let id = c.add_window(Point::new(2, 2), opaque(4, 4, RED));
    assert!(!composite_checked(&mut c).is_empty());
    assert!(c.move_window(id, Point::new(2, 2)));
    assert!(composite_checked(&mut c).is_empty());
    assert!(c.move_window(id, Point::new(6, 6)));
    assert!(!composite_checked(&mut c).is_empty());

    c.set_cursor(solid_cursor(4, RED), Point::new(10, 10));
    assert!(!composite_checked(&mut c).is_empty());
    assert!(c.move_cursor(Point::new(14, 14)));
    assert!(!composite_checked(&mut c).is_empty());
    assert!(c.set_cursor_hidden(true));
    assert!(!composite_checked(&mut c).is_empty());
    assert!(composite_checked(&mut c).is_empty());
}

#[test]
fn a_cursor_move_landing_on_the_same_rectangle_is_no_work() {
    let mut c = new_compositor(mode(24, 24), BLUE).expect("compositor");
    c.set_cursor(solid_cursor(4, RED), Point::new(5, 5));
    c.composite();

    assert!(c.move_cursor(Point::new(5, 5)));
    assert!(!c.has_damage(), "the pointer did not actually move");
    assert!(composite_checked(&mut c).is_empty());
}

#[test]
fn replacing_the_cursor_artwork_repaints_its_unchanged_rectangle() {
    // A hover shape change (arrow -> text) installs a same-size image at the
    // same pointer: the rectangle is identical, the pixels are not.
    let mut c = new_compositor(mode(24, 24), BLUE).expect("compositor");
    c.set_cursor(solid_cursor(4, RED), Point::new(5, 5));
    c.composite();
    assert_eq!(frame_pixel(&c, 6, 6), [255, 0, 0, 255]);

    c.set_cursor(solid_cursor(4, Color::rgb(0, 255, 0)), Point::new(5, 5));
    assert!(c.has_damage());
    assert_eq!(composite_checked(&mut c).rects(), &[Rect::new(5, 5, 4, 4)]);
    assert_eq!(frame_pixel(&c, 6, 6), [0, 255, 0, 255]);
}

#[test]
fn damage_marked_entirely_off_screen_is_no_pending_work() {
    let mut c = new_compositor(mode(16, 16), BLUE).expect("compositor");
    let offscreen = c.add_window(Point::new(100, 100), opaque(4, 4, RED));
    c.composite();

    // Nothing this window does reaches a pixel, so waking to composite it
    // would be a frame spent on nothing.
    assert!(c.move_window(offscreen, Point::new(120, 120)));
    assert!(!c.has_damage());
    assert!(composite_checked(&mut c).is_empty());
}

// ---- no-op updates and reported content damage -----------------------

#[test]
fn no_op_window_updates_mark_no_damage_and_still_report_success() {
    let mut c = new_compositor(mode(16, 16), BLUE).expect("compositor");
    let id = c.add_window(Point::new(2, 2), opaque(4, 4, RED));
    assert!(c.set_corners(id, Corners::Rounded { radius: 2 }));
    assert!(c.set_opacity(id, 200));
    c.composite();

    // The taskbar presenter re-issues exactly these on every frame, so a
    // repaint here is a whole window recomposited for nothing.
    assert!(c.move_window(id, Point::new(2, 2)));
    assert!(c.set_corners(id, Corners::Rounded { radius: 2 }));
    assert!(c.set_visible(id, true));
    assert!(c.set_opacity(id, 200));
    assert!(!c.has_damage(), "an unchanged window repaints nothing");
    assert!(composite_checked(&mut c).is_empty());
}

#[test]
fn a_genuine_move_still_damages_the_vacated_and_the_new_rectangle() {
    let mut c = new_compositor(mode(16, 16), BLUE).expect("compositor");
    let id = c.add_window(Point::ORIGIN, opaque(4, 4, RED));
    c.composite();

    assert!(c.move_window(id, Point::new(8, 8)));
    let region = composite_checked(&mut c);
    assert_eq!(region.rects().len(), 2);
    assert!(region.rects().contains(&Rect::new(0, 0, 4, 4)));
    assert!(region.rects().contains(&Rect::new(8, 8, 4, 4)));
}

/// A window of one plain colour shows the same wherever it still covers, so
/// moving it or changing its size repaints only what it uncovered and what it
/// came to cover — and leaves the screen as one placed there afresh would.
#[test]
fn a_plain_window_moved_or_resized_repaints_only_where_it_came_and_went() {
    let glass = Color::rgba(0, 255, 0, 90);
    let placed = |c: &mut Compositor, to: Rect| {
        c.add_window(Point::new(6, 0), opaque(5, 24, RED));
        c.add_solid_window(to.origin, (to.width, to.height), glass)
    };
    let from = Rect::new(2, 2, 8, 6);
    for (to, changed) in [
        (Rect::new(4, 2, 8, 6), 2 * 6 * 2),
        (Rect::new(5, 4, 8, 6), 2 * (8 * 6 - 5 * 4)),
        (Rect::new(2, 2, 10, 9), 10 * 9 - 8 * 6),
        (Rect::new(2, 2, 4, 3), 8 * 6 - 4 * 3),
        (Rect::new(14, 12, 8, 6), 2 * 8 * 6),
    ] {
        let mut c = new_compositor(mode(24, 24), BLUE).expect("compositor");
        let window = placed(&mut c, from);
        c.composite();
        assert!(if (to.width, to.height) == (from.width, from.height) {
            c.move_window(window, to.origin)
        } else {
            c.resize_window(window, to)
        });
        let region = composite_checked(&mut c);
        let pixels: u32 = region.rects().iter().map(|r| r.width * r.height).sum();
        assert_eq!(pixels, changed, "to {to:?}: {region:?}");
        let mut fresh = new_compositor(mode(24, 24), BLUE).expect("compositor");
        placed(&mut fresh, to);
        fresh.composite();
        assert_eq!(c.frame(), fresh.frame(), "to {to:?}");
    }
}

/// A plain window that is not one plain rectangle — rounded, or casting a
/// shadow — changes at its edges wherever they go.
#[test]
fn a_plain_window_with_an_edge_of_its_own_repaints_where_it_still_covers() {
    let edged: [fn(&mut Compositor, WindowId) -> bool; 2] = [
        |c, window| c.set_corners(window, Corners::Rounded { radius: 3 }),
        |c, window| c.set_casts_shadow(window, true),
    ];
    for edge in edged {
        let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
        let window = c.add_solid_window(Point::new(10, 10), (12, 12), RED);
        assert!(edge(&mut c, window));
        c.composite();
        assert!(c.move_window(window, Point::new(12, 12)));
        let region = composite_checked(&mut c);
        assert!(region.contains(Point::new(16, 16)), "{region:?}");
        let mut fresh = new_compositor(mode(40, 40), BLUE).expect("compositor");
        let window = fresh.add_solid_window(Point::new(12, 12), (12, 12), RED);
        assert!(edge(&mut fresh, window));
        fresh.composite();
        assert_eq!(c.frame(), fresh.frame());
    }
}

#[test]
fn replacing_a_surface_always_marks_damage() {
    // Comparing two whole buffers costs more than recompositing the window,
    // so a replacement is assumed to differ.
    let mut c = new_compositor(mode(16, 16), BLUE).expect("compositor");
    let id = c.add_window(Point::new(1, 1), opaque(4, 4, RED));
    c.composite();

    assert!(c.set_surface(id, opaque(4, 4, RED)));
    assert_eq!(composite_checked(&mut c).rects(), &[Rect::new(1, 1, 4, 4)]);
}

#[test]
fn a_content_edit_marks_only_the_rectangle_it_reports() {
    let mut c = new_compositor(mode(32, 32), BLUE).expect("compositor");
    let id = add_client_window(&mut c, Point::new(4, 4), &opaque(16, 16, RED));
    c.composite();

    let green = Color::rgb(0, 255, 0);
    let edited = present_content(&mut c, id, |surface| {
        surface.set(2, 3, green.premultiply());
        (green, Rect::new(2, 3, 1, 1))
    });
    assert_eq!(edited, Some(green));

    // Content-local (2, 3) is screen (6, 7) for a window at (4, 4).
    assert_eq!(composite_checked(&mut c).rects(), &[Rect::new(6, 7, 1, 1)]);
    assert_eq!(frame_pixel(&c, 6, 7), [0, 255, 0, 255]);
    assert_eq!(frame_pixel(&c, 7, 7), [255, 0, 0, 255]);
}

#[test]
fn content_damage_is_offset_by_a_decorated_window_frame() {
    let (mut c, id) = decorated_compositor();
    c.composite();
    let client = c.window_client_rect(id).expect("decorated client");
    let outer = c.window(id).expect("window").bounds();
    assert!(client.left() > outer.left() && client.top() > outer.top());

    let edit = present_content(&mut c, id, |surface| {
        surface.set(0, 0, Color::rgb(0, 255, 0).premultiply());
        ((), Rect::new(0, 0, 2, 2))
    });
    assert_eq!(edit, Some(()));

    // The reported rectangle is content-local, so it lands at the client's
    // top-left inside the furniture band, never at the outer origin.
    let expected = Rect::new(client.left(), client.top(), 2, 2);
    assert_eq!(composite_checked(&mut c).rects(), &[expected]);
}

#[test]
fn content_damage_larger_than_the_window_is_clipped_to_its_client() {
    let mut c = new_compositor(mode(32, 32), BLUE).expect("compositor");
    let id = add_client_window(&mut c, Point::new(20, 20), &opaque(8, 8, RED));
    c.add_window(Point::new(0, 0), opaque(8, 8, BLUE));
    c.composite();
    let client = c.window_client_rect(id).expect("client");

    // An over-large report must never reach a neighbouring window's pixels.
    let edit = present_content(&mut c, id, |_surface| ((), Rect::new(0, 0, 1_000, 1_000)));
    assert_eq!(edit, Some(()));
    assert_eq!(composite_checked(&mut c).rects(), &[client]);
}

#[test]
fn an_empty_content_damage_marks_nothing_although_the_edit_ran() {
    let mut c = new_compositor(mode(16, 16), BLUE).expect("compositor");
    let id = add_client_window(&mut c, Point::new(2, 2), &opaque(4, 4, RED));
    c.composite();

    let mut ran = false;
    let edited = present_content(&mut c, id, |_surface| {
        ran = true;
        (42_u8, Rect::EMPTY)
    });
    assert_eq!(edited, Some(42));
    assert!(ran, "the edit still runs and reports its value");
    assert!(
        !c.has_damage(),
        "an edit that changed nothing repaints nothing"
    );
    assert!(composite_checked(&mut c).is_empty());
}

#[test]
fn editing_an_unknown_window_never_runs_the_edit() {
    let mut c = new_compositor(mode(16, 16), BLUE).expect("compositor");
    let mut ran = false;
    let edited = present_sized(&mut c, WindowId(9_999), (4, 4), |_surface, changed| {
        ran = true;
        changed.add(Rect::new(0, 0, 4, 4));
    });
    assert_eq!(edited, None);
    assert!(!ran);
}

// ---- present seam ----------------------------------------------------

#[test]
fn present_composites_then_writes_frame() {
    let m = mode(2, 2);
    let mut c = new_compositor(m, BLUE).expect("compositor");
    c.add_window(Point::ORIGIN, opaque(2, 2, RED));
    let mut display = MockDisplay::new(m);
    assert!(c.present(&mut display).is_ok());
    assert_eq!(display.last, c.frame());
    assert!(!c.has_damage());
}

#[test]
fn present_propagates_driver_error() {
    let m = mode(2, 2);
    let mut c = new_compositor(m, BLUE).expect("compositor");
    let mut display = MockDisplay::new(m);
    display.fail = true;
    assert_eq!(c.present(&mut display), Err(DriverError::DeviceFault));
}

#[test]
fn a_present_with_no_damage_never_touches_the_display() {
    let m = mode(8, 8);
    let mut c = new_compositor(m, BLUE).expect("compositor");
    let mut display = MockDisplay::new(m);

    // A new compositor marks the whole screen, so the desktop's very first
    // present still reaches the driver.
    assert!(c.present(&mut display).is_ok());
    assert_eq!(display.full_presents, 1);
    assert_eq!(display.last, c.frame());

    // A wake that changed nothing must cost neither the scan-out copy nor
    // the driver blit.
    display.last.clear();
    assert!(c.present(&mut display).is_ok());
    assert_eq!(display.full_presents, 1);
    assert!(display.regions.is_empty());
    assert!(display.last.is_empty(), "the driver was not called at all");
}

/// The reported stall's shape, at the compositor's own boundary: a frame
/// that changed two far-apart places — a popup and the title band its owner
/// repainted — publishes itself in **one** call naming both rectangles.
/// One call per rectangle was what made the driver copy a box spanning them,
/// twice.
#[test]
fn two_disjoint_dirty_rectangles_present_exactly_those_rectangles_in_one_call() {
    let m = mode(64, 64);
    let mut c = new_compositor(m, BLUE).expect("compositor");
    let mut display = MockDisplay::new(m);
    assert!(c.present(&mut display).is_ok());
    display.full_presents = 0;
    display.rect_presents = 0;

    // A repaint at the top-left and one at the bottom-right: their bounding
    // box is nearly the whole screen, the changed pixels are two small
    // rectangles.
    c.add_window(Point::ORIGIN, opaque(4, 4, RED));
    c.add_window(Point::new(56, 58), opaque(4, 4, RED));
    assert!(c.present(&mut display).is_ok());

    assert_eq!(
        display.full_presents, 0,
        "a partial frame is not a full present"
    );
    assert_eq!(
        display.rect_presents, 1,
        "a frame publishes itself once, whatever it changed"
    );
    assert_eq!(display.regions.len(), 2);
    assert!(display.regions.contains(&DamageRect {
        x: 0,
        y: 0,
        width_px: 4,
        height_px: 4,
    }));
    assert!(display.regions.contains(&DamageRect {
        x: 56,
        y: 58,
        width_px: 4,
        height_px: 4,
    }));
}

#[test]
fn whole_screen_damage_presents_the_frame_once() {
    let m = mode(32, 32);
    let mut c = new_compositor(m, BLUE).expect("compositor");
    let mut display = MockDisplay::new(m);
    assert!(c.present(&mut display).is_ok());
    display.full_presents = 0;

    assert!(c.set_background(RED));
    assert!(c.present(&mut display).is_ok());
    assert_eq!(display.full_presents, 1);
    assert!(
        display.regions.is_empty(),
        "a whole-screen region is one full present, never a region blit"
    );
}

/// Past the list's bound the frame presents its bounding box: over-covering
/// costs pixels, dropping a rectangle would leave stale ones on screen. It
/// is still one call — the bound is what the message can carry, not how
/// often a frame may publish.
#[test]
fn more_dirty_rectangles_than_the_list_holds_collapse_to_one_bounding_present() {
    let m = mode(64, 64);
    let mut c = new_compositor(m, BLUE).expect("compositor");
    let mut display = MockDisplay::new(m);
    assert!(c.present(&mut display).is_ok());
    display.full_presents = 0;
    display.rect_presents = 0;

    let count = i32::try_from(MAX_DAMAGE_RECTS + 1).expect("a small limit");
    for step in 0..count {
        c.add_window(Point::new(step * 6, 0), opaque(4, 4, RED));
    }
    assert!(c.present(&mut display).is_ok());

    assert_eq!(display.full_presents, 0);
    assert_eq!(display.rect_presents, 1);
    let width = u32::try_from((count - 1) * 6 + 4).expect("on screen");
    assert_eq!(
        display.regions,
        [DamageRect {
            x: 0,
            y: 0,
            width_px: width,
            height_px: 4,
        }]
    );

    // Exactly the bound still names every rectangle: the degradation begins
    // one past it, not at it.
    let mut c = new_compositor(m, BLUE).expect("compositor");
    let mut display = MockDisplay::new(m);
    assert!(c.present(&mut display).is_ok());
    display.regions.clear();
    for step in 0..count - 1 {
        c.add_window(Point::new(step * 6, 0), opaque(4, 4, RED));
    }
    assert!(c.present(&mut display).is_ok());
    assert_eq!(display.regions.len(), MAX_DAMAGE_RECTS);
}

// ---- shared theme integration (lib/theme) ---------------------------

#[test]
fn active_theme_drives_compositor_background() {
    // The compositor sources its root background from the active theme,
    // and a runtime theme switch (light -> dark) changes the colour the
    // screen clears to. One shared definition drives the WM.
    let mut themes = ThemeRegistry::with_builtins();
    let light_bg = themes.active().palette().desktop;
    let mut c = new_compositor(mode(2, 2), light_bg.into()).expect("compositor");
    c.composite();
    assert_eq!(frame_pixel(&c, 0, 0), light_bg.to_array());

    themes.set_active(ThemeId::DARK).expect("dark is built in");
    let dark_bg = themes.active().palette().desktop;
    assert_ne!(dark_bg, light_bg);
    let mut c = new_compositor(mode(2, 2), dark_bg.into()).expect("compositor");
    c.composite();
    assert_eq!(frame_pixel(&c, 0, 0), dark_bg.to_array());
}

#[test]
fn theme_corner_radius_shapes_windows() {
    // A window takes its corner radius from the active theme's metrics
    // through the single compositor rounded-corner path: the
    // rounded corner still reveals the background behind it.
    let themes = ThemeRegistry::with_builtins();
    let radius = themes.active().metrics().window_corner_radius;
    let corners = Corners::from_radius(radius);
    assert_eq!(corners, Corners::Rounded { radius });
    assert_eq!(Corners::from_radius(0), Corners::Square);

    let mut c = new_compositor(mode(20, 20), BLUE).expect("compositor");
    let id = c.add_window(Point::ORIGIN, opaque(20, 20, RED));
    assert!(c.set_corners(id, corners));
    c.composite();
    assert_eq!(frame_pixel(&c, 0, 0), [0, 0, 255, 255]); // corner clipped to bg
    assert_eq!(frame_pixel(&c, 10, 10), [255, 0, 0, 255]); // centre opaque
}

// ---- input routing ---------------------------------------------------

use crate::input::{
    ClickKind, DoubleClickTracker, InputEvent, InputResponse, InputRouter, Key, Modifiers,
    NamedKey, PinchPhase, PointerButton, PointerFocus,
};

/// The clock reading an event is delivered at when its *time* is immaterial,
/// which is every case below but the title-bar double-click.
///
/// Two title-bar presses at this one reading **do** pair, since no time
/// passes between them: a test whose meaning depends on timing passes its own
/// readings, and a new test that presses a title bar twice must too.
const T0: u64 = 0;

fn press_primary() -> InputEvent {
    InputEvent::PointerPressed {
        button: PointerButton::Primary,
    }
}

fn key_pressed(key: Key) -> InputEvent {
    InputEvent::KeyPressed {
        key,
        modifiers: Modifiers::default(),
    }
}

fn release_primary() -> InputEvent {
    InputEvent::PointerReleased {
        button: PointerButton::Primary,
    }
}

fn press_secondary() -> InputEvent {
    InputEvent::PointerPressed {
        button: PointerButton::Secondary,
    }
}

fn moved(x: i32, y: i32) -> InputEvent {
    InputEvent::PointerMoved {
        to: Point::new(x, y),
    }
}

#[test]
fn hit_test_picks_top_most_visible_window() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    let bottom = c.add_window(Point::new(0, 0), opaque(20, 20, RED));
    let top = c.add_window(Point::new(10, 10), opaque(20, 20, RED));

    // Overlap region resolves to the higher window.
    assert_eq!(c.window_at(Point::new(15, 15)), Some(top));
    // Only the bottom window covers this point.
    assert_eq!(c.window_at(Point::new(2, 2)), Some(bottom));
    // Background.
    assert_eq!(c.window_at(Point::new(35, 35)), None);

    // A hidden window is not hit even where it lies on top.
    assert!(c.set_visible(top, false));
    assert_eq!(c.window_at(Point::new(15, 15)), Some(bottom));
}

#[test]
fn press_activates_raises_and_focuses() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    let bottom = c.add_window(Point::new(0, 0), opaque(30, 30, RED));
    let top = c.add_window(Point::new(20, 0), opaque(20, 30, RED));
    let mut router = InputRouter::new();

    // Press on the bottom window where the top does not cover it. A hover
    // over client content is delivered to that window (undecorated test
    // windows are all client) so its in-content controls can track the
    // pointer.
    let r = router.handle(moved(5, 5), &mut c, T0);
    assert_eq!(
        r,
        InputResponse::ClientPointerMoved {
            window: bottom,
            local: Point::new(5, 5),
        }
    );
    let r = router.handle(press_primary(), &mut c, T0);
    assert_eq!(
        r,
        InputResponse::Activated {
            window: bottom,
            local: Point::new(5, 5),
        }
    );
    assert_eq!(router.focused(), Some(bottom));
    // The activated window is now the top of the z-order: in the
    // overlap it wins, while a point only `top` covers still hits `top`.
    assert_eq!(c.window_at(Point::new(22, 5)), Some(bottom)); // overlap now bottom-on-top
    assert_eq!(c.window_at(Point::new(35, 5)), Some(top)); // only top covers here
}

#[test]
fn secondary_press_activates_and_delivers_to_the_client() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    let bottom = c.add_window(Point::new(0, 0), opaque(30, 30, RED));
    let top = c.add_window(Point::new(20, 0), opaque(20, 30, RED));
    let mut router = InputRouter::new();

    // A right-click on the bottom window (where the top does not cover it)
    // raises+focuses it exactly as a primary press does, and is delivered to
    // the client as a secondary press — the event a client uses to open its
    // context menu (undecorated test windows have no furniture, so the client
    // area is the whole window).
    router.handle(moved(5, 5), &mut c, T0);
    assert_eq!(
        router.handle(press_secondary(), &mut c, T0),
        InputResponse::SecondaryActivated {
            window: bottom,
            local: Point::new(5, 5),
        }
    );
    assert_eq!(router.focused(), Some(bottom));
    assert_eq!(c.window_at(Point::new(22, 5)), Some(bottom)); // raised over top
    let _ = top;
}

#[test]
fn secondary_press_on_desktop_is_reported_to_the_desktop_and_changes_nothing() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    let win = c.add_window(Point::new(0, 0), opaque(10, 10, RED));
    let mut router = InputRouter::new();
    assert!(router.focus(win, &c));

    // A right-click on the bare desktop is the desktop's own question to
    // answer: the window manager reports it and synthesises no menu itself.
    router.handle(moved(30, 30), &mut c, T0);
    assert_eq!(
        router.handle(press_secondary(), &mut c, T0),
        InputResponse::DesktopSecondaryPressed
    );
    // Unlike the primary press, it activates nothing: the focused window
    // keeps the keyboard and the z-order is untouched.
    assert_eq!(router.focused(), Some(win));
    assert_eq!(c.window_at(Point::new(5, 5)), Some(win));
}

#[test]
fn a_pointer_transparent_window_never_takes_the_pointer() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let under = c.add_window(Point::new(10, 10), opaque(40, 40, RED));
    let overlay = c.add_window(Point::new(15, 15), opaque(20, 20, GREEN));
    let at = Point::new(20, 20);

    // Stacked above, the overlay is the target — until it is made
    // input-transparent, when the pointer passes straight through it.
    assert_eq!(c.window_at(at), Some(overlay));
    assert!(c.set_pointer_catch(overlay, PointerCatch::None));
    assert_eq!(
        c.window_at(at),
        Some(under),
        "a non-interactive overlay must not shadow the window beneath it"
    );
    assert_eq!(
        c.pointer_target(at),
        Some(PointerTarget::Window(under)),
        "and it is never resolved to as a pointer target either"
    );

    // It is still composited: transparency to *input* says nothing about
    // pixels.
    assert!(c.window(overlay).expect("still tracked").is_visible());
    assert!(c.set_pointer_catch(overlay, PointerCatch::Bounds));
    assert_eq!(c.window_at(at), Some(overlay), "and it is reversible");
    assert!(
        !c.set_pointer_catch(WindowId(9_999), PointerCatch::None),
        "an unknown window is refused rather than silently accepted"
    );

    // A press therefore activates the window beneath, not the overlay — the
    // press raises it, so this is checked last.
    assert!(c.set_pointer_catch(overlay, PointerCatch::None));
    let mut router = InputRouter::new();
    router.handle(moved(at.x, at.y), &mut c, T0);
    assert!(matches!(
        router.handle(press_primary(), &mut c, T0),
        InputResponse::Activated { window, .. } if window == under
    ));
}

#[test]
fn press_on_desktop_clears_focus() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    let win = c.add_window(Point::new(0, 0), opaque(10, 10, RED));
    let mut router = InputRouter::new();

    router.handle(moved(5, 5), &mut c, T0);
    assert!(matches!(
        router.handle(press_primary(), &mut c, T0),
        InputResponse::Activated { window, .. } if window == win
    ));
    assert_eq!(router.focused(), Some(win));

    // Click the background.
    router.handle(moved(30, 30), &mut c, T0);
    assert_eq!(
        router.handle(press_primary(), &mut c, T0),
        InputResponse::DesktopPressed
    );
    assert_eq!(router.focused(), None);
}

#[test]
fn focus_gives_keyboard_focus_to_a_known_window() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    let win = c.add_window(Point::ORIGIN, opaque(10, 10, RED));
    let mut router = InputRouter::new();

    assert_eq!(router.focused(), None);
    assert!(router.focus(win, &c), "a known window can be focused");
    assert_eq!(router.focused(), Some(win));

    router.unfocus();
    assert_eq!(router.focused(), None, "unfocus drops keyboard focus");
}

#[test]
fn focus_fails_closed_for_an_unknown_window() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    let win = c.add_window(Point::ORIGIN, opaque(10, 10, RED));
    assert!(c.remove(win), "the window is removed");
    let mut router = InputRouter::new();

    assert!(
        !router.focus(win, &c),
        "focusing a window the compositor no longer knows fails closed"
    );
    assert_eq!(router.focused(), None);
}

#[test]
fn key_is_delivered_to_the_focused_window() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    let win = c.add_window(Point::ORIGIN, opaque(10, 10, RED));
    let mut router = InputRouter::new();
    assert!(router.focus(win, &c));

    assert_eq!(
        router.handle(key_pressed(Key::Char('k')), &mut c, T0),
        InputResponse::Key {
            window: win,
            key: Key::Char('k'),
            modifiers: Modifiers::default(),
            pressed: true,
        }
    );
    assert_eq!(
        router.handle(
            InputEvent::KeyReleased {
                key: Key::Named(NamedKey::Enter),
                modifiers: Modifiers {
                    shift: true,
                    ..Modifiers::default()
                },
            },
            &mut c,
            T0
        ),
        InputResponse::Key {
            window: win,
            key: Key::Named(NamedKey::Enter),
            modifiers: Modifiers {
                shift: true,
                ..Modifiers::default()
            },
            pressed: false,
        }
    );
}

#[test]
fn key_without_focus_goes_to_the_desktop_not_to_a_window() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    c.add_window(Point::ORIGIN, opaque(10, 10, RED));
    let mut router = InputRouter::new();

    assert_eq!(router.focused(), None);
    assert_eq!(
        router.handle(key_pressed(Key::Char('a')), &mut c, T0),
        InputResponse::DesktopKey {
            key: Key::Char('a'),
            modifiers: Modifiers::default(),
            pressed: true,
        }
    );
}

#[test]
fn key_to_a_vanished_focus_falls_back_to_the_desktop_and_drops_focus() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    let win = c.add_window(Point::ORIGIN, opaque(10, 10, RED));
    let mut router = InputRouter::new();
    assert!(router.focus(win, &c));

    assert!(c.remove(win), "the focused window is removed");
    assert_eq!(
        router.handle(key_pressed(Key::Char('a')), &mut c, T0),
        InputResponse::DesktopKey {
            key: Key::Char('a'),
            modifiers: Modifiers::default(),
            pressed: true,
        }
    );
    assert_eq!(
        router.focused(),
        None,
        "a key to a vanished window drops stale focus"
    );
}

#[test]
fn an_unhandled_button_does_not_change_focus() {
    // The primary button activates and the secondary opens a context menu
    // (both raise+focus); the middle button carries no window-manager meaning,
    // so it is consumed without changing focus.
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    c.add_window(Point::new(0, 0), opaque(10, 10, RED));
    let mut router = InputRouter::new();

    router.handle(moved(5, 5), &mut c, T0);
    let r = router.handle(
        InputEvent::PointerPressed {
            button: PointerButton::Middle,
        },
        &mut c,
        T0,
    );
    assert_eq!(r, InputResponse::Ignored);
    assert_eq!(router.focused(), None);
}

#[test]
fn move_grab_drags_focused_window() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let win = c.add_window(Point::new(10, 10), opaque(20, 20, RED));
    let mut router = InputRouter::new();

    // Activate, then begin a move-grab (as decorations would on a
    // title-bar press) and drag.
    router.handle(moved(15, 12), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    assert!(router.begin_move(&c));
    assert!(router.is_moving());

    // Pointer moves by (+20, +8); window tracks it, grab offset (5, 2)
    // preserved.
    let r = router.handle(moved(35, 20), &mut c, T0);
    assert_eq!(
        r,
        InputResponse::Moved {
            window: win,
            origin: Point::new(30, 18),
        }
    );
    assert_eq!(
        c.window(win).map(super::window::Window::origin),
        Some(Point::new(30, 18))
    );

    // Release ends the grab; further motion no longer moves the window.
    assert_eq!(
        router.handle(release_primary(), &mut c, T0),
        InputResponse::MoveEnded { window: win }
    );
    assert!(!router.is_moving());
    assert_eq!(
        router.handle(moved(60, 60), &mut c, T0),
        InputResponse::DesktopPointerMoved
    );
    assert_eq!(
        c.window(win).map(super::window::Window::origin),
        Some(Point::new(30, 18))
    );
}

/// A press held on a window's content is carried on as a move of a window
/// it opened, without a release reaching the content; with no such press
/// held, nothing is carried.
#[test]
fn a_held_press_is_carried_on_as_a_move_of_another_window() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let owner = c.add_window(Point::new(0, 0), opaque(40, 40, RED));
    let tool = c
        .add_floating_window(owner, Point::new(50, 50), opaque(10, 10, GREEN))
        .expect("the owner is a window");
    let mut router = InputRouter::new();
    assert!(
        !router.carry(owner, tool, Point::new(2, 3), &mut c),
        "no press is held"
    );
    router.handle(moved(10, 10), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    assert!(
        !router.carry(tool, owner, Point::ORIGIN, &mut c),
        "not held there"
    );
    assert!(router.carry(owner, tool, Point::new(2, 3), &mut c));
    assert_eq!(
        c.window(tool).map(crate::window::Window::origin),
        Some(Point::new(8, 7))
    );
    assert_eq!(router.focused(), Some(owner), "the keyboard stays");
    assert_eq!(
        router.handle(moved(20, 30), &mut c, T0),
        InputResponse::Moved {
            window: tool,
            origin: Point::new(18, 27),
        }
    );
    assert_eq!(
        router.handle(release_primary(), &mut c, T0),
        InputResponse::MoveEnded { window: tool },
        "the release ends the move and reaches no content"
    );
    assert!(router.client_grab().is_none());
}

#[test]
fn begin_move_fails_closed_without_focus() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    c.add_window(Point::new(0, 0), opaque(10, 10, RED));
    let mut router = InputRouter::new();

    assert!(!router.begin_move(&c));
    assert!(!router.is_moving());
}

#[test]
fn drag_ends_if_grabbed_window_removed() {
    let mut c = new_compositor(mode(60, 60), BLUE).expect("compositor");
    let win = c.add_window(Point::new(10, 10), opaque(20, 20, RED));
    let mut router = InputRouter::new();

    router.handle(moved(15, 15), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    assert!(router.begin_move(&c));

    assert!(c.remove(win));
    assert_eq!(
        router.handle(moved(40, 40), &mut c, T0),
        InputResponse::MoveEnded { window: win }
    );
    assert!(!router.is_moving());
}

#[test]
fn client_hover_moves_route_to_the_window_under_the_pointer() {
    let mut c = new_compositor(mode(60, 60), BLUE).expect("compositor");
    let win = c.add_window(Point::new(10, 10), opaque(20, 20, RED));
    let mut router = InputRouter::new();

    // A hover over client content is delivered window-local so the client's
    // in-content controls (a scrollbar, a menu) can track the pointer.
    assert_eq!(
        router.handle(moved(15, 12), &mut c, T0),
        InputResponse::ClientPointerMoved {
            window: win,
            local: Point::new(5, 2),
        }
    );
    // A hover over the desktop belongs to no client — it belongs to the
    // desktop layer's owner, which is told rather than left guessing.
    assert_eq!(
        router.handle(moved(50, 50), &mut c, T0),
        InputResponse::DesktopPointerMoved
    );
}

/// The window whose content the pointer leaves — for another window, the
/// desktop, or a release outside it once a press there ends — is owed word of
/// it, with where it last saw the pointer, so nothing in it stays lit.
#[test]
fn a_window_the_pointer_leaves_is_owed_word_of_it() {
    let mut c = new_compositor(mode(80, 60), BLUE).expect("compositor");
    let left = c.add_window(Point::new(5, 10), opaque(20, 20, RED));
    let right = c.add_window(Point::new(40, 10), opaque(20, 20, RED));
    let mut router = InputRouter::new();

    router.handle(moved(10, 15), &mut c, T0);
    router.handle(moved(12, 16), &mut c, T0);
    assert_eq!(
        router.take_client_left(),
        None,
        "moving within it leaves nothing"
    );
    router.handle(moved(45, 15), &mut c, T0);
    assert_eq!(router.take_client_left(), Some((left, Point::new(7, 6))));
    router.handle(moved(70, 50), &mut c, T0);
    assert_eq!(router.take_client_left(), Some((right, Point::new(5, 5))));
    assert_eq!(router.take_client_left(), None, "told once");

    router.handle(moved(10, 15), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    router.handle(moved(70, 50), &mut c, T0);
    assert_eq!(router.take_client_left(), None, "a press holds the pointer");
    router.handle(release_primary(), &mut c, T0);
    assert_eq!(router.take_client_left(), Some((left, Point::new(19, 19))));

    router.handle(moved(45, 15), &mut c, T0);
    router.set_pointer_focus(PointerFocus::Left, &mut c);
    assert_eq!(
        router.take_client_left(),
        Some((right, Point::new(5, 5))),
        "a pointer taken elsewhere leaves it too"
    );
}

#[test]
fn client_press_captures_the_pointer_until_release() {
    let mut c = new_compositor(mode(60, 60), BLUE).expect("compositor");
    let win = c.add_window(Point::new(10, 10), opaque(20, 20, RED));
    let mut router = InputRouter::new();

    // Press on the client content: activates the window and takes the
    // implicit pointer grab.
    router.handle(moved(15, 15), &mut c, T0);
    assert_eq!(
        router.handle(press_primary(), &mut c, T0),
        InputResponse::Activated {
            window: win,
            local: Point::new(5, 5),
        }
    );

    // A move during the grab is delivered to the grabbed window as an
    // in-content drag, even once the pointer leaves the window: the position
    // is clamped into the client so the drag keeps tracking rather than
    // wrapping or jumping.
    assert_eq!(
        router.handle(moved(25, 25), &mut c, T0),
        InputResponse::ClientPointerMoved {
            window: win,
            local: Point::new(15, 15),
        }
    );
    assert_eq!(
        router.handle(moved(100, 100), &mut c, T0),
        InputResponse::ClientPointerMoved {
            window: win,
            local: Point::new(19, 19),
        }
    );

    // The release completes the in-content click/drag on the grabbed window
    // and ends the grab; a later move is a plain hover again.
    assert_eq!(
        router.handle(release_primary(), &mut c, T0),
        InputResponse::ClientPointerReleased {
            window: win,
            local: Point::new(19, 19),
            button: PointerButton::Primary,
        }
    );
    assert_eq!(
        router.handle(moved(15, 15), &mut c, T0),
        InputResponse::ClientPointerMoved {
            window: win,
            local: Point::new(5, 5),
        }
    );
}

#[test]
fn client_grab_ends_if_grabbed_window_removed() {
    let mut c = new_compositor(mode(60, 60), BLUE).expect("compositor");
    let win = c.add_window(Point::new(10, 10), opaque(20, 20, RED));
    let mut router = InputRouter::new();

    router.handle(moved(15, 15), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    assert!(c.remove(win));
    // With the grabbed window gone, the drag fails closed rather than naming
    // a window that no longer exists: neither the motion nor the release
    // names a recipient.
    assert_eq!(
        router.handle(moved(20, 20), &mut c, T0),
        InputResponse::Ignored
    );
    assert_eq!(
        router.handle(release_primary(), &mut c, T0),
        InputResponse::Ignored
    );
}

#[test]
fn pointer_position_tracks_motion() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    let mut router = InputRouter::new();
    assert_eq!(router.pointer(), Point::ORIGIN);
    router.handle(moved(7, 9), &mut c, T0);
    assert_eq!(router.pointer(), Point::new(7, 9));
}

/// A solid opaque `size`×`size` cursor image in `color`, hotspot at the
/// top-left, built through the shared cursor library.
pub(crate) fn solid_cursor(size: u32, color: Color) -> tairix_cursor::CursorImage {
    use tairix_cursor::{Shape, VectorCursor};
    let s = i32::try_from(size).expect("small");
    let shape = Shape::from_points(color, &[(0, 0), (s, 0), (s, s), (0, s)]);
    VectorCursor::new(size, 0, 0, alloc::vec![shape])
        .rasterise(size)
        .expect("renderable")
}

#[test]
fn cursor_overlay_composites_over_the_desktop() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    c.set_cursor(solid_cursor(8, RED), Point::new(10, 10));
    assert_eq!(c.cursor_bounds(), Some(Rect::new(10, 10, 8, 8)));
    c.composite();
    // Under the cursor: red. Away from it: the blue desktop.
    assert_eq!(frame_pixel(&c, 12, 12), [255, 0, 0, 255]);
    assert_eq!(frame_pixel(&c, 30, 30), [0, 0, 255, 255]);
}

#[test]
fn cursor_overlay_draws_above_windows() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    let green = Color::rgb(0, 255, 0);
    c.add_window(Point::new(0, 0), opaque(40, 40, green));
    c.set_cursor(solid_cursor(8, RED), Point::new(4, 4));
    c.composite();
    assert_eq!(frame_pixel(&c, 5, 5), [255, 0, 0, 255]);
    assert_eq!(frame_pixel(&c, 30, 30), [0, 255, 0, 255]);
}

#[test]
fn moving_the_cursor_restores_pixels_behind_it() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    c.set_cursor(solid_cursor(8, RED), Point::new(2, 2));
    c.composite();
    assert_eq!(frame_pixel(&c, 4, 4), [255, 0, 0, 255]);

    assert!(c.move_cursor(Point::new(20, 20)));
    c.composite();
    // The vacated area is the blue desktop again; the new area is red.
    assert_eq!(frame_pixel(&c, 4, 4), [0, 0, 255, 255]);
    assert_eq!(frame_pixel(&c, 22, 22), [255, 0, 0, 255]);
}

#[test]
fn hiding_the_cursor_restores_the_pixels_beneath() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    c.set_cursor(solid_cursor(8, RED), Point::new(2, 2));
    c.composite();
    assert_eq!(frame_pixel(&c, 4, 4), [255, 0, 0, 255]);

    assert!(c.set_cursor_hidden(true));
    assert_eq!(c.cursor_bounds(), None);
    assert!(c.has_cursor(), "hidden, not dropped");
    c.composite();
    assert_eq!(frame_pixel(&c, 4, 4), [0, 0, 255, 255]);
}

#[test]
fn moving_fails_closed_without_a_cursor_and_hiding_waits_for_one() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    assert!(!c.move_cursor(Point::new(5, 5)));
    assert!(!c.has_cursor());
    assert!(c.set_cursor_hidden(true));
    assert!(!c.set_cursor_hidden(true), "already hidden");
    c.set_cursor(solid_cursor(8, RED), Point::new(2, 2));
    assert_eq!(
        c.cursor_bounds(),
        None,
        "installed while hidden, still hidden"
    );
    c.composite();
    assert_eq!(frame_pixel(&c, 4, 4), [0, 0, 255, 255]);
}

/// A hidden cursor still follows the pointer and still takes a new shape,
/// so it comes back as the pointer now is rather than where it was hidden.
#[test]
fn a_hidden_cursor_reappears_where_and_as_the_pointer_now_is() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    c.set_cursor(solid_cursor(4, RED), Point::new(2, 2));
    c.composite();
    assert!(c.set_cursor_hidden(true));
    c.composite();

    assert!(c.move_cursor(Point::new(20, 20)));
    c.set_cursor(solid_cursor(8, RED), Point::new(20, 20));
    assert!(!c.has_damage(), "nothing on screen moved");

    assert!(c.set_cursor_hidden(false));
    assert_eq!(c.cursor_bounds(), Some(Rect::new(20, 20, 8, 8)));
    assert_eq!(
        composite_checked(&mut c).rects(),
        &[Rect::new(20, 20, 8, 8)]
    );
    assert_eq!(frame_pixel(&c, 26, 26), [255, 0, 0, 255]);
    assert_eq!(frame_pixel(&c, 3, 3), [0, 0, 255, 255]);
}

/// A window covering the whole screen, and the cursor over it, hidden: no
/// pixel of the pointer reaches the frame.
#[test]
fn a_hidden_cursor_draws_nothing_over_a_full_screen_window() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    let black = Color::rgb(0, 0, 0);
    c.add_window(Point::new(0, 0), opaque(40, 40, black));
    c.set_cursor(solid_cursor(8, RED), Point::new(10, 10));
    c.composite();
    assert_eq!(frame_pixel(&c, 12, 12), [255, 0, 0, 255]);
    assert!(c.set_cursor_hidden(true));
    c.composite();
    assert_eq!(frame_pixel(&c, 12, 12), [0, 0, 0, 255]);
}

#[test]
fn replacing_the_cursor_image_marks_both_footprints_dirty() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    c.set_cursor(solid_cursor(8, RED), Point::new(2, 2));
    c.composite();
    assert!(!c.has_damage());

    // A larger cursor at the same hotspot: setting it must re-dirty the area.
    c.set_cursor(solid_cursor(12, RED), Point::new(2, 2));
    assert!(c.has_damage());
    c.composite();
    assert_eq!(c.cursor_bounds(), Some(Rect::new(2, 2, 12, 12)));
    assert_eq!(frame_pixel(&c, 12, 12), [255, 0, 0, 255]);
}

#[test]
fn a_cursor_sweep_damages_only_the_rectangle_it_left_and_the_one_it_reached() {
    let mut c = new_compositor(mode(64, 64), BLUE).expect("compositor");
    c.set_cursor(solid_cursor(4, RED), Point::ORIGIN);
    c.composite();

    // A whole batch of pointer samples pumped between two composites: the
    // intermediate positions were never drawn, so their pixels are already
    // correct and recompositing them is pure waste.
    for x in 1..=8 {
        assert!(c.move_cursor(Point::new(x, 0)));
    }
    let region = composite_checked(&mut c);
    assert_eq!(
        region.rects().len(),
        2,
        "one rectangle per sample would be 9"
    );
    assert!(region.rects().contains(&Rect::new(0, 0, 4, 4)));
    assert!(region.rects().contains(&Rect::new(8, 0, 4, 4)));
}

#[test]
fn a_single_cursor_move_damages_both_of_its_rectangles() {
    let mut c = new_compositor(mode(64, 64), BLUE).expect("compositor");
    c.set_cursor(solid_cursor(4, RED), Point::ORIGIN);
    c.composite();

    assert!(c.move_cursor(Point::new(8, 0)));
    let region = composite_checked(&mut c);
    assert_eq!(region.rects().len(), 2);
    assert!(region.rects().contains(&Rect::new(0, 0, 4, 4)));
    assert!(region.rects().contains(&Rect::new(8, 0, 4, 4)));
}

#[test]
fn hiding_and_reshowing_the_cursor_damages_one_rectangle_each() {
    let mut c = new_compositor(mode(64, 64), BLUE).expect("compositor");
    c.set_cursor(solid_cursor(4, RED), Point::new(10, 10));
    c.composite();

    // Hiding restores what the cursor covered and touches nothing else...
    assert!(c.set_cursor_hidden(true));
    assert_eq!(
        composite_checked(&mut c).rects(),
        &[Rect::new(10, 10, 4, 4)]
    );

    // ...and showing it elsewhere paints only where it now is.
    assert!(c.move_cursor(Point::new(30, 30)));
    assert!(c.set_cursor_hidden(false));
    assert_eq!(
        composite_checked(&mut c).rects(),
        &[Rect::new(30, 30, 4, 4)]
    );
    assert_eq!(frame_pixel(&c, 31, 31), [255, 0, 0, 255]);
    assert_eq!(frame_pixel(&c, 11, 11), [0, 0, 255, 255]);
}

/// Composite a small scene with a window under the pointer, apply every
/// `sample` to the cursor, composite once more, and return the resulting
/// scan-out frame — the shape of a desktop wake that pumps a batch of
/// pointer motion before repainting.
fn cursor_sweep_frame(samples: &[Point]) -> alloc::vec::Vec<u8> {
    let mut c = new_compositor(mode(24, 24), BLUE).expect("compositor");
    c.add_window(Point::new(4, 4), opaque(12, 12, RED));
    c.set_cursor(solid_cursor(6, Color::rgb(0, 255, 0)), Point::ORIGIN);
    c.composite();
    for &sample in samples {
        assert!(c.move_cursor(sample));
    }
    c.composite();
    c.frame().to_vec()
}

#[test]
fn a_swept_cursor_composites_the_frame_a_single_move_would() {
    // The decisive check that damaging only the leaving and arriving
    // rectangles is not lossy: a sweep of samples must leave the screen
    // byte-for-byte where one move to the same place leaves it.
    let sweep: alloc::vec::Vec<Point> = (1..=10).map(|step| Point::new(step, step)).collect();
    let swept = cursor_sweep_frame(&sweep);
    let direct = cursor_sweep_frame(&[Point::new(10, 10)]);
    assert_eq!(swept, direct);

    // ...and the sweep really did move the cursor rather than draw nothing.
    assert_ne!(swept, cursor_sweep_frame(&[Point::ORIGIN]));
}

// ---- the pointer's trail and halo ------------------------------------

use crate::pointer::{Ghost, Halo, HaloRing};

fn near(pixel: [u8; 4], expected: [u8; 4]) -> bool {
    pixel
        .iter()
        .zip(expected)
        .all(|(got, want)| got.abs_diff(want) <= 1)
}

#[test]
fn a_trail_ghost_is_the_cursor_at_its_opacity_and_lies_beneath_it() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    c.set_cursor(solid_cursor(8, RED), Point::new(20, 20));
    assert!(c.set_pointer_trail(&[
        Ghost {
            at: Point::new(2, 2),
            opacity: 128,
        },
        Ghost {
            at: Point::new(18, 18),
            opacity: 200,
        },
    ]));
    c.composite();
    let ghost = frame_pixel(&c, 4, 4);
    assert!(
        near(ghost, [128, 0, 127, 255]),
        "half red over blue: {ghost:?}"
    );
    assert_eq!(
        frame_pixel(&c, 22, 22),
        [255, 0, 0, 255],
        "the cursor is on top"
    );
    assert_eq!(frame_pixel(&c, 30, 30), [0, 0, 255, 255]);

    assert!(c.set_pointer_trail(&[]));
    c.composite();
    assert_eq!(
        frame_pixel(&c, 4, 4),
        [0, 0, 255, 255],
        "a spent trail is gone"
    );
}

/// A locate beacon's halo damages many small rectangles a frame; composing
/// them over a window allocates nothing, frame after frame of its run.
#[test]
fn a_halo_over_a_window_composes_its_frames_without_allocating() {
    let screen = mode(300, 300);
    let mut c = new_compositor(screen, BLUE).expect("compositor");
    let mut display = TakingDisplay {
        mode: screen,
        presents: 0,
    };
    c.add_window(Point::new(40, 40), opaque(220, 220, GREEN));
    c.set_cursor(solid_cursor(4, RED), Point::new(150, 150));
    let ring = |radius| {
        let mut halo = Halo::new();
        assert!(halo.push(HaloRing {
            radius,
            width: 4,
            color: Color::rgb(0, 255, 0),
        }));
        halo
    };
    // A first run grows the storage the compositor keeps to this halo's size.
    let run = [20, 40, 60, 80, 100];
    for radius in run {
        c.set_pointer_halo(&ring(radius));
        c.present(&mut display).expect("presented");
    }

    for radius in run {
        assert!(c.set_pointer_halo(&ring(radius)));
        let (presented, metering) = tairix_fuzzseed::meter::metered(|| c.present(&mut display));
        presented.expect("presented");
        assert_eq!(metering.allocations, 0, "radius {radius}: {metering:?}");
    }
}

#[test]
fn a_halo_recomposes_its_rings_and_leaves_the_hole_inside_them_alone() {
    let mut c = new_compositor(mode(300, 300), BLUE).expect("compositor");
    c.set_cursor(solid_cursor(4, RED), Point::new(150, 150));
    c.composite();
    let mut halo = Halo::new();
    assert!(halo.push(HaloRing {
        radius: 100,
        width: 4,
        color: Color::rgb(0, 255, 0),
    }));
    assert!(c.set_pointer_halo(&halo));
    c.composite();
    assert_eq!(
        frame_pixel(&c, 150 + 98, 150),
        [0, 255, 0, 255],
        "on the ring"
    );
    assert_eq!(
        frame_pixel(&c, 150 - 60, 150),
        [0, 0, 255, 255],
        "inside it"
    );
    let square = 200 * 200;
    assert!(
        c.frame_stats().damaged_px * 3 < square,
        "{} px recomposed for a thin ring",
        c.frame_stats().damaged_px
    );
    assert!(!c.set_pointer_halo(&halo), "an unchanged halo is no work");
    assert!(c.set_pointer_halo(&Halo::new()));
    c.composite();
    assert_eq!(
        frame_pixel(&c, 150 + 98, 150),
        [0, 0, 255, 255],
        "and it is gone"
    );
}

#[test]
fn hiding_the_pointer_takes_its_trail_and_halo_with_it() {
    let mut c = new_compositor(mode(100, 100), BLUE).expect("compositor");
    c.set_cursor(solid_cursor(4, RED), Point::new(50, 50));
    c.set_pointer_trail(&[Ghost {
        at: Point::new(10, 10),
        opacity: 255,
    }]);
    let mut halo = Halo::new();
    halo.push(HaloRing {
        radius: 30,
        width: 3,
        color: Color::rgb(0, 255, 0),
    });
    c.set_pointer_halo(&halo);
    c.composite();
    assert!(c.set_cursor_hidden(true));
    c.composite();
    assert_eq!(frame_pixel(&c, 11, 11), [0, 0, 255, 255]);
    assert_eq!(frame_pixel(&c, 50 + 28, 50), [0, 0, 255, 255]);
    assert_eq!(frame_pixel(&c, 51, 51), [0, 0, 255, 255]);
}

// ---- cursor selection from interaction state -------------------------

use crate::select::{desired_cursor, CursorController, ENLARGED_SIDE_PX, FULLY_ENLARGED};
use crate::window::CursorHint;
use tairix_cursor::{CursorRegistry, CursorTheme, CURSOR_BASE_SIDE_PX};
use tairix_geometry::Scale;
use tairix_theme::{CursorKind, CursorSetId};

#[test]
fn window_cursor_hint_round_trips_and_unknown_id_fails_closed() {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    let win = c.add_window(Point::new(0, 0), opaque(10, 10, RED));

    // Default hint is the plain arrow.
    assert_eq!(
        c.window_cursor(win),
        Some(CursorHint::Shape(CursorKind::Arrow))
    );
    assert!(c.set_window_cursor(win, CursorHint::Shape(CursorKind::Text)));
    assert_eq!(
        c.window_cursor(win),
        Some(CursorHint::Shape(CursorKind::Text))
    );

    // An unknown window changes nothing.
    let ghost = c.add_window(Point::ORIGIN, opaque(1, 1, RED));
    assert!(c.remove(ghost));
    assert!(!c.set_window_cursor(ghost, CursorHint::Shape(CursorKind::Pointer)));
    assert_eq!(c.window_cursor(ghost), None);
}

#[test]
fn desired_cursor_reflects_the_window_under_the_pointer() {
    let mut c = new_compositor(mode(60, 60), BLUE).expect("compositor");
    let win = c.add_window(Point::new(10, 10), opaque(20, 20, RED));
    let mut router = InputRouter::new();

    // Over the desktop background: the plain arrow.
    router.handle(moved(50, 50), &mut c, T0);
    assert_eq!(
        desired_cursor(router.pointer(), &router, &c),
        CursorHint::Shape(CursorKind::Arrow)
    );

    // Over a default window: still the arrow.
    router.handle(moved(15, 15), &mut c, T0);
    assert_eq!(
        desired_cursor(router.pointer(), &router, &c),
        CursorHint::Shape(CursorKind::Arrow)
    );

    // The window advertises a text cursor over its content.
    assert!(c.set_window_cursor(win, CursorHint::Shape(CursorKind::Text)));
    assert_eq!(
        desired_cursor(router.pointer(), &router, &c),
        CursorHint::Shape(CursorKind::Text)
    );

    // Moving back to the background returns to the arrow.
    router.handle(moved(50, 50), &mut c, T0);
    assert_eq!(
        desired_cursor(router.pointer(), &router, &c),
        CursorHint::Shape(CursorKind::Arrow)
    );
}

/// The outward half of the grab band draws nothing, so the *pointer* is what
/// makes it discoverable — and a press there begins the resize rather than
/// falling through to the desktop.
#[test]
fn the_overhang_announces_itself_and_a_press_there_resizes() {
    let (mut c, id) = decorated_compositor();
    let bounds = c.window(id).unwrap().bounds();
    let mid_y = i32::midpoint(bounds.top(), bounds.bottom());
    let mut router = InputRouter::new();

    router.handle(moved(bounds.left() - 1, mid_y), &mut c, T0);
    assert_eq!(
        desired_cursor(router.pointer(), &router, &c),
        CursorHint::Shape(CursorKind::ResizeHorizontal),
        "the band beside the edge shows the axis it moves along"
    );
    assert_eq!(
        router.handle(press_primary(), &mut c, T0),
        InputResponse::FurniturePressed { window: id },
        "and the press is the frame's, not the desktop's"
    );
    assert_eq!(router.resizing_edge(), Some(ResizeEdge::Left));

    // And it *drags*: the gesture is armed against the frame's grab region,
    // so the outward half moves the edge exactly as the inward half does.
    // Arming it against the window rectangle instead left every press out
    // here holding a grab that no motion could advance — a resize cursor
    // over an edge that could not be dragged.
    let response = router.handle(moved(bounds.left() - 21, mid_y), &mut c, T0);
    assert!(matches!(response, InputResponse::Resized { window } if window == id));
    let widened = c.window(id).unwrap().bounds();
    assert_eq!(widened.left(), bounds.left() - 20);
    assert_eq!(widened.width, bounds.width + 20);
    assert_eq!(
        router.handle(release_primary(), &mut c, T0),
        InputResponse::ResizeEnded { window: id }
    );

    // Clear of the band the desktop has it back.
    let mut router = InputRouter::new();
    router.handle(moved(widened.left() - 64, mid_y), &mut c, T0);
    assert_eq!(
        desired_cursor(router.pointer(), &router, &c),
        CursorHint::Shape(CursorKind::Arrow)
    );
    assert_eq!(
        router.handle(press_primary(), &mut c, T0),
        InputResponse::DesktopPressed
    );
}

/// Every band's outward half drags, and an Escape from out there restores the
/// pre-drag rectangle.
///
/// The band the pointer announces is half outside the window, so a gesture
/// armed against the window rectangle refuses precisely the half a user aims
/// at when the resize cursor appears over the backdrop: the grab latches, the
/// cursor keeps its double arrow, and no motion moves an edge. Escape was dead
/// out there too — the cancel is the grabber's, and it had never begun.
#[test]
fn each_band_s_outward_half_drags_and_cancels() {
    for (edge, delta, grew) in [
        (ResizeEdge::Left, (-24, 0), (24, 0)),
        (ResizeEdge::Right, (24, 0), (24, 0)),
        (ResizeEdge::Top, (0, -18), (0, 18)),
        (ResizeEdge::Bottom, (0, 18), (0, 18)),
        (ResizeEdge::TopLeft, (-24, -18), (24, 18)),
        (ResizeEdge::TopRight, (24, -18), (24, 18)),
        (ResizeEdge::BottomLeft, (-24, 18), (24, 18)),
        (ResizeEdge::BottomRight, (24, 18), (24, 18)),
    ] {
        let (mut c, id) = decorated_compositor();
        let before = c.window(id).unwrap().bounds();
        let at = outward_aim(edge, before);
        assert!(
            !before.contains(at),
            "{edge:?}: the aim is the band's outward half, outside the window"
        );

        let mut router = InputRouter::new();
        router.handle(moved(at.x, at.y), &mut c, T0);
        router.handle(press_primary(), &mut c, T0);
        assert_eq!(router.resizing_edge(), Some(edge));

        let response = router.handle(moved(at.x + delta.0, at.y + delta.1), &mut c, T0);
        assert!(
            matches!(response, InputResponse::Resized { window } if window == id),
            "{edge:?}: a drag from the outward half resizes"
        );
        let dragged = c.window(id).unwrap().bounds();
        assert_eq!(
            (dragged.width, dragged.height),
            (before.width + grew.0, before.height + grew.1),
            "{edge:?}: by the pointer delta"
        );

        // Escape reaches a gesture that really began, and restores exactly.
        assert_eq!(
            router.handle(key_pressed(Key::Named(NamedKey::Escape)), &mut c, T0),
            InputResponse::ResizeEnded { window: id },
            "{edge:?}: Escape cancels"
        );
        assert_eq!(c.window(id).unwrap().bounds(), before);
        assert!(router.resizing_edge().is_none());
    }
}

/// A point one pixel beyond `outer` in the direction of `edge`: inside that
/// band's outward half, outside the window. The side bands are aimed at the
/// window's vertical mid-point, clear of both the title bar above and the
/// corner bands below.
fn outward_aim(edge: ResizeEdge, outer: Rect) -> Point {
    let mid_x = i32::midpoint(outer.left(), outer.right());
    let mid_y = i32::midpoint(outer.top(), outer.bottom());
    let (left, right, top, bottom) = (
        outer.left() - 1,
        outer.right(),
        outer.top() - 1,
        outer.bottom(),
    );
    match edge {
        ResizeEdge::Left => Point::new(left, mid_y),
        ResizeEdge::Right => Point::new(right, mid_y),
        ResizeEdge::Top => Point::new(mid_x, top),
        ResizeEdge::Bottom => Point::new(mid_x, bottom),
        ResizeEdge::TopLeft => Point::new(left, top),
        ResizeEdge::TopRight => Point::new(right, top),
        ResizeEdge::BottomLeft => Point::new(left, bottom),
        ResizeEdge::BottomRight => Point::new(right, bottom),
    }
}

#[test]
fn move_grab_outranks_the_window_hint() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let win = c.add_window(Point::new(10, 10), opaque(20, 20, RED));
    let mut router = InputRouter::new();
    assert!(c.set_window_cursor(win, CursorHint::Shape(CursorKind::Text)));

    router.handle(moved(15, 15), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    assert!(router.begin_move(&c));

    // While dragging, the move cursor wins over the window's text hint.
    assert!(router.is_moving());
    assert_eq!(
        desired_cursor(router.pointer(), &router, &c),
        CursorHint::Shape(CursorKind::Move)
    );

    router.handle(release_primary(), &mut c, T0);
    assert_eq!(
        desired_cursor(router.pointer(), &router, &c),
        CursorHint::Shape(CursorKind::Text)
    );
}

#[test]
fn a_window_s_hint_shows_over_its_content_and_never_over_its_frame() {
    let (mut c, id) = decorated_compositor();
    assert!(c.set_window_cursor(id, CursorHint::Shape(CursorKind::Text)));
    let client = c.window_client_rect(id).expect("decorated");
    let router = InputRouter::new();
    assert_eq!(
        desired_cursor(centre(client), &router, &c),
        CursorHint::Shape(CursorKind::Text)
    );
    let bounds = c.window(id).expect("the window").bounds();
    let title = Point::new(centre(client).x, i32::midpoint(bounds.top(), client.top()));
    assert_eq!(c.frame_hit(id, title), Some(FurniturePart::TitleBar));
    assert_eq!(
        desired_cursor(title, &router, &c),
        CursorHint::Shape(CursorKind::Arrow),
        "the title bar keeps the arrow"
    );
}

#[test]
fn the_pointer_takes_the_double_arrow_of_the_resize_edge_it_is_over() {
    let (mut c, id) = decorated_compositor();
    assert!(c.set_window_cursor(id, CursorHint::Shape(CursorKind::Text)));
    let client = c.window_client_rect(id).expect("decorated");
    let bounds = c.window(id).expect("the window").bounds();
    let mut router = InputRouter::new();
    let middle = centre(client);

    // Each edge names the axis it moves the window along; the corners take
    // the diagonal they move along, so opposite corners share one.
    for (point, expected) in [
        (
            Point::new(middle.x, bounds.top() - 1),
            CursorKind::ResizeVertical,
        ),
        (
            Point::new(bounds.left() - 1, bounds.top() - 1),
            CursorKind::ResizeDiagonalFalling,
        ),
        (
            Point::new(bounds.right(), bounds.top() - 1),
            CursorKind::ResizeDiagonalRising,
        ),
        (
            Point::new(client.left(), middle.y),
            CursorKind::ResizeHorizontal,
        ),
        (
            Point::new(client.right() - 1, middle.y),
            CursorKind::ResizeHorizontal,
        ),
        (
            Point::new(middle.x, client.bottom() - 1),
            CursorKind::ResizeVertical,
        ),
        (
            Point::new(client.left(), client.bottom() - 1),
            CursorKind::ResizeDiagonalRising,
        ),
        (
            Point::new(client.right() - 1, client.bottom() - 1),
            CursorKind::ResizeDiagonalFalling,
        ),
        // Clear of every edge the window's own hint is back in charge.
        (middle, CursorKind::Text),
    ] {
        router.handle(moved(point.x, point.y), &mut c, T0);
        assert_eq!(
            desired_cursor(router.pointer(), &router, &c),
            CursorHint::Shape(expected),
            "at {point:?}, classified {:?}",
            c.frame_hit(id, point)
        );
    }
}

#[test]
fn an_undecorated_window_has_no_resize_edges_to_point_at() {
    // The edges belong to the frame, so a window without one keeps its hint
    // right up to its own border rather than inventing a grabbable rim.
    let mut c = new_compositor(mode(120, 120), BLUE).expect("compositor");
    let win = c.add_window(Point::new(10, 10), opaque(40, 40, RED));
    assert!(c.set_window_cursor(win, CursorHint::Shape(CursorKind::Text)));
    let bounds = c.window(win).unwrap().bounds();
    let mut router = InputRouter::new();

    router.handle(moved(bounds.right() - 1, bounds.bottom() - 1), &mut c, T0);
    assert_eq!(
        desired_cursor(router.pointer(), &router, &c),
        CursorHint::Shape(CursorKind::Text)
    );
}

#[test]
fn a_resize_grab_keeps_its_edge_s_arrow_wherever_the_pointer_goes() {
    let (mut c, id) = decorated_compositor();
    assert!(c.set_window_cursor(id, CursorHint::Shape(CursorKind::Text)));
    let mut router = InputRouter::new();
    let bounds = c.window(id).unwrap().bounds();
    let corner = Point::new(bounds.right() - 1, bounds.bottom() - 1);

    router.handle(moved(corner.x, corner.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    assert_eq!(
        router.resizing_edge(),
        Some(ResizeEdge::BottomRight),
        "the corner press grabs the bottom-right"
    );
    assert_eq!(
        desired_cursor(router.pointer(), &router, &c),
        CursorHint::Shape(CursorKind::ResizeDiagonalFalling)
    );

    // Mid-drag the pointer is deep inside the window it is stretching, but the
    // gesture — not what lies under the pointer — owns the shape.
    router.handle(moved(bounds.left() + 5, bounds.top() + 5), &mut c, T0);
    assert_eq!(
        desired_cursor(router.pointer(), &router, &c),
        CursorHint::Shape(CursorKind::ResizeDiagonalFalling)
    );

    router.handle(release_primary(), &mut c, T0);
    assert!(router.resizing_edge().is_none());
    let at = router.pointer();
    assert!(
        !matches!(c.frame_hit(id, at), Some(FurniturePart::Client) | None),
        "released over the shrunken window's frame"
    );
    assert_eq!(
        desired_cursor(at, &router, &c),
        CursorHint::Shape(CursorKind::Arrow),
        "the gesture gave the shape back, and the frame keeps the arrow"
    );
}

#[test]
fn controller_installs_and_switches_the_cursor_shape() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let win = c.add_window(Point::new(10, 10), opaque(30, 30, RED));
    assert!(c.set_window_cursor(win, CursorHint::Shape(CursorKind::Text)));
    let mut router = InputRouter::new();
    let mut ctrl = CursorController::new(test_cursor_cache());

    // First refresh over the desktop installs the arrow.
    router.handle(moved(70, 70), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    assert_eq!(ctrl.kind(), CursorKind::Arrow);
    assert!(c.cursor_bounds().is_some());

    // A repeat refresh with the same kind does no work.
    assert!(!ctrl.refresh(router.pointer(), &router, &mut c));

    // Moving over the text window switches the shape.
    router.handle(moved(20, 20), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    assert_eq!(ctrl.kind(), CursorKind::Text);
}

/// A hidden cursor is still installed: a refresh changes its shape for when
/// it is shown, and never re-installs one the screen should not show.
#[test]
fn controller_keeps_a_hidden_cursor_hidden_and_current() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let win = c.add_window(Point::new(10, 10), opaque(30, 30, RED));
    assert!(c.set_window_cursor(win, CursorHint::Shape(CursorKind::Text)));
    let mut router = InputRouter::new();
    let mut ctrl = CursorController::new(test_cursor_cache());
    router.handle(moved(70, 70), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    c.composite();

    assert!(c.set_cursor_hidden(true));
    assert!(
        !ctrl.refresh(router.pointer(), &router, &mut c),
        "nothing it depends on changed"
    );
    assert_eq!(c.cursor_bounds(), None);

    router.handle(moved(20, 20), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    assert_eq!(ctrl.kind(), CursorKind::Text);
    assert_eq!(c.cursor_bounds(), None, "the new shape waits, hidden");
    assert!(c.set_cursor_hidden(false));
    assert!(c.cursor_bounds().is_some());
}

#[test]
fn controller_reuses_a_cached_kind_when_it_recurs() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let win = c.add_window(Point::new(10, 10), opaque(30, 30, RED));
    assert!(c.set_window_cursor(win, CursorHint::Shape(CursorKind::Text)));
    let mut router = InputRouter::new();
    let mut ctrl = CursorController::new(test_cursor_cache());

    // Arrow over the background, then Text over the window.
    router.handle(moved(70, 70), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    let arrow_bounds = c.cursor_bounds().expect("arrow shown");
    router.handle(moved(20, 20), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));

    // Returning to the background re-shows the cached arrow unchanged: same
    // kind and same footprint as the first time it was rasterised.
    router.handle(moved(70, 70), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    assert_eq!(ctrl.kind(), CursorKind::Arrow);
    assert_eq!(
        c.cursor_bounds().map(|b| (b.width, b.height)),
        Some((arrow_bounds.width, arrow_bounds.height))
    );
}

#[test]
fn refresh_without_a_cursor_after_a_scale_change_draws_nothing() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let router = InputRouter::new();
    let mut ctrl = CursorController::new(test_cursor_cache());

    // No cursor shown yet and the policy has not run: raising the output
    // scale damages the screen but there is nothing to install, and a
    // refresh over the desktop installs the arrow at the new density.
    let bigger = Scale::from_percent(200).expect("valid scale");
    assert!(c.set_scale(bigger));
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    assert!(c.cursor_bounds().is_some());
}

#[test]
fn controller_re_renders_on_scale_change() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let mut router = InputRouter::new();
    let mut ctrl = CursorController::new(test_cursor_cache());

    // Show a cursor at 1:1, then raise the output scale: a refresh sees the
    // new density and re-rasterises, so the footprint enlarges even though
    // the chosen kind is unchanged.
    router.handle(moved(10, 10), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    let small = c.cursor_bounds().expect("cursor shown");
    let bigger = Scale::from_percent(200).expect("valid scale");
    assert!(c.set_scale(bigger));
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    let large = c.cursor_bounds().expect("cursor shown");
    assert!(large.width > small.width);
    assert!(large.height > small.height);
}

#[test]
fn controller_re_renders_on_registry_swap() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let mut router = InputRouter::new();
    let mut ctrl = CursorController::new(test_cursor_cache());

    router.handle(moved(10, 10), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));

    // A registry that selects an alternative set re-renders the cursor.
    let mut registry = CursorRegistry::with_builtin();
    let custom = CursorSetId::new("Alternative").expect("a legal set name");
    registry
        .register(custom, CursorTheme::builtin())
        .expect("register");
    registry.set_active(custom).expect("activate");
    assert!(ctrl.set_registry(registry, router.pointer(), &mut c));
    assert_eq!(ctrl.registry().active_id(), custom);
    assert!(c.cursor_bounds().is_some());
}

#[test]
fn output_scale_starts_at_one_and_is_settable() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    assert_eq!(c.scale(), Scale::ONE);

    let bigger = Scale::from_percent(200).expect("valid scale");
    assert!(c.set_scale(bigger), "a new scale changes the output");
    assert_eq!(c.scale(), bigger);

    // Setting the scale already in effect is a no-op the embedder can skip.
    assert!(!c.set_scale(bigger));
}

#[test]
fn setting_the_output_scale_marks_the_whole_screen_dirty() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    c.composite();
    assert!(!c.has_damage(), "a fresh composite clears the damage");

    let bigger = Scale::from_percent(150).expect("valid scale");
    assert!(c.set_scale(bigger));
    assert!(
        c.has_damage(),
        "a scale change re-rasterises every window next composite"
    );
}

#[test]
fn window_scale_reports_the_output_scale_for_a_known_window() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let win = c.add_window(Point::new(10, 10), opaque(20, 20, RED));
    assert_eq!(c.window_scale(win), Some(Scale::ONE));

    let bigger = Scale::from_percent(200).expect("valid scale");
    c.set_scale(bigger);
    assert_eq!(
        c.window_scale(win),
        Some(bigger),
        "an app reads its window's output density here"
    );

    assert_eq!(c.window_scale(WindowId(9_999)), None, "unknown id is None");
}

// ---- backdrop blur ---------------------------------------------------

/// A fully transparent surface: a window made of it draws nothing of its
/// own, so the composited pixels under it *are* its backdrop and a test can
/// read the blur's own output rather than a blend of it.
fn clear(w: u32, h: u32) -> Surface {
    Surface::filled(w, h, Pixel::TRANSPARENT).expect("surface allocates")
}

/// A 12×6 screen holding a hard red/blue vertical edge at column 6 (an
/// opaque window over the left half of a blue background) with a
/// transparent `radius`-blurred window over the whole of it, composited
/// from scratch.
fn frosted_edge(radius: u16) -> Compositor {
    let mut c = new_compositor(mode(12, 6), BLUE).expect("compositor");
    c.add_window(Point::ORIGIN, opaque(6, 6, RED));
    let glass = c.add_window(Point::ORIGIN, clear(12, 6));
    assert!(c.set_backdrop_blur(glass, radius));
    c.composite();
    c
}

#[test]
fn a_blurred_window_spreads_the_backdrop_behind_it() {
    let plain = frosted_edge(0);
    assert_eq!(frame_pixel(&plain, 5, 3), [255, 0, 0, 255], "hard edge");
    assert_eq!(frame_pixel(&plain, 6, 3), [0, 0, 255, 255], "hard edge");

    let frosted = frosted_edge(2);
    for x in [5, 6] {
        let [r, _, b, a] = frame_pixel(&frosted, x, 3);
        assert!(
            r > 0 && r < 255 && b > 0 && b < 255,
            "column {x} mixes both sides of the edge, got {r},{b}"
        );
        assert_eq!(a, 255, "the screen stays opaque");
    }
    assert_eq!(
        frame_pixel(&frosted, 0, 3),
        [255, 0, 0, 255],
        "a clamped edge keeps the far side of the window pure"
    );
    assert_eq!(frame_pixel(&frosted, 11, 3), [0, 0, 255, 255]);
}

#[test]
fn an_unretained_frost_whose_blur_scales_to_nothing_shows_its_backdrop() {
    // A blur of one logical pixel is none at half scale: the frost is then the
    // backdrop itself, and the composite leaves the window's interior to it.
    let half = Scale::from_percent(50).expect("valid scale");
    let mut plain = new_compositor(mode(12, 8), BLUE).expect("compositor");
    let mut frosted = new_compositor(mode(12, 8), BLUE).expect("compositor");
    let mut beneath = [WindowId(0); 2];
    for (c, under) in [&mut plain, &mut frosted].into_iter().zip(&mut beneath) {
        assert!(c.set_scale(half));
        *under = c.add_window(Point::ORIGIN, opaque(6, 8, RED));
    }
    plain.add_window(Point::new(2, 2), clear(8, 4));
    let glass = frosted.add_window(Point::new(2, 2), clear(8, 4));
    assert!(frosted.set_backdrop_blur(glass, 1));
    frosted.set_frost_reuse(false);
    for step in 0..3 {
        for (c, under) in [&mut plain, &mut frosted].into_iter().zip(beneath) {
            assert!(c.move_window(under, Point::new(step * 3, 0)));
            c.composite();
        }
        assert_eq!(
            frosted.frame(),
            plain.frame(),
            "step {step}: the glass shows its backdrop, not what was composed before"
        );
    }
}

#[test]
fn a_zero_radius_blur_is_a_no_op() {
    let mut unset = new_compositor(mode(12, 6), BLUE).expect("compositor");
    unset.add_window(Point::ORIGIN, opaque(6, 6, RED));
    unset.add_window(Point::ORIGIN, clear(12, 6));
    unset.composite();

    assert_eq!(
        frosted_edge(0).frame(),
        unset.frame(),
        "radius 0 composites exactly as a window that never asked to frost"
    );
}

#[test]
fn the_blur_is_confined_to_the_window_rectangle() {
    let mut plain = new_compositor(mode(12, 6), BLUE).expect("compositor");
    plain.add_window(Point::ORIGIN, opaque(6, 6, RED));
    plain.add_window(Point::new(4, 1), clear(4, 4));
    plain.composite();

    let mut frosted = new_compositor(mode(12, 6), BLUE).expect("compositor");
    frosted.add_window(Point::ORIGIN, opaque(6, 6, RED));
    let glass = frosted.add_window(Point::new(4, 1), clear(4, 4));
    assert!(frosted.set_backdrop_blur(glass, 2));
    frosted.composite();

    for y in 0..6 {
        for x in 0..12 {
            let inside = (4..8).contains(&x) && (1..5).contains(&y);
            let plain_pixel = frame_pixel(&plain, x, y);
            let frosted_pixel = frame_pixel(&frosted, x, y);
            if !inside {
                assert_eq!(
                    frosted_pixel, plain_pixel,
                    "({x},{y}) is outside the window and must be untouched"
                );
            }
        }
    }
    let [r, _, b, _] = frame_pixel(&frosted, 5, 2);
    assert!(r > 0 && b > 0, "inside the window the edge is spread");
}

/// Fill a window's whole content with `color` and report all of it as changed:
/// the largest damage an application can present.
fn repaint_all(color: Color) -> impl FnOnce(&mut Surface) -> (bool, Rect) {
    move |content| {
        content.fill(color);
        let damage = Rect::new(0, 0, content.width(), content.height());
        (true, damage)
    }
}

/// Paint one green pixel into a window's content and report exactly that
/// pixel as changed: the smallest damage an application can present.
fn paint_dot(content: &mut Surface) -> (bool, Rect) {
    content.set(1, 4, GREEN.premultiply());
    (true, Rect::new(1, 4, 1, 1))
}

/// A 16×8 screen with a three-column opaque block at `x` behind a
/// transparent window covering columns 4..12 blurred by `radius`, composited
/// from scratch. The block is narrower than the frost's reach, so where it sits
/// changes the frosted pixels around it.
///
/// `dot` paints [`paint_dot`] into the block *before* that first
/// whole-screen composite, so a caller can compare an incremental repaint
/// against a from-scratch one of the very same scene.
fn frosted_block(x: i32, dot: bool, radius: u16) -> (Compositor, WindowId) {
    let mut c = new_compositor(mode(16, 8), BLUE).expect("compositor");
    let block = add_client_window(&mut c, Point::new(x, 0), &opaque(3, 8, RED));
    let glass = c.add_window(Point::new(4, 0), clear(8, 8));
    assert!(c.set_backdrop_blur(glass, radius));
    if dot {
        assert_eq!(present_content(&mut c, block, paint_dot), Some(true));
    }
    c.composite();
    (c, block)
}

#[test]
fn a_change_behind_a_blurred_window_repaints_all_of_it() {
    let (mut moved, block) = frosted_block(2, false, 3);
    // The move damages only the block's old and new rectangles — a strip
    // narrower than the frosted window — so the frame can only match a
    // from-scratch composite if the whole window was refrosted.
    assert!(moved.move_window(block, Point::new(6, 0)));
    assert!(!composite_checked(&mut moved).is_empty());

    let (fresh, _) = frosted_block(6, false, 3);
    assert_eq!(
        moved.frame(),
        fresh.frame(),
        "a partial repaint of a blurred window matches a whole-screen one"
    );
}

#[test]
fn a_change_beneath_a_frosted_window_repaints_only_its_reach() {
    let (mut c, block) = frosted_block(6, false, 1);
    // A single presented pixel behind the frosting changes the frost only
    // within its reach of it — two pixels at radius one — so that much of the
    // window is recomposited, and the result matches a from-scratch composite.
    assert_eq!(present_content(&mut c, block, paint_dot), Some(true));
    let repainted = composite_checked(&mut c);
    assert_eq!(repainted.rects(), &[Rect::new(5, 2, 5, 5)]);

    let (fresh, _) = frosted_block(6, true, 1);
    assert_eq!(
        c.frame(),
        fresh.frame(),
        "one damaged pixel refrosts its reach exactly as a full composite"
    );
}

#[test]
fn damage_beside_a_frosted_window_is_not_swallowed_by_it() {
    let (mut c, block) = frosted_block(6, false, 1);
    // The block sits under the frosted window, so its repaint recomposes the
    // frost within the frost's reach of it; the taskbar-like strip in the far
    // corner is unrelated.
    let strip = c.add_window(Point::new(14, 6), opaque(2, 2, GREEN));
    assert!(!composite_checked(&mut c).is_empty());
    assert_eq!(present_content(&mut c, block, paint_dot), Some(true));
    assert!(c.move_window(strip, Point::new(14, 4)));

    let repainted = composite_checked(&mut c);
    for column in 11..14 {
        for y in 0..8 {
            assert!(
                !repainted.contains(Point::new(column, y)),
                "({column}, {y}) lies between the two changes"
            );
        }
    }
    let touched: u32 = repainted
        .rects()
        .iter()
        .map(|r| r.width * r.height)
        .sum::<u32>();
    assert_eq!(
        touched,
        5 * 5 + 2 * 2 + 2 * 2,
        "only the change's reach in the frost and the strip's two positions were recomposed"
    );
}

#[test]
fn a_change_beneath_overlapping_frosts_recomposes_its_reach_in_each() {
    // Neither frost reads the other — each blurs the windows beneath it as
    // though none were frosted — so a change beneath both recomposes the
    // frost's reach of it in each and no more, and the overlap cannot seam.
    let mut both = BothWays::new(mode(20, 10));
    let block = both.both(|c| add_client_window(c, Point::new(5, 0), &opaque(4, 10, RED)));
    let left = both.both(|c| c.add_window(Point::ORIGIN, clear(8, 10)));
    let right = both.both(|c| c.add_window(Point::new(6, 0), clear(8, 10)));
    both.both(|c| c.set_backdrop_blur(left, 1));
    both.both(|c| c.set_backdrop_blur(right, 1));
    both.settle("two overlapping frosts");

    both.both(|c| present_content(c, block, paint_dot));
    let repainted = both.reusing.composite();
    assert_eq!(repainted.rects(), &[Rect::new(4, 2, 5, 5)]);
    let (blurring, unretained) = (both.blurring.composite(), both.unretained.composite());
    assert_eq!(repainted, blurring);
    assert_eq!(repainted, unretained);
    both.settle("the change composed");
}

#[test]
fn the_blur_radius_is_a_logical_length() {
    let mut coarse = new_compositor(mode(12, 6), BLUE).expect("compositor");
    coarse.add_window(Point::ORIGIN, opaque(6, 6, RED));
    let glass = coarse.add_window(Point::ORIGIN, clear(12, 6));
    assert!(coarse.set_backdrop_blur(glass, 1));
    assert!(coarse.set_scale(Scale::from_percent(300).expect("scale")));
    coarse.composite();

    // At 100% a one-pixel radius cannot reach column 8; tripled by the
    // output's density it does.
    let [r, _, _, _] = frame_pixel(&coarse, 8, 3);
    assert!(r > 0, "the physical radius follows the output scale");
    assert_eq!(
        frame_pixel(&frosted_edge(1), 8, 3),
        [0, 0, 255, 255],
        "at 100% the same logical radius stays clear of column 8"
    );
}

#[test]
fn a_rounded_frosted_window_leaves_its_corners_alone() {
    let mut plain = new_compositor(mode(20, 20), BLUE).expect("compositor");
    plain.add_window(Point::ORIGIN, opaque(10, 20, RED));
    plain.add_window(Point::ORIGIN, clear(20, 20));
    plain.composite();

    let mut frosted = new_compositor(mode(20, 20), BLUE).expect("compositor");
    frosted.add_window(Point::ORIGIN, opaque(10, 20, RED));
    let glass = frosted.add_window(Point::ORIGIN, clear(20, 20));
    assert!(frosted.set_corners(glass, Corners::Rounded { radius: 8 }));
    assert!(frosted.set_backdrop_blur(glass, 3));
    frosted.composite();

    assert_eq!(
        frame_pixel(&frosted, 0, 0),
        frame_pixel(&plain, 0, 0),
        "the corner the window does not cover keeps its unfrosted pixel"
    );
    let [r, _, b, _] = frame_pixel(&frosted, 10, 10);
    assert!(r > 0 && b > 0, "the covered centre is frosted");
}

#[test]
fn a_frost_interior_and_its_corners_partition_the_window() {
    // A frost is laid from its field piece by piece, so pieces that overlap
    // copy the window's middle twice a frame.
    for (w, h) in [(240, 150), (41, 17), (17, 41), (2, 2), (1, 1), (300, 9)] {
        for radius in [0, 1, 7, 16, 400] {
            let mut window = crate::Window::new(WindowId(1), Point::new(-5, 3), opaque(w, h, RED));
            window.set_corners(Corners::Rounded { radius });
            let (bounds, shape) = (window.bounds(), window.shape());
            let interior = crate::frost::interior(bounds, shape);
            let pieces: alloc::vec::Vec<Rect> = interior
                .into_iter()
                .chain(crate::frost::corners(bounds, shape))
                .filter(|piece| !piece.is_empty())
                .collect();
            for (at, piece) in pieces.iter().enumerate() {
                assert_eq!(piece.intersection(&bounds), *piece, "{w}x{h} r{radius}");
                for other in &pieces[at + 1..] {
                    assert!(
                        piece.intersection(other).is_empty(),
                        "{w}x{h} r{radius}: {piece:?} overlaps {other:?}"
                    );
                }
            }
            let area: u64 = pieces
                .iter()
                .map(|piece| u64::from(piece.width) * u64::from(piece.height))
                .sum();
            assert_eq!(area, u64::from(w) * u64::from(h), "{w}x{h} r{radius}");
            let Some(shape) = shape else {
                continue;
            };
            let local = |at: i32, from: i32| u32::try_from(at - from).expect("inside");
            for piece in interior {
                for y in piece.top()..piece.bottom() {
                    for x in piece.left()..piece.right() {
                        let (lx, ly) = (local(x, bounds.left()), local(y, bounds.top()));
                        let covered = shape.coverage(lx, ly);
                        assert_eq!(covered, 255, "{w}x{h} r{radius} ({lx}, {ly})");
                    }
                }
            }
        }
    }
}

#[test]
fn only_a_known_window_can_be_given_a_blur() {
    let mut c = new_compositor(mode(4, 4), BLUE).expect("compositor");
    let id = c.add_window(Point::ORIGIN, opaque(2, 2, RED));
    assert_eq!(c.window(id).expect("live").blur_radius(), 0);
    assert!(c.set_backdrop_blur(id, 4));
    assert_eq!(c.window(id).expect("live").blur_radius(), 4);
    assert!(c.remove(id));
    assert!(
        !c.set_backdrop_blur(id, 4),
        "an unknown window fails closed"
    );
}

// ---- root-viewport scrollbars ----------------------------------------

use tairix_abi::window_ipc::{ScrollAxis, ScrollBarPlace, ScrollBars, ScrollRequest, ScrollSpan};
use tairix_geometry::to_i32;

use crate::Window;

/// [`frame_pixel`] at a screen point given as signed coordinates.
fn pixel_at(c: &Compositor, x: i32, y: i32) -> [u8; 4] {
    frame_pixel(c, x.cast_unsigned(), y.cast_unsigned())
}

fn scrolled(dx: i32, dy: i32) -> InputEvent {
    InputEvent::PointerScrolled { dx, dy }
}

/// 1000 pixels of content shown from `offset`, 10 a line.
const fn tall(offset: u64) -> ScrollSpan {
    ScrollSpan {
        content: 1000,
        offset,
        line: 10,
    }
}

/// A decorated 100 × 100 red window with an up-and-down bar `place`d.
fn with_vertical_bar(c: &mut Compositor, place: ScrollBarPlace) -> WindowId {
    let id = c.add_window(Point::new(10, 10), opaque(100, 100, RED));
    assert!(c.set_window_frame(id, WindowFrame::new(decorated())));
    let bars = ScrollBars {
        place,
        vertical: Some(tall(0)),
        horizontal: None,
        repeats: true,
    };
    assert!(c.declare_scroll_bars(id, &bars).is_some());
    id
}

/// The bars' breadth at `c`'s scale.
fn breadth(c: &Compositor) -> u32 {
    tairix_controls::ScrollBar::breadth(c.scale(), c.theme())
}

/// A point on the up-and-down bar's end control below, clear of the frame's
/// resize zone, which by design takes the bar's outermost pixels.
fn below_control(bar: Rect) -> Point {
    Point::new(bar.left() + 4, bar.bottom() - to_i32(bar.width) + 4)
}

/// The up-and-down bar's rectangle on `c`'s screen.
fn vertical_bar(c: &Compositor, id: WindowId) -> Rect {
    let client = c.window_client_rect(id).expect("decorated");
    c.window(id)
        .and_then(Window::viewport)
        .and_then(|viewport| viewport.layout(client).vertical)
        .expect("an up-and-down bar")
}

#[test]
fn bars_beside_the_client_widen_the_frame_and_cover_none_of_its_pixels() {
    let mut c = new_compositor(mode(300, 300), BLUE).expect("compositor");
    let plain = c.add_window(Point::new(10, 10), opaque(100, 100, RED));
    assert!(c.set_window_frame(plain, WindowFrame::new(decorated())));
    let without = c.window(plain).expect("live").bounds();
    assert!(c.remove(plain));
    let id = with_vertical_bar(&mut c, ScrollBarPlace::Beside);
    let bounds = c.window(id).expect("live").bounds();
    let client = c.window_client_rect(id).expect("decorated");
    assert_eq!(
        (client.width, client.height),
        (100, 100),
        "the client keeps its size"
    );
    assert_eq!(
        bounds.width,
        without.width + breadth(&c),
        "the frame holds the bar"
    );
    let bar = vertical_bar(&c, id);
    assert_eq!(bar.left(), client.right(), "beside the client");
    c.composite();
    let right = client.right() - 1;
    assert_eq!(
        pixel_at(&c, right, client.top() + 50),
        [255, 0, 0, 255],
        "the client's last column is its own"
    );
    let track = c.theme().palette().scroll_track;
    assert_eq!(
        pixel_at(&c, bar.left() + 4, client.top() + 50),
        [track.r, track.g, track.b, 255],
        "and the bar's channel is drawn beside it"
    );
}

/// A new scale makes the bars as broad as a bar is at it, and the frame
/// holds them at that breadth.
#[test]
fn bars_beside_the_client_take_the_breadth_of_a_new_scale() {
    let mut c = new_compositor(mode(600, 600), BLUE).expect("compositor");
    let id = with_vertical_bar(&mut c, ScrollBarPlace::Beside);
    assert!(c.set_scale(Scale::from_percent(200).expect("a scale")));
    let client = c.window_client_rect(id).expect("decorated");
    let bar = vertical_bar(&c, id);
    assert_eq!(
        bar.width,
        breadth(&c),
        "the bar is as broad as the scale says"
    );
    let bounds = c.window(id).expect("live").bounds();
    assert!(
        bounds.right() >= bar.right() && bar.left() == client.right(),
        "and the frame holds it beside the client"
    );
}

/// A scroll restates the bars' offsets alone, which repaints the bars and
/// neither the window nor its furniture.
#[test]
fn an_offset_restated_repaints_the_bars_alone() {
    let mut c = new_compositor(mode(300, 300), BLUE).expect("compositor");
    let id = with_vertical_bar(&mut c, ScrollBarPlace::Beside);
    let _ = c.composite();
    let scrolled = ScrollBars {
        place: ScrollBarPlace::Beside,
        vertical: Some(tall(400)),
        horizontal: None,
        repeats: true,
    };
    assert_eq!(
        c.declare_scroll_bars(id, &scrolled),
        Some(crate::Reframed::Framed)
    );
    let bar = vertical_bar(&c, id);
    let repainted = c.composite().bounds();
    assert!(!repainted.is_empty(), "the thumb moved");
    assert_eq!(
        repainted.union(&bar),
        bar,
        "{repainted:?} is no more than the bar {bar:?}"
    );
}

#[test]
fn bars_over_the_client_cover_its_trailing_edge() {
    let mut c = new_compositor(mode(300, 300), BLUE).expect("compositor");
    let id = with_vertical_bar(&mut c, ScrollBarPlace::Over);
    let client = c.window_client_rect(id).expect("decorated");
    let bar = vertical_bar(&c, id);
    assert_eq!(
        bar.right(),
        client.right(),
        "over the client's trailing edge"
    );
    c.composite();
    assert_eq!(
        pixel_at(&c, client.left() + 5, client.top() + 50),
        [255, 0, 0, 255]
    );
    assert_ne!(
        pixel_at(&c, client.right() - 1, client.top() + 50),
        [255, 0, 0, 255],
        "the bar is drawn over the client's pixels"
    );
}

#[test]
fn a_wheel_over_a_window_with_bars_asks_its_owner_and_scrolls_nothing() {
    let mut c = new_compositor(mode(300, 300), BLUE).expect("compositor");
    let id = with_vertical_bar(&mut c, ScrollBarPlace::Beside);
    let mut router = InputRouter::new();
    let step = u64::from(c.scale().scale_length(tairix_controls::WHEEL_STEP));
    let client = c.window_client_rect(id).expect("decorated");
    router.handle(moved(client.left() + 10, client.top() + 10), &mut c, T0);
    assert_eq!(
        router.handle(scrolled(0, 3 * SCROLL_UNITS_PER_DETENT), &mut c, T0),
        InputResponse::ScrollRequested {
            window: id,
            vertical: Some(ScrollRequest::To(3 * step)),
            horizontal: None,
        }
    );
    // Back at the start, a turn up has nothing to ask.
    let bars = ScrollBars {
        place: ScrollBarPlace::Beside,
        vertical: Some(tall(0)),
        horizontal: None,
        repeats: true,
    };
    assert!(c.declare_scroll_bars(id, &bars).is_some());
    assert_eq!(
        router.handle(scrolled(0, -SCROLL_UNITS_PER_DETENT), &mut c, T0),
        InputResponse::Ignored
    );
}

/// Bars an owner moves beside the client while a press holds them stay
/// where they stood until the press ends, and the frame then makes room for
/// them: a restored window grows, and a maximized one keeps its place with
/// its client narrowed and owed to its owner.
#[test]
fn bars_restated_beside_under_a_press_widen_the_frame_when_it_ends() {
    use tairix_controls::WindowSizeState;
    for state in [WindowSizeState::Restored, WindowSizeState::Maximized] {
        let mut c = new_compositor(mode(400, 300), BLUE).expect("compositor");
        let id = with_vertical_bar(&mut c, ScrollBarPlace::Over);
        if state == WindowSizeState::Maximized {
            let work = Rect::new(0, 0, 400, 300);
            assert!(c.set_window_size_state(id, state, work).is_some());
        }
        let outer = c.window(id).expect("live").bounds();
        let client = c.window_client_rect(id).expect("decorated");
        let mut router = InputRouter::new();
        let below = below_control(vertical_bar(&c, id));
        router.handle(moved(below.x, below.y), &mut c, T0);
        router.handle(press_primary(), &mut c, T0);
        let beside = ScrollBars {
            place: ScrollBarPlace::Beside,
            vertical: Some(tall(0)),
            horizontal: None,
            repeats: true,
        };
        assert!(c.declare_scroll_bars(id, &beside).is_some());
        assert_eq!(
            c.window(id).expect("live").bounds(),
            outer,
            "{state:?}: nothing moves under the press"
        );
        router.handle(release_primary(), &mut c, T0);
        let now = c.window(id).expect("live").bounds();
        let now_client = c.window_client_rect(id).expect("decorated");
        if state == WindowSizeState::Maximized {
            assert_eq!(now, outer, "a maximized window keeps its place");
            assert_eq!(now_client.width, client.width - breadth(&c));
            assert_eq!(c.take_rebanded(), [(id, state, now_client)]);
        } else {
            assert_eq!(now.width, outer.width + breadth(&c));
            assert_eq!(now_client, client, "a restored client keeps its size");
            assert_eq!(c.take_rebanded(), []);
        }
        assert_eq!(vertical_bar(&c, id).left(), now_client.right());
    }
}

/// A window opened under a resting pointer is pressed where the pointer
/// rests, though no motion ever reached its bars.
#[test]
fn a_press_on_a_bar_that_came_under_a_resting_pointer_lands_where_it_rests() {
    let mut c = new_compositor(mode(300, 300), BLUE).expect("compositor");
    let mut probe = new_compositor(mode(300, 300), BLUE).expect("compositor");
    let probed = with_vertical_bar(&mut probe, ScrollBarPlace::Beside);
    let below = below_control(vertical_bar(&probe, probed));
    let mut router = InputRouter::new();
    router.handle(moved(below.x, below.y), &mut c, T0);
    let id = with_vertical_bar(&mut c, ScrollBarPlace::Beside);
    assert_eq!(
        router.handle(press_primary(), &mut c, T0),
        InputResponse::ScrollRequested {
            window: id,
            vertical: Some(ScrollRequest::Line { forward: true }),
            horizontal: None,
        }
    );
}

#[test]
fn a_press_on_a_bar_is_the_window_manager_s_and_asks_its_owner_for_a_step() {
    let mut c = new_compositor(mode(300, 300), BLUE).expect("compositor");
    let id = with_vertical_bar(&mut c, ScrollBarPlace::Beside);
    let mut router = InputRouter::new();
    let bar = vertical_bar(&c, id);
    let middle = bar.left() + 4;
    let below = below_control(bar);
    router.handle(moved(below.x, below.y), &mut c, T0);
    assert_eq!(
        router.handle(press_primary(), &mut c, T0),
        InputResponse::ScrollRequested {
            window: id,
            vertical: Some(ScrollRequest::Line { forward: true }),
            horizontal: None,
        },
        "the end control below steps a line down"
    );
    assert_eq!(router.focused(), Some(id));
    router.handle(release_primary(), &mut c, T0);
    router.handle(
        moved(middle, bar.bottom() - to_i32(bar.width) - 4),
        &mut c,
        T0,
    );
    assert_eq!(
        router.handle(press_primary(), &mut c, T0),
        InputResponse::ScrollRequested {
            window: id,
            vertical: Some(ScrollRequest::Page { forward: true }),
            horizontal: None,
        },
        "the track below the thumb pages down"
    );
    router.handle(release_primary(), &mut c, T0);
    let client = c.window_client_rect(id).expect("decorated");
    router.handle(moved(client.left() + 5, client.top() + 5), &mut c, T0);
    assert!(matches!(
        router.handle(press_primary(), &mut c, T0),
        InputResponse::Activated { window, .. } if window == id
    ));
}

#[test]
fn a_thumb_drag_asks_for_offsets_until_it_is_let_go() {
    let mut c = new_compositor(mode(300, 300), BLUE).expect("compositor");
    let id = with_vertical_bar(&mut c, ScrollBarPlace::Beside);
    let mut router = InputRouter::new();
    let bar = vertical_bar(&c, id);
    let middle = bar.left() + 4;
    let on_thumb = bar.top() + to_i32(bar.width) + 2;
    router.handle(moved(middle, on_thumb), &mut c, T0);
    assert_eq!(
        router.handle(press_primary(), &mut c, T0),
        InputResponse::FurniturePressed { window: id }
    );
    assert!(router.is_scrolling());
    let InputResponse::ScrollRequested {
        vertical: Some(ScrollRequest::To(offset)),
        ..
    } = router.handle(moved(middle, on_thumb + 30), &mut c, T0)
    else {
        panic!("a drag down asks for an offset");
    };
    assert!(offset > 0);
    router.handle(release_primary(), &mut c, T0);
    assert!(!router.is_scrolling());
    assert!(!matches!(
        router.handle(moved(middle, on_thumb + 60), &mut c, T0),
        InputResponse::ScrollRequested { .. }
    ));
}

#[test]
fn a_held_end_control_steps_again_on_its_deadline() {
    let mut c = new_compositor(mode(300, 300), BLUE).expect("compositor");
    let id = with_vertical_bar(&mut c, ScrollBarPlace::Beside);
    let mut router = InputRouter::new();
    let below = below_control(vertical_bar(&c, id));
    router.handle(moved(below.x, below.y), &mut c, T0);
    let _ = router.handle(press_primary(), &mut c, T0);
    let due = c.scroll_bar_deadline(T0).expect("a held step is due later");
    assert!(due > T0);
    assert_eq!(c.scroll_bar_repeat(T0), None, "not before it is due");
    assert_eq!(
        c.scroll_bar_repeat(due),
        Some((
            id,
            ScrollAxis::Vertical,
            ScrollRequest::Line { forward: true }
        ))
    );
    router.handle(release_primary(), &mut c, T0);
    assert_eq!(
        c.scroll_bar_deadline(due),
        None,
        "released, nothing is held"
    );
}

#[test]
fn bars_follow_their_owner_and_go_when_it_declares_neither_axis() {
    let mut c = new_compositor(mode(300, 300), BLUE).expect("compositor");
    let id = with_vertical_bar(&mut c, ScrollBarPlace::Beside);
    let widened = c.window(id).expect("live").bounds();
    let both = ScrollBars {
        place: ScrollBarPlace::Beside,
        vertical: Some(tall(500)),
        horizontal: Some(tall(0)),
        repeats: true,
    };
    assert!(c.declare_scroll_bars(id, &both).is_some());
    let client = c.window_client_rect(id).expect("decorated");
    let corner = c
        .window(id)
        .and_then(Window::viewport)
        .and_then(|viewport| viewport.layout(client).corner)
        .expect("a junction of two bars");
    assert_eq!(
        c.scroll_bar_hit(id, corner.origin),
        Some(tairix_controls::FurnitureHit::Corner)
    );
    let none = ScrollBars {
        place: ScrollBarPlace::Beside,
        vertical: None,
        horizontal: None,
        repeats: true,
    };
    assert!(c.declare_scroll_bars(id, &none).is_some());
    assert_eq!(c.scroll_bar_hit(id, corner.origin), None);
    assert!(c.window(id).expect("live").bounds().width < widened.width);
}

#[test]
fn an_undecorated_window_has_no_frame_to_hold_bars() {
    let mut c = new_compositor(mode(300, 300), BLUE).expect("compositor");
    let id = c.add_window(Point::ORIGIN, opaque(100, 100, RED));
    let bars = ScrollBars {
        place: ScrollBarPlace::Over,
        vertical: Some(tall(0)),
        horizontal: None,
        repeats: true,
    };
    assert!(c.declare_scroll_bars(id, &bars).is_none());
    assert!(c.declare_scroll_bars(WindowId(9_999), &bars).is_none());
}

#[test]
fn the_junction_of_two_bars_resizes_a_resizable_window() {
    let mut c = new_compositor(mode(300, 300), BLUE).expect("compositor");
    let id = with_vertical_bar(&mut c, ScrollBarPlace::Beside);
    let both = ScrollBars {
        place: ScrollBarPlace::Beside,
        vertical: Some(tall(0)),
        horizontal: Some(tall(0)),
        repeats: true,
    };
    assert!(c.declare_scroll_bars(id, &both).is_some());
    let client = c.window_client_rect(id).expect("decorated");
    let corner = c
        .window(id)
        .and_then(Window::viewport)
        .and_then(|viewport| viewport.layout(client).corner)
        .expect("a junction");
    let mut router = InputRouter::new();
    router.handle(moved(corner.left() + 2, corner.top() + 2), &mut c, T0);
    let _ = router.handle(press_primary(), &mut c, T0);
    assert_eq!(router.resizing_edge(), Some(ResizeEdge::BottomRight));
}

/// A maximized window's junction is drawn inert and pressed as it is
/// drawn: it is not a corner a window filling its place is dragged by.
#[test]
fn the_junction_of_a_maximized_window_s_bars_resizes_nothing() {
    let mut c = new_compositor(mode(400, 300), BLUE).expect("compositor");
    let id = with_vertical_bar(&mut c, ScrollBarPlace::Beside);
    let both = ScrollBars {
        place: ScrollBarPlace::Beside,
        vertical: Some(tall(0)),
        horizontal: Some(tall(0)),
        repeats: true,
    };
    assert!(c.declare_scroll_bars(id, &both).is_some());
    let work = Rect::new(0, 0, 400, 300);
    assert!(c
        .set_window_size_state(id, tairix_controls::WindowSizeState::Maximized, work)
        .is_some());
    let client = c.window_client_rect(id).expect("decorated");
    let corner = c
        .window(id)
        .and_then(Window::viewport)
        .and_then(|viewport| viewport.layout(client).corner)
        .expect("a junction");
    let mut router = InputRouter::new();
    router.handle(moved(corner.left() + 2, corner.top() + 2), &mut c, T0);
    assert_eq!(
        router.handle(press_primary(), &mut c, T0),
        InputResponse::FurniturePressed { window: id }
    );
    assert_eq!(router.resizing_edge(), None);
}

#[test]
fn wheel_over_a_window_without_a_root_viewport_is_forwarded_to_the_app() {
    let mut c = new_compositor(mode(200, 200), BLUE).expect("compositor");
    // A plain window that owns its own content scrolling: no root viewport.
    let id = c.add_window(Point::ORIGIN, opaque(100, 100, RED));
    let mut router = InputRouter::new();

    // A wheel over it consumes no furniture; the scroll belongs to the app,
    // reported verbatim (both axes, signed) with where it landed and what
    // was held, for the session to forward.
    router.handle(moved(10, 12), &mut c, T0);
    assert_eq!(
        router.handle(scrolled(-2, 3), &mut c, T0),
        InputResponse::AppScroll {
            window: id,
            local: Point::new(10, 12),
            dx: -2,
            dy: 3,
            modifiers: Modifiers::default(),
        }
    );

    // Off the window there is nothing to forward.
    router.handle(moved(150, 150), &mut c, T0);
    assert_eq!(
        router.handle(scrolled(0, 5), &mut c, T0),
        InputResponse::Ignored
    );
}

#[test]
fn a_scroll_states_the_modifiers_it_was_made_with() {
    let mut c = new_compositor(mode(200, 200), BLUE).expect("compositor");
    let id = c.add_window(Point::new(20, 30), opaque(100, 100, RED));
    let mut router = InputRouter::new();
    let ctrl = Modifiers {
        ctrl: true,
        ..Modifiers::default()
    };
    router.handle(InputEvent::ModifiersChanged { modifiers: ctrl }, &mut c, T0);
    router.handle(moved(25, 40), &mut c, T0);
    assert_eq!(
        router.handle(scrolled(0, -SCROLL_UNITS_PER_DETENT), &mut c, T0),
        InputResponse::AppScroll {
            window: id,
            local: Point::new(5, 10),
            dx: 0,
            dy: -SCROLL_UNITS_PER_DETENT,
            modifiers: ctrl,
        },
        "the place is window-local and Ctrl is stated"
    );
}

#[test]
fn shift_turns_a_vertical_wheel_sideways_but_leaves_a_two_axis_turn_as_it_came() {
    let mut c = new_compositor(mode(200, 200), BLUE).expect("compositor");
    let id = c.add_window(Point::ORIGIN, opaque(100, 100, RED));
    let mut router = InputRouter::new();
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    router.handle(
        InputEvent::ModifiersChanged { modifiers: shift },
        &mut c,
        T0,
    );
    router.handle(moved(10, 10), &mut c, T0);
    let delivered = |router: &mut InputRouter, c: &mut Compositor, dx, dy| match router.handle(
        scrolled(dx, dy),
        c,
        T0,
    ) {
        InputResponse::AppScroll {
            window,
            dx,
            dy,
            modifiers,
            ..
        } => {
            assert_eq!((window, modifiers), (id, shift));
            (dx, dy)
        }
        other => panic!("expected the app's scroll, got {other:?}"),
    };
    assert_eq!(delivered(&mut router, &mut c, 0, 240), (240, 0));
    assert_eq!(delivered(&mut router, &mut c, 0, -15), (-15, 0));
    assert_eq!(
        delivered(&mut router, &mut c, 30, 90),
        (30, 90),
        "a two-axis device's own turn"
    );
    router.handle(
        InputEvent::ModifiersChanged {
            modifiers: Modifiers::default(),
        },
        &mut c,
        T0,
    );
    assert!(matches!(
        router.handle(scrolled(0, 240), &mut c, T0),
        InputResponse::AppScroll { dx: 0, dy: 240, .. }
    ));
}

#[test]
fn a_wheel_over_a_windows_frame_reaches_no_application() {
    let (mut c, id) = decorated_compositor();
    let mut router = InputRouter::new();
    let client = c.window_client_rect(id).expect("a client area");
    // The title bar sits above the client.
    router.handle(moved(client.left() + 10, client.top() - 4), &mut c, T0);
    assert_eq!(
        router.handle(scrolled(0, SCROLL_UNITS_PER_DETENT), &mut c, T0),
        InputResponse::Ignored,
        "the frame has no content to scroll"
    );
    router.handle(moved(client.left() + 10, client.top() + 10), &mut c, T0);
    assert!(matches!(
        router.handle(scrolled(0, SCROLL_UNITS_PER_DETENT), &mut c, T0),
        InputResponse::AppScroll { window, local, .. }
            if window == id && local == Point::new(10, 10)
    ));
}

fn pinch(phase: PinchPhase, scale: u32, x: i32, y: i32) -> InputEvent {
    InputEvent::Pinch {
        phase,
        scale,
        at: Point::new(x, y),
    }
}

#[test]
fn a_pinch_belongs_to_the_window_it_began_over_until_it_ends() {
    let mut c = new_compositor(mode(200, 200), BLUE).expect("compositor");
    let id = c.add_window(Point::new(20, 30), opaque(100, 100, RED));
    let mut router = InputRouter::new();
    let one = tairix_abi::touch::PINCH_SCALE_ONE;
    assert_eq!(
        router.handle(pinch(PinchPhase::Begin, one, 25, 40), &mut c, T0),
        InputResponse::AppPinch {
            window: id,
            local: Point::new(5, 10),
            phase: PinchPhase::Begin,
            scale: one,
            modifiers: Modifiers::default(),
        }
    );
    // The fingers wander off the window: the pinch stays its, the place
    // clamped into the client.
    assert_eq!(
        router.handle(pinch(PinchPhase::Update, 2 * one, 180, 190), &mut c, T0),
        InputResponse::AppPinch {
            window: id,
            local: Point::new(99, 99),
            phase: PinchPhase::Update,
            scale: 2 * one,
            modifiers: Modifiers::default(),
        }
    );
    // Another surface's pinch beginning meanwhile joins this one.
    assert_eq!(
        router.handle(pinch(PinchPhase::Begin, one, 190, 190), &mut c, T0),
        InputResponse::Ignored
    );
    assert!(matches!(
        router.handle(pinch(PinchPhase::End, 2 * one, 30, 40), &mut c, T0),
        InputResponse::AppPinch {
            phase: PinchPhase::End,
            window,
            ..
        } if window == id
    ));
    assert_eq!(
        router.handle(pinch(PinchPhase::Update, one, 30, 40), &mut c, T0),
        InputResponse::Ignored,
        "an ended pinch holds no window"
    );
}

#[test]
fn a_pinch_begun_over_no_client_reaches_no_application() {
    let (mut c, id) = decorated_compositor();
    let mut router = InputRouter::new();
    let one = tairix_abi::touch::PINCH_SCALE_ONE;
    let client = c.window_client_rect(id).expect("a client area");
    let (x, title) = (client.left() + 10, client.top() - 4);
    assert_eq!(
        router.handle(pinch(PinchPhase::Begin, one, x, title), &mut c, T0),
        InputResponse::Ignored,
        "over the frame"
    );
    assert_eq!(
        router.handle(
            pinch(PinchPhase::Update, one, x, client.top() + 10),
            &mut c,
            T0
        ),
        InputResponse::Ignored,
        "the pinch never became the window's"
    );
    assert_eq!(
        router.handle(pinch(PinchPhase::Cancel, one, x, title), &mut c, T0),
        InputResponse::Ignored
    );
    // Its window gone mid-pinch, a pinch is let go.
    let held = c.add_window(Point::new(150, 150), opaque(40, 40, RED));
    assert!(matches!(
        router.handle(pinch(PinchPhase::Begin, one, 160, 160), &mut c, T0),
        InputResponse::AppPinch { window, .. } if window == held
    ));
    assert!(c.remove(held));
    assert_eq!(
        router.handle(pinch(PinchPhase::Update, one, 160, 160), &mut c, T0),
        InputResponse::Ignored
    );
    assert!(matches!(
        router.handle(pinch(PinchPhase::Begin, one, x, client.top() + 10), &mut c, T0),
        InputResponse::AppPinch { window, .. } if window == id
    ));
}

// ---- server-side window decorations (Stage A geometry) ---------------

/// A movable, resizable, active furniture state for a decorated test window.
pub(crate) fn decorated() -> WindowFurnitureState {
    WindowFurnitureState {
        activation: WindowActivationState::Active,
        size: WindowSizeState::Restored,
        movable: true,
        resizable: true,
        closes: true,
        minimizes: true,
    }
}

#[test]
fn decorating_a_window_reserves_a_band_around_the_client() {
    let mut c = new_compositor(mode(200, 200), BLUE).expect("compositor");
    let id = c.add_window(Point::new(10, 10), opaque(40, 30, RED));

    // Undecorated: outer bounds are the bare content surface and the client is
    // the whole window.
    assert_eq!(c.window(id).unwrap().bounds(), Rect::new(10, 10, 40, 30));
    assert_eq!(c.window_client_rect(id), Some(Rect::new(10, 10, 40, 30)));

    assert!(c.set_window_frame(id, WindowFrame::new(decorated())));

    // The outer bounds grow to hold the band; the content keeps its own size.
    let bounds = c.window(id).unwrap().bounds();
    let client = c.window_client_rect(id).expect("decorated client");
    assert_eq!(client.width, 40);
    assert_eq!(client.height, 30);
    assert!(bounds.width > 40 && bounds.height > 30);

    // The client sits strictly inside the outer bounds on every edge, and the
    // top band (title bar) is thicker than the others.
    let left = client.left() - bounds.left();
    let right = bounds.right() - client.right();
    let top = client.top() - bounds.top();
    let bottom = bounds.bottom() - client.bottom();
    assert!(left > 0 && right > 0 && top > 0 && bottom > 0);
    assert!(top > bottom, "the title band is the thickest edge");
    assert!(bounds.contains(client.origin));
}

#[test]
fn decorated_client_shows_content_and_the_band_shows_furniture_chrome() {
    let mut c = new_compositor(mode(200, 200), BLUE).expect("compositor");
    let id = c.add_window(Point::new(10, 10), opaque(40, 30, RED));
    assert!(c.set_window_frame(id, WindowFrame::new(decorated())));
    let bounds = c.window(id).unwrap().bounds();
    let client = c.window_client_rect(id).expect("client");
    let palette = *c.theme().palette();
    let band = palette.title_band.to_array();
    c.composite();

    // A pixel inside the client shows the application content.
    let cx = u32::try_from(client.left() + 2).unwrap();
    let cy = u32::try_from(client.top() + 2).unwrap();
    assert_eq!(frame_pixel(&c, cx, cy), [255, 0, 0, 255]);

    // Stage B paints the furniture in the reserved band, not the desktop
    // background: the outer top-edge rim shows the frame colour, lit...
    let rim_x = u32::try_from(bounds.left() + i32::try_from(bounds.width / 2).unwrap()).unwrap();
    let rim_y = u32::try_from(bounds.top()).unwrap();
    let lit_rim = bevelled(
        palette.frame,
        palette.bevel_light,
        local_to(bounds, rim_x, rim_y),
    );
    assert_eq!(frame_pixel(&c, rim_x, rim_y), lit_rim);
    assert_ne!(lit_rim, [0, 0, 255, 255], "chrome is not the background");

    // ...and the title-bar interior above the client shows the band's ground,
    // inside the band's own bevelled edge, which is the band shaded.
    let edge = u32::try_from(client.top() - 1).unwrap();
    assert_eq!(
        frame_pixel(&c, cx, edge),
        bevelled(
            palette.title_band,
            palette.bevel_shade,
            local_to(bounds, cx, edge)
        )
    );
    assert_eq!(frame_pixel(&c, cx, edge - 1), band);
}

#[test]
fn clearing_the_frame_restores_the_bare_bounds() {
    let mut c = new_compositor(mode(200, 200), BLUE).expect("compositor");
    let id = c.add_window(Point::new(10, 10), opaque(40, 30, RED));
    assert!(c.set_window_frame(id, WindowFrame::new(decorated())));
    assert!(c.window(id).unwrap().bounds().width > 40);

    assert!(c.clear_window_frame(id));
    assert_eq!(c.window(id).unwrap().bounds(), Rect::new(10, 10, 40, 30));
    assert_eq!(c.window_client_rect(id), Some(Rect::new(10, 10, 40, 30)));
    assert!(c.window_frame(id).is_none());

    // Operations against an unknown id are refused.
    assert!(!c.set_window_frame(WindowId(9_999), WindowFrame::new(decorated())));
    assert!(!c.clear_window_frame(WindowId(9_999)));
    assert!(c.window_client_rect(WindowId(9_999)).is_none());
}

#[test]
fn rescaling_grows_the_reserved_band() {
    let mut c = new_compositor(mode(400, 400), BLUE).expect("compositor");
    let id = c.add_window(Point::new(10, 10), opaque(40, 30, RED));
    assert!(c.set_window_frame(id, WindowFrame::new(decorated())));
    let before = c.window(id).unwrap().bounds();

    assert!(c.set_scale(Scale::from_percent(200).expect("scale")));
    let after = c.window(id).unwrap().bounds();

    // The band scales with density, so the outer bounds grow while the client
    // content keeps its pixel size.
    assert!(after.width > before.width);
    assert!(after.height > before.height);
    assert_eq!(c.window_client_rect(id).unwrap().width, 40);
}

#[test]
fn switching_theme_is_reported_and_keeps_decorated_windows() {
    let mut c = new_compositor(mode(200, 200), BLUE).expect("compositor");
    let id = c.add_window(Point::new(10, 10), opaque(40, 30, RED));
    assert!(c.set_window_frame(id, WindowFrame::new(decorated())));

    // Switching to a different theme reports the change and leaves the window
    // decorated; re-applying the same theme is a no-op.
    assert!(c.set_theme(Theme::light()));
    assert!(c.window_frame(id).is_some());
    assert!(!c.set_theme(Theme::light()));
}

#[test]
fn an_undecorated_window_keeps_its_surface_bounds() {
    let mut c = new_compositor(mode(200, 200), BLUE).expect("compositor");
    let id = c.add_window(Point::new(5, 7), opaque(40, 30, RED));
    // No frame: bounds and client are the bare surface, unchanged by this work.
    assert_eq!(c.window(id).unwrap().bounds(), Rect::new(5, 7, 40, 30));
    assert_eq!(c.window_client_rect(id), Some(Rect::new(5, 7, 40, 30)));
    assert!(c.window_frame(id).is_none());
}

// ---- server-side window decorations (Stage B rendering) --------------

/// The centre point of a rectangle, in screen coordinates.
fn centre(r: Rect) -> Point {
    Point::new(
        r.left() + i32::try_from(r.width / 2).unwrap(),
        r.top() + i32::try_from(r.height / 2).unwrap(),
    )
}

/// A copy of `base` with a different [`Contrast`] policy (same palette,
/// metrics, and motion), so a test can render the furniture under high
/// contrast without a second built-in theme.
fn with_contrast(base: &Theme, contrast: Contrast) -> Theme {
    Theme::new(
        base.id(),
        base.name(),
        base.appearance(),
        *base.palette(),
        *base.metrics(),
        *base.fonts(),
        base.cursors().clone(),
        base.motion(),
        base.density(),
        contrast,
    )
}

/// A copy of `base` that casts no shadow, so a test about what a window's own
/// pixels are can read the desktop beside them unchanged.
fn shadowless(base: &Theme) -> Theme {
    Theme::new(
        base.id(),
        base.name(),
        base.appearance(),
        *base.palette(),
        tairix_theme::Metrics {
            drop_shadow_reach: 0,
            inactive_drop_shadow_reach: 0,
            ..*base.metrics()
        },
        *base.fonts(),
        base.cursors().clone(),
        base.motion(),
        base.density(),
        base.contrast(),
    )
}

/// What the frame colour `under` becomes where a bevel wash of `wash` covers a
/// pixel wholly and squarely, as frame bytes, derived from the shared wash.
///
/// `local` is the pixel's position in its window's own coordinates, which is
/// where the furniture is painted and so where its dither is read.
fn bevelled(under: tairix_colour::Rgba, wash: tairix_colour::Rgba, local: (u32, u32)) -> [u8; 4] {
    let (x, y) = local;
    let mut surface =
        Surface::filled(x + 1, y + 1, Color::from(under).premultiply()).expect("surface");
    surface.wash_region(x, y, 1, 1, Color::from(wash), |_, _, row| row.fill(u8::MAX));
    let pixel = surface.get(x, y).expect("in bounds").unpremultiply();
    [pixel.r, pixel.g, pixel.b, pixel.a]
}

/// `point` in the coordinates of a window whose outer top-left is `bounds`'.
fn local_to(bounds: Rect, x: u32, y: u32) -> (u32, u32) {
    (
        x - bounds.left().cast_unsigned(),
        y - bounds.top().cast_unsigned(),
    )
}

/// A copy of `base` with reduced motion enabled; everything else is identical,
/// so a reduced-motion render must be pixel-identical to the full-motion one
/// (the furniture is animation-free).
fn with_reduced_motion(base: &Theme) -> Theme {
    Theme::new(
        base.id(),
        base.name(),
        base.appearance(),
        *base.palette(),
        *base.metrics(),
        *base.fonts(),
        base.cursors().clone(),
        base.motion().with_reduced_motion(true),
        base.density(),
        base.contrast(),
    )
}

/// A compositor with one decorated window whose content is wide enough to hold
/// a full title bar (identity text plus the four command controls) and a
/// resize grabber, so the furniture renders as it would on a real desktop.
fn decorated_compositor() -> (Compositor, WindowId) {
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let id = add_client_window(&mut c, Point::new(20, 20), &opaque(240, 150, RED));
    assert!(c.set_window_frame(id, WindowFrame::new(decorated())));
    (c, id)
}

/// The smallest outer extent a drag may take `id` down to.
fn min_outer(c: &Compositor, id: WindowId) -> (u32, u32) {
    let bounds = c.window_resize_bounds(id).expect("decorated");
    (bounds.min_width, bounds.min_height)
}

#[test]
fn the_frame_rim_is_one_quiet_tone_at_either_activation() {
    let (mut active, id) = decorated_compositor();
    assert!(active.set_window_title(id, "Documents"));
    active.composite();

    let (mut inactive, other) = decorated_compositor();
    assert!(inactive.set_window_title(other, "Documents"));
    inactive.follow_focus(None);
    inactive.composite();

    let bounds = active.window(id).unwrap().bounds();
    let rim_x = u32::try_from(centre(bounds).x).unwrap();
    let rim_y = u32::try_from(bounds.top()).unwrap();
    let palette = *active.theme().palette();
    let quiet = bevelled(
        palette.frame,
        palette.bevel_light,
        local_to(bounds, rim_x, rim_y),
    );

    // The rim is the one quiet neutral either way: a window's edge does not
    // change when focus moves elsewhere.
    assert_eq!(frame_pixel(&active, rim_x, rim_y), quiet);
    assert_eq!(frame_pixel(&inactive, rim_x, rim_y), quiet);

    // Focus stays visible all the same — the title bar dims its text — so the
    // two frames are not identical.
    assert_ne!(
        active.frame(),
        inactive.frame(),
        "the title bar must still show which window holds focus"
    );

    // Toggling activation leaves the rim exactly as it was, both ways.
    active.follow_focus(None);
    active.composite();
    assert_eq!(frame_pixel(&active, rim_x, rim_y), quiet);
    active.follow_focus(Some(id));
    active.composite();
    assert_eq!(frame_pixel(&active, rim_x, rim_y), quiet);

    // Focus on an undecorated window, or on none the compositor knows, leaves
    // no frame active.
    let plain = active.add_window(Point::new(150, 150), opaque(10, 10, RED));
    for focus in [plain, WindowId(9_999)] {
        active.follow_focus(Some(id));
        active.follow_focus(Some(focus));
        assert_eq!(
            active
                .window_frame(id)
                .map(|frame| frame.furniture().activation),
            Some(WindowActivationState::Inactive)
        );
    }
}

/// A present scattered across a window marks exactly its rectangles, moved
/// onto the screen and clipped to the client, merged as one region: nothing
/// between them, and nothing a rectangle reaching past the client names.
#[test]
fn a_scattered_present_marks_exactly_its_rectangles_on_screen() {
    let (mut c, id) = decorated_compositor();
    c.composite();
    let client = c.window_client_rect(id).expect("a client");
    let (width, height) = (client.width, client.height);
    let mut scattered = Region::new();
    for step in 0..40u32 {
        let left = i32::try_from((step * 37) % width).expect("small");
        let top = i32::try_from((step * 23) % height).expect("small");
        scattered.add(Rect::new(left, top, 3, 2));
    }
    scattered.add(Rect::new(i32::try_from(width).expect("small") - 2, 0, 9, 1));
    present_sized(&mut c, id, (width, height), |_surface, changed| {
        changed.add_region(&scattered);
    })
    .expect("presented");
    let mut expected = scattered.clone();
    expected.translate(client.left(), client.top());
    expected.clip(client);
    let reach = c.window(id).expect("a window").bounds();
    for y in reach.top()..reach.bottom() {
        for x in reach.left()..reach.right() {
            let at = Point::new(x, y);
            assert_eq!(c.damage_covers(at), expected.contains(at), "({x}, {y})");
        }
    }
}

#[test]
fn a_focus_flip_repaints_only_the_furniture() {
    let (mut c, id) = decorated_compositor();
    c.composite();
    assert!(!c.has_damage(), "composite clears damage");

    let client = c.window_client_rect(id).unwrap();
    let bounds = c.window(id).unwrap().bounds();

    // Flipping focus repaints the furniture and marks it dirty...
    c.follow_focus(None);
    assert!(c.has_damage());

    // ...but the client interior is never in the damage — a focus change does
    // not touch the application content, so it is not recomposited.
    assert!(!c.damage_covers(centre(client)));
    // The title rim, by contrast, is dirty.
    assert!(c.damage_covers(Point::new(centre(bounds).x, bounds.top())));

    // The furniture bands reach into the client only where the rim's own curve
    // does: a corner arc is drawn as frame, and everything further in than the
    // radius belongs to the client alone (the separate furniture paint/hit map
    // the design language requires).
    let radius = c
        .scale()
        .scale_length(c.theme().metrics().window_corner_radius);
    let interior = Rect::new(
        client.left().saturating_add_unsigned(radius),
        client.top().saturating_add_unsigned(radius),
        client.width.saturating_sub(radius.saturating_mul(2)),
        client.height.saturating_sub(radius.saturating_mul(2)),
    );
    assert!(
        !interior.is_empty(),
        "the test window must have an interior"
    );
    for band in c.window(id).unwrap().furniture_bands() {
        assert!(band.intersection(&interior).is_empty());
    }
}

#[test]
fn a_decorated_windows_content_cannot_square_off_its_rounded_corner() {
    // What the window composites to is exactly the shape its rim traces: a
    // pixel the shape does not reach shows the desktop, and every pixel it does
    // reach is drawn. The application's own rows are square, so without the
    // clip they reached the bottom corners and covered the curve. The window
    // casts no shadow here: this is about its own pixels alone.
    let (mut c, id) = decorated_compositor();
    assert!(c.set_theme(shadowless(&Theme::dark())));
    // A theme switch re-derives the desktop colour; this compares against the
    // helper's own.
    c.set_background(BLUE);
    c.composite();
    let bounds = c.window(id).expect("window").bounds();
    let shape = c
        .window(id)
        .expect("window")
        .shape()
        .expect("a decorated window is rounded");
    let desktop = [BLUE.r, BLUE.g, BLUE.b, 255];
    for ly in 0..bounds.height {
        for lx in 0..bounds.width {
            let px = frame_pixel(
                &c,
                bounds.left().cast_unsigned() + lx,
                bounds.top().cast_unsigned() + ly,
            );
            assert_eq!(
                px != desktop,
                shape.coverage(lx, ly) > 0,
                "({lx}, {ly}) is not the shape the rim traces"
            );
        }
    }
}

#[test]
fn clipping_the_client_to_the_curve_costs_it_nothing_else() {
    // The clip takes the corner arcs and nothing more: every client pixel
    // further in than the radius is still the application's own, whatever the
    // theme's band and radius are.
    for theme in [Theme::dark(), Theme::light()] {
        let (mut c, id) = decorated_compositor();
        c.set_theme(theme.clone());
        assert_eq!(c.theme().id(), theme.id(), "the theme is in effect");
        c.composite();
        let client = c.window_client_rect(id).expect("client rect");
        for y in client.top()..client.bottom() {
            for x in client.left()..client.right() {
                if in_a_client_corner(&c, client, Point::new(x, y)) {
                    continue;
                }
                assert_eq!(
                    frame_pixel(&c, x.cast_unsigned(), y.cast_unsigned()),
                    [RED.r, RED.g, RED.b, 255],
                    "the client's own pixel at ({x}, {y}) must survive the clip"
                );
            }
        }
    }
}

#[test]
fn a_decorated_frosted_window_leaves_the_corner_outside_its_rim_alone() {
    // The frost is confined to the shape the rim traces, not to the window's
    // rectangle, so a corner the window does not cover keeps the desktop it
    // had. The backdrop changes colour under the corner, so a blur that
    // reached it could not go unnoticed.
    let scene = |blur: u16| {
        let mut c = new_compositor(mode(64, 64), BLUE).expect("compositor");
        c.add_window(Point::ORIGIN, opaque(30, 64, RED));
        let glass = c.add_window(Point::new(28, 0), clear(30, 40));
        assert!(c.set_window_frame(glass, WindowFrame::new(decorated())));
        if blur > 0 {
            assert!(c.set_backdrop_blur(glass, blur));
        }
        c.composite();
        c
    };
    let plain = scene(0);
    let frosted = scene(3);
    assert_eq!(
        frame_pixel(&frosted, 28, 0),
        frame_pixel(&plain, 28, 0),
        "the corner the rim curves away from keeps its unfrosted pixel"
    );
    assert_ne!(
        frame_pixel(&frosted, 30, 30),
        frame_pixel(&plain, 30, 30),
        "the covered client is frosted"
    );
}

#[test]
fn setting_a_title_repaints_only_the_title_band() {
    let (mut c, id) = decorated_compositor();
    c.composite();
    assert!(!c.has_damage());

    assert!(c.set_window_title(id, "Documents"));
    assert!(c.has_damage());

    let client = c.window_client_rect(id).unwrap();
    let bounds = c.window(id).unwrap().bounds();
    // The client and the bottom edge are untouched; only the top title band is
    // dirty.
    assert!(!c.damage_covers(centre(client)));
    assert!(!c.damage_covers(Point::new(centre(bounds).x, bounds.bottom() - 1)));
    assert!(c.damage_covers(Point::new(centre(bounds).x, bounds.top())));

    // Refused for an undecorated or unknown window.
    let plain = c.add_window(Point::new(150, 150), opaque(10, 10, RED));
    assert!(!c.set_window_title(plain, "x"));
    assert!(!c.set_window_title(WindowId(9_999), "x"));
}

/// Text drawn provisionally lands after the frame that drew it: every title is
/// drawn again, and nothing beyond the title bands is recomposited.
#[test]
fn refreshing_titles_redraws_only_the_title_bands() {
    let (mut c, id) = decorated_compositor();
    assert!(c.set_window_title(id, "Documents"));
    let plain = c.add_window(Point::new(150, 150), opaque(10, 10, RED));
    c.composite();
    assert!(!c.has_damage());
    assert_eq!(c.chrome_cache_len(), 1);

    c.refresh_titles();
    let client = c.window_client_rect(id).unwrap();
    let bounds = c.window(id).unwrap().bounds();
    assert!(c.damage_covers(Point::new(centre(bounds).x, bounds.top())));
    assert!(!c.damage_covers(centre(client)));
    assert!(!c.damage_covers(Point::new(centre(bounds).x, bounds.bottom() - 1)));
    assert!(!c.damage_covers(centre(c.window(plain).unwrap().bounds())));
    assert_eq!(c.chrome_cache_len(), 0, "the title is rendered afresh");
}

#[test]
fn the_window_title_is_rendered_in_the_title_bar() {
    // Two identical decorated windows differing only in their title must
    // composite to different frames — the title is drawn, not merely stored.
    let (mut blank, _) = decorated_compositor();
    blank.composite();

    let (mut titled, id) = decorated_compositor();
    assert!(titled.set_window_title(id, "TAIRiX Files"));
    titled.composite();

    assert_ne!(
        blank.frame(),
        titled.frame(),
        "the title text changes the rendered title bar"
    );
}

#[test]
fn setting_an_identity_repaints_only_the_title_band() {
    let (mut c, id) = decorated_compositor();
    assert!(c.set_window_title(id, "Documents"));
    c.composite();
    assert!(!c.has_damage());

    assert!(c.set_window_identity(id, IconKind::AppBundle, None));
    assert!(c.has_damage());

    let client = c.window_client_rect(id).unwrap();
    let bounds = c.window(id).unwrap().bounds();
    assert!(!c.damage_covers(centre(client)));
    assert!(!c.damage_covers(Point::new(centre(bounds).x, bounds.bottom() - 1)));
    assert!(c.damage_covers(Point::new(centre(bounds).x, bounds.top())));

    // Refused for an undecorated or unknown window, which therefore has no
    // slot side to report either.
    let plain = c.add_window(Point::new(150, 150), opaque(10, 10, RED));
    assert!(!c.set_window_identity(plain, IconKind::AppBundle, None));
    assert!(!c.set_window_identity(WindowId(9_999), IconKind::AppBundle, None));
    assert_eq!(c.window_title_icon_side(plain), None);
    assert_eq!(c.window_title_icon_side(WindowId(9_999)), None);
}

#[test]
fn the_owning_applications_icon_is_drawn_in_the_title_bar() {
    // Two identical titled windows differing only in whether they carry an
    // identity must composite to different frames: the icon is drawn, and its
    // artwork is drawn in place of the built-in glyph.
    let (mut bare, bare_id) = decorated_compositor();
    assert!(bare.set_window_title(bare_id, "Documents"));
    bare.composite();

    let (mut glyphed, id) = decorated_compositor();
    assert!(glyphed.set_window_title(id, "Documents"));
    let side = glyphed
        .window_title_icon_side(id)
        .expect("a decorated window reports its slot side");
    assert!(side > 0);
    assert!(glyphed.set_window_identity(id, IconKind::AppBundle, None));
    glyphed.composite();
    assert_ne!(
        bare.frame(),
        glyphed.frame(),
        "an identity with no artwork still draws its built-in glyph"
    );

    let (mut arted, other) = decorated_compositor();
    assert!(arted.set_window_title(other, "Documents"));
    assert!(arted.set_window_identity(other, IconKind::AppBundle, Some(opaque(side, side, GREEN))));
    arted.composite();
    assert_ne!(
        glyphed.frame(),
        arted.frame(),
        "the owner's artwork replaces the glyph"
    );
}

#[test]
fn installing_identity_artwork_hands_the_bar_its_hue() {
    // The band's wash is the application's own colour, so it is resolved from
    // the artwork once here — where the pixels change — rather than re-read on
    // every repaint.
    let (mut c, id) = decorated_compositor();
    let side = c.window_title_icon_side(id).expect("decorated");
    let bar = |c: &Compositor| {
        c.window(id)
            .and_then(crate::window::Window::frame)
            .map(WindowFrame::title_bar)
            .and_then(tairix_controls::TitleBar::identity_hue)
    };

    assert_eq!(bar(&c), None, "a bar starts with no hue");
    assert!(c.set_window_identity(id, IconKind::AppBundle, None));
    assert_eq!(bar(&c), None, "and a built-in glyph lends none");

    assert!(c.set_window_identity(id, IconKind::AppBundle, Some(opaque(side, side, GREEN))));
    let hue = bar(&c).expect("coloured artwork lends its hue");
    assert!(
        hue.g > hue.r && hue.g > hue.b,
        "the green artwork's own colour, not an average: {hue:?}"
    );

    // Greyscale artwork has no colour to lend, so the bar goes back to plain
    // rather than keeping the last window's hue.
    let grey = opaque(side, side, Color::rgb(120, 120, 120));
    assert!(c.set_window_identity(id, IconKind::AppBundle, Some(grey)));
    assert_eq!(bar(&c), None);
}

#[test]
fn setting_an_identity_evicts_only_that_windows_chrome() {
    let (mut c, first) = decorated_compositor();
    let second = c.add_window(Point::new(120, 120), opaque(60, 40, RED));
    assert!(c.set_window_frame(second, WindowFrame::new(decorated())));
    c.composite();
    assert!(c.chrome_resident(first));
    assert!(c.chrome_resident(second));

    assert!(c.set_window_identity(second, IconKind::AppBundle, None));
    assert!(
        c.chrome_resident(first),
        "the sibling window's furniture is still valid"
    );
    assert!(!c.chrome_resident(second));
}

#[test]
fn the_light_theme_draws_the_furniture_chrome() {
    let (mut c, id) = decorated_compositor();
    assert!(c.set_theme(Theme::light()));
    let bounds = c.window(id).unwrap().bounds();
    let client = c.window_client_rect(id).unwrap();
    let palette = *c.theme().palette();
    let band = palette.title_band.to_array();
    let desktop = palette.desktop.to_array();
    c.composite();

    // The light theme paints its own rim and title band, distinct from the
    // desktop background.
    let (rim_x, rim_y) = (
        u32::try_from(centre(bounds).x).unwrap(),
        u32::try_from(bounds.top()).unwrap(),
    );
    let rim_color = bevelled(
        palette.frame,
        palette.bevel_light,
        local_to(bounds, rim_x, rim_y),
    );
    assert_eq!(frame_pixel(&c, rim_x, rim_y), rim_color);
    assert_ne!(rim_color, desktop);
    let by = u32::try_from(client.top() - 2).unwrap();
    let cx = u32::try_from(client.left() + 2).unwrap();
    assert_eq!(frame_pixel(&c, cx, by), band);
    // The client still shows its content.
    let cc = centre(client);
    assert_eq!(
        frame_pixel(
            &c,
            u32::try_from(cc.x).unwrap(),
            u32::try_from(cc.y).unwrap()
        ),
        [255, 0, 0, 255]
    );
}

#[test]
fn reduced_motion_renders_furniture_identically() {
    // The furniture is animation-free, so a reduced-motion theme must produce
    // the exact same pixels as the full-motion theme (reduced-motion correct
    // by construction).
    let (mut full, _) = decorated_compositor();
    full.composite();

    let (mut reduced, _) = decorated_compositor();
    assert!(
        !reduced.set_theme(with_reduced_motion(&Theme::dark())),
        "a theme drawn alike is taken without marking anything"
    );
    assert!(reduced.theme().motion().reduced_motion());
    reduced.composite();

    assert_eq!(full.frame(), reduced.frame());
}

#[test]
fn a_theme_changing_only_its_motion_recomposes_nothing() {
    let (mut c, _) = decorated_compositor();
    let _ = c.composite();
    let epoch = c.chrome_epoch();
    assert!(!c.set_theme(with_reduced_motion(&Theme::dark())));
    assert!(c.composite().is_empty(), "no pixel is owed");
    assert_eq!(
        c.chrome_epoch(),
        epoch,
        "nothing placed against the look is stale"
    );
    assert!(
        c.set_theme(Theme::light()),
        "a theme drawn otherwise still is"
    );
}

#[test]
fn high_contrast_thickens_the_furniture_glyphs() {
    // High contrast keeps the same palette but thickens the command-glyph and
    // grip strokes, so the rendered furniture differs from normal contrast.
    let (mut normal, _) = decorated_compositor();
    normal.composite();

    let (mut heavy, id) = decorated_compositor();
    assert!(heavy.set_theme(with_contrast(&Theme::dark(), Contrast::High)));
    heavy.composite();

    assert_ne!(
        normal.frame(),
        heavy.frame(),
        "high contrast changes the glyph rendering"
    );

    // The chrome is still correct: the rim is drawn, lit from above.
    let bounds = heavy.window(id).unwrap().bounds();
    let rim = Point::new(centre(bounds).x, bounds.top());
    let (rim_x, rim_y) = (u32::try_from(rim.x).unwrap(), u32::try_from(rim.y).unwrap());
    let palette = *heavy.theme().palette();
    assert_eq!(
        frame_pixel(&heavy, rim_x, rim_y),
        bevelled(
            palette.frame,
            palette.bevel_light,
            local_to(bounds, rim_x, rim_y)
        )
    );
}

// ---- server-side window decorations (Stage C input) ------------------

use crate::PointerTarget;
use tairix_controls::{FurniturePart, ResizeEdge};

/// The mid-height of the title band of decorated window `id`, in screen
/// coordinates — a y that lands inside the title bar (above the client).
fn title_y(c: &Compositor, id: WindowId) -> i32 {
    let bounds = c.window(id).unwrap().bounds();
    let client = c.window_client_rect(id).unwrap();
    i32::midpoint(bounds.top(), client.top())
}

/// The first screen point on the title band (scanning left→right at
/// [`title_y`]) whose [`Compositor::frame_hit`] satisfies `pred`.
fn scan_title(c: &Compositor, id: WindowId, pred: impl Fn(FurniturePart) -> bool) -> Option<Point> {
    let bounds = c.window(id).unwrap().bounds();
    let y = title_y(c, id);
    (bounds.left()..bounds.right()).find_map(|x| {
        let point = Point::new(x, y);
        match c.frame_hit(id, point) {
            Some(part) if pred(part) => Some(point),
            _ => None,
        }
    })
}

/// The outward half of a straddling grab band is reachable, and stacking
/// order decides between it and a window's own pixels: it exists so an edge
/// stays easy to hit without eating into the client, not so a window behind
/// can take presses from one in front.
#[test]
fn pointer_target_resolves_a_grab_band_against_the_stack_it_is_in() {
    let (mut c, id) = decorated_compositor();
    let bounds = c.window(id).unwrap().bounds();
    let mid_y = i32::midpoint(bounds.top(), bounds.bottom());
    let just_outside = Point::new(bounds.left() - 1, mid_y);

    assert_eq!(c.window_at(just_outside), None, "nothing is drawn there");
    assert_eq!(
        c.pointer_target(just_outside),
        Some(PointerTarget::ResizeBand(id, ResizeEdge::Left)),
        "the band reaches out over the bare desktop"
    );
    assert_eq!(
        c.pointer_target(Point::new(bounds.left() - 64, mid_y)),
        None,
        "and no further than the band"
    );
    assert_eq!(
        c.pointer_target(Point::new(bounds.left() + 1, mid_y)),
        Some(PointerTarget::Window(id)),
        "inside its own rectangle the window claims the point"
    );

    // A second window drawn over that column: its pixels are what the
    // pointer is on, so the band behind it loses.
    let over = c.add_window(
        Point::new(bounds.left() - 30, bounds.top()),
        opaque(40, 100, BLUE),
    );
    assert_eq!(
        c.pointer_target(just_outside),
        Some(PointerTarget::Window(over)),
        "a band never takes a press from pixels drawn in front of it"
    );

    // Raising the resizable window puts its band in front of those pixels,
    // which is what keeps an overlapping window's edge grabbable.
    c.raise(id);
    assert_eq!(
        c.pointer_target(just_outside),
        Some(PointerTarget::ResizeBand(id, ResizeEdge::Left)),
        "the front window's band outranks the window behind it"
    );

    // A fixed-size window has no band at all.
    let (mut fixed_c, fixed) = decorated_compositor();
    assert!(fixed_c.set_window_frame(
        fixed,
        WindowFrame::new(tairix_controls::WindowFurnitureState {
            resizable: false,
            ..decorated()
        })
    ));
    assert_eq!(fixed_c.pointer_target(just_outside), None);
}

#[test]
fn frame_hit_classifies_furniture_and_never_the_client() {
    let (c, id) = decorated_compositor();
    let bounds = c.window(id).unwrap().bounds();
    let client = c.window_client_rect(id).unwrap();

    // A client interior point is the client; the bottom-right corner is a
    // resize edge on a resizable window, and so is a point just *outside* it
    // — the band straddles the edge. Clear of the band it is outside again.
    assert_eq!(c.frame_hit(id, centre(client)), Some(FurniturePart::Client));
    assert_eq!(
        c.frame_hit(id, Point::new(bounds.right() - 1, bounds.bottom() - 1)),
        Some(FurniturePart::ResizeEdge(ResizeEdge::BottomRight))
    );
    assert_eq!(
        c.frame_hit(id, Point::new(bounds.right() + 1, bounds.bottom() + 1)),
        Some(FurniturePart::ResizeEdge(ResizeEdge::BottomRight)),
        "the outward half of the corner band is reachable"
    );
    assert_eq!(
        c.frame_hit(id, Point::new(bounds.right() + 64, bounds.bottom() + 64)),
        Some(FurniturePart::Outside)
    );

    // The title band carries both a draggable region and command controls, and
    // no point on it ever classifies as the client — the frame hit map keeps
    // furniture strictly separate from the application surface.
    assert!(
        scan_title(&c, id, |p| matches!(p, FurniturePart::TitleBar)).is_some(),
        "the title bar has a draggable region"
    );
    assert!(
        scan_title(&c, id, |p| matches!(p, FurniturePart::WindowControl(_))).is_some(),
        "the title bar has command controls"
    );
    let y = title_y(&c, id);
    for x in bounds.left()..bounds.right() {
        assert_ne!(
            c.frame_hit(id, Point::new(x, y)),
            Some(FurniturePart::Client),
            "no point on the title band is the client"
        );
    }

    // An unknown window has no frame hit map (fail closed).
    assert_eq!(c.frame_hit(WindowId(9_999), centre(client)), None);
}

#[test]
fn a_title_bar_drag_moves_the_window() {
    let (mut c, id) = decorated_compositor();
    let mut router = InputRouter::new();
    let start = c.window(id).unwrap().origin();
    let drag = scan_title(&c, id, |p| matches!(p, FurniturePart::TitleBar)).expect("drag region");

    router.handle(moved(drag.x, drag.y), &mut c, T0);
    assert_eq!(
        router.handle(press_primary(), &mut c, T0),
        InputResponse::FurniturePressed { window: id }
    );
    assert!(router.is_moving(), "a title-bar press begins a move-grab");

    // Motion drags the window's outer origin; the press is never the client's.
    let response = router.handle(moved(drag.x + 15, drag.y + 10), &mut c, T0);
    assert!(matches!(response, InputResponse::Moved { window, .. } if window == id));
    assert_eq!(
        c.window(id).unwrap().origin(),
        Point::new(start.x + 15, start.y + 10)
    );

    assert_eq!(
        router.handle(release_primary(), &mut c, T0),
        InputResponse::MoveEnded { window: id }
    );
    assert!(!router.is_moving());
}

// ---- double-clicking a title bar toggles the window's size --------------

/// One whole click of the primary button at `at`, delivered at the clock
/// reading `at_ns`, returning the *press*'s response — which is where a
/// completed pair is decided.
fn click_at(router: &mut InputRouter, c: &mut Compositor, at: Point, at_ns: u64) -> InputResponse {
    router.handle(moved(at.x, at.y), c, at_ns);
    let response = router.handle(press_primary(), c, at_ns);
    router.handle(release_primary(), c, at_ns);
    response
}

fn title_point(c: &Compositor, id: WindowId) -> Point {
    scan_title(c, id, |p| matches!(p, FurniturePart::TitleBar)).expect("a title-bar point")
}

#[test]
fn two_quick_presses_on_a_title_bar_ask_to_toggle_the_size() {
    let (mut c, id) = decorated_compositor();
    let mut router = InputRouter::new();
    let bar = title_point(&c, id);

    let half = c.double_click().saturating_total_nanos() / 2;
    assert_eq!(
        click_at(&mut router, &mut c, bar, 1_000),
        InputResponse::FurniturePressed { window: id },
        "the first press is the move gesture it has always been"
    );
    assert_eq!(
        click_at(&mut router, &mut c, bar, 1_000 + half),
        InputResponse::WindowControl {
            window: id,
            control: WindowControlKind::SizeToggle,
        },
        "the second asks for the size toggle instead"
    );
    assert!(
        !router.is_moving(),
        "the toggle starts no move-grab, so the window cannot drift under it"
    );
}

#[test]
fn two_slow_presses_on_a_title_bar_are_two_separate_moves() {
    let (mut c, id) = decorated_compositor();
    let mut router = InputRouter::new();
    let bar = title_point(&c, id);

    assert_eq!(
        click_at(&mut router, &mut c, bar, 0),
        InputResponse::FurniturePressed { window: id }
    );
    let past = c.double_click().saturating_total_nanos() + 1;
    assert_eq!(
        click_at(&mut router, &mut c, bar, past),
        InputResponse::FurniturePressed { window: id },
        "past the window the second press is a fresh gesture"
    );
}

/// The title bars pair presses under the interval the seat holds, so the one
/// the user chose reaches the window manager too.
#[test]
fn a_title_bar_pairs_presses_under_the_seats_own_interval() {
    let (mut c, id) = decorated_compositor();
    c.set_double_click(tairix_abi::time::Duration64::from_millis(200));
    let mut router = InputRouter::new();
    let bar = title_point(&c, id);
    assert_eq!(
        click_at(&mut router, &mut c, bar, 0),
        InputResponse::FurniturePressed { window: id }
    );
    assert_eq!(
        click_at(&mut router, &mut c, bar, 300_000_000),
        InputResponse::FurniturePressed { window: id },
        "300 ms is past a 200 ms interval"
    );
    assert_eq!(
        click_at(&mut router, &mut c, bar, 450_000_000),
        InputResponse::WindowControl {
            window: id,
            control: WindowControlKind::SizeToggle,
        }
    );
}

#[test]
fn presses_on_two_windows_title_bars_never_pair() {
    let mut c = new_compositor(mode(320, 400), BLUE).expect("compositor");
    let first = c.add_window(Point::new(20, 20), opaque(240, 100, RED));
    assert!(c.set_window_frame(first, WindowFrame::new(decorated())));
    let second = c.add_window(Point::new(20, 220), opaque(240, 100, GREEN));
    assert!(c.set_window_frame(second, WindowFrame::new(decorated())));
    let mut router = InputRouter::new();

    let one = title_point(&c, first);
    let two = title_point(&c, second);
    assert_eq!(
        click_at(&mut router, &mut c, one, 0),
        InputResponse::FurniturePressed { window: first }
    );
    assert_eq!(
        click_at(&mut router, &mut c, two, 1),
        InputResponse::FurniturePressed { window: second },
        "a press on another window's bar is a different subject, never a pair"
    );
}

#[test]
fn a_press_that_is_not_on_a_title_bar_breaks_a_pending_pair() {
    let (mut c, id) = decorated_compositor();
    let client = centre(c.window_client_rect(id).unwrap());
    let control =
        scan_title(&c, id, |p| matches!(p, FurniturePart::WindowControl(_))).expect("a control");
    let bounds = c.window(id).unwrap().bounds();
    let edge = Point::new(bounds.left(), i32::midpoint(bounds.top(), bounds.bottom()));

    // Each intervening press lands somewhere that is *not* a title bar, so a
    // click through it and back onto the bar is never one gesture.
    for (name, between) in [("client", client), ("control", control), ("edge", edge)] {
        let mut router = InputRouter::new();
        let bar = title_point(&c, id);
        assert_eq!(
            click_at(&mut router, &mut c, bar, 0),
            InputResponse::FurniturePressed { window: id }
        );
        click_at(&mut router, &mut c, between, 1);
        assert_eq!(
            click_at(&mut router, &mut c, bar, 2),
            InputResponse::FurniturePressed { window: id },
            "a press on the {name} in between must break the pair"
        );
    }
}

#[test]
fn a_double_click_on_a_window_that_cannot_maximize_changes_nothing() {
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let id = c.add_window(Point::new(20, 20), opaque(240, 150, RED));
    let fixed = WindowFurnitureState {
        resizable: false,
        ..decorated()
    };
    assert!(c.set_window_frame(id, WindowFrame::new(fixed)));
    let mut router = InputRouter::new();
    let bar = title_point(&c, id);
    let before = c.window(id).unwrap().bounds();

    click_at(&mut router, &mut c, bar, 0);
    assert_eq!(
        click_at(&mut router, &mut c, bar, 1),
        InputResponse::WindowControl {
            window: id,
            control: WindowControlKind::SizeToggle,
        },
        "the gesture is the router's to report either way"
    );
    // ...and the size request itself fails closed on a window that cannot be
    // resized, so nothing on screen moved.
    assert_eq!(c.toggle_window_size(id, c.screen_rect()), None);
    assert_eq!(c.window(id).unwrap().bounds(), before);
}

#[test]
fn a_title_bar_double_click_keys_on_the_whole_window_id() {
    // The router keys the pair on the window id, which the shared rule
    // compares as a whole `u64`; two ids are two subjects.
    let mut tracker = DoubleClickTracker::new();
    let interval = tairix_abi::desktop::DOUBLE_CLICK_DEFAULT;
    assert_eq!(
        tracker.register(0, WindowId(1).0, PointerButton::Primary, interval),
        ClickKind::Single
    );
    assert_eq!(
        tracker.register(1, WindowId(1).0, PointerButton::Primary, interval),
        ClickKind::Double
    );
}

fn release_secondary() -> InputEvent {
    InputEvent::PointerReleased {
        button: PointerButton::Secondary,
    }
}

#[test]
fn a_secondary_title_bar_drag_moves_the_window_without_restacking_it() {
    let (mut c, lower) = decorated_compositor();
    let upper = c.add_window(Point::new(120, 120), opaque(80, 60, BLUE));
    assert!(c.set_window_frame(upper, WindowFrame::new(decorated())));
    let mut router = InputRouter::new();

    let drag = scan_title(&c, lower, |p| matches!(p, FurniturePart::TitleBar)).expect("drag");
    let origin = c.window(lower).map(super::window::Window::origin);
    router.handle(moved(drag.x, drag.y), &mut c, T0);
    assert_eq!(
        router.handle(press_secondary(), &mut c, T0),
        InputResponse::FurniturePressed { window: lower }
    );
    // The gesture drags and focuses, but `upper` is still the top of the
    // stack: that is the whole difference from the primary drag.
    assert!(router.is_moving());
    assert_eq!(router.focused(), Some(lower));
    assert_eq!(c.window_at(Point::new(150, 150)), Some(upper));

    let moved_to = router.handle(moved(drag.x + 12, drag.y + 7), &mut c, T0);
    assert_eq!(
        moved_to,
        InputResponse::Moved {
            window: lower,
            origin: Point::new(
                origin.expect("origin").x + 12,
                origin.expect("origin").y + 7
            ),
        }
    );
    // A primary release belongs to no gesture here and must not end this one.
    assert_eq!(
        router.handle(release_primary(), &mut c, T0),
        InputResponse::Ignored
    );
    assert!(router.is_moving());
    assert_eq!(
        router.handle(release_secondary(), &mut c, T0),
        InputResponse::MoveEnded { window: lower }
    );
    assert!(!router.is_moving());
    assert_eq!(c.window_at(Point::new(150, 150)), Some(upper));
}

#[test]
fn a_secondary_press_off_the_title_bar_still_raises() {
    let (mut c, lower) = decorated_compositor();
    // Placed clear of `lower`'s title band, so a press aimed at that band
    // resolves to `lower` and not to the window in front of it.
    let upper = c.add_window(Point::new(20, 120), opaque(200, 60, BLUE));
    assert!(c.set_window_frame(upper, WindowFrame::new(decorated())));
    let mut router = InputRouter::new();

    // A right-click on client content opens a context menu, which is a normal
    // activation: only the title-bar drag opts out of the raise.
    let client = c.window_client_rect(upper).expect("client");
    router.handle(moved(centre(client).x, centre(client).y), &mut c, T0);
    router.handle(press_secondary(), &mut c, T0);
    assert!(!router.is_moving());
    assert_eq!(c.window_at(centre(client)), Some(upper));
    assert!(matches!(
        router.handle(release_secondary(), &mut c, T0),
        InputResponse::ClientPointerReleased {
            window,
            button: PointerButton::Secondary,
            ..
        } if window == upper
    ));

    let drag = scan_title(&c, lower, |p| matches!(p, FurniturePart::TitleBar)).expect("drag");
    router.handle(moved(drag.x, drag.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    assert!(router.is_moving());
    // A secondary press arriving mid-drag changes nothing: the gesture holds
    // the pointer until the button that started it comes up.
    assert_eq!(
        router.handle(press_secondary(), &mut c, T0),
        InputResponse::Ignored
    );
    assert!(router.is_moving());
    assert_eq!(
        router.handle(release_primary(), &mut c, T0),
        InputResponse::Ignored,
        "a press that never travelled moved nothing"
    );
    assert!(!router.is_moving());
}

#[test]
fn the_router_holds_the_seats_modifiers_from_every_edge() {
    let mut c = new_compositor(mode(60, 60), BLUE).expect("compositor");
    let mut router = InputRouter::new();
    assert_eq!(router.modifiers(), Modifiers::default());

    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    // A bare modifier edge is the only report of a held modifier: no key
    // reaches a surface for it, and nothing on screen changes.
    assert_eq!(
        router.handle(
            InputEvent::ModifiersChanged { modifiers: shift },
            &mut c,
            T0
        ),
        InputResponse::Ignored
    );
    assert_eq!(router.modifiers(), shift);

    // A key event carries the set too, so the two sources agree.
    let ctrl = Modifiers {
        ctrl: true,
        ..Modifiers::default()
    };
    router.handle(
        InputEvent::KeyPressed {
            key: Key::Char('c'),
            modifiers: ctrl,
        },
        &mut c,
        T0,
    );
    assert_eq!(router.modifiers(), ctrl);
    router.handle(
        InputEvent::ModifiersChanged {
            modifiers: Modifiers::default(),
        },
        &mut c,
        T0,
    );
    assert_eq!(router.modifiers(), Modifiers::default());
}

#[test]
fn a_title_bar_drag_keeps_a_grabbable_patch_of_the_bar_on_screen() {
    // A window may hang off any edge — that is normal on a desktop — but never
    // so far that nothing is left to drag it back by.
    let (mut c, id) = decorated_compositor();
    let screen = c.screen_rect();
    let mut router = InputRouter::new();
    let drag = scan_title(&c, id, |p| matches!(p, FurniturePart::TitleBar)).expect("drag region");
    router.handle(moved(drag.x, drag.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);

    // The last pair is a pointer sample at the far end of the coordinate
    // space: the clamp must saturate rather than overflow into a window
    // parked somewhere impossible.
    for (dx, dy) in [
        (-4000, 0),
        (4000, 0),
        (0, -4000),
        (0, 4000),
        (i32::MIN / 2, i32::MAX / 2),
    ] {
        router.handle(moved(drag.x + dx, drag.y + dy), &mut c, T0);
        let surface = c.window_drag_surface(id).expect("decorated");
        assert!(
            surface.top() >= screen.top() && surface.bottom() <= screen.bottom(),
            "the whole band stays on screen along its height ({dx},{dy})"
        );
        let visible = Rect::new(
            surface.left().max(screen.left()),
            surface.top(),
            u32::try_from(surface.right().min(screen.right()) - surface.left().max(screen.left()))
                .unwrap_or(0),
            surface.height,
        );
        assert!(
            visible.width >= surface.height.min(surface.width),
            "a patch at least as wide as the band is tall is still reachable ({dx},{dy})"
        );
        let probe = Point::new(
            i32::midpoint(visible.left(), visible.right()),
            i32::midpoint(visible.top(), visible.bottom()),
        );
        assert_eq!(
            c.frame_hit(id, probe),
            Some(FurniturePart::TitleBar),
            "and a press there would move the window ({dx},{dy})"
        );
    }
}

#[test]
fn a_title_bar_drag_still_hangs_the_window_off_an_edge() {
    // The clamp bounds the extreme, it does not glue windows to the screen:
    // dragging a window part-way off an edge must still work.
    let (mut c, id) = decorated_compositor();
    let mut router = InputRouter::new();
    let drag = scan_title(&c, id, |p| matches!(p, FurniturePart::TitleBar)).expect("drag region");
    router.handle(moved(drag.x, drag.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    router.handle(moved(drag.x - 60, drag.y), &mut c, T0);

    let bounds = c.window(id).expect("window").bounds();
    assert!(
        bounds.left() < c.screen_rect().left(),
        "the window hangs off the leading edge"
    );
    assert_eq!(bounds.left(), 20 - 60, "by exactly the pointer delta");
}

/// A hover has to be able to end without the pointer moving. When the desktop's
/// seat hands the pointer to another surface — the bar the user just reached
/// for, a window raised over this one — the pointer is still at the very same
/// coordinates, so re-testing them would answer "still on the command" and
/// leave it lit, advertising a press that would no longer land on it.
#[test]
fn a_pointer_that_left_puts_out_a_command_it_never_moved_off() {
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let id = titled_window(&mut c, 10, 10, 180, "Documents");
    composite_checked(&mut c);
    let mut router = InputRouter::new();
    let close = command_rect(&c, id, WindowControlKind::Close);
    let over = inside(close);
    router.handle(moved(over.x, over.y), &mut c, T0);
    assert_eq!(composite_checked(&mut c).rects(), [close]);

    // The pointer has not moved: it is still inside the Close command.
    router.set_pointer_focus(PointerFocus::Left, &mut c);

    assert_eq!(
        composite_checked(&mut c).rects(),
        [close],
        "the command the pointer left, and nothing else"
    );
    // Told twice, nothing changes and nothing repaints.
    router.set_pointer_focus(PointerFocus::Left, &mut c);
    assert!(!c.has_damage());
}

/// And the pointer can arrive without moving — the surface above went away —
/// so an enter adopts the position it arrived at and lights the decoration
/// under it, with no motion event to have carried either fact.
#[test]
fn a_pointer_that_entered_lights_the_command_it_arrived_on() {
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let id = titled_window(&mut c, 10, 10, 180, "Documents");
    composite_checked(&mut c);
    let mut router = InputRouter::new();
    let close = command_rect(&c, id, WindowControlKind::Close);
    let over = inside(close);

    router.set_pointer_focus(PointerFocus::Entered { at: over }, &mut c);

    assert_eq!(router.pointer(), over, "the position was adopted");
    assert_eq!(
        composite_checked(&mut c).rects(),
        [close],
        "exactly the command it arrived on lit up"
    );
}

#[test]
fn hovering_a_window_command_lights_it_and_leaving_puts_it_out() {
    // Pointer motion over a decoration is the window manager's own: nothing
    // else can see it, so if the router does not hand it to the frame the
    // buttons never respond to the pointer at all.
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let id = titled_window(&mut c, 10, 10, 180, "Documents");
    composite_checked(&mut c);
    let mut router = InputRouter::new();

    let close = command_rect(&c, id, WindowControlKind::Close);
    let over = inside(close);
    assert_eq!(
        router.handle(moved(over.x, over.y), &mut c, T0),
        InputResponse::Ignored,
        "a hover over furniture is no client's"
    );
    assert_eq!(
        composite_checked(&mut c).rects(),
        [close],
        "exactly the command under the pointer lit up"
    );

    // Moving along the bar puts it out again, and costs only that control.
    let drag = title_layout(&c, id).drag;
    let away = Point::new(drag.left() + 1, i32::midpoint(drag.top(), drag.bottom()));
    router.handle(moved(away.x, away.y), &mut c, T0);
    assert_eq!(
        composite_checked(&mut c).rects(),
        [close],
        "the command the pointer left, and nothing else"
    );

    // And a sample that stays on the drag region costs nothing at all.
    router.handle(moved(away.x + 1, away.y), &mut c, T0);
    assert!(!c.has_damage());
    assert!(c.chrome_resident(id));
}

#[test]
fn a_hover_leaving_a_window_for_another_puts_the_first_one_out() {
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let first = titled_window(&mut c, 10, 10, 140, "first");
    let second = titled_window(&mut c, 170, 10, 140, "second");
    composite_checked(&mut c);
    let mut router = InputRouter::new();

    let lit = command_rect(&c, first, WindowControlKind::Close);
    let over = inside(lit);
    router.handle(moved(over.x, over.y), &mut c, T0);
    composite_checked(&mut c);

    let next = command_rect(&c, second, WindowControlKind::Close);
    let onto = inside(next);
    router.handle(moved(onto.x, onto.y), &mut c, T0);
    let region = composite_checked(&mut c);
    assert!(
        region.rects().contains(&lit) && region.rects().contains(&next),
        "the command left goes out as the one arrived at lights up"
    );
}

#[test]
fn a_resize_grab_resizes_the_window_from_the_corner() {
    let (mut c, id) = decorated_compositor();
    let mut router = InputRouter::new();
    let before = c.window(id).unwrap().bounds();
    let corner = Point::new(before.right() - 1, before.bottom() - 1);

    router.handle(moved(corner.x, corner.y), &mut c, T0);
    assert_eq!(
        router.handle(press_primary(), &mut c, T0),
        InputResponse::FurniturePressed { window: id }
    );
    assert!(
        router.resizing_edge().is_some(),
        "a corner press begins a resize-grab"
    );

    // Dragging out grows the window's outer bounds by the pointer delta.
    let response = router.handle(moved(corner.x + 40, corner.y + 30), &mut c, T0);
    assert!(matches!(response, InputResponse::Resized { window } if window == id));
    let grown = c.window(id).unwrap().bounds();
    assert_eq!(grown.width, before.width + 40);
    assert_eq!(grown.height, before.height + 30);

    assert_eq!(
        router.handle(release_primary(), &mut c, T0),
        InputResponse::ResizeEnded { window: id }
    );
    assert!(router.resizing_edge().is_none());
}

#[test]
fn a_resize_grab_clamps_where_the_title_bar_still_works_and_escape_restores() {
    let (mut c, id) = decorated_compositor();
    let mut router = InputRouter::new();
    let before = c.window(id).unwrap().bounds();
    let floor = min_outer(&c, id);
    let corner = Point::new(before.right() - 1, before.bottom() - 1);

    router.handle(moved(corner.x, corner.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);

    // Dragging far past the top-left cannot shrink the window below the floor.
    router.handle(moved(before.left(), before.top()), &mut c, T0);
    let shrunk = c.window(id).unwrap().bounds();
    assert!(shrunk.width < before.width && shrunk.height < before.height);
    assert_eq!((shrunk.width, shrunk.height), floor);

    // What the floor is *for*: at it the band still seats all four commands
    // side by side, inside the window, with a drag surface left between them.
    let layout = title_layout(&c, id);
    let mut previous = shrunk.left();
    for (kind, rect) in layout.controls().iter().copied() {
        assert!(
            rect.width > 0 && rect.left() >= previous && rect.right() <= shrunk.right(),
            "{kind:?} is seated inside the window and clear of the command before it"
        );
        previous = rect.right();
    }
    assert!(
        layout.drag.width > 0 && layout.drag.height > 0,
        "and the window can still be dragged by its title bar"
    );

    // Escape cancels the gesture and restores the exact pre-drag geometry.
    assert_eq!(
        router.handle(key_pressed(Key::Named(NamedKey::Escape)), &mut c, T0),
        InputResponse::ResizeEnded { window: id }
    );
    assert_eq!(c.window(id).unwrap().bounds(), before);
    assert!(router.resizing_edge().is_none());
}

#[test]
fn an_application_s_declared_minimum_raises_the_resize_floor() {
    // The application states the smallest client it can lay out at; below it
    // the app would either be squeezed into nonsense or fight the drag by
    // resizing itself back, which is the bounce this closes.
    let (mut c, id) = decorated_compositor();
    let furniture = min_outer(&c, id);
    let declared = (furniture.0 + 60, furniture.1 + 40);
    assert!(c.set_window_client_size_range(id, declared, (0, 0)));
    let raised = min_outer(&c, id);
    assert!(
        raised.0 > furniture.0 && raised.1 > furniture.1,
        "a minimum larger than the furniture's own raises the floor"
    );

    let mut router = InputRouter::new();
    let before = c.window(id).unwrap().bounds();
    let corner = Point::new(before.right() - 1, before.bottom() - 1);
    router.handle(moved(corner.x, corner.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    router.handle(moved(before.left(), before.top()), &mut c, T0);

    let shrunk = c.window(id).unwrap().bounds();
    assert_eq!((shrunk.width, shrunk.height), raised);
    let client = c.window_client_rect(id).expect("decorated");
    assert!(
        client.width >= declared.0 && client.height >= declared.1,
        "the client never shrinks below what its application declared"
    );
}

#[test]
fn a_declared_minimum_under_the_furniture_s_own_floor_cannot_lower_it() {
    // Both floors are real, and the furniture's holds even for an application
    // that asks for less: the title bar's commands must stay usable whatever
    // the application would settle for.
    let (mut c, id) = decorated_compositor();
    let furniture = min_outer(&c, id);
    assert!(c.set_window_client_size_range(id, (1, 1), (0, 0)));
    assert_eq!(min_outer(&c, id), furniture);

    assert!(
        !c.set_window_client_size_range(WindowId(9999), (200, 200), (0, 0)),
        "a range for a window the compositor does not know changes nothing"
    );
}

#[test]
fn an_application_s_declared_maximum_caps_the_resize_ceiling() {
    // The application states the largest client its content grows to; past
    // it the window is all dead margin, which is what a game of fixed cells
    // used to show when a drag could take its window to any size at all.
    let (mut c, id) = decorated_compositor();
    let before = c.window(id).expect("window").bounds();
    let declared = (before.width + 20, before.height + 12);
    assert!(c.set_window_client_size_range(id, (0, 0), declared));
    let bounds = c.window_resize_bounds(id).expect("decorated");
    let ceiling = (
        bounds.max_width.expect("a declared width ceiling"),
        bounds.max_height.expect("a declared height ceiling"),
    );
    assert!(
        ceiling.0 >= declared.0 && ceiling.1 >= declared.1,
        "the client ceiling reaches the app's own once the band is added"
    );

    let mut router = InputRouter::new();
    let corner = Point::new(before.right() - 1, before.bottom() - 1);
    router.handle(moved(corner.x, corner.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    // Dragging far past the ceiling stops at it rather than following.
    router.handle(moved(corner.x + 4000, corner.y + 4000), &mut c, T0);

    let grown = c.window(id).expect("window").bounds();
    assert_eq!((grown.width, grown.height), ceiling);
    assert_eq!(
        grown.origin, before.origin,
        "a bottom-right drag holds the top-left corner still at the ceiling"
    );
    let client = c.window_client_rect(id).expect("decorated");
    assert!(
        client.width <= declared.0 && client.height <= declared.1,
        "the client never grows past what its application declared"
    );
}

/// Cap `id`'s client height `extra` past where it starts, then drag its
/// bottom-right corner far below: the dragging router, and where it rests.
fn drag_under_a_ceiling(c: &mut Compositor, id: WindowId, extra: u32) -> (InputRouter, Point) {
    let before = c.window(id).expect("window").bounds();
    let client = c.window_client_rect(id).expect("decorated");
    assert!(c.set_window_client_size_range(id, (0, 0), (0, client.height + extra)));
    let mut router = InputRouter::new();
    let corner = Point::new(before.right() - 1, before.bottom() - 1);
    router.handle(moved(corner.x, corner.y), c, T0);
    router.handle(press_primary(), c, T0);
    let far = Point::new(corner.x, corner.y + 4000);
    router.handle(moved(far.x, far.y), c, T0);
    (router, far)
}

#[test]
fn a_ceiling_raised_mid_drag_binds_the_next_sample() {
    // A listing that grows taller as its window narrows raises its ceiling
    // while the drag runs; the drag must follow the range as it stands, not
    // the one it began under.
    let (mut c, id) = decorated_compositor();
    let (mut router, far) = drag_under_a_ceiling(&mut c, id, 10);
    let capped = c.window(id).expect("window").bounds().height;
    let client = c.window_client_rect(id).expect("decorated");
    assert!(c.set_window_client_size_range(id, (0, 0), (0, client.height + 50)));
    router.handle(moved(far.x, far.y + 1), &mut c, T0);
    assert_eq!(c.window(id).expect("window").bounds().height, capped + 50);
}

#[test]
fn a_restated_range_holds_the_drag_from_where_the_pointer_rests() {
    // The range can move without the pointer moving — the application
    // restates it after laying out the last sample — and the drag answers it
    // there and then rather than at the next sample or the release.
    let (mut c, id) = decorated_compositor();
    let (mut router, _) = drag_under_a_ceiling(&mut c, id, 10);
    let capped = c.window(id).expect("window").bounds();
    let client = c.window_client_rect(id).expect("decorated");

    assert!(c.set_window_client_size_range(id, (0, 0), (0, client.height + 50)));
    assert_eq!(
        router.restate_resize(&mut c),
        InputResponse::Resized { window: id }
    );
    let grown = c.window(id).expect("window").bounds();
    assert_eq!(
        grown.height,
        capped.height + 50,
        "raised: it follows the pointer"
    );
    assert_eq!(grown.origin, capped.origin);

    assert!(c.set_window_client_size_range(id, (0, 0), (0, client.height - 20)));
    assert_eq!(
        router.restate_resize(&mut c),
        InputResponse::Resized { window: id }
    );
    assert_eq!(
        c.window(id).expect("window").bounds().height,
        capped.height - 20,
        "lowered: it comes down at once"
    );
    assert_eq!(
        router.restate_resize(&mut c),
        InputResponse::Ignored,
        "a range that leaves the window where it is reports nothing"
    );
    assert_eq!(router.resizing(), Some(id), "the drag goes on");
}

#[test]
fn a_restated_range_with_no_drag_in_flight_is_not_the_router_s() {
    let (mut c, id) = decorated_compositor();
    let before = c.window(id).expect("window").bounds();
    let mut router = InputRouter::new();
    assert!(c.set_window_client_size_range(id, (0, 0), (0, 10)));
    assert_eq!(router.restate_resize(&mut c), InputResponse::Ignored);
    assert_eq!(c.window(id).expect("window").bounds(), before);
}

#[test]
fn escape_still_restores_the_start_after_a_restated_range_moved_the_drag() {
    let (mut c, id) = decorated_compositor();
    let before = c.window(id).expect("window").bounds();
    let (mut router, _) = drag_under_a_ceiling(&mut c, id, 10);
    let client = c.window_client_rect(id).expect("decorated");
    assert!(c.set_window_client_size_range(id, (0, 0), (0, client.height + 50)));
    router.restate_resize(&mut c);
    assert_eq!(
        router.handle(key_pressed(Key::Named(NamedKey::Escape)), &mut c, T0),
        InputResponse::ResizeEnded { window: id }
    );
    assert_eq!(c.window(id).expect("window").bounds(), before);
}

#[test]
fn a_ceiling_stops_a_left_edge_drag_without_moving_the_right_one_or_the_height() {
    // The un-grabbed edge anchors the result, so a ceiling reached on a
    // leftward drag holds the right edge exactly where it was — the same
    // rule the floor already follows. And only the dragged axis is held to
    // the bounds: a window its application sized outside them is its
    // application's choice, not something a sideways drag snaps.
    let (mut c, id) = decorated_compositor();
    let before = c.window(id).expect("window").bounds();
    let client = c.window_client_rect(id).expect("decorated");
    let declared = (before.width + 30, client.height - 10);
    assert!(c.set_window_client_size_range(id, (0, 0), declared));
    let bounds = c.window_resize_bounds(id).expect("decorated");
    let ceiling = bounds.max_width.expect("a declared width ceiling");
    assert!(
        bounds
            .max_height
            .is_some_and(|height| height < before.height && height > bounds.min_height),
        "the height ceiling must sit under the window and over its floor, or \
         this proves nothing about the un-dragged axis"
    );

    let mut router = InputRouter::new();
    let edge = Point::new(before.left(), centre(before).y);
    router.handle(moved(edge.x, edge.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    router.handle(moved(edge.x - 4000, edge.y), &mut c, T0);

    let grown = c.window(id).expect("window").bounds();
    assert_eq!(grown.width, ceiling);
    assert_eq!(grown.right(), before.right());
    assert_eq!(grown.height, before.height);
}

#[test]
fn maximize_grows_a_capped_window_only_as_far_as_it_is_useful() {
    // Filling the screen with an application's dead margin is a worse answer
    // than growing the window as far as its content reaches, so the size
    // toggle honours the ceiling — and restore still returns the window to
    // exactly the geometry it was maximized from.
    let (mut c, id) = decorated_compositor();
    let work_area = c.screen_rect();
    let before = c.window(id).expect("window").bounds();
    let declared = (before.width + 16, before.height + 8);
    assert!(c.set_window_client_size_range(id, (0, 0), declared));
    let bounds = c.window_resize_bounds(id).expect("decorated");
    assert!(
        bounds.max_width.expect("a ceiling") < work_area.width
            && bounds.max_height.expect("a ceiling") < work_area.height,
        "the ceiling is the smaller of the two, or this proves nothing"
    );

    let (state, _) = c.toggle_window_size(id, work_area).expect("maximizable");
    assert_eq!(state, tairix_controls::WindowSizeState::Maximized);
    let maximized = c.window(id).expect("window").bounds();
    assert_eq!(
        (maximized.width, maximized.height),
        (
            bounds.max_width.expect("a ceiling"),
            bounds.max_height.expect("a ceiling")
        )
    );
    assert_eq!(maximized.origin, work_area.origin);

    let (state, _) = c.toggle_window_size(id, work_area).expect("restorable");
    assert_eq!(state, tairix_controls::WindowSizeState::Restored);
    assert_eq!(c.window(id).expect("window").bounds(), before);
}

#[test]
fn a_window_that_declares_no_maximum_still_maximizes_to_the_work_area() {
    // The ceiling is opt-in: an application content at any size fills the
    // work area exactly as it did before there was a ceiling to declare.
    let (mut c, id) = decorated_compositor();
    let work_area = c.screen_rect();
    let bounds = c.window_resize_bounds(id).expect("decorated");
    assert_eq!((bounds.max_width, bounds.max_height), (None, None));

    c.toggle_window_size(id, work_area).expect("maximizable");
    assert_eq!(c.window(id).expect("window").bounds(), work_area);
}

#[test]
fn a_restated_range_holds_a_restored_window_at_its_top_left_corner() {
    // Content that shrank beneath the window: the ceiling its application
    // restates brings the window down to it, pinned where it stands, and a
    // window already inside the range is left exactly as it is.
    let (mut c, id) = decorated_compositor();
    let work_area = c.screen_rect();
    let before = c.window(id).expect("window").bounds();
    let client = c.window_client_rect(id).expect("decorated");
    let ceiling = (0, client.height - 30);
    assert!(c.set_window_client_size_range(id, (0, 0), ceiling));
    let (state, held) = c
        .hold_window_in_size_range(id, work_area)
        .expect("a window taller than its ceiling is held");
    assert_eq!(state, WindowSizeState::Restored);
    assert_eq!((held.width, held.height), (client.width, ceiling.1));
    let after = c.window(id).expect("window").bounds();
    assert_eq!(after.origin, before.origin, "the top-left corner stays put");
    assert_eq!(c.hold_window_in_size_range(id, work_area), None);

    // A floor holds it too, from the other side.
    let floor = (client.width + 20, 0);
    assert!(c.set_window_client_size_range(id, floor, (0, 0)));
    let (_, raised) = c
        .hold_window_in_size_range(id, work_area)
        .expect("a window narrower than its floor is held");
    assert_eq!(raised.width, floor.0);
}

#[test]
fn a_restated_ceiling_re_maximizes_a_maximized_window_and_binds_its_restore() {
    let (mut c, id) = decorated_compositor();
    let work_area = c.screen_rect();
    let restored = c.window_client_rect(id).expect("decorated");
    c.toggle_window_size(id, work_area).expect("maximizable");
    let ceiling = (0, restored.height - 40);
    assert!(c.set_window_client_size_range(id, (0, 0), ceiling));
    let (state, held) = c
        .hold_window_in_size_range(id, work_area)
        .expect("a maximized window over its ceiling is maximized afresh");
    assert_eq!(state, WindowSizeState::Maximized);
    assert_eq!(held.height, ceiling.1);
    assert_eq!(
        c.window(id).expect("window").bounds().origin,
        work_area.origin,
        "a maximized window stays at the work area's corner"
    );
    c.toggle_window_size(id, work_area).expect("restorable");
    assert_eq!(
        c.window_client_rect(id).expect("decorated").height,
        ceiling.1,
        "restoring cannot reopen the height the range closed"
    );
}

#[test]
fn a_smaller_desktop_refits_a_maximized_and_a_fullscreen_window_to_itself() {
    let (mut c, id) = decorated_compositor();
    let full = c.add_window(Point::new(0, 0), opaque(240, 150, GREEN));
    assert!(c.set_window_frame(full, WindowFrame::new(decorated())));
    let work_area = c.screen_rect();
    c.toggle_window_size(id, work_area).expect("maximizable");
    c.set_window_size_state(full, WindowSizeState::Fullscreen, work_area)
        .expect("fullscreen");

    assert!(c.set_desktop_size(256, 192));
    let smaller = c.screen_rect();
    let refit = c.refit_windows(smaller);

    assert_eq!(refit.len(), 2, "both windows changed size: {refit:?}");
    assert_eq!(c.window(full).expect("window").bounds(), smaller);
    let maximized = c.window(id).expect("window").bounds();
    assert!(smaller.contains(maximized.origin));
    assert!(maximized.right() <= smaller.right() && maximized.bottom() <= smaller.bottom());
    for (window, state, client) in refit {
        assert_eq!(c.window_client_rect(window), Some(client));
        assert_eq!(c.window(window).expect("window").size_state(), state);
    }
    assert!(
        c.refit_windows(smaller).is_empty(),
        "a second refit changes nothing"
    );
}

#[test]
fn a_restored_window_past_a_smaller_desktop_is_brought_back_within_it() {
    let (mut c, id) = decorated_compositor();
    assert!(c.move_window(id, Point::new(200, 150)));
    assert!(c.set_desktop_size(256, 192));
    let smaller = c.screen_rect();

    let refit = c.refit_windows(smaller);

    let bounds = c.window(id).expect("window").bounds();
    assert!(
        bounds.left() >= 0
            && bounds.top() >= 0
            && bounds.right() <= smaller.right()
            && bounds.bottom() <= smaller.bottom(),
        "{bounds:?} is not within {smaller:?}"
    );
    assert!(
        refit.is_empty(),
        "it fits, so it moved and its client is owed nothing"
    );

    // Narrower than the window, so it shrinks, and its client is told.
    assert!(c.set_desktop_size(160, 120));
    let narrow = c.screen_rect();
    let refit = c.refit_windows(narrow);
    let bounds = c.window(id).expect("window").bounds();
    assert!(
        bounds.right() <= narrow.right() && bounds.bottom() <= narrow.bottom(),
        "{bounds:?}"
    );
    assert_eq!(
        refit
            .iter()
            .map(|(window, ..)| *window)
            .collect::<alloc::vec::Vec<_>>(),
        [id]
    );
}

#[test]
fn a_maximized_windows_restore_geometry_is_held_within_a_smaller_desktop() {
    let (mut c, id) = decorated_compositor();
    assert!(c.move_window(id, Point::new(60, 60)));
    let work_area = c.screen_rect();
    c.toggle_window_size(id, work_area).expect("maximizable");
    assert!(c.set_desktop_size(256, 192));
    let smaller = c.screen_rect();
    let _ = c.refit_windows(smaller);

    c.toggle_window_size(id, smaller).expect("restorable");

    let restored = c.window(id).expect("window").bounds();
    assert!(
        restored.right() <= smaller.right() && restored.bottom() <= smaller.bottom(),
        "{restored:?} restored past {smaller:?}"
    );
}

#[test]
fn a_transient_left_off_a_smaller_desktop_is_brought_back_within_it_unresized() {
    let (mut c, id) = decorated_compositor();
    let dialog = c
        .add_transient_window(id, Point::new(240, 180), opaque(60, 40, GREEN))
        .expect("a transient of a live window");
    assert!(c.set_app_presented(dialog, true));
    assert!(c.set_desktop_size(160, 120));
    let smaller = c.screen_rect();
    let _ = c.refit_windows(smaller);

    let bounds = c.window(dialog).expect("window").bounds();
    assert_eq!((bounds.width, bounds.height), (60, 40), "never resized");
    assert!(
        smaller.contains(bounds.origin)
            && bounds.right() <= smaller.right()
            && bounds.bottom() <= smaller.bottom(),
        "{bounds:?} is out of reach on {smaller:?}"
    );
}

/// The bar stands outside the work area, and a refit onto that area leaves it
/// there: only a window of the user's is brought in.
#[test]
fn a_refit_moves_no_surface_the_embedder_placed_for_itself() {
    let (mut c, _) = decorated_compositor();
    let screen = c.screen_rect();
    let bar_at = Point::new(0, screen.bottom() - 40);
    let bar = c.add_window(bar_at, opaque(screen.width, 40, GREEN));
    let client = add_client_window(&mut c, bar_at, &opaque(60, 40, RED));
    let work_area = Rect::new(0, 0, screen.width, screen.height - 40);
    let placed = |c: &Compositor| {
        c.placements()
            .iter()
            .map(crate::Placement::id)
            .collect::<alloc::vec::Vec<_>>()
    };
    assert!(placed(&c).contains(&client) && !placed(&c).contains(&bar));

    let _ = c.refit_windows(work_area);

    assert_eq!(c.window(bar).expect("window").origin(), bar_at);
    assert_eq!(
        c.window(client).expect("window").bounds().bottom(),
        work_area.bottom()
    );
}

/// A trial of a smaller desktop that is reverted puts back what its refit
/// moved, and only that: a window the user moved meanwhile stays put.
#[test]
fn restoring_placements_undoes_a_refit_and_nothing_the_user_did_since() {
    let (mut c, shrunk) = decorated_compositor();
    let moved = add_client_window(&mut c, Point::new(150, 100), &opaque(120, 80, GREEN));
    let maximized = c.add_window(Point::new(10, 10), opaque(240, 150, BLUE));
    assert!(c.set_window_frame(maximized, WindowFrame::new(decorated())));
    let maximized_was = c.window(maximized).expect("window").bounds();
    let full = c.screen_rect();
    c.toggle_window_size(maximized, full).expect("maximizable");
    let before = c.placements();
    let shrunk_was = c.window(shrunk).expect("window").bounds();

    assert!(c.set_desktop_size(160, 120));
    let _ = c.refit_windows(c.screen_rect());
    let after = c.placements();
    assert!(c.move_window(moved, Point::new(5, 5)), "the user moves one");

    assert!(c.set_desktop_size(full.width, full.height));
    let _ = c.refit_windows(full);
    let _ = c.restore_placements(&before, &after, full);

    assert_eq!(c.window(shrunk).expect("window").bounds(), shrunk_was);
    assert_eq!(
        c.window(moved).expect("window").origin(),
        Point::new(5, 5),
        "what the user did stands"
    );
    c.toggle_window_size(maximized, full).expect("restorable");
    assert_eq!(
        c.window(maximized).expect("window").bounds(),
        maximized_was,
        "it restores to where it was before the trial, not the shrunk rectangle"
    );
}

#[test]
fn a_held_maximized_window_takes_exactly_what_a_fresh_maximize_would() {
    let (mut c, id) = decorated_compositor();
    let work_area = c.screen_rect();
    c.toggle_window_size(id, work_area).expect("maximizable");
    assert!(c.set_window_client_size_range(id, (work_area.width + 50, 0), (0, 0)));
    c.hold_window_in_size_range(id, work_area)
        .expect("a maximized window under its floor is maximized afresh");
    let held = c.window(id).expect("window").bounds();
    c.toggle_window_size(id, work_area).expect("restorable");
    c.toggle_window_size(id, work_area).expect("maximizable");
    assert_eq!(c.window(id).expect("window").bounds(), held);
}

#[test]
fn leaving_fullscreen_honours_a_range_restated_while_fullscreen() {
    let (mut c, id) = decorated_compositor();
    let work_area = c.screen_rect();
    let restored = c.window_client_rect(id).expect("decorated");
    c.set_window_size_state(id, WindowSizeState::Fullscreen, work_area)
        .expect("fullscreen");
    let ceiling = (0, restored.height - 40);
    assert!(c.set_window_client_size_range(id, (0, 0), ceiling));
    c.set_window_size_state(id, WindowSizeState::Restored, work_area)
        .expect("restorable");
    assert_eq!(
        c.window_client_rect(id).expect("decorated").height,
        ceiling.1,
        "restoring cannot reopen the height the range closed"
    );
}

#[test]
fn a_restated_floor_raises_a_window_no_further_than_the_work_area() {
    // A range is the application's to state; an outsize floor is not a way
    // to spread its window past the screen with no gesture of the user's.
    let (mut c, id) = decorated_compositor();
    let work_area = c.screen_rect();
    assert!(c.set_window_client_size_range(id, (u32::MAX / 2, u32::MAX / 2), (0, 0)));
    c.hold_window_in_size_range(id, work_area)
        .expect("a window below its floor is raised");
    let bounds = c.window(id).expect("window").bounds();
    assert!(
        bounds.width <= work_area.width && bounds.height <= work_area.height,
        "{bounds:?} spreads past the work area {work_area:?}"
    );
}

#[test]
fn a_fullscreen_or_fixed_window_is_not_held_to_a_range() {
    let (mut c, id) = decorated_compositor();
    let work_area = c.screen_rect();
    c.set_window_size_state(id, WindowSizeState::Fullscreen, work_area)
        .expect("fullscreen");
    let screen = c.window(id).expect("window").bounds();
    assert!(c.set_window_client_size_range(id, (0, 0), (40, 40)));
    assert_eq!(c.hold_window_in_size_range(id, work_area), None);
    assert_eq!(c.window(id).expect("window").bounds(), screen);

    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let fixed = c.add_window(Point::new(20, 20), opaque(240, 150, RED));
    let furniture = WindowFurnitureState {
        resizable: false,
        ..decorated()
    };
    assert!(c.set_window_frame(fixed, WindowFrame::new(furniture)));
    let before = c.window(fixed).expect("window").bounds();
    assert!(c.set_window_client_size_range(fixed, (0, 0), (40, 40)));
    assert_eq!(c.hold_window_in_size_range(fixed, work_area), None);
    assert_eq!(c.window(fixed).expect("window").bounds(), before);
}

#[test]
fn a_resize_grab_leaves_the_clients_own_pixels_alone() {
    // The window manager resizes the frame it draws on every motion of a
    // resize-grab, while the client is told its new size once, when the drag
    // settles. Reshaping the client's buffer under it would make every
    // present in between describe a geometry the compositor had already
    // discarded — a refusal an app cannot tell from a dead session — so the
    // frame is the window manager's and the pixels stay the client's.
    let (mut c, id) = decorated_compositor();
    present_full(&mut c, id, GREEN);
    let client = c.window(id).expect("window").client_size();
    let mut router = InputRouter::new();
    let outer = c.window(id).expect("window").bounds();
    let corner = Point::new(outer.right() - 1, outer.bottom() - 1);
    router.handle(moved(corner.x, corner.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);

    // Shrunk well inside the client, then grown past it again.
    for delta in [-40, -80, 20] {
        router.handle(moved(corner.x + delta, corner.y + delta), &mut c, T0);
        let window = c.window(id).expect("window");
        assert_ne!(
            window.client_size(),
            client,
            "the frame tracks the pointer, or this proves nothing"
        );
        assert_eq!(
            window.content_size(),
            Some(client),
            "the frame resized; the client's pixels did not"
        );
        assert!(
            (0..client.1)
                .all(|y| (0..client.0)
                    .all(|x| window.content_pixel(x, y) == Some(GREEN.premultiply()))),
            "not one client pixel is disturbed by a frame resize"
        );
    }
    assert_eq!(
        router.handle(release_primary(), &mut c, T0),
        InputResponse::ResizeEnded { window: id },
        "the drag settles, which is when the client is told its new size"
    );
}

#[test]
fn a_frame_grown_ahead_of_its_client_shows_its_plate_and_never_the_desktop() {
    // The defect this pins: a resize-grab grows the frame on the sample the
    // pointer moved, and the client's pixels only reach their new extent a
    // round trip later. Left uncovered, the strip between the two was the
    // desktop showing through the middle of a window — the frame tracking
    // the pointer while its interior visibly lagged behind it.
    let (mut c, id) = decorated_compositor();
    present_full(&mut c, id, GREEN);
    c.composite();
    let before = c.window_client_rect(id).expect("client rect");

    let outer = c.window(id).expect("window").bounds();
    assert!(c.resize_window(
        id,
        Rect::new(
            outer.left(),
            outer.top(),
            outer.width + 30,
            outer.height + 20
        ),
    ));
    c.composite();

    // What the client had not reached yet is the window's own plate, meeting
    // the decoration with no seam; what it had reached is still its pixels.
    // Nothing in between is the desktop.
    let plate = window_plate(&c);
    let client = c.window_client_rect(id).expect("client rect");
    for y in client.top()..client.bottom() {
        for x in client.left()..client.right() {
            if in_a_client_corner(&c, client, Point::new(x, y)) {
                continue;
            }
            let inside_old = x < before.right() && y < before.bottom();
            let want = if inside_old {
                [GREEN.r, GREEN.g, GREEN.b, 255]
            } else {
                plate
            };
            assert_eq!(
                frame_pixel(&c, x.cast_unsigned(), y.cast_unsigned()),
                want,
                "wrong client pixel at ({x}, {y})"
            );
        }
    }
}

#[test]
fn a_client_presenting_short_of_its_frame_leaves_no_gap_at_the_decoration() {
    // A client that rounds its own size down — a terminal snapping to whole
    // cells — presents a surface narrower and shorter than the client area
    // the frame reserves. The residue is the window's plate, so the content
    // still meets the decoration; it is never a strip of desktop inside the
    // frame.
    let (mut c, id) = decorated_compositor();
    let (client_w, client_h) = c.window(id).expect("window").client_size();
    let (short_w, short_h) = (client_w - 5, client_h - 3);
    let presented = present_sized(&mut c, id, (short_w, short_h), |surface, changed| {
        surface.fill(GREEN);
        changed.add(Rect::new(0, 0, short_w, short_h));
    });
    assert!(presented.is_some());
    c.composite();

    let client = c.window_client_rect(id).expect("client rect");
    assert_eq!(
        (client.width, client.height),
        (client_w, client_h),
        "a short present does not resize the frame around it"
    );
    let plate = window_plate(&c);
    for y in client.top()..client.bottom() {
        for x in client.left()..client.right() {
            if in_a_client_corner(&c, client, Point::new(x, y)) {
                continue;
            }
            let presented = x < client.left() + short_w.cast_signed()
                && y < client.top() + short_h.cast_signed();
            let want = if presented {
                [GREEN.r, GREEN.g, GREEN.b, 255]
            } else {
                plate
            };
            assert_eq!(
                frame_pixel(&c, x.cast_unsigned(), y.cast_unsigned()),
                want,
                "wrong client pixel at ({x}, {y})"
            );
        }
    }
}

#[test]
fn an_undecorated_window_has_no_plate_and_draws_only_what_it_presented() {
    // The plate is the frame's body. A bare surface — a popup, the taskbar —
    // is nothing but its client, so a short present leaves the desktop
    // showing rather than inventing a background nobody asked for.
    let mut c = new_compositor(mode(64, 64), BLUE).expect("compositor");
    let id = c.add_window(Point::new(8, 8), opaque(20, 20, GREEN));
    assert!(c.resize_window_client(id, 30, 30));
    c.composite();
    assert_eq!(
        frame_pixel(&c, 8 + 25, 8 + 25),
        [BLUE.r, BLUE.g, BLUE.b, 255],
        "an undecorated window draws nothing where it has no pixels"
    );
}

#[test]
fn a_present_at_a_new_size_re_establishes_the_buffer_and_repaints_the_client() {
    let mut c = new_compositor(mode(64, 64), BLUE).expect("compositor");
    let id = add_client_window(&mut c, Point::new(4, 4), &opaque(8, 8, RED));
    c.composite();
    // The resize has settled: the frame reserves the new client size and the
    // client re-renders at it.
    assert!(c.resize_window_client(id, 12, 12));
    c.composite();
    let client = c.window_client_rect(id).expect("client");
    assert_eq!(client, Rect::new(4, 4, 12, 12));

    let blank = present_sized(&mut c, id, (12, 12), |surface, _changed| {
        surface.pixels().iter().all(|p| *p == Pixel::TRANSPARENT)
    });
    assert_eq!(
        blank,
        Some(true),
        "a buffer established for a new size carries nothing over"
    );
    assert_eq!(
        composite_checked(&mut c).rects(),
        &[client],
        "every client pixel now comes from the fresh buffer, so the empty \
         rectangle the conversion reported cannot be taken at face value"
    );
    assert_eq!(
        c.window(id).expect("window").client_size(),
        (12, 12),
        "the frame and the buffer agree once the resize has settled"
    );
}

#[test]
fn a_command_control_click_emits_its_typed_action() {
    let (mut c, id) = decorated_compositor();
    let mut router = InputRouter::new();
    let control =
        scan_title(&c, id, |p| matches!(p, FurniturePart::WindowControl(_))).expect("a control");
    let kind = match c.frame_hit(id, control) {
        Some(FurniturePart::WindowControl(kind)) => kind,
        other => panic!("expected a control, found {other:?}"),
    };

    router.handle(moved(control.x, control.y), &mut c, T0);
    assert_eq!(
        router.handle(press_primary(), &mut c, T0),
        InputResponse::FurniturePressed { window: id }
    );
    // Releasing over the same control completes the click (a click activates on
    // release), emitting the typed command — never delivered to the client.
    assert_eq!(
        router.handle(release_primary(), &mut c, T0),
        InputResponse::WindowControl {
            window: id,
            control: kind,
        }
    );
}

#[test]
fn a_secondary_press_on_a_command_control_reports_the_alternate_gesture() {
    let (mut c, id) = decorated_compositor();
    let mut router = InputRouter::new();
    let control =
        scan_title(&c, id, |p| matches!(p, FurniturePart::WindowControl(_))).expect("a control");
    let kind = match c.frame_hit(id, control) {
        Some(FurniturePart::WindowControl(kind)) => kind,
        other => panic!("expected a control, found {other:?}"),
    };
    let bounds = c.window(id).expect("window").bounds();

    router.handle(moved(control.x, control.y), &mut c, T0);
    assert_eq!(
        router.handle(press_secondary(), &mut c, T0),
        InputResponse::WindowControlAlternate {
            window: id,
            control: kind,
        }
    );
    // The window is raised and focused as any secondary press does, but its
    // geometry and size state are untouched: no command ran.
    assert_eq!(router.focused(), Some(id));
    assert_eq!(c.window(id).expect("window").bounds(), bounds);
    assert_eq!(
        c.window(id).expect("window").size_state(),
        WindowSizeState::Restored
    );
    // A following primary click on the same control still means the command.
    router.handle(press_primary(), &mut c, T0);
    assert_eq!(
        router.handle(release_primary(), &mut c, T0),
        InputResponse::WindowControl {
            window: id,
            control: kind,
        }
    );
}

#[test]
fn a_secondary_press_elsewhere_on_the_frame_is_still_consumed() {
    let (mut c, id) = decorated_compositor();
    let mut router = InputRouter::new();
    let drag = scan_title(&c, id, |p| matches!(p, FurniturePart::TitleBar)).expect("a title band");

    router.handle(moved(drag.x, drag.y), &mut c, T0);
    assert_eq!(
        router.handle(press_secondary(), &mut c, T0),
        InputResponse::FurniturePressed { window: id }
    );
}

#[test]
fn the_keyboard_reaches_the_command_controls() {
    let (mut c, id) = decorated_compositor();
    let mut router = InputRouter::new();
    let control =
        scan_title(&c, id, |p| matches!(p, FurniturePart::WindowControl(_))).expect("a control");

    // A control press hands the frame furniture the keyboard.
    router.handle(moved(control.x, control.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    router.handle(release_primary(), &mut c, T0);

    // The arrow keys move focus between the controls and Enter activates the
    // focused one, so the group is fully usable without a pointer.
    assert_eq!(
        router.handle(key_pressed(Key::Named(NamedKey::Right)), &mut c, T0),
        InputResponse::Ignored,
        "the arrow moves furniture focus and is consumed, not sent to the client"
    );
    let response = router.handle(key_pressed(Key::Named(NamedKey::Enter)), &mut c, T0);
    assert!(matches!(
        response,
        InputResponse::WindowControl { window, .. } if window == id
    ));
}

/// A control pressed to close its window leaves no window after it with its keys
/// in its title bar: a program's next window is typed in as it opens.
#[test]
fn a_window_opened_after_one_is_closed_from_its_title_bar_is_typed_in() {
    let (mut c, id) = decorated_compositor();
    let mut router = InputRouter::new();
    let control =
        scan_title(&c, id, |p| matches!(p, FurniturePart::WindowControl(_))).expect("a control");
    router.handle(moved(control.x, control.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    router.handle(release_primary(), &mut c, T0);
    assert!(c.remove(id));

    let next = add_client_window(&mut c, Point::new(20, 20), &opaque(240, 150, RED));
    assert!(c.set_window_frame(next, WindowFrame::new(decorated())));
    assert!(router.focus(next, &c));
    let typed = router.handle(key_pressed(Key::Char('a')), &mut c, T0);
    assert!(
        matches!(typed, InputResponse::Key { window, .. } if window == next),
        "{typed:?}"
    );
}

#[test]
fn a_client_press_returns_the_keyboard_to_the_client() {
    let (mut c, id) = decorated_compositor();
    let mut router = InputRouter::new();
    let control =
        scan_title(&c, id, |p| matches!(p, FurniturePart::WindowControl(_))).expect("a control");
    let client_point = centre(c.window_client_rect(id).unwrap());

    // Take furniture keyboard focus via a control, then press the client.
    router.handle(moved(control.x, control.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    router.handle(release_primary(), &mut c, T0);
    router.handle(moved(client_point.x, client_point.y), &mut c, T0);
    assert!(matches!(
        router.handle(press_primary(), &mut c, T0),
        InputResponse::Activated { window, .. } if window == id
    ));

    // Keys now reach the client again — the furniture released the keyboard.
    assert!(matches!(
        router.handle(key_pressed(Key::Char('x')), &mut c, T0),
        InputResponse::Key { window, .. } if window == id
    ));
}

#[test]
fn a_resizable_windows_client_matches_a_fixed_windows_client() {
    // The furniture band no longer widens for a resizable window: its client
    // is exactly the size a fixed-size window's would be for the same outer
    // bounds, so a resizable app's content is never shrunk to make room for a
    // grab border it does not visibly draw.
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let resizable = c.add_window(Point::new(20, 20), opaque(240, 150, RED));
    assert!(c.set_window_frame(resizable, WindowFrame::new(decorated())));

    let mut fixed_furniture = decorated();
    fixed_furniture.resizable = false;
    let fixed = c.add_window(Point::new(20, 20), opaque(240, 150, RED));
    assert!(c.set_window_frame(fixed, WindowFrame::new(fixed_furniture)));

    assert_eq!(
        c.window(resizable).unwrap().bounds(),
        c.window(fixed).unwrap().bounds(),
        "same outer geometry in, same outer geometry out"
    );
    assert_eq!(
        c.window_client_rect(resizable),
        c.window_client_rect(fixed),
        "a resizable window wastes no extra client space on a grab border"
    );
}

// ---- server-side window decorations (Stage D lifecycle) --------------

#[test]
fn put_to_back_sends_a_window_to_the_bottom_of_the_stack() {
    let mut c = new_compositor(mode(200, 200), BLUE).expect("compositor");
    let back = c.add_window(Point::new(0, 0), opaque(120, 120, RED));
    let front = c.add_window(Point::new(60, 60), opaque(120, 120, RED));
    // The overlap belongs to the most-recently-added (topmost) window.
    let overlap = Point::new(80, 80);
    assert_eq!(c.window_at(overlap), Some(front));

    // Lowering the front window puts it under the other one.
    assert!(c.lower(front));
    assert_eq!(c.window_at(overlap), Some(back));

    // Lowering the now-bottom window again is a no-op that still succeeds
    // (it stays at the back); an unknown id is refused.
    assert!(c.lower(front));
    assert_eq!(c.window_at(overlap), Some(back));
    assert!(!c.lower(WindowId(9_999)));
}

#[test]
fn maximize_and_restore_toggles_size_state_and_geometry() {
    let (mut c, id) = decorated_compositor();
    let work_area = c.screen_rect();
    let restored_bounds = c.window(id).unwrap().bounds();
    assert_eq!(
        c.window(id).unwrap().size_state(),
        WindowSizeState::Restored
    );

    // Maximize: the outer bounds fill the work area, the size state flips, and
    // the frame's furniture reports the maximized state (so the control now
    // offers Restore). The returned client is the inset content rectangle.
    let (state, client) = c.toggle_window_size(id, work_area).expect("maximize");
    assert_eq!(state, WindowSizeState::Maximized);
    assert_eq!(c.window(id).unwrap().bounds(), work_area);
    assert_eq!(
        c.window(id).unwrap().size_state(),
        WindowSizeState::Maximized
    );
    assert_eq!(
        c.window_frame(id).unwrap().furniture().size,
        WindowSizeState::Maximized
    );
    assert_eq!(c.window_client_rect(id), Some(client));
    assert!(client.width < work_area.width && client.height < work_area.height);

    // Restore: back to exactly the pre-maximize geometry and state.
    let (state, _) = c.toggle_window_size(id, work_area).expect("restore");
    assert_eq!(state, WindowSizeState::Restored);
    assert_eq!(c.window(id).unwrap().bounds(), restored_bounds);
    assert_eq!(
        c.window_frame(id).unwrap().furniture().size,
        WindowSizeState::Restored
    );
}

// ---- a gesture on a maximized window leaves maximization where it stands --

/// Maximize `id` over the whole screen, answering the rectangle a restore
/// would return it to.
fn maximized(c: &mut Compositor, id: WindowId) -> Rect {
    let restored = c.window(id).unwrap().bounds();
    let work_area = c.screen_rect();
    c.toggle_window_size(id, work_area).expect("maximize");
    restored
}

/// One less than the drag slop at the reference scale: a hand holding still.
fn jitter() -> i32 {
    i32::try_from(tairix_input::DRAG_SLOP).expect("small") - 1
}

#[test]
fn dragging_a_maximized_window_un_maximizes_it_at_the_size_it_has() {
    let (mut c, id) = decorated_compositor();
    maximized(&mut c, id);
    let full = c.window(id).unwrap().bounds();
    let mut router = InputRouter::new();
    let bar = title_point(&c, id);
    router.handle(moved(bar.x, bar.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);

    assert_eq!(
        router.handle(moved(bar.x + 30, bar.y + 20), &mut c, T0),
        InputResponse::Unmaximized { window: id },
        "the step that starts the drag says it took the window out"
    );
    let window = c.window(id).unwrap();
    assert_eq!(window.size_state(), WindowSizeState::Restored);
    assert_eq!(
        window.bounds(),
        Rect::new(full.left() + 30, full.top() + 20, full.width, full.height),
        "moved, at the size it had"
    );
    assert!(window.casts_shadow(), "a restored window floats again");
    assert_eq!(
        c.window_frame(id).unwrap().furniture().size,
        WindowSizeState::Restored,
        "and its toggle offers Maximize"
    );
    assert!(matches!(
        router.handle(moved(bar.x + 40, bar.y + 20), &mut c, T0),
        InputResponse::Moved { window, .. } if window == id
    ));
    assert_eq!(
        router.handle(release_primary(), &mut c, T0),
        InputResponse::MoveEnded { window: id }
    );
    let (state, _) = c.toggle_window_size(id, c.screen_rect()).expect("a toggle");
    assert_eq!(
        state,
        WindowSizeState::Maximized,
        "nothing is held to restore to, so the toggle maximizes it again"
    );
}

#[test]
fn a_maximized_title_bar_press_that_only_jitters_keeps_the_window_maximized() {
    let (mut c, id) = decorated_compositor();
    let restored = maximized(&mut c, id);
    let full = c.window(id).unwrap().bounds();
    let mut router = InputRouter::new();
    let bar = title_point(&c, id);
    router.handle(moved(bar.x, bar.y), &mut c, 1_000);
    router.handle(press_primary(), &mut c, 1_000);
    assert_eq!(
        router.handle(moved(bar.x + jitter(), bar.y - jitter()), &mut c, 1_000),
        InputResponse::Ignored
    );
    router.handle(release_primary(), &mut c, 1_000);
    assert_eq!(c.window(id).unwrap().bounds(), full);
    assert_eq!(
        c.window(id).unwrap().size_state(),
        WindowSizeState::Maximized
    );

    // That press was the first half of a double-click, and the pair still
    // restores the geometry the window had before it was maximized.
    let half = c.double_click().saturating_total_nanos() / 2;
    assert_eq!(
        click_at(&mut router, &mut c, bar, 1_000 + half),
        InputResponse::WindowControl {
            window: id,
            control: WindowControlKind::SizeToggle,
        }
    );
    let (state, _) = c.toggle_window_size(id, c.screen_rect()).expect("restore");
    assert_eq!(state, WindowSizeState::Restored);
    assert_eq!(c.window(id).unwrap().bounds(), restored);
}

#[test]
fn a_title_bar_press_moves_nothing_until_it_travels_past_the_slop() {
    let (mut c, id) = decorated_compositor();
    let start = c.window(id).unwrap().origin();
    let mut router = InputRouter::new();
    let bar = title_point(&c, id);
    router.handle(moved(bar.x, bar.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    assert_eq!(
        router.handle(moved(bar.x + jitter(), bar.y), &mut c, T0),
        InputResponse::Ignored
    );
    assert_eq!(c.window(id).unwrap().origin(), start);
    assert!(matches!(
        router.handle(moved(bar.x + jitter() + 1, bar.y), &mut c, T0),
        InputResponse::Moved { window, .. } if window == id
    ));
    assert_eq!(
        c.window(id).unwrap().origin(),
        Point::new(start.x + jitter() + 1, start.y),
        "once past the slop the window follows the pointer exactly"
    );
}

#[test]
fn resizing_a_maximized_window_leaves_it_where_it_was_dragged() {
    let (mut c, id) = decorated_compositor();
    maximized(&mut c, id);
    let full = c.window(id).unwrap().bounds();
    let mut router = InputRouter::new();
    let at = Point::new(full.right() - 1, i32::midpoint(full.top(), full.bottom()));
    router.handle(moved(at.x, at.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    assert_eq!(router.resizing_edge(), Some(ResizeEdge::Right));

    assert_eq!(
        router.handle(moved(at.x - 60, at.y), &mut c, T0),
        InputResponse::Resized { window: id }
    );
    let dragged = Rect::new(full.left(), full.top(), full.width - 60, full.height);
    let window = c.window(id).unwrap();
    assert_eq!(window.size_state(), WindowSizeState::Restored);
    assert_eq!(window.bounds(), dragged);
    assert_eq!(
        router.handle(release_primary(), &mut c, T0),
        InputResponse::ResizeEnded { window: id }
    );
    assert_eq!(c.window(id).unwrap().bounds(), dragged);
}

#[test]
fn escape_puts_a_resized_maximized_window_back_maximized() {
    let (mut c, id) = decorated_compositor();
    let restored = maximized(&mut c, id);
    let full = c.window(id).unwrap().bounds();
    let mut router = InputRouter::new();
    let at = Point::new(i32::midpoint(full.left(), full.right()), full.bottom() - 1);
    router.handle(moved(at.x, at.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    router.handle(moved(at.x, at.y - 50), &mut c, T0);
    assert_eq!(
        c.window(id).unwrap().size_state(),
        WindowSizeState::Restored
    );

    assert_eq!(
        router.handle(key_pressed(Key::Named(NamedKey::Escape)), &mut c, T0),
        InputResponse::ResizeEnded { window: id }
    );
    let window = c.window(id).unwrap();
    assert_eq!(window.bounds(), full);
    assert_eq!(window.size_state(), WindowSizeState::Maximized);
    assert_eq!(
        c.window_frame(id).unwrap().furniture().size,
        WindowSizeState::Maximized
    );
    let (state, _) = c.toggle_window_size(id, c.screen_rect()).expect("restore");
    assert_eq!(state, WindowSizeState::Restored);
    assert_eq!(
        c.window(id).unwrap().bounds(),
        restored,
        "the geometry to restore to came back with it"
    );
}

#[test]
fn a_resize_press_that_never_travels_past_the_slop_changes_nothing() {
    let (mut c, id) = decorated_compositor();
    let before = c.window(id).unwrap().bounds();
    let mut router = InputRouter::new();
    let at = outward_aim(ResizeEdge::Right, before);
    router.handle(moved(at.x, at.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    assert_eq!(
        router.handle(moved(at.x + jitter(), at.y), &mut c, T0),
        InputResponse::FurniturePressed { window: id }
    );
    assert_eq!(c.window(id).unwrap().bounds(), before);
    assert_eq!(
        router.handle(release_primary(), &mut c, T0),
        InputResponse::ResizeEnded { window: id }
    );
    assert_eq!(c.window(id).unwrap().bounds(), before);
}

#[test]
fn the_top_edge_resizes_against_the_bottom_and_stops_at_the_screen_top() {
    let (mut c, id) = decorated_compositor();
    let before = c.window(id).unwrap().bounds();
    let mut router = InputRouter::new();
    let at = outward_aim(ResizeEdge::Top, before);
    router.handle(moved(at.x, at.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    assert_eq!(router.resizing_edge(), Some(ResizeEdge::Top));

    router.handle(moved(at.x, at.y - 200), &mut c, T0);
    let after = c.window(id).unwrap().bounds();
    assert_eq!(
        after.top(),
        c.screen_rect().top(),
        "the title bar the edge carries stays where the pointer can reach it"
    );
    assert_eq!(
        after.bottom(),
        before.bottom(),
        "the bottom edge holds still"
    );
    assert_eq!((after.left(), after.width), (before.left(), before.width));

    router.handle(moved(at.x, before.top() + 30), &mut c, T0);
    let lowered = c.window(id).unwrap().bounds();
    assert_eq!(lowered.top(), before.top() + 31);
    assert_eq!(lowered.bottom(), before.bottom());
}

// ---- a gesture the embedder takes away ends where it stands ------------

#[test]
fn an_abandoned_resize_stays_where_it_was_dragged_and_is_owed_its_size() {
    let (mut c, id) = decorated_compositor();
    let before = c.window(id).unwrap().bounds();
    let mut router = InputRouter::new();
    let at = outward_aim(ResizeEdge::Right, before);
    router.handle(moved(at.x, at.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    router.handle(moved(at.x - 60, at.y), &mut c, T0);
    let dragged = c.window(id).unwrap().bounds();
    assert_eq!(dragged.width, before.width - 60);

    assert_eq!(
        router.abandon_gesture(&mut c),
        crate::Abandoned {
            client: None,
            left: None,
            resized: Some(id),
            moved: None,
        }
    );
    assert!(router.resizing_edge().is_none());
    assert_eq!(c.window(id).unwrap().bounds(), dragged);
    assert_eq!(
        router.handle(release_primary(), &mut c, T0),
        InputResponse::Ignored,
        "the release the router never saw coming ends nothing twice"
    );
}

#[test]
fn an_abandoned_move_is_owed_only_once_it_moved_the_window() {
    let (mut c, id) = decorated_compositor();
    let start = c.window(id).unwrap().origin();
    let bar = title_point(&c, id);
    let mut router = InputRouter::new();
    router.handle(moved(bar.x, bar.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    router.handle(moved(bar.x + jitter(), bar.y), &mut c, T0);
    assert_eq!(
        router.abandon_gesture(&mut c),
        crate::Abandoned::default(),
        "a press that never travelled moved nothing to tell of"
    );
    assert!(!router.is_moving());

    router.handle(moved(bar.x, bar.y), &mut c, NANOS_PER_SEC_U64);
    router.handle(press_primary(), &mut c, NANOS_PER_SEC_U64);
    router.handle(moved(bar.x + 30, bar.y + 10), &mut c, NANOS_PER_SEC_U64);
    let dragged = Point::new(start.x + 30, start.y + 10);
    assert_eq!(c.window(id).unwrap().origin(), dragged);
    assert_eq!(
        router.abandon_gesture(&mut c),
        crate::Abandoned {
            client: None,
            left: None,
            resized: None,
            moved: Some(id),
        }
    );
    assert!(!router.is_moving());
    assert_eq!(c.window(id).unwrap().origin(), dragged);
}

#[test]
fn an_abandoned_client_press_names_the_client_and_where_the_pointer_was() {
    let (mut c, id) = decorated_compositor();
    let client = c.window_client_rect(id).expect("decorated");
    let mut router = InputRouter::new();
    let pressed = centre(client);
    router.handle(moved(pressed.x, pressed.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    assert_eq!(router.client_grab(), Some(id));
    // Held outside the client, the press still belongs to it: the point is
    // clamped into the client as every client-grab sample is.
    router.handle(moved(client.right() + 40, pressed.y), &mut c, T0);

    assert_eq!(
        router.abandon_gesture(&mut c),
        crate::Abandoned {
            client: Some((
                id,
                Point::new(
                    i32::try_from(client.width).expect("small") - 1,
                    pressed.y - client.top()
                )
            )),
            left: None,
            resized: None,
            moved: None,
        }
    );
    assert_eq!(router.client_grab(), None);
    assert_eq!(
        router.handle(release_primary(), &mut c, T0),
        InputResponse::Ignored,
        "no release reaches a client told its press is over"
    );
}

/// A second button pressed while a client holds a press joins that client's
/// gesture wherever the pointer is: it starts nothing under the pointer, and
/// both releases come back to the client, the grab ending with the last.
#[test]
fn a_second_button_joins_the_press_a_client_holds() {
    let (mut c, id) = decorated_compositor();
    let other = c.add_window(Point::new(40, 190), opaque(240, 40, GREEN));
    assert!(c.set_window_frame(other, WindowFrame::new(decorated())));
    let client = c.window_client_rect(id).expect("decorated");
    let mut router = InputRouter::new();
    let pressed = centre(client);
    router.handle(moved(pressed.x, pressed.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    assert_eq!(router.client_grab(), Some(id));

    let bar = title_point(&c, other);
    router.handle(moved(bar.x, bar.y), &mut c, T0);
    assert!(matches!(
        router.handle(press_secondary(), &mut c, T0),
        InputResponse::ClientPointerPressed {
            window,
            button: PointerButton::Secondary,
            ..
        } if window == id
    ));
    assert!(!router.is_moving(), "no drag starts under the held press");
    assert_eq!(router.client_grab(), Some(id));
    assert!(matches!(
        router.handle(release_primary(), &mut c, T0),
        InputResponse::ClientPointerReleased {
            window,
            button: PointerButton::Primary,
            ..
        } if window == id
    ));
    assert_eq!(
        router.client_grab(),
        Some(id),
        "the right button still holds it"
    );
    assert!(matches!(
        router.handle(release_secondary(), &mut c, T0),
        InputResponse::ClientPointerReleased {
            window,
            button: PointerButton::Secondary,
            ..
        } if window == id
    ));
    assert_eq!(router.client_grab(), None);
}

#[test]
fn an_abandoned_press_on_a_window_command_releases_it_without_firing() {
    let (mut c, id) = decorated_compositor();
    let close = command_rect(&c, id, WindowControlKind::Close);
    let mut router = InputRouter::new();
    let on = inside(close);
    router.handle(moved(on.x, on.y), &mut c, T0);
    router.handle(press_primary(), &mut c, T0);
    let pointer_on_close = |c: &Compositor| {
        c.window_frame(id)
            .and_then(|frame| frame.title_bar().control(WindowControlKind::Close))
            .map(|control| control.state().pointer)
    };
    assert_eq!(
        pointer_on_close(&c),
        Some(tairix_controls::PointerState::Pressed)
    );

    assert_eq!(router.abandon_gesture(&mut c), crate::Abandoned::default());
    assert_ne!(
        pointer_on_close(&c),
        Some(tairix_controls::PointerState::Pressed)
    );
    assert_eq!(
        router.handle(release_primary(), &mut c, T0),
        InputResponse::Ignored,
        "the close never fires"
    );
    assert!(c.window(id).is_some());
}

// ---- exclusive fullscreen (the third size state) ---------------------

/// A decorated, resizable window on a 320×240 screen, already presenting
/// pixels for the whole of it — so a fullscreen transition leaves a
/// genuine full cover rather than a rectangle its client has yet to fill.
fn fullscreenable_compositor() -> (Compositor, WindowId) {
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let id = c.add_window(Point::new(20, 20), opaque(320, 240, RED));
    assert!(c.set_window_frame(id, WindowFrame::new(decorated())));
    // Back to a windowed extent; the surface stays screen-sized, which is
    // what the client would present once it is told it went fullscreen.
    assert!(c.resize_window_client(id, 200, 120));
    (c, id)
}

#[test]
fn fullscreen_takes_the_whole_screen_and_withdraws_the_decoration() {
    let (mut c, id) = fullscreenable_compositor();
    let work_area = Rect::new(0, 0, 320, 200);
    let windowed = c.window(id).unwrap().bounds();
    assert!(c.window(id).unwrap().is_decorated());

    let (state, client) = c
        .set_window_size_state(id, WindowSizeState::Fullscreen, work_area)
        .expect("fullscreen");

    assert_eq!(state, WindowSizeState::Fullscreen);
    // The screen, not the work area: fullscreen covers the taskbar band.
    assert_eq!(c.window(id).unwrap().bounds(), c.screen_rect());
    assert_eq!(client, c.screen_rect());
    // The decoration is withdrawn whole: no band reserved, so the client
    // *is* the window, and no furniture to draw or press.
    assert!(!c.window(id).unwrap().is_decorated());
    assert_eq!(c.window_client_rect(id), Some(c.screen_rect()));
    assert!(c.window_drag_surface(id).is_none());
    // An invisible title bar must not still be pressable. Every furniture
    // reader goes inert together, so there is no title band to classify,
    // no resize edge to grab, and no identity slot to fill.
    for point in [Point::new(0, 0), Point::new(160, 2), Point::new(319, 239)] {
        assert_eq!(c.frame_hit(id, point), None, "no furniture at {point:?}");
        assert_eq!(c.pointer_target(point), Some(PointerTarget::Window(id)));
    }
    assert!(c.window_frame(id).is_none(), "no live furniture");
    assert!(c.window_grab_region(id).is_none());
    assert!(c.window_title_icon_side(id).is_none());
    // The declaration outlives the furniture, so the window is still known
    // to be resizable and can be brought back.
    assert_eq!(c.window_declared_resizable(id), Some(true));
    assert_ne!(windowed, c.screen_rect());
}

/// The software path is the mandatory one, and it needs no promotion of
/// its own: an opaque run covering a row already skips the desktop, the
/// background fill and every window under it. What it must prove is that
/// the result is right — the whole screen is the window's own pixels,
/// with no furniture drawn and no corner notched onto the desktop.
#[test]
fn the_software_composite_of_a_fullscreen_window_is_that_window_alone() {
    let (mut c, id) = fullscreenable_compositor();
    // Rounded corners while windowed; at the scan-out's own corner they
    // would notch the display onto the desktop behind it.
    assert!(c.set_corners(id, Corners::from_radius(8)));
    c.set_window_size_state(id, WindowSizeState::Fullscreen, c.screen_rect())
        .expect("fullscreen");
    assert!(c.window(id).unwrap().shape().is_none(), "cut to nothing");

    c.composite();

    let screen = c.screen_rect();
    let back = c.back_buffer();
    for (x, y) in [
        (0, 0),
        (screen.width - 1, 0),
        (0, screen.height - 1),
        (screen.width - 1, screen.height - 1),
        (screen.width / 2, screen.height / 2),
        // Where the title bar would have been.
        (screen.width / 2, 2),
    ] {
        assert_eq!(
            back.get(x, y),
            Some(RED.premultiply()),
            "({x}, {y}) is the window's own pixel, not desktop or furniture"
        );
    }
}

#[test]
fn leaving_fullscreen_lands_exactly_where_it_started() {
    let (mut c, id) = fullscreenable_compositor();
    let work_area = Rect::new(0, 0, 320, 200);
    let windowed = c.window(id).unwrap().bounds();

    c.set_window_size_state(id, WindowSizeState::Fullscreen, work_area)
        .expect("fullscreen");
    let (state, _) = c
        .set_window_size_state(id, WindowSizeState::Restored, work_area)
        .expect("restore");

    assert_eq!(state, WindowSizeState::Restored);
    assert_eq!(c.window(id).unwrap().bounds(), windowed);
    assert!(c.window(id).unwrap().is_decorated());
    assert_eq!(
        c.window_frame(id).unwrap().furniture().size,
        WindowSizeState::Restored
    );
}

#[test]
fn a_maximized_window_can_go_fullscreen_and_come_back_maximized() {
    let (mut c, id) = fullscreenable_compositor();
    let work_area = Rect::new(0, 0, 320, 200);
    let windowed = c.window(id).unwrap().bounds();

    c.toggle_window_size(id, work_area).expect("maximize");
    let maximized = c.window(id).unwrap().bounds();

    c.set_window_size_state(id, WindowSizeState::Fullscreen, work_area)
        .expect("fullscreen");
    assert_eq!(c.window(id).unwrap().bounds(), c.screen_rect());

    c.set_window_size_state(id, WindowSizeState::Maximized, work_area)
        .expect("back to maximized");
    assert_eq!(c.window(id).unwrap().bounds(), maximized);

    // And the pre-maximize geometry survived the round trip through
    // fullscreen, so a restore from here still lands where it began.
    let (state, _) = c.toggle_window_size(id, work_area).expect("restore");
    assert_eq!(state, WindowSizeState::Restored);
    assert_eq!(c.window(id).unwrap().bounds(), windowed);
}

#[test]
fn a_fullscreen_window_is_raised_over_everything_else() {
    let (mut c, id) = fullscreenable_compositor();
    let work_area = Rect::new(0, 0, 320, 200);
    // A bar-like window above it in the stack, as the taskbar is.
    let bar = c.add_window(Point::new(0, 200), opaque(320, 40, RED));
    assert_eq!(c.window_at(Point::new(10, 210)), Some(bar));

    c.set_window_size_state(id, WindowSizeState::Fullscreen, work_area)
        .expect("fullscreen");

    // Exclusive means exclusive: nothing is over it, including the bar.
    assert_eq!(c.window_at(Point::new(10, 210)), Some(id));
}

#[test]
fn the_size_toggle_never_reaches_or_leaves_fullscreen() {
    let (mut c, id) = fullscreenable_compositor();
    let work_area = Rect::new(0, 0, 320, 200);
    c.set_window_size_state(id, WindowSizeState::Fullscreen, work_area)
        .expect("fullscreen");
    let bounds = c.window(id).unwrap().bounds();

    // The control is not drawn at all while fullscreen, and pressing the
    // one that was there before must not move the window.
    assert!(c.toggle_window_size(id, work_area).is_none());
    assert_eq!(c.window(id).unwrap().bounds(), bounds);
    assert_eq!(
        c.window(id).unwrap().size_state(),
        WindowSizeState::Fullscreen
    );
}

#[test]
fn a_fullscreen_state_change_is_refused_where_it_cannot_apply() {
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let work_area = c.screen_rect();

    assert!(c
        .set_window_size_state(WindowId(9_999), WindowSizeState::Fullscreen, work_area)
        .is_none());

    // An undecorated window has no furniture and no declared sizing.
    let plain = c.add_window(Point::new(10, 10), opaque(40, 30, RED));
    assert!(c
        .set_window_size_state(plain, WindowSizeState::Fullscreen, work_area)
        .is_none());

    // A fixed-size window has only the size it was created at.
    let fixed = c.add_window(Point::new(10, 10), opaque(120, 90, RED));
    let furniture = WindowFurnitureState {
        activation: WindowActivationState::Active,
        size: WindowSizeState::Restored,
        movable: true,
        resizable: false,
        closes: true,
        minimizes: true,
    };
    assert!(c.set_window_frame(fixed, WindowFrame::new(furniture)));
    let before = c.window(fixed).unwrap().bounds();
    assert!(c
        .set_window_size_state(fixed, WindowSizeState::Fullscreen, work_area)
        .is_none());
    assert_eq!(c.window(fixed).unwrap().bounds(), before);

    // A state already in force changes nothing and says so.
    let (mut c, id) = fullscreenable_compositor();
    assert!(c
        .set_window_size_state(id, WindowSizeState::Restored, c.screen_rect())
        .is_none());
}

/// A frame the display refused is still owed: the next present sends it even
/// though nothing changed in between, and only what it composited, not the
/// whole screen again.
#[test]
fn a_refused_frame_is_sent_again_by_the_next_present() {
    let m = mode(8, 8);
    let mut c = new_compositor(m, BLUE).expect("compositor");
    let mut display = MockDisplay::new(m);
    c.present(&mut display).expect("the first frame");
    c.add_window(Point::new(1, 1), opaque(2, 2, RED));

    let mut refusing = MockDisplay::new(m);
    refusing.fail = true;
    assert_eq!(c.present(&mut refusing), Err(DriverError::DeviceFault));
    assert!(c.has_damage(), "the refused frame is still owed");

    c.present(&mut display).expect("the retry");
    assert_eq!(display.last, c.frame(), "the retry sent the frame");
    assert_eq!(
        display.regions,
        [DamageRect {
            x: 1,
            y: 1,
            width_px: 2,
            height_px: 2,
        }],
        "only what the refused frame changed is sent again"
    );
    assert!(!c.has_damage(), "nothing is owed once the display took it");
}

/// An output that came back may show nothing of what was presented before
/// it went, so the whole output is owed again, though nothing changed.
#[test]
fn an_owed_output_is_sent_whole_by_the_next_present() {
    let m = mode(8, 8);
    let mut c = new_compositor(m, BLUE).expect("compositor");
    let mut display = MockDisplay::new(m);
    c.present(&mut display).expect("the first frame");
    assert!(!c.has_damage());

    c.owe_output();
    assert!(c.has_damage(), "the whole output is owed");
    let mut fresh = MockDisplay::new(m);
    c.present(&mut fresh).expect("the owed frame");
    assert_eq!(fresh.last, c.frame(), "every pixel was sent");
    assert!(
        fresh.full_presents == 1 || fresh.regions == [DamageRect::full(&m)],
        "the present covers the output"
    );
    assert!(!c.has_damage(), "nothing is owed once the display took it");
}

/// The compositor records how the frame on the display was produced once
/// the display takes it, and nothing before then; a wake with nothing to
/// present, or a present the display refused, leaves the record as it was.
#[test]
fn the_presentation_is_recorded_once_the_display_takes_a_frame() {
    let m = mode(8, 8);
    let mut c = new_compositor(m, BLUE).expect("compositor");
    let id = c.add_window(Point::new(1, 1), opaque(2, 2, RED));
    assert_eq!(c.presentation(), None);
    assert!(!c.on_display(id), "no frame has reached the display");

    let mut refusing = MockDisplay::new(m);
    refusing.fail = true;
    assert!(c.present(&mut refusing).is_err());
    assert_eq!(c.presentation(), None, "a refused frame is not on display");

    let mut display = MockDisplay::new(m);
    c.present(&mut display).expect("presents");
    assert_eq!(c.presentation(), Some(Presentation::Composited));
    assert!(c.on_display(id));
    c.present(&mut display).expect("an idle wake");
    assert_eq!(c.presentation(), Some(Presentation::Composited));

    assert!(c.set_visible(id, false));
    c.present(&mut display).expect("presents");
    assert!(!c.on_display(id), "a hidden window is not on display");
}

#[test]
fn size_toggle_is_refused_for_windows_that_cannot_maximize() {
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let work_area = c.screen_rect();

    // An unknown window.
    assert!(c.toggle_window_size(WindowId(9_999), work_area).is_none());

    // An undecorated window has no frame to size-toggle.
    let plain = c.add_window(Point::new(10, 10), opaque(40, 30, RED));
    assert!(c.toggle_window_size(plain, work_area).is_none());

    // A decorated but non-resizable window declines: maximize is disabled, so
    // its geometry never changes.
    let fixed = c.add_window(Point::new(10, 10), opaque(120, 90, RED));
    let furniture = WindowFurnitureState {
        activation: WindowActivationState::Active,
        size: WindowSizeState::Restored,
        movable: true,
        resizable: false,
        closes: true,
        minimizes: true,
    };
    assert!(c.set_window_frame(fixed, WindowFrame::new(furniture)));
    let before = c.window(fixed).unwrap().bounds();
    assert!(c.toggle_window_size(fixed, work_area).is_none());
    assert_eq!(c.window(fixed).unwrap().bounds(), before);
}

// ---- server-side window decorations (Stage E chrome strips) ----------
//
// `Window` used to retain one outer-window-sized decoration surface even
// though its client region is never sampled; it now keeps only the four
// furniture strips `Window::furniture_bands` describes. These tests pin the
// composited pixels exactly (so the split is provably invisible) and pin the
// retained-memory shape (so the split provably pays off).

/// Total pixels the four furniture bands cover for a decorated window: the
/// memory the strip-based chrome retains, since each strip is allocated at
/// exactly its band's size (a zero-extent band retains nothing).
fn retained_chrome_pixels(c: &Compositor, id: WindowId) -> u64 {
    c.window(id)
        .unwrap()
        .furniture_bands()
        .iter()
        .map(|band| u64::from(band.width) * u64::from(band.height))
        .sum()
}

#[test]
fn decorated_furniture_strips_render_pixel_exact_chrome() {
    // A titled, active, resizable decorated window: every furniture band and
    // the client are exercised in one composite, so the strip split is
    // checked against the exact pixels a single outer-sized surface would
    // have produced.
    let (mut c, id) = decorated_compositor();
    assert!(c.set_window_title(id, "Untitled"));
    c.composite();

    let bounds = c.window(id).unwrap().bounds();
    let client = c.window_client_rect(id).unwrap();
    let palette = *c.theme().palette();
    let band = palette.title_band.to_array();
    // `decorated_compositor` clears the screen to the literal `BLUE` test
    // constant, independently of the active theme's own palette colours.
    let desktop = [0, 0, 255, 255];

    let left_x = u32::try_from(bounds.left()).unwrap();
    let right_x = u32::try_from(bounds.right() - 1).unwrap();
    let top_y = u32::try_from(bounds.top()).unwrap();
    let bottom_y = u32::try_from(bounds.bottom() - 1).unwrap();
    let mid_x = u32::try_from(centre(bounds).x).unwrap();
    let mid_y = u32::try_from(centre(client).y).unwrap();
    let rim = |wash, x, y| bevelled(palette.frame, wash, local_to(bounds, x, y));

    // Top strip: the rim colour along the outer top edge, lit.
    assert_eq!(
        frame_pixel(&c, mid_x, top_y),
        rim(palette.bevel_light, mid_x, top_y)
    );
    // Bottom strip: the rim colour along the outer bottom edge, shaded.
    assert_eq!(
        frame_pixel(&c, mid_x, bottom_y),
        rim(palette.bevel_shade, mid_x, bottom_y)
    );
    // Left and right strips: the rim colour at the outer edge, level with a
    // row that crosses the client's own vertical range — the case that now
    // samples the left strip and the right strip together.
    assert_eq!(
        frame_pixel(&c, left_x, mid_y),
        rim(palette.bevel_light, left_x, mid_y)
    );
    assert_eq!(
        frame_pixel(&c, right_x, mid_y),
        rim(palette.bevel_shade, right_x, mid_y)
    );

    // That same row's client interior still shows the application content,
    // strictly between the two border strips.
    let content_x = u32::try_from(client.left() + 2).unwrap();
    assert_eq!(frame_pixel(&c, content_x, mid_y), [255, 0, 0, 255]);

    // The title-bar interior above the client (inside the top strip, off the
    // rim and the band's own bevelled edge) shows the title band's own ground,
    // proving the top strip carries more than just the rim line.
    let body_y = u32::try_from(client.top() - 2).unwrap();
    assert_eq!(frame_pixel(&c, content_x, body_y), band);

    // The rounded rim corners stay transparent: the extreme outer corner
    // (carried by the top strip) shows the desktop background straight
    // through, not the rim colour.
    assert_eq!(frame_pixel(&c, left_x, top_y), desktop);

    // The bottom-right corner draws no grip now the band is the plain frame
    // inset. Probing one corner radius in lands inside the client and clear of
    // the rounded mask, and finds the application's own content there.
    let radius = i32::try_from(
        c.scale()
            .scale_length(c.theme().metrics().window_corner_radius),
    )
    .unwrap_or(i32::MAX);
    let corner_x = u32::try_from(client.right() - radius).unwrap();
    let corner_y = u32::try_from(client.bottom() - radius).unwrap();
    assert_eq!(frame_pixel(&c, corner_x, corner_y), [255, 0, 0, 255]);
}

#[test]
fn an_undecorated_window_composites_unaffected_by_the_strip_split() {
    // A window with no frame never touches the chrome path at all; its
    // composited pixels are exactly its own content, unaffected by anything
    // furniture-related.
    let mut c = new_compositor(mode(60, 60), BLUE).expect("compositor");
    let id = c.add_window(Point::new(5, 5), opaque(30, 20, RED));
    c.composite();

    assert_eq!(frame_pixel(&c, 6, 6), [255, 0, 0, 255]);
    assert_eq!(frame_pixel(&c, 0, 0), [0, 0, 255, 255]);
    assert!(c.window(id).unwrap().frame().is_none());
}

#[test]
fn resizing_a_decorated_window_still_produces_correct_furniture() {
    let (mut c, id) = decorated_compositor();
    let palette = *c.theme().palette();
    // `decorated_compositor` clears the screen to the literal `BLUE` test
    // constant, independently of the active theme's own palette colours.
    let desktop = [0, 0, 255, 255];

    // Grow the client substantially, then re-render and re-check the same
    // furniture invariants at the new geometry: the strips are rebuilt at
    // the new outer size, not stretched from the old one.
    assert!(c.resize_window_client(id, 300, 200));
    c.composite();

    let bounds = c.window(id).unwrap().bounds();
    let client = c.window_client_rect(id).unwrap();
    assert_eq!(client.width, 300);
    assert_eq!(client.height, 200);

    let left_x = u32::try_from(bounds.left()).unwrap();
    let top_y = u32::try_from(bounds.top()).unwrap();
    let mid_x = u32::try_from(centre(bounds).x).unwrap();
    let mid_y = u32::try_from(centre(client).y).unwrap();
    let lit = |x, y| bevelled(palette.frame, palette.bevel_light, local_to(bounds, x, y));

    assert_eq!(frame_pixel(&c, mid_x, top_y), lit(mid_x, top_y));
    assert_eq!(frame_pixel(&c, left_x, mid_y), lit(left_x, mid_y));
    assert_eq!(
        frame_pixel(&c, left_x, top_y),
        desktop,
        "corner still clips"
    );

    let content_x = u32::try_from(client.left() + 2).unwrap();
    assert_eq!(frame_pixel(&c, content_x, mid_y), [255, 0, 0, 255]);
}

/// Every request this binary makes, metered per thread so the harness running
/// tests in parallel never folds one test's allocations into another's.
#[global_allocator]
static COUNTING_ALLOC: tairix_fuzzseed::meter::Metered = tairix_fuzzseed::meter::Metered;

/// The render asks the allocator for a strip, never for a window.
///
/// Painting the frame into one outer-sized surface and cutting the four bands
/// out of it asked for the whole window's pixels — an order of magnitude more
/// than the bands keep — on *every* chrome-cache miss, and the cache is
/// ceilinged at one screenful and reclaimed under pressure, which is exactly
/// the state a machine short of memory is in. So the largest single request a
/// render makes must stay within what that render retains.
#[test]
fn rendering_furniture_never_asks_for_a_window_sized_buffer() {
    let mut c = new_compositor(mode(1920, 1080), BLUE).expect("compositor");
    let id = c.add_window(Point::new(0, 0), opaque(1880, 1000, RED));
    assert!(c.set_window_frame(id, WindowFrame::new(decorated())));
    assert!(c.set_window_title(id, "Untitled"));
    let (scale, theme) = (c.scale(), c.theme().clone());
    let window = c.window(id).expect("window");
    let outer = window.bounds();

    // A first text draw anywhere in the process fills the shared glyph cache,
    // which is a process-lifetime cost and not part of what a render pays, so
    // the measured round is a warm one.
    window
        .render_chrome(scale, &theme)
        .expect("furniture renders");
    let (chrome, metering) =
        tairix_fuzzseed::meter::metered(|| window.render_chrome(scale, &theme));
    let chrome = chrome.expect("furniture renders");
    let largest = metering.largest;

    let retained = chrome.payload_bytes();
    let window_bytes = usize::try_from(u64::from(outer.width) * u64::from(outer.height))
        .expect("a window's pixel count is a host-sized count")
        * core::mem::size_of::<Pixel>();
    assert!(retained > 0, "the furniture is rendered, not skipped");
    assert!(
        largest <= retained,
        "the largest request ({largest} bytes) should stay within the strips \
         the render keeps ({retained} bytes), not reach the window's own \
         {window_bytes} bytes"
    );
}

#[test]
fn retained_chrome_scales_with_the_frame_band_not_the_window_area() {
    // Two decorated windows near the width of a 1080p panel, one short and
    // one nearly full height: a pre-split, outer-sized decoration surface
    // would have grown by the full extra window area. The strip-based
    // chrome only grows by the side borders' extra height — a small slice of
    // that once the window is wide relative to its border thickness.
    let mut short = new_compositor(mode(1920, 1080), BLUE).expect("compositor");
    let short_id = short.add_window(Point::new(0, 0), opaque(1880, 40, RED));
    assert!(short.set_window_frame(short_id, WindowFrame::new(decorated())));

    let mut tall = new_compositor(mode(1920, 1080), BLUE).expect("compositor");
    let tall_id = tall.add_window(Point::new(0, 0), opaque(1880, 1000, RED));
    assert!(tall.set_window_frame(tall_id, WindowFrame::new(decorated())));

    let short_outer = short.window(short_id).unwrap().bounds();
    let tall_outer = tall.window(tall_id).unwrap().bounds();
    let short_retained = retained_chrome_pixels(&short, short_id);
    let tall_retained = retained_chrome_pixels(&tall, tall_id);

    let outer_area = |b: Rect| u64::from(b.width) * u64::from(b.height);
    let outer_growth = outer_area(tall_outer) - outer_area(short_outer);
    let retained_growth = tall_retained - short_retained;

    assert!(
        retained_growth * 10 < outer_growth,
        "retained growth {retained_growth} should stay far below the outer-area \
         growth {outer_growth} a single outer-sized surface would have paid"
    );
    assert!(
        tall_retained * 5 < outer_area(tall_outer),
        "the tall window's retained chrome ({tall_retained}) should be a small \
         fraction of its outer area ({})",
        outer_area(tall_outer)
    );
}

/// A 1080p 32-bit output's worth of bytes: the backing the cursor cache's
/// budget is derived from in these tests, so the ceiling under test is the
/// real derivation rather than a number invented here.
const TEST_FB_BYTES: usize = 1920 * 1080 * 4;

/// The seat the cursor caches under test are charged to.
const TEST_SEAT: u64 = 1;

/// Discards audit records. These tests assert cache behaviour; the audit
/// path itself is covered where it is defined, in `lib/reclaim`.
struct SilentSink;

impl Sink for SilentSink {
    fn write_event(&self, _event: &Event<'_>) {}
}

static TEST_SINK: SilentSink = SilentSink;

/// The gauge shared by every cursor test that does not care about
/// pressure. It is only ever reported `Normal`, so the tests may run in
/// parallel without one perturbing another; a test that *does* move the
/// band declares its own gauge instead.
static NORMAL_PRESSURE: ReportedPressure = ReportedPressure::unknown();

/// A cursor cache at normal pressure, sized from a 1080p output.
fn test_cursor_cache() -> ReclaimCache<CursorKind, CursorImage, CursorEpoch, BuildFastHash> {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    cursor_cache(TEST_SEAT, TEST_FB_BYTES, &NORMAL_PRESSURE, &TEST_SINK)
}

/// A window-furniture cache at normal pressure, sized from a 1080p output.
fn test_chrome_cache() -> ReclaimCache<WindowId, WindowChrome, ChromeEpoch, BuildFastHash> {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    chrome_cache(TEST_SEAT, TEST_FB_BYTES, &NORMAL_PRESSURE, &TEST_SINK)
}

/// The frosted-backdrop cache the shipping desktop policy builds, at normal
/// pressure and sized from a 1080p output.
fn test_frost_cache() -> ReclaimCache<WindowId, FrostField, FrostEpoch, BuildFastHash> {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    screenful_frost_cache(TEST_FB_BYTES, &NORMAL_PRESSURE)
}

/// The frost cache over an output of `fb_bytes` on a machine that reports no
/// memory, whose ceiling is therefore that one screenful.
fn screenful_frost_cache(
    fb_bytes: usize,
    pressure: &'static (dyn PressureGauge + 'static),
) -> ReclaimCache<WindowId, FrostField, FrostEpoch, BuildFastHash> {
    frost_cache(TEST_SEAT, fb_bytes, 0, pressure, &TEST_SINK)
}

#[test]
fn a_re_shown_cursor_kind_is_rasterised_once_per_epoch() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let win = c.add_window(Point::new(10, 10), opaque(30, 30, RED));
    assert!(c.set_window_cursor(win, CursorHint::Shape(CursorKind::Text)));
    let mut router = InputRouter::new();
    let mut ctrl = CursorController::new(test_cursor_cache());

    router.handle(moved(70, 70), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    let after_first = ctrl.cache_stats().misses();

    // Moving onto the window and back re-shows the arrow: the second
    // showing must come from the cache, not a fresh rasterisation.
    router.handle(moved(20, 20), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    router.handle(moved(70, 70), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    assert_eq!(
        ctrl.cache_stats().misses(),
        after_first + 1,
        "only the newly shown kind may rasterise"
    );
    assert!(ctrl.cache_stats().hits() >= 1);
}

#[test]
fn a_scale_change_invalidates_every_cached_cursor() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let mut router = InputRouter::new();
    let mut ctrl = CursorController::new(test_cursor_cache());

    router.handle(moved(70, 70), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    assert_eq!(ctrl.cache_len(), 1);

    assert!(c.set_scale(Scale::from_percent(200).expect("scale")));
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    assert_eq!(
        ctrl.cache_len(),
        1,
        "the new scale's image replaces the old one rather than joining it"
    );
    assert_eq!(ctrl.cache_stats().invalidations(), 1);
}

/// The pointer's size is the user's choice and the scale is the output's,
/// but an image depends only on the pixel side the two resolve to.
#[test]
fn the_pointer_is_drawn_at_the_scale_and_the_chosen_size_together() {
    let mut c = new_compositor(mode(200, 200), BLUE).expect("compositor");
    let mut router = InputRouter::new();
    let mut ctrl = CursorController::new(test_cursor_cache());
    assert_eq!(ctrl.logical_side(), CURSOR_BASE_SIDE_PX);

    router.handle(moved(100, 100), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    let native = c.cursor_bounds().expect("a cursor is shown");
    assert_eq!(native.width, CURSOR_BASE_SIDE_PX);

    // Twice the logical side at one scale, and the reference side at twice
    // the scale, both draw the same pixels.
    assert!(ctrl.set_logical_side(CURSOR_BASE_SIDE_PX * 2, router.pointer(), &mut c));
    let doubled = c.cursor_bounds().expect("a cursor is shown");
    assert_eq!(doubled.width, CURSOR_BASE_SIDE_PX * 2);

    assert!(ctrl.set_logical_side(CURSOR_BASE_SIDE_PX, router.pointer(), &mut c));
    assert!(c.set_scale(Scale::from_percent(200).expect("scale")));
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    assert_eq!(
        c.cursor_bounds().expect("a cursor is shown").width,
        doubled.width
    );
}

/// A size change re-rasterises exactly as a scale change does, rather than
/// leaving the old image on screen at the old size.
#[test]
fn a_pointer_size_change_invalidates_every_cached_cursor() {
    let mut c = new_compositor(mode(200, 200), BLUE).expect("compositor");
    let mut router = InputRouter::new();
    let mut ctrl = CursorController::new(test_cursor_cache());

    router.handle(moved(100, 100), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    assert_eq!(ctrl.cache_len(), 1);

    assert!(ctrl.set_logical_side(CURSOR_BASE_SIDE_PX * 3, router.pointer(), &mut c));
    assert_eq!(
        ctrl.cache_len(),
        1,
        "the new size's image replaces the old one rather than joining it"
    );
    assert_eq!(ctrl.cache_stats().invalidations(), 1);
}

/// A side of zero would collapse the pointer to nothing, and the size
/// already in force is not a change at all.
#[test]
fn a_zero_or_unchanged_pointer_size_installs_nothing() {
    let mut c = new_compositor(mode(200, 200), BLUE).expect("compositor");
    let mut router = InputRouter::new();
    let mut ctrl = CursorController::new(test_cursor_cache());
    router.handle(moved(100, 100), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    let shown = c.cursor_bounds().expect("a cursor is shown");

    assert!(!ctrl.set_logical_side(0, router.pointer(), &mut c));
    assert_eq!(ctrl.logical_side(), CURSOR_BASE_SIDE_PX);
    assert!(!ctrl.set_logical_side(CURSOR_BASE_SIDE_PX, router.pointer(), &mut c));
    assert_eq!(c.cursor_bounds(), Some(shown));
}

/// A shadow widens the pointer's image but not where its artwork lands: the
/// hotspot moves with the artwork inside the grown image.
#[test]
fn a_shadowed_pointer_grows_its_image_and_keeps_its_artwork_in_place() {
    let mut c = new_compositor(mode(200, 200), BLUE).expect("compositor");
    let mut router = InputRouter::new();
    let mut ctrl = CursorController::new(test_cursor_cache());
    router.handle(moved(100, 100), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    c.composite();
    let plain = c.cursor_bounds().expect("a cursor is shown");
    let tip = frame_pixel(&c, 102, 104);

    assert!(ctrl.set_shadow(true, router.pointer(), &mut c));
    assert!(
        !ctrl.set_shadow(true, router.pointer(), &mut c),
        "no change, no work"
    );
    c.composite();
    let shadowed = c.cursor_bounds().expect("a cursor is shown");
    assert!(shadowed.left() <= plain.left() && shadowed.top() <= plain.top());
    assert!(shadowed.right() > plain.right() && shadowed.bottom() > plain.bottom());
    assert_eq!(
        frame_pixel(&c, 102, 104),
        tip,
        "the artwork is where it was"
    );

    assert!(ctrl.set_shadow(false, router.pointer(), &mut c));
    assert_eq!(c.cursor_bounds(), Some(plain));
}

/// Growing a shaken pointer resamples one enlarged drawing rather than
/// rasterising a size per frame, so the cache it returns to is never
/// disturbed — and at rest it is its own crisp self again.
#[test]
fn an_enlarged_pointer_grows_from_its_hotspot_and_returns_to_its_crisp_self() {
    let mut c = new_compositor(mode(400, 400), BLUE).expect("compositor");
    let mut router = InputRouter::new();
    let mut ctrl = CursorController::new(test_cursor_cache());
    router.handle(moved(100, 100), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    c.composite();
    let plain = c.cursor_bounds().expect("a cursor is shown");
    let before = frame_pixels(&c);
    let invalidations = ctrl.cache_stats().invalidations();

    assert!(ctrl.set_enlargement(FULLY_ENLARGED, router.pointer(), &mut c));
    let full = c.cursor_bounds().expect("a cursor is shown");
    assert_eq!(full.width, ENLARGED_SIDE_PX);
    let hotspot = (100 - plain.left(), 100 - plain.top());
    let scale = i32::try_from(ENLARGED_SIDE_PX / CURSOR_BASE_SIDE_PX).expect("small");
    assert_eq!(
        (100 - full.left(), 100 - full.top()),
        (hotspot.0 * scale, hotspot.1 * scale),
        "the hotspot stays on the pointer"
    );

    assert!(ctrl.set_enlargement(FULLY_ENLARGED / 2, router.pointer(), &mut c));
    let half = c.cursor_bounds().expect("a cursor is shown");
    assert_eq!(
        half.width,
        u32::midpoint(CURSOR_BASE_SIDE_PX, ENLARGED_SIDE_PX)
    );

    assert!(ctrl.set_enlargement(0, router.pointer(), &mut c));
    c.composite();
    assert_eq!(c.cursor_bounds(), Some(plain));
    assert_eq!(
        frame_pixels(&c),
        before,
        "the resting pointer is the cached one"
    );
    assert_eq!(ctrl.cache_stats().invalidations(), invalidations);
}

#[test]
fn an_enlarged_pointer_stays_enlarged_across_a_change_of_shape() {
    let mut c = new_compositor(mode(400, 400), BLUE).expect("compositor");
    let win = c.add_window(Point::new(200, 200), opaque(100, 100, RED));
    assert!(c.set_window_cursor(win, CursorHint::Shape(CursorKind::Text)));
    let mut router = InputRouter::new();
    let mut ctrl = CursorController::new(test_cursor_cache());
    router.handle(moved(50, 50), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    assert!(ctrl.set_enlargement(FULLY_ENLARGED, router.pointer(), &mut c));

    router.handle(moved(250, 250), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    assert_eq!(ctrl.kind(), CursorKind::Text);
    assert_eq!(
        c.cursor_bounds().expect("a cursor is shown").width,
        ENLARGED_SIDE_PX
    );
}

#[test]
fn a_step_that_keeps_the_pointers_pixel_side_redraws_nothing() {
    let mut c = new_compositor(mode(400, 400), BLUE).expect("compositor");
    let mut router = InputRouter::new();
    let mut ctrl = CursorController::new(test_cursor_cache());
    router.handle(moved(100, 100), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    let span = u64::from(ENLARGED_SIDE_PX - CURSOR_BASE_SIDE_PX);
    let side = |permille: u16| span * u64::from(permille) / u64::from(FULLY_ENLARGED);
    let (from, to) = (FULLY_ENLARGED / 2, FULLY_ENLARGED / 2 + 1);
    assert_eq!(side(from), side(to), "both steps draw one side");
    assert!(ctrl.set_enlargement(from, router.pointer(), &mut c));
    c.composite();
    let drawn = c.cursor_bounds();
    assert!(!ctrl.set_enlargement(to, router.pointer(), &mut c));
    assert!(!c.has_damage(), "the pointer is not drawn again");
    assert_eq!(c.cursor_bounds(), drawn);
    assert!(
        !ctrl.refresh(router.pointer(), &router, &mut c),
        "nor redrawn by the next refresh"
    );
    assert!(ctrl.set_enlargement(FULLY_ENLARGED, router.pointer(), &mut c));
    assert_eq!(
        c.cursor_bounds().expect("a cursor is shown").width,
        ENLARGED_SIDE_PX
    );
    assert!(ctrl.set_enlargement(0, router.pointer(), &mut c));
    assert_eq!(
        c.cursor_bounds().expect("a cursor is shown").width,
        CURSOR_BASE_SIDE_PX,
        "at rest it is its own image again"
    );
}

#[test]
fn a_pointer_already_drawn_large_grows_half_again() {
    let mut c = new_compositor(mode(400, 400), BLUE).expect("compositor");
    let mut router = InputRouter::new();
    let mut ctrl = CursorController::new(test_cursor_cache());
    router.handle(moved(100, 100), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    let large = CURSOR_BASE_SIDE_PX * 3;
    assert!(ctrl.set_logical_side(large, router.pointer(), &mut c));
    assert!(ctrl.set_enlargement(FULLY_ENLARGED, router.pointer(), &mut c));
    assert_eq!(
        c.cursor_bounds().expect("a cursor is shown").width,
        large * 3 / 2
    );
}

#[test]
fn no_band_drops_the_cursor_cache_below_its_reserve() {
    // A gauge private to this test: it moves the band, and the shared one
    // must stay at normal for the tests running beside it.
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    PRESSURE.report(PressureBand::Normal);

    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let win = c.add_window(Point::new(10, 10), opaque(30, 30, RED));
    assert!(c.set_window_cursor(win, CursorHint::Shape(CursorKind::Text)));
    let mut router = InputRouter::new();
    let mut ctrl = CursorController::new(cursor_cache(
        TEST_SEAT,
        TEST_FB_BYTES,
        &PRESSURE,
        &TEST_SINK,
    ));

    router.handle(moved(70, 70), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    assert_eq!(ctrl.cache_len(), 1);
    assert!(ctrl.cache_bytes() > 0);

    // The whole cursor budget is below the shared UI reserve on this output,
    // so no band empties it: a pointer that had to be re-rasterised on every
    // sample would cost the desktop a rasterisation pass per motion event
    // exactly when it can least afford one.
    let held = ctrl.cache_bytes();
    for band in [
        PressureBand::Mild,
        PressureBand::Moderate,
        PressureBand::Severe,
        PressureBand::Critical,
    ] {
        PRESSURE.report(band);
        assert_eq!(ctrl.trim(), 0, "{band:?} took the cursor reserve");
        assert_eq!(ctrl.cache_len(), 1, "{band:?}");
        assert_eq!(ctrl.cache_bytes(), held, "{band:?}");
    }

    // A different shape is still drawn correctly, and still retained: the
    // reserve is fillable, not merely keepable.
    router.handle(moved(20, 20), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    assert_eq!(ctrl.kind(), CursorKind::Text);
    assert!(c.cursor_bounds().is_some());
    assert!(ctrl.cache_len() >= 1, "the reserve still admits");
}

#[test]
fn the_cursor_cache_budget_follows_the_output_it_was_built_for() {
    // The budget is derived from the output's own frame size, so a tiny
    // panel is allowed a tiny cache and a large display a large one —
    // never one hand-picked ceiling for both. A 64x64 output's whole
    // frame is smaller than a single rasterised cursor, so nothing may
    // be retained, while the 1080p output of the other tests retains
    // normally.
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let mut router = InputRouter::new();
    let tiny_output_bytes = 64 * 64 * 4;
    let mut ctrl = CursorController::new(cursor_cache(
        TEST_SEAT,
        tiny_output_bytes,
        &NORMAL_PRESSURE,
        &TEST_SINK,
    ));
    NORMAL_PRESSURE.report(PressureBand::Normal);

    router.handle(moved(70, 70), &mut c, T0);
    assert!(
        ctrl.refresh(router.pointer(), &router, &mut c),
        "the cursor is still drawn"
    );
    assert!(c.cursor_bounds().is_some());
    assert_eq!(
        ctrl.cache_len(),
        0,
        "an output too small to budget a cursor retains none"
    );
    assert!(ctrl.cache_stats().refusals() >= 1);
}

#[test]
fn teardown_releases_every_cached_cursor() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let mut router = InputRouter::new();
    let mut ctrl = CursorController::new(test_cursor_cache());
    router.handle(moved(70, 70), &mut c, T0);
    assert!(ctrl.refresh(router.pointer(), &router, &mut c));
    assert_eq!(ctrl.cache_len(), 1);

    ctrl.teardown();
    assert_eq!(ctrl.cache_len(), 0);
    assert_eq!(ctrl.cache_bytes(), 0);
    assert_eq!(ctrl.cache_stats().teardowns(), 1);
}

// ---- window furniture under the reclaim model -----------------------
//
// The four furniture strips live in a bounded, pressure-governed cache the
// compositor owns rather than in each window. These tests pin the two
// properties that make it worth doing — the desktop's furniture is bounded
// and given back under pressure — and the one that makes it safe: the cache
// is an accelerator, so the composited pixels are the same whether it is
// warm, empty, or refusing everything.

/// A decorated, titled window of `client` size placed at `(x, y)`.
fn titled_window(c: &mut Compositor, x: i32, y: i32, client: u32, title: &str) -> WindowId {
    let id = c.add_window(Point::new(x, y), opaque(client, client, RED));
    assert!(c.set_window_frame(id, WindowFrame::new(decorated())));
    assert!(c.set_window_title(id, title));
    id
}

/// Whether client-space `point` lies where a decorated window's own rim curves
/// through its client area: within the theme's window corner radius of both a
/// vertical and a horizontal client edge, at this compositor's scale.
///
/// The frame owns those pixels — the client is clipped out of them so the curve
/// the rim traces is what shows there — so a test asking what the *client*
/// draws asks outside them. An arc reaches no further than its radius from a
/// corner, so content bleeding anywhere else cannot hide behind this.
fn in_a_client_corner(c: &Compositor, client: Rect, point: Point) -> bool {
    let radius = c
        .scale()
        .scale_length(c.theme().metrics().window_corner_radius)
        .cast_signed();
    let dx = (point.x - client.left()).min(client.right() - 1 - point.x);
    let dy = (point.y - client.top()).min(client.bottom() - 1 - point.y);
    dx < radius && dy < radius
}

/// The bytes one such window's furniture costs the cache, measured rather
/// than assumed, so a budget expressed in whole entries stays correct when
/// the theme's band metrics change.
fn one_window_chrome_bytes() -> usize {
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    titled_window(&mut c, 20, 20, 60, "measure");
    c.composite();
    assert_eq!(c.chrome_cache_len(), 1);
    c.chrome_cache_bytes()
}

#[test]
fn retained_furniture_never_exceeds_the_one_screenful_ceiling() {
    // Far more decorated windows than a screenful of furniture can hold:
    // the cache admits what fits and evicts the rest, so the desktop's
    // retained chrome is bounded by the output rather than by how many
    // windows the user happens to have open.
    let ceiling = 320 * 240 * 4;
    let mut c = Compositor::new(
        mode(320, 240),
        Theme::dark(),
        chrome_cache(TEST_SEAT, ceiling, &NORMAL_PRESSURE, &TEST_SINK),
        test_frost_cache(),
        &NORMAL_PRESSURE,
    )
    .expect("compositor");
    c.set_background(BLUE);
    NORMAL_PRESSURE.report(PressureBand::Normal);

    for index in 0..40 {
        let offset = (index % 8) * 8;
        titled_window(&mut c, offset, offset, 120, "window");
        c.composite();
        assert!(
            c.chrome_cache_bytes() <= ceiling,
            "retained furniture {} passed the one-screenful ceiling {ceiling} \
             after {} windows",
            c.chrome_cache_bytes(),
            index + 1
        );
    }
    assert!(
        c.chrome_cache_len() < 40,
        "a bounded cache cannot have retained every window's furniture"
    );
    assert!(c.chrome_cache_stats().evictions() > 0);
}

/// The furniture a screenful bounds is held to the screen the compositor now
/// draws: an output that shrank to a quarter of the furniture gives the rest
/// back at once, oldest first.
#[test]
fn rescaled_furniture_is_held_to_the_new_screenful() {
    let ceiling = 320 * 240 * 4;
    let mut c = Compositor::new(
        mode(320, 240),
        Theme::dark(),
        chrome_cache(TEST_SEAT, ceiling, &NORMAL_PRESSURE, &TEST_SINK),
        test_frost_cache(),
        &NORMAL_PRESSURE,
    )
    .expect("compositor");
    NORMAL_PRESSURE.report(PressureBand::Normal);
    for index in 0..4 {
        titled_window(&mut c, index * 8, index * 8, 60, "window");
    }
    c.composite();
    let held = c.chrome_cache_bytes();
    assert!(held > 0);

    let smaller = held / 4;
    c.rescale_caches(smaller, 0);
    assert!(
        c.chrome_cache_bytes() <= tairix_reclaim::screenful_ui_budget(smaller).hard(),
        "the furniture fits the new screenful"
    );
    assert!(c.chrome_cache_bytes() < held);
}

#[test]
fn a_scale_change_drops_every_window_s_furniture() {
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    for index in 0..3 {
        titled_window(&mut c, index * 8, index * 8, 40, "window");
    }
    c.composite();
    assert_eq!(c.chrome_cache_len(), 3);
    assert_eq!(c.chrome_cache_stats().misses(), 3);
    assert_eq!(c.chrome_cache_stats().invalidations(), 0);

    // A new density re-renders every frame, so the epoch moves and the
    // whole cache goes at once — one invalidation, not three.
    assert!(c.set_scale(Scale::from_percent(200).expect("scale")));
    c.composite();
    assert_eq!(c.chrome_cache_stats().invalidations(), 1);
    assert_eq!(c.chrome_cache_stats().misses(), 6);
    assert_eq!(c.chrome_cache_len(), 3);
}

#[test]
fn a_theme_change_drops_every_window_s_furniture() {
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    for index in 0..3 {
        titled_window(&mut c, index * 8, index * 8, 40, "window");
    }
    c.composite();
    assert_eq!(c.chrome_cache_len(), 3);
    assert_eq!(c.chrome_cache_stats().misses(), 3);

    assert!(c.set_theme(Theme::light()));
    c.composite();
    assert_eq!(c.chrome_cache_stats().invalidations(), 1);
    assert_eq!(c.chrome_cache_stats().misses(), 6);
}

#[test]
fn a_theme_swap_that_keeps_the_id_still_drops_the_furniture() {
    // Two distinct themes may share a `ThemeId` — a high-contrast variant
    // of the built-in dark theme keeps `ThemeId::DARK` — so the epoch
    // cannot be keyed on the id: stale furniture would be a wrong pixel,
    // not a missed hit.
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let id = titled_window(&mut c, 20, 20, 60, "contrast");
    c.composite();
    assert!(c.chrome_resident(id));

    let variant = with_contrast(&Theme::dark(), Contrast::High);
    assert_eq!(variant.id(), Theme::dark().id());
    assert!(c.set_theme(variant));
    assert!(
        !c.chrome_resident(id),
        "furniture painted under the previous palette must not be served"
    );
}

#[test]
fn a_title_change_invalidates_only_that_window_s_furniture() {
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let first = titled_window(&mut c, 10, 10, 40, "first");
    let second = titled_window(&mut c, 90, 10, 40, "second");
    let third = titled_window(&mut c, 170, 10, 40, "third");
    c.composite();
    assert_eq!(c.chrome_cache_len(), 3);

    assert!(c.set_window_title(second, "renamed"));
    assert_eq!(c.chrome_cache_len(), 2);
    assert!(c.chrome_resident(first));
    assert!(!c.chrome_resident(second));
    assert!(c.chrome_resident(third));

    // Only the renamed window is re-rendered on the next frame.
    c.composite();
    assert_eq!(c.chrome_cache_stats().misses(), 4);
    assert_eq!(c.chrome_cache_len(), 3);
}

#[test]
fn re_setting_the_title_a_window_already_wears_repaints_nothing() {
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let id = titled_window(&mut c, 10, 10, 40, "Documents");
    composite_checked(&mut c);
    assert!(c.chrome_resident(id));

    assert!(
        c.set_window_title(id, "Documents"),
        "the window is decorated"
    );
    assert!(!c.has_damage(), "the title bar already reads that");
    assert!(
        c.chrome_resident(id),
        "and the furniture rendered from it still stands"
    );
}

/// A point inside `rect`, one pixel in from its top-left corner — enough to
/// land a pointer sample on the thing without depending on its extent.
fn inside(rect: Rect) -> Point {
    Point::new(rect.left() + 1, rect.top() + 1)
}

/// The laid-out title bar of a decorated window in screen coordinates: the
/// same geometry the frame paints and hit-tests with.
fn title_layout(c: &Compositor, id: WindowId) -> tairix_controls::TitleBarLayout {
    let window = c.window(id).expect("window");
    let frame = c.window_frame(id).expect("decorated");
    let band = frame
        .layout(window.bounds(), c.scale(), c.theme())
        .title_bar;
    frame.title_bar().layout(band, c.scale(), c.theme())
}

/// The screen rect of one window-command control of a decorated window,
/// resolved through the same layout the frame paints and hit-tests with.
fn command_rect(c: &Compositor, id: WindowId, kind: WindowControlKind) -> Rect {
    title_layout(c, id)
        .controls()
        .iter()
        .find(|(k, _)| *k == kind)
        .map(|(_, rect)| *rect)
        .expect("every command is laid out")
}

#[test]
fn a_pointer_sample_crossing_the_drag_region_repaints_nothing() {
    // Moving the pointer across a title bar changes no furniture pixel: the
    // drag region has no hover look. It must therefore neither mark damage nor
    // cost the window its rendered furniture — the alternative is a full chrome
    // re-render and a four-band recomposite per input sample.
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    // Wide enough to leave a real drag span between the two command clusters.
    let id = titled_window(&mut c, 10, 10, 180, "Documents");
    composite_checked(&mut c);
    assert!(c.chrome_resident(id));

    // Just past the leading cluster, at mid-height: the band's corners are
    // commands, and a sample on one of those is a hover, not idle motion.
    let layout = title_layout(&c, id);
    let drag = layout.drag;
    let origin = Point::new(drag.left(), i32::midpoint(drag.top(), drag.bottom()));
    assert!(
        origin.x + 8 < drag.right(),
        "the samples must stay inside the drag span"
    );
    for step in 0..8 {
        assert_eq!(
            c.frame_pointer(id, &moved(origin.x + step, origin.y)),
            None,
            "a drag-region sample produces no furniture event"
        );
        assert!(!c.has_damage(), "…and no repaint");
        assert!(c.chrome_resident(id), "…and keeps its rendered furniture");
    }
}

#[test]
fn entering_a_command_control_repaints_that_control_alone() {
    // A hover that reaches a command button is a real pixel change, so it does
    // cost a repaint — of that button, not of the band it sits in and never of
    // the client area.
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let id = titled_window(&mut c, 10, 10, 120, "Documents");
    composite_checked(&mut c);

    let close = command_rect(&c, id, WindowControlKind::Close);
    let over = inside(close);
    assert_eq!(c.frame_pointer(id, &moved(over.x, over.y)), None);
    assert!(
        !c.chrome_resident(id),
        "the furniture the hover invalidated must be dropped, not served stale"
    );

    let region = composite_checked(&mut c);
    assert_eq!(region.rects(), [close], "exactly the control that lit up");
    assert!(c.chrome_resident(id), "and re-rendered for the next frame");

    // The same sample again is idle motion: the look is already hover.
    assert_eq!(c.frame_pointer(id, &moved(over.x, over.y)), None);
    assert!(!c.has_damage(), "a repeated sample changes nothing");
    assert!(c.chrome_resident(id));
}

#[test]
fn a_focus_change_invalidates_only_that_window_s_furniture() {
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let first = titled_window(&mut c, 10, 10, 40, "first");
    let second = titled_window(&mut c, 90, 10, 40, "second");
    c.composite();
    assert_eq!(c.chrome_cache_len(), 2);

    c.follow_focus(Some(second));
    assert!(!c.chrome_resident(first));
    assert!(c.chrome_resident(second));
}

#[test]
fn re_asserting_the_activation_a_frame_already_shows_repaints_nothing() {
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let id = titled_window(&mut c, 10, 10, 40, "active");
    composite_checked(&mut c);
    assert!(c.chrome_resident(id));

    c.follow_focus(Some(id));
    assert!(!c.has_damage(), "it already wears the active frame");
    assert!(c.chrome_resident(id));

    c.follow_focus(None);
    composite_checked(&mut c);
    c.follow_focus(None);
    assert!(!c.has_damage(), "it already wears the inactive frame");
    assert!(c.chrome_resident(id));
}

#[test]
fn an_attention_request_survives_being_told_it_is_inactive_again() {
    // Deactivating an attention-requesting frame leaves it requesting, so the
    // second call really is a no-op — and the first must not quiet it either.
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let id = titled_window(&mut c, 10, 10, 40, "attention");
    let attention = WindowFurnitureState {
        activation: WindowActivationState::AttentionRequested,
        ..decorated()
    };
    assert!(c.set_window_frame(id, WindowFrame::new(attention)));
    assert!(c.set_window_title(id, "attention"));
    composite_checked(&mut c);

    c.follow_focus(None);
    assert_eq!(
        c.window_frame(id).map(|f| f.furniture().activation),
        Some(WindowActivationState::AttentionRequested)
    );
    assert!(
        !c.has_damage(),
        "an attention request is already not active"
    );
    assert!(c.chrome_resident(id));
}

#[test]
fn a_resize_invalidates_only_that_window_s_furniture() {
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let first = titled_window(&mut c, 10, 10, 40, "first");
    let second = titled_window(&mut c, 150, 10, 40, "second");
    c.composite();
    assert_eq!(c.chrome_cache_len(), 2);

    let outer = c.window(first).expect("window").bounds();
    assert!(c.resize_window(
        first,
        Rect::new(
            outer.left(),
            outer.top(),
            outer.width + 20,
            outer.height + 20
        )
    ));
    assert!(!c.chrome_resident(first));
    assert!(c.chrome_resident(second));
}

/// A resize to the geometry a window already has is accepted and costs
/// nothing — no damage, and its rendered furniture stays.
///
/// An interactive drag asks for a rectangle per pointer sample, and most
/// samples do not move the grabbed edge: a horizontal edge drag with any
/// vertical wobble recomputes the same rectangle, and a drag held at the
/// window's minimum recomputes it for as long as it is held. Reporting those
/// as changes re-rendered a whole window's furniture and recomposited it, per
/// sample, for a geometry nobody could see change — while the drag still has
/// to be told the window is alive, so the accepted/refused answer cannot
/// carry the change (a refusal ends the grab).
#[test]
fn a_resize_to_the_geometry_already_in_force_costs_nothing() {
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let id = titled_window(&mut c, 10, 10, 40, "steady");
    let outer = c.window(id).expect("window").bounds();
    let client = c.window_client_rect(id).expect("decorated");
    c.composite();
    assert!(c.chrome_resident(id));

    assert!(
        c.resize_window(id, outer),
        "the window is alive and the size is acceptable"
    );
    assert!(
        !c.has_damage(),
        "an outer resize to nowhere repaints nothing"
    );
    assert!(c.chrome_resident(id));

    assert!(c.resize_window_client(id, client.width, client.height));
    assert!(
        !c.has_damage(),
        "and neither does the app re-mapping the size it already had"
    );
    assert!(c.chrome_resident(id));
    assert_eq!(c.window(id).expect("window").bounds(), outer);

    // A real change still repaints, so this is not a resize that stopped
    // working.
    assert!(c.resize_window_client(id, client.width + 8, client.height));
    assert!(c.has_damage());
    assert!(!c.chrome_resident(id));
}

#[test]
fn no_band_drops_the_chrome_cache_below_its_reserve() {
    // A gauge private to this test: it moves the band, and the shared one
    // must stay at normal for the tests running beside it.
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    PRESSURE.report(PressureBand::Normal);

    let mut c = Compositor::new(
        mode(320, 240),
        Theme::dark(),
        chrome_cache(TEST_SEAT, TEST_FB_BYTES, &PRESSURE, &TEST_SINK),
        screenful_frost_cache(TEST_FB_BYTES, &PRESSURE),
        &PRESSURE,
    )
    .expect("compositor");
    c.set_background(BLUE);
    let id = titled_window(&mut c, 20, 20, 120, "pressed");
    c.composite();
    assert_eq!(c.chrome_cache_len(), 1);
    assert!(c.chrome_cache_bytes() > 0);
    let warm = c.frame().to_vec();

    // One window's furniture is far inside the shared UI reserve, so no band
    // takes it: a desktop re-rendering every strip per frame is what pressure
    // must not produce.
    let held = c.chrome_cache_bytes();
    for band in [
        PressureBand::Mild,
        PressureBand::Moderate,
        PressureBand::Severe,
        PressureBand::Critical,
    ] {
        PRESSURE.report(band);
        assert_eq!(c.trim_chrome(), 0, "{band:?} took the chrome reserve");
        assert_eq!(c.chrome_cache_len(), 1, "{band:?}");
        assert_eq!(c.chrome_cache_bytes(), held, "{band:?}");
    }

    // And the frame is the same either way, which is the guarantee that makes
    // the retention an optimisation rather than a behaviour.
    repaint_everything(&mut c);
    assert_eq!(c.frame(), &warm[..], "pressure must not change a pixel");
    assert!(
        c.chrome_resident(id),
        "the reserve still holds the furniture"
    );
}

/// Force a full repaint without disturbing the scene: two background
/// changes damage the whole screen and land back on the colour that was
/// already there.
fn repaint_everything(c: &mut Compositor) {
    let background = c.background();
    let other = Color::rgb(0, 255, 0);
    assert_ne!(background, other);
    assert!(c.set_background(other));
    assert!(c.set_background(background));
    c.composite();
}

#[test]
fn the_composited_frame_is_identical_warm_empty_and_uncacheable() {
    // The proof that the cache is an accelerator and never a correctness
    // requirement: the same scene composites to the same bytes whether
    // its furniture is retained, has just been thrown away, or can never
    // be retained at all.
    let scene = |c: &mut Compositor| {
        titled_window(c, 10, 10, 60, "alpha");
        titled_window(c, 120, 40, 80, "beta");
        let hidden = titled_window(c, 40, 120, 50, "gamma");
        assert!(c.set_visible(hidden, false));
    };

    let mut warm = new_compositor(mode(320, 240), BLUE).expect("compositor");
    scene(&mut warm);
    warm.composite();
    repaint_everything(&mut warm);
    assert!(warm.chrome_cache_stats().hits() > 0, "the cache is warm");

    let mut emptied = new_compositor(mode(320, 240), BLUE).expect("compositor");
    scene(&mut emptied);
    emptied.composite();
    emptied.teardown_chrome();
    assert_eq!(emptied.chrome_cache_len(), 0);
    repaint_everything(&mut emptied);

    let mut uncacheable = Compositor::new(
        mode(320, 240),
        Theme::dark(),
        chrome_cache(TEST_SEAT, 0, &NORMAL_PRESSURE, &TEST_SINK),
        test_frost_cache(),
        &NORMAL_PRESSURE,
    )
    .expect("compositor");
    uncacheable.set_background(BLUE);
    NORMAL_PRESSURE.report(PressureBand::Normal);
    scene(&mut uncacheable);
    uncacheable.composite();
    assert_eq!(
        uncacheable.chrome_cache_len(),
        0,
        "a zero budget must retain nothing"
    );
    assert!(uncacheable.chrome_cache_stats().refusals() >= 2);

    assert_eq!(warm.frame(), emptied.frame());
    assert_eq!(warm.frame(), uncacheable.frame());
}

#[test]
fn tearing_the_chrome_cache_down_overwrites_the_retained_strips() {
    // Furniture carries the window's title, so releasing it is a wipe,
    // not a drop. The wipe the cache performs on release is this one:
    // observing it here is the only way to see bytes whose allocation is
    // freed the instant afterwards.
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let id = titled_window(&mut c, 20, 20, 120, "Secret Document");
    c.composite();
    assert_eq!(c.chrome_cache_len(), 1);
    assert!(c.chrome_cache_bytes() > 0);

    let mut chrome = c
        .window(id)
        .expect("window")
        .render_chrome(c.scale(), c.theme())
        .expect("chrome renders");
    assert!(chrome.payload_bytes() > 0);
    let bands = c.window(id).expect("window").furniture_bands();
    let drawn = |chrome: &WindowChrome| {
        (0..bands[0].height).any(|y| chrome.top_row(y).iter().any(|p| *p != Pixel::TRANSPARENT))
    };
    assert!(drawn(&chrome), "the title band starts with painted pixels");

    chrome.wipe();
    assert!(!drawn(&chrome), "every title-band byte must be overwritten");
    for y in 0..bands[1].height {
        assert!(chrome
            .bottom_row(y)
            .iter()
            .all(|p| *p == Pixel::TRANSPARENT));
    }
    for y in 0..bands[2].height {
        assert!(chrome.left_row(y).iter().all(|p| *p == Pixel::TRANSPARENT));
        assert!(chrome.right_row(y).iter().all(|p| *p == Pixel::TRANSPARENT));
    }

    c.teardown_chrome();
    assert_eq!(c.chrome_cache_len(), 0);
    assert_eq!(c.chrome_cache_bytes(), 0);
    assert_eq!(c.chrome_cache_stats().teardowns(), 1);
}

#[test]
fn a_hidden_window_s_furniture_is_evicted_before_a_visible_one_s() {
    // Eviction takes the least recently *composited* entry, and a hidden
    // window is not composited — so the furniture of a minimised window
    // is what a full cache gives back, never that of the window the user
    // is looking at.
    let entry = one_window_chrome_bytes();
    // A ceiling that holds two windows' furniture and forces exactly one
    // eviction when a third arrives.
    let ceiling = entry * 14 / 5;
    let mut c = Compositor::new(
        mode(320, 240),
        Theme::dark(),
        chrome_cache(TEST_SEAT, ceiling, &NORMAL_PRESSURE, &TEST_SINK),
        test_frost_cache(),
        &NORMAL_PRESSURE,
    )
    .expect("compositor");
    c.set_background(BLUE);
    NORMAL_PRESSURE.report(PressureBand::Normal);

    let minimised = titled_window(&mut c, 10, 10, 60, "minimised");
    let visible = titled_window(&mut c, 150, 10, 60, "visible");
    c.composite();
    assert!(c.chrome_resident(minimised));
    assert!(c.chrome_resident(visible));

    // Minimise the first and compose again: the visible one is touched,
    // the hidden one is not, so it becomes the oldest entry.
    assert!(c.set_visible(minimised, false));
    c.composite();
    assert!(
        c.chrome_resident(minimised),
        "hiding retains, it does not evict"
    );

    let newcomer = titled_window(&mut c, 10, 120, 60, "newcomer");
    c.composite();
    assert!(
        !c.chrome_resident(minimised),
        "the minimised window's furniture is what a full cache gives back"
    );
    assert!(
        c.chrome_resident(visible),
        "the visible window's furniture must survive"
    );
    assert!(c.chrome_resident(newcomer));
}

// ---- retained backdrops ----------------------------------------------

/// One scene composed three ways: reusing retained frosts, blurring afresh
/// every frame, and with no frost budget at all, so that every frost is
/// recomputed where each frame needs it.
///
/// Every operation is applied to all three compositors and every frame is
/// compared byte for byte, so a frost the reuse path kept when something
/// beneath it changed, or a local frost that read the wrong backdrop past the
/// damage, shows up as a differing pixel rather than as a plausible-looking
/// screenshot. The back buffer is compared as well as the scan-out frame,
/// because a frost reads the back buffer: a difference there would go
/// unnoticed for a frame and surface later.
struct BothWays {
    reusing: Compositor,
    blurring: Compositor,
    unretained: Compositor,
}

impl BothWays {
    fn new(mode: DisplayMode) -> Self {
        let reusing = new_compositor(mode, BLUE).expect("compositor");
        let mut blurring = new_compositor(mode, BLUE).expect("compositor");
        blurring.set_frost_reuse(false);
        let unretained = unbudgeted_compositor(mode);
        Self {
            reusing,
            blurring,
            unretained,
        }
    }

    /// Apply `act` to every compositor, asserting they agree on what it
    /// returned — window ids are handed out in order, so the stacks stay
    /// identical — and hand that back.
    fn both<T>(&mut self, act: impl Fn(&mut Compositor) -> T) -> T
    where
        T: core::fmt::Debug + PartialEq,
    {
        let reusing = act(&mut self.reusing);
        let blurring = act(&mut self.blurring);
        let unretained = act(&mut self.unretained);
        assert_eq!(reusing, blurring, "the compositors took different paths");
        assert_eq!(reusing, unretained, "the compositors took different paths");
        reusing
    }

    /// Composite all three and require the results to be identical.
    fn settle(&mut self, step: &str) {
        let reused = self.reusing.composite();
        let blurred = self.blurring.composite();
        let local = self.unretained.composite();
        assert_eq!(
            self.reusing.frame(),
            self.blurring.frame(),
            "scan-out differs after {step} (reused {reused:?}, blurred {blurred:?})"
        );
        assert_eq!(
            self.reusing.back_buffer().pixels(),
            self.blurring.back_buffer().pixels(),
            "back buffer differs after {step}"
        );
        assert_eq!(
            self.reusing.frame(),
            self.unretained.frame(),
            "scan-out differs with nothing retained after {step} (recomposed {local:?})"
        );
        assert_eq!(
            self.reusing.back_buffer().pixels(),
            self.unretained.back_buffer().pixels(),
            "back buffer differs with nothing retained after {step}"
        );
        assert_eq!(
            self.unretained.frost_cache_len(),
            0,
            "a compositor with no frost budget retained one"
        );
    }
}

/// A compositor whose frost cache holds nothing at any band, so every frost it
/// draws is one the ration refused.
pub(crate) fn unbudgeted_compositor(mode: DisplayMode) -> Compositor {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let mut compositor = Compositor::new(
        mode,
        Theme::dark(),
        test_chrome_cache(),
        frost_cache(TEST_SEAT, 0, 0, &NORMAL_PRESSURE, &TEST_SINK),
        &NORMAL_PRESSURE,
    )
    .expect("compositor");
    compositor.set_background(BLUE);
    compositor
}

#[test]
fn every_change_around_a_frosted_window_composes_the_frame_a_fresh_blur_would() {
    let mut both = BothWays::new(mode(40, 24));
    let under = both.both(|c| add_client_window(c, Point::ORIGIN, &opaque(40, 24, GREEN)));
    let glass = both.both(|c| add_client_window(c, Point::new(6, 4), &clear(20, 14)));
    let over = both.both(|c| c.add_window(Point::new(30, 2), opaque(8, 8, RED)));
    both.both(|c| c.set_backdrop_blur(glass, 3));
    both.settle("the first frost");

    // The window's own content: the case the whole cache exists for.
    both.both(|c| present_content(c, glass, paint_dot));
    both.settle("the frosted window's own content");

    // The cursor, above every window.
    both.both(|c| {
        c.set_cursor(solid_cursor(4, RED), Point::new(12, 9));
        true
    });
    both.settle("a cursor over the frost");
    both.both(|c| c.move_cursor(Point::new(14, 10)));
    both.settle("a cursor moved over the frost");

    // The screen reveal, applied only as a pixel is encoded.
    both.both(|c| c.set_reveal(128));
    both.settle("a partial reveal");
    both.both(|c| c.set_reveal(u8::MAX));
    both.settle("a full reveal");

    // A window above it: nothing the frost reads, including while it is
    // dragged right across the frosted rectangle. It is left overlapping, so
    // every step below runs with a window above the frost.
    both.both(|c| c.move_window(over, Point::new(31, 2)));
    both.settle("the window above moved");
    both.both(|c| c.move_window(over, Point::new(20, 6)));
    both.settle("the window above dragged onto the frost");
    both.both(|c| c.move_window(over, Point::new(14, 8)));
    both.settle("the window above dragged across the frost");

    // Everything below it, which the frost does read.
    both.both(|c| present_content(c, under, paint_dot));
    both.settle("the window below presented");
    both.both(|c| c.move_window(under, Point::new(1, 0)));
    both.settle("the window below moved");
    both.both(|c| c.set_opacity(under, 128));
    both.settle("the window below faded");
    both.both(|c| c.set_visible(under, false));
    both.settle("the window below hidden");
    both.both(|c| c.set_visible(under, true));
    both.settle("the window below shown");
    both.both(|c| c.set_background(RED));
    both.settle("the root fill recoloured");
    both.both(|c| {
        let whole = Region::from(c.screen_rect());
        c.repaint_desktop(&whole, |surface, rects| {
            paint_marked_rects(surface, rects, GREEN);
        })
    });
    both.settle("the desktop layer repainted");
    both.both(|c| {
        let mut area = Region::new();
        area.add(Rect::new(4, 3, 9, 6));
        c.repaint_desktop(&area, |surface, rects| {
            paint_marked_rects(surface, rects, BLUE);
        })
    });
    both.settle("part of the desktop layer repainted");

    // The frosted window's own geometry, shape, radius, and density.
    both.both(|c| c.move_window(glass, Point::new(7, 5)));
    both.settle("the frost moved");
    both.both(|c| c.resize_window_client(glass, 22, 12));
    both.settle("the frost resized");
    both.both(|c| c.set_corners(glass, Corners::Rounded { radius: 5 }));
    both.settle("the frost rounded");
    both.both(|c| c.set_backdrop_blur(glass, 2));
    both.settle("the radius changed");
    both.both(|c| c.set_scale(Scale::from_percent(200).expect("valid scale")));
    both.settle("the density changed");
    both.both(|c| c.set_scale(Scale::ONE));
    both.settle("the density restored");

    // Restacking, which changes what is beneath the frost and what the frost
    // is beneath.
    both.both(|c| c.raise(glass));
    both.settle("the frost raised");
    both.both(|c| c.lower(glass));
    both.settle("the frost lowered");
    both.both(|c| c.raise(over));
    both.settle("the window above raised");

    // A second frost overlapping the first, so each reads what the other wrote.
    let second = both.both(|c| add_client_window(c, Point::new(18, 8), &clear(16, 12)));
    both.both(|c| c.set_backdrop_blur(second, 4));
    both.settle("a second overlapping frost");
    both.both(|c| present_content(c, second, paint_dot));
    both.settle("the second frost's own content");
    both.both(|c| present_content(c, under, paint_dot));
    both.settle("under both frosts");
    both.both(|c| c.move_window(second, Point::new(20, 9)));
    both.settle("the second frost moved");

    // A frost hanging off the screen edge, so its rectangle is clipped.
    both.both(|c| c.move_window(glass, Point::new(-6, -4)));
    both.settle("the frost partly off screen");
    both.both(|c| present_content(c, glass, paint_dot));
    both.settle("the clipped frost's own content");

    // The theme, the mode, and finally taking the windows away.
    both.both(|c| c.set_theme(Theme::light()));
    both.settle("a theme switch");
    both.both(|c| c.set_mode(mode(32, 20)));
    both.settle("a mode change");
    both.both(|c| c.remove(second));
    both.settle("the second frost removed");
    both.both(|c| c.remove(glass));
    both.settle("the last frost removed");
}

/// Dragging a frosted window keeps its blur in the buffer it already holds.
///
/// The first step gives the field its margin, which is one new buffer; every
/// step after it moves inside the margin or shifts the field across it, in
/// place. Building a new field per sample instead would free a screen-scale
/// buffer and ask for an identical one — on a real display, megabytes of
/// allocator traffic on the frame path, and with it a page's worth of map,
/// unmap and cross-CPU TLB shootdown per kilobyte.
///
/// A charge is what makes that observable: admitting a value charges the
/// ledger, renewing one in place does not. So the drag below adds one
/// insertion and no more, while `BothWays` holds the pixels to what a fresh
/// blur would have written.
#[test]
fn dragging_a_frosted_window_reuses_its_retained_buffer() {
    let mut both = BothWays::new(mode(40, 24));
    both.both(|c| c.add_window(Point::ORIGIN, opaque(40, 24, GREEN)));
    let glass = both.both(|c| c.add_window(Point::new(6, 4), clear(20, 14)));
    both.both(|c| c.set_backdrop_blur(glass, 3));
    both.settle("the first frost");
    assert!(both.reusing.frost_resident(glass), "its blur is retained");
    let insertions = both.reusing.frost_cache_stats().insertions();
    both.both(|c| c.move_window(glass, Point::new(7, 5)));
    both.settle("the first step of the drag");
    assert_eq!(
        both.reusing.frost_cache_stats().insertions(),
        insertions + 1,
        "the first step gives the field its margin"
    );

    let (bytes, insertions) = (
        both.reusing.frost_cache_bytes(),
        both.reusing.frost_cache_stats().insertions(),
    );
    for step in 2..=12 {
        both.both(|c| c.move_window(glass, Point::new(6 + step, 4 + step)));
        both.settle("a drag step");
        assert!(
            both.reusing.frost_resident(glass),
            "step {step}: the field must survive its own window's move"
        );
        assert_eq!(
            both.reusing.frost_cache_stats().insertions(),
            insertions,
            "step {step}: a drag must charge no new buffer"
        );
        assert_eq!(
            both.reusing.frost_cache_bytes(),
            bytes,
            "step {step}: the field is the same size throughout"
        );
    }
}

#[test]
fn a_frost_pushed_further_off_screen_is_not_the_one_it_clipped_to_before() {
    // A window wider than the screen clips to the same on-screen rectangle at
    // both of these positions, but its rounded shape is read from its own
    // top-left, so the two frosts weight those pixels differently.
    let mut both = BothWays::new(mode(20, 16));
    both.both(|c| c.add_window(Point::ORIGIN, opaque(20, 16, GREEN)));
    // An edge under the corner: a blur of a flat colour is that colour, so
    // only a textured backdrop can tell two frostings apart at all.
    both.both(|c| c.add_window(Point::ORIGIN, opaque(9, 9, RED)));
    let glass = both.both(|c| c.add_window(Point::ORIGIN, clear(30, 12)));
    both.both(|c| c.set_corners(glass, Corners::Rounded { radius: 6 }));
    both.both(|c| c.set_backdrop_blur(glass, 3));
    both.settle("a frost wider than the screen");
    both.both(|c| c.move_window(glass, Point::new(-8, 0)));
    both.settle("the same clipped rectangle, a different part of the shape");
}

#[test]
fn a_window_dragged_across_a_frosted_one_never_costs_a_re_blur() {
    let mut c = new_compositor(mode(40, 24), BLUE).expect("compositor");
    c.add_window(Point::ORIGIN, opaque(40, 24, GREEN));
    let glass = c.add_window(Point::new(6, 4), clear(20, 14));
    let over = c.add_window(Point::new(28, 2), opaque(8, 8, RED));
    assert!(c.set_backdrop_blur(glass, 3));
    composite_checked(&mut c);
    assert!(c.frost_resident(glass));
    let served = c.frost_cache_stats().hits();

    for x in [24, 20, 16, 12, 8] {
        assert!(c.move_window(over, Point::new(x, 6)));
        assert!(
            c.frost_resident(glass),
            "a window above cannot change what the frost below reads"
        );
        composite_checked(&mut c);
        assert_eq!(
            c.frame_stats().blur_px,
            0,
            "no step of the drag re-frosts the window it crosses"
        );
    }
    assert_eq!(
        c.frost_cache_stats().hits(),
        served + 5,
        "every frame of the drag served the retained frost"
    );
}

#[test]
fn dragging_a_frosted_window_inside_its_field_blurs_nothing() {
    // The interaction this cache was least good at: the frosted window itself
    // being dragged. Its blur is a function of the layers beneath, which did
    // not move, so the field taken where it lay is still exactly right where
    // it lies now: the drag blurs once to give the field its margin, nothing
    // while it moves inside that, and a slab each time it crosses it.
    const SIDE: (u32, u32) = (200, 140);
    const RADIUS: u16 = 4;
    let margin = u32::from(RADIUS);
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    c.add_window(Point::ORIGIN, opaque(320, 240, GREEN));
    let glass = c.add_window(Point::new(40, 40), clear(SIDE.0, SIDE.1));
    assert!(c.set_backdrop_blur(glass, RADIUS));
    composite_checked(&mut c);
    let whole = u64::from(SIDE.0 * SIDE.1);
    assert_eq!(
        c.frame_stats().blur_px,
        whole,
        "the first frame has nothing to keep"
    );

    let step = |c: &mut Compositor, at: i32| {
        assert!(c.move_window(glass, Point::new(at, at)));
        assert!(
            c.frost_resident(glass),
            "moving a window changes nothing beneath it, so its field survives"
        );
        composite_checked(c);
        c.frame_stats().blur_px
    };
    let ring = u64::from((SIDE.0 + 2 * margin) * (SIDE.1 + 2 * margin)) - whole;
    assert_eq!(
        step(&mut c, 43),
        ring,
        "the first move blurs the margin once"
    );
    for at in [45, 46, 47] {
        assert_eq!(step(&mut c, at), 0, "a move to {at} stays inside the field");
    }
    let slab = step(&mut c, 48);
    assert!(
        slab > 0 && slab * 5 < whole,
        "crossing the margin blurred {slab} of {whole} pixels; only the slab entered"
    );

    // A jump clear of the field keeps nothing of it, and blurs only what of
    // the new field is on screen.
    assert!(c.move_window(glass, Point::new(300, 220)));
    composite_checked(&mut c);
    assert_eq!(
        c.frame_stats().blur_px,
        u64::from(20 + margin) * u64::from(20 + margin),
        "a window jumped clear of its field blurs only the field's part on screen"
    );
}

#[test]
fn every_change_around_a_translucent_window_composes_the_frame_a_fresh_one_would() {
    // The same sweep as the frosted one above, over a window that is merely
    // translucent. It retains its backdrop through the same cache — a blur of
    // radius zero leaves the composed layers exactly as they were — so every
    // way the picture beneath it can change has to drop it, and a frame that
    // kept one it should not have differs from a frame that composed the stack
    // afresh.
    let mut both = BothWays::new(mode(40, 24));
    let under = both.both(|c| add_client_window(c, Point::ORIGIN, &opaque(40, 24, GREEN)));
    let glass = both.both(|c| add_client_window(c, Point::new(6, 4), &opaque(20, 14, RED)));
    let over = both.both(|c| c.add_window(Point::new(30, 2), opaque(8, 8, BLUE)));
    both.both(|c| c.set_opacity(glass, 160));
    both.settle("the first translucent backdrop");

    both.both(|c| present_content(c, glass, paint_dot));
    both.settle("the translucent window's own content");
    both.both(|c| {
        c.set_cursor(solid_cursor(4, RED), Point::new(12, 9));
        true
    });
    both.settle("a cursor over it");
    both.both(|c| c.move_cursor(Point::new(14, 10)));
    both.settle("a cursor moved over it");
    both.both(|c| c.set_reveal(128));
    both.settle("a partial reveal");
    both.both(|c| c.set_reveal(u8::MAX));
    both.settle("a full reveal");

    // Above it: nothing its backdrop reads.
    both.both(|c| c.move_window(over, Point::new(20, 6)));
    both.settle("the window above dragged onto it");
    both.both(|c| c.move_window(over, Point::new(14, 8)));
    both.settle("the window above dragged across it");

    // Beneath it: everything its backdrop reads.
    both.both(|c| present_content(c, under, paint_dot));
    both.settle("the window below presented");
    both.both(|c| c.move_window(under, Point::new(1, 0)));
    both.settle("the window below moved");
    both.both(|c| c.set_visible(under, false));
    both.settle("the window below hidden");
    both.both(|c| c.set_visible(under, true));
    both.settle("the window below shown");
    both.both(|c| c.set_background(GREEN));
    both.settle("the root fill recoloured");
    both.both(|c| {
        let whole = Region::from(c.screen_rect());
        c.repaint_desktop(&whole, |surface, rects| {
            paint_marked_rects(surface, rects, RED);
        })
    });
    both.settle("the desktop layer repainted");
    both.both(|c| {
        let mut area = Region::new();
        area.add(Rect::new(5, 6, 8, 7));
        c.repaint_desktop(&area, |surface, rects| {
            paint_marked_rects(surface, rects, BLUE);
        })
    });
    both.settle("part of the desktop layer repainted");

    // Its own geometry and shape, each of which decides how much survives.
    both.both(|c| c.move_window(glass, Point::new(7, 5)));
    both.settle("moved a pointer sample");
    both.both(|c| c.move_window(glass, Point::new(26, 14)));
    both.settle("moved clear of where it was");
    both.both(|c| c.resize_window_client(glass, 22, 12));
    both.settle("resized");
    both.both(|c| c.set_corners(glass, Corners::Rounded { radius: 5 }));
    both.settle("rounded");
    both.both(|c| c.set_opacity(glass, 90));
    both.settle("faded further");
    both.both(|c| c.set_scale(Scale::from_percent(200).expect("valid scale")));
    both.settle("the density changed");
    both.both(|c| c.set_scale(Scale::ONE));
    both.settle("the density restored");

    // Restacking, and a second translucent window overlapping it, so each
    // reads what the other wrote.
    both.both(|c| c.raise(glass));
    both.settle("raised");
    both.both(|c| c.lower(glass));
    both.settle("lowered");
    let second = both.both(|c| c.add_window(Point::new(18, 8), opaque(16, 12, GREEN)));
    both.both(|c| c.set_opacity(second, 128));
    both.settle("a second overlapping translucent window");
    both.both(|c| c.move_window(second, Point::new(20, 9)));
    both.settle("the second one moved");
    both.both(|c| present_content(c, under, paint_dot));
    both.settle("under both of them");

    // Off the screen edge, where the retained rectangle is clipped, then a
    // blur added on top of the opacity and finally taken away again.
    both.both(|c| c.move_window(glass, Point::new(-6, -4)));
    both.settle("partly off screen");
    both.both(|c| present_content(c, glass, paint_dot));
    both.settle("the clipped window's own content");
    both.both(|c| c.set_backdrop_blur(glass, 3));
    both.settle("blurred as well as translucent");
    both.both(|c| c.set_backdrop_blur(glass, 0));
    both.settle("the blur taken away");
    both.both(|c| c.set_opacity(glass, u8::MAX));
    both.settle("made opaque, so it retains nothing");
    both.both(|c| c.remove(second));
    both.settle("the second one removed");
    both.both(|c| c.remove(glass));
    both.settle("the last one removed");
}

#[test]
fn a_window_translucent_as_a_whole_retains_nothing() {
    // A blur of radius zero is the backdrop as composed, which a frost's
    // backdrop no longer is, so a window translucent without a blur retains
    // nothing and composes through the blend path; every frame is the one a
    // compositor keeping nothing draws.
    let mut both = BothWays::new(mode(80, 60));
    both.both(|c| c.add_window(Point::ORIGIN, opaque(80, 60, GREEN)));
    let mid = both.both(|c| c.add_window(Point::new(5, 5), opaque(60, 45, RED)));
    both.both(|c| c.set_opacity(mid, 200));
    let glass = both.both(|c| c.add_window(Point::new(10, 10), opaque(40, 28, BLUE)));
    both.both(|c| c.set_opacity(glass, 160));
    both.settle("a translucent window over a translucent one");
    assert!(!both.reusing.frost_resident(glass));
    for step in 1..=5 {
        both.both(|c| c.move_window(glass, Point::new(10 + step * 3, 10 + step * 3)));
        both.settle("a step of its drag");
        assert!(!both.reusing.frost_resident(glass));
        assert_eq!(both.reusing.frost_cache_len(), 0);
    }
}

#[test]
fn a_reused_frost_spares_composing_the_layers_it_covers() {
    // A frost is copied over whatever is beneath it, so composing that stack
    // first is work the copy throws away. The window's own pixels still blend
    // over the frost — one contribution per pixel — and nothing else does.
    let mut c = new_compositor(mode(40, 24), BLUE).expect("compositor");
    let under = add_client_window(&mut c, Point::ORIGIN, &opaque(40, 24, GREEN));
    let glass = add_client_window(&mut c, Point::new(6, 4), &clear(20, 14));
    assert!(c.set_backdrop_blur(glass, 3));
    // Translucent as well as frosted, which is the window this is about: an
    // opaque one would have its pixels copied rather than blended.
    assert!(c.set_opacity(glass, 200));
    composite_checked(&mut c);
    assert!(c.frost_resident(glass));

    // The frosted window repaints all of itself: the frost is reused whole.
    assert_eq!(present_content(&mut c, glass, repaint_all(RED)), Some(true));
    composite_checked(&mut c);
    let stats = c.frame_stats();
    assert_eq!(stats.blur_px, 0, "a retained frost is copied, not blurred");
    assert_eq!(
        (stats.damaged_px, stats.blended_px, stats.opaque_px),
        (20 * 14, 20 * 14, 0),
        "one blend per pixel — the window over its frost — and the window \
         beneath it, which the frost hides, neither blended nor copied"
    );

    // The same damage with nothing retained pays for that stack: the blur has
    // to read it.
    assert_eq!(
        present_content(&mut c, under, repaint_all(GREEN)),
        Some(true)
    );
    composite_checked(&mut c);
    assert!(
        c.frame_stats().opaque_px >= 20 * 14,
        "a recomputed frost must resolve the layers it blurs"
    );
}

#[test]
fn each_frame_asks_about_a_frost_once_and_records_what_it_got() {
    let mut c = new_compositor(mode(40, 24), BLUE).expect("compositor");
    let under = add_client_window(&mut c, Point::ORIGIN, &opaque(40, 24, GREEN));
    let glass = add_client_window(&mut c, Point::ORIGIN, &clear(20, 14));
    let away = add_client_window(&mut c, Point::new(30, 18), &opaque(8, 5, RED));
    assert!(c.set_backdrop_blur(glass, 3));
    composite_checked(&mut c);
    let counts = |c: &Compositor| (c.frost_cache_stats().hits(), c.frost_cache_stats().misses());
    assert_eq!(
        counts(&c),
        (0, 1),
        "the first frame found nothing retained, and retaining is not a lookup"
    );

    assert_eq!(present_content(&mut c, glass, paint_dot), Some(true));
    composite_checked(&mut c);
    assert_eq!(counts(&c), (1, 1), "the frost was copied, not blurred");

    assert_eq!(present_content(&mut c, under, paint_dot), Some(true));
    composite_checked(&mut c);
    assert_eq!(
        counts(&c),
        (2, 1),
        "a change beneath stales the field where it reaches; the field is still found"
    );

    assert_eq!(present_content(&mut c, away, paint_dot), Some(true));
    composite_checked(&mut c);
    assert_eq!(
        counts(&c),
        (2, 1),
        "a frame that never reaches the frost asks nothing about it"
    );
}

#[test]
fn a_frosted_window_s_own_repaint_costs_no_blur_and_no_widening() {
    let mut c = new_compositor(mode(40, 24), BLUE).expect("compositor");
    c.add_window(Point::ORIGIN, opaque(40, 24, GREEN));
    let glass = add_client_window(&mut c, Point::new(6, 4), &clear(20, 14));
    assert!(c.set_backdrop_blur(glass, 3));
    composite_checked(&mut c);
    assert!(c.frame_stats().blur_px > 0, "the first frame must frost");
    assert!(c.frost_resident(glass));

    // A one-pixel content present inside the frost: no blur at all, and the
    // damage stays the pixel rather than growing to the window.
    assert_eq!(present_content(&mut c, glass, paint_dot), Some(true));
    let repainted = composite_checked(&mut c);
    let stats = c.frame_stats();
    assert_eq!(stats.blur_px, 0, "a retained frost is copied, not blurred");
    assert_eq!(repainted.rects(), &[Rect::new(7, 8, 1, 1)]);
    assert_eq!(stats.damaged_px, 1);
}

/// A frost is its definition, pixel for pixel, however it was reached: the
/// windows beneath composed as though none were frosted, blurred at half
/// resolution on cells anchored at the screen's top-left with samples taken
/// past the window's edges and replicated only at the screen's, and mixed back
/// by the window's shape over what is beneath its corners.
#[test]
fn a_frost_is_the_blur_of_the_unfrosted_backdrop_sampled_past_its_edges() {
    const RADIUS: u16 = 3;
    const SIDE: (u32, u32) = (48, 32);
    const CORNER: u32 = 6;
    let output = mode(SIDE.0, SIDE.1);
    let corners = Corners::Rounded { radius: CORNER };
    // Stripes and a frosted pane beneath, so both a texture and a frost lie
    // under the top window's edges and corners.
    let backdrop = |c: &mut Compositor, lower_blur: u16| {
        for x in (0..48).step_by(5) {
            c.add_window(Point::new(x, 0), opaque(2, 32, RED));
        }
        let pane = Surface::filled(20, 14, Color::rgba(20, 24, 30, 0xA0).premultiply())
            .expect("surface allocates");
        let lower = c.add_window(Point::new(2, 14), pane);
        assert!(c.set_backdrop_blur(lower, lower_blur));
    };
    let composed = |lower_blur: u16| {
        let mut c = new_compositor(output, BLUE).expect("compositor");
        backdrop(&mut c, lower_blur);
        c.composite();
        c.back_buffer().pixels().to_vec()
    };
    let beneath = composed(RADIUS);
    let blurred = tairix_raster::halved_reference(
        &composed(0),
        SIDE.0 as usize,
        SIDE.1 as usize,
        u32::from(RADIUS),
    );
    let frost_at = |window: Rect, x: u32, y: u32| {
        let at = (y * SIDE.0 + x) as usize;
        if !window.contains(Point::new(x.cast_signed(), y.cast_signed())) {
            return beneath[at];
        }
        let lx = x - window.left().cast_unsigned();
        let ly = y - window.top().cast_unsigned();
        let weight = RoundRect {
            width: window.width,
            height: window.height,
            radius: CORNER,
        }
        .coverage(lx, ly);
        let bias = tairix_raster::DitherRow::at(y).bias(x);
        let channel = |from: u8, to: u8| match weight {
            255 => to,
            0 => from,
            _ => tairix_raster::div255_biased(
                u32::from(from) * u32::from(255 - weight) + u32::from(to) * u32::from(weight),
                bias,
            ),
        };
        let (from, to) = (beneath[at], blurred[at]);
        Pixel {
            r: channel(from.r, to.r),
            g: channel(from.g, to.g),
            b: channel(from.b, to.b),
            a: channel(from.a, to.a),
        }
    };
    let held_to = |both: &BothWays, window: Rect| {
        let shown = both.reusing.back_buffer().pixels();
        for y in 0..SIDE.1 {
            for x in 0..SIDE.0 {
                let at = (y * SIDE.0 + x) as usize;
                assert_eq!(
                    shown[at],
                    frost_at(window, x, y),
                    "({x}, {y}) under {window:?}"
                );
            }
        }
    };

    let mut both = BothWays::new(output);
    let top = both.both(|c| {
        backdrop(c, RADIUS);
        c.add_window(Point::new(9, 6), clear(26, 18))
    });
    both.both(|c| c.set_corners(top, corners));
    both.both(|c| c.set_backdrop_blur(top, RADIUS));
    both.settle("a rounded frost over stripes and another frost");
    held_to(&both, Rect::new(9, 6, 26, 18));

    // Dragged: inside its field, across its margin, and nearly clear of it.
    for at in [Point::new(10, 7), Point::new(13, 9), Point::new(21, 4)] {
        both.both(|c| c.move_window(top, at));
        both.settle("the frost dragged");
        held_to(&both, Rect::new(at.x, at.y, 26, 18));
    }
}

#[test]
fn a_change_beneath_a_frosted_window_re_frosts_only_its_reach() {
    let mut both = BothWays::new(mode(40, 24));
    let under = both.both(|c| add_client_window(c, Point::ORIGIN, &opaque(40, 24, GREEN)));
    let glass = both.both(|c| c.add_window(Point::ORIGIN, clear(20, 14)));
    both.both(|c| c.set_backdrop_blur(glass, 3));
    both.settle("the first frost");

    both.both(|c| present_content(c, under, paint_dot));
    assert!(
        both.reusing.frost_resident(glass),
        "a change beneath stales a field; it does not drop it"
    );
    // At radius three a frost reaches four pixels.
    assert!(!both.reusing.frost_holds(glass, Rect::new(1, 4, 1, 1)));
    assert!(!both.reusing.frost_holds(glass, Rect::new(5, 8, 1, 1)));
    assert!(
        both.reusing.frost_holds(glass, Rect::new(6, 0, 14, 14)),
        "past the frost's reach of the change the field is still current"
    );
    both.settle("a pixel beneath the frost");
    assert_eq!(
        both.reusing.frame_stats().blur_px,
        6 * 9,
        "the frost's reach of the presented pixel is frosted again, not the window"
    );
    assert!(both.reusing.frost_holds(glass, Rect::new(0, 0, 20, 14)));
}

#[test]
fn a_present_above_a_frosted_window_leaves_its_frost_alone() {
    let mut c = new_compositor(mode(40, 24), BLUE).expect("compositor");
    c.add_window(Point::ORIGIN, opaque(40, 24, GREEN));
    let glass = c.add_window(Point::new(6, 4), clear(20, 14));
    let over = add_client_window(&mut c, Point::new(10, 6), &opaque(8, 8, RED));
    assert!(c.set_backdrop_blur(glass, 3));
    composite_checked(&mut c);
    assert!(c.frost_resident(glass));

    assert_eq!(present_content(&mut c, over, paint_dot), Some(true));
    assert!(
        c.frost_resident(glass),
        "a window stacked above contributes nothing to the frost beneath it"
    );
    composite_checked(&mut c);
    assert_eq!(c.frame_stats().blur_px, 0);
}

#[test]
fn raising_the_topmost_frosted_window_keeps_its_backdrop() {
    // An open menu has its parent and itself re-raised before every composite.
    // Both are already where they belong, so a terminal behind its own menu
    // must not pay a whole-window re-blur per wake.
    let mut c = new_compositor(mode(40, 24), BLUE).expect("compositor");
    c.add_window(Point::ORIGIN, opaque(40, 24, GREEN));
    let glass = c.add_window(Point::new(6, 4), clear(20, 14));
    assert!(c.set_backdrop_blur(glass, 3));
    composite_checked(&mut c);
    assert!(c.frost_resident(glass));

    assert!(c.raise(glass));
    assert!(
        c.frost_resident(glass),
        "a raise that restacks nothing cannot have changed what the frost sees"
    );
    assert!(!c.has_damage());
    composite_checked(&mut c);
    let stats = c.frame_stats();
    // Unguarded this frame cost (280, 280): every pixel of the window
    // recomposited and its whole backdrop blurred again.
    assert_eq!((stats.damaged_px, stats.blur_px), (0, 0));
}

#[test]
fn raising_a_covered_frosted_window_re_frosts_where_it_crossed() {
    let mut both = BothWays::new(mode(40, 24));
    both.both(|c| c.add_window(Point::ORIGIN, opaque(40, 24, GREEN)));
    let glass = both.both(|c| c.add_window(Point::new(6, 4), clear(20, 14)));
    both.both(|c| c.add_window(Point::new(10, 6), opaque(8, 8, RED)));
    both.both(|c| c.set_backdrop_blur(glass, 3));
    both.settle("a frost beneath an opaque window");

    // Raising it puts the window that was above it beneath it: its backdrop
    // changed where the two cross, out to the frost's reach of four pixels.
    both.both(|c| c.raise(glass));
    assert!(both.reusing.frost_resident(glass));
    assert!(!both.reusing.frost_holds(glass, Rect::new(10, 6, 8, 8)));
    both.settle("the frost raised over it");
    assert_eq!(both.reusing.frame_stats().blur_px, 16 * 14);
}

#[test]
fn re_frosting_one_window_leaves_the_frost_above_it_alone() {
    // A frost reads the windows beneath it as though none were frosted, so the
    // lower frost blurred again changes nothing the upper one reads.
    let mut both = BothWays::new(mode(40, 24));
    let under = both.both(|c| add_client_window(c, Point::ORIGIN, &opaque(40, 24, GREEN)));
    let lower = both.both(|c| c.add_window(Point::new(0, 2), clear(24, 20)));
    let upper = both.both(|c| c.add_window(Point::new(20, 2), clear(18, 20)));
    both.both(|c| c.set_backdrop_blur(lower, 3));
    both.both(|c| c.set_backdrop_blur(upper, 3));
    both.settle("two frosts side by side");

    // A pixel inside the lower frost's rectangle and well clear of the upper's.
    both.both(|c| present_content(c, under, paint_dot));
    assert!(both.reusing.frost_holds(upper, Rect::new(20, 2, 18, 20)));
    let repainted = both.reusing.composite();
    assert_eq!(repainted.rects(), &[Rect::new(0, 2, 6, 7)]);
    assert_eq!(both.reusing.frame_stats().blur_px, 6 * 7);
    assert!(both.reusing.frost_holds(upper, Rect::new(20, 2, 18, 20)));
    let _ = (both.blurring.composite(), both.unretained.composite());
    both.settle("the lower frost blurred again");
}

/// A frost whose blur scales to no radius is its backdrop, however it is
/// reached: a frost blurred where it was drawn once wrote nothing at radius
/// zero, so its window's interior showed whatever was last composed there.
#[test]
fn a_frost_scaled_to_no_radius_is_its_backdrop_however_it_is_reached() {
    let output = mode(24, 16);
    let half = Scale::from_percent(50).expect("scale");
    let stripes = |c: &mut Compositor| {
        for x in (0..24).step_by(3) {
            c.add_window(Point::new(x, 0), opaque(1, 16, RED));
        }
    };
    let mut both = BothWays::new(output);
    assert!(both.both(|c| c.set_scale(half)));
    let glass = both.both(|c| {
        stripes(c);
        c.add_window(Point::new(4, 3), clear(14, 9))
    });
    assert!(both.both(|c| c.set_backdrop_blur(glass, 1)));
    both.settle("a frost of no physical radius");
    assert!(both.both(|c| c.move_window(glass, Point::new(7, 5))));
    both.settle("the frost moved");

    let mut bare = new_compositor(output, BLUE).expect("compositor");
    assert!(bare.set_scale(half));
    stripes(&mut bare);
    bare.composite();
    assert_eq!(
        both.unretained.back_buffer().pixels(),
        bare.back_buffer().pixels(),
        "clear glass that blurs nothing shows exactly what lies beneath it"
    );
}

/// One scene composed for a display drawing in place and for one sent the
/// compositor's own frame, the step `act` applied to both and both presented.
struct DrawnAndSent {
    drawn: Compositor,
    sent: Compositor,
    to_draw: MockDisplay,
    to_send: MockDisplay,
}

impl DrawnAndSent {
    fn new(output: DisplayMode) -> Self {
        Self {
            drawn: new_compositor(output, BLUE).expect("compositor"),
            sent: new_compositor(output, BLUE).expect("compositor"),
            to_draw: MockDisplay::drawn(output),
            to_send: MockDisplay::new(output),
        }
    }

    /// Apply `act` to both, present both, and require the two screens to
    /// match.
    fn step<T: core::fmt::Debug + PartialEq>(
        &mut self,
        act: impl Fn(&mut Compositor) -> T,
        step: &str,
    ) -> T {
        let done = act(&mut self.drawn);
        assert_eq!(done, act(&mut self.sent), "the scenes took different paths");
        self.drawn
            .present(&mut self.to_draw)
            .expect("drawn in place");
        self.sent.present(&mut self.to_send).expect("sent");
        assert_eq!(
            self.to_draw.last, self.to_send.last,
            "the screens differ after {step}"
        );
        done
    }
}

/// A frame drawn straight into the display's own memory shows what the same
/// frame composed into the compositor's own and sent does, at every step of a
/// scene with a frost, a pointer, a fade, a repaint and a removal, and the
/// display drawn into is never sent a frame.
#[test]
fn a_frame_drawn_in_place_shows_what_a_sent_one_does() {
    let mut both = DrawnAndSent::new(mode(40, 28));
    let [under, glass] = both.step(
        |c| {
            let under = add_client_window(c, Point::new(2, 3), &opaque(18, 14, RED));
            let glass = c.add_window(Point::new(12, 8), clear(20, 14));
            assert!(c.set_corners(glass, Corners::Rounded { radius: 5 }));
            assert!(c.set_backdrop_blur(glass, 3));
            c.set_cursor(solid_cursor(6, WHITE), Point::new(30, 4));
            [under, glass]
        },
        "the first frame",
    );
    both.step(
        |c| c.move_window(glass, Point::new(15, 10)),
        "the frost moved",
    );
    both.step(
        |c| c.move_cursor(Point::new(16, 12)),
        "the pointer over the frost",
    );
    both.step(|c| c.set_reveal(128), "a fade step");
    both.step(|c| c.set_reveal(u8::MAX), "the fade undone");
    both.step(
        |c| present_content(c, under, paint_dot),
        "a repaint beneath the frost",
    );
    both.step(|c| c.remove(under), "the window beneath removed");
    both.step(Compositor::owe_output, "the whole output owed");
    let sent = both.to_draw.full_presents + both.to_draw.rect_presents;
    assert_eq!(sent, 0, "a display drawn into is sent no frame");
    assert!(both
        .to_draw
        .drawn
        .as_ref()
        .is_some_and(|frames| frames.draws >= 8));
}

/// A frame drawn in place that the display then refuses stays owed, and the
/// next frame draws it again.
#[test]
fn a_refused_frame_drawn_in_place_is_drawn_again() {
    let mut both = DrawnAndSent::new(mode(24, 16));
    let id = both.step(
        |c| c.add_window(Point::new(3, 2), opaque(8, 6, RED)),
        "the first frame",
    );
    both.to_draw.fail = true;
    assert!(both.drawn.move_window(id, Point::new(10, 7)));
    assert_eq!(
        both.drawn.present(&mut both.to_draw),
        Err(DriverError::DeviceFault)
    );
    assert!(both.drawn.has_damage(), "the refused frame is owed");
    both.to_draw.fail = false;
    assert!(both.sent.move_window(id, Point::new(10, 7)));
    both.step(|_| (), "the owed frame drawn again");
}

/// A desktop composed smaller than its output is resampled and drawn into the
/// display's own frame exactly as into the compositor's.
#[test]
fn a_desktop_smaller_than_its_output_is_drawn_in_place_as_it_is_sent() {
    let mut both = DrawnAndSent::new(mode(32, 24));
    let id = both.step(
        |c| {
            assert!(c.set_desktop_size(20, 15));
            c.add_window(Point::new(2, 2), opaque(7, 5, RED))
        },
        "the first scaled frame",
    );
    both.step(
        |c| c.move_window(id, Point::new(9, 6)),
        "a move on the smaller desktop",
    );
    both.step(|c| c.set_reveal(90), "a fade on the smaller desktop");
}

/// A compositor that drew its frames into one display's memory and is then
/// handed a display with no frame of its own sends that one the whole output
/// as it stands.
#[test]
fn a_display_without_frames_after_one_drawn_into_is_sent_the_whole_frame() {
    let output = mode(24, 16);
    let mut c = new_compositor(output, BLUE).expect("compositor");
    let id = c.add_window(Point::new(3, 2), opaque(8, 6, RED));
    let mut first = MockDisplay::drawn(output);
    c.present(&mut first).expect("drawn");
    assert!(c.move_window(id, Point::new(9, 7)));
    c.present(&mut first).expect("drawn");
    c.owe_output();
    let mut second = MockDisplay::new(output);
    c.present(&mut second).expect("sent");
    let mut fresh = new_compositor(output, BLUE).expect("compositor");
    fresh.add_window(Point::new(9, 7), opaque(8, 6, RED));
    fresh.composite();
    assert_eq!(second.last, fresh.frame());
}

/// A display with no frame of its own is asked to draw in place once rather
/// than every frame, and again only once a new sink arrives.
#[test]
fn a_display_that_cannot_draw_in_place_is_asked_once() {
    let output = mode(16, 12);
    let mut c = new_compositor(output, BLUE).expect("compositor");
    let id = c.add_window(Point::new(1, 1), opaque(4, 4, RED));
    let mut display = MockDisplay::new(output);
    for x in 1..4 {
        assert!(c.move_window(id, Point::new(x * 2, 1)));
        c.present(&mut display).expect("sent");
    }
    assert_eq!(display.drawn_asks, 1);
    c.owe_output();
    c.present(&mut display).expect("sent");
    assert_eq!(display.drawn_asks, 2, "a new sink is asked again");
}

#[test]
fn a_removed_window_takes_its_frost_with_it() {
    let mut c = new_compositor(mode(40, 24), BLUE).expect("compositor");
    c.add_window(Point::ORIGIN, opaque(40, 24, GREEN));
    let glass = c.add_window(Point::new(6, 4), clear(20, 14));
    assert!(c.set_backdrop_blur(glass, 3));
    composite_checked(&mut c);
    assert_eq!(c.frost_cache_len(), 1);
    assert!(c.frost_cache_bytes() > 0);

    assert!(c.remove(glass));
    assert_eq!(c.frost_cache_len(), 0);
    assert_eq!(c.frost_cache_bytes(), 0);
}

#[test]
fn a_window_that_stops_frosting_retains_nothing() {
    let mut c = new_compositor(mode(40, 24), BLUE).expect("compositor");
    c.add_window(Point::ORIGIN, opaque(40, 24, GREEN));
    let glass = c.add_window(Point::new(6, 4), clear(20, 14));
    assert!(c.set_backdrop_blur(glass, 3));
    composite_checked(&mut c);
    assert_eq!(c.frost_cache_len(), 1);

    assert!(c.set_backdrop_blur(glass, 0));
    assert!(!c.frost_resident(glass));
    composite_checked(&mut c);
    assert_eq!(
        c.frost_cache_len(),
        0,
        "an unfrosted window has no backdrop to retain"
    );
    assert_eq!(c.frame_stats().blur_px, 0);
}

#[test]
fn retained_frosts_never_exceed_the_ceiling() {
    // Far more frosted windows than the frost ceiling can hold — here a machine
    // reporting no memory, so one screenful: the frame frosts what fits and
    // composites the rest as the plain translucent windows they are, so retained
    // frost is bounded by the ceiling rather than by how many frosted windows
    // are open — and bounded without ever over-committing the cache, so no
    // entry is admitted only to be evicted.
    let ceiling = 64 * 64 * 4;
    let mut c = Compositor::new(
        mode(64, 64),
        Theme::dark(),
        test_chrome_cache(),
        screenful_frost_cache(ceiling, &NORMAL_PRESSURE),
        &NORMAL_PRESSURE,
    )
    .expect("compositor");
    c.set_background(BLUE);
    NORMAL_PRESSURE.report(PressureBand::Normal);
    c.add_window(Point::ORIGIN, opaque(64, 64, GREEN));
    for index in 0..12 {
        let offset = (index % 4) * 4;
        let glass = c.add_window(Point::new(offset, offset), clear(40, 40));
        assert!(c.set_backdrop_blur(glass, 2));
    }

    composite_checked(&mut c);
    assert!(
        c.frost_cache_bytes() <= ceiling,
        "retained frost {} passed the one-screenful ceiling {ceiling}",
        c.frost_cache_bytes()
    );
    assert!(
        c.frost_cache_len() < 12,
        "a bounded cache cannot have retained every window's frost"
    );
    assert_eq!(
        c.frost_cache_stats().evictions(),
        0,
        "a frost was admitted only to be pushed straight back out"
    );
}

#[test]
fn no_band_gives_the_frost_back_and_the_frame_is_unchanged() {
    // A gauge private to this test: it moves the band, and the shared one must
    // stay at normal for the tests running beside it.
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    PRESSURE.report(PressureBand::Normal);

    let mut c = Compositor::new(
        mode(40, 24),
        Theme::dark(),
        chrome_cache(TEST_SEAT, TEST_FB_BYTES, &PRESSURE, &TEST_SINK),
        screenful_frost_cache(TEST_FB_BYTES, &PRESSURE),
        &PRESSURE,
    )
    .expect("compositor");
    c.set_background(BLUE);
    c.add_window(Point::ORIGIN, opaque(40, 24, GREEN));
    let glass = c.add_window(Point::new(6, 4), clear(20, 14));
    assert!(c.set_backdrop_blur(glass, 3));
    composite_checked(&mut c);
    let warm = c.frame().to_vec();
    assert!(c.frost_cache_bytes() > 0);

    // This scene's frost is far inside the shared UI reserve, so no band takes
    // it: re-blurring a backdrop per frame is the cost pressure must not add.
    let held = c.frost_cache_bytes();
    for band in [
        PressureBand::Mild,
        PressureBand::Moderate,
        PressureBand::Severe,
        PressureBand::Critical,
    ] {
        PRESSURE.report(band);
        assert_eq!(c.trim_frost(), 0, "{band:?} took the frost reserve");
        assert_eq!(c.frost_cache_bytes(), held, "{band:?}");
    }

    // And the same scene composes the same frame either way.
    repaint_everything(&mut c);
    assert_eq!(c.frame(), warm.as_slice());
}

#[test]
fn tearing_the_seat_down_releases_every_frost() {
    let mut c = new_compositor(mode(40, 24), BLUE).expect("compositor");
    c.add_window(Point::ORIGIN, opaque(40, 24, GREEN));
    let glass = c.add_window(Point::new(6, 4), clear(20, 14));
    assert!(c.set_backdrop_blur(glass, 3));
    composite_checked(&mut c);
    assert_eq!(c.frost_cache_len(), 1);

    c.teardown_frost();
    assert_eq!(c.frost_cache_len(), 0);
    assert_eq!(c.frost_cache_bytes(), 0);
    assert!(
        c.frost_plane()
            .pixels()
            .iter()
            .all(|&pixel| pixel == Pixel::TRANSPARENT),
        "the frost plane still holds what the last frost read"
    );
}

// ---- releasable window content (Stage F) -----------------------------

/// A gauge private to the content-release ladder tests: they move the band,
/// and the shared [`NORMAL_PRESSURE`] must stay at normal for the tests
/// running beside them.
/// A compositor whose content-release ladder is driven by `pressure`, started
/// at the normal band.
///
/// The gauge belongs to the calling test, never to the crate: these tests
/// drive it to different bands and the test binary runs them in parallel, so a
/// gauge shared between them would let one test's band decide another's
/// assertion.
fn releasable_compositor(
    pressure: &'static ReportedPressure,
    mode: DisplayMode,
    background: Color,
) -> Compositor {
    pressure.report(PressureBand::Normal);
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let mut compositor = Compositor::new(
        mode,
        Theme::dark(),
        test_chrome_cache(),
        screenful_frost_cache(TEST_FB_BYTES, pressure),
        pressure,
    )
    .expect("compositor");
    compositor.set_background(background);
    compositor
}

/// Whether the compositor still holds `id`'s content pixels.
fn content(c: &Compositor, id: WindowId) -> bool {
    c.window(id).expect("window").has_content()
}

/// A decorated window whose pixels an app presents — the only kind the
/// release ladder ever takes.
fn app_window(c: &mut Compositor, x: i32, y: i32, client: u32, title: &str) -> WindowId {
    let id = titled_window(c, x, y, client, title);
    assert!(c.set_app_presented(id, true));
    id
}

/// Fill the whole of the window named by `id` with `color`, exactly as a
/// client presenting a full-window frame does.
fn present_full(c: &mut Compositor, id: WindowId, color: Color) {
    let filled = present_content(c, id, |surface| {
        let (w, h) = (surface.width(), surface.height());
        for y in 0..h {
            for x in 0..w {
                surface.set(x, y, color.premultiply());
            }
        }
        ((), Rect::new(0, 0, w, h))
    });
    assert!(filled.is_some(), "the present must reach the window");
}

#[test]
fn releasing_content_overwrites_the_pixels_before_dropping_them() {
    // A window's content is whatever the user was looking at, so the
    // release is a wipe and not a drop. Taking the spent buffer out is the
    // only way to witness bytes whose allocation is freed immediately
    // afterwards.
    let mut window = crate::Window::new(WindowId(1), Point::new(0, 0), opaque(8, 4, RED));
    assert!(window.has_content());
    assert!(window
        .content()
        .expect("content")
        .pixels()
        .iter()
        .all(|p| *p == RED.premultiply()));

    let spent = window.take_content_wiped().expect("the released buffer");
    assert!(
        spent.pixels().iter().all(|p| *p == Pixel::TRANSPARENT),
        "every content byte must be overwritten before the heap is reusable"
    );
    assert!(!window.has_content());
    assert!(window.take_content_wiped().is_none());

    // The window keeps everything but the pixels.
    assert_eq!(window.client_size(), (8, 4));
    assert_eq!(window.bounds(), Rect::new(0, 0, 8, 4));
}

#[test]
fn replacing_content_overwrites_the_pixels_replaced() {
    let mut window = crate::Window::new(WindowId(1), Point::new(0, 0), opaque(8, 4, RED));
    let spent = window
        .replace_surface(opaque(6, 2, GREEN))
        .expect("the replaced buffer");
    assert!(spent.pixels().iter().all(|p| *p == Pixel::TRANSPARENT));
    assert_eq!(window.client_size(), (6, 2));
}

/// A 2 × 1 view shown across the whole of an 8 × 4 window.
fn whole_window_view() -> tairix_abi::window_ipc::WindowView {
    tairix_abi::window_ipc::WindowView {
        width_px: 2,
        height_px: 1,
        placement: DamageRect {
            x: 0,
            y: 0,
            width_px: 8,
            height_px: 4,
        },
        filter: tairix_abi::window_ipc::ViewFilter::Sharp,
    }
}

/// A view covers its placement opaque only while the window carries it.
#[test]
fn a_view_taken_away_gives_back_the_transparency_it_covered() {
    let clear = Surface::new(8, 4).expect("a surface");
    let mut window = crate::Window::new(WindowId(1), Point::new(0, 0), clear);
    window.track_transparency();
    assert_eq!(window.is_opaque(), Some(false));
    window
        .set_view(Some(whole_window_view()))
        .expect("a picture held");
    assert_eq!(window.is_opaque(), Some(true));
    window.set_view(None).expect("no picture to hold");
    assert_eq!(window.is_opaque(), Some(false));
}

/// A view's enlargement is its own: content shown in place of what lay beneath
/// it leaves it as it is, and a window giving its pixels back gives it back.
#[test]
fn a_view_is_shown_over_whatever_content_lies_beneath_it() {
    let mut window = crate::Window::new(WindowId(1), Point::new(0, 0), opaque(8, 4, RED));
    window
        .set_view(Some(whole_window_view()))
        .expect("a picture held");
    let enlarge = |window: &mut crate::Window| window.view_mut().expect("a view").enlarge();
    assert_eq!(enlarge(&mut window), Some(Rect::new(0, 0, 8, 4)));
    let _wiped = window.replace_surface(opaque(8, 4, GREEN));
    assert_eq!(
        enlarge(&mut window),
        None,
        "it lacks nothing of the picture"
    );
    let mut row = [Pixel::TRANSPARENT; 8];
    tairix_raster::PixelRows::read_row(&crate::window::WindowPicture(&window), 3, &mut row);
    assert_eq!(row, [Color::BLACK.premultiply(); 8]);
    assert_eq!(window.release_content(), 2 * 8 * 4 * size_of::<Pixel>());
    assert!(!window.view().expect("a view").current());
    assert_eq!(window.content_bytes(), 0);
}

/// A window the embedder paints itself gives its pixels back only while it is
/// hidden, and once shown keeps none, so the embedder's next repaint paints it
/// whole; an application's are the pressure ladder's alone.
#[test]
fn an_embedder_window_gives_its_pixels_back_only_while_hidden() {
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    let mut c = releasable_compositor(&PRESSURE, mode(320, 240), BLUE);
    let own = c.add_window(Point::new(20, 20), Surface::new(60, 60).expect("a surface"));
    assert_eq!(c.release_hidden_content(own), 0, "it is on screen");
    assert!(c.set_visible(own, false));
    assert_eq!(c.release_hidden_content(own), 60 * 60 * size_of::<Pixel>());
    assert_eq!(c.release_hidden_content(own), 0, "given back once");
    assert!(c.set_visible(own, true));
    assert!(!c.keeps_content(own, (60, 60)));

    let app = app_window(&mut c, 120, 20, 40, "app");
    present_full(&mut c, app, GREEN);
    assert!(c.set_visible(app, false));
    assert_eq!(c.release_hidden_content(app), 0);
    assert!(c.window(app).expect("window").has_content());
}

#[test]
fn releasing_content_drops_the_retained_bytes_to_zero() {
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    let mut c = releasable_compositor(&PRESSURE, mode(320, 240), BLUE);
    let id = app_window(&mut c, 20, 20, 60, "held");
    assert!(c.set_visible(id, false));
    c.composite();
    let held = c.content_bytes();
    assert_eq!(held, 60 * 60 * size_of::<Pixel>());

    PRESSURE.report(PressureBand::Mild);
    assert_eq!(c.release_content_under_pressure(), held);
    assert_eq!(c.content_bytes(), 0);
    assert!(!c.window(id).expect("window").has_content());
}

#[test]
fn a_window_made_solid_gives_back_its_pixels_and_shows_its_colour() {
    let mut c = new_compositor(mode(64, 48), BLUE).expect("compositor");
    let id = c.add_window(Point::new(8, 8), opaque(20, 10, RED));
    c.composite();
    assert_eq!(c.content_bytes(), 20 * 10 * size_of::<Pixel>());
    assert!(c.make_solid(id, GREEN));
    assert_eq!(c.content_bytes(), 0, "a solid window holds no pixels");
    c.composite();
    assert!(c.make_solid(id, GREEN));
    assert!(!c.has_damage(), "already solid in it: nothing repainted");
    let back = c.back_buffer();
    assert_eq!(back.get(8, 8), Some(GREEN.premultiply()));
    assert_eq!(back.get(27, 17), Some(GREEN.premultiply()));
    assert_eq!(
        back.get(28, 8),
        Some(BLUE.premultiply()),
        "and nothing past it"
    );
}

#[test]
fn a_released_window_shows_its_own_plate_and_leaves_the_desktop_identical() {
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    // A window whose pixels went back is still a window, so its client area
    // is the plate its frame encloses rather than a hole onto the desktop;
    // every other pixel on screen — background, furniture, the window
    // beside it — is untouched.
    let mut c = releasable_compositor(&PRESSURE, mode(200, 160), BLUE);
    let kept = app_window(&mut c, 10, 10, 40, "kept");
    present_full(&mut c, kept, GREEN);
    let dropped = app_window(&mut c, 120, 10, 40, "dropped");
    present_full(&mut c, dropped, RED);
    c.composite();

    let client = c.window_client_rect(dropped).expect("client rect");
    let before = c.frame().to_vec();

    PRESSURE.report(PressureBand::Mild);
    assert!(c.set_visible(dropped, false));
    assert!(
        !content(&c, dropped),
        "hidden at mild, its pixels went back"
    );
    assert!(c.set_visible(dropped, true));
    c.composite();
    PRESSURE.report(PressureBand::Normal);

    // The released window's client area is now its own plate — except at the
    // corners its own rim curves through, which are frame, not client. The
    // desktop reaches none of it.
    let desktop = [BLUE.r, BLUE.g, BLUE.b, 255];
    let plate = window_plate(&c);
    let mut corner_drawn = false;
    for y in client.top()..client.bottom() {
        for x in client.left()..client.right() {
            let px = frame_pixel(&c, x.cast_unsigned(), y.cast_unsigned());
            if in_a_client_corner(&c, client, Point::new(x, y)) {
                corner_drawn |= px != desktop;
                continue;
            }
            assert_eq!(
                px, plate,
                "the released client area must show the window plate at ({x}, {y})"
            );
        }
    }
    assert!(
        corner_drawn,
        "a released window still draws the curve its rim traces"
    );
    // Everything outside it is byte-for-byte what it was.
    let after = c.frame().to_vec();
    let stride = c.mode().stride_bytes;
    for y in 0..c.mode().height_px {
        for x in 0..c.mode().width_px {
            if client.contains(Point::new(x.cast_signed(), y.cast_signed())) {
                continue;
            }
            let off = (y * stride + x * 4) as usize;
            assert_eq!(
                before[off..off + 4],
                after[off..off + 4],
                "pixel ({x}, {y}) outside the released window must not move"
            );
        }
    }
}

#[test]
fn a_released_window_still_hit_tests_shows_furniture_focuses_and_resizes() {
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    let mut c = releasable_compositor(&PRESSURE, mode(240, 200), BLUE);
    let id = app_window(&mut c, 20, 20, 60, "live");
    present_full(&mut c, id, RED);
    c.composite();
    let bounds = c.window(id).expect("window").bounds();
    let title_band = c.window(id).expect("window").furniture_bands()[0];

    PRESSURE.report(PressureBand::Mild);
    assert!(c.set_visible(id, false));
    assert!(c.set_visible(id, true));
    PRESSURE.report(PressureBand::Normal);
    assert!(!content(&c, id));
    c.composite();

    // Still hit-tests over its whole outer rectangle.
    assert_eq!(
        c.window_at(Point::new(bounds.left(), bounds.top())),
        Some(id)
    );
    assert_eq!(
        c.window_at(Point::new(bounds.right() - 1, bounds.bottom() - 1)),
        Some(id)
    );
    // Still draws its furniture: the title band is painted, not desktop.
    let painted = (title_band.left()..title_band.right()).any(|x| {
        frame_pixel(&c, x.cast_unsigned(), title_band.top().cast_unsigned())
            != [BLUE.r, BLUE.g, BLUE.b, 255]
    });
    assert!(painted, "a released window still draws its furniture");
    // Still takes focus, and the activation flip still repaints furniture.
    c.composite();
    c.follow_focus(None);
    assert!(c.has_damage());
    c.composite();
    c.follow_focus(Some(id));
    assert!(c.has_damage());
    // Still resizes: the retained client size follows, with no buffer to
    // grow.
    assert!(c.resize_window_client(id, 80, 50));
    assert_eq!(c.window(id).expect("window").client_size(), (80, 50));
    assert!(!c.window(id).expect("window").has_content());
    c.composite();
}

#[test]
fn a_full_window_present_after_release_restores_pixel_identical_content() {
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    let mut c = releasable_compositor(&PRESSURE, mode(200, 160), BLUE);
    let id = app_window(&mut c, 20, 20, 50, "restored");
    present_full(&mut c, id, GREEN);
    c.composite();
    let before = c.frame().to_vec();

    PRESSURE.report(PressureBand::Mild);
    assert!(c.set_visible(id, false));
    assert!(c.set_visible(id, true));
    PRESSURE.report(PressureBand::Normal);
    c.composite();
    assert_ne!(before, c.frame(), "the release must be visible");

    // The redraw the showing asked for arrives as a full-window present.
    present_full(&mut c, id, GREEN);
    c.composite();
    assert_eq!(
        before,
        c.frame(),
        "a full-window present must restore the exact frame"
    );
}

#[test]
fn the_release_ladder_follows_the_pressure_band() {
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    let mut c = releasable_compositor(&PRESSURE, mode(320, 240), BLUE);
    let front = app_window(&mut c, 10, 10, 40, "front");
    let back = app_window(&mut c, 100, 10, 40, "back");
    let hidden = app_window(&mut c, 200, 10, 40, "hidden");
    assert!(c.set_visible(hidden, false));
    c.composite();

    // Normal: memory is plentiful and every release costs a repaint.
    PRESSURE.report(PressureBand::Normal);
    assert_eq!(c.release_content_under_pressure(), 0);
    assert!(content(&c, front) && content(&c, back) && content(&c, hidden));

    // Mild: only what nobody is looking at.
    PRESSURE.report(PressureBand::Mild);
    assert_eq!(
        c.release_content_under_pressure(),
        40 * 40 * size_of::<Pixel>()
    );
    assert!(content(&c, front) && content(&c, back));
    assert!(!content(&c, hidden), "a hidden window goes first");
    assert_eq!(c.release_content_under_pressure(), 0);
}

/// Critical pressure releases no visible window's pixels and asks no app to
/// present.
///
/// Regression: a visible window was released at critical and asked to present
/// at once, and the present established the same buffer again, so each
/// crossing of the band repainted every background window and recovered
/// nothing.
#[test]
fn critical_pressure_releases_no_visible_window() {
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    let mut c = releasable_compositor(&PRESSURE, mode(320, 240), BLUE);
    let front = app_window(&mut c, 10, 10, 40, "front");
    let back = app_window(&mut c, 100, 10, 40, "back");
    let hidden = app_window(&mut c, 200, 10, 40, "hidden");
    assert!(c.set_visible(hidden, false));
    c.composite();
    let _ = c.pending_redraws();
    let shown = c.frame().to_vec();

    PRESSURE.report(PressureBand::Critical);
    assert_eq!(
        c.release_content_under_pressure(),
        40 * 40 * size_of::<Pixel>(),
        "only the hidden window's pixels go"
    );
    assert!(content(&c, front) && content(&c, back));
    assert!(c.pending_redraws().is_empty(), "no app is asked to present");
    assert!(!c.has_damage(), "nothing on screen changed");
    c.composite();
    assert_eq!(shown, c.frame());
    PRESSURE.report(PressureBand::Normal);
}

/// A window whose client presents again before it is told its pixels went has
/// them: nothing is told, so its client goes on presenting.
#[test]
fn a_window_whose_pixels_came_back_is_not_told_they_went() {
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    let mut c = releasable_compositor(&PRESSURE, mode(320, 240), BLUE);
    let window = app_window(&mut c, 10, 10, 40, "w");
    PRESSURE.report(PressureBand::Critical);
    assert!(c.set_visible(window, false));
    assert!(!content(&c, window), "released as it was hidden");
    present_full(&mut c, window, RED);
    assert!(content(&c, window));
    assert!(c.take_released_notices().is_empty());
    PRESSURE.report(PressureBand::Normal);
}

/// Nothing of what a window showed before carries over to its client's first
/// frame, or to one of another size: all of either is drawn, whatever its client
/// names of it, and of one that follows just that.
#[test]
fn a_client_s_first_frame_and_one_of_another_size_are_drawn_whole() {
    let mut c = new_compositor(mode(80, 60), BLUE).expect("compositor");
    let id = c.add_unpresented_window(Point::new(10, 10), 30, 20);
    assert!(c.set_visible(id, true));
    c.composite();
    let one = Rect::new(4, 3, 1, 1);
    for (size, drawn) in [
        ((30, 20), Rect::new(10, 10, 30, 20)),
        ((30, 20), Rect::new(14, 13, 1, 1)),
        ((20, 10), Rect::new(10, 10, 30, 20)),
        ((20, 10), Rect::new(14, 13, 1, 1)),
    ] {
        let shape = mode(size.0, size.1);
        let (frame, _) = client_frame(&opaque(size.0, size.1, RED), &shape);
        c.show_client_frame(id, frame, &shape, &Region::from(one))
            .expect("shown");
        assert_eq!(c.composite().bounds(), drawn, "{size:?}");
    }
}

/// A window its client draws is composed as the same pixels painted by the
/// embedder are, its view as if painted among them, at any opacity and through
/// any run of its rows.
#[test]
fn a_client_s_window_and_its_view_compose_as_the_same_pixels_painted() {
    use tairix_abi::driver::display::DamageList;
    use tairix_abi::window_ipc::{ViewFilter, WindowView};
    let (width, height) = (700, 24);
    let mut picture = Surface::new(width, height).expect("a picture");
    for (y, x) in (0..height).flat_map(|y| (0..width).map(move |x| (y, x))) {
        let level = |by: u32| u8::try_from((x * by + y * 31) % 256).expect("a byte");
        let alpha = if x % 97 < 40 { 255 } else { level(3) };
        picture.set(
            x,
            y,
            Color::rgba(level(5), level(7), level(11), alpha).premultiply(),
        );
    }
    let placement = DamageRect {
        x: 90,
        y: 5,
        width_px: 300,
        height_px: 9,
    };
    let view = WindowView {
        width_px: 3,
        height_px: 1,
        placement,
        filter: ViewFilter::Sharp,
    };
    let shape = mode(3, 1);
    let dots = [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255];
    let shown = DamageList::new(&[DamageRect::full(&shape)]).expect("a rectangle");
    let mut painted = picture.clone();
    for (at, colour) in (0..).zip([RED, Color::rgb(0, 255, 0), BLUE]) {
        painted.fill_rect(90 + 100 * at, 5, 100, 9, colour);
    }
    // With another window over the view that lets it through, and without.
    for (opacity, veiled) in [(255, false), (255, true), (170, false), (170, true)] {
        for corners in [Corners::Square, Corners::from_radius(6)] {
            let ground = Color::rgb(90, 140, 200);
            let mut client = new_compositor(mode(720, 40), ground).expect("compositor");
            let mut embedder = new_compositor(mode(720, 40), ground).expect("compositor");
            let at = Point::new(7, 5);
            let served = add_client_window(&mut client, at, &picture);
            client.set_window_view(served, Some(view)).expect("a view");
            client
                .present_window_view(served, &shape, &dots, &shown)
                .expect("shown");
            let own = embedder.add_window(at, painted.clone());
            for (c, id) in [(&mut client, served), (&mut embedder, own)] {
                assert!(c.set_opacity(id, opacity));
                let _ = c.set_corners(id, corners);
                if veiled {
                    let mut veil = Surface::new(200, 8).expect("a veil");
                    veil.fill(Color::rgba(40, 90, 10, 120));
                    c.add_window(Point::new(150, 12), veil);
                }
                c.composite();
            }
            assert!(
                client.back_buffer().pixels() == embedder.back_buffer().pixels(),
                "at {opacity}, {corners:?}"
            );
        }
    }
}

/// A window that catches the pointer by its pixels keeps its own of them, as it
/// was presented: its client's memory is held by nothing, so what is written
/// there after neither shows nor catches.
#[test]
fn a_window_caught_by_its_pixels_keeps_a_copy_of_what_was_presented() {
    let mut c = new_compositor(mode(80, 60), BLUE).expect("compositor");
    let id = c.add_unpresented_window(Point::new(10, 10), 30, 20);
    assert!(c.set_visible(id, true));
    assert!(c.set_pointer_catch(id, PointerCatch::Shape));
    let shape = mode(30, 20);
    let mut picture = opaque(30, 20, RED);
    picture.fill_rect(0, 0, 10, 20, Color::rgba(0, 0, 0, 0));
    let show = |c: &mut Compositor, picture: &Surface, damage: Rect| {
        let (frame, region) = client_frame(picture, &shape);
        c.show_client_frame(id, frame, &shape, &Region::from(damage))
            .expect("shown");
        assert_eq!(alloc::sync::Arc::strong_count(&region), 1, "not held");
    };
    let claims = |c: &Compositor| {
        [(12, 12), (25, 12), (39, 29)].map(|(x, y)| {
            let window = c.window(id).expect("the window");
            window.claims_pointer(Point::new(x, y))
        })
    };
    show(&mut c, &picture, Rect::new(0, 0, 1, 1));
    assert_eq!(claims(&c), [false, true, true], "all of its first");
    c.composite();
    assert_eq!(c.back_buffer().get(25, 12), Some(RED.premultiply()));
    assert_eq!(c.back_buffer().get(12, 12), Some(BLUE.premultiply()));
    // Of the next, what its client named: the rest is as it was presented.
    show(&mut c, &opaque(30, 20, RED), Rect::new(0, 0, 5, 20));
    assert_eq!(claims(&c), [true, true, true]);
    let corner = c.window(id).and_then(|window| window.content_pixel(7, 5));
    assert_eq!(corner, Some(Pixel::TRANSPARENT));
}

#[test]
fn a_released_window_is_asked_to_present_once_when_it_is_shown() {
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    let mut c = releasable_compositor(&PRESSURE, mode(320, 240), BLUE);
    let visible = app_window(&mut c, 10, 10, 40, "visible");
    let hidden = app_window(&mut c, 120, 10, 40, "hidden");
    assert!(c.set_visible(hidden, false));
    c.composite();
    // Hiding a window that still holds its pixels asks for nothing.
    assert!(c.pending_redraws().is_empty());

    PRESSURE.report(PressureBand::Critical);
    assert!(c.release_content_under_pressure() > 0);
    // Nobody is asked to present: the visible window kept its pixels, and the
    // hidden one is told it may let go of its own copies instead.
    assert!(content(&c, visible));
    assert!(c.pending_redraws().is_empty());
    assert_eq!(c.take_released_notices(), alloc::vec![hidden]);
    assert!(
        c.take_released_notices().is_empty(),
        "draining must leave the notices empty"
    );

    // A second release with nothing left to give back asks for nothing.
    assert_eq!(c.release_content_under_pressure(), 0);
    assert!(c.pending_redraws().is_empty());
    assert!(c.take_released_notices().is_empty());

    // Showing a window whose pixels are gone asks, once.
    assert!(c.set_visible(hidden, true));
    assert_eq!(c.pending_redraws(), alloc::vec![hidden]);
    assert!(
        c.pending_redraws().is_empty(),
        "draining must leave the queue empty"
    );

    // One hidden again before it was asked is asked as it is next shown, not while hidden.
    assert!(c.set_visible(hidden, false) && c.set_visible(hidden, true));
    assert!(c.set_visible(hidden, false));
    assert!(c.pending_redraws().is_empty());
    assert!(c.set_visible(hidden, true));
    assert_eq!(c.pending_redraws(), alloc::vec![hidden]);
}

#[test]
fn hiding_a_window_releases_its_content_without_waiting_for_the_band_to_move() {
    // The defect: the ladder reads the band *and* each window's visibility,
    // but ran only on the band's wake — which is edge-triggered. A user
    // minimising a window on a machine whose pressure had already settled
    // therefore freed nothing until the band happened to move again, which on
    // a plateaued machine is never. Minimising a full-screen window is the
    // largest easily-recovered block the desktop holds, so this was the
    // ordinary case, not a corner.
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    let mut c = releasable_compositor(&PRESSURE, mode(320, 240), BLUE);
    let win = app_window(&mut c, 10, 10, 40, "editor");
    present_full(&mut c, win, RED);
    c.composite();
    assert!(content(&c, win));

    // At normal nothing is released: every release costs the owning app a
    // repaint, and there is no reason to spend one.
    assert!(c.set_visible(win, false));
    assert!(
        content(&c, win),
        "normal pressure keeps a hidden window's pixels"
    );
    assert!(c.take_released_notices().is_empty());

    // The band moves once — that is the only wake this test allows — and the
    // window is shown again, so the state under test is "hidden while the band
    // is already above normal", reached with no further band change.
    assert!(c.set_visible(win, true));
    PRESSURE.report(PressureBand::Mild);
    assert_eq!(
        c.release_content_under_pressure(),
        0,
        "a visible window is spared, so the ladder's wake frees nothing"
    );
    assert!(content(&c, win));
    let _ = c.pending_redraws();
    let _ = c.take_released_notices();

    assert!(c.set_visible(win, false));
    assert!(!content(&c, win), "the gesture itself released the pixels");
    assert_eq!(
        c.take_released_notices(),
        alloc::vec![win],
        "and owes its client the news, so both sides let go"
    );
    // Nothing is asked of the app while nobody can see it.
    assert!(c.pending_redraws().is_empty());

    // Shown again, it is asked to present, exactly as after a band-driven
    // release.
    assert!(c.set_visible(win, true));
    assert_eq!(c.pending_redraws(), alloc::vec![win]);
    PRESSURE.report(PressureBand::Normal);
}

#[test]
fn showing_a_window_again_withdraws_a_notice_the_embedder_has_not_acted_on() {
    // A minimise and a restore inside one wake: the embedder never got to
    // unmap its side, so both halves still hold the region and telling the
    // client to let go would cost an unmap and a re-attach that change
    // nothing. The redraw is still owed, because the content did go.
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    let mut c = releasable_compositor(&PRESSURE, mode(320, 240), BLUE);
    let win = app_window(&mut c, 10, 10, 40, "editor");
    present_full(&mut c, win, RED);
    c.composite();

    PRESSURE.report(PressureBand::Mild);
    assert!(c.set_visible(win, false));
    assert!(!content(&c, win));
    assert!(c.set_visible(win, true));
    assert!(
        c.take_released_notices().is_empty(),
        "a notice nobody acted on is withdrawn"
    );
    assert_eq!(c.pending_redraws(), alloc::vec![win]);
    PRESSURE.report(PressureBand::Normal);
}

#[test]
fn hiding_a_window_the_embedder_paints_itself_releases_nothing() {
    // The taskbar, a session dialog, the lock screen: no client to ask, so a
    // release would blank them with no way back. Fail closed, at every band.
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    let mut c = releasable_compositor(&PRESSURE, mode(320, 240), BLUE);
    let own = titled_window(&mut c, 10, 10, 40, "session");
    c.composite();
    assert!(content(&c, own));

    for band in [PressureBand::Mild, PressureBand::Critical] {
        PRESSURE.report(band);
        assert!(c.set_visible(own, false));
        assert!(
            content(&c, own),
            "{band:?} blanked a session-painted window"
        );
        assert!(c.take_released_notices().is_empty(), "{band:?}");
        assert!(c.set_visible(own, true));
    }
    PRESSURE.report(PressureBand::Normal);
}

#[test]
fn an_app_that_ignores_the_redraw_request_leaves_its_window_blank_and_the_desktop_runs_on() {
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    // The event is advisory: a client that never answers simply shows an
    // empty plate inside its frame. Nothing panics, nothing spins, and
    // every other window keeps compositing.
    let mut c = releasable_compositor(&PRESSURE, mode(240, 200), BLUE);
    let answering = app_window(&mut c, 10, 10, 40, "answers");
    present_full(&mut c, answering, GREEN);
    let silent = app_window(&mut c, 120, 10, 40, "silent");
    present_full(&mut c, silent, RED);
    c.composite();
    let _ = c.pending_redraws();

    PRESSURE.report(PressureBand::Mild);
    for id in [answering, silent] {
        assert!(c.set_visible(id, false));
        assert!(c.set_visible(id, true));
    }
    PRESSURE.report(PressureBand::Normal);
    // Both apps were asked; only one of them answers.
    let mut asked = c.pending_redraws();
    asked.sort_unstable_by_key(|id| id.0);
    assert_eq!(asked, alloc::vec![answering, silent]);
    present_full(&mut c, answering, GREEN);

    for _ in 0..3 {
        c.composite();
    }
    let silent_client = c.window_client_rect(silent).expect("client rect");
    let plate = window_plate(&c);
    for y in silent_client.top()..silent_client.bottom() {
        for x in silent_client.left()..silent_client.right() {
            if in_a_client_corner(&c, silent_client, Point::new(x, y)) {
                continue;
            }
            assert_eq!(
                frame_pixel(&c, x.cast_unsigned(), y.cast_unsigned()),
                plate,
                "the silent window stays blank at ({x}, {y})"
            );
        }
    }
    let answered_client = c.window_client_rect(answering).expect("client rect");
    assert_eq!(
        frame_pixel(
            &c,
            answered_client.left().cast_unsigned(),
            answered_client.top().cast_unsigned()
        ),
        [GREEN.r, GREEN.g, GREEN.b, 255]
    );
    // The blank window is still a window: it hit-tests and holds its size.
    assert_eq!(
        c.window_at(Point::new(silent_client.left(), silent_client.top())),
        Some(silent)
    );
    // Nothing was queued again by merely compositing a blank window.
    assert!(c.pending_redraws().is_empty());
}

#[test]
fn tearing_content_down_wipes_every_window_and_asks_nobody_to_redraw() {
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    // The seat is going away, so there is nobody left to present: the
    // pixels are overwritten and no request is raised.
    let mut c = releasable_compositor(&PRESSURE, mode(240, 200), BLUE);
    let a = app_window(&mut c, 10, 10, 40, "a");
    let b = app_window(&mut c, 120, 10, 40, "b");
    present_full(&mut c, a, RED);
    present_full(&mut c, b, GREEN);
    c.composite();
    assert!(c.content_bytes() > 0);

    PRESSURE.report(PressureBand::Mild);
    assert!(c.set_visible(a, false));
    assert!(c.set_visible(a, true));
    c.teardown_content();
    PRESSURE.report(PressureBand::Normal);
    assert_eq!(c.content_bytes(), 0);
    assert!(!c.window(a).expect("window").has_content());
    assert!(!c.window(b).expect("window").has_content());
    assert!(
        c.pending_redraws().is_empty(),
        "a torn-down seat has nobody to present"
    );
}

#[test]
fn a_window_the_embedder_paints_itself_is_never_released() {
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    // The taskbar, a session dialog, the lock screen: nobody would answer
    // a redraw request for them, so releasing their pixels would blank
    // them permanently. An un-declared window keeps every pixel.
    let mut c = releasable_compositor(&PRESSURE, mode(240, 200), BLUE);
    let session_painted = titled_window(&mut c, 10, 10, 40, "bar");
    let app = app_window(&mut c, 120, 10, 40, "app");
    assert!(!c
        .window(session_painted)
        .expect("window")
        .is_app_presented());
    c.composite();
    assert!(c.set_visible(session_painted, false));
    assert!(c.set_visible(app, false));

    // Even hidden, no client would present it again.
    PRESSURE.report(PressureBand::Critical);
    assert!(c.release_content_under_pressure() > 0);
    PRESSURE.report(PressureBand::Normal);
    assert!(
        c.window(session_painted).expect("window").has_content(),
        "a window nobody can redraw must keep its pixels"
    );
    assert!(!c.window(app).expect("window").has_content());
    assert_eq!(c.take_released_notices(), alloc::vec![app]);
    assert!(c.pending_redraws().is_empty());
}

// --- The desktop layer ----------------------------------------------------

#[test]
fn the_desktop_layer_draws_over_the_background_and_under_every_window() {
    let mut c = new_compositor(mode(20, 20), BLUE).expect("compositor");
    c.set_desktop(opaque(20, 20, GREEN));
    let win = c.add_window(Point::new(0, 0), opaque(4, 4, RED));
    c.composite();

    // Under the window the window wins; everywhere else the desktop layer
    // covers the background entirely.
    assert_eq!(frame_pixel(&c, 1, 1), [255, 0, 0, 255]);
    assert_eq!(frame_pixel(&c, 10, 10), [0, 255, 0, 255]);

    // Raising or hiding a window cannot put anything beneath the layer: the
    // layer has no place in the z-order at all.
    assert!(c.set_visible(win, false));
    c.composite();
    assert_eq!(frame_pixel(&c, 1, 1), [0, 255, 0, 255]);
}

#[test]
fn a_desktop_layer_smaller_than_the_screen_leaves_the_background_showing() {
    let mut c = new_compositor(mode(20, 20), BLUE).expect("compositor");
    c.set_desktop(opaque(8, 8, GREEN));
    assert_eq!(c.desktop_bounds(), Some(Rect::new(0, 0, 8, 8)));
    c.composite();

    assert_eq!(frame_pixel(&c, 4, 4), [0, 255, 0, 255]);
    assert_eq!(frame_pixel(&c, 12, 4), [0, 0, 255, 255], "past its width");
    assert_eq!(frame_pixel(&c, 4, 12), [0, 0, 255, 255], "past its height");
}

#[test]
fn setting_and_clearing_the_desktop_layer_damages_exactly_what_it_covered() {
    let mut c = new_compositor(mode(20, 20), BLUE).expect("compositor");
    c.composite();
    assert!(!c.has_damage());

    c.set_desktop(opaque(8, 8, GREEN));
    assert!(c.has_damage(), "installing a layer repaints its footprint");
    c.composite();
    assert_eq!(frame_pixel(&c, 4, 4), [0, 255, 0, 255]);

    // Replacing it damages both the old footprint and the new one, so a
    // shrinking layer cannot leave its old pixels behind.
    c.set_desktop(opaque(4, 4, RED));
    c.composite();
    assert_eq!(frame_pixel(&c, 2, 2), [255, 0, 0, 255]);
    assert_eq!(
        frame_pixel(&c, 6, 6),
        [0, 0, 255, 255],
        "the old layer is gone"
    );

    assert!(c.clear_desktop(), "a layer was installed");
    c.composite();
    assert_eq!(frame_pixel(&c, 2, 2), [0, 0, 255, 255]);
    assert!(!c.clear_desktop(), "clearing twice changes nothing");
    assert!(!c.has_damage());
}

#[test]
fn repainting_the_desktop_layer_reuses_its_buffer_and_damages_its_footprint() {
    let mut c = new_compositor(mode(20, 20), BLUE).expect("compositor");
    c.composite();
    assert!(!c.has_damage());

    // With no layer installed the first repaint allocates one at exactly the
    // screen's extent, whatever the painter chooses to draw into it.
    let whole = Region::from(c.screen_rect());
    assert!(c.repaint_desktop(&whole, |surface, rects| {
        assert_eq!(rects, [Rect::new(0, 0, 20, 20)], "the whole layer");
        paint_marked_rects(surface, rects, GREEN);
    }));
    assert_eq!(c.desktop_bounds(), Some(Rect::new(0, 0, 20, 20)));
    assert!(c.has_damage());
    c.composite();
    assert_eq!(frame_pixel(&c, 10, 10), [0, 255, 0, 255]);

    // A second repaint paints into that very buffer: the painter sees the
    // pixels the previous one left, which is what lets a wallpapered desktop
    // touch only the tiles that changed.
    let mut corner = Region::new();
    corner.add(Rect::new(0, 0, 4, 4));
    assert!(c.repaint_desktop(&corner, |surface, rects| {
        assert_eq!(surface.get(10, 10), Some(GREEN.premultiply()));
        paint_marked_rects(surface, rects, RED);
    }));
    c.composite();
    assert_eq!(frame_pixel(&c, 2, 2), [255, 0, 0, 255]);
    assert_eq!(frame_pixel(&c, 10, 10), [0, 255, 0, 255], "kept its pixels");
}

/// A repaint of part of the layer is the ordinary case — an icon takes the
/// hover — and it must cost that part. The layer is the bottom of the stack,
/// so marking all of it would recomposite every window above it and blur
/// every frosted backdrop over it again.
#[test]
fn repainting_part_of_the_desktop_layer_marks_only_that_part() {
    let mut c = new_compositor(mode(20, 20), BLUE).expect("compositor");
    c.set_desktop(opaque(20, 20, GREEN));
    c.composite();
    assert!(!c.has_damage());

    let mut area = Region::new();
    area.add(Rect::new(2, 3, 5, 4));
    assert!(c.repaint_desktop(&area, |surface, rects| {
        assert_eq!(rects, [Rect::new(2, 3, 5, 4)], "only what was asked for");
        paint_marked_rects(surface, rects, RED);
    }));
    let composed = c.composite();
    assert_eq!(
        composed.rects(),
        [Rect::new(2, 3, 5, 4)],
        "the rectangle, not the screen"
    );
    assert_eq!(c.frame_stats().damaged_px, 20);
    assert_eq!(frame_pixel(&c, 3, 4), [255, 0, 0, 255]);
    assert_eq!(frame_pixel(&c, 10, 10), [0, 255, 0, 255], "untouched");

    // Two disjoint cells — the icon that lost the hover and the one that took
    // it — are two rectangles, and the pixels between them are not repainted.
    let mut cells = Region::new();
    cells.add(Rect::new(1, 1, 2, 2));
    cells.add(Rect::new(16, 16, 2, 2));
    assert!(c.repaint_desktop(&cells, |surface, rects| {
        assert_eq!(rects.len(), 2, "two cells, two rectangles");
        paint_marked_rects(surface, rects, BLUE);
    }));
    let composed = c.composite();
    assert_eq!(composed.rects().len(), 2, "two cells, still two");
    assert_eq!(
        c.frame_stats().damaged_px,
        8,
        "both cells and nothing between them"
    );

    // An area the layer does not cover damages nothing at all, rather than
    // falling back to the whole layer.
    let mut off = Region::new();
    off.add(Rect::new(40, 40, 4, 4));
    assert!(c.repaint_desktop(&off, |_, _| panic!("nothing to paint")));
    assert!(!c.has_damage(), "no pixel of the layer was asked for");
}

/// A display that takes each present and counts it, copying nothing, so a
/// metered frame measures the compositor's own allocations alone.
struct TakingDisplay {
    mode: DisplayMode,
    presents: usize,
}

impl Presenter for TakingDisplay {
    fn mode(&self) -> DisplayMode {
        self.mode
    }

    fn ready(&self) -> bool {
        true
    }

    fn present(&mut self, _frame: &[u8], _damage: &[DamageRect]) -> Result<(), DriverError> {
        self.presents += 1;
        Ok(())
    }

    fn set_power(&mut self, _power: DisplayPower) -> Result<(), DriverError> {
        Ok(())
    }
}

/// Damage of two rectangles inside an 8x6 window's content.
fn two_rect_damage() -> Region {
    let mut area = Region::new();
    area.add(Rect::new(1, 2, 3, 2));
    area.add(Rect::new(0, 5, 8, 1));
    area
}

/// A repaint of a window's kept content — every screensaver frame, every menu
/// highlight — copies its damage into storage the compositor keeps, and marks
/// it into the damage buffer the last composite handed back, so it allocates
/// nothing of its own.
#[test]
fn a_repaint_of_kept_content_allocates_nothing_of_its_own() {
    let screen = mode(20, 20);
    let mut c = new_compositor(screen, BLUE).expect("compositor");
    let mut display = TakingDisplay {
        mode: screen,
        presents: 0,
    };
    let id = c.add_window(Point::new(4, 5), opaque(8, 6, GREEN));
    let area = two_rect_damage();
    let repaint = |c: &mut Compositor| {
        let mut painted = 0;
        let repainted = c.repaint_window(id, (8, 6), &area, |surface, rects| {
            painted = rects.len();
            paint_marked_rects(surface, rects, RED);
        });
        assert!(repainted);
        assert_eq!(painted, 2, "the painter is handed both rectangles");
    };
    repaint(&mut c);
    c.present(&mut display).expect("presented");

    let ((), metering) = tairix_fuzzseed::meter::metered(|| repaint(&mut c));
    assert_eq!(metering.allocations, 0, "{metering:?}");
}

/// A frame that repaints kept window content and presents it allocates nothing
/// once the compositor's kept storage has grown: the source list each
/// composited rectangle draws from is held inline, not built on the heap.
#[test]
fn a_frame_repainting_kept_window_content_and_presenting_it_allocates_nothing() {
    let screen = mode(20, 20);
    let mut c = new_compositor(screen, BLUE).expect("compositor");
    let mut display = TakingDisplay {
        mode: screen,
        presents: 0,
    };
    let below = c.add_window(Point::new(2, 3), opaque(10, 8, GREEN));
    let id = c.add_window(Point::new(4, 5), opaque(8, 6, GREEN));
    assert_ne!(below, id);
    let area = two_rect_damage();
    let frame = |c: &mut Compositor, display: &mut TakingDisplay| {
        assert!(c.repaint_window(id, (8, 6), &area, |surface, rects| {
            paint_marked_rects(surface, rects, RED);
        }));
        c.present(display).expect("presented");
    };
    frame(&mut c, &mut display);
    frame(&mut c, &mut display);

    let presents = display.presents;
    let ((), metering) = tairix_fuzzseed::meter::metered(|| frame(&mut c, &mut display));
    assert_eq!(display.presents, presents + 1, "the frame was presented");
    assert_eq!(metering.allocations, 0, "{metering:?}");
}

/// A frame that repaints part of the desktop layer and presents it — an icon
/// hover, a selection, a crossfade step — allocates nothing of its own once
/// the compositor's kept storage has grown: the repaint copies its damage into
/// storage it keeps, and the composite reuses its plan, its hit list, its
/// damage buffer and the region it presents.
#[test]
fn a_frame_repainting_the_desktop_allocates_nothing_of_its_own() {
    let screen = mode(20, 20);
    let mut c = new_compositor(screen, BLUE).expect("compositor");
    let mut display = TakingDisplay {
        mode: screen,
        presents: 0,
    };
    c.set_desktop(ramp_surface(20));
    let area = two_rect_damage();
    let frame = |c: &mut Compositor, display: &mut TakingDisplay| {
        let mut painted = 0;
        let repainted = c.repaint_desktop(&area, |surface, rects| {
            painted = rects.len();
            paint_marked_rects(surface, rects, RED);
        });
        assert!(repainted);
        assert_eq!(painted, 2, "the painter is handed both rectangles");
        c.present(display).expect("presented");
    };
    // Installing the layer damaged the whole screen; the second frame is the
    // shape the measured one has.
    frame(&mut c, &mut display);
    frame(&mut c, &mut display);

    let presents = display.presents;
    let ((), metering) = tairix_fuzzseed::meter::metered(|| frame(&mut c, &mut display));
    assert_eq!(
        display.presents,
        presents + 1,
        "the frame reached the display"
    );
    assert_eq!(metering.allocations, 0, "{metering:?}");
}

/// A window the embedder paints itself — a menu plate — is retained chrome:
/// repainting part of it keeps the rest of its pixels and marks only that
/// part, which is what makes a menu highlight cost two rows rather than a
/// plate re-blended over a frosted backdrop.
#[test]
fn repainting_part_of_a_window_keeps_its_pixels_and_marks_only_that_part() {
    let mut c = new_compositor(mode(20, 20), BLUE).expect("compositor");
    let id = c.add_window(Point::new(4, 5), opaque(8, 6, GREEN));
    c.composite();
    assert!(!c.has_damage());

    let mut area = Region::new();
    area.add(Rect::new(1, 2, 3, 2));
    assert!(c.repaint_window(id, (8, 6), &area, |surface, rects| {
        assert_eq!(rects, [Rect::new(1, 2, 3, 2)], "only what was asked for");
        assert_eq!(
            surface.get(0, 0),
            Some(GREEN.premultiply()),
            "the painter sees the pixels the last one left"
        );
        paint_marked_rects(surface, rects, RED);
    }));
    let composed = c.composite();
    assert_eq!(
        composed.rects(),
        [Rect::new(5, 7, 3, 2)],
        "the window-local rectangle, placed at the window's origin"
    );
    assert_eq!(frame_pixel(&c, 5, 7), [255, 0, 0, 255]);
    assert_eq!(frame_pixel(&c, 4, 5), [0, 255, 0, 255], "kept its pixels");

    // Two disjoint rows — the one the mark left and the one it arrived on —
    // are two rectangles, and what lies between them is not repainted.
    let mut rows = Region::new();
    rows.add(Rect::new(0, 0, 8, 1));
    rows.add(Rect::new(0, 5, 8, 1));
    assert!(c.repaint_window(id, (8, 6), &rows, |surface, rects| {
        assert_eq!(rects.len(), 2, "two rows, two rectangles");
        paint_marked_rects(surface, rects, BLUE);
    }));
    assert_eq!(c.composite().rects().len(), 2, "two rows, still two");
    assert_eq!(
        frame_pixel(&c, 6, 8),
        [255, 0, 0, 255],
        "between them, kept"
    );

    // Nothing asked for is nothing painted and nothing marked, so a surface
    // the chain says is current costs a present nothing at all.
    assert!(c.repaint_window(id, (8, 6), &Region::new(), |_, _| panic!(
        "nothing to paint"
    )));
    assert!(!c.has_damage());
}

/// A window whose content is not the size being painted is given a fresh
/// buffer and painted whole, and its geometry follows that size: a buffer that
/// carried nothing over has nothing for a partial paint to preserve.
#[test]
fn repainting_a_window_at_another_size_replaces_its_buffer_whole() {
    let mut c = new_compositor(mode(20, 20), BLUE).expect("compositor");
    let id = c.add_window(Point::new(2, 2), opaque(4, 4, GREEN));
    c.composite();

    let mut area = Region::new();
    area.add(Rect::new(0, 0, 1, 1));
    assert!(
        c.keeps_content(id, (4, 4)),
        "a partial repaint at its own size keeps it"
    );
    assert!(
        !c.keeps_content(id, (8, 6)),
        "one at another size would not"
    );
    assert!(c.repaint_window(id, (8, 6), &area, |surface, rects| {
        assert_eq!((surface.width(), surface.height()), (8, 6));
        assert_eq!(rects, [Rect::new(0, 0, 8, 6)], "a fresh buffer, whole");
        paint_marked_rects(surface, rects, RED);
    }));
    assert!(c.keeps_content(id, (8, 6)));
    assert!(!c.keeps_content(WindowId(9_999), (8, 6)), "no such window");
    assert_eq!(
        c.window(id).expect("live").bounds(),
        Rect::new(2, 2, 8, 6),
        "the window follows the size it was painted at"
    );
    c.composite();
    assert_eq!(frame_pixel(&c, 9, 7), [255, 0, 0, 255]);

    // An unknown window is refused rather than painted somewhere, and marks
    // nothing.
    assert!(
        !c.repaint_window(WindowId(9_999), (8, 6), &area, |_, _| panic!(
            "no such window"
        ))
    );
    assert!(!c.has_damage());
}

#[test]
fn repainting_the_desktop_layer_re_allocates_when_the_screen_size_changed() {
    let mut c = new_compositor(mode(20, 20), BLUE).expect("compositor");
    // A layer installed at some other extent (a mode change, or an owner that
    // installed a partial layer) is replaced by a screen-sized one rather
    // than painted into at the wrong size.
    c.set_desktop(opaque(8, 8, GREEN));
    // Asking for one small rectangle still paints the whole fresh layer: a
    // buffer that has just been allocated holds no pixels worth preserving.
    let mut area = Region::new();
    area.add(Rect::new(1, 1, 2, 2));
    assert!(c.repaint_desktop(&area, |surface, rects| {
        assert_eq!((surface.width(), surface.height()), (20, 20));
        assert_eq!(rects, [Rect::new(0, 0, 20, 20)], "a fresh layer, whole");
        paint_marked_rects(surface, rects, RED);
    }));
    assert_eq!(c.desktop_bounds(), Some(Rect::new(0, 0, 20, 20)));
    c.composite();
    assert_eq!(frame_pixel(&c, 18, 18), [255, 0, 0, 255]);
}

#[test]
fn a_new_mode_is_adopted_whole_and_keeps_the_served_windows() {
    // A desktop resumed onto a different monitor keeps its apps.
    let mut c = new_compositor(mode(16, 16), BLUE).expect("compositor");
    let win = c.add_window(Point::new(2, 2), opaque(4, 4, RED));
    c.composite();

    assert!(c.set_mode(mode(32, 24)));

    assert_eq!(c.mode(), mode(32, 24));
    assert_eq!(c.screen_rect(), Rect::new(0, 0, 32, 24));
    assert_eq!(c.frame().len(), 32 * 4 * 24);
    assert!(c.window(win).is_some(), "the served window survives");
    // The whole new screen is damaged, so the first frame after a re-mode is
    // complete rather than a patch of the old one.
    let damage = c.composite();
    assert_eq!(damage.bounds(), Rect::new(0, 0, 32, 24));
    assert_eq!(frame_pixel(&c, 4, 4), [255, 0, 0, 255]);
    assert_eq!(frame_pixel(&c, 30, 22), [0, 0, 255, 255]);
}

#[test]
fn a_window_outside_the_smaller_new_screen_is_clipped_not_lost() {
    let mut c = new_compositor(mode(32, 32), BLUE).expect("compositor");
    let win = c.add_window(Point::new(20, 20), opaque(8, 8, RED));

    assert!(c.set_mode(mode(16, 16)));

    assert!(c.window(win).is_some());
    c.composite();
    assert_eq!(frame_pixel(&c, 15, 15), [0, 0, 255, 255]);
}

#[test]
fn re_adopting_the_same_mode_costs_nothing_and_changes_nothing() {
    let mut c = new_compositor(mode(16, 16), BLUE).expect("compositor");
    c.composite();

    assert!(c.set_mode(mode(16, 16)));

    // No damage was raised, so an unchanged mode does not force a full
    // repaint of a screen that already holds the right pixels.
    assert!(c.composite().bounds().is_empty());
}

#[test]
fn a_mode_that_cannot_be_drawn_is_refused_and_leaves_the_compositor_intact() {
    let mut c = new_compositor(mode(16, 16), BLUE).expect("compositor");
    c.add_window(Point::new(2, 2), opaque(4, 4, RED));
    c.composite();

    // A stride too small for one scanline, and an extent with no pixels:
    // both leave the old mode in force rather than half-adopting one the
    // compositor would scan out as garbage.
    let short_stride = DisplayMode {
        stride_bytes: 8,
        ..mode(16, 16)
    };
    assert!(!c.set_mode(short_stride));
    assert!(!c.set_mode(mode(0, 16)));

    assert_eq!(c.mode(), mode(16, 16));
    assert_eq!(c.frame().len(), 16 * 4 * 16);
    assert_eq!(frame_pixel(&c, 4, 4), [255, 0, 0, 255]);
}

// ---- a desktop smaller than its output ---------------------------------

#[test]
fn a_smaller_desktop_is_composed_at_its_size_and_fills_the_output() {
    let mut c = new_compositor(mode(32, 24), BLUE).expect("compositor");
    c.add_window(Point::new(0, 0), opaque(8, 6, RED));
    c.composite();

    assert!(c.set_desktop_size(16, 12));

    assert_eq!(c.screen_rect(), Rect::new(0, 0, 16, 12));
    assert_eq!(c.mode(), mode(32, 24), "the output keeps its own mode");
    assert_eq!(c.frame().len(), 32 * 4 * 24);
    let presented = c.composite();
    assert_eq!(
        presented.bounds(),
        Rect::new(0, 0, 32, 24),
        "the output, whole"
    );
    // The window is the desktop's top-left quarter, and so the output's.
    assert_eq!(frame_pixel(&c, 4, 4), [255, 0, 0, 255]);
    assert_eq!(frame_pixel(&c, 28, 20), [0, 0, 255, 255]);
}

#[test]
fn a_change_on_a_smaller_desktop_reaches_only_the_output_pixels_it_moves() {
    let mut c = new_compositor(mode(64, 48), BLUE).expect("compositor");
    assert!(c.set_desktop_size(32, 24));
    let win = c.add_window(Point::new(2, 2), opaque(4, 4, RED));
    c.composite();

    assert!(c.set_surface(win, opaque(4, 4, GREEN)));
    let presented = c.composite().bounds();

    // The window's 4x4 desktop pixels are 8x8 of the output, and the filter
    // reaches a little past them, never across the screen.
    assert!(
        presented.width <= 16 && presented.height <= 16,
        "{presented:?} is wider than what the change reaches"
    );
    assert!(presented.contains(Point::new(4, 4)) && presented.contains(Point::new(11, 11)));
    assert_eq!(frame_pixel(&c, 8, 8), [0, 255, 0, 255]);
}

#[test]
fn a_desktop_rectangle_reaches_its_scaled_image_and_the_filters_reach_on_the_output() {
    let reached = crate::output_reach(Rect::new(100, 100, 200, 100), (800, 600), (1024, 768));
    let scaled = Rect::new(128, 128, 256, 128);
    assert!(
        reached.left() < scaled.left()
            && reached.top() < scaled.top()
            && reached.right() > scaled.right()
            && reached.bottom() > scaled.bottom(),
        "{reached:?} must cover {scaled:?} and the filter's reach past it"
    );
    assert_eq!(
        crate::output_reach(Rect::new(-50, -50, 2000, 2000), (800, 600), (1024, 768)),
        Rect::new(0, 0, 1024, 768),
        "a rectangle overhanging the desktop reaches only what the desktop does"
    );
    assert!(crate::output_reach(Rect::new(900, 0, 40, 40), (800, 600), (1024, 768)).is_empty());
}

#[test]
fn a_fade_on_a_smaller_desktop_dims_the_resampled_picture() {
    let mut c = new_compositor(mode(32, 24), WHITE).expect("compositor");
    assert!(c.set_desktop_size(16, 12));
    c.composite();
    assert_eq!(frame_pixel(&c, 10, 10), [255, 255, 255, 255]);

    assert!(c.set_reveal(0));
    assert_eq!(c.composite().bounds(), Rect::new(0, 0, 32, 24));
    assert_eq!(frame_pixel(&c, 10, 10), [0, 0, 0, 255]);
    assert!(c.set_reveal(u8::MAX));
    c.composite();
    assert_eq!(frame_pixel(&c, 10, 10), [255, 255, 255, 255]);
}

#[test]
fn a_desktop_larger_than_its_output_or_without_pixels_is_refused() {
    let mut c = new_compositor(mode(32, 24), BLUE).expect("compositor");
    c.composite();
    assert!(!c.set_desktop_size(33, 24));
    assert!(!c.set_desktop_size(32, 25));
    assert!(!c.set_desktop_size(0, 12));
    assert_eq!(c.screen_rect(), Rect::new(0, 0, 32, 24));
    assert!(c.composite().bounds().is_empty(), "a refusal marks nothing");
}

#[test]
fn the_outputs_own_size_composes_straight_into_the_frame_again() {
    let mut c = new_compositor(mode(32, 24), BLUE).expect("compositor");
    c.add_window(Point::new(3, 3), opaque(5, 5, RED));
    assert!(c.set_desktop_size(16, 12));
    c.composite();
    assert!(c.set_desktop_size(32, 24));
    c.composite();
    let composed: alloc::vec::Vec<[u8; 4]> = c
        .back_buffer()
        .pixels()
        .iter()
        .map(|pixel| [pixel.r, pixel.g, pixel.b, pixel.a])
        .collect();
    assert_eq!(
        frame_pixels(&c),
        composed,
        "the frame is the composite again"
    );
    assert!(c.set_desktop_size(16, 12));
    assert!(c.set_mode(mode(24, 20)));
    assert_eq!(
        c.screen_rect(),
        Rect::new(0, 0, 24, 20),
        "a new mode is its own size"
    );
}

// ---- screen reveal ---------------------------------------------------

/// A 16×12 scene taking every path a composed pixel has to the scan-out
/// frame: the root fill, a desktop layer, an opaque window, a frosted one
/// (whose rectangle is composed in two segments, the second continuing over
/// the first's blurred result), a translucent one, and the cursor on top.
fn revealable_scene() -> Compositor {
    let mut c = new_compositor(mode(16, 12), BLUE).expect("compositor");
    c.set_desktop(opaque(16, 12, GREEN));
    c.add_window(Point::new(1, 1), opaque(6, 6, RED));
    let glass = c.add_window(Point::new(4, 2), clear(8, 8));
    assert!(c.set_backdrop_blur(glass, 2));
    let sheer = c.add_window(Point::new(9, 5), opaque(5, 5, RED));
    assert!(c.set_opacity(sheer, 128));
    c.set_cursor(solid_cursor(4, GREEN), Point::new(11, 7));
    c.composite();
    c
}

/// Every scan-out pixel of `c` in row-major order.
fn frame_pixels(c: &Compositor) -> alloc::vec::Vec<[u8; 4]> {
    let info = c.mode();
    (0..info.height_px)
        .flat_map(|y| (0..info.width_px).map(move |x| (x, y)))
        .map(|(x, y)| frame_pixel(c, x, y))
        .collect()
}

#[test]
fn a_fully_revealed_screen_is_the_frame_the_compositor_always_produced() {
    let untouched = revealable_scene();
    let mut revealed = revealable_scene();

    // The strength already in force: no pixel changes and no frame is owed,
    // so a desktop that never fades pays nothing for the reveal at all.
    assert!(!revealed.set_reveal(u8::MAX));
    assert!(!revealed.has_damage());
    assert_eq!(revealed.frame(), untouched.frame());
}

#[test]
fn a_completed_reveal_restores_every_byte_of_the_frame() {
    let untouched = revealable_scene();
    let mut fading = revealable_scene();

    assert!(fading.set_reveal(0));
    fading.composite();
    assert!(fading.set_reveal(96));
    fading.composite();
    assert!(fading.set_reveal(u8::MAX));
    fading.composite();

    assert_eq!(
        fading.frame(),
        untouched.frame(),
        "the dimming never touched the composed colour it was applied to"
    );
}

#[test]
fn a_half_reveal_scales_every_composed_pixel_towards_black() {
    let lit = frame_pixels(&revealable_scene());
    let mut c = revealable_scene();

    assert!(c.set_reveal(128));
    c.composite();

    for (i, (dim, lit)) in frame_pixels(&c).iter().zip(&lit).enumerate() {
        let expected = [
            div255(u32::from(lit[0]) * 128),
            div255(u32::from(lit[1]) * 128),
            div255(u32::from(lit[2]) * 128),
            lit[3],
        ];
        assert_eq!(*dim, expected, "pixel {i}");
    }
    // Applied on the way out, so the composed colour a later frame blends
    // against — a frosted backdrop, a continuing segment — is undimmed.
    assert_eq!(
        c.back_buffer().get(0, 0),
        revealable_scene().back_buffer().get(0, 0)
    );
}

#[test]
fn a_reveal_of_zero_presents_a_black_screen() {
    let mut c = revealable_scene();

    assert!(c.set_reveal(0));
    c.composite();

    for (i, pixel) in frame_pixels(&c).iter().enumerate() {
        assert_eq!(
            *pixel,
            [0, 0, 0, 255],
            "pixel {i} is black and still opaque"
        );
    }
}

#[test]
fn the_premultiplied_invariant_holds_at_every_reveal_strength() {
    let mut c = revealable_scene();
    let mut previous = frame_pixels(&c);

    for strength in [192u8, 128, 64, 1, 0] {
        assert!(c.set_reveal(strength));
        c.composite();
        let now = frame_pixels(&c);
        for (i, (pixel, was)) in now.iter().zip(&previous).enumerate() {
            let [red, green, blue, alpha] = *pixel;
            assert_eq!(
                alpha, was[3],
                "pixel {i}: alpha is not the reveal's to scale"
            );
            assert!(
                red <= alpha && green <= alpha && blue <= alpha,
                "pixel {i} left premultiplied range at {strength}"
            );
            assert!(
                red <= was[0] && green <= was[1] && blue <= was[2],
                "pixel {i} brightened as the screen darkened at {strength}"
            );
        }
        previous = now;
    }
}

#[test]
fn changing_the_reveal_repaints_the_whole_screen_and_repeating_it_repaints_nothing() {
    let mut c = revealable_scene();
    assert!(!c.has_damage());

    // Every pixel's presented value changed, so every pixel is owed.
    assert!(c.set_reveal(64));
    assert_eq!(composite_checked(&mut c).bounds(), c.screen_rect());

    assert!(!c.set_reveal(64));
    assert!(!c.has_damage());
}

/// The screen the fade is applied to, re-composited whole at `strength` — what
/// a fade step used to cost every frame, and the reference its cheap form must
/// match byte for byte.
///
/// Re-installing the desktop layer it already carries is what forces the whole
/// composite: it marks both footprints, which is the screen here, and lays back
/// the very pixels that were there — so the composed scene is unchanged and only
/// the work done to arrive at it differs.
fn recomposed_at_reveal(strength: u8) -> Compositor {
    let mut c = revealable_scene();
    assert!(c.set_reveal(strength));
    c.set_desktop(opaque(16, 12, GREEN));
    c.composite();
    assert!(
        c.frame_stats().blended_px > 0,
        "the reference must genuinely compose the scene it is compared against"
    );
    c
}

#[test]
fn a_fade_step_re_encodes_the_screen_and_composes_none_of_it() {
    let mut faded = revealable_scene();
    assert!(faded.set_reveal(128));
    assert_eq!(
        composite_checked(&mut faded).bounds(),
        faded.screen_rect(),
        "every pixel's presented value moved, so every pixel is owed"
    );

    let stats = faded.frame_stats();
    assert_eq!(
        (stats.blended_px, stats.opaque_px, stats.blur_px),
        (0, 0, 0),
        "no composed pixel moved, so nothing may be blended, copied or blurred"
    );
    assert_eq!(
        stats.encoded_px,
        u64::from(16u32 * 12),
        "and every one of them is encoded afresh, exactly once"
    );

    assert_eq!(
        faded.frame(),
        recomposed_at_reveal(128).frame(),
        "the cheap fade step presents what the whole recomposite presented"
    );
}

#[test]
fn a_fade_step_landing_with_a_repaint_encodes_each_pixel_once() {
    let mut mixed = revealable_scene();
    assert!(mixed.move_cursor(Point::new(4, 3)));
    assert!(mixed.set_reveal(200));
    mixed.composite();

    assert_eq!(
        mixed.frame_stats().encoded_px,
        u64::from(16u32 * 12),
        "the cursor's own rectangles encoded there and the re-encode took the \
         rest: no pixel is encoded twice"
    );

    let mut reference = revealable_scene();
    assert!(reference.move_cursor(Point::new(4, 3)));
    assert!(reference.set_reveal(200));
    reference.set_desktop(opaque(16, 12, GREEN));
    reference.composite();

    assert_eq!(
        mixed.frame(),
        reference.frame(),
        "and the repaint and the re-encode together present what one whole \
         recomposite would"
    );
}

#[test]
fn a_mode_change_keeps_a_reveal_in_flight() {
    let mut c = new_compositor(mode(16, 16), BLUE).expect("compositor");
    assert!(c.set_reveal(0));

    assert!(c.set_mode(mode(24, 20)));

    assert_eq!(
        c.reveal(),
        0,
        "a session that re-modes mid-fade keeps fading"
    );
    c.composite();
    assert_eq!(frame_pixel(&c, 20, 18), [0, 0, 0, 255]);
}

// ---- banded (parallel) compositing -----------------------------------

/// The shared order-shuffling runner, installed on a compositor.
///
/// It exercises exactly what a real pool changes about a composite: how many
/// bands a rectangle is split into and in what order they run. Running them on
/// one thread is what makes the comparison below a proof about the *split*
/// rather than about thread timing — bit-identity cannot be a matter of luck.
pub(crate) type Banded = tairix_parallel::Reversed;

/// A runner of this width, leaked so it can be installed as the
/// `&'static dyn JobRunner` an embedder would hand over. One per test, so tests
/// running concurrently cannot see each other's counts.
pub(crate) fn install_banded(width: usize, into: &mut Compositor) -> &'static Banded {
    let runner: &'static Banded =
        alloc::boxed::Box::leak(alloc::boxed::Box::new(Banded::new(width)));
    into.set_job_runner(runner);
    runner
}

/// Two compositors given identical scenes, one composing each rectangle on the
/// calling thread and one splitting every rectangle into bands that run in
/// reverse order.
struct BandedWays {
    whole: Compositor,
    banded: Compositor,
    runner: &'static Banded,
}

impl BandedWays {
    fn new(mode: DisplayMode) -> Self {
        let whole = new_compositor(mode, BLUE).expect("compositor");
        let mut banded = new_compositor(mode, BLUE).expect("compositor");
        let runner = install_banded(8, &mut banded);
        Self {
            whole,
            banded,
            runner,
        }
    }

    /// Apply `act` to both, asserting they agree on what it returned — window
    /// ids are handed out in order, so the two stacks stay identical.
    fn both<T>(&mut self, act: impl Fn(&mut Compositor) -> T) -> T
    where
        T: core::fmt::Debug + PartialEq,
    {
        let whole = act(&mut self.whole);
        let banded = act(&mut self.banded);
        assert_eq!(whole, banded, "the two compositors took different paths");
        whole
    }

    /// Composite both and require every byte, and every counted pixel, to
    /// agree.
    fn settle(&mut self, step: &str) {
        let one = self.whole.composite();
        let many = self.banded.composite();
        assert_eq!(one, many, "damage differs after {step}");
        assert_eq!(
            self.whole.frame(),
            self.banded.frame(),
            "scan-out differs after {step}"
        );
        assert_eq!(
            self.whole.back_buffer().pixels(),
            self.banded.back_buffer().pixels(),
            "back buffer differs after {step}"
        );
        assert_eq!(
            self.whole.frame_stats(),
            self.banded.frame_stats(),
            "frame cost differs after {step}"
        );
    }
}

#[test]
fn splitting_a_composite_into_bands_changes_nothing_it_draws() {
    // The whole claim parallel compositing rests on: a rectangle composed in
    // bands, in any order, is byte-for-byte the rectangle composed in one pass,
    // and it costs the same counted work. Every kind of layer a band can meet
    // is in the scene — the root fill, the desktop layer, opaque and translucent
    // windows, decorated furniture, a rounded shape, a blurred backdrop, the
    // cursor overlay, and a screen fade.
    let mut both = BandedWays::new(mode(256, 192));
    both.settle("the first whole-screen frame");

    both.both(|c| {
        let mut desktop = opaque(256, 192, GREEN);
        desktop.fill_rect(10, 10, 60, 40, RED);
        c.set_desktop(desktop);
    });
    both.settle("a desktop layer");

    let under = both.both(|c| add_client_window(c, Point::new(8, 6), &opaque(180, 120, RED)));
    both.settle("an opaque window");

    let glass = both.both(|c| c.add_window(Point::new(40, 30), opaque(150, 110, BLUE)));
    both.both(|c| c.set_opacity(glass, 150));
    both.settle("a translucent window over it");

    both.both(|c| c.set_corners(glass, Corners::Rounded { radius: 9 }));
    both.settle("rounded");

    both.both(|c| c.set_backdrop_blur(glass, 4));
    both.settle("blurred as well as translucent");

    both.both(|c| c.move_window(glass, Point::new(46, 34)));
    both.settle("dragged, so a retained backdrop is copied back");

    both.both(|c| present_content(c, under, paint_dot));
    both.settle("the window underneath repainted");

    both.both(|c| c.set_window_frame(glass, WindowFrame::new(decorated())));
    both.both(|c| c.set_window_title(glass, "Banded"));
    both.settle("decorated, so furniture is drawn and a shadow is cast");

    let popup = both.both(|c| c.add_window(Point::new(120, 90), opaque(70, 50, GREEN)));
    both.both(|c| c.set_corners(popup, Corners::painted(7)));
    both.both(|c| c.set_casts_shadow(popup, true));
    both.settle("a painted popup casting its shadow over the others");

    both.both(|c| {
        c.set_cursor(solid_cursor(12, GREEN), Point::new(90, 70));
        true
    });
    both.settle("a cursor overlay");

    both.both(|c| c.set_reveal(128));
    both.settle("a screen fade in flight");

    both.both(|c| c.set_reveal(u8::MAX));
    both.settle("the fade over");

    both.both(|c| c.move_window(glass, Point::new(-20, -12)));
    both.settle("partly off the screen edge");

    both.both(|c| c.remove(glass));
    both.settle("removed");

    assert!(
        both.runner.widest() > 1,
        "a scene this size must have split at least one rectangle, or the test \
         proves nothing"
    );
}

#[test]
fn a_repaint_too_small_to_be_worth_a_hand_off_is_never_split() {
    // The other half of the grain policy: a pointer-motion-sized repaint stays
    // on the calling thread, so it pays no dispatch at all.
    let mut c = new_compositor(mode(320, 240), BLUE).expect("compositor");
    let runner = install_banded(8, &mut c);
    let id = c.add_window(Point::new(10, 10), opaque(64, 24, RED));
    c.composite();
    assert!(
        runner.widest() > 1,
        "the first frame is the whole screen and is worth splitting"
    );

    let before = runner.widest();
    c.set_opacity(id, 200);
    c.composite();
    assert_eq!(
        runner.widest(),
        before,
        "a 64x24 rectangle is fewer pixels than one band's worth, so it is \
         composed where it was asked for"
    );
}

#[test]
fn a_one_participant_runner_composes_exactly_what_no_runner_does() {
    // The single-CPU and headless case: a pool that got no worker reports width
    // one, and the compositor then takes the same path it takes with the
    // default serial runner.
    let mut c = new_compositor(mode(64, 48), BLUE).expect("compositor");
    let runner = install_banded(1, &mut c);
    c.add_window(Point::new(4, 4), opaque(20, 16, RED));
    c.composite();
    assert_eq!(
        runner.widest(),
        0,
        "a one-participant runner is never dispatched to"
    );
}

// ---- backdrop retention is rationed, front to back --------------------

/// A content surface of one flat translucent tone, which is what a terminal
/// painted at less than full opacity hands the compositor.
pub(crate) fn veiled(w: u32, h: u32, alpha: u8) -> Surface {
    opaque(w, h, Color::rgba(20, 24, 30, alpha))
}

/// A compositor over `mode` on a machine of `memory` bytes, its caches
/// answering to `pressure`: the shipping desktop policy.
fn machine_frost_budget(
    mode: DisplayMode,
    memory: usize,
    pressure: &'static (dyn PressureGauge + 'static),
) -> Compositor {
    let bytes = usize::try_from(mode.width_px * mode.height_px * 4).expect("a screenful");
    let mut compositor = Compositor::new(
        mode,
        Theme::dark(),
        chrome_cache(TEST_SEAT, TEST_FB_BYTES, pressure, &TEST_SINK),
        frost_cache(TEST_SEAT, bytes, memory, pressure, &TEST_SINK),
        pressure,
    )
    .expect("compositor");
    compositor.set_background(BLUE);
    compositor
}

/// A compositor on a machine that reports no memory, so its frost cache is
/// ceilinged at one screenful of the mode it scans out — the least the
/// shipping policy ever allows at normal pressure.
fn screenful_frost_budget(mode: DisplayMode) -> Compositor {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    machine_frost_budget(mode, 0, &NORMAL_PRESSURE)
}

/// The QEMU desktop's figures: a 1024×768 output on a 256 MiB machine.
const QEMU_MEMORY: usize = 256 << 20;

/// Settings opened, then the Switchboard opened over it: two frosted windows
/// each covering more than half the screen, front-most last.
fn settings_under_switchboard(c: &mut Compositor) -> [WindowId; 2] {
    let radius = Theme::dark().frosted().backdrop_blur();
    [
        (Point::new(20, 40), 780, 600),
        (Point::new(60, 120), 928, 560),
    ]
    .map(|(at, w, h)| {
        let id = c.add_window(at, veiled(w, h, 204));
        assert!(c.set_window_frame(id, WindowFrame::new(decorated())));
        assert!(c.set_backdrop_blur(id, radius));
        assert!(c.set_app_presented(id, true));
        id
    })
}

#[test]
fn a_window_under_another_keeps_its_frost_on_a_machine_that_can_spare_it() {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let mut c = machine_frost_budget(mode(1024, 768), QEMU_MEMORY, &NORMAL_PRESSURE);
    let [settings, switchboard] = settings_under_switchboard(&mut c);
    c.composite();
    for id in [settings, switchboard] {
        assert!(
            c.window(id).expect("window").is_retained(),
            "a machine that can spare it retains the frost beneath as well"
        );
    }

    let mut short = screenful_frost_budget(mode(1024, 768));
    let [settings, switchboard] = settings_under_switchboard(&mut short);
    short.composite();
    assert!(short.window(switchboard).expect("window").is_retained());
    let beneath = short.window(settings).expect("window");
    assert!(
        !beneath.is_retained(),
        "the premise: the pair outgrows one screenful"
    );
    assert!(
        beneath.is_frosted(),
        "a window refused retention is frosted all the same"
    );
}

/// Pressure may take the retained frost of Settings beneath the Switchboard,
/// never its blur: the picture never changes, and a change of mind marks
/// nothing.
#[test]
fn pressure_takes_the_retained_glass_beneath_and_never_its_blur() {
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    PRESSURE.report(PressureBand::Normal);
    let mut c = machine_frost_budget(mode(1024, 768), QEMU_MEMORY, &PRESSURE);
    let [settings, switchboard] = settings_under_switchboard(&mut c);
    c.composite();
    let unpressured = c.frame().to_vec();

    for band in [
        PressureBand::Mild,
        PressureBand::Moderate,
        PressureBand::Severe,
    ] {
        PRESSURE.report(band);
        assert!(
            c.composite().is_empty(),
            "{band:?}: a change of the ration's mind recomposed something"
        );
        let beneath = c.window(settings).expect("window");
        assert!(
            !beneath.is_retained(),
            "{band:?}: the stacked layer is what pressure takes"
        );
        assert!(
            beneath.is_frosted(),
            "{band:?}: and it is frosted all the same"
        );
        assert!(c.window(switchboard).expect("window").is_frosted());
        repaint_everything(&mut c);
        assert_eq!(
            c.frame(),
            &unpressured[..],
            "{band:?}: the picture changed with the band"
        );
    }
    PRESSURE.report(PressureBand::Normal);
    c.composite();
    assert!(
        c.window(settings).expect("window").is_retained(),
        "and it comes back"
    );
    assert_eq!(present_content(&mut c, switchboard, paint_dot), Some(true));
    c.composite();
    assert_composed_as_a_full_repaint(&mut c, "a present after the band eased");
}

/// Require what `c` last composed — its frame and its back buffer — to be what
/// a full repaint composes.
fn assert_composed_as_a_full_repaint(c: &mut Compositor, step: &str) {
    let (frame, back) = (c.frame().to_vec(), c.back_buffer().pixels().to_vec());
    repaint_everything(c);
    assert_eq!(c.frame(), &frame[..], "the frame differs after {step}");
    assert_eq!(
        c.back_buffer().pixels(),
        &back[..],
        "the back buffer differs after {step}"
    );
}

/// The Switchboard's frost kept and Settings' taken, then Settings back in the
/// ration with nothing yet retained for it.
fn settings_regranted_beneath_a_kept_switchboard(
    pressure: &'static ReportedPressure,
) -> (Compositor, [WindowId; 2]) {
    pressure.report(PressureBand::Normal);
    let mut c = machine_frost_budget(mode(1024, 768), QEMU_MEMORY, pressure);
    let [settings, switchboard] = settings_under_switchboard(&mut c);
    c.composite();
    pressure.report(PressureBand::Mild);
    c.composite();
    pressure.report(PressureBand::Normal);
    c.composite();
    assert!(c.window(settings).expect("window").is_retained());
    assert!(
        !c.frost_resident(settings),
        "the premise: nothing is retained yet for the glass beneath"
    );
    assert!(
        c.frost_resident(switchboard),
        "the premise: the Switchboard's frost survived"
    );
    (c, [settings, switchboard])
}

/// Glass hidden beneath a kept frost is neither looked up nor blurred: the
/// plan widened nothing for it, so a frost of its whole rectangle would write
/// past what the frame recomposes.
#[test]
fn glass_hidden_beneath_a_kept_frost_is_left_alone_when_its_own_is_gone() {
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    let (mut c, [settings, switchboard]) = settings_regranted_beneath_a_kept_switchboard(&PRESSURE);
    let misses = c.frost_cache_stats().misses();
    assert_eq!(present_content(&mut c, switchboard, paint_dot), Some(true));
    c.composite();
    assert_eq!(
        c.frame_stats().blur_px,
        0,
        "a present over glass hidden beneath a kept frost blurred it"
    );
    assert_eq!(
        c.frost_cache_stats().misses(),
        misses,
        "glass hidden beneath a kept frost was looked up"
    );
    assert!(!c.frost_resident(settings));
    assert_composed_as_a_full_repaint(&mut c, "a present over glass hidden beneath a kept frost");
}

/// A popup inside a frosted window closes, and what it gave back of the ration
/// regrants the glass beneath, which the popup's footprint reaches only under
/// the frost that stays.
#[test]
fn closing_a_popup_regrants_the_glass_beneath_without_frosting_it() {
    let mut c = screenful_frost_budget(mode(1024, 768));
    let beneath = c.add_window(Point::new(40, 40), veiled(700, 500, 204));
    let over = c.add_window(Point::new(200, 200), veiled(700, 500, 204));
    let popup = c.add_window(Point::new(300, 300), veiled(400, 300, 204));
    for id in [beneath, over, popup] {
        assert!(c.set_backdrop_blur(id, 12));
    }
    c.composite();
    assert!(
        !c.window(beneath).expect("window").is_retained(),
        "the premise: the popup's frost leaves none for the glass beneath"
    );
    assert!(c.remove(popup));
    let misses = c.frost_cache_stats().misses();
    c.composite();
    assert!(c.window(beneath).expect("window").is_retained());
    assert_eq!(c.frame_stats().blur_px, 0, "the glass beneath was blurred");
    assert_eq!(
        c.frost_cache_stats().misses(),
        misses,
        "the glass beneath was looked up though nothing of it showed"
    );
    assert_composed_as_a_full_repaint(&mut c, "the popup closed");
}

/// The band takes the frost the ration withdraws, never the one it keeps —
/// whether the next composite notices the band or the session trims at once.
#[test]
fn a_band_takes_the_frost_the_ration_withdraws_not_the_least_recently_looked_at() {
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    for trim in [false, true] {
        PRESSURE.report(PressureBand::Normal);
        let mut c = machine_frost_budget(mode(1024, 768), QEMU_MEMORY, &PRESSURE);
        let [settings, switchboard] = settings_under_switchboard(&mut c);
        c.composite();
        // A present where Settings shows clear of the Switchboard looks up its
        // frost alone, so the Switchboard's is the least recently looked at.
        assert_eq!(present_content(&mut c, settings, paint_dot), Some(true));
        c.composite();
        PRESSURE.report(PressureBand::Mild);
        if trim {
            assert!(c.trim_frost() > 0, "the band released nothing");
        }
        assert!(c.composite().is_empty());
        assert!(c.window(switchboard).expect("window").is_retained());
        assert!(
            c.frost_resident(switchboard),
            "trim {trim}: the band took the frost the ration kept"
        );
        assert!(!c.frost_resident(settings), "trim {trim}");
        assert_eq!(present_content(&mut c, switchboard, paint_dot), Some(true));
        c.composite();
        assert_eq!(
            c.frame_stats().blur_px,
            0,
            "trim {trim}: the kept frost was blurred again"
        );
    }
}

/// The Switchboard dragged over Settings while pressure holds only one of
/// their frosts. The window beneath recomputes what each frame uncovers of its
/// frost, so every frame is the frame a machine retaining both draws — and
/// recomposes no more of the screen than that one does.
#[test]
fn dragging_a_window_over_glass_pressure_could_not_retain_draws_the_same_frames() {
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    PRESSURE.report(PressureBand::Mild);
    let mut pressed = machine_frost_budget(mode(1024, 768), QEMU_MEMORY, &PRESSURE);
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let mut spared = machine_frost_budget(mode(1024, 768), QEMU_MEMORY, &NORMAL_PRESSURE);
    let [settings, switchboard] = settings_under_switchboard(&mut pressed);
    assert_eq!(
        settings_under_switchboard(&mut spared),
        [settings, switchboard]
    );
    pressed.composite();
    spared.composite();
    assert!(
        !pressed.window(settings).expect("window").is_retained(),
        "the premise: pressure took the frost beneath"
    );
    assert!(spared.window(settings).expect("window").is_retained());
    assert_eq!(pressed.frame(), spared.frame());

    for step in 0..10 {
        let at = Point::new(60 + step * 23, 120 - step * 7);
        assert!(pressed.move_window(switchboard, at));
        assert!(spared.move_window(switchboard, at));
        pressed.composite();
        spared.composite();
        assert_eq!(
            pressed.frame(),
            spared.frame(),
            "step {step}: the glass beneath came out differently"
        );
        assert_eq!(
            pressed.back_buffer().pixels(),
            spared.back_buffer().pixels(),
            "step {step}: the back buffers differ"
        );
        assert_eq!(
            pressed.frame_stats().damaged_px,
            spared.frame_stats().damaged_px,
            "step {step}: recomputing the frost beneath widened what was recomposed"
        );
    }

    // The pointer over the window beneath, clear of the one above: what each
    // sample costs it is the cursor's own few pixels, never its whole frost.
    for c in [&mut pressed, &mut spared] {
        let _ = c.set_cursor(solid_cursor(4, RED), Point::new(40, 60));
        c.composite();
    }
    for step in 1..6 {
        let at = Point::new(40 + step * 9, 60 + step * 5);
        assert!(pressed.move_cursor(at));
        assert!(spared.move_cursor(at));
        pressed.composite();
        spared.composite();
        assert_eq!(pressed.frame(), spared.frame(), "cursor step {step}");
        let blurred = pressed.frame_stats().blur_px;
        assert!(
            blurred > 0 && blurred <= 64,
            "a cursor sample over unretained glass blurred {blurred} px"
        );
    }
}

/// A cascade of translucent, backdrop-blurred terminals at the shipped default
/// — 80% opacity, a half-strength blur — every one of which contributes a
/// visible strip, so ordinary occlusion culls none of them. Front-most last.
///
/// Each its client's, so the cascade is weighed in the application tier of the
/// frost ration rather than among the desktop's own chrome.
fn frosted_cascade(c: &mut Compositor, windows: i32) -> alloc::vec::Vec<WindowId> {
    (0..windows)
        .map(|n| {
            let step = (n % 8) * 32;
            let at = Point::new(48 + step, 48 + step);
            let id = add_client_window(c, at, &veiled(560, 350, 204));
            assert!(c.set_window_frame(id, WindowFrame::new(decorated())));
            assert!(c.set_backdrop_blur(id, 12));
            id
        })
        .collect()
}

#[test]
fn a_cascade_of_frosted_terminals_repaints_for_what_it_changed() {
    // Sixteen stacked terminals want sixteen screenfuls of retained frost
    // against a budget of one. The ration retains what the budget reaches from
    // the front, so a cell repainted in the front window — whose retained frost
    // replaces everything beneath it — costs the cell, not a re-blur of the
    // stack.
    let mut c = screenful_frost_budget(mode(1024, 768));
    let stack = frosted_cascade(&mut c, 16);
    let top = *stack.last().expect("a front window");
    c.composite();
    assert!(
        stack
            .iter()
            .all(|&id| c.window(id).expect("window").is_frosted()),
        "every terminal is frosted, retained or not"
    );

    assert_eq!(present_content(&mut c, top, paint_dot), Some(true));
    c.composite();
    let repaint = c.frame_stats();
    assert_eq!(
        repaint.blur_px, 0,
        "a repainted cell re-blurred {} px of frost",
        repaint.blur_px
    );
    assert!(
        repaint.damaged_px < 4_000,
        "a repainted cell recomposed {} px, so the plan widened past it",
        repaint.damaged_px
    );
    assert!(
        c.frost_cache_bytes() <= 1024 * 768 * 4,
        "the retained frosts outgrew the screen: {} bytes",
        c.frost_cache_bytes()
    );

    // A cell repainted in a buried terminal changes every frost above it that
    // shows it, retained or not, and the frame must be the one a full repaint
    // draws.
    assert_eq!(present_content(&mut c, stack[3], paint_dot), Some(true));
    c.composite();
    let incremental = c.frame().to_vec();
    repaint_everything(&mut c);
    assert_eq!(
        c.frame(),
        &incremental[..],
        "a cell beneath the glass left the screen other than a full repaint draws it"
    );
}

#[test]
fn retention_is_spent_on_the_front_of_the_stack() {
    let mut c = screenful_frost_budget(mode(1024, 768));
    let stack = frosted_cascade(&mut c, 16);
    c.composite();
    let retained: alloc::vec::Vec<bool> = stack
        .iter()
        .map(|&id| c.window(id).expect("window").is_retained())
        .collect();
    let granted = retained.iter().filter(|&&on| on).count();
    assert!(
        (1..stack.len()).contains(&granted),
        "{granted} of {} retained: the ration granted none or did not bind",
        stack.len()
    );
    assert!(
        retained[stack.len() - granted..].iter().all(|&on| on),
        "the ration was not spent on the front of the stack: {retained:?}"
    );
    for (&id, retained) in stack.iter().zip(retained) {
        assert!(
            c.window(id).expect("window").is_frosted(),
            "every window is frosted, retained or not"
        );
        assert_eq!(
            c.frost_resident(id),
            retained,
            "a window's frost is resident iff it is retained"
        );
    }

    // Raising a buried window makes it the front one, so the ration follows it.
    let buried = *stack.first().expect("a back window");
    assert!(c.raise(buried));
    c.composite();
    assert!(
        c.window(buried).expect("window").is_retained(),
        "the window the user brought to the front is not retained"
    );
}

/// The frost budget of a 1024x768 output: one screenful of pixels.
const SCREENFUL_FROST_BYTES: usize = 1024 * 768 * 4;

#[test]
fn desktop_chrome_is_served_its_retention_before_application_windows() {
    // The defect: the icon bar is desktop chrome, permanently on screen, and
    // deliberately not pinned topmost — so it sits at the *back* of the stack.
    // Spending the ration front to back in one sweep let the applications take
    // the ceiling first, and the bar kept its blur only while their frosts
    // happened to leave a bar-sized slice over — which is why it came and went
    // with how many windows were open and how big they were. Chrome is weighed
    // in its own tier ahead of them, so the answer stops depending on that.
    //
    // Three full-width application windows sized so that all three fit the
    // ceiling but leave less than the bar behind them: that is the scene the
    // old order lost the bar's frost in.
    let bar_bytes = 1024 * 40 * 4;
    let app_bytes = 1024 * 250 * 4;
    assert!(3 * app_bytes <= SCREENFUL_FROST_BYTES);
    assert!(SCREENFUL_FROST_BYTES - 3 * app_bytes < bar_bytes);

    let mut c = screenful_frost_budget(mode(1024, 768));
    let bar = c.add_window(Point::new(0, 728), veiled(1024, 40, 204));
    assert!(c.set_backdrop_blur(bar, 12));
    let apps: alloc::vec::Vec<WindowId> = (0..3)
        .map(|n| {
            let id = c.add_window(Point::new(0, n * 80), veiled(1024, 250, 204));
            assert!(c.set_backdrop_blur(id, 12));
            assert!(c.set_app_presented(id, true));
            id
        })
        .collect();
    c.composite();

    assert!(
        c.window(bar).expect("window").is_retained(),
        "the icon bar lost its retained frost to the applications stacked over it"
    );
    assert!(c.frost_resident(bar), "the bar's backdrop was not retained");
    let refused = apps
        .iter()
        .filter(|&&id| !c.window(id).expect("window").is_retained())
        .count();
    assert_eq!(
        refused, 1,
        "the ceiling must still bind on the applications, or the tier order is untested"
    );

    // And it stays frosted however deep the pile in front of it grows: the
    // tier bounds what the applications may take, so the answer no longer
    // turns on how many of them there are.
    let deeper = frosted_cascade(&mut c, 16);
    for &id in &deeper {
        assert!(c.raise(id));
    }
    c.composite();
    assert!(
        c.window(bar).expect("window").is_retained(),
        "a deeper pile of applications rationed the bar's retention away again"
    );
    assert!(c.frost_resident(bar));
    assert!(
        deeper
            .iter()
            .any(|&id| !c.window(id).expect("window").is_retained()),
        "the ceiling reached every application window, so the tier order is untested"
    );
}

#[test]
fn a_lone_translucent_or_frosted_window_is_never_rationed() {
    // The ration must bite only where frosts pile onto the same pixels. One
    // window, and a screenful of windows that do not overlap, all keep theirs.
    let mut c = screenful_frost_budget(mode(1024, 768));
    let lone = c.add_window(Point::new(20, 20), veiled(560, 350, 204));
    assert!(c.set_backdrop_blur(lone, 12));
    c.composite();
    assert!(c.window(lone).expect("window").is_retained());

    let tiled: alloc::vec::Vec<WindowId> = (0..8)
        .map(|n| {
            let id = c.add_window(
                Point::new(20 + (n % 4) * 240, 420 + (n / 4) * 170),
                veiled(220, 150, 204),
            );
            assert!(c.set_backdrop_blur(id, 12));
            id
        })
        .collect();
    c.composite();
    for id in tiled {
        assert!(
            c.window(id).expect("window").is_retained(),
            "a window whose frost overlaps nobody else's was refused retention"
        );
    }
}

#[test]
fn a_blur_takes_the_budget_ahead_of_a_plain_translucency_above_it() {
    // A blur decides how a window *looks*; a radius-zero retention only saves
    // recomposing the stack beneath it. So an unblurred translucent window in
    // front must not take the budget the frosted window behind it would
    // retain, even though it is nearer the front.
    let mut c = screenful_frost_budget(mode(640, 480));
    let frosted = c.add_window(Point::new(8, 8), veiled(600, 440, 204));
    assert!(c.set_backdrop_blur(frosted, 12));
    let sheer = c.add_window(Point::new(16, 16), veiled(600, 440, 204));
    c.composite();
    assert!(
        c.window(frosted).expect("window").is_retained(),
        "the blurred window's retention went to one that has no blur"
    );
    let sheer = c.window(sheer).expect("window");
    assert!(
        !sheer.is_retained(),
        "the budget stretched to both, so the order it is spent in is untested"
    );
    assert!(
        !sheer.is_frosted(),
        "an unretained window with no blur composites straight through"
    );
}

/// Apply `act` to both compositors and require the same frame and back buffer
/// from each: a frost reads the back buffer, so a difference there surfaces in
/// a later frame.
fn compose_alike(
    a: &mut Compositor,
    b: &mut Compositor,
    step: &str,
    act: impl Fn(&mut Compositor),
) {
    act(a);
    act(b);
    a.composite();
    b.composite();
    assert_eq!(a.frame(), b.frame(), "the frames differ after {step}");
    assert_eq!(
        a.back_buffer().pixels(),
        b.back_buffer().pixels(),
        "the back buffers differ after {step}"
    );
}

#[test]
fn refusing_retention_never_changes_a_pixel() {
    // What the ration refuses is retention, never the look: a window refused
    // it composites byte for byte as it does with its frost retained, through
    // whatever happens around it.
    let scene = |c: &mut Compositor| {
        let back = c.add_window(Point::ORIGIN, opaque(1024, 768, GREEN));
        assert!(c.set_backdrop_blur(back, 0));
        let stack = frosted_cascade(c, 6);
        c.composite();
        stack
    };
    let mut rationed = screenful_frost_budget(mode(1024, 768));
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let mut spared = machine_frost_budget(mode(1024, 768), 1 << 40, &NORMAL_PRESSURE);
    let stack = scene(&mut rationed);
    assert_eq!(scene(&mut spared), stack);
    assert!(
        stack
            .iter()
            .any(|&id| !rationed.window(id).expect("window").is_retained()),
        "nothing was refused, so the comparison proves nothing"
    );
    assert!(
        stack
            .iter()
            .all(|&id| spared.window(id).expect("window").is_retained()),
        "the machine that could spare it refused something"
    );
    assert_eq!(rationed.frame(), spared.frame(), "the first frame differs");

    let (buried, front) = (stack[1], stack[5]);
    let (a, b) = (&mut rationed, &mut spared);
    compose_alike(a, b, "a present beneath the glass", |c| {
        assert_eq!(present_content(c, buried, paint_dot), Some(true));
    });
    compose_alike(a, b, "a present in the front window", |c| {
        assert_eq!(present_content(c, front, paint_dot), Some(true));
    });
    compose_alike(a, b, "the front window dragged", |c| {
        assert!(c.move_window(front, Point::new(300, 220)));
    });
    compose_alike(a, b, "a buried window dragged", |c| {
        assert!(c.move_window(buried, Point::new(20, 30)));
    });
    compose_alike(a, b, "a cursor over the glass", |c| {
        let _ = c.set_cursor(solid_cursor(6, RED), Point::new(120, 140));
    });
    compose_alike(a, b, "the cursor moved", |c| {
        assert!(c.move_cursor(Point::new(131, 147)));
    });
    compose_alike(a, b, "a buried window raised", |c| assert!(c.raise(buried)));
    compose_alike(a, b, "a window faded", |c| {
        assert!(c.set_opacity(stack[2], 128));
    });
    compose_alike(a, b, "a window hidden", |c| {
        assert!(c.set_visible(stack[3], false));
    });
    compose_alike(a, b, "a window shown", |c| {
        assert!(c.set_visible(stack[3], true));
    });
}

/// A gauge that reads normal for its first `normal` samples after
/// [`tighten_after`](Self::tighten_after) and severe from then on, so a test can
/// tighten the band in the middle of a composite pass.
struct TighteningGauge {
    samples: core::sync::atomic::AtomicUsize,
    normal: core::sync::atomic::AtomicUsize,
}

impl TighteningGauge {
    fn tighten_after(&self, normal: usize) {
        use core::sync::atomic::Ordering;
        self.samples.store(0, Ordering::Relaxed);
        self.normal.store(normal, Ordering::Relaxed);
    }
}

impl PressureGauge for TighteningGauge {
    fn sample(&self) -> PressureBand {
        use core::sync::atomic::Ordering;
        if self.samples.fetch_add(1, Ordering::Relaxed) < self.normal.load(Ordering::Relaxed) {
            PressureBand::Normal
        } else {
            PressureBand::Severe
        }
    }

    fn growth_allowance(&self) -> tairix_reclaim::GrowthAllowance {
        tairix_reclaim::GrowthAllowance::unbounded(self.sample())
    }
}

/// The band tightening part-way through a pass — the gauge belongs to the whole
/// process, so another thread may move it at any moment — must not evict a
/// frost an earlier lookup of the same pass promised it would copy: the copy
/// would then find nothing, and a whole-rectangle frost run over a rectangle
/// whose backdrop the frame composed only where the damage fell.
#[test]
fn a_band_tightening_mid_pass_evicts_no_frost_the_pass_was_promised() {
    let gauge: &'static TighteningGauge =
        alloc::boxed::Box::leak(alloc::boxed::Box::new(TighteningGauge {
            samples: core::sync::atomic::AtomicUsize::new(0),
            normal: core::sync::atomic::AtomicUsize::new(usize::MAX),
        }));
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let display = mode(1024, 768);
    let screen = usize::try_from(display.width_px * display.height_px * 4).expect("a screenful");
    let mut c = Compositor::new(
        display,
        Theme::dark(),
        chrome_cache(TEST_SEAT, TEST_FB_BYTES, &NORMAL_PRESSURE, &TEST_SINK),
        frost_cache(TEST_SEAT, screen, 64 << 20, gauge, &TEST_SINK),
        &NORMAL_PRESSURE,
    )
    .expect("compositor");
    c.set_background(BLUE);
    // Two overlapping frosts each larger than the severe band's reserve, so
    // tightening to it takes both.
    let lower = c.add_window(Point::new(20, 20), veiled(600, 450, 204));
    let upper = c.add_window(Point::new(100, 60), veiled(600, 450, 204));
    for id in [lower, upper] {
        assert!(c.set_backdrop_blur(id, 12));
    }
    let _ = c.set_cursor(solid_cursor(6, RED), Point::new(40, 40));
    c.composite();
    assert!(
        c.frost_resident(lower) && c.frost_resident(upper),
        "the premise: both retained"
    );

    // Severe from the first sample after the ration settles: the frame head
    // enforces once and the ration weighs both windows, and every lookup after
    // that is one a pass makes about frosts it has promised to copy.
    gauge.tighten_after(3);
    assert!(c.move_cursor(Point::new(660, 470)));
    c.composite();
    let (frame, back) = (c.frame().to_vec(), c.back_buffer().pixels().to_vec());
    repaint_everything(&mut c);
    assert_eq!(
        c.frame(),
        &frame[..],
        "a frost evicted mid-pass left the screen other than a full repaint draws it"
    );
    assert_eq!(
        c.back_buffer().pixels(),
        &back[..],
        "a frost evicted mid-pass left the back buffer other than a full repaint composes it"
    );
}

#[test]
fn losing_and_regaining_retention_changes_no_pixel() {
    // The ration turns on the scene as well as on the cache's live ceiling, so
    // it changes its mind with nothing on screen having moved. Neither answer
    // changes what the window draws.
    let mut c = screenful_frost_budget(mode(1024, 768));
    let stack = frosted_cascade(&mut c, 16);
    c.composite();
    let buried = *stack.first().expect("a back window");
    assert!(!c.window(buried).expect("window").is_retained());

    // Hiding everything above it leaves the ration reaching it again.
    for &id in &stack[1..] {
        assert!(c.set_visible(id, false));
    }
    c.composite();
    assert!(
        c.window(buried).expect("window").is_retained(),
        "the ration did not follow the windows going away"
    );
    let incremental = c.frame().to_vec();
    repaint_everything(&mut c);
    assert_eq!(
        c.frame(),
        &incremental[..],
        "gaining retention left the screen other than a full repaint draws it"
    );

    // And the other way: bringing them back refuses it again.
    for &id in &stack[1..] {
        assert!(c.set_visible(id, true));
    }
    c.composite();
    assert!(!c.window(buried).expect("window").is_retained());
    let incremental = c.frame().to_vec();
    repaint_everything(&mut c);
    assert_eq!(
        c.frame(),
        &incremental[..],
        "losing retention left the screen other than a full repaint draws it"
    );
}

/// A surface whose left half is opaque and whose right half is fully
/// transparent: the shape a companion with a transparent margin has.
fn half_opaque(w: u32, h: u32, color: Color) -> Surface {
    let mut surface = Surface::filled(w, h, Pixel::TRANSPARENT).expect("surface allocates");
    surface.fill_rect(0, 0, w / 2, h, color);
    surface
}

#[test]
fn a_shaped_window_catches_the_pointer_only_where_it_drew() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let under = c.add_window(Point::new(0, 0), opaque(80, 80, RED));
    let shaped = c.add_window(Point::new(10, 10), half_opaque(40, 40, GREEN));
    assert!(c.set_pointer_catch(shaped, PointerCatch::Shape));

    // Over the drawn half the shaped window is the target; over its
    // transparent margin the press reaches the window beneath, which is
    // what lets a companion be clickable without swallowing the desktop.
    let on_shape = Point::new(15, 20);
    let on_margin = Point::new(45, 20);
    assert_eq!(c.window_at(on_shape), Some(shaped));
    assert_eq!(c.window_at(on_margin), Some(under));
    assert_eq!(
        c.pointer_target(on_shape),
        Some(PointerTarget::Window(shaped))
    );
    assert_eq!(
        c.pointer_target(on_margin),
        Some(PointerTarget::Window(under))
    );

    // Outside its bounds entirely it is not a candidate at all.
    assert_eq!(c.window_at(Point::new(70, 70)), Some(under));
}

#[test]
fn a_shaped_window_whose_content_is_released_catches_nothing() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let under = c.add_window(Point::new(0, 0), opaque(80, 80, RED));
    let shaped = c.add_window(Point::new(10, 10), half_opaque(40, 40, GREEN));
    assert!(c.set_pointer_catch(shaped, PointerCatch::Shape));
    let on_shape = Point::new(15, 20);
    assert_eq!(c.window_at(on_shape), Some(shaped));

    // A released window draws nothing, so there is no silhouette to be
    // inside: it fails closed rather than swallowing clicks invisibly.
    c.teardown_content();
    assert_eq!(c.window_at(on_shape), Some(under));
}

#[test]
fn stack_against_behind_puts_a_window_under_one_anchor_and_over_the_rest() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let app = c.add_window(Point::new(0, 0), opaque(80, 80, RED));
    let bar = c.add_window(Point::new(0, 0), opaque(80, 10, GREEN));
    let layer = c.add_window(Point::new(0, 0), opaque(40, 40, WHITE));

    // Freshly added, `layer` is already at the front; putting it behind the
    // bar must leave it above the application window.
    assert!(c.stack_against(layer, bar, StackPlace::Behind));
    assert_eq!(c.window_at(Point::new(5, 5)), Some(bar));
    assert_eq!(c.window_at(Point::new(5, 20)), Some(layer));
    assert_eq!(c.window_at(Point::new(60, 60)), Some(app));

    // And lowering it takes it under the application too, which is the
    // other depth a layer surface has.
    assert!(c.lower(layer));
    assert_eq!(c.window_at(Point::new(5, 20)), Some(app));
}

#[test]
fn stack_against_refuses_an_unknown_or_own_family_anchor() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let one = c.add_window(Point::new(0, 0), opaque(20, 20, RED));
    let two = c.add_window(Point::new(0, 0), opaque(20, 20, GREEN));
    for place in [StackPlace::Behind, StackPlace::InFront] {
        assert!(!c.stack_against(one, WindowId(9_999), place));
        assert!(!c.stack_against(WindowId(9_999), two, place));
        assert!(
            !c.stack_against(one, one, place),
            "a family cannot be stacked against its own member"
        );
        assert!(c.lifted_over(one, WindowId(9_999), place).is_none());
        assert!(c.lifted_over(WindowId(9_999), two, place).is_none());
        assert!(c.lifted_over(one, one, place).is_none());
    }
}

/// The stack's windows, back to front.
fn order(c: &Compositor) -> alloc::vec::Vec<WindowId> {
    c.stacking().map(|(id, _)| id).collect()
}

#[test]
fn stack_against_in_front_puts_a_family_directly_over_another_s_front_and_refuses_its_own() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let low = c.add_window(Point::new(0, 0), opaque(80, 80, RED));
    let anchor = c.add_window(Point::new(0, 0), opaque(80, 80, GREEN));
    let high = c.add_window(Point::new(0, 0), opaque(80, 80, WHITE));
    assert!(c.stack_against(low, anchor, StackPlace::InFront));
    assert_eq!(
        order(&c),
        [anchor, low, high],
        "directly over the anchor, still under what was over it"
    );
    assert!(c.stack_against(high, anchor, StackPlace::InFront));
    assert_eq!(order(&c), [anchor, high, low]);
    assert!(
        !c.stack_against(low, low, StackPlace::InFront),
        "nor against its own family"
    );
    assert!(!c.stack_against(low, WindowId(9_999), StackPlace::InFront));
}

#[test]
fn in_front_of_an_anchor_is_over_its_transients_too() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let moving = c.add_window(Point::new(0, 0), opaque(80, 80, RED));
    let anchor = c.add_window(Point::new(0, 0), opaque(80, 80, GREEN));
    let menu = c
        .add_transient_window(anchor, Point::new(0, 0), opaque(10, 10, BLUE))
        .expect("a transient of a known window");
    let lifted: alloc::vec::Vec<_> = c
        .lifted_over(moving, anchor, StackPlace::InFront)
        .expect("a restack it would make")
        .collect();
    assert_eq!(lifted, [anchor, menu]);
    assert!(c.stack_against(moving, anchor, StackPlace::InFront));
    assert_eq!(order(&c), [anchor, menu, moving]);
}

#[test]
fn lifted_over_names_the_visible_windows_a_restack_brings_the_family_in_front_of() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let bottom = c.add_window(Point::new(0, 0), opaque(80, 80, RED));
    let moving = c.add_window(Point::new(0, 0), opaque(80, 80, RED));
    let menu = c
        .add_transient_window(moving, Point::new(0, 0), opaque(10, 10, BLUE))
        .expect("a transient of a known window");
    let hidden = c.add_window(Point::new(0, 0), opaque(80, 80, GREEN));
    assert!(c.set_visible(hidden, false));
    let between = c.add_window(Point::new(0, 0), opaque(80, 80, GREEN));
    let anchor = c.add_window(Point::new(0, 0), opaque(80, 80, WHITE));
    let top = c.add_window(Point::new(0, 0), opaque(80, 80, WHITE));
    let lifted = |c: &Compositor, anchor, place| -> alloc::vec::Vec<WindowId> {
        c.lifted_over(moving, anchor, place)
            .expect("a restack it would make")
            .collect()
    };
    assert_eq!(
        lifted(&c, anchor, StackPlace::Behind),
        [between],
        "behind the anchor lifts it over what lies between, never a hidden window"
    );
    assert_eq!(lifted(&c, anchor, StackPlace::InFront), [between, anchor]);
    assert_eq!(lifted(&c, top, StackPlace::InFront), [between, anchor, top]);
    assert!(
        lifted(&c, bottom, StackPlace::Behind).is_empty(),
        "a lowering lifts it over nothing"
    );
    assert!(
        c.lifted_over(moving, menu, StackPlace::Behind).is_none(),
        "its own member is no anchor"
    );
}

#[test]
fn a_restack_stamps_the_family_it_moved_and_moves_the_stack_generation_on() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let one = c.add_window(Point::new(0, 0), opaque(20, 20, RED));
    let two = c.add_window(Point::new(0, 0), opaque(20, 20, GREEN));
    let stamp = |c: &Compositor, id| {
        c.stacking()
            .find(|&(window, _)| window == id)
            .map(|(_, stamp)| stamp)
    };
    let opened = c.stack_generation();
    assert_eq!(stamp(&c, two), Some(opened), "its opening placed it");
    let one_opened = stamp(&c, one);

    assert!(c.stack_against(two, one, StackPlace::Behind));
    let restacked = c.stack_generation();
    assert_ne!(restacked, opened);
    assert_eq!(stamp(&c, two), Some(restacked), "the family it moved");
    assert_eq!(stamp(&c, one), one_opened, "not the window it moved past");

    assert!(c.stack_against(two, one, StackPlace::Behind));
    assert_eq!(
        c.stack_generation(),
        restacked,
        "a restack that moves nothing"
    );

    let menu = c
        .add_transient_window(one, Point::new(0, 0), opaque(5, 5, BLUE))
        .expect("a transient of a known window");
    let with_menu = c.stack_generation();
    assert_ne!(with_menu, restacked, "a window joining");
    assert!(c.remove(menu));
    assert_ne!(c.stack_generation(), with_menu, "and one leaving");
}

#[test]
fn a_window_shown_or_hidden_moves_the_shown_generation_on() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let window = c.add_window(Point::new(0, 0), opaque(20, 20, RED));
    let menu = c
        .add_transient_window(window, Point::new(0, 0), opaque(5, 5, BLUE))
        .expect("a transient of a known window");
    for (id, visible, moves) in [
        (window, true, false),
        (window, false, true),
        (menu, false, false),
        (window, true, true),
        (menu, false, true),
    ] {
        let before = c.shown_generation();
        assert!(c.set_visible(id, visible));
        assert_eq!(c.shown_generation() != before, moves, "{id:?} {visible}");
    }
    assert!(!c.set_visible(WindowId(u64::MAX), true));
}

#[test]
fn stack_against_keeps_a_raised_menu_over_the_layer_surface() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let app = c.add_window(Point::new(0, 0), opaque(80, 80, RED));
    let bar = c.add_window(Point::new(0, 0), opaque(80, 10, GREEN));
    let layer = c.add_window(Point::new(0, 0), opaque(40, 40, WHITE));
    assert!(c.stack_against(layer, bar, StackPlace::Behind));

    // A menu the application opens raises over everything, companion
    // included: a pet must never cover the surfaces the user acts through.
    let menu = c
        .add_transient_window(app, Point::new(10, 20), opaque(30, 30, BLUE))
        .expect("a transient of a known window");
    assert_eq!(c.window_at(Point::new(15, 25)), Some(menu));
}

#[test]
fn terrain_reports_visible_windows_back_to_front_without_the_asking_surface() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let back = c.add_window(Point::new(0, 0), opaque(30, 20, RED));
    let front = c.add_window(Point::new(40, 10), opaque(20, 30, GREEN));
    let layer = c.add_window(Point::new(5, 5), opaque(10, 10, WHITE));

    let plates: alloc::vec::Vec<Rect> = c.terrain(layer).collect();
    assert_eq!(
        plates,
        [
            c.window(back).expect("tracked").bounds(),
            c.window(front).expect("tracked").bounds()
        ],
        "back-to-front, and never the asking surface itself"
    );

    // A hidden window is not terrain: nothing is drawn there to walk on.
    assert!(c.set_visible(front, false));
    let plates: alloc::vec::Vec<Rect> = c.terrain(layer).collect();
    assert_eq!(plates, [c.window(back).expect("tracked").bounds()]);
}

#[test]
fn a_window_that_refuses_focus_is_pressable_but_never_holds_the_keyboard() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let app = c.add_window(Point::new(0, 0), opaque(80, 80, RED));
    let bar = c.add_window(Point::new(0, 0), opaque(80, 10, GREEN));
    let layer = c.add_window(Point::new(20, 20), opaque(30, 30, WHITE));
    assert!(c.stack_against(layer, bar, StackPlace::Behind));
    assert!(c.set_focusable(layer, false));

    let mut router = InputRouter::new();
    router.focus(app, &c);
    router.handle(moved(30, 30), &mut c, T0);
    let response = router.handle(press_primary(), &mut c, T0);

    // The press reaches the surface's owner, so a companion can be petted.
    assert!(matches!(
        response,
        InputResponse::Activated { window, .. } if window == layer
    ));
    // ...but it takes neither the keyboard nor a new stacking position: a
    // lookalike that cannot be typed into captures nothing, and a surface
    // pinned to a layer must not climb out of it.
    assert_eq!(router.focused(), Some(app));
    assert_eq!(
        c.window_at(Point::new(5, 5)),
        Some(bar),
        "the press must not have raised the layer surface over the bar"
    );
}

#[test]
fn focus_cannot_be_handed_to_a_window_that_refuses_it() {
    let mut c = new_compositor(mode(80, 80), BLUE).expect("compositor");
    let app = c.add_window(Point::new(0, 0), opaque(40, 40, RED));
    let layer = c.add_window(Point::new(40, 40), opaque(20, 20, WHITE));
    assert!(c.set_focusable(layer, false));

    let mut router = InputRouter::new();
    assert!(router.focus(app, &c));
    assert!(
        !router.focus(layer, &c),
        "there must be no second route into the focus rotation"
    );
    assert_eq!(router.focused(), Some(app));
}

// ---- drop shadows ----------------------------------------------------

const GREY: Color = Color::rgb(0x80, 0x80, 0x80);

/// A compositor over a flat mid-grey, where a shadow's darkening shows at
/// every pixel it reaches.
fn shadow_compositor() -> Compositor {
    new_compositor(mode(200, 160), GREY).expect("compositor")
}

/// An undecorated window over `rect` in `corners`, asked to cast a shadow.
fn caster(c: &mut Compositor, rect: Rect, corners: Corners) -> WindowId {
    let id = c.add_window(rect.origin, opaque(rect.width, rect.height, RED));
    assert!(c.set_corners(id, corners));
    assert!(c.set_casts_shadow(id, true));
    id
}

/// The composed pixel at `(x, y)`.
fn composed(c: &Compositor, x: i32, y: i32) -> Pixel {
    c.back_buffer()
        .get(x.cast_unsigned(), y.cast_unsigned())
        .expect("on screen")
}

#[test]
fn a_shadow_falls_beside_and_below_a_surface_and_never_above_it() {
    let mut c = shadow_compositor();
    let bounds = Rect::new(60, 40, 60, 40);
    caster(&mut c, bounds, Corners::Square);
    c.composite();
    let reach = c
        .scale()
        .scale_length(c.theme().metrics().drop_shadow_reach);
    assert!(reach > 0, "the built-in theme casts shadows");
    let footprint = crate::shadow_footprint(bounds, c.scale(), c.theme());
    let r = i32::try_from(reach).expect("a modest reach");
    assert_eq!(
        footprint,
        Rect::new(
            bounds.left() - r,
            bounds.top(),
            bounds.width + 2 * reach,
            bounds.height + 2 * reach
        ),
        "nothing above, the reach beside each side, twice it below"
    );
    let grey = GREY.premultiply();
    for y in 0..160 {
        for x in 0..200 {
            let at = Point::new(x, y);
            if !footprint.contains(at) {
                assert_eq!(composed(&c, x, y), grey, "({x}, {y}) is past the shadow");
            }
        }
    }
    let darkened = |x, y| composed(&c, x, y).r < GREY.r;
    let mid = bounds.top() + 20;
    assert!(darkened(bounds.left() - 1, mid), "beside the leading edge");
    assert!(darkened(bounds.right(), mid), "beside the trailing edge");
    assert!(darkened(90, bounds.bottom()), "just below");
    assert!(darkened(90, bounds.bottom() + r), "a reach below");
    assert!(
        composed(&c, bounds.left() - 1, mid).r < composed(&c, bounds.left() - r + 1, mid).r,
        "the shadow fades away from the edge"
    );
}

#[test]
fn a_translucent_surface_never_shows_its_own_shadow_through_itself() {
    let bounds = Rect::new(60, 40, 60, 40);
    let scene = |casts: bool| {
        let mut c = shadow_compositor();
        let id = c.add_window(bounds.origin, opaque(60, 40, WHITE));
        assert!(c.set_opacity(id, 96));
        assert!(c.set_corners(id, Corners::painted(8)));
        assert!(c.set_casts_shadow(id, casts));
        c.composite();
        c
    };
    let (casting, plain) = (scene(true), scene(false));
    for ly in 0..40u32 {
        for lx in 0..60u32 {
            let silhouette = RoundRect {
                width: 60,
                height: 40,
                radius: 8,
            };
            if silhouette.coverage(lx, ly) < u8::MAX {
                continue;
            }
            let (x, y) = (60 + lx.cast_signed(), 40 + ly.cast_signed());
            assert_eq!(
                composed(&casting, x, y),
                composed(&plain, x, y),
                "({x}, {y}) shows the shadow through the surface casting it"
            );
        }
    }
    assert_ne!(
        composed(&casting, 90, bounds.bottom() + 2),
        composed(&plain, 90, bounds.bottom() + 2),
        "it still casts below itself"
    );
}

#[test]
fn only_a_restored_floating_surface_casts_a_shadow() {
    let grey = GREY.premultiply();
    let bounds = Rect::new(60, 40, 60, 40);
    let below = (90, bounds.bottom() + 2);

    let mut plain = shadow_compositor();
    let id = plain.add_window(bounds.origin, opaque(60, 40, RED));
    plain.composite();
    assert!(!plain.window(id).expect("placed").casts_shadow());
    assert_eq!(
        composed(&plain, below.0, below.1),
        grey,
        "an unasked surface"
    );

    let mut none = shadow_compositor();
    assert!(none.set_theme(shadowless(&Theme::dark())));
    none.set_background(GREY);
    caster(&mut none, bounds, Corners::Square);
    none.composite();
    assert_eq!(
        composed(&none, below.0, below.1),
        grey,
        "a theme casting none"
    );

    let (mut c, id) = decorated_compositor();
    c.set_background(GREY);
    assert!(
        c.window(id).expect("placed").casts_shadow(),
        "a restored frame casts"
    );
    let work_area = Rect::new(0, 0, 320, 200);
    c.toggle_window_size(id, work_area).expect("maximize");
    assert!(!c.window(id).expect("placed").casts_shadow());
    c.composite();
    for x in [10, 160, 310] {
        assert_eq!(
            composed(&c, x, 201),
            grey,
            "a maximized window at ({x}, 201)"
        );
    }
    c.set_window_size_state(id, WindowSizeState::Fullscreen, work_area)
        .expect("fullscreen");
    assert!(!c.window(id).expect("placed").casts_shadow(), "fullscreen");
}

#[test]
fn a_rounded_surface_darkens_less_under_its_corners_than_a_square_one() {
    // A rectangle standing in for a rounded silhouette is too dark under the
    // corners, where there is less of the surface above to cast: the notch
    // terms take exactly that away, and nothing further along.
    let bounds = Rect::new(60, 40, 60, 40);
    let scene = |corners| {
        let mut c = shadow_compositor();
        caster(&mut c, bounds, corners);
        c.composite();
        c
    };
    let (round, square) = (scene(Corners::painted(10)), scene(Corners::Square));
    let under_corner = (bounds.left() + 1, bounds.bottom() + 1);
    assert!(
        composed(&round, under_corner.0, under_corner.1).r
            > composed(&square, under_corner.0, under_corner.1).r,
        "the rounded corner casts less beneath itself"
    );
    for y in bounds.bottom()..bounds.bottom() + 12 {
        assert_eq!(
            composed(&round, 90, y),
            composed(&square, 90, y),
            "away from the corners the two shadows are one"
        );
    }
}

/// A change a test makes to a casting window, reporting what the compositor
/// answered.
type CasterChange = fn(&mut Compositor, WindowId) -> bool;

#[test]
fn a_change_to_a_caster_damages_its_whole_footprint() {
    let mut c = shadow_compositor();
    let id = caster(&mut c, Rect::new(60, 40, 60, 40), Corners::Square);
    c.composite();
    let old_shadow = Point::new(90, 88);
    assert!(c.move_window(id, Point::new(20, 20)));
    assert!(c.damage_covers(old_shadow), "the shadow it left behind");
    let new_shadow = Point::new(50, 68);
    assert!(c.damage_covers(new_shadow), "the shadow it now casts");
    c.composite();

    let steps: [(&str, CasterChange); 5] = [
        ("hidden", |c, id| c.set_visible(id, false)),
        ("shown", |c, id| c.set_visible(id, true)),
        ("no longer casting", |c, id| c.set_casts_shadow(id, false)),
        ("casting again", |c, id| c.set_casts_shadow(id, true)),
        ("removed", |c, id| c.remove(id)),
    ];
    for (step, change) in steps {
        assert!(change(&mut c, id), "{step}");
        assert!(
            c.damage_covers(new_shadow),
            "{step}: the shadow was not repainted"
        );
        c.composite();
    }

    let (mut framed, window) = decorated_compositor();
    framed.composite();
    let bounds = framed.window(window).expect("placed").bounds();
    let below = Point::new(bounds.left() + 40, bounds.bottom() + 4);
    framed
        .toggle_window_size(window, Rect::new(0, 0, 320, 100))
        .expect("maximize");
    assert!(
        framed.damage_covers(below),
        "a maximize takes its shadow away"
    );
}

#[test]
fn restacking_windows_that_meet_only_by_shadow_repaints_where_they_meet() {
    let mut c = shadow_compositor();
    let high = caster(&mut c, Rect::new(20, 20, 60, 40), Corners::Square);
    // Below the caster's rectangle, inside the shadow it casts.
    let low = c.add_window(Point::new(30, 64), opaque(60, 30, GREEN));
    c.composite();
    assert_eq!(
        composed(&c, 50, 66),
        GREEN.premultiply(),
        "on top, it covers the shadow"
    );
    assert!(c.window(low).is_some());

    assert!(c.raise(high));
    assert!(
        c.damage_covers(Point::new(50, 66)),
        "the rectangles never meet, but the shadow and the window do"
    );
    c.composite();
    assert!(
        composed(&c, 50, 66).g < GREEN.g,
        "the raised caster's shadow now falls on the window it was under"
    );
}

#[test]
fn a_shadow_changing_beneath_a_frosted_window_stales_its_frost_there() {
    let mut c = shadow_compositor();
    let low = caster(&mut c, Rect::new(20, 20, 60, 30), Corners::Square);
    // Clear of the caster's rectangle, inside the shadow it casts below it.
    let glass = c.add_window(Point::new(20, 56), opaque(80, 40, WHITE));
    assert!(c.set_opacity(glass, 128));
    assert!(c.set_backdrop_blur(glass, 3));
    c.composite();
    assert!(c.frost_resident(glass), "the frost is retained");
    assert!(c.frost_holds(glass, Rect::new(20, 56, 80, 40)));

    assert!(c.move_window(low, Point::new(30, 20)));
    assert!(c.frost_resident(glass));
    assert!(
        !c.frost_holds(glass, Rect::new(20, 56, 80, 1)),
        "the shadow the frost blurred moved beneath it"
    );
    c.composite();
    assert!(c.frost_holds(glass, Rect::new(20, 56, 80, 40)));
}

#[test]
fn damage_a_frosted_caster_reaches_only_by_its_shadow_blurs_nothing() {
    let mut c = shadow_compositor();
    let under = add_client_window(&mut c, Point::new(20, 62), &opaque(80, 20, GREEN));
    let glass = c.add_window(Point::new(20, 20), opaque(80, 40, WHITE));
    assert!(c.set_opacity(glass, 128));
    assert!(c.set_backdrop_blur(glass, 3));
    assert!(c.set_casts_shadow(glass, true));
    // Every frost a frame needs is blurred afresh, so reaching the glass at all
    // would blur its whole rectangle, past the damage.
    c.set_frost_reuse(false);
    c.composite();

    // Repaint the window beneath, where the glass reaches only by its shadow.
    assert!(present_content(&mut c, under, paint_dot).expect("presented"));
    c.composite();
    assert_eq!(
        c.frame_stats().blur_px,
        0,
        "the glass's frost was not in the damage, so nothing was blurred"
    );
}

#[test]
fn a_painted_plate_keeps_its_one_edge_and_a_cut_one_is_weakened_again() {
    let radius = 8;
    let mut plate = Surface::new(40, 30).expect("surface");
    plate.set_round_rect(0, 0, 40, 30, radius, RED);
    let scene = |corners| {
        let mut c = shadow_compositor();
        let id = c.add_window(Point::new(10, 10), plate.clone());
        assert!(c.set_corners(id, corners));
        c.composite();
        c
    };
    let (painted, cut) = (
        scene(Corners::painted(radius)),
        scene(Corners::from_radius(radius)),
    );
    let grey = GREY.premultiply();
    let mut arc = 0;
    for ly in 0..radius {
        for lx in 0..radius {
            let coverage = tairix_raster::round_rect_coverage(lx, ly, 40, 30, radius);
            if coverage == 0 || coverage == u8::MAX {
                continue;
            }
            arc += 1;
            let (x, y) = (10 + lx, 10 + ly);
            let own = plate.get(lx, ly).expect("in bounds");
            let bias = tairix_raster::DitherRow::at(y).bias(x);
            assert_eq!(
                composed(&painted, x.cast_signed(), y.cast_signed()),
                own.over_biased(grey, bias),
                "a painted plate is laid as it painted itself"
            );
            assert_eq!(
                composed(&cut, x.cast_signed(), y.cast_signed()),
                own.scale_alpha_biased(coverage, bias)
                    .over_biased(grey, bias),
                "a cut plate has its arc weakened a second time"
            );
        }
    }
    assert!(arc > 0, "the corner has an arc to compare");
}

/// A present that changed two far-apart places marks those two, not the box
/// between them, so the composite that follows recomposes what moved.
#[test]
fn a_present_marks_each_changed_rectangle_rather_than_their_box() {
    let (mut c, id) = decorated_compositor();
    let (w, h) = c.window(id).expect("window").client_size();
    let _ = present_sized(&mut c, id, (w, h), |_surface, changed| {
        changed.add(Rect::new(0, 0, w, h));
    });
    c.composite();
    assert!(!c.has_damage(), "the first frame drained the damage");

    let client = c.window_client_rect(id).expect("client");
    let _ = present_sized(&mut c, id, (w, h), |_surface, changed| {
        changed.add(Rect::new(0, 0, 1, 1));
        changed.add(Rect::new(10, 10, 1, 1));
    });
    let at = |dx: i32, dy: i32| Point::new(client.left() + dx, client.top() + dy);
    assert!(c.damage_covers(at(0, 0)));
    assert!(c.damage_covers(at(10, 10)));
    assert!(!c.damage_covers(at(5, 5)), "the space between is untouched");
}

// ---- the family in front stands lifted, and every other window rests ------

/// Two decorated windows side by side over a grey ground, each casting its
/// shadow onto it.
fn two_framed() -> (Compositor, WindowId, WindowId) {
    let mut c = new_compositor(mode(320, 200), GREY).expect("compositor");
    let left = c.add_window(Point::new(20, 30), opaque(100, 80, RED));
    let right = c.add_window(Point::new(180, 30), opaque(100, 80, RED));
    for id in [left, right] {
        assert!(c.set_window_frame(id, WindowFrame::new(decorated())));
    }
    c.composite();
    (c, left, right)
}

/// How dark the shadow `id` casts is just below the middle of its foot.
fn shadow_under(c: &Compositor, id: WindowId) -> u8 {
    let bounds = c.window(id).expect("placed").bounds();
    let x = i32::midpoint(bounds.left(), bounds.right());
    u8::MAX - composed(c, x, bounds.bottom() + 1).r
}

/// One step at `now_ns` and the composite that shows it.
fn stepped(c: &mut Compositor, now_ns: u64) {
    c.step_elevations(now_ns);
    c.composite();
}

/// Long past any ease the built-in themes run.
pub(crate) const SETTLED_NS: u64 = NANOS_PER_SEC_U64;

#[test]
fn the_family_in_front_stands_lifted_and_every_other_window_rests() {
    let (mut c, left, right) = two_framed();
    assert_eq!(
        shadow_under(&c, left),
        shadow_under(&c, right),
        "unsorted, every window stands lifted"
    );
    let lifted = shadow_under(&c, left);

    c.follow_focus(Some(left));
    stepped(&mut c, 0);
    stepped(&mut c, SETTLED_NS);
    assert_eq!(shadow_under(&c, left), lifted);
    let resting = shadow_under(&c, right);
    assert!(resting < lifted, "{resting} is not lighter than {lifted}");
    assert!(resting > 0, "a resting window still casts a shadow");

    c.follow_focus(Some(right));
    stepped(&mut c, SETTLED_NS);
    stepped(&mut c, 2 * SETTLED_NS);
    assert_eq!(shadow_under(&c, right), lifted);
    assert_eq!(shadow_under(&c, left), resting);

    c.follow_focus(None);
    stepped(&mut c, 2 * SETTLED_NS);
    stepped(&mut c, 3 * SETTLED_NS);
    assert_eq!(
        (shadow_under(&c, left), shadow_under(&c, right)),
        (resting, resting),
        "with the desktop in front every window rests"
    );
}

#[test]
fn an_easing_shadow_wakes_on_the_output_s_own_frames() {
    let (mut c, left, _) = two_framed();
    assert_eq!(
        c.refresh_rate(),
        RefreshRate::ASSUMED,
        "until one is stated"
    );
    let fast = RefreshRate::from_mhz(144_000);
    assert!(c.set_refresh_rate(fast));
    assert!(!c.set_refresh_rate(fast), "the same rate changes nothing");
    c.follow_focus(Some(left));
    c.composite();
    c.step_elevations(0);
    let wait = c.next_elevation_frame_in(0).expect("easing");
    assert_eq!(wait, fast.map(RefreshRate::frame_ns).expect("a rate"));
    assert!(c.set_refresh_rate(None), "none stated is the assumed rate");
    assert_eq!(c.refresh_rate(), RefreshRate::ASSUMED);
}

#[test]
fn a_change_of_level_eases_and_repaints_only_the_shadow() {
    let (mut c, left, right) = two_framed();
    let resting = c.window(right).expect("placed").bounds();
    let below = Point::new(
        i32::midpoint(resting.left(), resting.right()),
        resting.bottom() + 1,
    );
    c.follow_focus(Some(left));
    assert!(
        !c.damage_covers(below),
        "aiming a shadow marks none of it; only its title bar dims"
    );
    assert_eq!(c.next_elevation_frame_in(0), Some(0), "a step is owed now");
    c.composite();

    c.step_elevations(0);
    let half = u64::from(
        c.theme()
            .motion()
            .duration(tairix_theme::MotionInteraction::WindowActivate),
    ) * 500_000;
    assert!(half > 0, "the built-in theme eases a change of focus");
    let wait = c.next_elevation_frame_in(0).expect("easing");
    assert!(wait > 0 && wait <= c.refresh_rate().frame_ns());
    c.composite();

    c.step_elevations(half);
    assert!(c.has_damage(), "the resting shadow moved");
    let bounds = c.window(right).expect("placed").bounds();
    let client = c.window_client_rect(right).expect("framed");
    assert!(c.damage_covers(Point::new(
        i32::midpoint(bounds.left(), bounds.right()),
        bounds.bottom() + 1
    )));
    assert!(
        !c.damage_covers(centre(client)),
        "the window's own pixels did not change"
    );
    let other = c.window(left).expect("placed").bounds();
    assert!(
        !c.damage_covers(Point::new(other.left() - 1, other.top() + 20)),
        "the window that stays lifted is not repainted"
    );
    c.composite();
    let midway = shadow_under(&c, right);

    stepped(&mut c, SETTLED_NS);
    assert_eq!(
        c.next_elevation_frame_in(SETTLED_NS),
        None,
        "and it settles"
    );
    assert!(
        shadow_under(&c, right) < midway,
        "midway is between the two"
    );
}

#[test]
fn shadows_stand_still_only_before_a_change_of_focus_and_once_it_has_settled() {
    let (mut c, left, _) = two_framed();
    let still = |c: &Compositor, now| c.next_elevation_frame_in(now).is_none();
    assert!(still(&c, 0), "unsorted, every window stands lifted");
    c.follow_focus(Some(left));
    assert!(!still(&c, 0), "aimed, not yet stepped");
    stepped(&mut c, 0);
    assert!(!still(&c, 0), "easing");
    assert!(!still(&c, SETTLED_NS), "until its last step is drawn");
    stepped(&mut c, SETTLED_NS);
    assert!(still(&c, SETTLED_NS), "settled");
}

#[test]
fn reduced_motion_rests_a_window_on_the_first_step() {
    let (mut c, left, right) = two_framed();
    c.set_theme(with_reduced_motion(&Theme::dark()));
    c.composite();
    let lifted = shadow_under(&c, right);
    c.follow_focus(Some(left));
    stepped(&mut c, 0);
    assert!(shadow_under(&c, right) < lifted);
    assert_eq!(c.next_elevation_frame_in(0), None, "no frame and no timer");
}

#[test]
fn a_window_keeps_its_height_while_its_own_popup_holds_the_focus() {
    let (mut c, left, right) = two_framed();
    let lifted = shadow_under(&c, left);
    let popup = c
        .add_transient_window(left, Point::new(40, 50), opaque(30, 20, RED))
        .expect("a popup");
    c.follow_focus(Some(popup));
    stepped(&mut c, 0);
    stepped(&mut c, SETTLED_NS);
    assert_eq!(shadow_under(&c, left), lifted, "its owner stands in front");
    assert!(shadow_under(&c, right) < lifted);
}

/// A window whose shadow is not drawn eases nothing on a change of focus, so
/// the session is not woken at frame rate for it.
#[test]
fn a_window_drawing_no_shadow_takes_its_new_level_without_an_ease() {
    let (mut c, left, right) = two_framed();
    let work_area = c.screen_rect();
    c.toggle_window_size(right, work_area).expect("maximizable");
    c.follow_focus(Some(left));
    assert_eq!(
        c.next_elevation_frame_in(0),
        None,
        "a maximised window floats over nothing"
    );

    let mut c = new_compositor(mode(320, 200), GREY).expect("compositor");
    let first = c.add_window(Point::new(20, 30), opaque(100, 80, RED));
    let second = c.add_window(Point::new(180, 30), opaque(100, 80, RED));
    c.composite();
    c.follow_focus(Some(first));
    c.follow_focus(Some(second));
    assert_eq!(
        c.next_elevation_frame_in(0),
        None,
        "an undecorated window's shadow stands lifted whatever its lift"
    );
}

#[test]
fn a_hidden_window_takes_its_new_level_without_an_ease() {
    let (mut c, left, right) = two_framed();
    assert!(c.set_visible(right, false));
    c.follow_focus(Some(left));
    assert_eq!(
        c.next_elevation_frame_in(0),
        None,
        "nobody can watch it rest"
    );
    assert!(c.set_visible(right, true));
    c.composite();
    let resting = shadow_under(&c, right);
    assert!(resting < shadow_under(&c, left), "it is already resting");
}

fn modifiers_changed() -> InputEvent {
    InputEvent::ModifiersChanged {
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    }
}

fn motion(dx: i32, dy: i32) -> InputEvent {
    InputEvent::PointerMotion { dx, dy }
}

/// A focused compositor window under the pointer at `(5, 5)`, and the
/// router that focused it.
fn focused_under_pointer() -> (Compositor, WindowId, InputRouter) {
    let mut c = new_compositor(mode(40, 40), BLUE).expect("compositor");
    let win = c.add_window(Point::new(0, 0), opaque(20, 20, RED));
    let mut router = InputRouter::new();
    router.handle(moved(5, 5), &mut c, T0);
    assert!(router.focus(win, &c));
    (c, win, router)
}

/// A key that typed nothing reaches no window that reads only text, and every
/// other while it holds the keyboard.
#[test]
fn a_window_that_asks_is_handed_the_keys_that_type_nothing() {
    let (mut c, win, mut router) = focused_under_pointer();
    assert_eq!(
        router.handle(modifiers_changed(), &mut c, T0),
        InputResponse::Ignored
    );
    for (mode, raw) in [
        (KeyboardMode::TextAndHeld, None),
        (KeyboardMode::Raw, Some(win)),
    ] {
        assert!(c.set_window_keyboard(win, mode));
        assert_eq!(
            router.handle(modifiers_changed(), &mut c, T0),
            InputResponse::UntypedKey { window: win }
        );
        assert_eq!(
            router.raw_key_window(&c),
            raw,
            "{mode:?}: only a raw window's keys never repeat"
        );
    }
    assert!(router.modifiers().shift, "the seat's copy still follows");
    router.unfocus();
    assert_eq!(
        router.handle(modifiers_changed(), &mut c, T0),
        InputResponse::Ignored,
        "a raw window without the keyboard is handed nothing"
    );
    assert!(!c.set_window_keyboard(WindowId(999), KeyboardMode::Raw));
}

/// The pointer locks only to the window holding the keyboard, while it is
/// over that window's content and no gesture holds it.
#[test]
fn the_pointer_locks_only_to_the_focused_window_it_is_over() {
    let (mut c, win, mut router) = focused_under_pointer();
    let other = c.add_window(Point::new(25, 25), opaque(10, 10, GREEN));
    assert!(
        !router.lock_pointer(other, &c),
        "not the window with the keyboard"
    );
    router.handle(press_primary(), &mut c, T0);
    assert!(!router.lock_pointer(win, &c), "a press holds the pointer");
    router.handle(release_primary(), &mut c, T0);
    router.handle(moved(30, 30), &mut c, T0);
    assert!(router.focus(win, &c));
    assert!(!router.lock_pointer(win, &c), "the pointer is not over it");
    router.handle(moved(5, 5), &mut c, T0);
    assert!(router.lock_pointer(win, &c));
    assert_eq!(router.pointer_lock(), Some(win));
    assert_eq!(router.unlock_pointer(), Some(win));
    assert_eq!(router.pointer_lock(), None);
}

/// While locked, every pointer event is the locked window's, at the place the
/// pointer was locked at, and the pointer stays where it was.
#[test]
fn a_locked_pointer_routes_every_event_to_its_window() {
    let (mut c, win, mut router) = focused_under_pointer();
    assert!(router.lock_pointer(win, &c));
    assert_eq!(
        router.handle(motion(-7, 300), &mut c, T0),
        InputResponse::LockedMotion {
            window: win,
            dx: -7,
            dy: 300
        }
    );
    assert_eq!(
        router.handle(moved(39, 39), &mut c, T0),
        InputResponse::Ignored
    );
    assert_eq!(router.pointer(), Point::new(5, 5), "the pointer stays put");
    for (event, pressed) in [(press_secondary(), true), (release_secondary(), false)] {
        assert_eq!(
            router.handle(event, &mut c, T0),
            InputResponse::LockedButton {
                window: win,
                local: Point::new(5, 5),
                button: PointerButton::Secondary,
                pressed,
            }
        );
    }
    assert!(matches!(
        router.handle(scrolled(0, 120), &mut c, T0),
        InputResponse::AppScroll { window, dy: 120, .. } if window == win
    ));
    assert_eq!(
        router.handle(key_pressed(Key::Char('a')), &mut c, T0),
        InputResponse::Key {
            window: win,
            key: Key::Char('a'),
            modifiers: Modifiers::default(),
            pressed: true,
        },
        "a key still goes where the keyboard is"
    );
}

/// A lock ends with the keyboard leaving its window, or the window going, and
/// the router says so once; motion unlocked moves nothing.
#[test]
fn the_keyboard_leaving_or_the_window_going_ends_the_lock() {
    let (mut c, win, mut router) = focused_under_pointer();
    let other = c.add_window(Point::new(25, 25), opaque(10, 10, GREEN));
    assert!(router.lock_pointer(win, &c));
    assert!(router.focus(other, &c));
    assert_eq!(router.pointer_lock(), None);
    assert_eq!(router.take_lock_ended(), Some(win));
    assert_eq!(router.take_lock_ended(), None, "said once");
    assert_eq!(
        router.handle(motion(3, 3), &mut c, T0),
        InputResponse::Ignored
    );

    assert!(router.focus(win, &c));
    assert!(router.lock_pointer(win, &c));
    assert!(c.remove(win));
    assert_eq!(
        router.handle(motion(3, 3), &mut c, T0),
        InputResponse::Ignored
    );
    assert_eq!(router.take_lock_ended(), Some(win));
}

/// The pointer is drawn nowhere over content that asks for none, and nowhere
/// at all while it is locked; elsewhere it keeps its shapes.
#[test]
fn the_pointer_is_hidden_over_content_that_draws_none_and_while_locked() {
    let (mut c, win, mut router) = focused_under_pointer();
    assert!(c.set_window_cursor(win, CursorHint::Hidden));
    assert_eq!(
        desired_cursor(router.pointer(), &router, &c),
        CursorHint::Hidden
    );
    assert_eq!(
        desired_cursor(Point::new(30, 30), &router, &c),
        CursorHint::Shape(CursorKind::Arrow),
        "the desktop beside it keeps the arrow"
    );
    assert!(c.set_window_cursor(win, CursorHint::Shape(CursorKind::Text)));
    assert!(router.lock_pointer(win, &c));
    assert_eq!(
        desired_cursor(router.pointer(), &router, &c),
        CursorHint::Hidden
    );
}

/// A hidden hint blanks the installed cursor and a shape draws it again; the
/// screensaver's hide is a separate thing that neither touches.
#[test]
fn a_hidden_hint_blanks_the_cursor_and_a_shape_draws_it_again() {
    let (mut c, win, router) = focused_under_pointer();
    let mut controller = CursorController::new(test_cursor_cache());
    assert!(controller.refresh(router.pointer(), &router, &mut c));
    assert!(c.cursor_bounds().is_some(), "the arrow is drawn");
    assert!(c.set_window_cursor(win, CursorHint::Hidden));
    assert!(controller.refresh(router.pointer(), &router, &mut c));
    assert_eq!(c.cursor_bounds(), None, "blank");
    assert!(!c.cursor_hidden(), "and not the saver's hide");
    assert!(
        !controller.refresh(router.pointer(), &router, &mut c),
        "settled"
    );
    assert!(c.set_window_cursor(win, CursorHint::Shape(CursorKind::Arrow)));
    assert!(controller.refresh(router.pointer(), &router, &mut c));
    assert!(c.cursor_bounds().is_some(), "drawn again");
}
