use super::*;
use alloc::vec::Vec;
use core::net::{IpAddr, Ipv4Addr};

use tairix_abi::net_ipc::IF_NAME_LEN;

use crate::model::{Classification, Map, NodeKey};

const IFACE: [u8; IF_NAME_LEN] = [0; IF_NAME_LEN];
const ADDR: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));

fn look_of(key: NodeKey, kind: NodeKind, device: DeviceClass) -> Look {
    let mut map = Map::new();
    let id = map.intern(key, kind, 0).unwrap();
    let class = Classification {
        device,
        device_confidence: 50,
        ..Classification::default()
    };
    map.set_classification(id, class, Vec::new());
    node_look(map.node(id).unwrap())
}

fn host_look(device: DeviceClass) -> Look {
    let key = NodeKey::Neighbour {
        iface: IFACE,
        addr: ADDR,
    };
    look_of(key, NodeKind::Neighbour, device)
}

#[test]
fn a_node_wears_the_glyph_and_hue_of_what_it_is() {
    for (class, glyph, hue) in [
        (
            DeviceClass::Unknown,
            IconKind::DeviceUnknown,
            BadgeHue::Grey,
        ),
        (DeviceClass::Printer, IconKind::Printer, BadgeHue::Purple),
        (DeviceClass::Phone, IconKind::Phone, BadgeHue::Green),
        (DeviceClass::Nas, IconKind::Nas, BadgeHue::Teal),
        (DeviceClass::Iot, IconKind::IotDevice, BadgeHue::Pink),
        (DeviceClass::Server, IconKind::Server, BadgeHue::Graphite),
        (DeviceClass::Laptop, IconKind::Laptop, BadgeHue::Blue),
    ] {
        assert_eq!(host_look(class), Look { glyph, hue }, "{class:?}");
    }
    let gateway = NodeKey::Gateway {
        iface: IFACE,
        addr: ADDR,
    };
    assert_eq!(
        look_of(gateway, NodeKind::Gateway, DeviceClass::Unknown),
        Look {
            glyph: IconKind::Router,
            hue: BadgeHue::Orange
        },
        "a gateway nothing has identified is still a router"
    );
}

#[test]
fn a_wireless_link_is_drawn_as_one() {
    let mut map = Map::new();
    let id = map
        .intern(NodeKey::Interface(IFACE), NodeKind::Interface, 0)
        .unwrap();
    let glyph = |map: &Map| node_look(map.node(id).unwrap()).glyph;
    assert_eq!(glyph(&map), IconKind::Ethernet);
    map.set_fact(id, LINK_FACT, NetIfKind::Wireless.name());
    assert_eq!(glyph(&map), IconKind::WiFi);
}

#[test]
fn a_family_with_an_emblem_is_marked_with_it() {
    assert_eq!(os_emblem(OsFamily::Linux), Some(IconKind::OsLinux));
    assert_eq!(os_emblem(OsFamily::Android), Some(IconKind::OsAndroid));
    assert_eq!(os_emblem(OsFamily::Windows), Some(IconKind::OsWindows));
    assert_eq!(os_emblem(OsFamily::MacOs), Some(IconKind::OsApple));
    assert_eq!(os_emblem(OsFamily::Ios), Some(IconKind::OsApple));
    for none in [OsFamily::Unknown, OsFamily::Tairix, OsFamily::NetworkOs] {
        assert_eq!(os_emblem(none), None, "{none:?}");
    }
}
