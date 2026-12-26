use super::*;
use alloc::vec;
use core::net::Ipv6Addr;

/// The clock every test starts at, late enough that the bucket has filled.
const START: u64 = 60 * NANOS_PER_SEC_U64;

fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(a, b, c, d))
}

/// `2001:db8:0:1::host`, on the documentation prefix's second subnet.
fn v6(host: u16) -> IpAddr {
    IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 1, 0, 0, 0, host))
}

fn link_local(host: u16) -> IpAddr {
    IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, host))
}

fn link(name: &str) -> InterfaceName {
    let mut out = [0u8; IF_NAME_LEN];
    out[..name.len()].copy_from_slice(name.as_bytes());
    out
}

fn on(name: &str, addr: IpAddr) -> Target {
    Target {
        addr,
        interface: link(name),
    }
}

fn attached(name: &str, network: IpAddr, prefix: u8) -> Attachment {
    Attachment {
        interface: link(name),
        network,
        prefix,
    }
}

fn survey(attached: &[Attachment], named: &[Target]) -> Survey {
    Survey {
        local: BTreeSet::new(),
        attached: attached.iter().copied().collect(),
        named: named.iter().copied().collect(),
    }
}

/// `eth0` on `10.0.0.0/29`, whose six hosts are swept.
fn small_lan() -> Survey {
    survey(&[attached("eth0", v4(10, 0, 0, 0), 29)], &[])
}

/// The same network with only `hosts` to probe on it.
fn only(hosts: &[IpAddr]) -> Survey {
    let named: Vec<Target> = hosts.iter().map(|addr| on("eth0", *addr)).collect();
    survey(&[attached("eth0", v4(10, 0, 0, 0), 8)], &named)
}

/// A network the engine is driven against: which hosts answer, which ports are
/// open, and every probe that reached it.
#[derive(Default)]
struct Net {
    now: u64,
    up: BTreeSet<IpAddr>,
    open: BTreeSet<(IpAddr, u16)>,
    echoed: Vec<(u64, IpAddr)>,
    connected: Vec<(u64, IpAddr, u16)>,
    closed: usize,
    passes: Vec<Pass>,
}

impl Net {
    fn with(up: &[IpAddr]) -> Self {
        Self {
            now: START,
            up: up.iter().copied().collect(),
            ..Self::default()
        }
    }

    /// Drive `probe` until nothing is due, answering for the hosts that are up.
    fn settle(&mut self, probe: &mut Probe) -> Vec<Finding> {
        for _ in 0..1_000_000 {
            match probe.poll(self.now) {
                ProbeAction::Begin { .. } => {}
                ProbeAction::SendEcho { target, sequence } => {
                    self.echoed.push((self.now, target.addr));
                    if self.up.contains(&target.addr) {
                        assert!(probe.answer_echo(
                            sequence,
                            target.addr,
                            EchoOutcome::Reply,
                            Some(64)
                        ));
                    }
                }
                ProbeAction::OpenConnect {
                    target,
                    port,
                    token,
                } => {
                    self.connected.push((self.now, target.addr, port));
                    assert!(probe.answer_connect(token, self.open.contains(&(target.addr, port))));
                }
                ProbeAction::CloseConnect { .. } => self.closed += 1,
                ProbeAction::Wait { until_ns } => {
                    assert!(until_ns > self.now, "a wait must move the clock on");
                    self.now = until_ns;
                }
                ProbeAction::Finish(pass) => self.passes.push(pass),
                ProbeAction::Idle => return probe.take_findings(),
            }
        }
        panic!("the engine must come to rest");
    }
}

fn next_echo(probe: &mut Probe, now: u64) -> (Target, u16) {
    loop {
        match probe.poll(now) {
            ProbeAction::Begin { .. } => {}
            ProbeAction::SendEcho { target, sequence } => return (target, sequence),
            other => panic!("expected an echo, not {other:?}"),
        }
    }
}

#[test]
fn named_hosts_come_first_once_each_and_never_this_machine() {
    let mut lan = small_lan();
    lan.local.insert(v4(10, 0, 0, 3));
    lan.named = [
        on("eth0", v4(10, 0, 0, 3)),
        on("eth0", v4(10, 0, 0, 5)),
        on("eth0", v4(10, 0, 0, 6)),
    ]
    .into();
    let addrs: Vec<IpAddr> = lan.targets(256).iter().map(|t| t.addr).collect();
    assert_eq!(
        addrs,
        [
            v4(10, 0, 0, 5),
            v4(10, 0, 0, 6),
            v4(10, 0, 0, 1),
            v4(10, 0, 0, 2),
            v4(10, 0, 0, 4),
        ]
    );
}

#[test]
fn a_sweep_skips_the_network_and_broadcast_addresses_a_small_prefix_lacks() {
    let swept = |prefix| {
        survey(&[attached("eth0", v4(10, 0, 0, 0), prefix)], &[])
            .targets(256)
            .iter()
            .map(|target| target.addr)
            .collect::<Vec<_>>()
    };
    let hosts = |last| (1..=last).map(|d| v4(10, 0, 0, d)).collect::<Vec<_>>();
    assert_eq!(swept(29), hosts(6));
    assert_eq!(swept(30), hosts(2));
    assert_eq!(swept(31), [v4(10, 0, 0, 0), v4(10, 0, 0, 1)]);
    assert_eq!(swept(32), [v4(10, 0, 0, 0)]);
}

#[test]
fn a_subnet_is_swept_from_wherever_in_it_the_attachment_is_named() {
    let named_by_host = survey(&[attached("eth0", v4(10, 0, 0, 5), 29)], &[]);
    assert_eq!(named_by_host.targets(256), small_lan().targets(256));
}

#[test]
fn how_large_a_subnet_is_swept_is_what_the_postures_differ_in() {
    let lan = |prefix| survey(&[attached("eth0", v4(10, 0, 0, 0), prefix)], &[]);
    let polite = ProbeProfile::POLITE.sweep_host_cap;
    let thorough = ProbeProfile::THOROUGH.sweep_host_cap;
    assert_eq!(lan(24).targets(polite).len(), 254);
    assert!(lan(23).targets(polite).is_empty());
    assert_eq!(lan(24).targets(254).len(), 254);
    assert!(lan(24).targets(253).is_empty());
    assert_eq!(lan(22).targets(thorough).len(), 1022);
    assert!(lan(21).targets(thorough).is_empty());
    assert!(lan(1).targets(thorough).is_empty());
}

#[test]
fn an_impossible_prefix_names_no_network() {
    for (network, prefix) in [
        (v4(0, 0, 0, 0), 33),
        (v4(10, 0, 0, 1), 255),
        (v4(10, 0, 0, 1), 0),
        (v6(1), 129),
        (v6(1), 0),
    ] {
        let odd = survey(
            &[attached("eth0", network, prefix)],
            &[on("eth0", v4(10, 0, 0, 1)), on("eth0", v6(1))],
        );
        assert!(
            odd.targets(ProbeProfile::THOROUGH.sweep_host_cap)
                .is_empty(),
            "{network}/{prefix}"
        );
    }
}

#[test]
fn a_peer_cannot_point_a_probe_off_the_attached_links() {
    let attachments = [
        attached("eth0", v4(192, 168, 1, 0), 24),
        attached("eth0", v6(0), 64),
    ];
    let elsewhere = [
        v4(8, 8, 8, 8),
        v4(192, 168, 2, 1),
        IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0, 0, 0, 0, 0, 0x1111)),
        // Everyone, or no one, on the link it is attached to.
        v4(192, 168, 1, 255),
        v4(192, 168, 1, 0),
        IpAddr::V4(Ipv4Addr::BROADCAST),
        v4(224, 0, 0, 251),
        v4(127, 0, 0, 1),
        v4(0, 0, 0, 0),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        IpAddr::V6(Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0xfb)),
        link_local(1),
    ]
    .map(|addr| on("eth0", addr));
    assert_eq!(survey(&attachments, &elsewhere).targets(0), []);
    // A route can put a whole class of address on a link that has no hosts.
    let classes = [
        attached("eth0", v4(224, 0, 0, 0), 4),
        attached("eth0", v4(127, 0, 0, 0), 8),
        attached(
            "eth0",
            IpAddr::V6(Ipv6Addr::new(0xff00, 0, 0, 0, 0, 0, 0, 0)),
            8,
        ),
        attached("eth0", IpAddr::V6(Ipv6Addr::LOCALHOST), 128),
    ];
    assert_eq!(survey(&classes, &elsewhere).targets(0), []);
    let here = [on("eth0", v4(192, 168, 1, 9)), on("eth0", v6(9))];
    assert_eq!(survey(&attachments, &here).targets(0), here);
}

#[test]
fn a_link_local_host_is_probed_on_each_link_that_named_it() {
    let both = [
        attached("eth0", link_local(0), 64),
        attached("wlan0", link_local(0), 64),
    ];
    let named = [on("eth0", link_local(1)), on("wlan0", link_local(1))];
    assert_eq!(survey(&both, &named).targets(0), named);
    assert_eq!(survey(&both, &named[1..]).targets(0), named[1..]);
    assert_eq!(survey(&both[..1], &named).targets(0), named[..1]);
}

#[test]
fn a_routable_host_two_links_reach_is_probed_once_over_the_narrower_network() {
    let same = [
        attached("eth0", v4(192, 168, 1, 0), 24),
        attached("wlan0", v4(192, 168, 1, 0), 24),
    ];
    let named = [
        on("eth0", v4(192, 168, 1, 9)),
        on("wlan0", v4(192, 168, 1, 9)),
    ];
    assert_eq!(survey(&same, &named).targets(0), named[..1]);
    assert_eq!(survey(&same, &[]).targets(256).len(), 254);
    let narrower = [
        attached("eth0", v4(192, 168, 0, 0), 16),
        attached("wlan0", v4(192, 168, 1, 0), 24),
    ];
    assert_eq!(survey(&narrower, &named).targets(0), named[1..]);
}

#[test]
fn hosts_a_peer_names_cannot_crowd_out_the_sweep() {
    let named: Vec<Target> = (1..=6000).map(|host| on("eth0", v6(host))).collect();
    let crowded = survey(
        &[
            attached("eth0", v6(0), 64),
            attached("eth0", v4(192, 168, 1, 0), 24),
        ],
        &named,
    );
    let targets = crowded.targets(256);
    assert_eq!(targets.len(), MAX_NAMED_TARGETS + 254);
    assert!(targets[MAX_NAMED_TARGETS..]
        .iter()
        .all(|t| t.addr.is_ipv4()));
}

#[test]
fn the_target_set_is_capped() {
    let many: Vec<Attachment> = (0..40)
        .map(|third| attached("eth0", v4(10, 0, third, 0), 24))
        .collect();
    assert_eq!(survey(&many, &[]).targets(256).len(), MAX_PROBE_TARGETS);
}

#[test]
fn a_pass_covers_every_host_once_and_then_rests() {
    let lan = small_lan();
    let mut probe = Probe::new();
    let mut net = Net::with(&[v4(10, 0, 0, 2), v4(10, 0, 0, 5)]);
    probe.brief(ProbeProfile::POLITE, lan.clone());
    let findings = net.settle(&mut probe);
    assert_eq!(net.passes, [Pass { live: 2, silent: 4 }]);
    let mut asked: Vec<IpAddr> = net.echoed.iter().map(|(_, addr)| *addr).collect();
    asked.sort_unstable();
    assert_eq!(asked, (1..=6).map(|d| v4(10, 0, 0, d)).collect::<Vec<_>>());
    assert_eq!(
        findings
            .iter()
            .filter(|found| matches!(found, Finding::Silent { .. }))
            .count(),
        4
    );
    assert_eq!(net.connected.len(), 2 * WELL_KNOWN_PORTS.len());

    // A read that finds the same hosts asks nothing of them again.
    let rested_from = net.now;
    let sent = net.echoed.len();
    while net.now + 5 * NANOS_PER_SEC_U64 < rested_from + REPROBE_NS {
        net.now += 5 * NANOS_PER_SEC_U64;
        probe.brief(ProbeProfile::POLITE, lan.clone());
        assert_eq!(probe.poll(net.now), ProbeAction::Idle);
    }
    net.now = rested_from + REPROBE_NS;
    assert_eq!(probe.poll(net.now), ProbeAction::Begin { hosts: 6 });
    net.settle(&mut probe);
    assert_eq!(net.passes.len(), 2);
    assert_eq!(net.echoed.len(), 2 * sent);
}

#[test]
fn a_host_that_appears_is_probed_at_once_and_alone() {
    let mut probe = Probe::new();
    let mut net = Net::with(&[]);
    probe.brief(ProbeProfile::POLITE, only(&[v4(10, 0, 0, 1)]));
    net.settle(&mut probe);
    net.echoed.clear();
    probe.brief(
        ProbeProfile::POLITE,
        only(&[v4(10, 0, 0, 1), v4(10, 0, 0, 2)]),
    );
    assert_eq!(probe.poll(net.now), ProbeAction::Begin { hosts: 1 });
    net.settle(&mut probe);
    let asked: Vec<IpAddr> = net.echoed.iter().map(|(_, addr)| *addr).collect();
    assert_eq!(asked, [v4(10, 0, 0, 2)]);
}

/// Every probe, echo or connect, is paced by one rate: over any window no more
/// leave than its burst and that window's worth of tokens.
#[test]
fn echoes_and_connects_are_paced_together() {
    for profile in [ProbeProfile::POLITE, ProbeProfile::THOROUGH] {
        let up: Vec<IpAddr> = (1..=60).map(|d| v4(10, 0, 0, d)).collect();
        let mut probe = Probe::new();
        let mut net = Net::with(&up);
        probe.brief(
            profile,
            survey(&[attached("eth0", v4(10, 0, 0, 0), 24)], &[]),
        );
        net.settle(&mut probe);
        assert_eq!(net.connected.len(), up.len() * WELL_KNOWN_PORTS.len());
        let mut sent: Vec<u64> = net
            .echoed
            .iter()
            .map(|(at, _)| *at)
            .chain(net.connected.iter().map(|(at, _, _)| *at))
            .collect();
        sent.sort_unstable();
        for (first, &from) in sent.iter().enumerate() {
            let within = sent[first..].partition_point(|&at| at < from + NANOS_PER_SEC_U64);
            let allowed = usize::try_from(profile.rate + profile.burst).expect("a small rate");
            assert!(within <= allowed, "{within} probes left in one second");
        }
        // And the rate is what bounds a pass, not a wait for each answer.
        let took = net.now - START;
        let tokens = u64::try_from(sent.len()).expect("a small count");
        assert!(took <= tokens * NANOS_PER_SEC_U64 / u64::from(profile.rate) + ANSWER_WAIT_NS);
    }
}

#[test]
fn no_more_is_in_flight_than_the_profile_allows() {
    for profile in [ProbeProfile::POLITE, ProbeProfile::THOROUGH] {
        let mut probe = Probe::new();
        probe.brief(
            profile,
            survey(&[attached("eth0", v4(10, 0, 0, 0), 24)], &[]),
        );
        let (mut now, mut most_echoes, mut most_connects) = (START, 0, 0);
        loop {
            match probe.poll(now) {
                // Every host answers its echo; no connect is ever answered.
                ProbeAction::SendEcho { target, sequence } => {
                    most_echoes = most_echoes.max(probe.echoes_in_flight());
                    if target.addr != v4(10, 0, 0, 1) {
                        probe.answer_echo(sequence, target.addr, EchoOutcome::Reply, None);
                    }
                }
                ProbeAction::OpenConnect { .. } => {
                    most_connects = most_connects.max(probe.connects_in_flight());
                }
                ProbeAction::Wait { until_ns } => now = until_ns,
                ProbeAction::Idle => break,
                _ => {}
            }
        }
        assert!(most_connects <= profile.connects);
        assert!(most_echoes <= profile.echoes_outstanding());
    }
    // A subnet of silent hosts fills the echoes' own bound.
    let mut probe = Probe::new();
    probe.brief(
        ProbeProfile::THOROUGH,
        survey(&[attached("eth0", v4(10, 0, 0, 0), 22)], &[]),
    );
    let (mut now, mut most) = (START, 0);
    loop {
        match probe.poll(now) {
            ProbeAction::Wait { until_ns } => now = until_ns,
            ProbeAction::Idle => break,
            _ => most = most.max(probe.echoes_in_flight()),
        }
    }
    let bound = ProbeProfile::THOROUGH.echoes_outstanding();
    assert!(most <= bound && most > bound / 2, "{most} of {bound}");
}

#[test]
fn a_host_that_answers_has_each_port_checked_in_turn_with_the_others() {
    let (one, two) = (v4(10, 0, 0, 1), v4(10, 0, 0, 2));
    let mut probe = Probe::new();
    let mut net = Net::with(&[one, two]);
    net.open = [(one, 22), (two, 9100), (one, 445)].into();
    probe.brief(ProbeProfile::POLITE, only(&[one, two]));
    let mut reach = Reachability::default();
    for finding in net.settle(&mut probe) {
        reach.record(finding);
    }
    assert_eq!(
        reach.of(None, &[one]),
        Some(HostReach {
            live: true,
            reply_hop_limit: Some(64),
            open_ports: vec![22, 445],
        })
    );
    assert_eq!(reach.of(None, &[two]).expect("probed").open_ports, [9100]);
    let checked: Vec<IpAddr> = net.connected.iter().map(|(_, addr, _)| *addr).collect();
    assert_eq!(checked[..4], [one, two, one, two], "no host takes a run");
}

#[test]
fn a_reply_from_another_host_neither_counts_nor_spends_the_probe() {
    let host = v4(10, 0, 0, 1);
    let mut probe = Probe::new();
    probe.brief(ProbeProfile::POLITE, only(&[host]));
    let (target, sequence) = next_echo(&mut probe, START);
    assert!(!probe.answer_echo(sequence, v4(10, 0, 0, 9), EchoOutcome::Reply, Some(64)));
    assert!(!probe.answer_echo(sequence.wrapping_add(1), host, EchoOutcome::Reply, Some(64)));
    assert_eq!(probe.take_findings(), []);
    assert!(probe.answer_echo(sequence, host, EchoOutcome::Reply, Some(64)));
    assert_eq!(
        probe.take_findings(),
        [Finding::Answered {
            target,
            hop_limit: Some(64)
        }]
    );
    assert!(
        !probe.answer_echo(sequence, host, EchoOutcome::Reply, Some(1)),
        "an echo is answered once"
    );
}

/// A host's own refusal of the echo proves it is there; its hop limit is no
/// reply's.
#[test]
fn a_refusal_from_the_host_itself_shows_it_up() {
    let host = v4(10, 0, 0, 1);
    let mut probe = Probe::new();
    probe.brief(ProbeProfile::POLITE, only(&[host]));
    let (target, sequence) = next_echo(&mut probe, START);
    assert!(probe.answer_echo(
        sequence,
        host,
        EchoOutcome::Unreachable { code: 13 },
        Some(64)
    ));
    assert_eq!(
        probe.take_findings(),
        [Finding::Answered {
            target,
            hop_limit: None
        }]
    );
}

#[test]
fn a_host_that_had_answered_is_asked_twice_before_it_is_called_silent() {
    let host = v4(10, 0, 0, 1);
    let target = on("eth0", host);
    let mut probe = Probe::new();
    let mut net = Net::with(&[host]);
    probe.brief(ProbeProfile::POLITE, only(&[host]));
    net.settle(&mut probe);
    assert_eq!(net.echoed.len(), 1);

    net.up.clear();
    net.now += REPROBE_NS;
    assert_eq!(net.settle(&mut probe), [Finding::Silent { target }]);
    assert_eq!(net.echoed.len(), 3, "one lost packet is not silence");
    net.now += REPROBE_NS;
    assert_eq!(net.settle(&mut probe), [Finding::Silent { target }]);
    assert_eq!(net.echoed.len(), 4, "a silent host is asked once");
}

#[test]
fn a_probe_the_stack_would_not_send_says_nothing_of_its_host_and_is_retried() {
    let (host, other) = (v4(10, 0, 0, 1), v4(10, 0, 0, 2));
    let mut probe = Probe::new();
    probe.brief(ProbeProfile::POLITE, only(&[host, other]));
    let (_, sequence) = next_echo(&mut probe, START);
    probe.fail_echo(sequence);
    let mut net = Net::with(&[host, other]);
    let found = net.settle(&mut probe);
    assert!(found
        .iter()
        .all(|finding| !matches!(finding, Finding::Silent { .. })));
    assert_eq!(net.echoed, [(START, other)]);

    net.now += RETRY_NS - 1;
    assert_eq!(probe.poll(net.now), ProbeAction::Idle);
    net.now += 1;
    net.settle(&mut probe);
    assert_eq!(net.echoed.last().map(|(_, addr)| *addr), Some(host));
    assert_eq!(net.echoed.len(), 2);
}

#[test]
fn a_connect_with_no_answer_is_closed_and_its_port_is_not_open() {
    let host = v4(10, 0, 0, 1);
    let target = on("eth0", host);
    let mut probe = Probe::new();
    probe.brief(ProbeProfile::POLITE, only(&[host]));
    let (_, sequence) = next_echo(&mut probe, START);
    probe.answer_echo(sequence, host, EchoOutcome::Reply, None);
    let ProbeAction::OpenConnect { port, token, .. } = probe.poll(START) else {
        panic!("a host that answered has its ports checked");
    };
    probe.take_findings();
    let ProbeAction::CloseConnect { token: closed } = probe.poll(START + ANSWER_WAIT_NS) else {
        panic!("a connect out of time is closed");
    };
    assert_eq!(closed, token);
    assert_eq!(
        probe.take_findings(),
        [Finding::Port {
            target,
            port,
            open: false
        }]
    );
    assert!(!probe.answer_connect(token, true), "its verdict is in");
}

#[test]
fn a_connect_that_could_not_be_opened_says_nothing_of_its_port() {
    let host = v4(10, 0, 0, 1);
    let mut probe = Probe::new();
    probe.brief(ProbeProfile::POLITE, only(&[host]));
    let (_, sequence) = next_echo(&mut probe, START);
    probe.answer_echo(sequence, host, EchoOutcome::Reply, None);
    probe.take_findings();
    let ProbeAction::OpenConnect { token, .. } = probe.poll(START) else {
        panic!("a host that answered has its ports checked");
    };
    probe.fail_connect(token);
    assert_eq!(probe.connects_in_flight(), 0);
    assert_eq!(probe.take_findings(), []);
}

#[test]
fn a_pause_sends_nothing_more_and_closes_what_is_open() {
    let hosts = [v4(10, 0, 0, 1), v4(10, 0, 0, 2), v4(10, 0, 0, 3)];
    let mut probe = Probe::new();
    probe.brief(ProbeProfile::POLITE, only(&hosts));
    // One host already found silent, one awaited, one with a port under check.
    next_echo(&mut probe, START);
    let later = START + ANSWER_WAIT_NS / 2;
    let (up, sequence) = next_echo(&mut probe, later);
    next_echo(&mut probe, later);
    probe.answer_echo(sequence, up.addr, EchoOutcome::Reply, None);
    let paused = START + ANSWER_WAIT_NS;
    let ProbeAction::OpenConnect { token, .. } = probe.poll(paused) else {
        panic!("with every host asked, ports are checked");
    };

    probe.pause();
    assert_eq!(probe.poll(paused), ProbeAction::CloseConnect { token });
    assert_eq!(
        probe.poll(paused),
        ProbeAction::Finish(Pass { live: 1, silent: 1 })
    );
    for now in [paused, paused + ANSWER_WAIT_NS, paused + 2 * REPROBE_NS] {
        assert_eq!(probe.poll(now), ProbeAction::Idle);
    }

    probe.brief(ProbeProfile::POLITE, only(&hosts));
    assert_eq!(
        probe.poll(paused),
        ProbeAction::Begin { hosts: 2 },
        "only what the pause cut short is asked again"
    );
}

#[test]
fn a_pause_keeps_the_rest_of_a_finished_pass() {
    let lan = small_lan();
    let mut probe = Probe::new();
    let mut net = Net::with(&[]);
    probe.brief(ProbeProfile::POLITE, lan.clone());
    net.settle(&mut probe);
    probe.pause();
    probe.brief(ProbeProfile::POLITE, lan);
    assert_eq!(
        probe.poll(net.now),
        ProbeAction::Idle,
        "closing and reopening the window asks nothing again"
    );
}

#[test]
fn a_changed_posture_probes_everyone_again_without_a_fresh_burst() {
    let lan = survey(&[attached("eth0", v4(10, 0, 0, 0), 24)], &[]);
    let mut probe = Probe::new();
    probe.brief(ProbeProfile::POLITE, lan.clone());
    let burst = |probe: &mut Probe| {
        let mut sent = 0;
        loop {
            match probe.poll(START) {
                ProbeAction::Begin { hosts } => assert_eq!(hosts, 254),
                ProbeAction::SendEcho { .. } => sent += 1,
                _ => return sent,
            }
        }
    };
    assert_eq!(burst(&mut probe), ProbeProfile::POLITE.burst);
    // The pass under way takes the change on; its hosts are all due.
    probe.brief(ProbeProfile::THOROUGH, lan);
    assert_eq!(burst(&mut probe), 0, "the bucket was already spent");
    let mut net = Net::with(&[]);
    net.settle(&mut probe);
    assert_eq!(net.echoed.len(), 254);
}

#[test]
fn a_host_that_left_is_neither_awaited_nor_reported() {
    let (stays, goes) = (v4(10, 0, 0, 2), v4(10, 0, 0, 1));
    let mut probe = Probe::new();
    probe.brief(ProbeProfile::POLITE, only(&[goes, stays]));
    let (first, answered) = next_echo(&mut probe, START);
    assert_eq!(first.addr, goes);
    let (_, awaited) = next_echo(&mut probe, START);
    probe.answer_echo(answered, goes, EchoOutcome::Reply, None);
    let ProbeAction::OpenConnect { token, .. } = probe.poll(START) else {
        panic!("a host that answered has its ports checked");
    };
    probe.take_findings();

    probe.brief(ProbeProfile::POLITE, only(&[stays]));
    assert_eq!(probe.poll(START), ProbeAction::CloseConnect { token });
    assert_eq!(probe.connects_in_flight(), 0);
    assert!(probe.answer_echo(awaited, stays, EchoOutcome::Reply, None));
    let mut net = Net::with(&[]);
    net.settle(&mut probe);
    assert!(net.connected.iter().all(|(_, addr, _)| *addr == stays));
    assert!(
        net.echoed.is_empty(),
        "the host that stayed is not asked again"
    );
}

#[test]
fn a_host_is_up_if_any_of_its_addresses_answered() {
    let (dead, alive) = (on("eth0", v4(10, 0, 0, 1)), on("eth0", v6(1)));
    let mut reach = Reachability::default();
    assert!(reach.record(Finding::Silent { target: dead }));
    assert!(!reach.record(Finding::Silent { target: dead }), "no news");
    assert!(reach.record(Finding::Answered {
        target: alive,
        hop_limit: Some(64)
    }));
    assert!(reach.record(Finding::Port {
        target: alive,
        port: 445,
        open: true
    }));
    assert!(reach.record(Finding::Port {
        target: alive,
        port: 22,
        open: true
    }));
    let host = reach
        .of(None, &[dead.addr, alive.addr])
        .expect("both probed");
    assert!(host.live);
    assert_eq!(host.open_ports, [22, 445]);
    assert!(!reach.of(None, &[dead.addr]).expect("probed").live);
    assert_eq!(reach.of(None, &[v4(10, 0, 0, 7)]), None);

    // A port that shut, and a host that went, say so.
    assert!(reach.record(Finding::Port {
        target: alive,
        port: 445,
        open: false
    }));
    assert_eq!(
        reach.of(None, &[alive.addr]).expect("probed").open_ports,
        [22]
    );
    assert!(reach.record(Finding::Silent { target: alive }));
    assert_eq!(reach.of(None, &[alive.addr]), Some(HostReach::default()));
}

#[test]
fn a_link_local_address_is_judged_on_its_own_link_and_a_routable_one_on_every() {
    let mut reach = Reachability::default();
    reach.record(Finding::Silent {
        target: on("eth0", link_local(1)),
    });
    reach.record(Finding::Answered {
        target: on("wlan0", link_local(1)),
        hop_limit: None,
    });
    let live = |reach: &Reachability, link: &str, addr| {
        let link = on(link, addr).interface;
        reach.of(Some(link), &[addr]).map(|host| host.live)
    };
    assert_eq!(live(&reach, "eth0", link_local(1)), Some(false));
    assert_eq!(live(&reach, "wlan0", link_local(1)), Some(true));
    assert_eq!(
        reach.answered().collect::<Vec<_>>(),
        [on("wlan0", link_local(1))]
    );
    assert!(reach.has_answered(on("wlan0", link_local(1))));
    assert!(
        !reach.has_answered(on("eth0", link_local(1))),
        "it was silent"
    );

    reach.record(Finding::Answered {
        target: on("wlan0", v4(10, 0, 0, 1)),
        hop_limit: None,
    });
    assert_eq!(live(&reach, "eth0", v4(10, 0, 0, 1)), Some(true));
}

#[test]
fn what_was_found_over_a_link_goes_with_it() {
    let mut reach = Reachability::default();
    for target in [on("eth0", v4(10, 0, 0, 1)), on("wlan0", v4(10, 9, 0, 1))] {
        reach.record(Finding::Answered {
            target,
            hop_limit: None,
        });
    }
    reach.forget_unreached(&small_lan());
    assert_eq!(
        reach.answered().collect::<Vec<_>>(),
        [on("eth0", v4(10, 0, 0, 1))]
    );
}

#[test]
fn one_turn_is_out_at_a_time_and_a_fresh_brief_comes_first() {
    let mut turns = Turns::default();
    assert_eq!(turns.next(), None, "nothing to probe until it is briefed");
    turns.brief_moved();
    assert_eq!(turns.next(), Some(Turn::Briefed));
    turns.asked();
    assert_eq!(turns.next(), None);
    turns.answered(true);
    assert_eq!(turns.next(), Some(Turn::CarryingOn));
    turns.asked();
    // A posture chosen while a turn is out waits for it, and then goes first.
    turns.brief_moved();
    assert_eq!(turns.next(), None);
    turns.answered(true);
    assert_eq!(turns.next(), Some(Turn::Briefed));
    turns.asked();
    turns.answered(false);
    assert_eq!(turns.next(), None, "a prober at rest is left to it");
}

#[test]
fn a_prober_refused_for_good_is_asked_nothing_more() {
    let mut turns = Turns::default();
    turns.brief_moved();
    turns.refused();
    assert_eq!(turns.next(), None);
}
