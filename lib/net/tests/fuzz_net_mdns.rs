//! Deterministic fuzz harness for the multicast DNS engine.
//!
//! An mDNS datagram is unsolicited, unauthenticated, and arrives at a rate
//! its sender chooses, so the invariants here are the ones that keep a
//! hostile segment from being able to crash, wedge, or grow this host:
//!
//! 1. [`Message::parse`] never panics, on any bytes, and every record it
//!    surfaces is one the writer can put back on the wire.
//! 2. Driving the engine with arbitrary datagrams from arbitrary sources at
//!    arbitrary times never panics and always yields a coherent
//!    next-deadline decision.
//! 3. The cache never grows past any of its fixed bounds — in all, at one
//!    name and type, or from one source — whatever it is sent.
//! 4. A datagram from off-link changes nothing at all.
//! 5. Every datagram the engine builds parses back.
//! 6. The DNS-SD grammar is total on any labels: a name that parses into an
//!    instance/type/domain triple spells back to the same name, and one
//!    that does not is refused rather than guessed at.
//! 7. Every `TXT` attribute the reader yields has a key the RFC's grammar
//!    admits, and `get` answers with the first occurrence of a repeated one.
//! 8. A record the builder produces reads back as exactly the attributes it
//!    accepted.
//! 9. The answer edges a question is told mirror the cache exactly: a record
//!    is added once, renewed or retired only while held, retired exactly
//!    once, and a question that was never asked, or has been stopped, is
//!    told nothing.
//! 10. Every chain, map, heap and count of the cache agrees with what it
//!     holds after every step, however the cache was driven — including
//!     floods from many forged sources that reach every bound it has.
//! 11. Valid messages mutated — bits flipped, bytes forced to the values a
//!     parser branches on, counts rewritten, truncated or lengthened — and
//!     sent from any port, to the group or not, never panic the parser or
//!     the engine, nor leave the engine disagreeing with itself, and what the
//!     engine answers with parses.
//! 12. Publishing, updating and withdrawing at arbitrary times keep every
//!     invariant above, and a lifecycle edge is never stale when taken: an
//!     establishment is told only of a name claimed now, a rename only of a
//!     publication still held, an exhaustion only of one forgotten.
//!
//! Runs the fixed smoke sweep under plain `cargo test`; keeps drawing from
//! the same seeded stream until `TAIRIX_FUZZ_BUDGET_SECS` elapses under
//! `cargo xtask fuzz`.

use tairix_abi::time::Duration64;
use tairix_fuzzseed::Prng;
use tairix_hash::HashSeed;
use tairix_net::dns::{Name, RecordType};
use tairix_net::dnssd::{
    ServiceInstance, ServiceType, TxtAttributes, TxtBuilder, TxtValue, MAX_TXT_STRING_LEN,
};
use tairix_net::mdns::{
    Answer, AnswerChange, Destination, MdnsEngine, MdnsEvent, NameKind, PublishId, QuestionId,
    QuestionType, RData, Record, RecordCache, Sender, Service, ServiceState, TxtRecord,
    MAX_RECORDS, MAX_RECORDS_PER_KEY, MAX_RECORDS_PER_SOURCE, MAX_TXT_LEN, PORT,
};
use tairix_net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Fixed-iteration sweep run once by a plain `cargo test` (no budget set).
const SMOKE_ITERATIONS: u64 = 2_000;

/// The datagram buffer the engine writes into.
const BUF: usize = 4096;

fn peer(last: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(192, 168, 1, last))
}

/// A sender the stack found on-link: the only kind that reaches the parser.
fn on_link(addr: IpAddr, port: u16) -> Sender {
    Sender {
        addr,
        port,
        on_link: true,
        to_group: true,
    }
}

fn engine() -> MdnsEngine {
    MdnsEngine::new(HashSeed::UNKEYED)
}

/// A name drawn from a small set, so the engine explores real matches
/// rather than only failing to match.
fn draw_name(rng: &mut Prng) -> Name {
    const NAMES: [&str; 5] = [
        "printer.local",
        "scanner.local",
        "_ipp._tcp.local",
        "_http._tcp.local",
        "host.local",
    ];
    if rng.next_u64().is_multiple_of(4) {
        return Name::from_labels(&[b"Hall Printer", b"_ipp", b"_tcp", b"local"])
            .expect("labels encode");
    }
    Name::encode(rng.pick(&NAMES)).expect("fixed names encode")
}

fn draw_rdata(rng: &mut Prng) -> RData {
    match rng.next_u64() % 6 {
        0 => RData::A(Ipv4Addr::from(rng.next_u32().to_be_bytes())),
        1 => {
            let mut octets = [0u8; 16];
            rng.fill(&mut octets);
            RData::Aaaa(Ipv6Addr::from(octets))
        }
        2 => RData::Ptr(draw_name(rng)),
        3 => RData::Srv(Service {
            priority: rng.next_u16(),
            weight: rng.next_u16(),
            port: rng.next_u16(),
            target: draw_name(rng),
        }),
        4 => RData::Txt(draw_txt(rng)),
        _ => {
            let mut bitmap = tairix_net::mdns::TypeBitmap::new();
            for record_type in [
                RecordType::A,
                RecordType::Aaaa,
                RecordType::Ptr,
                RecordType::Srv,
                RecordType::Txt,
                RecordType::Nsec,
            ] {
                if rng.next_u64() & 1 == 0 {
                    bitmap.insert(record_type);
                }
            }
            RData::Nsec(bitmap)
        }
    }
}

fn alloc_vec(len: usize) -> Vec<u8> {
    vec![0u8; len]
}

/// A `TXT` record whose length-prefixed strings span exactly, with drawn
/// content — so the constructor is exercised on accepted input, and the
/// DNS-SD reader on attribute text no publisher would have written.
fn draw_txt(rng: &mut Prng) -> TxtRecord {
    let mut octets = alloc_vec(rng.below(MAX_TXT_LEN / 4));
    let mut pos = 0usize;
    while pos < octets.len() {
        let room = octets.len() - pos - 1;
        let take = if room == 0 { 0 } else { rng.below(room + 1) };
        octets[pos] = u8::try_from(take).unwrap_or(0);
        if let Some(body) = octets.get_mut(pos + 1..pos + 1 + take) {
            rng.fill(body);
        }
        pos += 1 + take;
    }
    TxtRecord::new(&octets).unwrap_or_else(|_| TxtRecord::empty())
}

fn draw_record(rng: &mut Prng) -> Record {
    let name = draw_name(rng);
    let data = draw_rdata(rng);
    let mut record = if rng.next_u64() & 1 == 0 {
        Record::unique(name, data)
    } else {
        Record::shared(name, data)
    };
    record.ttl = match rng.next_u64() % 4 {
        0 => 0,
        1 => 1,
        2 => 120,
        _ => u32::MAX,
    };
    record
}

/// Feed arbitrary bytes to the parser, and confirm every record it
/// surfaces can be written back out.
fn exercise_parse(bytes: &[u8]) {
    let Some(message) = tairix_net::mdns::Message::parse(bytes) else {
        return;
    };
    let mut out = [0u8; BUF];
    let mut writer = tairix_net::mdns::MessageWriter::new(&mut out, message.id, message.response)
        .expect("a header fits");
    for question in message.questions() {
        let _ = writer.push_question(&question);
    }
    for (section, record) in message.records() {
        let _ = writer.push_record(section, &record);
    }
    let len = writer.finish();
    // What the writer produced must itself be a valid message: a codec
    // whose own output it cannot read is one a peer cannot read either.
    assert!(
        tairix_net::mdns::Message::parse(&out[..len]).is_some(),
        "the writer's own output must parse"
    );
}

/// Drive the cache with arbitrary records from arbitrary sources and check
/// it stays consistent and within its bounds whatever is thrown at it.
fn exercise_cache(rng: &mut Prng) {
    let mut cache = RecordCache::new(HashSeed::UNKEYED);
    let mut sources = Vec::new();
    for _ in 0..64 {
        let now = Duration64::from_secs(i64::from(rng.next_u32() % 300));
        let record = draw_record(rng);
        let source = peer(u8::try_from(rng.below(6)).unwrap_or(0));
        if !sources.contains(&source) {
            sources.push(source);
        }
        let watcher = (rng.next_u64() & 1 == 0).then(|| QuestionId::new(rng.next_u32()));
        cache.learn(now, cache.keyed(&record), source, watcher, &mut |_, _| {});
        if rng.next_u64().is_multiple_of(8) {
            let watcher = (rng.next_u64() & 1 == 0).then(|| QuestionId::new(rng.next_u32()));
            let key = cache.key_of(&record.name, record.record_type());
            cache.set_watched(key, &record.name, record.record_type(), watcher);
        }
        if rng.next_u64().is_multiple_of(8) {
            cache.advance(now, &mut |_| {}, &mut |_, _| {});
        }
        let _ = cache.would_offer(now, cache.keyed(&record));
        let key = cache.key_of(&record.name, record.record_type());
        let _ = cache
            .lookup(key, &record.name, record.record_type())
            .count();

        assert!(cache.len() <= MAX_RECORDS, "the global bound holds");
        for source in &sources {
            assert!(
                cache.len_from(*source) <= MAX_RECORDS_PER_SOURCE,
                "no source holds more than its share"
            );
        }
        if let Some(deadline) = cache.next_deadline() {
            assert!(deadline.secs() >= 0);
        }
        cache.assert_consistent();
    }
}

/// Invariants 3 and 10 at the bounds: three times the records the cache
/// holds, each distinct, from one loud source and many quieter ones, piled
/// under two names and spread across many, so every bound is reached and its
/// eviction taken. A record paying two bounds evicts two records, so the
/// table can end a little short of full; what matters is that it filled.
fn exercise_cache_bounds(rng: &mut Prng) {
    let mut cache = RecordCache::new(HashSeed::UNKEYED);
    let piled = [
        Name::encode("_ipp._tcp.local").expect("a name"),
        Name::encode("printer.local").expect("a name"),
    ];
    let loud = peer(0);
    let (mut fullest, mut loudest) = (0, 0);
    let mut deepest = [0; 2];
    for step in 0..3 * MAX_RECORDS {
        let now = Duration64::from_secs(i64::try_from(step / 64).expect("small"));
        let pile = (rng.below(4) == 0).then(|| rng.below(2));
        let name = pile.map_or_else(
            || Name::encode(&format!("h{}.local", rng.below(MAX_RECORDS))).expect("a name"),
            |at| piled[at],
        );
        let target = Name::encode(&format!("s{step}.local")).expect("a name");
        let mut record = Record::shared(name, RData::Ptr(target));
        record.ttl = 4500;
        // A flush on a piled name would empty it before it reached its bound.
        record.cache_flush = pile.is_none() && rng.below(16) == 0;
        let source = if rng.below(4) == 0 {
            loud
        } else {
            peer(1 + u8::try_from(rng.below(23)).expect("small"))
        };
        let watcher = (rng.below(4) == 0).then(|| QuestionId::new(rng.next_u32() % 64));
        cache.learn(now, cache.keyed(&record), source, watcher, &mut |_, _| {});
        assert!(cache.len() <= MAX_RECORDS);
        assert!(cache.len_from(source) <= MAX_RECORDS_PER_SOURCE);
        let at_key = cache.len_at(cache.key_of(&name, RecordType::Ptr));
        assert!(at_key <= MAX_RECORDS_PER_KEY);
        if let Some(at) = pile {
            deepest[at] = deepest[at].max(at_key);
        }
        fullest = fullest.max(cache.len());
        loudest = loudest.max(cache.len_from(loud));
        if step % 256 == 0 {
            cache.assert_consistent();
        }
    }
    assert_eq!(fullest, MAX_RECORDS, "the global bound was reached");
    assert_eq!(
        loudest, MAX_RECORDS_PER_SOURCE,
        "the loud source reached its share"
    );
    assert_eq!(
        deepest, [MAX_RECORDS_PER_KEY; 2],
        "each piled name reached its own bound"
    );
    cache.assert_consistent();
}

/// Invariant 11: one valid message, mutated.
fn exercise_mutated(rng: &mut Prng, engine: &mut MdnsEngine, buf: &mut [u8; BUF]) {
    let mut bytes = build_message(rng);
    for _ in 0..=rng.below(6) {
        match rng.below(6) {
            0 if !bytes.is_empty() => {
                let at = rng.below(bytes.len());
                bytes[at] ^= 1 << rng.below(8);
            }
            1 if !bytes.is_empty() => {
                let at = rng.below(bytes.len());
                bytes[at] = *rng.pick(&[0x00, 0x01, 0x3F, 0x40, 0x7F, 0xC0, 0xC1, 0xFF]);
            }
            2 if bytes.len() >= 12 => {
                // A header count rewritten, so the body no longer matches it.
                let at = 4 + 2 * rng.below(4);
                bytes[at..at + 2].copy_from_slice(&rng.next_u16().to_be_bytes());
            }
            3 => bytes.truncate(rng.below(bytes.len() + 1)),
            4 => {
                let at = rng.below(bytes.len() + 1);
                bytes.insert(at, rng.next_u8());
            }
            _ if !bytes.is_empty() => {
                let _ = bytes.remove(rng.below(bytes.len()));
            }
            _ => {}
        }
    }
    exercise_parse(&bytes);
    let any_port = rng.next_u16();
    let from = Sender {
        to_group: rng.next_u64() & 1 == 0,
        ..on_link(
            peer(rng.next_u8()),
            *rng.pick(&[PORT, PORT, 0, 53, any_port]),
        )
    };
    let mut rand = || 0u32;
    let emitted = engine.on_message(
        Duration64::from_secs(i64::from(rng.next_u32() % 600)),
        &bytes,
        from,
        &mut rand,
        buf,
        &mut |_| {},
    );
    check_emit(emitted.map(|emit| (emit.to, emit.len)), buf);
    engine.assert_consistent();
}

/// What each asked question has been told it holds.
struct Asked {
    id: QuestionId,
    name: Name,
    record_type: RecordType,
    held: Vec<Record>,
}

/// What a run has asked, stopped asking, and published.
struct Tracked {
    asked: Vec<Asked>,
    stopped: Vec<QuestionId>,
    published: Vec<PublishId>,
}

/// Invariant 12 for one lifecycle edge.
fn check_event(engine: &MdnsEngine, event: MdnsEvent) {
    match event {
        MdnsEvent::Established { id } => assert!(
            matches!(
                engine.state_of(id),
                Some(ServiceState::Announcing | ServiceState::Live)
            ),
            "an establishment is told only of a name claimed now"
        ),
        MdnsEvent::Renamed { id } => assert!(
            matches!(engine.state_of(id), Some(state) if state != ServiceState::Retiring),
            "a rename is told only of a publication held"
        ),
        MdnsEvent::ConflictBudgetExhausted { id } => assert_eq!(
            engine.state_of(id),
            None,
            "an exhaustion is told only of a publication forgotten"
        ),
    }
}

/// Invariant 9 for one edge.
fn check_answer(asked: &mut [Asked], stopped: &[QuestionId], answer: &Answer<'_>) {
    assert!(
        !stopped.contains(&answer.question),
        "a stopped question is told nothing"
    );
    let question = asked
        .iter_mut()
        .find(|asked| asked.id == answer.question)
        .expect("only an asked question is told anything");
    let record = answer.record.record;
    assert_eq!(record.record_type(), question.record_type);
    assert_eq!(record.name, question.name);
    let position = question
        .held
        .iter()
        .position(|held| held.same_record(&record));
    match answer.change {
        AnswerChange::Added => {
            assert!(position.is_none(), "a record is added once");
            question.held.push(record);
        }
        AnswerChange::Refreshed => {
            assert!(position.is_some(), "only a held record is renewed");
        }
        AnswerChange::Retired => {
            let index = position.expect("only a held record is retired");
            question.held.swap_remove(index);
        }
    }
}

/// Drive the whole engine with arbitrary datagrams at arbitrary times.
fn exercise_engine(rng: &mut Prng) {
    let mut csprng = Prng::new(rng.next_u64());
    let mut rand = || csprng.next_u32();
    let mut engine = engine();
    let mut buf = [0u8; BUF];
    let mut tracked = seed_engine(rng, &mut engine, &mut rand);

    let mut millis = 0u64;
    for _ in 0..48 {
        millis = millis.saturating_add(u64::from(rng.next_u32() % 3_000));
        let now = Duration64::from_nanos(millis.saturating_mul(1_000_000));
        engine_step(rng, &mut engine, &mut rand, &mut buf, now, &mut tracked);
        while let Some(event) = engine.take_event() {
            check_event(&engine, event);
        }
        if let Some(deadline) = engine.next_deadline() {
            assert!(deadline.secs() >= 0);
        }
        engine.assert_consistent();
        assert!(engine.cache().len() <= MAX_RECORDS);
        for question in &tracked.asked {
            let cache = engine.cache();
            let key = cache.key_of(&question.name, question.record_type);
            let cached = cache
                .lookup(key, &question.name, question.record_type)
                .count();
            assert_eq!(
                question.held.len(),
                cached,
                "the told set mirrors the cache"
            );
        }
    }

    // An off-link source changes nothing at all: not the cache, not a
    // schedule, not a reply, not an answer.
    let before = engine.cache().len();
    let deadline_before = engine.next_deadline();
    let built = build_message(rng);
    let off_link = Sender {
        addr: IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9)),
        port: PORT,
        on_link: false,
        to_group: true,
    };
    let now = Duration64::from_nanos(millis.saturating_mul(1_000_000));
    assert!(engine
        .on_message(now, &built, off_link, &mut rand, &mut buf, &mut |_| {
            panic!("an off-link sender moves no answer")
        })
        .is_none());
    assert_eq!(engine.cache().len(), before);
    assert_eq!(engine.next_deadline(), deadline_before);
}

/// Publish arbitrary records at an arbitrary name, keeping the id.
fn publish_one(
    rng: &mut Prng,
    engine: &mut MdnsEngine,
    rand: &mut dyn FnMut() -> u32,
    now: Duration64,
    published: &mut Vec<PublishId>,
) {
    let data = [draw_rdata(rng), draw_rdata(rng)];
    let kind = if rng.next_u64() & 1 == 0 {
        NameKind::Host
    } else {
        NameKind::Instance
    };
    let count = 1 + rng.below(data.len());
    if let Ok(id) = engine.publish(
        now,
        draw_name(rng),
        kind,
        rng.next_u64() & 1 == 0,
        &data[..count],
        rand,
    ) {
        published.push(id);
    }
}

/// Publish a few records and ask a few questions, returning each question
/// with what it was told it starts from.
fn seed_engine(rng: &mut Prng, engine: &mut MdnsEngine, rand: &mut dyn FnMut() -> u32) -> Tracked {
    let mut published = Vec::new();
    for _ in 0..=rng.below(3) {
        publish_one(rng, engine, rand, Duration64::from_secs(0), &mut published);
    }
    let mut asked = Vec::new();
    for raw in 0..rng.below(4) {
        let id = QuestionId::new(u32::try_from(raw).unwrap_or(u32::MAX));
        let name = draw_name(rng);
        let record_type = *rng.pick(&[RecordType::Ptr, RecordType::A, RecordType::Srv]);
        let mut told = Vec::new();
        if engine
            .ask(
                Duration64::from_secs(0),
                id,
                name,
                record_type,
                rand,
                &mut |answer| told.push(answer.record.record),
            )
            .is_ok()
        {
            asked.push(Asked {
                id,
                name,
                record_type,
                held: told,
            });
        }
    }
    Tracked {
        asked,
        stopped: Vec::new(),
        published,
    }
}

/// One arbitrary event at `now`: a datagram of noise or a well-formed
/// message, a poll, a publication made, updated or withdrawn, a lost link,
/// or a question stopped.
fn engine_step(
    rng: &mut Prng,
    engine: &mut MdnsEngine,
    rand: &mut dyn FnMut() -> u32,
    buf: &mut [u8; BUF],
    now: Duration64,
    tracked: &mut Tracked,
) {
    let Tracked {
        asked,
        stopped,
        published,
    } = tracked;
    let mut sink = |answer: &Answer<'_>| check_answer(asked, stopped, answer);
    if rng.next_u64().is_multiple_of(16) {
        // One source past its own bound, at the names the questions ask, so
        // its evictions take watched answers and stack one name's chains.
        let source = peer(u8::try_from(rng.below(8)).unwrap_or(0));
        for _ in 0..MAX_RECORDS_PER_SOURCE + 8 {
            let mut record = Record::unique(
                draw_name(rng),
                RData::A(Ipv4Addr::from(rng.next_u32().to_be_bytes())),
            );
            record.cache_flush = rng.next_u64() & 1 == 0;
            let built = build_records(&[record]);
            let emitted =
                engine.on_message(now, &built, on_link(source, PORT), rand, buf, &mut sink);
            check_emit(emitted.map(|emit| (emit.to, emit.len)), buf);
        }
        return;
    }
    match rng.next_u64() % 5 {
        0 => {
            let mut datagram = [0u8; 512];
            let size = rng.below(datagram.len() + 1);
            rng.fill(&mut datagram[..size]);
            let source = peer(u8::try_from(rng.below(8)).unwrap_or(0));
            let port = if rng.next_u64() & 1 == 0 {
                PORT
            } else {
                rng.next_u16()
            };
            let emitted = engine.on_message(
                now,
                &datagram[..size],
                on_link(source, port),
                rand,
                buf,
                &mut sink,
            );
            check_emit(emitted.map(|emit| (emit.to, emit.len)), buf);
        }
        1 => {
            // A structurally valid message, so the deeper paths are reached
            // rather than only the parser's rejection.
            let built = build_message(rng);
            let source = peer(u8::try_from(rng.below(8)).unwrap_or(0));
            let emitted =
                engine.on_message(now, &built, on_link(source, PORT), rand, buf, &mut sink);
            check_emit(emitted.map(|emit| (emit.to, emit.len)), buf);
        }
        2 => {
            while let Some(emit) = engine.poll(now, buf, &mut sink) {
                check_emit(Some((emit.to, emit.len)), buf);
            }
        }
        3 => match rng.below(3) {
            0 => publish_one(rng, engine, rand, now, published),
            1 if !published.is_empty() => {
                let id = published[rng.below(published.len())];
                let data = [draw_rdata(rng), draw_rdata(rng)];
                let _ = engine.update(now, id, &data[..=rng.below(data.len())]);
            }
            _ if !published.is_empty() => {
                let id = published.swap_remove(rng.below(published.len()));
                engine.withdraw(now, id);
            }
            _ => {}
        },
        _ => {
            if rng.next_u64() & 1 == 0 {
                engine.on_link_down(&mut sink);
            } else if !asked.is_empty() {
                let question = asked.swap_remove(rng.below(asked.len()));
                engine.stop_asking(question.id);
                stopped.push(question.id);
            }
        }
    }
}

/// Drive the DNS-SD grammar with names and attributes a peer chose.
fn exercise_dnssd(rng: &mut Prng) {
    // Both shapes every call. A harness that leaves a structural case to a
    // coin flip can spend a whole run on one side of it.
    for with_instance in [true, false] {
        exercise_dnssd_name(&draw_dnssd_name(rng, with_instance));
    }
    // Labels of wholly arbitrary bytes: parsing must be total on those too,
    // not only on the shapes a publisher would have written.
    let mut random = alloc_vec(1 + rng.below(20));
    rng.fill(&mut random);
    if let Ok(name) = Name::from_labels(&[&random]) {
        exercise_dnssd_name(&name);
    }
    exercise_dnssd_txt(rng);
    exercise_dnssd_builder(rng);
}

/// A name assembled from parts that are sometimes legal and sometimes not,
/// so both the accepting and the refusing paths are reached.
fn draw_dnssd_name(rng: &mut Prng, with_instance: bool) -> Name {
    const INSTANCES: [&[u8]; 4] = [
        b"Hall Printer",
        "Caf\u{e9}".as_bytes(),
        b"x",
        b"bad\x01name",
    ];
    const SERVICES: [&[u8]; 5] = [b"_ipp", b"_IPP", b"_dns-sd", b"ipp", b"_-bad"];
    const TRANSPORTS: [&[u8]; 4] = [b"_tcp", b"_UDP", b"_sctp", b"local"];
    const DOMAINS: [&[u8]; 3] = [b"local", b"example", b"com"];

    let mut labels: Vec<&[u8]> = Vec::new();
    if with_instance {
        labels.push(*rng.pick(&INSTANCES));
    }
    labels.push(*rng.pick(&SERVICES));
    labels.push(*rng.pick(&TRANSPORTS));
    for _ in 0..rng.below(4) {
        labels.push(*rng.pick(&DOMAINS));
    }
    Name::from_labels(&labels).unwrap_or_else(|_| Name::root())
}

/// Whatever a name spells, reading it is total — and what it parses into
/// must spell the same name back.
fn exercise_dnssd_name(name: &Name) {
    if let Ok(triple) = ServiceInstance::from_name(name) {
        let spelled = triple
            .to_name()
            .expect("a triple parsed from a name is short enough to be that name again");
        assert_eq!(spelled, *name, "a parsed instance must spell back");
        assert_eq!(
            ServiceInstance::from_name(&spelled),
            Ok(triple),
            "and parse back to itself"
        );
    }
    if let Ok((service, domain)) = ServiceType::from_name(name) {
        let spelled = service
            .to_name(&domain)
            .expect("a type parsed from a name is short enough to be that name again");
        assert_eq!(spelled, *name, "a parsed service type must spell back");
        assert_eq!(ServiceType::from_name(&spelled), Ok((service, domain)));
    }
}

/// Every attribute the reader yields is one the RFC's grammar admits, and
/// `get` answers with the first occurrence of a repeated key.
fn exercise_dnssd_txt(rng: &mut Prng) {
    let record = draw_txt(rng);
    let mut first_seen: Vec<&[u8]> = Vec::new();
    for attribute in TxtAttributes::new(&record) {
        assert!(!attribute.key.is_empty(), "an empty key is never yielded");
        assert!(
            attribute
                .key
                .iter()
                .all(|byte| (0x20..=0x7E).contains(byte) && *byte != b'='),
            "a key outside the grammar is never yielded"
        );
        assert!(attribute.has_key(attribute.key));
        let found = TxtAttributes::new(&record).get(attribute.key);
        if first_seen
            .iter()
            .any(|seen| seen.eq_ignore_ascii_case(attribute.key))
        {
            // A repeat never displaces the value already published.
            assert_ne!(found, None);
        } else {
            assert_eq!(found, Some(attribute.value), "the first occurrence wins");
            first_seen.push(attribute.key);
        }
    }
}

/// A record the builder produces reads back as exactly what it accepted.
fn exercise_dnssd_builder(rng: &mut Prng) {
    let mut builder = TxtBuilder::new();
    let mut accepted: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
    for _ in 0..rng.below(10) {
        // Keys are drawn inside the printable range so the accepting path
        // is reached; the refusals have their own unit tests.
        let key: Vec<u8> = (0..=rng.below(6))
            .map(|_| {
                let byte = u8::try_from(0x20 + rng.below(0x5F)).unwrap_or(b'k');
                if byte == b'=' {
                    b'k'
                } else {
                    byte
                }
            })
            .collect();
        let mut value = alloc_vec(rng.below(MAX_TXT_STRING_LEN));
        rng.fill(&mut value);
        let drawn = if rng.next_u64() & 1 == 0 {
            TxtValue::Flag
        } else {
            TxtValue::Value(&value)
        };
        if builder.push(&key, drawn).is_ok() {
            accepted.push((
                key,
                match drawn {
                    TxtValue::Flag => None,
                    TxtValue::Value(bytes) => Some(bytes.to_vec()),
                },
            ));
        }
    }
    let record = builder
        .build()
        .expect("a builder's own output is well formed");
    let read: Vec<(Vec<u8>, Option<Vec<u8>>)> = TxtAttributes::new(&record)
        .map(|attribute| {
            (
                attribute.key.to_vec(),
                match attribute.value {
                    TxtValue::Flag => None,
                    TxtValue::Value(bytes) => Some(bytes.to_vec()),
                },
            )
        })
        .collect();
    assert_eq!(read, accepted, "a built record reads back as it was given");
}

/// Anything the engine emits must be a message a peer could read, and must
/// name somewhere to send it.
fn check_emit(emitted: Option<(Destination, usize)>, buf: &[u8]) {
    let Some((to, len)) = emitted else {
        return;
    };
    assert!(len <= buf.len());
    assert!(
        tairix_net::mdns::Message::parse(&buf[..len]).is_some(),
        "the engine must only emit messages it can itself read"
    );
    if let Destination::Peer { port, .. } = to {
        assert_ne!(port, 0, "a reply must name a port to reach");
    }
}

/// A response asserting `records` in its answer section.
fn build_records(records: &[Record]) -> Vec<u8> {
    let mut out = [0u8; BUF];
    let len = {
        let mut writer =
            tairix_net::mdns::MessageWriter::new(&mut out, 0, true).expect("a header fits");
        for record in records {
            assert!(writer.push_record(tairix_net::mdns::Section::Answer, record));
        }
        writer.finish()
    };
    out[..len].to_vec()
}

/// Build a structurally valid message out of drawn parts.
fn build_message(rng: &mut Prng) -> Vec<u8> {
    let mut out = [0u8; BUF];
    let len = {
        let mut writer =
            tairix_net::mdns::MessageWriter::new(&mut out, rng.next_u16(), rng.next_u64() & 1 == 0)
                .expect("a header fits");
        for _ in 0..rng.below(3) {
            let qtype = match rng.next_u64() % 3 {
                0 => QuestionType::Any,
                1 => QuestionType::Record(RecordType::Ptr),
                _ => QuestionType::Record(RecordType::A),
            };
            let mut question = tairix_net::mdns::Question::new(draw_name(rng), qtype);
            question.unicast_response = rng.next_u64() & 1 == 0;
            let _ = writer.push_question(&question);
        }
        for _ in 0..rng.below(6) {
            let section = match rng.next_u64() % 3 {
                0 => tairix_net::mdns::Section::Answer,
                1 => tairix_net::mdns::Section::Authority,
                _ => tairix_net::mdns::Section::Additional,
            };
            let _ = writer.push_record(section, &draw_record(rng));
        }
        if rng.next_u64().is_multiple_of(8) {
            writer.set_truncated();
        }
        writer.finish()
    };
    out[..len].to_vec()
}

#[test]
fn random_inputs_never_panic() {
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "random_inputs_never_panic",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut buf = [0u8; 640];
    let mut mutated = engine();
    let mut out = [0u8; BUF];
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    loop {
        for _ in 0..SMOKE_ITERATIONS {
            let size = rng.below(buf.len() + 1);
            rng.fill(&mut buf[..size]);
            exercise_parse(&buf[..size]);
            exercise_parse(&build_message(&mut rng));
            exercise_cache(&mut rng);
            exercise_engine(&mut rng);
            exercise_dnssd(&mut rng);
            exercise_mutated(&mut rng, &mut mutated, &mut out);
        }
        exercise_cache_bounds(&mut rng);
        if !tairix_fuzzseed::within_budget(deadline) {
            break;
        }
    }
}
