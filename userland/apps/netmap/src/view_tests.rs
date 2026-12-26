use super::*;
use alloc::string::ToString;
use core::net::{IpAddr, Ipv4Addr};

use tairix_abi::net_ipc::IF_NAME_LEN;
use tairix_abi::time::NANOS_PER_SEC_U64;
use tairix_abi::window_ipc::AppMenuRowView;
use tairix_controls::{ScrollPart, REPEAT_DELAY_NS};
use tairix_input::Modifiers;
use tairix_theme::{Accessibility, Motion};

use crate::menu::Command;
use crate::model::{Classification, DeviceClass, Endpoint, NodeKind, OsFamily};
use crate::paint::CARD_BADGE;

const SIZE: (u32, u32) = (960, 640);
/// The instant the tests' gestures arrive at, well clear of zero.
const NOW: u64 = NANOS_PER_SEC_U64;
const IFACE: [u8; IF_NAME_LEN] = [b'n'; IF_NAME_LEN];
/// The host that offers services in every map here.
const PRINTER: u8 = 2;

fn addr(n: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(10, 0, 0, n))
}

fn host(n: u8) -> NodeKey {
    NodeKey::Neighbour {
        iface: IFACE,
        addr: addr(n),
    }
}

fn service(name: &str) -> NodeKey {
    NodeKey::Service {
        host: Box::new(host(PRINTER)),
        name: String::from(name),
    }
}

/// The desktop's own pace.
fn paced() -> Theme {
    Theme::dark()
}

/// A theme that lands every change at once.
fn instant() -> Theme {
    Theme::dark().with_axes(Accessibility {
        motion: Motion::Reduced,
        ..Accessibility::default()
    })
}

fn unroll_ns() -> u64 {
    u64::from(paced().motion().duration(MotionInteraction::PanelOpen)) * 1_000_000
}

/// This machine on a link with hosts `2..2 + hosts`, each named, the first of
/// them a printer offering its queue and two web pages.
fn network(hosts: u8) -> Map {
    let mut map = Map::new();
    let local = map
        .intern(NodeKey::LocalHost, NodeKind::LocalHost, 0)
        .unwrap();
    map.set_label(local, "This machine");
    let link = map
        .intern(NodeKey::Interface(IFACE), NodeKind::Interface, 0)
        .unwrap();
    map.link(local, link, EdgeKind::Hosts);
    for n in PRINTER..PRINTER + hosts {
        let id = map.intern(host(n), NodeKind::Neighbour, 0).unwrap();
        map.set_label(id, &format!("host{n}"));
        map.add_addr(id, addr(n));
        map.link(link, id, EdgeKind::OnLink);
    }
    let Some(printer) = map.id_for(&host(PRINTER)) else {
        return map;
    };
    for (name, kind, port) in [
        ("Admin._http._tcp", "_http._tcp", 80),
        ("Office._ipp._tcp", "_ipp._tcp", 631),
        ("Status._http._tcp", "_http._tcp", 8080),
    ] {
        let id = map.intern(service(name), NodeKind::Service, 0).unwrap();
        let (instance, _) = name.split_once('.').unwrap();
        map.set_label(id, instance);
        map.set_endpoint(
            id,
            Endpoint {
                service_type: String::from(kind),
                port,
                host: String::from("printer.local"),
                text: Vec::new(),
            },
        );
        map.link(printer, id, EdgeKind::Serves);
    }
    map
}

/// [`network`] with the printer offering `more` services of as many types.
fn offering(hosts: u8, more: u16) -> Map {
    let mut map = network(hosts);
    let printer = map.id_for(&host(PRINTER)).unwrap();
    for n in 0..more {
        let kind = format!("_kind{n:02}-type._tcp");
        let key = service(&format!("s{n}.{kind}"));
        let id = map.intern(key, NodeKind::Service, 0).unwrap();
        map.set_endpoint(
            id,
            Endpoint {
                service_type: kind,
                port: 1000,
                ..Endpoint::default()
            },
        );
        map.link(printer, id, EdgeKind::Serves);
    }
    map
}

/// A view of a network with few enough hosts to show whole.
fn quiet(theme: &Theme) -> MapView {
    let mut view = MapView::new(SIZE, Scale::ONE, theme);
    view.set_map(network(3));
    view
}

/// A view of a network with more hosts than the window shows.
fn busy() -> MapView {
    let mut view = MapView::new(SIZE, Scale::ONE, &instant());
    view.set_map(network(200));
    view
}

fn at(view: &MapView, key: &NodeKey) -> Point {
    view.position(key).expect("it has a place").center()
}

/// Where the page is bare: its margin.
const BARE: Point = Point::new(4, 4);

fn repaints(reaction: &Reaction) -> bool {
    matches!(reaction, Reaction::Repaint)
}

fn input(view: &mut MapView, event: &InputEvent, now: u64) -> bool {
    repaints(&view.on_input(event, now))
}

fn primary(pressed: bool) -> InputEvent {
    let button = PointerButton::Primary;
    if pressed {
        InputEvent::PointerPressed { button }
    } else {
        InputEvent::PointerReleased { button }
    }
}

fn move_to(view: &mut MapView, to: Point) -> bool {
    input(view, &InputEvent::PointerMoved { to }, NOW)
}

fn click_at(view: &mut MapView, to: Point, now: u64) -> bool {
    input(view, &InputEvent::PointerMoved { to }, now);
    input(view, &primary(true), now);
    input(view, &primary(false), now)
}

fn click(view: &mut MapView, to: Point) -> bool {
    click_at(view, to, NOW)
}

fn key(view: &mut MapView, key: NamedKey) -> bool {
    let event = InputEvent::KeyPressed {
        key: Key::Named(key),
        modifiers: Modifiers::default(),
    };
    input(view, &event, NOW)
}

fn selected(view: &MapView) -> Option<NodeKey> {
    view.selected().map(|node| node.key.clone())
}

fn render(view: &mut MapView, now: u64) -> Surface {
    let size = view.canvas;
    let mut surface = Surface::new(size.width, size.height).unwrap();
    view.render(&mut surface, now);
    surface
}

fn pixels(surface: &Surface, area: Rect) -> Vec<tairix_raster::Pixel> {
    let (x, y) = area.surface_origin().expect("it is on the surface");
    (y..y + area.height)
        .flat_map(|y| (x..x + area.width).map(move |x| (x, y)))
        .filter_map(|(x, y)| surface.get(x, y))
        .collect()
}

/// How much of the printer's list shows at `now`, and where.
fn listed(view: &MapView, now: u64) -> Option<Rect> {
    let spread = view.spreads.last()?;
    let (_, tray) = view.tray(spread)?;
    let shown = view.unrolled(spread, &tray, now);
    (!shown.is_empty()).then_some(shown)
}

/// Where service `name` is drawn in the printer's open list.
fn row(view: &MapView, name: &str) -> Point {
    let spread = view.spreads.last().expect("a list is open");
    let (host, tray) = view.tray(spread).unwrap();
    let id = view.map().id_for(&service(name)).unwrap();
    let index = view.offered[&host].iter().position(|held| *held == id);
    view.viewport().to_view(tray.row(index.unwrap())).center()
}

#[test]
fn a_click_on_a_node_selects_it_and_a_click_on_nothing_clears_it() {
    let mut view = quiet(&instant());
    let to = at(&view, &host(3));
    assert!(click(&mut view, to));
    assert_eq!(selected(&view), Some(host(3)));
    assert!(click(&mut view, BARE));
    assert_eq!(selected(&view), None);
}

#[test]
fn a_node_is_hit_all_over_its_card() {
    let mut view = quiet(&instant());
    let card = view.position(&host(3)).unwrap();
    for to in [
        card.origin,
        Point::new(card.right() - 1, card.bottom() - 1),
        Point::new(card.right() - 1, card.top()),
    ] {
        click(&mut view, to);
        assert_eq!(selected(&view), Some(host(3)), "{to:?}");
        click(&mut view, BARE);
    }
}

/// However busy the network, a card is its own size and its name is drawn.
#[test]
fn a_map_opens_at_its_own_size_from_its_head_however_busy_it_is() {
    for hosts in [3, 60, 200] {
        let mut view = MapView::new(SIZE, Scale::ONE, &instant());
        view.set_map(network(hosts));
        assert_eq!(view.viewport().zoom(), DEFAULT_ZOOM_PER_MILLE);
        assert_eq!(view.viewport().scroll(), (0, 0));
        assert_eq!(view.viewport().extent().0, 944, "{hosts}: fills the width");
        let surface = render(&mut view, NOW);
        let ground = Color::from(view.theme.palette().document).premultiply();
        let mut drawn = 0;
        for n in PRINTER..PRINTER + hosts {
            let card = view.position(&host(n)).unwrap();
            if card.intersection(&view.area) != card {
                continue;
            }
            drawn += 1;
            let name = Rect::new(
                card.left() + 60,
                card.top() + 6,
                card.width - 100,
                card.height - 12,
            );
            assert!(
                pixels(&surface, name).iter().any(|pixel| *pixel != ground),
                "host{n} of {hosts} is not named"
            );
        }
        assert!(drawn >= hosts.min(20), "{drawn} of {hosts}");
    }
}

#[test]
fn a_page_longer_than_the_window_has_a_bar_and_a_short_one_none() {
    let bar = |view: &MapView| view.bar(Axis::Down).bounds;
    assert_eq!(bar(&quiet(&instant())), None);
    let mut view = busy();
    let down = bar(&view).expect("a bar down its side");
    assert_eq!(down.left(), view.area.right());
    assert_eq!(view.bar(Axis::Across).bounds, None);
    view.set_map(network(3));
    assert_eq!(bar(&view), None, "and none once it is short again");
}

#[test]
fn a_drag_scrolls_and_does_not_select() {
    let mut view = busy();
    let to = at(&view, &host(20));
    move_to(&mut view, to);
    input(&mut view, &primary(true), NOW);
    assert!(move_to(&mut view, Point::new(to.x, to.y - 60)));
    input(&mut view, &primary(false), NOW);
    assert_eq!(view.viewport().scroll(), (0, 60));
    assert_eq!(selected(&view), None);
}

#[test]
fn the_wheel_and_the_keys_scroll_to_the_ends_of_the_page() {
    let mut view = busy();
    assert!(!key(&mut view, NamedKey::Up), "already at its head");
    let turn = InputEvent::PointerScrolled { dx: 0, dy: 120 };
    assert!(input(&mut view, &turn, NOW));
    let detent = view.viewport().scroll().1;
    assert!(detent > 0);
    assert!(key(&mut view, NamedKey::Down));
    assert!(key(&mut view, NamedKey::PageDown));
    let paged = view.viewport().scroll().1;
    assert!(paged > detent + i64::from(SIZE.1) / 2);
    assert!(key(&mut view, NamedKey::End));
    let (_, down) = view.viewport().extent();
    assert_eq!(
        view.viewport().scroll().1,
        down - i64::from(view.area.height)
    );
    assert!(!input(&mut view, &turn, NOW), "there is no further");
    let last = view.position(&host(201)).unwrap();
    assert_eq!(last.intersection(&view.area), last, "the last host shows");
    assert!(key(&mut view, NamedKey::Home));
    assert_eq!(view.viewport().scroll(), (0, 0));
}

#[test]
fn ctrl_and_the_wheel_zoom_about_the_pointer() {
    let mut view = busy();
    key(&mut view, NamedKey::PageDown);
    let anchor = Point::new(500, 200);
    move_to(&mut view, anchor);
    let under = view.viewport().to_page(anchor);
    let ctrl = Modifiers {
        ctrl: true,
        ..Modifiers::default()
    };
    input(
        &mut view,
        &InputEvent::ModifiersChanged { modifiers: ctrl },
        NOW,
    );
    let columns = view.columns;
    assert!(input(
        &mut view,
        &InputEvent::PointerScrolled { dx: 0, dy: -120 },
        NOW,
    ));
    assert_eq!(view.viewport().zoom(), 1250);
    assert_eq!(view.columns, columns, "zooming moves no card on the page");
    let now = view.viewport().to_page(anchor);
    assert!((now.x - under.x).abs() <= 2 && (now.y - under.y).abs() <= 2);
}

#[test]
fn a_pinch_zooms_from_where_it_began_and_a_cancel_returns_there() {
    let mut view = busy();
    let spot = Point::new(300, 300);
    let pinch = |phase, scale| InputEvent::Pinch {
        phase,
        scale,
        at: spot,
    };
    input(&mut view, &pinch(PinchPhase::Begin, PINCH_SCALE_ONE), NOW);
    for (ratio, zoom) in [(PINCH_SCALE_ONE * 2, 2000), (PINCH_SCALE_ONE * 3 / 2, 1500)] {
        input(&mut view, &pinch(PinchPhase::Update, ratio), NOW);
        // Each update is relative to the zoom the pinch began at, not the last.
        assert_eq!(view.viewport().zoom(), zoom);
    }
    input(
        &mut view,
        &pinch(PinchPhase::Cancel, PINCH_SCALE_ONE * 4),
        NOW,
    );
    assert_eq!(view.viewport().zoom(), 1000);
    assert!(
        !input(
            &mut view,
            &pinch(PinchPhase::Update, PINCH_SCALE_ONE * 2),
            NOW
        ),
        "an update with no pinch begun does nothing"
    );
}

#[test]
fn a_map_fitted_to_the_window_shows_every_host_until_home_returns() {
    let mut view = busy();
    assert!(view.steer(&Steer::Fit, NOW));
    assert!(!view.steer(&Steer::Fit, NOW), "it already is");
    let whole = |view: &MapView| {
        (PRINTER..=201).all(|n| {
            let card = view.position(&host(n)).unwrap();
            card.intersection(&view.area) == card
        })
    };
    assert!(whole(&view));
    view.set_map(network(199));
    view.resize((1200, 700));
    view.set_map(network(200));
    assert!(whole(&view), "and stays so as it changes");
    assert!(key(&mut view, NamedKey::Home));
    assert_eq!(view.viewport().zoom(), DEFAULT_ZOOM_PER_MILLE);
    assert!(!whole(&view));
    assert!(!view.steer(&Steer::ActualSize, NOW), "which is that size");
}

/// The map is read again every few seconds, however it is being looked at.
#[test]
fn a_refresh_leaves_a_zoomed_map_as_it_is_laid_out() {
    let mut view = busy();
    view.steer(&Steer::Fit, NOW);
    let columns = view.columns;
    let pinch = |phase, scale| InputEvent::Pinch {
        phase,
        scale,
        at: Point::new(500, 300),
    };
    input(&mut view, &pinch(PinchPhase::Begin, PINCH_SCALE_ONE), NOW);
    let wider = pinch(PinchPhase::End, PINCH_SCALE_ONE * 3);
    input(&mut view, &wider, NOW);
    let looking = (view.viewport().zoom(), view.viewport().scroll());
    view.set_map(network(200));
    assert_eq!(view.columns, columns);
    assert_eq!((view.viewport().zoom(), view.viewport().scroll()), looking);
}

#[test]
fn a_page_is_laid_out_anew_for_a_window_of_another_width() {
    let mut view = busy();
    let columns = view.columns;
    view.resize((1600, 640));
    assert!(view.columns > columns);
    assert_eq!(view.viewport().zoom(), DEFAULT_ZOOM_PER_MILLE);
    view.set_desktop(Scale::from_percent(200).unwrap(), &instant());
    assert!(view.columns < columns, "fewer fit drawn twice the size");
}

/// A page laid out to the window's width is never a pixel wider than it.
#[test]
fn a_page_at_its_own_size_never_scrolls_across_at_any_density() {
    for percent in [75, 100, 110, 125, 133, 150, 175, 225] {
        let density = Scale::from_percent(percent).unwrap();
        let mut view = MapView::new((1, 1), density, &instant());
        view.set_map(network(60));
        // Wide enough for the narrowest page there is.
        for width in 1300..1900 {
            view.resize((width, 700));
            assert_eq!(
                view.bar(Axis::Across).bounds,
                None,
                "{width} pixels at {percent}%"
            );
        }
    }
}

#[test]
fn what_is_being_read_stays_put_as_hosts_come_and_go_above_it() {
    let mut view = busy();
    key(&mut view, NamedKey::PageDown);
    key(&mut view, NamedKey::PageDown);
    let (reading, top) = view.reading().expect("it is scrolled");
    let mut fewer = network(200);
    // A server appears, whose group stands over every host here.
    let server = fewer.id_for(&host(150)).unwrap();
    let class = Classification {
        device: DeviceClass::Server,
        device_confidence: 90,
        ..Classification::default()
    };
    fewer.set_classification(server, class, Vec::new());
    let before = view.position(&reading).unwrap().top();
    assert_eq!(before, top);
    view.set_map(fewer);
    assert_eq!(view.position(&reading).unwrap().top(), top);

    key(&mut view, NamedKey::Home);
    view.set_map(network(200));
    assert_eq!(
        view.viewport().scroll(),
        (0, 0),
        "a page at its head stays there"
    );
}

#[test]
fn the_selection_follows_its_node_across_a_rebuild_and_drops_when_it_goes() {
    let mut view = quiet(&instant());
    let to = at(&view, &host(3));
    click(&mut view, to);
    view.set_map(network(3));
    assert_eq!(selected(&view), Some(host(3)));

    // The device turns out to hold a better-known address.
    let mut renamed = network(1);
    let better = NodeKey::Neighbour {
        iface: IFACE,
        addr: addr(90),
    };
    let id = renamed
        .intern(better.clone(), NodeKind::Neighbour, 0)
        .unwrap();
    renamed.alias(host(3), id);
    view.set_map(renamed);
    assert_eq!(selected(&view), Some(better));

    view.set_map(Map::new());
    assert_eq!(selected(&view), None);
    assert!(view.details.is_none());
}

#[test]
fn a_hosts_services_are_neither_drawn_nor_hit_until_it_is_opened() {
    let mut view = quiet(&instant());
    assert_eq!(listed(&view, NOW), None, "folded by default");
    let printer = at(&view, &host(PRINTER));
    click(&mut view, printer);
    assert_eq!(selected(&view), Some(host(PRINTER)));
    let list = listed(&view, NOW).expect("the click lists them");
    let card = view.position(&host(PRINTER)).unwrap();
    assert!(list.intersection(&card).is_empty(), "clear of its card");
    for name in ["Admin._http._tcp", "Office._ipp._tcp", "Status._http._tcp"] {
        assert!(list.contains(row(&view, name)));
    }
}

#[test]
fn a_click_on_the_open_host_folds_it_and_keeps_it_selected() {
    let mut view = quiet(&instant());
    let printer = at(&view, &host(PRINTER));
    click(&mut view, printer);
    assert!(view.is_spread(&host(PRINTER)));
    assert!(click(&mut view, printer), "folding is a change");
    assert!(!view.is_spread(&host(PRINTER)));
    assert_eq!(selected(&view), Some(host(PRINTER)));
    render(&mut view, NOW);
    assert_eq!(listed(&view, NOW), None);
    click(&mut view, printer);
    assert!(view.is_spread(&host(PRINTER)), "and a third opens it again");
}

#[test]
fn choosing_anything_else_folds_the_list_and_escape_folds_and_deselects() {
    let mut view = quiet(&instant());
    let printer = at(&view, &host(PRINTER));
    let other = at(&view, &host(4));
    click(&mut view, printer);
    click(&mut view, other);
    assert!(!view.is_spread(&host(PRINTER)), "another host folds it");
    click(&mut view, BARE);

    click(&mut view, printer);
    click(&mut view, BARE);
    assert!(!view.is_spread(&host(PRINTER)), "bare page folds it");
    assert_eq!(selected(&view), None);

    click(&mut view, printer);
    assert!(key(&mut view, NamedKey::Escape));
    assert!(!view.is_spread(&host(PRINTER)));
    assert_eq!(selected(&view), None);
    assert!(
        !key(&mut view, NamedKey::Escape),
        "nothing left to put away"
    );
}

#[test]
fn a_listed_service_is_hit_where_it_is_drawn_and_keeps_its_host_open() {
    let mut view = quiet(&instant());
    let printer = at(&view, &host(PRINTER));
    click(&mut view, printer);
    let to = row(&view, "Office._ipp._tcp");
    assert!(click(&mut view, to));
    assert_eq!(selected(&view), Some(service("Office._ipp._tcp")));
    assert!(view.is_spread(&host(PRINTER)));

    // The list's own ground hides what is under it, and is no node.
    let list = listed(&view, NOW).unwrap();
    assert!(!click(
        &mut view,
        Point::new(list.left() + 1, list.top() + 1)
    ));
    assert_eq!(selected(&view), Some(service("Office._ipp._tcp")));
}

/// A short page leaves the window bare below it, which a list opens into
/// rather than up over the page.
#[test]
fn a_list_opens_down_into_the_window_under_a_short_page() {
    let mut view = quiet(&instant());
    let printer = at(&view, &host(PRINTER));
    click(&mut view, printer);
    let card = view.position(&host(PRINTER)).unwrap();
    let list = listed(&view, NOW).unwrap();
    assert!(list.top() >= card.bottom());
    assert_eq!(list.intersection(&view.area), list);
    assert_eq!(view.bar(Axis::Down).bounds, None, "with no bar to reach it");
    for zoom in [500, 2000, 4000] {
        view.zoom_about(card.origin, zoom);
        let card = view.position(&host(PRINTER)).unwrap();
        let list = listed(&view, NOW).unwrap();
        assert!(
            list.top() >= card.bottom(),
            "nor does a zoom move it: {zoom}"
        );
    }
}

/// Opening a host near the foot of the window brings its list into sight, on
/// a page that did not reach that far too.
#[test]
fn a_list_opened_at_the_edge_of_sight_is_scrolled_to() {
    let mut view = MapView::new((960, 360), Scale::ONE, &instant());
    view.set_map(offering(3, 9));
    let columns = view.columns;
    let printer = at(&view, &host(PRINTER));
    assert!(view.area.contains(printer));
    click(&mut view, printer);
    let list = listed(&view, NOW).unwrap();
    assert_eq!(list.intersection(&view.area), list, "all of it shows");
    assert_eq!(view.columns, columns, "and no card moved to make room");
    let scrolled = view.viewport().scroll();
    assert!(scrolled.1 > 0);
    view.set_map(offering(3, 9));
    assert_eq!(view.viewport().scroll(), scrolled, "a refresh keeps it so");
    view.resize((960, 360));
    assert_eq!(view.viewport().scroll(), scrolled, "as does a resize");
    key(&mut view, NamedKey::Escape);
    render(&mut view, NOW);
    assert_eq!(
        view.next_due_in(NOW, RefreshRate::ASSUMED),
        Some(0),
        "the page is framed again once the list has gone"
    );
    assert!(view.step(NOW));
    assert_eq!(view.next_due_in(NOW, RefreshRate::ASSUMED), None);
}

#[test]
fn a_list_unrolls_over_the_panels_duration_and_then_owes_no_frame() {
    let mut view = quiet(&paced());
    let printer = at(&view, &host(PRINTER));
    click_at(&mut view, printer, NOW);
    let first = view
        .next_due_in(NOW, RefreshRate::ASSUMED)
        .expect("a frame is owed");
    assert!(first <= RefreshRate::ASSUMED.frame_ns());

    let span = unroll_ns();
    let halfway = listed(&view, NOW + span / 2).expect("on its way");
    let landed = listed(&view, NOW + span).unwrap();
    assert!(halfway.height < landed.height);
    assert_eq!(halfway.origin, landed.origin);

    render(&mut view, NOW + span);
    assert_eq!(
        view.next_due_in(NOW + span, RefreshRate::ASSUMED),
        None,
        "the finished frame was drawn, so nothing more is owed"
    );
    assert_eq!(listed(&view, NOW + span * 4), Some(landed), "and it stays");
}

#[test]
fn a_fold_that_interrupts_a_list_reverses_from_where_it_stands() {
    let mut view = quiet(&paced());
    let printer = at(&view, &host(PRINTER));
    click_at(&mut view, printer, NOW);
    let turn = NOW + unroll_ns() / 3;
    let before = listed(&view, turn).expect("part of the way out");
    click_at(&mut view, printer, turn);
    assert!(!view.is_spread(&host(PRINTER)));
    assert_eq!(listed(&view, turn), Some(before));
    let end = turn + unroll_ns();
    render(&mut view, end);
    assert_eq!(listed(&view, end), None, "folded all the way");
}

#[test]
fn reduced_motion_lands_a_list_at_once_and_arms_nothing() {
    let mut view = quiet(&instant());
    let printer = at(&view, &host(PRINTER));
    click(&mut view, printer);
    assert_eq!(view.next_due_in(NOW, RefreshRate::ASSUMED), None);
    assert!(listed(&view, NOW).is_some());
}

#[test]
fn a_list_follows_its_host_across_a_rebuild_and_drops_when_it_goes() {
    let mut view = quiet(&instant());
    let printer = at(&view, &host(PRINTER));
    click(&mut view, printer);
    view.set_map(network(3));
    assert!(view.is_spread(&host(PRINTER)));
    let mut bare = Map::new();
    bare.intern(host(PRINTER), NodeKind::Neighbour, 0).unwrap();
    view.set_map(bare);
    assert!(
        !view.is_spread(&host(PRINTER)),
        "a host with no services keeps no list"
    );
    assert!(!view.steer(&Steer::ShowServices(host(PRINTER)), NOW));
}

#[test]
fn a_host_with_services_wears_their_count_and_one_without_none() {
    let mut view = quiet(&instant());
    let surface = render(&mut view, NOW);
    let accent = Color::from(view.theme.palette().accent).premultiply();
    let counted = |n| {
        let card = view.position(&host(n)).unwrap();
        let end = Rect::new(card.right() - 40, card.top() + 8, 36, card.height - 16);
        pixels(&surface, end).contains(&accent)
    };
    assert!(counted(PRINTER));
    assert!(!counted(3));
}

#[test]
fn a_listed_service_wears_its_hosts_hue() {
    let mut map = network(3);
    let class = Classification {
        device: DeviceClass::Printer,
        device_confidence: 80,
        ..Classification::default()
    };
    map.set_classification(map.id_for(&host(PRINTER)).unwrap(), class, Vec::new());
    let mut view = MapView::new(SIZE, Scale::ONE, &instant());
    view.set_map(map);
    let id = view.map().id_for(&service("Office._ipp._tcp")).unwrap();
    assert_eq!(view.hue(view.map().node(id).unwrap()), BadgeHue::Purple);
}

#[test]
fn a_hosts_system_emblem_is_drawn_on_its_badge() {
    let badge = |os| {
        let mut map = network(3);
        let class = Classification {
            os,
            os_confidence: 60,
            ..Classification::default()
        };
        map.set_classification(map.id_for(&host(3)).unwrap(), class, Vec::new());
        let mut view = MapView::new(SIZE, Scale::ONE, &instant());
        view.set_map(map);
        let surface = render(&mut view, NOW);
        let card = view.position(&host(3)).unwrap();
        pixels(
            &surface,
            Rect::new(card.left() + 2, card.top() + 8, CARD_BADGE, CARD_BADGE + 8),
        )
    };
    let (plain, linux, apple) = (
        badge(OsFamily::Unknown),
        badge(OsFamily::Linux),
        badge(OsFamily::MacOs),
    );
    assert_ne!(plain, linux, "the emblem is drawn");
    assert_ne!(linux, apple, "each family is its own emblem");
}

#[test]
fn a_hosts_tip_names_it_and_what_it_offers() {
    let mut view = quiet(&instant());
    let printer = at(&view, &host(PRINTER));
    move_to(&mut view, printer);
    let (region, line) = view.tip(NOW).expect("a tip");
    assert_eq!(Some(region), view.position(&host(PRINTER)));
    assert_eq!(line, "host2 — 3 services: http (2), ipp");
    let other = at(&view, &host(3));
    move_to(&mut view, other);
    assert_eq!(view.tip(NOW).unwrap().1, "host3");
    move_to(&mut view, BARE);
    assert_eq!(view.tip(NOW), None, "nothing under the pointer");

    click(&mut view, printer);
    let to = row(&view, "Status._http._tcp");
    move_to(&mut view, to);
    assert_eq!(view.tip(NOW).unwrap().1, "Status — http, port 8080");
}

#[test]
fn a_long_offering_keeps_whole_types_within_the_tooltips_bound() {
    let mut view = MapView::new(SIZE, Scale::ONE, &instant());
    view.set_map(offering(1, 24));
    let to = at(&view, &host(PRINTER));
    move_to(&mut view, to);
    let line = view.tip(NOW).unwrap().1;
    assert!(line.len() <= TOOLTIP_TEXT_MAX, "{line}");
    assert!(line.starts_with("host2 — 27 services: "), "{line}");
    let (_, more) = line.rsplit_once(", and ").expect("a count of the rest");
    assert!(more.ends_with(" more"), "{line}");
    assert!(
        tairix_abi::window_ipc::TooltipText::new(&line).is_ok(),
        "the wire carries it"
    );
}

#[test]
fn no_tip_is_offered_while_a_list_moves_or_a_press_is_under_way() {
    let mut view = quiet(&paced());
    let printer = at(&view, &host(PRINTER));
    click_at(&mut view, printer, NOW);
    assert_eq!(view.tip(NOW), None, "something is moving");
    let span = unroll_ns();
    render(&mut view, NOW + span);
    assert!(view.tip(NOW + span).is_some(), "and at rest it has one");
    input(&mut view, &primary(true), NOW + span);
    assert_eq!(view.tip(NOW + span), None, "a press is under way");
}

fn row_labels(menu: &NodeMenu) -> Vec<String> {
    menu.model()
        .rows()
        .filter_map(|(row, _)| match row {
            AppMenuRowView::Item(item) => Some(item.label.to_string()),
            _ => None,
        })
        .collect()
}

fn secondary_press(view: &mut MapView, to: Point) -> Box<NodeMenu> {
    move_to(view, to);
    let pressed = InputEvent::PointerPressed {
        button: PointerButton::Secondary,
    };
    match view.on_input(&pressed, NOW) {
        Reaction::Menu(Ok(menu)) => menu,
        other => panic!("no menu: {other:?}"),
    }
}

#[test]
fn a_secondary_press_asks_for_the_menu_of_what_it_lands_on() {
    let mut view = quiet(&instant());
    let printer = at(&view, &host(PRINTER));
    let menu = secondary_press(&mut view, printer);
    assert_eq!(menu.anchor(), printer);
    assert_eq!(menu.model().title(), "host2");
    assert_eq!(
        row_labels(&menu),
        [
            "Show Services",
            "Copy Address",
            "Copy Name",
            "Fit Map to Window",
            "Actual Size",
            "Probe Settings…"
        ]
    );

    click(&mut view, printer);
    let open = secondary_press(&mut view, printer);
    assert_eq!(row_labels(&open)[0], "Hide Services");
    let bare = secondary_press(&mut view, BARE);
    assert_eq!(bare.model().title(), "Network Map");
    assert!(
        view.is_spread(&host(PRINTER)),
        "asking for a menu changes nothing"
    );
}

#[test]
fn a_menu_reopened_offers_what_its_node_now_holds_until_the_node_goes() {
    let mut view = quiet(&instant());
    let printer = at(&view, &host(PRINTER));
    let menu = secondary_press(&mut view, printer);
    let bare = secondary_press(&mut view, BARE);
    let reopened = |view: &MapView, shown: &NodeMenu| {
        view.reopened(shown)
            .map(|built| built.expect("the rows fit the menu bounds"))
    };
    assert_eq!(
        reopened(&view, &menu).map(|now| *now.model()),
        Some(*menu.model()),
        "nothing moved, so the rows stand"
    );
    assert!(view.steer(&Steer::ShowServices(host(PRINTER)), NOW));
    let now = reopened(&view, &menu).expect("the printer is on the map");
    assert_eq!(
        (now.anchor(), now.subject()),
        (printer, Some(&host(PRINTER)))
    );
    assert_eq!(row_labels(&now)[0], "Hide Services");

    view.set_map(Map::new());
    assert!(reopened(&view, &menu).is_none(), "its node has gone");
    assert_eq!(
        reopened(&view, &bare).map(|now| row_labels(&now)),
        Some(row_labels(&bare)),
        "the map's own menu outlives every node"
    );
}

#[test]
fn what_a_menu_row_asks_is_what_the_view_does() {
    let mut view = quiet(&instant());
    let printer = at(&view, &host(PRINTER));
    let menu = secondary_press(&mut view, printer);
    let command = |label: &str| {
        let (row, _) = menu
            .model()
            .rows()
            .find(|(row, _)| matches!(row, AppMenuRowView::Item(item) if item.label == label))
            .unwrap();
        let AppMenuRowView::Item(item) = row else {
            unreachable!()
        };
        menu.command(item.id).unwrap().clone()
    };
    let Command::Steer(show) = command("Show Services") else {
        panic!("showing is the view's");
    };
    assert!(view.steer(&show, NOW));
    assert!(view.is_spread(&host(PRINTER)));
    assert_eq!(
        command("Copy Address"),
        Command::Copy(String::from("10.0.0.2"))
    );
}

#[test]
fn a_selected_nodes_details_stand_clear_of_it() {
    let mut view = quiet(&instant());
    for n in [PRINTER, 4] {
        let to = at(&view, &host(n));
        click(&mut view, to);
        let card = view.position(&host(n)).unwrap();
        let panel = view.details.as_ref().and_then(|held| held.bounds);
        let panel = panel.expect("the panel has room");
        assert!(panel.intersection(&card).is_empty(), "host{n}");
        assert_eq!(view.area.intersection(&panel), panel);
        click(&mut view, BARE);
    }
}

#[test]
fn the_details_cover_the_page_under_them() {
    let mut view = quiet(&instant());
    let printer = at(&view, &host(PRINTER));
    click(&mut view, printer);
    let panel = view.details.as_ref().unwrap().bounds.unwrap();
    let inside = Point::new(panel.left() + 8, panel.top() + 8);
    move_to(&mut view, inside);
    assert_eq!(view.tip(NOW), None, "no tip for what it hides");
    assert!(!click(&mut view, inside), "a click on it changes nothing");
    assert_eq!(selected(&view), Some(host(PRINTER)));
    let menu = secondary_press(&mut view, inside);
    assert_eq!(
        menu.model().title(),
        "host2",
        "its menu is the node it describes"
    );
    // Nor does a press on it drag the page beneath.
    let mut view = busy();
    let to = at(&view, &host(3));
    click(&mut view, to);
    let panel = view.details.as_ref().unwrap().bounds.unwrap();
    move_to(&mut view, panel.center());
    input(&mut view, &primary(true), NOW);
    let away = Point::new(panel.center().x, panel.center().y - 80);
    assert!(!move_to(&mut view, away));
    assert_eq!(view.viewport().scroll(), (0, 0));
}

/// A device with more to say than the panel holds has the rest scrolled to.
#[test]
fn details_longer_than_the_panel_scroll() {
    let mut map = network(3);
    let id = map.id_for(&host(3)).unwrap();
    for n in 0..14 {
        map.add_addr(id, format!("2001:db8::{n:x}").parse().unwrap());
        map.set_fact(id, &format!("fact {n}"), "stated");
    }
    let mut view = MapView::new((960, 400), Scale::ONE, &instant());
    view.set_map(map);
    let to = at(&view, &host(3));
    click(&mut view, to);
    let bar = view.bar(Axis::Facts).bounds.expect("it has a bar");
    let panel = view.details.as_ref().unwrap().bounds.unwrap();
    assert_eq!(bar.intersection(&panel), bar);
    let before = pixels(&render(&mut view, NOW), panel);

    move_to(&mut view, panel.center());
    let page = view.viewport().scroll();
    let turn = InputEvent::PointerScrolled { dx: 0, dy: 1200 };
    assert!(input(&mut view, &turn, NOW));
    assert_eq!(view.viewport().scroll(), page, "the page stays");
    let model = view.bar(Axis::Facts).control.model();
    assert_eq!(model.offset(), model.range().max_offset());
    assert_ne!(pixels(&render(&mut view, NOW), panel), before);

    let quiet = at(&view, &host(4));
    click(&mut view, quiet);
    assert_eq!(view.bar(Axis::Facts).offset(), 0, "another's start afresh");
}

#[test]
fn the_details_state_a_typed_hardware_address_and_where_a_service_is() {
    let mut map = network(1);
    let printer = map.id_for(&host(PRINTER)).unwrap();
    map.set_mac(printer, [0x02, 0, 0, 0, 0, 7]);
    let stated = |key: &NodeKey, label: &str| {
        let facts = node_facts(map.node(map.id_for(key).unwrap()).unwrap());
        facts
            .iter()
            .find(|fact| fact.label() == label)
            .map(|fact| fact.value().to_string())
    };
    assert_eq!(
        stated(&host(PRINTER), "Hardware address").as_deref(),
        Some("02:00:00:00:00:07 (locally administered)")
    );
    let queue = service("Office._ipp._tcp");
    for (label, value) in [
        ("Service type", "_ipp._tcp"),
        ("Port", "631"),
        ("Host", "printer.local"),
    ] {
        assert_eq!(stated(&queue, label).as_deref(), Some(value));
    }
}

#[test]
fn a_held_scroll_bar_goes_on_stepping_until_it_is_let_go() {
    let mut view = busy();
    let bar = view.bar(Axis::Down);
    let end = bar
        .control
        .part_rect(
            ScrollPart::Increment,
            bar.bounds.unwrap(),
            Scale::ONE,
            &view.theme,
        )
        .unwrap();
    move_to(&mut view, end.center());
    assert!(input(&mut view, &primary(true), NOW));
    let once = view.viewport().scroll().1;
    assert!(once > 0);
    assert_eq!(
        view.next_due_in(NOW, RefreshRate::ASSUMED),
        Some(REPEAT_DELAY_NS)
    );
    assert!(!view.step(NOW), "not yet");
    assert!(view.step(NOW + REPEAT_DELAY_NS));
    assert!(view.viewport().scroll().1 > once);
    input(&mut view, &primary(false), NOW + REPEAT_DELAY_NS);
    assert_eq!(
        view.next_due_in(NOW + REPEAT_DELAY_NS, RefreshRate::ASSUMED),
        None
    );
    assert_eq!(selected(&view), None, "and it was never the page's press");
}

#[test]
fn dragging_a_bars_thumb_scrolls_the_page_with_it() {
    let mut view = busy();
    let bar = view.bar(Axis::Down);
    let thumb = bar
        .control
        .part_rect(
            ScrollPart::Thumb,
            bar.bounds.unwrap(),
            Scale::ONE,
            &view.theme,
        )
        .unwrap();
    move_to(&mut view, thumb.center());
    input(&mut view, &primary(true), NOW);
    // Off the bar and over the page, it is still the bar's.
    assert!(move_to(&mut view, Point::new(300, SIZE.1.cast_signed())));
    let (_, down) = view.viewport().extent();
    assert_eq!(
        view.viewport().scroll().1,
        down - i64::from(view.area.height)
    );
    input(&mut view, &primary(false), NOW);
    let to = Point::new(300, 300);
    assert!(!move_to(&mut view, to), "and not once it is let go");
}

#[test]
fn notices_stand_under_the_page_and_never_over_it() {
    let mut view = busy();
    let area = view.area;
    view.set_notices(Vec::from([String::from("Hosts are not probed.")]));
    assert!(view.area.height < area.height);
    let surface = render(&mut view, NOW);
    let ground = Color::from(view.theme.palette().surface).premultiply();
    let band = Rect::new(
        12,
        view.area.bottom() + 4,
        200,
        view.canvas.height - view.area.height - 5,
    );
    assert!(pixels(&surface, band).iter().any(|pixel| *pixel != ground));

    // However much there is to say, the page keeps most of the window.
    let many = |last: usize| (0..last).map(|n| format!("Notice {n}")).collect();
    view.set_notices(many(90));
    assert!(view.area.height >= view.canvas.height / 2);
    let ninety = render(&mut view, NOW);
    view.set_notices(many(500));
    let foot = Rect::new(0, view.area.bottom(), 400, SIZE.1 - view.area.height);
    assert_ne!(
        pixels(&ninety, foot),
        pixels(&render(&mut view, NOW), foot),
        "how many more there are is said"
    );
    view.set_notices(Vec::new());
    assert_eq!(view.area, area);
}

#[test]
fn a_frame_that_only_moves_a_list_changes_nothing_outside_its_damage() {
    let mut view = quiet(&paced());
    let printer = at(&view, &host(PRINTER));
    click(&mut view, printer);
    let span = unroll_ns();
    let earlier = render(&mut view, NOW + span / 3);
    let damage = view.frame_damage().expect("a moving list has a damage");
    let later = render(&mut view, NOW + 2 * span / 3);
    let points = || (0..SIZE.1).flat_map(|y| (0..SIZE.0).map(move |x| (x, y)));
    let mut changed = 0;
    for (x, y) in points().filter(|&(x, y)| earlier.get(x, y) != later.get(x, y)) {
        changed += 1;
        let spot = Point::new(to_i32(x), to_i32(y));
        assert!(damage.contains(spot), "{spot:?} changed outside {damage:?}");
    }
    assert!(changed > 0, "the frames differ");

    // A frame drawn only inside its damage over the one before it is the
    // whole frame drawn afresh.
    let mut scoped = earlier;
    let (x, y) = damage.surface_origin().unwrap();
    scoped.with_clip(x, y, damage.width, damage.height, |surface| {
        view.render(surface, NOW + 2 * span / 3);
    });
    assert!(points().all(|(x, y)| scoped.get(x, y) == later.get(x, y)));

    render(&mut view, NOW + span);
    assert_eq!(view.frame_damage(), None, "a settled list moves nothing");
}

/// A window too small for anything, and one of no size at all, still draw.
#[test]
fn a_view_of_any_size_draws_without_failing() {
    for size in [(1, 1), (40, 30), (320, 20), (20, 320)] {
        for percent in [25, 100, 800] {
            let density = Scale::from_percent(percent).unwrap();
            let mut view = MapView::new(size, density, &instant());
            view.set_notices(Vec::from([String::from("A notice")]));
            view.set_map(network(30));
            view.steer(&Steer::ShowServices(host(PRINTER)), NOW);
            view.select(Some(host(PRINTER)));
            render(&mut view, NOW);
            view.steer(&Steer::Fit, NOW);
            render(&mut view, NOW);
        }
    }
}
