//! The menu chain's rules, driven without a screen.
//!
//! The chain owns model, state and geometry and touches no compositor, so
//! every rule of `plans/NEW-MENUS.md` §1 is exercised here directly rather
//! than inferred from pixels.

use crate::tests::MENU_CLIENT;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::window_ipc::MenuOwner;
use tairix_abi::window_ipc::{
    AppMenu, AppMenuItem, AppMenuItemId, AppMenuLabel, AppMenuReason, AppMenuRow, AppMenuSymbol,
    MenuRefusal, APP_MENU_MAX_DEPTH,
};
use tairix_controls::{ChainChild, ChainModel, ChainRow, Fact, FactList, MenuItem, PlatePlacement};
use tairix_geometry::{Point, Rect, Region, Scale};
use tairix_theme::Theme;
use tairix_wm::{InputEvent, Key, NamedKey, PointerButton};

use tairix_controls::damage::Repaint;

use crate::menu::{
    ChainAction, ChainAnswer, ChainGeometry, ChainIconWant, ChainOutcome, ChainOwner, ChainPicture,
    GiftRefused, MenuChain, ModelRefused, SurfaceKind, GIVEN_DEPTH_MOST, MENU_ACKNOWLEDGE_NS,
    SUBMENU_SETTLE_NS,
};

const SCREEN: Rect = Rect::new(0, 0, 1280, 800);

/// An owner whose answers are the window engine's.
pub(crate) const APP: ChainOwner = ChainOwner::App {
    client: MENU_CLIENT,
    owner: MenuOwner::Window(7),
    open_id: 42,
    revision: tairix_abi::window_ipc::MENU_OPEN_REVISION,
};

/// The ground the desktop opens a chain on: a plate is floating chrome, so the
/// rectangles a row is hit-tested against are resolved against the same form
/// its pixels are painted with.
fn theme() -> Theme {
    Theme::dark().floating()
}

fn geom(theme: &Theme) -> ChainGeometry<'_> {
    ChainGeometry {
        screen: SCREEN,
        scale: Scale::ONE,
        theme,
        epoch: (100, 0),
    }
}

/// The same geometry on a screen of `w` × `h`, for the edge cases.
fn geom_on(theme: &Theme, screen: Rect) -> ChainGeometry<'_> {
    ChainGeometry {
        screen,
        scale: Scale::ONE,
        theme,
        epoch: (100, 0),
    }
}

/// A wire menu with `title` as its root plate's.
fn titled(title: &str) -> AppMenu {
    AppMenu::titled(label(title))
}

/// A bounded wire label.
fn label(text: &str) -> AppMenuLabel {
    AppMenuLabel::new(text).expect("a label within the bound")
}

fn id(raw: u16) -> AppMenuItemId {
    AppMenuItemId::new(raw).expect("a non-zero row id")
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

fn key(named: NamedKey) -> InputEvent {
    InputEvent::KeyPressed {
        key: Key::Named(named),
        modifiers: tairix_wm::Modifiers::default(),
    }
}

/// A root plate of three chooseable rows.
fn flat_model() -> ChainModel {
    let mut model = ChainModel::new("Plain");
    model.push(ChainRow::item(
        id(1),
        AppMenuSymbol::Open,
        MenuItem::new("One"),
    ));
    model.push(ChainRow::item(
        id(2),
        AppMenuSymbol::Open,
        MenuItem::new("Two"),
    ));
    model.push(ChainRow::item(
        id(3),
        AppMenuSymbol::Open,
        MenuItem::new("Three"),
    ));
    model
}

/// A root plate whose second row opens a submenu of two rows, the first of
/// which opens a submenu of its own — the chain the bar could never render.
fn nested_model() -> ChainModel {
    let mut model = ChainModel::new("Nested");
    model.push(ChainRow::item(
        id(1),
        AppMenuSymbol::Open,
        MenuItem::new("Top"),
    ));
    let parent = model.push(ChainRow::submenu(
        AppMenuSymbol::Settings,
        MenuItem::new("More"),
    ));
    let inner = model
        .push(ChainRow::submenu(AppMenuSymbol::Settings, MenuItem::new("Deeper")).under(parent));
    model.push(ChainRow::item(id(2), AppMenuSymbol::Open, MenuItem::new("Inner")).under(parent));
    model.push(ChainRow::item(id(3), AppMenuSymbol::Open, MenuItem::new("Deepest")).under(inner));
    model
}

/// Open `model` for `owner` at a point anchor, asserting it was accepted.
fn open(
    chain: &mut MenuChain,
    owner: ChainOwner,
    model: ChainModel,
    at: Point,
    g: &ChainGeometry<'_>,
) {
    chain
        .open(
            owner,
            model,
            PlatePlacement::adjacent(Rect::new(at.x, at.y, 0, 0)),
            g,
        )
        .expect("the model opens");
}

/// The plate at `depth`, or the test fails.
fn plate(chain: &MenuChain, depth: usize) -> Rect {
    chain
        .surfaces()
        .into_iter()
        .find_map(|surface| match surface.kind {
            SurfaceKind::Plate(at) if at == depth => Some(surface.rect),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no plate at depth {depth}"))
}

/// The information panel's rectangle, if one hangs off the chain.
fn info(chain: &MenuChain) -> Option<Rect> {
    chain
        .surfaces()
        .into_iter()
        .find(|surface| surface.kind == SurfaceKind::Info)
        .map(|surface| surface.rect)
}

/// What the chain says the surface `kind` has still to be painted.
fn owed(chain: &MenuChain, kind: SurfaceKind) -> Repaint {
    chain
        .surfaces()
        .into_iter()
        .find(|surface| surface.kind == kind)
        .unwrap_or_else(|| panic!("no {kind:?} surface"))
        .repaint
}

/// Mark every surface the chain lists as painted, as the session does once it
/// has presented them.
fn present_all(chain: &mut MenuChain) {
    for kind in chain
        .surfaces()
        .into_iter()
        .map(|surface| surface.kind)
        .collect::<Vec<_>>()
    {
        chain.presented(kind);
    }
}

/// The region covering `rects`, to compare against what a surface owes.
fn covering(rects: &[Rect]) -> Repaint {
    let mut region = Region::new();
    for rect in rects {
        region.add(*rect);
    }
    Repaint::Parts(region)
}

/// Row `row` of the plate at `depth`, in that plate's own local pixels — the
/// space a surface's repaint is reported in.
fn local_row(chain: &MenuChain, depth: usize, row: usize, g: &ChainGeometry<'_>) -> Rect {
    let plate = plate(chain, depth);
    let rect = chain
        .row_rect(depth, row, g)
        .unwrap_or_else(|| panic!("no row {row} on plate {depth}"));
    Rect::new(
        rect.left() - plate.left(),
        rect.top() - plate.top(),
        rect.width,
        rect.height,
    )
}

/// The plate at `depth` painted whole, as the session presents it.
fn paint(chain: &MenuChain, depth: usize, g: &ChainGeometry<'_>) -> tairix_raster::Surface {
    let rect = plate(chain, depth);
    let mut surface =
        tairix_raster::Surface::new(rect.width, rect.height).expect("a plate surface");
    chain.render_surface(SurfaceKind::Plate(depth), &mut surface, g);
    surface
}

/// How many plates the chain has up.
fn plates(chain: &MenuChain) -> usize {
    chain
        .surfaces()
        .iter()
        .filter(|surface| matches!(surface.kind, SurfaceKind::Plate(_)))
        .count()
}

/// The centre of row `row` of the plate at `depth`, in screen pixels.
///
/// Derived from the plate's own rectangle and the band it reserves, so a test
/// aims at what the chain actually lays out rather than a hand-copied
/// position.
fn row_point(chain: &MenuChain, depth: usize, row: usize, g: &ChainGeometry<'_>) -> Point {
    let rect = chain
        .row_rect(depth, row, g)
        .unwrap_or_else(|| panic!("no row {row} on plate {depth}"));
    Point::new(
        rect.left() + i32::try_from(rect.width / 2).unwrap_or(0),
        rect.top() + i32::try_from(rect.height / 2).unwrap_or(0),
    )
}

/// Settle the pointer on row `row` of the plate at `depth`.
fn settle_on(
    chain: &mut MenuChain,
    depth: usize,
    row: usize,
    g: &ChainGeometry<'_>,
) -> (ChainAction, Point) {
    let at = row_point(chain, depth, row, g);
    let acted = chain.handle(&moved(at.x, at.y), at, g, 0);
    (acted, at)
}

// --- the singleton -------------------------------------------------------

/// The one thing anybody outside this process can learn about a plate: a frame
/// carrying it went out. Once per open, or a consumer counting the record
/// cannot tell one menu from a repainted one.
#[test]
fn a_chain_announces_itself_shown_once_per_open() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();

    let mut seen: Vec<ChainOwner> = Vec::new();
    chain.report_newly_shown(|owner| seen.push(owner.clone()));
    assert!(seen.is_empty(), "a seat with no chain announces nothing");

    open(&mut chain, APP, nested_model(), Point::new(40, 40), &g);
    chain.report_newly_shown(|owner| seen.push(owner.clone()));
    assert_eq!(seen, alloc::vec![APP]);

    chain.report_newly_shown(|owner| seen.push(owner.clone()));
    assert_eq!(
        seen.len(),
        1,
        "a later frame announced the same chain again"
    );

    // A submenu opening is more of the chain, not a new one.
    settle_on(&mut chain, 0, 1, &g);
    assert_eq!(plates(&chain), 2);
    chain.report_newly_shown(|owner| seen.push(owner.clone()));
    assert_eq!(seen.len(), 1, "a deeper plate announced a second chain");

    // The desktop's own menu is announced exactly as an application's is; a
    // fresh chain is a fresh open.
    open(
        &mut chain,
        ChainOwner::Backdrop { on_icon: false },
        flat_model(),
        Point::new(200, 60),
        &g,
    );
    chain.report_newly_shown(|owner| seen.push(owner.clone()));
    assert_eq!(
        seen,
        alloc::vec![APP, ChainOwner::Backdrop { on_icon: false }]
    );

    assert!(chain.dismiss());
    chain.report_newly_shown(|owner| seen.push(owner.clone()));
    assert_eq!(seen.len(), 2, "a chain that has closed announced itself");
}

#[test]
fn a_second_open_closes_the_first_and_answers_it_dismissed() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, flat_model(), Point::new(40, 40), &g);
    assert!(chain.take_answers().is_empty(), "an open answers nothing");

    let second = ChainOwner::App {
        client: MENU_CLIENT,
        owner: MenuOwner::Window(9),
        open_id: 43,
        revision: tairix_abi::window_ipc::MENU_OPEN_REVISION,
    };
    open(
        &mut chain,
        second.clone(),
        flat_model(),
        Point::new(200, 60),
        &g,
    );

    assert_eq!(
        chain.take_answers(),
        alloc::vec![(APP, ChainAnswer::Ended(ChainOutcome::Dismissed))],
        "the displaced chain is answered, and only it"
    );
    assert_eq!(chain.owner(), Some(&second));
    assert_eq!(plates(&chain), 1, "one chain, one root plate");
}

#[test]
fn a_model_with_no_root_rows_opens_nothing_and_leaves_the_chain_alone() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, flat_model(), Point::new(40, 40), &g);

    let refused = chain.open(
        ChainOwner::Backdrop { on_icon: false },
        ChainModel::new("Empty"),
        PlatePlacement::adjacent(Rect::new(0, 0, 0, 0)),
        &g,
    );
    assert_eq!(refused, Err(ModelRefused::NoRows));
    assert_eq!(
        chain.owner(),
        Some(&APP),
        "the chain that was up is untouched"
    );
    assert!(chain.take_answers().is_empty(), "nothing was answered");
}

// --- placement -----------------------------------------------------------

#[test]
fn a_root_plate_stays_on_screen_at_every_corner() {
    let theme = theme();
    let g = geom(&theme);
    for corner in [
        Point::new(0, 0),
        Point::new(SCREEN.right() - 1, 0),
        Point::new(0, SCREEN.bottom() - 1),
        Point::new(SCREEN.right() - 1, SCREEN.bottom() - 1),
    ] {
        let mut chain = MenuChain::new();
        open(&mut chain, APP, flat_model(), corner, &g);
        let root = plate(&chain, 0);
        assert!(
            root.left() >= SCREEN.left()
                && root.top() >= SCREEN.top()
                && root.right() <= SCREEN.right()
                && root.bottom() <= SCREEN.bottom(),
            "a plate anchored at {corner:?} left the screen: {root:?}"
        );
    }
}

#[test]
fn a_child_hangs_edge_adjacent_to_its_parent_and_flips_at_the_far_edge() {
    let theme = theme();
    let g = geom(&theme);

    let mut chain = MenuChain::new();
    open(&mut chain, APP, nested_model(), Point::new(40, 40), &g);
    let (_, _) = settle_on(&mut chain, 0, 1, &g);
    let root = plate(&chain, 0);
    let child = plate(&chain, 1);
    assert_eq!(
        child.left(),
        root.right(),
        "a child with room opens edge-adjacent, leaving no gap to cross"
    );

    // Anchored hard against the right edge there is no room on the trailing
    // side, so the child takes the parent's other one.
    let mut chain = MenuChain::new();
    open(
        &mut chain,
        APP,
        nested_model(),
        Point::new(SCREEN.right() - 1, 40),
        &g,
    );
    let (_, _) = settle_on(&mut chain, 0, 1, &g);
    let root = plate(&chain, 0);
    let child = plate(&chain, 1);
    assert_eq!(
        child.right(),
        root.left(),
        "with no room trailing, the child flips to the parent's other side"
    );
}

#[test]
fn a_submenus_first_row_lies_level_with_the_row_that_opened_it() {
    let themes = [
        theme(),
        tairix_controls::testkit::high_contrast().floating(),
    ];
    for theme in &themes {
        for percent in [100, 125, 200] {
            let scale = Scale::from_percent(percent).expect("a supported scale");
            let g = ChainGeometry {
                screen: SCREEN,
                scale,
                theme,
                epoch: (100, 0),
            };
            let mut chain = MenuChain::new();
            open(&mut chain, APP, nested_model(), Point::new(40, 40), &g);
            let row = chain.row_rect(0, 1, &g).expect("the submenu row");
            settle_on(&mut chain, 0, 1, &g);
            let first = chain.row_rect(1, 0, &g).expect("the submenu's first row");
            assert_eq!(
                first.top(),
                row.top(),
                "at {percent}%, {:?}: the first row, not the band, lies beside its parent row",
                theme.contrast()
            );
            assert!(
                plate(&chain, 1).top() < row.top(),
                "the band stands above the row that opened it"
            );
        }
    }
}

#[test]
fn a_child_near_the_bottom_slides_up_to_stay_on_screen() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(
        &mut chain,
        APP,
        nested_model(),
        Point::new(40, SCREEN.bottom() - 1),
        &g,
    );
    settle_on(&mut chain, 0, 1, &g);
    assert!(
        plate(&chain, 1).bottom() <= SCREEN.bottom(),
        "a child near the bottom slides up rather than running off"
    );
}

#[test]
fn a_chain_opens_plates_deeper_than_one_level() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, nested_model(), Point::new(40, 40), &g);
    settle_on(&mut chain, 0, 1, &g);
    assert_eq!(plates(&chain), 2);
    settle_on(&mut chain, 1, 0, &g);
    assert_eq!(plates(&chain), 3, "a submenu inside a submenu opens");
    assert_eq!(
        plate(&chain, 2).left(),
        plate(&chain, 1).right(),
        "the grandchild is placed against its own parent"
    );
}

// --- arrival, with no timer ---------------------------------------------

#[test]
fn a_submenu_opens_on_arrival_with_no_click_and_no_timer() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, nested_model(), Point::new(40, 40), &g);
    assert_eq!(plates(&chain), 1);
    let (acted, _) = settle_on(&mut chain, 0, 1, &g);
    assert_eq!(acted, ChainAction::Redraw);
    assert_eq!(plates(&chain), 2, "one motion opened it");
}

#[test]
fn travelling_from_a_parent_row_into_its_own_child_keeps_the_child_open() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, nested_model(), Point::new(40, 40), &g);
    settle_on(&mut chain, 0, 1, &g);
    let child = plate(&chain, 1);

    // Leaving the parent row's rectangle for the child's own plate must not
    // close what the pointer is travelling to.
    let into = Point::new(child.left() + 4, child.top() + 4);
    chain.handle(&moved(into.x, into.y), into, &g, 0);
    assert_eq!(plates(&chain), 2, "the child the pointer entered stayed up");
}

#[test]
fn settling_on_a_sibling_row_closes_the_child_and_opens_that_rows_own() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, nested_model(), Point::new(40, 40), &g);
    settle_on(&mut chain, 0, 1, &g);
    assert_eq!(plates(&chain), 2);

    settle_on(&mut chain, 0, 0, &g);
    assert_eq!(
        plates(&chain),
        1,
        "settling on a different row of the same plate closed the child"
    );
}

#[test]
fn a_disabled_submenu_row_opens_nothing() {
    let theme = theme();
    let g = geom(&theme);
    let mut model = ChainModel::new("Guarded");
    model.push(ChainRow::item(
        id(1),
        AppMenuSymbol::Open,
        MenuItem::new("One"),
    ));
    let shut = model.push(ChainRow::submenu(
        AppMenuSymbol::Settings,
        MenuItem::new("Shut").with_state(tairix_controls::ControlState::disabled()),
    ));
    model.push(ChainRow::item(id(2), AppMenuSymbol::Open, MenuItem::new("Hidden")).under(shut));

    let mut chain = MenuChain::new();
    open(&mut chain, APP, model, Point::new(40, 40), &g);
    let (acted, _) = settle_on(&mut chain, 0, 1, &g);
    assert_eq!(plates(&chain), 1, "a disabled row opens nothing");
    // It still repaints: the highlight moved onto it, and a disabled row
    // states its reason while it is current.
    assert_eq!(acted, ChainAction::Redraw);
}

/// A submenu row with siblings beneath it, the second behind a group break,
/// so a path aimed at the child crosses both the break and a row.
fn aim_model() -> ChainModel {
    let mut model = ChainModel::new("Aim");
    model.push(ChainRow::item(
        id(1),
        AppMenuSymbol::Open,
        MenuItem::new("First"),
    ));
    let more = model.push(ChainRow::submenu(
        AppMenuSymbol::Settings,
        MenuItem::new("More"),
    ));
    model.push(ChainRow::item(
        id(2),
        AppMenuSymbol::Open,
        MenuItem::new("Below").with_group_break(true),
    ));
    model.push(ChainRow::item(
        id(3),
        AppMenuSymbol::Open,
        MenuItem::new("Last"),
    ));
    for (raw, label) in [(4, "One"), (5, "Two"), (6, "Three")] {
        model.push(ChainRow::item(id(raw), AppMenuSymbol::Open, MenuItem::new(label)).under(more));
    }
    model
}

/// The aim model open with its submenu up, and the point it was opened from.
fn aimed_chain(g: &ChainGeometry<'_>) -> (MenuChain, Point) {
    let mut chain = MenuChain::new();
    open(&mut chain, APP, aim_model(), Point::new(40, 40), g);
    let (_, at) = settle_on(&mut chain, 0, 1, g);
    assert_eq!(plates(&chain), 2, "the submenu is up");
    (chain, at)
}

/// Three quarters of the way from `at` to the child's near edge, at `y`: a
/// step plainly aimed at the child.
fn towards_child(chain: &MenuChain, at: Point, y: i32) -> Point {
    let child = plate(chain, 1);
    Point::new(at.x + 3 * (child.left() - at.x) / 4, y)
}

/// The parent's last column is its rim: on the plate, on no row. Crossing it
/// is crossing into the child, not settling anywhere else.
#[test]
fn the_parents_rim_on_the_way_to_its_child_keeps_the_child_open() {
    let theme = theme();
    let g = geom(&theme);
    let (mut chain, at) = aimed_chain(&g);
    let resting = paint(&chain, 0, &g);
    let rim = Point::new(plate(&chain, 0).right() - 1, at.y);
    chain.handle(&moved(rim.x, rim.y), rim, &g, 1);
    assert_eq!(plates(&chain), 2, "the rim is not a different row");
    assert_eq!(
        paint(&chain, 0, &g).pixels(),
        resting.pixels(),
        "the open row keeps its highlight"
    );
    let into = Point::new(plate(&chain, 1).left(), at.y);
    chain.handle(&moved(into.x, into.y), into, &g, 2);
    assert_eq!(plates(&chain), 2);
}

/// A group break lies between rows, so a pointer in it has settled on none.
#[test]
fn a_group_break_on_the_way_to_the_child_keeps_the_child_open() {
    let theme = theme();
    let g = geom(&theme);
    let (mut chain, at) = aimed_chain(&g);
    let more = chain.row_rect(0, 1, &g).expect("the submenu row");
    let gap = towards_child(&chain, at, more.bottom() + 2);
    chain.handle(&moved(gap.x, gap.y), gap, &g, 1);
    assert_eq!(plates(&chain), 2, "the break is not a row");
}

/// Aiming at the child's lower rows crosses the row beneath the parent row:
/// the crossing waits, the open row keeps its highlight, and reaching the
/// child ends the wait.
#[test]
fn a_path_aimed_at_the_child_may_cross_the_row_beneath() {
    let theme = theme();
    let g = geom(&theme);
    let (mut chain, at) = aimed_chain(&g);
    let resting = paint(&chain, 0, &g);
    let below = row_point(&chain, 0, 2, &g);
    let step = towards_child(&chain, at, below.y);
    chain.handle(&moved(step.x, step.y), step, &g, 10);
    assert_eq!(plates(&chain), 2, "the crossing waits while it heads in");
    assert_eq!(paint(&chain, 0, &g).pixels(), resting.pixels());
    assert_eq!(chain.park_deadline_ns(10, u64::MAX), SUBMENU_SETTLE_NS);

    let into = Point::new(plate(&chain, 1).left() + 4, below.y);
    chain.handle(&moved(into.x, into.y), into, &g, 20);
    assert_eq!(plates(&chain), 2);
    assert_eq!(
        chain.park_deadline_ns(20, u64::MAX),
        u64::MAX,
        "reaching the child ends the wait"
    );
}

/// A step onto a sibling that turns away from the child is a choice at once.
#[test]
fn a_step_onto_a_sibling_away_from_the_child_chooses_it_at_once() {
    let theme = theme();
    let g = geom(&theme);
    let (mut chain, at) = aimed_chain(&g);
    let below = row_point(&chain, 0, 2, &g);
    let away = Point::new(at.x - 8, below.y);
    chain.handle(&moved(away.x, away.y), away, &g, 10);
    assert_eq!(plates(&chain), 1, "turning away chose the row");
    assert_eq!(chain.park_deadline_ns(10, u64::MAX), u64::MAX);
}

/// A pointer that stops on the row it crossed has chosen it, once the wait
/// runs out: the child closes and the highlight moves to that row.
#[test]
fn resting_on_a_crossed_row_chooses_it_when_the_wait_runs_out() {
    let theme = theme();
    let g = geom(&theme);
    let (mut chain, at) = aimed_chain(&g);
    let below = row_point(&chain, 0, 2, &g);
    let step = towards_child(&chain, at, below.y);
    chain.handle(&moved(step.x, step.y), step, &g, 10);

    assert!(
        !chain.tick(10 + SUBMENU_SETTLE_NS - 1, &g),
        "not before its time"
    );
    assert_eq!(plates(&chain), 2);
    assert!(chain.tick(10 + SUBMENU_SETTLE_NS, &g));
    assert_eq!(plates(&chain), 1, "the rest chose the crossed row");
    assert_eq!(chain.park_deadline_ns(0, u64::MAX), u64::MAX);

    let mut direct = MenuChain::new();
    open(&mut direct, APP, aim_model(), Point::new(40, 40), &g);
    settle_on(&mut direct, 0, 2, &g);
    assert_eq!(
        paint(&chain, 0, &g).pixels(),
        paint(&direct, 0, &g).pixels(),
        "the highlight is on the row the pointer rests on"
    );
}

/// With nothing waiting the chain asks for no wake at all.
#[test]
fn a_chain_with_nothing_waiting_asks_for_no_deadline() {
    let theme = theme();
    let g = geom(&theme);
    let (mut chain, _) = aimed_chain(&g);
    assert_eq!(chain.park_deadline_ns(0, 1234), 1234);
    assert!(!chain.tick(u64::MAX, &g));
}

/// Walk the pointer a pixel at a time from `from` towards `to`, a vertical
/// step first wherever the line allows one — a slow hand's path, whose step
/// off the open row is a pure vertical one — and hand each sample to the
/// chain, failing at the first that closed the child.
fn staircase(chain: &mut MenuChain, from: Point, to: Point, g: &ChainGeometry<'_>) {
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    let (step_x, step_y) = (dx.signum(), dy.signum());
    let mut at = from;
    let mut now = 1;
    while at != to {
        let (done_x, done_y) = ((at.x - from.x).abs(), (at.y - from.y).abs());
        if at.y != to.y && done_y * dx.abs() <= done_x * dy.abs() {
            at.y += step_y;
        } else {
            at.x += step_x;
        }
        chain.handle(&moved(at.x, at.y), at, g, now);
        now += 1;
        assert_eq!(plates(chain), 2, "the child closed at {at:?}");
    }
}

/// A slow hand moves a pixel at a time, so the step that leaves the open row
/// is a pure vertical one. Judged from where the path left the open row it
/// still heads into the child, so the crossing waits all the way in.
#[test]
fn a_one_pixel_staircase_towards_the_child_keeps_it_open() {
    let theme = theme();
    let g = geom(&theme);
    let (mut chain, at) = aimed_chain(&g);
    let below = row_point(&chain, 0, 2, &g);
    let into = Point::new(plate(&chain, 1).left() + 2, below.y);
    staircase(&mut chain, at, into, &g);
    assert_eq!(
        chain.park_deadline_ns(0, u64::MAX),
        u64::MAX,
        "reaching the child ended the wait"
    );
}

/// A child with no room beside its parent opens on the other side, and a path
/// aimed at it there is judged against the edge it actually faces.
#[test]
fn a_path_aimed_at_a_child_opening_leftwards_may_cross_the_row_beneath() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(
        &mut chain,
        APP,
        aim_model(),
        Point::new(SCREEN.right() - 10, 40),
        &g,
    );
    let (_, at) = settle_on(&mut chain, 0, 1, &g);
    assert_eq!(plates(&chain), 2);
    let (parent, child) = (plate(&chain, 0), plate(&chain, 1));
    assert!(child.right() <= parent.left(), "the child opened leftwards");
    let below = row_point(&chain, 0, 2, &g);
    let step = Point::new(at.x - 3 * (at.x - child.right()) / 4, below.y);
    chain.handle(&moved(step.x, step.y), step, &g, 10);
    assert_eq!(plates(&chain), 2, "the crossing waits while it heads in");
    assert_eq!(chain.park_deadline_ns(10, u64::MAX), SUBMENU_SETTLE_NS);
    let into = Point::new(child.right() - 2, below.y);
    staircase(&mut chain, step, into, &g);
}

/// The aim model with a crossing of the row beneath waiting, at `now` 10.
fn waiting_chain(g: &ChainGeometry<'_>) -> MenuChain {
    let (mut chain, at) = aimed_chain(g);
    let below = row_point(&chain, 0, 2, g);
    let step = towards_child(&chain, at, below.y);
    chain.handle(&moved(step.x, step.y), step, g, 10);
    assert_eq!(chain.park_deadline_ns(10, u64::MAX), SUBMENU_SETTLE_NS);
    chain
}

/// The band is no row: a pointer that turned onto it has rested on no
/// crossed row, so the wait ends without choosing anything.
#[test]
fn a_move_onto_the_band_ends_a_wait_without_choosing() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = waiting_chain(&g);
    let parent = plate(&chain, 0);
    let band = Point::new(parent.left() + 20, parent.top() + 2);
    chain.handle(&moved(band.x, band.y), band, &g, 20);
    assert_eq!(chain.park_deadline_ns(20, u64::MAX), u64::MAX);
    assert!(!chain.tick(20 + SUBMENU_SETTLE_NS, &g));
    assert_eq!(plates(&chain), 2, "nothing was chosen");
}

/// A key, a press, and the pointer leaving the chain each end a wait: none of
/// them is the pointer resting on the crossed row.
#[test]
fn a_key_a_press_or_leaving_the_chain_ends_a_wait() {
    let theme = theme();
    let g = geom(&theme);
    let outside = Point::new(SCREEN.right() - 1, SCREEN.bottom() - 1);
    for (what, event) in [
        ("a key", key(NamedKey::Down)),
        ("a press", PRESS),
        ("leaving", moved(outside.x, outside.y)),
    ] {
        let mut chain = waiting_chain(&g);
        let at = if what == "leaving" {
            outside
        } else {
            row_point(&chain, 0, 2, &g)
        };
        chain.handle(&event, at, &g, 20);
        assert_eq!(chain.park_deadline_ns(20, u64::MAX), u64::MAX, "{what}");
    }
}

/// A child the keyboard opened has an apex all the same — where the pointer
/// stood when the key opened it — so the pointer's first move, aimed at the
/// child across a sibling, waits like any other.
#[test]
fn a_child_opened_from_the_keyboard_is_aimed_at_from_where_the_pointer_was() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, aim_model(), Point::new(40, 40), &g);
    let first = row_point(&chain, 0, 0, &g);
    for named in [NamedKey::Home, NamedKey::Down, NamedKey::Right] {
        chain.handle(&key(named), first, &g, 0);
    }
    assert_eq!(plates(&chain), 2, "the keyboard opened the submenu");
    let step = Point::new(first.x + 6, first.y + 4);
    chain.handle(&moved(step.x, step.y), step, &g, 10);
    assert_eq!(plates(&chain), 2, "the first move heads into the child");
    assert_eq!(chain.park_deadline_ns(10, u64::MAX), SUBMENU_SETTLE_NS);
}

/// A row that can open nothing borrows the open row's highlight while the
/// pointer rests on it, so its Authority Mark can be read; the open row takes
/// it back once the pointer moves on to the child.
#[test]
fn a_disabled_sibling_borrows_the_highlight_and_gives_it_back() {
    let theme = theme();
    let g = geom(&theme);
    let mut model = ChainModel::new("Lend");
    let more = model.push(ChainRow::submenu(
        AppMenuSymbol::Settings,
        MenuItem::new("More"),
    ));
    model.push(ChainRow::item(
        id(1),
        AppMenuSymbol::Open,
        MenuItem::new("Shut").with_state(refused_state()),
    ));
    model.push(ChainRow::item(id(2), AppMenuSymbol::Open, MenuItem::new("One")).under(more));
    let mut chain = MenuChain::new();
    open(&mut chain, APP, model, Point::new(40, 40), &g);
    settle_on(&mut chain, 0, 0, &g);
    assert_eq!(plates(&chain), 2);
    let resting = paint(&chain, 0, &g);

    let shut = row_point(&chain, 0, 1, &g);
    let away = Point::new(plate(&chain, 0).left() + 6, shut.y);
    let acted = chain.handle(&moved(away.x, away.y), away, &g, 10);
    assert_eq!(plates(&chain), 2, "a disabled row closes nothing");
    assert_eq!(acted, ChainAction::Redraw, "the highlight moved onto it");
    assert_ne!(paint(&chain, 0, &g).pixels(), resting.pixels());

    let child = plate(&chain, 1);
    let into = Point::new(child.left() + 4, child.bottom() - 4);
    let acted = chain.handle(&moved(into.x, into.y), into, &g, 20);
    assert_eq!(acted, ChainAction::Redraw, "the open row took it back");
    assert_eq!(paint(&chain, 0, &g).pixels(), resting.pixels());
}

/// A row with no child that takes down the quick-entry field has changed the
/// chain, and says so.
#[test]
fn settling_on_a_plain_row_closes_the_entry_field_and_asks_for_a_redraw() {
    let theme = theme();
    let g = geom(&theme);
    let mut model = ChainModel::new("Entry");
    model.push(ChainRow::item(
        id(1),
        AppMenuSymbol::Open,
        MenuItem::new("Plain"),
    ));
    model.push(ChainRow::entry(
        (id(2), id(3)),
        ("name", 0..4),
        Some(AppMenuSymbol::Rename),
        MenuItem::new("Name"),
    ));
    let mut chain = MenuChain::new();
    open(&mut chain, APP, model, Point::new(40, 40), &g);
    settle_on(&mut chain, 0, 1, &g);
    let has_entry = |chain: &MenuChain| {
        chain
            .surfaces()
            .iter()
            .any(|surface| surface.kind == SurfaceKind::Entry)
    };
    assert!(has_entry(&chain), "the field opened");
    let plain = row_point(&chain, 0, 0, &g);
    let away = Point::new(plate(&chain, 0).left() + 6, plain.y);
    let acted = chain.handle(&moved(away.x, away.y), away, &g, 10);
    assert!(!has_entry(&chain), "the plain row took the field down");
    assert_eq!(acted, ChainAction::Redraw);
}

// --- the drag ------------------------------------------------------------

#[test]
fn dragging_a_band_moves_that_plate_and_its_descendants_but_not_its_ancestors() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, nested_model(), Point::new(200, 200), &g);
    settle_on(&mut chain, 0, 1, &g);
    settle_on(&mut chain, 1, 0, &g);
    assert_eq!(plates(&chain), 3);

    let root_before = plate(&chain, 0);
    let child_before = plate(&chain, 1);
    let grandchild_before = plate(&chain, 2);

    // Press the child's band, then cross the drag threshold.
    let band = Point::new(child_before.left() + 20, child_before.top() + 2);
    chain.handle(&moved(band.x, band.y), band, &g, 0);
    chain.handle(&PRESS, band, &g, 0);
    let to = Point::new(band.x + 60, band.y + 40);
    chain.handle(&moved(to.x, to.y), to, &g, 0);
    let further = Point::new(to.x + 10, to.y + 5);
    chain.handle(&moved(further.x, further.y), further, &g, 0);

    assert_eq!(plate(&chain, 0), root_before, "the ancestor stayed put");
    let child_after = plate(&chain, 1);
    assert_ne!(child_after, child_before, "the dragged plate moved");
    assert_ne!(
        plate(&chain, 2),
        grandchild_before,
        "the descendant travelled with it"
    );
    assert_eq!(
        plate(&chain, 2).left(),
        child_after.right(),
        "and stayed edge-adjacent to it"
    );
}

#[test]
fn a_dragged_plate_keeps_its_position_when_the_chain_re_places() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, nested_model(), Point::new(200, 200), &g);

    let root = plate(&chain, 0);
    let band = Point::new(root.left() + 20, root.top() + 2);
    chain.handle(&moved(band.x, band.y), band, &g, 0);
    chain.handle(&PRESS, band, &g, 0);
    let to = Point::new(band.x + 80, band.y + 30);
    chain.handle(&moved(to.x, to.y), to, &g, 0);
    chain.handle(&RELEASE, to, &g, 0);
    let dragged = plate(&chain, 0);
    assert_ne!(dragged, root);

    // Opening a child re-derives every unpinned plate; the pinned root is not
    // one of them.
    settle_on(&mut chain, 0, 1, &g);
    assert_eq!(
        plate(&chain, 0),
        dragged,
        "a plate the user placed keeps its position"
    );
}

/// Text a chain was measured with provisionally lands after it opened: every
/// surface is measured and drawn again, and a plate the user put somewhere
/// stays there.
#[test]
fn refitting_measures_every_surface_again_and_keeps_a_dragged_plate_put() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    assert!(!chain.refit(&g), "no chain, nothing to present");
    open(&mut chain, APP, nested_model(), Point::new(200, 200), &g);
    let root = plate(&chain, 0);
    let band = Point::new(root.left() + 20, root.top() + 2);
    chain.handle(&moved(band.x, band.y), band, &g, 0);
    chain.handle(&PRESS, band, &g, 0);
    let to = Point::new(band.x + 80, band.y + 30);
    chain.handle(&moved(to.x, to.y), to, &g, 0);
    chain.handle(&RELEASE, to, &g, 0);
    settle_on(&mut chain, 0, 1, &g);
    present_all(&mut chain);
    let (dragged, child) = (plate(&chain, 0), plate(&chain, 1));

    tairix_font::note_text_landed();
    assert!(chain.refit(&g));
    assert_eq!(plate(&chain, 0).origin, dragged.origin, "the user's place");
    assert_eq!(plate(&chain, 1), child, "the same text measures the same");
    assert_eq!(owed(&chain, SurfaceKind::Plate(0)), Repaint::Whole);
    assert_eq!(owed(&chain, SurfaceKind::Plate(1)), Repaint::Whole);
}

// --- the information sheet -----------------------------------------------

/// The sheet an attested application named `App` states.
fn about_app() -> tairix_controls::AboutSheet {
    tairix_controls::AboutSheet::new(
        "App",
        "1.0",
        Some(String::from("Does one thing well.")),
        FactList::new(alloc::vec![Fact::new("Author", "TAIRiX")]),
        tairix_icon::IconKind::AppBundle,
    )
}

/// A model whose second row opens the desktop's own information sheet.
fn info_model() -> ChainModel {
    let mut model = ChainModel::new("Attested");
    model.push(ChainRow::item(
        id(1),
        AppMenuSymbol::Open,
        MenuItem::new("One"),
    ));
    model.push(ChainRow::info(MenuItem::new("Info"), about_app()));
    model
}

#[test]
fn the_information_panel_hangs_where_a_submenu_would_and_dies_with_the_chain() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, info_model(), Point::new(40, 40), &g);
    let row = chain.row_rect(0, 1, &g).expect("the information row");
    let (acted, _) = settle_on(&mut chain, 0, 1, &g);
    assert_eq!(acted, ChainAction::Redraw);
    let placed = info(&chain).expect("the panel hangs");
    assert_eq!(placed.left(), plate(&chain, 0).right(), "edge-adjacent");

    let mut nested = MenuChain::new();
    open(&mut nested, APP, nested_model(), Point::new(40, 40), &g);
    let submenu_row = nested.row_rect(0, 1, &g).expect("the submenu row");
    settle_on(&mut nested, 0, 1, &g);
    let lift = submenu_row.top() - plate(&nested, 1).top();
    assert_eq!(
        row.top() - placed.top(),
        lift,
        "lifted above its row exactly as a submenu is"
    );

    // Settling on another row of the same plate takes it down with the rest
    // of what hung there.
    settle_on(&mut chain, 0, 0, &g);
    assert!(info(&chain).is_none(), "the panel went with its row");
}

#[test]
fn choosing_the_information_row_answers_nothing_and_keeps_its_panel() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, info_model(), Point::new(40, 40), &g);
    let (_, at) = settle_on(&mut chain, 0, 1, &g);

    chain.handle(&PRESS, at, &g, 0);
    let acted = chain.handle(&RELEASE, at, &g, 0);
    assert_ne!(
        acted,
        ChainAction::Closed,
        "the row states an identity; it names no command to answer with"
    );
    assert!(chain.take_answers().is_empty());
    assert!(info(&chain).is_some(), "and its panel stays up");
}

#[test]
fn clicking_a_submenu_row_keeps_its_plate_rather_than_acting() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, nested_model(), Point::new(40, 40), &g);
    let (_, at) = settle_on(&mut chain, 0, 1, &g);
    chain.handle(&PRESS, at, &g, 0);
    let acted = chain.handle(&RELEASE, at, &g, 0);
    assert_ne!(
        acted,
        ChainAction::Closed,
        "a submenu row opens rather than answering"
    );
    assert!(chain.take_answers().is_empty());
    assert_eq!(plates(&chain), 2);
}

/// Clicking a row whose whole purpose is its field keeps the field open and
/// answers nothing; what the field commits is the answer.
#[test]
fn clicking_a_row_opened_for_its_field_keeps_the_field() {
    let theme = theme();
    let g = geom(&theme);
    let mut model = ChainModel::new("Title");
    model.push(
        ChainRow::entry(
            (id(1), id(2)),
            ("Workbench", 9..9),
            Some(AppMenuSymbol::Rename),
            MenuItem::new("Title"),
        )
        .opened_for_its_field(),
    );
    let mut chain = MenuChain::new();
    open(&mut chain, APP, model, Point::new(40, 40), &g);
    let (_, at) = settle_on(&mut chain, 0, 0, &g);
    chain.handle(&PRESS, at, &g, 0);
    let acted = chain.handle(&RELEASE, at, &g, 0);
    assert_ne!(acted, ChainAction::Closed, "the row answers nothing itself");
    assert!(chain.take_answers().is_empty());
    assert!(
        chain
            .surfaces()
            .iter()
            .any(|surface| surface.kind == SurfaceKind::Entry),
        "the field opened"
    );
}

// --- the grab ------------------------------------------------------------

#[test]
fn a_press_outside_the_chain_dismisses_it_and_is_consumed() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, flat_model(), Point::new(40, 40), &g);
    let away = Point::new(SCREEN.right() - 5, SCREEN.bottom() - 5);
    assert_eq!(
        chain.handle(&PRESS, away, &g, 0),
        ChainAction::Closed,
        "the press ended the chain"
    );
    assert_eq!(
        chain.take_answers(),
        alloc::vec![(APP, ChainAnswer::Ended(ChainOutcome::Dismissed))]
    );
    assert!(!chain.is_open());
    // Consumed, not delivered: the caller is told the chain closed and never
    // given the press to route at what was behind it.
    assert!(chain.surfaces().is_empty());
}

#[test]
fn a_press_on_the_information_panel_is_claimed_and_acts_on_nothing() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, info_model(), Point::new(40, 40), &g);
    settle_on(&mut chain, 0, 1, &g);
    let placed = info(&chain).expect("the panel hangs");

    let inside = Point::new(placed.left() + 8, placed.top() + 8);
    let acted = chain.handle(&PRESS, inside, &g, 0);
    assert_eq!(
        acted,
        ChainAction::Consumed,
        "a panel of facts offers no action, so the press is claimed"
    );
    assert!(chain.is_open());
}

// --- keyboard ------------------------------------------------------------

#[test]
fn traversal_moves_within_a_plate_and_in_and_out_of_a_child() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, nested_model(), Point::new(40, 40), &g);
    let at = Point::ORIGIN;

    chain.handle(&key(NamedKey::Down), at, &g, 0);
    chain.handle(&key(NamedKey::Down), at, &g, 0);
    assert_eq!(
        chain.handle(&key(NamedKey::Right), at, &g, 0),
        ChainAction::Redraw
    );
    assert_eq!(
        plates(&chain),
        2,
        "Right entered the highlighted row's child"
    );

    assert_eq!(
        chain.handle(&key(NamedKey::Left), at, &g, 0),
        ChainAction::Redraw
    );
    assert_eq!(plates(&chain), 1, "Left backed out of it");

    chain.handle(&key(NamedKey::Home), at, &g, 0);
    assert_eq!(
        chain.handle(&key(NamedKey::Enter), at, &g, 0),
        ChainAction::Closed
    );
    assert_eq!(
        chain.take_answers(),
        alloc::vec![(APP, ChainAnswer::Ended(ChainOutcome::Chosen(id(1))))],
        "Home landed on the first row and Enter chose it"
    );
}

#[test]
fn escape_closes_the_deepest_child_first_and_then_dismisses() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, nested_model(), Point::new(40, 40), &g);
    settle_on(&mut chain, 0, 1, &g);
    settle_on(&mut chain, 1, 0, &g);
    assert_eq!(plates(&chain), 3);
    let at = Point::ORIGIN;

    chain.handle(&key(NamedKey::Escape), at, &g, 0);
    assert_eq!(plates(&chain), 2);
    chain.handle(&key(NamedKey::Escape), at, &g, 0);
    assert_eq!(plates(&chain), 1);
    assert_eq!(
        chain.handle(&key(NamedKey::Escape), at, &g, 0),
        ChainAction::Closed
    );
    assert_eq!(
        chain.take_answers(),
        alloc::vec![(APP, ChainAnswer::Ended(ChainOutcome::Dismissed))],
        "repeated Escape always gets the user out"
    );
}

#[test]
fn escape_closes_the_information_panel_before_the_menu_that_opened_it() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, info_model(), Point::new(40, 40), &g);
    settle_on(&mut chain, 0, 1, &g);

    let acted = chain.handle(&key(NamedKey::Escape), Point::ORIGIN, &g, 0);
    assert_eq!(acted, ChainAction::Redraw);
    assert!(info(&chain).is_none(), "the panel closed first");
    assert!(chain.is_open(), "and the chain it hung on survived");
}

// --- lifetime ------------------------------------------------------------

#[test]
fn the_owners_death_answers_the_chain_dismissed() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, flat_model(), Point::new(40, 40), &g);

    assert!(
        !chain.dismiss_owner(1234),
        "another window's death is not this chain's"
    );
    assert!(chain.take_answers().is_empty());

    assert!(chain.dismiss_owner(7));
    assert_eq!(
        chain.take_answers(),
        alloc::vec![(APP, ChainAnswer::Ended(ChainOutcome::Dismissed))]
    );
    assert!(!chain.is_open());
}

/// A save panel's menu goes with the pick when the window the pick is for
/// does, rather than outliving it holding the seat; one the session opened
/// for its own pick is no window's to take down.
#[test]
fn a_pickers_menu_goes_with_the_window_its_pick_is_for() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    let picker = ChainOwner::Picker {
        pick: crate::picker::PickId::numbered(1),
        for_window: Some(7),
    };
    open(&mut chain, picker, flat_model(), Point::new(40, 40), &g);
    assert!(!chain.dismiss_owner(8));
    assert!(chain.dismiss_owner(7));
    assert!(!chain.is_open());

    let own = ChainOwner::Picker {
        pick: crate::picker::PickId::numbered(2),
        for_window: None,
    };
    open(&mut chain, own, flat_model(), Point::new(40, 40), &g);
    assert!(!chain.dismiss_owner(7));
    assert!(chain.is_open());
}

#[test]
fn a_mode_change_under_the_gesture_dismisses_rather_than_re_placing() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();

    for changed in [
        geom_on(&theme, Rect::new(0, 0, 1024, 768)),
        ChainGeometry {
            epoch: (200, 0),
            ..geom(&theme)
        },
        ChainGeometry {
            epoch: (100, 1),
            ..geom(&theme)
        },
    ] {
        open(&mut chain, APP, flat_model(), Point::new(40, 40), &g);
        assert!(
            !chain.settle_mode(&g),
            "the mode it was placed at is not a change"
        );
        assert!(chain.settle_mode(&changed), "the ground moved under it");
        assert_eq!(
            chain.take_answers(),
            alloc::vec![(APP, ChainAnswer::Ended(ChainOutcome::Dismissed))]
        );
        assert!(!chain.is_open());
    }
}

#[test]
fn a_closed_chain_lists_no_surfaces_at_any_depth() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, nested_model(), Point::new(40, 40), &g);
    settle_on(&mut chain, 0, 1, &g);
    settle_on(&mut chain, 1, 0, &g);
    assert_eq!(chain.surfaces().len(), 3);

    let away = Point::new(SCREEN.right() - 5, SCREEN.bottom() - 5);
    assert_eq!(chain.handle(&PRESS, away, &g, 0), ChainAction::Closed);
    assert!(
        chain.surfaces().is_empty(),
        "the reconcile that takes plates down reads this list, so every depth \
         must leave it at once"
    );
}

// --- the wire model is a bounded subset ----------------------------------

#[test]
fn a_decoded_row_can_never_claim_the_system_lacks_authority() {
    let mut wire = titled("App");
    wire.push(AppMenuRow::Item(AppMenuItem::new(
        id(1),
        label("Do it"),
        AppMenuSymbol::Open,
    )))
    .expect("a row");
    wire.push(AppMenuRow::Item(
        AppMenuItem::new(id(2), label("Denied"), AppMenuSymbol::Open).disabled(),
    ))
    .expect("a row");

    let model = ChainModel::from_app_menu("App", &wire, None);
    for row in model.rows() {
        assert_eq!(
            row.drawn().state().authority,
            tairix_controls::AuthorityState::Allowed,
            "no wire field carries an authority state, so none can be claimed"
        );
    }
}

#[test]
fn a_declared_separator_becomes_the_next_rows_group_break_on_every_plate() {
    let mut wire = titled("App");
    wire.push(AppMenuRow::Item(AppMenuItem::new(
        id(1),
        label("One"),
        AppMenuSymbol::Open,
    )))
    .expect("a row");
    wire.push(AppMenuRow::Separator).expect("a rule");
    wire.push(AppMenuRow::Submenu {
        label: label("More"),
        enabled: true,
        symbol: AppMenuSymbol::Settings,
        reason: AppMenuReason::EMPTY,
    })
    .expect("a submenu");
    let parent = wire.len() - 1;
    wire.push_under(
        AppMenuRow::Item(AppMenuItem::new(id(2), label("Inner"), AppMenuSymbol::Open)),
        parent,
    )
    .expect("a row");
    wire.push_under(AppMenuRow::Separator, parent)
        .expect("a rule");
    wire.push_under(
        AppMenuRow::Item(AppMenuItem::new(id(3), label("After"), AppMenuSymbol::Open)),
        parent,
    )
    .expect("a row");

    let model = ChainModel::from_app_menu("App", &wire, None);
    let breaks: Vec<bool> = model
        .rows()
        .iter()
        .map(|row| row.drawn().is_group_break())
        .collect();
    assert_eq!(
        breaks,
        alloc::vec![false, true, false, true],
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
    let mut wire = titled("App");
    wire.push(AppMenuRow::Item(AppMenuItem::new(
        id(1),
        label("One"),
        AppMenuSymbol::Open,
    )))
    .expect("a row");
    wire.push(AppMenuRow::Info).expect("an info row");

    let bare = ChainModel::from_app_menu("App", &wire, None);
    assert_eq!(bare.rows().len(), 1, "no identity, no panel to open");

    let attested = ChainModel::from_app_menu("App", &wire, Some(&about_app()));
    assert_eq!(attested.rows().len(), 2);
    assert!(
        matches!(attested.rows()[1].child(), ChainChild::Info(_),),
        "the session's own panel, from the signed manifest"
    );
}

#[test]
fn a_submenu_on_the_deepest_plate_is_refused_by_the_wire_model() {
    // The chain renders what the model can express; the model's own depth
    // bound is what stops a chevron opening nothing.
    let mut wire = titled("Deep");
    wire.push(AppMenuRow::Submenu {
        label: label("L1"),
        enabled: true,
        symbol: AppMenuSymbol::Settings,
        reason: AppMenuReason::EMPTY,
    })
    .expect("a submenu");
    let mut parent = wire.len() - 1;
    for level in 2..APP_MENU_MAX_DEPTH {
        wire.push_under(
            AppMenuRow::Submenu {
                label: label(&alloc::format!("L{level}")),
                enabled: true,
                symbol: AppMenuSymbol::Settings,
                reason: AppMenuReason::EMPTY,
            },
            parent,
        )
        .expect("a deeper submenu");
        parent = wire.len() - 1;
    }
    assert!(
        wire.push_under(
            AppMenuRow::Submenu {
                label: label("too deep"),
                enabled: true,
                symbol: AppMenuSymbol::Settings,
                reason: AppMenuReason::EMPTY,
            },
            parent,
        )
        .is_err(),
        "a submenu past the bound is refused rather than drawn opening nothing"
    );
    let _ = String::new();
}

// --- a refused menu is an answer, not a death ----------------------------

#[test]
fn a_refusal_answers_the_asking_window_and_leaves_the_chain_alone() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, flat_model(), Point::new(40, 40), &g);

    let asking = ChainOwner::App {
        client: MENU_CLIENT,
        owner: MenuOwner::Window(11),
        open_id: 44,
        revision: tairix_abi::window_ipc::MENU_OPEN_REVISION,
    };
    chain.refuse(asking.clone(), MenuRefusal::SeatBusy);
    assert_eq!(
        chain.take_answers(),
        alloc::vec![(
            asking,
            ChainAnswer::Ended(ChainOutcome::Refused(MenuRefusal::SeatBusy))
        )]
    );
    assert_eq!(
        chain.owner(),
        Some(&APP),
        "a refusal is a fact about the seat, not a reason to end a menu the \
         user is already using"
    );
}

#[test]
fn a_chain_the_desktop_cannot_draw_is_refused_no_resources() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    assert!(!chain.exhausted(), "no chain, nothing to refuse");

    open(&mut chain, APP, flat_model(), Point::new(40, 40), &g);
    assert!(chain.exhausted());
    assert_eq!(
        chain.take_answers(),
        alloc::vec![(
            APP,
            ChainAnswer::Ended(ChainOutcome::Refused(MenuRefusal::NoResources))
        )]
    );
    assert!(!chain.is_open());
    assert!(chain.surfaces().is_empty());
}

// --- what a repaint costs ------------------------------------------------

#[test]
fn a_pointer_travelling_within_one_row_costs_no_repaint() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, flat_model(), Point::new(40, 40), &g);

    let row = chain.row_rect(0, 1, &g).expect("the second row");
    let first = Point::new(row.left() + 4, row.top() + 2);
    assert_eq!(
        chain.handle(&moved(first.x, first.y), first, &g, 0),
        ChainAction::Redraw,
        "arriving on the row moved the highlight onto it"
    );
    for step in 1..4 {
        let along = Point::new(first.x + step * 3, first.y + 1);
        assert_eq!(
            chain.handle(&moved(along.x, along.y), along, &g, 0),
            ChainAction::Consumed,
            "a sample inside the row it is already on changes no pixel"
        );
    }
}

#[test]
fn a_highlight_moving_on_one_plate_disturbs_no_other() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, nested_model(), Point::new(40, 40), &g);
    settle_on(&mut chain, 0, 1, &g);
    let root = plate(&chain, 0);
    let child = plate(&chain, 1);

    // Move the highlight within the child plate: the chain repaints, and both
    // plates stay exactly where they were.
    let (acted, _) = settle_on(&mut chain, 1, 1, &g);
    assert_eq!(acted, ChainAction::Redraw);
    assert_eq!(plate(&chain, 0), root);
    assert_eq!(plate(&chain, 1), child);
    assert_eq!(plates(&chain), 2, "and no plate opened or closed");
}

/// A surface the session has never drawn owes every pixel of it; one it has
/// just drawn owes none. That pair is what lets a plate be retained chrome
/// rather than a fresh render per pointer sample.
#[test]
fn a_new_surface_owes_every_pixel_and_a_presented_one_owes_none() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, nested_model(), Point::new(40, 40), &g);
    assert_eq!(owed(&chain, SurfaceKind::Plate(0)), Repaint::Whole);

    present_all(&mut chain);
    assert_eq!(owed(&chain, SurfaceKind::Plate(0)), covering(&[]));

    // A child opening is a surface of its own, and it too owes all of itself.
    settle_on(&mut chain, 0, 1, &g);
    assert_eq!(owed(&chain, SurfaceKind::Plate(1)), Repaint::Whole);
}

/// The whole point of M4: a highlight crossing a plate owes the row the mark
/// left and the row it arrived on, in that plate's own pixels — not the plate,
/// which on frosted chrome would mean re-blending all of it.
#[test]
fn moving_the_highlight_owes_the_two_rows_it_moved_between() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, flat_model(), Point::new(40, 40), &g);
    present_all(&mut chain);

    settle_on(&mut chain, 0, 0, &g);
    assert_eq!(
        owed(&chain, SurfaceKind::Plate(0)),
        covering(&[local_row(&chain, 0, 0, &g)]),
        "arriving from nowhere lights one row"
    );

    present_all(&mut chain);
    settle_on(&mut chain, 0, 2, &g);
    let moved_between = [local_row(&chain, 0, 0, &g), local_row(&chain, 0, 2, &g)];
    assert_eq!(
        owed(&chain, SurfaceKind::Plate(0)),
        covering(&moved_between),
        "the row the mark left and the row it arrived on"
    );
    let owes = owed(&chain, SurfaceKind::Plate(0));
    let Repaint::Parts(parts) = owes else {
        panic!("a plate on screen owes rectangles, not all of itself");
    };
    assert!(
        parts.bounds().height < plate(&chain, 0).height,
        "and not the plate: {:?} of {:?}",
        parts.bounds(),
        plate(&chain, 0)
    );
}

/// Keyboard traversal is the same two rows: the service owns the mark, so how
/// it was moved cannot change what a move costs.
#[test]
fn traversing_by_keyboard_owes_the_two_rows_too() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, flat_model(), Point::new(40, 40), &g);
    chain.handle(&key(NamedKey::Down), Point::ORIGIN, &g, 0);
    present_all(&mut chain);

    assert_eq!(
        chain.handle(&key(NamedKey::Down), Point::ORIGIN, &g, 0),
        ChainAction::Redraw
    );
    assert_eq!(
        owed(&chain, SurfaceKind::Plate(0)),
        covering(&[local_row(&chain, 0, 0, &g), local_row(&chain, 0, 1, &g)])
    );
}

/// A pointer moving on a child plate leaves its parent — and the information
/// panel, when one is up — owing nothing. Without that, one highlight would
/// re-render every surface of the chain.
#[test]
fn a_highlight_moving_on_one_plate_owes_no_other_surface_a_pixel() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, nested_model(), Point::new(40, 40), &g);
    settle_on(&mut chain, 0, 1, &g);
    settle_on(&mut chain, 1, 0, &g);
    present_all(&mut chain);

    settle_on(&mut chain, 1, 1, &g);
    assert_eq!(
        owed(&chain, SurfaceKind::Plate(1)),
        covering(&[local_row(&chain, 1, 0, &g), local_row(&chain, 1, 1, &g)])
    );
    assert_eq!(
        owed(&chain, SurfaceKind::Plate(0)),
        covering(&[]),
        "the parent plate's pixels did not change"
    );
}

/// A plate rebuilt at a depth another plate held owes all of it: its rows are
/// a different menu, and the session re-uses that depth's window, so anything
/// less would leave the previous submenu's rows on screen.
#[test]
fn a_plate_rebuilt_at_a_depth_owes_every_pixel_of_it() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, nested_model(), Point::new(40, 40), &g);
    settle_on(&mut chain, 0, 1, &g);
    settle_on(&mut chain, 1, 0, &g);
    present_all(&mut chain);
    assert_eq!(plates(&chain), 3);

    // "Inner" has no child, so the grandchild plate closes; going back to
    // "Deeper" builds a fresh one at that same depth.
    settle_on(&mut chain, 1, 1, &g);
    assert_eq!(plates(&chain), 2);
    settle_on(&mut chain, 1, 0, &g);
    assert_eq!(owed(&chain, SurfaceKind::Plate(2)), Repaint::Whole);
}

/// Dragging moves a plate; it does not repaint one. The plate's pixels are the
/// same pixels somewhere else, so a drag costs the compositor a move and the
/// chain nothing.
#[test]
fn dragging_a_plate_owes_no_repaint() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, flat_model(), Point::new(200, 200), &g);
    present_all(&mut chain);

    let root = plate(&chain, 0);
    let band = Point::new(root.left() + 20, root.top() + 2);
    chain.handle(&moved(band.x, band.y), band, &g, 0);
    chain.handle(&PRESS, band, &g, 0);
    let to = Point::new(band.x + 60, band.y + 40);
    chain.handle(&moved(to.x, to.y), to, &g, 0);

    assert_ne!(plate(&chain, 0), root, "the plate moved");
    assert_eq!(
        owed(&chain, SurfaceKind::Plate(0)),
        covering(&[]),
        "and not one pixel of it was redrawn"
    );
}

/// The information panel states facts that never change, so it owes its pixels
/// once and nothing after that.
#[test]
fn the_information_panel_owes_its_pixels_once() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, info_model(), Point::new(40, 40), &g);
    settle_on(&mut chain, 0, 1, &g);
    assert_eq!(owed(&chain, SurfaceKind::Info), Repaint::Whole);

    present_all(&mut chain);
    let inside = {
        let panel = info(&chain).expect("the panel hangs");
        Point::new(panel.left() + 8, panel.top() + 8)
    };
    chain.handle(&moved(inside.x, inside.y), inside, &g, 0);
    assert_eq!(
        owed(&chain, SurfaceKind::Info),
        covering(&[]),
        "a pointer over facts changes nothing"
    );
}

/// The bundle the sheet's picture is resolved from, in the tests below.
const SHEET_BUNDLE: &str = "/System/Applications/Editor.app";

/// The sheet names its picture rather than carrying one, so the session
/// resolves it as the chain presents. The regression: a sheet opened before
/// its decode landed kept the built-in glyph for good.
#[test]
fn the_information_sheets_picture_is_wanted_until_it_arrives() {
    let theme = theme();
    let g = geom(&theme);
    let source = tairix_controls::RowIcon::Bundle(String::from(SHEET_BUNDLE));
    let mut model = info_model();
    model.set_info_source(&source);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, model, Point::new(40, 40), &g);
    assert!(
        chain.icon_wants(&g).is_empty(),
        "a sheet nobody opened decodes nothing"
    );

    settle_on(&mut chain, 0, 1, &g);
    present_all(&mut chain);
    let side = g.scale.scale_length(tairix_controls::ABOUT_ICON_SIDE);
    let wanted = ChainIconWant {
        target: ChainPicture::Info,
        side,
        source,
    };
    assert_eq!(chain.icon_wants(&g), core::slice::from_ref(&wanted));
    chain.set_info_artwork(None);
    assert_eq!(
        owed(&chain, SurfaceKind::Info),
        covering(&[]),
        "a picture still in flight owes nothing"
    );
    assert_eq!(chain.icon_wants(&g), [wanted], "and is asked for again");

    let art = tairix_raster::Surface::new(side, side).expect("a picture");
    chain.set_info_artwork(Some(&art));
    assert_eq!(owed(&chain, SurfaceKind::Info), Repaint::Whole);
    assert!(chain.icon_wants(&g).is_empty());

    settle_on(&mut chain, 0, 0, &g);
    settle_on(&mut chain, 0, 1, &g);
    assert!(
        chain.icon_wants(&g).is_empty(),
        "the sheet opened again draws the picture the model kept"
    );
}

/// A row whose picture is still in flight is asked about before every
/// present, so an answer of nothing must cost nothing.
#[test]
fn a_row_still_waiting_for_its_picture_owes_no_repaint() {
    let theme = theme();
    let g = geom(&theme);
    let mut model = ChainModel::new("Open With");
    model.push(
        ChainRow::item(id(1), AppMenuSymbol::Open, MenuItem::new("Editor"))
            .from_bundle(SHEET_BUNDLE),
    );
    let mut chain = MenuChain::new();
    open(&mut chain, APP, model, Point::new(40, 40), &g);
    present_all(&mut chain);
    let [want] = chain
        .icon_wants(&g)
        .try_into()
        .expect("the row asks for one picture");
    assert_eq!(want.target, ChainPicture::Row(0));

    chain.set_row_artwork(0, None);
    assert_eq!(owed(&chain, SurfaceKind::Plate(0)), covering(&[]));

    let art = tairix_raster::Surface::new(want.side, want.side).expect("a picture");
    chain.set_row_artwork(0, Some(&art));
    assert_eq!(owed(&chain, SurfaceKind::Plate(0)), Repaint::Whole);
    assert!(chain.icon_wants(&g).is_empty());
}

/// A partial repaint lands exactly the pixels a whole one would. The session
/// paints a plate's damaged rectangles into the buffer it already holds, so
/// anything else would leave the highlight smeared across the rows it crossed.
#[test]
fn repainting_a_plates_damaged_rows_lands_what_a_whole_paint_would() {
    let theme = theme();
    let g = geom(&theme);
    let paint_whole = |chain: &MenuChain| paint(chain, 0, &g);

    // Two chains driven identically: one repainted whole at every step, the
    // other keeping its buffer and painting only what it said had changed.
    let mut whole = MenuChain::new();
    open(&mut whole, APP, flat_model(), Point::new(40, 40), &g);
    let mut partial = MenuChain::new();
    open(&mut partial, APP, flat_model(), Point::new(40, 40), &g);
    let mut retained = paint_whole(&partial);
    present_all(&mut partial);

    for row in [0, 2, 1] {
        settle_on(&mut whole, 0, row, &g);
        settle_on(&mut partial, 0, row, &g);
        let Repaint::Parts(parts) = owed(&partial, SurfaceKind::Plate(0)) else {
            panic!("a plate on screen owes rectangles, not all of itself");
        };
        assert!(!parts.is_empty(), "settling on row {row} moved the mark");
        // Through the shared clip-and-clear walk the session paints with, so
        // this is the production path rather than a second copy of it.
        tairix_controls::damage::paint_parts(&mut retained, parts.rects(), |surface| {
            partial.render_surface(SurfaceKind::Plate(0), surface, &g);
        });
        present_all(&mut partial);
        assert_eq!(
            retained,
            paint_whole(&whole),
            "the plate after settling on row {row}"
        );
    }
}

// --- what a plate is painted with -----------------------------------------

/// A plate lays the raised ground, at the opacity floating chrome is drawn at,
/// and repaints with the theme.
///
/// The pixels are what no state test can state. A plate is the desktop's
/// floating chrome like the bar and its popups, so its ground takes the
/// palette's `chrome_alpha` through the one shared rule rather than a weight of
/// its own — and what it opened over reads through it
/// (`tests::every_menu_chain_surface_frosts_what_is_behind_it` holds the other
/// half of that pair: the compositor window asks for the theme's chrome blur,
/// without which the rows would sit on detail).
#[test]
fn a_plate_lays_the_raised_ground_and_follows_the_theme() {
    let dark = Theme::dark().floating();
    let light = Theme::light().floating();
    let mut chain = MenuChain::new();

    let painted = |chain: &MenuChain, theme: &Theme| -> tairix_raster::Surface {
        let g = geom(theme);
        let plate = chain.surfaces().first().expect("the root plate").rect;
        let mut surface =
            tairix_raster::Surface::new(plate.width, plate.height).expect("a plate surface");
        chain.render_surface(SurfaceKind::Plate(0), &mut surface, &g);
        surface
    };

    open(
        &mut chain,
        APP,
        flat_model(),
        Point::new(40, 40),
        &geom(&dark),
    );
    let on_dark = painted(&chain, &dark);
    let fill = tairix_controls::ground_fill(
        &dark,
        dark.palette().surface_raised,
        tairix_controls::ChromeLayer::Ground,
    );
    let ground = tairix_raster::Color::from(fill).premultiply();
    assert!(
        on_dark.pixels().contains(&ground),
        "a plate lays the raised ground"
    );
    assert_eq!(
        ground.a,
        dark.palette().chrome_alpha,
        "and lets what it opened over read through it"
    );
    assert!(ground.a < 255, "a plate that covers frosts nothing");

    let on_light = painted(&chain, &light);
    assert_eq!(
        (on_dark.width(), on_dark.height()),
        (on_light.width(), on_light.height()),
        "the same model, so the same plate"
    );
    assert_ne!(
        on_dark.pixels(),
        on_light.pixels(),
        "a theme switch repaints the plate"
    );
}

#[test]
fn a_plate_is_wide_enough_for_its_own_title_not_only_its_rows() {
    // A plate is chrome the desktop sizes to its content, so a title wider
    // than every row widens the plate rather than being elided to fit rows
    // that happen to be short.
    const TITLE: &str = "A rather longer plate title than any of its rows";
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    let mut model = ChainModel::new(TITLE);
    for (index, label) in ["Cut", "Copy"].iter().enumerate() {
        let id = AppMenuItemId::for_index(index).expect("row id");
        model.push(ChainRow::item(
            id,
            AppMenuSymbol::Open,
            MenuItem::new(*label),
        ));
    }
    chain
        .open(
            APP,
            model,
            PlatePlacement::adjacent(Rect::new(0, 0, 1, 1)),
            &g,
        )
        .expect("open");
    let plate = chain
        .surfaces()
        .into_iter()
        .find(|s| s.kind == SurfaceKind::Plate(0))
        .expect("root plate")
        .rect;

    let mut band = tairix_controls::TitleBar::plate();
    band.set_title(TITLE);
    assert!(
        plate.width >= band.preferred_band_width(g.scale, g.theme),
        "the plate seats the width its band asked for"
    );
    let band_rect = Rect::new(
        0,
        0,
        plate.width,
        tairix_controls::TitleBar::band_height(g.scale, g.theme),
    );
    let title_box = band.layout(band_rect, g.scale, g.theme).title;
    let font = tairix_font::BitmapFont::for_role(
        g.theme.fonts(),
        tairix_theme::TextRole::SectionHeader,
        g.scale,
    );
    let (_, marked) = font.elide_to_width(TITLE, title_box.width);
    assert!(!marked, "and draws the title without eliding it");
}

// --- a row's explanation is a tip --------------------------------------

/// A root plate whose second row is refused and explains why, and whose
/// third is refused and says nothing.
fn explained_model() -> ChainModel {
    let refused = || MenuItem::new("Open With\u{2026}").with_state(refused_state());
    let mut model = ChainModel::new("Files");
    model.push(ChainRow::item(
        id(1),
        AppMenuSymbol::Open,
        MenuItem::new("Open"),
    ));
    model.push(
        ChainRow::item(id(2), AppMenuSymbol::Open, refused())
            .explained("only a file opens with an application"),
    );
    model.push(ChainRow::item(
        id(3),
        AppMenuSymbol::Open,
        MenuItem::new("Paste").with_state(refused_state()),
    ));
    model
}

/// The state a row the desktop will not let be chosen is drawn in.
fn refused_state() -> tairix_controls::ControlState {
    tairix_controls::ControlState::default().with_enabled(false)
}

#[test]
fn the_hovered_row_reports_its_own_screen_rect_and_its_explanation() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, explained_model(), Point::new(40, 40), &g);

    assert_eq!(
        chain.hovered_tip(&g),
        None,
        "a chain nothing is hovering on explains nothing"
    );

    settle_on(&mut chain, 0, 1, &g);
    let (rect, why) = chain.hovered_tip(&g).expect("the refused row explains");
    assert_eq!(why, "only a file opens with an application");
    assert_eq!(
        rect,
        chain.row_rect(0, 1, &g).expect("the row is laid out"),
        "the region is the row's own screen rectangle, because the chain \
         placed the plate itself"
    );

    // A row with nothing to explain answers nothing, refused or not.
    settle_on(&mut chain, 0, 2, &g);
    assert_eq!(chain.hovered_tip(&g), None);
    settle_on(&mut chain, 0, 0, &g);
    assert_eq!(chain.hovered_tip(&g), None);
}

#[test]
fn a_closed_chain_explains_nothing() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, explained_model(), Point::new(40, 40), &g);
    settle_on(&mut chain, 0, 1, &g);
    assert!(chain.hovered_tip(&g).is_some());

    chain.handle(&key(NamedKey::Escape), row_point(&chain, 0, 1, &g), &g, 0);
    assert_eq!(
        chain.hovered_tip(&g),
        None,
        "a dismissed chain has no row under the pointer to explain"
    );
}

/// The pointer works on the deepest plate; an ancestor keeps its highlight to
/// show the path it came down, not to say where the pointer is. So it is the
/// child's row that answers a tip, and the child's rectangle.
#[test]
fn the_deepest_plate_is_the_one_that_explains_the_pointer() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();

    let mut model = ChainModel::new("Nested");
    let parent = model.push(ChainRow::submenu(
        AppMenuSymbol::Settings,
        MenuItem::new("Open With\u{2026}"),
    ));
    model.push(
        ChainRow::item(
            id(2),
            AppMenuSymbol::Open,
            MenuItem::new("View").with_state(refused_state()),
        )
        .under(parent)
        .explained("that application cannot open this file"),
    );
    open(&mut chain, APP, model, Point::new(40, 40), &g);

    // Resting on the parent opens its child, which becomes the deepest plate
    // with nothing hovered on it yet. The parent is offered, so there is
    // nothing to explain either way.
    settle_on(&mut chain, 0, parent, &g);
    assert_eq!(plates(&chain), 2, "the child plate is up");
    assert_eq!(chain.hovered_tip(&g), None);

    settle_on(&mut chain, 1, 0, &g);
    let (rect, why) = chain.hovered_tip(&g).expect("the child's refused row");
    assert_eq!(why, "that application cannot open this file");
    assert_eq!(
        rect,
        chain.row_rect(1, 0, &g).expect("the child row is laid out"),
        "and its own rectangle on its own plate"
    );
}

const SECONDARY_PRESS: InputEvent = InputEvent::PointerPressed {
    button: PointerButton::Secondary,
};
const SECONDARY_RELEASE: InputEvent = InputEvent::PointerReleased {
    button: PointerButton::Secondary,
};

/// A root plate holding a repeatable switch (`Pause`, or `Resume` once
/// `paused`), a plain command, and a submenu of two repeatable alternatives,
/// `fast` the one in force.
fn kept_model(paused: bool, fast: bool) -> ChainModel {
    let mut model = ChainModel::new("Machine");
    let (switch, said) = if paused { (4, "Resume") } else { (1, "Pause") };
    model.push(ChainRow::item(id(switch), AppMenuSymbol::Pause, MenuItem::new(said)).repeatable());
    model.push(ChainRow::item(
        id(2),
        AppMenuSymbol::ShutDown,
        MenuItem::new("Shut Down"),
    ));
    let speed = model.push(ChainRow::submenu(
        AppMenuSymbol::Clock,
        MenuItem::new("Speed"),
    ));
    for (raw, said, on) in [(10, "Slow", !fast), (11, "Fast", fast)] {
        let mark = if on {
            tairix_controls::MenuMark::Radio
        } else {
            tairix_controls::MenuMark::None
        };
        let item = MenuItem::new(said).with_mark(mark);
        model.push(
            ChainRow::item(id(raw), AppMenuSymbol::Clock, item)
                .under(speed)
                .repeatable(),
        );
    }
    model
}

/// Click row `row` of the plate at `depth` with `(press, release)` at `now_ns`.
fn click_row(
    chain: &mut MenuChain,
    (depth, row): (usize, usize),
    (press, release): (InputEvent, InputEvent),
    g: &ChainGeometry<'_>,
    now_ns: u64,
) -> ChainAction {
    let at = chain
        .row_rect(depth, row, g)
        .expect("the row is drawn")
        .center();
    chain.handle(&moved(at.x, at.y), at, g, now_ns);
    chain.handle(&press, at, g, now_ns);
    chain.handle(&release, at, g, now_ns)
}

#[test]
fn a_right_click_on_a_repeatable_row_chooses_it_and_keeps_the_chain_up_a_moment_lit() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(
        &mut chain,
        APP,
        kept_model(false, false),
        Point::new(40, 40),
        &g,
    );
    let now = 5_000_000;
    let secondary = (SECONDARY_PRESS, SECONDARY_RELEASE);
    assert_eq!(
        click_row(&mut chain, (0, 0), secondary, &g, now),
        ChainAction::Redraw
    );
    assert!(chain.is_open(), "the chain stays up");
    assert_eq!(
        chain.take_answers(),
        alloc::vec![(APP, ChainAnswer::Repeated(id(1)))]
    );
    present_all(&mut chain);
    assert_eq!(
        chain.park_deadline_ns(now, u64::MAX),
        MENU_ACKNOWLEDGE_NS,
        "the seat parks until the row's moment passes"
    );
    assert!(!chain.tick(now + MENU_ACKNOWLEDGE_NS - 1, &g));
    assert!(chain.tick(now + MENU_ACKNOWLEDGE_NS, &g));
    assert_ne!(
        owed(&chain, SurfaceKind::Plate(0)),
        Repaint::clean(),
        "the row is drawn plain again"
    );
    assert_eq!(chain.park_deadline_ns(now, u64::MAX), u64::MAX);
    assert_eq!(
        click_row(&mut chain, (0, 0), (PRESS, RELEASE), &g, now),
        ChainAction::Closed,
        "a left click on the same row still ends the chain"
    );
    assert_eq!(
        chain.take_answers(),
        alloc::vec![(APP, ChainAnswer::Ended(ChainOutcome::Chosen(id(1))))]
    );
}

#[test]
fn a_right_click_where_the_chain_cannot_stay_up_does_what_a_left_click_does() {
    let theme = theme();
    let g = geom(&theme);
    let secondary = (SECONDARY_PRESS, SECONDARY_RELEASE);
    let mut chain = MenuChain::new();
    open(
        &mut chain,
        APP,
        kept_model(false, false),
        Point::new(40, 40),
        &g,
    );
    assert_eq!(
        click_row(&mut chain, (0, 1), secondary, &g, 0),
        ChainAction::Closed,
        "a command that is not repeatable ends the chain"
    );
    assert_eq!(
        chain.take_answers(),
        alloc::vec![(APP, ChainAnswer::Ended(ChainOutcome::Chosen(id(2))))]
    );
    let mut chain = MenuChain::new();
    open(
        &mut chain,
        APP,
        kept_model(false, false),
        Point::new(40, 40),
        &g,
    );
    click_row(&mut chain, (0, 2), secondary, &g, 0);
    assert_eq!(plates(&chain), 2, "a submenu row opens its child");
    assert!(chain.take_answers().is_empty());
}

/// An answer is addressed to the owner as it stood when the row was chosen,
/// so a row chosen before a restate is read against the rows it was chosen
/// from, however late the owner takes it.
#[test]
fn an_answer_carries_the_owner_as_it_stood_when_its_row_was_chosen() {
    let theme = theme();
    let g = geom(&theme);
    let secondary = (SECONDARY_PRESS, SECONDARY_RELEASE);
    let mut chain = MenuChain::new();
    open(
        &mut chain,
        APP,
        kept_model(false, false),
        Point::new(40, 40),
        &g,
    );
    click_row(&mut chain, (0, 0), secondary, &g, 0);
    let restated = ChainOwner::App {
        client: MENU_CLIENT,
        owner: MenuOwner::Window(7),
        open_id: 42,
        revision: 1,
    };
    assert_eq!(
        chain.restate(&APP, restated.clone(), kept_model(true, false), &g),
        Ok(true)
    );
    click_row(&mut chain, (0, 0), secondary, &g, MENU_ACKNOWLEDGE_NS);
    click_row(
        &mut chain,
        (0, 0),
        (PRESS, RELEASE),
        &g,
        2 * MENU_ACKNOWLEDGE_NS,
    );
    assert_eq!(
        chain.take_answers(),
        alloc::vec![
            (APP, ChainAnswer::Repeated(id(1))),
            (restated.clone(), ChainAnswer::Repeated(id(4))),
            (restated, ChainAnswer::Ended(ChainOutcome::Chosen(id(4)))),
        ],
        "Pause from the rows the chain opened with, then Resume from the rows it now shows"
    );
}

/// Rows that say what the chain already shows cost no repaint to show again.
#[test]
fn a_restate_of_the_rows_already_shown_repaints_nothing() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(
        &mut chain,
        APP,
        kept_model(false, false),
        Point::new(40, 40),
        &g,
    );
    present_all(&mut chain);
    assert_eq!(
        chain.restate(&APP, APP, kept_model(false, false), &g),
        Ok(true)
    );
    assert_eq!(owed(&chain, SurfaceKind::Plate(0)), Repaint::clean());
    assert_eq!(
        chain.restate(&APP, APP, kept_model(true, false), &g),
        Ok(true)
    );
    assert_eq!(owed(&chain, SurfaceKind::Plate(0)), Repaint::Whole);
}

#[test]
fn a_restate_keeps_the_chain_where_it_is_and_shows_the_rows_it_is_given() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(
        &mut chain,
        APP,
        kept_model(false, false),
        Point::new(40, 40),
        &g,
    );
    let speed = chain.row_rect(0, 2, &g).expect("the speed row").center();
    chain.handle(&moved(speed.x, speed.y), speed, &g, 0);
    assert_eq!(plates(&chain), 2);
    let (root, child) = (plate(&chain, 0), plate(&chain, 1));
    let secondary = (SECONDARY_PRESS, SECONDARY_RELEASE);
    click_row(&mut chain, (1, 1), secondary, &g, 0);
    assert_eq!(
        chain.take_answers(),
        alloc::vec![(APP, ChainAnswer::Repeated(id(11)))]
    );
    present_all(&mut chain);
    assert_eq!(
        chain.restate(&APP, APP, kept_model(true, true), &g),
        Ok(true)
    );
    assert_eq!(
        (plates(&chain), plate(&chain, 0), plate(&chain, 1)),
        (2, root, child),
        "the plates the user opened stay where they were"
    );
    assert_eq!(owed(&chain, SurfaceKind::Plate(0)), Repaint::Whole);
    assert_eq!(owed(&chain, SurfaceKind::Plate(1)), Repaint::Whole);
    assert_eq!(
        click_row(&mut chain, (0, 0), (PRESS, RELEASE), &g, 0),
        ChainAction::Closed
    );
    assert_eq!(
        chain.take_answers(),
        alloc::vec![(APP, ChainAnswer::Ended(ChainOutcome::Chosen(id(4))))],
        "the root shows the rows it was restated with"
    );
}

/// [`kept_model`] unpaused and slow, with a row put above the first of each
/// plate: a restate that moves every row the user is on.
fn kept_model_shifted() -> ChainModel {
    let mut model = ChainModel::new("Machine");
    model.push(ChainRow::item(
        id(5),
        AppMenuSymbol::Open,
        MenuItem::new("Reset"),
    ));
    model.push(ChainRow::item(id(1), AppMenuSymbol::Pause, MenuItem::new("Pause")).repeatable());
    model.push(ChainRow::item(
        id(2),
        AppMenuSymbol::ShutDown,
        MenuItem::new("Shut Down"),
    ));
    let speed = model.push(ChainRow::submenu(
        AppMenuSymbol::Clock,
        MenuItem::new("Speed"),
    ));
    for (raw, said) in [(12, "Medium"), (10, "Slow"), (11, "Fast")] {
        model.push(
            ChainRow::item(id(raw), AppMenuSymbol::Clock, MenuItem::new(said))
                .under(speed)
                .repeatable(),
        );
    }
    model
}

/// A restate that moves the rows the user is on keeps each on the row it was
/// on rather than at the place it was at: the submenu stays open off its
/// opener, and the highlight stays on its row.
#[test]
fn a_restate_carries_the_open_row_and_the_highlight_onto_the_rows_they_were_on() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(
        &mut chain,
        APP,
        kept_model(false, false),
        Point::new(40, 40),
        &g,
    );
    settle_on(&mut chain, 0, 2, &g);
    let (_, fast) = settle_on(&mut chain, 1, 1, &g);
    assert_eq!(chain.restate(&APP, APP, kept_model_shifted(), &g), Ok(true));
    assert_eq!(plates(&chain), 2, "Speed still has its plate open");
    assert_eq!(
        chain.handle(&key(NamedKey::Enter), fast, &g, 0),
        ChainAction::Closed
    );
    assert_eq!(
        chain.take_answers(),
        alloc::vec![(APP, ChainAnswer::Ended(ChainOutcome::Chosen(id(11))))],
        "Fast, not the row now standing where Fast stood"
    );
}

/// Two submenus alike in all but what they hold; `later` adds a row after
/// both.
fn twin_model(later: bool) -> ChainModel {
    let mut model = ChainModel::new("Twins");
    for (raw, holds) in [(1, "First's"), (2, "Second's")] {
        let more = model.push(ChainRow::submenu(
            AppMenuSymbol::Settings,
            MenuItem::new("More"),
        ));
        model.push(ChainRow::item(id(raw), AppMenuSymbol::Open, MenuItem::new(holds)).under(more));
    }
    if later {
        model.push(ChainRow::item(
            id(3),
            AppMenuSymbol::Open,
            MenuItem::new("Later"),
        ));
    }
    model
}

/// Rows alike are told apart by their order, so the second of two is still
/// the second once restated.
#[test]
fn a_restate_tells_rows_alike_apart_by_their_order() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, twin_model(false), Point::new(40, 40), &g);
    settle_on(&mut chain, 0, 1, &g);
    let (_, inner) = settle_on(&mut chain, 1, 0, &g);
    assert_eq!(chain.restate(&APP, APP, twin_model(true), &g), Ok(true));
    assert_eq!(plates(&chain), 2);
    assert_eq!(
        chain.handle(&key(NamedKey::Enter), inner, &g, 0),
        ChainAction::Closed
    );
    assert_eq!(
        chain.take_answers(),
        alloc::vec![(APP, ChainAnswer::Ended(ChainOutcome::Chosen(id(2))))],
        "the second submenu's row, not the first's"
    );
}

/// Press the root plate's band and drag it by `by`, leaving the button down.
fn drag_root(chain: &mut MenuChain, by: Point, g: &ChainGeometry<'_>) -> Point {
    let root = plate(chain, 0);
    let band = Point::new(root.left() + 20, root.top() + 2);
    chain.handle(&moved(band.x, band.y), band, g, 0);
    chain.handle(&PRESS, band, g, 0);
    let to = Point::new(band.x + by.x, band.y + by.y);
    chain.handle(&moved(to.x, to.y), to, g, 0);
    to
}

/// A plate the user placed keeps its place through a restate, measured for
/// the rows it now holds and kept on the screen it was dragged across.
#[test]
fn a_restated_plate_the_user_placed_is_measured_again_and_stays_on_the_screen() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, flat_model(), Point::new(200, 200), &g);
    let at = drag_root(&mut chain, Point::new(SCREEN.right(), 0), &g);
    chain.handle(&RELEASE, at, &g, 0);
    let placed = plate(&chain, 0);
    assert_eq!(placed.right(), SCREEN.right(), "dragged against the edge");
    let mut wider = flat_model();
    wider.push(ChainRow::item(
        id(9),
        AppMenuSymbol::Open,
        MenuItem::new("A row far wider than any the plate held"),
    ));
    assert_eq!(chain.restate(&APP, APP, wider, &g), Ok(true));
    let now = plate(&chain, 0);
    assert!(
        now.width > placed.width && now.height > placed.height,
        "measured for its rows: {placed:?} then {now:?}"
    );
    assert_eq!(
        (now.right(), now.top()),
        (SCREEN.right(), placed.top()),
        "where the user put it, on the screen"
    );
}

/// A drag under way carries on through a restate: the band keeps the press
/// it is following.
#[test]
fn a_drag_under_way_carries_on_through_a_restate() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, flat_model(), Point::new(200, 200), &g);
    let to = drag_root(&mut chain, Point::new(60, 40), &g);
    let during = plate(&chain, 0);
    let mut more = flat_model();
    more.push(ChainRow::item(
        id(9),
        AppMenuSymbol::Open,
        MenuItem::new("Four"),
    ));
    assert_eq!(chain.restate(&APP, APP, more, &g), Ok(true));
    let further = Point::new(to.x + 30, to.y + 20);
    chain.handle(&moved(further.x, further.y), further, &g, 0);
    let followed = Point::new(during.left() + 30, during.top() + 20);
    assert_eq!(plate(&chain, 0).origin, followed, "the plate still follows");
    chain.handle(&RELEASE, further, &g, 0);
    chain.handle(&moved(further.x + 50, further.y), further, &g, 0);
    assert_eq!(plate(&chain, 0).origin, followed, "the release ended it");
}

#[test]
fn a_restate_closes_what_its_rows_no_longer_open_and_refuses_what_cannot_be_shown() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(
        &mut chain,
        APP,
        kept_model(false, false),
        Point::new(40, 40),
        &g,
    );
    let speed = chain.row_rect(0, 2, &g).expect("the speed row").center();
    chain.handle(&moved(speed.x, speed.y), speed, &g, 0);
    assert_eq!(plates(&chain), 2);
    assert_eq!(chain.restate(&APP, APP, flat_model(), &g), Ok(true));
    assert_eq!(
        plates(&chain),
        1,
        "the opener is gone, and its plate with it"
    );
    assert_eq!(
        chain.restate(&APP, APP, ChainModel::new("Empty"), &g),
        Err(ModelRefused::NoRows)
    );
    assert!(
        chain.is_open(),
        "a refused restate leaves the chain as it was"
    );
    let other = ChainOwner::App {
        client: MENU_CLIENT,
        owner: MenuOwner::Window(7),
        open_id: 43,
        revision: tairix_abi::window_ipc::MENU_OPEN_REVISION,
    };
    assert_eq!(
        chain.restate(&other, other.clone(), flat_model(), &g),
        Ok(false),
        "another owner's restate finds no chain of its"
    );
    assert_eq!(
        chain.restate(&APP, other.clone(), flat_model(), &g),
        Ok(true)
    );
    assert_eq!(
        chain.owner(),
        Some(&other),
        "and its answers go where it says"
    );
    assert!(chain.take_answers().is_empty());
}

// --- a hosted environment's chain -------------------------------------------

/// A guest's root plate: a row whose child its owner gives as it is reached,
/// and one that gives none.
pub(crate) fn guest_model() -> ChainModel {
    guest_rows("Calc", &[(1, "Info", true), (2, "Quit", false)])
}

/// The plate a guest's rows make, built as the session builds it from the
/// wire: each `(id, text, gives)` a row stating no function, giving its child
/// where `gives` says.
fn guest_rows(title: &str, rows: &[(u16, &str, bool)]) -> ChainModel {
    let mut menu = if title.is_empty() {
        AppMenu::EMPTY
    } else {
        titled(title)
    };
    for &(raw, text, gives) in rows {
        let item = AppMenuItem::unstated(id(raw), label(text));
        let item = if gives { item.giving_its_child() } else { item };
        menu.push(AppMenuRow::Item(item)).expect("room");
    }
    ChainModel::from_app_menu(menu.title(), &menu, None)
}

/// A plate of rows a guest gives, its first giving a child of its own.
fn given_model(first: u16) -> ChainModel {
    guest_rows("", &[(first, "Deeper", true)])
}

/// What the chain has said to its owner since it was last asked.
fn said(chain: &mut MenuChain) -> Vec<ChainAnswer> {
    chain
        .take_answers()
        .into_iter()
        .map(|(_, answer)| answer)
        .collect()
}

#[test]
fn a_row_giving_its_child_asks_for_it_and_hangs_it_only_while_it_still_wants_it() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, guest_model(), Point::new(100, 100), &g);
    let _ = said(&mut chain);
    let _ = settle_on(&mut chain, 0, 0, &g);
    assert_eq!(said(&mut chain), [ChainAnswer::ChildWanted(id(1))]);
    assert_eq!(plates(&chain), 1, "nothing until it is given");
    assert_eq!(
        chain.give_rows(&APP, id(2), &given_model(3), &g),
        Err(GiftRefused::NotWanted),
        "a row that did not ask"
    );
    chain
        .give_rows(&APP, id(1), &given_model(3), &g)
        .expect("given");
    assert_eq!(plates(&chain), 2);
    assert!(
        plate(&chain, 1).left() >= plate(&chain, 0).right() - 1,
        "hung beside its row"
    );
    let _ = settle_on(&mut chain, 0, 1, &g);
    assert_eq!(said(&mut chain), [ChainAnswer::ChildLeft(id(1))]);
    assert_eq!(plates(&chain), 1);
    assert_eq!(
        chain.give_rows(&APP, id(1), &given_model(3), &g),
        Err(GiftRefused::NotWanted),
        "a late gift to a row the pointer left"
    );
}

#[test]
fn a_window_given_as_a_child_is_lent_the_keys_and_escape_lets_it_go() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, guest_model(), Point::new(100, 100), &g);
    let _ = settle_on(&mut chain, 0, 0, &g);
    let _ = said(&mut chain);
    chain
        .give_window(&APP, id(1), (55, (120, 80)), &g)
        .expect("lent");
    let (window, rect) = chain.lent_window().expect("a window lent");
    assert_eq!((window, rect.width, rect.height), (55, 120, 80));
    assert!(
        rect.left() >= plate(&chain, 0).right() - 1,
        "hung where a plate would"
    );
    let at = Point::new(rect.left() + 10, rect.top() + 10);
    assert_eq!(
        chain.handle(&key(NamedKey::Enter), at, &g, 0),
        ChainAction::Lent,
        "its keys are the window's"
    );
    assert_eq!(
        chain.handle(&key(NamedKey::Escape), at, &g, 0),
        ChainAction::Redraw
    );
    assert_eq!(chain.lent_window(), None);
    assert_eq!(said(&mut chain), [ChainAnswer::ChildLeft(id(1))]);
    assert_eq!(plates(&chain), 1, "Escape let the child go, not the chain");
}

#[test]
fn a_restate_keeps_a_gift_whose_row_still_gives_one_and_lets_go_of_one_whose_row_does_not() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, guest_model(), Point::new(100, 100), &g);
    let _ = settle_on(&mut chain, 0, 0, &g);
    chain
        .give_rows(&APP, id(1), &given_model(3), &g)
        .expect("given");
    let _ = said(&mut chain);
    assert_eq!(chain.restate(&APP, APP, guest_model(), &g), Ok(true));
    assert_eq!(plates(&chain), 2, "kept under the row that still gives it");
    assert!(said(&mut chain).is_empty());
    let childless = guest_rows("Calc", &[(1, "Info", false), (2, "Quit", false)]);
    assert_eq!(chain.restate(&APP, APP, childless, &g), Ok(true));
    assert_eq!(plates(&chain), 1);
    assert_eq!(said(&mut chain), [ChainAnswer::ChildLeft(id(1))]);
}

#[test]
fn an_owner_ends_only_its_own_chain_which_answers_dismissed() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, guest_model(), Point::new(100, 100), &g);
    let _ = said(&mut chain);
    let other = ChainOwner::App {
        client: MENU_CLIENT,
        owner: MenuOwner::Window(8),
        open_id: 43,
        revision: tairix_abi::window_ipc::MENU_OPEN_REVISION,
    };
    assert!(!chain.end(&other));
    assert!(chain.end(&APP));
    assert_eq!(
        said(&mut chain),
        [ChainAnswer::Ended(ChainOutcome::Dismissed)]
    );
    assert!(!chain.end(&APP), "ended once");
}

#[test]
fn given_plates_grow_a_chain_to_its_bound_and_no_row_past_it_asks() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, guest_model(), Point::new(10, 10), &g);
    let _ = said(&mut chain);
    for depth in 0..GIVEN_DEPTH_MOST {
        let _ = settle_on(&mut chain, depth, 0, &g);
        let asked = said(&mut chain);
        if depth + 1 == GIVEN_DEPTH_MOST {
            assert!(asked.is_empty(), "the deepest plate's row asks nothing");
            break;
        }
        let item = if depth == 0 {
            id(1)
        } else {
            id(u16::try_from(10 + depth).expect("small"))
        };
        assert_eq!(asked, [ChainAnswer::ChildWanted(item)], "at depth {depth}");
        let next = u16::try_from(11 + depth).expect("small");
        chain
            .give_rows(&APP, item, &given_model(next), &g)
            .expect("given");
    }
    assert_eq!(plates(&chain), GIVEN_DEPTH_MOST);
}

/// A pointer sample over a chain that owes its owner nothing allocates
/// nothing, however much the owner carries: the owner is cloned only for an
/// answer.
#[test]
fn a_pointer_sample_owing_nothing_allocates_nothing() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    let entry = tairix_proglib::EntryId::new("os.tairix.files").expect("an entry id");
    let owner = ChainOwner::Bar(tairix_taskbar::MenuSubject::Entry { entry });
    open(&mut chain, owner, flat_model(), Point::new(40, 40), &g);
    let (_, at) = settle_on(&mut chain, 0, 0, &g);
    let ((), metering) = tairix_fuzzseed::meter::metered(|| {
        for dx in 1..=4 {
            let to = Point::new(at.x + dx, at.y);
            chain.handle(&moved(to.x, to.y), to, &g, 0);
        }
    });
    assert_eq!(metering.allocations, 0, "{metering:?}");
}

/// A rest that settles a crossing onto a guest's row asks for its child with
/// no event behind it, so the chain owes the asking until it is taken: the
/// loop delivers what is owed before it sleeps.
#[test]
fn a_rest_settled_onto_a_giving_row_owes_its_asking_until_taken() {
    let theme = theme();
    let g = geom(&theme);
    let model = guest_rows("Calc", &[(1, "Info", true), (2, "Save", true)]);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, model, Point::new(100, 100), &g);
    let (_, at) = settle_on(&mut chain, 0, 0, &g);
    let tall = guest_rows(
        "",
        &[
            (3, "Name", false),
            (4, "Version", false),
            (5, "Author", false),
        ],
    );
    chain.give_rows(&APP, id(1), &tall, &g).expect("given");
    let _ = said(&mut chain);
    assert!(!chain.owes_answers());

    let below = row_point(&chain, 0, 1, &g);
    let step = towards_child(&chain, at, below.y);
    chain.handle(&moved(step.x, step.y), step, &g, 10);
    assert!(
        !chain.owes_answers(),
        "a crossing waits to see where it goes"
    );
    assert!(chain.tick(10 + SUBMENU_SETTLE_NS, &g));
    assert!(chain.owes_answers(), "the rest chose the crossed row");
    assert_eq!(
        said(&mut chain),
        [
            ChainAnswer::ChildLeft(id(1)),
            ChainAnswer::ChildWanted(id(2))
        ]
    );
    assert!(!chain.owes_answers());
}

/// A row on a child its owner gave, drawn as just chosen, stops being drawn
/// so when its moment passes even though the owner restated the stated rows
/// in that moment: the chain's own state on a given plate is lifted and put
/// back with the plate.
#[test]
fn a_choice_kept_on_a_given_plate_is_lit_only_its_moment_across_a_restate() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, guest_model(), Point::new(100, 100), &g);
    let _ = settle_on(&mut chain, 0, 0, &g);
    let mut rows = AppMenu::EMPTY;
    rows.push(AppMenuRow::Item(
        AppMenuItem::unstated(id(3), label("Degrees")).repeatable(),
    ))
    .expect("room");
    let gift = ChainModel::from_app_menu("", &rows, None);
    chain.give_rows(&APP, id(1), &gift, &g).expect("given");
    let _ = said(&mut chain);
    let now = 5_000_000;
    click_row(
        &mut chain,
        (1, 0),
        (SECONDARY_PRESS, SECONDARY_RELEASE),
        &g,
        now,
    );
    assert_eq!(said(&mut chain), [ChainAnswer::Repeated(id(3))]);

    let restated = guest_rows("Calc", &[(1, "Info", true), (2, "Quit now", false)]);
    assert_eq!(chain.restate(&APP, APP, restated, &g), Ok(true));
    assert_eq!(plates(&chain), 2, "the given plate stays");
    assert_eq!(
        chain.park_deadline_ns(now, u64::MAX),
        MENU_ACKNOWLEDGE_NS,
        "its moment is still timed"
    );
    present_all(&mut chain);
    assert!(chain.tick(now + MENU_ACKNOWLEDGE_NS, &g));
    assert_ne!(
        owed(&chain, SurfaceKind::Plate(1)),
        Repaint::clean(),
        "the row is drawn plain again"
    );
}

/// A submenu filed in a child its owner gave stays open across a restate of
/// the stated rows, and so does a child given below it.
#[test]
fn a_submenu_filed_in_a_given_child_stays_open_across_a_restate() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, guest_model(), Point::new(100, 100), &g);
    let _ = settle_on(&mut chain, 0, 0, &g);
    let mut rows = AppMenu::EMPTY;
    rows.push(AppMenuRow::Submenu {
        label: label("Units"),
        enabled: true,
        symbol: AppMenuSymbol::Settings,
        reason: AppMenuReason::EMPTY,
    })
    .expect("a submenu");
    rows.push_under(
        AppMenuRow::Item(AppMenuItem::unstated(id(4), label("Grads")).giving_its_child()),
        0,
    )
    .expect("filed under it");
    let gift = ChainModel::from_app_menu("", &rows, None);
    chain.give_rows(&APP, id(1), &gift, &g).expect("given");
    let _ = settle_on(&mut chain, 1, 0, &g);
    assert_eq!(plates(&chain), 3, "the filed submenu is open");
    let _ = settle_on(&mut chain, 2, 0, &g);
    chain
        .give_rows(&APP, id(4), &given_model(5), &g)
        .expect("given below it");
    assert_eq!(plates(&chain), 4);
    let _ = said(&mut chain);

    let restated = guest_rows("Calc", &[(1, "Info", true), (2, "Quit now", false)]);
    assert_eq!(chain.restate(&APP, APP, restated, &g), Ok(true));
    assert_eq!(plates(&chain), 4, "every plate below stays where it was");
    assert!(said(&mut chain).is_empty(), "no child was let go");
    assert_eq!(
        chain.give_rows(&APP, id(4), &given_model(5), &g),
        Ok(()),
        "the deepest gift is still its row's to replace"
    );
}

/// A gift whose row reuses an id the chain already shows would make a choice
/// ambiguous, so it is refused and the chain left as it was; a replacement
/// reusing the ids of the child it replaces is taken.
#[test]
fn a_gift_reusing_an_id_the_chain_shows_is_refused() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, guest_model(), Point::new(100, 100), &g);
    let _ = settle_on(&mut chain, 0, 0, &g);
    assert_eq!(
        chain.give_rows(&APP, id(1), &given_model(2), &g),
        Err(GiftRefused::Ambiguous),
        "the stated Quit row's id"
    );
    assert_eq!(
        chain.give_rows(&APP, id(1), &given_model(1), &g),
        Err(GiftRefused::Ambiguous),
        "its own opener's id"
    );
    assert_eq!(plates(&chain), 1);
    chain
        .give_rows(&APP, id(1), &given_model(3), &g)
        .expect("given");
    chain
        .give_rows(&APP, id(1), &given_model(3), &g)
        .expect("a replacement may reuse what it replaces");
    assert_eq!(plates(&chain), 2);
    let _ = said(&mut chain);
    let clashing = guest_rows("Calc", &[(1, "Info", true), (3, "Quit", false)]);
    assert_eq!(chain.restate(&APP, APP, clashing, &g), Ok(true));
    assert_eq!(
        plates(&chain),
        1,
        "a restate taking a given row's id lets it go"
    );
    assert_eq!(said(&mut chain), [ChainAnswer::ChildLeft(id(1))]);
}

/// A quick-entry field open on a child its owner gave keeps what was typed
/// into it across a restate of the stated rows, and commits it.
#[test]
fn a_field_on_a_given_plate_keeps_its_text_across_a_restate() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, guest_model(), Point::new(100, 100), &g);
    let _ = settle_on(&mut chain, 0, 0, &g);
    let mut gift = ChainModel::new("");
    gift.push(ChainRow::entry(
        (id(3), id(4)),
        ("old", 3..3),
        None,
        MenuItem::new("Name"),
    ));
    chain.give_rows(&APP, id(1), &gift, &g).expect("given");
    let _ = settle_on(&mut chain, 1, 0, &g);
    assert!(
        chain
            .surfaces()
            .iter()
            .any(|surface| surface.kind == SurfaceKind::Entry),
        "the field opened"
    );
    let typed = InputEvent::KeyPressed {
        key: Key::Char('x'),
        modifiers: tairix_wm::Modifiers::default(),
    };
    let at = row_point(&chain, 1, 0, &g);
    chain.handle(&typed, at, &g, 0);
    let _ = said(&mut chain);

    let restated = guest_rows("Calc", &[(1, "Info", true), (2, "Quit now", false)]);
    assert_eq!(chain.restate(&APP, APP, restated, &g), Ok(true));
    chain.handle(&key(NamedKey::Enter), at, &g, 0);
    assert_eq!(
        said(&mut chain),
        [ChainAnswer::Ended(ChainOutcome::Entered(
            id(4),
            String::from("oldx")
        ))]
    );
}

/// A sweep across rows that give their children, routed as one batch, asks
/// the owner only for the child of the row it ends on.
#[test]
fn a_sweep_across_giving_rows_asks_only_for_the_one_it_ends_on() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    let rows = [(1, "One", true), (2, "Two", true), (3, "Three", true)];
    open(
        &mut chain,
        APP,
        guest_rows("Calc", &rows),
        Point::new(100, 100),
        &g,
    );
    let _ = said(&mut chain);
    for row in 0..3 {
        let at = row_point(&chain, 0, row, &g);
        chain.handle(&moved(at.x, at.y), at, &g, 0);
    }
    assert!(
        chain.owes_answers(),
        "the row it ends on is owed its asking"
    );
    assert_eq!(said(&mut chain), [ChainAnswer::ChildWanted(id(3))]);
    assert!(!chain.owes_answers());
    assert!(said(&mut chain).is_empty(), "asked once");
}

/// A submenu filed in the deepest child a chain hangs opens no plate past it.
#[test]
fn a_submenu_filed_in_the_deepest_given_child_opens_nothing_past_the_bound() {
    let theme = theme();
    let g = geom(&theme);
    let mut chain = MenuChain::new();
    open(&mut chain, APP, guest_model(), Point::new(10, 10), &g);
    let mut filed = AppMenu::EMPTY;
    filed
        .push(AppMenuRow::Submenu {
            label: label("Units"),
            enabled: true,
            symbol: AppMenuSymbol::Settings,
            reason: AppMenuReason::EMPTY,
        })
        .expect("a submenu");
    filed
        .push_under(
            AppMenuRow::Item(AppMenuItem::unstated(id(99), label("Grads"))),
            0,
        )
        .expect("filed under it");
    let filed = ChainModel::from_app_menu("", &filed, None);
    let mut item = id(1);
    for depth in 1..GIVEN_DEPTH_MOST {
        let _ = settle_on(&mut chain, depth - 1, 0, &g);
        let _ = said(&mut chain);
        let deepest = depth + 1 == GIVEN_DEPTH_MOST;
        let next = u16::try_from(10 + depth).expect("small");
        let gift = if deepest {
            filed.clone()
        } else {
            given_model(next)
        };
        chain.give_rows(&APP, item, &gift, &g).expect("given");
        item = id(next);
    }
    assert_eq!(plates(&chain), GIVEN_DEPTH_MOST);
    let _ = settle_on(&mut chain, GIVEN_DEPTH_MOST - 1, 0, &g);
    assert_eq!(plates(&chain), GIVEN_DEPTH_MOST, "no plate past the bound");
}
