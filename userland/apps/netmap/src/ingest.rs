//! Turning the landed network ABI records into the [`Map`].
//!
//! The [`Inventory`] is the source of truth the GUI updates as queries answer;
//! [`Inventory::build`] projects it into a fresh [`Map`] deterministically, so
//! the map is a derived view recomputed on change rather than mutated in place.
//!
//! One device is one node, whichever source names it first and however many
//! addresses it holds: the hardware address its neighbour entries share on a
//! link joins its IPv4 address to its IPv6 ones, and a router the routing table
//! names is the machine the neighbour cache resolves, not a second one beside
//! it.

use alloc::boxed::Box;
use alloc::collections::btree_map::Entry;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::net::IpAddr;

use tairix_abi::driver::net::MacAddress;
use tairix_abi::net_ipc::{
    ip_from_parts, ip_network, NetIfKind, NetInterfaceFactsRecord, NetInterfaceStateRecord,
    NetNeighborRecord, NetNeighborState, NetRouteRecord,
};
use tairix_net::mdns::is_link_local_address;

use crate::discover::AdvertisedService;
use crate::facts::spell;
use crate::infer::{infer, Role, Signals};
use crate::model::{
    Classification, DeviceClass, EdgeKind, Endpoint, InterfaceName, Liveness, Map, NodeId, NodeKey,
    NodeKind, OsFamily, LINK_FACT,
};
use crate::probe::{Attachment, Finding, HostReach, Reachability, Survey, Target};

/// One interface's accrued observations: its facts page, its state page, or
/// both. Either may arrive first or alone.
#[derive(Clone, Debug, Default)]
pub struct InterfaceObservation {
    /// The static facts (MAC, MTU, kind), if the facts query answered.
    pub facts: Option<NetInterfaceFactsRecord>,
    /// The live state (link, addresses), if the state query answered.
    pub state: Option<NetInterfaceStateRecord>,
}

/// The gathered inventory the map is projected from.
#[derive(Debug, Default)]
pub struct Inventory {
    interfaces: BTreeMap<InterfaceName, InterfaceObservation>,
    neighbors: Vec<NetNeighborRecord>,
    /// The hardware address each host address was last resolved to, for every
    /// one the cache resolves and every one a probe heard: the cache letting
    /// go of an address does not split its device in two.
    hardware: BTreeMap<Target, [u8; 6]>,
    routes: Vec<NetRouteRecord>,
    services: Vec<AdvertisedService>,
    /// What the segment calls each address it was asked about or advertised.
    segment_names: BTreeMap<IpAddr, String>,
    /// Each routable address's reverse DNS answer, `None` for one with no
    /// name: the administrator's own record, preferred to what a device on
    /// the segment says of itself.
    dns_names: BTreeMap<IpAddr, Option<String>>,
    /// The organisation each assigned identifier the neighbours' hardware
    /// addresses carry was registered to, already display-safe.
    vendors: BTreeMap<u32, String>,
    /// What active probing has found.
    reachability: Reachability,
}

impl Inventory {
    /// An empty inventory.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record (or replace) an interface's static facts. The loopback
    /// interface is no part of the network and is not mapped.
    pub fn observe_interface_facts(&mut self, facts: NetInterfaceFactsRecord) {
        if facts.kind == NetIfKind::Loopback {
            return;
        }
        self.interfaces.entry(facts.name).or_default().facts = Some(facts);
    }

    /// Record (or replace) an interface's live state, the loopback
    /// interface's excepted.
    pub fn observe_interface_state(&mut self, state: NetInterfaceStateRecord) {
        if state.kind == NetIfKind::Loopback {
            return;
        }
        self.interfaces.entry(state.name).or_default().state = Some(state);
    }

    /// Drop all interface observations, so a fresh sysinfo walk replaces rather
    /// than accumulates them.
    pub fn clear_interfaces(&mut self) {
        self.interfaces.clear();
    }

    /// Replace the neighbour-cache snapshot with a fresh walk's records.
    pub fn replace_neighbors(&mut self, neighbors: Vec<NetNeighborRecord>) {
        let reachability = &self.reachability;
        self.hardware
            .retain(|target, _| reachability.has_answered(*target));
        self.hardware.extend(
            neighbors
                .iter()
                .filter_map(|neighbor| Some((resolved_at(neighbor), neighbor.mac?))),
        );
        self.neighbors = neighbors;
    }

    /// Replace the routing-table snapshot with a fresh walk's records.
    pub fn replace_routes(&mut self, routes: Vec<NetRouteRecord>) {
        self.routes = routes;
    }

    /// Replace the advertised services.
    pub fn replace_services(&mut self, services: Vec<AdvertisedService>) {
        self.services = services;
    }

    /// Replace what the segment calls its addresses.
    pub fn replace_segment_names(&mut self, names: BTreeMap<IpAddr, String>) {
        self.segment_names = names;
    }

    /// Record a reverse DNS answer for `addr`, `None` when it has no name.
    pub fn record_dns_name(&mut self, addr: IpAddr, name: Option<String>) {
        self.dns_names.insert(addr, name);
    }

    /// Replace the organisations the neighbours' hardware addresses name.
    pub fn replace_vendors(&mut self, vendors: BTreeMap<u32, String>) {
        self.vendors = vendors;
    }

    /// Take in one thing the prober settled, answering whether it is news.
    pub fn record_finding(&mut self, finding: Finding) -> bool {
        self.reachability.record(finding)
    }

    /// Drop what probing found of hosts `survey` no longer reaches.
    pub fn forget_unreached(&mut self, survey: &Survey) {
        self.reachability.forget_unreached(survey);
    }

    /// What may be probed: the networks this machine's working links are
    /// attached to, and the hosts the other sources place on them.
    #[must_use]
    pub fn survey(&self) -> Survey {
        let mut survey = Survey::default();
        for (&interface, observation) in &self.interfaces {
            let Some(state) = &observation.state else {
                continue;
            };
            for (addr, prefix) in bound_addresses(state) {
                survey.local.insert(addr);
                if state.link_up {
                    survey.attached.insert(Attachment {
                        interface,
                        network: ip_network(addr, prefix),
                        prefix,
                    });
                }
            }
        }
        for route in &self.routes {
            let interface = route.interface;
            if let Some(hop) = route.next_hop {
                survey.named.insert(Target {
                    addr: ip_from_parts(route.family, hop),
                    interface,
                });
            } else if self.is_up(interface) {
                let dest = ip_from_parts(route.family, route.dest);
                survey.attached.insert(Attachment {
                    interface,
                    network: ip_network(dest, route.prefix),
                    prefix: route.prefix,
                });
            }
        }
        survey
            .named
            .extend(self.resolved_neighbours().map(resolved_at));
        for service in &self.services {
            survey
                .named
                .extend(service.addresses.iter().map(|&addr| Target {
                    addr,
                    interface: service.interface,
                }));
        }
        survey
    }

    fn is_up(&self, interface: InterfaceName) -> bool {
        self.interfaces
            .get(&interface)
            .and_then(|observation| observation.state.as_ref())
            .is_some_and(|state| state.link_up)
    }

    /// The neighbours that are hosts: one still being resolved is only an
    /// address something asked for, which a sweep makes of every absent host.
    fn resolved_neighbours(&self) -> impl Iterator<Item = &NetNeighborRecord> {
        self.neighbors
            .iter()
            .filter(|neighbour| neighbour.mac.is_some())
    }

    /// Every host address the map shows — each neighbour's, each next hop's
    /// and each that answered a probe — that the segment is asked to name: the
    /// link-local ones.
    #[must_use]
    pub fn link_local_hosts(&self) -> BTreeSet<IpAddr> {
        self.host_addresses()
            .filter(|addr| is_link_local_address(*addr))
            .collect()
    }

    /// Every routable host address the map shows with no reverse DNS answer
    /// recorded yet.
    pub fn unnamed_hosts(&self) -> impl Iterator<Item = IpAddr> + '_ {
        self.host_addresses()
            .filter(|addr| !is_link_local_address(*addr) && !self.dns_names.contains_key(addr))
    }

    fn host_addresses(&self) -> impl Iterator<Item = IpAddr> + '_ {
        let neighbours = self
            .resolved_neighbours()
            .map(|neighbour| resolved_at(neighbour).addr);
        let hops = self
            .routes
            .iter()
            .filter_map(|route| route.next_hop.map(|hop| ip_from_parts(route.family, hop)));
        let answered = self.reachability.answered().map(|target| target.addr);
        neighbours.chain(hops).chain(answered)
    }

    /// The address that stands for the device at each address, for every
    /// device the links' hardware addresses show to hold several.
    ///
    /// The addresses resolved to one hardware address on a link are one
    /// device's, unless two of them are IPv4: a machine seldom holds two on a
    /// link, while a repeater or a proxy answers for many machines at its own
    /// hardware address, and those are never drawn as one.
    fn primaries(&self) -> BTreeMap<Target, IpAddr> {
        let mut devices: BTreeMap<(InterfaceName, [u8; 6]), Vec<IpAddr>> = BTreeMap::new();
        for (target, mac) in &self.hardware {
            devices
                .entry((target.interface, *mac))
                .or_default()
                .push(target.addr);
        }
        let mut primaries = BTreeMap::new();
        for ((interface, _), addrs) in devices {
            if addrs.iter().filter(|addr| addr.is_ipv4()).count() > 1 {
                continue;
            }
            // A device's routable IPv6 addresses come and go; its link-local
            // one stays.
            let stands = addrs
                .iter()
                .copied()
                .min_by_key(|addr| (addr.is_ipv6(), !is_link_local_address(*addr), *addr));
            if let Some(primary) = stands.filter(|_| addrs.len() > 1) {
                primaries.extend(
                    addrs
                        .into_iter()
                        .map(|addr| (Target { addr, interface }, primary)),
                );
            }
        }
        primaries
    }

    /// The interface observations, keyed by name.
    #[must_use]
    pub fn interfaces(&self) -> &BTreeMap<InterfaceName, InterfaceObservation> {
        &self.interfaces
    }

    /// Project the inventory into a fresh map, stamping every node with `now_ns`.
    #[must_use]
    pub fn build(&self, now_ns: u64) -> Map {
        let mut builder = Builder {
            map: Map::new(),
            now_ns,
            local: None,
            subnets: BTreeMap::new(),
            primaries: self.primaries(),
            local_addrs: BTreeSet::new(),
            roles: BTreeMap::new(),
            freshest: BTreeMap::new(),
            served: BTreeMap::new(),
            inventory: self,
        };
        let Some(local) = builder.local_host() else {
            return builder.map;
        };
        builder.local = Some(local);
        for (name, observation) in &self.interfaces {
            builder.interface(*name, observation);
        }
        // Default routes first, so a next hop that also carries named routes
        // is already the gateway when they reach it.
        let (defaults, named): (Vec<_>, Vec<_>) =
            self.routes.iter().partition(|route| route.prefix == 0);
        for route in defaults.into_iter().chain(named) {
            builder.route(route);
        }
        for neighbor in &self.neighbors {
            builder.neighbor(neighbor);
        }
        for service in &self.services {
            builder.service(service);
        }
        for target in self.reachability.answered() {
            builder.answered(target);
        }
        builder.describe_hosts();
        builder.map
    }
}

/// The identifier the registry assigned `mac` under, or `None` for an address
/// its owner chose itself (a privacy or virtual-machine address) or a group
/// address, neither of which names a maker.
#[must_use]
pub fn assigned_oui(mac: [u8; 6]) -> Option<u32> {
    let address = MacAddress::new(mac);
    (!address.is_local() && !address.is_group())
        .then(|| u32::from_be_bytes([0, mac[0], mac[1], mac[2]]))
}

/// The addresses `state` binds, each with its prefix length.
fn bound_addresses(state: &NetInterfaceStateRecord) -> impl Iterator<Item = (IpAddr, u8)> + '_ {
    let count = usize::from(state.addr_count).min(state.addrs.len());
    state.addrs[..count]
        .iter()
        .map(|addr| (ip_from_parts(addr.family, addr.addr), addr.prefix))
}

/// Where a neighbour-cache entry says its host is.
fn resolved_at(neighbor: &NetNeighborRecord) -> Target {
    Target {
        addr: ip_from_parts(neighbor.family, neighbor.addr),
        interface: neighbor.interface,
    }
}

/// How well a neighbour-cache entry in `state` vouches for its host: the most
/// recently confirmed first.
fn freshness(state: NetNeighborState) -> u8 {
    match state {
        NetNeighborState::Reachable => 0,
        NetNeighborState::Delay => 1,
        NetNeighborState::Probe => 2,
        NetNeighborState::Stale => 3,
        NetNeighborState::Incomplete => 4,
    }
}

/// A host snapshotted out of the map for the describing pass, so the pass can
/// mutate the map while it reads what each host was.
struct HostToDescribe<'a> {
    id: NodeId,
    mac: Option<[u8; 6]>,
    liveness: Liveness,
    reach: Option<HostReach>,
    /// The administrator's DNS name for one of its addresses.
    dns_name: Option<&'a str>,
    /// What the segment calls one of its addresses.
    local_name: Option<&'a str>,
    /// The address it is best known by.
    address: Option<IpAddr>,
}

/// One projection in progress: the map, and the indices that let a later
/// source find the node an earlier one made.
struct Builder<'a> {
    map: Map,
    now_ns: u64,
    local: Option<NodeId>,
    /// Each interface's subnets, for placing a neighbour on the one it is in.
    subnets: BTreeMap<InterfaceName, Vec<(IpAddr, u8, NodeId)>>,
    /// The address that stands for the device at each address of a device
    /// holding several.
    primaries: BTreeMap<Target, IpAddr>,
    /// This machine's own addresses, so a service it advertises is its.
    local_addrs: BTreeSet<IpAddr>,
    /// What each host is to classify by beside its own hardware address: the
    /// routing role it plays and the services it advertises.
    roles: BTreeMap<NodeId, Role>,
    served: BTreeMap<NodeId, Vec<&'a AdvertisedService>>,
    /// The best neighbour-cache state among each host's addresses.
    freshest: BTreeMap<NodeId, NetNeighborState>,
    inventory: &'a Inventory,
}

impl<'a> Builder<'a> {
    fn local_host(&mut self) -> Option<NodeId> {
        let local = self
            .map
            .intern(NodeKey::LocalHost, NodeKind::LocalHost, self.now_ns)?;
        self.map.set_label(local, "This machine");
        self.map.set_classification(
            local,
            Classification {
                device: DeviceClass::LocalHost,
                device_confidence: 100,
                os: OsFamily::Tairix,
                os_confidence: 100,
            },
            Vec::new(),
        );
        self.map.set_liveness(local, Liveness::Reachable);
        Some(local)
    }

    /// The node for interface `name`, made and hung off the local host on
    /// first sight — a neighbour or route may name an interface whose own
    /// facts were refused.
    fn interface_node(&mut self, name: InterfaceName) -> Option<NodeId> {
        let iface = self
            .map
            .intern(NodeKey::Interface(name), NodeKind::Interface, self.now_ns)?;
        if self
            .map
            .node(iface)
            .is_some_and(|node| node.label.is_empty())
        {
            self.map.set_label(iface, &interface_label(&name));
        }
        if let Some(local) = self.local {
            self.map.link(local, iface, EdgeKind::Hosts);
        }
        Some(iface)
    }

    fn interface(&mut self, name: InterfaceName, observation: &InterfaceObservation) {
        let Some(iface) = self.interface_node(name) else {
            return;
        };
        if let Some(facts) = &observation.facts {
            self.map.set_mac(iface, facts.mac);
            self.map.set_fact(iface, "mtu", &format!("{}", facts.mtu));
            self.map.set_fact(iface, LINK_FACT, facts.kind.name());
        }
        let Some(state) = &observation.state else {
            return;
        };
        self.map.set_liveness(
            iface,
            if state.link_up {
                Liveness::Reachable
            } else {
                Liveness::Unreachable
            },
        );
        for (ip, prefix) in bound_addresses(state) {
            self.local_addrs.insert(ip);
            self.map.add_addr(iface, ip);
            self.subnet(name, iface, ip_network(ip, prefix), prefix);
        }
    }

    /// The subnet `network/prefix` reached through `iface`, made once and
    /// recorded for neighbour placement.
    fn subnet(
        &mut self,
        name: InterfaceName,
        iface: NodeId,
        network: IpAddr,
        prefix: u8,
    ) -> Option<NodeId> {
        let subnet = self.map.intern(
            NodeKey::Subnet {
                iface: name,
                network,
                prefix,
            },
            NodeKind::Subnet,
            self.now_ns,
        )?;
        if self.map.link(iface, subnet, EdgeKind::OnLink) {
            self.map
                .set_label(subnet, &format!("{}/{prefix}", spell(network)));
            self.subnets
                .entry(name)
                .or_default()
                .push((network, prefix, subnet));
        }
        Some(subnet)
    }

    fn route(&mut self, route: &NetRouteRecord) {
        let Some(iface) = self.interface_node(route.interface) else {
            return;
        };
        let dest = ip_from_parts(route.family, route.dest);
        let Some(hop) = route.next_hop else {
            // An on-link prefix: a subnet the interface reaches directly.
            self.subnet(
                route.interface,
                iface,
                ip_network(dest, route.prefix),
                route.prefix,
            );
            return;
        };
        let hop = ip_from_parts(route.family, hop);
        if route.prefix == 0 {
            self.gateway(iface, route.interface, hop);
        } else if let Some(router) = self.host(route.interface, hop, NodeKind::Router) {
            self.map.link(iface, router, EdgeKind::Routes);
            let network = ip_network(dest, route.prefix);
            let remote = self.map.intern(
                NodeKey::Subnet {
                    iface: route.interface,
                    network,
                    prefix: route.prefix,
                },
                NodeKind::Subnet,
                self.now_ns,
            );
            if let Some(remote) = remote {
                self.map
                    .set_label(remote, &format!("{}/{}", spell(network), route.prefix));
                self.map.link(router, remote, EdgeKind::Routes);
            }
        }
    }

    /// The default route's next hop, and the rest of the network beyond it.
    fn gateway(&mut self, iface: NodeId, link: InterfaceName, hop: IpAddr) {
        let Some(gateway) = self.host(link, hop, NodeKind::Gateway) else {
            return;
        };
        self.map.link(iface, gateway, EdgeKind::Default);
        if let Some(beyond) = self
            .map
            .intern(NodeKey::Beyond, NodeKind::Beyond, self.now_ns)
        {
            self.map.set_label(beyond, "Beyond this network");
            self.map.link(gateway, beyond, EdgeKind::Default);
        }
    }

    /// The host at `addr` on `link`, one node however many sources and
    /// addresses name it: the first kind it was made as stands, and
    /// [`Inventory::build`] makes gateways first, then routers.
    fn host(&mut self, link: InterfaceName, addr: IpAddr, kind: NodeKind) -> Option<NodeId> {
        let named = NodeKey::Neighbour { iface: link, addr };
        let primary = self.primary(link, addr);
        let stands = NodeKey::Neighbour {
            iface: link,
            addr: primary,
        };
        let host = if let Some(known) = self.map.id_for(&stands) {
            known
        } else {
            let (key, role) = match kind {
                NodeKind::Gateway => (
                    NodeKey::Gateway {
                        iface: link,
                        addr: primary,
                    },
                    Some(Role::Gateway),
                ),
                NodeKind::Router => (
                    NodeKey::Router {
                        iface: link,
                        addr: primary,
                    },
                    Some(Role::Router),
                ),
                _ => (stands.clone(), None),
            };
            let made = self.map.intern(key, kind, self.now_ns)?;
            if let Some(role) = role {
                self.roles.insert(made, role);
            }
            self.map.alias(stands, made);
            made
        };
        self.map.alias(named, host);
        self.map.add_addr(host, addr);
        Some(host)
    }

    /// The address that stands for the device at `addr` on `link`.
    fn primary(&self, link: InterfaceName, addr: IpAddr) -> IpAddr {
        let target = Target {
            addr,
            interface: link,
        };
        self.primaries.get(&target).copied().unwrap_or(addr)
    }

    /// The node already standing for the host at `addr` on `link`.
    fn known(&self, link: InterfaceName, addr: IpAddr) -> Option<NodeId> {
        if self.local_addrs.contains(&addr) {
            return self.local;
        }
        self.map.id_for(&NodeKey::Neighbour {
            iface: link,
            addr: self.primary(link, addr),
        })
    }

    /// A neighbour-cache entry, for the router it resolves or as a host of its
    /// own. One still being resolved is a host only where another source says
    /// so, and one for this machine's own address, seen over another of its
    /// links, is no neighbour.
    fn neighbor(&mut self, neighbor: &NetNeighborRecord) {
        let Target { addr, interface } = resolved_at(neighbor);
        if self.local_addrs.contains(&addr) {
            return;
        }
        let node = if neighbor.mac.is_some() {
            self.host(interface, addr, NodeKind::Neighbour)
        } else {
            self.known(interface, addr)
        };
        let Some(node) = node else {
            return;
        };
        if let Some(mac) = neighbor.mac {
            self.map.set_mac(node, mac);
        }
        match self.freshest.entry(node) {
            Entry::Vacant(slot) => {
                slot.insert(neighbor.state);
            }
            Entry::Occupied(mut held) => {
                if freshness(neighbor.state) < freshness(*held.get()) {
                    held.insert(neighbor.state);
                }
            }
        }
        self.place(node, interface, addr);
    }

    /// A service under the node at one of its addresses — a router, a
    /// neighbour, or this machine — a neighbour made for it when only
    /// discovery knows the host, or its interface until its host's addresses
    /// are known.
    fn service(&mut self, service: &'a AdvertisedService) {
        let owner = service
            .addresses
            .iter()
            .find_map(|addr| self.known(service.interface, *addr))
            .or_else(|| {
                let addr = *service.addresses.first()?;
                self.advertised_host(service.interface, addr)
            })
            .or_else(|| self.interface_node(service.interface));
        let Some(owner) = owner else {
            return;
        };
        let Some(host) = self.map.node(owner).map(|node| node.key.clone()) else {
            return;
        };
        let key = NodeKey::Service {
            host: Box::new(host),
            name: format!("{}.{}", service.instance, service.service),
        };
        let Some(node) = self.map.intern(key, NodeKind::Service, self.now_ns) else {
            return;
        };
        self.map.set_label(node, &service.instance);
        self.map.set_endpoint(
            node,
            Endpoint {
                service_type: service.service.clone(),
                port: service.port,
                host: service.host.clone(),
                text: service.text.clone(),
            },
        );
        for addr in &service.addresses {
            self.map.add_addr(node, *addr);
        }
        self.map.set_liveness(node, Liveness::Advertised);
        self.map.link(owner, node, EdgeKind::Serves);
        if self.map.node(owner).is_some_and(|node| is_host(node.kind)) {
            self.served.entry(owner).or_default().push(service);
        }
    }

    /// Name each host, infer what it is from everything the sources said of
    /// it, fold in the active probe's reachability, and name the organisation
    /// its hardware address was assigned to.
    fn describe_hosts(&mut self) {
        let inventory = self.inventory;
        let hosts: Vec<HostToDescribe<'a>> = self
            .map
            .nodes()
            .iter()
            .filter(|node| is_host(node.kind))
            .map(|node| HostToDescribe {
                id: node.id,
                mac: node.mac,
                liveness: node.liveness,
                reach: inventory.reachability.of(node.key.link(), &node.addrs),
                dns_name: node
                    .addrs
                    .iter()
                    .find_map(|addr| inventory.dns_names.get(addr)?.as_deref()),
                local_name: node
                    .addrs
                    .iter()
                    .find_map(|addr| inventory.segment_names.get(addr))
                    .map(String::as_str),
                address: node.addrs.first().copied(),
            })
            .collect();
        for host in &hosts {
            self.name_host(host);
            self.weigh_host(host);
        }
    }

    /// Label a host by the administrator's DNS name for it, else what the
    /// segment calls it, else its address.
    fn name_host(&mut self, host: &HostToDescribe<'_>) {
        if let Some(name) = host.dns_name {
            self.map.set_fact(host.id, "dns name", name);
        }
        if let Some(name) = host.local_name {
            self.map.set_fact(host.id, "local name", name);
        }
        if let Some(name) = host.dns_name.or(host.local_name) {
            self.map.set_label(host.id, name);
        } else if let Some(addr) = host.address {
            self.map.set_label(host.id, &spell(addr));
        }
    }

    fn weigh_host(&mut self, host: &HostToDescribe<'_>) {
        let id = host.id;
        let state = self.freshest.get(&id).copied();
        if let Some(state) = state {
            self.map.set_fact(id, "neighbor", state.name());
        }
        if state == Some(NetNeighborState::Reachable) {
            self.map.set_liveness(id, Liveness::Reachable);
        }
        let vendor = host
            .mac
            .and_then(assigned_oui)
            .and_then(|oui| self.inventory.vendors.get(&oui))
            .map(String::as_str);
        if let Some(vendor) = vendor {
            self.map.set_fact(id, "vendor", vendor);
        }
        let reach = host.reach.as_ref();
        if let Some(reach) = reach {
            if reach.live {
                self.map.set_liveness(id, Liveness::Reachable);
            } else if host.liveness == Liveness::Unknown && host.mac.is_none() {
                // A host that resolves but keeps silent is up and filters
                // the echo, so its silence alone says nothing.
                self.map.set_liveness(id, Liveness::Unreachable);
            }
            if let Some(ttl) = reach.reply_hop_limit {
                self.map.set_fact(id, "reply TTL", &format!("{ttl}"));
            }
            if !reach.open_ports.is_empty() {
                self.map
                    .set_fact(id, "open ports", &join_ports(&reach.open_ports));
            }
        }
        let (classification, evidence) = infer(&Signals {
            role: self.roles.get(&id).copied(),
            vendor,
            services: self.served.get(&id).map_or(&[], Vec::as_slice),
            reply_ttl: reach.and_then(|reach| reach.reply_hop_limit),
            open_ports: reach.map_or(&[], |reach| reach.open_ports.as_slice()),
        });
        self.map.set_classification(id, classification, evidence);
    }

    /// A neighbour no source but discovery named.
    fn advertised_host(&mut self, iface: InterfaceName, addr: IpAddr) -> Option<NodeId> {
        let node = self.host(iface, addr, NodeKind::Neighbour)?;
        self.map.set_liveness(node, Liveness::Advertised);
        self.place(node, iface, addr);
        Some(node)
    }

    /// A host that answered a probe, drawn at that address though the
    /// neighbour cache has let go of it since.
    fn answered(&mut self, target: Target) {
        let Target { addr, interface } = target;
        if let Some(node) = self.host(interface, addr, NodeKind::Neighbour) {
            if let Some(&mac) = self.inventory.hardware.get(&target) {
                self.map.set_mac(node, mac);
            }
            self.place(node, interface, addr);
        }
    }

    /// Hang host `node` at `addr` off the subnet of `iface` that holds it, or
    /// off `iface` itself where none does.
    fn place(&mut self, node: NodeId, iface: InterfaceName, addr: IpAddr) {
        let parent = self
            .containing_subnet(iface, addr)
            .or_else(|| self.interface_node(iface));
        if let Some(parent) = parent {
            self.map.link(parent, node, EdgeKind::OnLink);
        }
    }

    /// The narrowest subnet on `iface` that contains `ip`.
    fn containing_subnet(&self, iface: InterfaceName, ip: IpAddr) -> Option<NodeId> {
        self.subnets
            .get(&iface)?
            .iter()
            .filter(|(network, prefix, _)| ip_network(ip, *prefix) == *network)
            .max_by_key(|(_, prefix, _)| *prefix)
            .map(|(_, _, subnet)| *subnet)
    }
}

/// Whether a node of `kind` is a machine on the network whose class is
/// inferred rather than fixed.
fn is_host(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Neighbour | NodeKind::Router | NodeKind::Gateway | NodeKind::RemoteHost
    )
}

/// The open ports joined for the detail panel, as `22, 80, 445`.
fn join_ports(ports: &[u16]) -> String {
    use core::fmt::Write;
    let mut out = String::new();
    for (index, port) in ports.iter().enumerate() {
        let separator = if index > 0 { ", " } else { "" };
        // Writing a u16 into a String never fails.
        let _ = write!(out, "{separator}{port}");
    }
    out
}

/// An interface name's printable form (its bytes up to the first NUL).
fn interface_label(name: &InterfaceName) -> String {
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    String::from(core::str::from_utf8(&name[..end]).unwrap_or("?"))
}

#[cfg(test)]
#[path = "ingest_tests.rs"]
mod tests;
