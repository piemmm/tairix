//! Deterministic fuzz harness for the active reachability prober.
//!
//! What it probes is named by peers, and what comes back is whatever the
//! network sends, so an arbitrary survey and an arbitrary stream of answers
//! must never make it misbehave. The invariants driven here:
//!
//! * no survey, brief, pause or answer panics it, whether or not it names a
//!   probe the engine issued;
//! * nothing off the attached links is ever probed, and nothing paused is;
//! * no more is in flight than the profile allows;
//! * a pass comes to rest in a bounded number of steps, with every connect it
//!   opened answered or closed.
//!
//! A plain `cargo test` runs the fixed smoke sweep; `cargo xtask fuzz` extends
//! the loop to a wall-clock budget.

use std::collections::BTreeSet;

use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use tairix_abi::net::EchoOutcome;
use tairix_abi::net_ipc::{ip_network, IF_NAME_LEN};
use tairix_fuzzseed::Prng;
use tairix_netmap::{
    Attachment, Finding, Probe, ProbeAction, ProbeProfile, Reachability, Survey, Target,
    MAX_PROBE_TARGETS,
};

const SMOKE_ITERATIONS: u64 = 2_000;

/// An address drawn from few enough that the sources collide on them: two
/// IPv4 networks, one routable IPv6 one, the link-local one, and anything.
fn address(rng: &mut Prng) -> IpAddr {
    let low = rng.next_u8();
    match rng.below(8) {
        0..=2 => IpAddr::V4(Ipv4Addr::new(10, 0, 0, low)),
        3 => IpAddr::V4(Ipv4Addr::new(10, 0, 1, low)),
        4 => IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 1, 0, 0, 0, low.into())),
        5 => IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, low.into())),
        6 => IpAddr::V4(Ipv4Addr::from(rng.next_u32())),
        _ => IpAddr::V6(Ipv6Addr::from(
            u128::from(rng.next_u64()) << 64 | u128::from(rng.next_u64()),
        )),
    }
}

fn interface(rng: &mut Prng) -> [u8; IF_NAME_LEN] {
    let mut name = [0u8; IF_NAME_LEN];
    name[..3].copy_from_slice(b"eth");
    name[3] = b'0' + rng.next_u8() % 3;
    name
}

fn survey(rng: &mut Prng) -> Survey {
    let attached = (0..rng.below(5))
        .map(|_| Attachment {
            interface: interface(rng),
            network: address(rng),
            prefix: if rng.below(4) == 0 {
                rng.next_u8()
            } else {
                22 + rng.next_u8() % 11
            },
        })
        .collect();
    let named = (0..rng.below(40))
        .map(|_| Target {
            addr: address(rng),
            interface: interface(rng),
        })
        .collect();
    Survey {
        local: (0..rng.below(4)).map(|_| address(rng)).collect(),
        attached,
        named,
    }
}

fn profile(rng: &mut Prng) -> ProbeProfile {
    match rng.below(4) {
        0 => ProbeProfile::POLITE,
        1 => ProbeProfile::THOROUGH,
        _ => ProbeProfile {
            rate: 1 + rng.next_u32() % 200,
            burst: 1 + rng.next_u32() % 32,
            connects: 1 + rng.below(12),
            sweep_host_cap: rng.next_u32() % 1500,
        },
    }
}

fn outcome(rng: &mut Prng) -> EchoOutcome {
    match rng.below(5) {
        0 | 1 => EchoOutcome::Reply,
        2 => EchoOutcome::HopLimitExceeded,
        3 => EchoOutcome::Unreachable {
            code: rng.next_u8(),
        },
        _ => EchoOutcome::PacketTooBig {
            mtu: rng.next_u32(),
        },
    }
}

/// Whether `target` could be a host on one of `survey`'s own links, said without the
/// engine's own rule.
fn on_an_attached_link(survey: &Survey, target: Target) -> bool {
    !survey.local.contains(&target.addr)
        && !target.addr.is_multicast()
        && survey.attached.iter().any(|network| {
            network.interface == target.interface
                && network.network.is_ipv4() == target.addr.is_ipv4()
                && ip_network(network.network, network.prefix)
                    == ip_network(target.addr, network.prefix)
        })
}

/// One engine and everything the harness holds it to.
struct Driven {
    probe: Probe,
    /// What it was last briefed with, `None` while paused.
    profile: Option<ProbeProfile>,
    survey: Survey,
    /// The most echoes any profile it was given allows.
    most_echoes: usize,
    /// The connects it opened that were neither answered nor closed.
    open: BTreeSet<u64>,
    reach: Reachability,
}

impl Driven {
    fn new(rng: &mut Prng) -> Self {
        let mut driven = Self {
            probe: Probe::new(),
            profile: None,
            survey: survey(rng),
            most_echoes: 0,
            open: BTreeSet::new(),
            reach: Reachability::default(),
        };
        driven.brief(rng);
        driven
    }

    fn brief(&mut self, rng: &mut Prng) {
        let profile = profile(rng);
        if rng.below(2) == 0 {
            self.survey = survey(rng);
        }
        assert!(self.survey.targets(profile.sweep_host_cap).len() <= MAX_PROBE_TARGETS);
        self.most_echoes = self.most_echoes.max(profile.echoes_outstanding());
        self.probe.brief(profile, self.survey.clone());
        self.profile = Some(profile);
    }

    fn disturb(&mut self, rng: &mut Prng) {
        if rng.below(3) == 0 {
            self.probe.pause();
            self.profile = None;
        } else {
            self.brief(rng);
        }
    }

    fn stray_answers(&mut self, rng: &mut Prng) {
        if rng.below(8) == 0 {
            let hop = (rng.below(2) == 0).then(|| rng.next_u8());
            self.probe
                .answer_echo(rng.next_u16(), address(rng), outcome(rng), hop);
        }
        if rng.below(8) == 0 {
            let token = rng.next_u64() % 256;
            if self.probe.answer_connect(token, rng.below(2) == 0) {
                assert!(self.open.remove(&token), "a verdict for no open connect");
            }
        }
    }

    fn take_findings(&mut self) {
        for finding in self.probe.take_findings() {
            let (Finding::Answered { target, .. }
            | Finding::Silent { target }
            | Finding::Port { target, .. }) = finding;
            self.reach.record(finding);
            assert!(self
                .reach
                .of(Some(target.interface), &[target.addr])
                .is_some());
        }
    }

    /// Run to rest from `now`, feeding each action an arbitrary answer.
    fn settle(&mut self, rng: &mut Prng, mut now: u64) -> u64 {
        let mut disturbances = rng.below(5);
        for _ in 0..500_000 {
            self.stray_answers(rng);
            let action = self.probe.poll(now);
            self.take_findings();
            match action {
                ProbeAction::Begin { hosts } => {
                    assert!((1..=MAX_PROBE_TARGETS).contains(&hosts));
                    assert!(self.profile.is_some(), "paused");
                }
                ProbeAction::SendEcho { target, sequence } => {
                    self.may_probe(target);
                    assert!(self.probe.echoes_in_flight() <= self.most_echoes);
                    self.settle_echo(rng, target, sequence);
                }
                ProbeAction::OpenConnect { target, token, .. } => {
                    let profile = self.may_probe(target);
                    assert!(self.probe.connects_in_flight() <= profile.connects);
                    match rng.below(4) {
                        0 | 1 => assert!(self.probe.answer_connect(token, rng.below(2) == 0)),
                        2 => self.probe.fail_connect(token),
                        _ => assert!(self.open.insert(token), "a token names one connect"),
                    }
                }
                ProbeAction::CloseConnect { token } => {
                    assert!(self.open.remove(&token), "only an open connect is closed");
                }
                ProbeAction::Wait { until_ns } => {
                    assert!(until_ns > now, "a wait must move the clock on");
                    now = until_ns.saturating_add(u64::from(rng.next_u32() % 4));
                    if disturbances > 0 && rng.below(64) == 0 {
                        disturbances -= 1;
                        self.disturb(rng);
                    }
                }
                ProbeAction::Finish(_) => {}
                ProbeAction::Idle => {
                    assert!(self.open.is_empty(), "a connect was left open");
                    assert_eq!(self.probe.connects_in_flight(), 0);
                    assert_eq!(self.probe.echoes_in_flight(), 0);
                    return now;
                }
            }
        }
        panic!("the prober must come to rest");
    }

    /// The profile `target` is probed as, which it must be on an attached link
    /// for.
    fn may_probe(&self, target: Target) -> ProbeProfile {
        assert!(on_an_attached_link(&self.survey, target), "{target:?}");
        self.profile.expect("nothing is probed while paused")
    }

    fn settle_echo(&mut self, rng: &mut Prng, target: Target, sequence: u16) {
        match rng.below(4) {
            0 | 1 => {
                let source = if rng.below(4) == 0 {
                    address(rng)
                } else {
                    target.addr
                };
                let hop = (rng.below(2) == 0).then(|| rng.next_u8());
                let took = self.probe.answer_echo(sequence, source, outcome(rng), hop);
                assert_eq!(took, source == target.addr);
            }
            2 => self.probe.fail_echo(sequence),
            _ => {}
        }
    }
}

#[test]
fn an_arbitrary_network_never_breaks_the_prober() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "an_arbitrary_network_never_breaks_the_prober",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut iteration: u64 = 0;
    loop {
        let mut driven = Driven::new(&mut rng);
        let mut now = u64::from(rng.next_u32());
        for _ in 0..=rng.below(3) {
            now = driven.settle(&mut rng, now);
            now += u64::from(rng.next_u32()) * 200;
            driven.disturb(&mut rng);
            driven.reach.forget_unreached(&driven.survey);
            assert!(driven
                .reach
                .answered()
                .all(|target| on_an_attached_link(&driven.survey, target)));
        }
        iteration += 1;
        if !tairix_fuzzseed::within_budget(deadline) && iteration >= SMOKE_ITERATIONS {
            break;
        }
    }
}
