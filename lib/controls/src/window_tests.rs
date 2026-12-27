//! Unit tests for the window-manager furniture family (spec §20 furniture
//! checklist).
//!
//! These cover the command glyphs (distinct per command, and the size toggle
//! reflecting its *next* action), the shared window-control state model
//! (pointer/keyboard activation, disabled/denied), the title bar (the two
//! corner command clusters and the identity group left-justified in the span
//! between them, title sanitisation, activate/drag/control routing,
//! keyboard focus), the window frame's furniture hit map (the client interior
//! against furniture, the resize edges that overlap the client's outermost
//! pixels, activation not changing geometry), the resize grabber (drag capture
//! and Escape-cancel, non-overlap with scrollbars), and the neutral scroll
//! corner, across dark/light/high-contrast and scale.

use alloc::vec::Vec;

use tairix_colour::Rgba;
use tairix_font::BitmapFont;
use tairix_geometry::{Point, Rect, Region, Scale};
use tairix_icon::IconKind;
use tairix_icon::IconPicture;
use tairix_input::{InputEvent, Key, NamedKey, PointerButton};
use tairix_raster::{round_rect_coverage, Color, Pixel, Surface};
use tairix_theme::{TextRole, Theme};

use crate::damage::sink;
use crate::state::{
    AuthorityState, ControlState, PointerState, SizeAction, WindowActivationState,
    WindowControlKind, WindowFurnitureState, WindowSizeState,
};
use crate::testkit::{has_pixel, high_contrast, premul, text_ladder};
use crate::window::{
    BandCorner, FrameInsets, FrameRim, FurniturePart, GrabReach, ResizeEdge, ResizeEvent,
    ResizeGrabber, ScrollCorner, TitleBar, TitleBarCommands, TitleBarEvent, TitleHit,
    WindowControl, WindowControlAction, WindowFrame, CONTROL_ORDER, IDENTITY_SATURATION_ACTIVE,
    IDENTITY_SATURATION_INACTIVE,
};

fn opaque_count(surface: &Surface) -> usize {
    surface.pixels().iter().filter(|p| p.a > 0).count()
}

/// The bar or grabber region a keyboard event is given. The bar lays its
/// controls out inside it and the grabber's cancel covers all of it, so the
/// exact rectangle only has to be plausible.
const TITLE_BOUNDS: Rect = Rect::new(0, 0, 320, 28);

fn moved(x: i32, y: i32) -> InputEvent {
    InputEvent::PointerMoved {
        to: Point::new(x, y),
    }
}

/// Half a `u32` extent as an `i32`, avoiding lossy `as` casts in the tests.
fn half(v: u32) -> i32 {
    i32::try_from(v).unwrap_or(0) / 2
}

const PRESS: InputEvent = InputEvent::PointerPressed {
    button: PointerButton::Primary,
};
const RELEASE: InputEvent = InputEvent::PointerReleased {
    button: PointerButton::Primary,
};
const SECONDARY_PRESS: InputEvent = InputEvent::PointerPressed {
    button: PointerButton::Secondary,
};
const SECONDARY_RELEASE: InputEvent = InputEvent::PointerReleased {
    button: PointerButton::Secondary,
};

/// The control the band seats for `kind`.
fn seated(bar: &TitleBar, kind: WindowControlKind) -> &WindowControl {
    bar.control(kind).expect("the band seats it")
}

fn furniture() -> WindowFurnitureState {
    WindowFurnitureState {
        activation: WindowActivationState::Active,
        size: WindowSizeState::Restored,
        movable: true,
        resizable: true,
        closes: true,
        minimizes: true,
    }
}

fn fixed_size_furniture() -> WindowFurnitureState {
    WindowFurnitureState {
        resizable: false,
        ..furniture()
    }
}

fn render_control(control: &WindowControl, theme: &Theme, side: u32) -> Surface {
    let mut surface = Surface::new(side, side).expect("surface");
    control.render(
        &mut surface,
        Rect::new(0, 0, side, side),
        Scale::ONE,
        theme,
        BandCorner::Square,
    );
    surface
}

// --- WindowControl --------------------------------------------------------

#[test]
fn window_control_draws_its_glyph() {
    let theme = Theme::dark();
    let control = WindowControl::new(WindowControlKind::Close);
    let surface = render_control(&control, &theme, 40);
    // An idle interactive control shows just its glyph on a transparent
    // surface, so some non-transparent pixels are the command mark.
    assert!(opaque_count(&surface) > 0);
    assert!(has_pixel(&surface, premul(theme.palette().on_surface)));
}

#[test]
fn axis_aligned_glyph_marks_land_on_whole_pixels() {
    // The minimize bar and the size-toggle squares are axis-aligned, so grid
    // fitting leaves them with no anti-aliased fringe at all: every pixel they
    // touch carries the full glyph colour. Scaling the authored design grid
    // straight to the box instead — the defect this replaced — put a
    // 1.4-pixel-wide stroke at a fractional offset, spreading every mark over
    // two rows at partial alpha so it read as a grey smear rather than a line.
    let theme = Theme::dark();
    let ink = premul(theme.palette().on_surface);
    for kind in [
        WindowControlKind::Minimize,
        WindowControlKind::SizeToggle,
        WindowControlKind::PutToBack,
    ] {
        // Sizes that divide the design grid evenly and sizes that do not.
        for side in [16_u32, 20, 21, 28, 40] {
            let control = WindowControl::new(kind);
            let surface = render_control(&control, &theme, side);
            assert!(
                opaque_count(&surface) > 0,
                "{kind:?} at {side} drew nothing"
            );
            for p in surface.pixels() {
                assert!(
                    p.a == 0 || *p == ink,
                    "{kind:?} at {side}: partial coverage {p:?}"
                );
            }
        }
    }
}

#[test]
fn a_glyph_stroke_is_always_at_least_one_whole_pixel() {
    // A stroke authored as a fraction of the box rounds to whole pixels, and
    // rounding must never round it away: a control small enough that its
    // authored weight is under half a pixel still draws a one-pixel mark rather
    // than vanishing or fading to a ghost.
    let theme = Theme::dark();
    let ink = premul(theme.palette().on_surface);
    for side in 6..=12_u32 {
        let control = WindowControl::new(WindowControlKind::Minimize);
        let surface = render_control(&control, &theme, side);
        assert!(
            has_pixel(&surface, ink),
            "the minimize bar vanished at {side}"
        );
    }
}

#[test]
fn command_glyphs_are_distinct() {
    let theme = Theme::dark();
    let surfaces: alloc::vec::Vec<_> = CONTROL_ORDER
        .iter()
        .map(|k| {
            let control = WindowControl::new(*k);
            render_control(&control, &theme, 40).pixels().to_vec()
        })
        .collect();
    for i in 0..surfaces.len() {
        for j in (i + 1)..surfaces.len() {
            assert_ne!(surfaces[i], surfaces[j], "glyphs {i} and {j} must differ");
        }
    }
}

#[test]
fn size_toggle_glyph_reflects_next_action() {
    let theme = Theme::dark();
    let mut maximize = WindowControl::new(WindowControlKind::SizeToggle);
    maximize.set_size_action(SizeAction::Maximize);
    let mut restore = WindowControl::new(WindowControlKind::SizeToggle);
    restore.set_size_action(SizeAction::Restore);
    assert_ne!(
        render_control(&maximize, &theme, 40).pixels(),
        render_control(&restore, &theme, 40).pixels()
    );
    assert_eq!(maximize.accessible_name(), "Maximize");
    assert_eq!(restore.accessible_name(), "Restore");
}

#[test]
fn accessible_names_identify_commands() {
    assert_eq!(
        WindowControl::new(WindowControlKind::Close).accessible_name(),
        "Close"
    );
    assert_eq!(
        WindowControl::new(WindowControlKind::Minimize).accessible_name(),
        "Minimize"
    );
    assert_eq!(
        WindowControl::new(WindowControlKind::PutToBack).accessible_name(),
        "Put window to back"
    );
}

#[test]
fn pointer_press_release_invokes() {
    let mut control = WindowControl::new(WindowControlKind::Close);
    let bounds = Rect::new(0, 0, 40, 40);
    assert_eq!(
        control.on_pointer(&moved(10, 10), bounds, &mut sink()),
        None
    );
    assert_eq!(control.on_pointer(&PRESS, bounds, &mut sink()), None);
    assert_eq!(
        control.on_pointer(&RELEASE, bounds, &mut sink()),
        Some(WindowControlAction::Invoked(WindowControlKind::Close))
    );
}

#[test]
fn a_secondary_press_reports_the_alternate_gesture_and_leaves_the_control_untouched() {
    let theme = Theme::dark();
    let mut control = WindowControl::new(WindowControlKind::Close);
    let bounds = Rect::new(0, 0, 40, 40);
    let _ = control.on_pointer(&moved(10, 10), bounds, &mut sink());
    let before = render_control(&control, &theme, 40).pixels().to_vec();
    assert_eq!(
        control.on_pointer(&SECONDARY_PRESS, bounds, &mut sink()),
        Some(WindowControlAction::AlternateInvoked(
            WindowControlKind::Close
        ))
    );
    // No latch, no press wash: the button draws exactly as it did.
    assert_eq!(control.state().pointer, PointerState::Hover);
    assert_eq!(render_control(&control, &theme, 40).pixels(), &before[..]);
    // Neither release fires the command, so one gesture cannot do both.
    assert_eq!(
        control.on_pointer(&SECONDARY_RELEASE, bounds, &mut sink()),
        None
    );
    assert_eq!(control.on_pointer(&RELEASE, bounds, &mut sink()), None);
    // Off the control, a secondary press resolves nothing.
    let _ = control.on_pointer(&moved(100, 100), bounds, &mut sink());
    assert_eq!(
        control.on_pointer(&SECONDARY_PRESS, bounds, &mut sink()),
        None
    );
}

#[test]
fn a_secondary_press_on_a_denied_control_resolves_nothing() {
    let mut control = WindowControl::new(WindowControlKind::Close);
    control.set_state(ControlState {
        authority: AuthorityState::Denied,
        ..ControlState::default()
    });
    let bounds = Rect::new(0, 0, 40, 40);
    let _ = control.on_pointer(&moved(10, 10), bounds, &mut sink());
    assert_eq!(
        control.on_pointer(&SECONDARY_PRESS, bounds, &mut sink()),
        None
    );
}

#[test]
fn pointer_release_outside_does_not_invoke() {
    let mut control = WindowControl::new(WindowControlKind::Close);
    let bounds = Rect::new(0, 0, 40, 40);
    let _ = control.on_pointer(&moved(10, 10), bounds, &mut sink());
    let _ = control.on_pointer(&PRESS, bounds, &mut sink());
    let _ = control.on_pointer(&moved(100, 100), bounds, &mut sink());
    assert_eq!(control.on_pointer(&RELEASE, bounds, &mut sink()), None);
}

#[test]
fn keyboard_activates_focused_control() {
    let mut control = WindowControl::new(WindowControlKind::Minimize);
    let bounds = Rect::new(0, 0, 40, 40);
    assert_eq!(
        control.on_key(Key::Named(NamedKey::Enter), bounds, &mut sink()),
        None
    );
    control.set_focused(true);
    assert_eq!(
        control.on_key(Key::Char(' '), bounds, &mut sink()),
        Some(WindowControlAction::Invoked(WindowControlKind::Minimize))
    );
}

#[test]
fn pointer_activation_returns_the_control_to_rest() {
    // A completed click clears the hover/press highlight so the button loses
    // its border once the command fires (a genuine hover returns on the next
    // pointer move), rather than leaving a stale highlight when activation
    // relocates the control (a size toggle) or takes the frame away.
    let mut control = WindowControl::new(WindowControlKind::SizeToggle);
    let bounds = Rect::new(0, 0, 40, 40);
    let _ = control.on_pointer(&moved(10, 10), bounds, &mut sink());
    let _ = control.on_pointer(&PRESS, bounds, &mut sink());
    assert_eq!(control.state().pointer, PointerState::Pressed);
    assert_eq!(
        control.on_pointer(&RELEASE, bounds, &mut sink()),
        Some(WindowControlAction::Invoked(WindowControlKind::SizeToggle))
    );
    assert_eq!(
        control.state().pointer,
        PointerState::None,
        "activation drops the hover/press highlight"
    );
    assert!(
        !control.state().focus.focused,
        "activation leaves no focus ring"
    );
}

#[test]
fn keyboard_activation_clears_the_focus_ring() {
    // Navigating with the keyboard shows the focus border, but activating the
    // control drops it — the border only shows while navigating, not after
    // the command has fired.
    let mut control = WindowControl::new(WindowControlKind::Minimize);
    control.set_focused(true);
    let bounds = Rect::new(0, 0, 40, 40);
    let mut damage = sink();
    assert_eq!(
        control.on_key(Key::Named(NamedKey::Enter), bounds, &mut damage),
        Some(WindowControlAction::Invoked(WindowControlKind::Minimize))
    );
    assert!(
        !control.state().focus.focused,
        "activation clears the keyboard focus ring"
    );
    // The dropped ring is drawn, so the control has to say it repainted.
    assert_eq!(damage.rects(), [bounds]);
}

#[test]
fn a_key_that_activates_nothing_reports_nothing() {
    // An unfocused control ignores the key, and a control that is already at
    // rest has no ring or highlight to drop: neither may cost a repaint.
    let mut control = WindowControl::new(WindowControlKind::Close);
    let bounds = Rect::new(0, 0, 40, 40);
    let mut damage = sink();
    assert_eq!(control.on_key(Key::Char(' '), bounds, &mut damage), None);
    assert!(damage.is_empty());
}

#[test]
fn disabled_control_ignores_input() {
    let mut control = WindowControl::new(WindowControlKind::Close);
    control.set_state(ControlState::disabled());
    let bounds = Rect::new(0, 0, 40, 40);
    let _ = control.on_pointer(&moved(10, 10), bounds, &mut sink());
    let _ = control.on_pointer(&PRESS, bounds, &mut sink());
    assert_eq!(control.on_pointer(&RELEASE, bounds, &mut sink()), None);
    control.set_focused(true);
    assert_eq!(
        control.on_key(Key::Named(NamedKey::Enter), bounds, &mut sink()),
        None
    );
}

#[test]
fn denied_control_shows_lock_bead() {
    let theme = Theme::dark();
    let mut control = WindowControl::new(WindowControlKind::Close);
    control.set_state(ControlState::idle().with_authority(AuthorityState::Denied));
    let surface = render_control(&control, &theme, 40);
    assert!(has_pixel(&surface, premul(theme.palette().denied)));
}

#[test]
fn inactive_frame_mutes_idle_control() {
    let theme = Theme::dark();
    let mut active = WindowControl::new(WindowControlKind::Close);
    active.set_active_frame(true);
    let mut inactive = WindowControl::new(WindowControlKind::Close);
    inactive.set_active_frame(false);
    assert_ne!(
        render_control(&active, &theme, 40).pixels(),
        render_control(&inactive, &theme, 40).pixels()
    );
}

#[test]
fn high_contrast_thickens_glyph() {
    let normal = Theme::dark();
    let hc = high_contrast();
    let control = WindowControl::new(WindowControlKind::Close);
    let normal_count = opaque_count(&render_control(&control, &normal, 40));
    let hc_count = opaque_count(&render_control(&control, &hc, 40));
    assert!(
        hc_count > normal_count,
        "high contrast ({hc_count}) should draw a thicker mark than normal ({normal_count})"
    );
}

#[test]
fn control_renders_at_scale() {
    let theme = Theme::dark();
    let control = WindowControl::new(WindowControlKind::Minimize);
    let scale = Scale::from_percent(200).expect("scale");
    let mut surface = Surface::new(80, 80).expect("surface");
    control.render(
        &mut surface,
        Rect::new(0, 0, 80, 80),
        scale,
        &theme,
        BandCorner::Square,
    );
    assert!(opaque_count(&surface) > 0);
}

#[test]
fn light_theme_renders() {
    let theme = Theme::light();
    let control = WindowControl::new(WindowControlKind::Close);
    let surface = render_control(&control, &theme, 40);
    assert!(has_pixel(&surface, premul(theme.palette().on_surface)));
}

// --- TitleBar -------------------------------------------------------------

fn title_bounds() -> Rect {
    Rect::new(0, 0, 300, 28)
}

/// A scaled theme metric as an `i32`, for comparing against laid-out edges.
fn metric(value: u32) -> i32 {
    i32::try_from(Scale::ONE.scale_length(value)).expect("a small metric")
}

fn title_font(theme: &Theme) -> BitmapFont {
    BitmapFont::for_role(theme.fonts(), TextRole::WindowTitle, Scale::ONE)
}

/// A point on `bar`'s drag region within [`title_bounds`]: the middle of the
/// span the two command clusters leave between them.
fn drag_point(bar: &TitleBar, theme: &Theme) -> Point {
    let bounds = title_bounds();
    let layout = bar.layout(bounds, Scale::ONE, theme);
    Point::new(
        i32::midpoint(
            layout.controls()[1].1.right(),
            layout.controls()[2].1.left(),
        ),
        i32::midpoint(bounds.top(), bounds.bottom()),
    )
}

/// The hover a control is drawing must be droppable without the pointer
/// having moved: a window raised over this one takes the pointer away while
/// leaving it at the same coordinates, and a control that re-tested those
/// would stay lit under the window now in front of it.
#[test]
fn pointer_left_drops_a_hover_the_pointer_never_moved_off() {
    let mut control = WindowControl::new(WindowControlKind::Close);
    let bounds = Rect::new(0, 0, 40, 40);
    let _ = control.on_pointer(&moved(10, 10), bounds, &mut sink());
    assert_eq!(control.state().pointer, PointerState::Hover);

    let mut damage = sink();
    control.pointer_left(bounds, &mut damage);
    assert_eq!(control.state().pointer, PointerState::None);
    assert!(
        damage.bounds().contains(Point::new(1, 1)),
        "the cell repaints"
    );

    // Told twice, it reports nothing: the guarded write is the whole rule.
    let mut again = sink();
    control.pointer_left(bounds, &mut again);
    assert!(again.is_empty());
}

/// The title bar drops the hover of whichever command was lit, and of that
/// one only.
#[test]
fn title_bar_pointer_left_unlights_the_command_under_the_pointer() {
    let theme = Theme::dark();
    let bounds = title_bounds();
    let mut bar = TitleBar::new(furniture());
    let layout = bar.layout(bounds, Scale::ONE, &theme);
    let (hovered, rect) = layout.controls()[0];
    let at = Point::new(
        rect.left() + half(rect.width),
        rect.top() + half(rect.height),
    );
    let _ = bar.on_pointer(&moved(at.x, at.y), bounds, Scale::ONE, &theme, &mut sink());
    assert_eq!(seated(&bar, hovered).state().pointer, PointerState::Hover);

    bar.pointer_left(bounds, Scale::ONE, &theme, &mut sink());
    for (kind, _) in bar
        .layout(bounds, Scale::ONE, &theme)
        .controls()
        .iter()
        .copied()
    {
        assert_eq!(
            seated(&bar, kind).state().pointer,
            PointerState::None,
            "{kind:?} kept a hover the pointer had left"
        );
    }
}

#[test]
fn the_commands_seat_two_in_each_corner_in_reading_order() {
    let theme = Theme::dark();
    let bounds = title_bounds();
    let bar = TitleBar::new(furniture());
    let layout = bar.layout(bounds, Scale::ONE, &theme);
    let gap = metric(theme.metrics().control_gap);

    assert_eq!(
        layout
            .controls()
            .iter()
            .map(|(kind, _)| *kind)
            .collect::<alloc::vec::Vec<_>>(),
        [
            WindowControlKind::PutToBack,
            WindowControlKind::Close,
            WindowControlKind::Minimize,
            WindowControlKind::SizeToggle,
        ],
        "put-to-back and close lead, minimize and size-toggle trail"
    );
    for pair in layout.controls().windows(2) {
        assert!(
            pair[0].1.right() <= pair[1].1.left(),
            "the commands are laid out in that same reading order"
        );
    }
    assert_eq!(
        layout.controls()[0].1.left(),
        bounds.left(),
        "the leading cluster is hard against the band's leading end"
    );
    assert_eq!(
        layout.controls()[3].1.right(),
        bounds.right(),
        "and the trailing cluster against its trailing one"
    );
    assert!(
        layout.controls()[2].1.left() > layout.controls()[1].1.right() + gap,
        "the identity span lies between the two clusters"
    );
}

#[test]
fn a_command_cell_carries_no_margin_of_its_own() {
    // The cell *is* the button: a hover has to light every pixel between one
    // command and the next, and a press has to land anywhere in it, so a cell
    // fills the band's height and touches the cell beside it. The gaps and
    // insets that used to sit around it left dead strips where feedback
    // dropped out and a click did nothing.
    let theme = Theme::dark();
    let bar = TitleBar::new(furniture());
    for scale in [Scale::ONE, Scale::from_percent(200).expect("scale")] {
        for width in [
            TitleBar::min_band_width(TitleBarCommands::Window, scale, &theme),
            200,
            640,
            1920,
        ] {
            let bounds = Rect::new(0, 0, width, 28);
            let layout = bar.layout(bounds, scale, &theme);
            for (kind, rect) in layout.controls() {
                assert_eq!(
                    (rect.top(), rect.height),
                    (bounds.top(), bounds.height),
                    "{kind:?} leaves a strip of band above or below it at {width}px"
                );
            }
            // Within a cluster the cells butt together; the pair that faces the
            // identity span is the only place a gap belongs.
            assert_eq!(
                layout.controls()[1].1.left(),
                layout.controls()[0].1.right(),
                "the leading cluster has a seam in it at {width}px"
            );
            assert_eq!(
                layout.controls()[3].1.left(),
                layout.controls()[2].1.right(),
                "the trailing cluster has a seam in it at {width}px"
            );
        }
    }
}

#[test]
fn a_command_cell_is_square() {
    // A cell that fills the band's height and is narrower than it reads as an
    // upright slot rather than a button. Its width is therefore the band's own
    // height — there is no second metric that could disagree with it.
    let bar = TitleBar::new(furniture());
    for theme in [Theme::dark(), Theme::light(), high_contrast()] {
        for scale in [
            Scale::ONE,
            Scale::from_percent(50).expect("scale"),
            Scale::from_percent(200).expect("scale"),
        ] {
            for height in [16, 24, 28, 40] {
                let bounds = Rect::new(0, 0, 640, height);
                for (kind, cell) in bar.layout(bounds, scale, &theme).controls() {
                    assert_eq!(
                        (cell.width, cell.height),
                        (height, height),
                        "{kind:?} is not square in a {height}px band at {scale:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_cell_hard_against_the_band_end_curves_with_the_window() {
    // The window's rim curves through the band's ends, so the cell seated
    // there curves with it — the other three corners stay square, or the row
    // would read as a floating tab rather than part of the bar.
    let radius = FrameRim::of(Scale::ONE, &Theme::dark()).plate().1;
    assert!(radius > 0, "the house window shape is rounded");
    assert_eq!(BandCorner::Leading(radius).plate().0, radius);
    assert_eq!(BandCorner::Trailing(radius).plate().0, radius);
    assert_eq!(
        BandCorner::Square.plate(),
        (0, crate::paint::PlateBleed::NONE),
        "a cell between two others rounds nothing and bleeds nowhere"
    );

    // The bleed puts the three corners that must stay square outside the cell,
    // so only the one facing the band's end is left to round.
    let (_, leading) = BandCorner::Leading(radius).plate();
    assert_eq!(
        (leading.left, leading.right, leading.bottom),
        (0, radius, radius)
    );
    let (_, trailing) = BandCorner::Trailing(radius).plate();
    assert_eq!(
        (trailing.left, trailing.right, trailing.bottom),
        (radius, 0, radius)
    );
}

#[test]
fn the_identity_group_is_left_justified_against_the_leading_commands() {
    let theme = Theme::dark();
    let bounds = title_bounds();
    let gap = metric(theme.metrics().control_gap);
    let identity_gap = metric(theme.metrics().control_inset);
    let mut bar = TitleBar::new(furniture());
    bar.set_identity(Some(IconKind::AppBundle));
    bar.set_title("Report");
    let layout = bar.layout(bounds, Scale::ONE, &theme);

    assert_eq!(
        layout.icon.left(),
        layout.controls()[1].1.right() + gap,
        "the icon starts one gap past the last leading command"
    );
    assert_eq!(
        layout.title.left(),
        layout.icon.right() + identity_gap,
        "and the text follows the slot by the identity gap"
    );
    assert!(
        layout.title.right() < layout.controls()[2].1.left(),
        "a title this short leaves the rest of the span empty"
    );

    // The point of justifying left: the group starts in the same place
    // whatever the title says, so the eye finds it without hunting.
    bar.set_title("A considerably longer window title");
    let longer = bar.layout(bounds, Scale::ONE, &theme);
    assert_eq!(longer.icon, layout.icon);
    assert_eq!(longer.title.left(), layout.title.left());
    assert!(longer.title.width > layout.title.width);
}

#[test]
fn the_title_box_is_exactly_as_wide_as_the_text_it_draws() {
    let theme = Theme::dark();
    let mut bar = TitleBar::new(furniture());
    bar.set_app_name("Files");
    bar.set_title("Documents");
    let layout = bar.layout(title_bounds(), Scale::ONE, &theme);
    // The box bounds the drawn line, not the room left over: a caller can take
    // it as where the title is, and the render path elides into exactly it.
    assert_eq!(
        layout.title.width,
        title_font(&theme).text_width("Files \u{2014} Documents")
    );
}

#[test]
fn a_title_wider_than_the_span_fills_it_and_elides_on_the_right() {
    let theme = Theme::dark();
    let bounds = title_bounds();
    let mut bar = TitleBar::new(furniture());
    bar.set_identity(Some(IconKind::AppBundle));
    let long = "a window title far too long for this band";
    bar.set_title(long);
    let layout = bar.layout(bounds, Scale::ONE, &theme);
    let gap = metric(theme.metrics().control_gap);

    assert_eq!(
        layout.icon.left(),
        layout.controls()[1].1.right() + gap,
        "the group still starts at the span's leading edge"
    );
    assert_eq!(
        layout.title.right(),
        layout.controls()[2].1.left() - gap,
        "and runs to its trailing one"
    );
    assert!(
        title_font(&theme)
            .elide_to_width(long, layout.title.width)
            .1,
        "the hidden tail is marked, not silently cut"
    );
}

#[test]
fn the_identity_group_never_reaches_a_command() {
    let theme = Theme::dark();
    let mut bar = TitleBar::new(furniture());
    bar.set_identity(Some(IconKind::AppBundle));
    bar.set_app_name("Files");
    bar.set_title("a window title far too long for a narrow band");
    for width in [40, 80, 120, 200, 300, 640, 1920] {
        let bounds = Rect::new(0, 0, width, 28);
        let layout = bar.layout(bounds, Scale::ONE, &theme);
        for (kind, rect) in layout.controls() {
            assert!(
                layout.icon.intersection(rect).is_empty(),
                "the icon reaches {kind:?} at {width}px"
            );
            assert!(
                layout.title.intersection(rect).is_empty(),
                "the title reaches {kind:?} at {width}px"
            );
        }
    }
}

#[test]
fn a_band_too_narrow_for_both_clusters_abuts_them_rather_than_stacking_them() {
    // A control drawn under another cannot be hit where it is seen, so the
    // clusters meet instead of overlapping and the leading pair — which
    // carries close — keeps its place.
    let theme = Theme::dark();
    let bar = TitleBar::new(furniture());
    let bounds = Rect::new(0, 0, 60, 28);
    let layout = bar.layout(bounds, Scale::ONE, &theme);

    assert_eq!(layout.controls()[0].1.left(), bounds.left());
    for (i, (kind, rect)) in layout.controls().iter().enumerate() {
        for (other_kind, other) in &layout.controls()[i + 1..] {
            assert!(
                rect.intersection(other).is_empty(),
                "{kind:?} is drawn over {other_kind:?}"
            );
        }
    }
    assert_eq!(layout.icon, Rect::EMPTY, "no span is left for an identity");
    assert_eq!(layout.title.width, 0, "nor for a title");
}

#[test]
fn the_minimum_band_is_the_narrowest_that_still_leaves_a_drag_surface() {
    // The floor a window manager sizes against: at it the commands are seated
    // and a comfortable target is left to drag by; under it that target is
    // already too thin to keep hitting.
    let bar = TitleBar::new(furniture());
    let half_scale = Scale::from_percent(50).expect("scale");
    let double = Scale::from_percent(200).expect("scale");
    for theme in [Theme::dark(), Theme::light(), high_contrast()] {
        for scale in [Scale::ONE, half_scale, double] {
            // A cell is square, so the band's height is also one command's
            // width — the drag surface the floor reserves is one of them.
            let band_h = scale.scale_length(theme.metrics().title_bar_height);
            let extent = band_h.max(1);
            let min = TitleBar::min_band_width(TitleBarCommands::Window, scale, &theme);
            let at = bar.layout(Rect::new(0, 0, min, band_h), scale, &theme);
            assert_eq!(
                at.drag.width, extent,
                "the floor reserves exactly one command's worth of drag surface"
            );
            for (i, (kind, rect)) in at.controls().iter().enumerate() {
                assert!(rect.width > 0, "{kind:?} is seated");
                for (other_kind, other) in &at.controls()[i + 1..] {
                    assert!(
                        rect.intersection(other).is_empty(),
                        "{kind:?} is drawn over {other_kind:?}"
                    );
                }
            }
            let under = bar.layout(
                Rect::new(0, 0, min.saturating_sub(1), band_h),
                scale,
                &theme,
            );
            assert!(
                under.drag.width < extent,
                "and one pixel under it the drag surface is under that target"
            );
        }
    }
}

#[test]
fn the_drag_span_is_the_band_between_the_clusters_and_touches_no_command() {
    let theme = Theme::dark();
    let mut bar = TitleBar::new(furniture());
    bar.set_identity(Some(IconKind::AppBundle));
    bar.set_title("Documents");
    let gap = metric(theme.metrics().control_gap);
    for width in [60, 152, 200, 300, 1920] {
        let layout = bar.layout(Rect::new(0, 0, width, 28), Scale::ONE, &theme);
        for (kind, rect) in layout.controls() {
            assert!(
                layout.drag.intersection(rect).is_empty(),
                "the drag span reaches {kind:?} at {width}px"
            );
        }
        if layout.drag.width > 0 {
            assert_eq!(layout.drag.left(), layout.controls()[1].1.right() + gap);
            assert_eq!(layout.drag.right(), layout.controls()[2].1.left() - gap);
            assert!(
                layout.drag.intersection(&layout.title) == layout.title || layout.title.width == 0,
                "the title is drawn inside the span at {width}px"
            );
        }
    }
}

#[test]
fn the_minimum_outer_size_leaves_a_usable_band_and_a_real_client() {
    let frame = WindowFrame::new(furniture());
    let double = Scale::from_percent(200).expect("scale");
    for theme in [Theme::dark(), Theme::light()] {
        for scale in [Scale::ONE, double] {
            let (w, h) = frame.min_outer_size(scale, &theme);
            let layout = frame.layout(Rect::new(0, 0, w, h), scale, &theme);
            assert!(
                layout.title_bar.width
                    >= TitleBar::min_band_width(TitleBarCommands::Window, scale, &theme),
                "the band the title bar is given is at least the band it needs"
            );
            assert!(
                layout.client.width > 0 && layout.client.height > 0,
                "and a window at the floor is still a window, not a strip of chrome"
            );
            let insets = frame.insets(scale, &theme);
            assert_eq!(
                frame.outer_for_client(layout.client, scale, &theme),
                Rect::new(0, 0, w, h),
                "the floor round-trips through the band {insets:?}"
            );
        }
    }
}

#[test]
fn a_tool_frame_is_a_window_frame_on_the_mini_band() {
    let double = Scale::from_percent(200).expect("scale");
    for theme in [Theme::dark(), Theme::light()] {
        for scale in [Scale::ONE, double] {
            let tool = WindowFrame::tool(false);
            let window = WindowFrame::new(furniture());
            let mini = TitleBar::height_of(TitleBarCommands::Tool, scale, &theme);
            assert!(mini < TitleBar::band_height(scale, &theme));
            let (tool_in, window_in) = (tool.insets(scale, &theme), window.insets(scale, &theme));
            assert_eq!(
                window_in.top - tool_in.top,
                TitleBar::band_height(scale, &theme) - mini,
                "only the band is shallower"
            );
            assert_eq!(
                (tool_in.left, tool_in.right, tool_in.bottom),
                (window_in.left, window_in.right, window_in.bottom)
            );
            let client = Rect::new(40, 60, 180, 120);
            let outer = tool.outer_for_client(client, scale, &theme);
            let layout = tool.layout(outer, scale, &theme);
            assert_eq!(layout.client, client, "the inverse round-trips");
            assert_eq!(layout.title_bar.height, mini);
            let (w, h) = tool.min_outer_size(scale, &theme);
            assert!(w >= TitleBar::min_band_width(TitleBarCommands::Tool, scale, &theme));
            assert!(h > tool_in.top + tool_in.bottom);
            // The band moves the window, Close closes it, and nothing resizes it.
            let band = layout.title_bar;
            let on = |x: i32| Point::new(x, band.top() + half(band.height));
            assert_eq!(
                tool.hit(
                    outer,
                    scale,
                    &theme,
                    on(band.right() - half(band.height) * 4)
                ),
                FurniturePart::TitleBar
            );
            let close = tool.title_bar().layout(band, scale, &theme).controls()[0];
            assert_eq!(close.0, WindowControlKind::Close);
            assert_eq!(
                tool.hit(outer, scale, &theme, close.1.center()),
                FurniturePart::WindowControl(WindowControlKind::Close)
            );
            assert_eq!(
                tool.title_bar()
                    .layout(band, scale, &theme)
                    .controls()
                    .len(),
                1
            );
            assert_eq!(
                tool.hit(
                    outer,
                    scale,
                    &theme,
                    Point::new(client.left(), client.bottom() - 1)
                ),
                FurniturePart::Client
            );
            assert!(tool.grab_region(outer, scale, &theme).is_none());
        }
    }
}

/// A tool frame that asks to be resizable grabs its edges as a window's
/// does and keeps Close alone on its band; no tool frame is maximized, and a
/// resizable window's is.
#[test]
fn a_resizable_tool_frame_is_resized_by_its_edges_and_never_maximized() {
    let theme = Theme::dark();
    let (fixed, resizable) = (WindowFrame::tool(false), WindowFrame::tool(true));
    let client = Rect::new(40, 60, 180, 120);
    let outer = resizable.outer_for_client(client, Scale::ONE, &theme);
    assert_eq!(
        outer,
        fixed.outer_for_client(client, Scale::ONE, &theme),
        "the same band and rim"
    );
    let corner = Point::new(outer.right() - 1, outer.bottom() - 1);
    assert_eq!(
        resizable.hit(outer, Scale::ONE, &theme, corner),
        FurniturePart::ResizeEdge(ResizeEdge::BottomRight)
    );
    assert_eq!(
        fixed.hit(outer, Scale::ONE, &theme, corner),
        FurniturePart::Frame
    );
    assert!(resizable.grab_region(outer, Scale::ONE, &theme).is_some());
    assert!(fixed.grab_region(outer, Scale::ONE, &theme).is_none());
    assert_eq!(
        resizable.title_bar().commands(),
        TitleBarCommands::Tool,
        "Close alone"
    );
    assert!(resizable.title_bar().furniture().resizable);
    assert!(!resizable.maximizes() && !fixed.maximizes());
    assert!(
        WindowFrame::new(furniture()).maximizes(),
        "a resizable window is"
    );
    assert!(
        !WindowFrame::new(fixed_size_furniture()).maximizes(),
        "a fixed one is not"
    );
}

/// A bar carrying `hue`, rendered into a `width`-wide band over the theme's
/// plain band colour, plus the laid-out icon slot the wash runs out from.
fn washed_bar(theme: &Theme, width: u32, hue: Option<Color>, active: bool) -> (Surface, Rect) {
    let mut state = furniture();
    if !active {
        state.activation = WindowActivationState::Inactive;
    }
    let mut bar = TitleBar::new(state);
    bar.set_identity(Some(IconKind::AppBundle));
    bar.set_identity_hue(hue);
    bar.set_title("Report");
    let bounds = Rect::new(0, 0, width, BAND_H);
    let layout = bar.layout(bounds, Scale::ONE, theme);
    let mut surface = Surface::new(width, BAND_H).expect("surface");
    surface.fill(Color::from(theme.palette().surface));
    bar.render(&mut surface, bounds, Scale::ONE, theme, None);
    (surface, layout.icon)
}

/// The band height every wash probe uses.
const BAND_H: u32 = 28;

/// A row clear of every mark the bar draws — the identity glyph, the title, and
/// the command glyphs are all inset from the band's bottom edge — so a probe
/// there reads the wash and nothing else.
const WASH_ROW: u32 = BAND_H - 2;

/// The two renders a wash probe compares: the same bar with and without `hue`.
///
/// Differencing is what makes a probe trustworthy anywhere in the band. Reading
/// one render against the theme's plain colour would measure whatever glyph
/// happens to be at that pixel as if it were the wash — which is exactly the
/// mistake that made an earlier version of these tests pass for the wrong
/// reason.
fn wash_pair(theme: &Theme, width: u32, hue: Color, active: bool) -> (Surface, Surface, Rect) {
    let (washed, icon) = washed_bar(theme, width, Some(hue), active);
    let (plain, _) = washed_bar(theme, width, None, active);
    (washed, plain, icon)
}

/// The wash's own contribution at `(x, y)`, per channel.
fn wash_channels(washed: &Surface, plain: &Surface, x: u32, y: u32) -> (u32, u32, u32) {
    let (a, b) = (
        washed.get(x, y).expect("in bounds"),
        plain.get(x, y).expect("in bounds"),
    );
    (
        u32::from(a.r.abs_diff(b.r)),
        u32::from(a.g.abs_diff(b.g)),
        u32::from(a.b.abs_diff(b.b)),
    )
}

/// How far the wash moves the pixel at `(x, y)` in total.
fn wash_strength(washed: &Surface, plain: &Surface, x: u32, y: u32) -> u32 {
    let (red, green, blue) = wash_channels(washed, plain, x, y);
    red + green + blue
}

/// The column the wash runs out from: the middle of the laid-out icon slot.
fn hue_origin(icon: Rect) -> u32 {
    u32::try_from(i32::midpoint(icon.left(), icon.right())).expect("inside the band")
}

#[test]
fn the_band_wash_is_strongest_at_the_icon_and_fades_outward() {
    // The bar carries its application's colour, and it carries it *from* the
    // icon: the eye should trace the tint back to the thing it identifies.
    let theme = Theme::dark();
    let (washed, plain, icon) = wash_pair(&theme, 300, Color::rgb(0x0a, 0x93, 0xe6), true);
    let origin = hue_origin(icon);

    let at_icon = wash_strength(&washed, &plain, origin, WASH_ROW);
    assert!(at_icon > 0, "the icon's own column is washed");
    let mut previous = at_icon;
    for step in 1..6 {
        let out = wash_strength(&washed, &plain, origin + step * 20, WASH_ROW);
        assert!(
            out <= previous,
            "the wash grew again {} px out from the icon ({out} after {previous})",
            step * 20
        );
        previous = out;
    }
    assert!(
        wash_strength(&washed, &plain, origin - 40, WASH_ROW) > 0,
        "and it runs to the left of the icon as well as the right"
    );
}

#[test]
fn a_short_band_is_washed_end_to_end_behind_its_commands() {
    // On a narrow window the commands sit where the hue is still strong, so the
    // wash has to run under them rather than stopping at the identity span.
    let theme = Theme::dark();
    let width = 140;
    let (washed, plain, _) = wash_pair(&theme, width, Color::rgb(0xe4, 0x1d, 0x21), true);
    for x in [1, 8, width - 10, width - 2] {
        assert!(
            wash_strength(&washed, &plain, x, WASH_ROW) > 0,
            "column {x} of a short band is plain"
        );
    }
}

#[test]
fn the_wash_stops_at_its_reach_rather_than_stretching() {
    // A reach, not a width: a wide bar keeps its far corners plain instead of
    // spreading one ramp ever thinner the larger the window gets.
    let theme = Theme::dark();
    let reach = Scale::ONE.scale_length(theme.metrics().title_hue_reach);
    let width = reach * 2 + 200;
    let (washed, plain, icon) = wash_pair(&theme, width, Color::rgb(0x34, 0xc7, 0x59), true);
    let origin = hue_origin(icon);
    assert_eq!(
        wash_strength(&washed, &plain, origin + reach + 40, WASH_ROW),
        0,
        "past the reach the band is its plain self"
    );
    assert_eq!(
        wash_strength(&washed, &plain, width - 1, WASH_ROW),
        0,
        "and so is the far end of a wide bar"
    );
}

#[test]
fn an_unfocused_band_keeps_some_of_its_colour() {
    // The icon goes grey when focus leaves, but the hue does not follow it all
    // the way: it is the only thing left saying which application owns an
    // unfocused window, and a desktop of identical grey bars reads worse.
    let theme = Theme::dark();
    let hue = Color::rgb(0x0a, 0x93, 0xe6);
    let (lit, lit_plain, icon) = wash_pair(&theme, 300, hue, true);
    let (dim, dim_plain, _) = wash_pair(&theme, 300, hue, false);
    let origin = hue_origin(icon);

    let (lit_red, _, lit_blue) = wash_channels(&lit, &lit_plain, origin, WASH_ROW);
    let (dim_red, _, dim_blue) = wash_channels(&dim, &dim_plain, origin, WASH_ROW);
    assert!(dim_blue > 0, "an unfocused band is still washed at all");
    assert!(
        dim_blue > dim_red,
        "and the wash still leans blue rather than grey ({dim_blue} vs {dim_red})"
    );
    assert!(
        lit_blue - lit_red > dim_blue - dim_red,
        "while focus keeps more of the colour ({} vs {})",
        lit_blue - lit_red,
        dim_blue - dim_red
    );
}

#[test]
fn a_band_with_no_hue_to_wash_with_stays_plain() {
    // Greyscale artwork has no colour to lend, so the band is left alone rather
    // than washed with a grey nobody asked for.
    let theme = Theme::dark();
    let (plain, icon) = washed_bar(&theme, 300, None, true);
    let ground = Color::from(theme.palette().surface).premultiply();
    assert_eq!(
        plain.get(hue_origin(icon), WASH_ROW),
        Some(ground),
        "no artwork hue means no wash"
    );
}

/// `frame` rendered over the whole of a transparent `w`×`h` surface.
fn rendered_frame(frame: &WindowFrame, theme: &Theme, (w, h): (u32, u32)) -> Surface {
    let mut surface = Surface::new(w, h).expect("surface");
    frame.render(&mut surface, Rect::new(0, 0, w, h), Scale::ONE, theme, None);
    surface
}

/// What the frame colour `under` becomes at `(x, y)` of a `w`×`h` surface
/// when a bevel wash of `wash` covers that pixel wholly and squarely, derived
/// from the shared wash rather than restated.
fn bevelled(under: Rgba, wash: Rgba, (w, h): (u32, u32), (x, y): (u32, u32)) -> Option<Pixel> {
    let mut surface = Surface::filled(w, h, premul(under)).expect("surface");
    surface.wash_region(x, y, 1, 1, Color::from(wash), |_, _, row| row.fill(u8::MAX));
    surface.get(x, y)
}

#[test]
fn nothing_the_frame_draws_squares_off_its_rounded_corner() {
    // The title bar used to fill its whole band — in the very colour the
    // frame's plate had already laid down, rounded — which squared the two top
    // corners off. Every pixel outside the rim's arc stays untouched, whatever
    // the bar has to draw, and under heavy contrast too, where the active
    // frame's inner rim line once squared the plate's corners off as well.
    for theme in [Theme::dark(), Theme::light(), high_contrast()] {
        let mut frame = WindowFrame::new(furniture());
        frame
            .title_bar_mut()
            .set_title("/Users/root/Documents/Projects/tairix");
        let (w, h) = (200, 120);
        let surface = rendered_frame(&frame, &theme, (w, h));

        let radius = frame.rim(Scale::ONE, &theme).radius;
        assert!(radius > 0, "{}: rounds its windows", theme.name());
        for y in 0..h {
            for x in 0..w {
                let drawn = surface.get(x, y) != Some(Pixel::TRANSPARENT);
                assert_eq!(
                    drawn,
                    round_rect_coverage(x, y, w, h, radius) > 0,
                    "{}: ({x}, {y}) is not the shape the rim traces",
                    theme.name()
                );
            }
        }
        // And the rim itself resumes where the arc gives way to a straight
        // run, lit from above.
        let palette = theme.palette();
        assert_eq!(
            surface.get(radius, 0),
            bevelled(palette.frame, palette.bevel_light, (w, h), (radius, 0)),
            "{}: the top rim",
            theme.name()
        );
    }
}

#[test]
fn the_rim_is_lit_on_its_top_and_left_and_shaded_on_its_bottom_and_right() {
    for theme in [Theme::dark(), Theme::light()] {
        let palette = theme.palette();
        let (w, h) = (200, 120);
        let surface = rendered_frame(&WindowFrame::new(furniture()), &theme, (w, h));
        let at = |x, y| (x, y);
        for (point, wash, side) in [
            (at(w / 2, 0), palette.bevel_light, "top"),
            (at(0, h / 2), palette.bevel_light, "left"),
            (at(w / 2, h - 1), palette.bevel_shade, "bottom"),
            (at(w - 1, h / 2), palette.bevel_shade, "right"),
        ] {
            assert_eq!(
                surface.get(point.0, point.1),
                bevelled(palette.frame, wash, (w, h), point),
                "{}: the {side} rim",
                theme.name()
            );
        }
        let luma = |x, y| surface.get(x, y).expect("in bounds").unpremultiply().luma();
        let frame = Color::from(palette.frame).luma();
        assert!(
            luma(w / 2, 0) > frame,
            "{}: the top rim is lit",
            theme.name()
        );
        assert!(
            luma(w / 2, h - 1) < frame,
            "{}: the bottom rim is shaded",
            theme.name()
        );
    }
}

#[test]
fn every_bevel_line_is_one_border_wide() {
    // The band once wore a bevel ring of its own just inside the rim's, so its
    // top and sides read two lines thick. The rim lights and shades those
    // edges alone; the band adds only its shaded foot, and one pixel inside
    // any bevel line is the band's plain ground.
    for theme in [Theme::dark(), Theme::light()] {
        let palette = theme.palette();
        let (w, h) = (200, 120);
        let frame = WindowFrame::new(furniture());
        let surface = rendered_frame(&frame, &theme, (w, h));
        let border = frame.rim(Scale::ONE, &theme).thickness;
        assert_eq!(
            border,
            1,
            "{}: the rim is one pixel at unit scale",
            theme.name()
        );
        let band = frame
            .layout(Rect::new(0, 0, w, h), Scale::ONE, &theme)
            .title_bar;
        let (top, bottom) = (
            u32::try_from(band.top()).expect("top"),
            u32::try_from(band.bottom()).expect("bottom") - 1,
        );
        // Between the two command clusters, clear of both, so the edges are all
        // that is drawn there.
        let span = frame.title_bar().layout(band, Scale::ONE, &theme).drag;
        let mid = u32::try_from(span.left()).expect("span") + span.width / 2;
        let band_row = top + band.height / 2;
        let ground = Some(premul(palette.title_band));
        for (point, side) in [
            ((mid, top), "top"),
            ((border, band_row), "leading"),
            ((w - 1 - border, band_row), "trailing"),
            ((mid, bottom - 1), "above the foot"),
            ((mid, bottom + 1), "below the foot"),
        ] {
            assert_eq!(
                surface.get(point.0, point.1),
                ground,
                "{}: {side} of the band is its plain ground",
                theme.name()
            );
        }
        assert_eq!(
            surface.get(mid, bottom),
            bevelled(
                palette.title_band,
                palette.bevel_shade,
                (w, h),
                (mid, bottom)
            ),
            "{}: the band's foot is shaded, so the band stands proud",
            theme.name()
        );
    }
}

#[test]
fn the_bevel_does_not_follow_focus() {
    // Activation changes the title's tone and nothing else: the rim and the
    // band's edges are the same pixels on a focused window and an unfocused one.
    for theme in [Theme::dark(), Theme::light()] {
        let (w, h) = (200, 120);
        let mut frame = WindowFrame::new(furniture());
        let active = rendered_frame(&frame, &theme, (w, h));
        let mut quiet = furniture();
        quiet.activation = WindowActivationState::Inactive;
        frame.set_furniture(quiet);
        let inactive = rendered_frame(&frame, &theme, (w, h));
        let rim = frame.rim(Scale::ONE, &theme);
        let (inset, plate_radius) = rim.plate();
        let band = frame
            .layout(Rect::new(0, 0, w, h), Scale::ONE, &theme)
            .title_bar;
        let band_bottom = u32::try_from(band.bottom()).expect("bottom");
        for y in 0..h {
            for x in 0..w {
                let on_rim = x < inset || y < inset || x >= w - inset || y >= h - inset;
                let off_plate = x >= inset
                    && y >= inset
                    && round_rect_coverage(
                        x - inset,
                        y - inset,
                        w - 2 * inset,
                        h - 2 * inset,
                        plate_radius,
                    ) < u8::MAX;
                let band_edge = y + 1 == band_bottom;
                if on_rim || off_plate || band_edge {
                    assert_eq!(
                        active.get(x, y),
                        inactive.get(x, y),
                        "{}: ({x}, {y}) moved with focus",
                        theme.name()
                    );
                }
            }
        }
    }
}

#[test]
fn heavy_contrast_rims_the_active_plate_along_its_own_corners() {
    let theme = high_contrast();
    let palette = theme.palette();
    let (w, h) = (200, 120);
    let frame = WindowFrame::new(furniture());
    let surface = rendered_frame(&frame, &theme, (w, h));
    let rim = frame.rim(Scale::ONE, &theme);
    let (inset, plate_radius) = rim.plate();
    // Straight down the plate's leading edge, below the band, the inner line
    // is the muted foreground laid solid.
    let y = h / 2;
    assert_eq!(
        surface.get(inset, y),
        Some(premul(palette.on_surface_muted))
    );
    // At the plate's bottom-leading corner the line bends with the plate
    // rather than meeting in a square corner the plate does not have.
    let corner = (inset, h - 1 - inset);
    assert_ne!(
        surface.get(corner.0, corner.1),
        Some(premul(palette.on_surface_muted)),
        "the line squares the plate's corner off"
    );
    assert!(plate_radius > 1, "the plate rounds its corners");
}

/// The wash each command lights up with on `theme`: its authored hue resolved
/// against the band it is seated in.
///
/// The kind-to-role mapping is restated here on purpose rather than borrowed
/// from the renderer. Asking the renderer which hue it uses would agree with
/// itself even if close had been wired to the green role; stating the intended
/// pairing independently is what makes the assertion mean anything.
fn command_wash(theme: &Theme, kind: WindowControlKind) -> Pixel {
    let palette = theme.palette();
    let hue = match kind {
        WindowControlKind::Close => palette.window_close,
        WindowControlKind::Minimize => palette.window_minimize,
        WindowControlKind::SizeToggle => palette.window_maximize,
        WindowControlKind::PutToBack => palette.window_put_to_back,
    };
    premul(hue.over(palette.title_band))
}

/// `kind`'s plate rendered in the state `prepare` leaves it in.
fn command_surface(
    theme: &Theme,
    kind: WindowControlKind,
    prepare: impl FnOnce(&mut WindowControl, Rect),
) -> Surface {
    let bounds = Rect::new(0, 0, 24, 24);
    let mut control = WindowControl::new(kind);
    prepare(&mut control, bounds);
    let mut surface = Surface::new(24, 24).expect("surface");
    control.render(&mut surface, bounds, Scale::ONE, theme, BandCorner::Square);
    surface
}

#[test]
fn a_hovered_command_lights_up_in_its_own_colour() {
    // Each command carries its own hue, so the pointer landing on one says
    // which of the four it is about to fire. The wash is authored translucent
    // and resolved against the title band, so the bar reads through it rather
    // than being covered by a block of colour.
    for theme in [Theme::dark(), Theme::light()] {
        for kind in CONTROL_ORDER {
            let resting = command_surface(&theme, kind, |_, _| {});
            assert!(
                !has_pixel(&resting, command_wash(&theme, kind)),
                "{}: a resting {kind:?} shows only its glyph on the bar's own surface",
                theme.name()
            );

            let hovered = command_surface(&theme, kind, |control, bounds| {
                control.on_pointer(&moved(12, 12), bounds, &mut sink());
            });
            assert!(
                has_pixel(&hovered, command_wash(&theme, kind)),
                "{}: the pointer lights {kind:?} in its own hue",
                theme.name()
            );

            // No other command's hue can be mistaken for this one's.
            for other in CONTROL_ORDER {
                if other != kind {
                    assert!(
                        !has_pixel(&hovered, command_wash(&theme, other)),
                        "{}: a hovered {kind:?} also wears {other:?}'s colour",
                        theme.name()
                    );
                }
            }
        }
    }
}

#[test]
fn a_hovered_command_lights_its_cell_corner_to_corner() {
    // The whole point of dropping the margins: the wash reaches the band's
    // edges. Sampling the four corners of an inner cell is the strongest
    // statement of that — an inset plate leaves every one of them bare.
    let theme = Theme::dark();
    let bar = TitleBar::new(furniture());
    let bounds = Rect::new(0, 0, 240, 28);
    let layout = bar.layout(bounds, Scale::ONE, &theme);
    // Close is an inner cell, so every corner of it is square and lit.
    let cell = layout.controls()[1].1;
    let mut control = WindowControl::new(WindowControlKind::Close);
    control.on_pointer(&moved(cell.left() + 1, cell.top() + 1), cell, &mut sink());

    let mut surface = Surface::new(bounds.width, bounds.height).expect("surface");
    control.render(&mut surface, cell, Scale::ONE, &theme, BandCorner::Square);
    let wash = command_wash(&theme, WindowControlKind::Close);
    for (x, y) in [
        (cell.left(), cell.top()),
        (cell.right() - 1, cell.top()),
        (cell.left(), cell.bottom() - 1),
        (cell.right() - 1, cell.bottom() - 1),
    ] {
        let at = surface.get(u32::try_from(x).unwrap(), u32::try_from(y).unwrap());
        assert_eq!(at, Some(wash), "({x}, {y}) is a corner the hover left bare");
    }
}

#[test]
fn the_hit_map_answers_for_every_pixel_of_a_cell() {
    // A cell that lights corner to corner has to be pressable corner to
    // corner, or the highlight promises a target the bar will not take.
    let theme = Theme::dark();
    let bar = TitleBar::new(furniture());
    let bounds = Rect::new(0, 0, 240, 28);
    let layout = bar.layout(bounds, Scale::ONE, &theme);
    for (kind, cell) in layout.controls().iter().copied() {
        for (x, y) in [
            (cell.left(), cell.top()),
            (cell.right() - 1, cell.top()),
            (cell.left(), cell.bottom() - 1),
            (cell.right() - 1, cell.bottom() - 1),
        ] {
            assert_eq!(
                bar.hit(bounds, Scale::ONE, &theme, Point::new(x, y)),
                TitleHit::Control(kind),
                "({x}, {y}) draws {kind:?} but does not hit it"
            );
        }
    }
}

#[test]
fn a_pressed_command_deepens_the_hue_it_hovered_to() {
    // Once the colour is on, the only step left is to deepen it — the same
    // press darkening every filled control takes.
    for theme in [Theme::dark(), Theme::light()] {
        let hovered = command_surface(&theme, WindowControlKind::Close, |control, bounds| {
            control.on_pointer(&moved(12, 12), bounds, &mut sink());
        });
        let pressed = command_surface(&theme, WindowControlKind::Close, |control, bounds| {
            control.on_pointer(&moved(12, 12), bounds, &mut sink());
            control.on_pointer(&PRESS, bounds, &mut sink());
        });
        let wash = command_wash(&theme, WindowControlKind::Close);
        assert!(has_pixel(&hovered, wash), "{}: hover", theme.name());
        assert!(
            !has_pixel(&pressed, wash),
            "{}: a press must not draw the hover wash unchanged",
            theme.name()
        );
        assert!(
            pressed.pixels().iter().any(|p| p.a > 0),
            "{}: a pressed command still draws a plate",
            theme.name()
        );
    }
}

#[test]
fn a_command_the_keyboard_merely_rests_on_stays_unwashed() {
    // The hue is the pointer's highlight; focus states itself on the ring
    // inside the plate, so a keyboard-focused command is not mistaken for the
    // one under the cursor.
    for theme in [Theme::dark(), Theme::light()] {
        let focused = command_surface(&theme, WindowControlKind::Close, |control, _| {
            control.set_focused(true);
        });
        assert!(
            !has_pixel(&focused, command_wash(&theme, WindowControlKind::Close)),
            "{}: keyboard focus lit the command's hue",
            theme.name()
        );
        assert!(
            has_pixel(&focused, premul(theme.palette().rim_active)),
            "{}: and the focus ring is what it draws instead",
            theme.name()
        );
    }
}

#[test]
fn a_command_states_itself_on_its_plate_and_never_on_an_edge() {
    // The bar's own surface runs right up to a command, so an edge of its own
    // would read as a line drawn round the window's corner rather than as
    // feedback on a button. Only the keyboard ring may carry the accent, and
    // it sits inside the plate.
    for theme in [Theme::dark(), Theme::light(), high_contrast()] {
        let palette = theme.palette();
        let bounds = Rect::new(0, 0, 24, 24);
        let edges = |control: &WindowControl, state: &str| {
            let mut surface = Surface::new(24, 24).expect("surface");
            control.render(&mut surface, bounds, Scale::ONE, &theme, BandCorner::Square);
            assert!(
                !has_pixel(&surface, premul(palette.rim_active)),
                "a {state} command draws the reactive rim"
            );
            assert!(
                !has_pixel(&surface, premul(palette.rim)),
                "a {state} command draws the quiet rim"
            );
        };

        let mut control = WindowControl::new(WindowControlKind::Close);
        edges(&control, "resting");
        control.on_pointer(&moved(12, 12), bounds, &mut sink());
        edges(&control, "hovered");
        control.on_pointer(&PRESS, bounds, &mut sink());
        edges(&control, "pressed");

        let mut focused = WindowControl::new(WindowControlKind::Close);
        focused.set_focused(true);
        let mut surface = Surface::new(24, 24).expect("surface");
        focused.render(&mut surface, bounds, Scale::ONE, &theme, BandCorner::Square);
        assert!(
            has_pixel(&surface, premul(palette.rim_active)),
            "the keyboard ring is the one accent mark a command wears"
        );
    }
}

#[test]
fn title_is_sanitised() {
    let mut bar = TitleBar::new(furniture());
    bar.set_title("a\tb\nc");
    assert_eq!(bar.title(), "a\u{fffd}b\u{fffd}c");
}

/// A character that draws nothing yet reorders or hides the text beside it
/// cannot make a title read as another: it shows as an escape, never as a gap
/// a real space would look the same as.
#[test]
fn a_title_cannot_hide_or_reorder_what_it_says() {
    let mut bar = TitleBar::new(furniture());
    bar.set_title("Desk\u{200b}top \u{202e}etomer");
    assert_eq!(bar.title(), "Desk\u{fffd}top \u{fffd}etomer");
    bar.set_app_name("Desk\u{2066}top");
    assert_eq!(bar.app_name(), "Desk\u{fffd}top");
    bar.set_title("Re\u{301}\u{301}sume\u{301}");
    assert_eq!(bar.title(), "Re\u{301}\u{fffd}sume\u{301}");
}

/// Laying a label out costs no more however long the text the bar is handed.
#[test]
fn a_title_is_kept_to_its_bound() {
    let mut bar = TitleBar::new(furniture());
    bar.set_title(&"\u{5b57}".repeat(4096));
    assert_eq!(bar.title().chars().count(), crate::window::MAX_LABEL_CHARS);
}

#[test]
fn press_on_drag_region_activates() {
    let theme = Theme::dark();
    let mut bar = TitleBar::new(furniture());
    let bounds = title_bounds();
    let drag = drag_point(&bar, &theme);
    assert_eq!(
        bar.on_pointer(
            &moved(drag.x, drag.y),
            bounds,
            Scale::ONE,
            &theme,
            &mut sink()
        ),
        None
    );
    assert_eq!(
        bar.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &mut sink()),
        Some(TitleBarEvent::Activate)
    );
}

#[test]
fn a_secondary_press_over_a_control_reports_the_alternate_and_leaves_the_bar_alone() {
    let theme = Theme::dark();
    let mut bar = TitleBar::new(furniture());
    let bounds = title_bounds();
    let close_rect = bar
        .layout(bounds, Scale::ONE, &theme)
        .controls()
        .iter()
        .find(|(k, _)| *k == WindowControlKind::Close)
        .expect("close")
        .1;
    let cx = close_rect.left() + half(close_rect.width);
    let cy = close_rect.top() + half(close_rect.height);
    let _ = bar.on_pointer(&moved(cx, cy), bounds, Scale::ONE, &theme, &mut sink());
    assert_eq!(
        bar.on_pointer(&SECONDARY_PRESS, bounds, Scale::ONE, &theme, &mut sink()),
        Some(TitleBarEvent::AlternateControl(WindowControlKind::Close))
    );
    // The bar never activates or drags from it, and the release is inert.
    assert_eq!(
        bar.on_pointer(&SECONDARY_RELEASE, bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
    assert_eq!(
        bar.on_pointer(&moved(cx + 40, cy), bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
    // Over the drag region a secondary press is unchanged: nothing at all.
    let drag = drag_point(&bar, &theme);
    let _ = bar.on_pointer(
        &moved(drag.x, drag.y),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    assert_eq!(
        bar.on_pointer(&SECONDARY_PRESS, bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
    // A primary press over the control still means the command.
    let _ = bar.on_pointer(&moved(cx, cy), bounds, Scale::ONE, &theme, &mut sink());
    let _ = bar.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &mut sink());
    assert_eq!(
        bar.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &mut sink()),
        Some(TitleBarEvent::Control(WindowControlKind::Close))
    );
}

#[test]
fn drag_begins_moves_and_ends() {
    let theme = Theme::dark();
    let mut bar = TitleBar::new(furniture());
    let bounds = title_bounds();
    let drag = drag_point(&bar, &theme);
    let _ = bar.on_pointer(
        &moved(drag.x, drag.y),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    let _ = bar.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &mut sink());
    assert_eq!(
        bar.on_pointer(
            &moved(drag.x + 20, drag.y),
            bounds,
            Scale::ONE,
            &theme,
            &mut sink()
        ),
        Some(TitleBarEvent::DragBegin)
    );
    assert_eq!(
        bar.on_pointer(
            &moved(drag.x + 40, drag.y),
            bounds,
            Scale::ONE,
            &theme,
            &mut sink()
        ),
        Some(TitleBarEvent::DragMoved {
            to: Point::new(drag.x + 40, drag.y)
        })
    );
    assert_eq!(
        bar.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &mut sink()),
        Some(TitleBarEvent::DragEnd)
    );
}

#[test]
fn press_over_control_routes_to_control_not_drag() {
    let theme = Theme::dark();
    let mut bar = TitleBar::new(furniture());
    let bounds = title_bounds();
    let close_rect = bar
        .layout(bounds, Scale::ONE, &theme)
        .controls()
        .iter()
        .find(|(k, _)| *k == WindowControlKind::Close)
        .expect("close")
        .1;
    let cx = close_rect.left() + half(close_rect.width);
    let cy = close_rect.top() + half(close_rect.height);
    assert_eq!(
        bar.on_pointer(&moved(cx, cy), bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
    // A press over the control must not activate/drag the title bar.
    assert_eq!(
        bar.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
    assert_eq!(
        bar.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &mut sink()),
        Some(TitleBarEvent::Control(WindowControlKind::Close))
    );
}

#[test]
fn hit_distinguishes_control_from_drag() {
    let theme = Theme::dark();
    let bar = TitleBar::new(furniture());
    let bounds = title_bounds();
    let close_rect = bar
        .layout(bounds, Scale::ONE, &theme)
        .controls()
        .iter()
        .find(|(k, _)| *k == WindowControlKind::Close)
        .expect("close")
        .1;
    let cx = close_rect.left() + half(close_rect.width);
    let cy = close_rect.top() + half(close_rect.height);
    assert_eq!(
        bar.hit(bounds, Scale::ONE, &theme, Point::new(cx, cy)),
        TitleHit::Control(WindowControlKind::Close)
    );
    assert_eq!(
        bar.hit(bounds, Scale::ONE, &theme, drag_point(&bar, &theme)),
        TitleHit::Drag
    );
}

/// A window supporting `kinds` alone of the commands it may do without.
fn supporting(kinds: &[WindowControlKind]) -> WindowFurnitureState {
    WindowFurnitureState {
        closes: kinds.contains(&WindowControlKind::Close),
        minimizes: kinds.contains(&WindowControlKind::Minimize),
        resizable: kinds.contains(&WindowControlKind::SizeToggle),
        ..furniture()
    }
}

/// A command its window does not support is not in the band: those left close
/// up into their corners, its room goes to the title, and a press there drags
/// the window. The narrowest band stays the one that seats every command.
#[test]
fn a_command_a_window_does_not_support_leaves_the_band_to_its_title() {
    use WindowControlKind::{Close, Minimize, PutToBack, SizeToggle};
    let theme = Theme::dark();
    let bounds = title_bounds();
    let long = "w".repeat(200);
    let laid_out = |furniture| {
        let mut bar = TitleBar::new(furniture);
        bar.set_title(&long);
        let layout = bar.layout(bounds, Scale::ONE, &theme);
        (bar, layout)
    };
    let (_, full) = laid_out(furniture());
    let cells: Vec<Rect> = full.controls().iter().map(|&(_, cell)| cell).collect();
    let floor = WindowFrame::new(furniture()).min_outer_size(Scale::ONE, &theme);
    for (supported, seated, freed) in [
        (
            [Minimize, SizeToggle].as_slice(),
            [(PutToBack, 0), (Minimize, 2), (SizeToggle, 3)].as_slice(),
            [1].as_slice(),
        ),
        (
            &[Close, SizeToggle],
            &[(PutToBack, 0), (Close, 1), (SizeToggle, 3)],
            &[2],
        ),
        (
            &[Close, Minimize],
            &[(PutToBack, 0), (Close, 1), (Minimize, 3)],
            &[2],
        ),
        (&[], &[(PutToBack, 0)], &[1, 2, 3]),
    ] {
        let (mut bar, layout) = laid_out(supporting(supported));
        let expected: Vec<_> = seated.iter().map(|&(kind, at)| (kind, cells[at])).collect();
        assert_eq!(layout.controls(), expected, "supporting {supported:?}");
        let room = u32::try_from(freed.len()).expect("small") * cells[0].width;
        assert_eq!(layout.title.width, full.title.width + room, "{supported:?}");
        assert_eq!(layout.drag.width, full.drag.width + room, "{supported:?}");
        for &at in freed {
            let (x, y) = (
                cells[at].left() + half(cells[at].width),
                cells[at].top() + half(cells[at].height),
            );
            assert_eq!(
                bar.hit(bounds, Scale::ONE, &theme, Point::new(x, y)),
                TitleHit::Drag
            );
            let mut feed =
                |event: &InputEvent| bar.on_pointer(event, bounds, Scale::ONE, &theme, &mut sink());
            assert_eq!(feed(&moved(x, y)), None);
            assert_eq!(feed(&PRESS), Some(TitleBarEvent::Activate));
            assert_eq!(feed(&RELEASE), None, "no command is asked for");
        }
        for kind in [PutToBack, Close, Minimize, SizeToggle] {
            let is_seated = seated.iter().any(|&(seated, _)| seated == kind);
            assert_eq!(bar.control(kind).is_some(), is_seated, "{kind:?}");
        }
        let frame = WindowFrame::new(supporting(supported));
        assert_eq!(frame.min_outer_size(Scale::ONE, &theme), floor);
        assert_eq!(frame.maximizes(), supported.contains(&SizeToggle));
    }
}

/// A band with a command taken out draws nothing where it was, and curves the
/// one left in the corner as it did the one before it.
#[test]
fn a_band_draws_only_the_commands_its_window_supports() {
    for theme in [Theme::dark(), Theme::light()] {
        let drawn = |bar: &TitleBar| {
            let mut surface =
                Surface::new(TITLE_BOUNDS.width, TITLE_BOUNDS.height).expect("surface");
            surface.fill(Color::from(theme.palette().surface_raised));
            bar.render(&mut surface, TITLE_BOUNDS, Scale::ONE, &theme, None);
            surface
        };
        let bare = drawn(&TitleBar::plate());
        let back_alone = drawn(&TitleBar::new(supporting(&[])));
        let cell = TITLE_BOUNDS.height;
        let alike = |left: &Surface, right: &Surface, columns: core::ops::Range<u32>| {
            columns
                .clone()
                .all(|x| (0..cell).all(|y| left.get(x, y) == right.get(x, y)))
        };
        assert!(alike(&back_alone, &bare, cell..TITLE_BOUNDS.width));
        assert!(!alike(&back_alone, &bare, 0..cell), "put-to-back is drawn");

        let corner = TITLE_BOUNDS.width - cell..TITLE_BOUNDS.width;
        let lit = |furniture| {
            let mut bar = TitleBar::new(furniture);
            let at = moved(half(2 * corner.start + cell), half(cell));
            let _ = bar.on_pointer(&at, TITLE_BOUNDS, Scale::ONE, &theme, &mut sink());
            drawn(&bar)
        };
        let (minimize, toggle) = (
            lit(supporting(&[WindowControlKind::Minimize])),
            lit(furniture()),
        );
        let last = TITLE_BOUNDS.width - 1;
        let ground = bare.get(last, 0);
        assert_eq!(minimize.get(last, 0), ground, "its corner follows the rim");
        assert_eq!(toggle.get(last, 0), ground);
        assert_ne!(minimize.get(last, cell - 1), ground, "and is lit below it");
    }
}

/// A command its window comes to support again is seated unlit, whatever was
/// over it as it went.
#[test]
fn a_command_a_window_supports_again_comes_back_at_rest() {
    let theme = Theme::dark();
    let bounds = title_bounds();
    let mut bar = TitleBar::new(furniture());
    let close = bar.layout(bounds, Scale::ONE, &theme).controls()[1].1;
    let over = moved(
        close.left() + half(close.width),
        close.top() + half(close.height),
    );
    let _ = bar.on_pointer(&over, bounds, Scale::ONE, &theme, &mut sink());
    let _ = bar.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &mut sink());
    let pressed = seated(&bar, WindowControlKind::Close).state().pointer;
    assert_eq!(pressed, PointerState::Pressed);

    bar.set_furniture(WindowFurnitureState {
        closes: false,
        ..furniture()
    });
    assert_eq!(
        bar.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &mut sink()),
        None,
        "a command gone as it is pressed asks nothing"
    );
    bar.set_furniture(furniture());
    assert_eq!(bar, TitleBar::new(furniture()));
}

#[test]
fn a_frame_without_a_title_band_is_its_rim_and_inset_alone() {
    // An inset wider than the rim, so the band's top reads as the inset.
    let base = Theme::dark();
    let mut metrics = *base.metrics();
    metrics.frame_inset = metrics.border_thickness * 3;
    let theme = Theme::new(
        base.id(),
        base.name(),
        base.appearance(),
        *base.palette(),
        metrics,
        *base.fonts(),
        base.cursors().clone(),
        base.motion(),
        base.density(),
        base.contrast(),
    );
    let mut frame = WindowFrame::new(furniture());
    frame.set_titled(false);
    let insets = frame.insets(Scale::ONE, &theme);
    assert_eq!(insets.top, insets.bottom, "no band above");
    let outer = Rect::new(30, 40, 300, 220);
    let layout = frame.layout(outer, Scale::ONE, &theme);
    assert_eq!(layout.title_bar.height, 0);
    let client = Rect::new(120, 90, 400, 300);
    assert_eq!(
        frame
            .layout(
                frame.outer_for_client(client, Scale::ONE, &theme),
                Scale::ONE,
                &theme
            )
            .client,
        client
    );
    let top = Point::new(outer.left() + 150, outer.top() + 1);
    assert!(
        !matches!(
            frame.hit(outer, Scale::ONE, &theme, top),
            FurniturePart::TitleBar | FurniturePart::WindowControl(_)
        ),
        "nothing to drag it by or press"
    );
    assert!(
        frame.min_outer_size(Scale::ONE, &theme).0
            < WindowFrame::new(furniture())
                .min_outer_size(Scale::ONE, &theme)
                .0,
        "nor commands to make room for"
    );
}

#[test]
fn an_attached_window_s_frame_is_its_rim_with_nothing_to_drag_press_or_resize() {
    let theme = Theme::dark();
    let frame = WindowFrame::attached();
    assert!(!frame.titled());
    assert!(!frame.maximizes());
    let insets = frame.insets(Scale::ONE, &theme);
    assert_eq!(
        (insets.top, insets.left, insets.right),
        (insets.bottom, insets.bottom, insets.bottom),
        "the same rim all round"
    );
    let outer = Rect::new(30, 40, 300, 220);
    assert_eq!(frame.grab_region(outer, Scale::ONE, &theme), None);
    for x in [outer.left(), outer.left() + 150, outer.right() - 1] {
        for y in [outer.top(), outer.top() + 1, outer.bottom() - 1] {
            assert!(
                matches!(
                    frame.hit(outer, Scale::ONE, &theme, Point::new(x, y)),
                    FurniturePart::Frame | FurniturePart::Client
                ),
                "({x}, {y}) is rim or client"
            );
        }
    }
}

#[test]
fn a_frame_at_the_edge_of_the_coordinate_space_lays_out_without_overflowing() {
    let theme = Theme::dark();
    let frame = WindowFrame::attached();
    let outer = Rect::new(i32::MAX, i32::MAX, 300, 220);
    let layout = frame.layout(outer, Scale::ONE, &theme);
    assert_eq!(layout.client.origin, outer.origin);
    let _ = frame.hit(outer, Scale::ONE, &theme, outer.origin);
    let client = Rect::new(i32::MIN + 1, i32::MIN + 1, 10, 10);
    assert_eq!(
        frame.outer_for_client(client, Scale::ONE, &theme).origin,
        Point::new(i32::MIN, i32::MIN)
    );
}

#[test]
fn size_toggle_shows_restore_when_maximized() {
    let mut furn = furniture();
    furn.size = WindowSizeState::Maximized;
    let bar = TitleBar::new(furn);
    assert_eq!(
        seated(&bar, WindowControlKind::SizeToggle).accessible_name(),
        "Restore"
    );
}

#[test]
fn keyboard_focus_navigates_and_activates() {
    let theme = Theme::dark();
    let mut bar = TitleBar::new(furniture());
    assert_eq!(
        bar.on_key(
            Key::Named(NamedKey::Right),
            TITLE_BOUNDS,
            Scale::ONE,
            &theme,
            &mut sink()
        ),
        None
    );
    assert!(
        bar.control(WindowControlKind::PutToBack)
            .expect("a window band seats every command")
            .state()
            .focus
            .focused
    );
    assert_eq!(
        bar.on_key(
            Key::Named(NamedKey::Enter),
            TITLE_BOUNDS,
            Scale::ONE,
            &theme,
            &mut sink()
        ),
        Some(TitleBarEvent::Control(WindowControlKind::PutToBack))
    );
}

/// The arrows step through the commands seated and round again, from the first
/// going right and the last going left.
#[test]
fn keyboard_focus_moves_among_the_commands_seated() {
    use WindowControlKind::{PutToBack, SizeToggle};
    let theme = Theme::dark();
    for (arrow, reached) in [
        (NamedKey::Right, [PutToBack, SizeToggle, PutToBack]),
        (NamedKey::Left, [SizeToggle, PutToBack, SizeToggle]),
    ] {
        let mut bar = TitleBar::new(supporting(&[SizeToggle]));
        for kind in reached {
            let key = Key::Named(arrow);
            assert_eq!(
                bar.on_key(key, TITLE_BOUNDS, Scale::ONE, &theme, &mut sink()),
                None
            );
            let focused = |kind| seated(&bar, kind).state().focus.focused;
            assert!(focused(kind), "{arrow:?} reaches {kind:?}");
            assert_eq!(
                u8::from(focused(PutToBack)) + u8::from(focused(SizeToggle)),
                1
            );
        }
    }
}

#[test]
fn a_focus_move_reports_the_two_controls_it_touches() {
    // The ring leaves one control and lands on another. Repainting the strip
    // between them would drop every frost above the title band for nothing, so
    // the bar reports exactly the two rects and never its own bounds.
    let theme = Theme::dark();
    let mut bar = TitleBar::new(furniture());
    let layout = bar.layout(TITLE_BOUNDS, Scale::ONE, &theme);
    let rect_of = |kind: WindowControlKind| {
        layout
            .controls()
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, r)| *r)
            .expect("every command is laid out")
    };

    let arrive = |bar: &mut TitleBar, damage: &mut Region| {
        bar.on_key(
            Key::Named(NamedKey::Right),
            TITLE_BOUNDS,
            Scale::ONE,
            &theme,
            damage,
        )
    };

    let mut damage = sink();
    assert_eq!(arrive(&mut bar, &mut damage), None);
    assert_eq!(
        damage.rects(),
        [rect_of(WindowControlKind::PutToBack)],
        "the first step only lights the control it lands on"
    );

    let mut damage = sink();
    assert_eq!(arrive(&mut bar, &mut damage), None);
    for rect in [
        rect_of(WindowControlKind::PutToBack),
        rect_of(WindowControlKind::Close),
    ] {
        assert!(
            damage
                .rects()
                .iter()
                .any(|reported| reported.contains(rect.origin)),
            "the control at {rect:?} the ring moved between must be repainted"
        );
    }
    assert!(
        damage.bounds().width < TITLE_BOUNDS.width,
        "a focus move must not report the whole bar"
    );
}

#[test]
fn a_key_the_bar_ignores_reports_nothing() {
    let theme = Theme::dark();
    let mut bar = TitleBar::new(furniture());
    let mut damage = sink();
    assert_eq!(
        bar.on_key(
            Key::Char('x'),
            TITLE_BOUNDS,
            Scale::ONE,
            &theme,
            &mut damage
        ),
        None
    );
    assert!(damage.is_empty());
}

#[test]
fn inactive_title_bar_reads_quieter() {
    let theme = Theme::dark();
    let mut active = TitleBar::new(furniture());
    active.set_title("Report");
    let mut inactive_furn = furniture();
    inactive_furn.activation = WindowActivationState::Inactive;
    let mut inactive = TitleBar::new(inactive_furn);
    inactive.set_title("Report");
    let mut a = Surface::new(300, 28).expect("surface");
    let mut b = Surface::new(300, 28).expect("surface");
    active.render(&mut a, title_bounds(), Scale::ONE, &theme, None);
    inactive.render(&mut b, title_bounds(), Scale::ONE, &theme, None);
    assert_ne!(a.pixels(), b.pixels());
}

/// A bar with no identity reserves nothing: its title is the whole group, and
/// it draws exactly what it drew before identities existed.
#[test]
fn a_bar_without_an_identity_leads_with_its_title_alone() {
    let theme = Theme::dark();
    let bounds = title_bounds();
    let gap = metric(theme.metrics().control_gap);
    let mut bar = TitleBar::new(furniture());
    bar.set_title("Report");
    let layout = bar.layout(bounds, Scale::ONE, &theme);
    assert_eq!(bar.identity(), None);
    assert_eq!(layout.icon, Rect::EMPTY);
    assert_eq!(layout.title.height, bounds.height);
    assert_eq!(
        layout.title.left(),
        layout.controls()[1].1.right() + gap,
        "the text takes the leading edge the slot would have had"
    );
}

/// An identity leads the group with a square slot and the title text follows
/// it; the slot is the side the owner is told to rasterise at.
#[test]
fn an_identity_leads_the_group_and_the_title_follows_it() {
    let theme = Theme::dark();
    let bounds = title_bounds();
    let mut plain = TitleBar::new(furniture());
    plain.set_title("Report");
    let mut identified = TitleBar::new(furniture());
    identified.set_title("Report");
    identified.set_identity(Some(IconKind::AppBundle));
    assert_eq!(identified.identity(), Some(IconKind::AppBundle));

    let bare = plain.layout(bounds, Scale::ONE, &theme);
    let with = identified.layout(bounds, Scale::ONE, &theme);
    let side = TitleBar::icon_side(TitleBarCommands::Window, bounds, Scale::ONE, &theme);
    assert!(side > 0, "the band is tall enough for a slot");
    assert_eq!(with.icon.width, side);
    assert_eq!(with.icon.height, side);
    assert!(
        with.title.left() > with.icon.right(),
        "the text starts past the slot"
    );
    assert_eq!(
        with.title.width, bare.title.width,
        "the same title draws at the same width either way"
    );
    assert_eq!(
        with.icon.left(),
        bare.title.left(),
        "the slot takes the leading edge the bare title had"
    );
    assert!(
        with.title.left() > bare.title.left(),
        "and pushes the text along by the slot and its gap"
    );
    // The slot never reaches a control.
    for (_, rect) in with.controls() {
        assert!(with.icon.intersection(rect).is_empty());
    }
    // The icon is inert: the point over it still drags the window.
    let over = Point::new(with.icon.left() + 1, with.icon.top() + 1);
    assert_eq!(
        identified.hit(bounds, Scale::ONE, &theme, over),
        TitleHit::Drag
    );
}

/// An identity draws: the owner's artwork when it has some, the built-in
/// class glyph when it does not — never a blank slot.
#[test]
fn an_identity_draws_its_artwork_and_falls_back_to_the_glyph() {
    let theme = Theme::dark();
    let bounds = title_bounds();
    let paint = |bar: &TitleBar, artwork: Option<&Surface>| {
        let mut surface = Surface::new(300, 28).expect("surface");
        bar.render(
            &mut surface,
            bounds,
            Scale::ONE,
            &theme,
            artwork.map(IconPicture::coloured),
        );
        surface
    };
    let mut bar = TitleBar::new(furniture());
    bar.set_title("Report");
    let bare = paint(&bar, None);

    bar.set_identity(Some(IconKind::AppBundle));
    let glyph = paint(&bar, None);
    assert_ne!(
        bare.pixels(),
        glyph.pixels(),
        "the built-in glyph fills the slot"
    );

    let side = TitleBar::icon_side(TitleBarCommands::Window, bounds, Scale::ONE, &theme);
    let mut art = Surface::new(side, side).expect("artwork");
    art.fill_rect(0, 0, side, side, Color::from(theme.palette().accent));
    let drawn = paint(&bar, Some(&art));
    assert_ne!(
        glyph.pixels(),
        drawn.pixels(),
        "the owner's artwork replaces the glyph"
    );
    // The artwork is desaturated by activation, so its ink is the accent
    // pulled toward its own luminance rather than the accent itself.
    assert!(has_pixel(
        &drawn,
        premul(theme.palette().accent).desaturate(IDENTITY_SATURATION_ACTIVE)
    ));

    // Artwork offered to a bar with no identity is ignored.
    bar.set_identity(None);
    assert_eq!(paint(&bar, Some(&art)).pixels(), bare.pixels());
}

/// Colour on the identity icon says "this is the window in hand": an active
/// window's artwork is drawn a shade off full colour and an inactive one's
/// fully grey, so a glance finds the focused window by its one coloured icon.
#[test]
fn the_identity_artwork_desaturates_with_the_frame() {
    let theme = Theme::dark();
    let bounds = title_bounds();
    let ink = Rgba::new(0xd0, 0x20, 0x20, 0xff);
    let mut bar = TitleBar::new(furniture());
    bar.set_identity(Some(IconKind::AppBundle));
    bar.set_title("Report");
    let side = TitleBar::icon_side(TitleBarCommands::Window, bounds, Scale::ONE, &theme);
    assert!(side > 0, "the band is tall enough for a slot");
    let mut art = Surface::new(side, side).expect("artwork");
    art.fill_rect(0, 0, side, side, Color::from(ink));

    let paint = |activation: WindowActivationState| {
        let mut state = furniture();
        state.activation = activation;
        let mut bar = TitleBar::new(state);
        bar.set_identity(Some(IconKind::AppBundle));
        bar.set_title("Report");
        let mut surface = Surface::new(bounds.width, bounds.height).expect("surface");
        bar.render(
            &mut surface,
            bounds,
            Scale::ONE,
            &theme,
            Some(IconPicture::coloured(&art)),
        );
        surface
    };

    let active = paint(WindowActivationState::Active);
    assert!(
        !has_pixel(&active, premul(ink)),
        "an active window's icon is still a shade off full colour"
    );
    assert!(
        has_pixel(&active, premul(ink).desaturate(IDENTITY_SATURATION_ACTIVE)),
        "…but keeps nearly all of it"
    );

    let inactive = paint(WindowActivationState::Inactive);
    let grey = premul(ink).desaturate(IDENTITY_SATURATION_INACTIVE);
    assert!(grey.r == grey.g && grey.g == grey.b, "{grey:?} is not grey");
    let slot = bar.layout(bounds, Scale::ONE, &theme).icon;
    for y in slot.top()..slot.bottom() {
        for x in slot.left()..slot.right() {
            let at = |v: i32| u32::try_from(v).expect("an on-surface coordinate");
            assert_eq!(
                inactive.get(at(x), at(y)),
                Some(grey),
                "colour survives at ({x}, {y}) on an unfocused window"
            );
        }
    }
}

/// A title too wide for its region ends in the shared elision mark rather
/// than being cut mid-glyph, because titles carry paths.
#[test]
fn an_over_wide_title_ends_in_the_shared_mark() {
    let theme = Theme::dark();
    // A band only wide enough for the controls and a sliver of text.
    let bounds = Rect::new(0, 0, 300, 28);
    let mut bar = TitleBar::new(furniture());
    bar.set_title("/Users/root/Documents/Projects/tairix/lib/controls/src/window.rs");
    let mut long = Surface::new(300, 28).expect("surface");
    bar.render(&mut long, bounds, Scale::ONE, &theme, None);

    let font = crate::paint::role_font(&theme, Scale::ONE, TextRole::WindowTitle);
    let width = bar.layout(bounds, Scale::ONE, &theme).title.width;
    let (fitted, marked) = font.elide_to_width(bar.title(), width);
    assert!(marked, "the title does not fit, so it is marked");
    assert!(fitted.len() < bar.title().len());

    // The mark is drawn: the same text without it paints different pixels.
    let mut cut = Surface::new(300, 28).expect("surface");
    let mut short = TitleBar::new(furniture());
    short.set_title(fitted);
    short.render(&mut cut, bounds, Scale::ONE, &theme, None);
    assert_ne!(long.pixels(), cut.pixels());
}

// --- WindowFrame ----------------------------------------------------------

fn frame_bounds() -> Rect {
    Rect::new(0, 0, 300, 240)
}

#[test]
fn frame_client_sits_below_title_bar() {
    let theme = Theme::dark();
    let frame = WindowFrame::new(furniture());
    let layout = frame.layout(frame_bounds(), Scale::ONE, &theme);
    assert_eq!(layout.client.top(), layout.title_bar.bottom());
    assert!(layout.client.intersection(&layout.title_bar).is_empty());
}

#[test]
fn hit_map_separates_the_client_interior_from_furniture() {
    let theme = Theme::dark();
    let frame = WindowFrame::new(furniture());
    let bounds = frame_bounds();
    let client = frame.layout(bounds, Scale::ONE, &theme).client;
    // The centre, clear of the resize zone that overlaps the client's own
    // outer pixels.
    let inside = Point::new(
        client.left() + half(client.width),
        client.top() + half(client.height),
    );
    assert_eq!(
        frame.hit(bounds, Scale::ONE, &theme, inside),
        FurniturePart::Client
    );
    let band = frame.layout(bounds, Scale::ONE, &theme).title_bar;
    let on_band = Point::new(
        i32::midpoint(band.left(), band.right()),
        i32::midpoint(band.top(), band.bottom()),
    );
    assert_eq!(
        frame.hit(bounds, Scale::ONE, &theme, on_band),
        FurniturePart::TitleBar
    );
    assert_eq!(
        frame.hit(bounds, Scale::ONE, &theme, Point::new(400, 400)),
        FurniturePart::Outside
    );
}

#[test]
fn hit_map_finds_window_control() {
    let theme = Theme::dark();
    let frame = WindowFrame::new(furniture());
    let bounds = frame_bounds();
    let title_bar = frame.layout(bounds, Scale::ONE, &theme).title_bar;
    let close_rect = frame
        .title_bar()
        .layout(title_bar, Scale::ONE, &theme)
        .controls()
        .iter()
        .find(|(k, _)| *k == WindowControlKind::Close)
        .expect("close")
        .1;
    let cx = close_rect.left() + half(close_rect.width);
    let cy = close_rect.top() + half(close_rect.height);
    assert_eq!(
        frame.hit(bounds, Scale::ONE, &theme, Point::new(cx, cy)),
        FurniturePart::WindowControl(WindowControlKind::Close)
    );
}

#[test]
fn activation_does_not_move_client() {
    let theme = Theme::dark();
    let bounds = frame_bounds();
    let mut frame = WindowFrame::new(furniture());
    let active_client = frame.layout(bounds, Scale::ONE, &theme).client;
    let mut inactive = furniture();
    inactive.activation = WindowActivationState::Inactive;
    frame.set_furniture(inactive);
    let inactive_client = frame.layout(bounds, Scale::ONE, &theme).client;
    assert_eq!(active_client, inactive_client);
}

#[test]
fn resize_edges_only_when_resizable() {
    let theme = Theme::dark();
    let bounds = frame_bounds();
    let resizable = WindowFrame::new(furniture());
    let fixed = WindowFrame::new(fixed_size_furniture());
    // Both lay the client out identically, so a single point tells the two hit
    // maps apart: it resizes one window and is inert furniture on the other.
    let client = resizable.layout(bounds, Scale::ONE, &theme).client;
    assert_eq!(client, fixed.layout(bounds, Scale::ONE, &theme).client);
    // Mid-span along the bottom, clear of both corner zones.
    let below = Point::new(client.left() + half(client.width), client.bottom());
    assert_eq!(
        resizable.hit(bounds, Scale::ONE, &theme, below),
        FurniturePart::ResizeEdge(ResizeEdge::Bottom)
    );
    assert_eq!(
        fixed.hit(bounds, Scale::ONE, &theme, below),
        FurniturePart::Frame
    );
}

#[test]
fn a_resizable_window_gives_up_no_client_space() {
    // The complaint this answered: a resizable window widened its left, right,
    // and bottom furniture to the grabber extent, so its content sat visibly
    // inside a fixed-size window's. Both now pay the plain frame inset.
    let bounds = frame_bounds();
    let resizable = WindowFrame::new(furniture());
    let fixed = WindowFrame::new(fixed_size_furniture());
    for theme in [Theme::dark(), Theme::light(), high_contrast()] {
        for scale in [Scale::ONE, Scale::from_percent(200).expect("scale")] {
            let insets = resizable.insets(scale, &theme);
            assert_eq!(
                insets,
                fixed.insets(scale, &theme),
                "a resize affordance must cost no drawn space"
            );
            assert_eq!(
                resizable.layout(bounds, scale, &theme).client,
                fixed.layout(bounds, scale, &theme).client
            );
            let metrics = theme.metrics();
            let border = scale.scale_length(metrics.border_thickness).max(1);
            let rim = scale.scale_length(metrics.frame_inset).max(border);
            assert_eq!(insets.left, rim);
            assert_eq!(insets.right, rim);
            assert_eq!(insets.bottom, rim);
            assert!(
                rim < scale.scale_length(metrics.resize_grabber_extent),
                "the band must be the thin rim, never the grabber extent"
            );
        }
    }
}

#[test]
fn the_resize_band_straddles_the_edge_and_costs_the_client_only_its_inner_half() {
    // The invisible border: the band is centred on the outer edge, so its
    // inner half lies over the thin frame rim and then the client's own
    // outermost columns, its outer half reaches out past the window, and the
    // next column inward of either belongs to the app.
    let theme = Theme::dark();
    let bounds = frame_bounds();
    let frame = WindowFrame::new(furniture());
    let client = frame.layout(bounds, Scale::ONE, &theme).client;
    let reach = GrabReach::of(Scale::ONE, &theme);
    let inward = i32::try_from(GrabReach::inward(reach.edge)).expect("inward");
    let outward = i32::try_from(GrabReach::outward(reach.edge)).expect("outward");
    let band = client.left() - bounds.left();
    let overlap = inward - band;
    assert!(overlap > 0, "an invisible border needs some depth");
    assert!(
        inward < i32::try_from(reach.edge).expect("band"),
        "centring the band is what gives the client back the other half"
    );
    let y = client.top() + half(client.height);
    let hit = |x: i32| frame.hit(bounds, Scale::ONE, &theme, Point::new(x, y));
    for step in 0..overlap {
        assert_eq!(
            hit(client.left() + step),
            FurniturePart::ResizeEdge(ResizeEdge::Left),
            "client column {step} in from the left must still resize"
        );
    }
    assert_eq!(
        hit(client.left() + overlap),
        FurniturePart::Client,
        "one column further in belongs to the app"
    );
    for step in 1..=outward {
        assert_eq!(
            hit(bounds.left() - step),
            FurniturePart::ResizeEdge(ResizeEdge::Left),
            "column {step} out from the left edge must resize"
        );
    }
    assert_eq!(
        hit(bounds.left() - outward - 1),
        FurniturePart::Outside,
        "one column further out is clear of the band"
    );
}

#[test]
fn a_corner_grabs_further_than_the_edges_that_form_it() {
    // The complaint this answered: the diagonal corners were as thin as the
    // edges, so the zone that resizes both axes at once was the hardest thing
    // on the frame to hit.
    let theme = Theme::dark();
    let bounds = frame_bounds();
    let frame = WindowFrame::new(furniture());
    let reach = GrabReach::of(Scale::ONE, &theme);
    assert!(
        reach.corner > reach.edge,
        "a corner must be easier to hit than an edge"
    );
    let hit = |x: i32, y: i32| frame.hit(bounds, Scale::ONE, &theme, Point::new(x, y));
    // The inward halves: what each band costs the client, which is where the
    // corner-beats-edge rule is observable against the app's own pixels.
    let corner = i32::try_from(GrabReach::inward(reach.corner)).expect("corner");
    let edge = i32::try_from(GrabReach::inward(reach.edge)).expect("edge");

    // Along the bottom, out past the edge reach but inside the corner reach:
    // both bottom corners still answer as corners.
    let inset = corner - 1;
    assert!(
        inset > edge,
        "the corner zone must reach past the edge zone"
    );
    assert_eq!(
        hit(bounds.left() + inset, bounds.bottom() - inset),
        FurniturePart::ResizeEdge(ResizeEdge::BottomLeft)
    );
    assert_eq!(
        hit(bounds.right() - 1 - inset, bounds.bottom() - inset),
        FurniturePart::ResizeEdge(ResizeEdge::BottomRight)
    );
    // One pixel further in on both axes and the corner is behind us: the
    // point is clear of every edge and belongs to the app.
    assert_eq!(
        hit(bounds.left() + corner, bounds.bottom() - 1 - corner),
        FurniturePart::Client
    );
    // The corner reach does *not* widen the edges it meets: a point that far
    // in from the left, at mid-height, is the app's.
    let mid_y = i32::midpoint(bounds.top(), bounds.bottom());
    assert_eq!(hit(bounds.left() + edge, mid_y), FurniturePart::Client);
}

#[test]
fn a_scaled_frame_grabs_by_the_scaled_reach() {
    let theme = Theme::dark();
    let scale = Scale::from_percent(200).expect("scale");
    let one = GrabReach::of(Scale::ONE, &theme);
    let two = GrabReach::of(scale, &theme);
    assert_eq!(two.edge, one.edge * 2);
    assert_eq!(two.corner, one.corner * 2);
    // The zones are physical pixels, so a doubled-density frame grabs by twice
    // as many of them and covers the same apparent distance.
    let bounds = frame_bounds();
    let frame = WindowFrame::new(furniture());
    let deep = i32::try_from(GrabReach::inward(one.edge)).expect("reach");
    let mid_y = i32::midpoint(bounds.top(), bounds.bottom());
    assert_eq!(
        frame.hit(
            bounds,
            scale,
            &theme,
            Point::new(bounds.left() + deep, mid_y)
        ),
        FurniturePart::ResizeEdge(ResizeEdge::Left),
        "a column the reference density had released is still the border at 200%"
    );
}

/// The side bands start at the title bar's foot on *both* sides of the edge:
/// a window is dragged from its title bar far more often than it is resized
/// from the sliver beside one, and the outward half must not quietly claim a
/// column beside a band it does not reach on the inside. Only the top corner
/// reaches down beside the bar, as far as it reaches in.
#[test]
fn a_side_band_starts_below_the_title_bar_outside_the_window_too() {
    let theme = Theme::dark();
    let bounds = frame_bounds();
    let frame = WindowFrame::new(furniture());
    let layout = frame.layout(bounds, Scale::ONE, &theme);
    let reach = GrabReach::of(Scale::ONE, &theme);
    let outward = i32::try_from(GrabReach::outward(reach.edge)).expect("outward");
    let corner_out = i32::try_from(GrabReach::outward(reach.corner)).expect("corner");
    let corner_in = i32::try_from(GrabReach::inward(reach.corner)).expect("corner");
    let hit = |x: i32, y: i32| frame.hit(bounds, Scale::ONE, &theme, Point::new(x, y));
    let beside = bounds.left() - 1;
    assert!(outward >= 1, "there is an outward half to test");
    assert!(
        bounds.top() + corner_in < layout.title_bar.bottom(),
        "the corner stops short of the bar's foot"
    );

    assert_eq!(
        hit(beside, layout.title_bar.top()),
        FurniturePart::ResizeEdge(ResizeEdge::TopLeft),
        "the top corner reaches down beside the bar"
    );
    assert_eq!(
        hit(beside, bounds.top() + corner_in),
        FurniturePart::Outside,
        "beside the title bar below the corner is not a resize edge"
    );
    assert_eq!(
        hit(beside, layout.title_bar.bottom()),
        FurniturePart::ResizeEdge(ResizeEdge::Left),
        "the band begins where the title bar ends"
    );
    // Walking down the outward column past the window's foot: the corner band
    // takes over — it is the wider of the two and legitimately reaches
    // further out — and past that nothing claims the point.
    assert_eq!(
        hit(beside, bounds.bottom() + outward),
        FurniturePart::ResizeEdge(ResizeEdge::BottomLeft)
    );
    assert_eq!(
        hit(beside, bounds.bottom() + corner_out),
        FurniturePart::Outside,
        "and no band reaches below the corner's own outward half"
    );
}

/// The grab region contains every point [`WindowFrame::hit`] hands to a
/// resize gesture, the outward halves included, and a fixed-size window
/// offers none.
///
/// The defect this closes: the window manager armed the gesture against the
/// window rectangle, which excludes the outward half of every band by
/// construction — so half of each edge showed a resize cursor and then
/// refused to drag. The region is the gesture's; `hit` stays the gate.
#[test]
fn the_grab_region_holds_every_point_a_band_claims() {
    let theme = Theme::dark();
    let bounds = frame_bounds();
    let frame = WindowFrame::new(furniture());
    let region = frame
        .grab_region(bounds, Scale::ONE, &theme)
        .expect("a resizable frame offers a grab region");
    let reach = GrabReach::of(Scale::ONE, &theme);
    let corner_out = i32::try_from(GrabReach::outward(reach.corner)).expect("corner");

    // Every point of the outward columns and rows a band can claim, sampled
    // one pixel apart, is inside the region — with a margin past it, so a
    // band that reached further would be caught too.
    let mut above = false;
    for x in bounds.left() - corner_out - 2..bounds.right() + corner_out + 2 {
        for y in bounds.top() - corner_out - 2..bounds.bottom() + corner_out + 2 {
            let at = Point::new(x, y);
            if matches!(
                frame.hit(bounds, Scale::ONE, &theme, at),
                FurniturePart::ResizeEdge(_)
            ) {
                assert!(region.contains(at), "{at:?} is claimed but out of reach");
                above |= y < bounds.top();
            }
        }
    }

    assert!(above, "the top bands reach above the window");
    assert!(
        region.contains(Point::new(bounds.left(), bounds.top())),
        "and the window's own pixels are inside it too"
    );
    assert!(
        WindowFrame::new(WindowFurnitureState {
            resizable: false,
            ..furniture()
        })
        .grab_region(bounds, Scale::ONE, &theme)
        .is_none(),
        "a fixed-size window has no band to grab"
    );
}

/// A fixed-size window has no band at all, so it claims nothing outside
/// itself and cannot be dragged larger from beside its own edge.
#[test]
fn a_fixed_window_claims_nothing_outside_itself() {
    let theme = Theme::dark();
    let bounds = frame_bounds();
    let fixed = WindowFrame::new(WindowFurnitureState {
        resizable: false,
        ..furniture()
    });
    let mid_y = i32::midpoint(bounds.top(), bounds.bottom());
    for at in [
        Point::new(bounds.left() - 1, mid_y),
        Point::new(bounds.right(), mid_y),
        Point::new(
            i32::midpoint(bounds.left(), bounds.right()),
            bounds.bottom(),
        ),
    ] {
        assert_eq!(
            fixed.hit(bounds, Scale::ONE, &theme, at),
            FurniturePart::Outside
        );
    }
}

/// A one-pixel band cannot be halved, so the whole of it stays on the
/// window's own outermost pixel: the split gives the odd pixel inward, which
/// is what keeps a degenerate theme from having no grabbable edge at all.
#[test]
fn a_one_pixel_band_sits_entirely_on_the_windows_own_edge() {
    assert_eq!(GrabReach::outward(1), 0);
    assert_eq!(GrabReach::inward(1), 1);

    let base = Theme::dark();
    let mut metrics = *base.metrics();
    metrics.resize_edge_grab = 1;
    metrics.resize_corner_grab = 1;
    let theme = Theme::new(
        base.id(),
        "Test One Pixel Band",
        base.appearance(),
        *base.palette(),
        metrics,
        *base.fonts(),
        base.cursors().clone(),
        base.motion(),
        base.density(),
        base.contrast(),
    );
    let bounds = frame_bounds();
    let frame = WindowFrame::new(furniture());
    let mid_y = i32::midpoint(bounds.top(), bounds.bottom());
    let hit = |x: i32| frame.hit(bounds, Scale::ONE, &theme, Point::new(x, mid_y));
    assert_eq!(
        hit(bounds.left()),
        FurniturePart::ResizeEdge(ResizeEdge::Left)
    );
    assert_eq!(hit(bounds.left() - 1), FurniturePart::Outside);
}

#[test]
fn a_corner_reach_below_the_edge_reach_is_clamped_up() {
    // A theme that named a corner narrower than an edge would leave the very
    // corner classifying as a plain edge; the reach refuses to go there.
    let base = Theme::dark();
    let mut metrics = *base.metrics();
    metrics.resize_edge_grab = 12;
    metrics.resize_corner_grab = 3;
    let theme = Theme::new(
        base.id(),
        "Test Narrow Corner",
        base.appearance(),
        *base.palette(),
        metrics,
        *base.fonts(),
        base.cursors().clone(),
        base.motion(),
        base.density(),
        base.contrast(),
    );
    let reach = GrabReach::of(Scale::ONE, &theme);
    assert_eq!(reach.edge, 12);
    assert_eq!(reach.corner, 12);
    let bounds = frame_bounds();
    let frame = WindowFrame::new(furniture());
    assert_eq!(
        frame.hit(
            bounds,
            Scale::ONE,
            &theme,
            Point::new(bounds.left(), bounds.bottom() - 1)
        ),
        FurniturePart::ResizeEdge(ResizeEdge::BottomLeft)
    );
}

#[test]
fn every_resize_edge_resolves_from_the_band_and_the_client_overlap() {
    let theme = Theme::dark();
    let bounds = frame_bounds();
    let frame = WindowFrame::new(furniture());
    let client = frame.layout(bounds, Scale::ONE, &theme).client;
    let mid_x = client.left() + half(client.width);
    let mid_y = client.top() + half(client.height);
    let hit = |x: i32, y: i32| frame.hit(bounds, Scale::ONE, &theme, Point::new(x, y));

    // Inside the client, on its outermost pixel of each edge and corner.
    assert_eq!(
        hit(client.left(), mid_y),
        FurniturePart::ResizeEdge(ResizeEdge::Left)
    );
    assert_eq!(
        hit(client.right() - 1, mid_y),
        FurniturePart::ResizeEdge(ResizeEdge::Right)
    );
    assert_eq!(
        hit(mid_x, client.bottom() - 1),
        FurniturePart::ResizeEdge(ResizeEdge::Bottom)
    );
    assert_eq!(
        hit(client.left(), client.bottom() - 1),
        FurniturePart::ResizeEdge(ResizeEdge::BottomLeft)
    );
    assert_eq!(
        hit(client.right() - 1, client.bottom() - 1),
        FurniturePart::ResizeEdge(ResizeEdge::BottomRight)
    );

    // The thin band just outside the client answers the same way, so the two
    // branches of the hit map cannot disagree about an edge.
    assert_eq!(
        hit(bounds.left(), mid_y),
        FurniturePart::ResizeEdge(ResizeEdge::Left)
    );
    assert_eq!(
        hit(bounds.right() - 1, mid_y),
        FurniturePart::ResizeEdge(ResizeEdge::Right)
    );
    assert_eq!(
        hit(mid_x, bounds.bottom() - 1),
        FurniturePart::ResizeEdge(ResizeEdge::Bottom)
    );
    assert_eq!(
        hit(bounds.left(), bounds.bottom() - 1),
        FurniturePart::ResizeEdge(ResizeEdge::BottomLeft)
    );
    assert_eq!(
        hit(bounds.right() - 1, bounds.bottom() - 1),
        FurniturePart::ResizeEdge(ResizeEdge::BottomRight)
    );

    // The top band takes the rim above the title bar and the band's outward
    // half; the title bar keeps every row of its own, so the drag surface
    // starts one rim below the edge exactly as it did.
    let border = i32::try_from(
        Scale::ONE
            .scale_length(theme.metrics().border_thickness)
            .max(1),
    )
    .expect("border");
    // Taken from the laid-out drag span rather than a guessed offset: the
    // command cells are as wide as the band is tall, so a fixed column that
    // once cleared them would now land inside one.
    let band = frame.layout(bounds, Scale::ONE, &theme).title_bar;
    let drag = frame.title_bar().layout(band, Scale::ONE, &theme).drag;
    assert!(drag.width > 0, "the band is wide enough to drag by");
    let drag_x = i32::midpoint(drag.left(), drag.right());
    for (x, y, edge) in [
        (drag_x, bounds.top(), ResizeEdge::Top),
        (drag_x, bounds.top() - 1, ResizeEdge::Top),
        (bounds.left(), bounds.top(), ResizeEdge::TopLeft),
        (bounds.left() - 1, bounds.top() - 1, ResizeEdge::TopLeft),
        (bounds.right() - 1, bounds.top(), ResizeEdge::TopRight),
        (bounds.right(), bounds.top() - 1, ResizeEdge::TopRight),
    ] {
        assert_eq!(hit(x, y), FurniturePart::ResizeEdge(edge), "({x}, {y})");
    }
    assert_eq!(hit(drag_x, bounds.top() + border), FurniturePart::TitleBar);
}

/// A command sits flush in each corner of the title bar, inside the reach of
/// the top corner band: the command wins every pixel it is drawn over, so
/// reaching for a corner can never close or maximize a window instead.
#[test]
fn a_command_in_a_title_bar_corner_is_never_a_resize_corner() {
    let theme = Theme::dark();
    let bounds = frame_bounds();
    let frame = WindowFrame::new(furniture());
    let band = frame.layout(bounds, Scale::ONE, &theme).title_bar;
    let layout = frame.title_bar().layout(band, Scale::ONE, &theme);
    let reach = GrabReach::of(Scale::ONE, &theme);
    let corner_in = i32::try_from(GrabReach::inward(reach.corner)).expect("corner");
    let hit = |x: i32, y: i32| frame.hit(bounds, Scale::ONE, &theme, Point::new(x, y));
    let mut seen = 0;
    for &(kind, cell) in layout.controls() {
        for y in band.top()..bounds.top() + corner_in {
            for x in cell.left()..cell.right() {
                let near_corner = x < bounds.left() + corner_in || x >= bounds.right() - corner_in;
                if near_corner {
                    assert_eq!(hit(x, y), FurniturePart::WindowControl(kind), "({x}, {y})");
                    seen += 1;
                }
            }
        }
    }
    assert!(seen > 0, "the corner reach overlaps a command");
}

#[test]
fn a_fixed_size_window_reports_no_resize_edge_anywhere() {
    let theme = Theme::dark();
    let bounds = frame_bounds();
    let frame = WindowFrame::new(fixed_size_furniture());
    for y in bounds.top()..bounds.bottom() {
        for x in bounds.left()..bounds.right() {
            let part = frame.hit(bounds, Scale::ONE, &theme, Point::new(x, y));
            assert!(
                !matches!(part, FurniturePart::ResizeEdge(_)),
                "({x}, {y}) offered a resize edge on a fixed-size window"
            );
        }
    }
}

#[test]
fn the_rim_is_one_quiet_tone_and_the_title_carries_focus() {
    let theme = Theme::dark();
    let bounds = frame_bounds();
    let mut frame = WindowFrame::new(furniture());
    frame.title_bar_mut().set_title("Documents");
    let mut active = Surface::new(300, 240).expect("surface");
    frame.render(&mut active, bounds, Scale::ONE, &theme, None);

    let mut inactive_furn = furniture();
    inactive_furn.activation = WindowActivationState::Inactive;
    frame.set_furniture(inactive_furn);
    let mut inactive = Surface::new(300, 240).expect("surface");
    frame.render(&mut inactive, bounds, Scale::ONE, &theme, None);

    // The rim is the same quiet neutral at either activation: the line the eye
    // reads a window's shape by does not change when focus moves elsewhere.
    let (left, top) = (
        u32::try_from(bounds.left()).expect("left"),
        u32::try_from(bounds.top()).expect("top"),
    );
    for x in left..left + bounds.width {
        for y in [top, top + bounds.height - 1] {
            assert_eq!(active.get(x, y), inactive.get(x, y), "rim ({x}, {y})");
        }
    }

    // Focus is still legible, carried by the title bar's text tone.
    assert_ne!(active.pixels(), inactive.pixels());
    assert!(has_pixel(&active, premul(theme.palette().on_surface)));
    assert!(has_pixel(
        &inactive,
        premul(theme.palette().on_surface_muted)
    ));
}

#[test]
fn attention_request_changes_rendering() {
    let theme = Theme::dark();
    let bounds = frame_bounds();
    let mut frame = WindowFrame::new(furniture());
    let mut plain = Surface::new(300, 240).expect("surface");
    frame.render(&mut plain, bounds, Scale::ONE, &theme, None);

    let mut attn = furniture();
    attn.activation = WindowActivationState::AttentionRequested;
    frame.set_furniture(attn);
    let mut attention = Surface::new(300, 240).expect("surface");
    frame.render(&mut attention, bounds, Scale::ONE, &theme, None);
    assert_ne!(plain.pixels(), attention.pixels());
}

#[test]
fn the_frame_paints_no_furniture_mark_inside_the_client() {
    // The rim tone and the body plate run under the client and the app paints
    // over them, but a furniture *mark* never lands there: the resize zone is
    // invisible, so a resizable window's client pixels are a fixed-size
    // window's exactly — no grip teeth in the corner, no title ink.
    let theme = Theme::dark();
    let bounds = frame_bounds();
    let paint = |furn| {
        let mut frame = WindowFrame::new(furn);
        frame.title_bar_mut().set_title("Documents");
        let mut surface = Surface::new(300, 240).expect("surface");
        frame.render(&mut surface, bounds, Scale::ONE, &theme, None);
        surface
    };
    let resizable = paint(furniture());
    let fixed = paint(fixed_size_furniture());
    let client = WindowFrame::new(furniture())
        .layout(bounds, Scale::ONE, &theme)
        .client;
    let palette = theme.palette();
    for y in client.top()..client.bottom() {
        for x in client.left()..client.right() {
            let (px, py) = (u32::try_from(x).expect("x"), u32::try_from(y).expect("y"));
            let pixel = resizable.get(px, py).expect("inside the surface");
            assert_eq!(
                Some(pixel),
                fixed.get(px, py),
                "({x}, {y}) differs from a fixed-size window's client"
            );
            for mark in [
                palette.on_surface,
                palette.on_surface_muted,
                palette.accent,
                palette.rim_active,
            ] {
                assert_ne!(pixel, premul(mark), "a furniture mark landed at ({x}, {y})");
            }
        }
    }
}

// --- ResizeGrabber --------------------------------------------------------

#[test]
fn grabber_draws_teeth() {
    let theme = Theme::dark();
    let grabber = ResizeGrabber::new();
    let mut surface = Surface::new(20, 20).expect("surface");
    grabber.render(&mut surface, Rect::new(0, 0, 20, 20), Scale::ONE, &theme);
    assert!(opaque_count(&surface) > 0);
}

#[test]
fn grabber_captures_drag() {
    let mut grabber = ResizeGrabber::new();
    let hit = Rect::new(0, 0, 20, 20);
    let _ = grabber.on_pointer(&moved(10, 10), hit, &mut sink());
    assert_eq!(
        grabber.on_pointer(&PRESS, hit, &mut sink()),
        Some(ResizeEvent::Begin)
    );
    assert!(grabber.is_dragging());
    // A sample that only carries the drag forward paints the same teeth.
    let mut damage = sink();
    assert_eq!(
        grabber.on_pointer(&moved(15, 15), hit, &mut damage),
        Some(ResizeEvent::Moved {
            to: Point::new(15, 15)
        })
    );
    assert!(damage.is_empty(), "a drag sample repaints nothing");
    assert_eq!(
        grabber.on_pointer(&RELEASE, hit, &mut sink()),
        Some(ResizeEvent::End)
    );
    assert!(!grabber.is_dragging());
}

#[test]
fn grabber_escape_cancels_drag() {
    let mut grabber = ResizeGrabber::new();
    let hit = Rect::new(0, 0, 20, 20);
    let _ = grabber.on_pointer(&moved(10, 10), hit, &mut sink());
    let _ = grabber.on_pointer(&PRESS, hit, &mut sink());
    assert_eq!(
        grabber.on_key(Key::Named(NamedKey::Escape), TITLE_BOUNDS, &mut sink()),
        Some(ResizeEvent::Cancel)
    );
    assert!(!grabber.is_dragging());
}

#[test]
fn a_cancel_away_from_the_corner_still_reports_the_teeth() {
    // The drag itself is drawn in the pressed treatment, so dropping it
    // repaints even when the pointer has long left the hit region and the
    // pointer look is already at rest.
    let mut grabber = ResizeGrabber::new();
    let hit = Rect::new(0, 0, 20, 20);
    let _ = grabber.on_pointer(&moved(10, 10), hit, &mut sink());
    let _ = grabber.on_pointer(&PRESS, hit, &mut sink());
    let _ = grabber.on_pointer(&moved(400, 400), hit, &mut sink());

    let mut damage = sink();
    assert_eq!(
        grabber.on_key(Key::Named(NamedKey::Escape), hit, &mut damage),
        Some(ResizeEvent::Cancel)
    );
    assert_eq!(damage.rects(), [hit]);
}

#[test]
fn disabled_grabber_ignores_input() {
    let mut grabber = ResizeGrabber::new();
    grabber.set_enabled(false);
    let hit = Rect::new(0, 0, 20, 20);
    let mut damage = sink();
    let _ = grabber.on_pointer(&moved(10, 10), hit, &mut sink());
    assert_eq!(grabber.on_pointer(&PRESS, hit, &mut damage), None);
    assert!(!grabber.is_dragging());
    assert!(
        damage.is_empty(),
        "a refused press captures nothing and repaints nothing"
    );
}

#[test]
fn grabber_junction_never_overlaps_scrollbars() {
    // The grabber owns the junction cell; the vertical bar's track sits above
    // it and the horizontal bar's track to its left, so neither overlaps.
    let junction = Rect::new(200, 200, 14, 14);
    let vertical_track = Rect::new(200, 50, 14, 150);
    let horizontal_track = Rect::new(50, 200, 150, 14);
    assert!(junction.intersection(&vertical_track).is_empty());
    assert!(junction.intersection(&horizontal_track).is_empty());
}

// --- ScrollCorner ---------------------------------------------------------

#[test]
fn scroll_corner_renders_neutral() {
    let theme = Theme::dark();
    let corner = ScrollCorner::new();
    let mut surface = Surface::new(14, 14).expect("surface");
    corner.render(&mut surface, Rect::new(0, 0, 14, 14), Scale::ONE, &theme);
    assert!(has_pixel(&surface, premul(theme.palette().surface)));
}

// --- Frame insets / outer_for_client --------------------------------------

#[test]
fn insets_match_the_client_band_layout_reserves() {
    // The four insets are exactly the gap `layout` leaves between the outer
    // bounds and the client on each edge — one definition, not two recipes.
    let theme = Theme::dark();
    let frame = WindowFrame::new(furniture());
    let outer = Rect::new(30, 40, 300, 220);
    let layout = frame.layout(outer, Scale::ONE, &theme);
    let insets = frame.insets(Scale::ONE, &theme);
    let expected = FrameInsets {
        top: u32::try_from(layout.client.top() - outer.top()).unwrap(),
        left: u32::try_from(layout.client.left() - outer.left()).unwrap(),
        right: u32::try_from(outer.right() - layout.client.right()).unwrap(),
        bottom: u32::try_from(outer.bottom() - layout.client.bottom()).unwrap(),
    };
    assert_eq!(insets, expected);
    // The top band carries the title bar and is therefore the thickest.
    assert!(insets.top > insets.bottom);
}

#[test]
fn outer_for_client_round_trips_through_layout() {
    // Sizing the outer window from a client-sized content surface and then
    // laying that outer rect out must reproduce the client exactly, at
    // reference and scaled DPI (the geometry the window manager relies on).
    let theme = Theme::dark();
    let frame = WindowFrame::new(furniture());
    let client = Rect::new(120, 90, 400, 300);
    for scale in [Scale::ONE, Scale::from_percent(200).expect("scale")] {
        let outer = frame.outer_for_client(client, scale, &theme);
        let insets = frame.insets(scale, &theme);
        // The outer rect is the client grown by the band on every edge.
        assert_eq!(
            outer.left(),
            client.left() - i32::try_from(insets.left).unwrap()
        );
        assert_eq!(
            outer.top(),
            client.top() - i32::try_from(insets.top).unwrap()
        );
        // Laying it out reproduces the client.
        assert_eq!(frame.layout(outer, scale, &theme).client, client);
    }
}

#[test]
fn outer_for_client_uses_the_light_theme_metrics_too() {
    // The derivation reads the active theme's metrics, so a light-theme frame
    // round-trips under the light theme's own band thicknesses.
    let theme = Theme::light();
    let frame = WindowFrame::new(furniture());
    let client = Rect::new(10, 10, 200, 150);
    let outer = frame.outer_for_client(client, Scale::ONE, &theme);
    assert_eq!(frame.layout(outer, Scale::ONE, &theme).client, client);
}

// --- Render-equivalence equality (the host's repaint gate) ----------------

#[test]
fn hit_test_bookkeeping_is_invisible_to_a_window_control() {
    let theme = Theme::dark();
    let bounds = Rect::new(0, 0, 40, 40);

    // Two samples clear of the glyph, so only the recorded coordinate differs.
    let mut a = WindowControl::new(WindowControlKind::Close);
    let mut b = a.clone();
    let _ = a.on_pointer(&moved(80, 80), bounds, &mut sink());
    let _ = b.on_pointer(&moved(120, 12), bounds, &mut sink());
    assert_eq!(
        a, b,
        "a coordinate clear of the glyph is not a drawn property"
    );
    assert_eq!(
        render_control(&a, &theme, 40).pixels(),
        render_control(&b, &theme, 40).pixels(),
        "…and the two must therefore paint identically"
    );

    // One holds a real press latch, the other is merely *shown* pressed.
    let mut latched = WindowControl::new(WindowControlKind::Close);
    let _ = latched.on_pointer(&moved(10, 10), bounds, &mut sink());
    let _ = latched.on_pointer(&PRESS, bounds, &mut sink());
    let mut shown = WindowControl::new(WindowControlKind::Close);
    let mut pressed = ControlState::idle();
    pressed.pointer = PointerState::Pressed;
    shown.set_state(pressed);
    assert_eq!(latched, shown, "the press latch is not a drawn property");
    assert_eq!(
        render_control(&latched, &theme, 40).pixels(),
        render_control(&shown, &theme, 40).pixels(),
        "…and the two must therefore paint identically"
    );
    assert_eq!(
        latched.on_pointer(&RELEASE, bounds, &mut sink()),
        Some(WindowControlAction::Invoked(WindowControlKind::Close)),
        "the latch still governs activation, it is only invisible"
    );
}

#[test]
fn hit_test_bookkeeping_is_invisible_to_a_title_bar() {
    let theme = Theme::dark();
    let bounds = title_bounds();
    let paint = |bar: &TitleBar| {
        let mut surface = Surface::new(300, 28).expect("surface");
        bar.render(&mut surface, bounds, Scale::ONE, &theme, None);
        surface.pixels().to_vec()
    };

    // Two samples clear of the bar, so only the recorded coordinate differs.
    let mut a = TitleBar::new(furniture());
    let mut b = a.clone();
    let _ = a.on_pointer(&moved(50, 200), bounds, Scale::ONE, &theme, &mut sink());
    let _ = b.on_pointer(&moved(90, 240), bounds, Scale::ONE, &theme, &mut sink());
    assert_eq!(
        a, b,
        "a coordinate clear of the bar is not a drawn property"
    );
    assert_eq!(
        paint(&a),
        paint(&b),
        "…and the two must therefore paint identically"
    );

    // Both are pressed in the drag region, at different points: the origin
    // the drag threshold is measured from is bookkeeping, not a picture.
    let mut near = TitleBar::new(furniture());
    let drag = drag_point(&near, &theme);
    let _ = near.on_pointer(
        &moved(drag.x - 40, drag.y),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    let _ = near.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &mut sink());
    let mut far = TitleBar::new(furniture());
    let _ = far.on_pointer(
        &moved(drag.x + 40, drag.y),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    let _ = far.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &mut sink());
    assert_eq!(near, far, "the press origin is not a drawn property");
    assert_eq!(
        paint(&near),
        paint(&far),
        "…and the two must therefore paint identically"
    );
}

#[test]
fn pointer_position_alone_never_changes_a_grabber_render() {
    let theme = Theme::dark();
    let bounds = Rect::new(0, 0, 20, 20);
    let paint = |grabber: &ResizeGrabber| {
        let mut surface = Surface::new(20, 20).expect("surface");
        grabber.render(&mut surface, bounds, Scale::ONE, &theme);
        surface.pixels().to_vec()
    };

    // Two samples clear of the teeth, so only the recorded coordinate
    // differs; a drag in progress is visible and stays compared.
    let mut a = ResizeGrabber::new();
    let mut b = a.clone();
    let _ = a.on_pointer(&moved(60, 60), bounds, &mut sink());
    let _ = b.on_pointer(&moved(90, 40), bounds, &mut sink());

    assert_eq!(
        a, b,
        "a coordinate clear of the grabber is not a drawn property"
    );
    assert_eq!(
        paint(&a),
        paint(&b),
        "…and the two must therefore paint identically"
    );
}

// --- a band that seats no commands --------------------------------------

#[test]
fn a_plate_band_seats_no_commands_and_reports_none() {
    let bar = TitleBar::plate();
    assert_eq!(bar.commands(), TitleBarCommands::Empty);
    assert!(bar
        .layout(TITLE_BOUNDS, Scale::ONE, &Theme::dark())
        .controls()
        .is_empty());
    for kind in CONTROL_ORDER {
        assert!(
            bar.control(kind).is_none(),
            "{kind:?} is not seated, so there is no state to report for it"
        );
    }
}

/// An alert's band offers put-to-back and nothing else — not a disabled close
/// or size toggle either — and centres its title on the band, not on the span
/// the one cluster leaves.
#[test]
fn a_dialog_band_seats_put_to_back_alone_and_centres_its_title() {
    let mut bar = TitleBar::dialog();
    bar.set_title("Error from Files");
    assert_eq!(bar.commands(), TitleBarCommands::Dialog);
    let layout = bar.layout(TITLE_BOUNDS, Scale::ONE, &Theme::dark());
    let seated: alloc::vec::Vec<WindowControlKind> =
        layout.controls().iter().map(|(kind, _)| *kind).collect();
    assert_eq!(seated, [WindowControlKind::PutToBack]);
    for kind in [
        WindowControlKind::Close,
        WindowControlKind::Minimize,
        WindowControlKind::SizeToggle,
    ] {
        assert!(bar.control(kind).is_none(), "{kind:?} is not seated");
    }
    let title_mid = layout.title.left() + i32::try_from(layout.title.width / 2).expect("small");
    let band_mid = TITLE_BOUNDS.left() + i32::try_from(TITLE_BOUNDS.width / 2).expect("small");
    assert!(
        (title_mid - band_mid).abs() <= 1,
        "{title_mid} vs {band_mid}"
    );
}

/// A band of `commands`, titled, rendered over a plate ground.
fn band_over_plate(commands: TitleBarCommands, theme: &Theme) -> Surface {
    let mut bar = match commands {
        TitleBarCommands::Empty => TitleBar::plate(),
        TitleBarCommands::Window => TitleBar::new(WindowFurnitureState::default()),
        TitleBarCommands::Tool => TitleBar::tool(),
        TitleBarCommands::Pane => TitleBar::pane(),
        TitleBarCommands::Dialog => TitleBar::dialog(),
    };
    bar.set_title("Appearance");
    let mut surface = Surface::new(TITLE_BOUNDS.width, TITLE_BOUNDS.height).expect("surface");
    surface.fill(Color::from(theme.palette().surface_raised));
    bar.render(&mut surface, TITLE_BOUNDS, Scale::ONE, theme, None);
    surface
}

/// A titled plate of `band` rows over the whole of a `w`×`h` surface, laid
/// the way a menu chain lays one.
fn titled_plate(theme: &Theme, (w, h): (u32, u32), band: u32) -> Surface {
    let mut surface = Surface::new(w, h).expect("surface");
    let radius = Scale::ONE.scale_length(theme.metrics().popup_corner_radius);
    let _ = crate::paint_titled_surface_plate(
        &mut surface,
        (0, 0, w, h),
        (radius, crate::plate_border(theme, Scale::ONE)),
        band,
        theme,
        (theme.palette().surface_raised, crate::ChromeLayer::Ground),
    );
    surface
}

#[test]
fn a_titled_plate_lays_its_bands_ground_one_shade_off_the_plate() {
    for theme in [Theme::dark(), Theme::light()] {
        let palette = theme.palette();
        let band = TITLE_BOUNDS.height;
        let surface = titled_plate(&theme, (TITLE_BOUNDS.width, band * 3), band);
        let mid = TITLE_BOUNDS.width / 2;
        assert_eq!(
            surface.get(mid, band / 2),
            Some(premul(palette.title_band)),
            "{}: the band's strip is the heading ground",
            theme.name()
        );
        assert_eq!(
            surface.get(mid, band * 2),
            Some(premul(palette.surface_raised)),
            "{}: below it is the plate's own ground",
            theme.name()
        );
        assert_eq!(
            surface.get(mid, 0),
            Some(premul(palette.title_band)),
            "{}: the band spans the plate's top edge, rim and all",
            theme.name()
        );
    }
}

#[test]
fn a_titled_plates_band_rounds_by_the_plates_own_corners_once() {
    // The band is laid as the plate's own shape, not a second shape over it,
    // so its corner is mixed toward its ground exactly once: never heavier
    // than the plate's silhouette, and exactly what that one shape lays.
    for theme in [Theme::dark(), Theme::light()] {
        let (w, band) = (TITLE_BOUNDS.width, TITLE_BOUNDS.height);
        let h = band * 3;
        let surface = titled_plate(&theme, (w, h), band);
        let radius = Scale::ONE.scale_length(theme.metrics().popup_corner_radius);
        let mut alone = Surface::new(w, h).expect("surface");
        alone.set_round_rect(0, 0, w, h, radius, Color::from(theme.palette().title_band));
        for y in 0..h {
            for x in 0..w {
                let pixel = surface.get(x, y).expect("in bounds");
                assert!(
                    pixel.a <= round_rect_coverage(x, y, w, h, radius),
                    "{}: ({x}, {y}) is heavier than the plate's silhouette",
                    theme.name()
                );
                if y < band {
                    assert_eq!(Some(pixel), alone.get(x, y), "{}: ({x}, {y})", theme.name());
                }
            }
        }
    }
}

#[test]
fn a_plate_band_draws_only_its_title() {
    for theme in [Theme::dark(), Theme::light()] {
        let palette = theme.palette();
        let surface = band_over_plate(TitleBarCommands::Empty, &theme);
        assert!(
            has_pixel(&surface, premul(palette.surface_raised)),
            "{}: the band leaves the ground beneath it to the plate",
            theme.name()
        );
        assert!(
            !has_pixel(&surface, premul(palette.title_band)),
            "{}: the band lays no ground of its own",
            theme.name()
        );
    }
}

#[test]
fn a_plate_bands_title_is_set_at_the_same_size_as_the_rows_it_caps() {
    // A band set smaller than the rows beneath it reads as a caption, not a
    // heading. The band's own ground is what makes it a heading; the face only
    // has to carry the same size as the interface text, which is what the rows
    // are drawn in.
    for base in [12u16, 16, 24] {
        let theme = text_ladder(base);
        let fonts = theme.fonts();
        assert_eq!(
            fonts.spec(TextRole::SectionHeader).size_px,
            fonts.spec(TextRole::Body).size_px,
            "a plate band's face must never be smaller than a menu row's"
        );
        assert_eq!(
            fonts.spec(TextRole::SectionHeader).weight,
            tairix_theme::lifted(tairix_theme::FontWeight::BOLD),
            "a plate band's title is set on the bold rung"
        );
    }
}

#[test]
fn a_plate_band_draws_its_title_and_nothing_else() {
    const TITLE: &str = "Appearance";
    let theme = Theme::dark();
    let palette = theme.palette();
    let mut bar = TitleBar::plate();
    bar.set_title(TITLE);
    let layout = bar.layout(TITLE_BOUNDS, Scale::ONE, &theme);

    // A plate band draws exactly one thing over the plate it caps, so drawing
    // that by hand is an exact reference for what it must paint.
    let font = BitmapFont::for_role(theme.fonts(), TextRole::SectionHeader, Scale::ONE);
    let mut reference = Surface::new(TITLE_BOUNDS.width, TITLE_BOUNDS.height).expect("surface");
    reference.fill(Color::from(palette.surface_raised));
    let glyph_h = font.glyph_height();
    let ty = layout.title.top()
        + (i32::try_from(layout.title.height).unwrap_or(i32::MAX)
            - i32::try_from(glyph_h).unwrap_or(i32::MAX))
        .max(0)
            / 2;
    let (fitted, _) = font.elide_to_width(TITLE, layout.title.width);
    font.draw_text(
        &mut reference,
        layout.title.left(),
        ty,
        fitted,
        Color::from(palette.on_surface),
    );

    let painted = band_over_plate(TitleBarCommands::Empty, &theme);
    assert_eq!(
        painted.pixels(),
        reference.pixels(),
        "a plate band is its title alone, at the interface size"
    );
}

#[test]
fn a_window_title_band_lays_no_ground_and_keeps_the_window_title_face() {
    for theme in [Theme::dark(), Theme::light()] {
        let palette = theme.palette();
        let surface = band_over_plate(TitleBarCommands::Window, &theme);
        assert!(
            has_pixel(&surface, premul(palette.surface_raised)),
            "a window bar shows the surface beneath it, exactly as before"
        );
        assert!(
            !has_pixel(&surface, premul(palette.title_band)),
            "a window bar's ground is its frame's to lay, not the band's"
        );
    }
}

#[test]
fn the_frames_plate_is_the_title_bands_ground() {
    // What the frame's inner plate is actually *seen* as is the title band:
    // the compositor blits the client over everything else it covers. So it is
    // the band's ground, and — under a light theme — reads darker than the
    // window surface the client draws its own content on. Only the plate is
    // judged: a bevelled edge is a wash over the frame, and can land on any
    // tone at all.
    for theme in [Theme::dark(), Theme::light()] {
        let palette = theme.palette();
        let frame = WindowFrame::new(furniture());
        let (w, h) = (200, 120);
        let bounds = Rect::new(0, 0, w, h);
        let mut surface = Surface::new(w, h).expect("surface");
        frame.render(&mut surface, bounds, Scale::ONE, &theme, None);
        let client = frame.layout(bounds, Scale::ONE, &theme).client;
        let (left, top) = (
            u32::try_from(client.left()).expect("left"),
            u32::try_from(client.top()).expect("top"),
        );
        let radius = frame.rim(Scale::ONE, &theme).radius;
        for y in top..h - radius {
            for x in left + radius..w - left - radius {
                assert_eq!(
                    surface.get(x, y),
                    Some(premul(palette.title_band)),
                    "{}: the plate at ({x}, {y}) is not the band's ground",
                    theme.name()
                );
            }
        }
    }
}

#[test]
fn a_plate_bands_whole_span_drags() {
    let theme = Theme::dark();
    let bar = TitleBar::plate();
    let layout = bar.layout(TITLE_BOUNDS, Scale::ONE, &theme);
    assert_eq!(
        layout.drag, TITLE_BOUNDS,
        "with no clusters to hold it off, the drag span is the whole band"
    );
    for x in [
        TITLE_BOUNDS.left(),
        TITLE_BOUNDS.left() + 1,
        TITLE_BOUNDS.right() - 1,
    ] {
        assert_eq!(
            bar.hit(
                TITLE_BOUNDS,
                Scale::ONE,
                &theme,
                Point::new(x, TITLE_BOUNDS.top() + 2)
            ),
            TitleHit::Drag,
            "a plate band has nothing but drag surface"
        );
    }
}

#[test]
fn a_plate_bands_title_centres_and_a_windows_does_not() {
    let theme = Theme::dark();
    let mut plate = TitleBar::plate();
    plate.set_title("Edit");
    let laid = plate.layout(TITLE_BOUNDS, Scale::ONE, &theme);
    let leading = laid.title.left() - TITLE_BOUNDS.left();
    let trailing = TITLE_BOUNDS.right() - laid.title.right();
    assert!(
        (leading - trailing).abs() <= 1,
        "with no leading cluster to justify against, the title centres: \
         {leading} vs {trailing}"
    );

    let mut window = TitleBar::new(furniture());
    window.set_title("Edit");
    let laid = window.layout(TITLE_BOUNDS, Scale::ONE, &theme);
    assert_eq!(
        laid.title.left(),
        laid.drag.left(),
        "a window's title stays justified against its leading cluster"
    );
}

#[test]
fn a_plate_band_drags_by_the_one_gesture_a_window_band_uses() {
    let theme = Theme::dark();
    let mut bar = TitleBar::plate();
    let at = Point::new(TITLE_BOUNDS.left() + 4, TITLE_BOUNDS.top() + 2);
    assert_eq!(
        bar.on_pointer(
            &moved(at.x, at.y),
            TITLE_BOUNDS,
            Scale::ONE,
            &theme,
            &mut sink()
        ),
        None
    );
    assert_eq!(
        bar.on_pointer(&PRESS, TITLE_BOUNDS, Scale::ONE, &theme, &mut sink()),
        Some(TitleBarEvent::Activate),
        "the press takes the gesture, exactly as on a window band"
    );
    let far = Point::new(at.x + 40, at.y + 20);
    assert_eq!(
        bar.on_pointer(
            &moved(far.x, far.y),
            TITLE_BOUNDS,
            Scale::ONE,
            &theme,
            &mut sink()
        ),
        Some(TitleBarEvent::DragBegin)
    );
    assert_eq!(
        bar.on_pointer(&RELEASE, TITLE_BOUNDS, Scale::ONE, &theme, &mut sink()),
        Some(TitleBarEvent::DragEnd)
    );
}

#[test]
fn a_plate_bands_title_is_bounded_like_a_windows() {
    let mut plate = TitleBar::plate();
    let mut window = TitleBar::new(furniture());
    let hostile = "a\u{1b}[2Jb\nc";
    plate.set_title(hostile);
    window.set_title(hostile);
    assert_eq!(
        plate.title(),
        window.title(),
        "one untrusted-label bounding, not two"
    );
    assert!(!plate.title().contains('\u{1b}'));
}

#[test]
fn a_plate_band_takes_no_keyboard_focus_it_has_nothing_to_focus() {
    let theme = Theme::dark();
    let mut bar = TitleBar::plate();
    for key in [NamedKey::Right, NamedKey::Left, NamedKey::Enter] {
        assert_eq!(
            bar.on_key(
                Key::Named(key),
                TITLE_BOUNDS,
                Scale::ONE,
                &theme,
                &mut sink()
            ),
            None
        );
    }
}

#[test]
fn a_bands_title_box_is_measured_in_the_face_the_band_draws_it_in() {
    // A box measured in one face and painted in another elides a title that
    // would have fitted: a plate band's bold header advances wider than the
    // titling face a window's bar uses, so "System" came out "Syst…" on a
    // plate whose band had room for it twice over.
    const TITLE: &str = "System";
    let theme = Theme::dark();
    for (label, mut bar) in [
        ("plate", TitleBar::plate()),
        ("window", TitleBar::new(WindowFurnitureState::default())),
    ] {
        bar.set_title(TITLE);
        let layout = bar.layout(TITLE_BOUNDS, Scale::ONE, &theme);
        let font = BitmapFont::for_role(theme.fonts(), bar.text_role(), Scale::ONE);
        assert!(
            font.text_width(TITLE) <= layout.title.width,
            "{label}: the title box is narrower than the line drawn in it"
        );
        let (_, marked) = font.elide_to_width(TITLE, layout.title.width);
        assert!(
            !marked,
            "{label}: a title that fits its band must not elide"
        );
    }
}

#[test]
fn a_band_asks_for_the_width_its_whole_title_needs() {
    // Chrome that sizes itself to its content asks a band how wide it must be
    // rather than eliding a title it had the freedom to show. The asked-for
    // width must therefore actually seat the title: laying the band out at it
    // leaves a box the drawn line fits in.
    let theme = Theme::dark();
    for (label, mut bar) in [
        ("plate", TitleBar::plate()),
        ("window", TitleBar::new(WindowFurnitureState::default())),
    ] {
        for title in ["A", "System", "A rather longer plate title than usual"] {
            bar.set_title(title);
            let want = bar.preferred_band_width(Scale::ONE, &theme);
            assert!(
                want >= TitleBar::min_band_width(bar.commands(), Scale::ONE, &theme),
                "{label}/{title}: never narrower than a band can be drawn"
            );
            let band = Rect::new(0, 0, want, TitleBar::band_height(Scale::ONE, &theme));
            let layout = bar.layout(band, Scale::ONE, &theme);
            let font = BitmapFont::for_role(theme.fonts(), bar.text_role(), Scale::ONE);
            let (_, marked) = font.elide_to_width(title, layout.title.width);
            assert!(
                !marked,
                "{label}/{title}: the width it asked for still elides the title"
            );
        }
    }
}

#[test]
fn a_longer_title_asks_for_a_wider_band() {
    let theme = Theme::dark();
    let mut short = TitleBar::plate();
    short.set_title("Edit");
    let mut long = TitleBar::plate();
    long.set_title("Edit this document's properties");
    assert!(
        long.preferred_band_width(Scale::ONE, &theme)
            > short.preferred_band_width(Scale::ONE, &theme)
    );
}

// --- The mini bands: a tool window's and a docked pane's -----------------

/// A mini band `height_of` its set, as wide as the title band the window
/// tests use.
fn mini_bounds(commands: TitleBarCommands, theme: &Theme) -> Rect {
    Rect::new(
        0,
        0,
        TITLE_BOUNDS.width,
        TitleBar::height_of(commands, Scale::ONE, theme),
    )
}

#[test]
fn the_mini_bands_are_shallower_and_seat_their_own_commands() {
    let theme = Theme::dark();
    let window = TitleBar::height_of(TitleBarCommands::Window, Scale::ONE, &theme);
    assert_eq!(window, TitleBar::band_height(Scale::ONE, &theme));
    for commands in [TitleBarCommands::Tool, TitleBarCommands::Pane] {
        assert!(
            TitleBar::height_of(commands, Scale::ONE, &theme) < window,
            "{commands:?}"
        );
    }

    let tool = TitleBar::tool();
    let bounds = mini_bounds(TitleBarCommands::Tool, &theme);
    let layout = tool.layout(bounds, Scale::ONE, &theme);
    let kinds: alloc::vec::Vec<WindowControlKind> =
        layout.controls().iter().map(|(k, _)| *k).collect();
    assert_eq!(kinds, [WindowControlKind::Close]);
    let close = layout.controls()[0].1;
    assert_eq!(
        (close.left(), close.width),
        (0, bounds.height),
        "a square cell in the leading corner"
    );
    assert!(tool.control(WindowControlKind::Minimize).is_none());
    assert!(tool.control(WindowControlKind::Close).is_some());

    let pane = TitleBar::pane();
    let bounds = mini_bounds(TitleBarCommands::Pane, &theme);
    let layout = pane.layout(bounds, Scale::ONE, &theme);
    let seated: alloc::vec::Vec<(WindowControlKind, Rect)> = layout.controls().to_vec();
    assert_eq!(seated.len(), 2);
    assert_eq!(seated[0].0, WindowControlKind::Close);
    assert_eq!(seated[0].1.left(), 0);
    assert_eq!(seated[1].0, WindowControlKind::Minimize);
    assert_eq!(
        seated[1].1.right(),
        bounds.right(),
        "Minimize is hard against the trailing end"
    );
    // The title is left-justified after the leading cluster, not centred.
    assert!(layout.drag.left() > seated[0].1.right());
    assert!(layout.drag.right() < seated[1].1.left());
}

#[test]
fn a_mini_band_sets_its_title_in_the_caption_face_and_still_drags() {
    let theme = Theme::dark();
    let mut pane = TitleBar::pane();
    pane.set_title("Colour");
    let bounds = mini_bounds(TitleBarCommands::Pane, &theme);
    let layout = pane.layout(bounds, Scale::ONE, &theme);
    let caption = crate::paint::role_font(&theme, Scale::ONE, tairix_theme::TextRole::Caption);
    assert_eq!(layout.title.width, caption.text_width("Colour"));
    let mut damage = crate::damage::sink();
    let grab = Point::new(layout.drag.left() + 4, bounds.top() + 4);
    assert_eq!(
        pane.on_pointer(
            &InputEvent::PointerMoved { to: grab },
            bounds,
            Scale::ONE,
            &theme,
            &mut damage
        ),
        None
    );
    assert_eq!(
        pane.on_pointer(
            &InputEvent::PointerPressed {
                button: PointerButton::Primary
            },
            bounds,
            Scale::ONE,
            &theme,
            &mut damage
        ),
        Some(TitleBarEvent::Activate)
    );
    let away = Point::new(grab.x + 40, grab.y + 30);
    assert_eq!(
        pane.on_pointer(
            &InputEvent::PointerMoved { to: away },
            bounds,
            Scale::ONE,
            &theme,
            &mut damage
        ),
        Some(TitleBarEvent::DragBegin)
    );
    assert_eq!(
        pane.on_pointer(
            &InputEvent::PointerReleased {
                button: PointerButton::Primary
            },
            bounds,
            Scale::ONE,
            &theme,
            &mut damage
        ),
        Some(TitleBarEvent::DragEnd)
    );
}

#[test]
fn a_panes_two_commands_fire_and_its_keys_walk_only_them() {
    let theme = Theme::dark();
    let mut pane = TitleBar::pane();
    let bounds = mini_bounds(TitleBarCommands::Pane, &theme);
    let layout = pane.layout(bounds, Scale::ONE, &theme);
    let mut damage = crate::damage::sink();
    for (kind, rect) in layout.controls().to_vec() {
        let centre = Point::new(
            rect.left() + tairix_geometry::to_i32(rect.width) / 2,
            rect.top() + tairix_geometry::to_i32(rect.height) / 2,
        );
        let _ = pane.on_pointer(
            &InputEvent::PointerMoved { to: centre },
            bounds,
            Scale::ONE,
            &theme,
            &mut damage,
        );
        let _ = pane.on_pointer(
            &InputEvent::PointerPressed {
                button: PointerButton::Primary,
            },
            bounds,
            Scale::ONE,
            &theme,
            &mut damage,
        );
        assert_eq!(
            pane.on_pointer(
                &InputEvent::PointerReleased {
                    button: PointerButton::Primary
                },
                bounds,
                Scale::ONE,
                &theme,
                &mut damage
            ),
            Some(TitleBarEvent::Control(kind))
        );
    }
    let focused = |pane: &TitleBar| {
        [WindowControlKind::Close, WindowControlKind::Minimize]
            .into_iter()
            .find(|&kind| pane.control(kind).is_some_and(|c| c.state().focus.focused))
    };
    let _ = pane.on_key(
        Key::Named(NamedKey::Right),
        bounds,
        Scale::ONE,
        &theme,
        &mut damage,
    );
    assert_eq!(focused(&pane), Some(WindowControlKind::Close));
    let _ = pane.on_key(
        Key::Named(NamedKey::Right),
        bounds,
        Scale::ONE,
        &theme,
        &mut damage,
    );
    assert_eq!(focused(&pane), Some(WindowControlKind::Minimize));
    let _ = pane.on_key(
        Key::Named(NamedKey::Right),
        bounds,
        Scale::ONE,
        &theme,
        &mut damage,
    );
    assert_eq!(
        focused(&pane),
        Some(WindowControlKind::Close),
        "wrapping over the two alone"
    );
}

#[test]
fn a_mini_band_never_paints_outside_its_bounds_in_either_theme() {
    for theme in [Theme::dark(), Theme::light()] {
        for commands in [TitleBarCommands::Tool, TitleBarCommands::Pane] {
            let surface = band_over_plate(commands, &theme);
            assert_eq!(surface.width(), TITLE_BOUNDS.width);
            // The band draws its title and commands over the plate's ground.
            let ground = premul(theme.palette().surface_raised);
            assert!(
                surface.pixels().iter().any(|&pixel| pixel != ground),
                "{commands:?}"
            );
        }
    }
}
