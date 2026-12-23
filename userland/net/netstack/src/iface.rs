//! The interface table: one `lib/net` [`Stack`] per managed NIC, plus
//! the frame-ring glue that pumps frames between the engine and a
//! link-layer driver (`plans/NETWORK.md` §2.2).
//!
//! The table is the service's single source of truth for interface
//! identity: an interface is named by its admin-chosen alias
//! (`wan`, `lan0` — never a discovery-order name), carries exactly one
//! protocol engine, and is observed through the typed record types the
//! `netstack-v1` protocol defines. All protocol behaviour lives in the
//! pure engine; this module only owns, names, and feeds it.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;

use tairix_abi::driver::net::{
    Attachment, DeviceFacts, LinkMedium, LinkState, MacAddress, McastFilter, NetOffloads,
};
use tairix_abi::driver::net_channel::RxFilterPolicy;
use tairix_abi::driver::net_ring::{FrameOffload, FrameRing, FrameRings, LinkReport, RingGeometry};
use tairix_abi::net_ipc::{
    address_parts, is_unicast, validate_if_name, DiscoveryPosture, NetAddrFamily, NetAddrState,
    NetBondConfigMsg, NetBondMemberRecord, NetBondMode, NetCounters, NetIfAddr, NetIfKind,
    NetInterfaceConfigMsg, NetInterfaceCountersRecord, NetInterfaceFactsRecord,
    NetInterfaceRatesRecord, NetInterfaceStateRecord, NetIpv4Config, NetIpv6Config,
    NetNeighborRecord, NetNeighborState, NetRouteOrigin, NetRouteRecord, NetServerAddr,
    NetworkSettings, IF_NAME_LEN, MAX_RESOLVER_SERVERS, NET_IF_MAX_ADDRS,
};
use tairix_abi::{Duration64, Errno, MAX_TIME_SERVERS};
use tairix_hash::HashSeed;
use tairix_log::Doubling;
use tairix_net::addr::{needs_zone, Ecn, IpAddr, Ipv4Addr, Ipv6Addr};
use tairix_net::bond::{flow_hash, Bond, BondConfig, BondEvent, BondMode, MemberId};
use tairix_net::iface::{
    eui64_interface_id, AddrError, AddrOrigin, IfaceConfig, RandomSource,
    MAX_RTR_SOLICITATION_DELAY,
};
use tairix_net::internet_checksum;
use tairix_net::neigh::{self, NeighborState};
use tairix_net::rate::{RateCounters, RateMeter, RateSelector};
use tairix_net::stack::{
    EchoProbe, LeasedServers, Rejoin, RouteKind, RxMeta, SendError, Stack, StackConfig, StackEvent,
    StackOutput, TxFrame, TxOffload, MULTICAST_GROUPS_AVAILABLE,
};
use tairix_net::tcp::TcpSegmentMeta;

use crate::channel::FrameService;

/// The internal role an interface-table entry plays in link aggregation.
///
/// A bond is a virtual interface that owns the addresses, routes, and
/// neighbour cache; its members are the physical NICs that carry its
/// frames but hold no addresses of their own. A plain interface is
/// [`BondRole::None`].
#[derive(Clone, Debug, Default)]
enum BondRole {
    /// Not part of any bond (a plain interface or the loopback).
    #[default]
    None,
    /// A bond virtual interface: the [`Bond`] decision engine and the
    /// declared member aliases (in configured order). The owning
    /// [`Interface`]'s [`Stack`] is the bond's own stack.
    Bond {
        /// The link-aggregation decision engine.
        engine: Bond,
        /// The declared member aliases, in configured order.
        members: Vec<[u8; IF_NAME_LEN]>,
    },
    /// A member NIC enrolled in the named bond. Its own [`Stack`] is
    /// dormant (address-less); received frames fold into the bond's stack
    /// and it refuses direct address assignment.
    Member {
        /// The bond alias this NIC is enrolled in.
        bond: [u8; IF_NAME_LEN],
    },
}

/// Frames produced for one or more interfaces, each batch tagged by the
/// interface alias that emitted it, for the caller to queue onto that
/// interface's TX ring. The one definition every egress helper
/// ([`Netstack::originate`], the multicast join/leave paths) returns.
pub type FrameBatch = Vec<([u8; IF_NAME_LEN], Vec<TxFrame>)>;

/// Spare frame batches a [`Netstack`] keeps: a send's own and the one
/// carrying it are all a steady stream of sends holds at once.
const SPARE_BATCHES: usize = 2;

/// The loopback interface's name.
pub const LOOPBACK_NAME: [u8; IF_NAME_LEN] = {
    let mut name = [0u8; IF_NAME_LEN];
    name[0] = b'l';
    name[1] = b'o';
    name
};

/// The loopback interface's device: nothing on it crosses a wire, so a sent
/// segment's checksum is left unfolded and a received one is not checked.
const LOOPBACK_OFFLOADS: NetOffloads = match NetOffloads::from_bits(
    NetOffloads::TX_CSUM_TCP.bits() | NetOffloads::RX_CSUM_VALIDATED.bits(),
) {
    Ok(set) => set,
    // Unreachable: both bits are defined, and a bit that were not would fail
    // const evaluation, never a running service.
    Err(_) => panic!("every loopback offload bit is defined"),
};

/// The bytes the loopback interface holds between a send and the pass that
/// delivers it, as a ring holds a device's frames: a frame past it is
/// dropped and counted, and its transport recovers it as from any loss.
pub(crate) const LOOPBACK_QUEUE_BYTES: usize = 4 << 20;

/// The frames sent on the loopback interface and not yet received.
#[derive(Debug, Default)]
struct LoopbackQueue {
    frames: VecDeque<Vec<u8>>,
    bytes: usize,
    dropped: u64,
}

impl LoopbackQueue {
    fn push(&mut self, frame: Vec<u8>) {
        if self.bytes + frame.len() > LOOPBACK_QUEUE_BYTES || self.frames.try_reserve(1).is_err() {
            self.dropped += 1;
            return;
        }
        self.bytes += frame.len();
        self.frames.push_back(frame);
    }

    fn pop(&mut self) -> Option<Vec<u8>> {
        let frame = self.frames.pop_front()?;
        self.bytes -= frame.len();
        Some(frame)
    }
}

/// What a bond mutation did: the frames to transmit, what its stack reported,
/// and the transitions to audit.
///
/// The transitions are separate from the frames because they are not the
/// same fact: a bond holding no announceable address (none yet, or an IPv6
/// address still in DAD) announces nothing, and one losing its last member
/// cannot announce at all, yet both moved and both must be auditable.
///
/// The flags are a folded set rather than one event because
/// [`Netstack::advance_bonds`] sweeps every bond in one call.
#[derive(Debug, Default)]
pub struct BondChange {
    /// Frames to transmit, each tagged by the member it egresses on.
    pub announcements: FrameBatch,
    /// What a bond's stack reported while it rejoined, each tagged by the
    /// bond.
    pub events: Vec<([u8; IF_NAME_LEN], StackEvent)>,
    /// A bond acquired its first eligible member: a bring-up, not a
    /// failover.
    pub came_up: bool,
    /// A bond's transmit path moved between members while it was already
    /// transmitting: a failover, or a deliberate failback.
    pub path_changed: bool,
    /// A bond lost its last eligible member; its transmit fails closed.
    pub went_down: bool,
}

impl BondChange {
    /// Fold another change in.
    pub fn merge(&mut self, mut other: Self) {
        self.announcements.append(&mut other.announcements);
        self.events.append(&mut other.events);
        self.came_up |= other.came_up;
        self.path_changed |= other.path_changed;
        self.went_down |= other.went_down;
    }
}

/// The rename [`Netstack::apply_interface_config`] performed:
/// `Some((old_name, new_name))` when the matched interface was renamed to
/// its admin alias, else `None`. The service layer uses it to retarget the
/// interface's bound driver channel (keyed by name).
pub type IfaceRename = Option<([u8; IF_NAME_LEN], [u8; IF_NAME_LEN])>;

/// Publish `policy` to this channel's device, when it has changed.
///
/// Compared against the last published value rather than tracked by a
/// revision counter: the policy is a small `Copy` value, the comparison is
/// far cheaper than the IPC it avoids, and there is no second piece of
/// state that could fall out of step with the addresses it describes.
fn push_rx_filter<F: FrameService>(channel: &mut Interface, policy: &RxFilterPolicy, fs: &mut F) {
    // Recorded on the *channel's* interface, not the stack's: a bond's two
    // members share one stack, so a record kept there would let the first
    // member pumped mark the policy pushed and the second never receive it.
    if channel.pushed_rx_filter.as_ref() == Some(policy) {
        return;
    }
    // A refusal leaves the recorded policy alone, so the next pump retries.
    // Until it lands the driver keeps its previous (wider) filter, which
    // can only cost work, never a frame.
    if fs.set_rx_filter(*policy).is_ok() {
        channel.pushed_rx_filter = Some(*policy);
    }
}

/// Program `channel`'s device filter with the groups the `target` engine
/// needs when they have changed since the last successful push, returning the
/// set's size when the device refused it.
///
/// A device that does no group filtering is never called, so an unfiltered
/// channel costs no IPC per pump; otherwise the set is pushed only when the
/// engine's multicast revision has moved. A refusal is audited by the caller,
/// since the groups that did not fit are no longer delivered, and leaves the
/// revision unrecorded so the next pump retries.
///
/// The groups are the stack target's and the record of what the device was
/// last sent is the channel's: a bond's members share one engine, and a
/// record kept on the bond would let the first member pumped stand in for
/// every other.
fn push_multicast<F: FrameService>(
    interfaces: &mut [Interface],
    target: usize,
    channel: usize,
    fs: &mut F,
    scratch: &mut Vec<MacAddress>,
) -> Option<usize> {
    if matches!(
        interfaces[channel].facts.multicast_filter,
        McastFilter::Unfiltered
    ) {
        return None;
    }
    let revision = interfaces[target].stack.multicast_revision();
    if interfaces[channel].pushed_multicast == Some(revision) {
        return None;
    }
    interfaces[target].stack.multicast_macs(scratch);
    match fs.set_multicast_groups(scratch) {
        Ok(()) => {
            interfaces[channel].pushed_multicast = Some(revision);
            None
        }
        Err(_) => Some(scratch.len()),
    }
}

/// One logical interface's link, for one address family, as
/// [`Netstack::publish_links`] last saw it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PublishedLink {
    /// The interface's alias.
    pub name: [u8; IF_NAME_LEN],
    /// The family.
    pub family: NetAddrFamily,
    /// Whether the family can speak on it: the link is up and the interface
    /// holds a source address of the family.
    pub up: bool,
    /// The epoch of its last change.
    pub epoch: u64,
}

/// The families every logical interface's link is published for.
const FAMILIES: [NetAddrFamily; 2] = [NetAddrFamily::V4, NetAddrFamily::V6];

/// One interface as [`Netstack::publish_state`] last saw it: its link and
/// addresses, and the servers its leases name, which a renewal can change on
/// their own.
#[derive(Copy, Clone, Debug, PartialEq)]
struct PublishedState {
    record: NetInterfaceStateRecord,
    leased: LeasedServers,
}

/// What one [`Netstack::service_interface`] pump produced.
///
/// The engine events the pump routes to the socket layer, and a bond member's
/// new link state. The driver states its link and attachment on every report:
/// a plain interface's pump follows them itself, while a member's link is its
/// bond's to act on — a failover's announcement leaves by another member — so
/// the service layer hands it to [`Netstack::on_link_change`].
#[derive(Debug)]
pub struct ServiceOutcome {
    /// The typed engine events the pump reported.
    pub events: Vec<StackEvent>,
    /// The logical interface whose stack raised `events`: the serviced
    /// channel itself, or the bond a member channel carries frames for.
    pub interface: [u8; IF_NAME_LEN],
    /// What became of a bond member's link since the state recorded before
    /// this pump, `Some` only when anything did.
    pub member_link: Option<MemberLink>,
    /// How many group addresses the device refused to admit, `Some` only
    /// when this pump tried to reprogram its filter and it would not fit.
    /// The service audits it; reception of the groups that did not fit is
    /// genuinely lost, so it is never silent.
    pub multicast_refused: Option<usize>,
}

/// A pump that stopped short, and what it had gathered by then: the events an
/// engine raised before the step that failed are the socket layer's however
/// the doorbell ended.
#[derive(Debug)]
pub struct PumpError {
    /// Why the pump stopped.
    pub errno: Errno,
    /// What it had gathered.
    pub outcome: ServiceOutcome,
}

/// What a pump found of a bond member's link, for its bond to act on.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MemberLink {
    /// The link is now in this state.
    Now(LinkState),
    /// The link went down and came back, on a new attachment, between two
    /// reports.
    Bounced,
}

impl MemberLink {
    /// The link states the bond is told, in order.
    #[must_use]
    pub const fn states(self) -> &'static [LinkState] {
        match self {
            Self::Now(LinkState::Up) => &[LinkState::Up],
            Self::Now(LinkState::Down) => &[LinkState::Down],
            Self::Bounced => &[LinkState::Down, LinkState::Up],
        }
    }
}

/// What the caller already knows about a device before a pump runs.
///
/// A driver harvests received frames into the shared ring on its own device
/// interrupt and states what it saw in the notify that wakes the stack, so a
/// pump driven by one starts already knowing the link and whether the driver
/// is holding its completion source masked. That is what lets a pure receive
/// cost no doorbell at all. A timer- or admin-driven pump knows neither and
/// passes [`Default`].
#[derive(Copy, Clone, Debug, Default)]
pub struct ServiceHint {
    /// The driver saw its link change. This pump must doorbell to learn the
    /// link from the reply, which is ordered with every other report the
    /// stack asks for, so a notify that waited in the port never sets an
    /// older link over a newer one.
    pub link_changed: bool,
    /// This pump must doorbell after draining even with nothing to transmit:
    /// the driver masked its completion source, which stays masked until a
    /// doorbell releases it, or a pump before this one was turned away with
    /// work left for the device.
    pub doorbell: bool,
    /// The device's cumulative receive-pre-filter count the notify carried.
    /// A pure receive rings no doorbell, so this is the only report of it
    /// the stack ever sees on the interrupt path — without it
    /// `stats:net/<iface>/rx.filtered` would sit frozen at whatever the
    /// last transmit happened to observe.
    pub filtered: Option<u64>,
}

impl ServiceHint {
    /// What this hint and a `later` one demand together: either's doorbell,
    /// and the larger count, since a count only grows.
    #[must_use]
    pub fn join(self, later: Self) -> Self {
        Self {
            link_changed: self.link_changed || later.link_changed,
            doorbell: self.doorbell || later.doorbell,
            filtered: match (self.filtered, later.filtered) {
                (Some(earlier), Some(later)) => Some(earlier.max(later)),
                (earlier, later) => later.or(earlier),
            },
        }
    }

    /// Whether a pump must doorbell for this hint.
    #[must_use]
    pub const fn demands_doorbell(&self) -> bool {
        self.link_changed || self.doorbell
    }

    /// This hint for the first pump of a channel that answers again after it
    /// stopped serving: nothing recorded the link while it was gone, so it is
    /// learned afresh from the driver's reply.
    #[must_use]
    pub const fn after_loss(self) -> Self {
        Self {
            link_changed: true,
            ..self
        }
    }

    /// This hint for the pump that retries one a driver turned away, which
    /// may have left frames in the transmit ring: it owes the doorbell.
    #[must_use]
    pub const fn after_refusal(self) -> Self {
        Self {
            doorbell: true,
            ..self
        }
    }
}

/// Whether `error`, from pumping a channel, is a momentary refusal the next
/// wake may not meet: the driver busy or slow, or the stack short of memory.
/// Any other means no driver serves the channel as it was attached.
#[must_use]
pub const fn pump_retries(error: Errno) -> bool {
    matches!(
        error,
        Errno::WouldBlock | Errno::Busy | Errno::TimedOut | Errno::OutOfMemory
    )
}

/// When a serve loop next owes a sweep, in nanoseconds since boot: the
/// earliest of the engines' and the streams' next `deadlines` and the
/// `retries` owed to pumps a driver turned away. The loop sweeps on any wake
/// at or past it, so a wait-set that never goes quiet starves none of them.
#[must_use]
pub fn sweep_due(
    deadlines: [Option<Duration64>; 2],
    retries: impl IntoIterator<Item = u64>,
) -> Option<u64> {
    deadlines
        .into_iter()
        .flatten()
        .map(|deadline| deadline.saturating_total_nanos())
        .chain(retries)
        .min()
}

/// The interface identifier an interface's addresses form from while its
/// frames carry `mac`.
fn interface_identifier(mac: MacAddress) -> [u8; 8] {
    eui64_interface_id(*mac.as_octets())
}

/// The attachment an interface's addresses, leases and learned state were
/// built on.
#[derive(Copy, Clone, Debug)]
struct Joined {
    attachment: Attachment,
    mac: MacAddress,
}

impl Joined {
    fn of(facts: &DeviceFacts) -> Self {
        Self {
            attachment: facts.attachment,
            mac: facts.mac,
        }
    }

    /// What moving onto the attachment `facts` report is to this one: a
    /// roam straight on within the network, a fresh start on another
    /// network or from another address, else a network to check again.
    fn rejoin_to(&self, facts: &DeviceFacts) -> Rejoin {
        let (was, now) = (self.attachment.to.network, facts.attachment.to.network);
        if facts.mac != self.mac || (was != 0 && now != 0 && was != now) {
            return fresh(facts.mac);
        }
        let next = facts.attachment.generation == self.attachment.generation.wrapping_add(1);
        if facts.attachment.to.roam && next && now != 0 && now == was {
            Rejoin::Roam
        } else {
            Rejoin::Revalidate
        }
    }
}

/// A fresh start with frames carrying `mac`.
fn fresh(mac: MacAddress) -> Rejoin {
    Rejoin::Fresh {
        mac,
        interface_id: interface_identifier(mac),
    }
}

/// What an interface was last configured to be. Its families are in effect
/// only while the stack-wide policy enables them, and not at all while it is
/// a bond's member.
#[derive(Copy, Clone)]
struct Configured {
    /// How it takes an IPv4 address, or `None` before anything said.
    ipv4: Option<NetIpv4Config>,
    /// How it takes its IPv6 addresses.
    ipv6: NetIpv6Config,
    /// The link MTU it was given, or `0` for its device's own.
    mtu: u16,
}

impl Configured {
    /// An interface nothing has configured.
    const NOTHING: Self = Self {
        ipv4: None,
        ipv6: NetIpv6Config::Slaac,
        mtu: 0,
    };
}

/// What a device reports across one pump: its cumulative pre-filter and
/// missed counts, once anything has carried them, and its live link.
struct Heard {
    filtered: Option<u64>,
    missed: Option<u64>,
    link: LinkReport,
}

impl Heard {
    /// Ring the doorbell and take what its reply reports: its link supersedes
    /// whatever was heard before, and its counts, which only grow over a
    /// channel's life, can raise what was heard but never lower it.
    fn ring<F: FrameService>(&mut self, fs: &mut F) -> Result<(), Errno> {
        let report = fs.service()?;
        self.filtered = Some(
            self.filtered
                .map_or(report.filtered, |f| f.max(report.filtered)),
        );
        self.missed = Some(self.missed.map_or(report.missed, |m| m.max(report.missed)));
        self.link = report.link_report();
        Ok(())
    }
}

/// Links one pump follows at most: a bound against a driver whose every reply
/// reports another.
const LINK_FOLLOWS_MAX: usize = 4;

/// Whether both device addresses were chosen by drivers, as locally
/// administered addresses are, rather than given the device: each names only
/// its driver's life, so two such addresses can be one device's.
fn chosen_by_drivers(one: MacAddress, other: MacAddress) -> bool {
    one.is_local() && other.is_local()
}

/// Whether `link` is news to `channel`: not the link it recorded, or up while
/// the stack has joined nothing on it.
fn link_is_news(channel: &Interface, link: LinkReport) -> bool {
    link != channel.facts.link_report() || (channel.joined.is_none() && link.link == LinkState::Up)
}

/// One managed interface: its admin-chosen alias, link kind, and the
/// per-interface dual-stack protocol engine.
pub struct Interface {
    name: [u8; IF_NAME_LEN],
    kind: NetIfKind,
    /// The device's facts as last reported.
    facts: DeviceFacts,
    /// The attachment [`Self::stack`]'s state was built on; a link up on any
    /// other is followed by a rejoin. `None` once a device returned: nothing
    /// the stack holds is known to belong to where it now is.
    joined: Option<Joined>,
    stack: Stack,
    /// The tickless windowed-throughput meter (`stats:net/<iface>/…`).
    rates: RateMeter,
    /// This entry's link-aggregation role (plain, bond, or member).
    role: BondRole,
    /// What it was last configured to be.
    configured: Configured,
    /// The NIC's stable hardware location — the register-window base of
    /// the device manager's matched hardware-tree node — or `0` when none
    /// was resolved (a software bond, or a device with no register window).
    /// A `network.conf` `<iface>.match.node` binding selects this interface
    /// by it, independent of MAC or discovery order.
    node_location: u64,
    /// The statically configured recursive DNS servers for this interface
    /// (`<iface>.dns.servers`), in declared order — the last value the
    /// device manager delivered, empty when none. They join this
    /// interface's DHCP-learned servers in [`Netstack::resolver_servers`].
    static_dns: Vec<NetServerAddr>,
    /// The engine multicast revision last successfully programmed into the
    /// device's group filter, or [`None`] while nothing has been programmed.
    /// The pump reprograms only when the engine's revision moves off this.
    pushed_multicast: Option<u64>,
    /// The receive pre-filter policy last accepted by this interface's
    /// device, so an unchanged address set costs no IPC.
    pushed_rx_filter: Option<RxFilterPolicy>,
    /// This entry's *own device's* cumulative pre-filter count, as of the
    /// last report or notify seen. Stored rather than accumulated because
    /// the device counter is itself cumulative — a report this stack never
    /// asked for is not lost.
    ///
    /// Recorded on the channel, like [`Self::pushed_rx_filter`] and for the
    /// same reason: a bond's members share one stack, so a count kept on
    /// the stack target would be overwritten by whichever member was pumped
    /// last. A bond reports the sum of its members'.
    rx_filtered: u64,
    /// What the interface's earlier channels' devices had shed, so its count
    /// runs on across a driver that restarts from zero.
    rx_filtered_earlier: u64,
    /// The frames the channel's device dropped for want of room, kept as
    /// [`Self::rx_filtered`] is.
    rx_missed: u64,
    /// What the interface's earlier channels' devices had dropped.
    rx_missed_earlier: u64,
    /// Packets refused for claiming to come from this host, which only the
    /// loopback interface carries.
    forged: u64,
    /// What link-local service discovery may do here: whether the discovery
    /// groups ride this interface at all, and whether this host announces on
    /// it.
    discovery: DiscoveryPosture,
}

impl Interface {
    /// Record a bond member's newest link report, answering what its bond is
    /// to be told: a link up on a new attachment went down and came back.
    fn heard_as_member(&mut self, link: LinkReport) -> Option<MemberLink> {
        let moved = link.attachment != self.facts.attachment.generation;
        self.facts.attachment.generation = link.attachment;
        match (self.facts.link, link.link) {
            (LinkState::Up, LinkState::Up) if moved => Some(MemberLink::Bounced),
            (was, now) if was != now => Some(MemberLink::Now(now)),
            _ => None,
        }
    }

    /// The frames its devices' receive pre-filters have shed.
    fn filtered(&self) -> u64 {
        self.rx_filtered_earlier.saturating_add(self.rx_filtered)
    }

    /// The frames its devices dropped for want of room.
    fn missed(&self) -> u64 {
        self.rx_missed_earlier.saturating_add(self.rx_missed)
    }

    /// What link-local service discovery may do on it.
    #[must_use]
    pub fn discovery(&self) -> DiscoveryPosture {
        self.discovery
    }

    /// The interface's admin-chosen alias, NUL-padded.
    #[must_use]
    pub fn name(&self) -> [u8; IF_NAME_LEN] {
        self.name
    }

    /// The device's facts as last reported.
    #[must_use]
    pub fn facts(&self) -> &DeviceFacts {
        &self.facts
    }

    /// Borrow the protocol engine (read-only observers).
    #[must_use]
    pub fn stack(&self) -> &Stack {
        &self.stack
    }

    /// Borrow the protocol engine mutably (diagnostic senders).
    pub fn stack_mut(&mut self) -> &mut Stack {
        &mut self.stack
    }

    /// This interface's live link and addresses, as the interface-state page
    /// and the network notice report them.
    fn state_record(&self) -> NetInterfaceStateRecord {
        let mut addrs = [NetInterfaceStateRecord::EMPTY_ADDR; NET_IF_MAX_ADDRS];
        // Bounded by NET_IF_MAX_ADDRS (8), so u8 holds it exactly.
        let mut count: u8 = 0;
        if let Some((addr, prefix)) = self.stack.iface().ipv4() {
            addrs[usize::from(count)] = NetIfAddr {
                family: NetAddrFamily::V4,
                prefix,
                state: NetAddrState::Preferred,
                addr: v4_bytes(addr),
                temporary: false,
            };
            count += 1;
        }
        for info in self.stack.iface().ipv6_addresses() {
            if usize::from(count) == NET_IF_MAX_ADDRS {
                break;
            }
            addrs[usize::from(count)] = NetIfAddr {
                family: NetAddrFamily::V6,
                prefix: info.prefix_len,
                state: if info.tentative {
                    NetAddrState::Tentative
                } else if info.deprecated {
                    NetAddrState::Deprecated
                } else {
                    NetAddrState::Preferred
                },
                addr: info.addr.octets(),
                temporary: matches!(info.origin, AddrOrigin::Temporary),
            };
            count += 1;
        }
        NetInterfaceStateRecord {
            name: self.name,
            kind: self.kind,
            link_up: self.link_up(),
            addr_count: count,
            addrs,
            discovery: self.discovery,
        }
    }

    /// Whether the link is up: a bond's when any member is eligible, a plain
    /// interface's as its device reported it.
    fn link_up(&self) -> bool {
        match &self.role {
            BondRole::Bond { engine, .. } => engine.is_up(),
            _ => self.facts.link == LinkState::Up,
        }
    }

    /// Whether a datagram of `family` has a source to leave from.
    fn has_source(&self, family: NetAddrFamily) -> bool {
        match family {
            NetAddrFamily::V4 => self.stack.has_ipv4_source(),
            NetAddrFamily::V6 => self.stack.has_ipv6_source(),
        }
    }

    /// [`Self::link_up`] for a logical interface, or `None` for a bond member,
    /// which carries no datagrams and no memberships of its own.
    fn link_up_if_logical(&self) -> Option<bool> {
        (!matches!(self.role, BondRole::Member { .. })).then(|| self.link_up())
    }
}

/// A factory for each interface's randomness: its temporary addresses
/// (`net.ipv6.privacy`) and its IP identification counters.
///
/// Entropy lives at the service seam: the `Run` glue injects a factory backed
/// by the kernel CSPRNG and host tests a deterministic one. Each managed
/// [`Stack`] is given a fresh source drawn from this factory at construction.
pub type RandomFactory = Box<dyn FnMut() -> Box<dyn RandomSource>>;

/// A factory for per-interface DHCPv4 client randomness sources
/// (`<iface>.ipv4.method = dhcp`).
///
/// Like [`RandomFactory`], entropy lives at the service seam: the `Run`
/// glue injects a factory backed by the kernel CSPRNG, host tests a
/// deterministic one, and the pure `lib/net` engine only *calls* the
/// closure it is handed to draw the RFC 2131 transaction id and backoff
/// jitter. A fresh source is drawn each time an interface is (re-)configured
/// for DHCPv4 and handed to its [`Stack`] through [`Stack::enable_dhcp`].
pub type DhcpRngFactory = Box<dyn FnMut() -> Box<dyn FnMut() -> u32>>;

/// What [`Netstack::adopt_channel`] made of a new channel.
#[derive(Debug)]
pub struct Adopted {
    /// The interface it serves.
    pub name: [u8; IF_NAME_LEN],
    /// The interface was built over its device before: the device returned.
    pub returned: bool,
    /// What a returning member's bond makes of it.
    pub change: BondChange,
}

/// The service's interface table and the engine glue around it.
///
/// Grows on demand — an interface is added per discovered NIC, never
/// from a compile-time ceiling. Reply paging bounds what one IPC
/// answer carries; it never bounds how many interfaces exist.
pub struct Netstack {
    interfaces: Vec<Interface>,
    /// Stack-wide `net.*` policy (`plans/NETWORK.md` §6.2). Its safe
    /// default (both families on, SYN cookies `auto`) holds until an
    /// FS-capable component delivers the real `system.conf` policy over
    /// the `ApplyNetworkSettings` admin op; the delivered policy governs
    /// both interfaces added afterwards and, by re-application, every
    /// interface already present.
    settings: NetworkSettings,
    /// Reusable RX pump scratch, sized lazily to the widest ring
    /// slot — allocated once, never per pumped frame (hot path).
    scratch: Vec<u8>,
    /// Reusable engine output, passed to every [`Stack`] call so the
    /// pump reuses one set of frame/event buffers across frames instead
    /// of allocating a fresh output per call — the allocation-free hot
    /// path the engine's [`StackOutput`] contract provides.
    out: StackOutput,
    /// The events vector the last dispatched pump handed back, emptied, for
    /// the next pump to fill.
    spare_events: Vec<StackEvent>,
    /// Emptied frame batches that carried batches gave back, so a steady
    /// stream of sends builds its batches without allocating.
    spare_batches: Vec<FrameBatch>,
    /// Emptied frame vectors those batches' entries held, kept for the same
    /// reason.
    spare_frames: Vec<Vec<TxFrame>>,
    /// Injected source of RFC 8981 temporary-address randomness (see
    /// [`RandomFactory`]). Each managed [`Stack`] draws a fresh
    /// source from it at construction.
    random_factory: RandomFactory,
    /// Injected source of DHCPv4 client randomness (see
    /// [`DhcpRngFactory`]). A fresh source is drawn each time an interface
    /// is configured for DHCPv4 and handed to its [`Stack`].
    dhcp_rng_factory: DhcpRngFactory,
    /// Reusable buffer for the group-address set pushed to a filtering
    /// device — allocated once, rebuilt only when an engine's multicast
    /// revision moves.
    mcast_scratch: Vec<MacAddress>,
    /// The local datagram ports last published to every managed engine, and
    /// the scratch the next candidate set is built into. Two buffers rather
    /// than one so the compare needs no allocation: on a change the pair is
    /// swapped.
    datagram_ports: Vec<u16>,
    datagram_ports_scratch: Vec<u16>,
    /// Each logical interface's link as last published, in table order, and
    /// the scratch the next candidate set is built into. Compared rather than
    /// tracked, like [`Self::datagram_ports`], so no path that moves a link
    /// has to remember to say so.
    published_links: Vec<PublishedLink>,
    links_scratch: Vec<PublishedLink>,
    /// Advanced once for every link that moves, so each published link
    /// carries the epoch of its last change and a reader holding an older one
    /// knows it missed at least one edge, however many.
    link_epoch: u64,
    /// Every interface's state as last published, the scratch the next
    /// candidate is built into, and how many times it has changed: what the
    /// network notice announces. Compared rather than tracked, like the links.
    published_state: Vec<PublishedState>,
    state_scratch: Vec<PublishedState>,
    state_changes: u64,
    /// Every multicast group a socket holds, with how many socket
    /// memberships hold it. The one count: every interface's engine holds
    /// each listed group exactly once, whenever the interface arrived and
    /// whatever bond role it has held since.
    groups: Vec<(IpAddr, u32)>,
    /// The key every hash this service takes over input a remote peer chooses
    /// is drawn under: a bond's transmit flow hash, and each interface's
    /// neighbour-cache index. Injected like the randomness factories above,
    /// because a peer that could predict either would choose which bond
    /// member it lands on, or a set of addresses that all crowd one bucket.
    peer_hash_key: HashSeed,
    /// How many neighbours each interface holds ([`Self::sized_for`]).
    neighbor_capacity: usize,
    /// What the loopback interface's device holds.
    loopback: LoopbackQueue,
    /// Inbound echo requests answered, over every interface.
    echoes_served: Doubling,
}

impl Netstack {
    /// An empty table with the injected randomness factories (the service
    /// layer owns entropy): `random_factory` for each interface's own
    /// randomness, `dhcp_rng_factory` for the RFC 2131 DHCPv4 client
    /// (`<iface>.ipv4.method = dhcp`), and `peer_hash_key` for every hash
    /// taken over input a remote peer chooses.
    #[must_use]
    pub fn new(
        random_factory: RandomFactory,
        dhcp_rng_factory: DhcpRngFactory,
        peer_hash_key: HashSeed,
    ) -> Self {
        Self {
            interfaces: Vec::new(),
            settings: NetworkSettings::default(),
            scratch: Vec::new(),
            out: StackOutput::default(),
            spare_events: Vec::new(),
            spare_batches: Vec::new(),
            spare_frames: Vec::new(),
            random_factory,
            dhcp_rng_factory,
            mcast_scratch: Vec::new(),
            datagram_ports: Vec::new(),
            datagram_ports_scratch: Vec::new(),
            published_links: Vec::new(),
            links_scratch: Vec::new(),
            link_epoch: 0,
            published_state: Vec::new(),
            state_scratch: Vec::new(),
            state_changes: 0,
            groups: Vec::new(),
            peer_hash_key,
            neighbor_capacity: neigh::MIN_CAPACITY,
            loopback: LoopbackQueue::default(),
            echoes_served: Doubling::new(),
        }
    }

    /// This table with its interfaces' neighbour caches sized for a machine
    /// with `memory_bytes` of memory, rather than for the smallest.
    #[must_use]
    pub fn sized_for(mut self, memory_bytes: u64) -> Self {
        self.neighbor_capacity = neigh::capacity_for(memory_bytes);
        self
    }

    /// Number of managed interfaces.
    #[must_use]
    pub fn len(&self) -> usize {
        self.interfaces.len()
    }

    /// Whether no interface is managed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.interfaces.is_empty()
    }

    /// Add a managed interface over a device reporting `facts`, at hardware
    /// location `node_location`. Its kind is the device's medium, and its
    /// addresses form from the identifier of the address its frames carry.
    ///
    /// # Errors
    ///
    /// * [`Errno::OutOfRange`] — an invalid alias or device facts the
    ///   engine refuses.
    /// * [`Errno::AlreadyExists`] — the alias is already bound.
    pub fn add_interface(
        &mut self,
        name: [u8; IF_NAME_LEN],
        facts: DeviceFacts,
        node_location: u64,
        now: Duration64,
    ) -> Result<(), Errno> {
        let kind = match facts.medium {
            LinkMedium::Ethernet => NetIfKind::Ethernet,
            LinkMedium::Wireless => NetIfKind::Wireless,
        };
        let config = StackConfig::new(facts, interface_identifier(facts.mac), self.peer_hash_key);
        self.insert(name, kind, &config, node_location, now)
    }

    /// Add the loopback interface, [`LOOPBACK_NAME`]: the stack's own,
    /// carrying every packet this host sends to one of its own addresses.
    ///
    /// # Errors
    ///
    /// [`Errno::AlreadyExists`] — it is already present.
    pub fn add_loopback(&mut self, now: Duration64) -> Result<(), Errno> {
        let facts = DeviceFacts {
            medium: LinkMedium::Ethernet,
            mac: MacAddress([0; 6]),
            permanent: MacAddress([0; 6]),
            attachment: Attachment::default(),
            mtu: DeviceFacts::MAX_MTU,
            link: LinkState::Up,
            offloads: LOOPBACK_OFFLOADS,
            rx_queues: 1,
            max_tx_frame: RingGeometry::MAX_SLOT_CAPACITY,
            multicast_filter: McastFilter::Unfiltered,
        };
        // No packet on it leaves this host, so its identification needs no
        // secret start.
        let mut config = StackConfig::new(facts, [0; 8], self.peer_hash_key);
        config.iface = IfaceConfig::loopback();
        self.insert(LOOPBACK_NAME, NetIfKind::Loopback, &config, 0, now)
    }

    /// The engine for a new interface, under the current stack-wide policy:
    /// a disabled family forms no address (no link-local for v6) and the
    /// engine answers nothing for it, and each bring-up waits a random start
    /// delay so hosts that start together do not probe together.
    fn new_stack(&mut self, mut config: StackConfig, now: Duration64) -> Result<Stack, Errno> {
        config.ipv4_enabled = self.settings.ipv4_enabled;
        config.iface.ipv6_enabled = self.settings.ipv6_enabled;
        config.iface.privacy = self.settings.ipv6_privacy;
        config.neighbor_capacity = self.neighbor_capacity;
        if !config.iface.loopback {
            config.iface.max_start_delay = MAX_RTR_SOLICITATION_DELAY;
        }
        let random = (self.random_factory)();
        let mut stack = Stack::new(&config, random, now).map_err(|_| Errno::OutOfRange)?;
        self.adopt_published(&mut stack, now)?;
        Ok(stack)
    }

    fn insert(
        &mut self,
        name: [u8; IF_NAME_LEN],
        kind: NetIfKind,
        config: &StackConfig,
        node_location: u64,
        now: Duration64,
    ) -> Result<(), Errno> {
        validate_if_name(&name)?;
        if self.find(name).is_some() {
            return Err(Errno::AlreadyExists);
        }
        let stack = self.new_stack(*config, now)?;
        self.interfaces.push(Interface {
            name,
            kind,
            facts: config.facts,
            joined: Some(Joined::of(&config.facts)),
            stack,
            rates: RateMeter::new(),
            role: BondRole::None,
            configured: Configured::NOTHING,
            node_location,
            static_dns: Vec::new(),
            pushed_multicast: None,
            pushed_rx_filter: None,
            rx_filtered: 0,
            rx_filtered_earlier: 0,
            rx_missed: 0,
            rx_missed_earlier: 0,
            forged: 0,
            discovery: DiscoveryPosture::default(),
        });
        Ok(())
    }

    fn find(&self, name: [u8; IF_NAME_LEN]) -> Option<usize> {
        self.interfaces.iter().position(|i| i.name == name)
    }

    /// Whether the entry at `index` may be configured: neither an enrolled
    /// bond member, whose bond owns its addresses, nor the loopback
    /// interface, whose addresses are the stack's own.
    fn configurable(&self, index: usize) -> bool {
        let iface = &self.interfaces[index];
        !matches!(iface.role, BondRole::Member { .. }) && iface.kind != NetIfKind::Loopback
    }

    /// The current stack-wide `net.*` policy.
    #[must_use]
    pub fn settings(&self) -> NetworkSettings {
        self.settings
    }

    /// Apply a stack-wide `net.*` policy (`ApplyNetworkSettings`).
    ///
    /// Stores the policy so interfaces added later adopt it, and puts every
    /// interface already managed under it: disabling a family flushes its
    /// addresses and routes and stops its client so the interface answers
    /// nothing, enabling it brings back what the interface is configured to
    /// hold. Idempotent, so a redelivery of the same policy is a no-op. The
    /// SYN-cookie mode is read at `listen` time from [`Self::settings`], so
    /// it needs no per-interface re-application here.
    pub fn apply_settings(&mut self, settings: NetworkSettings, now: Duration64) {
        let held = core::mem::replace(&mut self.settings, settings);
        let families_moved = (held.ipv4_enabled, held.ipv6_enabled)
            != (settings.ipv4_enabled, settings.ipv6_enabled);
        for index in 0..self.interfaces.len() {
            if families_moved {
                // Only an interface whose IPv6 a duplicate link-local address
                // took down refuses, and it stays down as it was reported.
                let _ = self.readdress(index, now);
            }
            self.interfaces[index]
                .stack
                .set_privacy(settings.ipv6_privacy, now);
        }
    }

    /// Put the interface at `index` under what it is configured to be, as far
    /// as the stack-wide policy admits it. A bond's member holds no address:
    /// the bond does. Idempotent: what already runs is left running.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] when the engine refuses a static address or its
    /// gateway.
    fn readdress(&mut self, index: usize, now: Duration64) -> Result<(), Errno> {
        let Self {
            interfaces,
            settings,
            dhcp_rng_factory,
            ..
        } = self;
        let iface = &mut interfaces[index];
        let member = matches!(iface.role, BondRole::Member { .. });
        let configured = iface.configured;
        let stack = &mut iface.stack;
        if settings.ipv4_enabled && !member {
            apply_ipv4_config(stack, configured.ipv4, dhcp_rng_factory)?;
        } else {
            stack.set_ipv4_enabled(false);
        }
        if settings.ipv6_enabled && !member {
            apply_ipv6_config(stack, configured.ipv6, dhcp_rng_factory, now)?;
        } else {
            stack.set_ipv6_enabled(false, now);
        }
        Ok(())
    }

    /// Apply one managed interface's declarative configuration
    /// (`network.conf`, `plans/NETWORK.md` N9b-3-1), delivered by the
    /// device manager over the [`NetInterfaceConfigMsg`] admin message.
    ///
    /// The interface is located by its **stable hardware identity**, in
    /// precedence order: a MAC selector matches the interface whose device
    /// MAC matches (netstack is the only holder of each interface's MAC,
    /// from the driver's facts); else a hardware-node selector
    /// ([`NetInterfaceConfigMsg::match_node`]) matches the interface whose
    /// recorded hardware location — the register-window base of the device
    /// manager's matched hardware-tree node — equals it (the
    /// `<iface>.match.node` binding, independent of MAC and discovery
    /// order); else the message matches an interface
    /// already bearing the alias. A matched interface is *renamed* to the
    /// admin-chosen alias. An interface not yet present is
    /// [`Errno::NotFound`] — the caller retries when the driver binds — and
    /// an alias already taken by a *different* interface is
    /// [`Errno::AlreadyExists`].
    ///
    /// The whole message is validated ([`NetInterfaceConfigMsg::validate`])
    /// **before** any state is touched, so a refusal leaves the interface
    /// untouched — the application is atomic per interface. Re-applying the
    /// same configuration is idempotent: a static address already assigned
    /// is a success, not a duplicate error. A family the stack-wide policy
    /// disables stays disabled, and takes the addressing recorded for it here
    /// once the policy enables it.
    ///
    /// # Errors
    ///
    /// * [`Errno::OutOfRange`] — the message failed validation, or the
    ///   engine refused a validated field.
    /// * [`Errno::NotFound`] — no interface matched the selector.
    /// * [`Errno::AlreadyExists`] — the alias is bound to another
    ///   interface.
    ///
    /// On success returns the rename it performed, if any:
    /// `Some((old_name, new_name))` when the matched interface was renamed
    /// to its admin alias, else `None`. The caller (the service layer) uses
    /// it to retarget the interface's bound driver channel, whose stored
    /// name would otherwise still be the pre-rename one — leaving the
    /// renamed interface unpumpable (`service_interface` looks an interface
    /// up by name).
    pub fn apply_interface_config(
        &mut self,
        msg: &NetInterfaceConfigMsg,
        now: Duration64,
    ) -> Result<IfaceRename, Errno> {
        // Validate the whole message up front so the mutation below is
        // atomic: after this every engine call can only fail on a resource
        // limit the fresh config never reaches, so a partial apply is not
        // possible (fail closed, leave the interface untouched).
        msg.validate()?;
        // Locate the interface by its stable hardware identity — the device's
        // own address, never the one it sends from, which a radio changes per
        // network — else by the alias itself.
        let index = self
            .interfaces
            .iter()
            .position(|i| {
                if msg.names_by_alias() {
                    i.name == msg.alias
                } else {
                    msg.selects(i.facts.permanent.as_octets(), i.node_location)
                }
            })
            .ok_or(Errno::NotFound)?;
        if self.interfaces[index].kind == NetIfKind::Loopback {
            return Err(Errno::PermissionDenied);
        }
        // A bond member owns no addresses: the bond does. Refuse a direct
        // address assignment (static v4/v6, DHCPv4, or SLAAC) to an
        // enrolled member (fail closed) — the member is a pure frame
        // conduit. A disabled family is harmless (a member's families are
        // already disabled).
        if matches!(self.interfaces[index].role, BondRole::Member { .. }) {
            let assigns_address =
                matches!(msg.ipv4, NetIpv4Config::Static { .. } | NetIpv4Config::Dhcp)
                    || matches!(
                        msg.ipv6,
                        NetIpv6Config::Static { .. } | NetIpv6Config::Slaac | NetIpv6Config::Dhcp
                    );
            if assigns_address {
                return Err(Errno::PermissionDenied);
            }
        }
        // Rename a MAC-matched interface to its admin-chosen alias, unless
        // the alias is already taken by a *different* interface (fail
        // closed rather than collide two aliases). Report the rename so the
        // caller can retarget the interface's bound driver channel (whose
        // stored name is the pre-rename one).
        if self.find(msg.alias).is_some_and(|other| other != index) {
            return Err(Errno::AlreadyExists);
        }
        // The last refusal: a refused join leaves the interface as it was.
        self.set_discovery(index, msg.discovery, now)?;
        let mut renamed = None;
        if self.interfaces[index].name != msg.alias {
            let old = self.interfaces[index].name;
            self.interfaces[index].name = msg.alias;
            renamed = Some((old, msg.alias));
        }
        let iface = &mut self.interfaces[index];
        // Record the interface's statically configured DNS servers (the
        // last delivered list wins, empty when none), so the active
        // resolver set reflects the current config. Members carry none
        // (`netconfig` forbids a member DNS key; the message is empty).
        iface.static_dns = msg.dns.as_slice().to_vec();
        let configured = Configured {
            ipv4: Some(msg.ipv4),
            ipv6: msg.ipv6,
            mtu: msg.mtu,
        };
        let held = core::mem::replace(&mut iface.configured, configured);
        if held.mtu != configured.mtu {
            iface.stack.set_mtu(match configured.mtu {
                0 => iface.facts.mtu,
                mtu => u32::from(mtu),
            });
        }
        // A static IPv6 address is added beside whatever the family holds, so
        // one no longer configured goes only with the family.
        if matches!(held.ipv6, NetIpv6Config::Static { .. }) && held.ipv6 != configured.ipv6 {
            iface.stack.set_ipv6_enabled(false, now);
        }
        self.readdress(index, now)?;
        Ok(renamed)
    }

    /// Move the interface at `index` to `posture`, joining or leaving the
    /// discovery groups sockets hold as it lets them ride the interface.
    ///
    /// # Errors
    ///
    /// [`Errno::LimitExceeded`] when the engine refuses a group, leaving the
    /// posture as it was.
    fn set_discovery(
        &mut self,
        index: usize,
        posture: DiscoveryPosture,
        now: Duration64,
    ) -> Result<(), Errno> {
        let Self {
            interfaces, groups, ..
        } = self;
        let iface = &mut interfaces[index];
        let was_off = iface.discovery == DiscoveryPosture::Off;
        let now_off = posture == DiscoveryPosture::Off;
        let discovery_groups = || {
            groups
                .iter()
                .map(|&(group, _)| group)
                .filter(|&group| tairix_net::discovery_group_port(group).is_some())
        };
        if was_off && !now_off {
            for (joined, group) in discovery_groups().enumerate() {
                if iface.stack.join_multicast(group, now).is_err() {
                    for group in discovery_groups().take(joined) {
                        iface.stack.leave_multicast(group, now);
                    }
                    return Err(Errno::LimitExceeded);
                }
            }
        } else if now_off && !was_off {
            for group in discovery_groups() {
                iface.stack.leave_multicast(group, now);
            }
        }
        iface.discovery = posture;
        Ok(())
    }

    /// Borrow a managed interface by alias.
    #[must_use]
    pub fn interface(&self, name: [u8; IF_NAME_LEN]) -> Option<&Interface> {
        self.find(name).map(|i| &self.interfaces[i])
    }

    /// Borrow a managed interface mutably by alias.
    pub fn interface_mut(&mut self, name: [u8; IF_NAME_LEN]) -> Option<&mut Interface> {
        self.find(name).map(move |i| &mut self.interfaces[i])
    }

    /// The managed aliases, in table order.
    #[must_use]
    pub fn names(&self) -> Vec<[u8; IF_NAME_LEN]> {
        self.interfaces.iter().map(|i| i.name).collect()
    }

    /// Assign a static address to a named interface.
    ///
    /// # Errors
    ///
    /// * [`Errno::NotFound`] — no interface bears `name`.
    /// * [`Errno::PermissionDenied`] — the interface is an enrolled bond
    ///   member (it owns no addresses; the bond does) or the loopback
    ///   interface.
    /// * [`Errno::OutOfRange`] — the engine refused the address
    ///   (bad prefix, gateway off-subnet, table full).
    pub fn addr_add(
        &mut self,
        name: [u8; IF_NAME_LEN],
        family: NetAddrFamily,
        prefix: u8,
        addr: [u8; 16],
        now: Duration64,
    ) -> Result<(), Errno> {
        let index = self.find(name).ok_or(Errno::NotFound)?;
        if !self.configurable(index) {
            return Err(Errno::PermissionDenied);
        }
        let Interface {
            stack, configured, ..
        } = &mut self.interfaces[index];
        match family {
            NetAddrFamily::V4 => {
                stack
                    .set_ipv4_config(v4_of(addr), prefix, None)
                    .map_err(|_| Errno::OutOfRange)?;
                configured.ipv4 = Some(NetIpv4Config::Static {
                    addr: v4_of(addr).octets(),
                    prefix,
                    gateway: None,
                });
                Ok(())
            }
            NetAddrFamily::V6 => stack
                .add_ipv6_static(Ipv6Addr::from(addr), prefix, now)
                .map_err(|_| Errno::OutOfRange),
        }
    }

    /// Add a route through a named interface.
    ///
    /// # Errors
    ///
    /// * [`Errno::NotFound`] — no interface bears `name`.
    /// * [`Errno::PermissionDenied`] — the interface is an enrolled bond
    ///   member (it owns no routes; the bond does) or the loopback
    ///   interface.
    /// * [`Errno::OutOfRange`] — the engine refused the route.
    pub fn route_add(
        &mut self,
        name: [u8; IF_NAME_LEN],
        family: NetAddrFamily,
        prefix: u8,
        dest: [u8; 16],
        next_hop: Option<[u8; 16]>,
    ) -> Result<(), Errno> {
        let index = self.find(name).ok_or(Errno::NotFound)?;
        if !self.configurable(index) {
            return Err(Errno::PermissionDenied);
        }
        let stack = &mut self.interfaces[index].stack;
        match family {
            NetAddrFamily::V4 => stack
                .add_route_v4(v4_of(dest), prefix, next_hop.map(v4_of))
                .map_err(|_| Errno::OutOfRange),
            NetAddrFamily::V6 => stack
                .add_route_v6(Ipv6Addr::from(dest), prefix, next_hop.map(Ipv6Addr::from))
                .map_err(|_| Errno::OutOfRange),
        }
    }

    /// The whole table's live stack counters, one record per interface,
    /// from `offset` in table order.
    #[must_use]
    pub fn counters_records(&self, offset: u32, limit: u16) -> Vec<NetInterfaceCountersRecord> {
        self.interfaces
            .iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(|i| {
                let c = i.stack.counters();
                NetInterfaceCountersRecord {
                    name: i.name,
                    counters: NetCounters {
                        rx_frames: c.rx_frames,
                        rx_bytes: c.rx_bytes,
                        rx_dropped: c
                            .rx_dropped
                            .saturating_add(self.queue_drops_of(i))
                            .saturating_add(self.device_frames_of(i, Interface::missed))
                            .saturating_add(i.forged),
                        tx_frames: c.tx_frames,
                        tx_bytes: c.tx_bytes,
                        icmp_errors_sent: c.icmp_errors_sent,
                        icmp_errors_suppressed: c.icmp_errors_suppressed,
                        reassembly_expired: c.reassembly_expired,
                        pending_dropped: c.pending_dropped,
                        // A driver statistic, not a stack one: the pre-filter
                        // shed these before the stack ever saw them.
                        rx_filtered: self.device_frames_of(i, Interface::filtered),
                    },
                }
            })
            .collect()
    }

    /// The frames `iface`'s own queue refused: only the loopback interface's
    /// device is a queue of this service's.
    fn queue_drops_of(&self, iface: &Interface) -> u64 {
        if iface.kind == NetIfKind::Loopback {
            self.loopback.dropped
        } else {
            0
        }
    }

    /// A device's frame `count` to report for `iface`: its own device's, or
    /// for a bond the sum over its members' devices.
    ///
    /// A bond has no device of its own, and every other counter on its
    /// record already aggregates its members (they feed one stack), so a
    /// bond reporting one member's figure would be inconsistent with its own
    /// `rx_frames`. A member whose name no longer resolves contributes
    /// nothing rather than poisoning the total.
    fn device_frames_of(&self, iface: &Interface, count: fn(&Interface) -> u64) -> u64 {
        let BondRole::Bond { members, .. } = &iface.role else {
            return count(iface);
        };
        members
            .iter()
            .filter_map(|name| self.find(*name))
            .fold(0u64, |total, index| {
                total.saturating_add(count(&self.interfaces[index]))
            })
    }

    /// The whole table's live throughput rates over `window`, one record
    /// per interface, from `offset` in table order.
    ///
    /// Reading also records a fresh counter snapshot, so repeated polling
    /// builds a usable window even on an interface the frame pump is not
    /// otherwise servicing. Each record carries the window that *actually*
    /// elapsed for that interface (a just-created or long-idle interface
    /// reports a shorter — possibly zero — window rather than a fabricated
    /// figure).
    pub fn rates_records(
        &mut self,
        offset: u32,
        limit: u16,
        window: Duration64,
        now: Duration64,
    ) -> Vec<NetInterfaceRatesRecord> {
        self.interfaces
            .iter_mut()
            .skip(offset as usize)
            .take(limit as usize)
            .map(|i| {
                let current = rate_counters_of(&i.stack);
                i.rates.record(now, current);
                let rx_pps = i.rates.rate(now, current, window, RateSelector::RxPackets);
                let tx_pps = i.rates.rate(now, current, window, RateSelector::TxPackets);
                let rx_bps = i.rates.rate(now, current, window, RateSelector::RxBits);
                let tx_bps = i.rates.rate(now, current, window, RateSelector::TxBits);
                NetInterfaceRatesRecord {
                    name: i.name,
                    // Every selector shares one baseline, so one window.
                    window: rx_pps.window,
                    rx_pps: rx_pps.value,
                    rx_bps: rx_bps.value,
                    tx_pps: tx_pps.value,
                    tx_bps: tx_bps.value,
                }
            })
            .collect()
    }

    /// Originate a UDP datagram from every interface that can carry it —
    /// or from the one `egress` names — returning the frames each produced
    /// tagged by interface alias so the caller can queue them onto that
    /// interface's TX ring.
    ///
    /// Egress selection is deterministic and per-link: interfaces are
    /// tried in table order. A **unicast** destination is sent out the
    /// first interface whose engine accepts it (one link reaches the
    /// destination); a **multicast** group is a per-link concept, so it is
    /// sent out *every* interface that accepts it. An interface's engine
    /// parks the datagram on neighbour resolution when needed, emitting the
    /// resolution frames now and the datagram once the neighbour answers —
    /// exactly the unicast echo behaviour.
    ///
    /// A named `egress` is the whole of the choice: that logical interface
    /// carries the datagram or it is refused, never another in its place. A
    /// link-local destination with none named goes out the one logical
    /// interface that can reach it.
    ///
    /// # Errors
    ///
    /// * [`Errno::NotFound`] — `egress` names no logical interface (a bond
    ///   member carries no datagrams of its own).
    /// * [`Errno::OutOfRange`] — a link-local destination names no link,
    ///   and more than one could carry it.
    /// * [`Errno::MessageTooLarge`] — the datagram is too large to fit or
    ///   fragment onto the path (an oversize IPv6 datagram is
    ///   source-fragmented) or overflows the length field, on an interface
    ///   that otherwise matched.
    /// * [`Errno::NetworkUnreachable`] — no interface has a route to the
    ///   destination, a usable source address, or an up link.
    /// * [`Errno::OutOfRange`] — the destination is not a legal datagram
    ///   destination (broadcast / unspecified).
    pub fn originate(
        &mut self,
        dest: IpAddr,
        source_port: u16,
        destination_port: u16,
        payload: &[u8],
        egress: Option<[u8; IF_NAME_LEN]>,
        now: Duration64,
    ) -> Result<FrameBatch, Errno> {
        self.check_logical(egress)?;
        let egress = self.egress_for(dest, egress, now)?;
        let multicast = match dest {
            IpAddr::V4(v4) => v4.is_multicast(),
            IpAddr::V6(v6) => v6.is_multicast(),
        };
        let mut batches = self.batch();
        // Remember the most specific refusal so a genuine "too large"
        // (actionable) is surfaced rather than masked as "unreachable".
        let mut deferred: Option<Errno> = None;
        let Self {
            interfaces,
            out,
            peer_hash_key,
            spare_frames,
            ..
        } = self;
        let peer_hash_key = *peer_hash_key;
        for iface in interfaces.iter_mut().filter(|iface| reaches(iface, egress)) {
            match iface
                .stack
                .send_datagram(dest, source_port, destination_port, payload, now, out)
            {
                Ok(()) => {
                    // A bond tags its egress by the member the flow selects
                    // (so the caller routes it onto a real channel); a plain
                    // interface tags by its own alias. A bond with no
                    // eligible member drops the frames (fail closed).
                    let flow = || flow_of(peer_hash_key, dest, source_port, destination_port);
                    if let Some(tag) = egress_tag(&iface.role, iface.name, flow) {
                        batches.push((tag, take_frames(out, spare_frames)));
                        if !multicast {
                            // One link carries a unicast datagram; stop.
                            break;
                        }
                    } else {
                        unsent(&mut iface.stack, &mut out.frames);
                        deferred = deferred.or(Some(Errno::NetworkUnreachable));
                    }
                }
                Err(SendError::TooLarge) => deferred = Some(Errno::MessageTooLarge),
                Err(SendError::NotUnicast) => return Err(Errno::OutOfRange),
                // No route / no source / link down on this interface: try
                // the next one, remembering the fail-closed default.
                Err(_) => deferred = deferred.or(Some(Errno::NetworkUnreachable)),
            }
        }
        if batches.is_empty() {
            self.recycle_batch(batches);
            return Err(deferred.unwrap_or(Errno::NetworkUnreachable));
        }
        Ok(batches)
    }

    /// Originate an ICMP/`ICMPv6` echo request to the unicast `dest`,
    /// returning the frames the first interface that can reach it — or the
    /// one `egress` names, as for [`originate`](Self::originate) — produced
    /// tagged by its alias. An echo destination is always unicast, so the
    /// first accepting interface carries it and the search stops there.
    ///
    /// # Errors
    ///
    /// * [`Errno::NotFound`] — `egress` names no logical interface.
    /// * [`Errno::MessageTooLarge`] — the payload is too large to fit or
    ///   fragment onto the path (an oversize IPv6 request is
    ///   source-fragmented) on an interface that otherwise matched.
    /// * [`Errno::OutOfRange`] — the destination is not a legal echo target
    ///   (multicast / unspecified), or is link-local, names no link, and more
    ///   than one could carry it.
    /// * [`Errno::NetworkUnreachable`] — no interface has a route to the
    ///   destination, a usable source address, or an up link.
    pub fn originate_echo(
        &mut self,
        probe: &EchoProbe<'_>,
        egress: Option<[u8; IF_NAME_LEN]>,
        now: Duration64,
    ) -> Result<FrameBatch, Errno> {
        self.check_logical(egress)?;
        let egress = self.egress_for(probe.dest, egress, now)?;
        let mut deferred: Option<Errno> = None;
        let mut batch = self.batch();
        let Self {
            interfaces,
            out,
            peer_hash_key,
            spare_frames,
            ..
        } = self;
        let peer_hash_key = *peer_hash_key;
        for iface in interfaces.iter_mut().filter(|iface| reaches(iface, egress)) {
            match iface.stack.send_echo_request(probe, now, out) {
                Ok(()) => {
                    let flow =
                        || flow_of(peer_hash_key, probe.dest, probe.identifier, probe.sequence);
                    if let Some(tag) = egress_tag(&iface.role, iface.name, flow) {
                        batch.push((tag, take_frames(out, spare_frames)));
                        return Ok(batch);
                    }
                    unsent(&mut iface.stack, &mut out.frames);
                    deferred = deferred.or(Some(Errno::NetworkUnreachable));
                }
                Err(SendError::TooLarge) => deferred = Some(Errno::MessageTooLarge),
                Err(SendError::NotUnicast) => return Err(Errno::OutOfRange),
                // No route / no source / link down on this interface: try
                // the next, remembering the fail-closed default.
                Err(_) => deferred = deferred.or(Some(Errno::NetworkUnreachable)),
            }
        }
        self.recycle_batch(batch);
        Err(deferred.unwrap_or(Errno::NetworkUnreachable))
    }

    /// Originate one TCP segment from `source` out the interface named
    /// `name`, adding its frames to `tx` tagged by the channel they leave by,
    /// and answering that channel: the interface itself, or the bond member
    /// the connection's flow selects.
    ///
    /// A connected stream is bound to one egress interface and one local
    /// address for its life (chosen by [`egress_mss_for`](Self::egress_mss_for)
    /// and [`source_on`](Self::source_on) at connect), so every later
    /// segment — data, ACKs, retransmits — leaves through that link from that
    /// address, and through one bond member while it stays eligible.
    ///
    /// # Errors
    ///
    /// * [`Errno::NotFound`] — no interface bears `name` (its link is
    ///   gone; the caller drops the segment and the engine retransmits).
    /// * [`Errno::AddressUnavailable`] — the interface no longer holds
    ///   `source`: the connection can never send again.
    /// * [`Errno::NetworkUnreachable`] / [`Errno::MessageTooLarge`] — the
    ///   engine refused the segment (no route, link down, or a segment past
    ///   the path MTU), or a bond has no member to carry it.
    // Each argument is a field of the segment or of its emission; a carrier
    // struct would only spell them twice.
    #[allow(clippy::too_many_arguments)]
    pub fn send_tcp_on(
        &mut self,
        name: [u8; IF_NAME_LEN],
        source: IpAddr,
        dest: IpAddr,
        meta: &TcpSegmentMeta,
        payload: &[u8],
        gso_size: Option<u16>,
        ecn: Ecn,
        now: Duration64,
        tx: &mut FrameBatch,
    ) -> Result<[u8; IF_NAME_LEN], Errno> {
        let index = self.find(name).ok_or(Errno::NotFound)?;
        let Self {
            interfaces,
            out,
            peer_hash_key,
            spare_frames,
            ..
        } = self;
        let iface = &mut interfaces[index];
        let flow = || {
            flow_of(
                *peer_hash_key,
                dest,
                meta.source_port,
                meta.destination_port,
            )
        };
        let tag = egress_tag(&iface.role, iface.name, flow).ok_or(Errno::NetworkUnreachable)?;
        match iface
            .stack
            .send_tcp(source, dest, meta, payload, gso_size, ecn, now, out)
        {
            Ok(()) => {
                tag_frames(tx, tag, out.frames.drain(..), spare_frames);
                Ok(tag)
            }
            Err(SendError::TooLarge) => Err(Errno::MessageTooLarge),
            Err(SendError::NoSourceAddress) => Err(Errno::AddressUnavailable),
            Err(SendError::SourceTentative) => Err(Errno::WouldBlock),
            Err(_) => Err(Errno::NetworkUnreachable),
        }
    }

    /// The address a new connection out the interface named `name` to `dest`
    /// is opened from, and keeps for its life.
    #[must_use]
    pub fn source_on(&self, name: [u8; IF_NAME_LEN], dest: IpAddr) -> Option<IpAddr> {
        let index = self.find(name)?;
        self.interfaces[index].stack.source_for(dest)
    }

    /// The largest TCP super-segment payload a connection out the interface
    /// named `name` may batch for segmentation offload, or `0` when the
    /// interface is unknown or its device did not negotiate the offload
    /// (so the connection stays per-MSS). Seeds a new connection's
    /// [`TcpConfig::tso_max_payload`](tairix_net::tcp::conn::TcpConfig::tso_max_payload).
    #[must_use]
    pub fn tso_max_payload_on(&self, name: [u8; IF_NAME_LEN]) -> u16 {
        self.find(name)
            .map_or(0, |index| self.interfaces[index].stack.tso_max_payload())
    }

    /// Choose the egress interface for a new TCP connection to `dest` and
    /// return its alias together with the effective local maximum segment
    /// size ([`Stack::tcp_local_mss`]) for that interface and `dest`'s
    /// family: the `named` interface, or else the first that can reach
    /// `dest`.
    ///
    /// The connection is bound to this interface for its life, and the MSS
    /// seeds its [`TcpConfig`](tairix_net::tcp::conn::TcpConfig) so every
    /// segment fits the link before it is built (RFC 6691) — an IPv6 link's
    /// 40-byte header is accounted here, not discovered as a dropped
    /// full-size segment.
    ///
    /// A link-local `dest` with no interface named is reached over the one
    /// logical interface that can reach it.
    ///
    /// # Errors
    ///
    /// * [`Errno::NetworkUnreachable`] — no interface (or not the named one)
    ///   has a route, a usable source address, and an up link to `dest`.
    /// * [`Errno::OutOfRange`] — `dest` is link-local, no interface is
    ///   named, and more than one could reach it.
    pub fn egress_mss_for(
        &mut self,
        dest: IpAddr,
        named: Option<[u8; IF_NAME_LEN]>,
        now: Duration64,
    ) -> Result<([u8; IF_NAME_LEN], u16), Errno> {
        if let Some(name) = self.egress_for(dest, named, now)? {
            let iface = self.interface_mut(name).ok_or(Errno::NetworkUnreachable)?;
            return iface
                .stack
                .tcp_local_mss(dest, now)
                .map(|mss| (iface.name, mss))
                .ok_or(Errno::NetworkUnreachable);
        }
        for iface in self
            .interfaces
            .iter_mut()
            .filter(|iface| iface.kind != NetIfKind::Loopback)
        {
            if let Some(mss) = iface.stack.tcp_local_mss(dest, now) {
                return Ok((iface.name, mss));
            }
        }
        Err(Errno::NetworkUnreachable)
    }

    /// Whether a datagram to unicast `dest` has somewhere to go. A link-local
    /// more than one link could carry counts: each send to it names its link.
    pub fn reaches(&mut self, dest: IpAddr, now: Duration64) -> bool {
        self.egress_mss_for(dest, None, now) != Err(Errno::NetworkUnreachable)
    }

    /// Refuse a `named` egress that is no logical interface: a bond member
    /// carries nothing of its own.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`].
    fn check_logical(&self, named: Option<[u8; IF_NAME_LEN]>) -> Result<(), Errno> {
        let member = |iface: &Interface| matches!(iface.role, BondRole::Member { .. });
        match named {
            Some(name) if self.interface(name).is_none_or(member) => Err(Errno::NotFound),
            _ => Ok(()),
        }
    }

    /// The one interface that carries what is sent to `dest`: the loopback
    /// for this host's own addresses, else the `named` one, else `dest`'s
    /// [default zone](Self::default_zone). `None` leaves the choice to the
    /// caller's search.
    ///
    /// # Errors
    ///
    /// As [`Self::default_zone`].
    fn egress_for(
        &mut self,
        dest: IpAddr,
        named: Option<[u8; IF_NAME_LEN]>,
        now: Duration64,
    ) -> Result<Option<[u8; IF_NAME_LEN]>, Errno> {
        match self.local_route(dest).or(named) {
            Some(name) => Ok(Some(name)),
            None => self.default_zone(dest, now),
        }
    }

    /// The loopback interface, when `dest` is one of this host's own
    /// addresses: a packet to it never leaves the host, whichever
    /// interface holds the address and whichever one a caller named.
    fn local_route(&self, dest: IpAddr) -> Option<[u8; IF_NAME_LEN]> {
        (is_unicast(dest) && self.is_local(dest) && self.find(LOOPBACK_NAME).is_some())
            .then_some(LOOPBACK_NAME)
    }

    /// The default zone of a unicast `dest` that [needs one](needs_zone)
    /// (RFC 4007 §6): the one logical interface that could carry a unicast to
    /// it. Such an address names a host only within its zone, so where more
    /// than one link could carry it `dest` names no host in particular and is
    /// refused, never sent out whichever comes first. Any other destination
    /// needs no zone, and one no interface reaches is left to the caller's
    /// search to refuse.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] — `dest` needs a zone and more than one
    /// interface could reach it.
    fn default_zone(
        &mut self,
        dest: IpAddr,
        now: Duration64,
    ) -> Result<Option<[u8; IF_NAME_LEN]>, Errno> {
        if !needs_zone(dest) || matches!(dest, IpAddr::V6(v6) if v6.is_multicast()) {
            return Ok(None);
        }
        let mut reaching = self.interfaces.iter_mut().filter_map(|iface| {
            let logical =
                !matches!(iface.role, BondRole::Member { .. }) && iface.kind != NetIfKind::Loopback;
            (logical && iface.stack.tcp_local_mss(dest, now).is_some()).then_some(iface.name)
        });
        match (reaching.next(), reaching.next()) {
            (only, None) => Ok(only),
            (_, Some(_)) => Err(Errno::OutOfRange),
        }
    }

    /// Whether any managed interface owns the local address `addr` of
    /// `family` — the check a socket `bind` to a *specific* local address
    /// makes before accepting it (fail closed: an address no interface
    /// holds could never source a datagram).
    #[must_use]
    pub fn has_local_address(&self, family: NetAddrFamily, addr: [u8; 16]) -> bool {
        self.is_local(match family {
            NetAddrFamily::V4 => IpAddr::V4(v4_of(addr)),
            NetAddrFamily::V6 => IpAddr::V6(Ipv6Addr::from(addr)),
        })
    }

    /// Whether `addr` is one of this host's: held by an interface, or, while
    /// the loopback interface is present, anywhere in `127.0.0.0/8`.
    #[must_use]
    pub fn is_local(&self, addr: IpAddr) -> bool {
        if matches!(addr, IpAddr::V4(v4) if v4.is_loopback()) {
            return self.find(LOOPBACK_NAME).is_some();
        }
        self.interfaces.iter().any(|iface| match addr {
            IpAddr::V4(v4) => iface.stack.iface().ipv4().is_some_and(|(a, _)| a == v4),
            IpAddr::V6(v6) => iface
                .stack
                .iface()
                .ipv6_addresses()
                .any(|info| info.addr == v6),
        })
    }

    /// Whether `event`, received on `interface`, claims to come from this
    /// host when only the loopback interface carries this host's own
    /// traffic: a forgery that could otherwise reach a connection between
    /// two of its programs. Counted as a drop on the interface it arrived on.
    pub fn forged(&mut self, interface: [u8; IF_NAME_LEN], event: &StackEvent) -> bool {
        let source = match event {
            StackEvent::UdpDatagram { source, .. }
            | StackEvent::EchoReply { source, .. }
            | StackEvent::TcpSegment { source, .. } => *source,
            _ => return false,
        };
        if interface == LOOPBACK_NAME || !self.is_local(source) {
            return false;
        }
        if let Some(index) = self.find(interface) {
            self.interfaces[index].forged += 1;
        }
        true
    }

    /// Count one inbound echo request answered, returning the running total
    /// when it is due a record.
    pub fn echo_served(&mut self) -> Option<u64> {
        self.echoes_served.note();
        self.echoes_served.take_due()
    }

    /// Queue frames sent on the loopback interface for its next pass.
    pub fn queue_loopback(&mut self, frames: &mut Vec<TxFrame>) {
        for frame in frames.drain(..) {
            self.loopback.push(frame.bytes);
        }
    }

    /// Whether frames wait on the loopback interface.
    #[must_use]
    pub fn loopback_pending(&self) -> bool {
        !self.loopback.frames.is_empty()
    }

    /// One pass of the loopback interface: its due timers, then the frames
    /// queued when the pass began, received as a device delivers them. What
    /// its engine answers with waits for the next pass, so a conversation
    /// on it cannot hold the service. `None` without a loopback interface.
    pub fn service_loopback(&mut self, now: Duration64) -> Option<ServiceOutcome> {
        let index = self.find(LOOPBACK_NAME)?;
        let Self {
            interfaces,
            out,
            loopback,
            spare_events,
            ..
        } = self;
        let iface = &mut interfaces[index];
        let mut events = core::mem::take(spare_events);
        let due = iface
            .stack
            .next_deadline()
            .is_some_and(|at| at.saturating_total_nanos() <= now.saturating_total_nanos());
        if due {
            iface.stack.advance(now, out);
            events.append(&mut out.events);
            for frame in out.frames.drain(..) {
                loopback.push(frame.bytes);
            }
        }
        let delivered = RxMeta {
            checksum_validated: true,
        };
        for _ in 0..loopback.frames.len() {
            let Some(frame) = loopback.pop() else {
                break;
            };
            iface.stack.on_frame_meta(&frame, delivered, now, out);
            iface.stack.reclaim(frame);
            events.append(&mut out.events);
            for answer in out.frames.drain(..) {
                loopback.push(answer.bytes);
            }
        }
        iface.rates.record(now, rate_counters_of(&iface.stack));
        Some(ServiceOutcome {
            events,
            interface: LOOPBACK_NAME,
            member_link: None,
            multicast_refused: None,
        })
    }

    /// Record one more socket membership of `group`, joining it on every
    /// interface when it is the first, and return each logical interface's
    /// membership report tagged by alias.
    ///
    /// A bond member's own engine takes the join too, without reporting it:
    /// the member is silent on its link while enrolled, and if it is released
    /// it resumes as a host that already holds every group.
    ///
    /// # Errors
    ///
    /// * [`Errno::OutOfRange`] — `group` is not a multicast group.
    /// * [`Errno::LimitExceeded`] — the family already holds every group an
    ///   engine can, or `group` is held as often as the count can say.
    /// * [`Errno::OutOfMemory`] — the group table could not grow.
    pub fn join_multicast_all(
        &mut self,
        group: IpAddr,
        now: Duration64,
    ) -> Result<FrameBatch, Errno> {
        if !group.is_multicast() {
            return Err(Errno::OutOfRange);
        }
        if let Some((_, holders)) = self.groups.iter_mut().find(|(held, _)| *held == group) {
            *holders = holders.checked_add(1).ok_or(Errno::LimitExceeded)?;
            return Ok(FrameBatch::new());
        }
        let family = self
            .groups
            .iter()
            .filter(|(held, _)| held.is_ipv4() == group.is_ipv4())
            .count();
        if family >= MULTICAST_GROUPS_AVAILABLE {
            return Err(Errno::LimitExceeded);
        }
        self.groups.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
        // A discovery group rides no interface whose posture turns discovery
        // off; leaving one never joined is a no-op.
        let discovery = tairix_net::discovery_group_port(group).is_some();
        let refused = self.interfaces.iter_mut().position(|iface| {
            !(discovery && iface.discovery == DiscoveryPosture::Off)
                && iface.stack.join_multicast(group, now).is_err()
        });
        if let Some(refused) = refused {
            for iface in &mut self.interfaces[..refused] {
                iface.stack.leave_multicast(group, now);
            }
            return Err(Errno::LimitExceeded);
        }
        self.groups.push((group, 1));
        Ok(self.report_memberships(now))
    }

    /// Record one fewer socket membership of `group`, leaving it on every
    /// interface when that was the last, and return each logical interface's
    /// leave report tagged by alias. A group no socket holds is ignored.
    pub fn leave_multicast_all(&mut self, group: IpAddr, now: Duration64) -> FrameBatch {
        let Some(position) = self.groups.iter().position(|(held, _)| *held == group) else {
            return FrameBatch::new();
        };
        let holders = &mut self.groups[position].1;
        *holders = holders.saturating_sub(1);
        if *holders > 0 {
            return FrameBatch::new();
        }
        self.groups.swap_remove(position);
        for iface in &mut self.interfaces {
            iface.stack.leave_multicast(group, now);
        }
        self.report_memberships(now)
    }

    /// Run every logical interface's engine once so a membership change
    /// reaches its link now rather than at the next timer, returning the
    /// frames tagged by alias. Members stay silent: their engines are not
    /// driven while enrolled.
    fn report_memberships(&mut self, now: Duration64) -> FrameBatch {
        let mut batches = self.batch();
        let Self {
            interfaces,
            out,
            spare_frames,
            ..
        } = self;
        for iface in interfaces.iter_mut() {
            if matches!(iface.role, BondRole::Member { .. }) {
                continue;
            }
            iface.stack.advance(now, out);
            if out.frames.is_empty() {
                continue;
            }
            match egress_tag(&iface.role, iface.name, || 0) {
                Some(tag) => batches.push((tag, take_frames(out, spare_frames))),
                None => unsent(&mut iface.stack, &mut out.frames),
            }
        }
        batches
    }

    /// Publish every logical interface's link, stamping each that moved
    /// with a fresh epoch: one bound up, gone down, or come back. One that
    /// stopped being logical — renamed, or enrolled into a bond — leaves the
    /// published set, which reads as down.
    ///
    /// An unchanged table costs one pass and no allocation. A publication
    /// that cannot allocate leaves the last one standing, so the next call
    /// makes it again and nothing a reader is owed is lost.
    pub fn publish_links(&mut self) {
        let Self {
            interfaces,
            published_links,
            links_scratch,
            link_epoch,
            ..
        } = self;
        links_scratch.clear();
        if links_scratch
            .try_reserve(interfaces.len() * FAMILIES.len())
            .is_err()
        {
            return;
        }
        let mut moved = false;
        // Both lists are in table order, so the last publication is walked in
        // step and searched only where the table changed shape.
        let mut cursor = 0;
        for iface in interfaces.iter() {
            let Some(link_up) = iface.link_up_if_logical() else {
                continue;
            };
            for family in FAMILIES {
                let up = link_up && iface.has_source(family);
                let same = |link: &&PublishedLink| link.name == iface.name && link.family == family;
                let last = published_links
                    .get(cursor)
                    .filter(same)
                    .or_else(|| published_links.iter().find(same));
                cursor += 1;
                let epoch = match last {
                    Some(link) if link.up == up => link.epoch,
                    _ => {
                        moved = true;
                        link_epoch.wrapping_add(1)
                    }
                };
                links_scratch.push(PublishedLink {
                    name: iface.name,
                    family,
                    up,
                    epoch,
                });
            }
        }
        moved |= links_scratch.len() != published_links.len();
        if moved {
            *link_epoch = link_epoch.wrapping_add(1);
            core::mem::swap(published_links, links_scratch);
        }
    }

    /// The logical interfaces' links as last published.
    #[must_use]
    pub fn links(&self) -> &[PublishedLink] {
        &self.published_links
    }

    /// The epoch of the last published change; it moves whenever
    /// [`Self::links`] does.
    #[must_use]
    pub fn link_epoch(&self) -> u64 {
        self.link_epoch
    }

    /// Publish the local datagram ports a broadcast datagram may be
    /// delivered to, to every managed engine.
    ///
    /// The socket table is the authority; each engine holds the set because
    /// the decision belongs on its receive path, and the driver's receive
    /// pre-filter learns it through the policy the pump pushes. The set is
    /// compared against the last published one rather than tracked by a
    /// revision counter, so no socket operation has to remember to bump
    /// anything — a set that did not change costs one slice comparison.
    pub fn publish_datagram_ports<I: Iterator<Item = u16>>(&mut self, ports: I) {
        self.datagram_ports_scratch.clear();
        self.datagram_ports_scratch.extend(ports);
        self.datagram_ports_scratch.sort_unstable();
        self.datagram_ports_scratch.dedup();
        if self.datagram_ports_scratch == self.datagram_ports {
            return;
        }
        core::mem::swap(&mut self.datagram_ports, &mut self.datagram_ports_scratch);
        for iface in &mut self.interfaces {
            iface.stack.set_datagram_ports(&self.datagram_ports);
        }
    }

    /// Bring an engine not yet in the table up to what every interface
    /// carries — the broadcast ports sockets are bound to and the groups they
    /// hold — so a socket that predates the interface is served on it too.
    ///
    /// # Errors
    ///
    /// * [`Errno::LimitExceeded`] — the engine refused a group. The group set
    ///   is bounded to what every engine holds, so this is an engine built
    ///   with a smaller table; the interface is refused rather than added
    ///   short of a membership.
    fn adopt_published(&self, stack: &mut Stack, now: Duration64) -> Result<(), Errno> {
        stack.set_datagram_ports(&self.datagram_ports);
        for &(group, _) in &self.groups {
            stack
                .join_multicast(group, now)
                .map_err(|_| Errno::LimitExceeded)?;
        }
        Ok(())
    }

    /// The whole table's static facts, one record per interface, from
    /// `offset` in table order.
    #[must_use]
    pub fn facts_records(&self, offset: u32, limit: u16) -> Vec<NetInterfaceFactsRecord> {
        self.interfaces
            .iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(|i| NetInterfaceFactsRecord {
                name: i.name,
                kind: i.kind,
                mac: *i.facts.mac.as_octets(),
                mtu: i.facts.mtu,
                offloads: i.facts.offloads.bits(),
                rx_queues: i.facts.rx_queues,
            })
            .collect()
    }

    /// The whole table's live link/address state, one record per
    /// interface, from `offset` in table order.
    #[must_use]
    pub fn state_records(&self, offset: u32, limit: u16) -> Vec<NetInterfaceStateRecord> {
        self.interfaces
            .iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(Interface::state_record)
            .collect()
    }

    /// Publish every interface's link and addresses and the servers its
    /// leases name, answering whether any moved since the last publication;
    /// [`Self::state_changes`] counts each move. An unchanged table costs one
    /// pass and no allocation, and a publication that cannot allocate leaves
    /// the last one standing, so the next call makes it again.
    pub fn publish_state(&mut self) -> bool {
        self.state_scratch.clear();
        if self
            .state_scratch
            .try_reserve(self.interfaces.len())
            .is_err()
        {
            return false;
        }
        self.state_scratch
            .extend(self.interfaces.iter().map(|iface| PublishedState {
                record: iface.state_record(),
                leased: iface.stack.leased_servers(),
            }));
        if self.state_scratch == self.published_state {
            return false;
        }
        core::mem::swap(&mut self.published_state, &mut self.state_scratch);
        self.state_changes = self.state_changes.wrapping_add(1);
        true
    }

    /// How many times [`Self::publish_state`] has seen the interfaces move,
    /// on from where [`Self::resume_state_changes`] began the count.
    #[must_use]
    pub const fn state_changes(&self) -> u64 {
        self.state_changes
    }

    /// Count on from `from`, the count the notice board resumes at, so this
    /// stack's announcements continue an earlier instance's rather than
    /// repeating them.
    pub fn resume_state_changes(&mut self, from: u64) {
        self.state_changes = from;
    }

    /// The host's active recursive-resolver server set (`plans/DNS.md`
    /// DNS2): every managed interface's statically configured servers
    /// (`<iface>.dns.servers`) followed by its DHCP-learned servers,
    /// walked in table order, deduplicated, and bounded by
    /// [`MAX_RESOLVER_SERVERS`].
    ///
    /// This is the one source of truth the `ResolverServers` broker read
    /// serves — to the system-information `net_resolver_servers` query and
    /// to a userland resolver client alike, so the two can never disagree.
    /// The DHCP part is derived on demand from each interface's *current*
    /// lease(s) (`Stack::leased_servers`), so it tracks acquisition and
    /// withdrawal exactly and needs no stored copy to drift; the static
    /// part is the last `network.conf` DNS list the device manager
    /// delivered. Static servers rank first as the admin's explicit choice.
    #[must_use]
    pub fn resolver_servers(&self) -> Vec<NetServerAddr> {
        let mut out: Vec<NetServerAddr> = Vec::new();
        let mut push = |record: NetServerAddr| {
            if out.len() < MAX_RESOLVER_SERVERS && !out.contains(&record) {
                out.push(record);
            }
        };
        for iface in &self.interfaces {
            // Statically configured servers first (the admin's explicit
            // choice), then the interface's DHCP-learned servers.
            for record in &iface.static_dns {
                push(*record);
            }
            for server in iface.stack.leased_servers().dns() {
                push(server_addr_of(server));
            }
        }
        out
    }

    /// The network time servers the host's DHCP client(s) learned, in table
    /// order, deduplicated, and bounded by [`MAX_TIME_SERVERS`].
    ///
    /// The one source of truth the `TimeServers` broker read serves — to the
    /// system-information `net_time_servers` query and so to the clock
    /// service (`plans/TIMESYNC.md` §3). Derived on demand from each
    /// interface's *current* lease, so it tracks acquisition and withdrawal
    /// exactly and holds no stored copy to drift.
    ///
    /// Unlike the resolver set this one has no static tier: a statically
    /// chosen time server is the clock service's own configuration, which
    /// outranks what the network offers rather than joining it — so mixing
    /// the two here would destroy the distinction the service needs.
    #[must_use]
    pub fn time_servers(&self) -> Vec<NetServerAddr> {
        let mut out: Vec<NetServerAddr> = Vec::new();
        for iface in &self.interfaces {
            for server in iface.stack.leased_servers().ntp() {
                let record = server_addr_of(server);
                if out.len() < MAX_TIME_SERVERS && !out.contains(&record) {
                    out.push(record);
                }
            }
        }
        out
    }

    /// Pump one interface's frames through the frame service `fs` once: follow
    /// a plain interface's link first if it moved, queue the engine's due
    /// output into the TX ring, drain at most a ring's worth of received
    /// frames back through the engine (whose replies are queued in the same
    /// pass), and doorbell the device when it has work only it can do.
    ///
    /// Written once against the [`FrameService`] seam, it drives an
    /// in-process device ([`LocalFrameService`](crate::LocalFrameService)) and
    /// a driver process ([`NetChannelClient`](crate::NetChannelClient)) alike.
    ///
    /// # The doorbell is not unconditional
    ///
    /// A cross-process doorbell is two process switches, and a received frame
    /// needs none: the driver harvested it into the shared ring on its own
    /// interrupt. So the doorbell rings only for something in the transmit
    /// ring, for a device run by nothing else, or for what `hint` says only a
    /// reply answers — a masked completion source, a link that moved.
    ///
    /// Returns the engine's [`StackEvent`]s and, for a bond member, what
    /// became of its link, for its bond.
    ///
    /// # Errors
    ///
    /// A [`PumpError`] carrying what the pump gathered before it stopped:
    ///
    /// * [`Errno::NotFound`] — no interface bears `name`.
    /// * [`Errno::DeviceFault`] — the driver failed.
    /// * [`Errno::BadMagic`] — the ring state is corrupt.
    pub fn service_interface<F: FrameService>(
        &mut self,
        name: [u8; IF_NAME_LEN],
        fs: &mut F,
        now: Duration64,
        hint: ServiceHint,
    ) -> Result<ServiceOutcome, PumpError> {
        let found = self.find(name);
        let target = found.map(|channel| self.stack_target_index(channel));
        let mut outcome = ServiceOutcome {
            events: core::mem::take(&mut self.spare_events),
            interface: target.map_or(name, |index| self.interfaces[index].name),
            member_link: None,
            multicast_refused: None,
        };
        let pumped = match found.zip(target) {
            Some((channel, index)) => self.pump(channel, index, fs, now, hint, &mut outcome),
            None => Err(Errno::NotFound),
        };
        match pumped {
            Ok(()) => Ok(outcome),
            Err(errno) => {
                // An engine call whose result never reached the outcome left
                // its events here, where the next call would drop them.
                outcome.events.append(&mut self.out.events);
                Err(PumpError { errno, outcome })
            }
        }
    }

    /// [`Self::service_interface`] for the channel at `channel_index`, whose
    /// stack is the one at `index`, gathering into `outcome` as it goes.
    fn pump<F: FrameService>(
        &mut self,
        channel_index: usize,
        index: usize,
        fs: &mut F,
        now: Duration64,
        hint: ServiceHint,
        outcome: &mut ServiceOutcome,
    ) -> Result<(), Errno> {
        let mut heard = Heard {
            filtered: hint.filtered,
            missed: None,
            link: self.interfaces[channel_index].facts.link_report(),
        };
        // A member NIC has no stack of its own: its frames flow through the
        // bond's stack (the bond owns the addresses/routes). A plain
        // interface targets its own stack.
        let path = Path::of(&self.interfaces, index, channel_index);
        let geometry = fs.geometry();
        let class = fs.class();
        // Size the reusable scratch to the receive slot capacity once (the
        // scratch only ever holds a received frame; the larger transmit
        // capacity is the driver's staging concern).
        let slot_capacity = geometry.rx_slot_capacity() as usize;
        if self.scratch.len() < slot_capacity {
            self.scratch.resize(slot_capacity, 0);
        }
        // Split borrow: the pump reads `scratch` while it drives one
        // interface's engine. `fs` is a distinct object, borrowed only
        // while a ring view is bound over its region (never across a
        // doorbell).
        let interfaces = &mut self.interfaces;
        let scratch = &mut self.scratch;
        let out = &mut self.out;
        let mcast_scratch = &mut self.mcast_scratch;
        let events = &mut outcome.events;
        // A link that moved is followed before anything is built, so nothing
        // is timed for the network it left.
        let mut followed_refused = None;
        let member = matches!(interfaces[channel_index].role, BondRole::Member { .. });
        let learn_link_first =
            !member && (hint.link_changed || link_is_news(&interfaces[channel_index], heard.link));
        if learn_link_first {
            if hint.link_changed {
                heard.ring(fs)?;
            }
            if link_is_news(&interfaces[channel_index], heard.link) {
                followed_refused =
                    follow_link(interfaces, index, fs, &mut heard, now, out, mcast_scratch)?;
                events.append(&mut out.events);
            }
        }
        let iface = &mut interfaces[index];

        // Timer-due engine output first (retransmits, DAD probes, RS),
        // queued into the TX ring bound over the service's own region.
        if path.speaks {
            iface.stack.advance(now, out);
            events.append(&mut out.events);
        }
        // Mirror the engine's group memberships into a filtering device
        // *before* the doorbell, so a group this advance joined (a fresh
        // address's solicited-node group, whose DAD probe the same advance
        // just queued) is admitted before any answer to it could arrive.
        outcome.multicast_refused =
            push_multicast(interfaces, index, channel_index, fs, mcast_scratch)
                .or(followed_refused);
        // Keep the device's receive pre-filter in step with the addresses
        // this advance may have assigned, before any answer to them could
        // arrive. The addresses are the stack target's; the device is this
        // channel's, and so is the record of what it was last sent.
        let rx_policy = interfaces[index].stack.rx_filter_policy();
        push_rx_filter(&mut interfaces[channel_index], &rx_policy, fs);
        let iface = &mut interfaces[index];
        // A driver holding its completion source masked must be released
        // whatever else this pump finds, a link change is learned only from
        // a reply, and an in-process device is only ever run by the doorbell
        // itself.
        let mut doorbell = hint.doorbell
            || (hint.link_changed && !learn_link_first)
            || fs.receive_needs_doorbell();
        {
            let mut rings = FrameRings::bind(fs.region(), geometry, class)?;
            if path.speaks {
                queue_frames(&mut rings.tx, &out.frames, Egress::of(member, heard.link));
            }
            // Anything in the transmit ring is work only the device can do.
            // A ring whose counters will not read is reported as needing the
            // doorbell, so the driver surfaces the fault as a typed reply
            // instead of this pump swallowing it.
            doorbell |= !rings.tx.is_empty().unwrap_or(false);
        }
        // The driver stamps its live link on every service report; keep the
        // latest across both doorbells of this pump. Without a doorbell the
        // link is the last recorded, since no notify reported a change.
        if doorbell {
            heard.ring(fs)?;
        }

        let replied = {
            let mut rings = FrameRings::bind(fs.region(), geometry, class)?;
            let egress = Egress::of(member, heard.link);
            // A member hears for its bond on the member's attachment; a plain
            // interface on the one its stack belongs to, and on none while
            // detached.
            let attachment = match egress {
                Egress::Member(attachment) => Some(attachment),
                Egress::Own => iface.stack.attachment(),
            };
            let hearer = attachment
                .filter(|_| path.hears)
                .map(|attachment| (&mut iface.stack, attachment));
            take_received(&mut rings, hearer, egress, scratch, now, out, events)?
        };
        if replied {
            heard.ring(fs)?;
        }
        // Snapshot the post-pump counters for the throughput meter. Cheap
        // and self-throttling: the meter drops a sample taken within its
        // sampling gap of the last.
        iface.rates.record(now, rate_counters_of(&iface.stack));
        // `iface`'s borrow has ended (its last use is above), so re-indexing
        // the serviced channel entry is sound. Both of the facts below are
        // the *channel's*, not the stack target's: the pre-filter count
        // belongs to the device that shed the frames, and a link change on
        // the serviced NIC is what a bond failover keys on.
        let channel = &mut interfaces[channel_index];
        // The count only grows over a channel's life, so a notify that waited
        // in the port behind a newer reply cannot take it back.
        if let Some(filtered) = heard.filtered {
            channel.rx_filtered = channel.rx_filtered.max(filtered);
        }
        if let Some(missed) = heard.missed {
            channel.rx_missed = channel.rx_missed.max(missed);
        }
        if matches!(channel.role, BondRole::Member { .. }) {
            outcome.member_link = channel.heard_as_member(heard.link);
        } else {
            // Following a link rings for its frames, whose reply may report
            // the link again.
            for _ in 0..LINK_FOLLOWS_MAX {
                if !link_is_news(&interfaces[channel_index], heard.link) {
                    break;
                }
                let refused =
                    follow_link(interfaces, index, fs, &mut heard, now, out, mcast_scratch)?;
                outcome.events.append(&mut out.events);
                outcome.multicast_refused = outcome.multicast_refused.or(refused);
            }
        }
        Ok(())
    }

    /// Run every logical interface whose link is down through its due
    /// timers: no pump speaks for it, and its addresses' lifetimes and its
    /// leases run out whether or not the link is there. Answers what the
    /// engines reported, tagged by interface; a link that is down sends
    /// nothing.
    pub fn advance_unlinked(&mut self, now: Duration64) -> Vec<([u8; IF_NAME_LEN], StackEvent)> {
        let mut reported = Vec::new();
        let Self {
            interfaces, out, ..
        } = self;
        for iface in interfaces.iter_mut() {
            let unlinked = iface.facts.link == LinkState::Down
                && !matches!(iface.role, BondRole::Member { .. });
            let due = iface
                .stack
                .next_deadline()
                .is_some_and(|at| at.saturating_total_nanos() <= now.saturating_total_nanos());
            if !unlinked || !due {
                continue;
            }
            iface.stack.advance(now, out);
            for frame in out.frames.drain(..) {
                iface.stack.reclaim(frame.bytes);
            }
            reported.extend(out.events.drain(..).map(|event| (iface.name, event)));
        }
        reported
    }

    /// The earliest engine deadline across every interface, if any —
    /// the one-shot timer the event loop arms. Folds each interface's
    /// protocol-engine deadline and, for a bond, its failover health
    /// monitor's next admission deadline (tickless: `None` when no member
    /// is awaiting readmission).
    #[must_use]
    pub fn next_deadline(&self) -> Option<Duration64> {
        self.interfaces
            .iter()
            .flat_map(|i| match &i.role {
                // A member's own engine is not driven while it is enrolled, so
                // a deadline it holds would read as due on every park.
                BondRole::Member { .. } => [None, None],
                BondRole::Bond { engine, .. } => [i.stack.next_deadline(), engine.next_deadline()],
                BondRole::None => [i.stack.next_deadline(), None],
            })
            .flatten()
            .min_by_key(|d| (d.secs(), d.subsec_nanos()))
    }
}

/// One member's live health, for the `state:net/<bond>/…` observability
/// read: the member alias, whether its link is up, and whether it is
/// currently eligible to carry traffic (admitted past the anti-flap
/// up-delay).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BondMemberHealth {
    /// The member interface's admin-chosen alias, NUL-padded.
    pub member: [u8; IF_NAME_LEN],
    /// Whether the member's link is currently up.
    pub link_up: bool,
    /// Whether the member is eligible to carry traffic now.
    pub eligible: bool,
}

// --- Link aggregation (bond) composition --------------------------------
impl Netstack {
    /// Map the pumped channel's interface index onto the stack that
    /// processes its frames: a member's frames flow through its bond's
    /// stack; every other interface uses its own.
    fn stack_target_index(&self, channel_index: usize) -> usize {
        if let BondRole::Member { bond } = self.interfaces[channel_index].role {
            if let Some(bond_index) = self.find(bond) {
                return bond_index;
            }
        }
        channel_index
    }

    /// Map the wire bond mode onto the engine policy.
    fn engine_mode(mode: NetBondMode) -> BondMode {
        match mode {
            NetBondMode::ActiveBackup => BondMode::ActiveBackup,
            NetBondMode::Balance => BondMode::Balance,
        }
    }

    /// Compose (or reconfigure) a bond interface from a
    /// [`NetBondConfigMsg`] (`plans/NETWORK.md` §6.3), delivered by the
    /// device manager over the admin endpoint.
    ///
    /// A bond is a virtual interface that owns the addresses, routes, and
    /// neighbour cache (applied separately by a [`NetInterfaceConfigMsg`]
    /// naming the bond); its members are the physical NICs that carry its
    /// frames but hold no addresses. The bond inherits the first declared
    /// member's device identity (MAC/MTU), kept stable for the bond's life
    /// so a peer's ARP/ND cache
    /// survives failover.
    ///
    /// Every declared member must already be present (its driver bound and
    /// the interface renamed to the member alias); an absent member yields
    /// [`Errno::NotFound`] so the caller retries when the driver binds
    /// (the [`Self::apply_interface_config`] contract). Re-applying is
    /// idempotent and reconciles the running bond (mode, primary, monitor
    /// interval, and membership) in place — the runtime-reload path.
    ///
    /// # Errors
    ///
    /// * [`Errno::OutOfRange`] — the message failed validation or the
    ///   engine refused the bond's device facts.
    /// * [`Errno::NotFound`] — a declared member is not present yet.
    /// * [`Errno::AlreadyExists`] — the bond alias names a non-bond
    ///   interface, or a declared member is a bond or already enrolled in
    ///   a *different* bond.
    pub fn apply_bond_config(
        &mut self,
        msg: &NetBondConfigMsg,
        now: Duration64,
    ) -> Result<(), Errno> {
        msg.validate()?;
        // Every declared member must be present and free to enrol. Checked
        // up front so the composition below is atomic (fail closed).
        for member in msg.members() {
            let idx = self.find(*member).ok_or(Errno::NotFound)?;
            match self.interfaces[idx].kind {
                NetIfKind::Bond => return Err(Errno::AlreadyExists),
                NetIfKind::Loopback => return Err(Errno::PermissionDenied),
                // A station's frames carry the address it joined from, never
                // a bond's, so a radio cannot stand in for a wire.
                NetIfKind::Wireless => return Err(Errno::NotSupported),
                NetIfKind::Ethernet => {}
            }
            match self.interfaces[idx].role {
                BondRole::None => {}
                BondRole::Member { bond } if bond == msg.alias => {}
                // Enrolled in another bond, or itself a bond: refuse.
                _ => return Err(Errno::AlreadyExists),
            }
        }
        let mode = Self::engine_mode(msg.mode);
        let primary = msg.primary.map(member_id);

        let bond_index = if let Some(idx) = self.find(msg.alias) {
            if !matches!(self.interfaces[idx].role, BondRole::Bond { .. }) {
                // The alias is taken by a non-bond interface.
                return Err(Errno::AlreadyExists);
            }
            idx
        } else {
            let first = self.find(msg.members()[0]).ok_or(Errno::NotFound)?;
            self.create_bond_interface(msg.alias, mode, msg.monitor_interval, primary, first, now)?;
            self.find(msg.alias).ok_or(Errno::NotFound)?
        };
        self.reconcile_bond(
            bond_index,
            mode,
            msg.monitor_interval,
            primary,
            msg.members(),
            now,
        );
        Ok(())
    }

    /// Create the bond virtual interface, its own [`Stack`] built from the
    /// first member's device identity (MAC/MTU) with **no** offloads (the
    /// bond negotiates none of its own — a member's offloads are the
    /// member's), and an empty [`Bond`] engine seeded with the policy.
    fn create_bond_interface(
        &mut self,
        alias: [u8; IF_NAME_LEN],
        mode: BondMode,
        monitor_interval: Duration64,
        primary: Option<MemberId>,
        first_member_index: usize,
        now: Duration64,
    ) -> Result<(), Errno> {
        let mut facts = self.interfaces[first_member_index].facts;
        // The virtual bond negotiates no offloads of its own; frames it
        // hands a member are plain (the member checksums/segments in its
        // own right where its config negotiated it).
        facts.offloads = NetOffloads::empty();
        // No member is admitted yet, so the bond's link is down until the
        // failover monitor admits one.
        facts.link = LinkState::Down;
        let config = StackConfig::new(facts, interface_identifier(facts.mac), self.peer_hash_key);
        let stack = self.new_stack(config, now)?;
        let engine = Bond::new(&BondConfig {
            mode,
            monitor_interval,
            primary,
        });
        self.interfaces.push(Interface {
            name: alias,
            kind: NetIfKind::Bond,
            facts,
            joined: Some(Joined::of(&facts)),
            stack,
            rates: RateMeter::new(),
            role: BondRole::Bond {
                engine,
                members: Vec::new(),
            },
            configured: Configured::NOTHING,
            // A bond is composed in software; it has no hardware location,
            // so it can never be selected by a `match.node` binding.
            node_location: 0,
            // Populated when the bond's own interface config is applied.
            static_dns: Vec::new(),
            pushed_multicast: None,
            pushed_rx_filter: None,
            rx_filtered: 0,
            rx_filtered_earlier: 0,
            rx_missed: 0,
            rx_missed_earlier: 0,
            forged: 0,
            discovery: DiscoveryPosture::default(),
        });
        Ok(())
    }

    /// Reconcile a bond's engine policy and membership to the declared set
    /// (the create path starts from an empty membership; the reload path
    /// diffs the running one). Enrols newly-declared members, whose own
    /// stacks then hold no addresses, and releases members no longer
    /// declared (restoring them to plain interfaces).
    fn reconcile_bond(
        &mut self,
        bond_index: usize,
        mode: BondMode,
        monitor_interval: Duration64,
        primary: Option<MemberId>,
        declared: &[[u8; IF_NAME_LEN]],
        now: Duration64,
    ) {
        // Snapshot the currently-enrolled members to diff against.
        let current: Vec<[u8; IF_NAME_LEN]> = match &self.interfaces[bond_index].role {
            BondRole::Bond { members, .. } => members.clone(),
            _ => return,
        };
        let bond_alias = self.interfaces[bond_index].name;

        // Release members no longer declared: leave the engine and become
        // plain interfaces again.
        for member in &current {
            if !declared.contains(member) {
                if let BondRole::Bond { engine, .. } = &mut self.interfaces[bond_index].role {
                    let _ = engine.remove_member(member_id(*member));
                }
                if let Some(idx) = self.find(*member) {
                    self.interfaces[idx].role = BondRole::None;
                    self.interfaces[idx].pushed_multicast = None;
                    self.restore_released_member(idx, now);
                }
            }
        }

        // Reassert the engine policy (idempotent).
        if let BondRole::Bond { engine, .. } = &mut self.interfaces[bond_index].role {
            engine.set_mode(mode);
            engine.set_monitor_interval(monitor_interval);
            engine.set_primary(primary);
        }

        // Enrol newly-declared members with their link state.
        for member in declared {
            if !current.contains(member) {
                let Some(idx) = self.find(*member) else {
                    continue;
                };
                self.interfaces[idx].role = BondRole::Member { bond: bond_alias };
                // A member holds no address, so nothing can be refused.
                let _ = self.readdress(idx, now);
                // Its filter now mirrors another engine, whose revisions are
                // not comparable with the one it was last programmed from.
                self.interfaces[idx].pushed_multicast = None;
                let link = self.interfaces[idx].facts.link;
                if let BondRole::Bond { engine, .. } = &mut self.interfaces[bond_index].role {
                    if engine.add_member(member_id(*member)).is_ok() {
                        let _ = engine.set_member_link(member_id(*member), link, now);
                    }
                }
            }
        }

        // Record the declared membership (in configured order) and sync the
        // bond stack's link to the engine's aggregate up-state.
        if let BondRole::Bond { members, .. } = &mut self.interfaces[bond_index].role {
            *members = declared.to_vec();
        }
        self.sync_bond_link(bond_index, now);
    }

    /// Restore a released member to a plain interface, holding what it is
    /// itself configured to hold on the link its device now reports. Its
    /// stack was not driven while it was enrolled, so it holds nothing known
    /// to belong to the attachment it is on: the next pump rejoins it there.
    fn restore_released_member(&mut self, index: usize, now: Duration64) {
        let iface = &mut self.interfaces[index];
        iface.joined = None;
        iface.stack.set_link(iface.facts.link, now);
        // As for a policy change, only an interface a duplicate link-local
        // address took down refuses.
        let _ = self.readdress(index, now);
    }

    /// Report a member NIC's link-state change to its bond and act on the
    /// resulting transmit-path transition, returning it for the caller to
    /// audit along with any gratuitous ARP/unsolicited-NA frames tagged by
    /// the newly-selected member. A link report for a NIC that is not an
    /// enrolled member is ignored (no change).
    pub fn set_member_link(
        &mut self,
        member: [u8; IF_NAME_LEN],
        link: LinkState,
        now: Duration64,
    ) -> BondChange {
        let Some(member_index) = self.find(member) else {
            return BondChange::default();
        };
        let BondRole::Member { bond } = self.interfaces[member_index].role else {
            return BondChange::default();
        };
        // Track the member's own link for observability.
        self.interfaces[member_index].facts.link = link;
        let Some(bond_index) = self.find(bond) else {
            return BondChange::default();
        };
        let event = match &mut self.interfaces[bond_index].role {
            BondRole::Bond { engine, .. } => engine.set_member_link(member_id(member), link, now),
            _ => None,
        };
        self.apply_bond_event(bond_index, event, now)
    }

    /// Apply a link state a NIC's driver reported on the attachment it had,
    /// returning the bond transition it caused and what that sends (tagged by
    /// the newly-selected member) for the caller to transmit.
    ///
    /// For a bond **member** this is the sole live source of a failover: it
    /// reports the member's new link to the bond engine (via
    /// [`set_member_link`](Self::set_member_link)), which fails the transmit
    /// path over immediately on a down link and readmits a recovered member
    /// after its anti-flap up-delay. For a **plain** interface it records the
    /// link on the interface's own stack, which sends nothing while it is
    /// down. An unknown interface is ignored.
    pub fn on_link_change(
        &mut self,
        name: [u8; IF_NAME_LEN],
        link: LinkState,
        now: Duration64,
    ) -> BondChange {
        let Some(index) = self.find(name) else {
            return BondChange::default();
        };
        if matches!(self.interfaces[index].role, BondRole::Member { .. }) {
            return self.set_member_link(name, link, now);
        }
        let iface = &mut self.interfaces[index];
        iface.facts.link = link;
        iface.stack.set_link(link, now);
        BondChange::default()
    }

    /// The interface built over the device whose own hardware address is
    /// `permanent`, at the hardware location `node_location`: what a device
    /// returning on a new channel is recognised by, whatever its interface
    /// has since been renamed. The location is the device manager's, never
    /// the driver's, so a driver elsewhere claiming the address is another
    /// device. A device whose driver chose its address names nothing by it
    /// past that driver's life, so at a known location it is recognised by
    /// the location alone.
    fn interface_of_device(
        &self,
        permanent: MacAddress,
        node_location: u64,
    ) -> Option<[u8; IF_NAME_LEN]> {
        self.interfaces
            .iter()
            .find(|i| {
                matches!(i.kind, NetIfKind::Ethernet | NetIfKind::Wireless)
                    && i.node_location == node_location
                    && (i.facts.permanent == permanent
                        || (node_location != 0 && chosen_by_drivers(i.facts.permanent, permanent)))
            })
            .map(|i| i.name)
    }

    /// Serve the device `facts` describes, at the hardware location
    /// `node_location`, from a new channel: from the interface built over it,
    /// once `served` says no channel serves that interface any longer, else
    /// from a new interface `alias`. A channel never displaces one still
    /// served.
    ///
    /// # Errors
    ///
    /// * [`Errno::AlreadyExists`] — the device's interface is still served,
    ///   or `facts` describe a device of another shape at its address.
    /// * As [`Self::add_interface`] for a new interface.
    ///
    /// Nothing changes on a refusal.
    pub fn adopt_channel(
        &mut self,
        alias: [u8; IF_NAME_LEN],
        facts: DeviceFacts,
        node_location: u64,
        served: impl Fn(&[u8; IF_NAME_LEN]) -> bool,
        now: Duration64,
    ) -> Result<Adopted, Errno> {
        match self.interface_of_device(facts.permanent, node_location) {
            Some(name) if served(&name) => Err(Errno::AlreadyExists),
            Some(name) => self.readopt_device(name, facts, now).map(|change| Adopted {
                name,
                returned: true,
                change,
            }),
            None => self
                .add_interface(alias, facts, node_location, now)
                .map(|()| Adopted {
                    name: alias,
                    returned: false,
                    change: BondChange::default(),
                }),
        }
    }

    /// Serve `name` from its device returning on a new channel — a restarted
    /// driver, or the device back where it was — reporting `facts`. The
    /// interface keeps its addresses and leases; the device's filters are
    /// programmed afresh, and the next pump to find its link up rejoins as on
    /// any attachment the stack has not seen. A member's return is its bond's
    /// to act on, which the change answers.
    ///
    /// # Errors
    ///
    /// * [`Errno::NotFound`] — no interface bears `name`.
    /// * [`Errno::AlreadyExists`] — `facts` describe another device than the
    ///   one the interface was built over, which needs an interface of its
    ///   own.
    pub(crate) fn readopt_device(
        &mut self,
        name: [u8; IF_NAME_LEN],
        facts: DeviceFacts,
        now: Duration64,
    ) -> Result<BondChange, Errno> {
        let index = self.find(name).ok_or(Errno::NotFound)?;
        let iface = &mut self.interfaces[index];
        let shape = if chosen_by_drivers(iface.facts.permanent, facts.permanent) {
            DeviceFacts {
                permanent: iface.facts.permanent,
                ..facts
            }
        } else {
            facts
        };
        if !iface.facts.same_device(&shape) {
            return Err(Errno::AlreadyExists);
        }
        iface.facts = facts;
        iface.joined = None;
        iface.pushed_multicast = None;
        iface.pushed_rx_filter = None;
        iface.rx_filtered_earlier = iface.filtered();
        iface.rx_filtered = 0;
        iface.rx_missed_earlier = iface.missed();
        iface.rx_missed = 0;
        if matches!(iface.role, BondRole::Member { .. }) {
            // It was gone: its bond sees it leave before it comes back.
            let mut change = self.set_member_link(name, LinkState::Down, now);
            change.merge(self.set_member_link(name, facts.link, now));
            return Ok(change);
        }
        iface.stack.detach(now);
        iface.stack.set_link(facts.link, now);
        Ok(BondChange::default())
    }

    /// Advance every bond's failover health monitor (admitting members
    /// past their anti-flap up-delay), returning the transitions the sweep
    /// produced and any gratuitous announcements they require, each tagged
    /// by the member it must go out. Folded into the service's timer
    /// sweep.
    pub fn advance_bonds(&mut self, now: Duration64) -> BondChange {
        let mut change = BondChange::default();
        let bonds: Vec<usize> = (0..self.interfaces.len())
            .filter(|&i| matches!(self.interfaces[i].role, BondRole::Bond { .. }))
            .collect();
        for bond_index in bonds {
            let event = match &mut self.interfaces[bond_index].role {
                BondRole::Bond { engine, .. } => engine.advance(now),
                _ => None,
            };
            change.merge(self.apply_bond_event(bond_index, event, now));
        }
        change
    }

    /// Sync a bond's own link to the engine's aggregate up-state.
    fn sync_bond_link(&mut self, bond_index: usize, now: Duration64) {
        let bond = &mut self.interfaces[bond_index];
        let up = match &bond.role {
            BondRole::Bond { engine, .. } => engine.is_up(),
            _ => return,
        };
        bond.facts.link = if up { LinkState::Up } else { LinkState::Down };
        bond.stack.set_link(bond.facts.link, now);
    }

    /// Act on a bond's transmit-path transition: keep the bond stack's link
    /// in sync, report the transition for the caller to audit, and send what
    /// it calls for out the newly-selected member. A bond that comes up may
    /// lead anywhere, since no member was left to hold the network, so its
    /// stack rejoins as on any new attachment; a path that moves within a
    /// bond still up re-announces its presence (gratuitous ARP / unsolicited
    /// NA) so peers learn the path.
    ///
    /// The transition is reported whether or not anything was sent for it: a
    /// bond with no announceable address (IPv6 still in DAD, or no address at
    /// all) still moved its path.
    fn apply_bond_event(
        &mut self,
        bond_index: usize,
        event: Option<BondEvent>,
        now: Duration64,
    ) -> BondChange {
        let mut change = BondChange::default();
        self.sync_bond_link(bond_index, now);
        let Some(event) = event else {
            return change;
        };
        match event {
            BondEvent::CameUp => change.came_up = true,
            BondEvent::PathChanged => change.path_changed = true,
            // Nothing is eligible, so there is no member to send on.
            BondEvent::WentDown => {
                change.went_down = true;
                return change;
            }
        }
        let Self {
            interfaces, out, ..
        } = self;
        let bond = &mut interfaces[bond_index];
        let member = match &bond.role {
            BondRole::Bond { engine, .. } => engine.transmit_member(0),
            _ => None,
        };
        if change.came_up {
            // Its members stamp what it sends with their own attachments.
            let attachment = bond.facts.attachment.generation;
            bond.stack.rejoin(Rejoin::Revalidate, attachment, out, now);
            change
                .events
                .extend(out.events.drain(..).map(|event| (bond.name, event)));
        } else {
            bond.stack.announce_presence(out, now);
        }
        let frames = core::mem::take(&mut out.frames);
        if let Some(member) = member.filter(|_| !frames.is_empty()) {
            change.announcements.push((member, frames));
        }
        change
    }

    /// The channel a frame batch tagged `tag` leaves by: a plain interface's
    /// own; a bond's, the member its own output takes; a member's, its own
    /// while it carries the bond's traffic, else the member that does now,
    /// since the one chosen when the frames were built may have failed since.
    /// `None` when the interface is unknown or the bond has no eligible
    /// member (fail closed).
    #[must_use]
    pub fn channel_for(&self, tag: [u8; IF_NAME_LEN]) -> Option<[u8; IF_NAME_LEN]> {
        let index = self.find(tag)?;
        let (bond, member) = match self.interfaces[index].role {
            BondRole::None => return Some(tag),
            BondRole::Bond { .. } => (index, None),
            BondRole::Member { bond } => (self.find(bond)?, Some(member_id(tag))),
        };
        let BondRole::Bond { engine, .. } = &self.interfaces[bond].role else {
            return None;
        };
        match member {
            Some(member) if engine.carries(member) => Some(member),
            _ => engine.transmit_member(0),
        }
    }

    /// Queue as much of `frames` as the transmit ring of `channel`'s frame
    /// service has room for, in order, handing the queued frames' buffers back
    /// to the engine that built them. What found no room is left in `frames`,
    /// for once the device has made some.
    ///
    /// A socket `send`, multicast `join`/`leave`, or `close` returns the
    /// frames the engine produced for a named interface (a [`FrameBatch`]
    /// entry); the service layer stages them here, on the channel
    /// [`Self::channel_for`] named, so the next
    /// [`service_interface`](Self::service_interface) doorbell transmits them
    /// alongside the engine's timer-due output — one pump, one doorbell.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] when no interface bears `channel`, or
    /// [`Errno::BadMagic`] if the service's region does not hold a valid ring
    /// header for its declared geometry, when every frame is dropped.
    pub fn queue_tx<F: FrameService>(
        &mut self,
        channel: [u8; IF_NAME_LEN],
        fs: &mut F,
        frames: &mut Vec<TxFrame>,
    ) -> Result<(), Errno> {
        let index = self.find(channel).ok_or(Errno::NotFound)?;
        let iface = &self.interfaces[index];
        let member = matches!(iface.role, BondRole::Member { .. });
        let egress = Egress::of(member, iface.facts.link_report());
        let (geometry, class) = (fs.geometry(), fs.class());
        let (taken, queued) = match FrameRings::bind(fs.region(), geometry, class) {
            Ok(mut rings) => (queue_frames(&mut rings.tx, frames, egress), Ok(())),
            Err(errno) => (frames.len(), Err(errno)),
        };
        let target = self.stack_target_index(index);
        let builder = &mut self.interfaces[target].stack;
        for frame in frames.drain(..taken) {
            builder.reclaim(frame.bytes);
        }
        queued
    }

    /// Drop `frames`, made for `channel` and never queued, handing their
    /// buffers back to the engine that built them.
    pub fn drop_tx(&mut self, channel: [u8; IF_NAME_LEN], frames: &mut Vec<TxFrame>) {
        let Some(index) = self.find(channel) else {
            frames.clear();
            return;
        };
        let target = self.stack_target_index(index);
        let builder = &mut self.interfaces[target].stack;
        for frame in frames.drain(..) {
            builder.reclaim(frame.bytes);
        }
    }

    /// An empty frame batch, built of storage a carried batch gave back.
    #[must_use]
    pub fn batch(&mut self) -> FrameBatch {
        self.spare_batches.pop().unwrap_or_default()
    }

    /// Empty `batch` in place, handing every frame still in it back to the
    /// engine that built it and keeping its entries' storage.
    pub fn clear_batch(&mut self, batch: &mut FrameBatch) {
        for (tag, mut frames) in batch.drain(..) {
            if !frames.is_empty() {
                self.drop_tx(tag, &mut frames);
            }
            self.keep_frames(frames);
        }
    }

    /// Give `batch`'s storage back for the next one, handing every frame still
    /// in it back to the engine that built it.
    pub fn recycle_batch(&mut self, mut batch: FrameBatch) {
        self.clear_batch(&mut batch);
        if batch.capacity() > 0 && self.spare_batches.len() < SPARE_BATCHES {
            self.spare_batches.push(batch);
        }
    }

    /// Move every entry of `from` that holds frames onto the end of `into`,
    /// keeping the storage left over.
    pub fn merge_batch(&mut self, into: &mut FrameBatch, mut from: FrameBatch) {
        for (tag, frames) in from.drain(..) {
            if frames.is_empty() {
                self.keep_frames(frames);
            } else {
                into.push((tag, frames));
            }
        }
        self.recycle_batch(from);
    }

    /// Keep an emptied frame vector for a later batch entry, as many as the
    /// spare batches could hold an entry for on every interface.
    fn keep_frames(&mut self, frames: Vec<TxFrame>) {
        let kept = SPARE_BATCHES * (self.interfaces.len() + 1);
        if frames.capacity() > 0 && self.spare_frames.len() < kept {
            self.spare_frames.push(frames);
        }
    }

    /// Hand the buffers `events` carried back to the engine of `interface`,
    /// which reported them, once they have been dispatched, and keep the
    /// emptied vector for the next pump to fill.
    pub fn reclaim_events(&mut self, interface: [u8; IF_NAME_LEN], mut events: Vec<StackEvent>) {
        if let Some(index) = self.find(interface) {
            let stack = &mut self.interfaces[index].stack;
            for event in events.drain(..) {
                stack.reclaim_event(event);
            }
        }
        events.clear();
        if events.capacity() > self.spare_events.capacity() {
            self.spare_events = events;
        }
    }

    /// The live per-member health of the bond named `bond`
    /// (`state:net/<bond>/…`), in configured order, or `None` if `bond` is
    /// not a bond interface.
    #[must_use]
    pub fn bond_member_health(&self, bond: [u8; IF_NAME_LEN]) -> Option<Vec<BondMemberHealth>> {
        let index = self.find(bond)?;
        match &self.interfaces[index].role {
            BondRole::Bond { engine, members } => Some(
                members
                    .iter()
                    .map(|member| BondMemberHealth {
                        member: *member,
                        link_up: engine
                            .is_member_link_up(member_id(*member))
                            .unwrap_or(false),
                        eligible: engine
                            .is_member_eligible(member_id(*member))
                            .unwrap_or(false),
                    })
                    .collect(),
            ),
            _ => None,
        }
    }

    /// The bond's currently-active member (`state:net/<bond>/active-member`)
    /// in active-backup, or `None` in balance mode / when the bond is down /
    /// when `bond` is not a bond.
    #[must_use]
    pub fn bond_active_member(&self, bond: [u8; IF_NAME_LEN]) -> Option<[u8; IF_NAME_LEN]> {
        let index = self.find(bond)?;
        match &self.interfaces[index].role {
            BondRole::Bond { engine, .. } => engine.active_member(),
            _ => None,
        }
    }

    /// Every bond's members and their live health, one record per (bond,
    /// member) pair, flattened in interface-table order then configured
    /// member order, from the `offset`th pair and at most `limit` records
    /// (the [`NetstackRequest::BondMembers`](tairix_abi::net_ipc::NetstackRequest::BondMembers)
    /// page backing `info:net/<bond>/members`,
    /// `state:net/<bond>/active-member`, and per-member health).
    ///
    /// Only bond interfaces contribute; a plain interface or an enrolled
    /// member emits nothing. Each record marks whether the member is the
    /// bond's currently-active transmitting member (active-backup only) and
    /// carries its link/eligibility health from the engine.
    #[must_use]
    pub fn bond_member_records(&self, offset: u32, limit: u16) -> Vec<NetBondMemberRecord> {
        let mut records = Vec::new();
        let mut index: u32 = 0;
        for iface in &self.interfaces {
            let BondRole::Bond { engine, members } = &iface.role else {
                continue;
            };
            let active = engine.active_member();
            for member in members {
                if index < offset {
                    index += 1;
                    continue;
                }
                if records.len() >= limit as usize {
                    return records;
                }
                records.push(NetBondMemberRecord {
                    bond: iface.name,
                    member: *member,
                    active: active == Some(*member),
                    link_up: engine
                        .is_member_link_up(member_id(*member))
                        .unwrap_or(false),
                    eligible: engine
                        .is_member_eligible(member_id(*member))
                        .unwrap_or(false),
                });
                index += 1;
            }
        }
        records
    }

    /// Every interface's neighbour-cache entries, ARP and Neighbour Discovery
    /// alike, flattened in interface-table order then the cache's recency
    /// order, from the `offset`th entry and at most `limit` records (the
    /// [`NetstackRequest::Neighbors`](tairix_abi::net_ipc::NetstackRequest::Neighbors)
    /// page). A read refreshes no entry, so listing the cache never changes
    /// which one eviction takes.
    #[must_use]
    pub fn neighbor_records(&self, offset: u32, limit: u16) -> Vec<NetNeighborRecord> {
        self.interfaces
            .iter()
            .flat_map(|iface| {
                iface.stack.neighbors().iter().map(move |(ip, state, mac)| {
                    let (family, addr) = address_parts(ip);
                    NetNeighborRecord {
                        interface: iface.name,
                        family,
                        state: neighbor_state(state),
                        addr,
                        mac: mac.map(|mac| mac.0),
                    }
                })
            })
            .skip(offset as usize)
            .take(limit as usize)
            .collect()
    }

    /// Every interface's routes — IPv4, IPv6, and the IPv6 default route
    /// through each router a Router Advertisement named — flattened in
    /// interface-table order, from the `offset`th route and at most `limit`
    /// records (the
    /// [`NetstackRequest::Routes`](tairix_abi::net_ipc::NetstackRequest::Routes)
    /// page).
    #[must_use]
    pub fn route_records(&self, offset: u32, limit: u16) -> Vec<NetRouteRecord> {
        self.interfaces
            .iter()
            .flat_map(|iface| {
                let stack = &iface.stack;
                let v4 = stack.routes_v4().iter().map(move |route| {
                    route_record(
                        iface.name,
                        IpAddr::V4(route.prefix.addr()),
                        route.prefix.prefix_len(),
                        route.next_hop.map(IpAddr::V4),
                        route_origin(route.metadata),
                    )
                });
                let v6 = stack.routes_v6().iter().map(move |route| {
                    route_record(
                        iface.name,
                        IpAddr::V6(route.prefix.addr()),
                        route.prefix.prefix_len(),
                        route.next_hop.map(IpAddr::V6),
                        route_origin(route.metadata),
                    )
                });
                let routers = stack.default_routers().iter().map(move |router| {
                    route_record(
                        iface.name,
                        IpAddr::V6(Ipv6Addr::UNSPECIFIED),
                        0,
                        Some(IpAddr::V6(router)),
                        NetRouteOrigin::DefaultRouter,
                    )
                });
                v4.chain(v6).chain(routers)
            })
            .skip(offset as usize)
            .take(limit as usize)
            .collect()
    }
}

/// The wire form of an engine neighbour state.
fn neighbor_state(state: NeighborState) -> NetNeighborState {
    match state {
        NeighborState::Incomplete => NetNeighborState::Incomplete,
        NeighborState::Reachable => NetNeighborState::Reachable,
        NeighborState::Stale => NetNeighborState::Stale,
        NeighborState::Delay => NetNeighborState::Delay,
        NeighborState::Probe => NetNeighborState::Probe,
    }
}

/// The wire form of an engine route's origin.
fn route_origin(kind: RouteKind) -> NetRouteOrigin {
    match kind {
        RouteKind::Connected => NetRouteOrigin::Connected,
        RouteKind::Static => NetRouteOrigin::Static,
        RouteKind::RaOnLink => NetRouteOrigin::RouterAdvertisement,
        RouteKind::Redirect => NetRouteOrigin::Redirect,
    }
}

/// One route record; destination and next hop share the destination's family.
fn route_record(
    interface: [u8; IF_NAME_LEN],
    dest: IpAddr,
    prefix: u8,
    next_hop: Option<IpAddr>,
    origin: NetRouteOrigin,
) -> NetRouteRecord {
    let (family, dest) = address_parts(dest);
    NetRouteRecord {
        interface,
        family,
        prefix,
        origin,
        dest,
        next_hop: next_hop.map(|hop| address_parts(hop).1),
    }
}

/// Map the engine's monotonic stack counters onto the four accumulators
/// the [`RateMeter`] takes throughput rates over.
fn rate_counters_of(stack: &Stack) -> RateCounters {
    let c = stack.counters();
    RateCounters {
        rx_packets: c.rx_frames,
        rx_bytes: c.rx_bytes,
        tx_packets: c.tx_frames,
        tx_bytes: c.tx_bytes,
    }
}

/// Resolve a received frame's per-frame offload metadata into the
/// [`RxMeta`] the engine consumes, completing a device-partial checksum
/// in place when required.
///
/// * [`FrameOffload::Validated`] — the device verified the transport
///   checksum; the engine may skip the software fold.
/// * [`FrameOffload::NeedsChecksum`] — the device delivered only the
///   partial (pseudo-header) sum; [`complete_partial_checksum`] finishes
///   it in place and the engine re-verifies it in software (belt and
///   braces: a mis-completed frame is dropped, never wrongly accepted).
/// * [`FrameOffload::None`], [`FrameOffload::TxChecksum`] /
///   [`FrameOffload::TxSegment`] (transmit-only descriptors a device must
///   never deliver on receive), or a bogus partial — the software path.
fn resolve_rx_offload(offload: FrameOffload, frame: &mut [u8]) -> RxMeta {
    match offload {
        FrameOffload::Validated => RxMeta::validated(),
        FrameOffload::NeedsChecksum {
            csum_start,
            csum_offset,
        } => {
            complete_partial_checksum(frame, usize::from(csum_start), usize::from(csum_offset));
            // Re-verify our completion in software rather than trust it.
            RxMeta::none()
        }
        // A transmit offload (checksum or segmentation) has no meaning on a
        // received frame; fall back to the software path (fail closed).
        FrameOffload::None | FrameOffload::TxChecksum { .. } | FrameOffload::TxSegment { .. } => {
            RxMeta::none()
        }
    }
}

/// Complete a device-partial transport checksum: fold the frame from
/// `csum_start` to the end (the field there holds the pseudo-header
/// partial sum) and store the result at `csum_start + csum_offset`.
///
/// Fails closed on out-of-range offsets — the frame is left with its
/// partial checksum, which the engine's software fold then rejects.
/// Returns whether the completion was applied.
fn complete_partial_checksum(frame: &mut [u8], csum_start: usize, csum_offset: usize) -> bool {
    let Some(field) = csum_start.checked_add(csum_offset) else {
        return false;
    };
    let Some(field_end) = field.checked_add(2) else {
        return false;
    };
    if csum_start >= frame.len() || field_end > frame.len() {
        return false;
    }
    let sum = internet_checksum(&frame[csum_start..]);
    frame[field..field_end].copy_from_slice(&sum.to_be_bytes());
    true
}

/// Map the engine's per-frame [`TxOffload`] onto the ring's
/// transport-neutral [`FrameOffload`], so a frame the engine asked the
/// device to checksum carries that request across the ring to the driver
/// (`plans/NETWORK.md` §2.3). A device that did not negotiate the offload
/// never receives one: the engine only attaches [`TxOffload::PartialChecksum`]
/// when the interface's `NetOffloads` advertised it.
pub(crate) fn frame_offload(offload: TxOffload) -> FrameOffload {
    match offload {
        TxOffload::None => FrameOffload::None,
        TxOffload::PartialChecksum {
            csum_start,
            csum_offset,
        } => FrameOffload::TxChecksum {
            csum_start,
            csum_offset,
        },
        TxOffload::TcpSegment {
            csum_start,
            csum_offset,
            gso_size,
            hdr_len,
            ipv6,
        } => FrameOffload::TxSegment {
            csum_start,
            csum_offset,
            gso_size,
            hdr_len,
            ipv6,
        },
    }
}

/// Follow a plain interface's device onto the link last `heard`: read the
/// facts again on a new attachment, apply the link, and on a link up onto
/// another attachment than the stack was built on, rejoin and transmit what
/// that sends, the device's filters brought in step first. What the facts and
/// the transmit's reply report is `heard` in turn, and the rejoin's events are
/// left in `out`.
///
/// Returns the group set's size when the device refused it.
///
/// # Errors
///
/// [`Errno::DeviceFault`] when the facts no longer describe the device the
/// channel was sized for, or the driver's failure to report them or to
/// transmit.
fn follow_link<F: FrameService>(
    interfaces: &mut [Interface],
    index: usize,
    fs: &mut F,
    heard: &mut Heard,
    now: Duration64,
    out: &mut StackOutput,
    mcast_scratch: &mut Vec<MacAddress>,
) -> Result<Option<usize>, Errno> {
    let iface = &mut interfaces[index];
    if heard.link.attachment == iface.facts.attachment.generation {
        iface.facts.link = heard.link.link;
    } else {
        let facts = fs.facts()?;
        if facts.validate().is_err() || !facts.same_device(&iface.facts) {
            return Err(Errno::DeviceFault);
        }
        iface.facts = facts;
        // The facts are the newest report of the link.
        heard.link = iface.facts.link_report();
    }
    iface.stack.set_link(iface.facts.link, now);
    let joined_here = iface
        .joined
        .is_some_and(|joined| joined.attachment.generation == iface.facts.attachment.generation);
    if iface.facts.link == LinkState::Down || joined_here {
        return Ok(None);
    }
    let rejoin = match iface.joined {
        Some(joined) => joined.rejoin_to(&iface.facts),
        None if iface.facts.mac != iface.stack.mac() => fresh(iface.facts.mac),
        None => Rejoin::Revalidate,
    };
    iface
        .stack
        .rejoin(rejoin, iface.facts.attachment.generation, out, now);
    iface.joined = Some(Joined::of(&iface.facts));
    let refused = push_multicast(interfaces, index, index, fs, mcast_scratch);
    let policy = interfaces[index].stack.rx_filter_policy();
    push_rx_filter(&mut interfaces[index], &policy, fs);
    if !out.frames.is_empty() {
        let (geometry, class) = (fs.geometry(), fs.class());
        let mut rings = FrameRings::bind(fs.region(), geometry, class)?;
        queue_frames(&mut rings.tx, &out.frames, Egress::Own);
        heard.ring(fs)?;
    }
    Ok(refused)
}

/// The engine's output frames, leaving a spare vector in their place so its
/// next output allocates nothing.
fn take_frames(out: &mut StackOutput, spare: &mut Vec<Vec<TxFrame>>) -> Vec<TxFrame> {
    core::mem::replace(&mut out.frames, spare.pop().unwrap_or_default())
}

/// Add `frames` to `tx` under `tag`, beside any already bound there, in a
/// spare vector when the tag needs an entry of its own.
fn tag_frames(
    tx: &mut FrameBatch,
    tag: [u8; IF_NAME_LEN],
    frames: impl Iterator<Item = TxFrame>,
    spare: &mut Vec<Vec<TxFrame>>,
) {
    if let Some((_, bound)) = tx.iter_mut().find(|(bound, _)| *bound == tag) {
        bound.extend(frames);
        return;
    }
    let mut entry = spare.pop().unwrap_or_default();
    entry.extend(frames);
    if !entry.is_empty() {
        tx.push((tag, entry));
    } else if entry.capacity() > 0 {
        spare.push(entry);
    }
}

/// Hand `frames`, which no channel can carry, back to the engine that built
/// them.
fn unsent(builder: &mut Stack, frames: &mut Vec<TxFrame>) {
    for frame in frames.drain(..) {
        builder.reclaim(frame.bytes);
    }
}

/// Feed every frame received on the hearer's attachment through its stack,
/// queueing the replies for `egress`, and answer whether it replied at all;
/// with no hearer the frames are dropped unread, so a ring nobody hears
/// cannot fill.
///
/// A multiqueue device (`plans/NETWORK.md` N7c-2) steers received frames
/// across several receive rings, so every one is drained: the engine is a
/// single stack, so all queues feed it and its replies share the one
/// transmit ring. Each is drained by one bounded pass, so a driver refilling
/// it as fast as it is read cannot pin the loop.
fn take_received(
    rings: &mut FrameRings<'_>,
    hearer: Option<(&mut Stack, u32)>,
    egress: Egress,
    scratch: &mut [u8],
    now: Duration64,
    out: &mut StackOutput,
    events: &mut Vec<StackEvent>,
) -> Result<bool, Errno> {
    let mut replied = false;
    let Some((stack, attachment)) = hearer else {
        for q in 0..rings.rx_queues() {
            rings.rx_ring(q)?.discard_queued()?;
        }
        return Ok(replied);
    };
    for q in 0..rings.rx_queues() {
        let (rx, tx) = rings.rx_with_tx(q)?;
        rx.take_pass(attachment, scratch, |frame, offload| {
            // A bogus checksum offset fails closed to the software path,
            // where the engine drops the frame.
            let meta = resolve_rx_offload(offload, frame);
            stack.on_frame_meta(frame, meta, now, out);
            events.append(&mut out.events);
            replied |= !out.frames.is_empty();
            queue_frames(tx, &out.frames, egress);
            Ok(())
        })?;
    }
    Ok(replied)
}

/// The attachment the frames a channel queues are stamped for.
#[derive(Copy, Clone)]
enum Egress {
    /// A plain interface's: each frame's own, the one its stack made it for.
    Own,
    /// A bond member's: the one last heard of the member, whatever the bond's
    /// stack made the frame for.
    Member(u32),
}

impl Egress {
    /// How a channel last heard on `link` stamps what it queues, as a bond
    /// `member` or not.
    const fn of(member: bool, link: LinkReport) -> Self {
        if member {
            Self::Member(link.attachment)
        } else {
            Self::Own
        }
    }
}

/// Queue engine output frames for `egress` until the ring is full, answering
/// how many it took: a caller that cannot wait for room drops the rest, and
/// the engine's own retransmission machinery recovers a lost frame. Each frame
/// carries its transmit offload, and the attachment it may leave on, across
/// the ring to the driver.
fn queue_frames(tx: &mut FrameRing<'_>, frames: &[TxFrame], egress: Egress) -> usize {
    frames
        .iter()
        .take_while(|frame| {
            let attachment = match egress {
                Egress::Own => frame.attachment,
                Egress::Member(attachment) => attachment,
            };
            tx.push_with(attachment, frame_offload(frame.offload), &frame.bytes)
                .is_ok()
        })
        .count()
}

/// Whether a datagram may leave through `iface`: the one `egress` names, or,
/// with none named, any interface but the loopback, which carries only what
/// is addressed to this host.
fn reaches(iface: &Interface, egress: Option<[u8; IF_NAME_LEN]>) -> bool {
    egress.map_or(iface.kind != NetIfKind::Loopback, |name| iface.name == name)
}

fn v4_of(bytes: [u8; 16]) -> Ipv4Addr {
    Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3])
}

/// What a pumped channel does for the stack it serves.
#[derive(Copy, Clone)]
struct Path {
    /// The stack's own output leaves by it.
    speaks: bool,
    /// It carries the stack's traffic: what it receives is the stack's.
    hears: bool,
}

impl Path {
    /// The part `interfaces[channel]` plays for `interfaces[target]`: a plain
    /// interface is all of its own path; a member speaks for its bond only
    /// as the path the bond's own output takes, and hears for it only while
    /// it carries the bond's traffic.
    fn of(interfaces: &[Interface], target: usize, channel: usize) -> Self {
        let member = member_id(interfaces[channel].name);
        match &interfaces[target].role {
            BondRole::Bond { engine, .. } => Self {
                speaks: engine.transmit_member(0) == Some(member),
                hears: engine.carries(member),
            },
            BondRole::Member { .. } | BondRole::None => Self {
                speaks: true,
                hears: true,
            },
        }
    }
}

/// An interface alias as a bond [`MemberId`]. The two are the same
/// fixed-width name; this names the intent (a member is keyed in the bond
/// engine by its interface alias).
fn member_id(name: [u8; IF_NAME_LEN]) -> MemberId {
    name
}

/// Resolve the physical channel alias a logical interface transmits on for
/// the flow `flow` hashes: a bond selects its member (the active member in
/// active-backup, flow-hashed in balance), a plain interface is itself,
/// and a member — never addressed directly — resolves to nothing. `None`
/// when a bond has no eligible member (fail closed). Only a balancing bond
/// spreads flows, so only it pays for the hash.
fn egress_tag(
    role: &BondRole,
    name: [u8; IF_NAME_LEN],
    flow: impl FnOnce() -> u64,
) -> Option<[u8; IF_NAME_LEN]> {
    match role {
        BondRole::Bond { engine, .. } if engine.mode() == BondMode::Balance => {
            engine.transmit_member(flow())
        }
        BondRole::Bond { engine, .. } => engine.transmit_member(0),
        BondRole::Member { .. } => None,
        BondRole::None => Some(name),
    }
}

/// A deterministic transmit flow hash over a destination and its transport
/// ports, for bond balance-mode member selection (`plans/NETWORK.md`
/// §6.3). The source address is left empty — a destination plus ports keys
/// a flow to one member for its life, and active-backup ignores the hash.
fn flow_of(key: HashSeed, dest: IpAddr, port_a: u16, port_b: u16) -> u64 {
    match dest {
        IpAddr::V4(v4) => flow_hash(key, &[], &v4.octets(), port_a, port_b),
        IpAddr::V6(v6) => flow_hash(key, &[], &v6.octets(), port_a, port_b),
    }
}

/// Project a resolved [`IpAddr`] onto the ABI [`NetServerAddr`] wire
/// shape (family plus the sixteen address bytes, a V4 server using the
/// first four).
fn server_addr_of(addr: IpAddr) -> NetServerAddr {
    match addr {
        IpAddr::V4(a) => NetServerAddr {
            family: NetAddrFamily::V4,
            addr: v4_bytes(a),
        },
        IpAddr::V6(a) => NetServerAddr {
            family: NetAddrFamily::V6,
            addr: a.octets(),
        },
    }
}

fn v4_bytes(addr: Ipv4Addr) -> [u8; 16] {
    let mut out = [0u8; 16];
    out[..4].copy_from_slice(&addr.octets());
    out
}

/// Apply an interface's IPv4 addressing (`network.conf` `<iface>.ipv4.*`)
/// to its `stack`: an address already held and a client already running are
/// kept, and `None` leaves the family enabled for an address given by hand.
///
/// # Errors
///
/// [`Errno::OutOfRange`] when the engine refuses a static address or its
/// gateway (fail closed).
fn apply_ipv4_config(
    stack: &mut Stack,
    ipv4: Option<NetIpv4Config>,
    rng: &mut DhcpRngFactory,
) -> Result<(), Errno> {
    match ipv4 {
        None => stack.set_ipv4_enabled(true),
        Some(NetIpv4Config::Disabled) => stack.set_ipv4_enabled(false),
        Some(NetIpv4Config::Static {
            addr,
            prefix,
            gateway,
        }) => {
            stack.set_ipv4_enabled(true);
            stack
                .set_ipv4_config(Ipv4Addr::from(addr), prefix, gateway.map(Ipv4Addr::from))
                .map_err(|_| Errno::OutOfRange)?;
        }
        Some(NetIpv4Config::Dhcp) => {
            if !stack.dhcp_active() {
                stack.enable_dhcp(rng());
            }
        }
    }
    Ok(())
}

/// Apply an interface's IPv6 addressing (`network.conf` `<iface>.ipv6.*`)
/// to its `stack`: an address already held and a client already running are
/// kept.
///
/// # Errors
///
/// [`Errno::OutOfRange`] when the engine refuses a static address or its
/// gateway (fail closed).
fn apply_ipv6_config(
    stack: &mut Stack,
    ipv6: NetIpv6Config,
    rng: &mut DhcpRngFactory,
    now: Duration64,
) -> Result<(), Errno> {
    match ipv6 {
        NetIpv6Config::Disabled => stack.set_ipv6_enabled(false, now),
        NetIpv6Config::Slaac => {
            stack.disable_dhcp6();
            stack.set_ipv6_enabled(true, now);
        }
        NetIpv6Config::Static {
            addr,
            prefix,
            gateway,
        } => {
            stack.disable_dhcp6();
            stack.set_ipv6_enabled(true, now);
            match stack.add_ipv6_static(Ipv6Addr::from(addr), prefix, now) {
                Ok(()) | Err(AddrError::Duplicate) => {}
                Err(_) => return Err(Errno::OutOfRange),
            }
            if let Some(gw) = gateway {
                stack
                    .add_route_v6(Ipv6Addr::UNSPECIFIED, 0, Some(Ipv6Addr::from(gw)))
                    .map_err(|_| Errno::OutOfRange)?;
            }
        }
        NetIpv6Config::Dhcp => {
            if !stack.dhcp6_active() {
                stack.enable_dhcp6(rng(), now);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod offload_tests {
    use super::{complete_partial_checksum, resolve_rx_offload};
    use alloc::vec;
    use tairix_abi::driver::net_ring::FrameOffload;
    use tairix_net::addr::Ipv4Addr;
    use tairix_net::stack::RxMeta;
    use tairix_net::udp::{self, Pseudo, UdpDatagram, PROTOCOL_UDP};

    const SRC: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
    const DST: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 9);

    /// A UDP datagram whose checksum field holds only the pseudo-header
    /// partial sum — exactly what a `NEEDS_CSUM` device delivers — paired
    /// with the correct checksum the completion must reproduce.
    fn partial_udp_datagram() -> (vec::Vec<u8>, [u8; 2]) {
        let pseudo = Pseudo::V4 {
            source: SRC,
            destination: DST,
        };
        let payload = b"partial-checksum";
        let mut dg = vec![0u8; udp::UDP_HEADER_LEN + payload.len()];
        udp::write(pseudo, 4000, 53, payload, &mut dg).expect("write");
        let correct = [dg[6], dg[7]];
        // A CHECKSUM_PARTIAL sender seeds the field with the raw
        // ones-complement sum of the pseudo-header.
        let udp_len = u16::try_from(dg.len()).expect("fits");
        let partial = !pseudo.seed(PROTOCOL_UDP, udp_len).finish();
        dg[6..8].copy_from_slice(&partial.to_be_bytes());
        (dg, correct)
    }

    #[test]
    fn complete_partial_checksum_reproduces_the_transport_checksum() {
        let (mut dg, correct) = partial_udp_datagram();
        assert!(complete_partial_checksum(&mut dg, 0, 6));
        assert_eq!([dg[6], dg[7]], correct);
        // The completed datagram now verifies against the pseudo-header.
        assert!(UdpDatagram::parse(
            Pseudo::V4 {
                source: SRC,
                destination: DST,
            },
            &dg,
        )
        .is_some());
    }

    #[test]
    fn complete_partial_checksum_fails_closed_on_out_of_range_offsets() {
        let mut frame = [0u8; 16];
        let before = frame;
        // csum_start at/after the end.
        assert!(!complete_partial_checksum(&mut frame, 16, 0));
        // The checksum field would run past the end.
        assert!(!complete_partial_checksum(&mut frame, 15, 4));
        // A bogus partial leaves the frame untouched (fail closed).
        assert_eq!(frame, before);
    }

    #[test]
    fn resolve_rx_offload_maps_each_tag() {
        let mut frame = [0u8; 32];
        assert_eq!(
            resolve_rx_offload(FrameOffload::None, &mut frame),
            RxMeta::none()
        );
        assert_eq!(
            resolve_rx_offload(FrameOffload::Validated, &mut frame),
            RxMeta::validated()
        );
        // A NeedsChecksum completes the fold in place, then reports the
        // software path so the engine re-verifies our completion.
        let (mut dg, correct) = partial_udp_datagram();
        let rx = resolve_rx_offload(
            FrameOffload::NeedsChecksum {
                csum_start: 0,
                csum_offset: 6,
            },
            &mut dg,
        );
        assert_eq!(rx, RxMeta::none());
        assert_eq!([dg[6], dg[7]], correct);
    }
}
