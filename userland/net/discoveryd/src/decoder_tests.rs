//! Unit tests for the decoder worker, driven frame by frame exactly as its
//! serve loop drives it.

use super::Decoder;
use crate::wire::{
    Budgets, Edge, Form, FromDecoder, FromWsd, HostAddresses, Reported, ToDecoder, ToWsd,
    CACHE_KEY_LEN, GROUP_BURST, GROUP_RATE, GROUP_RESERVE, MAX_TO_DECODER, RNG_KEY_LEN, WSD_BURST,
    WSD_RATE,
};
use crate::wsd_fixtures;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use tairix_abi::discovery_ipc::{Answer, Change, Entry, ServiceTypeField, Transport};
use tairix_abi::net_ipc::IF_NAME_LEN;
use tairix_net::dns::{Name, RecordType};
use tairix_net::mdns::{Destination, MessageWriter, RData, Record, Section, Service, MAX_RENAMES};
use tairix_net::rate::BucketLevel;
use tairix_net::{IpAddr, Ipv4Addr};
use tairix_sandbox::proto::ProtoError;
use tairix_sandbox::session::{FrameOut, SessionService, SessionStep};

use tairix_abi::time::NANOS_PER_MILLI as MS;
use tairix_abi::time::NANOS_PER_SEC_U64 as SEC;

/// Collects every frame the decoder emits.
#[derive(Default)]
struct Collected {
    frames: Vec<Vec<u8>>,
}

impl FrameOut for Collected {
    fn frame(&mut self, payload: &[u8]) -> Result<(), ProtoError> {
        self.frames.push(payload.to_vec());
        Ok(())
    }
}

/// What one frame from the decoder said, owned.
#[derive(Debug, PartialEq)]
enum Said {
    Deadline(Option<u64>),
    Answer(u32, [u8; IF_NAME_LEN], Change, Vec<u8>),
    Held(u32, u32),
    Replayed(u32),
    Transmit([u8; IF_NAME_LEN], Destination),
    Linked([u8; IF_NAME_LEN], bool),
    Stopped(u32),
    WsdTransmit([u8; IF_NAME_LEN]),
    Fetch([u8; IF_NAME_LEN], u32, IpAddr, u16, Vec<u8>),
    Live([u8; IF_NAME_LEN], u32, u64, Vec<u8>),
    Conflicted([u8; IF_NAME_LEN], u32, u64),
    HostConflicted([u8; IF_NAME_LEN], u64),
    HostNamed([u8; IF_NAME_LEN], u64, Vec<u8>),
    Retired,
}

fn label_of(entry: &Entry<'_>) -> Vec<u8> {
    match entry {
        Entry::Answer {
            answer: Answer::Instance { label },
            ..
        } => label.to_vec(),
        Entry::Answer {
            answer: Answer::Address { address },
            ..
        } => alloc::format!("{address}").into_bytes(),
        Entry::Answer {
            answer: Answer::Service { port, .. },
            ..
        } => alloc::format!("port {port}").into_bytes(),
        Entry::Answer {
            answer: Answer::Computer { name, .. },
            ..
        } => name.as_bytes().to_vec(),
        _ => Vec::new(),
    }
}

impl Collected {
    fn said(&self) -> Vec<Said> {
        self.frames
            .iter()
            .map(
                |frame| match FromDecoder::decode(frame).expect("a frame the front believes") {
                    FromDecoder::Deadline(at) => Said::Deadline(at),
                    FromDecoder::Answer(entry) => {
                        let Entry::Answer {
                            request,
                            interface,
                            change,
                            ..
                        } = entry
                        else {
                            unreachable!("the wire admits answers only")
                        };
                        Said::Answer(request, interface, change, label_of(&entry))
                    }
                    FromDecoder::Held { token, entry } => {
                        let Entry::Answer { request, .. } = entry else {
                            unreachable!("the wire admits answers only")
                        };
                        Said::Held(token, request)
                    }
                    FromDecoder::Replayed { token } => Said::Replayed(token),
                    FromDecoder::Transmit { interface, to, .. } => Said::Transmit(interface, to),
                    FromDecoder::Linked { interface, up } => Said::Linked(interface, up),
                    FromDecoder::Stopped { question } => Said::Stopped(question),
                    FromDecoder::Wsd(FromWsd::Transmit { interface, .. }) => {
                        Said::WsdTransmit(interface)
                    }
                    FromDecoder::Wsd(FromWsd::Fetch(request)) => Said::Fetch(
                        request.interface,
                        request.fetch,
                        request.addr,
                        request.port,
                        request.path.as_bytes().to_vec(),
                    ),
                    FromDecoder::Publication {
                        interface,
                        publication,
                        claim,
                        reported,
                    } => match reported {
                        Reported::Live { label } => {
                            Said::Live(interface, publication, claim, label.to_vec())
                        }
                        Reported::Conflicted => Said::Conflicted(interface, publication, claim),
                    },
                    FromDecoder::HostConflicted { interface, claim } => {
                        Said::HostConflicted(interface, claim)
                    }
                    FromDecoder::HostNamed {
                        interface,
                        claim,
                        label,
                    } => Said::HostNamed(interface, claim, label.to_vec()),
                    FromDecoder::Retired => Said::Retired,
                },
            )
            .collect()
    }

    fn answers(&self) -> Vec<Said> {
        self.said()
            .into_iter()
            .filter(|said| matches!(said, Said::Answer(..)))
            .collect()
    }

    fn take(&mut self) -> Vec<Said> {
        let said = self.said();
        self.frames.clear();
        said
    }
}

fn iface(name: &[u8]) -> [u8; IF_NAME_LEN] {
    let mut out = [0u8; IF_NAME_LEN];
    out[..name.len()].copy_from_slice(name);
    out
}

fn frame(to: &ToDecoder<'_>) -> Vec<u8> {
    let mut out = vec![0u8; MAX_TO_DECODER];
    let len = to.encode(&mut out).expect("fits");
    out.truncate(len);
    out
}

fn configure() -> Vec<u8> {
    frame(&ToDecoder::Configure {
        cache_key: &[0x5A; CACHE_KEY_LEN],
        rng_key: &[0xA5; RNG_KEY_LEN],
    })
}

fn response(records: &[Record]) -> Vec<u8> {
    let mut out = vec![0u8; 1200];
    let mut writer = MessageWriter::new(&mut out, 0, true).expect("room for a header");
    for record in records {
        assert!(writer.push_record(Section::Answer, record));
    }
    let len = writer.finish();
    out.truncate(len);
    out
}

/// A multicast DNS response announcing `host` at `last` with a `ttl`.
fn announcement(host: &str, last: u8, ttl: u32) -> Vec<u8> {
    let mut record = Record::unique(
        Name::encode(host).expect("a host name"),
        RData::A(Ipv4Addr::new(10, 0, 0, last)),
    );
    record.ttl = ttl;
    response(&[record])
}

fn ipp_type() -> Name {
    Name::encode("_ipp._tcp.local").unwrap()
}

fn instance_of(label: &[u8], service: &str) -> Name {
    let (name, transport) = service.split_once('.').unwrap();
    Name::from_labels(&[label, name.as_bytes(), transport.as_bytes(), b"local"]).unwrap()
}

/// A browse answer: `_ipp._tcp.local PTR <label>.<service>.local`.
fn pointer(label: &[u8], service: &str) -> Record {
    Record::shared(ipp_type(), RData::Ptr(instance_of(label, service)))
}

fn datagram(now: u64, interface: &[u8], payload: &[u8]) -> Vec<u8> {
    frame(&ToDecoder::Datagram {
        now,
        interface: iface(interface),
        source: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 9)),
        port: 5353,
        to_group: true,
        payload,
    })
}

/// Both of an interface's send budgets full at `now`.
fn full(now: u64) -> Budgets {
    Budgets {
        group: BucketLevel {
            scaled: u64::from(GROUP_BURST) * SEC,
            at: now,
        },
        wsd: BucketLevel {
            scaled: u64::from(WSD_BURST) * SEC,
            at: now,
        },
    }
}

fn link(now: u64, interface: &[u8], up: bool) -> Vec<u8> {
    let edge = if up { Edge::Up(full(now)) } else { Edge::Down };
    frame(&ToDecoder::Link {
        now,
        interface: iface(interface),
        edge,
    })
}

fn ask(now: u64, question: u32, form: Form, name: &Name) -> Vec<u8> {
    frame(&ToDecoder::Ask {
        now,
        question,
        form,
        name: name.as_wire(),
    })
}

fn handled(decoder: &mut Decoder, request: &[u8], out: &mut Collected) -> SessionStep {
    decoder.handle(request, out)
}

fn configured() -> Decoder {
    let mut decoder = Decoder::new();
    assert_eq!(
        handled(&mut decoder, &configure(), &mut Collected::default()),
        SessionStep::Continue
    );
    decoder
}

/// A decoder running `eth0`.
fn linked() -> (Decoder, Collected) {
    let mut decoder = configured();
    let mut out = Collected::default();
    assert_eq!(
        handled(&mut decoder, &link(0, b"eth0", true), &mut out),
        SessionStep::Continue
    );
    assert_eq!(out.take()[0], Said::Linked(iface(b"eth0"), true));
    (decoder, out)
}

#[test]
fn nothing_but_configuration_is_accepted_first() {
    let mut out = Collected::default();
    for first in [
        datagram(SEC, b"eth0", &announcement("printer.local", 5, 120)),
        frame(&ToDecoder::Tick { now: SEC }),
        link(0, b"eth0", true),
    ] {
        let mut decoder = Decoder::new();
        assert_eq!(
            handled(&mut decoder, &first, &mut out),
            SessionStep::Finished
        );
    }
    assert!(out.frames.is_empty());
}

#[test]
fn a_second_configuration_or_an_undecodable_frame_ends_the_session() {
    let mut out = Collected::default();
    assert_eq!(
        handled(&mut configured(), &configure(), &mut out),
        SessionStep::Finished
    );
    assert_eq!(
        handled(&mut configured(), b"\x7Fgarbage", &mut out),
        SessionStep::Finished
    );
}

#[test]
fn a_frame_the_front_would_never_send_ends_the_session() {
    let ipp = ipp_type();
    for (setup, violation) in [
        // A datagram for an interface it was never told of.
        (vec![], datagram(SEC, b"wlan0", b"x")),
        // A link told up twice, or down when it was never up.
        (vec![], link(0, b"eth0", true)),
        (vec![], link(0, b"wlan0", false)),
        // A question asked twice, or stopped when it was never asked.
        (
            vec![ask(0, 1, Form::Instance, &ipp)],
            ask(0, 1, Form::Instance, &ipp),
        ),
        (vec![], frame(&ToDecoder::Stop { question: 9 })),
    ] {
        let (mut decoder, mut out) = linked();
        for frame in setup {
            assert_eq!(
                handled(&mut decoder, &frame, &mut out),
                SessionStep::Continue
            );
        }
        assert_eq!(
            handled(&mut decoder, &violation, &mut out),
            SessionStep::Finished
        );
    }
}

#[test]
fn an_asked_question_is_sent_and_told_each_answer_as_the_front_names_it() {
    let (mut decoder, mut out) = linked();
    assert_eq!(
        handled(
            &mut decoder,
            &ask(0, 7, Form::Instance, &ipp_type()),
            &mut out
        ),
        SessionStep::Continue
    );
    // Nothing is held yet; the question is due within its first delay.
    assert!(out.answers().is_empty());
    handled(
        &mut decoder,
        &frame(&ToDecoder::Tick { now: SEC }),
        &mut out,
    );
    assert!(out
        .take()
        .contains(&Said::Transmit(iface(b"eth0"), Destination::Group)));

    let answer = response(&[pointer(b"Hall Printer", "_ipp._tcp")]);
    handled(&mut decoder, &datagram(2 * SEC, b"eth0", &answer), &mut out);
    assert_eq!(
        out.answers(),
        [Said::Answer(
            7,
            iface(b"eth0"),
            Change::Added,
            b"Hall Printer".to_vec()
        )]
    );
}

#[test]
fn a_browse_answer_naming_another_type_is_no_answer() {
    let (mut decoder, mut out) = linked();
    handled(
        &mut decoder,
        &ask(0, 1, Form::Instance, &ipp_type()),
        &mut out,
    );
    let foreign = response(&[pointer(b"Shell", "_ssh._tcp")]);
    handled(&mut decoder, &datagram(SEC, b"eth0", &foreign), &mut out);
    assert!(out.answers().is_empty());
}

#[test]
fn a_question_asked_after_the_segment_volunteered_starts_from_the_cache() {
    let (mut decoder, mut out) = linked();
    handled(
        &mut decoder,
        &datagram(SEC, b"eth0", &announcement("printer.local", 5, 120)),
        &mut out,
    );
    out.take();
    let host = Name::encode("printer.local").unwrap();
    handled(
        &mut decoder,
        &ask(2 * SEC, 3, Form::AddressV4, &host),
        &mut out,
    );
    assert_eq!(
        out.answers(),
        [Said::Answer(
            3,
            iface(b"eth0"),
            Change::Added,
            b"10.0.0.5".to_vec()
        )]
    );
}

#[test]
fn a_replay_sends_what_is_held_under_its_token_and_ends() {
    let (mut decoder, mut out) = linked();
    let target = Name::encode("printer.local").unwrap();
    let service = Record::unique(
        instance_of(b"Hall Printer", "_ipp._tcp"),
        RData::Srv(Service {
            priority: 0,
            weight: 0,
            port: 631,
            target,
        }),
    );
    let name = instance_of(b"Hall Printer", "_ipp._tcp");
    handled(&mut decoder, &ask(0, 4, Form::Service, &name), &mut out);
    handled(
        &mut decoder,
        &datagram(SEC, b"eth0", &response(&[service])),
        &mut out,
    );
    out.take();
    handled(
        &mut decoder,
        &frame(&ToDecoder::Replay {
            question: 4,
            token: 11,
        }),
        &mut out,
    );
    let said = out.take();
    assert_eq!(said[..2], [Said::Held(11, 4), Said::Replayed(11)]);
}

#[test]
fn a_stopped_question_is_told_nothing_more() {
    let (mut decoder, mut out) = linked();
    let host = Name::encode("printer.local").unwrap();
    handled(&mut decoder, &ask(0, 2, Form::AddressV4, &host), &mut out);
    out.take();
    handled(
        &mut decoder,
        &frame(&ToDecoder::Stop { question: 2 }),
        &mut out,
    );
    assert_eq!(out.take()[0], Said::Stopped(2), "the stop is acknowledged");
    handled(
        &mut decoder,
        &datagram(SEC, b"eth0", &announcement("printer.local", 5, 120)),
        &mut out,
    );
    assert!(out.answers().is_empty());
}

#[test]
fn a_stopped_id_asked_again_is_a_new_question() {
    let (mut decoder, mut out) = linked();
    let printer = Name::encode("printer.local").unwrap();
    let scanner = Name::encode("scanner.local").unwrap();
    handled(
        &mut decoder,
        &ask(0, 3, Form::AddressV4, &printer),
        &mut out,
    );
    handled(
        &mut decoder,
        &frame(&ToDecoder::Stop { question: 3 }),
        &mut out,
    );
    assert_eq!(
        handled(
            &mut decoder,
            &ask(0, 3, Form::AddressV4, &scanner),
            &mut out
        ),
        SessionStep::Continue
    );
    out.take();
    handled(
        &mut decoder,
        &datagram(SEC, b"eth0", &announcement("scanner.local", 7, 120)),
        &mut out,
    );
    assert_eq!(
        out.answers(),
        [Said::Answer(
            3,
            iface(b"eth0"),
            Change::Added,
            b"10.0.0.7".to_vec()
        )]
    );
}

#[test]
fn a_link_that_goes_down_takes_its_engine_and_one_that_comes_up_is_asked_everything() {
    let (mut decoder, mut out) = linked();
    let host = Name::encode("printer.local").unwrap();
    handled(&mut decoder, &ask(0, 5, Form::AddressV4, &host), &mut out);
    handled(
        &mut decoder,
        &datagram(SEC, b"eth0", &announcement("printer.local", 5, 120)),
        &mut out,
    );
    handled(&mut decoder, &link(2 * SEC, b"eth0", false), &mut out);
    assert!(out.take().contains(&Said::Linked(iface(b"eth0"), false)));
    assert!(decoder.links.is_empty());
    // A datagram for it now is one the front would never relay.
    assert_eq!(
        handled(&mut decoder, &datagram(3 * SEC, b"eth0", b"x"), &mut out),
        SessionStep::Finished
    );

    let (mut decoder, mut out) = linked();
    handled(&mut decoder, &ask(0, 6, Form::AddressV4, &host), &mut out);
    handled(&mut decoder, &link(SEC, b"wlan0", true), &mut out);
    out.take();
    handled(
        &mut decoder,
        &frame(&ToDecoder::Tick { now: 2 * SEC }),
        &mut out,
    );
    assert!(
        out.take()
            .contains(&Said::Transmit(iface(b"wlan0"), Destination::Group)),
        "the standing question is asked on the new link"
    );
}

#[test]
fn a_record_learned_on_one_interface_never_reaches_another() {
    let (mut decoder, mut out) = linked();
    handled(&mut decoder, &link(0, b"wlan0", true), &mut out);
    let host = Name::encode("printer.local").unwrap();
    handled(&mut decoder, &ask(0, 8, Form::AddressV4, &host), &mut out);
    out.take();
    handled(
        &mut decoder,
        &datagram(SEC, b"wlan0", &announcement("printer.local", 5, 120)),
        &mut out,
    );
    assert_eq!(
        out.answers(),
        [Said::Answer(
            8,
            iface(b"wlan0"),
            Change::Added,
            b"10.0.0.5".to_vec()
        )]
    );
    let eth0 = decoder
        .links
        .iter()
        .find(|link| link.name == iface(b"eth0"))
        .expect("eth0 runs");
    let cache = eth0.engine.cache();
    let key = cache.key_of(&host, RecordType::A);
    assert_eq!(cache.lookup(key, &host, RecordType::A).count(), 0);
}

#[test]
fn an_unchanged_deadline_is_reported_once_and_a_tick_is_always_answered() {
    let (mut decoder, mut out) = linked();
    let announced = announcement("printer.local", 5, 120);
    handled(&mut decoder, &datagram(SEC, b"eth0", &announced), &mut out);
    // The same record at the same instant renews it to the same expiry.
    handled(&mut decoder, &datagram(SEC, b"eth0", &announced), &mut out);
    assert_eq!(out.take(), [Said::Deadline(Some(121 * SEC))]);
    handled(
        &mut decoder,
        &frame(&ToDecoder::Tick { now: 2 * SEC }),
        &mut out,
    );
    assert_eq!(out.take(), [Said::Deadline(Some(121 * SEC))]);
}

#[test]
fn time_never_runs_backwards() {
    let (mut decoder, mut out) = linked();
    let announced = announcement("printer.local", 5, 120);
    handled(
        &mut decoder,
        &datagram(50 * SEC, b"eth0", &announced),
        &mut out,
    );
    // A tick naming an earlier instant is taken at the latest one seen, so
    // the record it would otherwise have outlived is still held.
    handled(
        &mut decoder,
        &frame(&ToDecoder::Tick { now: SEC }),
        &mut out,
    );
    assert_eq!(decoder.links[0].engine.cache().len(), 1);
    assert_eq!(decoder.now, 50 * SEC);
}

#[test]
fn hostile_payloads_are_dropped_and_leave_nothing_cached() {
    let (mut decoder, mut out) = linked();
    for payload in [&b""[..], b"\x00", &[0xFF; 600][..], &[0u8; 12][..]] {
        assert_eq!(
            handled(&mut decoder, &datagram(SEC, b"eth0", payload), &mut out),
            SessionStep::Continue
        );
    }
    assert!(decoder.links[0].engine.cache().is_empty());
}

/// A decoder running `eth0` with `scaled` of its group budget left at `now`.
fn linked_holding(now: u64, scaled: u64) -> (Decoder, Collected) {
    let mut decoder = configured();
    let mut out = Collected::default();
    let up = frame(&ToDecoder::Link {
        now,
        interface: iface(b"eth0"),
        edge: Edge::Up(Budgets {
            group: BucketLevel { scaled, at: now },
            ..full(now)
        }),
    });
    assert_eq!(handled(&mut decoder, &up, &mut out), SessionStep::Continue);
    out.take();
    (decoder, out)
}

/// A query the group budget cannot pay for stays due, and the decoder asks to
/// be woken when the budget can; it is never counted sent and dropped.
#[test]
fn a_query_the_budget_cannot_pay_for_waits_due_until_it_can() {
    let reserve = u64::from(GROUP_RESERVE) * SEC;
    let (mut decoder, mut out) = linked_holding(0, reserve);
    handled(
        &mut decoder,
        &ask(0, 7, Form::Instance, &ipp_type()),
        &mut out,
    );
    handled(&mut decoder, &frame(&ToDecoder::Tick { now: MS }), &mut out);
    let affordable = SEC.div_ceil(u64::from(GROUP_RATE));
    let said = out.take();
    assert!(
        !said.iter().any(|said| matches!(said, Said::Transmit(..))),
        "the reserve is not spent on a query"
    );
    assert_eq!(said.last(), Some(&Said::Deadline(Some(affordable))));
    handled(
        &mut decoder,
        &frame(&ToDecoder::Tick { now: affordable }),
        &mut out,
    );
    assert!(out
        .take()
        .contains(&Said::Transmit(iface(b"eth0"), Destination::Group)));
}

/// However many questions are due, the decoder's scheduled sends stop at the
/// reserve, each charged at the instant it names.
#[test]
fn scheduled_sends_stop_at_the_reserve() {
    let (mut decoder, mut out) = linked_holding(0, u64::from(GROUP_BURST) * SEC);
    for n in 0..1024 {
        let name = Name::encode(&alloc::format!("host{n}.local")).unwrap();
        handled(&mut decoder, &ask(0, n, Form::AddressV4, &name), &mut out);
    }
    out.take();
    handled(
        &mut decoder,
        &frame(&ToDecoder::Tick { now: SEC }),
        &mut out,
    );
    let sent = out
        .frames
        .iter()
        .filter_map(|frame| match FromDecoder::decode(frame) {
            Ok(FromDecoder::Transmit { at, to, .. }) => Some((at, to)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(sent.len(), (GROUP_BURST - GROUP_RESERVE) as usize);
    assert!(sent
        .iter()
        .all(|&(at, to)| at == SEC && to == Destination::Group));
}

const NINE: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 9));

fn wsd(now: u64, payload: &[u8]) -> Vec<u8> {
    frame(&ToDecoder::Wsd(ToWsd::Datagram {
        now,
        interface: iface(b"eth0"),
        source: NINE,
        payload,
    }))
}

fn fetched(now: u64, fetch: u32, response: &[u8]) -> Vec<u8> {
    frame(&ToDecoder::Wsd(ToWsd::Fetched {
        now,
        interface: iface(b"eth0"),
        fetch,
        response,
    }))
}

fn root() -> Name {
    Name::from_labels(&[]).unwrap()
}

/// A decoder running `eth0` and asking the computers question as id `3`,
/// having heard `192.168.1.9` announce itself; returns the fetch it asked.
fn announced() -> (Decoder, Collected, u32) {
    let (mut decoder, mut out) = linked();
    handled(&mut decoder, &ask(0, 3, Form::Computer, &root()), &mut out);
    assert!(
        out.take().contains(&Said::WsdTransmit(iface(b"eth0"))),
        "it probes at once"
    );
    handled(
        &mut decoder,
        &wsd(SEC, &wsd_fixtures::hello(1, 1)),
        &mut out,
    );
    let fetch = out.take().into_iter().find_map(|said| match said {
        Said::Fetch(interface, fetch, addr, port, path) => {
            assert_eq!(
                (interface, addr, port, path.as_slice()),
                (iface(b"eth0"), NINE, 5357, &b"/meta"[..])
            );
            Some(fetch)
        }
        _ => None,
    });
    (
        decoder,
        out,
        fetch.expect("the announced computer's metadata is fetched"),
    )
}

#[test]
fn an_announced_computer_is_named_from_its_metadata() {
    let (mut decoder, mut out, fetch) = announced();
    assert_eq!(
        handled(
            &mut decoder,
            &fetched(
                2 * SEC,
                fetch,
                &wsd_fixtures::metadata("STUDY/Workgroup:HOME")
            ),
            &mut out
        ),
        SessionStep::Continue
    );
    assert_eq!(
        out.answers(),
        [Said::Answer(
            3,
            iface(b"eth0"),
            Change::Added,
            b"STUDY".to_vec()
        )]
    );
}

#[test]
fn a_renamed_computer_is_retired_and_added_again() {
    let (mut decoder, mut out, fetch) = announced();
    handled(
        &mut decoder,
        &fetched(
            2 * SEC,
            fetch,
            &wsd_fixtures::metadata("STUDY/Workgroup:HOME"),
        ),
        &mut out,
    );
    out.take();
    handled(
        &mut decoder,
        &wsd(3 * SEC, &wsd_fixtures::hello(2, 2)),
        &mut out,
    );
    let Some(Said::Fetch(_, again, ..)) = out
        .take()
        .into_iter()
        .find(|said| matches!(said, Said::Fetch(..)))
    else {
        panic!("a new metadata version is fetched");
    };
    handled(
        &mut decoder,
        &fetched(
            4 * SEC,
            again,
            &wsd_fixtures::metadata("LIBRARY/Workgroup:HOME"),
        ),
        &mut out,
    );
    assert_eq!(
        out.answers(),
        [
            Said::Answer(3, iface(b"eth0"), Change::Retired, b"STUDY".to_vec()),
            Said::Answer(3, iface(b"eth0"), Change::Added, b"LIBRARY".to_vec()),
        ]
    );
}

#[test]
fn a_replay_of_the_computers_question_holds_every_named_computer() {
    let (mut decoder, mut out, fetch) = announced();
    handled(
        &mut decoder,
        &fetched(
            2 * SEC,
            fetch,
            &wsd_fixtures::metadata("STUDY/Workgroup:HOME"),
        ),
        &mut out,
    );
    out.take();
    handled(
        &mut decoder,
        &frame(&ToDecoder::Replay {
            question: 3,
            token: 11,
        }),
        &mut out,
    );
    assert_eq!(
        out.take()
            .into_iter()
            .filter(|said| !matches!(said, Said::Deadline(_)))
            .collect::<Vec<_>>(),
        [Said::Held(11, 3), Said::Replayed(11)]
    );
}

#[test]
fn a_failed_fetch_names_nothing_and_a_stopped_question_hears_nothing() {
    let (mut decoder, mut out, fetch) = announced();
    let failed = frame(&ToDecoder::Wsd(ToWsd::FetchFailed {
        now: 2 * SEC,
        interface: iface(b"eth0"),
        fetch,
    }));
    handled(&mut decoder, &failed, &mut out);
    assert!(out.answers().is_empty());
    handled(
        &mut decoder,
        &frame(&ToDecoder::Stop { question: 3 }),
        &mut out,
    );
    assert!(out.take().contains(&Said::Stopped(3)));
    handled(
        &mut decoder,
        &wsd(3 * SEC, &wsd_fixtures::hello(2, 2)),
        &mut out,
    );
    handled(
        &mut decoder,
        &frame(&ToDecoder::Tick { now: 60 * SEC }),
        &mut out,
    );
    assert!(
        !out.take()
            .iter()
            .any(|said| matches!(said, Said::Fetch(..) | Said::WsdTransmit(_))),
        "nothing is fetched or sent for a question no one asks"
    );
}

#[test]
fn a_second_computers_question_or_a_datagram_for_no_link_ends_the_session() {
    let (mut decoder, mut out) = linked();
    handled(&mut decoder, &ask(0, 3, Form::Computer, &root()), &mut out);
    assert_eq!(
        handled(&mut decoder, &ask(0, 4, Form::Computer, &root()), &mut out),
        SessionStep::Finished
    );
    let (mut decoder, mut out) = linked();
    let stray = frame(&ToDecoder::Wsd(ToWsd::Datagram {
        now: SEC,
        interface: iface(b"wlan0"),
        source: NINE,
        payload: b"x",
    }));
    assert_eq!(
        handled(&mut decoder, &stray, &mut out),
        SessionStep::Finished
    );
}

/// A probe the WS-Discovery budget cannot pay for waits until it can, and is
/// charged at the instant the decoder names.
#[test]
fn a_probe_the_ws_discovery_budget_cannot_pay_for_waits_due_until_it_can() {
    let mut decoder = configured();
    let mut out = Collected::default();
    let up = frame(&ToDecoder::Link {
        now: 0,
        interface: iface(b"eth0"),
        edge: Edge::Up(Budgets {
            wsd: BucketLevel { scaled: 0, at: 0 },
            ..full(0)
        }),
    });
    handled(&mut decoder, &up, &mut out);
    handled(&mut decoder, &ask(0, 3, Form::Computer, &root()), &mut out);
    let said = out.take();
    assert!(
        !said.contains(&Said::WsdTransmit(iface(b"eth0"))),
        "no budget, no probe"
    );
    let affordable = SEC.div_ceil(u64::from(WSD_RATE));
    assert_eq!(said.last(), Some(&Said::Deadline(Some(affordable))));
    handled(
        &mut decoder,
        &frame(&ToDecoder::Tick { now: affordable }),
        &mut out,
    );
    assert!(out.take().contains(&Said::WsdTransmit(iface(b"eth0"))));
}

/// The host frame claimed under 1 naming `label` at 192.168.1.`last`.
fn host(now: u64, interface: &[u8], label: &[u8], last: u8) -> Vec<u8> {
    host_claimed(now, interface, 1, label, last)
}

fn host_claimed(now: u64, interface: &[u8], claim: u64, label: &[u8], last: u8) -> Vec<u8> {
    let mut addresses = HostAddresses::default();
    if !label.is_empty() {
        assert!(addresses.push(IpAddr::V4(Ipv4Addr::new(192, 168, 1, last))));
    }
    frame(&ToDecoder::Host {
        now,
        interface: iface(interface),
        claim,
        label,
        addresses,
    })
}

/// The publish frame publication `publication` is asked for under.
fn claim_of(publication: u32) -> u64 {
    100 + u64::from(publication)
}

fn publish(now: u64, interface: &[u8], publication: u32, label: &[u8]) -> Vec<u8> {
    frame(&ToDecoder::Publish {
        now,
        interface: iface(interface),
        publication,
        claim: claim_of(publication),
        port: 631,
        service: ServiceTypeField {
            name: b"ipp",
            transport: Transport::Tcp,
        },
        instance: label,
        txt: b"",
    })
}

/// Tick `decoder` every quarter second from `from` for `steps`, returning
/// what it said.
fn ticked(decoder: &mut Decoder, from: u64, steps: u64) -> Vec<Said> {
    let mut out = Collected::default();
    for step in 0..steps {
        let tick = frame(&ToDecoder::Tick {
            now: from + step * 250 * MS,
        });
        assert_eq!(handled(decoder, &tick, &mut out), SessionStep::Continue);
    }
    out.take()
}

#[test]
fn a_publication_is_reported_live_once_its_name_is_claimed() {
    let (mut decoder, mut out) = linked();
    for request in [
        host(0, b"eth0", b"desk", 2),
        publish(0, b"eth0", 7, b"Hall"),
    ] {
        assert_eq!(
            handled(&mut decoder, &request, &mut out),
            SessionStep::Continue
        );
    }
    let said = ticked(&mut decoder, 0, 12);
    let live: Vec<&Said> = said
        .iter()
        .filter(|s| matches!(s, Said::Live(..)))
        .collect();
    assert_eq!(
        live,
        [&Said::Live(
            iface(b"eth0"),
            7,
            claim_of(7),
            b"Hall".to_vec()
        )]
    );
    assert!(
        said.iter()
            .any(|s| *s == Said::Transmit(iface(b"eth0"), Destination::Group)),
        "probed and announced to the group"
    );
}

#[test]
fn an_announcement_naming_no_link_or_no_host_record_ends_the_session() {
    let mut out = Collected::default();
    assert_eq!(
        handled(&mut configured(), &host(0, b"eth0", b"desk", 2), &mut out),
        SessionStep::Finished,
        "a host record on a link it was never told of"
    );
    let (mut decoder, mut out) = linked();
    assert_eq!(
        handled(&mut decoder, &publish(0, b"eth0", 1, b"Hall"), &mut out),
        SessionStep::Finished,
        "an instance with no host record to name"
    );
    let (mut decoder, mut out) = linked();
    assert_eq!(
        handled(&mut decoder, &host(0, b"eth0", b"-desk", 2), &mut out),
        SessionStep::Finished,
        "a label that is no host label"
    );
    let (mut decoder, mut out) = linked();
    for request in [
        host(0, b"eth0", b"desk", 2),
        publish(0, b"eth0", 1, b"Hall"),
    ] {
        assert_eq!(
            handled(&mut decoder, &request, &mut out),
            SessionStep::Continue
        );
    }
    assert_eq!(
        handled(&mut decoder, &publish(0, b"eth0", 1, b"Annex"), &mut out),
        SessionStep::Finished,
        "one publication announced twice"
    );
}

#[test]
fn a_host_frame_is_answered_with_the_name_its_record_stands_under() {
    let (mut decoder, mut out) = linked();
    assert_eq!(
        handled(
            &mut decoder,
            &host_claimed(0, b"eth0", 4, b"desk", 2),
            &mut out
        ),
        SessionStep::Continue
    );
    assert!(out
        .take()
        .contains(&Said::HostNamed(iface(b"eth0"), 4, b"desk".to_vec())));
    assert_eq!(
        handled(&mut decoder, &host_claimed(0, b"eth0", 5, b"", 0), &mut out),
        SessionStep::Continue
    );
    assert!(
        !out.take().iter().any(|s| matches!(s, Said::HostNamed(..))),
        "a record withdrawn is named by nothing"
    );
}

/// A peer that takes every name the host record moves to has it given up;
/// a publication the front asked for before it heard is made nowhere, and
/// the session lives.
#[test]
fn a_publication_asked_for_on_a_record_given_up_ends_no_session() {
    let (mut decoder, mut out) = linked();
    assert_eq!(
        handled(
            &mut decoder,
            &host_claimed(0, b"eth0", 3, b"desk", 2),
            &mut out
        ),
        SessionStep::Continue
    );
    let mut now = 0;
    let mut said = Vec::new();
    for rename in 0..=u64::from(MAX_RENAMES) {
        let name = if rename == 0 {
            String::from("desk.local")
        } else {
            alloc::format!("desk-{}.local", rename + 1)
        };
        for _ in 0..2 {
            now += 10 * MS;
            let rival = datagram(now, b"eth0", &announcement(&name, 99, 120));
            assert_eq!(
                handled(&mut decoder, &rival, &mut out),
                SessionStep::Continue
            );
        }
        said.extend(out.take());
        said.extend(ticked(&mut decoder, now, 12));
        now += 3 * SEC;
    }
    assert!(said.contains(&Said::HostConflicted(iface(b"eth0"), 3)));
    assert_eq!(
        handled(&mut decoder, &publish(now, b"eth0", 1, b"Hall"), &mut out),
        SessionStep::Continue
    );
    assert!(ticked(&mut decoder, now, 12)
        .iter()
        .all(|s| !matches!(s, Said::Live(..))));
    assert_eq!(
        handled(
            &mut decoder,
            &host_claimed(now, b"eth0", 9, b"desk", 2),
            &mut out
        ),
        SessionStep::Continue,
        "the next host frame claims afresh"
    );
}

#[test]
fn a_withdrawal_for_a_link_gone_down_or_a_publication_gone_is_nothing() {
    let (mut decoder, mut out) = linked();
    for request in [
        frame(&ToDecoder::Withdraw {
            now: 0,
            interface: iface(b"wlan0"),
            publication: 3,
        }),
        frame(&ToDecoder::Withdraw {
            now: 0,
            interface: iface(b"eth0"),
            publication: 3,
        }),
    ] {
        assert_eq!(
            handled(&mut decoder, &request, &mut out),
            SessionStep::Continue
        );
    }
}

#[test]
fn a_retirement_is_said_to_be_over_once_every_goodbye_has_gone() {
    let (mut decoder, mut out) = linked();
    for request in [
        host(0, b"eth0", b"desk", 2),
        publish(0, b"eth0", 1, b"Hall"),
    ] {
        assert_eq!(
            handled(&mut decoder, &request, &mut out),
            SessionStep::Continue
        );
    }
    ticked(&mut decoder, 0, 12);
    let retire = frame(&ToDecoder::Retire { now: 3 * SEC });
    assert_eq!(
        handled(&mut decoder, &retire, &mut out),
        SessionStep::Continue
    );
    let mut said = out.take();
    said.extend(ticked(&mut decoder, 3 * SEC, 12));
    let retired = said.iter().filter(|s| **s == Said::Retired).count();
    assert_eq!(retired, 1, "said once");
    let at = said.iter().position(|s| *s == Said::Retired).unwrap();
    assert!(
        said[..at]
            .iter()
            .any(|s| matches!(s, Said::Transmit(_, Destination::Group))),
        "after the goodbyes"
    );
    assert!(ticked(&mut decoder, 6 * SEC, 4)
        .iter()
        .all(|s| *s != Said::Retired));
}

#[test]
fn a_link_down_takes_what_it_announced_and_a_new_edge_up_starts_afresh() {
    let (mut decoder, mut out) = linked();
    for request in [
        host(0, b"eth0", b"desk", 2),
        publish(0, b"eth0", 1, b"Hall"),
    ] {
        assert_eq!(
            handled(&mut decoder, &request, &mut out),
            SessionStep::Continue
        );
    }
    for request in [link(SEC, b"eth0", false), link(SEC, b"eth0", true)] {
        assert_eq!(
            handled(&mut decoder, &request, &mut out),
            SessionStep::Continue
        );
    }
    assert_eq!(
        handled(&mut decoder, &publish(SEC, b"eth0", 2, b"Annex"), &mut out),
        SessionStep::Finished,
        "the host record went with the link"
    );
}
