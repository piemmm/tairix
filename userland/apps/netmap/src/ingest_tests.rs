use super::*;
use alloc::vec::Vec;

use tairix_abi::net_ipc::{
    NetAddrFamily, NetAddrState, NetIfAddr, NetIfKind, NetInterfaceFactsRecord,
    NetInterfaceStateRecord, NetNeighborRecord, NetNeighborState, NetRouteOrigin, NetRouteRecord,
    IF_NAME_LEN,
};

use crate::model::{EdgeKind, NodeKey, NodeKind};

fn name(text: &str) -> [u8; IF_NAME_LEN] {
    let mut out = [0u8; IF_NAME_LEN];
    out[..text.len()].copy_from_slice(text.as_bytes());
    out
}

fn v4(a: u8, b: u8, c: u8, d: u8) -> NetIfAddr {
    let mut addr = [0u8; 16];
    addr[..4].copy_from_slice(&[a, b, c, d]);
    NetIfAddr {
        family: NetAddrFamily::V4,
        prefix: 24,
        state: NetAddrState::Preferred,
        addr,
        temporary: false,
    }
}

fn state_with(
    name_bytes: [u8; IF_NAME_LEN],
    up: bool,
    addrs: &[NetIfAddr],
) -> NetInterfaceStateRecord {
    let mut slots = [NetInterfaceStateRecord::EMPTY_ADDR; 8];
    slots[..addrs.len()].copy_from_slice(addrs);
    NetInterfaceStateRecord {
        name: name_bytes,
        kind: tairix_abi::net_ipc::NetIfKind::Ethernet,
        link_up: up,
        addr_count: u8::try_from(addrs.len()).expect("few addresses"),
        addrs: slots,
        discovery: tairix_abi::net_ipc::DiscoveryPosture::Browse,
    }
}

fn facts(name_bytes: [u8; IF_NAME_LEN]) -> NetInterfaceFactsRecord {
    NetInterfaceFactsRecord {
        name: name_bytes,
        kind: NetIfKind::Ethernet,
        mac: [0x02, 0x11, 0x22, 0x33, 0x44, 0x55],
        mtu: 1500,
        offloads: 0,
        rx_queues: 1,
    }
}

#[test]
fn one_interface_projects_host_interface_and_subnet() {
    let eth0 = name("eth0");
    let mut inv = Inventory::new();
    inv.observe_interface_facts(facts(eth0));
    inv.observe_interface_state(state_with(eth0, true, &[v4(192, 168, 1, 50)]));

    let map = inv.build(42);
    assert_eq!(map.nodes().len(), 3);
    assert_eq!(map.edges().len(), 2);

    let iface = map.id_for(&NodeKey::Interface(eth0)).unwrap();
    assert_eq!(map.node(iface).unwrap().label, "eth0");
    assert_eq!(map.node(iface).unwrap().kind, NodeKind::Interface);

    assert_eq!(
        map.node(iface).unwrap().mac,
        Some([0x02, 0x11, 0x22, 0x33, 0x44, 0x55])
    );
    let facts = &map.node(iface).unwrap().facts;
    assert!(facts.iter().any(|(k, v)| k == "mtu" && v == "1500"));

    let subnet = map
        .nodes()
        .iter()
        .find(|n| n.kind == NodeKind::Subnet)
        .unwrap();
    assert_eq!(subnet.label, "192.168.1.0/24");

    let has_onlink = map
        .edges()
        .iter()
        .any(|e| e.from == iface && e.to == subnet.id && e.kind == EdgeKind::OnLink);
    assert!(has_onlink);
}

#[test]
fn the_loopback_interface_is_not_mapped() {
    let lo = name("lo");
    let mut inv = Inventory::new();
    inv.observe_interface_facts(NetInterfaceFactsRecord {
        kind: NetIfKind::Loopback,
        ..facts(lo)
    });
    inv.observe_interface_state(NetInterfaceStateRecord {
        kind: NetIfKind::Loopback,
        ..state_with(lo, true, &[v4(127, 0, 0, 1)])
    });
    assert!(inv.interfaces().is_empty());
    let map = inv.build(42);
    assert!(map.id_for(&NodeKey::Interface(lo)).is_none());
    assert!(map.nodes().iter().all(|n| n.kind != NodeKind::Subnet));
}

#[test]
fn build_is_deterministic() {
    let eth0 = name("eth0");
    let wlan0 = name("wlan0");
    let mut inv = Inventory::new();
    inv.observe_interface_facts(facts(eth0));
    inv.observe_interface_state(state_with(eth0, true, &[v4(10, 0, 0, 2)]));
    inv.observe_interface_state(state_with(wlan0, false, &[v4(10, 0, 1, 2)]));

    let fingerprint = |map: &Map| -> Vec<(NodeKind, alloc::string::String)> {
        let mut rows: Vec<_> = map
            .nodes()
            .iter()
            .map(|n| (n.kind, n.label.clone()))
            .collect();
        rows.sort();
        rows
    };
    assert_eq!(fingerprint(&inv.build(1)), fingerprint(&inv.build(2)));
}

#[test]
fn ipv6_subnet_network_is_masked() {
    let eth0 = name("eth0");
    let mut addr = [0u8; 16];
    addr[0] = 0xfe;
    addr[1] = 0x80;
    addr[15] = 0x01;
    let v6 = NetIfAddr {
        family: NetAddrFamily::V6,
        prefix: 64,
        state: NetAddrState::Preferred,
        addr,
        temporary: false,
    };
    let mut inv = Inventory::new();
    inv.observe_interface_state(state_with(eth0, true, &[v6]));

    let map = inv.build(0);
    let subnet = map
        .nodes()
        .iter()
        .find(|n| n.kind == NodeKind::Subnet)
        .unwrap();
    assert_eq!(subnet.label, "fe80::/64");
}

#[test]
fn an_interface_down_is_unreachable() {
    let eth0 = name("eth0");
    let mut inv = Inventory::new();
    inv.observe_interface_state(state_with(eth0, false, &[]));
    let map = inv.build(0);
    let iface = map.id_for(&NodeKey::Interface(eth0)).unwrap();
    assert_eq!(
        map.node(iface).unwrap().liveness,
        crate::model::Liveness::Unreachable
    );
}

fn v4_bytes(a: u8, b: u8, c: u8, d: u8) -> [u8; 16] {
    let mut out = [0u8; 16];
    out[..4].copy_from_slice(&[a, b, c, d]);
    out
}

fn neighbor(iface: [u8; IF_NAME_LEN], addr: [u8; 16], mac: Option<[u8; 6]>) -> NetNeighborRecord {
    NetNeighborRecord {
        interface: iface,
        family: NetAddrFamily::V4,
        state: if mac.is_some() {
            NetNeighborState::Reachable
        } else {
            NetNeighborState::Incomplete
        },
        addr,
        mac,
    }
}

fn route(
    iface: [u8; IF_NAME_LEN],
    dest: [u8; 16],
    prefix: u8,
    next_hop: Option<[u8; 16]>,
) -> NetRouteRecord {
    NetRouteRecord {
        interface: iface,
        family: NetAddrFamily::V4,
        prefix,
        origin: NetRouteOrigin::Static,
        dest,
        next_hop,
    }
}

fn lan() -> (Inventory, [u8; IF_NAME_LEN]) {
    let eth0 = name("eth0");
    let mut inv = Inventory::new();
    inv.observe_interface_state(state_with(eth0, true, &[v4(192, 168, 1, 50)]));
    (inv, eth0)
}

fn edge(map: &Map, from: &NodeKey, to: &NodeKey, kind: EdgeKind) -> bool {
    let (Some(from), Some(to)) = (map.id_for(from), map.id_for(to)) else {
        return false;
    };
    map.edges()
        .iter()
        .any(|e| e.from == from && e.to == to && e.kind == kind)
}

fn host_key(iface: InterfaceName, addr: IpAddr) -> NodeKey {
    NodeKey::Neighbour { iface, addr }
}

fn ip4(a: u8, b: u8, c: u8, d: u8) -> core::net::IpAddr {
    core::net::IpAddr::V4(core::net::Ipv4Addr::new(a, b, c, d))
}

#[test]
fn a_neighbour_hangs_off_the_subnet_it_is_in_with_its_mac() {
    let (mut inv, eth0) = lan();
    inv.replace_neighbors(alloc::vec![neighbor(
        eth0,
        v4_bytes(192, 168, 1, 7),
        Some([2, 0, 0, 0, 0, 7])
    )]);
    let map = inv.build(0);

    let subnet = NodeKey::Subnet {
        iface: eth0,
        network: ip4(192, 168, 1, 0),
        prefix: 24,
    };
    let host = host_key(eth0, ip4(192, 168, 1, 7));
    assert!(edge(&map, &subnet, &host, EdgeKind::OnLink));
    let node = map.node(map.id_for(&host).unwrap()).unwrap();
    assert_eq!(node.label, "192.168.1.7");
    assert_eq!(node.mac, Some([2, 0, 0, 0, 0, 7]));
    assert_eq!(node.liveness, crate::model::Liveness::Reachable);
}

#[test]
fn a_neighbours_maker_is_named_and_counts_toward_what_it_is() {
    let (mut inv, eth0) = lan();
    let brother = [0x00, 0x80, 0x77, 0x01, 0x02, 0x03];
    let private = [0x02, 0x80, 0x77, 0x01, 0x02, 0x04];
    inv.replace_neighbors(alloc::vec![
        neighbor(eth0, v4_bytes(192, 168, 1, 20), Some(brother)),
        neighbor(eth0, v4_bytes(192, 168, 1, 21), Some(private)),
    ]);
    inv.replace_vendors(BTreeMap::from([(
        0x00_80_77,
        String::from("Brother industries, LTD."),
    )]));
    let map = inv.build(0);

    let printer = map
        .node(map.id_for(&host_key(eth0, ip4(192, 168, 1, 20))).unwrap())
        .unwrap();
    assert!(printer
        .facts
        .iter()
        .any(|(k, v)| k == "vendor" && v == "Brother industries, LTD."));
    assert_eq!(
        printer.classification.device,
        crate::model::DeviceClass::Printer
    );
    assert_eq!(
        printer.evidence[0].seen,
        crate::infer::Seen::Vendor(String::from("Brother industries, LTD."))
    );

    let other = map
        .node(map.id_for(&host_key(eth0, ip4(192, 168, 1, 21))).unwrap())
        .unwrap();
    assert!(
        other.facts.iter().all(|(k, _)| k != "vendor"),
        "an address its owner chose names no maker"
    );
    assert_eq!(
        other.classification,
        crate::model::Classification::default()
    );
}

#[test]
fn only_an_address_its_maker_assigned_has_an_identifier() {
    assert_eq!(assigned_oui([0x00, 0x1b, 0x63, 1, 2, 3]), Some(0x00_1b_63));
    assert_eq!(
        assigned_oui([0x02, 0x1b, 0x63, 1, 2, 3]),
        None,
        "locally administered"
    );
    assert_eq!(
        assigned_oui([0x01, 0x00, 0x5e, 0, 0, 1]),
        None,
        "a group address"
    );
}

#[test]
fn a_neighbour_outside_every_subnet_hangs_off_its_interface() {
    let (mut inv, eth0) = lan();
    inv.replace_neighbors(alloc::vec![neighbor(
        eth0,
        v4_bytes(10, 9, 9, 9),
        Some([2, 0, 0, 0, 0, 9])
    )]);
    let map = inv.build(0);
    assert!(edge(
        &map,
        &NodeKey::Interface(eth0),
        &host_key(eth0, ip4(10, 9, 9, 9)),
        EdgeKind::OnLink
    ));
}

#[test]
fn the_gateway_is_one_node_with_its_neighbour_mac_and_leads_beyond() {
    let (mut inv, eth0) = lan();
    let gateway = v4_bytes(192, 168, 1, 1);
    inv.replace_routes(alloc::vec![route(eth0, [0u8; 16], 0, Some(gateway))]);
    inv.replace_neighbors(alloc::vec![neighbor(
        eth0,
        gateway,
        Some([2, 0, 0, 0, 0, 1])
    )]);
    let map = inv.build(0);

    let key = NodeKey::Gateway {
        iface: eth0,
        addr: ip4(192, 168, 1, 1),
    };
    let gw = map.node(map.id_for(&key).unwrap()).unwrap();
    assert_eq!(
        map.id_for(&host_key(eth0, ip4(192, 168, 1, 1))),
        Some(gw.id),
        "its neighbour entry is the same machine"
    );
    assert_eq!(gw.kind, NodeKind::Gateway);
    assert_eq!(gw.classification.device, crate::model::DeviceClass::Router);
    assert_eq!(gw.evidence[0].seen, crate::infer::Seen::Gateway);
    assert!(
        gw.mac.is_some(),
        "its neighbour entry gives the gateway its MAC"
    );
    assert!(edge(
        &map,
        &NodeKey::Interface(eth0),
        &key,
        EdgeKind::Default
    ));
    assert!(edge(&map, &key, &NodeKey::Beyond, EdgeKind::Default));
    assert!(edge(
        &map,
        &NodeKey::Subnet {
            iface: eth0,
            network: ip4(192, 168, 1, 0),
            prefix: 24,
        },
        &key,
        EdgeKind::OnLink
    ));
}

#[test]
fn a_named_route_draws_its_router_and_the_network_behind_it() {
    let (mut inv, eth0) = lan();
    inv.replace_routes(alloc::vec![route(
        eth0,
        v4_bytes(10, 20, 0, 0),
        16,
        Some(v4_bytes(192, 168, 1, 254))
    )]);
    let map = inv.build(0);
    let router = NodeKey::Router {
        iface: eth0,
        addr: ip4(192, 168, 1, 254),
    };
    let remote = NodeKey::Subnet {
        iface: eth0,
        network: ip4(10, 20, 0, 0),
        prefix: 16,
    };
    assert!(edge(
        &map,
        &NodeKey::Interface(eth0),
        &router,
        EdgeKind::Routes
    ));
    assert!(edge(&map, &router, &remote, EdgeKind::Routes));
    assert_eq!(
        map.node(map.id_for(&remote).unwrap()).unwrap().label,
        "10.20.0.0/16"
    );
}

#[test]
fn a_hop_carrying_the_default_and_a_named_route_is_drawn_as_the_gateway() {
    let (mut inv, eth0) = lan();
    let hop = v4_bytes(192, 168, 1, 1);
    // The named route arrives first; the projection still makes it the gateway.
    inv.replace_routes(alloc::vec![
        route(eth0, v4_bytes(10, 0, 0, 0), 8, Some(hop)),
        route(eth0, [0u8; 16], 0, Some(hop)),
    ]);
    let map = inv.build(0);
    assert!(map
        .id_for(&NodeKey::Router {
            iface: eth0,
            addr: ip4(192, 168, 1, 1)
        })
        .is_none());
    let gateway = NodeKey::Gateway {
        iface: eth0,
        addr: ip4(192, 168, 1, 1),
    };
    assert!(edge(
        &map,
        &gateway,
        &NodeKey::Subnet {
            iface: eth0,
            network: ip4(10, 0, 0, 0),
            prefix: 8,
        },
        EdgeKind::Routes
    ));
}

#[test]
fn an_on_link_route_adds_its_subnet_once() {
    let (mut inv, eth0) = lan();
    inv.replace_routes(alloc::vec![
        route(eth0, v4_bytes(192, 168, 1, 0), 24, None),
        route(eth0, v4_bytes(172, 16, 0, 0), 12, None),
    ]);
    let map = inv.build(0);
    let subnets = map
        .nodes()
        .iter()
        .filter(|n| n.kind == NodeKind::Subnet)
        .count();
    assert_eq!(subnets, 2);
}

fn printer_at(eth0: [u8; IF_NAME_LEN], addresses: Vec<core::net::IpAddr>) -> AdvertisedService {
    AdvertisedService {
        instance: String::from("Office Printer"),
        service: String::from("_ipp._tcp"),
        interface: eth0,
        port: 631,
        host: String::from("printer.local"),
        addresses,
        text: Vec::from([String::from("txtvers=1"), String::from("rp=ipp/print")]),
    }
}

/// The printer's service, offered by `host`.
fn service_key(host: NodeKey) -> NodeKey {
    NodeKey::Service {
        host: Box::new(host),
        name: String::from("Office Printer._ipp._tcp"),
    }
}

#[test]
fn a_service_hangs_off_the_neighbour_it_is_advertised_at() {
    let (mut inv, eth0) = lan();
    inv.replace_neighbors(Vec::from([neighbor(
        eth0,
        v4_bytes(192, 168, 1, 20),
        Some([2, 0, 0, 0, 0, 0x20]),
    )]));
    inv.replace_services(Vec::from([printer_at(
        eth0,
        Vec::from([ip4(192, 168, 1, 20)]),
    )]));
    let map = inv.build(1);
    let host = host_key(eth0, ip4(192, 168, 1, 20));
    let key = service_key(host.clone());
    assert!(edge(&map, &host, &key, EdgeKind::Serves));
    let service = map.node(map.id_for(&key).unwrap()).unwrap();
    assert_eq!(service.kind, NodeKind::Service);
    assert_eq!(service.label, "Office Printer");
    assert_eq!(service.liveness, Liveness::Advertised);
    assert_eq!(
        service.endpoint,
        Some(crate::model::Endpoint {
            service_type: String::from("_ipp._tcp"),
            port: 631,
            host: String::from("printer.local"),
            text: Vec::from([String::from("txtvers=1"), String::from("rp=ipp/print")]),
        })
    );
    assert_eq!(service.addrs, [ip4(192, 168, 1, 20)], "reached at its host");
}

#[test]
fn a_host_only_discovery_knows_is_drawn_on_its_subnet() {
    let (mut inv, eth0) = lan();
    inv.replace_services(Vec::from([printer_at(
        eth0,
        Vec::from([ip4(192, 168, 1, 30)]),
    )]));
    let mut names = BTreeMap::new();
    names.insert(ip4(192, 168, 1, 30), String::from("printer.local"));
    inv.replace_segment_names(names);
    let map = inv.build(1);
    let host = host_key(eth0, ip4(192, 168, 1, 30));
    let subnet = NodeKey::Subnet {
        iface: eth0,
        network: ip4(192, 168, 1, 0),
        prefix: 24,
    };
    assert!(edge(&map, &subnet, &host, EdgeKind::OnLink));
    assert!(edge(
        &map,
        &host,
        &service_key(host.clone()),
        EdgeKind::Serves
    ));
    let node = map.node(map.id_for(&host).unwrap()).unwrap();
    assert_eq!(node.label, "printer.local");
    assert_eq!(node.liveness, Liveness::Advertised);
}

#[test]
fn a_service_whose_host_is_not_yet_looked_up_waits_under_its_interface() {
    let (mut inv, eth0) = lan();
    inv.replace_services(Vec::from([printer_at(eth0, Vec::new())]));
    let map = inv.build(1);
    assert!(edge(
        &map,
        &NodeKey::Interface(eth0),
        &service_key(NodeKey::Interface(eth0)),
        EdgeKind::Serves
    ));
}

#[test]
fn this_machines_own_service_is_its_own() {
    let (mut inv, eth0) = lan();
    inv.replace_services(Vec::from([printer_at(
        eth0,
        Vec::from([ip4(192, 168, 1, 50)]),
    )]));
    let map = inv.build(1);
    assert!(edge(
        &map,
        &NodeKey::LocalHost,
        &service_key(NodeKey::LocalHost),
        EdgeKind::Serves
    ));
}

#[test]
fn a_host_is_named_by_dns_before_by_the_segment_and_by_either_before_its_address() {
    let (mut inv, eth0) = lan();
    let named = ip4(192, 168, 1, 21);
    let local_only = ip4(192, 168, 1, 22);
    let bare = ip4(192, 168, 1, 23);
    inv.replace_neighbors(
        [21, 22, 23]
            .map(|last| {
                neighbor(
                    eth0,
                    v4_bytes(192, 168, 1, last),
                    Some([2, 0, 0, 0, 0, last]),
                )
            })
            .into(),
    );
    let mut segment = BTreeMap::new();
    segment.insert(named, String::from("nas.local"));
    segment.insert(local_only, String::from("tv.local"));
    inv.replace_segment_names(segment);
    inv.record_dns_name(named, Some(String::from("nas.example.org")));
    inv.record_dns_name(bare, None);
    let map = inv.build(1);
    let label = |addr| {
        map.node(map.id_for(&host_key(eth0, addr)).unwrap())
            .unwrap()
            .label
            .clone()
    };
    assert_eq!(label(named), "nas.example.org");
    assert_eq!(label(local_only), "tv.local");
    assert_eq!(label(bare), "192.168.1.23");
    let facts = &map
        .node(map.id_for(&host_key(eth0, named)).unwrap())
        .unwrap()
        .facts;
    assert!(facts
        .iter()
        .any(|(k, v)| k == "local name" && v == "nas.local"));
}

#[test]
fn only_routable_unnamed_hosts_await_reverse_dns() {
    let (mut inv, eth0) = lan();
    let mut link = neighbor(eth0, [0; 16], Some([2, 0, 0, 0, 0, 0x22]));
    link.family = NetAddrFamily::V6;
    link.addr = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x22];
    inv.replace_neighbors(Vec::from([
        neighbor(eth0, v4_bytes(192, 168, 1, 21), Some([2, 0, 0, 0, 0, 0x21])),
        neighbor(eth0, v4_bytes(192, 168, 1, 22), Some([2, 0, 0, 0, 0, 0x22])),
        link,
    ]));
    inv.record_dns_name(ip4(192, 168, 1, 22), None);
    assert_eq!(
        inv.unnamed_hosts().collect::<Vec<_>>(),
        [ip4(192, 168, 1, 21)],
        "a host already answered is not asked again"
    );
    let link_local: Vec<_> = inv.link_local_hosts().into_iter().collect();
    assert_eq!(link_local.len(), 1);
    assert!(is_link_local_address(link_local[0]));
}

fn target(interface: InterfaceName, addr: IpAddr) -> Target {
    Target { addr, interface }
}

fn node_at(map: &Map, addr: IpAddr) -> Option<&crate::model::Node> {
    map.id_for(&host_key(name("eth0"), addr))
        .and_then(|id| map.node(id))
}

/// A sweep leaves an unresolved cache entry for every address nothing holds:
/// none of them is a host to draw, to name, or to probe because of it.
#[test]
fn an_address_the_cache_never_resolved_is_no_host() {
    let (mut inv, eth0) = lan();
    let mut link = neighbor(eth0, [0; 16], None);
    link.family = NetAddrFamily::V6;
    link.addr = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x22];
    inv.replace_neighbors(alloc::vec![
        neighbor(eth0, v4_bytes(192, 168, 1, 21), None),
        link,
    ]);
    let map = inv.build(0);
    assert!(map.nodes().iter().all(|n| n.kind != NodeKind::Neighbour));
    assert_eq!(inv.unnamed_hosts().count(), 0);
    assert!(inv.link_local_hosts().is_empty());
    assert!(inv.survey().named.is_empty());
}

/// A router the routing table names is drawn whether or not the cache has
/// resolved it, and says which.
#[test]
fn an_unresolved_router_is_still_the_router() {
    let (mut inv, eth0) = lan();
    inv.replace_routes(alloc::vec![route(
        eth0,
        [0; 16],
        0,
        Some(v4_bytes(192, 168, 1, 1)),
    )]);
    inv.replace_neighbors(alloc::vec![neighbor(eth0, v4_bytes(192, 168, 1, 1), None)]);
    let map = inv.build(0);
    let gateway = map
        .id_for(&NodeKey::Gateway {
            iface: eth0,
            addr: ip4(192, 168, 1, 1),
        })
        .and_then(|id| map.node(id))
        .expect("the gateway is drawn");
    assert!(gateway
        .facts
        .iter()
        .any(|(k, v)| k == "neighbor" && v == NetNeighborState::Incomplete.name()));
}

#[test]
fn the_survey_is_the_working_links_and_the_hosts_named_on_them() {
    let (mut inv, eth0) = lan();
    let wlan0 = name("wlan0");
    inv.observe_interface_state(state_with(wlan0, false, &[v4(10, 9, 0, 4)]));
    inv.replace_routes(alloc::vec![
        route(eth0, [0; 16], 0, Some(v4_bytes(192, 168, 1, 1))),
        route(eth0, v4_bytes(172, 16, 0, 0), 24, None),
        route(wlan0, v4_bytes(10, 9, 0, 0), 24, None),
    ]);
    inv.replace_neighbors(alloc::vec![neighbor(
        eth0,
        v4_bytes(192, 168, 1, 7),
        Some([2, 0, 0, 0, 0, 7])
    )]);
    inv.replace_services(alloc::vec![printer_at(
        eth0,
        alloc::vec![ip4(192, 168, 1, 40)]
    )]);
    let survey = inv.survey();
    assert_eq!(
        survey.local,
        [ip4(192, 168, 1, 50), ip4(10, 9, 0, 4)].into(),
        "an address on a link that is down is still this machine's"
    );
    assert_eq!(
        survey.attached,
        [ip4(192, 168, 1, 0), ip4(172, 16, 0, 0)]
            .map(|network| Attachment {
                interface: eth0,
                network,
                prefix: 24
            })
            .into(),
        "a link that is down reaches nothing"
    );
    assert_eq!(
        survey.named,
        [
            ip4(192, 168, 1, 1),
            ip4(192, 168, 1, 7),
            ip4(192, 168, 1, 40)
        ]
        .map(|addr| target(eth0, addr))
        .into()
    );
}

#[test]
fn what_probing_found_of_a_host_is_shown_and_weighed() {
    let (mut inv, eth0) = lan();
    let host = ip4(192, 168, 1, 7);
    inv.replace_neighbors(alloc::vec![neighbor(
        eth0,
        v4_bytes(192, 168, 1, 7),
        Some([2, 0, 0, 0, 0, 7])
    )]);
    let target = target(eth0, host);
    assert!(inv.record_finding(Finding::Answered {
        target,
        hop_limit: Some(64)
    }));
    for port in [9100, 80] {
        assert!(inv.record_finding(Finding::Port {
            target,
            port,
            open: true
        }));
    }
    assert!(!inv.record_finding(Finding::Port {
        target,
        port: 22,
        open: false
    }));

    let map = inv.build(0);
    let node = node_at(&map, host).expect("the host is drawn");
    assert_eq!(node.liveness, Liveness::Reachable);
    let shows = |key: &str, value: &str| node.facts.iter().any(|(k, v)| k == key && v == value);
    assert!(shows("reply TTL", "64"));
    assert!(shows("open ports", "80, 9100"));
    assert_eq!(node.classification.device, DeviceClass::Printer);
}

/// A sweep finds hosts nothing else named, and the neighbour cache may let go
/// of one before the map next reads it.
#[test]
fn a_host_only_a_probe_found_is_drawn_on_its_subnet_and_named() {
    let (mut inv, eth0) = lan();
    let host = ip4(192, 168, 1, 7);
    inv.record_finding(Finding::Answered {
        target: target(eth0, host),
        hop_limit: Some(64),
    });
    let map = inv.build(0);
    assert_eq!(
        node_at(&map, host).map(|node| node.liveness),
        Some(Liveness::Reachable)
    );
    let subnet = NodeKey::Subnet {
        iface: eth0,
        network: ip4(192, 168, 1, 0),
        prefix: 24,
    };
    assert!(edge(&map, &subnet, &host_key(eth0, host), EdgeKind::OnLink));
    assert_eq!(inv.unnamed_hosts().collect::<Vec<_>>(), [host]);
}

#[test]
fn a_sweep_draws_nothing_for_the_addresses_that_kept_silent() {
    let (mut inv, eth0) = lan();
    for last in 1..=40 {
        inv.record_finding(Finding::Silent {
            target: target(eth0, ip4(192, 168, 1, last)),
        });
    }
    let map = inv.build(0);
    assert!(map.nodes().iter().all(|n| n.kind != NodeKind::Neighbour));
    assert_eq!(inv.unnamed_hosts().count(), 0);
}

/// Silence condemns only a host nothing else vouches for: one that resolves is
/// up and filters the echo.
#[test]
fn silence_makes_unreachable_only_a_host_that_does_not_resolve() {
    let (mut inv, eth0) = lan();
    let mut stale = neighbor(eth0, v4_bytes(192, 168, 1, 7), Some([2, 0, 0, 0, 0, 7]));
    stale.state = NetNeighborState::Stale;
    inv.replace_neighbors(alloc::vec![stale]);
    inv.replace_routes(alloc::vec![route(
        eth0,
        [0; 16],
        0,
        Some(v4_bytes(192, 168, 1, 1)),
    )]);
    for last in [1, 7] {
        inv.record_finding(Finding::Silent {
            target: target(eth0, ip4(192, 168, 1, last)),
        });
    }
    let map = inv.build(0);
    assert_eq!(
        node_at(&map, ip4(192, 168, 1, 7)).map(|node| node.liveness),
        Some(Liveness::Unknown)
    );
    let gateway = map
        .id_for(&NodeKey::Gateway {
            iface: eth0,
            addr: ip4(192, 168, 1, 1),
        })
        .and_then(|id| map.node(id))
        .expect("the gateway is drawn");
    assert_eq!(gateway.liveness, Liveness::Unreachable);
}

#[test]
fn a_host_found_over_a_link_goes_when_the_link_does() {
    let (mut inv, eth0) = lan();
    let host = ip4(192, 168, 1, 7);
    inv.record_finding(Finding::Answered {
        target: target(eth0, host),
        hop_limit: Some(64),
    });
    let survey = inv.survey();
    inv.forget_unreached(&survey);
    assert!(node_at(&inv.build(0), host).is_some());

    inv.observe_interface_state(state_with(eth0, false, &[v4(192, 168, 1, 50)]));
    let survey = inv.survey();
    inv.forget_unreached(&survey);
    assert!(node_at(&inv.build(0), host).is_none());
}

const DEVICE: [u8; 6] = [0x00, 0x80, 0x77, 0, 0, 0x20];

fn ip6(text: &str) -> IpAddr {
    text.parse().expect("an address")
}

/// A neighbour-cache entry for `addr`, of either family.
fn neighbour_at(
    iface: InterfaceName,
    addr: IpAddr,
    state: NetNeighborState,
    mac: [u8; 6],
) -> NetNeighborRecord {
    let (family, bytes) = tairix_abi::net_ipc::address_parts(addr);
    NetNeighborRecord {
        interface: iface,
        family,
        state,
        addr: bytes,
        mac: Some(mac),
    }
}

fn hosts(map: &Map) -> Vec<&crate::model::Node> {
    map.nodes()
        .iter()
        .filter(|node| node.kind == NodeKind::Neighbour)
        .collect()
}

/// A machine holds an address of each family, and often several of the second:
/// it is drawn once, known by the one an administrator would use.
#[test]
fn the_addresses_at_one_hardware_address_are_one_device() {
    let (mut inv, eth0) = lan();
    let v4 = ip4(192, 168, 1, 20);
    let (link, global) = (ip6("fe80::20"), ip6("2001:db8::20"));
    inv.replace_neighbors(Vec::from([
        neighbour_at(eth0, link, NetNeighborState::Stale, DEVICE),
        neighbour_at(eth0, global, NetNeighborState::Reachable, DEVICE),
        neighbour_at(eth0, v4, NetNeighborState::Stale, DEVICE),
    ]));
    inv.record_dns_name(global, Some(String::from("printer.example.org")));
    let map = inv.build(0);
    let [device] = hosts(&map)[..] else {
        panic!("one device: {:?}", hosts(&map));
    };
    assert_eq!(device.key, host_key(eth0, v4));
    assert_eq!(device.addrs, [v4, global, link]);
    assert_eq!(device.mac, Some(DEVICE));
    assert_eq!(
        device.label, "printer.example.org",
        "a name for any of its addresses is its name"
    );
    assert!(
        device
            .facts
            .iter()
            .any(|(k, v)| k == "neighbor" && v == NetNeighborState::Reachable.name()),
        "its best-confirmed address speaks for it: {:?}",
        device.facts
    );
    for addr in [v4, global, link] {
        assert_eq!(node_at(&map, addr).map(|node| node.id), Some(device.id));
    }
}

#[test]
fn a_device_with_no_ipv4_address_is_known_by_its_lasting_one() {
    let (mut inv, eth0) = lan();
    let (link, global) = (ip6("fe80::20"), ip6("2001:db8::20"));
    inv.replace_neighbors(
        [link, global]
            .map(|addr| neighbour_at(eth0, addr, NetNeighborState::Stale, DEVICE))
            .into(),
    );
    let map = inv.build(0);
    let [device] = hosts(&map)[..] else {
        panic!("one device: {:?}", hosts(&map));
    };
    assert_eq!(device.key, host_key(eth0, link), "it never changes");
    assert_eq!(device.label, "2001:db8::20", "but this one is reached");
}

/// A repeater answers for every machine behind it at its own hardware
/// address, so two IPv4 addresses there are two machines.
#[test]
fn two_ipv4_addresses_at_one_hardware_address_stay_two_hosts() {
    let (mut inv, eth0) = lan();
    let behind = [ip4(192, 168, 1, 20), ip4(192, 168, 1, 21), ip6("fe80::20")];
    inv.replace_neighbors(
        behind
            .map(|addr| neighbour_at(eth0, addr, NetNeighborState::Stale, DEVICE))
            .into(),
    );
    let map = inv.build(0);
    assert_eq!(hosts(&map).len(), 3, "{:?}", hosts(&map));
}

#[test]
fn a_router_known_by_both_families_is_one_gateway() {
    let (mut inv, eth0) = lan();
    let (v4, link) = (ip4(192, 168, 1, 1), ip6("fe80::1"));
    let (_, hop) = tairix_abi::net_ipc::address_parts(link);
    let mut advertised = route(eth0, [0; 16], 0, Some(hop));
    advertised.family = NetAddrFamily::V6;
    inv.replace_routes(Vec::from([
        advertised,
        route(eth0, [0; 16], 0, Some(v4_bytes(192, 168, 1, 1))),
    ]));
    inv.replace_neighbors(
        [link, v4]
            .map(|addr| neighbour_at(eth0, addr, NetNeighborState::Reachable, DEVICE))
            .into(),
    );
    let map = inv.build(0);
    let gateways: Vec<_> = map
        .nodes()
        .iter()
        .filter(|node| node.kind == NodeKind::Gateway)
        .collect();
    let [gateway] = gateways[..] else {
        panic!("one gateway: {gateways:?}");
    };
    assert_eq!(
        gateway.key,
        NodeKey::Gateway {
            iface: eth0,
            addr: v4
        }
    );
    assert_eq!(gateway.addrs, [v4, link]);
    assert!(hosts(&map).is_empty(), "and it is no host beside itself");
}

/// Each link has a machine of its own at a link-local address, whatever the
/// other links hold there.
#[test]
fn one_link_local_address_on_two_links_is_two_hosts() {
    let (mut inv, eth0) = lan();
    let wlan0 = name("wlan0");
    inv.observe_interface_state(state_with(wlan0, true, &[v4(10, 9, 0, 4)]));
    let shared = ip6("fe80::1");
    let other = [0x00, 0x1b, 0x63, 0, 0, 9];
    inv.replace_neighbors(Vec::from([
        neighbour_at(eth0, shared, NetNeighborState::Stale, DEVICE),
        neighbour_at(wlan0, shared, NetNeighborState::Stale, other),
    ]));
    inv.record_finding(Finding::Answered {
        target: target(wlan0, shared),
        hop_limit: Some(255),
    });
    let map = inv.build(0);
    let at = |link| {
        map.node(map.id_for(&host_key(link, shared)).unwrap())
            .unwrap()
    };
    assert_eq!((at(eth0).mac, at(wlan0).mac), (Some(DEVICE), Some(other)));
    assert_eq!(
        (at(eth0).liveness, at(wlan0).liveness),
        (Liveness::Unknown, Liveness::Reachable),
        "what answered on one link says nothing of the other"
    );
}

/// The cache drops entries as it fills, one address at a time.
#[test]
fn a_device_stays_one_when_the_cache_lets_go_of_an_address_that_answered() {
    let (mut inv, eth0) = lan();
    let (v4, link) = (ip4(192, 168, 1, 20), ip6("fe80::20"));
    inv.replace_neighbors(
        [v4, link]
            .map(|addr| neighbour_at(eth0, addr, NetNeighborState::Reachable, DEVICE))
            .into(),
    );
    inv.record_finding(Finding::Answered {
        target: target(eth0, v4),
        hop_limit: Some(64),
    });
    inv.replace_neighbors(Vec::from([neighbour_at(
        eth0,
        link,
        NetNeighborState::Reachable,
        DEVICE,
    )]));
    let map = inv.build(0);
    let [device] = hosts(&map)[..] else {
        panic!("one device: {:?}", hosts(&map));
    };
    assert_eq!(device.addrs, [v4, link]);

    // Nothing vouches for the address any more, so nothing is kept of it.
    inv.record_finding(Finding::Silent {
        target: target(eth0, v4),
    });
    inv.replace_neighbors(Vec::new());
    assert!(hosts(&inv.build(0)).is_empty());
    assert!(inv.hardware.is_empty());
}

/// A machine on one network twice sees its own other address there.
#[test]
fn this_machines_own_address_on_another_link_is_no_neighbour() {
    let (mut inv, eth0) = lan();
    let wlan0 = name("wlan0");
    inv.observe_interface_state(state_with(wlan0, true, &[v4(192, 168, 1, 51)]));
    inv.replace_neighbors(Vec::from([neighbour_at(
        eth0,
        ip4(192, 168, 1, 51),
        NetNeighborState::Reachable,
        DEVICE,
    )]));
    assert!(hosts(&inv.build(0)).is_empty());
}

#[test]
fn one_instance_offered_by_two_hosts_is_a_service_of_each() {
    let (mut inv, eth0) = lan();
    let (first, second) = (ip4(192, 168, 1, 20), ip4(192, 168, 1, 21));
    inv.replace_services(Vec::from([
        printer_at(eth0, Vec::from([first])),
        printer_at(eth0, Vec::from([second])),
    ]));
    let map = inv.build(0);
    for addr in [first, second] {
        let host = host_key(eth0, addr);
        assert!(edge(
            &map,
            &host,
            &service_key(host.clone()),
            EdgeKind::Serves
        ));
    }
}
