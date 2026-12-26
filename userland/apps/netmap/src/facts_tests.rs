use super::*;
use core::net::Ipv4Addr;

use tairix_abi::net_ipc::IF_NAME_LEN;

use crate::model::{Classification, Map, NodeId, NodeKey};

const IFACE: [u8; IF_NAME_LEN] = [0; IF_NAME_LEN];
const ADDR: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 7));

/// A map holding one node of `kind`, named `label`, and its id.
fn one(key: NodeKey, kind: NodeKind, label: &str) -> (Map, NodeId) {
    let mut map = Map::new();
    let id = map.intern(key, kind, 0).unwrap();
    map.set_label(id, label);
    (map, id)
}

fn host(label: &str) -> (Map, NodeId) {
    let key = NodeKey::Neighbour {
        iface: IFACE,
        addr: ADDR,
    };
    let (mut map, id) = one(key, NodeKind::Neighbour, label);
    map.add_addr(id, ADDR);
    map.set_mac(id, [2, 0, 0, 0, 0, 7]);
    (map, id)
}

fn lines(map: &Map, id: NodeId) -> Vec<String> {
    card_lines(map.node(id).unwrap())
}

#[test]
fn a_named_hosts_card_says_where_it_is_and_who_made_it() {
    let (mut map, id) = host("printer.local");
    assert_eq!(lines(&map, id), ["10.0.0.7", "02:00:00:00:00:07"]);
    map.set_classification(
        id,
        Classification {
            device: DeviceClass::Printer,
            device_confidence: 80,
            ..Classification::default()
        },
        Vec::new(),
    );
    assert_eq!(lines(&map, id), ["10.0.0.7", "Printer"]);
    map.set_fact(id, "vendor", "Brother industries, LTD.");
    assert_eq!(lines(&map, id), ["10.0.0.7", "Brother industries, LTD."]);
}

#[test]
fn an_unnamed_hosts_card_never_repeats_its_address() {
    let (mut map, id) = host("10.0.0.7");
    map.set_fact(id, "vendor", "Espressif Inc.");
    assert_eq!(lines(&map, id), ["Espressif Inc.", "02:00:00:00:00:07"]);
}

#[test]
fn an_interfaces_card_says_its_address_and_the_state_of_its_link() {
    let (mut map, id) = one(NodeKey::Interface(IFACE), NodeKind::Interface, "wlan0");
    assert_eq!(lines(&map, id), ["No address"]);
    map.add_addr(id, ADDR);
    map.set_fact(id, LINK_FACT, NetIfKind::Wireless.name());
    assert_eq!(lines(&map, id), ["10.0.0.7", "Wi-Fi"]);
    map.set_liveness(id, Liveness::Unreachable);
    assert_eq!(lines(&map, id), ["10.0.0.7", "Link down"]);
}

#[test]
fn a_gateways_card_says_that_it_is_one() {
    let key = NodeKey::Gateway {
        iface: IFACE,
        addr: ADDR,
    };
    let (mut map, id) = one(key, NodeKind::Gateway, "10.0.0.7");
    map.add_addr(id, ADDR);
    assert_eq!(lines(&map, id), ["Default gateway"]);
    map.set_label(id, "router.home");
    assert_eq!(lines(&map, id), ["Default gateway", "10.0.0.7"]);
}

#[test]
fn every_kind_of_node_fits_its_card() {
    for (key, kind) in [
        (NodeKey::LocalHost, NodeKind::LocalHost),
        (NodeKey::Beyond, NodeKind::Beyond),
        (NodeKey::RemoteHost(ADDR), NodeKind::RemoteHost),
        (NodeKey::Switch(String::from("s")), NodeKind::Switch),
    ] {
        let (mut map, id) = one(key, kind, "named");
        map.add_addr(id, ADDR);
        map.set_mac(id, [2, 0, 0, 0, 0, 7]);
        map.set_fact(id, "vendor", "Someone");
        let lines = lines(&map, id);
        assert!(
            (1..=CARD_LINES).contains(&lines.len()),
            "{kind:?}: {lines:?}"
        );
    }
}

#[test]
fn each_piece_of_evidence_is_stated_with_what_it_suggested() {
    let (mut map, id) = host("nas.local");
    let evidence = Vec::from([
        Evidence {
            seen: Seen::OpenPort(445),
            device: Some((DeviceClass::Nas, 20)),
            os: Some((OsFamily::Windows, 20)),
        },
        Evidence {
            seen: Seen::ReplyTtl(64),
            device: None,
            os: None,
        },
    ]);
    map.set_classification(id, Classification::default(), evidence);
    let facts = node_facts(map.node(id).unwrap());
    let stated: Vec<_> = facts
        .iter()
        .rev()
        .take(2)
        .map(|fact| (fact.label(), fact.value()))
        .collect();
    assert_eq!(
        stated,
        [
            ("Replied with hop limit 64", ""),
            ("Has port 445 open", "Network storage, Windows"),
        ]
    );
}
