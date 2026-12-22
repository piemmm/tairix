//! The network signal: what the notification area states about the machine's
//! interfaces, from the report the Switchboard publishes and what the
//! wireless service says of the radio the bar speaks for.
//!
//! The bar reads nothing itself. With neither, or a report its publisher could
//! not take and no radio, there is no signal at all rather than a fabricated
//! "offline". Hovering the signal opens a readout of each interface, its
//! condition, the network a radio is joined to, and its addresses; a primary
//! press opens the Wi-Fi panel while there is a radio, and a secondary press
//! the network menu.

use alloc::format;
use alloc::vec::Vec;
use core::net::{Ipv4Addr, Ipv6Addr};

use tairix_abi::net_ipc::{
    if_name_str, NetAddrFamily, NetAddrState, NetIfAddr, NetIfKind, NetInterfaceStateRecord,
};
use tairix_abi::switchboard_ipc::NetworkReport;
use tairix_abi::wlan::{Channel, IfName, SecurityClass, Ssid, WlanStatus};
use tairix_controls::{Fact, FactList};
use tairix_wlanclient::{channel_text, security_text, signal_reading, ssid_shown, Standing};

use crate::notifications::{IconId, StatusKind, StatusSignal};
use crate::wifi::WifiState;

/// The notification-area id the network signal goes by.
pub const NETWORK_SIGNAL: IconId = IconId(0x6e65_7477_6f01);

/// What one interface is doing, as the readout states it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Condition {
    /// The link is up with a usable address: one past duplicate detection and
    /// reachable beyond the link and the machine itself.
    Connected,
    /// The link is up and nothing usable is assigned yet.
    NoAddress,
    /// The link is down.
    NoLink,
}

impl Condition {
    /// What `state` says its interface is doing.
    #[must_use]
    pub fn of(state: &NetInterfaceStateRecord) -> Self {
        if !state.link_up {
            return Self::NoLink;
        }
        let usable = state
            .addrs
            .iter()
            .take(usize::from(state.addr_count))
            .any(usable);
        if usable {
            Self::Connected
        } else {
            Self::NoAddress
        }
    }

    /// The readout's word for it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Connected => "Connected",
            Self::NoAddress => "No address",
            Self::NoLink => "No link",
        }
    }
}

/// Whether `addr` is one a connection can use: preferred, and confined to
/// neither the link nor the machine.
fn usable(addr: &NetIfAddr) -> bool {
    addr.state == NetAddrState::Preferred
        && match addr.family {
            NetAddrFamily::V4 => {
                let [a, b, c, d, ..] = addr.addr;
                let addr = Ipv4Addr::new(a, b, c, d);
                !addr.is_link_local() && !addr.is_loopback()
            }
            NetAddrFamily::V6 => {
                let addr = Ipv6Addr::from(addr.addr);
                !addr.is_unicast_link_local() && !addr.is_loopback()
            }
        }
}

/// What the bar shows of a radio: its standing and, joined, the link's
/// network, signal, security and channel — nothing else of the link, of how
/// its last join went or of how many scans it has run moves anything drawn.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct RadioShown {
    iface: IfName,
    standing: Standing,
    link: Option<LinkShown>,
}

/// The facts of a link the bar states.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct LinkShown {
    ssid: Ssid,
    quality: u8,
    security: SecurityClass,
    channel: Channel,
}

impl RadioShown {
    fn of(status: &WlanStatus) -> Self {
        Self {
            iface: status.iface,
            standing: Standing::of(status),
            link: status.link.map(|link| LinkShown {
                ssid: link.network.ssid,
                quality: link.quality,
                security: link.security,
                channel: link.channel,
            }),
        }
    }

    /// The radio's own facts, stated beneath its interface.
    fn facts(&self, facts: &mut Vec<Fact>) {
        match (self.standing, self.link) {
            (Standing::Connected(_), Some(link)) => {
                facts.push(Fact::new("Network", ssid_shown(&link.ssid)));
                facts.push(Fact::new("Signal", signal_reading(link.quality)));
                facts.push(Fact::new("Security", security_text(link.security)));
                facts.push(Fact::new("Channel", channel_text(link.channel)));
            }
            (standing, _) => facts.push(Fact::new("Wi-Fi", format!("{standing}"))),
        }
    }
}

/// The machine's network as the bar last heard it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NetworkStatus {
    report: Option<NetworkReport>,
    radio: Option<RadioShown>,
    /// The signal the radio shows, when there is one.
    radio_signal: Option<StatusKind>,
    /// Built once per change, so neither a paint nor a pointer sample
    /// formats an address.
    facts: FactList,
}

impl Default for NetworkStatus {
    fn default() -> Self {
        Self {
            report: None,
            radio: None,
            radio_signal: None,
            facts: FactList::new(Vec::new()),
        }
    }
}

impl NetworkStatus {
    /// Adopt `report` (`None` once its publisher is gone), answering whether
    /// anything the bar states moved.
    pub fn adopt(&mut self, report: Option<NetworkReport>) -> bool {
        if self.report == report {
            return false;
        }
        self.report = report;
        self.restate();
        true
    }

    /// Adopt what the wireless service says of the radio the bar speaks for
    /// (`None` while there is none, or this session may not read it),
    /// answering whether anything the bar states moved.
    pub fn adopt_wifi(&mut self, wifi: Option<&WifiState>) -> bool {
        let radio = wifi.map(|wifi| RadioShown::of(&wifi.status));
        let signal = wifi.map(WifiState::signal);
        if self.radio == radio && self.radio_signal == signal {
            return false;
        }
        self.radio = radio;
        self.radio_signal = signal;
        self.restate();
        true
    }

    fn restate(&mut self) {
        self.facts = FactList::new(facts_of(self.report.as_ref(), self.radio.as_ref()));
    }

    /// The report's interfaces, when it was measured and names any.
    fn interfaces(&self) -> Option<impl Iterator<Item = &NetInterfaceStateRecord>> {
        let report = self.report.as_ref().filter(|report| report.is_measured())?;
        let mut interfaces = report.interfaces().peekable();
        interfaces.peek()?;
        Some(interfaces)
    }

    /// The signal the notification area draws: wired while an interface that
    /// is not wireless is connected, else the radio's, else connected while
    /// any interface is and offline otherwise, and none with neither a
    /// measured interface nor a radio to speak of.
    #[must_use]
    pub fn signal(&self) -> Option<StatusSignal> {
        let connected =
            |interface: &&NetInterfaceStateRecord| Condition::of(interface) == Condition::Connected;
        let wired = self.interfaces().is_some_and(|mut interfaces| {
            interfaces
                .any(|interface| interface.kind != NetIfKind::Wireless && connected(&interface))
        });
        let kind = match self.radio_signal {
            _ if wired => StatusKind::Network,
            Some(radio) => radio,
            None if self.interfaces()?.any(|interface| connected(&interface)) => {
                StatusKind::Network
            }
            None => StatusKind::NetworkOffline,
        };
        Some(StatusSignal::new(NETWORK_SIGNAL, kind))
    }

    /// The readout: each interface with its condition, the network a radio is
    /// joined to, then its addresses, then how many the report could not
    /// name.
    #[must_use]
    pub const fn facts(&self) -> &FactList {
        &self.facts
    }
}

fn facts_of(report: Option<&NetworkReport>, radio: Option<&RadioShown>) -> Vec<Fact> {
    let mut facts = Vec::new();
    let mut radio_stated = false;
    for state in report.into_iter().flat_map(NetworkReport::interfaces) {
        facts.push(Fact::new(
            if_name_str(&state.name),
            Condition::of(state).label(),
        ));
        if let Some(radio) = radio.filter(|radio| radio.iface == state.name) {
            radio.facts(&mut facts);
            radio_stated = true;
        }
        for addr in state.addrs.iter().take(usize::from(state.addr_count)) {
            let family = match addr.family {
                NetAddrFamily::V4 => "IPv4",
                NetAddrFamily::V6 => "IPv6",
            };
            facts.push(Fact::new(family, tairix_procinfo::render_if_addr(addr)));
        }
    }
    if let Some(radio) = radio.filter(|_| !radio_stated) {
        facts.push(Fact::new(if_name_str(&radio.iface), "Wi-Fi"));
        radio.facts(&mut facts);
    }
    match report.map_or(0, NetworkReport::omitted) {
        0 => {}
        1 => facts.push(Fact::new("Not shown", "1 more interface")),
        more => facts.push(Fact::new("Not shown", format!("{more} more interfaces"))),
    }
    facts
}

#[cfg(test)]
#[path = "network_tests.rs"]
pub(crate) mod tests;
