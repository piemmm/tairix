//! Turning the landed network ABI records into the [`Map`].
//!
//! The [`Inventory`] is the source of truth the GUI updates as queries answer;
//! [`Inventory::build`] projects it into a fresh [`Map`] deterministically, so
//! the map is a derived view recomputed on change rather than mutated in place.
//!
//! One device is one node, whichever source names it first: a router the
//! routing table names and the neighbour cache resolves is the same machine,
//! so its neighbour entry adds its hardware address to the router's node rather
//! than drawing a second host beside it.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::net::IpAddr;

use tairix_abi::driver::net::MacAddress;
use tairix_abi::net_ipc::{
    address_parts, ip_from_parts, ip_network, NetIfKind, NetInterfaceFactsRecord,
    NetInterfaceStateRecord, NetNeighborRecord, NetNeighborState, NetRouteRecord,
};
use tairix_procinfo::render_ip;

use tairix_net::mdns::is_link_local_address;

use crate::discover::AdvertisedService;
use crate::infer::{infer, Role, Signals};
use crate::model::{
    Classification, DeviceClass, EdgeKind, Endpoint, InterfaceName, Liveness, Map, NodeId, NodeKey,
    NodeKind, OsFamily,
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
            .extend(self.resolved_neighbours().map(|neighbour| Target {
                addr: ip_from_parts(neighbour.family, neighbour.addr),
                interface: neighbour.interface,
            }));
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
            .map(|neighbour| ip_from_parts(neighbour.family, neighbour.addr));
        let hops = self
            .routes
            .iter()
            .filter_map(|route| route.next_hop.map(|hop| ip_from_parts(route.family, hop)));
        let answered = self.reachability.answered().map(|target| target.addr);
        neighbours.chain(hops).chain(answered)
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
            hosts: BTreeMap::new(),
            local_addrs: BTreeSet::new(),
            roles: BTreeMap::new(),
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
        builder.classify();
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

/// A host snapshotted out of the map for the classification pass, so the pass
/// can mutate the map while it reads what each host was.
struct HostToClassify {
    id: NodeId,
    mac: Option<[u8; 6]>,
    liveness: Liveness,
    reach: Option<HostReach>,
}

/// One projection in progress: the map, and the indices that let a later
/// source find the node an earlier one made.
struct Builder<'a> {
    map: Map,
    now_ns: u64,
    local: Option<NodeId>,
    /// Each interface's subnets, for placing a neighbour on the one it is in.
    subnets: BTreeMap<InterfaceName, Vec<(IpAddr, u8, NodeId)>>,
    /// Every router and gateway by address, so a neighbour entry for one
    /// joins its node.
    hosts: BTreeMap<IpAddr, NodeId>,
    /// This machine's own addresses, so a service it advertises is its.
    local_addrs: BTreeSet<IpAddr>,
    /// What each host is to classify by beside its own hardware address: the
    /// routing role it plays and the services it advertises.
    roles: BTreeMap<NodeId, Role>,
    served: BTreeMap<NodeId, Vec<&'a AdvertisedService>>,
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
            self.map.set_fact(iface, "kind", facts.kind.name());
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
            let (family, bytes) = address_parts(network);
            self.map
                .set_label(subnet, &format!("{}/{prefix}", render_ip(family, &bytes)));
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
            self.gateway(iface, hop);
        } else if let Some(router) = self.router(hop, NodeKind::Router) {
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
                self.map.set_label(
                    remote,
                    &format!("{}/{}", render_ip(route.family, &route.dest), route.prefix),
                );
                self.map.link(router, remote, EdgeKind::Routes);
            }
        }
    }

    /// The default route's next hop, and the rest of the network beyond it.
    fn gateway(&mut self, iface: NodeId, hop: IpAddr) {
        let Some(gateway) = self.router(hop, NodeKind::Gateway) else {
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

    /// The router at `addr`, one node however many routes name it: the first
    /// kind it was made as stands, and [`Inventory::build`] makes gateways
    /// first.
    fn router(&mut self, addr: IpAddr, kind: NodeKind) -> Option<NodeId> {
        if let Some(&existing) = self.hosts.get(&addr) {
            return Some(existing);
        }
        let (key, role) = match kind {
            NodeKind::Gateway => (NodeKey::Gateway(addr), Role::Gateway),
            _ => (NodeKey::Router(addr), Role::Router),
        };
        let router = self.map.intern(key, kind, self.now_ns)?;
        self.name_host(router, addr);
        self.roles.insert(router, role);
        self.hosts.insert(addr, router);
        Some(router)
    }

    /// A neighbour-cache entry, for the router it resolves or as a host of its
    /// own. One still being resolved is a host only where another source says
    /// so.
    fn neighbor(&mut self, neighbor: &NetNeighborRecord) {
        let ip = ip_from_parts(neighbor.family, neighbor.addr);
        let node = match self.hosts.get(&ip) {
            Some(&named) => Some(named),
            None if neighbor.mac.is_some() => self.neighbor_node(ip),
            None => None,
        };
        let Some(node) = node else {
            return;
        };
        if let Some(mac) = neighbor.mac {
            self.map.set_mac(node, mac);
        }
        self.map.set_fact(node, "neighbor", neighbor.state.name());
        if neighbor.state == NetNeighborState::Reachable {
            self.map.set_liveness(node, Liveness::Reachable);
        }
        self.place(node, neighbor.interface, ip);
    }

    /// A fresh node for a neighbour no other source has named.
    fn neighbor_node(&mut self, ip: IpAddr) -> Option<NodeId> {
        let node = self
            .map
            .intern(NodeKey::Neighbour(ip), NodeKind::Neighbour, self.now_ns)?;
        self.name_host(node, ip);
        Some(node)
    }

    /// Give host `node` its address, and its label: the administrator's DNS
    /// name for `addr`, else what the segment calls it, else the address.
    fn name_host(&mut self, node: NodeId, addr: IpAddr) {
        self.map.add_addr(node, addr);
        let dns = self.inventory.dns_names.get(&addr).and_then(Option::as_ref);
        let local = self.inventory.segment_names.get(&addr);
        if let Some(name) = dns {
            self.map.set_fact(node, "dns name", name);
        }
        if let Some(name) = local {
            self.map.set_fact(node, "local name", name);
        }
        if let Some(name) = dns.or(local) {
            self.map.set_label(node, name);
        } else {
            let (family, bytes) = address_parts(addr);
            self.map.set_label(node, &render_ip(family, &bytes));
        }
    }

    /// A service under the node at one of its addresses — a router, a
    /// neighbour, or this machine — a neighbour made for it when only
    /// discovery knows the host, or its interface until its host's addresses
    /// are known.
    fn service(&mut self, service: &'a AdvertisedService) {
        let owner = service
            .addresses
            .iter()
            .find_map(|addr| self.host_at(*addr))
            .or_else(|| {
                let addr = *service.addresses.first()?;
                self.advertised_host(service.interface, addr)
            })
            .or_else(|| self.interface_node(service.interface));
        let Some(owner) = owner else {
            return;
        };
        let key = NodeKey::Service(format!("{}.{}", service.instance, service.service));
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

    /// Infer what each host is from everything the sources said of it, fold in
    /// the active probe's reachability, and name the organisation its hardware
    /// address was assigned to.
    fn classify(&mut self) {
        let inventory = self.inventory;
        let hosts: Vec<HostToClassify> = self
            .map
            .nodes()
            .iter()
            .filter(|node| is_host(node.kind))
            .map(|node| HostToClassify {
                id: node.id,
                mac: node.mac,
                liveness: node.liveness,
                reach: inventory.reachability.of(&node.addrs),
            })
            .collect();
        for HostToClassify {
            id,
            mac,
            liveness,
            reach,
        } in hosts
        {
            let vendor = mac
                .and_then(assigned_oui)
                .and_then(|oui| inventory.vendors.get(&oui))
                .map(String::as_str);
            if let Some(vendor) = vendor {
                self.map.set_fact(id, "vendor", vendor);
            }
            if let Some(reach) = &reach {
                if reach.live {
                    self.map.set_liveness(id, Liveness::Reachable);
                } else if liveness == Liveness::Unknown && mac.is_none() {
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
                reply_ttl: reach.as_ref().and_then(|reach| reach.reply_hop_limit),
                open_ports: reach
                    .as_ref()
                    .map_or(&[], |reach| reach.open_ports.as_slice()),
            });
            self.map.set_classification(id, classification, evidence);
        }
    }

    /// The node already standing for the host at `addr`.
    fn host_at(&self, addr: IpAddr) -> Option<NodeId> {
        if self.local_addrs.contains(&addr) {
            return self.local;
        }
        self.hosts
            .get(&addr)
            .copied()
            .or_else(|| self.map.id_for(&NodeKey::Neighbour(addr)))
    }

    /// A neighbour no source but discovery named.
    fn advertised_host(&mut self, iface: InterfaceName, addr: IpAddr) -> Option<NodeId> {
        let node = self.neighbor_node(addr)?;
        self.map.set_liveness(node, Liveness::Advertised);
        self.place(node, iface, addr);
        Some(node)
    }

    /// A host that answered a probe, drawn though the neighbour cache has let
    /// go of it since.
    fn answered(&mut self, Target { addr, interface }: Target) {
        if self.host_at(addr).is_none() {
            if let Some(node) = self.neighbor_node(addr) {
                self.place(node, interface, addr);
            }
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
