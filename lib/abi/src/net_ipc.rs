//! The network-stack service IPC protocol (`plans/NETWORK.md` N3b):
//! the reserved rendezvous `netstack` binds and the fixed-width,
//! fail-closed requests its admin surface and the sysinfo broker
//! present.
//!
//! Two request classes share the one endpoint:
//!
//! * **Admin mutation and counters** (`InterfaceList`, `AddrAdd`,
//!   `RouteAdd`, `Counters`) — gated on
//!   [`CapabilityId::NET_ADMIN`](crate::CapabilityId::NET_ADMIN).
//! * **Broker reads** (`InterfaceFacts`, `InterfaceState`) — the
//!   whole-system interface facts/state the System Information
//!   service pages on behalf of its own capability-checked clients,
//!   gated on
//!   [`CapabilityId::SYSINFO_INTROSPECT`](crate::CapabilityId::SYSINFO_INTROSPECT)
//!   exactly as the kernel's introspection primitive is: `netstack`
//!   answers whole state only to the sysinfo broker, and all
//!   per-client narrowing lives in that audited broker.
//!
//! Every decode fails closed: an unknown magic, version, operation, family,
//! name spelling, or a dirty reserved tail refuses rather than guessing.

use crate::driver::net::MAC_ADDRESS_LEN;
use crate::le::{decode_bool, put_u16, put_u32, put_u64, read_u16, read_u32, read_u64};
use crate::reply::{decode_status_reply, encode_status_reply, PAGE_HEADER_LEN, STATUS_REPLY_LEN};
use crate::time::Duration64;
use crate::Errno;

/// Reserved well-known call-endpoint id of the network-stack service
/// (`"NET1"` little-endian, the [`crate::display_ipc::DISPLAY_ENDPOINT`]
/// convention). Only the network stack's account binds it, holding
/// `CAP_IPC_BIND_PRIVILEGED` ([`crate::ipc::reserved_owner`]): a squatter
/// claiming the rendezvous first would receive interface mutations and serve
/// forged network state.
pub const NETSTACK_ENDPOINT: u64 = 0x4E45_5431;

/// Magic number identifying a netstack request (`"NST1"`
/// little-endian).
pub const NETSTACK_REQUEST_MAGIC: u32 = u32::from_le_bytes(*b"NST1");

/// The `netstack-v1` protocol version.
pub const NETSTACK_VERSION_V1: u16 = 1;

/// Byte length of an interface name field: NUL-padded ASCII.
pub const IF_NAME_LEN: usize = 16;

/// Most interfaces one paged read reports per call — a validation
/// bound on the reply size, not an interface-count capacity.
pub const NETSTACK_LIST_LIMIT_MAX: u16 = 32;

/// Most recursive DNS servers the active resolver set carries in one
/// [`ResolverServers`](NetstackRequest::ResolverServers) reply — a fixed
/// validation bound on the reply, not a capacity a hostile lease could ever
/// grow (`plans/DNS.md` DNS2).
/// Four covers a dual-stack host's DHCPv4 (RFC 2132 option 6) and DHCPv6
/// (RFC 3646 option 23) servers with room for a static pair; a resolver
/// only ever needs a handful, and the extras add nothing but attack
/// surface. Any surplus beyond this is dropped when the set is aggregated.
pub const MAX_RESOLVER_SERVERS: usize = 4;

/// Largest request the [`NETSTACK_ENDPOINT`] accepts.
///
/// Three distinct fixed-width framed messages arrive on the admin
/// endpoint: the 64-byte [`NetstackRequest`], the wider per-interface
/// [`NetInterfaceConfigMsg`], and the wider still [`NetBondConfigMsg`]
/// (each rich payload does not fit the 64-byte request enum, so each is
/// its own self-identifying frame, decoded by the transport before
/// [`NetstackRequest`], the `BindDriver`-interception precedent). The
/// receive buffer is sized to the largest so none is ever truncated.
pub const NETSTACK_MAX_REQUEST: usize = max_usize(
    NetstackRequest::WIRE_LEN,
    max_usize(NetInterfaceConfigMsg::WIRE_LEN, NetBondConfigMsg::WIRE_LEN),
);

/// The larger of two sizes, as a `const fn` (there is no `const`
/// [`Ord::max`] in a stable `const` context).
const fn max_usize(a: usize, b: usize) -> usize {
    if a >= b {
        a
    } else {
        b
    }
}

/// Split an address into the `(family, 16-byte block)` pair every address
/// field on this protocol carries; an IPv4 address occupies the first four
/// bytes and the rest are zero.
///
/// This and [`ip_from_parts`] are the one definition of that conversion, so
/// the stack, its socket clients, and the tools that render a wire address
/// cannot spell it three different ways.
#[must_use]
pub fn address_parts(address: core::net::IpAddr) -> (NetAddrFamily, [u8; 16]) {
    match address {
        core::net::IpAddr::V4(v4) => {
            let mut bytes = [0u8; 16];
            bytes[..4].copy_from_slice(&v4.octets());
            (NetAddrFamily::V4, bytes)
        }
        core::net::IpAddr::V6(v6) => (NetAddrFamily::V6, v6.octets()),
    }
}

/// Rebuild an address from the `(family, 16-byte block)` pair — the inverse
/// of [`address_parts`].
#[must_use]
pub fn ip_from_parts(family: NetAddrFamily, addr: [u8; 16]) -> core::net::IpAddr {
    match family {
        NetAddrFamily::V4 => {
            core::net::IpAddr::V4(core::net::Ipv4Addr::new(addr[0], addr[1], addr[2], addr[3]))
        }
        NetAddrFamily::V6 => core::net::IpAddr::V6(core::net::Ipv6Addr::from(addr)),
    }
}

/// Whether `address` names one node: not the unspecified address, a
/// multicast group or the IPv4 limited broadcast. Loopback does.
#[must_use]
pub fn is_unicast(address: core::net::IpAddr) -> bool {
    match address {
        core::net::IpAddr::V4(a) => !(a.is_unspecified() || a.is_multicast() || a.is_broadcast()),
        core::net::IpAddr::V6(a) => !(a.is_unspecified() || a.is_multicast()),
    }
}

/// Whether `address` names a host only on one link, so a spelling of it
/// carries the link it is on, `fe80::1%eth0`: an IPv6 link-local unicast
/// address (RFC 4291 §2.5.6). Every other address reaches its host through
/// the routing table, link or no link.
#[must_use]
pub fn names_a_link(address: core::net::IpAddr) -> bool {
    matches!(address, core::net::IpAddr::V6(v6) if v6.is_unicast_link_local())
}

/// The network `addr` is on under a `prefix`-bit prefix: `addr` with every
/// host bit cleared. A prefix of zero or wider than 32 bits names no network
/// and yields the unspecified address.
#[must_use]
pub fn ipv4_network(addr: core::net::Ipv4Addr, prefix: u8) -> core::net::Ipv4Addr {
    if prefix == 0 || prefix > 32 {
        return core::net::Ipv4Addr::UNSPECIFIED;
    }
    let bits = u32::from_be_bytes(addr.octets());
    core::net::Ipv4Addr::from(bits & (u32::MAX << (32 - u32::from(prefix))))
}

/// The IPv6 counterpart of [`ipv4_network`], over 128 bits.
#[must_use]
pub fn ipv6_network(addr: core::net::Ipv6Addr, prefix: u8) -> core::net::Ipv6Addr {
    if prefix == 0 || prefix > 128 {
        return core::net::Ipv6Addr::UNSPECIFIED;
    }
    let bits = u128::from_be_bytes(addr.octets());
    core::net::Ipv6Addr::from(bits & (u128::MAX << (128 - u32::from(prefix))))
}

/// [`ipv4_network`] or [`ipv6_network`], by `addr`'s family.
#[must_use]
pub fn ip_network(addr: core::net::IpAddr, prefix: u8) -> core::net::IpAddr {
    match addr {
        core::net::IpAddr::V4(v4) => core::net::IpAddr::V4(ipv4_network(v4, prefix)),
        core::net::IpAddr::V6(v6) => core::net::IpAddr::V6(ipv6_network(v6, prefix)),
    }
}

/// An IP address family as carried on this protocol.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
#[repr(u8)]
pub enum NetAddrFamily {
    /// IPv4; the address field's first four bytes are significant.
    V4 = 4,
    /// IPv6; all sixteen address bytes are significant.
    V6 = 6,
}

impl NetAddrFamily {
    /// The family an [`IpAddr`](core::net::IpAddr) belongs to.
    #[must_use]
    pub const fn of(address: core::net::IpAddr) -> Self {
        match address {
            core::net::IpAddr::V4(_) => Self::V4,
            core::net::IpAddr::V6(_) => Self::V6,
        }
    }

    /// The wire value for this family.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Recover a family from its wire value.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] if `value` names no family (fail closed).
    pub const fn from_u8(value: u8) -> Result<Self, Errno> {
        match value {
            4 => Ok(Self::V4),
            6 => Ok(Self::V6),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// Widest valid prefix length for this family.
    #[must_use]
    pub const fn max_prefix(self) -> u8 {
        match self {
            Self::V4 => 32,
            Self::V6 => 128,
        }
    }
}

/// The significant part of a NUL-padded interface-name field: its bytes
/// before the first NUL.
#[must_use]
pub fn if_name_bytes(name: &[u8; IF_NAME_LEN]) -> &[u8] {
    let len = name.iter().position(|&b| b == 0).unwrap_or(IF_NAME_LEN);
    &name[..len]
}

/// The name a NUL-padded interface-name field spells, or `"?"` for one that
/// is not text; a name decoded from the wire is validated ASCII and always is.
#[must_use]
pub fn if_name_str(name: &[u8; IF_NAME_LEN]) -> &str {
    core::str::from_utf8(if_name_bytes(name)).unwrap_or("?")
}

/// The interface-name field spelling `name`, NUL-padded.
///
/// # Errors
///
/// [`Errno::OutOfRange`] for a name [`validate_if_name`] refuses, or one
/// longer than [`IF_NAME_LEN`].
pub fn if_name_field(name: &str) -> Result<[u8; IF_NAME_LEN], Errno> {
    let mut field = [0u8; IF_NAME_LEN];
    field
        .get_mut(..name.len())
        .ok_or(Errno::OutOfRange)?
        .copy_from_slice(name.as_bytes());
    validate_if_name(&field)?;
    Ok(field)
}

/// Validate an interface-name field: NUL-padded, at most [`IF_NAME_LEN`]
/// significant bytes of lowercase ASCII letters, digits, `-` and `_`,
/// beginning with a letter or digit (the alias grammar of `plans/ALIAS.md`),
/// with nothing after the first NUL. The one rule every interface name meets,
/// from a configuration document to the wire.
///
/// Returns the significant length.
///
/// # Errors
///
/// [`Errno::OutOfRange`] on an empty name, an illegal byte, or a
/// non-NUL byte after the terminator.
pub fn validate_if_name(name: &[u8; IF_NAME_LEN]) -> Result<usize, Errno> {
    let significant = if_name_bytes(name);
    let lead = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    if !significant.first().is_some_and(lead)
        || !significant
            .iter()
            .all(|b| lead(b) || *b == b'-' || *b == b'_')
        || name[significant.len()..].iter().any(|&b| b != 0)
    {
        return Err(Errno::OutOfRange);
    }
    Ok(significant.len())
}

/// Stack-wide network policy delivered to `netstack` from the
/// `system.conf` `net.*` registry (`plans/NETWORK.md` §6.2).
///
/// `netstack` is the network-parsing sandbox and holds no filesystem
/// capability, so it cannot read `system.conf` itself: an FS-capable
/// component (init/devmgr) reads the config after the root unlock and
/// pushes these settings over the [`NetstackRequest::ApplyNetworkSettings`]
/// admin op. The mapping from the `lib/sysconfig` registry is exact —
/// `net.ipv4.enabled`, `net.ipv6.enabled`, and `net.tcp.syncookies`
/// (`always` ⇒ [`Self::syncookies_always`]; `auto` ⇒ the bounded
/// default), `net.ipv6.privacy`, `net.tcp.keepalive`, and `net.tcp.ecn`.
// These are independent stack-wide policy flags, each mapped one-to-one
// to a wire byte and a distinct `system.conf` key — not a state that
// enums would model better; grouping them into an enum would obscure the
// exact wire layout and the exact registry mapping.
#[allow(clippy::struct_excessive_bools)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NetworkSettings {
    /// Whether the IPv4 family is enabled stack-wide. When `false` an
    /// interface binds no IPv4 address and answers no IPv4/ARP, and a
    /// socket `open` for the family is refused.
    pub ipv4_enabled: bool,
    /// Whether the IPv6 family is enabled stack-wide. When `false` an
    /// interface forms no link-local, accepts no IPv6, and a socket
    /// `open` for the family is refused.
    pub ipv6_enabled: bool,
    /// Whether TCP SYN cookies are used unconditionally
    /// (`net.tcp.syncookies always`): the listener holds zero half-open
    /// state and answers every SYN with a stateless cookie. `false`
    /// selects the bounded half-open backlog (`auto`).
    pub syncookies_always: bool,
    /// Whether the stack forms RFC 8981 temporary (privacy) IPv6
    /// addresses in addition to the stable SLAAC address of each
    /// autonomous prefix (`net.ipv6.privacy`). `false` (the default)
    /// leaves only the stable address.
    pub ipv6_privacy: bool,
    /// Whether TCP connections send RFC 9293 §3.8.4 keepalive probes on an
    /// idle link (`net.tcp.keepalive`). When `true`, every new connection
    /// (actively opened and accepted alike) probes an idle peer after the
    /// standard idle interval and is torn down if the peer stops answering.
    /// `false` (the default, RFC 1122 §4.2.3.6) never probes and never
    /// tears an idle connection down for inactivity.
    pub tcp_keepalive: bool,
    /// Whether TCP connections negotiate RFC 3168 Explicit Congestion
    /// Notification (`net.tcp.ecn`). When `true`, every new connection
    /// (actively opened and accepted alike) offers ECN in its SYN/SYN-ACK
    /// and, once negotiated, marks eligible segments ECT(0) and reacts to a
    /// CE mark as a congestion signal instead of forcing a drop. `false`
    /// (the default) leaves connections Not-ECT.
    pub tcp_ecn: bool,
    /// Bytes of socket state the stack may hold across every principal
    /// ([`socket_budget_for_ram`], or the operator's `net.sockets.mem`
    /// override). Never zero — a decode refuses zero, because a stack
    /// that can hold no socket at all is a delivery bug rather than a
    /// policy anyone expresses.
    pub socket_budget_bytes: u64,
}

/// RAM of the smallest machine TAIRiX targets.
///
/// The socket budget is never sized below this machine's, so a stack
/// whose RAM figure is still unknown — the sysinfo query unanswered, or
/// the broker not yet running — serves a small board's worth of sockets
/// rather than none. Total RAM is reported as zero when unknown, and zero
/// admits nothing unless a caller states its own floor; this is that
/// floor, stated as a machine rather than as a bare figure.
const SMALLEST_MACHINE_BYTES: u64 = 256 * 1024 * 1024;

/// Share of the machine's RAM the network stack's socket state may hold.
///
/// An eighth. Networking is a first-class workload, and seven eighths
/// remain for the processes whose traffic those sockets carry. The figure
/// bounds the resource genuinely at stake — bytes the stack has actually
/// allocated — so the same budget serves a great many idle sockets or far
/// fewer fully-buffered connections, according to what the workload
/// really is, instead of the stack guessing which one to provision for.
const SOCKET_BUDGET_RAM_DIVISOR: u64 = 8;

/// Principals the budget always has room for at their full share, which
/// is what fixes the per-principal share at a sixteenth
/// ([`NetworkSettings::socket_bytes_per_principal`]).
const SOCKET_PRINCIPAL_SHARE_DIVISOR: u64 = 16;

/// Largest socket budget `net.sockets.mem` may name, in bytes.
///
/// A validation bound on an administrator's configuration text, not a
/// capacity: it stops a mistyped or pasted figure being read as a policy.
/// A machine whose derived budget would exceed it still gets the derived
/// budget — the bound constrains what may be *written*, never what RAM
/// yields.
pub const SOCKET_BUDGET_MAX_SETTABLE: u64 = 1 << 40;

/// Smallest socket budget `net.sockets.mem` may name, in bytes.
///
/// One principal's share of this must still admit a connection that can
/// carry data, so the floor is the per-principal divisor times what
/// [`NetworkSettings::connection_buffer_bytes`] needs to answer at all —
/// four times the smallest useful connection, since both directions come
/// out of the share and a connection is never handed all that is left.
/// Below it the stack would be configured into uselessness, which is an
/// outage an operator should be told about rather than given.
pub const SOCKET_BUDGET_MIN_SETTABLE: u64 = SOCKET_PRINCIPAL_SHARE_DIVISOR
    * MIN_CONNECTION_BUFFER_BYTES as u64
    * CONNECTION_BUFFER_SHARE_DIVISOR;

/// How much of a principal's remaining share one thing that buffers
/// connections may take: a quarter.
///
/// For a single connection, two of that is its two directions and the
/// other two leave room for a second, so the first cannot make the next
/// impossible. A listener's queue of completed connections takes the same
/// slice for the same reason — reserving all that is left for connections
/// nobody has accepted yet would leave nothing for the ones that are.
pub const CONNECTION_BUFFER_SHARE_DIVISOR: u64 = 4;

/// The smallest receive (or send) buffer a TCP connection is given.
///
/// A window below a few maximum-size segments stalls a transfer into
/// stop-and-wait, so this is a protocol floor rather than a capacity: the
/// budget declines to admit a connection it could only cripple, instead
/// of admitting one that cannot work.
pub const MIN_CONNECTION_BUFFER_BYTES: usize = 4 * 1460;

/// The largest receive (or send) buffer a TCP connection is given when
/// the budget is not the binding constraint.
///
/// A ceiling on *speculation*, not a capacity: beyond roughly a
/// bandwidth-delay product more buffering buys no throughput and only
/// adds queueing delay, so a connection is never handed more than this
/// however much budget is free.
pub const MAX_CONNECTION_BUFFER_BYTES: usize = 64 * 1024;

/// The socket-memory budget a machine with `total_ram_bytes` of usable
/// physical RAM carries, when the operator has not overridden it.
///
/// A derived budget over *measured* bytes, never a guessed count of
/// sockets: the stack admits whatever its real allocation allows, so an
/// idle workload reaches far more sockets than a fully-buffered one and
/// neither is provisioned for the other. `total_ram_bytes` is the System
/// Information API's total, which reports zero when it is unknown; a
/// figure below the smallest machine TAIRiX targets — zero included —
/// yields that machine's budget rather than nothing.
#[must_use]
pub fn socket_budget_for_ram(total_ram_bytes: u64) -> u64 {
    let bytes = if total_ram_bytes > SMALLEST_MACHINE_BYTES {
        total_ram_bytes
    } else {
        SMALLEST_MACHINE_BYTES
    };
    bytes / SOCKET_BUDGET_RAM_DIVISOR
}

impl NetworkSettings {
    /// Bytes of socket state any one principal may hold at once: a
    /// sixteenth of [`socket_budget_bytes`](Self::socket_budget_bytes).
    ///
    /// A fairness share of the budget rather than a fixed figure, so the
    /// guarantee it states — that the stack always has room for sixteen
    /// principals at their full share — holds on every machine instead of
    /// only on the one a constant was picked for.
    #[must_use]
    pub const fn socket_bytes_per_principal(&self) -> u64 {
        match self.socket_budget_bytes / SOCKET_PRINCIPAL_SHARE_DIVISOR {
            0 => 1,
            share => share,
        }
    }

    /// The send and receive ceiling a new connection is given, out of
    /// `remaining` bytes of its owner's share.
    ///
    /// Sized from what is actually left rather than from a fixed figure,
    /// so a principal opening many connections gets smaller windows on
    /// each instead of the first few taking the whole share — and the sum
    /// of the ceilings it hands out cannot exceed the share, which is what
    /// makes the budget hold without having to claw buffers back later.
    /// `None` when too little is left to give a connection a window it
    /// could work over: that is the point at which the stack refuses
    /// rather than admitting a connection it would cripple.
    #[must_use]
    pub fn connection_buffer_bytes(remaining: u64) -> Option<usize> {
        let per_direction = remaining / CONNECTION_BUFFER_SHARE_DIVISOR;
        if per_direction < MIN_CONNECTION_BUFFER_BYTES as u64 {
            return None;
        }
        let capped = per_direction.min(MAX_CONNECTION_BUFFER_BYTES as u64);
        usize::try_from(capped).ok()
    }
}

impl Default for NetworkSettings {
    /// The stack's safe pre-delivery defaults, matching the
    /// `lib/sysconfig` registry defaults: both families enabled, SYN
    /// cookies in `auto` mode (a bounded half-open backlog, not
    /// unconditional cookies), and the socket budget sized for a machine
    /// whose RAM is not yet known. These hold until an FS-capable
    /// component delivers the real `system.conf` policy.
    fn default() -> Self {
        Self {
            ipv4_enabled: true,
            ipv6_enabled: true,
            syncookies_always: false,
            ipv6_privacy: false,
            tcp_keepalive: false,
            tcp_ecn: false,
            socket_budget_bytes: socket_budget_for_ram(0),
        }
    }
}

/// One netstack-service operation.
///
/// Every request is one fixed-width frame; the service derives the
/// caller's authority from its kernel-attested origin, never from a
/// claimed field.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NetstackRequest {
    /// List the managed interfaces' names (admin surface).
    InterfaceList,
    /// Assign a static address to a named interface (admin surface).
    AddrAdd {
        /// The interface's admin-chosen alias, NUL-padded.
        iface: [u8; IF_NAME_LEN],
        /// Address family of `addr`.
        family: NetAddrFamily,
        /// On-link prefix length (`1..=max_prefix`).
        prefix: u8,
        /// The address; V4 uses the first four bytes.
        addr: [u8; 16],
    },
    /// Add a route through a named interface (admin surface).
    RouteAdd {
        /// The interface's admin-chosen alias, NUL-padded.
        iface: [u8; IF_NAME_LEN],
        /// Address family of `dest` (and `next_hop` when present).
        family: NetAddrFamily,
        /// Destination prefix length (`0..=max_prefix`; 0 is the
        /// default route).
        prefix: u8,
        /// The destination prefix; V4 uses the first four bytes.
        dest: [u8; 16],
        /// The gateway, or `None` for an on-link route.
        next_hop: Option<[u8; 16]>,
    },
    /// Page the whole system's interface stack counters (sysinfo
    /// broker).
    InterfaceCounters {
        /// First interface index to report.
        offset: u32,
        /// Most records to return (`1..=NETSTACK_LIST_LIMIT_MAX`).
        limit: u16,
    },
    /// Page the whole system's interface facts (sysinfo broker).
    InterfaceFacts {
        /// First interface index to report.
        offset: u32,
        /// Most records to return (`1..=NETSTACK_LIST_LIMIT_MAX`).
        limit: u16,
    },
    /// Page the whole system's interface link/address state (sysinfo
    /// broker).
    InterfaceState {
        /// First interface index to report.
        offset: u32,
        /// Most records to return (`1..=NETSTACK_LIST_LIMIT_MAX`).
        limit: u16,
    },
    /// The same pages for the discovery service alone, which reads each
    /// interface's discovery posture and the addresses an announcement of
    /// this host may carry. Gated on the caller being that service rather
    /// than on the broker's capability, which would show it every
    /// introspection the broker serves.
    DiscoveryInterfaces {
        /// First interface index to report.
        offset: u32,
        /// Most records to return (`1..=NETSTACK_LIST_LIMIT_MAX`).
        limit: u16,
    },
    /// Page the whole system's live per-interface throughput rates over a
    /// caller-requested window (sysinfo broker). Each record reports the
    /// rates averaged over the window that *actually* elapsed, which may be
    /// shorter than `window` when an interface's history is younger.
    InterfaceRates {
        /// First interface index to report.
        offset: u32,
        /// Most records to return (`1..=NETSTACK_LIST_LIMIT_MAX`).
        limit: u16,
        /// The rate-averaging window the caller requests.
        window: Duration64,
    },
    /// Page the whole system's open sockets (sysinfo broker; the
    /// `ss`/`netstat` socket table). A system-wide diagnostic: the
    /// records name the owning process and every connection's peer
    /// address, gated `CAP_SYSINFO_GLOBAL` at the broker.
    Sockets {
        /// First socket index to report.
        offset: u32,
        /// Most records to return (`1..=NETSTACK_LIST_LIMIT_MAX`).
        limit: u16,
    },
    /// Page every bond interface's members and their live health (sysinfo
    /// broker; `info:net/<bond>/members`, `state:net/<bond>/active-member`,
    /// and per-member health). One [`NetBondMemberRecord`] per (bond,
    /// member) pair, flattened in interface-table order then configured
    /// member order. A system-wide topology-and-state view, gated
    /// `CAP_SYSINFO_GLOBAL` at the broker like the other `state:net`
    /// surfaces.
    BondMembers {
        /// First (bond, member) pair to report.
        offset: u32,
        /// Most records to return (`1..=NETSTACK_LIST_LIMIT_MAX`).
        limit: u16,
    },
    /// Page every interface's neighbour cache — ARP and IPv6 Neighbour
    /// Discovery alike (sysinfo broker; `state:net/<iface>/neighbors`). One
    /// [`NetNeighborRecord`] per entry, in interface-table order. It names
    /// other hosts' link-layer addresses, so the broker gates it on
    /// `CAP_SYSINFO_HW`.
    Neighbors {
        /// First entry to report.
        offset: u32,
        /// Most records to return (`1..=NETSTACK_LIST_LIMIT_MAX`).
        limit: u16,
    },
    /// Page every interface's routes, including the IPv6 default routers
    /// learned from Router Advertisements (sysinfo broker;
    /// `state:net/<iface>/routes`). One [`NetRouteRecord`] per route, in
    /// interface-table order. System-wide topology, gated
    /// `CAP_SYSINFO_GLOBAL` at the broker.
    Routes {
        /// First route to report.
        offset: u32,
        /// Most records to return (`1..=NETSTACK_LIST_LIMIT_MAX`).
        limit: u16,
    },
    /// Bind a live NIC driver process's device channel to the managed
    /// interface `iface` (admin surface).
    ///
    /// The device manager sends this after it has spawned a NIC driver
    /// process and observed the driver publish its device-channel
    /// rendezvous: the stack becomes the [`crate::driver::net_channel`]
    /// client of `endpoint_id`, sizes the frame region from the device's
    /// facts, attaches, and manages the interface. Everything else the
    /// interface needs the stack learns from the driver's `Facts` reply.
    ///
    /// Naming an interface the stack already serves is that interface's
    /// device returning — a restarted driver, or the device back at its
    /// place — and the new channel replaces the old one; naming the channel
    /// the interface already has is answered as before, so a deliverer may
    /// repeat itself.
    BindDriver {
        /// The reserved device-channel call-endpoint id the NIC driver
        /// process bound (a [`crate::driver::net_channel::NET_CHANNEL_ENDPOINTS`]
        /// id); the stack `ipc_call`s it as the channel client.
        endpoint_id: u64,
        /// The interface's admin-chosen alias, NUL-padded.
        iface: [u8; IF_NAME_LEN],
        /// The stable hardware location of the NIC — the register-window
        /// base of the device manager's matched hardware-tree node — or
        /// `0` when none was resolved. The stack records it so a
        /// [`NetInterfaceConfigMsg`] may bind an admin alias to *this*
        /// physical device by [`NetInterfaceConfigMsg::match_node`],
        /// independent of MAC or discovery order (the `<iface>.match.node`
        /// key). Purely an identity the stack matches against; it is never
        /// treated as an address the stack may touch.
        node_location: u64,
        /// The hardware-tree node the driver published the channel as. A
        /// driver publishes its channel anew each time it starts, so this,
        /// not the endpoint, tells one instance's channel from the next.
        channel: u32,
    },
    /// The channel the driver published as `channel` left the tree with its
    /// device (admin surface): the stack lets the channel go and takes its
    /// interface's link down. The interface outlives its device, so the
    /// device returning resumes it.
    UnbindDriver {
        /// The node the channel was published as.
        channel: u32,
    },
    /// Apply the stack-wide `net.*` policy (admin surface). Pushed once
    /// after the root unlock by an FS-capable component; the pure state
    /// mutation the dispatcher applies (family enable at socket `open`
    /// and interface auto-config, SYN-cookie mode at `listen`).
    ApplyNetworkSettings(NetworkSettings),
    /// Report the host's active recursive-resolver server set (broker
    /// read).
    ///
    /// The one source of truth for the recursive DNS servers the host
    /// should query — the DHCPv4/DHCPv6-learned servers unioned with any
    /// statically configured ones, aggregated across every managed
    /// interface, deduplicated, and bounded by [`MAX_RESOLVER_SERVERS`].
    /// The reply is the shared paged frame
    /// ([`crate::reply::encode_page_reply`]) of [`NetServerAddr`]
    /// records — the same count-plus-records shape every broker read
    /// uses, so no second reply codec exists; the small,
    /// closed set fits one page. Both the system-information
    /// `net_resolver_servers` read and a userland resolver client consume
    /// this one answer, so the two can never disagree (`plans/DNS.md`
    /// DNS2). It carries no argument: the caller names no interface, the
    /// stack answers with the whole host's active set.
    ResolverServers,
    /// Report the network time servers the host's DHCP client(s) learned
    /// (broker read).
    ///
    /// The DHCPv4 option 42 / DHCPv6 option 56 (or the RFC 4075 option 31
    /// it supersedes) servers of every managed interface's *current* lease,
    /// aggregated in table order, deduplicated, and bounded by
    /// [`MAX_TIME_SERVERS`](crate::MAX_TIME_SERVERS). The reply is the same
    /// paged frame of [`NetServerAddr`] records
    /// [`Self::ResolverServers`] uses, and it carries no argument for the
    /// same reason: the caller names no interface, the stack answers with
    /// the whole host's set.
    ///
    /// Unlike the resolver set this one is **purely** DHCP-learned: a
    /// statically configured time server is the clock service's own
    /// `time.servers` configuration, which outranks this set rather than
    /// joining it (`plans/TIMESYNC.md` §3). What the network says is advice
    /// the clock service *prefers* over its built-in fallback, never
    /// authority — every sample a named server returns is still validated
    /// against the request's nonce and the plausibility window before any
    /// clock moves.
    TimeServers,
    /// Read the stack-wide TCP connection-defence counters (sysinfo
    /// broker; `stats:net/stack/…`, `plans/NETWORK.md` §5).
    ///
    /// The reply is a single [`NetStackDefenceCounters`] payload, not a
    /// page: the counters are the socket table's as a whole and have no
    /// per-interface home. Like [`Self::ResolverServers`] it carries no
    /// argument — the caller names nothing, the stack answers with its own
    /// totals.
    StackDefence,
}

/// Wire operation discriminant of [`NetstackRequest::InterfaceList`].
const OP_IF_LIST: u16 = 1;
/// Wire operation discriminant of [`NetstackRequest::AddrAdd`].
const OP_ADDR_ADD: u16 = 2;
/// Wire operation discriminant of [`NetstackRequest::RouteAdd`].
const OP_ROUTE_ADD: u16 = 3;
/// Wire operation discriminant of [`NetstackRequest::InterfaceCounters`].
const OP_IF_COUNTERS: u16 = 4;
/// Wire operation discriminant of [`NetstackRequest::InterfaceFacts`].
const OP_IF_FACTS: u16 = 5;
/// Wire operation discriminant of [`NetstackRequest::InterfaceState`].
const OP_IF_STATE: u16 = 6;
/// Wire operation discriminant of [`NetstackRequest::BindDriver`].
const OP_BIND_DRIVER: u16 = 7;
/// Wire operation discriminant of [`NetstackRequest::InterfaceRates`].
const OP_IF_RATES: u16 = 8;
/// Wire operation discriminant of [`NetstackRequest::Sockets`].
const OP_SOCKETS: u16 = 9;
/// Wire operation discriminant of [`NetstackRequest::ApplyNetworkSettings`].
const OP_APPLY_NET_SETTINGS: u16 = 10;
/// Wire operation discriminant of [`NetstackRequest::BondMembers`].
const OP_BOND_MEMBERS: u16 = 11;
/// Wire operation discriminant of [`NetstackRequest::ResolverServers`].
const OP_RESOLVER_SERVERS: u16 = 12;
/// Wire operation discriminant of [`NetstackRequest::StackDefence`].
const OP_STACK_DEFENCE: u16 = 13;
/// Wire operation discriminant of [`NetstackRequest::TimeServers`].
const OP_TIME_SERVERS: u16 = 14;
/// Wire operation discriminant of [`NetstackRequest::Neighbors`].
const OP_NEIGHBORS: u16 = 15;
/// Wire operation discriminant of [`NetstackRequest::Routes`].
const OP_ROUTES: u16 = 16;
/// Wire operation discriminant of [`NetstackRequest::DiscoveryInterfaces`].
const OP_DISCOVERY_IFACES: u16 = 17;
/// Wire operation discriminant of [`NetstackRequest::UnbindDriver`].
const OP_UNBIND_DRIVER: u16 = 18;

impl NetstackRequest {
    /// Encoded size on the wire: magic (4), version (2), op (2), and a
    /// 56-byte operation block whose unused tail must be zero.
    pub const WIRE_LEN: usize = 64;

    /// The operation word `self` is sent under.
    const fn op(&self) -> u16 {
        match self {
            Self::InterfaceList => OP_IF_LIST,
            Self::AddrAdd { .. } => OP_ADDR_ADD,
            Self::RouteAdd { .. } => OP_ROUTE_ADD,
            Self::InterfaceCounters { .. } => OP_IF_COUNTERS,
            Self::InterfaceFacts { .. } => OP_IF_FACTS,
            Self::InterfaceState { .. } => OP_IF_STATE,
            Self::BindDriver { .. } => OP_BIND_DRIVER,
            Self::InterfaceRates { .. } => OP_IF_RATES,
            Self::Sockets { .. } => OP_SOCKETS,
            Self::ApplyNetworkSettings(_) => OP_APPLY_NET_SETTINGS,
            Self::BondMembers { .. } => OP_BOND_MEMBERS,
            Self::ResolverServers => OP_RESOLVER_SERVERS,
            Self::StackDefence => OP_STACK_DEFENCE,
            Self::TimeServers => OP_TIME_SERVERS,
            Self::Neighbors { .. } => OP_NEIGHBORS,
            Self::Routes { .. } => OP_ROUTES,
            Self::DiscoveryInterfaces { .. } => OP_DISCOVERY_IFACES,
            Self::UnbindDriver { .. } => OP_UNBIND_DRIVER,
        }
    }

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        put_u32(&mut out, 0, NETSTACK_REQUEST_MAGIC);
        put_u16(&mut out, 4, NETSTACK_VERSION_V1);
        put_u16(&mut out, 6, self.op());
        match *self {
            Self::InterfaceList
            | Self::ResolverServers
            | Self::TimeServers
            | Self::StackDefence => {}
            Self::AddrAdd {
                iface,
                family,
                prefix,
                addr,
            } => {
                out[8..24].copy_from_slice(&iface);
                out[24] = family.as_u8();
                out[25] = prefix;
                out[26..42].copy_from_slice(&addr);
            }
            Self::RouteAdd {
                iface,
                family,
                prefix,
                dest,
                next_hop,
            } => {
                out[8..24].copy_from_slice(&iface);
                out[24] = family.as_u8();
                out[25] = prefix;
                out[26..42].copy_from_slice(&dest);
                if let Some(gateway) = next_hop {
                    out[42] = 1;
                    out[43..59].copy_from_slice(&gateway);
                }
            }
            Self::InterfaceCounters { offset, limit }
            | Self::InterfaceFacts { offset, limit }
            | Self::InterfaceState { offset, limit }
            | Self::DiscoveryInterfaces { offset, limit }
            | Self::Sockets { offset, limit }
            | Self::BondMembers { offset, limit }
            | Self::Neighbors { offset, limit }
            | Self::Routes { offset, limit } => put_page(&mut out, offset, limit),
            Self::InterfaceRates {
                offset,
                limit,
                window,
            } => {
                put_page(&mut out, offset, limit);
                out[14..26].copy_from_slice(&window.to_le_bytes());
            }
            Self::BindDriver {
                endpoint_id,
                iface,
                node_location,
                channel,
            } => {
                put_u64(&mut out, 8, endpoint_id);
                out[16..32].copy_from_slice(&iface);
                put_u64(&mut out, 32, node_location);
                put_u32(&mut out, 40, channel);
            }
            Self::UnbindDriver { channel } => put_u32(&mut out, 8, channel),
            Self::ApplyNetworkSettings(settings) => {
                out[8] = u8::from(settings.ipv4_enabled);
                out[9] = u8::from(settings.ipv6_enabled);
                out[10] = u8::from(settings.syncookies_always);
                out[11] = u8::from(settings.ipv6_privacy);
                out[12] = u8::from(settings.tcp_keepalive);
                out[13] = u8::from(settings.tcp_ecn);
                put_u64(&mut out, 16, settings.socket_budget_bytes);
            }
        }
        out
    }

    /// Decode from `bytes`, failing closed on any malformed input.
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] — `bytes` cannot hold a whole
    ///   request.
    /// * [`Errno::BadMagic`] — wrong magic or a dirty reserved tail.
    /// * [`Errno::AbiVersionUnsupported`] — not `netstack-v1`.
    /// * [`Errno::OutOfRange`] — an unknown operation or family, an
    ///   invalid interface name, or a prefix outside the family's
    ///   bounds.
    /// * [`Errno::LengthOutOfRange`] — a paging limit outside
    ///   `1..=`[`NETSTACK_LIST_LIMIT_MAX`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        if read_u32(bytes, 0) != NETSTACK_REQUEST_MAGIC {
            return Err(Errno::BadMagic);
        }
        if read_u16(bytes, 4) != NETSTACK_VERSION_V1 {
            return Err(Errno::AbiVersionUnsupported);
        }
        let op = read_u16(bytes, 6);
        match op {
            OP_IF_LIST => {
                reserved_zero(bytes, 8)?;
                Ok(Self::InterfaceList)
            }
            OP_ADDR_ADD => decode_addr_add(bytes),
            OP_ROUTE_ADD => decode_route_add(bytes),
            OP_IF_FACTS | OP_IF_STATE | OP_DISCOVERY_IFACES | OP_IF_COUNTERS | OP_SOCKETS
            | OP_BOND_MEMBERS | OP_NEIGHBORS | OP_ROUTES => {
                reserved_zero(bytes, 14)?;
                let (offset, limit) = paged_offset_limit(bytes)?;
                Ok(match op {
                    OP_IF_FACTS => Self::InterfaceFacts { offset, limit },
                    OP_IF_STATE => Self::InterfaceState { offset, limit },
                    OP_DISCOVERY_IFACES => Self::DiscoveryInterfaces { offset, limit },
                    OP_IF_COUNTERS => Self::InterfaceCounters { offset, limit },
                    OP_SOCKETS => Self::Sockets { offset, limit },
                    OP_BOND_MEMBERS => Self::BondMembers { offset, limit },
                    OP_NEIGHBORS => Self::Neighbors { offset, limit },
                    _ => Self::Routes { offset, limit },
                })
            }
            OP_IF_RATES => {
                reserved_zero(bytes, 26)?;
                let (offset, limit) = paged_offset_limit(bytes)?;
                let window = Duration64::from_bytes(&bytes[14..26])?;
                Ok(Self::InterfaceRates {
                    offset,
                    limit,
                    window,
                })
            }
            OP_BIND_DRIVER => decode_bind_driver(bytes),
            OP_UNBIND_DRIVER => {
                reserved_zero(bytes, 12)?;
                Ok(Self::UnbindDriver {
                    channel: read_u32(bytes, 8),
                })
            }
            OP_APPLY_NET_SETTINGS => Ok(Self::ApplyNetworkSettings(decode_settings(bytes)?)),
            // The argument-free reads: nothing but the op word, so any byte
            // past it is a smuggled payload.
            OP_RESOLVER_SERVERS | OP_TIME_SERVERS | OP_STACK_DEFENCE => {
                reserved_zero(bytes, 8)?;
                Ok(match op {
                    OP_RESOLVER_SERVERS => Self::ResolverServers,
                    OP_TIME_SERVERS => Self::TimeServers,
                    _ => Self::StackDefence,
                })
            }
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// Write a paged read's `offset`/`limit` page window, which every one of them
/// carries in the same two slots.
fn put_page(out: &mut [u8; NetstackRequest::WIRE_LEN], offset: u32, limit: u16) {
    put_u32(out, 8, offset);
    put_u16(out, 12, limit);
}

/// Decode the [`NetstackRequest::AddrAdd`] operation block.
fn decode_addr_add(bytes: &[u8]) -> Result<NetstackRequest, Errno> {
    reserved_zero(bytes, 42)?;
    let iface = if_name(bytes)?;
    let family = NetAddrFamily::from_u8(bytes[24])?;
    let prefix = bytes[25];
    if prefix == 0 || prefix > family.max_prefix() {
        return Err(Errno::OutOfRange);
    }
    let addr = address(bytes, 26, family)?;
    Ok(NetstackRequest::AddrAdd {
        iface,
        family,
        prefix,
        addr,
    })
}

/// Decode the [`NetstackRequest::RouteAdd`] operation block.
fn decode_route_add(bytes: &[u8]) -> Result<NetstackRequest, Errno> {
    reserved_zero(bytes, 59)?;
    let iface = if_name(bytes)?;
    let family = NetAddrFamily::from_u8(bytes[24])?;
    let prefix = bytes[25];
    if prefix > family.max_prefix() {
        return Err(Errno::OutOfRange);
    }
    let dest = address(bytes, 26, family)?;
    let next_hop = match bytes[42] {
        0 => {
            if bytes[43..59].iter().any(|&b| b != 0) {
                return Err(Errno::BadMagic);
            }
            None
        }
        1 => Some(address(bytes, 43, family)?),
        _ => return Err(Errno::OutOfRange),
    };
    Ok(NetstackRequest::RouteAdd {
        iface,
        family,
        prefix,
        dest,
        next_hop,
    })
}

/// Read and validate the interface-name field at bytes `8..24`.
fn if_name(bytes: &[u8]) -> Result<[u8; IF_NAME_LEN], Errno> {
    let mut name = [0u8; IF_NAME_LEN];
    name.copy_from_slice(&bytes[8..24]);
    validate_if_name(&name)?;
    Ok(name)
}

/// Read an address field, refusing a V4 address with a dirty tail.
fn address(bytes: &[u8], from: usize, family: NetAddrFamily) -> Result<[u8; 16], Errno> {
    let mut addr = [0u8; 16];
    addr.copy_from_slice(&bytes[from..from + 16]);
    if family == NetAddrFamily::V4 && addr[4..].iter().any(|&b| b != 0) {
        return Err(Errno::BadMagic);
    }
    Ok(addr)
}

/// Read and bounds-check the paging `offset` (u32 at 8) and `limit`
/// (u16 at 12) shared by every paged list/rates/sockets request.
///
/// A `limit` of zero or one above [`NETSTACK_LIST_LIMIT_MAX`] fails closed
/// with [`Errno::LengthOutOfRange`]. The reserved-tail check differs per
/// operation (the rates request carries a window past the limit), so it
/// stays in each arm.
fn paged_offset_limit(bytes: &[u8]) -> Result<(u32, u16), Errno> {
    let offset = read_u32(bytes, 8);
    let limit = read_u16(bytes, 12);
    if limit == 0 || limit > NETSTACK_LIST_LIMIT_MAX {
        return Err(Errno::LengthOutOfRange);
    }
    Ok((offset, limit))
}

/// Decode the [`NetstackRequest::BindDriver`] operation block: the
/// endpoint id (bytes 8..16), the interface name (16..32), the NIC's
/// hardware location (32..40) and the channel's node (40..44), with a zero
/// reserved tail past it.
fn decode_bind_driver(bytes: &[u8]) -> Result<NetstackRequest, Errno> {
    reserved_zero(bytes, 44)?;
    let endpoint_id = read_u64(bytes, 8);
    let mut iface = [0u8; IF_NAME_LEN];
    iface.copy_from_slice(&bytes[16..32]);
    validate_if_name(&iface)?;
    Ok(NetstackRequest::BindDriver {
        endpoint_id,
        iface,
        node_location: read_u64(bytes, 32),
        channel: read_u32(bytes, 40),
    })
}

/// Decode the [`NetworkSettings`] operation block: six wire booleans at
/// bytes 8..14, two reserved bytes, then the socket-memory budget at
/// 16..24. Enforces a zero pad and a zero reserved tail.
///
/// A zero budget is refused: no policy expresses "hold no socket at all",
/// so a zero on the wire is a deliverer's bug, and adopting it would
/// silently take the stack off the air.
fn decode_settings(bytes: &[u8]) -> Result<NetworkSettings, Errno> {
    if bytes[14] != 0 || bytes[15] != 0 {
        return Err(Errno::BadMagic);
    }
    reserved_zero(bytes, 24)?;
    let socket_budget_bytes = read_u64(bytes, 16);
    if socket_budget_bytes == 0 {
        return Err(Errno::OutOfRange);
    }
    Ok(NetworkSettings {
        ipv4_enabled: decode_bool(bytes[8])?,
        ipv6_enabled: decode_bool(bytes[9])?,
        syncookies_always: decode_bool(bytes[10])?,
        ipv6_privacy: decode_bool(bytes[11])?,
        tcp_keepalive: decode_bool(bytes[12])?,
        tcp_ecn: decode_bool(bytes[13])?,
        socket_budget_bytes,
    })
}

/// Refuse a request whose reserved tail (from `from` to the end of the
/// fixed frame) carries any non-zero byte.
fn reserved_zero(bytes: &[u8], from: usize) -> Result<(), Errno> {
    if bytes[from..NetstackRequest::WIRE_LEN]
        .iter()
        .any(|&b| b != 0)
    {
        return Err(Errno::BadMagic);
    }
    Ok(())
}

/// What a [`NetstackRequest::BindDriver`] bound: the device's own hardware
/// address, which is how the device manager knows which `network.conf`
/// configuration the interface takes, and the interface serving it, which a
/// returning device keeps whatever name it was offered.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BoundDriver {
    /// The device's own hardware address.
    pub mac: [u8; MAC_ADDRESS_LEN],
    /// The interface serving it.
    pub iface: [u8; IF_NAME_LEN],
}

/// Wire length of the reply to a [`NetstackRequest::BindDriver`]: the status
/// word, then the [`BoundDriver`]'s address and interface name.
pub const BIND_DRIVER_REPLY_LEN: usize = STATUS_REPLY_LEN + MAC_ADDRESS_LEN + IF_NAME_LEN;

/// Encode the reply to a [`NetstackRequest::BindDriver`]: what it bound, or
/// the refusal alone.
#[must_use]
pub fn encode_bind_driver_reply(result: Result<BoundDriver, Errno>) -> [u8; BIND_DRIVER_REPLY_LEN] {
    let mut out = [0u8; BIND_DRIVER_REPLY_LEN];
    out[..STATUS_REPLY_LEN].copy_from_slice(&encode_status_reply(result.map(|_| ())));
    if let Ok(bound) = result {
        let (mac, iface) = out[STATUS_REPLY_LEN..].split_at_mut(MAC_ADDRESS_LEN);
        mac.copy_from_slice(&bound.mac);
        iface.copy_from_slice(&bound.iface);
    }
    out
}

/// Decode the reply to a [`NetstackRequest::BindDriver`].
///
/// # Errors
///
/// The refusal the reply carries, [`Errno::BufferTooSmall`] for a success
/// too short to say what it bound, or [`validate_if_name`]'s refusal of the
/// name it carries.
pub fn decode_bind_driver_reply(bytes: &[u8]) -> Result<BoundDriver, Errno> {
    decode_status_reply(bytes)?;
    let body = bytes
        .get(STATUS_REPLY_LEN..BIND_DRIVER_REPLY_LEN)
        .ok_or(Errno::BufferTooSmall)?;
    let (mac, iface) = body.split_at(MAC_ADDRESS_LEN);
    let bound = BoundDriver {
        mac: <[u8; MAC_ADDRESS_LEN]>::try_from(mac).map_err(|_| Errno::BufferTooSmall)?,
        iface: <[u8; IF_NAME_LEN]>::try_from(iface).map_err(|_| Errno::BufferTooSmall)?,
    };
    validate_if_name(&bound.iface)?;
    Ok(bound)
}

/// Magic number identifying a per-interface configuration message
/// (`"NIC1"` little-endian). Distinct from [`NETSTACK_REQUEST_MAGIC`] so
/// the transport can tell the two framed messages apart on the one admin
/// endpoint.
pub const NET_INTERFACE_CONFIG_MAGIC: u32 = u32::from_le_bytes(*b"NIC1");

/// The `net-iface-config-v1` message version.
pub const NET_INTERFACE_CONFIG_VERSION_V1: u16 = 1;

/// The IPv4 addressing an interface configuration requests
/// (`network.conf` `<iface>.ipv4.*`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NetIpv4Config {
    /// IPv4 is administratively disabled on this interface: it binds no
    /// IPv4 address and answers no IPv4/ARP.
    Disabled,
    /// A static IPv4 assignment.
    Static {
        /// The interface address (network byte order).
        addr: [u8; 4],
        /// The on-link prefix length, in bits (`1..=32`).
        prefix: u8,
        /// The optional default gateway (network byte order); the engine
        /// requires it to lie inside the connected subnet.
        gateway: Option<[u8; 4]>,
    },
    /// Dynamic addressing via the RFC 2131 DHCPv4 client: the stack's
    /// interface engine runs a DHCP client on this interface and applies
    /// the leased address, mask, and default route for the lease's life.
    /// The message carries no address fields (the lease supplies them).
    Dhcp,
}

/// The IPv6 addressing an interface configuration requests
/// (`network.conf` `<iface>.ipv6.*`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NetIpv6Config {
    /// IPv6 is administratively disabled on this interface: it forms no
    /// link-local and accepts no IPv6.
    Disabled,
    /// Stateless address autoconfiguration (RFC 4862): the interface forms
    /// its link-local and adopts advertised prefixes. A static address may
    /// still be assigned alongside SLAAC via [`Self::Static`].
    Slaac,
    /// A static IPv6 assignment (the interface additionally keeps its
    /// autoconfigured link-local; SLAAC and a static address coexist).
    Static {
        /// The interface address (network byte order).
        addr: [u8; 16],
        /// The on-link prefix length, in bits (`1..=128`).
        prefix: u8,
        /// The optional default-router next hop (network byte order); an
        /// IPv6 gateway is commonly link-local and need not lie inside the
        /// interface prefix, so it is validated only as a unicast address.
        gateway: Option<[u8; 16]>,
    },
    /// Stateful dynamic addressing via the RFC 8415 DHCPv6 client: the
    /// stack's interface engine runs a DHCPv6 client on this interface and
    /// applies the leased IA_NA address for the lease's life. The interface
    /// still forms its link-local (DHCPv6 rides on it); the message carries
    /// no static address fields (the lease supplies the address).
    Dhcp,
}

/// Wire discriminant of [`NetIpv4Config::Disabled`].
const IPV4_METHOD_DISABLED: u8 = 0;
/// Wire discriminant of [`NetIpv4Config::Static`].
const IPV4_METHOD_STATIC: u8 = 1;
/// Wire discriminant of [`NetIpv4Config::Dhcp`].
const IPV4_METHOD_DHCP: u8 = 2;
/// Wire discriminant of [`NetIpv6Config::Disabled`].
const IPV6_METHOD_DISABLED: u8 = 0;
/// Wire discriminant of [`NetIpv6Config::Slaac`].
const IPV6_METHOD_SLAAC: u8 = 1;
/// Wire discriminant of [`NetIpv6Config::Static`].
const IPV6_METHOD_STATIC: u8 = 2;
/// Wire discriminant of [`NetIpv6Config::Dhcp`].
const IPV6_METHOD_DHCP: u8 = 3;

/// One managed interface's declarative configuration, pushed to
/// `netstack` post-unlock by the FS-capable device manager (which reads
/// `/System/Settings/Network/network.conf` through `lib/netconfig` — the
/// network-parsing sandbox holds no filesystem capability).
///
/// The interface is identified by its **stable hardware identity** — its
/// MAC — not by discovery order: `netstack` is the only component that
/// holds each interface's MAC (from the driver's `Facts`), so it matches a
/// configuration to the bound interface by [`Self::match_mac`] and renames
/// that interface to the admin-chosen [`Self::alias`]. A message with no
/// MAC selector matches an interface already bearing `alias` (the
/// apply-by-alias path).
///
/// The payload's address fields do not fit the 64-byte [`NetstackRequest`]
/// enum, so this is a **separate** self-identifying frame (its own
/// [`NET_INTERFACE_CONFIG_MAGIC`]), decoded by the service transport before
/// [`NetstackRequest`] — the `BindDriver`-interception precedent.
///
/// Every decode fails closed (unknown magic/version/method, an out-of-range
/// prefix, a present-flag that is not `0`/`1`, or a dirty reserved tail);
/// [`Self::validate`] additionally enforces the semantic invariants
/// (unicast addresses, an on-subnet IPv4 gateway) so the service can apply
/// the whole message atomically — a refusal leaves the interface untouched.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NetInterfaceConfigMsg {
    /// The interface's admin-chosen alias, NUL-padded.
    pub alias: [u8; IF_NAME_LEN],
    /// The stable MAC identity to match, or `None` to match by `alias`.
    pub match_mac: Option<[u8; MAC_ADDRESS_LEN]>,
    /// The stable hardware-node location to match (a NIC's register-window
    /// base, the [`NetstackRequest::BindDriver::node_location`] the stack
    /// recorded), or `None` to match by [`Self::match_mac`]/`alias`. This
    /// is the `<iface>.match.node` binding: it names *which physical device*
    /// the alias belongs to by where it sits on the bus, independent of MAC
    /// or discovery order. Purely an identity to match; never an address
    /// the stack touches.
    pub match_node: Option<u64>,
    /// The requested IPv4 addressing.
    pub ipv4: NetIpv4Config,
    /// The requested IPv6 addressing.
    pub ipv6: NetIpv6Config,
    /// The link MTU override, or `0` to keep the device-reported MTU.
    pub mtu: u16,
    /// The statically configured recursive DNS servers for this interface
    /// (`<iface>.dns.servers`), empty when none are set. They join the
    /// interface's DHCP-learned servers in the host's active resolver set.
    pub dns: NetDnsServers,
    /// What link-local service discovery may do on it
    /// (`<iface>.discovery.mode`).
    pub discovery: DiscoveryPosture,
}

impl NetInterfaceConfigMsg {
    /// Whether this configuration names its interface by alias alone, with
    /// no hardware selector: a bond's own addressing.
    #[must_use]
    pub const fn names_by_alias(&self) -> bool {
        self.match_mac.is_none() && self.match_node.is_none()
    }

    /// Whether this configuration's hardware selector names the interface
    /// whose device MAC is `mac` and whose hardware location is
    /// `node_location`: its MAC where it names one, else its node, which never
    /// names an unresolved location (`0`). Never one it names by alias alone.
    #[must_use]
    pub fn selects(&self, mac: &[u8; MAC_ADDRESS_LEN], node_location: u64) -> bool {
        match (self.match_mac, self.match_node) {
            (Some(wanted), _) => wanted == *mac,
            (None, Some(node)) => node_location != 0 && node_location == node,
            (None, None) => false,
        }
    }

    /// Encoded size on the wire: magic (4), version (2), `mac_present`
    /// (1), reserved (1), alias (16), mac (6), ipv4 {method (1), prefix
    /// (1), addr (4), `gw_present` (1), gw (4)}, ipv6 {method (1), prefix
    /// (1), addr (16), `gw_present` (1), gw (16)}, mtu (2), `node_present`
    /// (1, byte 78), the discovery posture (1, byte 79), `match_node` (8,
    /// bytes 80..88), and the DNS-server list ([`NetDnsServers::WIRE_LEN`],
    /// bytes 88..).
    pub const WIRE_LEN: usize = 88 + NetDnsServers::WIRE_LEN;

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        put_u32(&mut out, 0, NET_INTERFACE_CONFIG_MAGIC);
        put_u16(&mut out, 4, NET_INTERFACE_CONFIG_VERSION_V1);
        if let Some(mac) = self.match_mac {
            out[6] = 1;
            out[24..30].copy_from_slice(&mac);
        }
        out[8..24].copy_from_slice(&self.alias);
        match self.ipv4 {
            NetIpv4Config::Disabled => out[30] = IPV4_METHOD_DISABLED,
            NetIpv4Config::Static {
                addr,
                prefix,
                gateway,
            } => {
                out[30] = IPV4_METHOD_STATIC;
                out[31] = prefix;
                out[32..36].copy_from_slice(&addr);
                if let Some(gw) = gateway {
                    out[36] = 1;
                    out[37..41].copy_from_slice(&gw);
                }
            }
            NetIpv4Config::Dhcp => out[30] = IPV4_METHOD_DHCP,
        }
        match self.ipv6 {
            NetIpv6Config::Disabled => out[41] = IPV6_METHOD_DISABLED,
            NetIpv6Config::Slaac => out[41] = IPV6_METHOD_SLAAC,
            NetIpv6Config::Static {
                addr,
                prefix,
                gateway,
            } => {
                out[41] = IPV6_METHOD_STATIC;
                out[42] = prefix;
                out[43..59].copy_from_slice(&addr);
                if let Some(gw) = gateway {
                    out[59] = 1;
                    out[60..76].copy_from_slice(&gw);
                }
            }
            NetIpv6Config::Dhcp => out[41] = IPV6_METHOD_DHCP,
        }
        put_u16(&mut out, 76, self.mtu);
        if let Some(node) = self.match_node {
            out[78] = 1;
            put_u64(&mut out, 80, node);
        }
        out[79] = self.discovery.as_u8();
        out[88..88 + NetDnsServers::WIRE_LEN].copy_from_slice(&self.dns.to_le_bytes());
        out
    }

    /// Decode from `bytes`, failing closed on any malformed input.
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] — `bytes` cannot hold a whole message.
    /// * [`Errno::BadMagic`] — wrong magic, a present-flag that is not
    ///   `0`/`1`, a set field behind a clear present-flag, or a dirty
    ///   reserved tail.
    /// * [`Errno::AbiVersionUnsupported`] — not `net-iface-config-v1`.
    /// * [`Errno::OutOfRange`] — an unknown method or discovery posture, an
    ///   out-of-range or zero static prefix, or an invalid alias.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        if read_u32(bytes, 0) != NET_INTERFACE_CONFIG_MAGIC {
            return Err(Errno::BadMagic);
        }
        if read_u16(bytes, 4) != NET_INTERFACE_CONFIG_VERSION_V1 {
            return Err(Errno::AbiVersionUnsupported);
        }
        // The mac-present padding (7) is reserved. The DNS-server list
        // occupies bytes 88.. and is decoded (and validated for its own
        // filler) below.
        if bytes[7] != 0 {
            return Err(Errno::BadMagic);
        }
        let discovery = DiscoveryPosture::from_u8(bytes[79])?;
        let match_node = match bytes[78] {
            0 => {
                if bytes[80..88].iter().any(|&b| b != 0) {
                    return Err(Errno::BadMagic);
                }
                None
            }
            1 => Some(read_u64(bytes, 80)),
            _ => return Err(Errno::OutOfRange),
        };
        let match_mac = match bytes[6] {
            0 => {
                if bytes[24..30].iter().any(|&b| b != 0) {
                    return Err(Errno::BadMagic);
                }
                None
            }
            1 => {
                let mut mac = [0u8; MAC_ADDRESS_LEN];
                mac.copy_from_slice(&bytes[24..30]);
                Some(mac)
            }
            _ => return Err(Errno::OutOfRange),
        };
        let mut alias = [0u8; IF_NAME_LEN];
        alias.copy_from_slice(&bytes[8..24]);
        validate_if_name(&alias)?;
        let ipv4 = decode_ipv4_config(bytes)?;
        let ipv6 = decode_ipv6_config(bytes)?;
        let mtu = read_u16(bytes, 76);
        let dns = NetDnsServers::from_bytes(&bytes[88..88 + NetDnsServers::WIRE_LEN])?;
        Ok(Self {
            alias,
            match_mac,
            match_node,
            ipv4,
            ipv6,
            mtu,
            dns,
            discovery,
        })
    }

    /// Enforce the semantic invariants the structural decode cannot, so the
    /// service can apply the whole message atomically.
    ///
    /// * A static IPv4/IPv6 address is a genuine **unicast** host address
    ///   (not unspecified, loopback, multicast, or — for v4 — broadcast).
    /// * A static IPv4 gateway lies inside the connected subnet (the engine
    ///   refuses an off-subnet v4 next hop that could never resolve
    ///   on-link). An IPv6 gateway is only required to be unicast: an IPv6
    ///   default router is routinely a link-local next hop outside the
    ///   interface prefix.
    /// * An MTU override is at least the IPv6 minimum link MTU (1280).
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] on any violated invariant (fail closed).
    pub fn validate(&self) -> Result<(), Errno> {
        if self.mtu != 0 && self.mtu < 1280 {
            return Err(Errno::OutOfRange);
        }
        if let NetIpv4Config::Static {
            addr,
            prefix,
            gateway,
        } = self.ipv4
        {
            let host = core::net::Ipv4Addr::from(addr);
            if host.is_unspecified()
                || host.is_loopback()
                || host.is_multicast()
                || host.is_broadcast()
            {
                return Err(Errno::OutOfRange);
            }
            if let Some(gw) = gateway {
                if !ipv4_same_subnet(addr, gw, prefix) {
                    return Err(Errno::OutOfRange);
                }
            }
        }
        if let NetIpv6Config::Static { addr, gateway, .. } = self.ipv6 {
            let host = core::net::Ipv6Addr::from(addr);
            if host.is_unspecified() || host.is_loopback() || host.is_multicast() {
                return Err(Errno::OutOfRange);
            }
            if let Some(gw) = gateway {
                let gw = core::net::Ipv6Addr::from(gw);
                if gw.is_unspecified() || gw.is_multicast() {
                    return Err(Errno::OutOfRange);
                }
            }
        }
        // Loopback stays allowed: a local resolver.
        for server in self.dns.as_slice() {
            if !is_unicast(ip_from_parts(server.family, server.addr)) {
                return Err(Errno::OutOfRange);
            }
        }
        Ok(())
    }
}

/// Decode the IPv4 configuration block (bytes 30..41), enforcing the
/// disabled-method zero invariants and the `gw_present` flag.
fn decode_ipv4_config(bytes: &[u8]) -> Result<NetIpv4Config, Errno> {
    let prefix = bytes[31];
    let mut addr = [0u8; 4];
    addr.copy_from_slice(&bytes[32..36]);
    match bytes[30] {
        IPV4_METHOD_DISABLED => {
            if prefix != 0 || addr != [0; 4] || bytes[36..41].iter().any(|&b| b != 0) {
                return Err(Errno::BadMagic);
            }
            Ok(NetIpv4Config::Disabled)
        }
        IPV4_METHOD_STATIC => {
            if prefix == 0 || prefix > 32 {
                return Err(Errno::OutOfRange);
            }
            let gateway = decode_gateway_v4(bytes)?;
            Ok(NetIpv4Config::Static {
                addr,
                prefix,
                gateway,
            })
        }
        IPV4_METHOD_DHCP => {
            // DHCP carries no static address fields; the whole IPv4
            // address block must be zero (a set field is a malformed
            // message, not a silently-ignored one).
            if prefix != 0 || addr != [0; 4] || bytes[36..41].iter().any(|&b| b != 0) {
                return Err(Errno::BadMagic);
            }
            Ok(NetIpv4Config::Dhcp)
        }
        _ => Err(Errno::OutOfRange),
    }
}

/// Decode the IPv4 gateway (present flag at 36, address at 37..41).
fn decode_gateway_v4(bytes: &[u8]) -> Result<Option<[u8; 4]>, Errno> {
    match bytes[36] {
        0 => {
            if bytes[37..41].iter().any(|&b| b != 0) {
                return Err(Errno::BadMagic);
            }
            Ok(None)
        }
        1 => {
            let mut gw = [0u8; 4];
            gw.copy_from_slice(&bytes[37..41]);
            Ok(Some(gw))
        }
        _ => Err(Errno::OutOfRange),
    }
}

/// Decode the IPv6 configuration block (bytes 41..76), enforcing the
/// disabled/slaac zero invariants and the `gw_present` flag.
fn decode_ipv6_config(bytes: &[u8]) -> Result<NetIpv6Config, Errno> {
    let prefix = bytes[42];
    let mut addr = [0u8; 16];
    addr.copy_from_slice(&bytes[43..59]);
    let addressless = prefix == 0 && addr == [0; 16] && bytes[59..76].iter().all(|&b| b == 0);
    match bytes[41] {
        IPV6_METHOD_DISABLED => {
            if !addressless {
                return Err(Errno::BadMagic);
            }
            Ok(NetIpv6Config::Disabled)
        }
        IPV6_METHOD_SLAAC => {
            if !addressless {
                return Err(Errno::BadMagic);
            }
            Ok(NetIpv6Config::Slaac)
        }
        IPV6_METHOD_STATIC => {
            if prefix == 0 || prefix > 128 {
                return Err(Errno::OutOfRange);
            }
            let gateway = decode_gateway_v6(bytes)?;
            Ok(NetIpv6Config::Static {
                addr,
                prefix,
                gateway,
            })
        }
        IPV6_METHOD_DHCP => {
            // DHCPv6 carries no static address fields; the whole IPv6
            // address block must be zero (a set field is a malformed
            // message, not a silently-ignored one).
            if !addressless {
                return Err(Errno::BadMagic);
            }
            Ok(NetIpv6Config::Dhcp)
        }
        _ => Err(Errno::OutOfRange),
    }
}

/// Decode the IPv6 gateway (present flag at 59, address at 60..76).
fn decode_gateway_v6(bytes: &[u8]) -> Result<Option<[u8; 16]>, Errno> {
    match bytes[59] {
        0 => {
            if bytes[60..76].iter().any(|&b| b != 0) {
                return Err(Errno::BadMagic);
            }
            Ok(None)
        }
        1 => {
            let mut gw = [0u8; 16];
            gw.copy_from_slice(&bytes[60..76]);
            Ok(Some(gw))
        }
        _ => Err(Errno::OutOfRange),
    }
}

/// Whether `gateway` lies in the same IPv4 subnet as `addr` at `prefix`
/// bits (`prefix` in `1..=32`, guaranteed by the decoder).
fn ipv4_same_subnet(addr: [u8; 4], gateway: [u8; 4], prefix: u8) -> bool {
    ipv4_network(addr.into(), prefix) == ipv4_network(gateway.into(), prefix)
}

/// Largest number of member NICs a single bond aggregates, on the wire.
///
/// This is the [`NetBondConfigMsg`] frame's own capacity bound. It is the
/// single definition the `lib/net::bond` engine and the `lib/netconfig`
/// grammar both key their own `MAX_BOND_MEMBERS` to, so the wire, the
/// engine, and the configuration store can never disagree on the limit.
pub const NET_BOND_MAX_MEMBERS: usize = 8;

/// Magic number identifying a bond-configuration message (`"NBC1"`
/// little-endian). Distinct from [`NETSTACK_REQUEST_MAGIC`] and
/// [`NET_INTERFACE_CONFIG_MAGIC`] so the transport can tell all three
/// framed messages apart on the one admin endpoint.
pub const NET_BOND_CONFIG_MAGIC: u32 = u32::from_le_bytes(*b"NBC1");

/// The `net-bond-config-v1` message version.
pub const NET_BOND_CONFIG_VERSION_V1: u16 = 1;

/// The framed messages the network stack's admin endpoint takes, told apart
/// by their leading magic.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NetstackFrame {
    /// A [`NetstackRequest`].
    Request,
    /// A [`NetInterfaceConfigMsg`].
    InterfaceConfig,
    /// A [`NetBondConfigMsg`].
    BondConfig,
}

impl NetstackFrame {
    /// The message `bytes` claim to be, so each is decoded once, as itself,
    /// and refused with its own reason.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] for fewer bytes than a magic, and
    /// [`Errno::BadMagic`] for a magic no admin message carries.
    pub fn of(bytes: &[u8]) -> Result<Self, Errno> {
        match crate::le::read_magic(bytes)? {
            NETSTACK_REQUEST_MAGIC => Ok(Self::Request),
            NET_INTERFACE_CONFIG_MAGIC => Ok(Self::InterfaceConfig),
            NET_BOND_CONFIG_MAGIC => Ok(Self::BondConfig),
            _ => Err(Errno::BadMagic),
        }
    }
}

/// A bond's transmit policy, on the wire (`plans/NETWORK.md` §6.3). A
/// closed set mirroring the `lib/net::bond::BondMode` engine policy and the
/// `lib/netconfig` grammar; LACP/802.3ad is a future in-place extension.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum NetBondMode {
    /// One transmitting member at a time with ordered failover.
    ActiveBackup = 0,
    /// Flow-hashed transmit spread across the eligible members.
    Balance = 1,
}

impl NetBondMode {
    /// The wire value for this mode.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Recover a mode from its wire value.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] if `value` names no mode (fail closed).
    pub const fn from_u8(value: u8) -> Result<Self, Errno> {
        match value {
            0 => Ok(Self::ActiveBackup),
            1 => Ok(Self::Balance),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// One bond (link-aggregation) interface's declarative configuration,
/// pushed to `netstack` post-unlock by the FS-capable device manager
/// (which reads `/System/Settings/Network/network.conf` through
/// `lib/netconfig` — the network-parsing sandbox holds no filesystem
/// capability). The `plans/NETWORK.md` §6.3 companion of
/// [`NetInterfaceConfigMsg`]: it names the bond's members, transmit
/// policy, failover monitor interval, and optional primary member. The
/// bond's own addressing is applied separately, through a
/// [`NetInterfaceConfigMsg`] naming the bond by its [`Self::alias`].
///
/// The members are named by their admin-chosen aliases (the member
/// interfaces must already be renamed to those aliases by their own
/// [`NetInterfaceConfigMsg`]s); the bond composes them by name, never by
/// discovery order.
///
/// Like [`NetInterfaceConfigMsg`] this is a **separate** self-identifying
/// frame (its own [`NET_BOND_CONFIG_MAGIC`]), decoded by the service
/// transport before [`NetstackRequest`]. Every decode fails closed
/// (unknown magic/version/mode, a bad present-flag, an out-of-range member
/// count, an invalid alias, or a dirty reserved region); [`Self::validate`]
/// additionally enforces the semantic invariants (at least two members, no
/// duplicate members, a primary that is one of the members, a positive
/// monitor interval) so the service can apply the whole message atomically.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NetBondConfigMsg {
    /// The bond interface's admin-chosen alias, NUL-padded.
    pub alias: [u8; IF_NAME_LEN],
    /// The transmit policy.
    pub mode: NetBondMode,
    /// The failover health-monitor interval (the anti-flap up-delay a
    /// recovered member must stay up for before readmission).
    pub monitor_interval: Duration64,
    /// The primary member's alias that reclaims the transmit path whenever
    /// eligible, or `None` to leave the current active in place until it
    /// fails.
    pub primary: Option<[u8; IF_NAME_LEN]>,
    /// The member interfaces' admin-chosen aliases (the first
    /// [`Self::member_count`] entries are significant, NUL-padded).
    pub members: [[u8; IF_NAME_LEN]; NET_BOND_MAX_MEMBERS],
    /// The number of significant entries in [`Self::members`]
    /// (`2..=NET_BOND_MAX_MEMBERS`).
    pub member_count: u8,
}

impl NetBondConfigMsg {
    /// Encoded size on the wire: magic (4), version (2), mode (1),
    /// `primary_present` (1), alias (16), `monitor_interval`
    /// (`Duration64`), primary (16), `member_count` (1), reserved (3),
    /// and the member-alias table.
    pub const WIRE_LEN: usize = 56 + NET_BOND_MAX_MEMBERS * IF_NAME_LEN;

    /// Byte offset of the member-alias table.
    const MEMBERS_OFF: usize = 56;

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        put_u32(&mut out, 0, NET_BOND_CONFIG_MAGIC);
        put_u16(&mut out, 4, NET_BOND_CONFIG_VERSION_V1);
        out[6] = self.mode.as_u8();
        if let Some(primary) = self.primary {
            out[7] = 1;
            out[36..52].copy_from_slice(&primary);
        }
        out[8..24].copy_from_slice(&self.alias);
        out[24..36].copy_from_slice(&self.monitor_interval.to_le_bytes());
        out[52] = self.member_count;
        for (index, member) in self.members.iter().enumerate() {
            let base = Self::MEMBERS_OFF + index * IF_NAME_LEN;
            out[base..base + IF_NAME_LEN].copy_from_slice(member);
        }
        out
    }

    /// Decode from `bytes`, failing closed on any malformed input.
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] — `bytes` cannot hold a whole message.
    /// * [`Errno::BadMagic`] — wrong magic, a present-flag that is not
    ///   `0`/`1`, a set primary behind a clear present-flag, or a dirty
    ///   reserved region.
    /// * [`Errno::AbiVersionUnsupported`] — not `net-bond-config-v1`.
    /// * [`Errno::OutOfRange`] — an unknown mode, an out-of-range member
    ///   count, or an invalid alias/member/primary name.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        if read_u32(bytes, 0) != NET_BOND_CONFIG_MAGIC {
            return Err(Errno::BadMagic);
        }
        if read_u16(bytes, 4) != NET_BOND_CONFIG_VERSION_V1 {
            return Err(Errno::AbiVersionUnsupported);
        }
        // Reserved region after member_count must be zero.
        if bytes[53..56].iter().any(|&b| b != 0) {
            return Err(Errno::BadMagic);
        }
        let mode = NetBondMode::from_u8(bytes[6])?;
        let mut alias = [0u8; IF_NAME_LEN];
        alias.copy_from_slice(&bytes[8..24]);
        validate_if_name(&alias)?;
        let monitor_interval = Duration64::from_bytes(&bytes[24..36])?;
        let primary = match bytes[7] {
            0 => {
                if bytes[36..52].iter().any(|&b| b != 0) {
                    return Err(Errno::BadMagic);
                }
                None
            }
            1 => {
                let mut name = [0u8; IF_NAME_LEN];
                name.copy_from_slice(&bytes[36..52]);
                validate_if_name(&name)?;
                Some(name)
            }
            _ => return Err(Errno::OutOfRange),
        };
        let member_count = bytes[52];
        if (member_count as usize) > NET_BOND_MAX_MEMBERS {
            return Err(Errno::OutOfRange);
        }
        let mut members = [[0u8; IF_NAME_LEN]; NET_BOND_MAX_MEMBERS];
        for (index, member) in members.iter_mut().enumerate() {
            let base = Self::MEMBERS_OFF + index * IF_NAME_LEN;
            member.copy_from_slice(&bytes[base..base + IF_NAME_LEN]);
            if index < member_count as usize {
                // A significant member must be a valid alias.
                validate_if_name(member)?;
            } else if member.iter().any(|&b| b != 0) {
                // An insignificant slot must be zero (fail closed).
                return Err(Errno::BadMagic);
            }
        }
        Ok(Self {
            alias,
            mode,
            monitor_interval,
            primary,
            members,
            member_count,
        })
    }

    /// The significant member aliases (`&self.members[..member_count]`).
    #[must_use]
    pub fn members(&self) -> &[[u8; IF_NAME_LEN]] {
        &self.members[..self.member_count as usize]
    }

    /// Enforce the semantic invariants the structural decode cannot, so the
    /// service can apply the whole bond atomically.
    ///
    /// * At least two members (a one-member "bond" is not aggregation).
    /// * No duplicate member alias.
    /// * A declared primary is one of the members.
    /// * A positive monitor interval (a zero anti-flap up-delay would admit
    ///   a flapping member instantly).
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] on any violated invariant (fail closed).
    pub fn validate(&self) -> Result<(), Errno> {
        if (self.member_count as usize) < 2 {
            return Err(Errno::OutOfRange);
        }
        let members = self.members();
        for (index, member) in members.iter().enumerate() {
            if members[index + 1..].iter().any(|other| other == member) {
                return Err(Errno::OutOfRange);
            }
        }
        if let Some(primary) = self.primary {
            if !members.contains(&primary) {
                return Err(Errno::OutOfRange);
            }
        }
        if self.monitor_interval.secs() < 0
            || (self.monitor_interval.secs() == 0 && self.monitor_interval.subsec_nanos() == 0)
        {
            return Err(Errno::OutOfRange);
        }
        Ok(())
    }
}

/// The kind of link an interface record describes.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum NetIfKind {
    /// A wired Ethernet-framed device.
    Ethernet = 0,
    /// The stack's own loopback interface.
    Loopback = 1,
    /// A link-aggregation (bond) virtual interface composed over two or
    /// more member NICs (`plans/NETWORK.md` §6.3). It owns the addresses,
    /// routes, and neighbour caches; its members carry none.
    Bond = 2,
    /// A Wi-Fi radio's link: Ethernet-framed, but moving between networks
    /// as the radio joins them.
    Wireless = 3,
}

impl NetIfKind {
    /// The wire value for this kind.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Recover a kind from its wire value.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] if `value` names no kind (fail closed).
    pub const fn from_u8(value: u8) -> Result<Self, Errno> {
        match value {
            0 => Ok(Self::Ethernet),
            1 => Ok(Self::Loopback),
            2 => Ok(Self::Bond),
            3 => Ok(Self::Wireless),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// The kind's display name (`ethernet`, `loopback`, `bond`, `wireless`).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Ethernet => "ethernet",
            Self::Loopback => "loopback",
            Self::Bond => "bond",
            Self::Wireless => "wireless",
        }
    }
}

/// One interface's static facts (`info:net/<iface>/…`, plan §5): the
/// response record of the interface-facts page.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NetInterfaceFactsRecord {
    /// The interface's admin-chosen alias, NUL-padded.
    pub name: [u8; IF_NAME_LEN],
    /// The link kind.
    pub kind: NetIfKind,
    /// The device's 48-bit link-layer address. Sensitive: the sysinfo
    /// broker gates the query exposing it on `CAP_SYSINFO_HW`.
    pub mac: [u8; MAC_ADDRESS_LEN],
    /// Link MTU in bytes.
    pub mtu: u32,
    /// The negotiated offload set
    /// ([`NetOffloads`](crate::driver::net::NetOffloads) bits).
    pub offloads: u32,
    /// Receive-queue count (at least 1).
    pub rx_queues: u16,
}

impl NetInterfaceFactsRecord {
    /// Encoded size: name (16), kind (1), mac (6), reserved (1),
    /// mtu (4), offloads (4), `rx_queues` (2), reserved (2).
    pub const WIRE_LEN: usize = 36;

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[..16].copy_from_slice(&self.name);
        out[16] = self.kind.as_u8();
        out[17..23].copy_from_slice(&self.mac);
        put_u32(&mut out, 24, self.mtu);
        put_u32(&mut out, 28, self.offloads);
        put_u16(&mut out, 32, self.rx_queues);
        out
    }

    /// Decode from `bytes`, failing closed on any malformed record.
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] — `bytes` cannot hold a record.
    /// * [`Errno::BadMagic`] — a dirty reserved byte.
    /// * [`Errno::OutOfRange`] — an invalid name, kind, offload set,
    ///   MTU, or a zero receive-queue count.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        if bytes[23] != 0 || bytes[34] != 0 || bytes[35] != 0 {
            return Err(Errno::BadMagic);
        }
        let mut name = [0u8; IF_NAME_LEN];
        name.copy_from_slice(&bytes[..16]);
        validate_if_name(&name)?;
        let kind = NetIfKind::from_u8(bytes[16])?;
        let mut mac = [0u8; MAC_ADDRESS_LEN];
        mac.copy_from_slice(&bytes[17..23]);
        let mtu = read_u32(bytes, 24);
        let offloads = read_u32(bytes, 28);
        crate::driver::net::NetOffloads::from_bits(offloads)?;
        let rx_queues = read_u16(bytes, 32);
        if !(crate::driver::net::DeviceFacts::MIN_MTU..=crate::driver::net::DeviceFacts::MAX_MTU)
            .contains(&mtu)
            || rx_queues == 0
        {
            return Err(Errno::OutOfRange);
        }
        Ok(Self {
            name,
            kind,
            mac,
            mtu,
            offloads,
            rx_queues,
        })
    }
}

/// What link-local service discovery may do on an interface
/// (`plans/ZEROCONF.md` §7).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum DiscoveryPosture {
    /// Nothing: the discovery groups are not joined, so no discovery traffic
    /// is sent or received there.
    Off = 1,
    /// Consume the segment and announce nothing: the posture of a network
    /// nobody has classified.
    #[default]
    Browse = 2,
    /// Browse, and announce this computer by its own name and the services it
    /// offers.
    Publish = 3,
}

impl DiscoveryPosture {
    /// The wire value.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// The posture a wire value names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for any other value.
    pub const fn from_u8(value: u8) -> Result<Self, Errno> {
        match value {
            1 => Ok(Self::Off),
            2 => Ok(Self::Browse),
            3 => Ok(Self::Publish),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// Address assignment state carried in a state record.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum NetAddrState {
    /// Assigned and usable.
    Preferred = 0,
    /// Undergoing duplicate address detection.
    Tentative = 1,
    /// Valid but past its preferred lifetime.
    Deprecated = 2,
}

impl NetAddrState {
    /// The wire value for this state.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Recover a state from its wire value.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] if `value` names no state (fail closed).
    pub const fn from_u8(value: u8) -> Result<Self, Errno> {
        match value {
            0 => Ok(Self::Preferred),
            1 => Ok(Self::Tentative),
            2 => Ok(Self::Deprecated),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// One bound address inside a state record.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NetIfAddr {
    /// Address family.
    pub family: NetAddrFamily,
    /// On-link prefix length.
    pub prefix: u8,
    /// Assignment state.
    pub state: NetAddrState,
    /// The address; V4 uses the first four bytes.
    pub addr: [u8; 16],
    /// An RFC 8981 temporary address: one the host rotates so its traffic
    /// carries no lasting identifier.
    pub temporary: bool,
}

/// [`NetIfAddr`] flag bit: a temporary address.
const ADDR_TEMPORARY: u8 = 0x01;

impl NetIfAddr {
    /// Encoded size: family (1), prefix (1), state (1), flags (1), address
    /// (16).
    pub const WIRE_LEN: usize = 20;

    fn write(&self, out: &mut [u8]) {
        out[0] = self.family.as_u8();
        out[1] = self.prefix;
        out[2] = self.state.as_u8();
        if self.temporary {
            out[3] = ADDR_TEMPORARY;
        }
        out[4..20].copy_from_slice(&self.addr);
    }

    fn read(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes[3] & !ADDR_TEMPORARY != 0 {
            return Err(Errno::BadMagic);
        }
        let family = NetAddrFamily::from_u8(bytes[0])?;
        let prefix = bytes[1];
        if prefix > family.max_prefix() {
            return Err(Errno::OutOfRange);
        }
        let state = NetAddrState::from_u8(bytes[2])?;
        let mut addr = [0u8; 16];
        addr.copy_from_slice(&bytes[4..20]);
        let temporary = bytes[3] & ADDR_TEMPORARY != 0;
        // Temporary addresses are IPv6's alone (RFC 8981).
        if family == NetAddrFamily::V4 && (temporary || addr[4..].iter().any(|&b| b != 0)) {
            return Err(Errno::BadMagic);
        }
        Ok(Self {
            family,
            prefix,
            state,
            addr,
            temporary,
        })
    }
}

/// Most addresses one state record reports — a reply-size validation
/// bound; an interface with more reports its first
/// [`NET_IF_MAX_ADDRS`] (the engine's own table is separately bounded).
pub const NET_IF_MAX_ADDRS: usize = 8;

/// One interface's live link/address state (`state:net/<iface>/…`,
/// plan §5): the response record of the interface-state page.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NetInterfaceStateRecord {
    /// The interface's admin-chosen alias, NUL-padded.
    pub name: [u8; IF_NAME_LEN],
    /// What the interface is: a reader deciding whether the machine reaches
    /// a network passes over the loopback interface, which is always up.
    pub kind: NetIfKind,
    /// Whether the link carries frames.
    pub link_up: bool,
    /// How many entries of `addrs` are significant.
    pub addr_count: u8,
    /// The bound addresses; entries past `addr_count` must be zero.
    pub addrs: [NetIfAddr; NET_IF_MAX_ADDRS],
    /// What link-local service discovery may do on it.
    pub discovery: DiscoveryPosture,
}

impl NetInterfaceStateRecord {
    /// Encoded size: name (16), link (1), count (1), kind (1), discovery
    /// posture (1), addresses (8 × 20).
    pub const WIRE_LEN: usize = 20 + NET_IF_MAX_ADDRS * NetIfAddr::WIRE_LEN;

    /// A zeroed address slot (the padding value past `addr_count`).
    pub const EMPTY_ADDR: NetIfAddr = NetIfAddr {
        family: NetAddrFamily::V4,
        prefix: 0,
        state: NetAddrState::Preferred,
        addr: [0; 16],
        temporary: false,
    };

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[..16].copy_from_slice(&self.name);
        out[16] = u8::from(self.link_up);
        out[17] = self.addr_count;
        out[18] = self.kind.as_u8();
        out[19] = self.discovery.as_u8();
        for (index, addr) in self.addrs.iter().enumerate().take(self.addr_count as usize) {
            addr.write(&mut out[20 + index * NetIfAddr::WIRE_LEN..]);
        }
        out
    }

    /// Decode from `bytes`, failing closed on any malformed record.
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] — `bytes` cannot hold a record.
    /// * [`Errno::BadMagic`] — a dirty reserved bit, or a non-zero address
    ///   slot past `addr_count`.
    /// * [`Errno::OutOfRange`] — an invalid name, kind, link flag, count,
    ///   family, prefix, address state, or discovery posture.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        let discovery = DiscoveryPosture::from_u8(bytes[19])?;
        let mut name = [0u8; IF_NAME_LEN];
        name.copy_from_slice(&bytes[..16]);
        validate_if_name(&name)?;
        let kind = NetIfKind::from_u8(bytes[18])?;
        let link_up = decode_bool(bytes[16])?;
        let addr_count = bytes[17];
        if addr_count as usize > NET_IF_MAX_ADDRS {
            return Err(Errno::OutOfRange);
        }
        let mut addrs = [Self::EMPTY_ADDR; NET_IF_MAX_ADDRS];
        for (index, slot) in addrs.iter_mut().enumerate() {
            let field =
                &bytes[20 + index * NetIfAddr::WIRE_LEN..20 + (index + 1) * NetIfAddr::WIRE_LEN];
            if index < addr_count as usize {
                *slot = NetIfAddr::read(field)?;
            } else if field.iter().any(|&b| b != 0) {
                return Err(Errno::BadMagic);
            }
        }
        Ok(Self {
            name,
            kind,
            link_up,
            addr_count,
            addrs,
            discovery,
        })
    }
}

/// One interface's monotonic stack counters (the counter payload of a
/// [`NetInterfaceCountersRecord`]; `stats:net`, plan §5).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct NetCounters {
    /// Frames received from the device.
    pub rx_frames: u64,
    /// Bytes received from the device (every received frame's whole
    /// Ethernet length, dropped frames included).
    pub rx_bytes: u64,
    /// Received frames dropped by validation or lack of a handler.
    pub rx_dropped: u64,
    /// Frames emitted for transmission.
    pub tx_frames: u64,
    /// Bytes emitted for transmission (every emitted frame's whole
    /// Ethernet length).
    pub tx_bytes: u64,
    /// ICMP/`ICMPv6` errors emitted.
    pub icmp_errors_sent: u64,
    /// ICMP/`ICMPv6` errors suppressed by the rate limiter.
    pub icmp_errors_suppressed: u64,
    /// Reassemblies expired incomplete.
    pub reassembly_expired: u64,
    /// Packets dropped from the pending-resolution queue.
    pub pending_dropped: u64,
    /// Frames the device's receive pre-filter shed before the stack was
    /// woken: no local consumer was possible.
    ///
    /// Distinct from [`Self::rx_dropped`], which counts frames the stack
    /// *did* receive and then discarded. A filtered frame never reached the
    /// stack at all, so conflating the two would misreport both — and this
    /// is the only way an operator can see what a filter is shedding.
    pub rx_filtered: u64,
}

/// Number of `u64` counters in a [`NetCounters`].
const COUNTERS_FIELDS: usize = 10;

impl NetCounters {
    /// Encoded payload size: one little-endian `u64` per counter.
    pub const WIRE_LEN: usize = COUNTERS_FIELDS * 8;

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        for (index, value) in [
            self.rx_frames,
            self.rx_bytes,
            self.rx_dropped,
            self.tx_frames,
            self.tx_bytes,
            self.icmp_errors_sent,
            self.icmp_errors_suppressed,
            self.reassembly_expired,
            self.pending_dropped,
            self.rx_filtered,
        ]
        .into_iter()
        .enumerate()
        {
            put_u64(&mut out, index * 8, value);
        }
        out
    }

    /// Decode from `bytes`.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] — `bytes` cannot hold the payload.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        Ok(Self {
            rx_frames: read_u64(bytes, 0),
            rx_bytes: read_u64(bytes, 8),
            rx_dropped: read_u64(bytes, 16),
            tx_frames: read_u64(bytes, 24),
            tx_bytes: read_u64(bytes, 32),
            icmp_errors_sent: read_u64(bytes, 40),
            icmp_errors_suppressed: read_u64(bytes, 48),
            reassembly_expired: read_u64(bytes, 56),
            pending_dropped: read_u64(bytes, 64),
            rx_filtered: read_u64(bytes, 72),
        })
    }
}

/// The network stack's **stack-wide** TCP connection-defence counters
/// (`stats:net/stack/…`, plan §5): the response record of
/// [`SysinfoQueryId::NET_STACK_DEFENCE`](crate::sysinfo::SysinfoQueryId::NET_STACK_DEFENCE).
///
/// These belong to the socket table as a whole, not to any interface, so
/// they are one record rather than a page. Each is monotonic over the life
/// of the boot: a listener that closes folds its totals into the stack's,
/// so a flood that ended with the listening socket closing stays visible
/// instead of vanishing from the count.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct NetStackDefenceCounters {
    /// SYNs that opened a full-state half-open (SYN-RECEIVED) connection.
    pub half_open_started: u64,
    /// SYNs answered with a stateless RFC 4987 cookie because the
    /// half-open backlog was full — the SYN-flood brake engaging.
    pub syn_cookies_sent: u64,
    /// Returning ACKs whose cookie validated, reconstructing a connection
    /// the stack held no state for.
    pub syn_cookies_accepted: u64,
    /// Returning ACKs whose cookie failed validation (a RST was sent):
    /// forged, tampered, or stale.
    pub syn_cookies_rejected: u64,
    /// Handshakes completed and queued for `accept`.
    pub accepted: u64,
    /// Completed handshakes refused because the accept queue was full.
    pub accept_overflow: u64,
    /// Half-open connections expired before the client's ACK arrived.
    pub half_open_expired: u64,
    /// RST segments emitted (illegal ACKs, refused connections).
    pub resets_sent: u64,
}

/// Number of `u64` counters in a [`NetStackDefenceCounters`].
const DEFENCE_FIELDS: usize = 8;

impl NetStackDefenceCounters {
    /// Encoded payload size: eight little-endian `u64` counters.
    pub const WIRE_LEN: usize = DEFENCE_FIELDS * 8;

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        for (index, value) in [
            self.half_open_started,
            self.syn_cookies_sent,
            self.syn_cookies_accepted,
            self.syn_cookies_rejected,
            self.accepted,
            self.accept_overflow,
            self.half_open_expired,
            self.resets_sent,
        ]
        .into_iter()
        .enumerate()
        {
            put_u64(&mut out, index * 8, value);
        }
        out
    }

    /// Decode from `bytes`.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] — `bytes` cannot hold the payload.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        Ok(Self {
            half_open_started: read_u64(bytes, 0),
            syn_cookies_sent: read_u64(bytes, 8),
            syn_cookies_accepted: read_u64(bytes, 16),
            syn_cookies_rejected: read_u64(bytes, 24),
            accepted: read_u64(bytes, 32),
            accept_overflow: read_u64(bytes, 40),
            half_open_expired: read_u64(bytes, 48),
            resets_sent: read_u64(bytes, 56),
        })
    }
}

/// One interface's stack counters keyed by its name
/// (`stats:net/<iface>/…`, plan §5): the response record of the
/// interface-counters page.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NetInterfaceCountersRecord {
    /// The interface's admin-chosen alias, NUL-padded.
    pub name: [u8; IF_NAME_LEN],
    /// The interface's monotonic stack counters.
    pub counters: NetCounters,
}

impl NetInterfaceCountersRecord {
    /// Encoded size: the name (16) followed by the counter payload.
    pub const WIRE_LEN: usize = IF_NAME_LEN + NetCounters::WIRE_LEN;

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[..IF_NAME_LEN].copy_from_slice(&self.name);
        out[IF_NAME_LEN..].copy_from_slice(&self.counters.to_le_bytes());
        out
    }

    /// Decode from `bytes`, failing closed on a malformed record.
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] — `bytes` cannot hold a record.
    /// * [`Errno::OutOfRange`] — an invalid interface name.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        let mut name = [0u8; IF_NAME_LEN];
        name.copy_from_slice(&bytes[..IF_NAME_LEN]);
        validate_if_name(&name)?;
        let counters = NetCounters::from_bytes(&bytes[IF_NAME_LEN..])?;
        Ok(Self { name, counters })
    }
}

/// One interface's live throughput rates keyed by its name
/// (`stats:net/<iface>/{rx,tx}.{pps,bps}`, plan §5): the response record of
/// the interface-rates page.
///
/// Each rate is an average over [`window`](Self::window) — the span that
/// *actually* elapsed, which may be shorter than the caller requested when
/// the interface's history is younger. A [`Duration64::ZERO`] window means
/// there was no usable baseline yet and every rate is `0`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NetInterfaceRatesRecord {
    /// The interface's admin-chosen alias, NUL-padded.
    pub name: [u8; IF_NAME_LEN],
    /// The span the rates were averaged over.
    pub window: Duration64,
    /// Received packets per second.
    pub rx_pps: u64,
    /// Received bits per second.
    pub rx_bps: u64,
    /// Transmitted packets per second.
    pub tx_pps: u64,
    /// Transmitted bits per second.
    pub tx_bps: u64,
}

impl NetInterfaceRatesRecord {
    /// Encoded size: the name (16), the window (12), then four
    /// little-endian `u64` rates.
    pub const WIRE_LEN: usize = IF_NAME_LEN + Duration64::WIRE_LEN + 4 * 8;

    /// The receive rate in bytes per second — the bit rate over eight — for
    /// a surface that spells every transfer rate in bytes.
    #[must_use]
    pub const fn rx_bytes_per_sec(&self) -> u64 {
        self.rx_bps / 8
    }

    /// The transmit rate in bytes per second, the bit rate over eight.
    #[must_use]
    pub const fn tx_bytes_per_sec(&self) -> u64 {
        self.tx_bps / 8
    }

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[..IF_NAME_LEN].copy_from_slice(&self.name);
        out[IF_NAME_LEN..IF_NAME_LEN + Duration64::WIRE_LEN]
            .copy_from_slice(&self.window.to_le_bytes());
        let base = IF_NAME_LEN + Duration64::WIRE_LEN;
        put_u64(&mut out, base, self.rx_pps);
        put_u64(&mut out, base + 8, self.rx_bps);
        put_u64(&mut out, base + 16, self.tx_pps);
        put_u64(&mut out, base + 24, self.tx_bps);
        out
    }

    /// Decode from `bytes`, failing closed on a malformed record.
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] — `bytes` cannot hold a record.
    /// * [`Errno::OutOfRange`] — an invalid interface name.
    /// * [`Errno::TimestampOutOfRange`] — a non-canonical window.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        let mut name = [0u8; IF_NAME_LEN];
        name.copy_from_slice(&bytes[..IF_NAME_LEN]);
        validate_if_name(&name)?;
        let window =
            Duration64::from_bytes(&bytes[IF_NAME_LEN..IF_NAME_LEN + Duration64::WIRE_LEN])?;
        let base = IF_NAME_LEN + Duration64::WIRE_LEN;
        Ok(Self {
            name,
            window,
            rx_pps: read_u64(bytes, base),
            rx_bps: read_u64(bytes, base + 8),
            tx_pps: read_u64(bytes, base + 16),
            tx_bps: read_u64(bytes, base + 24),
        })
    }
}

/// The transport protocol of a listed socket, as its IANA protocol
/// number so the wire value is a stable, well-known constant rather than
/// a private discriminant.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum NetSockProto {
    /// ICMP (an IPv4 [`crate::net::SocketType::IcmpEcho`] socket).
    Icmp = 1,
    /// TCP (a [`crate::net::SocketType::Stream`] socket).
    Tcp = 6,
    /// UDP (a [`crate::net::SocketType::Datagram`] socket).
    Udp = 17,
    /// `ICMPv6` (an IPv6 [`crate::net::SocketType::IcmpEcho`] socket).
    Icmpv6 = 58,
}

impl NetSockProto {
    /// The IANA protocol number.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Decode from its IANA protocol number, failing closed.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] — not a protocol the socket layer lists.
    pub const fn from_u8(value: u8) -> Result<Self, Errno> {
        match value {
            1 => Ok(Self::Icmp),
            6 => Ok(Self::Tcp),
            17 => Ok(Self::Udp),
            58 => Ok(Self::Icmpv6),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// The observable state of a listed socket.
///
/// A TCP socket reports its RFC 9293 connection state; a UDP socket
/// reports [`Unconnected`](Self::Unconnected) until a default peer is
/// set with `connect`, then [`Established`](Self::Established) — the
/// same `UNCONN`/`ESTAB` vocabulary `ss` uses, so one column serves both
/// transports.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum NetSockState {
    /// No connection (a closed TCP socket).
    Closed = 0,
    /// A passive TCP socket awaiting connections.
    Listen = 1,
    /// An active TCP open whose SYN is unacknowledged.
    SynSent = 2,
    /// A passive TCP open that has received a SYN.
    SynReceived = 3,
    /// An open TCP connection carrying data.
    Established = 4,
    /// Local close sent; awaiting the peer's ACK and FIN.
    FinWait1 = 5,
    /// Local close acknowledged; awaiting the peer's FIN.
    FinWait2 = 6,
    /// Peer close received; the local side may still send.
    CloseWait = 7,
    /// Simultaneous close in progress.
    Closing = 8,
    /// Local close after a peer close; awaiting the final ACK.
    LastAck = 9,
    /// Orderly close complete; holding down for stray segments.
    TimeWait = 10,
    /// A UDP socket with no default peer (`ss`'s `UNCONN`).
    Unconnected = 11,
}

impl NetSockState {
    /// The wire discriminant.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Decode from its wire discriminant, failing closed.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] — not a recognised socket state.
    pub const fn from_u8(value: u8) -> Result<Self, Errno> {
        match value {
            0 => Ok(Self::Closed),
            1 => Ok(Self::Listen),
            2 => Ok(Self::SynSent),
            3 => Ok(Self::SynReceived),
            4 => Ok(Self::Established),
            5 => Ok(Self::FinWait1),
            6 => Ok(Self::FinWait2),
            7 => Ok(Self::CloseWait),
            8 => Ok(Self::Closing),
            9 => Ok(Self::LastAck),
            10 => Ok(Self::TimeWait),
            11 => Ok(Self::Unconnected),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// The short upper-case label `ss` prints for this state.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Closed => "CLOSED",
            Self::Listen => "LISTEN",
            Self::SynSent => "SYN-SENT",
            Self::SynReceived => "SYN-RECV",
            Self::Established => "ESTAB",
            Self::FinWait1 => "FIN-WAIT-1",
            Self::FinWait2 => "FIN-WAIT-2",
            Self::CloseWait => "CLOSE-WAIT",
            Self::Closing => "CLOSING",
            Self::LastAck => "LAST-ACK",
            Self::TimeWait => "TIME-WAIT",
            Self::Unconnected => "UNCONN",
        }
    }
}

/// One open socket the stack owns (the response record of the
/// [`NetstackRequest::Sockets`] page; the `ss`/`netstat` socket table,
/// plan §5). A system-wide diagnostic exposed only under
/// [`CapabilityId::SYSINFO_GLOBAL`](crate::CapabilityId::SYSINFO_GLOBAL):
/// it names the owning process and the peer address of every connection,
/// so it is never open by default.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NetSocketRecord {
    /// The socket's transport protocol.
    pub proto: NetSockProto,
    /// The socket's observable state.
    pub state: NetSockState,
    /// Address family of the local (and, when connected, peer) address.
    pub family: NetAddrFamily,
    /// The local address; V4 uses the first four bytes, all-zero means
    /// the unspecified "any" address.
    pub local_addr: [u8; 16],
    /// The bound local port; `0` means unbound.
    pub local_port: u16,
    /// The peer address; all-zero for an unconnected socket.
    pub peer_addr: [u8; 16],
    /// The peer port; `0` for an unconnected socket.
    pub peer_port: u16,
    /// The unforgeable process instance that owns the socket.
    pub owner: u64,
    /// Bytes of in-order received data buffered for the owner to read
    /// (`ss`'s `Recv-Q`).
    pub recv_q: u64,
    /// Bytes queued for transmission not yet acknowledged (`ss`'s
    /// `Send-Q`).
    pub send_q: u64,
}

impl NetSocketRecord {
    /// Encoded size: a fixed 64-byte record.
    pub const WIRE_LEN: usize = 64;

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[0] = self.proto.as_u8();
        out[1] = self.state.as_u8();
        out[2] = self.family.as_u8();
        // out[3] reserved, left zero.
        out[4..20].copy_from_slice(&self.local_addr);
        put_u16(&mut out, 20, self.local_port);
        out[22..38].copy_from_slice(&self.peer_addr);
        put_u16(&mut out, 38, self.peer_port);
        put_u64(&mut out, 40, self.owner);
        put_u64(&mut out, 48, self.recv_q);
        put_u64(&mut out, 56, self.send_q);
        out
    }

    /// Decode from `bytes`, failing closed on a malformed record.
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] — `bytes` cannot hold a record.
    /// * [`Errno::OutOfRange`] — an unknown protocol, state, or family.
    /// * [`Errno::BadMagic`] — a dirty reserved byte or a V4 address
    ///   with a non-zero tail.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        if bytes[3] != 0 {
            return Err(Errno::BadMagic);
        }
        let proto = NetSockProto::from_u8(bytes[0])?;
        let state = NetSockState::from_u8(bytes[1])?;
        let family = NetAddrFamily::from_u8(bytes[2])?;
        let mut local_addr = [0u8; 16];
        local_addr.copy_from_slice(&bytes[4..20]);
        let mut peer_addr = [0u8; 16];
        peer_addr.copy_from_slice(&bytes[22..38]);
        if family == NetAddrFamily::V4
            && (local_addr[4..].iter().any(|&b| b != 0) || peer_addr[4..].iter().any(|&b| b != 0))
        {
            return Err(Errno::BadMagic);
        }
        Ok(Self {
            proto,
            state,
            family,
            local_addr,
            local_port: read_u16(bytes, 20),
            peer_addr,
            peer_port: read_u16(bytes, 38),
            owner: read_u64(bytes, 40),
            recv_q: read_u64(bytes, 48),
            send_q: read_u64(bytes, 56),
        })
    }
}

/// One bond member and its live health (the response record of the
/// [`NetstackRequest::BondMembers`] page; `plans/NETWORK.md` §5, §6.3).
///
/// One record is emitted per (bond, member) pair. It carries the owning
/// bond's alias, the member's own alias, whether the member is the bond's
/// currently-active transmitting member (active-backup; never set in
/// balance mode), and the member's link and eligibility health. The
/// interface aliases are surface topology, so — like the other `state:net`
/// reads — the query is gated `CAP_SYSINFO_GLOBAL` at the broker.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NetBondMemberRecord {
    /// The owning bond interface's admin-chosen alias, NUL-padded.
    pub bond: [u8; IF_NAME_LEN],
    /// The member interface's admin-chosen alias, NUL-padded.
    pub member: [u8; IF_NAME_LEN],
    /// Whether this member is the bond's currently-active transmitting
    /// member (active-backup only; always `false` in balance mode, where
    /// every eligible member carries flows).
    pub active: bool,
    /// Whether the member's link is currently up.
    pub link_up: bool,
    /// Whether the member is currently eligible to carry traffic (admitted
    /// past the anti-flap up-delay).
    pub eligible: bool,
}

impl NetBondMemberRecord {
    /// Encoded size: a fixed 40-byte record (two 16-byte aliases, three
    /// boolean flags, and a reserved tail that must be zero).
    pub const WIRE_LEN: usize = 40;

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[0..16].copy_from_slice(&self.bond);
        out[16..32].copy_from_slice(&self.member);
        out[32] = u8::from(self.active);
        out[33] = u8::from(self.link_up);
        out[34] = u8::from(self.eligible);
        // out[35..40] reserved, left zero.
        out
    }

    /// Decode from `bytes`, failing closed on a malformed record.
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] — `bytes` cannot hold a record.
    /// * [`Errno::OutOfRange`] — a flag byte is not exactly `0` or `1`.
    /// * [`Errno::BadMagic`] — a dirty reserved tail.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        if bytes[35..40].iter().any(|&b| b != 0) {
            return Err(Errno::BadMagic);
        }
        let mut bond = [0u8; IF_NAME_LEN];
        bond.copy_from_slice(&bytes[0..16]);
        let mut member = [0u8; IF_NAME_LEN];
        member.copy_from_slice(&bytes[16..32]);
        Ok(Self {
            bond,
            member,
            active: decode_bool(bytes[32])?,
            link_up: decode_bool(bytes[33])?,
            eligible: decode_bool(bytes[34])?,
        })
    }
}

/// Reachability of one neighbour-cache entry (RFC 4861 §7.3.2; ARP entries
/// move through the same states).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum NetNeighborState {
    /// Resolution in progress: no link-layer address yet.
    Incomplete = 0,
    /// Confirmed reachable within the reachable window.
    Reachable = 1,
    /// Address known, freshness lapsed.
    Stale = 2,
    /// Traffic sent to a stale entry; probing briefly deferred.
    Delay = 3,
    /// Unicast reachability probes in flight.
    Probe = 4,
}

impl NetNeighborState {
    /// The wire value for this state.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Recover a state from its wire value.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] if `value` names no state (fail closed).
    pub const fn from_u8(value: u8) -> Result<Self, Errno> {
        match value {
            0 => Ok(Self::Incomplete),
            1 => Ok(Self::Reachable),
            2 => Ok(Self::Stale),
            3 => Ok(Self::Delay),
            4 => Ok(Self::Probe),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// The state's display name (`incomplete`, `reachable`, …).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Incomplete => "incomplete",
            Self::Reachable => "reachable",
            Self::Stale => "stale",
            Self::Delay => "delay",
            Self::Probe => "probe",
        }
    }
}

/// One neighbour-cache entry (the response record of the
/// [`NetstackRequest::Neighbors`] page).
///
/// `mac` is present exactly when the entry is resolved: an
/// [`NetNeighborState::Incomplete`] entry has none, and every other state has
/// one, so a resolved-but-addressless entry cannot be encoded.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NetNeighborRecord {
    /// The interface whose cache holds the entry, NUL-padded.
    pub interface: [u8; IF_NAME_LEN],
    /// The neighbour's address family.
    pub family: NetAddrFamily,
    /// The entry's reachability.
    pub state: NetNeighborState,
    /// The neighbour's address; V4 uses the first four bytes.
    pub addr: [u8; 16],
    /// The neighbour's link-layer address, once resolved.
    pub mac: Option<[u8; MAC_ADDRESS_LEN]>,
}

impl NetNeighborRecord {
    /// Encoded size: interface (16), family (1), state (1), has-mac (1),
    /// reserved (1), address (16), mac (6), reserved (2).
    pub const WIRE_LEN: usize = 44;

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[..16].copy_from_slice(&self.interface);
        out[16] = self.family.as_u8();
        out[17] = self.state.as_u8();
        out[20..36].copy_from_slice(&self.addr);
        if let Some(mac) = self.mac {
            out[18] = 1;
            out[36..42].copy_from_slice(&mac);
        }
        out
    }

    /// Decode from `bytes`, failing closed on a malformed record.
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] — `bytes` cannot hold a record.
    /// * [`Errno::BadMagic`] — a dirty reserved byte, a V4 address with a
    ///   dirty tail, or a MAC field carrying bytes it does not claim.
    /// * [`Errno::OutOfRange`] — an invalid interface name, family, state or
    ///   has-mac flag, or a MAC present on an incomplete entry (or absent on
    ///   a resolved one).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        if bytes[19] != 0 || bytes[42] != 0 || bytes[43] != 0 {
            return Err(Errno::BadMagic);
        }
        let mut interface = [0u8; IF_NAME_LEN];
        interface.copy_from_slice(&bytes[..16]);
        validate_if_name(&interface)?;
        let family = NetAddrFamily::from_u8(bytes[16])?;
        let state = NetNeighborState::from_u8(bytes[17])?;
        let addr = address(bytes, 20, family)?;
        let has_mac = decode_bool(bytes[18])?;
        if has_mac == (state == NetNeighborState::Incomplete) {
            return Err(Errno::OutOfRange);
        }
        let mac = if has_mac {
            let mut mac = [0u8; MAC_ADDRESS_LEN];
            mac.copy_from_slice(&bytes[36..42]);
            Some(mac)
        } else {
            if bytes[36..42].iter().any(|&b| b != 0) {
                return Err(Errno::BadMagic);
            }
            None
        };
        Ok(Self {
            interface,
            family,
            state,
            addr,
            mac,
        })
    }
}

/// Where one route came from.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum NetRouteOrigin {
    /// Derived from an address assignment: the on-link subnet.
    Connected = 0,
    /// Configured statically or learned from a DHCP lease.
    Static = 1,
    /// An on-link prefix from a Router Advertisement.
    RouterAdvertisement = 2,
    /// A host route installed by an `ICMPv6` Redirect.
    Redirect = 3,
    /// An IPv6 default router from a Router Advertisement: the default
    /// route through that router.
    DefaultRouter = 4,
}

impl NetRouteOrigin {
    /// The wire value for this origin.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Recover an origin from its wire value.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] if `value` names no origin (fail closed).
    pub const fn from_u8(value: u8) -> Result<Self, Errno> {
        match value {
            0 => Ok(Self::Connected),
            1 => Ok(Self::Static),
            2 => Ok(Self::RouterAdvertisement),
            3 => Ok(Self::Redirect),
            4 => Ok(Self::DefaultRouter),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// The origin's display name (`connected`, `static`, `ra`, `redirect`,
    /// `default-router`).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Static => "static",
            Self::RouterAdvertisement => "ra",
            Self::Redirect => "redirect",
            Self::DefaultRouter => "default-router",
        }
    }
}

/// One route (the response record of the [`NetstackRequest::Routes`] page).
///
/// A route with no `next_hop` is on-link. A
/// [`NetRouteOrigin::DefaultRouter`] route is always the default prefix
/// through a next hop, so a default router without a router cannot be
/// encoded.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NetRouteRecord {
    /// The interface the route egresses, NUL-padded.
    pub interface: [u8; IF_NAME_LEN],
    /// The route's address family (destination and next hop alike).
    pub family: NetAddrFamily,
    /// The destination prefix length.
    pub prefix: u8,
    /// Where the route came from.
    pub origin: NetRouteOrigin,
    /// The destination network; V4 uses the first four bytes.
    pub dest: [u8; 16],
    /// The next-hop router, or `None` for an on-link destination.
    pub next_hop: Option<[u8; 16]>,
}

impl NetRouteRecord {
    /// Encoded size: interface (16), family (1), prefix (1), origin (1),
    /// has-next-hop (1), destination (16), next hop (16).
    pub const WIRE_LEN: usize = 52;

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[..16].copy_from_slice(&self.interface);
        out[16] = self.family.as_u8();
        out[17] = self.prefix;
        out[18] = self.origin.as_u8();
        out[20..36].copy_from_slice(&self.dest);
        if let Some(hop) = self.next_hop {
            out[19] = 1;
            out[36..52].copy_from_slice(&hop);
        }
        out
    }

    /// Decode from `bytes`, failing closed on a malformed record.
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] — `bytes` cannot hold a record.
    /// * [`Errno::BadMagic`] — a V4 address with a dirty tail, or a next-hop
    ///   field carrying bytes it does not claim.
    /// * [`Errno::OutOfRange`] — an invalid interface name, family, origin
    ///   or flag; a prefix beyond the family's width; or a default-router
    ///   route that is not the default prefix through a next hop.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        let mut interface = [0u8; IF_NAME_LEN];
        interface.copy_from_slice(&bytes[..16]);
        validate_if_name(&interface)?;
        let family = NetAddrFamily::from_u8(bytes[16])?;
        let prefix = bytes[17];
        if prefix > family.max_prefix() {
            return Err(Errno::OutOfRange);
        }
        let origin = NetRouteOrigin::from_u8(bytes[18])?;
        let dest = address(bytes, 20, family)?;
        let next_hop = if decode_bool(bytes[19])? {
            Some(address(bytes, 36, family)?)
        } else {
            if bytes[36..52].iter().any(|&b| b != 0) {
                return Err(Errno::BadMagic);
            }
            None
        };
        if origin == NetRouteOrigin::DefaultRouter && (prefix != 0 || next_hop.is_none()) {
            return Err(Errno::OutOfRange);
        }
        Ok(Self {
            interface,
            family,
            prefix,
            origin,
            dest,
            next_hop,
        })
    }
}

/// The address of one network service the host holds a set of: an address
/// family and an address.
///
/// The record of both server-set broker reads — the recursive resolvers
/// ([`NetstackRequest::ResolverServers`], `plans/DNS.md` DNS2) and the
/// network time servers ([`NetstackRequest::TimeServers`],
/// `plans/TIMESYNC.md` §3) — because an address is an address: one codec
/// and one unicast check serve both rather than a second copy per set.
/// Each is carried in the shared paged reply
/// ([`crate::reply::encode_page_reply`]) exactly like every other broker
/// record, so there is no bespoke reply codec either. Both sets are public
/// host configuration (the `resolv.conf` analogue), never a secret.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NetServerAddr {
    /// The address family of [`addr`](Self::addr).
    pub family: NetAddrFamily,
    /// The server address; a [`NetAddrFamily::V4`] server uses the first
    /// four bytes and leaves the rest zero.
    pub addr: [u8; 16],
}

impl NetServerAddr {
    /// Encoded size: the family byte followed by the sixteen address
    /// bytes.
    pub const WIRE_LEN: usize = 17;

    /// The canonical filler for an unused slot of a [`NetDnsServers`] list:
    /// a [`NetAddrFamily::V4`] record with a zero address. It never appears
    /// in a list's significant prefix (a `0.0.0.0` resolver is refused as
    /// non-unicast), so it is unambiguously "no server here".
    pub const UNSPECIFIED: Self = Self {
        family: NetAddrFamily::V4,
        addr: [0u8; 16],
    };

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[0] = self.family.as_u8();
        out[1..17].copy_from_slice(&self.addr);
        out
    }

    /// Decode from `bytes`, failing closed on a malformed record.
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] — `bytes` cannot hold a record.
    /// * [`Errno::OutOfRange`] — the family byte names no family.
    /// * [`Errno::BadMagic`] — a [`NetAddrFamily::V4`] server carries a
    ///   dirty (non-zero) tail past its four significant bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        let family = NetAddrFamily::from_u8(bytes[0])?;
        let addr = address(bytes, 1, family)?;
        Ok(Self { family, addr })
    }
}

/// A bounded, front-packed list of statically configured recursive DNS
/// servers carried by a [`NetInterfaceConfigMsg`] (`plans/DNS.md` DNS2).
///
/// The list is the `<iface>.dns.servers` `network.conf` key, delivered to
/// `netstack` where it joins the interface's DHCP-learned servers in the
/// host's active resolver set. It holds at most [`MAX_RESOLVER_SERVERS`]
/// entries — the same bound the aggregated set uses, so a per-interface
/// static list can never overflow it.
///
/// The significant entries occupy the first [`Self::len`] slots in order;
/// the remainder are [`NetServerAddr::UNSPECIFIED`] filler and are
/// never read. This is a `Copy` inline value (no allocation) so it lives
/// directly in the fixed-width [`NetInterfaceConfigMsg`] frame.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NetDnsServers {
    /// Number of significant entries in [`servers`](Self::servers), at most
    /// [`MAX_RESOLVER_SERVERS`].
    count: u8,
    /// The servers, front-packed: `servers[..count]` are significant, the
    /// rest are [`NetServerAddr::UNSPECIFIED`].
    servers: [NetServerAddr; MAX_RESOLVER_SERVERS],
}

impl Default for NetDnsServers {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl NetDnsServers {
    /// Encoded size: the count byte followed by [`MAX_RESOLVER_SERVERS`]
    /// fixed-width [`NetServerAddr`] records (unused ones zeroed).
    pub const WIRE_LEN: usize = 1 + MAX_RESOLVER_SERVERS * NetServerAddr::WIRE_LEN;

    /// The empty list (no statically configured servers).
    pub const EMPTY: Self = Self {
        count: 0,
        servers: [NetServerAddr::UNSPECIFIED; MAX_RESOLVER_SERVERS],
    };

    /// Build a list from `servers`, preserving order.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] if `servers` holds more than
    /// [`MAX_RESOLVER_SERVERS`] entries (fail closed).
    pub fn from_servers(servers: &[NetServerAddr]) -> Result<Self, Errno> {
        if servers.len() > MAX_RESOLVER_SERVERS {
            return Err(Errno::LengthOutOfRange);
        }
        let mut out = Self::EMPTY;
        for (slot, server) in out.servers.iter_mut().zip(servers) {
            *slot = *server;
        }
        // `servers.len() <= MAX_RESOLVER_SERVERS` (4), checked above, so it
        // fits a u8.
        out.count = u8::try_from(servers.len()).map_err(|_| Errno::LengthOutOfRange)?;
        Ok(out)
    }

    /// The number of significant servers.
    #[must_use]
    pub fn len(&self) -> usize {
        usize::from(self.count)
    }

    /// Whether the list is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The significant servers, in order.
    #[must_use]
    pub fn as_slice(&self) -> &[NetServerAddr] {
        &self.servers[..self.len()]
    }

    /// Encode `self` little-endian: the count byte, then the significant
    /// servers' records. Slots past the count are left all-zero (decode
    /// requires exactly that, so no data can be smuggled in them).
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[0] = self.count;
        let mut cursor = 1;
        for server in self.as_slice() {
            out[cursor..cursor + NetServerAddr::WIRE_LEN].copy_from_slice(&server.to_le_bytes());
            cursor += NetServerAddr::WIRE_LEN;
        }
        out
    }

    /// Decode from `bytes`, failing closed on any malformed input.
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] — `bytes` cannot hold the list.
    /// * [`Errno::OutOfRange`] — a count above [`MAX_RESOLVER_SERVERS`].
    /// * [`Errno::BadMagic`] — a slot past the count is not the zeroed
    ///   [`NetServerAddr::UNSPECIFIED`] filler (smuggled data).
    /// * A [`NetServerAddr`] decode error for a significant slot.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        let count = bytes[0];
        if usize::from(count) > MAX_RESOLVER_SERVERS {
            return Err(Errno::OutOfRange);
        }
        let mut out = Self::EMPTY;
        out.count = count;
        let mut cursor = 1;
        for index in 0..MAX_RESOLVER_SERVERS {
            let record = &bytes[cursor..cursor + NetServerAddr::WIRE_LEN];
            if index < usize::from(count) {
                out.servers[index] = NetServerAddr::from_bytes(record)?;
            } else if record.iter().any(|&b| b != 0) {
                // An unused slot must be the zeroed filler; anything else is
                // smuggled data.
                return Err(Errno::BadMagic);
            }
            cursor += NetServerAddr::WIRE_LEN;
        }
        Ok(out)
    }
}

/// Largest reply the [`NETSTACK_ENDPOINT`] emits: the status word, the
/// page header, and a full page of state records (the widest reply).
pub const NETSTACK_MAX_REPLY: usize = STATUS_REPLY_LEN
    + PAGE_HEADER_LEN
    + NETSTACK_LIST_LIMIT_MAX as usize * NetInterfaceStateRecord::WIRE_LEN;

const _: () = assert!(BIND_DRIVER_REPLY_LEN <= NETSTACK_MAX_REPLY);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reply::{decode_page_reply, encode_page_reply};

    fn name(text: &str) -> [u8; IF_NAME_LEN] {
        let mut out = [0u8; IF_NAME_LEN];
        out[..text.len()].copy_from_slice(text.as_bytes());
        out
    }

    fn v4(a: u8, b: u8, c: u8, d: u8) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[..4].copy_from_slice(&[a, b, c, d]);
        out
    }

    #[test]
    fn magic_is_the_ascii_tag() {
        assert_eq!(NETSTACK_REQUEST_MAGIC, u32::from_le_bytes(*b"NST1"));
    }

    #[test]
    fn unicast_is_one_node_loopback_included() {
        use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
        for one in [
            IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7)),
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V4(Ipv4Addr::new(192, 0, 2, 255)),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1)),
        ] {
            assert!(is_unicast(one), "{one}");
        }
        for many in [
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            IpAddr::V4(Ipv4Addr::BROADCAST),
            IpAddr::V4(Ipv4Addr::new(224, 0, 0, 251)),
            IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            IpAddr::V6(Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0xfb)),
        ] {
            assert!(!is_unicast(many), "{many}");
        }
    }

    #[test]
    fn address_and_route_requests_round_trip() {
        for request in [
            NetstackRequest::InterfaceList,
            NetstackRequest::AddrAdd {
                iface: name("wan"),
                family: NetAddrFamily::V4,
                prefix: 24,
                addr: v4(10, 0, 2, 15),
            },
            NetstackRequest::AddrAdd {
                iface: name("lan0"),
                family: NetAddrFamily::V6,
                prefix: 64,
                addr: [0x20; 16],
            },
            NetstackRequest::RouteAdd {
                iface: name("wan"),
                family: NetAddrFamily::V4,
                prefix: 0,
                dest: [0; 16],
                next_hop: Some(v4(10, 0, 2, 2)),
            },
            NetstackRequest::RouteAdd {
                iface: name("wan"),
                family: NetAddrFamily::V6,
                prefix: 64,
                dest: [0x21; 16],
                next_hop: None,
            },
        ] {
            assert_round_trip(request);
        }
    }

    /// Encode `request`, decode the bytes, and require the same value back.
    fn assert_round_trip(request: NetstackRequest) {
        let bytes = request.to_le_bytes();
        assert_eq!(NetstackRequest::from_bytes(&bytes), Ok(request));
    }

    #[test]
    fn query_and_configuration_requests_round_trip() {
        for request in [
            NetstackRequest::InterfaceCounters {
                offset: 5,
                limit: 12,
            },
            NetstackRequest::InterfaceFacts {
                offset: 3,
                limit: 8,
            },
            NetstackRequest::InterfaceState {
                offset: 0,
                limit: NETSTACK_LIST_LIMIT_MAX,
            },
            NetstackRequest::DiscoveryInterfaces {
                offset: 1,
                limit: 4,
            },
            NetstackRequest::InterfaceRates {
                offset: 2,
                limit: 4,
                window: Duration64::from_secs(1),
            },
            NetstackRequest::InterfaceRates {
                offset: 0,
                limit: NETSTACK_LIST_LIMIT_MAX,
                window: Duration64::from_nanos(500_000_000),
            },
            NetstackRequest::Sockets {
                offset: 7,
                limit: 16,
            },
            NetstackRequest::Sockets {
                offset: 0,
                limit: NETSTACK_LIST_LIMIT_MAX,
            },
            NetstackRequest::BondMembers {
                offset: 4,
                limit: 9,
            },
            NetstackRequest::BondMembers {
                offset: 0,
                limit: NETSTACK_LIST_LIMIT_MAX,
            },
            NetstackRequest::ApplyNetworkSettings(NetworkSettings {
                ipv4_enabled: true,
                ipv6_enabled: false,
                syncookies_always: true,
                ipv6_privacy: false,
                tcp_keepalive: true,
                tcp_ecn: false,
                socket_budget_bytes: 128 * 1024 * 1024,
            }),
            NetstackRequest::ApplyNetworkSettings(NetworkSettings {
                ipv4_enabled: false,
                ipv6_enabled: true,
                syncookies_always: false,
                ipv6_privacy: true,
                tcp_keepalive: false,
                tcp_ecn: true,
                socket_budget_bytes: 64 * 1024 * 1024 * 1024,
            }),
            // Bind with no resolved hardware location.
            NetstackRequest::BindDriver {
                endpoint_id: 0x4E43_4841_4E00,
                iface: name("net0"),
                node_location: 0,
                channel: 9,
            },
            // Bind carrying a full-width hardware location (a >32-bit
            // register base exercises the u64 field).
            NetstackRequest::BindDriver {
                endpoint_id: 0x4E43_4841_4E01,
                iface: name("wan"),
                node_location: 0x1_0a00_0000,
                channel: u32::MAX,
            },
            NetstackRequest::UnbindDriver { channel: 41 },
            NetstackRequest::ResolverServers,
            NetstackRequest::TimeServers,
            NetstackRequest::StackDefence,
        ] {
            assert_round_trip(request);
        }
    }

    #[test]
    fn stack_defence_fails_closed_on_a_dirty_reserved_tail() {
        let mut bytes = NetstackRequest::StackDefence.to_le_bytes();
        // The request carries no operation block: a non-zero byte past the
        // op word is a smuggled payload and must be refused.
        bytes[8] = 1;
        assert_eq!(NetstackRequest::from_bytes(&bytes), Err(Errno::BadMagic));
    }

    #[test]
    fn stack_defence_counters_round_trip_and_fail_closed() {
        let counters = NetStackDefenceCounters {
            half_open_started: 1_024,
            syn_cookies_sent: 4_096,
            syn_cookies_accepted: 3_000,
            syn_cookies_rejected: 96,
            accepted: 2_048,
            accept_overflow: 12,
            half_open_expired: 512,
            resets_sent: 108,
        };
        let bytes = counters.to_le_bytes();
        assert_eq!(bytes.len(), NetStackDefenceCounters::WIRE_LEN);
        assert_eq!(
            NetStackDefenceCounters::from_bytes(&bytes),
            Ok(counters),
            "every counter survives the wire in its own slot"
        );
        // A short payload is refused rather than zero-filled.
        assert_eq!(
            NetStackDefenceCounters::from_bytes(&bytes[..NetStackDefenceCounters::WIRE_LEN - 1]),
            Err(Errno::BufferTooSmall)
        );
    }

    #[test]
    fn argument_free_reads_fail_closed_on_a_dirty_reserved_tail() {
        // These requests carry no operation block, so any non-zero byte
        // past the op word is a smuggled payload and must be refused.
        for request in [
            NetstackRequest::ResolverServers,
            NetstackRequest::TimeServers,
        ] {
            let mut bytes = request.to_le_bytes();
            bytes[8] = 1;
            assert_eq!(
                NetstackRequest::from_bytes(&bytes),
                Err(Errno::BadMagic),
                "a dirty reserved tail must fail closed: {request:?}"
            );
        }
    }

    #[test]
    fn the_two_server_set_reads_are_distinct_on_the_wire() {
        assert_ne!(
            NetstackRequest::ResolverServers.to_le_bytes(),
            NetstackRequest::TimeServers.to_le_bytes(),
            "a stack must never answer one server set for the other"
        );
    }

    #[test]
    fn resolver_server_record_round_trips_and_fails_closed() {
        for record in [
            NetServerAddr {
                family: NetAddrFamily::V4,
                addr: v4(10, 0, 2, 3),
            },
            NetServerAddr {
                family: NetAddrFamily::V6,
                addr: [0x20; 16],
            },
        ] {
            let bytes = record.to_le_bytes();
            assert_eq!(NetServerAddr::from_bytes(&bytes), Ok(record));
        }
        // Too short.
        assert_eq!(
            NetServerAddr::from_bytes(&[4u8; NetServerAddr::WIRE_LEN - 1]),
            Err(Errno::BufferTooSmall)
        );
        // Unknown family byte.
        let mut bad = [0u8; NetServerAddr::WIRE_LEN];
        bad[0] = 7;
        assert_eq!(NetServerAddr::from_bytes(&bad), Err(Errno::OutOfRange));
        // A V4 server with a dirty address tail.
        let mut dirty = NetServerAddr {
            family: NetAddrFamily::V4,
            addr: v4(1, 1, 1, 1),
        }
        .to_le_bytes();
        dirty[16] = 0xFF;
        assert_eq!(NetServerAddr::from_bytes(&dirty), Err(Errno::BadMagic));
    }

    #[test]
    fn resolver_servers_reply_reuses_the_page_codec() {
        // The resolver-servers reply is the shared paged frame of
        // `NetServerAddr` records — no bespoke codec.
        let servers = [
            NetServerAddr {
                family: NetAddrFamily::V4,
                addr: v4(9, 9, 9, 9),
            }
            .to_le_bytes(),
            NetServerAddr {
                family: NetAddrFamily::V6,
                addr: [0x26; 16],
            }
            .to_le_bytes(),
        ];
        let mut out = [0u8; NETSTACK_MAX_REPLY];
        let written =
            encode_page_reply(&servers, NETSTACK_LIST_LIMIT_MAX, &mut out).expect("encode");
        let (count, body) = decode_page_reply(
            &out[..written],
            NetServerAddr::WIRE_LEN,
            NETSTACK_LIST_LIMIT_MAX,
        )
        .expect("decode");
        assert_eq!(count, 2);
        let mut chunks = body.as_chunks::<{ NetServerAddr::WIRE_LEN }>().0.iter();
        assert_eq!(
            NetServerAddr::from_bytes(chunks.next().expect("first")),
            Ok(NetServerAddr {
                family: NetAddrFamily::V4,
                addr: v4(9, 9, 9, 9)
            })
        );
        assert_eq!(
            NetServerAddr::from_bytes(chunks.next().expect("second")),
            Ok(NetServerAddr {
                family: NetAddrFamily::V6,
                addr: [0x26; 16]
            })
        );
        assert!(chunks.next().is_none());
    }

    #[test]
    fn bind_driver_fails_closed_on_a_dirty_reserved_tail() {
        let good = NetstackRequest::BindDriver {
            endpoint_id: 7,
            iface: name("net0"),
            node_location: 0x0a00_0000,
            channel: 3,
        }
        .to_le_bytes();
        assert_eq!(NetstackRequest::from_bytes(&good).map(|_| ()), Ok(()));
        // A dirty byte in the reserved tail past the channel's node.
        let mut bad = good;
        bad[44] = 1;
        assert_eq!(NetstackRequest::from_bytes(&bad), Err(Errno::BadMagic));
        let mut bad = NetstackRequest::UnbindDriver { channel: 3 }.to_le_bytes();
        bad[12] = 1;
        assert_eq!(NetstackRequest::from_bytes(&bad), Err(Errno::BadMagic));
    }

    #[test]
    fn a_bind_reply_carries_what_it_bound_or_the_refusal() {
        let bound = BoundDriver {
            mac: [0xd8, 0x3a, 0xdd, 0x01, 0x02, 0x03],
            iface: name("wlan0"),
        };
        assert_eq!(
            decode_bind_driver_reply(&encode_bind_driver_reply(Ok(bound))),
            Ok(bound)
        );
        assert_eq!(
            decode_bind_driver_reply(&encode_bind_driver_reply(Err(Errno::LimitExceeded))),
            Err(Errno::LimitExceeded)
        );
        let success = encode_bind_driver_reply(Ok(bound));
        assert_eq!(
            decode_bind_driver_reply(&success[..BIND_DRIVER_REPLY_LEN - 1]),
            Err(Errno::BufferTooSmall),
            "a success that does not say what it bound is no answer"
        );
        let mut unnamed = success;
        unnamed[STATUS_REPLY_LEN + MAC_ADDRESS_LEN..].fill(0);
        assert!(
            decode_bind_driver_reply(&unnamed).is_err(),
            "nor one naming no interface"
        );
    }

    #[test]
    fn a_configuration_selects_by_mac_else_by_node_else_by_alias_alone() {
        let mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        let mut msg = NetInterfaceConfigMsg {
            alias: name("wan"),
            match_mac: Some(mac),
            match_node: Some(0xfd58_0000),
            ipv4: NetIpv4Config::Dhcp,
            ipv6: NetIpv6Config::Disabled,
            mtu: 0,
            dns: NetDnsServers::default(),
            discovery: DiscoveryPosture::Browse,
        };
        assert!(msg.selects(&mac, 0), "the MAC wins over the node");
        assert!(!msg.selects(&[0; 6], 0xfd58_0000));
        msg.match_mac = None;
        assert!(msg.selects(&[0; 6], 0xfd58_0000));
        assert!(
            !msg.selects(&mac, 0),
            "an unresolved location names nothing"
        );
        assert!(!msg.names_by_alias());
        msg.match_node = None;
        assert!(msg.names_by_alias());
        assert!(!msg.selects(&mac, 0xfd58_0000));
    }

    #[test]
    fn interface_config_messages_round_trip() {
        for msg in [
            // Full dual-stack static config, matched by MAC, with a mixed
            // static DNS-server list.
            NetInterfaceConfigMsg {
                alias: name("wan"),
                match_mac: Some([0x52, 0x54, 0x00, 0x12, 0x34, 0x56]),
                match_node: None,
                ipv4: NetIpv4Config::Static {
                    addr: [10, 0, 2, 15],
                    prefix: 24,
                    gateway: Some([10, 0, 2, 2]),
                },
                ipv6: NetIpv6Config::Static {
                    addr: [0x20; 16],
                    prefix: 64,
                    gateway: Some([0xfe; 16]),
                },
                mtu: 1500,
                dns: NetDnsServers::from_servers(&[
                    NetServerAddr {
                        family: NetAddrFamily::V4,
                        addr: v4(9, 9, 9, 9),
                    },
                    NetServerAddr {
                        family: NetAddrFamily::V6,
                        addr: [0x26; 16],
                    },
                ])
                .expect("two servers fit"),
                discovery: DiscoveryPosture::Browse,
            },
            // Disabled v4, SLAAC v6, no MAC selector, no MTU override.
            NetInterfaceConfigMsg {
                alias: name("lan0"),
                match_mac: None,
                // Bound by hardware node, not MAC — a >32-bit register base
                // exercises the full u64 width.
                match_node: Some(0x1_0000_0000),
                ipv4: NetIpv4Config::Disabled,
                ipv6: NetIpv6Config::Slaac,
                mtu: 0,
                dns: NetDnsServers::EMPTY,
                discovery: DiscoveryPosture::Browse,
            },
            // Static v4 with no gateway, disabled v6.
            NetInterfaceConfigMsg {
                alias: name("eth9"),
                match_mac: Some([0; 6]),
                match_node: None,
                ipv4: NetIpv4Config::Static {
                    addr: [192, 168, 1, 5],
                    prefix: 32,
                    gateway: None,
                },
                ipv6: NetIpv6Config::Disabled,
                mtu: 9000,
                dns: NetDnsServers::EMPTY,
                discovery: DiscoveryPosture::Browse,
            },
            // DHCPv4 (no static address fields), SLAAC v6.
            NetInterfaceConfigMsg {
                alias: name("wan"),
                match_mac: Some([0x52, 0x54, 0x00, 0x00, 0x00, 0x01]),
                match_node: None,
                ipv4: NetIpv4Config::Dhcp,
                ipv6: NetIpv6Config::Slaac,
                mtu: 0,
                dns: NetDnsServers::EMPTY,
                discovery: DiscoveryPosture::Browse,
            },
            // Disabled v4, DHCPv6 (no static address fields).
            NetInterfaceConfigMsg {
                alias: name("wan6"),
                match_mac: Some([0x52, 0x54, 0x00, 0x00, 0x00, 0x02]),
                match_node: None,
                ipv4: NetIpv4Config::Disabled,
                ipv6: NetIpv6Config::Dhcp,
                mtu: 1500,
                dns: NetDnsServers::EMPTY,
                discovery: DiscoveryPosture::Browse,
            },
        ] {
            let bytes = msg.to_le_bytes();
            assert_eq!(NetInterfaceConfigMsg::from_bytes(&bytes), Ok(msg));
            msg.validate().expect("the sample configs are valid");
        }
    }

    #[test]
    fn interface_config_dns_servers_round_trip_and_fail_closed() {
        // A DNS list round-trips, validates, and surfaces its servers.
        let dns = NetDnsServers::from_servers(&[
            NetServerAddr {
                family: NetAddrFamily::V4,
                addr: v4(1, 1, 1, 1),
            },
            NetServerAddr {
                family: NetAddrFamily::V6,
                addr: [0x20; 16],
            },
        ])
        .expect("two fit");
        let msg = NetInterfaceConfigMsg {
            alias: name("wan"),
            match_mac: Some([0x52, 0x54, 0x00, 0x00, 0x00, 0x01]),
            match_node: None,
            ipv4: NetIpv4Config::Dhcp,
            ipv6: NetIpv6Config::Slaac,
            mtu: 0,
            dns,
            discovery: DiscoveryPosture::Browse,
        };
        let bytes = msg.to_le_bytes();
        let decoded = NetInterfaceConfigMsg::from_bytes(&bytes).expect("round-trips");
        assert_eq!(decoded, msg);
        assert_eq!(decoded.dns.len(), 2);
        assert_eq!(decoded.dns.as_slice()[0].addr, v4(1, 1, 1, 1));
        decoded.validate().expect("unicast servers are valid");

        // A list bounded at MAX_RESOLVER_SERVERS: one more is refused.
        let too_many = [NetServerAddr {
            family: NetAddrFamily::V4,
            addr: v4(1, 1, 1, 1),
        }; MAX_RESOLVER_SERVERS + 1];
        assert_eq!(
            NetDnsServers::from_servers(&too_many),
            Err(Errno::LengthOutOfRange)
        );

        // A non-unicast server (multicast) fails validation, not decode.
        let mc = NetInterfaceConfigMsg {
            dns: NetDnsServers::from_servers(&[NetServerAddr {
                family: NetAddrFamily::V4,
                addr: v4(224, 0, 0, 1),
            }])
            .expect("one fits"),
            ..msg
        };
        assert_eq!(mc.validate(), Err(Errno::OutOfRange));

        // A smuggled record in a slot past the count fails closed.
        let mut bad = msg.to_le_bytes();
        // The count byte is at offset 88; slots follow. Dirty the third
        // slot (index 2, past the count of 2).
        let third = 88 + 1 + 2 * NetServerAddr::WIRE_LEN;
        bad[third] = NetAddrFamily::V4.as_u8();
        bad[third + 1] = 8;
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&bad),
            Err(Errno::BadMagic)
        );

        // A count above the maximum fails closed.
        let mut over = msg.to_le_bytes();
        over[88] = u8::try_from(MAX_RESOLVER_SERVERS + 1).expect("fits u8");
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&over),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn dhcp_ipv4_config_rejects_smuggled_address_fields() {
        // DHCP carries no static address; a set prefix/address/gateway
        // behind the DHCP method is a malformed message, not ignored.
        let good = NetInterfaceConfigMsg {
            alias: name("wan"),
            match_mac: None,
            match_node: None,
            ipv4: NetIpv4Config::Dhcp,
            ipv6: NetIpv6Config::Disabled,
            mtu: 0,
            dns: NetDnsServers::EMPTY,
            discovery: DiscoveryPosture::Browse,
        }
        .to_le_bytes();
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&good).map(|m| m.ipv4),
            Ok(NetIpv4Config::Dhcp)
        );
        // A non-zero prefix (byte 31) behind the DHCP method (byte 30 == 2).
        let mut bad = good;
        bad[31] = 24;
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&bad),
            Err(Errno::BadMagic)
        );
        // A set address byte (byte 32).
        let mut bad = good;
        bad[32] = 10;
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&bad),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn dhcp_ipv6_config_rejects_smuggled_address_fields() {
        // DHCPv6 carries no static address; a set prefix/address/gateway
        // behind the DHCPv6 method is a malformed message, not ignored.
        let good = NetInterfaceConfigMsg {
            alias: name("wan6"),
            match_mac: None,
            match_node: None,
            ipv4: NetIpv4Config::Disabled,
            ipv6: NetIpv6Config::Dhcp,
            mtu: 0,
            dns: NetDnsServers::EMPTY,
            discovery: DiscoveryPosture::Browse,
        }
        .to_le_bytes();
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&good).map(|m| m.ipv6),
            Ok(NetIpv6Config::Dhcp)
        );
        // A non-zero prefix (byte 42) behind the DHCPv6 method (byte 41 == 3).
        let mut bad = good;
        bad[42] = 64;
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&bad),
            Err(Errno::BadMagic)
        );
        // A set address byte (byte 43).
        let mut bad = good;
        bad[43] = 0x20;
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&bad),
            Err(Errno::BadMagic)
        );
        // A set gateway present-flag (byte 59).
        let mut bad = good;
        bad[59] = 1;
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&bad),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn interface_config_magic_is_the_ascii_tag() {
        assert_eq!(NET_INTERFACE_CONFIG_MAGIC, u32::from_le_bytes(*b"NIC1"));
    }

    #[test]
    fn interface_config_fails_closed_on_malformed_framing() {
        let good = NetInterfaceConfigMsg {
            alias: name("wan"),
            match_mac: Some([1, 2, 3, 4, 5, 6]),
            match_node: None,
            ipv4: NetIpv4Config::Static {
                addr: [10, 0, 0, 1],
                prefix: 24,
                gateway: Some([10, 0, 0, 254]),
            },
            ipv6: NetIpv6Config::Slaac,
            mtu: 1500,
            dns: NetDnsServers::EMPTY,
            discovery: DiscoveryPosture::Browse,
        }
        .to_le_bytes();
        // A short buffer.
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&good[..good.len() - 1]),
            Err(Errno::BufferTooSmall)
        );
        // Wrong magic.
        let mut bad = good;
        bad[0] ^= 0xFF;
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&bad),
            Err(Errno::BadMagic)
        );
        // Wrong version.
        let mut bad = good;
        bad[4] = 2;
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&bad),
            Err(Errno::AbiVersionUnsupported)
        );
        // A dirty reserved byte (offset 7).
        let mut bad = good;
        bad[7] = 1;
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&bad),
            Err(Errno::BadMagic)
        );
        // A dirty reserved tail byte.
        let mut bad = good;
        bad[NetInterfaceConfigMsg::WIRE_LEN - 1] = 1;
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&bad),
            Err(Errno::BadMagic)
        );
        // A mac-present flag that is neither 0 nor 1.
        let mut bad = good;
        bad[6] = 2;
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&bad),
            Err(Errno::OutOfRange)
        );
        // A MAC set behind a clear present-flag.
        let mut bad = good;
        bad[6] = 0;
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&bad),
            Err(Errno::BadMagic)
        );
        // An unknown IPv4 method.
        let mut bad = good;
        bad[30] = 9;
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&bad),
            Err(Errno::OutOfRange)
        );
        // An out-of-range IPv4 static prefix.
        let mut bad = good;
        bad[31] = 33;
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&bad),
            Err(Errno::OutOfRange)
        );
        // An unknown IPv6 method.
        let mut bad = good;
        bad[41] = 9;
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&bad),
            Err(Errno::OutOfRange)
        );
        // A disabled IPv4 method carrying a non-zero prefix.
        let mut bad = good;
        bad[30] = 0;
        bad[31] = 24;
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&bad),
            Err(Errno::BadMagic)
        );
        // A node-present flag that is neither 0 nor 1.
        let mut bad = good;
        bad[78] = 2;
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&bad),
            Err(Errno::OutOfRange)
        );
        // A node location set behind a clear present-flag.
        let mut bad = good;
        bad[80] = 1;
        assert_eq!(
            NetInterfaceConfigMsg::from_bytes(&bad),
            Err(Errno::BadMagic)
        );
        // No posture, or one no posture is (offset 79).
        for posture in [0, 4] {
            let mut bad = good;
            bad[79] = posture;
            assert_eq!(
                NetInterfaceConfigMsg::from_bytes(&bad),
                Err(Errno::OutOfRange)
            );
        }
    }

    #[test]
    fn interface_config_validate_rejects_bad_semantics() {
        // A multicast static v4 address.
        assert_eq!(
            NetInterfaceConfigMsg {
                alias: name("wan"),
                match_mac: None,
                match_node: None,
                ipv4: NetIpv4Config::Static {
                    addr: [224, 0, 0, 1],
                    prefix: 24,
                    gateway: None,
                },
                ipv6: NetIpv6Config::Disabled,
                mtu: 0,
                dns: NetDnsServers::EMPTY,
                discovery: DiscoveryPosture::Browse,
            }
            .validate(),
            Err(Errno::OutOfRange)
        );
        // An off-subnet v4 gateway.
        assert_eq!(
            NetInterfaceConfigMsg {
                alias: name("wan"),
                match_mac: None,
                match_node: None,
                ipv4: NetIpv4Config::Static {
                    addr: [10, 0, 0, 1],
                    prefix: 24,
                    gateway: Some([10, 0, 1, 1]),
                },
                ipv6: NetIpv6Config::Disabled,
                mtu: 0,
                dns: NetDnsServers::EMPTY,
                discovery: DiscoveryPosture::Browse,
            }
            .validate(),
            Err(Errno::OutOfRange)
        );
        // A too-small MTU override.
        assert_eq!(
            NetInterfaceConfigMsg {
                alias: name("wan"),
                match_mac: None,
                match_node: None,
                ipv4: NetIpv4Config::Disabled,
                ipv6: NetIpv6Config::Slaac,
                mtu: 500,
                dns: NetDnsServers::EMPTY,
                discovery: DiscoveryPosture::Browse,
            }
            .validate(),
            Err(Errno::OutOfRange)
        );
        // A multicast static v6 address.
        assert_eq!(
            NetInterfaceConfigMsg {
                alias: name("wan"),
                match_mac: None,
                match_node: None,
                ipv4: NetIpv4Config::Disabled,
                ipv6: NetIpv6Config::Static {
                    addr: {
                        let mut a = [0u8; 16];
                        a[0] = 0xff;
                        a[15] = 1;
                        a
                    },
                    prefix: 64,
                    gateway: None,
                },
                mtu: 0,
                dns: NetDnsServers::EMPTY,
                discovery: DiscoveryPosture::Browse,
            }
            .validate(),
            Err(Errno::OutOfRange)
        );
    }

    /// A well-formed two-member active-backup bond with a primary.
    fn sample_bond() -> NetBondConfigMsg {
        let mut members = [[0u8; IF_NAME_LEN]; NET_BOND_MAX_MEMBERS];
        members[0] = name("eth0");
        members[1] = name("eth1");
        NetBondConfigMsg {
            alias: name("bond0"),
            mode: NetBondMode::ActiveBackup,
            monitor_interval: Duration64::new(1, 0).unwrap(),
            primary: Some(name("eth0")),
            members,
            member_count: 2,
        }
    }

    #[test]
    fn bond_config_messages_round_trip() {
        // The sample, plus a three-member balance bond with no primary.
        let mut balance = sample_bond();
        balance.mode = NetBondMode::Balance;
        balance.primary = None;
        balance.members[2] = name("eth2");
        balance.member_count = 3;
        for msg in [sample_bond(), balance] {
            let bytes = msg.to_le_bytes();
            assert_eq!(NetBondConfigMsg::from_bytes(&bytes), Ok(msg));
            msg.validate().expect("the sample bonds are valid");
        }
    }

    #[test]
    fn bond_config_magic_is_the_ascii_tag() {
        assert_eq!(NET_BOND_CONFIG_MAGIC, u32::from_le_bytes(*b"NBC1"));
    }

    #[test]
    fn bond_config_fails_closed_on_malformed_framing() {
        let good = sample_bond().to_le_bytes();
        assert_eq!(
            NetBondConfigMsg::from_bytes(&good[..good.len() - 1]),
            Err(Errno::BufferTooSmall)
        );
        // Wrong magic / version.
        let mut bad = good;
        bad[0] ^= 0xFF;
        assert_eq!(NetBondConfigMsg::from_bytes(&bad), Err(Errno::BadMagic));
        let mut bad = good;
        bad[4] = 2;
        assert_eq!(
            NetBondConfigMsg::from_bytes(&bad),
            Err(Errno::AbiVersionUnsupported)
        );
        // An unknown mode.
        let mut bad = good;
        bad[6] = 9;
        assert_eq!(NetBondConfigMsg::from_bytes(&bad), Err(Errno::OutOfRange));
        // A primary-present flag that is neither 0 nor 1.
        let mut bad = good;
        bad[7] = 2;
        assert_eq!(NetBondConfigMsg::from_bytes(&bad), Err(Errno::OutOfRange));
        // A dirty reserved byte after member_count.
        let mut bad = good;
        bad[53] = 1;
        assert_eq!(NetBondConfigMsg::from_bytes(&bad), Err(Errno::BadMagic));
        // A member count past the capacity.
        let mut bad = good;
        bad[52] = u8::try_from(NET_BOND_MAX_MEMBERS + 1).expect("fits u8");
        assert_eq!(NetBondConfigMsg::from_bytes(&bad), Err(Errno::OutOfRange));
        // A non-zero insignificant member slot (member_count is 2, slot 2
        // must be zero).
        let mut bad = good;
        let slot2 = 56 + 2 * IF_NAME_LEN;
        bad[slot2] = b'x';
        assert_eq!(NetBondConfigMsg::from_bytes(&bad), Err(Errno::BadMagic));
    }

    #[test]
    fn bond_config_validate_rejects_bad_semantics() {
        // Fewer than two members.
        let mut one = sample_bond();
        one.member_count = 1;
        assert_eq!(one.validate(), Err(Errno::OutOfRange));
        // A duplicate member.
        let mut dup = sample_bond();
        dup.members[1] = name("eth0");
        assert_eq!(dup.validate(), Err(Errno::OutOfRange));
        // A primary that is not a member.
        let mut stray = sample_bond();
        stray.primary = Some(name("eth9"));
        assert_eq!(stray.validate(), Err(Errno::OutOfRange));
        // A zero monitor interval.
        let mut zero = sample_bond();
        zero.monitor_interval = Duration64::new(0, 0).unwrap();
        assert_eq!(zero.validate(), Err(Errno::OutOfRange));
    }

    #[test]
    fn apply_network_settings_rejects_non_boolean_and_dirty_tail() {
        let good = NetstackRequest::ApplyNetworkSettings(NetworkSettings {
            ipv4_enabled: true,
            ipv6_enabled: true,
            syncookies_always: false,
            ipv6_privacy: true,
            tcp_keepalive: true,
            tcp_ecn: true,
            socket_budget_bytes: 4 * 1024 * 1024,
        })
        .to_le_bytes();
        // A byte that is neither 0 nor 1 in any flag position fails closed.
        for pos in 8..=13 {
            let mut smuggled = good;
            smuggled[pos] = 2;
            assert_eq!(
                NetstackRequest::from_bytes(&smuggled),
                Err(Errno::OutOfRange)
            );
        }
        // A non-zero reserved tail byte, or a dirty pad between the
        // flags and the budget, is refused.
        for pos in [14usize, 15, 24] {
            let mut dirty = good;
            dirty[pos] = 1;
            assert_eq!(NetstackRequest::from_bytes(&dirty), Err(Errno::BadMagic));
        }
        // A zero budget is a deliverer's bug, never a policy.
        let mut no_budget = good;
        no_budget[16..24].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(
            NetstackRequest::from_bytes(&no_budget),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn the_socket_budget_is_derived_from_ram_and_shared_per_principal() {
        const GIB: u64 = 1024 * 1024 * 1024;
        assert_eq!(socket_budget_for_ram(GIB), 128 * 1024 * 1024);
        let gib = NetworkSettings {
            socket_budget_bytes: socket_budget_for_ram(GIB),
            ..NetworkSettings::default()
        };
        assert_eq!(gib.socket_bytes_per_principal(), 8 * 1024 * 1024);

        // A small board gets a small budget, a large server a large one —
        // both from the one policy, neither from a constant.
        assert_eq!(socket_budget_for_ram(256 * 1024 * 1024), 32 * 1024 * 1024);
        assert_eq!(socket_budget_for_ram(512 * GIB), 64 * GIB);

        // An unknown or implausibly small figure yields the smallest
        // machine's budget, never zero: a stack that can hold no socket is
        // not a floor, it is an outage.
        assert_eq!(socket_budget_for_ram(0), 32 * 1024 * 1024);
        assert_eq!(socket_budget_for_ram(1), 32 * 1024 * 1024);
        assert_eq!(
            NetworkSettings::default().socket_budget_bytes,
            32 * 1024 * 1024
        );

        // The share never rounds away to nothing.
        let tiny = NetworkSettings {
            socket_budget_bytes: 1,
            ..NetworkSettings::default()
        };
        assert_eq!(tiny.socket_bytes_per_principal(), 1);
    }

    #[test]
    fn a_connection_window_is_sized_from_what_the_share_has_left() {
        // Plenty left: the connection gets the speculation ceiling, not
        // everything that is free.
        assert_eq!(
            NetworkSettings::connection_buffer_bytes(64 * 1024 * 1024),
            Some(MAX_CONNECTION_BUFFER_BYTES)
        );
        // Tight: it gets a quarter of what is left, so the next
        // connection is still possible.
        assert_eq!(
            NetworkSettings::connection_buffer_bytes(80 * 1024),
            Some(20 * 1024)
        );
        // Too little to carry data: refused rather than crippled.
        assert_eq!(
            NetworkSettings::connection_buffer_bytes(4 * MIN_CONNECTION_BUFFER_BYTES as u64 - 4),
            None
        );
        assert_eq!(NetworkSettings::connection_buffer_bytes(0), None);
        // The floor is the point either side of which the answer flips.
        assert_eq!(
            NetworkSettings::connection_buffer_bytes(4 * MIN_CONNECTION_BUFFER_BYTES as u64),
            Some(MIN_CONNECTION_BUFFER_BYTES)
        );
    }

    #[test]
    fn the_smallest_settable_budget_still_admits_a_connection() {
        // What `SOCKET_BUDGET_MIN_SETTABLE` claims is that one principal's
        // share of it can carry data. Pin the claim to the function that
        // decides, so the constant cannot drift away from the arithmetic.
        let floor = NetworkSettings {
            socket_budget_bytes: SOCKET_BUDGET_MIN_SETTABLE,
            ..NetworkSettings::default()
        };
        assert_eq!(
            NetworkSettings::connection_buffer_bytes(floor.socket_bytes_per_principal()),
            Some(MIN_CONNECTION_BUFFER_BYTES)
        );
        // And that it is the *smallest* such budget: a byte under, and a
        // share no longer admits one.
        let under = NetworkSettings {
            socket_budget_bytes: SOCKET_BUDGET_MIN_SETTABLE - 1,
            ..NetworkSettings::default()
        };
        assert_eq!(
            NetworkSettings::connection_buffer_bytes(under.socket_bytes_per_principal()),
            None
        );
    }

    #[test]
    fn sockets_bounds_and_reserved_tail_are_enforced() {
        let good = NetstackRequest::Sockets {
            offset: 3,
            limit: 8,
        }
        .to_le_bytes();
        let mut zero_limit = good;
        zero_limit[12] = 0;
        zero_limit[13] = 0;
        assert_eq!(
            NetstackRequest::from_bytes(&zero_limit),
            Err(Errno::LengthOutOfRange)
        );
        let mut dirty_tail = good;
        dirty_tail[14] = 1;
        assert_eq!(
            NetstackRequest::from_bytes(&dirty_tail),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn socket_record_round_trips_and_fails_closed() {
        let record = NetSocketRecord {
            proto: NetSockProto::Tcp,
            state: NetSockState::Established,
            family: NetAddrFamily::V4,
            local_addr: v4(10, 0, 2, 15),
            local_port: 4321,
            peer_addr: v4(10, 0, 2, 2),
            peer_port: 80,
            owner: 0x0102_0304_0506_0708,
            recv_q: 128,
            send_q: 512,
        };
        let bytes = record.to_le_bytes();
        assert_eq!(NetSocketRecord::from_bytes(&bytes), Ok(record));
        // A truncated record fails closed.
        assert_eq!(
            NetSocketRecord::from_bytes(&bytes[..NetSocketRecord::WIRE_LEN - 1]),
            Err(Errno::BufferTooSmall)
        );
        // A dirty reserved byte fails closed.
        let mut dirty = bytes;
        dirty[3] = 1;
        assert_eq!(NetSocketRecord::from_bytes(&dirty), Err(Errno::BadMagic));
        // An unknown protocol fails closed.
        let mut bad_proto = bytes;
        bad_proto[0] = 99;
        assert_eq!(
            NetSocketRecord::from_bytes(&bad_proto),
            Err(Errno::OutOfRange)
        );
        // An unknown state fails closed.
        let mut bad_state = bytes;
        bad_state[1] = 200;
        assert_eq!(
            NetSocketRecord::from_bytes(&bad_state),
            Err(Errno::OutOfRange)
        );
        // A V4 address with a dirty tail fails closed.
        let mut wide_v4 = bytes;
        wide_v4[4 + 5] = 1;
        assert_eq!(NetSocketRecord::from_bytes(&wide_v4), Err(Errno::BadMagic));
    }

    #[test]
    fn bond_member_record_round_trips_and_fails_closed() {
        let record = NetBondMemberRecord {
            bond: name("bond0"),
            member: name("eth1"),
            active: true,
            link_up: true,
            eligible: false,
        };
        let bytes = record.to_le_bytes();
        assert_eq!(NetBondMemberRecord::from_bytes(&bytes), Ok(record));
        // A truncated record fails closed.
        assert_eq!(
            NetBondMemberRecord::from_bytes(&bytes[..NetBondMemberRecord::WIRE_LEN - 1]),
            Err(Errno::BufferTooSmall)
        );
        // A non-boolean flag fails closed.
        let mut bad_flag = bytes;
        bad_flag[32] = 2;
        assert_eq!(
            NetBondMemberRecord::from_bytes(&bad_flag),
            Err(Errno::OutOfRange)
        );
        // A dirty reserved tail fails closed.
        let mut dirty = bytes;
        dirty[35] = 1;
        assert_eq!(
            NetBondMemberRecord::from_bytes(&dirty),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn bond_members_bounds_and_reserved_tail_are_enforced() {
        let good = NetstackRequest::BondMembers {
            offset: 0,
            limit: 4,
        }
        .to_le_bytes();
        // A zero limit is refused.
        let mut zero_limit = good;
        zero_limit[12] = 0;
        zero_limit[13] = 0;
        assert_eq!(
            NetstackRequest::from_bytes(&zero_limit),
            Err(Errno::LengthOutOfRange)
        );
        // A dirty reserved tail is refused.
        let mut dirty_tail = good;
        dirty_tail[14] = 1;
        assert_eq!(
            NetstackRequest::from_bytes(&dirty_tail),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn a_network_clears_exactly_the_host_bits() {
        use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
        let host = Ipv4Addr::new(192, 168, 37, 201);
        assert_eq!(ipv4_network(host, 24), Ipv4Addr::new(192, 168, 37, 0));
        assert_eq!(ipv4_network(host, 20), Ipv4Addr::new(192, 168, 32, 0));
        assert_eq!(ipv4_network(host, 32), host);
        assert_eq!(ipv4_network(host, 0), Ipv4Addr::UNSPECIFIED);
        assert_eq!(ipv4_network(host, 33), Ipv4Addr::UNSPECIFIED);
        let v6 = Ipv6Addr::new(0x2001, 0xdb8, 0xab, 0xcd, 1, 2, 3, 4);
        assert_eq!(
            ipv6_network(v6, 48),
            Ipv6Addr::new(0x2001, 0xdb8, 0xab, 0, 0, 0, 0, 0)
        );
        assert_eq!(ipv6_network(v6, 128), v6);
        assert_eq!(ipv6_network(v6, 129), Ipv6Addr::UNSPECIFIED);
        assert_eq!(
            ip_network(IpAddr::V4(host), 16),
            IpAddr::V4(Ipv4Addr::new(192, 168, 0, 0))
        );
    }

    #[test]
    fn neighbor_and_route_requests_round_trip_and_page_fail_closed() {
        for request in [
            NetstackRequest::Neighbors {
                offset: 7,
                limit: 9,
            },
            NetstackRequest::Routes {
                offset: 3,
                limit: 1,
            },
        ] {
            let bytes = request.to_le_bytes();
            assert_eq!(NetstackRequest::from_bytes(&bytes), Ok(request));
            let mut zero_limit = bytes;
            zero_limit[12] = 0;
            zero_limit[13] = 0;
            assert_eq!(
                NetstackRequest::from_bytes(&zero_limit),
                Err(Errno::LengthOutOfRange)
            );
            let mut dirty = bytes;
            dirty[40] = 1;
            assert_eq!(NetstackRequest::from_bytes(&dirty), Err(Errno::BadMagic));
        }
    }

    #[test]
    fn neighbor_record_round_trips_and_ties_its_mac_to_its_state() {
        let mut addr = [0u8; 16];
        addr[..4].copy_from_slice(&[192, 168, 1, 7]);
        let resolved = NetNeighborRecord {
            interface: name("eth0"),
            family: NetAddrFamily::V4,
            state: NetNeighborState::Reachable,
            addr,
            mac: Some([2, 0, 0, 0, 0, 9]),
        };
        let bytes = resolved.to_le_bytes();
        assert_eq!(NetNeighborRecord::from_bytes(&bytes), Ok(resolved));

        let incomplete = NetNeighborRecord {
            state: NetNeighborState::Incomplete,
            mac: None,
            ..resolved
        };
        let bytes = incomplete.to_le_bytes();
        assert_eq!(NetNeighborRecord::from_bytes(&bytes), Ok(incomplete));

        let mut claims_mac = bytes;
        claims_mac[18] = 1;
        assert_eq!(
            NetNeighborRecord::from_bytes(&claims_mac),
            Err(Errno::OutOfRange)
        );
        let mut hidden_mac = bytes;
        hidden_mac[36] = 0xff;
        assert_eq!(
            NetNeighborRecord::from_bytes(&hidden_mac),
            Err(Errno::BadMagic)
        );
        let mut resolved_without_mac = resolved.to_le_bytes();
        resolved_without_mac[18] = 0;
        assert_eq!(
            NetNeighborRecord::from_bytes(&resolved_without_mac),
            Err(Errno::OutOfRange)
        );
        let mut dirty_v4 = resolved.to_le_bytes();
        dirty_v4[30] = 1;
        assert_eq!(
            NetNeighborRecord::from_bytes(&dirty_v4),
            Err(Errno::BadMagic)
        );
        let mut bad_state = resolved.to_le_bytes();
        bad_state[17] = 5;
        assert_eq!(
            NetNeighborRecord::from_bytes(&bad_state),
            Err(Errno::OutOfRange)
        );
        assert_eq!(
            NetNeighborRecord::from_bytes(&bytes[..NetNeighborRecord::WIRE_LEN - 1]),
            Err(Errno::BufferTooSmall)
        );
    }

    #[test]
    fn route_record_round_trips_and_holds_a_default_router_to_its_shape() {
        let mut hop = [0u8; 16];
        hop[0] = 0xfe;
        hop[1] = 0x80;
        hop[15] = 1;
        let default_router = NetRouteRecord {
            interface: name("eth0"),
            family: NetAddrFamily::V6,
            prefix: 0,
            origin: NetRouteOrigin::DefaultRouter,
            dest: [0u8; 16],
            next_hop: Some(hop),
        };
        let bytes = default_router.to_le_bytes();
        assert_eq!(NetRouteRecord::from_bytes(&bytes), Ok(default_router));

        let mut subnet = [0u8; 16];
        subnet[..3].copy_from_slice(&[10, 0, 0]);
        let connected = NetRouteRecord {
            family: NetAddrFamily::V4,
            prefix: 24,
            origin: NetRouteOrigin::Connected,
            dest: subnet,
            next_hop: None,
            ..default_router
        };
        let bytes = connected.to_le_bytes();
        assert_eq!(NetRouteRecord::from_bytes(&bytes), Ok(connected));

        let mut wide = bytes;
        wide[17] = 33;
        assert_eq!(NetRouteRecord::from_bytes(&wide), Err(Errno::OutOfRange));
        let mut hidden_hop = bytes;
        hidden_hop[40] = 1;
        assert_eq!(
            NetRouteRecord::from_bytes(&hidden_hop),
            Err(Errno::BadMagic)
        );
        let mut routerless = default_router.to_le_bytes();
        routerless[19] = 0;
        routerless[36..52].fill(0);
        assert_eq!(
            NetRouteRecord::from_bytes(&routerless),
            Err(Errno::OutOfRange)
        );
        let mut narrowed = default_router.to_le_bytes();
        narrowed[17] = 64;
        assert_eq!(
            NetRouteRecord::from_bytes(&narrowed),
            Err(Errno::OutOfRange)
        );
        let mut bad_origin = bytes;
        bad_origin[18] = 9;
        assert_eq!(
            NetRouteRecord::from_bytes(&bad_origin),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn socket_state_labels_and_protos_are_stable() {
        assert_eq!(NetSockState::Established.label(), "ESTAB");
        assert_eq!(NetSockState::Listen.label(), "LISTEN");
        assert_eq!(NetSockState::Unconnected.label(), "UNCONN");
        assert_eq!(NetSockProto::Icmp.as_u8(), 1);
        assert_eq!(NetSockProto::Tcp.as_u8(), 6);
        assert_eq!(NetSockProto::Udp.as_u8(), 17);
        assert_eq!(NetSockProto::Icmpv6.as_u8(), 58);
        assert_eq!(NetSockProto::from_u8(1), Ok(NetSockProto::Icmp));
        assert_eq!(NetSockProto::from_u8(58), Ok(NetSockProto::Icmpv6));
        for value in 0u8..=11 {
            assert!(NetSockState::from_u8(value).is_ok());
        }
        assert_eq!(NetSockState::from_u8(12), Err(Errno::OutOfRange));
    }

    #[test]
    fn interface_rates_bounds_are_enforced() {
        let good = NetstackRequest::InterfaceRates {
            offset: 0,
            limit: 4,
            window: Duration64::from_secs(1),
        }
        .to_le_bytes();
        // A zero limit is refused.
        let mut zero_limit = good;
        zero_limit[12] = 0;
        zero_limit[13] = 0;
        assert_eq!(
            NetstackRequest::from_bytes(&zero_limit),
            Err(Errno::LengthOutOfRange)
        );
        // A dirty reserved tail is refused.
        let mut dirty_tail = good;
        dirty_tail[26] = 1;
        assert_eq!(
            NetstackRequest::from_bytes(&dirty_tail),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn rates_record_round_trips_and_fails_closed() {
        let mut name = [0u8; IF_NAME_LEN];
        name[..3].copy_from_slice(b"wan");
        let record = NetInterfaceRatesRecord {
            name,
            window: Duration64::from_secs(1),
            rx_pps: 1000,
            rx_bps: 12_000_000,
            tx_pps: 800,
            tx_bps: 9_600_000,
        };
        let bytes = record.to_le_bytes();
        assert_eq!(NetInterfaceRatesRecord::from_bytes(&bytes), Ok(record));
        assert_eq!(
            NetInterfaceRatesRecord::from_bytes(&bytes[..NetInterfaceRatesRecord::WIRE_LEN - 1]),
            Err(Errno::BufferTooSmall)
        );
        // A name whose padding is dirty is refused.
        let mut dirty_name = bytes;
        dirty_name[IF_NAME_LEN - 1] = 0xFF;
        assert_eq!(
            NetInterfaceRatesRecord::from_bytes(&dirty_name),
            Err(Errno::OutOfRange)
        );
        // The served rates are bits; their byte forms are an eighth of them.
        assert_eq!(record.rx_bytes_per_sec(), 1_500_000);
        assert_eq!(record.tx_bytes_per_sec(), 1_200_000);
    }

    #[test]
    fn decode_fails_closed_on_malformed_framing() {
        let good = NetstackRequest::InterfaceList.to_le_bytes();
        assert_eq!(
            NetstackRequest::from_bytes(&good[..NetstackRequest::WIRE_LEN - 1]),
            Err(Errno::BufferTooSmall)
        );
        let mut bad_magic = good;
        bad_magic[0] ^= 0xFF;
        assert_eq!(
            NetstackRequest::from_bytes(&bad_magic),
            Err(Errno::BadMagic)
        );
        let mut bad_version = good;
        bad_version[4] = 9;
        assert_eq!(
            NetstackRequest::from_bytes(&bad_version),
            Err(Errno::AbiVersionUnsupported)
        );
        let mut bad_op = good;
        bad_op[6] = 99;
        assert_eq!(NetstackRequest::from_bytes(&bad_op), Err(Errno::OutOfRange));
        let mut dirty_tail = good;
        dirty_tail[63] = 1;
        assert_eq!(
            NetstackRequest::from_bytes(&dirty_tail),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn addr_add_bounds_are_enforced() {
        let good = NetstackRequest::AddrAdd {
            iface: name("wan"),
            family: NetAddrFamily::V4,
            prefix: 24,
            addr: v4(10, 0, 2, 15),
        }
        .to_le_bytes();
        // Prefix 0 and beyond the family maximum are refused.
        let mut zero_prefix = good;
        zero_prefix[25] = 0;
        assert_eq!(
            NetstackRequest::from_bytes(&zero_prefix),
            Err(Errno::OutOfRange)
        );
        let mut wide_prefix = good;
        wide_prefix[25] = 33;
        assert_eq!(
            NetstackRequest::from_bytes(&wide_prefix),
            Err(Errno::OutOfRange)
        );
        // An unknown family is refused.
        let mut bad_family = good;
        bad_family[24] = 5;
        assert_eq!(
            NetstackRequest::from_bytes(&bad_family),
            Err(Errno::OutOfRange)
        );
        // A V4 address with a dirty tail is refused.
        let mut dirty_v4 = good;
        dirty_v4[30] = 1;
        assert_eq!(NetstackRequest::from_bytes(&dirty_v4), Err(Errno::BadMagic));
        // An illegal interface name is refused.
        let mut bad_name = good;
        bad_name[8] = b'W';
        assert_eq!(
            NetstackRequest::from_bytes(&bad_name),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn route_add_gateway_flag_is_validated() {
        let good = NetstackRequest::RouteAdd {
            iface: name("wan"),
            family: NetAddrFamily::V4,
            prefix: 0,
            dest: [0; 16],
            next_hop: None,
        }
        .to_le_bytes();
        // An unknown flag value is refused.
        let mut bad_flag = good;
        bad_flag[42] = 2;
        assert_eq!(
            NetstackRequest::from_bytes(&bad_flag),
            Err(Errno::OutOfRange)
        );
        // A gateway payload with the flag clear is refused.
        let mut smuggled = good;
        smuggled[45] = 7;
        assert_eq!(NetstackRequest::from_bytes(&smuggled), Err(Errno::BadMagic));
    }

    #[test]
    fn paging_limits_are_bounded() {
        let good = NetstackRequest::InterfaceFacts {
            offset: 0,
            limit: 1,
        }
        .to_le_bytes();
        let mut zero = good;
        zero[12..14].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(
            NetstackRequest::from_bytes(&zero),
            Err(Errno::LengthOutOfRange)
        );
        let mut wide = good;
        wide[12..14].copy_from_slice(&(NETSTACK_LIST_LIMIT_MAX + 1).to_le_bytes());
        assert_eq!(
            NetstackRequest::from_bytes(&wide),
            Err(Errno::LengthOutOfRange)
        );
    }

    #[test]
    fn each_admin_message_is_told_apart_by_its_magic() {
        for (magic, frame) in [
            (NETSTACK_REQUEST_MAGIC, NetstackFrame::Request),
            (NET_INTERFACE_CONFIG_MAGIC, NetstackFrame::InterfaceConfig),
            (NET_BOND_CONFIG_MAGIC, NetstackFrame::BondConfig),
        ] {
            assert_eq!(NetstackFrame::of(&magic.to_le_bytes()), Ok(frame));
        }
        assert_eq!(NetstackFrame::of(b"NOPE"), Err(Errno::BadMagic));
        assert_eq!(NetstackFrame::of(b"NIC"), Err(Errno::BufferTooSmall));
    }

    #[test]
    fn if_name_grammar_is_enforced() {
        assert!(validate_if_name(&name("wan")).is_ok());
        assert!(validate_if_name(&name("lan0")).is_ok());
        assert_eq!(validate_if_name(&name("")), Err(Errno::OutOfRange));
        assert_eq!(validate_if_name(&name("WAN")), Err(Errno::OutOfRange));
        assert_eq!(validate_if_name(&name("w an")), Err(Errno::OutOfRange));
        // A byte after the NUL terminator is refused.
        let mut smuggled = name("wan");
        smuggled[10] = b'x';
        assert_eq!(validate_if_name(&smuggled), Err(Errno::OutOfRange));
        // A full-width name is legal.
        assert!(validate_if_name(&name("abcdefghijklmnop")).is_ok());
        // Hyphens and underscores join words, but never lead.
        assert!(validate_if_name(&name("lan-2")).is_ok());
        assert!(validate_if_name(&name("wan_b")).is_ok());
        assert!(validate_if_name(&name("0eth")).is_ok());
        assert_eq!(validate_if_name(&name("-eth")), Err(Errno::OutOfRange));
        assert_eq!(validate_if_name(&name("_eth")), Err(Errno::OutOfRange));
        assert_eq!(validate_if_name(&name("wan.0")), Err(Errno::OutOfRange));
    }

    #[test]
    fn an_interface_field_is_built_only_from_a_name_the_grammar_takes() {
        assert_eq!(if_name_field("eth0"), Ok(name("eth0")));
        assert_eq!(
            if_name_field("abcdefghijklmnop"),
            Ok(name("abcdefghijklmnop"))
        );
        for bad in ["", "ETH0", "eth 0", "eth\u{0}0", "abcdefghijklmnopq"] {
            assert_eq!(if_name_field(bad), Err(Errno::OutOfRange), "{bad:?}");
        }
    }

    fn sample_facts() -> NetInterfaceFactsRecord {
        NetInterfaceFactsRecord {
            name: name("wan"),
            kind: NetIfKind::Ethernet,
            mac: [0x52, 0x54, 0, 0x12, 0x34, 0x56],
            mtu: 1500,
            offloads: 0,
            rx_queues: 1,
        }
    }

    #[test]
    fn facts_record_round_trips_and_fails_closed() {
        let record = sample_facts();
        let bytes = record.to_le_bytes();
        assert_eq!(NetInterfaceFactsRecord::from_bytes(&bytes), Ok(record));
        let mut bad_kind = bytes;
        bad_kind[16] = 9;
        assert_eq!(
            NetInterfaceFactsRecord::from_bytes(&bad_kind),
            Err(Errno::OutOfRange)
        );
        let mut bad_offloads = bytes;
        bad_offloads[31] = 0x80;
        assert_eq!(
            NetInterfaceFactsRecord::from_bytes(&bad_offloads),
            Err(Errno::OutOfRange)
        );
        let mut runt_mtu = bytes;
        runt_mtu[24..28].copy_from_slice(&10u32.to_le_bytes());
        assert_eq!(
            NetInterfaceFactsRecord::from_bytes(&runt_mtu),
            Err(Errno::OutOfRange)
        );
        let mut dirty = bytes;
        dirty[35] = 1;
        assert_eq!(
            NetInterfaceFactsRecord::from_bytes(&dirty),
            Err(Errno::BadMagic)
        );
    }

    fn sample_state() -> NetInterfaceStateRecord {
        let mut addrs = [NetInterfaceStateRecord::EMPTY_ADDR; NET_IF_MAX_ADDRS];
        addrs[0] = NetIfAddr {
            family: NetAddrFamily::V4,
            prefix: 24,
            state: NetAddrState::Preferred,
            addr: v4(10, 0, 2, 15),
            temporary: false,
        };
        addrs[1] = NetIfAddr {
            family: NetAddrFamily::V6,
            prefix: 64,
            state: NetAddrState::Tentative,
            addr: [0xFE; 16],
            temporary: true,
        };
        NetInterfaceStateRecord {
            name: name("wan"),
            kind: NetIfKind::Ethernet,
            link_up: true,
            addr_count: 2,
            addrs,
            discovery: DiscoveryPosture::Publish,
        }
    }

    #[test]
    fn state_record_round_trips_and_fails_closed() {
        let record = sample_state();
        let bytes = record.to_le_bytes();
        assert_eq!(NetInterfaceStateRecord::from_bytes(&bytes), Ok(record));
        let mut bad_link = bytes;
        bad_link[16] = 2;
        assert_eq!(
            NetInterfaceStateRecord::from_bytes(&bad_link),
            Err(Errno::OutOfRange)
        );
        let mut wide_count = bytes;
        wide_count[17] = u8::try_from(NET_IF_MAX_ADDRS).expect("fits u8") + 1;
        assert_eq!(
            NetInterfaceStateRecord::from_bytes(&wide_count),
            Err(Errno::OutOfRange)
        );
        let loopback = NetInterfaceStateRecord {
            kind: NetIfKind::Loopback,
            ..record
        };
        assert_eq!(
            NetInterfaceStateRecord::from_bytes(&loopback.to_le_bytes()),
            Ok(loopback)
        );
        let wireless = NetInterfaceStateRecord {
            kind: NetIfKind::Wireless,
            ..record
        };
        assert_eq!(
            NetInterfaceStateRecord::from_bytes(&wireless.to_le_bytes()),
            Ok(wireless)
        );
        let mut unknown_kind = bytes;
        unknown_kind[18] = 4;
        assert_eq!(
            NetInterfaceStateRecord::from_bytes(&unknown_kind),
            Err(Errno::OutOfRange)
        );
        for posture in [0, 4] {
            let mut unknown_posture = bytes;
            unknown_posture[19] = posture;
            assert_eq!(
                NetInterfaceStateRecord::from_bytes(&unknown_posture),
                Err(Errno::OutOfRange)
            );
        }
        // A temporary address is IPv6's alone, and no other flag is defined.
        let mut temporary_v4 = bytes;
        temporary_v4[20 + 3] = 1;
        assert_eq!(
            NetInterfaceStateRecord::from_bytes(&temporary_v4),
            Err(Errno::BadMagic)
        );
        let mut undefined_flag = bytes;
        undefined_flag[20 + NetIfAddr::WIRE_LEN + 3] = 2;
        assert_eq!(
            NetInterfaceStateRecord::from_bytes(&undefined_flag),
            Err(Errno::BadMagic)
        );
        // A non-zero address slot past addr_count is refused.
        let mut smuggled = bytes;
        smuggled[20 + 2 * NetIfAddr::WIRE_LEN + 5] = 1;
        assert_eq!(
            NetInterfaceStateRecord::from_bytes(&smuggled),
            Err(Errno::BadMagic)
        );
        // A bad prefix inside a significant slot is refused.
        let mut bad_prefix = bytes;
        bad_prefix[20 + 1] = 33;
        assert_eq!(
            NetInterfaceStateRecord::from_bytes(&bad_prefix),
            Err(Errno::OutOfRange)
        );
    }

    fn sample_counters() -> NetCounters {
        NetCounters {
            rx_frames: 1,
            rx_bytes: 1500,
            rx_dropped: 2,
            tx_frames: 3,
            tx_bytes: 4096,
            icmp_errors_sent: 4,
            icmp_errors_suppressed: 5,
            reassembly_expired: 6,
            pending_dropped: 7,
            rx_filtered: 8,
        }
    }

    #[test]
    fn counters_record_round_trips_and_fails_closed() {
        let record = NetInterfaceCountersRecord {
            name: name("wan"),
            counters: sample_counters(),
        };
        let bytes = record.to_le_bytes();
        assert_eq!(NetInterfaceCountersRecord::from_bytes(&bytes), Ok(record));
        // A malformed name fails closed.
        let mut bad_name = bytes;
        bad_name[0] = 0xFF;
        assert_eq!(
            NetInterfaceCountersRecord::from_bytes(&bad_name),
            Err(Errno::OutOfRange)
        );
        // A truncated record fails closed.
        assert_eq!(
            NetInterfaceCountersRecord::from_bytes(&bytes[..bytes.len() - 1]),
            Err(Errno::BufferTooSmall)
        );
    }

    #[test]
    fn interface_list_reply_reuses_the_page_codec() {
        let names = [name("wan"), name("lan0")];
        let mut out = [0u8; NETSTACK_MAX_REPLY];
        let len = encode_page_reply(&names, NETSTACK_LIST_LIMIT_MAX, &mut out).expect("encode");
        let (count, body) =
            decode_page_reply(&out[..len], IF_NAME_LEN, NETSTACK_LIST_LIMIT_MAX).expect("decode");
        assert_eq!(count, 2);
        assert_eq!(&body[..IF_NAME_LEN], &name("wan"));
        assert_eq!(&body[IF_NAME_LEN..], &name("lan0"));
    }
}
