//! Unit tests for the menu command surface (spec §11.10, §20 checklist).
//!
//! These cover measurement (preferred sizing, the elevated plate and rim), the
//! current-row highlight, the spec §13 denied-vs-disabled distinction and the
//! Authority Mark, the destructive danger rail, the full keyboard model
//! (Up/Down wrap, Home/End, Enter/Space, Escape, submenu open), the pointer
//! hover/click model with fail-closed non-actionable rows, hit-testing, theme
//! switching, and scale.

use alloc::vec;

use tairix_geometry::{Point, Rect, Scale};
use tairix_input::{InputEvent, Key, NamedKey, PointerButton};
use tairix_raster::{Color, Surface};
use tairix_theme::Theme;

use tairix_abi::window_ipc::{
    AppMenu, AppMenuItem, AppMenuItemId, AppMenuLabel, AppMenuReason, AppMenuRow, AppMenuSymbol,
    APP_MENU_REASON_MAX,
};

use crate::damage::sink;
use crate::menu::{
    plate_rect, ChainChild, ChainModel, ChainRow, Menu, MenuAction, MenuItem, MenuMark,
    PlatePlacement, PlateSide,
};
use crate::record::{Fact, FactList};
use crate::state::{AuthorityState, ControlRole, ControlState};
use crate::testkit::{
    beyond_round_rect, control_font, has_pixel, high_contrast, marks_elision, premul, region_has,
    text_ladder,
};

const W: u32 = 200;
const ROW_H: u32 = 24;
const BORDER: u32 = 1;

/// A `u32` coordinate as an `i32` (test coordinates always fit).
fn xi(v: u32) -> i32 {
    i32::try_from(v).expect("coordinate fits in i32")
}

/// The surface-y centre of row `i`.
fn row_centre_y(i: u32) -> i32 {
    xi(BORDER + i * ROW_H + ROW_H / 2)
}

fn render(menu: &Menu, theme: &Theme, height: u32) -> Surface {
    let mut surface = Surface::new(W, height).expect("surface");
    menu.render(&mut surface, Rect::new(0, 0, W, height), Scale::ONE, theme);
    surface
}

/// The chain lays one plate for a band and its rows together, so the rows
/// must take that ground rather than rimming and rounding a second plate
/// inside it — which would notch the outer ground at the rows' top corners
/// and draw the Signal Rim twice.
#[test]
fn painting_rows_alone_lays_no_plate_and_places_them_where_render_does() {
    let theme = Theme::dark();
    let menu = three_item_menu();
    let height = BORDER * 2 + ROW_H * 3;
    let bounds = Rect::new(0, 0, W, height);

    // The corner of a laid plate is rounded away from the ground, so it is
    // where a second plate's rim and its notch would show.
    let mut rows_only = Surface::new(W, height).expect("surface");
    menu.render_rows(&mut rows_only, bounds, 0, Scale::ONE, &theme);
    assert_eq!(
        rows_only.get(0, 0),
        Some(Color::TRANSPARENT.premultiply()),
        "rows alone leave the plate's own corner untouched"
    );
    assert!(
        !has_pixel(&rows_only, premul(theme.palette().surface_raised)),
        "rows alone lay no ground of their own"
    );

    // Row geometry is the control's either way, so the chain hit-tests and
    // draws the same rectangles a standalone menu does.
    for index in 0..menu.len() {
        let rect = menu
            .row_rect(index, bounds, Scale::ONE, &theme)
            .expect("row in range");
        let top = u32::try_from(rect.top()).expect("non-negative");
        let painted = (0..W)
            .flat_map(|x| (top..top + rect.height).map(move |y| (x, y)))
            .any(|(x, y)| rows_only.get(x, y) != Some(Color::TRANSPARENT.premultiply()));
        assert!(painted, "row {index} is drawn where row_rect reports it");
    }
    assert!(
        has_pixel(
            &render(&menu, &theme, height),
            premul(theme.palette().surface_raised)
        ),
        "a standalone menu still lays its own plate"
    );
}

/// A floating surface must come out **actually** see-through. The trap is
/// that the plate's rim is drawn across the whole shape first: compositing a
/// half-opaque ground over it returns an opaque pixel, and the popup then
/// frosts nothing at all on screen while every colour still looks plausible.
#[test]
fn a_floating_menu_lays_a_see_through_ground_over_its_rim() {
    for theme in [Theme::dark(), Theme::light()] {
        let chrome = premul(
            theme
                .palette()
                .surface_raised
                .with_alpha(theme.palette().chrome_alpha),
        );
        let height = BORDER * 2 + ROW_H * 3;
        let floating = render(&three_item_menu(), &theme.clone().floating(), height);
        let interior = floating.get(W / 2, height / 2).expect("in bounds");
        assert_eq!(interior, chrome, "{}: opaque ground", theme.name());
        assert!(
            interior.a < 255,
            "{}: the theme's own chrome covers",
            theme.name()
        );

        // The rim survives as the popup's edge, at the surface's own weight —
        // part of the glass, not a hard line on it — and the ordinary menu is
        // untouched by the option existing.
        let rim = premul(theme.palette().rim.with_alpha(theme.palette().chrome_alpha));
        assert_eq!(
            floating.get(0, height / 2),
            Some(rim),
            "{}: the laid ground ate the rim",
            theme.name()
        );
        assert_ne!(rim, interior, "{}: the edge must read", theme.name());
        let opaque = render(&three_item_menu(), &theme, height);
        assert_eq!(
            opaque.get(W / 2, height / 2),
            Some(premul(theme.palette().surface_raised)),
            "{}: an ordinary menu changed",
            theme.name()
        );
    }
}

fn three_item_menu() -> Menu {
    Menu::new(vec![
        MenuItem::new("Open"),
        MenuItem::new("Save").with_shortcut("Ctrl+S"),
        MenuItem::new("Close"),
    ])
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

// --- Measurement --------------------------------------------------------

#[test]
fn preferred_height_covers_the_rims_and_every_row() {
    let menu = three_item_menu();
    assert_eq!(
        menu.preferred_height(Scale::ONE, &Theme::dark()),
        BORDER * 2 + 3 * ROW_H
    );
}

#[test]
fn preferred_width_is_positive_and_grows_with_a_shortcut() {
    let plain = Menu::new(vec![MenuItem::new("A")]);
    let with_shortcut = Menu::new(vec![MenuItem::new("A").with_shortcut("Ctrl+Shift+A")]);
    let theme = Theme::dark();
    let w0 = plain.preferred_width(Scale::ONE, &theme);
    let w1 = with_shortcut.preferred_width(Scale::ONE, &theme);
    assert!(w0 > 0);
    assert!(w1 > w0);
}

#[test]
fn menu_paints_the_elevated_plate_and_rim() {
    let theme = Theme::dark();
    let h = three_item_menu().preferred_height(Scale::ONE, &theme);
    let surface = render(&three_item_menu(), &theme, h);
    assert!(has_pixel(&surface, premul(theme.palette().surface_raised)));
    assert_eq!(surface.get(0, h / 2), Some(premul(theme.palette().rim)));
    // The extreme corner is rounded away.
    assert_eq!(surface.get(0, 0), Some(Color::TRANSPARENT.premultiply()));
}

// --- Current-row highlight ---------------------------------------------

#[test]
fn current_neutral_row_takes_the_selected_band_rather_than_the_accent() {
    for theme in [Theme::dark(), Theme::light()] {
        let palette = theme.palette();
        let menu = three_item_menu().with_current(1);
        let h = menu.preferred_height(Scale::ONE, &theme);
        let surface = render(&menu, &theme, h);
        let top = BORDER + ROW_H;
        let band = ((BORDER + 2, W - BORDER - 2), (top + 2, top + ROW_H - 2));
        assert!(
            region_has(&surface, band.0, band.1, premul(palette.surface_selected)),
            "an ordinary highlighted row takes the selected band"
        );
        assert!(
            !region_has(&surface, band.0, band.1, premul(palette.accent)),
            "the highlight is a shade of the surface, never the accent hue"
        );
    }
}

#[test]
fn the_selected_band_is_laid_solid_even_on_floating_chrome() {
    // The band says which row will act, so it is a mark rather than a
    // background: taking the chrome alpha would let the wallpaper through and
    // leave the row that acts no heavier than the rest of the plate. This is
    // what two rounds of "the highlight is not visible enough" were.
    let theme = Theme::dark().floating();
    let palette = theme.palette();
    let menu = three_item_menu().with_current(1);
    let h = menu.preferred_height(Scale::ONE, &theme);
    let surface = render(&menu, &theme, h);
    let top = BORDER + ROW_H;
    assert!(
        region_has(
            &surface,
            (BORDER + 2, W - BORDER - 2),
            (top + 2, top + ROW_H - 2),
            premul(palette.surface_selected),
        ),
        "the band keeps its full weight on a translucent plate"
    );
    assert!(
        palette.surface_selected.is_opaque(),
        "and the token it comes from is itself solid"
    );
}

#[test]
fn current_warning_and_danger_rows_keep_their_hue() {
    let theme = Theme::dark();
    let palette = theme.palette();
    for (role, want) in [
        (ControlRole::Destructive, palette.danger),
        (ControlRole::Recovery, palette.recovery),
    ] {
        let menu = Menu::new(vec![
            MenuItem::new("Ok"),
            MenuItem::new("Act").with_role(role),
        ])
        .with_current(1);
        let h = menu.preferred_height(Scale::ONE, &theme);
        let surface = render(&menu, &theme, h);
        let top = BORDER + ROW_H;
        assert!(
            region_has(
                &surface,
                (BORDER + 2, W - BORDER - 2),
                (top + 2, top + ROW_H - 2),
                premul(want),
            ),
            "a {role:?} row stays solid: it must read as a warning whatever is \
             behind the plate"
        );
    }
}

#[test]
fn shade_highlighted_row_keeps_the_plain_foreground() {
    let theme = Theme::dark();
    let palette = theme.palette();
    let menu = three_item_menu().with_current(1);
    let h = menu.preferred_height(Scale::ONE, &theme);
    let surface = render(&menu, &theme, h);
    let top = BORDER + ROW_H;
    let band = ((BORDER, W - BORDER), (top, top + ROW_H));
    assert!(
        region_has(&surface, band.0, band.1, premul(palette.on_surface)),
        "the label reads on the plate's own foreground"
    );
    assert!(
        !region_has(&surface, band.0, band.1, premul(palette.on_accent)),
        "on_accent belongs to an emphasis fill, and this row has none"
    );
}

#[test]
fn current_destructive_row_reads_on_its_emphasis_fill() {
    let theme = Theme::dark();
    let palette = theme.palette();
    let menu = Menu::new(vec![
        MenuItem::new("Ok"),
        MenuItem::new("Delete").with_role(ControlRole::Destructive),
    ])
    .with_current(1);
    let h = menu.preferred_height(Scale::ONE, &theme);
    let surface = render(&menu, &theme, h);
    let top = BORDER + ROW_H;
    assert!(
        region_has(
            &surface,
            (BORDER, W - BORDER),
            (top, top + ROW_H),
            premul(palette.on_accent),
        ),
        "a solid emphasis fill carries the on-emphasis foreground"
    );
}

#[test]
fn a_row_against_the_plates_edge_keeps_to_its_rounded_corners() {
    // Laid square, a highlighted first or last row — its fill, its danger rail
    // and its focus ring — covered the plate's rounded corners and reached
    // past its silhouette.
    for theme in [Theme::dark(), Theme::light(), high_contrast()] {
        let radius = Scale::ONE.scale_length(theme.metrics().popup_corner_radius);
        for index in [0usize, 2] {
            let mut menu = Menu::new(vec![
                MenuItem::new("Erase").with_role(ControlRole::Destructive),
                MenuItem::new("Save"),
                MenuItem::new("Shred").with_role(ControlRole::Destructive),
            ]);
            let h = menu.preferred_height(Scale::ONE, &theme);
            let bounds = Rect::new(0, 0, W, h);
            menu.set_current(Some(index), bounds, Scale::ONE, &theme, &mut sink());
            let surface = render(&menu, &theme, h);
            assert_eq!(
                beyond_round_rect(&surface, radius),
                None,
                "{}: row {index} draws past the plate",
                theme.name()
            );
        }
    }
}

#[test]
fn rows_under_a_band_lay_the_last_one_to_the_plates_own_corners() {
    for theme in [Theme::dark(), Theme::light()] {
        let mut menu = three_item_menu();
        let band = ROW_H;
        let rows_h = menu.preferred_height(Scale::ONE, &theme);
        let h = band + rows_h;
        let rows = Rect::new(0, xi(band), W, rows_h);
        menu.set_current(Some(2), rows, Scale::ONE, &theme, &mut sink());
        let radius = Scale::ONE.scale_length(theme.metrics().popup_corner_radius);
        let mut surface = Surface::new(W, h).expect("surface");
        let _ = crate::paint_titled_surface_plate(
            &mut surface,
            (0, 0, W, h),
            (radius, BORDER),
            band,
            &theme,
            (theme.palette().surface_raised, crate::ChromeLayer::Ground),
        );
        menu.render_rows(
            &mut surface,
            Rect::new(0, 0, W, h),
            band,
            Scale::ONE,
            &theme,
        );
        assert_eq!(
            beyond_round_rect(&surface, radius),
            None,
            "{}: the last row draws past the plate",
            theme.name()
        );
        assert!(
            has_pixel(&surface, premul(theme.palette().surface_selected)),
            "{}: the last row is still highlighted",
            theme.name()
        );
    }
}

#[test]
fn non_current_rows_stay_on_the_plate() {
    let theme = Theme::dark();
    let menu = three_item_menu().with_current(0);
    let h = menu.preferred_height(Scale::ONE, &theme);
    let surface = render(&menu, &theme, h);
    // Row 2 (never current) keeps the raised surface in its empty trailing
    // area (away from the leading label glyphs).
    let top = BORDER + 2 * ROW_H;
    assert_eq!(
        surface.get(W - 15, top + ROW_H / 2),
        Some(premul(theme.palette().surface_raised))
    );
}

// --- spec §13 authority rendering --------------------------------------

#[test]
fn denied_row_shows_the_lock_bead_and_disabled_does_not() {
    let theme = Theme::dark();
    let denied = Menu::new(vec![
        MenuItem::new("Ok"),
        MenuItem::new("Delete")
            .with_state(ControlState::idle().with_authority(AuthorityState::Denied)),
    ]);
    let disabled = Menu::new(vec![
        MenuItem::new("Ok"),
        MenuItem::new("Delete").with_state(ControlState::disabled()),
    ]);
    let h = denied.preferred_height(Scale::ONE, &theme);
    assert!(has_pixel(
        &render(&denied, &theme, h),
        premul(theme.palette().denied)
    ));
    assert!(!has_pixel(
        &render(&disabled, &theme, h),
        premul(theme.palette().denied)
    ));
}

#[test]
fn destructive_row_paints_a_leading_danger_rail() {
    let theme = Theme::dark();
    let menu = Menu::new(vec![
        MenuItem::new("Keep"),
        MenuItem::new("Erase disk").with_role(ControlRole::Destructive),
    ]);
    let h = menu.preferred_height(Scale::ONE, &theme);
    let surface = render(&menu, &theme, h);
    let top = BORDER + ROW_H;
    assert!(region_has(
        &surface,
        (BORDER, BORDER + 3),
        (top, top + ROW_H),
        premul(theme.palette().danger),
    ));
}

/// The leading column a row's picture is drawn in: past the rim and the
/// row's padding, and past the mark gutter on a plate that has one.
fn picture_column(theme: &Theme, gutter: bool) -> (u32, u32) {
    let pad = Scale::ONE.scale_length(theme.metrics().control_inset);
    let side = Menu::icon_side(Scale::ONE, theme);
    let left = BORDER + pad + if gutter { side + pad.div_ceil(2) } else { 0 };
    (left, left + side)
}

/// Whether any pixel of `surface` in `columns` × `rows` is markedly red: the
/// danger hue, which no neutral foreground is.
fn reddened(surface: &Surface, columns: (u32, u32), rows: (u32, u32)) -> bool {
    (rows.0..rows.1).any(|y| {
        (columns.0..columns.1).any(|x| {
            surface.get(x, y).is_some_and(|p| {
                u16::from(p.r) > u16::from(p.g) + 60 && u16::from(p.r) > u16::from(p.b) + 60
            })
        })
    })
}

/// A plate of a neutral row over a destructive one, each drawing a picture.
fn a_delete_under_a_copy() -> Menu {
    Menu::new(vec![
        MenuItem::new("Copy").with_icon(tairix_icon::IconKind::Copy),
        MenuItem::new("Delete")
            .with_icon(tairix_icon::IconKind::Delete)
            .with_role(ControlRole::Destructive),
    ])
}

#[test]
fn a_destructive_rows_glyph_is_the_danger_hue_and_a_neutral_rows_is_not() {
    for theme in [Theme::dark(), Theme::light()] {
        let menu = a_delete_under_a_copy();
        let surface = render(&menu, &theme, menu.preferred_height(Scale::ONE, &theme));
        let column = picture_column(&theme, false);
        let copy = (BORDER, BORDER + ROW_H);
        let delete = (BORDER + ROW_H, BORDER + ROW_H * 2);
        assert!(
            reddened(&surface, column, delete),
            "the bin is drawn in the danger hue"
        );
        assert!(
            !reddened(&surface, column, copy),
            "the copy glyph keeps the foreground"
        );
    }
}

#[test]
fn a_current_destructive_rows_glyph_reads_on_its_danger_highlight() {
    let theme = Theme::dark();
    let menu = a_delete_under_a_copy().with_current(1);
    let surface = render(&menu, &theme, menu.preferred_height(Scale::ONE, &theme));
    let (left, right) = picture_column(&theme, false);
    let on_accent = theme.palette().on_accent;
    let lit = (BORDER + ROW_H..BORDER + ROW_H * 2).any(|y| {
        (left..right).any(|x| {
            surface
                .get(x, y)
                .is_some_and(|p| p.g > 200 && on_accent.g > 200 && p.b > 180)
        })
    });
    assert!(
        lit,
        "the glyph takes the highlight's own foreground, as the label does"
    );
}

#[test]
fn a_disabled_destructive_row_mutes_its_glyph() {
    let theme = Theme::dark();
    let menu = Menu::new(vec![MenuItem::new("Delete")
        .with_icon(tairix_icon::IconKind::Delete)
        .with_role(ControlRole::Destructive)
        .with_state(ControlState::disabled())]);
    let surface = render(&menu, &theme, menu.preferred_height(Scale::ONE, &theme));
    assert!(
        !reddened(
            &surface,
            picture_column(&theme, false),
            (BORDER, BORDER + ROW_H)
        ),
        "a row that cannot act states no danger"
    );
}

#[test]
fn a_plate_of_pictures_gives_its_marks_a_gutter_and_keeps_each_picture() {
    let theme = Theme::dark();
    let plain = Menu::new(vec![
        MenuItem::new("Large icons").with_icon(tairix_icon::IconKind::LargeIcons),
        MenuItem::new("List").with_icon(tairix_icon::IconKind::ListView),
    ]);
    let marked = Menu::new(vec![
        MenuItem::new("Large icons")
            .with_icon(tairix_icon::IconKind::LargeIcons)
            .with_mark(MenuMark::Radio),
        MenuItem::new("List").with_icon(tairix_icon::IconKind::ListView),
    ]);
    let pad = Scale::ONE.scale_length(theme.metrics().control_inset);
    let side = Menu::icon_side(Scale::ONE, &theme);
    assert_eq!(
        marked.preferred_width(Scale::ONE, &theme),
        plain.preferred_width(Scale::ONE, &theme) + side + pad.div_ceil(2),
        "a mark beside a picture costs the plate one gutter"
    );

    let surface = render(&marked, &theme, marked.preferred_height(Scale::ONE, &theme));
    let ink = |columns: (u32, u32), rows: (u32, u32)| {
        (rows.0..rows.1)
            .any(|y| (columns.0..columns.1).any(|x| surface.get(x, y).is_some_and(|p| p.g > 150)))
    };
    let gutter = (BORDER + pad, BORDER + pad + side);
    let pictures = picture_column(&theme, true);
    let (first, second) = (
        (BORDER, BORDER + ROW_H),
        (BORDER + ROW_H, BORDER + ROW_H * 2),
    );
    assert!(
        ink(gutter, first),
        "the chosen row's bullet sits in the gutter"
    );
    assert!(
        ink(pictures, first),
        "and its picture still shows beside it"
    );
    assert!(
        !ink(gutter, second),
        "an unmarked row leaves the gutter bare"
    );
    assert!(
        ink(pictures, second),
        "with its picture lined up under the first"
    );
}

#[test]
fn a_plate_without_pictures_keeps_a_mark_in_its_one_column() {
    let theme = Theme::dark();
    let plain = Menu::new(vec![MenuItem::new("Small"), MenuItem::new("Large")]);
    let marked = Menu::new(vec![
        MenuItem::new("Small").with_mark(MenuMark::Radio),
        MenuItem::new("Large"),
    ]);
    assert_eq!(
        marked.preferred_width(Scale::ONE, &theme),
        plain.preferred_width(Scale::ONE, &theme),
        "a choice list without pictures is laid out as it always was"
    );
}

#[test]
fn a_resolved_glyph_draws_the_pixels_a_rasterised_one_does() {
    let theme = Theme::light();
    let mut menu = a_delete_under_a_copy();
    let height = menu.preferred_height(Scale::ONE, &theme);
    let before = render(&menu, &theme, height);
    menu.resolve_glyphs(Scale::ONE, &theme);
    let side = Menu::icon_side(Scale::ONE, &theme);
    assert!(
        menu.items()
            .iter()
            .all(|item| item.held_glyph_side() == Some(side)),
        "every row holds its glyph at the side it is drawn"
    );
    assert_eq!(render(&menu, &theme, height).pixels(), before.pixels());
}

/// A chain resolves its glyphs once, on its model: a plate built from it
/// afterwards, as a reopened submenu is, carries every mask already.
#[test]
fn a_chain_resolves_its_glyphs_once_for_every_plate_built_from_it() {
    let theme = Theme::dark();
    let mut model = ChainModel::new("App");
    let more = model.push(ChainRow::submenu(
        AppMenuSymbol::View,
        MenuItem::new("More"),
    ));
    model.push(ChainRow::item(wire_id(1), AppMenuSymbol::Copy, MenuItem::new("Copy")).under(more));
    model.push(
        ChainRow::item(wire_id(2), AppMenuSymbol::Delete, MenuItem::new("Delete")).under(more),
    );
    model.resolve_glyphs(Scale::ONE, &theme);

    let side = Menu::icon_side(Scale::ONE, &theme);
    let plate = Menu::new(
        model
            .rows()
            .iter()
            .filter(|row| row.parent() == Some(more))
            .map(|row| row.drawn().clone())
            .collect(),
    );
    assert!(
        plate
            .items()
            .iter()
            .all(|item| item.held_glyph_side() == Some(side)),
        "the plate rasterises nothing of its own"
    );
}

/// A model restating a shown one takes the pictures that one holds — the
/// glyphs of the symbols both show, the artwork of the sources both name —
/// so only what it adds is resolved, and rows saying the same compare equal.
#[test]
fn a_restated_model_takes_the_pictures_it_already_holds() {
    let theme = Theme::dark();
    let mut shown = ChainModel::new("App");
    shown.push(ChainRow::item(
        wire_id(1),
        AppMenuSymbol::Copy,
        MenuItem::new("Copy"),
    ));
    shown.push(ChainRow::item(
        wire_id(2),
        AppMenuSymbol::Delete,
        MenuItem::new("Delete"),
    ));
    shown.resolve_glyphs(Scale::ONE, &theme);

    let mut restated = ChainModel::new("App");
    restated.push(ChainRow::item(
        wire_id(2),
        AppMenuSymbol::Delete,
        MenuItem::new("Delete"),
    ));
    restated.push(ChainRow::item(
        wire_id(3),
        AppMenuSymbol::Paste,
        MenuItem::new("Paste"),
    ));
    restated.adopt_pictures(&shown);
    let side = Menu::icon_side(Scale::ONE, &theme);
    let held = |model: &ChainModel| -> alloc::vec::Vec<Option<u32>> {
        model
            .rows()
            .iter()
            .map(|row| row.drawn().held_glyph_side())
            .collect()
    };
    assert_eq!(
        held(&restated),
        [Some(side), None],
        "Delete taken, Paste new"
    );
    restated.resolve_glyphs(Scale::ONE, &theme);
    assert_eq!(held(&restated), [Some(side), Some(side)]);

    let bundle = "/System/Applications/Editor.app";
    let row = |item: MenuItem| ChainRow::item(wire_id(4), AppMenuSymbol::Application, item);
    let art = Surface::new(side, side).expect("a picture");
    let mut pictured = ChainModel::new("App");
    pictured.push(row(MenuItem::new("Editor").with_artwork(art)).from_bundle(bundle));
    let mut fresh = ChainModel::new("App");
    fresh.push(row(MenuItem::new("Editor")).from_bundle(bundle));
    assert_ne!(fresh, pictured, "a picture landed on the shown row");
    fresh.adopt_pictures(&pictured);
    assert_eq!(fresh, pictured, "and the restated row takes it");
}

// --- Keyboard -----------------------------------------------------------

#[test]
fn down_and_up_move_the_current_row_and_wrap() {
    let theme = Theme::dark();
    let mut menu = three_item_menu();
    let bounds = Rect::new(0, 0, W, menu.preferred_height(Scale::ONE, &theme));
    assert_eq!(
        menu.on_key(
            Key::Named(NamedKey::Down),
            bounds,
            Scale::ONE,
            &theme,
            &mut sink()
        ),
        None
    );
    assert_eq!(menu.current(), Some(0));
    menu.on_key(
        Key::Named(NamedKey::Down),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    menu.on_key(
        Key::Named(NamedKey::Down),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    assert_eq!(menu.current(), Some(2));
    menu.on_key(
        Key::Named(NamedKey::Down),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    assert_eq!(menu.current(), Some(0), "down wraps to the top");
    menu.on_key(
        Key::Named(NamedKey::Up),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    assert_eq!(menu.current(), Some(2), "up wraps to the bottom");
}

#[test]
fn home_and_end_jump_to_the_ends() {
    let theme = Theme::dark();
    let mut menu = three_item_menu().with_current(1);
    let bounds = Rect::new(0, 0, W, menu.preferred_height(Scale::ONE, &theme));
    menu.on_key(
        Key::Named(NamedKey::Home),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    assert_eq!(menu.current(), Some(0));
    menu.on_key(
        Key::Named(NamedKey::End),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    assert_eq!(menu.current(), Some(2));
}

#[test]
fn enter_and_space_activate_the_current_row() {
    let theme = Theme::dark();
    let mut menu = three_item_menu().with_current(1);
    let bounds = Rect::new(0, 0, W, menu.preferred_height(Scale::ONE, &theme));
    assert_eq!(
        menu.on_key(
            Key::Named(NamedKey::Enter),
            bounds,
            Scale::ONE,
            &theme,
            &mut sink()
        ),
        Some(MenuAction::Activated { index: 1 })
    );
    assert_eq!(
        menu.on_key(Key::Char(' '), bounds, Scale::ONE, &theme, &mut sink()),
        Some(MenuAction::Activated { index: 1 })
    );
}

#[test]
fn escape_dismisses() {
    let theme = Theme::dark();
    let mut menu = three_item_menu().with_current(0);
    let bounds = Rect::new(0, 0, W, menu.preferred_height(Scale::ONE, &theme));
    assert_eq!(
        menu.on_key(
            Key::Named(NamedKey::Escape),
            bounds,
            Scale::ONE,
            &theme,
            &mut sink()
        ),
        Some(MenuAction::Dismissed)
    );
}

/// The keyboard's Right key is the one gesture that means only "open the
/// child"; Enter and a click activate the row, chevron or not.
///
/// A row may legitimately act *and* open a child, so what a click on a
/// chevroned row means belongs to the owner's model — this control owns rows
/// and chevrons, not what a chevron implies.
#[test]
fn a_chevroned_row_activates_and_only_right_walks_into_it() {
    let theme = Theme::dark();
    let mut menu = Menu::new(vec![MenuItem::new("More").with_submenu(true)]).with_current(0);
    let bounds = Rect::new(0, 0, W, menu.preferred_height(Scale::ONE, &theme));
    assert_eq!(
        menu.on_key(
            Key::Named(NamedKey::Right),
            bounds,
            Scale::ONE,
            &theme,
            &mut sink()
        ),
        Some(MenuAction::OpenSubmenu { index: 0 })
    );
    assert_eq!(
        menu.on_key(
            Key::Named(NamedKey::Enter),
            bounds,
            Scale::ONE,
            &theme,
            &mut sink()
        ),
        Some(MenuAction::Activated { index: 0 })
    );
    // And a completed click on it reports the same activation an unchevroned
    // row's click does.
    let row = menu
        .row_rect(0, bounds, Scale::ONE, &theme)
        .expect("the row is laid out");
    let at = Point::new(row.left() + 2, row.top() + 2);
    assert_eq!(
        menu.on_pointer(
            &InputEvent::PointerMoved { to: at },
            bounds,
            Scale::ONE,
            &theme,
            &mut sink()
        ),
        None
    );
    assert_eq!(
        menu.on_pointer(
            &InputEvent::PointerPressed {
                button: PointerButton::Primary
            },
            bounds,
            Scale::ONE,
            &theme,
            &mut sink()
        ),
        None
    );
    assert_eq!(
        menu.on_pointer(
            &InputEvent::PointerReleased {
                button: PointerButton::Primary
            },
            bounds,
            Scale::ONE,
            &theme,
            &mut sink()
        ),
        Some(MenuAction::Activated { index: 0 })
    );
}

#[test]
fn disabled_current_row_never_activates() {
    let theme = Theme::dark();
    let mut menu = Menu::new(vec![
        MenuItem::new("Ok"),
        MenuItem::new("Nope").with_state(ControlState::disabled()),
    ]);
    let bounds = Rect::new(0, 0, W, menu.preferred_height(Scale::ONE, &theme));
    menu.on_key(
        Key::Named(NamedKey::End),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    assert_eq!(menu.current(), Some(1));
    assert_eq!(
        menu.on_key(
            Key::Named(NamedKey::Enter),
            bounds,
            Scale::ONE,
            &theme,
            &mut sink()
        ),
        None
    );
}

// --- Pointer ------------------------------------------------------------

#[test]
fn hover_sets_the_current_row_and_click_activates_it() {
    let theme = Theme::dark();
    let mut menu = three_item_menu();
    let h = menu.preferred_height(Scale::ONE, &theme);
    let bounds = Rect::new(0, 0, W, h);
    let y = row_centre_y(1);
    assert_eq!(
        menu.on_pointer(
            &moved(xi(W) / 2, y),
            bounds,
            Scale::ONE,
            &theme,
            &mut sink()
        ),
        None
    );
    assert_eq!(menu.current(), Some(1));
    assert_eq!(
        menu.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
    assert_eq!(
        menu.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &mut sink()),
        Some(MenuAction::Activated { index: 1 })
    );
}

/// The row whose child is open keeps the highlight while the pointer crosses
/// another row, and the rim where no row is, on its way to the child.
#[test]
fn a_held_row_keeps_the_highlight_wherever_the_pointer_travels() {
    let theme = Theme::dark();
    let mut menu = three_item_menu();
    let h = menu.preferred_height(Scale::ONE, &theme);
    let bounds = Rect::new(0, 0, W, h);
    let _ = menu.on_pointer(
        &moved(xi(W) / 2, row_centre_y(0)),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    menu.hold(Some(0));
    for at in [
        moved(xi(W) / 2, row_centre_y(1)),
        moved(xi(W) - 1, row_centre_y(0)),
    ] {
        let _ = menu.on_pointer(&at, bounds, Scale::ONE, &theme, &mut sink());
        assert_eq!(menu.current(), Some(0));
    }
}

/// Releasing a hold while the pointer is still hands the highlight to the row
/// under it, and reports both rows the highlight moved between.
#[test]
fn releasing_a_hold_highlights_the_row_under_a_still_pointer() {
    let theme = Theme::dark();
    let mut menu = three_item_menu();
    let h = menu.preferred_height(Scale::ONE, &theme);
    let bounds = Rect::new(0, 0, W, h);
    menu.hold(Some(0));
    let _ = menu.on_pointer(
        &moved(xi(W) / 2, row_centre_y(2)),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    assert_eq!(menu.current(), Some(0));

    menu.hold(None);
    let mut damage = sink();
    menu.refresh_hover(bounds, Scale::ONE, &theme, &mut damage);
    assert_eq!(menu.current(), Some(2));
    for row in [0, 2] {
        let rect = menu
            .row_rect(row, bounds, Scale::ONE, &theme)
            .expect("a row");
        assert!(
            damage.rects().iter().any(|d| d.intersection(&rect) == rect),
            "row {row} reported"
        );
    }
}

#[test]
fn release_outside_the_pressed_row_does_not_activate() {
    let theme = Theme::dark();
    let mut menu = three_item_menu();
    let h = menu.preferred_height(Scale::ONE, &theme);
    let bounds = Rect::new(0, 0, W, h);
    menu.on_pointer(
        &moved(xi(W) / 2, row_centre_y(0)),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    menu.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &mut sink());
    menu.on_pointer(
        &moved(xi(W) / 2, row_centre_y(2)),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    assert_eq!(
        menu.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
}

#[test]
fn row_at_maps_points_to_rows() {
    let theme = Theme::dark();
    let menu = three_item_menu();
    let h = menu.preferred_height(Scale::ONE, &theme);
    let bounds = Rect::new(0, 0, W, h);
    assert_eq!(
        menu.row_at(
            bounds,
            Scale::ONE,
            &theme,
            Point::new(xi(W) / 2, row_centre_y(0))
        ),
        Some(0)
    );
    assert_eq!(
        menu.row_at(
            bounds,
            Scale::ONE,
            &theme,
            Point::new(xi(W) / 2, row_centre_y(2))
        ),
        Some(2)
    );
    assert_eq!(
        menu.row_at(bounds, Scale::ONE, &theme, Point::new(-5, 5)),
        None
    );
}

#[test]
fn row_rect_is_the_forward_mirror_of_row_at() {
    let theme = Theme::dark();
    let menu = three_item_menu();
    let h = menu.preferred_height(Scale::ONE, &theme);
    let bounds = Rect::new(0, 0, W, h);
    // Every row's rect centre hit-tests back to that row, and an out-of-range
    // index yields no rect (fail closed).
    for index in 0..3 {
        let rect = menu
            .row_rect(index, bounds, Scale::ONE, &theme)
            .expect("row rect");
        let centre = Point::new(
            rect.left() + i32::try_from(rect.width / 2).unwrap(),
            rect.top() + i32::try_from(rect.height / 2).unwrap(),
        );
        assert_eq!(
            menu.row_at(bounds, Scale::ONE, &theme, centre),
            Some(index),
            "row {index} rect round-trips"
        );
    }
    assert_eq!(menu.row_rect(3, bounds, Scale::ONE, &theme), None);
}

// --- Theme switching and scale -----------------------------------------

#[test]
fn theme_switch_repaints_the_rim() {
    let menu = three_item_menu();
    let h = menu.preferred_height(Scale::ONE, &Theme::dark());
    let dark = render(&menu, &Theme::dark(), h);
    let light = render(&menu, &Theme::light(), h);
    assert_ne!(dark.get(0, h / 2), light.get(0, h / 2));
}

#[test]
fn renders_at_a_larger_scale_without_panicking() {
    let theme = Theme::dark();
    let scale = Scale::from_percent(200).expect("valid scale");
    let menu = three_item_menu();
    let h = menu.preferred_height(scale, &theme);
    let mut surface = Surface::new(W * 2, h).expect("surface");
    menu.render(&mut surface, Rect::new(0, 0, W * 2, h), scale, &theme);
    assert!(has_pixel(&surface, premul(theme.palette().surface_raised)));
}

// --- Render-equivalence equality (the host's repaint gate) ----------------

#[test]
fn hit_test_bookkeeping_is_invisible_to_a_menu() {
    let theme = Theme::dark();
    let h = ROW_H * 3 + BORDER * 2;
    let bounds = Rect::new(0, 0, W, h);
    let away = moved(xi(W) + 40, xi(h) + 40);

    // Two samples clear of the menu, so only the recorded coordinate differs.
    let mut a = three_item_menu();
    let mut b = a.clone();
    a.on_pointer(&away, bounds, Scale::ONE, &theme, &mut sink());
    b.on_pointer(
        &moved(xi(W) + 90, xi(h) + 12),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    assert_eq!(
        a, b,
        "a coordinate clear of the menu is not a drawn property"
    );
    assert_eq!(
        render(&a, &theme, h).pixels(),
        render(&b, &theme, h).pixels(),
        "…and the two must therefore paint identically"
    );

    // Both hover row 1, so the highlight matches; only one of them holds the
    // press, and which row a release would activate is not drawn.
    let over_row = moved(xi(W) / 2, row_centre_y(1));
    let mut latched = three_item_menu();
    latched.on_pointer(&over_row, bounds, Scale::ONE, &theme, &mut sink());
    latched.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &mut sink());
    let mut hovered = three_item_menu();
    hovered.on_pointer(&over_row, bounds, Scale::ONE, &theme, &mut sink());
    assert_eq!(latched, hovered, "the armed row is not a drawn property");
    assert_eq!(
        render(&latched, &theme, h).pixels(),
        render(&hovered, &theme, h).pixels(),
        "…and the two must therefore paint identically"
    );
}

/// A menu whose middle row opens a second group.
fn grouped_menu() -> Menu {
    Menu::new(vec![
        MenuItem::new("Open"),
        MenuItem::new("Configure").with_group_break(true),
        MenuItem::new("Shut Down").with_role(ControlRole::Destructive),
    ])
}

/// A group break costs its rule and half a control gap either side, not a
/// whole gap: at normal density that is 9 pixels rather than 15.
#[test]
fn a_group_break_band_is_its_rule_and_half_a_gap_either_side() {
    let theme = Theme::dark();
    let half_gap = theme.metrics().control_gap.div_ceil(2);
    let band = grouped_menu().preferred_height(Scale::ONE, &theme)
        - three_item_menu().preferred_height(Scale::ONE, &theme);
    assert_eq!(band, theme.metrics().border_thickness + 2 * half_gap);
    assert_eq!(band, 9);
}

#[test]
fn a_group_break_adds_its_band_to_the_preferred_height() {
    let theme = Theme::dark();
    let plain = three_item_menu().preferred_height(Scale::ONE, &theme);
    let grouped = grouped_menu().preferred_height(Scale::ONE, &theme);
    assert!(
        grouped > plain,
        "the divider band must claim height of its own: {grouped} vs {plain}"
    );
    // One break only, so exactly one band is added.
    let band = grouped - plain;
    let two_breaks = Menu::new(vec![
        MenuItem::new("Open"),
        MenuItem::new("Configure").with_group_break(true),
        MenuItem::new("Shut Down").with_group_break(true),
    ])
    .preferred_height(Scale::ONE, &theme);
    assert_eq!(two_breaks, plain + band * 2, "each break adds one band");
}

#[test]
fn a_group_break_on_the_first_row_draws_nothing() {
    let theme = Theme::dark();
    let broken = Menu::new(vec![
        MenuItem::new("Open").with_group_break(true),
        MenuItem::new("Save").with_shortcut("Ctrl+S"),
        MenuItem::new("Close"),
    ]);
    let h = three_item_menu().preferred_height(Scale::ONE, &theme);
    assert_eq!(
        broken.preferred_height(Scale::ONE, &theme),
        h,
        "there is no preceding group to divide from"
    );
    assert_eq!(
        render(&broken, &theme, h).pixels(),
        render(&three_item_menu(), &theme, h).pixels(),
        "…and it must therefore paint as an unbroken menu"
    );
}

#[test]
fn the_divider_paints_a_rule_between_the_two_groups() {
    let theme = Theme::dark();
    let menu = grouped_menu();
    let h = menu.preferred_height(Scale::ONE, &theme);
    let bounds = Rect::new(0, 0, W, h);
    let surface = render(&menu, &theme, h);

    // The rule sits in the gap between the row that closes the first group
    // and the row that opens the second.
    let above = menu.row_rect(0, bounds, Scale::ONE, &theme).expect("row 0");
    let below = menu.row_rect(1, bounds, Scale::ONE, &theme).expect("row 1");
    let gap_top = u32::try_from(above.top()).expect("in range") + above.height;
    let gap_bottom = u32::try_from(below.top()).expect("in range");
    assert!(gap_bottom > gap_top, "the divider band separates the rows");
    assert!(
        region_has(
            &surface,
            (BORDER, W - BORDER),
            (gap_top, gap_bottom),
            premul(theme.palette().border),
        ),
        "the divider rule is drawn in the band between the groups"
    );
}

#[test]
fn a_point_in_the_divider_band_belongs_to_no_row() {
    let theme = Theme::dark();
    let menu = grouped_menu();
    let h = menu.preferred_height(Scale::ONE, &theme);
    let bounds = Rect::new(0, 0, W, h);
    let above = menu.row_rect(0, bounds, Scale::ONE, &theme).expect("row 0");
    let below = menu.row_rect(1, bounds, Scale::ONE, &theme).expect("row 1");
    let gap_top = above.top() + xi(above.height);
    let gap_bottom = below.top();
    for y in gap_top..gap_bottom {
        assert_eq!(
            menu.row_at(bounds, Scale::ONE, &theme, Point::new(xi(W) / 2, y)),
            None,
            "the divider band at y={y} is inert"
        );
    }
}

#[test]
fn a_click_landing_in_the_divider_band_activates_nothing() {
    let theme = Theme::dark();
    let mut menu = grouped_menu();
    let h = menu.preferred_height(Scale::ONE, &theme);
    let bounds = Rect::new(0, 0, W, h);
    let above = menu.row_rect(0, bounds, Scale::ONE, &theme).expect("row 0");
    let y = above.top() + xi(above.height);
    let at = moved(xi(W) / 2, y);
    assert_eq!(
        menu.on_pointer(&at, bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
    assert_eq!(menu.current(), None, "no row highlights from the gap");
    assert_eq!(
        menu.on_pointer(&PRESS, bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
    assert_eq!(
        menu.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, &mut sink()),
        None
    );
}

#[test]
fn keyboard_navigation_is_unaffected_by_a_group_break() {
    // The divider is a property of the row that opens the group, not a row of
    // its own, so there is no separator slot for Down/Up to skip over.
    let theme = Theme::dark();
    let mut menu = grouped_menu();
    let bounds = Rect::new(0, 0, W, menu.preferred_height(Scale::ONE, &theme));
    for expected in [0, 1, 2, 0] {
        menu.on_key(
            Key::Named(NamedKey::Down),
            bounds,
            Scale::ONE,
            &theme,
            &mut sink(),
        );
        assert_eq!(menu.current(), Some(expected));
    }
    menu.on_key(
        Key::Named(NamedKey::End),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    assert_eq!(menu.current(), Some(2), "End reaches the last command");
    menu.on_key(
        Key::Named(NamedKey::Home),
        bounds,
        Scale::ONE,
        &theme,
        &mut sink(),
    );
    assert_eq!(menu.current(), Some(0), "Home reaches the first command");
    assert_eq!(
        menu.on_key(
            Key::Named(NamedKey::Enter),
            bounds,
            Scale::ONE,
            &theme,
            &mut sink()
        ),
        Some(MenuAction::Activated { index: 0 }),
        "reported indices stay indices into the caller's command list"
    );
}

#[test]
fn grouped_row_rects_still_mirror_hit_testing() {
    let theme = Theme::dark();
    let menu = grouped_menu();
    let h = menu.preferred_height(Scale::ONE, &theme);
    let bounds = Rect::new(0, 0, W, h);
    for index in 0..3 {
        let rect = menu
            .row_rect(index, bounds, Scale::ONE, &theme)
            .expect("row rect");
        let centre = Point::new(
            rect.left() + xi(rect.width / 2),
            rect.top() + xi(rect.height / 2),
        );
        assert_eq!(
            menu.row_at(bounds, Scale::ONE, &theme, centre),
            Some(index),
            "grouped row {index} rect round-trips"
        );
    }
    assert_eq!(menu.row_rect(3, bounds, Scale::ONE, &theme), None);
}

/// The rule stops a whole control gap short of either rim, whatever the
/// contrast: halving the gap above and below it did not narrow it.
#[test]
fn the_divider_rule_stops_a_control_gap_short_of_either_rim() {
    for theme in [Theme::dark(), high_contrast()] {
        let menu = grouped_menu();
        let h = menu.preferred_height(Scale::ONE, &theme);
        let bounds = Rect::new(0, 0, W, h);
        let surface = render(&menu, &theme, h);
        let below = menu.row_rect(1, bounds, Scale::ONE, &theme).expect("row 1");
        let rule_y = u32::try_from(below.top()).expect("in range")
            - theme.metrics().control_gap.div_ceil(2)
            - 1;
        let border = premul(theme.palette().border);
        let plate_rim = crate::paint::plate_border(&theme, Scale::ONE);
        let inked: alloc::vec::Vec<u32> = (plate_rim..W - plate_rim)
            .filter(|&x| surface.get(x, rule_y) == Some(border))
            .collect();
        let inset = theme.metrics().control_gap;
        assert_eq!(
            (inked.first().copied(), inked.last().copied()),
            (Some(plate_rim + inset), Some(W - plate_rim - inset - 1)),
            "{}",
            theme.name()
        );
    }
}

#[test]
fn a_heavier_contrast_theme_thickens_the_divider() {
    let theme = Theme::dark();
    let heavy = high_contrast();
    let plain_rows = three_item_menu();
    let grouped = grouped_menu();
    let band = grouped.preferred_height(Scale::ONE, &theme)
        - plain_rows.preferred_height(Scale::ONE, &theme);
    let heavy_band = grouped.preferred_height(Scale::ONE, &heavy)
        - plain_rows.preferred_height(Scale::ONE, &heavy);
    assert!(
        heavy_band > band,
        "high contrast must widen the rule: {heavy_band} vs {band}"
    );
}

// --- Anchored popup placement -------------------------------------------

#[test]
fn anchored_rect_places_the_top_left_at_the_anchor_when_it_fits() {
    let theme = Theme::dark();
    let menu = three_item_menu();
    let viewport = Rect::new(0, 0, 800, 600);
    let rect = menu.anchored_rect(Point::new(40, 30), viewport, Scale::ONE, &theme);
    assert_eq!((rect.origin.x, rect.origin.y), (40, 30));
    assert!(rect.width > 0 && rect.height > 0);
}

#[test]
fn anchored_rect_shifts_left_near_the_right_edge() {
    let theme = Theme::dark();
    let menu = three_item_menu();
    let viewport = Rect::new(0, 0, 800, 600);
    let anchor = Point::new(798, 30);
    let rect = menu.anchored_rect(anchor, viewport, Scale::ONE, &theme);
    assert!(
        rect.origin.x < anchor.x,
        "an anchor near the right edge shifts the menu left off it"
    );
    assert!(rect.origin.x + xi(rect.width) <= xi(viewport.width));
}

#[test]
fn anchored_rect_shifts_up_near_the_bottom_edge() {
    let theme = Theme::dark();
    let menu = three_item_menu();
    let viewport = Rect::new(0, 0, 800, 600);
    let anchor = Point::new(30, 598);
    let rect = menu.anchored_rect(anchor, viewport, Scale::ONE, &theme);
    assert!(
        rect.origin.y < anchor.y,
        "an anchor near the bottom edge shifts the menu up off it"
    );
    assert!(rect.origin.y + xi(rect.height) <= xi(viewport.height));
}

#[test]
fn anchored_rect_shifts_both_ways_at_a_corner() {
    let theme = Theme::dark();
    let menu = three_item_menu();
    let viewport = Rect::new(0, 0, 800, 600);
    let corner = menu.anchored_rect(Point::new(798, 598), viewport, Scale::ONE, &theme);
    assert!(
        corner.origin.x >= 0 && corner.origin.y >= 0,
        "the menu never leaves the viewport origin"
    );
    assert!(corner.origin.x + xi(corner.width) <= xi(viewport.width));
    assert!(corner.origin.y + xi(corner.height) <= xi(viewport.height));
}

#[test]
fn anchored_rect_clamps_to_a_viewport_smaller_than_the_menu() {
    let theme = Theme::dark();
    let menu = three_item_menu();
    let tiny = Rect::new(0, 0, 10, 8);
    let rect = menu.anchored_rect(Point::new(3, 3), tiny, Scale::ONE, &theme);
    assert!(rect.width >= 1 && rect.width <= tiny.width);
    assert!(rect.height >= 1 && rect.height <= tiny.height);
    assert!(rect.origin.x >= 0 && rect.origin.y >= 0);
}

#[test]
fn anchored_rect_grows_with_a_larger_scale() {
    let theme = Theme::dark();
    let menu = three_item_menu();
    let viewport = Rect::new(0, 0, 1600, 1200);
    let anchor = Point::new(10, 10);
    let unscaled = menu.anchored_rect(anchor, viewport, Scale::ONE, &theme);
    let scale = Scale::from_percent(200).expect("valid scale");
    let doubled = menu.anchored_rect(anchor, viewport, scale, &theme);
    assert!(doubled.width > unscaled.width);
    assert!(doubled.height > unscaled.height);
}

// --- The theme owns the face -------------------------------------------

/// A menu measures and paints with the *theme's* interface face, so a theme
/// that authors larger interface text yields a wider plate and different
/// pixels for the same rows.
///
/// The regression: the menu used to measure with a face handed in by whoever
/// drew it and never consulted `theme.fonts()` at all, so both assertions
/// below held equal — its typography followed the drawing application rather
/// than the desktop. The graphical terminal handed it the monospace grid face
/// at the user's terminal text size, and the menu duly rendered in it.
#[test]
fn the_plate_measures_and_paints_with_the_themes_own_interface_face() {
    let small = text_ladder(tairix_theme::Fonts::MIN_BASE_SIZE_PX);
    let large = text_ladder(tairix_theme::Fonts::MAX_BASE_SIZE_PX);
    let menu = three_item_menu();

    let narrow = menu.preferred_width(Scale::ONE, &small);
    let wide = menu.preferred_width(Scale::ONE, &large);
    assert!(
        wide > narrow,
        "a larger interface face must widen the plate"
    );

    let viewport = Rect::new(0, 0, 1600, 1200);
    let anchor = Point::new(10, 10);
    assert!(
        menu.anchored_rect(anchor, viewport, Scale::ONE, &large)
            .width
            > menu
                .anchored_rect(anchor, viewport, Scale::ONE, &small)
                .width,
        "the placement rule must size from the same face"
    );

    // Measuring right while painting with something else would still be the
    // defect, so the drawn rows must differ too.
    let h = menu.preferred_height(Scale::ONE, &small);
    assert_ne!(
        render(&menu, &small, h).pixels(),
        render(&menu, &large, h).pixels(),
        "the rows must be drawn in the face the theme names"
    );
}

/// A row is never shorter than the line of text it draws, so a theme whose
/// type ladder rises above the standard control height gets taller rows rather
/// than labels cut off inside them.
///
/// The standard control height is a floor, not a fit: the shipped themes sit
/// under it and are unchanged, but a theme may author text up to
/// `Fonts::MAX_BASE_SIZE_PX` and once did so into a row pinned at 28 physical
/// pixels.
#[test]
fn a_row_grows_to_hold_text_taller_than_the_standard_control_height() {
    let menu = three_item_menu();
    let shipped = Theme::dark();
    let standard = Scale::ONE.scale_length(shipped.metrics().control_height);
    assert!(control_font(&shipped, Scale::ONE).line_height() < standard);
    assert_eq!(
        menu.preferred_height(Scale::ONE, &shipped),
        BORDER * 2 + 3 * standard,
        "a theme under the floor keeps the standard row"
    );

    let tall = text_ladder(tairix_theme::Fonts::MAX_BASE_SIZE_PX);
    let line = control_font(&tall, Scale::ONE).line_height();
    assert!(
        line > standard,
        "the fixture must clear the floor to test it"
    );
    assert_eq!(
        menu.preferred_height(Scale::ONE, &tall),
        BORDER * 2 + 3 * line,
        "a row must hold the line it draws"
    );
}

/// A keyboard move repaints the row the highlight leaves and the row it
/// arrives on, and nothing else in the popup.
#[test]
fn a_keyboard_move_reports_the_two_rows_it_moves_between() {
    let theme = Theme::dark();
    let mut menu = three_item_menu();
    let h = menu.preferred_height(Scale::ONE, &theme);
    let bounds = Rect::new(0, 0, W, h);
    let down = Key::Named(NamedKey::Down);
    // The first Down lands the highlight on row 0, the second moves it.
    menu.on_key(down, bounds, Scale::ONE, &theme, &mut sink());
    let mut damage = sink();
    menu.on_key(down, bounds, Scale::ONE, &theme, &mut damage);

    let row = |i| menu.row_rect(i, bounds, Scale::ONE, &theme).expect("row");
    assert_eq!(
        damage.bounds(),
        row(0).union(&row(1)),
        "the report covers the row left and the row entered"
    );
    assert!(
        !damage.intersects(row(2)),
        "and no row the highlight never touched"
    );
}

/// Pointer motion inside one row changes no pixel, so it reports nothing —
/// this is the sample rate a host would otherwise repaint the popup at.
#[test]
fn motion_within_one_row_reports_nothing() {
    let theme = Theme::dark();
    let mut menu = three_item_menu();
    let h = menu.preferred_height(Scale::ONE, &theme);
    let bounds = Rect::new(0, 0, W, h);
    let first = menu.row_rect(0, bounds, Scale::ONE, &theme).expect("row 0");
    let inside = |dx| moved(first.left() + dx, first.top() + 1);
    menu.on_pointer(&inside(4), bounds, Scale::ONE, &theme, &mut sink());

    let mut damage = sink();
    menu.on_pointer(&inside(9), bounds, Scale::ONE, &theme, &mut damage);
    assert!(damage.is_empty(), "the same row stays the same row");
}

// --- What a host setter reports -----------------------------------------

#[test]
fn moving_the_highlight_reports_the_two_rows_it_moves_between() {
    let theme = Theme::dark();
    let mut menu = three_item_menu();
    let bounds = Rect::new(0, 0, W, menu.preferred_height(Scale::ONE, &theme));
    menu.adopt_current(Some(0));

    let mut damage = sink();
    menu.set_current(Some(2), bounds, Scale::ONE, &theme, &mut damage);

    assert_eq!(menu.current(), Some(2));
    let first = menu
        .row_rect(0, bounds, Scale::ONE, &theme)
        .expect("row 0 laid out");
    let last = menu
        .row_rect(2, bounds, Scale::ONE, &theme)
        .expect("row 2 laid out");
    assert!(damage.contains(Point::new(first.left(), first.top())));
    assert!(damage.contains(Point::new(last.left(), last.top())));

    let middle = menu
        .row_rect(1, bounds, Scale::ONE, &theme)
        .expect("row 1 laid out");
    assert!(
        !damage.contains(Point::new(middle.left(), middle.top())),
        "the row the highlight passed over is not redrawn: {:?}",
        damage.rects()
    );
}

#[test]
fn re_stating_the_highlight_reports_nothing() {
    let theme = Theme::dark();
    let mut menu = three_item_menu();
    let bounds = Rect::new(0, 0, W, menu.preferred_height(Scale::ONE, &theme));
    menu.adopt_current(Some(1));

    let mut damage = sink();
    menu.set_current(Some(1), bounds, Scale::ONE, &theme, &mut damage);
    assert!(damage.is_empty());
}

#[test]
fn adopting_a_highlight_reports_nothing_and_admits_what_setting_admits() {
    let theme = Theme::dark();
    let mut adopted = three_item_menu();
    let mut reported = three_item_menu();
    let bounds = Rect::new(0, 0, W, adopted.preferred_height(Scale::ONE, &theme));
    let mut damage = sink();

    for index in [Some(1), Some(9), None] {
        adopted.adopt_current(index);
        reported.set_current(index, bounds, Scale::ONE, &theme, &mut damage);
        assert_eq!(
            adopted.current(),
            reported.current(),
            "a rebuild must not admit a highlight the interactive path refuses"
        );
    }
}

// --- the one plate placement rule ---------------------------------------

/// The viewport every placement case is resolved against.
const VIEW: Rect = Rect::new(0, 0, 800, 600);

#[test]
fn plate_rect_opens_edge_adjacent_on_the_side_it_is_asked_for() {
    let anchor = Rect::new(300, 200, 40, 20);
    let trailing = plate_rect(100, 60, PlatePlacement::adjacent(anchor), VIEW);
    assert_eq!(trailing.left(), anchor.right());
    assert_eq!(trailing.top(), anchor.top(), "aligned on the cross axis");

    let leading = plate_rect(
        100,
        60,
        PlatePlacement {
            anchor,
            side: PlateSide::Leading,
            gap: 0,
        },
        VIEW,
    );
    assert_eq!(leading.right(), anchor.left());

    let below = plate_rect(
        100,
        60,
        PlatePlacement {
            anchor,
            side: PlateSide::Below,
            gap: 0,
        },
        VIEW,
    );
    assert_eq!(below.top(), anchor.bottom());
    assert_eq!(below.left(), anchor.left());

    let above = plate_rect(
        100,
        60,
        PlatePlacement {
            anchor,
            side: PlateSide::Above,
            gap: 0,
        },
        VIEW,
    );
    assert_eq!(above.bottom(), anchor.top());
}

#[test]
fn plate_rect_holds_the_plate_off_by_the_gap_it_is_given() {
    let anchor = Rect::new(300, 200, 40, 20);
    let flush = plate_rect(
        100,
        60,
        PlatePlacement {
            anchor,
            side: PlateSide::Above,
            gap: 0,
        },
        VIEW,
    );
    let held = plate_rect(
        100,
        60,
        PlatePlacement {
            anchor,
            side: PlateSide::Above,
            gap: 12,
        },
        VIEW,
    );
    assert_eq!(
        flush.top() - held.top(),
        12,
        "a chain needs no gap; an icon bar's own menu asks for one"
    );
}

#[test]
fn plate_rect_flips_rather_than_sliding_when_the_preferred_side_has_no_room() {
    // Hard against the trailing edge: opening trailing would leave the
    // viewport, so the plate takes the other side and the anchor stays at a
    // corner of it rather than somewhere inside.
    let anchor = Rect::new(790, 100, 0, 0);
    let placed = plate_rect(100, 60, PlatePlacement::adjacent(anchor), VIEW);
    assert_eq!(placed.right(), anchor.left(), "flipped, not slid");
    assert!(placed.right() <= VIEW.right());
}

#[test]
fn plate_rect_keeps_the_preferred_side_when_it_fits() {
    let anchor = Rect::new(10, 100, 0, 0);
    let placed = plate_rect(100, 60, PlatePlacement::adjacent(anchor), VIEW);
    assert_eq!(placed.left(), anchor.left(), "room trailing, so no flip");
}

#[test]
fn plate_rect_slides_the_cross_axis_to_stay_on_screen() {
    let anchor = Rect::new(100, 580, 0, 0);
    let placed = plate_rect(100, 60, PlatePlacement::adjacent(anchor), VIEW);
    assert!(placed.bottom() <= VIEW.bottom(), "slid up rather than off");
    assert!(placed.top() < anchor.top());
}

#[test]
fn plate_rect_takes_the_roomier_side_when_neither_fits() {
    // An anchor spanning nearly the whole viewport leaves neither side room;
    // the roomier one keeps the plate beside its anchor rather than over it.
    let anchor = Rect::new(200, 100, 560, 20);
    let placed = plate_rect(300, 60, PlatePlacement::adjacent(anchor), VIEW);
    assert!(
        placed.right() <= anchor.left() + i32::try_from(placed.width).unwrap_or(0),
        "placed on the leading side, which has the room: {placed:?}"
    );
}

#[test]
fn plate_rect_bounds_a_plate_larger_than_the_viewport() {
    let placed = plate_rect(
        4000,
        4000,
        PlatePlacement::adjacent(Rect::new(10, 10, 0, 0)),
        VIEW,
    );
    assert_eq!((placed.width, placed.height), (VIEW.width, VIEW.height));
    assert_eq!(placed.origin, VIEW.origin);
}

#[test]
fn plate_rect_answers_a_degenerate_viewport_with_a_drawable_rectangle() {
    let placed = plate_rect(
        100,
        60,
        PlatePlacement::adjacent(Rect::new(0, 0, 0, 0)),
        Rect::EMPTY,
    );
    assert!(placed.width >= 1 && placed.height >= 1);
}

#[test]
fn a_zero_extent_anchor_is_the_point_case_of_the_same_rule() {
    let theme = Theme::dark();
    let menu = three_item_menu();
    let at = Point::new(120, 90);
    let through_menu = menu.anchored_rect(at, VIEW, Scale::ONE, &theme);
    let through_rule = plate_rect(
        menu.preferred_width(Scale::ONE, &theme),
        menu.preferred_height(Scale::ONE, &theme),
        PlatePlacement::adjacent(Rect::new(at.x, at.y, 0, 0)),
        VIEW,
    );
    assert_eq!(
        through_menu, through_rule,
        "one rule serves the point anchor and the region alike"
    );
}

// --- the wire model is a bounded subset of the service model -------------

/// An empty wire menu titled `title`.
fn wire_menu(title: &str) -> AppMenu {
    AppMenu::titled(AppMenuLabel::new(title).expect("a title"))
}

/// A bounded wire label.
fn wire_label(text: &str) -> AppMenuLabel {
    AppMenuLabel::new(text).expect("a label")
}

/// A non-zero declared row id.
fn wire_id(raw: u16) -> AppMenuItemId {
    AppMenuItemId::new(raw).expect("a non-zero id")
}

#[test]
fn a_decoded_row_can_never_claim_the_system_lacks_authority() {
    let mut wire = wire_menu("App");
    wire.push(AppMenuRow::Item(AppMenuItem::new(
        wire_id(1),
        wire_label("Do it"),
        AppMenuSymbol::Open,
    )))
    .expect("a row");
    wire.push(AppMenuRow::Item(
        AppMenuItem::new(wire_id(2), wire_label("Denied"), AppMenuSymbol::Open).disabled(),
    ))
    .expect("a row");

    let model = ChainModel::from_app_menu("App", &wire, None);
    for row in model.rows() {
        assert_eq!(
            row.drawn().state().authority,
            AuthorityState::Allowed,
            "no wire field carries an authority state, so none can be claimed"
        );
    }
}

#[test]
fn a_declared_separator_becomes_the_next_rows_group_break_on_every_plate() {
    let mut wire = wire_menu("App");
    wire.push(AppMenuRow::Item(AppMenuItem::new(
        wire_id(1),
        wire_label("One"),
        AppMenuSymbol::Open,
    )))
    .expect("a row");
    wire.push(AppMenuRow::Separator).expect("a rule");
    wire.push(AppMenuRow::Submenu {
        label: wire_label("More"),
        enabled: true,
        symbol: AppMenuSymbol::Open,
        reason: AppMenuReason::EMPTY,
    })
    .expect("a submenu");
    let parent = wire.len() - 1;
    wire.push_under(
        AppMenuRow::Item(AppMenuItem::new(
            wire_id(2),
            wire_label("Inner"),
            AppMenuSymbol::Open,
        )),
        parent,
    )
    .expect("a row");
    wire.push_under(AppMenuRow::Separator, parent)
        .expect("a rule");
    wire.push_under(
        AppMenuRow::Item(AppMenuItem::new(
            wire_id(3),
            wire_label("After"),
            AppMenuSymbol::Open,
        )),
        parent,
    )
    .expect("a row");

    let model = ChainModel::from_app_menu("App", &wire, None);
    let breaks: alloc::vec::Vec<bool> = model
        .rows()
        .iter()
        .map(|row| row.drawn().is_group_break())
        .collect();
    assert_eq!(
        breaks,
        vec![false, true, false, true],
        "a separator draws a divider inside a submenu exactly as on the root"
    );
    assert_eq!(
        model.rows().len(),
        4,
        "and takes no row of its own on either plate"
    );
}

#[test]
fn an_information_row_without_an_attested_identity_is_left_out() {
    let mut wire = wire_menu("App");
    wire.push(AppMenuRow::Item(AppMenuItem::new(
        wire_id(1),
        wire_label("One"),
        AppMenuSymbol::Open,
    )))
    .expect("a row");
    wire.push(AppMenuRow::Info).expect("an info row");

    let bare = ChainModel::from_app_menu("App", &wire, None);
    assert_eq!(bare.rows().len(), 1, "no identity, no panel to open");

    let sheet = crate::AboutSheet::new(
        "App",
        "1.0",
        None,
        FactList::new(vec![Fact::new("Author", "TAIRiX")]),
        tairix_icon::IconKind::AppBundle,
    );
    let attested = ChainModel::from_app_menu("App", &wire, Some(&sheet));
    assert_eq!(attested.rows().len(), 2);
    assert!(
        matches!(attested.rows()[1].child(), ChainChild::Info(_)),
        "the desktop's own panel, from the signed manifest"
    );
}

/// A declared row that other rows name as their parent opens their plate and
/// draws the chevron for it — while keeping the id a choice of it answers.
///
/// A submenu is a relationship between rows, not a row kind, which is what
/// lets one row both act when chosen and open on arrival.
#[test]
fn a_chooseable_row_that_has_children_draws_a_chevron_and_keeps_its_id() {
    let mut wire = wire_menu("App");
    wire.push(AppMenuRow::Item(AppMenuItem::new(
        wire_id(1),
        wire_label("Open With\u{2026}"),
        AppMenuSymbol::OpenWith,
    )))
    .expect("a row");
    wire.push_under(
        AppMenuRow::Item(
            AppMenuItem::new(wire_id(2), wire_label("View"), AppMenuSymbol::Application)
                .with_icon_bundle(
                    tairix_abi::window_ipc::IconPath::new("/System/Applications/view.app")
                        .expect("a valid path"),
                ),
        ),
        0,
    )
    .expect("a candidate under it");

    let model = ChainModel::from_app_menu("App", &wire, None);
    let parent = &model.rows()[0];
    assert_eq!(parent.id(), Some(wire_id(1)), "choosing it still answers");
    assert!(parent.drawn().is_submenu(), "and it draws the chevron");
    assert_eq!(parent.child(), &ChainChild::Submenu);
    assert_eq!(parent.icon_source(), None);

    let candidate = &model.rows()[1];
    assert_eq!(candidate.parent(), Some(0), "filed under the item above");
    assert_eq!(
        candidate.icon_source(),
        Some(&crate::RowIcon::Bundle(alloc::string::String::from(
            "/System/Applications/view.app"
        ))),
        "the row asks for a picture; resolving it is the owner's"
    );
    assert!(
        candidate.drawn().artwork().is_none(),
        "a decoded row carries no pixels of its own"
    );
    assert_eq!(
        candidate.drawn().icon(),
        Some(tairix_icon::IconKind::AppBundle),
        "until its picture resolves, or if it never does, it draws the application glyph"
    );
}

#[test]
fn a_declared_risc_os_application_asks_for_its_folder_s_sprite() {
    let mut wire = wire_menu("Open With");
    let folder = "/Users/ada/Home/Apps/!Edit";
    wire.push(AppMenuRow::Item(
        AppMenuItem::new(wire_id(1), wire_label("Edit"), AppMenuSymbol::Application)
            .with_icon_riscos_application(
                tairix_abi::window_ipc::IconPath::new(folder).expect("a valid path"),
            ),
    ))
    .expect("a row");
    let model = ChainModel::from_app_menu("Open With", &wire, None);
    let row = &model.rows()[0];
    assert_eq!(
        row.icon_source(),
        Some(&crate::RowIcon::RiscOsApplication(
            alloc::string::String::from(folder)
        ))
    );
    assert_eq!(
        row.drawn().icon(),
        Some(tairix_icon::IconKind::AppBundle),
        "the application glyph until its sprite resolves"
    );
}

#[test]
fn a_declared_class_picture_is_resolved_to_its_kind_and_an_unknown_one_to_the_generic() {
    let mut wire = wire_menu("Files");
    for (id, asset) in [(1, "folder"), (2, "disk-usb"), (3, "no-such-asset")] {
        wire.push(AppMenuRow::Item(
            AppMenuItem::new(wire_id(id), wire_label("Place"), AppMenuSymbol::Open)
                .with_icon_asset(
                    tairix_abi::window_ipc::IconAsset::new(asset).expect("a valid asset id"),
                ),
        ))
        .expect("a row");
    }
    let model = ChainModel::from_app_menu("Files", &wire, None);
    let kinds: alloc::vec::Vec<Option<&crate::RowIcon>> =
        model.rows().iter().map(ChainRow::icon_source).collect();
    assert_eq!(
        kinds,
        [
            Some(&crate::RowIcon::Class(tairix_icon::IconKind::Folder)),
            Some(&crate::RowIcon::Class(tairix_icon::IconKind::DiskUsb)),
            Some(&crate::RowIcon::Class(tairix_icon::IconKind::Generic)),
        ]
    );
}

/// A declared quick-entry field becomes the desktop's own child surface,
/// answering an id of its own beside the row's.
#[test]
fn a_declared_entry_field_becomes_the_rows_child() {
    let mut wire = wire_menu("App");
    wire.push(AppMenuRow::Item(
        AppMenuItem::new(wire_id(1), wire_label("Rename"), AppMenuSymbol::Rename).with_entry(
            tairix_abi::window_ipc::AppMenuEntry::new(
                wire_id(90),
                tairix_abi::window_ipc::AppMenuEntryText::new("report.txt").expect("a valid name"),
            )
            .with_selection(0..6)
            .expect("the stem lies on the name's boundaries"),
        ),
    ))
    .expect("a row");

    let model = ChainModel::from_app_menu("App", &wire, None);
    let row = &model.rows()[0];
    assert_eq!(row.id(), Some(wire_id(1)), "clicking it still answers");
    assert!(row.drawn().is_submenu(), "and it draws the chevron");
    match row.child() {
        ChainChild::Entry {
            id,
            initial,
            selected,
        } => {
            assert_eq!(*id, wire_id(90), "the field answers its own id");
            assert_eq!(initial, "report.txt");
            assert_eq!(*selected, 0..6, "opening with its declared selection");
        }
        other => panic!("the child is a field, not {other:?}"),
    }
}

/// A field declared to open on choosing makes a row with no answer of its
/// own, so activating it opens the field rather than ending the chain.
#[test]
fn a_field_opened_by_choosing_leaves_its_row_no_answer() {
    let mut wire = wire_menu("App");
    wire.push(AppMenuRow::Item(
        AppMenuItem::new(wire_id(1), wire_label("Title"), AppMenuSymbol::Rename).with_entry(
            tairix_abi::window_ipc::AppMenuEntry::new(
                wire_id(2),
                tairix_abi::window_ipc::AppMenuEntryText::new("Workbench").expect("a title"),
            )
            .opened_by_choosing(),
        ),
    ))
    .expect("a row");
    let model = ChainModel::from_app_menu("App", &wire, None);
    let row = &model.rows()[0];
    assert_eq!(row.id(), None, "choosing it answers nothing of its own");
    assert!(matches!(
        row.child(),
        ChainChild::Entry { id, .. } if *id == wire_id(2)
    ));
}

/// A row given already-rasterised artwork draws it in the icon column, in
/// place of the glyph an unresolved row falls back to.
#[test]
fn a_rows_artwork_draws_in_its_icon_column() {
    let theme = Theme::dark();
    let art = {
        let mut art = Surface::new(8, 8).expect("a small picture");
        art.fill_rect(0, 0, 8, 8, Color::from(theme.palette().danger));
        art
    };
    let menu = Menu::new(vec![
        MenuItem::new("Plain"),
        MenuItem::new("Pictured").with_artwork(art),
    ]);
    let bounds = Rect::new(0, 0, W, menu.preferred_height(Scale::ONE, &theme));
    let mut surface = Surface::new(W, bounds.height).expect("a surface");
    menu.render(&mut surface, bounds, Scale::ONE, &theme);
    let row = menu
        .row_rect(1, bounds, Scale::ONE, &theme)
        .expect("the row is laid out");
    let top = u32::try_from(row.top()).expect("a positive row top");
    assert!(
        region_has(
            &surface,
            (0, W / 2),
            (top, top + row.height),
            premul(theme.palette().danger)
        ),
        "the artwork's own pixels land in the leading column"
    );
    let plain = menu
        .row_rect(0, bounds, Scale::ONE, &theme)
        .expect("the row is laid out");
    let plain_top = u32::try_from(plain.top()).expect("a positive row top");
    assert!(
        !region_has(
            &surface,
            (0, W / 2),
            (plain_top, plain_top + plain.height),
            premul(theme.palette().danger)
        ),
        "and nowhere near the row that asked for none"
    );
}

#[test]
fn a_row_reports_the_plate_it_is_filed_under_and_the_id_an_answer_names() {
    let mut model = ChainModel::new("Bar");
    let parent = model.push(ChainRow::submenu(
        AppMenuSymbol::Open,
        MenuItem::new("More"),
    ));
    let child = model.push(
        ChainRow::item(wire_id(7), AppMenuSymbol::Open, MenuItem::new("Do it")).under(parent),
    );

    assert_eq!(model.rows()[parent].parent(), None, "the root plate");
    assert_eq!(
        model.rows()[parent].id(),
        None,
        "a submenu names no command"
    );
    assert_eq!(model.rows()[child].parent(), Some(parent));
    assert_eq!(model.rows()[child].id(), Some(wire_id(7)));
}

// --- a row's explanation is a tip, never a caption -----------------------

/// A menu of one disabled row labelled `label`, decoded from the wire with
/// `why` as its declared reason.
fn refused_row(label: &str, why: &str) -> ChainModel {
    let mut wire = wire_menu("App");
    wire.push(AppMenuRow::Item(
        AppMenuItem::new(wire_id(1), wire_label(label), AppMenuSymbol::Open)
            .disabled()
            .with_reason(AppMenuReason::new(why).expect("a bounded reason")),
    ))
    .expect("a row");
    ChainModel::from_app_menu("App", &wire, None)
}

/// The reported defect: a disabled row's reason was drawn beside its label,
/// so one long excuse made the whole plate as wide as itself.
#[test]
fn a_refused_rows_reason_does_not_widen_the_plate() {
    let theme = Theme::dark();
    let long = "r".repeat(APP_MENU_REASON_MAX);
    let explained = refused_row("Open With\u{2026}", &long);
    let silent = refused_row("Open With\u{2026}", "");

    let width = |model: &ChainModel| {
        Menu::new(
            model
                .rows()
                .iter()
                .map(|row| row.drawn().clone())
                .collect::<alloc::vec::Vec<_>>(),
        )
        .preferred_width(Scale::ONE, &theme)
    };
    assert_eq!(
        width(&explained),
        width(&silent),
        "the plate is the width of its labels, whatever a row has to explain"
    );
}

/// And nothing of it reaches the pixels — including on the one row state the
/// old caption was drawn for, the disabled row the highlight rests on.
#[test]
fn a_refused_rows_reason_draws_nothing_even_while_it_is_current() {
    let theme = Theme::dark();
    let long = "r".repeat(APP_MENU_REASON_MAX);
    let plate = |why: &str| {
        let model = refused_row("Paste", why);
        let menu = Menu::new(
            model
                .rows()
                .iter()
                .map(|row| row.drawn().clone())
                .collect::<alloc::vec::Vec<_>>(),
        )
        .with_current(0);
        render(&menu, &theme, menu.preferred_height(Scale::ONE, &theme))
    };
    assert_eq!(
        plate(&long).pixels(),
        plate("").pixels(),
        "a reason is the seat's tip on dwell; the row draws its label alone"
    );
}

/// The text is not lost by any of that: the model still states why, for the
/// seat to show on dwell.
#[test]
fn a_refused_row_still_states_why_it_cannot_be_chosen() {
    let model = refused_row("Paste", "The clipboard is empty");
    let row = &model.rows()[0];
    assert_eq!(row.tip(), Some("The clipboard is empty"));
    assert!(!row.drawn().state().is_actionable());
    assert_eq!(
        row.drawn(),
        &MenuItem::new("Paste")
            .with_state(ControlState::default().with_enabled(false))
            .with_icon(tairix_icon::menu_symbol_icon(AppMenuSymbol::Open)),
        "the drawn row carries the label, the state and its function's glyph, and nothing else"
    );

    assert_eq!(
        refused_row("Paste", "").rows()[0].tip(),
        None,
        "a row that declared no reason has nothing to show"
    );
}

/// A row's label, and its accelerator caption, are elided with the shared
/// mark when too long for the row rather than cut where the row ran out.
#[test]
fn a_row_text_too_long_for_the_row_is_elided_with_the_mark() {
    let theme = Theme::dark();
    let drawn = |item: MenuItem| render(&Menu::new(vec![item]), &theme, BORDER * 2 + ROW_H);
    assert!(marks_elision(|text| drawn(MenuItem::new(text))), "a label");
    assert!(
        marks_elision(|text| drawn(MenuItem::new("").with_shortcut(text))),
        "an accelerator caption"
    );
}

/// A plate is measured with the leading column its rows draw into, so a
/// picture resolved after it opened lands in room that was already there.
#[test]
fn a_plate_is_measured_with_the_icon_column_its_rows_draw() {
    let theme = Theme::dark();
    for percent in [100, 150, 200, 300] {
        let scale = Scale::from_percent(percent).expect("in range");
        let border = crate::paint::plate_border(&theme, scale);
        let pad = scale.scale_length(theme.metrics().control_inset).max(1);
        let bare = Menu::new(vec![MenuItem::new("")]);
        assert_eq!(
            bare.preferred_width(scale, &theme),
            2 * border + 5 * pad + Menu::icon_side(scale, &theme),
            "at {percent}%"
        );
    }
}

/// The mark slot of the first row of a plate without pictures, as `(x, y,
/// side)`.
fn first_mark_slot(theme: &Theme) -> (u32, u32, u32) {
    let (left, _) = picture_column(theme, false);
    let side = Menu::icon_side(Scale::ONE, theme);
    (left, BORDER + (ROW_H - side) / 2, side)
}

#[test]
fn a_checked_row_draws_a_tick_rather_than_a_disc() {
    let theme = Theme::dark();
    let menu = Menu::new(vec![
        MenuItem::new("Show hidden files").with_mark(MenuMark::Check)
    ]);
    let surface = render(&menu, &theme, menu.preferred_height(Scale::ONE, &theme));
    let (x, y, side) = first_mark_slot(&theme);
    let third = side / 3;
    let ink = |columns: core::ops::Range<u32>, rows: core::ops::Range<u32>| {
        rows.clone().any(|py| {
            columns
                .clone()
                .any(|px| surface.get(px, py).is_some_and(|p| p.g > 150))
        })
    };
    assert!(
        ink(x + side - third..x + side, y..y + third + 1),
        "the long arm reaches the slot's upper right"
    );
    assert!(
        !ink(x..x + third, y..y + third),
        "and nothing reaches the upper left, which a disc's edge would"
    );
}

#[test]
fn a_row_that_cannot_act_greys_and_fades_its_artwork() {
    let theme = Theme::dark();
    let palette = theme.palette();
    let art = || {
        let mut art = Surface::new(8, 8).expect("a small picture");
        art.fill_rect(0, 0, 8, 8, Color::from(palette.danger));
        art
    };
    let menu = Menu::new(vec![MenuItem::new("Unavailable")
        .with_artwork(art())
        .with_state(ControlState::disabled())]);
    let surface = render(&menu, &theme, menu.preferred_height(Scale::ONE, &theme));
    let (x, y, side) = first_mark_slot(&theme);
    let at = surface
        .get(x + side / 2, y + side / 2)
        .expect("the picture's middle");
    assert!(
        at.r.abs_diff(at.g) <= 2 && at.g.abs_diff(at.b) <= 2,
        "grey, as its muted label is: {at:?}"
    );
    let ground = premul(palette.surface_raised);
    let grey = premul(palette.danger).desaturate(0);
    let reach = |p: tairix_raster::Pixel| u32::from(p.g.abs_diff(ground.g));
    assert!(
        reach(at) > 0 && reach(at) < reach(grey),
        "and faded toward the plate: {at:?} against grey {grey:?} on {ground:?}"
    );
}

// --- Chosen with the menu kept up ---------------------------------------

/// A press and release of `button` over row `row` of `menu` laid in `bounds`.
fn click_with(
    menu: &mut Menu,
    row: u32,
    button: PointerButton,
    bounds: Rect,
    theme: &Theme,
) -> Option<MenuAction> {
    let damage = &mut sink();
    menu.on_pointer(
        &moved(xi(W / 2), row_centre_y(row)),
        bounds,
        Scale::ONE,
        theme,
        damage,
    );
    menu.on_pointer(
        &InputEvent::PointerPressed { button },
        bounds,
        Scale::ONE,
        theme,
        damage,
    );
    menu.on_pointer(
        &InputEvent::PointerReleased { button },
        bounds,
        Scale::ONE,
        theme,
        damage,
    )
}

#[test]
fn a_secondary_click_is_its_own_activation_and_a_mixed_pair_is_none() {
    let theme = Theme::dark();
    let mut menu = three_item_menu();
    let bounds = Rect::new(0, 0, W, menu.preferred_height(Scale::ONE, &theme));
    assert_eq!(
        click_with(&mut menu, 1, PointerButton::Secondary, bounds, &theme),
        Some(MenuAction::AlternateActivated { index: 1 })
    );
    assert_eq!(
        click_with(&mut menu, 2, PointerButton::Primary, bounds, &theme),
        Some(MenuAction::Activated { index: 2 })
    );
    assert_eq!(
        click_with(&mut menu, 0, PointerButton::Middle, bounds, &theme),
        None,
        "the middle button chooses nothing"
    );
    let damage = &mut sink();
    menu.on_pointer(
        &moved(xi(W / 2), row_centre_y(0)),
        bounds,
        Scale::ONE,
        &theme,
        damage,
    );
    menu.on_pointer(&PRESS, bounds, Scale::ONE, &theme, damage);
    let let_go = InputEvent::PointerReleased {
        button: PointerButton::Secondary,
    };
    assert_eq!(
        menu.on_pointer(&let_go, bounds, Scale::ONE, &theme, damage),
        None,
        "a press of one button is not ended by the other"
    );
    let middle = InputEvent::PointerReleased {
        button: PointerButton::Middle,
    };
    assert_eq!(
        menu.on_pointer(&middle, bounds, Scale::ONE, &theme, damage),
        None
    );
    assert_eq!(
        menu.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, damage),
        Some(MenuAction::Activated { index: 0 }),
        "and is still its own to end"
    );
}

#[test]
fn an_acknowledged_row_reads_in_the_accent_and_says_what_it_redrew() {
    for theme in [Theme::dark(), Theme::light()] {
        let palette = theme.palette();
        let mut menu = three_item_menu();
        let h = menu.preferred_height(Scale::ONE, &theme);
        let bounds = Rect::new(0, 0, W, h);
        let mut damage = sink();
        menu.acknowledge(Some(1), bounds, Scale::ONE, &theme, &mut damage);
        let row = menu
            .row_rect(1, bounds, Scale::ONE, &theme)
            .expect("the row is drawn");
        assert!(damage.intersects(row), "the row it lit is redrawn");
        let surface = render(&menu, &theme, h);
        let top = BORDER + ROW_H;
        let band = ((BORDER + 2, W - BORDER - 2), (top + 2, top + ROW_H - 2));
        assert!(region_has(&surface, band.0, band.1, premul(palette.accent)));
        let mut damage = sink();
        menu.acknowledge(None, bounds, Scale::ONE, &theme, &mut damage);
        assert!(damage.intersects(row), "and redrawn plain again");
        assert_eq!(menu.acknowledged(), None);
    }
}

#[test]
fn a_restated_menu_carries_the_highlight_it_still_has_rows_for() {
    let was = three_item_menu().with_current(2);
    let mut restated = Menu::new(vec![MenuItem::new("Open"), MenuItem::new("Save")]);
    restated.carry_highlight(&was, Some);
    assert_eq!(restated.current(), None, "its third row is gone");
    let mut restated = three_item_menu();
    restated.carry_highlight(&was, Some);
    assert_eq!(restated.current(), Some(2));
    assert_eq!(
        restated, was,
        "the keyboard's highlight carries as the keyboard's"
    );
}

/// A restate may move a row: the highlight, the press it armed and the row
/// drawn as just chosen follow the row the owner says it is, and a chosen row
/// that can no longer be chosen is drawn plain.
#[test]
fn a_restated_menu_carries_its_state_onto_the_row_it_stood_on() {
    let theme = Theme::dark();
    let mut was = three_item_menu();
    let bounds = Rect::new(0, 0, W, was.preferred_height(Scale::ONE, &theme));
    let damage = &mut sink();
    was.on_pointer(
        &moved(xi(W / 2), row_centre_y(1)),
        bounds,
        Scale::ONE,
        &theme,
        damage,
    );
    was.on_pointer(&PRESS, bounds, Scale::ONE, &theme, damage);
    was.acknowledge(Some(2), bounds, Scale::ONE, &theme, damage);

    // A row is inserted above every one of them.
    let mut restated = Menu::new(vec![
        MenuItem::new("New"),
        MenuItem::new("Open"),
        MenuItem::new("Save"),
        MenuItem::new("Close").with_state(ControlState::disabled()),
    ]);
    restated.carry_highlight(&was, |row| Some(row + 1));
    assert_eq!(restated.current(), Some(2), "Save is still the one lit");
    assert_eq!(
        restated.acknowledged(),
        None,
        "Close can no longer be chosen"
    );
    let bounds = Rect::new(0, 0, W, restated.preferred_height(Scale::ONE, &theme));
    restated.on_pointer(
        &moved(xi(W / 2), row_centre_y(2)),
        bounds,
        Scale::ONE,
        &theme,
        damage,
    );
    assert_eq!(
        restated.on_pointer(&RELEASE, bounds, Scale::ONE, &theme, damage),
        Some(MenuAction::Activated { index: 2 }),
        "the press made before the restate ends on its own row"
    );
}

#[test]
fn a_declared_rows_repeatable_flag_reaches_the_chain_and_only_a_row_with_an_id_has_one() {
    let mut wire = wire_menu("App");
    wire.push(AppMenuRow::Item(
        AppMenuItem::new(wire_id(1), wire_label("Pause"), AppMenuSymbol::Pause).repeatable(),
    ))
    .expect("a row");
    wire.push(AppMenuRow::Item(AppMenuItem::new(
        wire_id(2),
        wire_label("Quit"),
        AppMenuSymbol::ShutDown,
    )))
    .expect("a row");
    let model = ChainModel::from_app_menu("App", &wire, None);
    let kept: alloc::vec::Vec<bool> = model.rows().iter().map(ChainRow::is_repeatable).collect();
    assert_eq!(kept, [true, false]);
    let submenu = ChainRow::submenu(AppMenuSymbol::Settings, MenuItem::new("More")).repeatable();
    assert!(
        !submenu.is_repeatable(),
        "a row with no answer of its own keeps nothing up"
    );
}
