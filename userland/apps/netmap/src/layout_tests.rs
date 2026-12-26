use super::*;
use alloc::boxed::Box;
use alloc::string::String;
use core::net::{IpAddr, Ipv4Addr};

use crate::model::Classification;

/// A network to lay out: links of hosts, routers and what lies past them.
#[derive(Default)]
struct Net {
    map: Map,
}

fn iface(link: u8) -> InterfaceName {
    let mut name = [0; tairix_abi::net_ipc::IF_NAME_LEN];
    name[..3].copy_from_slice(b"net");
    name[3] = b'0' + link;
    name
}

fn addr(link: u8, host: u16) -> IpAddr {
    let [high, low] = host.to_be_bytes();
    IpAddr::V4(Ipv4Addr::new(10, link, high, low))
}

fn host_key(link: u8, host: u16) -> NodeKey {
    NodeKey::Neighbour {
        iface: iface(link),
        addr: addr(link, host),
    }
}

fn gateway_key(link: u8, host: u16) -> NodeKey {
    NodeKey::Gateway {
        iface: iface(link),
        addr: addr(link, host),
    }
}

fn router_key(link: u8, host: u16) -> NodeKey {
    NodeKey::Router {
        iface: iface(link),
        addr: addr(link, host),
    }
}

fn network_key(link: u8, network: u8) -> NodeKey {
    NodeKey::Subnet {
        iface: iface(link),
        network: IpAddr::V4(Ipv4Addr::new(172, 16, network, 0)),
        prefix: 24,
    }
}

impl Net {
    fn new() -> Self {
        let mut net = Self::default();
        net.map
            .intern(NodeKey::LocalHost, NodeKind::LocalHost, 0)
            .unwrap();
        net
    }

    fn id(&self, key: &NodeKey) -> NodeId {
        self.map.id_for(key).unwrap()
    }

    /// A link with `networks` networks on it.
    fn link(mut self, link: u8, networks: u8) -> Self {
        let interface = self
            .map
            .intern(NodeKey::Interface(iface(link)), NodeKind::Interface, 0)
            .unwrap();
        let local = self.id(&NodeKey::LocalHost);
        self.map.link(local, interface, EdgeKind::Hosts);
        for network in 0..networks {
            let key = network_key(link, network);
            let id = self.map.intern(key, NodeKind::Subnet, 0).unwrap();
            self.map.link(interface, id, EdgeKind::OnLink);
        }
        self
    }

    fn hosts(mut self, link: u8, device: DeviceClass, hosts: core::ops::Range<u16>) -> Self {
        for host in hosts {
            let id = self
                .map
                .intern(host_key(link, host), NodeKind::Neighbour, 0)
                .unwrap();
            let class = Classification {
                device,
                device_confidence: 80,
                ..Classification::default()
            };
            self.map.set_classification(id, class, Vec::new());
        }
        self
    }

    fn gateway(mut self, link: u8, host: u16) -> Self {
        let gateway = self
            .map
            .intern(gateway_key(link, host), NodeKind::Gateway, 0)
            .unwrap();
        let beyond = self
            .map
            .intern(NodeKey::Beyond, NodeKind::Beyond, 0)
            .unwrap();
        self.map.link(gateway, beyond, EdgeKind::Default);
        self
    }

    /// `networks` routed through the router or gateway `key`.
    fn routed(mut self, link: u8, key: NodeKey, networks: core::ops::Range<u8>) -> Self {
        let kind = match key {
            NodeKey::Gateway { .. } => NodeKind::Gateway,
            _ => NodeKind::Router,
        };
        let router = self.map.intern(key, kind, 0).unwrap();
        for network in networks {
            let id = self
                .map
                .intern(network_key(link, network), NodeKind::Subnet, 0)
                .unwrap();
            self.map.link(router, id, EdgeKind::Routes);
        }
        self
    }

    fn lay(&self, columns: usize) -> Layout {
        Arrangement::of(&self.map).lay(columns)
    }

    fn place(&self, layout: &Layout, key: &NodeKey) -> Rect {
        layout.place(self.id(key)).expect("it has a place").rect
    }
}

/// Networks of every shape the layout meets, from a machine with no link to a
/// crowded one with several links, routers and routed networks.
fn shapes() -> Vec<Net> {
    use DeviceClass::{Desktop, Iot, Nas, Printer, Unknown};
    Vec::from([
        Net::new(),
        Net::new().link(0, 0),
        Net::new().link(0, 3).gateway(0, 1),
        Net::new()
            .link(0, 8)
            .gateway(0, 1)
            .hosts(0, Desktop, 10..13)
            .hosts(0, Printer, 20..21)
            .hosts(0, Unknown, 30..41),
        Net::new()
            .link(0, 1)
            .routed(0, router_key(0, 2), 100..101)
            .routed(0, router_key(0, 3), 101..130)
            .routed(0, gateway_key(0, 1), 130..134)
            .gateway(0, 1)
            .hosts(0, Iot, 10..300)
            .hosts(0, Nas, 300..303)
            .link(1, 2)
            .gateway(1, 1)
            .gateway(1, 2)
            .hosts(1, Unknown, 10..15)
            .link(2, 1)
            .routed(2, router_key(2, 9), 200..202),
        Net::new()
            .link(0, 2)
            .gateway(0, 1)
            .gateway(0, 2)
            .gateway(0, 3)
            .routed(0, gateway_key(0, 2), 100..110),
    ])
}

const WIDTHS: [usize; 6] = [1, 2, 3, 4, 7, 20];

fn page(layout: &Layout) -> Rect {
    Rect::new(0, 0, layout.size.0, layout.size.1)
}

fn within(inner: Rect, outer: Rect) -> bool {
    inner.intersection(&outer) == inner
}

#[test]
fn no_two_nodes_overlap_and_each_is_whole_on_the_page() {
    for (shape, net) in shapes().iter().enumerate() {
        for columns in WIDTHS {
            let layout = net.lay(columns);
            let places: Vec<Rect> = layout.places().map(|(_, place)| place.rect).collect();
            assert_eq!(
                places.len(),
                net.map.nodes().len(),
                "every node has a place"
            );
            for (index, rect) in places.iter().enumerate() {
                assert!(
                    within(*rect, page(&layout)),
                    "shape {shape} at {columns}: {rect:?} leaves the page"
                );
                assert!(
                    places[index + 1..]
                        .iter()
                        .all(|other| rect.intersection(other).is_empty()),
                    "shape {shape} at {columns}: {rect:?} is overlapped"
                );
            }
        }
    }
}

#[test]
fn panels_never_overlap_and_a_title_covers_no_node() {
    for (shape, net) in shapes().iter().enumerate() {
        for columns in WIDTHS {
            let layout = net.lay(columns);
            for (index, panel) in layout.panels.iter().enumerate() {
                assert!(within(panel.rect, page(&layout)));
                assert!(
                    layout.panels[index + 1..]
                        .iter()
                        .all(|other| panel.rect.intersection(&other.rect).is_empty()),
                    "shape {shape} at {columns}"
                );
            }
            for heading in &layout.headings {
                assert!(
                    layout
                        .places()
                        .all(|(_, place)| place.rect.intersection(&heading.rect).is_empty()),
                    "shape {shape} at {columns}: {heading:?}"
                );
                assert!(layout
                    .panels
                    .iter()
                    .any(|panel| within(heading.rect, panel.rect)));
            }
        }
    }
}

/// The legs of a line, each as the thin rectangle it covers.
fn legs(line: &Line) -> Vec<Rect> {
    line.points
        .windows(2)
        .map(|ends| {
            let (from, to) = (ends[0], ends[1]);
            assert!(
                from.x == to.x || from.y == to.y,
                "a line bends only at right angles: {line:?}"
            );
            Rect::new(
                from.x.min(to.x),
                from.y.min(to.y),
                from.x.abs_diff(to.x) + 1,
                from.y.abs_diff(to.y) + 1,
            )
        })
        .collect()
}

/// A line may touch the cards at its ends and run behind a header's networks
/// and routers, which are drawn over it. It crosses no host, and no panel but
/// those it joins.
#[test]
fn no_line_crosses_a_host_or_a_panel_it_does_not_join() {
    for (shape, net) in shapes().iter().enumerate() {
        for columns in WIDTHS {
            let layout = net.lay(columns);
            let hosts: Vec<Rect> = layout
                .places()
                .filter(|(id, _)| net.map.node(*id).unwrap().kind == NodeKind::Neighbour)
                .map(|(_, place)| place.rect)
                .collect();
            for line in &layout.lines {
                let (first, last) = (line.points[0], *line.points.last().unwrap());
                for leg in legs(line) {
                    assert!(within(leg, page(&layout).outset(1)));
                    assert!(
                        hosts.iter().all(|host| host.intersection(&leg).is_empty()),
                        "shape {shape} at {columns}: {line:?} crosses a host"
                    );
                    for panel in &layout.panels {
                        let joins = panel.rect.outset(1).contains(first)
                            || panel.rect.outset(1).contains(last);
                        assert!(
                            joins || panel.rect.intersection(&leg).is_empty(),
                            "shape {shape} at {columns}: {line:?} crosses {panel:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn a_page_measures_what_it_lays_out() {
    for net in shapes() {
        let arrangement = Arrangement::of(&net.map);
        for columns in WIDTHS {
            let layout = arrangement.lay(columns);
            assert_eq!(arrangement.size(columns), layout.size);
            let foot = layout.panels.iter().map(|panel| panel.rect.bottom()).max();
            if let Some(foot) = foot {
                assert_eq!(foot + MARGIN, to_i32(layout.size.1), "no slack below");
            }
        }
    }
    assert_eq!(Arrangement::default().size(4), (0, 0), "nothing is no page");
}

#[test]
fn a_busier_network_is_a_longer_page_and_never_a_denser_one() {
    let few = Net::new().link(0, 1).hosts(0, DeviceClass::Unknown, 1..9);
    let many = Net::new().link(0, 1).hosts(0, DeviceClass::Unknown, 1..201);
    let (few, many) = (few.lay(4), many.lay(4));
    assert_eq!(few.size.0, many.size.0);
    assert!(many.size.1 > few.size.1);
    for layout in [&few, &many] {
        assert!(layout
            .places()
            .filter(|(_, place)| place.form == Form::Card)
            .all(|(_, place)| (place.rect.width, place.rect.height) == (CARD_WIDTH, CARD_HEIGHT)));
    }
}

#[test]
fn the_page_is_the_same_whatever_order_the_network_was_found_in() {
    use DeviceClass::{Desktop, Printer};
    let keyed = |net: &Net| -> Vec<(NodeKey, Place)> {
        let layout = net.lay(4);
        let mut keyed: Vec<_> = layout
            .places()
            .map(|(id, place)| (net.map.node(id).unwrap().key.clone(), place))
            .collect();
        keyed.sort_by(|a, b| a.0.cmp(&b.0));
        keyed
    };
    let first = Net::new()
        .link(0, 2)
        .gateway(0, 1)
        .hosts(0, Desktop, 5..9)
        .hosts(0, Printer, 20..22);
    let second = Net::new()
        .hosts(0, Printer, 21..22)
        .hosts(0, Printer, 20..21)
        .gateway(0, 1)
        .hosts(0, Desktop, 7..9)
        .hosts(0, Desktop, 5..7)
        .link(0, 2);
    assert_eq!(keyed(&first), keyed(&second));
}

#[test]
fn hosts_stand_in_titled_groups_of_what_they_are() {
    use DeviceClass::{Laptop, Nas, Printer, Server, Unknown};
    let net = Net::new()
        .link(0, 1)
        .hosts(0, Unknown, 1..8)
        .hosts(0, Printer, 10..11)
        .hosts(0, Laptop, 20..22)
        .hosts(0, Server, 30..31)
        .hosts(0, Nas, 31..32);
    let layout = net.lay(4);
    let titles: Vec<Title> = layout
        .headings
        .iter()
        .map(|heading| heading.title)
        .collect();
    assert_eq!(
        titles,
        [
            Title::Group(Group::Servers, 2),
            Title::Group(Group::Computers, 2),
            Title::Group(Group::Printers, 1),
            Title::Group(Group::Unidentified, 7),
        ]
    );
    let line = |index: usize| layout.headings[index].rect.top();
    assert_eq!(line(0), line(1), "two that fit side by side share a band");
    assert!(line(2) > line(1), "a third with no room starts another");
    assert!(line(3) > line(2), "a long one has a band to itself");
    for (hosts, index) in [(30..32, 0), (20..22, 1), (10..11, 2), (1..8, 3)] {
        for host in hosts {
            let card = net.place(&layout, &host_key(0, host));
            assert!(card.top() >= layout.headings[index].rect.bottom());
        }
    }
}

#[test]
fn a_link_reads_from_this_machine_through_its_router_to_what_lies_beyond() {
    let net = Net::new()
        .link(0, 3)
        .gateway(0, 1)
        .hosts(0, DeviceClass::Desktop, 10..12);
    let layout = net.lay(4);
    let machine = net.place(&layout, &NodeKey::LocalHost);
    let interface = net.place(&layout, &NodeKey::Interface(iface(0)));
    let network = net.place(&layout, &network_key(0, 0));
    let gateway = net.place(&layout, &gateway_key(0, 1));
    let beyond = net.place(&layout, &NodeKey::Beyond);
    let host = net.place(&layout, &host_key(0, 10));

    assert_eq!(machine.left(), interface.left());
    assert!(machine.bottom() < interface.top());
    assert!(interface.right() < network.left() && network.right() < gateway.left());
    assert_eq!(gateway.top(), interface.top());
    assert_eq!(beyond.left(), gateway.left(), "straight over its gateway");
    assert!(beyond.bottom() < gateway.top());
    assert!(host.top() > gateway.bottom());

    let to = |key: &NodeKey| {
        let id = net.id(key);
        layout
            .lines
            .iter()
            .filter(|line| line.to == id)
            .map(|line| line.points.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        to(&NodeKey::Beyond),
        [Vec::from([
            Point::new(gateway.center().x, gateway.top()),
            Point::new(gateway.center().x, beyond.bottom()),
        ])]
    );
    assert_eq!(to(&NodeKey::Interface(iface(0))).len(), 1);
}

#[test]
fn the_networks_through_a_router_stand_over_it_joined_to_it() {
    let net = Net::new()
        .link(0, 1)
        .routed(0, router_key(0, 2), 100..107)
        .gateway(0, 1);
    let layout = net.lay(5);
    let router = net.place(&layout, &router_key(0, 2));
    let gateway = net.place(&layout, &gateway_key(0, 1));
    assert!(router.right() < gateway.left(), "gateways come last");
    let through = layout
        .headings
        .iter()
        .find(|heading| heading.title == Title::Through(net.id(&router_key(0, 2))))
        .expect("they are titled by their router");
    let holds = layout
        .panels
        .iter()
        .find(|panel| within(through.rect, panel.rect))
        .unwrap();
    assert!(holds.rect.bottom() < router.top());
    for network in 100..107 {
        let chip = net.place(&layout, &network_key(0, network));
        assert!(within(chip, holds.rect), "network {network}");
    }
    let line = layout
        .lines
        .iter()
        .find(|line| line.to == net.id(&network_key(0, 100)))
        .expect("and joined to it");
    assert_eq!(line.points[0], Point::new(router.center().x, router.top()));
    let end = *line.points.last().unwrap();
    assert_eq!(end.y, holds.rect.bottom());
    assert!((holds.rect.left()..holds.rect.right()).contains(&end.x));
}

/// A network this machine is on is its own, though a route also names it.
#[test]
fn a_network_both_attached_and_routed_is_the_links_own() {
    let net = Net::new().link(0, 1).routed(0, router_key(0, 2), 0..2);
    let layout = net.lay(4);
    let interface = net.place(&layout, &NodeKey::Interface(iface(0)));
    let own = net.place(&layout, &network_key(0, 0));
    let routed = net.place(&layout, &network_key(0, 1));
    assert!(own.top() >= interface.top());
    assert!(routed.bottom() < interface.top());
}

#[test]
fn every_link_is_joined_to_this_machine_and_every_gateway_to_beyond() {
    let net = Net::new()
        .link(0, 1)
        .gateway(0, 1)
        .gateway(0, 2)
        .link(1, 1)
        .gateway(1, 1);
    let layout = net.lay(5);
    let ends = |key: &NodeKey| {
        let id = net.id(key);
        let mut starts: Vec<Point> = layout
            .lines
            .iter()
            .filter(|line| line.to == id)
            .map(|line| line.points[0])
            .collect();
        starts.sort_by_key(|at| (at.y, at.x));
        starts
    };
    let top = |key: &NodeKey| {
        let card = net.place(&layout, key);
        Point::new(card.center().x, card.top())
    };
    assert_eq!(
        ends(&NodeKey::Beyond),
        [
            top(&gateway_key(0, 1)),
            top(&gateway_key(0, 2)),
            top(&gateway_key(1, 1))
        ]
    );
    let machine = net.place(&layout, &NodeKey::LocalHost);
    for link in [0, 1] {
        let [start] = ends(&NodeKey::Interface(iface(link)))[..] else {
            panic!("link {link} is joined once");
        };
        assert!(machine.outset(1).contains(start), "link {link}");
    }
}

#[test]
fn a_service_is_folded_into_its_host_and_takes_no_place() {
    let mut net = Net::new().link(0, 1).hosts(0, DeviceClass::Printer, 2..4);
    let bare = net.lay(4);
    let host = net.id(&host_key(0, 2));
    for service in 0..12 {
        let key = NodeKey::Service {
            host: Box::new(host_key(0, 2)),
            name: alloc::format!("svc{service}._http._tcp"),
        };
        let id = net.map.intern(key, NodeKind::Service, 0).unwrap();
        net.map.link(host, id, EdgeKind::Serves);
    }
    let busy = net.lay(4);
    assert_eq!(bare.size, busy.size);
    assert!(
        bare.places().eq(busy.places()),
        "twelve services move no host"
    );
}

#[test]
fn a_node_on_no_link_still_has_a_place() {
    let mut net = Net::new().link(0, 1).hosts(0, DeviceClass::Desktop, 2..4);
    for key in [
        NodeKey::RemoteHost(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9))),
        NodeKey::Switch(String::from("core")),
        NodeKey::Beyond,
    ] {
        let kind = match key {
            NodeKey::RemoteHost(_) => NodeKind::RemoteHost,
            NodeKey::Switch(_) => NodeKind::Switch,
            _ => NodeKind::Beyond,
        };
        net.map.intern(key, kind, 0).unwrap();
    }
    let layout = net.lay(3);
    assert_eq!(layout.places().count(), net.map.nodes().len());
    assert!(layout
        .headings
        .iter()
        .any(|heading| heading.title == Title::Elsewhere));
    assert_eq!(layout.size, Arrangement::of(&net.map).size(3));
}

#[test]
fn a_page_is_as_wide_as_the_window_holds_or_as_it_needs() {
    let net = Net::new().link(0, 1).hosts(0, DeviceClass::Unknown, 1..60);
    let arrangement = Arrangement::of(&net.map);
    for width in [600, 960, 1280, 2560] {
        let columns = arrangement.columns_across(width);
        assert!(arrangement.size(columns).0 <= width);
        assert!(arrangement.size(columns + 1).0 > width, "room for another");
    }
    assert_eq!(arrangement.columns_across(10), LEAST_COLUMNS);
    // A header is never broken up: a link's routers stand in one row.
    let routers = (0..9).fold(Net::new().link(0, 1), |net, router| {
        net.gateway(0, router + 1)
    });
    assert_eq!(Arrangement::of(&routers.map).columns_across(10), 10);
}

#[test]
fn a_page_fitted_whole_is_as_wide_as_shows_it_largest() {
    let net = Net::new().link(0, 1).hosts(0, DeviceClass::Unknown, 1..200);
    let arrangement = Arrangement::of(&net.map);
    let (width, height) = (1280, 800);
    let shown = |columns| {
        let (wide, tall) = arrangement.size(columns);
        (u64::from(width) * 1000 / u64::from(wide)).min(u64::from(height) * 1000 / u64::from(tall))
    };
    let chosen = arrangement.columns_within(width, height);
    for columns in LEAST_COLUMNS..=MOST_COLUMNS {
        assert!(shown(columns) <= shown(chosen), "{columns} beats {chosen}");
    }
    assert!(chosen > arrangement.columns_across(width));
}
