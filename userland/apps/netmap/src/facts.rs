//! What the map says of a node in words: the lines on its card, and
//! everything its details panel states.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::net::IpAddr;

use tairix_abi::net_ipc::{address_parts, NetIfKind};
use tairix_controls::Fact;
use tairix_procinfo::{render_ip, render_mac};
use tairix_util::join::join_within;

use crate::infer::{Evidence, Seen};
use crate::ingest::assigned_oui;
use crate::model::{DeviceClass, Endpoint, Liveness, Node, NodeKind, OsFamily, LINK_FACT};

/// Lines under a node's name on its card.
pub(crate) const CARD_LINES: usize = 2;

/// An address in the one text spelling every surface prints.
pub(crate) fn spell(addr: IpAddr) -> String {
    let (family, bytes) = address_parts(addr);
    render_ip(family, &bytes)
}

/// The lines under a node's name on its card, those that say the most of it
/// first, and none that repeats its name.
pub(crate) fn card_lines(node: &Node) -> Vec<String> {
    let address = node
        .addrs
        .first()
        .map(|addr| spell(*addr))
        .filter(|address| *address != node.label);
    let mut lines = Vec::new();
    match node.kind {
        NodeKind::LocalHost => lines.push(String::from(os_name(OsFamily::Tairix))),
        NodeKind::Interface => {
            lines.push(address.unwrap_or_else(|| String::from("No address")));
            let link = if node.liveness == Liveness::Unreachable {
                Some("Link down")
            } else {
                node.fact(LINK_FACT).map(link_name)
            };
            lines.extend(link.map(String::from));
        }
        NodeKind::Beyond => lines.push(String::from("Via the default gateway")),
        NodeKind::Subnet | NodeKind::Service => {}
        NodeKind::Router | NodeKind::Gateway => {
            lines.push(String::from(kind_name(node.kind)));
            lines.extend(address);
        }
        NodeKind::Neighbour | NodeKind::Switch | NodeKind::AccessPoint | NodeKind::RemoteHost => {
            let class = node.classification.device;
            let guessed = (class != DeviceClass::Unknown).then(|| class_name(class));
            lines.extend(address);
            lines.extend(node.fact("vendor").or(guessed).map(String::from));
            lines.extend(node.mac.map(render_mac));
        }
    }
    lines.truncate(CARD_LINES);
    lines
}

/// The line under a service's name: what it is, and where.
pub(crate) fn service_line(endpoint: &Endpoint) -> String {
    format!("{}, port {}", endpoint.short_type(), endpoint.port)
}

/// A link's kind, as the interface's facts name it, for a reader.
fn link_name(kind: &str) -> &str {
    [
        (NetIfKind::Ethernet, "Ethernet"),
        (NetIfKind::Wireless, "Wi-Fi"),
        (NetIfKind::Bond, "Bonded links"),
    ]
    .into_iter()
    .find(|(known, _)| known.name() == kind)
    .map_or(kind, |(_, name)| name)
}

/// What the detail panel says of a node.
pub(crate) fn node_facts(node: &Node) -> Vec<Fact> {
    let mut facts =
        Vec::with_capacity(8 + node.addrs.len() + node.facts.len() + node.evidence.len());
    facts.push(Fact::new("Kind", kind_name(node.kind)));
    let class = node.classification;
    if class.device != DeviceClass::Unknown {
        facts.push(Fact::new(
            "Looks like",
            guess(class_name(class.device), class.device_confidence),
        ));
    }
    if class.os != OsFamily::Unknown {
        facts.push(Fact::new(
            "Runs",
            guess(os_name(class.os), class.os_confidence),
        ));
    }
    for addr in &node.addrs {
        facts.push(Fact::new("Address", spell(*addr)));
    }
    if let Some(mac) = node.mac {
        let rendered = render_mac(mac);
        let shown = if assigned_oui(mac).is_some() {
            rendered
        } else {
            format!("{rendered} (locally administered)")
        };
        facts.push(Fact::new("Hardware address", shown));
    }
    if let Some(endpoint) = &node.endpoint {
        facts.push(Fact::new("Service type", endpoint.service_type.as_str()));
        facts.push(Fact::new("Port", format!("{}", endpoint.port)));
        facts.push(Fact::new("Host", endpoint.host.as_str()));
        if !endpoint.text.is_empty() {
            facts.push(Fact::new("TXT data", endpoint.text.join(" ")));
        }
    }
    for (key, value) in &node.facts {
        facts.push(Fact::new(fact_label(key), value.as_str()));
    }
    for evidence in &node.evidence {
        let (seen, suggests) = evidence_line(evidence);
        facts.push(Fact::new(seen, suggests));
    }
    facts
}

/// A guess as the panel states it: the name, and how sure unless certain.
fn guess(name: &str, confidence: u8) -> String {
    if confidence >= 100 {
        String::from(name)
    } else {
        format!("{name} ({confidence}% sure)")
    }
}

/// What one piece of evidence was, and what it suggested.
fn evidence_line(evidence: &Evidence) -> (String, String) {
    let seen = match &evidence.seen {
        Seen::Gateway => String::from("Is the default gateway"),
        Seen::Router => String::from("Routes to another network"),
        Seen::Vendor(name) => format!("Made by {name}"),
        Seen::Service(service) => format!("Advertises {service}"),
        Seen::Model(model) => format!("Names its model {model}"),
        Seen::MacOsVersion => String::from("States a macOS version"),
        Seen::ReplyTtl(ttl) => format!("Replied with hop limit {ttl}"),
        Seen::OpenPort(port) => format!("Has port {port} open"),
    };
    let device = evidence.device.map(|(class, _)| class_name(class));
    let os = evidence.os.map(|(family, _)| os_name(family));
    let suggests = join_within(device.into_iter().chain(os), usize::MAX);
    (seen, suggests)
}

fn kind_name(kind: NodeKind) -> &'static str {
    match kind {
        NodeKind::LocalHost => "This machine",
        NodeKind::Interface => "Network interface",
        NodeKind::Subnet => "Network",
        NodeKind::Neighbour => "Host on the network",
        NodeKind::Service => "Service",
        NodeKind::Router => "Router",
        NodeKind::Gateway => "Default gateway",
        NodeKind::Switch => "Switch",
        NodeKind::AccessPoint => "Access point",
        NodeKind::RemoteHost => "Remote host",
        NodeKind::Beyond => "Beyond this network",
    }
}

fn os_name(os: OsFamily) -> &'static str {
    match os {
        OsFamily::Unknown => "Unknown",
        OsFamily::Tairix => "TAIRiX",
        OsFamily::Linux => "Linux",
        OsFamily::Android => "Android",
        OsFamily::Windows => "Windows",
        OsFamily::MacOs => "macOS",
        OsFamily::Ios => "iOS",
        OsFamily::NetworkOs => "Network equipment OS",
    }
}

fn class_name(class: DeviceClass) -> &'static str {
    match class {
        DeviceClass::Unknown => "Unknown",
        DeviceClass::LocalHost => "This machine",
        DeviceClass::Desktop => "Desktop computer",
        DeviceClass::Laptop => "Laptop",
        DeviceClass::Server => "Server",
        DeviceClass::Router => "Router",
        DeviceClass::Switch => "Switch",
        DeviceClass::AccessPoint => "Access point",
        DeviceClass::Printer => "Printer",
        DeviceClass::Phone => "Phone",
        DeviceClass::Nas => "Network storage",
        DeviceClass::Iot => "Connected device",
    }
}

fn fact_label(key: &str) -> &str {
    match key {
        "vendor" => "Made by",
        "mtu" => "MTU",
        LINK_FACT => "Link",
        "neighbor" => "Reachability",
        "dns name" => "DNS name",
        "local name" => "Local name",
        "reply TTL" => "Reply hop limit",
        "open ports" => "Open ports",
        other => other,
    }
}

#[cfg(test)]
#[path = "facts_tests.rs"]
mod tests;
