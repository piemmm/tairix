//! Unit tests for the collection controls (spec §11.13–§11.16, §11.34, §20
//! checklist).
//!
//! These cover the shared row chrome (hover/selection/pressure rails, the
//! bottom activity Heat Seam, the recovery/complete/denied Signal Bead, the
//! focus ring, and the spec §13 disposition), the column-alignment invariant (a
//! row's content never shifts when its state changes), table cells (alignment
//! and cell-specific state), the icon tile's plateless resting look and its
//! state marks, the card's three-edge state (leading dominant rail, bottom
//! progress seam, top-trailing count/alert) with footer actions, and the panel's
//! header/content layout, header actions, and anchor notch.
//!
//! The table-header cases cover the column-span agreement that is the point of
//! the shared column model (a header column and the cell beneath it occupy the
//! same span), the default sort order and its flip once the owner commits it,
//! the fail-closed refusals (a fixed, disabled, or denied column, and an
//! out-of-range `set_sort`), the caret's direction and side, the keyboard model,
//! degenerate bounds, and both themes plus the heavier-contrast path.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use tairix_font::{BitmapFont, Cut, TextShadow, ELLIPSIS};
use tairix_geometry::{to_i32, Point, Rect, Scale};
use tairix_icon::{IconArtwork, IconKind, IconPicture, IconRequest, NoArtwork};
use tairix_input::{InputEvent, Key, NamedKey, PointerButton};
use tairix_raster::{div255, Color, DitherRow, Pixel, Surface, ROUND_NEAREST};
use tairix_theme::{TextRole, Theme};

use crate::button::{Button, ButtonContent};
use crate::collection::{
    Card, CardAction, CellAlign, HeaderAction, HeaderColumn, IconTile, ListRow, Panel, PanelAction,
    PanelEdge, RowAction, SortOrder, TableCell, TableHeader, TableRow, TileLayout,
};
use crate::damage::sink;
use crate::paint::{ground_fill, ChromeLayer};
use crate::state::{
    ActivityState, AuthorityState, ControlRole, ControlState, FocusState, PointerState,
    PressureKind, PressureState, ProgressValue, RecoveryState, SelectionState,
};
use crate::testkit::{
    beyond_round_rect, control_font, emphasis_runs, has_pixel, high_contrast, marks_elision,
    premul, region_has,
};

const W: u32 = 240;
const H: u32 = 28;

fn font() -> BitmapFont {
    control_font(&Theme::dark(), Scale::ONE)
}

fn row_surface(row: &ListRow, theme: &Theme, scale: Scale) -> Surface {
    let mut surface = Surface::new(W, H).expect("surface");
    row.render(
        &mut surface,
        Rect::new(0, 0, W, H),
        scale,
        theme,
        &mut NoArtwork,
        None,
    );
    surface
}

/// A solid square of `color` — the stand-in for an owner's rasterised icon
/// artwork, which a control blits without ever decoding image bytes.
fn artwork(side: u32, color: Color) -> Surface {
    let mut art = Surface::new(side, side).expect("artwork surface");
    art.fill(color);
    art
}

/// A colour no theme palette uses, so finding it in a render can only mean the
/// supplied artwork reached the surface.
const ART: Color = Color::rgb(255, 0, 255);

/// The bounding box `(min_x, min_y, max_x, max_y)` of `want` in `surface`.
fn bbox(surface: &Surface, want: Pixel) -> Option<(u32, u32, u32, u32)> {
    let mut found: Option<(u32, u32, u32, u32)> = None;
    for y in 0..surface.height() {
        for x in 0..surface.width() {
            if surface.get(x, y) != Some(want) {
                continue;
            }
            found = Some(match found {
                None => (x, y, x, y),
                Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x), y1.max(y)),
            });
        }
    }
    found
}

fn moved(x: i32, y: i32) -> InputEvent {
    InputEvent::PointerMoved {
        to: Point::new(x, y),
    }
}

const PRESS: InputEvent = InputEvent::PointerPressed {
    button: PointerButton::Primary,
};
const RELEASE: InputEvent = InputEvent::PointerReleased {
    button: PointerButton::Primary,
};

// --- ListRow (spec §11.13) ---------------------------------------------

#[test]
fn list_row_draws_label_in_both_themes() {
    for theme in [Theme::dark(), Theme::light()] {
        let surface = row_surface(&ListRow::new("Documents"), &theme, Scale::ONE);
        assert!(has_pixel(&surface, premul(theme.palette().on_surface)));
    }
}

/// A row is an inlay in the ground it sits on: glass at the ground's weight on
/// floating chrome, whatever state it is drawn in, and solid on a frosted
/// window, whose glass is its bare ground alone.
#[test]
fn a_row_is_glass_on_floating_chrome_and_solid_on_a_frosted_window() {
    for theme in [Theme::dark(), Theme::light()] {
        let p = *theme.palette();
        for (glass, alpha) in [
            (theme.clone().floating(), p.chrome_alpha),
            (theme.clone().frosted(), u8::MAX),
        ] {
            for (state, fill) in [
                (ControlState::idle(), p.surface),
                (
                    ControlState::idle().with_selection(SelectionState::Selected),
                    p.surface_raised,
                ),
            ] {
                let row = ListRow::new("Item").with_state(state);
                let surface = row_surface(&row, &glass, Scale::ONE);
                assert_eq!(
                    surface.get(W - 2, H / 2),
                    Some(premul(fill.with_alpha(alpha))),
                    "{} on {:?}: {state:?}",
                    theme.name(),
                    glass.ground()
                );
            }
        }
    }
}

/// The rightmost column `ink` reaches in `surface`, if it appears at all.
fn ink_reach(surface: &Surface, ink: Pixel) -> Option<u32> {
    bbox(surface, ink).map(|(_, _, right, _)| right)
}

#[test]
fn a_captioned_row_stands_taller_and_sets_its_caption_muted_under_the_label() {
    for theme in [Theme::dark(), Theme::light()] {
        let one_line = crate::paint::text_plate_height(&theme, Scale::ONE, TextRole::Body);
        let height = ListRow::captioned_height(Scale::ONE, &theme);
        assert!(
            height > one_line,
            "{}: {height} <= {one_line}",
            theme.name()
        );
        let row = ListRow::new("Terminal").with_caption("A command line");
        let mut surface = Surface::new(W, height).expect("surface");
        row.render(
            &mut surface,
            Rect::new(0, 0, W, height),
            Scale::ONE,
            &theme,
            &mut NoArtwork,
            None,
        );
        let label = bbox(&surface, premul(theme.palette().on_surface)).expect("label ink");
        let caption = bbox(&surface, premul(theme.palette().on_surface_muted)).expect("caption");
        assert!(
            caption.1 > label.1,
            "{}: the caption sits below",
            theme.name()
        );
    }
}

#[test]
fn a_captioned_rows_icon_spans_both_lines() {
    let theme = Theme::dark();
    let height = ListRow::captioned_height(Scale::ONE, &theme);
    let bounds = Rect::new(0, 0, W, height);
    let plain = ListRow::new("Paint").with_icon(IconKind::AppBundle);
    let captioned = plain.clone().with_caption("Draw and edit pictures");
    assert!(
        captioned.icon_side(bounds, Scale::ONE, &theme)
            > plain.icon_side(bounds, Scale::ONE, &theme)
    );
    // And the row lays out exactly what it reports, so artwork sized off the
    // query fills the slot it is drawn in.
    let side = captioned.icon_side(bounds, Scale::ONE, &theme);
    let mut surface = Surface::new(W, height).expect("surface");
    let art = artwork(side, ART);
    captioned.render(
        &mut surface,
        bounds,
        Scale::ONE,
        &theme,
        &mut NoArtwork,
        Some(IconPicture::coloured(&art)),
    );
    let (x0, y0, x1, y1) = bbox(&surface, ART.premultiply()).expect("artwork drawn");
    assert_eq!((x1 - x0 + 1, y1 - y0 + 1), (side, side));
}

#[test]
fn emphasis_sets_the_matched_characters_heavier_in_the_labels_own_ink() {
    let theme = Theme::dark();
    let ink = premul(theme.palette().on_surface);
    let plain = row_surface(&ListRow::new("Terminal"), &theme, Scale::ONE);
    let emphasised = row_surface(
        &ListRow::new("Terminal").with_emphasis(emphasis_runs(&[(0, 4)])),
        &theme,
        Scale::ONE,
    );
    let (plain, emphasised) = (
        ink_reach(&plain, ink).expect("plain ink"),
        ink_reach(&emphasised, ink).expect("emphasised ink"),
    );
    assert!(
        emphasised > plain,
        "the heavier face is wider: {emphasised} <= {plain}"
    );
    assert!(
        !has_pixel(
            &row_surface(
                &ListRow::new("Terminal").with_emphasis(emphasis_runs(&[(0, 4)])),
                &theme,
                Scale::ONE
            ),
            premul(theme.palette().accent)
        ),
        "emphasis is never the accent selection wears"
    );
}

#[test]
fn emphasis_that_is_not_well_formed_is_ignored_whole() {
    let theme = Theme::dark();
    let plain = row_surface(&ListRow::new("Café au lait"), &theme, Scale::ONE);
    let malformed: [&[(usize, usize)]; 5] = [
        &[(4, 2)],
        &[(0, 3), (2, 5)],
        &[(4, 6)],
        &[(0, 400)],
        &[(5, 5)],
    ];
    for broken in malformed.map(emphasis_runs) {
        let surface = row_surface(
            &ListRow::new("Café au lait").with_emphasis(broken.clone()),
            &theme,
            Scale::ONE,
        );
        assert_eq!(surface, plain, "{broken:?} drew emphasis");
    }
}

#[test]
fn an_emphasised_label_too_long_for_its_row_still_ends_with_the_mark() {
    let theme = Theme::dark();
    assert!(marks_elision(|label: &str| {
        let row = ListRow::new(label).with_emphasis(emphasis_runs(&[(0, 1)]));
        row_surface(&row, &theme, Scale::ONE)
    }));
}

/// A mark sits after the label and before the trailing caption, in the muted
/// ink, and the row widens for it.
#[test]
fn a_mark_stands_muted_between_the_label_and_the_trailing_caption() {
    let theme = Theme::dark();
    let muted = premul(theme.palette().on_surface_muted);
    let plain = ListRow::new("home").with_trailing("Known");
    let marked = plain.clone().with_mark(IconKind::Secured);
    assert_ne!(plain, marked, "the mark is drawn, so rows differ by it");
    assert!(
        marked.width_for_content(H, Scale::ONE, &theme)
            > plain.width_for_content(H, Scale::ONE, &theme)
    );
    let (bare, drawn) = (
        row_surface(&plain, &theme, Scale::ONE),
        row_surface(&marked, &theme, Scale::ONE),
    );
    let caption = bbox(&bare, muted).expect("the trailing caption");
    let both = bbox(&drawn, muted).expect("the caption and the mark");
    assert!(both.0 < caption.0, "the mark reaches left of the caption");
    assert_eq!(both.2, caption.2, "the caption still ends the row");
}

#[test]
fn list_row_selection_draws_accent_rail_and_tint() {
    let theme = Theme::dark();
    let row = ListRow::new("Item")
        .with_state(ControlState::idle().with_selection(SelectionState::Selected));
    let surface = row_surface(&row, &theme, Scale::ONE);
    // The accent selection rail sits in the inner half of the leading gutter.
    assert!(region_has(
        &surface,
        (3, 6),
        (0, H),
        premul(theme.palette().accent)
    ));
    // The selected row lifts to the raised surface tint.
    assert!(has_pixel(&surface, premul(theme.palette().surface_raised)));
}

#[test]
fn list_row_pressure_draws_semantic_rail() {
    let theme = Theme::dark();
    let row = ListRow::new("Task")
        .with_state(ControlState::idle().with_pressure(PressureState::Under(PressureKind::Cpu)));
    let surface = row_surface(&row, &theme, Scale::ONE);
    assert!(region_has(
        &surface,
        (0, 3),
        (0, H),
        premul(theme.palette().cpu_pressure)
    ));
}

#[test]
fn list_row_pressure_and_selection_read_together() {
    let theme = Theme::dark();
    let state = ControlState::idle()
        .with_selection(SelectionState::Selected)
        .with_pressure(PressureState::Under(PressureKind::Memory));
    let surface = row_surface(&ListRow::new("Both").with_state(state), &theme, Scale::ONE);
    assert!(region_has(
        &surface,
        (0, 3),
        (0, H),
        premul(theme.palette().memory_pressure)
    ));
    assert!(region_has(
        &surface,
        (3, 6),
        (0, H),
        premul(theme.palette().accent)
    ));
}

#[test]
fn list_row_activity_heat_seam_is_proportional() {
    let theme = Theme::dark();
    let accent = premul(theme.palette().accent);
    let half = ListRow::new("x").with_state(
        ControlState::idle().with_activity(ActivityState::Progress(ProgressValue::new(500))),
    );
    let surface = row_surface(&half, &theme, Scale::ONE);
    // The bottom seam covers the left half but not the far right.
    assert!(region_has(&surface, (20, 100), (H - 2, H), accent));
    assert!(!region_has(&surface, (200, W), (H - 2, H), accent));
}

#[test]
fn list_row_complete_shows_success_bead() {
    let theme = Theme::dark();
    let row = ListRow::new("Done")
        .with_state(ControlState::idle().with_activity(ActivityState::Complete));
    let surface = row_surface(&row, &theme, Scale::ONE);
    assert!(has_pixel(&surface, premul(theme.palette().success)));
}

#[test]
fn list_row_recovery_shows_recovery_bead() {
    let theme = Theme::dark();
    let row =
        ListRow::new("Hung").with_state(ControlState::idle().with_recovery(RecoveryState::Hung));
    let surface = row_surface(&row, &theme, Scale::ONE);
    assert!(has_pixel(&surface, premul(theme.palette().recovery)));
}

#[test]
fn list_row_denied_shows_lock_bead_and_never_activates() {
    let theme = Theme::dark();
    let mut row = ListRow::new("Locked")
        .with_state(ControlState::idle().with_authority(AuthorityState::Denied));
    let surface = row_surface(&row, &theme, Scale::ONE);
    assert!(has_pixel(&surface, premul(theme.palette().denied)));
    // A denied row is not actionable (fail closed).
    assert_eq!(
        row.on_pointer(&moved(20, 14), Rect::new(0, 0, W, H), &mut sink()),
        None
    );
    assert_eq!(
        row.on_pointer(&PRESS, Rect::new(0, 0, W, H), &mut sink()),
        None
    );
    assert_eq!(
        row.on_pointer(&RELEASE, Rect::new(0, 0, W, H), &mut sink()),
        None
    );
}

#[test]
fn list_row_disabled_mutes_label() {
    let theme = Theme::dark();
    let row = ListRow::new("Off").with_state(ControlState::disabled());
    let surface = row_surface(&row, &theme, Scale::ONE);
    assert!(has_pixel(
        &surface,
        premul(theme.palette().on_surface_muted)
    ));
}

#[test]
fn list_row_focus_draws_ring() {
    let theme = Theme::dark();
    let mut state = ControlState::idle();
    state.focus.focused = true;
    let surface = row_surface(&ListRow::new("Focus").with_state(state), &theme, Scale::ONE);
    // The focus ring is drawn in the active rim colour along the top edge.
    assert!(region_has(
        &surface,
        (0, W),
        (0, 1),
        premul(theme.palette().rim_active)
    ));
}

#[test]
fn list_row_pointer_click_activates() {
    let mut row = ListRow::new("Click");
    let bounds = Rect::new(0, 0, W, H);
    assert_eq!(row.on_pointer(&moved(20, 14), bounds, &mut sink()), None);
    assert_eq!(row.on_pointer(&PRESS, bounds, &mut sink()), None);
    assert_eq!(
        row.on_pointer(&RELEASE, bounds, &mut sink()),
        Some(RowAction::Activated)
    );
}

#[test]
fn a_press_carried_onto_a_rebuilt_row_activates_on_its_release() {
    let bounds = Rect::new(10, 10, W, H);
    let mut row = ListRow::new("Home");
    let _ = row.on_pointer(&moved(20, 14), bounds, &mut sink());
    let _ = row.on_pointer(&PRESS, bounds, &mut sink());
    let mut rebuilt = ListRow::new("Home").with_pointer(Point::new(20, 14));
    rebuilt.carry_press(&row);
    assert_eq!(rebuilt.state().pointer, PointerState::Pressed);
    assert_eq!(
        rebuilt.on_pointer(&RELEASE, bounds, &mut sink()),
        Some(RowAction::Activated)
    );
    let mut forgotten = ListRow::new("Home").with_pointer(Point::new(20, 14));
    assert_eq!(
        forgotten.on_pointer(&RELEASE, bounds, &mut sink()),
        None,
        "a row that took no press activates on no release"
    );
    let mut disabled = ListRow::new("Home")
        .with_pointer(Point::new(20, 14))
        .with_state(ControlState::disabled());
    disabled.carry_press(&row);
    assert_eq!(disabled.state().pointer, PointerState::None);
}

#[test]
fn a_row_built_under_the_pointer_takes_a_press_made_without_a_move() {
    let bounds = Rect::new(10, 10, W, H);
    let mut row = ListRow::new("Home").with_pointer(Point::new(20, 14));
    let _ = row.on_pointer(&PRESS, bounds, &mut sink());
    assert_eq!(
        row.on_pointer(&RELEASE, bounds, &mut sink()),
        Some(RowAction::Activated)
    );
}

#[test]
fn list_row_keyboard_activates_when_focused() {
    let mut row = ListRow::new("Key");
    row.set_focused(true);
    assert_eq!(
        row.on_key(Key::Named(NamedKey::Enter)),
        Some(RowAction::Activated)
    );
    assert_eq!(row.on_key(Key::Char(' ')), Some(RowAction::Activated));
    row.set_focused(false);
    assert_eq!(row.on_key(Key::Named(NamedKey::Enter)), None);
}

#[test]
fn list_row_icon_and_trailing_render() {
    let theme = Theme::dark();
    let row = ListRow::new("Report")
        .with_icon(IconKind::Bell)
        .with_trailing("2 KB");
    let surface = row_surface(&row, &theme, Scale::ONE);
    assert!(has_pixel(&surface, premul(theme.palette().on_surface)));
    assert!(has_pixel(
        &surface,
        premul(theme.palette().on_surface_muted)
    ));
}

#[test]
fn list_row_renders_high_contrast_and_scale() {
    let hc = high_contrast();
    let row = ListRow::new("HC")
        .with_state(ControlState::idle().with_selection(SelectionState::Selected));
    // High contrast still draws the accent selection rail.
    let surface = row_surface(&row, &hc, Scale::ONE);
    assert!(has_pixel(&surface, premul(hc.palette().accent)));
    // A doubled scale still renders the label.
    let scale = Scale::from_percent(200).expect("200%");
    let mut big = Surface::new(W * 2, H * 2).expect("surface");
    ListRow::new("Big").render(
        &mut big,
        Rect::new(0, 0, W * 2, H * 2),
        scale,
        &Theme::dark(),
        &mut NoArtwork,
        None,
    );
    assert!(has_pixel(&big, premul(Theme::dark().palette().on_surface)));
}

// --- Text a row cannot show (spec §11.13) ------------------------------

/// The run a row really drew for `text`, recovered from the paint: the
/// shortest prefix of `text` — bare, or carrying the mark — whose own render
/// is pixel-identical to `text`'s. `None` when nothing matches.
///
/// Reading the answer back out of the pixels is what makes these cases proof
/// rather than a restatement of the row's own arithmetic. `build` places the
/// run, so the label and the trailing caption are asserted the same way.
///
/// The host font stub paints every scalar as a solid block of its own
/// advance, so two runs of equal drawn extent are indistinguishable here;
/// each case below picks text whose shorter candidates cannot paint the same
/// extent.
fn drawn_run(text: &str, theme: &Theme, build: impl Fn(&str) -> ListRow) -> Option<String> {
    let want = row_surface(&build(text), theme, Scale::ONE);
    text.char_indices()
        .map(|(at, _)| at)
        .chain(core::iter::once(text.len()))
        .flat_map(|end| {
            [
                String::from(&text[..end]),
                format!("{}{ELLIPSIS}", &text[..end]),
            ]
        })
        .find(|candidate| {
            row_surface(&build(candidate), theme, Scale::ONE).pixels() == want.pixels()
        })
}

/// A favourite place whose name is far wider than the rail that lists it.
const LONG_PLACE: &str = "Very-Long-Favourite-Place-Name-That-Cannot-Fit";

#[test]
fn list_row_marks_a_label_it_had_to_cut() {
    let theme = Theme::dark();
    let build = |text: &str| ListRow::new(text);
    let drawn = drawn_run(LONG_PLACE, &theme, build).expect("the row drew a label");
    assert!(drawn.ends_with(ELLIPSIS), "{drawn:?} carries no mark");
    let shown = drawn.trim_end_matches(ELLIPSIS);
    assert!(LONG_PLACE.starts_with(shown), "{drawn:?} is not a prefix");
    assert_ne!(shown, LONG_PLACE, "the name did not need cutting");
}

#[test]
fn list_row_leaves_a_label_that_fits_unmarked() {
    let theme = Theme::dark();
    let build = |text: &str| ListRow::new(text);
    let drawn = drawn_run("Home", &theme, build).expect("the row drew a label");
    assert_eq!(drawn, "Home");
}

#[test]
fn list_row_marks_a_trailing_caption_it_had_to_cut() {
    let theme = Theme::dark();
    let build = |text: &str| ListRow::new("").with_trailing(text);
    let drawn = drawn_run(LONG_PLACE, &theme, build).expect("the row drew a caption");
    assert!(drawn.ends_with(ELLIPSIS), "{drawn:?} carries no mark");
    assert!(LONG_PLACE.starts_with(drawn.trim_end_matches(ELLIPSIS)));
}

#[test]
fn a_row_too_narrow_for_even_the_mark_draws_no_text() {
    let theme = Theme::dark();
    let on = premul(theme.palette().on_surface);
    let row = ListRow::new(LONG_PLACE).with_trailing("9.9 GB");
    let narrow = |w: u32| {
        let mut surface = Surface::new(W, H).expect("surface");
        row.render(
            &mut surface,
            Rect::new(0, 0, w, H),
            Scale::ONE,
            &theme,
            &mut NoArtwork,
            None,
        );
        has_pixel(&surface, on)
    };
    // Every width up to the mark's own is swept, so the degenerate ones are
    // exercised rather than assumed: none may draw, and none may panic.
    for w in 0..=font().text_width(ELLIPSIS) {
        assert!(!narrow(w), "a {w}px row drew text it cannot hold");
    }
    assert!(narrow(W), "the full-width row drew nothing");
}

// --- Owner-supplied artwork --------------------------------------------
//
// A list row, a card, and a taskbar item all draw their icon through the one
// shared slot painter, so the rule is proven here for the collection controls:
// artwork the owner supplies is blitted, its absence falls back to the
// built-in class glyph, and artwork sized differently from the slot is centred
// in it rather than anchored to a corner.

/// A lookup that answers nothing and notes which of `named` each request
/// was, so a test can hold what a row asks for to what it says it asks for.
struct Asked<'a> {
    named: &'a [(IconKind, u32)],
    asked: Vec<Option<usize>>,
}

impl IconArtwork for Asked<'_> {
    fn artwork(&mut self, request: IconRequest<'_>, side: u32) -> Option<IconPicture<'_>> {
        let at = self
            .named
            .iter()
            .position(|&(kind, at)| IconRequest::kind(kind) == request && at == side);
        self.asked.push(at);
        None
    }
}

#[test]
fn a_row_asks_its_lookup_for_exactly_the_glyphs_it_names() {
    let theme = Theme::dark();
    let bounds = Rect::new(0, 0, W, H);
    let row = ListRow::new("home")
        .with_icon(IconKind::Folder)
        .with_mark(IconKind::Secured);
    let named: Vec<_> = row.glyphs(bounds, Scale::ONE, &theme).collect();
    assert_eq!(named.len(), 2, "the icon and the mark");
    let mut lookup = Asked {
        named: &named,
        asked: Vec::new(),
    };
    let mut surface = Surface::new(W, H).expect("surface");
    row.render(&mut surface, bounds, Scale::ONE, &theme, &mut lookup, None);
    assert_eq!(
        lookup.asked,
        [Some(0), Some(1)],
        "each at the side it names"
    );

    lookup.asked.clear();
    let art = artwork(named[0].1, ART);
    let own = Some(IconPicture::coloured(&art));
    row.render(&mut surface, bounds, Scale::ONE, &theme, &mut lookup, own);
    assert_eq!(
        lookup.asked,
        [Some(1)],
        "an owner's own picture is not asked for"
    );
}

#[test]
fn list_row_blits_supplied_artwork_and_falls_back_to_the_glyph_without_it() {
    let theme = Theme::dark();
    let bounds = Rect::new(0, 0, W, H);
    // An empty label so the only content in the render is the icon itself.
    let row = ListRow::new("").with_icon(IconKind::Text);
    let side = row.icon_side(bounds, Scale::ONE, &theme);
    assert!(side > 0, "the row reserves an icon column");

    let art = artwork(side, ART);
    let mut with = Surface::new(W, H).expect("surface");
    row.render(
        &mut with,
        bounds,
        Scale::ONE,
        &theme,
        &mut NoArtwork,
        Some(IconPicture::coloured(&art)),
    );
    let drawn = bbox(&with, ART.premultiply()).expect("artwork drawn");
    // Slot-sized artwork fills exactly the column the row advertised.
    assert_eq!(drawn.2 + 1 - drawn.0, side);
    assert_eq!(drawn.3 + 1 - drawn.1, side);

    // Without artwork the same row draws its built-in glyph instead…
    let glyph = row_surface(&row, &theme, Scale::ONE);
    assert!(!has_pixel(&glyph, ART.premultiply()));
    assert!(has_pixel(&glyph, premul(theme.palette().on_surface)));
    // …and a row carrying no icon draws neither.
    let bare = row_surface(&ListRow::new(""), &theme, Scale::ONE);
    assert!(!has_pixel(&bare, premul(theme.palette().on_surface)));
}

#[test]
fn a_row_with_no_icon_ignores_supplied_artwork() {
    let theme = Theme::dark();
    let art = artwork(8, ART);
    let mut s = Surface::new(W, H).expect("surface");
    ListRow::new("Documents").render(
        &mut s,
        Rect::new(0, 0, W, H),
        Scale::ONE,
        &theme,
        &mut NoArtwork,
        Some(IconPicture::coloured(&art)),
    );
    assert!(!has_pixel(&s, ART.premultiply()));
}

// --- Column alignment invariant (spec §11.13) --------------------------

/// The leftmost x column of a `W`×`H` surface that holds a pixel of `want`.
fn first_col(surface: &Surface, want: Pixel) -> Option<u32> {
    (0..W).find(|&x| (0..H).any(|y| surface.get(x, y) == Some(want)))
}

/// A `W`×`H` render of `row` laid out across `columns` at the unscaled
/// desktop, the counterpart of [`row_surface`]/[`header_surface`] so no table
/// case restates the render call it is really asserting about.
fn table_surface(row: &TableRow, theme: &Theme, columns: &[u32]) -> Surface {
    let mut surface = Surface::new(W, H).expect("surface");
    row.render(
        &mut surface,
        Rect::new(0, 0, W, H),
        Scale::ONE,
        theme,
        columns,
        None,
    );
    surface
}

#[test]
fn table_row_content_does_not_shift_when_selected() {
    let theme = Theme::dark();
    let on = premul(theme.palette().on_surface);
    let unselected = {
        let row = TableRow::new(vec![TableCell::new("X")]);
        first_col(&table_surface(&row, &theme, &[W]), on).expect("text drawn")
    };
    let selected = {
        let row = TableRow::new(vec![TableCell::new("X")])
            .with_state(ControlState::idle().with_selection(SelectionState::Selected));
        first_col(&table_surface(&row, &theme, &[W]), on).expect("text drawn")
    };
    assert_eq!(
        unselected, selected,
        "a selected row's content must not shift ({unselected} vs {selected})"
    );
}

#[test]
fn a_bead_bearing_rows_inner_column_is_painted_where_an_idle_rows_is() {
    // Regression test, read from the paint rather than from any query: the
    // trailing Signal Bead band is reserved unconditionally, so the *inner*
    // column boundaries a row's declared widths are scaled into must not move
    // when the row starts drawing a bead. Before the fix the band was
    // subtracted only when a bead actually drew, which rescaled every column
    // of a denied row and slid this one eight pixels leftward.
    let theme = Theme::dark();
    let on = premul(theme.palette().on_surface);
    // Only the middle cell carries text, so the leftmost emphasised mark *is*
    // where the second column's content begins (a denied row's own bead draws
    // in the denied colour, never this one).
    let cells = || vec![TableCell::new(""), TableCell::new("B"), TableCell::new("")];
    let at = |row: &TableRow| {
        first_col(&table_surface(row, &theme, &COLUMNS), on).expect("the middle cell drew")
    };
    let idle = at(&TableRow::new(cells()));
    let denied = at(&TableRow::new(cells())
        .with_state(ControlState::idle().with_authority(AuthorityState::Denied)));
    assert_eq!(
        idle, denied,
        "a row that becomes denied must paint its inner columns unmoved ({idle} vs {denied})"
    );
}

#[test]
fn table_row_cell_rects_are_unaffected_by_a_state_that_adds_a_trailing_bead() {
    // Regression test: the trailing Signal Bead band must be reserved
    // unconditionally, so a row that merely becomes denied (and so starts
    // drawing a bead) must not shift any column relative to the same row
    // idle. Before the fix this failed because the bead band was only
    // subtracted from the content width when a bead actually drew.
    let theme = Theme::dark();
    let bounds = Rect::new(0, 0, W, H);
    let cells = || {
        vec![
            TableCell::new("A"),
            TableCell::new("B"),
            TableCell::new("C"),
        ]
    };
    let idle = TableRow::new(cells());
    let denied = TableRow::new(cells())
        .with_state(ControlState::idle().with_authority(AuthorityState::Denied));

    assert_eq!(
        idle.cell_rects(bounds, Scale::ONE, &theme, &COLUMNS),
        denied.cell_rects(bounds, Scale::ONE, &theme, &COLUMNS),
        "a row that becomes denied must not shift any column"
    );
}

#[test]
fn a_denied_rows_columns_still_align_with_the_header_above_it() {
    // Regression test: the header reserves the identical span through
    // `row_content_span`, so a row's own bead-bearing state must not pull its
    // columns out of step with the header naming them.
    let theme = Theme::dark();
    let header = three_columns();
    let bounds = Rect::new(0, 0, W, H);
    let row = TableRow::new(vec![
        TableCell::new("A"),
        TableCell::new("B"),
        TableCell::new("C"),
    ])
    .with_state(ControlState::idle().with_authority(AuthorityState::Denied));

    let rects = row.cell_rects(bounds, Scale::ONE, &theme, &COLUMNS);
    assert_eq!(rects.len(), COLUMNS.len());
    for (i, rect) in rects.iter().enumerate() {
        let (start, end) =
            column_x_range(&header, &theme, &COLUMNS, i).unwrap_or_else(|| panic!("column {i}"));
        assert_eq!(
            rect.left(),
            xi(start),
            "column {i}'s start must match the header"
        );
        assert_eq!(
            rect.width,
            end - start,
            "column {i}'s width must match the header"
        );
    }
}

#[test]
fn table_row_cell_rects_match_where_render_draws_the_cells() {
    let theme = Theme::dark();
    let bounds = Rect::new(0, 0, W, H);
    let row = TableRow::new(vec![
        TableCell::new("Name"),
        TableCell::new("Type"),
        TableCell::numeric("128"),
    ]);
    let rects = row.cell_rects(bounds, Scale::ONE, &theme, &COLUMNS);
    assert_eq!(rects.len(), COLUMNS.len());

    let surface = table_surface(&row, &theme, &COLUMNS);
    let start = first_col(&surface, premul(theme.palette().on_surface)).expect("first cell drawn");
    assert!(
        rects[0].contains(Point::new(xi(start), xi(H / 2))),
        "the first cell's own text must fall inside the rect `cell_rects` reports for it"
    );
}

/// The span a cell's *text* occupies is inside its column, past the leading
/// icon — which is what an overlay laid over the text needs, and what the
/// whole-column rect is not.
#[test]
fn table_row_cell_text_rect_is_where_render_draws_that_cells_glyphs() {
    let theme = Theme::dark();
    let bounds = Rect::new(0, 0, W, H);
    let row = TableRow::new(vec![
        TableCell::new("Name").with_icon(IconKind::Text),
        TableCell::new("Type"),
        TableCell::numeric("128"),
    ]);
    let column = row.cell_rects(bounds, Scale::ONE, &theme, &COLUMNS)[0];
    let text = row
        .cell_text_rect(bounds, Scale::ONE, &theme, &COLUMNS, 0)
        .expect("the first cell seats its text");
    assert!(
        text.left() > column.left() && text.right() <= column.right(),
        "the text span lies inside its own column"
    );

    // A cell with no icon starts its text further left than one with, which
    // is the very reservation the whole-column rect cannot express.
    let bare = TableRow::new(vec![
        TableCell::new("Name"),
        TableCell::new("Type"),
        TableCell::numeric("128"),
    ]);
    let bare_text = bare
        .cell_text_rect(bounds, Scale::ONE, &theme, &COLUMNS, 0)
        .expect("the first cell seats its text");
    assert!(
        bare_text.left() < text.left(),
        "the icon slot is carved out of the text's own budget"
    );

    // And the glyphs that cell's paint actually laid down start inside the
    // span it reports. Read from the row with no icon, because an icon is
    // tinted in the same foreground and would be the first column found.
    let surface = table_surface(&bare, &theme, &COLUMNS);
    let start = first_col(&surface, premul(theme.palette().on_surface)).expect("the name drawn");
    assert!(
        bare_text.contains(Point::new(xi(start), xi(H / 2))),
        "the drawn name falls inside the span `cell_text_rect` reports"
    );

    // Bounds that seat no content at all, and a cell the row does not have,
    // each report nothing rather than a guess.
    assert!(row
        .cell_text_rect(Rect::new(0, 0, 1, 1), Scale::ONE, &theme, &COLUMNS, 0)
        .is_none());
    assert!(row
        .cell_text_rect(bounds, Scale::ONE, &theme, &COLUMNS, 9)
        .is_none());
}

#[test]
fn table_row_cell_rects_degrades_when_bounds_cannot_seat_them() {
    let theme = Theme::dark();
    let row = TableRow::new(vec![TableCell::new("A"), TableCell::new("B")]);
    let too_small = Rect::new(0, 0, 1, 1);
    assert!(
        row.cell_rects(too_small, Scale::ONE, &theme, &[100, 100])
            .is_empty(),
        "bounds with no room for content produce no cell rects"
    );
    let off_surface = Rect::new(-5, 0, W, H);
    assert!(row
        .cell_rects(off_surface, Scale::ONE, &theme, &[100, 100])
        .is_empty());
}

// --- TableCell / TableRow (spec §11.13–§11.14) -------------------------

#[test]
fn table_cell_alignment_defaults() {
    assert_eq!(TableCell::new("a").align(), CellAlign::Leading);
    assert_eq!(TableCell::numeric("42").align(), CellAlign::Trailing);
    assert_eq!(
        TableCell::new("c").with_align(CellAlign::Center).align(),
        CellAlign::Center
    );
}

#[test]
fn table_row_draws_all_cells() {
    let theme = Theme::dark();
    let row = TableRow::new(vec![
        TableCell::new("Name"),
        TableCell::new("Type"),
        TableCell::numeric("128"),
    ]);
    let surface = table_surface(&row, &theme, &[100, 80, 60]);
    assert!(has_pixel(&surface, premul(theme.palette().on_surface)));
}

#[test]
fn table_cell_specific_state_shows_its_bead() {
    let theme = Theme::dark();
    let row = TableRow::new(vec![
        TableCell::new("ok"),
        TableCell::new("bad")
            .with_state(ControlState::idle().with_authority(AuthorityState::Denied)),
    ]);
    let surface = table_surface(&row, &theme, &[120, 120]);
    assert!(has_pixel(&surface, premul(theme.palette().denied)));
}

// --- A cell's leading identity icon (spec §11.14) ----------------------
//
// The icon is tinted with the very foreground its text is drawn in, so what
// adding it changed reads as the *difference* between two renders rather than
// as a colour of its own. The cases below therefore measure position: where
// the changed pixels are, and how far the text moved.

/// The bounding box `(min_x, min_y, max_x, max_y)` of every pixel that differs
/// between two same-sized renders, or `None` when they are identical.
fn diff_bbox(a: &Surface, b: &Surface) -> Option<(u32, u32, u32, u32)> {
    let mut found: Option<(u32, u32, u32, u32)> = None;
    for y in 0..a.height().min(b.height()) {
        for x in 0..a.width().min(b.width()) {
            if a.get(x, y) == b.get(x, y) {
                continue;
            }
            found = Some(match found {
                None => (x, y, x, y),
                Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x), y1.max(y)),
            });
        }
    }
    found
}

/// An `i32` surface coordinate as a `u32` (a laid-out column never starts off
/// the left of the surface).
fn xu(v: i32) -> u32 {
    u32::try_from(v).expect("a laid-out column starts on the surface")
}

/// The `(cell rect, padding, icon side)` a one-cell row laid out across the
/// whole width gives its cell under `theme` — read from the row's own
/// `cell_rects` and the same public theme/font metrics the cell sizes its
/// icon slot from, so a case never re-derives the layout it checks.
fn icon_slot(row: &TableRow, theme: &Theme, columns: &[u32]) -> (Rect, u32, u32) {
    let rect = row
        .cell_rects(Rect::new(0, 0, W, H), Scale::ONE, theme, columns)
        .first()
        .copied()
        .expect("the first column is laid out");
    let pad = Scale::ONE
        .scale_length(theme.metrics().control_inset)
        .max(1);
    (rect, pad, font().glyph_height().min(rect.height))
}

#[test]
fn table_cell_icon_defaults() {
    assert_eq!(
        TableCell::new("a").icon(),
        None,
        "a cell carries an icon only when asked for one"
    );
    assert_eq!(
        TableCell::new("a").with_icon(IconKind::Text).icon(),
        Some(IconKind::Text)
    );
    let numeric = TableCell::numeric("42").with_icon(IconKind::Disk);
    assert_eq!(numeric.icon(), Some(IconKind::Disk));
    assert_eq!(numeric.text(), "42");
    assert_eq!(
        numeric.align(),
        CellAlign::Trailing,
        "an icon is not an alignment; it sits ahead of the text either way"
    );
}

#[test]
fn a_cell_icon_draws_ahead_of_its_text_at_every_alignment() {
    let theme = Theme::dark();
    let on = premul(theme.palette().on_surface);
    for align in [CellAlign::Leading, CellAlign::Center, CellAlign::Trailing] {
        let plain = TableRow::new(vec![TableCell::new("Ag").with_align(align)]);
        let iconed = TableRow::new(vec![TableCell::new("Ag")
            .with_align(align)
            .with_icon(IconKind::Text)]);
        let bare = table_surface(&plain, &theme, &[W]);
        let with = table_surface(&iconed, &theme, &[W]);
        let (rect, pad, side) = icon_slot(&iconed, &theme, &[W]);
        let left = xu(rect.left()) + pad;

        // The icon takes its slot plus the gap before the text out of the
        // text's budget, so the text's own trailing ink moves by exactly what
        // each alignment implies: a leading cell by the whole reservation, a
        // centred one by half of it, a trailing one not at all.
        let reserved = side + pad;
        let shift = match align {
            CellAlign::Leading => reserved,
            CellAlign::Center => reserved / 2,
            CellAlign::Trailing => 0,
        };
        let (bare_min, _, bare_max, _) = bbox(&bare, on).expect("the text alone drew");
        let (_, _, with_max, _) = bbox(&with, on).expect("the iconed cell drew");
        assert_eq!(
            with_max,
            bare_max + shift,
            "{align:?}: the icon must displace the text by its reservation, no more"
        );

        let (dx0, _, dx1, _) = diff_bbox(&bare, &with).expect("the icon reached the surface");
        assert!(
            dx0 >= left && dx0 < left + side,
            "{align:?}: the icon draws on the cell's own leading slot ({dx0} outside {left}..{})",
            left + side
        );
        assert!(
            dx1 < xu(rect.left()) + rect.width,
            "{align:?}: nothing the icon draws may overflow its column"
        );
        if align != CellAlign::Trailing {
            continue;
        }
        // A trailing-aligned cell's text stays pinned to its trailing edge, so
        // the icon slot is the *only* thing that changed — proof the icon is
        // ahead of the text rather than drawn over it.
        assert!(
            dx1 < left + side,
            "a trailing cell's icon changes its leading slot alone"
        );
        assert!(
            dx0 < bare_min,
            "and puts ink ahead of where the text alone began"
        );
    }
}

#[test]
fn a_cell_icon_too_big_for_its_column_is_omitted_rather_than_overlapping_the_text() {
    let theme = Theme::dark();
    let on = premul(theme.palette().on_surface);
    let plain = TableRow::new(vec![TableCell::new("ab"), TableCell::new("next")]);
    let iconed = TableRow::new(vec![
        TableCell::new("ab").with_icon(IconKind::Text),
        TableCell::new("next"),
    ]);
    // The declared widths sum to the content width, so the first column is
    // laid out at exactly the width named here.
    let (content, pad, side) = icon_slot(&plain, &theme, &[1]);
    let content_w = content.width;
    // A cell seats its icon only when its own padding, the slot, the gap
    // after it, and the trailing padding all still fit: `3 × pad + side` is
    // the widest column that cannot, and a slot's width past it comfortably
    // can.
    let cramped = pad * 3 + side;
    let roomy = cramped + side;
    assert!(roomy < content_w, "both column widths fit the row");

    let narrow = [cramped, content_w - cramped];
    let bare = table_surface(&plain, &theme, &narrow);
    let with = table_surface(&iconed, &theme, &narrow);
    assert!(
        has_pixel(&bare, on),
        "the cramped column still draws its text, so the icon's absence is the icon's own doing"
    );
    assert_eq!(
        diff_bbox(&bare, &with),
        None,
        "a column too narrow to seat the icon omits it entirely rather than \
         overlapping the text or overflowing the column"
    );

    let wide = [roomy, content_w - roomy];
    let bare = table_surface(&plain, &theme, &wide);
    let with = table_surface(&iconed, &theme, &wide);
    let (rect, _, _) = icon_slot(&iconed, &theme, &wide);
    let (dx0, _, dx1, _) = diff_bbox(&bare, &with).expect("a roomy column draws the icon");
    assert!(
        dx0 >= xu(rect.left()) && dx1 < xu(rect.left()) + rect.width,
        "the icon stays inside its own column, never reaching the next one"
    );
}

#[test]
fn a_cell_icon_reads_in_both_themes_and_under_heavy_contrast() {
    for theme in [Theme::dark(), Theme::light(), high_contrast()] {
        // Trailing-aligned, so the text stays put and the only difference
        // between the two renders is the icon itself.
        let plain = TableRow::new(vec![TableCell::numeric("42")]);
        let iconed = TableRow::new(vec![TableCell::numeric("42").with_icon(IconKind::Disk)]);
        let bare = table_surface(&plain, &theme, &[W]);
        let with = table_surface(&iconed, &theme, &[W]);
        // The heavier-contrast path doubles the leading rails, so the content
        // span — and with it the icon slot — moves; reading the slot back from
        // the row keeps the case honest about where it should now be.
        let (rect, pad, side) = icon_slot(&iconed, &theme, &[W]);
        let left = xu(rect.left()) + pad;
        let (dx0, _, dx1, _) = diff_bbox(&bare, &with).expect("the icon reads in every theme");
        assert!(
            dx0 >= left && dx1 < left + side,
            "the icon follows its theme's own content span ({dx0}..={dx1} outside {left}..{})",
            left + side
        );
    }
}

#[test]
fn a_cell_icon_never_changes_the_column_geometry() {
    let theme = Theme::dark();
    let bounds = Rect::new(0, 0, W, H);
    let cells = || {
        vec![
            TableCell::new("A"),
            TableCell::new("B"),
            TableCell::numeric("3"),
        ]
    };
    let plain = TableRow::new(cells());
    let iconed = TableRow::new(
        cells()
            .into_iter()
            .map(|cell| cell.with_icon(IconKind::Folder))
            .collect(),
    );
    let rects = iconed.cell_rects(bounds, Scale::ONE, &theme, &COLUMNS);
    assert_eq!(
        plain.cell_rects(bounds, Scale::ONE, &theme, &COLUMNS),
        rects,
        "an icon lives inside a cell; it may not move a column boundary"
    );
    let header = three_columns();
    for (i, rect) in rects.iter().enumerate() {
        let (start, end) =
            column_x_range(&header, &theme, &COLUMNS, i).unwrap_or_else(|| panic!("column {i}"));
        assert_eq!(
            (rect.left(), rect.width),
            (xi(start), end - start),
            "column {i} of an iconed row still spans exactly what the header names"
        );
    }
}

#[test]
fn table_row_selection_and_activation() {
    let theme = Theme::dark();
    let mut row = TableRow::new(vec![TableCell::new("r")]);
    row.set_selected(true);
    assert!(row.is_selected());
    assert!(has_pixel(
        &table_surface(&row, &theme, &[W]),
        premul(theme.palette().accent)
    ));
    let bounds = Rect::new(0, 0, W, H);
    assert_eq!(row.on_pointer(&moved(40, 14), bounds, &mut sink()), None);
    assert_eq!(row.on_pointer(&PRESS, bounds, &mut sink()), None);
    assert_eq!(
        row.on_pointer(&RELEASE, bounds, &mut sink()),
        Some(RowAction::Activated)
    );
}

// --- TableHeader (spec §11.14) -----------------------------------------

/// The declared column widths a header and its rows are laid out across.
const COLUMNS: [u32; 3] = [100, 80, 60];

/// A `u32` coordinate as an `i32` (test coordinates always fit).
fn xi(v: u32) -> i32 {
    i32::try_from(v).expect("coordinate fits in i32")
}

fn three_columns() -> TableHeader {
    TableHeader::new(vec![
        HeaderColumn::new("Name"),
        HeaderColumn::new("Kind"),
        HeaderColumn::new("Size").with_align(CellAlign::Trailing),
    ])
}

fn header_surface(header: &TableHeader, theme: &Theme, scale: Scale, columns: &[u32]) -> Surface {
    let mut surface = Surface::new(W, H).expect("surface");
    header.render(&mut surface, Rect::new(0, 0, W, H), scale, theme, columns);
    surface
}

/// Whether nothing at all was painted — every pixel is still an untouched
/// surface's.
fn is_blank(surface: &Surface) -> bool {
    let blank = Surface::new(surface.width(), surface.height()).expect("blank surface");
    surface.pixels() == blank.pixels()
}

/// The half-open x range over which `column_at` reports `index`, read from the
/// header's own hit test so a test never re-derives the layout it checks.
fn column_x_range(
    header: &TableHeader,
    theme: &Theme,
    columns: &[u32],
    index: usize,
) -> Option<(u32, u32)> {
    let bounds = Rect::new(0, 0, W, H);
    let hit = |x: u32| {
        header.column_at(
            bounds,
            Scale::ONE,
            theme,
            columns,
            Point::new(xi(x), xi(H / 2)),
        )
    };
    let start = (0..W).find(|&x| hit(x) == Some(index))?;
    let end = (start..W).find(|&x| hit(x) != Some(index)).unwrap_or(W);
    Some((start, end))
}

/// The number of `want` pixels in the upper and lower halves of their own
/// bounding box.
///
/// This is how a caret's direction reads: a chevron's wide base is its flat
/// edge, so one pointing up is bottom-heavy and one pointing down top-heavy.
///
/// The two halves are counted the same number of rows deep from each end, so
/// the comparison measures the shape rather than the split. An odd row count
/// leaves a centre row belonging to neither half: charging it to one side
/// would make a bottom-heavy triangle three rows tall (two, four then five
/// pixels wide) report six above against five below and read as pointing the
/// wrong way.
fn halves(surface: &Surface, want: Pixel) -> Option<(usize, usize)> {
    let (_, y0, _, y1) = bbox(surface, want)?;
    let rows = y1 - y0 + 1;
    let deep = rows / 2;
    let row = |at: u32| {
        (0..surface.width())
            .filter(|&x| surface.get(x, at) == Some(want))
            .count()
    };
    let upper = (y0..y0 + deep).map(row).sum();
    let lower = ((y1 + 1 - deep)..=y1).map(row).sum();
    Some((upper, lower))
}

#[test]
fn header_column_defaults() {
    let column = HeaderColumn::new("Name");
    assert_eq!(column.title(), "Name");
    assert_eq!(column.align(), CellAlign::Leading);
    assert!(
        column.is_sortable(),
        "most columns are meaningful to order by, so a column opts out rather than in"
    );
    assert_eq!(column.state(), ControlState::idle());
    assert!(!HeaderColumn::fixed("Actions").is_sortable());
    assert_eq!(
        HeaderColumn::new("Size")
            .with_align(CellAlign::Trailing)
            .align(),
        CellAlign::Trailing
    );
    let mut column = HeaderColumn::new("Name").with_state(ControlState::disabled());
    assert_eq!(column.state(), ControlState::disabled());
    column.set_state(ControlState::idle());
    assert_eq!(column.state(), ControlState::idle());

    let mut header = three_columns();
    assert_eq!(header.columns().len(), 3);
    assert_eq!(header.sort(), None);
    assert_eq!(header.focus(), None);
    header.columns_mut()[1].set_state(ControlState::disabled());
    assert_eq!(header.columns()[1].state(), ControlState::disabled());
}

#[test]
fn a_header_column_spans_exactly_the_row_cell_beneath_it() {
    let theme = Theme::dark();
    let denied = ControlState::idle().with_authority(AuthorityState::Denied);
    // A denied column marks its own trailing edge, so the two marks pin where
    // columns 1 and 2 end; a leading-aligned glyph pins where column 0 begins.
    let row = TableRow::new(vec![
        TableCell::new("A"),
        TableCell::new("B").with_state(denied),
        TableCell::new("C").with_state(denied),
    ]);
    let header = TableHeader::new(vec![
        HeaderColumn::new("A"),
        HeaderColumn::new("B").with_state(denied),
        HeaderColumn::new("C").with_state(denied),
    ]);
    let beneath = table_surface(&row, &theme, &COLUMNS);
    let above = header_surface(&header, &theme, Scale::ONE, &COLUMNS);

    let mark = premul(theme.palette().denied);
    let row_marks = bbox(&beneath, mark).expect("the row's Authority Marks");
    assert_eq!(
        bbox(&above, mark),
        Some(row_marks),
        "a header column must end exactly where the cell beneath it does"
    );
    assert_eq!(
        first_col(&above, premul(theme.palette().on_surface_muted)),
        first_col(&beneath, premul(theme.palette().on_surface)),
        "…and begin exactly where that cell's content does"
    );
}

#[test]
fn a_first_press_sorts_ascending_and_the_next_flips_the_committed_order() {
    let theme = Theme::dark();
    let bounds = Rect::new(0, 0, W, H);
    let mut header = three_columns();
    let (start, end) = column_x_range(&header, &theme, &COLUMNS, 1).expect("column 1 laid out");
    let over = moved(xi(start + (end - start) / 2), xi(H / 2));

    assert_eq!(
        header.on_pointer(&over, bounds, Scale::ONE, &theme, &COLUMNS),
        None
    );
    assert_eq!(
        header.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &COLUMNS),
        None,
        "a press alone commits nothing"
    );
    assert_eq!(
        header.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &COLUMNS),
        Some(HeaderAction::Sort {
            column: 1,
            order: SortOrder::Ascending
        })
    );
    assert_eq!(
        header.sort(),
        None,
        "the header reports the request; only the owner commits it"
    );

    header.adopt_sort(Some((1, SortOrder::Ascending)));
    header.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &COLUMNS);
    assert_eq!(
        header.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &COLUMNS),
        Some(HeaderAction::Sort {
            column: 1,
            order: SortOrder::Descending
        }),
        "pressing the already-sorted column flips its order"
    );
}

#[test]
fn an_uncommitted_request_is_asked_again_rather_than_assumed_honoured() {
    let theme = Theme::dark();
    let bounds = Rect::new(0, 0, W, H);
    let mut header = three_columns();
    let (start, end) = column_x_range(&header, &theme, &COLUMNS, 0).expect("column 0 laid out");
    let over = moved(xi(start + (end - start) / 2), xi(H / 2));
    let ascending = Some(HeaderAction::Sort {
        column: 0,
        order: SortOrder::Ascending,
    });

    header.on_pointer(&over, bounds, Scale::ONE, &theme, &COLUMNS);
    header.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &COLUMNS);
    assert_eq!(
        header.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &COLUMNS),
        ascending
    );
    header.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &COLUMNS);
    assert_eq!(
        header.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &COLUMNS),
        ascending,
        "with no committed sort there is nothing to flip"
    );
}

#[test]
fn a_release_off_the_pressed_column_sorts_nothing() {
    let theme = Theme::dark();
    let bounds = Rect::new(0, 0, W, H);
    let mut header = three_columns();
    let first = column_x_range(&header, &theme, &COLUMNS, 0).expect("column 0 laid out");
    let third = column_x_range(&header, &theme, &COLUMNS, 2).expect("column 2 laid out");
    header.on_pointer(
        &moved(xi(first.0 + 2), xi(H / 2)),
        bounds,
        Scale::ONE,
        &theme,
        &COLUMNS,
    );
    header.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &COLUMNS);
    header.on_pointer(
        &moved(xi(third.0 + 2), xi(H / 2)),
        bounds,
        Scale::ONE,
        &theme,
        &COLUMNS,
    );
    assert_eq!(
        header.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &COLUMNS),
        None
    );
}

#[test]
fn a_fixed_disabled_or_denied_column_refuses_to_sort() {
    let theme = Theme::dark();
    let bounds = Rect::new(0, 0, W, H);
    let denied = ControlState::idle().with_authority(AuthorityState::Denied);
    let refusing = [
        HeaderColumn::fixed("Actions"),
        HeaderColumn::new("Locked").with_state(ControlState::disabled()),
        HeaderColumn::new("Secret").with_state(denied),
    ];
    for column in refusing {
        let mut header = TableHeader::new(vec![HeaderColumn::new("Name"), column]);
        let (start, end) = column_x_range(&header, &theme, &COLUMNS, 1).expect("column 1 laid out");
        let over = moved(xi(start + (end - start) / 2), xi(H / 2));
        header.on_pointer(&over, bounds, Scale::ONE, &theme, &COLUMNS);
        header.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &COLUMNS);
        assert_eq!(
            header.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &COLUMNS),
            None
        );
        header.set_focus(Some(1), bounds, Scale::ONE, &theme, &COLUMNS, &mut sink());
        assert_eq!(
            header.on_key(
                Key::Named(NamedKey::Enter),
                bounds,
                Scale::ONE,
                &theme,
                &COLUMNS,
                &mut sink()
            ),
            None
        );
        assert_eq!(
            header.on_key(
                Key::Char(' '),
                bounds,
                Scale::ONE,
                &theme,
                &COLUMNS,
                &mut sink()
            ),
            None
        );
        assert_eq!(header.sort(), None);
    }
}

#[test]
fn a_denied_column_draws_its_authority_mark() {
    let theme = Theme::dark();
    let denied = ControlState::idle().with_authority(AuthorityState::Denied);
    let header = TableHeader::new(vec![
        HeaderColumn::new("Name"),
        HeaderColumn::new("Secret").with_state(denied),
    ]);
    let surface = header_surface(&header, &theme, Scale::ONE, &COLUMNS);
    assert!(
        has_pixel(&surface, premul(theme.palette().denied)),
        "a denied column shows the Authority Mark the row family draws"
    );
}

#[test]
fn set_sort_refuses_an_out_of_range_or_unsortable_column() {
    let bounds = Rect::new(0, 0, W, H);
    let theme = Theme::dark();
    let mut header = TableHeader::new(vec![HeaderColumn::new("Name"), HeaderColumn::fixed("Act")]);

    // Both entry points apply the one admission rule, and a refusal reports
    // nothing because it changes nothing.
    let mut damage = sink();
    header.set_sort(
        Some((5, SortOrder::Ascending)),
        bounds,
        Scale::ONE,
        &theme,
        &COLUMNS,
        &mut damage,
    );
    assert_eq!(header.sort(), None);
    assert!(damage.is_empty(), "a refused sort reports nothing");

    header.adopt_sort(Some((5, SortOrder::Ascending)));
    assert_eq!(header.sort(), None, "an out-of-range column is refused");
    header.adopt_sort(Some((1, SortOrder::Ascending)));
    assert_eq!(header.sort(), None, "an unsortable column is refused");

    header.adopt_sort(Some((0, SortOrder::Descending)));
    assert_eq!(header.sort(), Some((0, SortOrder::Descending)));
    header.adopt_sort(Some((5, SortOrder::Ascending)));
    assert_eq!(
        header.sort(),
        Some((0, SortOrder::Descending)),
        "a refused request must not clamp onto another column, nor clear the real one"
    );
    header.adopt_sort(None);
    assert_eq!(header.sort(), None);
}

#[test]
fn the_sorted_column_alone_takes_the_emphasised_foreground() {
    let theme = Theme::dark();
    let muted = premul(theme.palette().on_surface_muted);
    let emphasised = premul(theme.palette().on_surface);
    let plain = header_surface(&three_columns(), &theme, Scale::ONE, &COLUMNS);
    assert!(has_pixel(&plain, muted), "titles read muted by default");
    assert!(!has_pixel(&plain, emphasised));

    let mut sorted = three_columns();
    sorted.adopt_sort(Some((1, SortOrder::Ascending)));
    let surface = header_surface(&sorted, &theme, Scale::ONE, &COLUMNS);
    assert!(has_pixel(&surface, emphasised));
    assert!(
        has_pixel(&surface, muted),
        "the columns that are not sorted stay muted"
    );
}

#[test]
fn a_sort_caret_reads_as_a_caret_at_the_unscaled_desktop() {
    let theme = Theme::dark();
    let emphasised = premul(theme.palette().on_surface);
    // An empty title leaves the caret as the only emphasised mark.
    let mut header = TableHeader::new(vec![HeaderColumn::new("")]);
    header.adopt_sort(Some((0, SortOrder::Ascending)));
    let surface = header_surface(&header, &theme, Scale::ONE, &[W]);
    let (x0, y0, x1, y1) = bbox(&surface, emphasised)
        .expect("a caret drawn only in coverage fringe is a grey smudge, not a mark");
    assert!(
        x1 - x0 >= 2 && y1 - y0 >= 1,
        "a triangle needs a base and a narrowing run before a direction reads: {} by {}",
        x1 - x0 + 1,
        y1 - y0 + 1
    );
    let (top, bottom) = halves(&surface, emphasised).expect("caret drawn");
    assert!(
        bottom > top,
        "an ascending caret reads upward at the plainest scale too ({top} vs {bottom})"
    );
}

#[test]
fn a_sort_caret_points_up_for_ascending_and_down_for_descending() {
    let theme = Theme::dark();
    let emphasised = premul(theme.palette().on_surface);
    // A denser scale gives the caret enough pixels for its direction to read
    // unambiguously; an empty title leaves it the only emphasised mark. The
    // surface is widened by the same factor, because a triple-density desktop
    // draws a table three times as wide in physical pixels — holding the width
    // at `W` would ask a header for a table 80 logical pixels across, which is
    // narrower than the caret's own square and so rightly draws no caret at
    // all.
    let scale = Scale::from_percent(300).expect("valid scale");
    let wide = W * 3;
    let tall = TableHeader::measured_height(scale, &theme);
    let caret = |order| {
        let mut header = TableHeader::new(vec![HeaderColumn::new("")]);
        header.adopt_sort(Some((0, order)));
        let mut surface = Surface::new(wide, tall).expect("surface");
        header.render(
            &mut surface,
            Rect::new(0, 0, wide, tall),
            scale,
            &theme,
            &[wide],
        );
        halves(&surface, emphasised).expect("caret drawn")
    };
    let (up_top, up_bottom) = caret(SortOrder::Ascending);
    assert!(
        up_bottom > up_top,
        "an ascending caret points up, so its wide base sits low ({up_top} vs {up_bottom})"
    );
    let (down_top, down_bottom) = caret(SortOrder::Descending);
    assert!(
        down_top > down_bottom,
        "a descending caret points down, so its wide base sits high ({down_top} vs {down_bottom})"
    );
}

#[test]
fn a_sort_caret_sits_on_the_side_the_alignment_implies() {
    let theme = Theme::dark();
    let emphasised = premul(theme.palette().on_surface);
    for (align, leading_side) in [
        (CellAlign::Leading, false),
        (CellAlign::Center, false),
        (CellAlign::Trailing, true),
    ] {
        // An empty title leaves the caret as the only emphasised mark.
        let mut header = TableHeader::new(vec![HeaderColumn::new("").with_align(align)]);
        header.adopt_sort(Some((0, SortOrder::Ascending)));
        let surface = header_surface(&header, &theme, Scale::ONE, &[W]);
        let (x0, _, x1, _) = bbox(&surface, emphasised).expect("caret drawn");
        let (start, end) = column_x_range(&header, &theme, &[W], 0).expect("column laid out");
        let middle = start + (end - start) / 2;
        if leading_side {
            assert!(
                x1 < middle,
                "a trailing-aligned title hugs its trailing edge, so the caret takes the other side"
            );
        } else {
            assert!(
                x0 > middle,
                "a title read left to right leads toward the caret at its trailing edge"
            );
        }
    }
}

#[test]
fn a_sort_caret_shortens_its_title_rather_than_overlapping_it() {
    let theme = Theme::dark();
    let long = "Modified at a very long moment indeed";
    let count = |header: &TableHeader, want| {
        header_surface(header, &theme, Scale::ONE, &[W])
            .pixels()
            .iter()
            .filter(|&&pixel| pixel == want)
            .count()
    };
    let sorted = |title: &str| {
        let mut header = TableHeader::new(vec![HeaderColumn::new(title)]);
        header.adopt_sort(Some((0, SortOrder::Ascending)));
        header
    };
    let emphasised = premul(theme.palette().on_surface);
    // The caret is identical in both sorted renders, so the difference is the
    // title's own ink.
    let with_title = count(&sorted(long), emphasised);
    let caret_only = count(&sorted(""), emphasised);
    let beside_caret = with_title.saturating_sub(caret_only);
    assert!(beside_caret > 0, "the title still draws beside the caret");
    assert!(
        beside_caret
            < count(
                &TableHeader::new(vec![HeaderColumn::new(long)]),
                premul(theme.palette().on_surface_muted)
            ),
        "the caret's slot comes out of the title's own width, never over the title"
    );
}

#[test]
fn the_keyboard_moves_focus_across_columns_and_sorts_the_focused_one() {
    let theme = Theme::dark();
    let bounds = Rect::new(0, 0, W, H);
    let mut header = three_columns();
    let key = |header: &mut TableHeader, key: Key| {
        header.on_key(key, bounds, Scale::ONE, &theme, &COLUMNS, &mut sink())
    };
    key(&mut header, Key::Named(NamedKey::Right));
    assert_eq!(header.focus(), Some(0));
    key(&mut header, Key::Named(NamedKey::Right));
    assert_eq!(header.focus(), Some(1));
    key(&mut header, Key::Named(NamedKey::End));
    assert_eq!(header.focus(), Some(2));
    key(&mut header, Key::Named(NamedKey::Right));
    assert_eq!(header.focus(), Some(0), "…and wraps at the ends");
    key(&mut header, Key::Named(NamedKey::Left));
    assert_eq!(header.focus(), Some(2));
    key(&mut header, Key::Named(NamedKey::Home));
    assert_eq!(header.focus(), Some(0));

    let ascending = Some(HeaderAction::Sort {
        column: 0,
        order: SortOrder::Ascending,
    });
    assert_eq!(key(&mut header, Key::Char(' ')), ascending);
    assert_eq!(key(&mut header, Key::Named(NamedKey::Enter)), ascending);
    assert!(
        has_pixel(
            &header_surface(&header, &theme, Scale::ONE, &COLUMNS),
            premul(theme.palette().rim_active)
        ),
        "the focused column wears the shared focus ring"
    );

    header.set_focus(Some(9), bounds, Scale::ONE, &theme, &COLUMNS, &mut sink());
    assert_eq!(header.focus(), None, "an out-of-range focus fails closed");
    assert_eq!(
        key(&mut header, Key::Named(NamedKey::Enter)),
        None,
        "with no focused column there is nothing to sort"
    );
    assert_eq!(
        key(&mut TableHeader::new(vec![]), Key::Named(NamedKey::Right)),
        None
    );
}

#[test]
fn degenerate_bounds_omit_the_header_rather_than_clipping_it() {
    let theme = Theme::dark();
    let header = three_columns();
    // The last case is narrower than the leading gutter and padding a row
    // reserves, so no column can be laid out at all.
    for (w, h) in [(0, H), (W, 0), (4, H)] {
        let bounds = Rect::new(0, 0, w, h);
        let mut surface = Surface::new(W, H).expect("surface");
        header.render(&mut surface, bounds, Scale::ONE, &theme, &COLUMNS);
        assert!(is_blank(&surface), "a header with no room draws nothing");
        assert_eq!(
            header.column_at(bounds, Scale::ONE, &theme, &COLUMNS, Point::new(1, 1)),
            None
        );
    }
    // An off-surface origin is refused rather than wrapped into the surface.
    let off = Rect::new(-4, -4, W, H);
    let mut surface = Surface::new(W, H).expect("surface");
    header.render(&mut surface, off, Scale::ONE, &theme, &COLUMNS);
    assert!(is_blank(&surface));
    assert_eq!(
        header.column_at(off, Scale::ONE, &theme, &COLUMNS, Point::new(1, 1)),
        None
    );
    // No declared widths means no columns to lay out.
    let empty = header_surface(&header, &theme, Scale::ONE, &[]);
    assert!(is_blank(&empty));
}

/// A header is a band of its own: the raised ground under its names, a
/// hairline under it parting it from the rows, and a divider where each column
/// after the first begins.
#[test]
fn a_header_stands_on_its_own_band_parted_from_its_rows() {
    for theme in [Theme::dark(), Theme::light()] {
        let header = three_columns();
        let surface = header_surface(&header, &theme, Scale::ONE, &COLUMNS);
        let palette = theme.palette();
        let at = |x, y| surface.get(x, y).expect("on the surface");
        assert_eq!(
            at(0, 1),
            premul(ground_fill(
                &theme,
                palette.surface_raised,
                ChromeLayer::Inlay
            )),
            "the band's ground"
        );
        assert_eq!(at(W / 2, H - 1), premul(palette.border), "the hairline");
        let (second, _) = column_x_range(&header, &theme, &COLUMNS, 1).expect("a second column");
        assert_eq!(at(second, H / 2), premul(palette.border), "the divider");
    }
}

#[test]
fn measured_height_never_reads_shorter_than_a_control() {
    let theme = Theme::dark();
    let one = TableHeader::measured_height(Scale::ONE, &theme);
    assert!(one >= Scale::ONE.scale_length(theme.metrics().control_height));
    let dense = Scale::from_percent(200).expect("valid scale");
    assert!(TableHeader::measured_height(dense, &theme) > one);
}

#[test]
fn a_header_reads_in_both_themes_and_under_heavy_contrast() {
    for theme in [Theme::dark(), Theme::light(), high_contrast()] {
        let mut header = three_columns();
        header.adopt_sort(Some((2, SortOrder::Descending)));
        header.set_focus(
            Some(0),
            Rect::new(0, 0, W, H),
            Scale::ONE,
            &theme,
            &COLUMNS,
            &mut sink(),
        );
        let surface = header_surface(&header, &theme, Scale::ONE, &COLUMNS);
        assert!(
            has_pixel(&surface, premul(theme.palette().on_surface_muted)),
            "an unsorted title stays muted in every theme"
        );
        assert!(
            has_pixel(&surface, premul(theme.palette().on_surface)),
            "the sorted column and its caret take the emphasised foreground"
        );
        assert!(
            has_pixel(&surface, premul(theme.palette().rim_active)),
            "the focus ring reads in every theme"
        );
    }
}

#[test]
fn hit_test_bookkeeping_is_invisible_to_a_table_header() {
    let theme = Theme::dark();
    let bounds = Rect::new(0, 0, W, H);
    let mut a = three_columns();
    let mut b = a.clone();
    a.on_pointer(
        &moved(OFF_A.0, OFF_A.1),
        bounds,
        Scale::ONE,
        &theme,
        &COLUMNS,
    );
    b.on_pointer(
        &moved(OFF_B.0, OFF_B.1),
        bounds,
        Scale::ONE,
        &theme,
        &COLUMNS,
    );
    assert_eq!(
        a, b,
        "a coordinate clear of the header is not a drawn property"
    );
    assert_eq!(
        header_surface(&a, &theme, Scale::ONE, &COLUMNS).pixels(),
        header_surface(&b, &theme, Scale::ONE, &COLUMNS).pixels(),
        "…and the two must therefore paint identically"
    );
}

// --- IconTile (spec §11.34) --------------------------------------------

const TW: u32 = 72;
const TH: u32 = 88;

const TILE: Rect = Rect::new(0, 0, TW, TH);

/// The layout [`IconTile::new`] divides a tile by: one name line.
const ONE_LINE: TileLayout = TileLayout::new(1);

/// The face a tile's name is set in.
fn name_font() -> BitmapFont {
    crate::paint::role_font(&Theme::dark(), Scale::ONE, TextRole::ItemLabel)
}

/// Paint a tile with the given state over a surface pre-filled with a colour no
/// palette uses, so any pixel still carrying it is one the tile left alone.
/// That is how "a resting tile paints no plate" is checked: the backdrop
/// survives everywhere the tile did not deliberately draw.
fn tile_over_backdrop(state: ControlState, theme: &Theme, art: Option<&Surface>) -> Surface {
    let mut s = Surface::new(TW, TH).expect("surface");
    s.fill(BEHIND);
    let tile = IconTile::new("Report.txt", IconKind::Text).with_state(state);
    tile.render(
        &mut s,
        TILE,
        Scale::ONE,
        theme,
        art.map(IconPicture::coloured),
    );
    s
}

/// A colour no theme palette uses, standing in for whatever lies behind a tile
/// (a window's surface, or the desktop wallpaper).
const BEHIND: Color = Color::rgb(0, 255, 128);

/// How many pixels still show [`BEHIND`] — how much of what lay behind the tile
/// is still visible through it. Counted rather than divided, so the assertions
/// below compare exact integers.
fn behind_pixels(surface: &Surface) -> usize {
    let want = BEHIND.premultiply();
    surface.pixels().iter().filter(|p| **p == want).count()
}

/// Where [`tile_over_backdrop`]'s tile paints its state: behind its name.
fn tile_plate(theme: &Theme) -> Rect {
    ONE_LINE
        .parts(TILE, Scale::ONE, theme, "Report.txt", Cut::End)
        .and_then(|parts| parts.name)
        .expect("the tile draws a name")
}

/// `body`'s left, top, right and bottom as surface pixels, the far two
/// exclusive.
fn edges(body: Rect) -> (u32, u32, u32, u32) {
    let at = |v: i32| u32::try_from(v).expect("on the surface");
    (
        at(body.left()),
        at(body.top()),
        at(body.right()),
        at(body.bottom()),
    )
}

/// A tile is what it draws — its picture and its name's lines, each with its
/// margin — so a short name leaves the tile's sides as ground, a name drawn on
/// one of two lines leaves the second line's space as ground, and the ground
/// beside a narrow picture above a wide name takes no press.
#[test]
fn a_tiles_parts_hug_its_picture_and_its_drawn_name() {
    let theme = Theme::dark();
    let two = TileLayout::new(2);
    let bounds = Rect::new(0, 0, 108, two.height_for(42, Scale::ONE, &theme));
    let core = two
        .core_rect(bounds, Scale::ONE, &theme)
        .expect("a picture");
    let name_of = |label: &str, cut| {
        let parts = two
            .parts(bounds, Scale::ONE, &theme, label, cut)
            .expect("the tile draws");
        assert_eq!(parts.picture, Some(core), "the picture is the core");
        parts.name.expect("a name")
    };

    let short = name_of("a.txt", Cut::End);
    assert!(short.width < bounds.width, "{short:?} fills the cell");
    assert!(
        short.left() > 0 && short.right() < bounds.right(),
        "{short:?}"
    );

    let long = "A much longer name that fills both lines.txt";
    let full = name_of(long, Cut::Middle { keep: 4 });
    assert!(full.width > short.width && full.height > short.height);
    assert!(full.bottom() <= bounds.bottom());
    assert_eq!(full.intersection(&bounds), full, "{full:?} leaves the cell");

    // Beside the narrow picture, level with it, and over the wide name's
    // column: inside the box around both parts, on neither.
    assert!(
        full.left() < core.left(),
        "the fixture's name outruns the picture"
    );
    let ground = Point::new(
        full.left(),
        core.top() + i32::try_from(core.height / 2).expect("fits"),
    );
    let parts = two
        .parts(bounds, Scale::ONE, &theme, long, Cut::Middle { keep: 4 })
        .expect("the tile draws");
    assert!(core.union(&full).contains(ground));
    assert!(
        !parts.contains(ground),
        "the ground beside the picture is the view's"
    );
    assert!(parts.contains(core.center()) && parts.contains(full.center()));
}

/// A press on a tile's name lands on its drawn lines with their margin, inside
/// the name part and below the picture: the strip where the two margins meet
/// is the picture's. A nameless tile has no name to press.
#[test]
fn a_tiles_name_target_is_its_drawn_lines_below_the_picture() {
    let theme = Theme::dark();
    let two = TileLayout::new(2);
    let bounds = Rect::new(0, 0, 108, two.height_for(42, Scale::ONE, &theme));
    let core = two
        .core_rect(bounds, Scale::ONE, &theme)
        .expect("a picture");
    for (name, cut) in [
        ("a.txt", Cut::End),
        (
            "A much longer name that fills both lines.txt",
            Cut::Middle { keep: 4 },
        ),
    ] {
        let body = two
            .parts(bounds, Scale::ONE, &theme, name, cut)
            .and_then(|parts| parts.name)
            .expect("a name part");
        let target = two
            .name_target(bounds, Scale::ONE, &theme, name, cut)
            .expect("a name");
        assert_eq!(
            target.intersection(&body),
            target,
            "{target:?} leaves {body:?}"
        );
        assert!(
            target.intersection(&core).is_empty(),
            "{target:?} takes the picture"
        );
        assert_eq!(
            target.top(),
            core.bottom(),
            "{target:?} leaves a gap under the picture"
        );
        assert_eq!(target.bottom(), body.bottom());
    }
    assert_eq!(
        two.name_target(bounds, Scale::ONE, &theme, "", Cut::End),
        None
    );
}

/// A selected tile marks its name and washes its picture with the selection
/// tint, and leaves the ground beside a narrow picture above a wide name as it
/// was: the selection is never a box around the whole tile.
#[test]
fn a_selected_tile_marks_its_name_and_tints_its_picture() {
    let theme = Theme::dark();
    let label = "A much longer name.txt";
    let bounds = Rect::new(0, 0, 108, ONE_LINE.height_for(42, Scale::ONE, &theme));
    let render = |state: ControlState| {
        let mut s = Surface::new(bounds.width, bounds.height).expect("surface");
        s.fill(BEHIND);
        IconTile::new(label, IconKind::Text)
            .with_state(state)
            .render(&mut s, bounds, Scale::ONE, &theme, None);
        s
    };
    let parts = ONE_LINE
        .parts(bounds, Scale::ONE, &theme, label, Cut::End)
        .expect("the tile draws");
    let (picture, name) = (
        parts.picture.expect("a picture"),
        parts.name.expect("a name"),
    );
    assert!(
        name.left() < picture.left(),
        "the fixture's name outruns its picture"
    );
    let resting = render(ControlState::idle());
    let selected = render(ControlState::idle().with_selection(SelectionState::Selected));

    let at = |v: i32| u32::try_from(v).expect("on the surface");
    let beside = (at(name.left()), at(picture.center().y));
    assert_eq!(
        selected.get(beside.0, beside.1),
        Some(BEHIND.premultiply()),
        "the ground beside the picture stays the ground"
    );
    let centre = (at(picture.center().x), at(picture.center().y));
    let (rest, lit) = (
        resting.get(centre.0, centre.1).expect("on the surface"),
        selected.get(centre.0, centre.1).expect("on the surface"),
    );
    let accent = premul(theme.palette().accent);
    assert!(
        distance(lit, accent) < distance(rest, accent),
        "the selected picture is washed toward the accent: {rest:?} -> {lit:?}"
    );
    let plate = (at(name.left()) + 1, at(name.top()) + 1);
    assert_ne!(
        selected.get(plate.0, plate.1),
        Some(BEHIND.premultiply()),
        "the selection stands behind the name"
    );
}

/// A tile whose name is withheld — an editor stands where the name is —
/// draws its picture and nothing of its name.
#[test]
fn a_tile_with_its_name_withheld_draws_no_name() {
    let theme = Theme::dark();
    let render = |tile: IconTile| {
        let mut s = Surface::new(TW, TH).expect("surface");
        s.fill(BEHIND);
        tile.render(&mut s, TILE, Scale::ONE, &theme, None);
        s
    };
    let tile = || {
        IconTile::new("Report.txt", IconKind::Text)
            .with_state(ControlState::idle().with_selection(SelectionState::Selected))
    };
    let band = ONE_LINE
        .label_rect(TILE, Scale::ONE, &theme)
        .expect("the tile seats a name");
    let at = |v: i32| u32::try_from(v).expect("on the surface");
    let untouched = |s: &Surface| {
        (at(band.top())..at(band.bottom()))
            .flat_map(|y| (at(band.left())..at(band.right())).map(move |x| (x, y)))
            .all(|(x, y)| s.get(x, y) == Some(BEHIND.premultiply()))
    };
    assert!(!untouched(&render(tile())), "a named tile draws its name");
    let withheld = render(tile().with_name_withheld());
    assert!(untouched(&withheld), "nothing of a withheld name shows");
    let core = ONE_LINE
        .core_rect(TILE, Scale::ONE, &theme)
        .expect("a picture");
    assert_ne!(
        withheld.get(at(core.center().x), at(core.center().y)),
        Some(BEHIND.premultiply()),
        "the picture still draws"
    );
}

/// A nameless tile is its picture and nothing more.
#[test]
fn a_nameless_tile_is_its_picture() {
    let theme = Theme::dark();
    let parts = ONE_LINE
        .parts(TILE, Scale::ONE, &theme, "", Cut::End)
        .expect("the picture draws");
    assert_eq!(parts.picture, ONE_LINE.core_rect(TILE, Scale::ONE, &theme));
    assert_eq!(parts.name, None);
}

/// The rectangle a tile draws its name in is the band beneath the picture —
/// which is what an overlay laid over the name needs, and what the whole tile
/// rect is not.
#[test]
fn icon_tile_label_rect_is_the_band_the_name_is_drawn_in() {
    let theme = Theme::dark();
    let band = ONE_LINE
        .label_rect(TILE, Scale::ONE, &theme)
        .expect("the tile seats a name");
    assert!(
        band.top() > TILE.top() && band.bottom() <= TILE.bottom(),
        "the band lies beneath the picture and inside the tile"
    );
    assert_eq!(
        ONE_LINE.label_lines(TILE, Scale::ONE, &theme),
        usize::try_from(band.height / name_font().line_height()).expect("a line count"),
        "the band holds exactly the lines the tile says it draws"
    );

    // The pixels the *name* is responsible for lie inside it. Told apart by
    // drawing the same tile under two names: the picture above is identical
    // either way, so every pixel that differs is one the name laid down —
    // which a single shot could not separate, since the glyph above is
    // tinted in the same foreground.
    let named = |label: &str| {
        let mut s = Surface::new(TW, TH).expect("surface");
        s.fill(BEHIND);
        IconTile::new(label, IconKind::Text).render(&mut s, TILE, Scale::ONE, &theme, None);
        s
    };
    let long = named("Report.txt");
    let bare = named("");
    let mut differing = 0usize;
    for (at, (a, b)) in long.pixels().iter().zip(bare.pixels().iter()).enumerate() {
        if a == b {
            continue;
        }
        differing += 1;
        let y = xi(u32::try_from(at).expect("an index") / TW);
        assert!(
            y >= band.top() && y < band.bottom(),
            "every pixel the name laid down lies inside the reported band"
        );
    }
    assert!(differing > 0, "the tile drew its name");

    // A tile with no room for a whole line draws no name and reports none.
    assert!(ONE_LINE
        .label_rect(Rect::new(0, 0, 4, 4), Scale::ONE, &theme)
        .is_none());
}

/// A cell sized for a picture draws exactly that picture, with its one name
/// line half an inset below it: the tile is as tall as what it holds.
#[test]
fn a_tile_sized_for_a_picture_draws_that_picture_above_a_half_inset_gap() {
    let theme = Theme::dark();
    let pad = Scale::ONE.scale_length(theme.metrics().control_inset);
    for side in [24, 42, 64] {
        let height = ONE_LINE.height_for(side, Scale::ONE, &theme);
        assert_eq!(
            height,
            pad + side + pad / 2 + name_font().line_height() + pad / 2
        );
        let width = ONE_LINE.width_for(side, Scale::ONE, &theme);
        assert_eq!(width, side + pad * 2);
        let bounds = Rect::new(0, 0, width, height);
        assert_eq!(ONE_LINE.icon_side(bounds, Scale::ONE, &theme), side);
        let band = ONE_LINE
            .label_rect(bounds, Scale::ONE, &theme)
            .expect("a name line");
        assert_eq!(band.top(), xi(pad + side + pad / 2));
        assert_eq!(ONE_LINE.label_lines(bounds, Scale::ONE, &theme), 1);
        // Any narrower and the picture is what gives.
        let narrower = Rect::new(0, 0, width - 1, height);
        assert_eq!(ONE_LINE.icon_side(narrower, Scale::ONE, &theme), side - 1);
    }
}

/// A resting tile is a picture and a label over whatever is behind it — no
/// plate, no rim, no rail. This is the whole point of the control: an icon view
/// must read as a field of pictures, not a grid of boxes.
#[test]
fn a_resting_tile_paints_no_plate_over_what_lies_behind_it() {
    for theme in [Theme::dark(), Theme::light()] {
        let s = tile_over_backdrop(ControlState::idle(), &theme, None);
        let palette = theme.palette();
        for (name, plate) in [
            ("rim", palette.rim),
            ("raised surface", palette.surface_raised),
            ("surface", palette.surface),
            ("hover wash", palette.surface_hover),
            ("accent", palette.accent),
        ] {
            assert!(
                !has_pixel(&s, premul(plate)),
                "a resting tile drew a {name} plate"
            );
        }
        // Most of the tile is still the backdrop: only the glyph and the label
        // put ink on it.
        assert!(
            behind_pixels(&s) * 2 > s.pixels().len(),
            "a resting tile covered too much of what lay behind it"
        );
        // It did draw its content, tinted with the shared surface foreground.
        assert!(has_pixel(&s, premul(palette.on_surface)));
    }
}

/// A tile whose owner draws it over ground it does not control can put a
/// shadow behind its name: the shadow reaches pixels the bare name left
/// showing, in the colour the owner asked for.
#[test]
fn a_label_shadow_inks_ground_the_bare_name_left_showing() {
    let theme = Theme::dark();
    let bare = tile_with(&IconTile::new("Report.txt", IconKind::Text), &theme);
    let shadowed = tile_with(
        &IconTile::new("Report.txt", IconKind::Text).with_label_shadow(TextShadow::new(
            Color::from(theme.palette().desktop),
            Scale::ONE,
        )),
        &theme,
    );

    assert!(
        behind_pixels(&shadowed) < behind_pixels(&bare),
        "the shadow covered no ground the name had left showing"
    );
    assert!(
        has_pixel(&shadowed, premul(theme.palette().desktop)),
        "the shadow was not drawn in the colour the owner asked for"
    );
}

/// A tile that sets no shadow draws the name it always did: the opt-in only
/// ever adds a pass behind the ink, so a shadow that composites to nothing
/// leaves the identical frame.
#[test]
fn a_tile_that_sets_no_label_shadow_draws_the_bare_name() {
    let theme = Theme::dark();
    let bare = tile_with(&IconTile::new("Report.txt", IconKind::Text), &theme);
    let clear = tile_with(
        &IconTile::new("Report.txt", IconKind::Text)
            .with_label_shadow(TextShadow::new(Color::rgba(0, 0, 0, 0), Scale::ONE)),
        &theme,
    );

    assert_eq!(bare.pixels(), clear.pixels());
}

/// A faded tile draws its picture at part strength — the built-in glyph here —
/// and its name whole, and is not the resting tile, so an owner's repaint gate
/// sees the change.
#[test]
fn a_faded_tile_draws_its_picture_at_part_strength_and_its_name_whole() {
    let theme = Theme::dark();
    let ink = Color::rgb(250, 251, 252);
    let resting = IconTile::new("Report.txt", IconKind::Text).with_label_ink(ink);
    let faded = resting.clone().with_faded(true);
    assert_ne!(resting, faded);
    let Some(picture) = ONE_LINE
        .parts(TILE, Scale::ONE, &theme, "Report.txt", Cut::End)
        .and_then(|parts| parts.picture)
    else {
        panic!("the tile lays out a picture");
    };
    let full = ink.premultiply();
    let in_picture = |surface: &Surface| {
        (0..TH)
            .flat_map(|y| (0..TW).map(move |x| (x, y)))
            .filter(|&(x, y)| picture.contains(Point::new(to_i32(x), to_i32(y))))
            .filter(|&(x, y)| surface.get(x, y) == Some(full))
            .count()
    };
    let (drawn, dimmed) = (tile_with(&resting, &theme), tile_with(&faded, &theme));
    assert!(in_picture(&drawn) > 0, "the glyph wears the name's ink");
    assert_eq!(in_picture(&dimmed), 0, "a faded glyph never lands whole");
    assert!(has_pixel(&dimmed, full), "the name is drawn whole");
}

/// An owner whose tile rests on ground the theme does not know states the ink
/// its name reads in there, and the built-in glyph wearing the name's ink takes
/// it too: the theme's foreground is drawn nowhere.
#[test]
fn a_label_ink_takes_the_place_of_the_theme_foreground() {
    let ink = Color::rgb(250, 251, 252);
    for theme in [Theme::dark(), Theme::light()] {
        let inked = tile_with(
            &IconTile::new("Report.txt", IconKind::Text).with_label_ink(ink),
            &theme,
        );
        assert!(
            has_pixel(&inked, ink.premultiply()),
            "the name was not drawn in the owner's ink"
        );
        assert!(
            !has_pixel(&inked, premul(theme.palette().on_surface)),
            "the theme's foreground was drawn beside it"
        );
    }
}

/// A name drawn over its shadow stays inside its tile at every density, so a
/// view that repaints one tile repaints all of what that tile drew.
#[test]
fn a_shadowed_name_never_draws_outside_its_tile() {
    let theme = Theme::light();
    let layout = TileLayout::new(2);
    let margin = 16;
    for percent in [50, 100, 150, 200] {
        let scale = Scale::from_percent(percent).expect("a scale");
        let side = scale.scale_length(32);
        let (width, height) = (
            layout.width_for(side, scale, &theme),
            layout.height_for(side, scale, &theme),
        );
        let bounds = Rect::new(to_i32(margin), to_i32(margin), width, height);
        let mut s = Surface::new(width + 2 * margin, height + 2 * margin).expect("surface");
        s.fill(BEHIND);
        IconTile::new("Quarterly figures for every region.txt", IconKind::Text)
            .with_layout(layout)
            .with_name_cut(Cut::Middle { keep: 4 })
            .with_label_ink(Color::rgb(250, 250, 250))
            .with_label_shadow(TextShadow::new(Color::rgba(0, 0, 0, 200), scale))
            .render(&mut s, bounds, scale, &theme, None);
        let behind = BEHIND.premultiply();
        for y in 0..s.height() {
            for x in 0..s.width() {
                let inside = bounds.contains(Point::new(to_i32(x), to_i32(y)));
                assert!(
                    inside || s.get(x, y) == Some(behind),
                    "{percent}%: the tile drew at ({x}, {y}), outside its bounds"
                );
            }
        }
    }
}

/// A name's halo blurred once and handed back draws exactly what its shadow
/// blurred in place draws, wherever the tile stands and however many lines
/// its name takes.
#[test]
fn a_kept_label_halo_draws_what_the_shadow_blurred_in_place_draws() {
    let theme = Theme::light();
    let scale = Scale::ONE;
    let layout = TileLayout::new(2);
    let icon_side = scale.scale_length(32);
    let size = (
        layout.width_for(icon_side, scale, &theme),
        layout.height_for(icon_side, scale, &theme),
    );
    let tile = IconTile::new("Quarterly figures for every region.txt", IconKind::Text)
        .with_layout(layout)
        .with_name_cut(Cut::Middle { keep: 4 })
        .with_label_ink(Color::rgb(250, 250, 250))
        .with_label_shadow(TextShadow::new(Color::rgba(0, 0, 0, 200), scale));
    let halo = tile
        .label_halo(size, scale, &theme)
        .expect("a shadowed name keeps its halo");
    let paint = |tile: &IconTile| {
        let mut s = Surface::new(size.0 + 32, size.1 + 32).expect("surface");
        s.fill(BEHIND);
        tile.render(
            &mut s,
            Rect::new(16, 16, size.0, size.1),
            scale,
            &theme,
            None,
        );
        s
    };
    let kept = tile.clone().with_label_halo(Arc::new(halo));
    assert!(
        paint(&tile).pixels() == paint(&kept).pixels(),
        "the kept halo drew other pixels"
    );
}

/// Hover, selection, and press are three different marks: the pointer washes
/// are crisp plates in the shared plate colours, selection is the accent at
/// three tenths opacity over a frosted backdrop, and each keeps its own ink. A pointer
/// can never imitate selection, because no pointer state is ever the accent.
#[test]
fn hover_selection_and_press_paint_distinct_marks() {
    let theme = Theme::dark();
    let palette = theme.palette();

    let hovered = tile_over_backdrop(
        ControlState::idle().with_pointer(PointerState::Hover),
        &theme,
        None,
    );
    assert!(has_pixel(&hovered, premul(palette.surface_hover)));
    assert!(!has_pixel(&hovered, premul(palette.accent)));
    assert!(
        has_pixel(&hovered, premul(palette.on_surface)),
        "a hovered tile keeps the ordinary label contrast"
    );

    let selected = tile_over_backdrop(
        ControlState::idle().with_selection(SelectionState::Selected),
        &theme,
        None,
    );
    // The accent is there, blended with what lies behind the tile rather than
    // replacing it: half-opaque, so the flat accent lands nowhere.
    assert!(has_pixel(
        &selected,
        Color::from(palette.selection_fill)
            .premultiply()
            .over(BEHIND.premultiply())
    ));
    assert!(!has_pixel(&selected, premul(palette.accent)));
    assert!(!has_pixel(&selected, premul(palette.surface_hover)));
    assert!(
        has_pixel(&selected, premul(palette.on_surface)),
        "a selected tile keeps the ink that reads over a tinted surface"
    );

    let pressed = tile_over_backdrop(
        ControlState::idle().with_pointer(PointerState::Pressed),
        &theme,
        None,
    );
    assert!(has_pixel(&pressed, premul(palette.surface_pressed)));

    // Each mark covers the tile's body, so none of them is a mere edge mark:
    // only the rounded corners can leave the backdrop untouched there, and the
    // ground around the body is left as it was.
    let (left, top, right, bottom) = edges(tile_plate(&theme));
    let behind = BEHIND.premultiply();
    for s in [&hovered, &selected, &pressed] {
        let bare = (top..bottom)
            .flat_map(|y| (left..right).map(move |x| (x, y)))
            .filter(|&(x, y)| s.get(x, y) == Some(behind))
            .count();
        let area = usize::try_from((right - left) * (bottom - top)).expect("small");
        assert!(bare * 10 < area, "a state mark left the body bare");
        assert_eq!(
            s.get(0, 0),
            Some(behind),
            "a state mark spilled onto the ground"
        );
    }

    // No two marks are the same picture.
    assert_ne!(hovered.pixels(), selected.pixels());
    assert_ne!(pressed.pixels(), selected.pixels());
    assert_ne!(hovered.pixels(), pressed.pixels());
}

/// Rec. 601 luma, the cheap perceptual brightness the contrast checks compare.
fn luma(p: Pixel) -> u32 {
    (u32::from(p.r) * 299 + u32::from(p.g) * 587 + u32::from(p.b) * 114) / 1000
}

/// How far a rendered pixel has moved from the backdrop it was painted over —
/// zero where the tile left it alone, largest where it covered it outright.
fn distance(p: Pixel, from: Pixel) -> u32 {
    u32::from(p.r.abs_diff(from.r))
        + u32::from(p.g.abs_diff(from.g))
        + u32::from(p.b.abs_diff(from.b))
}

/// The composed state of a selected, otherwise resting tile.
fn selected_state() -> ControlState {
    ControlState::idle().with_selection(SelectionState::Selected)
}

/// The mark's fill at `fade` strength, composited over `behind`, rounded at
/// `bias`.
///
/// A translucent fill over a picture is laid through the surface's ordered
/// dither, so an exact expectation reads the bias of the very pixel it is
/// compared against ([`fill_at`]); a caller only measuring how much detail
/// survives across a row passes [`ROUND_NEAREST`], since a half-level cannot
/// matter to it.
fn fill_over(theme: &Theme, behind: Pixel, fade: u8, bias: u32) -> Pixel {
    let base = theme.palette().selection_fill;
    Color::rgba(
        base.r,
        base.g,
        base.b,
        div255(u32::from(base.a) * u32::from(fade)),
    )
    .premultiply()
    .over_biased(behind, bias)
}

/// The full-strength mark over [`BEHIND`] as it must land at surface pixel
/// `(x, y)`.
fn fill_at(theme: &Theme, x: u32, y: u32) -> Pixel {
    fill_over(
        theme,
        BEHIND.premultiply(),
        u8::MAX,
        DitherRow::at(y).bias(x),
    )
}

/// The row across the tile on which nothing but the mark is drawn — the
/// first row of the plate behind the name, above the name's ink. Checked
/// against a resting tile, which leaves such a row exactly as it found it,
/// rather than trusted.
fn clear_row(theme: &Theme) -> u32 {
    let row = u32::try_from(tile_plate(theme).top() + 1).expect("on the surface");
    let resting = tile_over_backdrop(ControlState::idle(), theme, None);
    for x in 0..TW {
        assert_eq!(
            resting.get(x, row),
            Some(BEHIND.premultiply()),
            "row {row} carries ink of its own at column {x}"
        );
    }
    row
}

/// The mark's own edge is **hard**: the fill arrives at the tile's very edge at
/// exactly the strength it carries in the middle, with no ramp between. It is
/// the backdrop that a selection blurs, never the fill — softening the fill is
/// what left the mark a smear with no shape of its own.
#[test]
fn the_selection_fill_has_a_hard_edge() {
    let theme = Theme::dark();
    let clear = clear_row(&theme);
    let resting = tile_over_backdrop(ControlState::idle(), &theme, None);
    let s = tile_over_backdrop(selected_state(), &theme, None);

    // Across the body's whole row, and down the centre from its top edge to
    // the picture: one step up at the edge, then flat. Each sample is first
    // shown to carry nothing but the mark, so a stray glyph cannot excuse a
    // difference.
    let (left, top, right, _) = edges(tile_plate(&theme));
    let picture_top = top + Scale::ONE.scale_length(theme.metrics().control_inset) / 2;
    let arc = crate::collection::plate_radius(Scale::ONE, &theme);
    let samples = (left + arc..right - arc)
        .map(|x| (x, clear))
        .chain((top..picture_top).map(|y| (TW / 2, y)));
    for (x, y) in samples {
        assert_eq!(
            resting.get(x, y),
            Some(BEHIND.premultiply()),
            "({x},{y}) is not a bare part of the tile"
        );
        assert_eq!(
            s.get(x, y),
            Some(fill_at(&theme, x, y)),
            "({x},{y}) is not the plain fill"
        );
    }
    // Beside the body the ground is untouched: the plate hugs what the tile
    // draws rather than its cell.
    for x in [left.checked_sub(1), Some(right)].into_iter().flatten() {
        if x < TW {
            assert_eq!(s.get(x, clear), Some(BEHIND.premultiply()), "({x},{clear})");
        }
    }
    // A blend throughout, never the flat accent that would hide what the tile
    // sits on.
    assert!(!has_pixel(&s, premul(theme.palette().accent)));
}

/// The mark is a rounded plate: the corner arc is cut away to the backdrop
/// where a square plate would have covered it, and the arc itself is
/// anti-aliased rather than a step.
#[test]
fn the_selection_fill_is_rounded_rather_than_square() {
    let theme = Theme::dark();
    let radius = Scale::ONE.scale_length(theme.metrics().control_corner_radius);
    assert!(
        radius > 0,
        "a square-cornered theme has no rounding to find"
    );
    let s = tile_over_backdrop(selected_state(), &theme, None);
    let behind = BEHIND.premultiply();
    let (left, top, right, bottom) = edges(tile_plate(&theme));

    for corner in [
        (left, top),
        (right - 1, top),
        (left, bottom - 1),
        (right - 1, bottom - 1),
    ] {
        assert_eq!(
            s.get(corner.0, corner.1),
            Some(behind),
            "corner {corner:?} was covered as a square plate's would be"
        );
    }
    // Clear of the arc on the same rows and columns the corners sit on, the
    // plate is already at full strength: it is the corner that is cut away,
    // not the edge that is faded.
    assert_eq!(
        s.get(left + radius, top),
        Some(fill_at(&theme, left + radius, top))
    );
    assert_eq!(
        s.get(left, top + radius),
        Some(fill_at(&theme, left, top + radius))
    );
    let arc = (top..top + radius)
        .flat_map(|y| (left..left + radius).map(move |x| (x, y)))
        .filter_map(|(x, y)| Some((x, y, s.get(x, y)?)))
        .any(|(x, y, p)| p != behind && p != fill_at(&theme, x, y));
    assert!(
        arc,
        "the corner is a step rather than an anti-aliased curve"
    );
}

/// A backdrop with detail in it: alternating black and white columns `band`
/// pixels wide, standing in for the wallpaper a login chooser's tiles sit on.
/// A blur of a uniform field is that same field, so only a patterned backdrop
/// can show what one did. One-pixel bands are the finest detail there is;
/// wide ones are the larger shapes a picture is read by.
fn banded(width: u32, height: u32, band: u32) -> Surface {
    let mut s = Surface::new(width, height).expect("surface");
    for x in 0..width {
        let ink = if (x / band).is_multiple_of(2) {
            Color::rgb(0, 0, 0)
        } else {
            Color::rgb(255, 255, 255)
        };
        s.fill_rect(x, 0, 1, height, ink);
    }
    s
}

/// A band wide enough to stand for a wallpaper's shapes rather than its grain,
/// and wider than the frost that has to leave them legible.
const BAND: u32 = 24;

/// The brightness range a run of pixels spans: what is left of a backdrop's
/// shape once something has been drawn over it.
fn span(pixels: impl Iterator<Item = Pixel>) -> u32 {
    let (mut low, mut high) = (u32::MAX, 0);
    for p in pixels {
        let l = luma(p);
        low = low.min(l);
        high = high.max(l);
    }
    high.saturating_sub(low)
}

/// How much detail row `y` carries between columns `from` and `to`: the total
/// step between neighbouring pixels. A blur is exactly what collapses this.
fn detail(surface: &Surface, y: u32, from: u32, to: u32) -> u32 {
    (from..to.saturating_sub(1))
        .filter_map(|x| Some(distance(surface.get(x, y)?, surface.get(x + 1, y)?)))
        .sum()
}

/// Pixels of margin around a placed tile, so the surface has an outside to
/// check for bleed.
const AROUND: u32 = 8;

/// The tile placed inside a larger surface, with that surface's size.
fn placed_tile() -> (Rect, u32, u32) {
    let at = i32::try_from(AROUND).expect("a small margin");
    (Rect::new(at, at, TW, TH), TW + AROUND * 2, TH + AROUND * 2)
}

/// What a selection blurs is the **backdrop**: the detail behind a selected
/// tile is frosted away, exactly as the compositor frosts what a translucent
/// window sits on, while every pixel outside the tile keeps its own.
#[test]
fn a_selected_tile_frosts_the_backdrop_behind_it() {
    let theme = Theme::dark();
    let row = AROUND + clear_row(&theme);
    let (bounds, sw, sh) = placed_tile();
    let plain = banded(sw, sh, 1);
    let mut frosted = banded(sw, sh, 1);
    IconTile::new("Report.txt", IconKind::Text)
        .with_state(selected_state())
        .render(&mut frosted, bounds, Scale::ONE, &theme, None);
    let (left, top, right, bottom) = edges(tile_plate(&theme));
    let (left, top, right, bottom) = (left + AROUND, top + AROUND, right + AROUND, bottom + AROUND);
    // Measured where the plate's shape covers the row whole, clear of the
    // corner arcs, which let the backdrop through as a rounded plate must.
    let arc = crate::collection::plate_radius(Scale::ONE, &theme);

    // What a translucent fill over an *untouched* backdrop looks like: every
    // stripe survives, merely tinted. That is the mark before this frost, and
    // what the reported defect looked like.
    let tinted: Vec<Pixel> = (left + arc..right - arc)
        .filter_map(|x| plain.get(x, row))
        .map(|behind| fill_over(&theme, behind, u8::MAX, ROUND_NEAREST))
        .collect();
    let unfrosted: u32 = tinted.windows(2).map(|p| distance(p[0], p[1])).sum();
    let got = detail(&frosted, row, left + arc, right - arc);
    assert!(unfrosted > 0, "the backdrop carries no detail to blur");
    assert!(
        got * 10 < unfrosted,
        "the backdrop was not frosted: {got} of {unfrosted}"
    );

    let picture = ONE_LINE
        .core_rect(TILE, Scale::ONE, &theme)
        .expect("a picture");
    let shifted = |v: i32| u32::try_from(v).expect("on the surface") + AROUND;
    let (columns, rows) = (left..right, top..bottom);
    let (picture_columns, picture_rows) = (
        shifted(picture.left())..shifted(picture.right()),
        shifted(picture.top())..shifted(picture.bottom()),
    );
    for y in 0..sh {
        for x in 0..sw {
            let on_plate = columns.contains(&x) && rows.contains(&y);
            let on_picture = picture_columns.contains(&x) && picture_rows.contains(&y);
            if on_plate || on_picture {
                continue;
            }
            assert_eq!(
                frosted.get(x, y),
                plain.get(x, y),
                "({x},{y}) is outside the tile's parts and moved"
            );
        }
    }
}

/// The other half of the same effect: a frost softens what is behind the mark,
/// it does not erase it. A radius approaching the size of the item averages its
/// whole backdrop to one colour, and the mark then reads as an orange smudge
/// with nothing behind it — which is what a login chooser's tiles looked like.
/// The wallpaper's larger shapes have to survive the frost that took its grain.
///
/// Measured over the middle of the mark: the filter stops at the tile's edge
/// and replicates the pixel there, so the outermost columns keep their own
/// colour at any radius and would answer for a backdrop that had otherwise
/// been averaged away.
#[test]
fn a_frosted_backdrop_keeps_the_shapes_that_were_behind_it() {
    let theme = Theme::dark();
    let row = AROUND + clear_row(&theme);
    let (bounds, sw, sh) = placed_tile();
    let plain = banded(sw, sh, BAND);
    let mut frosted = banded(sw, sh, BAND);
    IconTile::new("Report.txt", IconKind::Text)
        .with_state(selected_state())
        .render(&mut frosted, bounds, Scale::ONE, &theme, None);

    let middle = AROUND + TW / 4..AROUND + TW - TW / 4;
    let tinted = span(
        middle
            .clone()
            .filter_map(|x| plain.get(x, row))
            .map(|behind| fill_over(&theme, behind, u8::MAX, ROUND_NEAREST)),
    );
    let got = span(middle.filter_map(|x| frosted.get(x, row)));
    assert!(tinted > 0, "the backdrop carries no shape to keep");
    assert!(
        got * 2 >= tinted,
        "the frost flattened the backdrop it should have softened: {got} of {tinted}"
    );
}

/// The frost arrives with the mark, so a selection moving between items does
/// not snap a backdrop into focus ahead of the colour leaving it.
#[test]
fn the_frost_arrives_with_the_mark() {
    let theme = Theme::dark();
    let row = AROUND + clear_row(&theme);
    let (bounds, sw, sh) = placed_tile();
    let level = |fade: Option<u8>| {
        let mut s = banded(sw, sh, 1);
        let mut tile = IconTile::new("Report.txt", IconKind::Text);
        if let Some(fade) = fade {
            tile = tile.with_state(selected_state()).with_selection_fade(fade);
        }
        tile.render(&mut s, bounds, Scale::ONE, &theme, None);
        detail(&s, row, AROUND, AROUND + TW)
    };
    let (bare, half, whole) = (level(None), level(Some(128)), level(Some(u8::MAX)));
    assert!(
        bare > half && half > whole,
        "the frost does not arrive with the mark: {bare}, {half}, {whole}"
    );
}

/// An owner animating a selection draws the mark part-way: the fill is the
/// theme's own at that fraction of its opacity, and a strength of zero leaves
/// the tile unmarked so the pointer wash under it shows through.
#[test]
fn a_faded_selection_mark_is_the_same_fill_at_that_strength() {
    let theme = Theme::dark();
    let clear = clear_row(&theme);
    let selected = selected_state();

    let settled = tile_over_backdrop(selected, &theme, None);
    let arrived = tile_with(
        &IconTile::new("Report.txt", IconKind::Text)
            .with_state(selected)
            .with_selection_fade(u8::MAX),
        &theme,
    );
    assert_eq!(
        settled.pixels(),
        arrived.pixels(),
        "a fully arrived mark is not the settled one"
    );

    // Half way in: the same fill, at half the opacity it settles on.
    let half = tile_with(
        &IconTile::new("Report.txt", IconKind::Text)
            .with_state(selected)
            .with_selection_fade(128),
        &theme,
    );
    let want = fill_over(
        &theme,
        BEHIND.premultiply(),
        128,
        DitherRow::at(clear).bias(TW / 2),
    );
    assert_eq!(half.get(TW / 2, clear), Some(want));

    // …and it is genuinely between nothing and the settled mark.
    let behind = BEHIND.premultiply();
    let reached = distance(half.get(TW / 2, clear).expect("in bounds"), behind);
    let settles = distance(settled.get(TW / 2, clear).expect("in bounds"), behind);
    assert!(reached > 0 && reached < settles);
}

/// A mark still fading out belongs to an item that is already unselected, so
/// the strength is the owner's to state; a strength of zero is no mark at all,
/// and the pointer wash beneath it comes back.
#[test]
fn a_fading_mark_outlives_the_selection_and_a_zero_one_yields_to_the_hover() {
    let theme = Theme::dark();
    let clear = clear_row(&theme);
    let leaving = tile_with(
        &IconTile::new("Report.txt", IconKind::Text).with_selection_fade(200),
        &theme,
    );
    assert_ne!(
        leaving.get(TW / 2, clear),
        Some(BEHIND.premultiply()),
        "an unselected tile mid-fade drew nothing"
    );

    let gone = tile_with(
        &IconTile::new("Report.txt", IconKind::Text)
            .with_state(ControlState::idle().with_pointer(PointerState::Hover))
            .with_selection_fade(0),
        &theme,
    );
    assert!(has_pixel(&gone, premul(theme.palette().surface_hover)));
}

/// A heavier contrast policy does not fade its panel: it is the crisp opaque
/// accent the moment the item is selected, because a half-arrived plate under
/// inverted ink is the contrast such a policy exists to guarantee.
#[test]
fn a_high_contrast_selection_arrives_whole_rather_than_fading() {
    let theme = high_contrast();
    let settled = tile_over_backdrop(
        ControlState::idle().with_selection(SelectionState::Selected),
        &theme,
        None,
    );
    let midway = tile_with(
        &IconTile::new("Report.txt", IconKind::Text)
            .with_state(ControlState::idle().with_selection(SelectionState::Selected))
            .with_selection_fade(64),
        &theme,
    );
    assert_eq!(settled.pixels(), midway.pixels());
    assert!(has_pixel(&midway, premul(theme.palette().accent)));
}

/// Paint `tile` over the shared backdrop, for the cases that need a tile the
/// state builder alone cannot compose.
fn tile_with(tile: &IconTile, theme: &Theme) -> Surface {
    let mut s = Surface::new(TW, TH).expect("surface");
    s.fill(BEHIND);
    tile.render(&mut s, TILE, Scale::ONE, theme, None);
    s
}

/// A heavier contrast policy keeps the crisp, opaque accent panel: a soft
/// translucent wash is the opposite of what such a theme asks for, so the
/// accessible path must not quietly lose contrast.
#[test]
fn a_high_contrast_theme_keeps_the_crisp_selection_panel() {
    let theme = high_contrast();
    let s = tile_over_backdrop(
        ControlState::idle().with_selection(SelectionState::Selected),
        &theme,
        None,
    );
    let accent = premul(theme.palette().accent);
    // Flat, not a ramp: the panel is the accent outright wherever its shape
    // covers whole above the name, and its edge is a step.
    let (left, top, right, _) = edges(tile_plate(&theme));
    let arc = crate::collection::plate_radius(Scale::ONE, &theme);
    let above_name = top + Scale::ONE.scale_length(theme.metrics().control_inset) / 2;
    for y in top..above_name {
        for x in left + arc..right - arc {
            assert_eq!(
                s.get(x, y),
                Some(accent),
                "the high-contrast panel is not solid accent at ({x},{y})"
            );
        }
    }
    assert_eq!(
        s.get(TW / 2, top),
        Some(accent),
        "the panel reaches the body's edge crisply"
    );
    // And the soft form is nowhere on it.
    assert!(!has_pixel(
        &s,
        Color::from(theme.palette().selection_fill)
            .premultiply()
            .over(BEHIND.premultiply())
    ));
}

/// A selected tile never draws the Focus Ring, at any strength its mark is
/// drawn at. Tying the ring's absence to the mark's *strength* left an orange
/// edge showing for as long as a mark took to arrive, which under the pointer
/// read as a border flickering on and off; the pointer wash is suppressed for
/// the same reason.
#[test]
fn a_selected_tile_draws_no_ring_or_wash_while_its_mark_arrives() {
    let theme = Theme::dark();
    let palette = theme.palette();
    let state = selected_state()
        .with_focus(FocusState::FOCUSED)
        .with_pointer(PointerState::Hover);
    for fade in [0u8, 1, 64, 128, 254, u8::MAX] {
        let s = tile_with(
            &IconTile::new("Report.txt", IconKind::Text)
                .with_state(state)
                .with_selection_fade(fade),
            &theme,
        );
        assert!(
            !has_pixel(&s, premul(palette.rim_active)),
            "a selected tile drew a ring at strength {fade}"
        );
        assert!(
            !has_pixel(&s, premul(palette.surface_hover)),
            "a selected tile took the pointer wash at strength {fade}"
        );
    }
}

/// Keyboard focus draws the shared Focus Ring, so it reads distinctly from a
/// pointer hover rather than sharing its look.
#[test]
fn a_focused_tile_draws_the_shared_focus_ring() {
    let theme = Theme::dark();
    let focused = tile_over_backdrop(
        ControlState::idle().with_focus(FocusState::FOCUSED),
        &theme,
        None,
    );
    // The ring is on the body's perimeter, in the active rim colour.
    let (left, top, _, bottom) = edges(tile_plate(&theme));
    assert_eq!(
        focused.get(left, top.midpoint(bottom)),
        Some(premul(theme.palette().rim_active))
    );
    let hovered = tile_over_backdrop(
        ControlState::idle().with_pointer(PointerState::Hover),
        &theme,
        None,
    );
    assert!(
        !has_pixel(&hovered, premul(theme.palette().rim_active)),
        "a hover must not imitate the focus ring"
    );
}

/// An authority or recovery state shows its shape-coded Signal Bead, so a
/// denied or unhealthy item is legible without relying on colour.
#[test]
fn a_denied_or_unhealthy_tile_shows_its_signal_bead() {
    let theme = Theme::dark();
    let denied = tile_over_backdrop(
        ControlState::idle().with_authority(AuthorityState::Denied),
        &theme,
        None,
    );
    assert!(has_pixel(&denied, premul(theme.palette().denied)));
    let hung = tile_over_backdrop(
        ControlState::idle().with_recovery(RecoveryState::Hung),
        &theme,
        None,
    );
    assert!(has_pixel(&hung, premul(theme.palette().recovery)));
}

/// A live item — a running program — wears a small disc under its picture in
/// the name's ink, drawn between the picture and the name and nowhere else.
#[test]
fn a_live_tile_marks_itself_under_its_picture_in_its_names_ink() {
    for theme in [Theme::dark(), Theme::light(), high_contrast()] {
        let resting = tile_with(&IconTile::new("Terminal", IconKind::AppBundle), &theme);
        let live = tile_with(
            &IconTile::new("Terminal", IconKind::AppBundle).with_live_mark(true),
            &theme,
        );
        let changed: Vec<(u32, u32)> = (0..TH)
            .flat_map(|y| (0..TW).map(move |x| (x, y)))
            .filter(|&(x, y)| resting.get(x, y) != live.get(x, y))
            .collect();
        assert!(!changed.is_empty(), "{}: no mark drawn", theme.name());
        let picture = ONE_LINE
            .parts(TILE, Scale::ONE, &theme, "Terminal", Cut::End)
            .and_then(|parts| parts.picture)
            .expect("a picture part");
        for &(x, y) in &changed {
            assert!(
                picture.contains(Point::new(to_i32(x), to_i32(y))),
                "{}: the mark strayed to ({x},{y})",
                theme.name()
            );
        }
        let ink = premul(theme.palette().on_surface);
        assert!(
            changed.iter().any(|&(x, y)| live.get(x, y) == Some(ink)),
            "{}: the mark is not in the name's ink",
            theme.name()
        );
    }
}

/// A tile fronting a stack wears its count in an accent pill over its
/// picture's top trailing corner, and changes nothing else.
#[test]
fn a_counted_tile_wears_its_count_over_its_pictures_corner() {
    for theme in [Theme::dark(), Theme::light(), high_contrast()] {
        let plain = tile_with(&IconTile::new("a.txt", IconKind::File), &theme);
        let counted = tile_with(
            &IconTile::new("a.txt", IconKind::File).with_count(12),
            &theme,
        );
        let changed: Vec<(u32, u32)> = (0..TH)
            .flat_map(|y| (0..TW).map(move |x| (x, y)))
            .filter(|&(x, y)| plain.get(x, y) != counted.get(x, y))
            .collect();
        assert!(!changed.is_empty(), "{}: no pill drawn", theme.name());
        let picture = ONE_LINE
            .parts(TILE, Scale::ONE, &theme, "a.txt", Cut::End)
            .and_then(|parts| parts.picture)
            .expect("a picture part");
        let middle = picture.left() + to_i32(picture.width / 2);
        for &(x, y) in &changed {
            assert!(
                to_i32(x) >= middle && picture.contains(Point::new(to_i32(x), to_i32(y))),
                "{}: the pill strayed to ({x},{y})",
                theme.name()
            );
        }
        let accent = premul(theme.palette().accent);
        assert!(
            changed
                .iter()
                .any(|&(x, y)| counted.get(x, y) == Some(accent)),
            "{}: the pill is not the accent",
            theme.name()
        );
    }
}

/// A disabled tile mutes its label rather than vanishing.
#[test]
fn a_disabled_tile_mutes_its_label() {
    let theme = Theme::dark();
    let s = tile_over_backdrop(ControlState::disabled(), &theme, None);
    assert!(has_pixel(&s, premul(theme.palette().on_surface_muted)));
}

/// Paint a tile with `art` in its picture slot and report the artwork's
/// bounding box, so two placements can be compared without reaching into the
/// tile's private geometry.
fn tile_artwork_bbox(theme: &Theme, art: &Surface) -> (u32, u32, u32, u32) {
    let s = tile_over_backdrop(ControlState::idle(), theme, Some(art));
    bbox(&s, ART.premultiply()).expect("artwork drawn")
}

#[test]
fn a_tile_blits_supplied_artwork_and_falls_back_to_the_glyph_without_it() {
    let theme = Theme::dark();
    let side = ONE_LINE.icon_side(TILE, Scale::ONE, &theme);
    assert!(side > 0, "the tile reserves a picture slot");

    // Slot-sized artwork fills exactly the slot the tile advertised, so an
    // owner's cache can rasterise at that side and trust the placement.
    let drawn = tile_artwork_bbox(&theme, &artwork(side, ART));
    assert_eq!(drawn.2 + 1 - drawn.0, side);
    assert_eq!(drawn.3 + 1 - drawn.1, side);

    // Without artwork the same tile draws its built-in glyph instead, so a
    // system with no artwork on disk still shows a meaningful icon.
    let glyph = tile_over_backdrop(ControlState::idle(), &theme, None);
    assert!(!has_pixel(&glyph, ART.premultiply()));
    assert!(has_pixel(&glyph, premul(theme.palette().on_surface)));
}

#[test]
fn tile_artwork_sized_differently_from_the_slot_is_centred_in_it() {
    let theme = Theme::dark();
    let side = ONE_LINE.icon_side(TILE, Scale::ONE, &theme);
    assert!(side > 8, "the slot has room to be over- and under-shot");

    // The slot itself, then artwork four pixels smaller and four larger.
    let slot = tile_artwork_bbox(&theme, &artwork(side, ART));
    let small = tile_artwork_bbox(&theme, &artwork(side - 4, ART));
    let large = tile_artwork_bbox(&theme, &artwork(side + 4, ART));

    // Undersized artwork sits wholly inside the slot, inset on every side
    // rather than pinned to its leading corner.
    assert!(small.0 > slot.0 && small.1 > slot.1);
    assert!(small.2 < slot.2 && small.3 < slot.3);
    // Oversized artwork overhangs the slot on both sides instead of spilling
    // from one corner.
    assert!(large.0 < slot.0 && large.2 > slot.2);
    assert!(large.1 < slot.1 && large.3 > slot.3);
    // All three share the slot's centre, to within the odd pixel of a size
    // that cannot be split evenly.
    for placed in [small, large] {
        let dx = i64::from(placed.0 + placed.2) - i64::from(slot.0 + slot.2);
        let dy = i64::from(placed.1 + placed.3) - i64::from(slot.1 + slot.3);
        assert!(dx.abs() <= 1 && dy.abs() <= 1, "{placed:?} off centre");
    }
}

/// The picture never grows into the band the layout reserves, however tall the
/// tile is: every line the owner stated stays seated beneath it.
#[test]
fn the_picture_slot_leaves_the_band_its_stated_lines() {
    let theme = Theme::dark();
    for lines in [1, 2, 3] {
        let layout = TileLayout::new(lines);
        for height in [40, TH, 200] {
            let bounds = Rect::new(0, 0, TW, height);
            let side = layout.icon_side(bounds, Scale::ONE, &theme);
            if side == 0 {
                continue;
            }
            assert!(
                layout.height_for(side, Scale::ONE, &theme) <= height,
                "a {height}-pixel tile gave its picture {side} pixels"
            );
            assert_eq!(
                layout.label_lines(bounds, Scale::ONE, &theme),
                usize::try_from(lines).expect("small"),
                "a {height}-pixel tile lost a stated line"
            );
        }
    }
}

/// A tile too small for a picture, or off-surface, draws nothing and never
/// panics — every accessor stays total.
#[test]
fn a_degenerate_tile_draws_nothing() {
    let theme = Theme::dark();
    for bounds in [
        Rect::new(0, 0, 0, 0),
        Rect::new(0, 0, 1, 1),
        Rect::new(-40, -40, 8, 8),
    ] {
        let mut s = Surface::new(TW, TH).expect("surface");
        s.fill(BEHIND);
        IconTile::new("x", IconKind::Text).render(&mut s, bounds, Scale::ONE, &theme, None);
        assert_eq!(
            ONE_LINE.icon_side(bounds, Scale::ONE, &theme),
            0,
            "a degenerate tile claimed a picture slot"
        );
        assert_eq!(
            behind_pixels(&s),
            s.pixels().len(),
            "a degenerate tile painted something"
        );
    }
}

/// Nothing a tile draws escapes its bounds, so a view can lay tiles edge to
/// edge — and bound the whole grid's paint to the area it owns — without a tile
/// bleeding onto its neighbour.
///
/// Checked at several tile heights, including ones too short for a whole line of
/// text beneath the picture: such a tile drops its label rather than writing it
/// over the tile below.
#[test]
fn a_tile_paints_only_within_its_bounds() {
    let theme = Theme::dark();
    let state = ControlState::idle()
        .with_selection(SelectionState::Selected)
        .with_focus(FocusState::FOCUSED);
    let want = BEHIND.premultiply();
    let line = name_font().line_height();
    for height in [TH, line * 2, line + 2, 12] {
        let mut s = Surface::new(TW * 3, height * 3).expect("surface");
        s.fill(BEHIND);
        let inner = Rect::new(
            i32::try_from(TW).expect("small"),
            i32::try_from(height).expect("small"),
            TW,
            height,
        );
        IconTile::new("A very long name that cannot fit", IconKind::Folder)
            .with_state(state)
            .render(&mut s, inner, Scale::ONE, &theme, None);
        for y in 0..s.height() {
            for x in 0..s.width() {
                let inside = (TW..TW * 2).contains(&x) && (height..height * 2).contains(&y);
                if !inside {
                    assert_eq!(
                        s.get(x, y),
                        Some(want),
                        "a {height}-pixel tile painted ({x}, {y})"
                    );
                }
            }
        }
    }
}

/// Paint `label` on a tile of `bounds` divided by `layout` over the sentinel
/// backdrop, with slot artwork in its picture so the only ink on the surface is
/// the name's.
fn label_surface(
    label: &str,
    state: ControlState,
    theme: &Theme,
    bounds: Rect,
    layout: TileLayout,
) -> Surface {
    let mut s = Surface::new(bounds.width, bounds.height).expect("surface");
    s.fill(BEHIND);
    let art = artwork(layout.icon_side(bounds, Scale::ONE, theme).max(1), ART);
    IconTile::new(label, IconKind::Text)
        .with_layout(layout)
        .with_state(state)
        .render(
            &mut s,
            bounds,
            Scale::ONE,
            theme,
            Some(IconPicture::coloured(&art)),
        );
    s
}

/// The `ink` drawn on row `y`, as `(left, width)`.
fn row_span(surface: &Surface, ink: Pixel, y: u32) -> Option<(u32, u32)> {
    let mut span: Option<(u32, u32)> = None;
    for x in 0..surface.width() {
        if surface.get(x, y) == Some(ink) {
            span = Some(span.map_or((x, x), |(l, _)| (l, x)));
        }
    }
    span.map(|(l, r)| (l, r + 1 - l))
}

/// The lines of text drawn in `ink`, top to bottom, as `(left, width)`.
///
/// The host face draws every glyph as a solid block the full line height, so
/// the lines sit one line-height apart from the first inked row and each has
/// ink on its own top row.
fn ink_lines(surface: &Surface, ink: Pixel) -> Vec<(u32, u32)> {
    let step = name_font().line_height().max(1);
    let Some(top) = (0..surface.height()).find(|y| row_span(surface, ink, *y).is_some()) else {
        return Vec::new();
    };
    (0..surface.height())
        .map(|line| top + line * step)
        .take_while(|y| *y < surface.height())
        .map_while(|y| row_span(surface, ink, y))
        .collect()
}

/// A tile whose label column is exactly `column` pixels wide and whose band
/// holds `lines` whole lines under a small picture — the height asked of the
/// layout rather than re-derived.
fn tile_fitting(column: u32, lines: u32, theme: &Theme) -> (Rect, TileLayout) {
    let pad = Scale::ONE
        .scale_length(theme.metrics().control_inset)
        .max(1);
    let layout = TileLayout::new(lines);
    let bounds = Rect::new(
        0,
        0,
        column + pad * 2,
        layout.height_for(16, Scale::ONE, theme),
    );
    assert_eq!(
        layout.label_lines(bounds, Scale::ONE, theme),
        usize::try_from(lines).expect("small")
    );
    (bounds, layout)
}

/// Each line is centred in the tile, to within the odd pixel of a width that
/// cannot be split evenly.
fn assert_centred(lines: &[(u32, u32)], tile_width: u32) {
    for &(left, width) in lines {
        assert!(
            (left * 2 + width).abs_diff(tile_width) <= 1,
            "line at {left} of {width} is not centred in {tile_width}"
        );
    }
}

/// A name too long for one line wraps onto the next at a word break and stays
/// centred, rather than being cut mid-word: "System Administrator" reads in
/// full on two lines.
#[test]
fn a_long_two_word_name_wraps_onto_two_centred_lines() {
    let theme = Theme::dark();
    let f = name_font();
    let (bounds, layout) = tile_fitting(f.text_width("Administrator"), 2, &theme);
    let s = label_surface(
        "System Administrator",
        ControlState::idle(),
        &theme,
        bounds,
        layout,
    );

    let lines = ink_lines(&s, premul(theme.palette().on_surface));
    assert_eq!(lines.len(), 2, "{lines:?}");
    // Each word is drawn whole — an elided line would run wider by the mark.
    assert_eq!(lines[0].1, f.text_width("System"));
    assert_eq!(lines[1].1, f.text_width("Administrator"));
    assert_centred(&lines, bounds.width);
}

/// When the name outruns the lines available, only the *last* line is elided,
/// and the mark is really drawn — the drawn line is wider than its text alone
/// by exactly the ellipsis.
#[test]
fn a_name_longer_than_the_band_elides_only_its_last_line() {
    const NAME: &str = "System Administrator Account";

    let theme = Theme::dark();
    let f = name_font();
    let column = f.text_width("Administrator");
    let (bounds, layout) = tile_fitting(column, 2, &theme);
    let s = label_surface(NAME, ControlState::idle(), &theme, bounds, layout);

    // What the shared wrap engine says the two lines are…
    let wrapped: Vec<_> = f
        .wrap_to_width(NAME, column, 2)
        .map(|line| (line.text, line.elided))
        .collect();
    assert_eq!(wrapped.len(), 2);
    assert!(!wrapped[0].1, "the first line is not the one elided");
    assert!(wrapped[1].1, "the last line runs out of room");

    // …is what the tile draws, mark included.
    let lines = ink_lines(&s, premul(theme.palette().on_surface));
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0].1, f.text_width(wrapped[0].0));
    assert_eq!(
        lines[1].1,
        f.text_width(wrapped[1].0) + f.text_width(ELLIPSIS),
        "the elision mark is reported but not drawn"
    );
    assert_centred(&lines, bounds.width);
}

/// A file's name too long for its lines is cut in its middle: the last line
/// draws its start, the mark and the name's end, so the extension shows.
#[test]
fn a_middle_cut_name_draws_its_ending_after_the_mark() {
    const NAME: &str = "Supercalifragilisticexpialidocious holiday photo.jpeg";

    let theme = Theme::dark();
    let f = name_font();
    let column = f.text_width("Administrator");
    let (bounds, layout) = tile_fitting(column, 2, &theme);
    let cut = Cut::Middle { keep: 5 };
    let wrapped: Vec<_> = f.wrap_with_cut(NAME, column, 2, cut).collect();
    assert_eq!(wrapped.len(), 2);
    let last = wrapped[1];
    assert!(last.elided, "{last:?}");
    assert_eq!(
        last.tail.rsplit_once('.').map(|(_, extension)| extension),
        Some("jpeg"),
        "{last:?}"
    );

    let mut s = Surface::new(bounds.width, bounds.height).expect("surface");
    s.fill(BEHIND);
    let art = artwork(layout.icon_side(bounds, Scale::ONE, &theme).max(1), ART);
    IconTile::new(NAME, IconKind::Text)
        .with_layout(layout)
        .with_name_cut(cut)
        .render(
            &mut s,
            bounds,
            Scale::ONE,
            &theme,
            Some(IconPicture::coloured(&art)),
        );

    let lines = ink_lines(&s, premul(theme.palette().on_surface));
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0].1, f.text_width(wrapped[0].text));
    assert_eq!(
        lines[1].1,
        f.text_width(last.text) + f.text_width(ELLIPSIS) + f.text_width(last.tail),
        "the tail is drawn after the mark"
    );
    assert!(lines[1].1 <= column);
    assert_centred(&lines, bounds.width);
}

/// A single unbreakable word is broken across the lines it has and elided at
/// the end, rather than overflowing the tile it cannot fit in.
#[test]
fn one_unbreakable_word_is_broken_and_elided_rather_than_overflowing() {
    const WORD: &str = "Supercalifragilisticexpialidocious";

    let theme = Theme::dark();
    let f = name_font();
    let column = f.text_width("Administrator");
    let (bounds, layout) = tile_fitting(column, 2, &theme);
    let s = label_surface(WORD, ControlState::idle(), &theme, bounds, layout);

    // The word has no break in it, so the shared engine splits it mid-word and
    // marks the last line…
    let wrapped: Vec<_> = f
        .wrap_to_width(WORD, column, 2)
        .map(|line| (line.text, line.elided))
        .collect();
    assert_eq!(wrapped.len(), 2);
    assert!(WORD.starts_with(wrapped[0].0) && wrapped[0].0 != WORD);
    assert!(wrapped[1].1, "the tail of the word is marked as dropped");

    // …and the tile draws exactly that, inside its column rather than over it.
    let lines = ink_lines(&s, premul(theme.palette().on_surface));
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0].1, f.text_width(wrapped[0].0));
    assert_eq!(
        lines[1].1,
        f.text_width(wrapped[1].0) + f.text_width(ELLIPSIS)
    );
    for &(left, width) in &lines {
        assert!(width <= column, "a line overflowed its column: {width}");
        assert!(left + width <= bounds.width);
    }
    assert_centred(&lines, bounds.width);
}

/// The budget an owner reads is the budget the render lays out to: for every
/// layout and tile height, the number of lines actually drawn is the number
/// [`TileLayout::label_lines`] promised.
#[test]
fn label_lines_agrees_with_the_lines_the_render_draws() {
    // A name long enough to fill any budget, so the drawn count is the budget
    // rather than the text running out.
    const NAME: &str = "System Administrator Account Recovery Console Operator Emeritus \
         Of The Second Machine Room On The Left Past The Coffee";

    let theme = Theme::dark();
    for layout in [TileLayout::new(1), TileLayout::new(2), TileLayout::new(3)] {
        for height in 8..(TH * 2) {
            let bounds = Rect::new(0, 0, TW, height);
            let promised = layout.label_lines(bounds, Scale::ONE, &theme);
            let s = label_surface(NAME, ControlState::idle(), &theme, bounds, layout);
            let drawn = ink_lines(&s, premul(theme.palette().on_surface)).len();
            assert_eq!(
                drawn, promised,
                "a {height}-pixel tile of {layout:?} drew {drawn} lines"
            );
        }
    }
}

/// A selected name keeps the theme's ordinary foreground, which is the ink that
/// reads over a half-opaque fill: the fill tints what lies behind it rather
/// than replacing it, so the name keeps most of the separation the theme gives
/// its body text, whichever way the theme is lit.
#[test]
fn a_selected_name_reads_over_the_selection_fill_on_both_themes() {
    for theme in [Theme::dark(), Theme::light()] {
        let p = theme.palette();
        let (bounds, layout) = tile_fitting(name_font().text_width("Administrator"), 2, &theme);
        // Painted over the theme's own surface, which is what a selected item
        // actually sits on.
        let mut s = Surface::new(bounds.width, bounds.height).expect("surface");
        s.fill(Color::from(p.surface));
        let art = artwork(layout.icon_side(bounds, Scale::ONE, &theme).max(1), ART);
        IconTile::new("System Administrator", IconKind::Text)
            .with_layout(layout)
            .with_state(ControlState::idle().with_selection(SelectionState::Selected))
            .render(
                &mut s,
                bounds,
                Scale::ONE,
                &theme,
                Some(IconPicture::coloured(&art)),
            );

        let ink = premul(p.on_surface);
        let lines = ink_lines(&s, ink);
        assert_eq!(lines.len(), 2, "{}: {lines:?}", theme.name());
        // The pixel beside the ink: the fill, not the bare surface, and never
        // the flat accent.
        let (left, width) = lines[0];
        let row = (0..bounds.height)
            .find(|y| s.get(left, *y) == Some(ink))
            .expect("an ink row");
        let behind = s.get(left + width, row).expect("in bounds");
        assert_ne!(
            behind,
            premul(p.surface),
            "{}: the name is not on the selection fill",
            theme.name()
        );
        assert_ne!(
            behind,
            premul(p.accent),
            "{}: the fill is opaque",
            theme.name()
        );

        // Measured on the pixels actually drawn: at least half the separation
        // the theme gives body text on its own surface.
        let measured = luma(ink).abs_diff(luma(behind));
        let body = luma(ink).abs_diff(luma(premul(p.surface)));
        assert!(
            measured * 2 >= body,
            "{}: the selected name reads at {measured} of the theme's {body}",
            theme.name()
        );
    }

    // Why the ink is the ordinary foreground: the near-white on-accent ink an
    // opaque accent plate is designed for loses most of its contrast over the
    // pale orange a light theme's half-opaque fill leaves behind.
    let light = Theme::light();
    let p = light.palette();
    let over_fill = Color::from(p.selection_fill)
        .premultiply()
        .over(premul(p.surface));
    let ordinary = luma(premul(p.on_surface)).abs_diff(luma(over_fill));
    let inverted = luma(premul(p.on_accent)).abs_diff(luma(over_fill));
    assert!(inverted * 2 < ordinary, "{inverted} vs {ordinary}");
}

/// A selected tile takes no outline: the fill is the mark, and a hard edge
/// around a softened one is exactly what the blur exists to avoid. Keyboard
/// focus on a tile that is *not* selected still draws the shared ring.
#[test]
fn a_selected_tile_draws_no_ring_around_its_fill() {
    for theme in [Theme::dark(), Theme::light()] {
        let ring = premul(theme.palette().rim_active);
        let selected = tile_over_backdrop(
            ControlState::idle()
                .with_selection(SelectionState::Selected)
                .with_focus(FocusState::FOCUSED),
            &theme,
            None,
        );
        assert!(
            !has_pixel(&selected, ring),
            "{}: a selected tile drew an outline",
            theme.name()
        );
        // A press is not the selection mark, so the ring is the only thing left
        // to report focus and stays.
        let pressed = tile_over_backdrop(
            ControlState::idle()
                .with_selection(SelectionState::Selected)
                .with_pointer(PointerState::Pressed)
                .with_focus(FocusState::FOCUSED),
            &theme,
            None,
        );
        assert!(has_pixel(&pressed, ring), "{}", theme.name());
    }
}

// --- Card (spec §11.15) ------------------------------------------------

const CW: u32 = 220;
const CH: u32 = 140;

fn card_surface(card: &Card, theme: &Theme) -> Surface {
    let mut s = Surface::new(CW, CH).expect("surface");
    card.render(&mut s, Rect::new(0, 0, CW, CH), Scale::ONE, theme);
    s
}

/// A card stands on a frosted window as solid furniture, edge and all: the
/// window's glass is its ground, never the card's.
#[test]
fn a_card_on_a_frosted_window_covers_the_desktop_rim_and_all() {
    for theme in [Theme::dark(), Theme::light()] {
        let frosted = theme.clone().frosted();
        let s = card_surface(&Card::new("Backup").with_body("a detail line"), &frosted);
        assert_eq!(
            s.get(0, CH / 2),
            Some(premul(theme.palette().rim)),
            "{}: the rim",
            theme.name()
        );
        assert_eq!(
            s.get(CW - 2, CH / 2),
            Some(premul(theme.palette().surface_raised)),
            "{}: the plate",
            theme.name()
        );
    }
}

#[test]
fn card_draws_plate_and_leading_dominant_rail() {
    let theme = Theme::dark();
    let card = Card::new("Backup").with_role(ControlRole::Primary);
    let s = card_surface(&card, &theme);
    assert!(has_pixel(&s, premul(theme.palette().surface_raised)));
    assert!(has_pixel(&s, premul(theme.palette().rim)));
    // The leading dominant rail (accent for a primary card) is on the edge.
    assert!(region_has(
        &s,
        (1, 4),
        (20, CH - 20),
        premul(theme.palette().accent)
    ));
}

#[test]
fn card_bottom_edge_carries_progress() {
    let theme = Theme::dark();
    let card = Card::new("Copy").with_state(
        ControlState::idle().with_activity(ActivityState::Progress(ProgressValue::FULL)),
    );
    let s = card_surface(&card, &theme);
    assert!(region_has(
        &s,
        (40, CW - 40),
        (CH - 4, CH - 1),
        premul(theme.palette().accent)
    ));
}

#[test]
fn card_count_badge_and_alert_bead() {
    let theme = Theme::dark();
    let counted = card_surface(&Card::new("Inbox").with_count(7), &theme);
    // The count pill is an accent plate with on-accent digits, top-trailing.
    assert!(region_has(
        &counted,
        (CW / 2, CW),
        (0, 40),
        premul(theme.palette().accent)
    ));
    assert!(has_pixel(&counted, premul(theme.palette().on_accent)));
    // With no count, an alert state shows its bead instead.
    let alert = card_surface(
        &Card::new("Fault").with_state(ControlState::idle().with_recovery(RecoveryState::Hung)),
        &theme,
    );
    assert!(region_has(
        &alert,
        (CW / 2, CW),
        (0, 40),
        premul(theme.palette().recovery)
    ));
}

#[test]
fn card_body_renders() {
    let theme = Theme::dark();
    let s = card_surface(&Card::new("T").with_body("a detail line"), &theme);
    assert!(has_pixel(&s, premul(theme.palette().on_surface_muted)));
}

#[test]
fn card_footer_action_activates_by_pointer() {
    let theme = Theme::dark();
    let mut card = Card::new("Job").with_footer(vec![Button::labelled("Run")]);
    let bounds = Rect::new(0, 0, CW, CH);
    // The single footer button spans the bottom content row; click within it.
    assert_eq!(
        card.on_pointer(&moved(100, 110), bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
    assert_eq!(
        card.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
    assert_eq!(
        card.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &mut sink()),
        Some(CardAction::FooterActivated { index: 0 })
    );
    // The footer buttons keep their own state.
    let _ = card.footer();
    let _ = &theme;
}

#[test]
fn card_footer_action_activates_by_keyboard() {
    let mut card = Card::new("Job").with_footer(vec![Button::new(
        ButtonContent::Label(alloc::string::String::from("Go")),
        ControlRole::Primary,
    )]);
    card.footer_mut()[0].set_focused(true);
    assert_eq!(
        card.on_key(Key::Named(NamedKey::Enter)),
        Some(CardAction::FooterActivated { index: 0 })
    );
}

/// A card with one footer button, and a point in its body that no footer
/// rectangle covers — read from the card's own footer layout, so the body
/// point cannot drift out of agreement with where the footer really is.
fn card_with_footer(theme: &Theme) -> (Card, Rect, Point) {
    let card = Card::new("Job")
        .with_body("a cause")
        .with_footer(vec![Button::labelled("Run")]);
    let bounds = Rect::new(0, 0, CW, CH);
    let body = Point::new(to_i32(CW / 2), to_i32(CH / 4));
    assert!(
        card.footer_rects(bounds, Scale::ONE, theme)
            .iter()
            .all(|rect| !rect.contains(body)),
        "the chosen body point must not sit on a footer button"
    );
    (card, bounds, body)
}

#[test]
fn card_body_press_reports_pressed() {
    let theme = Theme::dark();
    let (mut card, bounds, body) = card_with_footer(&theme);
    assert_eq!(
        card.on_pointer(
            &moved(body.x, body.y),
            bounds,
            Scale::ONE,
            &theme,
            &mut sink()
        ),
        None
    );
    assert_eq!(
        card.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
    assert_eq!(
        card.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &mut sink()),
        Some(CardAction::Pressed)
    );
}

#[test]
fn card_body_press_released_outside_reports_nothing() {
    let theme = Theme::dark();
    let (mut card, bounds, body) = card_with_footer(&theme);
    let _ = card.on_pointer(
        &moved(body.x, body.y),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    assert_eq!(
        card.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
    // Leaving the card before releasing cancels the press.
    let _ = card.on_pointer(
        &moved(to_i32(CW) + 20, to_i32(CH) + 20),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    assert_eq!(
        card.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
    // The cancelled latch leaves nothing behind: returning and releasing
    // again without a fresh press reports nothing either.
    let _ = card.on_pointer(
        &moved(body.x, body.y),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    assert_eq!(
        card.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
}

#[test]
fn card_footer_click_reports_footer_and_never_pressed() {
    let theme = Theme::dark();
    let (mut card, bounds, body) = card_with_footer(&theme);
    let footer = card.footer_rects(bounds, Scale::ONE, &theme);
    let rect = footer.first().copied().expect("one footer rectangle");
    let on_button = Point::new(
        rect.origin.x + to_i32(rect.width / 2),
        rect.origin.y + to_i32(rect.height / 2),
    );
    let _ = card.on_pointer(
        &moved(on_button.x, on_button.y),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    assert_eq!(
        card.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
    assert_eq!(
        card.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &mut sink()),
        Some(CardAction::FooterActivated { index: 0 })
    );
    // The footer press never armed the body latch, so moving onto the body
    // and releasing cannot yield a stale press.
    let _ = card.on_pointer(
        &moved(body.x, body.y),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    assert_eq!(
        card.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
}

#[test]
fn card_disabled_or_denied_body_press_reports_nothing() {
    let theme = Theme::dark();
    for state in [
        ControlState::disabled(),
        ControlState::idle().with_authority(AuthorityState::Denied),
    ] {
        let (card, bounds, body) = card_with_footer(&theme);
        let mut card = card.with_state(state);
        let _ = card.on_pointer(
            &moved(body.x, body.y),
            bounds,
            Scale::ONE,
            &theme,
            &mut sink(),
        );
        assert_eq!(
            card.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &mut sink()),
            None
        );
        assert_eq!(
            card.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &mut sink()),
            None
        );
    }
}

#[test]
fn card_press_leaves_the_card_equal_and_pixel_identical() {
    let theme = Theme::dark();
    let (mut card, bounds, body) = card_with_footer(&theme);
    let resting = card.clone();
    let before = card_surface(&card, &theme);
    let _ = card.on_pointer(
        &moved(body.x, body.y),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    assert_eq!(
        card.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
    // Mid-press: the body latch and pointer are hit-test state, so the card
    // still compares equal and still draws the same pixels.
    assert_eq!(card, resting);
    assert_eq!(card_surface(&card, &theme).pixels(), before.pixels());
    assert_eq!(
        card.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &mut sink()),
        Some(CardAction::Pressed)
    );
    assert_eq!(card, resting);
    assert_eq!(card_surface(&card, &theme).pixels(), before.pixels());
}

#[test]
fn card_renders_in_light_theme() {
    let s = card_surface(&Card::new("Light"), &Theme::light());
    assert!(has_pixel(&s, premul(Theme::light().palette().on_surface)));
}

// --- Panel (spec §11.16) -----------------------------------------------

const PW: u32 = 200;
const PH: u32 = 160;

fn panel_surface(panel: &Panel, theme: &Theme) -> Surface {
    let mut s = Surface::new(PW, PH).expect("surface");
    panel.render(&mut s, Rect::new(0, 0, PW, PH), Scale::ONE, theme);
    s
}

/// The library popup is a floating `Panel`, and it has two ways to come out
/// wrong: a ground merely composited over the rim it is drawn on top of
/// returns opaque, and a header band laid over the ground would deepen it to
/// an opacity no theme authored. Both leave every colour looking plausible.
#[test]
fn a_floating_panel_lays_one_see_through_ground_and_no_second_layer() {
    for theme in [Theme::dark(), Theme::light()] {
        // A panel's ground is its own surface role, let through at the
        // theme's chrome alpha — which is what keeps a resting row, drawn in
        // that same role, exactly its ground rather than a patch on it.
        let chrome = premul(
            theme
                .palette()
                .surface
                .with_alpha(theme.palette().chrome_alpha),
        );
        let bounds = Rect::new(0, 0, PW, PH);
        let panel = Panel::new("Programs");
        let chrome_theme = theme.clone().floating();
        let floating = panel_surface(&panel, &chrome_theme);
        let header = panel
            .header_rect(bounds, Scale::ONE, &theme)
            .expect("header");

        let content = floating.get(PW / 2, PH - 2).expect("in bounds");
        assert_eq!(content, chrome, "{}: opaque ground", theme.name());
        assert!(content.a < 255, "{}: the chrome covers", theme.name());

        // The header reads as one layer with the content, not two stacked.
        let band_y = u32::try_from(header.top()).expect("on surface") + header.height / 2;
        assert_eq!(
            floating.get(PW - 2, band_y),
            Some(chrome),
            "{}: the header band deepened the ground",
            theme.name()
        );
        // The rim survives as the surface's edge, at the surface's own weight:
        // it is part of the glass, not a hard line drawn on it.
        let rim = premul(theme.palette().rim.with_alpha(theme.palette().chrome_alpha));
        assert_eq!(
            floating.get(0, PH / 2),
            Some(rim),
            "{}: the laid ground ate the rim",
            theme.name()
        );
        assert_ne!(rim, chrome, "{}: the edge must read", theme.name());

        // An ordinary panel keeps its opaque content and its raised header.
        let opaque = panel_surface(&Panel::new("Programs"), &theme);
        assert_eq!(
            opaque.get(PW / 2, PH - 2),
            Some(premul(theme.palette().surface)),
            "{}: an ordinary panel changed",
            theme.name()
        );
        assert_eq!(
            opaque.get(PW - 2, band_y),
            Some(premul(theme.palette().surface_raised)),
            "{}: an ordinary panel lost its header band",
            theme.name()
        );
    }
}

#[test]
fn panel_layout_splits_header_and_content() {
    let theme = Theme::dark();
    let panel = Panel::new("Settings");
    let bounds = Rect::new(0, 0, PW, PH);
    let header = panel
        .header_rect(bounds, Scale::ONE, &theme)
        .expect("header");
    let content = panel
        .content_rect(bounds, Scale::ONE, &theme)
        .expect("content");
    assert!(header.height > 0 && content.height > 0);
    // The content sits strictly below the header.
    assert!(content.top() >= header.top() + i32::try_from(header.height).unwrap());
}

#[test]
fn panel_draws_title_and_header_bead() {
    let theme = Theme::dark();
    let panel = Panel::new("Status")
        .with_header_state(ControlState::idle().with_activity(ActivityState::Complete));
    let s = panel_surface(&panel, &theme);
    assert!(has_pixel(&s, premul(theme.palette().on_surface)));
    assert!(has_pixel(&s, premul(theme.palette().success)));
}

#[test]
fn panel_anchor_edge_points_at_invoker() {
    let panel_top = Panel::new("p").with_anchor(Point::new(100, -20));
    let panel_bottom = Panel::new("p").with_anchor(Point::new(100, 500));
    let panel_left = Panel::new("p").with_anchor(Point::new(-20, 80));
    let panel_right = Panel::new("p").with_anchor(Point::new(500, 80));
    let panel_inside = Panel::new("p").with_anchor(Point::new(100, 80));
    let bounds = Rect::new(0, 0, PW, PH);
    assert_eq!(panel_top.anchor_edge(bounds), Some(PanelEdge::Top));
    assert_eq!(panel_bottom.anchor_edge(bounds), Some(PanelEdge::Bottom));
    assert_eq!(panel_left.anchor_edge(bounds), Some(PanelEdge::Left));
    assert_eq!(panel_right.anchor_edge(bounds), Some(PanelEdge::Right));
    assert_eq!(panel_inside.anchor_edge(bounds), Some(PanelEdge::Bottom));
    assert_eq!(Panel::new("p").anchor_edge(bounds), None);
}

#[test]
fn panel_notch_draws_in_rim_colour() {
    let theme = Theme::dark();
    let panel = Panel::new("p").with_anchor(Point::new(100, 500));
    // The notch protrudes past the plate, so it is only on a surface with room
    // below the panel: judged there alone, the plate's own bottom rim cannot
    // stand in for it.
    let mut s = Surface::new(PW, PH + 16).expect("surface");
    panel.render(&mut s, Rect::new(0, 0, PW, PH), Scale::ONE, &theme);
    assert!(region_has(
        &s,
        (0, PW),
        (PH, PH + 16),
        premul(theme.palette().rim)
    ));
}

#[test]
fn a_panels_header_and_rail_keep_to_its_rounded_corners() {
    // Laid square, the header band and its leading rail covered the plate's
    // top corners and reached past its silhouette.
    for theme in [Theme::dark(), Theme::light(), high_contrast()] {
        let radius = Scale::ONE.scale_length(theme.metrics().window_corner_radius);
        for ground in [theme.clone(), theme.clone().floating()] {
            let surface = panel_surface(&Panel::new("Programs"), &ground);
            assert_eq!(
                beyond_round_rect(&surface, radius),
                None,
                "{}: the panel draws past its own corners",
                theme.name()
            );
        }
    }
}

#[test]
fn panel_header_action_activates() {
    let theme = Theme::dark();
    let mut panel = Panel::new("Tools").with_actions(vec![Button::new(
        ButtonContent::Icon(IconKind::Bell),
        ControlRole::Neutral,
    )]);
    let bounds = Rect::new(0, 0, PW, PH);
    let rect = {
        let rects = panel_action_rects(&panel, bounds, &theme);
        rects[0]
    };
    let cx = rect.left() + i32::try_from(rect.width).unwrap() / 2;
    let cy = rect.top() + i32::try_from(rect.height).unwrap() / 2;
    assert_eq!(
        panel.on_pointer(&moved(cx, cy), bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
    assert_eq!(
        panel.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
    assert_eq!(
        panel.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &mut sink()),
        Some(PanelAction::HeaderActivated { index: 0 })
    );
}

/// The single right-aligned header action square, derived the same way the
/// panel lays it out, so the test can aim a click at it.
fn panel_action_rects(panel: &Panel, bounds: Rect, theme: &Theme) -> alloc::vec::Vec<Rect> {
    let header = panel
        .header_rect(bounds, Scale::ONE, theme)
        .expect("header");
    let pad = 10;
    let side = header.height - pad;
    let right = u32::try_from(header.left()).unwrap() + header.width - pad;
    let top = u32::try_from(header.top()).unwrap() + (header.height - side) / 2;
    vec![Rect::new(
        i32::try_from(right - side).unwrap(),
        i32::try_from(top).unwrap(),
        side,
        side,
    )]
}

#[test]
fn panel_renders_in_light_theme() {
    let s = panel_surface(&Panel::new("Light"), &Theme::light());
    assert!(has_pixel(&s, premul(Theme::light().palette().on_surface)));
}

// --- Render-equivalence equality (the host's repaint gate) ----------------

/// Two samples clear of the row, so only the recorded coordinate differs.
const OFF_A: (i32, i32) = (400, 60);
const OFF_B: (i32, i32) = (460, 70);

/// The state a pressed row *shows*, without holding the press latch.
fn shown_pressed() -> ControlState {
    let mut state = ControlState::idle();
    state.pointer = crate::state::PointerState::Pressed;
    state
}

/// The two equal columns the render-equivalence cases lay a table row out
/// across.
const PAIR: [u32; 2] = [120, 120];

#[test]
fn hit_test_bookkeeping_is_invisible_to_a_list_row() {
    let theme = Theme::dark();
    let mut a = ListRow::new("Documents");
    let mut b = a.clone();
    a.on_pointer(&moved(OFF_A.0, OFF_A.1), Rect::new(0, 0, W, H), &mut sink());
    b.on_pointer(&moved(OFF_B.0, OFF_B.1), Rect::new(0, 0, W, H), &mut sink());
    assert_eq!(
        a, b,
        "a coordinate clear of the row is not a drawn property"
    );
    assert_eq!(
        row_surface(&a, &theme, Scale::ONE).pixels(),
        row_surface(&b, &theme, Scale::ONE).pixels(),
        "…and the two must therefore paint identically"
    );

    let mut latched = ListRow::new("Documents");
    latched.on_pointer(&moved(20, 14), Rect::new(0, 0, W, H), &mut sink());
    latched.on_pointer(&PRESS, Rect::new(0, 0, W, H), &mut sink());
    let mut shown = ListRow::new("Documents");
    shown.set_state(shown_pressed());
    assert_eq!(latched, shown, "the press latch is not a drawn property");
    assert_eq!(
        row_surface(&latched, &theme, Scale::ONE).pixels(),
        row_surface(&shown, &theme, Scale::ONE).pixels(),
        "…and the two must therefore paint identically"
    );
}

#[test]
fn hit_test_bookkeeping_is_invisible_to_a_table_row() {
    let theme = Theme::dark();
    let cells = || vec![TableCell::new("Name"), TableCell::numeric("128")];

    let mut a = TableRow::new(cells());
    let mut b = a.clone();
    a.on_pointer(&moved(OFF_A.0, OFF_A.1), Rect::new(0, 0, W, H), &mut sink());
    b.on_pointer(&moved(OFF_B.0, OFF_B.1), Rect::new(0, 0, W, H), &mut sink());
    assert_eq!(
        a, b,
        "a coordinate clear of the row is not a drawn property"
    );
    assert_eq!(
        table_surface(&a, &theme, &PAIR).pixels(),
        table_surface(&b, &theme, &PAIR).pixels(),
        "…and the two must therefore paint identically"
    );

    let mut latched = TableRow::new(cells());
    latched.on_pointer(&moved(20, 14), Rect::new(0, 0, W, H), &mut sink());
    latched.on_pointer(&PRESS, Rect::new(0, 0, W, H), &mut sink());
    let mut shown = TableRow::new(cells());
    shown.set_state(shown_pressed());
    assert_eq!(latched, shown, "the press latch is not a drawn property");
    assert_eq!(
        table_surface(&latched, &theme, &PAIR).pixels(),
        table_surface(&shown, &theme, &PAIR).pixels(),
        "…and the two must therefore paint identically"
    );
}

#[test]
fn a_table_row_joins_the_focus_field_without_taking_the_ring() {
    let cells = || vec![TableCell::new("Name"), TableCell::numeric("128")];

    let plain = TableRow::new(cells());
    let mut member = TableRow::new(cells());
    member.set_in_focus_field(true);
    let mut ringed = TableRow::new(cells());
    ringed.set_focused(true);

    assert!(member.state().focus.in_focus_field);
    assert!(
        !member.state().focus.focused,
        "membership is not the ring: the row's own action button holds that"
    );
    assert!(
        !ringed.state().focus.in_focus_field,
        "…and the ring is not membership: a composer states each one itself"
    );

    // Membership is part of the row's compared state, exactly as it is for a
    // list row, so a composition whose focus moved onto a row's actions is
    // not mistaken for the one before it and does get shown again.
    assert_ne!(plain, member);
    assert_ne!(ringed, member);

    let mut cleared = member.clone();
    cleared.set_in_focus_field(false);
    assert_eq!(cleared, plain, "leaving the field restores the resting row");
}

#[test]
fn both_row_kinds_can_join_a_focus_field() {
    let mut list = ListRow::new("Name");
    let mut table = TableRow::new(vec![TableCell::new("Name")]);
    list.set_in_focus_field(true);
    table.set_in_focus_field(true);
    assert_eq!(
        list.state().focus,
        table.state().focus,
        "one row family, one focus contract: a section may use either kind"
    );
}

/// A keyboard focus move repaints the column the ring leaves and the column it
/// arrives on, not the header strip.
#[test]
fn a_header_focus_move_reports_the_two_columns() {
    let theme = Theme::dark();
    let bounds = Rect::new(0, 0, W, H);
    let mut header = three_columns();
    let right = Key::Named(NamedKey::Right);
    header.on_key(right, bounds, Scale::ONE, &theme, &COLUMNS, &mut sink());

    let mut damage = sink();
    header.on_key(right, bounds, Scale::ONE, &theme, &COLUMNS, &mut damage);
    assert_eq!(header.focus(), Some(1));
    assert!(
        damage.bounds().width < W,
        "two columns, not the strip: {:?}",
        damage.bounds()
    );
    assert!(
        !damage.is_empty() && damage.bounds().height <= H,
        "and only within the header's own band"
    );
}

#[test]
fn committing_a_sort_reports_the_columns_whose_caret_changes() {
    let bounds = Rect::new(0, 0, W, H);
    let theme = Theme::dark();
    let mut header = three_columns();
    header.adopt_sort(Some((0, SortOrder::Ascending)));

    let mut damage = sink();
    header.set_sort(
        Some((2, SortOrder::Descending)),
        bounds,
        Scale::ONE,
        &theme,
        &COLUMNS,
        &mut damage,
    );

    assert_eq!(header.sort(), Some((2, SortOrder::Descending)));
    for column in [0, 2] {
        let (start, end) =
            column_x_range(&header, &theme, &COLUMNS, column).expect("column laid out");
        assert!(
            damage.contains(Point::new(xi(start + (end - start) / 2), xi(H / 2))),
            "column {column} carries a caret change: {:?}",
            damage.rects()
        );
    }
    let (start, end) = column_x_range(&header, &theme, &COLUMNS, 1).expect("column 1 laid out");
    assert!(
        !damage.contains(Point::new(xi(start + (end - start) / 2), xi(H / 2))),
        "the column between them is untouched"
    );
}

#[test]
fn turning_the_same_column_over_reports_that_column() {
    let bounds = Rect::new(0, 0, W, H);
    let theme = Theme::dark();
    let mut header = three_columns();
    header.adopt_sort(Some((1, SortOrder::Ascending)));

    let mut damage = sink();
    header.set_sort(
        Some((1, SortOrder::Descending)),
        bounds,
        Scale::ONE,
        &theme,
        &COLUMNS,
        &mut damage,
    );

    assert_eq!(header.sort(), Some((1, SortOrder::Descending)));
    let (start, end) = column_x_range(&header, &theme, &COLUMNS, 1).expect("column 1 laid out");
    assert!(
        damage.contains(Point::new(xi(start + (end - start) / 2), xi(H / 2))),
        "the caret it draws there turns over, so the column is repainted"
    );

    // Re-committing the very same sort draws the same caret and reports nothing.
    let mut again = sink();
    header.set_sort(
        Some((1, SortOrder::Descending)),
        bounds,
        Scale::ONE,
        &theme,
        &COLUMNS,
        &mut again,
    );
    assert!(again.is_empty());
}

#[test]
fn adopting_a_sort_reports_nothing_and_admits_what_setting_admits() {
    let bounds = Rect::new(0, 0, W, H);
    let theme = Theme::dark();
    let mut adopted = three_columns();
    let mut reported = three_columns();
    let mut damage = sink();

    for sort in [
        Some((1, SortOrder::Ascending)),
        Some((9, SortOrder::Ascending)),
        None,
    ] {
        adopted.adopt_sort(sort);
        reported.set_sort(sort, bounds, Scale::ONE, &theme, &COLUMNS, &mut damage);
        assert_eq!(
            adopted.sort(),
            reported.sort(),
            "a rebuild must not admit a sort the interactive path refuses"
        );
    }
}

/// A table cell's text, a column's title, and a panel's title are elided with
/// the shared mark when too long for their room rather than cut where it ran
/// out.
#[test]
fn a_table_or_panel_text_too_long_for_its_room_is_elided_with_the_mark() {
    let theme = Theme::dark();
    let columns = [120];
    assert!(
        marks_elision(|text| table_surface(
            &TableRow::new(vec![TableCell::new(text)]),
            &theme,
            &columns
        )),
        "a cell"
    );
    assert!(
        marks_elision(|text| header_surface(
            &TableHeader::new(vec![HeaderColumn::new(text)]),
            &theme,
            Scale::ONE,
            &columns
        )),
        "a column title"
    );
    assert!(
        marks_elision(|text| panel_surface(&Panel::new(text), &theme)),
        "a panel title"
    );
}

/// A drop target washes as a hover does and wears the accent outline, on a
/// tile and on a row alike, so where a carried drag would land reads the
/// same in every collection; a hover alone draws no accent edge.
#[test]
fn a_drop_target_washes_and_wears_the_accent_outline_in_every_collection() {
    let theme = Theme::dark();
    let accent = premul(theme.palette().accent);
    let target = ControlState::idle().with_pointer(PointerState::DragTarget);
    let tile = tile_over_backdrop(target, &theme, None);
    let (left, top, _, bottom) = edges(tile_plate(&theme));
    let edge = (left, top.midpoint(bottom));
    assert_eq!(
        tile.get(edge.0, edge.1),
        Some(accent),
        "the body's edge is outlined"
    );
    assert!(has_pixel(&tile, premul(theme.palette().surface_hover)));
    let hovered = tile_over_backdrop(
        ControlState::idle().with_pointer(PointerState::Hover),
        &theme,
        None,
    );
    assert_ne!(
        hovered.get(edge.0, edge.1),
        Some(accent),
        "a hover draws no accent edge"
    );

    let row = TableRow::new(vec![TableCell::new("Work")]).with_state(target);
    let drawn = table_surface(&row, &theme, &COLUMNS);
    assert_eq!(
        drawn.get(W - 1, H / 2),
        Some(accent),
        "the row's edge is outlined"
    );
    let plain = table_surface(
        &TableRow::new(vec![TableCell::new("Work")]),
        &theme,
        &COLUMNS,
    );
    assert_ne!(plain.get(W - 1, H / 2), Some(accent));
}

/// A tile casting its picture's shadow darkens the ground just below the
/// picture and nothing outside its own bounds, and draws the same pixels
/// whether its artwork brought the shadow or the tile cast it.
#[test]
fn a_tiles_picture_casts_a_soft_shadow_inside_the_tile() {
    let theme = Theme::light();
    let art = artwork(ONE_LINE.icon_side(TILE, Scale::ONE, &theme), ART);
    let render = |tile: IconTile, picture: IconPicture<'_>| {
        let mut s = Surface::new(TW, TH).expect("surface");
        s.fill(BEHIND);
        tile.render(&mut s, TILE, Scale::ONE, &theme, Some(picture));
        s
    };
    let tile = IconTile::new("Report.txt", IconKind::Text);
    let plain = render(tile.clone(), IconPicture::coloured(&art));
    let shadowed = render(
        tile.clone().with_picture_shadow(),
        IconPicture::coloured(&art),
    );
    assert_ne!(plain.pixels(), shadowed.pixels(), "the shadow is drawn");

    let (ix, iy, side) = {
        let core = ONE_LINE
            .core_rect(TILE, Scale::ONE, &theme)
            .expect("a picture");
        let margin = Scale::ONE.scale_length(theme.metrics().control_inset) / 2;
        (
            u32::try_from(core.left()).expect("on surface") + margin,
            u32::try_from(core.top()).expect("on surface") + margin,
            core.width - 2 * margin,
        )
    };
    let below = (ix + side / 2, iy + side);
    let ground = BEHIND.premultiply();
    assert_eq!(plain.get(below.0, below.1), Some(ground));
    assert_ne!(
        shadowed.get(below.0, below.1),
        Some(ground),
        "darkened below"
    );
    assert_eq!(
        shadowed.get(0, 0),
        Some(ground),
        "nothing outside the tile's own ground"
    );

    let cast = IconTile::shadow_cast(Scale::ONE, &theme).expect("the theme casts one");
    let (mask, (x, y)) = tairix_raster::cast_shadow(&art, cast).expect("cast");
    let brought = IconPicture::coloured(&art).with_shadow(tairix_icon::CastShadow {
        mask: &mask,
        offset: Point::new(x, y),
    });
    let cached = render(tile.clone().with_picture_shadow(), brought);
    assert_eq!(cached.pixels(), shadowed.pixels(), "cached and cast alike");

    let withheld = render(
        tile.with_picture_shadow(),
        IconPicture::coloured(&art).withholding_shadow(),
    );
    assert_eq!(
        withheld.pixels(),
        plain.pixels(),
        "a withheld shadow is not cast again by the tile"
    );
}

/// A framed picture — a thumbnail — wears a one-pixel frame in the theme's
/// frame role around the picture's own bounds, not around its square.
#[test]
fn a_framed_picture_wears_a_one_pixel_frame_around_its_own_bounds() {
    let theme = Theme::dark();
    let side = ONE_LINE.icon_side(TILE, Scale::ONE, &theme);
    let art = artwork(side, ART);
    let frame = Rect::new(0, 4, side, side - 8);
    let mut s = Surface::new(TW, TH).expect("surface");
    s.fill(BEHIND);
    IconTile::new("Photo.jpg", IconKind::Text).render(
        &mut s,
        TILE,
        Scale::ONE,
        &theme,
        Some(IconPicture::coloured(&art).with_frame(Some(frame))),
    );
    let core = ONE_LINE
        .core_rect(TILE, Scale::ONE, &theme)
        .expect("a picture");
    let margin =
        i32::try_from(Scale::ONE.scale_length(theme.metrics().control_inset) / 2).expect("small");
    let (left, top) = (core.left() + margin, core.top() + margin);
    let edge = premul(theme.palette().frame);
    let at = |x: i32, y: i32| s.get(u32::try_from(x).expect("on"), u32::try_from(y).expect("on"));
    assert_eq!(at(left + 5, top + 4), Some(edge), "the frame's top edge");
    assert_eq!(at(left, top + 10), Some(edge), "its left edge");
    assert_ne!(
        at(left + 5, top + 3),
        Some(edge),
        "nothing above the picture's bounds"
    );
    assert_ne!(at(left + 5, top + 5), Some(edge), "one pixel thick");
}

// --- A tile laid out beside its picture --------------------------------

/// A beside tile seating a `side`-pixel picture, `width` pixels wide.
fn beside_tile(side: u32, width: u32, theme: &Theme) -> (Rect, TileLayout) {
    let layout = TileLayout::beside();
    let height = layout.height_for(side, Scale::ONE, theme);
    (Rect::new(0, 0, width, height), layout)
}

#[test]
fn a_tile_beside_its_picture_is_one_line_tall_and_draws_the_picture_it_was_sized_for() {
    let theme = Theme::dark();
    let gap = Scale::ONE
        .scale_length(theme.metrics().control_inset)
        .max(1)
        / 2;
    let (bounds, layout) = beside_tile(16, 160, &theme);
    assert_eq!(
        bounds.height,
        16u32.max(name_font().line_height()) + gap * 2,
        "a picture and one line of name, with the half inset round them"
    );
    assert_eq!(layout.icon_side(bounds, Scale::ONE, &theme), 16);
    assert_eq!(layout.label_lines(bounds, Scale::ONE, &theme), 1);
    let narrowest = Rect::new(
        0,
        0,
        layout.width_for(16, Scale::ONE, &theme),
        bounds.height,
    );
    assert_eq!(narrowest.width, 16 + gap * 2);
    assert_eq!(layout.icon_side(narrowest, Scale::ONE, &theme), 16);
}

/// A beside tile narrower than the picture its height seats shrinks the
/// picture to keep it inside the tile, rather than drawing past its trailing
/// edge into whatever lies beside it.
#[test]
fn a_beside_tile_too_narrow_for_its_picture_keeps_the_picture_inside_it() {
    let theme = Theme::dark();
    let (tall, layout) = beside_tile(16, 160, &theme);
    let bounds = Rect::new(4, 4, 16, tall.height);
    let side = layout.icon_side(bounds, Scale::ONE, &theme);
    let gap = Scale::ONE
        .scale_length(theme.metrics().control_inset)
        .max(1)
        / 2;
    assert_eq!(side, 16 - gap * 2);

    // Rasterised at the side the layout reports, as an owner's cache does.
    let art = artwork(side, ART);
    let mut s = Surface::new(40, tall.height + 8).expect("surface");
    s.fill(BEHIND);
    IconTile::new("Notes", IconKind::Text)
        .with_layout(layout)
        .render(
            &mut s,
            bounds,
            Scale::ONE,
            &theme,
            Some(IconPicture::coloured(&art)),
        );
    let ground = BEHIND.premultiply();
    let right = u32::try_from(bounds.right()).expect("on surface");
    for y in 0..s.height() {
        for x in right..s.width() {
            assert_eq!(s.get(x, y), Some(ground), "({x},{y}) is past the tile");
        }
    }
}

#[test]
fn a_beside_tiles_name_runs_from_its_picture_and_is_pressed_there() {
    let theme = Theme::dark();
    let (bounds, layout) = beside_tile(16, 160, &theme);
    let core = layout
        .core_rect(bounds, Scale::ONE, &theme)
        .expect("a picture");
    let name = layout
        .name_target(bounds, Scale::ONE, &theme, "notes.txt", Cut::End)
        .expect("a name");
    let parts = layout
        .parts(bounds, Scale::ONE, &theme, "notes.txt", Cut::End)
        .expect("the tile draws");
    assert!(core.left() < name.left(), "the picture leads");
    assert_eq!(
        name.left(),
        core.right(),
        "the name's target starts where the picture's ends"
    );
    assert!(
        name.right() < bounds.right(),
        "a short name leaves ground beside it"
    );
    assert_eq!(parts.picture, Some(core), "the tile holds the picture");
    assert!(
        parts.name.is_some_and(|part| part.right() >= name.right()),
        "and the name"
    );
    let label = layout
        .label_rect(bounds, Scale::ONE, &theme)
        .expect("a band");
    assert_eq!(label.height, name_font().line_height(), "one line of name");
    assert!(
        label.top() > bounds.top() && label.bottom() < bounds.bottom(),
        "centred on the picture's height"
    );
}

#[test]
fn a_beside_tile_cuts_a_long_name_in_its_middle_and_keeps_its_end() {
    let theme = Theme::dark();
    let (bounds, layout) = beside_tile(16, 120, &theme);
    let name = "a-very-long-holiday-photograph-name.jpeg";
    let mut s = Surface::new(bounds.width, bounds.height).expect("surface");
    IconTile::new(name, IconKind::Image)
        .with_layout(layout)
        .with_name_cut(Cut::Middle { keep: 5 })
        .render(&mut s, bounds, Scale::ONE, &theme, None);
    let target = layout
        .name_target(bounds, Scale::ONE, &theme, name, Cut::Middle { keep: 5 })
        .expect("a name");
    assert!(
        target.right() <= bounds.right(),
        "a name too long for its cell stops inside it"
    );
}
