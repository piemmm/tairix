//! The active reachability probe: which hosts on the attached links answer an
//! echo, and which well-known services those run, as a pure state machine its
//! caller drives with its own clock and sockets.
//!
//! An administrator runs this against a network they administer, so it is a
//! friendly host-discovery sweep — never an attack tool. It probes only hosts
//! on a link this machine is attached to, however a peer spells an address;
//! every probe, echo or connect, costs a token from one bucket; and it works in
//! passes with a rest between them. Nothing here sends or waits:
//! [`Probe::poll`] says what to do next, and the caller feeds answers back.
//!
//! Probes are attributed by the sequence number (echo) or token (connect) the
//! engine assigned, and a dead host produces no event at all — the engine's
//! own wait is what declares "no answer".

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::vec::Vec;
use core::cmp::Reverse;
use core::net::{IpAddr, Ipv4Addr};

use tairix_abi::net::EchoOutcome;
use tairix_abi::net_ipc::{ip_network, IF_NAME_LEN};
use tairix_abi::time::{Duration64, NANOS_PER_SEC_U64};
use tairix_net::mdns::is_link_local_address;
use tairix_net::rate::TokenBucket;

use crate::model::InterfaceName;

/// Most hosts probed, a fixed containment bound: a segment of attacker-chosen
/// size cannot make the engine hold an unbounded target set.
pub const MAX_PROBE_TARGETS: usize = 4096;

/// Most of them that may be hosts other sources named, so the names peers
/// author cannot crowd out the attached subnets' sweep.
pub const MAX_NAMED_TARGETS: usize = MAX_PROBE_TARGETS / 2;

/// How long an echo or a connect is awaited before it counts as no answer:
/// long enough for the stack's one retransmission of a lost `SYN`.
pub const ANSWER_WAIT_NS: u64 = 2 * NANOS_PER_SEC_U64;

/// How long every host rests between one pass over them and the next.
pub const REPROBE_NS: u64 = 300 * NANOS_PER_SEC_U64;

/// How long a probe the stack would not send waits to be tried again.
pub const RETRY_NS: u64 = 60 * NANOS_PER_SEC_U64;

/// The TCP ports a host that answers is checked for: the well-known services
/// that discriminate what a host is.
pub const WELL_KNOWN_PORTS: &[u16] = &[
    22,   // ssh
    80,   // http
    139,  // netbios session
    443,  // https
    445,  // smb
    515,  // lpd
    548,  // afp
    631,  // ipp
    3389, // rdp
    9100, // jetdirect raw print
];

/// How hard a posture probes. Every limit is a fixed containment bound
/// (choosing our own CPU and wire cost is a denial-of-service channel), never a
/// capacity a machine scales.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbeProfile {
    /// Probes sent a second, echoes and connects together.
    pub rate: u32,
    /// Probes sent in one burst.
    pub burst: u32,
    /// TCP connects outstanding at once.
    pub connects: usize,
    /// The largest attached subnet that is swept whole, in host addresses.
    pub sweep_host_cap: u32,
}

impl ProbeProfile {
    /// A gentle sweep of a home or office subnet.
    pub const POLITE: Self = Self {
        rate: 20,
        burst: 10,
        connects: 16,
        sweep_host_cap: 256,
    };

    /// A faster sweep that also covers larger subnets — still bounded, still
    /// polite by any scanner's standard.
    pub const THOROUGH: Self = Self {
        rate: 100,
        burst: 20,
        connects: 64,
        sweep_host_cap: 1024,
    };

    /// The most echoes awaiting an answer at once, which the rate sets: what a
    /// caller's mailbox holds without losing one.
    #[must_use]
    pub const fn echoes_outstanding(&self) -> usize {
        self.burst as usize + self.rate as usize * (ANSWER_WAIT_NS / NANOS_PER_SEC_U64) as usize
    }
}

/// One host to probe: its address, and the link it is reached over. Ordered by
/// address, so every link's findings about one address are neighbours.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Target {
    /// The host's address.
    pub addr: IpAddr,
    /// The link its probes leave by.
    pub interface: InterfaceName,
}

/// One network an interface of this machine is attached to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Attachment {
    /// The interface.
    pub interface: InterfaceName,
    /// An address in the network.
    pub network: IpAddr,
    /// Its prefix length.
    pub prefix: u8,
}

impl Attachment {
    /// Whether `addr` is in the network, whatever it names there.
    fn contains(&self, addr: IpAddr) -> bool {
        let widest = if addr.is_ipv4() { 32 } else { 128 };
        addr.is_ipv4() == self.network.is_ipv4()
            && (1..=widest).contains(&self.prefix)
            && ip_network(addr, self.prefix) == ip_network(self.network, self.prefix)
    }

    /// The first and last host addresses of an IPv4 network of `prefix` that
    /// holds `within`: all of a `/31` or `/32`, and every address but the
    /// network and the broadcast one of anything wider.
    fn host_range(within: Ipv4Addr, prefix: u8) -> Option<(u32, u32)> {
        let host_bits = 32u32.checked_sub(u32::from(prefix))?;
        let mask = u32::MAX.checked_shr(u32::from(prefix)).unwrap_or(0);
        let first = u32::from(within) & !mask;
        let last = first | mask;
        Some(if host_bits < 2 {
            (first, last)
        } else {
            (first + 1, last - 1)
        })
    }

    /// Whether `addr`, which the network contains, names a host in it rather
    /// than the network itself or everyone on it.
    fn names_a_host(&self, addr: IpAddr) -> bool {
        match addr {
            IpAddr::V4(v4) => Self::host_range(v4, self.prefix)
                .is_some_and(|(first, last)| (first..=last).contains(&u32::from(v4))),
            IpAddr::V6(_) => true,
        }
    }

    /// The hosts of an IPv4 network small enough to sweep whole. IPv6 is never
    /// swept: a subnet is too large to.
    fn sweep(&self, host_cap: u32) -> Option<impl Iterator<Item = Target>> {
        let IpAddr::V4(network) = self.network else {
            return None;
        };
        let (first, last) = Self::host_range(network, self.prefix)?;
        let interface = self.interface;
        (last - first < host_cap).then(|| {
            (first..=last).map(move |bits| Target {
                addr: IpAddr::V4(Ipv4Addr::from(bits)),
                interface,
            })
        })
    }
}

/// What is known of the links around this machine: what may be probed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Survey {
    /// This machine's own addresses, never probed.
    pub local: BTreeSet<IpAddr>,
    /// The networks its working links are attached to.
    pub attached: BTreeSet<Attachment>,
    /// The hosts other sources named, each on the link it was named on.
    pub named: BTreeSet<Target>,
}

impl Survey {
    /// Where the host at `named` is probed, or `None` where it is no host on a
    /// link of this machine: the names a peer advertises can point a probe
    /// nowhere else.
    ///
    /// A link-local address means something only on the link it was named on. A
    /// routable one is the same host whichever link named it, so it is probed
    /// once, over the most specific network that holds it.
    fn locate(&self, named: Target) -> Option<Target> {
        let addr = named.addr;
        let unicast = !(addr.is_unspecified()
            || addr.is_multicast()
            || addr.is_loopback()
            || addr == IpAddr::V4(Ipv4Addr::BROADCAST));
        if !unicast || self.local.contains(&addr) {
            return None;
        }
        let link_local = is_link_local_address(addr);
        self.attached
            .iter()
            .filter(|network| !link_local || network.interface == named.interface)
            .filter(|network| network.contains(addr))
            .max_by_key(|network| (network.prefix, Reverse(network.interface)))
            .filter(|network| network.names_a_host(addr))
            .map(|network| Target {
                addr,
                interface: network.interface,
            })
    }

    /// Whether `target` is still a host a probe would reach over its link.
    #[must_use]
    pub fn reaches(&self, target: Target) -> bool {
        self.locate(target) == Some(target)
    }

    /// Every host to probe, in the order they are: the named ones, at most
    /// [`MAX_NAMED_TARGETS`], then each attached IPv4 subnet of at most
    /// `sweep_host_cap` hosts swept whole. At most [`MAX_PROBE_TARGETS`].
    #[must_use]
    pub fn targets(&self, sweep_host_cap: u32) -> Vec<Target> {
        let mut seen = BTreeSet::new();
        let mut targets = Vec::new();
        for target in self.named.iter().filter_map(|named| self.locate(*named)) {
            if targets.len() == MAX_NAMED_TARGETS {
                break;
            }
            if seen.insert(target) {
                targets.push(target);
            }
        }
        let swept = self
            .attached
            .iter()
            .filter_map(|network| network.sweep(sweep_host_cap))
            .flatten()
            .filter_map(|host| self.locate(host));
        for target in swept {
            if targets.len() == MAX_PROBE_TARGETS {
                break;
            }
            if seen.insert(target) {
                targets.push(target);
            }
        }
        targets
    }
}

/// One thing a probe settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finding {
    /// The host answered an echo, its reply carrying this hop limit where it
    /// was a reply that came back.
    Answered {
        /// The host.
        target: Target,
        /// The IPv4 TTL or IPv6 hop limit its reply arrived with.
        hop_limit: Option<u8>,
    },
    /// The host did not answer.
    Silent {
        /// The host.
        target: Target,
    },
    /// Whether a well-known port accepted a connection.
    Port {
        /// The host.
        target: Target,
        /// The port.
        port: u16,
        /// Whether it is open.
        open: bool,
    },
}

/// What probing has found about one host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostReach {
    /// Whether it answered.
    pub live: bool,
    /// The hop limit its echo reply carried, if it replied.
    pub reply_hop_limit: Option<u8>,
    /// The well-known ports found open on it, ascending.
    pub open_ports: Vec<u16>,
}

impl HostReach {
    /// Join what another of the host's addresses showed.
    fn join(&mut self, other: &Self) {
        self.live |= other.live;
        self.reply_hop_limit = self.reply_hop_limit.or(other.reply_hop_limit);
        for &port in &other.open_ports {
            self.set_port(port, true);
        }
    }

    /// Record whether `port` is open, answering whether that is news.
    fn set_port(&mut self, port: u16, open: bool) -> bool {
        match (self.open_ports.binary_search(&port), open) {
            (Err(at), true) => {
                self.open_ports.insert(at, port);
                true
            }
            (Ok(at), false) => {
                self.open_ports.remove(at);
                true
            }
            _ => false,
        }
    }
}

/// Everything probing has found, by host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reachability {
    hosts: BTreeMap<Target, HostReach>,
}

impl Reachability {
    /// Take `finding` in, answering whether it is news.
    pub fn record(&mut self, finding: Finding) -> bool {
        match finding {
            Finding::Answered { target, hop_limit } => {
                let host = self.hosts.entry(target).or_default();
                let news = !host.live || host.reply_hop_limit != hop_limit;
                host.live = true;
                host.reply_hop_limit = hop_limit;
                news
            }
            Finding::Silent { target } => {
                let silent = HostReach::default();
                self.hosts.insert(target, silent.clone()) != Some(silent)
            }
            Finding::Port { target, port, open } => self
                .hosts
                .get_mut(&target)
                .is_some_and(|host| host.set_port(port, open)),
        }
    }

    /// What was found of the host with `addrs` seen on `link`: it is up if any
    /// of them answered. A routable address is the same host over whichever
    /// link it was probed; a link-local one is that host only on `link`. `None`
    /// when none was probed.
    #[must_use]
    pub fn of(&self, link: Option<InterfaceName>, addrs: &[IpAddr]) -> Option<HostReach> {
        let mut found = addrs.iter().flat_map(|addr| self.at(link, *addr));
        let mut host = found.next()?.clone();
        for also in found {
            host.join(also);
        }
        Some(host)
    }

    fn at(&self, link: Option<InterfaceName>, addr: IpAddr) -> impl Iterator<Item = &HostReach> {
        let over = |interface| Target { addr, interface };
        let (first, last) = match link.filter(|_| is_link_local_address(addr)) {
            Some(link) => (link, link),
            None => ([u8::MIN; IF_NAME_LEN], [u8::MAX; IF_NAME_LEN]),
        };
        self.hosts
            .range(over(first)..=over(last))
            .map(|(_, host)| host)
    }

    /// Whether `target` answered.
    #[must_use]
    pub fn has_answered(&self, target: Target) -> bool {
        self.hosts.get(&target).is_some_and(|host| host.live)
    }

    /// Every host that answered.
    pub fn answered(&self) -> impl Iterator<Item = Target> + '_ {
        self.hosts
            .iter()
            .filter(|(_, host)| host.live)
            .map(|(target, _)| *target)
    }

    /// Drop what was found of hosts `survey` no longer reaches: on a link that
    /// went down or changed network, it says nothing of whoever is there now.
    pub fn forget_unreached(&mut self, survey: &Survey) {
        self.hosts.retain(|target, _| survey.reaches(*target));
    }
}

/// What the caller does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeAction {
    /// A pass over this many hosts begins; poll again.
    Begin {
        /// The hosts due a probe.
        hosts: usize,
    },
    /// Send `target` an echo request numbered `sequence`.
    SendEcho {
        /// The host to probe.
        target: Target,
        /// The sequence number the reply is attributed by.
        sequence: u16,
    },
    /// Open a TCP connection to `port` on `target`, tracked as `token`.
    OpenConnect {
        /// The host to check.
        target: Target,
        /// The port to check.
        port: u16,
        /// The handle the verdict and close are attributed by.
        token: u64,
    },
    /// Close the connection tracked as `token`: it is no longer awaited.
    CloseConnect {
        /// The connection to close.
        token: u64,
    },
    /// Wait for an answer, but no later than `until_ns`.
    Wait {
        /// When the earliest timer comes due.
        until_ns: u64,
    },
    /// The pass is over; poll again.
    Finish(Pass),
    /// Nothing is due.
    Idle,
}

/// What one pass came to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pass {
    /// Hosts that answered.
    pub live: usize,
    /// Hosts that did not.
    pub silent: usize,
}

/// A host being probed for as long as it stays a target.
#[derive(Clone, Copy, Debug)]
struct Host {
    /// Its place in the probing order.
    rank: usize,
    /// Whether it answered its last echo. One lost packet does not call such a
    /// host silent: it is asked once more first.
    answered: bool,
}

/// An echo awaiting its answer.
#[derive(Clone, Copy, Debug)]
struct Echo {
    sequence: u16,
    target: Target,
    sent_ns: u64,
}

/// A TCP connect awaiting its answer.
#[derive(Clone, Copy, Debug)]
struct Connect {
    token: u64,
    target: Target,
    port: u16,
    sent_ns: u64,
}

/// The prober: every host it keeps asking after, and what is in flight.
///
/// It works in passes. A pass sends each host due one an echo and each that
/// answers its port checks; once nothing is due and nothing is in flight the
/// pass is over, and every host rests for [`REPROBE_NS`]. A host that appears
/// meanwhile is due at once.
#[derive(Clone, Debug)]
pub struct Probe {
    /// How to probe, or `None` while paused.
    profile: Option<ProbeProfile>,
    /// What it last probed as, so a pause changes nothing about what is due.
    probed_as: Option<ProbeProfile>,
    survey: Survey,
    bucket: TokenBucket,
    hosts: BTreeMap<Target, Host>,
    /// The hosts due an echo, in probing order.
    due: BTreeSet<(usize, Target)>,
    /// The hosts whose echo the stack would not send.
    unsent: BTreeSet<Target>,
    /// Echoes in flight, oldest first.
    echoes: VecDeque<Echo>,
    next_sequence: u16,
    /// The hosts with ports left to check, served in turn so none takes a run
    /// of connects.
    checks: VecDeque<(Target, &'static [u16])>,
    /// Connects in flight, oldest first.
    connects: VecDeque<Connect>,
    next_token: u64,
    /// Connects to close that are awaited no longer.
    closing: Vec<u64>,
    /// The pass under way.
    pass: Option<Pass>,
    /// When every host comes due again, once each has had its turn.
    reprobe_ns: Option<u64>,
    /// When the unsent hosts come due again.
    retry_ns: Option<u64>,
    findings: Vec<Finding>,
}

impl Default for Probe {
    fn default() -> Self {
        Self::new()
    }
}

impl Probe {
    /// A prober with nothing to probe until it is briefed.
    #[must_use]
    pub fn new() -> Self {
        Self {
            profile: None,
            probed_as: None,
            survey: Survey::default(),
            bucket: TokenBucket::new(0, 0),
            hosts: BTreeMap::new(),
            due: BTreeSet::new(),
            unsent: BTreeSet::new(),
            echoes: VecDeque::new(),
            next_sequence: 0,
            checks: VecDeque::new(),
            connects: VecDeque::new(),
            next_token: 0,
            closing: Vec::new(),
            pass: None,
            reprobe_ns: None,
            retry_ns: None,
            findings: Vec::new(),
        }
    }

    /// Probe the hosts of `survey` as `profile` says. Hosts already probed keep
    /// their rest and new ones are due at once, unless the profile changed,
    /// which makes every host due.
    pub fn brief(&mut self, profile: ProbeProfile, survey: Survey) {
        let reprofiled = self.probed_as != Some(profile);
        if reprofiled {
            // The level carries over, so changing posture buys no fresh burst.
            self.bucket = TokenBucket::with_level(
                profile.burst.max(1),
                profile.rate.max(1),
                self.bucket.level(),
            );
        }
        self.profile = Some(profile);
        self.probed_as = Some(profile);
        if reprofiled || self.survey != survey {
            self.survey = survey;
            self.retarget(profile.sweep_host_cap);
        }
        if reprofiled {
            self.all_due();
        }
    }

    /// Stop probing until briefed again: nothing more is sent, connects in
    /// flight are closed, and the hosts whose probes that cuts short are due
    /// once it resumes.
    pub fn pause(&mut self) {
        self.profile = None;
        let cut_short: Vec<Target> = self
            .echoes
            .drain(..)
            .map(|echo| echo.target)
            .chain(self.checks.drain(..).map(|(target, _)| target))
            .chain(self.connects.iter().map(|connect| connect.target))
            .collect();
        self.closing
            .extend(self.connects.drain(..).map(|connect| connect.token));
        for target in cut_short {
            self.make_due(target);
        }
    }

    /// Adopt the survey's targets, keeping what is known of each that stays
    /// and dropping every probe of one that went.
    fn retarget(&mut self, sweep_host_cap: u32) {
        let mut hosts = BTreeMap::new();
        let mut due = BTreeSet::new();
        for (rank, target) in self.survey.targets(sweep_host_cap).into_iter().enumerate() {
            let known = self.hosts.get(&target);
            if known.is_none_or(|host| self.due.contains(&(host.rank, target))) {
                due.insert((rank, target));
            }
            hosts.insert(
                target,
                Host {
                    rank,
                    answered: known.is_some_and(|host| host.answered),
                },
            );
        }
        self.hosts = hosts;
        self.due = due;
        let Self {
            hosts,
            unsent,
            echoes,
            checks,
            connects,
            closing,
            ..
        } = self;
        unsent.retain(|target| hosts.contains_key(target));
        echoes.retain(|echo| hosts.contains_key(&echo.target));
        checks.retain(|(target, _)| hosts.contains_key(target));
        connects.retain(|connect| {
            let kept = hosts.contains_key(&connect.target);
            if !kept {
                closing.push(connect.token);
            }
            kept
        });
    }

    fn all_due(&mut self) {
        self.reprobe_ns = None;
        self.retry_ns = None;
        self.unsent.clear();
        self.due = self
            .hosts
            .iter()
            .map(|(target, host)| (host.rank, *target))
            .collect();
    }

    fn make_due(&mut self, target: Target) {
        if let Some(host) = self.hosts.get(&target) {
            self.due.insert((host.rank, target));
        }
    }

    /// What to do next at `now_ns`. Probes whose wait ran out by then are
    /// settled first.
    pub fn poll(&mut self, now_ns: u64) -> ProbeAction {
        self.settle_unanswered_echoes(now_ns);
        if let Some(token) = self
            .closing
            .pop()
            .or_else(|| self.settle_unanswered_connect(now_ns))
        {
            return ProbeAction::CloseConnect { token };
        }
        let Some(profile) = self.profile else {
            return self
                .pass
                .take()
                .map_or(ProbeAction::Idle, ProbeAction::Finish);
        };
        if self.pass.is_none() {
            self.recall(now_ns);
            if self.due.is_empty() {
                return ProbeAction::Idle;
            }
            self.pass = Some(Pass::default());
            return ProbeAction::Begin {
                hosts: self.due.len(),
            };
        }
        let checks_wait = !self.checks.is_empty() && self.connects.len() < profile.connects.max(1);
        let sendable = !self.due.is_empty() || checks_wait;
        if sendable && self.bucket.allow(Duration64::from_nanos(now_ns)) {
            if let Some((_, target)) = self.due.pop_first() {
                return self.echo(target, now_ns);
            }
            if let Some(check) = self.check_next_port(now_ns) {
                return check;
            }
        }
        match self.next_instant(sendable) {
            Some(until_ns) => ProbeAction::Wait { until_ns },
            None => self.finish(now_ns),
        }
    }

    /// Bring back into play the hosts whose rest is over by `now_ns`.
    fn recall(&mut self, now_ns: u64) {
        if self.reprobe_ns.is_some_and(|at| at <= now_ns) {
            self.all_due();
        } else if self.retry_ns.is_some_and(|at| at <= now_ns) {
            self.retry_ns = None;
            for target in core::mem::take(&mut self.unsent) {
                self.make_due(target);
            }
        }
    }

    fn finish(&mut self, now_ns: u64) -> ProbeAction {
        self.reprobe_ns
            .get_or_insert(now_ns.saturating_add(REPROBE_NS));
        if !self.unsent.is_empty() {
            self.retry_ns.get_or_insert(now_ns.saturating_add(RETRY_NS));
        }
        ProbeAction::Finish(self.pass.take().unwrap_or_default())
    }

    fn echo(&mut self, target: Target, now_ns: u64) -> ProbeAction {
        let sequence = self.next_sequence;
        self.next_sequence = sequence.wrapping_add(1);
        self.echoes.push_back(Echo {
            sequence,
            target,
            sent_ns: now_ns,
        });
        ProbeAction::SendEcho { target, sequence }
    }

    fn check_next_port(&mut self, now_ns: u64) -> Option<ProbeAction> {
        let (target, ports) = self.checks.pop_front()?;
        let (&port, rest) = ports.split_first()?;
        if !rest.is_empty() {
            self.checks.push_back((target, rest));
        }
        let token = self.next_token;
        self.next_token += 1;
        self.connects.push_back(Connect {
            token,
            target,
            port,
            sent_ns: now_ns,
        });
        Some(ProbeAction::OpenConnect {
            target,
            port,
            token,
        })
    }

    /// Record what came back for echo `sequence` from `source`, answering
    /// whether it settled one. Only the host itself can say it is up: the
    /// socket has no one peer, so a message from anywhere else — a forgery, or
    /// a router's error — is passed over, and the host's own answer is still
    /// awaited.
    pub fn answer_echo(
        &mut self,
        sequence: u16,
        source: IpAddr,
        outcome: EchoOutcome,
        reply_hop_limit: Option<u8>,
    ) -> bool {
        let Some(at) = self
            .echoes
            .iter()
            .position(|echo| echo.sequence == sequence && echo.target.addr == source)
        else {
            return false;
        };
        let Some(Echo { target, .. }) = self.echoes.remove(at) else {
            return false;
        };
        if let Some(host) = self.hosts.get_mut(&target) {
            host.answered = true;
        }
        if let Some(pass) = &mut self.pass {
            pass.live += 1;
        }
        self.findings.push(Finding::Answered {
            target,
            hop_limit: reply_hop_limit.filter(|_| outcome == EchoOutcome::Reply),
        });
        self.checks.push_back((target, WELL_KNOWN_PORTS));
        true
    }

    /// Give up echo `sequence`, which the stack would not send: that says
    /// nothing of its host, which is asked again after [`RETRY_NS`].
    pub fn fail_echo(&mut self, sequence: u16) {
        if let Some(at) = self
            .echoes
            .iter()
            .position(|echo| echo.sequence == sequence)
        {
            if let Some(echo) = self.echoes.remove(at) {
                self.unsent.insert(echo.target);
            }
        }
    }

    /// Record whether connect `token` was accepted, answering whether it was
    /// awaited.
    pub fn answer_connect(&mut self, token: u64, open: bool) -> bool {
        let Some(connect) = self.take_connect(token) else {
            return false;
        };
        self.findings.push(connect.verdict(open));
        true
    }

    /// Give up connect `token`, which could not be opened: that says nothing
    /// of its port.
    pub fn fail_connect(&mut self, token: u64) {
        let _ = self.take_connect(token);
    }

    fn take_connect(&mut self, token: u64) -> Option<Connect> {
        let at = self
            .connects
            .iter()
            .position(|connect| connect.token == token)?;
        self.connects.remove(at)
    }

    /// Echoes outstanding, never above the profile's
    /// [`echoes_outstanding`](ProbeProfile::echoes_outstanding).
    #[must_use]
    pub fn echoes_in_flight(&self) -> usize {
        self.echoes.len()
    }

    /// Connects outstanding, never above the profile's `connects`.
    #[must_use]
    pub fn connects_in_flight(&self) -> usize {
        self.connects.len()
    }

    /// Take what was found since the last call.
    pub fn take_findings(&mut self) -> Vec<Finding> {
        core::mem::take(&mut self.findings)
    }

    fn settle_unanswered_echoes(&mut self, now_ns: u64) {
        while let Some(&Echo {
            target, sent_ns, ..
        }) = self.echoes.front()
        {
            if sent_ns.saturating_add(ANSWER_WAIT_NS) > now_ns {
                break;
            }
            self.echoes.pop_front();
            let Some(host) = self.hosts.get_mut(&target) else {
                continue;
            };
            if core::mem::take(&mut host.answered) {
                self.due.insert((host.rank, target));
                continue;
            }
            if let Some(pass) = &mut self.pass {
                pass.silent += 1;
            }
            self.findings.push(Finding::Silent { target });
        }
    }

    fn settle_unanswered_connect(&mut self, now_ns: u64) -> Option<u64> {
        self.connects
            .front()
            .filter(|connect| connect.sent_ns.saturating_add(ANSWER_WAIT_NS) <= now_ns)?;
        let connect = self.connects.pop_front()?;
        self.findings.push(connect.verdict(false));
        Some(connect.token)
    }

    /// The earliest instant something in flight times out or, with something
    /// `sendable`, the next token comes; `None` with nothing to wait for.
    fn next_instant(&self, sendable: bool) -> Option<u64> {
        let echo = self.echoes.front().map(|echo| echo.sent_ns);
        let connect = self.connects.front().map(|connect| connect.sent_ns);
        let token = sendable
            .then(|| self.bucket.ready_at(0))
            .flatten()
            .map(|ready| ready.saturating_total_nanos());
        echo.into_iter()
            .chain(connect)
            .map(|sent_ns| sent_ns.saturating_add(ANSWER_WAIT_NS))
            .chain(token)
            .min()
    }
}

impl Connect {
    fn verdict(&self, open: bool) -> Finding {
        Finding::Port {
            target: self.target,
            port: self.port,
            open,
        }
    }
}

/// When the window's loop asks the prober for its next turn. At most one is out
/// at a time, so none piles up behind a slow one and every answer is taken in.
#[derive(Debug, Default)]
pub struct Turns {
    /// The next turn there is reason for.
    owed: Option<Turn>,
    /// A turn was asked for and not yet answered.
    out: bool,
    /// The prober was refused for good.
    over: bool,
}

/// What a turn is asked for with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    /// A fresh brief first.
    Briefed,
    /// The brief it has.
    CarryingOn,
}

impl Turns {
    /// What the prober works from has moved: the posture, the hosts, or whether
    /// anyone is looking.
    pub fn brief_moved(&mut self) {
        self.owed = Some(Turn::Briefed);
    }

    /// The turn to ask for now, if any.
    #[must_use]
    pub fn next(&self) -> Option<Turn> {
        self.owed.filter(|_| !self.out && !self.over)
    }

    /// The turn [`next`](Self::next) named was asked for.
    pub fn asked(&mut self) {
        self.owed = None;
        self.out = true;
    }

    /// The turn asked for was answered, having left more to do at once or not.
    pub fn answered(&mut self, unfinished: bool) {
        self.out = false;
        if unfinished {
            self.owed.get_or_insert(Turn::CarryingOn);
        }
    }

    /// The prober may not probe at all: ask it nothing more.
    pub fn refused(&mut self) {
        self.over = true;
    }
}

#[cfg(test)]
#[path = "probe_tests.rs"]
mod tests;
