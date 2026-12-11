//! Unit tests for what one link announces, against the real engine.

use super::*;
use alloc::vec::Vec;
use tairix_abi::discovery_ipc::Transport;
use tairix_hash::HashSeed;
use tairix_net::dns::RecordType;
use tairix_net::mdns::{
    Message, MessageWriter, Question, QuestionType, Record, Section, Sender, MAX_RENAMES, PORT,
};
use tairix_net::{Ipv4Addr, Ipv6Addr};

const BUF: usize = 4096;

fn at(millis: u64) -> Duration64 {
    Duration64::from_nanos(millis * 1_000_000)
}

fn lowest() -> impl FnMut() -> u32 {
    || 0
}

fn name(dotted: &str) -> Name {
    Name::encode(dotted).unwrap()
}

fn ipp() -> ServiceTypeField<'static> {
    ServiceTypeField {
        name: b"ipp",
        transport: Transport::Tcp,
    }
}

fn v4(last: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(10, 0, 0, last))
}

fn addresses(list: &[IpAddr]) -> HostAddresses {
    let mut held = HostAddresses::default();
    for &address in list {
        assert!(held.push(address));
    }
    held
}

/// Apply the host frame `claim`, returning what the front is told.
fn set_host(
    engine: &mut MdnsEngine,
    announced: &mut Announced,
    (now, claim): (u64, u64),
    label: &[u8],
    list: &[IpAddr],
) -> Result<Vec<Told>, Refused> {
    let mut told = Vec::new();
    announced
        .set_host(
            engine,
            at(now),
            claim,
            label,
            addresses(list),
            &mut lowest(),
            &mut |edge| told.push(edge),
        )
        .map(|()| told)
}

/// A link whose engine has `desk.local` at 10.0.0.1 under host frame 1, and
/// nothing else yet.
fn hosted() -> (MdnsEngine, Announced) {
    let mut engine = MdnsEngine::new(HashSeed::UNKEYED);
    let mut announced = Announced::new().unwrap();
    set_host(&mut engine, &mut announced, (0, 1), b"desk", &[v4(1)]).unwrap();
    (engine, announced)
}

/// The publish frame publication `publication` is asked for under.
fn claim_of(publication: u32) -> u64 {
    100 + u64::from(publication)
}

fn try_publish(
    engine: &mut MdnsEngine,
    announced: &mut Announced,
    (now, publication): (u64, u32),
    label: &[u8],
) -> Result<(), Refused> {
    announced.publish(
        engine,
        at(now),
        (publication, claim_of(publication)),
        ipp(),
        label,
        631,
        b"\x06rp=ipp",
        &mut lowest(),
    )
}

fn publish(engine: &mut MdnsEngine, announced: &mut Announced, publication: u32, label: &[u8]) {
    try_publish(engine, announced, (0, publication), label).unwrap();
}

fn host_named(told: &[Told]) -> Vec<(u64, Vec<u8>)> {
    told.iter()
        .filter_map(|edge| match edge {
            Told::HostNamed { claim, label } => Some((*claim, label.to_vec())),
            _ => None,
        })
        .collect()
}

/// Drive the engine and `announced` from `from` for `steps` quarter-seconds,
/// returning everything the front would have been told.
fn drive(engine: &mut MdnsEngine, announced: &mut Announced, from: u64, steps: u64) -> Vec<Told> {
    let mut told = Vec::new();
    let mut buf = [0u8; BUF];
    for step in 0..steps {
        let now = at(from + step * 250);
        for _ in 0..64 {
            if engine.poll(now, &mut buf, &mut |_| {}).is_none() {
                break;
            }
        }
        while let Some(event) = engine.take_event() {
            announced
                .on_event(engine, now, event, &mut lowest(), &mut |edge| {
                    told.push(edge);
                })
                .unwrap();
        }
    }
    told
}

/// What the engine answers a legacy resolver asking `owner` for `kind`.
fn ask(engine: &mut MdnsEngine, now: u64, owner: &Name, kind: RecordType) -> Vec<Record> {
    let mut query = [0u8; BUF];
    let len = {
        let mut writer = MessageWriter::new(&mut query, 7, false).unwrap();
        assert!(writer.push_question(&Question::new(*owner, QuestionType::Record(kind))));
        writer.finish()
    };
    let from = Sender {
        addr: v4(200),
        port: 40000,
        on_link: true,
        to_group: false,
    };
    let mut reply = [0u8; BUF];
    let Some(emit) = engine.on_message(
        at(now),
        &query[..len],
        from,
        &mut lowest(),
        &mut reply,
        &mut |_| {},
    ) else {
        return Vec::new();
    };
    Message::parse(&reply[..emit.len])
        .unwrap()
        .records()
        .filter(|(section, _)| *section == Section::Answer)
        .map(|(_, record)| record)
        .collect()
}

fn pointers(records: &[Record]) -> Vec<Name> {
    records
        .iter()
        .filter_map(|record| match record.data {
            RData::Ptr(target) => Some(target),
            _ => None,
        })
        .collect()
}

fn service(records: &[Record]) -> Option<Service> {
    records.iter().find_map(|record| match record.data {
        RData::Srv(service) => Some(service),
        _ => None,
    })
}

/// What a rival holds at a name it claims: an address for a host name, a
/// service for an instance's.
fn rival_data(owner: &Name) -> RData {
    if owner.labels().count() == 2 {
        RData::A(Ipv4Addr::new(10, 0, 0, 99))
    } else {
        RData::Srv(Service {
            priority: 0,
            weight: 0,
            port: 9,
            target: name("rival.local"),
        })
    }
}

/// A rival's response claiming `owner` for itself.
fn rival_claims(engine: &mut MdnsEngine, now: u64, owner: &Name) {
    let mut claim = [0u8; BUF];
    let len = {
        let mut writer = MessageWriter::new(&mut claim, 0, true).unwrap();
        let record = Record::unique(*owner, rival_data(owner));
        assert!(writer.push_record(Section::Answer, &record));
        writer.finish()
    };
    let peer = Sender {
        addr: v4(99),
        port: PORT,
        on_link: true,
        to_group: true,
    };
    let mut buf = [0u8; BUF];
    engine.on_message(
        at(now),
        &claim[..len],
        peer,
        &mut lowest(),
        &mut buf,
        &mut |_| {},
    );
}

fn ipp_type() -> Name {
    name("_ipp._tcp.local")
}

fn instance(label: &str) -> Name {
    Name::from_labels(&[label.as_bytes(), b"_ipp", b"_tcp", b"local"]).unwrap()
}

/// Each publication told live, with its label; each names the publish
/// frame that asked for it.
fn live(told: &[Told]) -> Vec<(u32, Vec<u8>)> {
    told.iter()
        .filter_map(|edge| match edge {
            Told::Live {
                publication,
                claim,
                label,
            } => {
                assert_eq!(*claim, claim_of(*publication));
                Some((*publication, label.to_vec()))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn an_instance_is_pointed_at_only_once_its_name_is_claimed() {
    let (mut engine, mut announced) = hosted();
    publish(&mut engine, &mut announced, 7, b"Hall Printer");

    assert!(
        pointers(&ask(&mut engine, 0, &ipp_type(), RecordType::Ptr)).is_empty(),
        "no peer is pointed at a name still being probed for"
    );
    assert!(drive(&mut engine, &mut announced, 0, 2).is_empty());

    let told = drive(&mut engine, &mut announced, 500, 8);
    assert_eq!(live(&told), [(7, b"Hall Printer".to_vec())]);
    assert_eq!(
        pointers(&ask(&mut engine, 3000, &ipp_type(), RecordType::Ptr)),
        [instance("Hall Printer")]
    );
    assert_eq!(
        pointers(&ask(
            &mut engine,
            3000,
            &name(SERVICES_NAME),
            RecordType::Ptr
        )),
        [ipp_type()],
        "the type is listed for enumeration"
    );
    let srv = service(&ask(
        &mut engine,
        3000,
        &instance("Hall Printer"),
        RecordType::Srv,
    ))
    .unwrap();
    assert_eq!((srv.port, srv.target), (631, name("desk.local")));
}

#[test]
fn a_type_is_listed_once_while_any_instance_of_it_stands() {
    let (mut engine, mut announced) = hosted();
    publish(&mut engine, &mut announced, 1, b"Hall");
    publish(&mut engine, &mut announced, 2, b"Annex");
    assert_eq!(live(&drive(&mut engine, &mut announced, 0, 10)).len(), 2);
    assert_eq!(
        pointers(&ask(
            &mut engine,
            3000,
            &name(SERVICES_NAME),
            RecordType::Ptr
        )),
        [ipp_type()]
    );

    announced.withdraw(&mut engine, at(3000), 1);
    drive(&mut engine, &mut announced, 3000, 8);
    assert_eq!(
        pointers(&ask(&mut engine, 6000, &ipp_type(), RecordType::Ptr)),
        [instance("Annex")]
    );
    assert_eq!(
        pointers(&ask(
            &mut engine,
            6000,
            &name(SERVICES_NAME),
            RecordType::Ptr
        )),
        [ipp_type()],
        "still listed while one instance stands"
    );

    announced.withdraw(&mut engine, at(6000), 2);
    drive(&mut engine, &mut announced, 6000, 8);
    assert!(pointers(&ask(&mut engine, 9000, &ipp_type(), RecordType::Ptr)).is_empty());
    assert!(
        pointers(&ask(
            &mut engine,
            9000,
            &name(SERVICES_NAME),
            RecordType::Ptr
        ))
        .is_empty(),
        "unlisted with the last of its kind"
    );
}

#[test]
fn a_renamed_host_record_has_every_instance_point_at_its_new_name() {
    let (mut engine, mut announced) = hosted();
    publish(&mut engine, &mut announced, 1, b"Hall");
    drive(&mut engine, &mut announced, 0, 10);

    // Claimed while live it is probed again; claimed again while probed, it
    // is renamed.
    rival_claims(&mut engine, 3000, &name("desk.local"));
    rival_claims(&mut engine, 3010, &name("desk.local"));
    let told = drive(&mut engine, &mut announced, 3020, 16);

    let srv = service(&ask(&mut engine, 8000, &instance("Hall"), RecordType::Srv)).unwrap();
    assert_eq!(srv.target, name("desk-2.local"));
    assert_eq!(
        host_named(&told),
        [(1, b"desk-2".to_vec())],
        "the front is told the name, under the claim it moved"
    );
}

#[test]
fn every_host_frame_that_leaves_a_record_is_answered_with_its_name() {
    let mut engine = MdnsEngine::new(HashSeed::UNKEYED);
    let mut announced = Announced::new().unwrap();
    let told = set_host(&mut engine, &mut announced, (0, 5), b"desk", &[v4(1)]).unwrap();
    assert_eq!(host_named(&told), [(5, b"desk".to_vec())]);
    let told = set_host(&mut engine, &mut announced, (100, 6), b"desk", &[v4(2)]).unwrap();
    assert_eq!(
        host_named(&told),
        [(6, b"desk".to_vec())],
        "an address update is named under its own frame"
    );
    let told = set_host(&mut engine, &mut announced, (200, 7), b"study", &[v4(2)]).unwrap();
    assert_eq!(host_named(&told), [(7, b"study".to_vec())]);
    let told = set_host(&mut engine, &mut announced, (300, 8), b"", &[]).unwrap();
    assert!(told.is_empty(), "a record withdrawn is named by nothing");
}

#[test]
fn a_renamed_instance_is_pointed_at_under_its_new_name() {
    let (mut engine, mut announced) = hosted();
    publish(&mut engine, &mut announced, 1, b"Hall");
    drive(&mut engine, &mut announced, 0, 10);

    rival_claims(&mut engine, 3000, &instance("Hall"));
    rival_claims(&mut engine, 3010, &instance("Hall"));
    let told = drive(&mut engine, &mut announced, 3020, 16);

    assert_eq!(
        live(&told),
        [(1, b"Hall (2)".to_vec())],
        "told the label it now has"
    );
    assert_eq!(
        pointers(&ask(&mut engine, 8000, &ipp_type(), RecordType::Ptr)),
        [instance("Hall (2)")]
    );
}

/// Conflict `owner`'s name off every name it is moved to, from `now` on.
fn exhaust(
    engine: &mut MdnsEngine,
    announced: &mut Announced,
    id: PublishId,
    mut now: u64,
) -> Vec<Told> {
    let mut told = Vec::new();
    for _ in 0..=MAX_RENAMES {
        let Some(claimed) = engine.name_of(id) else {
            break;
        };
        rival_claims(engine, now, &claimed);
        rival_claims(engine, now + 10, &claimed);
        told.extend(drive(engine, announced, now + 20, 12));
        now += 3020;
    }
    told
}

#[test]
fn an_instance_given_up_is_reported_and_no_longer_pointed_at() {
    let (mut engine, mut announced) = hosted();
    publish(&mut engine, &mut announced, 4, b"Hall");
    drive(&mut engine, &mut announced, 0, 10);
    let id = announced.published[0].instance;

    let told = exhaust(&mut engine, &mut announced, id, 3000);
    assert!(told.iter().any(|edge| matches!(
        edge,
        Told::Conflicted {
            publication: 4,
            claim
        } if *claim == claim_of(4)
    )));
    assert!(announced.published.is_empty());
    let late = 3000 + 3020 * (u64::from(MAX_RENAMES) + 2);
    assert!(pointers(&ask(&mut engine, late, &ipp_type(), RecordType::Ptr)).is_empty());
    assert!(
        pointers(&ask(
            &mut engine,
            late,
            &name(SERVICES_NAME),
            RecordType::Ptr
        ))
        .is_empty(),
        "the type goes with its only instance"
    );
}

#[test]
fn a_host_record_given_up_takes_every_publication_with_it() {
    let (mut engine, mut announced) = hosted();
    publish(&mut engine, &mut announced, 1, b"Hall");
    drive(&mut engine, &mut announced, 0, 10);
    let host = announced.host.as_ref().unwrap().id;

    let told = exhaust(&mut engine, &mut announced, host, 3000);
    assert!(told
        .iter()
        .any(|edge| matches!(edge, Told::HostConflicted { claim: 1 })));
    assert!(announced.host.is_none() && announced.published.is_empty());
    let late = 3000 + 3020 * (u64::from(MAX_RENAMES) + 2);
    assert!(pointers(&ask(&mut engine, late, &ipp_type(), RecordType::Ptr)).is_empty());
}

/// The front asks before it hears a host record was given up: what it asks
/// for on the record is made nowhere, the decoder lives, and the next host
/// frame claims afresh.
#[test]
fn a_publication_asked_for_on_a_record_given_up_is_made_nowhere() {
    let (mut engine, mut announced) = hosted();
    let host = announced.host.as_ref().unwrap().id;
    exhaust(&mut engine, &mut announced, host, 0);
    let late = 3020 * (u64::from(MAX_RENAMES) + 2);
    assert_eq!(
        try_publish(&mut engine, &mut announced, (late, 2), b"Annex"),
        Ok(())
    );
    assert!(announced.published.is_empty());
    assert!(pointers(&ask(&mut engine, late, &ipp_type(), RecordType::Ptr)).is_empty());

    set_host(&mut engine, &mut announced, (late, 9), b"desk", &[v4(1)]).unwrap();
    publish(&mut engine, &mut announced, 3, b"Hall");
    let told = drive(&mut engine, &mut announced, late, 10);
    assert_eq!(live(&told), [(3, b"Hall".to_vec())]);

    set_host(&mut engine, &mut announced, (late + 3000, 10), b"", &[]).unwrap();
    assert_eq!(
        try_publish(&mut engine, &mut announced, (late + 3000, 4), b"Annex"),
        Err(Refused),
        "a record withdrawn was not given up: the front asks for nothing on it"
    );
}

#[test]
fn a_host_record_given_up_names_the_frame_that_last_moved_it() {
    let (mut engine, mut announced) = hosted();
    set_host(&mut engine, &mut announced, (100, 4), b"desk", &[v4(2)]).unwrap();
    let host = announced.host.as_ref().unwrap().id;
    let told = exhaust(&mut engine, &mut announced, host, 200);
    assert!(told
        .iter()
        .any(|edge| matches!(edge, Told::HostConflicted { claim: 4 })));
}

#[test]
fn new_addresses_update_the_claim_and_a_new_label_replaces_it() {
    let (mut engine, mut announced) = hosted();
    publish(&mut engine, &mut announced, 1, b"Hall");
    drive(&mut engine, &mut announced, 0, 10);
    let first = announced.host.as_ref().unwrap().id;

    let moved = [
        v4(2),
        IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 2)),
    ];
    set_host(&mut engine, &mut announced, (3000, 2), b"desk", &moved).unwrap();
    assert_eq!(announced.host.as_ref().unwrap().id, first, "the same claim");
    drive(&mut engine, &mut announced, 3000, 4);
    let held: Vec<RData> = ask(&mut engine, 4500, &name("desk.local"), RecordType::A)
        .iter()
        .map(|record| record.data)
        .collect();
    assert_eq!(held, [RData::A(Ipv4Addr::new(10, 0, 0, 2))]);

    set_host(&mut engine, &mut announced, (5000, 3), b"study", &moved).unwrap();
    assert_ne!(announced.host.as_ref().unwrap().id, first);
    assert_eq!(
        engine.state_of(first),
        Some(tairix_net::mdns::ServiceState::Retiring),
        "the old claim withdrawn, its goodbyes going"
    );
    let srv = service(&ask(&mut engine, 5000, &instance("Hall"), RecordType::Srv)).unwrap();
    assert_eq!(srv.target, name("study.local"));
}

#[test]
fn no_host_record_is_announced_without_an_address() {
    let (mut engine, mut announced) = hosted();
    publish(&mut engine, &mut announced, 1, b"Hall");
    drive(&mut engine, &mut announced, 0, 10);

    set_host(&mut engine, &mut announced, (3000, 2), b"desk", &[]).unwrap();
    assert!(announced.host.is_none() && announced.published.is_empty());
    drive(&mut engine, &mut announced, 3000, 8);
    assert!(ask(&mut engine, 6000, &name("desk.local"), RecordType::A).is_empty());
    assert!(
        !engine.is_publishing(),
        "everything withdrawn, goodbyes sent"
    );
}

#[test]
fn malformed_announcements_are_refused() {
    let mut engine = MdnsEngine::new(HashSeed::UNKEYED);
    let mut announced = Announced::new().unwrap();
    let mut rng = lowest();
    for label in [&b""[..], b"-desk", b"desk-", b"de sk", b"desk.local"] {
        assert_eq!(
            set_host(&mut engine, &mut announced, (0, 1), label, &[v4(1)]).map(|_| ()),
            Err(Refused),
            "{label:?}"
        );
    }
    assert_eq!(
        try_publish(&mut engine, &mut announced, (0, 1), b"Hall"),
        Err(Refused),
        "no host record yet"
    );

    set_host(&mut engine, &mut announced, (0, 2), b"desk", &[v4(1)]).unwrap();
    publish(&mut engine, &mut announced, 1, b"Hall");
    let again = try_publish(&mut engine, &mut announced, (0, 1), b"Annex");
    assert_eq!(again, Err(Refused), "one publication is announced once");
    let bad_type = ServiceTypeField {
        name: b"no_underscores",
        transport: Transport::Tcp,
    };
    let refused = announced.publish(
        &mut engine,
        at(0),
        (2, 2),
        bad_type,
        b"Annex",
        631,
        b"",
        &mut rng,
    );
    assert_eq!(refused, Err(Refused));
    let empty_label = try_publish(&mut engine, &mut announced, (0, 3), b"");
    assert_eq!(empty_label, Err(Refused));
    let bad_txt = announced.publish(
        &mut engine,
        at(0),
        (4, 4),
        ipp(),
        b"Annex",
        631,
        b"\x09short",
        &mut rng,
    );
    assert_eq!(bad_txt, Err(Refused), "a TXT whose strings overrun it");
}

#[test]
fn retiring_withdraws_everything() {
    let (mut engine, mut announced) = hosted();
    publish(&mut engine, &mut announced, 1, b"Hall");
    publish(&mut engine, &mut announced, 2, b"Annex");
    drive(&mut engine, &mut announced, 0, 10);

    announced.retire(&mut engine, at(3000));
    drive(&mut engine, &mut announced, 3000, 8);
    assert!(!engine.is_publishing());
    assert!(pointers(&ask(
        &mut engine,
        6000,
        &name(SERVICES_NAME),
        RecordType::Ptr
    ))
    .is_empty());
}

#[test]
fn withdrawing_what_was_never_published_is_nothing() {
    let (mut engine, mut announced) = hosted();
    announced.withdraw(&mut engine, at(0), 9);
    assert!(engine.is_publishing(), "the host record stands");
}
