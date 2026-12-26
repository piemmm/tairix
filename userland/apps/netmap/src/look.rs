//! How a node is drawn: the glyph and hue that say what it is, and the emblem
//! that says what it runs.

use tairix_abi::net_ipc::NetIfKind;
use tairix_icon::{BadgeHue, IconKind};

use crate::model::{DeviceClass, Node, NodeKind, OsFamily, LINK_FACT};

/// How a node is drawn: its glyph, and the hue of the plate it stands on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    /// The glyph.
    pub glyph: IconKind,
    /// The plate's hue, which the lines leading to the node wear too.
    pub hue: BadgeHue,
}

/// How a node is drawn: what it is when that is fixed, else what passive
/// inference made of it. Computers are blue, servers graphite, the routers and
/// switches traffic passes through orange, interfaces and the air sky,
/// networks indigo, printers purple, storage teal, phones green, connected
/// devices pink, and what nothing has identified grey. A service is drawn as
/// what it is shared from; [`MapView`](crate::MapView) gives it its host's hue.
#[must_use]
pub fn node_look(node: &Node) -> Look {
    let (glyph, hue) = match node.kind {
        NodeKind::LocalHost => (IconKind::Computer, BadgeHue::Blue),
        NodeKind::Interface => {
            let wireless = node.fact(LINK_FACT) == Some(NetIfKind::Wireless.name());
            let glyph = if wireless {
                IconKind::WiFi
            } else {
                IconKind::Ethernet
            };
            (glyph, BadgeHue::Sky)
        }
        NodeKind::Subnet => (IconKind::Subnet, BadgeHue::Indigo),
        NodeKind::Service => (IconKind::Sharing, BadgeHue::Grey),
        NodeKind::Switch => (IconKind::NetworkSwitch, BadgeHue::Orange),
        NodeKind::AccessPoint => (IconKind::WiFi, BadgeHue::Sky),
        NodeKind::Beyond => (IconKind::Networking, BadgeHue::Indigo),
        NodeKind::Neighbour | NodeKind::RemoteHost | NodeKind::Router | NodeKind::Gateway => {
            match node.classification.device {
                DeviceClass::Unknown => match node.kind {
                    NodeKind::Router | NodeKind::Gateway => (IconKind::Router, BadgeHue::Orange),
                    _ => (IconKind::DeviceUnknown, BadgeHue::Grey),
                },
                DeviceClass::LocalHost | DeviceClass::Desktop => {
                    (IconKind::Computer, BadgeHue::Blue)
                }
                DeviceClass::Laptop => (IconKind::Laptop, BadgeHue::Blue),
                DeviceClass::Server => (IconKind::Server, BadgeHue::Graphite),
                DeviceClass::Router => (IconKind::Router, BadgeHue::Orange),
                DeviceClass::Switch => (IconKind::NetworkSwitch, BadgeHue::Orange),
                DeviceClass::AccessPoint => (IconKind::WiFi, BadgeHue::Sky),
                DeviceClass::Printer => (IconKind::Printer, BadgeHue::Purple),
                DeviceClass::Phone => (IconKind::Phone, BadgeHue::Green),
                DeviceClass::Nas => (IconKind::Nas, BadgeHue::Teal),
                DeviceClass::Iot => (IconKind::IotDevice, BadgeHue::Pink),
            }
        }
    };
    Look { glyph, hue }
}

/// The emblem a host's inferred operating system is marked with, for a
/// family that has one: a router's or switch's own glyph already says what
/// it runs, and this machine is labelled as itself.
#[must_use]
pub fn os_emblem(os: OsFamily) -> Option<IconKind> {
    match os {
        OsFamily::Linux => Some(IconKind::OsLinux),
        OsFamily::Android => Some(IconKind::OsAndroid),
        OsFamily::Windows => Some(IconKind::OsWindows),
        OsFamily::MacOs | OsFamily::Ios => Some(IconKind::OsApple),
        OsFamily::Unknown | OsFamily::Tairix | OsFamily::NetworkOs => None,
    }
}

#[cfg(test)]
#[path = "look_tests.rs"]
mod tests;
