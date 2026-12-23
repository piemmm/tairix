//! Host tests for the pure resolver orchestration.
//!
//! These drive [`resolve_name`] against two in-memory fakes — a scripted
//! System Information API transport for the server-set fetch and a scripted
//! [`DnsTransport`] that answers with crafted DNS datagrams — so the whole
//! "fetch servers, then drive the engine" path runs with no kernel and no
//! network. The DNS codec and the resolver state machine themselves are
//! covered by `lib/net`; here we prove the orchestration, the server
//! conversion, and the error mapping.

use alloc::boxed::Box;
use alloc::string::ToString;
use alloc::vec::Vec;

use tairix_abi::net_ipc::{NetAddrFamily, NetServerAddr, MAX_RESOLVER_SERVERS};
use tairix_abi::sysinfo::{PageRequest, SysinfoQueryId, SysinfoRequestHeader};
use tairix_abi::time::Duration64;
use tairix_abi::Errno;
use tairix_net::addr::{IpAddr, Ipv4Addr, Ipv6Addr};
use tairix_net::dns::{
    AddrList, Answer, DnsError, DnsTransport, LookupType, Name, Resolution, ResolveStatus, Wait,
};

use tairix_abi::net_ipc::address_parts;

use super::{
    configured_servers, pointer_name, resolve_host, resolve_name, resolve_pointer, route_address,
    route_name, LinkLookup, ResolveError, Route, TargetFailure,
};

// -- The System Information API fake -------------------------------------

/// A `sysinfod` stand-in answering the `NET_RESOLVER_SERVERS` query from a
/// fixed record set, decoding the request exactly as the real service and
/// paging like it (a short page terminates the walk). It records which
/// query id it saw so a test can prove the resolver used the shared query.
struct SysinfoFake {
    servers: Vec<NetServerAddr>,
    deny: bool,
    seen: core::cell::RefCell<Vec<SysinfoQueryId>>,
}

impl SysinfoFake {
    fn new(servers: Vec<NetServerAddr>) -> Self {
        Self {
            servers,
            deny: false,
            seen: core::cell::RefCell::new(Vec::new()),
        }
    }

    fn denying() -> Self {
        let mut fake = Self::new(Vec::new());
        fake.deny = true;
        fake
    }
}

impl tairix_procinfo::Transport for SysinfoFake {
    fn query(&self, request: &[u8]) -> Result<Vec<u8>, Errno> {
        let header = SysinfoRequestHeader::from_bytes(request)?;
        self.seen.borrow_mut().push(header.query);
        assert_eq!(header.query, SysinfoQueryId::NET_RESOLVER_SERVERS);
        if self.deny {
            return Err(Errno::PermissionDenied);
        }
        let payload = &request[SysinfoRequestHeader::WIRE_LEN
            ..SysinfoRequestHeader::WIRE_LEN + header.payload_len as usize];
        let req = PageRequest::from_bytes(payload)?;
        let offset = req.offset as usize;
        if offset >= self.servers.len() {
            return Ok(Vec::new());
        }
        let take = core::cmp::min(self.servers.len() - offset, req.limit as usize);
        let mut out = Vec::with_capacity(take * NetServerAddr::WIRE_LEN);
        for record in &self.servers[offset..offset + take] {
            out.extend_from_slice(&record.to_le_bytes());
        }
        Ok(out)
    }
}

fn v4_record(a: u8, b: u8, c: u8, d: u8) -> NetServerAddr {
    let mut addr = [0u8; 16];
    addr[..4].copy_from_slice(&[a, b, c, d]);
    NetServerAddr {
        family: NetAddrFamily::V4,
        addr,
    }
}

fn v6_record(bytes: [u8; 16]) -> NetServerAddr {
    NetServerAddr {
        family: NetAddrFamily::V6,
        addr: bytes,
    }
}

// -- The DNS transport fake ----------------------------------------------

/// A scripted responder: given the server queried and the encoded query
/// bytes, it yields the datagrams to deliver (empty drops the query so the
/// retransmit deadline fires).
type Responder = Box<dyn FnMut(IpAddr, &[u8]) -> Vec<Vec<u8>>>;

/// A scripted fake UDP transport for the resolver: mirrors the driver's
/// clock/deadline contract (an empty inbox times out and advances the clock
/// to the deadline; a queued datagram is delivered before it). Records the
/// servers it was asked to send to.
struct DnsFake {
    clock: Duration64,
    responder: Responder,
    inbox: Vec<Vec<u8>>,
    sent_to: Vec<IpAddr>,
    send_err: Option<Errno>,
}

impl DnsFake {
    fn new(responder: impl FnMut(IpAddr, &[u8]) -> Vec<Vec<u8>> + 'static) -> Self {
        Self {
            clock: Duration64::from_secs(0),
            responder: Box::new(responder),
            inbox: Vec::new(),
            sent_to: Vec::new(),
            send_err: None,
        }
    }
}

impl DnsTransport for DnsFake {
    fn now(&mut self) -> Duration64 {
        self.clock
    }

    fn send(&mut self, server: IpAddr, query: &[u8]) -> Result<(), Errno> {
        if let Some(err) = self.send_err {
            return Err(err);
        }
        self.sent_to.push(server);
        let mut produced = (self.responder)(server, query);
        self.inbox.append(&mut produced);
        Ok(())
    }

    fn wait(&mut self, deadline: Duration64, buf: &mut [u8]) -> Result<Wait, Errno> {
        if self.inbox.is_empty() {
            self.clock = deadline;
            Ok(Wait::TimedOut)
        } else {
            let datagram = self.inbox.remove(0);
            let len = datagram.len().min(buf.len());
            buf[..len].copy_from_slice(&datagram[..len]);
            Ok(Wait::Datagram(len))
        }
    }
}

/// Build a positive A-record response echoing the encoded query `q`'s id and
/// question, exactly as a recursive server would, answering with `addr`.
fn a_response(q: &[u8], addr: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    // Header: echoed id, then QR|RD|RA flags, qd=1, an=1, ns=0, ar=0.
    out.extend_from_slice(&[q[0], q[1]]);
    out.extend_from_slice(&0x8180u16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    // Question: copy the query's question verbatim so the engine's echoed
    // question check matches.
    out.extend_from_slice(&q[12..]);
    // Answer: a compression pointer to the question name at offset 12, then
    // A/IN/ttl/rdlength/rdata.
    out.extend_from_slice(&0xC00Cu16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&300u32.to_be_bytes());
    out.extend_from_slice(&4u16.to_be_bytes());
    out.extend_from_slice(&addr);
    out
}

/// Build a positive PTR-record response echoing the encoded query `q`'s id
/// and question, answering with the domain name `name`.
fn ptr_response(q: &[u8], name: &str) -> Vec<u8> {
    let rdata = Name::encode(name).expect("a valid name").as_wire().to_vec();
    let mut out = Vec::new();
    out.extend_from_slice(&[q[0], q[1]]);
    out.extend_from_slice(&0x8180u16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&q[12..]);
    out.extend_from_slice(&0xC00Cu16.to_be_bytes());
    out.extend_from_slice(&12u16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&300u32.to_be_bytes());
    out.extend_from_slice(&u16::try_from(rdata.len()).expect("bounded").to_be_bytes());
    out.extend_from_slice(&rdata);
    out
}

fn counter_rng() -> impl FnMut() -> u32 {
    let mut n: u32 = 0;
    move || {
        n = n.wrapping_add(0x9E37_79B9);
        n
    }
}

// -- configured_servers --------------------------------------------------

#[test]
fn configured_servers_converts_and_orders_v4_then_v6() {
    let fake = SysinfoFake::new(alloc::vec![v4_record(10, 0, 2, 3), v6_record([0x26; 16]),]);
    let servers = configured_servers(&fake).expect("ok");
    assert_eq!(
        servers,
        alloc::vec![
            IpAddr::V4(Ipv4Addr::new(10, 0, 2, 3)),
            IpAddr::V6(Ipv6Addr::from([0x26; 16])),
        ]
    );
    assert_eq!(
        fake.seen.borrow().as_slice(),
        &[SysinfoQueryId::NET_RESOLVER_SERVERS]
    );
}

#[test]
fn configured_servers_surfaces_a_denial() {
    let fake = SysinfoFake::denying();
    assert_eq!(configured_servers(&fake), Err(Errno::PermissionDenied));
}

#[test]
fn configured_servers_stops_at_the_bound_the_stack_promises() {
    // The stack bounds its own set, so a service answering past the bound
    // is broken or hostile. The walk stops there rather than growing a
    // vector for whatever it keeps sending, and stopping is an ordinary
    // success — which is what the documented cap on this function means.
    let over = MAX_RESOLVER_SERVERS * 4;
    let fake = SysinfoFake::new(
        (0..over)
            .map(|index| v4_record(10, 0, 0, u8::try_from(index).expect("a small fixture")))
            .collect(),
    );
    let servers = configured_servers(&fake).expect("stopping at the bound is a success");
    assert_eq!(servers.len(), MAX_RESOLVER_SERVERS);
    assert_eq!(servers[0], IpAddr::V4(Ipv4Addr::new(10, 0, 0, 0)));
}

// -- resolve_name --------------------------------------------------------

#[test]
fn resolves_a_record_via_the_configured_server() {
    let sysinfo = SysinfoFake::new(alloc::vec![v4_record(10, 0, 2, 3)]);
    let mut udp = DnsFake::new(|_server, q| alloc::vec![a_response(q, [93, 184, 216, 34])]);
    let mut rng = counter_rng();
    let resolution = resolve_name(
        "example.com",
        LookupType::A,
        &sysinfo,
        &mut udp,
        &mut NoLink,
        &mut rng,
    )
    .expect("no transport error");
    assert_eq!(resolution.status, ResolveStatus::Success);
    assert_eq!(
        resolution.addresses().first().copied(),
        Some(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)))
    );
    // The query went to the one configured server.
    assert_eq!(
        udp.sent_to.first(),
        Some(&IpAddr::V4(Ipv4Addr::new(10, 0, 2, 3)))
    );
}

#[test]
fn no_configured_server_is_a_distinct_error_not_a_timeout() {
    let sysinfo = SysinfoFake::new(Vec::new());
    let mut udp = DnsFake::new(|_server, _q| Vec::new());
    let mut rng = counter_rng();
    let result = resolve_name(
        "example.com",
        LookupType::A,
        &sysinfo,
        &mut udp,
        &mut NoLink,
        &mut rng,
    );
    assert_eq!(result, Err(ResolveError::NoServers));
    // Nothing was ever sent — the engine was never driven.
    assert!(udp.sent_to.is_empty());
}

#[test]
fn a_silent_server_resolves_to_a_timeout() {
    // The server never answers, so the engine exhausts its retry budget and
    // concludes a timeout — a Resolution, not an error.
    let sysinfo = SysinfoFake::new(alloc::vec![v4_record(10, 0, 2, 3)]);
    let mut udp = DnsFake::new(|_server, _q| Vec::new());
    let mut rng = counter_rng();
    let resolution = resolve_name(
        "example.com",
        LookupType::A,
        &sysinfo,
        &mut udp,
        &mut NoLink,
        &mut rng,
    )
    .expect("no transport error");
    assert_eq!(resolution.status, ResolveStatus::Timeout);
    assert!(!udp.sent_to.is_empty(), "at least one query was attempted");
}

#[test]
fn an_invalid_name_is_rejected_before_any_query() {
    let sysinfo = SysinfoFake::new(alloc::vec![v4_record(10, 0, 2, 3)]);
    let mut udp = DnsFake::new(|_server, _q| Vec::new());
    let mut rng = counter_rng();
    // A label longer than 63 octets is invalid.
    let long_label = "a".repeat(64);
    let result = resolve_name(
        &long_label,
        LookupType::A,
        &sysinfo,
        &mut udp,
        &mut NoLink,
        &mut rng,
    );
    assert!(matches!(result, Err(ResolveError::InvalidName(_))));
    assert!(
        udp.sent_to.is_empty(),
        "an invalid name never reaches the wire"
    );
}

#[test]
fn a_transport_send_error_aborts_fail_closed() {
    let sysinfo = SysinfoFake::new(alloc::vec![v4_record(10, 0, 2, 3)]);
    let mut udp = DnsFake::new(|_server, _q| Vec::new());
    udp.send_err = Some(Errno::NetworkUnreachable);
    let mut rng = counter_rng();
    let result = resolve_name(
        "example.com",
        LookupType::A,
        &sysinfo,
        &mut udp,
        &mut NoLink,
        &mut rng,
    );
    assert_eq!(
        result,
        Err(ResolveError::Transport(Errno::NetworkUnreachable))
    );
}

#[test]
fn a_server_source_failure_is_reported() {
    let sysinfo = SysinfoFake::denying();
    let mut udp = DnsFake::new(|_server, _q| Vec::new());
    let mut rng = counter_rng();
    let result = resolve_name(
        "example.com",
        LookupType::A,
        &sysinfo,
        &mut udp,
        &mut NoLink,
        &mut rng,
    );
    assert_eq!(
        result,
        Err(ResolveError::ServerSource(Errno::PermissionDenied))
    );
}

// -- The shared host-operand policy --------------------------------------

/// A `Resolution` answering `Success` with one address.
fn answered(address: IpAddr) -> Resolution {
    Resolution {
        status: ResolveStatus::Success,
        answer: Answer::Addresses(AddrList::from_addrs(&[address])),
        ttl_secs: 60,
    }
}

/// A `Resolution` that concluded negatively.
fn negative(status: ResolveStatus) -> Resolution {
    Resolution {
        status,
        answer: Answer::Addresses(AddrList::default()),
        ttl_secs: 0,
    }
}

/// Resolve over a network that reaches everything.
fn resolve_reachable(
    host: &str,
    family: Option<NetAddrFamily>,
    query: &mut dyn FnMut(&str, LookupType) -> Result<Resolution, ResolveError>,
) -> Result<IpAddr, TargetFailure> {
    resolve_host(host, family, query, &mut |_| true)
}

fn v4(last: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(192, 0, 2, last))
}

fn v6(last: u8) -> IpAddr {
    IpAddr::V6(Ipv6Addr::from([
        0x20, 0x01, 0xd, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, last,
    ]))
}

/// What a dual-stack name answers each record type with: `v4(1)` or `v6(1)`.
fn dual_stack(record: LookupType) -> Resolution {
    answered(match record {
        LookupType::Aaaa => v6(1),
        LookupType::A | LookupType::Ptr => v4(1),
    })
}

#[test]
fn an_address_literal_resolves_without_a_query() {
    let mut query = |name: &str, _record: LookupType| panic!("a literal was queried: {name}");
    assert_eq!(
        resolve_host("192.0.2.1", None, &mut query, &mut |_| false),
        Ok(v4(1)),
        "a literal is the address, with no resolver involved and no route needed"
    );
}

#[test]
fn a_literal_of_the_excluded_family_is_told_apart_from_an_unknown_name() {
    let mut query = |name: &str, _record: LookupType| panic!("a literal was queried: {name}");
    for (host, family) in [("::1", NetAddrFamily::V4), ("192.0.2.1", NetAddrFamily::V6)] {
        assert_eq!(
            resolve_reachable(host, Some(family), &mut query),
            Err(TargetFailure::FamilyMismatch)
        );
    }
    assert_eq!(
        TargetFailure::Unknown.to_string(),
        "Name or service not known"
    );
    assert_eq!(
        TargetFailure::Unanswered.to_string(),
        "Temporary failure in name resolution"
    );
    assert_eq!(
        TargetFailure::FamilyMismatch.to_string(),
        "Address family for hostname not supported"
    );
}

#[test]
fn a_name_prefers_ipv6_then_falls_back_to_ipv4() {
    let mut order = Vec::new();
    let mut query = |_name: &str, record: LookupType| {
        order.push(record);
        Ok(dual_stack(record))
    };
    assert_eq!(
        resolve_reachable("example.com", None, &mut query),
        Ok(v6(1))
    );
    assert_eq!(
        order,
        alloc::vec![LookupType::Aaaa],
        "AAAA is tried first and its answer ends the search"
    );

    let mut order = Vec::new();
    let mut query = |_name: &str, record: LookupType| {
        order.push(record);
        match record {
            LookupType::Aaaa => Ok(negative(ResolveStatus::NoData)),
            LookupType::A | LookupType::Ptr => Ok(dual_stack(record)),
        }
    };
    assert_eq!(
        resolve_reachable("example.com", None, &mut query),
        Ok(v4(1))
    );
    assert_eq!(order, alloc::vec![LookupType::Aaaa, LookupType::A]);
}

/// A machine whose network routes IPv4 alone resolves a dual-stack name to
/// the address it can use, not to the IPv6 one it would otherwise prefer.
#[test]
fn an_address_nothing_reaches_gives_way_to_one_something_does() {
    let mut v4_only = |address: IpAddr| matches!(address, IpAddr::V4(_));
    assert_eq!(
        resolve_host(
            "example.com",
            None,
            &mut |_, record| Ok(dual_stack(record)),
            &mut v4_only
        ),
        Ok(v4(1))
    );

    let mut query = |_name: &str, _record: LookupType| {
        Ok(Resolution {
            status: ResolveStatus::Success,
            answer: Answer::Addresses(AddrList::from_addrs(&[v6(1), v6(2)])),
            ttl_secs: 60,
        })
    };
    assert_eq!(
        resolve_host("example.com", None, &mut query, &mut |address| address
            == v6(2)),
        Ok(v6(2)),
        "an unreachable first address does not hide a reachable second"
    );
}

#[test]
fn a_name_with_no_reachable_address_still_names_its_preferred_one() {
    assert_eq!(
        resolve_host(
            "example.com",
            None,
            &mut |_, record| Ok(dual_stack(record)),
            &mut |_| false
        ),
        Ok(v6(1)),
        "the caller's own attempt then says the network is unreachable"
    );
}

#[test]
fn a_forced_family_queries_only_that_record_type() {
    let mut order = Vec::new();
    let mut query = |_name: &str, record: LookupType| {
        order.push(record);
        Ok(dual_stack(record))
    };
    assert_eq!(
        resolve_reachable("example.com", Some(NetAddrFamily::V4), &mut query),
        Ok(v4(1))
    );
    assert_eq!(order, alloc::vec![LookupType::A], "-4 never asks for AAAA");
}

#[test]
fn a_query_failure_moves_on_to_the_next_record_type() {
    let mut query = |_name: &str, record: LookupType| match record {
        // A failed AAAA query must not mask a usable A record.
        LookupType::Aaaa => Err(ResolveError::Transport(Errno::NetworkUnreachable)),
        LookupType::A | LookupType::Ptr => Ok(dual_stack(record)),
    };
    assert_eq!(
        resolve_reachable("example.com", None, &mut query),
        Ok(v4(1))
    );
}

/// The answers that settle a name are told apart from there being no answer,
/// whose fix is the network's rather than the name's.
#[test]
fn an_unanswered_name_is_told_apart_from_an_unknown_one() {
    let concluded = |aaaa: Result<Resolution, ResolveError>,
                     a: Result<Resolution, ResolveError>| {
        resolve_reachable(
            "example.com",
            None,
            &mut |_: &str, record: LookupType| match record {
                LookupType::Aaaa => aaaa,
                LookupType::A | LookupType::Ptr => a,
            },
        )
    };
    let nothing = || Ok(negative(ResolveStatus::NoData));
    let gone = || Ok(negative(ResolveStatus::NonExistent));
    let silent = || Ok(negative(ResolveStatus::Timeout));

    for (aaaa, a) in [
        (gone(), gone()),
        (nothing(), nothing()),
        (silent(), gone()),
        (Ok(empty_success()), Ok(empty_success())),
        (
            Err(ResolveError::InvalidName(DnsError::NameTooLong)),
            silent(),
        ),
    ] {
        assert_eq!(concluded(aaaa, a), Err(TargetFailure::Unknown));
    }
    for (aaaa, a) in [
        (silent(), silent()),
        (nothing(), silent()),
        (silent(), nothing()),
        (Err(ResolveError::NoServers), Err(ResolveError::NoServers)),
        (
            Err(ResolveError::Transport(Errno::NetworkUnreachable)),
            nothing(),
        ),
    ] {
        assert_eq!(concluded(aaaa, a), Err(TargetFailure::Unanswered));
    }
}

/// A success whose answer holds no address, which is no answer.
fn empty_success() -> Resolution {
    Resolution {
        status: ResolveStatus::Success,
        answer: Answer::Addresses(AddrList::default()),
        ttl_secs: 60,
    }
}

#[test]
fn address_parts_places_ipv4_in_the_first_four_octets() {
    let (family, bytes) = address_parts(IpAddr::V4(Ipv4Addr::new(10, 0, 2, 2)));
    assert_eq!(family, NetAddrFamily::V4);
    assert_eq!(&bytes[..4], &[10, 0, 2, 2]);
    assert_eq!(&bytes[4..], &[0u8; 12], "the tail stays zeroed");

    let v6 = Ipv6Addr::from([0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
    let (family, bytes) = address_parts(IpAddr::V6(v6));
    assert_eq!(family, NetAddrFamily::V6);
    assert_eq!(bytes, v6.octets());
}

// -- Reverse resolution ---------------------------------------------------

#[test]
fn resolves_a_pointer_record_for_an_ipv4_address() {
    let sysinfo = SysinfoFake::new(alloc::vec![v4_record(10, 0, 2, 3)]);
    let mut udp = DnsFake::new(|_server, q| alloc::vec![ptr_response(q, "gateway.example")]);
    let mut rng = counter_rng();
    let address = IpAddr::V4(Ipv4Addr::new(10, 0, 2, 2));
    let resolution = resolve_pointer(address, &sysinfo, &mut udp, &mut NoLink, &mut rng)
        .expect("no transport error");
    assert_eq!(resolution.status, ResolveStatus::Success);
    assert_eq!(
        pointer_name(&resolution).as_deref(),
        Some("gateway.example")
    );
    assert!(resolution.addresses().is_empty());
}

#[test]
fn a_reverse_query_asks_the_in_addr_arpa_name() {
    let sysinfo = SysinfoFake::new(alloc::vec![v4_record(10, 0, 2, 3)]);
    let asked = alloc::rc::Rc::new(core::cell::RefCell::new(Vec::new()));
    let seen = alloc::rc::Rc::clone(&asked);
    let mut udp = DnsFake::new(move |_server, q: &[u8]| {
        seen.borrow_mut().push(q.to_vec());
        alloc::vec![ptr_response(q, "host.example")]
    });
    let mut rng = counter_rng();
    let address = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 133));
    resolve_pointer(address, &sysinfo, &mut udp, &mut NoLink, &mut rng)
        .expect("no transport error");
    let query = asked.borrow();
    let question = &query.first().expect("one query")[12..];
    let expected = Name::encode("133.2.0.192.in-addr.arpa").expect("valid");
    assert_eq!(&question[..expected.as_wire().len()], expected.as_wire());
    // QTYPE = PTR (12), QCLASS = IN (1).
    let tail = &question[expected.as_wire().len()..];
    assert_eq!(tail, &[0, 12, 0, 1]);
}

#[test]
fn a_reverse_lookup_with_no_record_yields_no_name() {
    let sysinfo = SysinfoFake::new(alloc::vec![v4_record(10, 0, 2, 3)]);
    // An empty inbox: no server answers, so the resolution times out.
    let mut udp = DnsFake::new(|_server, _q| Vec::new());
    let mut rng = counter_rng();
    let address = IpAddr::V6(Ipv6Addr::from([0x20; 16]));
    let resolution = resolve_pointer(address, &sysinfo, &mut udp, &mut NoLink, &mut rng)
        .expect("no transport error");
    assert_eq!(resolution.status, ResolveStatus::Timeout);
    assert_eq!(pointer_name(&resolution), None);
}

#[test]
fn a_reverse_lookup_needs_a_configured_server() {
    let sysinfo = SysinfoFake::new(Vec::new());
    let mut udp = DnsFake::new(|_server, _q| Vec::new());
    let mut rng = counter_rng();
    assert_eq!(
        resolve_pointer(
            IpAddr::V4(Ipv4Addr::new(10, 0, 2, 2)),
            &sysinfo,
            &mut udp,
            &mut NoLink,
            &mut rng
        ),
        Err(ResolveError::NoServers)
    );
}

/// A link that must never be asked: every lookup in these tests is the
/// servers'.
struct NoLink;

impl LinkLookup for NoLink {
    fn host(&mut self, name: &Name, _record_type: LookupType) -> Result<Resolution, ResolveError> {
        panic!("{name} was routed to the link");
    }

    fn pointer(&mut self, address: IpAddr) -> Result<Resolution, ResolveError> {
        panic!("{address} was routed to the link");
    }
}

/// A link that answers every host lookup with one address and every reverse
/// lookup with one name, counting what it was asked.
#[derive(Default)]
struct Link {
    asked: usize,
}

impl LinkLookup for Link {
    fn host(&mut self, _name: &Name, _record_type: LookupType) -> Result<Resolution, ResolveError> {
        self.asked += 1;
        Ok(Resolution {
            status: ResolveStatus::Success,
            answer: Answer::Addresses(AddrList::from_addrs(&[IpAddr::V4(Ipv4Addr::new(
                169, 254, 3, 4,
            ))])),
            ttl_secs: 0,
        })
    }

    fn pointer(&mut self, _address: IpAddr) -> Result<Resolution, ResolveError> {
        self.asked += 1;
        Ok(Resolution {
            status: ResolveStatus::Success,
            answer: Answer::Pointer(Some(Name::encode("printer.local").unwrap())),
            ttl_secs: 0,
        })
    }
}

#[test]
fn a_local_name_is_answered_by_the_link_and_never_asked_of_a_server() {
    let sysinfo = SysinfoFake::new(alloc::vec![v4_record(9, 9, 9, 9)]);
    let mut udp = DnsFake::new(|server, _query| panic!("{server} was asked a link name"));
    let mut rng = counter_rng();
    let mut link = Link::default();
    for (name, record) in [
        ("printer.local", LookupType::A),
        ("Printer.LOCAL.", LookupType::Aaaa),
    ] {
        let resolution =
            resolve_name(name, record, &sysinfo, &mut udp, &mut link, &mut rng).expect("answered");
        assert_eq!(resolution.status, ResolveStatus::Success);
    }
    // A pointer lookup of a link name is browsing, which is discovery's: it
    // finds nothing and asks no one.
    let browse = resolve_name(
        "_ipp._tcp.local",
        LookupType::Ptr,
        &sysinfo,
        &mut udp,
        &mut link,
        &mut rng,
    )
    .expect("answered");
    assert_eq!(browse.status, ResolveStatus::NonExistent);
    assert_eq!(link.asked, 2);
}

#[test]
fn only_a_link_local_address_is_resolved_in_reverse_on_the_link() {
    let sysinfo = SysinfoFake::new(alloc::vec![v4_record(9, 9, 9, 9)]);
    let mut udp = DnsFake::new(|server, _query| panic!("{server} was asked a link address"));
    let mut rng = counter_rng();
    let mut link = Link::default();
    for address in [
        IpAddr::V4(Ipv4Addr::new(169, 254, 3, 4)),
        IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1)),
    ] {
        let resolution =
            resolve_pointer(address, &sysinfo, &mut udp, &mut link, &mut rng).expect("answered");
        assert_eq!(
            resolution.pointer().map(ToString::to_string).as_deref(),
            Some("printer.local")
        );
    }
    assert_eq!(link.asked, 2);
    assert_eq!(
        route_address(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))),
        Route::Servers
    );
    assert_eq!(
        route_name(&Name::encode("example.com").unwrap()),
        Route::Servers
    );
}
